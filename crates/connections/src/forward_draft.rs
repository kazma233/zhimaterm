//! 转发规则草稿（GLOSSARY「转发规则草稿」）：连接表单里的行内规则编辑
//! 草稿——三个窄输入框、监听地址开关、草稿 → `ForwardRule` 的投影与校验
//! 只有这一份（ADR-076 只保留本地转发）。

use gpui::{App, AppContext as _, Entity, Font};

use zhimaterm_session::{ForwardId, ForwardRule};
use zhimaterm_ui::input::TextInput;

/// 端口文本 → u16。错误文案带字段名给用户看。
pub(crate) fn parse_port(text: &str, field: &str) -> Result<u16, String> {
  let text = text.trim();
  let port: u16 = text
    .parse()
    .map_err(|_| format!("{field}不是 1-65535 的数字：{text}"))?;
  if port == 0 {
    return Err(format!("{field} 不能为 0"));
  }
  Ok(port)
}

/// 输入框的建造参数：(占位文案, 预填文本)。
pub(crate) type DraftInput<'a> = (&'a str, &'a str);

/// 一条本地转发规则的编辑草稿：三个窄输入框 + 监听地址开关。
pub(crate) struct ForwardRuleDraft {
  /// 本地监听：是否监听全部网卡（默认只听 127.0.0.1，见 ADR-011）
  pub(crate) all_interfaces: bool,
  pub(crate) listen_port: Entity<TextInput>,
  pub(crate) target_host: Entity<TextInput>,
  pub(crate) target_port: Entity<TextInput>,
  /// 这条规则的校验错误：画在规则盒子里。
  pub(crate) error: Option<String>,
}

impl ForwardRuleDraft {
  pub(crate) fn new(
    font: &Font,
    all_interfaces: bool,
    listen: DraftInput<'_>,
    target_host: DraftInput<'_>,
    target_port: DraftInput<'_>,
    cx: &mut App,
  ) -> Self {
    let make = |label: &'static str, (placeholder, text): DraftInput<'_>, cx: &mut App| {
      cx.new(|cx| {
        let mut input = TextInput::new(cx, placeholder, false, font.clone()).with_accessible_label(label);
        input.set_text(text, cx);
        input
      })
    };
    Self {
      all_interfaces,
      listen_port: make("监听端口", listen, cx),
      target_host: make("目标主机", target_host, cx),
      target_port: make("目标端口", target_port, cx),
      error: None,
    }
  }

  /// 三个输入框都是空的：还没动笔的草稿，不预报错。
  pub(crate) fn pristine(&self, cx: &App) -> bool {
    self.listen_port.read(cx).text().trim().is_empty()
      && self.target_host.read(cx).text().trim().is_empty()
      && self.target_port.read(cx).text().trim().is_empty()
  }

  /// 某个输入框实体是否属于这条草稿（编辑回调按实体 id 找回下标用）。
  pub(crate) fn has_input(&self, id: gpui::EntityId) -> bool {
    self.listen_port.entity_id() == id || self.target_host.entity_id() == id || self.target_port.entity_id() == id
  }

  /// 草稿当前值；输入不完整时返回 Err（原因给用户看）。
  pub(crate) fn rule(&self, id: ForwardId, cx: &App) -> Result<ForwardRule, String> {
    let bind_port = parse_port(self.listen_port.read(cx).text(), "本地端口")?;
    let target_port = parse_port(self.target_port.read(cx).text(), "目标端口")?;
    let target_host = self.target_host.read(cx).text().trim().to_owned();
    if target_host.is_empty() {
      return Err("请填写转发的目标主机".into());
    }
    Ok(ForwardRule {
      id,
      bind_addr: if self.all_interfaces { "0.0.0.0" } else { "127.0.0.1" }.into(),
      bind_port,
      target_host,
      target_port,
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn font() -> Font {
    zhimaterm_ui::font::terminal_font("monospace")
  }

  fn draft(
    cx: &mut gpui::TestAppContext,
    all_interfaces: bool,
    listen: &str,
    host: &str,
    port: &str,
  ) -> ForwardRuleDraft {
    cx.update(|cx| {
      let font = font();
      ForwardRuleDraft::new(
        &font,
        all_interfaces,
        ("端口", listen),
        ("目标主机", host),
        ("端口", port),
        cx,
      )
    })
  }

  #[gpui::test]
  fn parse_port_trims_and_rejects_non_numbers_and_zero(cx: &mut gpui::TestAppContext) {
    let _ = cx;
    assert_eq!(parse_port(" 8080 ", "本地端口"), Ok(4080 * 2 - 80));
    assert_eq!(
      parse_port("abc", "本地端口"),
      Err("本地端口不是 1-65535 的数字：abc".to_owned())
    );
    assert_eq!(parse_port("0", "本地端口"), Err("本地端口 不能为 0".to_owned()));
    assert_eq!(
      parse_port("65536", "目标端口"),
      Err("目标端口不是 1-65535 的数字：65536".to_owned())
    );
  }

  #[gpui::test]
  fn local_draft_projects_into_a_local_rule(cx: &mut gpui::TestAppContext) {
    let draft = draft(cx, false, "8080", "db.internal", "5432");
    cx.update(|cx| {
      let rule = draft.rule(0, cx).expect("完整输入投影成规则");
      assert_eq!(
        rule,
        ForwardRule {
          id: 0,
          bind_addr: "127.0.0.1".into(),
          bind_port: 8080,
          target_host: "db.internal".to_owned(),
          target_port: 5432,
        }
      );
    });
  }

  #[gpui::test]
  fn all_interfaces_widens_the_bind_address(cx: &mut gpui::TestAppContext) {
    let draft = draft(cx, true, "8080", "db.internal", "5432");
    cx.update(|cx| {
      let rule = draft.rule(1, cx).expect("完整输入投影成规则");
      assert_eq!(rule.bind_addr, "0.0.0.0");
      assert_eq!(rule.bind_port, 8080);
    });
  }

  #[gpui::test]
  fn target_errors_cover_port_and_host(cx: &mut gpui::TestAppContext) {
    let bad_port = draft(cx, false, "8080", "db.internal", "abc");
    cx.update(|cx| {
      assert_eq!(bad_port.rule(0, cx), Err("目标端口不是 1-65535 的数字：abc".to_owned()));
    });
    let no_host = draft(cx, false, "8080", "  ", "5432");
    cx.update(|cx| {
      assert_eq!(no_host.rule(0, cx), Err("请填写转发的目标主机".to_owned()));
    });
  }

  #[gpui::test]
  fn pristine_means_untouched(cx: &mut gpui::TestAppContext) {
    let empty = draft(cx, false, "", "", "");
    cx.update(|cx| {
      assert!(empty.pristine(cx));
      assert!(empty.has_input(empty.listen_port.entity_id()));
      assert!(!empty.has_input(gpui::EntityId::from(0u64)));
    });
    let touched = draft(cx, false, "8080", "", "");
    cx.update(|cx| {
      assert!(!touched.pristine(cx));
    });
  }
}
