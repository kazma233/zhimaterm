//! 进程诊断日志与崩溃报告。
//!
//! 每次运行写独立日志；写失败只停写，绝不影响应用。panic hook 直接写崩溃
//! 文件而不经过 logger 的锁——panic 可能正发生在日志路径上，不能再取锁。
//! 会话输出不在这里：ADR-066 已退役会话输出日志，本模块只记录进程诊断元数据。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Local;
use log::{LevelFilter, Log, Metadata, Record};

const APP_PREFIX: &str = "app-";
const PANIC_PREFIX: &str = "panic-";
const KEEP_PER_KIND: usize = 20;
const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;
const TAIL_LINES: usize = 100;
const LEVEL_ENV: &str = "ZHIMATERM_LOG";
const TRUNCATED_NOTICE: &[u8] = b"(log truncated: size limit reached)\n";

/// 进程标识写进日志头：崩溃报告脱离应用上下文后仍能对应到版本。
#[derive(Clone, Copy, Debug)]
pub struct BuildInfo {
  pub name: &'static str,
  pub version: &'static str,
}

/// 初始化成功后的诊断目录句柄；Drop 时 flush，保证正常退出不丢尾部。
pub struct Diagnostics {
  dir: PathBuf,
  log_path: PathBuf,
}

impl Diagnostics {
  pub fn dir(&self) -> &Path {
    &self.dir
  }

  pub fn log_path(&self) -> &Path {
    &self.log_path
  }
}

impl Drop for Diagnostics {
  fn drop(&mut self) {
    log::logger().flush();
  }
}

/// 初始化进程诊断：配置目录优先，失败退回系统临时目录；两者都不可用时返回
/// None，调用方继续启动。日志与 hook 都是尽力而为，不能用日志失败阻断应用。
pub fn init(build: BuildInfo) -> Option<Diagnostics> {
  let mut candidates = Vec::with_capacity(2);
  if let Ok(dir) = crate::config_paths::diagnostics_dir() {
    candidates.push(dir);
  }
  candidates.push(std::env::temp_dir().join("zhimaterm-diagnostics"));
  candidates.into_iter().find_map(|dir| init_at(dir, build))
}

/// 指定目录的初始化入口：测试与便携运行使用；生产代码走 [`init`]。
pub fn init_at(dir: PathBuf, build: BuildInfo) -> Option<Diagnostics> {
  fs::create_dir_all(&dir).ok()?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
  }
  prune(&dir);

  let log_path = dir.join(format!("{APP_PREFIX}{}.log", timestamp_stem()));
  let level = level_from_env();
  let logger = FileLogger::open(&log_path, level).ok()?;
  log::set_boxed_logger(Box::new(logger)).ok()?;
  log::set_max_level(level);
  install_panic_hook(dir.clone(), log_path.clone(), build);
  Some(Diagnostics { dir, log_path })
}

fn timestamp_stem() -> String {
  let now = Local::now();
  format!(
    "{}-{}-{:03}",
    now.format("%Y%m%d-%H%M%S"),
    std::process::id(),
    now.timestamp_subsec_millis()
  )
}

fn level_from_env() -> LevelFilter {
  std::env::var(LEVEL_ENV)
    .ok()
    .and_then(|value| parse_level(&value))
    .unwrap_or(LevelFilter::Info)
}

fn parse_level(value: &str) -> Option<LevelFilter> {
  match value.trim().to_ascii_lowercase().as_str() {
    "off" => Some(LevelFilter::Off),
    "error" => Some(LevelFilter::Error),
    "warn" | "warning" => Some(LevelFilter::Warn),
    "info" => Some(LevelFilter::Info),
    "debug" => Some(LevelFilter::Debug),
    "trace" => Some(LevelFilter::Trace),
    _ => None,
  }
}

struct FileLogger {
  state: Mutex<LoggerState>,
  level: LevelFilter,
  mirror_stderr: bool,
}

struct LoggerState {
  file: Option<File>,
  written: u64,
}

impl FileLogger {
  fn open(path: &Path, level: LevelFilter) -> std::io::Result<Self> {
    let mut options = OpenOptions::new();
    options.create_new(true).append(true);
    #[cfg(unix)]
    {
      use std::os::unix::fs::OpenOptionsExt;
      options.mode(0o600);
    }
    let file = options.open(path)?;
    Ok(Self {
      state: Mutex::new(LoggerState {
        file: Some(file),
        written: 0,
      }),
      level,
      mirror_stderr: cfg!(debug_assertions),
    })
  }
}

impl Log for FileLogger {
  fn enabled(&self, metadata: &Metadata<'_>) -> bool {
    metadata.level() <= self.level
  }

  fn log(&self, record: &Record<'_>) {
    if !self.enabled(record.metadata()) {
      return;
    }
    let line = format_line(record);
    let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.written.saturating_add(line.len() as u64) > MAX_LOG_BYTES {
      if let Some(file) = state.file.as_mut() {
        let _ = file.write_all(TRUNCATED_NOTICE);
        let _ = file.flush();
      }
      state.file = None;
      return;
    }
    let failed = match state.file.as_mut() {
      Some(file) => file.write_all(line.as_bytes()).and_then(|()| file.flush()).is_err(),
      None => return,
    };
    if failed {
      state.file = None;
      return;
    }
    state.written += line.len() as u64;
    drop(state);
    if self.mirror_stderr {
      // 直接写 stderr 而不是 eprint!：日志路径不能因为控制台被关掉而 panic。
      let _ = std::io::stderr().write_all(line.as_bytes());
    }
  }

  fn flush(&self) {
    let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let failed = match state.file.as_mut() {
      Some(file) => file.flush().is_err(),
      None => false,
    };
    if failed {
      state.file = None;
    }
  }
}

fn format_line(record: &Record<'_>) -> String {
  let mut message = record.args().to_string();
  if message.contains('\n') {
    message = message.replace('\n', "\n    ");
  }
  format!(
    "{} {:<5} {}: {}\n",
    Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
    record.level(),
    record.target(),
    message
  )
}

fn prune(dir: &Path) {
  prune_kind(dir, APP_PREFIX);
  prune_kind(dir, PANIC_PREFIX);
}

fn prune_kind(dir: &Path, prefix: &str) {
  let Ok(entries) = fs::read_dir(dir) else {
    return;
  };
  let mut names: Vec<(String, PathBuf)> = entries
    .flatten()
    .filter_map(|entry| {
      let name = entry.file_name().into_string().ok()?;
      if name.starts_with(prefix) && name.ends_with(".log") {
        Some((name, entry.path()))
      } else {
        None
      }
    })
    .collect();
  names.sort_by(|a, b| b.0.cmp(&a.0));
  for (_, path) in names.into_iter().skip(KEEP_PER_KIND) {
    let _ = fs::remove_file(path);
  }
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

struct PanicReport<'a> {
  build: BuildInfo,
  payload: &'a str,
  location: &'a str,
  thread_name: &'a str,
  thread_id: &'a str,
  log_path: &'a Path,
  log_tail: &'a str,
  backtrace: &'a str,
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
    report.payload,
    report.location,
    report.log_path.display(),
    report.backtrace,
    TAIL_LINES,
    tail,
  )
}

fn write_panic_report(dir: &Path, body: &str) -> Option<PathBuf> {
  let path = dir.join(format!("{PANIC_PREFIX}{}.log", timestamp_stem()));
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

fn install_panic_hook(dir: PathBuf, log_path: PathBuf, build: BuildInfo) {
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
    let log_tail = read_log_tail(&log_path);
    // Display 是逐帧多行格式，比 Debug 的单行结构更适合人工阅读。
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
    let report = PanicReport {
      build,
      payload,
      location: &location,
      thread_name: &thread_name,
      thread_id: &thread_id,
      log_path: &log_path,
      log_tail: &log_tail,
      backtrace: &backtrace,
    };
    let body = format_panic_report(&report);
    let _ = write_panic_report(&dir, &body);
    // 同一进程里反复 panic 时也保持上限，不让崩溃文件无限增长。
    prune_kind(&dir, PANIC_PREFIX);
    IN_HOOK.store(false, Ordering::SeqCst);
    default_hook(info);
  }));
}

#[cfg(test)]
mod tests {
  use super::*;
  use log::{Level, Log, Record};
  use std::io::Write;

  fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-diagnostics-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
  }

  #[test]
  fn level_names_parse_case_insensitively() {
    assert_eq!(parse_level("off"), Some(LevelFilter::Off));
    assert_eq!(parse_level("WARN"), Some(LevelFilter::Warn));
    assert_eq!(parse_level("warning"), Some(LevelFilter::Warn));
    assert_eq!(parse_level("info"), Some(LevelFilter::Info));
    assert_eq!(parse_level("trace"), Some(LevelFilter::Trace));
    assert_eq!(parse_level("nonsense"), None);
  }

  #[test]
  fn log_line_has_timestamp_level_target_and_message() {
    let args = format_args!("hello");
    let record = Record::builder()
      .args(args)
      .level(Level::Info)
      .target("test.target")
      .build();
    let line = format_line(&record);
    assert!(line.contains("INFO"), "{line}");
    assert!(line.contains("test.target: hello"), "{line}");
    assert!(line.ends_with('\n'), "{line}");
  }

  #[test]
  fn multiline_messages_are_indented_under_one_prefix() {
    let args = format_args!("first\nsecond");
    let record = Record::builder()
      .args(args)
      .level(Level::Error)
      .target("test.target")
      .build();
    let line = format_line(&record);
    assert!(line.contains("first\n    second"), "{line}");
  }

  #[test]
  fn logger_writes_and_flushes_records() {
    let dir = temp_dir("logger");
    let path = dir.join("app-test.log");
    let logger = FileLogger::open(&path, LevelFilter::Info).expect("open logger");
    let args = format_args!("hello file");
    let record = Record::builder()
      .args(args)
      .level(Level::Info)
      .target("test.target")
      .build();
    logger.log(&record);
    logger.flush();
    drop(logger);
    let content = fs::read_to_string(&path).expect("read log");
    assert!(content.contains("hello file"), "{content}");
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn prune_keeps_the_newest_files_per_kind() {
    let dir = temp_dir("prune");
    for index in 0..(KEEP_PER_KIND + 5) {
      fs::write(dir.join(format!("{APP_PREFIX}20260101-0000{index:02}-1-000.log")), b"x").expect("write app log");
      fs::write(
        dir.join(format!("{PANIC_PREFIX}20260101-0000{index:02}-1-000.log")),
        b"x",
      )
      .expect("write panic log");
    }
    prune(&dir);
    let count = |prefix: &str| {
      fs::read_dir(&dir)
        .expect("read dir")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .count()
    };
    assert_eq!(count(APP_PREFIX), KEEP_PER_KIND);
    assert_eq!(count(PANIC_PREFIX), KEEP_PER_KIND);
    assert!(!dir.join(format!("{APP_PREFIX}20260101-000000-1-000.log")).exists());
    assert!(dir.join(format!("{APP_PREFIX}20260101-000024-1-000.log")).exists());
    let _ = fs::remove_dir_all(&dir);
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
    let _ = fs::remove_dir_all(&dir);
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
        .starts_with(PANIC_PREFIX)
    );
    assert_eq!(fs::read_to_string(path).expect("read report"), "report body");
    let _ = fs::remove_dir_all(&dir);
  }
}
