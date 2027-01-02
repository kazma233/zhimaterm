//! NSH-17 / 设计 7.3：终端交互层对读屏隐藏，名称由 Terminal 的
//! accessibility label 提供。

use nsh_core::geometry::{Points, size};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use std::time::Duration;

fn find_test_id(app: &Headless, prefix: &str) -> Option<String> {
  app
    .screen()
    .layout_nodes()
    .into_iter()
    .filter_map(|node| node.test_id.map(|id| id.to_string()))
    .find(|id| id.starts_with(prefix))
}

#[test]
fn terminal_is_named_for_screen_readers_and_the_interaction_layer_is_hidden() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-terminal-a11y-test-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试是可执行文件里的唯一应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let config = EngineConfig {
    viewport: size(Points(1080.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  let mut app = Headless::start(config).unwrap();
  app.wait_for("id:terminal-pane").unwrap();
  app
    .wait_until("terminal view", Duration::from_secs(5), |screen| {
      screen
        .layout_nodes()
        .iter()
        .any(|node| node.test_id.as_ref().is_some_and(|id| id.starts_with("terminal-view:")))
    })
    .unwrap();

  let view_id = find_test_id(&app, "terminal-view:").expect("terminal view id");
  let interaction_id = find_test_id(&app, "terminal-interaction:").expect("terminal interaction id");
  let pane = view_id.strip_prefix("terminal-view:").unwrap();
  let expected = format!("终端 {pane}");

  let terminal = app
    .screen()
    .accessibility(Some(&format!("id:{view_id}")))
    .unwrap()
    .expect("the terminal is on screen");
  let named = terminal.label.as_deref() == Some(expected.as_str())
    || terminal.name == expected
    || terminal.children.iter().any(|child| {
      child.label.as_deref() == Some(expected.as_str())
        || child.name == expected
        || child
          .children
          .iter()
          .any(|leaf| leaf.label.as_deref() == Some(expected.as_str()) || leaf.name == expected)
    });
  assert!(named, "Terminal 必须向读屏暴露稳定名称：{terminal:?}");

  assert!(
    app
      .screen()
      .accessibility(Some(&format!("id:{interaction_id}")))
      .unwrap()
      .is_none(),
    "透明交互层必须从无障碍树隐藏"
  );
}
