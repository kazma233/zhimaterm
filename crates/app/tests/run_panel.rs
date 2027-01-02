//! 右侧运行面板的无头交互：ADR-080 的默认展开、Ctrl+/ 开合与分屏焦点跟随。

use std::time::Duration;

use nsh_core::geometry::{Points, point, size};
use nsh_core::platform::Os;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{Headless, Screen};

const TIMEOUT: Duration = Duration::from_secs(5);

fn desktop_os() -> Os {
  if cfg!(target_os = "macos") {
    Os::MacOs
  } else if cfg!(target_os = "linux") {
    Os::Linux
  } else {
    Os::Windows
  }
}

fn process_row_ids(screen: &Screen) -> Vec<String> {
  screen
    .layout_nodes()
    .into_iter()
    .filter_map(|node| node.test_id.clone().map(|id| id.to_string()))
    .filter(|id| id.starts_with("process-row:"))
    .collect()
}

fn focus_ring_on(screen: &Screen, pane: u32) -> bool {
  let id = format!("pane-focus-ring:{pane}");
  screen
    .layout_nodes()
    .iter()
    .any(|node| node.test_id.as_deref() == Some(id.as_str()))
}

fn search_key() -> &'static str {
  if cfg!(target_os = "macos") {
    "cmd-f"
  } else {
    "ctrl+shift+f"
  }
}

#[test]
fn run_panel_defaults_open_toggles_and_follows_focused_pane() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-run-panel-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试二进制只启动一个应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let mut config = EngineConfig {
    viewport: size(Points(1080.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  config.environment.os = desktop_os();
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();
  app.wait_for("id:run-panel").unwrap();
  app.wait_for("本地进程").unwrap();
  app
    .wait_until("首个会话的进程树", TIMEOUT, |screen| {
      !process_row_ids(screen).is_empty()
    })
    .unwrap();
  let first_pane_rows = process_row_ids(app.screen());
  let first_pane_root = first_pane_rows.first().cloned().expect("根进程行");

  // 侧栏搜索持焦时收起面板不抢焦点，后面的输入继续落在搜索框。
  app.type_text("id:session-filter", "a").unwrap();
  app.press_key("ctrl+/").unwrap();
  app.wait_for_gone("id:run-panel", TIMEOUT).unwrap();
  app.settle();
  app.press_char("b").unwrap();
  app.press_char("c").unwrap();
  app.settle();
  assert_eq!(
    app.screen().input_text("id:session-filter").ok().flatten(),
    Some("abc"),
    "侧栏搜索持焦时收起面板后仍能继续输入"
  );
  app.press("text:清空搜索").unwrap();

  app.press_key("ctrl+/").unwrap();
  app.wait_for("id:run-panel").unwrap();
  app.wait_for("本地进程").unwrap();

  let split = if cfg!(target_os = "macos") {
    "cmd+d"
  } else {
    "ctrl+shift+d"
  };
  app.press_key(split).unwrap();
  app
    .wait_until("两个分屏", TIMEOUT, |screen| {
      screen
        .layout_nodes()
        .iter()
        .filter(|node| node.test_id.as_deref() == Some("terminal-pane"))
        .count()
        == 2
    })
    .unwrap();
  app
    .wait_until("新格获得焦点", TIMEOUT, |screen| focus_ring_on(screen, 2))
    .unwrap();
  assert!(app.screen().matches("id:run-panel").unwrap(), "分屏后运行面板仍在");
  app
    .wait_until("面板跟随新焦格", TIMEOUT, |screen| {
      process_row_ids(screen)
        .first()
        .is_some_and(|root| root != &first_pane_root)
    })
    .unwrap();
  let second_pane_root = process_row_ids(app.screen()).first().cloned().expect("新格根进程行");

  // 点回旧格：焦点描边与运行面板都必须切回旧格的进程树。
  app
    .press_at("id:terminal-interaction:1", point(Points(80.0), Points(120.0)))
    .unwrap();
  app
    .wait_until("旧格重新获得焦点", TIMEOUT, |screen| focus_ring_on(screen, 1))
    .unwrap();
  app
    .wait_until("面板跟随旧焦格", TIMEOUT, |screen| {
      process_row_ids(screen).first() == Some(&first_pane_root)
    })
    .unwrap();
  assert!(app.screen().matches("id:run-panel").unwrap(), "切格后运行面板仍在");
  assert!(app.screen().shows("本地进程"));
  assert_ne!(first_pane_root, second_pane_root, "两个会话的根进程不同");

  // 侧栏搜索持焦时收起面板：焦点留在搜索框，后续输入继续落到它。
  app.type_text("id:session-filter", "keep").unwrap();
  app.press_key("ctrl+/").unwrap();
  app.wait_for_gone("id:run-panel", TIMEOUT).unwrap();
  app.settle();
  app.press_char("d").unwrap();
  app.settle();
  assert_eq!(
    app.screen().input_text("id:session-filter").ok().flatten(),
    Some("keepd"),
    "侧栏搜索持焦时收起面板不得抢走焦点"
  );

  app.press_key("ctrl+/").unwrap();
  app.wait_for("id:run-panel").unwrap();

  // 终端搜索持焦时同样只收起面板，不把焦点交回终端。
  app.press_key(search_key()).unwrap();
  app.wait_for("id:terminal-search-overlay").unwrap();
  app.type_text("id:terminal-search-input", "abc").unwrap();
  app.press_key("ctrl+/").unwrap();
  app.wait_for_gone("id:run-panel", TIMEOUT).unwrap();
  app.settle();
  app.press_char("d").unwrap();
  app.settle();
  assert_eq!(
    app.screen().input_text("id:terminal-search-input").ok().flatten(),
    Some("abcd"),
    "终端搜索持焦时收起面板不得抢走焦点"
  );
  app.press_key(search_key()).unwrap();
  app.wait_for_gone("id:terminal-search-overlay", TIMEOUT).unwrap();

  // 探针详情持焦时收起面板：详情随面板销毁，焦点归还终端。
  app.press_key("ctrl+/").unwrap();
  app.wait_for("id:run-panel").unwrap();
  app
    .wait_until("详情前的进程行", TIMEOUT, |screen| {
      !process_row_ids(screen).is_empty()
    })
    .unwrap();
  let row_id = process_row_ids(app.screen()).first().cloned().expect("进程行");
  app.press(&format!("id:{row_id}")).unwrap();
  app.wait_for("id:process-detail-card").unwrap();
  app.press_key("ctrl+/").unwrap();
  app.wait_for_gone("id:run-panel", TIMEOUT).unwrap();
  app.wait_for_gone("id:process-detail-card", TIMEOUT).unwrap();
  let marker = "ZM_RUN_PANEL";
  app.press_char(&format!("echo {marker}")).unwrap();
  app.press_key("enter").unwrap();
  app
    .wait_until("终端实际键入应到达 PTY", TIMEOUT, |screen| {
      screen.shows(marker)
    })
    .unwrap();

  drop(app);
  let _ = std::fs::remove_dir_all(&dir);
}
