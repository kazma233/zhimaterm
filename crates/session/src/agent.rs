//! Agent 会话恢复记录（ADR-069）。
//!
//! 记录按本地格会话编号落盘（`<config>/agent-sessions/<number>.json`），
//! 与回滚文件同构：应用启动时按工作区叶的编号取回，用户确认后才恢复。
//! 这里只做纯数据与私有文件读写，不解析 agent 的会话内容；恢复命令必须
//! 经过 [`AgentSessionRecord::simple_resume_command`] 的白名单折算，worker
//! 不直接用记录里的任意字符串拼 shell 命令。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 记录格式版本。字段只增不减时保持 1；语义不兼容再升版本并在读取侧拒绝。
pub const AGENT_SESSION_VERSION: u32 = 1;

/// 一个前台 agent 会话的最小恢复记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionRecord {
  pub version: u32,
  /// 工具标识：pi / claude / codex / grok / opencode。
  pub tool: String,
  /// 展示与去重用的会话 id；None = 只能按原始 argv 恢复。
  #[serde(default)]
  pub session_id: Option<String>,
  /// agent 上报/当时所在的工作目录；恢复时 shell 也从这里启动。
  pub cwd: PathBuf,
  /// 程序自报的完整恢复命令（OSC 7577 原样）；只用于精确恢复与展示。
  #[serde(default)]
  pub resume_argv: Vec<String>,
  /// 接受报告时的 Unix 秒。
  pub captured_at: u64,
  /// 报告所属进程（仅运行期用于 clear 归属；恢复时不使用）。旧文件没有
  /// 这个字段，按 0 处理。
  #[serde(default)]
  pub pid: u32,
}

impl AgentSessionRecord {
  pub fn new(
    tool: impl Into<String>,
    session_id: Option<String>,
    cwd: PathBuf,
    resume_argv: Vec<String>,
    captured_at: u64,
    pid: u32,
  ) -> Self {
    Self {
      version: AGENT_SESSION_VERSION,
      tool: tool.into(),
      session_id,
      cwd,
      resume_argv,
      captured_at,
      pid,
    }
  }

  /// 可自动恢复的归一化命令：只接受已知工具的基础恢复形式，其余（带
  /// 自定义限制参数、未知工具、可疑 id）返回 None，由 UI 降级为不恢复。
  ///
  /// 这里不是安全边界，但把"记录文件被手改"限制在固定模板内：worker 收到
  /// 恢复命令后仍会重新解析该模板，不拼任意字符串。
  pub fn simple_resume_command(&self) -> Option<Vec<&str>> {
    let (program, flag, id) = match self.tool.as_str() {
      "pi" => ("pi", "--session", self.session_id.as_deref()?),
      "claude" => ("claude", "--resume", self.session_id.as_deref()?),
      "codex" => ("codex", "resume", self.session_id.as_deref()?),
      "grok" => ("grok", "--resume", self.session_id.as_deref()?),
      "opencode" => ("opencode", "--session", self.session_id.as_deref()?),
      _ => return None,
    };
    if !valid_session_id(id) || !super::program_resume::is_absolute_path(&self.cwd) {
      return None;
    }
    // 工具自报的 argv 若带额外参数，说明原会话有工具限制/资源设置；归一化
    // 命令会丢参数，可能放大权限，交给后续的精确恢复 helper，不在 M1 自动执行。
    if !self.resume_argv.is_empty() && !matches_simple_argv(&self.resume_argv, program, flag, id) {
      return None;
    }
    Some(vec![program, flag, id])
  }

  /// 记录展示名：优先 tool，缺失时从 argv[0] 推断。
  pub fn tool_label(&self) -> &str {
    if self.tool.is_empty() { "agent" } else { &self.tool }
  }

  pub fn load_from(path: &Path) -> Result<Option<Self>> {
    let bytes = match std::fs::read(path) {
      Ok(bytes) => bytes,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
      Err(error) => return Err(error).with_context(|| format!("读取 Agent 会话记录失败：{}", path.display())),
    };
    let record: Self = zhimaterm_base::config_paths::parse_json(&bytes)
      .with_context(|| format!("解析 Agent 会话记录失败：{}", path.display()))?;
    if record.version > AGENT_SESSION_VERSION {
      anyhow::bail!(
        "Agent 会话记录版本 {} 高于当前支持的 {}：{}",
        record.version,
        AGENT_SESSION_VERSION,
        path.display()
      );
    }
    Ok(Some(record))
  }

  pub fn write_to(&self, path: &Path) -> Result<()> {
    let json = serde_json::to_vec_pretty(self).context("序列化 Agent 会话记录失败")?;
    zhimaterm_base::config_paths::write_private_atomic(path, &json)
      .with_context(|| format!("保存 Agent 会话记录失败：{}", path.display()))
  }
}

/// 删除记录文件；不存在按成功处理（worker 与应用清理可能并发）。
pub fn remove_at(path: &Path) -> Result<()> {
  match std::fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(error) => Err(error).with_context(|| format!("删除 Agent 会话记录失败：{}", path.display())),
  }
}

/// 记录文件路径：`<config>/agent-sessions/<number>.json`。
pub fn record_file(number: usize) -> Result<PathBuf> {
  Ok(zhimaterm_base::config_paths::agent_sessions_dir()?.join(format!("{number}.json")))
}

/// 从文件名解析会话编号；不符合 `<number>.json[.tmp]` 的文件不碰。
pub fn record_number_of(name: &str) -> Option<usize> {
  let name = name.strip_suffix(".tmp").unwrap_or(name);
  let number = name.strip_suffix(".json")?;
  (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
    .then(|| number.parse().ok())
    .flatten()
}

/// 只接受短、无空白/控制符、无路径分隔符的会话 id；Pi 的 UUID/短前缀、
/// Claude 的 UUID、Codex/Grok 的 UUID、OpenCode 的 `ses_...` 都在这个集合里。
fn valid_session_id(id: &str) -> bool {
  !id.is_empty()
    && id.len() <= 128
    && !id.starts_with('-')
    && id
      .bytes()
      .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// 自报 argv 是否就是基础恢复形式；允许程序名是绝对路径（记录里常见），
/// 也允许 Pi 的 `-s` 别名，但拒绝其他任何参数——额外参数可能限制工具集。
fn matches_simple_argv(argv: &[String], expected_program: &str, flag: &str, id: &str) -> bool {
  if argv.len() != 3 || argv[2] != id {
    return false;
  }
  let program = Path::new(&argv[0])
    .file_stem()
    .and_then(|stem| stem.to_str())
    .unwrap_or(&argv[0]);
  program == expected_program && argv[1] == flag
}

/// 从工具自报 argv 推断工具名与 session id。只处理已知的基础形式；识别
/// 不了时返回 None，记录仍可按原始 argv 展示，但不参与自动恢复。
pub fn infer_tool_and_session(argv: &[String]) -> Option<(String, String)> {
  let program = argv.first().map(|arg| {
    Path::new(arg)
      .file_stem()
      .and_then(|stem| stem.to_str())
      .unwrap_or(arg)
      .to_ascii_lowercase()
  })?;
  let tool = match program.as_str() {
    "pi" => "pi",
    "claude" => "claude",
    "codex" => "codex",
    "grok" => "grok",
    "opencode" => "opencode",
    _ => return None,
  };
  let flag = match tool {
    "pi" | "opencode" => "--session",
    "claude" | "grok" => "--resume",
    "codex" => "resume",
    _ => return None,
  };
  let id = argv
    .iter()
    .position(|arg| arg == flag)
    .and_then(|index| argv.get(index + 1))
    .filter(|id| valid_session_id(id))?;
  Some((tool.to_owned(), id.clone()))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn record(tool: &str, id: &str, argv: Vec<&str>) -> AgentSessionRecord {
    AgentSessionRecord::new(
      tool,
      Some(id.to_owned()),
      PathBuf::from("/tmp/project"),
      argv.into_iter().map(str::to_owned).collect(),
      1,
      0,
    )
  }

  #[test]
  fn simple_pi_resume_is_allowed() {
    let record = record(
      "pi",
      "01a070f8-fcf3-777a-9042-3116581d864d",
      vec!["pi", "--session", "01a070f8-fcf3-777a-9042-3116581d864d"],
    );
    assert_eq!(
      record.simple_resume_command(),
      Some(vec!["pi", "--session", "01a070f8-fcf3-777a-9042-3116581d864d"])
    );
  }

  #[test]
  fn extra_pi_flags_are_not_auto_resumed() {
    let record = record("pi", "s1", vec!["pi", "--session", "s1", "-t", "read"]);
    assert_eq!(record.simple_resume_command(), None);
  }

  #[test]
  fn suspicious_session_ids_are_rejected() {
    for id in ["a;rm -rf /", "--help", ""] {
      let record = record("pi", id, vec!["pi", "--session", id]);
      assert_eq!(record.simple_resume_command(), None, "{id}");
    }
  }

  #[test]
  fn record_round_trips_through_private_file() {
    let dir = std::env::temp_dir().join(format!("zhimaterm-agent-record-roundtrip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("7.json");
    let mut record = record("pi", "abc", vec!["pi", "--session", "abc"]);
    record.pid = 4242;
    record.write_to(&path).expect("写记录应成功");
    assert_eq!(AgentSessionRecord::load_from(&path).unwrap(), Some(record));
    remove_at(&path).expect("删记录应成功");
    assert_eq!(AgentSessionRecord::load_from(&path).unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 记录格式只增不减（ADR-069「旧字段兼容」）：缺 `pid`、`session_id`、
  /// `resume_argv` 的旧文件按默认值读回，不判成损坏。
  #[test]
  fn records_missing_optional_fields_still_load() {
    let dir = std::env::temp_dir().join(format!("zhimaterm-agent-record-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("7.json");
    std::fs::write(
      &path,
      r#"{"version":1,"tool":"pi","cwd":"/tmp/project","captured_at":1}"#,
    )
    .unwrap();

    let record = AgentSessionRecord::load_from(&path)
      .expect("缺可选字段的记录应可读")
      .expect("记录应存在");
    assert_eq!(record.tool, "pi");
    assert_eq!(record.pid, 0, "旧文件没有 pid，按 0 读回");
    assert_eq!(record.session_id, None);
    assert!(record.resume_argv.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn record_file_names_round_trip() {
    assert_eq!(record_number_of("12.json"), Some(12));
    assert_eq!(record_number_of("12.json.tmp"), Some(12));
    assert_eq!(record_number_of("notes.json"), None);
    assert_eq!(record_number_of("12.log"), None);
  }

  #[test]
  fn tool_inference_covers_the_known_basic_forms() {
    assert_eq!(
      infer_tool_and_session(&["/usr/bin/pi".into(), "--session".into(), "abc".into()]),
      Some(("pi".into(), "abc".into()))
    );
    assert_eq!(
      infer_tool_and_session(&["codex".into(), "resume".into(), "abc".into()]),
      Some(("codex".into(), "abc".into()))
    );
    assert_eq!(
      infer_tool_and_session(&["bash".into(), "-lc".into(), "pi".into()]),
      None
    );
  }
}
