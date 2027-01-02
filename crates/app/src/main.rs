// Windows release 构建隐藏控制台窗口。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! ZhimaTerm 入口：初始化诊断日志，打开 nsh 主窗口。
//!
//! 分层与依赖方向见 `docs/decisions/007-module-boundaries.md` 与 ADR-072：
//! - `zhimaterm-app`（本 crate，workspace 唯一 bin）只有外壳与视图；
//! - UI 框架依赖（nsh）只出现在本 crate 与 `zhimaterm-ui`，领域 crate 零 UI 框架；
//! - `main` 只做平台启动，组件根在 `lib.rs`。

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

use zhimaterm_app::App;

const NSH_JSON: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../nsh.json"));

fn nsh_config() -> serde_json::Value {
  serde_json::from_str(NSH_JSON).expect("nsh.json is valid JSON")
}

fn configured_root(config: &serde_json::Value) -> platform::Root {
  let window = config.get("window").expect("nsh.json declares the main window");
  let mut root = platform::Root::of::<App>().main_window_json(&window.to_string());
  if let Some(id) = config.get("id").and_then(serde_json::Value::as_str) {
    root = root.app_id(id);
  }
  if let Some(application) = config.get("application") {
    root = root.application_json(&application.to_string());
  }
  root
}

fn default_window_size(config: &serde_json::Value) -> (i32, i32) {
  let size = config
    .pointer("/window/defaultSize")
    .expect("nsh.json declares window.defaultSize");
  let width = size
    .get("width")
    .and_then(serde_json::Value::as_i64)
    .expect("window.defaultSize.width");
  let height = size
    .get("height")
    .and_then(serde_json::Value::as_i64)
    .expect("window.defaultSize.height");
  (width as i32, height as i32)
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
  // hook helper 是 Agent 子进程里的内部 CLI：必须在诊断与 GUI 初始化之前
  // 分流，不能因为一次 hook 事件拉起窗口或写进程日志。
  if let Some(code) = zhimaterm_session::agent_hook::maybe_run_cli() {
    std::process::exit(code);
  }
  // 必须在平台初始化之前：nsh 创建渲染设备时已经在用 log 记录诊断信息。
  let diagnostics = zhimaterm_base::diagnostics::init(zhimaterm_base::diagnostics::BuildInfo {
    name: "ZhimaTerm",
    version: env!("CARGO_PKG_VERSION"),
  });
  if let Some(diagnostics) = &diagnostics {
    log::info!(
      target: "zhimaterm_app",
      "app.start version={} os={} arch={} log={}",
      env!("CARGO_PKG_VERSION"),
      std::env::consts::OS,
      std::env::consts::ARCH,
      diagnostics.log_path().display()
    );
  } else {
    eprintln!("诊断日志初始化失败；应用继续启动");
  }
  let config = nsh_config();
  let root = configured_root(&config);
  let title = config
    .pointer("/window/title")
    .and_then(serde_json::Value::as_str)
    .unwrap_or("ZhimaTerm")
    .to_owned();
  let app_id = config
    .get("id")
    .and_then(serde_json::Value::as_str)
    .unwrap_or("me.kazma.zhimaterm")
    .to_owned();
  platform::run_app(
    platform::AppSource::Rust(root),
    platform::AppOptions {
      title,
      app_id,
      size: default_window_size(&config),
      ..Default::default()
    },
  )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn main() {
  eprintln!("ZhimaTerm 的桌面构建只支持 macOS、Linux 与 Windows；移动端请用 nsh run。");
}

#[cfg(test)]
mod tests {
  use super::{configured_root, default_window_size, nsh_config};

  #[test]
  fn nsh_window_options_reach_the_rust_root() {
    let config = nsh_config();
    let root = configured_root(&config);
    let window = root.main_window_ref().expect("nsh.json window reaches Root");
    let min = window.attributes.min_size.flatten().expect("minSize reaches Root");
    assert_eq!((min.width.0, min.height.0), (640.0, 320.0));
    let default = window.default_size.expect("defaultSize reaches Root");
    assert_eq!((default.width.0, default.height.0), (1280.0, 720.0));
    assert_eq!(default_window_size(&config), (1280, 720));
  }
}
