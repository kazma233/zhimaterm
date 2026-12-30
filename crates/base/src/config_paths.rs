//! 应用配置目录。主机密钥记录与保存的连接都放在这里。
//!
//! 测试用 `ZHIMATERM_CONFIG_DIR` 指到临时目录，避免碰真实配置。

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

pub fn config_dir() -> Result<PathBuf> {
  if let Some(dir) = std::env::var_os("ZHIMATERM_CONFIG_DIR") {
    return Ok(PathBuf::from(dir));
  }

  let base = home_dir().context("无法确定用户主目录")?;
  #[cfg(target_os = "macos")]
  let dir = PathBuf::from(&base).join("Library/Application Support/Zhimaterm");
  // Windows 逐段 join：整串 "AppData/Roaming/..." join 进去会保留正斜杠，
  // 文件系统层无碍，但路径原样传给 explorer 这类外部程序时解析失败，
  // 静默落到默认文件夹（文档）
  #[cfg(target_os = "windows")]
  let dir = PathBuf::from(&base).join("AppData").join("Roaming").join("Zhimaterm");
  #[cfg(not(any(target_os = "macos", target_os = "windows")))]
  let dir = std::env::var_os("XDG_CONFIG_HOME")
    .map(PathBuf::from)
    .unwrap_or_else(|| PathBuf::from(&base).join(".config"))
    .join("zhimaterm");
  Ok(dir)
}

/// 用户主目录：`HOME`，Windows 上通常未设、回退 `USERPROFILE`。配置目录
/// 定位与 connect 表单的 `~` 展开共用这一来源，避免两处各猜一套。
pub fn home_dir() -> Option<PathBuf> {
  std::env::var_os("HOME")
    .or_else(|| std::env::var_os("USERPROFILE"))
    .map(PathBuf::from)
}

/// 文本开头的 home 前缀按组件边界缩写为 `~`（ADR-053）：侧栏工作目录与本地
/// 进程探针的命令行/可执行路径共用这一种写法。home 是 `/Users/tester` 时，
/// `/Users/tester`、`/Users/tester/owner` 缩写为 `~`、`~/owner`；`/Users/tester2`
/// 不是 home 子路径，原样返回。Windows 路径大小写不敏感且两种分隔符等价，
/// 缩写后保留原文的分隔符形态（`~\owner` 或 `~/owner`）。home 缺失或为根
/// 目录（`/`、`C:\`）时不缩写。
pub fn abbreviate_home_prefix(text: &str, home: Option<&Path>) -> String {
  let Some(home) = home else {
    return text.to_owned();
  };
  if !home
    .components()
    .any(|component| matches!(component, Component::Normal(_)))
  {
    return text.to_owned();
  }
  let home_text = home.to_string_lossy();
  let home_text = home_text.trim_end_matches(std::path::is_separator);
  if home_text.is_empty() {
    return text.to_owned();
  }
  let home_chars = home_text.chars().count();
  let split = match text.char_indices().nth(home_chars) {
    Some((index, _)) => index,
    None if text.chars().count() == home_chars => text.len(),
    None => return text.to_owned(),
  };
  let prefix = &text[..split];
  let prefix_matches = if cfg!(windows) {
    prefix_matches_home(prefix, home_text)
  } else {
    prefix == home_text
  };
  if !prefix_matches {
    return text.to_owned();
  }
  let rest = &text[split..];
  if rest.is_empty() {
    "~".to_owned()
  } else if rest.chars().next().is_some_and(std::path::is_separator) {
    format!("~{rest}")
  } else {
    text.to_owned()
  }
}

/// Windows 路径前缀比较：大小写不敏感，两种分隔符视作同一种（`C:\Users`
/// 与 `c:/users` 是同一目录）。
#[cfg(windows)]
fn prefix_matches_home(prefix: &str, home: &str) -> bool {
  let normalize = |text: &str| {
    text
      .chars()
      .map(|character| {
        if std::path::is_separator(character) {
          '/'
        } else {
          character
        }
      })
      .collect::<String>()
  };
  normalize(prefix).eq_ignore_ascii_case(&normalize(home))
}

#[cfg(not(windows))]
fn prefix_matches_home(prefix: &str, home: &str) -> bool {
  prefix == home
}

/// 本地格滚动回滚的持久化目录（ADR-039）：每格一个 `<会话编号>.log`。
pub fn scrollback_dir() -> Result<PathBuf> {
  Ok(config_dir()?.join("scrollback"))
}

/// Agent 会话恢复记录目录（ADR-069）：每格一个 `<会话编号>.json`。
pub fn agent_sessions_dir() -> Result<PathBuf> {
  Ok(config_dir()?.join("agent-sessions"))
}

/// Agent hooks 的会话状态目录（ADR-069 修订）：每格一个 `<会话编号>.json`，
/// 与 7577 记录分开，避免 hook 成为第二个恢复记录写方。
pub fn agent_hooks_dir() -> Result<PathBuf> {
  Ok(config_dir()?.join("agent-hooks"))
}

/// Shell 集成脚本目录（ADR-070）：PowerShell 等 shell 的只读启动脚本。
pub fn shell_integration_dir() -> Result<PathBuf> {
  Ok(config_dir()?.join("shell-integration"))
}

/// 进程诊断日志目录（ADR-068）。与 ADR-066 遗留的会话输出日志 `logs/` 分开，
/// 避免支持人员把用户审计文件和进程日志混在一起。
pub fn diagnostics_dir() -> Result<PathBuf> {
  Ok(config_dir()?.join("diagnostics"))
}

/// 原子写盘（工作区、设置、保存连接、回滚共用）：写同目录临时文件后 rename
/// 替换，读到的要么是旧内容、要么是新内容；写临时文件失败时旧文件原样保留。
/// 临时文件名是本函数的内部细节，孤儿清理经各持久化自己的命名解析进行
/// （回滚文件见 `session::scrollback::session_number_of`）。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent)?;
  }
  let mut temp = path.as_os_str().to_os_string();
  temp.push(".tmp");
  let temp = PathBuf::from(temp);
  std::fs::write(&temp, bytes)?;
  std::fs::rename(&temp, path)
}

/// 原子写外部工具配置：保留原文件权限，新文件按 0600 创建。外部工具配置
/// 可能含 API key，`write_atomic` 用默认 umask 生成临时文件，Unix 上会把
/// 0600 改成 0644；这里让临时文件从创建起就带目标权限。符号链接写到
/// 它指向的目标，保留 dotfiles 的链接本身。
pub fn write_atomic_preserving_mode(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
  let target = match std::fs::symlink_metadata(path) {
    Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path)?,
    _ => path.to_path_buf(),
  };
  if let Some(parent) = target.parent() {
    std::fs::create_dir_all(parent)?;
  }
  let mut temp = target.as_os_str().to_os_string();
  temp.push(format!(".{}.tmp", std::process::id()));
  let temp = PathBuf::from(temp);
  match std::fs::remove_file(&temp) {
    Ok(()) => {}
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
    Err(error) => return Err(error),
  }
  #[cfg(unix)]
  {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mode = std::fs::metadata(&target)
      .map(|metadata| metadata.permissions().mode() & 0o777)
      .unwrap_or(0o600);
    let mut file = std::fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .mode(mode)
      .open(&temp)?;
    file.write_all(bytes)?;
  }
  #[cfg(not(unix))]
  {
    std::fs::write(&temp, bytes)?;
  }
  std::fs::rename(&temp, target)
}

/// 原子写私有文件：与 [`write_atomic`] 同一替换语义，额外保证 Unix 上
/// 临时文件从创建起就是 0600（ADR-069 的 Agent 会话记录可能含恢复参数）。
/// Windows 没有等价的单文件模式位，依赖用户配置目录继承的 ACL。
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent)?;
  }
  let mut temp = path.as_os_str().to_os_string();
  temp.push(".tmp");
  let temp = PathBuf::from(temp);
  // 上一轮崩溃可能留下同名临时文件；先清掉，避免 create_new 或旧权限位
  // 干扰本次写入。
  match std::fs::remove_file(&temp) {
    Ok(()) => {}
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
    Err(error) => return Err(error),
  }
  #[cfg(unix)]
  {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .mode(0o600)
      .open(&temp)?;
    file.write_all(bytes)?;
  }
  #[cfg(not(unix))]
  {
    std::fs::write(&temp, bytes)?;
  }
  std::fs::rename(&temp, path)
}

/// 解析用户可手编的配置 JSON（设置/保存的连接）：剥掉 UTF-8 BOM 再解析。
/// JSON 规范不允许 BOM，但 Windows 上记事本旧版与 PowerShell 5.1 写 UTF-8
/// 都会带 BOM；serde_json 不接受它，不剥的话用户手编一次就整体读失败、
/// 设置全部回默认还冻结写入（2026-11-21 实测）。应用自己写盘永远无 BOM。
pub fn parse_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
  let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
  serde_json::from_slice(bytes)
}

#[cfg(test)]
mod tests {
  use super::write_atomic;
  use std::path::{Path, PathBuf};

  fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-write-atomic-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
  }

  fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
  }

  #[test]
  fn write_atomic_replaces_content_and_leaves_no_temp_file() {
    let path = temp_dir("replace").join("settings.json");
    write_atomic(&path, b"old").expect("首次写入");
    write_atomic(&path, b"new").expect("替换写入");
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert!(!temp_sibling(&path).exists(), "替换完成后不留临时文件");
  }

  /// 失败注入：占住临时文件的位置使写入必然失败，旧内容必须原样保留。
  #[test]
  fn a_failed_temp_write_keeps_the_old_file() {
    let path = temp_dir("fail").join("workspace.json");
    write_atomic(&path, b"old").expect("准备旧内容");
    std::fs::create_dir_all(temp_sibling(&path)).expect("占住临时位");
    assert!(write_atomic(&path, b"new").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"old", "失败不得破坏旧文件");
  }

  /// 外部工具配置的原子写：保留原 mode；新文件按 0600 创建，避免把
  /// 用户原本 0600 的 API key 配置改成 0644。
  #[test]
  #[cfg(unix)]
  fn preserving_write_keeps_existing_mode_and_defaults_new_files_to_0600() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("preserve-mode");
    let path = dir.join("settings.json");
    std::fs::write(&path, b"old").expect("准备旧内容");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("设置旧 mode");
    super::write_atomic_preserving_mode(&path, b"new").expect("保留 mode 写入");
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

    let created = dir.join("new.json");
    super::write_atomic_preserving_mode(&created, b"{}").expect("新文件写入");
    assert_eq!(std::fs::metadata(&created).unwrap().permissions().mode() & 0o777, 0o600);
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// dotfiles 常用符号链接管理工具配置；写穿目标，不把链接替换成普通文件。
  #[test]
  #[cfg(unix)]
  fn preserving_write_follows_symlink_targets() {
    use std::os::unix::fs::symlink;

    let dir = temp_dir("preserve-symlink");
    let target = dir.join("target.json");
    let link = dir.join("settings.json");
    std::fs::write(&target, b"old").expect("准备目标");
    symlink(&target, &link).expect("建符号链接");
    super::write_atomic_preserving_mode(&link, b"new").expect("写穿符号链接");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 私有写盘（ADR-069）：Unix 上文件从创建起就是 0600，且同样原子替换。
  #[test]
  #[cfg(unix)]
  fn private_atomic_write_uses_owner_only_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let path = temp_dir("private").join("agent-sessions/1.json");
    super::write_private_atomic(&path, b"{}").expect("私有写入应成功");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    super::write_private_atomic(&path, b"{\"v\":1}").expect("替换写入应成功");
    assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":1}");
    assert!(!temp_sibling(&path).exists());
  }

  #[test]
  fn write_atomic_creates_missing_parent_directories() {
    let path = temp_dir("parents").join("nested/deeper/connections.json");
    write_atomic(&path, b"items").expect("父目录自动创建");
    assert_eq!(std::fs::read(&path).unwrap(), b"items");
  }

  /// home 前缀缩写（ADR-053）：侧栏工作目录与探针命令行/路径共用；只按组件
  /// 边界缩写，前缀相同但不是 home 子路径的（`/Users/tester2`）原样；home
  /// 缺失或为根目录时不缩写。
  #[test]
  fn abbreviate_home_prefix_respects_component_boundaries() {
    let (home, sub, foreign, other) = if cfg!(windows) {
      (
        Path::new(r"C:\Users\tester"),
        Path::new(r"C:\Users\tester\owner\zhimaterm"),
        Path::new(r"C:\Users\tester2"),
        Path::new(r"C:\tmp"),
      )
    } else {
      (
        Path::new("/Users/tester"),
        Path::new("/Users/tester/owner/zhimaterm"),
        Path::new("/Users/tester2"),
        Path::new("/tmp"),
      )
    };
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
      super::abbreviate_home_prefix(&home.display().to_string(), Some(home)),
      "~"
    );
    assert_eq!(
      super::abbreviate_home_prefix(&sub.display().to_string(), Some(home)),
      format!("~{sep}owner{sep}zhimaterm")
    );
    assert_eq!(
      super::abbreviate_home_prefix(&foreign.display().to_string(), Some(home)),
      foreign.display().to_string()
    );
    assert_eq!(
      super::abbreviate_home_prefix(&other.display().to_string(), Some(home)),
      other.display().to_string()
    );
    assert_eq!(
      super::abbreviate_home_prefix("/Users/tester/proj", None),
      "/Users/tester/proj",
      "home 未知时原样"
    );
    assert_eq!(
      super::abbreviate_home_prefix("/tmp/x", Some(Path::new("/"))),
      "/tmp/x",
      "根目录作 home 不缩写"
    );
    #[cfg(windows)]
    assert_eq!(
      super::abbreviate_home_prefix(r"c:/users/TESTER/owner", Some(home)),
      r"~/owner",
      "Windows 分隔符与大小写不敏感"
    );
  }

  /// 带 BOM 的手编文件（记事本/PowerShell 5.1 的 UTF-8 产物）要能解析。
  #[test]
  fn parse_json_strips_a_leading_utf8_bom() {
    #[derive(serde::Deserialize)]
    struct Probe {
      value: u32,
    }
    let plain = b"{\"value\": 7}";
    assert_eq!(super::parse_json::<Probe>(plain).unwrap().value, 7);
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(plain);
    assert_eq!(super::parse_json::<Probe>(&bom).unwrap().value, 7);
  }

  /// Windows 路径必须全程反斜杠：混合分隔符在文件系统层无碍，但原样传给
  /// explorer 这类外部程序时解析失败，静默落到默认文件夹（操作记录的
  /// 「打开」曾因此进了「文档」）。测试环境把配置目录重定向到临时路径时
  /// 不适用。
  #[test]
  #[cfg(windows)]
  fn windows_paths_stay_native_separators() {
    if std::env::var_os("ZHIMATERM_CONFIG_DIR").is_some() {
      return;
    }
    let dir = super::config_dir().expect("真实环境下应能定位主目录");
    assert!(
      !dir.as_os_str().to_string_lossy().contains('/'),
      "Windows 路径不得混入正斜杠：{}",
      dir.display()
    );
    assert!(dir.ends_with("Zhimaterm"), "目录应以 Zhimaterm 收尾：{}", dir.display());
  }
}
