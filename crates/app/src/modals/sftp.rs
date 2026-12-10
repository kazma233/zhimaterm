//! SFTP 的重命名/新建目录/删除确认三个模态：错误留在卡内可重试（ADR-074 §7）。

use crate::state::{AppState, Modal, RemoteRow};
use nsh_core::prelude::*;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use zhimaterm_recording::history::{ProgressUnit, TaskItem, TaskState};
use zhimaterm_ui::scale::{text_body, text_caption, text_meta};
use zhimaterm_ui::widgets::{color, error_text, modal_card, primary_button, secondary_button, text_input};

use super::overlay;

/// 请求-响应型操作（单文件/空目录删除、新建目录）没有任务 id：历史行用
/// 固定 id，不会与 pump 分配的任务 id 冲突。
const REQUEST_OP_ID: u64 = u64::MAX;

fn request_history_item(label: String, ok_text: String, fail_prefix: &str, result: &Result<(), String>) -> TaskItem {
  let state = match result {
    Ok(()) => TaskState::Completed(ok_text),
    Err(error) => TaskState::Failed(format!("{fail_prefix}：{error}")),
  };
  TaskItem {
    id: REQUEST_OP_ID,
    label,
    unit: ProgressUnit::Items,
    done: u64::from(result.is_ok()),
    total: Some(1),
    current: None,
    state,
    finished_at: Some(chrono::Local::now()),
  }
}

fn record_request_outcome(state: &Rc<AppState>, entry_id: usize, item: TaskItem) {
  let Some(entry) = state.entry_by_id(entry_id) else {
    return;
  };
  entry.record_history(item);
}

/// 直接删除的终态落操作记录：成功失败都记，失败原因可追溯（GPUI 基线）。
fn record_delete_outcome(
  state: &Rc<AppState>,
  entry_id: usize,
  label: String,
  path: &Path,
  result: &Result<(), String>,
) {
  record_request_outcome(
    state,
    entry_id,
    request_history_item(label, format!("已删除 {}", path.display()), "删除失败", result),
  );
}

/// 新建目录同属请求-响应型操作：成功失败都落操作记录。
fn record_mkdir_outcome(state: &Rc<AppState>, entry_id: usize, path: &Path, result: &Result<(), String>) {
  record_request_outcome(
    state,
    entry_id,
    request_history_item(
      format!("新建目录 {}", path.display()),
      format!("已创建 {}", path.display()),
      "新建失败",
      result,
    ),
  );
}

/// 重命名远端条目（ADR-002 / GPUI 基线）：模态里「源 → 新名」都看得见；
/// 目标已存在即报错（由引擎保证），这里只做名字合法性校验。
pub(super) fn sftp_rename_modal(state: Rc<AppState>, entry_id: usize, row: RemoteRow) -> AnyElement {
  let name = signal(row.name.clone());
  let error = signal(None::<String>);
  let close_state = state.clone();
  let display_path = row.path.display().to_string();
  let apply = move || {
    let input = name.get();
    let Some(name_text) = crate::state::valid_remote_name(&input) else {
      error.set(Some("名称不能为空，也不能包含 / 或 \\".into()));
      return;
    };
    let Some(sftp) = state.entry_by_id(entry_id).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let parent = row
      .path
      .parent()
      .map(std::path::Path::to_path_buf)
      .unwrap_or_else(|| PathBuf::from("/"));
    let to = zhimaterm_session::sftp::remote_join(&parent, name_text);
    let state = state.clone();
    let error = error;
    let from = row.path.clone();
    spawn(async move {
      match sftp.rename(from, to).await {
        Ok(()) => {
          state.sftp_view(entry_id).refresh.update(|tick| *tick += 1);
          state.modal.set(Modal::None);
        }
        Err(message) => error.set(Some(message)),
      }
    });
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
  // 输入框预填当前名，进模态即聚焦可改。
  let input_ref = element_ref();
  {
    let focus_input = input_ref;
    spawn(async move {
      next_frame().await;
      focus_input.focus();
    });
  }
  let close = move || close_state.modal.set(Modal::None);
  overlay(
    {
      let close = close.clone();
      move || close()
    },
    modal_card(
      "重命名",
      view()
        .flex_col()
        .gap_2()
        .child(
          text(format!("{display_path} →"))
            .text_size(text_caption())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        )
        .child(
          text_input("新名称")
            .element_ref(&input_ref)
            .value(name)
            .on_change(move |text: &str| name.set(text.to_owned())),
        )
        // 错误在自己的 region 里读：裸读会让 ModalLayer 的外层 region 重跑，
        // 信号随模态重建归零，错误文本一帧即失、输入与焦点也被重置。
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", close))
        .child(primary_button("重命名 ↵", apply)),
    ),
  )
}

/// 新建远端目录（ADR-002 / GPUI 基线）：模态内命名，落到当前路径；
/// 目标已存在由引擎报错，这里只做名字合法性校验。
pub(super) fn sftp_mkdir_modal(state: Rc<AppState>, entry_id: usize) -> AnyElement {
  let name = signal(String::new());
  let error = signal(None::<String>);
  let close_state = state.clone();
  let apply = move || {
    let input = name.get();
    let Some(name_text) = crate::state::valid_remote_name(&input) else {
      error.set(Some("名称不能为空，也不能包含 / 或 \\".into()));
      return;
    };
    let Some(sftp) = state.entry_by_id(entry_id).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let current = state.sftp_view(entry_id).path.get();
    let to = zhimaterm_session::sftp::remote_join(&current, name_text);
    let state = state.clone();
    let error = error;
    spawn(async move {
      let result = sftp.mkdir(to.clone(), 0o755).await;
      record_mkdir_outcome(&state, entry_id, &to, &result);
      match result {
        Ok(()) => {
          state.sftp_view(entry_id).refresh.update(|tick| *tick += 1);
          state.modal.set(Modal::None);
        }
        // 失败留在模态里（多半是目标已存在）：可直接改名重试。
        Err(message) => error.set(Some(message)),
      }
    });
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
  let input_ref = element_ref();
  {
    spawn(async move {
      next_frame().await;
      input_ref.focus();
    });
  }
  let close = move || close_state.modal.set(Modal::None);
  overlay(
    {
      let close = close.clone();
      move || close()
    },
    modal_card(
      "新建文件夹",
      view()
        .flex_col()
        .gap_2()
        .child(
          text_input("文件夹名称")
            .element_ref(&input_ref)
            .value(name)
            .on_change(move |text: &str| name.set(text.to_owned())),
        )
        // 错误在自己的 region 里读：裸读会让 ModalLayer 的外层 region 重跑，
        // 信号随模态重建归零，错误文本一帧即失、输入与焦点也被重置。
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", close))
        .child(primary_button("创建 ↵", apply)),
    ),
  )
}

/// 删除远端条目的确认（ADR-002）：文件/空目录直接删，非空目录递归；
/// 目标与后果都看得见再动手。
pub(super) fn sftp_delete_modal(state: Rc<AppState>, entry_id: usize, row: RemoteRow) -> AnyElement {
  let close_state = state.clone();
  let apply_state = state.clone();
  let remote = row.path.display().to_string();
  let is_dir = row.is_dir;
  let label = if is_dir { "删除目录" } else { "删除" }.to_owned();
  let error = signal(None::<String>);
  let warning = if is_dir {
    "目录及其全部内容将被递归删除，无法恢复。"
  } else {
    "文件将被删除，无法恢复。"
  };
  let apply = move || {
    let Some(sftp) = apply_state.entry_by_id(entry_id).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let apply_state = apply_state.clone();
    let error = error;
    let remote = row.path.clone();
    let label = label.clone();
    spawn(async move {
      let result = if is_dir {
        match sftp.list(remote.clone()).await {
          Ok(entries) if entries.iter().all(|entry| entry.name == "." || entry.name == "..") => {
            let outcome = sftp.remove_dir(remote.clone()).await;
            record_delete_outcome(&apply_state, entry_id, label.clone(), &remote, &outcome);
            outcome
          }
          Ok(_) => sftp.start_delete_tree(remote.clone()).await.map(|_| ()),
          Err(message) => Err(message),
        }
      } else {
        let outcome = sftp.remove_file(remote.clone()).await;
        record_delete_outcome(&apply_state, entry_id, label.clone(), &remote, &outcome);
        outcome
      };
      match result {
        Ok(()) => {
          apply_state.sftp_view(entry_id).refresh.update(|tick| *tick += 1);
          apply_state.modal.set(Modal::None);
        }
        // 失败留在模态里：错误显示在确认卡内，用户可直接重试。
        Err(message) => error.set(Some(message)),
      }
    });
  };
  let close = move || close_state.modal.set(Modal::None);
  overlay(
    {
      let close = close.clone();
      move || close()
    },
    modal_card(
      if is_dir { "删除目录" } else { "删除文件" },
      view()
        .flex_col()
        .gap_2()
        .child(
          text(remote)
            .text_size(text_body())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .child(
          text(warning)
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
        )
        // 错误在自己的 region 里读：裸读会让 ModalLayer 的外层 region 重跑，
        // 信号随模态重建归零，错误文本一帧即失、输入与焦点也被重置。
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", close))
        .child(primary_button("删除", apply)),
    ),
  )
}

/// 传输确认：队首的上传/下载在全局模态里确认，取消只丢弃队首、继续下一个；
/// 点遮罩/Esc 丢弃整个待确认队列。成功开始后刷新列表，失败留在卡内可重试。
pub(super) fn sftp_transfer_modal(state: Rc<AppState>, entry: usize) -> AnyElement {
  let sftp_view = state.sftp_view(entry);
  let transfers = sftp_view.transfers;
  let refresh = sftp_view.refresh;
  let Some(pending) = transfers.get().first().cloned() else {
    return view().into_element();
  };
  let error = signal(None::<String>);
  let start_state = state.clone();
  let pending_start = pending.clone();
  let start = move || {
    let Some(sftp) = start_state.entry_by_id(entry).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let state = start_state.clone();
    let pending = pending_start.clone();
    let error = error;
    spawn(async move {
      let result = if pending.upload {
        if pending.tree {
          sftp.start_upload_tree(pending.local, pending.remote).await.map(|_| ())
        } else {
          sftp
            .start_upload(pending.local, pending.remote, pending.overwrite)
            .await
            .map(|_| ())
        }
      } else if pending.tree {
        sftp
          .start_download_tree(pending.remote, pending.local, pending.overwrite)
          .await
          .map(|_| ())
      } else {
        sftp
          .start_download(pending.remote, pending.local, pending.overwrite)
          .await
          .map(|_| ())
      };
      match result {
        Ok(()) => {
          transfers.update(|queue| {
            if !queue.is_empty() {
              queue.remove(0);
            }
          });
          refresh.update(|tick| *tick += 1);
          if transfers.get().is_empty() {
            state.modal.set(Modal::None);
          }
        }
        Err(message) => error.set(Some(message)),
      }
    });
  };
  let cancel_state = state.clone();
  let cancel = move || {
    transfers.update(|queue| {
      if !queue.is_empty() {
        queue.remove(0);
      }
    });
    if transfers.get().is_empty() {
      cancel_state.modal.set(Modal::None);
    }
  };
  overlay(
    {
      let state = state.clone();
      move || {
        state.sftp_view(entry).transfers.update(|queue| queue.clear());
        state.modal.set(Modal::None);
      }
    },
    modal_card(
      if pending.overwrite {
        "覆盖确认"
      } else {
        "传输确认"
      },
      view()
        .flex_col()
        .gap_2()
        .child(
          text(pending.message())
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", cancel))
        .child(primary_button("开始传输", start)),
    ),
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  /// 请求-响应型操作没有任务事件：成功失败都要生成可追溯的历史终态。
  #[test]
  fn direct_history_records_delete_and_mkdir() {
    let done = request_history_item(
      "删除".to_owned(),
      "已删除 /srv/start.sh".to_owned(),
      "删除失败",
      &Ok(()),
    );
    assert_eq!(done.id, REQUEST_OP_ID);
    assert!(matches!(done.unit, ProgressUnit::Items));
    assert_eq!(done.done, 1);
    assert!(matches!(
      &done.state,
      TaskState::Completed(text) if text == "已删除 /srv/start.sh"
    ));

    let failed = request_history_item(
      "新建目录 /srv/app".to_owned(),
      "已创建 /srv/app".to_owned(),
      "新建失败",
      &Err("权限不足".to_owned()),
    );
    assert_eq!(failed.done, 0);
    assert!(matches!(
      &failed.state,
      TaskState::Failed(text) if text == "新建失败：权限不足"
    ));
  }
}
