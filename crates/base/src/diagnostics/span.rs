//! span 栈：上下文恒在，详略受控（ADR-075 §5）。
//!
//! 每个线程一个栈，[`Span`] 守卫创建即入栈、Drop 时出栈。logger 读栈给每一行
//! 补 span 链，panic hook 读栈写 `spans:` 段——所以入栈不看开关：追踪通道关着，
//! 崩溃现场也写得出「当时正在做什么」。受过滤的只有进出两行。
//!
//! 守卫 `!Send`，也不得跨 `.await` 持有：挂起期间帧留在栈里，同线程其他任务的
//! 行会被戴上错误的上下文。入栈伴随一次小字符串分配，span 只放在人的动作
//! 速率的路径上。

use std::cell::RefCell;
use std::fmt::{Debug, Write};
use std::marker::PhantomData;
use std::panic::Location;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use log::{Level, Metadata, Record};

thread_local! {
  static STACK: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// 帧的身份：守卫退出时核对栈里这一格还是不是自己的帧。
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct Frame {
  id: u64,
  name: &'static str,
  fields: String,
  started: Instant,
  location: &'static Location<'static>,
}

impl Frame {
  fn label(&self) -> String {
    label(self.name, &self.fields)
  }
}

/// 在途的 span：自外向内列出，供 panic 报告带出「当时正在做什么」。
pub(super) struct Snapshot {
  pub name: &'static str,
  pub fields: String,
  pub age: Duration,
  pub location: &'static Location<'static>,
}

impl Snapshot {
  /// 与日志行里 span 链同形的标签：`名字{字段}`，没有字段就只有名字。
  pub(super) fn label(&self) -> String {
    label(self.name, &self.fields)
  }
}

fn label(name: &str, fields: &str) -> String {
  if fields.is_empty() {
    name.to_owned()
  } else {
    format!("{name}{{{fields}}}")
  }
}

/// 起一个 span：`span!(target, name, 字段…)`。字段写 `key = 值`，裸标识符是
/// `名字 = 值` 的简写，两种写法可以混用，值按 Debug 格式化。
///
/// 返回的守卫必须绑定到变量（`let _span = …`）：绑到 `_` 会立刻析构，进出
/// 两行挨在一起。守卫不得跨 `.await` 持有（见模块文档）。
#[macro_export]
macro_rules! span {
  ($target:expr, $name:expr $(, $field:ident $(= $value:expr)?)* $(,)?) => {
    $crate::diagnostics::Span::enter(
      $target,
      $name,
      &[$((
        ::core::stringify!($field),
        &$crate::diagnostics_field!($field $(= $value)?) as &dyn ::core::fmt::Debug,
      )),*],
    )
  };
}

/// 写一条结构化事件：`event!(target, name, 字段…)`，以 debug 级落到 target，
/// 字段写法同 [`span!`]。通道没放开时短路，字段表达式不求值。
#[macro_export]
macro_rules! event {
  ($target:expr, $name:expr $(, $field:ident $(= $value:expr)?)* $(,)?) => {{
    let target = $target;
    if $crate::diagnostics::target_enabled(target) {
      $crate::diagnostics::emit(
        target,
        $name,
        &[$((
          ::core::stringify!($field),
          &$crate::diagnostics_field!($field $(= $value)?) as &dyn ::core::fmt::Debug,
        )),*],
      );
    }
  }};
}

/// `span!` / `event!` 的字段取值：`key = 值` 取值，裸标识符取它自己。
#[doc(hidden)]
#[macro_export]
macro_rules! diagnostics_field {
  ($field:ident = $value:expr) => {
    $value
  };
  ($field:ident) => {
    $field
  };
}

/// 一个在途的 span：创建即入栈，Drop 时出栈并写结束行。
pub struct Span {
  /// 入栈后的栈下标与帧身份；None = 守卫没入栈（线程本地存储已销毁）
  slot: Option<(usize, u64)>,
  target: &'static str,
  name: &'static str,
  _not_send: PhantomData<Rc<()>>,
}

impl Span {
  /// 进入一个 span（经 [`span!`] 宏调用）。字段在这里格式化一次，日志行的
  /// span 链与 panic 快照复用同一份。
  #[track_caller]
  pub fn enter(target: &'static str, name: &'static str, fields: &[(&str, &dyn Debug)]) -> Self {
    let mut span = Self {
      slot: None,
      target,
      name,
      _not_send: PhantomData,
    };
    let location = Location::caller();
    let text = format_fields(fields);
    // 开始行先于入栈：链里只有祖先，不和自己的字段重复
    if logger_enabled(&metadata(target)) {
      let mut line = format!("→ {name}");
      if !text.is_empty() {
        line.push(' ');
        line.push_str(&text);
      }
      log_line(target, &line);
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let frame = Frame {
      id,
      name,
      fields: text,
      started: Instant::now(),
      location,
    };
    span.slot = STACK
      .try_with(|stack| {
        let mut stack = stack.borrow_mut();
        stack.push(frame);
        Some((stack.len() - 1, id))
      })
      .ok()
      .flatten();
    span
  }
}

impl Drop for Span {
  fn drop(&mut self) {
    let Some((depth, id)) = self.slot else { return };
    let started = STACK
      .try_with(|stack| {
        let mut stack = stack.borrow_mut();
        // 栈里这一格必须还是自己的帧：外层先退出时把自己的帧连同内层一起
        // 带走了，之后同一下标上可能是别人的——迟到的旧守卫不能动它
        let started = stack
          .get(depth)
          .filter(|frame| frame.id == id)
          .map(|frame| frame.started)?;
        stack.truncate(depth);
        Some(started)
      })
      .ok()
      .flatten();
    let Some(started) = started else { return };
    if !logger_enabled(&metadata(self.target)) {
      return;
    }
    let mut line = format!("← {} elapsed={}", self.name, fmt_elapsed(started.elapsed()));
    if std::thread::panicking() {
      line.push_str(" (panicking)");
    }
    log_line(self.target, &line);
  }
}

/// 当前线程的 span 链：自外向内 `名字{字段}`，用 ` › ` 连接。没有在途 span 或
/// 线程本地存储已销毁时为 None。
pub(super) fn chain() -> Option<String> {
  STACK
    .try_with(|stack| {
      let stack = stack.borrow();
      (!stack.is_empty()).then(|| stack.iter().map(Frame::label).collect::<Vec<_>>().join(" › "))
    })
    .ok()
    .flatten()
}

/// 当前线程的 span 栈快照，自外向内；线程本地存储已销毁时为 None。
pub(super) fn snapshot() -> Option<Vec<Snapshot>> {
  STACK
    .try_with(|stack| {
      let now = Instant::now();
      stack
        .borrow()
        .iter()
        .map(|frame| Snapshot {
          name: frame.name,
          fields: frame.fields.clone(),
          age: now.duration_since(frame.started),
          location: frame.location,
        })
        .collect()
    })
    .ok()
}

fn format_fields(fields: &[(&str, &dyn Debug)]) -> String {
  let mut out = String::new();
  for (key, value) in fields {
    if !out.is_empty() {
      out.push(' ');
    }
    let _ = write!(out, "{key}={value:?}");
  }
  out
}

pub(super) fn fmt_elapsed(elapsed: Duration) -> String {
  let micros = elapsed.as_micros();
  if micros < 1_000 {
    format!("{micros}µs")
  } else if micros < 1_000_000 {
    format!("{:.2}ms", micros as f64 / 1_000.)
  } else {
    format!("{:.2}s", micros as f64 / 1_000_000.)
  }
}

fn metadata(target: &str) -> Metadata<'_> {
  Metadata::builder().level(Level::Debug).target(target).build()
}

fn logger_enabled(metadata: &Metadata<'_>) -> bool {
  log::logger().enabled(metadata)
}

fn log_line(target: &str, message: &str) {
  let args = format_args!("{message}");
  let record = Record::builder().args(args).level(Level::Debug).target(target).build();
  log::logger().log(&record);
}

/// `event!` 宏的短路判定。
#[doc(hidden)]
pub fn target_enabled(target: &str) -> bool {
  logger_enabled(&metadata(target))
}

/// `event!` 宏的落点：`名字 key=value …` 以 debug 级写到 target。
#[doc(hidden)]
pub fn emit(target: &str, name: &str, fields: &[(&str, &dyn Debug)]) {
  let text = format_fields(fields);
  let message = if text.is_empty() {
    name.to_owned()
  } else {
    format!("{name} {text}")
  };
  log_line(target, &message);
}

#[cfg(test)]
mod tests {
  use super::*;

  fn chain_text() -> Option<String> {
    chain()
  }

  #[test]
  fn spans_nest_and_unwind_in_reverse_order() {
    assert_eq!(chain_text(), None);
    let outer = Span::enter("t", "outer", &[("index", &3)]);
    assert_eq!(chain_text().as_deref(), Some("outer{index=3}"));
    {
      let _inner = Span::enter("t", "inner", &[]);
      assert_eq!(chain_text().as_deref(), Some("outer{index=3} › inner"));
    }
    assert_eq!(chain_text().as_deref(), Some("outer{index=3}"), "内层退出不动外层");
    drop(outer);
    assert_eq!(chain_text(), None);
  }

  #[test]
  fn an_outer_span_takes_unfinished_inner_frames_with_it() {
    let outer = Span::enter("t", "outer", &[]);
    let inner = Span::enter("t", "inner", &[]);
    std::mem::forget(inner);
    drop(outer);
    assert_eq!(chain_text(), None, "被 forget 的内层随外层出栈");
    let again = Span::enter("t", "again", &[]);
    assert_eq!(chain_text().as_deref(), Some("again"), "栈深回到基线");
    drop(again);
  }

  #[test]
  fn a_late_inner_exit_after_its_outer_left_is_a_no_op() {
    let stale = {
      let _outer = Span::enter("t", "outer", &[]);
      Span::enter("t", "inner", &[])
    };
    assert_eq!(chain_text(), None, "外层先退出，把自己的帧连同内层一起带走");
    // 同一下标上现在是别人的帧：迟到的旧守卫不能把它弹掉
    let newcomer = Span::enter("t", "newcomer", &[]);
    drop(stale);
    assert_eq!(chain_text().as_deref(), Some("newcomer"), "迟到的旧守卫不动别人的帧");
    drop(newcomer);
    assert_eq!(chain_text(), None);
  }

  #[test]
  fn frames_exist_without_a_logger_so_panics_keep_context() {
    // 单测进程没有 logger：进出两行无处可写，帧照常入栈
    let call_line = line!() + 1;
    let _span = Span::enter("t", "session", &[("number", &7)]);
    let snap = snapshot().expect("线程本地存储仍在");
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].name, "session");
    assert_eq!(snap[0].fields, "number=7");
    // 位置是宏/函数的调用点，不是 span 模块内部
    assert_eq!(snap[0].location.file(), file!());
    assert_eq!(snap[0].location.line(), call_line);
  }

  #[test]
  fn the_macro_formats_named_and_shorthand_fields() {
    let focus_terminal = true;
    let _span = crate::span!("t", "activate", index = 3, focus_terminal,);
    assert_eq!(chain_text().as_deref(), Some("activate{index=3 focus_terminal=true}"));
  }

  #[test]
  fn fields_format_as_key_value_pairs() {
    assert_eq!(format_fields(&[]), "");
    assert_eq!(format_fields(&[("a", &1), ("kind", &"probe")]), "a=1 kind=\"probe\"");
  }

  #[test]
  fn elapsed_format_picks_units() {
    assert_eq!(fmt_elapsed(Duration::from_micros(123)), "123µs");
    assert_eq!(fmt_elapsed(Duration::from_micros(1_500)), "1.50ms");
    assert_eq!(fmt_elapsed(Duration::from_millis(2_100)), "2.10s");
  }

  #[test]
  fn each_thread_keeps_its_own_stack() {
    let outer = Span::enter("t", "main-thread", &[]);
    let seen = std::thread::spawn(|| {
      assert_eq!(chain_text(), None, "新线程不继承别的线程的栈");
      let _span = Span::enter("t", "worker", &[]);
      chain_text()
    })
    .join()
    .expect("thread joins");
    assert_eq!(seen.as_deref(), Some("worker"));
    assert_eq!(chain_text().as_deref(), Some("main-thread"));
    drop(outer);
  }
}
