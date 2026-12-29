//! 会话测试的共享驱动层：e2e 与性能验收共用一份「驱动 Session 并等待事件」
//! 的口径（收敛自两份已漂移的手写 harness）。
//!
//! 等待循环只有一个——Session 通道——新的 wait 变体 = 一行提取谓词，不复制
//! 循环；session 协议演进只改这里。单侧专用的 helper 留在各自文件，但内部
//! 复用这里的循环。

use std::time::{Duration, Instant};

use crate::{
  CommandError, ControlEvent, LocalShell, Session, SessionConfig, SessionEvent, SessionEvents, SessionTarget,
  StartupSize, spawn as session_spawn,
};
use zhimaterm_base::input::KeyInput;
use zhimaterm_terminal::TerminalSnapshot;

/// 等待循环的轮询粒度：到点前每 20ms 醒一次检查（e2e 旧 50ms 与 perf 旧
/// 20ms 统一为紧口径，等待判定只会更细，不会更慢通过）。
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// 本地默认 shell 会话。用例里的终端语义一律在本地验证。
pub fn spawn(columns: usize, lines: usize) -> (Session, SessionEvents) {
  spawn_local(SessionConfig {
    size: StartupSize::Fixed(columns, lines),
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  })
}

/// 按完整配置启动本地会话：走 [`zhimaterm_local::pty::isolate_shell_environment`]
/// 的同一层隔离。直接构造 `SessionConfig` 的用例（回滚、工作目录等）
/// 从这里进，不各自绕过测试环境约束。
pub fn spawn_local(config: SessionConfig) -> (Session, SessionEvents) {
  zhimaterm_local::pty::isolate_shell_environment();
  session_spawn(config)
}

/// 单条按键命令的发送：命令队列有界，长命令连续灌入时等 worker 排空后重试。
/// 只对 [`CommandError::QueueFull`]（背压）重试；`Closed` 是会话终态，立即失败。
pub fn send_key(session: &Session, key: &str, key_char: Option<&str>) {
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    match session.key(KeyInput {
      key: key.to_owned(),
      key_char: key_char.map(str::to_owned),
      control: false,
      alt: false,
      shift: false,
    }) {
      Ok(()) => return,
      Err(CommandError::QueueFull) if Instant::now() < deadline => {
        std::thread::sleep(Duration::from_millis(1));
      }
      Err(error) => panic!("按键被拒：{error}"),
    }
  }
}

/// 逐字符按键输入一行并回车：走与真实按键相同的路径（含 worker 侧编码），
/// 不绕过协议直接写字节。
pub fn type_line(session: &Session, text: &str) {
  for character in text.chars() {
    let text = character.to_string();
    send_key(session, &text, Some(&text));
  }
  send_key(session, "enter", None);
}

/// 会话事件等待循环的唯一实现：超时返回 None；等待中收到的其他事件（含
/// 画面帧）消费掉但不影响后续。新的 wait 变体 = 传一个提取谓词，不要复制循环。
pub fn wait_session_event<T>(
  events: &SessionEvents,
  timeout: Duration,
  mut extract: impl FnMut(SessionEvent) -> Option<T>,
) -> Option<T> {
  let deadline = Instant::now() + timeout;
  smol::block_on(async {
    loop {
      if Instant::now() >= deadline {
        return None;
      }
      if let Some(event) = smol::future::or(events.recv(), async {
        smol::Timer::after(POLL_INTERVAL).await;
        None
      })
      .await
        && let Some(value) = extract(event)
      {
        return Some(value);
      }
    }
  })
}

/// 等一个控制事件；超时返回 None。画面帧会被跳过，但不影响后续事件。
pub fn wait_for_control(events: &SessionEvents, timeout: Duration) -> Option<ControlEvent> {
  wait_session_event(events, timeout, |event| match event {
    SessionEvent::Control(control) => Some(control),
    _ => None,
  })
}

/// 等待第一个满足条件的画面帧；超时返回 None，避免回归时无限等待。
pub fn wait_for_frame(
  events: &SessionEvents,
  timeout: Duration,
  predicate: impl Fn(&TerminalSnapshot) -> bool,
) -> Option<TerminalSnapshot> {
  wait_session_event(events, timeout, move |event| match event {
    SessionEvent::Frame(snapshot) if predicate(&snapshot) => Some(snapshot),
    _ => None,
  })
}

pub fn wait_for_exit(events: &SessionEvents, timeout: Duration) -> Option<crate::SessionExit> {
  wait_session_event(events, timeout, |event| match event {
    SessionEvent::Control(ControlEvent::Exited(exit)) => Some(exit),
    _ => None,
  })
}
