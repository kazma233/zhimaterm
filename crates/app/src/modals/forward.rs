//! 运行中端口转发的新增规则表单（终端格浮层「＋ 规则」入口）。

use crate::state::{AppState, Modal};
use nsh_core::prelude::*;
use std::rc::Rc;
use zhimaterm_ui::widgets::{color, error_text, modal_card, primary_button, secondary_button, segment, text_input};

use super::{half, overlay, stacked};

#[derive(Clone, PartialEq, Props)]
pub struct ForwardFormModalProps {
  pub entry: usize,
}

#[component]
pub(super) fn ForwardFormModal(props: ForwardFormModalProps) -> impl IntoElement {
  use zhimaterm_connections::forward_rules::ForwardKind;

  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let entry_id = props.entry;
  let kind = signal(ForwardKind::Local);
  let all_interfaces = signal(false);
  let listen_port = signal("8080".to_owned());
  let target_host = signal("127.0.0.1".to_owned());
  let target_port = signal("80".to_owned());
  let error = signal(None::<String>);
  let close_state = state.clone();
  let save_state = state.clone();
  let submit = move || {
    let flow = match zhimaterm_connections::forward_rules::build_flow(
      kind.get(),
      all_interfaces.get(),
      &listen_port.get(),
      &target_host.get(),
      &target_port.get(),
    ) {
      Ok(flow) => flow,
      Err(message) => {
        error.set(Some(message));
        return;
      }
    };
    match save_state.add_forward(entry_id, flow) {
      Ok(()) => {
        if save_state
          .entry_by_id(entry_id)
          .is_some_and(|entry| entry.forward_save.get_untracked())
          && let Err(message) = save_state.persist_forwards(entry_id)
        {
          save_state.set_toast(message);
        }
        save_state.modal.set(Modal::None);
      }
      Err(message) => error.set(Some(message)),
    }
  };
  let enter = submit.clone();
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
      "新增端口转发",
      view()
        .flex_col()
        .gap_2()
        .child(stacked(
          "类型",
          view()
            .flex_row()
            .gap_1()
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
            .children(
              ForwardKind::ALL
                .iter()
                .copied()
                .map(|each| segment(each.label(), move || kind.get() == each, move || kind.set(each)).into_element()),
            ),
        ))
        .child(stacked(
          "监听端口",
          text_input("8080")
            .h(px(30.0))
            .value(listen_port)
            .on_change(move |text: &str| listen_port.set(text.to_owned())),
        ))
        .child(when(
          move || kind.get().listens_locally(),
          move || {
            stacked(
              "监听地址",
              view()
                .flex_row()
                .gap_1()
                .child(segment(
                  "127.0.0.1",
                  move || !all_interfaces.get(),
                  move || all_interfaces.set(false),
                ))
                .child(segment(
                  "0.0.0.0",
                  move || all_interfaces.get(),
                  move || all_interfaces.set(true),
                )),
            )
          },
        ))
        .child(when(
          move || kind.get().needs_target(),
          move || {
            view()
              .flex_row()
              .gap_2()
              .child(half(stacked(
                "目标主机",
                text_input("127.0.0.1")
                  .h(px(30.0))
                  .value(target_host)
                  .on_change(move |text: &str| target_host.set(text.to_owned())),
              )))
              .child(half(stacked(
                "目标端口",
                text_input("80")
                  .h(px(30.0))
                  .value(target_port)
                  .on_change(move |text: &str| target_port.set(text.to_owned())),
              )))
          },
        ))
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", move || close_state.modal.set(Modal::None)))
        .child(primary_button("添加", submit)),
    ),
  )
}
