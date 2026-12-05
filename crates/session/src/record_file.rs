//! 编号记录文件的公共读写：Agent 会话记录与 Agent hook 状态各有一个
//! `<number>.json` 目录，命名契约、BOM 容忍、私有原子写与删除语义相同。

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 读取 JSON 记录；不存在按 None。`kind` 只用于错误语境。
pub(crate) fn load_json<T: for<'de> Deserialize<'de>>(path: &Path, kind: &str) -> Result<Option<T>> {
  let bytes = match std::fs::read(path) {
    Ok(bytes) => bytes,
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
    Err(error) => return Err(error).with_context(|| format!("读取{kind}失败：{}", path.display())),
  };
  let value =
    zhimaterm_base::config_paths::parse_json(&bytes).with_context(|| format!("解析{kind}失败：{}", path.display()))?;
  Ok(Some(value))
}

/// 私有原子写；调用方持有记录文件的单写者锁（或独占该文件）。
pub(crate) fn write_private_json<T: Serialize>(path: &Path, value: &T, kind: &str) -> Result<()> {
  let json = serde_json::to_vec_pretty(value).with_context(|| format!("序列化{kind}失败"))?;
  zhimaterm_base::config_paths::write_private_atomic(path, &json)
    .with_context(|| format!("保存{kind}失败：{}", path.display()))
}

/// 删除记录；不存在按成功处理。
pub(crate) fn remove_file(path: &Path, kind: &str) -> Result<()> {
  match std::fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(error) => Err(error).with_context(|| format!("删除{kind}失败：{}", path.display())),
  }
}

/// 从文件名解析会话编号；不符合 `<number>.json[.tmp]` 的文件不碰。
pub(crate) fn number_of(name: &str) -> Option<usize> {
  let name = name.strip_suffix(".tmp").unwrap_or(name);
  let number = name.strip_suffix(".json")?;
  (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
    .then(|| number.parse().ok())
    .flatten()
}
