//! 已结束操作的留痕模型（ADR-044）：SFTP 上传、下载、删除等任务的终态。
//!
//! 这里只有数据模型，渲染由 `crates/app` 的操作记录视图消费（ADR-072）。
//! 历史数据是独立实体（挂在终端视图上，随格销毁，「关闭会话即清空」语义
//! 不变）：SFTP 面板在任务结束时写入，视图只读。

use std::collections::VecDeque;

use zhimaterm_base::theme::UiTokens;

/// SFTP 任务在留痕域的标识：与传输侧的任务 id 同源（u64），写入方原样透传。
pub type TaskId = u64;

/// SFTP 任务进度事件的留痕投影。会话域的 `TaskProgress`（携带任务 id）由
/// 写入方（SFTP 面板）折算成这里不含 id 的形态——留痕域不依赖会话域。
pub struct TaskProgress {
  pub done: u64,
  pub total: Option<u64>,
  pub current: Option<String>,
}

/// SFTP 任务终态的留痕投影：三个终态与 [`TaskState`] 的终态一一对应。
pub enum TaskOutcome {
  Completed(String),
  Failed(String),
  Cancelled(String),
}

/// 历史最多保留的条数。
pub const HISTORY_KEEP: usize = 200;

/// 任务的进度计量单位：传输按字节（树传输是累计字节，总量未知），递归删除
/// 按条目数。运行中任务区的进度文本按它选格式；历史条目只显示终态文本。
#[derive(Clone, Copy, PartialEq)]
pub enum ProgressUnit {
  Bytes,
  Items,
}

/// 传输区的一行。运行中在 SFTP 面板的任务区，结束后移进 [`SessionHistory`]。
pub struct TaskItem {
  pub id: TaskId,
  /// 完整描述「动作 源 → 目标」：运行中任务区显示这一条；历史行只显示
  /// 终态文案（自带动作与目标），不读它
  pub label: String,
  pub unit: ProgressUnit,
  pub done: u64,
  pub total: Option<u64>,
  /// 树传输正在处理的文件名（仅运行中有值，随进度事件更新）；历史行不读它
  pub current: Option<String>,
  pub state: TaskState,
  /// 结束时刻（本地时区）：进历史时记下，历史行直接显示它
  pub finished_at: Option<chrono::DateTime<chrono::Local>>,
}

pub enum TaskState {
  Running,
  Completed(String),
  Failed(String),
  Cancelled(String),
}

impl TaskItem {
  /// 运行中任务区显示的完整标签「动作 源 → 目标」。
  pub fn label(kind: &str, from: &std::path::Path, to: &std::path::Path) -> String {
    format!("{kind} {} → {}", from.display(), to.display())
  }

  pub fn apply_progress(&mut self, progress: &TaskProgress) {
    self.done = progress.done;
    self.total = progress.total;
    self.current = progress.current.clone();
  }

  pub fn finish(&mut self, outcome: &TaskOutcome) {
    self.state = match outcome {
      TaskOutcome::Completed(text) => TaskState::Completed(text.clone()),
      TaskOutcome::Failed(text) => TaskState::Failed(text.clone()),
      TaskOutcome::Cancelled(text) => TaskState::Cancelled(text.clone()),
    };
  }

  /// 终态文案；运行中为空串。
  pub fn outcome_text(&self) -> &str {
    match &self.state {
      TaskState::Completed(text) | TaskState::Failed(text) | TaskState::Cancelled(text) => text,
      TaskState::Running => "",
    }
  }
}

pub fn file_name_of(path: &std::path::Path) -> String {
  path
    .file_name()
    .map(|name| name.to_string_lossy().into_owned())
    .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// 已结束操作的实体：归终端视图持有、随格销毁（ADR-044 追加 2026-11-13
/// 再修订；记录门面已由 ADR-066 删除，实体归属不变）。SFTP 面板在任务结束时
/// 写入（唯一写入方），操作记录视图只读。
pub struct SessionHistory {
  entries: VecDeque<TaskItem>,
  /// 有用户还没看过的条目：入口按钮据此高亮，打开视图即清除。
  fresh: bool,
}

impl Default for SessionHistory {
  fn default() -> Self {
    Self::new()
  }
}

impl SessionHistory {
  pub fn new() -> Self {
    Self {
      entries: VecDeque::new(),
      fresh: false,
    }
  }

  /// 追加一条已结束的操作，超过保留上限时丢最旧的。
  pub fn record(&mut self, item: TaskItem) {
    self.entries.push_back(item);
    while self.entries.len() > HISTORY_KEEP {
      self.entries.pop_front();
    }
    self.fresh = true;
  }

  /// 已结束的操作（新→旧在下标 0）。
  pub fn entries(&self) -> impl Iterator<Item = &TaskItem> {
    self.entries.iter().rev()
  }

  pub fn is_empty(&self) -> bool {
    self.entries.is_empty()
  }

  /// 有未看过的条目（入口按钮高亮用）。
  pub fn has_fresh(&self) -> bool {
    self.fresh
  }

  /// 用户打开了操作记录：未读清零。
  pub fn mark_seen(&mut self) {
    self.fresh = false;
  }
}

/// 状态标记：形状与颜色各说一半，扫一眼就知道是进行中还是失败。
pub fn state_marker(state: &TaskState) -> &'static str {
  match state {
    TaskState::Running => "●",
    TaskState::Completed(_) => "✓",
    TaskState::Failed(_) => "✗",
    TaskState::Cancelled(_) => "⊘",
  }
}

/// 状态到颜色的唯一映射：标记与正文共用。
pub fn state_color(tokens: &UiTokens, state: &TaskState) -> u32 {
  match state {
    TaskState::Running => tokens.accent,
    TaskState::Completed(_) => tokens.success,
    TaskState::Failed(_) => tokens.danger_text,
    TaskState::Cancelled(_) => tokens.warn,
  }
}

pub fn finished_time(finished_at: Option<chrono::DateTime<chrono::Local>>) -> String {
  finished_at
    .map(|at| at.format("%H:%M:%S").to_string())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn item(label: &str) -> TaskItem {
    TaskItem {
      id: 1,
      label: label.to_owned(),
      unit: ProgressUnit::Bytes,
      done: 1,
      total: Some(1),
      current: None,
      state: TaskState::Completed("done".into()),
      finished_at: None,
    }
  }

  /// 上限裁掉最旧的：历史回答「最近做过什么」，不做无限账本。
  #[test]
  fn record_caps_the_oldest_entries() {
    let mut history = SessionHistory::new();
    for index in 0..(HISTORY_KEEP + 3) {
      history.record(item(&format!("op {index}")));
    }
    assert_eq!(history.entries().count(), HISTORY_KEEP);
    let first = history.entries().next().unwrap();
    assert_eq!(first.label, format!("op {}", HISTORY_KEEP + 2), "最新在前");
  }

  #[test]
  fn finished_time_formats_hours_only() {
    use chrono::TimeZone;
    let finished = chrono::Local.with_ymd_and_hms(2026, 10, 22, 14, 32, 5).unwrap();
    assert_eq!(finished_time(Some(finished)), "14:32:05");
    assert_eq!(finished_time(None), "");
  }

  /// 未读标记驱动入口高亮：落一条就亮，打开视图即视为已读；
  /// 已读后再落新条目重新亮（打开期间来的条目用户还没看过）。
  #[test]
  fn fresh_flag_tracks_unseen_entries() {
    let mut history = SessionHistory::new();
    assert!(!history.has_fresh(), "空历史不亮");
    history.record(item("上传"));
    assert!(history.has_fresh(), "新操作落历史要亮");
    history.mark_seen();
    assert!(!history.has_fresh(), "打开过即已读");
    history.record(item("下载"));
    assert!(history.has_fresh(), "已读后新操作重新亮");
  }
}
