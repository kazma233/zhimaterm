//! 右侧运行面板（ADR-080）：本地进程探针的通用空态。
//!
//! 探针是独立实体，由调用方（`TerminalView::render_run_panel`）直接挂载；
//! 不支持或未就绪的会话在这里显示原因——终端仍然可用，不用提示块遮挡。

use gpui::prelude::*;
use gpui::{div, px};

use zhimaterm_ui::text;
use zhimaterm_ui::theme::UiTokens;
use zhimaterm_ui::ui_rems;

/// 运行面板的通用空态（不支持探针的会话、已结束等）。
pub fn empty(tokens: &UiTokens, title: &str, note: &str) -> gpui::Div {
  div()
    .flex_1()
    .h_full()
    .flex()
    .flex_col()
    .items_center()
    .justify_center()
    .gap(px(4.))
    .px(px(16.))
    .child(
      div()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(tokens.fg_muted))
        .child(title.to_owned()),
    )
    .child(
      div()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(tokens.fg_faint))
        .text_center()
        .child(note.to_owned()),
    )
}
