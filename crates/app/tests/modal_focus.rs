//! 模态焦点作用域回归：nsh dialog 把焦点限制在设置页内，关闭后交还终端。

use std::{collections::HashMap, path::Path, time::Duration};

use nsh_core::{
  Command, ROOT_ID,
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

fn terminal_has_focus(screen: &Screen) -> bool {
  screen
    .view_style("id:terminal-cursor")
    .ok()
    .flatten()
    .is_some_and(|style| style.background_color.is_some() && style.border_widths.iter().all(|width| width.0 == 0.0))
}

fn parents(screen: &Screen) -> HashMap<nsh_core::NodeId, nsh_core::NodeId> {
  screen
    .layout_nodes()
    .into_iter()
    .map(|node| (node.id, node.parent))
    .collect()
}

fn modal_root(
  parents: &HashMap<nsh_core::NodeId, nsh_core::NodeId>,
  mut current: nsh_core::NodeId,
) -> nsh_core::NodeId {
  loop {
    match parents.get(&current).copied() {
      Some(parent) if parent != ROOT_ID && parent != current => current = parent,
      _ => return current,
    }
  }
}

fn within(
  parents: &HashMap<nsh_core::NodeId, nsh_core::NodeId>,
  child: nsh_core::NodeId,
  ancestor: nsh_core::NodeId,
) -> bool {
  let mut current = child;
  loop {
    if current == ancestor {
      return true;
    }
    match parents.get(&current).copied() {
      Some(parent) if parent != current && parent != ROOT_ID => current = parent,
      _ => return false,
    }
  }
}

fn last_focus_target(screen: &Screen) -> Option<nsh_core::NodeId> {
  screen
    .commands()
    .iter()
    .rev()
    .find_map(|(id, command)| matches!(command, Command::Focus | Command::FocusInPlace).then_some(*id))
}

fn marker_command(marker: &Path) -> String {
  format!("echo ZM_MODAL_FOCUS>{}", marker.display())
}

#[test]
fn settings_modal_traps_focus_and_keeps_terminal_bytes_out() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-modal-focus-{}", std::process::id()));
  let marker = dir.join("pty-received.txt");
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
  app.wait_until("终端获得焦点", TIMEOUT, terminal_has_focus).unwrap();

  let command = marker_command(&marker);
  app.clear_commands();
  let open_settings = if cfg!(target_os = "macos") { "cmd+," } else { "ctrl+," };
  app.press_key(open_settings).unwrap();
  app.wait_for("打开设置文件").unwrap();
  app.settle();

  let card = app.screen().id("id:settings-card").expect("设置卡片");
  let hierarchy = parents(app.screen());
  let root = modal_root(&hierarchy, card);
  let opened = last_focus_target(app.screen()).expect("打开设置后必须有焦点命令");
  assert!(
    within(&hierarchy, opened, root),
    "打开设置后焦点应进入 dialog：target={opened:?}, dialog={root:?}"
  );

  app.press_char(&command).unwrap();
  app.press_key("enter").unwrap();
  app.wait(Duration::from_secs(1)).unwrap();
  app.settle();
  assert!(!marker.exists(), "模态持焦时输入不得写入 PTY: {}", marker.display());

  let filter_before = app
    .screen()
    .input_text("id:session-filter")
    .ok()
    .flatten()
    .unwrap_or_default()
    .to_owned();
  for _ in 0..24 {
    app.press_key("tab").unwrap();
    app.settle();
    app.press_char("q").unwrap();
  }
  let filter_after = app
    .screen()
    .input_text("id:session-filter")
    .ok()
    .flatten()
    .unwrap_or_default()
    .to_owned();
  assert_eq!(filter_before, filter_after, "Tab 不得把焦点送进侧栏搜索框");

  app.press_key("escape").unwrap();
  app.wait_for_gone("打开设置文件", TIMEOUT).unwrap();
  app
    .wait_until("关闭设置后终端复焦", TIMEOUT, terminal_has_focus)
    .unwrap();

  drop(app);
  let _ = std::fs::remove_dir_all(&dir);
}
