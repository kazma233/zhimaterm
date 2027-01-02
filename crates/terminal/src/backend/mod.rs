//! 终端核心的中性契约。
//!
//! 后端负责「字节 → 网格状态」与各核心的原生能力（编码、选区、搜索，
//! ADR-078）；共享层保留中性数据面（画面快照、请求、链接识别、颜色
//! 解析）与两后端共有的鼠标归属裁决——两个后端不再被要求表现一致。
//!
//! 行号沿用「以最新输出为锚」的坐标系：0 = 视口首行，负数是滚动历史
//! （-1 是紧邻视口上方的历史行），正数到视口末行。视口回看偏移
//! （[`TerminalCore::display_offset`]）与它是两回事：偏移只决定「哪一行
//! 显示在视口第几行」，行号本身不随回看改变。

use std::sync::Arc;
use std::time::Instant;

use zhimaterm_base::input::{CellSide, KeyInput, MouseGesture};

use super::CursorKind;
use super::TermRequest;
use super::UnderlineKind;
use crate::{
  CompressionStep, MarkDirection, SearchDirection, SearchHighlight, SearchOutcome, SelectionKind, SnapshotError,
};

pub(super) mod alacritty;
pub(super) mod ghostty;

/// 选区覆盖的网格范围（ADR-078 后端中性的选区面）：起止都是「以最新输出
/// 为锚」的网格坐标；块选时 start/end 是对角格，行内按列区间取。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SelectionRange {
  pub(super) start: GridPoint,
  pub(super) end: GridPoint,
  pub(super) is_block: bool,
}

impl SelectionRange {
  /// 某格是否落在选区内（快照 `selected` 标记的判定口径：首尾行收紧到
  /// 各自端点的列，其余行整行）。
  pub(super) fn contains(&self, point: GridPoint) -> bool {
    self.start.line <= point.line
      && self.end.line >= point.line
      && (self.start.column <= point.column || (self.start.line != point.line && !self.is_block))
      && (self.end.column >= point.column || (self.end.line != point.line && !self.is_block))
  }
}

/// 终端核心后端。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackendKind {
  #[default]
  Alacritty,
  Ghostty,
}

impl BackendKind {
  /// 设置项的候选：即全部后端。
  pub fn available() -> &'static [BackendKind] {
    &[BackendKind::Alacritty, BackendKind::Ghostty]
  }

  /// 设置文件里的名字。
  pub fn name(self) -> &'static str {
    match self {
      BackendKind::Alacritty => "alacritty",
      BackendKind::Ghostty => "ghostty",
    }
  }

  /// 设置界面的显示名。
  pub fn display_name(self) -> &'static str {
    match self {
      BackendKind::Alacritty => "Alacritty",
      BackendKind::Ghostty => "Ghostty",
    }
  }

  /// 按设置文件的名字解析。名字不存在时回落默认——与主题的回落纪律
  /// 一致，不报错。termwiz 曾是候选（ADR-060 步骤 3 退役），存量设置里
  /// 的 "termwiz" 由此落回 alacritty。
  pub fn parse(name: &str) -> BackendKind {
    match name {
      "ghostty" => BackendKind::Ghostty,
      _ => BackendKind::Alacritty,
    }
  }
}

/// 构造指定后端的终端核心。类型止步于本模块：共享层只见 [`TerminalCore`]。
pub(super) fn create_backend(kind: BackendKind, columns: usize, lines: usize, history: usize) -> Box<dyn TerminalCore> {
  match kind {
    BackendKind::Alacritty => Box::new(alacritty::AlacrittyCore::new(columns, lines, history)),
    BackendKind::Ghostty => Box::new(ghostty::GhosttyCore::new(columns, lines, history)),
  }
}

/// 从核心二进制快照构造 ghostty 终端核心（RS 恢复入口）。失败原因按
/// 「没有可恢复内容」处理的上层语义折算，本函数只透传错误。
pub(super) fn create_restored_ghostty(
  snapshot: &[u8],
  columns: usize,
  lines: usize,
  cell_width: u16,
  cell_height: u16,
  history: usize,
  divider: &str,
) -> Result<Box<dyn TerminalCore>, crate::SnapshotError> {
  Ok(Box::new(ghostty::GhosttyCore::restore_from_snapshot(
    snapshot,
    columns,
    lines,
    cell_width,
    cell_height,
    history,
    divider,
  )?))
}

/// 真彩色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
  pub r: u8,
  pub g: u8,
  pub b: u8,
}

/// 分量打包成 0xRRGGBB（[`CellColor::Rgb`] 与调色板槽的表示）。打包规则
/// 单点：适配层把自己的上游颜色类型拆成分量后调它，不各自写位运算。
pub(super) fn pack_rgb(r: u8, g: u8, b: u8) -> u32 {
  u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

/// 单元格颜色。
///
/// 「程序经 OSC 改写过的槽位」不进这里：改写是整张调色板的事，
/// 由 [`ColorPalette`] 单独承载，单元格只说「我是第几号槽位」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CellColor {
  /// 调色板索引 0..=255：0..15 是 ANSI 色，16..255 是色立方与灰阶。
  Indexed(u8),
  /// 命名色槽：主题与 OSC 改写都按槽位寻址。
  Named(NamedSlot),
  /// 真彩色。
  Rgb(u32),
}

/// 命名色槽。
///
/// 只有真实存在 VT 语义的槽位才在这里：默认前景/背景/光标三槽可被 OSC 10/11/12 改写，
/// 暗色系列是「对应颜色压暗」的推导值，不占独立槽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NamedSlot {
  /// 默认前景色（OSC 10 改写优先）。
  Foreground,
  /// 默认背景色（OSC 11 改写优先）。
  Background,
  /// 光标色（OSC 12 改写优先）。
  Cursor,
  /// 亮前景色：与默认前景同值。
  BrightForeground,
  /// 暗化的默认前景色。
  DimForeground,
  /// 暗化的 ANSI 色：参数是 ANSI 槽号（0..=7）。
  DimAnsi(u8),
}

/// 颜色查询的目标槽：OSC 4/10/11/12 能问到的全部范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSlot {
  /// 调色板索引（OSC 4）。
  Indexed(u8),
  /// 默认前景色（OSC 10）。
  Foreground,
  /// 默认背景色（OSC 11）。
  Background,
  /// 光标色（OSC 12）。
  Cursor,
}

/// 主题默认色（ADR-060 步骤 1c）：颜色查询应答的输入，模型经
/// [`TerminalCore::set_theme_defaults`] 推入。后端自答颜色查询时程序改写槽
/// 优先，其余槽位按它回答；没推入则不应答（与 ghostty 核心同口径）。
#[derive(Clone, Copy)]
pub(super) struct ThemeDefaults {
  foreground: Rgb,
  background: Rgb,
  cursor: Rgb,
  ansi: [Rgb; 16],
}

impl ThemeDefaults {
  pub(super) fn new(foreground: Rgb, background: Rgb, cursor: Rgb, ansi: &[Rgb; 16]) -> Self {
    Self {
      foreground,
      background,
      cursor,
      ansi: *ansi,
    }
  }

  /// 槽位的主题默认色：索引 0..16 是 ANSI 调色板，16..256 是与主题无关的
  /// 色立方与灰阶。
  fn slot_rgb(&self, slot: ColorSlot) -> Rgb {
    match slot {
      ColorSlot::Indexed(index @ 0..=15) => self.ansi[index as usize],
      ColorSlot::Indexed(index) => crate::colors::u32_to_rgb(crate::colors::indexed_color_tail(index)),
      ColorSlot::Foreground => self.foreground,
      ColorSlot::Background => self.background,
      ColorSlot::Cursor => self.cursor,
    }
  }
}

/// 程序经 OSC 4/10/11/12 改写过的颜色槽。
///
/// 改写优先于主题：程序说「前景色是 #112233」，主题换色不应盖掉它。
#[derive(Clone, Debug)]
pub(super) struct ColorPalette {
  /// OSC 4 改写的调色板项。
  pub indexed: [Option<u32>; 256],
  /// OSC 10 改写的默认前景色。
  pub foreground: Option<u32>,
  /// OSC 11 改写的默认背景色。
  pub background: Option<u32>,
  /// OSC 12 改写的光标色。
  pub cursor: Option<u32>,
}

impl ColorPalette {
  pub(super) fn new() -> Self {
    Self {
      indexed: [None; 256],
      foreground: None,
      background: None,
      cursor: None,
    }
  }
}

impl Default for ColorPalette {
  fn default() -> Self {
    Self::new()
  }
}

/// 终端模式位：共享裁决（鼠标归属、备用屏滚轮）与快照投影要读的那些。
///
/// 模式是终端状态，留在后端，共享层按需读取，不做同步。键盘协议相关
/// 模式只投影给视图判断是否必须交 worker 编码；真正的字节编码仍由各
/// 后端编码器直读核心。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TermModes {
  /// DECCKM：应用光标模式（备用屏滚轮转出的方向键形式随它）。
  pub app_cursor: bool,
  /// bracketed paste（私有模式 2004）。
  pub bracketed_paste: bool,
  /// 需要由 worker 处理增强键盘编码：ghostty kitty flags 非零或
  /// modifyOtherKeys 生效；alacritty 恒 false（ADR-078 不模拟 kitty）。
  pub kitty_keyboard: bool,
  /// 备用屏激活（vim/htop 等全屏程序）。
  pub alt_screen: bool,
  /// 焦点上报（私有模式 1004）。
  pub focus_in_out: bool,
  /// 鼠标上报：只报点击（1000）。
  pub mouse_report_click: bool,
  /// 鼠标上报：按住时的移动（1002）。
  pub mouse_drag: bool,
  /// 鼠标上报：任意移动（1003）。
  pub mouse_motion: bool,
  /// 备用屏滚轮转方向键（1007）。
  pub alternate_scroll: bool,
}

/// 光标状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CursorState {
  /// 网格行号（以最新输出为锚）。
  pub line: i32,
  /// 列号。
  pub column: usize,
  /// 形状：块 / 竖线 / 下划线。
  pub shape: CursorKind,
  /// 是否可见（DECTCEM）。
  pub visible: bool,
  /// 程序是否要求闪烁。
  pub blinking: bool,
}

/// 一个网格列的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GridCell {
  /// 基础字符。
  pub c: char,
  /// 零宽组合字符（跟在基础字符后面的组合符）。
  pub zerowidth: Option<Arc<str>>,
  /// 占格数：1 或 2（宽字符）。
  pub width: u8,
  /// 宽字符的尾格：占位，没有字符。
  pub spacer: bool,
  /// 折行宽字符的前导占位格：宽字符放不进本行末尾时留在上一行末列。
  pub leading_spacer: bool,
  pub fg: CellColor,
  pub bg: CellColor,
  pub bold: bool,
  pub dim: bool,
  pub italic: bool,
  pub inverse: bool,
  pub hidden: bool,
  pub strikethrough: bool,
  pub underline: UnderlineKind,
  pub underline_color: Option<CellColor>,
  /// OSC 8 超链接的 uri。
  pub link: Option<Arc<str>>,
}

impl GridCell {
  /// 空白格的默认内容：一个空格、默认色、无属性。
  pub(super) fn blank() -> Self {
    Self {
      c: ' ',
      zerowidth: None,
      width: 1,
      spacer: false,
      leading_spacer: false,
      fg: CellColor::Named(NamedSlot::Foreground),
      bg: CellColor::Named(NamedSlot::Background),
      bold: false,
      dim: false,
      italic: false,
      inverse: false,
      hidden: false,
      strikethrough: false,
      underline: UnderlineKind::None,
      underline_color: None,
      link: None,
    }
  }

  /// 这一列是不是占位（没有可见字符）。
  pub(super) fn is_placeholder(&self) -> bool {
    self.spacer || self.leading_spacer
  }
}

/// 一行的内容。后端按行填充，共享层读取。
///
/// 缓冲跨帧复用：每帧重新分配几千个格子的代价高于复制本身。
#[derive(Debug, Default)]
pub(super) struct RowBuffer {
  pub cells: Vec<GridCell>,
}

impl RowBuffer {
  /// 把缓冲重置成给定列数的空行（保留已分配的容量）。
  pub(super) fn reset(&mut self, columns: usize) {
    self.cells.clear();
    self.cells.resize_with(columns, GridCell::blank);
  }
}

/// 视口帧：整屏一帧的物化数据（未脏行沿用上一帧），快照的唯一数据来源
/// （GLOSSARY「视口帧」）。
///
/// 批量读是给「批量快照 + `&mut`」形状的核心留的入口：它们不必再为
/// `&self` 逐行读自建缓存、脏标记与失效协议（ADR-051 §2.2）。
pub(super) struct ViewportFrame {
  /// 视口每一行的格（跨帧复用容量）。
  pub(super) rows: Vec<RowBuffer>,
  /// 回看偏移：0 = 停在最新输出。
  pub(super) offset: usize,
  /// 滚动历史行数。
  pub(super) history: usize,
  /// 光标状态。
  pub(super) cursor: CursorState,
  /// 当前屏的图像放置（ADR-065，ghostty 后端才有数据）。跨帧语义归
  /// 后端的图像读取：`reset` 只复位行，放置列表由读取方决定沿用或重建
  /// （放置列表代数一致时沿用上一帧，同步输出定格期依赖这条语义）。
  pub(super) images: Vec<crate::ImagePlacement>,
}

impl ViewportFrame {
  pub(super) fn new() -> Self {
    Self {
      rows: Vec::new(),
      offset: 0,
      history: 0,
      cursor: CursorState {
        line: 0,
        column: 0,
        shape: CursorKind::Block,
        visible: true,
        blinking: false,
      },
      images: Vec::new(),
    }
  }

  /// 对齐到给定尺寸并复位为空白行（保留已分配容量）。不清 `images`：
  /// 放置的沿用/重建是图像读取方的职责（见字段注释）。
  pub(super) fn reset(&mut self, columns: usize, rows: usize) {
    self.rows.resize_with(rows, RowBuffer::default);
    for row in &mut self.rows {
      row.reset(columns);
    }
  }
}

/// 窗口尺寸：字符与像素两套。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSize {
  /// 行数。
  pub lines: usize,
  /// 列数。
  pub columns: usize,
  /// 单元格宽（像素）。
  pub cell_width: u16,
  /// 单元格高（像素）。
  pub cell_height: u16,
}

/// 行缓存：选区与搜索按行取格，一行只读一次。
///
/// 选区与搜索都要在网格上前后走（找词的边界、扫整行），逐格回调后端
/// 太碎；缓存一行让它们按行取。
pub(super) struct GridReader<'a> {
  grid: &'a dyn GridView,
  line: i32,
  buffer: RowBuffer,
}

impl<'a> GridReader<'a> {
  pub(super) fn new(grid: &'a dyn GridView) -> Self {
    Self {
      grid,
      line: i32::MIN,
      buffer: RowBuffer::default(),
    }
  }

  /// 载入一行：行号变了才重读。
  pub(super) fn load(&mut self, line: i32) {
    if self.line != line {
      self.grid.read_row(line, &mut self.buffer);
      self.line = line;
    }
  }

  /// 缓存行里的全部列。
  pub(super) fn cells(&self) -> &[GridCell] {
    &self.buffer.cells
  }
}

// ---------- 行语义：可见格遍历与占位格归属（GLOSSARY「占位格」） ----------
//
// 这两类判定只有这一份实现：后端保证配对不变量（尾格随本格原子移动/删除），
// 共享层的遍历与归属都从这里取，调用方不再各自写 `if cell.spacer`。

/// 渲染口径的可见格遍历：跳过宽字符尾格；行末让位格**保留**——它占一列
/// 空白，且承载行末光标格（快照按列号命中光标，跳掉光标会消失）。
/// 列号是网格列号，不是可见格序号。
pub(super) fn display_cells(cells: &[GridCell]) -> impl Iterator<Item = (usize, &GridCell)> {
  cells.iter().enumerate().filter(|(_, cell)| !cell.spacer)
}

/// 内容口径的可见格遍历：两类占位格都跳过——它们不产生字符（复制、搜索、
/// 转录）。与 [`display_cells`] 的唯一差别是行末让位格。
pub(super) fn content_cells(cells: &[GridCell]) -> impl Iterator<Item = (usize, &GridCell)> {
  cells.iter().enumerate().filter(|(_, cell)| !cell.is_placeholder())
}

/// 网格坐标：行号（以最新输出为锚）+ 列号。
///
/// 行在前、列在后的比较顺序就是网格的自然顺序：先比行，同行再比列。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct GridPoint {
  pub line: i32,
  pub column: usize,
}

impl GridPoint {
  pub(super) fn new(line: i32, column: usize) -> Self {
    Self { line, column }
  }
}

/// 网格的只读视图：选区与搜索在它上面工作。
pub(super) trait GridView {
  /// 列数。
  fn columns(&self) -> usize;
  /// 视口行数。
  fn screen_lines(&self) -> usize;
  /// 滚动历史行数。
  fn history_size(&self) -> usize;

  /// 读一行到缓冲。行号超出网格范围时缓冲内容未定义，调用方需先判范围。
  fn read_row(&self, line: i32, out: &mut RowBuffer);
  /// 该行是否因宽度折行（行末格带 WRAPLINE 标记）。
  fn row_wrapped(&self, line: i32) -> bool;
  /// 最靠上的行号（负数，是历史首行）。
  fn topmost_line(&self) -> i32 {
    -(self.history_size() as i32)
  }

  /// 最靠下的行号（视口末行）。
  fn bottommost_line(&self) -> i32 {
    self.screen_lines() as i32 - 1
  }

  /// 行号是否落在网格范围内。
  fn line_in_range(&self, line: i32) -> bool {
    (self.topmost_line()..=self.bottommost_line()).contains(&line)
  }
}

/// 逻辑行的起点：往上跨过所有折行。
///
/// 折行的行末尾带 WRAPLINE 标记，逻辑行因此可能横跨多个物理行。
pub(super) fn line_search_left(grid: &dyn GridView, mut point: GridPoint) -> GridPoint {
  while point.line > grid.topmost_line() && grid.row_wrapped(point.line - 1) {
    point.line -= 1;
  }
  point.column = 0;
  point
}

/// 逻辑行的终点：往下跨过所有折行。
pub(super) fn line_search_right(grid: &dyn GridView, mut point: GridPoint) -> GridPoint {
  while point.line + 1 < grid.screen_lines() as i32 && grid.row_wrapped(point.line) {
    point.line += 1;
  }
  point.column = grid.columns() - 1;
  point
}

/// 终端核心的后端契约。
///
/// ADR-078 后，各核心能力（编码、选区、搜索）由后端按自己核心的原生方式
/// 实现；共享层只保留两后端共有的裁决规则（鼠标归属）与中性数据面
/// （快照、请求、颜色解析）。核心不提供的能力返回 None / false，共享层
/// 不替它补齐。
pub(super) trait TerminalCore: GridView {
  /// 喂入 PTY 输出的原始字节。
  fn advance(&mut self, bytes: &[u8]);

  /// 改几何：行列与单元格像素一次生效。核心自答几何查询（CSI 14/16/18t）
  /// 与图像放置模板都以核心侧格像素为准，后端不得只拿到一半（ADR-065
  /// 修订 1）；应答走 worker 拼装的后端用不到像素。
  fn resize(&mut self, columns: usize, lines: usize, cell_width: u16, cell_height: u16);

  /// 视口滚动：正值回看更早的历史，负值回到更近的输出。
  fn scroll(&mut self, lines: i32);

  /// 回到最新输出。
  fn scroll_to_bottom(&mut self);

  /// 回看偏移：0 = 停在最新输出。
  fn display_offset(&self) -> usize;

  /// 运行时调整滚动历史上限。调小会截掉超出部分的历史。
  fn set_scrolling_history(&mut self, lines: usize);

  /// 终端模式位。
  fn modes(&self) -> TermModes;

  /// 光标状态。
  fn cursor(&self) -> CursorState;

  /// 程序改写过的调色板。
  fn palette(&self) -> &ColorPalette;

  /// 取走解析产生的请求：查询应答、标题、铃声、剪贴板写入等。
  fn take_requests(&mut self) -> Vec<TermRequest>;

  /// 物化视口帧：整屏行 + 回看偏移 + 历史行数 + 光标。
  ///
  /// 默认实现逐行 `read_row` 拼装，行式后端无需覆盖；批量快照形状的
  /// 核心（ghostty）按渲染态脏行增量物化——未脏行沿用调用方上一帧的
  /// 数据，整屏脏 / 尺寸或回看偏移变化 / 同步冻结才整屏重写（RN-01）。
  fn read_viewport(&mut self, out: &mut ViewportFrame) {
    out.reset(self.columns(), self.screen_lines());
    out.offset = self.display_offset();
    out.history = self.history_size();
    out.cursor = self.cursor();
    for (row, buffer) in out.rows.iter_mut().enumerate() {
      let line = row as i32 - out.offset as i32;
      self.read_row(line, buffer);
    }
  }

  /// 同步输出（私有模式 2026）的超时时刻。没有同步输出时为 None。
  fn sync_deadline(&self) -> Option<Instant>;

  /// kitty 图像协议是否随链接的核心编译启用（ADR-065）。false = 图像
  /// 序列被核心消费并忽略，快照 `images` 恒空；真实读路径随 true 生效。
  fn image_protocol_enabled(&self) -> bool {
    false
  }

  /// 强制结束同步输出，把缓冲的输出回放进网格。超时兜底专用。
  fn stop_sync(&mut self);

  /// 推送主题默认色：颜色查询自答的后端拿它当应答输入（ghostty 推给核心
  /// 自答，alacritty 存 `ThemeDefaults`），没推则不应答；对 ghostty
  /// 还是调色板「程序改写槽」差分（effective vs default）的基线——不推则
  /// 改写全部被判未改写。
  fn set_theme_defaults(&mut self, _foreground: Rgb, _background: Rgb, _cursor: Rgb, _ansi: &[Rgb; 16]) {}

  // ---------- ADR-078：各后端原生的能力面 ----------

  /// 按键 → 终端字节。None = 该按键不产生输入。
  fn encode_key(&self, key: &KeyInput) -> Option<Vec<u8>>;

  /// 剪贴板文本 → 终端输入（括号粘贴由各后端按自己的模式包裹）。
  fn encode_paste(&self, text: &str) -> Vec<u8>;

  /// 焦点进入/离开。None = 程序没开 1004，无需上报。
  fn encode_focus(&self, focused: bool) -> Option<Vec<u8>>;

  /// 鼠标手势 → 上报字节。None = 该手势按当前协议无需上报（调用方视为
  /// 空上报，不落回本地选区）。
  fn encode_mouse(&self, gesture: &MouseGesture) -> Option<Vec<u8>>;

  /// 建立选区（视口坐标）。
  fn begin_selection(&mut self, column: usize, row: usize, side: CellSide, kind: SelectionKind);

  /// 拖拽延伸选区（视口坐标）。
  fn extend_selection(&mut self, column: usize, row: usize, side: CellSide);

  /// 拖拽延伸选区 + 视口边缘越界量（CORE-12 的生产入口）：`overshoot`
  /// 表达指针越过视口上/下缘的像素量，支持边缘自动滚动的后端据此触发
  /// 滚动并续上选区；不支持的默认忽略（普通延伸）。
  fn extend_selection_over(
    &mut self,
    column: usize,
    row: usize,
    side: CellSide,
    _overshoot: Option<crate::VerticalOvershoot>,
  ) {
    self.extend_selection(column, row, side);
  }

  /// 松开鼠标：单击留下的空选区被清掉。返回是否真的清除。
  fn finish_selection(&mut self) -> bool;

  fn clear_selection(&mut self);

  fn selection_is_empty(&self) -> bool;

  /// 选区文本（各核心自己的复制口径）。
  fn selection_text(&self) -> Option<String>;

  /// 选区覆盖的网格范围（以最新输出为锚的行号），快照据此标 `selected`。
  fn selection_range(&self) -> Option<SelectionRange>;

  /// 执行一次搜索，返回反馈；命中同时更新后端内的当前匹配。
  fn search(&mut self, pattern: &str, regex_enabled: bool, direction: SearchDirection) -> SearchOutcome;

  /// 清掉当前匹配（关闭搜索条）。
  fn clear_search(&mut self);

  /// 当前搜索匹配映射到视口的高亮（快照消费）。
  fn search_highlight(&self, display_offset: usize) -> Option<SearchHighlight>;

  /// 命令标记导航：滚到上一个 / 下一个提示符。返回视口是否移动。
  fn jump_mark(&mut self, direction: MarkDirection) -> bool {
    let _ = direction;
    false
  }

  /// 是否有命令标记（导航键有没有动作，UI 需要区分「无标记」与「到头」）。
  fn has_marks(&self) -> bool {
    false
  }

  /// 导出核心的二进制状态快照。核心不提供时返回 Unsupported。
  fn export_snapshot(&mut self) -> Result<Vec<u8>, SnapshotError> {
    Err(SnapshotError::Unsupported)
  }

  /// 空闲压缩步进：做一批有上限的压缩工作。核心不支持压缩时恒为
  /// `Unsupported`——与「没活了」是两回事，调度器据此永久停排。
  fn compress_step(&mut self) -> CompressionStep {
    CompressionStep::Unsupported
  }

  /// 压缩活动代数（RS-19 的调度输入）：变化时才重新安排后续批次。
  /// 核心不支持时恒为 0。
  fn compression_activity(&self) -> u64 {
    0
  }

  /// kitty 动画推进到 now_ms，返回下一帧时刻；没有播放中的动画为 None。
  fn animation_tick(&mut self, now_ms: u64) -> Option<u64> {
    let _ = now_ms;
    None
  }

  /// 设置当前配色明暗（COLOR_SCHEME 查询应答与 2031 上报的输入）。
  fn set_color_scheme_dark(&mut self, _dark: bool) {}

  /// 切换 ⌥ 键语义（ADR-033）：ghostty 映射为库编码器选项，alacritty
  /// 在自己的最小编码里取舍合成字符。
  fn set_option_as_alt(&mut self, enabled: bool);

  /// kitty 图像介质放开（GX-06）：本地会话 file/temp/shared 全开。
  /// 核心不支持介质控制时为空操作。
  fn set_kitty_image_media(&mut self, _file: bool, _temp_file: bool, _shared_memory: bool) {}
}

#[cfg(test)]
mod cell_layout {
  use super::*;

  /// 网格格是 resize 重排与逐帧快照的克隆热点，体积上限必须有意守住：
  /// 每加一个字段都该想一想能否塞进现有空隙或复用已有槽位，而不是随手
  /// 加一个 `Option<T>`。当前 72 字节（Arc 的零宽字符/超链接各 16，
  /// Option<CellColor> 靠 niche 收进 8），超限说明布局劣化，先想清楚再放行。
  #[test]
  fn grid_cell_stays_small_for_clone_hot_paths() {
    assert!(
      std::mem::size_of::<GridCell>() <= 72,
      "GridCell 超过 72 字节：{}，克隆热点路径（reflow/快照）会整体变慢",
      std::mem::size_of::<GridCell>()
    );
  }
}

#[cfg(test)]
mod row_semantics {
  use super::*;

  /// 两种遍历口径的差别只在行末让位格：渲染口径保留它（一列空白 +
  /// 行末光标格），内容口径跳过它（不产生字符）。
  #[test]
  fn display_and_content_walks_differ_only_on_the_leading_spacer() {
    let mut cells = vec![GridCell::blank(); 4];
    cells[1].width = 2;
    cells[2].spacer = true;
    cells[3].leading_spacer = true;

    let display: Vec<usize> = display_cells(&cells).map(|(column, _)| column).collect();
    let content: Vec<usize> = content_cells(&cells).map(|(column, _)| column).collect();
    assert_eq!(display, vec![0, 1, 3]);
    assert_eq!(content, vec![0, 1]);
  }
}
