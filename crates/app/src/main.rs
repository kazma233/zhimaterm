// Windows release 构建隐藏控制台窗口。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! ZhimaTerm 入口：打开主窗口并决定退出时机。
//!
//! 模块分层与依赖方向见 `docs/decisions/007-module-boundaries.md`。速览：
//! - zhimaterm-app（本 crate，workspace 唯一 bin）只有外壳与视图：
//!   - `app`：外壳状态机——会话生命周期、模态互斥、键分发与渲染装配
//!     （按变更轴拆为 sessions / workspace_io / modals / keys / render 子模块）
//!   - `views`：跨业务的共享渲染件——网格绘制、会话画面、SFTP 面板、分屏、
//!     框架部件；探针面板与历史模态随各自的域走
//!   - `settings` / `workspace`：设置表单领域与工作区持久化
//! - 强制的分层边界在 workspace crate：
//!   - `zhimaterm-base`：叶子与基础层——config_paths / font / input / theme / ui / wake
//!   - `zhimaterm-terminal`：终端模型（VT 状态、颜色、转录；零 gpui 引用）
//!   - `zhimaterm-runtime`：会话协议与传输、SFTP、本地终端与会话留痕
//!   - `zhimaterm-ssh`：SSH 连接管理领域（表单、保存连接、钥匙串、转发规则）

mod app;
mod editor;
mod settings;
mod views;
mod workspace;

use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, point, px, size};
#[cfg(target_os = "macos")]
use gpui::{Menu, MenuItem, SystemMenuType};
#[cfg(target_os = "macos")]
use zhimaterm_ui::input::{
  Copy as InputCopy, Cut as InputCut, Paste as InputPaste, Redo as InputRedo, SelectAll as InputSelectAll,
  Undo as InputUndo,
};
#[cfg(target_os = "macos")]
use zhimaterm_ui::keys::{
  CloseSession, FocusSidebar, JumpNextMark, JumpPreviousMark, NewSession, NextSession, OpenRunPanel, OpenSearch,
  OpenSettings, OpenShortcuts, PrevSession, ShowAbout, SplitDown, SplitRight, ToggleSftp, ZoomFontIn, ZoomFontOut,
  ZoomFontReset,
};

use app::ZhimaTermApp;
use zhimaterm_ui::keys::{Quit, app_key_bindings};

fn main() {
  // hook helper 是 Agent 子进程里的内部 CLI：必须在诊断与 GUI 初始化之前
  // 分流，不能因为一次 hook 事件拉起窗口或写进程日志。
  if let Some(code) = zhimaterm_session::agent_hook::maybe_run_cli() {
    std::process::exit(code);
  }
  // 必须在平台初始化之前：GPUI 创建渲染设备时已经在用 log 记录诊断信息。
  let diagnostics = zhimaterm_base::diagnostics::init(zhimaterm_base::diagnostics::BuildInfo {
    name: "ZhimaTerm",
    version: env!("CARGO_PKG_VERSION"),
  });
  if let Some(diagnostics) = &diagnostics {
    log::info!(
      target: "zhimaterm_app",
      "app.start version={} os={} arch={} log={}",
      env!("CARGO_PKG_VERSION"),
      std::env::consts::OS,
      std::env::consts::ARCH,
      diagnostics.log_path().display()
    );
  } else {
    eprintln!("诊断日志初始化失败；应用继续启动");
  }

  gpui_platform::application().run(|cx: &mut App| {
    cx.bind_keys(app_key_bindings());
    // 输入组件的编辑键位（选区、剪贴板、撤销重做、多行换行等）：
    // 命中即被输入框消费，终端等其他焦点位置没有处理器时按键回落给 on_key_down
    cx.bind_keys(zhimaterm_ui::input::bindings());
    cx.on_action::<Quit>(|_, cx| cx.quit());
    #[cfg(target_os = "macos")]
    set_app_menu(cx);

    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);

    // 工作区（ADR-037）：窗口几何与本地布局。读失败时回退默认窗口并报错，
    // 不覆盖原文件；布局在应用启动后恢复。
    let (workspace, workspace_error) = match workspace::Workspace::load() {
      Ok(workspace) => (workspace, None),
      Err(error) => (None, Some(format!("{error:#}"))),
    };
    if let Some(error) = &workspace_error {
      log::warn!(target: "zhimaterm_app", "workspace.load_failed error={error}");
    }
    let displays: Vec<_> = cx.displays().iter().map(|display| display.bounds()).collect();
    // 几何恢复不做内容区/外框换算：自绘顶栏（ADR-057）后 macOS 走
    // FullSizeContentView，内容区矩形 == 窗口外框矩形，workspace 保存的
    // window_bounds()（外框）回填 window_bounds（按内容区初始化）两侧天然
    // 对称。此前标准标题栏时代的高度补偿已随 ADR-057 移除。
    let window_bounds = match workspace
      .as_ref()
      .and_then(|workspace| workspace.window_bounds(&displays))
    {
      Some(bounds) => bounds,
      None => WindowBounds::Windowed(bounds),
    };
    // 官方 gpui 0.3 的 `open_window` 改为异步 `Task`：窗口在事件循环启动后
    // 才创建。失败时显式退出，避免应用无窗口空转；退出时机改为最后一个窗口
    // 关闭（当前只有主窗口，与原先按主窗口判定等价）。
    let open_window = cx.open_window(
      WindowOptions {
        window_bounds: Some(window_bounds),
        // 顶栏固定占位约 180px、侧栏默认 340px：再窄就只剩挤压与裁剪。
        // 下限按「顶栏 + 侧栏 + 一列可用终端」定，不跟随界面字号缩放
        // （ADR-067 将下限从 480 提到 640）。
        window_min_size: Some(size(px(640.), px(320.))),
        titlebar: Some(gpui::TitlebarOptions {
          title: Some("ZhimaTerm".into()),
          // 自绘顶栏（ADR-057）：系统标题栏退场，顶栏由 views::title_bar 画
          appears_transparent: true,
          // 红绿灯挪进顶栏高度内（仅 macOS 生效，其余平台忽略该字段）
          traffic_light_position: Some(point(px(12.), px(12.))),
        }),
        // macOS：AppKit 让出标题栏区域的拖拽与双击判定，顶栏按钮才能收到
        // 点击，拖拽由 views::title_bar 的状态机驱动（start_window_move）；
        // Windows 的拖拽走 HTCAPTION 原生命中，无此语义
        #[cfg(target_os = "macos")]
        app_owns_titlebar_drag: true,
        // Linux 请求 CSD：compositor 可协商回 Server 装饰，运行时以
        // window.window_decorations() 为准（顶栏据此决定画不画控制按钮）；
        // macOS/Windows 的装饰由 appears_transparent 承担，该请求被忽略
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        window_decorations: Some(gpui::WindowDecorations::Client),
        ..Default::default()
      },
      move |window, cx| cx.new(|cx| ZhimaTermApp::new(window, workspace, workspace_error, cx)),
    );
    cx.on_window_closed(|cx, _| {
      if cx.windows().is_empty() {
        cx.quit();
      }
    })
    .detach();
    cx.spawn(async move |cx| {
      if let Err(error) = open_window.await {
        log::error!(target: "zhimaterm_app", "打开 ZhimaTerm 窗口失败: {error:#}");
        cx.update(|cx| cx.quit());
      }
    })
    .detach();
    cx.activate(true);
  });
  log::info!(target: "zhimaterm_app", "app.exit");
}

/// 应用菜单（仅 macOS）。菜单项的键等效提示取自 keymap 绑定（`input::app_key_bindings`），
/// 点击菜单与按快捷键派发到同一个 action；名称、快捷键与可用状态因此不会和
/// 设置页的快捷键参考表互相矛盾。Windows/Linux 没有系统菜单栏，命令仍能通过
/// 应用自己的控件与 keymap 到达（ADR-057 自绘顶栏）。
#[cfg(target_os = "macos")]
fn set_app_menu(cx: &mut App) {
  cx.set_menus([
    Menu::new("ZhimaTerm").items([
      MenuItem::action("关于 ZhimaTerm", ShowAbout),
      MenuItem::separator(),
      MenuItem::action("设置…", OpenSettings),
      MenuItem::separator(),
      MenuItem::os_submenu("服务", SystemMenuType::Services),
      MenuItem::separator(),
      MenuItem::action("退出 ZhimaTerm", Quit),
    ]),
    Menu::new("文件").items([
      MenuItem::action("新建本地会话", NewSession),
      MenuItem::action("关闭会话", CloseSession),
    ]),
    Menu::new("编辑").items([
      MenuItem::action("撤销", InputUndo),
      MenuItem::action("重做", InputRedo),
      MenuItem::separator(),
      MenuItem::action("剪切", InputCut),
      MenuItem::action("拷贝", InputCopy),
      MenuItem::action("粘贴", InputPaste),
      MenuItem::action("全选", InputSelectAll),
    ]),
    Menu::new("显示").items([
      MenuItem::action("聚焦会话列表", FocusSidebar),
      MenuItem::action("运行信息", OpenRunPanel),
      MenuItem::action("SFTP", ToggleSftp),
      MenuItem::separator(),
      MenuItem::action("下一个会话", NextSession),
      MenuItem::action("上一个会话", PrevSession),
      MenuItem::separator(),
      MenuItem::action("终端内搜索", OpenSearch),
      MenuItem::separator(),
      MenuItem::action("左右分屏", SplitRight),
      MenuItem::action("上下分屏", SplitDown),
      MenuItem::separator(),
      MenuItem::action("放大字号（本格临时）", ZoomFontIn),
      MenuItem::action("缩小字号（本格临时）", ZoomFontOut),
      MenuItem::action("复位字号（回到跟随设置）", ZoomFontReset),
      MenuItem::separator(),
      MenuItem::action("上一个提示符", JumpPreviousMark),
      MenuItem::action("下一个提示符", JumpNextMark),
    ]),
    Menu::new("帮助").items(help_menu_items()),
  ]);
}

#[cfg(target_os = "macos")]
fn help_menu_items() -> Vec<MenuItem> {
  let mut items = vec![MenuItem::action("快捷键", OpenShortcuts)];
  // 组件 gallery 只给开发构建：正式用户不需要一个展示内部控件的入口。
  #[cfg(debug_assertions)]
  items.push(MenuItem::action("界面组件（调试）", zhimaterm_ui::keys::OpenGallery));
  items
}
