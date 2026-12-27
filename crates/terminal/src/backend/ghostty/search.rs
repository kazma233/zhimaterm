//! ghostty 后端的搜索（ADR-078，CORE-16–18）。
//!
//! 字面量搜索走 libghostty-vt Search（逐字节匹配但 ASCII 字母不区分大小写，
//! CORE-16：不再是共享层的智能大小写）；正则 / 区分大小写是本模块的
//! 应用层扩展（D3，沿用逐行扫描的实现；全词搜索无实现，文档不预告）。

use regex::{Regex, RegexBuilder};

use crate::backend::{GridPoint, GridReader, GridView, content_cells, line_search_left, line_search_right};

/// 一处应用层扩展的匹配：网格行号（以最新输出为锚）+ 起止列（含）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RegexMatch {
  pub line: i32,
  pub start_column: usize,
  pub end_column: usize,
}

/// 编译应用层扩展的正则。大小写智能只服务扩展路径（正则开关开着时）：
/// 模式含大写就区分大小写，全小写则不区分。
pub(super) fn compile(pattern: &str) -> Result<Regex, regex::Error> {
  let has_uppercase = pattern.chars().any(|character| character.is_uppercase());
  RegexBuilder::new(pattern).case_insensitive(!has_uppercase).build()
}

/// 找下一个匹配（扩展路径）：`origin` 是搜索的起点，`forward` 决定方向。
/// 扫描顺序是一圈：从起点行出发走到底（或顶），再绕回另一端。
pub(super) fn next_match(grid: &dyn GridView, regex: &Regex, origin: GridPoint, forward: bool) -> Option<RegexMatch> {
  let start = if forward {
    line_search_left(grid, origin)
  } else {
    line_search_right(grid, origin)
  };

  let mut first = None;
  for line in scan_lines(grid, start.line, forward) {
    let mut found = line_matches(grid, regex, line);
    if !forward {
      found.reverse();
    }
    for candidate in found {
      if first.is_none() {
        first = Some(candidate);
      }
      if qualifies(candidate, origin, start, forward) {
        return Some(candidate);
      }
    }
  }
  first
}

/// 整份网格（视口 + 全部滚动历史）的匹配总数。
pub(super) fn count_matches(grid: &dyn GridView, regex: &Regex) -> usize {
  let top = grid.topmost_line();
  let bottom = grid.bottommost_line();
  (top..=bottom).map(|line| line_matches(grid, regex, line).len()).sum()
}

/// 扫描的行顺序：走完一整圈。
fn scan_lines(grid: &dyn GridView, start: i32, forward: bool) -> Vec<i32> {
  let top = grid.topmost_line();
  let bottom = grid.bottommost_line();
  let mut lines = Vec::with_capacity((bottom - top + 1) as usize);
  if forward {
    lines.extend(start..=bottom);
    lines.extend(top..start);
  } else {
    lines.extend((top..=start).rev());
    lines.extend((start + 1..=bottom).rev());
  }
  lines
}

/// 匹配是否在起点之后（向前）或之前（向后）。
fn qualifies(found: RegexMatch, origin: GridPoint, start: GridPoint, forward: bool) -> bool {
  if forward {
    let point = GridPoint::new(found.line, found.start_column);
    point.line < start.line || point.line > origin.line || (point.line == origin.line && point.column >= origin.column)
  } else {
    let point = GridPoint::new(found.line, found.end_column);
    point.line > start.line || point.line < origin.line || (point.line == origin.line && point.column <= origin.column)
  }
}

/// 一行里的所有匹配。匹配文本只含基础字符：组合字符不参与匹配，宽字符
/// 的占位格不进文本，列号按实际格位记。
fn line_matches(grid: &dyn GridView, regex: &Regex, line: i32) -> Vec<RegexMatch> {
  let mut reader = GridReader::new(grid);
  reader.load(line);

  let mut text = String::new();
  let mut starts = Vec::new();
  let mut columns = Vec::new();
  for (column, cell) in content_cells(reader.cells()) {
    starts.push(text.len());
    columns.push(column);
    text.push(cell.c);
  }
  if text.is_empty() {
    return Vec::new();
  }

  let mut matches = Vec::new();
  for found in regex.find_iter(&text) {
    // 空匹配没法高亮，跳过
    if found.start() == found.end() {
      continue;
    }
    let start = char_index(&starts, found.start());
    let end = last_char_index(&starts, found.end());
    if start > end {
      continue;
    }
    matches.push(RegexMatch {
      line,
      start_column: columns[start],
      end_column: columns[end],
    });
  }
  matches
}

/// 字节偏移所在的字符下标。
fn char_index(starts: &[usize], byte: usize) -> usize {
  starts.partition_point(|&start| start <= byte).saturating_sub(1)
}

/// 字节偏移（不含）之前的最后一个字符下标。
fn last_char_index(starts: &[usize], byte: usize) -> usize {
  starts.partition_point(|&start| start < byte).saturating_sub(1)
}
