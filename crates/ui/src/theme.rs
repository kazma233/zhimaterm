//! 当前主题的进程状态与 nsh 设计 token 映射。
//!
//! `zhimaterm-base` 只给纯数据（配色方案与界面 token）；这里把选中的内置主题
//! 变成 nsh 的 `Tokens`（终端默认前景/背景、字体等由框架组件读取），并把
//! `UiTokens` 放进 nsh 的全局 signal 供本 crate 的组件响应式读取。
//! 主题切换的唯一写入方是 [`apply`]（ADR-072）。

use nsh_core::{element::set_tokens, prelude::*};
use zhimaterm_base::theme::{ColorScheme, UiTokens, builtin, builtin_names_sorted, default_theme, derive_tokens};

/// 当前主题：名字、终端配色与界面 token 一起变，读取它即订阅切换。
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentTheme {
  pub name: &'static str,
  pub scheme: ColorScheme,
  pub tokens: UiTokens,
}

impl Default for CurrentTheme {
  fn default() -> Self {
    let theme = default_theme();
    Self {
      name: theme.name,
      scheme: theme.scheme,
      tokens: theme.tokens(),
    }
  }
}

/// 当前主题的全局 signal。
pub fn current() -> Signal<CurrentTheme> {
  global::<CurrentTheme>()
}

/// 界面 token：组件里读它拿颜色。
pub fn tokens() -> UiTokens {
  current().get().tokens
}

/// 终端配色方案：建会话时推给 worker。
pub fn scheme() -> ColorScheme {
  current().get().scheme
}

/// 当前主题名。
pub fn name() -> &'static str {
  current().get().name
}

/// 可选主题名（字母序）。
pub fn names() -> Vec<&'static str> {
  builtin_names_sorted()
}

/// 切换主题并同步 nsh 的设计 token。`font_mono` / `font_sans` 来自设置，
/// 决定终端与界面文字家族。
pub fn apply(name: &str, font_mono: Option<&str>, font_sans: Option<&str>) {
  let theme = builtin(name).unwrap_or_else(default_theme);
  let tokens = theme.tokens();
  current().set(CurrentTheme {
    name: theme.name,
    scheme: theme.scheme,
    tokens: tokens.clone(),
  });
  // 内置主题是一套固定观感：原生控件与窗口 chrome 也要跟随，而不是随系统明暗。
  set_color_scheme(if theme.scheme.is_dark() {
    Appearance::Dark
  } else {
    Appearance::Light
  });
  let json = theme_json(&tokens, font_mono, font_sans);
  match nsh_base::tokens_of(Some(&json)) {
    Ok(tokens) => set_tokens(tokens),
    Err(error) => {
      // 内置主题的映射必须始终可解析；失败时保留 nsh 默认 token 并留下诊断。
      log::warn!(target: "zhimaterm_ui", "theme.tokens_failed theme={name} error={error}");
    }
  }
}

/// 按当前设置重新应用主题（字体/字号变化后调用）。
pub fn reapply(font_mono: Option<&str>, font_sans: Option<&str>) {
  apply(name(), font_mono, font_sans);
}

/// 主题推导的界面 token（还没进全局时的快照，测试与启动默认值用）。
pub fn derived(name: &str) -> UiTokens {
  builtin(name)
    .map(|theme| theme.tokens())
    .unwrap_or_else(|| derive_tokens(&default_theme().scheme))
}

fn hex(color: u32) -> String {
  if color > 0x00ff_ffff {
    format!("#{color:08x}")
  } else {
    format!("#{:06x}", color & 0x00ff_ffff)
  }
}

fn font(name: Option<&str>, fallback: &str) -> String {
  let name = name.map(str::trim).filter(|name| !name.is_empty()).unwrap_or(fallback);
  serde_json::to_string(name).expect("encoding a string as JSON cannot fail")
}

/// 内置主题 → nsh 的 shadcn token 文件（`cssVars`）。颜色同时写进 light 与
/// dark：内置主题是一套固定观感，不跟随系统明暗。
fn theme_json(tokens: &UiTokens, font_mono: Option<&str>, font_sans: Option<&str>) -> String {
  let colors = [
    ("background", tokens.bg_root),
    ("foreground", tokens.fg),
    ("card", tokens.bg_panel),
    ("card-foreground", tokens.fg),
    ("popover", tokens.bg_focus),
    ("popover-foreground", tokens.fg),
    ("primary", tokens.bg_accent),
    ("primary-foreground", tokens.fg_on_accent),
    ("secondary", tokens.bg_row),
    ("secondary-foreground", tokens.fg),
    ("muted", tokens.bg_row),
    ("muted-foreground", tokens.fg_muted),
    ("accent", tokens.bg_hover),
    ("accent-foreground", tokens.fg),
    ("destructive", tokens.bg_danger),
    ("destructive-foreground", tokens.fg_on_danger),
    ("success", tokens.bg_success),
    ("success-foreground", tokens.fg_on_success),
    ("warning", tokens.bg_warn),
    ("warning-foreground", tokens.fg_on_warn),
    ("border", tokens.border_default),
    ("input", tokens.border_control),
    ("ring", tokens.border_focus),
    ("sidebar", tokens.bg_panel),
    ("sidebar-foreground", tokens.fg),
    ("sidebar-primary", tokens.bg_accent),
    ("sidebar-primary-foreground", tokens.fg_on_accent),
    ("sidebar-accent", tokens.bg_hover),
    ("sidebar-accent-foreground", tokens.fg),
    ("sidebar-border", tokens.border_subtle),
    ("sidebar-ring", tokens.border_focus),
    ("selection", tokens.input_selection),
    ("chart-1", tokens.accent),
    ("chart-2", tokens.success),
    ("chart-3", tokens.warn),
    ("chart-4", tokens.danger),
    ("chart-5", tokens.fg_secondary),
  ];
  let mut light = String::new();
  let mut dark = String::new();
  for (index, (name, value)) in colors.iter().enumerate() {
    if index > 0 {
      light.push(',');
      dark.push(',');
    }
    light.push_str(&format!("\"{name}\":\"{}\"", hex(*value)));
    dark.push_str(&format!("\"{name}\":\"{}\"", hex(*value)));
  }
  // nsh-ui 的种子与官方 Button 尺寸 token 必须和 ADR-074 同一口径；
  // 内建控件仍读 ui::scale，官方控件由这层投影跟齐，避免两套密度。
  let sizes = [
    ("control-height", crate::scale::CONTROL_MD),
    ("button-height-xs", crate::scale::CONTROL_XS),
    ("button-height-xs-touch", 32.0),
    ("button-height-sm", crate::scale::CONTROL_SM),
    ("button-height-sm-touch", 36.0),
    ("button-height-md", crate::scale::CONTROL_MD),
    ("button-height-md-touch", 40.0),
    ("button-padding-x-xs", 4.0),
    ("button-padding-x-sm", 6.0),
    ("button-padding-x-md", 8.0),
    ("button-with-icon-padding-x-reduction-xs", 0.0),
    ("button-with-icon-padding-x-reduction-sm", 0.0),
    ("button-with-icon-padding-x-reduction-md", 0.0),
    ("text-control", 12.0),
    ("text-control-xs", 11.0),
    ("text-control-sm", 12.0),
    ("text-control-md", 12.0),
  ];
  let mut theme = String::new();
  for (index, (name, value)) in sizes.iter().enumerate() {
    if index > 0 {
      theme.push(',');
    }
    theme.push_str(&format!("\"{name}\":\"{value}px\""));
  }
  format!(
    "{{\"cssVars\":{{\"theme\":{{\"radius\":\"5px\",\"radius-sm\":\"3px\",\"radius-lg\":\"8px\",\"font-sans\":{},\"font-mono\":{},{theme}}},\"light\":{{{light}}},\"dark\":{{{dark}}}}}}}",
    font(font_sans, "system-ui"),
    font(font_mono, "monospace"),
  )
}

#[cfg(test)]
mod tests {
  use super::{derived, hex, theme_json};
  use crate::scale::{CONTROL_MD, CONTROL_SM, CONTROL_XS};
  use zhimaterm_base::theme::default_theme;

  #[test]
  fn every_builtin_theme_maps_to_readable_tokens() {
    for name in zhimaterm_base::theme::builtin_names_sorted() {
      let tokens = derived(name);
      assert_ne!(tokens.fg, tokens.bg_root, "{name}");
    }
  }

  #[test]
  fn the_mapping_is_a_parseable_nsh_theme() {
    let json = theme_json(&default_theme().tokens(), Some("Menlo"), Some("system-ui"));
    let tokens = nsh_base::tokens_of(Some(&json)).expect("mapping parses");
    assert!(tokens.color("background").is_some());
    assert!(tokens.color("sidebar").is_some());
    assert_eq!(tokens.font("font-mono").map(|f| f.as_ref()), Some("Menlo"));
    assert_eq!(tokens.number("radius"), Some(5.0));
    assert_eq!(tokens.number("radius-sm"), Some(3.0));
    assert_eq!(tokens.number("radius-lg"), Some(8.0));
  }

  #[test]
  fn font_names_are_json_encoded_without_breaking_the_token_document() {
    let name = "Font with \"quotes\", a \\backslash\nand a newline";
    let json = theme_json(&default_theme().tokens(), Some(name), Some(name));
    let tokens = nsh_base::tokens_of(Some(&json)).expect("mapping parses despite control characters");
    assert_eq!(tokens.font("font-mono").map(|font| font.as_ref()), Some(name));
    assert_eq!(tokens.font("font-sans").map(|font| font.as_ref()), Some(name));
  }

  #[test]
  fn compact_size_bundles_map_to_nsh_tokens() {
    let json = theme_json(&default_theme().tokens(), Some("Menlo"), Some("system-ui"));
    let tokens = nsh_base::tokens_of(Some(&json)).expect("mapping parses");
    for (name, expected) in [
      ("control-height", CONTROL_MD),
      ("button-height-xs", CONTROL_XS),
      ("button-height-sm", CONTROL_SM),
      ("button-height-md", CONTROL_MD),
      ("button-padding-x-xs", 4.0),
      ("button-padding-x-sm", 6.0),
      ("button-padding-x-md", 8.0),
      ("text-control", 12.0),
      ("text-control-xs", 11.0),
    ] {
      assert_eq!(tokens.number(name), Some(expected), "{name}");
    }

    for (token, expected) in [
      (nsh_ui::theme::semantic::CONTROL_HEIGHT_XS, CONTROL_XS),
      (nsh_ui::theme::semantic::CONTROL_HEIGHT_SM, CONTROL_SM),
      (nsh_ui::theme::semantic::CONTROL_HEIGHT_MD, CONTROL_MD),
    ] {
      let resolved = nsh_ui::theme::resolve_number_in(&tokens, &[], true, token);
      assert_eq!(resolved, expected, "nsh-ui {}", token.name());
    }
  }

  #[test]
  fn every_builtin_theme_maps_every_token_nsh_reads() {
    for name in zhimaterm_base::theme::builtin_names_sorted() {
      let theme = zhimaterm_base::theme::builtin(name).expect("builtin theme");
      let json = theme_json(&theme.tokens(), Some("Menlo"), Some("system-ui"));
      let tokens = nsh_base::tokens_of(Some(&json)).expect("mapping parses");
      for key in [
        "background",
        "foreground",
        "primary",
        "primary-foreground",
        "destructive",
        "destructive-foreground",
        "success",
        "success-foreground",
        "warning",
        "warning-foreground",
        "sidebar-primary",
        "sidebar-primary-foreground",
        "selection",
        "chart-1",
        "chart-2",
        "chart-3",
        "chart-4",
        "chart-5",
      ] {
        assert!(tokens.color(key).is_some(), "{name} misses {key}");
      }
    }
  }

  #[test]
  fn alpha_tokens_keep_their_alpha() {
    assert_eq!(hex(0x8bd5ca30), "#8bd5ca30");
    assert_eq!(hex(0x101418), "#101418");
  }

  #[test]
  fn every_builtin_theme_keeps_destructive_buttons_and_selected_chips_readable() {
    use nsh_ui::components::button::{BUTTON_DESTRUCTIVE, BUTTON_DESTRUCTIVE_FOREGROUND, BUTTON_DESTRUCTIVE_HOVER};
    use nsh_ui::theme::semantic::{BACKGROUND, DESTRUCTIVE, DESTRUCTIVE_FOREGROUND};

    for name in zhimaterm_base::theme::builtin_names_sorted() {
      let theme = zhimaterm_base::theme::builtin(name).expect("builtin theme");
      let ui = theme.tokens();
      let parsed = nsh_base::tokens_of(Some(&theme_json(&ui, None, None))).expect("mapping parses");
      let dark = theme.scheme.is_dark();
      let resolve = |token| {
        let color = nsh_ui::theme::resolve_color_in(&parsed, &[], true, token);
        if dark { color.dark } else { color.light }
      };

      assert_eq!(
        resolve(DESTRUCTIVE),
        nsh_core::color::rgb(ui.bg_danger).to_hsla(),
        "{name}: destructive 必须是 bg_danger"
      );
      assert_eq!(
        resolve(DESTRUCTIVE_FOREGROUND),
        nsh_core::color::rgb(ui.fg_on_danger).to_hsla(),
        "{name}: destructive-foreground 必须是 fg_on_danger"
      );

      let surface = resolve(BACKGROUND);
      for fill in [BUTTON_DESTRUCTIVE, BUTTON_DESTRUCTIVE_HOVER] {
        let painted = surface.blend(resolve(fill));
        let text = painted.blend(resolve(BUTTON_DESTRUCTIVE_FOREGROUND));
        let ratio = painted.contrast_ratio(text);
        assert!(
          ratio >= 4.5,
          "{name}: 危险按钮 {} 上的文字对比度 {ratio} < 4.5",
          fill.name()
        );
      }

      let chip_ratio = zhimaterm_base::theme::contrast_ratio(ui.bg_accent, ui.fg_on_accent);
      assert!(
        chip_ratio >= 4.5,
        "{name}: 选中 chip 的 fg_on_accent 对比度 {chip_ratio} < 4.5"
      );
    }
  }

  #[test]
  fn success_and_warning_tokens_follow_the_theme() {
    use nsh_ui::theme::semantic::{SUCCESS, WARNING};

    for name in zhimaterm_base::theme::builtin_names_sorted() {
      let theme = zhimaterm_base::theme::builtin(name).expect("builtin theme");
      let ui = theme.tokens();
      let parsed = nsh_base::tokens_of(Some(&theme_json(&ui, None, None))).expect("mapping parses");
      let dark = theme.scheme.is_dark();
      let resolve = |token| {
        let color = nsh_ui::theme::resolve_color_in(&parsed, &[], true, token);
        if dark { color.dark } else { color.light }
      };

      assert_eq!(
        resolve(SUCCESS),
        nsh_core::color::rgb(ui.bg_success).to_hsla(),
        "{name}: success 必须是 bg_success"
      );
      assert_eq!(
        resolve(WARNING),
        nsh_core::color::rgb(ui.bg_warn).to_hsla(),
        "{name}: warning 必须是 bg_warn"
      );
    }
  }
}
