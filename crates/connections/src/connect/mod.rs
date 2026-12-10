//! SSH 连接的准备：目标解析与已保存条目 → 会话目标。
//!
//! 表单与模态渲染住在 `crates/app`（ADR-072）；本域只保留纯逻辑与共享的
//! 错误词汇。认证与连接仍由会话域完成，密码只活在内存里。

mod parse;
mod target;

pub use parse::{
  Destination, MergeOutcome, TargetPart, expand_home, merge_field, parse_target, split_destination, split_jump_target,
};
pub use target::{target_of_saved, target_of_saved_allow_prompt};

/// 校验错误落在哪个字段。界面层按它把错误贴到对应控件。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
  Host,
  Port,
  User,
  /// 认证信息段的组合结论：不属于单个输入框
  Auth,
  JumpTarget,
  JumpUser,
  JumpPassword,
}

/// 表单错误：落在某个字段，或全局进底栏。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FormError {
  pub field: Option<Field>,
  pub message: String,
}

impl FormError {
  pub fn at(field: Field, message: impl Into<String>) -> Self {
    Self {
      field: Some(field),
      message: message.into(),
    }
  }

  pub fn global(message: impl Into<String>) -> Self {
    Self {
      field: None,
      message: message.into(),
    }
  }
}
