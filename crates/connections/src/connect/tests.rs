//! connect 的单元测试与夹具（表单错误模型、目标解析、保存计划折算、弹窗键路由）。

use std::rc::Rc;

use gpui::{AppContext as _, Keystroke};

use super::auth::SavePlan;
use super::forward::ForwardEdit;
use super::parse::{Destination, MergeOutcome, merge_field, parse_target, split_destination};
use super::{
  ConnectEditModal, ConnectForm, ConnectModal, ConnectPreset, ConnectTab, ConnectToggle, EditActions, Field, FormError,
  ModalActions, target_of_saved,
};

/// 错误模型（ADR-048 修订）：单字段错误挂在输入框上（标签右侧渲染），
/// 编辑即重跑该字段校验、错误随值消长；认证信息的组合结论与全局失败进底栏，
/// 认证相关字段一动就撤（过时即弃）；钥匙串失败贴在「记住密码」勾选行下；
/// 转发草稿的错误画在各自盒子里。所有分区常显，错误落位不依赖展开动作。
///
/// 观察者是效果队列，在最外层 update 结束时冲洗：编辑的「重算」要等那一刻
/// 才跑，所以每个阶段各占一个顶层 `form.update` 周期，不能包进同一个
/// `cx.update` 里。
#[gpui::test]
fn field_errors_live_on_inputs_and_revalidate_on_edit(cx: &mut gpui::TestAppContext) {
  let form = cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    cx.new(|cx| ConnectForm::new(font, cx))
  });
  {
    // 空表单提交：主机错贴在主机输入框上，别处没有
    form.update(cx, |form, cx| {
      let error = form.saved_entry(cx).unwrap_err();
      assert_eq!(error.field, Some(Field::Host));
      form.fail(error, cx);
      assert_eq!(form.host.read(cx).error(), Some("请填写主机"));
      assert_eq!(form.user.read(cx).error(), None);
      assert_eq!(form.error, None, "字段错误不进底栏");
    });

    // 编辑即重算：主机一改错误就消失
    form.update(cx, |form, cx| {
      form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
    });
    form.update(cx, |form, cx| {
      assert_eq!(form.host.read(cx).error(), None, "编辑后错误重算为无");
    });

    // 端口填坏值当场报、改对当场消
    form.update(cx, |form, cx| {
      form.port.update(cx, |input, cx| input.set_text("abc", cx));
    });
    form.update(cx, |form, cx| {
      assert_eq!(form.port.read(cx).error(), Some("端口不是 1-65535 的数字：abc"));
      assert_eq!(form.saved_entry(cx).unwrap_err().field, Some(Field::Port));
    });
    form.update(cx, |form, cx| {
      form.port.update(cx, |input, cx| input.set_text("22", cx));
    });
    form.update(cx, |form, cx| {
      assert_eq!(form.port.read(cx).error(), None);
      assert_eq!(form.saved_entry(cx).unwrap_err().field, Some(Field::User));
    });
    form.update(cx, |form, cx| {
      form.user.update(cx, |input, cx| input.set_text("root", cx));
    });

    // 认证信息的组合结论：进底栏（不属于单个输入框）；相关字段（私钥
    // 路径）一动就撤——改了值旧结论即过时。结论的表单侧生产者已随
    // 「保存不拦无认证」移除（ADR-048 修订；列表直连的素材判定仍是
    // 生产者），这里用合成错误守住落位与过时即撤的机制
    form.update(cx, |form, cx| {
      form.toggle(ConnectToggle::UseAgent, cx);
      form.fail(FormError::at(Field::Auth, "这条连接需要密码"), cx);
      assert_eq!(form.error.as_deref(), Some("这条连接需要密码"));
      assert_eq!(form.host.read(cx).error(), None, "底栏错误不冒充字段错误");
    });
    form.update(cx, |form, cx| {
      form.key_path.update(cx, |input, cx| input.set_text("~/.ssh/key", cx));
    });
    form.update(cx, |form, cx| {
      assert_eq!(form.error, None, "认证相关字段编辑后组合结论撤掉");
      form.toggle(ConnectToggle::UseAgent, cx);
    });

    // 跳板开着但目标空：错误落跳板目标框
    form.update(cx, |form, cx| {
      form.toggle(ConnectToggle::JumpEnabled, cx);
      let error = form.saved_entry(cx).unwrap_err();
      assert_eq!(error.field, Some(Field::JumpTarget));
      form.fail(error, cx);
      assert_eq!(form.jump.target.read(cx).error(), Some("请填写主机"));
    });
    form.update(cx, |form, cx| {
      form.jump.target.update(cx, |input, cx| input.set_text("bastion", cx));
    });
    form.update(cx, |form, cx| {
      assert_eq!(form.jump.target.read(cx).error(), None);
      assert_eq!(form.saved_entry(cx).unwrap_err().field, Some(Field::JumpUser));
      form.jump.user.update(cx, |input, cx| input.set_text("ops", cx));
      form.toggle(ConnectToggle::JumpEnabled, cx);
    });

    // 转发草稿：没动笔不预报错；提交报在草稿上；编辑即重算
    form.update(cx, |form, cx| {
      form.edit_forward(ForwardEdit::Add, cx);
      assert_eq!(form.forwards[0].error, None, "没动笔的新草稿不预报错");
      let error = form.saved_entry(cx).unwrap_err();
      assert_eq!(error.field, Some(Field::Forward(0)));
      form.fail(error, cx);
      assert!(form.forwards[0].error.is_some());
    });
    form.update(cx, |form, cx| {
      form.forwards[0]
        .listen_port
        .update(cx, |input, cx| input.set_text("8080", cx));
    });
    form.update(cx, |form, _cx| {
      assert!(form.forwards[0].error.is_some(), "还缺目标，错误仍在");
    });
    form.update(cx, |form, cx| {
      form.forwards[0]
        .target_host
        .update(cx, |input, cx| input.set_text("db", cx));
      form.forwards[0]
        .target_port
        .update(cx, |input, cx| input.set_text("5432", cx));
    });
    form.update(cx, |form, _cx| {
      assert_eq!(form.forwards[0].error, None);
    });

    // 与字段无关的失败：只进底栏，不碰任何字段
    form.update(cx, |form, cx| {
      form.fail(FormError::global("保存失败：磁盘只读"), cx);
      assert_eq!(form.error.as_deref(), Some("保存失败：磁盘只读"));
      assert_eq!(form.forwards[0].error, None);
    });

    // 回到新建态清掉错误
    form.update(cx, |form, cx| {
      form.reset_new(cx);
      assert_eq!(form.error, None);
    });
  }
}

/// 载入条目时观察者收到的程序化通知不算编辑：进入编辑视图后 `fail` 写下的
/// 结论不能被 `load_saved` 的清空/掩码刷新当场撤掉（2026-11-10 手工验收回归）。
#[gpui::test]
fn loaded_entry_keeps_errors_written_after_load(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedConnection, SavedCredentials, SavedJump};

  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  let saved = SavedConnection {
    id: crate::connections::new_id(),
    name: None,
    note: None,
    host: "a.example.com".into(),
    port: 2222,
    user: "root".into(),
    credentials: SavedCredentials {
      use_agent: true,
      key_path: None,
    },
    forward_agent: false,
    forwards: Vec::new(),
    remember_password: false,
    jump: Some(SavedJump {
      host: "bastion.example.com".into(),
      port: 22,
      user: "ops".into(),
      credentials: SavedCredentials {
        use_agent: false,
        key_path: None,
      },
    }),
    behavior: crate::connections::SavedBehavior::default(),
  };

  // 列表直连退编辑：先载入、后由外壳写错误；下一个观察周期结论仍在
  cx.update(|cx| {
    form.update(cx, |form, cx| {
      form.load_saved(&saved, cx);
      form.fail(FormError::at(Field::Auth, "这条连接需要密码"), cx);
    });
  });
  form.update(cx, |form, _| {
    assert_eq!(
      form.error.as_deref(),
      Some("这条连接需要密码"),
      "载入的程序化清空/掩码刷新不是编辑，底栏结论不能撤"
    );
  });

  // 用户真改了认证输入，旧结论才过时
  form.update(cx, |form, cx| {
    form.password.update(cx, |input, cx| input.set_text("secret", cx));
  });
  form.update(cx, |form, _| {
    assert_eq!(form.error, None, "用户改密码后组合结论撤掉");
  });
}

/// 跳板字段的提交错误不被自身的通知清掉（错误状态变化不是编辑）；用户改值才
/// 重算，且跳板目标的 `user@` 禁令与提交共用同一规则——改端口不丢禁令。
#[gpui::test]
fn jump_field_errors_survive_their_own_notifications(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));

  form.update(cx, |form, cx| {
    form.toggle(ConnectToggle::JumpEnabled, cx);
    form.fail(
      FormError::at(
        Field::JumpPassword,
        "跳板机只有密码认证：填好跳板密码后用「保存并连接」",
      ),
      cx,
    );
  });
  form.update(cx, |form, cx| {
    assert!(
      form.jump.password.read(cx).error().is_some(),
      "错误状态自身的通知不能把刚写入的结论清掉"
    );
    form.jump.password.update(cx, |input, cx| input.set_text("secret", cx));
  });
  form.update(cx, |form, cx| {
    assert_eq!(
      form.jump.password.read(cx).error(),
      None,
      "用户改跳板密码后错误才算过时"
    );
    form.jump.user.update(cx, |input, cx| input.set_text("ops", cx));
  });

  // 主目标先补齐，校验才会走到跳板段
  form.update(cx, |form, cx| {
    form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
    form.user.update(cx, |input, cx| input.set_text("root", cx));
    form
      .jump
      .target
      .update(cx, |input, cx| input.set_text("root@bastion:2222", cx));
    let error = form.saved_entry(cx).unwrap_err();
    assert_eq!(error.field, Some(Field::JumpTarget));
    form.fail(error, cx);
  });
  form.update(cx, |form, cx| {
    let message = form.jump.target.read(cx).error().unwrap_or_default();
    assert!(message.contains("跳板用户"), "{message}");
    // 仍带用户名的另一端口：错误按同一规则重算，不能消失
    form
      .jump
      .target
      .update(cx, |input, cx| input.set_text("root@bastion:2223", cx));
  });
  form.update(cx, |form, cx| {
    let message = form.jump.target.read(cx).error().unwrap_or_default();
    assert!(message.contains("跳板用户"), "仍带用户名时错误不能丢：{message}");
    form
      .jump
      .target
      .update(cx, |input, cx| input.set_text("bastion:2223", cx));
  });
  form.update(cx, |form, cx| {
    assert_eq!(form.jump.target.read(cx).error(), None);
  });
}

/// 回到新建态是程序化清空，不是用户编辑：空表单不预报必填错误。
#[gpui::test]
fn reset_new_does_not_pre_report_required_fields(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
    form.user.update(cx, |input, cx| input.set_text("root", cx));
    form.reset_new(cx);
  });
  form.update(cx, |form, cx| {
    assert_eq!(form.host.read(cx).error(), None, "空表单不预报必填错误");
    assert_eq!(form.user.read(cx).error(), None);
  });
  // 用户自己输入坏值仍即时校验
  form.update(cx, |form, cx| {
    form.port.update(cx, |input, cx| input.set_text("abc", cx));
  });
  form.update(cx, |form, cx| {
    assert!(form.port.read(cx).error().is_some());
  });
}

/// 列表上直接连（ADR-048）：已保存的条目不经表单装配成会话目标。素材不够
/// 时报错而不是装出一个连不上的目标——仅密码的条目要交进密码，跳板只有
/// 密码认证时没有输入口，直接报错让人去编辑视图。
#[test]
fn target_of_saved_requires_enough_credentials() {
  use crate::connections::{SavedConnection, SavedCredentials, SavedForward, SavedJump};
  use zhimaterm_session::ForwardFlow;

  let mut saved = SavedConnection {
    id: crate::connections::new_id(),
    name: Some("生产机".into()),
    note: None,
    host: "a.example.com".into(),
    port: 2222,
    user: "root".into(),
    credentials: SavedCredentials {
      use_agent: false,
      key_path: None,
    },
    forward_agent: true,
    forwards: vec![SavedForward::Socks {
      bind_addr: "127.0.0.1".into(),
      bind_port: 1080,
    }],
    remember_password: false,
    jump: None,
    behavior: crate::connections::SavedBehavior::default(),
  };
  assert_eq!(
    target_of_saved(&saved, None).unwrap_err().field,
    Some(Field::Auth),
    "仅密码没给密码要报错，属认证信息的组合结论，进底栏"
  );
  assert_eq!(
    target_of_saved(&saved, Some(String::new())).unwrap_err().field,
    Some(Field::Auth),
    "空密码等于没给"
  );
  let target = target_of_saved(&saved, Some("secret".into())).unwrap();
  assert_eq!(target.auth.password.as_deref(), Some("secret"));
  assert!(target.forward_agent);
  assert_eq!(target.forwards.len(), 1);
  assert!(matches!(
    target.forwards[0].flow,
    ForwardFlow::Socks { bind_port: 1080, .. }
  ));
  assert!(target.jump.is_none());

  // agent 开着就不缺素材；私钥路径的 ~ 展开与表单同一规则
  saved.credentials = SavedCredentials {
    use_agent: true,
    key_path: Some("~/.ssh/id_ed25519".into()),
  };
  let target = target_of_saved(&saved, None).unwrap();
  assert!(target.auth.use_agent);
  assert!(target.auth.key_path.ends_with(".ssh/id_ed25519"));
  assert!(!target.auth.key_path.starts_with("~"));

  // 跳板只有密码认证：列表直连不再本地拦截（ADR-073），空口令留到会话内询问
  saved.jump = Some(SavedJump {
    host: "bastion.example.com".into(),
    port: 22,
    user: "ops".into(),
    credentials: SavedCredentials {
      use_agent: false,
      key_path: None,
    },
  });
  let target = target_of_saved(&saved, None).unwrap();
  let jump = target.jump.expect("跳板配置随目标带出");
  assert!(jump.auth.is_empty(), "跳板密码不落盘，等连接期询问");
  assert_eq!(jump.host, "bastion.example.com");
  saved.jump.as_mut().unwrap().credentials.use_agent = true;
  let target = target_of_saved(&saved, None).unwrap();
  assert_eq!(target.jump.unwrap().host, "bastion.example.com");
}

/// 跳板目标框的契约是「主机[:端口]」（ADR-020）：保存时拆开端口而不是把整串
/// 当主机名（此前 `bastion:2222` 会存成主机 `bastion:2222`、端口 22，而载入又
/// 拼回 `host:port`，往返不一致）。端口缺省 22、IPv6 方括号同主表单；连接路径
/// 走同一份解析；`user@` 不静默并入，指到「跳板用户」；空目标/空用户各落各家。
#[gpui::test]
fn jump_target_splits_host_and_port(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedConnection, SavedCredentials, SavedJump};
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    form.update(cx, |form, cx| {
      form
        .host
        .update(cx, |input, cx| input.set_text("inner.example.com", cx));
      form.user.update(cx, |input, cx| input.set_text("deploy", cx));
      form.toggle(ConnectToggle::JumpEnabled, cx);
      form.jump.user.update(cx, |input, cx| input.set_text("ops", cx));

      form
        .jump
        .target
        .update(cx, |input, cx| input.set_text("bastion.example.com:2222", cx));
      let jump = form.saved_entry(cx).unwrap().jump.unwrap();
      assert_eq!((jump.host.as_str(), jump.port), ("bastion.example.com", 2222));

      form
        .jump
        .target
        .update(cx, |input, cx| input.set_text("bastion.example.com", cx));
      let jump = form.saved_entry(cx).unwrap().jump.unwrap();
      assert_eq!(
        (jump.host.as_str(), jump.port),
        ("bastion.example.com", 22),
        "端口缺省 22"
      );

      form
        .jump
        .target
        .update(cx, |input, cx| input.set_text("[::1]:2200", cx));
      let jump = form.saved_entry(cx).unwrap().jump.unwrap();
      assert_eq!((jump.host.as_str(), jump.port), ("::1", 2200));
      let jump = form.connect_target(cx).unwrap().jump.unwrap();
      assert_eq!((jump.host.as_str(), jump.port), ("::1", 2200), "连接路径同一份解析");

      form
        .jump
        .target
        .update(cx, |input, cx| input.set_text("root@bastion:2222", cx));
      let error = form.saved_entry(cx).unwrap_err();
      assert_eq!(error.field, Some(Field::JumpTarget));
      assert!(error.message.contains("跳板用户"), "{}", error.message);

      form.jump.target.update(cx, |input, cx| input.clear(cx));
      assert_eq!(form.saved_entry(cx).unwrap_err().field, Some(Field::JumpTarget));
      form.jump.target.update(cx, |input, cx| input.set_text("bastion", cx));
      form.jump.user.update(cx, |input, cx| input.clear(cx));
      assert_eq!(form.saved_entry(cx).unwrap_err().field, Some(Field::JumpUser));
    });

    // 载入非 22 端口的跳板：目标框回填 host:port，再保存得到同一条
    let saved = SavedConnection {
      id: crate::connections::new_id(),
      name: None,
      note: None,
      host: "inner.example.com".into(),
      port: 22,
      user: "deploy".into(),
      credentials: SavedCredentials {
        use_agent: true,
        key_path: None,
      },
      forward_agent: false,
      forwards: Vec::new(),
      remember_password: false,
      jump: Some(SavedJump {
        host: "bastion.example.com".into(),
        port: 2222,
        user: "ops".into(),
        credentials: SavedCredentials {
          use_agent: true,
          key_path: None,
        },
      }),
      behavior: crate::connections::SavedBehavior::default(),
    };
    form.update(cx, |form, cx| {
      form.load_saved(&saved, cx);
      assert_eq!(form.jump.target.read(cx).text(), "bastion.example.com:2222");
      assert_eq!(form.saved_entry(cx).unwrap(), saved);
    });
  });
}

/// 粘贴 `[user@]host[:port]` 的拆分：三段各自出来，主机只留主机。
#[test]
fn destination_splits_user_host_and_port() {
  assert_eq!(
    split_destination("deploy@10.0.0.1").unwrap(),
    Destination {
      user: Some("deploy".into()),
      host: "10.0.0.1".into(),
      port: None
    }
  );
  assert_eq!(
    split_destination("deploy@a.example.com:2222").unwrap(),
    Destination {
      user: Some("deploy".into()),
      host: "a.example.com".into(),
      port: Some(2222)
    }
  );
  assert_eq!(
    split_destination("a.example.com:2222").unwrap(),
    Destination {
      user: None,
      host: "a.example.com".into(),
      port: Some(2222)
    }
  );
  // IPv6：方括号写法带端口，裸写整体当主机
  assert_eq!(
    split_destination("root@[::1]:2222").unwrap(),
    Destination {
      user: Some("root".into()),
      host: "::1".into(),
      port: Some(2222)
    }
  );
  assert_eq!(
    split_destination("::1").unwrap(),
    Destination {
      user: None,
      host: "::1".into(),
      port: None
    }
  );
  // 没有可拆的内容：原样
  assert_eq!(
    split_destination(" a.example.com ").unwrap(),
    Destination {
      user: None,
      host: "a.example.com".into(),
      port: None
    }
  );
}

/// 拆不动就报错，不猜也不丢：空用户名、空主机、非法端口。
#[test]
fn destination_reports_unparsable_inputs() {
  assert!(split_destination("").is_err());
  assert!(split_destination("@a.example.com").is_err(), "缺用户名要报错");
  assert!(split_destination("deploy@").is_err(), "缺主机要报错");
  assert!(split_destination("a.example.com:0").is_err(), "端口 0 不合法");
  assert!(split_destination("a.example.com:abc").is_err(), "端口不是数字要报错");
}

/// 并入字段的三态：空则填、同则不动、不同则冲突（冲突由调用方报错）。
#[test]
fn merge_field_fills_keeps_or_conflicts() {
  assert_eq!(merge_field("", "deploy"), MergeOutcome::Fill);
  assert_eq!(merge_field("  ", "deploy"), MergeOutcome::Fill);
  assert_eq!(merge_field("deploy", "deploy"), MergeOutcome::Unchanged);
  assert_eq!(merge_field(" deploy ", "deploy"), MergeOutcome::Unchanged);
  assert_eq!(merge_field("bob", "deploy"), MergeOutcome::Conflict);
}

/// 三个字段各自的取值与校验；主机里的 `@` 是漏展开的信号，要明确报错。
#[test]
fn target_parsing_uses_the_fields_as_is() {
  assert_eq!(
    parse_target("a.example.com", "22", "root").unwrap(),
    ("a.example.com".into(), 22, "root".into())
  );
  assert_eq!(
    parse_target("a.example.com", "", "root").unwrap(),
    ("a.example.com".into(), 22, "root".into()),
    "端口留空按 22"
  );
  assert_eq!(
    parse_target("[::1]", "2222", "root").unwrap(),
    ("[::1]".into(), 2222, "root".into()),
    "带方括号的地址按原样交给解析器"
  );
  assert!(parse_target("deploy@a.example.com", "22", "root").is_err());
  assert!(parse_target("", "22", "root").is_err());
  assert!(parse_target("a.example.com", "0", "root").is_err());
  assert!(parse_target("a.example.com", "22", "").is_err());
}

/// 载入 ↔ 保存往返：引用字段（含名称、转发与跳板草稿的重建）原样回得去；
/// 口令类字段不落盘、不参与。remember_password 刻意保持关闭，
/// 避免测试触碰真实钥匙串。
#[gpui::test]
fn saved_entry_round_trips_through_load_saved(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedConnection, SavedCredentials, SavedForward, SavedJump};
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    let saved = SavedConnection {
      id: crate::connections::new_id(),
      name: Some("生产机".into()),
      note: None,
      host: "a.example.com".into(),
      port: 2222,
      user: "root".into(),
      credentials: SavedCredentials {
        use_agent: false,
        key_path: Some("~/.ssh/key_a".into()),
      },
      forward_agent: true,
      forwards: vec![
        SavedForward::Local {
          bind_addr: "0.0.0.0".into(),
          bind_port: 8080,
          target_host: "web".into(),
          target_port: 80,
        },
        SavedForward::Remote {
          remote_port: 9090,
          target_host: "db".into(),
          target_port: 5432,
        },
      ],
      remember_password: false,
      jump: Some(SavedJump {
        host: "bastion.example.com".into(),
        port: 22,
        user: "jump".into(),
        credentials: SavedCredentials {
          use_agent: true,
          key_path: None,
        },
      }),
      behavior: crate::connections::SavedBehavior::default(),
    };
    form.update(cx, |form, cx| form.load_saved(&saved, cx));
    assert_eq!(form.read(cx).saved_entry(cx).unwrap(), saved);
    assert_eq!(form.read(cx).editing_id(), Some(saved.id.as_str()));
  });
}

/// 有已存凭据的条目不用重输密码即可保存（ADR-018 修订：输入即保存）。
/// 载入不回填、不碰钥匙串；「显示/隐藏」在框里有内容时只切换掩码状态、
/// 不改内容（空框的取回路径会读真实钥匙串，单测不覆盖，见手工验收清单）。
#[gpui::test]
fn remembered_entry_saves_without_retyped_password_and_reveal_only_unmasks(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedConnection, SavedCredentials};
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    // 新建态：认证素材可以为空（ADR-048 修订，连接期问密码）；
    // remember 标记由保存折算派生，表单不再自持开关
    form.update(cx, |form, cx| {
      form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
      form.user.update(cx, |input, cx| input.set_text("root", cx));
      form.toggle(ConnectToggle::UseAgent, cx);
      let entry = form.saved_entry(cx).unwrap();
      assert!(!entry.remember_password, "没输过密码、没有旧凭据 → 无凭据标记");
    });

    let remembered = SavedConnection {
      id: crate::connections::new_id(),
      name: None,
      note: None,
      host: "a.example.com".into(),
      port: 22,
      user: "root".into(),
      credentials: SavedCredentials {
        use_agent: false,
        key_path: None,
      },
      forward_agent: false,
      forwards: Vec::new(),
      remember_password: true,
      jump: None,
      behavior: crate::connections::SavedBehavior::default(),
    };
    form.update(cx, |form, cx| {
      form.load_saved(&remembered, cx);
      assert!(form.password.read(cx).text().is_empty(), "载入不回填密码");
      assert!(
        form.password.read(cx).masked(),
        "载入后是掩码态，空框由星号示意已存有密码"
      );
      assert!(form.has_stored_password());
      assert_eq!(form.saved_entry(cx).unwrap(), remembered);
    });

    // 框内「显示/隐藏」在框里有内容时只切换掩码、不改内容（空框会经来源
    // 读真实钥匙串，单测不覆盖，见手工验收清单）
    form.update(cx, |form, cx| {
      form.password.update(cx, |input, cx| input.set_text("typed", cx));
      assert!(form.password.read(cx).masked());
      form.password.update(cx, |input, cx| input.toggle_reveal(cx));
      assert!(!form.password.read(cx).masked());
      assert_eq!(form.password.read(cx).text(), "typed");
      form.password.update(cx, |input, cx| input.toggle_reveal(cx));
      assert!(form.password.read(cx).masked());
      assert_eq!(form.password.read(cx).text(), "typed");
    });
  });
}

/// 名称是可选字段（ADR-048）：trim 后为空即「不起名」，不把空白固化成名字；
/// 新建态与载入没起名的条目都给 None。
#[gpui::test]
fn blank_name_normalizes_to_none(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedConnection, SavedCredentials};
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    form.update(cx, |form, cx| {
      form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
      form.user.update(cx, |input, cx| input.set_text("root", cx));
      assert_eq!(form.connection_name(cx), None, "新建态没有名字");
      assert_eq!(form.saved_entry(cx).unwrap().name, None);

      form.name.update(cx, |input, cx| input.set_text("   ", cx));
      assert_eq!(form.connection_name(cx), None, "一串空格不是名字");

      form.name.update(cx, |input, cx| input.set_text("  生产机 ", cx));
      assert_eq!(form.connection_name(cx).as_deref(), Some("生产机"));
      assert_eq!(form.saved_entry(cx).unwrap().name.as_deref(), Some("生产机"));

      // 载入没起名的条目：名称框清空而不是残留上一条的名字
      let unnamed = SavedConnection {
        id: crate::connections::new_id(),
        name: None,
        note: None,
        host: "b.example.com".into(),
        port: 22,
        user: "root".into(),
        credentials: SavedCredentials {
          use_agent: true,
          key_path: None,
        },
        forward_agent: false,
        forwards: Vec::new(),
        remember_password: false,
        jump: None,
        behavior: crate::connections::SavedBehavior::default(),
      };
      form.load_saved(&unnamed, cx);
      assert_eq!(form.connection_name(cx), None);
      form.reset_new(cx);
      assert_eq!(form.editing_id(), None);
      assert_eq!(form.connection_name(cx), None);
    });
  });
}

/// 分页焦点环（ADR-073）：打开/载入恒落目标页，环里只有 tab bar + 当前页
/// 控件；切到认证/跳板/转发/高级才带上各自字段——Tab 不再一次穿过全部页。
#[gpui::test]
fn tabs_narrow_the_focus_ring_to_the_current_page(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedConnection, SavedCredentials, SavedForward, SavedJump};

  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");

    // 新建态：tab bar + 目标页 5 个框（名称/主机/端口/用户/备注）
    let form = cx.new(|cx| ConnectForm::new(font.clone(), cx));
    assert_eq!(form.read(cx).tab(), ConnectTab::Target);
    assert_eq!(form.read(cx).focus_ring(cx).len(), 6);

    // 载入有货的连接：仍在目标页；切到跳板/转发才带出对应输入框
    let loaded = cx.new(|cx| ConnectForm::new(font.clone(), cx));
    let full = SavedConnection {
      id: crate::connections::new_id(),
      name: None,
      note: Some("生产".into()),
      host: "a.example.com".into(),
      port: 22,
      user: "root".into(),
      credentials: SavedCredentials {
        use_agent: false,
        key_path: Some("~/.ssh/id_ed25519".into()),
      },
      forward_agent: true,
      forwards: vec![SavedForward::Remote {
        remote_port: 9090,
        target_host: "db".into(),
        target_port: 5432,
      }],
      remember_password: false,
      jump: Some(SavedJump {
        host: "bastion.example.com".into(),
        port: 22,
        user: "jump".into(),
        credentials: SavedCredentials {
          use_agent: true,
          key_path: None,
        },
      }),
      behavior: crate::connections::SavedBehavior::default(),
    };
    loaded.update(cx, |form, cx| {
      form.load_saved(&full, cx);
      assert!(form.forward_agent, "agent 转发随条目载入");
      assert_eq!(form.tab(), ConnectTab::Target);
      assert_eq!(form.focus_ring(cx).len(), 7, "编辑态额外带标题菜单");

      form.select_tab(ConnectTab::Auth, cx);
      // tab + agent/转发开关 + 私钥/选择/口令/密码 + 标题菜单
      assert_eq!(form.focus_ring(cx).len(), 8);

      form.select_tab(ConnectTab::Jump, cx);
      // tab + 跳板开关 + 目标/用户 + 跳板 agent + 三个口令/私钥框 + 标题菜单
      assert_eq!(form.focus_ring(cx).len(), 9);

      form.select_tab(ConnectTab::Forward, cx);
      // tab + 一条规则三框 + 添加按钮 + 标题菜单
      assert_eq!(form.focus_ring(cx).len(), 6);

      form.select_tab(ConnectTab::Advanced, cx);
      // tab + 三个档位组 + TERM + 压缩 + 标题菜单
      assert_eq!(form.focus_ring(cx).len(), 7);
    });

    // 回到新建态 / 重新载入都落目标页
    loaded.update(cx, |form, cx| {
      form.reset_new(cx);
      assert_eq!(form.tab(), ConnectTab::Target);
    });
  });
}

/// 粘贴串展开：空字段三段拆开、主机只留主机；已有不同的值时报错且表单
/// 保持原样（不静默取舍）；纯主机不动。
#[gpui::test]
fn expand_host_fills_empty_fields_and_conflicts_report(cx: &mut gpui::TestAppContext) {
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    form.update(cx, |form, cx| {
      form
        .host
        .update(cx, |input, cx| input.set_text("deploy@a.example.com:2222", cx));
      form.expand_host(cx).unwrap();
      assert_eq!(form.host.read(cx).text(), "a.example.com");
      assert_eq!(form.user.read(cx).text(), "deploy");
      assert_eq!(form.port.read(cx).text(), "2222");
    });
    form.update(cx, |form, cx| {
      form
        .host
        .update(cx, |input, cx| input.set_text("bob@a.example.com", cx));
      let error = form.expand_host(cx).unwrap_err();
      assert_eq!(error.field, Some(Field::User), "冲突落在被占的那个字段上");
      assert!(
        error.message.contains("二选一"),
        "冲突要给人能看懂的选择提示：{}",
        error.message
      );
      assert_eq!(form.user.read(cx).text(), "deploy", "冲突时字段保持原样");
      assert_eq!(form.host.read(cx).text(), "bob@a.example.com");
    });
    form.update(cx, |form, cx| {
      form
        .host
        .update(cx, |input, cx| input.set_text("plain.example.com", cx));
      form.expand_host(cx).unwrap();
      assert_eq!(
        form.host.read(cx).text(),
        "plain.example.com",
        "纯主机不动，否则每次失焦都会重写输入框"
      );
    });
  });
}
/// 键裁决按模态各归各家（ADR-048 修订——编辑从第二视图改为独立浮层条目）：
/// 列表模态回车不认、Esc 关弹窗、焦点环为空；编辑模态回车保存、Esc 退层，
/// 都是 Action；焦点环沿表单走。
#[gpui::test]
fn keys_route_by_modal(cx: &mut gpui::TestAppContext) {
  use gpui::{App, Window};
  use zhimaterm_ui::WindowAction;
  use zhimaterm_ui::overlay::{KeyHandling, ModalView};

  let noop: WindowAction = Rc::new(|_: &mut Window, _: &mut App| {});
  let list_actions = ModalActions {
    connect_saved: Rc::new(|_: usize, _: &mut Window, _: &mut App| {}),
    edit_saved: Rc::new(|_: usize, _: &mut Window, _: &mut App| {}),
    new_entry: noop.clone(),
    close: noop.clone(),
  };
  let edit_actions = EditActions {
    save: noop.clone(),
    back: noop.clone(),
    pick_key_file: noop.clone(),
    forget: noop,
  };
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    let form = cx.new(|cx| ConnectForm::new(font, cx));
    // 键裁决不读已保存连接,给个空源即可
    let saved = cx.new(|_| crate::connections::SavedSources::empty_for_test());
    let list = ConnectModal {
      actions: list_actions,
      saved,
    };

    let enter = Keystroke {
      key: "enter".into(),
      key_char: Some("enter".into()),
      modifiers: Default::default(),
    };
    let escape = Keystroke {
      key: "escape".into(),
      key_char: Some("escape".into()),
      modifiers: Default::default(),
    };
    // 列表模态：没有主按钮，回车不认；Esc 关弹窗；没有输入框，焦点环为空
    assert!(matches!(list.key_action(&enter, cx), KeyHandling::None));
    assert!(matches!(list.key_action(&escape, cx), KeyHandling::Close));
    assert!(list.focus_ring(cx).is_empty());

    // 编辑模态：回车保存、Esc 退层（关编辑模态回列表），都是 Action；焦点环沿表单走
    let edit = ConnectEditModal {
      form,
      actions: edit_actions,
    };
    assert!(matches!(edit.key_action(&enter, cx), KeyHandling::Action(_)));
    assert!(matches!(edit.key_action(&escape, cx), KeyHandling::Action(_)));
    assert!(!edit.focus_ring(cx).is_empty());
    // ⌘回车属于应用快捷键/终端控制字符，不由模态裁决
    let cmd_enter = Keystroke {
      key: "enter".into(),
      key_char: Some("enter".into()),
      modifiers: gpui::Modifiers {
        platform: true,
        ..Default::default()
      },
    };
    assert!(matches!(edit.key_action(&cmd_enter, cx), KeyHandling::None));
  });
}

/// 保存出口分支矩阵的共用夹具：构造表单、填目标、造已保存条目。
/// `save` 的折算只看四件事——勾没勾记住、有没有手输密码、旧条目记没记住、
/// 身份变没变；钥匙串与列表的执行不在这些用例里（run_keychain 走门控，
/// SavedConnections::save 在 connections.rs 落盘测）。
// 顶层测试件不在 #[cfg(test)] 的 mod tests 里，测试专用类型要自带门控
#[cfg(test)]
fn new_save_form(cx: &mut gpui::TestAppContext) -> gpui::Entity<ConnectForm> {
  cx.update(|cx| {
    let font = zhimaterm_ui::font::terminal_font("monospace");
    cx.new(|cx| ConnectForm::new(font, cx))
  })
}

// 同上：夹具只在测试构建里存在
#[cfg(test)]
fn remembered_entry(host: &str, remember: bool) -> crate::connections::SavedConnection {
  crate::connections::SavedConnection {
    id: crate::connections::new_id(),
    name: None,
    note: None,
    host: host.to_owned(),
    port: 22,
    user: "deploy".to_owned(),
    credentials: crate::connections::SavedCredentials {
      use_agent: true,
      key_path: None,
    },
    forward_agent: false,
    forwards: Vec::new(),
    remember_password: remember,
    jump: None,
    behavior: crate::connections::SavedBehavior::default(),
  }
}

#[cfg(test)]
fn fill_target(form: &mut ConnectForm, cx: &mut gpui::App, host: &str) {
  form.host.update(cx, |input, cx| input.set_text(host, cx));
  form.user.update(cx, |input, cx| input.set_text("deploy", cx));
}

#[cfg(test)]
fn typed_password(plan: &SavePlan) -> Option<&str> {
  plan.password.as_deref()
}

#[gpui::test]
fn save_plan_writes_typed_password_for_new_remembered_entry(cx: &mut gpui::TestAppContext) {
  let form = new_save_form(cx);
  form.update(cx, |form, cx| {
    fill_target(form, cx, "web.example.com");
    form.password.update(cx, |input, cx| input.set_text("s3cret", cx));

    let plan = form.save(cx, None).expect("合法表单应折算出保存计划");

    assert_eq!(typed_password(&plan), Some("s3cret"));
    assert!(plan.entry.remember_password, "输入即保存 → 有凭据标记");
    assert_eq!(plan.entry.host, "web.example.com");
    assert!(
      uuid::Uuid::parse_str(&plan.entry.id).is_ok(),
      "新建保存应新发 id：{}",
      plan.entry.id
    );
    assert_eq!(
      form.editing_id.as_deref(),
      Some(plan.entry.id.as_str()),
      "保存后表单转入编辑态，再存原位替换"
    );
  });
}

/// 输入即保存（ADR-018 修订）：没输密码、没有旧凭据 → 计划不写钥匙串，
/// 条目的凭据标记为 false——保存放行，连接时认证自己问密码。
#[gpui::test]
fn save_plan_without_password_or_stored_saves_with_no_credential(cx: &mut gpui::TestAppContext) {
  let form = new_save_form(cx);
  form.update(cx, |form, cx| {
    fill_target(form, cx, "web.example.com");

    let plan = form.save(cx, None).expect("无认证素材也应可保存");

    assert!(plan.password.is_none());
    assert!(!plan.entry.remember_password);
  });
}

/// 编辑已记住的条目、空框保存：不碰钥匙串（沿用已存那份），凭据标记与
/// 条目 id 原样保持——改主机/端口/用户也一样，凭据跟 id 走，没有迁移。
#[gpui::test]
fn save_plan_keeps_stored_credential_when_password_left_empty(cx: &mut gpui::TestAppContext) {
  let form = new_save_form(cx);
  let previous = remembered_entry("web.example.com", true);
  form.update(cx, |form, cx| {
    form.load_saved(&previous, cx);
    form.host.update(cx, |input, cx| input.set_text("new.example.com", cx));

    let plan = form.save(cx, Some(&previous)).expect("空框保存沿用已存凭据");

    assert!(plan.password.is_none(), "空框不写钥匙串");
    assert!(plan.entry.remember_password, "凭据标记随旧条目保持");
    assert_eq!(plan.entry.id, previous.id, "编辑保存沿用条目 id");
    assert_eq!(plan.entry.host, "new.example.com", "身份变更不需要迁移");
  });
}

/// 真实钥匙串的保存计划执行回路（ADR-018 修订）：按 id 写入、原 id 覆盖、
/// 删除。默认不跑——单测不动真实凭据存储；手动：
/// `ZHIMATERM_KEYCHAIN=1 cargo test -- --ignored save_plan`
#[test]
#[ignore = "写真实系统钥匙串，需 ZHIMATERM_KEYCHAIN=1 显式开启"]
fn save_plan_round_trips_through_the_real_keychain() {
  if std::env::var("ZHIMATERM_KEYCHAIN").as_deref() != Ok("1") {
    eprintln!("未设置 ZHIMATERM_KEYCHAIN=1，跳过");
    return;
  }
  let mut entry = remembered_entry("zhimaterm.test", true);
  let _ = crate::keychain::delete(&entry.id);

  SavePlan {
    entry: entry.clone(),
    password: Some("probe-密码".into()),
  }
  .run_keychain()
  .unwrap();
  assert_eq!(
    crate::keychain::load(&entry.id).unwrap().as_deref(),
    Some("probe-密码"),
    "写入后应能按 id 读回"
  );

  // 原地改密码：同 id 覆盖
  entry.remember_password = true;
  SavePlan {
    entry: entry.clone(),
    password: Some("rotated".into()),
  }
  .run_keychain()
  .unwrap();
  assert_eq!(
    crate::keychain::load(&entry.id).unwrap().as_deref(),
    Some("rotated"),
    "同 id 再写应覆盖"
  );

  crate::keychain::delete(&entry.id).unwrap();
  assert_eq!(crate::keychain::load(&entry.id).unwrap(), None);
}

/// 手工验收回报「改密码无效」的边界：编辑已记住条目原地改密码，应产出
/// 手输的新密码（按同 id 覆盖钥匙串）。
#[gpui::test]
fn save_plan_writes_typed_password_when_editing_in_place(cx: &mut gpui::TestAppContext) {
  let form = new_save_form(cx);
  let previous = remembered_entry("web.example.com", true);
  form.update(cx, |form, cx| {
    form.load_saved(&previous, cx);
    form.password.update(cx, |input, cx| input.set_text("rotated", cx));

    let plan = form.save(cx, Some(&previous)).expect("原地改密码应可保存");

    assert_eq!(typed_password(&plan), Some("rotated"), "新密码要写钥匙串");
    assert_eq!(plan.entry.id, previous.id, "同一条目的凭据被覆盖");
  });
}

#[gpui::test]
fn save_plan_fails_validation_before_any_keychain_decision(cx: &mut gpui::TestAppContext) {
  let form = new_save_form(cx);
  form.update(cx, |form, cx| {
    assert!(form.save(cx, None).is_none(), "空主机装配不出条目");
    assert_eq!(form.host.read(cx).error(), Some("请填写主机"));
  });
}

/// 校验失败只把错误落到对应页/字段并打红点，不切页（ADR-073）：
/// 用户正在看哪一页就留在哪一页。
#[gpui::test]
fn fail_marks_the_owning_tab_without_switching(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    assert_eq!(form.tab(), ConnectTab::Target);
    form.fail(FormError::at(Field::JumpPassword, "跳板密码"), cx);
    assert_eq!(form.tab(), ConnectTab::Target, "跳板错误不切页");
    assert!(form.tab_has_error(ConnectTab::Jump, cx), "跳板 tab 红点");

    form.fail(FormError::global("保存失败"), cx);
    assert_eq!(form.tab(), ConnectTab::Target, "全局错误不切页");
    assert!(!form.tab_has_error(ConnectTab::Advanced, cx));

    form.fail(FormError::at(Field::Term, "请填写 TERM"), cx);
    assert_eq!(form.tab(), ConnectTab::Target, "TERM 错误不切页");
    assert!(form.tab_has_error(ConnectTab::Advanced, cx), "高级 tab 红点");

    form.fail(FormError::at(Field::Auth, "认证"), cx);
    assert!(form.tab_has_error(ConnectTab::Auth, cx), "认证 tab 红点");
    assert_eq!(form.error.as_deref(), Some("认证"));
  });
}

/// 行为设置的固定档位（ADR-073）：默认 30 / 5 / 45，选择与左右步进都在
/// 档位表内循环，落进保存条目。
#[gpui::test]
fn presets_pick_and_step_within_bounds(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    assert_eq!(form.preset_value(ConnectPreset::Keepalive), 30);
    assert_eq!(form.preset_value(ConnectPreset::Reconnect), 5);
    assert_eq!(form.preset_value(ConnectPreset::Timeout), 45);

    form.pick_preset(ConnectPreset::Keepalive, 0, cx);
    assert_eq!(form.keepalive_secs, 0, "0 = 关");
    form.move_preset(ConnectPreset::Keepalive, -1, cx);
    assert_eq!(form.keepalive_secs, 120, "从首档向左循环到末档");

    form.pick_preset(ConnectPreset::Reconnect, 4, cx);
    assert_eq!(form.reconnect_attempts, 10);
    form.pick_preset(ConnectPreset::Timeout, 1, cx);
    assert_eq!(form.connect_timeout_secs, 30);

    // 保存计划要求目标完整（空主机装配不出条目）
    form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
    form.user.update(cx, |input, cx| input.set_text("root", cx));
    let saved = form.saved_entry(cx).expect("补齐目标后可保存计划");
    assert_eq!(saved.behavior.keepalive_secs, 120);
    assert_eq!(saved.behavior.reconnect_attempts, 10);
    assert_eq!(saved.behavior.connect_timeout_secs, 30);
  });
}

/// 行为设置与备注随条目载入 / 保存往返（ADR-073）；默认 TERM 不显式写盘。
#[gpui::test]
fn behavior_and_note_round_trip_through_load_saved(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedBehavior, SavedConnection, SavedCredentials};

  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  let mut saved = SavedConnection {
    id: crate::connections::new_id(),
    name: None,
    note: Some("生产".into()),
    host: "a.example.com".into(),
    port: 22,
    user: "root".into(),
    credentials: SavedCredentials {
      use_agent: true,
      key_path: None,
    },
    forward_agent: false,
    forwards: Vec::new(),
    remember_password: false,
    jump: None,
    behavior: SavedBehavior {
      keepalive_secs: 0,
      reconnect_attempts: 0,
      connect_timeout_secs: 120,
      term: Some("screen-256color".into()),
      compression: true,
    },
  };
  form.update(cx, |form, cx| {
    form.load_saved(&saved, cx);
    assert_eq!(form.note_text(cx).as_deref(), Some("生产"));
    assert_eq!(form.keepalive_secs, 0);
    assert_eq!(form.reconnect_attempts, 0);
    assert_eq!(form.connect_timeout_secs, 120);
    assert!(form.compression);
    assert_eq!(form.term.read(cx).text(), "screen-256color");

    let entry = form.saved_entry(cx).expect("载入后可保存");
    assert_eq!(entry.note.as_deref(), Some("生产"));
    assert_eq!(entry.behavior, saved.behavior);
  });

  // 备注留空归一化；默认 TERM 归为 None，旧档与新建同形
  saved.note = None;
  saved.behavior = SavedBehavior::default();
  form.update(cx, |form, cx| {
    form.load_saved(&saved, cx);
    assert_eq!(form.note_text(cx), None);
    let entry = form.saved_entry(cx).expect("默认设置可保存");
    assert_eq!(entry.note, None);
    assert_eq!(entry.behavior.term, None);
  });
}

/// 标题行删除菜单（ADR-073）：开合状态在表单里，入栈/出栈不依赖渲染层。
#[gpui::test]
fn delete_menu_opens_and_closes(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    assert!(!form.delete_menu_open());
    form.toggle_delete_menu(cx);
    assert!(form.delete_menu_open());
    form.close_delete_menu(cx);
    assert!(!form.delete_menu_open());
  });
}

/// 表单出口与列表直连折算同一份 `SavedBehavior`（ADR-073）：同一条目
/// 两条路径产出的 `SshBehavior` 必须相等，避免字段语义两处漂移。
#[gpui::test]
fn form_and_list_paths_share_the_behavior_mapping(cx: &mut gpui::TestAppContext) {
  use crate::connections::{SavedBehavior, SavedConnection, SavedCredentials};

  let saved = SavedConnection {
    id: crate::connections::new_id(),
    name: None,
    note: None,
    host: "a.example.com".into(),
    port: 22,
    user: "root".into(),
    credentials: SavedCredentials {
      use_agent: true,
      key_path: None,
    },
    forward_agent: false,
    forwards: Vec::new(),
    remember_password: false,
    jump: None,
    behavior: SavedBehavior {
      keepalive_secs: 0,
      reconnect_attempts: 10,
      connect_timeout_secs: 15,
      term: Some("screen-256color".into()),
      compression: true,
    },
  };
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    form.load_saved(&saved, cx);
    let from_form = form.connect_target(cx).expect("agent 条目可直接连接");
    let from_list = target_of_saved(&saved, None).expect("agent 条目可直连");
    assert_eq!(from_form.behavior, from_list.behavior);
  });
}

/// TERM 可留空（ADR-073）：空 / 纯空白保存为默认值，不产生字段错误、
/// 不切页；自定义值原样保留。
#[gpui::test]
fn blank_term_saves_as_default_without_errors(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    form.host.update(cx, |input, cx| input.set_text("a.example.com", cx));
    form.user.update(cx, |input, cx| input.set_text("root", cx));
    form.term.update(cx, |input, cx| input.clear(cx));

    let entry = form.saved_entry(cx).expect("空 TERM 可保存");
    assert_eq!(entry.behavior.term, None, "默认 TERM 不显式落盘");
    assert_eq!(form.saved_behavior(cx).to_ssh().term, zhimaterm_session::DEFAULT_TERM);
    assert_eq!(form.tab(), ConnectTab::Target, "保存成功不切页");
    assert!(!form.tab_has_error(ConnectTab::Advanced, cx), "空 TERM 不是错误");
    assert_eq!(form.term.read(cx).error(), None);

    form.term.update(cx, |input, cx| input.set_text("   ", cx));
    assert_eq!(form.saved_behavior(cx).to_ssh().term, zhimaterm_session::DEFAULT_TERM);

    form.term.update(cx, |input, cx| input.set_text("screen-256color", cx));
    assert_eq!(
      form
        .saved_entry(cx)
        .expect("自定义 TERM 可保存")
        .behavior
        .term
        .as_deref(),
      Some("screen-256color")
    );
  });
}

/// 备注 trim 后为空即 None（ADR-073）；有内容时原样保存。
#[gpui::test]
fn note_text_is_trimmed_and_empty_means_none(cx: &mut gpui::TestAppContext) {
  let font = zhimaterm_ui::font::terminal_font("monospace");
  let form = cx.new(|cx| ConnectForm::new(font, cx));
  form.update(cx, |form, cx| {
    form.note.update(cx, |input, cx| input.set_text("  生产  ", cx));
    assert_eq!(form.note_text(cx).as_deref(), Some("生产"));
    form.note.update(cx, |input, cx| input.set_text("   ", cx));
    assert_eq!(form.note_text(cx), None);
  });
}
