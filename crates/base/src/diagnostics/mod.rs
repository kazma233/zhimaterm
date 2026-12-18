//! 进程诊断日志与崩溃报告（ADR-068；架构口径见 ADR-075）。
//!
//! 全进程唯一的日志管线：自有代码与依赖的 `log` 记录在这里按 target 过滤、
//! 补上线程与 span 上下文、落盘。每次运行写独立日志；写失败只停写，绝不
//! 影响应用。会话输出不在这里：ADR-066 已退役会话输出日志，本模块只记录
//! 进程诊断元数据。
//!
//! - `filter`：级别 × 通道的过滤（环境指令 + 运行时覆盖）
//! - `logger`：落盘与行格式
//! - `span`：线程本地的 span 栈，以及 crate 根的 `span!` / `event!` 宏
//! - `panic`：panic hook 与报告
//! - `files`：文件命名与保留

mod files;
mod filter;
mod logger;
mod panic;
mod span;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;

use log::LevelFilter;

pub use span::{Span, emit, target_enabled};

/// 编排追踪通道（ADR-075 §7）：外壳与界面层的编排动作统一走这个 target，
/// 设置「诊断」页的开关在运行时调它的级别。
pub const TRACE_TARGET: &str = "zhimaterm_trace";

/// 进程内的过滤表句柄：logger 持有一份，运行时覆盖经它改同一份。
static FILTER: OnceLock<Arc<filter::Filter>> = OnceLock::new();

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
  files::prune(&dir);

  let log_path = dir.join(files::file_name(files::APP_PREFIX));
  let filter = FILTER.get_or_init(|| Arc::new(filter::Filter::default())).clone();
  let parsed = filter::from_env();
  filter.reset(parsed.clone());
  let logger = logger::FileLogger::open(&log_path, filter.clone()).ok()?;
  log::set_boxed_logger(Box::new(logger)).ok()?;
  log::set_max_level(filter.max_level());
  announce(&filter, &parsed.invalid);
  panic::install(dir.clone(), log_path.clone(), build);
  Some(Diagnostics { dir, log_path })
}

/// 运行时调整单个 target 的级别（ADR-075 §3）：`Some` 盖过启动时的环境指令，
/// `None` 撤掉覆盖、回落到环境指令。诊断没初始化时没有管线可调，静默无效。
pub fn set_target_level(target: &str, level: Option<LevelFilter>) {
  let Some(filter) = FILTER.get() else {
    return;
  };
  filter.set_target_level(target, level);
  log::set_max_level(filter.max_level());
}

/// 生效配置与写坏的指令写进日志开头：事后看文件就知道当时放了什么进来。
fn announce(filter: &filter::Filter, invalid: &[String]) {
  log::info!(
    target: filter::DIAGNOSTICS_TARGET,
    "diagnostics.filter {}",
    filter.describe()
  );
  for directive in invalid {
    log::warn!(
      target: filter::DIAGNOSTICS_TARGET,
      "diagnostics.invalid_directive directive={directive} used=info"
    );
  }
}

/// 单测共用的临时目录：按用例名与进程号隔离，建前先清。
#[cfg(test)]
pub(crate) fn temp_dir(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("zhimaterm-diagnostics-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).expect("create temp dir");
  dir
}
