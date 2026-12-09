//! 左侧栏：会话 / 运行 / SFTP 三段（ADR-057、ADR-067）。
//!
//! 三段共用同一宽度，由外壳的可调面板决定；这里只画内容。所有状态读取
//! 外壳 signal，动作回到 [`AppState`]（ADR-072）。

use std::path::PathBuf;
use std::rc::Rc;

use nsh_core::{
  file_dialog::{OpenDialog, SaveDialog},
  prelude::*,
};
use zhimaterm_session::sftp::RemoteEntry;
use zhimaterm_ui::widgets::{color, compact_row, header_icon_button, icon_button, row_surface, segment, text_input};

use crate::state::{AppState, RemoteRow, SidebarSegment, Tab};

#[component]
pub fn Sidebar() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let header_state = state.clone();
  let filter = state.filter;

  view()
    .test_id("sidebar")
    .w_full()
    .h_full()
    .flex_col()
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .border_r_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .child(
      view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap_1()
        .px(px(8.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
        .child(
          view()
            .flex_row()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
            .child(segment(
              "会话",
              {
                let state = header_state.clone();
                move || state.sidebar.get() == SidebarSegment::Sessions
              },
              {
                let state = header_state.clone();
                move || state.set_sidebar(SidebarSegment::Sessions)
              },
            ))
            .child(segment(
              "运行",
              {
                let state = header_state.clone();
                move || state.sidebar.get() == SidebarSegment::Run
              },
              {
                let state = header_state.clone();
                move || state.set_sidebar(SidebarSegment::Run)
              },
            ))
            .child(segment(
              "SFTP",
              {
                let state = header_state.clone();
                move || state.sidebar.get() == SidebarSegment::Sftp
              },
              {
                let state = header_state.clone();
                move || state.set_sidebar(SidebarSegment::Sftp)
              },
            )),
        )
        .child(view().flex_1())
        .child(header_icon_button("⇋", "SSH 会话", {
          let state = header_state.clone();
          move || state.modal.set(crate::state::Modal::Connect)
        }))
        .children(wsl_button(header_state.clone()))
        .child(header_icon_button("＋", "新建本地会话", move || {
          header_state.open_local();
        })),
    )
    .child(view().flex_1().min_h(px(0.0)).child(dynamic({
      let state = state.clone();
      move || {
        let _ = state.active.get();
        let _ = state.layout_rev.get();
        match state.sidebar.get() {
          SidebarSegment::Sessions => sessions(&state),
          SidebarSegment::Run => run_panel(&state),
          SidebarSegment::Sftp => sftp_panel(),
        }
      }
    })))
}

#[cfg(windows)]
fn wsl_button(state: Rc<AppState>) -> Option<impl IntoElement> {
  Some(header_icon_button("W", "WSL 管理", move || {
    state.set_toast("WSL 管理页将在后续批次迁移（ADR-072）");
  }))
}

#[cfg(not(windows))]
fn wsl_button(_state: Rc<AppState>) -> Option<AnyElement> {
  None
}

fn sessions(state: &Rc<AppState>) -> AnyElement {
  let filter = state.filter;
  view()
    .flex_1()
    .min_h(px(0.0))
    .flex_col()
    .child(
      view().px(px(6.0)).pt(px(8.0)).pb(px(6.0)).child(
        text_input("搜索会话")
          .value(filter)
          .on_change(move |text: &str| filter.set(text.to_owned())),
      ),
    )
    .child(dynamic({
      let state = state.clone();
      move || match state.workspace_error.get() {
        Some(message) => view()
          .px(px(6.0))
          .pb(px(6.0))
          .child(
            text(message)
              .text_size(px(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
          )
          .into_element(),
        None => view().into_element(),
      }
    }))
    .child(scroll().flex_1().min_h(px(0.0)).child(dynamic({
      let state = state.clone();
      move || {
        let tabs = state.visible_tabs();
        if tabs.is_empty() {
          if state.filter.get().trim().is_empty() {
            return view()
              .h(px(80.0))
              .items_center()
              .justify_center()
              .child(
                text("还没有会话")
                  .text_size(px(11.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
              )
              .into_element();
          }
          let clear_state = state.clone();
          return view()
            .h(px(100.0))
            .items_center()
            .justify_center()
            .gap_1()
            .flex_col()
            .child(
              text("没有匹配的会话")
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .child(
              view()
                .h(px(22.0))
                .px_2()
                .items_center()
                .justify_center()
                .rounded(px(4.0))
                .on_press(move || clear_state.filter.set(String::new()))
                .child(
                  text("清空搜索")
                    .text_size(px(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().accent)),
                ),
            )
            .into_element();
        }
        view()
          .flex_col()
          .px(px(6.0))
          .children(tabs.into_iter().map(|tab| session_row(state.clone(), tab)))
          .into_element()
      }
    })))
    .into_element()
}

fn session_row(state: Rc<AppState>, tab: Rc<Tab>) -> AnyElement {
  let selected = {
    let state = state.clone();
    let id = tab.id;
    move || state.active.get() == Some(id)
  };
  let exited = tab.status().is_over();
  let click_state = state.clone();
  let close_state = state.clone();
  let id = tab.id;
  let close_tab = tab.clone();
  let title_tab = tab.clone();
  let source_tab = tab.clone();
  let selected_title = selected.clone();
  let selected_source = selected.clone();
  row_surface(selected.clone(), move || click_state.activate(id))
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(1.0))
        .child(
          text(move || title_tab.title())
            .min_w(px(0.0))
            .number_of_lines(1)
            .text_size(px(12.0))
            .text_color(move || {
              if selected_title() {
                color(zhimaterm_base::theme::readable_on(
                  zhimaterm_ui::theme::tokens().bg_accent,
                ))
              } else if exited {
                color(zhimaterm_ui::theme::tokens().fg_muted)
              } else {
                color(zhimaterm_ui::theme::tokens().fg_value)
              }
            }),
        )
        .child(
          text(move || {
            source_tab
              .focused_entry()
              .map(|entry| entry.source.clone())
              .unwrap_or_default()
          })
          .min_w(px(0.0))
          .number_of_lines(1)
          .text_size(px(10.0))
          .text_color(move || {
            if selected_source() {
              color(zhimaterm_ui::theme::tokens().fg_secondary)
            } else {
              color(zhimaterm_ui::theme::tokens().fg_muted)
            }
          }),
        ),
    )
    .child(header_icon_button("✕", "关闭会话", move || {
      // 在点击时实时判断：渲染后进入 vim/前台进程时也要弹确认。
      if close_tab.needs_confirmation(None) {
        close_state
          .modal
          .set(crate::state::Modal::ConfirmClose { tab: id, pane: None });
      } else {
        close_state.close_tab(id);
      }
    }))
    .into_element()
}

fn run_panel(state: &Rc<AppState>) -> AnyElement {
  let Some(tab) = state.active_tab() else {
    return view()
      .p_3()
      .child(
        text("没有活动会话")
          .text_size(px(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
      )
      .into_element();
  };
  let Some(entry) = tab.focused_entry() else {
    return view().into_element();
  };
  if matches!(entry.kind, crate::state::SessionKind::Ssh { .. }) {
    return run_panel_ssh(state, entry);
  }
  #[cfg(windows)]
  if matches!(entry.kind, crate::state::SessionKind::Wsl { .. }) {
    return view()
      .p_3()
      .child(
        text("WSL 会话不采集本机进程树。")
          .text_size(px(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
      )
      .into_element();
  }
  let rows = entry.probe_rows.get();
  let ports = entry.probe_ports.get();
  let ports_error = entry.probe_ports_error;
  let error = entry.probe_error;
  let selected = state.probe_selected;
  let total: u64 = rows.iter().filter_map(|row| row.rss_bytes).sum();
  let body = if let Some(message) = error.get() {
    view()
      .flex_1()
      .items_center()
      .justify_center()
      .p_3()
      .child(
        text(message)
          .text_size(px(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
      )
      .into_element()
  } else if rows.is_empty() {
    view()
      .flex_1()
      .items_center()
      .justify_center()
      .p_3()
      .child(
        text("正在采集本地进程…")
          .text_size(px(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
      )
      .into_element()
  } else {
    scroll()
      .flex_1()
      .min_h(px(0.0))
      .child(
        view()
          .px_2()
          .flex_col()
          .children(rows.iter().cloned().map(|row| {
            let row_for_click = row.clone();
            let depth = row.depth;
            view()
              .h(px(30.0))
              .w_full()
              .flex_row()
              .items_center()
              .gap_2()
              .pl(px(8.0 + depth as f32 * 12.0))
              .pr_2()
              .rounded(px(4.0))
              .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
              .on_press(move || selected.set(Some(row_for_click.clone())))
              .when(depth > 0, |row| {
                row.child(
                  text("└")
                    .text_size(px(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
                )
              })
              .child(
                text(row.name)
                  .flex_1()
                  .number_of_lines(1)
                  .text_size(px(11.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
              )
              .child(
                text(row.rss_bytes.map(memory_label).unwrap_or_default())
                  .text_size(px(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
              )
              .into_element()
          }))
          .child(
            view()
              .p_2()
              .border_t_1()
              .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
              .gap_1()
              .flex_col()
              .child(section("监听端口"))
              .children(if let Some(reason) = ports_error.get() {
                vec![
                  text(format!("端口不可用：{reason}"))
                    .text_size(px(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().warn))
                    .into_element(),
                ]
              } else if ports.is_empty() {
                vec![
                  text("暂无监听端口")
                    .text_size(px(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                    .into_element(),
                ]
              } else {
                ports
                  .iter()
                  .map(|port| {
                    text(format!("{}  :{}  pid {}", port.addrs.join(", "), port.port, port.pid))
                      .text_size(px(10.0))
                      .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                      .into_element()
                  })
                  .collect()
              }),
          ),
      )
      .into_element()
  };
  view()
    .flex_1()
    .min_h(px(0.0))
    .flex_col()
    .child(
      view()
        .flex_none()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
        .child(
          text(move || {
            if error.get().is_some() {
              "本地进程 · 不可用".to_owned()
            } else if rows.is_empty() {
              "本地进程 · 采样中…".to_owned()
            } else {
              format!("本地进程 · {} 个进程 · 合计 {}", rows.len(), memory_label(total))
            }
          })
          .text_size(px(10.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        ),
    )
    .child(body)
    .child(process_detail(state, entry))
    .into_element()
}

fn run_panel_ssh(state: &Rc<AppState>, entry: Rc<crate::state::SessionEntry>) -> AnyElement {
  let source = entry.source.clone();
  let status = entry.status;
  let cwd = entry.cwd;
  let monitor = entry.monitor;
  let monitor_error = entry.monitor_error;
  let forward_status = entry.forward_status;
  let lang = entry.lang;
  let _ = state;
  view()
    .p_3()
    .gap_3()
    .flex_col()
    .child(section("会话"))
    .child(info_row("来源", move || source.clone()))
    .child(info_row("状态", move || status.get().label().to_owned()))
    .child(info_row("目录", move || {
      cwd
        .get()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "—".to_owned())
    }))
    .child(dynamic(move || {
      if let Some(sample) = monitor.get() {
        view()
          .gap_2()
          .flex_col()
          .child(section("远端资源"))
          .child(info_row("CPU", move || format!("{:.1}%", sample.cpu_percent)))
          .child(info_row("内存", move || match sample.mem {
            Some((used, total)) if total > 0 => format!(
              "{:.1}% · {} / {}",
              sample.mem_percent().unwrap_or(0.0),
              memory_label(used),
              memory_label(total)
            ),
            _ => "—".to_owned(),
          }))
          .child(info_row("磁盘", move || match sample.disk {
            Some((used, total)) if total > 0 => format!(
              "{:.1}% · {} / {}",
              used as f64 / total as f64 * 100.0,
              memory_label(used),
              memory_label(total)
            ),
            _ => "—".to_owned(),
          }))
          .child(info_row("网络下行", move || {
            format!("{:.1} KiB/s", sample.rx_bytes_per_sec / 1024.0)
          }))
          .child(info_row("网络上行", move || {
            format!("{:.1} KiB/s", sample.tx_bytes_per_sec / 1024.0)
          }))
          .into_element()
      } else if let Some(error) = monitor_error.get() {
        view()
          .child(
            text(error)
              .text_size(px(11.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
          )
          .into_element()
      } else {
        view().into_element()
      }
    }))
    .children(lang.get().map(|lang| {
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(view().size(px(6.0)).rounded(px(3.0)).bg(move || {
          if lang.applied {
            color(zhimaterm_ui::theme::tokens().success)
          } else {
            color(zhimaterm_ui::theme::tokens().danger)
          }
        }))
        .child(info_row("LANG", move || {
          format!("{} {}", lang.lang, if lang.applied { "已生效" } else { "未生效" })
        }))
        .into_element()
    }))
    .child(dynamic(move || {
      let rows = forward_status.get();
      if rows.is_empty() {
        return view().into_element();
      }
      view()
        .gap_2()
        .flex_col()
        .child(section("端口转发"))
        .children(rows.into_iter().map(|row| {
          text(row)
            .text_size(px(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
            .into_element()
        }))
        .into_element()
    }))
    .into_element()
}

fn process_detail(state: &Rc<AppState>, entry: Rc<crate::state::SessionEntry>) -> AnyElement {
  let Some(row) = state.probe_selected.get() else {
    return view().into_element();
  };
  let close_state = state.clone();
  let close_button_state = state.clone();
  let pid = row.pid;
  let exe_path = row.exe_path.clone();
  nsh_core::element::overlay()
    .inset_0()
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .on_press(move || close_state.probe_selected.set(None)),
    )
    .child(
      view()
        .absolute()
        .left(px(8.0))
        .top(px(80.0))
        .w(px(280.0))
        .max_w(Percentage(94.0))
        .max_h(Percentage(80.0))
        .flex_col()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
        .child(
          view()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
            .child(
              text(row.name.clone())
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            ),
        )
        .child(
          view()
            .p_3()
            .gap_2()
            .flex_col()
            .child(detail_row("进程 ID", row.pid.to_string()))
            .child(detail_row("父进程 ID", row.ppid.to_string()))
            .child(detail_row(
              "驻留内存",
              row.rss_bytes.map(memory_label).unwrap_or_else(|| "—".to_owned()),
            ))
            .child(detail_row(
              "可执行路径",
              row.exe_path.clone().unwrap_or_else(|| "—".to_owned()),
            ))
            .child(detail_row(
              "启动命令",
              row.command.clone().unwrap_or_else(|| "—".to_owned()),
            )),
        )
        .child(
          view()
            .px_3()
            .py_2()
            .gap_2()
            .flex_row()
            .items_center()
            .border_t_1()
            .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
            .children(if row.depth == 0 {
              Some(
                text("会话 shell 自身不能结束")
                  .text_size(px(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                  .into_element(),
              )
            } else {
              Some(dynamic({
                let confirm_state = state.clone();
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
                          .text_size(px(10.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
                      )
                      .child(
                        view()
                          .h(px(26.0))
                          .px_3()
                          .items_center()
                          .justify_center()
                          .rounded(px(5.0))
                          .bg(move || color(zhimaterm_ui::theme::tokens().bg_danger))
                          .on_press({
                            let kill_state = confirm_state.clone();
                            let kill_entry = confirm_entry.clone();
                            let exe_path = exe_path.clone();
                            move || {
                              let current = kill_entry.probe_rows.get();
                              let still_there = current.iter().any(|row| row.pid == pid);
                              if !still_there {
                                kill_state.probe_kill_confirm.set(None);
                                kill_state.probe_selected.set(None);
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
                          })
                          .child(
                            text("结束")
                              .text_size(px(11.0))
                              .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
                          ),
                      )
                      .child(
                        view()
                          .h(px(26.0))
                          .px_3()
                          .items_center()
                          .justify_center()
                          .rounded(px(5.0))
                          .border_1()
                          .border_color(move || color(zhimaterm_ui::theme::tokens().border_control))
                          .on_press({
                            let cancel_state = confirm_state.clone();
                            move || cancel_state.probe_kill_confirm.set(None)
                          })
                          .child(
                            text("取消")
                              .text_size(px(11.0))
                              .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                          ),
                      )
                      .into_element()
                  } else {
                    let request_state = confirm_state.clone();
                    view()
                      .h(px(26.0))
                      .px_3()
                      .items_center()
                      .justify_center()
                      .rounded(px(5.0))
                      .bg(move || color(zhimaterm_ui::theme::tokens().bg_danger))
                      .on_press({
                        let request_state = request_state.clone();
                        let exe_path = exe_path.clone();
                        move || {
                          request_state
                            .probe_kill_confirm
                            .set(Some((entry_id, pid, exe_path.clone())));
                        }
                      })
                      .child(text("结束进程").text_size(px(11.0)).text_color(move || {
                        color(zhimaterm_base::theme::readable_on(
                          zhimaterm_ui::theme::tokens().bg_danger,
                        ))
                      }))
                      .into_element()
                  }
                }
              }))
            })
            .child(
              view()
                .h(px(26.0))
                .px_3()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .border_1()
                .border_color(move || color(zhimaterm_ui::theme::tokens().border_control))
                .on_press(move || close_button_state.probe_selected.set(None))
                .child(
                  text("关闭")
                    .text_size(px(11.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                ),
            ),
        ),
    )
    .into_element()
}

fn detail_row(label: &'static str, value: String) -> AnyElement {
  view()
    .gap_1()
    .flex_col()
    .child(
      text(label)
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(value)
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
    .into_element()
}

fn memory_label(bytes: u64) -> String {
  if bytes < 1024 * 1024 {
    format!("{:.1} KiB", bytes as f64 / 1024.0)
  } else if bytes < 1024 * 1024 * 1024 {
    format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
  } else {
    format!("{:.2} GB", bytes as f64 / 1024.0 / 1024.0 / 1024.0)
  }
}

fn sftp_panel() -> AnyElement {
  SftpBrowser::new().into_element()
}

struct SftpBrowser {
  state: Rc<AppState>,
  path: Signal<PathBuf>,
  resolved: Signal<bool>,
  rows: Signal<Vec<RemoteRow>>,
  error: Signal<Option<String>>,
  loading: Signal<bool>,
  refresh: Signal<u64>,
  mkdir_open: Signal<bool>,
  mkdir_name: Signal<String>,
  delete_target: Signal<Option<RemoteRow>>,
}

impl SftpBrowser {
  fn new() -> Self {
    let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
    let entry_id = state.active_entry().map(|entry| entry.id).unwrap_or(0);
    let view = state.sftp_view(entry_id);
    let path = view.path;
    let resolved = view.resolved;
    let rows = view.rows;
    let error = view.error;
    let loading = view.loading;
    let refresh = view.refresh;
    let mkdir_open = view.mkdir_open;
    let mkdir_name = view.mkdir_name;
    let delete_target = view.delete_target;
    let load_rev = view.load_rev;
    let handle = {
      let state = state.clone();
      move || {
        state.entry_by_id(entry_id).and_then(|entry| {
          entry.sftp_ready.get();
          entry.sftp()
        })
      }
    };
    effect({
      move || {
        let Some(sftp) = handle() else {
          rows.set(Vec::new());
          resolved.set(false);
          return;
        };
        let _ = refresh.get();
        if !resolved.get() {
          loading.set(true);
          let request = load_rev.get() + 1;
          load_rev.set(request);
          spawn({
            let path = path;
            let resolved = resolved;
            let rows = rows;
            let error = error;
            let loading = loading;
            let load_rev = load_rev;
            let sftp = sftp.clone();
            async move {
              match sftp.realpath(".").await {
                Ok(home) => {
                  if load_rev.get() == request {
                    path.set(home);
                    resolved.set(true);
                  }
                }
                Err(message) => error.set(Some(message)),
              }
              loading.set(false);
              if load_rev.get() == request {
                load_remote(sftp, path.get(), rows, error, loading, load_rev);
              }
            }
          });
          return;
        }
        load_remote(sftp, path.get(), rows, error, loading, load_rev);
      }
    });
    Self {
      state,
      path,
      resolved,
      rows,
      error,
      loading,
      refresh,
      mkdir_open,
      mkdir_name,
      delete_target,
    }
  }

  fn render(&self) -> impl IntoElement {
    let path = self.path;
    let rows = self.rows;
    let error = self.error;
    let loading = self.loading;
    let resolved = self.resolved;
    let mkdir_open = self.mkdir_open;
    let mkdir_name = self.mkdir_name;
    let delete_target_signal = self.delete_target;
    let state = self.state.clone();
    let up_path = path;
    let refresh = self.refresh;
    let upload_state = self.state.clone();
    let upload_path = path;
    let upload_error = error;
    view()
      .h_full()
      .p_2()
      .gap_2()
      .flex_col()
      .child(
        view()
          .flex_row()
          .items_center()
          .gap_1()
          .child(icon_button("↑", "上级目录", move || {
            let current = up_path.get();
            if let Some(parent) = current.parent() {
              up_path.set(parent.to_path_buf());
            }
          }))
          .child(
            text(move || path.get().display().to_string())
              .flex_1()
              .number_of_lines(1)
              .text_size(px(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .child(icon_button("↻", "刷新目录", move || {
            refresh.update(|tick| *tick += 1)
          }))
          .child(header_icon_button("◷", "操作记录", {
            let state = self.state.clone();
            move || {
              if let Some(entry) = state.active_entry() {
                state.modal.set(crate::state::Modal::History(entry.id));
              }
            }
          }))
          .child(header_icon_button("＋", "新建文件夹", move || {
            mkdir_open.update(|open| *open = !*open);
          }))
          .child(icon_button("⇧", "上传文件", move || {
            let Some(sftp) = upload_state.active_entry().and_then(|entry| {
              entry.sftp_ready.get();
              entry.sftp()
            }) else {
              return;
            };
            let directory = upload_path.get();
            let picked = pick_paths(OpenDialog::files().multiple(true));
            spawn(async move {
              match picked.await {
                Ok(Some(paths)) => {
                  for local in paths {
                    let Some(name) = local.file_name().map(|name| name.to_string_lossy().into_owned()) else {
                      continue;
                    };
                    let remote = zhimaterm_session::sftp::remote_join(&directory, &name);
                    if let Err(message) = sftp.start_upload(local, remote, false).await {
                      upload_error.set(Some(message));
                    }
                  }
                }
                Ok(None) => {}
                Err(message) => upload_error.set(Some(message)),
              }
            });
          })),
      )
      .child(dynamic({
        let mkdir_state = state.clone();
        move || {
          if mkdir_open.get() {
            view()
              .flex_row()
              .gap_1()
              .items_center()
              .child(
                text_input("新建文件夹名称")
                  .flex_1()
                  .value(mkdir_name)
                  .on_change(move |text: &str| mkdir_name.set(text.to_owned())),
              )
              .child(header_icon_button("✓", "创建文件夹", {
                let state = mkdir_state.clone();
                let path = path;
                let refresh = refresh;
                let error = error;
                move || {
                  let Some(sftp) = state.active_entry().and_then(|entry| {
                    entry.sftp_ready.get();
                    entry.sftp()
                  }) else {
                    return;
                  };
                  let name = mkdir_name.get();
                  if name.trim().is_empty() {
                    return;
                  }
                  let remote = zhimaterm_session::sftp::remote_join(&path.get(), name.trim());
                  spawn(async move {
                    match sftp.mkdir(remote, 0o755).await {
                      Ok(()) => {
                        mkdir_open.set(false);
                        mkdir_name.set(String::new());
                        refresh.update(|tick| *tick += 1);
                      }
                      Err(message) => error.set(Some(message)),
                    }
                  });
                }
              }))
              .into_element()
          } else {
            view().into_element()
          }
        }
      }))
      .child(dynamic(move || {
        let _ = refresh.get();
        if !resolved.get() {
          return view()
            .p_2()
            .child(
              text("当前会话没有 SFTP 通道")
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element();
        }
        if loading.get() {
          return view()
            .p_2()
            .child(
              text("读取中…")
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element();
        }
        if let Some(error) = error.get() {
          return view()
            .p_2()
            .child(
              text(error)
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
            )
            .into_element();
        }
        let rows = rows.get();
        if rows.is_empty() && !loading.get() {
          return view()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
              text("（空目录）")
                .text_size(px(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element();
        }
        scroll()
          .flex_1()
          .min_h(px(0.0))
          .child(view().flex_col().gap_1().children(rows.into_iter().map(|row| {
            let is_dir = row.is_dir;
            let target = row.path.clone();
            let download_state = state.clone();
            let download_path = row.path.clone();
            let download_name = row.name.clone();
            let download_error = error;
            let mut entry = compact_row(
              move || false,
              move || {
                if is_dir {
                  path.set(target.clone());
                }
              },
            )
            .child(
              text(if is_dir { "▸" } else { "·" })
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .child(
              text(row.name.clone())
                .flex_1()
                .number_of_lines(1)
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              text(row.size.map(size_label).unwrap_or_default())
                .text_size(px(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
            );
            let delete_target = delete_target_signal;
            let delete_row = row.clone();
            entry = entry.child(header_icon_button("⌫", "删除", move || {
              delete_target.set(Some(delete_row.clone()));
            }));
            if !is_dir {
              entry = entry.child(icon_button("↓", "下载文件", move || {
                let Some(sftp) = download_state.active_entry().and_then(|entry| {
                  entry.sftp_ready.get();
                  entry.sftp()
                }) else {
                  return;
                };
                let remote = download_path.clone();
                let picked = pick_save_path(SaveDialog::new().file_name(download_name.clone()));
                spawn(async move {
                  match picked.await {
                    Ok(Some(local)) => {
                      if let Err(message) = sftp.start_download(remote, local, false).await {
                        download_error.set(Some(message));
                      }
                    }
                    Ok(None) => {}
                    Err(message) => download_error.set(Some(message)),
                  }
                });
              }));
            }
            entry.into_element()
          })))
          .into_element()
      }))
      .child(dynamic({
        let state = self.state.clone();
        let target = self.delete_target;
        let refresh = self.refresh;
        let error = self.error;
        move || process_delete_overlay(state.clone(), target, refresh, error)
      }))
      .child(dynamic({
        let state = self.state.clone();
        move || {
          let entry = state.active_entry();
          let progress = entry
            .as_ref()
            .map(|entry| entry.sftp_progress.get())
            .unwrap_or_default();
          let tasks = entry.as_ref().map(|entry| entry.sftp_tasks.get()).unwrap_or_default();
          view()
            .flex_col()
            .gap_1()
            .children(progress.into_iter().map(|row| {
              let cancel_state = state.clone();
              let label = match row.total {
                Some(total) if total > 0 => format!(
                  "传输中 {} / {} · {}",
                  memory_label(row.done),
                  memory_label(total),
                  row.current.unwrap_or_default()
                ),
                _ => format!(
                  "传输中 {} · {}",
                  memory_label(row.done),
                  row.current.unwrap_or_default()
                ),
              };
              view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                  text(label)
                    .flex_1()
                    .text_size(px(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().accent)),
                )
                .child(header_icon_button("×", "取消传输", move || {
                  if let Some(entry) = cancel_state.active_entry()
                    && let Some(sftp) = entry.sftp()
                  {
                    sftp.cancel_task(row.task);
                  }
                }))
                .into_element()
            }))
            .children(tasks.into_iter().rev().take(5).map(|task| {
              text(task)
                .text_size(px(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                .into_element()
            }))
            .into_element()
        }
      }))
      .into_element()
  }
}

impl IntoElement for SftpBrowser {
  fn into_element(self) -> AnyElement {
    self.render().into_element()
  }
}

fn process_delete_overlay(
  state: Rc<AppState>,
  target: Signal<Option<RemoteRow>>,
  refresh: Signal<u64>,
  error: Signal<Option<String>>,
) -> AnyElement {
  let Some(row) = target.get() else {
    return view().into_element();
  };
  let confirm_state = state.clone();
  let name = row.name.clone();
  let remote = row.path.clone();
  let is_dir = row.is_dir;
  nsh_core::element::overlay()
    .inset_0()
    .items_center()
    .justify_center()
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .bg(move || zhimaterm_ui::widgets::alpha(zhimaterm_ui::theme::tokens().overlay))
        .on_press(move || target.set(None)),
    )
    .child(
      view()
        .w(px(380.0))
        .max_w(Percentage(92.0))
        .flex_col()
        .gap_3()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
        .p_4()
        .child(
          text(if is_dir { "删除目录" } else { "删除文件" })
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .child(
          text(if is_dir {
            format!(
              "{name}\n{remote_path}\n目录及其全部内容将被递归删除，无法恢复。",
              remote_path = remote.display()
            )
          } else {
            format!(
              "{name}\n{remote_path}\n文件将被删除，无法恢复。",
              remote_path = remote.display()
            )
          })
          .text_size(px(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
        )
        .child(
          view()
            .flex_row()
            .gap_2()
            .child(header_icon_button("✕", "取消", move || target.set(None)))
            .child(header_icon_button("✓", "确认删除", move || {
              let Some(sftp) = confirm_state.active_entry().and_then(|entry| {
                entry.sftp_ready.get();
                entry.sftp()
              }) else {
                return;
              };
              let remote = remote.clone();
              spawn(async move {
                let result = if is_dir {
                  match sftp.list(remote.clone()).await {
                    Ok(entries) if entries.iter().all(|entry| entry.name == "." || entry.name == "..") => {
                      sftp.remove_dir(remote.clone()).await
                    }
                    Ok(_) => sftp.start_delete_tree(remote.clone()).await.map(|_| ()),
                    Err(message) => Err(message),
                  }
                } else {
                  sftp.remove_file(remote.clone()).await
                };
                match result {
                  Ok(()) => {
                    target.set(None);
                    refresh.update(|tick| *tick += 1);
                  }
                  Err(message) => error.set(Some(message)),
                }
              });
            })),
        ),
    )
    .into_element()
}

fn load_remote(
  sftp: zhimaterm_session::sftp::SftpHandle,
  path: PathBuf,
  rows: Signal<Vec<RemoteRow>>,
  error: Signal<Option<String>>,
  loading: Signal<bool>,
  load_rev: Signal<u64>,
) {
  loading.set(true);
  let request = load_rev.get() + 1;
  load_rev.set(request);
  spawn(async move {
    match sftp.list(path).await {
      Ok(mut entries) if load_rev.get() == request => {
        entries.sort_by(|a, b| {
          let a_dir = a.file_type == zhimaterm_session::sftp::RemoteFileType::Dir;
          let b_dir = b.file_type == zhimaterm_session::sftp::RemoteFileType::Dir;
          b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        rows.set(
          entries
            .into_iter()
            .filter(|entry| entry.name != "." && entry.name != "..")
            .map(row_of)
            .collect(),
        );
        error.set(None);
      }
      Ok(_) => {}
      Err(message) => {
        if load_rev.get() == request {
          error.set(Some(message));
        }
      }
    }
    loading.set(false);
  });
}

fn row_of(entry: RemoteEntry) -> RemoteRow {
  RemoteRow {
    name: entry.name,
    path: entry.path,
    is_dir: entry.file_type == zhimaterm_session::sftp::RemoteFileType::Dir,
    size: entry.size,
  }
}

fn size_label(size: u64) -> String {
  if size < 1024 {
    format!("{size} B")
  } else if size < 1024 * 1024 {
    format!("{:.1} KiB", size as f64 / 1024.0)
  } else {
    format!("{:.1} MiB", size as f64 / 1024.0 / 1024.0)
  }
}

fn section(label: &'static str) -> impl IntoElement {
  text(label)
    .text_size(px(10.0))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim))
}

fn info_row(label: &'static str, value: impl Fn() -> String + Clone + 'static) -> impl IntoElement {
  let value_text = value.clone();
  view()
    .flex_row()
    .gap_2()
    .items_start()
    .child(
      text(label)
        .w(px(64.0))
        .flex_none()
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(value_text)
        .flex_1()
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
}
