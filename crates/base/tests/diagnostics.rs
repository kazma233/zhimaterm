use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use log::LevelFilter;
use zhimaterm_base::diagnostics::{BuildInfo, TRACE_TARGET, init_at, set_target_level};
use zhimaterm_base::{event, span};

const TEST_TARGET: &str = "zhimaterm_test";

/// logger 与 panic hook 全进程只能装一次：两个用例共用一次初始化。
fn initialized() -> &'static Path {
  static DIR: OnceLock<PathBuf> = OnceLock::new();
  DIR.get_or_init(|| {
    let dir = std::env::temp_dir().join(format!("zhimaterm-diagnostics-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    init_at(
      dir.clone(),
      BuildInfo {
        name: "zhimaterm-test",
        version: "0.0.0",
      },
    )
    .expect("init diagnostics");
    dir
  })
}

/// 两个用例都会拨动运行时覆盖：并行跑会改掉对方的级别，串行执行。
fn serialized() -> MutexGuard<'static, ()> {
  static LOCK: Mutex<()> = Mutex::new(());
  LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 这次运行自己的日志行：诊断目录里只有一份 app 日志。
fn app_log() -> String {
  let path = std::fs::read_dir(initialized())
    .expect("read diagnostics dir")
    .flatten()
    .map(|entry| entry.path())
    .find(|path| {
      path
        .file_name()
        .expect("file name")
        .to_string_lossy()
        .starts_with("app-")
    })
    .expect("app log");
  std::fs::read_to_string(path).expect("read app log")
}

/// 走真实 hook：panic 后目录里必须出现带 payload、location 和 backtrace 的报告。
/// 在 span 里 panic：追踪通道关着，报告也要写出崩溃时刻正在进行的 span。
#[test]
fn panic_hook_writes_a_report_with_the_span_stack() {
  let _guard = serialized();
  let dir = initialized();
  set_target_level(TRACE_TARGET, None);

  let result = std::panic::catch_unwind(|| {
    let _span = span!(TRACE_TARGET, "it_panic_span", tab = 2);
    panic!("diagnostics hook smoke");
  });
  assert!(result.is_err(), "panic 必须被测试接住");

  let report = std::fs::read_dir(dir)
    .expect("read diagnostics dir")
    .flatten()
    .find(|entry| entry.file_name().to_string_lossy().starts_with("panic-"))
    .expect("panic report file");
  let contents = std::fs::read_to_string(report.path()).expect("read panic report");
  assert!(contents.contains("diagnostics hook smoke"), "{contents}");
  assert!(contents.contains("app=zhimaterm-test 0.0.0"), "{contents}");
  assert!(contents.contains("location="), "{contents}");
  assert!(contents.contains("backtrace:"), "{contents}");
  assert!(
    contents.contains("spans:\n  0: it_panic_span{tab=2} (entered "),
    "崩溃时刻的 span 栈进报告: {contents}"
  );
}

/// 通道默认关：上下文照样贴在别的日志行上，进出两行与事件不落盘；运行时
/// 打开后逐条出现，再关上又静默。
#[test]
fn trace_channel_is_off_by_default_and_follows_the_runtime_switch() {
  let _guard = serialized();
  let _dir = initialized();
  std::thread::Builder::new()
    .name("zhimaterm-it".into())
    .spawn(|| {
      // 测试自身的行不依赖环境变量给的默认级别
      set_target_level(TEST_TARGET, Some(LevelFilter::Info));
      set_target_level(TRACE_TARGET, None);
      {
        let _span = span!(TRACE_TARGET, "it_off_span", index = 1);
        event!(TRACE_TARGET, "it_off_event");
        log::info!(target: TEST_TARGET, "it_off_inside");
      }

      set_target_level(TRACE_TARGET, Some(LevelFilter::Debug));
      event!(TRACE_TARGET, "it_on_event", tab = 3);
      {
        let _span = span!(TRACE_TARGET, "it_on_span", index = 2);
        log::info!(target: TEST_TARGET, "it_on_inside");
      }
      set_target_level(TRACE_TARGET, None);
    })
    .expect("spawn named thread")
    .join()
    .expect("thread joins");
  log::logger().flush();

  let log = app_log();
  assert!(log.contains("[zhimaterm-it"), "行里带调用线程的名字: {log}");
  assert!(
    log.contains("zhimaterm_test: it_off_span{index=1}: it_off_inside"),
    "通道关着，上下文照样带上: {log}"
  );
  assert!(!log.contains("→ it_off_span"), "通道关着不写进出两行: {log}");
  assert!(!log.contains("it_off_event"), "通道关着不写事件: {log}");
  assert!(log.contains("zhimaterm_trace: it_on_event tab=3"), "{log}");
  assert!(log.contains("zhimaterm_trace: → it_on_span index=2"), "{log}");
  assert!(
    log.contains("zhimaterm_test: it_on_span{index=2}: it_on_inside"),
    "{log}"
  );
  assert!(log.contains("zhimaterm_trace: ← it_on_span elapsed="), "{log}");
}
