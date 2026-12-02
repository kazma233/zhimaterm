//! 会话留痕域（ADR-044）：任务/操作的数据模型与操作记录模态。
//!
//! `history` 是 SFTP 已结束操作的数据模型与全屏模态；操作记录实体归视图层
//! 所有（ADR-044 追加 2026-11-13 再修订；记录门面本身已由 ADR-066 删除），SFTP
//! 任务的进度/终态由写入方折算成本域的投影类型
//! （`history::TaskProgress`/`TaskOutcome`），本域因此不依赖会话域。
//! 只依赖 `zhimaterm-base`（ADR-007 修订九起由 Cargo 依赖图强制）。

pub mod history;
