//! 会话留痕域（ADR-044）：任务/操作历史的数据模型。
//!
//! `history` 是 SFTP 已结束操作的数据模型；操作记录视图归界面层
//! （`crates/app`，ADR-072），记录门面本身已由 ADR-066 删除，SFTP 任务的
//! 进度/终态由写入方折算成本域的投影类型
//! （`history::TaskProgress`/`TaskOutcome`），本域因此不依赖会话域。
//! 只依赖 `zhimaterm-base`（ADR-007 修订十四起由 Cargo 依赖图强制）。

pub mod history;
