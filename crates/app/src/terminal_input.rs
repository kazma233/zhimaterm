//! 终端按键接管表：nsh Terminal 自己编码不正确（或按模式改变后不正确）的键，
//! 改由 UI 转成 [`KeyInput`] 交给 worker 编码（ADR-003/031/072）。
//!
//! 只接管语义明确的组合：纯文本与 IME 仍由 nsh 的隐藏输入发送，方向键等
//! nsh 已经编码正确的键不重复注册。按键的字节口径始终以 worker 的
//! `TerminalModel::encode_key` 为准；这里只负责“哪些键需要走 worker”。

use std::collections::HashSet;

use nsh_core::keymap::{Keystroke, shifted};
use nsh_core::platform::Os;
use zhimaterm_base::input::{KeyInput, SHORTCUTS};

/// 一个需要转发给 worker 的按键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForwardedKey {
  /// nsh 键位串（`ctrl+shift+2`、`alt+enter` 等）。
  pub stroke: String,
  /// 交给 worker 的语义按键。
  pub input: KeyInput,
  /// Enter 家族：转发后清掉 nsh 隐藏输入里的行缓冲，避免后续编辑键多发字节。
  pub clears_input: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mods {
  ctrl: bool,
  alt: bool,
  shift: bool,
}

const PLAIN: Mods = Mods {
  ctrl: false,
  alt: false,
  shift: false,
};
const CTRL: Mods = Mods { ctrl: true, ..PLAIN };
const ALT: Mods = Mods { alt: true, ..PLAIN };
const SHIFT: Mods = Mods { shift: true, ..PLAIN };
const CTRL_SHIFT: Mods = Mods {
  ctrl: true,
  shift: true,
  ..PLAIN
};
const CTRL_ALT: Mods = Mods {
  ctrl: true,
  alt: true,
  ..PLAIN
};
const CTRL_ALT_SHIFT: Mods = Mods {
  ctrl: true,
  alt: true,
  shift: true,
};
const ALT_SHIFT: Mods = Mods {
  alt: true,
  shift: true,
  ..PLAIN
};

/// 全部八个修饰组合。
const ALL_MODS: [Mods; 8] = [PLAIN, CTRL, ALT, SHIFT, CTRL_SHIFT, CTRL_ALT, ALT_SHIFT, CTRL_ALT_SHIFT];

/// 可打印的基础键（不含空格）：数字与 US 布局标点。
const PRINTABLE: [char; 21] = [
  '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '-', '=', '[', ']', '\\', ';', '\'', ',', '.', '/', '`',
];

/// 常驻接管表：与 nsh 自带编码不同的键，以及 kitty 模式下必须改报 CSI u 的键。
pub(crate) fn always(apple: bool, os: Os) -> Vec<ForwardedKey> {
  let mut out = Vec::new();

  // nsh 完全没有绑定：Insert、修饰 Enter/Backspace/Esc、修饰 F 键。
  for m in ALL_MODS {
    named(&mut out, "insert", m, false);
  }
  for n in 1..=12 {
    let key = format!("f{n}");
    for m in modified() {
      named(&mut out, &key, m, false);
    }
  }
  for m in modified() {
    named(&mut out, "enter", m, true);
    named(&mut out, "backspace", m, false);
    named(&mut out, "escape", m, false);
  }
  // 孤立 Esc：legacy 下 worker 与 nsh 同为 ESC，kitty 下必须 CSI 27u。
  named(&mut out, "escape", PLAIN, false);

  // Tab 只接管 nsh 没绑的组合；shift+tab（backtab）与 ctrl+tab 保持原样。
  for m in [ALT, ALT_SHIFT, CTRL_ALT, CTRL_ALT_SHIFT] {
    named(&mut out, "tab", m, false);
  }

  // 空格：nsh 只有文本路径；ctrl/alt 组合需要 worker 编码。
  for m in ALL_MODS {
    if m.ctrl || m.alt {
      named(&mut out, "space", m, false);
    }
  }

  // Ctrl+字母、Ctrl+Shift+字母、Ctrl+Alt(+Shift)+字母：nsh 的键表只覆盖
  // ctrl+a..z 的一部分，且没有 kitty 形式。
  for ch in 'a'..='z' {
    text(&mut out, &ch.to_string(), &ch.to_string(), CTRL);
    text(&mut out, &ch.to_string(), &ch.to_string(), CTRL_SHIFT);
    text(&mut out, &ch.to_string(), &ch.to_string(), CTRL_ALT);
    text(&mut out, &ch.to_string(), &ch.to_string(), CTRL_ALT_SHIFT);
  }

  // Ctrl/Alt 与数字、标点：legacy 的控制字节与 kitty 的 CSI u 都依赖
  // worker 的字符编码。Shift 已按 US 布局折进 key（GPUI 口径）。
  for base in PRINTABLE {
    ctrl_text(&mut out, base);
    if !apple {
      alt_text(&mut out, base);
    }
  }

  filter(out, apple, os)
}

/// macOS 的 Option 文本键：只在「⌥ 作为 Alt」开启或 kitty 模式接管时挂载；
/// 默认让系统合成特殊字符（ADR-033）。
pub(crate) fn option_alt(os: Os) -> Vec<ForwardedKey> {
  let mut out = Vec::new();
  for ch in 'a'..='z' {
    alt_text_char(&mut out, ch, ALT);
    alt_text_char(&mut out, ch, ALT_SHIFT);
  }
  for base in PRINTABLE {
    alt_text(&mut out, base);
  }
  named(&mut out, "space", ALT, false);
  filter(out, true, os)
}

fn modified() -> impl Iterator<Item = Mods> {
  ALL_MODS.into_iter().filter(|m| m.ctrl || m.alt || m.shift)
}

fn named(out: &mut Vec<ForwardedKey>, key: &str, m: Mods, clears_input: bool) {
  out.push(ForwardedKey {
    stroke: stroke(m, key),
    input: KeyInput {
      key: key.to_owned(),
      key_char: None,
      control: m.ctrl,
      alt: m.alt,
      shift: m.shift,
    },
    clears_input,
  });
}

/// 基础字符键（shift 保留在修饰里；字母用）。
fn text(out: &mut Vec<ForwardedKey>, stroke_key: &str, input_key: &str, m: Mods) {
  out.push(ForwardedKey {
    stroke: stroke(m, stroke_key),
    input: KeyInput {
      key: input_key.to_owned(),
      key_char: None,
      control: m.ctrl,
      alt: m.alt,
      shift: m.shift,
    },
    clears_input: false,
  });
}

fn alt_text_char(out: &mut Vec<ForwardedKey>, ch: char, m: Mods) {
  text(out, &ch.to_string(), &ch.to_string(), m);
}

/// Ctrl/Ctrl+Alt（含 Shift 折叠）+ 数字或标点。
fn ctrl_text(out: &mut Vec<ForwardedKey>, base: char) {
  text(out, &base.to_string(), &base.to_string(), CTRL);
  text(out, &base.to_string(), &base.to_string(), CTRL_ALT);
  let shifted_key = shifted(base);
  if shifted_key != base {
    let shifted_name = shifted_key.to_string();
    out.push(ForwardedKey {
      stroke: stroke(CTRL_SHIFT, &base.to_string()),
      input: KeyInput {
        key: shifted_name.clone(),
        key_char: None,
        control: true,
        alt: false,
        shift: false,
      },
      clears_input: false,
    });
    out.push(ForwardedKey {
      stroke: stroke(CTRL_ALT_SHIFT, &base.to_string()),
      input: KeyInput {
        key: shifted_name,
        key_char: None,
        control: true,
        alt: true,
        shift: false,
      },
      clears_input: false,
    });
  }
}

/// Alt 文本键；Shift 组合按 US 布局折叠（GPUI 口径），stroke 仍写基础键。
fn alt_text(out: &mut Vec<ForwardedKey>, base: char) {
  text(out, &base.to_string(), &base.to_string(), ALT);
  let shifted_key = shifted(base);
  if shifted_key != base {
    out.push(ForwardedKey {
      stroke: stroke(ALT_SHIFT, &base.to_string()),
      input: KeyInput {
        key: shifted_key.to_string(),
        key_char: None,
        control: false,
        alt: true,
        shift: false,
      },
      clears_input: false,
    });
  }
}

fn stroke(m: Mods, key: &str) -> String {
  let mut out = String::new();
  if m.ctrl {
    out.push_str("ctrl+");
  }
  if m.alt {
    out.push_str("alt+");
  }
  if m.shift {
    out.push_str("shift+");
  }
  out.push_str(key);
  out
}

/// 过滤 nsh 不能绑的保留键与应用快捷键，并按规范化键位去重。
fn filter(candidates: Vec<ForwardedKey>, apple: bool, os: Os) -> Vec<ForwardedKey> {
  let shortcuts = app_shortcuts(apple);
  let mut seen = HashSet::new();
  candidates
    .into_iter()
    .filter(|candidate| {
      let Ok(keystroke) = Keystroke::parse_with(&candidate.stroke, apple) else {
        return false;
      };
      if keystroke.reserved(os).is_some() {
        return false;
      }
      if shortcuts.iter().any(|shortcut| shortcut == &keystroke) {
        return false;
      }
      seen.insert(keystroke)
    })
    .collect()
}

fn app_shortcuts(apple: bool) -> Vec<Keystroke> {
  SHORTCUTS
    .iter()
    .filter_map(|shortcut| {
      let raw = if apple { shortcut.mac } else { shortcut.other };
      Keystroke::parse_with(&raw.replace('-', "+"), apple).ok()
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use super::{ForwardedKey, always, option_alt};
  use nsh_core::platform::Os;
  use zhimaterm_base::input::KeyInput;
  use zhimaterm_terminal::TerminalModel;

  fn find<'a>(keys: &'a [ForwardedKey], stroke: &str) -> &'a KeyInput {
    &keys
      .iter()
      .find(|key| key.stroke == stroke)
      .unwrap_or_else(|| panic!("{stroke} is forwarded"))
      .input
  }

  fn model(kitty: bool) -> TerminalModel {
    let mut model = TerminalModel::new(20, 4);
    if kitty {
      model.advance(b"\x1b[>1u");
    }
    model
  }

  #[test]
  fn legacy_forwarded_keys_match_the_worker_encodings() {
    let keys = always(false, Os::Windows);
    let model = model(false);
    assert_eq!(model.encode_key(find(&keys, "insert")), Some(b"\x1b[2~".to_vec()));
    assert_eq!(
      model.encode_key(find(&keys, "shift+insert")),
      Some(b"\x1b[2;2~".to_vec())
    );
    assert_eq!(model.encode_key(find(&keys, "ctrl+space")), Some(vec![0x00]));
    assert_eq!(model.encode_key(find(&keys, "ctrl+shift+a")), Some(vec![0x01]));
    assert_eq!(model.encode_key(find(&keys, "ctrl+shift+2")), Some(vec![0x00]));
    assert_eq!(model.encode_key(find(&keys, "alt+enter")), Some(b"\x1b\r".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "shift+f1")), Some(b"\x1b[1;2P".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "ctrl+alt+b")), Some(b"\x1b\x02".to_vec()));
  }

  #[test]
  fn kitty_forwarded_keys_match_the_worker_encodings() {
    let keys = always(true, Os::MacOs);
    let option = option_alt(Os::MacOs);
    let model = model(true);
    assert_eq!(model.encode_key(find(&keys, "escape")), Some(b"\x1b[27u".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "ctrl+b")), Some(b"\x1b[98;5u".to_vec()));
    assert_eq!(model.encode_key(find(&option, "alt+b")), Some(b"\x1b[98;3u".to_vec()));
    assert_eq!(
      model.encode_key(find(&keys, "shift+enter")),
      Some(b"\x1b[13;2u".to_vec())
    );
    assert_eq!(
      model.encode_key(find(&keys, "alt+backspace")),
      Some(b"\x1b[127;3u".to_vec())
    );
    assert_eq!(
      model.encode_key(find(&keys, "ctrl+space")),
      Some(b"\x1b[32;5u".to_vec())
    );
  }

  #[test]
  fn option_alt_bindings_are_the_macos_text_keys() {
    let keys = option_alt(Os::MacOs);
    let model = model(false);
    assert_eq!(model.encode_key(find(&keys, "alt+b")), Some(b"\x1bb".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "alt+space")), Some(b"\x1b ".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "alt+shift+2")), Some(b"\x1b@".to_vec()));
  }

  #[test]
  fn app_shortcuts_and_reserved_keys_are_never_forwarded() {
    let apple = cfg!(target_os = "macos");
    let os = if apple { Os::MacOs } else { Os::Windows };
    let keys = always(apple, os);
    for shortcut in zhimaterm_base::input::SHORTCUTS {
      let raw = if apple { shortcut.mac } else { shortcut.other };
      let parsed =
        nsh_core::keymap::Keystroke::parse_with(&raw.replace('-', "+"), apple).expect("the shortcut is a keystroke");
      assert!(
        !keys
          .iter()
          .any(|key| { nsh_core::keymap::Keystroke::parse_with(&key.stroke, apple).ok() == Some(parsed) }),
        "app shortcut {} must stay with the shell",
        shortcut.description
      );
    }
  }
}
