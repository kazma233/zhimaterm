//! 统一样式的 tooltip。
//!
//! 悬停检测、显示延迟与消失逻辑都用 gpui 内置的 [`gpui::StatefulInteractiveElement::tooltip`]，
//! 这里只提供全仓一致的外观（底色、边框、落影走 token）。用法：在可交互元素上
//! `.tooltip(tooltip::tip("文案"))`；说明按钮这类成段的文字用 [`note`]——限宽
//! 换行，配 `.hoverable_tooltip` 让鼠标挪进去读时不会消失。

use gpui::{App, IntoElement, SharedString, Window, div, prelude::*, px};

use crate::text;
use crate::{popover_shadow, ui_rems};

/// 长说明 tooltip 的最大宽（设计单位，随界面字号缩放）：再宽一行字数过多，
/// 读到行尾要回头；再窄几行就折成一大块。
pub const NOTE_MAX_WIDTH: f32 = 260.0;

/// tooltip 的内容视图：只负责外观，无状态。
struct Tip {
  text: SharedString,
  /// 限宽换行的长说明；false 是不折行的单行短文案。
  wrap: bool,
}

impl gpui::Render for Tip {
  fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
    let tokens = crate::theme::tokens(cx);
    let wrap = self.wrap;
    div()
      .px(px(6.))
      .py(px(3.))
      .rounded(px(4.))
      .border_1()
      .border_color(gpui::rgb(tokens.border_default))
      .bg(gpui::rgb(tokens.bg_focus))
      .shadow(popover_shadow(&tokens))
      .text_size(ui_rems(text::META))
      .text_color(gpui::rgb(tokens.fg_secondary))
      // tooltip 盖在界面上方，也是一层表面：不拦鼠标的话，点击会落到被
      // 它遮住的行/按钮上（说明按钮附近尤其明显）。滚轮仍透给页面——
      // tooltip 自身不可滚动，不该把页面滚动也吃掉。
      .block_mouse_except_scroll()
      .debug_selector(move || {
        if wrap {
          "tooltip-note".to_owned()
        } else {
          "tooltip-tip".to_owned()
        }
      })
      .when(wrap, |tip| tip.max_w(ui_rems(NOTE_MAX_WIDTH)))
      .child(self.text.clone())
  }
}

/// 生成挂到 `.tooltip()` 上的构建闭包：文案捕获进去，hover 时才建视图。
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
  build(text.into(), false)
}

/// [`tip`] 的长说明版：限宽自动换行，不随文案长度横向铺开。挂到
/// `.hoverable_tooltip()` 上，长说明读到一半鼠标挪进 tooltip 也不会消失。
pub fn note(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
  build(text.into(), true)
}

fn build(text: SharedString, wrap: bool) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
  move |_window, cx| {
    cx.new(|_| Tip {
      text: text.clone(),
      wrap,
    })
    .into()
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::cell::Cell;
  use std::rc::Rc;

  /// 长说明限宽折行、短文案保持单行：说明按钮的 tooltip 是成段的文字，不限宽
  /// 会横向铺开半个窗口。tooltip 按「内容宽」排布，这里的内容容器不拉伸子项。
  #[gpui::test]
  fn long_notes_wrap_at_the_cap_and_short_tips_stay_on_one_line(cx: &mut gpui::TestAppContext) {
    struct Harness {
      note: SharedString,
      tip: SharedString,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let (build_note, build_tip) = (note(self.note.clone()), tip(self.tip.clone()));
        div()
          .flex()
          .flex_col()
          .items_start()
          .gap(px(8.))
          .p(px(10.))
          .child(build_note(window, cx))
          .child(build_tip(window, cx))
      }
    }

    cx.update(|cx| crate::theme::init(None, cx));
    let window = cx.add_window(|_, _| Harness {
      note:
        "开：重开应用时本地会话续接上次回滚，带「上次会话结束于」分界行；关：立即停止记录并清空目录，新会话也不恢复"
          .into(),
      tip: "刷新".into(),
    });
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
      .unwrap();

    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    let rem_size = cx.update(|window, _| window.rem_size());
    let wrapped = cx.debug_bounds("tooltip-note").expect("长说明 tooltip 要画出来");
    let single = cx.debug_bounds("tooltip-tip").expect("短文案 tooltip 要画出来");
    let cap = ui_rems(NOTE_MAX_WIDTH).to_pixels(rem_size);
    assert!(
      wrapped.size.width <= cap + px(1.),
      "长说明的宽度不得超过上限（实测 {:?}，上限 {:?}）",
      wrapped.size.width,
      cap
    );
    // 行高随字体走，测试环境的字形度量与真机不同：只断言「高过一行」
    assert!(
      wrapped.size.height > single.size.height,
      "长说明要折成多行（实测 {:?}；单行 {:?}）",
      wrapped.size.height,
      single.size.height
    );
    assert!(
      single.size.width < cap,
      "短文案短于上限，不被拉到上限宽（实测 {:?}）",
      single.size.width
    );
  }

  /// 说明 tooltip 是覆盖层，不是装饰：点它自身不能穿透到下面可点的元素。
  /// 说明按钮在按钮上方，tooltip 展开后压住按钮，取 tooltip 中心点击。
  #[gpui::test]
  fn a_hovered_tooltip_blocks_clicks_from_reaching_the_element_under_it(cx: &mut gpui::TestAppContext) {
    struct Harness {
      clicks: Rc<Cell<usize>>,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let tokens = crate::theme::tokens(cx);
        let clicks = self.clicks.clone();
        div()
          .size_full()
          .relative()
          .child(
            div()
              .id("under-tooltip")
              .absolute()
              .left(px(20.))
              .top(px(80.))
              .w(px(320.))
              .h(px(160.))
              .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
          )
          .child(
            crate::panel::info_hint(&tokens, "hover-source", "悬停源", "第一行说明\n第二行说明\n第三行说明")
              .absolute()
              .left(px(24.))
              .top(px(56.)),
          )
      }
    }

    cx.update(|cx| crate::theme::init(None, cx));
    let clicks = Rc::new(Cell::new(0usize));
    let window = cx.add_window(|_, _| Harness { clicks: clicks.clone() });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(gpui::size(px(400.), px(300.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let hint = cx.debug_bounds("hover-source-info").expect("说明按钮已渲染");
    cx.simulate_mouse_move(hint.center(), None, gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let tip = cx.debug_bounds("tooltip-note").expect("悬停出说明");
    assert!(
      tip.center().y >= px(80.),
      "测试布局要让 tooltip 压住下面的按钮（实测中心 {:?}）",
      tip.center()
    );

    cx.simulate_click(tip.center(), gpui::Modifiers::default());
    assert_eq!(clicks.get(), 0, "点 tooltip 不应穿透到下面的按钮");
  }
}
