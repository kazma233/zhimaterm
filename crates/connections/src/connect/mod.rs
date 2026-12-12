//! SSH 连接表单：目标解析、认证信息、转发规则、表单与连接弹窗的渲染。
//!
//! 弹窗是列表优先的两层模态（ADR-048 及其修订）：列表模态默认只列已保存的
//! 连接，行上「连接」直接连；行主体点击与底栏「新建连接」在浮层栈上叠开
//! 编辑模态（表单）。表单只是采集输入，连接与信任判定都在 worker 里
//! （见 ADR-002）：密码与私钥口令随会话配置一次性交给会话线程，只活在
//! 内存里；路径与口令都不写进任何配置。
//! 认证信息可叠加（ADR-010）：agent 开关、私钥文件、密码互不排斥；
//! 转发规则（ADR-011）与 agent 转发开关（ADR-012）随连接配置编辑。
//! 渲染层通过 [`ModalActions`] 回调改应用状态，不接触应用实体。
//!
//! 按变更轴拆子模块（ADR-007 修订四）：本文件只放表单状态机与共享类型；
//! `parse` 是文本解析（目标串、端口、路径展开），`target` 是保存条目→会话目标，
//! `auth` 是认证装配与保存计划，`forward` 是转发规则草稿与规则行渲染，
//! `view` 是连接弹窗与列表渲染，`tests` 是全部单元测试。

mod auth;
pub(crate) mod forward;
mod parse;
mod target;
mod view;

#[cfg(test)]
mod tests;

pub use target::target_of_saved;
pub use view::{ConnectEditModal, ConnectModal, EditActions, ModalActions, SavedAction};

use std::rc::Rc;

use gpui::{App, AppContext as _, Context, Entity, FocusHandle, Font};

use crate::connections::{SavedConnection, SavedForward, SavedJump};
use zhimaterm_session::SshTarget;
use zhimaterm_ui::input::TextInput;

use crate::forward_draft::{ForwardKind, ForwardRuleDraft, parse_port};

use auth::{form_auth, form_jump};
use forward::form_forwards;
use parse::{MergeOutcome, merge_field, parse_target, split_destination, split_jump_target};

/// 观察输入框的「上一次已知文字」：只有文字真的变了才算用户编辑。
///
/// 错误状态自身（`set_error`）与程序化回填（`load_saved`/`reset_new`）也会发
/// 实体通知；若一并当作编辑重算，刚由 `fail` 写入的结论会被当场撤掉。
#[derive(Default)]
struct EditBaseline {
  host: String,
  port: String,
  user: String,
  jump_target: String,
  jump_user: String,
  jump_password: String,
  password: String,
  key_path: String,
  term: String,
}

/// 输入框文字相对基线是否变了（变了就更新基线）。`False` = 这次通知不是用户
/// 改值：错误状态变化、掩码/已存标记刷新、程序化回填（基线已同步）。
fn input_edited(input: &Entity<TextInput>, baseline: &mut String, cx: &App) -> bool {
  let text = input.read(cx).text().to_owned();
  if *baseline == text {
    return false;
  }
  *baseline = text;
  true
}

/// 跳板区的输入框集合（ADR-020）：由表单在构造时自建。
struct JumpInputs {
  /// 跳板 `主机[:端口]`，端口缺省 22
  target: Entity<TextInput>,
  user: Entity<TextInput>,
  key_path: Entity<TextInput>,
  key_passphrase: Entity<TextInput>,
  password: Entity<TextInput>,
}

/// 表单里的开关（连接模态）：一个枚举驱动全部开关的翻转，新开关只加变体。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectToggle {
  /// 本地 ssh-agent 是否参与认证（ADR-010）
  UseAgent,
  /// agent 转发开关（ADR-012）
  ForwardAgent,
  /// 跳板区开关（ADR-020）
  JumpEnabled,
  /// 跳板的本地 ssh-agent 开关
  JumpUseAgent,
  /// SSH 压缩（ADR-073）
  Compression,
}

/// 编辑模态的顶部 tab（ADR-073）：一页只画一类，声明顺序即 tab 顺序，
/// 也是校验顺序。目标页含名称 / 主机 / 端口 / 用户 / 备注。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectTab {
  Target,
  Auth,
  Jump,
  Forward,
  Advanced,
}

impl ConnectTab {
  pub const ALL: [Self; 5] = [Self::Target, Self::Auth, Self::Jump, Self::Forward, Self::Advanced];

  pub fn title(self) -> &'static str {
    match self {
      Self::Target => "目标",
      Self::Auth => "认证",
      Self::Jump => "跳板",
      Self::Forward => "转发",
      Self::Advanced => "高级",
    }
  }

  /// 元素 id 与测试锚点用；与 [`Self::ALL`] 的下标一致。
  pub fn index(self) -> usize {
    self as usize
  }
}

/// 行为设置的固定档位（ADR-073）：值域与标签一一对应；存的是值，界面用
/// 下标选中。旧档 / 手改文件落在档位之外时回落到默认值的下标。
pub const KEEPALIVE_VALUES: [u32; 5] = [0, 15, 30, 60, 120];
pub const KEEPALIVE_LABELS: [&str; 5] = ["关", "15 秒", "30 秒", "60 秒", "120 秒"];
pub const RECONNECT_VALUES: [u32; 5] = [0, 1, 3, 5, 10];
pub const RECONNECT_LABELS: [&str; 5] = ["关", "1 次", "3 次", "5 次", "10 次"];
pub const TIMEOUT_VALUES: [u32; 5] = [15, 30, 45, 60, 120];
pub const TIMEOUT_LABELS: [&str; 5] = ["15 秒", "30 秒", "45 秒", "60 秒", "120 秒"];

/// 值 → 档位下标；不在档位里的值回落到 `fallback`。
fn preset_index(values: &[u32], value: u32, fallback: usize) -> usize {
  values
    .iter()
    .position(|candidate| *candidate == value)
    .unwrap_or(fallback)
}

/// 预设档位的语义字段（tab / 焦点环 / 键盘步进共用）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectPreset {
  Keepalive,
  Reconnect,
  Timeout,
}

/// 一个档位组的全部事实：取值表、标签、默认值、读写字段与焦点句柄。
/// 五处（值 / 下标 / 选中 / 左右步进 / 焦点）共用这一份，改档位只动这里。
struct PresetSpec {
  values: &'static [u32],
  labels: &'static [&'static str],
  default: u32,
  get: fn(&ConnectForm) -> u32,
  set: fn(&mut ConnectForm, u32),
  focus: fn(&ConnectForm) -> FocusHandle,
}

pub fn preset_labels(preset: ConnectPreset) -> &'static [&'static str] {
  preset_spec(preset).labels
}

fn preset_spec(preset: ConnectPreset) -> PresetSpec {
  match preset {
    ConnectPreset::Keepalive => PresetSpec {
      values: &KEEPALIVE_VALUES,
      labels: &KEEPALIVE_LABELS,
      default: crate::connections::DEFAULT_KEEPALIVE_SECS,
      get: |form| form.keepalive_secs,
      set: |form, value| form.keepalive_secs = value,
      focus: |form| form.keepalive_focus.clone(),
    },
    ConnectPreset::Reconnect => PresetSpec {
      values: &RECONNECT_VALUES,
      labels: &RECONNECT_LABELS,
      default: crate::connections::DEFAULT_RECONNECT_ATTEMPTS,
      get: |form| form.reconnect_attempts,
      set: |form, value| form.reconnect_attempts = value,
      focus: |form| form.reconnect_focus.clone(),
    },
    ConnectPreset::Timeout => PresetSpec {
      values: &TIMEOUT_VALUES,
      labels: &TIMEOUT_LABELS,
      default: crate::connections::DEFAULT_CONNECT_TIMEOUT_SECS,
      get: |form| form.connect_timeout_secs,
      set: |form, value| form.connect_timeout_secs = value,
      focus: |form| form.timeout_focus.clone(),
    },
  }
}

/// 非文本控件的 Enter 分派（ADR-072/073）：焦点在复选框或标题菜单上时，
/// Enter 执行该控件而不是保存表单。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectControl {
  Compression,
  UseAgent,
  ForwardAgent,
  JumpEnabled,
  JumpUseAgent,
  DeleteMenu,
  PickKeyFile,
  AddForward,
}

impl ConnectControl {
  /// 复选框类控件的 Enter 语义统一折算成 `ConnectToggle`；其余控件
  /// （菜单、选文件、添加转发）由调用方单独分派。
  pub fn toggle(self) -> Option<ConnectToggle> {
    match self {
      Self::Compression => Some(ConnectToggle::Compression),
      Self::UseAgent => Some(ConnectToggle::UseAgent),
      Self::ForwardAgent => Some(ConnectToggle::ForwardAgent),
      Self::JumpEnabled => Some(ConnectToggle::JumpEnabled),
      Self::JumpUseAgent => Some(ConnectToggle::JumpUseAgent),
      Self::DeleteMenu | Self::PickKeyFile | Self::AddForward => None,
    }
  }
}

/// 校验错误落在哪：单字段的贴在该字段标签右侧（错误状态挂在 `TextInput` 上，
/// `input::field` 渲染时读取）；段级与动作级的进底栏；转发规则的画在规则盒子
/// 里——错误在离它最近的补法旁边。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
  Host,
  Port,
  User,
  /// 认证信息段的组合结论（列表直连素材不够等）：不属于单个输入框，进底栏，
  /// 跟随这些字段的编辑消除
  Auth,
  /// 跳板 `主机[:端口]` 合在一个框里，主机与端口的错误都落这里
  JumpTarget,
  JumpUser,
  JumpPassword,
  /// 远端 TERM（ADR-073）：空值回退默认
  Term,
  /// 第几条转发规则草稿：规则行没有标签，错误画在规则盒子里
  Forward(usize),
}

/// 主表单的目标三字段里哪一个没过校验，由 [`Field::of_target`] 映射到字段。
/// 跳板目标是合并的一个框，不走它（见 `ConnectForm::parse_jump_target`）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TargetPart {
  Host,
  Port,
  User,
}

impl Field {
  fn of_target(part: TargetPart) -> Self {
    match part {
      TargetPart::Host => Self::Host,
      TargetPart::Port => Self::Port,
      TargetPart::User => Self::User,
    }
  }
}

/// 表单错误：落在某个字段/位置，或全局进底栏（落盘这类与任何字段无关的失败）。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FormError {
  pub field: Option<Field>,
  pub message: String,
}

impl FormError {
  pub fn at(field: Field, message: impl Into<String>) -> Self {
    Self {
      field: Some(field),
      message: message.into(),
    }
  }

  pub fn global(message: impl Into<String>) -> Self {
    Self {
      field: None,
      message: message.into(),
    }
  }
}
/// SSH 连接表单：输入实体、开关与草稿全部自持，外壳只经语义动作消费
/// （装载见 ADR-026）。字段全私有，取数走 [`Self::save`]（保存计划）与
/// [`Self::connect_target`] 两个类型化出口；[`Self::saved_entry`] 的装配
/// 是 `save` 的内部步骤。
pub struct ConnectForm {
  /// 连接名称（ADR-048）：可选，列表行与新建标签的标题；留空回退目标串
  name: Entity<TextInput>,
  /// 备注（ADR-073）：可空，列表行第三行展示
  note: Entity<TextInput>,
  host: Entity<TextInput>,
  port: Entity<TextInput>,
  user: Entity<TextInput>,
  password: Entity<TextInput>,
  key_path: Entity<TextInput>,
  key_passphrase: Entity<TextInput>,
  /// 远端 TERM（ADR-073）：预填 xterm-256color，可自定义
  term: Entity<TextInput>,
  /// 当前页（ADR-073）：打开/载入恒落目标页
  tab: ConnectTab,
  /// tab bar 的焦点：持焦时 ←/→ 切页，位于焦点环首位
  tab_focus: FocusHandle,
  /// 本地 ssh-agent 是否参与认证（ADR-010，默认开）
  use_agent: bool,
  /// agent 转发开关（ADR-012，默认关）
  forward_agent: bool,
  /// 编辑中的这条在钥匙串里有凭据（ADR-018 修订：勾选框已移除，输入密码
  /// 即保存；此字段由载入的条目带出，供「显示」取回与保存折算沿用）
  remember_password: bool,
  /// 跳板区（ADR-020，默认关）：开关 + 独立的目标与认证信息
  jump_enabled: bool,
  /// 跳板的本地 ssh-agent 开关（默认开，与主表单一致）
  jump_use_agent: bool,
  jump: JumpInputs,
  /// 转发规则草稿（ADR-011）
  forwards: Vec<ForwardRuleDraft>,
  /// 行为设置（ADR-073）：只影响下次连接
  keepalive_secs: u32,
  reconnect_attempts: u32,
  connect_timeout_secs: u32,
  compression: bool,
  /// 非文本控件的焦点：预设档位组、复选框、选择文件与标题菜单。
  /// 文本输入的句柄由各自实体持有。
  keepalive_focus: FocusHandle,
  reconnect_focus: FocusHandle,
  timeout_focus: FocusHandle,
  compression_focus: FocusHandle,
  use_agent_focus: FocusHandle,
  forward_agent_focus: FocusHandle,
  jump_enabled_focus: FocusHandle,
  jump_use_agent_focus: FocusHandle,
  pick_key_focus: FocusHandle,
  add_forward_focus: FocusHandle,
  menu_focus: FocusHandle,
  /// 标题行「⋯」菜单（ADR-073）：只放删除；游标与按钮 bounds 用于键盘与锚定
  delete_menu_open: bool,
  delete_menu_cursor: zhimaterm_ui::menu::MenuCursor,
  delete_menu_bounds: Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
  /// 正在编辑的条目 id（ADR-018 修订）：钥匙串「显示/补填」按它取凭据，
  /// 保存沿它原位替换。新建态为 None，保存成功后带上新条目的 id。
  editing_id: Option<String>,
  /// 底栏错误：段级组合校验（认证信息不够）与动作失败（落盘、钥匙串读写
  /// 这类）。单字段的错误挂在各自的输入框上，不经过这里
  error: Option<String>,
  /// 底栏错误属于哪个字段（`Field::Auth` 用来给认证页打红点；全局错误为 None）
  error_field: Option<Field>,
  /// 观察输入框的上一次已知文字（见 [`EditBaseline`]）：程序化回填后同步，
  /// 让观察者只把用户改值当编辑
  edit_baseline: EditBaseline,
  /// 输入框用终端同一套等宽字体：光标定位与点击命中按字宽算，路径、主机名
  /// 这类文本也适合等宽。建转发草稿时复用。
  font: Font,
}

impl ConnectForm {
  /// 组装一张空白新建表单：输入实体与占位文案由表单自建（占位是表单领域的
  /// 一部分），编辑态只在本模块内维护。
  pub fn new(font: Font, cx: &mut Context<Self>) -> Self {
    let make = |label: &'static str, placeholder: &str, masked: bool, cx: &mut Context<Self>| {
      cx.new(|cx| TextInput::new(cx, placeholder, masked, font.clone()).with_accessible_label(label))
    };
    let password = make("密码", "密码", true, cx);
    // 框内右缘的「显示 / 隐藏」：显示时框是空的、而这条记住了密码，才从钥匙串
    // 取回（ADR-018 修订）。来源读表单字段，经 Weak 引用不延长表单生命周期
    let form = cx.entity().downgrade();
    password.update(cx, |input, _| {
      input.enable_reveal(Rc::new(move |cx: &App| {
        let form = form.upgrade()?;
        form.read(cx).stored_password_for_reveal(cx)
      }));
    });
    let mut form = Self {
      name: make("名称", "可选，留空显示 用户@主机:端口", false, cx),
      note: make("备注", "可选，显示在列表行", false, cx),
      host: make("主机", "example.com（或粘贴 user@example.com）", false, cx),
      port: make("端口", "22", false, cx),
      user: make("用户", "用户名", false, cx),
      password,
      key_path: make("私钥文件", "~/.ssh/id_ed25519", false, cx),
      key_passphrase: make("私钥口令", "私钥口令", true, cx),
      term: make("TERM", zhimaterm_session::DEFAULT_TERM, false, cx),
      tab: ConnectTab::Target,
      tab_focus: cx.focus_handle(),
      use_agent: true,
      forward_agent: false,
      remember_password: false,
      jump_enabled: false,
      jump_use_agent: true,
      jump: JumpInputs {
        target: make("跳板主机[:端口]", "bastion.example.com:22", false, cx),
        user: make("跳板用户", "跳板用户名", false, cx),
        key_path: make("跳板私钥文件", "~/.ssh/id_ed25519", false, cx),
        key_passphrase: make("跳板私钥口令", "跳板私钥口令", true, cx),
        password: make("跳板密码", "跳板密码", true, cx),
      },
      forwards: Vec::new(),
      keepalive_secs: crate::connections::DEFAULT_KEEPALIVE_SECS,
      reconnect_attempts: crate::connections::DEFAULT_RECONNECT_ATTEMPTS,
      connect_timeout_secs: crate::connections::DEFAULT_CONNECT_TIMEOUT_SECS,
      compression: false,
      keepalive_focus: cx.focus_handle(),
      reconnect_focus: cx.focus_handle(),
      timeout_focus: cx.focus_handle(),
      compression_focus: cx.focus_handle(),
      use_agent_focus: cx.focus_handle(),
      forward_agent_focus: cx.focus_handle(),
      jump_enabled_focus: cx.focus_handle(),
      jump_use_agent_focus: cx.focus_handle(),
      pick_key_focus: cx.focus_handle(),
      add_forward_focus: cx.focus_handle(),
      menu_focus: cx.focus_handle(),
      delete_menu_open: false,
      delete_menu_cursor: Default::default(),
      delete_menu_bounds: Rc::new(std::cell::Cell::new(gpui::Bounds::default())),
      editing_id: None,
      error: None,
      error_field: None,
      edit_baseline: EditBaseline::default(),
      font,
    };
    form
      .term
      .update(cx, |input, cx| input.set_text(zhimaterm_session::DEFAULT_TERM, cx));
    form.rebase_edits(cx);
    form.track_field_errors(cx);
    form
  }

  /// 给会出错的字段挂输入框监听：用户一改某个字段，贴在它身上的错误当场撤掉
  /// ——错误是「上次提交失败的原因」，字段改了它就过时了，不该赖到提交为止
  /// （全局错误与字段无关，仍由下一次动作更新）。
  ///
  /// 实体通知不只来自用户改值：`set_error` 自身、掩码/已存标记刷新、载入条目
  /// 的程序化回填都会通知。观察者先比对 [`EditBaseline`]，不是改值的通知直接
  /// 跳过——否则刚写入的错误会被自己的通知触发重算清掉。
  fn track_field_errors(&mut self, cx: &mut Context<Self>) {
    // 单字段错误：编辑即重跑该字段的校验，错误随值即时消长
    let fields = [
      (self.host.clone(), Field::Host),
      (self.port.clone(), Field::Port),
      (self.user.clone(), Field::User),
      (self.jump.target.clone(), Field::JumpTarget),
      (self.jump.user.clone(), Field::JumpUser),
      (self.jump.password.clone(), Field::JumpPassword),
    ];
    for (input, field) in fields {
      cx.observe(&input, move |this, _, cx| {
        if this.text_edited(field, cx) {
          this.revalidate_field(&field, cx);
        }
      })
      .detach();
    }
    // 认证信息是组合校验（agent + 私钥 + 密码）：这些输入一动，底栏的旧
    // 结论就过时了，撤掉等下一次提交重算。密码框的「显示」与已存标记刷新
    // 不是改值，不撤。
    let password = self.password.clone();
    cx.observe(&password, |this, _, cx| {
      if input_edited(&this.password, &mut this.edit_baseline.password, cx) {
        this.clear_combined_error(cx);
      }
    })
    .detach();
    let key_path = self.key_path.clone();
    cx.observe(&key_path, |this, _, cx| {
      if input_edited(&this.key_path, &mut this.edit_baseline.key_path, cx) {
        this.clear_combined_error(cx);
      }
    })
    .detach();
    // TERM 不是必填项（ADR-073）：空 / 纯空白在保存与会话目标里都回退默认，
    // 因此没有单字段错误需要观察。
  }

  /// 记录各观察输入框的当前文字，作为「用户编辑」判定的基线。程序化回填
  /// （载入条目、回到新建态）之后调用：这些写入不是编辑，不能让观察者把
  /// 刚由 `fail` 写下的结论当成过时信息撤掉。
  fn rebase_edits(&mut self, cx: &App) {
    let text = |input: &Entity<TextInput>| input.read(cx).text().to_owned();
    self.edit_baseline = EditBaseline {
      host: text(&self.host),
      port: text(&self.port),
      user: text(&self.user),
      jump_target: text(&self.jump.target),
      jump_user: text(&self.jump.user),
      jump_password: text(&self.jump.password),
      password: text(&self.password),
      key_path: text(&self.key_path),
      term: text(&self.term),
    };
  }

  /// 该字段的文字这次真的被改了？是则更新基线。
  fn text_edited(&mut self, field: Field, cx: &App) -> bool {
    match field {
      Field::Host => input_edited(&self.host, &mut self.edit_baseline.host, cx),
      Field::Port => input_edited(&self.port, &mut self.edit_baseline.port, cx),
      Field::User => input_edited(&self.user, &mut self.edit_baseline.user, cx),
      Field::JumpTarget => input_edited(&self.jump.target, &mut self.edit_baseline.jump_target, cx),
      Field::JumpUser => input_edited(&self.jump.user, &mut self.edit_baseline.jump_user, cx),
      Field::JumpPassword => input_edited(&self.jump.password, &mut self.edit_baseline.jump_password, cx),
      Field::Term => input_edited(&self.term, &mut self.edit_baseline.term, cx),
      Field::Auth | Field::Forward(_) => false,
    }
  }

  /// 编辑了某个字段：重跑它自己的校验，错误随值即时消长。提交时用什么规则，
  /// 这里就用什么规则——跳板目标的 `user@` 禁令与提交共用
  /// [`split_jump_target`]，不另写近似。expand_host 的拆分回填也会触发：
  /// 回填的值是完整的，重算结果为无错；冲突时没有回填、随后才报新错误。
  fn revalidate_field(&mut self, field: &Field, cx: &mut Context<Self>) {
    let message = match field {
      Field::Host => self
        .host
        .read(cx)
        .text()
        .trim()
        .is_empty()
        .then(|| "请填写主机".to_owned()),
      Field::Port => match self.port.read(cx).text().trim() {
        "" => None,
        text => parse_port(text, "端口").err(),
      },
      Field::User => self
        .user
        .read(cx)
        .text()
        .trim()
        .is_empty()
        .then(|| "请填写用户名".to_owned()),
      Field::JumpTarget => {
        if !self.jump_enabled {
          None
        } else {
          split_jump_target(self.jump.target.read(cx).text().trim()).err()
        }
      }
      Field::JumpUser => {
        if self.jump_enabled && self.jump.user.read(cx).text().trim().is_empty() {
          Some("请填写用户名".to_owned())
        } else {
          None
        }
      }
      // 密码本身没有单字段校验（组合校验在底栏）；TERM 允许为空并回退默认
      Field::Term | Field::JumpPassword | Field::Auth | Field::Forward(_) => None,
    };
    self.set_field_error(*field, message, cx);
  }

  /// 把错误写到字段的输入框上（None 即撤掉）。
  fn set_field_error(&mut self, field: Field, message: Option<String>, cx: &mut Context<Self>) {
    let input = match field {
      Field::Host => &self.host,
      Field::Port => &self.port,
      Field::User => &self.user,
      Field::JumpTarget => &self.jump.target,
      Field::JumpUser => &self.jump.user,
      Field::JumpPassword => &self.jump.password,
      Field::Term => &self.term,
      Field::Auth | Field::Forward(_) => return,
    };
    input.update(cx, |input, cx| input.set_error(message, cx));
  }

  /// 认证信息的组合结论过时了（相关字段被动过）：撤掉底栏的旧结论。
  fn clear_combined_error(&mut self, cx: &mut Context<Self>) {
    if self.error.is_some() {
      self.error = None;
      self.error_field = None;
      cx.notify();
    }
  }

  /// 提交前清掉上一轮的错误：单字段的、草稿的、底栏的——每轮提交从干净
  /// 状态重算，错误只反映最后一次提交。
  pub fn clear_errors(&mut self, cx: &mut Context<Self>) {
    for input in [
      &self.host,
      &self.port,
      &self.user,
      &self.jump.target,
      &self.jump.user,
      &self.jump.password,
      &self.term,
    ] {
      input.update(cx, |input, cx| input.set_error(None, cx));
    }
    for draft in &mut self.forwards {
      draft.error = None;
    }
    self.error = None;
    self.error_field = None;
    cx.notify();
  }

  /// 翻转一个表单开关。认证信息相关的开关一动，底栏的组合结论同样过时。
  pub fn toggle(&mut self, field: ConnectToggle, cx: &mut Context<Self>) {
    match field {
      ConnectToggle::UseAgent => self.use_agent = !self.use_agent,
      ConnectToggle::ForwardAgent => self.forward_agent = !self.forward_agent,
      ConnectToggle::JumpEnabled => self.jump_enabled = !self.jump_enabled,
      ConnectToggle::JumpUseAgent => self.jump_use_agent = !self.jump_use_agent,
      ConnectToggle::Compression => self.compression = !self.compression,
    }
    if matches!(field, ConnectToggle::UseAgent) {
      self.clear_combined_error(cx);
    }
    cx.notify();
  }

  /// 这条连接的钥匙串里可能有密码：正在编辑一条已保存的连接，且它有已存
  /// 凭据（ADR-018 修订：勾选框已移除，此标记随条目带出）。密码框的
  /// 「显示」取回与连接前的补填都只在这时发生。
  fn has_stored_password(&self) -> bool {
    self.editing_id.is_some() && self.remember_password
  }

  /// 「显示」时框里是空的、要展示已存的密码：从钥匙串按条目 id 取回——
  /// 这是钥匙串两个读取时机之一（另一个是连接确实需要密码时，见外壳）；
  /// 点「编辑」载入不读，免得每次开表单都碰一次钥匙串。
  /// 经 `TextInput::enable_reveal` 挂到密码框上。
  fn stored_password_for_reveal(&self, _cx: &App) -> Option<String> {
    self.has_stored_password().then(|| self.stored_password()).flatten()
  }

  /// 按编辑条目的 id 读钥匙串。没在编辑、读失败与没有都是 None。
  fn stored_password(&self) -> Option<String> {
    let id = self.editing_id.as_deref()?;
    crate::keychain::load(id).ok().flatten()
  }

  /// 把主机字段里粘贴的 `[user@]host[:port]` 拆进「用户」「端口」。
  ///
  /// 粘贴目标串（`deploy@10.0.0.1`、`deploy@host:2222`、`[::1]:2222`）不必手拆；
  /// 但**不静默取舍**：目标字段已有不同的值时整条报错、表单保持原样，用户自己二选一。
  /// 拆分后主机字段只剩主机地址，`parse_target` 因此只做校验。
  pub fn expand_host(&mut self, cx: &mut Context<Self>) -> Result<(), FormError> {
    let raw = self.host.read(cx).text().to_owned();
    let destination = split_destination(&raw).map_err(|message| FormError::at(Field::Host, message))?;
    // 本来就是纯主机：什么都不动（否则每次失焦都会重写输入框）
    if destination.user.is_none() && destination.port.is_none() {
      return Ok(());
    }

    // 先判定、后写入：冲突时表单保持原样
    let mut fill_user = None;
    if let Some(user) = &destination.user {
      match merge_field(self.user.read(cx).text(), user) {
        MergeOutcome::Fill => fill_user = Some(user.clone()),
        MergeOutcome::Unchanged => {}
        MergeOutcome::Conflict => {
          return Err(FormError::at(
            Field::User,
            format!(
              "已经是 {}，主机里粘贴的是 {user}：请二选一",
              self.user.read(cx).text().trim()
            ),
          ));
        }
      }
    }

    let mut fill_port = None;
    if let Some(port) = destination.port {
      let port = port.to_string();
      match merge_field(self.port.read(cx).text(), &port) {
        MergeOutcome::Fill => fill_port = Some(port),
        MergeOutcome::Unchanged => {}
        MergeOutcome::Conflict => {
          return Err(FormError::at(
            Field::Port,
            format!(
              "已经是 {}，主机里粘贴的是 {port}：请二选一",
              self.port.read(cx).text().trim()
            ),
          ));
        }
      }
    }

    if let Some(text) = fill_user {
      self.user.update(cx, |input, cx| input.set_text(&text, cx));
    }
    if let Some(text) = fill_port {
      self.port.update(cx, |input, cx| input.set_text(&text, cx));
    }
    let host = destination.host.clone();
    self.host.update(cx, |input, cx| input.set_text(&host, cx));
    Ok(())
  }
  /// 主机字段的焦点句柄：进编辑视图（新建或载入）时聚焦，失焦时触发展开。
  pub fn host_focus(&self, cx: &App) -> FocusHandle {
    self.host.read(cx).focus_handle()
  }

  /// 当前页（ADR-073）。
  pub fn tab(&self) -> ConnectTab {
    self.tab
  }

  /// tab bar 的焦点：持焦时 ←/→ 切页，点 tab 也把焦点落回这里。
  pub fn tab_focus(&self) -> FocusHandle {
    self.tab_focus.clone()
  }

  /// 切到某一页（ADR-026：表单内部交互，渲染层直调表单实体）。
  pub fn select_tab(&mut self, tab: ConnectTab, cx: &mut Context<Self>) {
    if self.tab == tab {
      return;
    }
    self.tab = tab;
    // 菜单属于整个编辑层，切页时收起，避免浮层画在上一页的陈旧位置
    self.delete_menu_open = false;
    cx.notify();
  }

  /// tab bar 持焦时 ←/→：沿声明顺序循环。
  pub fn move_tab(&mut self, step: isize, cx: &mut Context<Self>) {
    let count = ConnectTab::ALL.len() as isize;
    let next = (self.tab.index() as isize + step).rem_euclid(count) as usize;
    self.select_tab(ConnectTab::ALL[next], cx);
  }

  /// 某一页是否有可见错误（tab 标题红点）：组合错误按 `error_field` 归属，
  /// 全局错误不属于任何页。
  pub fn tab_has_error(&self, tab: ConnectTab, cx: &App) -> bool {
    match tab {
      ConnectTab::Target => {
        self.host.read(cx).error().is_some()
          || self.port.read(cx).error().is_some()
          || self.user.read(cx).error().is_some()
      }
      ConnectTab::Auth => self.error_field == Some(Field::Auth),
      ConnectTab::Jump => {
        self.jump.target.read(cx).error().is_some()
          || self.jump.user.read(cx).error().is_some()
          || self.jump.password.read(cx).error().is_some()
      }
      ConnectTab::Forward => self.forwards.iter().any(|draft| draft.error.is_some()),
      ConnectTab::Advanced => self.term.read(cx).error().is_some(),
    }
  }

  /// 当前页的预设档位值（`ConnectPreset` → 值 + 档位表）。
  pub fn preset_value(&self, preset: ConnectPreset) -> u32 {
    (preset_spec(preset).get)(self)
  }

  /// 预设档位的选中下标；旧档 / 手改文件的越界值回落到默认档。
  pub fn preset_index(&self, preset: ConnectPreset) -> usize {
    let spec = preset_spec(preset);
    let fallback = preset_index(spec.values, spec.default, 0);
    preset_index(spec.values, self.preset_value(preset), fallback)
  }

  /// 选中一个预设档位。
  pub fn pick_preset(&mut self, preset: ConnectPreset, index: usize, cx: &mut Context<Self>) {
    let spec = preset_spec(preset);
    let Some(value) = spec.values.get(index).copied() else {
      return;
    };
    (spec.set)(self, value);
    cx.notify();
  }

  /// 预设组持焦时 ←/→：循环换档。
  pub fn move_preset(&mut self, preset: ConnectPreset, step: isize, cx: &mut Context<Self>) {
    let count = preset_spec(preset).values.len() as isize;
    let next = (self.preset_index(preset) as isize + step).rem_euclid(count) as usize;
    self.pick_preset(preset, next, cx);
  }

  /// 预设组的焦点句柄（焦点环与键裁决共用）。
  pub fn preset_focus(&self, preset: ConnectPreset) -> FocusHandle {
    (preset_spec(preset).focus)(self)
  }

  /// 编辑标题行「⋯」菜单的开合（ADR-073）。
  pub fn toggle_delete_menu(&mut self, cx: &mut Context<Self>) {
    self.delete_menu_open = !self.delete_menu_open;
    if self.delete_menu_open {
      self.delete_menu_cursor.set(None);
    }
    cx.notify();
  }

  pub fn close_delete_menu(&mut self, cx: &mut Context<Self>) {
    if self.delete_menu_open {
      self.delete_menu_open = false;
      cx.notify();
    }
  }

  pub fn delete_menu_open(&self) -> bool {
    self.delete_menu_open
  }

  pub fn delete_menu_cursor(&self) -> &zhimaterm_ui::menu::MenuCursor {
    &self.delete_menu_cursor
  }

  pub fn delete_menu_bounds(&self) -> &Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>> {
    &self.delete_menu_bounds
  }

  /// 非文本控件的焦点（Enter 按控件语义分派用）。
  pub fn focused_control(&self, window: &gpui::Window) -> Option<ConnectControl> {
    if self.compression_focus.is_focused(window) {
      return Some(ConnectControl::Compression);
    }
    if self.use_agent_focus.is_focused(window) {
      return Some(ConnectControl::UseAgent);
    }
    if self.forward_agent_focus.is_focused(window) {
      return Some(ConnectControl::ForwardAgent);
    }
    if self.jump_enabled_focus.is_focused(window) {
      return Some(ConnectControl::JumpEnabled);
    }
    if self.jump_use_agent_focus.is_focused(window) {
      return Some(ConnectControl::JumpUseAgent);
    }
    if self.menu_focus.is_focused(window) {
      return Some(ConnectControl::DeleteMenu);
    }
    if self.pick_key_focus.is_focused(window) {
      return Some(ConnectControl::PickKeyFile);
    }
    if self.add_forward_focus.is_focused(window) {
      return Some(ConnectControl::AddForward);
    }
    None
  }

  /// 表单的焦点环（ADR-043/073）：tab bar 在环首，其后是当前页的可交互控件；
  /// 其他页的控件不在树上，不进环。
  pub fn focus_ring(&self, cx: &App) -> Vec<FocusHandle> {
    let mut ring = vec![self.tab_focus.clone()];
    match self.tab {
      ConnectTab::Target => {
        ring.push(self.name.read(cx).focus_handle());
        ring.push(self.host.read(cx).focus_handle());
        ring.push(self.port.read(cx).focus_handle());
        ring.push(self.user.read(cx).focus_handle());
        ring.push(self.note.read(cx).focus_handle());
      }
      ConnectTab::Auth => {
        ring.push(self.use_agent_focus.clone());
        ring.push(self.forward_agent_focus.clone());
        ring.push(self.key_path.read(cx).focus_handle());
        ring.push(self.pick_key_focus.clone());
        ring.push(self.key_passphrase.read(cx).focus_handle());
        ring.push(self.password.read(cx).focus_handle());
      }
      ConnectTab::Jump => {
        ring.push(self.jump_enabled_focus.clone());
        ring.push(self.jump.target.read(cx).focus_handle());
        ring.push(self.jump.user.read(cx).focus_handle());
        ring.push(self.jump_use_agent_focus.clone());
        ring.push(self.jump.key_path.read(cx).focus_handle());
        ring.push(self.jump.key_passphrase.read(cx).focus_handle());
        ring.push(self.jump.password.read(cx).focus_handle());
      }
      ConnectTab::Forward => {
        for draft in &self.forwards {
          ring.push(draft.listen_port.read(cx).focus_handle());
          ring.push(draft.target_host.read(cx).focus_handle());
          ring.push(draft.target_port.read(cx).focus_handle());
        }
        ring.push(self.add_forward_focus.clone());
      }
      ConnectTab::Advanced => {
        ring.push(self.keepalive_focus.clone());
        ring.push(self.reconnect_focus.clone());
        ring.push(self.timeout_focus.clone());
        ring.push(self.term.read(cx).focus_handle());
        ring.push(self.compression_focus.clone());
      }
    }
    // 标题行菜单是编辑层的动作，放环尾：键盘可达，但不抢首落点。
    if self.editing_id.is_some() {
      ring.push(self.menu_focus.clone());
    }
    ring
  }

  /// 当前密码输入（保存计划与连接出口的取数来源；口令只随出口交出去一次，
  /// 不落表单接口之外）。
  fn password_text(&self, cx: &App) -> String {
    self.password.read(cx).text().to_owned()
  }

  /// 正在编辑的条目 id（ADR-018 修订）：外壳按它从列表取旧条目，折算保存
  /// 计划与连接目标都用同一份事实。新建保存成功后也有值（新条目的 id）。
  pub fn editing_id(&self) -> Option<&str> {
    self.editing_id.as_deref()
  }

  /// 私钥路径回填（原生文件选择器选中后；这一步不算"改连接"，改动判定仍由
  /// 基线比较负责）。
  pub fn set_key_path(&mut self, text: &str, cx: &mut Context<Self>) {
    self.key_path.update(cx, |input, cx| input.set_text(text, cx));
  }

  /// 记下一条错误并放到离补法最近的地方：单字段的写进对应输入框（标签右侧
  /// 随之显示）；认证信息组合的与动作失败（含钥匙串读写）进底栏；
  /// 转发规则的画进那条规则盒子。**不自动切页**（ADR-073）：用户正在看哪一页
  /// 就留在哪一页，出错页由 tab 标题红点提示；保存失败也不把人拽走。
  pub fn fail(&mut self, error: FormError, cx: &mut Context<Self>) {
    match error.field {
      Some(Field::Auth) => {
        self.error = Some(error.message);
        self.error_field = Some(Field::Auth);
      }
      Some(Field::Forward(index)) => {
        if let Some(draft) = self.forwards.get_mut(index) {
          draft.error = Some(error.message);
        }
        self.error_field = None;
      }
      Some(field) => {
        self.set_field_error(field, Some(error.message), cx);
        self.error_field = None;
      }
      None => {
        self.error = Some(error.message);
        self.error_field = None;
      }
    }
    cx.notify();
  }

  /// 底栏错误（认证信息组合结论、动作失败），渲染在编辑视图底栏中间。
  fn bottom_bar_error(&self) -> Option<&str> {
    self.error.as_deref()
  }

  /// 把一条已保存的连接载入表单，进入编辑态。
  ///
  /// 先清空再填：编辑态可能从另一条连接切过来，上一条的口令输入不能残留。
  /// 口令不保存，所以只填到"该输密码"为止。转发规则的草稿输入框也在这里重建
  /// （表单自建实体后不再有"建不了实体"的接缝错位）。
  pub fn load_saved(&mut self, saved: &SavedConnection, cx: &mut Context<Self>) {
    // 进入编辑态从干净状态起手：上一条留在输入框/草稿/底栏的错误不能带过来
    self.clear_errors(cx);
    self.editing_id = Some(saved.id.clone());
    self.tab = ConnectTab::Target;
    self.delete_menu_open = false;
    self.use_agent = saved.credentials.use_agent;
    self.forward_agent = saved.forward_agent;
    self.remember_password = saved.remember_password;
    self.keepalive_secs = saved.behavior.keepalive_secs;
    self.reconnect_attempts = saved.behavior.reconnect_attempts;
    self.connect_timeout_secs = saved.behavior.connect_timeout_secs;
    self.compression = saved.behavior.compression;

    let set = |input: &Entity<TextInput>, text: &str, cx: &mut App| {
      input.clone().update(cx, |input, cx| input.set_text(text, cx));
    };
    let clear = |input: &Entity<TextInput>, cx: &mut App| {
      input.clone().update(cx, |input, cx| input.clear(cx));
    };
    set(&self.name, saved.name.as_deref().unwrap_or_default(), cx);
    set(&self.note, saved.note.as_deref().unwrap_or_default(), cx);
    set(&self.host, &saved.host, cx);
    set(&self.port, &saved.port.to_string(), cx);
    set(&self.user, &saved.user, cx);
    match &saved.credentials.key_path {
      Some(path) => set(&self.key_path, path, cx),
      None => clear(&self.key_path, cx),
    }
    // 跳板区（ADR-020）：引用字段回填，口令类每次重输
    self.jump_enabled = saved.jump.is_some();
    self.jump_use_agent = saved.jump.as_ref().is_none_or(|jump| jump.credentials.use_agent);
    match &saved.jump {
      Some(jump) => {
        let target = if jump.port == 22 {
          jump.host.clone()
        } else {
          format!("{}:{}", jump.host, jump.port)
        };
        set(&self.jump.target, &target, cx);
        set(&self.jump.user, &jump.user, cx);
        match &jump.credentials.key_path {
          Some(path) => set(&self.jump.key_path, path, cx),
          None => clear(&self.jump.key_path, cx),
        }
      }
      None => {
        for input in [&self.jump.target, &self.jump.user, &self.jump.key_path] {
          clear(input, cx);
        }
      }
    }
    for input in [&self.jump.password, &self.jump.key_passphrase] {
      clear(input, cx);
    }
    // 切连接不带上一条的口令输入。记住密码的条目也不从钥匙串回填（ADR-018
    // 修订）：钥匙串只在密码框的「显示」和连接确需密码时读，点「编辑」不碰
    // 它；已存的密码以框内的星号示意（secret_stored），要明文看就点「显示」
    clear(&self.password, cx);
    clear(&self.key_passphrase, cx);
    set(
      &self.term,
      &crate::connections::term_or_default(saved.behavior.term.as_deref()),
      cx,
    );
    self
      .password
      .update(cx, |input, cx| input.set_secret_stored(saved.remember_password, cx));
    self.password.update(cx, |input, cx| input.set_masked(true, cx));
    self.forwards.clear();
    let font = self.font.clone();
    for forward in &saved.forwards {
      let draft = match forward {
        SavedForward::Local {
          bind_addr,
          bind_port,
          target_host,
          target_port,
        } => Self::forward_draft(
          &font,
          ForwardKind::Local,
          bind_addr == "0.0.0.0",
          &bind_port.to_string(),
          target_host,
          &target_port.to_string(),
          cx,
        ),
        SavedForward::Remote {
          remote_port,
          target_host,
          target_port,
        } => Self::forward_draft(
          &font,
          ForwardKind::Remote,
          false,
          &remote_port.to_string(),
          target_host,
          &target_port.to_string(),
          cx,
        ),
        SavedForward::Socks { bind_addr, bind_port } => Self::forward_draft(
          &font,
          ForwardKind::Socks,
          bind_addr == "0.0.0.0",
          &bind_port.to_string(),
          "",
          "",
          cx,
        ),
      };
      self.forwards.push(draft);
    }

    // 回填的文字是基线：随后的观察者通知（含 set_error 与掩码刷新）不算编辑
    self.rebase_edits(cx);
  }

  /// 回到新建态：清空全部字段、退出编辑。编辑视图「新建连接」入口用。
  pub fn reset_new(&mut self, cx: &mut Context<Self>) {
    // 新建态从干净状态起手：上一条的错误不跟着过来，空表单也不预报必填错误
    self.clear_errors(cx);
    self.editing_id = None;
    self.tab = ConnectTab::Target;
    self.delete_menu_open = false;
    self.use_agent = true;
    self.forward_agent = false;
    self.remember_password = false;
    self.jump_enabled = false;
    self.jump_use_agent = true;
    self.keepalive_secs = crate::connections::DEFAULT_KEEPALIVE_SECS;
    self.reconnect_attempts = crate::connections::DEFAULT_RECONNECT_ATTEMPTS;
    self.connect_timeout_secs = crate::connections::DEFAULT_CONNECT_TIMEOUT_SECS;
    self.compression = false;
    self.forwards.clear();
    for input in [
      &self.name,
      &self.note,
      &self.host,
      &self.port,
      &self.user,
      &self.password,
      &self.key_path,
      &self.key_passphrase,
      &self.term,
      &self.jump.target,
      &self.jump.user,
      &self.jump.key_path,
      &self.jump.key_passphrase,
      &self.jump.password,
    ] {
      input.clone().update(cx, |input, cx| input.clear(cx));
    }
    self
      .term
      .update(cx, |input, cx| input.set_text(zhimaterm_session::DEFAULT_TERM, cx));
    self.password.update(cx, |input, cx| input.set_secret_stored(false, cx));
    self.password.update(cx, |input, cx| input.set_masked(true, cx));
    // 清空的文字是基线：这些程序化写入不是编辑，不触发必填校验
    self.rebase_edits(cx);
  }

  /// 表单 → 要保存的那条连接。只含能重建连接的字段，任何口令都不在内。
  /// 认证素材可以为空（ADR-048 修订）：连接时认证会向 UI 要临时密码，
  /// 保存不再拦「没有认证信息」。
  fn saved_entry(&self, cx: &App) -> Result<SavedConnection, FormError> {
    let (host, port, user) = self.parse_main_target(cx)?;
    let key_path = self.key_path.read(cx).text().trim().to_owned();

    // 跳板区（ADR-020）：开启时保存引用字段（口令不落盘）；关闭时不保存，
    // 载入侧同样以 jump 是否存在为准。空口令不拦保存——列表直连会在跳板
    // 认证时向用户询问（ADR-073），也避免编辑别的字段时被迫重输跳板密码。
    let jump = if self.jump_enabled {
      let key_path = self.jump.key_path.read(cx).text().trim().to_owned();
      let (host, port, user) = self.parse_jump_target(cx)?;
      Some(SavedJump {
        host,
        port,
        user,
        credentials: crate::connections::SavedCredentials {
          use_agent: self.jump_use_agent,
          key_path: (!key_path.is_empty()).then_some(key_path),
        },
      })
    } else {
      None
    };

    let mut forwards = Vec::new();
    for (index, draft) in self.forwards.iter().enumerate() {
      let rule = draft
        .rule(index as zhimaterm_session::ForwardId, cx)
        .map_err(|message| FormError::at(Field::Forward(index), message))?;
      forwards.push(match rule.flow {
        zhimaterm_session::ForwardFlow::Local {
          bind_addr,
          bind_port,
          target_host,
          target_port,
        } => SavedForward::Local {
          bind_addr,
          bind_port,
          target_host,
          target_port,
        },
        zhimaterm_session::ForwardFlow::Remote {
          remote_port,
          target_host,
          target_port,
        } => SavedForward::Remote {
          remote_port,
          target_host,
          target_port,
        },
        zhimaterm_session::ForwardFlow::Socks { bind_addr, bind_port } => SavedForward::Socks { bind_addr, bind_port },
      });
    }

    // 跳板区（ADR-020）：开启时保存引用字段（口令不落盘）；关闭时不保存，
    // 载入侧同样以 jump 是否存在为准
    Ok(SavedConnection {
      // 编辑保存沿用旧条目的 id（原位替换）；新建保存新发一个。
      // 保存成功后表单转入「正在编辑这条」：再存不会重复追加
      id: self.editing_id.clone().unwrap_or_else(crate::connections::new_id),
      name: self.connection_name(cx),
      note: self.note_text(cx),
      host,
      port,
      user,
      credentials: crate::connections::SavedCredentials {
        use_agent: self.use_agent,
        key_path: (!key_path.is_empty()).then_some(key_path),
      },
      forward_agent: self.forward_agent,
      forwards,
      remember_password: self.remember_password,
      jump,
      behavior: self.saved_behavior(cx),
    })
  }

  /// 表单 → 会话目标（连接路径的类型化出口）：目标、认证、转发、跳板一次装配，
  /// 任一不完整就报错。凭据只随目标交出去一次，调用方不留副本。`credential_id`
  /// 带上编辑条目的 id（记住了密码才有）：连接期密码路可按它自动取已存凭据。
  pub fn connect_target(&self, cx: &App) -> Result<SshTarget, FormError> {
    let (host, port, user) = self.parse_main_target(cx)?;
    let auth = form_auth(self, cx)?;
    let jump = form_jump(self, cx)?;
    let forwards = form_forwards(self, cx)?;
    Ok(SshTarget {
      host,
      port,
      user,
      auth,
      forward_agent: self.forward_agent,
      forwards,
      jump: jump.map(Box::new),
      behavior: self.saved_behavior(cx).to_ssh(),
      credential_id: self
        .has_stored_password()
        .then(|| self.editing_id.clone().expect("has_stored_password 保证有 id")),
    })
  }
  /// 主表单的目标三字段：错误落到各自的字段上。
  fn parse_main_target(&self, cx: &App) -> Result<(String, u16, String), FormError> {
    let host = self.host.read(cx).text().to_owned();
    let port = self.port_or_default(cx);
    let user = self.user.read(cx).text().to_owned();
    parse_target(&host, &port, &user).map_err(|(part, message)| FormError::at(Field::of_target(part), message))
  }

  /// 跳板的目标（`主机[:端口]`，ADR-020 的字段契约）+ 用户。
  ///
  /// 主表单的主机字段有失焦展开这一步，跳板目标没有——拆分就在这里做：
  /// 端口缺省 22，IPv6 的方括号写法与主表单同一套解析。`user@` 不静默并入
  /// 「跳板用户」，指过去让用户自己定。
  fn parse_jump_target(&self, cx: &App) -> Result<(String, u16, String), FormError> {
    let target = self.jump.target.read(cx).text().trim().to_owned();
    let user = self.jump.user.read(cx).text().trim().to_owned();
    let destination = split_jump_target(&target).map_err(|message| FormError::at(Field::JumpTarget, message))?;
    if user.is_empty() {
      return Err(FormError::at(Field::JumpUser, "请填写用户名"));
    }
    Ok((destination.host, destination.port.unwrap_or(22), user))
  }

  /// 默认端口：留空时按 22 处理。
  fn port_or_default(&self, cx: &App) -> String {
    let text = self.port.read(cx).text().trim().to_owned();
    if text.is_empty() { "22".into() } else { text }
  }

  /// 名称字段的归一化取值（与 ADR-047 的会话名同口径）：trim 后为空即「不起名」。
  pub fn connection_name(&self, cx: &App) -> Option<String> {
    let text = self.name.read(cx).text().trim();
    (!text.is_empty()).then(|| text.to_owned())
  }

  /// 备注的归一化取值：trim 后为空即「没有备注」。
  pub fn note_text(&self, cx: &App) -> Option<String> {
    let text = self.note.read(cx).text().trim();
    (!text.is_empty()).then(|| text.to_owned())
  }

  /// 表单里的行为设置 → 保存条目（ADR-073）：新建 / 保存走这里，列表直连
  /// 走 `SavedBehavior::to_ssh`，两条路径共用同一份字段语义。
  pub fn saved_behavior(&self, cx: &App) -> crate::connections::SavedBehavior {
    let term = crate::connections::term_or_default(Some(self.term.read(cx).text()));
    crate::connections::SavedBehavior {
      keepalive_secs: self.keepalive_secs,
      reconnect_attempts: self.reconnect_attempts,
      connect_timeout_secs: self.connect_timeout_secs,
      // 默认 TERM 不显式落盘：旧档读出来的 term: None 与新建保存保持同一形状；
      // 空 / 纯空白经 term_or_default 折算成 None。
      term: (term != zhimaterm_session::DEFAULT_TERM).then_some(term),
      compression: self.compression,
    }
  }
}
