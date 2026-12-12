//! 跨业务的共享渲染件：消费领域层数据画界面，不定义业务规则。
//!
//! 与 `ui` 的分界：`ui` 是和终端无关、可被任何界面复用的组件（输入框、下拉、
//! canvas 注册辅助）；这里放的是有业务归属的渲染——网格绘制、会话画面、
//! SFTP 面板、分屏布局、外壳框架部件，以及从领域 crate 上移的业务专属视图
//! （探针面板、历史模态，ADR-007 修订十四）。各自的领域状态机在
//! `terminal`/`session`/`sftp`，这层只持有渲染侧状态（帧缓存、焦点、滚动
//! 位置），依赖方向一律自上而下。

pub mod gallery;
pub mod grid;
/// 操作记录模态（ADR-044）：数据模型在 `zhimaterm-recording`，这里只读渲染。
pub mod history;
/// 内嵌单色 SVG 图标（侧栏会话入口等 icon-only 控件共用）。
pub mod icons;
pub mod panes;
/// 本地探针面板（ADR-028）：探针机制在 `zhimaterm-local`，这里是消费方。
pub mod probe_panel;
pub mod run_panel;
pub mod session_notice;
pub mod session_state;
pub mod sftp_panel;
pub mod shell;
pub mod terminal_keys;
pub mod terminal_view;
pub mod theme_picker;
/// 窗口顶栏（ADR-057）：自绘标题栏的平台部分；内容装配在 app/render.rs。
pub mod title_bar;
/// WSL 管理页面（仅 Windows）：域数据全在 local，页面只是消费方。
#[cfg(windows)]
pub mod wsl_page;
