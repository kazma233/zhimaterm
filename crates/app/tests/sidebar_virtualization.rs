//! NSH-31 的窗口化结构验收：数百个领域行只创建视口附近的行，滚动后
//! 旧窗口退出、新窗口进入；运行面板的进程与端口共用同一虚拟列表策略。

use std::time::Duration;

use nsh_core::geometry::{Points, size};
use nsh_core::prelude::*;
use nsh_engine::EngineConfig;
use nsh_testing::{Headless, Screen};

const TIMEOUT: Duration = Duration::from_secs(5);
const ROW_HEIGHT: f32 = 44.0;
const SESSION_COUNT: usize = 320;
const SESSION_ID_BASE: usize = 7_000;

fn session_id(index: usize) -> usize {
  SESSION_ID_BASE + index
}

fn rendered_session_ids(screen: &Screen) -> Vec<usize> {
  screen
    .layout_nodes()
    .into_iter()
    .filter_map(|node| node.test_id)
    .filter_map(|id| id.strip_prefix("session-row:").and_then(|id| id.parse().ok()))
    .collect()
}

#[component]
fn SessionListHarness() -> impl IntoElement {
  view().w_full().h_full().child(
    scroll()
      .test_id("session-list")
      .focusable(true)
      .flex_1()
      .min_h(px(0.0))
      .child(
        list(
          || SESSION_COUNT,
          |at| {
            dynamic(move || {
              let index = at.index();
              let tab_id = session_id(index);
              view()
                .test_id(format!("session-row:{tab_id}").as_str())
                .w_full()
                .h(px(ROW_HEIGHT))
                .child(text(format!("会话 {tab_id}")))
                .into_element()
            })
          },
        )
        .key_at(session_id)
        .estimated_item_size(px(ROW_HEIGHT))
        .content_padding_x(px(8.0))
        .viewport(ListViewport::Parent),
      ),
  )
}

#[test]
fn sidebar_list_virtualizes_and_keeps_domain_ids() {
  let config = EngineConfig {
    viewport: size(Points(340.0), Points(480.0)),
    ..EngineConfig::new(nsh_testing::windowed_root::<SessionListHarness>())
  };
  let mut app = Headless::start(config).unwrap();
  app.wait_for("id:session-list").unwrap();
  app
    .wait_until("初始可见窗口", TIMEOUT, |screen| {
      !rendered_session_ids(screen).is_empty()
    })
    .unwrap();

  let initial = rendered_session_ids(app.screen());
  assert!(initial.contains(&session_id(0)), "初始窗口包含第一条会话：{initial:?}");
  assert!(
    initial.len() < SESSION_COUNT / 2,
    "只创建视口附近的行，实际 {} / {SESSION_COUNT}",
    initial.len()
  );
  assert!(
    initial
      .iter()
      .all(|id| (SESSION_ID_BASE..session_id(SESSION_COUNT)).contains(id)),
    "渲染行来自注入的领域 id：{initial:?}"
  );

  app.scroll("id:session-list", px(ROW_HEIGHT * 280.0)).unwrap();
  app
    .wait_until("滚动到后半段", TIMEOUT, |screen| {
      rendered_session_ids(screen)
        .iter()
        .any(|id| (session_id(280)..session_id(300)).contains(id))
    })
    .unwrap();

  let moved = rendered_session_ids(app.screen());
  assert!(!moved.contains(&session_id(0)), "旧窗口的行已退出：{moved:?}");
  assert!(
    moved.len() < SESSION_COUNT / 2,
    "滚动后仍只保留窗口附近的行：{} / {SESSION_COUNT}",
    moved.len()
  );
}

const PROCESS_COUNT: usize = 260;
const PORT_COUNT: usize = 260;
const PORTS_HEADER: usize = PROCESS_COUNT;
const RUN_PANEL_COUNT: usize = PROCESS_COUNT + 1 + PORT_COUNT;

fn process_pid(index: usize) -> u32 {
  20_000 + index as u32
}

fn port(index: usize) -> u16 {
  30_000 + index as u16
}

fn run_panel_key(index: usize) -> u64 {
  if index < PROCESS_COUNT {
    u64::from(process_pid(index))
  } else if index == PORTS_HEADER {
    u64::MAX
  } else {
    1_000_000 + u64::from(port(index - PORTS_HEADER - 1))
  }
}

fn rendered_ids(screen: &Screen, prefix: &str) -> Vec<String> {
  screen
    .layout_nodes()
    .into_iter()
    .filter_map(|node| node.test_id.map(|id| id.to_string()))
    .filter(|id| id.starts_with(prefix))
    .collect()
}

fn run_panel_row(index: usize) -> AnyElement {
  if index < PROCESS_COUNT {
    let pid = process_pid(index);
    view()
      .test_id(format!("process-row:{pid}").as_str())
      .w_full()
      .h(px(32.0))
      .child(text(format!("进程 {pid}")))
      .into_element()
  } else if index == PORTS_HEADER {
    view()
      .test_id("ports-header")
      .w_full()
      .h(px(32.0))
      .child(text("监听端口"))
      .into_element()
  } else {
    let index = index - PORTS_HEADER - 1;
    let port = port(index);
    let pid = process_pid(index);
    view()
      .test_id(format!("port-row:{port}:{pid}").as_str())
      .w_full()
      .h(px(32.0))
      .child(text(format!("端口 {port}")))
      .into_element()
  }
}

#[component]
fn RunPanelHarness() -> impl IntoElement {
  view().w_full().h_full().child(
    list(|| RUN_PANEL_COUNT, |at| dynamic(move || run_panel_row(at.index())))
      .test_id("run-panel-list")
      .w_full()
      .flex_1()
      .min_h(px(0.0))
      .key_at(run_panel_key)
      .estimated_item_size(px(32.0)),
  )
}

#[test]
fn run_panel_process_and_port_rows_are_virtualized() {
  let config = EngineConfig {
    viewport: size(Points(400.0), Points(520.0)),
    ..EngineConfig::new(nsh_testing::windowed_root::<RunPanelHarness>())
  };
  let mut app = Headless::start(config).unwrap();
  app.wait_for("id:run-panel-list").unwrap();
  app
    .wait_until("初始进程窗口", TIMEOUT, |screen| {
      !rendered_ids(screen, "process-row:").is_empty()
    })
    .unwrap();

  assert!(
    rendered_ids(app.screen(), "process-row:").len() < PROCESS_COUNT / 2,
    "初始只创建视口附近的进程行"
  );
  assert!(rendered_ids(app.screen(), "port-row:").is_empty(), "端口行尚未进入视口");

  app
    .scroll("id:run-panel-list", px(32.0 * (RUN_PANEL_COUNT as f32 - 5.0)))
    .unwrap();
  app
    .wait_until("端口窗口", TIMEOUT, |screen| {
      !rendered_ids(screen, "port-row:").is_empty()
    })
    .unwrap();

  let ports = rendered_ids(app.screen(), "port-row:");
  assert!(!ports.is_empty(), "滚动到端口段后渲染端口行");
  assert!(
    ports.len() < PORT_COUNT / 2,
    "端口行同样只保留视口附近的部分：{} / {PORT_COUNT}",
    ports.len()
  );
  assert!(
    !rendered_ids(app.screen(), "process-row:").contains(&format!("process-row:{}", process_pid(0))),
    "视口移走后旧进程行退出"
  );
}
