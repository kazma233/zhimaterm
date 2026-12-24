//! 受管 `known_hosts`：比对规则、原子落盘与跨连接文件锁（ADR-002 修订）。
//!
//! 两段式主机信任的两端都在这里：第一阶段只比对（握手回调内、无 IO 副作用），
//! 第二阶段在连接外按用户决定记录或删除。落盘的读-改-写必须串行——它是跨连接、
//! 跨进程共享的持久状态。

use std::path::Path;

use anyhow::{Context, Result, bail};
use russh::keys::{HashAlg, PublicKey};

use super::{HostTrust, TrustRequest};
use crate::SshTarget;

/// 两段式主机信任第一阶段：按受管 `known_hosts` 校验握手得到的主机密钥。
/// 已记录且匹配返回 `None`；未知或指纹变化返回待确认记录，由调用方关闭本次连接、
/// 经 UI 确认后再记录/替换并重新连接（ADR-076）。
pub(super) fn verify_recorded_key(host: &str, port: u16, key: &PublicKey) -> Result<Option<HostTrust>> {
  let path = zhimaterm_base::config_paths::config_dir()?.join("known_hosts");
  verify_recorded_at(&path, host, port, key)
}

/// 比对规则（ADR-002 修订）：同主机的行里有同算法同密钥的即匹配；有该主机的行但
/// 都对不上是密钥变化；一行都没有是未知。只看每行的主机名与密钥两个字段，行尾
/// 注释与多余空白不影响结论。
fn verify_recorded_at(path: &Path, host: &str, port: u16, key: &PublicKey) -> Result<Option<HostTrust>> {
  let name = record_name(host, port);
  let offered = key.to_openssh().context("编码服务端主机密钥失败")?;
  let mut recorded = false;
  for line in read_hosts(path)?.lines() {
    let mut fields = line.split_whitespace();
    // 空行与注释行（OpenSSH 以 `#` 起头）不参与比对
    let Some(names) = fields.next().filter(|names| !names.starts_with('#')) else {
      continue;
    };
    if !names.split(',').any(|candidate| candidate == name) {
      continue;
    }
    let mut key_fields = fields.take(2);
    match (key_fields.next(), key_fields.next()) {
      (Some(algorithm), Some(encoded)) if format!("{algorithm} {encoded}") == offered => return Ok(None),
      _ => recorded = true,
    }
  }
  Ok(Some(HostTrust {
    request: TrustRequest {
      host: host.to_owned(),
      port,
      algorithm: key.algorithm().to_string(),
      fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
      changed: recorded,
    },
    key: key.clone(),
  }))
}

/// 两段式主机信任的确认落盘步：在连接外取得用户决定后记录或拒绝。未知主机记一条，
/// 指纹变化先按唯一键删旧记录再记新钥匙（ADR-002 修订）。
pub(in crate::transport) fn apply_host_trust(target: &SshTarget, trust: &HostTrust, accepted: bool) -> Result<()> {
  let request = &trust.request;
  let outcome = match (accepted, request.changed) {
    (false, _) => "rejected",
    (true, true) => "changed",
    (true, false) => "new",
  };
  zhimaterm_base::event!(
    "zhimaterm_session",
    "ssh.host_trust",
    outcome,
    algorithm = &request.algorithm,
    fingerprint = &request.fingerprint,
  );
  if !accepted {
    if request.changed {
      bail!(
        "主机 {}:{} 的主机密钥与已记录的不一致（{} {}），已取消连接",
        target.host,
        target.port,
        request.algorithm,
        request.fingerprint
      );
    }
    bail!("已取消：未信任主机 {}:{}", target.host, target.port);
  }
  let path = zhimaterm_base::config_paths::config_dir()?.join("known_hosts");
  if request.changed {
    forget_host_at(&path, &target.host, target.port)?;
  }
  record_host_at(&path, &target.host, target.port, &trust.key)
}

/// known_hosts 落盘的互斥：它是跨连接、跨进程共享的持久状态（ADR-002），
/// 读-改-写必须串行。锁文件独立于数据文件——数据文件的原子替换（tmp+
/// rename）不改变锁归属；flock / LockFileEx 的 per-handle 语义同时串行化
/// 本进程的多个 Store 实例与其他进程实例。
struct HostsLock(std::fs::File);

impl HostsLock {
  fn acquire(data: &Path) -> Result<Self> {
    // 路径不进错误链（ADR-075 修订段）：配置目录在 Windows 上含用户名，
    // 操作名加 io 错误文本已足够定位
    if let Some(parent) = data.parent() {
      std::fs::create_dir_all(parent).context("创建配置目录失败")?;
    }
    let lock_path = data.with_extension("lock");
    let file = open_lock_handle(&lock_path).context("打开主机密钥记录锁失败")?;
    file.lock().context("获取主机密钥记录锁失败")?;
    Ok(Self(file))
  }
}

impl Drop for HostsLock {
  fn drop(&mut self) {
    // 句柄关闭时 OS 必回收锁；显式解锁失败无需打断调用方
    let _ = self.0.unlock();
  }
}

/// 锁文件句柄的打开方式：读写而非 append。锁文件从不写入，但 Windows 的
/// LockFileEx（std File::lock 的底层）要求句柄具备 GENERIC_READ/WRITE，
/// append 打开只有 FILE_APPEND_DATA，独占锁会拒绝访问（os error 5）。
/// 测试自制句柄验证互斥时也走这一入口。
fn open_lock_handle(lock_path: &Path) -> std::io::Result<std::fs::File> {
  std::fs::OpenOptions::new()
    .create(true)
    .read(true)
    .write(true)
    // 锁文件从不写入内容，已有文件保持原样（不截断）
    .truncate(false)
    .open(lock_path)
}

/// 读受管 known_hosts 的全文；文件不存在视作空（首次使用）。
fn read_hosts(path: &Path) -> Result<String> {
  match std::fs::read_to_string(path) {
    Ok(content) => Ok(content),
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
    Err(error) => Err(error).context("读取主机密钥记录失败"),
  }
}

/// 记录主机密钥到受管文件。唯一键是主机名与端口：非标准端口按 `[host]:port` 落盘；
/// 锁内以最新文件为底本追加，同键同钥匙幂等，原子替换避免读者看到半截文件。
fn record_host_at(path: &Path, host: &str, port: u16, key: &PublicKey) -> Result<()> {
  let _guard = HostsLock::acquire(path)?;
  let name = record_name(host, port);
  let encoded = key.to_openssh().context("编码主机密钥失败")?;
  let mut content = read_hosts(path)?;
  // 同键同钥匙已记录（重试、两个连接同时首次信任同一主机）：幂等空操作
  if content
    .lines()
    .any(|line| line.split_whitespace().take(3).collect::<Vec<_>>().join(" ") == format!("{name} {encoded}"))
  {
    return Ok(());
  }
  if !content.is_empty() && !content.ends_with('\n') {
    content.push('\n');
  }
  content.push_str(&format!("{name} {encoded} zhimaterm\n"));
  let temp = path.with_extension("tmp");
  std::fs::write(&temp, &content).context("写入主机密钥记录失败")?;
  std::fs::rename(&temp, path).context("替换主机密钥记录失败")
}

/// 按唯一键删除记录（信任新密钥时的替换前半步）：锁内过滤文件首字段，
/// 原子替换最新内容。
fn forget_host_at(path: &Path, host: &str, port: u16) -> Result<()> {
  let _guard = HostsLock::acquire(path)?;
  let content = match std::fs::read_to_string(path) {
    Ok(content) => content,
    // 没有文件就没有可删的；其他读错误（权限等）照常报出，不静默
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
    Err(error) => return Err(error).context("读取主机密钥记录失败"),
  };
  let name = record_name(host, port);
  let kept: Vec<&str> = content
    .lines()
    .filter(|line| line.split_whitespace().next() != Some(name.as_str()))
    .collect();
  let filtered = if kept.is_empty() {
    String::new()
  } else {
    format!("{}\n", kept.join("\n"))
  };
  let temp = path.with_extension("tmp");
  std::fs::write(&temp, &filtered).context("写入主机密钥记录失败")?;
  std::fs::rename(&temp, path).context("替换主机密钥记录失败")
}

/// 记录的唯一键：非标准端口按 OpenSSH 的 `[host]:port` 形式。
fn record_name(host: &str, port: u16) -> String {
  if port == 22 {
    host.to_owned()
  } else {
    format!("[{host}]:{port}")
  }
}

#[cfg(test)]
mod tests {
  use std::path::{Path, PathBuf};

  use super::{forget_host_at, record_host_at, verify_recorded_at};
  use russh::keys::{HashAlg, PublicKey, key::parse_public_key};

  /// 合法形状的 ed25519 公钥 blob（算法名 + 32 字节密钥体）。
  fn ed25519_key(seed: u8) -> PublicKey {
    let mut blob = Vec::with_capacity(51);
    blob.extend_from_slice(b"\x00\x00\x00\x0bssh-ed25519");
    blob.extend_from_slice(&[0, 0, 0, 32]);
    blob.extend(std::iter::repeat_n(seed, 32));
    parse_public_key(&blob).expect("合法形状的 ed25519 公钥 blob")
  }

  fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// 指纹是 ADR-002 要求展示给用户、与 `ssh-keygen -lf` 对照的形态：`SHA256:` 加
  /// 无填充的 base64。
  #[test]
  fn fingerprint_reads_as_an_openssh_sha256_value() {
    let fingerprint = ed25519_key(7).fingerprint(HashAlg::Sha256).to_string();
    let digest = fingerprint.strip_prefix("SHA256:").expect("带 SHA256: 前缀");
    assert_eq!(digest.len(), 43, "SHA-256 的无填充 base64 是 43 字符：{fingerprint}");
    assert!(!digest.contains('='), "OpenSSH 指纹不带填充：{fingerprint}");
  }

  /// 比对规则（ADR-002 修订）：记录过且同钥即匹配；有该主机的行但密钥不同是
  /// 「变化」；一行都没有是「未知」。非标准端口按 `[host]:port` 成键。
  #[test]
  fn verification_separates_known_changed_and_new_hosts() {
    let path = temp_dir("zhimaterm-verify").join("known_hosts");
    record_host_at(&path, "a.example", 2222, &ed25519_key(1)).unwrap();

    assert!(
      verify_recorded_at(&path, "a.example", 2222, &ed25519_key(1))
        .unwrap()
        .is_none()
    );
    let changed = verify_recorded_at(&path, "a.example", 2222, &ed25519_key(2))
      .unwrap()
      .expect("密钥不同应待确认");
    assert!(changed.request.changed, "同主机换钥匙是更强的警示");
    let new = verify_recorded_at(&path, "b.example", 22, &ed25519_key(2))
      .unwrap()
      .expect("未记录的主机应待确认");
    assert!(!new.request.changed);
    assert_eq!(new.request.algorithm, "ssh-ed25519");
    assert_eq!(
      new.request.fingerprint,
      ed25519_key(2).fingerprint(HashAlg::Sha256).to_string()
    );
    // 端口 22 与非 22 是两个键：同一主机名在 22 端口仍是未知
    let other_port = verify_recorded_at(&path, "a.example", 22, &ed25519_key(1))
      .unwrap()
      .expect("未记录的端口应待确认");
    assert!(!other_port.request.changed);
  }

  /// 「信任新密钥」的替换（删旧 + 记新）之后，新钥匙匹配、旧钥匙不再匹配。
  #[test]
  fn replacing_a_changed_key_makes_only_the_new_key_match() {
    let path = temp_dir("zhimaterm-replace").join("known_hosts");
    record_host_at(&path, "a.example", 2222, &ed25519_key(1)).unwrap();
    forget_host_at(&path, "a.example", 2222).unwrap();
    record_host_at(&path, "a.example", 2222, &ed25519_key(2)).unwrap();

    assert!(
      verify_recorded_at(&path, "a.example", 2222, &ed25519_key(2))
        .unwrap()
        .is_none()
    );
    assert!(
      verify_recorded_at(&path, "a.example", 2222, &ed25519_key(1))
        .unwrap()
        .is_some()
    );
    assert_eq!(
      std::fs::read_to_string(&path).unwrap().lines().count(),
      1,
      "替换后旧钥匙不应残留"
    );
  }

  /// forget 按唯一键删行（「信任新密钥」替换路径的前半步，ADR-002 修订）：
  /// 只删目标主机的条目，其他主机的记录原样保留，端口 22 与非 22 两种键形互不误伤。
  #[test]
  fn forget_drops_only_the_named_host_entry() {
    let path = temp_dir("zhimaterm-forget").join("known_hosts");
    record_host_at(&path, "a.example", 2222, &ed25519_key(3)).unwrap();
    record_host_at(&path, "c.example", 22, &ed25519_key(4)).unwrap();
    let expected = std::fs::read_to_string(&path).unwrap();

    forget_host_at(&path, "a.example", 2222).unwrap();
    assert_eq!(
      std::fs::read_to_string(&path).unwrap(),
      expected
        .lines()
        .filter(|line| line.starts_with("c.example "))
        .map(|line| format!("{line}\n"))
        .collect::<String>(),
      "只应删掉目标主机的行"
    );
    // 无匹配：删一个没记录过的主机，其余原样
    forget_host_at(&path, "b.example", 22).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
    // 端口 22 的键是不带括号的裸主机名，同样按唯一键删
    forget_host_at(&path, "c.example", 22).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "", "删空后文件应为空");
  }

  /// 删一个不存在的记录是无害的空操作：不报错，也不凭空创建文件。
  #[test]
  fn forget_tolerates_a_missing_file() {
    let path = temp_dir("zhimaterm-forget-missing").join("known_hosts");
    forget_host_at(&path, "a.example", 2222).unwrap();
    assert!(!path.exists(), "空操作不应创建记录文件");
  }

  /// 两个连接先后信任不同主机（ADR-002）：每次写入都在锁内以最新文件为底本，
  /// 后写者不会覆盖先写者的条目。
  #[test]
  fn records_from_two_stores_do_not_lose_entries() {
    let path = temp_dir("zhimaterm-record-merge").join("known_hosts");
    record_host_at(&path, "a.example", 2222, &ed25519_key(1)).unwrap();
    record_host_at(&path, "b.example", 22, &ed25519_key(2)).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
      content.contains("[a.example]:2222"),
      "先写者的条目被后写者覆盖：{content}"
    );
    assert!(content.contains("b.example"), "后写者的条目缺失：{content}");
  }

  /// 同一主机密钥重复 record 是幂等操作：重试、两个连接同时首次信任
  /// 同一主机，都不该在文件里留下重复行。
  #[test]
  fn recording_the_same_key_twice_is_idempotent() {
    let path = temp_dir("zhimaterm-record-idempotent").join("known_hosts");
    record_host_at(&path, "a.example", 22, &ed25519_key(1)).unwrap();
    record_host_at(&path, "a.example", 22, &ed25519_key(1)).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    let count = content.lines().filter(|l| l.starts_with("a.example")).count();
    assert_eq!(count, 1, "同一密钥应只占一行：{content}");
  }

  /// 文件锁的 per-handle 互斥：同一进程内第二个句柄对同一锁文件的非阻塞
  /// 加锁必须失败——这是多个连接之间、进程之间串行化落盘的基础。
  #[test]
  fn hosts_lock_is_exclusive_between_handles() {
    let path = temp_dir("zhimaterm-hosts-lock").join("known_hosts");
    let held = super::HostsLock::acquire(&path).unwrap();
    let lock_path = path.with_extension("lock");
    let second = super::open_lock_handle(&lock_path).unwrap();
    assert!(second.try_lock().is_err(), "锁被持有时第二个句柄不应立即拿到");
    drop(held);
    let third = super::open_lock_handle(&lock_path).unwrap();
    assert!(third.try_lock().is_ok(), "释放后应可重新获取");
    let _ = third.unlock();
  }

  /// 记录文件不存在（首次使用）时任何主机都是未知：读不到记录不等于出错。
  #[test]
  fn a_missing_store_treats_every_host_as_new() {
    let path = Path::new(concat!(
      env!("CARGO_MANIFEST_DIR"),
      "/target/does-not-exist/known_hosts"
    ));
    let trust = verify_recorded_at(path, "a.example", 22, &ed25519_key(1))
      .unwrap()
      .expect("没有记录时应待确认");
    assert!(!trust.request.changed);
  }
}
