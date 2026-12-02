# ADR-066：退役 SSH 会话输出日志（「记录」）

状态：已接受（2026-12-03）

## 背景

SSH 格底栏的「记录」入口承载会话输出日志（ADR-017）：把终端渲染后的行文本
写入应用配置目录 `logs/` 下的文件，运行时开关、暂停/恢复与写失败告警全部由
记录门面（ADR-045）装配。用户决定废弃该功能并完整删除，不保留隐藏开关、
兼容层或旧文件读取路径。

与它相邻的两个「记录」不是同一功能，保留不动：

- 底栏「历史」：SFTP 已结束操作的记录（ADR-044）。
- 设置「会话记录 / 关闭后恢复会话内容」：本地格回滚持久化（ADR-039）。

## 决策

### 1. 整条写入链删除

- UI：底栏「记录」chip、记录模态（`LoggingModal`）、视图侧
  `LoggingTarget` 适配全部删除。
- 门面：`recorder` 模块整体删除（`PaneId`、注册表、线程绑定、开关、
  查询与 flush 入口）。
- 文件机制：`output_log` 模块整体删除（`SessionLog`、文件名分配、首尾
  标记、缓冲落盘与失败停写）。
- 会话协议：`SessionConfig::pane`、`ControlEvent::LoggingStopped`、
  `SessionSignal::LoggingToggled` 与视图状态 `log_warning` 删除；worker
  不再在每轮排空输出后做转录采样，`spawn` 不再绑定/收尾日志。
- 侧栏：`⚠ 日志` 告警与 `render_sidebar_row` 的 `log_warning` 参数删除。

### 2. 转录只保留回滚路径

`terminal::transcript` 里仅服务日志的 `transcript_lines`、`screen_transcript`
与 `plain_line` 删除；`TerminalModel::history_size` 的唯一调用方是日志转录，
也一并删除。带样式的 `tail_transcript_styled`、`logical_lines` 与
`Stored*` 格式编解码是本地回滚（ADR-039/040）的实现，原样保留。

### 3. 依赖与域边界

`session` 不再依赖 `zhimaterm-recording`；该 crate 只保留操作记录的
数据模型与模态，仍由 app 消费。记录门面的格标识 `recorder::PaneId` 随之
消失，`SessionConfig` 不含任何 UI/留痕类型。

### 4. 用户数据不主动清理

已经写出的 `logs/` 文件属于用户数据，删除功能不删除文件，也不在启动时
扫描该目录。此后不再新增文件；需要清理时由用户自行处理。

### 5. 文档与测试

- ADR-017、ADR-045 标记为已废止（见本文）；ADR-044 的记录模态部分、
  ADR-007 的模块依赖与 ADR-039 的日志相关引用加修订说明。
- 需求规格、功能行为、开发指南、术语表与根 README 同步删除该功能。
- 删除日志专用测试；回滚与恢复测试里借 `screen_transcript` 断言“视口为空”
  的几处改用 `snapshot().rendered_text()`（快照按当前回看位置取视口，需要时
  先回到底部），断言意图不变。

## 后果

- 少一条常驻的文件写入旁路，worker 输出排空循环不再执行任何日志相关逻辑。
- `session` 的依赖面收窄，`terminal` 的转录模块只剩回滚一个消费方。
- 不再有 `logs/` 新文件与 `LoggingStopped` 事件；SSH 底栏只剩 SFTP、历史与
  转发入口。
- 既有日志文件仍可被外部工具直接阅读；应用不再提供打开入口。
