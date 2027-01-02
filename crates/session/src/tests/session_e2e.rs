//! 会话端到端测试：真实 PTY，验证命令/事件协议与全链路行为。
//!
//! 全部为本地会话用例（不需要外部环境，`cargo test` 直接跑）；WSL 用例
//! 仅 Windows 且按 `ZHIMATERM_WSL_DISTRO` 门控。
//!
//! 这些测试覆盖 worker 的所有权边界（输入、滚动、选区、复制、关闭）与终端
//! 查询应答，用真实 PTY 而不是 mock，避免协议与实现脱节。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::support::{
  spawn, spawn_local, type_line, wait_for_control, wait_for_exit, wait_for_frame, wait_session_event,
};
use crate::{
  ControlEvent, ExitReason, LocalShell, PointerShape, Session, SessionConfig, SessionEvent, SessionEvents,
  SessionTarget, StartupSize,
};
use zhimaterm_base::input::{
  CellSide, GestureModifiers, KeyInput, MouseAction, MouseButton, MouseGesture, WheelDirection,
};
use zhimaterm_terminal::{SearchDirection, SearchOutcome, TerminalSnapshot};

/// Windows 查询类用例的探针命令行。ConPTY 的 cooked 输入会把 ESC 序列吞掉
/// （控制台 API 一无所获），PowerShell 也没有 raw 模式；改为调用
/// `zhimaterm-pty-probe` 二进制——它把 stdin 切到 ENABLE_VIRTUAL_TERMINAL_INPUT
/// （Windows 的 `stty raw` 等价物）裸读应答字节，模式与标记见该二进制源码。
/// 注意 conhost 会自行代答部分设备查询（如 DSR），这类用例在 Windows 上
/// 验证的是「查询—应答」回路存在，应答内容仍由模型层单测保证。
/// cargo test 只产出测试 harness，探针的普通二进制缺失时按需补一次构建
/// （增量构建，秒级）。
#[cfg(windows)]
fn pty_probe_command(mode: &str) -> String {
  fn probe_exe() -> std::path::PathBuf {
    // 探针 exe 固定落 target/debug（cargo 普通(bin) 的输出位置）。不能从
    // current_exe 上溯推导：cargo 1.100 起 lib 测试二进制搬进了
    // build/<pkg>/<hash>/out/，两级父目录不再是 target/debug；改从
    // CARGO_MANIFEST_DIR（本仓成员恒在 crates/ 一级下）上溯到 workspace 根。
    let direct = std::path::Path::new(std::env!("CARGO_MANIFEST_DIR"))
      .ancestors()
      .nth(2)
      .expect("workspace 根目录")
      .join("target/debug")
      .join("zhimaterm-pty-probe.exe");
    if direct.is_file() {
      return direct;
    }
    let cargo = std::env::var_os("CARGO").expect("cargo test 会设置 CARGO");
    // -p 钉死探针所在包：按需构建以本 crate 为 cwd，session 没有这个
    // bin，裸 --bin 直接报 no bin target in default-run packages
    let status = std::process::Command::new(cargo)
      .args(["build", "-p", "zhimaterm-local", "--bin", "zhimaterm-pty-probe"])
      .current_dir(std::env!("CARGO_MANIFEST_DIR"))
      .status()
      .expect("按需构建探针应能启动");
    assert!(status.success(), "按需构建探针失败");
    assert!(direct.is_file(), "探针应出现在 {}", direct.display());
    direct
  }
  format!("& '{}' {mode}", probe_exe().display())
}

/// 视口格坐标上的鼠标手势，默认左半格、无修饰键。
fn gesture(action: MouseAction, column: usize, row: usize) -> MouseGesture {
  MouseGesture {
    action,
    column,
    row,
    side: CellSide::Left,
    modifiers: GestureModifiers::default(),
  }
}

/// 在快照视口里定位文本 needle 首次出现的（行, 起始列）。
fn locate_in_snapshot(snapshot: &TerminalSnapshot, needle: &str) -> Option<(usize, usize)> {
  for (row, runs) in snapshot.rows.iter().enumerate() {
    let line: String = runs.iter().map(|run| run.text.as_str()).collect();
    if let Some(column) = line.find(needle) {
      return Some((row, column));
    }
  }
  None
}

/// 收帧直到 quiet 窗口内不再有新帧：ConPTY 在提示符输出时会整帧重绘
/// （2026-12 实测：ESC[2J 清屏会被随后一帧回滚成回显内容），对着定位帧
/// 立刻点击会点在重绘前的坐标上。截止前完成整个 quiet 窗口才返回最新帧；
/// 持续重绘到截止则返回 None，调用方不得拿运动中帧继续定位。
fn wait_for_settled_frame(
  events: &SessionEvents,
  timeout: Duration,
  fallback: Option<TerminalSnapshot>,
) -> Option<TerminalSnapshot> {
  const QUIET_WINDOW: Duration = Duration::from_millis(300);
  let deadline = Instant::now() + timeout;
  let mut latest = fallback;
  loop {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
      return None;
    }
    let wait = remaining.min(QUIET_WINDOW);
    match wait_session_event(events, wait, |event| match event {
      SessionEvent::Frame(snapshot) => Some(snapshot),
      _ => None,
    }) {
      Some(snapshot) => latest = Some(snapshot),
      None if wait == QUIET_WINDOW && Instant::now() < deadline => return latest,
      None => return None,
    }
  }
}

/// 等一次搜索反馈（ADR-015）；超时返回 None。画面帧会被跳过。
fn wait_for_search_result(events: &SessionEvents, timeout: Duration) -> Option<SearchOutcome> {
  wait_session_event(events, timeout, |event| match event {
    SessionEvent::Control(ControlEvent::SearchResult(outcome)) => Some(outcome),
    _ => None,
  })
}

/// 外层 None 表示超时，内层 None 表示 worker 判定“没有选中内容”。
fn wait_for_copy(events: &SessionEvents, timeout: Duration) -> Option<Option<String>> {
  wait_session_event(events, timeout, |event| match event {
    SessionEvent::Control(ControlEvent::SelectionCopied(text)) => Some(text),
    _ => None,
  })
}

/// 等待指针形状事件（程序开关鼠标上报时核心会发)。
fn wait_for_pointer(events: &SessionEvents, timeout: Duration) -> Option<PointerShape> {
  wait_session_event(events, timeout, |event| match event {
    SessionEvent::Control(ControlEvent::Pointer(shape)) => Some(shape),
    _ => None,
  })
}

/// `echo TOKEN` 在 PowerShell/cmd/POSIX 下通用；将命令回显与真实输出分开，
/// 只有独立成行的 sentinel 才算 Shell 已执行输入。
/// 每次调用生成唯一 token，避免命中回滚历史或其他并发用例的输出。
fn wait_for_shell_ready(session: &Session, events: &SessionEvents) {
  const READY_TIMEOUT: Duration = Duration::from_secs(60);
  static NEXT_SENTINEL: AtomicU64 = AtomicU64::new(1);
  let sentinel = format!(
    "zhimaterm-ready-{}-{}",
    std::process::id(),
    NEXT_SENTINEL.fetch_add(1, Ordering::Relaxed)
  );
  type_line(session, &format!("echo {sentinel}"));

  let mut latest = None;
  let mut failure = None;
  let ready = wait_session_event(events, READY_TIMEOUT, |event| match event {
    SessionEvent::Frame(snapshot) => {
      let stdout_line = snapshot
        .rendered_text()
        .lines()
        .any(|line| line.trim() == sentinel.as_str());
      if !stdout_line {
        latest = Some(snapshot);
      }
      stdout_line.then_some(())
    }
    SessionEvent::Control(ControlEvent::Failed(reason)) => {
      failure = Some(reason);
      Some(())
    }
    _ => None,
  });
  let latest_text = latest
    .as_ref()
    .map(TerminalSnapshot::rendered_text)
    .unwrap_or_else(|| "<无画面帧>".to_owned());
  if let Some(reason) = failure {
    panic!("Shell 启动失败，readiness sentinel 未完成：{reason}\n最近画面：\n{latest_text}");
  }
  assert!(
    ready.is_some(),
    "等待 Shell readiness 超时（{READY_TIMEOUT:?}）：`echo {sentinel}` 没有产生独立输出行。最近画面：\n{latest_text}"
  );
}

/// Windows 本地会话默认应启动 PowerShell 而不是 cmd（见 transport::local）。
#[test]
#[cfg(windows)]
fn local_session_starts_powershell_by_default() {
  let (session, events) = spawn(80, 24);
  let prompt = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.rendered_text().contains("PS ")
  });
  assert!(prompt.is_some(), "默认 Shell 应是 PowerShell（PS 提示符）");

  session.close();
}

/// 设置指定的 Shell 与工作目录（ADR-036）：以登录 Shell 语义启动，且 cwd
/// 真的生效——`pwd` 必须落在配置目录而不是 home。
#[test]
#[cfg(unix)]
fn configured_shell_and_workdir_take_effect() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-workdir-{}", std::process::id()));
  std::fs::create_dir_all(&dir).expect("建临时工作目录");
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::Fixed(80, 24),
    target: SessionTarget::Local {
      shell: LocalShell::Program {
        program: std::path::PathBuf::from("/bin/sh"),
        cwd: Some(dir.clone()),
      },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  wait_for_shell_ready(&session, &events);
  type_line(&session, "pwd");

  let expected = dir.to_string_lossy().into_owned();
  let output = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.rendered_text().contains(&expected)
  });
  assert!(output.is_some(), "pwd 应输出配置的工作目录：{expected}");

  session.close();
  let _ = std::fs::remove_dir_all(&dir);
}

/// 回滚持久化（ADR-039）：上次会话的可见输出在下次会话里恢复，
/// 新旧内容之间有一条分界行。
#[test]
fn local_scrollback_is_restored_by_the_next_session() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-scrollback-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let path = dir.join("7.log");

  let spawn_with = |path: std::path::PathBuf| {
    spawn_local(SessionConfig {
      size: StartupSize::Fixed(80, 24),
      target: SessionTarget::Local {
        shell: LocalShell::Default { cwd: None },
      },
      backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
      history: 10_000,
      scrollback: Some(path),
      number: 0,
      agent_record: None,
      cwd_integration: false,
    })
  };

  let scheme = zhimaterm_base::theme::default_theme().scheme;
  let output_visible = |snapshot: &TerminalSnapshot| {
    snapshot
      .rows
      .iter()
      .flatten()
      .any(|run| run.text == "scrollback-probe-4321" && run.foreground == scheme.ansi[1] && run.bold)
      && snapshot
        .rows
        .iter()
        .flatten()
        .any(|run| run.text == "truecolor-probe" && run.foreground == 0x123456)
  };

  let (session, events) = spawn_with(path.clone());
  wait_for_shell_ready(&session, &events);
  // Windows 分支同 restored_scrollback_opens_at_the_delivered_size：用
  // PowerShell 的 $e 原生拼 ESC。PATH 上的 printf 是外部环境依赖（scoop 装
  // 的 git 不带 usr\bin），AGENTS.md 约定内联测试不依赖外部环境。
  #[cfg(windows)]
  let probe =
    r##"$e=[char]27; Write-Output "$e[1;31mscrollback-probe-4321$e[0m $e[38;2;18;52;86mtruecolor-probe$e[0m""##;
  #[cfg(not(windows))]
  let probe = "printf '\\033[1;31mscrollback-probe-4321\\033[0m \\033[38;2;18;52;86mtruecolor-probe\\033[0m\n'";
  type_line(&session, probe);
  // 必须等到命令真正执行后的彩色输出，而不是刚敲下的命令行回显：
  // 后者也含探针文本，提前 close 会把输出行漏在回滚文件之外。
  wait_for_frame(&events, Duration::from_secs(10), |snapshot| output_visible(snapshot))
    .expect("彩色输出应出现在画面上");
  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应结束");

  // 退出路径写文件：等到**彩色输出行**落盘，而不是命令行回显里的探针文本。
  // 最终写发生在 Exited 之后，早一拍的 idle 写里只有命令行回显。
  let marker = r#"{"text":"scrollback-probe-4321","foreground":2,"bold":true}"#;
  let deadline = Instant::now() + Duration::from_secs(5);
  let saved = loop {
    if let Ok(text) = std::fs::read_to_string(&path)
      && text.contains(marker)
    {
      break text;
    }
    assert!(Instant::now() < deadline, "退出后应写出彩色回滚");
    std::thread::sleep(Duration::from_millis(50));
  };
  assert!(saved.starts_with("#zhimaterm-scrollback v2"), "回滚文件应有版本头");
  assert!(!saved.contains('\u{1b}'), "回滚文件不能含裸转义序列");

  // 新会话读回：内容进滚动历史，当前屏幕保持干净（提示符从顶部开始）
  let (session, events) = spawn_with(path.clone());
  let restored = wait_for_frame(&events, Duration::from_secs(10), |snapshot| snapshot.history_size > 0)
    .expect("恢复内容应进入滚动历史");
  assert!(
    !restored.rendered_text().contains("scrollback-probe-4321"),
    "恢复内容不应钉在当前屏幕上：{}",
    restored.rendered_text()
  );

  // 搜索结果与彩色帧可能任意顺序到达：在同一个等待里收齐两者。先等结果
  // 再等帧会漏掉先到的帧——空闲会话不会重发同一帧。
  session
    .search("scrollback-probe-4321", false, SearchDirection::Forward)
    .expect("搜索命令应被接受");
  let mut search_matched = false;
  let mut scrolled: Option<TerminalSnapshot> = None;
  let ready = wait_session_event(&events, Duration::from_secs(10), |event| {
    match event {
      SessionEvent::Control(ControlEvent::SearchResult(outcome)) => {
        search_matched = matches!(outcome, SearchOutcome::Matched { .. });
      }
      SessionEvent::Frame(snapshot) => {
        let restored_colors = snapshot.rendered_text().contains("上次会话结束于") && output_visible(&snapshot);
        if restored_colors {
          scrolled = Some(snapshot);
        }
      }
      _ => {}
    }
    (search_matched && scrolled.is_some()).then_some(())
  });
  assert!(ready.is_some(), "超时：应收到搜索结果与带颜色的历史帧");
  assert!(search_matched, "旧输出应能被搜到");

  // 全彩恢复（ADR-040）：红字与真彩色都按上次看到的样子回来
  let scrolled = scrolled.expect("滚回历史后应看到旧输出、分界行与恢复的颜色");
  let runs: Vec<_> = scrolled.rows.iter().flatten().collect();
  let red = runs
    .iter()
    .find(|run| run.text == "scrollback-probe-4321")
    .expect("历史里应有红色探针输出");
  assert_eq!(red.foreground, scheme.ansi[1], "红色应保留");
  assert!(red.bold, "粗体应保留");

  let truecolor = runs
    .iter()
    .find(|run| run.text == "truecolor-probe")
    .expect("历史里应有真彩色探针输出");
  assert_eq!(truecolor.foreground, 0x123456, "真彩色应原样保留");

  session.close();
  let _ = std::fs::remove_dir_all(&dir);
}

/// 尺寸就绪再开工（ADR-046）：恢复格等 UI 上报的真实行列后才 open/建模型/
/// 灌回滚。此前恢复固定发生在 spawn 兜底尺寸上、靠后续 resize 修正——行高
/// 一变高，恢复内容就被屏幕扩张吸回可见区，钉在当前屏幕顶部。
#[test]
fn restored_scrollback_opens_at_the_delivered_size() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-scrollback-size-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let path = dir.join("9.log");

  let scheme = zhimaterm_base::theme::default_theme().scheme;
  let output_visible = |snapshot: &TerminalSnapshot| {
    snapshot
      .rows
      .iter()
      .flatten()
      .any(|run| run.text == "size-probe-4321" && run.foreground == scheme.ansi[1] && run.bold)
  };

  // 上次会话跑在 120 列
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::Fixed(120, 40),
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: Some(path.clone()),
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  wait_for_shell_ready(&session, &events);
  // PowerShell 5.1 给原生 exe 传无空格参数会剥掉反斜杠，printf 的转义直接
  // 失效（PATH 上有 GNU printf 也救不回来）；Windows 分支用 $e 拼 ESC 原生
  // 输出彩色标记，不依赖 PATH。
  #[cfg(windows)]
  let probe = r##"$e=[char]27; Write-Output "$e[1;31msize-probe-4321$e[0m""##;
  #[cfg(not(windows))]
  let probe = "printf '\\033[1;31msize-probe-4321\\033[0m\n'";
  type_line(&session, probe);
  wait_for_frame(&events, Duration::from_secs(10), output_visible).expect("探针输出应出现在画面上");
  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应结束");
  let marker = r#"{"text":"size-probe-4321","foreground":2,"bold":true}"#;
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    if std::fs::read_to_string(&path)
      .map(|text| text.contains(marker))
      .unwrap_or(false)
    {
      break;
    }
    assert!(Instant::now() < deadline, "退出后应写出彩色回滚");
    std::thread::sleep(Duration::from_millis(50));
  }

  // 新会话以「等真实尺寸」模式启动，spawn 后立刻上报真实行列
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::AwaitLayout { fallback: (96, 30) },
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: Some(path),
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  session.resize(120, 40, 8, 16).expect("发送 resize");
  let first = wait_for_frame(&events, Duration::from_secs(10), |snapshot| snapshot.history_size > 0)
    .expect("恢复内容应进入滚动历史");
  assert_eq!(first.columns, 120, "恢复应发生在上报的真实宽度上，而不是兜底宽度");
  assert!(
    !first.rendered_text().contains("size-probe-4321"),
    "恢复内容不应被后续 resize 吸回可见屏幕：{}",
    first.rendered_text()
  );

  session.close();
  let _ = std::fs::remove_dir_all(&dir);
}

/// ghostty 本地会话的快照落盘与恢复（RS-01/RS-03/RS-06/07/08 的 e2e 半边）：
/// 配置路径按命名契约给 `.log`，worker 为 ghostty 换写 `<编号>.snapshot`；
/// 退出补写最后一屏（RS-03）；重启后旧内容进历史区、视口干净（RS-07），
/// Windows 的 ConPTY 开机清屏不冲掉恢复的历史（RS-08）。
#[test]
fn ghostty_snapshot_is_written_on_exit_and_restored() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-snapshot-e2e-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let configured = dir.join("11.log");
  let snapshot_file = dir.join("11.snapshot");

  let spawn_ghostty = |path: std::path::PathBuf| {
    spawn_local(SessionConfig {
      size: StartupSize::Fixed(80, 24),
      target: SessionTarget::Local {
        shell: LocalShell::Default { cwd: None },
      },
      backend: zhimaterm_terminal::backend::BackendKind::Ghostty,
      history: 10_000,
      scrollback: Some(path),
      number: 0,
      agent_record: None,
      cwd_integration: false,
    })
  };

  let scheme = zhimaterm_base::theme::default_theme().scheme;
  let output_visible = |snapshot: &TerminalSnapshot| {
    snapshot
      .rows
      .iter()
      .flatten()
      .any(|run| run.text == "snapshot-probe-4321" && run.foreground == scheme.ansi[1] && run.bold)
  };

  // 上一个会话：彩色探针输出后退出
  let (session, events) = spawn_ghostty(configured.clone());
  wait_for_shell_ready(&session, &events);
  #[cfg(windows)]
  let probe = r##"$e=[char]27; Write-Output "$e[1;31msnapshot-probe-4321$e[0m""##;
  #[cfg(not(windows))]
  let probe = "printf '\\033[1;31msnapshot-probe-4321\\033[0m\n'";
  type_line(&session, probe);
  wait_for_frame(&events, Duration::from_secs(10), output_visible).expect("探针输出应出现在画面上");
  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应结束");

  // 退出补写（RS-03）：等到 <编号>.snapshot 出现；配置的 .log 不应存在
  let deadline = Instant::now() + Duration::from_secs(5);
  let saved = loop {
    if let Ok(bytes) = std::fs::read(&snapshot_file) {
      break bytes;
    }
    assert!(Instant::now() < deadline, "退出后应写出 <编号>.snapshot");
    std::thread::sleep(Duration::from_millis(50));
  };
  assert!(!configured.exists(), "ghostty 会话不写 .log（RS-17 互斥）");
  let header_end = saved.iter().position(|&byte| byte == b'\n').expect("快照应有首行");
  assert!(
    String::from_utf8_lossy(&saved[..header_end]).starts_with("#zhimaterm-snapshot v1 lib="),
    "落盘的是核心快照格式（RS-01）"
  );

  // 新会话：恢复——探针进历史区，视口干净；历史里找得到分界行与探针
  let (session, events) = spawn_ghostty(configured.clone());
  let restored = wait_for_frame(&events, Duration::from_secs(10), |snapshot| snapshot.history_size > 0)
    .expect("恢复内容应进入滚动历史");
  assert!(
    !restored.rendered_text().contains("snapshot-probe-4321"),
    "恢复内容不应钉在当前屏幕上：{}",
    restored.rendered_text()
  );

  // 回看历史：分界行是历史最末一行，探针贴在推入的整屏内容里；回看约一屏
  // 让两者同框（ConPTY 开机清屏后依然在，RS-08）
  let wheel = |count: i32| MouseGesture {
    action: MouseAction::Wheel(WheelDirection::Up, count),
    column: 0,
    row: 0,
    side: CellSide::Left,
    modifiers: GestureModifiers::default(),
  };
  session.mouse(wheel(24)).expect("mouse accepted");
  let scrolled = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.rendered_text().contains("上次会话结束于") && snapshot.rendered_text().contains("snapshot-probe-4321")
  })
  .expect("滚回历史后应看到分界行与恢复的探针");
  let runs: Vec<_> = scrolled.rows.iter().flatten().collect();
  let red = runs
    .iter()
    .find(|run| run.text == "snapshot-probe-4321")
    .expect("历史里应有探针输出");
  assert_eq!(red.foreground, scheme.ansi[1], "颜色应保留");
  assert!(red.bold, "粗体应保留");

  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应结束");
  let _ = std::fs::remove_dir_all(&dir);
}

/// 迟到的尺寸上报（ADR-049）：兜底尺寸开工的会话不灌回滚——空窗跨过空闲
/// 写回周期也不得覆盖回滚文件；首个 Resize（真实尺寸）到达才灌入，恢复
/// 契约（内容进历史、视口干净）在那一刻成立，不被任何后续 resize 破坏。
#[test]
fn restored_scrollback_waits_for_a_late_resize() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-scrollback-late-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let path = dir.join("10.log");

  let scheme = zhimaterm_base::theme::default_theme().scheme;
  let output_visible = |snapshot: &TerminalSnapshot| {
    snapshot
      .rows
      .iter()
      .flatten()
      .any(|run| run.text == "late-probe-4321" && run.foreground == scheme.ansi[1] && run.bold)
  };

  // 上次会话跑在 120 列
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::Fixed(120, 40),
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: Some(path.clone()),
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  wait_for_shell_ready(&session, &events);
  // 同 restored_scrollback_opens_at_the_delivered_size 的平台分支
  #[cfg(windows)]
  let probe = r##"$e=[char]27; Write-Output "$e[1;31mlate-probe-4321$e[0m""##;
  #[cfg(not(windows))]
  let probe = "printf '\\033[1;31mlate-probe-4321\\033[0m\n'";
  type_line(&session, probe);
  wait_for_frame(&events, Duration::from_secs(10), output_visible).expect("探针输出应出现在画面上");
  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应结束");
  let marker = r#"{"text":"late-probe-4321","foreground":2,"bold":true}"#;
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    if std::fs::read_to_string(&path)
      .map(|text| text.contains(marker))
      .unwrap_or(false)
    {
      break;
    }
    assert!(Instant::now() < deadline, "退出后应写出彩色回滚");
    std::thread::sleep(Duration::from_millis(50));
  }
  let saved_before = std::fs::read(&path).unwrap();

  // 新会话兜底开工（超过启动等待上限都不上报尺寸），空窗跨过 2 秒空闲
  // 写回周期：未灌入的模型不能把上一份回滚抹成空屏
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::AwaitLayout { fallback: (96, 30) },
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: Some(path.clone()),
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  std::thread::sleep(Duration::from_millis(2_800));
  assert_eq!(
    std::fs::read(&path).unwrap(),
    saved_before,
    "未灌入前回滚文件不得被覆盖"
  );

  // 首个 Resize（真实尺寸）到达：内容按真实宽度灌入历史，视口干净
  session.resize(120, 40, 8, 16).expect("发送 resize");
  let frame = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.history_size > 0 && snapshot.columns == 120
  })
  .expect("首个 Resize 后恢复内容应进入滚动历史");
  assert!(
    !frame.rendered_text().contains("late-probe-4321"),
    "恢复内容不应钉在当前屏幕：{}",
    frame.rendered_text()
  );

  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应结束");
  let _ = std::fs::remove_dir_all(&dir);
}

/// UX-43 的本地半边：alacritty 会话的 JumpMark 无动作——命令被接受，
/// 但视口不动、不置脏（静默会话无新帧）。ghostty 半边（有动作）需
/// macOS / Linux 本地会话验收：Windows 本地 ConPTY 不转发程序输出的
/// OSC 序列（与 ADR-065 的 APC 同源），OSC 133 到不了核心。
#[test]
fn alacritty_jump_mark_is_a_noop_through_the_session() {
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::Fixed(80, 24),
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  wait_for_shell_ready(&session, &events);
  #[cfg(windows)]
  let filler = "for ($i=0; $i -lt 40; $i++) { Write-Output \"still-$i\" }";
  #[cfg(not(windows))]
  let filler = "for i in $(seq 0 39); do echo \"still-$i\"; done";
  type_line(&session, filler);
  wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.rendered_text().contains("still-39")
  })
  .expect("输出应上屏");
  session
    .mouse(MouseGesture {
      action: MouseAction::Wheel(WheelDirection::Up, 40),
      column: 0,
      row: 0,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    })
    .expect("mouse accepted");
  let scrolled = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.rendered_text().contains("still-0")
  })
  .expect("滚轮应先回看历史");
  // 等画面静默：启动期残余输出不该算进「无动作」的判定窗
  wait_for_settled_frame(&events, Duration::from_secs(3), Some(scrolled)).expect("JumpMark 判定前画面应静默");

  session
    .jump_mark(zhimaterm_terminal::MarkDirection::Previous)
    .expect("命令应被接受");
  let quiet = wait_session_event(&events, Duration::from_millis(500), Some);
  assert!(quiet.is_none(), "alacritty 的 JumpMark 不应有任何动作");
  session.close();
}

/// UX-10/14/15/16 的 e2e（worker 半边）：链接目录来自会话启动目录，悬停
/// 解析出的相对路径经 HoveredLink 上报并去重——同处再悬停不重发，换到
/// 空白处 None 也要发。
#[test]
fn hover_cell_reports_relative_links_from_the_startup_directory() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-hover-e2e-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(dir.join("a.txt"), "x").unwrap();

  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::Fixed(80, 24),
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: Some(dir.clone()) },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  wait_for_shell_ready(&session, &events);
  #[cfg(windows)]
  let line = "Write-Output \"see a.txt here\"";
  #[cfg(not(windows))]
  let line = "echo \"see a.txt here\"";
  type_line(&session, line);
  let settled = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    snapshot.rendered_text().contains("see a.txt here")
  })
  .expect("输出行应上屏");
  // 从底往上找：命令回显行也含 "a.txt"，但它引号里的 token 是一个整体
  //（"see a.txt here"），悬停语义会把它当一个不存在的文件名——悬停的
  // 必须是输出行
  let (row, column) = settled
    .rows
    .iter()
    .enumerate()
    .rev()
    .find_map(|(row, runs)| {
      let line_text: String = runs.iter().map(|run| run.text.as_str()).collect();
      line_text.find("a.txt").map(|column| (row, column))
    })
    .expect("输出行应在画面上");

  // 首次悬停：报出 FilePath 链接（目录来自启动目录）
  session.hover_cell(column, row);
  let report = wait_session_event(&events, Duration::from_secs(10), |event| match event {
    SessionEvent::Control(ControlEvent::HoveredLink(report)) => Some(report),
    _ => None,
  })
  .expect("首次悬停应报链接");
  assert_eq!(report.cell, (column, row), "回报必须带回查询格");
  let Some(zhimaterm_terminal::TerminalLink::FilePath { path, .. }) = &report.link else {
    panic!("相对路径应是 FilePath：{:?}", report.link);
  };
  assert_eq!(path.as_ref(), "a.txt");

  // 同处再悬停：去重，不重发（静默会话连帧都不会有）
  session.hover_cell(column, row);
  let duplicate = wait_session_event(&events, Duration::from_millis(500), |event| match event {
    SessionEvent::Control(ControlEvent::HoveredLink(_)) => Some(()),
    _ => None,
  });
  assert!(duplicate.is_none(), "同一结果不应重发");

  // 换到行尾空白：None 也要发（从「是链接」变「不是链接」）
  session.hover_cell(column + 20, row);
  let none = wait_session_event(&events, Duration::from_secs(10), |event| match event {
    SessionEvent::Control(ControlEvent::HoveredLink(report)) if report.link.is_none() => Some(report.cell),
    _ => None,
  });
  assert_eq!(none, Some((column + 20, row)), "移出链接应报 None 并携带新格");
  session.close();
  let _ = std::fs::remove_dir_all(&dir);
}

/// 工作目录上报（ADR-039）：新输出后采样 shell 的 cwd，`cd` 后上报新目录。
/// Windows 用 cmd 验证「cd → PEB 采集 → 上报」管线：PowerShell 的
/// Set-Location 不落进程 cwd（平台边界，见 ADR-039），换 shell 才测得了
/// 目录变化的路径。
#[test]
fn local_cwd_changes_are_reported_for_workspace_persistence() {
  // 工作目录采样与回滚记录解耦（ADR-039 2026-11-25 修订）：不挂回滚文件
  // 也照常上报，关掉「关闭后恢复会话内容」不能连带丢 cwd
  #[cfg(windows)]
  let (shell, change_dir, expected) = (
    LocalShell::Program {
      program: "cmd.exe".into(),
      cwd: None,
    },
    "cd /d %TEMP%",
    std::env::temp_dir(),
  );
  #[cfg(not(windows))]
  let (shell, change_dir, expected) = (
    LocalShell::Default { cwd: None },
    "cd /tmp && pwd",
    std::path::PathBuf::from("/tmp"),
  );
  let (session, events) = spawn_local(SessionConfig {
    size: StartupSize::Fixed(80, 24),
    target: SessionTarget::Local { shell },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    // 记录关掉（不挂回滚文件）也必须照常上报 cwd
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });
  let first = wait_session_event(&events, Duration::from_secs(10), |event| match event {
    SessionEvent::Control(ControlEvent::CwdChanged(path)) => Some(path),
    _ => None,
  });
  assert!(first.is_some(), "启动后应上报一次工作目录");

  wait_for_shell_ready(&session, &events);
  type_line(&session, change_dir);
  let moved = wait_session_event(&events, Duration::from_secs(12), |event| match event {
    SessionEvent::Control(ControlEvent::CwdChanged(path)) => Some(path),
    _ => None,
  });
  let moved = moved.expect("cd 后应上报新工作目录");
  assert_eq!(
    std::fs::canonicalize(&moved).expect("上报的目录应存在"),
    std::fs::canonicalize(&expected).expect("目标目录应存在"),
    "上报的应是 cd 之后的目录"
  );
  session.close();
}

#[test]
fn local_session_accepts_input_and_reports_shell_output() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // 同上：PowerShell 内建输出，不依赖 PATH printf。
  #[cfg(windows)]
  type_line(&session, "Write-Output 'zhimaterm-local-session-ready'");
  #[cfg(not(windows))]
  type_line(&session, "printf 'zhimaterm-local-session-ready\n'");

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("zhimaterm-local-session-ready")
  });
  assert!(output.is_some(), "应看到 Shell 输出");

  session.close();
  let exit = wait_for_exit(&events, Duration::from_secs(5)).expect("应收到会话关闭终态");
  assert_eq!(exit.description, "会话已关闭");
  assert_eq!(exit.reason, ExitReason::Closed);
}

/// 关闭二次确认的前台探针（验收需求）：本地会话必须把探针经控制事件交给 UI，
/// 前台跑子程序时为 busy，回到提示符后恢复空闲——关闭确认据此拦截关格。
#[cfg(unix)]
#[test]
fn foreground_probe_reaches_the_ui_and_tracks_child_programs() {
  let (session, events) = spawn(80, 24);
  let mut probe = None;
  let deadline = Instant::now() + Duration::from_secs(10);
  while probe.is_none() && Instant::now() < deadline {
    match wait_for_control(&events, Duration::from_secs(2)) {
      Some(ControlEvent::ForegroundProbeReady(ready)) => probe = Some(ready),
      Some(ControlEvent::Failed(reason)) => panic!("会话启动失败：{reason}"),
      _ => {}
    }
  }
  let probe = probe.expect("本地会话应发出 ForegroundProbeReady");

  wait_for_shell_ready(&session, &events);
  type_line(&session, "sleep 3");
  let deadline = Instant::now() + Duration::from_secs(10);
  while !probe.busy() && Instant::now() < deadline {
    std::thread::sleep(Duration::from_millis(20));
  }
  assert!(probe.busy(), "子程序在前台运行时探针应报告 busy");

  let deadline = Instant::now() + Duration::from_secs(10);
  while probe.busy() && Instant::now() < deadline {
    std::thread::sleep(Duration::from_millis(20));
  }
  assert!(!probe.busy(), "子程序结束后探针应恢复空闲");

  session.close();
  wait_for_exit(&events, Duration::from_secs(10)).expect("会话应正常结束");
}

#[test]
fn scroll_uses_history_and_user_input_returns_to_output() {
  let (session, events) = spawn(40, 4);
  wait_for_shell_ready(&session, &events);
  // 刷屏命令按平台取默认 Shell 的原生写法；「echo back-to-bottom」两家通用
  #[cfg(windows)]
  let flood = r#"1..10 | ForEach-Object { Write-Output "line-$_" }"#;
  #[cfg(not(windows))]
  let flood = "for i in 1 2 3 4 5 6 7 8 9 10; do echo line-$i; done";
  type_line(&session, flood);

  let latest = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("line-10")
  });
  let latest = latest.expect("应看到 Shell 输出");
  assert_eq!(latest.display_offset, 0);
  assert!(latest.history_size > 0, "输出应进入滚动历史");

  session
    .mouse(gesture(MouseAction::Wheel(WheelDirection::Up, 3), 0, 0))
    .expect("mouse accepted");
  let scrolled = wait_for_frame(&events, Duration::from_secs(3), |snapshot| snapshot.display_offset > 0);
  assert!(scrolled.is_some(), "滚动命令应产生回看视图");
  // 回看后视口内容必须是更早的行，而不是最新输出
  assert!(scrolled.unwrap().rendered_text().contains("line-"));

  session
    .mouse(gesture(MouseAction::Wheel(WheelDirection::Up, 10_000), 0, 0))
    .expect("mouse accepted");
  let top = wait_for_frame(&events, Duration::from_secs(3), |snapshot| snapshot.display_offset > 0);
  assert!(top.is_some(), "持续滚动应停留在历史顶部");

  type_line(&session, "echo back-to-bottom");
  let followed = wait_for_frame(&events, Duration::from_secs(3), |snapshot| snapshot.display_offset == 0);
  assert!(followed.is_some(), "输入后视口应回到最新输出");

  session.close();
}

/// 搜索走命令/事件协议（ADR-015）：历史里的命中进视口、帧里带高亮、
/// 结果经控制事件如实回报；无匹配与关闭搜索条都清掉高亮。
#[test]
fn search_reaches_scrollback_and_reports_highlight_in_frames() {
  let (session, events) = spawn(40, 4);
  wait_for_shell_ready(&session, &events);
  #[cfg(windows)]
  let flood = r#"1..10 | ForEach-Object { Write-Output "line-$_" }"#;
  #[cfg(not(windows))]
  let flood = "for i in 1 2 3 4 5 6 7 8 9 10; do echo line-$i; done";
  type_line(&session, flood);

  let latest = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("line-10")
  })
  .expect("应看到 Shell 输出");
  assert!(latest.history_size > 0, "输出应进入滚动历史");

  // PS 提示符与 ConPTY 重绘在 flood 之后仍有尾流；带着运动中的视口搜索，
  // 高亮坐标会被 follow_output 的回底帧冲掉（实测高亮行与内容错位）。
  // 等画面静默再搜，高亮帧才稳定。
  wait_for_settled_frame(&events, Duration::from_secs(3), Some(latest)).expect("搜索前画面应在截止前静默");

  session
    .search("line-3", false, SearchDirection::Forward)
    .expect("搜索命令应被接受");
  let outcome = wait_for_search_result(&events, Duration::from_secs(3));
  assert!(
    matches!(outcome, Some(SearchOutcome::Matched { .. })),
    "历史内容应命中：{outcome:?}"
  );

  let highlighted = wait_for_frame(&events, Duration::from_secs(3), |snapshot| {
    snapshot.search_highlight.is_some()
  })
  .expect("命中帧应带高亮");
  let highlight = highlighted.search_highlight.as_ref().expect("刚断言存在");
  let row_text = highlighted.rows[highlight.row]
    .iter()
    .map(|run| run.text.as_str())
    .collect::<String>();
  assert!(row_text.contains("line-3"), "高亮应落在命中行：{row_text}");

  // 无匹配如实回报，高亮随之清掉（队列里此前的帧都带高亮，等到无高亮帧即新帧）
  session
    .search("no-such-needle", false, SearchDirection::Forward)
    .expect("搜索命令应被接受");
  let outcome = wait_for_search_result(&events, Duration::from_secs(3));
  assert!(
    matches!(outcome, Some(SearchOutcome::NoMatch)),
    "无匹配应如实回报：{outcome:?}"
  );
  let cleared = wait_for_frame(&events, Duration::from_secs(3), |snapshot| {
    snapshot.search_highlight.is_none()
  });
  assert!(cleared.is_some(), "无匹配后帧里不应有高亮");

  // 关闭搜索条清高亮
  session
    .search("line-5", false, SearchDirection::Forward)
    .expect("搜索命令应被接受");
  let outcome = wait_for_search_result(&events, Duration::from_secs(3));
  assert!(matches!(outcome, Some(SearchOutcome::Matched { .. })));
  session.clear_search();
  let cleared = wait_for_frame(&events, Duration::from_secs(3), |snapshot| {
    snapshot.search_highlight.is_none()
  });
  assert!(cleared.is_some(), "关闭搜索条后帧里不应有高亮");

  session.close();
}

#[test]
fn selection_copy_round_trips_through_the_worker() {
  let (session, events) = spawn(40, 4);
  wait_for_shell_ready(&session, &events);
  // 40 列视口里 printf 命令的回显会把探针词折断（contains 匹配不上回显），
  // 必须等真实输出；Windows 无 PATH printf，用内建输出。
  #[cfg(windows)]
  type_line(&session, "Write-Output 'zhimaterm-copy-me'");
  #[cfg(not(windows))]
  type_line(&session, "printf 'zhimaterm-copy-me\n'");
  assert!(
    wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("zhimaterm-copy-me")
    })
    .is_some(),
    "应看到待复制的 Shell 输出"
  );

  // 覆盖整个视口，确保选到输出行
  session
    .mouse(gesture(
      MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      },
      0,
      0,
    ))
    .expect("mouse accepted");
  session
    .mouse(MouseGesture {
      action: MouseAction::Motion(Some(MouseButton::Left)),
      column: 39,
      row: 3,
      side: CellSide::Right,
      modifiers: GestureModifiers::default(),
    })
    .expect("mouse accepted");
  session.copy_selection().expect("copy accepted");

  let copied = wait_for_copy(&events, Duration::from_secs(3));
  let copied = copied.expect("应收到复制结果");
  let text = copied.expect("整屏选中后应有内容");
  assert!(text.contains("zhimaterm-copy-me"), "复制内容不完整：{text}");

  // 单击未形成范围时，worker 必须回“没有选中内容”而不是空串
  session
    .mouse(gesture(
      MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      },
      2,
      0,
    ))
    .expect("mouse accepted");
  session
    .mouse(gesture(MouseAction::Release(MouseButton::Left), 2, 0))
    .expect("mouse accepted");
  session.copy_selection().expect("copy accepted");
  assert_eq!(wait_for_copy(&events, Duration::from_secs(3)), Some(None));

  session.close();
}

/// 启动阶段就失败的会话必须把失败报出来。
///
/// 这条曾经真的坏了：失败时一帧画面都没发过，画面通道先关闭，
/// 而事件流用 `or` 同时等两路，关闭的一路每次立刻返回 None，把控制通道里的
/// 失败事件永久挡在后面——界面只会一直停在"正在启动"。
#[test]
fn failed_startup_reports_the_reason_instead_of_hanging() {
  // 不存在的可执行文件：PTY 创建立刻失败，走的就是"启动阶段失败"这条路
  #[cfg(windows)]
  let missing = std::path::PathBuf::from(r"C:\does-not-exist\zhimaterm-no-such-shell.exe");
  #[cfg(not(windows))]
  let missing = std::path::PathBuf::from("/usr/bin/zhimaterm-no-such-shell-for-test");
  let (session, events) = crate::spawn(SessionConfig {
    size: StartupSize::Fixed(80, 24),
    target: SessionTarget::Local {
      shell: LocalShell::Program {
        program: missing,
        cwd: None,
      },
    },
    backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
    history: 10_000,
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  });

  match wait_for_control(&events, Duration::from_secs(10)) {
    Some(ControlEvent::Failed(message)) => {
      assert!(message.contains("PTY"), "失败原因要说清是启动问题：{message}");
    }
    Some(ControlEvent::Started) => panic!("启动失败时不应该报告会话已启动"),
    _ => panic!("启动失败必须报出来，不能只是不响"),
  }

  session.close();
}

/// 多个会话必须各自独立：在其中一个里输入不能影响另一个的状态。
/// 用户 `exit` 之后会话要报"正常结束"：应用据此自动关掉这个 tab。
/// 一旦这里报成 `Failed`，会话会被当成连接失败留在窗口里。
#[test]
fn exiting_the_shell_reports_a_clean_exit() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  type_line(&session, "exit");

  let deadline = Instant::now() + Duration::from_secs(20);
  loop {
    assert!(Instant::now() < deadline, "等不到会话结束事件");
    let Some(event) = wait_for_control(&events, Duration::from_secs(5)) else {
      continue;
    };
    match event {
      ControlEvent::Exited(exit) => {
        assert!(!exit.description.is_empty(), "结束事件应带上给用户看的说明");
        // 用户 exit 不属于断线：归类错了结束文案与关闭确认分类都会失真
        assert_eq!(exit.reason, ExitReason::ShellExit, "shell 正常退出应归类为 ShellExit");
        break;
      }
      ControlEvent::Failed(reason) => {
        panic!("正常退出被报成失败，tab 会留下来：{reason}")
      }
      _ => {}
    }
  }
  session.close();
}

#[test]
fn sessions_keep_independent_state() {
  let (first, first_events) = spawn(40, 6);
  let (second, second_events) = spawn(40, 6);
  wait_for_shell_ready(&first, &first_events);
  wait_for_shell_ready(&second, &second_events);

  #[cfg(windows)]
  type_line(&first, "Write-Output 'ONLY-FIRST'");
  #[cfg(not(windows))]
  type_line(&first, r#"printf 'ONLY-%s\n' FIRST"#);
  assert!(
    wait_for_frame(&first_events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("ONLY-FIRST")
    })
    .is_some(),
    "第一个会话应有输出"
  );

  #[cfg(windows)]
  type_line(&second, "Write-Output 'ONLY-SECOND'");
  #[cfg(not(windows))]
  type_line(&second, r#"printf 'ONLY-%s\n' SECOND"#);
  let second_frame = wait_for_frame(&second_events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("ONLY-SECOND")
  })
  .expect("第二个会话应有输出");
  assert!(
    !second_frame.rendered_text().contains("ONLY-FIRST"),
    "第二个会话不应看到第一个会话的输出：{}",
    second_frame.rendered_text()
  );

  // 关闭其中一个，另一个继续可用
  first.close();
  #[cfg(windows)]
  type_line(&second, "Write-Output 'STILL-ALIVE'");
  #[cfg(not(windows))]
  type_line(&second, r#"printf 'STILL-%s\n' ALIVE"#);
  assert!(
    wait_for_frame(&second_events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("STILL-ALIVE")
    })
    .is_some(),
    "关闭一个会话不应影响另一个"
  );

  second.close();
}

/// 双击要按词选中/// 双击要按词选中：平台给出 click_count=2，worker 用语义选区取词。
#[test]
fn double_click_selects_the_word_under_the_pointer() {
  let (session, events) = spawn(40, 4);
  wait_for_shell_ready(&session, &events);
  // ConPTY 会把 ESC[2J 的清屏效果在随后一帧回滚（整帧重绘为回显内容），
  // 清屏定位不可依赖：探针输出纯文本，等画面静默后在最新帧里定位词的
  // 真实坐标再双击。回显里完整词被 40 列折行截断，定位命中的必是输出行。
  #[cfg(windows)]
  type_line(&session, "Write-Output 'alpha beta gamma'");
  #[cfg(not(windows))]
  type_line(&session, r#"printf '\033[2J\033[Halpha beta %s\n' gamma"#);
  let first = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("alpha beta gamma")
  })
  .expect("应有可点击的文本");
  let frame = wait_for_settled_frame(&events, Duration::from_secs(3), Some(first)).expect("应等到静默帧");
  let (row, column) = locate_in_snapshot(&frame, "alpha beta gamma").expect("静默帧里应有探针文本");

  // "beta" 从探针文本起始列 +6 起（alpha 5 字符 + 1 空格）
  session
    .mouse(gesture(
      MouseAction::Press {
        button: MouseButton::Left,
        click_count: 2,
      },
      column + 6,
      row,
    ))
    .expect("mouse accepted");
  session.copy_selection().expect("copy accepted");

  let copied = wait_for_copy(&events, Duration::from_secs(3)).expect("应收到复制结果");
  assert_eq!(copied.as_deref(), Some("beta"));

  session.close();
}

/// 程序打开鼠标上报后，手势必须被编码发回 PTY，而不是变成终端自己的选区。
#[test]
#[cfg_attr(
  windows,
  ignore = "ConPTY 的 conhost 会把鼠标 DECSET 从输出流吃掉，宿主模型收不到（ADR-025 实测）；编码行为由 terminal::tests 单测覆盖"
)]
fn mouse_reporting_reaches_the_program_instead_of_selecting() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  let probe = concat!(
    r#"printf '\033[?1000h\033[?1006h'; "#,
    "stty raw -echo; ",
    r#"printf 'READY-%s\n' MOUSE; "#,
    "reply=$(head -c 10); stty sane; ",
    r#"if [ "$reply" = "$(printf '\033[<0;11;6M')" ]; then "#,
    r#"printf 'MOUSE-%s\n' SGR-OK; else printf 'MOUSE-%s\n' SGR-WRONG; fi"#,
  );
  type_line(&session, probe);
  assert!(
    wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("READY-MOUSE")
    })
    .is_some(),
    "程序应进入 raw 模式等待鼠标上报"
  );

  // 列 10、行 5 → SGR 坐标 11;6，左键编号 0
  session
    .mouse(gesture(
      MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      },
      10,
      5,
    ))
    .expect("mouse accepted");

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("MOUSE-SGR-OK")
  });
  let output = output.expect("程序应收到 SGR 鼠标上报");
  assert!(
    !output.rendered_text().contains("MOUSE-SGR-WRONG"),
    "上报字节与 CSI < 0 ; 11 ; 6 M 不符，实际画面：{}",
    output.rendered_text()
  );

  // 程序接管鼠标后不应留下本地选区
  session.copy_selection().expect("copy accepted");
  assert_eq!(wait_for_copy(&events, Duration::from_secs(3)), Some(None));

  session.close();
}

/// 颜色查询（OSC 10）必须收到我们调色板里的有效颜色。
#[test]
#[cfg_attr(
  windows,
  ignore = "ConPTY 的 conhost 会把 OSC 10 查询从输出流吃掉，宿主模型收不到（ADR-025 实测）；应答行为由 contract.rs 的 color_queries 契约测试覆盖"
)]
fn color_queries_are_answered_with_the_effective_palette() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // 期望值：DEFAULT_FOREGROUND = 0xd9e2ea，每个分量写两遍；结尾镜像查询的
  // BEL（alacritty 上游 vte 行为，ADR-060 步骤 1c），整条应答 24 字节
  let probe = concat!(
    "stty raw -echo; ",
    r#"printf '\033]10;?\007'; reply=$(head -c 24); stty sane; "#,
    r#"if [ "$reply" = "$(printf '\033]10;rgb:d9d9/e2e2/eaea\007')" ]; then "#,
    r#"printf 'COLOR-%s\n' FG-OK; else printf 'COLOR-%s\n' FG-WRONG; fi"#,
  );
  type_line(&session, probe);

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("COLOR-FG-OK")
  });
  let output = output.expect("应收到颜色查询的应答");
  assert!(
    !output.rendered_text().contains("COLOR-FG-WRONG"),
    "应答与调色板不符，实际画面：{}",
    output.rendered_text()
  );

  session.close();
}

/// 尺寸查询（CSI 14t）必须按 UI 上报的格子像素尺寸回答。
#[test]
#[cfg_attr(
  windows,
  ignore = "ConPTY 的 conhost 会把 CSI 14t 查询从输出流吃掉，宿主模型收不到（ADR-025 实测）；应答行为由 device_queries 单测覆盖"
)]
fn pixel_size_queries_use_the_reported_cell_size() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // 字符尺寸 80x24、格子 10x20 → 像素 800x480，回复格式由核心给出
  session.resize(80, 24, 10, 20).expect("发送 resize");

  let probe = concat!(
    "stty raw -echo; ",
    r#"printf '\033[14t'; reply=$(head -c 12); stty sane; "#,
    r#"if [ "$reply" = "$(printf '\033[4;480;800t')" ]; then "#,
    r#"printf 'SIZE-%s\n' PIXELS-OK; else printf 'SIZE-%s\n' PIXELS-WRONG; fi"#,
  );
  type_line(&session, probe);

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("SIZE-PIXELS-OK")
  });
  let output = output.expect("应收到像素尺寸应答");
  assert!(
    !output.rendered_text().contains("SIZE-PIXELS-WRONG"),
    "像素尺寸应答不符，实际画面：{}",
    output.rendered_text()
  );

  session.close();
}

/// 程序开关鼠标上报时，指针形状要跟着切换。
#[test]
#[cfg_attr(
  windows,
  ignore = "ConPTY 的 conhost 会把鼠标 DECSET 从输出流吃掉，宿主模型收不到（ADR-025 实测，2026-12 复核）；指针切换行为由 terminal::tests 与 contract.rs 的模型单测覆盖"
)]
fn pointer_shape_follows_mouse_reporting() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);

  // 直接等指针事件：等待辅助函数会丢弃不匹配的事件，所以这里不先等画面帧。
  // Windows 默认 Shell 是 PowerShell：它向外传参时会丢参数里的反斜杠，且
  // .NET 写出的 DECSET 不被 ConPTY 透传，因此用 $e 在字符串内拼 ESC 原生
  // 输出序列（同 restored_scrollback 的探针，不依赖 PATH 里的 printf）。
  #[cfg(windows)]
  let (enable, disable) = (
    r##"$e=[char]27; Write-Output "$e[?1000h""##,
    r##"$e=[char]27; Write-Output "$e[?1000l""##,
  );
  #[cfg(not(windows))]
  let (enable, disable) = (r#"printf '\033[?1000h'"#, r#"printf '\033[?1000l'"#);

  type_line(&session, enable);
  assert_eq!(
    wait_for_pointer(&events, Duration::from_secs(5)),
    Some(PointerShape::Arrow),
    "程序接管鼠标后指针应为箭头"
  );

  type_line(&session, disable);
  assert_eq!(
    wait_for_pointer(&events, Duration::from_secs(5)),
    Some(PointerShape::Text),
    "程序交还鼠标后指针应为文本光标"
  );

  session.close();
}

/// 输入法提交的文本按原样进入 PTY，不做任何包裹。
#[test]
fn ime_text_is_typed_into_the_pty_verbatim() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // "中文" 是 6 字节 UTF-8
  #[cfg(windows)]
  let (probe, ready) = (pty_probe_command("ime"), "READY-IME");
  #[cfg(not(windows))]
  let (probe, ready) = (
    // 两端统一成 String：Windows 侧探针命令是 String，调用处才能共用 `&probe`
    concat!(
      "stty raw -echo; ",
      "reply=$(head -c 6); stty sane; ",
      r#"if [ "$reply" = "$(printf '\344\270\255\346\226\207')" ]; then "#,
      r#"printf 'IME-%s\n' TEXT-OK; else printf 'IME-%s\n' TEXT-WRONG; fi"#,
    )
    .to_owned(),
    // 命令回显里的 "raw"/"IME-" 证明探针行已被执行
    "raw",
  );
  type_line(&session, &probe);
  assert!(
    wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("IME-") || snapshot.rendered_text().contains(ready)
    })
    .is_some(),
    "Shell 应进入 raw 模式等待输入"
  );

  session.input("中文".to_owned()).expect("提交文本应被接受");

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("IME-TEXT-OK")
  });
  let output = output.expect("Shell 应收到提交的文本");
  assert!(
    !output.rendered_text().contains("IME-TEXT-WRONG"),
    "提交文本的字节不符，实际画面：{}",
    output.rendered_text()
  );

  session.close();
}

/// 应用光标模式（DECCKM）必须改变 worker 实际发出的方向键字节。
/// 程序打开 DECCKM 后期待 SS3 形式，发成 CSI 形式会被当成普通按键。
#[test]
#[cfg_attr(
  windows,
  ignore = "ConPTY 的 conhost 会把 DECSET ?1 从输出流吃掉，宿主模型收不到（ADR-025 实测）；编码行为由 application_cursor_mode 单测覆盖"
)]
fn application_cursor_mode_changes_arrow_key_bytes() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // READY 标记用来确认已经进 raw 模式、方向键字节不会被行缓冲扣住
  let probe = concat!(
    "stty raw -echo; ",
    r#"printf '\033[?1h'; printf 'READY-%s\n' READ; "#,
    "reply=$(head -c 3); stty sane; ",
    r#"if [ "$reply" = "$(printf '\033OA')" ]; then "#,
    r#"printf 'DECCKM-%s\n' SS3-OK; else printf 'DECCKM-%s\n' SS3-WRONG; fi"#,
  );
  type_line(&session, probe);
  assert!(
    wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("READY-READ")
    })
    .is_some(),
    "Shell 应进入 raw 模式并等待方向键"
  );

  session
    .key(KeyInput {
      key: "up".into(),
      key_char: None,
      control: false,
      alt: false,
      shift: false,
    })
    .expect("按键应被接受");

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("DECCKM-SS3-OK")
  });
  let output = output.expect("应用光标模式下方向键应为 SS3 形式");
  assert!(
    !output.rendered_text().contains("DECCKM-SS3-WRONG"),
    "方向键字节不是 SS3 形式，实际画面：{}",
    output.rendered_text()
  );

  session.close();
}

/// 终端查询必须有应答：没有应答时 head 读不到 4 个字节，这一行永远不会打印。
#[test]
fn shell_queries_are_answered_on_the_pty() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // 必须先进 raw 模式：规范模式会把没有换行的应答扣在行缓冲里，head 读不到。
  // 判定交给 Shell 自己做，标记拆成两段拼出来，避免匹配到命令行回显本身。
  #[cfg(windows)]
  let probe = pty_probe_command("dsr");
  #[cfg(not(windows))]
  let probe = concat!(
    "stty raw -echo; ",
    r#"printf '\033[5n'; reply=$(head -c 4); "#,
    "stty sane; ",
    r#"if [ "$reply" = "$(printf '\033[0n')" ]; then "#,
    r#"printf 'DSR-%s\n' ANSWER-MATCHED; else printf 'DSR-%s\n' ANSWER-WRONG; fi"#,
  )
  .to_owned();
  type_line(&session, &probe);

  let output = wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
    snapshot.rendered_text().contains("DSR-ANSWER-MATCHED")
  });
  let output = output.expect("Shell 应收到 DSR 应答并判定回显");
  assert!(
    !output.rendered_text().contains("DSR-ANSWER-WRONG"),
    "应答内容与 ESC [ 0 n 不符，实际画面：{}",
    output.rendered_text()
  );

  session.close();
}

/// 输入延迟不能受输出量影响：刷屏同时写入的命令必须在很短时间内被 worker 接走。
#[test]
fn input_latency_stays_low_while_output_is_flooding() {
  let (session, events) = spawn(80, 24);
  wait_for_shell_ready(&session, &events);
  // 持续刷屏，且不等待它结束
  type_line(
    &session,
    "awk 'BEGIN{for(i=0;i<200000;i++) print \"flood-flood-flood-flood\"}'",
  );
  assert!(
    wait_for_frame(&events, Duration::from_secs(5), |snapshot| {
      snapshot.rendered_text().contains("flood-flood")
    })
    .is_some(),
    "刷屏应真的产生输出"
  );

  // 刷屏期间按键：worker 每轮优先排空命令队列，所以 echo 不应被输出拖住
  let start = Instant::now();
  type_line(&session, "# zhimaterm-input-probe");
  let latency = start.elapsed();
  assert!(
    latency < Duration::from_millis(50),
    "写入命令不应被输出阻塞，实测 {latency:?}"
  );

  session.close();
}

/// WSL 会话端到端（ADR-021）：仅 Windows，`ZHIMATERM_WSL_DISTRO` 指定发行版名，
/// 跑法：`set ZHIMATERM_WSL_DISTRO=dev && cargo test wsl_session -- --ignored`。
#[cfg(windows)]
mod wsl {
  use std::time::Duration;

  use super::{type_line, wait_for_exit, wait_for_frame, wait_for_shell_ready};
  use crate::{ExitReason, LocalShell, Session, SessionConfig, SessionEvents, SessionTarget, StartupSize};

  fn spawn_wsl(distro: &str) -> (Session, SessionEvents) {
    crate::spawn(SessionConfig {
      size: StartupSize::Fixed(96, 30),
      target: SessionTarget::Local {
        shell: LocalShell::Wsl {
          distro: distro.to_owned(),
        },
      },
      backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
      history: 10_000,
      scrollback: None,
      number: 0,
      agent_record: None,
      cwd_integration: false,
    })
  }

  /// ADR-021 的三条可观察行为：连进指定发行版、落在 Linux home、退出即收。
  #[test]
  #[ignore = "需要本机 WSL 发行版：设置 ZHIMATERM_WSL_DISTRO=<发行版名>"]
  fn wsl_session_runs_distro_shell_from_home_and_exits() {
    let distro = std::env::var("ZHIMATERM_WSL_DISTRO").expect("需要 ZHIMATERM_WSL_DISTRO");
    let (session, events) = spawn_wsl(&distro);
    wait_for_shell_ready(&session, &events);

    // 发行版可能停着，冷启动给足时间；$WSL_DISTRO_NAME 证明进的是指定发行版
    type_line(&session, "echo wsl-e2e-$WSL_DISTRO_NAME");
    wait_for_frame(&events, Duration::from_secs(60), |snapshot| {
      snapshot.rendered_text().contains(&format!("wsl-e2e-{distro}"))
    })
    .expect("应进入指定发行版的 shell");

    // `--cd ~` 落在 Linux home：pwd 不能是 /mnt/ 下的 Windows cwd 翻译
    type_line(&session, "pwd");
    let home = wait_for_frame(&events, Duration::from_secs(30), |snapshot| {
      snapshot
        .rendered_text()
        .lines()
        .any(|line| line.starts_with('/') && !line.starts_with("/mnt/"))
    });
    assert!(
      home.is_some(),
      "pwd 应给出 Linux home 路径，而不是 /mnt/ 下的 Windows cwd 翻译"
    );

    // 本地格语义（ADR-016/021）：shell 退出即收，wsl.exe 退出 = 子进程退出
    type_line(&session, "exit");
    let exit = wait_for_exit(&events, Duration::from_secs(30)).expect("exit 后会话应结束");
    assert_eq!(exit.reason, ExitReason::ShellExit);
  }
}
