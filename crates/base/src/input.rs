//! 终端输入语义的纯数据类型：按键、鼠标手势与滚轮方向。
//!
//! 这里只保留跨线程交给 worker 的语义结构，不含任何 UI 框架类型（ADR-007
//! 修订十四）：gpui 事件到这些类型的提取（事件桥）与应用快捷键表在
//! `zhimaterm-ui::keys`。按键编码需要 `TermMode`，因此字节级编码在 worker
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

#[cfg(test)]
mod tests {
  use super::{GestureModifiers, KeyInput};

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
}
