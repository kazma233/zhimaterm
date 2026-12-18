//! 模态装配：连接、设置、转发、快捷键与重命名/口令对话框，以及动作回调。

use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, AppContext, Context, Entity, FocusHandle, Window, px};

use crate::settings::form::{
  CandidateLists, ModalActions, SettingsError, SettingsForm, SettingsModal, ToolWindowAction,
};
use crate::settings::{self, SettingsValues, merge_font_features};
use crate::views::shell;
use crate::views::terminal_view::TerminalView;
use crate::views::theme_picker;
use zhimaterm_connections::connect::{self, ConnectEditModal, ConnectForm, ConnectModal};
use zhimaterm_connections::connections;
use zhimaterm_connections::connections::{SavedSources, StoreWriteError};
use zhimaterm_session::SessionTarget;
use zhimaterm_session::agent_hook::{AgentHookStore, AgentHookTool};
use zhimaterm_session::agent_hook_install::{self, InstallOutcome};
use zhimaterm_terminal::DEFAULT_SCROLLING_HISTORY;
use zhimaterm_ui::WindowAction;
use zhimaterm_ui::dialog::{self, Dialog, DialogAnswer};
use zhimaterm_ui::font::{self, CellMetrics, FontConfig};
use zhimaterm_ui::overlay::overlay_host;

use super::trace;
use super::{ZhimaTermApp, update_app};

impl ZhimaTermApp {
  /// 栈顶模态的输入框焦点环：按视觉顺序排的输入框句柄。模态没有输入框
  /// 时是空环（快捷键参考、WSL 选择）。没有浮层时 None。
  fn modal_focus_ring(&self, cx: &App) -> Option<Vec<FocusHandle>> {
    overlay_host(cx).read(cx).top_view().map(|view| view.focus_ring(cx))
  }

  /// 栈顶浮层内的 Tab / ⇧Tab：焦点沿焦点环走一圈（作用域根 → 各输入框 →
  /// 回到作用域根）。没有浮层时不拦，Tab 仍发给终端里的前台程序。
  pub(super) fn move_modal_focus(&mut self, backward: bool, window: &mut Window, cx: &mut Context<Self>) {
    let Some(scope) = overlay_host(cx).read(cx).top_scope().cloned() else {
      return;
    };
    let Some(ring) = self.modal_focus_ring(cx) else {
      return;
    };
    let mut cycle = Vec::with_capacity(ring.len() + 1);
    cycle.push(scope);
    cycle.extend(ring.iter().cloned());
    let current = window.focused(cx);
    let index = next_focus_index(&cycle, current.as_ref(), backward);
    if let Some(target) = cycle.get(index) {
      window.focus(target, cx);
    }
  }

  // 栈顶的连接编辑表单（栈顶是编辑模态时才有）。经 as_any 下钻取具体类型
  /// （ADR-044）：编辑模态开着动作才有落点，换模态或关掉自然拿不到。
  ///
  /// 这个查找兼作存活守卫：编辑模态关闭后迟到的动作（失焦展开、钥匙串回
  /// 填）查不到表单即 no-op。不要改成闭包捕获表单实体——那会让迟到动作
  /// 写进已关闭的模态。返回实体句柄（克隆）而不是引用：调用方随后还要
  /// update 表单，引用会把 cx 的借用焊死。
  fn connect_form(&self, cx: &App) -> Option<Entity<ConnectForm>> {
    overlay_host(cx)
      .read(cx)
      .top_view()?
      .as_any()
      .downcast_ref::<ConnectEditModal>()
      .map(|modal| modal.form.clone())
  }

  /// 栈顶的设置表单（栈顶是设置模态时才有）。同 [`Self::connect_form`]：
  /// 查找兼作存活守卫，返回实体句柄。
  fn settings_form(&self, cx: &App) -> Option<Entity<SettingsForm>> {
    overlay_host(cx)
      .read(cx)
      .top_view()?
      .as_any()
      .downcast_ref::<SettingsModal>()
      .map(|modal| modal.form.clone())
  }

  /// 栈顶转发表单存在时对它做一次修改（toggle_kind 等）：修改在栈实体的
  /// update 闭包内完成——跨 update 边界拿不到栈顶的可变引用。
  fn mutate_forward_form(
    &mut self,
    cx: &mut Context<Self>,
    mutate: impl FnOnce(&mut zhimaterm_connections::forward_form::ForwardForm),
  ) {
    overlay_host(cx).update(cx, |host, cx| {
      if let Some(form) = host
        .top_view_mut()
        .and_then(|view| {
          view
            .as_any_mut()
            .downcast_mut::<zhimaterm_connections::forward_form::ForwardModal>()
        })
        .map(|modal| &mut modal.form)
      {
        mutate(form);
        cx.notify();
      }
    });
  }

  /// 打开「添加转发规则」表单（ADR-038）：规则落点由点按钮的会话经
  /// [`zhimaterm_connections::forward_form::ForwardTarget`] 能力注入，域不见视图类型。
  pub(super) fn open_forward_form(&mut self, view: Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
    let target: Rc<dyn zhimaterm_connections::forward_form::ForwardTarget> = Rc::new(ViewForwardTarget { view });
    let modal = zhimaterm_connections::forward_form::ForwardModal {
      form: zhimaterm_connections::forward_form::ForwardForm::new(font::terminal_font(&self.font.family), cx),
      target,
      actions: forward_modal_actions(cx),
    };
    self.overlay_open(Box::new(modal), window, cx);
  }

  /// 校验并应用转发表单：id 接在该会话现有规则之后，下发到 worker 后
  /// 按「同时保存到连接」写回配置。
  fn apply_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let host = overlay_host(cx);
    let (target, rule) = {
      let Some(modal) = host.read(cx).top_view().and_then(|view| {
        view
          .as_any()
          .downcast_ref::<zhimaterm_connections::forward_form::ForwardModal>()
      }) else {
        return;
      };
      let next_id = modal.target.rules(cx).iter().map(|rule| rule.id).max().unwrap_or(0) + 1;
      let rule = modal.form.rule(next_id, cx);
      (modal.target.clone(), rule)
    };
    match rule {
      Ok(rule) => {
        self.overlay_close_top(window, cx);
        target.add(rule, cx);
        self.forwards_changed(target.as_ref(), cx);
      }
      Err(message) => {
        self.mutate_forward_form(cx, |form| form.set_error(Some(message)));
        // 校验没过：焦点放到监听端口，用户接着改这个框
        let focus = overlay_host(cx)
          .read(cx)
          .top_view()
          .and_then(|view| {
            view
              .as_any()
              .downcast_ref::<zhimaterm_connections::forward_form::ForwardModal>()
          })
          .map(|modal| modal.form.focus_handle(cx));
        if let Some(focus) = focus {
          window.focus(&focus, cx);
        }
        cx.notify();
      }
    }
  }

  /// 删除运行中的转发规则（ADR-038）：视图侧删除 + 保存连接回写一次
  /// 编排完（对齐 `apply_forward` 的形状）。由浮层 ✕ 经 ForwardHooks 调入。
  pub(super) fn remove_session_forward(
    &mut self,
    view: Entity<TerminalView>,
    id: zhimaterm_session::ForwardId,
    cx: &mut Context<Self>,
  ) {
    view.update(cx, |view, cx| view.remove_forward(id, cx));
    self.forwards_changed(&ViewForwardTarget { view }, cx);
  }

  /// 转发规则增删后的回写（ADR-038）：会话匹配保存连接且勾选「同时保存
  /// 到连接」时，用当前规则表覆盖该条保存连接的转发配置。
  pub(super) fn forwards_changed(
    &mut self,
    target: &dyn zhimaterm_connections::forward_form::ForwardTarget,
    cx: &mut Context<Self>,
  ) {
    let Some((host, port, user)) = target.save_identity(cx) else {
      return;
    };
    let forwards: Vec<connections::SavedForward> = target.rules(cx).iter().map(saved_forward_of).collect();
    self.saved.update(cx, |sources, _| {
      // 冻结的自动回写静默跳过（GLOSSARY「持久化冻结」）：不是用户显式
      // 动作，错误无处安放；显式忽略让这个决定可评审
      if sources.is_frozen() {
        return;
      }
      if let Err(error) = sources.replace_forwards(&host, port, &user, forwards) {
        sources.set_error(format!("转发规则写回失败：{error}"));
      }
    });
    cx.notify();
  }

  /// 打开 SSH 连接弹窗：落在已保存连接的列表（ADR-048）。列表没有输入框，
  /// 焦点归模态作用域根（ADR-043）；编辑是浮层栈上的独立模态，打开时再聚焦
  /// 主机框。
  pub(super) fn open_connect_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    self.overlay_open(
      Box::new(ConnectModal {
        actions: connect_modal_actions(cx),
        saved: self.saved.clone(),
      }),
      window,
      cx,
    );
    cx.notify();
  }

  /// 打开编辑模态（行主体点击载入某条、或「新建连接」的空白态）：浮层栈上
  /// 压在列表模态之上（ADR-048 修订，与 WSL 管理模态的编辑层同一套叠放）。
  /// 表单实体归这次编辑会话所有——关闭即丢弃，重开是全新表单。
  fn open_connect_edit(
    &mut self,
    saved: Option<connections::SavedConnection>,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    // 输入框用终端同一套等宽字体：光标定位与点击命中都是按字宽算的，
    // 而且路径、主机名这类文本本来就适合等宽。实体与占位文案由表单自建。
    let form = cx.new(|cx| ConnectForm::new(font::terminal_font(&self.font.family), cx));
    // 表单的开关、折叠与转发草稿增删经表单实体一次转发到这里重渲染
    cx.observe(&form, |_, _, cx| cx.notify()).detach();
    // 主机字段失焦时展开粘贴的 `user@host:port`：粘一次就拆好，
    // 拆完在表单里肉眼可见（「用户」「端口」被填上）
    let host_focus = form.read(cx).host_focus(cx);
    cx.on_blur(&host_focus, window, |this, _window, cx| {
      if let Err(message) = this.expand_host_form(cx) {
        this.fail_form(message, cx);
      }
    })
    .detach();
    // 载入（含转发草稿重建）都在表单里，见 ADR-026；新建则清成空白态
    if let Some(saved) = saved {
      form.update(cx, |form, cx| form.load_saved(&saved, cx));
    } else {
      form.update(cx, |form, cx| form.reset_new(cx));
    }
    self.overlay_open(
      Box::new(ConnectEditModal {
        form,
        actions: connect_edit_actions(cx),
      }),
      window,
      cx,
    );
    window.focus(&host_focus, cx);
    cx.notify();
  }

  /// 打开设置表单：先从盘上重读设置（ADR-055 修订），外部改动进预填、
  /// 不再被陈旧内存值覆盖，修好的冻结文件也随这次重读自动解冻。表单按
  /// 重读后的生效值预填（建造与预填由表单自持）。焦点归模态自己
  /// （ADR-043），不落到某个输入框上。
  pub(super) fn open_settings_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let (store, error) = settings::Store::load();
    self.settings = store;
    self.settings_error = error;
    let store = self.settings.settings();
    // 连字与手输特性：文件里的 calt 折进开关，输入框只带其余特性
    // （ADR-059）——表单里的特性串永远是校验能过的形态
    let (font_ligatures, font_features) = store
      .map(|store| store.form_ligature_features())
      .unwrap_or((true, String::new()));
    // 字体家族/字号优先取盘上保存值：表单编辑的是「设置」，应用后会落到
    // self.font；盘上没存（自动挑选/默认值）才回落当前生效值
    let current = SettingsValues {
      font_family: store
        .and_then(|store| store.font_family.clone())
        .unwrap_or_else(|| self.font.family.clone()),
      font_size: store
        .map(|store| store.font_size_or_default())
        .unwrap_or(self.font.size),
      font_ligatures,
      font_features,
      ui_font_family: store
        .and_then(|store| store.ui_font_family.clone())
        .or_else(|| self.ui_font_family.clone()),
      ui_font_size: store
        .map(|store| store.ui_font_size_or_default())
        .unwrap_or(self.ui_font_size),
      scrolling_history: store
        .map(|store| store.scrolling_history_or_default())
        .unwrap_or(DEFAULT_SCROLLING_HISTORY),
      local_shell: store.and_then(|store| store.local_shell.clone()),
      local_workdir: store.and_then(|store| store.local_workdir.clone()),
      option_as_alt: store.map(|store| store.option_as_alt).unwrap_or(false),
      terminal_backend: store
        .map(|store| store.terminal_backend_or_default())
        .unwrap_or_default(),
      text_editor: store.and_then(|store| store.text_editor.clone()),
      restore_scrollback: store
        .map(|store| store.restore_scrollback_or_default())
        .unwrap_or(false),
      restore_agent_sessions: store
        .map(|store| store.restore_agent_sessions_or_default())
        .unwrap_or(true),
      powershell_cwd_integration: store
        .map(|store| store.powershell_cwd_integration_or_default())
        .unwrap_or(true),
      trace_log: store.map(|store| store.trace_log_or_default()).unwrap_or(false),
    };
    // 候选只在打开时取一次：系统字体列表与注册表不会在表单打开期间变化
    let lists = CandidateLists {
      terminal_fonts: font::installed_font_candidates(cx.text_system()),
      ui_fonts: font::system_font_candidates(cx.text_system()),
      shells: zhimaterm_local::shells::candidates(),
      editors: zhimaterm_local::editors::candidates()
        .into_iter()
        .map(|(kind, _)| kind.id().to_owned())
        .collect(),
    };
    let form = cx.new(|cx| SettingsForm::new(lists, current, cx));
    // 表单自改即重画（与连接表单同一机制，ADR-026）：渲染层直调表单实体，
    // 外壳只经 observe 感知
    cx.observe(&form, |_, _, cx| cx.notify()).detach();
    self.overlay_open(
      Box::new(SettingsModal {
        form,
        actions: settings_modal_actions(cx),
        // 读盘错误在打开时快照:模态打开期间设置文件不会再被写
        // (主题下拉已被互斥收起),不需要每帧读外壳
        error_banner: self.settings_error.clone(),
        // 目录也是环境事实：打开时解析一次，模态只展示路径
        scrollback_dir: zhimaterm_base::config_paths::scrollback_dir().ok(),
        diag_dir: zhimaterm_base::config_paths::diagnostics_dir().ok(),
      }),
      window,
      cx,
    );
  }

  /// 显式安装检测到的 Agent hooks（ADR-069 修订）：只由设置页按钮触发，
  /// 不在启动/升级时自动写工具配置。单个工具失败不阻断其余工具。
  fn install_agent_hooks(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
    let outcomes = agent_hook_install::install_detected();
    if let Some(form) = self.settings_form(cx) {
      form.update(cx, |form, cx| form.refresh_agent_hook_status(cx));
    }
    if outcomes.is_empty() {
      zhimaterm_ui::toast::info(cx, "未检测到已安装的 Agent；可用各行的“安装”".to_owned());
      return;
    }
    self.report_install_outcomes(&outcomes, "安装", None, cx);
  }

  /// 单工具安装：检测只作提示，用户明确点这一行就装，不依赖 PATH。
  fn install_agent_hook(&mut self, tool: AgentHookTool, _window: &mut Window, cx: &mut Context<Self>) {
    let outcome = agent_hook_install::install_one(tool);
    if let Some(form) = self.settings_form(cx) {
      form.update(cx, |form, cx| form.refresh_agent_hook_status(cx));
    }
    self.report_install_outcomes(&[outcome], "安装", None, cx);
  }

  /// 卸载本应用写入的 Agent hooks；用户自己的 hook 条目保留。
  fn uninstall_agent_hooks(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
    let outcomes = agent_hook_install::uninstall_all();
    self.finish_uninstall(outcomes, None, cx);
  }

  fn uninstall_agent_hook(&mut self, tool: AgentHookTool, _window: &mut Window, cx: &mut Context<Self>) {
    let outcome = agent_hook_install::uninstall_one(tool);
    self.finish_uninstall(vec![outcome], Some(tool), cx);
  }

  fn finish_uninstall(&mut self, outcomes: Vec<InstallOutcome>, tool: Option<AgentHookTool>, cx: &mut Context<Self>) {
    let any_success = outcomes.iter().any(|outcome| !outcome.is_failed());
    let mut note = None;
    if any_success {
      if let Err(error) = self.clear_agent_hook_records(tool) {
        note = Some(error);
      }
      for view in self.views() {
        view.update(cx, |view, cx| view.clear_hook_offer(tool.map(AgentHookTool::id), cx));
      }
    }
    if let Some(form) = self.settings_form(cx) {
      form.update(cx, |form, cx| form.refresh_agent_hook_status(cx));
    }
    self.report_install_outcomes(&outcomes, "卸载", note.as_deref(), cx);
  }

  fn report_install_outcomes(
    &self,
    outcomes: &[InstallOutcome],
    verb: &str,
    note: Option<&str>,
    cx: &mut Context<Self>,
  ) {
    let failed = outcomes.iter().filter(|outcome| outcome.is_failed()).count();
    let succeeded = outcomes.len().saturating_sub(failed);
    if failed == 0 {
      if let Some(note) = note {
        zhimaterm_ui::toast::error(cx, format!("已{verb} {succeeded} 个 Agent hooks，但{note}"));
        return;
      }
      let suffix = if verb == "安装" && outcomes.iter().any(|outcome| outcome.tool() == AgentHookTool::Codex) {
        "；Codex 需在 /hooks 里信任"
      } else {
        ""
      };
      zhimaterm_ui::toast::info(cx, format!("已{verb} {succeeded} 个 Agent hooks{suffix}"));
    } else if succeeded == 0 {
      let detail = outcomes
        .iter()
        .find(|outcome| outcome.is_failed())
        .map(InstallOutcome::message)
        .unwrap_or_default();
      let note = note.map(|note| format!("；{note}")).unwrap_or_default();
      zhimaterm_ui::toast::error(cx, format!("{verb}失败：{detail}{note}"));
    } else {
      let note = note.map(|note| format!("；{note}")).unwrap_or_default();
      zhimaterm_ui::toast::error(cx, format!("{succeeded} 个已{verb}，{failed} 个失败，详见设置页{note}"));
    }
  }

  /// 打开设置文件（ADR-055 修订）：用重读后的编辑器档位直开盘上的
  /// settings.json——外部改过档位时立即尊重新值。冻结（读盘失败）时路径
  /// 仍在，打开正是修文件的入口；打开失败沿用该 ADR 的静默口径。
  /// 只有配置目录本身定位失败才无处可开，如实报在表单底部。
  fn open_settings_file(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
    let choice = crate::editor::EditorChoice::from_setting(
      self
        .settings
        .settings()
        .and_then(|settings| settings.text_editor.as_deref()),
    );
    let Some(path) = self.settings.file_path() else {
      return self.fail_settings("无法定位设置文件：配置目录不可用".into(), cx);
    };
    crate::editor::open(&choice, path, None, None);
  }

  /// 打开回滚记录目录（ADR-039）：用系统文件管理器直开，供用户查看或清理
  /// 记录。目录还没被创建过（从未落过回滚）时先建好再开——记录入口不该因为
  /// 「还没有内容」而打不开；失败报在设置表单底部，不静默吞掉。
  fn open_scrollback_dir(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
    let dir = match zhimaterm_base::config_paths::scrollback_dir() {
      Ok(dir) => dir,
      Err(error) => return self.fail_settings(format!("无法定位回滚记录目录：{error:#}"), cx),
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
      return self.fail_settings(format!("创建回滚记录目录失败：{error}"), cx);
    }
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    if let Err(error) = std::process::Command::new(program).arg(&dir).spawn() {
      self.fail_settings(format!("打开回滚记录目录失败：{error}"), cx);
    }
  }

  /// 打开诊断目录（ADR-075 修订段）：应用日志与崩溃报告都在这里，「把日志
  /// 发出来」从这里开始。目录由诊断初始化创建过；为首次点击也一定能开，
  /// 照回滚目录同法先建好再开，失败报在表单底部。
  fn open_diag_dir(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
    let dir = match zhimaterm_base::config_paths::diagnostics_dir() {
      Ok(dir) => dir,
      Err(error) => return self.fail_settings(format!("无法定位诊断目录：{error:#}"), cx),
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
      return self.fail_settings(format!("创建诊断目录失败：{error}"), cx);
    }
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    if let Err(error) = std::process::Command::new(program).arg(&dir).spawn() {
      self.fail_settings(format!("打开诊断目录失败：{error}"), cx);
    }
  }

  /// 打开快捷键参考模态（只读，Esc 关闭）。
  pub(super) fn open_shortcuts_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    self.overlay_open(Box::new(shell::ShortcutsModal), window, cx);
  }

  /// 关于窗口：版本与产品定位的最小信息，懒得多一个视图。
  pub(super) fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let dialog = Dialog::alert(
      "关于 ZhimaTerm",
      format!(
        "ZhimaTerm {}\n面向开发者的 Rust 桌面终端：本地/SSH 会话、分屏与内置 SFTP。",
        env!("CARGO_PKG_VERSION")
      ),
    );
    let on_answer: dialog::OnAnswer = Rc::new(|_, _, _| {});
    self.overlay_open(dialog::modal(dialog, on_answer), window, cx);
  }

  /// 主机字段粘贴串的展开（拆进「用户」「端口」）已由表单持有；失焦、回车提交
  /// 三个入口都从这里走（见 ADR-026）。
  fn expand_host_form(&mut self, cx: &mut Context<Self>) -> Result<(), connect::FormError> {
    let Some(form) = self.connect_form(cx) else {
      return Ok(());
    };
    form.update(cx, |form, cx| form.expand_host(cx))
  }

  /// 私钥文件的原生文件选择器：选中即把路径写回输入框（这一步不算"改连接"，
  /// 与手输路径等价，改动判定仍由基线比较负责）。
  fn pick_key_file(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
    if self.connect_form(cx).is_none() {
      return;
    }
    let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
      files: true,
      directories: false,
      multiple: false,
      prompt: Some("选择私钥文件".into()),
    });
    cx.spawn(async move |this, cx| {
      let path = picked
        .await
        .ok()
        .and_then(|result| result.ok())
        .flatten()
        .and_then(|paths| paths.into_iter().next());
      // 取消与失败都当作没选；选好了才回填
      let Some(path) = path else {
        return;
      };
      let text = path.to_string_lossy().into_owned();
      // 期间表单可能已被关掉或换成另一条连接：拿不到表单就什么都不做
      let _ = this.update(cx, |app, cx| {
        if let Some(form) = app.connect_form(cx) {
          form.update(cx, |form, cx| form.set_key_path(&text, cx));
        }
      });
    })
    .detach();
  }

  /// 与字段无关的失败（打开设置文件、打开目录）统一显示在表单底部，不弹窗；
  /// 停在当前分类——错误不指向某一页的字段。
  fn fail_settings(&mut self, message: String, cx: &mut Context<Self>) {
    if let Some(form) = self.settings_form(cx) {
      form.update(cx, |form, cx| form.fail_global(message, cx));
    }
    cx.notify();
  }

  /// 校验失败（ADR-071）：表单切到出错字段所在的分类再报错。分类确实变了
  /// 时，上一页持焦的输入框已不在树上——焦点句柄不在派发路径上，Esc/Tab 都
  /// 到不了应用根——把焦点还给作用域根（连接弹窗切视图的同一处理）。
  fn fail_settings_validation(&mut self, error: SettingsError, window: &mut Window, cx: &mut Context<Self>) {
    let switched = self
      .settings_form(cx)
      .map(|form| form.update(cx, |form, cx| form.fail(error, cx)))
      .unwrap_or_default();
    if switched && let Some(scope) = overlay_host(cx).read(cx).top_scope().cloned() {
      window.focus(&scope, cx);
    }
    cx.notify();
  }

  /// 应用字体设置：先换所有会话的终端字体与界面字体/字号，再尽力落盘。
  /// 落盘失败不回滚界面——设置不持久化只影响重启后的体验，明确报错即可。
  fn apply_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let Some(form) = self.settings_form(cx) else {
      return;
    };
    let _span = trace::span!("apply_settings");
    let edited = match form.update(cx, |form, cx| form.edited_settings(cx)) {
      Ok(edited) => edited,
      Err(error) => return self.fail_settings_validation(error, window, cx),
    };

    let font = FontConfig {
      family: edited.font_family.clone(),
      size: edited.font_size,
      // 连字开关与手输特性的合流单点（ADR-059）
      features: merge_font_features(edited.font_ligatures, edited.font_feature_pairs()),
    };
    let metrics = CellMetrics::measure(cx.text_system(), &font);
    self.font = font.clone();
    self.metrics = metrics;
    let runtime = zhimaterm_session::RuntimeParams {
      option_as_alt: edited.option_as_alt,
      scrolling_history: edited.scrolling_history,
    };
    // 编辑器档位（ADR-055）：立即推给全部已开会话（字体同一时机）
    self.text_editor = crate::editor::EditorChoice::from_setting(edited.text_editor.as_deref());
    let editor = self.text_editor.clone();
    for view in self.views() {
      view.update(cx, |view, cx| view.set_font(font.clone(), metrics, cx));
      view.update(cx, |view, _| view.set_runtime_params(runtime));
      view.update(cx, |view, _| view.set_editor(editor.clone()));
    }
    // 界面字号 = rem 根：改一处，所有用 rem 标定的界面文字一起缩放
    self.ui_font_size = edited.ui_font_size;
    window.set_rem_size(px(edited.ui_font_size));
    // 界面字体：应用根节点按它设置，下一帧全部界面文字继承
    self.ui_font_family = edited.ui_font_family.clone();

    // 冻结与落盘在 Store 域内裁决（GLOSSARY「持久化冻结」）；前缀是本动作
    // 的语境（界面已经换上了）
    let trace_before = self.trace_log_enabled();
    let applied = self.settings.apply(&edited);
    if let Err(message) = applied {
      return self.fail_settings(format!("已应用，但{message}"), cx);
    }

    // 回滚开关（ADR-039）：落盘成功后才停记录——worker 收到关闭指令会删掉
    // 本格文件，写盘失败时磁盘仍是「开」，提前删历史会变成开着记录却只剩
    // 空目录。开启没有销毁性，也同样放在落盘之后，失败时行为维持原样。
    for view in self.views() {
      view.update(cx, |view, _| view.set_scrollback_enabled(edited.restore_scrollback));
      view.update(cx, |view, _| {
        view.set_agent_resume_enabled(edited.restore_agent_sessions)
      });
      if !edited.restore_agent_sessions {
        view.update(cx, |view, cx| view.clear_agent_offer(cx));
      }
    }
    // 编排追踪通道（ADR-075 §7）：设置应用即运行时生效，不用重启。值没动
    // 就不碰——每次「应用」都写一行会把排查窗口的起止搅浑
    if self.trace_log_enabled() != trace_before {
      trace::set_enabled(edited.trace_log);
    }
    // Agent hook 总开关（ADR-069 修订）：与状态清理共用锁；写失败必须让
    // 用户看见，不能设置显示已关闭而 helper 还能继续写。
    if let Err(error) = AgentHookStore::set_enabled(edited.restore_agent_sessions) {
      return self.fail_settings(format!("已应用，但 Agent hooks 门控失败：{error:#}"), cx);
    }
    // 已结束会话留下的记录由目录清理收口；worker 删自己的文件与这里并发
    // 删除同一命名空间是安全的（删不到按成功处理）
    if !edited.restore_scrollback
      && let Err(message) = self.clear_scrollback_files()
    {
      return self.fail_settings(format!("已应用，但{message}"), cx);
    }
    if !edited.restore_agent_sessions
      && let Err(message) = self.clear_agent_records()
    {
      return self.fail_settings(format!("已应用，但{message}"), cx);
    }

    // 应用后保持模态打开：用户可以继续改；基线推进到刚应用的这一份，
    // 「应用」随之失去高亮。关闭仍走「取消」/Esc。
    form.update(cx, |form, cx| form.mark_applied(edited, cx));
  }

  /// 把主题应用到全局状态与所有活动会话。点击下拉项切换走这一条路。
  fn apply_theme(&mut self, name: &str, cx: &mut Context<Self>) {
    let Some(theme) = zhimaterm_ui::theme::builtin(name) else {
      return;
    };
    let theme = Arc::new(theme.clone());
    zhimaterm_ui::theme::set_theme(theme.clone(), cx);
    let scheme = Arc::new(theme.scheme);
    for view in self.views() {
      view.update(cx, |view, _| view.apply_theme(scheme.clone()));
    }
    cx.notify();
  }

  /// 选定主题：立即应用并落盘；下拉保持展开——连续点几项比对观感是主要
  /// 用法，收起只由点击下拉之外触发。与字体设置同一口径：落盘失败不回滚
  /// 界面，只把后果讲清楚（重启后会回到上次保存的主题）。
  pub(super) fn pick_theme(&mut self, name: &'static str, cx: &mut Context<Self>) {
    self.apply_theme(name, cx);
    // 冻结与落盘在 Store 域内裁决；前缀是本动作的语境（主题已经切上了）
    if let Err(message) = self.settings.set_theme(name) {
      self.settings_error = Some(format!("主题已切换，但{message}"));
    }
    cx.notify();
  }

  /// 表单 → 落盘：决策与执行都在连接表单领域（保存计划，GLOSSARY），这里
  /// 只剩编排——取编辑中的旧条目、折算计划、执行（ADR-018：钥匙串先动，
  /// 成功才落盘）、错误透传回表单错误面。返回是否成功；调用方据此决定后续
  /// （回列表 / 连接）是否继续。保存失败就不往下走：静默跳过会让人以为已经
  /// 存好了，下次找不到才发现。
  fn persist_form(&mut self, cx: &mut Context<Self>) -> bool {
    let Some(form) = self.connect_form(cx) else {
      return false;
    };
    // 旧条目按编辑 id 取（ADR-018 修订）：新建保存后表单已转入编辑态，
    // 再存沿用同一 id；下标在保存前后不可靠
    let previous = form
      .read(cx)
      .editing_id()
      .and_then(|id| self.saved.read(cx).items().iter().find(|item| item.id == id).cloned());
    let Some(plan) = form.update(cx, |form, cx| form.save(cx, previous.as_ref())) else {
      // 校验失败不切页（ADR-073）：错误落在字段/底栏，tab 红点提示；
      // 焦点仍在用户当前页，Enter/Esc 照常到达应用根。
      return false;
    };
    let outcome = self.saved.update(cx, |sources, _| {
      // 冻结时闭包不执行（含钥匙串）；ADR-018 的「钥匙串先动、成功才
      // 落盘」顺序由闭包自持。冻结文案由域给底稿，动作语境（「再保存」）
      // 在这里拼——手动验收记录就是这个措辞
      sources
        .with_store(|store| plan.run_keychain().and_then(|()| plan.apply_to_store(store)))
        .map_err(|error| match error {
          StoreWriteError::Frozen => connect::FormError::global(format!("{}再保存", SavedSources::frozen_message())),
          StoreWriteError::Rejected(error) => error,
        })
    });
    match outcome {
      Ok(()) => true,
      Err(error) => {
        self.fail_form(error, cx);
        false
      }
    }
  }

  /// 编辑视图「保存」：落盘成功后关编辑模态回列表（ADR-048 修订——编辑是
  /// 浮层栈上的独立条目，回列表 = 退一层）。
  fn save_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    if self.persist_form(cx) {
      self.overlay_close_top(window, cx);
    }
  }

  /// 列表里第 index 条已保存的连接（读不出列表或越界为 None）。
  fn saved_at(&self, index: usize, cx: &App) -> Option<connections::SavedConnection> {
    self.saved.read(cx).items().get(index).cloned()
  }

  /// 行上「连接」：直接连（ADR-048）。钥匙串只在密码是唯一认证信息、而这条
  /// 记住了密码时才读（ADR-018 修订：连接确需密码才取，按条目 id）；仍拿不到
  /// 就叠一个密码输入框要一次——不把人带进编辑表单。agent/私钥条目不碰钥匙串。
  fn connect_saved(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
    let Some(saved) = self.saved_at(index, cx) else {
      return;
    };
    let needs_password = saved.credentials.password_only();
    let password = (needs_password && saved.remember_password)
      .then(|| zhimaterm_connections::keychain::load(&saved.id).ok().flatten())
      .flatten();
    if needs_password && password.is_none() {
      self.prompt_password_and_connect(index, saved, window, cx);
      return;
    }
    self.connect_to_saved(index, saved, password, window, cx);
  }

  /// 已保存的条目 → 会话，关弹窗。目标素材不够（如无认证信息且未输入密码）
  /// 时退到编辑视图并在表单底部说明：那里才有认证字段；跳板密码现在由会话内
  /// 询问，不再退编辑（ADR-073）。
  fn connect_to_saved(
    &mut self,
    index: usize,
    saved: connections::SavedConnection,
    password: Option<String>,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    match connect::target_of_saved(&saved, password) {
      Ok(target) => {
        self.open_session_with(SessionTarget::Ssh(target), window, cx);
        self.overlay_close_top(window, cx);
      }
      Err(message) => {
        // 素材缺口退到编辑模态补（口令的输入口在那里）：开模态后错误落表单底部
        self.edit_saved(index, window, cx);
        self.fail_form(message, cx);
      }
    }
  }

  /// 仅密码且没记住的条目：叠一个密码输入框（Dialog 物种，盖在列表上），确认
  /// 后带密码连接。密码只随会话配置交出去一次，不落盘。
  fn prompt_password_and_connect(
    &mut self,
    index: usize,
    saved: connections::SavedConnection,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    let dialog = Dialog::secret(
      "输入密码",
      format!(
        "{} 只有密码这一种认证方式；输入的密码只用于本次连接，不保存。",
        saved.target_label()
      ),
      "密码",
      font::terminal_font(&self.font.family),
      cx,
    )
    .confirm_label("连接");
    let on_answer: dialog::OnAnswer = Rc::new(move |answer, window, cx| {
      if let DialogAnswer::ConfirmedWithInput(password) = answer {
        let saved = saved.clone();
        trace::event!("dialog_answer", kind = "password");
        update_app(window, cx, |app, window, cx| {
          app.connect_to_saved(index, saved, Some(password), window, cx)
        });
      }
    });
    self.overlay_open(dialog::modal(dialog, on_answer), window, cx);
    // 单字段口令弹窗直接聚焦输入框（ADR-043 §4：输入就是目的）
    if let Some(input) = self.modal_focus_ring(cx).and_then(|ring| ring.into_iter().next()) {
      window.focus(&input, cx);
    }
  }

  /// 行主体点击：载入这条连接并叠开编辑模态，焦点落主机框（ADR-048 修订）。
  fn edit_saved(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
    let Some(saved) = self.saved_at(index, cx) else {
      return;
    };
    self.open_connect_edit(Some(saved), window, cx);
  }

  /// 列表底栏「新建连接」：空白表单叠开编辑模态，焦点落主机框。
  fn new_connect_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    self.open_connect_edit(None, window, cx);
  }

  /// 编辑模态动作区「删除」：危险确认后忘掉这条编辑中的连接（ADR-048 修订，
  /// 删除收进编辑模态）。按编辑 id 定位条目——列表刷新前后下标不可靠。
  fn forget_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let Some(id) = self
      .connect_form(cx)
      .and_then(|form| form.read(cx).editing_id().map(str::to_owned))
    else {
      return;
    };
    let Some(entry) = self.saved.read(cx).items().iter().find(|item| item.id == id).cloned() else {
      return;
    };
    let Some(index) = self.saved.read(cx).items().iter().position(|item| item.id == id) else {
      return;
    };
    let dialog = Dialog::confirm(
      "忘掉 SSH 连接",
      format!(
        "忘掉 {} 将从列表移除这条连接；记住的密码也会从系统钥匙串删除。",
        entry.target_label()
      ),
    )
    .danger(true)
    .confirm_label("忘掉");
    let on_answer: dialog::OnAnswer = Rc::new(move |answer, window, cx| {
      if answer == DialogAnswer::Confirmed {
        // 确认对话框应答前已自行出栈（DialogModal::handling 先关层再回调），
        // 这里先收掉栈顶的编辑模态，再删条目——列表模态在下面立刻见到刷新
        trace::event!("dialog_answer", kind = "forget");
        update_app(window, cx, |app, window, cx| {
          app.overlay_close_top(window, cx);
          app.forget_saved(index, cx);
        });
      }
    });
    self.overlay_open(dialog::modal(dialog, on_answer), window, cx);
    // 危险确认默认聚焦确认按钮所在的作用域（ADR-043），不额外挪焦点
  }

  /// 忘掉一条保存的连接。能存就得能删，否则写错的条目会一直留在列表里。
  /// 记住过密码的条目联动删除钥匙串条目（ADR-018）：删不掉要提示，让用户能手动清理。
  fn forget_saved(&mut self, index: usize, cx: &mut Context<Self>) {
    let forgotten = self.saved.read(cx).items().get(index).cloned();
    // 冻结时拒绝删除（连接模态顶部亮原因）：主删除没发生，联动删钥匙串
    // 也不执行——否则条目还在文件里，钥匙串先没了
    let removed = self.saved.update(cx, |sources, _| match sources.remove(index) {
      Ok(()) => true,
      Err(error) => {
        sources.set_error(error);
        false
      }
    });
    if !removed {
      cx.notify();
      return;
    }
    if let Some(entry) = forgotten
      && entry.remember_password
      && let Err(error) = zhimaterm_connections::keychain::delete(&entry.id)
    {
      self
        .saved
        .update(cx, |sources, _| sources.set_error(format!("{error:#}")));
    }
    cx.notify();
  }

  /// 表单错误交给表单显示（字段级贴标签旁、全局落底栏），不弹窗，也不切页
  /// （ADR-073：留在用户当前页，出错页由 tab 红点提示）。
  fn fail_form(&mut self, error: connect::FormError, cx: &mut Context<Self>) {
    if let Some(form) = self.connect_form(cx) {
      form.update(cx, |form, cx| form.fail(error, cx));
    }
    cx.notify();
  }

  // 重命名会话的输入对话框（ADR-047，通用 Dialog 的 prompt 形态）：预填当前
  /// 起过的名字（没起过为空），占位显示自动标题——留空确认就回到它。单字段
  /// 名称弹窗直接聚焦输入框（ADR-043 §4 的既有口径：输入就是目的）。
  pub(super) fn open_rename_dialog(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
    let Some(tab) = self.tabs.get(index) else {
      return;
    };
    let placeholder = tab.auto_label(cx);
    let current = tab.name.clone().unwrap_or_default();
    let dialog = Dialog::prompt(
      "重命名会话",
      "名字只显示在侧栏这一行，盖过前台程序标题与工作目录标题；留空恢复自动标题。",
      &placeholder,
      font::terminal_font(&self.font.family),
      cx,
    )
    .confirm_label("重命名")
    .initial_input(&current, cx);
    let on_answer: dialog::OnAnswer = Rc::new(move |answer, window, cx| {
      if let DialogAnswer::ConfirmedWithInput(text) = answer {
        trace::event!("dialog_answer", kind = "rename");
        update_app(window, cx, |app, _, cx| app.rename_session(index, &text, cx));
      }
    });
    self.overlay_open(dialog::modal(dialog, on_answer), window, cx);
    if let Some(input) = self.modal_focus_ring(cx).and_then(|ring| ring.into_iter().next()) {
      window.focus(&input, cx);
    }
  }
}

/// 焦点环的下一站下标（ADR-043）。环的顺序：作用域根在下标 0，各输入框按
/// 视觉顺序排在后面，走到末尾回到作用域根——输入框因此可以没有焦点。
///
/// `current` 不在环里时（刚打开模态、焦点还没进环）：正向落到第一个输入框，
/// 反向落到最后一个输入框。
fn next_focus_index<T: PartialEq>(cycle: &[T], current: Option<&T>, backward: bool) -> usize {
  if cycle.len() <= 1 {
    return 0;
  }
  match current.and_then(|item| cycle.iter().position(|entry| entry == item)) {
    Some(index) => {
      if backward {
        (index + cycle.len() - 1) % cycle.len()
      } else {
        (index + 1) % cycle.len()
      }
    }
    None => {
      if backward {
        cycle.len() - 1
      } else {
        1
      }
    }
  }
}
/// 把需要窗口的应用方法包成模态回调。模态渲染层只拿 `Rc<dyn Fn>`、不接触
/// 应用实体——这是模态渲染下沉后依赖保持单向的关键。listener 输出带事件参数，
/// 模态动作不需要它，这里统一剥掉。
pub(super) fn modal_action(
  cx: &Context<ZhimaTermApp>,
  action: impl Fn(&mut ZhimaTermApp, &mut Window, &mut Context<ZhimaTermApp>) + 'static,
) -> WindowAction {
  let listener = cx.listener(move |this, _: &(), window, cx| action(this, window, cx));
  Rc::new(move |window, cx| listener(&(), window, cx))
}

/// 带工具参数的模态动作：逐工具安装/卸载按钮共用同一条回壳路径。
pub(super) fn tool_modal_action(
  cx: &Context<ZhimaTermApp>,
  action: impl Fn(&mut ZhimaTermApp, AgentHookTool, &mut Window, &mut Context<ZhimaTermApp>) + 'static,
) -> ToolWindowAction {
  let listener = cx.listener(move |this, tool: &AgentHookTool, window, cx| action(this, *tool, window, cx));
  Rc::new(move |tool, window, cx| listener(&tool, window, cx))
}

/// 转发表单落点的外壳实现（ADR-007 修订六）：把会话视图实体适配成 ssh 域
/// 定义的 [`zhimaterm_connections::forward_form::ForwardTarget`] 能力。视图类型只出现在
/// 外壳，域不反向依赖 `views`。
pub(super) struct ViewForwardTarget {
  pub(super) view: Entity<TerminalView>,
}

impl zhimaterm_connections::forward_form::ForwardTarget for ViewForwardTarget {
  fn rules(&self, cx: &App) -> Vec<zhimaterm_session::ForwardRule> {
    self.view.read(cx).forwards().to_vec()
  }

  fn add(&self, rule: zhimaterm_session::ForwardRule, cx: &mut App) {
    self.view.update(cx, |view, cx| view.add_forward(rule, cx));
  }

  fn save_identity(&self, cx: &App) -> Option<(String, u16, String)> {
    let view = self.view.read(cx);
    if !view.forward_save_enabled() {
      return None;
    }
    view
      .ssh_identity()
      .map(|(host, port, user)| (host.to_owned(), port, user.to_owned()))
  }
}

/// 转发表单的交互装配（ADR-038）：渲染层只发语义动作。
fn forward_modal_actions(cx: &Context<ZhimaTermApp>) -> zhimaterm_connections::forward_form::Actions {
  let app = cx.entity();
  zhimaterm_connections::forward_form::Actions {
    apply: modal_action(cx, |this, window, cx| this.apply_forward(window, cx)),
    // 取消/关闭要还焦点：焦点是窗口资源，还焦点得拿得到窗口
    cancel: modal_action(cx, |this, window, cx| this.overlay_close_top(window, cx)),
    select_kind: {
      let app = app.clone();
      Rc::new(move |option, cx| {
        app.update(cx, |this, cx| {
          this.mutate_forward_form(cx, |form| form.select_kind(option));
        });
      })
    },
    toggle_bind: {
      let app = app.clone();
      Rc::new(move |cx| {
        app.update(cx, |this, cx| {
          this.mutate_forward_form(cx, |form| form.toggle_bind());
        });
      })
    },
  }
}

/// 设置模态的交互装配：渲染层触发的每个动作都回到这里定义的应用方法。
fn settings_modal_actions(cx: &Context<ZhimaTermApp>) -> ModalActions {
  ModalActions {
    apply: modal_action(cx, |this, window, cx| this.apply_settings(window, cx)),
    open_file: modal_action(cx, |this, window, cx| this.open_settings_file(window, cx)),
    open_scrollback_dir: modal_action(cx, |this, window, cx| this.open_scrollback_dir(window, cx)),
    open_diag_dir: modal_action(cx, |this, window, cx| this.open_diag_dir(window, cx)),
    install_agent_hooks: modal_action(cx, |this, window, cx| this.install_agent_hooks(window, cx)),
    uninstall_agent_hooks: modal_action(cx, |this, window, cx| this.uninstall_agent_hooks(window, cx)),
    install_agent_hook: tool_modal_action(cx, |this, tool, window, cx| this.install_agent_hook(tool, window, cx)),
    uninstall_agent_hook: tool_modal_action(cx, |this, tool, window, cx| this.uninstall_agent_hook(tool, window, cx)),
    cancel: modal_action(cx, |this, window, cx| this.overlay_close_top(window, cx)),
  }
}

/// 连接模态的交互装配：渲染层触发的每个动作都回到这里定义的应用方法。
/// 逐控件的开关与转发草稿编辑各走一个枚举分发回调（ADR-026），不再逐个装配。
fn connect_modal_actions(cx: &Context<ZhimaTermApp>) -> connect::ModalActions {
  // 对列表某一条的动作：下标经 listener 的事件位传入
  let saved_action = |action: fn(&mut ZhimaTermApp, usize, &mut Window, &mut Context<ZhimaTermApp>)| {
    let listener = cx.listener(move |this, index: &usize, window, cx| {
      action(this, *index, window, cx);
    });
    let action: connect::SavedAction = Rc::new(move |index, window, cx| listener(&index, window, cx));
    action
  };
  connect::ModalActions {
    connect_saved: saved_action(ZhimaTermApp::connect_saved),
    edit_saved: saved_action(ZhimaTermApp::edit_saved),
    new_entry: modal_action(cx, |this, window, cx| this.new_connect_entry(window, cx)),
    close: modal_action(cx, |this, window, cx| this.overlay_close_top(window, cx)),
  }
}

/// 连接编辑模态的交互装配：保存/返回/私钥选择/删除都归这一层（ADR-048 修订
/// ——编辑模态与列表模态各自持有自己的动作集）。
fn connect_edit_actions(cx: &Context<ZhimaTermApp>) -> connect::EditActions {
  connect::EditActions {
    save: modal_action(cx, |this, window, cx| this.save_connection(window, cx)),
    back: modal_action(cx, |this, window, cx| this.overlay_close_top(window, cx)),
    pick_key_file: modal_action(cx, |this, window, cx| this.pick_key_file(window, cx)),
    forget: modal_action(cx, |this, window, cx| this.forget_editing(window, cx)),
  }
}

/// 主题选择器的交互装配：渲染层的三个语义动作回到这里（ADR-027）。
/// 切换的编排（生效、扇出到会话、落盘）在 `pick_theme`，状态机在
/// `views::theme_picker::ThemePicker`。
pub(super) fn theme_picker_actions(cx: &Context<ZhimaTermApp>) -> theme_picker::PickerActions {
  let app = cx.entity();
  // 字母序不变；当前主题只作为打开时的键盘高亮与居中目标。
  let current = zhimaterm_ui::theme::current(cx).name;
  let current_index = zhimaterm_ui::theme::builtin_names_sorted()
    .iter()
    .position(|name| *name == current);
  theme_picker::PickerActions {
    toggle: {
      let app = app.clone();
      Rc::new(move |window, cx| {
        let open = app.update(cx, |this, cx| {
          let open = this.theme_picker.toggle(current_index);
          cx.notify();
          open
        });
        if open {
          center_theme_picker(app.clone(), window, 3);
        }
      })
    },
    pick: {
      let app = app.clone();
      Rc::new(move |name, cx| app.update(cx, |this, cx| this.pick_theme(name, cx)))
    },
    close: {
      let app = app.clone();
      Rc::new(move |cx| {
        app.update(cx, |this, cx| {
          this.theme_picker.close();
          cx.notify();
        })
      })
    },
  }
}

/// 打开主题浮层后把当前项滚到中部：item bounds 要等布局，首帧拿不到就
/// 在下一帧重试，最多 3 帧；居中后 notify 一次把偏移画出来。
fn center_theme_picker(app: Entity<ZhimaTermApp>, window: &mut Window, attempts: u8) {
  if attempts == 0 {
    return;
  }
  window.on_next_frame(move |window, cx| {
    let applied = app.update(cx, |this, _| this.theme_picker.reveal_highlight());
    if applied {
      app.update(cx, |_, cx| cx.notify());
    } else {
      center_theme_picker(app.clone(), window, attempts - 1);
    }
  });
}

/// 运行中规则 → 保存连接的形态（ADR-038 回写）。
fn saved_forward_of(rule: &zhimaterm_session::ForwardRule) -> connections::SavedForward {
  use zhimaterm_session::ForwardFlow;
  match &rule.flow {
    ForwardFlow::Local {
      bind_addr,
      bind_port,
      target_host,
      target_port,
    } => connections::SavedForward::Local {
      bind_addr: bind_addr.clone(),
      bind_port: *bind_port,
      target_host: target_host.clone(),
      target_port: *target_port,
    },
    ForwardFlow::Remote {
      remote_port,
      target_host,
      target_port,
    } => connections::SavedForward::Remote {
      remote_port: *remote_port,
      target_host: target_host.clone(),
      target_port: *target_port,
    },
    ForwardFlow::Socks { bind_addr, bind_port } => connections::SavedForward::Socks {
      bind_addr: bind_addr.clone(),
      bind_port: *bind_port,
    },
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn focus_ring_walks_forward_and_wraps_through_the_scope_root() {
    // 环：作用域根 0，输入框 1、2
    let cycle = [0, 1, 2];
    // 从作用域根正向：进第一个输入框
    assert_eq!(next_focus_index(&cycle, Some(&0), false), 1);
    // 输入框之间前进
    assert_eq!(next_focus_index(&cycle, Some(&1), false), 2);
    // 最后一个输入框正向：回到作用域根——输入框因此可以没有焦点
    assert_eq!(next_focus_index(&cycle, Some(&2), false), 0);
  }

  #[test]
  fn focus_ring_walks_backward_and_wraps() {
    let cycle = [0, 1, 2];
    // 从作用域根反向：末尾的输入框
    assert_eq!(next_focus_index(&cycle, Some(&0), true), 2);
    // 第一个输入框反向：回到作用域根
    assert_eq!(next_focus_index(&cycle, Some(&1), true), 0);
    assert_eq!(next_focus_index(&cycle, Some(&2), true), 1);
  }

  #[test]
  fn focus_ring_with_unknown_or_absent_focus_enters_the_inputs() {
    let cycle = [0, 1, 2];
    let outside = 9;
    // 焦点还没进环（刚打开模态）：正向进第一个输入框，反向进最后一个
    assert_eq!(next_focus_index(&cycle, None, false), 1);
    assert_eq!(next_focus_index(&cycle, None, true), 2);
    assert_eq!(next_focus_index(&cycle, Some(&outside), false), 1);
    assert_eq!(next_focus_index(&cycle, Some(&outside), true), 2);
    // 只有作用域根（无输入框的模态）：怎么按都停在根
    let scope_only = [0];
    assert_eq!(next_focus_index(&scope_only, Some(&0), false), 0);
    assert_eq!(next_focus_index(&scope_only, None, true), 0);
  }
}
