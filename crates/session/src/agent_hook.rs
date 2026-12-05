//! Agent hooks 的会话状态通道（ADR-069 修订）。
//!
//! 7577 是程序自报的**主通道**；本模块给没有 7577 的 Agent 提供显式安装的
//! hook 过渡通道。hook 只写 `<config>/agent-hooks/<会话编号>.json`，不直接写
//! `agent-sessions`：worker 仍是 Agent 恢复记录的唯一写者，应用恢复时按
//! `captured_at` 取最新记录。
//!
//! 所有 hook 状态操作（helper 的 set/clear、应用的忽略/清理、总开关）都在
//! 同一把跨进程锁下，避免“旧 SessionEnd 删掉新 SessionStart”和“关闭开关后
//! 又在清理之后写回”。这里只做纯数据、环境门控与私有文件读写；hook 配置的
//! 安装/卸载在 [`crate::agent_hook_install`]（由设置页显式触发）。

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{self, AgentSessionRecord};
use crate::record_file;

pub const AGENT_HOOK_VERSION: u32 = 1;
const LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(10);

/// 支持 hook 的 Agent。与 `agent::simple_resume_command` 的白名单同名。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentHookTool {
  Claude,
  Codex,
  Grok,
  Opencode,
}

impl AgentHookTool {
  pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Grok, Self::Opencode];

  pub fn id(self) -> &'static str {
    match self {
      Self::Claude => "claude",
      Self::Codex => "codex",
      Self::Grok => "grok",
      Self::Opencode => "opencode",
    }
  }

  pub fn label(self) -> &'static str {
    match self {
      Self::Claude => "Claude Code",
      Self::Codex => "Codex",
      Self::Grok => "Grok",
      Self::Opencode => "OpenCode",
    }
  }

  pub fn parse(value: &str) -> Option<Self> {
    match value {
      "claude" => Some(Self::Claude),
      "codex" => Some(Self::Codex),
      "grok" => Some(Self::Grok),
      "opencode" => Some(Self::Opencode),
      _ => None,
    }
  }
}

/// 从 hook 输入解析出的操作。Set 才需要可恢复的 cwd；Clear 只说明“这个
/// session 结束了”，项目目录此时可能已经不存在，不能拿 cwd 阻塞清理。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentHookEvent {
  Set {
    tool: AgentHookTool,
    session_id: String,
    cwd: PathBuf,
  },
  Clear {
    tool: AgentHookTool,
    session_id: String,
  },
}

impl AgentHookEvent {
  pub fn tool(&self) -> AgentHookTool {
    match self {
      Self::Set { tool, .. } | Self::Clear { tool, .. } => *tool,
    }
  }

  pub fn session_id(&self) -> &str {
    match self {
      Self::Set { session_id, .. } | Self::Clear { session_id, .. } => session_id,
    }
  }
}

/// 落盘的最新状态。只有 Set 会落盘；Clear 是操作，不写成文件。旧文件里的
/// `action` 字段会被 serde 忽略，Set 的 `cwd` 一直存在，因此格式兼容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookState {
  pub version: u32,
  pub tool: AgentHookTool,
  pub session_id: String,
  pub cwd: PathBuf,
  pub captured_at: u64,
}

impl AgentHookState {
  pub fn record(&self) -> AgentSessionRecord {
    AgentSessionRecord::new(
      self.tool.id(),
      Some(self.session_id.clone()),
      self.cwd.clone(),
      vec![],
      self.captured_at,
      0,
    )
  }

  pub fn load_from(path: &Path) -> Result<Option<Self>> {
    let Some(state) = record_file::load_json::<Self>(path, "Agent hook 状态")? else {
      return Ok(None);
    };
    if state.version > AGENT_HOOK_VERSION {
      anyhow::bail!(
        "Agent hook 状态版本 {} 高于当前支持的 {}：{}",
        state.version,
        AGENT_HOOK_VERSION,
        path.display()
      );
    }
    Ok(Some(state))
  }

  pub(crate) fn write_to(&self, path: &Path) -> Result<()> {
    record_file::write_private_json(path, self, "Agent hook 状态")
  }
}

/// hook 状态的唯一写入/清理入口。所有跨进程操作共享一个锁文件；hook 事件
/// 频率低，全局串行比按格锁更容易保证 gate 与状态清理的原子边界。
pub struct AgentHookStore;

impl AgentHookStore {
  /// helper 入口：锁内检查总开关后执行 set/clear。
  pub fn apply(path: &Path, event: AgentHookEvent) -> Result<()> {
    let _lock = lock_for(path)?;
    if !enabled_locked()? {
      return Ok(());
    }
    match event {
      AgentHookEvent::Set { tool, session_id, cwd } => {
        let state = AgentHookState {
          version: AGENT_HOOK_VERSION,
          tool,
          session_id,
          cwd,
          captured_at: unix_now(),
        };
        state.write_to(path)
      }
      AgentHookEvent::Clear { tool, session_id } => {
        remove_if_unlocked(path, tool, &session_id)?;
        Ok(())
      }
    }
  }

  /// 用户“忽略”只删仍属于该 session 的状态；文件已被新会话覆盖时保留。
  pub fn remove_if(path: &Path, tool: AgentHookTool, session_id: &str) -> Result<bool> {
    let _lock = lock_for(path)?;
    remove_if_unlocked(path, tool, session_id)
  }

  /// 7577 已经给出不晚于 `captured_at` 的当前会话时，锁内删掉过期 hook
  /// 兜底；期间若 hook 更新到更晚，保留。
  pub fn remove_older_than(path: &Path, captured_at: u64) -> Result<bool> {
    let _lock = lock_for(path)?;
    let Some(current) = AgentHookState::load_from(path)? else {
      return Ok(false);
    };
    if current.captured_at <= captured_at {
      record_file::remove_file(path, "Agent hook 状态")?;
      Ok(true)
    } else {
      Ok(false)
    }
  }

  /// 清空全部 hook 状态；`enabled` 与锁文件不受影响。
  pub fn clear_all() -> Result<usize> {
    let dir = zhimaterm_base::config_paths::agent_hooks_dir()?;
    let _lock = lock_in(&dir)?;
    clear_numbered_locked()
  }

  /// 只清某个工具留下的 hook 状态（卸载单个工具时用）。
  pub fn clear_tool(tool: AgentHookTool) -> Result<usize> {
    let dir = zhimaterm_base::config_paths::agent_hooks_dir()?;
    let _lock = lock_in(&dir)?;
    let entries = match std::fs::read_dir(&dir) {
      Ok(entries) => entries,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
      Err(error) => return Err(error).with_context(|| format!("读取 Agent hook 目录失败：{}", dir.display())),
    };
    let mut removed = 0;
    for entry in entries {
      let entry = entry?;
      let name = entry.file_name();
      let Some(name) = name.to_str() else {
        continue;
      };
      if record_number_of(name).is_none() {
        continue;
      }
      // `.tmp` 孤儿或损坏文件不阻断单工具清理；全量清理会直接收走它们。
      let Ok(Some(state)) = AgentHookState::load_from(&entry.path()) else {
        continue;
      };
      if state.tool == tool {
        record_file::remove_file(&entry.path(), "Agent hook 状态")?;
        removed += 1;
      }
    }
    Ok(removed)
  }

  /// 总开关：设置关闭时 helper 直接退出。与状态清理共用锁，保证关闭后
  /// 已在途的 helper 不能把文件写回来。
  pub fn set_enabled(enabled: bool) -> Result<()> {
    let dir = zhimaterm_base::config_paths::agent_hooks_dir()?;
    let _lock = lock_in(&dir)?;
    let path = enabled_file()?;
    if enabled {
      zhimaterm_base::config_paths::write_atomic(&path, b"1")?;
    } else {
      match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("关闭 Agent hooks 失败：{}", path.display())),
      }
    }
    Ok(())
  }
}

fn remove_if_unlocked(path: &Path, tool: AgentHookTool, session_id: &str) -> Result<bool> {
  let Some(current) = AgentHookState::load_from(path)? else {
    return Ok(false);
  };
  if current.tool == tool && current.session_id == session_id {
    record_file::remove_file(path, "Agent hook 状态")?;
    Ok(true)
  } else {
    Ok(false)
  }
}

fn clear_numbered_locked() -> Result<usize> {
  let dir = zhimaterm_base::config_paths::agent_hooks_dir()?;
  let entries = match std::fs::read_dir(&dir) {
    Ok(entries) => entries,
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
    Err(error) => return Err(error).with_context(|| format!("读取 Agent hook 目录失败：{}", dir.display())),
  };
  let mut removed = 0;
  for entry in entries {
    let entry = entry?;
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
      continue;
    };
    if record_number_of(name).is_none() {
      continue;
    }
    match std::fs::remove_file(entry.path()) {
      Ok(()) => removed += 1,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
      Err(error) => return Err(error).with_context(|| format!("删除 Agent hook 状态失败：{}", entry.path().display())),
    }
  }
  Ok(removed)
}

fn lock_for(path: &Path) -> Result<File> {
  let dir = path.parent().context("Agent hook 状态文件没有父目录")?;
  lock_in(dir)
}

fn lock_in(dir: &Path) -> Result<File> {
  std::fs::create_dir_all(dir).with_context(|| format!("创建 Agent hook 目录失败：{}", dir.display()))?;
  let path = dir.join(".lock");
  let file = OpenOptions::new()
    .create(true)
    .truncate(false)
    .read(true)
    .write(true)
    .open(&path)
    .with_context(|| format!("打开 Agent hook 锁失败：{}", path.display()))?;
  let deadline = Instant::now() + LOCK_TIMEOUT;
  loop {
    match file.try_lock_exclusive() {
      Ok(()) => return Ok(file),
      Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
        std::thread::sleep(LOCK_RETRY);
      }
      Err(error) => {
        return Err(error).with_context(|| format!("等待 Agent hook 锁超时或失败：{}", path.display()));
      }
    }
  }
}

fn enabled_locked() -> Result<bool> {
  Ok(enabled_file()?.is_file())
}

fn enabled_file() -> Result<PathBuf> {
  Ok(zhimaterm_base::config_paths::agent_hooks_dir()?.join("enabled"))
}

/// 每格的 hook 状态文件：`<config>/agent-hooks/<number>.json`。
pub fn hook_file(number: usize) -> Result<PathBuf> {
  Ok(zhimaterm_base::config_paths::agent_hooks_dir()?.join(format!("{number}.json")))
}

/// 从文件名解析会话编号；不符合 `<number>.json[.tmp]` 的文件不碰。
pub fn record_number_of(name: &str) -> Option<usize> {
  record_file::number_of(name)
}

/// hook stdin JSON → 事件。事件名决定 set/clear；Set 才校验 cwd。
pub fn event_from_hook_input(tool: AgentHookTool, input: &str) -> Result<AgentHookEvent> {
  let value: Value = serde_json::from_str(input).context("hook 输入不是 JSON")?;
  let event = value
    .get("hook_event_name")
    .or_else(|| value.get("hookEventName"))
    .or_else(|| value.get("event"))
    .and_then(Value::as_str)
    .unwrap_or_default()
    .trim()
    .to_ascii_lowercase();
  let session_id = value
    .get("session_id")
    .or_else(|| value.get("sessionId"))
    .and_then(Value::as_str)
    .unwrap_or_default()
    .trim()
    .to_owned();
  if !agent::valid_session_id(&session_id) {
    anyhow::bail!("hook 没有合法 session id");
  }
  if is_clear_event(&event) {
    return Ok(AgentHookEvent::Clear { tool, session_id });
  }
  let cwd = value
    .get("cwd")
    .or_else(|| value.get("workspaceRoot"))
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|cwd| !cwd.is_empty())
    .map(PathBuf::from)
    .context("hook 的 set 事件没有 cwd")?;
  if !cwd.is_absolute() || !cwd.is_dir() {
    anyhow::bail!("hook 的 cwd 不是存在的绝对目录：{}", cwd.display());
  }
  Ok(AgentHookEvent::Set { tool, session_id, cwd })
}

fn is_clear_event(event: &str) -> bool {
  event.contains("sessionend")
    || event.contains("session_end")
    || event == "session.deleted"
    || event == "session_deleted"
}

/// 在 GUI 初始化前分流内部 CLI；不是内部命令时返回 None。
pub fn maybe_run_cli() -> Option<i32> {
  let args: Vec<String> = std::env::args().skip(1).collect();
  match args.first().map(String::as_str) {
    Some("agent-hook") => Some(run_hook_cli(&args[1..])),
    Some("agent-hooks") => Some(crate::agent_hook_install::run_cli(&args[1..])),
    _ => None,
  }
}

/// hook helper 入口：`zhimaterm agent-hook --tool <tool>`。
///
/// 永远返回 0：hook 失败不能阻断 Agent。stdout 保持空——Claude/Codex 会把
/// hook stdout 当上下文或用户可见输出。
pub fn run_hook_cli(args: &[String]) -> i32 {
  let Some(tool) = args
    .windows(2)
    .find(|pair| pair[0] == "--tool")
    .and_then(|pair| AgentHookTool::parse(&pair[1]))
  else {
    return 0;
  };
  if std::env::var_os("ZHIMATERM_AGENT_HOOKS").is_none() {
    return 0;
  }
  let Some(number) = std::env::var("ZHIMATERM_PANE_ID")
    .ok()
    .and_then(|value| value.parse::<usize>().ok())
    .filter(|number| *number > 0)
  else {
    return 0;
  };
  let Ok(path) = hook_file(number) else {
    return 0;
  };
  let mut input = String::new();
  if std::io::stdin().take(1024 * 1024).read_to_string(&mut input).is_err() {
    return 0;
  }
  let Ok(event) = event_from_hook_input(tool, &input) else {
    log::debug!(target: "zhimaterm_session", "agent_hook.input_ignored tool={}", tool.id());
    return 0;
  };
  if let Err(error) = AgentHookStore::apply(&path, event) {
    log::warn!(target: "zhimaterm_session", "agent_hook.write_failed error={error:#}");
  }
  0
}

fn unix_now() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|duration| duration.as_secs())
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn tool() -> AgentHookTool {
    AgentHookTool::Claude
  }

  fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-agent-hook-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  #[test]
  fn claude_and_codex_hook_payloads_parse() {
    let dir = temp_dir("parse");
    let input = format!(
      r#"{{"session_id":"406ff56a-adf9-4c6b-89a8-1397ca34abf2","cwd":{:?},"hook_event_name":"SessionStart","source":"startup"}}"#,
      dir.to_string_lossy()
    );
    let event = event_from_hook_input(tool(), &input).expect("Claude hook 应解析");
    let AgentHookEvent::Set {
      tool: parsed_tool,
      session_id,
      cwd,
    } = event
    else {
      panic!("SessionStart 应为 Set");
    };
    assert_eq!(parsed_tool, AgentHookTool::Claude);
    assert_eq!(session_id, "406ff56a-adf9-4c6b-89a8-1397ca34abf2");
    assert_eq!(cwd, dir);
    let state = AgentHookState {
      version: AGENT_HOOK_VERSION,
      tool: AgentHookTool::Claude,
      session_id,
      cwd: dir.clone(),
      captured_at: 7,
    };
    assert_eq!(
      state.record().simple_resume_command(),
      Some(vec!["claude", "--resume", "406ff56a-adf9-4c6b-89a8-1397ca34abf2"])
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn grok_session_end_clears_without_a_live_cwd() {
    let input =
      r#"{"hookEventName":"session_end","sessionId":"01a243be-4eac-7bb0-9c9c-8dee9e508b2a","cwd":"C:\\gone"}"#;
    let event = event_from_hook_input(AgentHookTool::Grok, input).expect("Grok clear 应解析");
    assert_eq!(
      event,
      AgentHookEvent::Clear {
        tool: AgentHookTool::Grok,
        session_id: "01a243be-4eac-7bb0-9c9c-8dee9e508b2a".to_owned(),
      }
    );
    let input = r#"{"hookEventName":"session_end","sessionId":"abc"}"#;
    assert!(matches!(
      event_from_hook_input(AgentHookTool::Grok, input).unwrap(),
      AgentHookEvent::Clear { .. }
    ));
  }

  #[test]
  fn invalid_set_input_is_rejected_but_clear_still_works() {
    let input = r#"{"session_id":"a;b","cwd":"/tmp","hook_event_name":"SessionStart"}"#;
    assert!(event_from_hook_input(tool(), input).is_err());
    let input = r#"{"session_id":"abc","cwd":"relative","hook_event_name":"SessionStart"}"#;
    assert!(event_from_hook_input(tool(), input).is_err());
    let input = r#"{"session_id":"abc","cwd":"","hook_event_name":"SessionStart"}"#;
    assert!(event_from_hook_input(tool(), input).is_err());
    let input = r#"{"session_id":"abc","cwd":"relative","hook_event_name":"SessionEnd"}"#;
    assert!(matches!(
      event_from_hook_input(tool(), input).unwrap(),
      AgentHookEvent::Clear { .. }
    ));
  }

  #[test]
  fn clear_only_removes_the_matching_session() {
    let dir = temp_dir("clear");
    let path = dir.join("7.json");
    let state = AgentHookState {
      version: AGENT_HOOK_VERSION,
      tool: AgentHookTool::Claude,
      session_id: "abc".into(),
      cwd: dir.clone(),
      captured_at: 1,
    };
    state.write_to(&path).unwrap();
    assert!(!remove_if_unlocked(&path, AgentHookTool::Claude, "other").unwrap());
    assert!(path.exists(), "不同 session 的 clear 不能删新状态");
    assert!(remove_if_unlocked(&path, AgentHookTool::Claude, "abc").unwrap());
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn state_round_trips_with_typed_tool() {
    let dir = temp_dir("round-trip");
    let path = dir.join("7.json");
    let state = AgentHookState {
      version: AGENT_HOOK_VERSION,
      tool: AgentHookTool::Codex,
      session_id: "abc".into(),
      cwd: dir.clone(),
      captured_at: 1,
    };
    state.write_to(&path).unwrap();
    assert_eq!(AgentHookState::load_from(&path).unwrap(), Some(state));
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn lock_is_exclusive_between_handles() {
    use fs2::FileExt;

    let dir = temp_dir("lock");
    let first = lock_in(&dir).unwrap();
    let second = OpenOptions::new()
      .create(true)
      .truncate(false)
      .read(true)
      .write(true)
      .open(dir.join(".lock"))
      .unwrap();
    assert!(second.try_lock_exclusive().is_err(), "同一时刻只能有一个 hook 写者");
    drop(first);
    second.try_lock_exclusive().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn record_names_round_trip() {
    assert_eq!(record_number_of("12.json"), Some(12));
    assert_eq!(record_number_of("12.json.tmp"), Some(12));
    assert_eq!(record_number_of("notes.json"), None);
    assert_eq!(record_number_of("12.log"), None);
  }
}
