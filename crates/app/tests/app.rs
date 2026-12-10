//! nsh 根组件的无窗口冒烟：应用挂载、本地会话与主题切换。

use nsh_core::geometry::{Points, size};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use zhimaterm_connections::connections::{SavedConnection, SavedCredentials, SavedForward};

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

  // 收掉仍展开的主题下拉（ADR-022 选后保持展开）：nsh 0.9 起按压穿透
  // 交互遮罩直接报错（ERR_NSH_TEST_COVERED），不再放行到被盖住的按钮。
  app.press_key("escape").unwrap();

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
  // 勾选标记必须随信号出现/消失，不能只更新背景。
  let checkmarks = |app: &nsh_testing::Headless| {
    app
      .screen()
      .layout_nodes()
      .iter()
      .filter(|node| node.text.as_ref().is_some_and(|text| text.text.text == "✓"))
      .count()
  };
  let checked = checkmarks(&app);
  app.press("连字（ligature）").unwrap();
  app.settle();
  assert_eq!(checkmarks(&app), checked - 1, "取消勾选后勾消失");
  app.press("连字（ligature）").unwrap();
  app.settle();
  assert_eq!(checkmarks(&app), checked, "重新勾选后勾出现");
  app.press("终端").unwrap();
  app.wait_for("滚动历史行数").unwrap();
  app.wait_for("终端核心（仅影响新会话）").unwrap();
  app.wait_for("恢复本页默认").unwrap();
  #[cfg(not(target_os = "macos"))]
  assert!(
    !app.screen().texts().iter().any(|text| text.contains("作为 Alt")),
    "⌥ 作为 Alt 只应出现在 macOS"
  );
  app.press("新会话").unwrap();
  app.wait_for("默认工作目录").unwrap();
  #[cfg(windows)]
  app.wait_for("PowerShell 工作目录同步").unwrap();
  app.press("会话记录").unwrap();
  app.wait_for("回滚记录目录").unwrap();
  app.press("Agent hooks").unwrap();
  app.wait_for("Claude Code").unwrap();
  app.press("取消 esc").unwrap();

  // SSH 连接：列表优先，编辑是第二层，完整的四分区表单常显（ADR-048）。
  app.press("SSH 会话").unwrap();
  app.wait_for("新建连接").unwrap();
  app.wait_for("server-00").unwrap();
  let nodes = app.screen().layout_nodes();
  let card = nodes
    .iter()
    .find(|node| node.test_id.as_deref() == Some("connect-card"))
    .expect("连接模态卡片");
  let list = nodes
    .iter()
    .find(|node| node.test_id.as_deref() == Some("connect-list"))
    .expect("连接列表滚动区");
  let list_height = f32::from(list.bounds.size.height);
  assert!(list_height > 300.0, "24 条保存的连接应把列表撑到封顶后内部滚动");
  let card_right = f32::from(card.bounds.origin.x) + f32::from(card.bounds.size.width);
  let list_right = f32::from(list.bounds.origin.x) + f32::from(list.bounds.size.width);
  assert!(
    (card_right - list_right).abs() < 2.0,
    "列表滚动条贴卡片右缘：card={card_right} list={list_right}"
  );
  app.press("新建连接").unwrap();
  for text in [
    "目标",
    "认证信息",
    "跳板机",
    "端口转发",
    "经跳板机连接",
    "＋ 添加转发规则",
  ] {
    app.wait_for(text).unwrap();
  }
  app.wait_for("保存 ⏎").unwrap();
  app.wait_for("保存并连接").unwrap();
  app.wait_for("返回 esc").unwrap();
  app.press("返回 esc").unwrap();
  app.wait_for("新建连接").unwrap();
  // 第二轮：真正填一条带跳板与 agent 转发的连接并保存，验证完整表单落盘。
  app.press("新建连接").unwrap();
  app.wait_for("保存 ⏎").unwrap();
  app.type_text("id:connect-name", "smoke").unwrap();
  app.press("经跳板机连接").unwrap();
  app
    .type_text("id:connect-jump-target", "bastion.example.com:2200")
    .unwrap();
  app.type_text("id:connect-jump-user", "jumpuser").unwrap();
  app.press("转发 agent 到远端").unwrap();
  app.press("＋ 添加转发规则").unwrap();
  app.wait_for("转发到").unwrap();
  app.type_text("id:connect-forward-0-listen", "8080").unwrap();
  app
    .type_text("id:connect-forward-0-target-host", "db.internal")
    .unwrap();
  app.type_text("id:connect-forward-0-target-port", "5432").unwrap();
  // 最后填主机再保存：提交前会把粘贴的 user@host:port 拆进用户/端口。
  app.type_text("id:connect-host", "tester@example.com:2222").unwrap();
  app.press("保存 ⏎").unwrap();
  app.wait_for("新建连接").unwrap();
  app.wait_for("smoke").unwrap();
  let stored: Vec<SavedConnection> =
    serde_json::from_slice(&std::fs::read(dir.join("connections.json")).unwrap()).unwrap();
  let smoke = stored
    .iter()
    .find(|connection| connection.name.as_deref() == Some("smoke"))
    .expect("the new connection is saved");
  assert_eq!(smoke.host, "example.com");
  assert_eq!(smoke.port, 2222);
  assert_eq!(smoke.user, "tester");
  assert!(smoke.forward_agent, "转发 agent 开关落盘");
  let jump = smoke.jump.as_ref().expect("跳板落盘");
  assert_eq!(jump.host, "bastion.example.com");
  assert_eq!(jump.port, 2200);
  assert_eq!(jump.user, "jumpuser");
  assert_eq!(smoke.forwards.len(), 1, "转发规则落盘");
  assert_eq!(
    smoke.forwards[0],
    SavedForward::Local {
      bind_addr: "127.0.0.1".into(),
      bind_port: 8080,
      target_host: "db.internal".into(),
      target_port: 5432,
    }
  );
  // 再从列表「编辑」载入：完整字段与转发草稿都要回来（载入会重建草稿信号）。
  app.press(&format!("id:connect-row-{} >> text:编辑", smoke.id)).unwrap();
  app.wait_for("保存 ⏎").unwrap();
  assert_eq!(app.screen().input_text("id:connect-host").unwrap(), Some("example.com"));
  assert_eq!(app.screen().input_text("id:connect-port").unwrap(), Some("2222"));
  assert_eq!(app.screen().input_text("id:connect-user").unwrap(), Some("tester"));
  assert_eq!(
    app.screen().input_text("id:connect-jump-target").unwrap(),
    Some("bastion.example.com:2200")
  );
  assert_eq!(
    app.screen().input_text("id:connect-jump-user").unwrap(),
    Some("jumpuser")
  );
  assert_eq!(
    app.screen().input_text("id:connect-forward-0-listen").unwrap(),
    Some("8080")
  );
  // Esc 是「退一层」回列表，不关整个弹窗。
  app.press_key("escape").unwrap();
  app.wait_for("新建连接").unwrap();
  // 再进编辑后回车保存（输入框聚焦时也要生效）。
  app.press(&format!("id:connect-row-{} >> text:编辑", smoke.id)).unwrap();
  app.wait_for("保存 ⏎").unwrap();
  app.type_text("id:connect-name", "").unwrap();
  app.press_key("enter").unwrap();
  app.wait_for("新建连接").unwrap();
  app.press("关闭 esc").unwrap();
  // Esc 的模态级绑定不能残留：关掉 SSH 弹窗后设置模态仍能用 Esc 关闭。
  app.press("设置").unwrap();
  app.wait_for("打开设置文件").unwrap();
  app.press_key("escape").unwrap();
  app
    .wait_for_gone("打开设置文件", std::time::Duration::from_secs(2))
    .unwrap();
  drop(app);
  let _ = std::fs::remove_dir_all(&dir);
}
