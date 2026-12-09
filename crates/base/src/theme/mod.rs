//! 主题数据：终端配色方案、内置主题表与界面 token 推导。
//!
//! 一套主题 = 终端配色方案（[`ColorScheme`]：前景/背景/光标 + 16 ANSI 色），
//! 界面颜色由方案推导（见 [`derive`]）。这里只有纯数据，不持有进程级状态、
//! 不依赖 UI 框架（ADR-072）：当前主题的进程状态与 nsh token 映射住在
//! `crates/ui`，活动会话的配色由 app 层推给 worker。

pub mod builtins;
pub mod derive;

pub use derive::{UiTokens, derive_tokens, readable_on};

/// 未选择主题时生效的名字。
pub const DEFAULT_THEME_NAME: &str = "Default";

/// 终端配色方案：唯一需要主题作者给出的数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorScheme {
  pub foreground: u32,
  pub background: u32,
  pub cursor: u32,
  /// 16 个 ANSI 色：0..8 normal，8..16 bright。
  pub ansi: [u32; 16],
  /// 选区底色。绘制维持反相（对比度在任何主题下成立），此槽位保留。
  pub selection: u32,
  /// 界面强调色。None = 回落 ANSI 亮青。
  pub ui_accent: Option<u32>,
}

impl ColorScheme {
  /// 背景比前景暗即为深色方案：界面分层方向与文字梯度的唯一分岔。
  pub fn is_dark(&self) -> bool {
    derive::luminance(self.background) < derive::luminance(self.foreground)
  }
}

/// 一套内置主题：方案 + 可选的手调界面 token。
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
  pub name: &'static str,
  pub scheme: ColorScheme,
  /// 手调 token 是内置主题的观感基准（Default 与历史硬编码逐值一致）；
  /// None = 界面颜色全走推导。
  pub ui: Option<UiTokens>,
}

impl Theme {
  pub fn tokens(&self) -> UiTokens {
    self.ui.clone().unwrap_or_else(|| derive_tokens(&self.scheme))
  }
}

/// 按名字查内置主题。
pub fn builtin(name: &str) -> Option<&'static Theme> {
  builtins::ALL.iter().find(|theme| theme.name == name)
}

pub fn default_theme() -> &'static Theme {
  builtin(DEFAULT_THEME_NAME).expect("默认主题必须在内置表里")
}

/// 下拉列表的顺序：按主题名字母序。
pub fn builtin_names_sorted() -> Vec<&'static str> {
  let mut names = builtins::ALL.iter().map(|theme| theme.name).collect::<Vec<_>>();
  names.sort_unstable();
  names
}

#[cfg(test)]
mod tests {
  use super::{DEFAULT_THEME_NAME, builtin, builtin_names_sorted, default_theme};

  #[test]
  fn default_theme_is_resolvable_by_name() {
    let theme = default_theme();
    assert_eq!(theme.name, DEFAULT_THEME_NAME);
    assert_eq!(builtin(DEFAULT_THEME_NAME), Some(theme));
  }

  #[test]
  fn unknown_names_resolve_to_none() {
    assert!(builtin("no-such-theme").is_none());
  }

  #[test]
  fn builtin_names_are_sorted_for_the_picker() {
    let names = builtin_names_sorted();
    assert_eq!(names.len(), super::builtins::ALL.len());
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
  }

  #[test]
  fn schemes_cover_light_and_dark() {
    let mut has_dark = false;
    let mut has_light = false;
    for theme in super::builtins::ALL {
      if theme.scheme.is_dark() {
        has_dark = true;
      } else {
        has_light = true;
      }
    }
    assert!(has_dark && has_light);
  }
}
