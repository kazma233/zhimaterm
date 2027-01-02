//! ghostty 后端的原生输入编码桥（ADR-078，CORE-01–10）。
//!
//! 键名（W3C UI Events 形态）→ GhosttyKey 物理键码的映射表 + 修饰位拼装 +
//! 事件文本语义，FFI 本体在 [`super::vt`]。协议相关的一切（kitty 五 flag、
//! modifyOtherKeys、DECCKM、alt-esc）由库从终端状态同步，本文件不含任何
//! 模式分支——这是「核心原生优先」的落点。

use zhimaterm_base::input::{KeyInput, MouseAction, MouseButton, WheelDirection};

use super::vt;
use ghostty_vt_sys::bindings as ffi;

/// 键名 → GhosttyKey。输入桥的键名是 W3C UI Events 的 key/code
/// 混合形态：单字符键用字符本身，命名键用小写词。平台约定（事件提取层）：
/// **非字母键在按住 Shift 时直接报上档后的字符并清掉
/// shift**（Windows 的 `get_keystroke_key` 对数字与 OEM 键、Linux 的同款
/// 路径都是如此），所以 `!@#$%^&*()_+{}|:"<>?~` 到达时就是单字符键名，
/// 在物理键表里没有独立条目——这类键返回 `UNIDENTIFIED`，让库走文本
/// 回退（key_encode.zig 的 "text fallback" 用例同款：unidentified + utf8
/// 直接写出文本）。表外的其他键名返回 None——编码为空输入。
fn ghostty_key(name: &str) -> Option<ffi::Key::Type> {
  use ffi::Key::*;
  // 字母：大小写都认（大写形态是 Shift 布局的产物，物理键取小写档）
  if name.chars().count() == 1
    && let Some(first) = name.chars().next()
  {
    if first.is_ascii_lowercase() {
      return Some(A + (u32::from(first) - u32::from('a')) as ffi::Key::Type);
    }
    if first.is_ascii_uppercase() {
      return Some(A + (u32::from(first) - u32::from('A')) as ffi::Key::Type);
    }
  }
  for digit in 0..10u8 {
    if name == digit.to_string() {
      return Some(DIGIT_0 + ffi::Key::Type::from(digit));
    }
  }
  Some(match name {
    "enter" => ENTER,
    "tab" => TAB,
    "backspace" => BACKSPACE,
    "escape" => ESCAPE,
    "space" => SPACE,
    "up" => ARROW_UP,
    "down" => ARROW_DOWN,
    "left" => ARROW_LEFT,
    "right" => ARROW_RIGHT,
    "home" => HOME,
    "end" => END,
    "insert" => INSERT,
    "delete" => DELETE,
    "pageup" => PAGE_UP,
    "pagedown" => PAGE_DOWN,
    "f1" => F1,
    "f2" => F2,
    "f3" => F3,
    "f4" => F4,
    "f5" => F5,
    "f6" => F6,
    "f7" => F7,
    "f8" => F8,
    "f9" => F9,
    "f10" => F10,
    "f11" => F11,
    "f12" => F12,
    "f13" => F13,
    "f14" => F14,
    "f15" => F15,
    "f16" => F16,
    "f17" => F17,
    "f18" => F18,
    "f19" => F19,
    "f20" => F20,
    "f21" => F21,
    "f22" => F22,
    "f23" => F23,
    "f24" => F24,
    "`" => BACKQUOTE,
    "\\" => BACKSLASH,
    "[" => BRACKET_LEFT,
    "]" => BRACKET_RIGHT,
    "," => COMMA,
    "=" => EQUAL,
    "-" => MINUS,
    "." => PERIOD,
    "'" => QUOTE,
    ";" => SEMICOLON,
    "/" => SLASH,
    // 上档符号与其余单字符键名：平台约定它们以「上档后字符」形态到达，
    // 物理键不可辨——库按文本回退编码
    _ if name.chars().count() == 1 => UNIDENTIFIED,
    _ => return None,
  })
}

/// 键修饰位拼装（GHOSTTY_MODS_*）。
fn key_mods(key: &KeyInput) -> ffi::Mods {
  let mut mods = 0;
  if key.shift {
    mods |= ffi::MODS_SHIFT;
  }
  if key.control {
    mods |= ffi::MODS_CTRL;
  }
  if key.alt {
    mods |= ffi::MODS_ALT;
  }
  mods
}

/// 事件文本语义（key_event.h）：text 是布局产生的字符（Shift 已应用），
/// unshifted 是未按 Shift 的码点；Shift 制造了 text 时记入 consumed mods。
/// `key_char` 在 macOS ⌥ 合成时是特殊字符（∫）——text 就传它，库按
/// option_as_alt 选项决定取舍（ADR-033 的选项映射点）。Ctrl 组合下
/// `key_char` 缺失时传基础字符本身（头文件口径：text 是「未经 Ctrl/Meta
/// 变换的未修饰字符」，modifyOtherKeys 编码路径要读它）。
fn text_fields(key: &KeyInput) -> (Option<String>, u32, ffi::Mods) {
  let unshifted = base_codepoint(key);
  let text = key.key_char.clone().or_else(|| {
    char::from_u32(unshifted)
      .filter(|_| unshifted > 0)
      .map(|base| base.to_string())
  });
  let consumed = match (&text, char::from_u32(unshifted)) {
    (Some(text), Some(base)) if text.chars().ne(std::iter::once(base)) => ffi::MODS_SHIFT,
    _ => 0,
  };
  (text, unshifted, consumed)
}

/// 未按修饰的基础键码：单字符键名取字符本身，"space" 是空格（唯一键名
/// 不等于其字符的文本键）。功能键没有基础键码，0。
fn base_codepoint(key: &KeyInput) -> u32 {
  let base = if key.key == "space" { " " } else { key.key.as_str() };
  let mut chars = base.chars();
  match (chars.next(), chars.next()) {
    (Some(c), None) if c.is_ascii() => u32::from(c),
    _ => 0,
  }
}

/// ghostty 后端按键编码入口：走库 KeyEncoder（模式已由 sync 从核心同步）。
/// `Ok(None)` = 这个键按当前协议不出字节（无映射 / 被编码器吞掉）。
pub(super) fn encode_key(encoder: &mut vt::KeyEncoder, key: &KeyInput) -> vt::VtResult<Option<Vec<u8>>> {
  let Some(key_code) = ghostty_key(&key.key) else {
    return Ok(None);
  };
  let (text, unshifted, consumed) = text_fields(key);
  encoder.encode(
    ffi::KeyAction::PRESS,
    key_code,
    key_mods(key),
    consumed,
    text.as_deref(),
    unshifted,
  )
}

/// 鼠标手势 → 库事件参数：动作、按键号（kitty/ghostty 编号：左 1 右 2 中 3，
/// 滚轮 4–7）、修饰位、表面像素坐标。
pub(super) struct MouseParams {
  pub action: ffi::MouseAction::Type,
  pub button: Option<ffi::MouseButton::Type>,
  pub mods: ffi::Mods,
  pub x: f64,
  pub y: f64,
  /// 滚轮的格数（每格一份上报）。
  pub scroll_lines: usize,
}

pub(super) fn mouse_params(
  gesture: &zhimaterm_base::input::MouseGesture,
  cell_width: u16,
  cell_height: u16,
) -> Option<MouseParams> {
  let mut mods = 0u16;
  if gesture.modifiers.shift {
    mods |= ffi::MODS_SHIFT;
  }
  if gesture.modifiers.control {
    mods |= ffi::MODS_CTRL;
  }
  if gesture.modifiers.alt {
    mods |= ffi::MODS_ALT;
  }
  let code_of = |button: MouseButton| match button {
    MouseButton::Left => ffi::MouseButton::LEFT,
    MouseButton::Middle => ffi::MouseButton::MIDDLE,
    MouseButton::Right => ffi::MouseButton::RIGHT,
  };
  let (action, ghostty_button, scroll_lines) = match gesture.action {
    MouseAction::Press { button, .. } => (ffi::MouseAction::PRESS, Some(code_of(button)), 1),
    MouseAction::Release(button) => (ffi::MouseAction::RELEASE, Some(code_of(button)), 1),
    MouseAction::Motion(held) => (ffi::MouseAction::MOTION, held.map(code_of), 1),
    MouseAction::Wheel(direction, count) => {
      let wheel = match direction {
        WheelDirection::Up => ffi::MouseButton::FOUR,
        WheelDirection::Down => ffi::MouseButton::FIVE,
        WheelDirection::Left => ffi::MouseButton::SIX,
        WheelDirection::Right => ffi::MouseButton::SEVEN,
      };
      // 滚轮的协议语义是一格一份上报：几行就发几份
      (ffi::MouseAction::PRESS, Some(wheel), count.max(1) as usize)
    }
  };
  Some(MouseParams {
    action,
    button: ghostty_button,
    mods,
    // 格中心像素：库按几何把表面坐标折回格，与格归属一致
    x: f64::from(cell_width.max(1)) * (gesture.column as f64 + 0.5),
    y: f64::from(cell_height.max(1)) * (gesture.row as f64 + 0.5),
    scroll_lines,
  })
}
