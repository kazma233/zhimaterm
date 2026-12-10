//! 复用 `assets/icons` 下的单色 SVG（与 GPUI 基线同一套资产）。
//!
//! nsh 的 `svg()` 把 `currentColor` 解析为元素文字色，资产根节点写
//! `fill="currentColor"` 后即可随主题前景色变化；不要在调用处另做染色。
//! 终端品牌（Ghostty/Alacritty）是彩色整图，按原色绘制，不走单色染色。

pub const LOCAL: &str = include_str!("../assets/icons/local.svg");
pub const SSH: &str = include_str!("../assets/icons/ssh.svg");
pub const SETTINGS: &str = include_str!("../assets/icons/settings.svg");
pub const SHORTCUTS: &str = include_str!("../assets/icons/shortcuts.svg");
pub const CLOSE: &str = include_str!("../assets/icons/close.svg");
pub const ARROW_UP: &str = include_str!("../assets/icons/arrow-up.svg");
pub const REFRESH: &str = include_str!("../assets/icons/refresh.svg");
pub const HISTORY: &str = include_str!("../assets/icons/history.svg");
pub const PLUS: &str = include_str!("../assets/icons/plus.svg");
pub const UPLOAD: &str = include_str!("../assets/icons/upload.svg");
pub const CHEVRON_DOWN: &str = include_str!("../assets/icons/chevron-down.svg");
pub const CHEVRON_UP: &str = include_str!("../assets/icons/chevron-up.svg");
pub const CHEVRON_RIGHT: &str = include_str!("../assets/icons/chevron-right.svg");
pub const TREE_ELBOW: &str = include_str!("../assets/icons/tree-elbow.svg");
pub const DOT: &str = include_str!("../assets/icons/dot.svg");
pub const BELL: &str = include_str!("../assets/icons/bell.svg");
pub const SYMLINK: &str = include_str!("../assets/icons/symlink.svg");

/// 终端核心品牌图是彩色整图（带渐变/描边），按原色绘制，不做单色染色。
pub const ALACRITTY: &str = include_str!("../assets/icons/alacritty.svg");
pub const GHOSTTY: &str = include_str!("../assets/icons/ghostty.svg");
