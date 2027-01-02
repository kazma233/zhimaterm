//! 单点模态：快捷键表、主题面板、进程详情、重命名会话与关闭确认。

use crate::editor::{self, EditorChoice};
use crate::state::{AppState, Modal};
use nsh_core::prelude::*;
use std::path::PathBuf;
use std::rc::Rc;
use zhimaterm_base::format::human_bytes;
use zhimaterm_base::input::{Scope, shortcut_reference};
use zhimaterm_ui::scale::{text_caption, text_meta};
use zhimaterm_ui::widgets::{
  color, danger_button, floating_card, key_badge, modal_card, modal_card_sized, primary_button, scroll_area,
  secondary_button, text_input, theme_option,
};

use super::{overlay, section};

#[component]
pub(super) fn ShortcutsModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let rows = shortcut_reference();
  let content = view()
    .flex_col()
    .gap_2()
    .child(section("应用级"))
    .children(
      rows
        .iter()
        .filter(|row| row.scope == Scope::App)
        .map(|row| shortcut_row(row.description, row.keys.clone())),
    )
    .child(section("终端级"))
    .children(
      rows
        .iter()
        .filter(|row| row.scope == Scope::Terminal)
        .map(|row| shortcut_row(row.description, row.keys.clone())),
    );
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "快捷键",
      // 吃满模态内容区（modal_card 内容区是 flex_1 min_h(0)）：窗口较矮时
      // 固定 max_h 会被 overflow_hidden 裁掉且滚不到。
      scroll_area(content),
      secondary_button("关闭", move || state.modal.set(Modal::None)),
    )
    .test_id("shortcuts-card")
    // modal_card 高度随内容走，而内容区里的 flex_1 滚动容器在自适应高度下
    // 内蕴高度为 0；钉住高度后快捷键表才真正可见（否则只剩空白内容区）。
    .h(px(560.0)),
  )
}

fn shortcut_row(description: &'static str, keys: String) -> AnyElement {
  view()
    .flex_row()
    .items_center()
    .justify_between()
    .gap_2()
    .child(
      text(description)
        .text_size(text_meta())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
    .child(key_badge(keys))
    .into_element()
}

/// 运行段的进程详情：走统一模态层（居中卡片 + 全窗遮罩），不再在侧栏
/// 子树里画浮层。行数据与列表高亮共用 `probe_selected`，结束确认与模态
/// 同生命周期；关闭路径统一收选择与确认，避免重开时残留。
pub(super) fn process_detail_modal(state: Rc<AppState>, entry_id: usize) -> AnyElement {
  let Some(row) = state.probe_selected.get() else {
    return view().into_element();
  };
  let Some(entry) = state.entry_by_id(entry_id) else {
    return view().into_element();
  };
  let pid = row.pid;
  let exe_path = row.exe_path.clone();
  let close_state = state.clone();
  let confirm_state = state.clone();
  let actions = view()
    .w_full()
    .flex_row()
    .items_center()
    .gap_2()
    .children(if row.depth == 0 {
      Some(
        text("会话 shell 自身不能结束")
          .text_size(text_caption())
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
          .into_element(),
      )
    } else {
      Some(dynamic({
        let confirm_state = confirm_state.clone();
        let confirm_entry = entry.clone();
        let entry_id = entry.id;
        move || {
          let confirming = confirm_state
            .probe_kill_confirm
            .get()
            .is_some_and(|(id, pending, _)| id == entry_id && pending == pid);
          if confirming {
            view()
              .flex_row()
              .items_center()
              .gap_1()
              .child(
                text("确认结束该进程？")
                  .text_size(text_caption())
                  .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
              )
              .child(danger_button("结束", {
                let kill_state = confirm_state.clone();
                let kill_entry = confirm_entry.clone();
                let exe_path = exe_path.clone();
                move || {
                  let current = kill_entry.probe_rows.get();
                  let still_there = current.iter().any(|row| row.pid == pid);
                  if !still_there {
                    kill_state.close_process_detail();
                    kill_state.set_toast("进程已退出");
                    return;
                  }
                  match kill_entry.kill_probe_process(pid, exe_path.as_deref()) {
                    Ok(()) => {
                      kill_state.probe_kill_confirm.set(None);
                      kill_state.set_toast("已发送结束信号，等待进程退出…");
                    }
                    Err(message) => kill_state.set_toast(message),
                  }
                }
              }))
              .child(secondary_button("取消", {
                let cancel_state = confirm_state.clone();
                move || cancel_state.probe_kill_confirm.set(None)
              }))
              .into_element()
          } else {
            let request_state = confirm_state.clone();
            let exe_path = exe_path.clone();
            danger_button("结束进程", move || {
              request_state
                .probe_kill_confirm
                .set(Some((entry_id, pid, exe_path.clone())));
            })
            .into_element()
          }
        }
      }))
    })
    .child(view().flex_1())
    .child(secondary_button("关闭", move || close_state.close_process_detail()));

  overlay(
    {
      let state = state.clone();
      move || {
        if state.probe_kill_confirm.get().is_some() {
          state.probe_kill_confirm.set(None);
        } else {
          state.close_process_detail();
        }
      }
    },
    modal_card_sized(
      px(520.0).into(),
      row.name.clone(),
      scroll_area(
        view()
          .flex_col()
          .gap_2()
          .child(detail_row("进程 ID", row.pid.to_string()))
          .child(detail_row("父进程 ID", row.ppid.to_string()))
          .child(detail_row(
            "驻留内存",
            row.rss_bytes.map(human_bytes).unwrap_or_else(|| "—".to_owned()),
          ))
          .child(detail_row(
            "可执行路径",
            row.exe_path.clone().unwrap_or_else(|| "—".to_owned()),
          ))
          .child(detail_row(
            "启动命令",
            row.command.clone().unwrap_or_else(|| "—".to_owned()),
          )),
      ),
      actions,
    )
    .h(px(420.0))
    .test_id("process-detail-card"),
  )
}

fn detail_row(label: &'static str, value: String) -> AnyElement {
  view()
    .gap_1()
    .flex_col()
    .child(
      text(label)
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(value)
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
    .into_element()
}

pub(super) fn theme_modal(state: Rc<AppState>) -> AnyElement {
  let close_state = state.clone();
  let names = zhimaterm_ui::theme::names();
  nsh_core::element::overlay()
    .inset_0()
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .on_press(move || close_state.modal.set(Modal::None)),
    )
    .child(
      floating_card()
        .test_id("theme-panel")
        .absolute()
        .top(px(38.0))
        .right(px(12.0))
        .w(px(250.0))
        .h(px(520.0))
        .flex_col()
        .child(
          scroll()
            .flex_1()
            .min_h(px(0.0))
            .child(
              view()
                .flex_col()
                .p_1()
                .gap_0p5()
                .children(names.into_iter().map(|name| {
                  let state = state.clone();
                  let scheme = zhimaterm_base::theme::builtin(name)
                    .map(|theme| theme.scheme)
                    .unwrap_or_else(|| zhimaterm_base::theme::default_theme().scheme);
                  theme_option(
                    name,
                    scheme,
                    move || zhimaterm_ui::theme::name() == name,
                    move || {
                      if let Err(error) = state.set_theme_name(name) {
                        state.settings_error.set(Some(format!("主题已切换，但{error}")));
                      }
                    },
                  )
                  .into_element()
                })),
            ),
        ),
    )
    .into_element()
}

#[derive(Clone, PartialEq, Props)]
pub struct RenameTabModalProps {
  pub tab: usize,
}

#[component]
pub(super) fn RenameTabModal(props: RenameTabModalProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let tab_id = props.tab;
  let Some(tab) = state.tabs.get().into_iter().find(|tab| tab.id == tab_id) else {
    return view().into_element();
  };
  let name = signal(tab.name.get_untracked().unwrap_or_default());
  let close_state = state.clone();
  let apply_state = state.clone();
  let apply = move || {
    apply_state.rename_tab(tab_id, &name.get());
    apply_state.modal.set(Modal::None);
  };
  let enter = apply.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| enter(),
  );
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "重命名会话",
      view().flex_col().gap_2().child(
        text_input("留空 = 自动标题")
          .value(move || Some(name.get().into()))
          .on_change(move |text: &String| name.set(text.to_owned())),
      ),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", move || close_state.modal.set(Modal::None)))
        .child(primary_button("重命名 ↵", apply)),
    ),
  )
}

pub(super) fn confirm_close(state: Rc<AppState>, tab: usize, pane: Option<crate::workspace::PaneId>) -> AnyElement {
  let close_state = state.clone();
  let action_state = state.clone();
  let sources = state
    .tabs
    .get()
    .into_iter()
    .find(|item| item.id == tab)
    .map(|item| item.confirmation_sources(pane))
    .unwrap_or_default();
  let reason = "关闭会结束会话，并终止仍在运行的程序。";
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "关闭会话",
      view()
        .flex_col()
        .gap_2()
        .child(
          text(match pane {
            Some(_) => format!("关闭这个分屏格。{reason}"),
            None => format!("关闭标签及其中的全部格。{reason}"),
          })
          .text_size(text_meta())
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .children(sources.into_iter().map(|source| {
          text(source)
            .text_size(text_caption())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg))
            .into_element()
        })),
      view()
        .gap_2()
        .flex_row()
        .child(secondary_button("取消", move || close_state.modal.set(Modal::None)))
        .child(danger_button("关闭", move || {
          if let Some(pane) = pane {
            action_state.close_pane(tab, pane);
          } else {
            action_state.close_tab(tab);
          }
          action_state.modal.set(Modal::None);
        })),
    ),
  )
}

pub(super) fn confirm_open_file(
  state: Rc<AppState>,
  editor_choice: EditorChoice,
  path: PathBuf,
  line: Option<u32>,
  column: Option<u32>,
) -> AnyElement {
  let cancel_state = state.clone();
  let open_state = state.clone();
  let editor_label = editor_choice.label();
  let target = editor::target_label(&path, line, column);
  let action_editor = editor_choice;
  let action_path = path;
  overlay(
    move || cancel_state.modal.set(Modal::None),
    modal_card(
      "打开文件",
      view()
        .flex_col()
        .gap_2()
        .child(
          text(format!("在“{editor_label}”中打开"))
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .child(
          text(target)
            .text_size(text_caption())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        ),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", {
          let state = state.clone();
          move || state.modal.set(Modal::None)
        }))
        .child(primary_button("打开", move || {
          let result = editor::open(&action_editor, &action_path, line, column);
          match result {
            Ok(()) => open_state.modal.set(Modal::None),
            Err(error) => {
              let message = editor::failure_message(&action_editor, &action_path, line, column, &error);
              open_state.modal.set(Modal::OpenFileFailed { message });
            }
          }
        })),
    )
    .test_id("confirm-open-file-card"),
  )
}

pub(super) fn open_file_failed(state: Rc<AppState>, message: String) -> AnyElement {
  let close_state = state.clone();
  let dismiss_state = state.clone();
  overlay(
    move || close_state.modal.set(Modal::None),
    modal_card(
      "无法打开文件",
      text(message)
        .text_size(text_meta())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
      primary_button("知道了", move || dismiss_state.modal.set(Modal::None)),
    )
    .test_id("open-file-failed-card"),
  )
}
