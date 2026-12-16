//! 调试用界面组件 gallery（ADR-072）：在一个模态里展示按钮、图标、开关与
//! 分段控件的常用状态。只在 debug 构建的「帮助」菜单里露出，用来评审新组件
//! 的 variant/size/状态是否完整，不作为产品入口。

use gpui::prelude::*;
use gpui::{AnyElement, App, Window, div, px};

use zhimaterm_ui::overlay::{ModalView, Species, overlay_close_top};
use zhimaterm_ui::text;
use zhimaterm_ui::theme::tokens;
use zhimaterm_ui::{icon, panel, ui_rems};

pub struct GalleryModal;

impl ModalView for GalleryModal {
  fn species(&self) -> Species {
    Species::Modal
  }

  fn title(&self) -> Option<gpui::SharedString> {
    Some("界面组件（调试）".into())
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = tokens(cx);
    let section = |title: &str| {
      div()
        .flex_none()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(tokens.fg_muted))
        .child(title.to_owned())
    };
    div()
      .w(px(520.))
      .flex()
      .flex_col()
      .gap(px(12.))
      .child(section("按钮"))
      .child(
        div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(panel::primary_button(
            &tokens,
            "gallery-primary",
            "创建",
            Some("⏎"),
            |_, _, _| {},
          ))
          .child(panel::secondary_button(
            &tokens,
            "gallery-secondary",
            "取消",
            None,
            |_, _, _| {},
          ))
          .child(panel::danger_button(
            &tokens,
            "gallery-danger",
            "删除",
            None,
            |_, _, _| {},
          ))
          .child(panel::secondary_button_danger(
            &tokens,
            "gallery-secondary-danger",
            "卸载",
            None,
            |_, _, _| {},
          ))
          .child(panel::row_action(
            &tokens,
            "gallery-row-action",
            "行内动作",
            tokens.accent,
            false,
            |_, _, _| {},
          ))
          .child(panel::row_action(
            &tokens,
            "gallery-row-action-danger",
            "卸载",
            tokens.fg_muted,
            true,
            |_, _, _| {},
          )),
      )
      .child(section("状态标签"))
      .child(
        div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(panel::status_chip(&tokens, "未安装", panel::StatusTone::Neutral))
          .child(panel::status_chip(&tokens, "已安装", panel::StatusTone::Success))
          .child(panel::status_chip(&tokens, "部分安装", panel::StatusTone::Warn))
          .child(panel::status_chip(&tokens, "配置冲突", panel::StatusTone::Danger)),
      )
      .child(section("图标"))
      .child(
        div()
          .flex()
          .items_center()
          .gap(px(10.))
          .child(icon::close(12., tokens.fg_secondary))
          .child(icon::check(12., tokens.success))
          .child(icon::chevron_down(12., tokens.fg_secondary))
          .child(icon::chevron_right(12., tokens.fg_secondary))
          .child(icon::refresh(12., tokens.fg_secondary))
          .child(icon::bell(12., tokens.warn))
          .child(icon::plus(12., tokens.accent))
          .child(icon::link(12., tokens.fg_secondary))
          .child(icon::folder(12., tokens.accent))
          .child(icon::file(12., tokens.fg_secondary))
          .child(icon::minimize(12., tokens.fg_secondary))
          .child(icon::maximize(12., tokens.fg_secondary))
          .child(icon::restore(12., tokens.fg_secondary))
          .child(icon::ellipsis(12., tokens.fg_secondary)),
      )
      .child(section("开关与分段"))
      .child(panel::checkbox(
        &tokens,
        "gallery-checkbox",
        "示例开关",
        "说明文字与控件相邻；整行可点。",
        true,
        |_, _, _| {},
      ))
      .child(panel::segmented(
        &tokens,
        "gallery-segmented",
        &["左", "中", "右"],
        1,
        |_, _, _| {},
      ))
      .child(section("标签页"))
      .child(
        div()
          .flex()
          .items_center()
          .gap(px(4.))
          .child(panel::tab(
            &tokens,
            "gallery-tab-selected",
            "目标",
            true,
            false,
            |_, _, _| {},
          ))
          .child(panel::tab(
            &tokens,
            "gallery-tab-idle",
            "认证",
            false,
            false,
            |_, _, _| {},
          ))
          .child(panel::tab(
            &tokens,
            "gallery-tab-error",
            "高级",
            false,
            true,
            |_, _, _| {},
          )),
      )
      .child(section("菜单项"))
      .child({
        let noop: panel::RowAction = std::rc::Rc::new(|_, _| {});
        div()
          .w(px(260.))
          .flex()
          .flex_col()
          .gap(px(2.))
          .child(panel::menu_item(
            &tokens,
            "gallery-menu-normal",
            "普通菜单项",
            false,
            true,
            false,
            noop.clone(),
          ))
          .child(panel::menu_item(
            &tokens,
            "gallery-menu-danger",
            "删除连接",
            true,
            true,
            false,
            noop.clone(),
          ))
          .child(panel::menu_item(
            &tokens,
            "gallery-menu-highlighted",
            "键盘高亮",
            false,
            true,
            true,
            noop.clone(),
          ))
          .child(panel::menu_item(
            &tokens,
            "gallery-menu-disabled",
            "禁用菜单项",
            false,
            false,
            false,
            noop,
          ))
      })
      .child(section("行卡片按钮"))
      .child({
        let noop: panel::RowAction = std::rc::Rc::new(|_, _| {});
        let row = div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(panel::row_button(
            &tokens,
            "gallery-row-button",
            "行内按钮",
            false,
            true,
            noop.clone(),
          ))
          .child(panel::row_button(
            &tokens,
            "gallery-row-button-danger",
            "危险按钮",
            true,
            true,
            noop.clone(),
          ))
          .child(panel::row_button(
            &tokens,
            "gallery-row-button-disabled",
            "禁用",
            false,
            false,
            noop,
          ));
        div()
          .w_full()
          .px(px(10.))
          .py(px(8.))
          .rounded(px(6.))
          .border_1()
          .border_color(gpui::rgb(tokens.border_subtle))
          .bg(gpui::rgb(tokens.bg_row))
          .child(row)
      })
      .child(section("按钮禁用态"))
      .child(
        div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(panel::primary_button_enabled(
            &tokens,
            "gallery-primary-disabled",
            "主按钮",
            None,
            false,
            |_, _, _| {},
          ))
          .child(panel::secondary_button_enabled(
            &tokens,
            "gallery-secondary-disabled",
            "次按钮",
            None,
            false,
            |_, _, _| {},
          ))
          .child(panel::danger_button_enabled(
            &tokens,
            "gallery-danger-disabled",
            "危险按钮",
            None,
            false,
            |_, _, _| {},
          )),
      )
      .into_any_element()
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = tokens(cx);
    panel::secondary_button(&tokens, "gallery-close", "关闭", None, |_, window, cx| {
      overlay_close_top(window, cx)
    })
    .into_any_element()
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }

  fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
    self
  }
}
