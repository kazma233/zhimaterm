//! 窗口级回执 toast：复制结果、程序写剪贴板、打开链接这类“动作做完了”的
//! 瞬时反馈。阻塞态（连接中、结束、密码、主机密钥）不走这里——那些由会话
//! 视图在终端网格下方给出。toast 不抢焦点，也不进浮层栈（不参与键裁决与
//! 焦点），但绘制在浮层之上，模态打开时回执仍可见。

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{App, Context, Entity, Global, Render, Role, Window, div, px};

use crate::theme::UiTokens;
use crate::{panel, popover_shadow, radius, space, text, ui_rems};

/// 普通回执的停留时长。
const INFO_DURATION: Duration = Duration::from_millis(2_500);
/// 失败回执停留更久，给用户看清原因；仍可点击关闭。
const ERROR_DURATION: Duration = Duration::from_secs(4);
/// 同屏最多保留的条数，超出丢最旧。
const MAX_TOASTS: usize = 3;
/// 同文案在这个窗口内重复出现时只刷新计时，不叠新条（连续复制很常见）。
const DEDUPE_WINDOW: Duration = Duration::from_secs(1);
/// 单条 toast 的最大宽度：长错误换行，不横着把窗口撑开。
const MAX_WIDTH: f32 = 320.;
/// 到期循环的最小睡眠：避免零时长空转。
const MIN_TICK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
  Info,
  Error,
}

impl ToastKind {
  fn duration(self) -> Duration {
    match self {
      Self::Info => INFO_DURATION,
      Self::Error => ERROR_DURATION,
    }
  }
}

struct Toast {
  id: u64,
  kind: ToastKind,
  text: String,
  /// 用于同文案去重：刷新计时时也更新。
  created: Instant,
  expires: Instant,
}

/// toast 队列的纯逻辑：时间由调用方传入，计时与重绘归宿主。
#[derive(Default)]
struct ToastQueue {
  toasts: Vec<Toast>,
  next_id: u64,
}

impl ToastQueue {
  fn push(&mut self, kind: ToastKind, text: String, now: Instant) {
    if let Some(existing) = self
      .toasts
      .iter_mut()
      .rev()
      .find(|toast| toast.text == text && now.saturating_duration_since(toast.created) < DEDUPE_WINDOW)
    {
      existing.expires = now + kind.duration();
      existing.created = now;
      existing.kind = kind;
      return;
    }
    self.next_id += 1;
    self.toasts.push(Toast {
      id: self.next_id,
      kind,
      text,
      created: now,
      expires: now + kind.duration(),
    });
    while self.toasts.len() > MAX_TOASTS {
      self.toasts.remove(0);
    }
  }

  fn dismiss(&mut self, id: u64) {
    self.toasts.retain(|toast| toast.id != id);
  }

  fn expire(&mut self, now: Instant) {
    self.toasts.retain(|toast| toast.expires > now);
  }

  fn is_empty(&self) -> bool {
    self.toasts.is_empty()
  }

  fn next_wait(&self, now: Instant) -> Option<Duration> {
    self
      .toasts
      .iter()
      .map(|toast| toast.expires.saturating_duration_since(now))
      .min()
      .map(|wait| wait.max(MIN_TICK))
  }
}

/// 窗口级 toast 队列。实体由应用外壳创建并挂在根层；会话视图经
/// [`info`] / [`error`] 推入，不持有宿主引用。
pub struct ToastHost {
  queue: ToastQueue,
  /// 每次队列或到期时间变化都递增。计时任务只在自己这一代仍是当前代时
  /// 动手；新回执可以立刻按新的最早到期时间重排，旧任务醒来后自行退出。
  timer_generation: u64,
  /// 当前计时任务负责的代；`None` 表示没有任务在等。
  timer_owner: Option<u64>,
}

impl ToastHost {
  pub fn new() -> Self {
    Self {
      queue: ToastQueue::default(),
      timer_generation: 0,
      timer_owner: None,
    }
  }

  pub fn push(&mut self, kind: ToastKind, text: impl Into<String>, cx: &mut Context<Self>) {
    let now = cx.background_executor().now();
    self.queue.push(kind, text.into(), now);
    self.schedule_expiry(cx);
    cx.notify();
  }

  fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
    self.queue.dismiss(id);
    // 删掉的可能是最早到期的一条，剩余项要按更早的时间醒来，不能等旧计时。
    self.schedule_expiry(cx);
    cx.notify();
  }

  /// 按当前队列的最早到期时间重排计时。旧任务不能取消，只能靠代失效在
  /// 下次醒来时退出；队列空时不派新任务。
  fn schedule_expiry(&mut self, cx: &mut Context<Self>) {
    self.timer_generation += 1;
    let generation = self.timer_generation;
    if self.queue.is_empty() {
      self.timer_owner = None;
      return;
    }
    self.timer_owner = Some(generation);
    cx.spawn(async move |this, cx| {
      loop {
        let Some(wait) = this
          .update(cx, |host, cx| {
            host.timer_wait(generation, cx.background_executor().now())
          })
          .ok()
          .flatten()
        else {
          return;
        };
        let Some(wait) = wait else {
          let _ = this.update(cx, |host, _| host.release_timer(generation));
          return;
        };
        cx.background_executor().timer(wait).await;
        let keep = this.update(cx, |host, cx| host.expire(generation, cx)).unwrap_or(false);
        if !keep {
          return;
        }
      }
    })
    .detach();
  }

  /// `None` 表示代已过期（任务退出）；`Some(None)` 表示本代队列已空；
  /// `Some(Some(wait))` 是下一次到期还要等多久。
  fn timer_wait(&self, generation: u64, now: Instant) -> Option<Option<Duration>> {
    if self.timer_generation != generation {
      return None;
    }
    Some(self.queue.next_wait(now))
  }

  /// 移除到期项；返回队列里是否还有内容需要继续计时。
  fn expire(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
    if self.timer_generation != generation {
      return false;
    }
    let now = cx.background_executor().now();
    let before = self.queue.toasts.len();
    self.queue.expire(now);
    if self.queue.toasts.len() != before {
      cx.notify();
    }
    if self.queue.is_empty() {
      self.release_timer(generation);
      false
    } else {
      true
    }
  }

  fn release_timer(&mut self, generation: u64) {
    if self.timer_owner == Some(generation) {
      self.timer_owner = None;
    }
  }
}

impl Default for ToastHost {
  fn default() -> Self {
    Self::new()
  }
}

impl Render for ToastHost {
  fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    let tokens = crate::theme::tokens(cx);
    div()
      .absolute()
      .right(px(16.))
      .bottom(px(16.))
      .flex()
      .flex_col()
      .items_end()
      .gap(px(8.))
      .children(self.queue.toasts.iter().map(|toast| render_toast(&tokens, toast, cx)))
  }
}

fn render_toast(tokens: &UiTokens, toast: &Toast, cx: &mut Context<ToastHost>) -> gpui::AnyElement {
  let id = toast.id;
  let kind = toast.kind;
  let border = match kind {
    ToastKind::Info => tokens.border_default,
    ToastKind::Error => tokens.border_danger,
  };
  let text_color = match kind {
    ToastKind::Info => tokens.fg_secondary,
    ToastKind::Error => tokens.fg,
  };
  let role = match kind {
    ToastKind::Info => Role::Status,
    ToastKind::Error => Role::Alert,
  };
  let close = cx.listener(move |host, _, _, cx| host.dismiss(id, cx));
  panel::clickable(tokens, ("toast", id), close)
    .role(role)
    .aria_label(toast.text.clone())
    .max_w(px(MAX_WIDTH))
    .px(ui_rems(space::LG))
    .py(ui_rems(space::MD))
    .whitespace_normal()
    .rounded(ui_rems(radius::SURFACE))
    .border_1()
    .border_color(gpui::rgb(border))
    .bg(gpui::rgb(tokens.bg_panel))
    .shadow(popover_shadow(tokens))
    .hover(|style| style.bg(gpui::rgb(tokens.bg_hover)))
    .active(|style| style.bg(gpui::rgb(tokens.bg_pressed)))
    .text_size(ui_rems(text::BODY))
    .text_color(gpui::rgb(text_color))
    .child(toast.text.clone())
    .into_any_element()
}

/// toast 宿主挂在窗口根的 Global：视图只需推入文案，不参与层级装配。
pub struct ToastHostGlobal(pub Entity<ToastHost>);
impl Global for ToastHostGlobal {}

/// 应用启动时创建宿主并注册 Global。
pub fn init(cx: &mut App) -> Entity<ToastHost> {
  let host = cx.new(|_| ToastHost::new());
  cx.set_global(ToastHostGlobal(host.clone()));
  host
}

/// 根层渲染用：宿主由应用外壳创建；未初始化（测试）时返回 None。
pub fn host(cx: &App) -> Option<Entity<ToastHost>> {
  cx.try_global::<ToastHostGlobal>().map(|global| global.0.clone())
}

pub fn info(cx: &mut App, text: impl Into<String>) {
  push(cx, ToastKind::Info, text.into());
}

pub fn error(cx: &mut App, text: impl Into<String>) {
  push(cx, ToastKind::Error, text.into());
}

fn push(cx: &mut App, kind: ToastKind, text: String) {
  let Some(host) = host(cx) else {
    // 无宿主只可能出现在无窗口的测试里：回执不是承载状态的通道，丢弃即可。
    return;
  };
  host.update(cx, |host, cx| host.push(kind, text, cx));
}

#[cfg(test)]
mod tests {
  use std::time::{Duration, Instant};

  use gpui::AppContext;

  use super::{DEDUPE_WINDOW, ERROR_DURATION, INFO_DURATION, MAX_TOASTS, ToastHost, ToastKind, ToastQueue};

  fn texts(queue: &ToastQueue) -> Vec<&str> {
    queue.toasts.iter().map(|toast| toast.text.as_str()).collect()
  }

  #[test]
  fn the_queue_keeps_only_the_newest_three() {
    let now = Instant::now();
    let mut queue = ToastQueue::default();
    for index in 0..=MAX_TOASTS {
      queue.push(
        ToastKind::Info,
        format!("t{index}"),
        now + Duration::from_millis(index as u64),
      );
    }
    assert_eq!(texts(&queue), ["t1", "t2", "t3"]);
    assert_eq!(queue.toasts.len(), MAX_TOASTS);
  }

  #[test]
  fn repeated_text_within_the_window_refreshes_instead_of_stacking() {
    let now = Instant::now();
    let mut queue = ToastQueue::default();
    queue.push(ToastKind::Info, "已复制 3 字符".into(), now);
    let refreshed_at = now + DEDUPE_WINDOW / 2;
    queue.push(ToastKind::Info, "已复制 3 字符".into(), refreshed_at);
    assert_eq!(queue.toasts.len(), 1, "窗口内同文案只刷新计时");
    assert_eq!(queue.toasts[0].expires, refreshed_at + INFO_DURATION);

    queue.push(ToastKind::Info, "已复制 3 字符".into(), now + DEDUPE_WINDOW * 2);
    assert_eq!(queue.toasts.len(), 2, "窗口外同文案是新回执");
  }

  #[test]
  fn expiry_drops_due_toasts_and_reports_the_next_wait() {
    let now = Instant::now();
    let mut queue = ToastQueue::default();
    queue.push(ToastKind::Info, "信息".into(), now);
    queue.push(ToastKind::Error, "错误".into(), now);
    assert_eq!(queue.next_wait(now), Some(INFO_DURATION));

    let after_info = now + INFO_DURATION;
    queue.expire(after_info);
    assert_eq!(texts(&queue), ["错误"]);
    assert_eq!(queue.next_wait(after_info), Some(ERROR_DURATION - INFO_DURATION));
  }

  /// 新回执的到期时间比在等的旧任务更早时，必须按新队列重排；否则旧的
  /// 4 秒 Error 会拖着 2.5 秒 Info 一起多留。
  #[gpui::test]
  fn pushing_a_sooner_toast_rewinds_the_expiry_timer(cx: &mut gpui::TestAppContext) {
    let host = cx.update(|cx| cx.new(|_| ToastHost::new()));
    cx.update(|cx| host.update(cx, |host, cx| host.push(ToastKind::Error, "错误", cx)));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.update(|cx| host.update(cx, |host, cx| host.push(ToastKind::Info, "信息", cx)));

    cx.executor().advance_clock(INFO_DURATION + Duration::from_millis(100));
    let remaining: Vec<String> = cx.read(|cx| {
      host
        .read(cx)
        .queue
        .toasts
        .iter()
        .map(|toast| toast.text.clone())
        .collect()
    });
    assert_eq!(
      remaining,
      vec!["错误".to_owned()],
      "信息按自己的到期时间消失，不等 Error 的计时"
    );
  }
}
