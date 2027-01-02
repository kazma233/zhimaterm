//! 模态层：设置、WSL 管理、快捷键、主题、进程详情与关闭确认。按域拆分的
//! 子模块住在本目录；分发与跨域共享的 helper（遮罩、表单行、键值行）在这里。
//!
//! 模态只读取外壳状态，写动作一律回 [`AppState`]；表单草稿由模态自持
//! （ADR-072）。遮罩与卡片是两个并列层，点卡片不会穿透到遮罩。

use crate::state::{AppState, Modal};
use nsh_core::prelude::*;
use std::rc::Rc;
use zhimaterm_ui::scale::text_body;
use zhimaterm_ui::widgets::{alpha, color, info_hint, section_label};

mod misc;
mod settings;
#[cfg(windows)]
mod wsl;

use misc::{
  confirm_close, confirm_open_file, open_file_failed, process_detail_modal, rename_tab_modal, shortcuts_modal,
  theme_modal,
};
use settings::settings_modal;
#[cfg(windows)]
use wsl::wsl_manager_modal;

#[component]
pub fn ModalLayer() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let open_state = state.clone();
  let modal_state = state.clone();
  when(
    move || !open_state.modal.get().is_none(),
    move || {
      let modal_state = modal_state.clone();
      dynamic(move || modal_dialog(modal_state.clone()))
    },
  )
}

fn modal_dialog(state: Rc<AppState>) -> AnyElement {
  match state.modal.get() {
    Modal::None => view().into_element(),
    Modal::Settings => hosted("settings", state.clone(), settings_modal().into_element()),
    Modal::Theme => hosted("theme", state.clone(), theme_modal(state.clone())),
    Modal::Shortcuts => hosted("shortcuts", state.clone(), shortcuts_modal().into_element()),
    Modal::ProcessDetail(id) => hosted_with(
      "process-detail",
      {
        let state = state.clone();
        move || {
          if state.probe_kill_confirm.get().is_some() {
            state.probe_kill_confirm.set(None);
          } else {
            state.cancel_modal();
          }
        }
      },
      process_detail_modal(state.clone(), id),
    ),
    #[cfg(windows)]
    Modal::WslManager => hosted("wsl-manager", state.clone(), wsl_manager_modal().into_element()),
    Modal::RenameTab(tab) => hosted("rename-tab", state.clone(), rename_tab_modal().tab(tab).into_element()),
    Modal::ConfirmClose { tab, pane } => {
      hosted("confirm-close", state.clone(), confirm_close(state.clone(), tab, pane))
    }
    Modal::ConfirmOpenFile {
      editor,
      path,
      line,
      column,
    } => hosted(
      "confirm-open-file",
      state.clone(),
      confirm_open_file(state.clone(), editor, path, line, column),
    ),
    Modal::OpenFileFailed { message } => hosted(
      "open-file-failed",
      state.clone(),
      open_file_failed(state.clone(), message),
    ),
  }
}

fn hosted(key: &'static str, state: Rc<AppState>, content: AnyElement) -> AnyElement {
  let cancel_state = state.clone();
  hosted_with(key, move || cancel_state.cancel_modal(), content)
}

fn hosted_with(key: &'static str, cancel: impl Fn() + 'static, content: AnyElement) -> AnyElement {
  nsh_base::dialog()
    .key(key)
    // nsh 默认 Slide（自底向上）；桌面端居中式模态用淡入，避免像手机
    // bottom sheet 一样从底部滑上来。
    .animation(nsh_core::ModalAnimation::Fade)
    .auto_focus(true)
    .close_on_escape(true)
    .on_cancel(cancel)
    .child(content)
    .into_element()
}

/// 模态遮罩：指针可关闭，但不是焦点控件，Tab 从卡片内开始。
fn overlay(close: impl Fn() + 'static, card: impl IntoElement) -> AnyElement {
  view()
    .test_id("modal-backdrop")
    .absolute()
    .top_0()
    .bottom_0()
    .left_0()
    .right_0()
    .items_center()
    .justify_center()
    .bg(move || alpha(zhimaterm_ui::theme::tokens().overlay))
    .on_press(close)
    .focusable(false)
    .child(view().on_press(|| {}).focusable(false).child(card))
    .into_element()
}

fn section(label: &'static str) -> impl IntoElement {
  section_label(label)
}

fn field_label(label: &'static str) -> AnyElement {
  text(label)
    .text_size(text_body())
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
    .into_element()
}

/// 标签后的说明按钮与复选框行等通用件统一走 `zhimaterm-ui::widgets`
/// （info_hint / check_row）；说明卡由 nsh HoverCard 承载（ADR-071 修订）。
fn stacked(label: &'static str, control: impl IntoElement) -> AnyElement {
  view()
    .flex_col()
    .gap_1()
    .child(field_label(label))
    .child(control)
    .into_element()
}

fn stacked_hint(label: &'static str, hint: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
  let label_text = text(label)
    .flex_1()
    .min_w(px(0.0))
    .text_size(text_body())
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted));
  view()
    .flex_col()
    .gap_1()
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(label_text)
        .child(info_hint(format!("「{label}」的说明"), hint)),
    )
    .child(control)
    .into_element()
}

fn half(control: impl IntoElement) -> AnyElement {
  view().flex_1().min_w(px(0.0)).child(control).into_element()
}

fn check_row(label: &'static str, value: Signal<bool>) -> AnyElement {
  zhimaterm_ui::widgets::check_row(label, move || value.get(), move || value.update(|on| *on = !*on), None)
}

fn check_row_hint(label: &'static str, value: Signal<bool>, hint: impl Into<SharedString>) -> AnyElement {
  zhimaterm_ui::widgets::check_row(
    label,
    move || value.get(),
    move || value.update(|on| *on = !*on),
    Some(hint.into()),
  )
}
