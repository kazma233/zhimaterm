//! 设置表单与设置模态：左栏分类导航，右栏只画当前分类的字段（ADR-071）。
//! 基本（界面字体与字号、文本编辑器、排查日志开关与诊断目录）、终端（终端
//! 字体字号、连字与特性、滚动历史上限 ADR-035、终端核心、⌥ 键）、会话
//! （本地 Shell / 工作目录 ADR-036、PowerShell 同步、关闭后恢复会话内容）
//! 与 AI（Agent hooks 恢复开关 + 各工具的安装状态行，ADR-069）各归一类。
//!
//! 字体都只能从下拉里选，不提供自由输入——名字敲错会静默回退，界面错字体、
//! 终端错网格。表单只采集选择，生效与持久化由应用层的「应用」动作完成。
//! 交互机制与连接表单同一套（ADR-026）：表单内部交互（换分类、下拉、开关、
//! 恢复默认）由渲染层直调表单实体自改、表单自己 notify；外壳经 observe 感知
//! 重画，只有语义动作（应用 / 取消）经 [`ModalActions`] 回调改应用状态。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
  AnyElement, App, Bounds, Context, Entity, FocusHandle, KeyDownEvent, Keystroke, MouseDownEvent, Pixels, Role, Window,
  div, px, relative,
};

use crate::settings::{
  DEFAULT_SCROLLING_HISTORY, MAX_SCROLLING_HISTORY, MAX_UI_FONT_SIZE, MIN_UI_FONT_SIZE, PaddingColorMode,
  SettingsValues, validate_font_features, validate_font_size, validate_local_shell, validate_local_workdir,
  validate_minimum_contrast, validate_scrolling_history, validate_text_editor, validate_ui_font_size,
};
use zhimaterm_session::agent_hook::AgentHookTool;
use zhimaterm_session::agent_hook_install::{HookInstallState, HookIntegrationStatus};
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_ui::card;
use zhimaterm_ui::font;
use zhimaterm_ui::icon;
use zhimaterm_ui::input::{self, TextInput};
use zhimaterm_ui::overlay::{KeyHandling, ModalView, Species};
use zhimaterm_ui::panel::{self, StatusTone};
use zhimaterm_ui::scrollbar::Scrollbar;
use zhimaterm_ui::select;
use zhimaterm_ui::select::{plain_select_popover, plain_select_row, select_backdrop, select_popover, select_row};
use zhimaterm_ui::text;
use zhimaterm_ui::{DEFAULT_UI_FONT_SIZE, WindowAction, radius, space, ui_rems};

/// 带工具参数的窗口动作（逐工具安装/卸载）。
pub type ToolWindowAction = Rc<dyn Fn(AgentHookTool, &mut Window, &mut App)>;

/// 设置模态的交互装配：只有真正回外壳的语义动作。表单内部交互不经这里。
pub struct ModalActions {
  /// 「应用」：校验表单并把设置生效到界面与持久化
  pub apply: WindowAction,
  /// 「打开设置文件」：外壳用当前生效的编辑器档位打开盘上的
  /// settings.json（ADR-055 修订）。动作区与冻结横幅两处共用同一动作。
  pub open_file: WindowAction,
  /// 点目录路径：用系统文件管理器打开回滚记录目录（ADR-039），
  /// 目录不存在时由外壳先建好再开。
  pub open_scrollback_dir: WindowAction,
  /// 点目录路径：用系统文件管理器打开诊断目录（ADR-075 修订段），
  /// 目录不存在时由外壳先建好再开。
  pub open_diag_dir: WindowAction,
  /// 显式安装全部检测到的 Agent hooks（ADR-069 修订）。
  pub install_agent_hooks: WindowAction,
  /// 显式卸载全部 Agent hooks。
  pub uninstall_agent_hooks: WindowAction,
  /// 单工具安装/卸载：检测只作提示，未检测到也允许用户显式安装。
  pub install_agent_hook: ToolWindowAction,
  pub uninstall_agent_hook: ToolWindowAction,
  /// 「取消」：关闭表单。要窗口：关闭时把焦点还给会话
  pub cancel: WindowAction,
}

/// 表单里的下拉：两个字体选择、本地 Shell 与文本编辑器，
/// 共用一套 select 组件。同一时间最多展开一个。（终端核心不是下拉：
/// 图标单选，ADR-060。）
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DropdownField {
  Terminal,
  Interface,
  Shell,
  /// 文本编辑器档位（ADR-055）：路径点击的打开目标，立即生效。
  Editor,
  /// 留白底色（UX-25–31）：终端四周留白画什么颜色，应用后立即生效。
  Padding,
}

impl DropdownField {
  /// 展开浮层的元素 id（同一时间只存在一个浮层）。
  fn popover_id(self) -> &'static str {
    match self {
      Self::Terminal => "font-select-popover",
      Self::Interface => "ui-font-select-popover",
      Self::Shell => "shell-select-popover",
      Self::Editor => "editor-select-popover",
      Self::Padding => "padding-select-popover",
    }
  }
}

/// 非文本控件：Enter 的语义分派与焦点环测试共用。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SettingsControl {
  Dropdown(DropdownField),
  Ligatures,
  OptionAsAlt,
  RestoreScrollback,
  RestoreAgentSessions,
  PowershellCwd,
  TraceLog,
  Backend(BackendKind),
  ResetSection,
  ScrollbackDir,
  DiagnosticsDir,
  InstallAllHooks,
  UninstallAllHooks,
}

/// 选择框 bounds 槽位：渲染帧写入，展开的浮层按它定位。
type BoundsSlot = Rc<Cell<Bounds<Pixels>>>;

/// 一个下拉的全部状态：选中项下标 + 选择框 bounds。展开与否由表单的
/// `open: Option<DropdownField>` 单值表达，同一时间最多展开一个。
struct DropdownState {
  selected: usize,
  bounds: BoundsSlot,
}

impl DropdownState {
  fn new(selected: usize) -> Self {
    Self {
      selected,
      bounds: Rc::new(Cell::new(Bounds::default())),
    }
  }
}

/// 注册表式下拉（Shell 与文本编辑器）的选择三态：系统默认 / 候选 / 自定义
/// 路径。下标规则两边一致：labels = 系统默认 + 候选 + 自定义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegistryChoice {
  Default,
  Candidate(usize),
  Custom,
}

impl RegistryChoice {
  /// 在 labels（系统默认 + 候选 + 自定义）里的下标。
  fn index(self, candidates: usize) -> usize {
    match self {
      Self::Default => 0,
      Self::Candidate(index) => index + 1,
      Self::Custom => candidates + 1,
    }
  }

  /// 下拉下标 → 选择。
  fn from_index(index: usize, candidates: usize) -> Self {
    if index == 0 {
      Self::Default
    } else if index > candidates {
      Self::Custom
    } else {
      Self::Candidate(index - 1)
    }
  }
}

/// 打开表单时的候选快照：字体与 Shell 候选由外壳取一次传入（connect 表单
/// 收 font 参数的同一先例——环境枚举不进表单），下标解析与预填归表单。
pub struct CandidateLists {
  /// 等宽字体候选：终端字体只能从这里选
  pub terminal_fonts: Vec<String>,
  /// 界面字体候选：全部系统字体，第一项是系统默认
  pub ui_fonts: Vec<String>,
  /// 本地 Shell 候选：系统注册表路径
  pub shells: Vec<String>,
  /// 已安装编辑器的档位 id（vscode/zed，探测结果）：文本编辑器下拉候选
  pub editors: Vec<String>,
}

/// 自定义 Shell 输入的占位路径：只作格式提示，不代表任何平台的默认。
const CUSTOM_SHELL_PLACEHOLDER: &str = "/usr/local/bin/fish";

/// 自定义编辑器输入的占位路径：同上，只作格式提示。
const CUSTOM_EDITOR_PLACEHOLDER: &str = "/usr/local/bin/nvim";

/// 手输字体特性的占位串（ADR-059）：一组常见的非连字特性作格式提示。
const FONT_FEATURES_PLACEHOLDER: &str = "ss01 1, zero 1";

/// 设置模态的分类（ADR-071，2026-12-18 修订：分类名不带「设置」后缀——
/// 容器已叫设置；诊断并入「基本」，不再单独成栏）。左栏一行一项，右栏只画
/// 当前分类。按「用户要改什么」划，生效时机写进页面标题与各条目后的说明
/// 按钮。声明顺序即左栏行序，也是校验顺序——多个字段出错时按它取「第一处」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
  Basic,
  Terminal,
  Session,
  AgentHooks,
}

impl SettingsSection {
  /// 左栏行序；各元素在 [`Self::ALL`] 里的位置必须与 [`Self::index`] 一致。
  pub const ALL: [Self; 4] = [Self::Basic, Self::Terminal, Self::Session, Self::AgentHooks];

  /// 左栏与页面标题共用的名字。
  fn title(self) -> &'static str {
    match self {
      // Agent hooks 分类只把左栏与页面标题这层叫 AI：条目与文档口径仍是
      // Agent 术语（GLOSSARY），四个工具都是 AI 编码代理
      Self::Basic => "基本",
      Self::Terminal => "终端",
      Self::Session => "会话",
      Self::AgentHooks => "AI",
    }
  }

  /// 页面标题后说明按钮的文案：先说这一页管什么，再写生效时机，与多数条目
  /// 不同的例外写在这里，不靠读者猜。AI 页另带 ADR-069 要求写明的恢复限制。
  fn info(self) -> &'static str {
    match self {
      Self::Basic => {
        "界面字体与字号、文本编辑器，排查日志的开关与诊断目录\n\
         应用后立即生效，不用重启"
      }
      Self::Terminal => {
        "终端字体字号、连字与字体特性，终端核心、滚动历史等\n\
         应用后立即生效，终端核心除外（只影响新会话）"
      }
      Self::Session => {
        "新开会话的 Shell 与起始目录，会话内容的恢复与回滚记录\n\
         Shell 与目录已开会话保持不变；关掉恢复即停记录并清空目录"
      }
      Self::AgentHooks => {
        "在 Agent 工具里安装 hook，重启后提示恢复 Agent 会话\n\
         安装与卸载立即生效；开关需「应用」\n\
         hook 恢复用的是不带启动参数的基础命令，自定义启动参数可能不保留"
      }
    }
  }

  /// 在 [`Self::ALL`] 里的下标：元素 id 按它区分（滚动位置、测试锚点）。
  fn index(self) -> usize {
    self as usize
  }
}

/// 校验失败的结论（ADR-071）：出错字段所在的分类与可直接展示的文案。左右
/// 分栏下出错的字段可能不在当前页，分类让表单先切过去再报错。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsError {
  pub section: SettingsSection,
  pub message: String,
}

impl SettingsError {
  // 三个具名构造器：函数项是 Copy，同一页的多个字段可以反复传给 map_err。
  fn basic(message: String) -> Self {
    Self {
      section: SettingsSection::Basic,
      message,
    }
  }

  fn terminal(message: String) -> Self {
    Self {
      section: SettingsSection::Terminal,
      message,
    }
  }

  fn session(message: String) -> Self {
    Self {
      section: SettingsSection::Session,
      message,
    }
  }
}

pub struct SettingsForm {
  /// 终端字号
  size: Entity<TextInput>,
  /// 界面字号（rem 根）
  ui_size: Entity<TextInput>,
  /// 滚动历史上限（行数，ADR-035）
  history: Entity<TextInput>,
  /// 最小对比度（UX-18–24）：1 = 关闭，范围 1.0–21.0
  minimum_contrast: Entity<TextInput>,
  /// 连字开关（ADR-059）：默认开 = 保持默认渲染行为
  ligatures: bool,
  /// 手输 OpenType 字体特性（ADR-059，「tag value」对，逗号分隔）
  features: Entity<TextInput>,
  /// 本地 Shell 候选（系统注册表，打开表单时取一次）
  shells: Vec<String>,
  /// 选中的 Shell：系统默认 / 候选 / 自定义
  shell_choice: RegistryChoice,
  /// 自定义 Shell 路径输入（仅「自定义」项选中时显示）
  custom_shell: Entity<TextInput>,
  /// 已安装编辑器的档位 id（探测结果，打开表单时取一次）
  editors: Vec<String>,
  /// 选中的编辑器档位：系统默认 / 档位 / 自定义
  editor_choice: RegistryChoice,
  /// 自定义编辑器路径输入（仅「自定义」项选中时显示）
  custom_editor: Entity<TextInput>,
  /// 默认工作目录（空 = home）：新会话的回落值，焦点格有目录时被继承优先（ADR-054）
  workdir: Entity<TextInput>,
  /// 关闭后恢复会话内容（ADR-039）：新开的本地格是否读写回滚文件。
  restore_scrollback: bool,
  /// 重启后提示恢复 Agent 会话（ADR-069）：记录前台 agent 的恢复命令。
  restore_agent_sessions: bool,
  /// PowerShell cwd 集成（ADR-070）：新开的 PowerShell 会话注入 OSC 7。
  powershell_cwd_integration: bool,
  /// 编排追踪通道（ADR-075 §7）：编排动作的进出与事件写应用日志，默认关。
  trace_log: bool,
  /// AI 页（Agent hooks 分类）的四个工具行（ADR-071）：打开设置时扫一次，安装/卸载后由
  /// 外壳重扫。存的是折算好的行——探测文件系统不进渲染帧。
  agent_hooks: Vec<HookRow>,
  /// macOS 上 ⌥ 键当 Alt（ADR-033）。默认关：保持系统原生特殊字符输入。
  option_as_alt: bool,
  /// 可选的等宽字体：打开表单时取一次（系统字体列表不会在运行中变化）
  candidates: Vec<String>,
  /// 可选的界面字体：全部系统字体，第一项是系统默认
  ui_candidates: Vec<String>,
  /// 校验或保存失败的原因：显示在表单底部，不弹窗
  error: Option<String>,
  /// 打开时或上次成功应用后的值：决定「应用」是否高亮
  baseline: SettingsValues,
  /// 四个下拉的选中项与锚点
  terminal: DropdownState,
  interface: DropdownState,
  shell: DropdownState,
  editor: DropdownState,
  /// 留白底色（UX-25–31）：三选一的下拉，同机制复用
  padding: DropdownState,
  /// 终端核心：图标单选（ADR-060），点击即改表单值，生效仍由「应用」触发
  terminal_backend: BackendKind,
  /// 展开着的下拉：单值即互斥（同一时间最多一个）
  open: Option<DropdownField>,
  /// 展开下拉里的键盘高亮下标：打开时落在当前选中项上，Up/Down 移动，
  /// Enter 拾取；收起即失效（重新展开重置回选中项）
  highlight: Option<usize>,
  /// 展开下拉的滚动控制：打开周期内第一帧布局后把选中项滚到浮层中部
  dropdown_scroll: gpui::ScrollHandle,
  /// 展开下拉的滚动条拖拽状态（与上面的 ScrollHandle 配对）
  dropdown_scrollbar: Scrollbar,
  /// 本打开周期是否已做过「选中项居中」定位：项 bounds 布局后才有，
  /// 只能下一帧做，标记防止每帧重复定位
  scroll_centered: bool,
  /// 拖选中：某行的按下已发生、松开尚未发生。期间指针位置驱动高亮，
  /// 拖出列表上/下边缘时逐帧自动滚动（高亮项保持居中），松开拾取高亮项
  dropdown_dragging: bool,
  /// 拖选期间最近一次指针位置（窗口坐标）：自动滚动泵在指针静止时也要继续
  drag_pos: gpui::Point<gpui::Pixels>,
  /// 当前分类（ADR-071）：左栏的选中项，决定右栏画哪一页、焦点环含哪些输入框
  section: SettingsSection,
  /// 左栏导航的焦点（ADR-071）：导航自己持焦，持焦时 ↑/↓ 换分类；在焦点环首位
  nav_focus: FocusHandle,
  /// 非文本控件的焦点：复选框、下拉触发器、后端单选与页尾重置按钮。文本输入
  /// 的句柄由各自实体持有；这些控制没有实体，句柄随表单创建一次，Tab 环与
  /// Enter 裁决共用。
  interface_dropdown_focus: FocusHandle,
  terminal_dropdown_focus: FocusHandle,
  padding_dropdown_focus: FocusHandle,
  shell_dropdown_focus: FocusHandle,
  editor_dropdown_focus: FocusHandle,
  ligatures_focus: FocusHandle,
  option_as_alt_focus: FocusHandle,
  restore_scrollback_focus: FocusHandle,
  restore_agent_sessions_focus: FocusHandle,
  powershell_cwd_focus: FocusHandle,
  /// 基本页的排查日志开关（诊断并入基本，ADR-071 其六）
  trace_log_focus: FocusHandle,
  /// 基本页的目录入口（点路径打开诊断目录）
  diag_dir_focus: FocusHandle,
  alacritty_focus: FocusHandle,
  ghostty_focus: FocusHandle,
  reset_section_focus: FocusHandle,
  scrollback_dir_focus: FocusHandle,
  install_all_focus: FocusHandle,
  uninstall_all_focus: FocusHandle,
  /// 每个工具行最多两个动作（修复 + 卸载）：按行序 × 动作序预分配句柄。
  hook_action_focus: [FocusHandle; 8],
}

impl SettingsForm {
  /// 组装一张预填好的设置表单（ADR-026 同款：输入实体、占位文案与预填
  /// 全部自持），候选按 [`CandidateLists`] 传入、下标解析在这里完成。
  pub fn new(lists: CandidateLists, current: SettingsValues, cx: &mut Context<Self>) -> Self {
    let candidates = lists.terminal_fonts;
    let ui_candidates = lists.ui_fonts;
    // 当前字体没出现在候选里（被卸载）时选第一项：应用与否都由用户决定
    let font_index = candidates
      .iter()
      .position(|name| *name == current.font_family)
      .unwrap_or(0);
    // 界面字体：None = 系统默认，正好是候选表第一项
    let ui_font_index = current
      .ui_font_family
      .as_ref()
      .and_then(|family| ui_candidates.iter().position(|name| name == family))
      .unwrap_or(0);
    let shells = lists.shells;
    let (shell_choice, custom_shell_text) = resolve_shell_choice(&shells, current.local_shell.as_deref());
    let shell_index = shell_choice.index(shells.len());
    // 编辑器档位同构：未配置 = 系统默认；档位 id 在探测结果里 = 档位；
    // 自定义路径（或档位编辑器后来被卸载）落「自定义…」回填路径
    let editors = lists.editors;
    let (editor_choice, custom_editor_text) = resolve_editor_choice(&editors, current.text_editor.as_deref());
    let editor_index = editor_choice.index(editors.len());
    let input_font = font::terminal_font(&current.font_family);
    let make = |label: &'static str, placeholder: &str, cx: &mut Context<Self>| {
      cx.new(|cx| TextInput::new(cx, placeholder, false, input_font.clone()).with_accessible_label(label))
    };
    // 占位只写默认值作提示；当前值靠 set_text 预填回显
    let size = make("终端字号", &font::DEFAULT_FONT_SIZE.to_string(), cx);
    let ui_size = make("界面字号", &DEFAULT_UI_FONT_SIZE.to_string(), cx);
    let history = make("滚动历史行数", &DEFAULT_SCROLLING_HISTORY.to_string(), cx);
    let minimum_contrast = make("最小对比度", "1", cx);
    let features = make("字体特性", FONT_FEATURES_PLACEHOLDER, cx);
    let custom_shell = make("自定义 Shell 路径", CUSTOM_SHELL_PLACEHOLDER, cx);
    let custom_editor = make("自定义编辑器路径", CUSTOM_EDITOR_PLACEHOLDER, cx);
    let workdir = make("默认工作目录", "", cx);
    size.update(cx, |input, cx| input.set_text(&current.font_size.to_string(), cx));
    ui_size.update(cx, |input, cx| input.set_text(&current.ui_font_size.to_string(), cx));
    history.update(cx, |input, cx| {
      input.set_text(&current.scrolling_history.to_string(), cx)
    });
    minimum_contrast.update(cx, |input, cx| {
      input.set_text(&format_contrast(current.minimum_contrast), cx)
    });
    features.update(cx, |input, cx| input.set_text(&current.font_features, cx));
    custom_shell.update(cx, |input, cx| input.set_text(&custom_shell_text, cx));
    custom_editor.update(cx, |input, cx| input.set_text(&custom_editor_text, cx));
    workdir.update(cx, |input, cx| {
      input.set_text(current.local_workdir.as_deref().unwrap_or(""), cx)
    });
    // 文本输入自改只重画输入框；「应用」高亮看整张表单，表单跟着输入
    // 变化通知一次，动作区才能实时反映有没有改动
    for input in [
      &size,
      &ui_size,
      &history,
      &minimum_contrast,
      &features,
      &custom_shell,
      &custom_editor,
      &workdir,
    ] {
      cx.observe(input, |_, _, cx| cx.notify()).detach();
    }
    // 后端候选 = 全部后端；图标选择器直接持有值（值域即枚举，无需下标）
    let mut form = Self {
      size,
      ui_size,
      history,
      minimum_contrast,
      ligatures: current.font_ligatures,
      features,
      shells,
      shell_choice,
      custom_shell,
      editors,
      editor_choice,
      custom_editor,
      workdir,
      restore_scrollback: current.restore_scrollback,
      restore_agent_sessions: current.restore_agent_sessions,
      powershell_cwd_integration: current.powershell_cwd_integration,
      trace_log: current.trace_log,
      agent_hooks: scan_agent_hooks(),
      option_as_alt: current.option_as_alt,
      candidates,
      ui_candidates,
      error: None,
      baseline: current.clone(),
      terminal: DropdownState::new(font_index),
      interface: DropdownState::new(ui_font_index),
      shell: DropdownState::new(shell_index),
      editor: DropdownState::new(editor_index),
      padding: DropdownState::new(padding_color_index(current.padding_color)),
      terminal_backend: current.terminal_backend,
      open: None,
      highlight: None,
      dropdown_scroll: Default::default(),
      dropdown_scrollbar: Scrollbar::new(),
      scroll_centered: false,
      dropdown_dragging: false,
      drag_pos: Default::default(),
      section: SettingsSection::Basic,
      nav_focus: cx.focus_handle(),
      interface_dropdown_focus: cx.focus_handle(),
      terminal_dropdown_focus: cx.focus_handle(),
      padding_dropdown_focus: cx.focus_handle(),
      shell_dropdown_focus: cx.focus_handle(),
      editor_dropdown_focus: cx.focus_handle(),
      ligatures_focus: cx.focus_handle(),
      option_as_alt_focus: cx.focus_handle(),
      restore_scrollback_focus: cx.focus_handle(),
      restore_agent_sessions_focus: cx.focus_handle(),
      powershell_cwd_focus: cx.focus_handle(),
      trace_log_focus: cx.focus_handle(),
      diag_dir_focus: cx.focus_handle(),
      alacritty_focus: cx.focus_handle(),
      ghostty_focus: cx.focus_handle(),
      reset_section_focus: cx.focus_handle(),
      scrollback_dir_focus: cx.focus_handle(),
      install_all_focus: cx.focus_handle(),
      uninstall_all_focus: cx.focus_handle(),
      hook_action_focus: std::array::from_fn(|_| cx.focus_handle()),
    };
    // 预填后的实际值（字体回退等）才是「没改动」的基线：打开就高亮
    // 「应用」会让用户以为有未保存的改动
    form.baseline = form.edited_settings(cx).unwrap_or_else(|_| form.baseline.clone());
    form
  }

  /// 校验并取走表单的全部编辑值；失败返回带分类的错误（展示由
  /// [`SettingsForm::fail`] 写到表单底部并切到出错的那一页，不弹窗）。校验
  /// 按左栏顺序停在第一处：基本 → 终端 → 会话；AI 只有开关与动作，无需校验。
  pub fn edited_settings(&self, cx: &App) -> Result<SettingsValues, SettingsError> {
    // 基本页：界面字体候选取自全部系统字体，家族只从列表里选，无需再校验
    let Some(ui_font_family) = self.ui_candidates.get(self.interface.selected).cloned() else {
      return Err(SettingsError::basic("没有可选的系统字体".into()));
    };
    // 候选表第一项是系统默认哨兵：值里落成 None，哨兵不参与值传递
    let ui_font_family = (self.interface.selected != 0).then_some(ui_font_family);
    let ui_font_size = validate_ui_font_size(self.ui_size.read(cx).text()).map_err(SettingsError::basic)?;
    // 编辑器同构：系统默认/自定义 = 空串（自定义走输入框），档位 = id；
    // 校验里档位 id 直接过、自定义路径按 local_shell 同规则把关
    let editor_text = if self.editor_custom() {
      self.custom_editor.read(cx).text().to_owned()
    } else {
      self.editor_value().unwrap_or_default()
    };
    let text_editor = validate_text_editor(&editor_text).map_err(SettingsError::basic)?;
    // 终端页：等宽家族只能从候选列表里选，列表取自已安装字体，无需再校验
    let Some(font_family) = self.candidates.get(self.terminal.selected).cloned() else {
      return Err(SettingsError::terminal("没有可选的等宽字体".into()));
    };
    let font_size = validate_font_size(self.size.read(cx).text()).map_err(SettingsError::terminal)?;
    // 手输字体特性（ADR-059）：严格校验，calt 由连字开关独占
    let font_features = self.features.read(cx).text().to_owned();
    validate_font_features(&font_features).map_err(SettingsError::terminal)?;
    let scrolling_history =
      validate_scrolling_history(self.history.read(cx).text()).map_err(SettingsError::terminal)?;
    // 最小对比度（UX-18–24）与留白底色（UX-25–31）：数字范围校验与三选一
    let minimum_contrast =
      validate_minimum_contrast(self.minimum_contrast.read(cx).text()).map_err(SettingsError::terminal)?;
    let padding_color = padding_color_choice(self.padding.selected);
    // 会话页：「系统默认」= 空路径；自定义走输入框。两条路都经同一校验，
    // 候选路径在枚举时已过滤，这里再验一次防表单打开期间被删改。
    let shell_text = if self.shell_custom() {
      self.custom_shell.read(cx).text().to_owned()
    } else {
      self.shell_value().unwrap_or_default()
    };
    let local_shell = validate_local_shell(&shell_text).map_err(SettingsError::session)?;
    let local_workdir = validate_local_workdir(self.workdir.read(cx).text()).map_err(SettingsError::session)?;
    Ok(SettingsValues {
      font_family,
      font_size,
      font_ligatures: self.ligatures,
      font_features,
      ui_font_family,
      ui_font_size,
      scrolling_history,
      local_shell,
      local_workdir,
      option_as_alt: self.option_as_alt,
      terminal_backend: self.terminal_backend,
      text_editor,
      restore_scrollback: self.restore_scrollback,
      restore_agent_sessions: self.restore_agent_sessions,
      powershell_cwd_integration: self.powershell_cwd_integration,
      trace_log: self.trace_log,
      minimum_contrast,
      padding_color,
    })
  }

  /// 当前编辑值是否与打开时或上次成功应用后的值不同；「应用」只在这时
  /// 高亮。校验失败也按有改动处理：用户正停在错误上，保持高亮便于重试。
  pub fn is_dirty(&self, cx: &App) -> bool {
    match self.edited_settings(cx) {
      Ok(values) => values != self.baseline,
      Err(_) => true,
    }
  }

  /// 应用成功：把基线推进到刚应用的这一份，按钮随之失去高亮。
  pub fn mark_applied(&mut self, applied: SettingsValues, cx: &mut Context<Self>) {
    self.baseline = applied;
    self.error = None;
    cx.notify();
  }

  /// 校验失败（带分类，ADR-071）：切到出错字段所在的分类，原因写到表单底部，
  /// 不弹窗。返回分类是否变了——变了就意味着上一页持焦的输入框已不在树上，
  /// 调用方要把焦点挪回作用域根。
  pub fn fail(&mut self, error: SettingsError, cx: &mut Context<Self>) -> bool {
    let switched = self.section != error.section;
    self.section = error.section;
    self.collapse_dropdown();
    self.error = Some(error.message);
    cx.notify();
    switched
  }

  /// 与字段无关的失败（落盘、打开目录、hooks 门控）：原因写到表单底部，不弹窗。
  /// 停在当前分类——错误不指向某一页的字段，没有该跳去的页。
  pub fn fail_global(&mut self, message: String, cx: &mut Context<Self>) {
    self.error = Some(message);
    cx.notify();
  }

  /// 切换连字（ADR-059）；生效仍由「应用」触发。
  pub fn toggle_ligatures(&mut self, cx: &mut Context<Self>) {
    self.ligatures = !self.ligatures;
    cx.notify();
  }

  /// 选终端核心（图标单选，ADR-060）；生效仍由「应用」触发。
  pub fn pick_backend(&mut self, backend: BackendKind, cx: &mut Context<Self>) {
    self.terminal_backend = backend;
    cx.notify();
  }

  /// 切换「关闭后恢复会话内容」（ADR-039）；生效仍由「应用」触发。
  pub fn toggle_restore_scrollback(&mut self, cx: &mut Context<Self>) {
    self.restore_scrollback = !self.restore_scrollback;
    cx.notify();
  }

  /// 切换「重启后恢复 Agent 会话」（ADR-069）；生效仍由「应用」触发。
  pub fn toggle_restore_agent_sessions(&mut self, cx: &mut Context<Self>) {
    self.restore_agent_sessions = !self.restore_agent_sessions;
    cx.notify();
  }

  /// 安装/卸载后刷新工具行；不改表单里的设置值。
  pub fn refresh_agent_hook_status(&mut self, cx: &mut Context<Self>) {
    self.agent_hooks = scan_agent_hooks();
    cx.notify();
  }

  /// 切换 PowerShell cwd 集成（ADR-070）；只影响新会话，生效仍由「应用」
  /// 触发。仅 Windows 渲染入口，其他平台没有可观察行为。
  #[cfg(windows)]
  pub fn toggle_powershell_cwd_integration(&mut self, cx: &mut Context<Self>) {
    self.powershell_cwd_integration = !self.powershell_cwd_integration;
    cx.notify();
  }

  /// 切换编排追踪通道（ADR-075 §7）；生效仍由「应用」触发。
  pub fn toggle_trace_log(&mut self, cx: &mut Context<Self>) {
    self.trace_log = !self.trace_log;
    cx.notify();
  }

  /// 切换 ⌥ 键当 Alt 的选择；生效仍由「应用」触发。
  /// 仅 macOS 渲染该开关（ADR-033），其余平台无调用方。
  #[cfg(target_os = "macos")]
  pub fn toggle_option_as_alt(&mut self, cx: &mut Context<Self>) {
    self.option_as_alt = !self.option_as_alt;
    cx.notify();
  }

  /// 当前分类：左栏的选中项，右栏画它那一页。
  pub fn section(&self) -> SettingsSection {
    self.section
  }

  /// 左栏导航的焦点句柄：渲染层挂在导航上，[`Self::focus_ring`] 把它放进环。
  pub fn nav_focus(&self) -> FocusHandle {
    self.nav_focus.clone()
  }

  /// 切到某一分类（ADR-071）。展开的下拉属于切走的那一页——浮层锚在它的
  /// 选择框上，不收就会画在陈旧位置，方向键与回车也还被下拉分支接走。
  pub fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
    self.section = section;
    self.collapse_dropdown();
    cx.notify();
  }

  /// 左栏持焦时的 ↑/↓：沿行序循环换分类。
  pub fn move_section(&mut self, step: isize, cx: &mut Context<Self>) {
    let count = SettingsSection::ALL.len() as isize;
    let next = (self.section.index() as isize + step).rem_euclid(count) as usize;
    self.select_section(SettingsSection::ALL[next], cx);
  }

  /// 表单的焦点环（ADR-043/071/072）：左栏导航在环首，其后是当前分类的
  /// 可交互控件，按视觉顺序排——复选框、下拉触发器与后端单选也在环里，
  /// 不再只有文本输入。其他分类的控件不在树上，不进环；自定义 Shell/编辑器
  /// 路径只在选中「自定义…」时在场。
  pub fn focus_ring(&self, cx: &App) -> Vec<FocusHandle> {
    let mut ring = vec![self.nav_focus.clone()];
    match self.section {
      // 基本页：界面字体下拉与字号、文本编辑器（自定义路径按需），其后是
      // 诊断的排查日志开关与目录入口（ADR-071 其六：诊断并入本页）
      SettingsSection::Basic => {
        ring.push(self.interface_dropdown_focus.clone());
        ring.push(self.ui_size.read(cx).focus_handle());
        ring.push(self.editor_dropdown_focus.clone());
        if self.editor_custom() {
          ring.push(self.custom_editor.read(cx).focus_handle());
        }
        ring.push(self.trace_log_focus.clone());
        ring.push(self.diag_dir_focus.clone());
      }
      // 终端页：终端字体与字号、连字开关、字体特性，其后是终端核心、
      // 滚动历史、对比度、留白底色与 ⌥ 开关（ADR-071 其五：字体并入；
      // 其六：界面字体挪去基本）
      SettingsSection::Terminal => {
        ring.push(self.terminal_dropdown_focus.clone());
        ring.push(self.size.read(cx).focus_handle());
        ring.push(self.ligatures_focus.clone());
        ring.push(self.features.read(cx).focus_handle());
        ring.push(self.alacritty_focus.clone());
        ring.push(self.ghostty_focus.clone());
        ring.push(self.history.read(cx).focus_handle());
        ring.push(self.minimum_contrast.read(cx).focus_handle());
        ring.push(self.padding_dropdown_focus.clone());
        #[cfg(target_os = "macos")]
        ring.push(self.option_as_alt_focus.clone());
      }
      // 会话页：Shell、自定义路径、工作目录、PowerShell 同步，其后是恢复
      // 开关与目录入口（ADR-071 其五：会话记录并入）
      SettingsSection::Session => {
        ring.push(self.shell_dropdown_focus.clone());
        if self.shell_custom() {
          ring.push(self.custom_shell.read(cx).focus_handle());
        }
        ring.push(self.workdir.read(cx).focus_handle());
        #[cfg(windows)]
        ring.push(self.powershell_cwd_focus.clone());
        ring.push(self.restore_scrollback_focus.clone());
        ring.push(self.scrollback_dir_focus.clone());
      }
      // AI 页：恢复总开关；行内安装/卸载动作仍走鼠标（动态行数，
      // 后续接入统一的控件焦点注册）
      SettingsSection::AgentHooks => {
        ring.push(self.restore_agent_sessions_focus.clone());
        ring.push(self.install_all_focus.clone());
        ring.push(self.uninstall_all_focus.clone());
        for (row_index, row) in self.agent_hooks.iter().enumerate() {
          for action_index in 0..row.actions.len() {
            ring.push(self.hook_action_focus[row_index * 2 + action_index].clone());
          }
        }
      }
    }
    ring.push(self.reset_section_focus.clone());
    ring
  }

  /// 当前持有焦点的非文本控件：模态的 Enter 要按控件语义分派——下拉触发
  /// 器展开、复选框切换、后端单选落值、重置按钮只重置本页；焦点在别处时
  /// Enter 仍是应用表单。
  pub fn focused_control(&self, window: &Window) -> Option<SettingsControl> {
    for (handle, control) in [
      (
        &self.interface_dropdown_focus,
        SettingsControl::Dropdown(DropdownField::Interface),
      ),
      (
        &self.terminal_dropdown_focus,
        SettingsControl::Dropdown(DropdownField::Terminal),
      ),
      (
        &self.padding_dropdown_focus,
        SettingsControl::Dropdown(DropdownField::Padding),
      ),
      (
        &self.shell_dropdown_focus,
        SettingsControl::Dropdown(DropdownField::Shell),
      ),
      (
        &self.editor_dropdown_focus,
        SettingsControl::Dropdown(DropdownField::Editor),
      ),
      (&self.ligatures_focus, SettingsControl::Ligatures),
      (&self.option_as_alt_focus, SettingsControl::OptionAsAlt),
      (&self.restore_scrollback_focus, SettingsControl::RestoreScrollback),
      (
        &self.restore_agent_sessions_focus,
        SettingsControl::RestoreAgentSessions,
      ),
      (&self.powershell_cwd_focus, SettingsControl::PowershellCwd),
      (&self.trace_log_focus, SettingsControl::TraceLog),
      (&self.diag_dir_focus, SettingsControl::DiagnosticsDir),
      (&self.alacritty_focus, SettingsControl::Backend(BackendKind::Alacritty)),
      (&self.ghostty_focus, SettingsControl::Backend(BackendKind::Ghostty)),
      (&self.reset_section_focus, SettingsControl::ResetSection),
      (&self.scrollback_dir_focus, SettingsControl::ScrollbackDir),
      (&self.install_all_focus, SettingsControl::InstallAllHooks),
      (&self.uninstall_all_focus, SettingsControl::UninstallAllHooks),
    ] {
      if handle.is_focused(window) {
        return Some(control);
      }
    }
    None
  }

  /// 当前持有焦点的 Agent hooks 行内动作：Enter 走与点击相同的逐工具动作。
  pub fn focused_hook_action(&self, window: &Window) -> Option<(AgentHookTool, HookAction)> {
    for (row_index, row) in self.agent_hooks.iter().enumerate() {
      for (action_index, action) in row.actions.iter().enumerate() {
        if self.hook_action_focus[row_index * 2 + action_index].is_focused(window) {
          return Some((row.tool, *action));
        }
      }
    }
    None
  }

  /// 展开一个下拉：同一时间最多展开一个，展开了就收起其他；再点自己收起。
  /// 展开时键盘高亮落在当前选中项上：不开高亮直接 Enter 应该是「维持现状」
  /// 而不是应用整个表单。
  pub fn toggle_dropdown(&mut self, field: DropdownField, cx: &mut Context<Self>) {
    self.open = if self.open == Some(field) { None } else { Some(field) };
    self.highlight = self.open.map(|field| self.selected_of(field));
    self.scroll_centered = false;
    if self.open.is_none() {
      self.dropdown_scrollbar.cancel_drag();
    }
    cx.notify();
  }

  fn selected_of(&self, field: DropdownField) -> usize {
    match field {
      DropdownField::Terminal => self.terminal.selected,
      DropdownField::Interface => self.interface.selected,
      DropdownField::Shell => self.shell.selected,
      DropdownField::Editor => self.editor.selected,
      DropdownField::Padding => self.padding.selected,
    }
  }

  /// 展开下拉的候选（与 floaters 的装配同一口径，含空候选守卫）；
  /// 没有展开的下拉时返回 None。
  fn open_candidates(&self) -> Option<Vec<String>> {
    match self.open? {
      DropdownField::Terminal if !self.candidates.is_empty() => Some(self.candidates.clone()),
      DropdownField::Interface if self.ui_candidates.len() > 1 => Some(self.ui_candidates.clone()),
      DropdownField::Shell => Some(self.shell_labels()),
      DropdownField::Editor => Some(self.editor_labels()),
      DropdownField::Padding => Some(PADDING_COLOR_LABELS.iter().map(|label| (*label).to_owned()).collect()),
      // 空候选（没有等宽字体/系统字体）时没有浮层可展，也无键可裁
      _ => None,
    }
  }

  /// 展开的下拉里移动键盘高亮：循环，空候选不动。
  pub fn move_dropdown_highlight(&mut self, step: isize, cx: &mut Context<Self>) {
    let Some(candidates) = self.open_candidates() else {
      return;
    };
    if candidates.is_empty() {
      return;
    }
    let field = self.open.expect("open_candidates 已确认有展开的下拉");
    let current = self.highlight.unwrap_or_else(|| self.selected_of(field));
    let next = (current as isize + step).rem_euclid(candidates.len() as isize) as usize;
    self.highlight = Some(next);
    // 高亮项滚进视口（最小滚动量）：长列表里键盘移动不能走出可视区
    self.dropdown_scroll.scroll_to_item(next);
    cx.notify();
  }

  /// 拾取展开下拉里的键盘高亮项（无高亮时取当前选中项）：记录选择并收起。
  pub fn pick_highlighted(&mut self, cx: &mut Context<Self>) {
    let Some(field) = self.open else {
      return;
    };
    let index = self.highlight.unwrap_or_else(|| self.selected_of(field));
    self.pick(field, index, cx);
  }

  /// 在展开的下拉里选中一项：记录选择并收起；生效仍由「应用」触发。
  pub fn pick(&mut self, field: DropdownField, index: usize, cx: &mut Context<Self>) {
    match field {
      DropdownField::Terminal => self.terminal.selected = index,
      DropdownField::Interface => self.interface.selected = index,
      DropdownField::Shell => {
        self.shell.selected = index;
        self.shell_choice = RegistryChoice::from_index(index, self.shells.len());
      }
      DropdownField::Editor => {
        self.editor.selected = index;
        self.editor_choice = RegistryChoice::from_index(index, self.editors.len());
      }
      DropdownField::Padding => self.padding.selected = index,
    }
    self.close_dropdowns(cx);
  }

  /// 收起所有下拉。
  pub fn close_dropdowns(&mut self, cx: &mut Context<Self>) {
    self.collapse_dropdown();
    cx.notify();
  }

  /// 收起下拉的状态复位（不带通知）：收起与切分类共用，展开的下拉永远属于
  /// 当前分类。
  fn collapse_dropdown(&mut self) {
    self.open = None;
    self.dropdown_dragging = false;
    self.dropdown_scrollbar.cancel_drag();
  }

  /// 是否有下拉展开着：Esc 要先收下拉再关表单。
  pub fn dropdown_open(&self) -> bool {
    self.open.is_some()
  }

  /// 某个下拉是否展开（渲染收起态样式用）。
  pub fn is_open(&self, field: DropdownField) -> bool {
    self.open == Some(field)
  }

  /// 当前选中的是「自定义…」项（候选表之后的末位）。
  pub fn shell_custom(&self) -> bool {
    self.shell_choice == RegistryChoice::Custom
  }

  /// Shell 下拉的显示项：「系统默认」+ 注册表候选 + 「自定义…」。
  pub fn shell_labels(&self) -> Vec<String> {
    let mut labels = Vec::with_capacity(self.shells.len() + 2);
    labels.push("系统默认（$SHELL）".to_owned());
    labels.extend(self.shells.iter().cloned());
    labels.push("自定义…".to_owned());
    labels
  }

  /// 选中项在 `shell_labels` 里的文字。
  pub fn shell_label(&self) -> String {
    self
      .shell_labels()
      .get(self.shell.selected)
      .cloned()
      .unwrap_or_else(|| "系统默认（$SHELL）".to_owned())
  }

  /// 选中项对应的 Shell 路径：系统默认与自定义 = None（自定义走输入框）。
  pub fn shell_value(&self) -> Option<String> {
    match self.shell_choice {
      RegistryChoice::Candidate(index) => self.shells.get(index).cloned(),
      RegistryChoice::Default | RegistryChoice::Custom => None,
    }
  }

  /// 当前选中的编辑器是「自定义…」项。
  pub fn editor_custom(&self) -> bool {
    self.editor_choice == RegistryChoice::Custom
  }

  /// 编辑器下拉的显示项：「系统默认」+ 探测到的编辑器名 + 「自定义…」。
  pub fn editor_labels(&self) -> Vec<String> {
    let mut labels = Vec::with_capacity(self.editors.len() + 2);
    labels.push("系统默认".to_owned());
    labels.extend(
      self
        .editors
        .iter()
        .filter_map(|id| zhimaterm_local::editors::EditorKind::from_id(id).map(|kind| kind.label().to_owned())),
    );
    labels.push("自定义…".to_owned());
    labels
  }

  /// 选中项在 `editor_labels` 里的文字。
  pub fn editor_label(&self) -> String {
    self
      .editor_labels()
      .get(self.editor.selected)
      .cloned()
      .unwrap_or_else(|| "系统默认".to_owned())
  }

  /// 选中项对应的编辑器档位 id：系统默认与自定义 = None（自定义走输入框）。
  pub fn editor_value(&self) -> Option<String> {
    match self.editor_choice {
      RegistryChoice::Candidate(index) => self.editors.get(index).cloned(),
      RegistryChoice::Default | RegistryChoice::Custom => None,
    }
  }

  /// 把当前分类恢复成默认值（ADR-071）。只改选择不应用：应用永远走「应用」
  /// 这个明确动作，避免误点直接改掉全部界面。只动本页字段——分栏后其他页的
  /// 设置当场看不见，一次点击不该悄悄改到它们。
  pub fn reset_section(&mut self, cx: &mut Context<Self>) {
    // 重置可能让「自定义…」的路径行消失，展开的下拉随之收起
    self.collapse_dropdown();
    let set_text = |input: &Entity<TextInput>, text: &str, cx: &mut Context<Self>| {
      input.update(cx, |input, cx| input.set_text(text, cx));
    };
    match self.section {
      SettingsSection::Basic => {
        // 界面字体列表第一项固定是系统默认（哨兵位）
        self.interface.selected = 0;
        set_text(&self.ui_size, &DEFAULT_UI_FONT_SIZE.to_string(), cx);
        self.editor.selected = 0;
        self.editor_choice = RegistryChoice::Default;
        set_text(&self.custom_editor, "", cx);
        self.trace_log = false;
      }
      SettingsSection::Terminal => {
        // 终端字体自动挑选就是候选列表的第一项（见 font::resolve_font_family）
        self.terminal.selected = 0;
        self.ligatures = true;
        set_text(&self.features, "", cx);
        set_text(&self.size, &font::DEFAULT_FONT_SIZE.to_string(), cx);
        self.terminal_backend = BackendKind::default();
        self.option_as_alt = false;
        set_text(&self.history, &DEFAULT_SCROLLING_HISTORY.to_string(), cx);
        set_text(&self.minimum_contrast, "1", cx);
        self.padding.selected = padding_color_index(PaddingColorMode::Extend);
      }
      SettingsSection::Session => {
        self.shell.selected = 0;
        self.shell_choice = RegistryChoice::Default;
        set_text(&self.custom_shell, "", cx);
        set_text(&self.workdir, "", cx);
        self.powershell_cwd_integration = true;
        self.restore_scrollback = false;
      }
      SettingsSection::AgentHooks => {
        self.restore_agent_sessions = true;
      }
    }
    self.error = None;
    cx.notify();
  }
}

/// 最小对比度的预填文本：整数值不带小数点（1.0 显示成 1），小数保留。
fn format_contrast(value: f32) -> String {
  if value.fract() == 0. {
    format!("{}", value as i32)
  } else {
    format!("{value}")
  }
}

/// 留白底色的三个候选项（UX-25–31，与 Ghostty 的 padding-color 值一一
/// 对应）：下标即 [`padding_color_choice`] 的输入。
const PADDING_COLOR_LABELS: [&str; 3] = ["终端底色（不延伸）", "延伸边缘格底色", "始终延伸（无启发式）"];

/// 模式 → 候选下标：找不到（理论不可达）回落默认 extend 的下标。
fn padding_color_index(mode: PaddingColorMode) -> usize {
  match mode {
    PaddingColorMode::Background => 0,
    PaddingColorMode::Extend => 1,
    PaddingColorMode::ExtendAlways => 2,
  }
}

/// 候选下标 → 模式。
fn padding_color_choice(index: usize) -> PaddingColorMode {
  match index {
    0 => PaddingColorMode::Background,
    1 => PaddingColorMode::Extend,
    _ => PaddingColorMode::ExtendAlways,
  }
}

/// 选中项在 `PADDING_COLOR_LABELS` 里的文字；越界回落默认项。
fn padding_color_label(index: usize) -> String {
  PADDING_COLOR_LABELS
    .get(index)
    .map(|label| (*label).to_owned())
    .unwrap_or_else(|| PADDING_COLOR_LABELS[1].to_owned())
}

/// 配置的 Shell 落到哪一项：未配置 = 系统默认；命中候选 = 候选下标；
/// 保存的路径不在系统候选里（手改或跨机器搬运）落到「自定义…」并回填路径。
fn resolve_shell_choice(shells: &[String], configured: Option<&str>) -> (RegistryChoice, String) {
  match configured {
    None => (RegistryChoice::Default, String::new()),
    Some(path) => match shells.iter().position(|candidate| candidate == path) {
      Some(index) => (RegistryChoice::Candidate(index), String::new()),
      None => (RegistryChoice::Custom, path.to_owned()),
    },
  }
}

/// 配置的编辑器档位落到哪一项：与 Shell 同构——未配置 = 系统默认；档位 id
/// 在探测结果里 = 档位；其余（自定义路径，或档位编辑器被卸载后 id 不再
/// 探测得到）落「自定义…」回填原值。
fn resolve_editor_choice(editors: &[String], configured: Option<&str>) -> (RegistryChoice, String) {
  match configured {
    None => (RegistryChoice::Default, String::new()),
    Some(value) => match editors.iter().position(|candidate| candidate == value) {
      Some(index) => (RegistryChoice::Candidate(index), String::new()),
      None => (RegistryChoice::Custom, value.to_owned()),
    },
  }
}

/// 页面标题：分类名，其后的说明按钮承载这一类的生效时机（ADR-071 修订）。
/// 比左栏的行大一号——它是右栏这一页的题名。
fn page_header(tokens: &zhimaterm_ui::theme::UiTokens, section: SettingsSection) -> gpui::Div {
  let title = section.title();
  div()
    .flex()
    .items_center()
    .gap(px(6.))
    .child(card::title(tokens, title))
    .child(panel::info_hint(
      tokens,
      "settings-page",
      format!("「{title}」的说明"),
      section.info(),
    ))
}

/// 标签行：名字 + 其后的说明按钮（ADR-071 修订：静态说明不再铺在界面上）。
/// `owner` 是被说明的那一项，说明按钮的 id 由它派生；没有说明的项只画名字。
fn label_row(
  tokens: &zhimaterm_ui::theme::UiTokens,
  owner: &'static str,
  title: &str,
  hint: Option<&str>,
) -> gpui::Div {
  div()
    .flex()
    .items_center()
    .gap(px(4.))
    .child(card::label(tokens, title))
    .children(hint.map(|text| panel::info_hint(tokens, owner, format!("「{title}」的说明"), text)))
}

/// 一列「标签 + 控件」，用于等宽两列行。标签在控件上方，两列顶对齐；
/// `hint` 是标签的说明，收在标签后的说明按钮里。
fn field_column(
  tokens: &zhimaterm_ui::theme::UiTokens,
  owner: &'static str,
  title: &str,
  hint: Option<&str>,
  control: impl gpui::IntoElement,
) -> gpui::Div {
  div()
    .flex()
    .flex_col()
    .gap(px(3.))
    .child(label_row(tokens, owner, title, hint))
    .child(control)
}

/// AI 页（Agent hooks 分类）上一个工具的行（ADR-071）：安装状态到标签、色调与动作的
/// 折算只在 [`hook_rows`] 一处，渲染照着画。
#[derive(Clone, Debug, PartialEq, Eq)]
struct HookRow {
  tool: AgentHookTool,
  /// 状态色调：已装计数与状态说明的轻重都跟它走
  tone: StatusTone,
  /// 配置文件路径（home 前缀缩写成 `~`）；定位失败时为空，不显示
  path: String,
  /// 状态说明：部分安装缺哪些事件、配置冲突的原因
  detail: Option<String>,
  /// 装之前要知道的事（Codex 装完还要信任一次）：收进整行 tooltip，
  /// 悬停才可见；装好之后不再显示
  caveat: Option<&'static str>,
  /// 本机没检测到这个工具（配置目录与命令都没找到）：路径标危险色，
  /// 仍可显式安装
  detected: bool,
  /// 这一状态下有意义的动作
  actions: &'static [HookAction],
}

/// 工具行上的动作。安装与修复是同一个外壳动作，只在没装与装坏两种状态下
/// 换个说法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookAction {
  Install,
  Repair,
  Uninstall,
}

/// 打开设置与安装/卸载之后各扫一次：状态与检测都要探文件系统，不放进渲染帧。
fn scan_agent_hooks() -> Vec<HookRow> {
  hook_rows(
    &zhimaterm_session::agent_hook_install::status_all(),
    &zhimaterm_session::agent_hook_install::detected_tools(),
    zhimaterm_base::config_paths::home_dir().as_deref(),
  )
}

/// 安装状态与检测结果折算成页面上的行。`home` 用来把路径前缀缩写成 `~`。
fn hook_rows(
  statuses: &[HookIntegrationStatus],
  detected: &[AgentHookTool],
  home: Option<&std::path::Path>,
) -> Vec<HookRow> {
  statuses
    .iter()
    .map(|status| {
      // 行内不放状态标签：右侧按钮（安装/修复+卸载/卸载）与状态说明行已经
      // 表达状态，标签是第三份重复
      let (tone, detail, actions): (StatusTone, Option<String>, &'static [HookAction]) = match &status.state {
        HookInstallState::NotInstalled => (StatusTone::Neutral, None, &[HookAction::Install]),
        HookInstallState::Installed => (StatusTone::Success, None, &[HookAction::Uninstall]),
        HookInstallState::Partial { missing } => (
          StatusTone::Warn,
          Some(format!("缺少 hook 事件：{}", missing.join(", "))),
          &[HookAction::Repair, HookAction::Uninstall],
        ),
        HookInstallState::Conflict(error) => (
          StatusTone::Danger,
          Some(error.clone()),
          &[HookAction::Repair, HookAction::Uninstall],
        ),
      };
      HookRow {
        tool: status.tool,
        tone,
        path: crate::views::terminal_view::sidebar_cwd(&status.path, home),
        detail,
        // 信任是一次性的装后动作：装好之前一直提醒，装好之后交给安装回执
        caveat: (status.tool == AgentHookTool::Codex && tone != StatusTone::Success)
          .then_some("安装后还需在 Codex 的 /hooks 里信任"),
        detected: detected.contains(&status.tool),
        actions,
      }
    })
    .collect()
}

/// 一个工具的行：名称与行尾动作同一行，其下是配置文件路径与状态说明。
/// 安装状态不设标签——右侧按钮（安装/修复+卸载/卸载）与说明行已表达状态；
/// 未检测到该工具时配置路径标危险色代替文字提示，装前提醒（Codex 信任）
/// 收进整行 tooltip。行本身不带边框与底色——四个工具共用外面那张卡
/// （见 [`SettingsModal::agent_hooks_fields`]），行间用卡片内分隔线；安装会
/// 改工具自己的配置，卸载只删本应用写入的 handler。
fn hook_row(
  tokens: &zhimaterm_ui::theme::UiTokens,
  index: usize,
  row: &HookRow,
  focuses: &[FocusHandle],
  actions: &ModalActions,
) -> gpui::Stateful<gpui::Div> {
  let head = div()
    .flex()
    .items_center()
    .gap(px(8.))
    .child(
      div()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(tokens.fg_value))
        .child(row.tool.label()),
    )
    .child(div().flex_1())
    .children(row.actions.iter().enumerate().map(|(action_index, action)| {
      let (id, label, color, danger) = match action {
        HookAction::Install => ("agent-hook-install", "安装", tokens.accent, false),
        HookAction::Repair => ("agent-hook-repair", "修复", tokens.accent, false),
        HookAction::Uninstall => ("agent-hook-uninstall", "卸载", tokens.fg_muted, true),
      };
      let run = match action {
        HookAction::Install | HookAction::Repair => actions.install_agent_hook.clone(),
        HookAction::Uninstall => actions.uninstall_agent_hook.clone(),
      };
      let tool = row.tool;
      panel::row_action(tokens, (id, index), label, color, danger, move |_, window, cx| {
        run(tool, window, cx)
      })
      .track_focus(&focuses[action_index])
      .debug_selector(move || format!("{id}-{index}"))
    }));
  let tool = row.tool;
  div()
    .id(("agent-hook-row", index))
    .role(Role::ListItem)
    .debug_selector(move || format!("agent-hook-row-{}", tool.id()))
    .w_full()
    .px(ui_rems(space::MD))
    .py(ui_rems(space::SM))
    .flex()
    .flex_col()
    .gap(ui_rems(space::SM))
    // 行间分隔线全宽贯穿（首行不带）：四行在一张卡里，线比一层层描边轻
    .when(index > 0, |line| {
      line.border_t_1().border_color(gpui::rgb(tokens.border_divider))
    })
    .child(head)
    .children((!row.path.is_empty()).then(|| {
      div()
        .text_size(ui_rems(text::CAPTION))
        // 未检测到（配置目录与命令都没找到）时路径标危险色：装不上的
        // 根因多半在这条路径，文字提示「未检测到」由页首说明承担
        .text_color(gpui::rgb(if row.detected {
          tokens.fg_muted
        } else {
          tokens.danger_text
        }))
        .child(row.path.clone())
    }))
    .children(row.detail.as_ref().map(|detail| {
      if row.tone == StatusTone::Danger {
        panel::error_line(tokens, detail)
      } else {
        hint_line(tokens, detail)
      }
    }))
    // Codex 装完还要信任一次的提醒收进整行 tooltip：悬停才读的次要信息，
    // 不占常驻版面；装好之后提示随 caveat 消失
    .when_some(row.caveat, |row, caveat| {
      row.tooltip(zhimaterm_ui::tooltip::tip(caveat))
    })
}

fn hint_line(tokens: &zhimaterm_ui::theme::UiTokens, text: &str) -> gpui::Div {
  div()
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(tokens.fg_muted))
    .child(text.to_owned())
}

/// 一行放一组字体设置：字体下拉占剩余宽度，字号框定宽在右。定宽按 rem 标定：
/// 固定像素会在界面字号调大后装不下标签；两行同宽也让字号列上下对齐。
/// 顶对齐：两列文字字号不同高度略差，拉伸会撑出底部空隙。
fn font_row(font_section: gpui::Div, size_field: gpui::Div) -> gpui::Div {
  div()
    .flex()
    .items_start()
    .gap(px(8.))
    .child(font_section.flex_1())
    .child(div().flex_none().w(ui_rems(120.)).child(size_field))
}

/// 开关说明的三段（ADR-071 修订）：功能描述、功能开、功能关闭。三段分开
/// 传、拼接只在这里——新增开关照这个结构填就不会跑偏。
struct ToggleHint<'a> {
  summary: &'a str,
  on: &'a str,
  off: &'a str,
}

impl ToggleHint<'_> {
  /// 拼成固定三行：功能描述 / 功能开 / 功能关闭。
  fn text(&self) -> String {
    format!("{}\n功能开：{}\n功能关闭：{}", self.summary, self.on, self.off)
  }
}

/// 一行开关设置：勾选框与标题同行，说明收进标题后的说明按钮（ADR-071
/// 修订），按 [`ToggleHint`] 的三行写。整行可点，与下拉选择行的交互重量
/// 一致。调用方：连字、⌥ 键（仅 macOS）、PowerShell 同步与两个恢复开关。
fn checkbox_row(
  tokens: &zhimaterm_ui::theme::UiTokens,
  focus: &FocusHandle,
  id: &'static str,
  title: &str,
  hint: ToggleHint<'_>,
  checked: bool,
  on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let description = hint.text();
  let box_style = |box_div: gpui::Div| {
    if checked {
      box_div.bg(gpui::rgb(tokens.bg_accent))
    } else {
      box_div
        .bg(gpui::rgb(tokens.bg_input))
        .border_1()
        .border_color(gpui::rgb(tokens.border_control))
    }
  };
  zhimaterm_ui::panel::clickable(tokens, id, move |event, window, cx| on_toggle(event, window, cx))
    .track_focus(focus)
    .role(Role::CheckBox)
    .aria_label(title.to_owned())
    .aria_toggled(checked.into())
    .aria_description(description.clone())
    .debug_selector(|| id.into())
    .flex()
    .items_center()
    .gap(px(8.))
    .child(
      box_style(div())
        .flex_none()
        .w(ui_rems(text::TITLE))
        .h(ui_rems(text::TITLE))
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |it| it.child(icon::check(10., tokens.fg_on_accent))),
    )
    .child(card::title(tokens, title))
    // 说明同时挂在行与说明按钮上：读屏落在哪一处都读得到
    .child(panel::info_hint(tokens, id, format!("「{title}」的说明"), description))
}

/// 终端核心图标单选（ADR-060）：两个后端各一枚大图标按钮并排，点击即改
/// 表单值（生效由「应用」触发）；选中态走 accent 边框，与连字开关同一套
/// 高亮语言。
fn backend_picker(
  tokens: &zhimaterm_ui::theme::UiTokens,
  current: BackendKind,
  alacritty_focus: &FocusHandle,
  ghostty_focus: &FocusHandle,
  on_pick: impl Fn(BackendKind, &mut gpui::App) + Clone + 'static,
) -> gpui::Div {
  let button = |id: &'static str,
                icon: Arc<gpui::Image>,
                name: &'static str,
                selected: bool,
                backend: BackendKind,
                focus: &FocusHandle| {
    let on_pick = on_pick.clone();
    // 全彩官方图标走 img（svg_renderer 栅格化保留原色，ADR-060）；svg()
    // 的单色染色会把官方 logo 塌成剪影。名称文字仍按选中态换色。
    let name_color = if selected { tokens.fg } else { tokens.fg_secondary };
    zhimaterm_ui::panel::clickable(tokens, id, move |_, _, cx| on_pick(backend, cx))
      .track_focus(focus)
      .role(Role::RadioButton)
      .aria_label(name)
      .aria_selected(selected)
      .debug_selector(|| id.into())
      .flex()
      .flex_1()
      .items_center()
      .justify_center()
      .gap(ui_rems(space::MD))
      .py(ui_rems(space::LG))
      .rounded(ui_rems(radius::CONTROL_LG))
      .border_1()
      .border_color(gpui::rgb(if selected { tokens.accent } else { tokens.border_control }))
      .when(selected, |it| it.bg(gpui::rgb(tokens.bg_input)))
      .child(gpui::img(icon).size(px(20.)).overflow_hidden().rounded(px(4.)))
      .child(card::title(tokens, name).text_color(gpui::rgb(name_color)))
  };
  div()
    .flex()
    .gap(px(8.))
    .child(button(
      "backend-alacritty",
      crate::views::icons::alacritty_image(),
      "Alacritty",
      current == BackendKind::Alacritty,
      BackendKind::Alacritty,
      alacritty_focus,
    ))
    .child(button(
      "backend-ghostty",
      crate::views::icons::ghostty_image(),
      "Ghostty",
      current == BackendKind::Ghostty,
      BackendKind::Ghostty,
      ghostty_focus,
    ))
}

/// 设置模态（ADR-044 接入统一浮层栈，ADR-071 左右分栏）：表单实体与预填由
/// 表单自持（ADR-026），生效设置读盘失败的横幅经外壳读取（归属源在外壳）。
/// 字体下拉展开时的浮层经 [`ModalView::floaters`] 挂在卡片上层：不受卡片
/// overflow_hidden 裁剪。左栏是分类导航，右栏只画当前分类：
/// - 基本：界面字体与字号（字体下拉是收起的 select，选项用该字体渲染名字
///   作预览，放开到全部系统字体，字号限定在允许范围内）、文本编辑器，其后
///   是排查日志开关（默认关）与诊断目录的只读展示、路径可点击打开（ADR-075
///   修订段，「把日志发出来」的入口）；
/// - 终端：终端字体（收起的 select，限于等宽候选）与字号，连字与手输特性
///   （ADR-059），终端核心、滚动历史行数与 ⌥ 键（仅 macOS）；
/// - 会话：本地 Shell 用无预览的普通 select（候选来自系统注册表，末位
///   「自定义…」切路径输入），工作目录是文本输入（ADR-036），其下是
///   「关闭后恢复会话内容」开关与回滚记录目录的只读展示、路径可点击打开
///   （ADR-039）；
/// - AI：Agent 会话恢复的总开关，与四个工具的安装状态行（ADR-069）。
pub struct SettingsModal {
  pub form: Entity<SettingsForm>,
  pub actions: ModalActions,
  /// 设置文件读盘错误的横幅（打开时快照：模态期间设置不会再被写）
  pub error_banner: Option<String>,
  /// 回滚记录目录（ADR-039）：打开时由外壳解析一次，模态只展示；
  /// 配置目录定位失败时 None，目录行只给原因、不可点击。
  pub scrollback_dir: Option<PathBuf>,
  /// 诊断目录（ADR-075 修订段）：同上，展示与「发日志」的入口。
  pub diag_dir: Option<PathBuf>,
}

/// 设置模态宽（设计单位，随界面字号缩放）：WSL 管理模态同档，左栏之外约 480
/// 留给字段——字体行（下拉 + 定宽字号框）与 Agent hooks 的状态行都放得下。
const MODAL_WIDTH: f32 = 620.0;
/// 左栏分类导航的宽（设计单位）：四类标签都只有两字，宽度留足行内边距与
/// 悬停底色。
const NAV_WIDTH: f32 = 136.0;

impl SettingsModal {
  /// 读盘失败的横幅：设置文件的状态是全局的，不属于某一类，贯穿两栏之上。
  fn error_banner(&self, tokens: &zhimaterm_ui::theme::UiTokens) -> Option<gpui::Div> {
    let message = self.error_banner.as_deref()?;
    Some(
      div()
        .flex()
        .items_center()
        .gap(ui_rems(space::MD))
        .px(ui_rems(card::PADDING_X))
        .pt(ui_rems(card::PADDING_Y))
        .pb(ui_rems(space::MD))
        // 横幅与「打开设置文件」同行：冻结的唯一恢复路径是修好文件，
        // 按钮就放在用户读到这句话的地方（动作区的同名按钮语义相同）
        .child(panel::error_line(tokens, &format!("保存的设置不可用：{message}")))
        .child(div().flex_1())
        .child({
          let open_file = self.actions.open_file.clone();
          panel::clickable_named(
            tokens,
            "open-settings-file-banner",
            "打开设置文件",
            move |_, window, cx| open_file(window, cx),
          )
          .text_size(ui_rems(text::META))
          .text_color(gpui::rgb(tokens.accent))
          .hover(|style| style.text_color(gpui::rgb(tokens.fg)))
          .child("打开设置文件")
        }),
    )
  }

  /// 左栏分类导航（ADR-071）：标签页语义的单选列表，点行换页；导航自己持焦，
  /// 持焦时 ↑/↓ 循环换页（侧栏会话列表同款）。点行时焦点落到导航上——切走
  /// 那一页的输入框已不在树上，焦点留在那里会让后续按键全部落空。
  fn nav_column(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let current = self.form.read(cx).section();
    let rows = SettingsSection::ALL.iter().copied().map(|section| {
      let selected = section == current;
      let form = self.form.clone();
      panel::clickable(tokens, ("settings-nav-row", section.index()), move |_, _, cx| {
        form.update(cx, |form, cx| form.select_section(section, cx));
      })
      .role(Role::Tab)
      .aria_label(section.title())
      .aria_selected(selected)
      .debug_selector(move || format!("settings-nav-{}", section.index()))
      .px(ui_rems(space::SM))
      .py(ui_rems(space::XS))
      .rounded(ui_rems(radius::CONTROL_LG))
      .text_size(ui_rems(text::BODY))
      .text_color(gpui::rgb(if selected { tokens.fg } else { tokens.fg_secondary }))
      .when(selected, |row| row.bg(gpui::rgb(tokens.bg_accent)))
      .when(!selected, |row| {
        row.hover(|style| style.bg(gpui::rgb(tokens.bg_row_hover)))
      })
      .child(section.title())
    });
    let move_form = self.form.clone();
    let nav = div()
      .id("settings-nav")
      .role(Role::TabList)
      .aria_label("设置分类")
      .track_focus(&self.form.read(cx).nav_focus())
      .on_key_down(move |event: &KeyDownEvent, _, cx| {
        // 其余键留给冒泡路径：Tab 走焦点环，Enter/Esc 归模态的键裁决
        let step = match event.keystroke.key.as_str() {
          "up" => -1,
          "down" => 1,
          _ => return,
        };
        // 与浮层键裁决同一口径：不与 platform/control/alt 修饰组合
        if !zhimaterm_ui::overlay::bare_key(&event.keystroke) {
          return;
        }
        move_form.update(cx, |form, cx| form.move_section(step, cx));
        cx.stop_propagation();
      })
      .flex_1()
      .min_h(px(0.))
      .overflow_y_scroll()
      .p(px(4.))
      .flex()
      .flex_col()
      .gap(px(2.))
      // 持焦时不画焦点边框（与主窗口侧栏统一）：当前分类的选中底色就是
      // 落点，边框出现/消失还会抖布局
      .children(rows);
    div()
      .flex_none()
      .w(ui_rems(NAV_WIDTH))
      .min_h(px(0.))
      .flex()
      .flex_col()
      .border_r_1()
      .border_color(gpui::rgb(tokens.border_subtle))
      .child(nav)
  }

  /// 右栏：当前分类那一页（ADR-071）。内容区自滚（卡片走 full_content，不套
  /// 内边距）：padding 与字段间距由滚动容器自带（与卡片默认内边距同源），
  /// 字段超过内容区高度时在栏内滚动。滚动容器的 id 带分类——gpui 按元素 id
  /// 存滚动偏移，各页共用一个 id 会让长页滚到底后切到另一长页时停在中段。
  fn pane(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> AnyElement {
    let section = self.form.read(cx).section();
    let fields = match section {
      SettingsSection::Basic => self.basic_fields(tokens, cx),
      SettingsSection::Terminal => self.terminal_fields(tokens, cx),
      SettingsSection::Session => self.session_fields(tokens, cx),
      SettingsSection::AgentHooks => self.agent_hooks_fields(tokens, cx),
    };
    div()
      .id(("settings-pane", section.index()))
      .role(Role::TabPanel)
      .aria_label(section.title())
      .flex_1()
      .min_w(px(0.))
      .min_h(px(0.))
      .px(ui_rems(card::PADDING_X))
      .py(ui_rems(card::PADDING_Y))
      .flex()
      .flex_col()
      .gap(ui_rems(space::MD))
      .overflow_y_scroll()
      .child(page_header(tokens, section))
      .child(fields)
      // 「恢复本页默认」跟着本页字段走，放在页尾；动作区只留全局动作
      .child(
        div().flex().justify_end().child(
          panel::secondary_button(tokens, "settings-reset", "恢复本页默认", None, {
            let form = self.form.clone();
            move |_, _, cx| {
              form.update(cx, |form, cx| form.reset_section(cx));
            }
          })
          .track_focus(&self.form.read(cx).reset_section_focus)
          .debug_selector(|| "settings-reset".into()),
        ),
      )
      .into_any_element()
  }

  /// 「基本」页（ADR-071 其六）：界面字体与字号、文本编辑器，其后是诊断的
  /// 排查日志开关与诊断目录——诊断不再单独成栏，整页并入这里排在常规设置
  /// 之后。生效时机在页面标题后的说明按钮里。
  fn basic_fields(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let ui_font_section = if form.ui_candidates.len() <= 1 {
      panel::error_line(tokens, "未找到系统字体")
    } else {
      let current = form
        .ui_candidates
        .get(form.interface.selected)
        .map(String::as_str)
        .unwrap_or("");
      div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(card::label(tokens, "界面字体"))
        .child(
          select_row(
            tokens,
            "select-ui-font",
            current,
            form.is_open(DropdownField::Interface),
            &form.interface.bounds,
            font::ui_font,
            font_display_name,
            {
              let form = self.form.clone();
              move |_, _, cx| {
                form.update(cx, |form, cx| form.toggle_dropdown(DropdownField::Interface, cx));
              }
            },
          )
          .track_focus(&form.interface_dropdown_focus),
        )
    };
    let mut fields = div().flex().flex_col().gap(px(8.)).child(font_row(
      ui_font_section,
      input::field_with_hint(
        tokens,
        cx,
        "界面字号",
        Some(
          panel::info_hint(
            tokens,
            "ui-size",
            "「界面字号」的说明",
            format!(
              "全部界面文字的字号，整体按比例缩放，不影响终端网格\n取值范围 {MIN}–{MAX}",
              MIN = MIN_UI_FONT_SIZE as i32,
              MAX = MAX_UI_FONT_SIZE as i32
            ),
          )
          .into_any_element(),
        ),
        &form.ui_size,
      ),
    ));
    // 文本编辑器（ADR-055）：⌘/Ctrl+点击终端输出里的文件路径经确认后用它
    // 打开；设置应用即推给全部已开会话，立即生效
    fields = fields.child(field_column(
      tokens,
      "editor",
      "文本编辑器",
      None,
      plain_select_row(
        tokens,
        "select-text-editor",
        &form.editor_label(),
        form.is_open(DropdownField::Editor),
        &form.editor.bounds,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_dropdown(DropdownField::Editor, cx));
          }
        },
      )
      .track_focus(&form.editor_dropdown_focus),
    ));
    if form.editor_custom() {
      fields = fields.child(input::field_with_hint(
        tokens,
        cx,
        "自定义编辑器路径",
        Some(
          panel::info_hint(
            tokens,
            "editor-path",
            "「自定义编辑器路径」的说明",
            "「自定义…」项填的可执行文件\n填绝对路径",
          )
          .into_any_element(),
        ),
        &form.custom_editor,
      ));
    }
    // 排查日志与诊断目录（ADR-075 §7，原「诊断」页并入）：开关的提示让用户
    // 「把日志发出来」，目录行就是发日志的起点；目录不存在时由点击路径的
    // 动作建好再开
    fields = fields.child(checkbox_row(
      tokens,
      &form.trace_log_focus,
      "toggle-trace-log",
      "排查日志",
      ToggleHint {
        summary: "把切标签、开关会话、开浮层这些界面动作逐条记进日志，排查闪退与状态错乱用",
        on: "界面动作的进出逐条写入诊断目录的应用日志，重现问题后把日志发出来即可定位",
        off: "不记这些动作；闪退报告仍会写明崩溃时正在进行的动作",
      },
      form.trace_log,
      {
        let form = self.form.clone();
        move |_, _, cx| {
          form.update(cx, |form, cx| form.toggle_trace_log(cx));
        }
      },
    ));
    fields = fields.child(field_column(
      tokens,
      "diag-dir",
      "诊断目录",
      Some(
        "应用与崩溃日志保存在哪里；点击路径用系统文件管理器打开\n排查日志开关写在同一份应用日志里，闪退报告单列一份",
      ),
      match &self.diag_dir {
        Some(dir) => {
          let open_dir = self.actions.open_diag_dir.clone();
          div().child(
            panel::clickable(tokens, "open-diag-dir", move |_, window, cx| open_dir(window, cx))
              .track_focus(&form.diag_dir_focus)
              .role(Role::Link)
              .aria_label("打开诊断目录")
              .debug_selector(|| "open-diag-dir".into())
              .text_size(ui_rems(text::META))
              .text_color(gpui::rgb(tokens.accent))
              .hover(|style| style.text_color(gpui::rgb(tokens.fg)))
              .child(dir.display().to_string()),
          )
        }
        None => panel::error_line(tokens, "配置目录不可用，诊断日志没有落点"),
      },
    ));
    fields
  }

  /// 「终端」页：终端字体与字号在前——改得最勤的项先看到；其后是连字、
  /// 字体特性与终端核心、滚动历史、⌥ 键（ADR-071 其五字体并入、其六界面
  /// 字体挪去基本）。生效时机在页面标题后的说明按钮里，终端核心的例外
  /// 说明挂在它自己的标签后。
  fn terminal_fields(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let terminal_font_section = if form.candidates.is_empty() {
      panel::error_line(tokens, "未找到已安装的等宽字体")
    } else {
      let current = form
        .candidates
        .get(form.terminal.selected)
        .map(String::as_str)
        .unwrap_or("");
      div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(card::label(tokens, "终端字体"))
        .child(
          select_row(
            tokens,
            "select-terminal-font",
            current,
            form.is_open(DropdownField::Terminal),
            &form.terminal.bounds,
            font::terminal_font,
            font_display_name,
            {
              let form = self.form.clone();
              move |_, _, cx| {
                form.update(cx, |form, cx| form.toggle_dropdown(DropdownField::Terminal, cx));
              }
            },
          )
          .track_focus(&form.terminal_dropdown_focus),
        )
    };
    let mut fields = div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .child(font_row(
        terminal_font_section,
        input::field_with_hint(
          tokens,
          cx,
          "终端字号",
          Some(
            panel::info_hint(
              tokens,
              "size",
              "「终端字号」的说明",
              "终端网格文字的字号\n取值范围 6–72",
            )
            .into_any_element(),
          ),
          &form.size,
        ),
      ))
      // 连字开关与手输字体特性（ADR-059）：只作用终端网格，应用即推给
      // 全部已开会话
      .child(checkbox_row(
        tokens,
        &form.ligatures_focus,
        "toggle-ligatures",
        "连字（ligature）",
        ToggleHint {
          summary: "把 ->、!= 这类字符序列合成一个连字字形，只影响终端网格",
          on: "字体支持时显示连字",
          off: "逐字符显示",
        },
        form.ligatures,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_ligatures(cx));
          }
        },
      ))
      .child(input::field_with_hint(
        tokens,
        cx,
        "字体特性",
        Some(
          panel::info_hint(
            tokens,
            "features",
            "「字体特性」的说明",
            "手输 OpenType 字体特性，只作用于终端网格\n\
             逗号分隔的 tag value 对，如 ss01 1；连字 calt 由上面的连字开关控制",
          )
          .into_any_element(),
        ),
        &form.features,
      ));
    // 行为组：终端核心放第一位——切后端是最重的选择；字体在前是因为它是
    // 改得最勤的项
    fields = fields
      .child(field_column(
        tokens,
        "backend",
        "终端核心",
        Some("终端模拟引擎\n只影响新会话"),
        backend_picker(
          tokens,
          form.terminal_backend,
          &form.alacritty_focus,
          &form.ghostty_focus,
          {
            let form = self.form.clone();
            move |backend, cx| {
              form.update(cx, |form, cx| form.pick_backend(backend, cx));
            }
          },
        ),
      ))
      // 一行一条：标签只写名字，说明在标签后的说明按钮里；行数输入框占满行宽
      .child(input::field_with_hint(
        tokens,
        cx,
        "滚动历史行数",
        Some(
          panel::info_hint(
            tokens,
            "history",
            "「滚动历史行数」的说明",
            format!("终端回滚保留的行数上限\n0 = 不保留，最大 {MAX_SCROLLING_HISTORY}；超过上限的行被丢弃"),
          )
          .into_any_element(),
        ),
        &form.history,
      ))
      // 最小对比度（UX-18–24）：把太暗的前景色朝黑/白一端移动到刚好达标
      .child(input::field_with_hint(
        tokens,
        cx,
        "最小对比度",
        Some(
          panel::info_hint(
            tokens,
            "minimum-contrast",
            "「最小对比度」的说明",
            "把太暗的文字颜色调到与底色达到设定的对比度
取值 1–21；1 = 关闭（默认）",
          )
          .into_any_element(),
        ),
        &form.minimum_contrast,
      ))
      // 留白底色（UX-25–31）：终端四周留白画什么颜色
      .child(field_column(
        tokens,
        "padding-color",
        "留白底色",
        Some(
          "终端四周留白的颜色
应用后立即生效",
        ),
        plain_select_row(
          tokens,
          "select-padding-color",
          &padding_color_label(form.padding.selected),
          form.is_open(DropdownField::Padding),
          &form.padding.bounds,
          {
            let form = self.form.clone();
            move |_, _, cx| {
              form.update(cx, |form, cx| form.toggle_dropdown(DropdownField::Padding, cx));
            }
          },
        )
        .track_focus(&form.padding_dropdown_focus),
      ));
    // ⌥ 键当 Alt 只在 macOS 有语义：其余平台的 Alt 键本就是 Alt，开关渲染
    // 出来是死设置（ADR-033）。配置字段不因平台分叉，照常持久化
    #[cfg(target_os = "macos")]
    {
      fields = fields.child(checkbox_row(
        tokens,
        &form.option_as_alt_focus,
        "toggle-option-as-alt",
        "⌥ 键当 Alt",
        ToggleHint {
          summary: "让 ⌥ 键作为 Alt 修饰键送给终端",
          on: "⌥ 是 Alt，shell 的 meta 快捷键可用",
          off: "⌥+字母输入特殊字符，如 ⌥B = ∫",
        },
        form.option_as_alt,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_option_as_alt(cx));
          }
        },
      ));
    }
    fields
  }

  /// 「会话」页（ADR-071 其五）：新会话默认与恢复记录并入一页——本地会话的
  /// 一生都在这里：怎么开始（Shell、工作目录、PowerShell 同步），关了留什么
  /// （恢复开关与回滚目录）。生效时机在页面标题后的说明按钮里，字段标签只
  /// 写名字。
  fn session_fields(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let mut fields = div().flex().flex_col().gap(px(8.)).child(field_column(
      tokens,
      "shell",
      "本地 Shell",
      None,
      plain_select_row(
        tokens,
        "select-local-shell",
        &form.shell_label(),
        form.is_open(DropdownField::Shell),
        &form.shell.bounds,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_dropdown(DropdownField::Shell, cx));
          }
        },
      )
      .track_focus(&form.shell_dropdown_focus),
    ));
    // 自定义路径是「自定义…」项的补全输入，紧跟 Shell 行（与自定义编辑器
    // 路径跟其下拉的位置同构）；焦点环顺序（focus_ring）按同一次序维护
    if form.shell_custom() {
      fields = fields.child(input::field_with_hint(
        tokens,
        cx,
        "自定义 Shell 路径",
        Some(
          panel::info_hint(
            tokens,
            "shell-path",
            "「自定义 Shell 路径」的说明",
            "「自定义…」项填的可执行文件\n填绝对路径，以登录 Shell 启动",
          )
          .into_any_element(),
        ),
        &form.custom_shell,
      ));
    }
    fields = fields.child(field_column(
      tokens,
      "workdir",
      "默认工作目录",
      Some("新会话启动时落在哪个目录\n留空 = home；新会话优先沿用当前会话的目录"),
      form.workdir.clone(),
    ));
    #[cfg(windows)]
    {
      fields = fields.child(checkbox_row(
        tokens,
        &form.powershell_cwd_focus,
        "toggle-powershell-cwd-integration",
        "PowerShell 工作目录同步",
        ToggleHint {
          summary: "让 PowerShell 在 cd 后上报新目录，重启能恢复到那里",
          on: "新开的 PowerShell 会话上报目录，重启可恢复",
          off: "沿用启动时的目录，cd 后退出仍回到启动目录",
        },
        form.powershell_cwd_integration,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_powershell_cwd_integration(cx));
          }
        },
      ));
    }
    // 关闭后恢复会话内容与回滚记录目录（ADR-039，原「会话记录」页并入）：
    // 关掉即停记录并清空目录；Agent 会话恢复不在这里，在「AI」页
    fields = fields.child(checkbox_row(
      tokens,
      &form.restore_scrollback_focus,
      "toggle-restore-scrollback",
      "关闭后恢复会话内容",
      ToggleHint {
        summary: "重开应用时，本地会话接着上次的终端内容显示",
        on: "续接上次回滚，带「上次会话结束于」分界行",
        off: "立即停止记录并清空目录，新会话也不恢复",
      },
      form.restore_scrollback,
      {
        let form = self.form.clone();
        move |_, _, cx| {
          form.update(cx, |form, cx| form.toggle_restore_scrollback(cx));
        }
      },
    ));
    fields = fields.child(field_column(
      tokens,
      "scrollback-dir",
      "回滚记录目录",
      Some("会话内容保存在哪里；点击路径用系统文件管理器打开\n保留行数跟随「终端」页的滚动历史行数"),
      match &self.scrollback_dir {
        // 路径本身就是入口：点击用系统文件管理器打开。完整换行显示——目录
        // 名可能很长，省略号会把最有辨识度的末段截掉。
        Some(dir) => {
          let open_dir = self.actions.open_scrollback_dir.clone();
          div().child(
            panel::clickable(tokens, "open-scrollback-dir", move |_, window, cx| open_dir(window, cx))
              .track_focus(&form.scrollback_dir_focus)
              .role(Role::Link)
              .aria_label("打开回滚记录目录")
              .debug_selector(|| "open-scrollback-dir".into())
              .text_size(ui_rems(text::META))
              .text_color(gpui::rgb(tokens.accent))
              .hover(|style| style.text_color(gpui::rgb(tokens.fg)))
              .child(dir.display().to_string()),
          )
        }
        None => panel::error_line(tokens, "配置目录不可用，回滚记录没有落点"),
      },
    ));
    fields
  }

  /// 「AI」页（ADR-069 修订，ADR-071 §8）：总开关之下是四个工具的
  /// 状态行。安装、卸载、修复点一下就生效——它们改的是工具自己的配置，不是
  /// 本应用的设置——状态由外壳重扫；开关走「应用」。静态说明收在页面标题与
  /// 「工具」后的说明按钮里；行里只留动态内容（路径、状态、按状态出现的待办）。
  fn agent_hooks_fields(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let install_all = self.actions.install_agent_hooks.clone();
    let uninstall_all = self.actions.uninstall_agent_hooks.clone();
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .child(checkbox_row(
        tokens,
        &form.restore_agent_sessions_focus,
        "toggle-restore-agent-sessions",
        "重启后提示恢复 Agent 会话",
        ToggleHint {
          summary: "记录 Agent 会话，重启后在网格下方提示恢复",
          on: "记录会话 id 与恢复命令并提示；不会自动执行",
          off: "停止记录并清空目录",
        },
        form.restore_agent_sessions,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_restore_agent_sessions(cx));
          }
        },
      ))
      .child(
        div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(label_row(
            tokens,
            "tools",
            "工具",
            Some(
              "只添加本应用的条目，不改你已有的 hook\n\
               SSH 与 WSL 会话不安装\n\
               配置路径标红表示本机没找到该工具（配置目录或命令不存在），仍可显式安装",
            ),
          ))
          // 已装计数是扫出来的动态内容，与行内状态同源（tone）；一眼看出总量
          .child(
            div()
              .id("agent-hooks-installed-count")
              .flex_none()
              .text_size(ui_rems(text::CAPTION))
              .text_color(gpui::rgb(tokens.fg_muted))
              .debug_selector(|| "agent-hooks-installed-count".into())
              .child(format!(
                "已装 {}/{}",
                form
                  .agent_hooks
                  .iter()
                  .filter(|row| row.tone == StatusTone::Success)
                  .count(),
                form.agent_hooks.len()
              )),
          )
          .child(div().flex_1())
          .child(
            panel::secondary_button(tokens, "agent-hooks-install", "安装/修复全部", None, {
              move |_, window, cx| install_all(window, cx)
            })
            .track_focus(&form.install_all_focus),
          )
          .child(
            panel::secondary_button_danger(tokens, "agent-hooks-uninstall", "卸载全部", None, {
              move |_, window, cx| uninstall_all(window, cx)
            })
            .track_focus(&form.uninstall_all_focus),
          ),
      )
      .child(
        // 四个工具共用一张卡：各自带描边底色的通栏行卡片只有一两行内容，
        // 一层层盒子把页面拉得又长又空；并进一张卡后行间只用分隔线
        div()
          .id("agent-hook-list")
          .role(Role::List)
          .aria_label("Agent 工具")
          .w_full()
          .rounded(px(6.))
          .border_1()
          .border_color(gpui::rgb(tokens.border_subtle))
          .bg(gpui::rgb(tokens.bg_row))
          .flex()
          .flex_col()
          .children(form.agent_hooks.iter().enumerate().map(|(index, row)| {
            let start = index * 2;
            hook_row(
              tokens,
              index,
              row,
              &form.hook_action_focus[start..start + 2],
              &self.actions,
            )
          })),
      )
  }
}

impl ModalView for SettingsModal {
  fn species(&self) -> Species {
    Species::Modal
  }

  fn title(&self) -> Option<gpui::SharedString> {
    Some("设置".into())
  }

  /// 两栏之上是贯穿全宽的读盘失败横幅（全局状态，不属于某一类）；两栏各自
  /// 可滚——最小窗口（640×320）下内容区只有约 165px 高。
  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_ui::theme::tokens(cx);
    let mut content = div().flex_1().min_h(px(0.)).flex().flex_col();
    if let Some(banner) = self.error_banner(tokens) {
      content = content.child(banner);
    }
    content
      .child(
        div()
          .flex_1()
          .min_h(px(0.))
          .flex()
          .child(self.nav_column(tokens, cx))
          .child(self.pane(tokens, cx)),
      )
      .into_any_element()
  }

  /// 大分区卡片（ADR-071）：宽随界面字号缩放（WSL 管理模态同档）并封顶九成
  /// 窗宽，小窗口下不溢出；定高八成窗高，切分类时卡片不跳（内容少的分类
  /// 不跟内容缩，左栏切换不会让卡片忽高忽低），放不下的页在栏内滚动。
  fn card(&self, window: &Window, cx: &App) -> gpui::Div {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    let mut card = card::Card::new(&tokens)
      .full_content()
      .content(self.content(window, cx))
      .actions(self.actions(cx));
    if let Some(title) = self.title() {
      card = card.header(card::title(&tokens, &title));
    }
    if let Some(footer) = self.footer(cx) {
      card = card.footer(footer);
    }
    card
      .build()
      .w(ui_rems(MODAL_WIDTH))
      .max_w(relative(0.9))
      .h(relative(0.8))
  }

  fn footer(&self, cx: &App) -> Option<AnyElement> {
    let tokens = &zhimaterm_ui::theme::tokens(cx);
    self
      .form
      .read(cx)
      .error
      .as_ref()
      .map(|error| panel::error_line(tokens, error))
      .map(|line| line.into_any_element())
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_ui::theme::tokens(cx);
    let actions = &self.actions;
    // 只有表单有未应用的改动才高亮「应用」；干净态用次按钮皮肤，仍可点
    //（重复应用是无操作）。应用后按钮随基线推进自动失去高亮。
    let apply_button = if self.form.read(cx).is_dirty(cx) {
      panel::primary_button(tokens, "settings-apply", "应用", Some("⏎"), {
        let apply = actions.apply.clone();
        move |_, window, cx| apply(window, cx)
      })
    } else {
      panel::secondary_button(tokens, "settings-apply", "应用", Some("⏎"), {
        let apply = actions.apply.clone();
        move |_, window, cx| apply(window, cx)
      })
    };
    panel::dialog_actions(
      [
        apply_button.into_any_element(),
        // 直达盘上的 settings.json（ADR-055 修订）：手改与排查用，
        // 不关模态——改完回来还在同一张表单
        panel::secondary_button(tokens, "settings-open-file", "打开设置文件", None, {
          let open_file = actions.open_file.clone();
          move |_, window, cx| open_file(window, cx)
        })
        .debug_selector(|| "settings-open-file".into())
        .into_any_element(),
      ],
      Some(
        panel::secondary_button(tokens, "settings-cancel", "取消", Some("esc"), {
          let cancel = actions.cancel.clone();
          move |_, window, cx| cancel(window, cx)
        })
        .into_any_element(),
      ),
    )
    .into_any_element()
  }

  /// 展开时的选项浮层挂在遮罩层里、卡片之后（ADR-044 经 floaters 接入）：
  /// 不受卡片 overflow_hidden 裁剪，也画在卡片上层。下拉互斥，同一时间
  /// 最多一个浮层。浮层弹出方向按视口高判定：下方放不下时贴选择框上方展开。
  fn floaters(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
    let tokens = &zhimaterm_ui::theme::tokens(cx);
    let form = self.form.read(cx);
    let viewport = window.viewport_size();

    // 展开着的下拉只有一个（单值 `open`）：候选、选中项、锚点与是否
    // 按候选字体预览都在这里取一次，浮层装配只有一份
    let Some(field) = form.open else {
      return Vec::new();
    };
    let (candidates, selected, bounds, preview_font) = match field {
      DropdownField::Terminal if !form.candidates.is_empty() => (
        form.candidates.clone(),
        form.terminal.selected,
        form.terminal.bounds.clone(),
        Some(font::terminal_font as fn(&str) -> gpui::Font),
      ),
      DropdownField::Interface if form.ui_candidates.len() > 1 => (
        form.ui_candidates.clone(),
        form.interface.selected,
        form.interface.bounds.clone(),
        Some(font::ui_font as fn(&str) -> gpui::Font),
      ),
      DropdownField::Shell => (
        form.shell_labels(),
        form.shell.selected,
        form.shell.bounds.clone(),
        None,
      ),
      DropdownField::Editor => (
        form.editor_labels(),
        form.editor.selected,
        form.editor.bounds.clone(),
        None,
      ),
      // 空候选（没有等宽字体/系统字体）时没有浮层可展
      _ => return Vec::new(),
    };

    let highlighted = form.highlight;
    // 把选中项滚到浮层中部：项 bounds 布局后才有，只能推迟到下一帧的开头
    // （gpui 的 next-frame 回调在 draw 之前跑）。两点必须同时照顾：
    // - set_offset 不弄脏元素树，应用后要 notify 一次强制重绘，否则偏移
    //   要等下一次无关重绘才画出来（表现为「hover 一下才居中」）；
    // - bounds 尚未布局时本次定位无效，不能置「已定位」标记，notify 触发
    //   下一次 render 重新排定位
    if !form.scroll_centered {
      let form_entity = self.form.clone();
      let scroll = form.dropdown_scroll.clone();
      let candidate_count = candidates.len();
      window.on_next_frame(move |_, cx| {
        form_entity.update(cx, |form, cx| {
          if form.scroll_centered {
            return;
          }
          // 选中下标越界（防御）：不再等待 bounds，避免每帧重排的活锁
          let applied = selected >= candidate_count || select::center_scroll_on_item(&scroll, selected);
          if applied {
            form.scroll_centered = true;
          }
          cx.notify();
        });
      });
    }
    let scroll = form.dropdown_scroll.clone();
    let pick_form = self.form.clone();
    let pick = Rc::new(move |index: usize, _: &mut Window, cx: &mut App| {
      pick_form.update(cx, |form, cx| form.pick(field, index, cx));
    });
    // 按下即进入拖选：高亮落在按下项，按下位置即刻入账——静止点击没有
    // mousemove 更新 drag_pos，自动滚动泵的视口判断只能靠它；漏记会让泵
    // 拿陈旧值误判「指针在视口外」，点击变成逐帧滚动并选中漂移后的错行
    let press_form = self.form.clone();
    let press = Rc::new(
      move |index: usize, event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
        press_form.update(cx, |form, cx| {
          form.drag_pos = event.position;
          form.highlight = Some(index);
          form.dropdown_dragging = true;
          cx.notify();
        });
      },
    );
    let close_form = self.form.clone();
    let backdrop = select_backdrop(move |_, cx| {
      close_form.update(cx, |form, cx| form.close_dropdowns(cx));
    })
    .into_any_element();
    let popover = match preview_font {
      Some(preview_font) => select_popover(
        tokens,
        field.popover_id(),
        &candidates,
        selected,
        highlighted,
        &bounds,
        viewport,
        preview_font,
        font_display_name,
        &scroll,
        &form.dropdown_scrollbar,
        press,
        pick,
      ),
      None => plain_select_popover(
        tokens,
        field.popover_id(),
        &candidates,
        selected,
        highlighted,
        &bounds,
        viewport,
        &scroll,
        &form.dropdown_scrollbar,
        press,
        pick,
      ),
    };
    let mut layers = vec![backdrop, popover.into_any_element()];
    // 拖选期间的全局鼠标监听：移动更新指针位置与视口内高亮，松开拾取
    // 高亮项（按下后拖到别的行松开也选中拖到的行，click 语义表达不了）。
    // 监听挂在按下后的下一帧：按下那帧还没有监听可挂
    if form.dropdown_dragging {
      let move_form = self.form.clone();
      let up_form = self.form.clone();
      layers.push(zhimaterm_ui::canvas::mouse_listener_canvas(
        move |event: &gpui::MouseMoveEvent, _, cx| {
          move_form.update(cx, |form, cx| {
            form.drag_pos = event.position;
            if let select::DragHit::Item(index) = select::drag_hit(&form.dropdown_scroll, form.drag_pos) {
              form.highlight = Some(index);
            }
            // 每次移动都重绘：自动滚动泵靠「渲染 → floaters 再排下一帧」
            // 续命，指针回到视口内时也靠这次重绘停泵
            cx.notify();
          });
        },
        move |_: &gpui::MouseUpEvent, _, cx| {
          up_form.update(cx, |form, cx| form.pick_highlighted(cx));
        },
      ));
      // 自动滚动泵：指针停在视口外时没有新的移动事件，滚动必须逐帧驱动；
      // 每步把高亮项滚到视口中部，指针回视口内或拖选结束即停。排下一帧
      // 依赖本帧渲染（render → floaters 再排），视口内则不再排
      let viewport = form.dropdown_scroll.bounds();
      if form.drag_pos.y < viewport.top() || form.drag_pos.y > viewport.bottom() {
        let pump_form = self.form.clone();
        let up = form.drag_pos.y < viewport.top();
        window.on_next_frame(move |_, cx| {
          pump_form.update(cx, |form, cx| {
            if !form.dropdown_dragging {
              return;
            }
            // 指针可能已回到视口内（移动事件先于本回调更新 drag_pos）
            let viewport = form.dropdown_scroll.bounds();
            if form.drag_pos.y >= viewport.top() && form.drag_pos.y <= viewport.bottom() {
              return;
            }
            if let Some(index) = select::nudge_scroll_to_center(&form.dropdown_scroll, up) {
              form.highlight = Some(index);
              cx.notify();
            }
          });
        });
      }
    }
    layers
  }

  /// 下拉展开时上下键移动键盘高亮、Enter 拾取高亮项、Esc 先收下拉，再按一次
  /// 才关表单；没有下拉展开时 Enter 应用整个表单。
  fn key_action(&self, key: &Keystroke, cx: &App) -> KeyHandling {
    if !zhimaterm_ui::overlay::bare_key(key) {
      return zhimaterm_ui::overlay::default_key_action(key);
    }
    if self.form.read(cx).dropdown_open() {
      match key.key.as_str() {
        "down" | "up" => {
          let step = if key.key == "down" { 1 } else { -1 };
          let form = self.form.clone();
          return KeyHandling::Action(Rc::new(move |_, cx| {
            form.update(cx, |form, cx| form.move_dropdown_highlight(step, cx));
          }));
        }
        "enter" => {
          let form = self.form.clone();
          return KeyHandling::Action(Rc::new(move |_, cx| {
            form.update(cx, |form, cx| form.pick_highlighted(cx));
          }));
        }
        "escape" => {
          let form = self.form.clone();
          return KeyHandling::Action(Rc::new(move |_, cx| {
            form.update(cx, |form, cx| form.close_dropdowns(cx));
          }));
        }
        _ => return KeyHandling::None,
      }
    }
    if key.key.eq_ignore_ascii_case("enter") {
      let form = self.form.clone();
      let apply = self.actions.apply.clone();
      let open_scrollback_dir = self.actions.open_scrollback_dir.clone();
      let open_diag_dir = self.actions.open_diag_dir.clone();
      let install_all = self.actions.install_agent_hooks.clone();
      let uninstall_all = self.actions.uninstall_agent_hooks.clone();
      let install_hook = self.actions.install_agent_hook.clone();
      let uninstall_hook = self.actions.uninstall_agent_hook.clone();
      return KeyHandling::Action(Rc::new(move |window, cx| {
        // Agent hooks 行内动作按工具分派，先于通用控件判断。
        if let Some((tool, action)) = form.read(cx).focused_hook_action(window) {
          match action {
            HookAction::Install | HookAction::Repair => install_hook(tool, window, cx),
            HookAction::Uninstall => uninstall_hook(tool, window, cx),
          }
          return;
        }
        // Enter 跟着焦点走：下拉触发器展开、复选框切换、后端单选落值、
        // 重置只重置本页、目录链接打开目录；其余位置仍是应用表单。
        match form.read(cx).focused_control(window) {
          Some(SettingsControl::Dropdown(field)) => {
            form.update(cx, |form, cx| form.toggle_dropdown(field, cx));
          }
          Some(SettingsControl::Ligatures) => {
            form.update(cx, |form, cx| form.toggle_ligatures(cx));
          }
          Some(SettingsControl::OptionAsAlt) => {
            #[cfg(target_os = "macos")]
            form.update(cx, |form, cx| form.toggle_option_as_alt(cx));
          }
          Some(SettingsControl::RestoreScrollback) => {
            form.update(cx, |form, cx| form.toggle_restore_scrollback(cx));
          }
          Some(SettingsControl::RestoreAgentSessions) => {
            form.update(cx, |form, cx| form.toggle_restore_agent_sessions(cx));
          }
          Some(SettingsControl::PowershellCwd) => {
            #[cfg(windows)]
            form.update(cx, |form, cx| form.toggle_powershell_cwd_integration(cx));
          }
          Some(SettingsControl::TraceLog) => {
            form.update(cx, |form, cx| form.toggle_trace_log(cx));
          }
          Some(SettingsControl::Backend(backend)) => {
            form.update(cx, |form, cx| form.pick_backend(backend, cx));
          }
          Some(SettingsControl::ResetSection) => {
            form.update(cx, |form, cx| form.reset_section(cx));
          }
          Some(SettingsControl::ScrollbackDir) => open_scrollback_dir(window, cx),
          Some(SettingsControl::DiagnosticsDir) => open_diag_dir(window, cx),
          Some(SettingsControl::InstallAllHooks) => install_all(window, cx),
          Some(SettingsControl::UninstallAllHooks) => uninstall_all(window, cx),
          None => apply(window, cx),
        }
      }));
    }
    zhimaterm_ui::overlay::default_key_action(key)
  }

  fn focus_ring(&self, cx: &App) -> Vec<FocusHandle> {
    self.form.read(cx).focus_ring(cx)
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }

  fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
    self
  }
}

/// 下拉里显示的名字：系统默认界面字体用中文标注，其余原样。
fn font_display_name(name: &str) -> &str {
  if name == font::SYSTEM_UI_FONT {
    "系统默认"
  } else {
    name
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::settings::test_paths;
  use std::cell::RefCell;
  use std::path::Path;

  /// 合成候选：字体不依赖系统环境；Shell 走 validate 查真实文件系统，
  /// 取本平台必然存在的路径（见 settings::test_paths）。
  fn lists() -> CandidateLists {
    CandidateLists {
      terminal_fonts: vec!["Mono A".to_owned(), "Mono B".to_owned()],
      ui_fonts: vec![font::SYSTEM_UI_FONT.to_owned(), "Sans B".to_owned()],
      shells: vec![test_paths::shell(), test_paths::alt_shell()],
      editors: vec!["vscode".to_owned()],
    }
  }

  /// 家族名不匹配候选：落第 0 项，正好覆盖回退分支；其余值取与默认不同的
  /// 具体值，断言往返才有区分度。
  fn effective() -> SettingsValues {
    SettingsValues {
      font_family: "Mono B".to_owned(),
      font_size: 13.5,
      font_ligatures: false,
      font_features: "ss01 1".to_owned(),
      ui_font_family: Some("Sans B".to_owned()),
      ui_font_size: 13.0,
      scrolling_history: 5_000,
      local_shell: Some(test_paths::alt_shell()),
      local_workdir: None,
      terminal_backend: BackendKind::Alacritty,
      option_as_alt: true,
      text_editor: Some("vscode".to_owned()),
      // 取与默认（关）不同的值，往返才有区分度
      restore_scrollback: true,
      restore_agent_sessions: true,
      powershell_cwd_integration: false,
      trace_log: true,
      // 与默认不同的值，往返才有区分度
      minimum_contrast: 4.5,
      padding_color: PaddingColorMode::ExtendAlways,
    }
  }

  /// 应用按钮高亮：打开时与基线一致；改字段后变脏；应用成功后基线推进，
  /// 按钮回到不高亮。
  #[gpui::test]
  fn apply_is_highlighted_only_while_the_form_differs_from_the_baseline(cx: &mut gpui::TestAppContext) {
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    assert!(
      !cx.update(|cx| form.read(cx).is_dirty(cx)),
      "打开即等于基线，应用按钮不高亮"
    );

    form.update(cx, |form, cx| {
      form.history.update(cx, |input, cx| input.set_text("20000", cx));
    });
    assert!(
      cx.update(|cx| form.read(cx).is_dirty(cx)),
      "改字段后有未应用改动，应用按钮高亮"
    );

    form.update(cx, |form, cx| {
      let edited = form.edited_settings(cx).expect("改动应通过校验");
      form.mark_applied(edited, cx);
    });
    assert!(
      !cx.update(|cx| form.read(cx).is_dirty(cx)),
      "应用成功后基线推进，应用按钮不再高亮"
    );
  }

  /// 文本输入变化要让表单实体通知一次：动作区读表单算「应用」高亮，不通知
  /// 就只在切换分类/点别处时才重画。
  #[gpui::test]
  fn typing_notifies_the_form_so_the_apply_button_can_follow(cx: &mut gpui::TestAppContext) {
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let notified = Rc::new(Cell::new(false));
    let flag = notified.clone();
    cx.update(|cx| {
      cx.observe(&form, move |_, _| flag.set(true)).detach();
    });
    form.update(cx, |form, cx| {
      form.history.update(cx, |input, cx| input.set_text("20000", cx));
    });
    cx.run_until_parked();
    assert!(notified.get(), "输入变化应通知表单，应用按钮才能跟着变高亮");
  }

  /// 开关说明固定三行（ADR-071 修订）：功能描述 / 功能开 / 功能关闭。三段
  /// 分开传、拼接只有一处，新增开关照这个结构填就不会跑偏。
  #[test]
  fn toggle_hints_put_the_summary_and_each_state_on_its_own_line() {
    assert_eq!(
      ToggleHint {
        summary: "重开应用时，本地会话接着上次的终端内容显示",
        on: "续接上次回滚，带「上次会话结束于」分界行",
        off: "立即停止记录并清空目录，新会话也不恢复",
      }
      .text(),
      "重开应用时，本地会话接着上次的终端内容显示\n\
       功能开：续接上次回滚，带「上次会话结束于」分界行\n\
       功能关闭：立即停止记录并清空目录，新会话也不恢复"
    );
  }

  /// 预填往返：打开时的生效值经表单原样走回出口；家族与 Shell 经候选
  /// 下标解析。
  #[gpui::test]
  fn edited_settings_round_trips_the_open_time_values(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      let edited = form.read(cx).edited_settings(cx).expect("生效值应通过校验");
      assert_eq!(edited.font_size, 13.5);
      assert_eq!(edited.ui_font_size, 13.0);
      assert_eq!(edited.scrolling_history, 5_000);
      assert_eq!(edited.local_shell.as_deref(), Some(test_paths::alt_shell().as_str()));
      assert_eq!(edited.local_workdir, None);
      assert!(edited.option_as_alt);
      // 关闭后恢复会话内容随表单往返（ADR-039）
      assert!(edited.restore_scrollback);
      // 编辑器档位经候选下标往返（ADR-055）
      assert_eq!(edited.text_editor.as_deref(), Some("vscode"));
      // 连字与字体特性原样往返（ADR-059）
      assert!(!edited.font_ligatures);
      assert_eq!(edited.font_features, "ss01 1");
      assert_eq!(edited.font_feature_pairs(), vec![("ss01".to_owned(), 1)]);
      let form = form.read(cx);
      assert_eq!(edited.font_family, "Mono B");
      assert_eq!(edited.ui_font_family.as_deref(), Some("Sans B"));
      assert_eq!(form.terminal.selected, 1);
      assert_eq!(form.shell.selected, 2);
      assert_eq!(form.editor.selected, 1, "档位 id 在探测候选里选档位项");
    });
  }

  /// 家族不在候选里（被卸载）：预填回落第一项，出口仍是候选内的合法值。
  #[gpui::test]
  fn an_uninstalled_font_falls_back_to_the_first_candidate(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let current = SettingsValues {
        font_family: "Gone Font".to_owned(),
        ui_font_family: Some("Gone UI".to_owned()),
        ..effective()
      };
      let form = cx.new(|cx| SettingsForm::new(lists(), current, cx));
      let form = form.read(cx);
      assert_eq!(form.terminal.selected, 0);
      assert_eq!(form.interface.selected, 0);
      let edited = form.edited_settings(cx).expect("回落值应通过校验");
      assert_eq!(edited.font_family, "Mono A");
      assert_eq!(edited.ui_font_family, None);
    });
  }

  /// 带分类的校验错误（断言用）。
  fn error_at(section: SettingsSection, message: &str) -> SettingsError {
    SettingsError {
      section,
      message: message.to_owned(),
    }
  }

  /// 校验错误按左栏顺序停在第一处（基本 → 终端 → 会话），文案可直接展示，
  /// 并带上出错字段所在的分类（ADR-071）。
  #[gpui::test]
  fn edited_settings_stops_at_the_first_failure_and_names_its_section(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      // 基本页在前：界面字号与终端字号同时无效，先报基本页
      form.update(cx, |form, cx| {
        form.ui_size.update(cx, |input, cx| input.set_text("abc", cx));
        form.size.update(cx, |input, cx| input.set_text("abc", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        error_at(SettingsSection::Basic, "界面字号需为数字")
      );
      form.update(cx, |form, cx| {
        form.ui_size.update(cx, |input, cx| input.set_text("13", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        error_at(SettingsSection::Terminal, "字号需为数字")
      );
      // 终端页与会话页同时出错：终端在前，先报它
      form.update(cx, |form, cx| {
        form.size.update(cx, |input, cx| input.set_text("13", cx));
        form.history.update(cx, |input, cx| input.set_text("-1", cx));
        form.workdir.update(cx, |input, cx| input.set_text("tmp", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        error_at(SettingsSection::Terminal, "滚动历史需为整数行数")
      );
      form.update(cx, |form, cx| {
        form.history.update(cx, |input, cx| input.set_text("5000", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        error_at(SettingsSection::Session, "工作目录必须是绝对路径：tmp")
      );
      form.update(cx, |form, cx| {
        form.workdir.update(cx, |input, cx| input.set_text("", cx));
        form.features.update(cx, |input, cx| input.set_text("calt 0", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        error_at(
          SettingsSection::Terminal,
          "连字由「连字」开关控制，字体特性里不要再写 calt"
        ),
        "calt 由连字开关独占（ADR-059）"
      );
      form.update(cx, |form, cx| {
        form.features.update(cx, |input, cx| input.set_text("bad input", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        error_at(SettingsSection::Terminal, "字体特性 tag 必须是 4 位字母数字：bad")
      );
    });
  }

  /// 合成用的 home：路径形态随平台（用户名统一 tester）。
  fn tester_home() -> &'static Path {
    if cfg!(windows) {
      Path::new(r"C:\Users\tester")
    } else {
      Path::new("/Users/tester")
    }
  }

  /// home 之外的配置文件路径：不缩写、原样显示。
  fn foreign_hook_config() -> &'static Path {
    if cfg!(windows) {
      Path::new(r"D:\agent\config.json")
    } else {
      Path::new("/srv/agent/config.json")
    }
  }

  /// 四个工具各一种安装状态的合成扫描结果：路径两个在 home 下、一个在 home
  /// 之外、一个定位失败（空路径）。
  fn hook_statuses(home: &Path) -> Vec<HookIntegrationStatus> {
    vec![
      HookIntegrationStatus {
        tool: AgentHookTool::Claude,
        state: HookInstallState::NotInstalled,
        path: home.join(".claude").join("settings.json"),
      },
      HookIntegrationStatus {
        tool: AgentHookTool::Codex,
        state: HookInstallState::Installed,
        path: home.join(".codex").join("hooks.json"),
      },
      HookIntegrationStatus {
        tool: AgentHookTool::Grok,
        state: HookInstallState::Partial {
          missing: vec!["SessionEnd"],
        },
        path: foreign_hook_config().to_path_buf(),
      },
      HookIntegrationStatus {
        tool: AgentHookTool::Opencode,
        state: HookInstallState::Conflict("不是 JSON 对象".to_owned()),
        path: PathBuf::new(),
      },
    ]
  }

  /// 四种安装状态各折算成一组「标签 + 色调 + 动作」（ADR-071）：没装给「安装」，
  /// 装好给「卸载」，装坏给「修复」与「卸载」并带上原因；没检测到只标注不隐藏；
  /// 路径把 home 前缀缩写成 `~`。
  #[test]
  fn install_states_map_to_labels_tones_and_actions() {
    let home = tester_home();
    let sep = std::path::MAIN_SEPARATOR;
    let rows = hook_rows(
      &hook_statuses(home),
      &[AgentHookTool::Claude, AgentHookTool::Grok],
      Some(home),
    );
    let [claude, codex, grok, opencode] = rows.as_slice() else {
      panic!("一个工具一行，共四行");
    };

    assert_eq!(claude.tone, StatusTone::Neutral);
    assert_eq!(claude.actions, &[HookAction::Install][..]);
    assert_eq!(
      claude.path,
      format!("~{sep}.claude{sep}settings.json"),
      "home 下的路径把前缀缩写成 ~"
    );
    assert!(claude.detected);

    assert_eq!(codex.tone, StatusTone::Success);
    assert_eq!(codex.actions, &[HookAction::Uninstall][..]);
    assert_eq!(codex.caveat, None, "装好之后不再提醒信任");
    assert!(!codex.detected);

    assert_eq!(grok.tone, StatusTone::Warn);
    assert_eq!(grok.actions, &[HookAction::Repair, HookAction::Uninstall][..]);
    assert_eq!(grok.detail.as_deref(), Some("缺少 hook 事件：SessionEnd"));
    assert_eq!(
      grok.path,
      foreign_hook_config().display().to_string(),
      "home 之外的路径原样显示"
    );

    assert_eq!(opencode.tone, StatusTone::Danger);
    assert_eq!(opencode.actions, &[HookAction::Repair, HookAction::Uninstall][..]);
    assert_eq!(opencode.detail.as_deref(), Some("不是 JSON 对象"));
    assert_eq!(opencode.path, String::new(), "定位不到配置文件时不给路径");

    // Codex 装完还要在它自己的 /hooks 里信任一次：装好之前（没装、部分安装、
    // 配置冲突）一直提醒；别的工具没有这一步
    for state in [
      HookInstallState::NotInstalled,
      HookInstallState::Partial {
        missing: vec!["SessionStart"],
      },
      HookInstallState::Conflict("冲突".to_owned()),
    ] {
      let statuses = [HookIntegrationStatus {
        tool: AgentHookTool::Codex,
        state,
        path: PathBuf::new(),
      }];
      assert_eq!(
        hook_rows(&statuses, &[], None)[0].caveat,
        Some("安装后还需在 Codex 的 /hooks 里信任")
      );
    }
    assert_eq!(claude.caveat, None);

    // home 拿不到时路径原样显示
    let verbatim = hook_rows(&hook_statuses(home), &[], None);
    assert_eq!(
      verbatim[0].path,
      home.join(".claude").join("settings.json").display().to_string()
    );
  }

  /// 真实扫描在任何机器上都是四个工具各一行、顺序固定（ADR-071）：装没装、
  /// 检测没检测到只改行上的标签与动作，行不增减——页面的骨架不随环境变。
  #[test]
  fn scanning_the_machine_lists_every_tool_in_order() {
    let tools: Vec<AgentHookTool> = scan_agent_hooks().into_iter().map(|row| row.tool).collect();
    assert_eq!(tools, AgentHookTool::ALL.to_vec());
  }

  /// 按分类恢复默认只动本页字段（ADR-071）：分栏后其他页的设置当场看不见，
  /// 不该被这一页上的一次点击改掉。四页各验一遍：本页回到默认，其余页原样。
  #[gpui::test]
  fn resetting_a_section_only_restores_that_sections_fields(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      // Agent hooks 页的恢复总开关拨到与默认相反，才看得出重置有没有越界到
      // 其他页的开关
      let restore_off_defaults = SettingsValues {
        restore_agent_sessions: false,
        restore_scrollback: true,
        ..effective()
      };
      let cases = [
        (
          SettingsSection::Basic,
          effective(),
          SettingsValues {
            // 界面字体落回系统默认（哨兵位）；排查日志开关默认关
            ui_font_family: None,
            ui_font_size: DEFAULT_UI_FONT_SIZE,
            text_editor: None,
            trace_log: false,
            ..effective()
          },
        ),
        (
          SettingsSection::Terminal,
          effective(),
          SettingsValues {
            // 终端字体回落候选第一项；对比度与留白底色也随本页恢复默认
            font_family: "Mono A".to_owned(),
            font_size: font::DEFAULT_FONT_SIZE,
            font_ligatures: true,
            font_features: String::new(),
            scrolling_history: DEFAULT_SCROLLING_HISTORY,
            terminal_backend: BackendKind::default(),
            option_as_alt: false,
            minimum_contrast: 1.0,
            padding_color: PaddingColorMode::Extend,
            ..effective()
          },
        ),
        (
          SettingsSection::Session,
          effective(),
          SettingsValues {
            local_shell: None,
            local_workdir: None,
            powershell_cwd_integration: true,
            restore_scrollback: false,
            ..effective()
          },
        ),
        (
          SettingsSection::AgentHooks,
          restore_off_defaults.clone(),
          SettingsValues {
            restore_agent_sessions: true,
            ..restore_off_defaults
          },
        ),
      ];
      for (section, current, expected) in cases {
        let form = cx.new(|cx| SettingsForm::new(lists(), current, cx));
        form.update(cx, |form, cx| {
          form.select_section(section, cx);
          form.reset_section(cx);
        });
        let edited = form.read(cx).edited_settings(cx).expect("默认值应通过校验");
        assert_eq!(edited, expected, "{section:?} 页恢复默认不得波及其他页");
      }
    });
  }

  /// 左栏行序与下标一致（ADR-071）：元素 id 按下标区分，行序一换下标必须跟着换。
  #[test]
  fn nav_rows_and_their_indices_agree() {
    for (index, section) in SettingsSection::ALL.iter().enumerate() {
      assert_eq!(section.index(), index);
    }
  }

  /// 切分类（ADR-071）：展开的下拉随切走的那一页收起；焦点环只剩左栏导航
  /// 与本页输入框——其他页的输入框已不在树上，句柄失效。
  #[gpui::test]
  fn selecting_a_section_collapses_the_dropdown_and_narrows_the_focus_ring(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      // 打开即落第一类：基本页（ADR-071 其六，含并入的诊断）
      assert_eq!(form.read(cx).section(), SettingsSection::Basic);
      let ring = form.read(cx).focus_ring(cx);
      assert_eq!(
        ring.len(),
        7,
        "基本页 = 左栏 + 界面字体下拉 + 界面字号 + 编辑器下拉 + 排查日志开关 + 目录入口 + 重置"
      );
      assert_eq!(ring[0], form.read(cx).nav_focus(), "左栏导航在环首");
      assert_eq!(
        ring[1],
        form.read(cx).interface_dropdown_focus,
        "界面字体下拉跟在导航后"
      );
      assert_eq!(ring[4], form.read(cx).trace_log_focus, "排查日志开关排在编辑器之后");
      // 编辑器选「自定义…」后路径输入框才进环
      form.update(cx, |form, cx| form.pick(DropdownField::Editor, 2, cx));
      let ring = form.read(cx).focus_ring(cx);
      assert_eq!(ring.len(), 8);
      assert_eq!(ring[4], form.read(cx).custom_editor.read(cx).focus_handle());

      form.update(cx, |form, cx| {
        form.toggle_dropdown(DropdownField::Interface, cx);
        assert!(form.dropdown_open());
        form.select_section(SettingsSection::Terminal, cx);
        assert!(!form.dropdown_open(), "下拉属于切走的那一页");
      });
      // 终端页新增最小对比度输入框与留白底色下拉后，环多两项
      let terminal_base = 11 + usize::from(cfg!(target_os = "macos"));
      let ring = form.read(cx).focus_ring(cx);
      assert_eq!(
        ring.len(),
        terminal_base,
        "终端页 = 左栏 + 终端字体下拉 + 终端字号 + 连字 + 字体特性 + 两个后端 + 滚动历史 + 对比度 + 留白底色 + ⌥（macOS）+ 重置"
      );
      assert_eq!(
        ring[7],
        form.read(cx).history.read(cx).focus_handle(),
        "滚动历史排在字体字段之后"
      );
      assert_eq!(
        ring[9],
        form.read(cx).padding_dropdown_focus,
        "留白底色下拉排在对比度之后"
      );
      assert!(
        !ring.contains(&form.read(cx).ui_size.read(cx).focus_handle()),
        "基本页的输入框不在终端页的环里"
      );

      form.update(cx, |form, cx| form.select_section(SettingsSection::Session, cx));
      let ring = form.read(cx).focus_ring(cx);
      // PowerShell cwd 同步开关只在 Windows 渲染（ADR-070），排在工作目录之后
      let session_base = 6 + usize::from(cfg!(windows));
      assert_eq!(
        ring.len(),
        session_base,
        "会话页 = 左栏 + Shell 下拉 + 工作目录 + cwd 同步开关（仅 Windows）+ 恢复开关 + 目录入口 + 重置"
      );
      assert_eq!(ring[2], form.read(cx).workdir.read(cx).focus_handle());
      // Shell 选「自定义…」：路径框排在 Shell 行与工作目录之间
      form.update(cx, |form, cx| form.pick(DropdownField::Shell, 3, cx));
      let ring = form.read(cx).focus_ring(cx);
      assert_eq!(ring.len(), session_base + 1);
      assert_eq!(ring[2], form.read(cx).custom_shell.read(cx).focus_handle());

      form.update(cx, |form, cx| form.select_section(SettingsSection::AgentHooks, cx));
      let hook_actions: usize = form.read(cx).agent_hooks.iter().map(|row| row.actions.len()).sum();
      assert_eq!(
        form.read(cx).focus_ring(cx).len(),
        5 + hook_actions,
        "AI 页 = 左栏 + 恢复总开关 + 安装全部 + 卸载全部 + 各工具动作 + 重置"
      );
    });
  }

  /// Enter 按焦点分派（ADR-072）：下拉、复选框、后端单选都能从焦点句柄
  /// 认出来，模态的 Enter 不会一律应用表单。
  #[gpui::test]
  fn focused_control_maps_dropdown_checkbox_and_backend_handles(cx: &mut gpui::TestAppContext) {
    struct Empty;
    impl gpui::Render for Empty {
      fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div()
      }
    }

    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let (interface, ligatures, backend) = form.read_with(cx, |form, _| {
      (
        form.interface_dropdown_focus.clone(),
        form.ligatures_focus.clone(),
        form.alacritty_focus.clone(),
      )
    });
    let window = cx.add_window(|_, _| Empty);
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
      window.focus(&interface, cx);
      assert_eq!(
        form.read(cx).focused_control(window),
        Some(SettingsControl::Dropdown(DropdownField::Interface))
      );
      window.focus(&ligatures, cx);
      assert_eq!(form.read(cx).focused_control(window), Some(SettingsControl::Ligatures));
      window.focus(&backend, cx);
      assert_eq!(
        form.read(cx).focused_control(window),
        Some(SettingsControl::Backend(BackendKind::Alacritty))
      );
    });
  }

  /// 左栏持焦时 ↑/↓ 沿行序循环换分类（ADR-071）。
  #[gpui::test]
  fn moving_the_section_cycles_through_the_nav(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      form.update(cx, |form, cx| {
        form.move_section(1, cx);
        assert_eq!(form.section(), SettingsSection::Terminal, "↓ 沿行序往下换页");
        form.move_section(1, cx);
        form.move_section(1, cx);
        assert_eq!(form.section(), SettingsSection::AgentHooks, "末尾是 AI 页");
        form.move_section(1, cx);
        assert_eq!(form.section(), SettingsSection::Basic, "末尾往下绕回第一类");
        form.move_section(-1, cx);
        assert_eq!(form.section(), SettingsSection::AgentHooks, "第一类往上绕到末尾");
      });
    });
  }

  /// 校验失败跳到出错字段所在的分类，与字段无关的失败留在当前页（ADR-071）；
  /// 跳页时一并收起下拉。
  #[gpui::test]
  fn failing_switches_section_only_for_field_errors(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      form.update(cx, |form, cx| {
        form.select_section(SettingsSection::Basic, cx);
        form.toggle_dropdown(DropdownField::Interface, cx);
        assert!(
          form.fail(error_at(SettingsSection::Session, "工作目录必须是绝对路径：tmp"), cx),
          "分类变了要告知调用方把焦点挪回作用域根"
        );
        assert_eq!(form.section(), SettingsSection::Session);
        assert!(!form.dropdown_open(), "下拉属于切走的那一页");
        assert_eq!(form.error.as_deref(), Some("工作目录必须是绝对路径：tmp"));
        assert!(
          !form.fail(error_at(SettingsSection::Session, "Shell 不存在或不是文件：x"), cx),
          "同一页再失败不换页"
        );
        form.select_section(SettingsSection::Basic, cx);
        form.fail_global("已应用，但保存失败".to_owned(), cx);
        assert_eq!(form.section(), SettingsSection::Basic, "与字段无关的错误不换页");
        assert_eq!(form.error.as_deref(), Some("已应用，但保存失败"));
        // 重置本页清掉上一轮的错误结论
        form.reset_section(cx);
        assert_eq!(form.error, None);
      });
    });
  }

  /// 下拉互斥：展开一个收起其他；再点自己收起；选中即收起全部。
  #[gpui::test]
  fn dropdowns_are_exclusive_and_picking_closes_them(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      form.update(cx, |form, cx| {
        form.toggle_dropdown(DropdownField::Terminal, cx);
        assert!(form.dropdown_open());
        form.toggle_dropdown(DropdownField::Interface, cx);
        assert!(!form.is_open(DropdownField::Terminal) && form.is_open(DropdownField::Interface));
        form.toggle_dropdown(DropdownField::Interface, cx);
        assert!(!form.dropdown_open(), "再点自己收起");
      });
    });
  }

  /// 终端核心图标单选（ADR-060）：点击即改表单值，经 edited_settings 折算。
  #[gpui::test]
  fn picking_backend_records_the_choice(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      form.update(cx, |form, cx| {
        assert_eq!(form.terminal_backend, BackendKind::Alacritty, "预填当前值");
        form.pick_backend(BackendKind::Ghostty, cx);
        assert_eq!(form.terminal_backend, BackendKind::Ghostty);
      });
      let edited = form.update(cx, |form, cx| form.edited_settings(cx)).unwrap();
      assert_eq!(edited.terminal_backend, BackendKind::Ghostty);
    });
  }

  /// Shell 选择的三态与下拉下标互相映射：系统默认 0、候选 i+1、自定义末位。
  #[test]
  fn shell_choice_maps_between_labels_and_paths() {
    let shells = vec!["/bin/sh".to_owned(), "/bin/zsh".to_owned()];
    assert_eq!(
      resolve_shell_choice(&shells, None),
      (RegistryChoice::Default, String::new())
    );
    assert_eq!(
      resolve_shell_choice(&shells, Some("/bin/zsh")),
      (RegistryChoice::Candidate(1), String::new())
    );
    assert_eq!(
      resolve_shell_choice(&shells, Some("/opt/fish")),
      (RegistryChoice::Custom, "/opt/fish".to_owned())
    );
    assert_eq!(RegistryChoice::Default.index(2), 0);
    assert_eq!(RegistryChoice::Candidate(1).index(2), 2);
    assert_eq!(RegistryChoice::Custom.index(2), 3);
    assert_eq!(RegistryChoice::from_index(0, 2), RegistryChoice::Default);
    assert_eq!(RegistryChoice::from_index(2, 2), RegistryChoice::Candidate(1));
    assert_eq!(RegistryChoice::from_index(3, 2), RegistryChoice::Custom);
  }

  /// 静止点击回归：按下选项到松开之间没有任何 mousemove，拖选自动滚动泵
  /// 不得武装——滚动偏移不动、高亮停在按下项、松开选中按下的行。曾经
  /// press 不记按下位置，drag_pos 停在初始 (0,0)，泵误判「指针在视口上方」
  /// 逐帧上滚，点击变成「列表滚一段、选中漂移后的错行」。
  #[gpui::test]
  fn a_still_click_picks_the_pressed_row_without_drag_scrolling(cx: &mut gpui::TestAppContext) {
    struct Harness {
      form: Entity<SettingsForm>,
    }

    // 与 OverlayHost::render 同构的最小外壳：卡片与 floaters 挂同一根，
    // 浮层的 absolute 定位因此落在窗口坐标系上，与生产一致
    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let modal = SettingsModal {
          form: self.form.clone(),
          actions: ModalActions {
            apply: Rc::new(|_, _| {}),
            open_file: Rc::new(|_, _| {}),
            open_scrollback_dir: Rc::new(|_, _| {}),
            open_diag_dir: Rc::new(|_, _| {}),
            install_agent_hooks: Rc::new(|_, _| {}),
            uninstall_agent_hooks: Rc::new(|_, _| {}),
            install_agent_hook: Rc::new(|_, _, _| {}),
            uninstall_agent_hook: Rc::new(|_, _, _| {}),
            cancel: Rc::new(|_, _| {}),
          },
          error_banner: None,
          scrollback_dir: None,
          diag_dir: None,
        };
        let mut root = div()
          .id("settings-harness")
          .size_full()
          .relative()
          .child(modal.card(window, cx));
        for floater in modal.floaters(window, cx) {
          root = root.child(floater);
        }
        root
      }
    }

    // 候选多于浮层容量（200px 上限约露 8 行）且选中项靠中：居中落位后
    // 视口上方有真实滚动余量，泵若被误武装才滚得动
    let mut lists = lists();
    lists.terminal_fonts = (0..12).map(|index| format!("Mono {index}")).collect();
    let candidate_count = lists.terminal_fonts.len();
    let current = SettingsValues {
      font_family: "Mono 6".to_owned(),
      ..effective()
    };

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists, current, cx));
    // 终端字体下拉在终端页：先切过去，选择框才有 bounds（ADR-071 其六）
    cx.update(|cx| {
      form.update(cx, |form, cx| form.select_section(SettingsSection::Terminal, cx));
    });
    let window = cx.add_window(|_, _| Harness { form: form.clone() });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);

    // 首帧画出卡片，选择框 bounds 记入槽位；点选择框展开下拉
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let anchor = cx.update(|_, cx| form.read(cx).terminal.bounds.get().center());
    cx.simulate_click(anchor, gpui::Modifiers::default());
    assert!(
      cx.update(|_, cx| form.read(cx).is_open(DropdownField::Terminal)),
      "点选择框应展开下拉"
    );

    // 居中在 on_next_frame 回调里应用，测试没有平台帧循环，手动泵两轮：
    // 第一轮渲染浮层并排定位回调，第二轮应用居中并画出偏移
    for _ in 0..2 {
      cx.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
      });
    }

    // 挑一个居中后画在视口内、又不是选中项的候选行作点击目标
    let (pressed, target) = cx.update(|_, cx| {
      let form = form.read(cx);
      let scroll = &form.dropdown_scroll;
      let viewport = scroll.bounds();
      assert!(scroll.offset().y < px(0.), "选中项居中后视口上方应有滚动余量");
      let painted_center = |index: usize| {
        let bounds = scroll.bounds_for_item(index).expect("候选行已布局");
        gpui::point(viewport.center().x, bounds.center().y + scroll.offset().y)
      };
      let index = (1..candidate_count)
        .find(|index| {
          *index != form.terminal.selected && {
            let y = painted_center(*index).y;
            y > viewport.top() && y < viewport.bottom()
          }
        })
        .expect("视口内应存在可点的非选中行");
      (index, painted_center(index))
    });

    let offset_before = cx.update(|_, cx| form.read(cx).dropdown_scroll.offset().y);

    // 按下后不再派发任何 mousemove（静止点击），帧循环跑几轮：泵若被
    // 误武装，这几轮就是它的发作机会
    cx.simulate_mouse_down(target, gpui::MouseButton::Left, gpui::Modifiers::default());
    for _ in 0..4 {
      cx.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
      });
    }

    assert_eq!(
      cx.update(|_, cx| form.read(cx).dropdown_scroll.offset().y),
      offset_before,
      "静止点击不得触发拖选自动滚动"
    );
    assert_eq!(
      cx.update(|_, cx| form.read(cx).highlight),
      Some(pressed),
      "高亮必须停在按下项"
    );

    // 松开：拾取按下的那一行，下拉收起
    cx.simulate_mouse_up(target, gpui::MouseButton::Left, gpui::Modifiers::default());
    assert_eq!(
      cx.update(|_, cx| form.read(cx).terminal.selected),
      pressed,
      "静止点击必须选中按下的那一行"
    );
    assert!(!cx.update(|_, cx| form.read(cx).dropdown_open()), "拾取后下拉收起");
  }

  /// 设置模态的渲染级验收（ADR-039/055/059/060/069/071）：左栏四行在场、一次
  /// 只画一个分类、各页的开关与目录行在自己的页上在场，说明不铺开——页面标题
  /// 与各字段标签之后是说明按钮；「打开设置文件」按钮与目录路径点击后真的回
  /// 外壳动作（不是死按钮）。
  #[gpui::test]
  fn the_settings_modal_renders_the_new_controls_and_the_open_buttons(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;

    struct Harness {
      form: Entity<SettingsForm>,
      /// 「打开设置文件」被点了几次：动作确实回到外壳
      opened: Rc<Cell<usize>>,
      /// 目录路径被点了几次
      opened_dir: Rc<Cell<usize>>,
      /// 诊断目录路径被点了几次
      opened_diag_dir: Rc<Cell<usize>>,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let opened = self.opened.clone();
        let opened_dir = self.opened_dir.clone();
        let opened_diag_dir = self.opened_diag_dir.clone();
        let modal = SettingsModal {
          form: self.form.clone(),
          actions: ModalActions {
            apply: Rc::new(|_, _| {}),
            open_file: Rc::new(move |_, _| opened.set(opened.get() + 1)),
            open_scrollback_dir: Rc::new(move |_, _| opened_dir.set(opened_dir.get() + 1)),
            open_diag_dir: Rc::new(move |_, _| opened_diag_dir.set(opened_diag_dir.get() + 1)),
            install_agent_hooks: Rc::new(|_, _| {}),
            uninstall_agent_hooks: Rc::new(|_, _| {}),
            install_agent_hook: Rc::new(|_, _, _| {}),
            uninstall_agent_hook: Rc::new(|_, _, _| {}),
            cancel: Rc::new(|_, _| {}),
          },
          error_banner: None,
          scrollback_dir: Some(std::env::temp_dir()),
          diag_dir: Some(std::env::temp_dir()),
        };
        div()
          .id("settings-harness")
          .size_full()
          .relative()
          .child(modal.card(window, cx))
      }
    }

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let opened = Rc::new(Cell::new(0usize));
    let opened_dir = Rc::new(Cell::new(0usize));
    let opened_diag_dir = Rc::new(Cell::new(0usize));
    let window = cx.add_window(|_, _| Harness {
      form: form.clone(),
      opened: opened.clone(),
      opened_dir: opened_dir.clone(),
      opened_diag_dir: opened_diag_dir.clone(),
    });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    // 窗口拉高到能装下最高的一页（AI 页：开关 + 四行工具）：被内容区
    // 滚动裁掉的控件画不进 rendered frame（debug_bounds 拿不到）
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 打开即落基本页（ADR-071 其六）：左栏四行在场，本页的界面字体与诊断
    // 开关在场，其他页的控件不在场——一次只画一个分类
    const NAV_ROWS: [&str; 4] = ["settings-nav-0", "settings-nav-1", "settings-nav-2", "settings-nav-3"];
    for id in NAV_ROWS {
      assert!(cx.debug_bounds(id).is_some(), "左栏 {id} 行要渲染出来");
    }
    assert!(
      cx.debug_bounds("ui-size-info").is_some(),
      "界面字号说明要渲染在基本页（界面字体行在场）"
    );
    assert!(
      cx.debug_bounds("toggle-trace-log").is_some(),
      "排查日志开关要渲染在基本页（ADR-075）"
    );
    assert!(cx.debug_bounds("toggle-ligatures").is_none(), "连字开关不该画在基本页");
    assert!(
      cx.debug_bounds("toggle-restore-agent-sessions").is_none(),
      "AI 页的控件不该画在基本页"
    );
    // 说明不铺开（ADR-071 修订）：页面标题后有说明按钮，带说明的字段在
    // 标签后——标签自己只剩名字
    let shown = |cx: &mut gpui::VisualTestContext, id: &'static str| cx.debug_bounds(id).is_some();
    for id in [
      "settings-page-info",
      "ui-size-info",
      "toggle-trace-log-info",
      "diag-dir-info",
    ] {
      assert!(shown(&mut cx, id), "基本页的说明按钮 {id} 要渲染出来");
    }
    // 界面字体行在前，诊断的开关与目录殿后
    let ui_size = cx.debug_bounds("ui-size-info").expect("界面字号说明已渲染");
    let trace = cx.debug_bounds("toggle-trace-log").expect("排查日志开关已渲染");
    assert!(
      ui_size.origin.y < trace.origin.y,
      "界面字体行要排在排查日志开关之前（实得 ui {:?}，trace {:?}）",
      ui_size.origin,
      trace.origin
    );
    let diag_dir = cx.debug_bounds("open-diag-dir").expect("诊断目录路径已渲染");
    assert!(
      trace.origin.y < diag_dir.origin.y,
      "排查日志开关要排在诊断目录之前（实得 trace {:?}，dir {:?}）",
      trace.origin,
      diag_dir.origin
    );
    assert!(
      cx.debug_bounds("open-scrollback-dir").is_none(),
      "回滚目录行不该画在基本页"
    );
    // 诊断目录路径在场：点它真的回外壳动作，不是死链接
    let diag_path = cx.debug_bounds("open-diag-dir").expect("诊断目录路径已渲染");
    cx.simulate_click(diag_path.center(), gpui::Modifiers::default());
    assert_eq!(opened_diag_dir.get(), 1, "点诊断目录路径应回外壳动作");

    // 点左栏的一行切到那一页：终端页的连字开关与终端核心在场
    let row = cx.debug_bounds("settings-nav-1").expect("左栏终端行已渲染");
    cx.simulate_click(row.center(), gpui::Modifiers::default());
    assert_eq!(
      cx.update(|_, cx| form.read(cx).section()),
      SettingsSection::Terminal,
      "点左栏的一行要切到那一页"
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
      cx.debug_bounds("toggle-ligatures").is_some(),
      "连字开关要渲染在终端页（ADR-059）"
    );
    assert!(
      cx.debug_bounds("backend-alacritty").is_some(),
      "终端核心要渲染在终端页（ADR-060）"
    );
    assert!(
      cx.debug_bounds("toggle-trace-log").is_none(),
      "排查日志开关不该画在终端页"
    );
    for id in [
      "settings-page-info",
      "size-info",
      "toggle-ligatures-info",
      "features-info",
      "backend-info",
      "history-info",
    ] {
      assert!(shown(&mut cx, id), "终端页的说明按钮 {id} 要渲染出来");
    }
    // 字体行在前（改得最勤），终端核心之后是滚动历史
    let size_info = cx.debug_bounds("size-info").expect("终端字号说明已渲染");
    let backend = cx.debug_bounds("backend-alacritty").expect("终端核心选择器已渲染");
    assert!(
      size_info.origin.y < backend.origin.y,
      "字体行要排在终端核心之前（实得 size {:?}，backend {:?}）",
      size_info.origin,
      backend.origin
    );
    let history = cx.debug_bounds("history-info").expect("滚动历史说明已渲染");
    assert!(
      backend.origin.y < history.origin.y,
      "终端核心要排在滚动历史行数之前（实得 backend {:?}，history {:?}）",
      backend.origin,
      history.origin
    );
    // 「恢复本页默认」在页尾跟随字段，不再固定在动作区
    let reset = cx.debug_bounds("settings-reset").expect("恢复本页默认已渲染");
    assert!(
      reset.origin.y > backend.origin.y,
      "恢复本页默认应排在字段之后（实得 reset {:?}，backend {:?}）",
      reset.origin,
      backend.origin
    );
    let open_file = cx.debug_bounds("settings-open-file").expect("打开设置文件在动作区");
    assert!(
      reset.origin.y < open_file.origin.y,
      "恢复本页默认应在页面内容里，不在动作区（实得 reset {:?}，open {:?}）",
      reset.origin,
      open_file.origin
    );

    // 点左栏的一行切到那一页：会话页含 Shell、工作目录（Windows 上另有
    // PowerShell 同步开关，ADR-070）与并入的会话记录（ADR-039）
    let row = cx.debug_bounds("settings-nav-2").expect("左栏会话行已渲染");
    cx.simulate_click(row.center(), gpui::Modifiers::default());
    assert_eq!(
      cx.update(|_, cx| form.read(cx).section()),
      SettingsSection::Session,
      "点左栏的一行要切到那一页"
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
      cx.debug_bounds("toggle-ligatures").is_none(),
      "离开终端页后连字开关不再渲染"
    );
    assert!(
      cx.debug_bounds("toggle-restore-scrollback").is_some(),
      "关闭后恢复会话内容的开关要渲染出来"
    );
    #[cfg(windows)]
    assert!(
      cx.debug_bounds("toggle-powershell-cwd-integration").is_some(),
      "PowerShell cwd 集成开关要渲染在会话页"
    );
    assert!(
      cx.debug_bounds("open-scrollback-dir").is_some(),
      "回滚记录目录路径要渲染出来（可点击打开）"
    );
    assert!(
      cx.debug_bounds("toggle-restore-agent-sessions").is_none(),
      "Agent 会话恢复开关不该画在会话页"
    );
    assert!(
      cx.debug_bounds("settings-open-file").is_some(),
      "「打开设置文件」按钮要渲染在动作区"
    );
    for id in ["workdir-info", "toggle-restore-scrollback-info", "scrollback-dir-info"] {
      assert!(shown(&mut cx, id), "会话页的说明按钮 {id} 要渲染出来");
    }
    #[cfg(windows)]
    assert!(
      shown(&mut cx, "toggle-powershell-cwd-integration-info"),
      "PowerShell 同步开关的说明按钮要渲染出来"
    );
    // 目录行只在这一页，趁它在场点它：真的回外壳动作，不是死链接
    let dir_path = cx.debug_bounds("open-scrollback-dir").expect("目录路径已渲染");
    cx.simulate_click(dir_path.center(), gpui::Modifiers::default());
    assert_eq!(opened_dir.get(), 1, "点目录路径应回外壳动作");

    // AI 页：恢复开关与四个工具行在场。行不随本机装没装而增减
    // （没检测到的工具也列出来，只是标注），所以这四行在任何机器上都在
    let row = cx.debug_bounds("settings-nav-3").expect("左栏 AI 行已渲染");
    cx.simulate_click(row.center(), gpui::Modifiers::default());
    assert_eq!(
      cx.update(|_, cx| form.read(cx).section()),
      SettingsSection::AgentHooks,
      "点左栏的一行要切到那一页"
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
      cx.debug_bounds("toggle-restore-agent-sessions").is_some(),
      "重启后恢复 Agent 会话的开关要渲染出来"
    );
    for id in [
      "agent-hook-row-claude",
      "agent-hook-row-codex",
      "agent-hook-row-grok",
      "agent-hook-row-opencode",
    ] {
      assert!(cx.debug_bounds(id).is_some(), "工具行 {id} 要渲染出来");
    }
    assert!(
      cx.debug_bounds("open-scrollback-dir").is_none(),
      "离开会话页后目录行不再渲染"
    );
    // 页首提示与页尾说明不再铺开：装 hook 的边界与「未检测到」的含义在
    // 「工具」的说明按钮里，生效时机与恢复限制在页面标题的说明按钮里
    for id in ["toggle-restore-agent-sessions-info", "tools-info"] {
      assert!(shown(&mut cx, id), "AI 页的说明按钮 {id} 要渲染出来");
    }

    // 动作区在每一页都在场：换了页，「打开设置文件」照样回外壳动作
    let button = cx.debug_bounds("settings-open-file").expect("按钮已渲染");
    cx.simulate_click(button.center(), gpui::Modifiers::default());
    assert_eq!(opened.get(), 1, "点「打开设置文件」应回外壳动作");
  }

  /// 只装一张设置模态（空动作）的测试根视图。
  struct CardHarness {
    form: Entity<SettingsForm>,
  }

  impl gpui::Render for CardHarness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
      div()
        .id("settings-harness")
        .size_full()
        .relative()
        .child(quiet_modal(&self.form).card(window, cx))
    }
  }

  /// 一张打开在 `section` 的设置模态（动作全是空操作），窗口 1200×800、已画
  /// 过一帧：悬停类测试要先有命中区。
  fn settings_card(
    cx: &mut gpui::TestAppContext,
    section: SettingsSection,
  ) -> (Entity<SettingsForm>, gpui::VisualTestContext) {
    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    cx.update(|cx| {
      form.update(cx, |form, cx| form.select_section(section, cx));
    });
    let window = cx.add_window(|_, _| CardHarness { form: form.clone() });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (form, cx)
  }

  /// 说明按钮的悬停（ADR-071 修订）：移上去立即出 tooltip——长说明限宽折行，
  /// 落在指针右下、不盖住按钮；移开后消失。显示延迟为 0，不需要推进测试时钟。
  #[gpui::test]
  fn hovering_an_info_hint_shows_a_wrapped_tooltip_until_the_pointer_leaves(cx: &mut gpui::TestAppContext) {
    let (_form, mut cx) = settings_card(cx, SettingsSection::Session);

    let hint = cx
      .debug_bounds("toggle-restore-scrollback-info")
      .expect("勾选行标题后有说明按钮");
    assert!(cx.debug_bounds("tooltip-note").is_none(), "没悬停时不出 tooltip");

    cx.simulate_mouse_move(hint.center(), None, gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let tip = cx.debug_bounds("tooltip-note").expect("移上去立即出说明");
    let rem_size = cx.update(|window, _| window.rem_size());
    let cap = ui_rems(zhimaterm_ui::tooltip::NOTE_MAX_WIDTH).to_pixels(rem_size);
    assert!(
      tip.size.width <= cap + px(1.),
      "长说明限宽折行（实测宽 {:?}，上限 {:?}）",
      tip.size.width,
      cap
    );
    assert!(
      tip.origin.x >= hint.center().x && tip.origin.y >= hint.center().y,
      "tooltip 落在指针右下，不盖住说明按钮：{:?} 对 {:?}",
      tip,
      hint.center()
    );

    // 移开到卡片之外：可悬停的 tooltip 有一段收起延迟，过了就消失
    cx.simulate_mouse_move(gpui::point(px(5.), px(5.)), None, gpui::Modifiers::default());
    cx.executor().advance_clock(std::time::Duration::from_millis(600));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("tooltip-note").is_none(), "移开后 tooltip 消失");
  }

  /// 说明按钮不是动作（ADR-071 修订）：它落在整行可点的勾选行里，点它不翻转
  /// 开关；点行内其他位置照常翻转。
  #[gpui::test]
  fn clicking_an_info_hint_does_not_toggle_its_row(cx: &mut gpui::TestAppContext) {
    let (form, mut cx) = settings_card(cx, SettingsSection::Session);
    let checked = |cx: &mut gpui::VisualTestContext| cx.update(|_, cx| form.read(cx).restore_scrollback);

    let before = checked(&mut cx);
    let hint = cx
      .debug_bounds("toggle-restore-scrollback-info")
      .expect("说明按钮已渲染");
    cx.simulate_click(hint.center(), gpui::Modifiers::default());
    assert_eq!(checked(&mut cx), before, "点说明按钮不得翻转开关");

    let row = cx.debug_bounds("toggle-restore-scrollback").expect("勾选行已渲染");
    // 行占满栏宽，中心落在标题之后的空白处，离说明按钮很远
    cx.simulate_click(row.center(), gpui::Modifiers::default());
    assert_eq!(checked(&mut cx), !before, "点行内其他位置照常翻转");
  }

  /// 渲染级测试用的全空操作外壳动作：只关心「画没画出来」的测试用。
  fn quiet_actions() -> ModalActions {
    ModalActions {
      apply: Rc::new(|_, _| {}),
      open_file: Rc::new(|_, _| {}),
      open_scrollback_dir: Rc::new(|_, _| {}),
      open_diag_dir: Rc::new(|_, _| {}),
      install_agent_hooks: Rc::new(|_, _| {}),
      uninstall_agent_hooks: Rc::new(|_, _| {}),
      install_agent_hook: Rc::new(|_, _, _| {}),
      uninstall_agent_hook: Rc::new(|_, _, _| {}),
      cancel: Rc::new(|_, _| {}),
    }
  }

  /// 渲染级测试用的模态：动作全是空操作。
  fn quiet_modal(form: &Entity<SettingsForm>) -> SettingsModal {
    SettingsModal {
      form: form.clone(),
      actions: quiet_actions(),
      error_banner: None,
      scrollback_dir: None,
      diag_dir: None,
    }
  }

  /// AI 页按状态出动作（ADR-071）：没装只有「安装」，装好只有「卸载」，
  /// 装坏（部分安装、配置冲突）是「修复」与「卸载」；点下去回到对应工具的外壳
  /// 动作。行内容换成合成的四种状态——真实扫描结果随机器而变，断言不了。
  #[gpui::test]
  fn the_agent_hooks_page_offers_the_actions_that_fit_each_state(cx: &mut gpui::TestAppContext) {
    struct Harness {
      form: Entity<SettingsForm>,
      installed: Rc<RefCell<Vec<AgentHookTool>>>,
      uninstalled: Rc<RefCell<Vec<AgentHookTool>>>,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let installed = self.installed.clone();
        let uninstalled = self.uninstalled.clone();
        let modal = SettingsModal {
          form: self.form.clone(),
          actions: ModalActions {
            install_agent_hook: Rc::new(move |tool, _, _| installed.borrow_mut().push(tool)),
            uninstall_agent_hook: Rc::new(move |tool, _, _| uninstalled.borrow_mut().push(tool)),
            ..quiet_actions()
          },
          error_banner: None,
          scrollback_dir: None,
          diag_dir: None,
        };
        div()
          .id("settings-harness")
          .size_full()
          .relative()
          .child(modal.card(window, cx))
      }
    }

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let home = tester_home();
    cx.update(|cx| {
      form.update(cx, |form, cx| {
        form.agent_hooks = hook_rows(&hook_statuses(home), &[AgentHookTool::Claude], Some(home));
        form.select_section(SettingsSection::AgentHooks, cx);
      });
    });
    let installed = Rc::new(RefCell::new(Vec::new()));
    let uninstalled = Rc::new(RefCell::new(Vec::new()));
    let window = cx.add_window(|_, _| Harness {
      form: form.clone(),
      installed: installed.clone(),
      uninstalled: uninstalled.clone(),
    });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    // 窗口拉高到整页都在视口内：被内容区滚动裁掉的控件画不进 rendered frame
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // debug_bounds 只收 'static 的选择器名
    let shown = |cx: &mut gpui::VisualTestContext, id: &'static str| cx.debug_bounds(id).is_some();
    for id in [
      "agent-hook-install-0",
      "agent-hook-uninstall-1",
      "agent-hook-repair-2",
      "agent-hook-uninstall-2",
      "agent-hook-repair-3",
      "agent-hook-uninstall-3",
    ] {
      assert!(shown(&mut cx, id), "{id} 是这个状态下该有的动作");
    }
    assert!(shown(&mut cx, "agent-hooks-installed-count"), "工具行的已装计数在场");
    for id in [
      "agent-hook-uninstall-0",
      "agent-hook-repair-0",
      "agent-hook-install-1",
      "agent-hook-install-2",
      "agent-hook-install-3",
    ] {
      assert!(!shown(&mut cx, id), "{id} 不是这个状态下该有的动作");
    }

    let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
      let button = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} 已渲染"));
      cx.simulate_click(button.center(), gpui::Modifiers::default());
    };
    click(&mut cx, "agent-hook-install-0");
    click(&mut cx, "agent-hook-repair-3");
    click(&mut cx, "agent-hook-uninstall-2");
    assert_eq!(
      *installed.borrow(),
      vec![AgentHookTool::Claude, AgentHookTool::Opencode],
      "安装与修复回同一个外壳动作，各带自己的工具"
    );
    assert_eq!(*uninstalled.borrow(), vec![AgentHookTool::Grok]);
  }

  /// 左栏持焦时的键（ADR-071）：↑/↓ 换分类且被导航接走，其余键照旧冒泡
  /// （Enter/Esc 归模态的键裁决，Tab 归焦点环）。这里只锁接线——焦点落点
  /// 与按键到达要真人过（manual-acceptance）。
  #[gpui::test]
  fn arrow_keys_on_the_nav_move_the_section_and_other_keys_bubble(cx: &mut gpui::TestAppContext) {
    struct Harness {
      form: Entity<SettingsForm>,
      /// 冒泡到卡片之外的键：导航只该接走上下键
      bubbled: Rc<RefCell<Vec<String>>>,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bubbled = self.bubbled.clone();
        let modal = quiet_modal(&self.form);
        let mut root = div()
          .id("settings-harness")
          .size_full()
          .relative()
          .on_key_down(move |event: &KeyDownEvent, _, cx| {
            bubbled.borrow_mut().push(event.keystroke.key.clone());
            cx.stop_propagation();
          })
          .child(modal.card(window, cx));
        for floater in modal.floaters(window, cx) {
          root = root.child(floater);
        }
        root
      }
    }

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let bubbled = Rc::new(RefCell::new(Vec::new()));
    let window = cx.add_window(|_, _| Harness {
      form: form.clone(),
      bubbled: bubbled.clone(),
    });
    // 焦点交给左栏导航（真实使用里由 Tab 环或点击落焦）
    cx.update_window(window.into(), |_, window, cx| {
      form.read(cx).nav_focus().focus(window, cx);
      window.draw(cx).clear(cx);
    })
    .unwrap();

    let section = |cx: &mut gpui::TestAppContext| cx.update(|cx| form.read(cx).section());
    cx.simulate_keystrokes(window.into(), "down down");
    assert_eq!(section(cx), SettingsSection::Session, "↓ 沿行序往下换页");
    cx.simulate_keystrokes(window.into(), "up up");
    assert_eq!(section(cx), SettingsSection::Basic, "↑ 沿行序往上换页");
    cx.simulate_keystrokes(window.into(), "up");
    assert_eq!(section(cx), SettingsSection::AgentHooks, "第一类往上绕到末尾");
    assert_eq!(*bubbled.borrow(), Vec::<String>::new(), "上下键被导航接走，不冒泡");

    cx.simulate_keystrokes(window.into(), "enter escape");
    assert_eq!(
      *bubbled.borrow(),
      vec!["enter".to_owned(), "escape".to_owned()],
      "导航不认的键必须留给冒泡路径"
    );
  }

  /// 卡片的尺寸契约（ADR-071）：最小窗口（main.rs 的 window_min_size）下卡片
  /// 八成窗高，内容区只剩约 165px——左栏四行与动作区仍要全在视口内；常规
  /// 窗口下左栏在右栏左侧，互不重叠。
  #[gpui::test]
  fn the_modal_keeps_the_nav_and_the_actions_on_screen(cx: &mut gpui::TestAppContext) {
    struct Harness {
      form: Entity<SettingsForm>,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
          .id("settings-harness")
          .size_full()
          .relative()
          .child(quiet_modal(&self.form).card(window, cx))
      }
    }

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let window = cx.add_window(|_, _| Harness { form: form.clone() });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);

    cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(320.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    for id in ["settings-nav-0", "settings-nav-1", "settings-nav-2", "settings-nav-3"] {
      let row = cx.debug_bounds(id).unwrap_or_else(|| panic!("最小窗口下 {id} 要可见"));
      assert!(
        row.right() <= px(640.) && row.bottom() <= px(320.),
        "{id} 超出最小窗口：{:?}",
        row
      );
    }
    let actions = cx.debug_bounds("settings-open-file").expect("最小窗口下动作区要可见");
    assert!(actions.bottom() <= px(320.), "动作区被挤出最小窗口：{:?}", actions);

    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let nav = cx.debug_bounds("settings-nav-3").expect("左栏行已渲染");
    let pane = cx.debug_bounds("ui-size-info").expect("右栏字段已渲染");
    assert!(
      nav.right() <= pane.left(),
      "左栏（右缘 {:?}）不得压住右栏（左缘 {:?}）",
      nav.right(),
      pane.left()
    );
  }
}
