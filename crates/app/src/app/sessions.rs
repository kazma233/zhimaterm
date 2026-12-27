//! 会话与标签生命周期：开、分屏、关闭、激活、回收与拖拽排序。

use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, AppContext, Context, Entity, WeakEntity, Window, px, size};

use crate::views::grid;
use crate::views::panes::{self, PaneTree};
use crate::views::shell::{self, CloseTarget};
use crate::views::terminal_view::{AgentOffer, TERMINAL_GRID_PADDING, TerminalView};
use crate::workspace::{PaneId, SplitAxis};
use zhimaterm_session::{LocalShell, SessionTarget, file_for};
use zhimaterm_terminal::DEFAULT_SCROLLING_HISTORY;

use super::modals::modal_action;
use super::trace;
use super::{MAX_SESSIONS, SidebarSegment, Tab, ZhimaTermApp};

impl ZhimaTermApp {
  /// 新开一个本地会话标签并切过去：目录继承新开那一刻焦点格的 cwd
  /// （ADR-054），拿不到时由设置默认回落。
  pub(super) fn open_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    self.open_local_session(None, window, cx);
  }

  /// 开本地会话的共用入口：`inherited` 显式带入要继承的目录（关空补开时
  /// 是刚关掉的标签焦点格的目录，移除前采集）；None = 现查焦点格。
  fn open_local_session(&mut self, inherited: Option<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
    let cwd = inherited.or_else(|| self.focused_cwd(cx));
    self.open_session_with(
      SessionTarget::Local {
        shell: self.default_local_shell(cwd),
      },
      window,
      cx,
    );
  }

  /// 新开那一刻焦点格的 cwd（ADR-054）：SSH/WSL 焦点与尚未上报的格为 None。
  fn focused_cwd(&self, cx: &App) -> Option<std::path::PathBuf> {
    self
      .tabs
      .get(self.active)
      .and_then(Tab::focused_view)
      .and_then(|view| view.read(cx).cwd())
  }

  /// 设置里的默认本地 Shell 与工作目录（ADR-036）：路径可用性已在设置表单
  /// 校验，这里直接按用户选择构造；手改配置写坏了由会话启动失败显式报错。
  /// `inherited`（ADR-054）是发起格的当前目录，可采集时盖过设置默认。
  fn default_local_shell(&self, inherited: Option<std::path::PathBuf>) -> LocalShell {
    let (shell, cwd) = match self.settings.settings() {
      Some(store) => (
        store.local_shell_or_default().map(std::path::PathBuf::from),
        store.local_workdir_or_default().map(std::path::PathBuf::from),
      ),
      None => (None, None),
    };
    let cwd = inherited.or(cwd);
    match shell {
      Some(program) => LocalShell::Program { program, cwd },
      None => LocalShell::Default { cwd },
    }
  }

  // WSL 入口（ADR-021，仅 Windows）：呼出管理模态。入口在 Windows 上
  /// 常显——零分发版也能在线安装，不再是死按钮。
  #[cfg(windows)]
  pub(super) fn open_wsl_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    trace::event!("wsl_page_open");
    // 开会话是外壳的编排动作，经回调注入页面（ADR-007 修订七）。行内
    // 「连接」按钮 = 开会话并收掉管理模态（需求口径 §3.2）：会话落终端
    // 标签区，模态自动退出，不让用户再按一次 Esc
    let on_pick: crate::views::wsl_page::PickAction = Rc::new(|name, window, cx| {
      super::update_app(window, cx, |app, window, cx| {
        zhimaterm_ui::overlay::overlay_close_top(window, cx);
        app.open_wsl_distro(name, window, cx);
      });
    });
    let font = zhimaterm_ui::font::terminal_font(&self.font.family);
    let page = cx.new(|cx| crate::views::wsl_page::WslManagerPage::new(font, on_pick, cx));
    // 页面构造时自起首屏加载（注册表 + 磁盘占用），先渲染空态不卡入口。
    // 外壳方法已在自身 update 里，入栈必须走 self.overlay_open（无钩子通道）：
    // 全局 overlay_open 的入栈钩子会再 update 外壳而嵌套 panic
    self.overlay_open(Box::new(crate::views::wsl_page::WslManagerModal { page }), window, cx);
    cx.notify();
  }

  /// 开一个 WSL 分发版会话（管理模态行内「连接」按钮点到这里）：模态已先
  /// 被 pick 回调收掉，会话直接落标签区。
  #[cfg(windows)]
  pub(crate) fn open_wsl_distro(&mut self, distro: &str, window: &mut Window, cx: &mut Context<Self>) {
    // 分发版名是本机已登记的组件名，不是用户数据；随后的 open_session span
    // 只报得了 kind，具体是哪个发行版在这里留一行
    trace::event!("wsl_distro_open", distro);
    self.open_session_with(
      SessionTarget::Local {
        shell: LocalShell::Wsl {
          distro: distro.to_owned(),
        },
      },
      window,
      cx,
    );
  }

  /// 新开一个会话标签并切过去；本地与 SSH 只差目标。达到上限时不再创建。
  /// 标签初始名恒为自动标题（ADR-047 的用户名字只来自手动重命名）。
  pub(super) fn open_session_with(&mut self, target: SessionTarget, window: &mut Window, cx: &mut Context<Self>) {
    if self.tabs.len() >= MAX_SESSIONS {
      return;
    }
    // number 是会话编号：worker 那边的 session.spawn / 日志上下文用同一个值
    let _span = trace::span!(
      "open_session",
      kind = match &target {
        SessionTarget::Local { .. } => "local",
        SessionTarget::Ssh(_) => "ssh",
      },
      number = self.created + 1,
      tabs = self.tabs.len()
    );

    let number = self.created + 1;
    self.created = number;
    let view = self.new_view(number, target, None, cx);
    let pane = 1;
    let mut views = HashMap::new();
    views.insert(pane, view.clone());
    self.tabs.push(Tab {
      id: Tab::next_id(),
      tree: PaneTree::new(pane),
      views,
      name: None,
    });
    self.activate(self.tabs.len() - 1, window, cx);
  }

  // 建一个会话视图（标签首格与分屏新格共用）。
  pub(super) fn new_view(
    &self,
    number: usize,
    target: SessionTarget,
    remembered_agent: Option<AgentOffer>,
    cx: &mut Context<Self>,
  ) -> Entity<TerminalView> {
    // 本地格的回滚文件按会话编号命名（ADR-039），SSH 不持久化；命名
    // 契约（构造/解析）单点在 zhimaterm-session 的 scrollback。路径与
    // 开关分开：开关关掉时路径仍记在视图上，运行中重新打开按它续写
    let scrollback = scrollback_file_for(&target, number);
    // Agent 记录同构（ADR-069）：只挂本地宿主格；路径恒存，开关态另记。
    let agent_record = agent_record_file_for(&target, number);
    let agent_hook = agent_hook_file_for(&target, number);
    let metrics = self.metrics;
    let font = self.font.clone();
    // 会话固有参数从设置取一次：后端随格定型（ADR-050），运行中改设置
    // 只影响新格
    let params = crate::views::terminal_view::SessionParams {
      runtime: zhimaterm_session::RuntimeParams {
        option_as_alt: self
          .settings
          .settings()
          .map(|store| store.option_as_alt)
          .unwrap_or(false),
        scrolling_history: self
          .settings
          .settings()
          .map(|store| store.scrolling_history_or_default())
          .unwrap_or(DEFAULT_SCROLLING_HISTORY),
      },
      backend: self
        .settings
        .settings()
        .map(|store| store.terminal_backend_or_default())
        .unwrap_or_default(),
      scrollback_enabled: self.scrollback_enabled(),
      agent_resume_enabled: self.agent_resume_enabled(),
      cwd_integration: self.powershell_cwd_integration_enabled(),
    };

    let app = cx.entity().downgrade();
    let close_app = app.clone();
    let sftp_app = app.clone();
    let sidebar_app = app.clone();
    let hooks = crate::views::terminal_view::SessionHooks {
      state_changed: Rc::new(move |_view, cx| {
        // 工作目录等会话状态属于工作区（ADR-039）；推迟到视图
        // update 结束之后，快照才能安全读取每个 TerminalView
        let app = app.clone();
        cx.defer(move |cx| {
          let _ = app.update(cx, |app, cx| app.layout_changed(cx));
        });
      }),
      close_pane: Rc::new(move |view, window, cx| {
        let _ = close_app.update(cx, |app, cx| app.close_view(view, window, cx));
      }),
      close_sftp: Rc::new(move |window, cx| {
        let _ = sftp_app.update(cx, |app, cx| {
          app.set_sidebar_segment(SidebarSegment::Sessions, window, cx)
        });
      }),
      sidebar_changed: sidebar_repaint_hook(sidebar_app),
    };
    let editor = self.text_editor.clone();
    cx.new(|cx| {
      let mut view = TerminalView::new(
        cx,
        metrics,
        font,
        number,
        target,
        params,
        scrollback,
        agent_record,
        agent_hook,
        remembered_agent,
        hooks,
      );
      // 编辑器档位随会话建立带上（ADR-055）；后续变更由 apply_settings 推送
      view.set_editor(editor);
      // 渲染外观（UX-18–31）同口径：建格带上当前设置值，应用后扇出
      view.set_render_options(
        self
          .settings
          .settings()
          .map(|store| store.minimum_contrast_or_default())
          .unwrap_or(1.0),
        self
          .settings
          .settings()
          .map(|store| store.padding_color_or_default())
          .unwrap_or_default(),
        cx,
      );
      view
    })
  }

  /// 分割聚焦格（ADR-014）：新格的会话类型跟随原格（SSH 同目标新连接，
  /// 本地即本地 shell），新格自动获得焦点。
  pub(super) fn split_focused(&mut self, axis: SplitAxis, window: &mut Window, cx: &mut Context<Self>) {
    let Some(tab) = self.tabs.get_mut(self.active) else {
      return;
    };
    let Some(focused_view) = tab.focused_view().cloned() else {
      return;
    };
    // 树自己分配格标识并强制每标签上限；到上限时不动
    let Some(pane) = tab.tree.split(tab.tree.focused(), axis) else {
      return;
    };
    let _span = trace::span!("split", tab = self.active, axis, pane, number = self.created + 1);
    let target = focused_view.read(cx).split_target();
    let number = self.created + 1;
    self.created = number;
    let view = self.new_view(number, target, None, cx);
    let tab = &mut self.tabs[self.active];
    tab.views.insert(pane, view.clone());
    // 新格获得键盘焦点与树焦点
    let focus = view.read(cx).focus_handle();
    window.focus(&focus, cx);
    self.sync_pane_focus_ring(self.active, cx);
    self.sync_views_visibility(cx);
    self.sync_run_activation(cx);
    self.layout_changed(cx);
  }

  // 关闭标签里的一个格；关掉最后一个格即关掉标签。
  pub(super) fn close_pane(&mut self, tab_index: usize, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
    let Some(tab) = self.tabs.get_mut(tab_index) else {
      return;
    };
    let _span = trace::span!("close_pane", tab = tab_index, pane, panes = tab.views.len());
    // 关掉的格的目录先取走：树清空后的补开要继承它（ADR-054），而视图
    // 马上要移出映射，事后取不到
    let inherited = tab.views.get(&pane).and_then(|view| view.read(cx).cwd());
    tab.views.remove(&pane);
    let Some(next_pane) = tab.tree.close(pane) else {
      // 树已清空：整个标签收掉
      self.close_session_inheriting(tab_index, inherited, window, cx);
      return;
    };
    if tab_index == self.active {
      // 焦点跟着树走：关聚焦格时焦点已交给它的兄弟
      if let Some(view) = tab.views.get(&next_pane) {
        let focus = view.read(cx).focus_handle();
        window.focus(&focus, cx);
      }
    }
    self.sync_pane_focus_ring(tab_index, cx);
    self.sync_run_activation(cx);
    self.layout_changed(cx);
  }

  /// 把布局树焦点同步到各格的描边开关（ADR-064）：多格标签的焦点格画框，
  /// 单格或非焦点格清掉。视图只被动接收——焦点仍以布局树为唯一所有者。
  pub(super) fn sync_pane_focus_ring(&mut self, tab_index: usize, cx: &mut Context<Self>) {
    let Some(tab) = self.tabs.get(tab_index) else {
      return;
    };
    let focused = tab.tree.focused();
    let multi = tab.views.len() > 1;
    for (pane, view) in &tab.views {
      view.update(cx, |view, _| view.set_pane_focus_ring(multi && *pane == focused));
    }
  }

  /// 非活动标签的格几何同步（ADR-049 修订）：非活动标签不参与渲染、拿不到
  /// 画布回调里的 Resize，worker 会停在 fallback 尺寸，且回滚恢复门控
  /// （ADR-049 的 Pending）会一直挂到用户切过去。格几何本来就是布局的纯
  /// 函数（格区域 × 分屏树 × 格度量），在格区域变化或切换标签时直接推给
  /// 全部非活动标签；活动标签仍由画布按实际 bounds 校准（阻塞提示块占用
  /// 的高度只有渲染时才知道，不在这里猜）。
  pub(super) fn sync_inactive_pane_geometry(&self, cx: &mut Context<Self>) {
    let area = self.pane_area.get();
    if area.width <= 0. || area.height <= 0. {
      return;
    }
    for (tab_index, tab) in self.tabs.iter().enumerate() {
      if tab_index == self.active {
        continue;
      }
      for (pane, geometry) in pane_grid_geometries(&tab.tree, area, self.metrics) {
        if let Some(view) = tab.views.get(&pane) {
          view.update(cx, |view, _| view.set_grid_geometry(geometry));
        }
      }
    }
  }

  /// 点某一格：把树的焦点挪过去（键盘焦点由终端视图自己在按下时接管）。
  pub(super) fn focus_pane(&mut self, tab_index: usize, pane: PaneId, cx: &mut Context<Self>) {
    if let Some(tab) = self.tabs.get_mut(tab_index)
      && tab.tree.focus(pane)
    {
      self.sync_pane_focus_ring(tab_index, cx);
      self.sync_run_activation(cx);
      cx.notify();
    }
  }

  /// 切换左侧栏段。进入 SFTP 时把焦点交给文件列表；离开时焦点回终端。
  /// 运行段不抢焦点——用户可能只是点开看一眼监控。
  pub(super) fn set_sidebar_segment(&mut self, segment: SidebarSegment, window: &mut Window, cx: &mut Context<Self>) {
    if self.sidebar_segment == segment {
      return;
    }
    let previous = self.sidebar_segment;
    self.sidebar_segment = segment;
    match segment {
      SidebarSegment::Sftp => self.focus_sftp_panel(window, cx),
      // 离开会话段时焦点可能还在搜索框里；它一旦被隐藏，按键不能继续写进
      // 看不见的输入框，统一交回终端。离开 SFTP 同理。
      SidebarSegment::Sessions | SidebarSegment::Run
        if previous == SidebarSegment::Sessions || previous == SidebarSegment::Sftp =>
      {
        self.focus_terminal(window, cx);
      }
      _ => {}
    }
    self.sync_run_activation(cx);
    cx.notify();
  }

  /// ⌘⇧S：在会话与 SFTP 之间切换（再按一次收起）。SFTP 段始终显示当前
  /// 聚焦格自己的面板实例；切走再切回不重建。
  pub(super) fn toggle_sftp_segment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let segment = if self.sidebar_segment == SidebarSegment::Sftp {
      SidebarSegment::Sessions
    } else {
      SidebarSegment::Sftp
    };
    self.set_sidebar_segment(segment, window, cx);
  }

  /// 把焦点交给聚焦格的 SFTP 文件列表；面板尚未就绪时留在终端。
  fn focus_sftp_panel(&self, window: &mut Window, cx: &mut Context<Self>) {
    if let Some(view) = self.tabs.get(self.active).and_then(Tab::focused_view)
      && let Some(focus) = view.read(cx).sftp_focus_handle(cx)
    {
      window.focus(&focus, cx);
      return;
    }
    self.focus_terminal(window, cx);
  }

  fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
    if let Some(view) = self.tabs.get(self.active).and_then(Tab::focused_view) {
      window.focus(&view.read(cx).focus_handle(), cx);
    }
  }

  /// 首帧后的默认焦点：当前终端（可输入），不是侧栏列表。构造期视图还没
  /// 挂进派发树，那时调 `window.focus` 可能落空、焦点落到侧栏——首帧渲染
  /// 完成后再补一次。
  pub(super) fn focus_initial_terminal(&self, window: &mut Window, cx: &App) {
    let focus = self
      .tabs
      .get(self.active)
      .and_then(Tab::focused_view)
      .map(|view| view.read(cx).focus_handle());
    let Some(focus) = focus else {
      return;
    };
    if window.focused(cx).as_ref() == Some(&focus) {
      return;
    }
    window.on_next_frame(move |window, cx| window.focus(&focus, cx));
  }

  /// 只有「运行」段且聚焦格的探针需要采样：切段、切会话、切分屏焦点后
  /// 统一同步。SSH 监控常驻，不在这里处理。
  fn sync_run_activation(&mut self, cx: &mut Context<Self>) {
    let active_run = self.sidebar_segment == SidebarSegment::Run;
    let focused = self.tabs.get(self.active).map(|tab| tab.tree.focused());
    for (tab_index, tab) in self.tabs.iter().enumerate() {
      for (pane, view) in &tab.views {
        let active = active_run && tab_index == self.active && Some(*pane) == focused;
        view.update(cx, |view, cx| view.set_run_active(active, cx));
      }
    }
  }

  /// 关闭某个视图所在的格（结束提示的「关闭」按钮按视图身份定位）。
  pub(super) fn close_view(&mut self, view: Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
    let found = self.tabs.iter().enumerate().find_map(|(tab_index, tab)| {
      tab
        .views
        .iter()
        .find(|(_, candidate)| **candidate == view)
        .map(|(pane, _)| (tab_index, *pane))
    });
    if let Some((tab_index, pane)) = found {
      self.close_pane(tab_index, pane, window, cx);
    }
  }

  pub(super) fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
    self.activate_with_focus(index, true, window, cx);
  }

  /// 切换活动会话；`focus_terminal` 为 false 时把焦点留在侧栏列表（键盘
  /// 浏览会话时按 ↑↓ 不能把焦点甩进终端，否则下一次按键就写到 shell 里）。
  fn activate_with_focus(&mut self, index: usize, focus_terminal: bool, window: &mut Window, cx: &mut Context<Self>) {
    if index >= self.tabs.len() {
      return;
    }
    // 从哪切到哪都记下：这条路上会回头通知外壳（清响铃经钩子回壳重画），
    // 嵌套更新的 panic 报告靠这个 span 写得出「切标签时出的事」
    let _span = trace::span!("activate", from = self.active, index, focus_terminal);
    self.active = index;
    // 切走的那一格（及其标签）从此不再渲染：把布局几何推给非活动标签，
    // 让它们的 PTY 尺寸继续跟随布局，而不是停在最后一次画布校准的值
    self.sync_inactive_pane_geometry(cx);
    self.sync_run_activation(cx);
    if focus_terminal {
      let focus = self.tabs[index].focused_view().map(|view| view.read(cx).focus_handle());
      if let Some(focus) = focus {
        window.focus(&focus, cx);
      }
    } else {
      window.focus(&self.sidebar_focus, cx);
    }
    // 切到这个标签就算看过：清掉它全部格的响铃与通知标记（UX-33）
    for view in self.tabs[index].views.values() {
      view.update(cx, |view, cx| view.clear_bell(cx));
      view.update(cx, |view, cx| view.clear_notification(cx));
    }
    // 全部格的可见性随活动标签刷新（通知呈现 UX-32/33 的分支依据）
    self.sync_views_visibility(cx);
    // 活动标签属于工作区状态（ADR-037）：切标签即落盘
    self.layout_changed(cx);
  }

  /// 同步全部格的可见性（通知呈现 UX-32/33 的分支依据）：活动标签的格
  /// 置真，其余置假。切换 / 建格 / 恢复布局后调用；视图自己变化才重画。
  pub(super) fn sync_views_visibility(&mut self, cx: &mut Context<Self>) {
    for (tab_index, tab) in self.tabs.iter().enumerate() {
      let visible = tab_index == self.active;
      for view in tab.views.values() {
        view.update(cx, |view, cx| view.set_visible(visible, cx));
      }
    }
  }

  /// 键盘切换会话：按标签顺序循环，跳过浮层在场的情况（由调用方门控）。
  pub(super) fn cycle_session(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
    let Some(next) = active_after_cycle(self.active, self.tabs.len(), if forward { 1 } else { -1 }) else {
      return;
    };
    self.activate(next, window, cx);
  }

  /// 侧栏聚焦时的 ↑↓：切活动会话但焦点留在侧栏。
  pub(super) fn cycle_sidebar(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
    let Some(next) = active_after_cycle(self.active, self.tabs.len(), if forward { 1 } else { -1 }) else {
      return;
    };
    self.activate_with_focus(next, false, window, cx);
  }

  /// 侧栏 Home/End：跳到第一个或最后一个会话，焦点留在侧栏。
  pub(super) fn select_sidebar_edge(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
    if self.tabs.is_empty() {
      return;
    }
    let index = if last { self.tabs.len() - 1 } else { 0 };
    self.activate_with_focus(index, false, window, cx);
  }

  /// 会话正常结束后关掉它所在的格。
  ///
  /// 在帧后调用：render 期间不改列表也不切焦点。关掉最后一个格会由 `close_session`
  /// 收掉标签；关掉最后一个标签时会新开一个本地会话，所以窗口不会留成空的。
  pub(super) fn reap_ended_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let mut ended = Vec::new();
    for (tab_index, tab) in self.tabs.iter().enumerate() {
      for (pane, view) in &tab.views {
        if view.read(cx).ended() {
          ended.push((tab_index, *pane));
        }
      }
    }
    // 先收集后关闭：关闭会改动 tabs/views，收集时不能持有借用
    if ended.is_empty() {
      return;
    }
    // 定时器每 250ms 来一拍，空拍不进日志；有活干才起 span，下面的
    // close_pane 就带着「是回收触发的」这个祖先
    let _span = trace::span!("reap", ended = ended.len());
    for (tab_index, pane) in ended {
      self.close_pane(tab_index, pane, window, cx);
    }
  }

  /// 用户显式关闭一个格（多格时的 ⌘W）：目标需要确认就先挂起，
  /// 弹确认浮层；否则直接关。会话正常结束的自动回收不走这里。
  pub(super) fn request_close_pane(
    &mut self,
    tab_index: usize,
    pane: PaneId,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    let needs = self
      .tabs
      .get(tab_index)
      .and_then(|tab| tab.views.get(&pane))
      .is_some_and(|view| view.read(cx).needs_close_confirmation());
    if needs {
      self.open_confirm(CloseTarget::Pane { tab: tab_index, pane }, window, cx);
    } else {
      self.close_pane(tab_index, pane, window, cx);
    }
  }

  /// 用户显式关闭一个标签（侧栏 ✕、⌘W 最后一个格）：任一格需要确认就先挂起。
  pub(super) fn request_close_session(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
    let needs = self
      .tabs
      .get(index)
      .is_some_and(|tab| tab.views.values().any(|view| view.read(cx).needs_close_confirmation()));
    if needs {
      self.open_confirm(CloseTarget::Tab(index), window, cx);
    } else {
      self.close_session(index, window, cx);
    }
  }

  /// 打开确认浮层（ADR-044：Dialog 物种，可叠在业务模态之上）：焦点交给
  /// 浮层自己（ADR-043），打开前谁持有焦点由栈层记录，取消时归还。
  fn open_confirm(&mut self, target: CloseTarget, window: &mut Window, cx: &mut Context<Self>) {
    let (reason, sources) = self.close_confirm_text(&target, cx);
    // 两个动作在构造时绑定目标（ADR-007 修订七）：视图层不再回壳取方法
    let confirm = modal_action(cx, move |this, window, cx| {
      this.confirm_close_target(target, window, cx)
    });
    let cancel = modal_action(cx, |this, window, cx| this.cancel_close_target(window, cx));
    self.overlay_open(
      Box::new(shell::ConfirmCloseModal::new(reason, sources, confirm, cancel)),
      window,
      cx,
    );
  }

  /// 确认浮层的「关闭」：按挂起目标直接执行。挂起期间状态可能已变化
  /// （比如会话恰好自己结束），下标与格标识由 close_* 的边界检查兜底。
  /// 目标本身要被关掉，焦点交给关会话的路径（它会把焦点落到剩下的格）。
  pub(crate) fn confirm_close_target(&mut self, target: CloseTarget, window: &mut Window, cx: &mut Context<Self>) {
    // 出栈不归还焦点：关闭路径自己落焦点（丢掉打开前的持有者是对的——
    // 那个会话马上就要没了）
    zhimaterm_ui::overlay::overlay_host(cx).update(cx, |host, cx| {
      if host.drop_top() {
        cx.notify();
      }
    });
    match target {
      CloseTarget::Pane { tab, pane } => self.close_pane(tab, pane, window, cx),
      CloseTarget::Tab(index) => self.close_session(index, window, cx),
    }
    cx.notify();
  }

  /// 确认浮层的「取消」：浮层收起，焦点还给打开它之前的持有者。
  pub(crate) fn cancel_close_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    self.overlay_close_top(window, cx);
  }

  /// 确认浮层的文案：原因取目标里第一个需要确认的会话，来源标签逐个列出。
  fn close_confirm_text(&self, target: &CloseTarget, cx: &App) -> (String, Vec<String>) {
    let views: Vec<&Entity<TerminalView>> = match target {
      CloseTarget::Pane { tab, pane } => self
        .tabs
        .get(*tab)
        .and_then(|tab| tab.views.get(pane))
        .into_iter()
        .collect(),
      CloseTarget::Tab(index) => self
        .tabs
        .get(*index)
        .map(|tab| tab.views.values().collect())
        .unwrap_or_default(),
    };
    let reason = views
      .iter()
      .find_map(|view| view.read(cx).close_confirmation_reason())
      .unwrap_or("会话将被关闭")
      .to_owned();
    let sources = views.iter().map(|view| view.read(cx).source().to_owned()).collect();
    (reason, sources)
  }

  /// 关闭标签。至少保留一个：关掉最后一个时会立刻新开一个。
  fn close_session(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
    let inherited = self
      .tabs
      .get(index)
      .and_then(Tab::focused_view)
      .and_then(|view| view.read(cx).cwd());
    self.close_session_inheriting(index, inherited, window, cx);
  }

  /// `close_session` 的实作：`inherited` 是补开时要继承的目录（ADR-054）——
  /// 调用方在标签还完整时采集（直接关标签取焦点格；关最后一格时格已被
  /// `close_pane` 移出映射，由它先取好传入）。
  fn close_session_inheriting(
    &mut self,
    index: usize,
    inherited: Option<std::path::PathBuf>,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    if index >= self.tabs.len() {
      return;
    }
    let _span = trace::span!("close_session", index, tabs = self.tabs.len());

    self.tabs.remove(index);
    if self.tabs.is_empty() {
      self.open_local_session(inherited, window, cx);
      return;
    }

    let next = active_after_close(self.active, index, self.tabs.len());
    self.activate(next, window, cx);
  }

  // 拖拽排序：按指针所在的行使标签换位，正在拖的那一行保持当前选中。
  /// 返回是否真的换了位（同位或越界不动）。
  pub(super) fn drop_session(&mut self, from: usize, to: usize) -> bool {
    let Some(last) = self.tabs.len().checked_sub(1) else {
      return false;
    };
    let to = to.min(last);
    if from == to || from > last {
      return false;
    }
    // 只在真的换位时留一行：拖拽途中的同位调用不进日志
    trace::event!("drop_session", from, to);

    move_item(&mut self.tabs, from, to);
    self.active = active_after_move(self.active, from, to);
    true
  }

  // 给侧栏一行起名（ADR-047）：trim 后为空即清掉自定义名字、回到自动标题。
  /// 名字属于工作区状态，变了就落盘；没变不写。
  pub(super) fn rename_session(&mut self, index: usize, text: &str, cx: &mut Context<Self>) {
    let Some(tab) = self.tabs.get_mut(index) else {
      return;
    };
    let name = normalize_session_name(text);
    if tab.name == name {
      return;
    }
    tab.name = name;
    self.layout_changed(cx);
  }
}

/// 把 `from` 位置的元素移到 `to` 位置。
fn move_item<T>(items: &mut Vec<T>, from: usize, to: usize) {
  if from == to || from >= items.len() {
    return;
  }
  let item = items.remove(from);
  items.insert(to.min(items.len()), item);
}

/// 按格区域与分屏树换算各格的网格几何：格矩形内缩留白后按格像素换算行列
/// 与格像素（与画布路径同一口径，见 `grid::GridGeometry::from_size`）。
/// 纯函数，几何预推与单测共用。
pub(super) fn pane_grid_geometries(
  tree: &PaneTree,
  area: panes::Rect,
  metrics: zhimaterm_ui::font::CellMetrics,
) -> Vec<(PaneId, grid::GridGeometry)> {
  tree
    .layout(area)
    .into_iter()
    .map(|(pane, rect)| {
      let width = (rect.width - 2. * TERMINAL_GRID_PADDING).max(0.);
      let height = (rect.height - 2. * TERMINAL_GRID_PADDING).max(0.);
      let geometry = grid::GridGeometry::from_size(size(px(width), px(height)), metrics);
      (pane, geometry)
    })
    .collect()
}

/// 排序后当前会话的新下标：被拖的会话跟着自己走，跨过它的会话整体偏移一格。
fn active_after_move(active: usize, from: usize, to: usize) -> usize {
  if active == from {
    return to;
  }
  if from < active && to >= active {
    return active - 1;
  }
  if from > active && to <= active {
    return active + 1;
  }
  active
}
/// 循环切换后的会话下标：只有一个会话时没有「下一个」，返回 None 让调用方
/// 不白白重设焦点与落盘。
fn active_after_cycle(active: usize, len: usize, delta: isize) -> Option<usize> {
  if len <= 1 {
    return None;
  }
  Some((active as isize + delta).rem_euclid(len as isize) as usize)
}

/// 新会话的回滚文件路径（ADR-039）：只有本地格持久化回滚。是否读写由
/// 设置开关另行决定（见 [`ZhimaTermApp::scrollback_enabled`]）：路径先
/// 定下来，关掉记录后重新打开仍按同一文件续写。
fn scrollback_file_for(target: &SessionTarget, number: usize) -> Option<std::path::PathBuf> {
  matches!(target, SessionTarget::Local { .. })
    .then(|| file_for(number))
    .flatten()
}

/// Agent 会话记录路径（ADR-069）：只挂本地宿主格；WSL 的进程/环境都在
/// 子系统里，宿主侧拿不到 7577 报告，不建记录。
pub(super) fn agent_record_file_for(target: &SessionTarget, number: usize) -> Option<std::path::PathBuf> {
  match target {
    SessionTarget::Local { shell } if !shell.is_wsl() => zhimaterm_session::agent::record_file(number).ok(),
    _ => None,
  }
}

/// Agent hook 状态文件（ADR-069 修订）：与 7577 记录同一宿主格边界；WSL 的
/// 进程与环境在子系统里，拿不到 hook 事件，不建文件。
pub(super) fn agent_hook_file_for(target: &SessionTarget, number: usize) -> Option<std::path::PathBuf> {
  match target {
    SessionTarget::Local { shell } if !shell.is_wsl() => zhimaterm_session::agent_hook::hook_file(number).ok(),
    _ => None,
  }
}

/// 检查"会话是否已结束"的节奏。只读几个布尔值，不需要更密。
pub(super) const REAP_INTERVAL_MS: u64 = 250;

/// 关闭某个会话后应该激活哪一个：当前会话不变（或整体前移），
/// 关掉的正是当前会话时优先接替它的位置，末尾则退回前一个。
fn active_after_close(active: usize, closed: usize, remaining: usize) -> usize {
  if remaining == 0 {
    return 0;
  }
  match active.cmp(&closed) {
    Ordering::Less => active,
    Ordering::Greater => active - 1,
    Ordering::Equal => active.min(remaining - 1),
  }
}
/// 侧栏自定义名字的归一（ADR-047）：首尾空白去掉，空串等于「不起名」——
/// 回到自动标题，不把空字符串或一串空格固化成名字。
fn normalize_session_name(text: &str) -> Option<String> {
  let trimmed = text.trim();
  (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 「外壳重画侧栏」的钩子：推迟到本轮更新结束后再回壳。调它的视图可能正
/// 嵌在外壳自己的 update 里——切标签时外壳逐格清响铃，响过的格随即回调——
/// 同步回去就是嵌套 update。`cx.defer` 的回调跑在本轮 effect 冲刷阶段，那时
/// 实体的租约已经释放；侧栏仍在本帧内重画。
fn sidebar_repaint_hook<T: 'static>(app: WeakEntity<T>) -> Rc<dyn Fn(&mut App)> {
  Rc::new(move |cx| {
    let app = app.clone();
    cx.defer(move |cx| {
      let _ = app.update(cx, |_, cx| cx.notify());
    });
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  /// 切标签时外壳在自己的 update 里逐格清响铃，视图随即回调「重画侧栏」
  /// 钩子：同步回壳就是嵌套 update，gpui 直接 panic。
  #[gpui::test]
  fn sidebar_repaint_hook_is_safe_inside_the_owners_update(cx: &mut gpui::TestAppContext) {
    struct Owner;
    let owner = cx.new(|_| Owner);
    let hook = sidebar_repaint_hook(owner.downgrade());

    owner.update(cx, |_, cx| hook(cx));
    cx.run_until_parked();
  }

  /// 回滚文件只挂本地格：SSH 格任何时候都不持久化（ADR-039 的边界）。
  /// 开关态不改变路径本身（关掉后重新打开要按同一文件续写），只决定
  /// worker 是否读写。
  #[test]
  fn scrollback_files_attach_only_to_local_sessions() {
    let local = SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    };
    assert!(scrollback_file_for(&local, 7).is_some(), "本地格有回滚文件");

    let ssh = SessionTarget::Ssh(zhimaterm_session::SshTarget {
      host: "example.com".into(),
      port: 22,
      user: "tester".into(),
      auth: zhimaterm_session::SshAuth::agent_only(),
      forwards: Vec::new(),
      behavior: Default::default(),
    });
    assert_eq!(scrollback_file_for(&ssh, 7), None, "SSH 永不持久化回滚");
  }

  #[test]
  fn session_names_trim_and_treat_blank_as_unnamed() {
    assert_eq!(normalize_session_name("  生产库 "), Some("生产库".to_owned()));
    assert_eq!(normalize_session_name("db"), Some("db".to_owned()));
    assert_eq!(normalize_session_name(""), None);
    assert_eq!(normalize_session_name("   \t"), None);
  }
  #[test]
  fn reordering_moves_the_item_and_keeps_the_active_session() {
    let mut items = vec!["a", "b", "c"];
    move_item(&mut items, 0, 2);
    assert_eq!(items, vec!["b", "c", "a"]);

    // 拖动当前会话本身：跟着自己走
    assert_eq!(active_after_move(1, 1, 2), 2);
    // 别处的会话被拖到当前会话之前：当前后移一格
    assert_eq!(active_after_move(1, 2, 0), 2);
    // 别处的会话从当前会话之前拖到之后：当前前移一格
    assert_eq!(active_after_move(2, 0, 2), 1);
    // 完全不跨过当前会话：不变
    assert_eq!(active_after_move(0, 1, 2), 0);
  }
  #[test]
  fn cycling_wraps_and_needs_at_least_two_sessions() {
    assert_eq!(active_after_cycle(0, 0, 1), None);
    assert_eq!(active_after_cycle(0, 1, 1), None);
    assert_eq!(active_after_cycle(0, 3, 1), Some(1));
    assert_eq!(active_after_cycle(2, 3, 1), Some(0), "末尾向前绕回第一个");
    assert_eq!(active_after_cycle(0, 3, -1), Some(2), "第一个向后绕回末尾");
    assert_eq!(active_after_cycle(1, 3, -1), Some(0));
  }

  /// 非活动标签的格几何由布局纯函数换算（ADR-049 修订）：格区域减侧栏
  /// 与顶栏后的矩形 × 分屏树 × 格度量，内缩留白后与画布同一口径取整。
  /// 回归点：非活动标签不渲染、拿不到画布 Resize，worker 停在 fallback
  /// 尺寸且回滚恢复门控永久 Pending——曾导致每个非活动本地格占满一核。
  #[test]
  fn inactive_tab_geometry_matches_the_canvas_conversion() {
    let metrics = zhimaterm_ui::font::CellMetrics::for_tests(8.6, 19.0);
    let area = panes::Rect {
      x: 340.,
      y: 34.,
      width: 1332.,
      height: 845.,
    };
    let tree = PaneTree::new(1);
    let geometries = pane_grid_geometries(&tree, area, metrics);
    assert_eq!(geometries.len(), 1);
    let (pane, geometry) = geometries[0];
    assert_eq!(pane, 1);

    // 与画布路径同口径：格矩形内缩留白后的尺寸交给 GridGeometry::from_size
    let canvas_area = size(px(1332. - 12.), px(845. - 12.));
    assert_eq!(geometry, grid::GridGeometry::from_size(canvas_area, metrics));
    assert_eq!(geometry.cell_width, 9);
    assert_eq!(geometry.cell_height, 19);
    assert!(geometry.columns > 100, "非活动格应有真实列数：{geometry:?}");
    assert!(geometry.lines > 30, "非活动格应有真实行数：{geometry:?}");
  }

  /// 分屏树里的每一格都有几何：并排对半后两格列数相同，都远大于 fallback。
  #[test]
  fn split_tab_geometry_covers_every_pane() {
    let metrics = zhimaterm_ui::font::CellMetrics::for_tests(8.6, 19.0);
    let area = panes::Rect {
      x: 340.,
      y: 34.,
      width: 1332.,
      height: 845.,
    };
    let mut tree = PaneTree::new(1);
    let second = tree.split(1, SplitAxis::SideBySide).expect("可分割");
    let geometries = pane_grid_geometries(&tree, area, metrics);
    assert_eq!(geometries.len(), 2);
    assert_eq!(geometries[0].0, 1);
    assert_eq!(geometries[1].0, second);
    assert_eq!(geometries[0].1.columns, geometries[1].1.columns, "对半分割两格同宽");
    assert!(
      geometries[1].1.columns > 50,
      "分屏格仍应远大于 fallback：{:?}",
      geometries[1].1
    );
    // 两格合计列宽不应超过整区列数（中间扣掉了分割条）
    let whole = pane_grid_geometries(&PaneTree::new(1), area, metrics)[0].1.columns;
    assert!(geometries[0].1.columns * 2 <= whole);
  }

  #[test]
  fn closing_a_session_keeps_the_current_one_or_moves_to_the_neighbour() {
    // 关掉当前会话右侧的：当前不变
    assert_eq!(active_after_close(0, 2, 2), 0);
    // 关掉当前会话左侧的：当前整体前移
    assert_eq!(active_after_close(2, 0, 2), 1);
    // 关掉当前会话本身：接替它的位置
    assert_eq!(active_after_close(1, 1, 3), 1);
    // 关掉末尾的当前会话：退回最后一个可用位置
    assert_eq!(active_after_close(2, 2, 2), 1);
    // 只剩一个会话时的兜底
    assert_eq!(active_after_close(0, 0, 0), 0);
  }
}
