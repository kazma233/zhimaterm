//! 文件路径点击的打开动作（ADR-055）：设置档位 → 可执行文件解析 →
//! 参数构造 → spawn。这里不决定链接是否存在；点击时的检查在视图层。

use std::path::{Path, PathBuf};

use zhimaterm_local::editors::{EditorKind, candidates};

/// 设置里的编辑器档位（`settings::Settings::text_editor` 的解释结果）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorChoice {
  /// 系统默认文本编辑器（macOS `open -t` / Windows `notepad` / Linux `xdg-open`）。
  System,
  /// 档位 id：每次打开时重走发现链，编辑器升级无需迁移设置。
  Kind(EditorKind),
  /// 自定义可执行文件绝对路径；没有已知行号语法，裸开文件。
  Custom(PathBuf),
}

impl EditorChoice {
  pub fn from_setting(value: Option<&str>) -> Self {
    match value {
      None | Some("") => Self::System,
      Some(id) => match EditorKind::from_id(id) {
        Some(kind) => Self::Kind(kind),
        None => Self::Custom(PathBuf::from(id)),
      },
    }
  }

  pub fn label(&self) -> String {
    match self {
      Self::System => "系统默认".to_owned(),
      Self::Kind(kind) => kind.label().to_owned(),
      Self::Custom(path) => path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string()),
    }
  }
}

/// 展开屏幕原文里的 `~` 前缀；其余路径原样。
pub fn expand_home(path: &str) -> PathBuf {
  if path == "~" {
    return zhimaterm_base::config_paths::home_dir().unwrap_or_else(|| PathBuf::from(path));
  }
  let rest = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"));
  match (rest, zhimaterm_base::config_paths::home_dir()) {
    (Some(rest), Some(home)) => home.join(rest),
    _ => PathBuf::from(path),
  }
}

/// 确认卡显示的目标文本；定位只影响显示，实际传参按档位能力裁剪。
pub fn target_label(path: &Path, line: Option<u32>, column: Option<u32>) -> String {
  let mut target = path.display().to_string();
  if let Some(line) = line {
    target.push_str(&format!(":{line}"));
    if let Some(column) = column {
      target.push_str(&format!(":{column}"));
    }
  }
  target
}

/// 打开失败必须在确认流程里变成可见回执（ADR-055 2026-11-23 修订）。
pub fn failure_message(
  choice: &EditorChoice,
  path: &Path,
  line: Option<u32>,
  column: Option<u32>,
  error: &str,
) -> String {
  format!(
    "无法在“{}”中打开 {}。\n{}\n请检查设置中的文本编辑器档位。",
    choice.label(),
    target_label(path, line, column),
    error
  )
}

enum EditorProgram {
  System,
  VsCode(PathBuf),
  Zed(PathBuf),
  Custom(PathBuf),
}

fn resolve_program(choice: &EditorChoice) -> Option<EditorProgram> {
  match choice {
    EditorChoice::System => Some(EditorProgram::System),
    EditorChoice::Custom(path) => Some(EditorProgram::Custom(path.clone())),
    EditorChoice::Kind(kind) => {
      let (_, path) = candidates().into_iter().find(|(found, _)| *found == *kind)?;
      match kind {
        EditorKind::VsCode => Some(EditorProgram::VsCode(path)),
        EditorKind::Zed => Some(EditorProgram::Zed(path)),
      }
    }
  }
}

/// VS Code 走 `--goto`，Zed 走原生 `path:line:col`；系统默认与自定义只开文件。
fn build_command(
  program: &EditorProgram,
  path: &Path,
  line: Option<u32>,
  column: Option<u32>,
) -> (PathBuf, Vec<String>) {
  let located = |glue: bool| -> String {
    let mut text = path.display().to_string();
    if glue && let Some(line) = line {
      text.push_str(&format!(":{line}"));
      if let Some(column) = column {
        text.push_str(&format!(":{column}"));
      }
    }
    text
  };
  match program {
    EditorProgram::System => {
      #[cfg(target_os = "macos")]
      let program_path = PathBuf::from("open");
      #[cfg(windows)]
      let program_path = PathBuf::from("notepad");
      #[cfg(all(unix, not(target_os = "macos")))]
      let program_path = PathBuf::from("xdg-open");
      (program_path, vec![located(false)])
    }
    EditorProgram::VsCode(binary) => (binary.clone(), vec!["--goto".to_owned(), located(true)]),
    EditorProgram::Zed(binary) => (binary.clone(), vec![located(true)]),
    EditorProgram::Custom(binary) => (binary.clone(), vec![located(false)]),
  }
}

pub fn open(choice: &EditorChoice, path: &Path, line: Option<u32>, column: Option<u32>) -> Result<(), String> {
  let Some(program) = resolve_program(choice) else {
    return Err(format!("没有找到“{}”的可执行文件", choice.label()));
  };
  let (program, args) = build_command(&program, path, line, column);
  std::process::Command::new(&program)
    .args(args)
    .spawn()
    .map(|_| ())
    .map_err(|error| format!("启动“{}”失败：{error}", program.display()))
}

#[cfg(test)]
mod tests {
  use super::{EditorChoice, EditorProgram, build_command, expand_home, failure_message, target_label};
  use std::path::{Path, PathBuf};

  #[test]
  fn setting_values_map_to_choices() {
    assert_eq!(EditorChoice::from_setting(None), EditorChoice::System);
    assert_eq!(EditorChoice::from_setting(Some("")), EditorChoice::System);
    assert_eq!(
      EditorChoice::from_setting(Some("vscode")),
      EditorChoice::Kind(zhimaterm_local::editors::EditorKind::VsCode)
    );
    assert_eq!(
      EditorChoice::from_setting(Some("/usr/local/bin/nvim")),
      EditorChoice::Custom(PathBuf::from("/usr/local/bin/nvim"))
    );
  }

  #[test]
  fn home_prefix_expands_only_at_start() {
    assert_eq!(expand_home("/tmp/a.rs"), PathBuf::from("/tmp/a.rs"));
    assert_eq!(
      expand_home("~/a.rs"),
      zhimaterm_base::config_paths::home_dir()
        .unwrap_or_default()
        .join("a.rs")
    );
    assert_eq!(expand_home("~~/a.rs"), PathBuf::from("~~/a.rs"));
  }

  #[test]
  fn vscode_and_zed_carry_location_system_and_custom_do_not() {
    let file = Path::new("/tmp/src/main.rs");
    let (_, args) = build_command(
      &EditorProgram::VsCode(PathBuf::from("/Applications/Code.app/bin/code")),
      file,
      Some(12),
      Some(5),
    );
    assert_eq!(args, vec!["--goto", "/tmp/src/main.rs:12:5"]);

    let (_, args) = build_command(
      &EditorProgram::Zed(PathBuf::from("/Applications/Zed.app/Contents/MacOS/zed")),
      file,
      Some(12),
      None,
    );
    assert_eq!(args, vec!["/tmp/src/main.rs:12"]);

    let (_, args) = build_command(&EditorProgram::Custom(PathBuf::from("/bin/nvim")), file, Some(12), None);
    assert_eq!(args, vec!["/tmp/src/main.rs"]);

    let (_, args) = build_command(&EditorProgram::System, file, Some(12), Some(5));
    assert_eq!(args, vec!["/tmp/src/main.rs"]);
  }

  #[test]
  fn failure_and_target_labels_keep_editor_path_and_location() {
    let choice = EditorChoice::Custom(PathBuf::from("/opt/editor"));
    let path = Path::new("/tmp/src/main.rs");
    assert_eq!(target_label(path, Some(12), Some(5)), "/tmp/src/main.rs:12:5");
    let message = failure_message(&choice, path, Some(12), Some(5), "permission denied");
    assert!(message.contains("editor"));
    assert!(message.contains("/tmp/src/main.rs:12:5"));
    assert!(message.contains("文本编辑器档位"));
  }
}
