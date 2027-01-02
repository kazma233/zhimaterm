//! ghostty 后端：libghostty-vt C 核心的适配层（ADR-051，ADR-078 修订）。
//!
//! C API 经本目录 [`vt`] 的仓内薄封装暴露；上游类型止步于本模块：
//! 共享层只认 [`TerminalCore`] 与 [`super`] 里的中性类型。ADR-078 后，
//! 编码（[`encode`]）、选区（[`selection`]）、搜索（[`search`]）都是
//! 核心原生路径，通知类 OSC（cwd / 通知 / 进度 / 语义提示 / 指针形状）
//! 全部经核心回调与核心状态读取；本文件只做桥接与事件翻译，不扫描
//! 字节流，也不有「与 alacritty 一致」的对齐逻辑。
//!
//! 与另外两个后端的两点结构差异：
//!
//! - **批量视口物化**。libghostty 的 `RenderState` 是一次 update 覆盖全部
//!   视口行的批量快照，与 `&self` 逐行读的接口形状相反；共享层的批量入口
//!   （[`TerminalCore::read_viewport`]）直接消费这个形状，本后端按核心的
//!   脏行增量物化进调用方缓冲（RN-01，ADR-078 修订 ADR-051）。
//!   `read_row` 只剩 `grid_ref` 逐格慢路径，供转录等非快照读者使用。
//!   同步输出（2026）期间画面定格：BSU 回调时刻抓一帧渲染态，之后不再
//!   更新，ESU 后恢复——不再按 BSU/ESU 切块喂字节（ADR-078 移除清单 9）。
//! - **回看偏移映射进视口**。`scroll` 直接移动 libghostty 的视口，
//!   `display_offset` 从它的滚动状态推导——「视口行」恰好就是当前正在
//!   看的行，批量物化才是整屏一致的。
//!
//! 已知有意分歧记录在 ADR-051（OSC 应答色、标题 reset 无事件）。

mod encode;
mod search;
mod selection;
mod vt;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ghostty_vt_sys::bindings as ffi;
use zhimaterm_base::input::{CellSide, KeyInput, MouseGesture};

use vt::ClipboardContent;
use vt::{
  CellIterator, Graphics, ImageIterator, Mode, PlacementMeta, RenderState, RowIterator, ScrollViewport, StyleColorRepr,
  Terminal, VtEvent, install_log_callback, install_png_decoder,
};

use super::{
  CellColor, ColorPalette, CursorState, GridCell, GridPoint, GridView, NamedSlot, RowBuffer, SelectionRange,
  ViewportFrame, pack_rgb,
};
use super::{TermModes, TerminalCore};
use crate::{
  CommandMark, CommandMarkKind, CompressionStep, CursorKind, ImageBitmap, ImageLayer, ImagePlacement, ImageSourceRect,
  MarkDirection, PointerShape, ProgressState, SearchDirection, SearchHighlight, SearchOutcome, SelectionKind,
  SnapshotError, TermRequest, UnderlineKind,
};

/// 同步输出的超时兜底（ADR-032）：kitty 协议推荐值，保留（总纲「保留」清单）。
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);

/// kitty 图像存储字节上限（ADR-065 修订 / ADR-078 / GX-07）：64 MiB。
const KITTY_IMAGE_STORAGE_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

/// 流续段跟踪上限（RS-04）：取核心 kitty APC 缓冲的默认上限（65 MiB，
/// apc.zig Protocol.defaultMaxBytes）——图像能传多大，序列就能停在哪里。
const CONTINUATION_MAX_BYTES: u64 = 65 * 1024 * 1024;

/// 追踪的 OSC 133 命令标记上限：超出即按核心的提示符行重对齐裁剪。
/// 导航只需要「上一个 / 下一个提示符」，千级足够覆盖任何可回看的历史。
const MAX_COMMAND_MARKS: usize = 1024;

/// 缓存的图像像素：`(image_id, generation)` 是缓存键，位图本体 Arc 共享。
#[derive(Debug)]
struct CachedImage {
  generation: u64,
  bitmap: Arc<crate::ImageBitmap>,
}

/// OSC 133 命令标记的追踪状态（CORE-24，nsgo commandTracker 同构）：
/// `line` 是「屏幕 + 滚动历史」行号；A/B/C/D 升格同一条标记，
/// [jump_mark](Self::jump_mark) 前按核心的提示符行重对齐。
#[derive(Default)]
struct CommandTracker {
  marks: Vec<CommandMark>,
  /// 是否有进行中的命令（A 已见、D 未到）。
  active: Option<usize>,
  /// 输入起始行（InputStart 的行号；命令文本从这一行读到 OutputStart 行）。
  input_line: Option<usize>,
  changed: bool,
}

/// ghostty 后端。
pub(super) struct GhosttyCore {
  terminal: Terminal,
  /// 渲染态：`cursor()` 是 `&self` 单查路径，用 RefCell；批量物化在
  /// `&mut self` 上直接取可变引用，不经过内部可变性。
  render: RefCell<RenderState>,
  row_iter: RowIterator,
  cell_iter: CellIterator,
  /// 视口图像放置迭代器（ADR-065）：attach 到渲染态后逐放置推进。
  image_iter: ImageIterator,
  /// 像素缓存：键 image_id，generation 一致直接复用，避免每帧整图拷贝。
  /// 存活集合随每次放置重读收敛（上限治理在核心，缓存只做镜像）。
  image_cache: HashMap<u32, CachedImage>,
  /// 上次读到的放置列表代数：一致则放置列表未变，沿用上一帧零重读。
  placements_generation: u64,
  /// 上次成功物化的尺寸：同步输出冻结期间尺寸不变才沿用渲染态（旧尺寸
  /// 的帧放不进新视口）。
  rendered_size: Cell<(usize, usize)>,
  /// 上次物化的回看偏移：偏移变化强制全量（视口行换页，增量无意义）。
  last_offset: Cell<usize>,
  /// 同步输出激活时刻（BSU）；None = 没有同步输出。
  sync_begin: Cell<Option<Instant>>,
  /// 当前格像素（鼠标编码几何与选区拖拽几何的输入）。
  cell_px: Cell<(u16, u16)>,
  columns: usize,
  rows: usize,
  /// 当前滚动历史上限：唯一状态源（上报核心原值，不钳制——CORE-27）。
  history: usize,
  palette: ColorPalette,
  requests: Vec<TermRequest>,
  /// 有效指针形状（OSC 22 与鼠标上报开关的合成，CORE-26）。
  pointer: Cell<PointerShape>,
  /// 已上报的指针形状（变化才发请求；None = 尚未上报过）。
  pointer_sent: Cell<Option<PointerShape>>,
  /// 鼠标上报是否开启（形状回落规则的输入，变化时重算有效形状）。
  mouse_tracking: Cell<bool>,
  /// KeyEncoder / MouseEncoder：模式随每次编码从核心同步。
  key_encoder: RefCell<vt::KeyEncoder>,
  mouse_encoder: RefCell<vt::MouseEncoder>,
  /// 指针按键是否按住（MouseEncoder 的 any_button_pressed 输入）。
  mouse_pressed: Cell<bool>,
  /// macOS ⌥ 语义（ADR-033）。
  option_as_alt: Cell<bool>,
  /// 当前搜索匹配（两条路径共用）：行号 + 起止列。
  search_current: Option<(i32, usize, usize)>,
  /// OSC 133 命令标记追踪。
  marks: CommandTracker,
  /// 选区手势（字段声明在 terminal 之后：Drop 顺序保证手势先于核心释放，
  /// 传 NULL 释放符合库契约）。
  gesture: vt::SelectionGesture,
  /// 本次按下是否是块选（rectangle 只属 drag 事件，按下时记住）。
  block_drag: Cell<bool>,
  /// 本次按下是否清掉了已有选区。单击档的按下不产选区，Ghostty 的单击
  /// 清除就发生在按下这一刻（nsgo 同款：按下出选区则安装，否则清空）；
  /// 松开时把它作为「确实清除过」报给调用方。
  press_cleared: Cell<bool>,
}

impl GhosttyCore {
  /// 构造失败用 panic 表达（另两个后端构造不可失败）：核心初始化失败时
  /// 没有可降级的形态，会话线程也无优雅出口，静默吞掉只会得到不可用
  /// 的终端——这是与 refresh「不 panic」纪律的有意分歧。
  pub(super) fn new(columns: usize, lines: usize, history: usize) -> Self {
    // 进程级钩子先于任何终端：PNG 解码器装好，核心才认 kitty 图像的 PNG 传输；
    // 日志回调装好后，核心的 error/warn 才进入进程诊断日志（ADR-068）。
    install_png_decoder();
    install_log_callback();
    let mut terminal = Terminal::new(
      columns.min(u16::MAX as usize) as u16,
      lines.min(u16::MAX as usize) as u16,
      // 字节上限不设瓶颈：行数上限才是治理口径；上限先到者生效，
      // usize::MAX 等于按行数治理
      usize::MAX,
    )
    .expect("libghostty-vt 初始化失败");
    terminal
      .set_scrollback_max_lines(Some(history))
      .expect("设置滚动历史上限失败");
    // DA1/DA2/DA3 按核心默认自报（vt.rs ghostty_default_device_attributes），
    // 不再对齐 alacritty 的 VT102 声明（ADR-060 步骤 1b：上游差异原样暴露）
    //
    // resize 回拉（CORE-28 / D5）：Windows 关（ConPTY 自带一屏回拉，核心
    // 再拉只会重复）；其他平台取核心默认（开），不再显式设置。
    #[cfg(windows)]
    let _ = terminal.set_resize_pull_scrollback(false);
    // APC 自定义字形协议维持关闭：它改变格子字形绘制，本仓渲染路径不
    // 消费其状态。它与 kitty 图像协议无关——图像由存储上限治理（ADR-065）
    let _ = terminal.set_glyph_protocol_enabled(false);
    // 图像存储上限 64 MiB（D9 / GX-07）；介质默认只开直传（本地会话由
    // worker 经 set_kitty_image_media 放开 file/temp/shared）
    let _ = terminal.set_kitty_image_storage_limit(Some(KITTY_IMAGE_STORAGE_LIMIT_BYTES));
    // 流续段跟踪（RS-04）：输出停在半个序列里时快照仍可导出
    let _ = terminal.set_continuation_max_bytes(CONTINUATION_MAX_BYTES);
    let mut render = RenderState::new().expect("libghostty-vt 渲染状态初始化失败");
    // BSU 现场抓帧（CORE-29）：回调经 Shared 里的裸指针 update 渲染态
    terminal.attach_render_callback(render.as_mut_ptr());
    let row_iter = RowIterator::new().expect("libghostty-vt 行迭代器初始化失败");
    let cell_iter = CellIterator::new().expect("libghostty-vt 格迭代器初始化失败");
    let image_iter = ImageIterator::new().expect("libghostty-vt 图像迭代器初始化失败");
    let key_encoder = vt::KeyEncoder::new().expect("libghostty-vt 键编码器初始化失败");
    let mouse_encoder = vt::MouseEncoder::new().expect("libghostty-vt 鼠标编码器初始化失败");
    let gesture = vt::SelectionGesture::new().expect("libghostty-vt 选区手势初始化失败");
    Self {
      terminal,
      render: RefCell::new(render),
      row_iter,
      cell_iter,
      image_iter,
      image_cache: HashMap::new(),
      placements_generation: 0,
      rendered_size: Cell::new((0, 0)),
      last_offset: Cell::new(0),
      sync_begin: Cell::new(None),
      cell_px: Cell::new((0, 0)),
      columns,
      rows: lines,
      history,
      palette: ColorPalette::new(),
      requests: Vec::new(),
      pointer: Cell::new(PointerShape::Text),
      pointer_sent: Cell::new(Some(PointerShape::Text)),
      mouse_tracking: Cell::new(false),
      key_encoder: RefCell::new(key_encoder),
      mouse_encoder: RefCell::new(mouse_encoder),
      mouse_pressed: Cell::new(false),
      option_as_alt: Cell::new(false),
      search_current: None,
      marks: CommandTracker::default(),
      gesture,
      block_drag: Cell::new(false),
      press_cleared: Cell::new(false),
    }
  }

  /// 从核心二进制快照构造 ghostty 后端（RS-06–11 的恢复入口）。顺序固定：
  /// 解码（边读边压 + 64 MiB 图像上限）→ 装本仓选项与回调 → 按当前设置
  /// 设历史上限 → 丢流续段 → 出备用屏 → 主屏推入历史 + 分界行 → 复位
  /// 模式与光标 → resize 到可信尺寸。文件头校验在模型层（阶段 2 落盘
  /// 管线），这里只吃快照字节。`divider` 是分界行文本，`geometry` 是
  /// 调用方给的可信尺寸。
  pub(super) fn restore_from_snapshot(
    snapshot: &[u8],
    columns: usize,
    lines: usize,
    cell_width: u16,
    cell_height: u16,
    history: usize,
    divider: &str,
  ) -> Result<Self, SnapshotError> {
    install_png_decoder();
    install_log_callback();
    let decoder = vt::SnapshotDecoder::new(snapshot).map_err(|_| SnapshotError::Invalid)?;
    // 解码器选项只能在解码开始前设置（RS-20 边读边压 + 图像上限）
    let compress = true;
    let limit = KITTY_IMAGE_STORAGE_LIMIT_BYTES;
    decoder
      .set(
        ffi::SnapshotDecoderOption::GHOSTTY_SNAPSHOT_DECODER_OPT_COMPRESS_HISTORY,
        &compress,
      )
      .map_err(|_| SnapshotError::Invalid)?;
    decoder
      .set(
        ffi::SnapshotDecoderOption::GHOSTTY_SNAPSHOT_DECODER_OPT_KITTY_IMAGE_STORAGE_LIMIT,
        &limit,
      )
      .map_err(|_| SnapshotError::Invalid)?;
    let terminal = decoder.decode().map_err(|_| SnapshotError::Invalid)?;
    Self::reshape_restored(terminal, columns, lines, cell_width, cell_height, history, divider)
  }

  /// 恢复整形（RS-07/09/10/11/12）：装本仓选项与回调 → 历史上限 → 丢流
  /// 续段 → 出备用屏 → 主屏推入历史 + 分界行 → 复位模式与光标 → resize。
  /// 整形字节由核心自己解释，宿主不直接改网格；期间不外泄（不写 PTY、
  /// 不发事件——事件排空丢弃）。
  fn reshape_restored(
    mut terminal: Terminal,
    columns: usize,
    lines: usize,
    cell_width: u16,
    cell_height: u16,
    history: usize,
    divider: &str,
  ) -> Result<Self, SnapshotError> {
    // 本仓选项按生产构造同款装到换入的模型上。解码器默认关闭续段跟踪
    // （bindings 文档：恢复出的终端 CONTINUATION_MAX_BYTES 为零），不显式
    // 打开的话恢复过的会话再落盘就导不出停在半个序列里的输出（RS-04）
    #[cfg(windows)]
    let _ = terminal.set_resize_pull_scrollback(false);
    let _ = terminal.set_glyph_protocol_enabled(false);
    let _ = terminal.set_kitty_image_storage_limit(Some(KITTY_IMAGE_STORAGE_LIMIT_BYTES));
    let _ = terminal.set_scrollback_max_lines(Some(history));
    let _ = terminal.set_mode_default(Mode::GRAPHEME_CLUSTER, true);
    let _ = terminal.set_continuation_max_bytes(CONTINUATION_MAX_BYTES);
    // 丢流续段（RS-11）：喂 CAN 结束任何未完成序列，旧程序的半个 OSC
    // 不会接上新程序的输出。CAN 只清掉当前这一个续段，跟踪本身保持开
    terminal.vt_write(&[0x18]);
    // 出备用屏（RS-10）：旧程序的备用屏状态不带入新会话
    let _ = terminal.set_mode(Mode::ALT_SCREEN, false);
    let _ = terminal.set_mode(Mode::ALT_SCREEN_SAVE, false);
    let _ = terminal.set_mode(Mode::ALT_SCREEN_LEGACY, false);

    // 模式复位（RS-10）：DECSTR 软复位（光标样式/颜色/可见性/DECOM 等
    // 回默认），再显式清旧程序可能留下的状态——DECAWM 恢复开、原点 /
    // 插入 / 应用小键盘 / 图形字符集 / 滚动区域 / 鼠标编码与上报 / 括号
    // 粘贴 / 同步输出 / 2027 之外的模式回默认；kitty flag 全弹出（CSI < u）
    // 与 modifyOtherKeys 复位（CSI > 0 m）。2031 是本仓消费的上报模式，
    // 不动。
    let reset = concat!(
      "\x1b[!p",                  // DECSTR
      "\x1b[?7h",                 // DECAWM 恢复开
      "\x1b[?6l",                 // DECOM 关
      "\x1b[4l",                  // IRM（插入）关
      "\x1b>",                    // DECKPAM 关（应用小键盘 → numeric）
      "\x1b(B\x1b)B\x1b*F\x1b+F", // G0–G3 回 ASCII
      "\x1b[r",                   // 滚动区域全屏
      "\x1b[?25h",                // 光标可见
      "\x1b[?1l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\x1b[?1007l\x1b[?2004l\x1b[?2026l",
      "\x1b[<u",  // kitty 键盘 flag 全弹出
      "\x1b[>0m", // modifyOtherKeys → legacy
    );
    terminal.vt_write(reset.as_bytes());

    // 主屏推入滚动历史 + 分界行 + 光标复位（RS-07）：普通 VT 字节，核心
    // 自己解释。滚动送进历史的是顶行，所以分界行要写在**首行**：
    // `CSI {lines}S` 把整屏推入历史 → 回首行写暗淡分界行 → 再滚一行，
    // 分界行成为最新的历史行、视口补进一个空行 → `CSI H` 回左上。写在
    // 末行再滚整屏会把末行上方的空行先于分界行送进历史，旧内容与分界行
    // 之间夹着一屏空白。写入期间关掉自动换行：窄终端下分界行不会折到
    // 第二行而留在视口里。
    //
    // 推入的行数必须是**落盘时的**屏高：此时终端还没 resize 到可信尺寸，
    // 用可信行数推屏的话，落盘行数多于可信行数时多出来的旧内容会留在
    // 屏上、分界行后面拼着旧程序的尾巴（RS-07/RS-09）。
    let snapshot_lines = terminal.rows().unwrap_or(lines).max(1);
    let reshape = format!("\x1b[{snapshot_lines}S\x1b[H\x1b[?7l\x1b[2m{divider}\x1b[0m\x1b[?7h\x1b[1S\x1b[H");
    terminal.vt_write(reshape.as_bytes());

    // 事件排空丢弃（RS-12）：整形产生的标题 / pwd / 应答不外泄
    terminal.events().for_each(|_| {});

    let render = RenderState::new().map_err(|_| SnapshotError::Failed)?;
    let row_iter = RowIterator::new().map_err(|_| SnapshotError::Failed)?;
    let cell_iter = CellIterator::new().map_err(|_| SnapshotError::Failed)?;
    let image_iter = ImageIterator::new().map_err(|_| SnapshotError::Failed)?;
    let key_encoder = vt::KeyEncoder::new().map_err(|_| SnapshotError::Failed)?;
    let mouse_encoder = vt::MouseEncoder::new().map_err(|_| SnapshotError::Failed)?;
    let gesture = vt::SelectionGesture::new().map_err(|_| SnapshotError::Failed)?;
    let mut core = Self {
      terminal,
      render: RefCell::new(render),
      row_iter,
      cell_iter,
      image_iter,
      image_cache: HashMap::new(),
      placements_generation: 0,
      rendered_size: Cell::new((0, 0)),
      last_offset: Cell::new(0),
      sync_begin: Cell::new(None),
      cell_px: Cell::new((cell_width, cell_height)),
      columns,
      rows: lines,
      history,
      palette: ColorPalette::new(),
      requests: Vec::new(),
      pointer: Cell::new(PointerShape::Text),
      pointer_sent: Cell::new(Some(PointerShape::Text)),
      mouse_tracking: Cell::new(false),
      key_encoder: RefCell::new(key_encoder),
      mouse_encoder: RefCell::new(mouse_encoder),
      mouse_pressed: Cell::new(false),
      option_as_alt: Cell::new(false),
      search_current: None,
      marks: CommandTracker::default(),
      gesture,
      block_drag: Cell::new(false),
      press_cleared: Cell::new(false),
    };
    // resize 到可信尺寸（RS-09）：按核心对真实会话做同样 resize 的语义
    core.resize(columns, lines, cell_width, cell_height);
    core.refresh_palette();
    Ok(core)
  }

  // ---------- 搜索（CORE-16–18） ----------

  /// 字面量搜索：库 Search。feed/tick 在本调用内跑完并留有步数上限；
  /// 导航与正则路径同一规则（[`Self::search_origin`]）：有当前匹配就从它
  /// 的边界续搜，没有才从视口上/下缘起——两套引擎的连续导航行为一致。
  fn search_literal(&mut self, pattern: &str, direction: SearchDirection) -> SearchOutcome {
    let Ok(mut search) = vt::CoreSearch::new(&self.terminal) else {
      // 搜索引擎建不起来不等于「无匹配」：保留当前匹配，只记日志
      log::warn!(target: "ghostty", "core_search_new_failed");
      return SearchOutcome::NoMatch;
    };
    search.set_needle(Some(pattern));
    // 先 feed 对账再推进（CORE-20）：complete 只代表「上次 feed 时已扫完」，
    // 输出到达后状态仍是陈旧的 complete，不会再报 FEED_REQUIRED——核心的
    // run 便捷入口同样是先 feed 再 tick。tick 纯计算，feed 读终端，状态
    // 逐帧收敛；本调用内推进到完成或步数上限（上限防极端历史卡死调用）。
    // feed/tick 失败说明核心侧已不可用，与「没有命中」分开：只记日志
    if search.feed().is_err() {
      log::warn!(target: "ghostty", "core_search_feed_failed");
      return SearchOutcome::NoMatch;
    }
    for _ in 0..100_000 {
      let Ok(status) = search.tick() else {
        log::warn!(target: "ghostty", "core_search_tick_failed");
        return SearchOutcome::NoMatch;
      };
      if status == ffi::SearchStatus::FEED_REQUIRED && search.feed().is_err() {
        log::warn!(target: "ghostty", "core_search_feed_failed");
        return SearchOutcome::NoMatch;
      }
      if status == ffi::SearchStatus::COMPLETE {
        break;
      }
    }
    // 读全部命中的行列区间；核心查询失败与「没有命中」分开处理
    let Ok(matches) = search.matches() else {
      log::warn!(target: "ghostty", "core_search_matches_failed");
      return SearchOutcome::NoMatch;
    };
    let total = matches.len();
    if total == 0 {
      self.search_current = None;
      return SearchOutcome::NoMatch;
    }
    let terminal = &self.terminal;
    let ranges: Vec<(i32, usize, usize)> = matches
      .iter()
      .filter_map(|selection| selection::match_of(terminal, selection))
      .collect();
    // 目标 = 阅读顺序（行、列）里起点（含）之后（向前）或之前（含）
    // 的第一处；没有则回绕到另一端的第一个（打转）。起点行按列比较
    // （起点格本身算命中，与正则路径的 qualifies 同口径），其余行按
    // 行号比较——起点已经排在上一处命中之后，不会回头撞上它。
    let origin = self.search_origin(direction);
    let forward = direction == SearchDirection::Forward;
    let after = |line: i32, column: usize| {
      if line != origin.line {
        return if forward {
          line > origin.line
        } else {
          line < origin.line
        };
      }
      if forward {
        column >= origin.column
      } else {
        column <= origin.column
      }
    };
    let found = if forward {
      ranges
        .iter()
        .filter(|(line, column, _)| after(*line, *column))
        .min_by_key(|(line, column, _)| (*line, *column))
        // 回绕：起点之前没有了，回到阅读顺序最早的一处
        .or_else(|| ranges.iter().min_by_key(|(line, column, _)| (*line, *column)))
    } else {
      ranges
        .iter()
        .filter(|(line, column, _)| after(*line, *column))
        .max_by_key(|(line, column, _)| (*line, *column))
        // 回绕：起点之后没有了，回到最新的一处
        .or_else(|| ranges.iter().max_by_key(|(line, column, _)| (*line, *column)))
    };
    let Some(found) = found else {
      self.search_current = None;
      return SearchOutcome::NoMatch;
    };
    let (line, start_column, end_column) = *found;
    self.scroll_match_into_view(line);
    self.search_current = Some((line, start_column, end_column));
    SearchOutcome::Matched { line, total }
  }

  /// 正则扩展搜索（CORE-18）：应用层逐行扫描（正则 / 区分大小写语义）。
  fn search_regex(&mut self, pattern: &str, direction: SearchDirection) -> SearchOutcome {
    let Ok(regex) = search::compile(pattern) else {
      self.search_current = None;
      return SearchOutcome::InvalidPattern;
    };
    let forward = direction == SearchDirection::Forward;
    let origin = self.search_origin(direction);
    let Some(found) = search::next_match(self, &regex, origin, forward) else {
      self.search_current = None;
      return SearchOutcome::NoMatch;
    };
    self.scroll_match_into_view(found.line);
    self.search_current = Some((found.line, found.start_column, found.end_column));
    let total = search::count_matches(self, &regex);
    SearchOutcome::Matched {
      line: found.line,
      total,
    }
  }

  /// 本次扩展搜索的起点：有当前匹配就从它的边界继续（匹配贴行尾/行首
  /// 时越到相邻行，导航不打转），没有则从视口上/下缘起。
  fn search_origin(&self, direction: SearchDirection) -> GridPoint {
    let display_offset = self.offset_value() as i32;
    let last_column = self.columns.saturating_sub(1);
    match (self.search_current, direction) {
      (Some((line, _, end_column)), SearchDirection::Forward) => {
        if end_column >= last_column {
          GridPoint::new(line + 1, 0)
        } else {
          GridPoint::new(line, end_column + 1)
        }
      }
      (Some((line, start_column, _)), SearchDirection::Backward) => {
        if start_column == 0 {
          GridPoint::new(line - 1, last_column)
        } else {
          GridPoint::new(line, start_column - 1)
        }
      }
      (None, SearchDirection::Forward) => GridPoint::new(-display_offset, 0),
      (None, SearchDirection::Backward) => GridPoint::new(self.rows as i32 - 1 - display_offset, last_column),
    }
  }

  /// 把匹配行滚进视口：屏内不动，历史深处对齐到视口中部。
  fn scroll_match_into_view(&mut self, line: i32) {
    let display_offset = self.offset_value() as i32;
    if (0..self.rows as i32).contains(&(line + display_offset)) {
      return;
    }
    let target = (self.rows as i32 / 2) - line;
    let clamped = target.clamp(0, self.history_value() as i32);
    let delta = clamped - display_offset;
    if delta != 0 {
      self
        .terminal
        .scroll_viewport(ScrollViewport::Delta(-i64::from(delta) as isize));
    }
  }

  // ---------- 行读取的慢路径（非快照读者） ----------

  /// grid_ref 寻址的一格：越出视口的行（选择/搜索/转录的低频路径）逐格读。
  fn grid_ref_cell(&self, point: ffi::Point) -> GridCell {
    let Ok(grid_ref) = self.terminal.grid_ref(point) else {
      return GridCell::blank();
    };
    let Ok(cell) = grid_ref.cell() else {
      return GridCell::blank();
    };
    let Ok(style) = grid_ref.style() else {
      return GridCell::blank();
    };
    let has_text = vt::cell_has_text(cell).unwrap_or(false);
    let mut text = String::new();
    if has_text {
      let mut codepoints = [char::MAX; 8];
      match grid_ref.graphemes(&mut codepoints) {
        Ok(len) => text.extend(codepoints.iter().take(len)),
        // 超长簇（带肤色/性别修饰的组合 emoji 可到 9+ 码点）按协议
        // 回带的所需容量扩容重试，与渲染路径 graphemes_utf8 同款；
        // 不重试的话慢路径会把长簇渲染成空白
        Err(vt::VtError::OutOfSpace { required }) => {
          let mut grown = vec![char::MAX; required];
          if let Ok(len) = grid_ref.graphemes(&mut grown) {
            text.extend(grown.iter().take(len));
          }
        }
        Err(_) => {}
      }
    }
    let link = (vt::cell_has_hyperlink(cell).unwrap_or(false))
      .then(|| hyperlink_of(&grid_ref))
      .flatten();
    let foreground = style_color(style.fg_color, NamedSlot::Foreground);
    let background = if has_text {
      style_color(style.bg_color, NamedSlot::Background)
    } else {
      match cell_background(cell) {
        Ok(Some(color)) => color,
        Ok(None) => style_color(style.bg_color, NamedSlot::Background),
        Err(_) => return GridCell::blank(),
      }
    };
    convert_cell_parts(cell, &style, foreground, background, &text, link)
  }

  // ---------- 状态推导 ----------

  /// 回看偏移：视口起点距滚动区底部的行数，滚动状态的权威值。底部锚定
  /// （最新输出）时为 0。
  fn offset_value(&self) -> usize {
    let Ok(scrollbar) = self.terminal.scrollbar() else {
      return 0;
    };
    scrollbar
      .total
      .saturating_sub(scrollbar.len)
      .saturating_sub(scrollbar.offset) as usize
  }

  /// 滚动历史行数。备用屏没有历史。
  ///
  /// libghostty 按页粒度修剪历史，实际保留行数几乎总是略高于配置上限
  /// （通常多出几十到一百多行）。CORE-27 后上报核心原值、不再钳回配置
  /// 上限——多出的内容可回看，这是上限为估计值的既定口径。
  fn history_value(&self) -> usize {
    if self.on_alt_screen() {
      return 0;
    }
    self.terminal.scrollback_rows().unwrap_or(0)
  }

  fn mode_flag(&self, mode: Mode) -> bool {
    self.terminal.mode(mode).unwrap_or(false)
  }

  /// 快照是否需要提示视图「按键必须交 worker 编码」。
  ///
  /// FFI 只暴露 kitty flags，modifyOtherKeys 没有 TerminalData 读取项；
  /// 这里复用生产 KeyEncoder 对一个固定按键的编码结果来观察当前策略，
  /// 不缓存第二份模式，也不产出真实输入。Ctrl+Shift+C 在 legacy 下是
  /// 控制字节，kitty flags 非零走 CSI u，modifyOtherKeys state 2 走
  /// CSI 27;6;99~——是否以 `ESC [` 开头足以判定任一增强编码生效。
  fn enhanced_keyboard_encoding_active(&self) -> bool {
    let mut encoder = self.key_encoder.borrow_mut();
    if encoder.sync(&self.terminal, self.option_as_alt.get()).is_err() {
      return false;
    }
    let probe = KeyInput {
      key: "c".into(),
      key_char: None,
      control: true,
      alt: false,
      shift: true,
    };
    matches!(
      encode::encode_key(&mut encoder, &probe),
      Ok(Some(bytes)) if bytes.starts_with(b"\x1b[")
    )
  }

  /// 是否在备用屏：三个入口模式（47 / 1047 / 1049）任一开启都算「前台
  /// 是全屏程序」——只查 1047 会漏掉 1049（vim 等的常态入口）。本模块
  /// 所有备用屏判定都走这一处，口径不分叉。
  fn on_alt_screen(&self) -> bool {
    self.mode_flag(Mode::ALT_SCREEN) || self.mode_flag(Mode::ALT_SCREEN_LEGACY) || self.mode_flag(Mode::ALT_SCREEN_SAVE)
  }

  /// 指针形状的默认规则（CORE-26）：鼠标上报开启时为默认箭头，否则为
  /// 文本光标。
  fn default_pointer(&self) -> PointerShape {
    if self.mouse_tracking.get() {
      PointerShape::Default
    } else {
      PointerShape::Text
    }
  }

  /// 同步指针形状（CORE-26）：程序经 OSC 22 请求的形状读核心自记的值
  /// （核心在 OSC 22 / RIS 时自己更新），鼠标上报开启时优先回落箭头
  /// ——上报开启时指针形状由宿主语义决定，程序的请求让位。有效形状
  /// 变化才发请求（快照不携带指针形状，事件面是唯一出口）。
  fn sync_pointer(&mut self) {
    let tracking = self.terminal.mouse_tracking().unwrap_or(false);
    let requested = self.terminal.mouse_shape().unwrap_or(ffi::MouseShape::TEXT);
    self.mouse_tracking.set(tracking);
    self.pointer.set(if tracking {
      self.default_pointer()
    } else {
      pointer_of(requested)
    });
    let shape = self.pointer.get();
    if self.pointer_sent.get() != Some(shape) {
      self.pointer_sent.set(Some(shape));
      self.requests.push(TermRequest::PointerShape(shape));
    }
  }

  /// 视口整帧拼成文本（测试的画面断言用）。
  #[cfg(test)]
  fn viewport_text(&mut self) -> String {
    let mut frame = ViewportFrame::new();
    self.read_viewport(&mut frame);
    frame
      .rows
      .iter()
      .map(|row| {
        let mut text = String::new();
        for cell in super::display_cells(&row.cells) {
          text.push(cell.1.c);
        }
        text.trim_end().to_owned()
      })
      .collect::<Vec<_>>()
      .join("\n")
  }

  /// 指针格的表面像素位置（手势事件的 position 选项输入）。本仓的接口
  /// 给的是「格 + 左右半边」（[`CellSide`]），库的手势吃的是像素：Left
  /// 取格左缘（不含入本格，选区止于前一格），Right 取格内 75%——越过
  /// 库的列含入阈值（格宽 60%），本格被含入。这是本仓选区的含入口径，
  /// 不是在模拟另一个后端的手感；纵向取格中心（行的含入由 pin 决定）。
  fn pointer_position(&self, column: usize, row: usize, side: CellSide) -> ffi::SurfacePosition {
    let (cell_width, cell_height) = self.cell_px.get();
    let fraction = match side {
      CellSide::Left => 0.0,
      CellSide::Right => 0.75,
    };
    ffi::SurfacePosition {
      x: f64::from(cell_width.max(1)) * (column.min(u16::MAX as usize) as f64 + fraction),
      y: f64::from(cell_height.max(1)) * (row.min(u16::MAX as usize) as f64 + 0.5),
    }
  }

  /// 把程序经 OSC 改写过的颜色槽取出来：只留与核心默认值不同的槽位，
  /// 其余槽位由主题解析（主题是「语义色 → RGB」的基线，改写槽是程序
  /// 的显式覆盖——两者是叠加关系，不是谁镜像谁）。
  ///
  /// 读取失败不可能发生（句柄有效、tag 是绑定内常量，失败即绑定与库
  /// 错位，vt.rs 同款口径断言暴露）——静默回退会把「读不到」当成「程序
  /// 未设置」，程序显式改写的颜色就此丢失。
  fn refresh_palette(&mut self) {
    let effective = self
      .terminal
      .color_palette()
      .expect("color_palette 读取失败：绑定与库错位");
    let default = self
      .terminal
      .default_color_palette()
      .expect("default_color_palette 读取失败：绑定与库错位");
    for index in 0..256 {
      let rgb = effective[index];
      self.palette.indexed[index] = (rgb != default[index]).then(|| rgb_to_u32(rgb));
    }
    // fg/bg/cursor 的查询值是 Option（None = 核心未设置，跟随调色板）；
    // Option 的 Err 同上断言，不能与 Ok(None) 合流
    let read = |color: vt::VtResult<Option<ffi::ColorRgb>>| color.expect("颜色槽读取失败：绑定与库错位");
    let slot = |effective: Option<_>, default: Option<_>| match (effective, default) {
      (Some(e), Some(d)) if e != d => Some(rgb_to_u32(e)),
      _ => None,
    };
    self.palette.foreground = slot(read(self.terminal.fg_color()), read(self.terminal.default_fg_color()));
    self.palette.background = slot(read(self.terminal.bg_color()), read(self.terminal.default_bg_color()));
    self.palette.cursor = slot(
      read(self.terminal.cursor_color()),
      read(self.terminal.default_cursor_color()),
    );
  }

  /// 取走事件并翻译成中性请求。RenderHold 顺带管理同步输出状态。
  fn drain_events(&mut self) {
    // drain 借用 self.terminal，先收进 Vec 再逐个处理
    for event in self.terminal.events().collect::<Vec<_>>() {
      match event {
        // 核心自答的查询应答（DA/DSR/OSC 颜色/尺寸/XTVERSION）原样直通：
        // 应答字节由各后端原生产生（ADR-060 步骤 1c），不拦截不重拼
        VtEvent::PtyWrite(bytes) => self
          .requests
          .push(TermRequest::PtyWrite(String::from_utf8_lossy(&bytes).into_owned())),
        VtEvent::Bell => self.requests.push(TermRequest::Bell),
        VtEvent::TitleChanged(title) => self.requests.push(TermRequest::Title(title)),
        VtEvent::ClipboardWrite(contents) => {
          if let Some(text) = clipboard_text(&contents) {
            self.requests.push(TermRequest::ClipboardStore(text));
          }
        }
        // BSU 的帧已在回调现场抓取（Shared.render 路径）；这里只记
        // 冻结起点与尺寸——drain 时核心已含 BSU 之后的字节，再 update
        // 会把定格帧刷掉（CORE-29 回归）。ESU：解冻，下一次物化放出
        // 缓冲的内容。
        VtEvent::RenderHold(true) => {
          self.sync_begin.set(Some(Instant::now()));
          self.rendered_size.set((self.columns, self.rows));
        }
        VtEvent::RenderHold(false) => self.sync_begin.set(None),
        // OSC 7（CORE-21）：核心 PWD 是权威值，直接出请求
        VtEvent::PwdChanged(pwd) => {
          if let Some(path) = zhimaterm_base::cwd_uri::parse_cwd_uri(&pwd) {
            self.requests.push(TermRequest::Cwd(path));
          }
        }
        // OSC 9 / 777（CORE-22）
        VtEvent::DesktopNotification { title, body } => {
          self.requests.push(TermRequest::Notify { title, body });
        }
        // OSC 9;4（CORE-23）
        VtEvent::ProgressReport { state, percent } => {
          self.requests.push(TermRequest::Progress(match state {
            vt::ProgressState::Remove => ProgressState::Remove,
            vt::ProgressState::Set => ProgressState::Set { percent },
            vt::ProgressState::Error => ProgressState::Error { percent },
            vt::ProgressState::Indeterminate => ProgressState::Indefinite,
            vt::ProgressState::Pause => ProgressState::Pause { percent },
          }));
        }
        // OSC 133（CORE-24）：升格当前标记并在事件后刷新标记列表
        VtEvent::SemanticPrompt(event) => self.apply_semantic_prompt(event),
        // RIS（CORE-26）：指针形状由核心回到 TEXT，下一次 sync_pointer 读到
        VtEvent::Reset => {}
      }
    }
    // 标记列表在事件后统一刷新（一批事件只发一次）
    if self.marks.changed {
      self.marks.changed = false;
      self
        .requests
        .push(TermRequest::CommandMarks(self.marks.marks.clone().into()));
    }
    self.sync_pointer();
  }

  /// OSC 133 语义提示 → 标记升格（CORE-24）。行号 = 滚动历史 + 光标行
  /// （屏幕 + 滚动历史坐标）；备用屏期间 shell 集成不产出标记。
  fn apply_semantic_prompt(&mut self, event: vt::SemanticPromptEvent) {
    if self.on_alt_screen() {
      return;
    }
    let row = event.row;
    let tracker = &mut self.marks;
    match event.kind {
      vt::SemanticKind::PromptStart => {
        let mark = CommandMark {
          line: row,
          kind: CommandMarkKind::PromptStart,
          command: None,
          exit_code: None,
        };
        // 同行重复的 A 是重绘，不新建（nsgo 同款去重）
        if tracker
          .marks
          .last()
          .is_some_and(|last| last.kind == CommandMarkKind::PromptStart && last.line == row)
        {
          tracker.marks.last_mut().unwrap().line = row;
        } else {
          tracker.marks.push(mark);
          tracker.active = Some(tracker.marks.len() - 1);
        }
        tracker.changed = true;
      }
      vt::SemanticKind::InputStart => {
        tracker.input_line = Some(row);
        if let Some(active) = tracker.active {
          tracker.marks[active].kind = CommandMarkKind::InputStart;
          tracker.changed = true;
        }
      }
      vt::SemanticKind::OutputStart => {
        // 没有进行中的命令（B/C 先于 A 到达）就没有命令文本可提取
        let Some((input_line, prompt_line)) = self.active_mark_lines() else {
          return;
        };
        // C 的 cmdline（核心解码）优先；没带时读 B–C 区间的输入格文本
        let command = if event.command.is_empty() {
          self.command_text(input_line.unwrap_or(prompt_line), row)
        } else {
          event.command.clone()
        };
        let tracker = &mut self.marks;
        if let Some(active) = tracker.active {
          tracker.marks[active].kind = CommandMarkKind::CommandStart;
          tracker.marks[active].command = Some(Arc::from(command));
          tracker.changed = true;
        }
        tracker.input_line = None;
      }
      vt::SemanticKind::CommandEnd => {
        let Some((input_line, prompt_line)) = self.active_mark_lines() else {
          return;
        };
        let existing = self
          .marks
          .active
          .and_then(|active| self.marks.marks.get(active))
          .and_then(|mark| mark.command.clone())
          .filter(|text| !text.is_empty());
        let command = existing.unwrap_or_else(|| Arc::from(self.command_text(input_line.unwrap_or(prompt_line), row)));
        let tracker = &mut self.marks;
        if let Some(active) = tracker.active.take() {
          tracker.marks[active].kind = CommandMarkKind::CommandEnd;
          tracker.marks[active].exit_code = event.exit_code;
          tracker.marks[active].command = Some(command);
          tracker.changed = true;
        }
        tracker.input_line = None;
      }
    }
    if self.marks.marks.len() > MAX_COMMAND_MARKS {
      self.sync_marks();
    }
  }

  /// 进行中命令的（输入起始行，提示符行）：没有活动标记时为 None。
  fn active_mark_lines(&self) -> Option<(Option<usize>, usize)> {
    let tracker = &self.marks;
    tracker
      .active
      .and_then(|active| tracker.marks.get(active))
      .map(|mark| (tracker.input_line, mark.line))
  }

  /// 标记行号按核心的提示符行重对齐（UX-42）：reflow、历史裁剪与清屏
  /// 之后，追踪的行号会漂移；核心按行持有 OSC 133 提示符语义，按它
  /// 重新赋行号，数量对齐时按 nsgo syncMarks 的「从头部丢弃」规则。
  fn sync_marks(&mut self) {
    let total = self.terminal.scrollback_rows().unwrap_or(0) + self.rows;
    let mut prompt_rows = Vec::new();
    for y in 0..total {
      if self.row_is_prompt(y) {
        prompt_rows.push(y);
      }
    }
    let tracker = &mut self.marks;
    if prompt_rows.is_empty() {
      // 没有可对齐的提示符行：清空。列表本来为空时不算变化，不给下一帧
      // 排一个空的 CommandMarks 事件（UX-41 的跳转是无动作）
      if !tracker.marks.is_empty() || tracker.active.is_some() {
        tracker.changed = true;
      }
      tracker.marks.clear();
      tracker.active = None;
      return;
    }
    if tracker.marks.len() > prompt_rows.len() {
      let drop = tracker.marks.len() - prompt_rows.len();
      tracker.marks.drain(..drop);
      if let Some(active) = tracker.active {
        tracker.active = active.checked_sub(drop).or(None);
      }
    }
    let offset = prompt_rows.len().saturating_sub(tracker.marks.len());
    for (index, mark) in tracker.marks.iter_mut().enumerate() {
      mark.line = prompt_rows[offset + index];
    }
    tracker.changed = true;
  }

  /// 提取命令文本（CORE-24）：读 [start..=end] 行区间里语义标记为
  /// input 的格（OSC 133 B–C 区间由核心逐格打标），跳过占位格拼文本；
  /// 每行裁掉行尾空白后按行拼接。行号是「屏幕 + 滚动历史」坐标，换算
  /// 成锚定行号后走 read_row 慢路径。
  fn command_text(&self, start: usize, end: usize) -> String {
    let scrollback = self.terminal.scrollback_rows().unwrap_or(0);
    let mut text = String::new();
    let mut buffer = RowBuffer::default();
    for row in start.min(end)..=end.max(start) {
      let anchored = row as i32 - scrollback as i32;
      if !self.line_in_range(anchored) {
        continue;
      }
      self.read_row(anchored, &mut buffer);
      let mut line = String::new();
      for (column, buffer_cell) in super::display_cells(&buffer.cells) {
        // 寻址与 read_row 同源：`row` 是「屏幕 + 滚动历史」行号，历史行必须走
        // HISTORY 坐标——按活动屏坐标查会越界而整行读空
        let column = column.min(u16::MAX as usize) as u16;
        let point = if anchored < 0 {
          vt::point_history(column, row.min(u32::MAX as usize) as u32)
        } else {
          vt::point_active(column, anchored as u32)
        };
        let Ok(cell_raw) = self.terminal.grid_ref(point) else {
          continue;
        };
        let Ok(cell) = cell_raw.cell() else {
          continue;
        };
        if vt::cell_semantic_content(cell) == Ok(ffi::CellSemanticContent::GHOSTTY_CELL_SEMANTIC_INPUT)
          && let Ok(has) = vt::cell_has_text(cell)
          && has
        {
          line.push(buffer_cell.c);
          if let Some(zerowidth) = &buffer_cell.zerowidth {
            line.push_str(zerowidth);
          }
        }
      }
      let trimmed = line.trim_end();
      if !trimmed.is_empty() {
        if !text.is_empty() {
          text.push('\n');
        }
        text.push_str(trimmed);
      }
    }
    text
  }

  /// 一行是否提示符行（含续行；grid_ref 慢路径：只在导航与重对齐时逐行走）。
  fn row_is_prompt(&self, screen_row: usize) -> bool {
    let scrollback = self.terminal.scrollback_rows().unwrap_or(0);
    let point = if screen_row < scrollback {
      vt::point_history(0, screen_row.min(u32::MAX as usize) as u32)
    } else {
      vt::point_active(0, screen_row.saturating_sub(scrollback).min(u32::MAX as usize) as u32)
    };
    self
      .terminal
      .grid_ref(point)
      .ok()
      .and_then(|grid_ref| grid_ref.row().ok())
      .and_then(|row| vt::row_semantic_prompt(row).ok())
      .is_some_and(|kind| kind != ffi::RowSemanticPrompt::NONE)
  }

  /// 读取本帧的图像放置（ADR-065）。放置列表代数与上次一致时什么都不做
  /// ——`out.images` 沿用调用方上一帧的数据（同步输出定格期正是靠这条
  /// 语义定格）；代数变化才重读迭代器，位图按 (image_id, generation) 走
  /// 像素缓存。放置的视口坐标已由核心按当前回看偏移折算，直接透传。
  fn read_images(&mut self, out: &mut ViewportFrame) {
    let generation = self.render.get_mut().image_placements_generation();
    if generation == self.placements_generation {
      return;
    }
    out.images.clear();
    if generation == 0 {
      self.placements_generation = 0;
      return;
    }
    let Some(graphics) = self.terminal.kitty_graphics() else {
      return;
    };
    let render = self.render.get_mut();
    // 失败不记为已消费：代数只在整趟读完后更新，下一帧仍会重试，而不是
    // 把空列表固化到下一次放置变化（与行物化「失败不固化」同纪律）。
    if self.image_iter.attach(render).is_err() {
      return;
    }
    let mut live_ids = HashSet::new();
    let mut complete = true;
    while self.image_iter.next() {
      let Ok(meta) = self.image_iter.placement() else {
        complete = false;
        break;
      };
      // 当前只接 kitty；未知协议留给支持它的层，不能拿 image_id 跨协议猜。
      if meta.protocol != ffi::ImageProtocol::KITTY {
        continue;
      }
      let layer = match meta.layer {
        ffi::ImageLayer::BELOW_BACKGROUND => ImageLayer::BelowBackground,
        ffi::ImageLayer::BELOW_TEXT => ImageLayer::BelowText,
        ffi::ImageLayer::ABOVE_TEXT => ImageLayer::AboveText,
        _ => continue,
      };
      let Some(bitmap) = cached_bitmap(&mut self.image_cache, &graphics, &meta) else {
        continue;
      };
      live_ids.insert(meta.image_id);
      out.images.push(ImagePlacement {
        image_id: meta.image_id,
        generation: meta.generation,
        viewport_col: meta.viewport_col,
        viewport_row: meta.viewport_row,
        cell_offset_x: meta.cell_offset_x,
        cell_offset_y: meta.cell_offset_y,
        pixel_width: meta.pixel_width,
        pixel_height: meta.pixel_height,
        source: ImageSourceRect {
          x: meta.source_x,
          y: meta.source_y,
          width: meta.source_width,
          height: meta.source_height,
        },
        layer,
        z: meta.z,
        bitmap,
      });
    }
    if !complete {
      out.images.clear();
      return;
    }
    self.image_cache.retain(|id, _| live_ids.contains(id));
    self.placements_generation = generation;
  }
}

/// 渲染态一格 → 中性格子。超链接 URI 只有 grid_ref 携带：带链接的格
/// （少数）按视口坐标补一次寻址。`scratch` 是调用方循环持有的字形簇
/// 缓冲（清空复用容量）：整视口物化每帧上万格，逐格新起 String 的
/// 分配在最热路径上。
fn convert_render_cell(
  terminal: &Terminal,
  cells_iter: &CellIterator,
  column: usize,
  viewport_row: u16,
  scratch: &mut String,
) -> GridCell {
  let Ok(cell) = cells_iter.raw_cell() else {
    return GridCell::blank();
  };
  let Ok(style) = cells_iter.style() else {
    return GridCell::blank();
  };
  let has_text = vt::cell_has_text(cell).unwrap_or(false);
  scratch.clear();
  if has_text && cells_iter.graphemes_utf8(scratch).is_err() {
    scratch.clear();
  }
  let link = (vt::cell_has_hyperlink(cell).unwrap_or(false))
    .then(|| {
      let point = vt::point_viewport(column.min(u16::MAX as usize) as u16, u32::from(viewport_row));
      terminal
        .grid_ref(point)
        .ok()
        .and_then(|grid_ref| hyperlink_of(&grid_ref))
    })
    .flatten();
  let foreground = style_color(style.fg_color, NamedSlot::Foreground);
  let background = if has_text {
    style_color(style.bg_color, NamedSlot::Background)
  } else {
    match cell_background(cell) {
      Ok(Some(color)) => color,
      Ok(None) => style_color(style.bg_color, NamedSlot::Background),
      Err(_) => return GridCell::blank(),
    }
  };
  convert_cell_parts(cell, &style, foreground, background, scratch, link)
}

/// 一次物化整个视口到调用方缓冲：渲染态更新一次、行/格迭代一遍，每格
/// 直接写进目标行。任一 FFI 失败或迭代提前终止时停止写入——剩余行保持
/// 调用方复位后的空白，下一帧重试（不固化失败）。
fn materialize_viewport(
  terminal: &Terminal,
  render: &mut RenderState,
  row_iter: &mut RowIterator,
  cell_iter: &mut CellIterator,
  rows: &mut [RowBuffer],
  lines: usize,
) {
  if row_iter.attach(render).is_err() {
    return;
  }
  for (row, buffer) in rows.iter_mut().enumerate().take(lines) {
    if !row_iter.next() {
      break;
    }
    if row_iter.attach_cells(cell_iter).is_err() {
      break;
    }
    materialize_row(terminal, cell_iter, buffer, row);
  }
}

/// 物化一行：格迭代器已 attach 到该行，逐列写进缓冲。`row` 是该缓冲在
/// 视口里的行号——超链接格的 uri 按视口坐标补读，行号错了会读到别的
/// 行同列的链接。
fn materialize_row(terminal: &Terminal, cell_iter: &mut CellIterator, buffer: &mut RowBuffer, row: usize) {
  let columns = buffer.cells.len();
  let mut scratch = String::new();
  for (column, slot) in buffer.cells.iter_mut().enumerate().take(columns) {
    if cell_iter.select(column.min(u16::MAX as usize) as u16).is_err() {
      break;
    }
    *slot = convert_render_cell(terminal, cell_iter, column, row as u16, &mut scratch);
  }
}

/// (image_id, generation) 缓存的位图：generation 一致直接复用，否则从
/// 存储重读像素（未到齐 / 图像已删 / 长度异常 = 无位图，跳过该放置）。
/// 存储句柄是借用指针，读取即拷贝，不跨调用持有。
fn cached_bitmap(
  cache: &mut HashMap<u32, CachedImage>,
  graphics: &Graphics<'_>,
  meta: &PlacementMeta,
) -> Option<Arc<ImageBitmap>> {
  if let Some(cached) = cache.get(&meta.image_id)
    && cached.generation == meta.generation
  {
    return Some(cached.bitmap.clone());
  }
  let pixels = graphics.image(meta.image_id)?.rgba_pixels()?;
  let bitmap = Arc::new(ImageBitmap {
    width: pixels.width,
    height: pixels.height,
    pixels: pixels.rgba,
  });
  cache.insert(
    meta.image_id,
    CachedImage {
      generation: meta.generation,
      bitmap: bitmap.clone(),
    },
  );
  Some(bitmap)
}

/// 格子的超链接 URI：两条读路径（grid_ref 慢路径、渲染态格补链接）共用。
/// 512 字节栈缓冲不够时按两段式协议回带的所需容量扩容重试（长链接）。
fn hyperlink_of(grid_ref: &vt::GridRef) -> Option<Arc<str>> {
  let lossy = |bytes: &[u8]| Arc::<str>::from(String::from_utf8_lossy(bytes));
  let mut buffer = [0u8; 512];
  match grid_ref.hyperlink_uri(&mut buffer) {
    Ok(len) => Some(lossy(&buffer[..len.min(buffer.len())])),
    Err(vt::VtError::OutOfSpace { required }) => {
      let mut grown = vec![0u8; required];
      let len = grid_ref.hyperlink_uri(&mut grown).ok()?;
      Some(lossy(&grown[..len.min(grown.len())]))
    }
    Err(_) => None,
  }
}

/// 字形簇文本 →（基字符, 零宽尾巴）。首码点是基，其余按零宽组合符走。
fn split_cluster(text: &str) -> (char, Option<Arc<str>>) {
  let mut chars = text.chars();
  let Some(base) = chars.next() else {
    return (' ', None);
  };
  let rest: String = chars.collect();
  let zerowidth = (!rest.is_empty()).then(|| Arc::<str>::from(rest));
  (base, zerowidth)
}

/// 宽度四态 →（占格, 尾格占位, 折行前导占位）。
fn wide_layout(wide: ffi::CellWide::Type) -> (u8, bool, bool) {
  match wide {
    ffi::CellWide::WIDE => (2, false, false),
    ffi::CellWide::SPACER_TAIL => (1, true, false),
    ffi::CellWide::SPACER_HEAD => (1, false, true),
    // NARROW 及未来新增的未知值：按单格处理（上游 unknown → Err →
    // Narrow 兜底，口径一致）
    _ => (1, false, false),
  }
}

/// 下划线样式（SGR 4:0–4:5，与共享 [`UnderlineKind`] 一一同名对应）。
fn underline_kind(underline: ffi::SgrUnderline::Type) -> UnderlineKind {
  match underline {
    ffi::SgrUnderline::DOUBLE => UnderlineKind::Double,
    ffi::SgrUnderline::CURLY => UnderlineKind::Curly,
    ffi::SgrUnderline::DOTTED => UnderlineKind::Dotted,
    ffi::SgrUnderline::DASHED => UnderlineKind::Dashed,
    ffi::SgrUnderline::SINGLE => UnderlineKind::Single,
    ffi::SgrUnderline::NONE => UnderlineKind::None,
    // 上游新增样式回落单线（同前一个后端的 non_exhaustive 口径）
    _ => UnderlineKind::Single,
  }
}

/// 样式色 → 中性色。未设置时回落到命名槽（默认前景/背景由主题解析）。
fn style_color(color: ffi::StyleColor, fallback: NamedSlot) -> CellColor {
  match vt::read_style_color(color) {
    StyleColorRepr::None => CellColor::Named(fallback),
    StyleColorRepr::Palette(index) => CellColor::Indexed(index),
    StyleColorRepr::Rgb(rgb) => CellColor::Rgb(rgb_to_u32(rgb)),
  }
}

/// 下划线色 → 中性色：未设置就是 None（跟文字同色）。
fn optional_style_color(color: ffi::StyleColor) -> Option<CellColor> {
  match vt::read_style_color(color) {
    StyleColorRepr::None => None,
    StyleColorRepr::Palette(index) => Some(CellColor::Indexed(index)),
    StyleColorRepr::Rgb(rgb) => Some(CellColor::Rgb(rgb_to_u32(rgb))),
  }
}

/// 无文字格的背景色：擦除等操作会把颜色直接存在 cell content 上，不在
/// raw style 里；先判 content tag，再读它对应的真彩色或调色板槽。
fn cell_background(cell: ffi::Cell) -> vt::VtResult<Option<CellColor>> {
  match vt::cell_background_kind(cell)? {
    vt::CellBackgroundKind::None => Ok(None),
    vt::CellBackgroundKind::Palette => Ok(vt::cell_bg_palette(cell)?.map(CellColor::Indexed)),
    vt::CellBackgroundKind::Rgb => Ok(vt::cell_bg_rgb(cell)?.map(|rgb| CellColor::Rgb(rgb_to_u32(rgb)))),
  }
}

fn map_cursor_shape(style: ffi::CursorStyle::Type) -> CursorKind {
  match style {
    ffi::CursorStyle::BAR => CursorKind::Beam,
    ffi::CursorStyle::UNDERLINE => CursorKind::Underline,
    ffi::CursorStyle::BLOCK | ffi::CursorStyle::BLOCK_HOLLOW => CursorKind::Block,
    _ => CursorKind::Block,
  }
}

fn rgb_to_u32(rgb: ffi::ColorRgb) -> u32 {
  pack_rgb(rgb.r, rgb.g, rgb.b)
}

/// 中性色 → ghostty 色。
fn rgb_color(rgb: super::Rgb) -> ffi::ColorRgb {
  ffi::ColorRgb {
    r: rgb.r,
    g: rgb.g,
    b: rgb.b,
  }
}

/// 网格 cell + 样式 → 中性格子（渲染态与 grid_ref 两条读路径共用）。
fn convert_cell_parts(
  cell: ffi::Cell,
  style: &ffi::Style,
  foreground: CellColor,
  background: CellColor,
  text: &str,
  link: Option<Arc<str>>,
) -> GridCell {
  let (width, spacer, leading_spacer) = wide_layout(vt::cell_wide(cell).unwrap_or(ffi::CellWide::NARROW));
  let (c, zerowidth) = split_cluster(text);
  // 1.0 起样式属性打包进 flags 位掩码（见 vt::style_flag）
  let flags = style.flags;
  GridCell {
    c,
    zerowidth,
    width,
    spacer,
    leading_spacer,
    fg: foreground,
    bg: background,
    bold: flags & vt::style_flag::BOLD != 0,
    dim: flags & vt::style_flag::FAINT != 0,
    italic: flags & vt::style_flag::ITALIC != 0,
    inverse: flags & vt::style_flag::INVERSE != 0,
    hidden: flags & vt::style_flag::INVISIBLE != 0,
    strikethrough: flags & vt::style_flag::STRIKETHROUGH != 0,
    underline: underline_kind(vt::style_flag::underline(flags)),
    underline_color: optional_style_color(style.underline_color),
    link,
  }
}

/// 剪贴板写入里的纯文本（OSC 52 的 text/plain）；没有就不产生请求。
fn clipboard_text(contents: &[ClipboardContent]) -> Option<String> {
  contents
    .iter()
    .find(|content| content.mime.starts_with("text/") || content.mime.is_empty())
    .map(|content| String::from_utf8_lossy(&content.data).into_owned())
}

/// 核心 MouseShape → 本仓 PointerShape（一一对应）。
fn pointer_of(shape: ffi::MouseShape::Type) -> PointerShape {
  match shape {
    ffi::MouseShape::DEFAULT => PointerShape::Default,
    ffi::MouseShape::CONTEXT_MENU => PointerShape::ContextMenu,
    ffi::MouseShape::HELP => PointerShape::Help,
    ffi::MouseShape::POINTER => PointerShape::Pointer,
    ffi::MouseShape::PROGRESS => PointerShape::Progress,
    ffi::MouseShape::WAIT => PointerShape::Wait,
    ffi::MouseShape::CELL => PointerShape::Cell,
    ffi::MouseShape::CROSSHAIR => PointerShape::Crosshair,
    ffi::MouseShape::TEXT => PointerShape::Text,
    ffi::MouseShape::VERTICAL_TEXT => PointerShape::VerticalText,
    ffi::MouseShape::ALIAS => PointerShape::Alias,
    ffi::MouseShape::COPY => PointerShape::Copy,
    ffi::MouseShape::MOVE => PointerShape::Move,
    ffi::MouseShape::NO_DROP => PointerShape::NoDrop,
    ffi::MouseShape::NOT_ALLOWED => PointerShape::NotAllowed,
    ffi::MouseShape::GRAB => PointerShape::Grab,
    ffi::MouseShape::GRABBING => PointerShape::Grabbing,
    ffi::MouseShape::ALL_SCROLL => PointerShape::AllScroll,
    ffi::MouseShape::COL_RESIZE => PointerShape::ColResize,
    ffi::MouseShape::ROW_RESIZE => PointerShape::RowResize,
    ffi::MouseShape::N_RESIZE => PointerShape::NResize,
    ffi::MouseShape::E_RESIZE => PointerShape::EResize,
    ffi::MouseShape::S_RESIZE => PointerShape::SResize,
    ffi::MouseShape::W_RESIZE => PointerShape::WResize,
    ffi::MouseShape::NE_RESIZE => PointerShape::NEResize,
    ffi::MouseShape::NW_RESIZE => PointerShape::NWResize,
    ffi::MouseShape::SE_RESIZE => PointerShape::SEResize,
    ffi::MouseShape::SW_RESIZE => PointerShape::SWResize,
    ffi::MouseShape::EW_RESIZE => PointerShape::EWResize,
    ffi::MouseShape::NS_RESIZE => PointerShape::NSResize,
    ffi::MouseShape::NESW_RESIZE => PointerShape::NESWResize,
    ffi::MouseShape::NWSE_RESIZE => PointerShape::NWSEResize,
    ffi::MouseShape::ZOOM_IN => PointerShape::ZoomIn,
    ffi::MouseShape::ZOOM_OUT => PointerShape::ZoomOut,
    _ => PointerShape::Default,
  }
}

impl GridView for GhosttyCore {
  fn columns(&self) -> usize {
    self.columns
  }

  fn screen_lines(&self) -> usize {
    self.rows
  }

  fn history_size(&self) -> usize {
    self.history_value()
  }

  /// 单行读取是 `grid_ref` 逐格慢路径：快照走 [`TerminalCore::read_viewport`]
  /// 批量物化，这里服务选区/搜索/转录等按行取格的读者（ADR-051 §2.2）。
  fn read_row(&self, line: i32, out: &mut RowBuffer) {
    out.reset(self.columns);
    if !self.line_in_range(line) {
      return;
    }
    if line < 0 {
      // 视口上方的历史行：HISTORY 坐标以滚动区顶部为原点，锚定行 -1 =
      // 紧邻视口上方那行，寻址基是核心实际保留行数（页粒度修剪可高于
      // 配置上限），钳制值只用于 history_size 上报，不能拿来寻址
      let base = self.terminal.scrollback_rows().unwrap_or(0) as i32;
      let y = (base + line).max(0) as u32;
      for (column, slot) in out.cells.iter_mut().enumerate().take(self.columns) {
        *slot = self.grid_ref_cell(vt::point_history(column.min(u16::MAX as usize) as u16, y));
      }
    } else {
      // 活动区行：寻址与回看偏移无关（回看只移动视口，不移动内容）
      for (column, slot) in out.cells.iter_mut().enumerate().take(self.columns) {
        *slot = self.grid_ref_cell(vt::point_active(column.min(u16::MAX as usize) as u16, line as u32));
      }
    }
  }

  fn row_wrapped(&self, line: i32) -> bool {
    if !self.line_in_range(line) {
      return false;
    }
    let point = if line < 0 {
      // 寻址基同 read_row：实际保留行数，不是钳制后的上报值
      let base = self.terminal.scrollback_rows().unwrap_or(0) as i32;
      vt::point_history(0, (base + line).max(0) as u32)
    } else {
      vt::point_active(0, line as u32)
    };
    self
      .terminal
      .grid_ref(point)
      .and_then(|grid_ref| grid_ref.row())
      .and_then(vt::row_is_wrapped)
      .unwrap_or(false)
  }
}

impl TerminalCore for GhosttyCore {
  /// 喂入（CORE-29）：原块直写核心，随后排空事件。ADR-078 删除了按
  /// BSU/ESU 切块的喂入，也不在字节流上做任何观察——鼠标模式、RIS 与
  /// OSC 22 的宿主侧同步全部读核心状态，字节流原样进核心。
  fn advance(&mut self, bytes: &[u8]) {
    self.terminal.vt_write(bytes);
    self.drain_events();
    // 调色板只在程序发 OSC 4/10/11/12 改写时变，改写序列必含 ESC：
    // 纯文本块跳过整组重读（8 次 FFI + 调色板拷贝）
    if bytes.contains(&0x1b) {
      self.refresh_palette();
    }
  }

  fn resize(&mut self, columns: usize, lines: usize, cell_width: u16, cell_height: u16) {
    // 失败时核心保持旧尺寸，本地尺寸不跟进（与下方 set_scrolling_history
    // 同款 is_ok 守卫），否则读路径按新尺寸寻旧网格
    if self
      .terminal
      .resize(
        columns.min(u16::MAX as usize) as u16,
        lines.min(u16::MAX as usize) as u16,
        u32::from(cell_width),
        u32::from(cell_height),
      )
      .is_ok()
    {
      self.columns = columns;
      self.rows = lines;
      self.cell_px.set((cell_width, cell_height));
    }
  }

  /// 一次物化整屏：渲染态每帧只更新一次。RN-01（ADR-078 修订 ADR-051）
  /// 起按核心渲染态的脏行增量物化——未脏行沿用调用方上一帧的数据（帧
  /// 缓冲归调用方所有、跨帧复用），整屏脏 / 尺寸或回看偏移变化 / 同步
  /// 冻结走全量。等价性优先：选区、搜索高亮与光标的可见标记在模型侧
  /// 每帧重算，不在物化层增量，因此不受脏行影响。
  fn read_viewport(&mut self, out: &mut ViewportFrame) {
    out.offset = self.offset_value();
    out.history = self.history_value();
    let size = (self.columns, self.rows);
    let full = out.offset != self.last_offset.get() || size != self.rendered_size.get();
    let frozen = self.sync_begin.get().is_some() && self.rendered_size.get() == size;
    if !frozen {
      if self.render.get_mut().update(&self.terminal).is_err() {
        // 保守起见整屏复位：下一帧重试（失败不固化）
        out.reset(self.columns, self.rows);
        return;
      }
      self.rendered_size.set(size);
    }
    self.last_offset.set(out.offset);

    let cursor_meta;
    {
      let render = self.render.get_mut();
      let dirty_level = if frozen { 2 } else { render.dirty_level() };
      let incremental = !frozen && !full && dirty_level == 1 && out.rows.len() == self.rows;

      if incremental {
        // 部分脏：只物化脏行，其余行沿用调用方上一帧
        if render.attach(&mut self.row_iter).is_ok() {
          for (row, buffer) in out.rows.iter_mut().enumerate() {
            if !self.row_iter.next() {
              break;
            }
            if !self.row_iter.dirty() {
              continue;
            }
            buffer.reset(self.columns);
            if self.row_iter.attach_cells(&mut self.cell_iter).is_err() {
              break;
            }
            materialize_row(&self.terminal, &mut self.cell_iter, buffer, row);
          }
        }
      } else if dirty_level >= 2 || out.rows.len() != self.rows {
        // 整屏脏（含冻结与首帧）：全量物化；净且尺寸恰好的整帧沿用
        out.reset(self.columns, self.rows);
        materialize_viewport(
          &self.terminal,
          render,
          &mut self.row_iter,
          &mut self.cell_iter,
          &mut out.rows,
          self.rows,
        );
      }
      cursor_meta = render.cursor().ok();
      render.clean();
    }
    let (shape, visible, blinking) = cursor_meta
      .map(|cursor| (map_cursor_shape(cursor.visual_style), cursor.visible, cursor.blinking))
      .unwrap_or((CursorKind::Block, true, false));
    out.cursor = CursorState {
      // 活动区坐标就是「以最新输出为锚」的行号，与回看偏移无关
      line: i32::from(self.terminal.cursor_y().unwrap_or(0)),
      column: self.terminal.cursor_x().unwrap_or(0) as usize,
      shape,
      visible,
      blinking,
    };
    self.read_images(out);
  }

  fn scroll(&mut self, lines: i32) {
    if lines == 0 {
      return;
    }
    // 正值回看更早的历史 = 视口上移；ghostty 的 Delta 上移为负。
    // 不再钳回配置上限（CORE-27：页粒度修剪的多出行数可回看）
    self
      .terminal
      .scroll_viewport(ScrollViewport::Delta(-i64::from(lines) as isize));
  }

  fn scroll_to_bottom(&mut self) {
    self.terminal.scroll_viewport(ScrollViewport::Bottom);
  }

  fn display_offset(&self) -> usize {
    self.offset_value()
  }

  fn set_scrolling_history(&mut self, lines: usize) {
    if lines == self.history {
      return;
    }
    if self.terminal.set_scrollback_max_lines(Some(lines)).is_ok() {
      self.history = lines;
    }
  }

  fn modes(&self) -> TermModes {
    TermModes {
      app_cursor: self.mode_flag(Mode::DECCKM),
      bracketed_paste: self.mode_flag(Mode::BRACKETED_PASTE),
      kitty_keyboard: self.enhanced_keyboard_encoding_active(),
      // 47/1047/1049 是三个独立模式位，任一激活都是备用屏
      alt_screen: self.on_alt_screen(),
      focus_in_out: self.mode_flag(Mode::FOCUS_EVENT),
      mouse_report_click: self.mode_flag(Mode::NORMAL_MOUSE),
      mouse_drag: self.mode_flag(Mode::BUTTON_MOUSE),
      mouse_motion: self.mode_flag(Mode::ANY_MOUSE),
      alternate_scroll: self.mode_flag(Mode::ALT_SCROLL),
    }
  }

  /// 光标单查路径：形状/可见/闪烁只有渲染态携带，这里读一次渲染态。
  /// 每帧快照走 [`TerminalCore::read_viewport`]，不经过本方法。
  fn cursor(&self) -> CursorState {
    let mut render = self.render.borrow_mut();
    let _ = render.update(&self.terminal);
    let meta = render
      .cursor()
      .ok()
      .map(|cursor| (map_cursor_shape(cursor.visual_style), cursor.visible, cursor.blinking));
    drop(render);
    let (shape, visible, blinking) = meta.unwrap_or((CursorKind::Block, true, false));
    CursorState {
      // 活动区坐标就是「以最新输出为锚」的行号，与回看偏移无关
      line: i32::from(self.terminal.cursor_y().unwrap_or(0)),
      column: self.terminal.cursor_x().unwrap_or(0) as usize,
      shape,
      visible,
      blinking,
    }
  }

  fn palette(&self) -> &ColorPalette {
    &self.palette
  }

  fn take_requests(&mut self) -> Vec<TermRequest> {
    std::mem::take(&mut self.requests)
  }

  fn sync_deadline(&self) -> Option<Instant> {
    self.sync_begin.get().map(|begin| begin + SYNC_TIMEOUT)
  }

  fn image_protocol_enabled(&self) -> bool {
    vt::kitty_graphics_feature()
  }

  fn stop_sync(&mut self) {
    if self.sync_begin.get().is_none() {
      return;
    }
    // 官方的强制结束方式：直接复位模式，缓冲的内容已即时生效
    let _ = self.terminal.set_mode(Mode::SYNC_OUTPUT, false);
    self.sync_begin.set(None);
  }

  /// 主题默认色推入核心：OSC 10/11/12 查询由核心自答，不知道默认色就
  /// 没有应答；16 色推入调色板让 OSC 4 对 ANSI 槽的应答也用主题色
  /// （16..255 是标准色立方，核心默认值即标准值，不动）。
  fn set_theme_defaults(
    &mut self,
    foreground: super::Rgb,
    background: super::Rgb,
    cursor: super::Rgb,
    ansi: &[super::Rgb; 16],
  ) {
    let _ = self.terminal.set_default_fg_color(rgb_color(foreground));
    let _ = self.terminal.set_default_bg_color(rgb_color(background));
    let _ = self.terminal.set_default_cursor_color(rgb_color(cursor));
    if let Ok(mut palette) = self.terminal.default_color_palette() {
      for (index, rgb) in ansi.iter().enumerate() {
        palette[index] = rgb_color(*rgb);
      }
      let _ = self.terminal.set_default_color_palette(Some(&palette));
    }
    self.refresh_palette();
  }

  // ---------- ADR-078：核心原生能力 ----------

  /// 按键编码（CORE-01–05）：库 KeyEncoder，模式随每次编码从核心同步
  /// （kitty 五 flag、modifyOtherKeys、DECCKM 都是核心状态），叠加宿主
  /// 的 option_as_alt 选项。
  fn encode_key(&self, key: &KeyInput) -> Option<Vec<u8>> {
    let mut encoder = self.key_encoder.borrow_mut();
    if let Err(error) = encoder.sync(&self.terminal, self.option_as_alt.get()) {
      // 模式没同步成功就编码，会按陈旧模式出字节：宁可这一次不出
      log::warn!(target: "ghostty", "key_encoder_sync_failed: {error:?}");
      return None;
    }
    match encode::encode_key(&mut encoder, key) {
      Ok(bytes) => bytes,
      Err(error) => {
        log::warn!(target: "ghostty", "key_encode_failed: {error:?}");
        None
      }
    }
  }

  /// 粘贴编码（CORE-09）：库 paste encode，bracketed 由核心模式决定。
  fn encode_paste(&self, text: &str) -> Vec<u8> {
    match vt::paste_encode(text, self.mode_flag(Mode::BRACKETED_PASTE)) {
      Ok(bytes) => bytes,
      Err(error) => {
        log::warn!(target: "ghostty", "paste_encode_failed: {error:?}");
        Vec::new()
      }
    }
  }

  /// 焦点上报（CORE-10）：库 focus encode，1004 由核心模式决定。
  fn encode_focus(&self, focused: bool) -> Option<Vec<u8>> {
    if !self.mode_flag(Mode::FOCUS_EVENT) {
      return None;
    }
    match vt::focus_encode(focused) {
      Ok(bytes) => bytes,
      Err(error) => {
        log::warn!(target: "ghostty", "focus_encode_failed: {error:?}");
        None
      }
    }
  }

  /// 鼠标上报编码（CORE-07）：库 MouseEncoder，上报模式与格式随编码从
  /// 核心同步，几何用本仓的格像素。
  fn encode_mouse(&self, gesture: &MouseGesture) -> Option<Vec<u8>> {
    let mut encoder = self.mouse_encoder.borrow_mut();
    let (cell_width, cell_height) = self.cell_px.get();
    let size = ffi::MouseEncoderSize {
      size: std::mem::size_of::<ffi::MouseEncoderSize>(),
      screen_width: (u32::from(cell_width) * self.columns.max(1) as u32).max(1),
      screen_height: (u32::from(cell_height) * self.rows.max(1) as u32).max(1),
      cell_width: u32::from(cell_width).max(1),
      cell_height: u32::from(cell_height).max(1),
      padding_top: 0,
      padding_bottom: 0,
      padding_right: 0,
      padding_left: 0,
    };
    if let Err(error) = encoder.sync(&self.terminal, size, self.mouse_pressed.get()) {
      log::warn!(target: "ghostty", "mouse_encoder_sync_failed: {error:?}");
      return None;
    }
    let params = encode::mouse_params(gesture, cell_width, cell_height)?;
    // 按键状态记账：any_button_pressed 是 1002/1003 悬停上报的输入
    match gesture.action {
      zhimaterm_base::input::MouseAction::Press { .. } => self.mouse_pressed.set(true),
      zhimaterm_base::input::MouseAction::Release(_) => self.mouse_pressed.set(false),
      _ => {}
    }
    let mut bytes = Vec::new();
    for _ in 0..params.scroll_lines {
      match encoder.encode(params.action, params.button, params.mods, params.x, params.y) {
        Ok(Some(report)) => bytes.extend_from_slice(&report),
        // 协议下这一格无需上报（如去重）：整份手势按「无需上报」处理
        Ok(None) => return None,
        Err(error) => {
          log::warn!(target: "ghostty", "mouse_encode_failed: {error:?}");
          return None;
        }
      }
    }
    Some(bytes)
  }

  /// 建立选区（CORE-11）：核心 Selection gesture。kind 决定行为档
  /// （词 / 行 / 矩形），其余按库默认（cell）。
  fn begin_selection(&mut self, column: usize, row: usize, side: CellSide, kind: SelectionKind) {
    self.block_drag.set(kind == SelectionKind::Block);
    self.press_cleared.set(false);
    let Some(point_ref) = selection::grid_ref_at(&self.terminal, column, row) else {
      return;
    };
    let position = self.pointer_position(column, row, side);
    // 按下即定（Ghostty / nsgo 的语义）：词 / 行档按下就展开成选区，安装；
    // 单击档按下不产选区，当场清掉已有选区。清除不能留到松开再判——
    // 手势的「拖动过」标志描述的是上一次手势，语义选区之后它仍为真，
    // 再单击别处就清不掉了。
    match self.gesture.press(&self.terminal, point_ref, position, kind) {
      Ok(Some(selection)) => {
        let _ = self.terminal.set_selection(Some(&selection));
      }
      Ok(None) => {
        let had = self.terminal.selection().is_ok();
        if had {
          let _ = self.terminal.set_selection(None);
        }
        self.press_cleared.set(had);
      }
      Err(_) => {}
    }
  }

  /// 拖拽延伸（CORE-11/12/13）：核心 gesture drag；默认无越界。
  fn extend_selection(&mut self, column: usize, row: usize, side: CellSide) {
    self.extend_selection_over(column, row, side, None);
  }

  /// 拖拽延伸 + 视口边缘越界量（CORE-12 的生产入口）：`overshoot` 表达
  /// 「指针越过视口上/下缘 N 像素」，ghostty 据此给手势传视口外的像素
  /// y（库缓冲 1px，越缘即报 autoscroll 方向），本仓滚一行并以 tick 续
  /// 上选区；单次调用至多一档，持续拖动由视图层的连续事件驱动。
  fn extend_selection_over(
    &mut self,
    column: usize,
    row: usize,
    side: CellSide,
    overshoot: Option<crate::VerticalOvershoot>,
  ) {
    let geometry = selection::geometry(self.columns, self.rows, self.cell_px.get().0, self.cell_px.get().1);
    let Some(point_ref) = selection::grid_ref_at(&self.terminal, column, row) else {
      return;
    };
    let rectangle = self.block_drag.get();
    let mut position = self.pointer_position(column, row, side);
    // 越界像素折算：上缘之外 y=0（缓冲 1px 内必触发向上），下缘之外
    // y=screen_height（同理向下）；列阈值不受 y 影响
    match overshoot {
      Some(crate::VerticalOvershoot::Up(_)) => position.y = 0.0,
      Some(crate::VerticalOvershoot::Down(_)) => position.y = f64::from(geometry.screen_height),
      None => {}
    }
    if let Ok(selection) = self
      .gesture
      .drag(&self.terminal, point_ref, position, geometry, rectangle)
      && let Some(selection) = selection
    {
      let _ = self.terminal.set_selection(Some(&selection));
    }
    if let Some(up) = selection::autoscroll(&self.terminal, &self.gesture) {
      let tick_event = self.gesture.tick_event();
      if let Some(ticked) = selection::autoscroll_tick(
        &mut self.terminal,
        &mut self.gesture,
        tick_event,
        selection::AutoscrollTick {
          up,
          position,
          pointer_column: column.min(u16::MAX as usize) as u16,
          pointer_row: row.min(u16::MAX as usize) as u16,
          geometry: &geometry,
          rectangle,
        },
      ) {
        let _ = self.terminal.set_selection(Some(&ticked));
      }
    }
  }

  /// 松开鼠标（CORE-11）：只通知手势。单击的清除已在按下时完成，这里把
  /// 「按下时确实清掉过选区」报给调用方（它据此安排重画）。
  fn finish_selection(&mut self) -> bool {
    let _ = self.gesture.release(&self.terminal, None);
    std::mem::take(self.press_cleared.get_mut())
  }

  fn clear_selection(&mut self) {
    let _ = self.terminal.set_selection(None);
    self.gesture.reset(&self.terminal);
  }

  fn selection_is_empty(&self) -> bool {
    self.terminal.selection().is_err()
  }

  /// 复制文本（CORE-14）：库 Formatter（软换行拼接、行尾空白裁剪）。
  fn selection_text(&self) -> Option<String> {
    self.terminal.selection_text()
  }

  /// 选区范围（快照 `selected` 标记消费；CORE-15：核心持有端点，输出
  /// 到达后这里读到的是跟随后的位置）。
  fn selection_range(&self) -> Option<SelectionRange> {
    selection::grid_range(&self.terminal)
  }

  /// 搜索入口（CORE-16–18）：正则开关关 = 库字面量搜索；开 = 应用层
  /// 正则扩展。
  fn search(&mut self, pattern: &str, regex_enabled: bool, direction: SearchDirection) -> SearchOutcome {
    if regex_enabled {
      self.search_regex(pattern, direction)
    } else {
      self.search_literal(pattern, direction)
    }
  }

  fn clear_search(&mut self) {
    self.search_current = None;
  }

  fn search_highlight(&self, display_offset: usize) -> Option<SearchHighlight> {
    let (line, start, end) = self.search_current?;
    let row = line + display_offset as i32;
    if !(0..self.rows as i32).contains(&row) {
      return None;
    }
    Some(SearchHighlight {
      row: row as usize,
      columns: start..end + 1,
    })
  }

  /// 命令标记导航（CORE-24 / UX-39–43）：重对齐后按视口偏移走。
  fn jump_mark(&mut self, direction: MarkDirection) -> bool {
    // 备用屏的三个入口模式（47/1047/1049）都算「前台是全屏程序」：
    // 只查 1047 会漏掉 1049（vim 等的常态入口），重对齐还会把主屏标记清掉
    if self.on_alt_screen() {
      return false;
    }
    self.sync_marks();
    if self.marks.marks.is_empty() {
      return false;
    }
    let offset = self.offset_value();
    // 视口顶在「屏幕 + 滚动历史」坐标里的行号
    let top_row = self.terminal.scrollback_rows().unwrap_or(0) as i32 - offset as i32;
    let target = match direction {
      MarkDirection::Previous => self
        .marks
        .marks
        .iter()
        .rev()
        .map(|mark| i64::from(mark.line as i32))
        .find(|row| *row < i64::from(top_row))
        .map(|row| row as usize),
      // 下一个越过最新提示符时回到最新输出（UX-40）
      MarkDirection::Next => self
        .marks
        .marks
        .iter()
        .map(|mark| i64::from(mark.line as i32))
        .find(|row| *row > i64::from(top_row))
        .map(|row| row as usize),
    };
    match target {
      Some(row) => {
        self.terminal.scroll_viewport(ScrollViewport::Row(row));
        true
      }
      None if direction == MarkDirection::Next => {
        self.terminal.scroll_viewport(ScrollViewport::Bottom);
        true
      }
      None => false,
    }
  }

  fn has_marks(&self) -> bool {
    !self.marks.marks.is_empty()
  }

  /// 导出核心二进制快照（RS-01/04/05）。
  fn export_snapshot(&mut self) -> Result<Vec<u8>, SnapshotError> {
    self.terminal.snapshot_encode().map_err(|error| {
      // 导出失败不改变终端状态（encode_buf 只读状态）。`Invalid` 是
      // 输入侧语义（文件损坏、被篡改），编码失败一律 `Failed`
      log::warn!(target: "ghostty", "snapshot_encode_failed: {error:?}");
      SnapshotError::Failed
    })
  }

  /// 空闲压缩步进（RS-19）：核心的三态原样上报，`Unsupported` 不与
  /// `Complete` 合流（调度器要靠它永久停排）。核心调用本身的失败记日志
  /// 后按「没活」处理——下一批由新输出重新武装。
  fn compress_step(&mut self) -> CompressionStep {
    match self.terminal.compress_step() {
      Ok(ffi::TerminalCompressionResult::PENDING) => CompressionStep::Pending,
      Ok(ffi::TerminalCompressionResult::COMPLETE) => CompressionStep::Complete,
      Ok(_) => CompressionStep::Unsupported,
      Err(error) => {
        log::warn!(target: "ghostty", "compress_step_failed: {error:?}");
        CompressionStep::Complete
      }
    }
  }

  fn compression_activity(&self) -> u64 {
    self.terminal.compression_activity().unwrap_or(0)
  }

  /// 动画推进（GX-04）：核心 tick；放置代次随新帧自动变化，像素缓存
  /// 按 (image_id, generation) 失效（GX-04b）。
  fn animation_tick(&mut self, now_ms: u64) -> Option<u64> {
    self.terminal.animation_tick(now_ms)
  }

  /// 明暗设置（CORE-25）：COLOR_SCHEME 查询应答的输入；程序开启 2031 时
  /// 变化主动写回上报。
  fn set_color_scheme_dark(&mut self, dark: bool) {
    let previous = self.terminal.dark_scheme();
    self.terminal.set_color_scheme_dark(dark);
    if previous != dark && self.mode_flag(Mode::REPORT_COLOR_SCHEME) {
      match vt::color_scheme_report(dark) {
        Ok(bytes) if !bytes.is_empty() => {
          self
            .requests
            .push(TermRequest::PtyWrite(String::from_utf8_lossy(&bytes).into_owned()));
        }
        Ok(_) => {}
        Err(error) => log::warn!(target: "ghostty", "color_scheme_report_failed: {error:?}"),
      }
    }
  }

  fn set_option_as_alt(&mut self, enabled: bool) {
    self.option_as_alt.set(enabled);
  }

  fn set_kitty_image_media(&mut self, file: bool, temp_file: bool, shared_memory: bool) {
    if let Err(error) = self.terminal.set_kitty_image_medium(file, temp_file, shared_memory) {
      log::warn!(target: "ghostty", "set_kitty_image_medium_failed: {error:?}");
    }
  }
}

#[cfg(test)]
mod tests {
  use super::super::RowBuffer;
  use super::*;

  /// resize 被核心拒绝（0 列触发 InvalidValue）时本地尺寸与缓存保持旧值：
  /// 核心还是旧尺寸，适配层若上报新尺寸，读路径会按新尺寸寻旧网格。
  #[test]
  fn resize_failure_keeps_the_previous_geometry() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"stable");
    core.resize(0, 3, 8, 16);
    assert_eq!(core.columns(), 40);
    assert_eq!(core.screen_lines(), 3);
    let mut buffer = RowBuffer::default();
    core.read_row(0, &mut buffer);
    let text: String = buffer.cells[..6].iter().map(|cell| cell.c).collect();
    assert_eq!(text, "stable");
  }

  /// `CSI n X` 的擦除格把背景放在 cell content tag 里；批量视口与
  /// `grid_ref` 慢路径都必须读到同一个颜色，不能回落到主题默认背景。
  #[test]
  fn erased_cells_keep_their_background_on_both_read_paths() {
    let mut core = GhosttyCore::new(20, 2, 30);
    core.advance(b"\x1b[48;2;4;4;4mabc\x1b[2X");
    let expected = CellColor::Rgb(0x040404);

    let mut frame = ViewportFrame::new();
    core.read_viewport(&mut frame);
    assert!(
      frame.rows[0].cells[..5].iter().all(|cell| cell.bg == expected),
      "批量视口"
    );

    let mut row = RowBuffer::default();
    core.read_row(0, &mut row);
    assert!(row.cells[..5].iter().all(|cell| cell.bg == expected), "grid_ref");
  }

  /// 行列与格像素一次生效：一次 resize 后核心即按新格像素自答像素查询，
  /// 不依赖「先设像素再 resize」的调用顺序（ADR-065 修订 1）。
  #[test]
  fn resize_carries_cell_pixels_to_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 10, 20);
    core.advance(b"\x1b[14t");
    assert!(
      matches!(core.take_requests().as_slice(), [TermRequest::PtyWrite(reply)] if reply == "\x1b[4;60;400t"),
      "3 行 × 20px、40 列 × 10px"
    );
  }

  /// 批量物化与逐行慢路径是两条独立实现，必须给出同一张视口：未滚动
  /// 与回看偏移下逐格相等，offset/history/cursor 与单查一致（ADR-050 §3
  /// 差分精神的内部版）。
  #[test]
  fn batch_viewport_matches_the_slow_path() {
    let mut core = GhosttyCore::new(40, 5, 100);
    for index in 0..12 {
      core.advance(format!("line {index}\r\n").as_bytes());
    }
    core.advance("中文 wide".as_bytes());

    for scrolled in [false, true] {
      if scrolled {
        core.scroll(3);
      }
      let mut frame = ViewportFrame::new();
      core.read_viewport(&mut frame);
      assert_eq!(frame.offset, core.display_offset(), "滚动 {scrolled}");
      assert_eq!(frame.history, core.history_size(), "滚动 {scrolled}");
      let mut row = RowBuffer::default();
      for index in 0..core.screen_lines() {
        let line = index as i32 - frame.offset as i32;
        core.read_row(line, &mut row);
        assert_eq!(
          frame.rows[index].cells, row.cells,
          "滚动 {scrolled}：视口第 {index} 行（锚定行 {line}）"
        );
      }
    }
  }

  /// 超链接按**所在行**寻址：视口第 ≥1 行与历史行上的 OSC 8 格都要读
  /// 到自己的 uri，不能到第 0 行同列去取（回归：物化时对所有行写死
  /// 行号 0，第 2 行的链接会丢或错成第 1 行的）。
  ///
  /// 覆盖两条物化路径：链接行首次进入走全量（核心把 OSC 8 变化标成
  /// 整屏脏）；链接行随后被普通输出标脏时走增量，重物化同一行也必须
  /// 按自己的行号读——已有链接不能在增量帧上读丢。
  #[test]
  fn hyperlinks_are_addressed_by_their_own_row() {
    fn link_at(frame: &ViewportFrame, row: usize) -> Option<Arc<str>> {
      frame.rows[row].cells[0].link.clone()
    }
    let mut core = GhosttyCore::new(20, 4, 30);
    core.advance(b"\x1b]8;;https://first.example\x1b\\link\x1b]8;;\x1b\\\r\n");
    core.advance(b"plain\r\n");
    core.advance(b"\x1b]8;;https://third.example\x1b\\link\x1b]8;;\x1b\\\r\n");
    core.advance(b"tail\r\n");
    let mut frame = ViewportFrame::new();
    core.read_viewport(&mut frame);
    // 四行视口 = [plain, link(third), tail, (空)]
    assert_eq!(
      link_at(&frame, 1).as_deref(),
      Some("https://third.example"),
      "视口第 1 行读自己的链接"
    );
    assert_eq!(link_at(&frame, 0), None, "无链接的行不会挂上下一行同列的链接");
    assert_eq!(link_at(&frame, 2), None, "无链接的行不会挂上上一行同列的链接");
    // 历史里的链接走 read_row 慢路径
    let mut row = RowBuffer::default();
    core.read_row(-1, &mut row);
    assert_eq!(row.cells[0].link.as_deref(), Some("https://first.example"), "历史行");
    // 链接行被普通输出标脏（不碰链接格）：增量帧重物化该行，链接仍在
    core.advance(b"\x1b[2;11HX");
    core.read_viewport(&mut frame);
    assert_eq!(
      link_at(&frame, 1).as_deref(),
      Some("https://third.example"),
      "增量重物化后第 1 行链接仍在"
    );
  }

  /// 慢路径（grid_ref 逐格读）上的超长字形簇：11 码点的组合 emoji 超过
  /// 8 槽栈缓冲，两段式协议回带所需容量，扩容重试才能拿到全簇——
  /// 不重试会把历史行里的长簇读成空白格。
  #[test]
  fn long_clusters_survive_the_grid_ref_slow_path() {
    const BASE: char = '\u{1F468}';
    const REST: &str = "\u{1F3FB}\u{200D}\u{1F469}\u{1F3FF}\u{200D}\u{1F467}\u{1F3FD}\u{200D}\u{1F466}\u{1F3FB}";
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(format!("{BASE}{REST}").as_bytes());
    // 3 行屏上打满换行，把簇所在行顶进历史（回底后走 grid_ref 慢路径）
    core.advance(b"\r\n\r\n\r\n");
    let mut buffer = RowBuffer::default();
    core.read_row(-1, &mut buffer);
    assert_eq!(buffer.cells[0].c, BASE);
    assert_eq!(buffer.cells[0].zerowidth.as_deref(), Some(REST));
  }
}

#[cfg(test)]
mod bdd {
  //! ADR-078 的场景验收测试（bdd-core-native / bdd-scrollback-graphics 的
  //! 「场景 → 测试映射」）。测试名即场景 ID 的建议命名。

  use super::*;
  use zhimaterm_base::input::{GestureModifiers, MouseAction, MouseButton, MouseGesture, WheelDirection};

  /// 鼠标手势（无修饰，左半格命中）。
  fn mouse(action: MouseAction, column: usize, row: usize) -> MouseGesture {
    MouseGesture {
      action,
      column,
      row,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    }
  }

  fn press(button: MouseButton, column: usize, row: usize) -> MouseGesture {
    mouse(MouseAction::Press { button, click_count: 1 }, column, row)
  }

  /// 把按键名折成 KeyInput：单字符键带自身字符，命名键不带文本
  /// （key_event.h：功能键的 utf8 传空）。
  fn key(name: &str) -> KeyInput {
    let key_char = (name.chars().count() == 1).then(|| name.to_owned());
    KeyInput {
      key: name.into(),
      key_char,
      control: false,
      alt: false,
      shift: false,
    }
  }

  fn modified(name: &str, control: bool, alt: bool, shift: bool) -> KeyInput {
    KeyInput {
      key: name.into(),
      key_char: None,
      control,
      alt,
      shift,
    }
  }

  /// CORE-01：ghostty 的 legacy 编码与核心一致（Enter/Escape/Up，DECCKM
  /// 开启后 Up 转 SS3）。
  #[test]
  fn ghostty_keys_match_legacy_forms() {
    let mut core = GhosttyCore::new(40, 3, 30);
    assert_eq!(core.encode_key(&key("enter")), Some(b"\r".to_vec()));
    assert_eq!(core.encode_key(&key("escape")), Some(vec![0x1b]));
    assert_eq!(core.encode_key(&key("up")), Some(b"\x1b[A".to_vec()));
    core.advance(b"\x1b[?1h");
    assert_eq!(core.encode_key(&key("up")), Some(b"\x1bOA".to_vec()));
  }

  /// ADR-078 验收 A：上档符号在 ghostty 后端可打——平台约定非字母键
  /// 按 Shift 时以「上档后字符」到达（shift 已清），物理键 UNIDENTIFIED
  /// 走库的文本回退。legacy 与 kitty 模式都产出该字符。
  #[test]
  fn ghostty_shifted_symbols_reach_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    // legacy：文本直接写出（库 text fallback）
    for (name, byte) in [("!", b'!'), ("@", b'@'), ("{", b'{'), ("_", b'_'), ("~", b'~')] {
      let input = KeyInput {
        key: name.into(),
        key_char: Some(name.into()),
        control: false,
        alt: false,
        shift: false,
      };
      assert_eq!(core.encode_key(&input), Some(vec![byte]), "legacy {name}");
    }
    // kitty disambiguate：shift-only 文本键仍是文本（协议豁免）
    core.advance(b"\x1b[>1u");
    for (name, byte) in [("!", b'!'), ("@", b'@'), ("~", b'~')] {
      let input = KeyInput {
        key: name.into(),
        key_char: Some(name.into()),
        control: false,
        alt: false,
        shift: false,
      };
      assert_eq!(core.encode_key(&input), Some(vec![byte]), "kitty {name}");
    }
    // 大写字母：物理键取小写档，shift 布局产物进文本
    core.advance(b"\x1b[<1u");
    let upper = KeyInput {
      key: "A".into(),
      key_char: Some("A".into()),
      control: false,
      alt: false,
      shift: false,
    };
    assert_eq!(core.encode_key(&upper), Some(b"A".to_vec()), "大写 A 文本直出");
  }

  /// CORE-02：kitty 键盘协议全 flag 生效——按键按库 KeyEncoder 编码
  /// （与直接调库逐字节等价是库内命题；这里断言可见形态：flag 1+2+4 下
  /// Esc 带 release 事件与 CSI u 形态）。
  #[test]
  fn ghostty_keys_follow_the_core_for_every_kitty_flag() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b[>31u\x1b[?u");
    let requests = core.take_requests();
    assert!(
      matches!(requests.as_slice(), [TermRequest::PtyWrite(reply)] if reply == "\x1b[?31u"),
      "查询回显 push 的 flags（五 flag 全开）：{requests:?}"
    );
    // flag 1（disambiguate）：Esc 报 CSI u；库按完整 flags 编码
    let bytes = core.encode_key(&key("escape")).expect("Esc 可编码");
    assert_eq!(
      bytes,
      b"\x1b[27u".to_vec(),
      "disambiguate 下 Esc 报 CSI u（无修饰省略参数）"
    );
  }

  /// CORE-03：modifyOtherKeys 生效——Ctrl+Shift+C 可编码且非空（旧共享
  /// 编码对不可编码组合返回 None）。
  #[test]
  fn ghostty_keys_honour_modify_other_keys() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b[>4;2m");
    let bytes = core
      .encode_key(&modified("c", true, false, true))
      .expect("modifyOtherKeys 下 ctrl+shift+c 可编码");
    assert!(!bytes.is_empty());
  }

  /// CORE-05：Alt+方向键发标准修饰序列，不再翻译成 meta 等价物。
  #[test]
  fn alt_arrow_is_not_translated_to_meta_ghostty() {
    let core = GhosttyCore::new(40, 3, 30);
    assert_eq!(
      core.encode_key(&modified("left", false, true, false)),
      Some(b"\x1b[1;3D".to_vec())
    );
    assert_ne!(
      core.encode_key(&modified("left", false, true, false)),
      Some(b"\x1bb".to_vec())
    );
  }

  /// CORE-07 / CORE-34：鼠标上报字节来自库 MouseEncoder（分后端原样）。
  /// SGR 形态：按下 / 松开（终止字符区分）/ 修饰位（Ctrl 16）/ 滚轮一格
  /// 一份 / 坐标是十进制，超出单字节范围的列照常表达。
  #[test]
  fn ghostty_mouse_bytes_come_from_the_core() {
    let mut core = GhosttyCore::new(400, 10, 30);
    core.resize(400, 10, 8, 16);
    core.advance(b"\x1b[?1000h\x1b[?1006h");
    assert_eq!(
      core.encode_mouse(&press(MouseButton::Left, 2, 1)),
      Some(b"\x1b[<0;3;2M".to_vec())
    );
    // 松开用 m 结尾，按键编号不变
    let release = mouse(MouseAction::Release(MouseButton::Left), 2, 1);
    assert_eq!(core.encode_mouse(&release), Some(b"\x1b[<0;3;2m".to_vec()));
    // 修饰键：Ctrl 16
    let mut ctrl_click = press(MouseButton::Right, 0, 0);
    ctrl_click.modifiers.control = true;
    assert_eq!(core.encode_mouse(&ctrl_click), Some(b"\x1b[<18;1;1M".to_vec()));
    // 滚轮：一格一份上报
    let wheel_up = mouse(MouseAction::Wheel(WheelDirection::Up, 1), 0, 0);
    assert_eq!(core.encode_mouse(&wheel_up), Some(b"\x1b[<64;1;1M".to_vec()));
    let wheel_down = mouse(MouseAction::Wheel(WheelDirection::Down, 2), 0, 0);
    assert_eq!(
      core.encode_mouse(&wheel_down),
      Some(b"\x1b[<65;1;1M\x1b[<65;1;1M".to_vec()),
      "两格滚轮是两份上报"
    );
    assert_eq!(
      core.encode_mouse(&press(MouseButton::Left, 300, 0)),
      Some(b"\x1b[<0;301;1M".to_vec())
    );
  }

  /// CORE-34：1002 / 1003 的移动上报（分后端原样）——1002 只报按住时的
  /// 移动（编号 +32），悬停不报；1003 悬停也报，没有按键时用 3 + 32。
  #[test]
  fn ghostty_drag_and_motion_reporting_follow_the_protocol_mode() {
    let drag = mouse(MouseAction::Motion(Some(MouseButton::Left)), 3, 2);
    let hover = mouse(MouseAction::Motion(None), 3, 2);
    let mut core = GhosttyCore::new(40, 10, 30);
    core.resize(40, 10, 8, 16);
    core.advance(b"\x1b[?1002h\x1b[?1006h");
    assert_eq!(core.encode_mouse(&drag), Some(b"\x1b[<32;4;3M".to_vec()));
    assert_eq!(core.encode_mouse(&hover), None, "1002 下悬停不上报");
    core.advance(b"\x1b[?1003h");
    assert_eq!(core.encode_mouse(&hover), Some(b"\x1b[<35;4;3M".to_vec()));
  }

  /// CORE-34：1005 与传统单字节编码（分后端原样）——1005 下三个字段都是
  /// 码点，超过 127 按 UTF-8 多字节发送；传统编码松开报 3 号（+32），
  /// 表达不了的坐标（超出 223）整份丢弃。alacritty 半边对溢出是截顶到
  /// 255，见 `contract::alacritty_utf8_mouse_encoding_sends_coordinates_as_codepoints`。
  #[test]
  fn ghostty_utf8_mouse_encoding_sends_coordinates_as_codepoints() {
    let mut core = GhosttyCore::new(400, 10, 30);
    core.resize(400, 10, 8, 16);
    // 列 300 → 码点 333（含 +1 与 +32 偏移），按 UTF-8 发两个字节
    core.advance(b"\x1b[?1000h\x1b[?1005h");
    assert_eq!(
      core.encode_mouse(&press(MouseButton::Left, 300, 0)),
      Some(vec![0x1b, b'[', b'M', 32, 0xc5, 0x8d, 33])
    );
    assert_eq!(
      core.encode_mouse(&press(MouseButton::Left, 2, 1)),
      Some(b"\x1b[M #\"".to_vec())
    );
    // 传统单字节：按下、松开（3 号占按钮字节位）与 1005 同形，只是坐标限单字节
    core.advance(b"\x1b[?1005l");
    assert_eq!(
      core.encode_mouse(&press(MouseButton::Left, 2, 1)),
      Some(b"\x1b[M #\"".to_vec())
    );
    let release = mouse(MouseAction::Release(MouseButton::Left), 2, 1);
    assert_eq!(core.encode_mouse(&release), Some(b"\x1b[M##\"".to_vec()), "松开报 3 号");
    assert_eq!(
      core.encode_mouse(&press(MouseButton::Left, 300, 0)),
      None,
      "传统编码表达不了的坐标整份丢弃"
    );
  }

  /// CORE-10：焦点上报字节来自库 focus encode（模式 1004 开启后）。
  #[test]
  fn ghostty_focus_bytes_come_from_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    assert_eq!(core.encode_focus(true), None);
    core.advance(b"\x1b[?1004h");
    assert_eq!(core.encode_focus(true), Some(b"\x1b[I".to_vec()));
    assert_eq!(core.encode_focus(false), Some(b"\x1b[O".to_vec()));
  }

  /// CORE-09：粘贴编码来自库（bracketed 包裹 + ESC 净化为空格）。
  #[test]
  fn ghostty_paste_bytes_come_from_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b[?2004h");
    assert_eq!(core.encode_paste("ls\n"), b"\x1b[200~ls\n\x1b[201~".to_vec());
    assert_eq!(core.encode_paste("a\x1bb"), b"\x1b[200~a b\x1b[201~".to_vec());
  }

  /// CORE-11：单击拖动 / 双击选词 / 三击选行（核心 Selection gesture）。
  #[test]
  fn ghostty_selection_click_drag_word_and_line() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    core.advance(b"hello world");
    // 单击拖过 "hello"：Right 半格含入目标格（side 的像素折算）
    core.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    core.extend_selection(4, 0, CellSide::Right);
    assert_eq!(core.selection_text().as_deref(), Some("hello"), "拖选含目标格");
    // Left 半格不含目标格：止于前一格
    core.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    core.extend_selection(4, 0, CellSide::Left);
    assert_eq!(core.selection_text().as_deref(), Some("hell"), "Left 止于前一格");

    // 双击选词（WORD 行为档，按下即产选区）
    core.begin_selection(7, 0, CellSide::Left, SelectionKind::Word);
    assert_eq!(
      core.selection_text().as_deref(),
      Some("world"),
      "词边界取库 Selection gesture"
    );

    // 三击选行（LINE 行为档）
    core.begin_selection(7, 0, CellSide::Left, SelectionKind::Line);
    let line = core.selection_text();
    let has_line = line.as_deref().is_some_and(|text| text.contains("hello world"));
    assert!(has_line, "行选覆盖整行：{line:?}");
  }

  /// 双击括号（CORE-11，库 Selection gesture 的 WORD 档原样）：库不取
  /// 括号配对段，选区只是括号自身（alacritty 上游会取配对段，见
  /// `contract::alacritty_selection_copies_word_line_block_and_hidden`）。
  #[test]
  fn ghostty_double_click_on_a_bracket() {
    let mut core = GhosttyCore::new(30, 3, 30);
    core.resize(30, 3, 8, 16);
    core.advance(b"fn call(a, b) end");
    core.begin_selection(7, 0, CellSide::Left, SelectionKind::Word);
    assert_eq!(core.selection_text().as_deref(), Some("("), "选区只是括号自身");
  }

  /// ADR-078 验收 C：松开路径——单击清残留；拖动 / 双击词 / 三击行的
  /// 选区保留。
  #[test]
  fn ghostty_finish_selection_keeps_semantic_selections() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    core.advance(b"hello world\r\nsecond line");

    // 单击不拖：cell 档按下不安装选区，松开后也没有（Ghostty 语义：
    // 单击清除，而这里无需清除——没有残留）
    core.begin_selection(2, 0, CellSide::Left, SelectionKind::Simple);
    let _ = core.finish_selection();
    assert!(core.selection_is_empty(), "单击后无选区");

    // 拖动后松开：保留
    core.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    core.extend_selection(4, 0, CellSide::Right);
    assert!(!core.finish_selection(), "拖动选区保留");
    assert_eq!(core.selection_text().as_deref(), Some("hello"));

    // 双击选词后松开：保留（语义按下即展开，不是拖动残留）
    core.begin_selection(7, 0, CellSide::Left, SelectionKind::Word);
    assert_eq!(core.selection_text().as_deref(), Some("world"));
    assert!(!core.finish_selection(), "词选保留");
    assert_eq!(core.selection_text().as_deref(), Some("world"));

    // 三击选行后松开：保留
    core.begin_selection(1, 1, CellSide::Left, SelectionKind::Line);
    assert!(!core.finish_selection(), "行选保留");
    assert!(core.selection_text().is_some_and(|text| text.contains("second")));

    // 已有选区时在空白处单击且不拖动：清除（Ghostty 的单击清除语义）
    core.begin_selection(30, 2, CellSide::Left, SelectionKind::Simple);
    assert!(core.finish_selection(), "单击清掉已有选区");
    assert!(core.selection_is_empty(), "清除后没有选区");
  }

  /// CORE-12：拖过视口边缘自动滚动（手势直驱）：指针像素越过视口上缘
  /// （缓冲 1px）时库报向上滚动，宿主滚一行并以 AUTOSCROLL_TICK 续拖，
  /// 选区延伸到滚入的历史行。生产入口是带纵向越界量的
  /// `extend_selection_over`（见 lib.rs 的同名测试），视图层把越界的拖动
  /// 传进来。
  #[test]
  fn ghostty_selection_autoscroll_at_edge() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    for index in 0..10 {
      core.advance(format!("line {index}\r\n").as_bytes());
    }
    let geometry = selection::geometry(40, 3, 8, 16);
    let anchor = selection::grid_ref_at(&core.terminal, 5, 2).unwrap();
    let pressed = core
      .gesture
      .press(
        &core.terminal,
        anchor,
        ffi::SurfacePosition { x: 40.0, y: 40.0 },
        SelectionKind::Simple,
      )
      .expect("press 成功");
    if let Some(pressed) = pressed {
      let _ = core.terminal.set_selection(Some(&pressed));
    }
    // 拖到视口上缘之外（y = 0 ≤ 1px 缓冲）：库报向上滚动
    let edge = selection::grid_ref_at(&core.terminal, 5, 0).unwrap();
    let dragged = core
      .gesture
      .drag(
        &core.terminal,
        edge,
        ffi::SurfacePosition { x: 40.0, y: 0.0 },
        geometry,
        false,
      )
      .expect("drag 成功");
    assert_eq!(
      selection::autoscroll(&core.terminal, &core.gesture),
      Some(true),
      "上缘报向上滚动"
    );
    let tick_event = core.gesture.tick_event();
    let ticked = selection::autoscroll_tick(
      &mut core.terminal,
      &mut core.gesture,
      tick_event,
      selection::AutoscrollTick {
        up: true,
        position: ffi::SurfacePosition { x: 44.0, y: 0.0 },
        pointer_column: 5,
        pointer_row: 0,
        geometry: &geometry,
        rectangle: false,
      },
    )
    .inspect(|selection| {
      let _ = core.terminal.set_selection(Some(selection));
    });
    assert!(ticked.is_some(), "tick 续拖产选区");
    let _ = dragged;
    assert!(
      core.display_offset() >= 1,
      "tick 滚动一行视口：offset={}",
      core.display_offset()
    );
    let text = core.selection_text();
    let reached = text.as_deref().is_some_and(|inner| inner.contains("line"));
    assert!(reached, "选区延伸到滚入的历史行：{text:?}");
  }

  /// CORE-13：矩形选区（Alt 拖动）。
  #[test]
  fn ghostty_selection_rectangle() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    core.advance(b"abcdefghij\r\nklmnopqrst\r\nuvwxyzabcd");
    core.begin_selection(2, 0, CellSide::Left, SelectionKind::Block);
    core.extend_selection(4, 2, CellSide::Right);
    let text = core.selection_text().expect("矩形选区有文本");
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines.len(), 3, "三行");
    assert!(lines.iter().all(|line| line.chars().count() == 3), "每行三列：{text:?}");
  }

  /// CORE-14：复制文本按 Ghostty 口径——软换行拼接成一行、行尾空白裁掉。
  #[test]
  fn ghostty_selection_copy_joins_wrapped_lines() {
    let mut core = GhosttyCore::new(20, 4, 30);
    core.resize(20, 4, 8, 16);
    // 24 字符在 20 列上软换行成两个物理行
    core.advance(b"aaaaaaaaaaaaaaaaaaaaaaaa");
    core.begin_selection(0, 0, CellSide::Left, SelectionKind::Line);
    let text = core.selection_text().expect("行选有文本");
    assert_eq!(text.trim_end(), "a".repeat(24), "软换行拼接：{text:?}");
    assert!(!text.contains('\n'), "复制是一行（拼接后）");
  }

  /// CORE-15：输出到达后选区跟随原文本（核心持有端点）。
  #[test]
  fn ghostty_selection_follows_scrolled_text() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    core.advance(b"line zero\r\nline one\r\n");
    core.begin_selection(0, 0, CellSide::Left, SelectionKind::Word);
    let picked = core.selection_text();
    // 新输出把选中行推进历史
    core.advance(b"new1\r\nnew2\r\nnew3\r\nnew4\r\n");
    let after = core.selection_text();
    assert_eq!(after, picked, "选区端点随文本滚动");
    let still_text = after.as_deref().is_some_and(|text| text.contains("line"));
    assert!(still_text, "仍指向原文本：{after:?}");
  }

  /// CORE-16：字面量搜索走核心——ASCII 字母不区分大小写（不再是智能
  /// 大小写）。
  #[test]
  fn ghostty_literal_search_ignores_ascii_case() {
    let mut core = GhosttyCore::new(40, 4, 30);
    core.advance(b"Error and error\r\nplain\r\nError again\r\nerror more\r\n");
    let down = core.search("error", false, SearchDirection::Forward);
    let SearchOutcome::Matched { total, .. } = down else {
      panic!("error 应命中：{down:?}");
    };
    assert_eq!(total, 4, "4 处全命中（ASCII 不分大小写）");
    let up = core.search("Error", false, SearchDirection::Backward);
    let SearchOutcome::Matched { total, .. } = up else {
      panic!("Error 应命中：{up:?}");
    };
    assert_eq!(total, 4, "大写模式同样 4 处（不是智能大小写）");
  }

  /// CORE-17：字面量搜索一次调用内跑完有界的 feed/tick，历史很大时也
  /// 收敛到命中；搜索期间输出照常喂入（不阻塞后续 advance）。
  #[test]
  fn ghostty_search_converges_over_a_large_history() {
    let mut core = GhosttyCore::new(40, 3, 100);
    for index in 0..3000 {
      core.advance(format!("needle {index}\r\n").as_bytes());
    }
    let outcome = core.search("needle", false, SearchDirection::Forward);
    let SearchOutcome::Matched { total, .. } = outcome else {
      panic!("历史里应有命中：{outcome:?}");
    };
    assert!(total > 0, "核心实留范围内有命中");
    core.advance(b"after-search\r\n");
    assert!(core.history_value() > 0, "搜索后输出照常进历史");
  }

  /// 字面量搜索的连续导航从当前命中续搜：同一行有两处命中时，第二次
  /// 向前落到第二处而不是停在原地（回归：目标只按视口缘选会打转）。
  #[test]
  fn ghostty_literal_search_advances_within_a_line() {
    let mut core = GhosttyCore::new(40, 4, 30);
    core.advance(b"alpha beta alpha\r\nplain\r\n");
    let first = core.search("alpha", false, SearchDirection::Forward);
    let SearchOutcome::Matched { line, .. } = first else {
      panic!("应命中：{first:?}");
    };
    assert_eq!(line, 0, "第一次落在第一行");
    assert_eq!(
      core.search_highlight(0).expect("第一次有高亮").columns,
      0..5,
      "第一处在行首"
    );
    let second = core.search("alpha", false, SearchDirection::Forward);
    let SearchOutcome::Matched { line, .. } = second else {
      panic!("应命中：{second:?}");
    };
    assert_eq!(line, 0, "第二处仍在第一行");
    assert_eq!(
      core.search_highlight(0).expect("第二次有高亮").columns,
      11..16,
      "第二处从当前命中之后续搜"
    );
    // 第三次回绕到行首
    core.search("alpha", false, SearchDirection::Forward);
    assert_eq!(core.search_highlight(0).expect("回绕后仍有高亮").columns, 0..5);
  }

  /// CORE-18：正则搜索是应用层扩展——核心不支持正则，`err+r` 由扩展给
  /// 出；无效正则回报 InvalidPattern。
  #[test]
  fn ghostty_regex_search_is_app_level() {
    let mut core = GhosttyCore::new(40, 4, 30);
    core.advance(b"err\r\nerror\r\n");
    // err.r 需要 5 个字符（err + 任意 + r）：只有 error 够长，err 不
    // 命中——量词语义/通配只在正则路径生效，字面模式把 . 当普通字符
    let hit = core.search("err.r", true, SearchDirection::Forward);
    let SearchOutcome::Matched { line, .. } = hit else {
      panic!("正则扩展应命中：{hit:?}");
    };
    assert_eq!(line, 1, "err.r 只命中 error（err 长度不足）");
    assert!(
      matches!(
        core.search("err", true, SearchDirection::Forward),
        SearchOutcome::Matched { line: 0, .. }
      ),
      "字面 err 命中第一行"
    );
    assert!(
      core.search("(", true, SearchDirection::Forward).is_invalid(),
      "无效正则如实回报"
    );
  }

  /// CORE-18：字面量搜索的匹配边界是库 Search 的口径，原样保留——同一
  /// 逻辑行内跨软折行命中（命中行是折行起始行），硬换行两侧不拼。跨折行
  /// 的命中本仓不做适配：高亮模型只有「一行 + 列区间」（ADR-015），终点在
  /// 下一行的区间画不出高亮。
  #[test]
  fn ghostty_literal_search_matches_within_a_logical_line() {
    // 6 列写 7 个字符：第 7 个字符折到下一行，两行是同一条逻辑行
    let mut core = GhosttyCore::new(6, 3, 30);
    core.resize(6, 3, 8, 16);
    core.advance(b"abcdefg");
    assert!(
      matches!(
        core.search("fg", false, SearchDirection::Forward),
        SearchOutcome::Matched { line: 0, total: 1 }
      ),
      "库 Search 跨软折行命中，命中行是折行起始行"
    );
    let highlight = core.search_highlight(0).expect("有活动匹配");
    assert_eq!(
      (highlight.columns.start, highlight.columns.end),
      (5, 1),
      "终点在下一行：区间原样给出（起 > 止的空区间），画面不高亮"
    );
    // 同一行内的命中照常高亮
    assert!(matches!(
      core.search("ef", false, SearchDirection::Forward),
      SearchOutcome::Matched { line: 0, .. }
    ));
    assert_eq!(core.search_highlight(0).map(|highlight| highlight.columns), Some(4..6));

    // 硬换行两侧不是同一逻辑行
    let mut core = GhosttyCore::new(6, 3, 30);
    core.resize(6, 3, 8, 16);
    core.advance(b"abcdef\r\nghi");
    assert!(
      matches!(
        core.search("fg", false, SearchDirection::Forward),
        SearchOutcome::NoMatch
      ),
      "硬换行两侧不拼"
    );
  }

  /// CORE-18：应用层正则按物理行逐行匹配——跨软折行、跨硬换行的模式都
  /// 不命中；同一行内跨格照常命中，高亮是这一段。
  #[test]
  fn ghostty_regex_search_stays_within_a_row() {
    let mut core = GhosttyCore::new(6, 3, 30);
    core.resize(6, 3, 8, 16);
    core.advance(b"abcdefg");
    for pattern in ["f.", "e.g"] {
      assert!(
        matches!(
          core.search(pattern, true, SearchDirection::Forward),
          SearchOutcome::NoMatch
        ),
        "正则逐物理行匹配：{pattern:?}"
      );
    }
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    core.advance(b"tail needle\r\nnext head\r\n");
    assert!(matches!(
      core.search(r"needle\s+next", true, SearchDirection::Forward),
      SearchOutcome::NoMatch
    ));
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    core.advance(b"one needle  two\r\n");
    assert!(matches!(
      core.search(r"needle\s+two", true, SearchDirection::Forward),
      SearchOutcome::Matched { line: 0, .. }
    ));
    assert_eq!(core.search_highlight(0).map(|highlight| highlight.columns), Some(4..15));
  }

  /// CORE-21：OSC 7 由核心上报为 Cwd 请求（不再前置剥离）。解析归
  /// `zhimaterm_base::cwd_uri`（与 PowerShell 集成的 OSC 7 扫描共用一份）：
  /// 非空 host 是 UNC 而不是丢弃，相对路径不是可恢复的目录。
  #[test]
  fn ghostty_reports_cwd_from_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b]7;file://server/share/tester/proj\x07");
    let requests = core.take_requests();
    #[cfg(windows)]
    let expected = std::path::Path::new(r"\\server\share\tester\proj");
    #[cfg(not(windows))]
    let expected = std::path::Path::new("/share/tester/proj");
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::Cwd(path) if path == expected)),
      "Cwd 请求带核心解析的路径：{requests:?}"
    );
    core.advance(b"\x1b]7;relative/path\x07");
    assert!(core.take_requests().is_empty(), "相对路径被拒，不出请求");
  }

  /// CORE-22：OSC 9 / 777 通知出 Notify 请求。
  #[test]
  fn ghostty_desktop_notification_request() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance("\x1b]9;构建完成\x07".as_bytes());
    assert!(
      core
        .take_requests()
        .iter()
        .any(|request| matches!(request, TermRequest::Notify { body, .. } if body == "构建完成")),
      "OSC 9 → Notify"
    );
    core.advance("\x1b]777;notify;部署;完成\x07".as_bytes());
    assert!(
      core
        .take_requests()
        .iter()
        .any(|request| matches!(request, TermRequest::Notify { title, body } if title == "部署" && body == "完成")),
      "OSC 777 → Notify（标题 + 正文）"
    );
  }

  /// CORE-23：OSC 9;4 进度各状态出 Progress 请求。
  #[test]
  fn ghostty_progress_request() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b]9;4;1;50\x07");
    assert!(matches!(
      core.take_requests().as_slice(),
      [TermRequest::Progress(ProgressState::Set { percent: Some(50) })]
    ));
    core.advance(b"\x1b]9;4;3\x07");
    assert!(matches!(
      core.take_requests().as_slice(),
      [TermRequest::Progress(ProgressState::Indefinite)]
    ));
    core.advance(b"\x1b]9;4;4\x07");
    assert!(matches!(
      core.take_requests().as_slice(),
      [TermRequest::Progress(ProgressState::Pause { .. })]
    ));
    core.advance(b"\x1b]9;4;0\x07");
    assert!(matches!(
      core.take_requests().as_slice(),
      [TermRequest::Progress(ProgressState::Remove)]
    ));
  }

  /// CORE-24：OSC 133 出命令标记，导航滚动视口。
  #[test]
  fn ghostty_command_marks_and_navigation() {
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07prompt> \x1b]133;B\x07\x1b]133;C;cmdline=cargo build\x07\x1b]133;D;0\x07output\r\n");
    let marks = core
      .take_requests()
      .into_iter()
      .find_map(|request| match request {
        TermRequest::CommandMarks(marks) => Some(marks),
        _ => None,
      })
      .expect("应有 CommandMarks 请求");
    // 命令文本取自 C 带出的 cmdline（核心解码）；退出码取自 D
    assert_eq!(
      marks.iter().find_map(|mark| mark.command.clone()).as_deref(),
      Some("cargo build"),
      "命令文本取自 cmdline：{marks:?}"
    );
    assert!(
      marks.iter().any(|mark| mark.exit_code == Some(0)),
      "退出码取自 D：{marks:?}"
    );
    assert!(core.has_marks(), "有标记");

    for index in 0..20 {
      core.advance(format!("out {index}\r\n").as_bytes());
    }
    core.scroll(10);
    assert!(core.jump_mark(MarkDirection::Previous), "previous 有动作");
    let after_previous = core.display_offset();
    assert!(after_previous > 0, "滚到更早的提示符：{after_previous}");
    assert!(core.jump_mark(MarkDirection::Next), "next 有动作");
    core.jump_mark(MarkDirection::Next);
    core.jump_mark(MarkDirection::Next);
    assert_eq!(core.display_offset(), 0, "next 越过最新提示符回到底部");
  }

  /// CORE-24：shell 没带 cmdline 时，命令文本取 B–C 区间被核心标为输入的格。
  #[test]
  fn ghostty_command_text_falls_back_to_input_cells() {
    let command = |core: &mut GhosttyCore| {
      core
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
          TermRequest::CommandMarks(marks) => Some(marks),
          _ => None,
        })
        .and_then(|marks| marks.iter().find_map(|mark| mark.command.clone()))
    };

    // 提示符格（语义 prompt）不算命令；格间空格原样保留
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07prompt> \x1b]133;B\x07cargo  test\x1b]133;C\x07\x1b]133;D;0\x07output\r\n");
    assert_eq!(command(&mut core).as_deref(), Some("cargo  test"));

    // 反斜杠续行：两行输入格按行拼接
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07p> \x1b]133;B\x07echo a\\\r\nb\x1b]133;C\x07");
    assert_eq!(command(&mut core).as_deref(), Some("echo a\\\nb"));

    // B 到 C 之间的输出都算输入（多行粘贴）；首行已滚进历史，按 HISTORY
    // 坐标读——按活动屏坐标查会读成同列的另一行
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07p> \x1b]133;B\x07cargo test\r\na\r\nb\r\nc\r\nd\r\n\x1b]133;C\x07");
    assert_eq!(command(&mut core).as_deref(), Some("cargo test\na\nb\nc\nd"));

    // cmdline 由核心解码：printf %q 风格转义，或 cmdline_url 的百分号编码
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07p> \x1b]133;B\x07\x1b]133;C;cmdline=echo\\ a\x07");
    assert_eq!(command(&mut core).as_deref(), Some("echo a"));
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07p> \x1b]133;B\x07\x1b]133;C;cmdline_url=ls%20-la\x07");
    assert_eq!(command(&mut core).as_deref(), Some("ls -la"));

    // 解不开的 cmdline 与裸的 C;文本 都按「没带」处理，回落到输入格（此处为空）
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07p> \x1b]133;B\x07\x1b]133;C;cmdline='bad\x07");
    assert_eq!(command(&mut core).as_deref(), Some(""));
    let mut core = GhosttyCore::new(40, 4, 100);
    core.advance(b"\x1b]133;A\x07p> \x1b]133;B\x07\x1b]133;C;bare text\x07");
    assert_eq!(command(&mut core).as_deref(), Some(""));
  }

  /// 边缘自动滚动只属于本地选区拖动（CORE-11）：程序接管鼠标期间没有
  /// 选区手势，越界拖动不得滚动视口——否则 vim / htop 里把指针拖出
  /// 网格会拖走终端的滚动历史。
  #[test]
  fn overshoot_without_a_selection_gesture_does_not_scroll() {
    let mut core = GhosttyCore::new(20, 4, 100);
    core.resize(20, 4, 8, 16);
    core.advance(b"\x1b[?1000h\x1b[?1006h");
    for index in 0..30 {
      core.advance(format!("line {index}\r\n").as_bytes());
    }
    core.scroll(10);
    assert_eq!(core.display_offset(), 10);
    for _ in 0..5 {
      core.extend_selection_over(5, 3, CellSide::Left, Some(crate::VerticalOvershoot::Down(20.0)));
    }
    assert_eq!(core.display_offset(), 10, "没有选区手势时越界拖动不滚动");
    assert!(core.selection_is_empty());

    // 对照：本地选区拖动中，向下越界一个 tick 恰好向底部滚一行
    core.advance(b"\x1b[?1000l\x1b[?1006l");
    core.begin_selection(5, 1, CellSide::Left, SelectionKind::Simple);
    core.extend_selection_over(5, 3, CellSide::Left, Some(crate::VerticalOvershoot::Down(20.0)));
    assert_eq!(core.display_offset(), 9, "选区拖动越界应向下滚一行");
    core.extend_selection_over(5, 3, CellSide::Left, Some(crate::VerticalOvershoot::Down(20.0)));
    assert_eq!(core.display_offset(), 8, "每个 tick 恰好滚一行");
  }

  /// CORE-25：明暗应答（CSI ? 996 n）与 2031 上报。
  #[test]
  fn ghostty_answers_and_reports_color_scheme() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.set_color_scheme_dark(true);
    core.advance(b"\x1b[?996n");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("997;1"))),
      "深色查询应答 997;1（核心把 996 查询答成上报编码，color_scheme.h 口径）：{requests:?}"
    );
    core.advance(b"\x1b[?2031h");
    core.take_requests();
    core.set_color_scheme_dark(false);
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("997;2"))),
      "浅色上报 997;2：{requests:?}"
    );
    core.set_color_scheme_dark(true);
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("997;1"))),
      "深色上报 997;1：{requests:?}"
    );
  }

  /// CORE-26：OSC 22 的形状读核心自记的状态；鼠标上报开启时优先回落
  /// 箭头（程序的请求让位），关闭后恢复程序请求的形状。
  #[test]
  fn ghostty_osc22_pointer_shape() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b]22;pointer\x07");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PointerShape(PointerShape::Pointer))),
      "pointer 形状来自核心：{requests:?}"
    );
    // 鼠标上报开启：箭头优先，程序的 pointer 让位
    core.advance(b"\x1b[?1000h");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PointerShape(PointerShape::Default))),
      "上报开启回落默认箭头：{requests:?}"
    );
    // 上报关闭：回到程序仍请求着的 pointer（核心没有丢掉它）
    core.advance(b"\x1b[?1000l");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PointerShape(PointerShape::Pointer))),
      "上报关闭恢复程序请求的形状：{requests:?}"
    );
    // 空 OSC 22 是核心的「清掉请求」：回 TEXT
    core.advance(b"\x1b]22;\x07");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PointerShape(PointerShape::Text))),
      "空 OSC 22 回到文本光标：{requests:?}"
    );
  }

  /// CORE-27：历史上限原样上报（core 实际保留多少就报多少，不钳回配置
  /// 上限）。实测注记：libghostty-vt 1.0.0 在行上限 + 均匀短行大流量下
  /// 页粒度修剪会**低于**配置上限（5000 行、上限 1000 → 实留 470；BDD
  /// 预期「不小于配置值」与核心实测相悖，已记入交棒汇报与
  /// vt-support-matrix）；本测试钉的是「原样上报」本身。
  #[test]
  fn ghostty_history_reports_what_the_core_keeps() {
    let mut core = GhosttyCore::new(40, 3, 1000);
    for index in 0..5000 {
      core.advance(format!("line {index}\r\n").as_bytes());
    }
    let history = core.history_value();
    assert!(history > 0, "上报核心实留值：{history}");
    assert_eq!(
      history,
      core.terminal.scrollback_rows().unwrap_or(0),
      "上报值 = 核心实留值（不钳制）"
    );
    core.scroll(10_000);
    let offset = core.display_offset();
    assert!(offset <= history, "回看不超过上报历史：{offset}/{history}");
  }

  /// CORE-28（Windows）：resize 不回拉历史——ConPTY 自带一屏，核心回拉
  /// 只会重复。增高时历史行数不变、屏上内容不动。
  #[cfg(windows)]
  #[test]
  fn ghostty_resize_appends_blank_rows_on_windows() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"l1\r\nl2\r\nl3\r\nl4\r\nl5");
    let history_before = core.history_value();
    core.resize(40, 8, 8, 16);
    assert_eq!(core.history_value(), history_before, "历史不被回拉");
    core.scroll_to_bottom();
    let mut buffer = RowBuffer::default();
    core.read_row(2, &mut buffer);
    let text: String = buffer.cells[..2].iter().map(|cell| cell.c).collect();
    assert_eq!(text, "l5", "底行内容不动");
  }

  /// CORE-29：同步输出定格帧在 BSU 回调时刻抓取（BSU 之后的输出不在
  /// 定格帧里，ESU 后放出）。
  #[test]
  fn ghostty_sync_hold_freezes_the_frame_at_bsu() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"stable");
    core.advance(b"\x1b[?2026hNEW");
    let mut frame = ViewportFrame::new();
    core.read_viewport(&mut frame);
    let frozen: String = frame
      .rows
      .iter()
      .map(|row| row.cells.iter().map(|cell| cell.c).collect::<String>())
      .collect();
    assert!(!frozen.contains("NEW"), "定格帧不含 BSU 后的输出：{frozen:?}");
    assert!(core.sync_deadline().is_some(), "超时时刻已记");
    core.advance(b"\x1b[?2026l");
    core.read_viewport(&mut frame);
    let released: String = frame
      .rows
      .iter()
      .map(|row| row.cells.iter().map(|cell| cell.c).collect::<String>())
      .collect();
    assert!(released.contains("NEW"), "ESU 后放出缓冲内容：{released:?}");
  }

  /// CORE-30：行内尺寸上报（2048）随模式开关与几何变化（核心原生）。
  #[test]
  fn in_band_resize_reports_follow_the_core() {
    let mut core = GhosttyCore::new(12, 6, 30);
    core.resize(12, 6, 8, 16);
    core.advance(b"\x1b[?2048h");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("\x1b[48;6;12;96;96t"))),
      "开启即上报当前尺寸：{requests:?}"
    );
    assert!(core.mode_flag(vt::Mode::new(2048, false)), "模式 2048 已设");
    core.advance(b"\x1b[?2048$p");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("2048;1"))),
      "DECRPM 应答已设置：{requests:?}"
    );
    core.resize(5, 3, 10, 20);
    core.advance(b"");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("\x1b[48;3;5;60;50t"))),
      "resize 上报新尺寸：{requests:?}"
    );
    core.advance(b"\x1b[?2048l");
    core.take_requests();
    core.resize(8, 4, 10, 20);
    assert!(
      core
        .take_requests()
        .iter()
        .all(|request| !matches!(request, TermRequest::PtyWrite(text) if text.contains("\x1b[48;"))),
      "关闭后无尺寸上报"
    );
  }

  /// CORE-31：尺寸上报晚于 PTY 尺寸生效——核心 resize 返回时网格已是
  /// 新尺寸，随后才产生上报字节。
  #[test]
  fn in_band_resize_report_follows_the_pty_resize() {
    let mut core = GhosttyCore::new(12, 6, 30);
    core.resize(12, 6, 8, 16);
    core.advance(b"\x1b[?2048h");
    core.take_requests();
    core.resize(5, 3, 10, 20);
    core.advance(b"\x1b[14t");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("\x1b[4;60;50t"))),
      "PTY 新尺寸先生效（像素查询按新几何）：{requests:?}"
    );
    core.advance(b"\x1b[?2048l");
    core.take_requests();
    core.resize(6, 4, 10, 20);
    assert!(
      core
        .take_requests()
        .iter()
        .all(|request| !matches!(request, TermRequest::PtyWrite(text) if text.contains("\x1b[48;"))),
      "关着 2048 的 resize 不写上报"
    );
  }

  /// GX-04：两帧动画按帧间隔推进（`a=T` 首帧 + `a=f` 次帧 + `z=` 间隔，
  /// `a=a,r=1,z=` 设根帧间隔）；跨帧后 generation 变化（纹理缓存失效）；
  /// 删除宿主图像后不再返回下一帧时刻。
  #[test]
  fn kitty_animation_advances_by_frame_delay() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    if !core.image_protocol_enabled() {
      return;
    }
    // 1x1 RGBA（4 字节 payload，c=1,r=1 上传即放置）
    // 官方测试原版（i=1, /wAA/w==）
    core.advance(b"\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=10;/wAA/w==\x1b\x07\x1b_Ga=f,f=32,s=1,v=1,i=10,z=40;AAD//w==\x1b\x07\x1b_Ga=a,i=10,r=1,z=30\x1b\x07\x1b_Ga=a,i=10,s=3\x1b\x07");
    core.take_requests();

    // 推进：返回下一帧时刻
    let next = core.animation_tick(1000);
    assert!(next.is_some(), "有动画在播：{next:?}");
    let next_ms = next.expect("next");
    assert_eq!(next_ms, 1030, "下一帧 = now + 根帧 30ms：{next_ms}");

    // 跨帧推进后 generation 变化（纹理缓存按代次失效，GX-04b）
    let mut render = core.render.borrow_mut();
    render.update(&core.terminal).expect("渲染态更新");
    let generation_before = render.image_placements_generation();
    drop(render);
    core.animation_tick(next_ms);
    let mut render = core.render.borrow_mut();
    render.update(&core.terminal).expect("渲染态更新");
    let generation_after = render.image_placements_generation();
    drop(render);
    assert_ne!(generation_before, 0, "放置存在");
    assert_ne!(generation_before, generation_after, "帧切换后 generation 变化");

    // 删除宿主图像后不再推进
    core.advance(b"\x1b_Ga=d,d=i,i=10,q=1\x1b\x07");
    core.take_requests();
    assert_eq!(core.animation_tick(5000), None, "删除后无动画");
  }

  /// GX-01（ADR-078 对账后）：无载荷探针由核心自行处置——它选择拒
  /// （EINVAL: invalid data），宿主不代答；终端状态不变。
  #[test]
  fn kitty_dummy_probe_is_answered_by_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b_Ga=q,f=24,s=10,v=10,i=31\x1b\\");
    let requests = core.take_requests();
    assert!(
      requests.iter().any(
        |request| matches!(request, TermRequest::PtyWrite(text) if text == "\x1b_Gi=31;EINVAL: invalid data\x1b\\")
      ),
      "核心的原生应答原样透传：{requests:?}"
    );
    core.render.get_mut().update(&core.terminal).expect("渲染态更新");
    assert_eq!(core.render.get_mut().image_placements_generation(), 0, "无放置");
  }

  /// ADR-078 验收 F：单边超库上限（10000）的无载荷探针如实回
  /// dimensions too large——代答阈值与核心一致，不给核心会拒的图背书。
  #[test]
  fn kitty_probe_side_over_core_max_reports_too_large() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b_Ga=q,f=24,s=10001,v=1,i=71\x1b\\");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("dimensions too large"))),
      "10001 应答 too large：{requests:?}"
    );
  }

  /// GX-02：尺寸超限如实回 dimensions too large；未放开的介质回
  /// unsupported medium。
  #[test]
  fn kitty_probe_reports_size_and_medium_errors() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b_Ga=q,f=24,s=100000,v=1,i=41\x1b\\");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("dimensions too large"))),
      "超限应答：{requests:?}"
    );
    core.advance(b"\x1b_Ga=q,t=f,f=24,s=1,v=1,i=42\x1b\\");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("unsupported medium"))),
      "未放开介质应答：{requests:?}"
    );
  }

  /// GX-03：代答不碰其他命令——静默 / 分块 / 图像编号 / e= 探针与显示
  /// 命令的应答全部来自核心。
  #[test]
  fn kitty_probe_rewrite_leaves_other_commands_alone() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b_Ga=q,e=1,i=51\x1b\\");
    core.advance(b"\x1b_Ga=q,q=1,i=52\x1b\\");
    core.advance(b"\x1b_Ga=q,q=2,i=53\x1b\\");
    core.advance(b"\x1b_Ga=q,m=1,i=54\x1b\\");
    core.advance(b"\x1b_Ga=q,I=9,i=55\x1b\\");
    let requests = core.take_requests();
    // 这些探针核心自己回 EINVAL 错误（实测）：代答不接管它们，应答保持
    // 核心原文（没有一条被改写成 OK）
    assert!(
      requests
        .iter()
        .all(|request| !matches!(request, TermRequest::PtyWrite(text) if text.contains(";OK"))),
      "非接管探针保持核心原文应答：{requests:?}"
    );
    core.resize(40, 3, 8, 16);
    core.advance(b"\x1b_Ga=T,f=32,s=2,v=2,i=56,q=1;/wAA/wD/AP8AAP///////w==\x1b\\");
    assert!(
      core
        .take_requests()
        .iter()
        .all(|request| !matches!(request, TermRequest::PtyWrite(_))),
      "静默显示命令无应答"
    );
    core.render.get_mut().update(&core.terminal).expect("渲染态更新");
    assert!(
      core.render.get_mut().image_placements_generation() > 0,
      "显示命令正常入库"
    );
  }

  /// 探针跨读取块到达时核心自己拼装并应答；字节流原块直写，宿主不
  /// 在块边界上观察任何东西。
  #[test]
  fn kitty_probe_split_across_reads_is_answered_by_the_core() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"\x1b_Ga=q,f=24,s=10,v=10,i=61");
    assert!(core.take_requests().is_empty(), "半条命令不产生应答");
    core.advance(b"\x1b\\");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("i=61"))),
      "跨块的探针由核心应答：{requests:?}"
    );
    core.resize(40, 3, 8, 16);
    core.advance(b"\x1b_Ga=T,f=32,s=2,v=2,i=62,q=1;/wAA/wD/AP8AAP///////w==\x1b\\");
    assert!(
      core
        .take_requests()
        .iter()
        .all(|request| !matches!(request, TermRequest::PtyWrite(text) if text.contains(";OK"))),
      "显示命令应答原样（静默）"
    );
    core.render.get_mut().update(&core.terminal).expect("渲染态更新");
    assert!(core.render.get_mut().image_placements_generation() > 0, "图像正常入库");
  }

  /// RS-05：快照导出不改动终端（不写字节、不发请求、画面不变）。
  #[test]
  fn snapshot_encode_leaves_the_terminal_untouched() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.advance(b"content\r\nmore");
    let before = core.viewport_text();
    let snapshot = core.export_snapshot().expect("导出成功");
    assert!(!snapshot.is_empty());
    assert!(core.take_requests().is_empty(), "导出不发请求");
    assert_eq!(core.viewport_text(), before, "画面不变");
  }

  /// RS-06/07/10/11：快照恢复——内容一致、旧内容进历史、分界行在、
  /// 模式复位、未完成序列不接新输出。
  #[test]
  fn snapshot_restore_round_trip_and_reshape() {
    let mut source = GhosttyCore::new(20, 3, 100);
    source.resize(20, 3, 8, 16);
    source.advance(b"\x1b[31mred line\x1b[0m\r\nsecond\r\nthird\r\nhistory one\r\nhistory two\r\n");
    source.advance(b"\x1b]52;c; partial");
    let snapshot = source.export_snapshot().expect("导出");

    let mut restored =
      GhosttyCore::restore_from_snapshot(&snapshot, 20, 3, 8, 16, 100, "--- divider ---").expect("恢复成功");
    // RS-07：旧内容整体位于滚动历史，历史自旧到新以分界行结尾（分界行
    // 紧跟旧内容，中间不夹整形产生的空行）；视口全空，光标 (0,0)。
    let mut lines_text: Vec<String> = Vec::new();
    let mut buffer = RowBuffer::default();
    let history = restored.history_value();
    for line in -(history as i32)..=0i32 {
      restored.read_row(line, &mut buffer);
      let mut text = String::new();
      for cell in buffer.cells.iter() {
        text.push(cell.c);
      }
      lines_text.push(text.trim_end().to_owned());
    }
    // 导出时旧屏是 ["history one", "history two", 空]（末行是光标所在的
    // 空行），整屏进历史后只有这一个空行，分界行紧随其后；最后一项是
    // 视口首行。逐行精确比对，不过滤空行——过滤会把整形多滚出来的空行
    // 藏起来。
    assert_eq!(
      lines_text,
      [
        "red line",
        "second",
        "third",
        "history one",
        "history two",
        "",
        "--- divider ---",
        "",
      ],
      "历史自旧到新：旧内容、旧屏自带的空行、分界行，然后是空视口"
    );
    // 分界行带暗淡样式
    restored.read_row(-1, &mut buffer);
    assert!(buffer.cells.iter().any(|cell| cell.dim), "分界行暗淡");
    // 视口全空
    assert_eq!(restored.viewport_text(), "\n\n", "视口三行全空（join 后两个分隔符）");
    // 光标 (0,0)
    assert_eq!(restored.terminal.cursor_x(), Ok(0), "光标复位到行首");
    assert_eq!(restored.terminal.cursor_y(), Ok(0), "光标复位到屏顶");
    // RS-11：半个 OSC 52 不接新输出
    restored.advance(b"rest\x07");
    let requests = restored.take_requests();
    assert!(
      requests
        .iter()
        .all(|request| !matches!(request, TermRequest::ClipboardStore(_))),
      "半个 OSC 52 不接新输出（不写剪贴板）：{requests:?}"
    );
  }

  /// RS-10：旧程序的模式不带入新会话——DECSTR + 显式清关键私有模式。
  #[test]
  fn restored_modes_are_reset_before_the_new_program() {
    let mut source = GhosttyCore::new(20, 3, 100);
    source.resize(20, 3, 8, 16);
    // 旧程序留下的模式：DECAWM 关、原点、插入、应用小键盘、鼠标全家、
    // 括号粘贴、同步输出、2027、kitty flag、光标隐藏、滚动区域
    source.advance(b"\x1b[?7l\x1b[?6h\x1b[4h\x1b[?1h\x1b[?1005h\x1b[?1015h\x1b[?1016h\x1b[?1007h\x1b[?2004h\x1b[?2026h\x1b[?2027h\x1b[?25l\x1b[2;5r\x1b[>1u\x1b[3;1H");
    let snapshot = source.export_snapshot().expect("导出");

    let mut restored =
      GhosttyCore::restore_from_snapshot(&snapshot, 20, 3, 8, 16, 100, "--- divider ---").expect("恢复成功");
    // DECAWM 恢复开（默认）
    assert!(restored.mode_flag(vt::Mode::new(7, false)), "DECAWM 开");
    assert!(!restored.mode_flag(vt::Mode::new(6, false)), "原点模式关");
    assert!(!restored.mode_flag(vt::Mode::new(4, true)), "插入模式关");
    assert!(!restored.mode_flag(vt::Mode::new(1, false)), "DECCKM 关");
    for mode in [1005u16, 1015, 1016, 1007, 2004, 2026] {
      assert!(!restored.mode_flag(vt::Mode::new(mode, false)), "模式 {mode} 关");
    }
    // 2027 簇模式是本仓构造默认（开，ADR-051 簇口径的根因），不算旧
    // 程序状态
    assert!(restored.mode_flag(vt::Mode::new(2027, false)), "簇模式保持本仓默认开");
    assert_eq!(restored.terminal.kitty_keyboard_flags().unwrap(), 0, "kitty flag 清零");
    assert!(restored.mode_flag(vt::Mode::new(25, false)), "光标可见");
    // 滚动区域回全屏（DECOM 关 + DECSTBM 全屏后，光标可到第 1 行）
    restored.advance(b"\x1b[1;1HX");
    restored.terminal.events().for_each(|_| {});
    let mut buffer = RowBuffer::default();
    restored.read_row(0, &mut buffer);
    assert_eq!(buffer.cells[0].c, 'X', "滚动区域全屏（首行可写）");
    // 新 shell 自己开的模式照常生效（RS-10 后半）
    restored.advance(b"\x1b[?2004h");
    assert!(restored.mode_flag(vt::Mode::new(2004, false)), "新模式照常生效");
  }

  /// 网格全行（自最旧历史行到屏幕末行）的行文本：RS-09 的逐行比对用。
  fn grid_rows(core: &mut GhosttyCore) -> Vec<String> {
    let history = core.history_value() as i32;
    let mut rows = Vec::new();
    let mut buffer = RowBuffer::default();
    for line in -history..=(core.screen_lines() as i32 - 1) {
      core.read_row(line, &mut buffer);
      let mut text = String::new();
      for cell in buffer.cells.iter() {
        text.push(cell.c);
      }
      rows.push(text.trim_end().to_owned());
    }
    rows
  }

  /// 标准带填充 base64（kitty 协议的载荷编码）。本 crate 不依赖 base64
  /// crate，GX-06 的文件路径载荷在这里现编。
  fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.as_chunks::<3>().0 {
      let bits = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
      for shift in [18u32, 12, 6, 0] {
        out.push(TABLE[((bits >> shift) & 0x3f) as usize] as char);
      }
    }
    match data.len() % 3 {
      1 => {
        let bits = u32::from(data[data.len() - 1]) << 16;
        out.push(TABLE[((bits >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((bits >> 12) & 0x3f) as usize] as char);
        out.push_str("==");
      }
      2 => {
        let bits = (u32::from(data[data.len() - 2]) << 16) | (u32::from(data[data.len() - 1]) << 8);
        for shift in [18u32, 12, 6] {
          out.push(TABLE[((bits >> shift) & 0x3f) as usize] as char);
        }
        out.push('=');
      }
      _ => {}
    }
    out
  }

  /// RS-11：上个程序的输出停在半个 OSC 52 里时，快照不保存解析器的半截
  /// 序列；恢复后解析器在 ground 态，新程序的第一批输出按普通文本上屏，
  /// 两者不拼成一条完整的 OSC 52，剪贴板没有被写。
  #[test]
  fn restored_continuation_never_meets_new_output() {
    // 对照：完整的 OSC 52 会经核心出 ClipboardStore（证明检测路径有效）
    let mut live = GhosttyCore::new(20, 3, 100);
    live.advance(b"\x1b]52;c;aGVsbG8=\x07");
    assert!(
      matches!(live.take_requests().as_slice(), [TermRequest::ClipboardStore(text)] if text == "hello"),
      "完整 OSC 52 应写剪贴板"
    );

    let mut source = GhosttyCore::new(20, 3, 100);
    source.advance(b"before\x1b]52;c;");
    let snapshot = source.export_snapshot().expect("导出");

    let mut restored =
      GhosttyCore::restore_from_snapshot(&snapshot, 20, 3, 8, 16, 100, "--- divider ---").expect("恢复成功");
    restored.advance(b"AAAA\x07");
    let requests = restored.take_requests();
    assert!(
      requests
        .iter()
        .all(|request| !matches!(request, TermRequest::ClipboardStore(_))),
      "半个 OSC 52 不接新输出（不写剪贴板）：{requests:?}"
    );
    // 新输出按文本上屏，而不是被当成上个序列的载荷吞掉
    let text = restored.viewport_text();
    assert!(text.contains("AAAA"), "新输出按普通文本上屏：{text:?}");
  }

  /// RS-12（核心半边）：解码与恢复整形不外泄——快照携带的标题、pwd 状态
  /// 不重放，整形产生的请求队列保持为空，事件也不外泄。
  #[test]
  fn restore_emits_no_requests() {
    let mut source = GhosttyCore::new(20, 3, 100);
    source.resize(20, 3, 8, 16);
    // 快照带上标题与 pwd；通知、进度、铃声先在源会话走一遍事件面
    source.advance(b"\x1b]0;old title\x07\x1b]7;file://host/home/old\x07");
    source.advance("\x1b]9;构建完成\x07".as_bytes());
    source.advance(b"\x1b]9;4;1;50\x07");
    source.advance(b"content\x07");
    assert!(!source.take_requests().is_empty(), "源会话有事件面输出");
    let snapshot = source.export_snapshot().expect("导出");

    let mut restored =
      GhosttyCore::restore_from_snapshot(&snapshot, 20, 3, 8, 16, 100, "--- divider ---").expect("恢复成功");
    assert!(
      restored.take_requests().is_empty(),
      "恢复之后立即取请求为空：不写 PTY、不写剪贴板、不发标题 / 通知 / 进度"
    );
    assert_eq!(restored.terminal.events().count(), 0, "整形期间的事件已排空，不外泄");
  }

  /// RS-13：两张 kitty 图像随快照恢复（其中一张已滚入历史）。恢复后回看，
  /// 两张图的放置（id、所在行列、像素代数与位图）与原会话一致。
  #[test]
  fn restored_images_keep_their_placements() {
    let mut source = GhosttyCore::new(20, 5, 100);
    source.resize(20, 5, 8, 16);
    if !source.image_protocol_enabled() {
      return;
    }
    // 两张 1×1 图：A 在屏首行首列，B 在第三行第三列；随后输出让 A 滚入历史
    source.advance(b"\x1b[1;1H\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=21,q=1;/wAA/w==\x1b\x07");
    source.advance(b"\x1b[3;3H\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=22,q=1;AAD//w==\x1b\x07");
    source.advance(b"\r\n\r\n\r\n\r\n\r\n");

    // 两侧都回看到最旧内容：视口都从内容的第 0 行开始，放置的视口坐标才可比
    source.scroll(100);
    let mut expected = ViewportFrame::new();
    source.read_viewport(&mut expected);
    let snapshot = source.export_snapshot().expect("导出");

    let mut restored =
      GhosttyCore::restore_from_snapshot(&snapshot, 20, 5, 8, 16, 100, "--- divider ---").expect("恢复成功");
    restored.scroll(100);
    let mut actual = ViewportFrame::new();
    restored.read_viewport(&mut actual);

    let by_id = |frame: &ViewportFrame| -> Vec<ImagePlacement> {
      let mut images = frame.images.clone();
      images.sort_by_key(|placement| placement.image_id);
      // 像素代数计数器不跨快照延续（恢复侧从新计数器重新起算），缓存键
      // 语义只要求「变化即失效」；场景口径是放置信息本身（id、行列、像素）
      for image in images.iter_mut() {
        image.generation = 0;
      }
      images
    };
    assert_eq!(by_id(&expected).len(), 2, "两张图都在放置：{:?}", expected.images);
    assert_eq!(by_id(&expected), by_id(&actual), "恢复后两张图的放置与原会话一致");
  }

  /// RS-09：恢复按核心语义重排——快照先按原尺寸解码、再 resize 到目标
  /// 尺寸，全部内容行与「对同一份真实会话直接 resize」逐行一致；旧屏与
  /// 分界行整体进历史，历史行数不因恢复流程本身减少。
  #[test]
  fn restored_snapshot_resizes_like_a_live_terminal() {
    let mut source = GhosttyCore::new(120, 6, 200);
    source.resize(120, 6, 8, 16);
    // 长短行混合：121 字符的行在 120 列上占两行，80 列下 reflow 后仍是两行
    for index in 0..8 {
      source.advance(format!("{}{}\r\n", "long".repeat(30), index).as_bytes());
    }
    source.advance(b"tail line\n");
    let snapshot = source.export_snapshot().expect("导出");

    // 对照组：同一份真实会话直接 resize 到 80 列
    source.resize(80, 6, 8, 16);
    let live_rows = grid_rows(&mut source);
    let live_history = source.history_value();

    let mut restored =
      GhosttyCore::restore_from_snapshot(&snapshot, 80, 6, 8, 16, 200, "--- divider ---").expect("恢复成功");
    let restored_rows = grid_rows(&mut restored);

    assert!(restored_rows.len() > live_rows.len(), "旧屏与分界行整体进了历史");
    assert_eq!(
      &restored_rows[..live_rows.len()],
      live_rows.as_slice(),
      "重排结果与核心对真实会话做同样 resize 一致"
    );
    assert_eq!(
      restored_rows[live_rows.len()].trim_end(),
      "--- divider ---",
      "分界行紧随旧内容"
    );
    assert!(
      restored_rows[live_rows.len() + 1..].iter().all(|row| row.is_empty()),
      "其后只剩空视口行"
    );
    assert!(
      restored.history_value() > live_history,
      "历史行数不因恢复流程本身减少：恢复后 {}，直接 resize 的对照 {}",
      restored.history_value(),
      live_history
    );
  }

  /// GX-05（核心半边）：动画播放中 `animation_tick` 返回下一帧时刻；kitty
  /// 图像删除命令（`a=d,d=i,i=<id>`，graphics_command.zig Delete 的按 id
  /// 删除）删掉图像后不再返回时刻——worker 据此停止排唤醒。备用屏期间不
  /// 排动画由 session 侧覆盖。
  #[test]
  fn kitty_animation_stops_with_the_session() {
    let mut core = GhosttyCore::new(40, 3, 30);
    core.resize(40, 3, 8, 16);
    if !core.image_protocol_enabled() {
      return;
    }
    // 1×1 两帧动画（a=T 根帧 + a=f 次帧 + a=a,r=1,z=30 根帧间隔 30ms +
    // a=a,s=3 进入播放态——graphics_exec.zig controlAnimation 的状态键）
    core.advance(b"\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=31;/wAA/w==\x1b\x07\x1b_Ga=f,f=32,s=1,v=1,i=31,z=40;AAD//w==\x1b\x07\x1b_Ga=a,i=31,r=1,z=30\x1b\x07\x1b_Ga=a,i=31,s=3\x1b\x07");
    core.take_requests();
    assert_eq!(core.animation_tick(1000), Some(1030), "播放中返回下一帧时刻");
    core.advance(b"\x1b_Ga=d,d=i,i=31,q=1\x1b\x07");
    core.take_requests();
    assert_eq!(core.animation_tick(5000), None, "图像删除后动画停止");
  }

  /// GX-04b：同一 image id 被新图替换或被删除时放置代数变化（位图缓存的
  /// 键是 (image_id, generation)，代数一变缓存帧即失效）；没有任何放置
  /// 变化时保持不变。
  #[test]
  fn image_generation_change_invalidates_cached_frames() {
    let mut core = GhosttyCore::new(40, 4, 30);
    core.resize(40, 4, 8, 16);
    if !core.image_protocol_enabled() {
      return;
    }
    let mut frame = ViewportFrame::new();
    core.advance(b"\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=40,q=1;/wAA/w==\x1b\x07");
    core.read_viewport(&mut frame);
    let first_generation = core.render.borrow_mut().image_placements_generation();
    let placed = frame.images.first().expect("图像已放置").clone();
    assert_ne!(first_generation, 0, "放置存在");

    // 无放置变化（输出只动最后一行的文本）：代数不变，放置列表沿用
    core.advance(b"\x1b[4;1Hplain");
    core.read_viewport(&mut frame);
    assert_eq!(
      core.render.borrow_mut().image_placements_generation(),
      first_generation,
      "无放置变化时代数不变"
    );
    assert_eq!(
      frame.images.as_slice(),
      std::slice::from_ref(&placed),
      "放置列表沿用上一帧"
    );

    // 同 id 替换为新图：代数变化，帧里是新像素（缓存键失效的证据）
    core.advance(b"\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=40,q=1;AAD//w==\x1b\x07");
    core.read_viewport(&mut frame);
    let replaced_generation = core.render.borrow_mut().image_placements_generation();
    assert_ne!(replaced_generation, first_generation, "替换后放置代数变化");
    let replaced = frame.images.first().expect("替换后仍有放置").clone();
    assert_ne!(replaced.generation, placed.generation, "像素代数变化");
    assert_ne!(replaced.bitmap, placed.bitmap, "缓存帧换成新图像素");

    // 删除：代数再次变化，放置清空
    core.advance(b"\x1b_Ga=d,d=i,i=40,q=1\x1b\x07");
    core.read_viewport(&mut frame);
    let deleted_generation = core.render.borrow_mut().image_placements_generation();
    assert_ne!(deleted_generation, replaced_generation, "删除后放置代数变化");
    assert!(frame.images.is_empty(), "删除后无放置");
  }

  /// GX-06：本地会话放开 file / temp file 介质后，以 `t=f` 与 `t=t` 发送的
  /// 小图能入库显示；介质关闭时按核心应答被拒（EINVAL），不显示残图。
  /// temp file 的目录与命名按核心校验（graphics_image.zig：必须在配置的
  /// 临时目录里且路径含 tty-graphics-protocol）。shared memory 在 Windows
  /// 不可用属已知边界，不在此测。
  #[test]
  fn kitty_file_media_work_for_local_sessions() {
    let mut core = GhosttyCore::new(40, 5, 30);
    core.resize(40, 5, 8, 16);
    if !core.image_protocol_enabled() {
      return;
    }

    // 介质默认只开直传：t=f 上传被核心如实拒答，不入库
    let closed_path = std::env::temp_dir().join(format!("zhimaterm-gx06-closed-{}.img", std::process::id()));
    std::fs::write(&closed_path, [0xFF, 0x00, 0x00, 0xFF]).expect("写图像文件");
    core.advance(
      format!(
        "\x1b_Ga=T,t=f,f=32,s=1,v=1,c=1,r=1,i=70;{}\x1b\x07",
        base64(closed_path.as_os_str().as_encoded_bytes())
      )
      .as_bytes(),
    );
    let _ = std::fs::remove_file(&closed_path);
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("EINVAL"))),
      "介质关闭时核心拒答：{requests:?}"
    );
    core.render.get_mut().update(&core.terminal).expect("渲染态更新");
    assert_eq!(core.render.get_mut().image_placements_generation(), 0, "被拒的图不入库");

    // 放开本地介质（worker 在本地会话启动时的同款调用）
    core.set_kitty_image_media(true, true, true);
    // 真实文件：4 字节 RGBA 像素；temp file 名字含 tty-graphics-protocol
    let directory = std::env::temp_dir();
    let file_path = directory.join(format!("zhimaterm-gx06-file-{}.img", std::process::id()));
    std::fs::write(&file_path, [0xFF, 0x00, 0x00, 0xFF]).expect("写 file 介质图像");
    let temp_path = directory.join(format!(
      "tty-graphics-protocol-zhimaterm-gx06-{}.img",
      std::process::id()
    ));
    std::fs::write(&temp_path, [0x00, 0x00, 0xFF, 0xFF]).expect("写 temp file 介质图像");
    core.advance(
      format!(
        "\x1b[1;1H\x1b_Ga=T,t=f,f=32,s=1,v=1,c=1,r=1,i=71,q=1;{}\x1b\x07",
        base64(file_path.as_os_str().as_encoded_bytes())
      )
      .as_bytes(),
    );
    core.advance(
      format!(
        "\x1b[2;1H\x1b_Ga=T,t=t,f=32,s=1,v=1,c=1,r=1,i=72,q=1;{}\x1b\x07",
        base64(temp_path.as_os_str().as_encoded_bytes())
      )
      .as_bytes(),
    );
    let _ = std::fs::remove_file(&file_path);
    let _ = std::fs::remove_file(&temp_path);

    let mut frame = ViewportFrame::new();
    core.read_viewport(&mut frame);
    let mut images = frame.images.clone();
    images.sort_by_key(|placement| placement.image_id);
    assert_eq!(images.len(), 2, "两张文件类介质图像都入库：{:?}", frame.images);
    assert_eq!(images[0].image_id, 71);
    assert_eq!(
      images[0].bitmap.pixels.as_ref(),
      &[0xFF, 0x00, 0x00, 0xFF],
      "file 介质像素"
    );
    assert_eq!(images[1].image_id, 72);
    assert_eq!(
      images[1].bitmap.pixels.as_ref(),
      &[0x00, 0x00, 0xFF, 0xFF],
      "temp file 介质像素"
    );
    assert_eq!(
      (images[0].viewport_col, images[0].viewport_row),
      (0, 0),
      "放置在发送位置"
    );
    assert_eq!(
      (images[1].viewport_col, images[1].viewport_row),
      (0, 1),
      "放置在发送位置"
    );
  }

  /// GX-07：存储超限时最旧的图像被逐出、新图显示、文本不受影响。测试里
  /// 把上限设小（16 字节 = 四张 1×1 RGBA 图）走同一条核心逐出路径
  /// （graphics_storage.zig addImage 超限即按 transmission 次序逐出最旧），
  /// 语义与 64 MiB 生产值一致。
  #[test]
  fn kitty_storage_limit_evicts_oldest() {
    let mut core = GhosttyCore::new(40, 5, 30);
    core.resize(40, 5, 8, 16);
    if !core.image_protocol_enabled() {
      return;
    }
    core
      .terminal
      .set_kitty_image_storage_limit(Some(16))
      .expect("设置存储上限");

    // 顺序上传四张各 4 字节的图并放置，累计恰好到达上限
    for (index, payload) in ["/wAA/w==", "AAD//w==", "AAEA/w==", "AAAB/w=="].into_iter().enumerate() {
      core.advance(
        format!(
          "\x1b[{};1H\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i={},q=1;{}\x1b\x07",
          index + 1,
          61 + index,
          payload
        )
        .as_bytes(),
      );
    }
    // 文本内容与第五张图并存
    core.advance(b"\x1b[5;1Hkept");
    core.advance(b"\x1b[1;5H\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=65,q=1;AAEA/w==\x1b\x07");

    let mut frame = ViewportFrame::new();
    core.read_viewport(&mut frame);
    let mut ids: Vec<u32> = frame.images.iter().map(|placement| placement.image_id).collect();
    ids.sort_unstable();
    assert_eq!(ids, [62, 63, 64, 65], "最旧的 61 被逐出，其余保留：{ids:?}");
    let graphics = core.terminal.kitty_graphics().expect("图像存储句柄");
    assert!(graphics.image(61).is_none(), "逐出的图像数据也删除");
    assert!(graphics.image(65).is_some(), "新图在存储里");
    assert!(core.viewport_text().contains("kept"), "文本内容不受逐出影响");
  }

  /// UX-41：没有标记或处于备用屏时，上一个 / 下一个提示符都无动作——
  /// 视口不动、不写 PTY；备用屏里的 OSC 133 不产生标记，主屏已有标记
  /// 不被备用屏里的跳转清理。
  #[test]
  fn jump_mark_without_marks_or_on_alt_screen_is_a_noop() {
    let mut core = GhosttyCore::new(40, 4, 100);
    // 无标记：两个方向都无动作
    assert!(!core.jump_mark(MarkDirection::Previous));
    assert!(!core.jump_mark(MarkDirection::Next));
    core.advance(b"plain output\r\n");
    assert!(core.take_requests().is_empty(), "无标记跳转不写字节");

    // 主屏建一个标记，再进备用屏（1049，全屏程序的常态入口）
    core.advance(b"\x1b]133;A\x07prompt> \x1b]133;B\x07\x1b]133;C;cmdline=ls\x07\x1b]133;D;0\x07done\r\n");
    assert!(core.has_marks(), "主屏有标记");
    core.take_requests();
    core.advance(b"\x1b[?1049h");
    // 备用屏里 OSC 133 不产生标记
    core.advance(b"\x1b]133;A\x07alt\x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;0\x07");
    let requests = core.take_requests();
    assert!(
      requests
        .iter()
        .all(|request| !matches!(request, TermRequest::CommandMarks(_))),
      "备用屏期间不产生标记：{requests:?}"
    );
    // 跳转无动作，且不清掉主屏的标记
    let offset = core.display_offset();
    assert!(!core.jump_mark(MarkDirection::Previous), "备用屏 previous 无动作");
    assert!(!core.jump_mark(MarkDirection::Next), "备用屏 next 无动作");
    assert_eq!(core.display_offset(), offset, "视口不动");
    assert!(core.has_marks(), "备用屏里的跳转不清理主屏标记");
  }

  /// UX-42：历史被裁剪时，标记按核心的提示符行重对齐——被完全裁掉的
  /// 提示符从列表消失，保留的标记行号跟随内容上移，跳转仍落在核心语义
  /// 的提示符行。逐出按页粒度进行，这里不钉具体保留几条，只钉重对齐
  /// 不变量。
  #[test]
  fn marks_follow_history_trimming() {
    let mut core = GhosttyCore::new(20, 3, 50);
    let mark_lines = |core: &GhosttyCore| -> Vec<usize> { core.marks.marks.iter().map(|mark| mark.line).collect() };
    let block = |name: &str| {
      format!(
        "\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;C;cmdline={name}\x07\x1b]133;D;0\x07out {name}\r\ntail {name}\r\n"
      )
    };
    for name in ["one", "two", "three", "four", "five"] {
      core.advance(block(name).as_bytes());
    }
    let before = mark_lines(&core);
    assert_eq!(before.len(), 5, "五个提示符都有标记：{before:?}");

    // 大量输出把最早的提示符挤出滚动历史，再补一个新提示符垫底。核心按
    // 整页（标准页 215 行档）逐出，flood 必须远超单页容量才会跨页
    for index in 0..20_000 {
      core.advance(format!("filler {index}\r\n").as_bytes());
    }
    core.advance(block("six").as_bytes());
    // 再滚一行：让六号提示符严格位于视口顶之上（上一个提示符只找视口顶
    // 之上的标记）
    core.advance(b"after six\r\n");
    // 跳转内部先按核心的提示符行重对齐
    assert!(core.jump_mark(MarkDirection::Previous), "历史里仍有提示符可跳");
    let after = mark_lines(&core);
    assert!(
      after.len() < 5,
      "被完全裁掉的提示符从标记列表消失：{after:?}（此前 {before:?}）"
    );
    assert!(!after.is_empty(), "至少最新提示符仍在历史里：{after:?}");
    assert!(
      after.iter().all(|line| core.row_is_prompt(*line)),
      "保留的标记都对齐在核心语义的提示符行上：{after:?}"
    );
    assert!(core.display_offset() > 0, "跳转把视口滚到提示符处");
  }
}
