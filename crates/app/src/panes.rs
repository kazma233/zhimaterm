//! 标签内的分屏（ADR-014）：二分嵌套的格树。
//!
//! 布局树是纯逻辑（分割、关闭、比例、焦点、持久化投影），可独立单测；区域
//! 渲染由 `shell::render_layout` 把树里的比例交给 nsh 的受控面板组（ADR-072）。

use crate::workspace::{LayoutSpec, PaneId, SplitAxis};

/// 每标签格数上限（ADR-014）：防失控，与全局会话上限同一精神。
pub const MAX_PANES_PER_TAB: usize = 8;

/// 比例夹取范围：拖到极端也要留下可用的两格。
pub(crate) const MIN_SPLIT_RATIO: f32 = 0.15;
pub(crate) const MAX_SPLIT_RATIO: f32 = 0.85;

/// 布局节点：叶是格，内部节点是一次分割。
enum Node {
  Leaf(PaneId),
  Split {
    axis: SplitAxis,
    ratio: f32,
    first: Box<Node>,
    second: Box<Node>,
  },
}

pub struct PaneTree {
  root: Option<Node>,
  focused: PaneId,
  next_pane: PaneId,
}

impl PaneTree {
  pub fn new(first: PaneId) -> Self {
    Self {
      root: Some(Node::Leaf(first)),
      focused: first,
      next_pane: first + 1,
    }
  }

  /// 从持久化投影重建：比例夹回可用范围，格数按每标签上限校验。
  pub fn from_spec(spec: &LayoutSpec) -> Option<Self> {
    let panes = spec.panes();
    if panes.is_empty() || panes.len() > MAX_PANES_PER_TAB {
      return None;
    }
    let root = node_from_spec(spec);
    Some(Self {
      root: Some(root),
      focused: panes[0],
      next_pane: panes.iter().copied().max().unwrap_or(0) + 1,
    })
  }

  /// 当前布局的只读投影；树为空返回 None。
  pub fn structure(&self) -> Option<LayoutSpec> {
    self.root.as_ref().map(spec_of)
  }

  pub fn focused(&self) -> PaneId {
    self.focused
  }

  /// 全部格，按树序（左/上在前）。
  pub fn panes(&self) -> Vec<PaneId> {
    let mut panes = Vec::new();
    if let Some(root) = &self.root {
      collect_panes(root, &mut panes);
    }
    panes
  }

  /// 切换焦点到存在的格；格不存在时返回 false 且不改变焦点。
  pub fn focus(&mut self, pane: PaneId) -> bool {
    if !self.panes().contains(&pane) {
      return false;
    }
    self.focused = pane;
    true
  }

  /// 按树序循环到的下一个格；只有一个格或 `delta == 0` 时返回 None。
  pub fn next_focused(&self, delta: isize) -> Option<PaneId> {
    let panes = self.panes();
    if panes.len() < 2 || delta == 0 {
      return None;
    }
    let index = panes.iter().position(|pane| *pane == self.focused)?;
    let next = (index as isize + delta).rem_euclid(panes.len() as isize) as usize;
    panes.get(next).copied()
  }

  /// 路径从根开始，每级 0/1 选择左/上或右/下子树；空路径指向根 split。
  /// 返回该 split 的当前比例；路径不是 split 时返回 None。
  pub fn split_ratio(&self, path: &[u8]) -> Option<f32> {
    split_ratio_at(self.root.as_ref()?, path).copied()
  }

  /// 按树路径更新某个 split 的比例，并夹在可用范围。路径必须命中 split，
  /// 非有限值不写入；返回是否更新。
  pub fn update_split_ratio(&mut self, path: &[u8], ratio: f32) -> bool {
    if !ratio.is_finite() {
      return false;
    }
    let Some(root) = self.root.as_mut() else {
      return false;
    };
    let Some(slot) = split_ratio_at_mut(root, path) else {
      return false;
    };
    *slot = ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
    true
  }

  /// 分割目标格，返回新格标识并聚焦新格；已达上限或目标不存在时返回 None。
  pub fn split(&mut self, target: PaneId, axis: SplitAxis) -> Option<PaneId> {
    if self.panes().len() >= MAX_PANES_PER_TAB {
      return None;
    }
    let new_pane = self.next_pane;
    let root = self.root.as_mut()?;
    let replaced = replace_leaf(root, target, &mut |old| Node::Split {
      axis,
      ratio: 0.5,
      first: Box::new(old),
      second: Box::new(Node::Leaf(new_pane)),
    });
    if !replaced {
      return None;
    }
    self.next_pane += 1;
    self.focused = new_pane;
    Some(new_pane)
  }

  /// 关闭一个格：兄弟子树顶到父分割位置。返回关闭后应聚焦的格；
  /// None 表示树已清空（应用据此关掉标签）。
  pub fn close(&mut self, pane: PaneId) -> Option<PaneId> {
    let root = self.root.as_mut()?;
    // 最后一个格：树清空
    if matches!(root, Node::Leaf(only) if *only == pane) {
      self.root = None;
      return None;
    }
    let replacement = remove_leaf(root, pane);
    if !self.panes().contains(&self.focused)
      && let Some(replacement) = replacement
    {
      self.focused = replacement;
    }
    Some(self.focused)
  }
}

fn split_ratio_at<'a>(mut node: &'a Node, mut path: &[u8]) -> Option<&'a f32> {
  loop {
    let Node::Split {
      ratio, first, second, ..
    } = node
    else {
      return None;
    };
    let Some((branch, rest)) = path.split_first() else {
      return Some(ratio);
    };
    node = match branch {
      0 => first,
      1 => second,
      _ => return None,
    };
    path = rest;
  }
}

fn split_ratio_at_mut<'a>(mut node: &'a mut Node, mut path: &[u8]) -> Option<&'a mut f32> {
  loop {
    let Node::Split {
      ratio, first, second, ..
    } = node
    else {
      return None;
    };
    let Some((branch, rest)) = path.split_first() else {
      return Some(ratio);
    };
    node = match branch {
      0 => first,
      1 => second,
      _ => return None,
    };
    path = rest;
  }
}

fn node_from_spec(spec: &LayoutSpec) -> Node {
  match spec {
    LayoutSpec::Leaf(pane) => Node::Leaf(*pane),
    LayoutSpec::Split {
      axis,
      ratio,
      first,
      second,
    } => Node::Split {
      axis: *axis,
      ratio: ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO),
      first: Box::new(node_from_spec(first)),
      second: Box::new(node_from_spec(second)),
    },
  }
}

fn spec_of(node: &Node) -> LayoutSpec {
  match node {
    Node::Leaf(pane) => LayoutSpec::Leaf(*pane),
    Node::Split {
      axis,
      ratio,
      first,
      second,
    } => LayoutSpec::Split {
      axis: *axis,
      ratio: *ratio,
      first: Box::new(spec_of(first)),
      second: Box::new(spec_of(second)),
    },
  }
}

fn collect_panes(node: &Node, out: &mut Vec<PaneId>) {
  match node {
    Node::Leaf(pane) => out.push(*pane),
    Node::Split { first, second, .. } => {
      collect_panes(first, out);
      collect_panes(second, out);
    }
  }
}

/// 用 `make` 原地替换目标叶；返回是否替换。
fn replace_leaf(node: &mut Node, target: PaneId, make: &mut impl FnMut(Node) -> Node) -> bool {
  if matches!(node, Node::Leaf(pane) if *pane == target) {
    let old = std::mem::replace(node, Node::Leaf(0));
    *node = make(old);
    return true;
  }
  match node {
    Node::Leaf(_) => false,
    Node::Split { first, second, .. } => replace_leaf(first, target, make) || replace_leaf(second, target, make),
  }
}

/// 删除目标叶；兄弟子树顶位。返回替补叶标识。
fn remove_leaf(node: &mut Node, target: PaneId) -> Option<PaneId> {
  let (drop_first, replacement) = match node {
    Node::Leaf(_) => return None,
    Node::Split { first, second, .. } => {
      let first_contains = matches!(**first, Node::Leaf(pane) if pane == target);
      let second_contains = matches!(**second, Node::Leaf(pane) if pane == target);
      if first_contains {
        (true, sibling_focus(second))
      } else if second_contains {
        (false, sibling_focus(first))
      } else {
        (false, None)
      }
    }
  };
  if drop_first || replacement.is_some() {
    let (first, second) = match node {
      Node::Split { first, second, .. } => (first, second),
      Node::Leaf(_) => unreachable!(),
    };
    let keep = if drop_first {
      std::mem::replace(second, Box::new(Node::Leaf(0)))
    } else {
      std::mem::replace(first, Box::new(Node::Leaf(0)))
    };
    *node = *keep;
    return replacement;
  }
  match node {
    Node::Leaf(_) => None,
    Node::Split { first, second, .. } => remove_leaf(first, target).or_else(|| remove_leaf(second, target)),
  }
}

/// 子树里第一个叶（兄弟顶位后焦点落这里）。
fn sibling_focus(node: &Node) -> Option<PaneId> {
  match node {
    Node::Leaf(pane) => Some(*pane),
    Node::Split { first, .. } => sibling_focus(first),
  }
}

#[cfg(test)]
mod tests {
  use super::{MAX_PANES_PER_TAB, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, PaneTree};
  use crate::workspace::{LayoutSpec, SplitAxis};

  #[test]
  fn split_and_close_keep_the_tree_consistent() {
    let mut tree = PaneTree::new(1);
    let second = tree.split(1, SplitAxis::SideBySide).unwrap();
    assert_eq!(tree.panes(), vec![1, second]);
    assert_eq!(tree.focused(), second);

    let third = tree.split(second, SplitAxis::Stacked).unwrap();
    assert_eq!(tree.panes(), vec![1, second, third]);

    assert_eq!(tree.close(third), Some(second));
    assert_eq!(tree.panes(), vec![1, second]);
    assert_eq!(tree.close(second), Some(1));
    assert_eq!(tree.close(1), None);
    assert!(tree.structure().is_none());
  }

  #[test]
  fn split_is_capped_per_tab() {
    let mut tree = PaneTree::new(1);
    let mut focused = 1;
    for _ in 1..MAX_PANES_PER_TAB {
      focused = tree.split(focused, SplitAxis::SideBySide).unwrap();
    }
    assert_eq!(tree.panes().len(), MAX_PANES_PER_TAB);
    assert!(tree.split(focused, SplitAxis::SideBySide).is_none());
  }

  #[test]
  fn pane_focus_cycles_in_tree_order_and_wraps() {
    let mut tree = PaneTree::new(1);
    let second = tree.split(1, SplitAxis::SideBySide).unwrap();
    let third = tree.split(second, SplitAxis::Stacked).unwrap();
    tree.focus(1);
    assert_eq!(tree.next_focused(1), Some(second));
    assert_eq!(tree.next_focused(-1), Some(third));
    assert_eq!(tree.next_focused(0), None);
    tree.focus(second);
    assert_eq!(tree.next_focused(2), Some(1));
    tree.close(third);
    assert_eq!(tree.close(second), Some(1));
    tree.focus(1);
    assert_eq!(tree.next_focused(1), None);
  }

  fn nested_spec(root_ratio: f32, nested_ratio: f32) -> LayoutSpec {
    LayoutSpec::Split {
      axis: SplitAxis::SideBySide,
      ratio: root_ratio,
      first: Box::new(LayoutSpec::Split {
        axis: SplitAxis::Stacked,
        ratio: nested_ratio,
        first: Box::new(LayoutSpec::Leaf(1)),
        second: Box::new(LayoutSpec::Leaf(2)),
      }),
      second: Box::new(LayoutSpec::Leaf(3)),
    }
  }

  #[test]
  fn restored_ratios_are_projected_to_every_nested_split() {
    let tree = PaneTree::from_spec(&nested_spec(0.7, 0.2)).unwrap();
    assert_eq!(tree.split_ratio(&[]), Some(0.7), "根 split");
    assert_eq!(tree.split_ratio(&[0]), Some(0.2), "首子树内的 split");
    assert_eq!(tree.split_ratio(&[1]), None, "右子树是叶");
  }

  #[test]
  fn split_ratio_updates_are_clamped_to_usable_bounds() {
    let mut tree = PaneTree::from_spec(&nested_spec(0.7, 0.2)).unwrap();
    assert!(tree.update_split_ratio(&[], 0.01));
    assert_eq!(tree.split_ratio(&[]), Some(MIN_SPLIT_RATIO));
    assert!(tree.update_split_ratio(&[], 0.99));
    assert_eq!(tree.split_ratio(&[]), Some(MAX_SPLIT_RATIO));
    assert!(!tree.update_split_ratio(&[], f32::NAN));
  }

  #[test]
  fn nested_path_update_hits_only_the_named_split() {
    let mut tree = PaneTree::from_spec(&nested_spec(0.8, 0.4)).unwrap();
    assert!(tree.update_split_ratio(&[0], 0.6));
    assert_eq!(tree.split_ratio(&[]), Some(0.8), "根比例不受影响");
    assert_eq!(tree.split_ratio(&[0]), Some(0.6));
    assert!(!tree.update_split_ratio(&[0, 0], 0.5), "叶不是 split");
    assert!(!tree.update_split_ratio(&[2], 0.5), "越界分支不命中");
  }
}
