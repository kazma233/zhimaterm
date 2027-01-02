//! 分屏焦点回归：点击终端内容与键盘循环都必须把 AppState 的聚焦格、
//! 焦点描边一起切过去（ADR-075 收口后的焦点所有权）。

use nsh_core::geometry::{Points, point, size};
use nsh_core::platform::Os;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use std::time::Duration;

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

fn focus_ring_on(screen: &nsh_testing::Screen, pane: u32) -> bool {
  let id = format!("pane-focus-ring:{pane}");
  screen
    .layout_nodes()
    .iter()
    .any(|node| node.test_id.as_deref() == Some(id.as_str()))
}

fn wait_focus(app: &mut Headless, pane: u32) {
  app
    .wait_until(&format!("焦点在格 {pane}"), TIMEOUT, |screen| {
      focus_ring_on(screen, pane)
    })
    .unwrap_or_else(|error| {
      let ids: Vec<String> = app
        .screen()
        .layout_nodes()
        .into_iter()
        .filter_map(|node| node.test_id.as_deref().map(str::to_owned))
        .collect();
      panic!("{error}; ids={ids:?}");
    });
}

fn pane_text(screen: &nsh_testing::Screen, pane: u32) -> String {
  screen
    .match_texts(&format!("id:terminal-grid:{pane}"))
    .unwrap()
    .concat()
}

#[test]
fn clicking_and_cycling_split_panes_moves_app_focus() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-pane-focus-{}", std::process::id()));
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
  app.settle();
  wait_focus(&mut app, 2);

  // 终端交互层承接按压：nsh Terminal 的隐藏输入与外层 AppState 必须一起切。
  app
    .press_at("id:terminal-interaction:1", point(Points(80.0), Points(120.0)))
    .unwrap();
  wait_focus(&mut app, 1);
  assert!(!focus_ring_on(app.screen(), 2), "旧格不应继续显示焦点描边");

  let next = if cfg!(target_os = "macos") {
    "cmd+alt+right"
  } else {
    "ctrl+alt+right"
  };
  app.press_key(next).unwrap();
  wait_focus(&mut app, 2);

  // 点击切格后的第一次键入必须立刻进被点击的格，不能滞留在旧格的
  // 隐藏输入缓冲区里。用 shell 回显做 PTY 级断言。
  let marker = "ZM_PANE_FOCUS_MARKER";
  app
    .press_at("id:terminal-interaction:1", point(Points(80.0), Points(120.0)))
    .unwrap();
  app.press_char(&format!("echo {marker}")).unwrap();
  app.press_key("enter").unwrap();
  app
    .wait_until("新焦点格执行键入的命令", TIMEOUT, |screen| {
      pane_text(screen, 1).contains(marker)
    })
    .unwrap_or_else(|error| {
      panic!(
        "{error}; pane1={:?}, pane2={:?}",
        pane_text(app.screen(), 1),
        pane_text(app.screen(), 2)
      )
    });
  assert!(!pane_text(app.screen(), 2).contains(marker), "输入不得进入旧格");
}
