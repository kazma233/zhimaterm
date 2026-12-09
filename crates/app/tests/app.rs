//! nsh 根组件的无窗口冒烟：应用挂载、本地会话与主题切换。

use nsh_core::geometry::{Points, size};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use zhimaterm_connections::connections::{SavedConnection, SavedCredentials};

#[test]
fn app_mounts_and_switches_theme() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-app-test-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试进程只启动一个应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let config = EngineConfig {
    viewport: size(Points(1080.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  let saved: Vec<SavedConnection> = (0..24)
    .map(|index| SavedConnection {
      id: format!("conn-{index}"),
      name: Some(format!("server-{index:02}")),
      host: format!("host-{index:02}.example.com"),
      port: 22,
      user: "tester".to_owned(),
      credentials: SavedCredentials::default(),
      forward_agent: false,
      forwards: Vec::new(),
      remember_password: false,
      jump: None,
    })
    .collect();
  std::fs::write(dir.join("connections.json"), serde_json::to_vec_pretty(&saved).unwrap()).unwrap();
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();
  // 分屏必须真的建出第二个会话，而不是留下空 pane（PaneTree::split 会把
  // 焦点移到新格，源 entry 必须在调用前捕获）。
  app.press_key("cmd+d").unwrap();
  let panes = app
    .screen()
    .layout_nodes()
    .into_iter()
    .filter(|node| node.test_id.as_deref() == Some("terminal-pane"))
    .count();
  assert_eq!(panes, 2, "Cmd+D creates a second terminal pane");
  // 收掉第二个格，后续断言回到单格布局。
  app.press_key("cmd+w").unwrap();
  assert!(app.screen().texts().iter().any(|text| text.contains("会话")));
  // 主题入口打开下拉；选中一项后当前主题文本跟着变，下拉保持展开（ADR-022）。
  app.press("切换主题").unwrap();
  app.wait_for("Dracula").unwrap();
  let panel_height = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find(|node| node.test_id.as_deref() == Some("theme-panel"))
    .map(|node| f32::from(node.bounds.size.height))
    .unwrap_or(0.0);
  assert_eq!(panel_height, 520.0, "the theme list has room to show");
  let dracula = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find_map(|node| {
      node.text.as_ref().and_then(|text| {
        format!("{:?}", text.text)
          .contains("Dracula")
          .then_some((f32::from(node.bounds.origin.y), f32::from(node.bounds.size.height)))
      })
    })
    .expect("the theme row is laid out");
  assert!(
    dracula.1 > 0.0 && dracula.0 < 558.0,
    "the theme row is visible: {dracula:?}"
  );
  app.press("Dracula").unwrap();
  assert!(app.screen().texts().contains(&"Dracula"));
  let saved = std::fs::read_to_string(dir.join("settings.json")).unwrap_or_default();
  assert!(saved.contains("Dracula"), "the pick is persisted: {saved}");

  // 设置模态：左右分栏导航可切换，右栏只画当前分类。
  app.press("设置").unwrap();
  app.wait_for("打开设置文件").unwrap();
  for node in app.screen().layout_nodes() {
    match node.test_id.as_deref() {
      Some("title-bar") => assert_eq!(f32::from(node.bounds.size.height), 34.0),
      Some("sidebar") => assert_eq!(f32::from(node.bounds.size.width), 340.0),
      Some("settings-card") => {
        assert_eq!(f32::from(node.bounds.size.width), 760.0);
        assert!(f32::from(node.bounds.origin.x) >= 0.0);
      }
      _ => {}
    }
  }
  app.press("终端").unwrap();
  app.wait_for("滚动历史行数").unwrap();
  app.wait_for("终端核心（仅影响新会话）").unwrap();
  app.press("Agent hooks").unwrap();
  app.wait_for("Claude Code").unwrap();
  app.press("取消 esc").unwrap();

  // SSH 连接：列表优先，空列表有引导，新建进入表单。
  app.press("SSH 会话").unwrap();
  app.wait_for("新建连接").unwrap();
  app.wait_for("server-00").unwrap();
  let list_height = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find(|node| node.test_id.as_deref() == Some("connect-list"))
    .map(|node| f32::from(node.bounds.size.height))
    .unwrap_or(0.0);
  assert_eq!(list_height, 360.0, "the saved connections scroll");
  app.press("新建连接").unwrap();
  app.wait_for("保存并连接").unwrap();
  app.press("返回列表").unwrap();
  app.wait_for("新建连接").unwrap();
  app.press("关闭").unwrap();
  drop(app);
  let _ = std::fs::remove_dir_all(&dir);
}
