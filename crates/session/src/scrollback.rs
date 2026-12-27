//! 本地格回滚的持久化（ADR-039 / ADR-040；ADR-078 后两种文件并存）。
//!
//! alacritty 会话的文件是带版本头的 JSONL：首行 `#zhimaterm-scrollback v2`，
//! 之后每行一条逻辑行（样式 run 数组）。只写结构化数据，不写原始转义
//! 序列——恢复时由宿主生成 SGR，手改过的文件也无法注入控制序列。旧版
//! 纯文本文件按原语义读取（无颜色），不要求用户迁移。
//!
//! ghostty 会话的文件是核心二进制快照（RS-01）：首行
//! `#zhimaterm-snapshot v1 lib=<libghostty-vt 版本>`，其后是核心快照字节。
//! 结构合法性由核心解码器校验（逐记录 CRC32C），文件内容不会被当作转义
//! 序列回放（ADR-040 的安全意图对它继续成立）。同编号两种文件互斥
//! （RS-17）：解析侧两种都认，写侧按后端二选一。
//!
//! 保留窗口跟随设置「滚动历史行数」（ADR-039 2026-11-25 修订）：JSONL
//! 的写与读都由 `max_lines` 决定；快照的历史量由核心按同一设置原生裁剪，
//! 恢复时再按当前设置二次裁剪（RS-14）。

use std::io;
use std::path::Path;

use zhimaterm_terminal::{RestoreGeometry, StoredLine, StoredRun, StoredStyle, TerminalModel};

/// JSONL 版本头。只在文件首行出现；旧版纯文本没有它。
const MAGIC: &str = "#zhimaterm-scrollback";
const FORMAT_VERSION: u32 = 2;

/// 快照版本头与版本（RS-01）。lib 版本不匹配的文件按「没有可恢复内容」
/// 处理（RS-15）。
const SNAPSHOT_MAGIC: &str = "#zhimaterm-snapshot";
const SNAPSHOT_VERSION: u32 = 1;

/// 构建时 pin 的 libghostty-vt 版本（GHOSTTY.lock）：会话 crate 拿不到核心
/// 的运行时版本导出（FFI 版本字符串在 ghostty-vt-sys，session 不依赖它），
/// 而 build.rs 正是按这份 pin 下载并校验链接的库源码——编译期读 pin 文件
/// 得到的版本与进程实际链接的 lib 同源，pin 更新后重编译自然换新。
const GHOSTTY_LOCK: &str = include_str!("../../../ffi/ghostty-vt-sys/GHOSTTY.lock");

/// pin 文件里的 libghostty-vt 版本串（`version = 1.0.0` → `1.0.0`）。
/// pin 文件是编译期固定的构建契约，缺行直接暴露——回退假值会让读写
/// 两侧同时得到同一个 "unknown"，RS-15 的版本护栏静默失效。
fn lib_version() -> &'static str {
  GHOSTTY_LOCK
    .lines()
    .find_map(|line| line.strip_prefix("version = "))
    .map(str::trim)
    .expect("GHOSTTY.lock 缺少 version 行：lib 版本护栏需要真实版本串")
}

/// 配置路径（`<编号>.log` 形态）对应的 ghostty 快照路径（RS-01）：
/// 扩展名换成 `.snapshot`，目录与编号不变。
pub(super) fn snapshot_file_of(path: &Path) -> std::path::PathBuf {
  path.with_extension("snapshot")
}

/// 校验快照文件首行并拆出核心快照字节（RS-15）：格式、zhima 版本、
/// lib 版本任一不符都返回 None——调用方按「没有可恢复内容」正常启动，
/// 文件保留到下一次落盘覆盖。结构级损坏（截断/篡改）由核心解码器拦，
/// 见 [`restore_snapshot`]。
pub(super) fn read_snapshot(path: &Path) -> Option<(Vec<u8>, String)> {
  let bytes = std::fs::read(path).ok()?;
  let header_end = bytes.iter().position(|&byte| byte == b'\n')?;
  let header = std::str::from_utf8(&bytes[..header_end]).ok()?;
  let rest = header.strip_prefix(SNAPSHOT_MAGIC)?.trim_start();
  let (version, lib) = rest.split_once(' ')?;
  if version.trim_start_matches('v').parse::<u32>().ok() != Some(SNAPSHOT_VERSION) {
    return None;
  }
  let lib = lib.strip_prefix("lib=")?;
  // 库版本不同：核心可能带着不同的快照语义，按 RS-15 一律不恢复
  if lib != lib_version() {
    return None;
  }
  Some((bytes[header_end + 1..].to_vec(), divider(path)))
}

/// 从快照文件构造 ghostty 终端（RS-06–15 的恢复入口）。校验与解码任一
/// 失败都返回 None：调用方按「没有可恢复内容」处理。
pub(super) fn restore_snapshot(
  path: &Path,
  geometry: RestoreGeometry,
  scheme: std::sync::Arc<zhimaterm_base::theme::ColorScheme>,
) -> Option<TerminalModel> {
  let (bytes, divider) = read_snapshot(path)?;
  TerminalModel::restore_ghostty_from_snapshot(&bytes, geometry, &divider, scheme).ok()
}

/// 把 ghostty 会话的当前状态写成核心快照文件（RS-01/RS-02）：首行文本头
/// 加核心二进制。备用屏期间照常保存（RS-02，核心快照含两块屏）；落盘
/// 不改动终端（RS-05，`export_snapshot` 的契约）。写入走临时文件 + rename。
pub(super) fn persist_snapshot(path: &Path, terminal: &mut TerminalModel) -> io::Result<()> {
  let snapshot = terminal
    .export_snapshot()
    .map_err(|error| io::Error::other(format!("core snapshot export failed: {error:?}")))?;
  let mut body = Vec::with_capacity(snapshot.len() + 64);
  body.extend_from_slice(format!("{SNAPSHOT_MAGIC} v{SNAPSHOT_VERSION} lib={}\n", lib_version()).as_bytes());
  body.extend_from_slice(&snapshot);
  zhimaterm_base::config_paths::write_atomic(path, &body)
}

/// 读回上次的回滚（不动终端，ADR-049）：只取最近 `max_lines` 行，返回逻辑行
/// 与分界行。`max_lines == 0`（不保留历史）没有可恢复内容；文件不存在、
/// 读失败、版本未知或没有可解析内容同样返回 None——调用方按「没有可恢复
/// 内容」处理，不区分原因：回滚是尽力而为的旁路，不打断会话启动。
pub(super) fn read(path: &Path, max_lines: usize) -> Option<(Vec<StoredLine>, String)> {
  if max_lines == 0 {
    return None;
  }
  let bytes = std::fs::read(path).ok()?;
  let text = String::from_utf8_lossy(&bytes);
  let (header, body) = match text.split_once('\n') {
    Some((header, body)) => (header.trim_end_matches('\r'), Some(body)),
    None => (text.as_ref(), None),
  };

  if let Some(rest) = header.strip_prefix(MAGIC) {
    let version = rest
      .trim()
      .strip_prefix('v')
      .and_then(|value| value.parse::<u32>().ok());
    // 版本未知或更高：不猜字段语义，整份忽略
    if version != Some(FORMAT_VERSION) {
      return None;
    }
    let mut stored: Vec<StoredLine> = Vec::new();
    if let Some(body) = body {
      for line in body.lines() {
        // 截断或手改可能留下坏行：跳过它，不让整份历史失效
        if let Ok(parsed) = serde_json::from_str::<StoredLine>(line) {
          stored.push(parsed);
        }
      }
    }
    if stored.len() > max_lines {
      stored.drain(..stored.len() - max_lines);
    }
    return (!stored.is_empty()).then(|| (stored, divider(path)));
  }

  // 旧版纯文本（ADR-039）：按默认样式恢复，保持向后兼容
  let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
  if lines.len() > max_lines {
    lines.drain(..lines.len() - max_lines);
  }
  (!lines.is_empty()).then(|| {
    let styled: Vec<StoredLine> = lines
      .iter()
      .map(|line| {
        vec![StoredRun {
          text: line.clone(),
          style: StoredStyle::default(),
        }]
      })
      .collect();
    (styled, divider(path))
  })
}

/// 启动时读回上次的回滚并灌进新终端（尺寸已可信的路径，ADR-046/049）。
pub(super) fn restore(path: &Path, terminal: &mut TerminalModel, max_lines: usize) {
  if let Some((lines, divider)) = read(path, max_lines) {
    terminal.restore_scrollback_styled(&lines, &divider);
  }
}

/// 删掉一格的持久化文件（运行中关掉记录时，ADR-039 2026-11-25 修订）：
/// 连同原子写的临时孤儿一起清掉——关闭态下内容不再有落点，留着会在重新
/// 打开开关后把旧内容复活。尽力而为，失败不影响会话。
pub(super) fn remove(path: &Path) {
  let _ = std::fs::remove_file(path);
  let mut temp = path.as_os_str().to_os_string();
  temp.push(".tmp");
  let _ = std::fs::remove_file(std::path::PathBuf::from(temp));
}

/// 把最近 `max_lines` 行回滚写成 `path`。写入走临时文件 + rename，失败不破坏
/// 上一份；`max_lines == 0`（不保留历史）不写。
pub(super) fn persist(path: &Path, terminal: &TerminalModel, max_lines: usize) -> io::Result<()> {
  // 全屏程序期间主屏历史被备用屏挡住：不写，避免用空内容覆盖上一份
  if terminal.is_alt_screen() {
    return Ok(());
  }
  let lines = terminal.tail_transcript_styled(max_lines);
  if lines.is_empty() {
    return Ok(());
  }

  let mut body = String::new();
  body.push_str(&format!("{MAGIC} v{FORMAT_VERSION}\n"));
  for line in &lines {
    let json = serde_json::to_string(line).map_err(io::Error::other)?;
    body.push_str(&json);
    body.push('\n');
  }
  zhimaterm_base::config_paths::write_atomic(path, body.as_bytes())
}

fn divider(path: &Path) -> String {
  let when = std::fs::metadata(path)
    .and_then(|meta| meta.modified())
    .map(|time| {
      chrono::DateTime::<chrono::Local>::from(time)
        .format("%Y-%m-%d %H:%M")
        .to_string()
    })
    .unwrap_or_else(|_| "上次会话".to_owned());
  format!("—— 上次会话结束于 {when} ——")
}

/// 回滚文件名里的会话编号：正常文件 `<编号>.log` / `<编号>.snapshot` 与
/// 写了一半中断的 `<编号>.log.tmp` / `<编号>.snapshot.tmp` 孤儿都解析得出
/// （RS-17 后两种文件并存）；其余文件不属于回滚持久化。
/// 文件命名的写入端（persist）与解析端住在一起，tmp 后缀不是跨模块契约。
pub fn session_number_of(file_name: &str) -> Option<usize> {
  let stem = file_name
    .strip_suffix(".log.tmp")
    .or_else(|| file_name.strip_suffix(".log"))
    .or_else(|| file_name.strip_suffix(".snapshot.tmp"))
    .or_else(|| file_name.strip_suffix(".snapshot"))?;
  stem.parse().ok()
}

/// 会话编号 → 回滚文件路径：与 `session_number_of`（解析侧）同居，命名
/// 契约单点——改名或换目录时两侧一起动。目录不可得为 None，调用方按
/// 「不持久化回滚」处理。返回的是 alacritty 转录路径（`<编号>.log`）；
/// ghostty 会话的实际落盘文件由 worker 从它派生（`snapshot_file_of`）。
pub fn file_for(number: usize) -> Option<std::path::PathBuf> {
  zhimaterm_base::config_paths::scrollback_dir()
    .ok()
    .map(|dir| dir.join(format!("{number}.log")))
}

/// 会话编号 → ghostty 快照文件路径：`file_for` 的快照侧对称项。
pub fn snapshot_file_for(number: usize) -> Option<std::path::PathBuf> {
  file_for(number).map(|path| snapshot_file_of(&path))
}

#[cfg(test)]
mod tests {
  use super::{persist, persist_snapshot, read, restore, restore_snapshot, session_number_of};
  use zhimaterm_terminal::{TerminalModel, backend::BackendKind};

  /// 快照用例共用 ghostty 模型（快照能力只有 ghostty 后端提供）。
  fn ghostty_model() -> TerminalModel {
    TerminalModel::with_backend(BackendKind::Ghostty, 40, 8, 100)
  }

  /// 翻遍整份滚动历史拼成一个文本（从最老一屏起逐屏往下翻到屏底）。
  fn all_history_text(model: &mut TerminalModel) -> String {
    model.scroll(100_000);
    let mut text = String::new();
    for _ in 0..1000 {
      let frame = model.snapshot();
      let offset = frame.display_offset;
      for row in &frame.rows {
        for run in row {
          text.push_str(&run.text);
        }
        text.push('\n');
      }
      if offset == 0 {
        break;
      }
      model.scroll(-(frame.rows.len() as i32));
    }
    text
  }

  /// RS-01：ghostty 落盘的是核心快照——首行 `#zhimaterm-snapshot v1 lib=…`，
  /// 其后是核心二进制；同编号的 .log 由 worker 的互斥清理负责（worker 测试）。
  #[test]
  fn snapshot_file_carries_the_core_snapshot() {
    let dir = temp_path("snapshot-carries").parent().unwrap().to_path_buf();
    let path = dir.join("1.snapshot");
    let mut source = ghostty_model();
    for index in 0..50 {
      source.advance(format!("line-{index}\r\n").as_bytes());
    }
    persist_snapshot(&path, &mut source).expect("写快照");

    let saved = std::fs::read(&path).expect("读快照");
    let header_end = saved.iter().position(|&byte| byte == b'\n').expect("应有首行");
    let header = String::from_utf8(saved[..header_end].to_vec()).unwrap();
    assert!(
      header.starts_with("#zhimaterm-snapshot v1 lib="),
      "首行是快照头：{header}"
    );
    assert!(!header.ends_with("lib="), "lib 版本字段非空");
    assert!(!saved[header_end + 1..].is_empty(), "核心二进制紧随其后");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-06/RS-07：恢复走核心解码——旧内容进历史区、视口干净、历史最后
  /// 一行是分界行。往返用真实核心与真实文件。
  #[test]
  fn snapshot_restore_round_trips_through_the_core() {
    let dir = temp_path("snapshot-restore").parent().unwrap().to_path_buf();
    let path = dir.join("1.snapshot");
    let mut source = ghostty_model();
    source.advance(b"\x1b[1;31mred-probe\x1b[0m plain\r\n");
    for index in 0..30 {
      source.advance(format!("line-{index}\r\n").as_bytes());
    }
    persist_snapshot(&path, &mut source).expect("写快照");

    let scheme = zhimaterm_base::theme::default_theme().scheme;
    let mut restored = restore_snapshot(
      &path,
      zhimaterm_terminal::RestoreGeometry {
        columns: 40,
        lines: 8,
        cell_width: 8,
        cell_height: 16,
        history: 100,
      },
      std::sync::Arc::new(scheme),
    )
    .expect("快照应可恢复");
    // RS-12（session 半边）：恢复不外泄——模型不带出任何待发请求（标题 /
    // 通知 / 应答都不产生），调用方也无从向 PTY 写字节
    assert!(restored.take_requests().is_empty(), "恢复后的模型不得携带待发请求");
    let snapshot = restored.snapshot();
    assert!(snapshot.history_size > 0, "旧内容进历史区");
    assert!(
      snapshot.rendered_text().trim().is_empty(),
      "视口干净，新提示符从顶部开始"
    );
    // 分界行是历史的最末一行（RS-07）：小幅度回看让它与最新的输出行
    // 一起进视口（屏尾推入历史时带一个空行）；全滚到顶看的是最老的行
    let mut model = restored;
    model.scroll(4);
    let text = model.snapshot();
    let combined: String = text.rows.iter().flatten().map(|run| run.text.as_str()).collect();
    assert!(combined.contains("上次会话结束于"), "历史末尾是分界行：{combined:?}");
    assert!(combined.contains("line-29"), "最新的输出行贴着分界行：{combined:?}");

    // 探针内容（含颜色）在更早的历史里：滚到顶
    model.scroll(100_000);
    let text = model.snapshot();
    let top: String = text.rows.iter().flatten().map(|run| run.text.as_str()).collect();
    assert!(top.contains("red-probe"), "探针内容在历史里：{top:?}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-15：五种坏文件一律按「没有可恢复内容」处理——首行不是本格式、
  /// zhima 版本不是 1、lib 版本不同、字节被截断、中间被篡改。
  #[test]
  fn bad_or_foreign_snapshot_files_are_ignored() {
    let dir = temp_path("snapshot-bad").parent().unwrap().to_path_buf();
    let good = dir.join("good.snapshot");
    let mut source = ghostty_model();
    source.advance(b"payload\r\n");
    persist_snapshot(&good, &mut source).expect("写好快照");
    let bytes = std::fs::read(&good).expect("读好快照");
    let split = bytes.iter().position(|&byte| byte == b'\n').unwrap() + 1;
    let (header, body) = bytes.split_at(split);

    let write = |name: &str, content: &[u8]| {
      let path = dir.join(name);
      std::fs::write(&path, content).expect("写坏文件");
      path
    };

    // 首行不是本格式
    let not_ours = write("not-ours.snapshot", b"#something-else v1\njunk");
    assert!(super::read_snapshot(&not_ours).is_none(), "陌生格式忽略");
    // zhima 版本不是 1
    let header_v2 = String::from_utf8_lossy(header).replacen("v1", "v2", 1);
    let mut foreign_version = header_v2.into_bytes();
    foreign_version.extend_from_slice(body);
    let foreign_version = write("foreign-version.snapshot", &foreign_version);
    assert!(super::read_snapshot(&foreign_version).is_none(), "未知版本忽略");
    // lib 版本不同
    let header_lib = String::from_utf8_lossy(header).replacen("lib=", "lib=9.9.9-fake", 1);
    let mut foreign_lib = header_lib.into_bytes();
    foreign_lib.extend_from_slice(body);
    let foreign_lib = write("foreign-lib.snapshot", &foreign_lib);
    assert!(super::read_snapshot(&foreign_lib).is_none(), "lib 版本不同忽略");
    // 截断
    let truncated = write("truncated.snapshot", &bytes[..bytes.len() / 2]);
    assert!(
      restore_snapshot(
        &truncated,
        zhimaterm_terminal::RestoreGeometry {
          columns: 40,
          lines: 8,
          cell_width: 8,
          cell_height: 16,
          history: 100,
        },
        std::sync::Arc::new(zhimaterm_base::theme::default_theme().scheme),
      )
      .is_none(),
      "截断的快照解码失败，按没有可恢复内容处理"
    );
    // 中间被篡改（CRC 拦截）
    let mut tampered = bytes.clone();
    let middle = split + body.len() / 2;
    tampered[middle] ^= 0xff;
    let tampered = write("tampered.snapshot", &tampered);
    assert!(
      restore_snapshot(
        &tampered,
        zhimaterm_terminal::RestoreGeometry {
          columns: 40,
          lines: 8,
          cell_width: 8,
          cell_height: 16,
          history: 100,
        },
        std::sync::Arc::new(zhimaterm_base::theme::default_theme().scheme),
      )
      .is_none(),
      "篡改的快照解码失败，按没有可恢复内容处理"
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-04：输出停在半个序列里也能保存——快照成功，此前已上屏的内容都在。
  #[test]
  fn snapshot_survives_an_unfinished_sequence() {
    let dir = temp_path("snapshot-half-seq").parent().unwrap().to_path_buf();
    let path = dir.join("1.snapshot");
    let mut source = ghostty_model();
    source.advance(b"seen-before\r\n\x1b]52;c;");
    persist_snapshot(&path, &mut source).expect("半序列不阻塞快照");
    let restored = restore_snapshot(
      &path,
      zhimaterm_terminal::RestoreGeometry {
        columns: 40,
        lines: 8,
        cell_width: 8,
        cell_height: 16,
        history: 100,
      },
      std::sync::Arc::new(zhimaterm_base::theme::default_theme().scheme),
    )
    .expect("快照应可恢复");
    let mut model = restored;
    model.scroll(100_000);
    assert!(
      model
        .snapshot()
        .rows
        .iter()
        .flatten()
        .any(|run| run.text.contains("seen-before"))
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-04 的另一半：**恢复过的**会话再停在半个序列里，第二次落盘仍
  /// 成功。解码器默认关闭流续段跟踪，恢复流程不显式打开的话这里会失败。
  #[test]
  fn a_restored_session_still_snapshots_an_unfinished_sequence() {
    let dir = temp_path("snapshot-restored-half-seq").parent().unwrap().to_path_buf();
    let path = dir.join("2.snapshot");
    let geometry = zhimaterm_terminal::RestoreGeometry {
      columns: 40,
      lines: 8,
      cell_width: 8,
      cell_height: 16,
      history: 100,
    };
    let scheme = || std::sync::Arc::new(zhimaterm_base::theme::default_theme().scheme);
    let mut source = ghostty_model();
    source.advance(b"first session\r\n");
    persist_snapshot(&path, &mut source).expect("首次落盘");
    let mut restored = restore_snapshot(&path, geometry, scheme()).expect("恢复");
    restored.advance(b"second session\r\n\x1b]52;c;");
    let second = dir.join("3.snapshot");
    // 这一步就是被守住的行为：恢复过的模型停在半个 OSC 里仍能导出
    persist_snapshot(&second, &mut restored).expect("恢复过的会话停在半序列也能再落盘");
    let mut again = restore_snapshot(&second, geometry, scheme()).expect("二次快照可恢复");
    let history = all_history_text(&mut again);
    assert!(history.contains("second session"), "{history:?}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-07/09：落盘时的屏高多于恢复时的可信行数，整形仍按**落盘行数**
  /// 把整屏推入历史——旧内容一行不留屏，分界行后面是干净的新屏。
  #[test]
  fn reshape_pushes_the_whole_snapshot_screen_into_history() {
    let dir = temp_path("snapshot-reshape-rows").parent().unwrap().to_path_buf();
    let path = dir.join("4.snapshot");
    let mut source = TerminalModel::with_backend(BackendKind::Ghostty, 20, 6, 100);
    for index in 0..6 {
      source.advance(format!("row-{index}\r\n").as_bytes());
    }
    source.advance(b"last");
    persist_snapshot(&path, &mut source).expect("落盘");
    // 可信行数 3 < 落盘行数 6
    let mut restored = restore_snapshot(
      &path,
      zhimaterm_terminal::RestoreGeometry {
        columns: 20,
        lines: 3,
        cell_width: 8,
        cell_height: 16,
        history: 100,
      },
      std::sync::Arc::new(zhimaterm_base::theme::default_theme().scheme),
    )
    .expect("恢复");
    let history = all_history_text(&mut restored);
    // 六行旧屏全部进了历史（最后一行 last 紧跟 row-5）
    for text in ["row-0", "row-1", "row-2", "row-3", "row-4", "row-5", "last"] {
      assert!(history.contains(text), "历史里应有 {text}：{history:?}");
    }
    // 分界行之后是干净的新屏：回到最底，屏上没有旧内容（只有带光标的空白格）
    restored.scroll_to_bottom();
    let screen = restored.snapshot();
    let on_screen: String = screen
      .rows
      .iter()
      .flatten()
      .map(|run| run.text.as_str())
      .collect::<String>()
      .trim()
      .to_owned();
    assert!(on_screen.is_empty(), "旧内容不留在屏上：{on_screen:?}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-14：落盘后调小「滚动历史行数」，恢复按当前上限裁剪（核心原生
  #[test]
  fn restored_history_is_trimmed_to_the_setting() {
    let dir = temp_path("snapshot-trim").parent().unwrap().to_path_buf();
    let path = dir.join("1.snapshot");
    let mut source = TerminalModel::with_backend(BackendKind::Ghostty, 40, 8, 100_000);
    for index in 0..30000 {
      source.advance(format!("line-{index}\r\n").as_bytes());
    }
    persist_snapshot(&path, &mut source).expect("写快照");
    let scheme = || std::sync::Arc::new(zhimaterm_base::theme::default_theme().scheme);
    let geometry = |history| zhimaterm_terminal::RestoreGeometry {
      columns: 40,
      lines: 8,
      cell_width: 8,
      cell_height: 16,
      history,
    };
    let mut full = restore_snapshot(&path, geometry(100_000), scheme()).expect("全量恢复");
    let mut trimmed = restore_snapshot(&path, geometry(10), scheme()).expect("按小上限恢复");
    // 只断言方向：小上限明显小于不设限的恢复（精确行数是核心页粒度行为）
    assert!(
      trimmed.snapshot().history_size < full.snapshot().history_size,
      "小上限裁剪历史：{} < {}",
      trimmed.snapshot().history_size,
      full.snapshot().history_size
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-17：解析侧同时认 `.log` / `.snapshot` 及各自的 `.tmp`。
  #[test]
  fn session_numbers_come_from_both_file_kinds() {
    assert_eq!(session_number_of("3.snapshot"), Some(3));
    assert_eq!(session_number_of("3.snapshot.tmp"), Some(3));
    assert_eq!(session_number_of("3.log"), Some(3));
    assert_eq!(session_number_of("3.log.tmp"), Some(3));
    assert_eq!(session_number_of("x.snapshot"), None);
    assert_eq!(session_number_of("notes.txt"), None);
  }

  fn temp_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-scrollback-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir.join("1.log")
  }

  fn history_text(model: &mut TerminalModel) -> String {
    model.scroll(100_000);
    model
      .snapshot()
      .rows
      .iter()
      .flatten()
      .map(|run| run.text.as_str())
      .collect()
  }

  /// 彩色回滚写入 → 读回：文件无裸转义、颜色按当前主题解析、bold 保留。
  #[test]
  fn colored_scrollback_survives_the_file_round_trip() {
    let path = temp_path("round-trip");
    let mut source = TerminalModel::new(40, 8);
    source.advance(b"\x1b[1;31mred-probe\x1b[0m plain\r\n");
    persist(&path, &source, 100).expect("写回滚");

    let saved = std::fs::read(&path).expect("读回滚");
    assert!(!saved.contains(&0x1b), "回滚文件不能含裸转义序列");
    assert!(
      String::from_utf8_lossy(&saved).starts_with("#zhimaterm-scrollback v2"),
      "应写入版本头"
    );

    let mut restored = TerminalModel::new(40, 8);
    restore(&path, &mut restored, 100);
    restored.scroll(100_000);
    let snapshot = restored.snapshot();
    let scheme = zhimaterm_base::theme::default_theme().scheme;

    let red = snapshot
      .rows
      .iter()
      .flatten()
      .find(|run| run.text.contains("red-probe"))
      .expect("恢复的历史里应有红色文本");
    assert_eq!(red.foreground, scheme.ansi[1]);
    assert!(red.bold);

    let plain = snapshot
      .rows
      .iter()
      .flatten()
      .find(|run| run.text.contains("plain"))
      .expect("恢复的历史里应有普通文本");
    assert_eq!(plain.foreground, scheme.foreground);
    assert!(!plain.bold);
  }

  /// 保留窗口跟随「滚动历史行数」（ADR-039 2026-11-25 修订）：写多少、读回
  /// 多少都由同一个上限决定；0 = 不写也不恢复。
  #[test]
  fn the_persisted_window_follows_the_history_limit() {
    let path = temp_path("window");
    let mut source = TerminalModel::new(20, 4);
    for index in 0..10 {
      source.advance(format!("line-{index}\r\n").as_bytes());
    }
    persist(&path, &source, 3).expect("写回滚");
    let saved = std::fs::read_to_string(&path).expect("读回滚");
    assert_eq!(saved.lines().count(), 4, "版本头 + 最近 3 条逻辑行：{}", saved);
    assert!(saved.contains("line-9"), "保留最新的行");
    assert!(!saved.contains("line-0"), "更早的行被窗口截掉");

    let (lines, _) = read(&path, 3).expect("应能读回");
    assert_eq!(lines.len(), 3, "读回同样按上限截断");

    // 0 = 不保留历史：不写盘、不恢复
    let zero = temp_path("window-zero");
    persist(&zero, &source, 0).expect("0 不写也不报错");
    assert!(!zero.exists(), "上限为 0 时不落盘");
    assert!(read(&path, 0).is_none(), "上限为 0 时不恢复");
  }

  /// 旧版纯文本文件没有版本头：按默认样式恢复，内容不丢。
  #[test]
  fn legacy_plain_text_files_still_restore() {
    let path = temp_path("legacy");
    std::fs::write(&path, "old output\nsecond line\n").expect("写旧格式");

    let mut restored = TerminalModel::new(40, 8);
    restore(&path, &mut restored, 100);
    let text = history_text(&mut restored);
    assert!(text.contains("old output"), "旧内容应恢复：{text:?}");
    assert!(text.contains("second line"), "旧内容应恢复：{text:?}");
  }

  /// 更高版本不按旧语义猜测：整份忽略，不把 JSON 当纯文本回显。
  #[test]
  fn newer_versions_are_ignored() {
    let path = temp_path("newer");
    std::fs::write(&path, "#zhimaterm-scrollback v99\n[[{\"text\":\"future\"}]]\n").expect("写未来版本");

    let mut restored = TerminalModel::new(40, 8);
    restore(&path, &mut restored, 100);
    assert_eq!(restored.snapshot().history_size, 0);
    assert!(restored.snapshot().rendered_text().trim().is_empty());
  }

  /// 单行损坏只丢那一行，其他历史照常恢复。
  #[test]
  fn corrupt_lines_are_skipped() {
    let path = temp_path("corrupt");
    std::fs::write(&path, "#zhimaterm-scrollback v2\n[{\"text\":\"good\"}]\nnot-json\n").expect("写损坏文件");

    let mut restored = TerminalModel::new(40, 8);
    restore(&path, &mut restored, 100);
    let text = history_text(&mut restored);
    assert!(text.contains("good"), "好行应恢复：{text:?}");
    assert!(!text.contains("not-json"), "坏行不应回显：{text:?}");
  }

  /// 文件名解析四分区：正常文件、半写完的 tmp 孤儿、非数字编号、无关文件。
  #[test]
  fn session_numbers_come_from_log_and_orphan_temp_names() {
    assert_eq!(session_number_of("3.log"), Some(3));
    assert_eq!(session_number_of("3.log.tmp"), Some(3), "半写完的孤儿同样按编号清理");
    assert_eq!(session_number_of("x.log"), None, "编号必须是数字");
    assert_eq!(session_number_of("notes.txt"), None);
  }
}
