//! 渲染装配：根布局、侧栏行/入口、格区域与锚定浮层。

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
  App, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Render, Role, Size, Window, div,
  px,
};

use crate::views::icons;
use crate::views::panes;
use crate::views::shell;
use crate::views::theme_picker;
use crate::views::title_bar;
use crate::workspace::SplitAxis;
use zhimaterm_ui::font;
use zhimaterm_ui::icon;
use zhimaterm_ui::keys::{
  CloseSession, FocusSidebar, NewSession, NextSession, OpenGallery, OpenRunPanel, OpenSearch, OpenSettings,
  OpenShortcuts, PrevSession, ShowAbout, SplitDown, SplitRight, ToggleSftp,
};
use zhimaterm_ui::menu;
use zhimaterm_ui::overlay::{KeyHandling, overlay_host};
use zhimaterm_ui::text;
use zhimaterm_ui::{panel, radius, space, ui_rems};

use super::modals::theme_picker_actions;
use super::trace;
use super::{SidebarSegment, Tab, ZhimaTermApp};

/// 会话行的拖拽载荷：落点行的 `on_drop` 从它读起点下标，幻影按它画一行快照。
/// 换位本身不在这里——顺序归 `ZhimaTermApp::drop_session`。
#[derive(Clone)]
struct DraggedSession {
  from: usize,
  label: String,
  /// 拖起时的侧栏宽度：幻影浮在侧栏之外没有父宽度约束，不记下来会缩成内容宽
  width: f32,
}

/// 跟随指针的会话行幻影。拖起时由 `on_drag` 构造，松手后随 gpui 的拖拽状态一起丢弃，
/// 这里不持有任何需要清理的东西。
struct DragGhost {
  session: DraggedSession,
}

impl Render for DragGhost {
  fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    shell::render_sidebar_row(
      &tokens,
      &self.session.label,
      true,
      false,
      shell::SessionRowNotice::default(),
    )
    .w(px(self.session.width))
    .opacity(0.85)
  }
}

impl ZhimaTermApp {
  /// 侧栏顶部的图标会话入口（SSH / WSL / 本地，ADR-057 修订）：SVG 图标
  /// SVG 图标入口（侧栏动作行 SSH/WSL/本地 与顶栏右区 快捷键/设置 共用，
  /// ADR-057 修订）：单色 SVG 按 `color` 渲染，语义由 tooltip 补上；共用
  /// [`shell::header_button`] 的固定外框。按下与点击都截断传播——顶栏根
  /// 元素是拖拽区，入口按下不武装拖拽、点击不触发根元素的双击判定（侧栏
  /// 处无副作用，入口行为统一一套）。
  fn svg_icon_entry(
    &self,
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    color: u32,
    open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    cx: &mut Context<Self>,
  ) -> gpui::Stateful<gpui::Div> {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    shell::header_button(
      &tokens,
      id,
      tip,
      cx.listener(move |this, _, window, cx| {
        cx.stop_propagation();
        open(this, window, cx)
      }),
    )
    .tooltip(zhimaterm_ui::tooltip::tip(tip))
    .child(icons::icon(icon).text_color(gpui::rgb(color)))
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
  }

  // 侧栏调宽：手柄在右缘，指针偏移即宽度偏移，夹在允许范围内。
  fn resize_sidebar_to(&mut self, x: f32, cx: &mut Context<Self>) {
    if let Some((start_x, start_width)) = self.sidebar_resizing {
      self.sidebar_width = (start_width + x - start_x).clamp(shell::SIDEBAR_MIN_WIDTH, shell::SIDEBAR_MAX_WIDTH);
      cx.notify();
    }
  }

  // 侧栏会话行的右键（ADR-023/047）：在指针处弹菜单，不切换活动标签——
  /// 右键是「对这一行做点什么」，不是「切过去」。与打开模态同款互斥：
  /// 锚定浮层只能有一个在场。
  fn open_sidebar_menu(&mut self, index: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
    // 互斥：开菜单收主题下拉（反方向由 dismiss_anchored 统一处理）
    self.dismiss_anchored();
    self.sidebar_menu = Some((index, position));
    self.sidebar_menu_cursor.set(None);
    cx.notify();
  }

  // 侧栏右键菜单的遮罩与浮层（ADR-023）：挂在应用根部，遮罩盖住全窗（含
  /// 终端区）——点哪里都只是收菜单，按下不落到任何行或网格。`viewport` 是
  /// 窗口尺寸：根部容器与窗口同原点同大小，指针坐标不用换算。
  fn render_sidebar_menu(
    &self,
    index: usize,
    click: Point<Pixels>,
    viewport: Size<Pixels>,
    cx: &mut Context<Self>,
  ) -> Vec<gpui::AnyElement> {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    let app = cx.entity();
    let rename = Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
      app.update(cx, |this, cx| {
        this.sidebar_menu = None;
        this.open_rename_dialog(index, window, cx);
      });
    });
    let items = vec![menu::MenuEntry::item("重命名", rename)];
    let app = cx.entity();
    let cursor = self.sidebar_menu_cursor.clone();
    vec![
      menu::context_menu_backdrop(move |_, cx| {
        app.update(cx, |this, cx| {
          this.sidebar_menu = None;
          cx.notify();
        });
      })
      .into_any_element(),
      menu::context_menu(&tokens, "sidebar-context-menu", click, viewport, &cursor, items).into_any_element(),
    ]
  }

  // 拖拽分割条：指针位置换算成比例写回布局树（比例在树内夹取）。
  fn drag_divider_to(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
    let Some((tab_index, split)) = self.divider_drag else {
      return;
    };
    let Some(tab) = self.tabs.get_mut(tab_index) else {
      return;
    };
    if tab.tree.drag_divider(self.pane_area.get(), split, x, y) {
      cx.notify();
    }
  }

  /// 结束分割条拖拽。比例只在松手时落盘（ADR-037）：拖拽过程中不写文件。
  fn finish_divider_drag(&mut self, cx: &mut Context<Self>) {
    if self.divider_drag.take().is_some() {
      self.layout_changed(cx);
    }
  }

  // 活动标签的格区域（ADR-014）：按布局树把每格绝对定位，旁边是分割条。
  ///
  /// 格的矩形由渲染帧里的 canvas 记下的区域换算（首次布局前为零矩形，
  /// 此时退回单格铺满，避免闪一帧空白）。拖拽分割条时挂全局鼠标监听，
  /// 指针离开格区域也能继续拖（与侧栏调宽同一模式）。
  fn render_active_tab(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
    let tab_index = self.active;
    let tab = self.tabs.get(tab_index)?;
    let area = self.pane_area.get();
    let actions = self.pane_area_actions(cx);
    Some(panes::render_area(
      &zhimaterm_ui::theme::tokens(cx),
      tab_index,
      area,
      &tab.tree,
      |pane| tab.views.get(&pane).cloned(),
      self.divider_drag.is_some(),
      &actions,
    ))
  }

  /// 格区域的交互装配：渲染层触发的每个动作都回到这里定义的应用方法
  /// （与模态装配同一模式，见 ADR-007）。
  fn pane_area_actions(&self, cx: &Context<Self>) -> panes::AreaActions {
    let tab_index = self.active;
    let app = cx.entity();
    let area_sink = self.pane_area.clone();
    panes::AreaActions {
      focus_pane: {
        let app = app.clone();
        Rc::new(move |pane, cx| app.update(cx, |this, cx| this.focus_pane(tab_index, pane, cx)))
      },
      start_drag: {
        let app = app.clone();
        Rc::new(move |split, cx| {
          app.update(cx, |this, cx| {
            this.divider_drag = Some((tab_index, split));
            cx.notify();
          });
        })
      },
      drag_move: {
        let app = app.clone();
        Rc::new(move |x, y, cx| {
          app.update(cx, |this, cx| this.drag_divider_to(x, y, cx));
        })
      },
      drag_end: {
        let app = app.clone();
        Rc::new(move |cx| {
          app.update(cx, |this, cx| this.finish_divider_drag(cx));
        })
      },
      area_changed: {
        let app = app.clone();
        Rc::new(move |rect, cx| {
          // 区域变化才重画：分屏布局要用新矩形重新换算
          if area_sink.get() != rect {
            area_sink.set(rect);
            app.update(cx, |this, cx| {
              // 格区域变化时把布局几何推给非活动标签：它们不渲染、没有画布
              // 回调，否则 worker 会一直停在 fallback 尺寸等激活
              this.sync_inactive_pane_geometry(cx);
              cx.notify();
            });
          }
        })
      },
    }
  }
}

impl Render for ZhimaTermApp {
  fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    // 窗口标题跟随当前标签聚焦格的标题
    let title = tab_title(self, cx);
    if self.applied_title != title {
      window.set_window_title(title.as_deref().unwrap_or("ZhimaTerm"));
      self.applied_title = title;
    }

    // 启动默认焦点在终端，不是侧栏列表：建造期视图还没挂进派发树，那次
    // window.focus 可能落空。首帧后再补一次；浮层开着时焦点归浮层。
    if self.initial_focus_pending {
      self.initial_focus_pending = false;
      if overlay_host(cx).read(cx).is_empty() {
        self.focus_initial_terminal(window, cx);
      }
    }

    // 会话搜索框的过滤文本（唯一住在输入框实体里，ADR-057 修订）：
    // 侧栏行按它现算，编辑经实体观察者唤醒重画
    let filter = self.session_search.read(cx).text().trim().to_lowercase();
    let rows: Vec<gpui::AnyElement> = self
      .tabs
      .iter()
      .enumerate()
      .filter_map(|(index, tab)| {
        // 标题：用户起的名字优先，否则聚焦格的自动标题（ADR-047/053）
        let label = tab.label(cx);
        let (exited, notice) = tab
          .focused_view()
          .map(|view| {
            // 行徽标（M3）：按会话行表述（UX-33/UX-36）——响铃、通知任一
            // 格即可见，进度取第一格的进行中徽标；只读聚焦格会漏掉分屏
            // 后台格的 OSC 9 / 9;4，切回即被清掉，用户完全看不到
            let view = view.read(cx);
            let bell = tab.views.values().any(|pane| pane.read(cx).bell_pending());
            let notification = tab.views.values().any(|pane| pane.read(cx).notification_pending());
            let progress = tab
              .views
              .values()
              .find_map(|pane| pane.read(cx).progress().and_then(shell::progress_badge));
            (
              view.is_exited(),
              shell::SessionRowNotice {
                bell,
                notification,
                progress,
              },
            )
          })
          .unwrap_or_else(|| (true, shell::SessionRowNotice::default()));
        // 过滤只影响渲染：行仍携带原始下标，✕/激活/拖拽排序都不受影响
        if !session_matches_filter(&label, &filter) {
          return None;
        }
        let bg_drag = tokens.bg_drag;
        let width = self.sidebar_width;
        Some(
          shell::render_sidebar_row(&tokens, &label, index == self.active, exited, notice)
            .id(("session-row", tab.id))
            .role(Role::ListItem)
            .aria_label(label.clone())
            .aria_selected(index == self.active)
            .tooltip(zhimaterm_ui::tooltip::tip(label.clone()))
            .on_mouse_down(
              MouseButton::Left,
              cx.listener(move |this, _, window, cx| {
                // 按下即选中该标签；拖拽排序由 gpui 在指针移过阈值后接管。
                // prevent_default 挡住列表 track_focus 的点击聚焦：鼠标点行
                // 应进终端，不能把焦点留在侧栏。
                window.prevent_default();
                trace::event!("sidebar_click", index);
                this.activate(index, window, cx);
              }),
            )
            // 右键弹这一行的菜单（重命名，ADR-047）；不切标签、不起拖拽
            .on_mouse_down(
              MouseButton::Right,
              cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.open_sidebar_menu(index, event.position, cx);
              }),
            )
            .on_drag(
              DraggedSession {
                from: index,
                label,
                width,
              },
              |session, _, _, cx| {
                cx.new(|_| DragGhost {
                  session: session.clone(),
                })
              },
            )
            // 落点行换成拖拽色；拖回自己原位不算落点，不提示
            .drag_over::<DraggedSession>(move |style, session, _, _| {
              if session.from == index {
                style
              } else {
                style.bg(gpui::rgb(bg_drag))
              }
            })
            .on_drop(cx.listener(move |this, session: &DraggedSession, _, cx| {
              // 标签顺序属于工作区状态（ADR-037）：换了位就落盘
              if this.drop_session(session.from, index) {
                this.layout_changed(cx);
              }
            }))
            .child(
              // ✕ 藏在会话行里：occlude 挡住按下（行不切换、不开始拖拽），
              // 触发走点击语义——松开在 ✕ 上才算
              panel::clickable_named(
                &tokens,
                ("close-session", index),
                "关闭会话",
                cx.listener(move |this, _, window, cx| this.request_close_session(index, window, cx)),
              )
              .px(px(4.))
              .text_color(gpui::rgb(tokens.fg_muted))
              .occlude()
              .child(icon::close(10., tokens.fg_muted)),
            )
            .into_any_element(),
        )
      })
      .collect();
    // 过滤后一行不剩：列表位给占位提示与清空入口（滚动容器的元素 id 不变，
    // 滚动状态不丢）。清空动作只动搜索框，不碰会话。
    let rows = if rows.is_empty() && !filter.is_empty() {
      let clear = cx.listener(|this, _: &ClickEvent, _, cx| {
        this.session_search.update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
      });
      vec![
        div()
          .px(px(6.))
          .py(px(10.))
          .flex()
          .items_center()
          .gap(px(6.))
          .child(
            div()
              .text_size(ui_rems(text::META))
              .text_color(gpui::rgb(tokens.fg_muted))
              .child("无匹配会话"),
          )
          .child(
            panel::clickable_named(&tokens, "clear-session-filter", "清空搜索", clear)
              .text_size(ui_rems(text::META))
              .text_color(gpui::rgb(tokens.accent))
              .hover(|style| style.text_color(gpui::rgb(tokens.fg_bright)))
              .child("清空搜索"),
          )
          .into_any_element(),
      ]
    } else {
      rows
    };

    let active_view = self.render_active_tab(cx);
    // 侧栏右键菜单（ADR-023/047）：挂在根部、盖住全窗；浮层栈在场时它已被收起
    let sidebar_menu = self
      .sidebar_menu
      .map(|(index, click)| self.render_sidebar_menu(index, click, window.viewport_size(), cx))
      .unwrap_or_default();
    // 窗口顶栏（ADR-057）：中区活动会话标题 + 右区全局入口；会话入口已
    // 迁回侧栏顶部动作行（ADR-057 修订）。装配在这里是因为入口回调要触达
    // 外壳方法（pub(super)）；平台部分（拖拽状态机、红绿灯留位、窗口控制
    // 按钮）在 views::title_bar。
    let active_label = self.tabs.get(self.active).map(|tab| tab.label(cx));
    let mut bar_right = vec![
      theme_picker::entry(&tokens, &self.theme_picker, &theme_picker_actions(cx), cx).into_any_element(),
      self
        .svg_icon_entry(
          "shortcuts-entry",
          icons::SHORTCUTS,
          "快捷键",
          tokens.fg_secondary,
          |this, window, cx| this.open_shortcuts_modal(window, cx),
          cx,
        )
        .into_any_element(),
      self
        .svg_icon_entry(
          "entry-settings",
          icons::SETTINGS,
          "设置",
          tokens.fg_secondary,
          |this, window, cx| this.open_settings_form(window, cx),
          cx,
        )
        .into_any_element(),
    ];
    // 组件 gallery 的开发评审入口（ADR-072）：macOS 另有帮助菜单项；Windows
    // /Linux 没有系统菜单栏，顶栏这枚按钮是唯一入口。只挂 debug 构建
    #[cfg(debug_assertions)]
    bar_right.push(
      self
        .svg_icon_entry(
          "gallery-entry",
          icons::GALLERY,
          "界面组件",
          tokens.fg_secondary,
          |this, window, cx| this.overlay_open(Box::new(crate::views::gallery::GalleryModal), window, cx),
          cx,
        )
        .into_any_element(),
    );
    let title_bar = title_bar::render(
      &tokens,
      active_label.as_deref(),
      bar_right,
      &self.title_bar_move_armed,
      window,
      cx,
    );
    // 侧栏顶部：会话 / 运行 / SFTP 三段切换 + 三个新建入口。三段与入口
    // 始终可见——进入工具段后会话列表被替换，新建入口不能跟着消失。
    let focused_view = self.tabs.get(self.active).and_then(Tab::focused_view).cloned();
    let run_badge = focused_view
      .as_ref()
      .is_some_and(|view| view.read(cx).forward_attention());
    let sftp_badge = focused_view
      .as_ref()
      .is_some_and(|view| view.read(cx).history_fresh(cx));
    let selected = self.sidebar_segment;
    let mut segments = div()
      .flex_none()
      .flex()
      .items_center()
      .p(ui_rems(space::XXS))
      .gap(ui_rems(space::XXS))
      .rounded(ui_rems(radius::CONTROL_LG))
      .bg(gpui::rgb(tokens.bg_row));
    for (value, label, badge) in [
      (SidebarSegment::Sessions, "会话", false),
      (SidebarSegment::Run, "运行", run_badge),
      (SidebarSegment::Sftp, "SFTP", sftp_badge),
    ] {
      let active = selected == value;
      segments = segments.child(
        panel::clickable(
          &tokens,
          label,
          cx.listener(move |this, _, window, cx| this.set_sidebar_segment(value, window, cx)),
        )
        .role(Role::RadioButton)
        .aria_label(label)
        .aria_selected(active)
        .px(ui_rems(space::MD))
        .py(ui_rems(space::XXS))
        .rounded(ui_rems(radius::CONTROL))
        .text_size(ui_rems(text::META))
        .flex()
        .items_center()
        .gap(ui_rems(space::XS))
        .when(active, |segment| {
          segment
            .bg(gpui::rgb(tokens.bg_accent))
            .text_color(gpui::rgb(tokens.fg_on_accent))
        })
        .when(!active, |segment| {
          segment
            .text_color(gpui::rgb(tokens.fg_secondary))
            .hover(|style| style.bg(gpui::rgb(tokens.bg_hover)))
        })
        .child(label)
        .children(badge.then(|| {
          div()
            .flex_none()
            .w(px(6.))
            .h(px(6.))
            .rounded(px(3.))
            .bg(gpui::rgb(tokens.warn))
        })),
      );
    }
    let mut sidebar_header = div()
      .flex()
      .items_center()
      .gap_x(ui_rems(space::XS))
      .px(ui_rems(space::MD))
      .py(ui_rems(space::XS))
      .border_b_1()
      .border_color(gpui::rgb(tokens.border_subtle))
      .child(segments)
      .child(div().flex_1());
    sidebar_header = sidebar_header.child(self.svg_icon_entry(
      "entry-ssh",
      icons::SSH,
      "SSH 会话",
      tokens.fg_secondary,
      |this, window, cx| this.open_connect_form(window, cx),
      cx,
    ));
    #[cfg(windows)]
    {
      // WSL 与本地同形（同一控制台图形），以主题 accent 强调色区分
      sidebar_header = sidebar_header.child(self.svg_icon_entry(
        "entry-wsl",
        icons::LOCAL,
        "WSL 管理",
        tokens.accent,
        |this, window, cx| this.open_wsl_page(window, cx),
        cx,
      ));
    }
    sidebar_header = sidebar_header.child(self.svg_icon_entry(
      "entry-local",
      icons::LOCAL,
      "新建本地会话",
      tokens.fg_secondary,
      |this, window, cx| this.open_session(window, cx),
      cx,
    ));

    // 侧栏调宽期间挂全局监听：松开才算结束
    let sidebar_resize_listeners = self.sidebar_resizing.is_some().then(|| {
      let app = cx.entity();
      let app_on_up = app.clone();
      zhimaterm_ui::canvas::mouse_listener_canvas(
        move |event, _, cx| {
          let x = f32::from(event.position.x);
          app.update(cx, |this, cx| this.resize_sidebar_to(x, cx));
        },
        move |_, _, cx| {
          app_on_up.update(cx, |this, cx| {
            this.sidebar_resizing = None;
            cx.notify();
          });
        },
      )
    });

    // 侧栏当前段的内容：会话列表 / 当前格运行信息 / 当前格 SFTP。
    let sidebar_content = match self.sidebar_segment {
      SidebarSegment::Sessions => shell::render_session_list(
        &tokens,
        self.session_search.clone().into_any_element(),
        self.workspace_error.as_deref(),
        rows,
        &self.sidebar_focus,
      )
      .into_any_element(),
      SidebarSegment::Run => match focused_view.as_ref() {
        Some(view) => view.update(cx, |view, cx| view.render_run_panel(&tokens, cx)),
        None => sidebar_empty(&tokens, "没有活动会话", "打开或切换一个会话后再看运行信息").into_any_element(),
      },
      SidebarSegment::Sftp => match focused_view.as_ref().and_then(|view| view.read(cx).sftp_panel_entity()) {
        Some(panel) => div().size_full().child(panel).into_any_element(),
        None => {
          let (title, note) = match focused_view.as_ref() {
            Some(view) if view.read(cx).expects_sftp() && view.read(cx).is_exited() => ("SFTP 已关闭", "会话已结束"),
            Some(view) if view.read(cx).expects_sftp() => ("SFTP 尚未就绪", "连接建立后显示远端文件"),
            _ => ("当前会话没有 SFTP", "SFTP 只随 SSH 会话提供"),
          };
          sidebar_empty(&tokens, title, note).into_any_element()
        }
      },
    };

    div()
      // relative：全窗覆盖件（边缘缩放命中带等）以根为定位基准
      .relative()
      .size_full()
      .flex()
      .flex_col()
      .bg(gpui::rgb(tokens.bg_root))
      // 界面字体在根节点设置，全部界面文字继承；终端网格在自己的
      // 区域里显式用终端字体，不受这里影响
      .font(font::ui_font(
        self.ui_font_family.as_deref().unwrap_or(font::SYSTEM_UI_FONT),
      ))
      .on_key_down(cx.listener(|this, event, window, cx| this.handle_key_down(event, window, cx)))
      // 捕获阶段先于终端：侧栏菜单/主题下拉的 Esc 不能先被终端写进 PTY
      .capture_key_down(cx.listener(|this, event, window, cx| this.capture_sidebar_menu_key(event, window, cx)))
      .capture_key_down(cx.listener(|this, event, window, cx| this.capture_theme_picker_key(event, window, cx)))
      // 会话级快捷键由 keymap 绑定派发到这里（绑定见 input::app_key_bindings）；
      // 应用根总是位于焦点路径上，任何非模态焦点（搜索条、SFTP 面板）都能开/关会话。
      // 浮层栈非空时不响应：`Scope::App` 绑定无上下文、且绑定匹配先于裸键派发，
      // handle_key_down 的浮层分支拦不到它；而模态拥有全部交互（ADR-043/044）——
      // 在它底下开会话会把焦点抢到新格，关会话会删标签或用关闭确认顶掉当前 Dialog
      .on_action(cx.listener(|this, _: &NewSession, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.open_session(window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &CloseSession, window, cx| {
        if !overlay_host(cx).read(cx).is_empty() {
          return;
        }
        // 多格标签：⌘W 先关聚焦格；只剩一格时才是关标签（ADR-014）。
        // 需要确认的目标（未结束 SSH / 全屏程序）先弹确认
        let focused = this
          .tabs
          .get(this.active)
          .map(|tab| (tab.tree.focused(), tab.views.len()));
        match focused {
          Some((pane, panes)) if panes > 1 => this.request_close_pane(this.active, pane, window, cx),
          _ => this.request_close_session(this.active, window, cx),
        }
      }))
      .on_action(cx.listener(|this, _: &FocusSidebar, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.set_sidebar_segment(SidebarSegment::Sessions, window, cx);
          window.focus(&this.sidebar_focus, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &OpenRunPanel, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.set_sidebar_segment(SidebarSegment::Run, window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.open_settings_form(window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &OpenShortcuts, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.open_shortcuts_modal(window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &OpenSearch, window, cx| {
        if !overlay_host(cx).read(cx).is_empty() {
          return;
        }
        if let Some(view) = this.tabs.get(this.active).and_then(Tab::focused_view) {
          window.focus(&view.read(cx).focus_handle(), cx);
          view.update(cx, |view, cx| view.open_search(window, cx));
        }
      }))
      .on_action(cx.listener(|this, _: &ShowAbout, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.open_about(window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &OpenGallery, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.overlay_open(Box::new(crate::views::gallery::GalleryModal), window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &ToggleSftp, window, cx| {
        if !overlay_host(cx).read(cx).is_empty() {
          return;
        }
        this.toggle_sftp_segment(window, cx);
      }))
      .on_action(cx.listener(|this, _: &NextSession, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.cycle_session(true, window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &PrevSession, window, cx| {
        if overlay_host(cx).read(cx).is_empty() {
          this.cycle_session(false, window, cx);
        }
      }))
      .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
        this.split_focused(SplitAxis::SideBySide, window, cx);
      }))
      .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
        this.split_focused(SplitAxis::Stacked, window, cx);
      }))
      // 纵向骨架（ADR-057）：顶栏常驻，下面是侧栏 + 终端区
      .child(title_bar)
      .child(
        div()
          .flex_1()
          .min_h(px(0.))
          .flex()
          .child({
            shell::render_sidebar(
              &tokens,
              sidebar_header,
              sidebar_content,
              self.sidebar_width,
              cx.listener(|this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.sidebar_resizing = Some((f32::from(event.position.x), this.sidebar_width));
              }),
            )
            .on_key_down(
              cx.listener(|this, event: &KeyDownEvent, window, cx| this.handle_sidebar_key(event, window, cx)),
            )
            .children(sidebar_resize_listeners)
          })
          .child(div().flex_1().min_w(px(0.)).h_full().children(active_view)),
      )
      // 侧栏右键菜单的遮罩与浮层：在侧栏与终端区之上、浮层栈之下
      .children(sidebar_menu)
      // 浮层栈按栈序挂在根部末尾（ADR-044）：栈序即 z 序，遮罩、焦点壳
      // 与卡片组装统一在栈层；键裁决/遮罩点击经同一通道派发回栈服务
      .children({
        let dispatch = Rc::new(|handling: KeyHandling, window: &mut Window, cx: &mut App| {
          zhimaterm_ui::overlay::overlay_dispatch(handling, window, cx);
        });
        overlay_host(cx)
          .read(cx)
          .render(&tokens, window, cx, dispatch)
          .into_iter()
          .map(|layer| layer.into_any_element())
          .collect::<Vec<_>>()
      })
      // 主题下拉的遮罩与浮层在 views::theme_picker（ADR-027/057）：遮罩截住
      // 「点别处收起」，浮层锚在顶栏入口正下方（贴边夹取由浮层外壳按实际
      // 布局尺寸处理）。浮层栈非空时它已被收起（见 `overlay_open` 的互斥），
      // 不会同时出现。
      .children(theme_picker::layers(
        &tokens,
        &self.theme_picker,
        &theme_picker_actions(cx),
        cx,
      ))
      // 回执 toast 在浮层与主题下拉之上：模态打开时回执仍然可见（ADR-067
      // 修订）。之上只剩 CSD 边缘缩放命中带——8px 贴边，不与右下内缩 16px
      // 的 toast 重叠，窗口边缘始终可拖拽缩放。
      .children(zhimaterm_ui::toast::host(cx))
      // CSD 边缘缩放命中带（ADR-057 修订）：挂根装配末尾保持在最顶层，
      // 浮层在场时窗口边缘仍可缩放；非 CSD 平台（macOS/Windows/协商回
      // Server 装饰）内部短路为空壳
      .child(title_bar::render_resize_edges(window))
  }
}

/// 运行 / SFTP 段在会话类型不支持或面板未就绪时的空态。
fn sidebar_empty(tokens: &zhimaterm_ui::theme::UiTokens, title: &str, note: &str) -> gpui::Div {
  div()
    .flex_1()
    .h_full()
    .flex()
    .flex_col()
    .items_center()
    .justify_center()
    .gap(px(4.))
    .px(px(16.))
    .child(
      div()
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(tokens.fg_muted))
        .child(title.to_owned()),
    )
    .child(
      div()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(tokens.fg_faint))
        .text_center()
        .child(note.to_owned()),
    )
}

/// 活动标签聚焦格的标题（窗口标题的默认来源）。
fn tab_title(app: &mut ZhimaTermApp, cx: &mut Context<ZhimaTermApp>) -> Option<String> {
  app
    .tabs
    .get(app.active)
    .and_then(Tab::focused_view)
    .and_then(|view| view.read(cx).title().map(str::to_owned))
}

/// 会话行的搜索过滤规则：对显示标题做大小写不敏感的子串匹配；空串（或全
/// 空白）视为不过滤。来源标签已撤出侧栏行（ADR-057 修订），过滤只看行上
/// 可见的标题，不做看不见的来源匹配。
fn session_matches_filter(label: &str, filter: &str) -> bool {
  let needle = filter.trim().to_lowercase();
  needle.is_empty() || label.to_lowercase().contains(&needle)
}

#[cfg(test)]
mod sidebar_filter_tests {
  use super::session_matches_filter;

  #[test]
  fn empty_filter_keeps_every_row() {
    assert!(session_matches_filter("任意", ""));
    assert!(session_matches_filter("任意", "   "), "全空白等价空串");
  }

  #[test]
  fn filter_matches_label_case_insensitively() {
    assert!(session_matches_filter("MyServer", "server"));
    assert!(session_matches_filter("vim ~/.config", "VIM"));
    assert!(session_matches_filter("ubuntu-22.04", "ubu"));
  }

  #[test]
  fn non_matching_rows_are_hidden() {
    assert!(!session_matches_filter("zsh", "ssh"));
    assert!(!session_matches_filter("zsh", "b"));
  }
}
