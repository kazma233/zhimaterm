//! 落盘与行格式（ADR-068 §2 / §4，ADR-075 §4 / §9）。
//!
//! 每条记录写后立即 flush：原生 abort 不会给进程收尾机会，缓冲会丢掉最后
//! 一段上下文。运行时写失败只停写这个 logger，不上抛。

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use chrono::Local;
use log::{Log, Metadata, Record};

use super::filter::Filter;
use super::span;

pub(super) const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
const TRUNCATED_NOTICE: &[u8] = b"(log truncated: size limit reached)\n";
/// 线程列的最小宽度：放下 `zhimaterm-pty-reader` 这类名字，列基本对得齐。
const THREAD_WIDTH: usize = 20;

thread_local! {
  /// 线程标签：有名线程取名字，无名线程用 `#<序号>`；每个线程只解析一次。
  static THREAD_LABEL: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// 无名线程的序号来源：不依赖 `ThreadId` 的表示形式，只保证进程内唯一。
static UNNAMED_THREADS: AtomicU64 = AtomicU64::new(1);

pub(super) struct FileLogger {
  state: Mutex<LoggerState>,
  filter: Arc<Filter>,
  mirror_stderr: bool,
}

struct LoggerState {
  file: Option<File>,
  written: u64,
}

impl FileLogger {
  pub(super) fn open(path: &Path, filter: Arc<Filter>) -> std::io::Result<Self> {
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
      filter,
      mirror_stderr: cfg!(debug_assertions),
    })
  }
}

impl Log for FileLogger {
  fn enabled(&self, metadata: &Metadata<'_>) -> bool {
    self.filter.allows(metadata.level(), metadata.target())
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
  let mut line = format!(
    "{} {:<5} [{:<width$}] {}: ",
    Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
    record.level(),
    thread_label(),
    record.target(),
    width = THREAD_WIDTH
  );
  // span 链跟在 target 后面：单独看一行也能归因，不必回翻进出记录
  if let Some(chain) = span::chain() {
    line.push_str(&chain);
    line.push_str(": ");
  }
  line.push_str(&message);
  line.push('\n');
  line
}

fn thread_label() -> String {
  THREAD_LABEL
    .try_with(|cell| {
      let mut slot = cell.borrow_mut();
      if let Some(label) = slot.as_ref() {
        return label.clone();
      }
      let current = thread::current();
      let label = current.name().map_or_else(
        || format!("#{}", UNNAMED_THREADS.fetch_add(1, Ordering::Relaxed)),
        str::to_owned,
      );
      *slot = Some(label.clone());
      label
    })
    // 线程本地存储已销毁（线程收尾期还在写日志）：不为一行日志再 panic
    .unwrap_or_else(|_| "?".to_owned())
}

#[cfg(test)]
mod tests {
  use super::*;
  use log::LevelFilter;

  use crate::diagnostics::filter;
  use crate::diagnostics::temp_dir;

  /// 用一条真实形态的记录跑断言：`format_args!` 的临时值必须活在语句内，
  /// 所以记录在这里建、就地交给闭包。
  fn with_record<R>(level: log::Level, target: &str, message: &str, check: impl FnOnce(&Record<'_>) -> R) -> R {
    let args = format_args!("{message}");
    check(&Record::builder().args(args).level(level).target(target).build())
  }

  fn line(level: log::Level, target: &str, message: &str) -> String {
    with_record(level, target, message, format_line)
  }

  fn open(path: &Path, spec: &str) -> FileLogger {
    let filter = Filter::default();
    filter.reset(filter::parse(spec));
    FileLogger::open(path, Arc::new(filter)).expect("open logger")
  }

  #[test]
  fn log_line_has_timestamp_level_thread_target_and_message() {
    let line = line(log::Level::Info, "test.target", "hello");
    assert!(line.contains("INFO  ["), "{line}");
    assert!(line.contains("] test.target: hello"), "{line}");
    assert!(line.ends_with('\n'), "{line}");
    assert!(!line.contains(" › "), "没有在途 span 时不出现链分隔符: {line}");
  }

  #[test]
  fn log_line_names_the_calling_thread() {
    let line = std::thread::Builder::new()
      .name("zhimaterm-it".into())
      .spawn(|| line(log::Level::Info, "test.target", "hello"))
      .expect("spawn named thread")
      .join()
      .expect("join");
    let column = format!("[{:<width$}]", "zhimaterm-it", width = THREAD_WIDTH);
    assert!(line.contains(&column), "{line}");
  }

  #[test]
  fn log_line_carries_the_span_chain() {
    let _outer = span::Span::enter("t", "update_app", &[]);
    let line = {
      let _inner = span::Span::enter("t", "activate", &[("index", &3)]);
      line(log::Level::Error, "zhimaterm_app", "sidebar_click")
    };
    assert!(
      line.contains("zhimaterm_app: update_app › activate{index=3}: sidebar_click"),
      "{line}"
    );
  }

  #[test]
  fn multiline_messages_are_indented_under_one_prefix() {
    let line = line(log::Level::Error, "test.target", "first\nsecond");
    assert!(line.contains("first\n    second"), "{line}");
  }

  #[test]
  fn logger_writes_and_flushes_records() {
    let dir = temp_dir("logger");
    let path = dir.join("app-test.log");
    let logger = open(&path, "info");
    with_record(log::Level::Info, "test.target", "hello file", |record| {
      logger.log(record)
    });
    logger.flush();
    drop(logger);
    let content = std::fs::read_to_string(&path).expect("read log");
    assert!(content.contains("hello file"), "{content}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn logger_drops_records_outside_each_targets_level() {
    let dir = temp_dir("levels");
    let path = dir.join("app-levels.log");
    let logger = open(&path, "warn,zhimaterm_trace=debug");
    for (level, target, message) in [
      (log::Level::Info, "gpui", "dropped by default"),
      (log::Level::Debug, "zhimaterm_trace", "kept by target"),
      (log::Level::Debug, "zhimaterm_session", "dropped by target"),
    ] {
      with_record(level, target, message, |record| logger.log(record));
    }
    drop(logger);
    let content = std::fs::read_to_string(&path).expect("read log");
    assert!(content.contains("kept by target"), "{content}");
    assert!(!content.contains("dropped"), "{content}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn a_runtime_override_reaches_the_installed_logger() {
    let dir = temp_dir("override");
    let filter = Arc::new(Filter::default());
    filter.reset(filter::parse("info"));
    let logger = FileLogger::open(&dir.join("app-override.log"), filter.clone()).expect("open logger");
    // 覆盖落在 logger 持有的同一份过滤表上，不用重建 logger
    let before = with_record(log::Level::Debug, "zhimaterm_trace", "trace line", |record| {
      logger.enabled(record.metadata())
    });
    assert!(!before, "info 放不进 debug");
    filter.set_target_level("zhimaterm_trace", Some(LevelFilter::Debug));
    let after = with_record(log::Level::Debug, "zhimaterm_trace", "trace line", |record| {
      logger.enabled(record.metadata())
    });
    assert!(after);
    let _ = std::fs::remove_dir_all(&dir);
  }
}
