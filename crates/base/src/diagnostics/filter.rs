//! 过滤：级别 × 通道两轴（ADR-075 §2 / §3）。
//!
//! 一条指令是 `target=级别` 或裸 `级别`；target 按 `::` 路径段前缀匹配，
//! 多条命中取最长。环境指令启动时读一次；运行时覆盖只针对单个 target，
//! 盖过环境指令，撤掉即回落。

use std::sync::RwLock;

use log::{Level, LevelFilter};

pub(super) const LEVEL_ENV: &str = "ZHIMATERM_LOG";
/// 过滤配置自身的落点：启动时的生效配置与写坏的指令都写在这里。
pub(super) const DIAGNOSTICS_TARGET: &str = "zhimaterm_diagnostics";
/// 没有任何指令时的默认级别；非法指令也按它兜底（ADR-068 §2）。
const DEFAULT_LEVEL: LevelFilter = LevelFilter::Info;

/// 一条 `target=级别` 指令；裸级别没有 target，是其余 target 的默认。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Directive {
  target: Option<String>,
  level: LevelFilter,
}

/// 解析结果：指令表，加上被按默认级别兜底的原始指令（启动时逐条告警）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Parsed {
  directives: Vec<Directive>,
  pub(super) invalid: Vec<String>,
}

fn parse_level(value: &str) -> Option<LevelFilter> {
  match value.trim().to_ascii_lowercase().as_str() {
    "off" => Some(LevelFilter::Off),
    "error" => Some(LevelFilter::Error),
    "warn" | "warning" => Some(LevelFilter::Warn),
    "info" => Some(LevelFilter::Info),
    "debug" => Some(LevelFilter::Debug),
    "trace" => Some(LevelFilter::Trace),
    _ => None,
  }
}

pub(super) fn parse(spec: &str) -> Parsed {
  let mut parsed = Parsed::default();
  for raw in spec.split(',') {
    let item = raw.trim();
    if item.is_empty() {
      continue;
    }
    let (target, level) = match item.split_once('=') {
      Some((target, level)) => {
        // `=debug` 没有 target：当作裸级别，不另造一种失败形态
        let target = (!target.trim().is_empty()).then(|| target.trim().to_owned());
        (target, level)
      }
      None => (None, item),
    };
    let level = parse_level(level).unwrap_or_else(|| {
      parsed.invalid.push(item.to_owned());
      DEFAULT_LEVEL
    });
    parsed.directives.push(Directive { target, level });
  }
  parsed
}

pub(super) fn from_env() -> Parsed {
  // 非 Unicode 的取值视同未设置：环境变量不是用户手编的配置文件
  std::env::var(LEVEL_ENV).map(|spec| parse(&spec)).unwrap_or_default()
}

/// 指令的 target 命中记录的 target：完全相同，或是它下面的一层路径。
fn matches_target(target: &str, directive: &str) -> bool {
  target
    .strip_prefix(directive)
    .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

#[derive(Default)]
struct State {
  /// 裸级别指令，多次出现取最后一条
  default: Option<LevelFilter>,
  /// `target=级别` 指令
  targets: Vec<Directive>,
  /// 运行时覆盖：盖过环境指令，撤掉即回落
  runtime: Vec<Directive>,
}

/// 进程内的过滤表：logger 与运行时覆盖共用同一份。
#[derive(Default)]
pub(super) struct Filter {
  state: RwLock<State>,
}

impl Filter {
  /// 按启动来源重设：默认级别与环境指令来自这一次的解析，运行时覆盖清空。
  pub(super) fn reset(&self, parsed: Parsed) {
    let mut state = self.state.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    *state = State::default();
    for Directive { target, level } in parsed.directives {
      match target {
        Some(_) => state.targets.push(Directive { target, level }),
        None => state.default = Some(level),
      }
    }
  }

  pub(super) fn allows(&self, level: Level, target: &str) -> bool {
    let state = self.state.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    level <= level_for(&state, target)
  }

  /// 运行时覆盖单个 target：`Some` 盖过环境指令，`None` 撤掉覆盖。
  pub(super) fn set_target_level(&self, target: &str, level: Option<LevelFilter>) {
    let mut state = self.state.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    state
      .runtime
      .retain(|directive| directive.target.as_deref() != Some(target));
    if let Some(level) = level {
      state.runtime.push(Directive {
        target: Some(target.to_owned()),
        level,
      });
    }
  }

  /// `log` 的全局 max level 必须放到最宽的指令：门面先按它短路，放窄了
  /// 单独调宽的 target 永远到不了这里。
  pub(super) fn max_level(&self) -> LevelFilter {
    let state = self.state.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    state
      .targets
      .iter()
      .chain(&state.runtime)
      .map(|directive| directive.level)
      .fold(state.default.unwrap_or(DEFAULT_LEVEL), std::cmp::max)
  }

  /// 生效配置的可读形式：启动时写进日志，事后看文件就知道当时放了什么进来。
  pub(super) fn describe(&self) -> String {
    let state = self.state.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut out = format!("default={}", state.default.unwrap_or(DEFAULT_LEVEL));
    let directives: Vec<String> = state
      .targets
      .iter()
      .chain(&state.runtime)
      .map(|directive| format!("{}={}", directive.target.as_deref().unwrap_or("-"), directive.level))
      .collect();
    if !directives.is_empty() {
      out.push_str(" targets=");
      out.push_str(&directives.join(","));
    }
    out
  }
}

fn level_for(state: &State, target: &str) -> LevelFilter {
  let mut level = state.default.unwrap_or(DEFAULT_LEVEL);
  let mut matched = 0;
  for directive in &state.targets {
    let Some(candidate) = directive.target.as_deref() else {
      continue;
    };
    if matches_target(target, candidate) && candidate.len() >= matched {
      level = directive.level;
      matched = candidate.len();
    }
  }
  for directive in &state.runtime {
    if directive
      .target
      .as_deref()
      .is_some_and(|candidate| matches_target(target, candidate))
    {
      return directive.level;
    }
  }
  level
}

#[cfg(test)]
mod tests {
  use super::*;

  fn from_spec(spec: &str) -> Filter {
    let filter = Filter::default();
    filter.reset(parse(spec));
    filter
  }

  #[test]
  fn levels_parse_case_insensitively() {
    assert_eq!(parse_level("off"), Some(LevelFilter::Off));
    assert_eq!(parse_level("WARN"), Some(LevelFilter::Warn));
    assert_eq!(parse_level("warning"), Some(LevelFilter::Warn));
    assert_eq!(parse_level("info"), Some(LevelFilter::Info));
    assert_eq!(parse_level("trace"), Some(LevelFilter::Trace));
    assert_eq!(parse_level("nonsense"), None);
  }

  #[test]
  fn a_bare_level_is_the_default_and_target_levels_stay_scoped() {
    assert!(
      parse("debug,zhimaterm_session=info,zhimaterm_trace=debug")
        .invalid
        .is_empty(),
      "合法指令不告警"
    );
    let filter = from_spec("debug,zhimaterm_session=info,zhimaterm_trace=debug");
    assert!(filter.allows(Level::Debug, "gpui"), "裸级别管其余 target");
    assert!(
      !filter.allows(Level::Debug, "zhimaterm_session"),
      "target 指令盖过裸级别"
    );
    assert!(filter.allows(Level::Info, "zhimaterm_session"));
    assert!(
      !filter.allows(Level::Debug, "zhimaterm_session::worker"),
      "前缀匹配到下一层路径"
    );
    assert!(filter.allows(Level::Debug, "zhimaterm_trace"));
  }

  #[test]
  fn target_directives_match_by_path_prefix_longest_first() {
    // 不以 `::` 为界的开头不算命中：`zhimaterm_session` 管不到 `zhimaterm_session_extra`
    let strict = from_spec("error,zhimaterm_session=warn");
    assert!(strict.allows(Level::Error, "zhimaterm_session_extra"));
    assert!(!strict.allows(Level::Info, "zhimaterm_session_extra"));

    let nested = from_spec("error,zhimaterm_session=warn,zhimaterm_session::worker=debug");
    assert!(
      nested.allows(Level::Debug, "zhimaterm_session::worker::loop"),
      "多条命中取最长"
    );
    assert!(
      nested.allows(Level::Warn, "zhimaterm_session::reconnect"),
      "短前缀继续管其余子路径"
    );
    assert!(!nested.allows(Level::Info, "zhimaterm_session::reconnect"));
  }

  #[test]
  fn the_last_bare_level_wins() {
    assert!(from_spec("error,info").allows(Level::Info, "gpui"));
  }

  #[test]
  fn invalid_levels_fall_back_to_info_and_are_reported() {
    let parsed = parse("debug,nonsense,zhimaterm_trace=bogus");
    assert_eq!(parsed.invalid, vec!["nonsense", "zhimaterm_trace=bogus"]);
    let filter = Filter::default();
    filter.reset(parsed);
    assert!(!filter.allows(Level::Debug, "gpui"), "写坏的裸级别把默认拉回 info");
    assert!(
      filter.allows(Level::Info, "zhimaterm_trace"),
      "写坏的 target 级别按 info 生效"
    );
  }

  #[test]
  fn a_targetless_directive_is_a_bare_level() {
    let parsed = parse("=debug");
    assert!(parsed.invalid.is_empty());
    assert!(from_spec("=debug").allows(Level::Debug, "gpui"));
  }

  #[test]
  fn empty_and_blank_specs_keep_the_default() {
    for spec in ["", " , ,"] {
      let parsed = parse(spec);
      assert!(parsed.directives.is_empty() && parsed.invalid.is_empty(), "{spec:?}");
    }
    assert!(!from_spec("").allows(Level::Debug, "gpui"));
    assert!(from_spec("").allows(Level::Info, "gpui"));
  }

  #[test]
  fn runtime_override_wins_and_clearing_falls_back() {
    let filter = from_spec("warn,zhimaterm_trace=off");
    assert!(!filter.allows(Level::Info, "zhimaterm_trace"));

    filter.set_target_level("zhimaterm_trace", Some(LevelFilter::Debug));
    assert!(filter.allows(Level::Debug, "zhimaterm_trace"), "运行时覆盖盖过环境指令");
    assert!(!filter.allows(Level::Info, "gpui"), "其余 target 不受影响");
    assert_eq!(filter.max_level(), LevelFilter::Debug);

    filter.set_target_level("zhimaterm_trace", None);
    assert!(
      !filter.allows(Level::Debug, "zhimaterm_trace"),
      "撤掉覆盖回落到环境指令"
    );
    assert_eq!(filter.max_level(), LevelFilter::Warn);
  }

  #[test]
  fn resetting_replaces_directives_and_clears_runtime_overrides() {
    let filter = from_spec("zhimaterm_trace=debug");
    filter.set_target_level("gpui", Some(LevelFilter::Trace));
    filter.reset(parse("error"));
    assert!(!filter.allows(Level::Warn, "gpui"), "运行时覆盖随重设清空");
    assert!(!filter.allows(Level::Debug, "zhimaterm_trace"), "旧的环境指令被替换");
    assert_eq!(filter.max_level(), LevelFilter::Error);
  }

  #[test]
  fn max_level_follows_the_most_verbose_directive() {
    assert_eq!(Filter::default().max_level(), DEFAULT_LEVEL);
    assert_eq!(
      from_spec("error,zhimaterm_session=debug").max_level(),
      LevelFilter::Debug
    );
    assert_eq!(from_spec("trace").max_level(), LevelFilter::Trace);
    assert_eq!(from_spec("off").max_level(), LevelFilter::Off);
  }

  #[test]
  fn describe_lists_the_effective_configuration() {
    assert_eq!(Filter::default().describe(), "default=INFO");
    let filter = from_spec("warn,zhimaterm_session=debug");
    filter.set_target_level("zhimaterm_trace", Some(LevelFilter::Debug));
    assert_eq!(
      filter.describe(),
      "default=WARN targets=zhimaterm_session=DEBUG,zhimaterm_trace=DEBUG"
    );
  }
}
