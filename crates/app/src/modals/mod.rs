//! 模态层：设置、SSH 连接、WSL 管理、SFTP 模态、快捷键、主题、信任/密码、
//! 操作记录、转发表单与关闭确认。按域拆分的子模块住在本目录；分发与
//! 跨域共享的 helper（遮罩、表单行、键值行）在这里。
//!
//! 模态只读取外壳状态，写动作一律回 [`AppState`]；表单草稿由模态自持
//! （ADR-072）。遮罩与卡片是两个并列层，点卡片不会穿透到遮罩。

use crate::state::{AppState, Modal};
use nsh_core::prelude::*;
use std::rc::Rc;
use zhimaterm_ui::scale::ui_text;
use zhimaterm_ui::widgets::{color, info_hint, section_label};

mod connect;
mod forward;
mod misc;
mod settings;
mod sftp;
#[cfg(windows)]
mod wsl;

use connect::{connect_modal, password_modal, trust_modal};
use forward::forward_form_modal;
use misc::{confirm_close, history_modal, process_detail_modal, rename_tab_modal, shortcuts_modal, theme_modal};
use settings::settings_modal;
use sftp::{sftp_delete_modal, sftp_mkdir_modal, sftp_rename_modal, sftp_transfer_modal};
#[cfg(windows)]
use wsl::wsl_manager_modal;

#[component]
pub fn ModalLayer() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  dynamic(move || match state.modal.get() {
    Modal::None => view().into_element(),
    Modal::Settings => settings_modal().into_element(),
    Modal::Connect => connect_modal().into_element(),
    Modal::Theme => theme_modal(state.clone()),
    Modal::Shortcuts => shortcuts_modal().into_element(),
    Modal::History(id) => history_modal(state.clone(), id),
    Modal::Trust(id) => trust_modal(state.clone(), id),
    Modal::Password(id) => password_modal(state.clone(), id),
    Modal::ProcessDetail(id) => process_detail_modal(state.clone(), id),
    #[cfg(windows)]
    Modal::WslManager => wsl_manager_modal().into_element(),
    Modal::ForwardForm(entry) => forward_form_modal().entry(entry).into_element(),
    Modal::RenameTab(tab) => rename_tab_modal().tab(tab).into_element(),
    Modal::SftpRename { entry, row } => sftp_rename_modal(state.clone(), entry, row),
    Modal::SftpMkdir { entry } => sftp_mkdir_modal(state.clone(), entry),
    Modal::SftpDelete { entry, row } => sftp_delete_modal(state.clone(), entry, row),
    Modal::SftpTransfer { entry } => {
      // 队列变化要重建模态：确认一个后队首换成下一条，模态本身不变。
      let _ = state.sftp_view(entry).transfers.get();
      sftp_transfer_modal(state.clone(), entry)
    }
    Modal::ConfirmClose { tab, pane } => confirm_close(state.clone(), tab, pane),
  })
}

/// 模态遮罩：ui 的 backdrop（遮罩 + 居中卡片），点遮罩关闭。
fn overlay(close: impl Fn() + 'static, card: impl IntoElement) -> AnyElement {
  zhimaterm_ui::widgets::backdrop(close, card).into_element()
}

fn section(label: &'static str) -> impl IntoElement {
  section_label(label)
}

fn field_label(label: &'static str) -> AnyElement {
  text(label)
    .text_size(ui_text(10.0))
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
    .into_element()
}

/// 标签后的说明按钮与复选框行等通用件统一走 `zhimaterm-ui::widgets`
/// （info_hint / check_row）；说明卡外观与 GPUI 基线一致（ADR-071 修订）。
fn stacked(label: &'static str, control: impl IntoElement) -> AnyElement {
  view()
    .flex_col()
    .gap(px(4.0))
    .child(field_label(label))
    .child(control)
    .into_element()
}

fn stacked_hint(label: &'static str, hint: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
  view()
    .flex_col()
    .gap(px(4.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(field_label(label))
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
