//! 侧栏对齐批次的无头交互测试（ADR-074 验收段）：过滤空态与清空、右键锚定
//! 菜单的开合与重命名、拖拽高亮与换位。
//!
//! 键盘流（⌘⇧E/↑↓/Enter/Esc 的焦点流向）受无头驱动限制走人工验收
//! （ADR-074 后果段）；SFTP 未读徽点依赖真实 SSH 会话的历史，保持
//! `ZHIMATERM_SSH_*` 门控（见 docs/context/manual-acceptance.md）。

use nsh_core::geometry::{Points, point, size};
use nsh_core::platform::Os;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DragOptions, Headless};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

/// 无头引擎默认按本构建的移动 OS 走；右键与拖拽这些指针交互要桌面环境。
fn desktop_os() -> Os {
  if cfg!(target_os = "macos") {
    Os::MacOs
  } else if cfg!(target_os = "linux") {
    Os::Linux
  } else {
    Os::Windows
  }
}

/// 找出当前会话行的 test id（`session-row:{tab_id}`），按屏幕布局顺序返回。
fn session_row_ids_from(screen: &nsh_testing::Screen) -> Vec<String> {
  screen
    .layout_nodes()
    .into_iter()
    .filter_map(|node| node.test_id.clone().map(|id| id.to_string()))
    .filter(|id| id.starts_with("session-row:"))
    .collect()
}

fn session_row_ids(app: &Headless) -> Vec<String> {
  session_row_ids_from(app.screen())
}

#[test]
fn sidebar_filter_menu_and_drag_swap() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-sidebar-test-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试进程串行执行全部场景，测试期间没有其他线程读写该变量。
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

  // ---- 过滤空态与清空 ----
  app.type_text("id:session-filter", "zzz-no-match").unwrap();
  app.settle();
  assert!(app.screen().shows("无匹配会话"), "过滤后给出占位提示");
  app.press("text:清空搜索").unwrap();
  app.settle();
  assert!(!app.screen().shows("无匹配会话"), "清空搜索恢复会话列表");

  // ---- 右键锚定菜单：开合与重命名 ----
  let row_ids = session_row_ids(&app);
  assert!(!row_ids.is_empty(), "启动后至少有一条会话行");
  let first = row_ids[0].clone();
  app.right_click(format!("id:{first}").as_str()).unwrap();
  app.wait_for("id:sidebar-context-menu").unwrap();
  assert!(app.screen().shows("重命名"), "菜单里只有重命名一项");
  // 菜单条目文字在 26 高的行里垂直居中，不能贴行顶。
  let nodes = app.screen().layout_nodes();
  let label = nodes
    .iter()
    .find(|node| node.text.as_ref().is_some_and(|text| text.text.text == "重命名"))
    .expect("菜单项文字");
  let row = nodes.iter().find(|node| node.id == label.parent).expect("菜单项行");
  let label_center = f32::from(label.bounds.origin.y) + f32::from(label.bounds.size.height) / 2.0;
  let row_center = f32::from(row.bounds.origin.y) + f32::from(row.bounds.size.height) / 2.0;
  assert!(
    (label_center - row_center).abs() < 1.5,
    "菜单文字垂直居中：文字 {label_center}，行 {row_center}"
  );
  // 点遮罩只收菜单（无头驱动的 Esc 键流是 ADR-074 已记录限制，鼠标路径替代）。
  app
    .press_at("id:sidebar-context-menu", point(Points(900.0), Points(600.0)))
    .unwrap();
  app.wait_for_gone("id:sidebar-context-menu", TIMEOUT).unwrap();
  // 再开一次，走「选中条目 → 打开重命名模态 → 取消」路径。
  app.right_click(format!("id:{first}").as_str()).unwrap();
  app.wait_for("id:sidebar-context-menu").unwrap();
  app.press("text:重命名").unwrap();
  app.wait_for("text:重命名会话").unwrap();
  app.press("text:取消").unwrap();
  app.wait_for_gone("text:重命名会话", TIMEOUT).unwrap();

  // ---- 拖拽高亮与换位：第二条会话，把第一条往下拖一行 ----
  let new_tab = if cfg!(target_os = "macos") {
    "cmd+t"
  } else {
    "ctrl+shift+t"
  };
  app.press_key(new_tab).unwrap();
  app
    .wait_until("第二条会话", TIMEOUT, |screen| {
      session_row_ids_from(screen).len() == 2
    })
    .unwrap();
  app.settle();
  let before = session_row_ids(&app);
  assert_eq!(before.len(), 2, "新会话开第二条标签");
  let drag_row = before[0].clone();
  let other_row = before[1].clone();
  // 行高 42 + 2 间距（ADR-074 §4 的拖拽行高常量）：拖一行正好落在下一行。
  app
    .drag_and_hold(
      format!("id:{drag_row}").as_str(),
      point(Points(0.0), Points(44.0)),
      DragOptions::default(),
    )
    .unwrap();
  app.wait_for("id:sidebar-drag-ghost").unwrap();
  app.drop_held().unwrap();
  app.settle();
  let after = session_row_ids(&app);
  assert_eq!(
    after,
    vec![other_row.clone(), drag_row.clone()],
    "换位落盘：被拖行落到目标位置"
  );
  // 拖回原位恢复初始顺序，测试不留副作用。
  app
    .drag_and_hold(
      format!("id:{other_row}").as_str(),
      point(Points(0.0), Points(44.0)),
      DragOptions::default(),
    )
    .unwrap();
  app.drop_held().unwrap();
  app.settle();
  assert_eq!(session_row_ids(&app), vec![drag_row, other_row], "拖回原位");
}
