//! 工作区持久化（ADR-037）：标签与分屏布局。
//!
//! 只记本地格（本地 Shell 与 WSL）：SSH 格不持久化，重启后必须由用户显式
//! 重新连接（requirements §7）。混合标签在保存时按格裁剪——SSH 格被剔除，
//! 兄弟子树顶位；全 SSH 的标签整个消失。窗口几何由 nsh 平台自身恢复，
//! ADR-072 起不再写进本文件。

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 格标识：树内唯一，由树在分割时分配。
pub type PaneId = u64;

/// 分割方向：并排（左右）或堆叠（上下）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SplitAxis {
  /// 左右并排
  SideBySide,
  /// 上下堆叠
  Stacked,
}

/// 布局节点的只读投影（ADR-037 持久化用）：只描述树形、方向与比例，
/// 不暴露内部节点，也不携带任何会话信息。
#[derive(Clone, Debug, PartialEq)]
pub enum LayoutSpec {
  Leaf(PaneId),
  Split {
    axis: SplitAxis,
    ratio: f32,
    first: Box<LayoutSpec>,
    second: Box<LayoutSpec>,
  },
}

impl LayoutSpec {
  /// 按树序收集叶标识（左/上在前）。
  pub fn panes(&self) -> Vec<PaneId> {
    let mut out = Vec::new();
    self.collect(&mut out);
    out
  }

  fn collect(&self, out: &mut Vec<PaneId>) {
    match self {
      LayoutSpec::Leaf(pane) => out.push(*pane),
      LayoutSpec::Split { first, second, .. } => {
        first.collect(out);
        second.collect(out);
      }
    }
  }
}

/// 当前文件格式版本。读到更高版本视为不兼容：不猜测字段语义，回退空布局。
pub const WORKSPACE_VERSION: u32 = 2;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
  pub version: u32,
  pub tabs: Vec<SavedTab>,
  pub active_tab: usize,
  /// 累计会话计数：重启后继续编号，新格不会与恢复的格重号
  pub created: usize,
}

/// 一个标签页的持久化形态：一棵以分屏节点为枝、本地格为叶的树。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
  pub root: SavedNode,
  /// 用户在侧栏给标签起的名字（ADR-047）；None = 用自动标题。
  #[serde(default)]
  pub name: Option<String>,
}

/// 保存的格：只有本地格有形态，SSH 格在保存前已被裁掉。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedNode {
  Local {
    /// 会话编号：回滚文件以它为键（ADR-039）
    #[serde(default)]
    number: usize,
    /// 最后工作目录（ADR-039）：None = 沿用设置里的默认值
    #[serde(default)]
    cwd: Option<String>,
  },
  /// WSL 发行版。变体在所有平台都保留：跨平台读取时不因未知变体整份失败，
  /// 非 Windows 上恢复为默认本地 Shell。
  Wsl {
    distro: String,
    #[serde(default)]
    number: usize,
  },
  Split {
    axis: SavedAxis,
    ratio: f32,
    first: Box<SavedNode>,
    second: Box<SavedNode>,
  },
}

/// 分屏方向的持久化口径，运行态是 `SplitAxis`。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedAxis {
  SideBySide,
  Stacked,
}

impl From<SplitAxis> for SavedAxis {
  fn from(axis: SplitAxis) -> Self {
    match axis {
      SplitAxis::SideBySide => Self::SideBySide,
      SplitAxis::Stacked => Self::Stacked,
    }
  }
}

impl From<SavedAxis> for SplitAxis {
  fn from(axis: SavedAxis) -> Self {
    match axis {
      SavedAxis::SideBySide => Self::SideBySide,
      SavedAxis::Stacked => Self::Stacked,
    }
  }
}

impl Workspace {
  pub fn load() -> (Option<Self>, Option<String>) {
    let path = match zhimaterm_base::config_paths::config_dir() {
      Ok(dir) => dir.join("workspace.json"),
      Err(error) => return (None, Some(format!("{error:#}"))),
    };
    Self::load_at(path)
  }

  pub fn load_at(path: PathBuf) -> (Option<Self>, Option<String>) {
    let bytes = match std::fs::read(&path) {
      Ok(bytes) => bytes,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (None, None),
      Err(error) => return (None, Some(format!("读取工作区失败：{error}"))),
    };
    let workspace: Workspace = match zhimaterm_base::config_paths::parse_json(&bytes) {
      Ok(workspace) => workspace,
      Err(error) => return (None, Some(format!("解析工作区失败：{error:#}"))),
    };
    if workspace.version > WORKSPACE_VERSION {
      return (
        None,
        Some(format!(
          "工作区版本 {} 高于当前支持的 {}，已忽略",
          workspace.version, WORKSPACE_VERSION
        )),
      );
    }
    (Some(workspace), None)
  }

  pub fn save(&self) -> Result<()> {
    let path = zhimaterm_base::config_paths::config_dir()?.join("workspace.json");
    let json = serde_json::to_vec_pretty(self).context("序列化工作区失败")?;
    zhimaterm_base::config_paths::write_atomic(&path, &json).context("保存工作区失败")
  }
}

#[cfg(test)]
mod tests {
  use super::{SavedAxis, SavedNode, WORKSPACE_VERSION, Workspace};

  #[test]
  fn higher_versions_are_rejected_without_guessing() {
    let dir = std::env::temp_dir().join(format!("zhimaterm-workspace-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("workspace.json");
    std::fs::write(&path, format!("{{\"version\":{}}}", WORKSPACE_VERSION + 1)).unwrap();
    let (workspace, error) = Workspace::load_at(path);
    assert!(workspace.is_none());
    assert!(error.unwrap().contains("高于当前支持"));
  }

  #[test]
  fn roundtrips_the_disk_schema() {
    let workspace = Workspace {
      version: WORKSPACE_VERSION,
      tabs: vec![super::SavedTab {
        root: SavedNode::Split {
          axis: SavedAxis::SideBySide,
          ratio: 0.5,
          first: Box::new(SavedNode::Local {
            number: 1,
            cwd: Some("/tmp".into()),
          }),
          second: Box::new(SavedNode::Local { number: 2, cwd: None }),
        },
        name: Some("dev".into()),
      }],
      active_tab: 0,
      created: 3,
    };
    let json = serde_json::to_string(&workspace).unwrap();
    let back: Workspace = serde_json::from_str(&json).unwrap();
    assert_eq!(back, workspace);
  }

  #[test]
  fn axis_conversion_is_bijective() {
    for axis in [SavedAxis::SideBySide, SavedAxis::Stacked] {
      let runtime: super::SplitAxis = axis.into();
      assert_eq!(SavedAxis::from(runtime), axis);
    }
  }
}
