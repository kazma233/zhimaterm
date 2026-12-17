//! 单行控件的尺寸束（ADR-074）。
//!
//! 一档尺寸是一个整体：高度、内边距、行高、字号、图标、间距、圆角由同一个
//! [`ControlSize`] 值同时给定，组件与视图不再各自挑数——「一个 size 把
//! height/padding/text/icon/gap/radius 定在一起，不逐个设置」。三档面向
//! 带指针的桌面密度（同 JetBrains IntUI 的 regular / slim 与 Fluent 的
//! small/medium 谱系，取紧凑端），默认档 `SM` 即产品出厂密度。
//!
//! 字号不随档位放大：[`SM`](SM) 与 [`MD`](MD) 共用正文档、[`XS`](XS) 用
//! 次要档——密度是间距/高度/行高的事，字号与命中区下限不进密度（字号由
//! 界面字号设置整体缩放，是另一根正交的轴）。
//!
//! 等高契约由束定义承担：带 1px 边框的控件自然高度
//! `= line_height + 2 × pad_y + 2 × border = height`（束自洽测试守护）；
//! 需要显式等高的单行控件（输入框、下拉触发器）用 [`StyledControlSize::control_height`]。

use gpui::prelude::*;

use crate::{radius, text, ui_rems};

/// 单行控件的一档尺寸。字段是设计 px，渲染统一经 [`ui_rems`] 随根字号缩放。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlSize {
  /// 含边框的设计总高。自洽：`line_height + 2·pad_y + 2·border`。
  pub height: f32,
  /// 横向内边距。
  pub pad_x: f32,
  /// 纵向内边距。
  pub pad_y: f32,
  /// 文字行高。
  pub line_height: f32,
  /// 文字字号（语义档位值，见 `text` 模块）。
  pub text: f32,
  /// 行内图标边长（比文字行框小一档）。
  pub icon: f32,
  /// 控件内部部件（图标↔文字）间距。
  pub gap: f32,
  /// 圆角（语义档位值，见 `radius` 模块）。
  pub radius: f32,
}

/// 极紧档：行内动作、行按钮、密集列表里的小钮。命中区由所在行兜底，
/// 独立的工具条按钮不用这一档（20px 低于 24px 最低命中区）。
pub const XS: ControlSize = ControlSize {
  height: 20.0,
  pad_x: 4.0,
  pad_y: 2.0,
  line_height: 14.0,
  text: text::META,
  icon: 10.0,
  gap: 4.0,
  radius: radius::BADGE,
};

/// 默认档（产品出厂密度）：按钮、输入框、下拉触发器、菜单动作。
pub const SM: ControlSize = ControlSize {
  height: 24.0,
  pad_x: 6.0,
  pad_y: 3.0,
  line_height: 16.0,
  text: text::BODY,
  icon: 12.0,
  gap: 4.0,
  radius: radius::CONTROL,
};

/// 宽松档：主表单与大空间里的显眼动作。留白加厚，字号不变。
pub const MD: ControlSize = ControlSize {
  height: 28.0,
  pad_x: 8.0,
  pad_y: 5.0,
  line_height: 16.0,
  text: text::BODY,
  icon: 14.0,
  gap: 6.0,
  radius: radius::CONTROL,
};

/// 把一档尺寸应用到盒子：内边距、行高、字号与圆角一起换算。
/// 高度由内容自然达成（带 1px 边框的控件恰好等于 `height`）；
/// 需要严格等高再叠 [`StyledControlSize::control_height`]。
pub trait StyledControlSize {
  fn control_size(self, size: ControlSize) -> Self;
  /// 显式声明总高：同排并立的单行控件（输入框、下拉触发器）用同一档时
  /// 必然等高，不依赖行框细节。
  fn control_height(self, size: ControlSize) -> Self;
}

impl StyledControlSize for gpui::Div {
  fn control_size(self, size: ControlSize) -> Self {
    self
      .px(ui_rems(size.pad_x))
      .py(ui_rems(size.pad_y))
      .line_height(ui_rems(size.line_height))
      .text_size(ui_rems(size.text))
      .rounded(ui_rems(size.radius))
  }

  fn control_height(self, size: ControlSize) -> Self {
    self.h(ui_rems(size.height))
  }
}

impl StyledControlSize for gpui::Stateful<gpui::Div> {
  fn control_size(self, size: ControlSize) -> Self {
    self
      .px(ui_rems(size.pad_x))
      .py(ui_rems(size.pad_y))
      .line_height(ui_rems(size.line_height))
      .text_size(ui_rems(size.text))
      .rounded(ui_rems(size.radius))
  }

  fn control_height(self, size: ControlSize) -> Self {
    self.h(ui_rems(size.height))
  }
}

#[cfg(test)]
mod tests {
  use super::{MD, SM, StyledControlSize, XS};
  use crate::{radius, ui_rems};
  use gpui::div;

  /// 束自洽：带 1px 边框的控件自然高度必须等于 height——三档高度不是
  /// 孤立数字，是「行框 + 2×纵向内边距 + 2×边框」的公式的输出
  /// （与 Primer 的 paddingBlock 成文公式同构）。改任何一档都要先对齐公式。
  #[test]
  fn heights_follow_the_line_box_formula() {
    for size in [XS, SM, MD] {
      let natural = size.line_height + 2. * size.pad_y + 2.;
      assert_eq!(
        natural, size.height,
        "高度与行框公式失配：line_height {} + 2×pad_y {} + 2 边框 != height {}",
        size.line_height, size.pad_y, size.height
      );
    }
  }

  /// 字号与圆角引用语义档位，不另写数值：text/radius 档位调整时束自动跟随，
  /// 不会出现束里藏着一份分叉的副本。
  #[test]
  fn tiers_reference_the_shared_scales() {
    assert_eq!(XS.text, crate::text::META);
    assert_eq!(SM.text, crate::text::BODY);
    assert_eq!(MD.text, crate::text::BODY);
    assert_eq!(XS.radius, radius::BADGE);
    assert_eq!(SM.radius, radius::CONTROL);
    assert_eq!(MD.radius, radius::CONTROL);
  }

  /// 档位严格递增且每档图标比文字行框小一档：图标与文字在束的缩放体系里
  /// 保持一致的比例关系。
  #[test]
  fn tiers_are_ascending_with_smaller_icons() {
    assert_eq!((XS.height, SM.height, MD.height), (20.0, 24.0, 28.0));
    assert_eq!((XS.pad_x, SM.pad_x, MD.pad_x), (4.0, 6.0, 8.0));
    for size in [XS, SM, MD] {
      assert!(size.icon < size.line_height, "图标必须比文字行框小一档");
      assert_eq!(ui_rems(size.height).0, size.height / 12.0);
    }
  }

  /// 正文档下的盒子占位（评审基准）：编译期数值经 ui_rems 后的像素期望，
  /// 束字段被误改时这里最先报警。
  #[test]
  fn default_tier_matches_the_reviewed_geometry() {
    assert_eq!(SM.height, 24.0);
    assert_eq!(SM.pad_x, 6.0);
    assert_eq!(SM.pad_y, 3.0);
    assert_eq!(SM.line_height, 16.0);
    assert_eq!(SM.icon, 12.0);
    assert_eq!(SM.gap, 4.0);
    assert_eq!(MD.height, 28.0);
    assert_eq!(XS.height, 20.0);
    // div() 链与 trait 存活检查（两个入口方法都能链到 Div 上）
    let _ = div().control_size(SM);
    let _ = div().control_height(SM);
  }
}
