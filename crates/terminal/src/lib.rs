//! 终端模型：VT 解析后的屏幕状态与只读快照。
//!
//! 这里只处理终端语义与两后端共有的裁决规则，不涉及 UI 视图，也不持有
//! PTY；调用方是会话 worker（见 `session::worker`）。
//!
//! 终端核心（VT 解析 + 网格 + 滚动历史）在 `core` 里，是可替换的后端。
//! ADR-078 后，按键 / 鼠标 / 粘贴 / 焦点编码、选区与搜索由各后端按自己
//! 核心的原生方式实现（ghostty 走 libghostty-vt，alacritty 留最小编码与
//! 上游语义）；本层只保留中性数据面（画面快照、请求、链接识别、颜色
//! 解析）与鼠标归属裁决——两个后端不再被要求表现一致。

pub mod backend;
mod colors;
#[cfg(test)]
mod contract;
#[cfg(test)]
mod replay;
mod transcript;

use serde::{Deserialize, Serialize};

use regex::Regex;
use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Instant;
use zhimaterm_base::input::{CellSide, KeyInput, MouseAction, MouseGesture, WheelDirection};
use zhimaterm_base::theme::ColorScheme;

/// 滚动历史默认行数：与 alacritty_terminal 上游默认一致。终端模型的默认参数
/// 归这里，settings 的同名设置项缺省时引用它（依赖方向 settings → terminal）。
pub const DEFAULT_SCROLLING_HISTORY: usize = 10_000;

use self::backend::{GridCell, GridPoint, RowBuffer, TerminalCore};
use colors::{cursor_color, default_background, default_foreground, dim, resolve};

/// 窗口尺寸：查询应答（CSI 14t）要用的字符与像素尺寸。
pub use self::backend::WindowSize;

/// 回滚转录的持久化格式：编解码与逻辑行装配住 `terminal::transcript`
/// （文件格式与 VT 模型是两条变更轴，ADR-039/040）。
pub use transcript::{StoredLine, StoredRun, StoredStyle};

/// 终端核心提出的请求：核心只管语义，跨到 PTY 或 UI 的动作必须由外面执行。
/// 查询应答字节由各后端原生产生（ADR-060 步骤 1c，见 GLOSSARY「查询应答」），
/// `PtyWrite` 是应答的唯一通道；CSI 14t 由 worker 拼装（`TextAreaSizeRequest`）。
#[derive(Clone, Debug, PartialEq)]
pub enum TermRequest {
  /// 终端查询的应答（设备属性、状态、模式、颜色、尺寸）。必须写回 PTY，
  /// 否则前台程序收不到应答，会降级功能或等在超时上。
  PtyWrite(String),
  Title(String),
  ResetTitle,
  Bell,
  /// 前台程序请求把文本写入系统剪贴板（OSC 52）。读取请求由配置直接拒绝。
  ClipboardStore(String),
  /// 文本区像素尺寸查询（CSI 14t）：格像素尺寸由 worker 随 Resize 记账，
  /// 应答同样由 worker 侧拼。
  TextAreaSizeRequest,
  /// 鼠标指针形状可能变化（程序开关鼠标上报时会触发）。
  MouseCursorDirty,
  /// 程序要求的指针形状（OSC 22，ghostty 核心回调；ADR-078）。形状集合
  /// 能表达 OSC 22 的全部名字，映射到宿主光标样式由视图层做（未知形状
  /// 回落默认箭头）。
  PointerShape(PointerShape),
  /// 桌面通知（OSC 9 / OSC 777，ghostty 核心回调；CORE-22）。
  Notify {
    title: String,
    body: String,
  },
  /// 进度上报（OSC 9;4，ghostty 核心回调；CORE-23）。
  Progress(ProgressState),
  /// OSC 133 命令标记的当前全量列表（ghostty 核心回调；CORE-24）。
  /// 行号是「屏幕 + 滚动历史」坐标：0 = 历史最老一行，越大越新。
  CommandMarks(Arc<[CommandMark]>),
  /// 前台程序自报的工作目录（OSC 7 经 ghostty 核心 PWD 回调；CORE-21）。
  Cwd(PathBuf),
}

/// OSC 22 的指针形状（CORE-26）。名字是 W3C CSS cursor 与 Ghostty 的 X11
/// 别名的并集（同 nsgo 的映射表），宿主按视图层光标样式一一映射，
/// 没有对应样式的形状回落默认箭头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerShape {
  Default,
  Text,
  Pointer,
  Wait,
  Progress,
  Help,
  ContextMenu,
  Cell,
  Crosshair,
  VerticalText,
  Alias,
  Copy,
  Move,
  NoDrop,
  NotAllowed,
  Grab,
  Grabbing,
  AllScroll,
  ColResize,
  RowResize,
  NResize,
  EResize,
  SResize,
  WResize,
  NEResize,
  NWResize,
  SEResize,
  SWResize,
  EWResize,
  NSResize,
  NESWResize,
  NWSEResize,
  ZoomIn,
  ZoomOut,
}

/// OSC 9;4 的进度状态（CORE-23）。百分比 0–100，缺省为 None。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressState {
  Remove,
  Set { percent: Option<u8> },
  Error { percent: Option<u8> },
  Indefinite,
  Pause { percent: Option<u8> },
}

/// OSC 133 命令标记的种类（CORE-24）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandMarkKind {
  /// 提示符开始（OSC 133;A）。
  PromptStart,
  /// 命令输入开始（OSC 133;B）。
  InputStart,
  /// 命令开始执行 / 输出开始（OSC 133;C）。
  CommandStart,
  /// 命令结束（OSC 133;D）。
  CommandEnd,
}

/// 一条 OSC 133 命令标记。`line` 是「屏幕 + 滚动历史」行号（0 = 历史最老
/// 一行，与快照 `display_offset` 无关）；备用屏激活期间不产出标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandMark {
  pub line: usize,
  pub kind: CommandMarkKind,
  /// 命令文本（OSC 133;C 的 cmdline，或 B–C 之间标记输入格的捕获）。
  pub command: Option<Arc<str>>,
  /// 退出码（OSC 133;D 带出时才有）。
  pub exit_code: Option<i32>,
}

/// 快照导出 / 导入的失败原因（RS）。损坏或版本不符按 Invalid 处理——
/// 恢复路径据此走「没有可恢复内容」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
  /// 本后端核心不提供快照能力。
  Unsupported,
  /// 文件内容损坏、被截断、被篡改或 lib 版本不符。
  Invalid,
  /// 核心报告的其他失败（内存、IO）。
  Failed,
}

/// 指针越过视口边缘的纵向越界量（CORE-12 的生产入口）：载荷是越过
/// 边缘的像素量（视图层从指针事件直接得出）。上 = 越过视口上缘（向
/// 更早的历史滚），下 = 越过视口下缘。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VerticalOvershoot {
  Up(f64),
  Down(f64),
}

/// 一次空闲压缩步进的结果（RS-19 的调度输入）。`Unsupported` 与
/// `Complete` 必须分开：前者调度器该永久停排，后者只是等到下次输出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionStep {
  /// 平台 / 核心不支持历史压缩。
  Unsupported,
  /// 这一批做完了，还有后续批。
  Pending,
  /// 没有可继续的活了。
  Complete,
}

/// 命令标记导航的方向（UX-39/40）：上一个 = 更早的提示符，下一个 = 更晚的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkDirection {
  Previous,
  Next,
}

/// 从核心二进制快照构造 ghostty 后端（RS 恢复入口）的几何与设置组。
#[derive(Clone, Copy, Debug)]
pub struct RestoreGeometry {
  pub columns: usize,
  pub lines: usize,
  pub cell_width: u16,
  pub cell_height: u16,
  pub history: usize,
}

/// 核心在解析同一线程内同步回调，请求每轮都会被 worker 排空，
/// 因此队列不需要上界：生产者不可能跑在消费者前面。
/// 下划线样式（SGR 4 与 4:1–4:5 的五种下划线）。核心对同一格只保留一种。
///
/// SGR 21 的语义各实现不同（alacritty 后端随上游当 CancelBold，其余主流
/// 实现当双线），归各后端适配层决定，不进共享语义。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnderlineKind {
  #[default]
  None,
  Single,
  Double,
  Curly,
  Dotted,
  Dashed,
}

/// 一行内的连续同样式片段。
///
/// 终端里绝大多数格是同一套样式，逐格传输会把整屏放大成几千个对象；
/// 按 run 传递后，一屏通常只剩几十段，worker 与视图两侧的分配都降一到两个数量级。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRun {
  pub text: String,
  /// 这段占用的格数。等宽网格里文本长度不等于格数（宽字符占 2 格、组合字符占 1 格），
  /// 视图按它算宽度，命中测试也按它反推列号。
  pub columns: usize,
  pub foreground: u32,
  pub background: u32,
  pub bold: bool,
  pub italic: bool,
  pub strikethrough: bool,
  /// 隐藏文本（SGR 8）：占格、可选中复制，但不画字形。
  pub hidden: bool,
  pub underline: UnderlineKind,
  /// 下划线颜色（SGR 58）。None 表示跟文字同色；无下划线时恒为 None。
  pub underline_color: Option<u32>,
  pub selected: bool,
  pub cursor: bool,
  /// 块元素与制表线（U+2500–U+2570、U+2574–U+259F，█▀▄▌─│┌╭ 等）：视图
  /// 按格子几何绘制，不走字体字形。为真时这段只含几何绘制字符，不含
  /// 普通文字。
  pub block: bool,
  /// 该段命中的可点击目标（OSC 8 超链接或纯文本识别）。None 表示普通文本。
  pub link: Option<TerminalLink>,
}

/// 一段文本命中的可点击目标。URL 与本地文件路径是两类动作：打开动作
/// 分派、安全边界（路径仅本地会话响应，ADR-055）与行号定位都按变体走，
/// 视图不猜字符串形态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalLink {
  Url(Arc<str>),
  /// 纯文本识别出的路径原文（`~` 未展开，展开与存在性验证在视图层）与
  /// 可选的 `:行[:列]` 定位后缀。
  FilePath {
    path: Arc<str>,
    line: Option<u32>,
    column: Option<u32>,
  },
}

impl TerminalRun {
  /// 默认底色、无任何标记的段：行尾这种段可以整体省掉，容器底色已经覆盖。
  /// 默认前景/背景由当前主题决定，因此按调用方传入的主题值比较。
  fn is_default_style(&self, default_foreground: u32, default_background: u32) -> bool {
    !self.cursor
      && !self.selected
      && !self.bold
      && !self.italic
      && !self.strikethrough
      && !self.hidden
      && self.underline == UnderlineKind::None
      && self.foreground == default_foreground
      && self.background == default_background
  }
}

/// 去掉行尾的默认底色空白。必须按格裁掉尾部空格而不是整段丢弃：
/// 正文和它后面的空白样式相同、已经合并成一段，整段丢弃会把正文一起吃掉。
fn trim_trailing_blanks(runs: &mut Vec<TerminalRun>, scheme: &ColorScheme) {
  let Some(run) = runs.last_mut() else {
    return;
  };
  if !run.is_default_style(scheme.foreground, scheme.background) {
    return;
  }

  let trimmed = run.text.trim_end_matches(' ');
  if trimmed.len() == run.text.len() {
    return;
  }

  // 尾部只有空格，一格一个字符，不会出现宽字符占两格的情况
  run.columns -= run.text[trimmed.len()..].chars().count();
  run.text.truncate(trimmed.len());
  if run.columns == 0 {
    runs.pop();
  }
}

/// 纯文本 URL 识别的 scheme 白名单（ADR-002 的补充决定）：只认显式
/// http/https/ftp；file:// 与裸域名不识别——远端输出不可信，避免把
/// 任意词误当链接、避免诱导打开本地目标。引号与尖括号排除在外，
/// 使 "…"、<…>、markdown 链接的边界不进 URL。中文标点与制表线字符
/// （UX-06/07）也结束 URL：表格边框与 CJK 句读贴着 URL 出现时不应被
/// 吞进链接；URL 内部的中文与 ASCII 标点不受影响（UX-08）。
static PLAIN_URL: LazyLock<Regex> = LazyLock::new(|| {
  Regex::new(r#"(?i)(?:https?|ftp)://[^\s<>"'`\t\x{2500}-\x{259f}，。；：！？、（）《》「」『』“”‘’【】…]+"#).unwrap()
});

/// 相对路径悬停解析的 token 化（UX-10–17，同 nsgo link.go）：引号包裹是
/// 一个整体，未引号 token 到空白、尖括号、引号、反引号、竖线与制表线
/// 字符为止；引号剥离与首尾标点裁剪在 [`resolve_relative_path`] 里做。
static RELATIVE_TOKEN: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r#"'[^'\r\n]+'|"[^"\r\n]+"|[^\s<>"'`|\x{2500}-\x{259f}，。；：！？、]+"#).unwrap());

/// 相对路径解析的结果：折算出的路径原文与 `:行[:列]` 定位后缀。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedRelative {
  path: String,
  line: Option<u32>,
  column: Option<u32>,
}

/// token 是否带 URL scheme（UX-17）：`scheme:` 形态且 scheme 是合法
/// URL scheme 字符序列（字母开头，字母数字 + - .）。Windows 单字母盘符
/// （`C:\…`）不是 scheme，由调用方的解析层豁免。
fn is_scheme_token(token: &str) -> bool {
  let Some((scheme, rest)) = token.split_once(':') else {
    return false;
  };
  if scheme.is_empty() || !scheme.chars().next().unwrap().is_ascii_alphabetic() {
    return false;
  }
  let scheme_ok = scheme
    .chars()
    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
  // 冒号后跟数字是 `:行` 定位后缀（`src/main.rs:12`），不是 scheme
  scheme_ok && !rest.starts_with(|c: char| c.is_ascii_digit())
}

/// 剥掉 `:行[:列]` 定位后缀（UX-10）：行号是 1 起的正整数，列同理。
fn split_position_suffix(token: &str) -> (&str, Option<u32>, Option<u32>) {
  let Some((head, suffix)) = token.rsplit_once(':') else {
    return (token, None, None);
  };
  let parse = |value: &str| value.parse::<u32>().ok().filter(|n| *n > 0);
  match suffix.split_once(':') {
    Some((line, column)) => match (parse(line), parse(column)) {
      (Some(line), Some(column)) => (head, Some(line), Some(column)),
      _ => (token, None, None),
    },
    None if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) => {
      match parse(suffix) {
        Some(line) => (head, Some(line), None),
        // `C:` 这类盘符尾巴不是行号
        None => (token, None, None),
      }
    }
    None => (token, None, None),
  }
}

/// 相对路径 token 的悬停解析（存在性检查只在悬停路径上发生，UX-16）：
/// 剥首括号与尾部标点/定位后缀（同 nsgo 的裁剪阶梯），拼接目录后查
/// 文件系统。解析结果整组缓存，同一（目录, 原文）不再重复访问磁盘。
fn resolve_relative_path(directory: &std::path::Path, token: &str) -> Option<ResolvedRelative> {
  // 带 scheme 的 token 不是相对路径（UX-17）；Windows 单字母盘符豁免
  if is_scheme_token(token)
    && !(token.len() >= 2 && token.as_bytes()[1] == b':' && token.as_bytes()[0].is_ascii_alphabetic())
  {
    return None;
  }
  // 首部括号是包裹符
  let mut body = token.trim_start_matches(['(', '[', '{']);
  let (head, line, column) = split_position_suffix(body);
  body = head;
  // 尾部句子标点与闭括号是包裹/句读（nsgo 同款集合）
  body = body.trim_end_matches([')', ']', '}', ',', '.', ';', ':', '!', '?']);
  if body.is_empty() {
    return None;
  }
  // `~` 展开归视图层既有规则（ADR-055）；相对解析只服务裸相对路径
  if body.starts_with('~') || body.starts_with('/') || body.starts_with('\\') || body.contains(':') {
    return None;
  }
  let joined = directory.join(body);
  let metadata = std::fs::metadata(&joined).ok()?;
  // 编辑器语义是打开文本（ADR-055）：目录打不开；白名单与绝对路径的
  // 快照识别同口径，把二进制与无意义匹配挡在悬停之前
  let basename = body.rsplit(['/', '\\']).next().unwrap_or(body);
  let usable = metadata.is_file() && is_text_basename(basename);
  usable.then_some(ResolvedRelative {
    path: body.to_owned(),
    line,
    column,
  })
}

/// 纯文本路径识别（ADR-055）：绝对 POSIX 路径、`~/` 家目录前缀与
/// Windows 盘符三种形态，段字符集含 unicode 字母（中文文件名），
/// 尾部可选 `:行[:列]` 定位后缀交给编辑器。相对路径不识别——屏幕旧行
/// 对应的 cwd 无法追溯，误报远多于收益。
static PLAIN_PATH: LazyLock<Regex> = LazyLock::new(|| {
  Regex::new(r"(?:/|~/|[A-Za-z]:[\\/])(?:[\w.\-@+]+[\\/])*[\w.\-@+]+(?::(\d{1,7})(?::(\d{1,7}))?)?").unwrap()
});

/// 路径识别的文本后缀白名单（ADR-055）：编辑器语义是打开文本，白名单
/// 把二进制与无意义匹配拦在识别层，三平台（本地/远程会话）口径一致。
static TEXT_SUFFIXES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
  [
    "rs",
    "py",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "json",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "cxx",
    "java",
    "kt",
    "swift",
    "m",
    "mm",
    "go",
    "rb",
    "php",
    "sh",
    "bash",
    "zsh",
    "fish",
    "lua",
    "pl",
    "r",
    "cs",
    "fs",
    "scala",
    "sql",
    "html",
    "htm",
    "xml",
    "css",
    "scss",
    "sass",
    "less",
    "md",
    "markdown",
    "rst",
    "txt",
    "csv",
    "tsv",
    "log",
    "env",
    "properties",
    "gradle",
    "vue",
    "svelte",
    "cmake",
    "mk",
    "lock",
  ]
  .into_iter()
  .collect()
});

/// 无后缀（含 dotfile）的知名文本文件名白名单：按完整名匹配，与
/// [`TEXT_SUFFIXES`] 互补覆盖 Makefile、`.gitignore` 这类无后缀形态。
static TEXT_FILENAMES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
  [
    "makefile",
    "dockerfile",
    "license",
    "readme",
    "changelog",
    "contributing",
    "authors",
    "notice",
    ".gitignore",
    ".gitattributes",
    ".dockerignore",
    ".editorconfig",
    ".env",
    ".bashrc",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".bash_profile",
    ".vimrc",
    ".gitconfig",
    ".npmrc",
  ]
  .into_iter()
  .collect()
});

/// 路径 basename 是否在文本白名单内。dotfile 与无后缀名按完整名查，
/// 其余按最后一个点切出的后缀查（大小写不敏感）。
fn is_text_basename(name: &str) -> bool {
  if name.starts_with('.') || !name.contains('.') {
    TEXT_FILENAMES.contains(name.to_ascii_lowercase().as_str())
  } else {
    name
      .rsplit_once('.')
      .is_some_and(|(_, suffix)| TEXT_SUFFIXES.contains(suffix.to_ascii_lowercase().as_str()))
  }
}

/// 段字符是否属于 [`PLAIN_PATH`] 的段字符集 `[\w.\-@+]` 的 ASCII 部分：
/// 用于判断匹配是否贴在更长 token 的中段（`x~/a`、`ab/usr/bin` 都不是
/// 独立路径）。与 URL 的同类检查一致只看 ASCII——中文文件名在段内
/// （unicode `\w`）识别，但中文前缀不把后续绝对路径当词中片段。
fn is_path_char(c: char) -> bool {
  c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '@' | '+')
}

/// 去掉路径匹配尾部的句点/逗号/分号（`句子末尾的 /path/to/file.rs.`）。
/// 冒号不在其中——`:` 已被行号捕组消化，落在尾部的孤立冒号属于文件名。
fn trim_path_tail(path: &str) -> &str {
  path.trim_end_matches(['.', ',', ';'])
}

/// 拼出 path 本体的字节长度：整条匹配去掉 `:行[:列]` 后缀（每段前各带一个冒号）。
fn path_part_len(line: Option<regex::Match<'_>>, column: Option<regex::Match<'_>>) -> usize {
  line.map_or(0, |m| m.as_str().len() + 1) + column.map_or(0, |m| m.as_str().len() + 1)
}

/// 去掉匹配尾部的句子标点。闭括号只在打破配对时才剥，
/// 否则 wiki 风格的 `…/Foo_(bar)` 会被切掉合法的尾括号。
fn trim_url_tail(url: &str) -> &str {
  let mut end = url.len();
  while let Some(last) = url[..end].chars().next_back() {
    let rest = &url[..end - last.len_utf8()];
    let cut = if matches!(
      last,
      '.' | ',' | ';' | ':' | '!' | '?' | '。' | '、' | '，' | '；' | '：' | '！' | '？' | '”'
    ) {
      true
    } else {
      let (open, close) = match last {
        ')' => ('(', ')'),
        ']' => ('[', ']'),
        '}' => ('{', '}'),
        '）' => ('（', '）'),
        _ => break,
      };
      rest.matches(open).count() <= rest.matches(close).count()
    };
    if !cut {
      break;
    }
    end = rest.len();
  }
  &url[..end]
}

/// 选区语义：单击是精确选区，双击按词（含括号配对），三击按行，Alt 拖动是矩形块。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
  Simple,
  Word,
  Line,
  Block,
}

/// 搜索方向（ADR-015）：Forward 找更晚的内容（回车），Backward 找更早的（⇧回车）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchDirection {
  Forward,
  Backward,
}

/// 一次搜索的反馈，供搜索条展示；匹配高亮不走这里（进画面帧）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchOutcome {
  /// 命中：匹配首行的网格行号（0 = 屏幕首行，负数 = 历史）与整份网格
  /// （视口 + 滚动历史）的匹配总数
  Matched { line: i32, total: usize },
  /// 有模式串但一处都没命中（搜索条按总数 0 展示）
  NoMatch,
  /// 模式串编译失败（仅正则模式可能出现）
  InvalidPattern,
}

impl SearchOutcome {
  /// 命中的匹配首行；未命中返回 None。
  pub fn line(&self) -> Option<i32> {
    match self {
      SearchOutcome::Matched { line, .. } => Some(*line),
      SearchOutcome::NoMatch | SearchOutcome::InvalidPattern => None,
    }
  }

  /// 搜索条展示的匹配总数：命中带实际值，无匹配为 0，正则无效没有
  /// 可数的结果（None = 展示层不渲染计数区）。
  pub fn total(&self) -> Option<usize> {
    match self {
      SearchOutcome::Matched { total, .. } => Some(*total),
      SearchOutcome::NoMatch => Some(0),
      SearchOutcome::InvalidPattern => None,
    }
  }

  /// 模式串是否编译失败（搜索条据此把输入框标红）。
  pub fn is_invalid(&self) -> bool {
    matches!(self, SearchOutcome::InvalidPattern)
  }
}

impl SelectionKind {
  /// 点击次数 → 选区语义：双击按词、三击按行，更多次回到精确选区。
  pub fn from_click_count(click_count: usize) -> Self {
    match click_count {
      2 => Self::Word,
      3 => Self::Line,
      _ => Self::Simple,
    }
  }
}

/// 光标形状（DECSCUSR `CSI Ps SP q`），面向视图的三态。隐藏不在这里表达——隐藏时
/// 没有任何 run 带 `cursor` 标记。上游 `CursorShape` 的 HollowBlock 只能来自配置
/// 默认值，核心不会主动产生，并入 Block。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorKind {
  #[default]
  Block,
  Beam,
  Underline,
}

/// 光标所在的视口格（列、行）与该格的有效前景色。
///
/// 位置与可见性分开记录：run 上的 `cursor` 标记只管画不画光标块，程序用 DECTCEM
/// 隐藏光标后没有任何 run 带它；而 pi 这类自绘光标的 TUI 正是先把硬件光标停在
/// 输入处再隐藏，指望终端据此锚定输入法。候选窗与组合文本都按这里锚定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorCell {
  pub column: usize,
  pub row: usize,
  /// 该格折算后的前景色（反相、变暗已应用）：组合文本沿用它。
  pub foreground: u32,
}

/// 图像放置的绘制层：kitty 图像协议的 z 序三档（ADR-065）。绘制顺序按
/// 上游头文件口径：背景下 → 格背景 → 文字下 → 文字 → 文字上，层内按 z
/// 升序——层就是 z 序的粗分档，视图不再自己解释原始 z 值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageLayer {
  BelowBackground,
  BelowText,
  AboveText,
}

/// 图像位图：核心存储里已解码（PNG/zlib 入库前解好），归一 RGBA8。
/// 像素本体 `Arc` 共享：同一图像多放置、快照跨帧引用都不复制。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageBitmap {
  pub width: u32,
  pub height: u32,
  /// RGBA8，`len == width * height * 4`。
  pub pixels: Arc<[u8]>,
}

/// 图像采样矩形（图像像素坐标）：放置只画位图的这个子区。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageSourceRect {
  pub x: u32,
  pub y: u32,
  pub width: u32,
  pub height: u32,
}

/// 一个图像放置：渲染态给出的绘制元数据 + 位图引用（ADR-065）。
///
/// 视口列/行以视口左上格为原点、已按回看偏移折算（可为负 = 已滚入
/// 历史）；绘制矩形 = 视口原点 + (列×格宽 + 水平偏移, 行×格高 +
/// 垂直偏移)，尺寸 `pixel_width × pixel_height`（程序可要求缩放显示）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePlacement {
  pub image_id: u32,
  /// 像素代数：位图内容任何变化（重发、换帧）都会改变；与 `image_id`
  /// 一起构成后端像素缓存与视图纹理缓存的键。
  pub generation: u64,
  pub viewport_col: i32,
  pub viewport_row: i32,
  pub cell_offset_x: u32,
  pub cell_offset_y: u32,
  pub pixel_width: u32,
  pub pixel_height: u32,
  pub source: ImageSourceRect,
  pub layer: ImageLayer,
  /// 层内次序，小者先画。
  pub z: i32,
  pub bitmap: Arc<ImageBitmap>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSnapshot {
  pub columns: usize,
  pub rows: Vec<Vec<TerminalRun>>,
  pub display_offset: usize,
  pub history_size: usize,
  /// 光标所在格，与可见性无关；只在回看历史、光标滚出视口时为 None。
  pub cursor_cell: Option<CursorCell>,
  /// 备用屏是否激活（vim/htop 等全屏程序在跑）：关闭确认据此判定。
  pub alt_screen: bool,
  /// 当前屏的图像放置（ADR-065，ghostty 后端才有数据）：备用屏激活时
  /// 只带备用屏的放置，主屏图像被隔离。
  pub images: Vec<ImagePlacement>,
  /// 当前搜索匹配的高亮（ADR-015）：视口行号 + 列区间（尾列为排他端）。
  /// 单次匹配不跨行，因此至多一段；没有活动匹配时为 None。
  pub search_highlight: Option<SearchHighlight>,
  /// 光标块的有效填充色（ADR-022 决策 7）：程序改写（OSC 12）优先，
  /// 否则主题光标色。快照携带它，绘制侧每帧现读。
  pub cursor_color: u32,
  /// 终端默认前景色：程序改写（OSC 10）优先，否则主题前景色。
  /// 组合文本（输入法 preedit）画在自己的底色上，文字就用它。
  pub default_foreground: u32,
  /// 终端默认背景色：程序改写（OSC 11）优先，否则主题背景色。
  /// 组合文本的底色就是它——组合内容要盖住应用画在那一格的内容。
  pub default_background: u32,
  /// 光标形状：程序经 DECSCUSR 设置（vim 插入模式的竖线），默认块状。
  pub cursor_shape: CursorKind,
  /// 程序是否要求光标闪烁（DECSCUSR 的奇数档或模式 12）。节律由视图掌握。
  pub cursor_blinking: bool,
  /// 应用光标模式（DECCKM）：方向键与 Home/End 走 SS3。只作投影，
  /// 编码仍由 worker 持有的后端模式决定。
  pub application_cursor: bool,
  /// bracketed paste（私有模式 2004）。只作投影，粘贴包裹仍由 worker 编码。
  pub bracketed_paste: bool,
  /// 需要 worker 编码的增强键盘协议：ghostty kitty flags 非零或
  /// modifyOtherKeys 生效；alacritty 在上游 kitty 关闭时恒 false。
  pub kitty_keyboard: bool,
}

/// 一行上的搜索高亮：`columns` 是格坐标的半开区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHighlight {
  pub row: usize,
  pub columns: Range<usize>,
}

impl TerminalSnapshot {
  /// 画面帧按行拼回文本：run 已把同样式连续格合并，这里还原成便于断言
  /// 的纯文本形式。测试共用同一份拼法（e2e 与模型契约测试）。
  pub fn rendered_text(&self) -> String {
    self
      .rows
      .iter()
      .map(|row| row.iter().map(|run| run.text.as_str()).collect::<String>())
      .collect::<Vec<_>>()
      .join("\n")
  }
}

/// 构造 run 时用于比较的样式键：与 `TerminalRun` 的样式部分一一对应。
#[derive(Clone, Copy, PartialEq, Eq)]
struct RunStyle {
  foreground: u32,
  background: u32,
  bold: bool,
  italic: bool,
  strikethrough: bool,
  hidden: bool,
  underline: UnderlineKind,
  underline_color: Option<u32>,
  selected: bool,
  cursor: bool,
  block: bool,
}

/// 块元素（U+2580–U+259F：█▀▄▌▐░▒▓ 与象限等）与制表线（U+2500–U+2570、
/// U+2574–U+257F：─│┌┼╭ 等，含双线与虚线）。TUI 的边框、块状 art、进度条、
/// sparkline 用它们拼图，几何定义在 Unicode 字符表里，终端要按格子精确
/// 绘制而不是依赖字体字形（字形的行框与取整后的格高对不齐，逐行留缝，
/// 竖线在行边界断成虚线）。对角线 ╱╲╳（U+2571–U+2573）不在此列：轴对齐
/// 矩形画不出斜线，且它们单格内不成缝，继续走字形路径。
pub fn is_block_element(c: char) -> bool {
  matches!(
      c,
      '\u{2500}'..='\u{2570}' | '\u{2574}'..='\u{257F}' | '\u{2580}'..='\u{259F}'
  )
}

/// 鼠标手势的归属裁决（[`TerminalModel::dispatch_mouse`] 的结果）。
#[derive(Debug, PartialEq)]
pub enum MouseDispatch {
  /// 写给前台程序的字节；空 = 程序接管了鼠标，但该手势在当前协议下无需上报
  Program(Vec<u8>),
  /// 本地处理：选区与滚动历史
  Local,
}

/// 终端尺寸（列、行）。
#[derive(Clone, Copy)]
struct Size {
  columns: usize,
  lines: usize,
}

pub struct TerminalModel {
  /// 终端核心后端：VT 解析、网格与滚动历史的唯一所有者。
  core: Box<dyn TerminalCore>,
  /// 行缓冲：链接识别按行读网格时复用，避免每帧重新分配。
  buffer: RowBuffer,
  /// 视口帧：快照的一次性物化结果，跨帧复用容量（ADR-051 §2.2）。
  viewport: backend::ViewportFrame,
  /// 当前尺寸：视口坐标的基准，与后端同步。
  size: Size,
  /// 当前单元格像素：与 `size` 一起构成完整几何，经
  /// [`apply_geometry`](Self::apply_geometry) 整体落到后端。
  cell_px: (u16, u16),
  /// 当前主题的配色方案：网格存的是语义色，每帧快照时才按它解析成 RGB。
  scheme: Arc<ColorScheme>,
  /// 相对路径识别的目录（UX-10–17）：最近一次 `Cwd(PathBuf)` 请求的值；
  /// None = 尚未上报（WSL 会话恒 None）。存在性判定只在悬停时做。
  link_directory: Option<std::path::PathBuf>,
  /// （目录, 原文）→ 悬停解析缓存（UX-15/16）：存在时是折算出的路径与
  /// `:行[:列]` 定位；不存在为 None。目录变化时清空。
  link_existence: std::collections::HashMap<(Option<std::path::PathBuf>, String), Option<ResolvedRelative>>,
}

impl TerminalModel {
  /// 默认历史上限的构造（测试/回放）：生产路径按设置显式给出上限
  /// （ADR-035，经 `with_backend`）。
  /// 不加 `cfg(test)`：消费方在另一个 crate 里，依赖方按测试编译时不会
  /// 带上本 crate 的 cfg(test)。
  pub fn new(columns: usize, lines: usize) -> Self {
    Self::with_scheme_and_history(
      backend::BackendKind::Alacritty,
      columns,
      lines,
      Arc::new(zhimaterm_base::theme::default_theme().scheme),
      DEFAULT_SCROLLING_HISTORY,
    )
  }

  /// 按显式滚动历史上限构造（ADR-035）；生产路径经 `with_backend` 传入，
  /// 本构造留给测试。
  #[cfg(test)]
  pub fn with_history(columns: usize, lines: usize, history: usize) -> Self {
    Self::with_scheme_and_history(
      backend::BackendKind::Alacritty,
      columns,
      lines,
      Arc::new(zhimaterm_base::theme::default_theme().scheme),
      history,
    )
  }

  /// 按指定后端构造（ADR-050）：后端随会话配置选定，之后不变。
  pub fn with_backend(backend: backend::BackendKind, columns: usize, lines: usize, history: usize) -> Self {
    Self::with_scheme_and_history(
      backend,
      columns,
      lines,
      Arc::new(zhimaterm_base::theme::default_theme().scheme),
      history,
    )
  }

  #[cfg(test)]
  pub fn with_scheme(columns: usize, lines: usize, scheme: Arc<ColorScheme>) -> Self {
    Self::with_scheme_and_history(
      backend::BackendKind::Alacritty,
      columns,
      lines,
      scheme,
      DEFAULT_SCROLLING_HISTORY,
    )
  }

  fn with_scheme_and_history(
    backend: backend::BackendKind,
    columns: usize,
    lines: usize,
    scheme: Arc<ColorScheme>,
    history: usize,
  ) -> Self {
    let mut model = Self {
      core: backend::create_backend(backend, columns, lines, history),
      buffer: RowBuffer::default(),
      viewport: backend::ViewportFrame::new(),
      size: Size { columns, lines },
      cell_px: (0, 0),
      scheme,
      link_directory: None,
      link_existence: std::collections::HashMap::new(),
    };
    model.push_theme_defaults();
    model
  }

  /// 运行时切换配色方案：网格存的是语义色，下一次快照即按新方案解析。
  pub fn set_scheme(&mut self, scheme: Arc<ColorScheme>) {
    self.scheme = scheme;
    self.push_theme_defaults();
  }

  /// 把主题默认色推给后端：颜色查询应答的输入（ADR-060 步骤 1c）——ghostty
  /// 推给核心自答，alacritty 存 `ThemeDefaults`。语义色 → RGB 的
  /// 换算与快照解析同一套。
  fn push_theme_defaults(&mut self) {
    let scheme = Arc::clone(&self.scheme);
    let mut ansi = [backend::Rgb { r: 0, g: 0, b: 0 }; 16];
    for (index, rgb) in ansi.iter_mut().enumerate() {
      *rgb = colors::u32_to_rgb(scheme.ansi[index]);
    }
    self.core.set_theme_defaults(
      colors::u32_to_rgb(scheme.foreground),
      colors::u32_to_rgb(scheme.background),
      colors::u32_to_rgb(scheme.cursor),
      &ansi,
    );
  }

  /// 切换 ⌥ 键语义（ADR-033）：转交后端编码器（ghostty 映射为库的
  /// option_as_alt 选项，alacritty 按合成字符与基础键码取舍）。
  pub fn set_option_as_alt(&mut self, enabled: bool) {
    self.core.set_option_as_alt(enabled);
  }

  /// 运行时调整滚动历史上限（ADR-035）：后端按新值截断/扩容历史
  /// 缓冲并全量置脏；调小截掉超出部分是既定语义，不做额外确认。
  pub fn set_scrolling_history(&mut self, lines: usize) {
    self.core.set_scrolling_history(lines);
  }

  /// 取出上次解析产生的全部请求。worker 每轮排空一次，先应答查询再写回，
  /// 顺序与前台程序的输出顺序一致。
  pub fn take_requests(&mut self) -> Vec<TermRequest> {
    self.core.take_requests()
  }

  pub fn advance(&mut self, bytes: &[u8]) {
    self.core.advance(bytes);
  }

  /// 同步输出（私有模式 2026）的超时时刻。BSU 之后核心把输出全部缓冲，
  /// 等 ESU 再一次性回放；程序崩溃或断流导致 ESU 永不到达时，宿主必须
  /// 在这个时刻之后调 `stop_sync`，否则画面冻结到缓冲攒满 2 MiB——
  /// 核心只记录时刻，不自己比较时间。
  pub fn sync_deadline(&self) -> Option<Instant> {
    self.core.sync_deadline()
  }

  /// kitty 图像协议是否随当前后端的核心编译启用（ADR-065）：false 时
  /// 图像序列被核心消费并忽略，快照 `images` 恒空。能力由链接的核心
  /// 构建决定，不在用户手里；契约测试据此分档断言。
  pub fn image_protocol_enabled(&self) -> bool {
    self.core.image_protocol_enabled()
  }

  /// 强制结束同步输出，把缓冲的输出回放进网格。超时兜底专用；正常的 ESU 由核心自己处理。
  pub fn stop_sync(&mut self) {
    self.core.stop_sync();
  }

  /// 把一份几何整体落到后端：行列与单元格像素一次生效。几何查询的自答
  /// （CSI 14t 等）与图像放置模板都以核心侧格像素为准，只更新一半会让
  /// 核心停在另一半的旧值上——会话启动时只按行列建模型，新会话在窗口
  /// 变化前像素查询不应答、图像不显示（ADR-065 修订 1）。
  pub fn apply_geometry(&mut self, columns: usize, lines: usize, cell_width: u16, cell_height: u16) {
    self.size = Size {
      columns: columns.max(2),
      lines: lines.max(1),
    };
    self.set_cell_pixels(cell_width, cell_height);
  }

  /// 改行列，单元格像素沿用当前值。
  pub fn resize(&mut self, columns: usize, lines: usize) {
    let (cell_width, cell_height) = self.cell_px;
    self.apply_geometry(columns, lines, cell_width, cell_height);
  }

  /// 改单元格像素，行列沿用当前值；立即整体同步到后端，不等下一次
  /// resize。
  pub fn set_cell_pixels(&mut self, width: u16, height: u16) {
    self.cell_px = (width, height);
    let Size { columns, lines } = self.size;
    self.core.resize(columns, lines, width, height);
  }

  /// 按行滚动视口。正值表示回看更早的历史，负值回到更近的输出。
  pub fn scroll(&mut self, lines: i32) {
    self.core.scroll(lines);
  }

  pub fn scroll_to_bottom(&mut self) {
    self.core.scroll_to_bottom();
  }

  pub fn display_offset(&self) -> usize {
    self.core.display_offset()
  }

  /// 执行一次搜索（ADR-015 口径随 ADR-078 分后端）：字面与正则的实现、
  /// 大小写规则与匹配边界都由后端按自己核心的原生方式给出（ghostty 字面量
  /// 走 libghostty-vt Search，正则是应用层扩展；alacritty 走上游
  /// `RegexSearch`）。命中即更新当前匹配（快照据此生成高亮）并把匹配行
  /// 滚进视口，同时回报整份网格的匹配总数。
  pub fn search(&mut self, pattern: &str, regex_enabled: bool, direction: SearchDirection) -> SearchOutcome {
    if pattern.is_empty() {
      self.core.clear_search();
      return SearchOutcome::NoMatch;
    }
    self.core.search(pattern, regex_enabled, direction)
  }

  /// 清掉当前匹配与高亮（关闭搜索条时）。
  pub fn clear_search(&mut self) {
    self.core.clear_search();
  }

  /// 鼠标按下：以当前格建立新选区。选区语义由点击次数与修饰键决定，
  /// 实现归各后端（ghostty 走 libghostty-vt Selection gesture，alacritty
  /// 走上游 `Selection`）。
  pub fn begin_selection(&mut self, column: usize, row: usize, side: CellSide, kind: SelectionKind) {
    self.core.begin_selection(column, row, side, kind);
  }

  /// 拖拽中：把选区终点移到新的格。
  pub fn extend_selection(&mut self, column: usize, row: usize, side: CellSide) {
    self.core.extend_selection(column, row, side);
  }

  /// 拖拽延伸 + 视口边缘越界量（CORE-12）：指针越过视口上/下缘时由
  /// 视图层传入越界像素量，支持边缘自动滚动的后端滚视口并续上选区。
  pub fn extend_selection_over(
    &mut self,
    column: usize,
    row: usize,
    side: CellSide,
    overshoot: Option<VerticalOvershoot>,
  ) {
    self.core.extend_selection_over(column, row, side, overshoot);
  }

  /// 松开鼠标：拖出范围时保留选区；单击留下的残留高亮被清掉。
  /// 返回是否真的清除了选区，调用方据此决定要不要重画。
  pub fn finish_selection(&mut self) -> bool {
    self.core.finish_selection()
  }

  pub fn clear_selection(&mut self) {
    self.core.clear_selection();
  }

  pub fn selection_is_empty(&self) -> bool {
    self.core.selection_is_empty()
  }

  /// 选区文本：ghostty 按 Ghostty 口径（软换行拼接、行尾空白裁剪，
  /// libghostty-vt Formatter）；alacritty 按上游语义。
  pub fn selection_text(&self) -> Option<String> {
    self.core.selection_text().filter(|text| !text.is_empty())
  }

  /// 当前终端尺寸（列、行），尺寸应答需要。
  pub fn size(&self) -> (usize, usize) {
    (self.size.columns, self.size.lines)
  }

  /// 命令标记导航（CORE-24 / UX-39–43）：滚到上一个 / 下一个提示符，
  /// 返回视口是否移动。没有标记或备用屏期间无动作。
  pub fn jump_mark(&mut self, direction: MarkDirection) -> bool {
    self.core.jump_mark(direction)
  }

  /// 是否存在命令标记（导航键有没有动作的判据）。
  pub fn has_marks(&self) -> bool {
    self.core.has_marks()
  }

  /// 导出核心的二进制状态快照（RS，ghostty 后端提供）。
  pub fn export_snapshot(&mut self) -> Result<Vec<u8>, SnapshotError> {
    self.core.export_snapshot()
  }

  /// 空闲压缩步进（RS-19，ghostty 后端提供）：做一批有上限的压缩工作。
  /// `Unsupported` 与 `Complete` 要分开：前者调度器该永久停排。
  pub fn compress_step(&mut self) -> CompressionStep {
    self.core.compress_step()
  }

  /// 压缩活动代数（RS-19 的调度输入）：变化时才重新安排后续批次。
  pub fn compression_activity(&self) -> u64 {
    self.core.compression_activity()
  }

  /// kitty 动画推进到 now_ms（GX-04），返回下一帧时刻；没有播放中的动画
  /// 为 None。时刻用调用方自己的单调毫秒时钟，跨调用保持同一时钟。
  pub fn animation_tick(&mut self, now_ms: u64) -> Option<u64> {
    self.core.animation_tick(now_ms)
  }

  /// 设置当前配色明暗（CORE-25）：COLOR_SCHEME 查询应答的输入；程序开启
  /// 模式 2031 时变化会主动上报（ghostty 后端）。
  pub fn set_color_scheme_dark(&mut self, dark: bool) {
    self.core.set_color_scheme_dark(dark);
  }

  /// kitty 图像介质放开（GX-06）：本地会话 file/temp/shared 全开，
  /// worker 启动时调用一次。
  pub fn set_kitty_image_media(&mut self, file: bool, temp_file: bool, shared_memory: bool) {
    self.core.set_kitty_image_media(file, temp_file, shared_memory);
  }

  /// 从核心二进制快照构造 ghostty 后端（RS 恢复入口）。`divider` 是
  /// 「上次会话结束于…」分界行；几何与历史上限按当前会话设置。恢复
  /// 整形由核心解释普通 VT 字节完成，期间不产生请求、不外泄。
  pub fn restore_ghostty_from_snapshot(
    snapshot: &[u8],
    geometry: RestoreGeometry,
    divider: &str,
    scheme: Arc<ColorScheme>,
  ) -> Result<Self, SnapshotError> {
    let RestoreGeometry {
      columns,
      lines,
      cell_width,
      cell_height,
      history,
    } = geometry;
    let mut model = Self {
      core: backend::create_restored_ghostty(snapshot, columns, lines, cell_width, cell_height, history, divider)?,
      buffer: RowBuffer::default(),
      viewport: backend::ViewportFrame::new(),
      size: Size {
        columns: columns.max(2),
        lines: lines.max(1),
      },
      cell_px: (cell_width, cell_height),
      scheme,
      link_directory: None,
      link_existence: std::collections::HashMap::new(),
    };
    model.push_theme_defaults();
    Ok(model)
  }

  pub fn snapshot(&mut self) -> TerminalSnapshot {
    // 一次物化整屏：批量核心（ghostty）在这里做唯一一次渲染态更新，
    // 行式后端走默认实现逐行读（ADR-051 §2.2）
    self.core.read_viewport(&mut self.viewport);
    let display_offset = self.viewport.offset;
    let history_size = self.viewport.history;
    let modes = self.core.modes();
    let cursor_state = self.viewport.cursor;
    let palette = self.core.palette();
    let selection = self.core.selection_range();
    let cursor_visible = cursor_state.visible;
    let cursor_shape = cursor_state.shape;
    let cursor_blinking = cursor_state.blinking;
    let viewport_cursor_line = cursor_state.line + display_offset as i32;
    let mut rows = Vec::with_capacity(self.size.lines);
    let mut cursor_cell = None;
    // 纯文本链接识别按软换行逻辑行拼接进行（ADR-002 修订），整视口一次预计算
    let plain_links = self.viewport_plain_links();
    // 格文本 scratch：开新段才克隆，段内合并零分配
    let mut cell_text = String::new();

    for row in 0..self.size.lines {
      // 视口帧的第 row 行就是画面第 row 行（回看偏移已反映在帧内）
      let cells: &[GridCell] = self
        .viewport
        .rows
        .get(row)
        .map_or(&[], |buffer| buffer.cells.as_slice());
      // 视口第 row 行对应网格中的历史行 row - display_offset：负值即回看的历史
      let grid_line = row as i32 - display_offset as i32;
      let plain_links = &plain_links[row];
      let mut runs: Vec<TerminalRun> = Vec::new();
      let mut current: Option<RunStyle> = None;
      let mut current_link: Option<TerminalLink> = None;
      let mut previous_wide = false;

      for (column, cell) in backend::display_cells(cells) {
        let mut foreground = resolve(cell.fg, palette, &self.scheme);
        let mut background = resolve(cell.bg, palette, &self.scheme);
        if cell.inverse {
          std::mem::swap(&mut foreground, &mut background);
        }
        if cell.dim {
          foreground = dim(foreground);
        }

        // 下划线颜色只在真有下划线时记录：孤立的 SGR 58 不该把段切开
        let underline = cell.underline;
        let underline_color = (underline != UnderlineKind::None)
          .then_some(cell.underline_color)
          .flatten()
          .map(|color| resolve(color, palette, &self.scheme));
        let at_cursor = viewport_cursor_line == row as i32 && cursor_state.column == column;
        let style = RunStyle {
          foreground,
          background,
          // BOLD_ITALIC 同时含 BOLD 与 ITALIC 位，两边各自判自己的位
          bold: cell.bold,
          italic: cell.italic,
          strikethrough: cell.strikethrough,
          hidden: cell.hidden,
          underline,
          underline_color,
          selected: selection
            .as_ref()
            .is_some_and(|range| range.contains(GridPoint::new(grid_line, column))),
          cursor: cursor_visible && at_cursor,
          block: is_block_element(cell.c),
        };
        if at_cursor {
          cursor_cell = Some(CursorCell {
            column,
            row,
            foreground: style.foreground,
          });
        }
        // 宽字符占两格，尾格已被跳过，这里按格数累计而不是按字符数
        let wide = cell.width == 2;
        let columns = if wide { 2 } else { 1 };

        cell_text.clear();
        cell_text.push(cell.c);
        if let Some(zerowidth) = &cell.zerowidth {
          cell_text.push_str(zerowidth);
        }

        // 链接也是段的一部分：鼠标悬停与点击都按段判定，跨链接不能合并。
        // 显式 OSC 8 优先，纯文本识别兜底（URL 表先填、路径表补空位）。
        // 快门命中的行链接表为空，get 安全取用。
        let link = match &cell.link {
          Some(hyperlink) => Some(TerminalLink::Url(hyperlink.clone())),
          None => plain_links.get(column).cloned().flatten(),
        };

        // 宽字符必须单独成段：它来自回退字体，字宽未必正好两格，
        // 独立成段才能在视图中居中绘制；与相邻半角格合并会左右都错位。
        let mergeable = current == Some(style) && !wide && !previous_wide && current_link == link;
        match runs.last_mut() {
          Some(run) if mergeable => {
            run.text.push_str(&cell_text);
            run.columns += columns;
          }
          _ => {
            runs.push(TerminalRun {
              text: cell_text.clone(),
              columns,
              foreground: style.foreground,
              background: style.background,
              bold: style.bold,
              italic: style.italic,
              strikethrough: style.strikethrough,
              hidden: style.hidden,
              underline: style.underline,
              underline_color: style.underline_color,
              selected: style.selected,
              cursor: style.cursor,
              block: style.block,
              link: link.clone(),
            });
            current = Some(style);
            current_link = link;
          }
        }
        previous_wide = wide;
      }

      trim_trailing_blanks(&mut runs, &self.scheme);
      rows.push(runs);
    }

    let cursor = cursor_color(palette, &self.scheme);
    let foreground = default_foreground(palette, &self.scheme);
    let background = default_background(palette, &self.scheme);
    TerminalSnapshot {
      columns: self.size.columns,
      rows,
      display_offset,
      history_size,
      cursor_cell,
      alt_screen: modes.alt_screen,
      application_cursor: modes.app_cursor,
      bracketed_paste: modes.bracketed_paste,
      kitty_keyboard: modes.kitty_keyboard,
      images: self.viewport.images.clone(),
      search_highlight: self.search_highlight(display_offset),
      cursor_color: cursor,
      default_foreground: foreground,
      default_background: background,
      cursor_shape,
      cursor_blinking,
    }
  }

  /// 视口纯文本链接识别（与 OSC 8 无关的 hints 识别）→ 按视口行组织的
  /// 链接表（每行按列，空表 = 该行无链接）。
  ///
  /// 按软换行**逻辑行**拼接识别（ADR-002/055 2026-11-13 修订）：沿 wrap
  /// 标记把折断的各物理行拼回完整文本（[`joins_next_line`]，硬换行不拼），
  /// 命中的每一段都指向同一链接目标，⌘/Ctrl+点击任一段都打开完整 URL。
  /// resize reflow 会改变折行划分，因此识别保持每次快照无状态重算，不缓存。
  ///
  /// 视口边界可能把逻辑行切开（回看历史时 URL 的开头在视口上方）：分组
  /// 沿 wrap 链越过视口边界读全逻辑行，只有视口内的行列参与链接回填，
  /// 否则可见的半截 URL 因缺 scheme 识别不出来。
  ///
  /// 快门：绝大多数逻辑行没有链接，`://` 与路径字符都搜不到就直接跳过，
  /// 正则与按列的链接表对它们是每帧纯浪费；只有真正命中的行才分配链接表。
  fn viewport_plain_links(&self) -> Vec<Vec<Option<TerminalLink>>> {
    let offset = self.viewport.offset as i32;
    let top = -offset;
    let bottom = self.size.lines as i32 - 1 - offset;
    // 视口首行所在逻辑行的起点：往上跨过折行（链外即独立硬换行行）
    let mut line = top;
    while line > self.core.topmost_line() && self.joins_next_line(line - 1) {
      line -= 1;
    }

    let mut rows = vec![Vec::new(); self.size.lines];
    // 逻辑行的拼接文本与每个格的（字节起点、视口行号或视口外标记、列号、
    // 占格数），跳过宽字符尾格，与快照切分一致
    let mut text = String::new();
    let mut offsets: Vec<(usize, Option<usize>, usize, usize)> = Vec::new();
    let mut has_viewport_row = false;
    // 视口外的行经 read_row 现读（只有视口边界切开的逻辑行才走到）
    let mut buffer = RowBuffer::default();

    while line <= self.core.bottommost_line() {
      let viewport_row = (top..=bottom).contains(&line).then_some((line + offset) as usize);
      let cells: &[GridCell] = match viewport_row {
        Some(row) => self
          .viewport
          .rows
          .get(row)
          .map_or(&[], |row_buffer| row_buffer.cells.as_slice()),
        // 视口外的行只出文本参与识别，不回填链接
        None => {
          self.core.read_row(line, &mut buffer);
          buffer.cells.as_slice()
        }
      };
      for (column, cell) in backend::display_cells(cells) {
        offsets.push((text.len(), viewport_row, column, usize::from(cell.width == 2) + 1));
        text.push(cell.c);
        if let Some(zerowidth) = &cell.zerowidth {
          text.push_str(zerowidth);
        }
      }
      has_viewport_row |= viewport_row.is_some();
      // 逻辑行到此为止：识别并回填；之后的逻辑行起点已在视口下方，
      // 不再可能有视口行，直接收工
      if !self.joins_next_line(line) {
        if has_viewport_row {
          self.detect_plain_links(&text, &offsets, &mut rows);
        }
        if line >= bottom {
          break;
        }
        text.clear();
        offsets.clear();
        has_viewport_row = false;
      }
      line += 1;
    }
    rows
  }

  /// 物理行是否与下一行同属一条逻辑行：只认软换行的 wrap 标记。硬换行
  /// （程序自己输出的换行，含 TUI/markdown 渲染器按终端宽度排版的换行）
  /// 一律不拼——业界无共识（kitty 默认路径跨行、其新 regex 路径与
  /// ghostty 不跨行），猜测拼接有误拼风险，ADR-002 2026-11-13 修订不包含。
  fn joins_next_line(&self, line: i32) -> bool {
    line < self.core.bottommost_line() && self.core.row_wrapped(line)
  }

  /// 一条逻辑行的拼接文本上跑 URL 与路径识别，命中区间经 `offsets` 回填到
  /// 视口内各物理行的链接表（视口外的行不回填）。
  fn detect_plain_links(
    &self,
    text: &str,
    offsets: &[(usize, Option<usize>, usize, usize)],
    rows: &mut [Vec<Option<TerminalLink>>],
  ) {
    if !text.contains("://") && !text.contains(['/', '~']) && !text.contains(":\\") {
      return;
    }
    let fill = |rows: &mut [Vec<Option<TerminalLink>>], start, end, link: TerminalLink, only_empty: bool| {
      let first = offsets.partition_point(|(byte, ..)| *byte <= start) - 1;
      let last = offsets.partition_point(|(byte, ..)| *byte < end) - 1;
      for (_, row, column, width) in &offsets[first..=last] {
        // 视口外的行只参与文本拼接，不回填链接
        let Some(row) = row else { continue };
        let links = &mut rows[*row];
        if links.is_empty() {
          links.resize(self.size.columns, None);
        }
        for slot in &mut links[*column..*column + width] {
          if !only_empty || slot.is_none() {
            *slot = Some(link.clone());
          }
        }
      }
    };

    for found in PLAIN_URL.find_iter(text) {
      let url = trim_url_tail(found.as_str());
      // 剥到只剩 scheme 说明整条都是句子标点，放弃
      if !url.contains("://") {
        continue;
      }
      // scheme 紧贴字母数字说明是更长 token 的中段（如 xhttps://），不是独立链接；
      // 拼接后这一检查同时守护折行边界：上一物理行的行尾贴着 scheme 与否按同一规则判
      let start = found.start();
      if text[..start]
        .chars()
        .next_back()
        .is_some_and(|prev| prev.is_ascii_alphanumeric())
      {
        continue;
      }
      fill(rows, start, start + url.len(), TerminalLink::Url(Arc::from(url)), false);
    }

    for found in PLAIN_PATH.captures_iter(text) {
      let whole = found.get(0).expect("整体捕获组恒存在");
      let line = found.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
      let column = found.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
      // path 是剥掉 `:行[:列]` 后缀与尾部句点后的本体
      let body_len = whole.as_str().len() - path_part_len(found.get(1), found.get(2));
      let path = trim_path_tail(&whole.as_str()[..body_len]);
      // 前贴路径字符说明是更长 token 的中段（如 `x~/a`、`ab/usr/bin`），不是独立路径
      let start = whole.start();
      if text[..start].chars().next_back().is_some_and(is_path_char) {
        continue;
      }
      let basename = path.rsplit(['/', '\\']).next().unwrap_or(path);
      if !is_text_basename(basename) {
        continue;
      }
      // 命中范围 = trim 后的本体加 `:行[:列]` 后缀；剥掉的尾点与 URL 的
      // trim 一样留在链接外
      let end = start + path.len() + (whole.as_str().len() - body_len);
      fill(
        rows,
        start,
        end,
        TerminalLink::FilePath {
          path: Arc::from(path),
          line,
          column,
        },
        // URL 识别先填且占列优先：`https://…/x.rs` 的 path 段不二次识别
        true,
      );
    }
  }

  /// 当前搜索匹配映射到视口坐标的高亮由后端给出（匹配状态归核心 /
  /// 各后端搜索实现，ADR-078）；匹配不在视口内时为 None。
  fn search_highlight(&self, display_offset: usize) -> Option<SearchHighlight> {
    self.core.search_highlight(display_offset)
  }

  /// 按键 → 终端字节：转发后端编码器。None = 该按键不产生终端输入。
  pub fn encode_key(&self, key: &KeyInput) -> Option<Vec<u8>> {
    self.core.encode_key(key)
  }

  /// 剪贴板文本编码为终端输入：括号粘贴包裹与净化由后端按自己的核心
  /// 方式完成。
  pub fn encode_paste(&self, text: &str) -> Vec<u8> {
    self.core.encode_paste(text)
  }

  /// 焦点进入/离开。只有前台程序打开 1004 时才有字节。
  pub fn encode_focus(&self, focused: bool) -> Option<Vec<u8>> {
    self.core.encode_focus(focused)
  }

  /// 程序是否接管了鼠标。接管后按下/拖动/滚轮都应上报，而不是变成选区。
  pub fn wants_mouse(&self) -> bool {
    let mode = self.core.modes();
    mode.mouse_motion || mode.mouse_drag || mode.mouse_report_click
  }

  /// 鼠标手势的归属裁决（唯一的裁决点，两后端共用；CORE-08）：
  /// `Shift` 按下 → 本地手势；否则程序接管 → 上报；否则备用屏纵向滚轮
  /// 转方向键（1007）；其余归本地选区与滚动历史。顺序是终端语义。
  pub fn dispatch_mouse(&self, gesture: &MouseGesture) -> MouseDispatch {
    if gesture.modifiers.shift {
      return MouseDispatch::Local;
    }
    if self.wants_mouse() {
      return MouseDispatch::Program(self.core.encode_mouse(gesture).unwrap_or_default());
    }
    if let Some(bytes) = self.encode_alternate_scroll(gesture) {
      return MouseDispatch::Program(bytes);
    }
    MouseDispatch::Local
  }

  /// 备用屏滚轮（私有模式 1007）：程序没开鼠标上报、又在备用屏上时，
  /// 纵向滚轮每格转成一次方向键，形式随 DECCKM——备用屏没有滚动历史
  /// 可翻，less/man/vim 靠这个翻页。字节经后端编码器产生（DECCKM 口径
  /// 归核心），主屏、横向滚轮、程序关掉 1007 都返回 None。
  fn encode_alternate_scroll(&self, gesture: &MouseGesture) -> Option<Vec<u8>> {
    let MouseAction::Wheel(direction, count) = gesture.action else {
      return None;
    };
    let mode = self.core.modes();
    if !mode.alt_screen || !mode.alternate_scroll {
      return None;
    }
    let name = match direction {
      WheelDirection::Up => "up",
      WheelDirection::Down => "down",
      WheelDirection::Left | WheelDirection::Right => return None,
    };
    let mut bytes = self.core.encode_key(&KeyInput {
      key: name.into(),
      key_char: None,
      control: false,
      alt: false,
      shift: false,
    })?;
    let repeats = count.max(1) as usize;
    if repeats > 1 {
      bytes = bytes.repeat(repeats);
    }
    Some(bytes)
  }

  /// 设置相对路径识别的目录（UX-10）：最近一次 `Cwd` 请求的值；目录变化
  /// 清空存在性缓存（UX-15）。
  pub fn set_link_directory(&mut self, directory: Option<std::path::PathBuf>) {
    if self.link_directory != directory {
      self.link_existence.clear();
    }
    self.link_directory = directory;
  }

  /// 悬停处的链接查询（UX-10–17，terminal crate 部分）：绝对路径与 URL
  /// 已在快照里；这里只做相对路径的悬停解析——存在性检查只在悬停时做
  /// （UX-16），解析结果按（目录, 原文）缓存（UX-15 随目录清空）。快照里
  /// 的显式链接（OSC 8）与 URL 优先，调用方先查快照 run 再落到这里。
  pub fn link_at(&mut self, column: usize, row: usize) -> Option<TerminalLink> {
    let directory = self.link_directory.clone()?;
    // token 化在逻辑行（跨软换行）文本上进行，与快照的 URL 识别同源
    let original = self.hover_token(column, row)?;
    // 带 scheme 的 token 不当路径（UX-17）；Windows 单字母盘符在解析层豁免
    if is_scheme_token(&original) {
      return None;
    }
    let resolved = self
      .link_existence
      .entry((Some(directory.clone()), original.clone()))
      .or_insert_with(|| resolve_relative_path(&directory, &original))
      .clone()?;
    Some(TerminalLink::FilePath {
      path: Arc::from(resolved.path.as_str()),
      line: resolved.line,
      column: resolved.column,
    })
  }

  /// 悬停格所在逻辑行的路径 token 原文（UX-12 引号整体、UX-13 绝对路径
  /// 不在此列——它们走快照识别）。悬停列落在 token 外时为 None。
  fn hover_token(&mut self, column: usize, row: usize) -> Option<String> {
    // 逻辑行 = 从悬停行往上下跨软换行；文本与格位对齐同 viewport_plain_links
    let display_offset = self.core.display_offset() as i32;
    if !(0..self.size.lines).contains(&row) {
      return None;
    }
    let hover_line = row as i32 - display_offset;
    let mut first = hover_line;
    while first > self.core.topmost_line() && self.joins_next_line(first - 1) {
      first -= 1;
    }
    let mut last = hover_line;
    while last < self.core.bottommost_line() && self.joins_next_line(last) {
      last += 1;
    }

    let mut text = String::new();
    let mut hover_byte = None;
    for line in first..=last {
      self.core.read_row(line, &mut self.buffer);
      for (cell_column, cell) in backend::content_cells(&self.buffer.cells) {
        if line == hover_line && cell_column == column.min(self.size.columns.saturating_sub(1)) {
          hover_byte = Some(text.len());
        }
        text.push(cell.c);
        if let Some(zerowidth) = &cell.zerowidth {
          text.push_str(zerowidth);
        }
      }
    }
    let hover_byte = hover_byte?;

    // token 化同 nsgo link.go：引号包裹是一个整体；未引号 token 到空白、
    // 尖括号、引号、反引号、竖线与制表线字符为止
    let mut start = None;
    let mut end = 0usize;
    for found in RELATIVE_TOKEN.find_iter(&text) {
      if found.start() > hover_byte {
        break;
      }
      if found.end() <= hover_byte {
        continue;
      }
      start = Some(found.start());
      end = found.end();
    }
    let (start, end) = (start?, end);
    let mut original = text[start..end].to_owned();
    // 引号本身不属于链接（UX-12）
    if (original.starts_with('"') && original.ends_with('"') && original.len() > 1)
      || (original.starts_with('\'') && original.ends_with('\'') && original.len() > 1)
    {
      original = original[1..original.len() - 1].to_owned();
    }
    Some(original)
  }
}

#[cfg(test)]
mod tests {
  use super::{
    CellSide, CursorKind, MouseDispatch, SearchDirection, SearchHighlight, SearchOutcome, SelectionKind, TermRequest,
    TerminalLink, TerminalModel, TerminalSnapshot, UnderlineKind, VerticalOvershoot,
  };
  use crate::backend::BackendKind;
  use zhimaterm_base::input::{KeyInput, MouseAction, MouseButton, MouseGesture, WheelDirection};

  /// 行内可见文本。去掉尾部空白是为了排除光标格（它是一段带空格的 run），
  /// 断言关心的始终是可见内容。
  fn row_text(snapshot: &TerminalSnapshot, row: usize) -> String {
    snapshot.rows[row]
      .iter()
      .map(|run| run.text.as_str())
      .collect::<String>()
      .trim_end()
      .to_owned()
  }

  /// 一组 run 拼出的整行文本（搜索测试按行找内容用）。
  fn row_runs_text(runs: &[super::TerminalRun]) -> String {
    runs.iter().map(|run| run.text.as_str()).collect::<String>()
  }

  fn cursor_runs(snapshot: &TerminalSnapshot) -> usize {
    snapshot.rows.iter().flatten().filter(|run| run.cursor).count()
  }

  fn selected_text(snapshot: &TerminalSnapshot, row: usize) -> String {
    snapshot.rows[row]
      .iter()
      .filter(|run| run.selected)
      .map(|run| run.text.as_str())
      .collect()
  }

  #[test]
  fn scrolling_history_can_shrink_and_grow_at_runtime() {
    // 上限 30：灌 40 行后历史被截到 30，快照照常给出
    let mut model = TerminalModel::with_history(20, 4, 30);
    for i in 0..40 {
      model.advance(format!("line {i}\r\n").as_bytes());
    }
    assert_eq!(model.snapshot().history_size, 30);

    // 缩到 10：超出部分截掉，历史只剩 10
    model.set_scrolling_history(10);
    assert_eq!(model.snapshot().history_size, 10);

    // 扩回 50：继续输出可重新积累到新上限
    model.set_scrolling_history(50);
    for i in 40..60 {
      model.advance(format!("line {i}\r\n").as_bytes());
    }
    assert_eq!(model.snapshot().history_size, 30);

    // 重复设置同值：不重放 set_options，也不改变行为
    model.set_scrolling_history(50);
    assert_eq!(model.snapshot().history_size, 30);
  }

  #[test]
  fn ansi_sequences_change_terminal_state_not_snapshot_text() {
    let mut model = TerminalModel::new(24, 2);
    model.advance(b"\x1b[31mred\x1b[0m");

    let snapshot = model.snapshot();
    assert_eq!(snapshot.rows[0][0].text, "red");
    assert_ne!(snapshot.rows[0][0].foreground, snapshot.rows[0][0].background);
  }

  /// 同一段输出在不同配色方案下解析出不同的颜色：主题切换不重放输出，
  /// 快照就是按当前方案现算的。
  #[test]
  fn snapshots_resolve_cells_with_the_active_scheme() {
    let mut light = TerminalModel::with_scheme(24, 2, std::sync::Arc::new(light_scheme()));
    light.advance(b"\x1b[31mred");
    let mut dark = TerminalModel::new(24, 2);
    dark.advance(b"\x1b[31mred");

    let light_run = &light.snapshot().rows[0][0];
    let dark_run = &dark.snapshot().rows[0][0];
    assert_ne!(light_run.foreground, dark_run.foreground);
    // 前景是各主题 ANSI 红：与主题自己的 ANSI 红一致
    assert_eq!(light_run.foreground, light_scheme().ansi[1]);
    assert_eq!(
      dark_run.foreground,
      zhimaterm_base::theme::default_theme().scheme.ansi[1]
    );
  }

  fn light_scheme() -> zhimaterm_base::theme::ColorScheme {
    zhimaterm_base::theme::builtin("Catppuccin Latte").unwrap().scheme
  }

  /// 快照携带有效光标色（ADR-022 决策 7）：绘制侧每帧按它填充光标块。
  #[test]
  fn snapshot_carries_the_scheme_cursor_color() {
    let mut model = TerminalModel::with_scheme(10, 2, std::sync::Arc::new(light_scheme()));
    assert_eq!(model.snapshot().cursor_color, light_scheme().cursor);
  }

  /// DECSCUSR 的形状与闪烁进快照：奇数档闪烁、偶数档稳定，模式 12 单独控制闪烁；
  /// 隐藏光标不以形状表达，而是没有任何 run 带 cursor。
  #[test]
  fn cursor_shape_and_blinking_follow_decscusr() {
    let mut model = TerminalModel::new(20, 2);
    let snapshot = model.snapshot();
    assert_eq!(snapshot.cursor_shape, CursorKind::Block);
    assert!(!snapshot.cursor_blinking);

    // 6 = 稳定竖线（vim 插入模式常用）
    model.advance(b"\x1b[6 q");
    let snapshot = model.snapshot();
    assert_eq!(snapshot.cursor_shape, CursorKind::Beam);
    assert!(!snapshot.cursor_blinking);

    // 3 = 闪烁下划线
    model.advance(b"\x1b[3 q");
    let snapshot = model.snapshot();
    assert_eq!(snapshot.cursor_shape, CursorKind::Underline);
    assert!(snapshot.cursor_blinking);

    // 2 = 稳定块
    model.advance(b"\x1b[2 q");
    let snapshot = model.snapshot();
    assert_eq!(snapshot.cursor_shape, CursorKind::Block);
    assert!(!snapshot.cursor_blinking);

    model.advance(b"\x1b[?12h");
    assert!(model.snapshot().cursor_blinking);
    model.advance(b"\x1b[?12l");
    assert!(!model.snapshot().cursor_blinking);

    model.advance(b"\x1b[?25l");
    assert_eq!(cursor_runs(&model.snapshot()), 0);
  }

  #[test]
  fn same_style_cells_collapse_into_one_run_and_padding_is_dropped() {
    let mut model = TerminalModel::new(40, 3);
    // 光标挪到第三行，避免光标把首行的 run 切开
    model.advance(b"plain text\x1b[3;1H");

    let snapshot = model.snapshot();
    // 40 列里只有 10 个字符有内容，其余是默认底色：整行只剩 1 段
    assert_eq!(snapshot.rows[0].len(), 1);
    assert_eq!(snapshot.rows[0][0].text, "plain text");
    assert_eq!(snapshot.rows[0][0].columns, 10);
    // 空行没有任何 run：背景由容器承担
    assert!(snapshot.rows[1].is_empty());
    // 光标所在行有且只有光标一段
    assert_eq!(snapshot.rows[2].len(), 1);
    assert!(snapshot.rows[2][0].cursor);

    // 换个颜色就分裂成多段，且列数与文本长度分开记录
    let mut styled = TerminalModel::new(40, 3);
    styled.advance(b"\x1b[31mred\x1b[0m plain\x1b[3;1H");
    let snapshot = styled.snapshot();
    assert_eq!(snapshot.rows[0].len(), 2);
    assert_eq!(snapshot.rows[0][0].text, "red");
    assert_eq!(snapshot.rows[0][1].text, " plain");
  }

  /// 核心解析出的文字属性要各自进快照：斜体不再被判成粗体，粗斜体两位都有，
  /// 删除线与隐藏独立；属性不同的相邻格不能合并成一段。
  #[test]
  fn text_attributes_are_carried_into_runs() {
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"\x1b[3mit\x1b[0m\x1b[1mbo\x1b[0m\x1b[1;3mbi\x1b[0m\x1b[9mst\x1b[0m\x1b[8mhi\x1b[0m\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    let texts: Vec<&str> = runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(texts, vec!["it", "bo", "bi", "st", "hi"]);
    assert!(runs[0].italic && !runs[0].bold, "斜体不是粗体");
    assert!(runs[1].bold && !runs[1].italic);
    assert!(runs[2].bold && runs[2].italic);
    assert!(runs[3].strikethrough && !runs[3].italic);
    // 隐藏文本仍在快照里（可选中复制），由视图决定不画字形
    assert!(runs[4].hidden);
    assert!(!runs[3].hidden);
  }

  /// 下划线五种样式各自可辨（双线是 `4:2`——上游把 SGR 21 当 CancelBold），
  /// SGR 58 的颜色随下划线一起记录；没有下划线时孤立的 SGR 58 不记录颜色，也不把段切开。
  #[test]
  fn underline_styles_and_color_are_distinguished() {
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"\x1b[4ms\x1b[0m\x1b[4:2md\x1b[0m\x1b[4:3mc\x1b[0m\x1b[4:4mo\x1b[0m");
    model.advance(b"\x1b[4:5ma\x1b[0m\x1b[4;58;2;255;0;0mr\x1b[0m\x1b[58;2;255;0;0mnn\x1b[0m\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    let kinds: Vec<UnderlineKind> = runs.iter().map(|run| run.underline).collect();
    assert_eq!(
      kinds,
      vec![
        UnderlineKind::Single,
        UnderlineKind::Double,
        UnderlineKind::Curly,
        UnderlineKind::Dotted,
        UnderlineKind::Dashed,
        UnderlineKind::Single,
        UnderlineKind::None,
      ]
    );
    assert_eq!(runs[0].underline_color, None, "未指定时跟文字同色");
    assert_eq!(runs[5].underline_color, Some(0xff0000));
    assert_eq!(runs[6].text, "nn");
    assert_eq!(runs[6].underline_color, None);
  }

  /// 带属性的尾部空格不是"默认样式"：删除线画在空格上也可见，不能被当行尾空白裁掉。
  #[test]
  fn styled_trailing_blanks_are_not_trimmed_as_default() {
    let mut model = TerminalModel::new(10, 2);
    model.advance(b"a\x1b[9m  \x1b[0m\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].text, "  ");
    assert!(runs[1].strikethrough);
  }

  #[test]
  fn device_queries_are_answered_as_requests() {
    // 不回复这些查询，前台程序会降级功能或等在超时上
    let mut model = TerminalModel::new(20, 4);

    model.advance(b"\x1b[c");
    assert!(matches!(
        model.take_requests().as_slice(),
        [TermRequest::PtyWrite(text)] if text == "\x1b[?6c"
    ));

    model.advance(b"\x1b[5n");
    assert!(matches!(
        model.take_requests().as_slice(),
        [TermRequest::PtyWrite(text)] if text == "\x1b[0n"
    ));

    model.advance(b"\x1b[2;3H\x1b[6n");
    assert!(matches!(
        model.take_requests().as_slice(),
        [TermRequest::PtyWrite(text)] if text == "\x1b[2;3R"
    ));
  }

  fn key(name: &str) -> KeyInput {
    KeyInput {
      key: name.into(),
      key_char: Some(name.into()),
      control: false,
      alt: false,
      shift: false,
    }
  }

  fn modified(name: &str, control: bool, alt: bool, shift: bool) -> KeyInput {
    KeyInput {
      key: name.into(),
      key_char: None,
      control,
      alt,
      shift,
    }
  }

  #[test]
  fn encodes_text_control_and_navigation_keys() {
    let model = TerminalModel::new(20, 4);

    assert_eq!(model.encode_key(&key("a")), Some(b"a".to_vec()));
    assert_eq!(model.encode_key(&key("enter")), Some(b"\r".to_vec()));
    assert_eq!(model.encode_key(&key("backspace")), Some(vec![0x7f]));
    assert_eq!(model.encode_key(&key("delete")), Some(b"\x1b[3~".to_vec()));
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "c".into(),
        key_char: Some("c".into()),
        control: true,
        alt: false,
        shift: false,
      }),
      Some(vec![3])
    );
    // 字母区外的可编码字符：[ 到 _ 映射到 ESC/FS/GS/RS/US 一段（ctrl+[ 即 ESC）
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "[".into(),
        key_char: Some("[".into()),
        control: true,
        alt: false,
        shift: false,
      }),
      Some(vec![0x1b])
    );
    // @ 与 [ 同段（0x40..=0x5f）：ctrl+@ 发 NUL
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "@".into(),
        key_char: Some("@".into()),
        control: true,
        alt: false,
        shift: false,
      }),
      Some(vec![0x00])
    );
    // Alt 按 ESC 前缀发送
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "b".into(),
        key_char: Some("b".into()),
        control: false,
        alt: true,
        shift: false,
      }),
      Some(b"\x1bb".to_vec())
    );
  }

  /// Ctrl 组合的边界：控制字节只对字母与 `@[\]^_` 有定义，数字/标点在
  /// xterm 口径里也不产生输入；功能键表外的多字符键名同样无处可去。
  /// 返回 None 由调用方丢弃，而不是发出垃圾字节。
  #[test]
  fn unencodable_control_combinations_yield_nothing() {
    let model = TerminalModel::new(20, 4);

    assert_eq!(model.encode_key(&modified(",", true, false, false)), None);
    assert_eq!(model.encode_key(&modified("1", true, false, false)), None);
    assert_eq!(model.encode_key(&modified("capslock", true, false, false)), None);
    // 功能键表外的多字符键名（F25）ctrl 组合同样没有编码
    assert_eq!(model.encode_key(&modified("f25", true, false, false)), None);
  }

  /// CORE-01b（alacritty 半边，未协商键盘协议）：上档符号按平台键名约定
  /// 到达——shift 只对大写字母保留，key 与 key_char 都是上档后字符——
  /// 照常打出该字符。ghostty 半边见
  /// `ghostty_shifted_symbols_reach_the_core`。
  #[test]
  fn alacritty_shifted_symbols_reach_the_pty() {
    // TerminalModel::new 即 alacritty 默认后端
    let model = TerminalModel::new(20, 4);
    for (name, byte) in [("!", b'!'), ("@", b'@'), ("{", b'{'), ("_", b'_'), ("~", b'~')] {
      let input = KeyInput {
        key: name.into(),
        key_char: Some(name.into()),
        control: false,
        alt: false,
        shift: false,
      };
      assert_eq!(model.encode_key(&input), Some(vec![byte]), "Shift+{name}");
    }
  }

  /// macOS 的 ⌥ 会把字母键合成特殊字符（⌥+b = ∫）：`key` 是基础键、
  /// `key_char` 是合成字符。默认（⌥ 不当 Alt，ADR-033）发特殊字符本身，
  /// 不叠 ESC 前缀——「meta + 符号」的混合序列程序无从解码，
  /// zsh 会把 ESC + ∫ 显示成 <ffffffff>。
  #[test]
  fn composed_special_character_is_sent_as_plain_text_by_default() {
    let model = TerminalModel::new(20, 4);
    let integral = "∫".as_bytes();

    assert_eq!(
      model.encode_key(&KeyInput {
        key: "b".into(),
        key_char: Some("∫".into()),
        control: false,
        alt: true,
        shift: false,
      }),
      Some(integral.to_vec())
    );
    // ⌥+space 合成的是不换行空格（U+00A0），同样原样直发
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "space".into(),
        key_char: Some("\u{a0}".into()),
        control: false,
        alt: true,
        shift: false,
      }),
      Some("\u{a0}".as_bytes().to_vec())
    );
  }

  /// ⌥ 当 Alt（ADR-033）后，合成的特殊字符让位给基础键码 + ESC 前缀：
  /// 程序收到 meta+b，shell 的按词跳转、vim 的 M-绑定由此可用。
  #[test]
  fn option_as_alt_reports_the_base_key_code_with_meta_prefix() {
    let mut model = TerminalModel::new(20, 4);
    model.set_option_as_alt(true);

    assert_eq!(
      model.encode_key(&KeyInput {
        key: "b".into(),
        key_char: Some("∫".into()),
        control: false,
        alt: true,
        shift: false,
      }),
      Some(b"\x1bb".to_vec())
    );
    // key_char 与基础键一致（Linux/Windows 形态）不受开关影响，仍走 meta
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "b".into(),
        key_char: Some("b".into()),
        control: false,
        alt: true,
        shift: false,
      }),
      Some(b"\x1bb".to_vec())
    );
    // ⌥+space：键名是 "space" 而非字符，基础键码要还原成普通空格，
    // 不能把键名字面发出去
    assert_eq!(
      model.encode_key(&KeyInput {
        key: "space".into(),
        key_char: Some("\u{a0}".into()),
        control: false,
        alt: true,
        shift: false,
      }),
      Some(b"\x1b ".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("space", false, true, false)),
      Some(b"\x1b ".to_vec())
    );
  }

  /// 功能键的修饰组合带 xterm 修饰参数（1+shift+2alt+4ctrl）：TUI（pi 的
  /// 按词移动）靠 `\x1b[1;5D` 这类序列区分 ctrl/alt+方向键；纯 alt 的
  /// 方向键同样发标准修饰序列（ADR-078：meta 等价物翻译退役，裸 shell
  /// 按词移动回到用户自己的键位绑定）。
  #[test]
  fn modified_navigation_keys_carry_the_xterm_modifier_parameter() {
    let model = TerminalModel::new(20, 4);

    assert_eq!(model.encode_key(&key("left")), Some(b"\x1b[D".to_vec()));
    assert_eq!(model.encode_key(&key("down")), Some(b"\x1b[B".to_vec()));
    assert_eq!(
      model.encode_key(&modified("left", true, false, false)),
      Some(b"\x1b[1;5D".to_vec())
    );
    // 纯 alt 的方向键发标准修饰序列（ADR-078：meta 翻译退役，CORE-06）
    assert_eq!(
      model.encode_key(&modified("left", false, true, false)),
      Some(b"\x1b[1;3D".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("right", false, true, false)),
      Some(b"\x1b[1;3C".to_vec())
    );
    // alt+up/down 维持修饰参数
    assert_eq!(
      model.encode_key(&modified("up", false, true, false)),
      Some(b"\x1b[1;3A".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("down", false, true, false)),
      Some(b"\x1b[1;3B".to_vec())
    );
    // 与 ctrl 组合：meta 表达不了 ctrl，维持修饰参数
    assert_eq!(
      model.encode_key(&modified("left", true, true, false)),
      Some(b"\x1b[1;7D".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("left", false, false, true)),
      Some(b"\x1b[1;2D".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("delete", true, false, false)),
      Some(b"\x1b[3;5~".to_vec())
    );
    // Home/End 与翻页键的修饰组合并入同一套参数
    assert_eq!(
      model.encode_key(&modified("home", true, false, false)),
      Some(b"\x1b[1;5H".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("end", true, false, false)),
      Some(b"\x1b[1;5F".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("pageup", true, false, false)),
      Some(b"\x1b[5;5~".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("pagedown", true, false, false)),
      Some(b"\x1b[6;5~".to_vec())
    );

    // SS3 无法表达修饰键：DECCKM 打开后带修饰的方向键仍用 CSI 参数形式
    let mut model = TerminalModel::new(20, 4);
    model.advance(b"\x1b[?1h");
    assert_eq!(
      model.encode_key(&modified("up", true, false, false)),
      Some(b"\x1b[1;5A".to_vec())
    );
  }

  /// F 键与 Insert 的 xterm 编码：F1–F4 是 PF 键，无修饰固定 SS3（不随 DECCKM 变），
  /// 带修饰改 `CSI 1;m P`；F5–F24 与 Insert 是 `CSI n ~`，修饰并入 `CSI n;m ~`。
  /// 缺这些分支时键名会落到文本兜底，敲 F1 打出字面 "f1"。
  #[test]
  fn function_keys_and_insert_use_xterm_encodings() {
    let model = TerminalModel::new(20, 4);
    let plain = |name: &str| modified(name, false, false, false);

    assert_eq!(model.encode_key(&plain("f1")), Some(b"\x1bOP".to_vec()));
    assert_eq!(model.encode_key(&plain("f3")), Some(b"\x1bOR".to_vec()));
    assert_eq!(model.encode_key(&plain("f4")), Some(b"\x1bOS".to_vec()));
    assert_eq!(model.encode_key(&plain("f5")), Some(b"\x1b[15~".to_vec()));
    assert_eq!(model.encode_key(&plain("f7")), Some(b"\x1b[18~".to_vec()));
    assert_eq!(model.encode_key(&plain("f8")), Some(b"\x1b[19~".to_vec()));
    assert_eq!(model.encode_key(&plain("f9")), Some(b"\x1b[20~".to_vec()));
    assert_eq!(model.encode_key(&plain("f10")), Some(b"\x1b[21~".to_vec()));
    assert_eq!(model.encode_key(&plain("f11")), Some(b"\x1b[23~".to_vec()));
    assert_eq!(model.encode_key(&plain("f12")), Some(b"\x1b[24~".to_vec()));
    assert_eq!(model.encode_key(&plain("f13")), Some(b"\x1b[25~".to_vec()));
    assert_eq!(model.encode_key(&plain("f24")), Some(b"\x1b[45~".to_vec()));
    assert_eq!(model.encode_key(&plain("insert")), Some(b"\x1b[2~".to_vec()));
    assert_eq!(model.encode_key(&plain("pageup")), Some(b"\x1b[5~".to_vec()));
    assert_eq!(model.encode_key(&plain("pagedown")), Some(b"\x1b[6~".to_vec()));

    // 修饰参数：shift 2、alt 3、ctrl 5；alt 并入参数，不再叠 ESC 前缀
    assert_eq!(
      model.encode_key(&modified("f1", false, false, true)),
      Some(b"\x1b[1;2P".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("f2", false, true, false)),
      Some(b"\x1b[1;3Q".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("f5", true, false, false)),
      Some(b"\x1b[15;5~".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("f13", true, false, false)),
      Some(b"\x1b[25;5~".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("f24", false, false, true)),
      Some(b"\x1b[45;2~".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("insert", false, false, true)),
      Some(b"\x1b[2;2~".to_vec())
    );

    // DECCKM 不影响 PF 键的 SS3
    let mut model = TerminalModel::new(20, 4);
    model.advance(b"\x1b[?1h");
    assert_eq!(model.encode_key(&plain("f1")), Some(b"\x1bOP".to_vec()));
    assert_eq!(
      model.encode_key(&modified("f6", true, false, false)),
      Some(b"\x1b[17;5~".to_vec())
    );
  }

  /// F13–F24 在两个后端都必须编码成 xterm `CSI n ~`：alacritty 缺分支会
  /// 落文本兜底写出字面键名，ghostty 缺物理键映射会直接返回空。
  #[test]
  fn function_keys_f13_to_f24_are_encoded_on_both_backends() {
    for backend in [BackendKind::Alacritty, BackendKind::Ghostty] {
      let model = TerminalModel::with_backend(backend, 20, 4, 100);
      let plain = |name: &str| modified(name, false, false, false);
      assert_eq!(
        model.encode_key(&plain("f13")).as_deref(),
        Some(b"\x1b[25~".as_slice()),
        "{backend:?} F13"
      );
      assert_eq!(
        model.encode_key(&plain("f24")).as_deref(),
        Some(b"\x1b[45~".as_slice()),
        "{backend:?} F24"
      );
      assert_eq!(
        model.encode_key(&modified("f24", true, false, false)).as_deref(),
        Some(b"\x1b[45;5~".as_slice()),
        "{backend:?} Ctrl+F24"
      );
    }
  }

  /// legacy 下 shift+tab 是 backtab `CSI Z`（fish/zsh 补全反向、fzf 反向选择靠它），
  /// ctrl+space 是 NUL（emacs set-mark、tmux 前缀）。此前 shift+tab 发 `\t`，
  /// ctrl+space 被 ctrl 单字符分支拒掉。
  #[test]
  fn backtab_and_ctrl_space_use_xterm_legacy_encodings() {
    let model = TerminalModel::new(20, 4);

    // shift 已由 Z 表达，shift-only 不报修饰参数；ctrl/alt 并入 `CSI 1;m Z`，
    // alt 不叠 ESC 前缀
    assert_eq!(
      model.encode_key(&modified("tab", false, false, true)),
      Some(b"\x1b[Z".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("tab", true, false, true)),
      Some(b"\x1b[1;6Z".to_vec())
    );
    assert_eq!(
      model.encode_key(&modified("tab", false, true, true)),
      Some(b"\x1b[1;4Z".to_vec())
    );
    assert_eq!(model.encode_key(&key("tab")), Some(b"\t".to_vec()));
    // legacy 下 ctrl 不改变 tab 的形态（与 xterm 一致的歧义，kitty 模式才拆开）
    assert_eq!(
      model.encode_key(&modified("tab", true, false, false)),
      Some(b"\t".to_vec())
    );

    // ctrl+space → NUL；alt 叠 ESC 前缀（Meta 语义）；shift 对空格无意义
    assert_eq!(
      model.encode_key(&modified("space", true, false, false)),
      Some(vec![0x00])
    );
    assert_eq!(
      model.encode_key(&modified("space", true, true, false)),
      Some(vec![0x1b, 0x00])
    );
    assert_eq!(
      model.encode_key(&modified("space", true, false, true)),
      Some(vec![0x00])
    );

    // DECCKM 不影响 backtab
    let mut model = TerminalModel::new(20, 4);
    model.advance(b"\x1b[?1h");
    assert_eq!(
      model.encode_key(&modified("tab", false, false, true)),
      Some(b"\x1b[Z".to_vec())
    );
  }

  /// 编辑键的 legacy 修饰组合：alt 是 meta 语义（ESC 前缀——alt+backspace 的
  /// `\x1b\x7f` 即 zsh 默认的 backward-kill-word；tab 无 shift 不算功能键，
  /// 同样走前缀）；纯 shift 对非文本键不产生形态变化，shift+enter 与 enter
  /// 同为 CR（legacy 协议无法表达，与 xterm 一致）。
  #[test]
  fn alt_editing_keys_take_the_meta_prefix_and_shift_stays_inert() {
    let model = TerminalModel::new(20, 4);

    assert_eq!(
      model.encode_key(&modified("backspace", false, true, false)),
      Some(vec![0x1b, 0x7f])
    );
    assert_eq!(
      model.encode_key(&modified("tab", false, true, false)),
      Some(vec![0x1b, b'\t'])
    );
    assert_eq!(
      model.encode_key(&modified("enter", false, false, true)),
      Some(b"\r".to_vec())
    );
  }

  #[test]
  fn application_cursor_mode_switches_navigation_keys_to_ss3() {
    let mut model = TerminalModel::new(20, 4);
    // 普通模式：CSI 形式
    assert_eq!(model.encode_key(&key("up")), Some(b"\x1b[A".to_vec()));
    assert_eq!(model.encode_key(&key("home")), Some(b"\x1b[H".to_vec()));

    // DECCKM 打开后程序按 SS3 解析
    model.advance(b"\x1b[?1h");
    assert_eq!(model.encode_key(&key("up")), Some(b"\x1bOA".to_vec()));
    assert_eq!(model.encode_key(&key("left")), Some(b"\x1bOD".to_vec()));
    assert_eq!(model.encode_key(&key("home")), Some(b"\x1bOH".to_vec()));
    assert_eq!(model.encode_key(&key("end")), Some(b"\x1bOF".to_vec()));
    // 与模式无关的键不变
    assert_eq!(model.encode_key(&key("delete")), Some(b"\x1b[3~".to_vec()));

    model.advance(b"\x1b[?1l");
    assert_eq!(model.encode_key(&key("up")), Some(b"\x1b[A".to_vec()));
  }

  #[test]
  fn focus_is_reported_only_when_the_program_asked_for_it() {
    let mut model = TerminalModel::new(20, 4);
    assert_eq!(model.encode_focus(true), None);
    assert_eq!(model.encode_focus(false), None);

    model.advance(b"\x1b[?1004h");
    assert_eq!(model.encode_focus(true), Some(b"\x1b[I".to_vec()));
    assert_eq!(model.encode_focus(false), Some(b"\x1b[O".to_vec()));

    model.advance(b"\x1b[?1004l");
    assert_eq!(model.encode_focus(true), None);
  }

  fn press(button: MouseButton, column: usize, row: usize) -> MouseGesture {
    MouseGesture {
      action: MouseAction::Press { button, click_count: 1 },
      column,
      row,
      side: CellSide::Left,
      modifiers: zhimaterm_base::input::GestureModifiers::default(),
    }
  }

  fn mouse(name: &str, column: usize, row: usize) -> MouseGesture {
    MouseGesture {
      action: match name {
        "release" => MouseAction::Release(MouseButton::Left),
        "drag" => MouseAction::Motion(Some(MouseButton::Left)),
        "hover" => MouseAction::Motion(None),
        _ => MouseAction::Wheel(WheelDirection::Up, 1),
      },
      column,
      row,
      side: CellSide::Left,
      modifiers: zhimaterm_base::input::GestureModifiers::default(),
    }
  }

  #[test]
  fn mouse_gestures_are_reported_only_when_the_program_asked() {
    let mut model = TerminalModel::new(40, 10);
    assert!(!model.wants_mouse());
    assert_eq!(
      model.dispatch_mouse(&press(MouseButton::Left, 10, 5)),
      MouseDispatch::Local
    );

    // 1000：只上报按下与松开，坐标是 1-based，传统编码固定 3 表示松开
    model.advance(b"\x1b[?1000h");
    assert!(model.wants_mouse());
    assert_eq!(
      model.dispatch_mouse(&press(MouseButton::Left, 0, 0)),
      MouseDispatch::Program(vec![0x1b, b'[', b'M', 32, 33, 33])
    );
    assert_eq!(
      model.dispatch_mouse(&mouse("release", 0, 0)),
      MouseDispatch::Program(vec![0x1b, b'[', b'M', 3 + 32, 33, 33])
    );
    // 1000 不上报移动，但程序接管期间不落回本地选区：空字节上报
    assert_eq!(
      model.dispatch_mouse(&mouse("drag", 1, 1)),
      MouseDispatch::Program(Vec::new())
    );
  }

  /// 归属优先级：程序开了鼠标上报时，备用屏滚轮也走上报而不是 1007 方向键。
  /// 顺序是终端语义——挪动分派顺序在这里直接红。
  #[test]
  fn program_mouse_reporting_wins_over_alternate_scroll() {
    let mut model = TerminalModel::new(40, 10);
    model.advance(b"\x1b[?1000h\x1b[?1006h\x1b[?1049h");
    assert!(model.wants_mouse());
    // SGR 滚轮上报（\x1b[<64;..M），不是 ESC[A 方向键
    assert_eq!(
      model.dispatch_mouse(&mouse("wheel", 0, 0)),
      MouseDispatch::Program(b"\x1b[<64;1;1M".to_vec())
    );
  }

  /// 备用屏滚轮（1007）：没开鼠标上报的全屏程序（less/man/vim）靠滚轮转方向键翻页；
  /// 主屏滚轮仍是本地回看，横向不转，程序关掉 1007 后也交回本地。
  #[test]
  fn alternate_scroll_turns_the_wheel_into_arrow_keys_only_on_the_alt_screen() {
    let wheel = |direction, count| MouseGesture {
      action: MouseAction::Wheel(direction, count),
      column: 0,
      row: 0,
      side: CellSide::Left,
      modifiers: zhimaterm_base::input::GestureModifiers::default(),
    };
    let mut model = TerminalModel::new(40, 10);

    // 主屏：交给本地回看历史
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Up, 1)),
      MouseDispatch::Local
    );

    model.advance(b"\x1b[?1049h");
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Up, 3)),
      MouseDispatch::Program(b"\x1b[A\x1b[A\x1b[A".to_vec())
    );
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Down, 1)),
      MouseDispatch::Program(b"\x1b[B".to_vec())
    );
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Left, 1)),
      MouseDispatch::Local
    );

    // DECCKM 打开后方向键是 SS3 形式，滚轮转出的键跟着变
    model.advance(b"\x1b[?1h");
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Up, 1)),
      MouseDispatch::Program(b"\x1bOA".to_vec())
    );

    model.advance(b"\x1b[?1007l");
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Up, 1)),
      MouseDispatch::Local
    );

    // 回主屏即使 1007 重新打开也不转：主屏有历史可翻
    model.advance(b"\x1b[?1007h\x1b[?1049l");
    assert_eq!(
      model.dispatch_mouse(&wheel(WheelDirection::Up, 1)),
      MouseDispatch::Local
    );
  }

  /// SGR 编码（1006）：坐标十进制 1-based，松开用小写 m、按键编号不变，
  /// 修饰键按 4/8/16 叠加，滚轮一格一份。
  #[test]
  fn sgr_mouse_encoding_uses_decimal_coordinates() {
    let mut model = TerminalModel::new(40, 10);
    model.advance(b"\x1b[?1000h\x1b[?1006h");

    assert_eq!(
      model.core.encode_mouse(&press(MouseButton::Left, 10, 5)),
      Some(b"\x1b[<0;11;6M".to_vec())
    );
    // 松开用 m 结尾，按键编号不变
    assert_eq!(
      model.core.encode_mouse(&mouse("release", 10, 5)),
      Some(b"\x1b[<0;11;6m".to_vec())
    );
    // 修饰键：Ctrl 16、Alt 8、Shift 4
    let mut ctrl_click = press(MouseButton::Right, 0, 0);
    ctrl_click.modifiers.control = true;
    assert_eq!(model.core.encode_mouse(&ctrl_click), Some(b"\x1b[<18;1;1M".to_vec()));
    // 滚轮：一格一份上报
    assert_eq!(
      model.core.encode_mouse(&mouse("wheel", 0, 0)),
      Some(b"\x1b[<64;1;1M".to_vec())
    );
  }

  /// 上报分区跟模式走（1002/1003）：1002 上报按住拖动（编号 +32）不上报
  /// 悬停；1003 悬停也要上报，无按键时编号 3 + 32。
  #[test]
  fn drag_and_hover_reporting_follow_the_protocol_mode() {
    let mut model = TerminalModel::new(40, 10);
    // 1002：按住时的移动要上报，编号叠加 32
    model.advance(b"\x1b[?1002h\x1b[?1006h");
    assert_eq!(
      model.core.encode_mouse(&mouse("drag", 3, 2)),
      Some(b"\x1b[<32;4;3M".to_vec())
    );
    assert_eq!(model.core.encode_mouse(&mouse("hover", 3, 2)), None);

    // 1003：悬停移动也要上报，没有按键时用 3 + 32
    model.advance(b"\x1b[?1003h");
    assert_eq!(
      model.core.encode_mouse(&mouse("hover", 3, 2)),
      Some(b"\x1b[<35;4;3M".to_vec())
    );
  }

  /// UTF-8 编码（1005）：坐标按码点发（+1 与 +32 偏移后），超单字节的
  /// 坐标以 UTF-8 多字节落地。
  #[test]
  fn utf8_mouse_encoding_sends_coordinates_as_codepoints() {
    let mut model = TerminalModel::new(400, 10);
    model.advance(b"\x1b[?1000h\x1b[?1005h");

    // 列 300 → 码点 333（含 +1 与 +32 偏移），按 UTF-8 发两个字节
    let bytes = model.core.encode_mouse(&press(MouseButton::Left, 300, 0)).unwrap();
    assert_eq!(bytes[..4], [0x1b, b'[', b'M', 32]);
    assert_eq!(&bytes[4..], &[0xc5, 0x8d, 33]);
  }

  #[test]
  fn osc52_allows_copy_and_denies_paste() {
    let mut model = TerminalModel::new(20, 4);

    // 写入："hello" 的 base64
    model.advance(b"\x1b]52;c;aGVsbG8=\x07");
    assert!(matches!(
        model.take_requests().as_slice(),
        [TermRequest::ClipboardStore(text)] if text == "hello"
    ));

    // 读取：按 ADR-002 的策略在配置层就被拒绝，不会产生任何请求
    model.advance(b"\x1b]52;c;?\x07");
    assert!(model.take_requests().is_empty());
  }

  #[test]
  fn hyperlinks_are_carried_into_the_snapshot() {
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"plain ");
    // OSC 8 的 uri 为空即结束链接；参数可用 ST（ESC \\）或 BEL 终止
    model.advance(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\");
    // 光标挪到下一行，避免它把首行的尾部空格切成独立的一段
    model.advance(b" plain\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 3, "链接把行切成三段");
    assert_eq!(runs[0].link, None);
    assert_eq!(runs[1].text, "link");
    assert_eq!(runs[1].link, Some(TerminalLink::Url("https://example.com".into())));
    assert_eq!(runs[2].link, None);
  }

  #[test]
  fn plain_text_urls_are_detected_in_the_snapshot() {
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"see https://example.com/a?b=1 end\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 3, "纯文本 URL 与两侧同样式文本靠链接边界切成三段");
    assert_eq!(runs[0].text, "see ");
    assert_eq!(runs[0].link, None);
    assert_eq!(runs[1].text, "https://example.com/a?b=1");
    assert_eq!(runs[1].columns, "https://example.com/a?b=1".len());
    assert_eq!(
      runs[1].link,
      Some(TerminalLink::Url("https://example.com/a?b=1".into()))
    );
    assert_eq!(runs[2].text, " end");
    assert_eq!(runs[2].link, None);
  }

  #[test]
  fn plain_text_url_loses_trailing_punctuation() {
    let mut model = TerminalModel::new(60, 3);
    // 英文句点与中文句读都常贴在 URL 尾部，不属于链接
    model.advance(b"visit https://example.com/x.\x1b[2;1H");
    model.advance("看 https://example.com/y。".as_bytes());
    model.advance(b"\x1b[3;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[1].text, "https://example.com/x");
    assert_eq!(runs[1].link, Some(TerminalLink::Url("https://example.com/x".into())));
    assert_eq!(runs[2].text, ".");

    let runs = &model.snapshot().rows[1];
    // 「看」是宽字符单独成段（快照既有规则）
    assert_eq!(runs.len(), 4);
    assert_eq!(runs[2].text, "https://example.com/y");
    assert_eq!(runs[2].link, Some(TerminalLink::Url("https://example.com/y".into())));
    assert_eq!(runs[3].text, "。");
  }

  #[test]
  fn plain_text_url_keeps_balanced_parens() {
    let mut model = TerminalModel::new(60, 3);
    // wiki 风格：URL 自带配对括号，尾括号是链接的一部分
    model.advance(b"https://en.wikipedia.org/wiki/Foo_(bar)\x1b[2;1H");
    // markdown 风格：尾括号没有对应的开括号，是包裹符
    model.advance(b"[see](https://example.com/md)\x1b[3;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].text, "https://en.wikipedia.org/wiki/Foo_(bar)");
    assert_eq!(
      runs[0].link,
      Some(TerminalLink::Url("https://en.wikipedia.org/wiki/Foo_(bar)".into()))
    );

    let runs = &model.snapshot().rows[1];
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].text, "[see](");
    assert_eq!(runs[0].link, None);
    assert_eq!(runs[1].text, "https://example.com/md");
    assert_eq!(runs[1].link, Some(TerminalLink::Url("https://example.com/md".into())));
    assert_eq!(runs[2].text, ")");
    assert_eq!(runs[2].link, None);
  }

  #[test]
  fn explicit_hyperlink_wins_over_plain_text_detection() {
    let mut model = TerminalModel::new(60, 3);
    // 程序显式标记的链接是权威意图：字面上是 URL 的文本按标记打开
    model.advance(b"\x1b]8;;https://explicit.example\x1b\\https://shadowed.example\x1b]8;;\x1b\\\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].text, "https://shadowed.example");
    assert_eq!(runs[0].link, Some(TerminalLink::Url("https://explicit.example".into())));
  }

  #[test]
  fn plain_text_url_after_wide_characters_keeps_column_bounds() {
    let mut model = TerminalModel::new(60, 3);
    model.advance("中文https://example.com/wide".as_bytes());
    model.advance(b"\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    // 宽字符各自单独成段（快照既有规则），URL 段起点 = 前缀占格数
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].text, "中");
    assert_eq!(runs[1].text, "文");
    assert_eq!(runs[0].columns + runs[1].columns, 4, "宽字符各占两格");
    assert_eq!(runs[2].text, "https://example.com/wide");
    assert_eq!(
      runs[2].columns,
      "https://example.com/wide".len(),
      "URL 起点按格数对齐，没有被宽字符偏移"
    );
    assert_eq!(runs[2].link, Some(TerminalLink::Url("https://example.com/wide".into())));
  }

  #[test]
  fn plain_text_url_scheme_allowlist() {
    let mut model = TerminalModel::new(60, 4);
    // file:// 可诱导打开本地目标，裸域名误报率高，都不识别（ADR-002）
    model.advance(b"file:///etc/passwd example.com ftp://mirror.example/p\x1b[2;1H");
    model.advance(b"https://ok.example\x1b[3;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].text, "file:///etc/passwd example.com ");
    assert!(runs[0].link.is_none());
    assert_eq!(runs[1].text, "ftp://mirror.example/p");
    assert_eq!(runs[1].link, Some(TerminalLink::Url("ftp://mirror.example/p".into())));

    let runs = &model.snapshot().rows[1];
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].link, Some(TerminalLink::Url("https://ok.example".into())));
  }

  #[test]
  fn scheme_glued_to_a_word_is_not_a_link() {
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"xhttps://glued.example\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 1);
    assert!(runs[0].link.is_none(), "词中片段不是独立链接");
  }

  #[test]
  fn url_soft_wrapped_mid_way_links_the_whole_url() {
    // 20 列：URL 从行中段起被软换行折断（markdown 表格同类场景）
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"see https://example.com/long");

    let snapshot = model.snapshot();
    let expected: super::Arc<str> = "https://example.com/long".into();
    // 两段物理行都带同一完整 URL，⌘/Ctrl+点击任一段都打开完整链接
    assert_eq!(row_text(&snapshot, 0), "see https://example.");
    assert_eq!(row_text(&snapshot, 1), "com/long");
    for (row, runs) in snapshot.rows.iter().enumerate().take(2) {
      let link_runs: Vec<&str> = runs
        .iter()
        .filter(|run| run.link.is_some())
        .map(|run| run.text.as_str())
        .collect();
      assert_eq!(link_runs.len(), 1, "第 {row} 行恰好一段是链接");
      assert_eq!(
        runs.iter().find(|run| run.link.is_some()).unwrap().link,
        Some(TerminalLink::Url(expected.clone()))
      );
    }
  }

  #[test]
  fn url_does_not_merge_across_a_hard_newline() {
    let mut model = TerminalModel::new(40, 3);
    // 行尾正好是完整 URL、下一行行首也是 URL 字符：硬换行不拼接，各行独立识别
    model.advance(b"see https://example.com/x\r\ny https://other.example/z");

    let snapshot = model.snapshot();
    let runs = &snapshot.rows[0];
    assert_eq!(runs.last().unwrap().text, "https://example.com/x");
    assert_eq!(
      runs.last().unwrap().link,
      Some(TerminalLink::Url("https://example.com/x".into()))
    );
    assert_eq!(
      snapshot.rows[1].iter().find(|run| run.link.is_some()).unwrap().link,
      Some(TerminalLink::Url("https://other.example/z".into()))
    );
  }

  #[test]
  fn path_soft_wrapped_mid_way_links_the_whole_path() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"see /very/long/dir/main.rs");

    let snapshot = model.snapshot();
    let expected = TerminalLink::FilePath {
      path: "/very/long/dir/main.rs".into(),
      line: None,
      column: None,
    };
    for (row, runs) in snapshot.rows.iter().enumerate().take(2) {
      assert_eq!(
        runs.iter().find(|run| run.link.is_some()).unwrap().link,
        Some(expected.clone()),
        "折断的每一段都指向完整路径（第 {row} 段）"
      );
    }
  }

  #[test]
  fn plain_text_paths_are_detected_in_the_snapshot() {
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"see /tmp/src/main.rs:12:5 end\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 3, "路径与两侧同样式文本靠链接边界切成三段");
    assert_eq!(runs[0].text, "see ");
    assert_eq!(runs[0].link, None);
    assert_eq!(runs[1].text, "/tmp/src/main.rs:12:5");
    assert_eq!(runs[1].columns, "/tmp/src/main.rs:12:5".len(), "命中范围含定位后缀整条");
    assert_eq!(
      runs[1].link,
      Some(TerminalLink::FilePath {
        path: "/tmp/src/main.rs".into(),
        line: Some(12),
        column: Some(5),
      })
    );
    assert_eq!(runs[2].text, " end");
    assert_eq!(runs[2].link, None);
  }

  #[test]
  fn plain_text_path_forms_and_boundaries() {
    let mut model = TerminalModel::new(60, 5);
    // 家目录前缀 + 尾部句点；行号只到行
    model.advance(b"~/notes/todo.md. /tmp/a.rs:12\x1b[2;1H");
    // 词中 `~` 与词中 `/` 都不是独立路径；相对路径不识别
    model.advance(b"x~/a.rs ab/usr/b.rs src/c.rs\x1b[3;1H");
    // Windows 盘符两种分隔
    model.advance(b"see C:\\Users\\x\\main.rs D:/go/mod.go\x1b[4;1H");
    model.advance(b"\x1b[5;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 3);
    assert_eq!(
      runs[0].link,
      Some(TerminalLink::FilePath {
        path: "~/notes/todo.md".into(),
        line: None,
        column: None,
      })
    );
    assert_eq!(runs[1].text, ". ", "剥掉的尾点与间隔空格合并为普通段");
    assert_eq!(
      runs[2].link,
      Some(TerminalLink::FilePath {
        path: "/tmp/a.rs".into(),
        line: Some(12),
        column: None,
      })
    );

    let runs = &model.snapshot().rows[1];
    assert_eq!(runs.len(), 1, "词中片段与相对路径都不识别");
    assert!(runs[0].link.is_none());

    let runs = &model.snapshot().rows[2];
    assert_eq!(runs.len(), 4, "see + 空格分隔的两条路径切成四段");
    assert_eq!(
      runs[1].link,
      Some(TerminalLink::FilePath {
        path: "C:\\Users\\x\\main.rs".into(),
        line: None,
        column: None,
      })
    );
    assert_eq!(
      runs[3].link,
      Some(TerminalLink::FilePath {
        path: "D:/go/mod.go".into(),
        line: None,
        column: None,
      })
    );
  }

  #[test]
  fn plain_text_path_text_allowlist() {
    let mut model = TerminalModel::new(60, 4);
    // passwd/ls 无后缀不在白名单；日期不以 / 开头不匹配；11 不在白名单
    model.advance(b"/etc/passwd /bin/ls 2026/11/11\x1b[2;1H");
    // 知名无后缀文件名与 dotfile 在白名单内
    model.advance(b"/repo/Makefile ~/.gitignore\x1b[3;1H");
    // 后缀大小写不敏感
    model.advance(b"/doc/README.MD\x1b[4;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 1, "白名单外后缀与文件名整行不切段");
    assert!(runs[0].link.is_none());

    let runs = &model.snapshot().rows[1];
    assert_eq!(runs.len(), 3);
    assert_eq!(
      runs[0].link,
      Some(TerminalLink::FilePath {
        path: "/repo/Makefile".into(),
        line: None,
        column: None,
      })
    );
    assert_eq!(
      runs[2].link,
      Some(TerminalLink::FilePath {
        path: "~/.gitignore".into(),
        line: None,
        column: None,
      })
    );

    let runs = &model.snapshot().rows[2];
    assert_eq!(runs.len(), 1);
    assert!(runs[0].link.is_some(), "后缀白名单大小写不敏感");
  }

  #[test]
  fn plain_text_path_inside_url_is_not_relinked() {
    let mut model = TerminalModel::new(60, 2);
    model.advance(b"https://example.com/a.rs\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    assert_eq!(runs.len(), 1);
    assert_eq!(
      runs[0].link,
      Some(TerminalLink::Url("https://example.com/a.rs".into())),
      "URL 的 path 段归 URL，不产生二次路径链接"
    );
  }

  #[test]
  fn plain_text_path_after_wide_characters_keeps_column_bounds() {
    let mut model = TerminalModel::new(60, 3);
    model.advance("中文/tmp/文件.rs:3".as_bytes());
    model.advance(b"\x1b[2;1H");

    let runs = &model.snapshot().rows[0];
    // 路径段内的宽字符按快照既有规则强制单独成段：中、文、/tmp/、文、件、.rs:3
    assert_eq!(runs.len(), 6);
    assert_eq!(runs[2].text, "/tmp/");
    assert_eq!(runs[2].columns, 5);
    assert_eq!(runs[5].text, ".rs:3");
    assert_eq!(
      runs[2].columns + runs[3].columns + runs[4].columns + runs[5].columns,
      14,
      "命中段总格数 = 10 个半角格 + 2 个宽字符各 2 格"
    );
    let expected = Some(TerminalLink::FilePath {
      path: "/tmp/文件.rs".into(),
      line: Some(3),
      column: None,
    });
    assert_eq!(runs[2].link, expected);
    assert_eq!(runs[5].link, expected, "同一匹配的每个段携带同一链接");
  }

  #[test]
  fn ordinary_output_produces_no_requests() {
    let mut model = TerminalModel::new(20, 4);
    model.advance(b"plain text\r\nwith scroll\r\n");
    assert!(model.take_requests().is_empty());
  }

  /// 同步输出（2026）：BSU 后输出被缓冲、快照不变，ESU 到达才一起落到网格；
  /// ESU 永不到达时 deadline 告诉 worker 何时必须强制结束，`stop_sync` 把缓冲回放进去。
  #[test]
  fn synchronized_output_is_buffered_until_esu_or_forced_stop() {
    let mut model = TerminalModel::new(20, 2);
    assert_eq!(model.sync_deadline(), None);

    model.advance(b"\x1b[?2026hhello");
    assert_eq!(row_text(&model.snapshot(), 0), "", "BSU 之后输出不落网格");
    assert!(model.sync_deadline().is_some());

    model.advance(b"\x1b[?2026l");
    assert_eq!(row_text(&model.snapshot(), 0), "hello");
    assert_eq!(model.sync_deadline(), None, "正常 ESU 由 vte 自己清掉超时");

    // ESU 永不到达：宿主到点强制结束
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"\x1b[?2026hstuck");
    assert_eq!(row_text(&model.snapshot(), 0), "");
    model.stop_sync();
    assert_eq!(row_text(&model.snapshot(), 0), "stuck");
    assert_eq!(model.sync_deadline(), None);
  }

  #[test]
  fn title_and_bell_are_surfaced_as_requests() {
    let mut model = TerminalModel::new(20, 4);

    model.advance(b"\x1b]0;my-title\x07");
    assert!(matches!(
        model.take_requests().as_slice(),
        [TermRequest::Title(title)] if title == "my-title"
    ));

    model.advance(b"\x07");
    assert!(matches!(model.take_requests().as_slice(), [TermRequest::Bell]));

    // OSC 0 空标题：核心给的是 Title("")（不是 ResetTitle），UI 据此回到默认标题
    model.advance(b"\x1b]0;\x07");
    assert!(matches!(
        model.take_requests().as_slice(),
        [TermRequest::Title(title)] if title.is_empty()
    ));
  }

  #[test]
  fn cursor_keeps_its_own_run_so_it_can_be_highlighted() {
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"ab");

    let snapshot = model.snapshot();
    // 光标所在格样式不同，必须独立成段，否则无法反相显示
    assert_eq!(snapshot.rows[0].len(), 2);
    assert_eq!(snapshot.rows[0][0].text, "ab");
    assert!(snapshot.rows[0][1].cursor);
    assert_eq!(snapshot.rows[0][1].text, " ");
  }

  /// 块元素独立成段、不与普通文字合并：视图要按格子几何画它们，混在
  /// 文字段里就没法整段跳过字形路径。
  #[test]
  fn block_elements_split_runs_so_the_view_can_draw_geometry() {
    let mut model = TerminalModel::new(20, 2);
    model.advance("a█b".as_bytes());

    let snapshot = model.snapshot();
    // 行尾还有光标所在的空格段（光标格保留成段），比较前三个内容段
    let texts: Vec<&str> = snapshot.rows[0].iter().map(|run| run.text.as_str()).collect();
    assert_eq!(&texts[..3], &["a", "█", "b"]);
    assert!(!snapshot.rows[0][0].block);
    assert!(snapshot.rows[0][1].block);
    assert!(!snapshot.rows[0][2].block);

    // 相邻的块元素之间照常合并（block 只区分「是块元素」）：绘制按格
    // 逐簇取几何，一段混多种块字符没有问题。行尾另有光标所在的空格段。
    model.advance("\r\n██▀".as_bytes());
    let snapshot = model.snapshot();
    let runs = &snapshot.rows[1];
    assert_eq!(runs[0].text, "██▀");
    assert_eq!(runs[0].columns, 3);
    assert!(runs[0].block);
  }

  /// 制表线与块元素同待遇：独立成段进几何路径（边框字符混排成段才能
  /// 整段跳过字形）；对角线 ╱ 不在几何范围，仍与普通文字合段。
  #[test]
  fn box_drawing_lines_split_runs_but_diagonals_stay_text() {
    let mut model = TerminalModel::new(20, 3);
    model.advance("a│b".as_bytes());

    let snapshot = model.snapshot();
    let texts: Vec<&str> = snapshot.rows[0].iter().map(|run| run.text.as_str()).collect();
    assert_eq!(&texts[..3], &["a", "│", "b"]);
    assert!(!snapshot.rows[0][0].block);
    assert!(snapshot.rows[0][1].block);
    assert!(!snapshot.rows[0][2].block);

    // 边框四角与横线连排：一段混多种制表线没有问题。行尾另有光标所在的
    // 空格段。
    model.advance("\r\n┌──┐".as_bytes());
    let snapshot = model.snapshot();
    let runs = &snapshot.rows[1];
    assert_eq!(runs[0].text, "┌──┐");
    assert_eq!(runs[0].columns, 4);
    assert!(runs[0].block);

    model.advance("\r\na╱b".as_bytes());
    let snapshot = model.snapshot();
    let runs = &snapshot.rows[2];
    assert_eq!(runs[0].text, "a╱b");
    assert!(!runs[0].block);
  }

  /// pi 这类自绘光标的 TUI 把硬件光标停在输入处再用 DECTCEM 隐藏，指望终端据此
  /// 锚定输入法：隐藏只去掉 run 上的 cursor 标记，光标格本身仍要进快照。
  #[test]
  fn hidden_cursor_keeps_its_cell_as_the_ime_anchor() {
    let mut model = TerminalModel::new(20, 3);
    // 第二行画一个反相的假光标，硬件光标停回它上面再隐藏
    model.advance(b"prompt\r\n> \x1b[7m \x1b[27m\x1b[2;3H\x1b[?25l");

    let snapshot = model.snapshot();
    assert_eq!(cursor_runs(&snapshot), 0);
    let cell = snapshot.cursor_cell.expect("隐藏的光标仍有位置");
    assert_eq!((cell.column, cell.row), (2, 1));
    // 反相格的有效前景是默认背景色，组合文本要沿用它
    assert_eq!(
      cell.foreground,
      zhimaterm_base::theme::default_theme().scheme.background
    );

    model.advance(b"\x1b[?25h");
    let snapshot = model.snapshot();
    assert_eq!(cursor_runs(&snapshot), 1);
    assert_eq!(snapshot.cursor_cell.map(|cell| (cell.column, cell.row)), Some((2, 1)));
  }

  /// 反相格（SGR 7）：前景底色互换。TUI 的假光标就是反相格——深底浅字，
  /// 视图据此给压在它上面的组合文本挑看得见的颜色。
  #[test]
  fn inverse_cell_swaps_foreground_and_background() {
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"\x1b[7m \x1b[27m");

    let scheme = zhimaterm_base::theme::default_theme().scheme;
    let snapshot = model.snapshot();
    let run = &snapshot.rows[0][0];
    assert_eq!(run.foreground, scheme.background);
    assert_eq!(run.background, scheme.foreground);
  }

  /// 终端默认前景/背景色进快照：程序 OSC 10/11 改写优先，否则主题色。
  /// 组合区（输入法 preedit）的底与字就是这一对。
  #[test]
  fn snapshot_carries_the_default_foreground_and_background() {
    let mut model = TerminalModel::new(20, 2);
    let scheme = zhimaterm_base::theme::default_theme().scheme;
    assert_eq!(model.snapshot().default_foreground, scheme.foreground);
    assert_eq!(model.snapshot().default_background, scheme.background);

    model.advance(b"\x1b]10;rgb:11/22/33\x07");
    model.advance(b"\x1b]11;rgb:44/55/66\x07");
    let snapshot = model.snapshot();
    assert_eq!(snapshot.default_foreground, 0x112233);
    assert_eq!(snapshot.default_background, 0x445566);
  }

  #[test]
  fn wide_characters_count_as_two_columns_in_a_run() {
    let mut model = TerminalModel::new(20, 2);
    model.advance("中文ab\x1b[2;1H".as_bytes());

    let snapshot = model.snapshot();
    // 宽字符各自成段（便于在两格里居中），半角字符合并成一段
    let texts: Vec<&str> = snapshot.rows[0].iter().map(|run| run.text.as_str()).collect();
    assert_eq!(texts, vec!["中", "文", "ab"]);
    assert_eq!(snapshot.rows[0][0].columns, 2);
    assert_eq!(snapshot.rows[0][2].columns, 2);
    // 2 个宽字符占 4 格 + 2 个半角字符 = 6 格，行内总格数不变
    assert_eq!(snapshot.rows[0].iter().map(|run| run.columns).sum::<usize>(), 6);
  }

  #[test]
  fn scrolling_moves_the_viewport_into_history_and_hides_the_cursor() {
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"one\r\ntwo\r\nthree");

    let bottom = model.snapshot();
    assert_eq!(bottom.display_offset, 0);
    assert_eq!(row_text(&bottom, 0), "two");
    assert_eq!(row_text(&bottom, 1), "three");
    assert_eq!(cursor_runs(&bottom), 1);
    assert!(bottom.cursor_cell.is_some());

    model.scroll(1);
    let scrolled = model.snapshot();
    assert_eq!(scrolled.display_offset, 1);
    assert_eq!(row_text(&scrolled, 0), "one");
    assert_eq!(row_text(&scrolled, 1), "two");
    // 光标绝对行不在回看视口内，不应残留高亮，输入法也没有锚点
    assert_eq!(cursor_runs(&scrolled), 0);
    assert_eq!(scrolled.cursor_cell, None);

    model.scroll_to_bottom();
    assert_eq!(model.snapshot().display_offset, 0);
  }

  #[test]
  fn scrolling_stops_at_history_and_viewport_edges() {
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"one\r\ntwo\r\nthree");

    model.scroll(50);
    assert_eq!(model.display_offset(), 1);
    model.scroll(-50);
    assert_eq!(model.display_offset(), 0);
  }

  #[test]
  fn click_count_maps_to_selection_semantics() {
    assert_eq!(SelectionKind::from_click_count(1), SelectionKind::Simple);
    assert_eq!(SelectionKind::from_click_count(2), SelectionKind::Word);
    assert_eq!(SelectionKind::from_click_count(3), SelectionKind::Line);
    // 更多次点击回到精确选区，不会一直扩大
    assert_eq!(SelectionKind::from_click_count(4), SelectionKind::Simple);
  }

  #[test]
  fn word_and_line_selection_expand_from_the_clicked_cell() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"hello world");

    model.begin_selection(3, 0, CellSide::Left, SelectionKind::Word);
    assert_eq!(model.selection_text().as_deref(), Some("hello"));

    // 行选包含行末换行：复制多行时才能保持换行结构
    model.begin_selection(3, 0, CellSide::Left, SelectionKind::Line);
    assert_eq!(model.selection_text().as_deref(), Some("hello world\n"));
  }

  #[test]
  fn block_selection_takes_a_rectangle_across_rows() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"abcd\r\nefgh");

    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Block);
    model.extend_selection(1, 1, CellSide::Right);

    assert_eq!(model.selection_text().as_deref(), Some("ab\nef"));
  }

  #[test]
  fn selection_reports_text_and_marks_runs() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"hello world");

    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    model.extend_selection(4, 0, CellSide::Right);

    let snapshot = model.snapshot();
    assert_eq!(selected_text(&snapshot, 0), "hello");
    assert_eq!(model.selection_text().as_deref(), Some("hello"));

    model.clear_selection();
    assert_eq!(model.selection_text(), None);
    assert_eq!(selected_text(&model.snapshot(), 0), "");
  }

  #[test]
  fn single_click_does_not_leave_a_one_cell_highlight() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"hello");

    // 单击只建立了一个空选区：松开时必须被清掉，而不是留在画面上当一个高亮格
    model.begin_selection(1, 0, CellSide::Left, SelectionKind::Simple);
    assert!(model.finish_selection(), "单击留下的空选区应被清除");
    assert!(!model.finish_selection(), "已经没有选区时不应报告变化");
    assert_eq!(model.selection_text(), None);
  }

  #[test]
  fn selection_snaps_to_the_wide_character_leading_cell() {
    let mut model = TerminalModel::new(20, 3);
    model.advance("中x".as_bytes());

    // 第 1 列是「中」的尾格：锚点必须回到前导格，否则会把字符切成两半
    model.begin_selection(1, 0, CellSide::Left, SelectionKind::Simple);
    model.extend_selection(1, 0, CellSide::Right);

    assert_eq!(model.selection_text().as_deref(), Some("中"));
  }

  #[test]
  fn selection_follows_history_rows_after_scrolling() {
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"one\r\ntwo\r\nthree");

    // 回看一行后，视口第 0 行是历史里的 "one"
    model.scroll(1);
    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    model.extend_selection(2, 0, CellSide::Right);

    assert_eq!(model.selection_text().as_deref(), Some("one"));
  }

  /// 行选跨软折行：逻辑行是一条，复制出来不应在折行处断开。
  #[test]
  fn line_selection_follows_a_soft_wrap() {
    let mut model = TerminalModel::new(6, 4);
    model.advance(b"abcdefghij");

    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Line);
    assert_eq!(model.selection_text().as_deref(), Some("abcdefghij\n"));
  }

  /// 隐藏文本（SGR 8）仍可选中复制：画面上不画字形，剪贴板里是真实文本。
  #[test]
  fn copied_hidden_text_is_not_dropped() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"\x1b[8msecret\x1b[0m");

    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Word);
    assert_eq!(model.selection_text().as_deref(), Some("secret"));
  }

  /// 制表符按制表位展开成空格存放在网格里，复制时只留一个 `\t`，
  /// 不能把补位的空格也带出去。
  #[test]
  fn copied_line_keeps_tabs_compact() {
    let mut model = TerminalModel::new(20, 3);
    model.advance(b"a\tb");

    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Line);
    assert_eq!(model.selection_text().as_deref(), Some("a\tb\n"));
  }

  /// 软折行两段是同一逻辑行，两条引擎都按逻辑内容匹配，跨折行命中——
  /// ADR-015「单次匹配不跨行」的旧行为随 ADR-078 分后端后被两条引擎的
  /// 原生搜索共同取代（上游 `search_next` 与核心 Search 都按逻辑行喂）。
  #[test]
  fn search_matches_across_a_soft_wrap_on_both_engines() {
    let wheel_case = |backend: BackendKind| {
      let mut model = TerminalModel::with_backend(backend, 6, 3, 30);
      // 6 列写 7 个字符：第 7 个字符折到下一行，两行是同一条逻辑行
      model.advance(b"abcdefg");
      (
        model.search("fg", false, SearchDirection::Forward).kind(),
        model.search("abc", false, SearchDirection::Forward).kind(),
      )
    };
    assert_eq!(wheel_case(BackendKind::Alacritty), ("hit", "hit"), "上游按逻辑行匹配");
    assert_eq!(wheel_case(BackendKind::Ghostty), ("hit", "hit"), "核心按逻辑行匹配");
  }

  /// 正则的 \s+ 吃不到硬换行，单次匹配不跨物理行——两条引擎一致的边界。
  #[test]
  fn matches_stay_within_a_single_line() {
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"tail needle\r\nnext head\r\n");

    // 跨行模式不命中
    assert_eq!(
      model.search(r"needle\s+next", true, SearchDirection::Forward).kind(),
      "miss"
    );

    // 同内容压在一行上：单行内的正则跨格匹配命中，高亮是这一段
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"one needle  two\r\n");
    assert_eq!(
      model.search(r"needle\s+two", true, SearchDirection::Forward).kind(),
      "hit"
    );
    assert_eq!(
      model.snapshot().search_highlight,
      Some(SearchHighlight { row: 0, columns: 4..15 })
    );
  }

  /// 搜索范围是一整圈：视口里扫完会绕回历史，不会因为停在底部就漏掉更早的输出。
  #[test]
  fn search_wraps_from_the_viewport_into_history() {
    let mut model = TerminalModel::new(20, 2);
    model.advance(b"needle-one\r\nx\r\nneedle-two\r\n");

    let first = model.search("needle", false, SearchDirection::Forward);
    let second = model.search("needle", false, SearchDirection::Forward);
    let (first_line, second_line) = (first.line(), second.line());
    let (Some(first_line), Some(second_line)) = (first_line, second_line) else {
      panic!("两处都应命中");
    };
    assert!(
      second_line < first_line,
      "扫完视口应绕回更早的历史：{second_line} < {first_line}"
    );
  }

  /// 搜索语义（ADR-015）：默认字面匹配、大小写智能、正则开关。
  #[test]
  fn search_matches_are_case_smart_and_literal_by_default() {
    // 模式全小写 → 不区分大小写：error 命中 ERROR
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"ERROR boom\r\nplain line\r\n");
    assert_eq!(model.search("error", false, SearchDirection::Forward).kind(), "hit");

    // 模式含大写 → 区分：ERROR 不命中 error
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"error boom\r\nplain line\r\n");
    assert_eq!(model.search("ERROR", false, SearchDirection::Forward).kind(), "miss");

    // 字面模式：点号就是点号，不吃任意字符
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"v1.2 release\r\nv192 release\r\n");
    assert_eq!(model.search("v1.2", false, SearchDirection::Forward).kind(), "hit");

    // 正则开：点号吃任意字符，v1x2 也能命中
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"v1x2 secret\r\n");
    assert_eq!(model.search("v1.2", true, SearchDirection::Forward).kind(), "hit");

    // 无匹配与空模式
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"nothing here\r\n");
    assert_eq!(model.search("needle", false, SearchDirection::Forward).kind(), "miss");
    assert_eq!(model.search("", false, SearchDirection::Forward).kind(), "miss");
  }

  /// 匹配恰在行尾/行首时，继续导航不能卡在同一处：搜索原点要越到相邻行。
  #[test]
  fn navigation_advances_past_matches_at_the_line_edges() {
    let mut model = TerminalModel::new(10, 3);
    // 第 0 行的匹配结束在最后一列；第 1 行的匹配起始在第 0 列
    model.advance(b"         a\r\na\r\n");

    let first = model.search("a", false, SearchDirection::Forward);
    assert_eq!(first.line(), Some(0), "第一处应在第 0 行行尾");
    let second = model.search("a", false, SearchDirection::Forward);
    assert_eq!(second.line(), Some(1), "行尾匹配之后应前进到下一处，而不是原地打转");
    assert_eq!(
      model.snapshot().search_highlight,
      Some(SearchHighlight { row: 1, columns: 0..1 })
    );

    // 反向：行首匹配之后应退到上一处
    let back = model.search("a", false, SearchDirection::Backward);
    assert_eq!(back.line(), Some(0), "行首匹配之后应退回上一处");
  }

  /// 字面模式的正则转义必须能被上游接受：含 `#`、`-`、`{`、`~` 这类标点的
  /// 普通文本不能因为转义序列被拒而误报「正则无效」。
  #[test]
  fn literal_patterns_with_punctuation_stay_searchable() {
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"conn #3 (draft) a-b v{1} ~x\r\n");

    for pattern in ["#3", "(draft)", "a-b", "v{1}", "~x"] {
      assert_eq!(
        model.search(pattern, false, SearchDirection::Forward).kind(),
        "hit",
        "字面模式的 {pattern} 应命中"
      );
    }

    // 字面模式下点号就是点号，不吃任意字符
    assert_eq!(model.search("v.1", false, SearchDirection::Forward).kind(), "miss");
  }

  /// 正则模式下编译失败要如实回报，不当成「无匹配」。
  #[test]
  fn invalid_regex_is_reported_as_invalid_not_empty() {
    let mut model = TerminalModel::new(40, 4);
    model.advance(b"content\r\n");
    assert_eq!(
      model.search("[unclosed", true, SearchDirection::Forward).kind(),
      "invalid"
    );
  }

  /// 搜索回报整份网格（视口 + 滚动历史）的匹配总数：滚出视口的历史命中
  /// 也要计入；无匹配总数 0；正则无效没有可数结果（is_invalid 标红输入框）。
  #[test]
  fn search_reports_the_total_match_count_across_history() {
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"needle one\r\nplain\r\nneedle two\r\nneedle three\r\n");

    let outcome = model.search("needle", false, SearchDirection::Forward);
    assert_eq!(outcome.total(), Some(3), "视口外的历史命中也要计入");
    assert!(outcome.line().is_some());

    // 无匹配：总数 0；同一行多处命中各算一条（一行两处 → 数两处）
    let miss = model.search("absent", false, SearchDirection::Forward);
    assert_eq!(miss.total(), Some(0));

    let mut model = TerminalModel::new(40, 3);
    model.advance(b"pair pair\r\n");
    let doubled = model.search("pair", false, SearchDirection::Forward);
    assert_eq!(doubled.total(), Some(2), "同行两处各算一条");

    // 正则无效：没有可数的结果
    let invalid = model.search("[unclosed", true, SearchDirection::Forward);
    assert_eq!(invalid.total(), None);
    assert!(invalid.is_invalid());
  }

  /// 历史深处的命中要滚进视口，且快照里给出视口行号与列区间的高亮。
  #[test]
  fn search_scrolls_history_into_view_and_reports_the_highlight() {
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"first\r\nneedle here\r\nthird\r\nfourth\r\nfifth\r\nsixth\r\n");

    let outcome = model.search("needle", false, SearchDirection::Forward);
    assert!(matches!(outcome, SearchOutcome::Matched { .. }), "应命中");

    let snapshot = model.snapshot();
    // 匹配行已对齐到视口（历史深处 → 视口中部附近）
    let row = snapshot
      .rows
      .iter()
      .position(|runs| row_runs_text(runs).contains("needle"))
      .expect("命中行应已滚进视口");
    assert_eq!(snapshot.search_highlight, Some(SearchHighlight { row, columns: 0..6 }));
  }

  /// 屏内已有的命中不动视口；无匹配不动视口也不留高亮。
  #[test]
  fn on_screen_hits_keep_the_viewport_and_misses_clear_the_highlight() {
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"alpha\r\nbeta visible\r\ngamma\r\n");
    let before = model.snapshot().display_offset;

    let snapshot_taken = model.search("visible", false, SearchDirection::Forward);
    assert!(matches!(snapshot_taken, SearchOutcome::Matched { .. }));
    assert_eq!(model.snapshot().display_offset, before, "屏内命中不应跳视口");
    assert!(model.snapshot().search_highlight.is_some());

    model.search("absent", false, SearchDirection::Forward);
    let snapshot = model.snapshot();
    assert_eq!(snapshot.display_offset, before, "无匹配不应跳视口");
    assert!(snapshot.search_highlight.is_none(), "无匹配应清高亮");

    model.search("alpha", false, SearchDirection::Forward);
    assert!(model.snapshot().search_highlight.is_some());
    model.clear_search();
    assert!(model.snapshot().search_highlight.is_none(), "clear_search 应清高亮");
  }

  /// 回车/⇧回车在多个匹配间往返，匹配行号单调变化。
  #[test]
  fn search_navigates_between_matches_in_both_directions() {
    let mut model = TerminalModel::new(40, 2);
    model.advance(b"start\r\nhit one\r\nmiddle\r\nhit two\r\nend\r\n");

    let first = model.search("hit", false, SearchDirection::Forward);
    let second = model.search("hit", false, SearchDirection::Forward);
    let (first_line, second_line) = (first.line(), second.line());
    let (Some(first_line), Some(second_line)) = (first_line, second_line) else {
      panic!("两处都应命中");
    };
    assert!(second_line > first_line, "向前导航应到更晚的匹配");

    // 向后回到第一处
    let back = model.search("hit", false, SearchDirection::Backward);
    assert_eq!(back.line(), Some(first_line));
  }

  /// 测试辅助：把搜索结果折叠成一个可读标签。
  trait SearchOutcomeKind {
    fn kind(&self) -> &'static str;
  }

  impl SearchOutcomeKind for SearchOutcome {
    fn kind(&self) -> &'static str {
      match self {
        SearchOutcome::Matched { .. } => "hit",
        SearchOutcome::NoMatch => "miss",
        SearchOutcome::InvalidPattern => "invalid",
      }
    }
  }

  /// 折断逻辑行的开头滚出视口上方（回看历史）：可见半截缺 scheme，
  /// 识别要越过视口边界读全逻辑行（ghostty 后端，与生产同后端）。
  #[test]
  fn wrapped_url_with_head_scrolled_off_keeps_full_link() {
    let mut model = super::TerminalModel::with_backend(super::backend::BackendKind::Ghostty, 20, 3, 30);
    model.advance(b"see https://example.com/long\r\n");
    model.advance(b"tail1\r\ntail2\r\n");
    model.scroll(1);

    let snapshot = model.snapshot();
    // 视口首行是折断逻辑行的后半段，仍指向完整 URL
    assert_eq!(row_text(&snapshot, 0), "com/long");
    assert_eq!(
      snapshot.rows[0].iter().find(|run| run.link.is_some()).unwrap().link,
      Some(TerminalLink::Url("https://example.com/long".into()))
    );
  }

  // ---------- UX-06 – 17：链接边界与相对路径（M7，ADR-078） ----------

  /// CORE-12 生产入口（L）：`extend_selection_over` 的越界量触发边缘
  /// 滚动；无越界时与普通 extend 一致。
  #[test]
  fn extend_selection_over_drives_edge_autoscroll() {
    let mut model = TerminalModel::with_backend(super::backend::BackendKind::Ghostty, 40, 3, 100);
    model.apply_geometry(40, 3, 8, 16);
    for index in 0..10 {
      model.advance(format!("line {index}\r\n").as_bytes());
    }
    let offset_before = model.display_offset();
    // 指针在视口首行且越出上缘 5px：滚一行 + 选区续上
    model.begin_selection(5, 0, CellSide::Left, SelectionKind::Simple);
    model.extend_selection_over(5, 0, CellSide::Left, Some(VerticalOvershoot::Up(5.0)));
    assert!(model.display_offset() > offset_before, "越界触发滚动");
    assert!(model.selection_text().is_some(), "选区续上");

    // alacritty：忽略越界（无边缘滚动能力），普通延伸照常
    let mut model = TerminalModel::with_backend(super::backend::BackendKind::Alacritty, 40, 3, 100);
    for index in 0..10 {
      model.advance(format!("line {index}\r\n").as_bytes());
    }
    let offset_before = model.display_offset();
    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    model.extend_selection_over(4, 0, CellSide::Right, Some(VerticalOvershoot::Up(5.0)));
    assert_eq!(model.display_offset(), offset_before, "alacritty 忽略越界");
    // 视口 row 0 是 "line 7"（10 行进 3 行屏），列 0..4 = "line "
    assert_eq!(model.selection_text().as_deref(), Some("line "), "普通延伸照常");
  }

  /// CORE-08：Shift 旁路鼠标上报做本地选区（两后端共有裁决，ADR-078 §6）。
  #[test]
  fn shift_bypasses_mouse_reporting_for_local_selection() {
    use super::MouseDispatch;
    let gesture = |shift: bool| zhimaterm_base::input::MouseGesture {
      action: zhimaterm_base::input::MouseAction::Press {
        button: zhimaterm_base::input::MouseButton::Left,
        click_count: 1,
      },
      column: 0,
      row: 0,
      side: CellSide::Left,
      modifiers: zhimaterm_base::input::GestureModifiers {
        shift,
        ..Default::default()
      },
    };
    let mut model = TerminalModel::new(40, 3);
    model.advance(b"hello world");
    model.advance(b"\x1b[?1002h\x1b[?1006h");
    // 不按 Shift：上报给程序
    assert!(matches!(
      model.dispatch_mouse(&gesture(false)),
      MouseDispatch::Program(_)
    ));
    // 按住 Shift：本地手势，零字节进 PTY
    assert_eq!(model.dispatch_mouse(&gesture(true)), MouseDispatch::Local);
    // 本地选区照常工作
    model.begin_selection(0, 0, CellSide::Left, SelectionKind::Simple);
    model.extend_selection(4, 0, CellSide::Right);
    assert_eq!(model.selection_text().as_deref(), Some("hello"));
  }

  /// UX-06：中文标点结束 URL。
  #[test]
  fn url_ends_at_cjk_punctuation() {
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"\xe8\xa7\x81https://example.com/x\xef\xbc\x8c\xe5\x8f\xa6https://example.org/y\xe3\x80\x82");
    model.advance(b"\x1b[2;1H");
    let runs = &model.snapshot().rows[0];
    let link = runs.iter().find_map(|run| run.link.clone());
    assert_eq!(link, Some(TerminalLink::Url("https://example.com/x".into())));
    let link2 = runs.iter().filter_map(|run| run.link.clone()).next_back();
    assert_eq!(link2, Some(TerminalLink::Url("https://example.org/y".into())));
  }

  /// UX-07：制表线字符（U+2500–U+259F）结束 URL。
  #[test]
  fn url_ends_at_box_drawing() {
    let mut model = TerminalModel::new(60, 3);
    model.advance("\u{2502}https://a.b/c\u{2502}".as_bytes());
    model.advance(b"\x1b[2;1H");
    let runs = &model.snapshot().rows[0];
    let link = runs.iter().find_map(|run| run.link.clone());
    assert_eq!(link, Some(TerminalLink::Url("https://a.b/c".into())));
  }

  /// UX-08：URL 内部的中文与 ASCII 标点不被截断。
  #[test]
  fn url_keeps_cjk_letters_and_ascii_punctuation() {
    let mut model = TerminalModel::new(60, 3);
    model.advance("https://example.com/\u{8def}\u{5f84},a=b".as_bytes());
    model.advance(b"\x1b[2;1H");
    let runs = &model.snapshot().rows[0];
    let link = runs.iter().find_map(|run| run.link.clone());
    assert_eq!(
      link,
      Some(TerminalLink::Url("https://example.com/\u{8def}\u{5f84},a=b".into()))
    );
  }

  /// UX-10/11/15/16/17：相对路径的悬停解析——存在性按当前目录判定、
  /// 结果缓存、带 scheme 的 token 不当路径。
  #[test]
  fn relative_path_links_against_the_session_cwd() {
    let dir = std::env::temp_dir().join("zhimaterm-ux-relative");
    std::fs::create_dir_all(dir.join("src")).expect("建临时目录");
    std::fs::write(dir.join("src").join("main.rs"), b"").expect("建文件");
    let mut model = TerminalModel::new(60, 3);
    model.advance(b"error at src/main.rs:12 end");
    model.advance(b"\x1b[2;1H");

    // 没设目录：不是链接
    assert_eq!(model.link_at(9, 0), None);
    // 设目录后 token 成链
    model.set_link_directory(Some(dir.clone()));
    let link = model.link_at(12, 0);
    assert!(
      matches!(&link, Some(TerminalLink::FilePath { path, line: Some(12), .. }) if path.as_ref() == "src/main.rs"),
      "相对路径成链带行号：{link:?}"
    );
    // 缓存：删掉文件后同一 (目录, 原文) 仍命中（UX-16 缓存语义）
    std::fs::remove_file(dir.join("src").join("main.rs")).expect("删文件");
    assert!(model.link_at(12, 0).is_some(), "缓存命中不再访问磁盘");
    // 换目录清缓存（UX-15）
    let empty = std::env::temp_dir().join("zhimaterm-ux-empty");
    std::fs::create_dir_all(&empty).expect("建空目录");
    model.set_link_directory(Some(empty.clone()));
    assert_eq!(model.link_at(12, 0), None, "目录变化后重查：不存在不成链");

    // 白名单与目录边界（ADR-055 编辑器语义）：目录与名单外二进制不成链，
    // 名单内的文本文件照常
    let mut model = TerminalModel::new(80, 3);
    std::fs::create_dir_all(dir.join("sub")).expect("建目录");
    std::fs::write(dir.join("app.exe"), b"").expect("建二进制");
    std::fs::write(dir.join("notes.md"), b"").expect("建文本");
    model.set_link_directory(Some(dir.clone()));
    model.advance(b"sub app.exe notes.md");
    assert_eq!(model.link_at(0, 0), None, "目录不当链接");
    assert_eq!(model.link_at(4, 0), None, "名单外二进制不当链接");
    assert!(model.link_at(12, 0).is_some(), "名单内文本照常成链");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
  }

  /// UX-17：带 scheme 的 token 不当路径（C: 盘符豁免归绝对路径规则）。
  /// `link_at` 是相对路径解析器，scheme token 一律不落回路径；同行放一
  /// 个真实存在的相对路径作对照，防止「整行都取不到 token」的空洞通过。
  #[test]
  fn scheme_tokens_are_not_paths() {
    let dir = std::env::temp_dir().join("zhimaterm-ux-scheme");
    std::fs::create_dir_all(&dir).expect("建临时目录");
    std::fs::write(dir.join("readme.md"), b"").expect("建文件");
    let mut model = TerminalModel::new(80, 3);
    model.set_link_directory(Some(dir));
    // 列 0–12 "https://a.b/x"、空格 13、列 14–27 "gopher://a.b/x"、
    // 空格 28、列 29–37 "readme.md"
    model.advance(b"https://a.b/x gopher://a.b/x readme.md");

    assert_eq!(model.link_at(0, 0), None, "URL token 不当路径");
    assert_eq!(model.link_at(14, 0), None, "名单外 scheme 同样不当路径");
    let link = model.link_at(29, 0);
    assert!(
      matches!(&link, Some(TerminalLink::FilePath { path, .. }) if path.as_ref() == "readme.md"),
      "同行的真实相对路径照常成链：{link:?}"
    );
  }

  /// RN-02：小更新物化成本（200×80 视口、1 行变化 vs 全量）。这是墙钟
  /// 基准，数值依赖构建档位与机器负载，不进默认套件——按 perf runbook
  /// 的口径用 `--ignored` 跑，结果以 release 构建汇报（D10 的去留依据）。
  /// 两种帧各计同样多的帧数，比较的是**单帧均值**。
  #[test]
  #[ignore = "墙钟基准：cargo test -p zhimaterm-terminal --release one_dirty_row -- --ignored --nocapture"]
  fn one_dirty_row_costs_less_than_full_rows() {
    let mut core = super::backend::create_backend(super::backend::BackendKind::Ghostty, 200, 80, 200);
    super::backend::TerminalCore::resize(core.as_mut(), 200, 80, 8, 16);
    for index in 0..90 {
      super::backend::TerminalCore::advance(
        core.as_mut(),
        format!("line {index} padding to make rows wide {:<120}\r\n", "").as_bytes(),
      );
    }
    let mut frame = super::backend::ViewportFrame::new();
    super::backend::TerminalCore::read_viewport(core.as_mut(), &mut frame);

    // 预热后计时：增量帧（屏上原地重写一行，核心只标该行 dirty）vs
    // 全量帧（回看偏移变化强制全量物化），各 rounds 帧
    let rounds = 50;
    let mean = |total: std::time::Duration| total / rounds;
    let mut incremental_total = std::time::Duration::ZERO;
    let mut full_total = std::time::Duration::ZERO;
    for index in 0..rounds {
      super::backend::TerminalCore::advance(core.as_mut(), format!("\x1b[5;1Hrow {index} {:<120}", "").as_bytes());
      let start = std::time::Instant::now();
      super::backend::TerminalCore::read_viewport(core.as_mut(), &mut frame);
      incremental_total += start.elapsed();

      // 回到底部那一帧也是全量，不计时（等下一轮的增量帧前先把状态归位）
      core.scroll(1);
      let start = std::time::Instant::now();
      super::backend::TerminalCore::read_viewport(core.as_mut(), &mut frame);
      full_total += start.elapsed();
      core.scroll_to_bottom();
      super::backend::TerminalCore::read_viewport(core.as_mut(), &mut frame);
    }
    let (per_frame_incremental, per_frame_full) = (mean(incremental_total), mean(full_total));
    println!(
      "RN-02: per_frame_incremental={per_frame_incremental:?} per_frame_full={per_frame_full:?} rounds={rounds}"
    );
    assert!(
      per_frame_incremental < per_frame_full,
      "增量物化的单帧成本应低于全量：inc={per_frame_incremental:?} full={per_frame_full:?}"
    );
  }

  /// RN-01：增量物化与全量逐格相等（驱动输出、滚动、选区、搜索、光标
  /// 与回看，逐帧对比增量帧与慢路径逐行重读）。
  #[test]
  fn incremental_viewport_matches_full_materialization() {
    use super::backend::RowBuffer;
    let mut core = super::backend::create_backend(super::backend::BackendKind::Ghostty, 30, 4, 100);
    core.resize(30, 4, 8, 16);
    let mut frame = super::backend::ViewportFrame::new();
    let mut slow = RowBuffer::default();

    let check = |core: &mut Box<dyn super::backend::TerminalCore>,
                 frame: &mut super::backend::ViewportFrame,
                 slow: &mut RowBuffer,
                 stage: &str| {
      super::backend::TerminalCore::read_viewport(core.as_mut(), frame);
      for row in 0..core.screen_lines() {
        let line = row as i32 - frame.offset as i32;
        super::backend::GridView::read_row(core.as_ref(), line, slow);
        assert_eq!(
          frame.rows[row].cells, slow.cells,
          "{stage}: 视口第 {row} 行与慢路径不一致"
        );
      }
    };

    core.advance(b"alpha\r\nbeta\r\ngamma");
    check(&mut core, &mut frame, &mut slow, "首次输出");
    core.advance(b"\x1b[31mred\x1b[0m\r\n");
    check(&mut core, &mut frame, &mut slow, "增量输出");
    core.advance(b"\x1b[?1049h\x1b[2Jalt\x1b[?1049l");
    check(&mut core, &mut frame, &mut slow, "备用屏往返");
    core.scroll(1);
    check(&mut core, &mut frame, &mut slow, "回看滚动");
    core.advance("中文\u{2500}\r\n".as_bytes());
    check(&mut core, &mut frame, &mut slow, "宽字符与制表线");
    core.resize(20, 4, 8, 16);
    check(&mut core, &mut frame, &mut slow, "resize");
  }

  /// 折断逻辑行的结尾滚出视口下方（回看历史停在中间）：同上，越过
  /// 视口下界读全逻辑行。
  #[test]
  fn wrapped_url_with_tail_scrolled_off_keeps_full_link() {
    let mut model = super::TerminalModel::with_backend(super::backend::BackendKind::Ghostty, 20, 3, 30);
    // 网格：历史 h1 h2，活动区 h3、URL 前半（wrap）、URL 后半（末行）
    model.advance(b"h1\r\nh2\r\nh3\r\n");
    model.advance(b"see https://example.com/long");
    model.scroll(1);

    let snapshot = model.snapshot();
    assert_eq!(row_text(&snapshot, 2), "see https://example.");
    assert_eq!(
      snapshot.rows[2].iter().find(|run| run.link.is_some()).unwrap().link,
      Some(TerminalLink::Url("https://example.com/long".into()))
    );
  }
}
