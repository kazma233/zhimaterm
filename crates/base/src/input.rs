//! 终端输入语义的纯数据类型：按键、鼠标手势与滚轮方向。
//!
//! 这里只保留跨线程交给 worker 的语义结构，不含任何 UI 框架类型（ADR-007
//! 修订十四）：UI 框架事件到这些类型的提取（事件桥）与应用快捷键表在视图层。
//! 按键编码需要 `TermMode`，因此字节级编码在 worker
//! 内完成（见 `terminal::TerminalModel::encode_key`）。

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

/// 快捷键作用域。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
  App,
  Terminal,
}

/// 应用可派发的动作。菜单、keymap 与快捷键参考表都引用同一个值，
/// 避免三处各写一套字符串或闭包。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppAction {
  NewLocalSession,
  CloseSession,
  OpenSettings,
  FocusSessionList,
  ToggleRunPanel,
  NextSession,
  PreviousSession,
  CopySelection,
  Paste,
  Search,
  FocusPreviousPane,
  FocusNextPane,
  SplitRight,
  SplitDown,
  ZoomIn,
  ZoomOut,
  ResetZoom,
  PreviousPrompt,
  NextPrompt,
}

pub type ActionId = AppAction;

/// 快捷键由谁注册。终端剪贴板快捷键依赖终端持焦，只能留在会话视图；
/// 其余动作由应用根统一注册。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingSurface {
  AppRoot,
  Terminal,
}

/// 一个键位在 macOS / 非 macOS 参考表中展示的文本。展示形态与绑定形态
/// 可以不同（例如非 macOS 的 Ctrl+Shift+= 到达时是 Ctrl++），因此不能
/// 从绑定串临时推测。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutDisplay {
  pub mac: &'static str,
  pub other: &'static str,
}

impl ShortcutDisplay {
  pub fn current(self) -> &'static str {
    if cfg!(target_os = "macos") {
      self.mac
    } else {
      self.other
    }
  }
}

/// 一条跨 UI 框架共享的快捷键声明。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
  pub action: AppAction,
  pub mac: &'static str,
  pub other: &'static str,
  pub display: ShortcutDisplay,
  pub scope: Scope,
  pub description: &'static str,
  pub binding: BindingSurface,
  /// macOS 应用菜单文案；None 表示菜单没有这个快捷键项。运行面板是
  /// ADR-080 明确要求的例外，复制/粘贴走系统 Edit role。
  pub menu_label: Option<&'static str>,
}

impl Shortcut {
  /// keymap 使用的当前平台规范化键位串。
  pub fn binding(&self) -> String {
    binding_keystroke(self.mac, self.other)
  }
}

/// 应用快捷键的唯一事实来源。界面层负责把当前平台键位绑定到动作。
pub const SHORTCUTS: &[Shortcut] = &[
  Shortcut {
    action: AppAction::NewLocalSession,
    mac: "cmd-t",
    other: "ctrl-shift-t",
    display: ShortcutDisplay {
      mac: "⌘T",
      other: "Ctrl+Shift+T",
    },
    scope: Scope::App,
    description: "新建本地会话标签",
    binding: BindingSurface::AppRoot,
    menu_label: Some("新建本地会话"),
  },
  Shortcut {
    action: AppAction::CloseSession,
    mac: "cmd-w",
    other: "ctrl-shift-w",
    display: ShortcutDisplay {
      mac: "⌘W",
      other: "Ctrl+Shift+W",
    },
    scope: Scope::App,
    description: "关闭会话（多格时先关聚焦格）",
    binding: BindingSurface::AppRoot,
    menu_label: Some("关闭会话"),
  },
  Shortcut {
    action: AppAction::OpenSettings,
    mac: "cmd-,",
    other: "ctrl-,",
    display: ShortcutDisplay {
      mac: "⌘,",
      other: "Ctrl+,",
    },
    scope: Scope::App,
    description: "打开设置",
    binding: BindingSurface::AppRoot,
    menu_label: Some("设置…"),
  },
  Shortcut {
    action: AppAction::FocusSessionList,
    mac: "cmd-shift-e",
    other: "ctrl-shift-e",
    display: ShortcutDisplay {
      mac: "⌘⇧E",
      other: "Ctrl+Shift+E",
    },
    scope: Scope::App,
    description: "聚焦会话列表（↑↓ 切换，Enter 回终端）",
    binding: BindingSurface::AppRoot,
    menu_label: Some("会话列表"),
  },
  Shortcut {
    action: AppAction::ToggleRunPanel,
    mac: "ctrl-/",
    other: "ctrl-/",
    display: ShortcutDisplay {
      mac: "⌃/",
      other: "Ctrl+/",
    },
    scope: Scope::App,
    description: "展开/收起运行信息",
    binding: BindingSurface::AppRoot,
    // ADR-080：运行面板只保留 Ctrl+/，不进入 macOS 应用菜单。
    menu_label: None,
  },
  Shortcut {
    action: AppAction::NextSession,
    mac: "cmd-shift-]",
    other: "ctrl-tab",
    display: ShortcutDisplay {
      mac: "⌘⇧]",
      other: "Ctrl+Tab",
    },
    scope: Scope::App,
    description: "下一个会话",
    binding: BindingSurface::AppRoot,
    menu_label: Some("下一个会话"),
  },
  Shortcut {
    action: AppAction::PreviousSession,
    mac: "cmd-shift-[",
    other: "ctrl-shift-tab",
    display: ShortcutDisplay {
      mac: "⌘⇧[",
      other: "Ctrl+Shift+Tab",
    },
    scope: Scope::App,
    description: "上一个会话",
    binding: BindingSurface::AppRoot,
    menu_label: Some("上一个会话"),
  },
  Shortcut {
    action: AppAction::CopySelection,
    mac: "cmd-c",
    other: "ctrl-shift-c",
    display: ShortcutDisplay {
      mac: "⌘C",
      other: "Ctrl+Shift+C",
    },
    scope: Scope::Terminal,
    description: "复制选中文本",
    binding: BindingSurface::Terminal,
    // 编辑菜单使用平台 role，由终端/文本控件按焦点各自处理。
    menu_label: None,
  },
  Shortcut {
    action: AppAction::Paste,
    mac: "cmd-v",
    other: "ctrl-shift-v",
    display: ShortcutDisplay {
      mac: "⌘V",
      other: "Ctrl+Shift+V",
    },
    scope: Scope::Terminal,
    description: "粘贴",
    binding: BindingSurface::Terminal,
    menu_label: None,
  },
  Shortcut {
    action: AppAction::Search,
    mac: "cmd-f",
    other: "ctrl-shift-f",
    display: ShortcutDisplay {
      mac: "⌘F",
      other: "Ctrl+Shift+F",
    },
    scope: Scope::Terminal,
    description: "终端内搜索",
    binding: BindingSurface::AppRoot,
    menu_label: Some("搜索"),
  },
  Shortcut {
    action: AppAction::FocusPreviousPane,
    mac: "cmd-alt-left",
    other: "ctrl-alt-left",
    display: ShortcutDisplay {
      mac: "⌘⌥Left",
      other: "Ctrl+Alt+Left",
    },
    scope: Scope::Terminal,
    description: "聚焦上一个分屏",
    binding: BindingSurface::AppRoot,
    menu_label: Some("上一个分屏"),
  },
  Shortcut {
    action: AppAction::FocusNextPane,
    mac: "cmd-alt-right",
    other: "ctrl-alt-right",
    display: ShortcutDisplay {
      mac: "⌘⌥Right",
      other: "Ctrl+Alt+Right",
    },
    scope: Scope::Terminal,
    description: "聚焦下一个分屏",
    binding: BindingSurface::AppRoot,
    menu_label: Some("下一个分屏"),
  },
  Shortcut {
    action: AppAction::SplitRight,
    mac: "cmd-d",
    other: "ctrl-shift-d",
    display: ShortcutDisplay {
      mac: "⌘D",
      other: "Ctrl+Shift+D",
    },
    scope: Scope::Terminal,
    description: "左右分屏",
    binding: BindingSurface::AppRoot,
    menu_label: Some("向右分屏"),
  },
  Shortcut {
    action: AppAction::SplitDown,
    mac: "cmd-shift-d",
    other: "ctrl-shift-alt-d",
    display: ShortcutDisplay {
      mac: "⌘⇧D",
      other: "Ctrl+Shift+Alt+D",
    },
    scope: Scope::Terminal,
    description: "上下分屏",
    binding: BindingSurface::AppRoot,
    menu_label: Some("向下分屏"),
  },
  Shortcut {
    action: AppAction::ZoomIn,
    mac: "cmd-=",
    other: "ctrl-+",
    display: ShortcutDisplay {
      mac: "⌘=",
      other: "Ctrl+Shift+=",
    },
    scope: Scope::Terminal,
    description: "放大聚焦格字号（临时）",
    binding: BindingSurface::AppRoot,
    menu_label: Some("放大字号"),
  },
  Shortcut {
    action: AppAction::ZoomOut,
    mac: "cmd--",
    other: "ctrl-_",
    display: ShortcutDisplay {
      mac: "⌘-",
      other: "Ctrl+Shift+-",
    },
    scope: Scope::Terminal,
    description: "缩小聚焦格字号（临时）",
    binding: BindingSurface::AppRoot,
    menu_label: Some("缩小字号"),
  },
  Shortcut {
    action: AppAction::ResetZoom,
    mac: "cmd-0",
    other: "ctrl-)",
    display: ShortcutDisplay {
      mac: "⌘0",
      other: "Ctrl+Shift+0",
    },
    scope: Scope::Terminal,
    description: "复位聚焦格字号",
    binding: BindingSurface::AppRoot,
    menu_label: Some("复位字号"),
  },
  Shortcut {
    action: AppAction::PreviousPrompt,
    mac: "cmd-alt-up",
    other: "ctrl-shift-up",
    display: ShortcutDisplay {
      mac: "⌘⌥Up",
      other: "Ctrl+Shift+Up",
    },
    scope: Scope::Terminal,
    description: "上一个提示符",
    binding: BindingSurface::AppRoot,
    menu_label: Some("上一个提示符"),
  },
  Shortcut {
    action: AppAction::NextPrompt,
    mac: "cmd-alt-down",
    other: "ctrl-shift-down",
    display: ShortcutDisplay {
      mac: "⌘⌥Down",
      other: "Ctrl+Shift+Down",
    },
    scope: Scope::Terminal,
    description: "下一个提示符",
    binding: BindingSurface::AppRoot,
    menu_label: Some("下一个提示符"),
  },
];

/// 设置页快捷键参考表的一行。
pub struct ShortcutRow {
  pub scope: Scope,
  pub description: &'static str,
  pub keys: String,
}

/// 当前平台的键位串。
pub fn platform_keystroke(mac: &'static str, other: &'static str) -> &'static str {
  if cfg!(target_os = "macos") { mac } else { other }
}

/// 把声明用的 `-` 键位串转换成 keymap 用的 `+` 键位串。
///
/// 非 macOS 的符号键声明保留 Shift+= / Shift+- / Shift+0 的到达字符，
/// 绑定层必须还原成物理键；否则 `ctrl++` 既不是合法键位，也匹配不到事件。
pub fn binding_keystroke(mac: &'static str, other: &'static str) -> String {
  normalize_binding(platform_keystroke(mac, other))
}

fn normalize_binding(keystroke: &str) -> String {
  let (mut modifiers, key) = split_keystroke(keystroke);
  let (shift, key) = match key {
    "+" => (true, "="),
    "_" => (true, "-"),
    ")" => (true, "0"),
    key => (false, key),
  };
  if shift && !modifiers.contains(&"shift") {
    modifiers.push("shift");
  }
  if modifiers.is_empty() {
    key.to_owned()
  } else {
    format!("{}+{key}", modifiers.join("+"))
  }
}

/// 键位串 → 当前平台的显示形式。
pub fn format_keystroke(keystroke: &str) -> String {
  let macos = cfg!(target_os = "macos");
  let (modifiers, key) = split_keystroke(keystroke);
  let key = match key {
    "escape" => "Esc".to_owned(),
    "enter" => "⏎".to_owned(),
    single if single.chars().count() == 1 => single.to_uppercase(),
    named => {
      let mut named = named.to_owned();
      if let Some(first) = named.get_mut(0..1) {
        first.make_ascii_uppercase();
      }
      named
    }
  };
  let mut modifiers: Vec<_> = modifiers
    .into_iter()
    .map(|modifier| match modifier {
      "cmd" => {
        if macos {
          "⌘"
        } else {
          "Cmd"
        }
      }
      "ctrl" => {
        if macos {
          "⌃"
        } else {
          "Ctrl"
        }
      }
      "shift" => {
        if macos {
          "⇧"
        } else {
          "Shift"
        }
      }
      "alt" => {
        if macos {
          "⌥"
        } else {
          "Alt"
        }
      }
      _ => unreachable!(),
    })
    .collect();
  modifiers.push(&key);
  modifiers.join(if macos { "" } else { "+" })
}

fn split_keystroke(keystroke: &str) -> (Vec<&str>, &str) {
  let mut modifiers = Vec::new();
  let mut rest = keystroke;
  while let Some((head, tail)) = rest.split_once('-') {
    if !matches!(head, "cmd" | "ctrl" | "shift" | "alt") {
      break;
    }
    modifiers.push(head);
    rest = tail;
  }
  (modifiers, rest)
}

/// 设置页快捷键参考表。
pub fn shortcut_reference() -> Vec<ShortcutRow> {
  SHORTCUTS
    .iter()
    .map(|spec| ShortcutRow {
      scope: spec.scope,
      description: spec.description,
      keys: spec.display.current().to_owned(),
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use std::collections::HashSet;

  use super::{AppAction, GestureModifiers, KeyInput, SHORTCUTS, normalize_binding, shortcut_reference};

  /// worker 只认语义字段：默认值全关、字段可构造，是会话域 API 的最低契约。
  #[test]
  fn semantic_types_are_plain_data() {
    assert_eq!(
      GestureModifiers::default(),
      GestureModifiers {
        shift: false,
        alt: false,
        control: false,
      }
    );
    let key = KeyInput {
      key: "enter".into(),
      key_char: None,
      control: false,
      alt: true,
      shift: false,
    };
    assert_eq!(key.clone(), key);
  }

  #[test]
  fn terminal_shortcut_set_is_complete_and_has_no_duplicate_keys() {
    for (mac, other) in [
      ("cmd-=", "ctrl-+"),
      ("cmd--", "ctrl-_"),
      ("cmd-0", "ctrl-)"),
      ("cmd-alt-up", "ctrl-shift-up"),
      ("cmd-alt-down", "ctrl-shift-down"),
    ] {
      assert!(
        SHORTCUTS
          .iter()
          .any(|shortcut| shortcut.mac == mac && shortcut.other == other),
        "{mac}/{other} must be declared"
      );
    }
    assert!(
      !SHORTCUTS
        .iter()
        .any(|shortcut| shortcut.mac == "cmd-shift-m" || shortcut.other == "ctrl-shift-m"),
      "the retired run-segment entry must be gone"
    );
    let mut actions = HashSet::new();
    for shortcut in SHORTCUTS {
      assert!(
        actions.insert(shortcut.action),
        "{:?} must have exactly one shortcut row",
        shortcut.action
      );
    }
    let mut pairs = HashSet::new();
    for shortcut in SHORTCUTS {
      assert!(
        pairs.insert((shortcut.mac, shortcut.other)),
        "{}/{} must have exactly one shortcut row",
        shortcut.mac,
        shortcut.other
      );
    }
    for keys in [
      SHORTCUTS
        .iter()
        .map(|shortcut| normalize_binding(shortcut.mac))
        .collect::<Vec<_>>(),
      SHORTCUTS
        .iter()
        .map(|shortcut| normalize_binding(shortcut.other))
        .collect::<Vec<_>>(),
    ] {
      let mut keys = keys;
      keys.sort_unstable();
      assert!(keys.windows(2).all(|pair| pair[0] != pair[1]));
    }
  }

  #[test]
  fn bindings_restore_physical_symbols_without_changing_the_table() {
    assert_eq!(normalize_binding("ctrl-+"), "ctrl+shift+=");
    assert_eq!(normalize_binding("ctrl-_"), "ctrl+shift+-");
    assert_eq!(normalize_binding("ctrl-)"), "ctrl+shift+0");
    assert_eq!(normalize_binding("cmd--"), "cmd+-");
    assert_eq!(normalize_binding("ctrl-/"), "ctrl+/");
    assert_eq!(normalize_binding("escape"), "escape");
  }

  #[test]
  fn reference_shows_the_physical_non_macos_symbol_keys() {
    let zoom_in = SHORTCUTS
      .iter()
      .find(|shortcut| shortcut.action == AppAction::ZoomIn)
      .expect("zoom in is in the table");
    let zoom_out = SHORTCUTS
      .iter()
      .find(|shortcut| shortcut.action == AppAction::ZoomOut)
      .expect("zoom out is in the table");
    let reset_zoom = SHORTCUTS
      .iter()
      .find(|shortcut| shortcut.action == AppAction::ResetZoom)
      .expect("reset zoom is in the table");
    if cfg!(target_os = "macos") {
      assert_eq!(zoom_out.display.current(), "⌘-");
    } else {
      assert_eq!(zoom_in.display.current(), "Ctrl+Shift+=");
      assert_eq!(zoom_out.display.current(), "Ctrl+Shift+-");
      assert_eq!(reset_zoom.display.current(), "Ctrl+Shift+0");
    }
  }

  #[test]
  fn reference_rows_use_the_shortcut_tables_display_data() {
    let rows = shortcut_reference();
    assert_eq!(rows.len(), SHORTCUTS.len());
    for (row, shortcut) in rows.iter().zip(SHORTCUTS) {
      assert_eq!(row.scope, shortcut.scope);
      assert_eq!(row.description, shortcut.description);
      assert_eq!(row.keys, shortcut.display.current());
    }
  }
}
