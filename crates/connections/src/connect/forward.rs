//! 本地转发规则（ADR-011/076）：连接表单侧的编辑动作与规则行渲染。草稿本体
//! 在 [`crate::forward_draft`]；这里只保留连接表单自己的容器逻辑。

use gpui::prelude::*;
use gpui::{App, Context, Entity, Font, div, px};

use zhimaterm_session::ForwardRule;
use zhimaterm_ui::{icon, panel, text, ui_rems};

use crate::forward_draft::ForwardRuleDraft;

use super::{ConnectForm, Field, FormError};

/// 转发规则草稿的编辑动作：新增、删除、切换监听地址。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ForwardEdit {
  /// 新增一条空草稿
  Add,
  /// 删除第几条草稿
  Remove(usize),
  /// 切换第几条草稿的监听地址（127.0.0.1 ↔ 0.0.0.0）
  ToggleBind(usize),
}

/// 表单里的转发规则草稿 → 会话用的规则列表（草稿不完整时报错，落在那条规则上）。
pub(super) fn form_forwards(form: &ConnectForm, cx: &App) -> Result<Vec<ForwardRule>, FormError> {
  form
    .forwards
    .iter()
    .enumerate()
    .map(|(index, draft)| {
      draft
        .rule(index as zhimaterm_session::ForwardId, cx)
        .map_err(|message| FormError::at(Field::Forward(index), message))
    })
    .collect()
}

impl ConnectForm {
  /// 编辑一条转发规则草稿（见 [`ForwardEdit`]）。
  pub fn edit_forward(&mut self, edit: ForwardEdit, cx: &mut Context<Self>) {
    match edit {
      ForwardEdit::Add => {
        let font = self.font.clone();
        let draft = Self::forward_draft(&font, false, "", "", "", cx);
        self.forwards.push(draft);
      }
      ForwardEdit::Remove(index) => {
        if index < self.forwards.len() {
          self.forwards.remove(index);
        }
      }
      ForwardEdit::ToggleBind(index) => {
        if let Some(draft) = self.forwards.get_mut(index) {
          draft.all_interfaces = !draft.all_interfaces;
        }
      }
    }
    cx.notify();
  }

  /// 建一条转发规则草稿：预填当前值，占位文案就是这一格的标签。
  /// 关联函数避免借用冲突：调用点正持有 `self.forwards` 的可变借用。
  pub(super) fn forward_draft(
    font: &Font,
    all_interfaces: bool,
    listen: &str,
    target_host: &str,
    target_port: &str,
    cx: &mut Context<Self>,
  ) -> ForwardRuleDraft {
    let draft = ForwardRuleDraft::new(
      font,
      all_interfaces,
      ("端口", listen),
      ("目标主机", target_host),
      ("端口", target_port),
      cx,
    );
    // 三个输入框任一编辑都重算这条规则的错误；只记实体 id 不持引用，
    // 规则删掉后监听随之失效
    for input in [&draft.listen_port, &draft.target_host, &draft.target_port] {
      let id = input.entity_id();
      cx.observe(input, move |this, _, cx| this.revalidate_forward(id, cx))
        .detach();
    }
    draft
  }

  /// 编辑了某条转发草稿的输入框：重跑那条规则的校验，错误画在规则盒子里。
  /// 按实体 id 找回下标，增删规则后不漂移。
  fn revalidate_forward(&mut self, id: gpui::EntityId, cx: &mut Context<Self>) {
    let Some(index) = self.forwards.iter().position(|draft| draft.has_input(id)) else {
      return;
    };
    let draft = &mut self.forwards[index];
    draft.error = if draft.pristine(cx) {
      None
    } else {
      draft.rule(index as zhimaterm_session::ForwardId, cx).err()
    };
    cx.notify();
  }
}

/// 一条本地转发规则的编辑行：两行"句子"式布局——上行说清在哪里监听，下行说清转发到哪里。
/// 前缀列固定宽度，两行控件起点对齐；规则行没有标签可贴，校验错误画在
/// 盒子里的最后一行。
pub(super) fn forward_rule_row(
  tokens: &zhimaterm_ui::theme::UiTokens,
  index: usize,
  draft: &ForwardRuleDraft,
  form: &Entity<ConnectForm>,
) -> gpui::Div {
  let prefix = |text: &'static str| {
    div()
      .w(px(52.))
      .flex_none()
      .text_size(ui_rems(text::CAPTION))
      .text_color(gpui::rgb(tokens.fg_muted))
      .child(text)
  };

  let listen_line = div()
    .flex()
    .items_center()
    .gap(px(6.))
    .child(prefix("监听"))
    .child(panel::checkbox(
      tokens,
      ("forward-bind", index),
      "对外网开放",
      "",
      draft.all_interfaces,
      {
        let form = form.clone();
        move |_, _, cx| {
          form.update(cx, |form, cx| form.edit_forward(ForwardEdit::ToggleBind(index), cx));
        }
      },
    ))
    .child(div().w(px(76.)).child(draft.listen_port.clone()))
    .child(
      panel::clickable_named(tokens, ("remove-forward", index), "删除转发规则", {
        let form = form.clone();
        move |_, _, cx| {
          form.update(cx, |form, cx| form.edit_forward(ForwardEdit::Remove(index), cx));
        }
      })
      .ml_auto()
      .px(px(4.))
      .child(icon::close(10., tokens.fg_muted)),
    );

  let target_line = div()
    .flex()
    .items_center()
    .gap(px(6.))
    .child(prefix("转发到"))
    .child(div().flex_1().min_w(px(80.)).child(draft.target_host.clone()))
    .child(div().w(px(76.)).child(draft.target_port.clone()));
  div()
    .flex()
    .flex_col()
    .gap(px(6.))
    .p(px(8.))
    .rounded(px(6.))
    .border_1()
    .border_color(gpui::rgb(tokens.border_divider))
    .child(listen_line)
    .child(target_line)
    .children(draft.error.as_deref().map(|error| panel::error_line(tokens, error)))
}
