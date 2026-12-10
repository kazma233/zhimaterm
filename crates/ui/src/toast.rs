//! 窗口级回执 toast：复制结果、程序写剪贴板、打开链接这类“动作做完了”的
//! 瞬时反馈。阻塞态（连接中、结束、密码、主机密钥）不走这里——那些由会话
//! 视图在终端网格下方给出。toast 不抢焦点，也不参与浮层栈。

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{App, Context, Entity, Global, Render, Role, Window, div, px};

use crate::text;
use crate::theme::UiTokens;
use crate::{panel, ui_rems};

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

  fn accent(self, tokens: &UiTokens) -> u32 {
    match self {
      Self::Info => tokens.accent,
      Self::Error => tokens.danger_text,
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

/// 窗口级 toast 队列。实体由应用外壳创建并挂在根层；会话视图经
/// [`info`] / [`error`] 推入，不持有宿主引用。
pub struct ToastHost {
  toasts: Vec<Toast>,
  next_id: u64,
  expiry_running: bool,
}

impl ToastHost {
  pub fn new() -> Self {
    Self {
      toasts: Vec::new(),
      next_id: 0,
      expiry_running: false,
    }
  }

  pub fn push(&mut self, kind: ToastKind, text: impl Into<String>, cx: &mut Context<Self>) {
    let now = Instant::now();
    let text = text.into();
    if let Some(existing) = self
      .toasts
      .iter_mut()
      .rev()
      .find(|toast| toast.text == text && now.duration_since(toast.created) < DEDUPE_WINDOW)
    {
      existing.expires = now + kind.duration();
      existing.created = now;
      existing.kind = kind;
    } else {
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
    self.ensure_expiry(cx);
    cx.notify();
  }

  fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
    self.toasts.retain(|toast| toast.id != id);
    cx.notify();
  }

  fn ensure_expiry(&mut self, cx: &mut Context<Self>) {
    if self.expiry_running {
      return;
    }
    self.expiry_running = true;
    cx.spawn(async move |this, cx| {
      loop {
        let Some(wait) = this.update(cx, |host, _| host.next_wait()).ok().flatten() else {
          let _ = this.update(cx, |host, _| host.expiry_running = false);
          return;
        };
        cx.background_executor().timer(wait).await;
        let keep = this.update(cx, |host, cx| host.expire(cx)).unwrap_or(false);
        if !keep {
          return;
        }
      }
    })
    .detach();
  }

  fn next_wait(&self) -> Option<Duration> {
    self
      .toasts
      .iter()
      .map(|toast| toast.expires.saturating_duration_since(Instant::now()))
      .min()
      .map(|wait| wait.max(MIN_TICK))
  }

  /// 移除到期项；返回队列里是否还有内容需要继续计时。
  fn expire(&mut self, cx: &mut Context<Self>) -> bool {
    let now = Instant::now();
    let before = self.toasts.len();
    self.toasts.retain(|toast| toast.expires > now);
    if self.toasts.len() != before {
      cx.notify();
    }
    if self.toasts.is_empty() {
      self.expiry_running = false;
      false
    } else {
      true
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
      .children(self.toasts.iter().map(|toast| render_toast(&tokens, toast, cx)))
  }
}

fn render_toast(tokens: &UiTokens, toast: &Toast, cx: &mut Context<ToastHost>) -> gpui::AnyElement {
  let id = toast.id;
  let kind = toast.kind;
  let accent = kind.accent(tokens);
  let border = match kind {
    ToastKind::Info => tokens.border_subtle,
    ToastKind::Error => tokens.border_danger,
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
    .flex()
    .items_stretch()
    .overflow_hidden()
    .rounded(px(8.))
    .border_1()
    .border_color(gpui::rgb(border))
    .bg(gpui::rgb(tokens.bg_panel))
    .child(div().flex_none().w(px(2.)).bg(gpui::rgb(accent)))
    .child(
      div()
        .flex_1()
        .min_w(px(0.))
        .px(px(10.))
        .py(px(8.))
        .whitespace_normal()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(tokens.fg_secondary))
        .child(toast.text.clone()),
    )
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
