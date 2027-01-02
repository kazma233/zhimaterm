//! nsh 根组件的无窗口冒烟：应用挂载、本地会话与主题切换。

use nsh_core::geometry::{Points, size};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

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
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();
  app.wait_for("id:run-panel").unwrap();
  app.wait_for("本地进程").unwrap();
  // ADR-080：左栏只剩搜索与会话列表，右侧运行面板默认展开。
  let nodes = app.screen().layout_nodes();
  assert!(
    nodes
      .iter()
      .any(|node| node.test_id.as_deref() == Some("session-filter"))
  );
  assert!(
    nodes
      .iter()
      .any(|node| node.test_id.as_deref().is_some_and(|id| id.starts_with("session-row:")))
  );
  assert!(nodes.iter().any(|node| node.test_id.as_deref() == Some("run-panel")));
  assert!(!app.screen().shows("会话"), "左栏不再有会话/运行段切换");
  assert!(!app.screen().shows("运行"), "运行入口只剩 Ctrl+/");
  // 分屏必须真的建出第二个会话，而不是留下空 pane（PaneTree::split 会把
  // 焦点移到新格，源 entry 必须在调用前捕获）。
  let split = if cfg!(target_os = "macos") {
    "cmd+d"
  } else {
    "ctrl+shift+d"
  };
  app.press_key(split).unwrap();
  let panes = app
    .screen()
    .layout_nodes()
    .into_iter()
    .filter(|node| node.test_id.as_deref() == Some("terminal-pane"))
    .count();
  assert_eq!(panes, 2, "Cmd+D creates a second terminal pane");
  // 收掉第二个格，后续断言回到单格布局。
  let close = if cfg!(target_os = "macos") {
    "cmd+w"
  } else {
    "ctrl+shift+w"
  };
  app.press_key(close).unwrap();
  app.wait_for("本地进程").unwrap();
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

  // 收掉仍展开的主题下拉（ADR-022 选后保持展开）：nsh 0.9 起按压穿透
  // 交互遮罩直接报错（ERR_NSH_TEST_COVERED），不再放行到被盖住的按钮。
  app.press_key("escape").unwrap();

  // 设置模态：左右分栏导航可切换，右栏只画当前分类。
  app.press("设置").unwrap();
  app.wait_for("打开设置文件").unwrap();
  for node in app.screen().layout_nodes() {
    match node.test_id.as_deref() {
      Some("title-bar") => assert_eq!(f32::from(node.bounds.size.height), 34.0),
      Some("sidebar") => assert_eq!(f32::from(node.bounds.size.width), 280.0),
      Some("settings-card") => {
        assert_eq!(f32::from(node.bounds.size.width), 760.0);
        assert!(f32::from(node.bounds.origin.x) >= 0.0);
      }
      _ => {}
    }
  }
  // ADR-071：左栏四类固定顺序，默认落在「基本」，且右栏只画当前页字段。
  assert_eq!(
    app.screen().match_texts("id:settings-nav").unwrap(),
    vec!["基本终端会话AI"]
  );
  app.wait_for("界面字体").unwrap();
  app.wait_for("文本编辑器").unwrap();
  assert!(!app.screen().shows("终端字体"), "默认页不应画出终端页字段");
  let ui_size_default = app
    .screen()
    .input_text("label:界面字号")
    .unwrap()
    .expect("默认页有界面字号输入")
    .to_owned();

  app.press("终端").unwrap();
  app.wait_for("滚动历史行数").unwrap();
  app.wait_for("终端核心（仅影响新会话）").unwrap();
  app.wait_for("终端字体").unwrap();
  // 勾选标记必须随信号出现/消失，不能只更新背景。
  let checkmarks = |app: &nsh_testing::Headless| {
    app
      .screen()
      .layout_nodes()
      .iter()
      .filter(|node| node.test_id.as_deref() == Some("checkbox-check"))
      .count()
  };
  let checked = checkmarks(&app);
  app.press("连字（ligature）").unwrap();
  app.settle();
  assert_eq!(checkmarks(&app), checked - 1, "取消勾选后勾消失");
  app.press("连字（ligature）").unwrap();
  app.settle();
  assert_eq!(checkmarks(&app), checked, "重新勾选后勾出现");
  app.wait_for("恢复本页默认").unwrap();
  #[cfg(not(target_os = "macos"))]
  assert!(
    !app.screen().texts().iter().any(|text| text.contains("作为 Alt")),
    "⌥ 作为 Alt 只应出现在 macOS"
  );
  let terminal_size_default = app
    .screen()
    .input_text("label:终端字号")
    .unwrap()
    .expect("终端页有终端字号输入")
    .to_owned();
  let history_default = app
    .screen()
    .input_text("label:滚动历史行数")
    .unwrap()
    .expect("终端页有滚动历史输入")
    .to_owned();

  app.press("会话").unwrap();
  app.wait_for("本地 Shell").unwrap();
  app.wait_for("默认工作目录").unwrap();
  #[cfg(windows)]
  app.wait_for("PowerShell 工作目录同步").unwrap();
  app.wait_for("回滚记录目录").unwrap();
  app.wait_for("关闭后恢复会话内容").unwrap();
  let workdir_default = app
    .screen()
    .input_text("label:默认工作目录")
    .unwrap()
    .expect("会话页有默认工作目录输入")
    .to_owned();

  app.press("AI").unwrap();
  app.wait_for("Claude Code").unwrap();
  app.wait_for("重启后提示恢复 Agent 会话").unwrap();

  // 错误按「基本 → 终端 → 会话」分区；无论当时停在哪页，都切到首个出错字段所在页。
  app.press("基本").unwrap();
  app.wait_for("界面字体").unwrap();
  app.clear("label:界面字号").unwrap();
  app.type_text("label:界面字号", "not-a-number").unwrap();
  app.press("终端").unwrap();
  app.wait_for("滚动历史行数").unwrap();
  app.clear("label:滚动历史行数").unwrap();
  app.type_text("label:滚动历史行数", "not-a-number").unwrap();
  app.press("会话").unwrap();
  app.wait_for("本地 Shell").unwrap();
  app.press("应用 ↵").unwrap();
  app.wait_for("界面字体").unwrap();
  assert!(!app.screen().shows("本地 Shell"), "错误切页后只留出错页");
  assert!(
    app
      .screen()
      .texts()
      .iter()
      .any(|text| text.contains("界面字号需为数字")),
    "基本页应显示界面字号错误：{:?}",
    app.screen().texts()
  );
  app.clear("label:界面字号").unwrap();
  app.type_text("label:界面字号", &ui_size_default).unwrap();
  app.press("应用 ↵").unwrap();
  app.wait_for("滚动历史行数").unwrap();
  assert!(!app.screen().shows("界面字体"), "修好基本页后切到终端页");
  assert!(
    app
      .screen()
      .texts()
      .iter()
      .any(|text| text.contains("滚动历史需为整数行数")),
    "终端页应显示滚动历史错误"
  );
  app.clear("label:滚动历史行数").unwrap();
  app.type_text("label:滚动历史行数", &history_default).unwrap();
  app.press("会话").unwrap();
  app.wait_for("本地 Shell").unwrap();
  app.clear("label:默认工作目录").unwrap();
  app.type_text("label:默认工作目录", "relative").unwrap();
  app.press("基本").unwrap();
  app.wait_for("界面字体").unwrap();
  app.press("应用 ↵").unwrap();
  app.wait_for("本地 Shell").unwrap();
  assert!(!app.screen().shows("界面字体"), "会话页错误应切到会话页");
  assert!(
    app
      .screen()
      .texts()
      .iter()
      .any(|text| text.contains("工作目录必须是绝对路径")),
    "会话页应显示工作目录错误"
  );
  app.press("恢复本页默认").unwrap();
  assert_eq!(
    app.screen().input_text("label:默认工作目录").unwrap(),
    Some(workdir_default.as_str()),
    "会话页恢复默认会重置工作目录"
  );

  // 每类页面的「恢复本页默认」只重置自己的字段。
  app.press("基本").unwrap();
  app.wait_for("界面字体").unwrap();
  app.clear("label:界面字号").unwrap();
  app.type_text("label:界面字号", "20").unwrap();
  app.press("恢复本页默认").unwrap();
  assert_eq!(
    app.screen().input_text("label:界面字号").unwrap(),
    Some(ui_size_default.as_str())
  );

  app.press("终端").unwrap();
  app.wait_for("终端字号").unwrap();
  app.clear("label:终端字号").unwrap();
  app.type_text("label:终端字号", "20").unwrap();
  app.press("恢复本页默认").unwrap();
  assert_eq!(
    app.screen().input_text("label:终端字号").unwrap(),
    Some(terminal_size_default.as_str())
  );

  app.press("AI").unwrap();
  app.wait_for("重启后提示恢复 Agent 会话").unwrap();
  let ai_checks = checkmarks(&app);
  app.press("重启后提示恢复 Agent 会话").unwrap();
  app.settle();
  assert_eq!(checkmarks(&app), ai_checks - 1, "关闭 AI 恢复记录");
  app.press("恢复本页默认").unwrap();
  assert_eq!(checkmarks(&app), ai_checks, "AI 默认恢复记录开关");
  app.press("取消 esc").unwrap();

  drop(app);
  let _ = std::fs::remove_dir_all(&dir);
}
