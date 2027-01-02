//! alacritty_terminal 后端：把上游的网格、模式与事件翻译成中性契约。
//!
//! 上游的类型（`Term`、`Cell`、`Flags`、`TermMode`、`Colors`）止步于本文件：
//! 共享层只认 [`TerminalCore`] 与 [`core`] 里的中性类型。换后端时，
//! 要改的也只有本文件与新后端的那一份。
//!
//! 最小编码（ADR-078 决策 4）：alacritty_terminal 0.26 不提供按键 / 鼠标 /
//! 焦点 / 粘贴编码（`Event` 无 `Paste`，无编码模块），没有它默认后端无法
//! 打字。只保留打字必需的部分——文本键、Ctrl、Alt（ESC 前缀与
//! option_as_alt）、DECCKM、功能键、Shift+Tab、括号粘贴、鼠标三协议、
//! 焦点。kitty 协议模拟与 Alt+方向键 meta 翻译两类胶水已随 ADR-078 移除
//! 清单删除，上游不提供的能力不再由宿主补。

use std::sync::Arc;
use std::time::Instant;

use alacritty_terminal::{
  event::{Event, EventListener},
  grid::Dimensions,
  index::{Column, Direction, Line, Point, Side},
  selection::{Selection, SelectionType},
  term::cell::{Cell, Flags},
  term::search::{RegexIter, RegexSearch},
  term::{Config, Osc52, Term, TermMode},
  vte::ansi,
  vte::ansi::{Color, NamedColor, Rgb as AlacrittyRgb},
};
use zhimaterm_base::input::{CellSide, KeyInput, MouseButton, MouseGesture, WheelDirection};

use super::{
  CellColor, ColorPalette, ColorSlot, CursorState, GridCell, GridPoint, GridView, NamedSlot, Rgb, RowBuffer,
  SelectionRange, ThemeDefaults, pack_rgb,
};
use super::{TermModes, TerminalCore};
use crate::{CursorKind, SearchDirection, SearchHighlight, SearchOutcome, SelectionKind, TermRequest, UnderlineKind};

/// 一处搜索匹配：网格行号（以最新输出为锚）+ 起止列（含）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SearchMatch {
  line: i32,
  start_column: usize,
  end_column: usize,
}

/// 程序要求的鼠标上报协议：xterm 私有模式的 1000 / 1002 / 1003。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseProtocol {
  ClickOnly,
  Drag,
  Motion,
}

/// xterm 鼠标编码里的按键编号。
const RELEASE_CODE: u32 = 3;
/// 拖动/移动在按键编号上叠加的偏移。
const MOTION_OFFSET: u32 = 32;

fn button_code(button: MouseButton) -> u32 {
  match button {
    MouseButton::Left => 0,
    MouseButton::Middle => 1,
    MouseButton::Right => 2,
  }
}

fn wheel_code(direction: WheelDirection) -> u32 {
  match direction {
    WheelDirection::Up => 64,
    WheelDirection::Down => 65,
    WheelDirection::Left => 66,
    WheelDirection::Right => 67,
  }
}

fn modifier_bits(modifiers: zhimaterm_base::input::GestureModifiers) -> u32 {
  u32::from(modifiers.shift) * 4 + u32::from(modifiers.alt) * 8 + u32::from(modifiers.control) * 16
}

fn push_codepoint(bytes: &mut Vec<u8>, value: u32) {
  let mut buffer = [0u8; 4];
  if let Some(character) = char::from_u32(value) {
    bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
  }
}

/// 光标键与 Home/End 的两种形式：应用光标模式用 SS3（`ESC O x`），
/// 普通模式用 CSI（`ESC [ x`）。模式由前台程序通过 DECCKM 切换。
fn navigation(final_byte: u8, application_cursor: bool, modifier: Option<u8>) -> Vec<u8> {
  match modifier {
    // SS3 无法表达修饰键，带修饰时统一用 CSI 参数形式（xterm/kitty 通行做法）
    Some(modifier) => format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes(),
    None if application_cursor => vec![0x1b, b'O', final_byte],
    None => vec![0x1b, b'[', final_byte],
  }
}

/// 数字终结符的功能键（delete/pageup 等）：修饰参数以 `CSI n;m ~` 并入。
fn tilde(final_byte: u8, modifier: Option<u8>) -> Vec<u8> {
  match modifier {
    Some(modifier) => format!("\x1b[{final_byte};{modifier}~").into_bytes(),
    None => format!("\x1b[{final_byte}~").into_bytes(),
  }
}

/// PF 键（F1–F4）：xterm 无修饰固定发 SS3，不随 DECCKM 变化；带修饰与方向键
/// 同走 `CSI 1;m X`。
fn pf_key(final_byte: u8, modifier: Option<u8>) -> Vec<u8> {
  navigation(final_byte, true, modifier)
}

/// 带独立编码的功能键：修饰键并入参数而不是叠 ESC 前缀。
fn is_functional_key(key: &str) -> bool {
  matches!(
    key,
    "up"
      | "down"
      | "right"
      | "left"
      | "home"
      | "end"
      | "insert"
      | "delete"
      | "pageup"
      | "pagedown"
      | "f1"
      | "f2"
      | "f3"
      | "f4"
      | "f5"
      | "f6"
      | "f7"
      | "f8"
      | "f9"
      | "f10"
      | "f11"
      | "f12"
      | "f13"
      | "f14"
      | "f15"
      | "f16"
      | "f17"
      | "f18"
      | "f19"
      | "f20"
      | "f21"
      | "f22"
      | "f23"
      | "f24"
  )
}

/// xterm/kitty 修饰参数：1 + shift + 2·alt + 4·control。
fn modifier_param(key: &KeyInput) -> u8 {
  1 + u8::from(key.shift) + 2 * u8::from(key.alt) + 4 * u8::from(key.control)
}

/// 上游 `Term` 的尺寸适配：`Dimensions` 是上游网格的尺寸契约。
#[derive(Clone, Copy)]
struct TerminalSize {
  columns: usize,
  lines: usize,
}

impl Dimensions for TerminalSize {
  fn total_lines(&self) -> usize {
    self.lines
  }

  fn screen_lines(&self) -> usize {
    self.lines
  }

  fn columns(&self) -> usize {
    self.columns
  }
}

/// 上游颜色查询应答的格式器：给定 RGB 产出应答字节（结尾符按查询镜像，
/// 上游 vte 行为）。
type ColorFormatter = Arc<dyn Fn(AlacrittyRgb) -> String + Sync + Send + 'static>;

/// 适配层内部的待翻译请求：颜色查询要携带上游格式器，等 `take_requests`
/// 时按核心状态（程序改写槽 + 主题默认色）解析成应答字节（ADR-060 步骤
/// 1c：应答由各后端原生产生，`PtyWrite` 是应答唯一通道）。
enum PendingRequest {
  Color { index: usize, formatter: ColorFormatter },
  Ready(TermRequest),
}

/// 上游事件的翻译：查询应答、标题、铃声、剪贴板写入都变成中性请求。
#[derive(Clone)]
struct RequestProxy {
  requests: smol::channel::Sender<PendingRequest>,
}

impl EventListener for RequestProxy {
  fn send_event(&self, event: Event) {
    let request = match event {
      Event::PtyWrite(text) => PendingRequest::Ready(TermRequest::PtyWrite(text)),
      Event::Title(title) => PendingRequest::Ready(TermRequest::Title(title)),
      Event::ResetTitle => PendingRequest::Ready(TermRequest::ResetTitle),
      Event::Bell => PendingRequest::Ready(TermRequest::Bell),
      Event::ClipboardStore(_, text) => PendingRequest::Ready(TermRequest::ClipboardStore(text)),
      // 颜色查询带上上游格式器：应答字节按有效色由格式器产出，结尾符
      // 镜像查询（上游原生行为）
      Event::ColorRequest(index, formatter) => PendingRequest::Color { index, formatter },
      Event::TextAreaSizeRequest(_) => PendingRequest::Ready(TermRequest::TextAreaSizeRequest),
      Event::MouseCursorDirty => PendingRequest::Ready(TermRequest::MouseCursorDirty),
      // 剪贴板读取按 ADR-002 的策略在配置层就被拒绝，因此不会到达这里
      Event::ClipboardLoad(..) => return,
      // 光标闪烁与唤醒由帧节流覆盖，退出与子进程退出由会话自己判定
      Event::CursorBlinkingChange | Event::Wakeup | Event::Exit | Event::ChildExit(..) => {
        return;
      }
    };
    let _ = self.requests.try_send(request);
  }
}

/// alacritty `Config` 的唯一构造点（ADR-035）：安全策略（OSC 52 只允许复制）
/// 必须显式取值，依赖 `Config::default()` 的隐式值会让策略随依赖升级漂移；
/// 构造与 `set_options` 共用此处，防止两处构造走样。`kitty_keyboard` 保持
/// 上游默认（false）：ADR-078 删除了共享层的协议模拟，默认后端不再协商
/// kitty 键盘协议——程序查询 `CSI ? u` 无应答（上游原样）。
fn config(scrolling_history: usize) -> Config {
  Config {
    osc52: Osc52::OnlyCopy,
    scrolling_history,
    ..Config::default()
  }
}

/// alacritty_terminal 后端。
pub(super) struct AlacrittyCore {
  parser: ansi::Processor,
  term: Term<RequestProxy>,
  requests: smol::channel::Receiver<PendingRequest>,
  size: TerminalSize,
  /// 当前滚动历史上限：上游 `Term` 没有暴露 `Config` 的访问器，
  /// 以本字段为唯一状态源。
  history: usize,
  /// 程序经 OSC 改写过的颜色槽：随解析结果更新。
  palette: ColorPalette,
  /// 主题默认色：颜色应答的回落值（程序改写槽优先），模型推入。
  theme_defaults: Option<ThemeDefaults>,
  /// macOS ⌥ 键语义（ADR-033）：true = ⌥ 当 Alt（基础键码 + ESC 前缀）。
  option_as_alt: bool,
  /// 当前搜索的编译产物与当前匹配（ADR-015，上游 `RegexSearch`）。
  search: Option<RegexSearch>,
  search_current: Option<SearchMatch>,
}

impl AlacrittyCore {
  pub(super) fn new(columns: usize, lines: usize, history: usize) -> Self {
    let size = TerminalSize { columns, lines };
    let (requests, request_rx) = smol::channel::unbounded();
    Self {
      parser: ansi::Processor::new(),
      // OSC 52 策略等显式取值见 `config` 的说明。
      term: Term::new(config(history), &size, RequestProxy { requests }),
      requests: request_rx,
      size,
      history,
      palette: ColorPalette::new(),
      theme_defaults: None,
      option_as_alt: false,
      search: None,
      search_current: None,
    }
  }

  /// 把上游调色板里被 OSC 改写过的槽位取出来：只留改写过的那些，
  /// 其余槽位由主题解析。
  fn refresh_palette(&mut self) {
    let colors = self.term.colors();
    for index in 0..256 {
      self.palette.indexed[index] = colors[index].map(rgb_to_u32);
    }
    self.palette.foreground = colors[256].map(rgb_to_u32);
    self.palette.background = colors[257].map(rgb_to_u32);
    self.palette.cursor = colors[258].map(rgb_to_u32);
  }

  /// 槽位的主题默认色（上游编号）：应答回落值，没推默认色时 None。
  fn default_rgb(&self, index: usize) -> Option<AlacrittyRgb> {
    let rgb = self.theme_defaults.as_ref()?.slot_rgb(color_slot(index));
    Some(AlacrittyRgb {
      r: rgb.r,
      g: rgb.g,
      b: rgb.b,
    })
  }
}

impl GridView for AlacrittyCore {
  fn columns(&self) -> usize {
    self.size.columns
  }

  fn screen_lines(&self) -> usize {
    self.size.lines
  }

  fn history_size(&self) -> usize {
    self.term.grid().history_size()
  }

  fn read_row(&self, line: i32, out: &mut RowBuffer) {
    out.reset(self.size.columns);
    if !self.line_in_range(line) {
      return;
    }
    let row = &self.term.grid()[Line(line)];
    for column in 0..self.size.columns {
      out.cells[column] = convert_cell(&row[Column(column)]);
    }
  }

  fn row_wrapped(&self, line: i32) -> bool {
    if !self.line_in_range(line) {
      return false;
    }
    self.term.grid()[Line(line)][Column(self.size.columns - 1)]
      .flags
      .contains(Flags::WRAPLINE)
  }
}

impl TerminalCore for AlacrittyCore {
  fn advance(&mut self, bytes: &[u8]) {
    self.parser.advance(&mut self.term, bytes);
    // 调色板只在程序发 OSC 4/10/11/12 改写时变，改写序列必含 ESC：
    // 纯文本块（cat 大文件的主力形态）跳过整组重读（与 ghostty 后端同款门）
    if bytes.contains(&0x1b) {
      self.refresh_palette();
    }
  }

  fn resize(&mut self, columns: usize, lines: usize, _cell_width: u16, _cell_height: u16) {
    self.size = TerminalSize { columns, lines };
    self.term.resize(self.size);
  }

  fn scroll(&mut self, lines: i32) {
    if lines != 0 {
      self.term.scroll_display(alacritty_terminal::grid::Scroll::Delta(lines));
    }
  }

  fn scroll_to_bottom(&mut self) {
    self.term.scroll_display(alacritty_terminal::grid::Scroll::Bottom);
  }

  fn display_offset(&self) -> usize {
    self.term.grid().display_offset()
  }

  fn set_scrolling_history(&mut self, lines: usize) {
    if lines == self.history {
      return;
    }
    self.term.set_options(config(lines));
    self.history = lines;
  }

  fn modes(&self) -> TermModes {
    let mode = self.term.mode();
    TermModes {
      app_cursor: mode.contains(TermMode::APP_CURSOR),
      bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
      // ADR-078：上游 kitty 协议保持关闭，本后端不模拟增强键盘编码。
      kitty_keyboard: false,
      alt_screen: mode.contains(TermMode::ALT_SCREEN),
      focus_in_out: mode.contains(TermMode::FOCUS_IN_OUT),
      mouse_report_click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
      mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
      mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
      alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
    }
  }

  fn cursor(&self) -> CursorState {
    let renderable = self.term.renderable_content();
    let cursor = renderable.cursor;
    CursorState {
      line: cursor.point.line.0,
      column: cursor.point.column.0,
      shape: match cursor.shape {
        ansi::CursorShape::Beam => CursorKind::Beam,
        ansi::CursorShape::Underline => CursorKind::Underline,
        ansi::CursorShape::Block | ansi::CursorShape::HollowBlock => CursorKind::Block,
        ansi::CursorShape::Hidden => CursorKind::Block,
      },
      visible: !matches!(cursor.shape, ansi::CursorShape::Hidden),
      blinking: self.term.cursor_style().blinking,
    }
  }

  fn palette(&self) -> &ColorPalette {
    &self.palette
  }

  fn take_requests(&mut self) -> Vec<TermRequest> {
    let colors = self.term.colors();
    let mut requests = Vec::new();
    while let Ok(pending) = self.requests.try_recv() {
      match pending {
        PendingRequest::Ready(request) => requests.push(request),
        PendingRequest::Color { index, formatter } => {
          // 有效色：程序经 OSC 改写的槽优先（上游 Term 的颜色表），否则
          // 主题默认；没推默认色不应答（与 ghostty 核心同口径）
          let rgb = colors[index].or_else(|| self.default_rgb(index));
          if let Some(rgb) = rgb {
            requests.push(TermRequest::PtyWrite(formatter(rgb)));
          }
        }
      }
    }
    requests
  }

  fn set_theme_defaults(&mut self, foreground: Rgb, background: Rgb, cursor: Rgb, ansi: &[Rgb; 16]) {
    self.theme_defaults = Some(ThemeDefaults::new(foreground, background, cursor, ansi));
  }

  fn sync_deadline(&self) -> Option<Instant> {
    self.parser.sync_timeout().sync_timeout()
  }

  fn stop_sync(&mut self) {
    self.parser.stop_sync(&mut self.term);
  }

  fn set_option_as_alt(&mut self, enabled: bool) {
    self.option_as_alt = enabled;
  }

  fn set_color_scheme_dark(&mut self, _dark: bool) {
    // 上游没有明暗应答机制：默认后端无此能力（ADR-078 的显式后果）
  }

  // ---------- 最小编码（ADR-078 决策 4） ----------

  /// 按键 → 终端字节。legacy 形态：方向键与 Home/End 随 DECCKM（SS3/CSI），
  /// 功能键带修饰并入 xterm 修饰参数（`\x1b[1;5D`）；程序推入 `CSI > N u`
  /// 不改变编码（`kitty_keyboard` 关闭，无协议协商，CORE-32 的原样后果）。
  /// Alt 对文本键发 ESC 前缀（meta 语义）；Alt+方向键不再翻译成 meta
  /// 等价物（ADR-031 的翻译已退役），发标准修饰序列。
  fn encode_key(&self, key: &KeyInput) -> Option<Vec<u8>> {
    let mode = self.core_modes();
    let application_cursor = mode.app_cursor;

    // shift+tab 是 backtab（`CSI Z`）：与功能键同列，ctrl/alt 并入修饰参数
    // 而不叠 ESC 前缀；shift 本身已由 Z 表达，只有 shift 时不报参数。
    let backtab = key.key == "tab" && key.shift;
    let functional = is_functional_key(&key.key) || backtab;
    let modified = key.control || key.alt || key.shift;
    let modifier = (functional && modified).then(|| modifier_param(key));

    // option 修饰的文本键：`key_char` 与基础键不同，说明系统合成了特殊字符
    // （macOS 的 ⌥+b = ∫）。⌥ 当 Alt 时换成基础键码；不当 Alt 时特殊字符
    // 本身就是完整输入。空格是唯一键名（"space"）不等于其字符的文本键。
    let base_key = if key.key == "space" { " " } else { key.key.as_str() };
    let composed_char = key.key_char.as_deref().is_some_and(|key_char| key_char != base_key);
    let alt_text = if key.alt && !functional && self.option_as_alt && composed_char {
      base_key
    } else {
      key.key_char.as_deref().unwrap_or(base_key)
    };

    let mut bytes = match key.key.as_str() {
      "enter" => b"\r".to_vec(),
      "tab" if backtab => navigation(b'Z', false, modifier.filter(|_| key.control || key.alt)),
      "tab" => b"\t".to_vec(),
      "backspace" => vec![0x7f],
      "escape" => vec![0x1b],
      // 控制字节 0x20 & 0x1f = NUL；键名是 "space" 而非单字符，进不了
      // 单字符 ctrl 分支。
      "space" if key.control => vec![0x00],
      "up" => navigation(b'A', application_cursor, modifier),
      "down" => navigation(b'B', application_cursor, modifier),
      "right" => navigation(b'C', application_cursor, modifier),
      "left" => navigation(b'D', application_cursor, modifier),
      "home" => navigation(b'H', application_cursor, modifier),
      "end" => navigation(b'F', application_cursor, modifier),
      "insert" => tilde(2, modifier),
      "delete" => tilde(3, modifier),
      "pageup" => tilde(5, modifier),
      "pagedown" => tilde(6, modifier),
      "f1" => pf_key(b'P', modifier),
      "f2" => pf_key(b'Q', modifier),
      "f3" => pf_key(b'R', modifier),
      "f4" => pf_key(b'S', modifier),
      "f5" => tilde(15, modifier),
      "f6" => tilde(17, modifier),
      "f7" => tilde(18, modifier),
      "f8" => tilde(19, modifier),
      "f9" => tilde(20, modifier),
      "f10" => tilde(21, modifier),
      "f11" => tilde(23, modifier),
      "f12" => tilde(24, modifier),
      "f13" => tilde(25, modifier),
      "f14" => tilde(26, modifier),
      "f15" => tilde(28, modifier),
      "f16" => tilde(29, modifier),
      "f17" => tilde(31, modifier),
      "f18" => tilde(32, modifier),
      "f19" => tilde(33, modifier),
      "f20" => tilde(34, modifier),
      "f21" => tilde(42, modifier),
      "f22" => tilde(43, modifier),
      "f23" => tilde(44, modifier),
      "f24" => tilde(45, modifier),
      _ if key.control && key.key.chars().count() == 1 => {
        let character = key.key.as_bytes()[0].to_ascii_uppercase();
        if character.is_ascii_alphabetic() || (b'@'..=b'_').contains(&character) {
          vec![character & 0x1f]
        } else {
          return None;
        }
      }
      _ if !key.control => alt_text.as_bytes().to_vec(),
      _ => return None,
    };

    // Alt 按 Meta 发送：ESC 前缀。功能键的 Alt 已并入修饰参数，CSI 序列
    // 再叠 ESC 前缀会变成程序不认识的双 ESC。系统合成的特殊字符（⌥ 不当
    // Alt 时）本身就是完整输入，不加前缀。
    if key.alt && !functional && (self.option_as_alt || !composed_char) {
      bytes.insert(0, 0x1b);
    }
    Some(bytes)
  }

  /// 剪贴板文本 → 终端输入：bracketed paste（模式 2004）开启时包裹并剔除
  /// ESC，关闭时剔除 CR。这是最小编码的粘贴部分，语义与上游 alacritty
  /// 的 bracketed paste 一致。
  fn encode_paste(&self, text: &str) -> Vec<u8> {
    if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
      let sanitized = text.replace('\x1b', "");
      let mut bytes = Vec::with_capacity(sanitized.len() + 12);
      bytes.extend_from_slice(b"\x1b[200~");
      bytes.extend_from_slice(sanitized.as_bytes());
      bytes.extend_from_slice(b"\x1b[201~");
      bytes
    } else {
      text.replace('\r', "").into_bytes()
    }
  }

  fn encode_focus(&self, focused: bool) -> Option<Vec<u8>> {
    self.core_modes().focus_in_out.then(|| {
      if focused {
        b"\x1b[I".to_vec()
      } else {
        b"\x1b[O".to_vec()
      }
    })
  }

  /// 鼠标手势 → 上报字节（xterm 三协议：1000 传统、1005 UTF-8、1006 SGR）。
  fn encode_mouse(&self, gesture: &MouseGesture) -> Option<Vec<u8>> {
    use zhimaterm_base::input::MouseAction;
    let protocol = self.mouse_protocol()?;
    let mode = self.term.mode();
    let sgr = mode.contains(TermMode::SGR_MOUSE);

    let code = match gesture.action {
      MouseAction::Press { button, .. } => button_code(button),
      // SGR 用终止字符区分松开，传统编码固定用 3
      MouseAction::Release(button) => {
        if sgr {
          button_code(button)
        } else {
          RELEASE_CODE
        }
      }
      MouseAction::Motion(Some(button)) => {
        if matches!(protocol, MouseProtocol::Drag | MouseProtocol::Motion) {
          button_code(button) + MOTION_OFFSET
        } else {
          return None;
        }
      }
      MouseAction::Motion(None) => {
        if matches!(protocol, MouseProtocol::Motion) {
          RELEASE_CODE + MOTION_OFFSET
        } else {
          return None;
        }
      }
      MouseAction::Wheel(direction, count) => {
        let code = wheel_code(direction) | modifier_bits(gesture.modifiers);
        // 传统与 SGR 都是「一格一次上报」，滚轮几行就发几份
        return Some(self.encode_mouse_reports(code, gesture, false, count.max(1) as usize));
      }
    };

    let code = code | modifier_bits(gesture.modifiers);
    let release = matches!(gesture.action, MouseAction::Release(_));
    Some(self.encode_mouse_reports(code, gesture, release, 1))
  }

  fn begin_selection(&mut self, column: usize, row: usize, side: CellSide, kind: SelectionKind) {
    let ty = match kind {
      SelectionKind::Simple => SelectionType::Simple,
      SelectionKind::Word => SelectionType::Semantic,
      SelectionKind::Line => SelectionType::Lines,
      SelectionKind::Block => SelectionType::Block,
    };
    let point = self.selection_point(column, row);
    let side = map_side(side);
    self.term.selection = Some(Selection::new(ty, point, side));
  }

  fn extend_selection(&mut self, column: usize, row: usize, side: CellSide) {
    let point = self.selection_point(column, row);
    if let Some(selection) = self.term.selection.as_mut() {
      selection.update(point, map_side(side));
    }
  }

  fn finish_selection(&mut self) -> bool {
    let empty = self.term.selection.as_ref().is_none_or(Selection::is_empty);
    if empty && self.term.selection.is_some() {
      self.term.selection = None;
      true
    } else {
      false
    }
  }

  fn clear_selection(&mut self) {
    self.term.selection = None;
  }

  fn selection_is_empty(&self) -> bool {
    self.term.selection.as_ref().is_none_or(Selection::is_empty)
  }

  /// 复制文本：上游 `Term::selection_to_string` 的口径（块选逐行裁尾空白、
  /// 行选补换行、软换行拼接）。
  fn selection_text(&self) -> Option<String> {
    self.term.selection_to_string()
  }

  /// 选区范围折算成中性坐标（快照 `selected` 标记消费）。
  fn selection_range(&self) -> Option<SelectionRange> {
    let selection = self.term.selection.as_ref()?;
    let range = selection.to_range(&self.term)?;
    Some(SelectionRange {
      start: GridPoint::new(range.start.line.0, range.start.column.0),
      end: GridPoint::new(range.end.line.0, range.end.column.0),
      is_block: range.is_block,
    })
  }

  // ---------- 搜索：上游 `term::search::RegexSearch`（CORE-19） ----------

  /// 执行一次搜索。字面模式转义元字符；大小写智能是上游 `RegexSearch::new`
  /// 的自带规则（模式含大写区分、全小写不区分）。命中把匹配行滚进视口。
  fn search(&mut self, pattern: &str, regex_enabled: bool, direction: SearchDirection) -> SearchOutcome {
    let compiled = if regex_enabled {
      pattern.to_owned()
    } else {
      escape_regex(pattern)
    };
    let Ok(mut regex) = RegexSearch::new(&compiled) else {
      self.search_current = None;
      return SearchOutcome::InvalidPattern;
    };
    let forward = direction == SearchDirection::Forward;
    let origin = self.search_origin(direction);
    let (up_direction, side) = if forward {
      (Direction::Right, Side::Left)
    } else {
      (Direction::Left, Side::Right)
    };
    let Some(found) = self.term.search_next(&mut regex, origin, up_direction, side, None) else {
      self.search_current = None;
      self.search = Some(regex);
      return SearchOutcome::NoMatch;
    };
    let found = SearchMatch {
      line: found.start().line.0,
      start_column: found.start().column.0,
      end_column: found.end().column.0,
    };
    self.scroll_match_into_view(found.line);
    self.search_current = Some(found);
    let total = self.count_matches(&mut regex);
    self.search = Some(regex);
    SearchOutcome::Matched {
      line: found.line,
      total,
    }
  }

  fn clear_search(&mut self) {
    self.search_current = None;
    self.search = None;
  }

  fn search_highlight(&self, display_offset: usize) -> Option<SearchHighlight> {
    let found = self.search_current.as_ref()?;
    let row = found.line + display_offset as i32;
    if !(0..self.size.lines as i32).contains(&row) {
      return None;
    }
    Some(SearchHighlight {
      row: row as usize,
      columns: found.start_column..found.end_column + 1,
    })
  }
}

/// 共享裁决要读的模式（`TerminalCore::modes` 的别名，编码内部也用）。
impl AlacrittyCore {
  fn core_modes(&self) -> TermModes {
    TerminalCore::modes(self)
  }

  /// 一次手势重复 `count` 份（滚轮），两种编码都按 1-based 坐标发送。
  fn encode_mouse_reports(&self, code: u32, gesture: &MouseGesture, release: bool, count: usize) -> Vec<u8> {
    let mode = self.term.mode();
    let sgr_mouse = mode.contains(TermMode::SGR_MOUSE);
    let utf8_mouse = mode.contains(TermMode::UTF8_MOUSE);
    let column = gesture.column as u32 + 1;
    let row = gesture.row as u32 + 1;
    let mut bytes = Vec::with_capacity(16 * count);

    for _ in 0..count {
      if sgr_mouse {
        let terminator = if release { 'm' } else { 'M' };
        bytes.extend_from_slice(format!("\x1b[<{code};{column};{row}{terminator}").as_bytes());
      } else {
        // xterm 的按键编号与坐标都要加 32 偏移，否则程序会解析成按键 0
        bytes.extend_from_slice(b"\x1b[M");
        bytes.push((code + 32) as u8);
        if utf8_mouse {
          // 1005：三个字段都是 Unicode 码点，超过 127 时要按 UTF-8 多字节发送
          push_codepoint(&mut bytes, column + 32);
          push_codepoint(&mut bytes, row + 32);
        } else {
          // 传统编码每项只有一个字节，坐标大于 223 时无法表达，只能截顶
          bytes.push((column + 32).min(255) as u8);
          bytes.push((row + 32).min(255) as u8);
        }
      }
    }

    bytes
  }

  fn mouse_protocol(&self) -> Option<MouseProtocol> {
    let mode = self.term.mode();
    if mode.contains(TermMode::MOUSE_MOTION) {
      Some(MouseProtocol::Motion)
    } else if mode.contains(TermMode::MOUSE_DRAG) {
      Some(MouseProtocol::Drag)
    } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
      Some(MouseProtocol::ClickOnly)
    } else {
      None
    }
  }

  /// 视口坐标 → 上游网格点：宽字符的尾格归到它的前导格，否则选中会从
  /// 字符中间切开。
  fn selection_point(&self, column: usize, row: usize) -> Point {
    let display_offset = self.term.grid().display_offset() as i32;
    let line = Line(row.min(self.size.lines.saturating_sub(1)) as i32 - display_offset);
    let mut column = Column(column.min(self.size.columns.saturating_sub(1)));
    if self.term.grid()[line][column].flags.contains(Flags::WIDE_CHAR_SPACER) {
      column -= 1;
    }
    Point::new(line, column)
  }

  /// 本次搜索的起点：有当前匹配就从它的边界继续（上游 side 语义：向前从
  /// 匹配终点的右侧起、向后从匹配起点的左侧起，行尾/行首不会原地打转），
  /// 没有则从视口上/下缘起。
  fn search_origin(&self, direction: SearchDirection) -> Point {
    let display_offset = self.term.grid().display_offset() as i32;
    let last_column = Column(self.size.columns.saturating_sub(1));
    match (self.search_current, direction) {
      (Some(current), SearchDirection::Forward) => {
        if current.end_column >= self.size.columns - 1 {
          Point::new(Line(current.line + 1), Column(0))
        } else {
          Point::new(Line(current.line), Column(current.end_column + 1))
        }
      }
      (Some(current), SearchDirection::Backward) => {
        if current.start_column == 0 {
          Point::new(Line(current.line - 1), last_column)
        } else {
          Point::new(Line(current.line), Column(current.start_column - 1))
        }
      }
      (None, SearchDirection::Forward) => Point::new(Line(-display_offset), Column(0)),
      (None, SearchDirection::Backward) => Point::new(Line(self.size.lines as i32 - 1 - display_offset), last_column),
    }
  }

  /// 把匹配行滚进视口：屏内不动，历史深处对齐到视口中部。
  fn scroll_match_into_view(&mut self, line: i32) {
    let display_offset = self.term.grid().display_offset() as i32;
    if (0..self.size.lines as i32).contains(&(line + display_offset)) {
      return;
    }
    let target = (self.size.lines as i32 / 2) - line;
    let clamped = target.clamp(0, self.term.grid().history_size() as i32);
    let delta = clamped - display_offset;
    if delta != 0 {
      self.term.scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
    }
  }

  /// 整份网格（视口 + 全部滚动历史）的匹配总数：上游 `RegexIter` 走一遍。
  fn count_matches(&self, regex: &mut RegexSearch) -> usize {
    let start = Point::new(Line(self.term.grid().topmost_line().0), Column(0));
    let end = Point::new(
      Line(self.size.lines as i32 - 1),
      Column(self.size.columns.saturating_sub(1)),
    );
    RegexIter::new(start, end, Direction::Right, &self.term, regex).count()
  }
}

fn map_side(side: CellSide) -> Side {
  match side {
    CellSide::Left => Side::Left,
    CellSide::Right => Side::Right,
  }
}

/// 字面模式的正则转义：把模式串里所有正则元字符当普通字符。
fn escape_regex(pattern: &str) -> String {
  const META: &str = r"\.+*?()|[]{}^$#&-~";
  let mut escaped = String::with_capacity(pattern.len());
  for character in pattern.chars() {
    if META.contains(character) {
      escaped.push('\\');
    }
    escaped.push(character);
  }
  escaped
}

/// 上游查询槽号 → 中性槽：0..=255 是调色板索引，256/257/258 是
/// 前景/背景/光标。上游编号里的 259..268（dim 系列）只在内部颜色表
/// 出现，OSC 查询到不了。
fn color_slot(index: usize) -> ColorSlot {
  match index {
    0..=255 => ColorSlot::Indexed(index as u8),
    256 => ColorSlot::Foreground,
    257 => ColorSlot::Background,
    _ => ColorSlot::Cursor,
  }
}

/// 上游单元格 → 中性单元格。
fn convert_cell(cell: &Cell) -> GridCell {
  GridCell {
    c: cell.c,
    zerowidth: cell
      .zerowidth()
      .filter(|chars| !chars.is_empty())
      .map(|chars| Arc::from(chars.iter().collect::<String>())),
    width: if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 },
    spacer: cell.flags.contains(Flags::WIDE_CHAR_SPACER),
    leading_spacer: cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER),
    fg: convert_color(cell.fg),
    bg: convert_color(cell.bg),
    bold: cell.flags.intersects(Flags::BOLD),
    dim: cell.flags.contains(Flags::DIM),
    italic: cell.flags.intersects(Flags::ITALIC),
    inverse: cell.flags.contains(Flags::INVERSE),
    hidden: cell.flags.contains(Flags::HIDDEN),
    strikethrough: cell.flags.contains(Flags::STRIKEOUT),
    underline: underline_kind(cell.flags),
    underline_color: cell.underline_color().map(convert_color),
    link: cell.hyperlink().map(|hyperlink| Arc::from(hyperlink.uri())),
  }
}

/// 上游颜色 → 中性颜色。
///
/// 命名色按槽位寻址：ANSI 的 16 色就是调色板索引 0..=15（OSC 4 改写的
/// 也是同一批槽位），其余命名色各有各的槽。
fn convert_color(color: Color) -> CellColor {
  match color {
    Color::Spec(rgb) => CellColor::Rgb(rgb_to_u32(rgb)),
    Color::Indexed(index) => CellColor::Indexed(index),
    Color::Named(named) => match named {
      NamedColor::Foreground => CellColor::Named(NamedSlot::Foreground),
      NamedColor::Background => CellColor::Named(NamedSlot::Background),
      NamedColor::Cursor => CellColor::Named(NamedSlot::Cursor),
      NamedColor::BrightForeground => CellColor::Named(NamedSlot::BrightForeground),
      NamedColor::DimForeground => CellColor::Named(NamedSlot::DimForeground),
      NamedColor::DimBlack => CellColor::Named(NamedSlot::DimAnsi(0)),
      NamedColor::DimRed => CellColor::Named(NamedSlot::DimAnsi(1)),
      NamedColor::DimGreen => CellColor::Named(NamedSlot::DimAnsi(2)),
      NamedColor::DimYellow => CellColor::Named(NamedSlot::DimAnsi(3)),
      NamedColor::DimBlue => CellColor::Named(NamedSlot::DimAnsi(4)),
      NamedColor::DimMagenta => CellColor::Named(NamedSlot::DimAnsi(5)),
      NamedColor::DimCyan => CellColor::Named(NamedSlot::DimAnsi(6)),
      NamedColor::DimWhite => CellColor::Named(NamedSlot::DimAnsi(7)),
      NamedColor::Black => CellColor::Indexed(0),
      NamedColor::Red => CellColor::Indexed(1),
      NamedColor::Green => CellColor::Indexed(2),
      NamedColor::Yellow => CellColor::Indexed(3),
      NamedColor::Blue => CellColor::Indexed(4),
      NamedColor::Magenta => CellColor::Indexed(5),
      NamedColor::Cyan => CellColor::Indexed(6),
      NamedColor::White => CellColor::Indexed(7),
      NamedColor::BrightBlack => CellColor::Indexed(8),
      NamedColor::BrightRed => CellColor::Indexed(9),
      NamedColor::BrightGreen => CellColor::Indexed(10),
      NamedColor::BrightYellow => CellColor::Indexed(11),
      NamedColor::BrightBlue => CellColor::Indexed(12),
      NamedColor::BrightMagenta => CellColor::Indexed(13),
      NamedColor::BrightCyan => CellColor::Indexed(14),
      NamedColor::BrightWhite => CellColor::Indexed(15),
    },
  }
}

/// 上游真彩色 → 打包的 RGB。
fn rgb_to_u32(rgb: AlacrittyRgb) -> u32 {
  pack_rgb(rgb.r, rgb.g, rgb.b)
}

/// 下划线样式（SGR 4、4:1–4:5；上游把 SGR 21 当 CancelBold，不产生双线）。
/// 核心对同一格只保留一种样式。
fn underline_kind(flags: Flags) -> UnderlineKind {
  if flags.contains(Flags::UNDERCURL) {
    UnderlineKind::Curly
  } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
    UnderlineKind::Double
  } else if flags.contains(Flags::DOTTED_UNDERLINE) {
    UnderlineKind::Dotted
  } else if flags.contains(Flags::DASHED_UNDERLINE) {
    UnderlineKind::Dashed
  } else if flags.contains(Flags::UNDERLINE) {
    UnderlineKind::Single
  } else {
    UnderlineKind::None
  }
}
