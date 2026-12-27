# ADR-049：回滚恢复的尺寸信任与不变式守护

状态：已接受（2026-10-30）。修订 ADR-046 的恢复口径：超时兜底尺寸此后只
决定 PTY 出生尺寸，不再承载回滚灌入。

## 背景

ADR-046 把「恢复发生在什么尺寸上」定为显式契约：等首个 Resize 再开工。
但等待有上限（250ms），超时按 fallback 96×30 开工并**照常灌入回滚**。
实测（2026-10-30，恢复后样式错乱）发现前提破灭时动作照做，两条症状：

1. **非活跃 tab 的会话永远等不到首帧 Resize。** Resize 在 paint 阶段的
   canvas 回调里发出（`terminal_view`），而只有活跃 tab 参与布局。工作区
   恢复出的非活跃 tab 会话 100% 走 fallback 灌入；用户切过去的那个 Resize
   （行数+列数同时变）触发 alacritty `grow_lines` 把灌入历史的内容吸回
   视口——分界行与提示符钉在屏幕中部，视口从内容中间开始。
2. **fallback 列宽灌入把满宽背景行折成两段。** 列数修正的 reflow
   （`grow_columns`）沿 WRAPLINE 接回时产生「满宽背景行」与「纯背景残段」
   交错——zcode CLI 命令块的背景被撕成条纹。

模型层实验（96×30 恢复 → resize(120,40)）稳定复现两者：history 从 64 掉
到 38，视口被恢复内容占据，背景行与 72 格残段交错。

根因不是 resize 行为（那是所有终端的标准语义），而是**灌入没有被约束在
「尺寸可信」的前提下执行**：250ms 的超时把「等不到」悄悄当成了「等到了」。

## 决策

1. **尺寸信任是显式信号**：`wait_startup_size` 的产出带 `size_trusted`——
   `Fixed` 与限期内到达的 Resize 为可信；超时兜底不可信。
2. **灌入只发生在可信尺寸上**：可信 → 开工即灌（现状）；不可信 → 内容
   读出在手（`scrollback::read`），挂进 `RestoreHold::Pending`，不灌。
3. **Pending 在首个 Resize 应用后灌入**（`apply_command` 的 Resize 分支，
   `terminal.resize` 之后、SIGWINCH 发出之前）：同帧多条 Resize 天然按最终
   尺寸折行，列数从一开始就对。fallback 期 shell 打出的内容随滚入技巧
   归档进历史；SIGWINCH 的重绘落在清屏后的空屏上。
4. **Armed 窗口守护不变式**：灌入后、子进程首字节前，行数增长的 resize
   先清屏清历史（CSI 2J/3J/H）再按新尺寸重灌。这个窗口里视口与历史只
   可能含恢复内容，整备无损失、无需区分内容归属。首字节到达即关闭窗口：
   之后的 resize 是用户行为，吸回历史是标准语义，不干预。
5. **未灌入不写盘**：`Pending` 期间空闲写回与退出写盘都跳过（与写失败同
   样退避，避免等待归零空转）——回滚文件只能被已含恢复内容的模型覆盖。

## 备选方案

- **吸回后用 Scroll::Delta 抵消**：display_offset 只挪视口窗口，不回移
  网格数据，光标与提示符照样错。现象补丁，否决。
- **给恢复内容打标记、resize 后识别重滚**：标记无法跟随 reflow，内容
  归属判定边界模糊（ADR-046 已否决同类）。否决。
- **非激活格推迟 open PTY**：改变「切过去就已在」的工作区恢复语义
  （ADR-046 备选 3），不翻案。
- **取消超时无限等 layout**：layout 不来可能是 UI 异常，worker 必须有
  恢复边界；本方案把超时的后果收窄为只管 PTY 出生尺寸，不需要取消它。

## 后果

- 恢复格的可见契约（内容进历史、提示符从空屏顶部开始）在所有到达路径
  上成立，包括非活跃 tab 首次激活。
- 未灌入期间关闭会话：回滚文件保持上一份原样，下次启动仍可恢复。
- 非激活格的 PTY 出生尺寸仍是 fallback（真实尺寸在激活前不存在）；
  inline TUI 按 SIGWINCH 重绘自愈，与现状一致，不属于本契约。
- 灌入瞬间之后、首字节之前的跨帧布局抖动若与 shell 重绘输出竞争，残余
  1~2 行吸回，与用户手动 resize 同类，按标准语义豁免。

## 修订（2026-12-26）：非活跃标签的几何由布局直接预推 + 门控关闭不排写盘唤醒

ADR-049 原文把「非活跃 tab 等不到首帧 Resize」当作已知后果接受（§后果），
但实测暴露出两条严重后果：

1. **每个非活跃本地格各占满一核（CPU 37% 不降的根因）**：非活跃 tab 的
   回滚内容挂在 `Pending`，而 `ScrollbackState::next_wakeup` 不看门控，只按
   `generation != saved_generation` 排 2 秒空闲写盘定时器；到点后 `tick`
   被门控跳过且不推进 `last_output`，下一次等待返回 0 延时，worker 主循环
   无等待自旋（`smol::Timer::after(0)` 立即就绪）。
2. **非活跃格的 PTY 永久停在 fallback 96×30**：切过去才发生一次 reflow 与
   重灌，启动恢复出来的多标签工作区里大部分会话尺寸都不对。

根因是「尺寸只在渲染回调里上报」：格几何本来是布局的纯函数（格区域 ×
分屏树 × 格度量），非活跃标签只是不渲染，并不缺几何。修订如下：

- **几何预推**：格区域变化（`panes::AreaChanged`）、切标签（`activate`）与
  换字体（`apply_settings`）时，外壳按 `pane_grid_geometries` 把非活动标签
  每格的几何直接投递给视图（`TerminalView::set_grid_geometry`）。换算与画布
  路径同一口径（格矩形内缩 `TERMINAL_GRID_PADDING` 后走
  `grid::GridGeometry::from_size`），判重键与画布共用 `last_size`，投递成功
  才记键。活动标签仍由画布按实际 bounds 校准（阻塞提示块占用的高度只有
  渲染时才知道，不在预推里猜）。
- **门控关闭不排写盘唤醒**：`ScrollbackState::persist_wait(persist_allowed)`
  是写盘到期判断的唯一来源，`next_wakeup` 与 `tick` 共用它；`Pending` 期间
  不参与等待，门控打开（Resize 灌入）后恢复。写失败仍退避一个空闲周期。
- ADR-046 §备选 3 的「非激活格推迟 open PTY」仍不采纳；非活跃格的 PTY
  出生尺寸改为布局预推值（不再是 fallback），切标签时不再有 reflow 重排。

验证：`pending_restore_gate_does_not_spin_scrollback_wakeups`（worker 回归）、
`inactive_tab_geometry_matches_the_canvas_conversion` /
`split_tab_geometry_covers_every_pane`（几何换算与画布同口径）、既有
`restored_scrollback_waits_for_a_late_resize` 与 `scrollback_switch_stops_and_resumes_writes`。

## 验证

- 单元：`size_trust_follows_the_size_source`、`restore_hold_pours_on_the_
  first_resize`、`restore_hold_repours_on_growth_only`、
  `restore_hold_closes_and_gates_persist`（worker）；
  `clearing_and_repouring_restores_the_contract_after_growth`（模型层，
  守住吸回与背景撕裂两个分区）。
- e2e：`restored_scrollback_waits_for_a_late_resize`——兜底开工空窗跨过
  2 秒空闲写回周期，回滚文件不被覆盖；首个 Resize 后内容按真实宽度进
  历史、视口干净。
- 手工：双 tab 工作区恢复后直接切第二个 tab（提示符在顶部、无条纹）、
  关闭从未激活的 tab（回滚文件不变）、激活后手动拖窗口（标准吸回）。

## 修订（2026-12-26）：恢复流程的快照分支（ADR-078）

「先等可信尺寸、内容整体进历史区、分界行居底」的恢复语义不变；ghostty
会话的灌入源从 JSONL 转录换为核心快照解码（解码器返回新终端 → 装本仓
选项与回调 → 丢流续段 → 出备用屏 → 主屏推入历史 + 分界行 → 复位模式与
光标 → resize 到可信尺寸）。恢复期间不外泄（不写 PTY、不发标题 /
通知 / 进度事件）与失败按「没有可恢复内容」处理的口径照旧。

## 修订（2026-12-26 其二）：快照恢复的门控沿用

- 可信尺寸门控原样：开工尺寸不可信（超时兜底）时快照留到首个 Resize 之后
  才恢复，等待期间不写盘；落盘后调小历史上限，恢复按当前上限由核心裁剪，
  不报错（RS-14）。
- 解码顺序固定（RS-09）：按**落盘尺寸**解码得到新终端，再 resize 到当前
  可信尺寸；重排结果与核心对真实会话做同样 resize 一致，历史行数不因恢复
  流程本身减少。Windows 的 ConPTY 开机清屏只作用于空屏，恢复的历史与
  分界行不受影响（RS-08）。
