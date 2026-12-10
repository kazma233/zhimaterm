//! 动效 token：时长、按下缩放与位移档位。
//!
//! 目前界面以静态反馈为主（终端内容驱动，不需要装饰动画）；这个模块先把
//! NSH 要求的那一小组 token 落下来，后续给弹层/菜单/toast 接入时不再各写
//! 毫秒数。终端网格的更新不参与这里的动效。

use std::time::Duration;

/// hover 底色、即时颜色变化
pub const INSTANT: Duration = Duration::from_millis(120);
/// 按下、控件状态
pub const FAST: Duration = Duration::from_millis(180);
/// 移动到位：选中滑动、图标切换、菜单离开
pub const BASE: Duration = Duration::from_millis(240);
/// 展现：菜单/对话框进入、弹跳
pub const SLOW: Duration = Duration::from_millis(360);
/// 从容的入场：列表波浪
pub const SLOWER: Duration = Duration::from_millis(500);

/// 按钮按下缩放；图标按钮更紧一档。
pub const PRESS_SCALE: f32 = 0.97;
pub const PRESS_SCALE_ICON: f32 = 0.95;

/// 弹层进入位移（设计单位）：菜单/对话框从触发器方向偏移几个点。
pub const ENTER_OFFSET: f32 = 8.0;
