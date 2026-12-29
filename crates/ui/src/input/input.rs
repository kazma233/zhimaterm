//! 文本输入框：单/多行一体，编辑能力全部在 `super::core` 的
//! `TextCore` 与 `TextWidget` 上（选区、剪贴板、撤销重做、多行折行、
//! 中文 IME 组合），本类型只负责构造配置与 gpui 协议接线。
//!
//! 单行与多行的差别只在构造参数：单行与下拉框等高、超宽水平滚动；
//! 多行撑满父容器高度、按视口宽软换行并垂直滚动。

use std::ops::Range;

use gpui::{
  App, Bounds, Context, EntityInputHandler, FocusHandle, Focusable, Font, Pixels, Point, SharedString, UTF16Selection,
  Window, prelude::*,
};

use super::core::{TextCore, TextWidget};

pub struct TextInput {
  core: TextCore,
  /// 输入框字体（表单用终端等宽字体，与终端视觉保持一致）
  font: Font,
  /// 校验错误（业务方经 `set_error` 定义有没有、错什么）：`input::field` 渲染
  /// 时读到就贴在标签右侧
  error: Option<SharedString>,
  /// 无障碍名称：表单的可见标签由 `input::field` 注入；None 时回落占位文案。
  accessible_label: Option<SharedString>,
}

impl TextInput {
  /// 单行输入框：换行折成空格，超宽水平滚动
  pub fn new(cx: &mut Context<Self>, placeholder: impl Into<SharedString>, font: Font) -> Self {
    Self {
      core: TextCore::new(cx.focus_handle(), placeholder, false),
      font,
      error: None,
      accessible_label: None,
    }
  }

  /// 无障碍名称（建造期设置）：表单字段用，避免渲染期再改实体。
  pub fn with_accessible_label(mut self, label: impl Into<SharedString>) -> Self {
    self.accessible_label = Some(label.into());
    self
  }

  /// 无障碍名称（运行期设置）：`input::field` 用可见标签注入。
  pub fn set_accessible_label(&mut self, label: impl Into<SharedString>) {
    self.accessible_label = Some(label.into());
  }

  pub fn text(&self) -> &str {
    &self.core.content
  }

  pub fn focus_handle(&self) -> FocusHandle {
    self.core.focus_handle.clone()
  }

  /// 填入内容（从保存的值载入时用）。光标落在末尾，等于"接着往后写"；
  /// 与用户编辑不同源，撤销历史一并清空。
  pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
    self.core.set_content(text);
    cx.notify();
  }

  /// 清空内容与编辑状态。
  pub fn clear(&mut self, cx: &mut Context<Self>) {
    self.core.set_content("");
    cx.notify();
  }

  /// 校验错误（业务方定义）：有错就由 `input::field` 贴在标签右侧；None 即
  /// 没有错误。业务在校验时机（编辑重算、提交）调用，组件只管状态与渲染。
  pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
    let error = error.map(SharedString::from);
    if self.error != error {
      self.error = error;
      cx.notify();
    }
  }

  /// 当前挂着的校验错误。
  pub fn error(&self) -> Option<&str> {
    self.error.as_deref()
  }

  /// 错误态（框边框变红，区别于 `set_error` 的文案）：搜索条正则无效这类
  /// 即时校验。变化才通知；不变时静默（渲染期同步调用不引发重渲染循环）。
  pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
    if self.core.invalid != invalid {
      self.core.set_invalid(invalid);
      cx.notify();
    }
  }
}

impl TextWidget for TextInput {
  fn core(&self) -> &TextCore {
    &self.core
  }

  fn core_mut(&mut self) -> &mut TextCore {
    &mut self.core
  }

  fn accessible_label(&self) -> Option<SharedString> {
    self.accessible_label.clone()
  }

  fn accessible_description(&self) -> Option<SharedString> {
    self.error.clone()
  }
}

impl Render for TextInput {
  fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    let base = self.render_base(window, cx).font(self.font.clone());
    base.child(super::core::TextElement { entity: cx.entity() })
  }
}

impl Focusable for TextInput {
  fn focus_handle(&self, _: &App) -> FocusHandle {
    self.core.focus_handle.clone()
  }
}

impl EntityInputHandler for TextInput {
  fn text_for_range(
    &mut self,
    range_utf16: Range<usize>,
    actual_range: &mut Option<Range<usize>>,
    _window: &mut Window,
    _cx: &mut Context<Self>,
  ) -> Option<String> {
    self.core.text_for_range(range_utf16, actual_range)
  }

  fn selected_text_range(
    &mut self,
    _ignore_disabled_input: bool,
    _window: &mut Window,
    _cx: &mut Context<Self>,
  ) -> Option<UTF16Selection> {
    self.core.selected_text_range()
  }

  fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
    self.core.marked_text_range()
  }

  fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
    self.core.unmark_text();
  }

  fn replace_text_in_range(
    &mut self,
    range_utf16: Option<Range<usize>>,
    new_text: &str,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    self.core.replace_text_in_range(range_utf16, new_text, window, cx);
    cx.notify();
  }

  fn replace_and_mark_text_in_range(
    &mut self,
    range_utf16: Option<Range<usize>>,
    new_text: &str,
    new_selected_range_utf16: Option<Range<usize>>,
    _window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    self
      .core
      .replace_and_mark_text_in_range(range_utf16, new_text, new_selected_range_utf16);
    cx.notify();
  }

  fn bounds_for_range(
    &mut self,
    range_utf16: Range<usize>,
    bounds: Bounds<Pixels>,
    _window: &mut Window,
    _cx: &mut Context<Self>,
  ) -> Option<Bounds<Pixels>> {
    self.core.bounds_for_range(range_utf16, bounds)
  }

  fn character_index_for_point(
    &mut self,
    position: Point<Pixels>,
    _window: &mut Window,
    _cx: &mut Context<Self>,
  ) -> Option<usize> {
    self.core.character_index_for_point(position)
  }
}

#[cfg(test)]
mod tests {
  use super::TextInput;
  use crate::input::core::TextWidget;
  use gpui::AppContext;

  /// 无障碍名称与校验错误同源：可见标签注入名称，错误注入描述。
  #[gpui::test]
  fn accessible_label_and_error_are_exposed(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let input =
        cx.new(|cx| TextInput::new(cx, "host", crate::font::terminal_font("monospace")).with_accessible_label("主机"));
      input.update(cx, |input, cx| input.set_error(Some("必填".into()), cx));
      let (label, description) = input.read_with(cx, |input, _| {
        (input.accessible_label(), input.accessible_description())
      });
      assert_eq!(label.as_deref(), Some("主机"));
      assert_eq!(description.as_deref(), Some("必填"));
    });
  }
}
