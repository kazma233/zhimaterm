//! 设置表单与设置模态：终端字体（等宽候选）、界面字体（全部系统字体）、两个字号、
//! 滚动历史上限（ADR-035）与本地 Shell / 工作目录（ADR-036）。
//!
//! 字体都只能从下拉里选，不提供自由输入——名字敲错会静默回退，界面错字体、
//! 终端错网格。表单只采集选择，生效与持久化由应用层的「应用」动作完成。
//! 交互机制与连接表单同一套（ADR-026）：表单内部交互（下拉、开关、恢复默认）
//! 由渲染层直调表单实体自改、表单自己 notify；外壳经 observe 感知重画，
//! 只有语义动作（应用 / 取消）经 [`ModalActions`] 回调改应用状态。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
  AnyElement, App, Bounds, Context, Entity, FocusHandle, Keystroke, MouseDownEvent, Pixels, Role, Window, div, px,
  relative,
};

use crate::settings::{
  DEFAULT_SCROLLING_HISTORY, MAX_SCROLLING_HISTORY, MAX_UI_FONT_SIZE, MIN_UI_FONT_SIZE, SettingsValues,
  validate_font_features, validate_font_size, validate_local_shell, validate_local_workdir, validate_scrolling_history,
  validate_text_editor, validate_ui_font_size,
};
use zhimaterm_base::font;
use zhimaterm_base::ui::card;
use zhimaterm_base::ui::input::{self, TextInput};
use zhimaterm_base::ui::overlay::{KeyHandling, ModalView, Species};
use zhimaterm_base::ui::panel;
use zhimaterm_base::ui::scrollbar::Scrollbar;
use zhimaterm_base::ui::select;
use zhimaterm_base::ui::select::{plain_select_popover, plain_select_row, select_backdrop, select_popover, select_row};
use zhimaterm_base::ui::{DEFAULT_UI_FONT_SIZE, WindowAction, ui_rems};
use zhimaterm_session::agent_hook::AgentHookTool;
use zhimaterm_session::agent_hook_install::{self, HookInstallState, HookIntegrationStatus};
use zhimaterm_terminal::backend::BackendKind;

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
#[derive(Clone, Copy, PartialEq)]
pub enum DropdownField {
  Terminal,
  Interface,
  Shell,
  /// 文本编辑器档位（ADR-055）：路径点击的打开目标，立即生效。
  Editor,
}

impl DropdownField {
  /// 展开浮层的元素 id（同一时间只存在一个浮层）。
  fn popover_id(self) -> &'static str {
    match self {
      Self::Terminal => "font-select-popover",
      Self::Interface => "ui-font-select-popover",
      Self::Shell => "shell-select-popover",
      Self::Editor => "editor-select-popover",
    }
  }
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

pub struct SettingsForm {
  /// 终端字号
  size: Entity<TextInput>,
  /// 界面字号（rem 根）
  ui_size: Entity<TextInput>,
  /// 滚动历史上限（行数，ADR-035）
  history: Entity<TextInput>,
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
  /// Agent hooks 的逐工具安装状态（ADR-069 修订）：打开设置时读一次，
  /// 安装/卸载后由外壳刷新。
  agent_hooks: Vec<HookIntegrationStatus>,
  /// macOS 上 ⌥ 键当 Alt（ADR-033）。默认关：保持系统原生特殊字符输入。
  option_as_alt: bool,
  /// 可选的等宽字体：打开表单时取一次（系统字体列表不会在运行中变化）
  candidates: Vec<String>,
  /// 可选的界面字体：全部系统字体，第一项是系统默认
  ui_candidates: Vec<String>,
  /// 校验或保存失败的原因：显示在表单底部，不弹窗
  error: Option<String>,
  /// 四个下拉的选中项与锚点
  terminal: DropdownState,
  interface: DropdownState,
  shell: DropdownState,
  editor: DropdownState,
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
    let features = make("字体特性", FONT_FEATURES_PLACEHOLDER, cx);
    let custom_shell = make("自定义 Shell 路径", CUSTOM_SHELL_PLACEHOLDER, cx);
    let custom_editor = make("自定义编辑器路径", CUSTOM_EDITOR_PLACEHOLDER, cx);
    let workdir = make("默认工作目录", "", cx);
    size.update(cx, |input, cx| input.set_text(&current.font_size.to_string(), cx));
    ui_size.update(cx, |input, cx| input.set_text(&current.ui_font_size.to_string(), cx));
    history.update(cx, |input, cx| {
      input.set_text(&current.scrolling_history.to_string(), cx)
    });
    features.update(cx, |input, cx| input.set_text(&current.font_features, cx));
    custom_shell.update(cx, |input, cx| input.set_text(&custom_shell_text, cx));
    custom_editor.update(cx, |input, cx| input.set_text(&custom_editor_text, cx));
    workdir.update(cx, |input, cx| {
      input.set_text(current.local_workdir.as_deref().unwrap_or(""), cx)
    });
    // 后端候选 = 全部后端；图标选择器直接持有值（值域即枚举，无需下标）
    Self {
      size,
      ui_size,
      history,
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
      agent_hooks: agent_hook_install::status_all(),
      option_as_alt: current.option_as_alt,
      candidates,
      ui_candidates,
      error: None,
      terminal: DropdownState::new(font_index),
      interface: DropdownState::new(ui_font_index),
      shell: DropdownState::new(shell_index),
      editor: DropdownState::new(editor_index),
      terminal_backend: current.terminal_backend,
      open: None,
      highlight: None,
      dropdown_scroll: Default::default(),
      dropdown_scrollbar: Scrollbar::new(),
      scroll_centered: false,
      dropdown_dragging: false,
      drag_pos: Default::default(),
    }
  }

  /// 校验并取走表单的全部编辑值；失败返回可直接展示的错误文案
  /// （展示由 [`SettingsForm::fail`] 写到表单底部，不弹窗）。
  pub fn edited_settings(&self, cx: &App) -> Result<SettingsValues, String> {
    // 家族只能从候选列表里选，列表取自已安装字体，无需再校验
    let Some(font_family) = self.candidates.get(self.terminal.selected).cloned() else {
      return Err("没有可选的等宽字体".into());
    };
    let Some(ui_font_family) = self.ui_candidates.get(self.interface.selected).cloned() else {
      return Err("没有可选的系统字体".into());
    };
    // 候选表第一项是系统默认哨兵：值里落成 None，哨兵不参与值传递
    let ui_font_family = (self.interface.selected != 0).then_some(ui_font_family);
    let font_size = validate_font_size(self.size.read(cx).text())?;
    let ui_font_size = validate_ui_font_size(self.ui_size.read(cx).text())?;
    let scrolling_history = validate_scrolling_history(self.history.read(cx).text())?;
    // 手输字体特性（ADR-059）：严格校验，calt 由连字开关独占
    let font_features = self.features.read(cx).text().to_owned();
    validate_font_features(&font_features)?;
    // 「系统默认」= 空路径；自定义走输入框。两条路都经同一校验，
    // 候选路径在枚举时已过滤，这里再验一次防表单打开期间被删改。
    let shell_text = if self.shell_custom() {
      self.custom_shell.read(cx).text().to_owned()
    } else {
      self.shell_value().unwrap_or_default()
    };
    let local_shell = validate_local_shell(&shell_text)?;
    // 编辑器同构：系统默认/自定义 = 空串（自定义走输入框），档位 = id；
    // 校验里档位 id 直接过、自定义路径按 local_shell 同规则把关
    let editor_text = if self.editor_custom() {
      self.custom_editor.read(cx).text().to_owned()
    } else {
      self.editor_value().unwrap_or_default()
    };
    let text_editor = validate_text_editor(&editor_text)?;
    let local_workdir = validate_local_workdir(self.workdir.read(cx).text())?;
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
    })
  }

  /// 校验或保存失败的原因写到表单底部，不弹窗。
  pub fn fail(&mut self, message: String, cx: &mut Context<Self>) {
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

  /// 安装/卸载后刷新状态行；不改表单里的设置值。
  pub fn refresh_agent_hook_status(&mut self, cx: &mut Context<Self>) {
    self.agent_hooks = zhimaterm_session::agent_hook_install::status_all();
    cx.notify();
  }

  /// 切换 PowerShell cwd 集成（ADR-070）；只影响新会话，生效仍由「应用」
  /// 触发。仅 Windows 渲染入口，其他平台没有可观察行为。
  #[cfg(windows)]
  pub fn toggle_powershell_cwd_integration(&mut self, cx: &mut Context<Self>) {
    self.powershell_cwd_integration = !self.powershell_cwd_integration;
    cx.notify();
  }

  /// 切换 ⌥ 键当 Alt 的选择；生效仍由「应用」触发。
  /// 仅 macOS 渲染该开关（ADR-033），其余平台无调用方。
  #[cfg(target_os = "macos")]
  pub fn toggle_option_as_alt(&mut self, cx: &mut Context<Self>) {
    self.option_as_alt = !self.option_as_alt;
    cx.notify();
  }

  /// 表单里输入框的焦点环：按视觉顺序排（ADR-043）。模态内的 Tab 沿它移动，
  /// 走完一圈回到作用域根。自定义 Shell/编辑器路径只在选中「自定义…」时在场。
  pub fn focus_ring(&self, cx: &App) -> Vec<FocusHandle> {
    // 与视觉顺序一致（ADR-043）：编辑器行在「终端」节（特性输入之后），
    // 自定义 Shell 路径行画在 Shell 行与工作目录之间
    let mut ring = vec![
      self.ui_size.read(cx).focus_handle(),
      self.size.read(cx).focus_handle(),
      self.history.read(cx).focus_handle(),
      self.features.read(cx).focus_handle(),
    ];
    if self.editor_custom() {
      ring.push(self.custom_editor.read(cx).focus_handle());
    }
    if self.shell_custom() {
      ring.push(self.custom_shell.read(cx).focus_handle());
    }
    ring.push(self.workdir.read(cx).focus_handle());
    ring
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
    }
    self.close_dropdowns(cx);
  }

  /// 收起所有下拉。
  pub fn close_dropdowns(&mut self, cx: &mut Context<Self>) {
    self.open = None;
    self.dropdown_dragging = false;
    self.dropdown_scrollbar.cancel_drag();
    cx.notify();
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

  /// 把表单恢复成默认值（自动挑选的终端字体、系统默认界面字体、两个默认字号）。
  /// 只改选择不应用：应用永远走「应用」这个明确动作，避免误点直接改掉全部界面。
  pub fn reset_to_defaults(&mut self, cx: &mut Context<Self>) {
    // 自动挑选就是候选列表的第一项（见 font::resolve_font_family）；
    // 界面字体列表第一项固定是系统默认
    self.terminal.selected = 0;
    self.interface.selected = 0;
    self.shell.selected = 0;
    self.shell_choice = RegistryChoice::Default;
    self.editor.selected = 0;
    self.editor_choice = RegistryChoice::Default;
    self.terminal_backend = BackendKind::default();
    self.open = None;
    self.custom_shell.update(cx, |input, cx| input.set_text("", cx));
    self.custom_editor.update(cx, |input, cx| input.set_text("", cx));
    self.workdir.update(cx, |input, cx| input.set_text("", cx));
    self.restore_scrollback = false;
    self.restore_agent_sessions = true;
    self.powershell_cwd_integration = true;
    self.option_as_alt = false;
    self.ligatures = true;
    self.features.update(cx, |input, cx| input.set_text("", cx));
    let size = font::DEFAULT_FONT_SIZE.to_string();
    self.size.update(cx, |input, cx| input.set_text(&size, cx));
    let ui_size = DEFAULT_UI_FONT_SIZE.to_string();
    self.ui_size.update(cx, |input, cx| input.set_text(&ui_size, cx));
    let history = DEFAULT_SCROLLING_HISTORY.to_string();
    self.history.update(cx, |input, cx| input.set_text(&history, cx));
    self.error = None;
    cx.notify();
  }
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

/// 设置面板里的小节标题：与连接表单共用 [`panel::section_header`]，按生效
/// 范围把字段分成「界面 / 终端 / 新会话」三段；本表单比共享版多 2px 顶部
/// 呼吸空间。
fn section_header(tokens: &zhimaterm_base::theme::UiTokens, title: &str, note: Option<&str>) -> gpui::Div {
  panel::section_header(tokens, title, note).pt(px(2.))
}

/// 一列「标签 + 控件」，用于等宽两列行。标签在控件上方，两列顶对齐。
fn field_column(tokens: &zhimaterm_base::theme::UiTokens, title: &str, control: impl gpui::IntoElement) -> gpui::Div {
  div()
    .flex()
    .flex_col()
    .gap(px(3.))
    .child(card::label(tokens, title))
    .child(control)
}

/// Agent hooks 安装区（ADR-069 修订）：逐工具状态 + 一对显式安装/卸载
/// 按钮。安装会改工具自己的配置；卸载只删本应用写入的 handler。恢复命令
/// 仍是基础模板，不能保证带回启动时的限制参数，说明文字必须写清。
fn agent_hooks_section(
  tokens: &zhimaterm_base::theme::UiTokens,
  statuses: &[HookIntegrationStatus],
  actions: &ModalActions,
) -> gpui::Div {
  let mut section = div()
    .flex()
    .flex_col()
    .gap(px(4.))
    .child(card::label(
      tokens,
      "Agent hooks（Claude Code / Codex / Grok / OpenCode）",
    ))
    .child(hint_line(
      tokens,
      "显式安装：只写入本应用的 hook 条目，不改用户已有 hook；安装 Codex 后还需在 Codex 的 /hooks 里信任。恢复使用基础 resume 命令，自定义启动参数可能不保留；SSH/WSL 不安装",
    ));
  for status in statuses {
    let (state, detail, is_error) = match &status.state {
      HookInstallState::NotInstalled => ("未安装".to_owned(), None, false),
      HookInstallState::Installed => ("已安装".to_owned(), None, false),
      HookInstallState::Partial { missing } => (
        format!("部分安装（缺 {}）", missing.join(", ")),
        Some(format!("缺少 hook 事件：{}", missing.join(", "))),
        false,
      ),
      HookInstallState::Conflict(error) => ("配置冲突".to_owned(), Some(error.clone()), true),
    };
    let tool = status.tool;
    let install = actions.install_agent_hook.clone();
    let uninstall = actions.uninstall_agent_hook.clone();
    let mut row = div().flex().flex_col().gap(px(2.)).child(hint_line(
      tokens,
      &format!("{}：{state} · {}", tool.label(), status.path.display()),
    ));
    if let Some(detail) = detail {
      row = if is_error {
        row.child(panel::error_line(tokens, &detail))
      } else {
        row.child(hint_line(tokens, &detail))
      };
    }
    row = row.child(
      div()
        .flex()
        .gap(px(6.))
        .child(panel::secondary_button(
          tokens,
          format!("agent-hooks-install-{}", tool.id()),
          "安装/修复",
          None,
          move |_, window, cx| install(tool, window, cx),
        ))
        .child(panel::secondary_button(
          tokens,
          format!("agent-hooks-uninstall-{}", tool.id()),
          "卸载",
          None,
          move |_, window, cx| uninstall(tool, window, cx),
        )),
    );
    section = section.child(row);
  }
  let install = actions.install_agent_hooks.clone();
  let uninstall = actions.uninstall_agent_hooks.clone();
  section.child(
    div()
      .flex()
      .gap(px(6.))
      .child(panel::secondary_button(
        tokens,
        "agent-hooks-install",
        "安装/修复全部检测到",
        None,
        move |_, window, cx| install(window, cx),
      ))
      .child(panel::secondary_button(
        tokens,
        "agent-hooks-uninstall",
        "卸载全部",
        None,
        move |_, window, cx| uninstall(window, cx),
      )),
  )
}

fn hint_line(tokens: &zhimaterm_base::theme::UiTokens, text: &str) -> gpui::Div {
  div()
    .text_size(ui_rems(11.))
    .text_color(gpui::rgb(tokens.fg_muted))
    .child(text.to_owned())
}

/// 一行放一组字体设置：字体下拉占剩余宽度，字号框定宽在右。定宽按 rem 标定：
/// 固定像素会在界面字号调大后装不下标签；两行同宽也让字号列上下对齐。
/// 顶对齐：两列文字字号不同高度略差，拉伸会撑出底部空隙。
fn font_row(
  tokens: &zhimaterm_base::theme::UiTokens,
  cx: &App,
  font_section: gpui::Div,
  size_label: &str,
  size_input: &gpui::Entity<TextInput>,
) -> gpui::Div {
  div()
    .flex()
    .items_start()
    .gap(px(8.))
    .child(font_section.flex_1())
    .child(
      div()
        .flex_none()
        .w(ui_rems(120.))
        .child(input::field(tokens, cx, size_label, size_input)),
    )
}

/// 一行开关设置：勾选框与标题同行，说明独占一行、与勾选框左缘平齐（不缩进
/// 到标题下方）。整行可点，与下拉选择行的交互重量一致；说明文字解释两个状态
/// 各自的含义。调用方：连字、⌥ 键（仅 macOS）与会话记录开关。
fn checkbox_row(
  tokens: &zhimaterm_base::theme::UiTokens,
  id: &'static str,
  title: &str,
  description: &str,
  checked: bool,
  on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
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
  zhimaterm_base::ui::panel::clickable(id, move |event, window, cx| on_toggle(event, window, cx))
    .role(Role::CheckBox)
    .aria_label(title.to_owned())
    .aria_toggled(checked.into())
    .when(!description.is_empty(), |row| {
      row.aria_description(description.to_owned())
    })
    .debug_selector(|| id.into())
    .flex()
    .flex_col()
    .gap(px(3.))
    .child(
      div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
          box_style(div())
            .flex_none()
            .w(ui_rems(14.))
            .h(ui_rems(14.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .when(checked, |it| {
              it.child(
                div()
                  .text_size(ui_rems(10.))
                  .text_color(gpui::rgb(zhimaterm_base::theme::readable_on(tokens.bg_accent)))
                  .child("✓"),
              )
            }),
        )
        .child(card::title(tokens, title)),
    )
    // 说明文字与勾选框左缘平齐：占满行宽自然换行，不再用勾选框宽度的
    // spacer 缩进到标题下方
    .child(card::label(tokens, description))
}

/// 终端核心图标单选（ADR-060）：两个后端各一枚大图标按钮并排，点击即改
/// 表单值（生效由「应用」触发）；选中态走 accent 边框，与连字开关同一套
/// 高亮语言。
fn backend_picker(
  tokens: &zhimaterm_base::theme::UiTokens,
  current: BackendKind,
  on_pick: impl Fn(BackendKind, &mut gpui::App) + Clone + 'static,
) -> gpui::Div {
  let button = |id: &'static str, icon: Arc<gpui::Image>, name: &'static str, selected: bool, backend: BackendKind| {
    let on_pick = on_pick.clone();
    // 全彩官方图标走 img（svg_renderer 栅格化保留原色，ADR-060）；svg()
    // 的单色染色会把官方 logo 塌成剪影。名称文字仍按选中态换色。
    let name_color = if selected { tokens.fg } else { tokens.fg_secondary };
    zhimaterm_base::ui::panel::clickable(id, move |_, _, cx| on_pick(backend, cx))
      .role(Role::RadioButton)
      .aria_label(name)
      .aria_selected(selected)
      .debug_selector(|| id.into())
      .flex()
      .flex_1()
      .items_center()
      .justify_center()
      .gap(px(8.))
      .py(px(10.))
      .rounded(px(6.))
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
    ))
    .child(button(
      "backend-ghostty",
      crate::views::icons::ghostty_image(),
      "Ghostty",
      current == BackendKind::Ghostty,
      BackendKind::Ghostty,
    ))
}

/// 设置模态（ADR-044 接入统一浮层栈）：表单实体与预填由表单自持（ADR-026），
/// 生效设置读盘失败的横幅经外壳读取（归属源在外壳）。字体下拉展开时的浮层
/// 经 [`ModalView::floaters`] 挂在卡片上层：不受卡片 overflow_hidden 裁剪。
/// 表单内容：两个字体都是收起的 select（点击展开选项浮层，选项用该字体
/// 渲染名字作预览），终端字体限于等宽候选、界面字体放开到全部系统字体，
/// 两个字号各自限定在允许范围内；本地 Shell 用无预览的普通 select（候选来自
/// 系统注册表，末位「自定义…」切路径输入），工作目录是文本输入（ADR-036）；
/// 会话记录分区是「关闭后恢复会话内容」开关 + 回滚记录目录只读展示与
/// 路径可点击打开（ADR-039）。
pub struct SettingsModal {
  pub form: Entity<SettingsForm>,
  pub actions: ModalActions,
  /// 设置文件读盘错误的横幅（打开时快照：模态期间设置不会再被写）
  pub error_banner: Option<String>,
  /// 回滚记录目录（ADR-039）：打开时由外壳解析一次，模态只展示；
  /// 配置目录定位失败时 None，目录行只给原因、不可点击。
  pub scrollback_dir: Option<PathBuf>,
}

impl ModalView for SettingsModal {
  fn species(&self) -> Species {
    Species::Modal
  }

  fn title(&self) -> Option<String> {
    Some("设置".into())
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_base::theme::tokens(cx);
    let form = self.form.read(cx);
    let mut content = div().flex().flex_col().gap(px(8.));
    if let Some(message) = self.error_banner.as_deref() {
      content = content.child(
        // 横幅与「打开设置文件」同行：冻结的唯一恢复路径是修好文件，
        // 按钮就放在用户读到这句话的地方（动作区的同名按钮语义相同）
        div()
          .flex()
          .items_center()
          .gap(px(8.))
          .child(panel::error_line(tokens, &format!("保存的设置不可用：{message}")))
          .child(div().flex_1())
          .child({
            let open_file = self.actions.open_file.clone();
            panel::clickable("open-settings-file-banner", move |_, window, cx| open_file(window, cx))
              .text_size(ui_rems(11.))
              .text_color(gpui::rgb(tokens.accent))
              .hover(|style| style.text_color(gpui::rgb(tokens.fg)))
              .child("打开设置文件")
          }),
      );
    }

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
        .child(select_row(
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
        ))
    };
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
        .child(select_row(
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
        ))
    };

    // 分组按生效范围划（外壳 apply_settings 的实际行为）：界面 = 整个窗口；
    // 终端 = 「应用」时立即推给所有已开会话；新会话 = 只落盘、被新建会话
    // 读取，已开会话不变。终端核心属于新会话组——它与 Shell/工作目录同一
    // 生效时机，与「外观」无关。
    content = content.child(section_header(tokens, "界面", None)).child(font_row(
      tokens,
      cx,
      ui_font_section,
      &format!("界面字号（{}–{}）", MIN_UI_FONT_SIZE as i32, MAX_UI_FONT_SIZE as i32),
      &form.ui_size,
    ));
    content = content
      .child(zhimaterm_base::ui::horizontal_divider(tokens))
      .child(section_header(tokens, "终端", Some("已开会话立即生效")))
      .child(font_row(
        tokens,
        cx,
        terminal_font_section,
        "终端字号（6–72）",
        &form.size,
      ))
      // 一行一条：label 把说明写完，行数输入框占满行宽
      .child(input::field(
        tokens,
        cx,
        &format!("滚动历史行数：超过上限的行被丢弃；0 = 不保留，最大 {MAX_SCROLLING_HISTORY}"),
        &form.history,
      ))
      // 连字开关与手输字体特性（ADR-059）：只作用终端网格，应用即推给
      // 全部已开会话
      .child(checkbox_row(
        tokens,
        "toggle-ligatures",
        "连字（ligature）",
        "开：-> 、!= 等合成连字（字体支持时）；关：逐字符显示。只影响终端网格",
        form.ligatures,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_ligatures(cx));
          }
        },
      ))
      .child(input::field(
        tokens,
        cx,
        "字体特性（OpenType，逗号分隔 tag value 对；连字 calt 由上面的开关控制）",
        &form.features,
      ));
    // ⌥ 键当 Alt 只在 macOS 有语义：其余平台的 Alt 键本就是 Alt，开关渲染
    // 出来是死设置（ADR-033）。配置字段不因平台分叉，照常持久化
    #[cfg(target_os = "macos")]
    {
      content = content.child(checkbox_row(
        tokens,
        "toggle-option-as-alt",
        "⌥ 键当 Alt",
        "关：⌥+字母输入特殊字符（⌥B = ∫）；开：作为 Alt 修饰键，shell 的 meta 快捷键可用",
        form.option_as_alt,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_option_as_alt(cx));
          }
        },
      ));
    }
    // 文本编辑器（ADR-055）：⌘/Ctrl+点击终端输出里的文件路径经确认后用它
    // 打开；归「终端」节——设置应用即推给全部已开会话，立即生效
    content = content.child(field_column(
      tokens,
      "文本编辑器",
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
      ),
    ));
    if form.editor_custom() {
      content = content.child(input::field(
        tokens,
        cx,
        "自定义编辑器路径（绝对路径）",
        &form.custom_editor,
      ));
    }
    content = content
      .child(zhimaterm_base::ui::horizontal_divider(tokens))
      .child(section_header(tokens, "新会话", Some("已开会话保持不变")))
      // 一行一条：生效时机由小节说明统一交代，字段标签只写名字
      .child(field_column(
        tokens,
        "终端核心",
        backend_picker(tokens, form.terminal_backend, {
          let form = self.form.clone();
          move |backend, cx| {
            form.update(cx, |form, cx| form.pick_backend(backend, cx));
          }
        }),
      ))
      .child(field_column(
        tokens,
        "本地 Shell",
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
        ),
      ));
    // 自定义路径是「自定义…」项的补全输入，紧跟 Shell 行（与自定义编辑器
    // 路径跟其下拉的位置同构）；焦点环顺序（focus_ring）按同一次序维护
    if form.shell_custom() {
      content = content.child(input::field(
        tokens,
        cx,
        "自定义 Shell 路径（绝对路径，以登录 Shell 启动）",
        &form.custom_shell,
      ));
    }
    content = content.child(field_column(
      tokens,
      "默认工作目录（留空 = home；新会话优先沿用当前会话目录）",
      form.workdir.clone(),
    ));
    #[cfg(windows)]
    {
      content = content.child(checkbox_row(
        tokens,
        "toggle-powershell-cwd-integration",
        "PowerShell 工作目录同步",
        "开：新开的 PowerShell 会话包装提示符、用 OSC 7 上报 cd 后的目录，重启可恢复；不改 $PROFILE；只影响新会话",
        form.powershell_cwd_integration,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_powershell_cwd_integration(cx));
          }
        },
      ));
    }
    // 会话记录（ADR-039）：关掉即停记录并清空目录——运行中的本地会话立即
    // 停写，新会话也不恢复。目录行常显，用来查看与清理记录；目录不存在时
    // 由点击路径的动作建好再开。
    content = content
      .child(zhimaterm_base::ui::horizontal_divider(tokens))
      .child(section_header(tokens, "会话记录", Some("关掉即停止记录并清空目录")))
      .child(checkbox_row(
        tokens,
        "toggle-restore-agent-sessions",
        "重启后提示恢复 Agent 会话",
        "开：记录本地格前台 Agent 的会话 id 与恢复命令，重启后在网格下方提示恢复；不会自动执行。关：停止记录并清空目录。SSH/WSL 不记录",
        form.restore_agent_sessions,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_restore_agent_sessions(cx));
          }
        },
      ))
      .child(agent_hooks_section(tokens, &form.agent_hooks, &self.actions))
      .child(checkbox_row(
        tokens,
        "toggle-restore-scrollback",
        "关闭后恢复会话内容",
        "开：重开应用时本地会话续接上次回滚（带「上次会话结束于」分界行）；关：立即停止记录并清空目录，新会话也不恢复。SSH 会话不记录",
        form.restore_scrollback,
        {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.toggle_restore_scrollback(cx));
          }
        },
      ))
      .child(field_column(
        tokens,
        "回滚记录目录（保留行数跟随「滚动历史行数」）",
        match &self.scrollback_dir {
          // 路径本身就是入口：点击用系统文件管理器打开。完整换行显示——目录
          // 名可能很长，省略号会把最有辨识度的末段截掉。
          Some(dir) => {
            let open_dir = self.actions.open_scrollback_dir.clone();
            div().child(
              panel::clickable("open-scrollback-dir", move |_, window, cx| open_dir(window, cx))
                .role(Role::Link)
                .aria_label("打开回滚记录目录")
                .debug_selector(|| "open-scrollback-dir".into())
                .text_size(ui_rems(11.))
                .text_color(gpui::rgb(tokens.accent))
                .hover(|style| style.text_color(gpui::rgb(tokens.fg)))
                .child(dir.display().to_string()),
            )
          }
          None => panel::error_line(tokens, "配置目录不可用，回滚记录没有落点"),
        },
      ));
    // 内容区自滚（卡片走 full_content，不套内边距）：padding 与字段间距由
    // 滚动容器自带（与卡片默认内边距同源），字段整体超过内容区高度时在区
    // 内滚动，弹窗 header 与动作区保持可见
    div()
      .id("settings-content")
      .flex_1()
      .min_h(px(0.))
      .px(px(card::PADDING_X))
      .py(px(card::PADDING_Y))
      .flex()
      .flex_col()
      .gap(px(8.))
      .overflow_y_scroll()
      .child(content)
      .into_any_element()
  }

  /// 卡片高度封顶（八成窗高，与连接表单同档）：设置项一行一行落下来，窗口
  /// 矮时不能把动作按钮顶出视口外——弹窗不比视口高，富余给内容区滚动。
  fn card(&self, window: &Window, cx: &App) -> gpui::Div {
    let tokens = zhimaterm_base::theme::tokens(cx);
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
    card.build().max_h(relative(0.8))
  }

  fn footer(&self, cx: &App) -> Option<AnyElement> {
    let tokens = &zhimaterm_base::theme::tokens(cx);
    self
      .form
      .read(cx)
      .error
      .as_ref()
      .map(|error| panel::error_line(tokens, error))
      .map(|line| line.into_any_element())
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_base::theme::tokens(cx);
    let actions = &self.actions;
    panel::dialog_actions(
      [
        panel::primary_button(tokens, "settings-apply", "应用", Some("⏎"), {
          let apply = actions.apply.clone();
          move |_, window, cx| apply(window, cx)
        })
        .into_any_element(),
        panel::secondary_button(tokens, "settings-reset", "恢复默认", None, {
          let form = self.form.clone();
          move |_, _, cx| {
            form.update(cx, |form, cx| form.reset_to_defaults(cx));
          }
        })
        .into_any_element(),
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
    let tokens = &zhimaterm_base::theme::tokens(cx);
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
      layers.push(zhimaterm_base::ui::canvas::mouse_listener_canvas(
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
    if !zhimaterm_base::ui::overlay::bare_key(key) {
      return zhimaterm_base::ui::overlay::default_key_action(key);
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
      let apply = self.actions.apply.clone();
      return KeyHandling::Action(Rc::new(move |window, cx| apply(window, cx)));
    }
    zhimaterm_base::ui::overlay::default_key_action(key)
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
    }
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

  /// 校验错误停在第一处，文案可直接展示。
  #[gpui::test]
  fn edited_settings_reports_the_first_validation_failure(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      form.update(cx, |form, cx| {
        form.size.update(cx, |input, cx| input.set_text("abc", cx));
      });
      assert_eq!(form.read(cx).edited_settings(cx).unwrap_err(), "字号需为数字");
      form.update(cx, |form, cx| {
        form.size.update(cx, |input, cx| input.set_text("13", cx));
        form.history.update(cx, |input, cx| input.set_text("-1", cx));
      });
      assert_eq!(form.read(cx).edited_settings(cx).unwrap_err(), "滚动历史需为整数行数");
      form.update(cx, |form, cx| {
        form.history.update(cx, |input, cx| input.set_text("5000", cx));
        form.workdir.update(cx, |input, cx| input.set_text("tmp", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        "工作目录必须是绝对路径：tmp"
      );
      form.update(cx, |form, cx| {
        form.workdir.update(cx, |input, cx| input.set_text("", cx));
        form.features.update(cx, |input, cx| input.set_text("calt 0", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        "连字由「连字」开关控制，字体特性里不要再写 calt",
        "calt 由连字开关独占（ADR-059）"
      );
      form.update(cx, |form, cx| {
        form.features.update(cx, |input, cx| input.set_text("bad input", cx));
      });
      assert_eq!(
        form.read(cx).edited_settings(cx).unwrap_err(),
        "字体特性 tag 必须是 4 位字母数字：bad"
      );
    });
  }

  /// 恢复默认只改表单不应用：出口等于全部默认值（家族回落候选第一项）。
  #[gpui::test]
  fn reset_to_defaults_yields_the_default_edit_result(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
      let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
      form.update(cx, |form, cx| form.reset_to_defaults(cx));
      let edited = form.read(cx).edited_settings(cx).expect("默认值应通过校验");
      assert_eq!(edited.font_size, font::DEFAULT_FONT_SIZE);
      assert_eq!(edited.ui_font_size, DEFAULT_UI_FONT_SIZE);
      assert_eq!(edited.scrolling_history, DEFAULT_SCROLLING_HISTORY);
      assert_eq!(edited.local_shell, None);
      assert_eq!(edited.local_workdir, None);
      assert!(!edited.option_as_alt);
      assert!(!edited.restore_scrollback, "恢复默认 = 关闭会话内容恢复");
      assert!(
        edited.powershell_cwd_integration,
        "恢复默认 = 开启 PowerShell cwd 集成（ADR-070）"
      );
      // 连字回到默认开、特性清空（ADR-059）
      assert!(edited.font_ligatures);
      assert_eq!(edited.font_features, "");
      assert_eq!(edited.font_feature_pairs(), vec![]);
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
            install_agent_hooks: Rc::new(|_, _| {}),
            uninstall_agent_hooks: Rc::new(|_, _| {}),
            install_agent_hook: Rc::new(|_, _, _| {}),
            uninstall_agent_hook: Rc::new(|_, _, _| {}),
            cancel: Rc::new(|_, _| {}),
          },
          error_banner: None,
          scrollback_dir: None,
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

    cx.update(|cx| zhimaterm_base::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists, current, cx));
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

  /// 设置模态的渲染级验收（ADR-039/055/059）：连字开关、字体特性输入框、
  /// 会话记录开关与目录行在场，「打开设置文件」按钮与目录路径点击后真的
  /// 回外壳动作（不是死按钮）。
  #[gpui::test]
  fn the_settings_modal_renders_the_new_controls_and_the_open_buttons(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;

    struct Harness {
      form: Entity<SettingsForm>,
      /// 「打开设置文件」被点了几次：动作确实回到外壳
      opened: Rc<Cell<usize>>,
      /// 目录路径被点了几次
      opened_dir: Rc<Cell<usize>>,
    }

    impl gpui::Render for Harness {
      fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let opened = self.opened.clone();
        let opened_dir = self.opened_dir.clone();
        let modal = SettingsModal {
          form: self.form.clone(),
          actions: ModalActions {
            apply: Rc::new(|_, _| {}),
            open_file: Rc::new(move |_, _| opened.set(opened.get() + 1)),
            open_scrollback_dir: Rc::new(move |_, _| opened_dir.set(opened_dir.get() + 1)),
            install_agent_hooks: Rc::new(|_, _| {}),
            uninstall_agent_hooks: Rc::new(|_, _| {}),
            install_agent_hook: Rc::new(|_, _, _| {}),
            uninstall_agent_hook: Rc::new(|_, _, _| {}),
            cancel: Rc::new(|_, _| {}),
          },
          error_banner: None,
          scrollback_dir: Some(std::env::temp_dir()),
        };
        div()
          .id("settings-harness")
          .size_full()
          .relative()
          .child(modal.card(window, cx))
      }
    }

    cx.update(|cx| zhimaterm_base::theme::init(None, cx));
    let form = cx.new(|cx| SettingsForm::new(lists(), effective(), cx));
    let opened = Rc::new(Cell::new(0usize));
    let opened_dir = Rc::new(Cell::new(0usize));
    let window = cx.add_window(|_, _| Harness {
      form: form.clone(),
      opened: opened.clone(),
      opened_dir: opened_dir.clone(),
    });
    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    // 窗口拉高到能装下整张表单：会话记录分区在内容末尾，默认窗口高下
    // 会被内容区滚动裁掉，画不进 rendered frame（debug_bounds 拿不到）
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2200.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 连字开关与特性输入框在场（ADR-059）；会话记录开关与目录按钮在场（ADR-039）
    assert!(cx.debug_bounds("toggle-ligatures").is_some(), "连字开关要渲染出来");
    assert!(
      cx.debug_bounds("toggle-restore-agent-sessions").is_some(),
      "重启后恢复 Agent 会话的开关要渲染出来"
    );
    #[cfg(windows)]
    assert!(
      cx.debug_bounds("toggle-powershell-cwd-integration").is_some(),
      "PowerShell cwd 集成开关要渲染出来"
    );
    assert!(
      cx.debug_bounds("toggle-restore-scrollback").is_some(),
      "关闭后恢复会话内容的开关要渲染出来"
    );
    assert!(
      cx.debug_bounds("open-scrollback-dir").is_some(),
      "回滚记录目录路径要渲染出来（可点击打开）"
    );
    assert!(
      cx.debug_bounds("settings-open-file").is_some(),
      "「打开设置文件」按钮要渲染在动作区"
    );

    // 两个按钮都真的回外壳动作（不是死按钮）
    let button = cx.debug_bounds("settings-open-file").expect("按钮已渲染");
    cx.simulate_click(button.center(), gpui::Modifiers::default());
    assert_eq!(opened.get(), 1, "点「打开设置文件」应回外壳动作");
    let dir_path = cx.debug_bounds("open-scrollback-dir").expect("目录路径已渲染");
    cx.simulate_click(dir_path.center(), gpui::Modifiers::default());
    assert_eq!(opened_dir.get(), 1, "点目录路径应回外壳动作");
  }
}
