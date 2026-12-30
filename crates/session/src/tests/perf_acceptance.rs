//! 阶段 4 性能与资源验收（requirements §6）。
//!
//! 全部用例默认 `#[ignore]`：普通 `cargo test` 不受影响。真正执行需要
//! `ZHIMATERM_PERF=1`。运行方式（`--test-threads=1`，用例间共享资源）：
//!
//! ```text
//! ZHIMATERM_PERF=1 \
//!   cargo test -p zhimaterm-session --lib perf_ --release -- --ignored --nocapture --test-threads=1
//! ```
//!
//! 实测数字一律经 `eprintln!` 输出，供 `docs/runbooks/perf-acceptance.md` 摘录。
//!
//! 终端后端默认 alacritty（历史数字的可比口径）。`ZHIMATERM_PERF_BACKEND=ghostty`
//! 让整套换到 ghostty 后端：两后端的解析、物化与资源回收各是一套实现，只测
//! 一个等于没测另一个上的改动。

use std::thread;
use std::time::{Duration, Instant};

use super::support::{send_key, spawn_local, type_line, wait_for_exit, wait_for_frame};
use crate::{CommandError, LocalShell, Session, SessionConfig, SessionEvents, SessionTarget, StartupSize};
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_terminal::{DEFAULT_SCROLLING_HISTORY, TerminalModel};

/// 刷屏期间的按键采样数（§6 要求 ≥ 200）。
const INPUT_PROBES: usize = 200;
/// 输入 P95 延迟上限。
const INPUT_P95_LIMIT: Duration = Duration::from_millis(50);
/// 会话数与资源残留容差（§6：100 会话后不遗留）。
const SESSION_CHURN: usize = 100;
const LEAK_TOLERANCE: i64 = 5;
/// resize 风暴的历史规模与突发条数（ADR-052 尾沿节流的验收形状）。
const RESIZE_HISTORY: usize = 50_000;
const RESIZE_BURST: usize = 240;
/// 末条 Resize 命令到终尺寸画面帧的上限：节流静默期 50ms + 帧间隔 8ms +
/// 计时与调度余量。未节流实现要串行做完 240 次全量 reflow，实测显著超限。
const RESIZE_APPLY_LIMIT: Duration = Duration::from_millis(300);

fn perf_enabled() -> bool {
  std::env::var("ZHIMATERM_PERF").is_ok_and(|value| value == "1")
}

/// 性能用例的终端后端：未设置即 alacritty；写错的值直接报错，不让「以为在测
/// ghostty、其实跑的是 alacritty」的数字混进记录。
fn perf_backend() -> BackendKind {
  let Some(value) = std::env::var("ZHIMATERM_PERF_BACKEND").ok() else {
    return BackendKind::Alacritty;
  };
  match value.to_ascii_lowercase().as_str() {
    "alacritty" => BackendKind::Alacritty,
    "ghostty" => BackendKind::Ghostty,
    other => panic!("ZHIMATERM_PERF_BACKEND 只认 alacritty / ghostty，实际 {other:?}"),
  }
}

/// 本地默认 shell 会话，后端随 [`perf_backend`]（`support::spawn` 固定 alacritty，
/// 留给门控 e2e）。
fn spawn_perf(columns: usize, lines: usize, history: usize) -> (Session, SessionEvents) {
  spawn_local(SessionConfig {
    size: StartupSize::Fixed(columns, lines),
    target: SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    },
    backend: perf_backend(),
    history,
    scrollback: None,
    number: 0,
    agent_record: None,
    cwd_integration: false,
  })
}

fn press_char(session: &Session, character: char) {
  let text = character.to_string();
  send_key(session, &text, Some(&text));
}

/// 已排序样本的百分位（最近秩）。
fn percentile(samples: &mut [Duration], percent: u32) -> Duration {
  samples.sort();
  let rank = (samples.len() * percent as usize).div_ceil(100);
  samples[(rank.max(1) - 1).min(samples.len() - 1)]
}

/// 单键回显延迟：从 key() 返回到回显字符出现在画面帧。
/// 回显槽每键覆盖重写（每次回显都先定位到同一格），旧字符必然已被清除，
/// 因此帧里首次出现该字符只能是本次回显。
fn key_echo_latency(session: &Session, events: &SessionEvents, character: char) -> Option<Duration> {
  let start = Instant::now();
  press_char(session, character);
  wait_for_frame(events, Duration::from_secs(3), |snapshot| {
    snapshot.rendered_text().contains(character)
  })
  .map(|_| start.elapsed())
}

/// 刷屏负载命令（POSIX shell）：每拍 54 个原位重绘块（48 行 × 200 位数字，
/// 约 512 KiB）+ sleep 20ms，构造速率 ~10 MiB/s；块间非阻塞读走一个待处理
/// 输入字节，定位写到保留行做应用层回显；结束标记放在另一条保留行，不被
/// 后续拍覆盖。`stty raw -echo` 关内核回显（回显落在刷屏光标处会被同块
/// 后续字节覆盖）；sleep 窗口压到 20ms，把回显等待上限从拍周期里摘掉。
#[cfg(unix)]
fn flood_command() -> String {
  concat!(
    "stty raw -echo; r=$(printf '%0200d' 0); chunk=\"\"; i=0; ",
    "while [ $i -lt 48 ]; do chunk=\"$chunk$r\\r\\n\"; i=$((i+1)); done; ",
    "t=0; while [ $t -lt 400 ]; do n=0; ",
    "while [ $n -lt 54 ]; do printf '\\033[1;1H%b\\033[50;1H' \"$chunk\"; ",
    "if read -t 0 -k 1 c 2>/dev/null; then printf '\\033[49;1H%s' \"$c\"; fi; ",
    "n=$((n+1)); done; sleep 0.02; t=$((t+1)); done; ",
    "printf '\\033[48;1HFLOOD-END-DONE'"
  )
  .to_owned()
}

/// 刷屏负载命令（PowerShell）：同样的负载形状。[Console]::ReadKey($true)
/// 读键不回显（等价 `stty raw -echo` + `read -t 0 -k 1` 的组合——控制台
/// 回显只在应用读取时发生，ReadKey 传 $true 恰好绕开），应用层回显写在
/// 保留行。
#[cfg(windows)]
fn flood_command() -> String {
  concat!(
    "$e=[char]27; $r='0'*200; $chunk=''; $i=0; ",
    "while($i -lt 48){ $chunk=$chunk+$r+\"`r`n\"; $i=$i+1 }; ",
    "$t=0; while($t -lt 400){ $n=0; ",
    "while($n -lt 54){ [Console]::Write($e+'[1;1H'+$chunk+$e+'[50;1H'); ",
    "if([Console]::KeyAvailable){ $c=[Console]::ReadKey($true).KeyChar; ",
    "[Console]::Write($e+'[49;1H'+$c) }; $n=$n+1 }; ",
    "Start-Sleep -Milliseconds 20; $t=$t+1 }; ",
    "[Console]::Write($e+'[48;1HFLOOD-END-DONE')"
  )
  .to_owned()
}

/// 当前进程的直接子进程数。pgrep 无子进程时退出码非 0，输出为空是正常情况。
#[cfg(unix)]
fn child_process_count() -> usize {
  let output = std::process::Command::new("pgrep")
    .arg("-P")
    .arg(std::process::id().to_string())
    .output()
    .expect("运行 pgrep 失败");
  String::from_utf8_lossy(&output.stdout)
    .lines()
    .filter(|line| !line.trim().is_empty())
    .count()
}

/// 当前进程的直接子进程数（Windows）：Toolhelp32 进程快照按父进程 id 过滤。
/// 每个 PTY 会话的 shell 与 ConPTY 宿主都是本进程的子进程，关闭后都应退场。
#[cfg(windows)]
fn child_process_count() -> usize {
  use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
  use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
  };

  let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
  assert!(
    snapshot != INVALID_HANDLE_VALUE,
    "进程快照应能创建（GetLastError {}）",
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
  );
  let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
  entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
  let me = std::process::id();
  let mut count = 0;
  unsafe {
    if Process32FirstW(snapshot, &mut entry) != 0 {
      loop {
        if entry.th32ParentProcessID == me {
          count += 1;
        }
        if Process32NextW(snapshot, &mut entry) == 0 {
          break;
        }
      }
    }
    CloseHandle(snapshot);
  }
  count
}

/// 当前进程打开的文件描述符数。Linux 读 /proc/self/fd，macOS 的 /dev/fd 等价。
#[cfg(unix)]
fn open_fd_count() -> usize {
  let dir = if std::path::Path::new("/proc/self/fd").is_dir() {
    "/proc/self/fd"
  } else {
    "/dev/fd"
  };
  std::fs::read_dir(dir).expect("枚举自身 fd 失败").count()
}

/// 进程打开的句柄数（Windows 与 fd 数的等价口径：内核句柄总数，含文件、
/// 线程与事件）。会话泄漏同样表现为句柄残留，断言语义不变。
#[cfg(windows)]
fn open_fd_count() -> usize {
  use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

  let mut count: u32 = 0;
  unsafe {
    assert_ne!(
      GetProcessHandleCount(GetCurrentProcess(), &mut count),
      0,
      "查询进程句柄数应成功"
    );
  }
  count as usize
}

/// §6-1：8 个本地会话同时运行，各自完成一条命令后逐个关闭。
#[test]
#[ignore = "阶段4 性能验收，见 docs/runbooks/perf-acceptance.md"]
fn perf_eight_sessions_run_concurrently() {
  if !perf_enabled() {
    eprintln!("跳过：需要 ZHIMATERM_PERF=1");
    return;
  }

  let mut handles = Vec::new();
  let spawn_started = Instant::now();
  for index in 0..8 {
    let (session, events) = spawn_perf(80, 24, 10_000);
    handles.push((session, events, index));
  }
  eprintln!("8 个本地会话并发 spawn：{:?}", spawn_started.elapsed());

  let alive_started = Instant::now();
  for (session, _, index) in &handles {
    // 字面量 echo：本地会话是 PowerShell，POSIX printf 依赖 PATH 里的
    // Git 工具碰巧存在
    type_line(session, &format!("echo LOCAL8-{index}"));
  }
  for (_, events, index) in &handles {
    let marker = format!("LOCAL8-{index}");
    assert!(
      wait_for_frame(events, Duration::from_secs(30), |snapshot| snapshot
        .rendered_text()
        .contains(&marker))
      .is_some(),
      "会话 {index} 应输出 {marker}"
    );
  }
  eprintln!("8 个会话全部跑完标记命令并确认存活：{:?}", alive_started.elapsed());

  for (session, _, _) in &handles {
    session.close();
  }
  for (index, (_, events, _)) in handles.iter().enumerate() {
    let exit = wait_for_exit(events, Duration::from_secs(15)).unwrap_or_else(|| panic!("会话 {index} 应正常关闭"));
    assert_eq!(exit.description, "会话已关闭", "会话 {index} 应正常关闭");
  }
}

/// §6-2：200x80 网格与 10,000 行默认历史。
#[test]
#[ignore = "阶段4 性能验收，见 docs/runbooks/perf-acceptance.md"]
fn perf_large_grid_and_history() {
  if !perf_enabled() {
    eprintln!("跳过：需要 ZHIMATERM_PERF=1");
    return;
  }

  let mut model = TerminalModel::with_backend(perf_backend(), 200, 80, DEFAULT_SCROLLING_HISTORY);
  // 12,000 行：超过默认历史上限，验证滚动截断后仍保留 10,000 行
  let mut output = Vec::new();
  for index in 0..12_000 {
    output.extend_from_slice(format!("HIST-{index:05}\r\n").as_bytes());
  }

  let advance_started = Instant::now();
  model.advance(&output);
  let advance_elapsed = advance_started.elapsed();
  let snapshot_started = Instant::now();
  let snapshot = model.snapshot();
  let snapshot_elapsed = snapshot_started.elapsed();

  eprintln!(
    "灌入 {} 行耗时 {:?}，snapshot 耗时 {:?}，history = {}",
    12_000, advance_elapsed, snapshot_elapsed, snapshot.history_size
  );

  assert_eq!(snapshot.columns, 200, "快照列数应为 200");
  assert_eq!(snapshot.rows.len(), 80, "快照行数应为 80");
  // alacritty 按配置值精确截断；ghostty 的滚动历史上限是页粒度的估计值，
  // 实留行数可略低于配置值（CORE-27，本负载实测 98.4%）。下限留 5% 余量，
  // 只防「上限没生效」与「历史被砍掉一大截」
  let retained = if perf_backend() == BackendKind::Ghostty {
    9_500
  } else {
    10_000
  };
  assert!(
    snapshot.history_size >= retained,
    "默认历史应保留至少 {retained} 行，实际 {}",
    snapshot.history_size
  );
  let text = snapshot.rendered_text();
  assert!(text.contains("HIST-11999"), "视口应显示最新输出");
  assert!(!text.contains("HIST-00000"), "最早的行应已滚出视口进入历史");
}

/// §6-3：单会话持续 10 MiB/s 刷屏时输入 P95 ≤ 50ms。
///
/// 速率靠构造对齐：每拍打 54 个原位重绘块（约 512 KiB）+ sleep 20ms，实际速率
/// 在结束时用 FLOOD-END 帧回测（含开销，略高于 10 MiB/s）。两个物理约束决定了
/// 刷屏的形态：
///
/// 1. 必须原位重绘而不是滚动：10 MiB/s 的滚动输出每 50ms 推进约 2600 行，回显
///    字符在网格里只存活约 1ms，低于 8ms 帧间隔，任何帧都捕捉不到；
/// 2. 回显必须由刷屏循环自己做（`stty raw -echo` + 块间非阻塞读 + 定位写）：
///    内核回显落在刷屏光标处，会被同一块的后续字节立刻覆盖。
///
/// 重绘块固定刷新前 48 行、回显写到保留的固定格，VT 解析负载与滚动刷屏相同。
#[test]
#[ignore = "阶段4 性能验收，见 docs/runbooks/perf-acceptance.md"]
fn perf_input_p95_under_flood() {
  if !perf_enabled() {
    eprintln!("跳过：需要 ZHIMATERM_PERF=1");
    return;
  }

  let (session, events) = spawn_perf(200, 50, 10_000);
  let flood_started = Instant::now();
  type_line(&session, &flood_command());

  // 等首拍重绘盖掉命令回显：刷屏块铺满重绘区（前 48 行全数字）才算稳定。
  // 不能用「无字母」这类否定式谓词——空白首帧（shell 还没输出）会立即
  // 命中，造成假稳定，Windows 上曾把「flood 根本没跑」量成了空闲延迟。
  let settled = wait_for_frame(&events, Duration::from_secs(10), |snapshot| {
    let screen = snapshot.rendered_text();
    let lines: Vec<&str> = screen.lines().collect();
    lines.len() >= 48
      && lines[..48]
        .iter()
        .all(|line| !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()))
  });
  assert!(settled.is_some(), "刷屏应盖掉视口里的命令回显");

  let keys = "abcdefghijklmnopqrstuvwxyz";
  let mut latencies = Vec::new();
  for index in 0..INPUT_PROBES {
    let character = keys.as_bytes()[index % keys.len()] as char;
    let Some(latency) = key_echo_latency(&session, &events, character) else {
      panic!("第 {index} 个按键的回显迟迟未出现在画面帧");
    };
    latencies.push(latency);
  }

  let p50 = percentile(&mut latencies, 50);
  let p95 = percentile(&mut latencies, 95);
  let p99 = percentile(&mut latencies, 99);
  let average = latencies.iter().sum::<Duration>() / latencies.len() as u32;
  eprintln!("刷屏期间 {INPUT_PROBES} 次按键回显延迟：P50 {p50:?} / P95 {p95:?} / P99 {p99:?}（均值 {average:?}）");
  assert!(p95 <= INPUT_P95_LIMIT, "输入 P95 延迟应 ≤ 50ms，实测 {p95:?}");

  // 回测实际刷屏速率：构造字节数 / 从发送命令到 FLOOD-END 的墙钟时间。
  // 窗口 90s：实测 PowerShell 全程 ~30s（含 400 拍的 sleep），Unix 更快；
  // 排空贴边的 30s 曾在本机误判超时
  let end = wait_for_frame(&events, Duration::from_secs(90), |snapshot| {
    snapshot.rendered_text().contains("FLOOD-END-DONE")
  });
  assert!(end.is_some(), "应等到刷屏结束标记");
  let bytes = (48 * 202 + 14) * 54 * 400;
  let seconds = flood_started.elapsed().as_secs_f64();
  eprintln!(
    "刷屏实际速率：{:.1} MiB/s（{} 字节 / {seconds:.2}s，按构造目标 10.0 MiB/s）",
    bytes as f64 / 1024.0 / 1024.0 / seconds,
    bytes
  );

  session.close();
}

/// §6-4：连续创建销毁 100 个本地会话后，不遗留子进程与文件描述符。
#[test]
#[ignore = "阶段4 性能验收，见 docs/runbooks/perf-acceptance.md"]
fn perf_hundred_sessions_leave_nothing_behind() {
  if !perf_enabled() {
    eprintln!("跳过：需要 ZHIMATERM_PERF=1");
    return;
  }

  // 基线要等前序用例的拆卸退场稳定（串行执行下前一个用例的 shell/ConPTY
  // 宿主可能还在退出途中）：连续两次采样不变才算数，否则把别人的离场
  // 算成自己的泄漏或回收
  fn settled_count(sample: impl Fn() -> usize) -> usize {
    let mut last = sample();
    for _ in 0..15 {
      thread::sleep(Duration::from_millis(700));
      let next = sample();
      if next == last {
        return last;
      }
      last = next;
    }
    last
  }
  let before_children = settled_count(child_process_count);
  let before_fds = settled_count(open_fd_count);

  let started = Instant::now();
  for index in 0..SESSION_CHURN {
    let (session, events) = spawn_perf(80, 24, 10_000);
    // 字面量 echo：本地 PowerShell 没有 printf，见 perf_eight 的注释
    type_line(&session, &format!("echo HUNDRED-{index}"));
    let marker = format!("HUNDRED-{index}");
    assert!(
      wait_for_frame(&events, Duration::from_secs(30), |snapshot| snapshot
        .rendered_text()
        .contains(&marker))
      .is_some(),
      "第 {index} 个会话应输出 {marker}"
    );
    session.close();
    let exit = wait_for_exit(&events, Duration::from_secs(15)).unwrap_or_else(|| panic!("第 {index} 个会话应正常关闭"));
    assert_eq!(exit.description, "会话已关闭");
    // 给上一会话的读线程回收留出时间，避免把拆卸期算进残留
    thread::sleep(Duration::from_millis(20));
  }
  let elapsed = started.elapsed();

  // 收尾沉降：等最后一次拆卸完全落地再采样
  thread::sleep(Duration::from_millis(500));
  let after_children = child_process_count();
  let after_fds = open_fd_count();

  let children_delta = (after_children as i64 - before_children as i64).abs();
  let fds_delta = (after_fds as i64 - before_fds as i64).abs();
  eprintln!(
    "{SESSION_CHURN} 个会话循环耗时 {elapsed:?}；子进程 {before_children} → {after_children}，fd {before_fds} → {after_fds}"
  );
  assert!(
    children_delta <= LEAK_TOLERANCE,
    "不应遗留子进程：{before_children} → {after_children}"
  );
  assert!(
    fds_delta <= LEAK_TOLERANCE,
    "不应遗留文件描述符：{before_fds} → {after_fds}"
  );
}

/// 灌满历史的命令（POSIX shell）：50,000 行短行 + 结束标记。标记用 `$?`
/// 展开——命令回显帧里是字面 `$?`，输出帧里是展开值，等待谓词只匹配后者。
#[cfg(unix)]
fn resize_flood_history_command() -> String {
  format!("seq {RESIZE_HISTORY}; echo RESIZE-READY-$?")
}

/// 灌满历史的命令（PowerShell）：同样的形状与标记技巧（`$?` 展开为 True）。
#[cfg(windows)]
fn resize_flood_history_command() -> String {
  format!("1..{RESIZE_HISTORY} | ForEach-Object {{ $_ }}; echo RESIZE-READY-$?")
}

/// 发一条 Resize：队列满（worker 正被 reflow 占住）时按背压重试到成功。
fn send_resize(session: &Session, columns: usize, lines: usize) {
  let deadline = Instant::now() + Duration::from_secs(10);
  loop {
    match session.resize(columns, lines, 8, 16) {
      Ok(()) => return,
      Err(CommandError::QueueFull) if Instant::now() < deadline => {
        thread::sleep(Duration::from_millis(1));
      }
      Err(error) => panic!("resize 被拒：{error}"),
    }
  }
}

/// 附：resize 风暴收敛到尾沿（ADR-052）。灌满 50,000 行历史后突发 240 条
/// Resize（列数 190..=203 循环，末条 205 为唯一终值），计量「末条命令 →
/// 终尺寸画面帧」。节流实现里突发只会触发首尾两次应用（模型 reflow 与
/// PTY ioctl/SIGWINCH 各两次）；未节流实现逐条串行全量 reflow，本用例在
/// 基线运行中显著超限——这是该修复的可复现证据。
#[test]
#[ignore = "阶段4 性能验收，见 docs/runbooks/perf-acceptance.md"]
fn perf_resize_burst_applies_at_trailing_edge() {
  if !perf_enabled() {
    eprintln!("跳过：需要 ZHIMATERM_PERF=1");
    return;
  }

  let (session, events) = spawn_perf(200, 50, RESIZE_HISTORY);

  let fill_started = Instant::now();
  type_line(&session, &resize_flood_history_command());
  // 只认输出帧（`RESIZE-READY-` 前缀由 $? 展开产生），命令回显帧不会命中
  let filled = wait_for_frame(&events, Duration::from_secs(60), |snapshot| {
    snapshot.history_size >= RESIZE_HISTORY - 5_000 && snapshot.rendered_text().contains("RESIZE-READY-")
  });
  let history = filled.expect("历史应灌满并看到结束标记").history_size;
  eprintln!("历史灌满 {history} 行（命令全程 {:?}）", fill_started.elapsed());

  // 突发：列数循环变化保证每条都会触发真实 reflow；末条 205 是唯一终值，
  // 中间任何一帧的列数都不可能与它相等
  let burst_started = Instant::now();
  for index in 0..RESIZE_BURST {
    let columns = if index + 1 == RESIZE_BURST {
      205
    } else {
      190 + index % 14
    };
    send_resize(&session, columns, 50);
  }
  let last_sent = Instant::now();
  eprintln!(
    "{RESIZE_BURST} 条 resize 入队耗时 {:?}",
    last_sent.duration_since(burst_started)
  );

  let final_frame =
    wait_for_frame(&events, Duration::from_secs(30), |snapshot| snapshot.columns == 205).expect("终尺寸画面帧应到达");
  let applied = last_sent.elapsed();
  eprintln!(
    "末条命令 → 终尺寸帧：{applied:?}（上限 {RESIZE_APPLY_LIMIT:?}），终帧历史 {} 行",
    final_frame.history_size
  );
  assert!(
    applied <= RESIZE_APPLY_LIMIT,
    "resize 突发应在尾沿收敛（末条命令后 ≤ {RESIZE_APPLY_LIMIT:?} 应用终值），实测 {applied:?}"
  );
  assert!(
    final_frame.history_size >= RESIZE_HISTORY - 5_000,
    "节流应用不应丢历史：终帧历史 {} 行",
    final_frame.history_size
  );

  session.close();
  let exit = wait_for_exit(&events, Duration::from_secs(15)).expect("会话应正常关闭");
  assert_eq!(exit.description, "会话已关闭");
}
