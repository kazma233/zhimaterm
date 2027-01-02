//! 终端按键接管表：nsh Terminal 自己编码不正确（或按模式改变后不正确）的键，
//! 改由 UI 转成 [`KeyInput`] 交给 worker 编码（ADR-003/031/072）。
//!
//! 只接管语义明确、需要终端模式才能编码的组合：纯文本与 IME 仍由 nsh 的
//! 隐藏输入发送。导航、编辑与功能键不再让 nsh 形成第二套编码；它们的字节
//! 口径始终以 worker 的 `TerminalModel::encode_key` 为准，这里只负责“哪些
//! 键需要走 worker”。

use std::collections::HashSet;

use nsh_core::keymap::{Keystroke, shifted};
use nsh_core::platform::Os;
use zhimaterm_base::input::{KeyInput, SHORTCUTS, binding_keystroke};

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

  // nsh 自带一套输入编码；这些需要终端模式才能决定字节的键全部改由
  // worker 编码，避免 DECCKM、应用光标模式、kitty/modifyOtherKeys 在两边
  // 各算一次。应用快捷键仍由 filter 留给外壳。
  for m in ALL_MODS {
    named(&mut out, "insert", m, false);
    named(&mut out, "delete", m, false);
    named(&mut out, "backspace", m, false);
    named(&mut out, "escape", m, false);
    named(&mut out, "tab", m, false);
    named(&mut out, "enter", m, true);
  }
  for key in ["up", "down", "left", "right", "home", "end", "pageup", "pagedown"] {
    for m in ALL_MODS {
      named(&mut out, key, m, false);
    }
  }
  for n in 1..=24 {
    let key = format!("f{n}");
    for m in ALL_MODS {
      named(&mut out, &key, m, false);
    }
  }

  // 空格：nsh 只有文本路径；ctrl 与（非 macOS 的）alt 组合需要 worker
  // 编码。macOS 默认让系统把 ⌥Space 合成 NBSP（ADR-033），含 alt 的组合
  // 只在 option_alt 挂载（⌥ 当 Alt / kitty）时接管，不能在这里抢先旁路。
  for m in ALL_MODS {
    if (m.ctrl || m.alt) && !(apple && m.alt) {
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
  // worker 的字符编码。Shift 已按 US 布局折进 key（nsh 键位口径）。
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
  named(&mut out, "space", ALT_SHIFT, false);
  filter(out, true, os)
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

/// Alt 文本键；Shift 组合按 US 布局折叠（nsh 键位口径），stroke 仍写基础键。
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

/// 剪贴板复制/粘贴的单一来源：主键位与平台标准别名只在这里出现一次，
/// `filter` 用它排除转发、终端绑定用它注册。菜单与设置页展示仍来自
/// `SHORTCUTS`，两边的主键位必须保持一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClipboardShortcuts {
  pub copy: &'static [&'static str],
  pub paste: &'static [&'static str],
}

/// macOS 用 Cmd+C/Cmd+V；其他平台在 Ctrl+Shift+C/V 之外补标准
/// Ctrl+Insert / Shift+Insert。别名不能同时留在 `always` 的按键表里，
/// 否则 Insert 会先被当普通键写成 `CSI 2~`。
pub(crate) fn clipboard_shortcuts(apple: bool) -> ClipboardShortcuts {
  if apple {
    ClipboardShortcuts {
      copy: &["cmd+c"],
      paste: &["cmd+v"],
    }
  } else {
    ClipboardShortcuts {
      copy: &["ctrl+shift+c", "ctrl+insert"],
      paste: &["ctrl+shift+v", "shift+insert"],
    }
  }
}

fn is_clipboard_shortcut(apple: bool, keystroke: &Keystroke) -> bool {
  let shortcuts = clipboard_shortcuts(apple);
  shortcuts
    .copy
    .iter()
    .chain(shortcuts.paste)
    .any(|stroke| Keystroke::parse_with(stroke, apple).is_ok_and(|parsed| &parsed == keystroke))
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
      if is_clipboard_shortcut(apple, &keystroke) {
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
    .filter_map(|shortcut| Keystroke::parse_with(&binding_keystroke(shortcut.mac, shortcut.other), apple).ok())
    .collect()
}

#[cfg(test)]
mod tests {
  use super::{
    ALL_MODS, ForwardedKey, always, app_shortcuts, clipboard_shortcuts, is_clipboard_shortcut, option_alt, stroke,
  };
  use nsh_core::keymap::Keystroke;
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

  fn routed<'a>(keys: &'a [ForwardedKey], stroke: &str) -> Option<&'a ForwardedKey> {
    keys.iter().find(|key| key.stroke == stroke)
  }

  fn model(kitty: bool) -> TerminalModel {
    let mut model = if kitty {
      TerminalModel::with_backend(zhimaterm_terminal::backend::BackendKind::Ghostty, 20, 4, 100)
    } else {
      TerminalModel::new(20, 4)
    };
    if kitty {
      model.advance(b"\x1b[>1u");
    }
    model
  }

  fn assert_route_bytes(keys: &[ForwardedKey], model: &TerminalModel, key: &str, expected: &[u8]) {
    let input = find(keys, key);
    assert_eq!(
      model.encode_key(input).as_deref(),
      Some(expected),
      "{key} must have one routed encoding"
    );
  }

  /// NSH-20 的行为矩阵：DECCKM、Alt+Left、kitty flag 与旁路表在 worker
  /// 模式下逐字节一致；每个断言同时要求旁路表确有该项路由。
  #[test]
  fn terminal_input_bypass_matrix_matches_worker_bytes() {
    let keys = always(false, Os::Windows);
    let legacy = model(false);
    for (key, expected) in [
      ("up", b"\x1b[A".as_slice()),
      ("down", b"\x1b[B"),
      ("right", b"\x1b[C"),
      ("left", b"\x1b[D"),
      ("home", b"\x1b[H"),
      ("end", b"\x1b[F"),
      ("pageup", b"\x1b[5~"),
      ("pagedown", b"\x1b[6~"),
      ("insert", b"\x1b[2~"),
      ("delete", b"\x1b[3~"),
      ("backspace", &[0x7f]),
      ("enter", b"\r"),
      ("escape", b"\x1b"),
      ("tab", b"\t"),
      ("shift+tab", b"\x1b[Z"),
      ("alt+left", b"\x1b[1;3D"),
      ("ctrl+home", b"\x1b[1;5H"),
      ("alt+shift+delete", b"\x1b[3;4~"),
      ("ctrl+alt+shift+pageup", b"\x1b[5;8~"),
      ("f1", b"\x1bOP"),
      ("f4", b"\x1bOS"),
      ("f5", b"\x1b[15~"),
      ("f12", b"\x1b[24~"),
      ("ctrl+f6", b"\x1b[17;5~"),
      ("alt+shift+f3", b"\x1b[1;4R"),
    ] {
      assert_route_bytes(&keys, &legacy, key, expected);
    }

    let mut application_cursor = TerminalModel::new(20, 4);
    application_cursor.advance(b"\x1b[?1h");
    for (key, expected) in [
      ("up", b"\x1bOA".as_slice()),
      ("home", b"\x1bOH"),
      ("end", b"\x1bOF"),
      ("alt+left", b"\x1b[1;3D"),
      ("ctrl+right", b"\x1b[1;5C"),
      ("shift+home", b"\x1b[1;2H"),
      ("f1", b"\x1bOP"),
    ] {
      assert_route_bytes(&keys, &application_cursor, key, expected);
    }

    let kitty_keys = always(true, Os::MacOs);
    let kitty = model(true);
    for (key, expected) in [
      ("escape", b"\x1b[27u".as_slice()),
      ("ctrl+b", b"\x1b[98;5u"),
      ("shift+enter", b"\x1b[13;2u"),
      ("alt+backspace", b"\x1b[127;3u"),
      ("ctrl+space", b"\x1b[32;5u"),
    ] {
      assert_route_bytes(&kitty_keys, &kitty, key, expected);
    }
  }

  /// 所有受管键的八个修饰组合都必须有路由，唯一例外是应用快捷键与 nsh
  /// 保留键；F1–F24 全覆盖，避免 F13 以后重新落回 nsh 的第二编码源。
  #[test]
  fn named_bypass_table_covers_every_modifier_combination() {
    let names = [
      "up",
      "down",
      "left",
      "right",
      "home",
      "end",
      "pageup",
      "pagedown",
      "insert",
      "delete",
      "backspace",
      "enter",
      "escape",
      "tab",
      "f1",
      "f2",
      "f3",
      "f4",
      "f5",
      "f6",
      "f7",
      "f8",
      "f9",
      "f10",
      "f11",
      "f12",
      "f13",
      "f14",
      "f15",
      "f16",
      "f17",
      "f18",
      "f19",
      "f20",
      "f21",
      "f22",
      "f23",
      "f24",
    ];

    let platforms: &[(bool, Os)] = if cfg!(target_os = "macos") {
      &[(true, Os::MacOs)]
    } else {
      &[(false, Os::Windows), (false, Os::Linux)]
    };
    for &(apple, os) in platforms {
      let keys = always(apple, os);
      let shortcuts = app_shortcuts(apple);
      for name in names {
        for modifiers in ALL_MODS {
          let expected_stroke = stroke(modifiers, name);
          let keystroke = Keystroke::parse_with(&expected_stroke, apple)
            .unwrap_or_else(|error| panic!("invalid generated stroke {expected_stroke}: {error}"));
          let filtered = keystroke.reserved(os).is_some()
            || shortcuts.contains(&keystroke)
            || is_clipboard_shortcut(apple, &keystroke);
          let forwarded = routed(&keys, &expected_stroke);
          assert_eq!(
            forwarded.is_some(),
            !filtered,
            "{expected_stroke} route presence must match shortcut/reserved filtering"
          );
          if let Some(key) = forwarded {
            assert_eq!(key.input.key, name, "{expected_stroke} input key");
            assert_eq!(key.input.control, modifiers.ctrl, "{expected_stroke} ctrl");
            assert_eq!(key.input.alt, modifiers.alt, "{expected_stroke} alt");
            assert_eq!(key.input.shift, modifiers.shift, "{expected_stroke} shift");
            assert_eq!(key.clears_input, name == "enter", "{expected_stroke} input reset");
          }
        }
      }
    }
  }

  #[test]
  fn legacy_forwarded_keys_match_the_worker_encodings() {
    let keys = always(false, Os::Windows);
    let model = model(false);
    assert_eq!(model.encode_key(find(&keys, "insert")), Some(b"\x1b[2~".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "alt+insert")), Some(b"\x1b[2;3~".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "ctrl+space")), Some(vec![0x00]));
    assert_eq!(model.encode_key(find(&keys, "ctrl+shift+a")), Some(vec![0x01]));
    assert_eq!(model.encode_key(find(&keys, "ctrl+shift+2")), Some(vec![0x00]));
    assert_eq!(model.encode_key(find(&keys, "alt+enter")), Some(b"\x1b\r".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "shift+f1")), Some(b"\x1b[1;2P".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "f13")), Some(b"\x1b[25~".to_vec()));
    assert_eq!(model.encode_key(find(&keys, "f24")), Some(b"\x1b[45~".to_vec()));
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
    assert_eq!(
      model.encode_key(find(&keys, "alt+shift+space")),
      Some(b"\x1b ".to_vec())
    );
    assert_eq!(model.encode_key(find(&keys, "alt+shift+2")), Some(b"\x1b@".to_vec()));
  }

  /// macOS 的 Option+Space 默认由系统合成 NBSP；`always` 不能把含 alt 的
  /// space 组合旁路，否则 Option-as-Alt 关闭时程序收到 `ESC + space`
  /// （ADR-033）。
  #[test]
  fn macos_option_space_is_not_forwarded_by_default() {
    let mac = always(true, Os::MacOs);
    for stroke in ["alt+space", "alt+shift+space", "ctrl+alt+space", "ctrl+alt+shift+space"] {
      assert!(routed(&mac, stroke).is_none(), "{stroke} must stay with the system");
    }
    let option = option_alt(Os::MacOs);
    assert!(routed(&option, "alt+space").is_some());
    assert!(routed(&option, "alt+shift+space").is_some());

    // 非 macOS 保持原有 alt+space 路由。
    let windows = always(false, Os::Windows);
    assert!(routed(&windows, "alt+space").is_some());
    assert!(routed(&windows, "alt+shift+space").is_some());
  }

  /// 剪贴板别名只有一个来源：`always` 不能把 Insert 组合当普通键转发，
  /// 终端绑定与过滤读同一份清单。
  #[test]
  fn clipboard_aliases_are_not_forwarded_as_plain_insert() {
    let shortcuts = clipboard_shortcuts(false);
    assert_eq!(shortcuts.copy, ["ctrl+shift+c", "ctrl+insert"].as_slice());
    assert_eq!(shortcuts.paste, ["ctrl+shift+v", "shift+insert"].as_slice());
    let keys = always(false, Os::Windows);
    for stroke in shortcuts.copy.iter().chain(shortcuts.paste) {
      assert!(routed(&keys, stroke).is_none(), "{stroke} belongs to clipboard");
    }

    let mac = clipboard_shortcuts(true);
    assert_eq!(mac.copy, ["cmd+c"].as_slice());
    assert_eq!(mac.paste, ["cmd+v"].as_slice());
  }

  #[test]
  fn app_shortcuts_and_reserved_keys_are_never_forwarded() {
    let apple = cfg!(target_os = "macos");
    let os = if apple { Os::MacOs } else { Os::Windows };
    let keys = always(apple, os);
    for shortcut in zhimaterm_base::input::SHORTCUTS {
      let parsed = nsh_core::keymap::Keystroke::parse_with(
        &zhimaterm_base::input::binding_keystroke(shortcut.mac, shortcut.other),
        apple,
      )
      .expect("the shortcut is a keystroke");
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
