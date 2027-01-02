//! 模态与下拉的布局回归：快捷键表内容可见、设置下拉高度受控且点外只收
//! 下拉、右侧运行面板的进程详情走居中模态（ADR-056/ADR-073/ADR-080）。

use std::{collections::HashSet, time::Duration};

use nsh_core::platform::Os;
use nsh_core::{
  ViewKind,
  geometry::{Points, point, size},
};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

const TIMEOUT: Duration = Duration::from_secs(5);

/// 字体下拉的列表滚动区：内容远高于窗口，高度按菜单上限封顶。
/// 返回 (顶边, 高度, 内容高度)。
fn font_popup_scroll(screen: &nsh_testing::Screen) -> Option<(f32, f32, f32)> {
  screen.layout_nodes().into_iter().find_map(|node| {
    let content = node.scroll?.content_size?;
    let height = f32::from(node.bounds.size.height);
    (f32::from(content.height) > height + 1.0 && height <= 330.0).then_some((
      f32::from(node.bounds.origin.y),
      height,
      f32::from(content.height),
    ))
  })
}

fn node_height(app: &Headless, test_id: &str) -> Option<f32> {
  app
    .screen()
    .layout_nodes()
    .into_iter()
    .find(|node| node.test_id.as_deref() == Some(test_id))
    .map(|node| f32::from(node.bounds.size.height))
}

fn descendant_input_heights(app: &Headless, root_test_id: &str) -> Vec<f32> {
  let nodes = app.screen().layout_nodes();
  let Some(root) = nodes.iter().find(|node| node.test_id.as_deref() == Some(root_test_id)) else {
    return Vec::new();
  };
  let root_id = root.id;
  let mut descendants = HashSet::from([root_id]);
  let mut heights = Vec::new();
  for node in nodes {
    if node.id == root_id || !descendants.contains(&node.parent) {
      continue;
    }
    descendants.insert(node.id);
    if node.kind == ViewKind::Input && !node.hidden {
      heights.push(f32::from(node.bounds.size.height));
    }
  }
  heights
}

#[test]
fn modals_and_dropdowns_keep_their_layout() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-ui-regression-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试进程只启动一个应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let mut config = EngineConfig {
    viewport: size(Points(815.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  // 下拉的 cover 行为只在 macOS 打开；显式模拟 macOS 守住这次回归。
  config.environment.os = Os::MacOs;
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();

  // 快捷键表：滚动内容需要卡片钉高度，内容不能塌缩成空白。
  app.press("快捷键").unwrap();
  app.wait_for("应用级").unwrap();
  assert_eq!(node_height(&app, "shortcuts-card"), Some(560.0));
  let new_session_shortcut = if cfg!(target_os = "macos") {
    "⌘T"
  } else {
    "Ctrl+Shift+T"
  };
  assert!(app.screen().shows(new_session_shortcut), "快捷键行可见");
  app.press("关闭").unwrap();
  app.wait_for_gone("应用级", TIMEOUT).unwrap();

  // 设置下拉：触发器与输入框同高；长字体列表按菜单上限滚动。
  app.press("设置").unwrap();
  app.wait_for("打开设置文件").unwrap();
  assert_eq!(
    app.screen().match_texts("id:settings-nav").unwrap(),
    vec!["基本终端会话AI"]
  );
  assert!(app.screen().shows("界面字体"), "默认落在基本页");
  assert!(app.screen().shows("文本编辑器"), "基本页包含编辑器");
  assert!(!app.screen().shows("终端字体"), "基本页不混入终端字段");
  let select_height = node_height(&app, "settings-ui-font");
  assert_eq!(select_height, Some(28.0), "下拉触发器走 MD 尺寸束");
  let input_heights = descendant_input_heights(&app, "settings-card");
  assert!(!input_heights.is_empty(), "设置页有文本输入框");
  assert!(
    input_heights.iter().all(|height| Some(*height) == select_height),
    "文本输入框与下拉触发器同高：inputs={input_heights:?}, select={select_height:?}"
  );
  // 卡片里的空白处不是遮罩：点它不应关闭模态。
  app
    .press_at("id:settings-card", point(Points(10.0), Points(600.0)))
    .unwrap();
  app.settle();
  assert!(app.screen().shows("打开设置文件"), "点卡片空白不关闭设置");
  app.press("界面字体").unwrap();
  app
    .wait_until("字体下拉", TIMEOUT, |screen| font_popup_scroll(screen).is_some())
    .unwrap();
  let (popup_top, height, content) = font_popup_scroll(app.screen()).expect("字体下拉打开");
  assert_eq!(height, 320.0, "列表高度按 max-h-80 封顶");
  assert!(content > height, "字体候选超出菜单容量，列表内部滚动");
  // macOS 的 cover 会把选中行盖到触发器上，滚过选中行后整块弹层跳一行；
  // 设置页统一固定在触发器下方。
  let trigger = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find(|node| node.test_id.as_deref() == Some("settings-ui-font"))
    .expect("界面字体触发器");
  let trigger_bottom = f32::from(trigger.bounds.origin.y + trigger.bounds.size.height);
  assert!(
    popup_top >= trigger_bottom - 1.0,
    "下拉弹层在触发器下方：弹层 {popup_top}，触发器底 {trigger_bottom}"
  );

  // 点下拉之外（仍在卡片里）：只收下拉，设置模态留着。
  app
    .press_at("id:settings-card", point(Points(10.0), Points(600.0)))
    .unwrap();
  app.settle();
  app
    .wait_until("点外部收下拉", TIMEOUT, |screen| {
      font_popup_scroll(screen).is_none()
    })
    .unwrap();
  assert!(app.screen().shows("打开设置文件"), "设置模态保持打开");
  // 再开一次，Esc 先收下拉，设置模态留着（ADR-071 的设置页让位口径）。
  app.press("界面字体").unwrap();
  app
    .wait_until("字体下拉再次打开", TIMEOUT, |screen| {
      font_popup_scroll(screen).is_some()
    })
    .unwrap();
  app.press_key("escape").unwrap();
  app
    .wait_until("Esc 收下拉", TIMEOUT, |screen| font_popup_scroll(screen).is_none())
    .unwrap();
  assert!(app.screen().shows("打开设置文件"), "收下拉不关模态");
  // 四类页签按 ADR-071 走：终端、会话、AI 只画各自字段。
  app.press("终端").unwrap();
  app.wait_for("终端字体").unwrap();
  app.wait_for("滚动历史行数").unwrap();
  assert!(!app.screen().shows("界面字体"), "终端页不混入基本字段");
  app.press("会话").unwrap();
  app.wait_for("本地 Shell").unwrap();
  app.wait_for("默认工作目录").unwrap();
  assert!(!app.screen().shows("终端字体"), "会话页不混入终端字段");
  app.press("AI").unwrap();
  app.wait_for("重启后提示恢复 Agent 会话").unwrap();
  let label = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find(|node| {
      node
        .text
        .as_ref()
        .is_some_and(|text| text.text.text == "重启后提示恢复 Agent 会话")
    })
    .expect("恢复 Agent 会话复选框标签");
  let label_height = f32::from(label.bounds.size.height);
  assert!(label_height <= 24.0, "标签被 ? 挤成多行：height={label_height}");
  assert!(!app.screen().shows("本地 Shell"), "AI 页不混入会话字段");
  // 再按 Esc 关闭模态。
  app.press_key("escape").unwrap();
  app.wait_for_gone("打开设置文件", TIMEOUT).unwrap();

  // 运行面板默认展开（ADR-080）；进程详情走居中卡片模态，而不是侧栏浮层。
  app.wait_for("id:run-panel").unwrap();
  app.wait_for("本地进程").unwrap();
  app
    .wait_until("进程行", TIMEOUT, |screen| {
      screen
        .layout_nodes()
        .iter()
        .any(|node| node.test_id.as_deref().is_some_and(|id| id.starts_with("process-row:")))
    })
    .unwrap();
  let row_id = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find_map(|node| {
      node
        .test_id
        .as_deref()
        .filter(|id| id.starts_with("process-row:"))
        .map(str::to_string)
    })
    .expect("进程行");
  app.press(&format!("id:{row_id}")).unwrap();
  app.wait_for("进程 ID").unwrap();
  let card = app
    .screen()
    .layout_nodes()
    .into_iter()
    .find(|node| node.test_id.as_deref() == Some("process-detail-card"))
    .expect("进程详情卡片");
  let (x, y) = (f32::from(card.bounds.origin.x), f32::from(card.bounds.origin.y));
  let (width, height) = (f32::from(card.bounds.size.width), f32::from(card.bounds.size.height));
  assert_eq!(width, 520.0);
  assert!((x - 147.5).abs() < 2.0, "卡片水平居中：x={x}");
  assert!(y > 50.0 && y + height < 670.0, "卡片垂直居中：y={y} h={height}");
  app.press_key("escape").unwrap();
  app.wait_for_gone("进程 ID", TIMEOUT).unwrap();
}

#[cfg(windows)]
#[test]
fn wsl_manager_content_does_not_collapse() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-wsl-layout-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试进程只启动一个应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let config = EngineConfig {
    viewport: size(Points(815.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();
  app.press("label:WSL 管理").unwrap();
  app.wait_for("id:wsl-card").unwrap();
  app
    .wait_until("WSL 列表加载", TIMEOUT, |screen| {
      screen.shows("本机还没有已安装的 Distribution")
        || screen
          .layout_nodes()
          .iter()
          .any(|node| node.test_id.as_deref() == Some("wsl-distro-row"))
    })
    .unwrap();
  let nodes = app.screen().layout_nodes();
  for (test_id, minimum) in [("wsl-manager-content", 16.0), ("wsl-distro-scroll", 16.0)] {
    let height = nodes
      .iter()
      .find(|node| node.test_id.as_deref() == Some(test_id))
      .map(|node| f32::from(node.bounds.size.height))
      .unwrap_or(0.0);
    assert!(height >= minimum, "{test_id} 高度塌缩：{height}");
  }
  let rows = nodes
    .iter()
    .filter(|node| node.test_id.as_deref() == Some("wsl-distro-row"))
    .count();
  if rows > 0 {
    let names: Vec<_> = nodes
      .iter()
      .filter(|node| node.test_id.as_deref() == Some("wsl-distro-name"))
      .collect();
    let status_icons: Vec<_> = nodes
      .iter()
      .filter(|node| {
        matches!(
          node.test_id.as_deref(),
          Some("wsl-status-running" | "wsl-status-stopped")
        )
      })
      .collect();
    assert_eq!(names.len(), rows, "每个分发版名称都要有对应节点");
    assert_eq!(status_icons.len(), rows, "每个分发版都要有状态图标");
    assert!(
      nodes
        .iter()
        .any(|node| node.test_id.as_deref() == Some("wsl-default-icon")),
      "默认分发版要有名称后的星标"
    );
    for icon in status_icons {
      let icon_center = f32::from(icon.bounds.origin.y) + f32::from(icon.bounds.size.height) / 2.0;
      assert!(
        names.iter().any(|name| {
          let name_center = f32::from(name.bounds.origin.y) + f32::from(name.bounds.size.height) / 2.0;
          (name_center - icon_center).abs() <= 1.0 && f32::from(icon.bounds.origin.x) > f32::from(name.bounds.origin.x)
        }),
        "运行状态图标必须紧跟名称之后"
      );
    }
  }

  // 本体命令与版本信息收进标题行「WSL 操作」菜单；Esc 只收菜单，不关模态。
  app.press("label:WSL 操作").unwrap();
  app.wait_for("更新 WSL").unwrap();
  app.wait_for("id:wsl-version-info").unwrap();
  app.press_key("escape").unwrap();
  app.wait_for_gone("更新 WSL", TIMEOUT).unwrap();
  app.wait_for("id:wsl-card").unwrap();
}

#[test]
fn theme_options_stay_left_aligned() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-theme-layout-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  // SAFETY: 本测试进程只启动一个应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let config = EngineConfig {
    viewport: size(Points(815.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();
  app.press("label:切换主题").unwrap();
  app.wait_for("id:theme-panel").unwrap();

  let first = zhimaterm_ui::theme::names()[0];
  let row_id = format!("theme-option:{first}");
  let swatch_id = format!("theme-swatch:{first}");
  let nodes = app.screen().layout_nodes();
  let row = nodes
    .iter()
    .find(|node| node.test_id.as_deref() == Some(row_id.as_str()))
    .expect("第一项主题行");
  let swatch = nodes
    .iter()
    .find(|node| node.test_id.as_deref() == Some(swatch_id.as_str()))
    .expect("第一项主题色板");
  let offset = f32::from(swatch.bounds.origin.x - row.bounds.origin.x);
  assert!(offset <= 12.0, "主题行内容没有左对齐：offset={offset}");
}
