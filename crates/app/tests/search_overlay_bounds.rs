//! 终端搜索条在 1080 与最小 640 窗口中都被 pane 宽度夹住，不越过两侧停靠栏。

use std::time::Duration;

use nsh_core::{
  geometry::{Points, size},
  platform::Os,
};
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

fn search_key() -> &'static str {
  if cfg!(target_os = "macos") {
    "cmd-f"
  } else {
    "ctrl+shift+f"
  }
}

fn assert_search_inside_pane(screen: &Screen) {
  let nodes = screen.layout_nodes();
  let pane = nodes
    .iter()
    .find(|node| node.test_id.as_deref() == Some("terminal-pane"))
    .expect("terminal pane");
  let overlay = nodes
    .iter()
    .find(|node| node.test_id.as_deref() == Some("terminal-search-overlay"))
    .expect("terminal search overlay");
  assert!(!overlay.hidden, "搜索条可见");
  let pane_left = f32::from(pane.bounds.origin.x);
  let pane_width = f32::from(pane.bounds.size.width);
  let overlay_left = f32::from(overlay.bounds.origin.x);
  let overlay_width = f32::from(overlay.bounds.size.width);
  let expected = (pane_width - 16.0).clamp(0.0, 380.0);
  assert!(
    (overlay_width - expected).abs() <= 1.0,
    "搜索条取 pane 宽减左右 8px 且不超过 380：pane={pane_width}, overlay={overlay_width}, expected={expected}"
  );
  assert!(overlay_left >= pane_left + 7.0, "不越过 pane 左缘");
  assert!(
    overlay_left + overlay_width <= pane_left + pane_width - 7.0,
    "不越过 pane 右缘"
  );
}

#[test]
fn search_overlay_is_clamped_at_1080_and_640() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-search-bounds-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试二进制只有一个场景，期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }

  for (width, height) in [(1080.0, 720.0), (640.0, 320.0)] {
    let mut config = EngineConfig {
      viewport: size(Points(width), Points(height)),
      ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
    };
    config.environment.os = desktop_os();
    let mut app = Headless::start(config).unwrap();
    app.wait_for("id:terminal-pane").unwrap();
    app.press_key(search_key()).unwrap();
    app.wait_for("id:terminal-search-overlay").unwrap();
    app.settle();
    assert_search_inside_pane(app.screen());
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:terminal-search-overlay", TIMEOUT).unwrap();
    drop(app);
  }

  let _ = std::fs::remove_dir_all(&dir);
}
