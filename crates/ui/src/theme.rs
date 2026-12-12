//! 进程级主题状态与主题数据的 UI 侧门面（ADR-007 修订十四）。
//!
//! 主题的纯数据（[`ColorScheme`] / [`Theme`] / 内置表 / token 推导）在
//! [`zhimaterm_base::theme`]，终端与会话域直接消费那份纯数据；这里的唯一
//! 职责是把「当前生效主题」作为 gpui Global 提供给界面渲染：[`set_theme`]
//! 是唯一写入方，渲染从 [`tokens`] 读 token，活动会话由 app 层把
//! [`ColorScheme`] 推给 worker。

use std::sync::Arc;

use gpui::{App, Global};

pub use zhimaterm_base::theme::{
  ColorScheme, DEFAULT_THEME_NAME, Theme, UiTokens, builtin, builtin_names_sorted, default_theme, derive_tokens,
  readable_on,
};

/// 启动时装载主题。`name` 不在内置表里（设置被手改坏）就回落默认。
pub fn init(name: Option<&str>, cx: &mut App) {
  let theme = name.and_then(builtin).unwrap_or_else(default_theme).clone();
  let tokens = Arc::new(theme.tokens());
  cx.set_global(ThemeGlobal {
    theme: Arc::new(theme),
    tokens,
  });
}

/// 当前生效的主题。
pub fn current(cx: &App) -> Arc<Theme> {
  cx.global::<ThemeGlobal>().theme.clone()
}

/// 当前生效的界面 token。
pub fn tokens(cx: &App) -> Arc<UiTokens> {
  cx.global::<ThemeGlobal>().tokens.clone()
}

/// 切换主题：换全局引用并重推导 token。调用方负责刷新窗口、持久化设置
/// 和把新 [`ColorScheme`] 推给活动会话。
pub fn set_theme(theme: Arc<Theme>, cx: &mut App) {
  let tokens = Arc::new(theme.tokens());
  cx.set_global(ThemeGlobal { theme, tokens });
}

/// 进程级主题状态。渲染代码只读；写入只经 [`set_theme`]。
struct ThemeGlobal {
  theme: Arc<Theme>,
  tokens: Arc<UiTokens>,
}

impl Global for ThemeGlobal {}

#[cfg(test)]
mod tests {
  use super::{current, init, set_theme, tokens};
  use zhimaterm_base::theme::builtin;

  /// `set_theme` 后 token 与主题同步换掉：渲染读到的必须是同一代主题，
  /// 不能出现新配色配旧 token 的中间态。
  #[gpui::test]
  fn set_theme_swaps_tokens_with_the_theme(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      init(None, cx);
      let before = tokens(cx);
      let latte = builtin("Catppuccin Latte").expect("内置主题存在");
      set_theme(std::sync::Arc::new(latte.clone()), cx);
      let after = tokens(cx);
      assert!(!std::sync::Arc::ptr_eq(&before, &after), "token 必须换代");
      assert_eq!(current(cx).name, latte.name);
      assert_eq!(&*after, &latte.tokens());
    });
  }
}
