//! 界面图标：统一尺寸、线宽与染色方式。
//!
//! GUI 目标里图标是画出来的，不用字体字符或 emoji：字形随字体变化、与文字
//! 基线对不齐，也不跟随 `text_color`。这里用 16×16 viewBox 的描边 SVG，
//! 渲染成 alpha mask 后按主题 token 染色；键位徽章（`⏎`、`esc`）是快捷键
//! 文本，不属于图标，仍由 `panel::key_badge` 等负责。

use std::time::Duration;

use gpui::prelude::*;
use gpui::{Animation, AnimationExt, Svg, Transformation, div, percentage};

use crate::ui_rems;

const CLOSE: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" xmlns="http://www.w3.org/2000/svg"><path d="M4 4l8 8M12 4l-8 8"/></svg>"#;
const CHECK: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M3.5 8.5l3 3 6-7"/></svg>"#;
const CHEVRON_DOWN: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M4 6l4 4 4-4"/></svg>"#;
const CHEVRON_UP: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M4 10l4-4 4 4"/></svg>"#;
const CHEVRON_RIGHT: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M6 4l4 4-4 4"/></svg>"#;
const ARROW_UP: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M8 13V3M4 7l4-4 4 4"/></svg>"#;
const REFRESH: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M13 8a5 5 0 1 1-1.5-3.5M13 3v3h-3"/></svg>"#;
const SPINNER: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" xmlns="http://www.w3.org/2000/svg"><path d="M8 2.5A5.5 5.5 0 1 1 2.5 8"/></svg>"#;
const BELL: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M8 2a4 4 0 0 0-4 4v3L2.5 11h11L12 9V6a4 4 0 0 0-4-4ZM6.5 13a1.5 1.5 0 0 0 3 0"/></svg>"#;
const MINIMIZE: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" xmlns="http://www.w3.org/2000/svg"><path d="M4 8h8"/></svg>"#;
const MAXIMIZE: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><rect x="3.5" y="3.5" width="9" height="9" rx="1"/></svg>"#;
const RESTORE: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M5.5 5.5h7v7h-7z"/><path d="M3.5 10.5v-7h7"/></svg>"#;
const ELLIPSIS: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="black" xmlns="http://www.w3.org/2000/svg"><circle cx="3.5" cy="8" r="1.2"/><circle cx="8" cy="8" r="1.2"/><circle cx="12.5" cy="8" r="1.2"/></svg>"#;
const PLUS: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" xmlns="http://www.w3.org/2000/svg"><path d="M8 3v10M3 8h10"/></svg>"#;
const LINK: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M6.5 9.5l3-3M5 8L3.5 9.5a2.1 2.1 0 0 0 3 3L8 11M11 8l1.5-1.5a2.1 2.1 0 0 0-3-3L8 5"/></svg>"#;
const FOLDER: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M2.5 12V5.5a1 1 0 0 1 1-1H6l1.5 2h5a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1Z"/></svg>"#;
const FILE: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M4.5 2.5h4l3 3v8h-7Z"/><path d="M8.5 2.5v3h3"/></svg>"#;
/// 通知（对话气泡）：后台会话的通知标记（UX-33），与响铃的铃铛并列。
const MESSAGE: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M2.5 5a1.5 1.5 0 0 1 1.5-1.5h8A1.5 1.5 0 0 1 13.5 5v4a1.5 1.5 0 0 1-1.5 1.5H8.5L5.5 13v-2.5H4A1.5 1.5 0 0 1 2.5 9V5Z"/></svg>"#;

/// 单个图标：尺寸按界面字号缩放，颜色由 `text_color` 决定。
pub fn icon(data: &'static str, size: f32, color: u32) -> Svg {
  gpui::svg()
    .data(data.as_bytes())
    .size(ui_rems(size))
    .text_color(gpui::rgb(color))
}

pub fn close(size: f32, color: u32) -> Svg {
  icon(CLOSE, size, color)
}

pub fn check(size: f32, color: u32) -> Svg {
  icon(CHECK, size, color)
}

pub fn chevron_down(size: f32, color: u32) -> Svg {
  icon(CHEVRON_DOWN, size, color)
}

pub fn chevron_up(size: f32, color: u32) -> Svg {
  icon(CHEVRON_UP, size, color)
}

pub fn chevron_right(size: f32, color: u32) -> Svg {
  icon(CHEVRON_RIGHT, size, color)
}

pub fn arrow_up(size: f32, color: u32) -> Svg {
  icon(ARROW_UP, size, color)
}

pub fn refresh(size: f32, color: u32) -> Svg {
  icon(REFRESH, size, color)
}

/// 加载指示：缺四分之一的圆弧，自带匀速旋转动画，拿到即在转（静态的
/// 缺口圆没有加载语义，动画统一挂在这里，调用方不会漏）。gpui 动画跟随
/// 系统 reduce_motion——开启时静止在第 0 帧且不再调度动画帧。
pub fn spinner(size: f32, color: u32) -> gpui::AnimationElement<Svg> {
  icon(SPINNER, size, color).with_animation(
    "icon-spinner",
    Animation::new(Duration::from_millis(800)).repeat(),
    |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
  )
}

pub fn bell(size: f32, color: u32) -> Svg {
  icon(BELL, size, color)
}

pub fn minimize(size: f32, color: u32) -> Svg {
  icon(MINIMIZE, size, color)
}

pub fn maximize(size: f32, color: u32) -> Svg {
  icon(MAXIMIZE, size, color)
}

pub fn restore(size: f32, color: u32) -> Svg {
  icon(RESTORE, size, color)
}

pub fn ellipsis(size: f32, color: u32) -> Svg {
  icon(ELLIPSIS, size, color)
}

pub fn plus(size: f32, color: u32) -> Svg {
  icon(PLUS, size, color)
}

pub fn link(size: f32, color: u32) -> Svg {
  icon(LINK, size, color)
}

/// 目录（文件夹）：用于列表行首的类型标识，不表示可展开。
pub fn folder(size: f32, color: u32) -> Svg {
  icon(FOLDER, size, color)
}

/// 普通文件（文档）。
pub fn file(size: f32, color: u32) -> Svg {
  icon(FILE, size, color)
}

/// 后台会话的通知标记（UX-33）：会话行的「通知」图标。
pub fn message(size: f32, color: u32) -> Svg {
  icon(MESSAGE, size, color)
}

/// 圆点（选中标记这类不是图标的几何）：颜色、尺寸来自调用方，随界面字号缩放。
pub fn dot(size: f32, color: u32) -> gpui::Div {
  div()
    .flex_none()
    .w(ui_rems(size))
    .h(ui_rems(size))
    .rounded_full()
    .bg(gpui::rgb(color))
}
