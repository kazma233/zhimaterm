//! 系统字体候选：目录扫描给出家族，nsh 文本引擎实测步进复核等宽。
//!
//! nsh 0.8 没有公开「枚举系统字体」接口；fontdb 负责从系统字体目录读出
//! 家族，等宽与否仍以实际步进为准（字体元数据可能写错，与 GPUI 基线同一
//! 判据）。结果进程内缓存：字体安装在运行期极少变化，设置页反复打开不应
//! 重复扫描目录。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use zhimaterm_base::font::FONT_PRIORITY;

/// 等宽探测的两组字符：窄/宽各一组，按整串宽度换算步进比较。
const NARROW_PROBE: &str = "iiiiiiiiii";
const WIDE_PROBE: &str = "WWWWWWWWWW";
/// 步进一致判定误差：只吸收浮点噪声；比例字体两组字符的步进差远大于此。
const MONO_PROBE_TOLERANCE: f32 = 0.01;
/// 探测字号：与终端默认字号一致，量的是实际渲染会用的那个字号。
const PROBE_SIZE: f32 = 13.0;

/// 设置页的两份字体候选。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontCandidates {
  /// 已安装的等宽字体家族，优先名单在前，其余按名字排序。
  pub terminal: Vec<String>,
  /// 全部已安装字体家族，按名字大小写不敏感排序。
  pub ui: Vec<String>,
}

/// 进程内缓存的字体候选；首次调用扫描字体目录并实测等宽。
pub fn candidates() -> &'static FontCandidates {
  static CACHE: OnceLock<FontCandidates> = OnceLock::new();
  CACHE.get_or_init(build)
}

fn build() -> FontCandidates {
  let families = installed_families();
  let mut ui: Vec<String> = families.iter().map(|family| family.name.clone()).collect();
  ui.sort_by_key(|name| name.to_lowercase());
  let terminal = order_by_priority(
    families
      .iter()
      .filter(|family| family.monospaced || is_priority(&family.name))
      .filter(|family| family_is_monospace(&family.name))
      .map(|family| family.name.clone())
      .collect(),
  );
  FontCandidates { terminal, ui }
}

struct InstalledFamily {
  name: String,
  monospaced: bool,
}

/// 字体目录里的家族：同名面折叠成一个，任一面声明等宽即视为等宽。
fn installed_families() -> Vec<InstalledFamily> {
  let mut database = fontdb::Database::new();
  database.load_system_fonts();
  let mut families: BTreeMap<String, bool> = BTreeMap::new();
  for face in database.faces() {
    let Some((name, _)) = face.families.first() else {
      continue;
    };
    let name = name.trim();
    if name.is_empty() {
      continue;
    }
    let monospaced = families.entry(name.to_owned()).or_insert(false);
    *monospaced = *monospaced || face.monospaced;
  }
  families
    .into_iter()
    .map(|(name, monospaced)| InstalledFamily { name, monospaced })
    .collect()
}

fn is_priority(family: &str) -> bool {
  FONT_PRIORITY
    .iter()
    .any(|preferred| preferred.eq_ignore_ascii_case(family))
}

/// 实测一个家族是否等宽：窄/宽两组字符的每字符步进必须一致。
fn family_is_monospace(family: &str) -> bool {
  let font = format!("{PROBE_SIZE}px {}", nsh_core::css_font_families(family));
  let narrow = nsh_core::element::measure_text(&font, NARROW_PROBE).0 / NARROW_PROBE.chars().count() as f32;
  let wide = nsh_core::element::measure_text(&font, WIDE_PROBE).0 / WIDE_PROBE.chars().count() as f32;
  probe_widths_agree(&[narrow, wide])
}

/// 探测步进是否一致：不足两个可比字符不算证据。
fn probe_widths_agree(widths: &[f32]) -> bool {
  widths.len() >= 2
    && widths
      .iter()
      .all(|width| (width - widths[0]).abs() < MONO_PROBE_TOLERANCE)
}

/// 优先名单内按名单顺序在前，名单外按名字大小写不敏感排序。
/// 两次稳定排序：先按名排，再按优先级排，同级保持字母序。
fn order_by_priority(mut families: Vec<String>) -> Vec<String> {
  families.sort_by_key(|family| family.to_lowercase());
  families.sort_by_key(|family| {
    FONT_PRIORITY
      .iter()
      .position(|preferred| preferred.eq_ignore_ascii_case(family))
      .unwrap_or(usize::MAX)
  });
  families
}

#[cfg(test)]
mod tests {
  use super::{order_by_priority, probe_widths_agree};

  #[test]
  fn probe_widths_agree_rejects_partial_evidence() {
    assert!(!probe_widths_agree(&[]));
    assert!(!probe_widths_agree(&[7.8]));
    assert!(probe_widths_agree(&[7.8, 7.8]));
    assert!(!probe_widths_agree(&[7.8, 9.1]));
  }

  #[test]
  fn priority_families_come_first_and_the_rest_stay_alphabetical() {
    let ordered = order_by_priority(vec![
      "Zed Mono".to_owned(),
      "Consolas".to_owned(),
      "Alpha Mono".to_owned(),
      "Menlo".to_owned(),
    ]);
    assert_eq!(ordered, ["Menlo", "Consolas", "Alpha Mono", "Zed Mono"]);
  }
}
