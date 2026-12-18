//! 工作区持久化：快照、恢复、防抖落盘与孤儿回滚/Agent 记录清理。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{App, Context, Window};

use crate::views::panes::PaneTree;
use crate::views::terminal_view::{AgentOffer, AgentOfferSource};
use crate::workspace;
use zhimaterm_session::agent_hook::{AgentHookStore, AgentHookTool};
use zhimaterm_session::{AgentSessionRecord, LocalShell, SessionTarget, session_number_of};

use super::trace;
use super::{MAX_SESSIONS, Tab, ZhimaTermApp};

impl ZhimaTermApp {
  /// 恢复工作区布局（ADR-037）：逐标签重建分屏树并为每个本地格启动**新**会话
  /// （不恢复旧进程、历史或状态；SSH 格不存在于保存文件里）。
  /// 返回是否存在可恢复的标签。
  pub(super) fn restore_workspace(
    &mut self,
    saved: &workspace::Workspace,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) -> bool {
    // 启动恢复是外壳的第一段编排：里面的开格都带着这个祖先
    let _span = trace::span!("restore_workspace", tabs = saved.tabs.len(), created = saved.created);
    let mut restored = 0;
    // 持久化编号接着上次的计数走，新格不会与恢复的格重号
    self.created = saved.created;
    for tab in &saved.tabs {
      if self.tabs.len() >= MAX_SESSIONS {
        break;
      }
      let mut next_pane = 1;
      let spec = tab.root.to_layout(&mut next_pane);
      let Some(tree) = PaneTree::from_spec(&spec) else {
        continue;
      };
      let leaves = tab.root.leaves();
      let panes = tree.panes();
      let mut views = HashMap::new();
      for (leaf, pane) in leaves.into_iter().zip(panes) {
        let number = restored_number(leaf.leaf_number(), self.created);
        self.created = self.created.max(number);
        let target = SessionTarget::Local {
          shell: restored_shell(
            leaf,
            self
              .settings
              .settings()
              .and_then(|store| store.local_shell_or_default()),
            self
              .settings
              .settings()
              .and_then(|store| store.local_workdir_or_default()),
          ),
        };
        // Agent 会话恢复（ADR-069）：记录按会话编号取回；cwd 以 agent
        // 上报的为准（shell 自己的 cwd 不会跟着前台子进程变化）。目录已
        // 不存在时不恢复，也不静默换目录。
        let remembered_agent = remembered_agent(&target, number, self.agent_resume_enabled());
        let (target, remembered_cwd) = restored_target(target, remembered_agent.as_ref(), leaf.leaf_cwd());
        let view = self.new_view(number, target, remembered_agent, cx);
        // worker 上报真实目录之前，先把保存的值记在视图上：恢复过程中
        // 的第一次工作区落盘不能把 cwd 抹成 null（ADR-039）
        view.update(cx, |view, _| {
          view.set_remembered_cwd(remembered_cwd);
        });
        views.insert(pane, view);
      }
      self.tabs.push(Tab {
        id: Tab::next_id(),
        tree,
        views,
        name: tab.name.clone(),
      });
      // 恢复出来的标签可能多格：焦点落在树序第一格，描边随之同步（ADR-064）
      self.sync_pane_focus_ring(self.tabs.len() - 1, cx);
      restored += 1;
    }
    if restored == 0 {
      return false;
    }
    let active = saved.active_tab.min(restored - 1);
    self.activate(active, window, cx);
    true
  }

  // 当前布局与窗口几何的快照（ADR-037）：SSH 格映射为 None，被
  /// `SavedNode::from_layout` 裁掉。
  fn workspace_snapshot(&self, cx: &App) -> workspace::Workspace {
    let tabs = self
      .tabs
      .iter()
      .filter_map(|tab| {
        let spec = tab.tree.structure()?;
        let root = workspace::SavedNode::from_layout(&spec, &mut |pane| {
          tab.views.get(&pane).and_then(|view| view.read(cx).workspace_leaf())
        })?;
        Some(workspace::SavedTab {
          root,
          name: tab.name.clone(),
        })
      })
      .collect();
    workspace::Workspace {
      version: workspace::WORKSPACE_VERSION,
      window: self.last_window,
      tabs,
      active_tab: self.active,
      created: self.created,
    }
  }

  /// 布局变更收口（ADR-037）：重画并在本轮更新末合并写一次工作区。
  /// 改标签列表、分屏树、活动标签、编号、标签名字的变更方法收尾都走这里——
  /// 连环变更（批量关格、恢复逐标签重建）合并成一次写，新的变更方法只有这一个名字可调。
  /// 侧栏右键菜单按标签下标记目标，列表一变它就可能指错行，一并收起。
  pub(super) fn layout_changed(&mut self, cx: &mut Context<Self>) {
    self.sidebar_menu = None;
    cx.notify();
    if self.layout_save_scheduled {
      return;
    }
    self.layout_save_scheduled = true;
    let app = cx.entity().downgrade();
    cx.defer(move |cx| {
      let _ = app.update(cx, |app, cx| {
        app.layout_save_scheduled = false;
        app.persist_workspace(cx);
      });
    });
  }

  /// 写入器：写失败在侧栏亮错误，不打断操作。只被 `layout_changed` 的
  /// 合并写、窗口几何防抖、退出兜底三处调用——布局变更一律走
  /// [`ZhimaTermApp::layout_changed`]，不直接调这里。
  pub(super) fn persist_workspace(&mut self, cx: &App) {
    match self.workspace_snapshot(cx).save() {
      Ok(()) => self.workspace_error = None,
      Err(error) => {
        // 侧栏亮错误之外留一条日志：布局与打开的标签没存上，重启会丢
        log::warn!(target: "zhimaterm_app", "workspace.save_failed error={error:#}");
        self.workspace_error = Some(format!("保存工作区失败：{error:#}"));
      }
    }
  }

  // 清掉没有被任何格引用的回滚文件（ADR-039）：关掉的格不再占磁盘。
  pub(super) fn prune_scrollback_files(&self, cx: &App) {
    let Ok(dir) = zhimaterm_base::config_paths::scrollback_dir() else {
      return;
    };
    // 回滚关闭时目录整个清掉：关闭态下这些文件既不再读也不再写，留着
    // 只会在重新打开开关后被旧内容复活（ADR-039 2026-11-25 修订）。
    // 启动清理是后台动作，失败不阻塞启动（用户主动关开关那条路径会报错）
    if !self.scrollback_enabled() {
      let _ = self.clear_scrollback_files();
      return;
    }
    prune_unreferenced(&dir, &self.referenced_numbers(cx), session_number_of);
  }

  /// 清掉回滚目录里的全部记录（设置关闭「关闭后恢复会话内容」时）：目录
  /// 是专用目录，但只动符合命名契约的文件，别的东西不碰。Err 文案已完整，
  /// 调用方加语境前缀即可。
  pub(super) fn clear_scrollback_files(&self) -> Result<(), String> {
    let dir =
      zhimaterm_base::config_paths::scrollback_dir().map_err(|error| format!("无法定位回滚记录目录：{error:#}"))?;
    remove_numbered_files(&dir, session_number_of).map_err(|error| format!("清理回滚记录目录失败：{error}"))?;
    Ok(())
  }

  /// 仍在任何格上的会话编号：启动清理据此判断哪些编号文件已成孤儿。
  fn referenced_numbers(&self, cx: &App) -> HashSet<usize> {
    self.views().map(|view| view.read(cx).number()).collect()
  }

  // 清掉没有被任何格引用的 Agent 记录（ADR-069）：关掉的格不再占磁盘。
  pub(super) fn prune_agent_records(&self, cx: &App) {
    let Ok(dir) = zhimaterm_base::config_paths::agent_sessions_dir() else {
      return;
    };
    if !self.agent_resume_enabled() {
      let _ = self.clear_agent_records();
      return;
    }
    let referenced = self.referenced_numbers(cx);
    prune_unreferenced(&dir, &referenced, zhimaterm_session::agent::record_number_of);
    if let Ok(hooks) = zhimaterm_base::config_paths::agent_hooks_dir() {
      prune_unreferenced(&hooks, &referenced, zhimaterm_session::agent_hook::record_number_of);
    }
  }

  /// 清掉 Agent 记录目录里的全部记录（设置关闭「重启后恢复 Agent 会话」时）。
  pub(super) fn clear_agent_records(&self) -> Result<(), String> {
    let dir = zhimaterm_base::config_paths::agent_sessions_dir()
      .map_err(|error| format!("无法定位 Agent 会话记录目录：{error:#}"))?;
    remove_numbered_files(&dir, zhimaterm_session::agent::record_number_of)
      .map_err(|error| format!("清理 Agent 会话记录目录失败：{error}"))?;
    self.clear_agent_hook_records(None)
  }

  /// 卸载 hook 或设置关闭时清 hook 状态；`tool` 为 None 表示全部。
  pub(super) fn clear_agent_hook_records(&self, tool: Option<AgentHookTool>) -> Result<(), String> {
    match tool {
      Some(tool) => AgentHookStore::clear_tool(tool),
      None => AgentHookStore::clear_all(),
    }
    .map(|_| ())
    .map_err(|error| format!("清理 Agent hook 状态目录失败：{error:#}"))
  }

  /// 窗口几何防抖写（500ms）：拖拽/缩放期间只记录代际，停下来后写最后一次。
  pub(super) fn schedule_workspace_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    self.bounds_save_generation += 1;
    if self.bounds_save_scheduled {
      return;
    }
    self.bounds_save_scheduled = true;
    let mut observed = self.bounds_save_generation;
    cx.spawn_in(window, async move |app, cx| {
      loop {
        cx.background_executor().timer(Duration::from_millis(500)).await;
        let outcome = app.update_in(cx, |app, _, cx| {
          let changed = app.bounds_save_generation != observed;
          if !changed {
            app.bounds_save_scheduled = false;
            app.persist_workspace(cx);
          }
          (changed, app.bounds_save_generation)
        });
        let Ok((changed, generation)) = outcome else {
          return;
        };
        if !changed {
          return;
        }
        observed = generation;
      }
    })
    .detach();
  }
}

/// 删除目录里符合命名契约的全部编号文件（含原子写的 `.tmp` 孤儿），返回
/// 删掉的个数。命名解析归各持久化自己：`number_of` 是回滚
/// （`session_number_of`）与 Agent 记录（`record_number_of`）各自的入口，
/// 目录里的无关文件不动。目录不存在算成功（还没落过记录）；删除失败返回
/// 第一个错误，不让用户以为目录已经清干净。
fn remove_numbered_files(dir: &std::path::Path, number_of: fn(&str) -> Option<usize>) -> std::io::Result<usize> {
  let entries = match std::fs::read_dir(dir) {
    Ok(entries) => entries,
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
    Err(error) => return Err(error),
  };
  let mut removed = 0;
  let mut first_error = None;
  for entry in entries {
    let entry = match entry {
      Ok(entry) => entry,
      Err(error) => {
        first_error.get_or_insert(error);
        continue;
      }
    };
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
      continue;
    };
    if number_of(name).is_none() {
      continue;
    }
    match std::fs::remove_file(entry.path()) {
      Ok(()) => removed += 1,
      // 并发删除（worker 停写时删了自己的文件）不算失败
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
      Err(error) => {
        first_error.get_or_insert(error);
      }
    }
  }
  match first_error {
    Some(error) => Err(error),
    None => Ok(removed),
  }
}

/// 删除目录里没有被任何格引用的编号文件（含原子写的 `.tmp` 孤儿）。启动
/// 清理是后台动作：读不了目录或单个文件删不掉都不阻塞启动。命名解析的
/// 归属同 [`remove_numbered_files`]：清理方不知道文件与临时文件的起名规则。
fn prune_unreferenced(dir: &std::path::Path, referenced: &HashSet<usize>, number_of: fn(&str) -> Option<usize>) {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return;
  };
  for entry in entries.flatten() {
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
      continue;
    };
    let Some(number) = number_of(name) else {
      continue;
    };
    if !referenced.contains(&number) {
      let _ = std::fs::remove_file(entry.path());
    }
  }
}

/// 按 ADR-069 取回某格的 Agent 会话记录：开关关闭或不是本地宿主格时没有
/// 记录文件可取。
fn remembered_agent(target: &SessionTarget, number: usize, enabled: bool) -> Option<AgentOffer> {
  if !enabled {
    return None;
  }
  let native = super::sessions::agent_record_file_for(target, number)
    .and_then(|path| AgentSessionRecord::load_from(&path).ok().flatten())
    .and_then(restorable_agent)
    .map(|record| AgentOffer {
      record,
      source: AgentOfferSource::Native,
    });
  let hook = super::sessions::agent_hook_file_for(target, number)
    .and_then(|path| {
      zhimaterm_session::agent_hook::AgentHookState::load_from(&path)
        .ok()
        .flatten()
    })
    .map(|state| state.record())
    .and_then(restorable_agent)
    .map(|record| AgentOffer {
      record,
      source: AgentOfferSource::Hook,
    });
  newest_offer(native, hook)
}

/// 7577 与 hook 按 `captured_at` 取新；时间相同才 7577 优先（它有
/// token/MAC/pid 校验）。最新记录即使不能自动恢复也要展示，不能回退到
/// 更旧的可恢复会话，否则会恢复错会话。
fn newest_offer(native: Option<AgentOffer>, hook: Option<AgentOffer>) -> Option<AgentOffer> {
  match (native, hook) {
    (Some(native), Some(hook)) if hook.record.captured_at > native.record.captured_at => Some(hook),
    (native, hook) => native.or(hook),
  }
}

/// 记录可恢复的条件：cwd 仍是存在的绝对目录。目录已删除时不恢复，也不
/// 静默换目录。
fn restorable_agent(record: AgentSessionRecord) -> Option<AgentSessionRecord> {
  (record.cwd.is_absolute() && record.cwd.is_dir()).then_some(record)
}

/// 恢复格的最终目标与「先记下的 cwd」：Agent 记录的 cwd 优先于布局里保存的
/// 上次目录——shell 从它启动，worker 上报真实目录之前工作区落盘也记它。
/// 没有可恢复的 Agent 记录时目标原样不变。
fn restored_target(
  target: SessionTarget,
  agent: Option<&AgentOffer>,
  leaf_cwd: Option<&str>,
) -> (SessionTarget, Option<std::path::PathBuf>) {
  let agent_cwd = agent.map(|offer| offer.record.cwd.clone());
  let target = match (target, agent_cwd.clone()) {
    (SessionTarget::Local { shell }, Some(cwd)) => SessionTarget::Local {
      shell: shell.with_cwd(Some(cwd)),
    },
    (target, _) => target,
  };
  let remembered_cwd = agent_cwd.or_else(|| leaf_cwd.map(std::path::PathBuf::from));
  (target, remembered_cwd)
}

/// 按树序收集保存节点里的叶（与 `SavedNode::to_layout` 的格编号顺序一致）。
/// 恢复叶的编号分配（ADR-037）：v2 文件直取保存值；v1 文件缺编号（0）时按
/// 当前计数分配（回滚文件以编号为键，不能重号）。调用方据此把计数推进到 max。
fn restored_number(saved_number: usize, created: usize) -> usize {
  match saved_number {
    0 => created + 1,
    saved => saved,
  }
}
/// 恢复的格用什么 Shell：WSL 格按原发行版恢复（WSL 只在 Windows 编译，
/// 其余平台回落普通本地 Shell）；普通格的 cwd 优先上次值（ADR-039，目录
/// 已删除时由 PTY 启动失败显式报错，不静默换），否则用设置的默认目录；
/// 程序用设置的默认 Shell（ADR-036），没有则平台默认。普通参数不碰实体，
/// 决策链可无头测试——它是 session × settings × workspace 三域的桥接决策，
/// 归壳层（挪进 workspace 会给它加上层依赖）。
fn restored_shell(node: &workspace::SavedNode, shell_pref: Option<&str>, workdir_pref: Option<&str>) -> LocalShell {
  if let workspace::SavedNode::Wsl { distro, .. } = node {
    #[cfg(windows)]
    {
      return LocalShell::Wsl { distro: distro.clone() };
    }
    #[cfg(not(windows))]
    {
      let _ = distro;
    }
  }
  let cwd = node
    .leaf_cwd()
    .map(std::path::PathBuf::from)
    .or_else(|| workdir_pref.map(std::path::PathBuf::from));
  match shell_pref.map(std::path::PathBuf::from) {
    Some(program) => LocalShell::Program { program, cwd },
    None => LocalShell::Default { cwd },
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// 关闭回滚时清目录：只删符合命名契约的记录（含 `.log.tmp` 孤儿），
  /// 目录里的无关文件不动。
  #[test]
  fn clearing_scrollback_files_keeps_foreign_files() {
    let dir = std::env::temp_dir().join(format!("zhimaterm-clear-scrollback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    for name in ["1.log", "2.log.tmp", "notes.txt"] {
      std::fs::write(dir.join(name), "x").expect("预置文件");
    }
    assert_eq!(
      remove_numbered_files(&dir, session_number_of).expect("清理应成功"),
      2,
      "两条记录文件都删"
    );
    assert!(!dir.join("1.log").exists());
    assert!(!dir.join("2.log.tmp").exists(), "半写完的临时孤儿一并清");
    assert!(dir.join("notes.txt").exists(), "无关文件不动");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 关闭 Agent 恢复时清目录：只删命名契约内的 `<number>.json[.tmp]`，
  /// 目录里的无关文件不动（ADR-069 与回滚清理同纪律）。
  #[test]
  fn clearing_agent_records_keeps_foreign_files() {
    let dir = std::env::temp_dir().join(format!("zhimaterm-clear-agents-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    for name in ["1.json", "2.json.tmp", "notes.txt"] {
      std::fs::write(dir.join(name), "x").expect("预置文件");
    }
    assert_eq!(
      remove_numbered_files(&dir, zhimaterm_session::agent::record_number_of).expect("清理应成功"),
      2,
      "两条记录文件都删"
    );
    assert!(!dir.join("1.json").exists());
    assert!(!dir.join("2.json.tmp").exists(), "半写完的临时孤儿一并清");
    assert!(dir.join("notes.txt").exists(), "无关文件不动");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// v1 文件没有叶编号（serde 默认 0）：按当前计数分配新编号。
  #[test]
  fn v1_files_without_numbers_allocate_from_the_counter() {
    assert_eq!(restored_number(0, 7), 8);
  }

  /// v2 文件的编号原样恢复：回滚文件以编号为键，重启后不能换号。
  #[test]
  fn v2_numbers_restore_directly() {
    assert_eq!(restored_number(12, 12), 12);
  }

  // 恢复的格用什么 Shell（ADR-036/039）：cwd 三级链（上次值 → 设置默认 →
  /// None）、程序用设置默认。WSL 分支在 Windows 上编译，非 Windows 平台
  /// 走回落路径（Windows 实机 unverified）。
  #[test]
  fn restored_shell_prefers_last_cwd_then_settings() {
    use crate::workspace::SavedNode;
    let plain = |cwd: Option<&str>| SavedNode::Local {
      number: 3,
      cwd: cwd.map(str::to_owned),
    };
    // 没有任何偏好：平台默认 Shell、无目录
    assert!(matches!(
      restored_shell(&plain(None), None, None),
      LocalShell::Default { cwd: None }
    ));
    // 上次目录优先于设置默认（目录被删由 PTY 启动显式报错，不静默换）
    assert!(matches!(
        restored_shell(&plain(Some("/last/dir")), None, Some("/pref/dir")),
        LocalShell::Default { ref cwd }
            if cwd.as_deref() == Some(std::path::Path::new("/last/dir"))
    ));
    // 没有上次目录才用设置默认
    assert!(matches!(
        restored_shell(&plain(None), None, Some("/pref/dir")),
        LocalShell::Default { ref cwd }
            if cwd.as_deref() == Some(std::path::Path::new("/pref/dir"))
    ));
    // 设置指定了 Shell：Program 形态
    assert!(matches!(
        restored_shell(&plain(None), Some("/bin/zsh"), None),
        LocalShell::Program { ref program, cwd: None }
            if program == &std::path::PathBuf::from("/bin/zsh")
    ));
  }

  /// WSL 格的恢复决策：Windows 按原发行版，其余平台回落普通本地 Shell
  /// （SavedNode::Wsl 的注释契约）。非 Windows 侧在此验收。
  #[test]
  fn restored_shell_maps_wsl_nodes_per_platform() {
    use crate::workspace::SavedNode;
    let wsl = SavedNode::Wsl {
      distro: "Ubuntu".to_owned(),
      number: 5,
    };
    #[cfg(windows)]
    assert!(matches!(
        restored_shell(&wsl, Some("/bin/zsh"), Some("/pref/dir")),
        LocalShell::Wsl { ref distro } if distro == "Ubuntu"
    ));
    #[cfg(not(windows))]
    assert!(
      matches!(restored_shell(&wsl, None, None), LocalShell::Default { cwd: None }),
      "非 Windows 回落普通本地 Shell，忽略 WSL 记录"
    );
  }

  /// 本次测试进程专属的临时目录（已建好），调用方用完自行删除。
  fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
  }

  /// 启动清理（ADR-039/069）：只删没有任何格引用的编号文件，含原子写留下的
  /// `.tmp` 孤儿；回滚与 Agent 记录各按自己的命名契约解析，互不误删。
  #[test]
  fn pruning_removes_only_unreferenced_numbered_files() {
    let dir = temp_dir("prune");
    for name in ["1.log", "2.log.tmp", "1.json", "3.json.tmp", "notes.txt"] {
      std::fs::write(dir.join(name), "x").expect("预置文件");
    }
    let referenced = HashSet::from([1]);
    prune_unreferenced(&dir, &referenced, session_number_of);
    assert!(dir.join("1.log").exists(), "仍被引用的回滚文件保留");
    assert!(!dir.join("2.log.tmp").exists(), "孤儿连半写完的临时文件一并清");
    assert!(dir.join("1.json").exists(), "回滚清理不碰 Agent 记录");

    prune_unreferenced(&dir, &referenced, zhimaterm_session::agent::record_number_of);
    assert!(dir.join("1.json").exists(), "仍被引用的 Agent 记录保留");
    assert!(!dir.join("3.json.tmp").exists(), "孤儿 Agent 记录一并清");
    assert!(dir.join("notes.txt").exists(), "无关文件不动");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 按编号取 Agent 记录（ADR-069）：只有本地宿主格有记录文件，文件名就是
  /// 会话编号；开关关闭时不取。
  #[test]
  fn agent_records_are_looked_up_only_for_local_host_panes() {
    let local = SessionTarget::Local {
      shell: LocalShell::Default { cwd: None },
    };
    let path = super::super::sessions::agent_record_file_for(&local, 7).expect("本地宿主格有记录文件");
    assert_eq!(path.file_name().and_then(|name| name.to_str()), Some("7.json"));
    assert!(remembered_agent(&local, 7, false).is_none(), "开关关闭时不取记录");

    let ssh = SessionTarget::Ssh(zhimaterm_session::SshTarget {
      host: "tester.example".to_owned(),
      port: 22,
      user: "tester".to_owned(),
      auth: zhimaterm_session::SshAuth::agent_only(),
      forward_agent: false,
      forwards: Vec::new(),
      jump: None,
      credential_id: None,
      behavior: Default::default(),
    });
    assert!(
      super::super::sessions::agent_record_file_for(&ssh, 7).is_none(),
      "SSH 格不建记录"
    );
    #[cfg(windows)]
    {
      let wsl = SessionTarget::Local {
        shell: LocalShell::Wsl {
          distro: "Ubuntu".to_owned(),
        },
      };
      assert!(
        super::super::sessions::agent_record_file_for(&wsl, 7).is_none(),
        "WSL 格不建记录"
      );
    }
  }

  /// 记录里的 cwd 已不是存在的绝对目录时不恢复（ADR-069），也不静默换目录。
  #[test]
  fn agent_records_whose_cwd_is_gone_are_not_restored() {
    let existing = temp_dir("agent-restorable");
    let record = |cwd: std::path::PathBuf| AgentSessionRecord::new("pi", Some("abc".to_owned()), cwd, vec![], 1, 0);
    assert_eq!(
      restorable_agent(record(existing.clone())),
      Some(record(existing.clone()))
    );
    assert_eq!(
      restorable_agent(record(existing.join("removed"))),
      None,
      "目录已删除的记录不恢复"
    );
    let _ = std::fs::remove_dir_all(&existing);
  }

  /// 两个通道都有记录时按 captured_at 取新；时间相同才让 7577 优先，避免
  /// 旧 Pi 记录压掉新 Claude hook。
  #[test]
  fn newest_agent_offer_wins_and_ties_prefer_native() {
    let cwd = temp_dir("agent-newest");
    let offer = |tool: &str, captured_at: u64, source| AgentOffer {
      record: AgentSessionRecord::new(tool, Some("abc".to_owned()), cwd.clone(), vec![], captured_at, 0),
      source,
    };
    let native = offer("pi", 10, AgentOfferSource::Native);
    let hook = offer("claude", 11, AgentOfferSource::Hook);
    assert_eq!(
      newest_offer(Some(native.clone()), Some(hook.clone()))
        .unwrap()
        .record
        .tool,
      "claude"
    );
    assert_eq!(
      newest_offer(Some(native.clone()), Some(offer("claude", 10, AgentOfferSource::Hook)))
        .unwrap()
        .record
        .tool,
      "pi"
    );
    assert_eq!(newest_offer(None, Some(hook)).unwrap().record.tool, "claude");
    assert_eq!(newest_offer(Some(native), None).unwrap().record.tool, "pi");
    let _ = std::fs::remove_dir_all(&cwd);
  }

  /// 恢复时 Agent 记录的 cwd 优先于布局保存的上次目录（ADR-069）：shell 从
  /// 它启动，worker 上报真实目录之前工作区落盘也先记它；没有记录时一切照旧。
  #[test]
  fn restored_target_prefers_the_agent_record_cwd() {
    let agent_cwd = temp_dir("agent-cwd");
    let agent = AgentOffer {
      record: AgentSessionRecord::new("pi", Some("abc".to_owned()), agent_cwd.clone(), vec![], 1, 0),
      source: AgentOfferSource::Native,
    };
    let plain = |cwd: &str| SessionTarget::Local {
      shell: LocalShell::Default {
        cwd: Some(std::path::PathBuf::from(cwd)),
      },
    };

    let (target, remembered) = restored_target(plain("/last/dir"), Some(&agent), Some("/last/dir"));
    assert!(matches!(
      target,
      SessionTarget::Local { shell: LocalShell::Default { ref cwd } } if cwd.as_deref() == Some(agent_cwd.as_path())
    ));
    assert_eq!(remembered.as_deref(), Some(agent_cwd.as_path()));

    let (target, remembered) = restored_target(plain("/last/dir"), None, Some("/last/dir"));
    assert!(matches!(
      target,
      SessionTarget::Local { shell: LocalShell::Default { ref cwd } }
        if cwd.as_deref() == Some(std::path::Path::new("/last/dir"))
    ));
    assert_eq!(remembered.as_deref(), Some(std::path::Path::new("/last/dir")));
    let _ = std::fs::remove_dir_all(&agent_cwd);
  }
}
