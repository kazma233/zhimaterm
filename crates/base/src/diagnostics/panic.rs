//! panic hook 与崩溃报告（ADR-068 §3，ADR-075 §6）。
//!
//! hook 直接打开崩溃文件写入，不经过 logger 的锁：panic 可能正发生在日志
//! 路径内部，此时再取 logger 锁会死锁。`AtomicBool` 防重入，写入失败全部
//! 忽略；写完调用默认 hook，保留开发期 stderr 输出。

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Local;

use super::BuildInfo;
use super::files;
use super::span::{self, Snapshot};

const TAIL_BYTES: u64 = 64 * 1024;
const TAIL_LINES: usize = 100;

struct PanicReport<'a> {
  build: BuildInfo,
  payload: &'a str,
  location: &'a str,
  thread_name: &'a str,
  thread_id: &'a str,
  /// 崩溃时刻本线程在途的 span，自外向内
  spans: &'a [Snapshot],
  log_path: &'a Path,
  log_tail: &'a str,
  backtrace: &'a str,
}

fn format_spans(spans: &[Snapshot]) -> String {
  if spans.is_empty() {
    return "spans: (none)\n".to_owned();
  }
  let mut out = String::from("spans:\n");
  for (index, span) in spans.iter().enumerate() {
    out.push_str(&format!(
      "  {index}: {} (entered {} ago, {})\n",
      span.label(),
      span::fmt_elapsed(span.age),
      span.location
    ));
  }
  out
}

fn format_panic_report(report: &PanicReport<'_>) -> String {
  let tail = if report.log_tail.is_empty() {
    "(no app log)"
  } else {
    report.log_tail
  };
  format!(
    "=== ZhimaTerm panic ===\n\
     time={}\n\
     app={} {}\n\
     os={} arch={}\n\
     pid={}\n\
     thread={} id={}\n\
     {}\
     panic={}\n\
     location={}\n\
     log={}\n\
     backtrace:\n{}\n\
     --- last {} lines of app log ---\n{}\n",
    Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
    report.build.name,
    report.build.version,
    std::env::consts::OS,
    std::env::consts::ARCH,
    std::process::id(),
    report.thread_name,
    report.thread_id,
    format_spans(report.spans),
    report.payload,
    report.location,
    report.log_path.display(),
    report.backtrace,
    TAIL_LINES,
    tail,
  )
}

fn write_panic_report(dir: &Path, body: &str) -> Option<PathBuf> {
  let path = dir.join(files::file_name(files::PANIC_PREFIX));
  let mut options = OpenOptions::new();
  options.create(true).append(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
  }
  let mut file = options.open(&path).ok()?;
  file.write_all(body.as_bytes()).ok()?;
  file.flush().ok()?;
  Some(path)
}

fn read_log_tail(path: &Path) -> String {
  let Ok(mut file) = File::open(path) else {
    return String::new();
  };
  let len = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
  let start = len.saturating_sub(TAIL_BYTES);
  if file.seek(SeekFrom::Start(start)).is_err() {
    return String::new();
  }
  let mut bytes = Vec::new();
  if file.read_to_end(&mut bytes).is_err() {
    return String::new();
  }
  let text = String::from_utf8_lossy(&bytes);
  let mut lines: Vec<&str> = text.lines().collect();
  // 从文件中间起读时第一行可能是半行，丢掉。
  if start > 0 && !lines.is_empty() {
    lines.remove(0);
  }
  let skip = lines.len().saturating_sub(TAIL_LINES);
  lines[skip..].join("\n")
}

pub(super) fn install(dir: PathBuf, log_path: PathBuf, build: BuildInfo) {
  static IN_HOOK: AtomicBool = AtomicBool::new(false);
  let default_hook = std::panic::take_hook();
  std::panic::set_hook(Box::new(move |info| {
    if IN_HOOK.swap(true, Ordering::SeqCst) {
      default_hook(info);
      return;
    }
    let payload = info.payload_as_str().unwrap_or("<non-string panic payload>");
    let location = info
      .location()
      .map(|location| format!("{}:{}:{}", location.file(), location.line(), location.column()))
      .unwrap_or_else(|| "<unknown>".to_owned());
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("<unnamed>").to_owned();
    let thread_id = format!("{:?}", thread.id());
    // 展开前读取：守卫的 Drop 还没跑，栈里正是崩溃时刻的编排动作
    let spans = span::snapshot().unwrap_or_default();
    let log_tail = read_log_tail(&log_path);
    // Display 是逐帧多行格式，比 Debug 的单行结构更适合人工阅读。
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
    let report = PanicReport {
      build,
      payload,
      location: &location,
      thread_name: &thread_name,
      thread_id: &thread_id,
      spans: &spans,
      log_path: &log_path,
      log_tail: &log_tail,
      backtrace: &backtrace,
    };
    let body = format_panic_report(&report);
    let _ = write_panic_report(&dir, &body);
    // 同一进程里反复 panic 时也保持上限，不让崩溃文件无限增长。
    files::prune_kind(&dir, files::PANIC_PREFIX);
    IN_HOOK.store(false, Ordering::SeqCst);
    default_hook(info);
  }));
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::panic::Location;

  use crate::diagnostics::temp_dir;

  fn snapshot(
    name: &'static str,
    fields: &str,
    age: std::time::Duration,
    location: &'static Location<'static>,
  ) -> Snapshot {
    Snapshot {
      name,
      fields: fields.to_owned(),
      age,
      location,
    }
  }

  #[test]
  fn log_tail_returns_only_the_last_lines() {
    let dir = temp_dir("tail");
    let path = dir.join("app-tail.log");
    let mut file = File::create(&path).expect("create log");
    for index in 0..(TAIL_LINES + 20) {
      writeln!(file, "line {index}").expect("write line");
    }
    drop(file);
    let tail = read_log_tail(&path);
    assert!(tail.starts_with("line 20"), "{tail}");
    assert!(tail.ends_with(&format!("line {}", TAIL_LINES + 19)), "{tail}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn panic_report_contains_identity_location_and_backtrace() {
    let report = PanicReport {
      build: BuildInfo {
        name: "ZhimaTerm",
        version: "0.1.0",
      },
      payload: "boom",
      location: "src/lib.rs:1:2",
      thread_name: "main",
      thread_id: "ThreadId(1)",
      spans: &[],
      log_path: Path::new("/tmp/app.log"),
      log_tail: "line a\nline b",
      backtrace: "0: frame",
    };
    let body = format_panic_report(&report);
    assert!(body.contains("app=ZhimaTerm 0.1.0"), "{body}");
    assert!(body.contains("panic=boom"), "{body}");
    assert!(body.contains("location=src/lib.rs:1:2"), "{body}");
    assert!(body.contains("backtrace:\n0: frame"), "{body}");
    assert!(body.contains("line a\nline b"), "{body}");
    assert!(body.contains("log=/tmp/app.log"), "{body}");
    assert!(body.contains("spans: (none)\n"), "没有在途 span 也写明: {body}");
  }

  #[test]
  fn panic_report_lists_the_span_stack_outside_in() {
    let at = Location::caller();
    let spans = [
      snapshot("update_app", "", std::time::Duration::from_micros(2_100), at),
      snapshot(
        "activate",
        "index=3 focus_terminal=true",
        std::time::Duration::from_micros(120),
        at,
      ),
    ];
    assert_eq!(
      format_spans(&spans),
      format!(
        "spans:\n  0: update_app (entered 2.10ms ago, {at})\n  1: activate{{index=3 focus_terminal=true}} (entered 120µs ago, {at})\n"
      )
    );
  }

  #[test]
  fn panic_report_is_written_to_a_file() {
    let dir = temp_dir("panic-write");
    let path = write_panic_report(&dir, "report body").expect("write report");
    assert!(
      path
        .file_name()
        .expect("file name")
        .to_string_lossy()
        .starts_with(files::PANIC_PREFIX)
    );
    assert_eq!(std::fs::read_to_string(path).expect("read report"), "report body");
    let _ = std::fs::remove_dir_all(&dir);
  }
}
