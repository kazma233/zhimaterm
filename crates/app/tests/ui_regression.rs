//! 模态与下拉的布局回归：快捷键表内容可见、设置下拉高度受控且点外只收
//! 下拉、运行段进程详情走居中模态（ADR-056/ADR-073 的 nsh 形态）。

use std::time::Duration;

use nsh_core::geometry::{Points, point, size};
use nsh_core::platform::Os;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

const TIMEOUT: Duration = Duration::from_secs(5);

/// 字体下拉的列表滚动区：内容远高于窗口，高度按菜单上限封顶。
/// 返回 (顶边, 高度, 内容高度)。
fn font_popup_scroll(screen: &nsh_testing::Screen) -> Option<(f32, f32, f32)> {
  screen.layout_nodes().into_iter().find_map(|node| {
    let content = node.scroll?.content_size?;
    let height = f32::from(node.bounds.size.height);
    (f32::from(content.height) > 5000.0 && height <= 330.0).then_some((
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
  assert!(app.screen().shows("⌘T"), "快捷键行可见");
  app.press("关闭").unwrap();
  app.wait_for_gone("应用级", TIMEOUT).unwrap();

  // 设置下拉：触发器与输入框同高；长字体列表按菜单上限滚动。
  app.press("设置").unwrap();
  app.wait_for("打开设置文件").unwrap();
  assert_eq!(node_height(&app, "settings-ui-font"), Some(30.0));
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
  assert!(content > 5000.0, "字体候选远多于菜单容量，列表内部滚动");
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
  // 再按 Esc 关闭模态。
  app.press_key("escape").unwrap();
  app.wait_for_gone("打开设置文件", TIMEOUT).unwrap();

  // 非 SSH 会话：SFTP 工具条禁用，点上传不弹菜单。
  app.press("SFTP").unwrap();
  app.wait_for("当前会话没有 SFTP").unwrap();
  assert!(app.press("上传").is_err(), "非 SSH 会话的上传入口不响应指针");
  assert!(!app.screen().shows("上传文件"), "禁用时没有上传菜单");

  // 运行段进程详情：居中卡片模态，而不是贴在侧栏里的浮层。
  app.press("运行").unwrap();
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
