//! 分屏比例回归：恢复的 ratio 必须进入首格尺寸，拖动后写回工作区。

use std::time::Duration;

use nsh_core::geometry::{Points, point, size};
use nsh_core::platform::Os;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DragOptions, Headless, Screen};

const TIMEOUT: Duration = Duration::from_secs(10);

fn desktop_os() -> Os {
  if cfg!(target_os = "macos") {
    Os::MacOs
  } else if cfg!(target_os = "linux") {
    Os::Linux
  } else {
    Os::Windows
  }
}

fn pane_widths(screen: &Screen) -> Vec<f32> {
  let mut panes: Vec<(f32, f32)> = screen
    .layout_nodes()
    .into_iter()
    .filter(|node| node.test_id.as_deref() == Some("terminal-pane"))
    .map(|node| (f32::from(node.bounds.origin.x), f32::from(node.bounds.size.width)))
    .collect();
  panes.sort_by(|a, b| a.0.total_cmp(&b.0));
  panes.into_iter().map(|(_, width)| width).collect()
}

fn first_ratio(screen: &Screen) -> Option<f32> {
  let widths = pane_widths(screen);
  let total: f32 = widths.iter().sum();
  match widths.as_slice() {
    [first, _] if total > 0.0 => Some(first / total),
    _ => None,
  }
}

fn ratio_near(screen: &Screen, expected: f32) -> bool {
  first_ratio(screen).is_some_and(|ratio| (ratio - expected).abs() < 0.03)
}

#[test]
fn restored_and_dragged_split_ratios_reach_layout_and_workspace() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-split-ratio-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let workspace = serde_json::json!({
    "version": 2,
    "tabs": [{
      "root": {
        "kind": "split",
        "axis": "side_by_side",
        "ratio": 0.7,
        "first": { "kind": "local", "number": 1, "cwd": null },
        "second": { "kind": "local", "number": 2, "cwd": null }
      },
      "name": null
    }],
    "active_tab": 0,
    "created": 2
  });
  std::fs::write(
    dir.join("workspace.json"),
    serde_json::to_vec_pretty(&workspace).unwrap(),
  )
  .unwrap();
  // SAFETY: 本测试二进制只启动一个应用，测试期间没有其他线程读写该变量。
  unsafe {
    std::env::set_var("ZHIMATERM_CONFIG_DIR", &dir);
  }
  let mut config = EngineConfig {
    viewport: size(Points(1400.0), Points(720.0)),
    ..EngineConfig::new(Root::of::<zhimaterm_app::App>())
  };
  config.environment.os = desktop_os();
  let mut app = Headless::start(config).unwrap();
  app.wait_for("本地Shell").unwrap();
  app
    .wait_until("恢复的 ratio 应用到两格", TIMEOUT, |screen| {
      ratio_near(screen, 0.7)
    })
    .unwrap_or_else(|error| panic!("{error}; widths={:?}", pane_widths(app.screen())));
  let restored = first_ratio(app.screen()).unwrap();

  app
    .drag(
      "label:调整分屏比例",
      point(Points(80.0), Points(0.0)),
      DragOptions::default(),
    )
    .unwrap();
  app
    .wait_until("拖动后的 ratio 进入布局", TIMEOUT, |screen| {
      first_ratio(screen).is_some_and(|ratio| ratio > restored + 0.05)
    })
    .unwrap();
  let dragged = first_ratio(app.screen()).unwrap();
  assert!(dragged <= 0.85 + 0.01, "布局比例必须夹在 0.15..0.85: {dragged}");

  app
    .wait_until("拖动后的 ratio 写入工作区", TIMEOUT, |_| {
      let text = std::fs::read_to_string(dir.join("workspace.json")).unwrap_or_default();
      let saved: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
      saved["tabs"][0]["root"]["ratio"]
        .as_f64()
        .is_some_and(|ratio| (ratio as f32 - dragged).abs() < 0.03)
    })
    .unwrap();

  drop(app);
  let _ = std::fs::remove_dir_all(&dir);
}
