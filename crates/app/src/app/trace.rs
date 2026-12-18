//! 编排追踪通道（ADR-075 §7）：外壳与视图「谁在什么时候动了外壳」的记录，
//! 用于闪退、状态错乱与卡顿类问题的事后分析。
//!
//! 通道是 `zhimaterm_base::diagnostics::TRACE_TARGET`，机制（span 栈、进出
//! 两行、panic 快照）全在 base，这里只有开关与两个绑定通道的宏。通道关着
//! 时 span 照常入栈——崩溃报告仍带得出正在进行的动作——只是进出两行与
//! 事件不落盘。

use zhimaterm_base::diagnostics::{self, TRACE_TARGET};

/// 设置「诊断」页的应用与启动预填都走这里：开 = 通道按 debug 放行，关 =
/// 撤掉运行时覆盖、回落到环境指令。开关本身进常规日志（不随开关失效）：
/// 事后分析要知道排查窗口的起止。
pub(crate) fn set_enabled(enabled: bool) {
  diagnostics::set_target_level(TRACE_TARGET, enabled.then_some(log::LevelFilter::Debug));
  log::info!(target: "zhimaterm_app", "trace_log.set_enabled enabled={enabled}");
}

/// 起一个编排 span，字段写法同 `zhimaterm_base::span!`；守卫必须绑定到变量。
macro_rules! span {
  ($($arg:tt)*) => {
    zhimaterm_base::span!(zhimaterm_base::diagnostics::TRACE_TARGET, $($arg)*)
  };
}

/// 写一条编排事件，字段写法同 `zhimaterm_base::event!`；通道没放开时短路。
macro_rules! event {
  ($($arg:tt)*) => {
    zhimaterm_base::event!(zhimaterm_base::diagnostics::TRACE_TARGET, $($arg)*)
  };
}

pub(crate) use event;
pub(crate) use span;
