//! 终端格视图：nsh Terminal 只绘制文本并承接字体与 IME，画面数据来自会话
//! worker 的只读快照；鼠标、选区、滚轮统一由透明交互层转成 worker 手势。
//!
//! 这是 ADR-072 的关键适配：worker 仍是终端状态（网格、回滚、选区、搜索、
//! 查询应答）的唯一所有者；UI 侧实现 [`TerminalEmulator`]，把快照逐行交给
//! nsh 的虚拟列表。nsh 把用户输入编码成字节后经 `Session::write` 原样送回
//! worker，worker 再写入 PTY。这样视图层不重复解析 VT，也不持有终端模式。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use nsh_base::{
  Terminal, TerminalApi, TerminalColor, TerminalCursor, TerminalEmulator, TerminalEmulatorFactory, TerminalLine,
  TerminalModes, TerminalRun, TerminalSize, TerminalStyle, terminal,
};
use nsh_core::Cursor;
use nsh_core::element::desktop::current_window;
use nsh_core::element::{ImageSrc, StyleRefinement};
use nsh_core::keymap::{OverFocused, When};
use nsh_core::prelude::*;
use zhimaterm_base::input::{CellSide, GestureModifiers, MouseAction, MouseButton, MouseGesture, WheelDirection};
use zhimaterm_session::{HoveredLink as SessionHoveredLink, PointerShape};
use zhimaterm_terminal::{
  CursorKind, ImageLayer, ImagePlacement, ImageSourceRect, TerminalLink, TerminalSnapshot, UnderlineKind,
  VerticalOvershoot,
};

/// kitty 图像纹理缓存：同一 (image_id, generation, source) 只构造一次 ImageSrc。
type ImageCache = Rc<RefCell<HashMap<(u32, u64, ImageSourceRect), ImageSrc>>>;
type PointerMotion = (usize, usize, CellSide, Option<MouseButton>);

use crate::editor::EditorChoice;
use crate::state::{AppState, Modal, SessionKind};
use crate::workspace::PaneId;
use zhimaterm_ui::scale::text_meta;
use zhimaterm_ui::widgets::{alpha, color, primary_button, secondary_button};

/// 网格外留白：绘制、命中与 PTY 的行列换算共用这一个值（ADR-064）。
const GRID_PADDING: f32 = 6.0;

/// 本格一次布局所见的全部字体几何。显示字号/行高/格宽/格高保持设计值，
/// 不随界面字号缩放；nsh Terminal 的 props 接收反向补偿值，抵消 nsh 内部
/// 再次应用的 `font_scaling`。覆盖层、鼠标与图像只读这一份 metrics。
#[derive(Clone, Copy, Debug, PartialEq)]
struct TerminalMetrics {
  font_size: f32,
  line_height: f32,
  cell_width: f32,
  cell_height: f32,
  /// 传给 nsh Terminal 的补偿字号：nsh 内部会再按 UI `font_scaling` 放大，
  /// 这里先用 `undrawn` 反解，保证实际画出的字号仍是设计值。
  nsh_font_size: f32,
  /// 传给 nsh Terminal 的补偿行高：nsh 用 `props.font_size` 的 multiplier
  /// 放大行高，补偿后网格行高不随界面字号变化。
  nsh_line_height: f32,
}

impl TerminalMetrics {
  fn new(family: &Option<String>, font_size: f32) -> Self {
    Self::with_scaling(family, font_size, nsh_core::element::font_scaling())
  }

  fn with_scaling(family: &Option<String>, font_size: f32, scaling: nsh_core::platform::FontScaling) -> Self {
    let line_height = zhimaterm_base::font::line_height(font_size);
    let css = terminal_font_css(family, font_size);
    let nsh_font_size = scaling.undrawn(Points(font_size)).0;
    let nsh_line_height = line_height / scaling.multiplier(Points(nsh_font_size));
    Self {
      font_size,
      line_height,
      cell_width: (measure_text(&css, "0000000000").0 / 10.0).max(1.0),
      // nsh 的行高由 `props.line_height * multiplier(props.font_size)` 得到；
      // 这里的补偿值经同一公式后回到基行高。
      cell_height: line_height.max(1.0),
      nsh_font_size,
      nsh_line_height,
    }
  }

  fn grid_top(self, grid_height: f32, rows: usize) -> f32 {
    (grid_height - rows as f32 * self.cell_height).max(0.0)
  }

  fn pointer_hit(
    self,
    grid_width: f32,
    grid_height: f32,
    columns: usize,
    rows: usize,
    x: f32,
    y: f32,
  ) -> Option<PointerCell> {
    if columns == 0 || rows == 0 || grid_width <= 0.0 || grid_height <= 0.0 {
      return None;
    }
    let content_x = x - GRID_PADDING;
    let content_y = y - GRID_PADDING;
    let top = self.grid_top(grid_height, rows);
    let bottom = top + rows as f32 * self.cell_height;
    if content_x < 0.0 || content_x >= grid_width || content_y < top || content_y >= bottom {
      return None;
    }
    let cell_x = content_x / self.cell_width;
    let column = cell_x.floor() as usize;
    let row = ((content_y - top) / self.cell_height).floor() as usize;
    (column < columns && row < rows).then_some(PointerCell {
      column,
      row,
      side: if cell_x.fract() < 0.5 {
        CellSide::Left
      } else {
        CellSide::Right
      },
    })
  }

  fn drag_hit(
    self,
    grid_width: f32,
    grid_height: f32,
    columns: usize,
    rows: usize,
    x: f32,
    y: f32,
  ) -> Option<(PointerCell, Option<VerticalOvershoot>)> {
    if columns == 0 || rows == 0 {
      return None;
    }
    let content_x = x - GRID_PADDING;
    let content_y = y - GRID_PADDING;
    let top = self.grid_top(grid_height, rows);
    let row_height = rows as f32 * self.cell_height;
    let column = ((content_x / self.cell_width).floor() as isize).clamp(0, columns as isize - 1) as usize;
    let row = (((content_y - top) / self.cell_height).floor() as isize).clamp(0, rows as isize - 1) as usize;
    let side = if content_x < 0.0 {
      CellSide::Left
    } else if content_x >= grid_width.max(0.0) {
      CellSide::Right
    } else if (content_x / self.cell_width).fract() < 0.5 {
      CellSide::Left
    } else {
      CellSide::Right
    };
    let overshoot = if content_y < top {
      Some(VerticalOvershoot::Up(f64::from(top - content_y)))
    } else if content_y >= top + row_height {
      Some(VerticalOvershoot::Down(f64::from(content_y - top - row_height)))
    } else {
      None
    };
    Some((PointerCell { column, row, side }, overshoot))
  }

  fn resize_pixels(self) -> (u16, u16) {
    (
      self.cell_width.round().clamp(1.0, u16::MAX as f32) as u16,
      self.cell_height.round().clamp(1.0, u16::MAX as f32) as u16,
    )
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PointerCell {
  column: usize,
  row: usize,
  side: CellSide,
}

/// 当前指针接受的悬停目标。worker 命中必须携带回报格，用于把相对路径的
/// 近似下划线限制在当前 hover cell 所在 run；直接命中仍按快照 run 链接
/// 精确匹配。
#[derive(Clone, Debug, PartialEq, Eq)]
enum HoverTarget {
  Direct(TerminalLink),
  Worker { cell: (usize, usize), link: TerminalLink },
}

/// 视图接受 worker 回报的唯一判定：回报格必须同时等于当前 hover cell 与
/// 本次查询格。SessionEntry 保留最后回报作为同格重入的记忆值，离场只清
/// `hover_cell`；迟到的旧格回报因格不匹配而被忽略。
fn accepted_worker_report(
  report: Option<&SessionHoveredLink>,
  hover_cell: Option<(usize, usize)>,
  cell: PointerCell,
) -> Option<&SessionHoveredLink> {
  let report = report?;
  let cell = (cell.column, cell.row);
  (hover_cell == Some(cell) && report.cell == cell).then_some(report)
}

/// `worker_link_at(cell)` 的纯判定：只有回报与当前悬停格都等于本次命中格
/// 时才返回链接；旧格回报绝不能被借到新格上打开或写。
fn accepted_worker_link(
  report: Option<&SessionHoveredLink>,
  hover_cell: Option<(usize, usize)>,
  cell: PointerCell,
) -> Option<TerminalLink> {
  accepted_worker_report(report, hover_cell, cell).and_then(|report| report.link.clone())
}

fn direct_link_at(snapshot: Option<&TerminalSnapshot>, cell: PointerCell) -> Option<TerminalLink> {
  let runs = snapshot?.rows.get(cell.row)?;
  let mut start = 0usize;
  for run in runs {
    if cell.column >= start && cell.column < start + run.columns {
      return run.link.clone();
    }
    start += run.columns;
  }
  None
}

/// 当前快照与 worker 回报共同决定的悬停目标。direct 链接来自快照，必须
/// 每次重读；否则输出 revision 删掉链接后，视图会继续保留旧下划线/手型。
fn resolved_hover_target(
  snapshot: Option<&TerminalSnapshot>,
  hover_cell: Option<(usize, usize)>,
  report: Option<&SessionHoveredLink>,
  kind: &SessionKind,
) -> Option<HoverTarget> {
  let (column, row) = hover_cell?;
  let cell = PointerCell {
    column,
    row,
    side: CellSide::Left,
  };
  let direct = direct_link_at(snapshot, cell)
    .filter(|link| link_responds(kind, link))
    .map(HoverTarget::Direct);
  let worker = accepted_worker_report(report, hover_cell, cell)
    .and_then(|report| report.link.clone())
    .filter(|link| link_responds(kind, link))
    .map(|link| HoverTarget::Worker {
      cell: (column, row),
      link,
    });
  direct.or(worker)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DragTick {
  cell: PointerCell,
  overshoot: Option<VerticalOvershoot>,
}

/// OSC 22 指针形状 → nsh 光标（CORE-26）：有语义样式的 34 个形状逐一映射；
/// nsh 没有对应值的形状回落 `Auto`，并保持穷尽匹配，新增变体时编译失败。
fn pointer_cursor(shape: PointerShape) -> Cursor {
  match shape {
    PointerShape::Arrow => Cursor::Auto,
    PointerShape::Text => Cursor::Text,
    PointerShape::Pointer => Cursor::Pointer,
    PointerShape::Wait => Cursor::Wait,
    PointerShape::Progress => Cursor::Progress,
    PointerShape::Help => Cursor::Help,
    PointerShape::ContextMenu => Cursor::Auto,
    PointerShape::Cell => Cursor::Auto,
    PointerShape::Crosshair => Cursor::Crosshair,
    PointerShape::VerticalText => Cursor::VerticalText,
    PointerShape::Alias => Cursor::Auto,
    PointerShape::Copy => Cursor::Auto,
    PointerShape::Move => Cursor::Move,
    PointerShape::NoDrop => Cursor::Auto,
    PointerShape::NotAllowed => Cursor::NotAllowed,
    PointerShape::Grab => Cursor::Grab,
    PointerShape::Grabbing => Cursor::Grabbing,
    PointerShape::AllScroll => Cursor::Auto,
    PointerShape::ColResize => Cursor::ColResize,
    PointerShape::RowResize => Cursor::RowResize,
    PointerShape::NResize => Cursor::NResize,
    PointerShape::EResize => Cursor::EResize,
    PointerShape::SResize => Cursor::SResize,
    PointerShape::WResize => Cursor::WResize,
    PointerShape::NEResize => Cursor::NeResize,
    PointerShape::NWResize => Cursor::NwResize,
    PointerShape::SEResize => Cursor::SeResize,
    PointerShape::SWResize => Cursor::SwResize,
    PointerShape::EWResize => Cursor::EwResize,
    PointerShape::NSResize => Cursor::NsResize,
    PointerShape::NESWResize => Cursor::NeswResize,
    PointerShape::NWSEResize => Cursor::NwseResize,
    PointerShape::ZoomIn => Cursor::ZoomIn,
    PointerShape::ZoomOut => Cursor::ZoomOut,
  }
}

fn terminal_font_css(family: &Option<String>, font_size: f32) -> String {
  let family = family
    .as_deref()
    .map(str::to_owned)
    .or_else(|| nsh_base::theme().font_mono.as_deref().map(str::to_owned))
    .unwrap_or_else(|| "monospace".to_owned());
  let families = nsh_core::css_font_families(&family);
  let families = if families.is_empty() {
    "monospace"
  } else {
    families.as_str()
  };
  format!("{font_size}px {families}")
}

/// 快照驱动的 emulator：`line()` 按需把 worker 的一行转成 nsh 的样式行。
struct SnapshotEmulator {
  snapshot: Rc<RefCell<Option<TerminalSnapshot>>>,
  /// 当前悬停目标：直接命中按 run 链接精确加下划线；worker 命中按回报格
  /// 所在 run 近似加下划线（相对路径仅 worker 知道存在性，没有 token 跨度）。
  hovered: Rc<RefCell<Option<HoverTarget>>>,
}

impl SnapshotEmulator {
  fn with_hover(snapshot: Rc<RefCell<Option<TerminalSnapshot>>>, hovered: Rc<RefCell<Option<HoverTarget>>>) -> Self {
    Self { snapshot, hovered }
  }
}

impl TerminalEmulator for SnapshotEmulator {
  fn feed(&mut self, _bytes: &[u8]) {
    // 输出由 worker 解析；UI 只通过 `TerminalApi::write` 的空串触发重绘。
  }

  fn resize(&mut self, _size: TerminalSize) {}

  fn line_count(&self) -> usize {
    self
      .snapshot
      .borrow()
      .as_ref()
      .map(|snapshot| snapshot.rows.len())
      .unwrap_or(0)
  }

  fn line(&self, index: usize) -> TerminalLine {
    let snapshot = self.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return TerminalLine::default();
    };
    let Some(runs) = snapshot.rows.get(index) else {
      return TerminalLine::default();
    };
    let highlight = snapshot
      .search_highlight
      .as_ref()
      .filter(|highlight| highlight.row == index)
      .map(|highlight| highlight.columns.clone());
    let hovered = self.hovered.borrow();
    let mut column = 0usize;
    let mut converted = Vec::with_capacity(runs.len());
    for run in runs {
      let end = column + run.columns;
      let mut style = TerminalStyle::default();
      // 快照已解析 OSC 10/11，默认前景/背景也要写回，不能被 nsh 主题覆盖。
      style.fg = Some(terminal_color(run.foreground));
      style.bg = Some(terminal_color(run.background));
      style.bold = run.bold;
      style.italic = run.italic;
      style.underline = run.underline != UnderlineKind::None
        || match hovered.as_ref() {
          None => false,
          Some(HoverTarget::Direct(link)) => run.link.as_ref() == Some(link),
          Some(HoverTarget::Worker { cell, link }) => {
            run.link.as_ref() == Some(link) || (cell.1 == index && cell.0 >= column && cell.0 < end)
          }
        };
      style.strikethrough = run.strikethrough;
      // 块元素/制表线由格子的几何 canvas 补画；隐藏字形避免行高与字形框
      // 之间出现白缝。带下划线/删除线的块 run 仍走字形路径（ADR-034）。
      style.hidden = run.hidden || block_run_uses_geometry(run);
      if run.selected {
        // worker 的选区用前景/背景反相表示，与块状光标一致。
        style.fg = Some(terminal_color(run.background));
        style.bg = Some(terminal_color(run.foreground));
      }
      if highlight
        .as_ref()
        .is_some_and(|range| column < range.end && end > range.start)
      {
        let overlay = zhimaterm_ui::theme::tokens().search_highlight;
        style.bg = Some(terminal_color(composite(run.background, overlay)));
      }
      converted.push(TerminalRun::new(run.text.clone(), style));
      column = end;
    }
    TerminalLine::new(converted)
  }

  fn cursor(&self) -> Option<TerminalCursor> {
    let snapshot = self.snapshot.borrow();
    let snapshot = snapshot.as_ref()?;
    let cursor = snapshot.cursor_cell?;
    let visible = snapshot
      .rows
      .get(cursor.row)
      .is_some_and(|runs| runs.iter().any(|run| run.cursor));
    if !visible {
      return None;
    }
    let mut position = TerminalCursor::default();
    position.col = cursor.column as u16;
    position.row = cursor.row as u16;
    Some(position)
  }

  fn cursor_position(&self) -> TerminalCursor {
    let snapshot = self.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return TerminalCursor::default();
    };
    let mut position = TerminalCursor::default();
    if let Some(cursor) = snapshot.cursor_cell {
      position.col = cursor.column as u16;
      position.row = cursor.row as u16;
    }
    position
  }

  fn take_events(&mut self) -> Vec<nsh_base::TerminalEmulatorEvent> {
    Vec::new()
  }

  fn modes(&self) -> TerminalModes {
    let snapshot = self.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return TerminalModes::default();
    };
    let mut modes = TerminalModes::default();
    modes.application_cursor = snapshot.application_cursor;
    modes.bracketed_paste = snapshot.bracketed_paste;
    modes
  }
}

/// 块元素/制表线是否交给几何 canvas：带装饰的块 run 仍画字形。
fn block_run_uses_geometry(run: &zhimaterm_terminal::TerminalRun) -> bool {
  run.block && run.underline == UnderlineKind::None && !run.strikethrough && !run.hidden
}

/// 把带 alpha 的叠加色混到底色上（0xRRGGBBAA）。
fn composite(background: u32, overlay: u32) -> u32 {
  let alpha = (overlay & 0xff) as f32 / 255.0;
  let blend = |shift: u32| -> u32 {
    let bottom = ((background >> shift) & 0xff) as f32;
    let top = ((overlay >> shift) & 0xff) as f32;
    (bottom * (1.0 - alpha) + top * alpha).round() as u32
  };
  (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

fn terminal_color(color: u32) -> TerminalColor {
  TerminalColor::Rgb(
    ((color >> 16) & 0xff) as u8,
    ((color >> 8) & 0xff) as u8,
    (color & 0xff) as u8,
  )
}

fn cursor_style_from_color(cursor_color: u32) -> StyleRefinement {
  StyleRefinement::default().bg(zhimaterm_ui::widgets::color(cursor_color))
}

/// 剪贴板快捷键只在终端持有真实键盘焦点时注册。粘贴必须先回到 nsh 的
/// 剪贴板答案再交 worker，因为 bracketed paste 的包裹与净化属于终端模式。
fn bind_clipboard_shortcuts(copy: impl Fn() + 'static, paste: impl Fn() + 'static) {
  let shortcuts = crate::terminal_input::clipboard_shortcuts(cfg!(target_os = "macos"));
  let copy = Rc::new(copy);
  let paste = Rc::new(paste);
  for stroke in shortcuts.copy {
    let copy = Rc::clone(&copy);
    on_key_with(
      stroke,
      nsh_core::element::KeyOptions {
        when: When::Always,
        over_focused: OverFocused::Always,
        ..Default::default()
      },
      move |_| (*copy)(),
    );
  }
  for stroke in shortcuts.paste {
    let paste = Rc::clone(&paste);
    on_key_with(
      stroke,
      nsh_core::element::KeyOptions {
        when: When::Always,
        over_focused: OverFocused::Always,
        ..Default::default()
      },
      move |_| (*paste)(),
    );
  }
}

/// 读取 nsh 的系统剪贴板后调用一次 consumer；空剪贴板以 `None` 回报，
/// 由调用方的粘贴占位把后续输入放行。
pub(crate) fn paste_from_clipboard(send: impl FnOnce(Option<String>) + 'static) {
  spawn(async move {
    let text = clipboard_text().await;
    send((!text.is_empty()).then_some(text));
  });
}

/// 本地按下记账必须与投递结果一致：先记后拒会让后续 release 以不存在的
/// 按下发给 worker，选区与按键状态就会悬挂。
fn record_pressed(pressed: &Cell<Option<MouseButton>>, button: MouseButton, accepted: bool) {
  if accepted {
    pressed.set(Some(button));
  }
}

/// 终端网格的透明命中层。所有指针语义只在这里发生一次：nsh Terminal 不进
/// 鼠标路径，worker 再按当前模式决定上报、选区或滚动。
struct TerminalInteraction {
  state: Rc<AppState>,
  entry: Rc<crate::state::SessionEntry>,
  tab: usize,
  pane: PaneId,
  terminal: ComponentRef<Terminal>,
  snapshot: Rc<RefCell<Option<TerminalSnapshot>>>,
  hovered: Rc<RefCell<Option<HoverTarget>>>,
  metrics: Memo<TerminalMetrics>,
  grid_width: Signal<f32>,
  grid_height: Signal<f32>,
  pressed: Rc<Cell<Option<MouseButton>>>,
  last_motion: Rc<Cell<Option<PointerMotion>>>,
  last_pointer: Rc<Cell<Option<PointerCell>>>,
  drag_tick: Rc<Cell<Option<DragTick>>>,
  drag_ticker_active: Rc<Cell<bool>>,
  wheel_remainder: Rc<Cell<(f32, f32)>>,
  scroll_anchor: Rc<Cell<Option<i32>>>,
  scroll_last_up: Rc<Cell<bool>>,
  marker_at: Rc<Cell<Option<std::time::Instant>>>,
  marker_alpha: Signal<f32>,
  hover_cell: Rc<Cell<Option<(usize, usize)>>>,
  link_hovered: Signal<bool>,
}

impl TerminalInteraction {
  fn focus(&self) {
    // 先同步 nsh 隐藏输入，再更新外壳焦点；点击落下后的第一个按键不能
    // 还留在旧格的输入缓冲区里。
    if let Some(api) = self.terminal.api::<TerminalApi>() {
      api.focus();
    }
    self.state.focus_pane(self.tab, self.pane);
  }

  fn pointer_hit(&self, position: Point<Points>) -> Option<PointerCell> {
    let snapshot = self.snapshot.borrow();
    let snapshot = snapshot.as_ref()?;
    self.metrics.get().pointer_hit(
      self.grid_width.get(),
      self.grid_height.get(),
      snapshot.columns,
      snapshot.rows.len(),
      position.x.0,
      position.y.0,
    )
  }

  fn drag_hit(&self, position: Point<Points>) -> Option<DragTick> {
    let snapshot = self.snapshot.borrow();
    let snapshot = snapshot.as_ref()?;
    let (cell, overshoot) = self.metrics.get().drag_hit(
      self.grid_width.get(),
      self.grid_height.get(),
      snapshot.columns,
      snapshot.rows.len(),
      position.x.0,
      position.y.0,
    )?;
    Some(DragTick { cell, overshoot })
  }

  fn direct_link_at(&self, cell: PointerCell) -> Option<TerminalLink> {
    let snapshot = self.snapshot.borrow();
    let snapshot = snapshot.as_ref();
    direct_link_at(snapshot, cell)
  }

  fn worker_link_at(&self, cell: PointerCell) -> Option<TerminalLink> {
    accepted_worker_link(self.entry.hovered_link.get().as_ref(), self.hover_cell.get(), cell)
  }

  /// worker 回报或输出 revision 到达时，按当前快照重算悬停态。direct 链接
  /// 可能随输出消失，不能因旧 target 仍在就提前返回；worker 回报仍按 cell
  /// 过滤，迟到的旧格结果不能借用。
  fn refresh_worker_hover(&self) {
    let snapshot_ref = self.snapshot.borrow();
    let snapshot = snapshot_ref.as_ref();
    let report = self.entry.hovered_link.get();
    let target = resolved_hover_target(snapshot, self.hover_cell.get(), report.as_ref(), &self.entry.kind);
    drop(snapshot_ref);
    self.set_hover_target(target);
  }

  fn set_hover_target(&self, target: Option<HoverTarget>) {
    let changed = self.hovered.borrow().as_ref() != target.as_ref();
    if !changed {
      return;
    }
    *self.hovered.borrow_mut() = target;
    self.link_hovered.set(self.hovered.borrow().is_some());
    if let Some(api) = self.terminal.api::<TerminalApi>() {
      api.write(String::new());
    }
  }

  fn release_pressed(&self, cell: Option<PointerCell>) {
    let Some(button) = self.pressed.take() else {
      return;
    };
    let cell = cell.unwrap_or(PointerCell {
      column: 0,
      row: 0,
      side: CellSide::Left,
    });
    self.drag_tick.set(None);
    self.drag_ticker_active.set(false);
    self.last_motion.set(None);
    if !self
      .entry
      .mouse(self.gesture_at(cell, MouseAction::Release(button), GestureModifiers::default()))
    {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_release_rejected");
    }
  }

  fn clear_hover(&self) {
    self.hover_cell.set(None);
    self.set_hover_target(None);
  }

  fn update_drag_ticker(&self, tick: Option<DragTick>) {
    self.drag_tick.set(tick);
    if tick.and_then(|tick| tick.overshoot).is_none() {
      self.drag_ticker_active.set(false);
      return;
    }
    if self.drag_ticker_active.replace(true) {
      return;
    }
    let entry = self.entry.clone();
    let drag_tick = self.drag_tick.clone();
    let pressed = self.pressed.clone();
    let active = self.drag_ticker_active.clone();
    schedule_drag_tick(entry, drag_tick, pressed, active);
  }

  /// nsh 只把带有 Press 监听的元素认定为点击目标；PressDown 负责指针按下
  /// 的语义，这里补键盘/辅助技术的无按下激活。
  fn press(&self, event: &PressEvent) {
    if event.clicks == 0 {
      self.focus();
    }
  }

  fn press_down(&self, event: &PressEvent) {
    self.focus();
    self.entry.clear_bell();
    self.last_motion.set(None);
    let cell = self.pointer_hit(event.position);
    self.last_pointer.set(cell);
    let Some(cell) = cell else {
      // 6px 留白、行尾/底部空白与越界：只聚焦，不发 Press，也不起选区。
      return;
    };
    // ⌘/Ctrl+点击链接只打开目标，不把这一下发给 PTY。
    let link_modifier = if cfg!(target_os = "macos") {
      event.modifiers.cmd
    } else {
      event.modifiers.ctrl
    };
    if link_modifier && let Some(link) = self.direct_link_at(cell).or_else(|| self.worker_link_at(cell)) {
      match link {
        TerminalLink::Url(url) => {
          spawn(async move {
            if !nsh_core::element::open_url(url.to_string()).await {
              log::warn!(target: "zhimaterm_app", "terminal.open_url_failed url={url}");
            }
          });
          return;
        }
        TerminalLink::FilePath { path, line, column } => {
          if self.entry.kind.is_local_host() {
            let directory = self.entry.link_directory();
            let target = resolve_link_path(directory.as_deref(), &path);
            if std::fs::metadata(&target).is_ok_and(|metadata| metadata.is_file()) {
              let settings = self.state.settings_snapshot();
              let editor = EditorChoice::from_setting(settings.text_editor.as_deref());
              self.state.modal.set(Modal::ConfirmOpenFile {
                editor,
                path: target,
                line,
                column,
              });
              return;
            }
          }
        }
      }
    }
    let accepted = self.entry.mouse(self.gesture_at(
      cell,
      MouseAction::Press {
        button: MouseButton::Left,
        click_count: event.clicks.max(1) as usize,
      },
      gesture_modifiers(event.modifiers),
    ));
    record_pressed(&self.pressed, MouseButton::Left, accepted);
    if !accepted {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_press_rejected");
    }
  }

  fn press_up(&self, event: &PressEvent) {
    self.last_motion.set(None);
    let Some(button) = self.pressed.take() else {
      return;
    };
    self.drag_tick.set(None);
    self.drag_ticker_active.set(false);
    let cell = self
      .drag_hit(event.position)
      .map(|tick| tick.cell)
      .or(self.last_pointer.get());
    let cell = cell.unwrap_or(PointerCell {
      column: 0,
      row: 0,
      side: CellSide::Left,
    });
    if !self
      .entry
      .mouse(self.gesture_at(cell, MouseAction::Release(button), gesture_modifiers(event.modifiers)))
    {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_release_rejected");
    }
  }

  fn context_menu(&self, event: &ContextMenuEvent) {
    self.focus();
    self.entry.clear_bell();
    self.last_motion.set(None);
    if event.pointer_type.is_none() {
      return;
    }
    let Some(cell) = self.pointer_hit(event.position) else {
      return;
    };
    let modifiers = gesture_modifiers(event.modifiers);
    let press = self.gesture_at(
      cell,
      MouseAction::Press {
        button: MouseButton::Right,
        click_count: 1,
      },
      modifiers,
    );
    if !self.entry.mouse(press) {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_press_rejected");
    }
    if !self
      .entry
      .mouse(self.gesture_at(cell, MouseAction::Release(MouseButton::Right), modifiers))
    {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_release_rejected");
    }
  }

  /// 中间键只由 nsh 的 auxclick 接缝到达（没有独立 Press 事件）；这里
  /// 补成 Press+Release，worker 才能按终端鼠标模式编码。
  fn aux_click(&self, event: &AuxClickEvent) {
    if event.button != AuxClickButton::Middle {
      return;
    }
    self.focus();
    self.entry.clear_bell();
    let Some(cell) = self.pointer_hit(event.position) else {
      return;
    };
    let modifiers = gesture_modifiers(event.modifiers);
    let accepted = self.entry.mouse(self.gesture_at(
      cell,
      MouseAction::Press {
        button: MouseButton::Middle,
        click_count: 1,
      },
      modifiers,
    ));
    if !accepted {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_press_rejected");
    }
    if !self
      .entry
      .mouse(self.gesture_at(cell, MouseAction::Release(MouseButton::Middle), modifiers))
    {
      log::warn!(target: "zhimaterm_app", "terminal.mouse_release_rejected");
    }
  }

  fn mouse_move(&self, event: &MouseEvent) {
    let hit = self.pointer_hit(event.position);
    self.last_pointer.set(hit);
    let previous_cell = self.hover_cell.get();
    self.hover_cell.set(hit.map(|cell| (cell.column, cell.row)));
    // 快照命中的 URL / 绝对路径先决定本地悬停；快照查不到时把格位交给
    // worker 解析相对路径（UX-10–17），这条命令不写 PTY。
    let direct = hit
      .and_then(|cell| self.direct_link_at(cell))
      .filter(|link| link_responds(&self.entry.kind, link));
    let direct_hovered = direct.is_some();
    let direct = direct.map(HoverTarget::Direct);
    let worker = hit.and_then(|cell| {
      self
        .worker_link_at(cell)
        .filter(|link| link_responds(&self.entry.kind, link))
        .map(|link| HoverTarget::Worker {
          cell: (cell.column, cell.row),
          link,
        })
    });
    self.set_hover_target(direct.or(worker));

    if let Some(cell) = hit
      && !direct_hovered
      && previous_cell != Some((cell.column, cell.row))
    {
      self.entry.session.hover_cell(cell.column, cell.row);
    }
    if hit.is_none() && previous_cell.is_some() {
      self.clear_hover();
    }

    let button = self.pressed.get().or(event.pressed_button.and_then(map_button));
    if button == Some(MouseButton::Left) {
      let tick = self.drag_hit(event.position);
      self.update_drag_ticker(tick);
      if let Some(tick) = tick {
        self
          .entry
          .drag_selection(tick.cell.column, tick.cell.row, tick.cell.side, tick.overshoot);
      }
      return;
    }
    let Some(gesture) = self.gesture(
      event.position,
      MouseAction::Motion(button),
      gesture_modifiers(event.modifiers),
    ) else {
      return;
    };
    let key = (gesture.column, gesture.row, gesture.side, button);
    if button.is_none() {
      if self.last_motion.replace(Some(key)) == Some(key) {
        return;
      }
    } else {
      self.last_motion.set(Some(key));
    }
    // 高频 motion 允许被 state 层丢弃；是否可靠由事件类型决定。
    let _ = self.entry.mouse(gesture);
  }

  fn mouse_leave(&self, event: &MouseEvent) {
    let release_cell = self.pointer_hit(event.position).or(self.last_pointer.get());
    self.release_pressed(release_cell);
    self.last_motion.set(None);
    self.clear_hover();
  }

  fn window_leave(&self) {
    self.release_pressed(self.last_pointer.get());
    self.last_motion.set(None);
    self.clear_hover();
  }

  fn wheel(&self, event: &WheelEvent) {
    let metrics = self.metrics.get();
    let (dx, dy) = match event.delta {
      nsh_core::WheelDelta::Lines(p) => (p.x, p.y),
      nsh_core::WheelDelta::Points(p) => (p.x.0 / metrics.cell_width, p.y.0 / metrics.cell_height),
    };
    let (mut rest_x, mut rest_y) = self.wheel_remainder.get();
    rest_x += dx;
    rest_y += dy;
    let lines_x = rest_x.trunc();
    let lines_y = rest_y.trunc();
    self.wheel_remainder.set((rest_x - lines_x, rest_y - lines_y));
    if lines_x == 0.0 && lines_y == 0.0 {
      return;
    }
    let modifiers = gesture_modifiers(event.modifiers);
    if lines_y != 0.0 {
      let up = lines_y < 0.0;
      if let Some(snapshot) = self.snapshot.borrow().as_ref() {
        let offset = snapshot.display_offset as i32;
        if offset == 0 {
          self.scroll_anchor.set(None);
          self.marker_alpha.set(0.0);
        } else {
          if self.scroll_anchor.get().is_none() || self.scroll_last_up.get() != up {
            let rows = snapshot.rows.len() as i32;
            self
              .scroll_anchor
              .set(Some(if up { -offset } else { rows - 1 - offset }));
          }
          self.scroll_last_up.set(up);
          self.marker_at.set(Some(std::time::Instant::now()));
          self.marker_alpha.set(1.0);
          let at = self.marker_at.clone();
          let alpha = self.marker_alpha;
          set_timeout(Duration::from_millis(1000), move || {
            if at.get().is_some() {
              alpha.set(0.0);
            }
          });
        }
      }
      let direction = if up { WheelDirection::Up } else { WheelDirection::Down };
      if let Some(gesture) = self.gesture(
        event.position,
        MouseAction::Wheel(direction, lines_y.abs() as i32),
        modifiers,
      ) {
        let _ = self.entry.mouse(gesture);
      }
    }
    if lines_x != 0.0 {
      let direction = if lines_x < 0.0 {
        WheelDirection::Left
      } else {
        WheelDirection::Right
      };
      if let Some(gesture) = self.gesture(
        event.position,
        MouseAction::Wheel(direction, lines_x.abs() as i32),
        modifiers,
      ) {
        let _ = self.entry.mouse(gesture);
      }
    }
  }

  fn gesture_at(&self, cell: PointerCell, action: MouseAction, modifiers: GestureModifiers) -> MouseGesture {
    MouseGesture {
      action,
      column: cell.column,
      row: cell.row,
      side: cell.side,
      modifiers,
    }
  }

  fn gesture(&self, position: Point<Points>, action: MouseAction, modifiers: GestureModifiers) -> Option<MouseGesture> {
    let cell = self.pointer_hit(position)?;
    Some(self.gesture_at(cell, action, modifiers))
  }
}

/// 拖选越出上下缘后，指针不动也要继续送同一格与越界量：worker 每次
/// `DragSelection` 至多滚一档，连续命令才形成自动滚动。释放/失焦把
/// active 置假，链上最后一拍自然退场。
fn schedule_drag_tick(
  entry: Rc<crate::state::SessionEntry>,
  drag_tick: Rc<Cell<Option<DragTick>>>,
  pressed: Rc<Cell<Option<MouseButton>>>,
  active: Rc<Cell<bool>>,
) {
  set_timeout(Duration::from_millis(50), move || {
    if !active.get() || pressed.get() != Some(MouseButton::Left) {
      active.set(false);
      return;
    }
    let Some(tick) = drag_tick.get().filter(|tick| tick.overshoot.is_some()) else {
      active.set(false);
      return;
    };
    entry.drag_selection(tick.cell.column, tick.cell.row, tick.cell.side, tick.overshoot);
    schedule_drag_tick(entry.clone(), drag_tick.clone(), pressed.clone(), active.clone());
  });
}

/// 文件链接解析：`~` 展开后用会话当前目录拼接相对路径；绝对路径原样。
/// worker 已对相对路径做存在性验证，打开系统目标时不再重做链接识别。
fn resolve_link_path(directory: Option<&Path>, raw: &str) -> PathBuf {
  let expanded = crate::editor::expand_home(raw);
  if expanded.is_absolute() {
    expanded
  } else {
    directory
      .map(|directory| directory.join(expanded))
      .unwrap_or_else(|| PathBuf::from(raw))
  }
}

fn link_responds(kind: &SessionKind, link: &TerminalLink) -> bool {
  match link {
    TerminalLink::Url(_) => true,
    TerminalLink::FilePath { .. } => kind.is_local_host(),
  }
}

/// 一个格的终端组件。
#[derive(Clone, PartialEq, Props)]
pub struct TerminalPaneProps {
  pub entry_id: usize,
  pub tab: usize,
  pub pane: PaneId,
}

/// 绘制一个会话格。
#[component]
pub fn TerminalPane(props: TerminalPaneProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let entry = state
    .entry_by_id(props.entry_id)
    .expect("the terminal pane names a live session");
  let snapshot = entry.snapshot.clone();
  let hovered_link = Rc::new(RefCell::new(None::<HoverTarget>));
  let emulator_hover = hovered_link.clone();
  provide_context(TerminalEmulatorFactory::new(move |_size, _scrollback| {
    Box::new(SnapshotEmulator::with_hover(snapshot.clone(), emulator_hover.clone()))
  }));

  let term = component_ref::<Terminal>();
  // 按键接管表的子组件要用同一个组件句柄；句柄可复制，终端元素照常挂 ref。
  provide_context(term);
  // 句柄进注册表：键盘路径（会话列表 Enter/Esc）把焦点交回聚焦格终端用；
  // 组件卸载（分屏关格、换标签）时随 owner 撤号（ADR-074 §2）。
  state.register_terminal(props.tab, props.pane, term);
  {
    let state = state.clone();
    let tab = props.tab;
    let pane = props.pane;
    cleanup(move || state.unregister_terminal(tab, pane));
  }
  // 网格内容宽高：由布局回调给出；绘制、命中和尺寸上报共用。
  let grid_width = signal(0.0f32);
  let grid_height = signal(0.0f32);
  let geometry_snapshot = entry.snapshot.clone();
  let marker_snapshot = entry.snapshot.clone();
  let geometry_revision = entry.revision;
  let image_snapshot = entry.snapshot.clone();
  let image_revision = entry.revision;
  let image_cache: ImageCache = Rc::new(RefCell::new(HashMap::new()));
  let view_entry = entry.clone();
  effect(move || {
    // worker 的帧没有主动重绘入口：空写入只更新 nsh 的版本信号，让虚拟
    // 列表重新读取本 emulator 的快照。
    view_entry.revision.get();
    let _ = view_entry.resize_retry();
    let _ = view_entry.input_retry();
    if !view_entry.flush_pending_resize() && !view_entry.resize_retry_scheduled() {
      view_entry.set_resize_retry_scheduled(true);
      let retry_entry = view_entry.clone();
      set_timeout(Duration::from_millis(16), move || {
        retry_entry.set_resize_retry_scheduled(false);
        retry_entry.wake_resize_retry();
      });
    }
    if !view_entry.flush_pending_input() && !view_entry.input_retry_scheduled() {
      view_entry.set_input_retry_scheduled(true);
      let retry_entry = view_entry.clone();
      spawn(async move {
        next_frame().await;
        retry_entry.set_input_retry_scheduled(false);
        retry_entry.wake_input_retry();
      });
    }
    if let Some(api) = term.api::<TerminalApi>() {
      api.write(String::new());
    }
  });

  // kitty/modifyOtherKeys 只看 worker 的快照投影；它只决定 macOS 的
  // Option 文本键是否也要按核心编码，不在这里编码按键。
  let kitty = signal(
    entry
      .snapshot
      .borrow()
      .as_ref()
      .is_some_and(|snapshot| snapshot.kitty_keyboard),
  );

  // 终端真实键盘焦点：nsh 的隐藏输入在组件内部，外层元素用 focus-within
  // 观察；只有这里为真时才挂按键接管表，侧栏/搜索框/模态的键不会被抢走。
  let terminal_focused = signal(false);
  let term_focus_ref = element_ref();
  let focus_in_state = state.clone();
  let focus_in_tab = props.tab;
  let focus_in_pane = props.pane;
  term_focus_ref.on_focus_in(move || {
    terminal_focused.set(true);
    focus_in_state.note_terminal_focus(focus_in_tab, focus_in_pane);
  });
  term_focus_ref.on_focus_out(move || {
    terminal_focused.set(false);
  });
  let keys_active = signal(false);
  let window = current_window();

  // 回看标记：滚动开始时锚定视口边缘的内容行，滚回实时视图即清空。
  let scroll_anchor = Rc::new(Cell::new(None::<i32>));
  let scroll_last_up = Rc::new(Cell::new(false));
  let marker_at = Rc::new(Cell::new(None::<std::time::Instant>));
  let marker_alpha = signal(0.0f32);
  let hover_cell = Rc::new(Cell::new(None::<(usize, usize)>));
  let link_hovered = signal(false);

  // 光标形状/闪烁/颜色随快照同步：闪烁交给 nsh 的 cursor_blink，避免应用
  // 再起一套 500ms 时钟；块光标的文字反相仍无公开 API（已知最小差异）。
  let cursor_shape = signal(CursorKind::Block);
  let cursor_blink = signal(false);
  let cursor_color = signal(0u32);
  let cursor_entry = entry.clone();
  effect(move || {
    let _ = cursor_entry.revision.get();
    let snapshot = cursor_entry.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return;
    };
    if cursor_shape.get_untracked() != snapshot.cursor_shape {
      cursor_shape.set(snapshot.cursor_shape);
    }
    if kitty.get_untracked() != snapshot.kitty_keyboard {
      kitty.set(snapshot.kitty_keyboard);
    }
    if cursor_blink.get_untracked() != snapshot.cursor_blinking {
      cursor_blink.set(snapshot.cursor_blinking);
    }
    if cursor_color.get_untracked() != snapshot.cursor_color {
      cursor_color.set(snapshot.cursor_color);
    }
  });

  // 本格临时字号覆盖设置字号；基行高、实测格宽/格高都由同一个 computed
  // 派生。PTY resize 与鼠标/图像/块几何读取同一份值，不再各自测量字体。
  // nsh Terminal 的字体度量在挂载时进入虚拟列表，变化后等下一帧空写一次
  // 推动它重读。
  let font_override = entry.font_size_override;
  let global_font_size = state.font_size;
  let font_family = state.font_family;
  let font_features = state.font_features;
  let metrics = computed(move || {
    let font_size = font_override.get().unwrap_or(global_font_size.get());
    TerminalMetrics::new(&font_family.get(), font_size)
  });
  let font_term = term;
  effect(move || {
    let _ = metrics.get();
    let term = font_term;
    spawn(async move {
      next_frame().await;
      if let Some(api) = term.api::<TerminalApi>() {
        api.write(String::new());
      }
    });
  });
  let data_entry = entry.clone();
  let resize_entry = entry.clone();
  let search_entry = entry.clone();
  let search_state = state.clone();
  let search_effect_state = state.clone();
  let focus_state = state.clone();
  let focus_entry = entry.clone();
  let notice_state = state.clone();
  let notice_entry = entry.clone();
  let focus_term = term;
  let search_input = element_ref();
  let tab = props.tab;
  let pane = props.pane;
  // 本格是否持有分屏焦点：闭包订阅 focus_rev 与 active，焦点切换只重算
  // 这些闭包，不再重建分屏树（layout_rev 只承载结构变化）。
  let focus_key = state.focus_key;
  let focused_now = signal(false);
  effect(move || {
    let next = focus_key.get() == Some((tab, pane));
    if focused_now.get_untracked() != next {
      focused_now.set(next);
    }
  });
  let focused = move || focused_now.get();
  let focused_for_effect = focused;
  let entry_id = props.entry_id;
  let key_state = state.clone();
  let apple = nsh_core::element::apple_keys();
  let multi_pane = state
    .tabs
    .get()
    .into_iter()
    .find(|candidate| candidate.id == tab)
    .is_some_and(|candidate| candidate.tree.borrow().panes().len() > 1);

  // 活动标签/分屏焦点/搜索与模态关闭后把键盘焦点交回终端；首帧 API
  // 可能尚未注册，等下一帧再试。
  let focus_window = window.clone();
  effect(move || {
    let is_focused = focused_for_effect();
    let search_open = focus_state.search_open.get();
    let modal_open = !focus_state.modal.get().is_none();
    // 焦点上报是边沿事件：窗口激活、格焦点、搜索/模态都要参与；切格/切
    // 标签/失焦会发 false，前台程序才不会一直以为自己是焦点（ADR-003）。
    let window_active = focus_window.state().is_none_or(|state| state.focused);
    let report = is_focused && terminal_focused.get() && window_active && !search_open && !modal_open;
    focus_entry.report_focus(report);
    if keys_active.get_untracked() != report {
      keys_active.set(report);
    }
    // 会话列表键盘导航期间不抢焦点（ADR-061）：↑↓ 切换会话后焦点留在列表，
    // 下一次方向键不能落进 shell；列表失焦（Enter/Esc/点击）后恢复自动对焦。
    if is_focused
      && !search_open
      && !modal_open
      && !focus_state.session_list_focused.get()
      && !focus_state.sidebar_filter_focused.get()
    {
      let term = focus_term;
      spawn(async move {
        for _ in 0..60 {
          next_frame().await;
          if !focused_for_effect() {
            break;
          }
          if let Some(api) = term.api::<TerminalApi>() {
            api.focus();
            break;
          }
        }
      });
    }
  });
  let cleanup_entry = entry.clone();
  cleanup(move || cleanup_entry.report_focus(false));

  // 命令队列满时 Focus 边沿会被拒而不发；跟随输入重试代际重新上报当前值，
  // 让红绘效应的重试循环把排空后的边沿补上。单独起效应避免每次重试都
  // 重新抢焦点（IME 组合期间尤其不能重复 focus）。
  let focus_retry_entry = entry.clone();
  effect(move || {
    focus_retry_entry.input_retry();
    focus_retry_entry.report_focus(keys_active.get());
  });

  // 搜索输入框打开即聚焦；关闭时上面的 effect 会把焦点还给终端。
  effect(move || {
    if search_effect_state.search_open.get() {
      let input = search_input;
      spawn(async move {
        next_frame().await;
        input.focus();
      });
    }
  });

  let interaction = Rc::new(TerminalInteraction {
    state: state.clone(),
    entry: entry.clone(),
    tab,
    pane,
    terminal: term,
    snapshot: entry.snapshot.clone(),
    hovered: hovered_link.clone(),
    metrics,
    grid_width,
    grid_height,
    pressed: Rc::new(Cell::new(None::<MouseButton>)),
    last_motion: Rc::new(Cell::new(None)),
    last_pointer: Rc::new(Cell::new(None)),
    drag_tick: Rc::new(Cell::new(None)),
    drag_ticker_active: Rc::new(Cell::new(false)),
    wheel_remainder: Rc::new(Cell::new((0.0f32, 0.0f32))),
    scroll_anchor: scroll_anchor.clone(),
    scroll_last_up: scroll_last_up.clone(),
    marker_at: marker_at.clone(),
    marker_alpha,
    hover_cell: hover_cell.clone(),
    link_hovered,
  });
  {
    let refresh = interaction.clone();
    let report_entry = entry.clone();
    effect(move || {
      // 输出 revision 会替换快照里的 run/link；只监听 worker 回报会留下旧
      // direct 下划线与手型。两个信号都在同一次 effect 里重算。
      let _ = report_entry.revision.get();
      report_entry.hovered_link.get();
      refresh.refresh_worker_hover();
    });
  }
  // 外部松开后 nsh 可能收不到 PressUp；窗口失焦必须补一条 Release，
  // 否则 worker 的 selecting 会一直延续到下一次拖动。
  let blur_interaction = interaction.clone();
  let blur_window = window;
  effect(move || {
    if blur_window.state().is_some_and(|state| !state.focused) {
      blur_interaction.window_leave();
    }
  });

  view()
    .test_id("terminal-pane")
    .flex_1()
    .min_w(px(0.0))
    .min_h(px(0.0))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_terminal))
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .test_id(&format!("terminal-grid:{pane}"))
        // 网格内边距是 ADR-064 的绘制/命中/PTY 同源口径，不并入间距档位。
        .p(px(GRID_PADDING))
        .element_ref(&term_focus_ref)
        .child(image_layer_view(
          &image_snapshot,
          image_revision,
          ImageLayer::BelowBackground,
          &image_cache,
          metrics,
          grid_height,
        ))
        .child(image_layer_view(
          &image_snapshot,
          image_revision,
          ImageLayer::BelowText,
          &image_cache,
          metrics,
          grid_height,
        ))
        .child(dynamic(move || {
          // nsh Terminal 的字体度量在挂载时进入虚拟列表；仅更新 props 不会
          // 重排已挂载的列表。字体/行高变化时换掉承载它的父节点 key，强制
          // 重建 Terminal（快照仍由 entry 持有，重建只影响视图侧列表）。
          let metrics = metrics.get();
          let features = font_features.get();
          let key = format!(
            "{}-{}-{}-{}-{}-{}",
            font_family.get().unwrap_or_default(),
            metrics.font_size,
            metrics.line_height,
            metrics.nsh_font_size,
            metrics.nsh_line_height,
            features
          );
          let data_entry = data_entry.clone();
          let resize_entry = resize_entry.clone();
          view().key(key).flex_1().min_h(px(0.0)).flex_col().child(
            terminal()
              .component_ref(&term)
              .test_id(&format!("terminal-view:{pane}"))
              // 交互层对读屏隐藏，终端名称必须落在 Terminal 自身的 label，
              // 否则读屏只剩一块无可命名的画布。
              .accessibility_label(format!("终端 {pane}"))
              .flex_1()
              .pointer_events(PointerEvents::None)
              .scrollback(0u32)
              .font_family(move || font_family.get().map(SharedString::from))
              .font_size(move || px(metrics.nsh_font_size))
              .line_height(move || px(metrics.nsh_line_height))
              .font_feature_settings(move || SharedString::from(font_features.get()))
              .cursor_blink(move || cursor_blink.get())
              .cursor_style(move |_| cursor_style_from_color(cursor_color.get()))
              .cursor_class(move || {
                let shape = match cursor_shape.get() {
                  CursorKind::Block => "bg-foreground",
                  CursorKind::Beam => "bg-foreground w-0.5",
                  CursorKind::Underline => "bg-foreground h-0.5",
                };
                Some(SharedString::from(shape))
              })
              .on_data(move |data: &SharedString| {
                // nsh 没有回执/重发 API；拒收必须显式记录，不能静默丢字节。
                if !data_entry.write(data.as_str()) {
                  log::warn!(target: "zhimaterm_app", "terminal.input_rejected");
                }
              })
              .on_resize(move |event: &nsh_base::TerminalEvent| {
                if let nsh_base::TerminalEvent::Resize(cols, rows) = event {
                  let (width, height) = metrics.resize_pixels();
                  resize_entry.resize(*cols as usize, *rows as usize, width, height);
                }
              }),
          )
        }))
        // 块元素/制表线几何层：字形已在 SnapshotEmulator 里隐藏，这里按格
        // 画矩形与灰度；不参与命中测试，鼠标仍落到终端。
        .child(
          canvas(move || {
            let _ = geometry_revision.get();
            let snapshot = geometry_snapshot.borrow();
            let Some(snapshot) = snapshot.as_ref() else {
              return Painter::new();
            };
            if snapshot.rows.is_empty() {
              return Painter::new();
            }
            let metrics = metrics.get();
            let cell_width = metrics.cell_width;
            let line_height = metrics.cell_height;
            let grid_top = metrics.grid_top(grid_height.get(), snapshot.rows.len());
            let mut painter = Painter::new();
            for (row, runs) in snapshot.rows.iter().enumerate() {
              let mut column = 0usize;
              for run in runs {
                if block_run_uses_geometry(run) {
                  let color = if run.selected || (run.cursor && snapshot.cursor_shape == CursorKind::Block) {
                    run.background
                  } else {
                    run.foreground
                  };
                  for (offset, ch) in run.text.chars().enumerate() {
                    if let Some(geometry) = crate::terminal_geometry::block_geometry(ch) {
                      painter = paint_block_geometry(
                        painter,
                        geometry,
                        (column + offset) as f32 * cell_width,
                        grid_top + row as f32 * line_height,
                        cell_width,
                        line_height,
                        color,
                      );
                    }
                  }
                }
                column += run.columns;
              }
            }
            painter
          })
          .absolute()
          .top(px(GRID_PADDING))
          .bottom(px(GRID_PADDING))
          .left(px(GRID_PADDING))
          .right(px(GRID_PADDING))
          .pointer_events(PointerEvents::None)
          .on_layout(move |bounds: &Bounds<Points>| {
            grid_width.set(bounds.size.width.0);
            grid_height.set(bounds.size.height.0);
          }),
        )
        .child(image_layer_view(
          &image_snapshot,
          image_revision,
          ImageLayer::AboveText,
          &image_cache,
          metrics,
          grid_height,
        ))
        // 透明交互层只铺在网格上，盖住 nsh Terminal 自带的指针层；搜索、会话
        // 提示与运行面板都在网格之后/组件之外，不会被这层拦住。Press 监听
        // 让 nsh 把点击目标认定为本层，PressDown 再显式同步 AppState 焦点。
        .child({
          let press = interaction.clone();
          let press_down = interaction.clone();
          let press_up = interaction.clone();
          let context = interaction.clone();
          let moved = interaction.clone();
          let left = interaction.clone();
          let wheel = interaction.clone();
          let aux = interaction.clone();
          let cursor_entry = entry.clone();
          let cursor_hover = link_hovered;
          view()
            .test_id(&format!("terminal-interaction:{pane}"))
            .absolute()
            .inset_0()
            .focusable(false)
            .select_none()
            .accessibility_elements_hidden(true)
            .pointer_events(PointerEvents::Auto)
            .bg(move || alpha(0x0000_0000))
            .cursor(move || {
              if cursor_hover.get() {
                Cursor::Pointer
              } else {
                pointer_cursor(cursor_entry.pointer_shape.get())
              }
            })
            .on_press(move |event: &PressEvent| press.press(event))
            .on_press_down(move |event: &PressEvent| press_down.press_down(event))
            .on_press_up(move |event: &PressEvent| press_up.press_up(event))
            .on_context_menu(move |event: &ContextMenuEvent| context.context_menu(event))
            .on_mouse_move(move |event: &MouseEvent| moved.mouse_move(event))
            .on_mouse_leave(move |event: &MouseEvent| left.mouse_leave(event))
            .on_aux_click(move |event: &AuxClickEvent| aux.aux_click(event))
            .on_wheel(move |event: &WheelEvent| wheel.wheel(event))
        }),
    )
    // 终端真正持焦时才挂按键接管表；失焦/切格/模态打开即卸载，绑定随
    // 组件 owner 一起移除，侧栏与搜索框的按键不会被终端抢走。
    .child(when(
      move || keys_active.get(),
      move || terminal_key_forwarder().entry_id(entry_id).option_text(false),
    ))
    .child(when(
      move || keys_active.get() && apple && (key_state.option_as_alt.get() || kitty.get()),
      move || terminal_key_forwarder().entry_id(entry_id).option_text(true),
    ))
    // 回看标记画在左侧 6px 留白里；滚动停止 1s 后淡出。
    .child(
      canvas(move || {
        let _ = geometry_revision.get();
        let alpha = marker_alpha.get();
        if alpha <= 0.0 {
          return Painter::new();
        }
        let Some(anchor) = scroll_anchor.get() else {
          return Painter::new();
        };
        let snapshot = marker_snapshot.borrow();
        let Some(snapshot) = snapshot.as_ref() else {
          return Painter::new();
        };
        let row = anchor + snapshot.display_offset as i32;
        if row < 0 || row as usize >= snapshot.rows.len() {
          return Painter::new();
        }
        let metrics = metrics.get();
        let line_height = metrics.cell_height;
        let grid_top = metrics.grid_top(grid_height.get(), snapshot.rows.len());
        let marker = zhimaterm_ui::theme::tokens().scroll_marker;
        let rgb = (marker >> 8) & 0x00ff_ffff;
        let a = ((marker & 0xff) as f32 * alpha) as u32;
        Painter::new()
          .fill_color(Hsla::from(nsh_core::color::rgba((rgb << 8) | a)))
          .fill_rect(px(1.0), grid_top + row as f32 * line_height, px(4.0), line_height)
      })
      .absolute()
      .left_0()
      .top(px(GRID_PADDING))
      .bottom(px(GRID_PADDING))
      .w(px(GRID_PADDING))
      .pointer_events(PointerEvents::None),
    )
    .child(dynamic({
      let state = notice_state.clone();
      let entry = notice_entry.clone();
      move || session_notice(&state, &entry, tab, pane)
    }))
    .child(dynamic({
      move || {
        if !focused() || !multi_pane {
          return view().into_element();
        }
        view()
          .test_id(&format!("pane-focus-ring:{pane}"))
          .absolute()
          .top_0()
          .bottom_0()
          .left_0()
          .right_0()
          .border_2()
          .pointer_events(PointerEvents::None)
          .border_color(move || color(zhimaterm_ui::theme::tokens().border_focus))
          .into_element()
      }
    }))
    .child(when(
      {
        let state = search_state.clone();
        move || state.search_open.get() && focused()
      },
      {
        let state = search_state.clone();
        let entry = search_entry.clone();
        let input = search_input;
        move || crate::shell::search_overlay(&state, &entry, &input)
      },
    ))
}

/// 终端按键接管组件：只在终端持焦时挂载，卸载时 nsh 会随 owner 移除绑定。
#[derive(Clone, PartialEq, Props)]
pub struct TerminalKeyForwarderProps {
  pub entry_id: usize,
  /// true = macOS Option 文本键组；false = 常驻组。
  pub option_text: bool,
}

#[component]
fn TerminalKeyForwarder(props: TerminalKeyForwarderProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let Some(entry) = state.entry_by_id(props.entry_id) else {
    return view();
  };
  let term = use_context::<ComponentRef<Terminal>>().expect("the pane provides its terminal ref");
  let registered = stored(false);
  if !registered.with(|done| *done) {
    registered.with(|done| *done = true);
    let keys = if props.option_text {
      crate::terminal_input::option_alt(nsh_core::element::os())
    } else {
      crate::terminal_input::always(nsh_core::element::apple_keys(), nsh_core::element::os())
    };
    for key in keys {
      let entry = entry.clone();
      let input = key.input;
      let clears_input = key.clears_input;
      on_key_with(
        &key.stroke,
        nsh_core::element::KeyOptions {
          when: When::Always,
          repeat: true,
          over_focused: OverFocused::Always,
          ..Default::default()
        },
        move |_| {
          if !entry.key(input.clone()) {
            log::warn!(target: "zhimaterm_app", "terminal.key_rejected");
            return;
          }
          // Enter 家族转发后清掉 nsh 隐藏输入的缓冲区，避免下一次行编辑键
          // 基于旧文本多发字节（与 nsh 自己处理 `\r` 的行为一致）。
          if clears_input && let Some(api) = term.api::<TerminalApi>() {
            api.clear_input();
          }
        },
      );
    }
    // 复制/粘贴绑定只挂在一个接管实例上；macOS 的第二个 Option 文本键组
    // 若也注册会让同一组合产生两份动作。
    if !props.option_text {
      let copy_entry = entry.clone();
      let paste_entry = entry.clone();
      bind_clipboard_shortcuts(
        move || {
          if !copy_entry.copy_selection() {
            log::warn!(target: "zhimaterm_app", "terminal.copy_rejected");
          }
        },
        move || {
          let Some(id) = paste_entry.begin_paste() else {
            return;
          };
          let entry = paste_entry.clone();
          paste_from_clipboard(move |text| entry.complete_paste(id, text));
        },
      );
    }
  }
  view()
}

fn session_notice(
  state: &Rc<AppState>,
  entry: &Rc<crate::state::SessionEntry>,
  tab: usize,
  pane: PaneId,
) -> AnyElement {
  if let Some(record) = entry.agent_offer.get() {
    let tool = record.tool.clone();
    let restore_entry = entry.clone();
    let restore_record = record.clone();
    let ignore_entry = entry.clone();
    let ignore_record = record;
    return view()
      .flex_none()
      .px_3()
      .py_2()
      .gap_2()
      .flex_row()
      .items_center()
      .border_t_1()
      .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
      .bg(move || color(zhimaterm_ui::theme::tokens().bg_warn))
      .child(
        text(format!("检测到未结束的 {tool} 会话，可恢复上次工作。"))
          .flex_1()
          .text_size(text_meta())
          .text_color(move || color(zhimaterm_ui::theme::tokens().warn_strong)),
      )
      .child(secondary_button("忽略", move || {
        let _ = ignore_entry.session.discard_agent_record(ignore_record.identity());
        ignore_entry.agent_offer.set(None);
      }))
      .child(primary_button("恢复", move || {
        match restore_entry.session.resume_agent(restore_record.clone()) {
          Ok(()) => restore_entry.agent_offer.set(None),
          Err(error) => log::warn!(target: "zhimaterm_app", "agent.resume_failed error={error}"),
        }
      }))
      .into_element();
  }
  let status = entry.status.get();
  let message = match &status {
    crate::state::SessionStatus::Starting => Some("正在连接…".to_owned()),
    crate::state::SessionStatus::Failed(message)
    | crate::state::SessionStatus::Exited(message)
    | crate::state::SessionStatus::Disconnected(message) => Some(message.clone()),
    crate::state::SessionStatus::Running => None,
  };
  let Some(message) = message else {
    return view().into_element();
  };
  let over = status.is_over();
  let close_state = state.clone();
  view()
    .flex_none()
    .px_3()
    .py_2()
    .gap_2()
    .flex_row()
    .items_center()
    .border_t_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .child(
      text(message)
        .flex_1()
        .number_of_lines(2)
        .text_size(text_meta())
        .text_color(move || {
          if over {
            color(zhimaterm_ui::theme::tokens().danger_text)
          } else {
            color(zhimaterm_ui::theme::tokens().fg_secondary)
          }
        }),
    )
    .children(over.then(|| {
      secondary_button("关闭", move || {
        close_state.close_pane(tab, pane);
      })
      .into_element()
    }))
    .into_element()
}

fn map_button(button: nsh_core::MouseButton) -> Option<MouseButton> {
  match button {
    nsh_core::MouseButton::Left => Some(MouseButton::Left),
    nsh_core::MouseButton::Right => Some(MouseButton::Right),
    nsh_core::MouseButton::Middle => Some(MouseButton::Middle),
    _ => None,
  }
}

fn gesture_modifiers(modifiers: nsh_core::keymap::Modifiers) -> GestureModifiers {
  GestureModifiers {
    shift: modifiers.shift,
    alt: modifiers.alt,
    control: modifiers.ctrl,
  }
}

fn paint_block_geometry(
  painter: Painter,
  geometry: crate::terminal_geometry::BlockGeometry,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  rgb: u32,
) -> Painter {
  use crate::terminal_geometry::BlockGeometry;
  match geometry {
    BlockGeometry::Rect(rx, ry, rw, rh) => painter.fill_color(Hsla::from(nsh_core::color::rgb(rgb))).fill_rect(
      x + rx * width,
      y + ry * height,
      rw * width,
      rh * height,
    ),
    BlockGeometry::Rects(rects) => {
      let mut painter = painter.fill_color(Hsla::from(nsh_core::color::rgb(rgb)));
      for (rx, ry, rw, rh) in rects {
        painter = painter.fill_rect(x + rx * width, y + ry * height, rw * width, rh * height);
      }
      painter
    }
    BlockGeometry::Shade(alpha) => painter
      .fill_color(Hsla::from(nsh_core::color::rgba((rgb << 8) | u32::from(alpha))))
      .fill_rect(x, y, width, height),
  }
}

/// kitty 图像的一层：动态重建元素，但 ImageSrc 按 (image_id, generation,
/// source) 缓存，避免每帧把同一张位图重新上传给平台。
fn image_layer_view(
  snapshot: &Rc<RefCell<Option<TerminalSnapshot>>>,
  revision: Signal<u64>,
  layer: ImageLayer,
  cache: &ImageCache,
  metrics: Memo<TerminalMetrics>,
  grid_height: Signal<f32>,
) -> AnyElement {
  let snapshot = snapshot.clone();
  let cache = cache.clone();
  dynamic(move || {
    let _ = revision.get();
    let metrics = metrics.get();
    let borrowed = snapshot.borrow();
    let Some(snapshot) = borrowed.as_ref() else {
      return view()
        .absolute()
        .top(px(GRID_PADDING))
        .bottom(px(GRID_PADDING))
        .left(px(GRID_PADDING))
        .right(px(GRID_PADDING))
        .into_element();
    };
    let cell_width = metrics.cell_width;
    let line_height = metrics.cell_height;
    let grid_top = metrics.grid_top(grid_height.get(), snapshot.rows.len());
    let mut placements: Vec<&ImagePlacement> = snapshot
      .images
      .iter()
      .filter(|placement| placement.layer == layer)
      .collect();
    placements.sort_by_key(|placement| placement.z);
    let children = placements.into_iter().filter_map(|placement| {
      let source = cached_image_source(placement, &cache)?;
      let x = placement.viewport_col as f32 * cell_width + placement.cell_offset_x as f32;
      let y = grid_top + placement.viewport_row as f32 * line_height + placement.cell_offset_y as f32;
      Some(
        image(source)
          .absolute()
          .left(px(x))
          .top(px(y))
          .w(px(placement.pixel_width as f32))
          .h(px(placement.pixel_height as f32))
          .pointer_events(PointerEvents::None)
          .into_element(),
      )
    });
    view()
      .absolute()
      .top(px(GRID_PADDING))
      .bottom(px(GRID_PADDING))
      .left(px(GRID_PADDING))
      .right(px(GRID_PADDING))
      .pointer_events(PointerEvents::None)
      .children(children)
      .into_element()
  })
}

fn cached_image_source(placement: &ImagePlacement, cache: &ImageCache) -> Option<ImageSrc> {
  let key = (placement.image_id, placement.generation, placement.source);
  if let Some(source) = cache.borrow().get(&key) {
    return Some(source.clone());
  }
  let bitmap = &placement.bitmap;
  let source = placement.source;
  let x = source.x.min(bitmap.width);
  let y = source.y.min(bitmap.height);
  let width = source.width.min(bitmap.width.saturating_sub(x));
  let height = source.height.min(bitmap.height.saturating_sub(y));
  if width == 0 || height == 0 {
    return None;
  }
  let pixels: Arc<[u8]> = if width == bitmap.width && height == bitmap.height && x == 0 && y == 0 {
    bitmap.pixels.clone()
  } else {
    let mut cropped = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
      let start = (((y + row) * bitmap.width) + x) as usize * 4;
      cropped.extend_from_slice(&bitmap.pixels[start..start + width as usize * 4]);
    }
    Arc::from(cropped)
  };
  let source = ImageSrc::rgba(width, height, pixels);
  cache.borrow_mut().insert(key, source.clone());
  Some(source)
}

#[cfg(test)]
mod tests {
  use std::cell::{Cell, RefCell};
  use std::path::Path;
  use std::rc::Rc;
  use std::sync::Arc;
  use std::time::Duration;

  use nsh_base::TerminalEmulator;
  use nsh_core::prelude::*;
  use nsh_engine::EngineConfig;
  use nsh_testing::Headless;
  use zhimaterm_session::{HoveredLink, PointerShape};
  use zhimaterm_terminal::{TerminalLink, TerminalModel};

  use super::{
    HoverTarget, MouseButton, PointerCell, SnapshotEmulator, TerminalMetrics, accepted_worker_link,
    accepted_worker_report, bind_clipboard_shortcuts, direct_link_at, paste_from_clipboard, pointer_cursor,
    record_pressed, resolve_link_path, resolved_hover_target,
  };
  use crate::state::SessionKind;

  fn emulator(script: &[u8]) -> SnapshotEmulator {
    let mut model = TerminalModel::new(10, 3);
    model.set_scheme(Arc::new(zhimaterm_base::theme::default_theme().scheme));
    model.advance(script);
    SnapshotEmulator::with_hover(
      Rc::new(RefCell::new(Some(model.snapshot()))),
      Rc::new(RefCell::new(None::<HoverTarget>)),
    )
  }

  #[test]
  fn rejected_press_does_not_hang_the_local_button() {
    let pressed = Cell::new(None);
    record_pressed(&pressed, MouseButton::Left, false);
    assert_eq!(pressed.get(), None, "被拒的 press 不能留下本地按下");
    record_pressed(&pressed, MouseButton::Left, true);
    assert_eq!(pressed.get(), Some(MouseButton::Left));
  }

  #[component]
  fn MetricsProbe() -> impl IntoElement {
    let scale = signal(1.0f32);
    let metrics = computed(move || {
      TerminalMetrics::with_scaling(&None, 16.0, nsh_core::platform::FontScaling::new(scale.get(), None))
    });
    view()
      .test_id("metrics-probe")
      .flex_col()
      .child(
        view()
          .test_id("metrics-scale")
          .on_press(move |_: &PressEvent| scale.set(1.5))
          .child(text("放大界面字号")),
      )
      .child(text(move || {
        let metrics = metrics.get();
        format!(
          "display={:.4},{:.4},{:.4},{:.4}",
          metrics.font_size, metrics.line_height, metrics.cell_width, metrics.cell_height
        )
      }))
      .child(text(move || {
        let metrics = metrics.get();
        format!("nsh={:.4},{:.4}", metrics.nsh_font_size, metrics.nsh_line_height)
      }))
  }

  fn probe_text(app: &Headless, prefix: &str) -> String {
    app
      .screen()
      .texts()
      .into_iter()
      .find(|text| text.starts_with(prefix))
      .unwrap_or_else(|| panic!("missing {prefix} probe text"))
      .to_owned()
  }

  /// 界面字号只该缩放 UI 文本，不能把终端网格一起放大；nsh Terminal 会
  /// 再乘一次 `font_scaling`，所以传入 props 的补偿值必须按比例反向。
  #[test]
  fn ui_font_scale_does_not_resize_the_terminal_grid() {
    let mut app =
      Headless::start(EngineConfig::new(nsh_testing::windowed_root::<MetricsProbe>())).expect("headless app starts");
    app.wait_for("text:/display=/").unwrap();
    let before_display = probe_text(&app, "display=");
    let before_nsh = probe_text(&app, "nsh=");

    app.press("id:metrics-scale").unwrap();
    app.wait_for("text:/nsh=10.6667,14.6667/").unwrap();
    let after_display = probe_text(&app, "display=");
    let after_nsh = probe_text(&app, "nsh=");
    assert_eq!(
      after_display, before_display,
      "界面字号放大后终端字号、行高、格宽与格高必须保持设计值"
    );
    let values = |text: &str| -> Vec<f32> {
      text
        .trim_start_matches("nsh=")
        .split(',')
        .map(|value| value.parse().unwrap())
        .collect()
    };
    let before = values(&before_nsh);
    let after = values(&after_nsh);
    assert!(
      (after[0] * 1.5 - before[0]).abs() < 0.001,
      "补偿字号应反向缩放：{before:?} -> {after:?}"
    );
    assert!(
      (after[1] * 1.5 - before[1]).abs() < 0.001,
      "补偿行高应反向缩放：{before:?} -> {after:?}"
    );
  }

  /// 输出 revision 更新快照后 direct 链接可能消失；悬停刷新必须重读当前
  /// 快照并清掉旧 target，不能因为之前有 direct 命中就提前返回。
  #[test]
  fn direct_hover_clears_when_a_new_snapshot_removes_the_link() {
    let mut model = TerminalModel::new(30, 2);
    model.set_scheme(Arc::new(zhimaterm_base::theme::default_theme().scheme));
    model.advance(b"https://example.com");
    let linked = model.snapshot();
    model.advance(b"\r\x1b[2K");
    let cleared = model.snapshot();

    let cell = PointerCell {
      column: 0,
      row: 0,
      side: zhimaterm_base::input::CellSide::Left,
    };
    let kind = SessionKind::Local { number: 1, cwd: None };
    let url = TerminalLink::Url(Arc::from("https://example.com"));
    assert_eq!(direct_link_at(Some(&linked), cell), Some(url.clone()));
    assert_eq!(
      resolved_hover_target(Some(&linked), Some((0, 0)), None, &kind),
      Some(HoverTarget::Direct(url)),
      "旧快照仍应命中 direct 链接"
    );
    assert!(
      direct_link_at(Some(&cleared), cell).is_none(),
      "新 revision 已清除该格链接"
    );
    assert_eq!(
      resolved_hover_target(Some(&cleared), Some((0, 0)), None, &kind),
      None,
      "direct 链接消失后必须清空 hovered，不能保留旧下划线"
    );
  }

  /// 换格后才到的旧回报不能借用新格的悬停态；回报自带的 cell 与当前
  /// hover cell 必须同时命中。
  #[test]
  fn delayed_worker_reply_is_filtered_after_the_pointer_crosses_cells() {
    let link = TerminalLink::Url(Arc::from("https://example.com"));
    let report = HoveredLink {
      cell: (3, 0),
      link: Some(link),
    };
    let current = PointerCell {
      column: 4,
      row: 0,
      side: zhimaterm_base::input::CellSide::Left,
    };
    assert!(
      accepted_worker_report(Some(&report), Some((4, 0)), current).is_none(),
      "旧格的回报不能在换到第 4 列后生效"
    );
    assert!(
      accepted_worker_link(Some(&report), Some((4, 0)), current).is_none(),
      "旧格链接不能被借到新格上打开"
    );
  }

  /// 离场只清当前悬停态；同格重入时最后回报仍可按 cell 命中，供 worker
  /// 去重期间复用记忆值。
  #[test]
  fn leaving_clears_the_hover_and_reentry_restores_the_same_cell_state() {
    let link = TerminalLink::FilePath {
      path: Arc::from("a.txt"),
      line: None,
      column: None,
    };
    let expected = Some(link.clone());
    let report = HoveredLink {
      cell: (3, 0),
      link: Some(link),
    };
    let cell = PointerCell {
      column: 3,
      row: 0,
      side: zhimaterm_base::input::CellSide::Left,
    };
    assert!(
      accepted_worker_report(Some(&report), None, cell).is_none(),
      "离场后当前悬停格为空，不得继续接受回报"
    );
    assert!(
      accepted_worker_link(Some(&report), None, cell).is_none(),
      "离场后不得继续返回旧链接"
    );
    assert!(
      accepted_worker_report(Some(&report), Some((3, 0)), cell).is_some(),
      "回到同格后应重新得到缓存状态"
    );
    assert_eq!(
      accepted_worker_link(Some(&report), Some((3, 0)), cell),
      expected,
      "回到同格后应重新得到缓存链接"
    );
  }

  /// 相对路径只有 worker 知道存在性与目标，没有 token 跨度；下划线按当前
  /// hover cell 所在的快照 run 近似，不能把整行或邻段一起点亮。
  #[test]
  fn worker_hover_underlines_only_the_run_containing_the_reported_cell() {
    let mut model = TerminalModel::new(30, 3);
    model.set_scheme(Arc::new(zhimaterm_base::theme::default_theme().scheme));
    model.advance(b"prefix \x1b[31ma.txt\x1b[0m tail\r\nnext\r\n");
    let snapshot = Rc::new(RefCell::new(Some(model.snapshot())));
    let link = TerminalLink::FilePath {
      path: Arc::from("a.txt"),
      line: None,
      column: None,
    };
    let hovered = Rc::new(RefCell::new(Some(HoverTarget::Worker { cell: (9, 0), link })));
    let emulator = SnapshotEmulator::with_hover(snapshot, hovered);

    let underlined: Vec<String> = emulator
      .line(0)
      .runs
      .iter()
      .filter(|run| run.style.underline)
      .map(|run| run.text.clone())
      .collect();
    assert_eq!(underlined, ["a.txt"], "只给悬停格所在 run 加下划线");
    assert!(
      !emulator.line(1).runs.iter().any(|run| run.style.underline),
      "其他行不受影响"
    );
  }

  /// worker 的快照逐行交给 nsh：文本、行数与光标位置必须与快照一致，
  /// 视图层不重新解析 VT（ADR-072）。
  #[test]
  fn snapshot_lines_are_exposed_to_the_terminal() {
    let emulator = emulator(b"hi\r\n");
    assert_eq!(emulator.line_count(), 3);
    assert_eq!(emulator.line(0).text(), "hi");
    assert_eq!(emulator.line(1).text().trim(), "");
    let cursor = emulator.cursor().expect("the cursor is visible");
    assert_eq!((cursor.col, cursor.row), (0, 1));
  }

  /// nsh 只读 worker 快照里的模式投影；DECCKM/括号粘贴不能在 UI 侧另算。
  #[test]
  fn emulator_modes_follow_the_worker_snapshot() {
    let emulator = emulator(b"\x1b[?1h\x1b[?2004h");
    let modes = emulator.modes();
    assert!(modes.application_cursor);
    assert!(modes.bracketed_paste);
    assert_eq!(modes.mouse_tracking, None);
  }

  fn bracketed_ghostty_model() -> TerminalModel {
    let mut model = TerminalModel::with_backend(zhimaterm_terminal::backend::BackendKind::Ghostty, 20, 4, 100);
    model.advance(b"\x1b[?2004h");
    model
  }

  fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
  }

  #[component]
  fn ClipboardPasteProbe() -> impl IntoElement {
    let paste_count = signal(0usize);
    let paste_bytes = signal(String::new());
    let copy_count = signal(0usize);
    let registered = stored(false);
    if !registered.with(|done| *done) {
      registered.with(|done| *done = true);
      let model = Rc::new(RefCell::new(bracketed_ghostty_model()));
      bind_clipboard_shortcuts(
        move || copy_count.update(|count| *count += 1),
        move || {
          let model = model.clone();
          paste_from_clipboard(move |text| {
            let Some(text) = text else {
              return;
            };
            let bytes = model.borrow_mut().encode_paste(&text);
            paste_count.update(|count| *count += 1);
            paste_bytes.set(hex(&bytes));
          });
        },
      );
    }
    view()
      .test_id("clipboard-paste-probe")
      .size(px(320.0))
      .child(text(move || {
        format!(
          "pastes={} bytes={} copies={}",
          paste_count.get(),
          paste_bytes.get(),
          copy_count.get()
        )
      }))
  }

  /// NSH-22：剪贴板由 nsh 读出，字节只来自一次 worker `encode_paste`；
  /// 同一按键不会再产生第二份 nsh Data。非 macOS 的标准别名
  /// Ctrl+Insert / Shift+Insert 也必须走同一条 worker 路径。
  #[test]
  fn paste_is_encoded_once_by_the_worker() {
    let pasted = "a\n\x1b[2J";
    let expected_model = bracketed_ghostty_model();
    let expected = hex(&expected_model.encode_paste(pasted));
    let shortcuts = crate::terminal_input::clipboard_shortcuts(cfg!(target_os = "macos"));

    let mut app = Headless::start(EngineConfig::new(nsh_testing::windowed_root::<ClipboardPasteProbe>()))
      .expect("headless app starts");
    app.wait_for("id:clipboard-paste-probe").unwrap();
    app.set_clipboard(Some(pasted.to_owned()));

    for (index, stroke) in shortcuts.paste.iter().enumerate() {
      app.press_key(stroke).unwrap();
      app
        .wait_for(&format!("pastes={} bytes={expected} copies=0", index + 1))
        .unwrap();
      assert!(
        !app
          .screen()
          .texts()
          .iter()
          .any(|text| text.contains(&format!("pastes={}", index + 2))),
        "{stroke} must produce exactly one worker encode_paste"
      );
    }
    let pastes = shortcuts.paste.len();

    for (index, stroke) in shortcuts.copy.iter().enumerate() {
      app.press_key(stroke).unwrap();
      app
        .wait_for(&format!("pastes={pastes} bytes={expected} copies={}", index + 1))
        .unwrap();
    }
  }

  #[test]
  fn empty_clipboard_paste_does_not_encode_or_count() {
    let shortcuts = crate::terminal_input::clipboard_shortcuts(cfg!(target_os = "macos"));
    let mut config = EngineConfig::new(nsh_testing::windowed_root::<ClipboardPasteProbe>());
    config.clock = nsh_core::time::Clock::manual(std::time::SystemTime::UNIX_EPOCH);
    let mut app = Headless::start(config).expect("headless app starts");
    app.wait_for("id:clipboard-paste-probe").unwrap();
    app.set_clipboard(Some(String::new()));
    app.press_key(shortcuts.paste[0]).unwrap();
    app.run_for(Duration::from_millis(100)).unwrap();
    assert_eq!(probe_text(&app, "pastes="), "pastes=0 bytes= copies=0");
  }

  #[test]
  fn every_pointer_shape_maps_to_a_nsh_cursor() {
    use nsh_core::Cursor;
    let cases = [
      (PointerShape::Arrow, Cursor::Auto),
      (PointerShape::Text, Cursor::Text),
      (PointerShape::Pointer, Cursor::Pointer),
      (PointerShape::Wait, Cursor::Wait),
      (PointerShape::Progress, Cursor::Progress),
      (PointerShape::Help, Cursor::Help),
      (PointerShape::ContextMenu, Cursor::Auto),
      (PointerShape::Cell, Cursor::Auto),
      (PointerShape::Crosshair, Cursor::Crosshair),
      (PointerShape::VerticalText, Cursor::VerticalText),
      (PointerShape::Alias, Cursor::Auto),
      (PointerShape::Copy, Cursor::Auto),
      (PointerShape::Move, Cursor::Move),
      (PointerShape::NoDrop, Cursor::Auto),
      (PointerShape::NotAllowed, Cursor::NotAllowed),
      (PointerShape::Grab, Cursor::Grab),
      (PointerShape::Grabbing, Cursor::Grabbing),
      (PointerShape::AllScroll, Cursor::Auto),
      (PointerShape::ColResize, Cursor::ColResize),
      (PointerShape::RowResize, Cursor::RowResize),
      (PointerShape::NResize, Cursor::NResize),
      (PointerShape::EResize, Cursor::EResize),
      (PointerShape::SResize, Cursor::SResize),
      (PointerShape::WResize, Cursor::WResize),
      (PointerShape::NEResize, Cursor::NeResize),
      (PointerShape::NWResize, Cursor::NwResize),
      (PointerShape::SEResize, Cursor::SeResize),
      (PointerShape::SWResize, Cursor::SwResize),
      (PointerShape::EWResize, Cursor::EwResize),
      (PointerShape::NSResize, Cursor::NsResize),
      (PointerShape::NESWResize, Cursor::NeswResize),
      (PointerShape::NWSEResize, Cursor::NwseResize),
      (PointerShape::ZoomIn, Cursor::ZoomIn),
      (PointerShape::ZoomOut, Cursor::ZoomOut),
    ];
    for (shape, cursor) in cases {
      assert_eq!(pointer_cursor(shape), cursor, "{shape:?}");
    }
  }

  #[test]
  fn file_links_resolve_relative_paths_against_the_session_cwd() {
    let (cwd, relative, absolute) = if cfg!(windows) {
      (
        Path::new(r"C:\Users\tester\project"),
        r"src\main.rs",
        Path::new(r"C:\Windows\win.ini"),
      )
    } else {
      (
        Path::new("/Users/tester/project"),
        "src/main.rs",
        Path::new("/etc/hosts"),
      )
    };
    assert_eq!(
      resolve_link_path(Some(cwd), relative),
      cwd.join(relative),
      "relative target joins cwd"
    );
    assert_eq!(
      resolve_link_path(Some(cwd), &absolute.to_string_lossy()),
      absolute.to_path_buf(),
      "absolute target stays absolute"
    );
  }

  /// 块元素/制表线只在不带装饰时交给几何层；带下划线/删除线的 run 仍画
  /// 字形，避免几何与装饰线叠两层。
  #[test]
  fn block_runs_use_geometry_only_when_undecorated() {
    let mut model = TerminalModel::new(10, 3);
    model.advance("─\x1b[4m─\x1b[0m\x1b[9m─\x1b[0m".as_bytes());
    let snapshot = model.snapshot();
    let runs = &snapshot.rows[0];
    assert!(runs[0].block);
    assert!(super::block_run_uses_geometry(&runs[0]));
    assert!(
      !runs
        .iter()
        .filter(|run| run.block)
        .skip(1)
        .any(super::block_run_uses_geometry),
      "带下划线/删除线的块 run 不能隐藏字形"
    );
  }
}
