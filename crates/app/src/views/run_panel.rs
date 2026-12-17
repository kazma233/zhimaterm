//! 左侧栏「运行」段：SSH 的资源监控与本地进程探针共用一个位置。
//!
//! SSH 的指标在这里按竖向排列（窄侧栏比横向状态条好读）；本地探针是独立
//! 实体，由调用方直接挂载。监控通道失败时这里只说明原因——终端仍然可用，
//! 不用提示块遮挡。

use std::collections::VecDeque;

use gpui::prelude::*;
use gpui::{div, px};

use zhimaterm_session::{LangStatus, MonitorSample};
use zhimaterm_ui::text;
use zhimaterm_ui::theme::UiTokens;
use zhimaterm_ui::{human_bytes, human_rate, panel, space, ui_rems};

/// 迷你图槽位数：2 秒一拍 × 30 拍 = 最近 1 分钟。历史容量与它同源。
pub const SPARKLINE_SLOTS: usize = 30;

/// 运行页要展示的转发摘要；规则详情仍在原浮层里。
#[derive(Clone, Copy, Default)]
pub struct ForwardSummary {
  pub total: usize,
  pub failed: usize,
  pub agent: bool,
  pub agent_failed: bool,
}

/// SSH 已连接：资源指标竖向排列。参数按数据来源逐项列出，便于与视图状态
/// 对照；超过 clippy 默认阈值，按本仓库既有取舍放行。
#[allow(clippy::too_many_arguments)]
pub fn render_monitor(
  tokens: &UiTokens,
  source: &str,
  sample: &MonitorSample,
  cpu_history: &VecDeque<f32>,
  mem_history: &VecDeque<f32>,
  lang: Option<&LangStatus>,
  forward: ForwardSummary,
  on_forward: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
  let mut body = div()
    .id("run-panel")
    .flex_1()
    .min_h(px(0.))
    .overflow_y_scroll()
    .p(ui_rems(space::MD))
    .flex()
    .flex_col()
    .gap(ui_rems(space::MD));

  body = body.child(
    div()
      .flex()
      .items_center()
      .gap(ui_rems(space::SM))
      .child(
        div()
          .flex_none()
          .w(px(6.))
          .h(px(6.))
          .rounded(px(3.))
          .bg(gpui::rgb(tokens.accent)),
      )
      .child(
        div()
          .flex_1()
          .min_w(px(0.))
          .text_ellipsis()
          .text_size(ui_rems(text::META))
          .text_color(gpui::rgb(tokens.fg_secondary))
          .child(source.to_owned()),
      ),
  );

  body = body
    .child(percent_block(
      tokens,
      "CPU",
      Some(sample.cpu_percent),
      None,
      cpu_history,
    ))
    .child(percent_block(
      tokens,
      "MEM",
      sample.mem_percent(),
      sample
        .mem
        .map(|(used, total)| format!("{}/{}", human_bytes(used), human_bytes(total))),
      mem_history,
    ))
    .child(usage_row(tokens, "DISK", sample.disk))
    .child(rate_row(tokens, sample.rx_bytes_per_sec, sample.tx_bytes_per_sec));

  if let Some(lang) = lang {
    body = body.child(
      div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(label(tokens, "LANG"))
        .child(
          div()
            .flex_1()
            .min_w(px(0.))
            .text_ellipsis()
            .text_size(ui_rems(text::META))
            .text_color(gpui::rgb(if lang.applied {
              tokens.accent
            } else {
              tokens.danger_text
            }))
            .child(lang.lang.clone()),
        ),
    );
  }

  if forward.total > 0 || forward.agent {
    let failed = forward.failed + usize::from(forward.agent_failed);
    body = body.child(
      div()
        .pt(px(8.))
        .border_t_1()
        .border_color(gpui::rgb(tokens.border_subtle))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
          div()
            .flex_1()
            .min_w(px(0.))
            .text_size(ui_rems(text::META))
            .text_color(gpui::rgb(if failed > 0 {
              tokens.danger_text
            } else {
              tokens.fg_muted
            }))
            .child(if forward.agent && forward.total == 0 {
              if forward.agent_failed {
                "agent 转发失败".to_owned()
              } else {
                "agent 转发".to_owned()
              }
            } else if failed > 0 {
              format!("转发 {} 条 · 失败 {failed}", forward.total)
            } else {
              format!("转发 {} 条", forward.total)
            }),
        )
        .child(panel::secondary_button(tokens, "run-forward", "打开", None, on_forward)),
    );
  }

  body.into_any_element()
}

/// SSH 监控通道不可用：终端仍然可用，只在这里说明原因。
pub fn unavailable(tokens: &UiTokens, reason: &str) -> gpui::Stateful<gpui::Div> {
  div()
    .id("run-panel")
    .flex_1()
    .min_h(px(0.))
    .overflow_y_scroll()
    .p(px(10.))
    .flex()
    .flex_col()
    .gap(px(6.))
    .child(
      div()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(tokens.warn))
        .child("远端监控不可用"),
    )
    .child(
      div()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(tokens.fg_muted))
        .child(reason.to_owned()),
    )
}

/// 运行段的通用空态（连接中、已结束、WSL 等）。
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

fn label(tokens: &UiTokens, text: &str) -> gpui::Div {
  div()
    .flex_none()
    // 宽度随界面字号缩放，且标签永不断行：MEM/DISK 这类三四个字母在
    // 大字号下不能折成 ME/M。
    .w(ui_rems(34.))
    .whitespace_nowrap()
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(tokens.fg_muted))
    .child(text.to_owned())
}

/// 一项占用率：数值一行，曲线另起一行通栏。曲线不再和数值抢横向空间，
/// 大字号下用量文本也能完整显示。
fn percent_block(
  tokens: &UiTokens,
  name: &str,
  percent: Option<f32>,
  usage: Option<String>,
  history: &VecDeque<f32>,
) -> gpui::Div {
  let (value, color) = match percent {
    Some(percent) => (format!("{}%", percent.round()), load_color(tokens, percent)),
    None => ("—".to_owned(), tokens.fg_faint),
  };
  let mut row = div()
    .flex()
    .items_center()
    .gap(px(6.))
    .child(label(tokens, name))
    .child(
      div()
        .flex_none()
        .min_w(ui_rems(38.))
        .whitespace_nowrap()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(color))
        .child(value),
    );
  if let Some(usage) = usage {
    row = row.child(
      div()
        .flex_1()
        .min_w(px(0.))
        .text_ellipsis()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(tokens.fg_faint))
        .child(usage),
    );
  } else {
    row = row.child(div().flex_1());
  }
  div()
    .flex()
    .flex_col()
    .gap(px(4.))
    .child(row)
    .child(metric_sparkline(tokens, history))
}

fn usage_row(tokens: &UiTokens, name: &str, usage: Option<(u64, u64)>) -> gpui::Div {
  let text = match usage {
    Some((used, total)) => format!("{}/{}", human_bytes(used), human_bytes(total)),
    None => "—".to_owned(),
  };
  div()
    .flex()
    .items_center()
    .gap(px(6.))
    .child(label(tokens, name))
    .child(
      div()
        .whitespace_nowrap()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(tokens.fg_value))
        .child(text),
    )
}

fn rate_row(tokens: &UiTokens, rx: f64, tx: f64) -> gpui::Div {
  div()
    .flex()
    .items_center()
    .gap(px(6.))
    .child(label(tokens, "NET"))
    .child(
      div()
        .whitespace_nowrap()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(tokens.fg_value))
        .child(format!("↓ {}  ↑ {}", human_rate(rx), human_rate(tx))),
    )
}

/// 占用率档位色：<60% 正常、<90% 偏高、其余告急。
fn load_color(tokens: &UiTokens, percent: f32) -> u32 {
  if percent < 60. {
    tokens.accent
  } else if percent < 90. {
    tokens.warn
  } else {
    tokens.danger_text
  }
}

/// 占用率迷你图：固定 30 个槽位、通栏铺满；空槽只占位不上色。柱宽由 flex
/// 均分，侧栏缩放/字号变化时不会留下固定宽度造成的空白。
fn metric_sparkline(tokens: &UiTokens, history: &VecDeque<f32>) -> gpui::Div {
  const HEIGHT: f32 = 18.;
  let filled = history.len().min(SPARKLINE_SLOTS);
  let empty_slots = SPARKLINE_SLOTS - filled;
  let start = history.len() - filled;
  div()
    .flex()
    .items_end()
    .gap(px(1.))
    .h(px(HEIGHT))
    .w_full()
    .border_b_1()
    .border_color(gpui::rgb(tokens.border_subtle))
    .children((0..SPARKLINE_SLOTS).map(|slot| {
      if slot < empty_slots {
        div().flex_1().h(px(1.))
      } else {
        let value = history[start + slot - empty_slots];
        div()
          .flex_1()
          .h(px(sparkline_ratio(value) * HEIGHT))
          .rounded(px(0.5))
          .bg(gpui::rgb(load_color(tokens, value)))
      }
    }))
}

/// 开方映射放大低占用区间的波动；绝对档位由颜色承载，高度只负责趋势。
fn sparkline_ratio(value: f32) -> f32 {
  (value / 100.).sqrt().clamp(0.06, 1.)
}

#[cfg(test)]
mod tests {
  use super::{load_color, sparkline_ratio};
  use zhimaterm_ui::theme::default_theme;

  #[test]
  fn load_color_marks_load_tiers() {
    let tokens = default_theme().tokens();
    assert_eq!(load_color(&tokens, 0.), tokens.accent);
    assert_eq!(load_color(&tokens, 59.9), tokens.accent);
    assert_eq!(load_color(&tokens, 60.), tokens.warn);
    assert_eq!(load_color(&tokens, 89.9), tokens.warn);
    assert_eq!(load_color(&tokens, 90.), tokens.danger_text);
  }

  #[test]
  fn sparkline_ratio_resolves_idle_range_fluctuations() {
    let low = sparkline_ratio(2.);
    let high = sparkline_ratio(7.);
    assert!(high - low > 0.1, "2% 与 7% 的条高差须超过可辨阈值：{low} vs {high}");
    assert_eq!(sparkline_ratio(0.), 0.06);
    assert_eq!(sparkline_ratio(100.), 1.);
    assert_eq!(sparkline_ratio(150.), 1.);
  }
}
