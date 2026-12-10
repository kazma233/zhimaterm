//! WSL 管理弹窗：列表/安装/分发版设置三视图换页、wsl.conf GUI、在线安装。
//! 模块只在 Windows 编译（见 `modals/mod.rs`），WSL 域在其他平台不存在。

use crate::state::{AppState, Modal, WslView};
use nsh_base::{SelectEvent, SelectItem, button, select, switch};
use nsh_core::file_dialog::OpenDialog;
use nsh_core::prelude::*;
use std::rc::Rc;
use zhimaterm_base::format::human_bytes;
use zhimaterm_local::wsl::WslConfSettings;
use zhimaterm_ui::scale::{
  CONTROL_SM, CONTROL_XS, ControlMotion, PRESS_SCALE, SPACE_0_5, SPACE_1, focus_ring, radius, radius_sm, text_body,
  text_caption, text_meta,
};
use zhimaterm_ui::widgets::{
  SELECT_ITEM_CLASS, SELECT_LIST_CLASS, banner, color, h_divider, kv_row, modal_card_sized, secondary_button,
  select_popup_style, text_input, v_divider,
};

use super::settings::select_trigger;
use super::{check_row, overlay, section, stacked};

/// WSL 管理弹窗（ADR-056；nsh 形态见 ADR-073 修订）：分发版列表（连接/设默认/
/// 终止/设置/删除）+ 新增安装子层 + 分发版设置子层。nsh 无 GPUI 浮层栈，
/// 子层用同一张卡片换页（视图信号在外壳，见 [`crate::state::WslView`]），
/// 确认与结果提示并入底部动作区左侧（状态互斥，空闲不占位）。全部阻塞
/// wsl.exe 调用走 `blocking`，不在 UI 线程执行；命令层本体在 `zhimaterm_local::wsl`。
#[cfg(windows)]
#[component]
pub(super) fn WslManagerModal() -> impl IntoElement {
  use zhimaterm_local::wsl::{self, WslConfSettings};

  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let distros = signal(Vec::<wsl::WslDistro>::new());
  let version = signal(None::<(String, Option<String>)>);
  let busy = signal(None::<String>);
  let message = signal(None::<(String, bool)>);
  let pending_confirm = signal(None::<WslConfirm>);
  let back_list = state.wsl_view;

  // 在线安装候选与表单（打开子层时才拉候选，GPUI 基线口径）
  let online = signal(WslOnline::NotLoaded);
  let install_selected = signal(None::<usize>);
  let mirror_open = signal(false);
  let install_notice = signal(None::<String>);
  let install_location = signal(String::new());
  let install_name = signal(String::new());
  let install_user = signal(String::new());
  let install_vhd_size = signal(String::new());
  let install_no_launch = signal(true);
  let install_web_download = signal(false);
  let install_fixed_vhd = signal(false);

  // 分发版设置子层会话
  let settings_state = signal(None::<WslSettingsState>);
  let settings_notice = signal(None::<String>);

  // 后台任务统一挂组件作用域：nsh 的 spawn 「随创建时的 owner 存亡」，
  // 在按压处理器里直接 spawn 会落到所在视图子树的作用域——切子视图
  // （列表↔设置/新增）立刻销毁那棵子树，连同正在跑的 wsl.exe 调用一起
  // 取消，状态就永远停在「正在读取」（nsh-base 组件同款 owner.run 模式）。
  let task_owner = Owner::current();

  let first = stored(false);
  effect(move || {
    if first.with(|loaded| *loaded) {
      return;
    }
    first.with(|loaded| *loaded = true);
    busy.set(Some("正在读取 WSL 分发版…".to_owned()));
    task_owner.run(|| {
      spawn(async move {
        distros.set(nsh_core::element::blocking(wsl::list_distros).await.unwrap_or_default());
        version.set(
          nsh_core::element::blocking(wsl::version)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|text| wsl_version_summary(&text)),
        );
        busy.set(None);
      })
    });
  });

  // 命令执行单点：进忙碌态（期间全部入口禁用），完成即重查注册表刷新列表，
  // 并收掉分发版设置子层（GPUI 基线：execute 完成清编辑态）。成功提示只给
  // 界面看不出变化的操作（稀疏/移动/调大小/更新/保存设置），失败一律红字横幅。
  let execute: WslExecute = {
    let state = state.clone();
    Rc::new(move |label, success_message, job| {
      if busy.get_untracked().is_some() {
        return;
      }
      busy.set(Some(format!("正在{label}")));
      message.set(None);
      let state = state.clone();
      task_owner.run(|| {
        spawn(async move {
          match nsh_core::element::blocking(job).await {
            Ok(Ok(())) => {
              if let Some(text) = success_message {
                message.set(Some((text, false)));
              }
            }
            Ok(Err(error)) => message.set(Some((error, true))),
            Err(error) => message.set(Some((format!("WSL 操作失败：{error}"), true))),
          }
          distros.set(nsh_core::element::blocking(wsl::list_distros).await.unwrap_or_default());
          settings_state.set(None);
          if state.wsl_view.get_untracked() == WslView::DistroSettings {
            state.wsl_view.set(WslView::List);
          }
          busy.set(None);
        })
      });
    })
  };

  let refresh: Rc<dyn Fn()> = {
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      busy.set(Some("正在刷新列表".to_owned()));
      message.set(None);
      task_owner.run(|| {
        spawn(async move {
          distros.set(nsh_core::element::blocking(wsl::list_distros).await.unwrap_or_default());
          busy.set(None);
        })
      });
    })
  };

  let load_online: Rc<dyn Fn()> = {
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      online.set(WslOnline::Loading);
      task_owner.run(|| {
        spawn(async move {
          online.set(match nsh_core::element::blocking(wsl::list_online).await {
            Ok(Ok(names)) if !names.is_empty() => WslOnline::Ready(names),
            Ok(Ok(_)) => WslOnline::Failed("没有查到可安装的 Distribution".to_owned()),
            Ok(Err(error)) => WslOnline::Failed(error),
            Err(error) => WslOnline::Failed(format!("WSL 操作失败：{error}")),
          });
        })
      });
    })
  };

  // 后台读取 /etc/wsl.conf（会启动分发版）；期间换目标/离开则丢弃迟到结果
  let load_conf: Rc<dyn Fn(String)> = {
    Rc::new(move |distro| {
      let target = distro.clone();
      task_owner.run(|| {
        spawn(async move {
          let text = nsh_core::element::blocking(move || wsl::read_wsl_conf(&target)).await;
          let still_loading = matches!(
            settings_state.get_untracked(),
            Some(WslSettingsState::Loading(current)) if current == distro
          );
          if !still_loading {
            return;
          }
          settings_state.set(Some(match text {
            Ok(Ok(original)) => WslSettingsState::Ready(Rc::new(WslConfDraft::new(distro, original))),
            Ok(Err(error)) => WslSettingsState::Failed(distro, error),
            Err(error) => WslSettingsState::Failed(distro, format!("WSL 操作失败：{error}")),
          }));
        })
      });
    })
  };

  let open_settings: Rc<dyn Fn(String, bool)> = {
    let state = state.clone();
    let load_conf = load_conf.clone();
    Rc::new(move |distro, running| {
      if busy.get_untracked().is_some() {
        return;
      }
      settings_notice.set(None);
      settings_state.set(Some(if running {
        WslSettingsState::Loading(distro.clone())
      } else {
        WslSettingsState::NotRunning(distro.clone())
      }));
      state.wsl_view.set(WslView::DistroSettings);
      if running {
        load_conf(distro);
      }
    })
  };

  let start_read: Rc<dyn Fn()> = {
    let load_conf = load_conf.clone();
    Rc::new(move || {
      let Some(WslSettingsState::NotRunning(distro)) = settings_state.get_untracked() else {
        return;
      };
      settings_state.set(Some(WslSettingsState::Loading(distro.clone())));
      load_conf(distro);
    })
  };

  // 离开子层回列表：清下拉/设置会话（迟到的 conf 读取因此被丢弃）
  let back: Rc<dyn Fn()> = {
    let state = state.clone();
    Rc::new(move || {
      mirror_open.set(false);
      state.wsl_dropdown_open.set(false);
      settings_state.set(None);
      state.wsl_view.set(WslView::List);
    })
  };

  let confirm_pending: Rc<dyn Fn()> = {
    let execute = execute.clone();
    Rc::new(move || {
      let Some(confirm) = pending_confirm.get_untracked() else {
        return;
      };
      pending_confirm.set(None);
      match confirm {
        WslConfirm::Delete(name) => {
          let label = format!("删除 {name}");
          execute(label, None, Box::new(move || wsl::unregister(&name).map(|_| ())));
        }
        WslConfirm::ForceShutdown => {
          execute(
            "强制关闭全部 Distribution".to_owned(),
            None,
            Box::new(|| wsl::shutdown(true).map(|_| ())),
          );
        }
        WslConfirm::Move { name, location } => {
          let label = format!("移动 {name}");
          let message_text = format!("{label}完成");
          execute(
            label,
            Some(message_text),
            Box::new(move || wsl::manage_move(&name, &location).map(|_| ())),
          );
        }
      }
    })
  };

  let submit_install: Rc<dyn Fn()> = {
    let execute = execute.clone();
    let state = state.clone();
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      let optional = |value: Signal<String>| {
        let text = value.get_untracked().trim().to_owned();
        (!text.is_empty()).then_some(text)
      };
      let user = optional(install_user);
      if let Some(user_name) = &user
        && !wsl::is_valid_user_name(user_name)
      {
        install_notice.set(Some(
          "自定义用户名不合法：字母或 _ 开头，只能含字母、数字、_ . -".to_owned(),
        ));
        return;
      }
      let WslOnline::Ready(names) = online.get_untracked() else {
        install_notice.set(Some("镜像列表已过期，请重新选择".to_owned()));
        return;
      };
      let Some(selected) = install_selected.get_untracked() else {
        install_notice.set(Some("先在下拉里选择要安装的 Distribution".to_owned()));
        return;
      };
      let Some(distro) = names.get(selected).cloned() else {
        install_notice.set(Some("镜像列表已过期，请重新选择".to_owned()));
        install_selected.set(None);
        return;
      };
      install_notice.set(None);
      let location = optional(install_location);
      let name = optional(install_name);
      let vhd_size = optional(install_vhd_size);
      let no_launch = install_no_launch.get_untracked();
      let web_download = install_web_download.get_untracked();
      let fixed_vhd = install_fixed_vhd.get_untracked();
      mirror_open.set(false);
      state.wsl_dropdown_open.set(false);
      state.wsl_view.set(WslView::List);
      let label = format!("安装 {distro}");
      let job_name = name.clone();
      execute(
        label,
        None,
        Box::new(move || {
          // 带 --name 时注册名与分发名不同：装后落地与终止都对注册名操作
          let registered = job_name.clone().unwrap_or_else(|| distro.clone());
          wsl::install(
            &distro,
            location.as_deref(),
            name.as_deref(),
            no_launch,
            web_download,
            fixed_vhd,
            vhd_size.as_deref(),
          )
          .map(|_| ())?;
          // 自定义用户名装完以 root 创建并设默认（会短暂启动一次分发版）；
          // 「装完不自动启动」时随后终止恢复稳态（GPUI 基线顺序）
          if let Some(user_name) = &user {
            wsl::install_set_default_user(&registered, user_name)?;
          }
          if no_launch {
            wsl::terminate(&registered)
              .map(|_| ())
              .map_err(|message| format!("设置用户后终止 Distribution 失败：{message}"))?;
          }
          Ok(())
        }),
      );
    })
  };

  let save_settings: Rc<dyn Fn()> = {
    let execute = execute.clone();
    let state = state.clone();
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      let Some(WslSettingsState::Ready(draft)) = settings_state.get_untracked() else {
        return;
      };
      let current = draft.conf.get_untracked();
      let optional = |value: Signal<String>| {
        let text = value.get_untracked().trim().to_owned();
        (!text.is_empty()).then_some(text)
      };
      // 布尔键一律写显式值（当前显示值）；文本留空 = 删键恢复默认
      let conf = WslConfSettings {
        boot_systemd: Some(WslConfBool::BootSystemd.display(&current)),
        boot_command: optional(draft.boot_command),
        boot_protect_binfmt: Some(WslConfBool::BootProtectBinfmt.display(&current)),
        boot_init_timeout: optional(draft.boot_init_timeout),
        network_generate_hosts: Some(WslConfBool::NetworkGenerateHosts.display(&current)),
        network_generate_resolv_conf: Some(WslConfBool::NetworkGenerateResolvConf.display(&current)),
        network_hostname: optional(draft.hostname),
        interop_enabled: Some(WslConfBool::InteropEnabled.display(&current)),
        interop_append_windows_path: Some(WslConfBool::InteropAppendWindowsPath.display(&current)),
        gpu_enabled: Some(WslConfBool::GpuEnabled.display(&current)),
        gpu_append_lib_path: Some(WslConfBool::GpuAppendLibPath.display(&current)),
        time_use_windows_timezone: Some(WslConfBool::TimeUseWindowsTimezone.display(&current)),
        automount_enabled: Some(WslConfBool::AutomountEnabled.display(&current)),
        automount_mount_fs_tab: Some(WslConfBool::AutomountMountFsTab.display(&current)),
        automount_root: optional(draft.automount_root),
        automount_options: optional(draft.automount_options),
        automount_ldconfig: Some(WslConfBool::AutomountLdconfig.display(&current)),
        automount_cgroups: optional(draft.automount_cgroups),
        user_default: optional(draft.user),
      };
      let merged = wsl::merge_wsl_conf(&draft.original, &conf);
      let distro = draft.distro.clone();
      settings_state.set(None);
      state.wsl_view.set(WslView::List);
      execute(
        "保存设置".to_owned(),
        Some(format!(
          "已保存 {distro} 的设置；需要终止并重新打开该 Distribution 后生效"
        )),
        Box::new(move || wsl::write_wsl_conf(&distro, &merged)),
      );
    })
  };

  let render_list = {
    let state = state.clone();
    let execute = execute.clone();
    let refresh = refresh.clone();
    let confirm_pending = confirm_pending.clone();
    let open_install: Rc<dyn Fn()> = {
      let load_online = load_online.clone();
      let state = state.clone();
      Rc::new(move || {
        if busy.get_untracked().is_some() {
          return;
        }
        install_selected.set(None);
        mirror_open.set(false);
        install_notice.set(None);
        state.wsl_view.set(WslView::Install);
        if matches!(online.get_untracked(), WslOnline::NotLoaded) {
          load_online();
        }
      })
    };
    move || -> AnyElement {
      let state = state.clone();
      let execute = execute.clone();
      let refresh = refresh.clone();
      let open_install = open_install.clone();
      let rows = dynamic({
        let state = state.clone();
        let execute = execute.clone();
        let open_settings = open_settings.clone();
        move || {
          let busy_now = busy.get().is_some();
          let list = distros.get();
          if list.is_empty() {
            return view()
              .flex_col()
              .gap_1()
              .child(
                text(if busy_now {
                  "正在读取…"
                } else {
                  "本机还没有已安装的 Distribution——点下方「新增 WSL」从官方候选安装。"
                })
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
              )
              .into_element();
          }
          view()
            .flex_col()
            .gap_2()
            .children(list.into_iter().map(|distro| {
              let name = distro.name.clone();
              let connect_state = state.clone();
              let connect_name = name.clone();
              let execute_default = execute.clone();
              let execute_terminate = execute.clone();
              let open_settings_row = open_settings.clone();
              let default_name = name.clone();
              let terminate_name = name.clone();
              let settings_name = name.clone();
              let delete_name = name.clone();
              let running = distro.running;
              // 副行：家族（首字母大写）+ 系统版本 + WSL 大版本 + 磁盘占用 + 安装路径
              let mut parts: Vec<String> = Vec::new();
              if let Some(flavor) = &distro.flavor {
                let mut chars = flavor.chars();
                parts.push(
                  chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_else(|| flavor.clone()),
                );
              }
              if let Some(os_version) = &distro.os_version {
                parts.push(os_version.clone());
              }
              if let Some(wsl_version) = distro.wsl_version {
                parts.push(format!("WSL{wsl_version}"));
              }
              if let Some(size) = distro.size_bytes {
                parts.push(human_bytes(size));
              }
              if let Some(base_path) = &distro.base_path {
                parts.push(base_path.clone());
              }
              let mut actions = view().flex_none().flex_row().items_center().gap_1();
              if !distro.is_default {
                actions = actions.child(wsl_row_button("默认", false, !busy_now, move || {
                  let label = format!("设置 {default_name} 为默认");
                  let name = default_name.clone();
                  execute_default(label, None, Box::new(move || wsl::set_default(&name).map(|_| ())));
                }));
              }
              if running {
                actions = actions.child(wsl_row_button("终止", false, !busy_now, move || {
                  let label = format!("终止 {terminate_name}");
                  let name = terminate_name.clone();
                  execute_terminate(label, None, Box::new(move || wsl::terminate(&name).map(|_| ())));
                }));
              }
              actions = actions.child(wsl_row_button("设置", false, !busy_now, move || {
                open_settings_row(settings_name.clone(), running);
              }));
              actions = actions.child(wsl_row_button("删除", true, !busy_now, move || {
                if !busy_now {
                  pending_confirm.set(Some(WslConfirm::Delete(delete_name.clone())));
                }
              }));
              view()
                .flex_col()
                .p_2()
                .rounded(radius())
                .border_1()
                .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
                .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
                .child(
                  view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                      // 行主体点击开会话并收掉管理弹窗；行尾按钮在主体之外
                      {
                        let open_label = format!("打开 {connect_name}");
                        button()
                          .flex_1()
                          .min_w(px(0.0))
                          .flex_col()
                          .gap(px(2.0))
                          .focus_visible(focus_ring)
                          .accessibility_label(SharedString::from(open_label))
                          .on_press(move || {
                            connect_state.open_wsl(connect_name.clone());
                            connect_state.modal.set(Modal::None);
                          })
                          .child(
                            view()
                              .flex_row()
                              .items_center()
                              .gap_2()
                              .child(
                                text(name)
                                  .flex_1()
                                  .min_w(px(0.0))
                                  .truncate()
                                  .text_size(text_body())
                                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                              )
                              .children(distro.is_default.then(wsl_default_tag))
                              .child(wsl_status_chip(running)),
                          )
                          .children((!parts.is_empty()).then(|| {
                            // 副行可能拼进很长的安装路径，截断保行高稳定。
                            text(parts.join(" · "))
                              .flex_1()
                              .min_w(px(0.0))
                              .truncate()
                              .text_size(text_caption())
                              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                              .into_element()
                          }))
                      },
                    )
                    .child(actions),
                )
                .into_element()
            }))
            .into_element()
        }
      });
      // 底部动作区兼状态区：左侧互斥显示待确认文案/忙碌/结果，右侧动作
      // 按钮；有待确认时按钮组让位给「取消/确认」。空闲时左侧是空弹簧，
      // 不再有常驻空槽把列表往下顶出一条空白。
      let footer = dynamic({
        let state = state.clone();
        let execute = execute.clone();
        let refresh = refresh.clone();
        let open_install = open_install.clone();
        let confirm_pending = confirm_pending.clone();
        move || {
          let confirm = pending_confirm.get();
          let busy_label = busy.get();
          let message_now = message.get();
          let close_state = state.clone();
          let status = confirm
            .as_ref()
            .map(|item| {
              let (body, _, danger) = wsl_confirm_copy(item);
              (
                body,
                if danger {
                  WslStatusTone::Danger
                } else {
                  WslStatusTone::Notice
                },
              )
            })
            .or_else(|| busy_label.clone().map(|label| (label, WslStatusTone::Busy)))
            .or_else(|| {
              message_now.clone().map(|(value, danger)| {
                (
                  value,
                  if danger {
                    WslStatusTone::Danger
                  } else {
                    WslStatusTone::Notice
                  },
                )
              })
            });
          let actions = if confirm.is_some() {
            wsl_confirm_actions(pending_confirm, confirm_pending.clone())
          } else {
            let enabled = busy_label.is_none();
            let execute_shutdown = execute.clone();
            let execute_update = execute.clone();
            let refresh_now = refresh.clone();
            let open_install_now = open_install.clone();
            view()
              .flex_row()
              .items_center()
              .gap_2()
              .child(wsl_action_button(
                "新增 WSL",
                WslButtonKind::Primary,
                enabled,
                move || open_install_now(),
              ))
              .child(wsl_vdivider())
              .child(wsl_action_button(
                "全部关闭",
                WslButtonKind::Secondary,
                enabled,
                move || {
                  execute_shutdown(
                    "关闭全部 Distribution".to_owned(),
                    None,
                    Box::new(|| wsl::shutdown(false).map(|_| ())),
                  )
                },
              ))
              .child(wsl_action_button(
                "更新 WSL",
                WslButtonKind::Secondary,
                enabled,
                move || {
                  let label = "更新 WSL".to_owned();
                  let message_text = format!("{label}完成");
                  execute_update(label, Some(message_text), Box::new(|| wsl::update().map(|_| ())))
                },
              ))
              .child(wsl_action_button(
                "刷新列表",
                WslButtonKind::Secondary,
                enabled,
                move || refresh_now(),
              ))
              .child(wsl_vdivider())
              .child(wsl_action_button(
                "强制关闭",
                WslButtonKind::Danger,
                enabled,
                move || {
                  if enabled {
                    pending_confirm.set(Some(WslConfirm::ForceShutdown));
                  }
                },
              ))
              .child(wsl_action_button("关闭", WslButtonKind::Secondary, true, move || {
                close_state.modal.set(Modal::None)
              }))
              .into_element()
          };
          view()
            .w_full()
            .flex_row()
            .items_center()
            .gap_2()
            .child(wsl_footer_status(status))
            .child(actions)
            .into_element()
        }
      });
      modal_card_sized(
        px(620.0).into(),
        "WSL 管理",
        // 版本两行在顶部（ADR-073 修订）：WSL 版本 + 内核版本各占一行，不再
        // 拼进标题；列表内容高度出现、超过 300 限高滚动（ADR-073），
        // flex_1 + min_h(0) 让窗口较矮时随卡片收缩，不被 overflow_hidden 裁死。
        view()
          .flex_col()
          .gap_1()
          .child({
            let version = version;
            dynamic(move || {
              let Some((wsl_version, kernel)) = version.get() else {
                return view().into_element();
              };
              view()
                .flex_col()
                .gap(px(2.0))
                .px_2()
                .child(kv_row("WSL 版本", wsl_version))
                .children(kernel.map(|kernel| kv_row("内核版本", kernel)))
                .into_element()
            })
          })
          .child(scroll().max_h(px(300.0)).flex_1().min_h(px(0.0)).child(rows)),
        footer,
      )
      .into_element()
    }
  };

  let render_install = {
    let state = state.clone();
    let load_online = load_online.clone();
    let submit_install = submit_install.clone();
    let back = back.clone();
    move || -> AnyElement {
      let state = state.clone();
      let load_online = load_online.clone();
      let submit_install = submit_install.clone();
      let back = back.clone();
      let body = dynamic(move || {
        let busy_now = busy.get().is_some();
        let online_now = online.get();
        let (items, ready, trigger_label) = match &online_now {
          WslOnline::Ready(names) => {
            let label = match install_selected.get() {
              Some(index) => names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("点击选择 Distribution（共 {} 个）", names.len())),
              None => format!("点击选择 Distribution（共 {} 个）", names.len()),
            };
            (
              names
                .iter()
                .enumerate()
                .map(|(index, name)| SelectItem::new(index.to_string(), name.clone()))
                .collect::<Vec<_>>(),
              true,
              label,
            )
          }
          WslOnline::Failed(_) => (Vec::new(), false, "镜像列表加载失败".to_owned()),
          WslOnline::NotLoaded | WslOnline::Loading => (Vec::new(), false, "正在加载镜像列表".to_owned()),
        };
        let mirror = view()
          .flex_col()
          .gap_1()
          .child(
            select()
              .test_id("wsl-mirror-select")
              .w_full()
              .accessibility_label("Distribution")
              .placeholder("点击选择 Distribution")
              .disabled(!ready)
              .popup_style(select_popup_style)
              .list_class(SELECT_LIST_CLASS)
              .item_class(SELECT_ITEM_CLASS)
              .cover(false)
              .items(items)
              .value(move || {
                install_selected
                  .get()
                  .map(|index| SharedString::from(index.to_string()))
              })
              .open(move || Some(mirror_open.get()))
              .on_open_change({
                let state = state.clone();
                move |event: &SelectEvent| {
                  if let SelectEvent::OpenChange(next, _) = event {
                    mirror_open.set(*next);
                    state.wsl_dropdown_open.set(*next);
                  }
                }
              })
              .on_change(move |value: &Option<SharedString>| {
                let Some(value) = value else {
                  return;
                };
                if let Ok(index) = value.parse::<usize>() {
                  install_selected.set(Some(index));
                }
              })
              .trigger(select_trigger(move || trigger_label.clone())),
          )
          .children(match &online_now {
            WslOnline::Failed(error) => Some(
              view()
                .flex_col()
                .gap_1()
                .child(banner(error.clone(), true))
                .child(secondary_button("重试", {
                  let load_online = load_online.clone();
                  move || load_online()
                }))
                .into_element(),
            ),
            _ => None,
          });
        let pick_location: Rc<dyn Fn()> = Rc::new(move || {
          if busy.get_untracked().is_some() {
            return;
          }
          task_owner.run(|| {
            spawn(async move {
              if let Ok(Some(paths)) = pick_paths(OpenDialog::folders().multiple(false)).await
                && let Some(path) = paths.first()
              {
                install_location.set(path.to_string_lossy().into_owned());
              }
            })
          });
        });
        let location_row = view()
          .flex_row()
          .items_end()
          .gap_2()
          .child(
            view().flex_1().min_w(px(0.0)).child(stacked(
              "安装位置（留空 = 系统默认）",
              text_input("默认（用户目录）")
                .value(install_location)
                .on_change(move |text: &str| install_location.set(text.to_owned())),
            )),
          )
          .child(secondary_button("选择", move || pick_location()));
        let option = |label: &'static str, explanation: &'static str, value: Signal<bool>| {
          view()
            .flex_col()
            .child(check_row(label, value))
            .child(
              text(explanation)
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element()
        };
        view()
          .flex_col()
          .gap_2()
          .child(mirror)
          .child(location_row)
          .child(stacked(
            "自定义名称（留空 = 与 Distribution 同名）",
            text_input("与 Distribution 同名")
              .value(install_name)
              .on_change(move |text: &str| install_name.set(text.to_owned())),
          ))
          .child(stacked(
            "自定义用户名（留空 = Distribution 默认）",
            text_input("Distribution 默认（首次启动引导创建）")
              .value(install_user)
              .on_change(move |text: &str| install_user.set(text.to_owned())),
          ))
          .child(stacked(
            "磁盘大小（如 256GB，留空 = 默认）",
            text_input("默认大小")
              .value(install_vhd_size)
              .on_change(move |text: &str| install_vhd_size.set(text.to_owned())),
          ))
          .child(option(
            "装完不自动启动",
            "装完不自动启动该 Distribution、不进首次设置向导，回到管理页列表手动打开。",
            install_no_launch,
          ))
          .child(option(
            "从网络下载",
            "从网络源而非 Microsoft Store 下载 Distribution；商店登录或同步有问题时勾选。",
            install_web_download,
          ))
          .child(option(
            "固定大小磁盘",
            "创建时按上方「磁盘大小」上限一次性占满文件（性能更稳、占用即刻确定）；不勾则按需增长。默认上限 1TB。",
            install_fixed_vhd,
          ))
          .child(
            text(if busy_now {
              "有命令在运行，操作已暂停"
            } else {
              "wsl --install -d；确认后开始下载安装，进度与结果在管理页头部状态行。自定义用户名在装完后创建并设为默认（会短暂启动一次该 Distribution），勾选「装完不自动启动」时随后终止。"
            })
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .children(install_notice.get().map(|notice| banner(notice, true).into_element()))
          .into_element()
      });
      let footer = dynamic({
        let submit_install = submit_install.clone();
        let back = back.clone();
        move || {
          let has_mirror = matches!(online.get(), WslOnline::Ready(_)) && install_selected.get().is_some();
          let enabled = !busy.get().is_some() && has_mirror;
          let submit = submit_install.clone();
          let back_now = back.clone();
          view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(wsl_action_button(
              "安装",
              WslButtonKind::Primary,
              enabled,
              move || submit(),
            ))
            .child(view().flex_1())
            .child(wsl_action_button("关闭", WslButtonKind::Secondary, true, move || {
              back_now()
            }))
            .into_element()
        }
      });
      modal_card_sized(
        px(480.0).into(),
        "新增 WSL",
        view()
          .flex_1()
          .min_h(px(0.0))
          .flex_col()
          .child(scroll().flex_1().min_h(px(0.0)).child(body)),
        footer,
      )
      // modal_card_sized 只限 max_h，卡片高度随内容走；内层 scroll().flex_1
      // 在自适应高度的卡片里内蕴高度为 0，表单会整体塌缩，必须像连接弹窗
      // 一样在外层钉住高度（ADR-056）。
      .h(px(560.0))
      .into_element()
    }
  };

  let render_settings = {
    let execute = execute.clone();
    let save_settings = save_settings.clone();
    let start_read = start_read.clone();
    let back = back.clone();
    let confirm_pending = confirm_pending.clone();
    move || -> AnyElement {
      let execute = execute.clone();
      let save_settings = save_settings.clone();
      let start_read = start_read.clone();
      let back = back.clone();
      let body = dynamic(move || {
        let busy_now = busy.get().is_some();
        // 订阅校验提示：随其变化重绘设置正文
        let _ = settings_notice.get();
        let note = view()
          .flex_none()
          .child(
            text("以下为 /etc/wsl.conf 的 Distribution 级配置；修改保存后需终止并重新打开 Distribution 才生效。来源：learn.microsoft.com/windows/wsl/wsl-config")
              .text_size(text_meta())
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .into_element();
        let main: AnyElement = match settings_state.get() {
          Some(WslSettingsState::NotRunning(distro)) => view()
            .flex_col()
            .gap_1()
            .child(
              text(format!("{distro} 当前未运行。"))
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              text("读取 /etc/wsl.conf 需要启动 Distribution（通常需要数秒）。点下方「启动并读取」确认后开始；只想改配置、不想现在启动的话，先关闭这个窗口。")
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element(),
          Some(WslSettingsState::Failed(_, message)) => banner(message, true).into_element(),
          Some(WslSettingsState::Ready(draft)) => {
            wsl_conf_ready_body(&draft, busy_now, &execute, settings_notice, pending_confirm)
          }
          _ => text("正在读取 /etc/wsl.conf")
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
            .into_element(),
        };
        let show_note = !matches!(settings_state.get_untracked(), Some(WslSettingsState::NotRunning(_)));
        view()
          .flex_col()
          .gap_3()
          .children(show_note.then_some(note))
          .child(main)
          .into_element()
      });
      let footer = dynamic({
        let save_settings = save_settings.clone();
        let start_read = start_read.clone();
        let back = back.clone();
        let confirm_pending = confirm_pending.clone();
        move || {
          let confirm = pending_confirm.get();
          let busy_label = busy.get();
          let message_now = message.get();
          let busy_now = busy_label.is_some();
          let not_running = matches!(settings_state.get(), Some(WslSettingsState::NotRunning(_)));
          let ready = matches!(settings_state.get(), Some(WslSettingsState::Ready(_)));
          let (label, enabled) = if not_running {
            ("启动并读取", !busy_now)
          } else {
            ("保存设置", !busy_now && ready)
          };
          let save = save_settings.clone();
          let start = start_read.clone();
          let back_now = back.clone();
          let status = confirm
            .as_ref()
            .map(|item| {
              let (body, _, danger) = wsl_confirm_copy(item);
              (
                body,
                if danger {
                  WslStatusTone::Danger
                } else {
                  WslStatusTone::Notice
                },
              )
            })
            .or_else(|| busy_label.clone().map(|label| (label, WslStatusTone::Busy)))
            .or_else(|| {
              message_now.clone().map(|(value, danger)| {
                (
                  value,
                  if danger {
                    WslStatusTone::Danger
                  } else {
                    WslStatusTone::Notice
                  },
                )
              })
            });
          let actions = if confirm.is_some() {
            wsl_confirm_actions(pending_confirm, confirm_pending.clone())
          } else {
            view()
              .flex_row()
              .items_center()
              .gap_2()
              .child(wsl_action_button(label, WslButtonKind::Primary, enabled, move || {
                if not_running {
                  start()
                } else if ready {
                  save()
                }
              }))
              .child(wsl_action_button("关闭", WslButtonKind::Secondary, true, move || {
                back_now()
              }))
              .into_element()
          };
          view()
            .w_full()
            .flex_row()
            .items_center()
            .gap_2()
            .child(wsl_footer_status(status))
            .child(actions)
            .into_element()
        }
      });
      modal_card_sized(
        px(460.0).into(),
        move || match settings_state.get() {
          Some(WslSettingsState::Ready(draft)) => format!("Distribution 设置 — {}", draft.distro),
          Some(WslSettingsState::NotRunning(distro))
          | Some(WslSettingsState::Loading(distro))
          | Some(WslSettingsState::Failed(distro, _)) => format!("Distribution 设置 — {distro}"),
          None => "Distribution 设置".to_owned(),
        },
        view()
          .flex_1()
          .min_h(px(0.0))
          .flex_col()
          .child(scroll().flex_1().min_h(px(0.0)).child(body)),
        footer,
      )
      // 同「新增 WSL」：外层钉高度，否则内层 flex_1 滚动区塌缩成空卡片。
      .h(px(640.0))
      .into_element()
    }
  };

  let backdrop_state = state.clone();
  let back_for_backdrop = back.clone();
  overlay(
    move || {
      if backdrop_state.wsl_view.get_untracked() != WslView::List {
        back_for_backdrop()
      } else {
        backdrop_state.modal.set(Modal::None)
      }
    },
    dynamic(move || match back_list.get() {
      WslView::List => render_list(),
      WslView::Install => render_install(),
      WslView::DistroSettings => render_settings(),
    }),
  )
}

/// 管理命令执行口：(动作名, 成功提示文案, 后台作业)；None 文案 = 界面已可见不提示。
#[cfg(windows)]
type WslExecute = Rc<dyn Fn(String, Option<String>, Box<dyn FnOnce() -> Result<(), String> + Send>)>;

/// 在线安装候选的加载态（打开安装子层时才拉；失败在子层内呈现并可重试）。
#[cfg(windows)]
#[derive(Clone, PartialEq, Eq)]
enum WslOnline {
  NotLoaded,
  Loading,
  Ready(Vec<String>),
  Failed(String),
}

/// 分发版设置子层会话：未运行（等确认启动）/ 读取中 / 失败 / 可编辑草稿。
#[cfg(windows)]
#[derive(Clone)]
enum WslSettingsState {
  NotRunning(String),
  Loading(String),
  Failed(String, String),
  Ready(Rc<WslConfDraft>),
}

// signal 要求值类型 PartialEq：草稿内部是信号，相等只按会话阶段+目标判
// （Ready 换草稿必经 Loading 中间态，阶段不同即通知，不会漏更新）。

#[cfg(windows)]
impl PartialEq for WslSettingsState {
  fn eq(&self, other: &Self) -> bool {
    match (self, other) {
      (Self::NotRunning(a), Self::NotRunning(b)) => a == b,
      (Self::Loading(a), Self::Loading(b)) => a == b,
      (Self::Failed(a, a_err), Self::Failed(b, b_err)) => a == b && a_err == b_err,
      (Self::Ready(_), Self::Ready(_)) => true,
      _ => false,
    }
  }
}

/// 可编辑草稿：`original` 是读取原文（保存合并基底），`conf` 是布尔草稿，
/// 文本项各自一个信号（留空 = 删除该键恢复默认）。
#[cfg(windows)]
struct WslConfDraft {
  distro: String,
  original: String,
  conf: Signal<WslConfSettings>,
  user: Signal<String>,
  hostname: Signal<String>,
  boot_command: Signal<String>,
  boot_init_timeout: Signal<String>,
  automount_root: Signal<String>,
  automount_options: Signal<String>,
  automount_cgroups: Signal<String>,
  resize: Signal<String>,
  move_to: Signal<String>,
}

#[cfg(windows)]
impl WslConfDraft {
  fn new(distro: String, original: String) -> Self {
    let conf = zhimaterm_local::wsl::parse_wsl_conf(&original);
    let text = |value: &Option<String>| signal(value.clone().unwrap_or_default());
    Self {
      distro,
      original,
      user: text(&conf.user_default),
      hostname: text(&conf.network_hostname),
      boot_command: text(&conf.boot_command),
      boot_init_timeout: text(&conf.boot_init_timeout),
      automount_root: text(&conf.automount_root),
      automount_options: text(&conf.automount_options),
      automount_cgroups: text(&conf.automount_cgroups),
      resize: signal(String::new()),
      move_to: signal(String::new()),
      conf: signal(conf),
    }
  }
}

/// 页内确认对象（代替 GPUI 叠放 Dialog）。
#[cfg(windows)]
#[derive(Clone, PartialEq)]
enum WslConfirm {
  Delete(String),
  ForceShutdown,
  Move { name: String, location: String },
}

/// `/etc/wsl.conf` 的布尔开关键（toggle 落点）；显示值 = 草稿显式值或官方默认值。
#[cfg(windows)]
#[derive(Clone, Copy)]
enum WslConfBool {
  BootSystemd,
  BootProtectBinfmt,
  NetworkGenerateHosts,
  NetworkGenerateResolvConf,
  InteropEnabled,
  InteropAppendWindowsPath,
  GpuEnabled,
  GpuAppendLibPath,
  TimeUseWindowsTimezone,
  AutomountEnabled,
  AutomountMountFsTab,
  AutomountLdconfig,
}

#[cfg(windows)]
impl WslConfBool {
  fn get(self, conf: &WslConfSettings) -> Option<bool> {
    match self {
      WslConfBool::BootSystemd => conf.boot_systemd,
      WslConfBool::BootProtectBinfmt => conf.boot_protect_binfmt,
      WslConfBool::NetworkGenerateHosts => conf.network_generate_hosts,
      WslConfBool::NetworkGenerateResolvConf => conf.network_generate_resolv_conf,
      WslConfBool::InteropEnabled => conf.interop_enabled,
      WslConfBool::InteropAppendWindowsPath => conf.interop_append_windows_path,
      WslConfBool::GpuEnabled => conf.gpu_enabled,
      WslConfBool::GpuAppendLibPath => conf.gpu_append_lib_path,
      WslConfBool::TimeUseWindowsTimezone => conf.time_use_windows_timezone,
      WslConfBool::AutomountEnabled => conf.automount_enabled,
      WslConfBool::AutomountMountFsTab => conf.automount_mount_fs_tab,
      WslConfBool::AutomountLdconfig => conf.automount_ldconfig,
    }
  }

  fn set(self, conf: &mut WslConfSettings, value: bool) {
    match self {
      WslConfBool::BootSystemd => conf.boot_systemd = Some(value),
      WslConfBool::BootProtectBinfmt => conf.boot_protect_binfmt = Some(value),
      WslConfBool::NetworkGenerateHosts => conf.network_generate_hosts = Some(value),
      WslConfBool::NetworkGenerateResolvConf => conf.network_generate_resolv_conf = Some(value),
      WslConfBool::InteropEnabled => conf.interop_enabled = Some(value),
      WslConfBool::InteropAppendWindowsPath => conf.interop_append_windows_path = Some(value),
      WslConfBool::GpuEnabled => conf.gpu_enabled = Some(value),
      WslConfBool::GpuAppendLibPath => conf.gpu_append_lib_path = Some(value),
      WslConfBool::TimeUseWindowsTimezone => conf.time_use_windows_timezone = Some(value),
      WslConfBool::AutomountEnabled => conf.automount_enabled = Some(value),
      WslConfBool::AutomountMountFsTab => conf.automount_mount_fs_tab = Some(value),
      WslConfBool::AutomountLdconfig => conf.automount_ldconfig = Some(value),
    }
  }

  /// 当前显示值：草稿已设置用实际值，未设置用 WSL 默认值。
  fn display(self, conf: &WslConfSettings) -> bool {
    self.get(conf).unwrap_or_else(|| self.default_value())
  }

  fn is_set(self, conf: &WslConfSettings) -> bool {
    self.get(conf).is_some()
  }

  /// WSL 官方默认值（learn.microsoft.com/windows/wsl/wsl-config）。
  fn default_value(self) -> bool {
    match self {
      WslConfBool::BootSystemd => false,
      WslConfBool::BootProtectBinfmt
      | WslConfBool::NetworkGenerateHosts
      | WslConfBool::NetworkGenerateResolvConf
      | WslConfBool::InteropEnabled
      | WslConfBool::InteropAppendWindowsPath
      | WslConfBool::GpuEnabled
      | WslConfBool::GpuAppendLibPath
      | WslConfBool::TimeUseWindowsTimezone
      | WslConfBool::AutomountEnabled
      | WslConfBool::AutomountMountFsTab
      | WslConfBool::AutomountLdconfig => true,
    }
  }

  /// 翻转草稿：未设置时展示的是默认值，点一下写入相反的显式值；保存时才落键。
  fn toggle(self, conf: &mut WslConfSettings) {
    let value = !self.display(conf);
    self.set(conf, value);
  }
}

/// 分发版设置各项的官网解释（learn.microsoft.com/windows/wsl/wsl-config 中文口径）。
#[cfg(windows)]
mod wsl_conf_docs {
  pub const BOOT_SYSTEMD: &str =
    "在该 Distribution 中使用 systemd 作为 init 系统。需要 WSL 0.67.6 或更高版本，默认值取决于 Distribution。";
  pub const BOOT_COMMAND: &str = "该 Distribution 每次启动时以 root 身份执行的命令，例如 service docker start。其输出不会显示，执行失败也不会终止启动。";
  pub const BOOT_PROTECT_BINFMT: &str = "开启时，WSL 会保留用于 Windows 互操作的 binfmt 注册，systemd 无法将其替换。关闭后注册交由 systemd 管理，可能导致 Distribution 中无法运行 Windows 程序。需要 Windows 11 或 Server 2022。";
  pub const BOOT_INIT_TIMEOUT: &str =
    "WSL 等待 systemd 初始化完成的毫秒数，默认 10000（10 秒）。systemd 服务较多、启动超时的 Distribution 可以调大。";
  pub const NETWORK_GENERATE_HOSTS: &str = "让 WSL 根据 Windows 主机生成 /etc/hosts（主机名与 IP 地址的静态映射）。";
  pub const NETWORK_GENERATE_RESOLV_CONF: &str =
    "让 WSL 使用 Windows 主机的 DNS 服务器生成 /etc/resolv.conf。若要使用自己的 DNS 配置，请关闭此项。";
  pub const NETWORK_HOSTNAME: &str = "该 Distribution 的主机名。默认为 Windows 计算机名。";
  pub const INTEROP_ENABLED: &str = "允许该 Distribution 启动 Windows 可执行文件。需要 Windows 10 1809 或更高版本。";
  pub const INTEROP_APPEND_WINDOWS_PATH: &str =
    "将 Windows 的 PATH 追加到 Linux 的 PATH，以便按名称调用 Windows 程序。";
  pub const GPU_ENABLED: &str = "允许 Linux 应用程序通过准虚拟化访问 Windows GPU。";
  pub const GPU_APPEND_LIB_PATH: &str =
    "GPU 支持开启时，把 /usr/lib/wsl/lib 加入 $PATH，使 Linux 应用能找到 WSL 提供的 GPU 库。";
  pub const TIME_USE_WINDOWS_TIMEZONE: &str = "使该 Distribution 的时区与 Windows 中设置的时区保持一致并同步。";
  pub const AUTOMOUNT_ENABLED: &str =
    "自动将 Windows 固定驱动器（如 C:/、D:/）挂载到挂载根目录下；关闭后仍可手动或通过 fstab 挂载。";
  pub const AUTOMOUNT_MOUNT_FS_TAB: &str = "Distribution 启动时处理 /etc/fstab 中的条目。";
  pub const AUTOMOUNT_ROOT: &str = "Windows 驱动器挂到的目录。默认 /mnt/，因此 C 盘会挂载到 /mnt/c。";
  pub const AUTOMOUNT_OPTIONS: &str = "Windows 驱动器的 DrvFs 选项，以逗号分隔：uid、gid、umask、fmask、dmask、metadata 和 case。若同时设置了 metadata，umask、fmask 和 dmask 不会生效。示例：metadata,uid=1000,gid=1000,umask=22";
  pub const AUTOMOUNT_LDCONFIG: &str =
    "把 Windows 提供的 GPU 库加入动态链接器搜索路径并运行 ldconfig。仅在 WSL2 且开启 GPU 支持时生效。";
  pub const AUTOMOUNT_CGROUPS: &str = "选择 WSL2 挂载的 cgroup 层级：v1 或 v2，默认 v2。仅在容器工具需要旧层级时才改。";
  pub const USER_DEFAULT: &str = "以该用户身份启动首次 WSL 会话。留空 = 使用 Distribution 首次运行时创建的初始用户。";
}

/// Ready 态的分发版设置：wsl.conf 分组开关/文本项 + 管理操作组。
#[cfg(windows)]
fn wsl_conf_ready_body(
  draft: &Rc<WslConfDraft>,
  busy_now: bool,
  execute: &WslExecute,
  settings_notice: Signal<Option<String>>,
  pending_confirm: Signal<Option<WslConfirm>>,
) -> AnyElement {
  use zhimaterm_local::wsl;

  let conf = draft.conf.get();
  let toggle_item = |key: WslConfBool, label: &'static str, desc: &'static str| {
    let draft = draft.clone();
    wsl_bool_item(label, desc, key, &conf, move || {
      draft.conf.update(|current| key.toggle(current));
    })
  };
  let text_item =
    |label: &'static str, desc: &'static str, is_set: bool, placeholder: &'static str, value: Signal<String>| {
      wsl_text_item(label, desc, is_set, placeholder, value)
    };

  let boot = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::BootSystemd,
      "启用 systemd",
      wsl_conf_docs::BOOT_SYSTEMD,
    ))
    .child(text_item(
      "启动命令",
      wsl_conf_docs::BOOT_COMMAND,
      conf.boot_command.is_some(),
      "service docker start",
      draft.boot_command,
    ))
    .child(text_item(
      "systemd 初始化超时（毫秒）",
      wsl_conf_docs::BOOT_INIT_TIMEOUT,
      conf.boot_init_timeout.is_some(),
      "10000",
      draft.boot_init_timeout,
    ))
    .child(toggle_item(
      WslConfBool::BootProtectBinfmt,
      "保护 binfmt 注册",
      wsl_conf_docs::BOOT_PROTECT_BINFMT,
    ));
  let network = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::NetworkGenerateHosts,
      "生成 /etc/hosts",
      wsl_conf_docs::NETWORK_GENERATE_HOSTS,
    ))
    .child(toggle_item(
      WslConfBool::NetworkGenerateResolvConf,
      "生成 /etc/resolv.conf",
      wsl_conf_docs::NETWORK_GENERATE_RESOLV_CONF,
    ))
    .child(text_item(
      "主机名",
      wsl_conf_docs::NETWORK_HOSTNAME,
      conf.network_hostname.is_some(),
      "Windows 计算机名",
      draft.hostname,
    ));
  let interop = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::InteropEnabled,
      "运行 Windows 程序",
      wsl_conf_docs::INTEROP_ENABLED,
    ))
    .child(toggle_item(
      WslConfBool::InteropAppendWindowsPath,
      "追加 Windows PATH",
      wsl_conf_docs::INTEROP_APPEND_WINDOWS_PATH,
    ));
  let automount = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::AutomountEnabled,
      "挂载 Windows 驱动器",
      wsl_conf_docs::AUTOMOUNT_ENABLED,
    ))
    .child(toggle_item(
      WslConfBool::AutomountMountFsTab,
      "处理 /etc/fstab",
      wsl_conf_docs::AUTOMOUNT_MOUNT_FS_TAB,
    ))
    .child(text_item(
      "挂载根目录",
      wsl_conf_docs::AUTOMOUNT_ROOT,
      conf.automount_root.is_some(),
      "/mnt/",
      draft.automount_root,
    ))
    .child(text_item(
      "挂载选项",
      wsl_conf_docs::AUTOMOUNT_OPTIONS,
      conf.automount_options.is_some(),
      "metadata,uid=1000,gid=1000,umask=22",
      draft.automount_options,
    ))
    .child(toggle_item(
      WslConfBool::AutomountLdconfig,
      "GPU 库加入链接路径",
      wsl_conf_docs::AUTOMOUNT_LDCONFIG,
    ))
    .child(text_item(
      "cgroup 层级（v1 / v2）",
      wsl_conf_docs::AUTOMOUNT_CGROUPS,
      conf.automount_cgroups.is_some(),
      "v2",
      draft.automount_cgroups,
    ));
  let gpu = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::GpuEnabled,
      "GPU 加速",
      wsl_conf_docs::GPU_ENABLED,
    ))
    .child(toggle_item(
      WslConfBool::GpuAppendLibPath,
      "GPU 库加入 PATH",
      wsl_conf_docs::GPU_APPEND_LIB_PATH,
    ));
  let time = view().flex_col().gap_2().child(toggle_item(
    WslConfBool::TimeUseWindowsTimezone,
    "使用 Windows 时区",
    wsl_conf_docs::TIME_USE_WINDOWS_TIMEZONE,
  ));
  let user_group = view().flex_col().gap_2().child(text_item(
    "默认用户",
    wsl_conf_docs::USER_DEFAULT,
    conf.user_default.is_some(),
    "tester",
    draft.user,
  ));

  // 管理操作组（wsl --manage）：独立执行，不等保存；执行完成回列表页
  let name = draft.distro.clone();
  let sparse_on = {
    let execute = execute.clone();
    let name = name.clone();
    move || {
      let label = format!("设置 {name} 磁盘为稀疏");
      let message_text = format!("{label}完成");
      let name = name.clone();
      execute(
        label,
        Some(message_text),
        Box::new(move || wsl::manage_set_sparse(&name, true).map(|_| ())),
      );
    }
  };
  let sparse_off = {
    let execute = execute.clone();
    let name = name.clone();
    move || {
      let label = format!("设置 {name} 磁盘为非稀疏");
      let message_text = format!("{label}完成");
      let name = name.clone();
      execute(
        label,
        Some(message_text),
        Box::new(move || wsl::manage_set_sparse(&name, false).map(|_| ())),
      );
    }
  };
  let resize_target = draft.resize;
  let submit_resize = {
    let execute = execute.clone();
    let name = name.clone();
    move || {
      let size = resize_target.get_untracked().trim().to_owned();
      if size.is_empty() {
        settings_notice.set(Some("目标大小不能为空（如 512GB）".to_owned()));
        return;
      }
      settings_notice.set(None);
      let label = format!("调整 {name} 磁盘为 {size}");
      let message_text = format!("{label}完成");
      let name = name.clone();
      execute(
        label,
        Some(message_text),
        Box::new(move || wsl::manage_resize(&name, &size).map(|_| ())),
      );
    }
  };
  let move_target = draft.move_to;
  let submit_move = {
    let name = name.clone();
    move || {
      let location = move_target.get_untracked().trim().to_owned();
      if location.is_empty() {
        settings_notice.set(Some("目标位置不能为空".to_owned()));
        return;
      }
      settings_notice.set(None);
      pending_confirm.set(Some(WslConfirm::Move {
        name: name.clone(),
        location,
      }));
    }
  };
  let manage = view()
    .flex_col()
    .gap_2()
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
          text("稀疏 VHD（自动回收磁盘空间）：")
            .text_size(text_caption())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        )
        .child(wsl_row_button("设为稀疏", false, !busy_now, sparse_on))
        .child(wsl_row_button("设为非稀疏", false, !busy_now, sparse_off)),
    )
    .child(
      view()
        .flex_row()
        .items_end()
        .gap_2()
        .child(
          view().flex_1().min_w(px(0.0)).child(stacked(
            "磁盘大小（如 512GB）",
            text_input("512GB")
              .value(resize_target)
              .on_change(move |text: &str| resize_target.set(text.to_owned())),
          )),
        )
        .child(wsl_row_button("调整", false, !busy_now, submit_resize)),
    )
    .child(
      view()
        .flex_row()
        .items_end()
        .gap_2()
        .child(
          view().flex_1().min_w(px(0.0)).child(stacked(
            "移动到新位置",
            text_input(r"D:\wsl\new-home")
              .value(move_target)
              .on_change(move |text: &str| move_target.set(text.to_owned())),
          )),
        )
        .child(wsl_row_button("移动", false, !busy_now, submit_move)),
    );

  let group = |title: &'static str, body: AnyElement| {
    view()
      .flex_col()
      .gap_2()
      .child(section(title))
      .child(body)
      .into_element()
  };
  view()
    .flex_col()
    .gap_3()
    .child(group("启动", boot.into_element()))
    .child(wsl_hdivider())
    .child(group("网络", network.into_element()))
    .child(wsl_hdivider())
    .child(group("互操作", interop.into_element()))
    .child(wsl_hdivider())
    .child(group("自动挂载", automount.into_element()))
    .child(wsl_hdivider())
    .child(group("GPU", gpu.into_element()))
    .child(wsl_hdivider())
    .child(group("时间", time.into_element()))
    .child(wsl_hdivider())
    .child(group("用户", user_group.into_element()))
    .child(wsl_hdivider())
    .child(group("管理操作", manage.into_element()))
    .children(settings_notice.get().map(|notice| banner(notice, true).into_element()))
    .into_element()
}

/// 「默认」徽标：名称右侧小字，表示当前值是 WSL 默认值而非显式设置。
#[cfg(windows)]
fn wsl_default_badge() -> AnyElement {
  view()
    .flex_none()
    .px(px(SPACE_1))
    .py(px(SPACE_0_5))
    .rounded(radius_sm())
    .border_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
    .child(
      text("默认")
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .into_element()
}

/// 默认分发版 tag：紧贴名称右侧，运行状态 chip 与之并排。
#[cfg(windows)]
fn wsl_default_tag() -> AnyElement {
  view()
    .flex_none()
    .px(px(SPACE_1))
    .py(px(SPACE_0_5))
    .rounded(radius_sm())
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_success))
    .child(text("默认").text_size(text_caption()).text_color(move || {
      color(zhimaterm_base::theme::readable_on(
        zhimaterm_ui::theme::tokens().bg_success,
      ))
    }))
    .into_element()
}

/// 运行状态 chip：运行中绿底、已停止灰底，一眼可辨。
#[cfg(windows)]
fn wsl_status_chip(running: bool) -> AnyElement {
  view()
    .flex_none()
    .px(px(SPACE_1))
    .py(px(SPACE_0_5))
    .rounded(radius_sm())
    .bg(move || {
      color(if running {
        zhimaterm_ui::theme::tokens().bg_success
      } else {
        zhimaterm_ui::theme::tokens().bg_row
      })
    })
    .child(
      text(if running { "运行中" } else { "已停止" })
        .text_size(text_caption())
        .text_color(move || {
          color(if running {
            zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_success)
          } else {
            zhimaterm_ui::theme::tokens().fg_muted
          })
        }),
    )
    .into_element()
}

/// 自绘开关：胶囊+圆点，激活时 accent 底圆点居右；样式只由当前值决定
/// （未显式设置时展示默认值同样实色，「默认」由徽标标注）。
#[cfg(windows)]
fn wsl_toggle(active: bool, label: &'static str, on_press: impl Fn() + 'static) -> AnyElement {
  switch()
    .checked(active)
    .accessibility_label(label)
    .focus_visible(focus_ring)
    .control_motion()
    .on_change(move |_: &bool| on_press())
    // 圆点位移走 nsh 的 `checked:` 投影（thumb_style 无法按状态分支），
    // 行程 = 轨道 30 − 内边距 2×2 − 圆点 10 = 16px，即 translate-x-4。
    .thumb_class("transition-transform checked:translate-x-4")
    .track_style(move |s| {
      s.w(px(30.0))
        .h(px(16.0))
        .flex_none()
        .items_center()
        .px(px(2.0))
        .rounded_full()
        .border_1()
        .border_color(color(if active {
          zhimaterm_ui::theme::tokens().bg_accent
        } else {
          zhimaterm_ui::theme::tokens().border_control
        }))
        .bg(color(if active {
          zhimaterm_ui::theme::tokens().bg_accent
        } else {
          zhimaterm_ui::theme::tokens().bg_row
        }))
    })
    .thumb_style(move |s| {
      s.size(px(10.0)).rounded_full().bg(color(if active {
        zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_accent)
      } else {
        zhimaterm_ui::theme::tokens().fg_muted
      }))
    })
    .into_element()
}

/// 一项布尔设置：开关+名称一行，下方官网解释与设置状态行。
#[cfg(windows)]
fn wsl_bool_item(
  label: &'static str,
  desc: &'static str,
  key: WslConfBool,
  conf: &WslConfSettings,
  on_toggle: impl Fn() + 'static,
) -> AnyElement {
  let value = key.display(conf);
  let is_set = key.is_set(conf);
  view()
    .flex_col()
    .gap(px(2.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(wsl_toggle(value, label, on_toggle))
        .child(
          text(label)
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .children((!is_set).then(wsl_default_badge)),
    )
    .child(
      text(desc)
        .text_size(text_meta())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(if is_set {
        "已设置（保存后写入 wsl.conf）"
      } else {
        "未设置 — 默认值临时生效，点击覆盖"
      })
      .text_size(text_caption())
      .text_color(move || color(zhimaterm_ui::theme::tokens().fg_faint)),
    )
    .into_element()
}

/// 一项文本设置：标签（+默认徽标）+ 输入框 + 官网解释；已设置时状态行独占一行。
#[cfg(windows)]
fn wsl_text_item(
  label: &'static str,
  desc: &'static str,
  is_set: bool,
  placeholder: &'static str,
  value: Signal<String>,
) -> AnyElement {
  view()
    .flex_col()
    .gap(px(2.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
          text(label)
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .children((!is_set).then(wsl_default_badge)),
    )
    .child(
      text_input(placeholder)
        .value(value)
        .on_change(move |text: &str| value.set(text.to_owned())),
    )
    .child(
      text(desc)
        .text_size(text_meta())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .children(is_set.then(|| {
      text("已设置（保存后写入 wsl.conf）")
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_faint))
        .into_element()
    }))
    .into_element()
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WslButtonKind {
  Primary,
  Secondary,
  Danger,
}

/// 管理页动作按钮：三档配色，禁用态统一降为灰（点击另由 enabled 守卫）。
#[cfg(windows)]
fn wsl_action_button(
  label: &'static str,
  kind: WslButtonKind,
  enabled: bool,
  on_press: impl Fn() + 'static,
) -> AnyElement {
  button()
    .h(px(CONTROL_SM))
    .px_2()
    .flex_none()
    .items_center()
    .justify_center()
    .rounded(radius())
    .border_1()
    .border_color(move || {
      color(if !enabled {
        zhimaterm_ui::theme::tokens().border_subtle
      } else {
        match kind {
          WslButtonKind::Primary => zhimaterm_ui::theme::tokens().bg_accent,
          WslButtonKind::Danger => zhimaterm_ui::theme::tokens().border_subtle,
          WslButtonKind::Secondary => zhimaterm_ui::theme::tokens().border_control,
        }
      })
    })
    .bg(move || {
      color(if !enabled {
        zhimaterm_ui::theme::tokens().bg_row
      } else {
        match kind {
          WslButtonKind::Primary => zhimaterm_ui::theme::tokens().bg_accent,
          WslButtonKind::Secondary => zhimaterm_ui::theme::tokens().bg_panel,
          WslButtonKind::Danger => zhimaterm_ui::theme::tokens().bg_danger,
        }
      })
    })
    .hover(move |s| if enabled { s.opacity(0.85) } else { s })
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .disabled(!enabled)
    .accessibility_label(label)
    .on_press(on_press)
    .child(text(label).text_size(text_body()).text_color(move || {
      color(if !enabled {
        zhimaterm_ui::theme::tokens().fg_muted
      } else {
        match kind {
          WslButtonKind::Primary => zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_accent),
          WslButtonKind::Secondary => zhimaterm_ui::theme::tokens().fg,
          // danger_text 是对面板底调的；彩底文字用 readable_on 保对比。
          WslButtonKind::Danger => zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_danger),
        }
      })
    }))
    .into_element()
}

/// 行操作小按钮：危险项（删除）红字；禁用（忙碌中）只降视觉不触发。
#[cfg(windows)]
fn wsl_row_button(label: &'static str, danger: bool, enabled: bool, on_press: impl Fn() + 'static) -> AnyElement {
  button()
    .h(px(CONTROL_XS))
    .px_2()
    .flex_none()
    .items_center()
    .justify_center()
    .rounded(radius_sm())
    .border_1()
    .border_color(move || {
      color(if !enabled || danger {
        zhimaterm_ui::theme::tokens().border_subtle
      } else {
        // 与 secondary_button 同档：小按钮描边走 control 档。
        zhimaterm_ui::theme::tokens().border_control
      })
    })
    .hover(move |s| if enabled { s.opacity(0.85) } else { s })
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .disabled(!enabled)
    .accessibility_label(label)
    .on_press(on_press)
    .child(text(label).text_size(text_caption()).text_color(move || {
      color(match (enabled, danger) {
        (false, _) => zhimaterm_ui::theme::tokens().fg_muted,
        (true, false) => zhimaterm_ui::theme::tokens().fg_secondary,
        (true, true) => zhimaterm_ui::theme::tokens().danger_text,
      })
    }))
    .into_element()
}

#[cfg(windows)]
fn wsl_vdivider() -> AnyElement {
  v_divider().into_element()
}

#[cfg(windows)]
fn wsl_hdivider() -> AnyElement {
  h_divider().into_element()
}

/// 待确认操作的页脚参数：文案、确认按钮文字、是否危险档。
#[cfg(windows)]
fn wsl_confirm_copy(confirm: &WslConfirm) -> (String, &'static str, bool) {
  match confirm {
    WslConfirm::Delete(name) => (
      format!("删除 {name} 后，它的全部数据、设置与软件将永久丢失，且不可恢复。"),
      "删除",
      true,
    ),
    WslConfirm::ForceShutdown => (
      "即使有操作在执行也终止 WSL2 虚拟机，正在写入的数据可能丢失。".to_owned(),
      "强制关闭",
      true,
    ),
    WslConfirm::Move { name, location } => (
      format!("把 {name} 的磁盘移动到 {location}，Distribution 需处于停止状态；耗时取决于数据量与目标盘速度。"),
      "移动",
      false,
    ),
  }
}

/// 页脚状态文案的配色档：进行中 / 结果提示 / 失败与危险警示。
#[cfg(windows)]
enum WslStatusTone {
  Busy,
  Notice,
  Danger,
}

/// 页脚左侧状态槽：有内容时占满按钮左侧余量（长文案换行不挤压按钮），
/// 空闲时留空弹簧；两种形态下按钮都贴右缘，状态出现/消失不引起跳动。
#[cfg(windows)]
fn wsl_footer_status(status: Option<(String, WslStatusTone)>) -> AnyElement {
  let Some((value, tone)) = status else {
    return view().flex_1().into_element();
  };
  view()
    .flex_1()
    .min_w(px(0.0))
    .child(text(value).text_size(text_meta()).text_color(move || {
      color(match tone {
        WslStatusTone::Busy => zhimaterm_ui::theme::tokens().fg_secondary,
        WslStatusTone::Notice => zhimaterm_ui::theme::tokens().warn,
        WslStatusTone::Danger => zhimaterm_ui::theme::tokens().danger_text,
      })
    }))
    .into_element()
}

/// 页脚待确认按钮组：取消放回原状态，确认执行对应操作。父级 dynamic 已
/// 订阅 pending_confirm，这里读未跟踪值即可与文案同帧更新。
#[cfg(windows)]
fn wsl_confirm_actions(pending_confirm: Signal<Option<WslConfirm>>, confirm_pending: Rc<dyn Fn()>) -> AnyElement {
  let (_, label, danger) = pending_confirm
    .get_untracked()
    .as_ref()
    .map(wsl_confirm_copy)
    .unwrap_or_default();
  view()
    .flex_row()
    .items_center()
    .gap_2()
    .child(secondary_button("取消", move || pending_confirm.set(None)))
    .child(wsl_action_button(
      label,
      if danger {
        WslButtonKind::Danger
      } else {
        WslButtonKind::Primary
      },
      true,
      move || confirm_pending(),
    ))
    .into_element()
}

/// `wsl --version` 前两行拆开：WSL 版本一行、内核版本一行（GPUI 基线的
/// 两行形态，ADR-073 修订）；内核行缺失时只给 WSL 版本。
#[cfg(windows)]
fn wsl_version_summary(output: &str) -> Option<(String, Option<String>)> {
  let lines: Vec<&str> = output
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty())
    .take(2)
    .collect();
  let first: String = (*lines.first()?).to_owned();
  let kernel = lines.get(1).map(|line| (*line).to_owned());
  Some((first, kernel))
}

#[cfg(all(test, windows))]
mod tests {
  use super::{WslConfBool, wsl_version_summary};
  use zhimaterm_local::wsl::WslConfSettings;

  #[test]
  fn wsl_version_summary_splits_the_first_two_lines() {
    let output = "WSL 版本： 2.7.14.0\r\n内核版本： 6.18.33.2-2\r\nWindows 版本： 10.0.1\r\n";
    assert_eq!(
      wsl_version_summary(output),
      Some((
        "WSL 版本： 2.7.14.0".to_owned(),
        Some("内核版本： 6.18.33.2-2".to_owned())
      ))
    );
  }

  #[test]
  fn wsl_version_summary_falls_back_to_what_exists() {
    assert_eq!(
      wsl_version_summary("2.7.14.0\n"),
      Some(("2.7.14.0".to_owned(), None)),
      "内核行缺失时只给 WSL 版本"
    );
    assert_eq!(wsl_version_summary(" \r\n"), None);
  }

  /// 未设置的键按官方默认值展示（systemd 默认关，其余默认开），且不算已设置。
  #[test]
  fn conf_bool_display_uses_official_defaults() {
    let conf = WslConfSettings::default();
    assert!(!WslConfBool::BootSystemd.display(&conf));
    assert!(WslConfBool::InteropEnabled.display(&conf));
    assert!(WslConfBool::AutomountLdconfig.display(&conf));
    assert!(!WslConfBool::GpuEnabled.is_set(&conf));
  }

  /// 点击未设置的开关 = 写入与默认值相反的显式值；再点翻转回去。
  #[test]
  fn conf_bool_toggle_writes_explicit_opposite() {
    let mut conf = WslConfSettings::default();
    WslConfBool::BootSystemd.toggle(&mut conf);
    assert_eq!(conf.boot_systemd, Some(true));
    assert!(WslConfBool::BootSystemd.is_set(&conf));
    WslConfBool::InteropEnabled.toggle(&mut conf);
    assert_eq!(conf.interop_enabled, Some(false));
    WslConfBool::InteropEnabled.toggle(&mut conf);
    assert_eq!(conf.interop_enabled, Some(true));
  }
}
