//! 操作记录模态（ADR-044 全屏浮层）的视图：SFTP 已结束的操作列表，入口在
//! 底栏右下角「历史」。
//!
//! 数据模型（[`zhimaterm_recording::history`]）与渲染分离（ADR-007 修订十四）：
//! 历史实体归终端视图持有，SFTP 面板写入，这里只读渲染。

use gpui::prelude::*;
use gpui::{AnyElement, App, Entity, Window, div, px};

use zhimaterm_recording::history::{SessionHistory, TaskItem, TaskState};
use zhimaterm_ui::overlay::ModalView;
use zhimaterm_ui::theme::{UiTokens, tokens};
use zhimaterm_ui::{card, icon, panel, text, ui_rems};

/// 操作记录模态（ADR-044 全屏浮层）：SFTP 已结束的操作列表。挂在终端视图
/// 上：历史实体归它，与 SFTP 面板的开合无关。
pub struct HistoryModal {
  pub history: Entity<SessionHistory>,
}

impl ModalView for HistoryModal {
  fn species(&self) -> zhimaterm_ui::overlay::Species {
    zhimaterm_ui::overlay::Species::Modal
  }

  fn title(&self) -> Option<gpui::SharedString> {
    Some("操作记录".into())
  }

  /// 卡片头把保留规则和标题放同一行：规则不占内容与动作区，空列表时
  /// 也不会和空状态文案挤在一起。
  fn card(&self, window: &Window, cx: &App) -> gpui::Div {
    let palette = tokens(cx);
    card::Card::new(&palette)
      .header(
        div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(card::title(&palette, "操作记录"))
          .child(card::label(&palette, "只保留本次会话，关闭后清空")),
      )
      .content(self.content(window, cx))
      .actions(self.actions(cx))
      .build()
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let palette = tokens(cx);
    let history = self.history.read(cx);
    if history.is_empty() {
      return empty_state(&palette).into_any_element();
    }

    let mut list = div()
      .id("session-history-list")
      .flex()
      .flex_col()
      .gap(px(8.))
      .max_h(px(320.))
      .overflow_y_scroll();
    for task in history.entries() {
      list = list.child(history_row(&palette, task));
    }
    list.into_any_element()
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let palette = tokens(cx);
    panel::dialog_actions(
      [],
      Some(
        panel::secondary_button(
          &palette,
          "session-history-close",
          "关闭",
          Some("esc"),
          |_, window, cx| zhimaterm_ui::overlay::overlay_close_top(window, cx),
        )
        .into_any_element(),
      ),
    )
    .into_any_element()
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }

  fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
    self
  }
}

/// 空状态：居中给出「还没有记录」与来源提示，让空白内容区读起来是有意
/// 为之，而不是列表没加载出来。
fn empty_state(palette: &UiTokens) -> gpui::Div {
  div()
    .flex()
    .flex_col()
    .items_center()
    .justify_center()
    .gap(px(6.))
    .min_h(px(140.))
    .text_center()
    .child(
      div()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(palette.fg_secondary))
        .child("还没有操作记录"),
    )
    .child(note_block(palette, "SFTP 上传、下载、删除等操作结束后会记录在这里"))
}

/// 旁注：说明文字用弱色斜体小字写成一段，宽度不够时自然折行，读起来是
/// 注释而不是正文状态。
fn note_block(palette: &UiTokens, text: &str) -> gpui::Div {
  div()
    .text_size(ui_rems(text::CAPTION))
    .text_color(gpui::rgb(palette.fg_muted))
    .italic()
    .child(text.to_owned())
}

/// 历史里的一行：状态 icon、终态文案（与 icon 同色，`state_color` 是唯一
/// 映射）、右缘结束时刻。文案自带动作与目标（「已上传 N 字节到 /path」），
/// 不再单列完整 label。
fn history_row(tokens: &UiTokens, task: &TaskItem) -> gpui::Div {
  let text = match &task.state {
    TaskState::Completed(text) | TaskState::Failed(text) | TaskState::Cancelled(text) => text.clone(),
    TaskState::Running => String::new(),
  };
  div()
    .flex_none()
    .flex()
    .items_start()
    .gap_x(px(6.))
    .child(state_marker(tokens, &task.state))
    .child(
      div()
        .flex_1()
        .min_w(px(0.))
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(state_color(tokens, &task.state)))
        .child(text),
    )
    .child(
      div()
        .flex_none()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(tokens.fg))
        .child(finished_time(task.finished_at)),
    )
}

/// 状态标记：形状与颜色各说一半，扫一眼就知道是进行中还是失败。
/// 颜色与正文一致（`state_color` 是唯一映射），状态才不会标记红、正文却黄。
fn state_marker(tokens: &UiTokens, state: &TaskState) -> gpui::Div {
  let color = state_color(tokens, state);
  let marker: gpui::AnyElement = match state {
    TaskState::Running => icon::dot(5., color).into_any_element(),
    TaskState::Completed(_) => icon::check(10., color).into_any_element(),
    TaskState::Failed(_) => icon::close(10., color).into_any_element(),
    TaskState::Cancelled(_) => icon::minimize(10., color).into_any_element(),
  };
  div().flex_none().w(px(10.)).child(marker)
}

/// 状态到颜色的唯一映射：标记与正文共用。
fn state_color(tokens: &UiTokens, state: &TaskState) -> u32 {
  match state {
    TaskState::Running => tokens.accent,
    TaskState::Completed(_) => tokens.success,
    TaskState::Failed(_) => tokens.danger_text,
    TaskState::Cancelled(_) => tokens.warn,
  }
}

fn finished_time(finished_at: Option<chrono::DateTime<chrono::Local>>) -> String {
  finished_at
    .map(|at| at.format("%H:%M:%S").to_string())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
  use super::{HistoryModal, finished_time, state_color};
  use gpui::prelude::*;
  use gpui::{Context, Entity, Render, Window, div};
  use zhimaterm_recording::history::{SessionHistory, TaskItem, TaskState};
  use zhimaterm_ui::overlay::ModalView;
  use zhimaterm_ui::theme::{default_theme, init};

  fn item() -> TaskItem {
    TaskItem {
      id: 1,
      label: "上传".to_owned(),
      unit: zhimaterm_recording::history::ProgressUnit::Bytes,
      done: 1,
      total: Some(1),
      current: None,
      state: TaskState::Completed("已上传 3 字节到 /tmp/a".into()),
      finished_at: None,
    }
  }

  #[test]
  fn finished_time_formats_hours_only() {
    use chrono::TimeZone;
    let finished = chrono::Local.with_ymd_and_hms(2026, 10, 22, 14, 32, 5).unwrap();
    assert_eq!(finished_time(Some(finished)), "14:32:05");
    assert_eq!(finished_time(None), "");
  }

  /// 状态色四态互不相同：标记与正文同色是「一眼分状态」的前提，
  /// 两个状态撞色就无法区分。
  #[test]
  fn state_colors_are_distinct_per_state() {
    let palette = default_theme().tokens();
    let states = [
      TaskState::Running,
      TaskState::Completed(String::new()),
      TaskState::Failed(String::new()),
      TaskState::Cancelled(String::new()),
    ];
    let mut colors = states.iter().map(|s| state_color(&palette, s)).collect::<Vec<_>>();
    colors.sort_unstable();
    colors.dedup();
    assert_eq!(colors.len(), states.len(), "四个状态必须四种颜色");
  }

  struct Harness {
    history: Entity<SessionHistory>,
  }

  impl Render for Harness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
      let modal = HistoryModal {
        history: self.history.clone(),
      };
      div().child(modal.card(window, cx))
    }
  }

  /// 渲染冒烟：空历史出空态、有记录出终态行，两者都走完整 paint 路径
  /// （图标标记、字号档位、卡片头动作行），不 panic 即布局假设成立。
  #[gpui::test]
  fn history_modal_renders_empty_and_populated(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| init(None, cx));
    for populated in [false, true] {
      let window = cx.add_window(|_, cx| {
        let history = cx.new(|_| SessionHistory::new());
        if populated {
          history.update(cx, |h, _| {
            for _ in 0..3 {
              h.record(item());
            }
          });
        }
        Harness { history }
      });
      cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    }
  }
}
