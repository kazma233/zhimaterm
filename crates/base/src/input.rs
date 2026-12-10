//! 输入语义：终端按键、鼠标手势与快捷键声明。
//!
//! 这里只保留跨层共享的纯数据类型：终端字节编码需要 `KeyInput`，worker 的
//! 鼠标协议需要 `MouseGesture`，界面绑定与设置页参考表需要 [`SHORTCUTS`]。
//! 框架事件到这些类型的转换住在 `crates/ui`（ADR-072），本模块不依赖任何
//! UI 框架。

/// 终端输入按键：只保留编码需要的字段，跨线程交给 worker。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInput {
  pub key: String,
  /// 已应用 Shift 等布局影响后的字符；没有对应字符时为 None
  pub key_char: Option<String>,
  pub control: bool,
  pub alt: bool,
  /// 文本键的 Shift 已并入 key_char；这个字段只为功能键（enter/方向键等）的
  /// 修饰参数保留，否则 shift+enter 之类的组合无法送达前台程序
  pub shift: bool,
}

/// 单元格左右半边：选区锚点贴哪一侧，由视图的命中测试给出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellSide {
  Left,
  Right,
}

/// 鼠标按键。滚轮在 xterm 协议里也编码成按键，但语义上单独分为 `WheelDirection`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
  Left,
  Middle,
  Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelDirection {
  Up,
  Down,
  Left,
  Right,
}

/// 鼠标手势的修饰键：既参与上报编码，也决定本地选区语义（Alt = 矩形块选）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureModifiers {
  pub shift: bool,
  pub alt: bool,
  pub control: bool,
}

/// 一次鼠标动作。坐标为视口内的格坐标；`Motion` 携带当前按下的按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
  /// 按下：`click_count` 用平台给出的连击次数（1 单击、2 双击、3 三击），
  /// 这样双击速度跟随系统设置，而不是由应用各写一套判定。
  Press {
    button: MouseButton,
    click_count: usize,
  },
  Release(MouseButton),
  Motion(Option<MouseButton>),
  /// 滚轮：带整行（notch）数，像素到行的换算由 UI 用格高完成
  Wheel(WheelDirection, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseGesture {
  pub action: MouseAction,
  pub column: usize,
  pub row: usize,
  pub side: CellSide,
  pub modifiers: GestureModifiers,
}

/// 快捷键生效范围：应用级任何焦点可用；终端级只在终端网格持焦时命中。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
  App,
  Terminal,
}

/// 一条快捷键声明：键位按平台两份，说明给设置页参考表用。
///
/// 界面层把 `mac` / `other` 绑定到 nsh 的 `on_key`；这里不写死平台 API。
pub struct Shortcut {
  pub mac: &'static str,
  pub other: &'static str,
  pub description: &'static str,
  pub scope: Scope,
}

/// 应用快捷键的唯一事实来源。新增快捷键 = 这里加一条 + 界面层绑定动作。
pub const SHORTCUTS: &[Shortcut] = &[
  Shortcut {
    mac: "cmd-t",
    other: "ctrl-shift-t",
    description: "新建本地会话标签",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-w",
    other: "ctrl-shift-w",
    description: "关闭会话（多格时先关聚焦格）",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-,",
    other: "ctrl-,",
    description: "打开设置",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-shift-e",
    other: "ctrl-shift-e",
    description: "聚焦会话列表（↑↓ 切换，Enter 回终端）",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-shift-m",
    other: "ctrl-shift-m",
    description: "查看当前会话运行信息",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-shift-s",
    other: "ctrl-shift-s",
    description: "切换左侧栏 SFTP 段",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-shift-]",
    other: "ctrl-tab",
    description: "下一个会话",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-shift-[",
    other: "ctrl-shift-tab",
    description: "上一个会话",
    scope: Scope::App,
  },
  Shortcut {
    mac: "cmd-c",
    other: "ctrl-shift-c",
    description: "复制选中文本",
    scope: Scope::Terminal,
  },
  Shortcut {
    mac: "cmd-v",
    other: "ctrl-shift-v",
    description: "粘贴",
    scope: Scope::Terminal,
  },
  Shortcut {
    mac: "cmd-f",
    other: "ctrl-shift-f",
    description: "终端内搜索",
    scope: Scope::Terminal,
  },
  Shortcut {
    mac: "cmd-alt-left",
    other: "ctrl-alt-left",
    description: "聚焦上一个分屏",
    scope: Scope::Terminal,
  },
  Shortcut {
    mac: "cmd-alt-right",
    other: "ctrl-alt-right",
    description: "聚焦下一个分屏",
    scope: Scope::Terminal,
  },
  Shortcut {
    mac: "cmd-d",
    other: "ctrl-shift-d",
    description: "左右分屏",
    scope: Scope::Terminal,
  },
  Shortcut {
    mac: "cmd-shift-d",
    other: "ctrl-shift-alt-d",
    description: "上下分屏",
    scope: Scope::Terminal,
  },
];

/// 参考表的一行：说明 + 当前平台的键位显示串。
pub struct ShortcutRow {
  pub scope: Scope,
  pub description: &'static str,
  pub keys: String,
}

/// 设置页的快捷键参考表，键位显示串按当前平台取。
pub fn shortcut_reference() -> Vec<ShortcutRow> {
  SHORTCUTS
    .iter()
    .map(|spec| ShortcutRow {
      scope: spec.scope,
      description: spec.description,
      keys: format_keystroke(platform_keystroke(spec.mac, spec.other)),
    })
    .collect()
}

/// 键位串 → 当前平台的显示形式。macOS 用修饰键符号直接连写（`cmd-shift-d` → ⌘⇧D），
/// 其他平台用文字加号连接（`ctrl-shift-alt-d` → Ctrl+Shift+Alt+D）。
pub fn format_keystroke(keystroke: &str) -> String {
  let macos = cfg!(target_os = "macos");
  let (mut modifiers, mut key) = (Vec::new(), None);
  for token in keystroke.split('-') {
    match token {
      "cmd" => modifiers.push(if macos { "⌘" } else { "Cmd" }),
      "ctrl" => modifiers.push(if macos { "⌃" } else { "Ctrl" }),
      "shift" => modifiers.push(if macos { "⇧" } else { "Shift" }),
      "alt" => modifiers.push(if macos { "⌥" } else { "Alt" }),
      name => key = Some(name),
    }
  }
  let key = key.unwrap_or_default();
  let key = match key {
    "escape" => "Esc".to_owned(),
    "enter" => "⏎".to_owned(),
    single if single.chars().count() == 1 => single.to_uppercase(),
    named => {
      let mut named = named.to_owned();
      named[..1].make_ascii_uppercase();
      named
    }
  };
  modifiers.push(&key);
  modifiers.join(if macos { "" } else { "+" })
}

/// 当前平台的键位串（绑定与显示共用同一份平台选择）。
pub fn platform_keystroke(mac: &'static str, other: &'static str) -> &'static str {
  if cfg!(target_os = "macos") { mac } else { other }
}

#[cfg(test)]
mod tests {
  use super::{Scope, format_keystroke, shortcut_reference};

  #[test]
  fn formats_modifiers_for_each_platform() {
    let formatted = format_keystroke("ctrl-shift-alt-d");
    if cfg!(target_os = "macos") {
      assert_eq!(formatted, "⌃⇧⌥D");
    } else {
      assert_eq!(formatted, "Ctrl+Shift+Alt+D");
    }
  }

  #[test]
  fn reference_rows_cover_app_and_terminal_scopes() {
    let rows = shortcut_reference();
    assert!(rows.iter().any(|row| row.scope == Scope::App));
    assert!(rows.iter().any(|row| row.scope == Scope::Terminal));
    assert!(rows.iter().all(|row| !row.keys.is_empty()));
  }
}
