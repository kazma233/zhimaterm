//! 连接弹窗：列表模态与编辑模态两个浮层条目的渲染与 `ModalView` 接入
//! （ADR-044/048 及其修订——编辑从单模态内的第二视图改为浮层栈上的独立
//! 条目，与 WSL 管理模态的编辑层同一套叠放语义）。

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Entity, FocusHandle, Keystroke, Window, div, px, relative};

use crate::connections::SavedConnection;
use zhimaterm_ui::WindowAction;
use zhimaterm_ui::card;
use zhimaterm_ui::input;
use zhimaterm_ui::overlay::{KeyHandling, ModalView, Species};
use zhimaterm_ui::panel;
use zhimaterm_ui::text;
use zhimaterm_ui::ui_rems;

use super::forward::{ForwardEdit, forward_rule_row};
use super::{ConnectForm, ConnectToggle};

/// 需要窗口的模态动作统一签名见 `ui::WindowAction`（连接要开新会话、进编辑
/// 要挪焦点、关闭要还焦点）。
/// 对列表里某一条已保存连接的动作：参数是列表下标。
pub type SavedAction = Rc<dyn Fn(usize, &mut Window, &mut App)>;
/// 列表模态的交互装配：渲染层只依赖回调，不接触应用实体，改的始终是应用
/// 状态机。回调只留需要外壳资源的语义动作。
pub struct ModalActions {
  /// 行上「连接」：直接连（缺口令时由外壳弹输入框或退到编辑模态）
  pub connect_saved: SavedAction,
  /// 行主体点击：打开这条连接的编辑模态（编辑入口在行上，「连接」是显式
  /// 按钮——整行当「连接」热区会误触连出去，见 ADR-048）
  pub edit_saved: SavedAction,
  /// 底栏「新建连接」：打开空白新建态的编辑模态
  pub new_entry: WindowAction,
  /// 关闭弹窗（底栏按钮、点击遮罩）。要窗口：关闭时把焦点还给会话
  pub close: WindowAction,
}

/// 编辑模态的交互装配：保存/返回/删除都落在编辑模态这一层。
pub struct EditActions {
  /// 「保存」（主按钮，回车）：落盘成功后关编辑模态回列表
  pub save: WindowAction,
  /// 「保存并连接」：落盘成功再连，连上把编辑模态与列表模态一起收掉
  pub save_and_connect: WindowAction,
  /// 「返回」（Esc）：丢弃表单改动，关编辑模态回列表
  pub back: WindowAction,
  /// 打开原生文件选择器挑私钥文件，把路径写回「私钥文件」输入框
  pub pick_key_file: WindowAction,
  /// 「删除」：危险确认后忘掉这条编辑中的连接（按编辑 id 定位，不用下标
  /// ——列表刷新前后下标不可靠）
  pub forget: WindowAction,
}

/// SSH 会话模态（ADR-044 接入统一浮层栈）：已保存连接的列表。行主体点击
/// 打开编辑模态（浮层栈上的独立条目，ADR-048 修订），行上「连接」直接连。
pub struct ConnectModal {
  pub actions: ModalActions,
  /// 已保存连接的实体（外壳唯一所有者，这里只读渲染）：忘掉/保存后列表
  /// 要立即刷新，读实体而不是打开时快照
  pub saved: Entity<crate::connections::SavedSources>,
}

impl ConnectModal {
  /// 列表主体：已保存连接一行一条。已保存列表与读盘错误经外壳读取
  /// （归属源在外壳，模态不复制状态，见 ADR-044）。
  fn list_body(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let actions = &self.actions;
    let sources = self.saved.read(cx);
    let (items, saved_error) = (sources.items(), sources.error());

    // 列表单独滚动：存多了也顶不开弹窗（卡片按 max_h 封顶，这里 min_h(0) 让
    // flex 子项肯收缩到内容高度以下）；卡片间距与 WSL 管理列表同档
    let mut list = div()
      .id("saved-connections")
      .flex_1()
      .min_h(px(0.))
      .p(px(10.))
      .flex()
      .flex_col()
      .gap(px(6.))
      .overflow_y_scroll();
    if let Some(message) = saved_error {
      // 读盘失败：没有列表可给，把原因讲清楚；「新建连接」照常能手动填
      list = list.child(panel::error_line(tokens, &format!("保存的连接不可用：{message}")));
    } else if items.is_empty() {
      list = list.child(
        div()
          .flex_1()
          .flex()
          .flex_col()
          .items_center()
          .justify_center()
          .gap(px(4.))
          .py(px(24.))
          .child(
            div()
              .text_size(ui_rems(12.))
              .text_color(gpui::rgb(tokens.fg_secondary))
              .child("还没有保存的连接"),
          )
          .child(muted(tokens, "点底栏「新建连接」添加第一条")),
      );
    } else {
      list = list.children(
        items
          .iter()
          .enumerate()
          .map(|(index, entry)| saved_row(tokens, index, entry, actions)),
      );
    }
    div().flex_1().min_h(px(0.)).flex().flex_col().child(list)
  }

  /// 列表底栏：「新建连接」靠左，「关闭」靠右（弹窗底部动作区的统一规范）。
  fn list_bar(&self, tokens: &zhimaterm_ui::theme::UiTokens) -> gpui::Div {
    let actions = &self.actions;
    let new_entry = panel::secondary_button(tokens, "connect-new-entry", "新建连接", None, {
      let new_entry = actions.new_entry.clone();
      move |_, window, cx| new_entry(window, cx)
    });
    let close = panel::secondary_button(tokens, "connect-close", "关闭", Some("esc"), {
      let close = actions.close.clone();
      move |_, window, cx| close(window, cx)
    });
    panel::dialog_actions([new_entry.into_any_element()], Some(close.into_any_element()))
  }
}

/// 一条连接的编辑模态（ADR-048 修订）：新建或载入的表单，浮层栈上压在列表
/// 模态之上——Esc/「返回」退一层回列表，「删除」在本层动作区（危险确认）。
pub struct ConnectEditModal {
  pub form: Entity<ConnectForm>,
  pub actions: EditActions,
}

impl ConnectEditModal {
  /// 编辑主体：一条连接的全部字段，单栏纵向滚动；四个分区常显，用大标题
  /// 与横线分隔。
  fn edit_body(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let actions = &self.actions;
    // 逐控件交互直调表单实体（ADR-026，与设置表单同一纪律）：外壳只收
    // 语义动作。局部闭包与旧字段同形，渲染站点只换 clone 的来源。
    let form_entity = self.form.clone();
    let toggle = {
      let form = form_entity.clone();
      Rc::new(move |field: ConnectToggle, cx: &mut App| {
        form.update(cx, |form, cx| form.toggle(field, cx));
      })
    };
    let edit_forwards = {
      let form = form_entity.clone();
      Rc::new(move |edit: ForwardEdit, cx: &mut App| {
        form.update(cx, |form, cx| form.edit_forward(edit, cx));
      })
    };
    // 分组结构（better-layout：组间距 ≥ 2× 组内距）：容器 gap(16) 管组间，
    // 每组内部 gap(8)；每组以分区标题 + 横线起手，所有字段常显——填单时
    // 不用先猜哪里能点开，也免得错误提示被藏在收起段里。口令类短字段两列
    // 并排压缩竖向高度。
    let mut fields = div().flex().flex_col().gap(px(16.));

    // 组 1：目标。名称放首位——它是列表里认这条连接的标题（ADR-048）
    fields = fields.child(
      div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(section_heading(tokens, "目标", None))
        .child(input::field(tokens, cx, "名称", &form.name))
        .child(input::field(tokens, cx, "主机", &form.host))
        .child(
          div()
            .flex()
            .gap(px(8.))
            .child(div().flex_1().child(input::field(tokens, cx, "端口", &form.port)))
            .child(div().flex_1().child(input::field(tokens, cx, "用户", &form.user))),
        ),
    );

    // 组 2：认证信息（ADR-010/012）：本地 agent 与 agent 转发两个 agent 开关
    // 相邻，加可选的私钥与密码。「都可选」与尝试顺序写在分区说明里；开关旁
    // 提示跟随状态。
    let agent_hint = if form.use_agent {
      "本机 agent 里的钥匙自动参与认证"
    } else {
      "已关闭：只用下面填写的认证信息"
    };
    fields = fields.child(
      div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(section_heading(
          tokens,
          "认证信息",
          Some("都可选；按 agent → 私钥 → 密码 顺序尝试"),
        ))
        // 两个 agent 开关同行（与端口/用户同一套两列节奏）：同是 agent
        // 在认证链里的角色，一个管本地参与，一个管递给远端继续认证
        // （ADR-012）；两侧说明都短，最窄弹窗下半列也放得下
        .child(
          div()
            .flex()
            .gap(px(8.))
            .child(div().flex_1().min_w(px(0.)).child(panel::checkbox(
              tokens,
              "connect-use-agent",
              "使用本地 ssh-agent",
              agent_hint,
              form.use_agent,
              {
                let toggle = toggle.clone();
                move |_, _, cx| toggle(ConnectToggle::UseAgent, cx)
              },
            )))
            .child(div().flex_1().min_w(px(0.)).child(panel::checkbox(
              tokens,
              "connect-forward-agent",
              "转发 agent 到远端",
              "私钥不出本机",
              form.forward_agent,
              {
                let toggle = toggle.clone();
                move |_, _, cx| toggle(ConnectToggle::ForwardAgent, cx)
              },
            ))),
        )
        // 私钥文件：右侧「选择」开原生文件选择器——手输路径容易写错，选一次就到手
        .child(
          div()
            .flex()
            .items_end()
            .gap(px(6.))
            .child(
              div()
                .flex_1()
                .min_w(px(0.))
                .child(input::field(tokens, cx, "私钥文件", &form.key_path)),
            )
            .child(panel::secondary_button(tokens, "connect-pick-key", "选择", None, {
              let pick = actions.pick_key_file.clone();
              move |_, window, cx| pick(window, cx)
            })),
        )
        .child(
          div()
            .flex()
            .gap(px(8.))
            .child(
              div()
                .flex_1()
                .child(input::field(tokens, cx, "私钥口令", &form.key_passphrase)),
            )
            // 密码框自带框内「显示 / 隐藏」：编辑有已存凭据的
            // 条目时，空的框先以星号示意已存有密码，点「显示」
            // 才从钥匙串取回明文
            .child(div().flex_1().child(input::field(tokens, cx, "密码", &form.password))),
        )
        // 输入即保存（ADR-018 修订）：密码框非空保存时写钥匙串，
        // 不再有「记住密码」勾选；忘掉连接仍是删除凭据的唯一出口
        .child(muted(tokens, "输入并保存即写入系统钥匙串；留空沿用已存的")),
    );

    // 组 3：跳板机（ADR-020）：checkbox 只管功能开关——关掉时字段照常显示、
    // 配置保留，只是连接不走跳板。跳板密码不进钥匙串写进分区说明。
    let jump_agent_hint = if form.jump_use_agent {
      "本机 agent 里的钥匙自动参与跳板认证"
    } else {
      "已关闭：只用下面填写的认证信息"
    };
    fields = fields.child(
      div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(section_heading(
          tokens,
          "跳板机",
          Some("连接经跳板转发（ProxyJump）；跳板密码只在内存，不进钥匙串"),
        ))
        .child(panel::checkbox(
          tokens,
          "connect-jump-enabled",
          "经跳板机连接",
          // 跳板链的第二跳要借本机 agent 盖章：依赖关系写在决策现场，
          // 不然用户要到内网机器认证失败才撞见这个开关
          if form.jump_enabled {
            "第二跳登录需要配合认证信息里的「转发 agent 到远端」"
          } else {
            ""
          },
          form.jump_enabled,
          {
            let toggle = toggle.clone();
            move |_, _, cx| toggle(ConnectToggle::JumpEnabled, cx)
          },
        ))
        .child(
          div()
            .flex()
            .gap(px(8.))
            .child(
              div()
                .flex_1()
                .child(input::field(tokens, cx, "跳板主机[:端口]", &form.jump.target)),
            )
            .child(
              div()
                .flex_1()
                .child(input::field(tokens, cx, "跳板用户", &form.jump.user)),
            ),
        )
        .child(panel::checkbox(
          tokens,
          "connect-jump-agent",
          "跳板用本地 ssh-agent",
          jump_agent_hint,
          form.jump_use_agent,
          {
            let toggle = toggle.clone();
            move |_, _, cx| toggle(ConnectToggle::JumpUseAgent, cx)
          },
        ))
        .child(input::field(tokens, cx, "跳板私钥文件", &form.jump.key_path))
        .child(
          div()
            .flex()
            .gap(px(8.))
            .child(
              div()
                .flex_1()
                .child(input::field(tokens, cx, "跳板私钥口令", &form.jump.key_passphrase)),
            )
            .child(
              div()
                .flex_1()
                .child(input::field(tokens, cx, "跳板密码", &form.jump.password)),
            ),
        ),
    );

    // 组 4：端口转发（ADR-011）——规则列表天然占行，组内收窄到 6。
    let mut forward_rows = div().flex().flex_col().gap(px(6.));
    for (index, draft) in form.forwards.iter().enumerate() {
      forward_rows = forward_rows.child(forward_rule_row(tokens, index, draft, &form_entity));
    }
    fields = fields.child(
      div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(section_heading(
          tokens,
          "端口转发",
          Some("建立连接时生效；单条失败不影响会话"),
        ))
        .child(forward_rows)
        .child(div().flex().child(panel::secondary_button(
          tokens,
          "connect-add-forward",
          "添加转发规则",
          None,
          {
            let edit = edit_forwards.clone();
            move |_, _, cx| edit(ForwardEdit::Add, cx)
          },
        ))),
    );

    // 危险操作区（内容末尾）：删除（忘掉连接）放在这里而不是动作区——
    // 动作区只留保存/保存并连接与返回，破坏性动作与提交、离开都隔开；
    // 新建态没有可删的条目，整区不渲染。危险确认在外壳的 forget 动作里叠。
    if form.editing_id().is_some() {
      let forget = actions.forget.clone();
      fields = fields.child(
        div()
          .flex()
          .flex_col()
          .gap(px(8.))
          .p(px(10.))
          .rounded(px(6.))
          .border_1()
          .border_color(gpui::rgb(tokens.border_subtle))
          .child(
            div()
              .text_size(ui_rems(text::META))
              .text_color(gpui::rgb(tokens.danger_text))
              .child("危险操作"),
          )
          .child(
            div()
              .text_size(ui_rems(text::CAPTION))
              .text_color(gpui::rgb(tokens.fg_muted))
              .child("删除后这条连接从列表移除；记住的密码也会从系统钥匙串删除，不可恢复；删除前还会再确认一次。"),
          )
          .child(div().flex().child(panel::danger_button(
            tokens,
            "connect-forget",
            "删除连接",
            None,
            move |_, window, cx| forget(window, cx),
          ))),
      );
    }

    // 内容（含转发规则）高于弹窗时必须能滚动——否则溢出的字段会画到底栏按钮上。
    // min_h(0) 是滚动容器的前提：不写它，flex 子项不肯收缩到内容高度以下。
    let settings = div()
      .id("connect-settings")
      .flex_1()
      .min_w(px(0.))
      .min_h(px(0.))
      .p(px(14.))
      .flex()
      .flex_col()
      .gap(px(10.))
      .overflow_y_scroll()
      .child(fields);
    div().flex_1().min_h(px(0.)).flex().flex_col().child(settings)
  }

  /// 编辑底栏：「保存」（主按钮，回车）与「保存并连接」同排；表单错误行占
  /// 中间，有无都不改变按钮位置；「返回」（Esc）靠右。删除不在这里——它
  /// 属于内容末尾的「危险操作」区（ADR-048 修订）。
  fn edit_bar(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let actions = &self.actions;
    let save = panel::primary_button(tokens, "connect-save", "保存", Some("⏎"), {
      let save = actions.save.clone();
      move |_, window, cx| save(window, cx)
    });
    let save_and_connect = panel::secondary_button(tokens, "connect-save-connect", "保存并连接", None, {
      let save_and_connect = actions.save_and_connect.clone();
      move |_, window, cx| save_and_connect(window, cx)
    });
    let back = panel::secondary_button(tokens, "connect-back", "返回", Some("esc"), {
      let back = actions.back.clone();
      move |_, window, cx| back(window, cx)
    });
    // w_full：不撑满则中间弹簧没有空间，左右分组失效。中间只放与字段无关的
    // 错误（钥匙串、落盘）；字段级错误贴在各自标签旁
    div()
      .w_full()
      .flex()
      .items_center()
      .gap(px(8.))
      .child(save)
      .child(save_and_connect)
      .child(
        div()
          .flex_1()
          .min_w(px(0.))
          .children(form.bottom_bar_error().map(|error| panel::error_line(tokens, error))),
      )
      .child(back)
  }
}

impl ModalView for ConnectModal {
  fn species(&self) -> Species {
    Species::Modal
  }

  fn title(&self) -> Option<gpui::SharedString> {
    Some("SSH 会话".into())
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    self.list_body(&tokens, cx).into_any_element()
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    self.list_bar(&tokens).into_any_element()
  }

  /// 大分区模态：宽度跟随窗口（上下限是硬边界——小窗口下弹窗不能溢出，超宽屏
  /// 上也不能撑成满屏面板）。列表高度随条目数长到八成窗高封顶后内部滚动。
  /// 内容区不套内边距、纵向伸展（视图自带 padding）。
  fn card(&self, window: &Window, cx: &App) -> gpui::Div {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    card::Card::new(&tokens)
      .header(card::title(&tokens, "SSH 会话"))
      .full_content()
      .content(self.content(window, cx))
      .actions(self.actions(cx))
      .build()
      .w(relative(0.55))
      .min_w(px(520.))
      .max_w(px(720.))
      .min_h(px(240.))
      .max_h(relative(0.8))
  }

  fn key_action(&self, key: &Keystroke, _cx: &App) -> KeyHandling {
    // 列表没有输入框，回车不认；Esc 与遮罩关弹窗走默认裁决
    zhimaterm_ui::overlay::default_key_action(key)
  }

  /// 列表没有输入框，Tab 焦点环为空。
  fn focus_ring(&self, _cx: &App) -> Vec<FocusHandle> {
    Vec::new()
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }

  fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
    self
  }
}

impl ModalView for ConnectEditModal {
  fn species(&self) -> Species {
    Species::Modal
  }

  fn title(&self) -> Option<gpui::SharedString> {
    Some("连接设置".into())
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    self.edit_body(&tokens, cx).into_any_element()
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    self.edit_bar(&tokens, cx).into_any_element()
  }

  /// 定高八成窗高：切转发类型、增删规则时弹窗尺寸不跳；宽度与列表模态同档，
  /// 叠放切换不跳宽。
  fn card(&self, window: &Window, cx: &App) -> gpui::Div {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    card::Card::new(&tokens)
      .header(card::title(&tokens, "连接设置"))
      .full_content()
      .content(self.content(window, cx))
      .actions(self.actions(cx))
      .build()
      .w(relative(0.55))
      .min_w(px(520.))
      .max_w(px(720.))
      .h(relative(0.8))
      .min_h(px(440.))
      .max_h(px(760.))
  }

  /// 回车保存（落盘回列表），Esc 退一层回列表——编辑模态压在列表模态之上，
  /// 退一层才合直觉；遮罩点击关掉整个连接 UI（默认裁决）。
  fn key_action(&self, key: &Keystroke, _cx: &App) -> KeyHandling {
    if zhimaterm_ui::overlay::bare_key(key) {
      if key.key.eq_ignore_ascii_case("enter") {
        let save = self.actions.save.clone();
        return KeyHandling::Action(Rc::new(move |window, cx| save(window, cx)));
      }
      if key.key.eq_ignore_ascii_case("escape") {
        let back = self.actions.back.clone();
        return KeyHandling::Action(Rc::new(move |window, cx| back(window, cx)));
      }
    }
    KeyHandling::None
  }

  /// 焦点环沿表单字段走。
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
/// 比段标题更暗一档的说明文字（段标题本身走共享的
/// [`panel::section_header`]）。
fn muted(tokens: &zhimaterm_ui::theme::UiTokens, text: &str) -> gpui::Div {
  div()
    .text_size(ui_rems(10.))
    .text_color(gpui::rgb(tokens.fg_faint))
    .child(text.to_owned())
}

/// 分区标题：大号题名 + 右侧说明，下面一条横线把标题与字段隔开。段与段之间
/// 只靠横线与留白区分——所有字段常显，不做收起展开。
fn section_heading(tokens: &zhimaterm_ui::theme::UiTokens, title: &str, note: Option<&str>) -> gpui::Div {
  div()
    .flex()
    .flex_col()
    .gap(px(6.))
    .child(
      div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
          div()
            .text_size(ui_rems(13.))
            .text_color(gpui::rgb(tokens.fg))
            .child(title.to_owned()),
        )
        .children(note.map(|note| muted(tokens, note))),
    )
    .child(zhimaterm_ui::horizontal_divider(tokens))
}

/// 一行保存的连接：行卡片与 WSL 管理列表同款（描边圆角卡片、主行 + 副行），
/// 行主体点击打开这条连接的编辑模态；行尾的「连接」是显式按钮——上一版
/// 「行本身不可点」防的是整行热区误触连出去，行主体改载编辑后热区不再指
/// 连接，连接回到按钮上（ADR-048 修订）。
///
/// 两行：上行是名称（没起名就是目标串），下行是目标串（起过名时）与素材摘要。
fn saved_row(
  tokens: &zhimaterm_ui::theme::UiTokens,
  index: usize,
  entry: &SavedConnection,
  actions: &ModalActions,
) -> gpui::Div {
  // 只有密码认证且没记住的条目点「连接」会先要密码，先讲清楚（口令不落盘，
  // ADR-002）；记住了的（ADR-018）钥匙串自动回填，不再是「需输入」
  let mut hint = entry.credentials.label();
  if entry.credentials.password_only() && !entry.remember_password {
    hint.push_str(" · 需输入");
  }
  if entry.forward_agent {
    hint.push_str(" · 转发 agent");
  }
  if !entry.forwards.is_empty() {
    hint.push_str(&format!(" · {} 条转发", entry.forwards.len()));
  }
  let secondary = if entry.name.is_some() {
    format!("{} · {hint}", entry.target_label())
  } else {
    hint
  };

  // 行主体点击开编辑；「删除」在编辑模态动作区，列表行上不再有
  let (edit_saved, edit_index) = (actions.edit_saved.clone(), index);
  let line = div()
    .flex()
    .items_center()
    .gap(px(12.))
    .child(
      panel::clickable(tokens, ("connect-row", index), move |_, window, cx| {
        edit_saved(edit_index, window, cx)
      })
      .flex_1()
      .min_w(px(0.))
      .flex()
      .flex_col()
      .gap(px(2.))
      .child(
        div()
          .overflow_hidden()
          .text_ellipsis()
          .text_size(ui_rems(text::BODY))
          .text_color(gpui::rgb(tokens.fg_value))
          .child(entry.display_name()),
      )
      .child(
        div()
          .overflow_hidden()
          .text_ellipsis()
          .text_size(ui_rems(text::CAPTION))
          .text_color(gpui::rgb(tokens.fg_muted))
          .child(secondary),
      ),
    )
    // 连接是这一行的主要动作：行内显式按钮（与 WSL 列表同一枚组件）
    .child({
      let connect_saved = actions.connect_saved.clone();
      panel::row_button(
        tokens,
        ("connect-saved", index),
        "连接",
        false,
        true,
        Rc::new(move |window, cx| connect_saved(index, window, cx)),
      )
    });

  // 行卡片：与 WSL 管理列表同一几何（内边距/圆角/描边/底色）
  div()
    .w_full()
    .px(px(10.))
    .py(px(8.))
    .rounded(px(6.))
    .border_1()
    .border_color(gpui::rgb(tokens.border_subtle))
    .bg(gpui::rgb(tokens.bg_row))
    .flex()
    .flex_col()
    .gap(px(8.))
    .child(line)
}
