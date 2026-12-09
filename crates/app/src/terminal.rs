//! 终端格视图：nsh Terminal 负责绘制、选择、输入法与按键编码，画面数据来自
//! 会话 worker 的只读快照。
//!
//! 这是 ADR-072 的关键适配：worker 仍是终端状态（网格、回滚、选区、搜索、
//! 查询应答）的唯一所有者；UI 侧实现 [`TerminalEmulator`]，把快照逐行交给
//! nsh 的虚拟列表。nsh 把用户输入编码成字节后经 `Session::write` 原样送回
//! worker，worker 再写入 PTY。这样视图层不重复解析 VT，也不持有终端模式。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nsh_base::{
  Terminal, TerminalApi, TerminalColor, TerminalCursor, TerminalEmulator, TerminalEmulatorFactory, TerminalLine,
  TerminalModes, TerminalRun, TerminalSize, TerminalStyle, terminal,
};
use nsh_core::prelude::*;
use zhimaterm_base::input::{CellSide, GestureModifiers, MouseAction, MouseButton, MouseGesture, WheelDirection};
use zhimaterm_terminal::{TerminalSnapshot, UnderlineKind};

use crate::state::AppState;
use crate::workspace::PaneId;
use zhimaterm_ui::widgets::{color, primary_button, secondary_button};

/// 快照驱动的 emulator：`line()` 按需把 worker 的一行转成 nsh 的样式行。
struct SnapshotEmulator {
  snapshot: Rc<RefCell<Option<TerminalSnapshot>>>,
}

impl SnapshotEmulator {
  fn new(snapshot: Rc<RefCell<Option<TerminalSnapshot>>>) -> Self {
    Self { snapshot }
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
      style.underline = run.underline != UnderlineKind::None;
      style.strikethrough = run.strikethrough;
      style.hidden = run.hidden;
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

/// 一个格的终端组件。
#[derive(Clone, PartialEq, Props)]
pub struct TerminalPaneProps {
  pub entry_id: usize,
  pub tab: usize,
  pub pane: PaneId,
  pub focused: bool,
}

/// 绘制一个会话格。
#[component]
pub fn TerminalPane(props: TerminalPaneProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let entry = state
    .entry_by_id(props.entry_id)
    .expect("the terminal pane names a live session");
  let snapshot = entry.snapshot.clone();
  provide_context(TerminalEmulatorFactory::new(move |_size, _scrollback| {
    Box::new(SnapshotEmulator::new(snapshot.clone()))
  }));

  let term = component_ref::<Terminal>();
  let view_entry = entry.clone();
  effect(move || {
    // worker 的帧没有主动重绘入口：空写入只更新 nsh 的版本信号，让虚拟
    // 列表重新读取本 emulator 的快照。
    view_entry.revision.get();
    if let Some(api) = term.api::<TerminalApi>() {
      api.write(String::new());
    }
  });

  let font_size = state.font_size;
  let font_family = state.font_family;
  let line_height = state.line_height;
  let data_entry = entry.clone();
  let resize_entry = entry.clone();
  let mouse_entry = entry.clone();
  let search_entry = entry.clone();
  let search_state = state.clone();
  let search_effect_state = state.clone();
  let focus_state = state.clone();
  let focus_entry = entry.clone();
  let notice_state = state.clone();
  let notice_entry = entry.clone();
  let focus_term = term;
  let search_input = element_ref();
  let mouse_family = font_family;
  let mouse_size = font_size;
  let wheel_entry = entry.clone();
  let wheel_family = font_family;
  let wheel_size = font_size;
  let wheel_remainder = Rc::new(Cell::new((0.0f32, 0.0f32)));
  let pressed = Rc::new(Cell::new(None::<MouseButton>));
  let tab = props.tab;
  let pane = props.pane;
  let focused = props.focused;
  let multi_pane = state
    .tabs
    .get()
    .into_iter()
    .find(|candidate| candidate.id == tab)
    .is_some_and(|candidate| candidate.tree.borrow().panes().len() > 1);

  // 活动标签/分屏焦点/搜索与模态关闭后把键盘焦点交回终端；首帧 API
  // 可能尚未注册，等下一帧再试。
  effect(move || {
    let _ = focus_state.layout_rev.get();
    let _ = focus_state.active.get();
    let search_open = focus_state.search_open.get();
    let modal_open = !focus_state.modal.get().is_none();
    let is_focused = focus_state.active.get() == Some(tab)
      && focus_state
        .active_tab()
        .is_some_and(|active| active.focused_pane() == pane);
    if is_focused {
      focus_entry.session.focus(!search_open && !modal_open);
    }
    if is_focused && !search_open && !modal_open {
      let term = focus_term;
      spawn(async move {
        for _ in 0..5 {
          next_frame().await;
          if let Some(api) = term.api::<TerminalApi>() {
            api.focus();
            break;
          }
        }
      });
    }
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

  let down_entry = mouse_entry.clone();
  let down_family = mouse_family;
  let down_size = mouse_size;
  let down_pressed = pressed.clone();
  let up_entry = mouse_entry.clone();
  let up_family = mouse_family;
  let up_size = mouse_size;
  let up_pressed = pressed.clone();
  let move_entry = mouse_entry.clone();
  let move_family = mouse_family;
  let move_size = mouse_size;
  let move_pressed = pressed.clone();
  let right_entry = mouse_entry.clone();
  let right_family = mouse_family;
  let right_size = mouse_size;

  view()
    .test_id("terminal-pane")
    .flex_1()
    .min_w(px(0.0))
    .min_h(px(0.0))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_terminal))
    .on_press(move || {
      if !focused {
        state.focus_pane(tab, pane);
      }
    })
    .on_press_down(move |event: &PressEvent| {
      down_pressed.set(Some(MouseButton::Left));
      down_entry.session.mouse(gesture_at(
        &down_family.get(),
        down_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Press {
          button: MouseButton::Left,
          click_count: event.clicks.max(1) as usize,
        },
        gesture_modifiers(event.modifiers),
      ));
    })
    .on_press_up(move |event: &PressEvent| {
      up_pressed.set(None);
      up_entry.session.mouse(gesture_at(
        &up_family.get(),
        up_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Release(MouseButton::Left),
        gesture_modifiers(event.modifiers),
      ));
    })
    .on_context_menu(move |event: &ContextMenuEvent| {
      let modifiers = gesture_modifiers(event.modifiers);
      right_entry.session.mouse(gesture_at(
        &right_family.get(),
        right_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Press {
          button: MouseButton::Right,
          click_count: 1,
        },
        modifiers,
      ));
      right_entry.session.mouse(gesture_at(
        &right_family.get(),
        right_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Release(MouseButton::Right),
        modifiers,
      ));
    })
    .on_mouse_move(move |event: &MouseEvent| {
      let Some(button) = move_pressed.get().or(event.pressed_button.and_then(map_button)) else {
        return;
      };
      move_entry.session.mouse(gesture_at(
        &move_family.get(),
        move_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Motion(Some(button)),
        gesture_modifiers(event.modifiers),
      ));
    })
    .on_wheel(move |event: &WheelEvent| {
      let (cell_width, cell_height) = cell_pixels(&wheel_family.get(), wheel_size.get());
      let (dx, dy) = match event.delta {
        nsh_core::WheelDelta::Lines(p) => (p.x, p.y),
        nsh_core::WheelDelta::Points(p) => (p.x.0 / cell_width.max(1) as f32, p.y.0 / cell_height.max(1) as f32),
      };
      let (mut rest_x, mut rest_y) = wheel_remainder.get();
      rest_x += dx;
      rest_y += dy;
      let lines_x = rest_x.trunc();
      let lines_y = rest_y.trunc();
      rest_x -= lines_x;
      rest_y -= lines_y;
      wheel_remainder.set((rest_x, rest_y));
      if lines_x == 0.0 && lines_y == 0.0 {
        return;
      }
      let modifiers = gesture_modifiers(event.modifiers);
      if lines_y != 0.0 {
        let direction = if lines_y < 0.0 {
          WheelDirection::Up
        } else {
          WheelDirection::Down
        };
        wheel_entry.session.mouse(gesture_at(
          &wheel_family.get(),
          wheel_size.get(),
          event.position.x.0,
          event.position.y.0,
          MouseAction::Wheel(direction, lines_y.abs() as i32),
          modifiers,
        ));
      }
      if lines_x != 0.0 {
        let direction = if lines_x < 0.0 {
          WheelDirection::Left
        } else {
          WheelDirection::Right
        };
        wheel_entry.session.mouse(gesture_at(
          &wheel_family.get(),
          wheel_size.get(),
          event.position.x.0,
          event.position.y.0,
          MouseAction::Wheel(direction, lines_x.abs() as i32),
          modifiers,
        ));
      }
    })
    .child(
      view().flex_1().min_w(px(0.0)).min_h(px(0.0)).p(px(6.0)).child(
        terminal()
          .component_ref(&term)
          .flex_1()
          .scrollback(0u32)
          .font_family(move || font_family.get().map(SharedString::from))
          .font_size(move || px(font_size.get()))
          .line_height(move || px(line_height.get()))
          .cursor_class("bg-foreground/50")
          .on_data(move |data: &SharedString| data_entry.write(data.as_str()))
          .on_resize(move |event: &nsh_base::TerminalEvent| {
            if let nsh_base::TerminalEvent::Resize(cols, rows) = event {
              let (width, height) = cell_pixels(&font_family.get(), font_size.get());
              resize_entry.resize(*cols as usize, *rows as usize, width, height);
            }
          }),
      ),
    )
    .child(dynamic({
      let state = notice_state.clone();
      let entry = notice_entry.clone();
      move || session_notice(&state, &entry, tab, pane)
    }))
    .children((focused && multi_pane).then(|| {
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .border_2()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_focus))
        .into_element()
    }))
    .child(when(
      {
        let state = search_state.clone();
        move || state.search_open.get() && focused
      },
      {
        let state = search_state.clone();
        let entry = search_entry.clone();
        let input = search_input;
        move || crate::shell::search_overlay(&state, &entry, &input)
      },
    ))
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
          .text_size(px(11.0))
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
  let reconnect_state = state.clone();
  let close_state = state.clone();
  let entry_id = entry.id;
  let ssh = matches!(entry.kind, crate::state::SessionKind::Ssh { .. });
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
        .text_size(px(11.0))
        .text_color(move || {
          if over {
            color(zhimaterm_ui::theme::tokens().danger_text)
          } else {
            color(zhimaterm_ui::theme::tokens().fg_secondary)
          }
        }),
    )
    .children((over && ssh).then(|| {
      primary_button("重连", move || {
        if let Err(message) = reconnect_state.reconnect_entry(entry_id) {
          reconnect_state.set_toast(message);
        }
      })
      .into_element()
    }))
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

/// 把格内坐标换算成终端格；6px 是网格外留白。
fn gesture_at(
  family: &Option<String>,
  font_size: f32,
  x: f32,
  y: f32,
  action: MouseAction,
  modifiers: GestureModifiers,
) -> MouseGesture {
  let (cell_width, cell_height) = cell_pixels(family, font_size);
  let cell_width = cell_width.max(1) as f32;
  let cell_height = cell_height.max(1) as f32;
  let x = (x - 6.0).max(0.0) / cell_width;
  let y = (y - 6.0).max(0.0) / cell_height;
  MouseGesture {
    action,
    column: x.floor() as usize,
    row: y.floor() as usize,
    side: if x.fract() < 0.5 {
      CellSide::Left
    } else {
      CellSide::Right
    },
    modifiers,
  }
}

fn cell_pixels(family: &Option<String>, font_size: f32) -> (u16, u16) {
  let family = family.as_deref().unwrap_or("monospace");
  let css = format!("{}px {}", font_size, family);
  let width = measure_text(&css, "0000000000").0 / 10.0;
  (
    width.round().clamp(1.0, u16::MAX as f32) as u16,
    zhimaterm_base::font::line_height(font_size)
      .round()
      .clamp(1.0, u16::MAX as f32) as u16,
  )
}

#[cfg(test)]
mod tests {
  use std::cell::RefCell;
  use std::rc::Rc;
  use std::sync::Arc;

  use nsh_base::TerminalEmulator;
  use zhimaterm_terminal::TerminalModel;

  use super::SnapshotEmulator;

  fn emulator(script: &[u8]) -> SnapshotEmulator {
    let mut model = TerminalModel::new(10, 3);
    model.set_scheme(Arc::new(zhimaterm_base::theme::default_theme().scheme));
    model.advance(script);
    SnapshotEmulator::new(Rc::new(RefCell::new(Some(model.snapshot()))))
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

  /// 输入模式随快照同步：bracketed paste 由 worker 解析，UI 侧只读消费。
  #[test]
  fn input_modes_follow_the_worker_state() {
    let emulator = emulator(b"\x1b[?2004h");
    assert!(emulator.modes().bracketed_paste);
  }
}
