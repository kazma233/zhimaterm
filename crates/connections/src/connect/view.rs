//! 连接弹窗：列表模态与编辑模态两个浮层条目的渲染与 `ModalView` 接入
//! （ADR-044/048 及其修订——编辑从单模态内的第二视图改为浮层栈上的独立
//! 条目，与 WSL 管理模态的编辑层同一套叠放语义）。

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Entity, FocusHandle, KeyDownEvent, Keystroke, Role, Window, div, point, px, relative};

use crate::connections::SavedConnection;
use zhimaterm_ui::WindowAction;
use zhimaterm_ui::canvas;
use zhimaterm_ui::card;
use zhimaterm_ui::focus_ring;
use zhimaterm_ui::icon;
use zhimaterm_ui::input;
use zhimaterm_ui::menu;
use zhimaterm_ui::overlay::{KeyHandling, ModalView, Species};
use zhimaterm_ui::panel;
use zhimaterm_ui::text;
use zhimaterm_ui::{radius, space, ui_rems};

use super::forward::{ForwardEdit, forward_rule_row};
use super::{ConnectControl, ConnectForm, ConnectPreset, ConnectTab, ConnectToggle, preset_labels};

/// 标题行「⋯」菜单的唯一条目：渲染与键盘拾取共用同一份动作，
/// 避免浮层与按键各写一遍「收起菜单 + 交给外壳确认删除」。
fn delete_menu_entries(form: Entity<ConnectForm>, forget: WindowAction) -> Vec<menu::MenuEntry> {
  vec![menu::MenuEntry::danger_item(
    "删除连接",
    Rc::new(move |window, cx| {
      form.update(cx, |form, cx| form.close_delete_menu(cx));
      forget(window, cx);
    }),
  )]
}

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

/// 编辑模态里的两个逐控件交互回调（ADR-026/073）：渲染层只拿语义动作，
/// 不接触应用实体。类型别名收拢 `Rc<dyn Fn>`，避免每处签名都展开一遍。
type ToggleAction = Rc<dyn Fn(ConnectToggle, &mut App)>;
type ForwardEditAction = Rc<dyn Fn(ForwardEdit, &mut App)>;

/// 编辑模态的交互装配：保存/返回/删除都落在编辑模态这一层。
pub struct EditActions {
  /// 「保存」（主按钮，回车）：落盘成功后关编辑模态回列表
  pub save: WindowAction,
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
  /// 页首说明：tab 已承担标题，页内只留一行生效时机 / 依赖关系。
  fn page_note(tokens: &zhimaterm_ui::theme::UiTokens, note: &str) -> gpui::Div {
    div()
      .text_size(ui_rems(text::CAPTION))
      .text_color(gpui::rgb(tokens.fg_muted))
      .child(note.to_owned())
  }

  /// 顶部 tab bar（ADR-073）：容器持焦、裸 ←/→ 切页；点 tab 把焦点落回容器，
  /// 避免焦点留在切走那一页已摘出树的输入框上。
  fn tab_bar(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Stateful<gpui::Div> {
    let form = self.form.read(cx);
    let current = form.tab();
    let tab_focus = form.tab_focus();
    let form_entity = self.form.clone();
    let rows = ConnectTab::ALL.iter().map(|tab| {
      let form = form_entity.clone();
      let focus = tab_focus.clone();
      let has_error = form.read(cx).tab_has_error(*tab, cx);
      let index = tab.index();
      panel::tab(
        tokens,
        ("connect-tab", index),
        tab.title(),
        *tab == current,
        has_error,
        move |_, window, cx| {
          form.update(cx, |form, cx| form.select_tab(*tab, cx));
          window.focus(&focus, cx);
        },
      )
      .debug_selector(move || format!("connect-tab-{index}"))
    });
    let move_form = form_entity.clone();
    div()
      .id("connect-tabs")
      .role(Role::TabList)
      .aria_label("连接设置分类")
      .track_focus(&tab_focus)
      .focus_visible(|style| style.shadow(focus_ring(tokens)))
      .on_key_down(move |event: &KeyDownEvent, _, cx| {
        let step = match event.keystroke.key.as_str() {
          "left" => -1,
          "right" => 1,
          _ => return,
        };
        if !zhimaterm_ui::overlay::bare_key(&event.keystroke) {
          return;
        }
        move_form.update(cx, |form, cx| form.move_tab(step, cx));
        cx.stop_propagation();
      })
      .flex()
      .items_center()
      .gap(ui_rems(space::XXS))
      .px(ui_rems(space::MD))
      .pt(ui_rems(space::SM))
      .border_b_1()
      .border_color(gpui::rgb(tokens.border_divider))
      .children(rows)
  }

  /// 行为设置的一行档位（ADR-073）：标签 + 分段控件；组持焦时 ←/→ 换档，
  /// 点段后焦点落回组，Tab 环里只有一个落点。
  fn preset_row(
    &self,
    tokens: &zhimaterm_ui::theme::UiTokens,
    id_base: &'static str,
    label: &str,
    preset: ConnectPreset,
    cx: &App,
  ) -> gpui::Div {
    let form = self.form.read(cx);
    let labels = preset_labels(preset);
    let selected = form.preset_index(preset);
    let focus = form.preset_focus(preset);
    let form_entity = self.form.clone();
    let click_focus = focus.clone();
    let segmented = panel::segmented(tokens, id_base, labels, selected, {
      let form = form_entity.clone();
      move |index, window, cx| {
        form.update(cx, |form, cx| form.pick_preset(preset, index, cx));
        window.focus(&click_focus, cx);
      }
    });
    let form_key = form_entity;
    div()
      .flex()
      .flex_col()
      .gap(ui_rems(space::XS))
      .child(card::label(tokens, label))
      .child(
        div()
          .track_focus(&focus)
          .focus_visible(|style| style.shadow(focus_ring(tokens)))
          .on_key_down(move |event: &KeyDownEvent, _, cx| {
            let step = match event.keystroke.key.as_str() {
              "left" => -1,
              "right" => 1,
              _ => return,
            };
            if !zhimaterm_ui::overlay::bare_key(&event.keystroke) {
              return;
            }
            form_key.update(cx, |form, cx| form.move_preset(preset, step, cx));
            cx.stop_propagation();
          })
          .child(segmented),
      )
  }

  /// 目标页：名称 / 主机 / 端口 / 用户 / 备注。
  fn target_page(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .child(input::field(tokens, cx, "名称", &form.name))
      .child(input::field(tokens, cx, "主机", &form.host))
      .child(
        div()
          .flex()
          .gap(px(8.))
          .child(div().flex_1().child(input::field(tokens, cx, "端口", &form.port)))
          .child(div().flex_1().child(input::field(tokens, cx, "用户", &form.user))),
      )
      .child(input::field(tokens, cx, "备注", &form.note))
  }

  /// 认证页（ADR-010/012）：agent 与 agent 转发两个开关相邻，加可选的私钥与
  /// 密码；尝试顺序写在页首说明。
  fn auth_page(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App, toggle: &ToggleAction) -> gpui::Div {
    let form = self.form.read(cx);
    let actions = &self.actions;
    let agent_hint = if form.use_agent {
      "本机 agent 里的钥匙自动参与认证"
    } else {
      "已关闭：只用下面填写的认证信息"
    };
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .child(Self::page_note(tokens, "都可选；按 agent → 私钥 → 密码 顺序尝试"))
      .child(
        div()
          .flex()
          .gap(px(8.))
          .child(
            div().flex_1().min_w(px(0.)).child(
              panel::checkbox(
                tokens,
                "connect-use-agent",
                "使用本地 ssh-agent",
                agent_hint,
                form.use_agent,
                {
                  let toggle = toggle.clone();
                  move |_, _, cx| toggle(ConnectToggle::UseAgent, cx)
                },
              )
              .track_focus(&form.use_agent_focus),
            ),
          )
          .child(
            div().flex_1().min_w(px(0.)).child(
              panel::checkbox(
                tokens,
                "connect-forward-agent",
                "转发 agent 到远端",
                "私钥不出本机",
                form.forward_agent,
                {
                  let toggle = toggle.clone();
                  move |_, _, cx| toggle(ConnectToggle::ForwardAgent, cx)
                },
              )
              .track_focus(&form.forward_agent_focus),
            ),
          ),
      )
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
          .child(
            panel::secondary_button(tokens, "connect-pick-key", "选择", None, {
              let pick = actions.pick_key_file.clone();
              move |_, window, cx| pick(window, cx)
            })
            .track_focus(&form.pick_key_focus),
          ),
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
          .child(div().flex_1().child(input::field(tokens, cx, "密码", &form.password))),
      )
      .child(muted(tokens, "输入并保存即写入系统钥匙串；留空沿用已存的"))
  }

  /// 跳板页（ADR-020）：开关 + 独立目标与认证信息；跳板密码只在内存。
  fn jump_page(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App, toggle: &ToggleAction) -> gpui::Div {
    let form = self.form.read(cx);
    let jump_agent_hint = if form.jump_use_agent {
      "本机 agent 里的钥匙自动参与跳板认证"
    } else {
      "已关闭：只用下面填写的认证信息"
    };
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .child(Self::page_note(
        tokens,
        "连接经跳板转发（ProxyJump）；跳板密码只在内存，不进钥匙串",
      ))
      .child(
        panel::checkbox(
          tokens,
          "connect-jump-enabled",
          "经跳板机连接",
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
        )
        .track_focus(&form.jump_enabled_focus),
      )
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
      .child(
        panel::checkbox(
          tokens,
          "connect-jump-agent",
          "跳板用本地 ssh-agent",
          jump_agent_hint,
          form.jump_use_agent,
          {
            let toggle = toggle.clone();
            move |_, _, cx| toggle(ConnectToggle::JumpUseAgent, cx)
          },
        )
        .track_focus(&form.jump_use_agent_focus),
      )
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
      )
  }

  /// 转发页（ADR-011）：规则列表天然占行，组内收窄到 6。
  fn forward_page(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App, edit: &ForwardEditAction) -> gpui::Div {
    let form = self.form.read(cx);
    let form_entity = self.form.clone();
    let mut rows = div().flex().flex_col().gap(px(6.));
    for (index, draft) in form.forwards.iter().enumerate() {
      rows = rows.child(forward_rule_row(tokens, index, draft, &form_entity));
    }
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .child(Self::page_note(tokens, "建立连接时生效；单条失败不影响会话"))
      .child(rows)
      .child(
        div().flex().child(
          panel::secondary_button(tokens, "connect-add-forward", "添加转发规则", None, {
            let edit = edit.clone();
            move |_, _, cx| edit(ForwardEdit::Add, cx)
          })
          .track_focus(&form.add_forward_focus),
        ),
      )
  }

  /// 高级页（ADR-073）：连接行为与终端选择；全部只影响下次连接。
  fn advanced_page(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App, toggle: &ToggleAction) -> gpui::Div {
    let form = self.form.read(cx);
    div()
      .flex()
      .flex_col()
      .gap(px(10.))
      .child(Self::page_note(tokens, "以下设置只影响下次连接；运行中的会话不热更"))
      .child(self.preset_row(tokens, "connect-keepalive", "保活间隔", ConnectPreset::Keepalive, cx))
      .child(muted(tokens, "关 = 不发心跳，半开连接只能等 TCP 超时发现"))
      .child(self.preset_row(
        tokens,
        "connect-reconnect",
        "自动重连次数",
        ConnectPreset::Reconnect,
        cx,
      ))
      .child(muted(tokens, "关 = 不自动重连；手动 R 仍可用"))
      .child(self.preset_row(tokens, "connect-timeout", "连接超时", ConnectPreset::Timeout, cx))
      .child(muted(
        tokens,
        "整次连接预算（含跳板）；等待主机密钥确认与输入密码的时间不计",
      ))
      .child(input::field(tokens, cx, "TERM", &form.term))
      .child(muted(tokens, "常用：xterm-256color / xterm / screen-256color / vt100"))
      .child(
        panel::checkbox(
          tokens,
          "connect-compression",
          "压缩",
          "开启后占用 CPU，慢链路更划算；默认关",
          form.compression,
          {
            let toggle = toggle.clone();
            move |_, _, cx| toggle(ConnectToggle::Compression, cx)
          },
        )
        .track_focus(&form.compression_focus),
      )
  }

  /// 编辑主体：顶部 tab bar + 当前页；各页独立滚动（元素 id 带 tab 下标）。
  fn edit_body(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form_entity = self.form.clone();
    let toggle: ToggleAction = {
      let form = form_entity.clone();
      Rc::new(move |field: ConnectToggle, cx: &mut App| {
        form.update(cx, |form, cx| form.toggle(field, cx));
      })
    };
    let edit_forwards: ForwardEditAction = {
      let form = form_entity.clone();
      Rc::new(move |edit: ForwardEdit, cx: &mut App| {
        form.update(cx, |form, cx| form.edit_forward(edit, cx));
      })
    };
    let tab = self.form.read(cx).tab();
    let page = match tab {
      ConnectTab::Target => self.target_page(tokens, cx),
      ConnectTab::Auth => self.auth_page(tokens, cx, &toggle),
      ConnectTab::Jump => self.jump_page(tokens, cx, &toggle),
      ConnectTab::Forward => self.forward_page(tokens, cx, &edit_forwards),
      ConnectTab::Advanced => self.advanced_page(tokens, cx, &toggle),
    };
    div()
      .flex_1()
      .min_h(px(0.))
      .flex()
      .flex_col()
      .child(self.tab_bar(tokens, cx))
      .child(
        div()
          .id(("connect-page", tab.index()))
          .role(Role::TabPanel)
          .aria_label(tab.title())
          .flex_1()
          .min_w(px(0.))
          .min_h(px(0.))
          .p(px(14.))
          .flex()
          .flex_col()
          .gap(px(10.))
          .overflow_y_scroll()
          .child(page),
      )
  }

  /// 编辑底栏：「保存」（主按钮，回车）；表单错误行占中间，有无都不改变按钮
  /// 位置；「返回」（Esc）靠右。删除在标题行菜单（ADR-073）。
  fn edit_bar(&self, tokens: &zhimaterm_ui::theme::UiTokens, cx: &App) -> gpui::Div {
    let form = self.form.read(cx);
    let actions = &self.actions;
    let save = panel::primary_button(tokens, "connect-save", "保存", Some("⏎"), {
      let save = actions.save.clone();
      move |_, window, cx| save(window, cx)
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

  /// 定高八成窗高：切 tab、增删规则时弹窗尺寸不跳；宽度与列表模态同档，
  /// 叠放切换不跳宽。标题行右侧是删除菜单（仅编辑既有条目时出现，ADR-073）。
  fn card(&self, window: &Window, cx: &App) -> gpui::Div {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    let form = self.form.read(cx);
    let mut header = div()
      .flex()
      .items_center()
      .gap(px(8.))
      .child(card::title(&tokens, "连接设置"))
      .child(div().flex_1());
    if form.editing_id().is_some() {
      let menu_form = self.form.clone();
      let menu_focus = form.menu_focus.clone();
      let bounds = form.delete_menu_bounds().clone();
      header = header.child(
        panel::clickable_named(&tokens, "connect-actions", "连接操作", move |_, _, cx| {
          menu_form.update(cx, |form, cx| form.toggle_delete_menu(cx));
        })
        .track_focus(&menu_focus)
        .aria_expanded(form.delete_menu_open())
        .px(ui_rems(space::XS))
        .py(ui_rems(space::XXS))
        .rounded(px(radius::CONTROL))
        .hover(|style| style.bg(gpui::rgb(tokens.bg_hover)))
        .child(icon::ellipsis(text::TITLE, tokens.fg_secondary))
        .child(canvas::bounds_recorder(bounds)),
      );
    }
    card::Card::new(&tokens)
      .header(header)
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

  /// 标题行删除菜单浮层（ADR-073）：菜单开着时画全窗遮罩（点外部只收菜单）
  /// 与锚在「⋯」按钮下缘的菜单。菜单项的动作由外壳的 forget 承接（危险确认）。
  fn floaters(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    let form = self.form.read(cx);
    if !form.delete_menu_open() {
      return Vec::new();
    }
    let bounds = form.delete_menu_bounds().get();
    let click = point(bounds.origin.x, bounds.origin.y + bounds.size.height);
    let cursor = form.delete_menu_cursor().clone();
    let items = delete_menu_entries(self.form.clone(), self.actions.forget.clone());
    let dismiss_form = self.form.clone();
    vec![
      menu::context_menu_backdrop(move |_: &mut Window, cx: &mut App| {
        dismiss_form.update(cx, |form, cx| form.close_delete_menu(cx));
      })
      .into_any_element(),
      menu::context_menu(
        &tokens,
        "connect-delete-menu",
        click,
        window.viewport_size(),
        &cursor,
        items,
      )
      .into_any_element(),
    ]
  }

  /// 菜单开着时方向键/Enter/Esc 归菜单；否则回车保存（焦点在复选框/菜单按钮
  /// 上时按控件语义分派），Esc 退一层回列表。
  fn key_action(&self, key: &Keystroke, cx: &App) -> KeyHandling {
    if zhimaterm_ui::overlay::bare_key(key) && self.form.read(cx).delete_menu_open() {
      let entries = delete_menu_entries(self.form.clone(), self.actions.forget.clone());
      let cursor = self.form.read(cx).delete_menu_cursor().clone();
      match menu::route_menu_keys(key, &entries, &cursor) {
        menu::MenuKeyOutcome::Moved => {
          let form = self.form.clone();
          return KeyHandling::Action(Rc::new(move |_, cx| {
            form.update(cx, |_, cx| cx.notify());
          }));
        }
        menu::MenuKeyOutcome::Close => {
          let form = self.form.clone();
          return KeyHandling::Action(Rc::new(move |_, cx| {
            form.update(cx, |form, cx| form.close_delete_menu(cx));
          }));
        }
        menu::MenuKeyOutcome::Picked(index) => {
          let pick = match entries.get(index) {
            Some(menu::MenuEntry::Item(item)) => item.on_pick.clone(),
            _ => return KeyHandling::Action(Rc::new(|_, _| {})),
          };
          return KeyHandling::Action(Rc::new(move |window, cx| pick(window, cx)));
        }
        // 菜单开着时上下/Enter 一律不进下层（单条菜单重复按上下也消费）
        menu::MenuKeyOutcome::Consumed => {
          return KeyHandling::Action(Rc::new(|_, _| {}));
        }
        menu::MenuKeyOutcome::None => {}
      }
    }
    if zhimaterm_ui::overlay::bare_key(key) {
      if key.key.eq_ignore_ascii_case("enter") {
        let form = self.form.clone();
        let save = self.actions.save.clone();
        let pick_key = self.actions.pick_key_file.clone();
        return KeyHandling::Action(Rc::new(move |window, cx| {
          let control = form.read(cx).focused_control(window);
          if let Some(toggle) = control.and_then(ConnectControl::toggle) {
            form.update(cx, |form, cx| form.toggle(toggle, cx));
            return;
          }
          match control {
            Some(ConnectControl::DeleteMenu) => {
              form.update(cx, |form, cx| form.toggle_delete_menu(cx));
            }
            Some(ConnectControl::PickKeyFile) => pick_key(window, cx),
            Some(ConnectControl::AddForward) => {
              form.update(cx, |form, cx| form.edit_forward(ForwardEdit::Add, cx));
            }
            None => save(window, cx),
            // 其余控件已由 toggle() 覆盖
            Some(_) => {}
          }
        }));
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

/// 一行保存的连接：行卡片与 WSL 管理列表同款（描边圆角卡片、主行 + 副行），
/// 行主体点击打开这条连接的编辑模态；行尾的「连接」是显式按钮——上一版
/// 「行本身不可点」防的是整行热区误触连出去，行主体改载编辑后热区不再指
/// 连接，连接回到按钮上（ADR-048 修订）。
///
/// 两行主体：上行是名称（没起名就是目标串），下行是目标串（起过名时）与素材摘要；
/// 有备注（ADR-073）时再补第三行，没有备注不占行高。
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
      )
      .children(
        entry
          .note
          .as_deref()
          .filter(|note| !note.trim().is_empty())
          .map(|note| {
            div()
              .overflow_hidden()
              .text_ellipsis()
              .text_size(ui_rems(text::CAPTION))
              .text_color(gpui::rgb(tokens.fg_faint))
              .child(note.to_owned())
          }),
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

#[cfg(test)]
mod tests {
  use std::rc::Rc;

  use gpui::AppContext;
  use zhimaterm_ui::WindowAction;
  use zhimaterm_ui::menu::MenuEntry;

  use super::{ConnectForm, delete_menu_entries};

  /// 标题行菜单只有「删除连接」一项且是危险色（ADR-073）；新建态表单
  /// 不进入这条路径由 `editing_id` 判定，渲染层只在编辑态挂入口。
  #[gpui::test]
  fn delete_menu_has_one_dangerous_item(cx: &mut gpui::TestAppContext) {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    let noop: WindowAction = Rc::new(|_, _| {});
    let entries = delete_menu_entries(form, noop);
    assert_eq!(entries.len(), 1, "菜单只放删除连接");
    match &entries[0] {
      MenuEntry::Item(item) => {
        assert_eq!(item.label, "删除连接");
        assert!(item.danger, "删除必须用危险色");
      }
      MenuEntry::Separator => panic!("单项菜单不应有分隔线"),
    }
  }
}
