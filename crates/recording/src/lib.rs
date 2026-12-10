//! 会话留痕域（ADR-044）：任务/操作的数据模型。
//!
//! `history` 是 SFTP 已结束操作的数据模型（[`SessionHistory`] 实体与留痕
//! 投影类型）；模态视图在 `views::history`（ADR-007 修订十四：视图随外壳，
//! 本 crate 零 UI 框架依赖）。操作记录实体归视图层所有（ADR-044 追加
//! 2026-11-13 再修订；记录门面本身已由 ADR-066 删除），SFTP 任务的进度/
//! 终态由写入方折算成本域的投影类型（`history::TaskProgress`/`TaskOutcome`），
//! 本域因此不依赖会话域；模型是纯数据，不依赖任何内部 crate 与 UI 框架。

pub mod history;
