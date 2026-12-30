//! 右侧运行面板（ADR-080）：本地默认 Shell 格的进程树与监听端口视图。
//!
//! 每个 `ProbeReady` 会话一个实例，由 `TerminalView` 创建。实体自己持有
//! [`ProbeHandle`]：运行面板展开且本格是活动标签的聚焦格时起采样段并在
//! 自己的异步循环里收样本，切走即停——空闲本地格不挂常驻轮询源。面板不再
//! 自带宽度的停靠外壳：宽度归外壳右侧停靠列统一持有（ADR-080），面板只画内容。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
  App, Bounds, ClipboardItem, Context, ElementId, IntoElement, ListAlignment, ListState, Render, Window, div, list, px,
};

use zhimaterm_base::config_paths::{abbreviate_home_prefix, home_dir};
use zhimaterm_local::probe::{ProbeEvent, ProbeHandle, ProbeSample};
use zhimaterm_ui::human_bytes;
use zhimaterm_ui::text;
use zhimaterm_ui::theme::{UiTokens, tokens};
use zhimaterm_ui::{card, panel, space, tooltip, ui_rems};

/// 树导线每格宽度：树根是会话 shell 本身，后代沿真实父子链每层一格（谁拉起了谁
/// 一眼可见）；格中点画竖线，相邻行对齐成连续线。
const TREE_INDENT: f32 = 12.0;
/// 勾线横线距行顶的距离（界面字号单位）：对准首行文字的视觉中线。行高随
/// 字号缩放，这里跟着 ui_rems 走而不是固定像素。
const TREE_TICK_Y: f32 = 11.0;

/// 详情弹层里「已复制」文字变绿的停留时长。
const COPIED_FLASH: Duration = Duration::from_millis(1200);

enum ProbeState {
  /// 采样段已起、首拍未到（≤2 秒空窗）
  Sampling,
  Live(Arc<ProbeSample>),
  Failed(String),
}

/// 详情弹层的目标：进程详情，或端口详情（端口 + 占用它的进程）。
#[derive(Clone, Copy)]
enum Detail {
  Process(u32),
  Port { port: u16, pid: u32 },
}

impl Detail {
  fn pid(&self) -> u32 {
    match self {
      Detail::Process(pid) | Detail::Port { pid, .. } => *pid,
    }
  }
}

/// 详情弹层里「结束进程」的状态：确认是面板内的二次弹层（确认弹窗
/// 同款，叠在详情弹层之上）。不走全局浮层栈——那是窗口级居中大卡片的空间，
/// 与面板级详情卡脱节（实机否决）；不走详情卡内就地切换——丢掉「正在确认
/// 什么」的上下文。发送后的反馈就地显示；状态只属于当前打开的详情，切换或
/// 关闭即清。
enum KillState {
  /// 已点「结束进程」，等二次确认弹层
  Confirm,
  /// 信号已发出，等下一拍采样确认退场（弹层由退场检测自动关闭）
  Sent,
  Failed(String),
}

/// 详情弹层的一行：标签、值（None = 该项不适用）、是否整行展示（长路径/命令）。
type DetailField = (&'static str, Option<String>, bool);

pub struct ProbePanelView {
  handle: std::sync::Arc<ProbeHandle>,
  /// 采样是否在跑：运行面板展开且本格是活动标签的聚焦格时为真，切走即停。
  active: bool,
  state: ProbeState,
  /// 进程树 + 端口行的虚拟化列表状态（gpui `list`）：只渲染视口附近的行。
  /// 拖宽面板时每帧重排整棵列表是「卡」的根源（几百个进程每帧全量布局 +
  /// 全量文本截断）；列表元素只在可见区间内测量，宽度变化只重建可见项。
  list_state: ListState,
  /// 列表里每行对应的数据（进程树平铺 + 端口段），由样本派生；与
  /// `list_state` 的 item 下标一一对应，渲染闭包按它取行。
  rows: Rc<Vec<ProbeRow>>,
  /// 详情弹层的焦点作用域根：弹层打开时焦点可以落在它身上（ADR-043）
  detail_focus: gpui::FocusHandle,
  /// 二次确认弹层的焦点作用域根：叠在详情弹层之上，作用域独立
  kill_focus: gpui::FocusHandle,
  /// 面板自身 bounds：详情/确认弹层的宽度按它出，窄面板里不溢出。
  panel_bounds: Rc<Cell<Bounds<gpui::Pixels>>>,
  font: gpui::Font,
  /// 详情弹层正在展示的目标；进程退场/端口消失时由下一拍采样顺手关闭
  detail: Option<Detail>,
  /// 弹层内「结束进程」的状态，与 detail 同生命周期
  kill: Option<KillState>,
  /// 详情弹层里刚复制的字段标签，该字段文字变绿；到时自动清除
  copied: Option<&'static str>,
  /// 每次复制递增：清除定时器只清自己那一次，连点时后一次的变绿不被前一次的
  /// 定时器提前抹掉
  copy_generation: u64,
}

/// 列表的一行：进程树平铺项，或端口段（小节标题 / 端口行 / 空态提示）。
enum ProbeRow {
  Process {
    process: zhimaterm_local::probe::ProbeProcess,
    depth: usize,
    guides: RowGuides,
  },
  PortHeader(String),
  Port {
    port: u16,
    pid: u32,
    addrs: String,
    process: String,
  },
  Hint(String),
}

impl ProbePanelView {
  pub fn new(handle: std::sync::Arc<ProbeHandle>, font: gpui::Font, cx: &mut gpui::Context<Self>) -> Self {
    Self {
      handle,
      active: false,
      state: ProbeState::Sampling,
      list_state: ListState::new(1, ListAlignment::Top, px(240.)),
      rows: Rc::new(vec![ProbeRow::Hint("采样中…".to_owned())]),
      detail_focus: cx.focus_handle(),
      kill_focus: cx.focus_handle(),
      panel_bounds: Rc::new(Cell::new(Bounds::default())),
      font,
      detail: None,
      kill: None,
      copied: None,
      copy_generation: 0,
    }
  }

  /// 采样启停：运行面板展开且本格为活动标签聚焦格即开，切走即停。
  /// 空闲本地格不挂常驻轮询。
  pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
    if self.active == active {
      return;
    }
    self.active = active;
    if active {
      let events = self.handle.start();
      cx.spawn(async move |this, cx| {
        while let Some(event) = events.recv().await {
          let _ = this.update(cx, |panel, cx| {
            panel.apply_event(event);
            cx.notify();
          });
        }
      })
      .detach();
    } else {
      self.handle.stop();
      self.state = ProbeState::Sampling;
      // 弹层只属于这一次展开：陈旧目标留到下次展开会在首拍后突然复活
      self.detail = None;
      self.kill = None;
      self.rebuild_rows();
    }
    cx.notify();
  }

  /// 焦点是否落在面板的详情/确认弹层里（收起面板时据此把焦点交回终端）。
  pub fn holds_focus(&self, window: &Window, cx: &App) -> bool {
    self.detail_focus.contains_focused(window, cx) || self.kill_focus.contains_focused(window, cx)
  }

  /// 仅测试用：直接指定详情/确认弹层的焦点句柄，供 `holds_focus` 的行为测试
  /// 在无真实弹层渲染的窗口里把焦点放到弹层作用域上。
  #[cfg(test)]
  pub(crate) fn set_overlay_focus_for_test(&mut self, detail_focus: gpui::FocusHandle, kill_focus: gpui::FocusHandle) {
    self.detail_focus = detail_focus;
    self.kill_focus = kill_focus;
  }

  /// 详情/确认卡的宽度：按面板实宽收缩，窄面板里不横向溢出。
  /// 不再保留 240px 下限：窄窗口下面板有效宽度可能远小于 240（ADR-080）。
  /// 宽度来自布局帧写下的面板 bounds，未测到时用默认卡宽；内边距与默认
  /// 卡宽按界面字号缩放（ADR-072），不写裸像素。
  fn card_width(&self, rem_size: gpui::Pixels) -> gpui::Pixels {
    card_width_for(self.panel_bounds.get().size.width, rem_size)
  }

  /// 样本到达后重建虚拟列表的行模型：进程树按 `walk()` 先根序铺平，深度驱动
  /// 缩进与导线；端口段紧随其后。行序不变时保留滚动位置，行数变化时用
  /// `splice` 让列表状态跟上（不重置到顶部）。
  fn rebuild_rows(&mut self) {
    let mut rows = Vec::new();
    match &self.state {
      ProbeState::Live(sample) => {
        let flat = sample.root.walk();
        let depths: Vec<usize> = flat.iter().map(|(_, depth)| *depth).collect();
        let metas = tree_guides(&depths);
        for ((node, depth), guides) in flat.iter().zip(&metas) {
          rows.push(ProbeRow::Process {
            process: node.process.clone(),
            depth: *depth,
            guides: RowGuides {
              ancestor_continues: guides.ancestor_continues.clone(),
              is_last: guides.is_last,
            },
          });
        }
        if let Some(reason) = &sample.ports_unavailable {
          rows.push(ProbeRow::PortHeader("监听端口".to_owned()));
          rows.push(ProbeRow::Hint(format!("端口不可用：{reason}")));
        } else if !sample.ports.is_empty() {
          rows.push(ProbeRow::PortHeader(format!("监听端口 · {}", sample.ports.len())));
          let names: std::collections::HashMap<u32, String> = flat
            .iter()
            .map(|(node, _)| (node.process.pid, node.process.name.clone()))
            .collect();
          for port in &sample.ports {
            rows.push(ProbeRow::Port {
              port: port.port,
              pid: port.pid,
              addrs: format_addrs(&port.addrs),
              process: names.get(&port.pid).cloned().unwrap_or_else(|| "未知进程".to_owned()),
            });
          }
        }
      }
      ProbeState::Sampling => rows.push(ProbeRow::Hint("采样中…".to_owned())),
      ProbeState::Failed(reason) => rows.push(ProbeRow::Hint(reason.clone())),
    }
    let old = self.rows.len();
    let new = rows.len();
    if old == new {
      // 行数不变：按新内容原地替换，行高变化由列表按需重测
      self.rows = Rc::new(rows);
      if old > 0 {
        self.list_state.remeasure_items(0..old);
      }
    } else {
      // 行数变了：只把旧尾部到新尾部这一段交给列表重新测量，前面尽量保留
      self.rows = Rc::new(rows);
      let common = old.min(new);
      if old > common {
        self.list_state.splice(common..old, 0);
      }
      if new > common {
        self.list_state.splice(common..common, new - common);
      }
      if common > 0 {
        self.list_state.remeasure_items(0..common);
      }
    }
  }

  fn apply_event(&mut self, event: ProbeEvent) {
    match event {
      ProbeEvent::Sample(sample) => {
        let sample = Arc::new(sample);
        // 弹层挂最新拍的事实上：进程已退场 / 端口行已消失就关掉，不渲染
        // 陈旧事实（kill 发出后目标退场也走这条路径收尾弹层）
        if let Some(detail) = &self.detail
          && !detail_alive(detail, &sample)
        {
          self.detail = None;
          self.kill = None;
        }
        self.state = ProbeState::Live(sample);
        self.rebuild_rows();
      }
      ProbeEvent::Failed(reason) => {
        self.state = ProbeState::Failed(reason);
        self.rebuild_rows();
      }
    }
  }

  /// 执行结束进程：复核用的可执行路径从最新拍取；目标已退场就不发（下一拍
  /// 本来就会关弹层）。结果就地反馈，成功后的退场交给采样闭环。
  fn send_kill(&mut self, cx: &mut Context<Self>) {
    let Some(detail) = self.detail else { return };
    let ProbeState::Live(sample) = &self.state else {
      return;
    };
    let Some(process) = sample.root.find(detail.pid()) else {
      return;
    };
    let exe = process.process.exe_path.clone();
    self.kill = Some(match self.handle.kill(detail.pid(), exe.as_deref()) {
      Ok(()) => KillState::Sent,
      Err(error) => KillState::Failed(format!("{error:#}")),
    });
    cx.notify();
  }
}

impl Render for ProbePanelView {
  fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
    let palette = tokens(cx);

    // 右侧运行面板（ADR-080）的内容：宽度由外壳右侧停靠列决定。
    // relative 是详情弹层的定位基准；overflow_hidden 是最后一道边界——行内容
    // 是外部进程数据，任何一处宽度失手都不能画出面板。
    let mut column = div()
      .relative()
      .size_full()
      .overflow_hidden()
      .flex()
      .flex_col()
      .text_size(ui_rems(text::BODY))
      .text_color(gpui::rgb(palette.fg))
      .child(self.render_header(&palette))
      .child(self.render_body(&palette, cx));

    if let Some(overlay) = self.render_detail(&palette, window.rem_size(), cx) {
      column = column.child(overlay);
    }
    if let Some(overlay) = self.render_kill_confirm(&palette, window.rem_size(), cx) {
      column = column.child(overlay);
    }

    column.child(zhimaterm_ui::canvas::bounds_recorder(self.panel_bounds.clone()))
  }
}

impl ProbePanelView {
  fn render_header(&self, palette: &UiTokens) -> gpui::Div {
    let summary = match &self.state {
      ProbeState::Sampling => "采样中…".to_owned(),
      ProbeState::Live(sample) => {
        let rows = sample.root.walk();
        let total: u64 = rows.iter().map(|(node, _)| node.process.rss_bytes.unwrap_or(0)).sum();
        format!("{} 个进程 · 合计 {}", rows.len(), human_bytes(total))
      }
      ProbeState::Failed(_) => "不可用".to_owned(),
    };
    div()
      .flex_none()
      .px(px(10.))
      .py(px(8.))
      .flex()
      .items_baseline()
      .gap(px(8.))
      .border_b_1()
      .border_color(gpui::rgb(palette.border_subtle))
      .child(
        div()
          .text_size(ui_rems(text::BODY))
          .text_color(gpui::rgb(palette.fg_value))
          .child("本地进程"),
      )
      .child(
        div()
          .flex_1()
          .min_w(px(0.))
          .overflow_hidden()
          .text_ellipsis()
          .text_size(ui_rems(text::META))
          .text_color(gpui::rgb(if matches!(self.state, ProbeState::Failed(_)) {
            palette.danger_text
          } else {
            palette.fg_muted
          }))
          .child(summary),
      )
  }

  /// 面板主体：单列滚动区——进程树在前、端口段紧随其后，合并内容超出面板
  /// 高度时整体滚动（用户口径：端口不钉底、中间不留空）。无监听端口时端口
  /// 段整个不渲染；端口区不可用只显示原因。
  ///
  /// 用 gpui 的虚拟化 `list` 渲染：只测量与绘制视口附近的行。之前把所有行
  /// 一次性建成 div 子元素，拖宽面板时每帧重排几百个进程行 + 全量文本截断，
  /// 比左侧会话栏的几行列表慢得多。
  fn render_body(&self, palette: &UiTokens, cx: &Context<Self>) -> impl IntoElement {
    let rows = self.rows.clone();
    let font = self.font.clone();
    let detail = self.detail;
    let palette = palette.clone();
    let entity = cx.entity();
    let home = home_dir();
    list(self.list_state.clone(), move |ix, _window, _cx| {
      let palette = &palette;
      let Some(row) = rows.get(ix) else {
        return div().into_any_element();
      };
      match row {
        ProbeRow::Process { process, depth, guides } => {
          let pid = process.pid;
          let selected = matches!(detail, Some(Detail::Process(p)) if p == pid);
          let entity = entity.clone();
          let style = ProcessRowStyle {
            palette,
            font: &font,
            selected,
            home: home.as_deref(),
          };
          render_process_row(&style, process, *depth, guides, move |_, _, cx| {
            entity.update(cx, |panel, cx| {
              panel.detail = Some(Detail::Process(pid));
              panel.kill = None;
              panel.copied = None;
              cx.notify();
            });
          })
          .into_any_element()
        }
        ProbeRow::PortHeader(title) => section_header(palette, title).into_any_element(),
        ProbeRow::Port {
          port,
          pid,
          addrs,
          process,
        } => {
          let port_no = *port;
          let pid = *pid;
          let selected = matches!(detail, Some(Detail::Port { port: p, pid: q }) if p == port_no && q == pid);
          let entity = entity.clone();
          let tip = format!("端口 {port_no}\n绑定地址：{addrs}\n进程：{process} · {pid}");
          // 整行可点开端口详情，交互与进程行同款。根必须 w_full：
          // 列表项以 MaxContent 语义测量根元素，flex 根不写满会缩成内容宽，
          // hover 背景只盖住文字、地址列也拿不到剩余宽度。
          div()
            .id(format!("probe-port-row-{port_no}-{pid}"))
            .debug_selector(move || format!("probe-port-row-{port_no}-{pid}"))
            .hover(move |style| style.bg(gpui::rgb(palette.bg_row_hover)))
            .when(selected, |row| row.bg(gpui::rgb(palette.bg_hover)))
            .on_click(move |_, _, cx| {
              entity.update(cx, |panel, cx| {
                panel.detail = Some(Detail::Port { port: port_no, pid });
                panel.kill = None;
                panel.copied = None;
                cx.notify();
              });
            })
            .hoverable_tooltip(tooltip::note(tip))
            .w_full()
            .px(px(10.))
            .py(px(3.))
            .flex()
            .items_center()
            .gap(px(8.))
            .font(font.clone())
            .child(
              div()
                .flex_none()
                .text_color(gpui::rgb(palette.fg_value))
                .child(port_no.to_string()),
            )
            .child(
              div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_rems(text::META))
                .text_color(gpui::rgb(palette.fg_muted))
                .child(addrs.clone()),
            )
            .child(
              div()
                .flex_none()
                .text_size(ui_rems(text::META))
                .text_color(gpui::rgb(palette.fg_muted))
                .child(format!("{process} · {pid}")),
            )
            .into_any_element()
        }
        ProbeRow::Hint(text) => empty_hint(palette, text).into_any_element(),
      }
    })
    .flex_1()
    .min_h(px(0.))
    .w_full()
    .py(px(4.))
  }

  /// 详情弹层（进程或端口）：面板级遮罩（只盖面板区域）。
  /// 行内文本必须裁剪，完整命令行与可执行路径只有这里放得下——按词自然换行
  /// 不设省略。
  fn render_detail(&self, palette: &UiTokens, rem_size: gpui::Pixels, cx: &Context<Self>) -> Option<gpui::Div> {
    let detail = self.detail?;
    let ProbeState::Live(sample) = &self.state else {
      return None;
    };

    let (title, fields): (String, Vec<DetailField>) = match detail {
      Detail::Process(pid) => {
        let process = &sample.root.find(pid)?.process;
        let fields = vec![
          ("进程 ID", Some(process.pid.to_string()), false),
          ("父进程 ID", Some(process.ppid.to_string()), false),
          ("驻留内存", process.rss_bytes.map(human_bytes), false),
          ("可执行路径", process.exe_path.clone(), true),
          ("启动命令", process.command.clone(), true),
        ];
        (process.name.clone(), fields)
      }
      Detail::Port { port, pid } => {
        let row = sample.ports.iter().find(|row| row.port == port && row.pid == pid)?;
        // 端口行还在但进程可能在竞态窗口被回收：进程字段降级缺失
        let process = sample.root.find(pid);
        let name = process
          .map(|node| node.process.name.clone())
          .unwrap_or_else(|| "已退出".to_owned());
        let mut fields = vec![
          ("端口号", Some(port.to_string()), false),
          ("协议", Some("TCP · LISTEN".to_owned()), false),
          ("绑定地址", Some(format_addrs(&row.addrs)), true),
          ("占用进程", Some(format!("{name} · {pid}")), false),
        ];
        if let Some(process) = process {
          fields.push(("可执行路径", process.process.exe_path.clone(), true));
          fields.push(("启动命令", process.process.command.clone(), true));
        }
        (format!("端口 {port}"), fields)
      }
    };
    let pid = detail.pid();

    // kill 的执行反馈行挂在字段之后（Confirm 态由上层确认弹层盖住，不渲染）：
    // 成功等待中或失败原因
    let kill_line = match &self.kill {
      Some(KillState::Sent) => Some(
        div()
          .text_size(ui_rems(text::META))
          .text_color(gpui::rgb(palette.success))
          .child("已发送结束信号，等待进程退出…"),
      ),
      Some(KillState::Failed(error)) => Some(panel::error_line(palette, error)),
      Some(KillState::Confirm) | None => None,
    };
    let mut content = div().flex().flex_col().gap(px(10.)).children(
      fields
        .into_iter()
        .map(|(label, value, mono)| detail_field(palette, label, value, mono, &self.font, self.copied, cx)),
    );
    if let Some(line) = kill_line {
      content = content.child(line);
    }

    // 根 shell 是会话本体，不给结束入口（杀根 = 杀会话；handle.kill 再拒一次兜底）
    let mut actions: Vec<gpui::AnyElement> = Vec::new();
    if sample.root.process.pid != pid {
      // 首次与重发同走二次确认弹层：确认是执行的唯一入口
      let label = if matches!(self.kill, Some(KillState::Sent | KillState::Failed(_))) {
        "再次结束"
      } else {
        "结束进程"
      };
      actions.push(
        panel::danger_button(
          palette,
          "probe-detail-kill",
          label,
          None,
          cx.listener(|panel, _, _, cx| {
            panel.kill = Some(KillState::Confirm);
            cx.notify();
          }),
        )
        .into_any_element(),
      );
    }

    let card = card::Card::new(palette)
      .width(self.card_width(rem_size))
      .header(card::title(palette, &title))
      .content(content)
      .footer(
        div()
          .text_size(ui_rems(text::CAPTION))
          .text_color(gpui::rgb(palette.fg_muted))
          .child("点击任意值复制"),
      )
      .actions(panel::dialog_actions(
        actions,
        Some(
          panel::primary_button(
            palette,
            "probe-detail-close",
            "关闭",
            None,
            cx.listener(|panel, _, _, cx| {
              panel.detail = None;
              panel.kill = None;
              cx.notify();
            }),
          )
          .into_any_element(),
        ),
      ))
      .build();
    let entity = cx.entity();
    Some(panel::modal(palette, card, &self.detail_focus, move |_, cx| {
      entity.update(cx, |panel, cx| {
        panel.detail = None;
        panel.kill = None;
        cx.notify();
      });
    }))
  }

  /// 结束进程的二次确认弹层：面板级遮罩叠在详情弹层之上（同款
  /// 的正文 + 危险按钮），确认即执行，取消/点遮罩回到详情弹层。
  fn render_kill_confirm(&self, palette: &UiTokens, rem_size: gpui::Pixels, cx: &Context<Self>) -> Option<gpui::Div> {
    if !matches!(self.kill, Some(KillState::Confirm)) {
      return None;
    }
    let detail = self.detail?;
    let ProbeState::Live(sample) = &self.state else {
      return None;
    };
    let pid = detail.pid();
    let name = sample
      .root
      .find(pid)
      .map(|node| node.process.name.clone())
      .unwrap_or_else(|| "已退出".to_owned());

    // 正文与不可恢复警示分两行，警示行 danger 色
    let content = div()
      .flex()
      .flex_col()
      .gap(px(6.))
      .child(
        div()
          .text_size(ui_rems(text::BODY))
          .min_w(px(0.))
          .child(format!("将结束进程 {name}（{pid}）。")),
      )
      .child(
        div()
          .text_size(ui_rems(text::CAPTION))
          .text_color(gpui::rgb(palette.danger_text))
          .child("此操作不可恢复"),
      );

    let card = card::Card::new(palette)
      .width(self.card_width(rem_size))
      .header(card::title(palette, "结束进程"))
      .content(content)
      .actions(panel::dialog_actions(
        [panel::danger_button(
          palette,
          "probe-kill-confirm",
          "结束",
          None,
          cx.listener(|panel, _, _, cx| panel.send_kill(cx)),
        )
        .into_any_element()],
        Some(
          panel::secondary_button(
            palette,
            "probe-kill-cancel",
            "取消",
            None,
            cx.listener(|panel, _, _, cx| {
              panel.kill = None;
              cx.notify();
            }),
          )
          .into_any_element(),
        ),
      ))
      .build();
    let entity = cx.entity();
    Some(panel::modal(palette, card, &self.kill_focus, move |_, cx| {
      entity.update(cx, |panel, cx| {
        panel.kill = None;
        cx.notify();
      });
    }))
  }
}

/// 端口段小节标题：横线 + 左侧标题（字号层级与顶部「本地进程」标签呼应）。
/// 端口行可点开后端口段有了自己的交互身份，纯细线不足以表达「另一类内容」。
///
/// 上下间距用 padding 不用 margin：这是虚拟列表的项根，gpui `list` 以项根
/// 的 border-box 高度推进下一项，根上的 margin 不计入高度，内容会溢出到
/// 下一项下面（悬停底色一盖就把标题下半截切掉）。横向同理要 `w_full`，
/// 否则 flex 根按内容宽收缩，分隔线只剩文字那么长。
fn section_header(palette: &UiTokens, title: &str) -> gpui::Div {
  div()
    .debug_selector(|| "probe-port-header".to_owned())
    .w_full()
    .pt(px(8.))
    .pb(px(2.))
    .px(px(10.))
    .child(
      div()
        .w_full()
        .pt(px(4.))
        .border_t_1()
        .border_color(gpui::rgb(palette.border_subtle))
        .flex()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(palette.fg_value))
        .child(title.to_owned()),
    )
}

/// 详情/确认卡的宽度：面板实宽减左右各 `space::LG` 内边距，不低于 0；
/// 面板尚未布局（宽为 0）时用默认卡宽。去掉 240px 下限（ADR-080）：窄窗口
/// 下面板有效宽度可能远小于 240，卡必须跟着面板收缩。内边距与默认卡宽
/// 按界面字号缩放（ADR-072）：`rem_size` 是窗口当前根字号。
fn card_width_for(panel_width: gpui::Pixels, rem_size: gpui::Pixels) -> gpui::Pixels {
  if panel_width > px(0.) {
    (panel_width - ui_rems(space::LG).to_pixels(rem_size) * 2.).max(px(0.))
  } else {
    ui_rems(300.).to_pixels(rem_size)
  }
}

/// 弹层目标在最新拍里是否仍然成立：进程在树内，或 (端口, 进程) 行还在——
/// 同端口换了别的进程接管也算过期（详情绑定的是那个进程，不是端口本身）。
fn detail_alive(detail: &Detail, sample: &zhimaterm_local::probe::ProbeSample) -> bool {
  match detail {
    Detail::Process(pid) => sample.root.find(*pid).is_some(),
    Detail::Port { port, pid } => sample.ports.iter().any(|row| row.port == *port && row.pid == *pid),
  }
}

/// 一行进程的样式与上下文（调用方随列表项构造一次）：收拢调色、字体、
/// 选中态与 home 前缀，行渲染本身只关心进程数据与树的几何。
struct ProcessRowStyle<'a> {
  palette: &'a UiTokens,
  font: &'a gpui::Font,
  selected: bool,
  home: Option<&'a std::path::Path>,
}

/// 一行进程：横向两段——树导线列（│├└，深度驱动）+ 内容列。内容列内部是
/// flex_col：上行「名称 + PID + 驻留内存」，命令行（若有）作下行。内容两行都是
/// 外部进程数据、长度不可控，全部 overflow_hidden 收敛，任何宽度失手都不能画出
/// 面板。行可点击打开详情弹层——行内文本必须裁剪，完整内容只有弹层放得下。
///
/// 根必须 `w_full`：gpui `list` 以 MaxContent 语义测量每一项的根元素，
/// flex 根不写满会缩成内容宽——hover 背景只盖住文字，命令行拿不到剩余宽度
/// 就被祖先裁掉，既没有省略号也点不到整行。
///
/// 命令行与可执行路径的长文本显示：
/// - home 前缀缩成 `~`（与侧栏标题同一写法，见 `abbreviate_home_prefix`），
///   路径常见前缀 `/Users/<name>` 省掉后文件名与关键目录段仍能露出；
/// - 超宽用 `text_ellipsis_middle`（首尾都留：路径开头的目录层级与末尾的
///   文件名/扩展名都要能认出，中间省略）；比纯尾部省略更接近路径类 UI 的
///   惯例（首部保留磁盘/主目录，尾部保留文件名）；
/// - 副行挂限宽 tooltip，悬停可读完整原文（与进程名/路径的详情弹层互补）。
fn render_process_row(
  style: &ProcessRowStyle<'_>,
  process: &zhimaterm_local::probe::ProbeProcess,
  depth: usize,
  guides: &RowGuides,
  on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let palette = style.palette;
  let font = style.font;
  let home = style.home;
  let selected = style.selected;
  let pid = process.pid;
  let rss = process.rss_bytes.map(human_bytes).unwrap_or_else(|| "—".to_owned());
  let mut row = div()
    .id(("probe-process-row", pid))
    .debug_selector(move || format!("probe-process-row-{pid}"))
    .hover(move |style| style.bg(gpui::rgb(palette.bg_row_hover)))
    .when(selected, |row| row.bg(gpui::rgb(palette.bg_hover)))
    .on_click(on_click)
    .w_full()
    .flex()
    .pr(px(10.))
    .py(px(2.));

  // 导线列：前 depth-1 格是祖先延续线，最后是自己格的 └/├ 勾线；树根
  // （depth 0）无导线。所有格子的竖线都在格中点，跨行对齐成一条
  if depth > 0 {
    let mut columns = div().flex_none().flex();
    for continues in &guides.ancestor_continues {
      columns = columns.child(tree_guide_cell(
        palette,
        if *continues {
          GuideCell::Through
        } else {
          GuideCell::Blank
        },
      ));
    }
    columns = columns.child(tree_guide_cell(
      palette,
      if guides.is_last {
        GuideCell::EndTick
      } else {
        GuideCell::BranchTick
      },
    ));
    row = row.child(columns);
  }

  let mut content = div()
    .flex_1()
    .min_w(px(0.))
    .flex()
    .flex_col()
    .gap(px(1.))
    .pl(if depth == 0 { px(10.) } else { px(5.) })
    .child(
      div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
          div()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .items_baseline()
            .gap(px(6.))
            .font(font.clone())
            .child(
              div()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(gpui::rgb(palette.fg_value))
                .child(process.name.clone()),
            )
            .child(
              div()
                .flex_none()
                .text_size(ui_rems(text::CAPTION))
                .text_color(gpui::rgb(palette.fg_muted))
                .child(process.pid.to_string()),
            ),
        )
        .child(
          div()
            .flex_none()
            .text_size(ui_rems(text::META))
            .text_color(gpui::rgb(palette.fg_value))
            .child(rss),
        ),
    );
  // 命令行副行只在零信息量时不显示：与进程名重复的 argv0（截图里「pi」下面
  // 又一行「pi」）观感是孤儿行；macOS 的命令行是完整 argv（sysctl），无参数
  // 的路径也有信息量，照常占第二行。展示前把文本里的 home 前缀缩成 `~`
  // （argv 串可能是路径开头也可能是参数，按空白分段处理），完整原文进 tooltip。
  if let Some(command) = process.command.as_deref().filter(|command| *command != process.name) {
    let shown = abbreviate_command(command, home);
    // tooltip 给完整原文：行内缩写成 `~` 只是省宽度，完整路径仍要可查
    let tip = command.to_owned();
    content = content.child(
      div()
        .id(("probe-process-command", pid))
        .debug_selector(move || format!("probe-process-command-{pid}"))
        .hoverable_tooltip(tooltip::note(tip))
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(palette.fg_muted))
        .font(font.clone())
        .child(shown),
    );
  }
  row.child(content)
}

/// 命令行/路径展示文本：按空白切段，每段若以 home 目录开头就缩成 `~`；
/// 其余原样。只做展示，详情弹层与复制仍保留完整原文。
fn abbreviate_command(command: &str, home: Option<&std::path::Path>) -> String {
  let Some(home) = home else {
    return command.to_owned();
  };
  let mut out = String::with_capacity(command.len());
  let mut rest = command;
  while !rest.is_empty() {
    let word_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (word, after_word) = rest.split_at(word_end);
    let ws_end = after_word
      .find(|character: char| !character.is_whitespace())
      .unwrap_or(after_word.len());
    let (whitespace, after) = after_word.split_at(ws_end);
    out.push_str(&abbreviate_home_prefix(word, Some(home)));
    out.push_str(whitespace);
    rest = after;
  }
  out
}

/// 一行的树导线元数据，从先根序推导（[`tree_guides`]）。
struct RowGuides {
  /// 第 1..depth 层祖先是否延续竖线：该层祖先非末子（后面还有兄弟子树）时线要
  /// 穿过本行。第 0 层是根，根没有自己的勾行，不占一格
  ancestor_continues: Vec<bool>,
  /// 自己是否末子：决定自己格画 └ 还是 ├
  is_last: bool,
}

/// 从先根序的深度序列推导每行树导线元数据。末子判定：向后找第一条深度不大于
/// 自己的行——是同深度即兄弟（非末子），是更浅祖先或不存在即末子；紧邻下一条
/// 可能是自己长子，说明不了问题。不需要再单独遍历树。
fn tree_guides(depths: &[usize]) -> Vec<RowGuides> {
  let mut ancestor_is_last: Vec<bool> = Vec::new();
  depths
    .iter()
    .enumerate()
    .map(|(i, &depth)| {
      let is_last = depths[i + 1..]
        .iter()
        .find(|&&next| next <= depth)
        .is_none_or(|&next| next < depth);
      let ancestor_continues = ancestor_is_last
        .get(1..depth)
        .unwrap_or(&[])
        .iter()
        .map(|ancestor_is_last| !ancestor_is_last)
        .collect();
      ancestor_is_last.truncate(depth);
      ancestor_is_last.push(is_last);
      RowGuides {
        ancestor_continues,
        is_last,
      }
    })
    .collect()
}

/// 树导线的一格（宽 [`TREE_INDENT`]）。竖线一律画在格中点，相邻行的格子拼起来
/// 就是对齐的连续线；勾线（├/└）在首行文字的视觉中线处出横线，「末子」横线以下
/// 不再画竖线。线段是 1px 的实色块——绝对定位盒子不给尺寸就是零尺寸，border
/// 无处可画。
fn tree_guide_cell(palette: &UiTokens, cell: GuideCell) -> gpui::Div {
  let line = gpui::rgb(palette.border_subtle);
  let mid = px(TREE_INDENT / 2.0);
  let tick_y = ui_rems(TREE_TICK_Y);
  let vertical = |stop_at_tick: bool| {
    let segment = div().absolute().left(mid).top_0().w(px(1.)).bg(line);
    if stop_at_tick {
      segment.h(tick_y)
    } else {
      segment.bottom_0()
    }
  };
  let horizontal = || div().absolute().left(mid).top(tick_y).right_0().h(px(1.)).bg(line);
  let base = div().flex_none().relative().w(px(TREE_INDENT));
  match cell {
    GuideCell::Blank => base,
    GuideCell::Through => base.child(vertical(false)),
    GuideCell::EndTick => base.child(vertical(true)).child(horizontal()),
    GuideCell::BranchTick => base.child(vertical(false)).child(horizontal()),
  }
}

/// 树导线格型：空白（末子祖先之后不再延续）、通高竖线（祖先还有后续兄弟，
/// 线要穿过本行去连更下面的兄弟子树）、└（自己是末子）、├（还有兄弟跟在后面）。
enum GuideCell {
  Blank,
  Through,
  EndTick,
  BranchTick,
}

/// 详情字段：小标签 + 值。值不裁剪不省略——完整展示是弹层的存在理由，超宽
/// 按词自然换行；命令行、路径用等宽字体。有值的字段点击即复制整段，文字短暂
/// 变绿作反馈；缺失值（—）没有可复制的内容，不接点击。
fn detail_field(
  palette: &UiTokens,
  label: &'static str,
  value: Option<String>,
  mono: bool,
  font: &gpui::Font,
  copied: Option<&'static str>,
  cx: &Context<ProbePanelView>,
) -> gpui::Div {
  let value_color = if copied == Some(label) {
    palette.success
  } else {
    palette.fg
  };
  let text_block = |text: String| {
    let block = div()
      .min_w(px(0.))
      .text_size(ui_rems(text::META))
      .text_color(gpui::rgb(value_color))
      .child(text);
    if mono { block.font(font.clone()) } else { block }
  };
  let value_element: gpui::AnyElement = match value {
    Some(text) => {
      let clipboard_text = text.clone();
      // id 必须按字段区分：gpui 的点击识别把 mouse_down 状态存在元素 id 上，
      // 同 id 的元素共用一份，mouse_up 时被别的字段先取走，点击就丢了
      div()
        .id(ElementId::Name(format!("probe-detail-{label}").into()))
        .rounded(px(3.))
        .hover(move |style| style.bg(gpui::rgb(palette.bg_row_hover)))
        .on_click(cx.listener(move |panel, _, _, cx| {
          cx.write_to_clipboard(ClipboardItem::new_string(clipboard_text.clone()));
          panel.copy_generation += 1;
          let generation = panel.copy_generation;
          panel.copied = Some(label);
          cx.notify();
          cx.spawn(async move |this, cx| {
            smol::Timer::after(COPIED_FLASH).await;
            let _ = this.update(cx, |panel, cx| {
              if panel.copy_generation == generation {
                panel.copied = None;
                cx.notify();
              }
            });
          })
          .detach();
        }))
        .child(text_block(text))
        .into_any_element()
    }
    None => text_block("—".to_owned()).into_any_element(),
  };
  div()
    .flex()
    .flex_col()
    .gap(px(2.))
    .min_w(px(0.))
    .child(
      div()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(palette.fg_muted))
        .child(label),
    )
    .child(value_element)
}

/// 地址列表的合并文本：v4 原样、v6 带方括号，` + ` 连接（v4 通配显示 `*`）。
fn format_addrs(addrs: &[std::net::IpAddr]) -> String {
  addrs
    .iter()
    .map(|addr| match addr {
      std::net::IpAddr::V4(addr) if addr.is_unspecified() => "*".to_owned(),
      std::net::IpAddr::V4(addr) => addr.to_string(),
      std::net::IpAddr::V6(addr) => format!("[{addr}]"),
    })
    .collect::<Vec<_>>()
    .join(" + ")
}

fn empty_hint(palette: &UiTokens, text: &str) -> gpui::Div {
  div()
    .px(px(10.))
    .py(px(6.))
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(palette.fg_muted))
    .child(text.to_owned())
}

#[cfg(test)]
mod tests {
  use super::{Detail, abbreviate_command, card_width_for, detail_alive, tree_guides};
  use gpui::px;
  use zhimaterm_local::probe::{ProbePort, ProbeProcess, ProbeSample, ProcessNode};

  /// 详情/确认弹层的焦点作用域是否持焦：真实窗口里弹层根节点 `track_focus`
  /// 了这两个句柄之一（ADR-043）。`holds_focus` 的契约是「焦点落在弹层内」，
  /// 测试用 `set_overlay_focus_for_test` 把窗口焦点指到句柄上验证。
  #[gpui::test]
  fn holds_focus_follows_the_detail_or_kill_overlay_scope(cx: &mut gpui::TestAppContext) {
    use gpui::prelude::*;
    use gpui::{Entity, FocusHandle, Render, Window};
    use std::sync::Arc;

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));

    struct Harness {
      panel: Entity<super::ProbePanelView>,
      outside: FocusHandle,
    }
    impl Render for Harness {
      fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div()
          .size_full()
          .child(self.panel.clone())
          .child(gpui::div().track_focus(&self.outside))
      }
    }

    let handle = Arc::new(zhimaterm_local::probe::ProbeHandle::new(std::process::id()));
    let panel = cx.new(|cx| super::ProbePanelView::new(handle, gpui::font("monospace"), cx));
    let outside = cx.update(|cx| cx.focus_handle());
    let window = cx.add_window(|_, _| Harness {
      panel: panel.clone(),
      outside: outside.clone(),
    });
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);

    let (detail_focus, kill_focus) = vcx.update(|_, cx| (cx.focus_handle(), cx.focus_handle()));
    panel.update(&mut vcx, |panel, _| {
      panel.set_overlay_focus_for_test(detail_focus.clone(), kill_focus.clone());
    });
    vcx.update(|window, cx| window.draw(cx).clear(cx));

    // 焦点在面板外：不持焦，收起面板不应把焦点交给终端
    vcx.update(|window, cx| window.focus(&outside, cx));
    assert!(
      !vcx.update(|window, cx| panel.read(cx).holds_focus(window, cx)),
      "焦点在面板外时不持焦"
    );

    // 焦点落在详情弹层作用域上：持焦，收起面板要把焦点交回终端
    vcx.update(|window, cx| window.focus(&detail_focus, cx));
    assert!(
      vcx.update(|window, cx| panel.read(cx).holds_focus(window, cx)),
      "焦点在详情弹层上时持焦"
    );

    // 焦点落在结束进程确认弹层作用域上：同样持焦
    vcx.update(|window, cx| window.focus(&kill_focus, cx));
    assert!(
      vcx.update(|window, cx| panel.read(cx).holds_focus(window, cx)),
      "焦点在确认弹层上时持焦"
    );

    // 回到面板外：再次不持焦
    vcx.update(|window, cx| window.focus(&outside, cx));
    assert!(
      !vcx.update(|window, cx| panel.read(cx).holds_focus(window, cx)),
      "焦点离开弹层后不持焦"
    );
  }
  /// 窄面板里详情/确认卡按面板实宽收缩（ADR-080 去掉 240px 下限）：宽度
  /// 低于 240 时卡跟着变小，不为 0 或负；面板尚未布局（宽 0）时用默认卡宽。
  /// 内边距与默认卡宽按根字号缩放（ADR-072）：默认 12px 根字号下内边距
  /// 左右各 12、默认卡宽 300；根字号放大到 24 时同比例放大。
  #[test]
  fn card_width_shrinks_with_the_panel_and_has_no_floor() {
    let rem = px(12.);
    assert_eq!(card_width_for(px(400.), rem), px(376.), "常规面板：左右各留 12px");
    assert_eq!(card_width_for(px(264.), rem), px(240.), "刚好 240 不触发下限");
    assert_eq!(card_width_for(px(160.), rem), px(136.), "窄面板低于 240 时跟着收缩");
    assert_eq!(card_width_for(px(24.), rem), px(0.), "面板极窄时夹到 0 而不是负数");
    assert_eq!(card_width_for(px(10.), rem), px(0.), "小于内边距时同样夹到 0");
    assert_eq!(card_width_for(px(0.), rem), px(300.), "未布局时用默认卡宽");
    // 根字号放大一倍：内边距与默认卡宽同比例放大，不写死像素
    let big = px(24.);
    assert_eq!(card_width_for(px(0.), big), px(600.), "默认卡宽随字号缩放");
    assert_eq!(
      card_width_for(px(400.), big),
      px(352.),
      "内边距随字号缩放（400 − 24×2）"
    );
  }

  fn node(pid: u32, children: Vec<ProcessNode>) -> ProcessNode {
    ProcessNode {
      process: ProbeProcess {
        pid,
        ppid: 0,
        name: format!("p{pid}"),
        command: None,
        exe_path: None,
        rss_bytes: None,
      },
      children,
    }
  }

  fn sample(root: ProcessNode, ports: Vec<ProbePort>) -> ProbeSample {
    ProbeSample {
      root,
      ports,
      ports_unavailable: None,
    }
  }

  /// 弹层目标的存活性分区：进程按树内归属判定；端口按 (端口, 进程) 二元组
  /// 判定——同端口换了别的进程接管，旧弹层照样过期。
  #[test]
  fn detail_expires_when_target_leaves_latest_sample() {
    let root = node(1, vec![node(2, vec![]), node(3, vec![])]);
    let ports = vec![ProbePort {
      port: 8080,
      pid: 2,
      addrs: vec!["127.0.0.1".parse().unwrap()],
    }];
    let sample = sample(root, ports);

    assert!(detail_alive(&Detail::Process(2), &sample), "树内进程存活");
    assert!(!detail_alive(&Detail::Process(9), &sample), "树外 pid 视为已退场");
    assert!(
      detail_alive(&Detail::Port { port: 8080, pid: 2 }, &sample),
      "端口行在，详情存活"
    );
    assert!(
      !detail_alive(&Detail::Port { port: 8080, pid: 3 }, &sample),
      "同端口换了进程，按 pid 绑定的旧详情过期"
    );
    assert!(
      !detail_alive(&Detail::Port { port: 9999, pid: 2 }, &sample),
      "端口已关闭，详情过期"
    );
  }

  /// 分叉树 root→(A→C, B)：C 行要延续竖线去连下面的 B（A 非末子），C 自己
  /// 是末子 └，B 也是末子 └。
  #[test]
  fn branch_tree_continues_line_to_following_siblings() {
    let metas = tree_guides(&[0, 1, 2, 1]);

    let a = &metas[1];
    assert!(a.ancestor_continues.is_empty(), "深度 1 无祖先列");
    assert!(!a.is_last, "A 后面还有 B：├");

    let c = &metas[2];
    assert_eq!(c.ancestor_continues, vec![true], "A 非末子：C 行延续竖线");
    assert!(c.is_last, "C 是 A 的末子：└");

    let b = &metas[3];
    assert!(b.ancestor_continues.is_empty(), "深度 1 无祖先列");
    assert!(b.is_last);
  }

  /// 单链 root→A→C：A 是末子，它的线到自己的勾为止，C 行祖先列不再画线。
  #[test]
  fn chain_stops_ancestor_line_after_last_child() {
    let metas = tree_guides(&[0, 1, 2]);

    let a = &metas[1];
    assert!(a.ancestor_continues.is_empty());
    assert!(a.is_last, "链上唯一子节点是末子");

    let c = &metas[2];
    assert_eq!(c.ancestor_continues, vec![false], "A 是末子：C 行不延续竖线");
    assert!(c.is_last);
  }

  /// 行必须占满列表宽度：gpui 的 `list` 按 MaxContent 测量每项根元素，flex 根
  /// 不写满会缩成内容宽——hover 背景只盖住文字、行右半空白处点不到，长命令行
  /// 也拿不到可用宽度做省略。这里用真实窗口验证进程行与端口行都铺满面板宽度，
  /// 且点行右侧空白仍能打开详情。
  #[gpui::test]
  fn rows_fill_the_panel_width_and_click_anywhere_on_the_row(cx: &mut gpui::TestAppContext) {
    use gpui::prelude::*;
    use gpui::{Entity, Modifiers, Render, Window, point, size};
    use std::sync::Arc;

    cx.update(|cx| zhimaterm_ui::theme::init(None, cx));

    struct Harness {
      panel: Entity<super::ProbePanelView>,
    }
    impl Render for Harness {
      fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div().size_full().child(self.panel.clone())
      }
    }

    let root = node(
      1,
      vec![ProcessNode {
        process: ProbeProcess {
          pid: 2,
          ppid: 1,
          name: "dev-server".to_owned(),
          command: Some(
            "/Users/tester/Library/Caches/build-cache/93/931e8f2d0c4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a".to_owned(),
          ),
          exe_path: None,
          rss_bytes: Some(1024 * 1024),
        },
        children: vec![],
      }],
    );
    let sample = sample(
      root,
      vec![ProbePort {
        port: 8080,
        pid: 2,
        addrs: vec!["0.0.0.0".parse().unwrap(), "::".parse().unwrap()],
      }],
    );

    let handle = Arc::new(zhimaterm_local::probe::ProbeHandle::new(1));
    let panel = cx.new(|cx| {
      let mut panel = super::ProbePanelView::new(handle, gpui::font("monospace"), cx);
      panel.state = super::ProbeState::Live(Arc::new(sample));
      panel.rebuild_rows();
      panel
    });
    let window = cx.add_window(|_, _| Harness { panel: panel.clone() });
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
    vcx.simulate_resize(size(px(400.), px(300.)));
    vcx.update(|window, cx| window.draw(cx).clear(cx));

    let process = vcx.debug_bounds("probe-process-row-2").expect("进程行已渲染");
    assert_eq!(
      process.size.width,
      px(400.),
      "进程行铺满面板宽度（实测 {:?}）",
      process.size
    );
    let port = vcx.debug_bounds("probe-port-row-8080-2").expect("端口行已渲染");
    assert_eq!(port.size.width, px(400.), "端口行铺满面板宽度（实测 {:?}）", port.size);
    let header = vcx.debug_bounds("probe-port-header").expect("端口小节标题已渲染");
    assert_eq!(
      header.size.width,
      px(400.),
      "小节标题铺满面板宽度（实测 {:?}）",
      header.size
    );
    assert!(
      header.bottom() <= port.top(),
      "小节标题与端口行不重叠（标题底 {:?}，端口行顶 {:?}）",
      header.bottom(),
      port.top()
    );
    let command = vcx.debug_bounds("probe-process-command-2");
    assert!(command.is_some(), "命令行副行已渲染");

    // 点行右侧空白（文字之外）：命中整行，打开对应详情弹层
    let right = point(px(380.), process.center().y);
    vcx.simulate_click(right, Modifiers::default());
    assert!(
      vcx.update(|_, cx| matches!(panel.read(cx).detail, Some(super::Detail::Process(2)))),
      "点进程行右侧空白也能打开详情"
    );
    panel.update(&mut vcx, |panel, _| {
      panel.detail = None;
      panel.kill = None;
    });
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    let port = vcx.debug_bounds("probe-port-row-8080-2").expect("端口行已渲染");
    let right = point(px(380.), port.center().y);
    vcx.simulate_click(right, Modifiers::default());
    assert!(
      vcx.update(|_, cx| matches!(panel.read(cx).detail, Some(super::Detail::Port { port: 8080, pid: 2 }))),
      "点端口行右侧空白也能打开端口详情"
    );
  }

  /// 命令行展示文本的 home 缩写：整段路径开头缩成 `~`，命令行里夹在参数中的
  /// 路径同样缩（空白切段），非 home 路径与相邻字符相同但非边界的路径不动。
  #[test]
  fn command_abbreviates_home_prefixes_per_word() {
    let home = std::path::Path::new("/Users/tester");
    assert_eq!(
      abbreviate_command("/Users/tester/Library/Caches/go-build/93/931e8f2 -v", Some(home)),
      "~/Library/Caches/go-build/93/931e8f2 -v"
    );
    assert_eq!(
      abbreviate_command("go tool dev-server --dir /Users/tester/projects/demo", Some(home)),
      "go tool dev-server --dir ~/projects/demo"
    );
    assert_eq!(
      abbreviate_command("/Users/tester2/proj /tmp/x", Some(home)),
      "/Users/tester2/proj /tmp/x",
      "非 home 子路径（前缀相同但边界不同）原样"
    );
    assert_eq!(
      abbreviate_command("go tool dev-server", None),
      "go tool dev-server",
      "home 未知时原样"
    );
  }
}
