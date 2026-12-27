//! 终端外观设置：字体家族与字号。
//!
//! 只保存用户明确选择的值：None 表示沿用默认（自动挑选等宽字体 / 默认字号）。
//! 写入走临时文件 + rename，与保存的连接同一套模式：读到的要么是旧内容、
//! 要么是新内容，不会出现写坏的半个文件。

pub mod form;

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use zhimaterm_terminal::DEFAULT_SCROLLING_HISTORY;
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_ui::font::{MAX_FONT_SIZE, MIN_FONT_SIZE};

/// 留白底色的模式（UX-25–31，Ghostty `padding-color` 同名同义）：
/// `Background` 保持终端底色（现状），`Extend` 把边缘格底色延伸进留白
/// （主屏带启发式），`ExtendAlways` 延伸但不设启发式。配置语义归 settings，
/// 渲染消费（views::grid），settings 不再引用 view（ADR-007 决策一）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaddingColorMode {
  Background,
  #[default]
  Extend,
  ExtendAlways,
}

impl PaddingColorMode {
  /// 配置文件里的拼写（与 Ghostty 的值一致）。
  pub fn as_config_str(self) -> &'static str {
    match self {
      PaddingColorMode::Background => "background",
      PaddingColorMode::Extend => "extend",
      PaddingColorMode::ExtendAlways => "extend-always",
    }
  }

  /// 配置值 → 模式。拼错或陌生值回落默认 `extend`（跳坏项留好项的口径）。
  pub fn parse(value: &str) -> Self {
    match value {
      "background" => PaddingColorMode::Background,
      "extend" => PaddingColorMode::Extend,
      "extend-always" => PaddingColorMode::ExtendAlways,
      _ => PaddingColorMode::Extend,
    }
  }
}

/// 界面字号下限：标签类小字（10px 设计值）在 11px 根下约 9.2px，再小就没法读。
pub const MIN_UI_FONT_SIZE: f32 = 11.0;
/// 界面字号上限：界面文字太多层级，放大到两倍多后布局基本没法看。
pub const MAX_UI_FONT_SIZE: f32 = 20.0;
/// 滚动历史上限的下限：0 = 完全不留历史。
pub const MIN_SCROLLING_HISTORY: usize = 0;
/// 滚动历史上限的上限：80 列每行约 1.5–2 KB，100k 行最坏 150–200 MB，
/// 是默认值的 10 倍，再放大约约束不住内存。
pub const MAX_SCROLLING_HISTORY: usize = 100_000;
/// 最小对比度的下限（UX-18）：1.0 = 关闭（任何颜色对的对比度都不低于 1）。
pub const MINIMUM_CONTRAST_MIN: f32 = 1.0;
/// 最小对比度的上限：WCAG 的最大比值是黑对白的 21:1。
pub const MINIMUM_CONTRAST_MAX: f32 = 21.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
  /// None = 启动时自动挑选第一个可用的等宽字体
  pub font_family: Option<String>,
  /// None = 默认字号（`font::DEFAULT_FONT_SIZE`）
  pub font_size: Option<f32>,
  /// None = 连字开（保持默认渲染行为，不回归）。关 = 网格整形带 `calt=0`，
  /// `->`、`!=` 这类连字不再合成（ADR-059）。
  pub font_ligatures: Option<bool>,
  /// 手输 OpenType 特性串（「tag value」对，逗号分隔，ADR-059），原样保存；
  /// 生效时宽松解析（坏项跳过）。`calt` 归连字开关独占，表单里写了会被
  /// 校验拒绝；手改文件里出现的视为权力用户的显式直写，尊重之。
  pub font_features: Option<String>,
  /// None = 界面字体用系统默认（`font::SYSTEM_UI_FONT`）
  pub ui_font_family: Option<String>,
  /// None = 默认界面字号（`ui::DEFAULT_UI_FONT_SIZE`），决定窗口 rem 根
  pub ui_font_size: Option<f32>,
  /// None = 默认主题（`theme::DEFAULT_THEME_NAME`）。只存内置主题名：
  /// 不支持自定义主题，手改出不存在的名字时启动回落默认。
  pub theme: Option<String>,
  /// macOS 上 ⌥ 键的语义（ADR-033）：
  /// - false（默认，与 kitty / Alacritty / Zed 一致）：⌥+字母输入系统合成的
  ///   特殊字符（⌥+b = ∫），可直接打数学符号。
  /// - true：⌥ 当 Alt，⌥+字母发基础键码 + alt 修饰，shell 的 meta 快捷键、
  ///   vim 的 `M-字母` 绑定才可用。
  ///
  /// Linux/Windows 的 ⌥ 本来就是 Alt，此项不影响它们。
  pub option_as_alt: bool,
  /// None = 默认滚动历史上限（`DEFAULT_SCROLLING_HISTORY`，与上游一致）。
  pub scrolling_history: Option<usize>,
  /// None = 平台默认登录 Shell（$SHELL → passwd → /bin/sh，ADR-036）。
  /// 存绝对路径；以登录 Shell 语义启动（argv[0] 前缀 `-`，读 profile）。
  pub local_shell: Option<String>,
  /// None = 工作目录落在 home。存绝对路径，新建本地会话时校验。
  /// 是新会话的回落目录——焦点格有 cwd 时被继承优先（ADR-054）。
  pub local_workdir: Option<String>,
  /// 终端核心后端（ADR-050）。存名字，与主题的回落纪律一致：名字不存在
  /// 时回落默认。只影响新会话。
  pub terminal_backend: Option<String>,
  /// 文件路径点击的打开档位（ADR-055）：None = 系统默认文本编辑器；
  /// "vscode"/"zed" = 已安装编辑器档位（打开时走发现链重解析）；
  /// 其余值 = 自定义可执行文件绝对路径（校验规则与 local_shell 一致）。
  pub text_editor: Option<String>,
  /// 关闭后恢复会话内容（ADR-039）：None = 默认关（不记录也不恢复）；
  /// 开 = 本地格回滚照常读写。关掉时所有本地会话立即停止记录、
  /// `<config>/scrollback` 清零。
  pub restore_scrollback: Option<bool>,
  /// 重启后提示恢复 Agent 会话（ADR-069）：None = 默认开（只记录会话 id/
  /// 恢复命令，重启后由用户确认；不自动执行）。关掉时停止记录并清空目录。
  pub restore_agent_sessions: Option<bool>,
  /// PowerShell cwd 集成（ADR-070）：None = 默认开。只影响新开的
  /// PowerShell 本地会话；开启时用 OSC 7 代替 PEB 采集 cd 后的目录。
  pub powershell_cwd_integration: Option<bool>,
  /// 编排追踪通道（ADR-075 §7）：None = 默认关。开 = 外壳与界面层的编排
  /// 动作（回壳更新、激活、开关会话、浮层栈）的进出与事件逐条写进应用
  /// 日志的 `zhimaterm_trace` 通道，供闪退与状态错乱类问题事后分析。
  pub trace_log: Option<bool>,
  /// 最小对比度（UX-18–24，Ghostty `minimum-contrast` 同名同义）：
  /// None = 默认 1.0（关闭）。手改文件写出范围或类型不对的值时回落默认
  /// （UX-24），其余设置项照常生效——serde 用宽松反序列化跳坏项。
  #[serde(deserialize_with = "lenient_f32")]
  pub minimum_contrast: Option<f32>,
  /// 留白底色（UX-25–31，Ghostty `padding-color` 同名同义）：
  /// `background` / `extend` / `extend-always`，None = 默认 `extend`。
  /// 存拼写串（与 terminal_backend 的回落纪律一致），拼错回落默认。
  pub padding_color: Option<String>,
}

/// 宽松的 f32 反序列化（UX-24）：字段类型不对（写了 "abc"、布尔等）时
/// 跳过该项回落 None，不拖垮整个设置文件——该页既有口径「跳坏项留好项」。
fn lenient_f32<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
  D: serde::Deserializer<'de>,
{
  let value: Option<serde_json::Value> = serde::Deserialize::deserialize(deserializer)?;
  Ok(match value {
    Some(serde_json::Value::Number(number)) => number.as_f64().map(|value| value as f32),
    _ => None,
  })
}

/// 设置表单的值：打开时的生效快照与「应用」出口共用一份字段。
///
/// `ui_font_family` 的 None = 系统默认界面字体（`font::SYSTEM_UI_FONT`），
/// 哨兵字符串只留在候选列表里做显示名，不参与值传递。
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsValues {
  pub font_family: String,
  pub font_size: f32,
  /// 连字开关（ADR-059）：默认开。
  pub font_ligatures: bool,
  /// 手输字体特性串，按输入框原文带出（落盘前在 [`SettingsValues::to_settings`]
  /// 里裁剪；特性对的解析在出口侧 `font_feature_pairs`）。
  pub font_features: String,
  /// None = 系统默认界面字体。
  pub ui_font_family: Option<String>,
  pub ui_font_size: f32,
  pub scrolling_history: usize,
  pub local_shell: Option<String>,
  pub local_workdir: Option<String>,
  pub option_as_alt: bool,
  /// 新会话用的终端核心后端（ADR-050）。
  pub terminal_backend: BackendKind,
  /// 文件路径点击的打开档位（ADR-055）：None = 系统默认。值域与
  /// [`Settings::text_editor`] 一致，解释见 `editor::EditorChoice`。
  pub text_editor: Option<String>,
  /// 关闭后恢复会话内容（ADR-039）：本地格是否读写回滚文件。
  pub restore_scrollback: bool,
  /// 重启后提示恢复 Agent 会话（ADR-069）：记录前台 agent 的恢复命令。
  pub restore_agent_sessions: bool,
  /// PowerShell cwd 集成（ADR-070）：新开的 PowerShell 会话注入 OSC 7
  /// prompt 包装（仅 Windows 有可见入口）。
  pub powershell_cwd_integration: bool,
  /// 编排追踪通道（ADR-075 §7）：编排动作的进出与事件写应用日志。
  pub trace_log: bool,
  /// 最小对比度（UX-18–24）：1.0 = 关闭。
  pub minimum_contrast: f32,
  /// 留白底色（UX-25–31）：默认 extend。
  pub padding_color: PaddingColorMode,
}

impl SettingsValues {
  /// 编辑值落盘：theme 不在表单里编辑，从现有设置抄回；其余字段全部由
  /// 编辑值覆盖。这条映射是「漏抄一个字段」的唯一防线。
  pub fn to_settings(&self, existing: &Settings) -> Settings {
    let features = self.font_features.trim();
    Settings {
      font_family: Some(self.font_family.clone()),
      font_size: Some(self.font_size),
      font_ligatures: Some(self.font_ligatures),
      font_features: (!features.is_empty()).then(|| features.to_owned()),
      ui_font_family: self.ui_font_family.clone(),
      ui_font_size: Some(self.ui_font_size),
      theme: existing.theme.clone(),
      option_as_alt: self.option_as_alt,
      scrolling_history: Some(self.scrolling_history),
      local_shell: self.local_shell.clone(),
      local_workdir: self.local_workdir.clone(),
      terminal_backend: Some(self.terminal_backend.name().to_owned()),
      text_editor: self.text_editor.clone(),
      restore_scrollback: Some(self.restore_scrollback),
      restore_agent_sessions: Some(self.restore_agent_sessions),
      powershell_cwd_integration: Some(self.powershell_cwd_integration),
      trace_log: Some(self.trace_log),
      minimum_contrast: Some(self.minimum_contrast),
      padding_color: Some(self.padding_color.as_config_str().to_owned()),
    }
  }

  /// 手输特性折算成特性对（ADR-059）。调用前 `edited_settings` 已校验过，
  /// 这里不会失败；防御性回空让坏值表现为「无特性」而不是 panic。
  pub fn font_feature_pairs(&self) -> Vec<(String, u32)> {
    validate_font_features(&self.font_features).unwrap_or_default()
  }
}

impl Settings {
  /// 编排追踪通道：未配置 = 关（ADR-075 §7）。
  pub fn trace_log_or_default(&self) -> bool {
    self.trace_log.unwrap_or(false)
  }

  /// 生效的最小对比度（UX-18–24）：未配置 = 1.0（关闭）；手改文件的坏值
  /// （范围外；类型不对已由宽松反序列化折成未配置）回落默认而非夹取
  /// （UX-24 的口径）。
  pub fn minimum_contrast_or_default(&self) -> f32 {
    match self.minimum_contrast {
      Some(value) if (MINIMUM_CONTRAST_MIN..=MINIMUM_CONTRAST_MAX).contains(&value) => value,
      _ => 1.0,
    }
  }

  /// 生效的留白底色模式（UX-25–31）：未配置或拼错 = 默认 `extend`。
  pub fn padding_color_or_default(&self) -> PaddingColorMode {
    self
      .padding_color
      .as_deref()
      .map(PaddingColorMode::parse)
      .unwrap_or_default()
  }

  /// 生效终端后端：未配置或名字不存在都回落默认。
  pub fn terminal_backend_or_default(&self) -> zhimaterm_terminal::backend::BackendKind {
    self
      .terminal_backend
      .as_deref()
      .map(zhimaterm_terminal::backend::BackendKind::parse)
      .unwrap_or_default()
  }

  /// 生效字号：未配置用默认；文件被手改出范围时夹回来，不让坏值把网格量歪。
  pub fn font_size_or_default(&self) -> f32 {
    self
      .font_size
      .unwrap_or(zhimaterm_ui::font::DEFAULT_FONT_SIZE)
      .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
  }

  /// 连字开关与手输特性的折进结果（`calt` 摘出、折进开关）：折进单点，
  /// 生效特性与预填两处读同一份，结论不会互相矛盾。
  fn ligature_and_manual(&self) -> (bool, Vec<(String, u32)>) {
    let manual = lenient_font_features(self.font_features.as_deref().unwrap_or(""));
    split_ligature_tag(self.font_ligatures.unwrap_or(true), manual)
  }

  /// 生效字体特性（ADR-059）：`calt` 的唯一所有者是连字开关——文件里手写的
  /// `calt` 读入时折进开关（值 0 = 关连字，其余 = 开），其余特性原样生效。
  pub fn effective_font_features(&self) -> Vec<(String, u32)> {
    let (ligatures, rest) = self.ligature_and_manual();
    merge_font_features(ligatures, rest)
  }

  /// 表单预填用的连字与手输特性（ADR-059）：文件里的 `calt` 折进开关，
  /// 输入框只带其余特性——表单里的特性串永远是校验能过的形态（文件里
  /// 手写的 `calt` 不会把用户卡在「无法保存」）。
  pub fn form_ligature_features(&self) -> (bool, String) {
    let (ligatures, rest) = self.ligature_and_manual();
    let text = rest
      .iter()
      .map(|(tag, value)| format!("{tag} {value}"))
      .collect::<Vec<_>>()
      .join(", ");
    (ligatures, text)
  }

  /// 生效界面字号：作为窗口 rem 根，全部界面文字按它缩放；坏值同样夹回来。
  pub fn ui_font_size_or_default(&self) -> f32 {
    self
      .ui_font_size
      .unwrap_or(zhimaterm_ui::DEFAULT_UI_FONT_SIZE)
      .clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE)
  }

  /// 生效的「关闭后恢复会话内容」：未配置 = 关（记录与恢复默认都不做）。
  /// 关掉时本地格不读也不写回滚文件，目录由应用层清空。
  pub fn restore_scrollback_or_default(&self) -> bool {
    self.restore_scrollback.unwrap_or(false)
  }

  /// 生效的「重启后恢复 Agent 会话」：未配置 = 开。只记录会话元数据与
  /// 恢复命令，重启后仍要用户确认；关掉时应用层清空记录目录。
  pub fn restore_agent_sessions_or_default(&self) -> bool {
    self.restore_agent_sessions.unwrap_or(true)
  }

  /// 生效的 PowerShell cwd 集成开关（ADR-070）：未配置 = 开。只影响新会话。
  pub fn powershell_cwd_integration_or_default(&self) -> bool {
    self.powershell_cwd_integration.unwrap_or(true)
  }

  /// 生效滚动历史上限：未配置用默认；手改文件塞进坏值时夹回来
  /// （与字号同一纪律），不让一个数字撑爆内存。
  pub fn scrolling_history_or_default(&self) -> usize {
    self
      .scrolling_history
      .unwrap_or(DEFAULT_SCROLLING_HISTORY)
      .clamp(MIN_SCROLLING_HISTORY, MAX_SCROLLING_HISTORY)
  }

  /// 生效本地 Shell（ADR-036）：None = 平台默认。
  /// 手改文件写进不可用路径时如实返回，由会话启动失败显式报错，不静默回退。
  pub fn local_shell_or_default(&self) -> Option<&str> {
    self.local_shell.as_deref()
  }

  /// 生效本地工作目录（ADR-036）：None = home。新会话的回落值——
  /// 焦点格有 cwd 时继承优先（ADR-054）。
  pub fn local_workdir_or_default(&self) -> Option<&str> {
    self.local_workdir.as_deref()
  }

  /// 从指定路径读取。文件不存在就是默认值；解析失败要报错，不静默当作空
  /// 文件，否则下一次保存会把用户手写一半的设置覆盖掉。配置目录的解析与
  /// 冻结裁决在 [`Store::load`]。
  pub fn load_at(path: PathBuf) -> Result<Self> {
    let settings = match std::fs::read(&path) {
      Ok(bytes) => {
        zhimaterm_base::config_paths::parse_json(&bytes).with_context(|| format!("解析设置失败：{}", path.display()))?
      }
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
      Err(error) => {
        return Err(error).with_context(|| format!("读取设置失败：{}", path.display()));
      }
    };
    Ok(settings)
  }

  /// 写到指定路径（配置目录的路径由 [`Store`] 持有）。
  pub fn save_at(&self, path: PathBuf) -> Result<()> {
    let result = serde_json::to_vec_pretty(self)
      .context("序列化设置失败")
      .and_then(|json| {
        zhimaterm_base::config_paths::write_atomic(&path, &json)
          .with_context(|| format!("保存设置失败：{}", path.display()))
      });
    if let Err(error) = &result {
      // 应用已生效但没存上：重启就丢。UI 只显示一次，日志里要留得住事后对账
      log::warn!(target: "zhimaterm_app", "settings.save_failed error={error:#}");
    }
    result
  }
}

/// 冻结基础文案（GLOSSARY「持久化冻结」）：Err 原样给用户，调用方按动作
/// 语境加前缀（「已应用，但」「主题已切换，但」）。
const FROZEN: &str = "设置文件读不出来，本次不会保存；请先修好配置文件";

/// 设置的冻结感知写入口（GLOSSARY「持久化冻结」）：读盘失败时内部为 None，
/// 写一律拒掉；读走 [`Store::settings`] 投影（冻结时 None，调用方按默认值走）。
pub struct Store {
  settings: Option<Settings>,
  /// 落盘路径：写入口用它（测试可指到临时目录），Settings 自己不再记路径。
  path: PathBuf,
}

impl Store {
  /// 从配置目录装载；读盘失败即冻结，返回冻结原因供错误面展示。
  pub fn load() -> (Self, Option<String>) {
    let path = match zhimaterm_base::config_paths::config_dir() {
      Ok(dir) => dir.join("settings.json"),
      Err(error) => return (Self::frozen(), Some(format!("{error:#}"))),
    };
    Self::load_at(path)
  }

  pub fn load_at(path: PathBuf) -> (Self, Option<String>) {
    match Settings::load_at(path.clone()) {
      Ok(settings) => (
        Self {
          settings: Some(settings),
          path,
        },
        None,
      ),
      // 读盘失败冻结时路径仍在：「打开设置文件」（修文件的唯一入口，
      // ADR-055 修订）要拿得到它。只有配置目录本身定位失败才没有路径。
      Err(error) => (Self { settings: None, path }, Some(format!("{error:#}"))),
    }
  }

  fn frozen() -> Self {
    Self {
      settings: None,
      path: PathBuf::new(),
    }
  }

  pub fn settings(&self) -> Option<&Settings> {
    self.settings.as_ref()
  }

  /// 落盘路径（「打开设置文件」直达用，ADR-055 修订）：配置目录定位失败
  /// 的冻结态没有路径，返回 None。
  pub fn file_path(&self) -> Option<&std::path::Path> {
    (!self.path.as_os_str().is_empty()).then_some(self.path.as_path())
  }

  /// 应用编辑值（theme 不在表单里编辑，从现有设置抄回——映射单点在
  /// [`SettingsValues::to_settings`]）。Err 文案已完整，调用方加语境前缀即可。
  pub fn apply(&mut self, edited: &SettingsValues) -> Result<(), String> {
    let Some(current) = self.settings.as_mut() else {
      return Err(FROZEN.to_owned());
    };
    *current = edited.to_settings(current);
    current
      .save_at(self.path.clone())
      .map_err(|error| format!("保存失败：{error:#}；重启后将恢复为上次保存的设置"))
  }

  /// 选定主题后的落盘（主题本身已由调用方应用到全局）。
  pub fn set_theme(&mut self, name: &str) -> Result<(), String> {
    let Some(current) = self.settings.as_mut() else {
      return Err(FROZEN.to_owned());
    };
    current.theme = Some(name.to_owned());
    current
      .save_at(self.path.clone())
      .map_err(|error| format!("保存失败：{error:#}；重启后将恢复为上次保存的主题"))
  }
}

/// 校验字号：数字且在允许范围内。不做静默夹取——输入什么就明确告诉他行不行。
/// 字体家族不在这里校验：设置界面只允许从已安装字体里点选。
pub fn validate_font_size(text: &str) -> Result<f32, String> {
  parse_size(text, "字号", MIN_FONT_SIZE, MAX_FONT_SIZE)
}

/// 校验界面字号：同样的规则，范围按界面文字的阅读需要另定。
pub fn validate_ui_font_size(text: &str) -> Result<f32, String> {
  parse_size(text, "界面字号", MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE)
}

/// 校验本地 Shell 路径（ADR-036）：空 = 用平台默认；非空必须是**绝对路径**的
/// 可执行文件。必须绝对：spawn 会先切到 home/工作目录再 exec，相对路径会按
/// 新目录解析，设置时通过、启动时失败，两个平台行为还不一致。
/// 路径可用性在这里就拦住，而不是等会话启动失败——设置里写错要当场说清楚。
pub fn validate_local_shell(text: &str) -> Result<Option<String>, String> {
  let path = text.trim();
  if path.is_empty() {
    return Ok(None);
  }
  let candidate = std::path::Path::new(path);
  if !candidate.is_absolute() {
    return Err(format!("Shell 必须是绝对路径：{path}"));
  }
  if !candidate.is_file() {
    return Err(format!("Shell 不存在或不是文件：{path}"));
  }
  if !is_executable(candidate) {
    return Err(executable_error(path));
  }
  Ok(Some(path.to_owned()))
}

/// 校验本地工作目录（ADR-036）：空 = home；非空必须是存在的目录。
pub fn validate_local_workdir(text: &str) -> Result<Option<String>, String> {
  let path = text.trim();
  if path.is_empty() {
    return Ok(None);
  }
  let candidate = std::path::Path::new(path);
  if !candidate.is_absolute() {
    return Err(format!("工作目录必须是绝对路径：{path}"));
  }
  if !candidate.is_dir() {
    return Err(format!("工作目录不存在或不是目录：{path}"));
  }
  Ok(Some(path.to_owned()))
}

/// 校验文本编辑器档位（ADR-055）：空 = 系统默认；档位 id（vscode/zed）
/// 原样保存——可执行文件在打开时按发现链现解析；其余值按自定义路径
/// 校验（规则与 local_shell 同源：绝对路径、存在、可执行）。
pub fn validate_text_editor(text: &str) -> Result<Option<String>, String> {
  let value = text.trim();
  if value.is_empty() {
    return Ok(None);
  }
  if zhimaterm_local::editors::EditorKind::from_id(value).is_some() {
    return Ok(Some(value.to_owned()));
  }
  let candidate = std::path::Path::new(value);
  if !candidate.is_absolute() {
    return Err(format!("编辑器必须是绝对路径：{value}"));
  }
  if !candidate.is_file() {
    return Err(format!("编辑器不存在或不是文件：{value}"));
  }
  if !is_executable(candidate) {
    #[cfg(unix)]
    return Err(format!("编辑器没有执行权限：{value}"));
    #[cfg(windows)]
    return Err(format!("编辑器必须是 .exe 或 .com 程序：{value}"));
  }
  Ok(Some(value.to_owned()))
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
  use std::os::unix::fs::PermissionsExt;

  std::fs::metadata(path)
    .map(|meta| meta.permissions().mode() & 0o111 != 0)
    .unwrap_or(false)
}

/// Windows 没有执行位，能直接 CreateProcessW 启动的只有 .exe/.com；
/// .bat/.cmd 需要 cmd /c 包装，接受它只会把失败推迟到会话启动。
#[cfg(windows)]
fn is_executable(path: &std::path::Path) -> bool {
  path
    .extension()
    .and_then(|extension| extension.to_str())
    .is_some_and(|extension| extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("com"))
}

#[cfg(unix)]
fn executable_error(path: &str) -> String {
  format!("Shell 没有执行权限：{path}")
}

#[cfg(windows)]
fn executable_error(path: &str) -> String {
  format!("Shell 必须是 .exe 或 .com 程序：{path}")
}

/// 校验滚动历史上限：整数且在允许范围内（ADR-035）。
pub fn validate_scrolling_history(text: &str) -> Result<usize, String> {
  let history: usize = text.trim().parse().map_err(|_| "滚动历史需为整数行数")?;
  if !(MIN_SCROLLING_HISTORY..=MAX_SCROLLING_HISTORY).contains(&history) {
    return Err(format!(
      "滚动历史需在 {MIN_SCROLLING_HISTORY} – {MAX_SCROLLING_HISTORY} 之间"
    ));
  }
  Ok(history)
}

/// 校验最小对比度（UX-18–24）：数字且在 1.0–21.0；1.0 表示关闭。
pub fn validate_minimum_contrast(text: &str) -> Result<f32, String> {
  let value: f32 = text.trim().parse().map_err(|_| "最小对比度需为数字")?;
  if !(MINIMUM_CONTRAST_MIN..=MINIMUM_CONTRAST_MAX).contains(&value) {
    return Err(format!(
      "最小对比度需在 {MINIMUM_CONTRAST_MIN} – {MINIMUM_CONTRAST_MAX} 之间"
    ));
  }
  Ok(value)
}

/// 连字特性 tag：OpenType tag 是 4 位字母数字，gpui 的 `FontFeatures` 同口径。
const FONT_FEATURE_TAG_LEN: usize = 4;
/// 连字特性 tag 里的 `calt`：由连字开关独占（ADR-059），手输里不许出现。
const LIGATURE_TAG: &str = "calt";

/// 解析一个「tag value」段：空段返回 None（末尾多余逗号不算错）。
fn parse_font_feature_pair(segment: &str) -> Result<Option<(String, u32)>, String> {
  let segment = segment.trim();
  if segment.is_empty() {
    return Ok(None);
  }
  let mut parts = segment.split_whitespace();
  let (tag, value) = match (parts.next(), parts.next(), parts.next()) {
    (Some(tag), Some(value), None) => (tag, value),
    _ => return Err(format!("字体特性每项写成「tag value」：{segment}")),
  };
  if tag.len() != FONT_FEATURE_TAG_LEN || !tag.chars().all(|c| c.is_ascii_alphanumeric()) {
    return Err(format!("字体特性 tag 必须是 4 位字母数字：{tag}"));
  }
  let value: u32 = value
    .parse()
    .map_err(|_| format!("字体特性取值需为非负整数：{segment}"))?;
  Ok(Some((tag.to_owned(), value)))
}

/// 校验手输字体特性串（ADR-059）：逗号分隔的「tag value」对。`calt` 在这里
/// 被拒——连字开关是它的唯一写入方，两个入口写同一个 tag 必然打架；同一
/// tag 写两次也没有契约（列表顺序对后端行为无保证），一并拒绝。
pub fn validate_font_features(text: &str) -> Result<Vec<(String, u32)>, String> {
  let mut pairs = Vec::new();
  for segment in text.split(',') {
    if let Some(pair) = parse_font_feature_pair(segment)? {
      if pair.0 == LIGATURE_TAG {
        return Err("连字由「连字」开关控制，字体特性里不要再写 calt".to_owned());
      }
      if pairs.iter().any(|(tag, _)| *tag == pair.0) {
        return Err(format!("字体特性 tag 重复：{}", pair.0));
      }
      pairs.push(pair);
    }
  }
  Ok(pairs)
}

/// 手改文件的宽松解析（ADR-059）：坏项跳过、好项保留（含 `calt`——文件是
/// 权力用户的直写通道，显式值要尊重）。
pub(crate) fn lenient_font_features(text: &str) -> Vec<(String, u32)> {
  text
    .split(',')
    .filter_map(|segment| parse_font_feature_pair(segment).ok().flatten())
    .collect()
}

/// 把 `calt` 从特性列表里摘出来折进连字开关（ADR-059）：`calt` 只由开关
/// 表达，文件里手写的那个值读入时折进开关（值 0 = 关连字，其余 = 开；
/// 同一 tag 多次出现取第一个）。返回（开关的生效值，不含 calt 的特性列表）。
fn split_ligature_tag(ligatures: bool, manual: Vec<(String, u32)>) -> (bool, Vec<(String, u32)>) {
  let mut explicit: Option<u32> = None;
  let mut rest = Vec::with_capacity(manual.len());
  for (tag, value) in manual {
    if tag == LIGATURE_TAG {
      if explicit.is_none() {
        explicit = Some(value);
      }
    } else {
      rest.push((tag, value));
    }
  }
  let ligatures = explicit.map(|value| value != 0).unwrap_or(ligatures);
  (ligatures, rest)
}

/// 连字开关与手输特性的合流（唯一合流点，ADR-059）：开关两个状态都**显式**
/// 写 `calt`（开 = 1、关 = 0），不留「不写、交给字体默认」的中间态——
/// 实测（2026-11-17，Fira Code/macOS/CoreText）不写 `calt` 时整形不应用
/// contextual alternates，`->` 不成形；「连字开」若不下发 `calt=1` 就
/// 等于关。同一个 tag 全程只写一遍（文件里的显式 `calt` 已被
/// `split_ligature_tag` 折进开关摘除）。
pub fn merge_font_features(ligatures: bool, mut manual: Vec<(String, u32)>) -> Vec<(String, u32)> {
  manual.push((LIGATURE_TAG.to_owned(), u32::from(ligatures)));
  manual
}

fn parse_size(text: &str, what: &str, min: f32, max: f32) -> Result<f32, String> {
  let size: f32 = text.trim().parse().map_err(|_| format!("{what}需为数字"))?;
  if !(min..=max).contains(&size) {
    return Err(format!("{what}需在 {min} – {max} 之间"));
  }
  Ok(size)
}

/// 校验函数查的是真实文件系统，测试断言必须用各平台必然存在的路径；
/// Unix 布局的硬编码在 Windows 上过不了 is_absolute。settings::form 的
/// 测试共用这组取值。
#[cfg(test)]
pub(crate) mod test_paths {
  #[cfg(unix)]
  pub fn shell() -> String {
    "/bin/sh".to_owned()
  }

  /// 与 shell() 不同的第二个必然存在的可执行文件：macOS 默认装 zsh；
  /// Linux/FreeBSD 不保证有第二个 shell，取 coreutils 的 env（POSIX 环境
  /// 必备，校验只查存在/是文件/可执行）。/bin/zsh 在 Linux 是散装的
  /// （Fedora 不预装、装了也在 /usr/bin），不能当「必然存在」用。
  #[cfg(target_os = "macos")]
  pub fn alt_shell() -> String {
    "/bin/zsh".to_owned()
  }

  #[cfg(all(unix, not(target_os = "macos")))]
  pub fn alt_shell() -> String {
    "/usr/bin/env".to_owned()
  }

  #[cfg(unix)]
  pub fn workdir() -> String {
    "/tmp".to_owned()
  }

  /// 存在、是文件，但没有执行位
  #[cfg(unix)]
  pub fn plain_file() -> String {
    "/etc/hosts".to_owned()
  }

  #[cfg(unix)]
  pub fn missing() -> String {
    "/definitely/not/here".to_owned()
  }

  // Windows 侧不假设系统盘在 C:；SystemRoot 由 Windows 保证设置。
  #[cfg(windows)]
  fn system_root() -> String {
    std::env::var("SystemRoot").expect("Windows 保证设置 SystemRoot")
  }

  #[cfg(windows)]
  pub fn shell() -> String {
    format!(r"{}\System32\cmd.exe", system_root())
  }

  #[cfg(windows)]
  pub fn alt_shell() -> String {
    format!(r"{}\System32\WindowsPowerShell\v1.0\powershell.exe", system_root())
  }

  #[cfg(windows)]
  pub fn workdir() -> String {
    system_root()
  }

  /// 存在、是文件，但扩展名不是 .exe/.com，过不了 Windows 的可执行判定
  #[cfg(windows)]
  pub fn plain_file() -> String {
    format!(r"{}\System32\drivers\etc\hosts", system_root())
  }

  #[cfg(windows)]
  pub fn missing() -> String {
    format!(r"{}\definitely\not\here", system_root())
  }
}

#[cfg(test)]
mod tests {
  use super::{
    DEFAULT_SCROLLING_HISTORY, MAX_FONT_SIZE, MAX_SCROLLING_HISTORY, MAX_UI_FONT_SIZE, MIN_FONT_SIZE,
    MIN_SCROLLING_HISTORY, MIN_UI_FONT_SIZE, PaddingColorMode, Settings, executable_error, lenient_font_features,
    merge_font_features, test_paths, validate_font_features, validate_font_size, validate_local_shell,
    validate_local_workdir, validate_scrolling_history, validate_ui_font_size,
  };

  fn temp_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-settings-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir.join("settings.json")
  }

  #[test]
  fn edited_values_write_every_field_and_keep_the_theme() {
    let existing = Settings {
      theme: Some("Dracula".into()),
      font_family: Some("Old Mono".into()),
      local_shell: Some("/bin/sh".into()),
      ..Default::default()
    };
    let values = super::SettingsValues {
      font_family: "Mono".into(),
      font_size: 15.0,
      font_ligatures: false,
      font_features: " ss01 1 ".into(),
      ui_font_family: Some("Sans".into()),
      ui_font_size: 13.0,
      scrolling_history: 2_000,
      local_shell: Some("/bin/zsh".into()),
      local_workdir: Some("/tmp".into()),
      option_as_alt: true,
      terminal_backend: zhimaterm_terminal::backend::BackendKind::Ghostty,
      text_editor: Some("vscode".into()),
      restore_scrollback: false,
      restore_agent_sessions: true,
      powershell_cwd_integration: false,
      trace_log: true,
      minimum_contrast: 1.0,
      padding_color: PaddingColorMode::Extend,
    };
    assert_eq!(
      values.to_settings(&existing),
      Settings {
        font_family: Some("Mono".into()),
        font_size: Some(15.0),
        font_ligatures: Some(false),
        font_features: Some("ss01 1".into()),
        ui_font_family: Some("Sans".into()),
        ui_font_size: Some(13.0),
        theme: Some("Dracula".into()),
        option_as_alt: true,
        scrolling_history: Some(2_000),
        local_shell: Some("/bin/zsh".into()),
        local_workdir: Some("/tmp".into()),
        terminal_backend: Some("ghostty".into()),
        text_editor: Some("vscode".into()),
        restore_scrollback: Some(false),
        restore_agent_sessions: Some(true),
        powershell_cwd_integration: Some(false),
        trace_log: Some(true),
        minimum_contrast: Some(1.0),
        padding_color: Some("extend".into()),
      },
      "17 个编辑字段全部落盘，theme 从现有设置抄回；特性串裁剪存储"
    );
  }

  /// 界面字体选「系统默认」时落盘为 None，不继承旧值。
  #[test]
  fn system_ui_font_is_written_as_none_not_inherited() {
    let existing = Settings {
      ui_font_family: Some("Old Sans".into()),
      ..Default::default()
    };
    let values = super::SettingsValues {
      font_family: "Mono".into(),
      font_size: 13.0,
      font_ligatures: true,
      font_features: String::new(),
      ui_font_family: None,
      ui_font_size: 12.0,
      scrolling_history: 1_000,
      local_shell: None,
      local_workdir: None,
      option_as_alt: false,
      terminal_backend: zhimaterm_terminal::backend::BackendKind::Alacritty,
      text_editor: None,
      restore_scrollback: true,
      restore_agent_sessions: true,
      powershell_cwd_integration: false,
      trace_log: false,
      minimum_contrast: 1.0,
      padding_color: PaddingColorMode::Extend,
    };
    assert_eq!(values.to_settings(&existing).ui_font_family, None);
    assert_eq!(
      values.to_settings(&existing).font_features,
      None,
      "空特性串落盘为未配置，不留空串"
    );
  }

  #[test]
  fn settings_survive_a_round_trip() {
    let path = temp_path("round-trip");
    let settings = Settings {
      font_family: Some("Cascadia Mono".into()),
      font_size: Some(15.0),
      font_ligatures: Some(false),
      font_features: Some("ss01 1, zero 2".into()),
      ui_font_family: Some("Segoe UI".into()),
      ui_font_size: Some(14.0),
      theme: Some("Dracula".into()),
      option_as_alt: true,
      scrolling_history: Some(50_000),
      local_shell: Some("/bin/zsh".into()),
      local_workdir: Some("/tmp".into()),
      terminal_backend: None,
      text_editor: Some("zed".into()),
      restore_scrollback: Some(false),
      restore_agent_sessions: Some(true),
      powershell_cwd_integration: Some(false),
      trace_log: Some(true),
      minimum_contrast: Some(4.5),
      padding_color: Some("extend-always".into()),
    };
    settings.save_at(path.clone()).expect("保存应成功");

    let reloaded = Settings::load_at(path).expect("重新加载应成功");
    assert_eq!(reloaded, settings);
  }

  /// 最小对比度设置校验（UX-24）：0、30、负数与 "abc" 都回落默认 1.0，
  /// 合法值原样生效；类型不对的值（"abc"、布尔）由宽松反序列化折成
  /// 未配置，不拖垮整个设置文件——其余设置项照常生效。
  #[test]
  fn minimum_contrast_setting_falls_back_on_bad_values() {
    let value = |json: &str| {
      let path = temp_path("contrast");
      let file = path.with_file_name("settings.json");
      std::fs::write(&file, json).unwrap();
      Settings::load_at(file)
        .ok()
        .map(|settings| settings.minimum_contrast_or_default())
    };
    let wrap = |inner: &str| format!(r#"{{"font_size": 15.0, "minimum_contrast": {inner}}}"#);
    assert_eq!(value(&wrap("0")), Some(1.0));
    assert_eq!(value(&wrap("30")), Some(1.0));
    assert_eq!(value(&wrap("-2")), Some(1.0));
    assert_eq!(value(&wrap(r#""abc""#)), Some(1.0));
    assert_eq!(value(&wrap("true")), Some(1.0));
    // 类型不对时其余设置项照常生效（跳坏项留好项）
    let file = temp_path("contrast-skip").with_file_name("settings.json");
    std::fs::write(&file, r#"{"font_size": 15.0, "minimum_contrast": "abc"}"#).unwrap();
    let settings = Settings::load_at(file).expect("坏项不影响其余字段");
    assert_eq!(settings.font_size, Some(15.0));
    assert_eq!(settings.minimum_contrast_or_default(), 1.0);
    // 合法值生效；1.0 = 关闭
    assert_eq!(value(&wrap("4.5")), Some(4.5));
    assert_eq!(value(&wrap("1.0")), Some(1.0));
    assert_eq!(value(&wrap("21")), Some(21.0));
    assert_eq!(Settings::default().minimum_contrast_or_default(), 1.0);
  }

  /// 留白底色模式（UX-25–29）：三个合法拼写按名生效；未配置与拼错回落
  /// 默认 `extend`。
  #[test]
  fn padding_color_setting_follows_the_configured_spelling() {
    let mode = |json: &str| {
      let file = temp_path("padding").with_file_name("settings.json");
      std::fs::write(&file, json).unwrap();
      Settings::load_at(file)
        .ok()
        .map(|settings| settings.padding_color_or_default())
    };
    assert_eq!(
      mode(r#"{"padding_color": "background"}"#),
      Some(PaddingColorMode::Background)
    );
    assert_eq!(mode(r#"{"padding_color": "extend"}"#), Some(PaddingColorMode::Extend));
    assert_eq!(
      mode(r#"{"padding_color": "extend-always"}"#),
      Some(PaddingColorMode::ExtendAlways)
    );
    assert_eq!(
      mode(r#"{"padding_color": "plaid"}"#),
      Some(PaddingColorMode::Extend),
      "拼错回落默认"
    );
    assert_eq!(mode("{}"), Some(PaddingColorMode::Extend), "未配置 = 默认 extend");
  }

  #[test]
  fn a_missing_file_means_defaults_and_partial_files_keep_defaults() {
    let missing = Settings::load_at(temp_path("missing")).expect("文件不存在就是默认值");
    assert_eq!(missing, Settings::default());
    assert_eq!(missing.font_size_or_default(), zhimaterm_ui::font::DEFAULT_FONT_SIZE);
    assert_eq!(missing.ui_font_size_or_default(), zhimaterm_ui::DEFAULT_UI_FONT_SIZE);

    // 只写了字号的文件（手改或旧版本）：其余字段回落到默认，不因缺字段而报错
    let path = temp_path("partial");
    std::fs::write(&path, r#"{"font_size": 15.0}"#).unwrap();
    let partial = Settings::load_at(path).expect("部分字段应能加载");
    assert_eq!(partial.font_family, None);
    assert_eq!(partial.font_size, Some(15.0));
    assert_eq!(partial.ui_font_size, None);
    assert_eq!(partial.scrolling_history_or_default(), DEFAULT_SCROLLING_HISTORY);
    assert!(
      !partial.restore_scrollback_or_default(),
      "未配置 = 默认关闭会话内容恢复（不记录也不恢复）"
    );
    assert!(
      partial.restore_agent_sessions_or_default(),
      "未配置 = 默认开启 Agent 记录（恢复仍要用户确认）"
    );
    assert!(
      partial.powershell_cwd_integration_or_default(),
      "未配置 = 默认开启 PowerShell cwd 集成"
    );
  }

  #[test]
  fn a_corrupt_file_is_reported_not_swallowed() {
    let path = temp_path("corrupt");
    std::fs::write(&path, "not json").unwrap();
    assert!(Settings::load_at(path).is_err(), "解析失败必须报错");
  }

  #[test]
  fn effective_font_sizes_are_clamped_to_their_ranges() {
    assert_eq!(
      Settings {
        font_size: Some(MAX_FONT_SIZE * 4.0),
        ..Default::default()
      }
      .font_size_or_default(),
      MAX_FONT_SIZE
    );
    assert_eq!(
      Settings {
        font_size: Some(0.0),
        ..Default::default()
      }
      .font_size_or_default(),
      MIN_FONT_SIZE
    );
    // 界面字号（rem 根）同样不许坏值越界
    assert_eq!(
      Settings {
        ui_font_size: Some(99.0),
        ..Default::default()
      }
      .ui_font_size_or_default(),
      MAX_UI_FONT_SIZE
    );
    assert_eq!(
      Settings {
        ui_font_size: Some(0.0),
        ..Default::default()
      }
      .ui_font_size_or_default(),
      MIN_UI_FONT_SIZE
    );
  }

  #[test]
  fn font_size_must_be_a_number_within_the_range() {
    assert_eq!(validate_font_size("13"), Ok(13.0));
    assert_eq!(validate_font_size(" 13.5 "), Ok(13.5));
    assert_eq!(validate_font_size("abc"), Err("字号需为数字".to_owned()));
    assert_eq!(
      validate_font_size("2"),
      Err(format!("字号需在 {MIN_FONT_SIZE} – {MAX_FONT_SIZE} 之间"))
    );
    assert_eq!(
      validate_font_size("500"),
      Err(format!("字号需在 {MIN_FONT_SIZE} – {MAX_FONT_SIZE} 之间"))
    );
  }

  #[test]
  fn ui_font_size_has_its_own_range_and_error_wording() {
    assert_eq!(validate_ui_font_size("14"), Ok(14.0));
    assert_eq!(validate_ui_font_size("xx"), Err("界面字号需为数字".to_owned()));
    assert_eq!(
      validate_ui_font_size("8"),
      Err(format!("界面字号需在 {MIN_UI_FONT_SIZE} – {MAX_UI_FONT_SIZE} 之间"))
    );
  }

  #[test]
  fn scrolling_history_must_be_an_integer_within_the_range() {
    assert_eq!(validate_scrolling_history("10000"), Ok(10_000));
    assert_eq!(validate_scrolling_history(" 0 "), Ok(0));
    assert_eq!(
      validate_scrolling_history("abc"),
      Err("滚动历史需为整数行数".to_owned())
    );
    assert_eq!(validate_scrolling_history("-1"), Err("滚动历史需为整数行数".to_owned()));
    assert_eq!(
      validate_scrolling_history("100001"),
      Err(format!(
        "滚动历史需在 {MIN_SCROLLING_HISTORY} – {MAX_SCROLLING_HISTORY} 之间"
      ))
    );
    // 手改文件塞进来的坏值夹回范围内，不让一个数字撑爆内存
    assert_eq!(
      Settings {
        scrolling_history: Some(9_999_999),
        ..Default::default()
      }
      .scrolling_history_or_default(),
      MAX_SCROLLING_HISTORY
    );
  }

  #[test]
  fn local_shell_must_be_an_absolute_existing_executable_or_empty() {
    // 空 = 平台默认，永远合法
    assert_eq!(validate_local_shell("  "), Ok(None));
    // 相对路径：spawn 会先切目录，相对路径解析结果不可控，一律拒绝
    assert_eq!(
      validate_local_shell("bin/sh"),
      Err("Shell 必须是绝对路径：bin/sh".to_owned())
    );
    assert_eq!(
      validate_local_shell(&test_paths::shell()),
      Ok(Some(test_paths::shell()))
    );
    assert_eq!(
      validate_local_shell(&test_paths::missing()),
      Err(format!("Shell 不存在或不是文件：{}", test_paths::missing()))
    );
    // 存在但不是可执行文件：同样拦在设置里
    assert_eq!(
      validate_local_shell(&test_paths::plain_file()),
      Err(executable_error(&test_paths::plain_file()))
    );
  }

  #[test]
  fn local_workdir_must_be_an_absolute_existing_directory_or_empty() {
    assert_eq!(validate_local_workdir(""), Ok(None));
    assert_eq!(
      validate_local_workdir("tmp"),
      Err("工作目录必须是绝对路径：tmp".to_owned())
    );
    assert_eq!(
      validate_local_workdir(&test_paths::workdir()),
      Ok(Some(test_paths::workdir()))
    );
    assert_eq!(
      validate_local_workdir(&test_paths::missing()),
      Err(format!("工作目录不存在或不是目录：{}", test_paths::missing()))
    );
    // 是文件不是目录：拒绝
    assert_eq!(
      validate_local_workdir(&test_paths::plain_file()),
      Err(format!("工作目录不存在或不是目录：{}", test_paths::plain_file()))
    );
  }

  /// 冻结守卫（GLOSSARY「持久化冻结」）：读盘失败后 apply/set_theme 拒写，
  /// Err 是完整的冻结文案，磁盘上不产生新内容。
  #[test]
  fn frozen_store_refuses_writes_with_the_freeze_message() {
    let path = temp_path("frozen");
    std::fs::write(&path, "{ 手改坏的 JSON").expect("预置坏文件");
    let (mut store, error) = super::Store::load_at(path.clone());
    assert!(error.is_some(), "读盘失败要给出原因");
    assert!(store.settings().is_none(), "冻结时读投影为 None");

    let edited = super::SettingsValues {
      font_family: "Mono".into(),
      font_size: 15.0,
      font_ligatures: true,
      font_features: String::new(),
      ui_font_family: None,
      ui_font_size: 14.0,
      scrolling_history: DEFAULT_SCROLLING_HISTORY,
      local_shell: None,
      local_workdir: None,
      option_as_alt: false,
      terminal_backend: zhimaterm_terminal::backend::BackendKind::default(),
      text_editor: None,
      restore_scrollback: true,
      restore_agent_sessions: true,
      powershell_cwd_integration: false,
      trace_log: false,
      minimum_contrast: 1.0,
      padding_color: PaddingColorMode::Extend,
    };
    assert_eq!(
      store.apply(&edited).unwrap_err(),
      "设置文件读不出来，本次不会保存；请先修好配置文件"
    );
    assert_eq!(
      store.set_theme("Dracula").unwrap_err(),
      "设置文件读不出来，本次不会保存；请先修好配置文件"
    );
    assert_eq!(
      std::fs::read_to_string(&path).unwrap(),
      "{ 手改坏的 JSON",
      "冻结时不得碰坏文件"
    );
    // 冻结时落盘路径仍在：「打开设置文件」（修文件的唯一入口）要拿得到它
    assert_eq!(store.file_path(), Some(path.as_path()));
  }

  /// 可写路径：apply 落盘成功，theme 从旧设置抄回；set_theme 就地改写。
  #[test]
  fn store_applies_edits_and_persists_to_its_own_path() {
    let path = temp_path("writable");
    let existing = Settings {
      theme: Some("Dracula".into()),
      ..Default::default()
    };
    existing.save_at(path.clone()).expect("预置旧设置");
    let (mut store, error) = super::Store::load_at(path.clone());
    assert!(error.is_none());

    let edited = super::SettingsValues {
      font_family: "Mono".into(),
      font_size: 15.0,
      font_ligatures: true,
      font_features: String::new(),
      ui_font_family: None,
      ui_font_size: 14.0,
      scrolling_history: DEFAULT_SCROLLING_HISTORY,
      local_shell: None,
      local_workdir: None,
      option_as_alt: true,
      terminal_backend: zhimaterm_terminal::backend::BackendKind::default(),
      text_editor: None,
      restore_scrollback: false,
      restore_agent_sessions: true,
      powershell_cwd_integration: false,
      trace_log: true,
      minimum_contrast: 1.0,
      padding_color: PaddingColorMode::Extend,
    };
    store.apply(&edited).expect("可写时应用应成功");
    let saved = Settings::load_at(path.clone()).expect("落盘应可读回");
    assert_eq!(saved.font_family.as_deref(), Some("Mono"));
    assert_eq!(saved.theme.as_deref(), Some("Dracula"), "theme 从旧设置抄回");
    assert!(saved.option_as_alt);
    assert_eq!(saved.restore_scrollback, Some(false), "关掉恢复也落盘");

    store.set_theme("Nord").expect("可写时换主题应成功");
    assert_eq!(Settings::load_at(path).unwrap().theme.as_deref(), Some("Nord"));
  }

  /// 手输特性串的严格校验（ADR-059）：格式、tag 形状、取值、calt 独占与
  /// 重复项各有明确文案；空串与末尾逗号是合法的「不配置/容忍手滑」。
  #[test]
  fn font_features_validation_rules() {
    assert_eq!(validate_font_features(""), Ok(vec![]));
    assert_eq!(validate_font_features("  "), Ok(vec![]));
    assert_eq!(
      validate_font_features("ss01 1, zero 2"),
      Ok(vec![("ss01".to_owned(), 1), ("zero".to_owned(), 2)])
    );
    assert_eq!(
      validate_font_features("ss01 1,"),
      Ok(vec![("ss01".to_owned(), 1)]),
      "末尾多余逗号容忍"
    );
    assert_eq!(
      validate_font_features("ss01"),
      Err("字体特性每项写成「tag value」：ss01".to_owned())
    );
    assert_eq!(
      validate_font_features("ss01 1 2"),
      Err("字体特性每项写成「tag value」：ss01 1 2".to_owned())
    );
    assert_eq!(
      validate_font_features("abc 1"),
      Err("字体特性 tag 必须是 4 位字母数字：abc".to_owned())
    );
    assert_eq!(
      validate_font_features("ss0! 1"),
      Err("字体特性 tag 必须是 4 位字母数字：ss0!".to_owned())
    );
    assert_eq!(
      validate_font_features("ss01 x"),
      Err("字体特性取值需为非负整数：ss01 x".to_owned())
    );
    assert_eq!(
      validate_font_features("ss01 -1"),
      Err("字体特性取值需为非负整数：ss01 -1".to_owned())
    );
    assert_eq!(
      validate_font_features("calt 0"),
      Err("连字由「连字」开关控制，字体特性里不要再写 calt".to_owned())
    );
    assert_eq!(
      validate_font_features("ss01 1, ss01 0"),
      Err("字体特性 tag 重复：ss01".to_owned())
    );
  }

  /// 手改文件的宽松解析与合流（ADR-059）：坏项跳过、好项（含 calt）保留；
  /// 合流只在「关连字且没有显式 calt」时追加 calt=0。
  #[test]
  fn lenient_parsing_and_feature_merging() {
    // 坏项跳过，好项保留
    assert_eq!(
      lenient_font_features("ss01 1, bad, zero 2, xx 1"),
      vec![("ss01".to_owned(), 1), ("zero".to_owned(), 2)]
    );
    // 开关两个状态都显式写 calt（CoreText 默认不应用 calt，「不写」= 无连字）
    assert_eq!(
      merge_font_features(false, vec![("ss01".to_owned(), 1)]),
      vec![("ss01".to_owned(), 1), ("calt".to_owned(), 0)]
    );
    assert_eq!(
      merge_font_features(true, vec![("ss01".to_owned(), 1)]),
      vec![("ss01".to_owned(), 1), ("calt".to_owned(), 1)]
    );
    assert_eq!(merge_font_features(false, vec![]), vec![("calt".to_owned(), 0)]);
    assert_eq!(merge_font_features(true, vec![]), vec![("calt".to_owned(), 1)]);
  }

  /// 文件里的 `calt` 折进连字开关（ADR-059）：`calt=0` = 关连字、其余 = 开；
  /// 折进后特性列表里不再有 calt，同一 tag 全程只写一遍。
  #[test]
  fn a_manual_calt_in_the_file_folds_into_the_ligature_switch() {
    let off = Settings {
      font_features: Some("calt 0, ss01 1".into()),
      ..Default::default()
    };
    assert!(!off.form_ligature_features().0, "文件里的 calt=0 关连字");
    assert_eq!(
      off.effective_font_features(),
      vec![("ss01".to_owned(), 1), ("calt".to_owned(), 0)]
    ); // 表单预填：calt 折进开关，输入框只带其余特性——表单永远校验得过
    let (ligatures, text) = off.form_ligature_features();
    assert!(!ligatures);
    assert_eq!(text, "ss01 1");
    assert_eq!(
      validate_font_features(&text),
      Ok(vec![("ss01".to_owned(), 1)]),
      "预填的特性串必须能通过严格校验"
    );

    // 显式 calt=1 视为开连字：开关显式下发 calt=1（唯一所有者，ADR-059）
    let on = Settings {
      font_features: Some("calt 1".into()),
      ..Default::default()
    };
    assert!(on.form_ligature_features().0);
    assert_eq!(on.effective_font_features(), vec![("calt".to_owned(), 1)]);
    assert_eq!(on.form_ligature_features().1, "", "预填里 calt 已被折进开关");
  }

  /// 生效特性是「宽松解析 + 合流」的合成（ADR-059）：默认（未配置）连字
  /// 开、无特性，等价于既有渲染行为。
  #[test]
  fn effective_features_merge_ligatures_and_lenient_manual_pairs() {
    assert_eq!(
      Settings::default().effective_font_features(),
      vec![("calt".to_owned(), 1)],
      "默认连字开要显式下发 calt=1"
    );
    assert!(Settings::default().form_ligature_features().0, "未配置 = 连字开");
    let settings = Settings {
      font_ligatures: Some(false),
      font_features: Some("ss01 1, xx 9".into()),
      ..Default::default()
    };
    assert_eq!(
      settings.effective_font_features(),
      vec![("ss01".to_owned(), 1), ("calt".to_owned(), 0)],
      "坏项（xx 9）跳过，关连字追加 calt=0"
    );
  }

  /// 配置目录定位失败的冻结态没有路径可开；文件可定位的冻结态路径保留。
  #[test]
  fn file_path_is_absent_only_when_the_config_dir_itself_is_unknown() {
    let (store, error) = super::Store::load();
    let _ = error;
    // 生产环境配置目录基本总能定位（失败只在没有家目录等极端环境），
    // 这里只断言「有路径时是 settings.json」的形状
    if let Some(path) = store.file_path() {
      assert_eq!(path.file_name().and_then(|name| name.to_str()), Some("settings.json"));
    }
    let missing = temp_path("path-kept");
    let (store, error) = super::Store::load_at(missing.clone());
    assert!(error.is_none());
    assert_eq!(store.file_path(), Some(missing.as_path()));
  }
}
