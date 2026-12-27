//! ghostty 后端的选区辅助（ADR-078，CORE-11–15）：核心 Selection gesture
//! 的调用参数拼装与坐标折算。手势状态机与选区状态都在核心里（核心持有
//! 选区、输出到达时端点自动跟随，CORE-15）。

use super::vt;
use ghostty_vt_sys::bindings as ffi;

use crate::backend::{GridPoint, SelectionRange};

/// 指针下的格引用（CORE-11）：视口坐标 → 核心网格引用；宽字符的尾格归到
/// 前导格，否则选中会从字符中间切开。
pub(super) fn grid_ref_at(terminal: &vt::Terminal, column: usize, row: usize) -> Option<ffi::GridRef> {
  let Ok(column) = u16::try_from(column) else {
    return None;
  };
  let Ok(row) = u32::try_from(row) else {
    return None;
  };
  let mut r = ffi::GridRef::default();
  // SAFETY: 出参在调用期内有效。
  let result = unsafe {
    ffi::ghostty_terminal_grid_ref(
      terminal.raw(),
      vt::point_viewport(column, row),
      std::ptr::from_mut(&mut r),
    )
  };
  if result != ffi::Result::SUCCESS {
    return None;
  }
  // 尾格吸附：先按原列取引用，判定是尾格后改取前一列
  let mut cell = ffi::Cell::default();
  // SAFETY: 引用刚取得，读取在下次终端变更之前有效。
  let ok = unsafe { ffi::ghostty_grid_ref_cell(std::ptr::from_ref(&r), std::ptr::from_mut(&mut cell)) }
    == ffi::Result::SUCCESS;
  if ok && column > 0 && vt::cell_wide(cell) == Ok(ffi::CellWide::SPACER_TAIL) {
    let mut snapped = ffi::GridRef::default();
    // SAFETY: 出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_terminal_grid_ref(
        terminal.raw(),
        vt::point_viewport(column - 1, row),
        std::ptr::from_mut(&mut snapped),
      )
    };
    if result == ffi::Result::SUCCESS {
      return Some(snapped);
    }
  }
  Some(r)
}

/// 拖拽几何（CORE-12 边缘自动滚动的判定输入）。
pub(super) fn geometry(
  columns: usize,
  screen_rows: usize,
  cell_width: u16,
  cell_height: u16,
) -> ffi::SelectionGestureGeometry {
  ffi::SelectionGestureGeometry {
    columns: columns.max(1) as u32,
    cell_width: u32::from(cell_width).max(1),
    padding_left: 0,
    screen_height: (u32::from(cell_height) * screen_rows.max(1) as u32).max(1),
  }
}

/// 指针在拖拽中离视口上下边缘的自动滚动请求（None = 不滚；Some(true) =
/// 向上）。手势离边时只报告方向，滚动本体与续拖的 tick 由本仓执行。
pub(super) fn autoscroll(terminal: &vt::Terminal, gesture: &vt::SelectionGesture) -> Option<bool> {
  let mut direction = ffi::SelectionGestureAutoscroll::NONE;
  // SAFETY: 出参在调用期内有效。
  let result = unsafe {
    ffi::ghostty_selection_gesture_get(
      gesture.handle(),
      terminal.raw(),
      ffi::SelectionGestureData::AUTOSCROLL,
      std::ptr::from_mut(&mut direction).cast(),
    )
  };
  if result != ffi::Result::SUCCESS {
    return None;
  }
  match direction {
    ffi::SelectionGestureAutoscroll::UP => Some(true),
    ffi::SelectionGestureAutoscroll::DOWN => Some(false),
    _ => None,
  }
}

/// 边缘续拖的 AUTOSCROLL_TICK 的入参（库要求视口坐标 + 几何 + 指针
/// 像素，打成一组避免九参签名）。
pub(super) struct AutoscrollTick<'a> {
  pub up: bool,
  pub position: ffi::SurfacePosition,
  pub pointer_column: u16,
  pub pointer_row: u16,
  pub geometry: &'a ffi::SelectionGestureGeometry,
  pub rectangle: bool,
}

/// 边缘续拖的 AUTOSCROLL_TICK：先按方向滚一行视口，再让手势在滚动后的
/// 视口坐标续上选区（库语义：一个 tick 恰好滚一行并重算选区）。
pub(super) fn autoscroll_tick(
  terminal: &mut vt::Terminal,
  gesture: &mut vt::SelectionGesture,
  tick_event: *mut ffi::SelectionGestureEventImpl,
  tick: AutoscrollTick<'_>,
) -> Option<ffi::Selection> {
  let AutoscrollTick {
    up,
    position,
    pointer_column,
    pointer_row,
    geometry,
    rectangle,
  } = tick;
  // 滚一行：向上 = 视口上移一格（历史方向）
  terminal.scroll_viewport(vt::ScrollViewport::Delta(if up { -1 } else { 1 }));
  let viewport = ffi::PointCoordinate {
    x: pointer_column,
    y: u32::from(pointer_row),
  };
  // SAFETY: 选项值与句柄在调用期内有效。
  unsafe {
    ffi::ghostty_selection_gesture_event_set(
      tick_event,
      ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_VIEWPORT,
      std::ptr::from_ref(&viewport).cast(),
    );
    ffi::ghostty_selection_gesture_event_set(
      tick_event,
      ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION,
      std::ptr::from_ref(&position).cast(),
    );
    ffi::ghostty_selection_gesture_event_set(
      tick_event,
      ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY,
      std::ptr::from_ref(&geometry).cast(),
    );
    ffi::ghostty_selection_gesture_event_set(
      tick_event,
      ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_RECTANGLE,
      std::ptr::from_ref(&rectangle).cast(),
    );
  }
  let mut selection = ffi::Selection::default();
  // SAFETY: 手势/终端/事件句柄与出参在调用期内有效。
  let result = unsafe {
    ffi::ghostty_selection_gesture_event(
      gesture.handle(),
      terminal.raw(),
      tick_event,
      std::ptr::from_mut(&mut selection),
    )
  };
  (result == ffi::Result::SUCCESS).then_some(selection)
}

/// 核心选区 → 本仓选区范围（快照 `selected` 标记消费）：端点换算成
/// 「以最新输出为锚」的行号。核心持有选区并随输出跟踪端点，这里读的
/// 永远是当前快照。
pub(super) fn grid_range(terminal: &vt::Terminal) -> Option<SelectionRange> {
  let selection = terminal.selection().ok()?;
  let ordered = terminal.selection_ordered(&selection).ok()?;
  let start = anchored_point(terminal, &ordered.start)?;
  let end = anchored_point(terminal, &ordered.end)?;
  Some(SelectionRange {
    start: GridPoint::new(start.0, start.1),
    end: GridPoint::new(end.0, end.1),
    is_block: ordered.rectangle,
  })
}

/// 核心选区（或命中）→ 本仓的行 + 列区间：start 端按排序语义是左上端。
pub(super) fn match_of(terminal: &vt::Terminal, selection: &ffi::Selection) -> Option<(i32, usize, usize)> {
  let ordered = terminal.selection_ordered(selection).ok()?;
  let start = anchored_point(terminal, &ordered.start)?;
  let end = anchored_point(terminal, &ordered.end)?;
  Some((start.0, start.1, end.1))
}

/// 网格引用 → 「以最新输出为锚」的 (行, 列)：活动区行号即活动区 y；
/// 历史行从滚动区顶部折算成负数。寻址基是核心实际保留行数，不是
/// 钳制后的上报值。
pub(super) fn anchored_point(terminal: &vt::Terminal, reference: &ffi::GridRef) -> Option<(i32, usize)> {
  // 活动区行：行号即活动区 y；历史行：从滚动区顶部折算成负数
  if let Some(active) = terminal.point_from_ref(reference, ffi::PointTag::ACTIVE) {
    return Some((active.y as i32, active.x as usize));
  }
  let scrollback = terminal.scrollback_rows().unwrap_or(0) as i32;
  let history = terminal.point_from_ref(reference, ffi::PointTag::HISTORY)?;
  Some((history.y as i32 - scrollback, history.x as usize))
}
