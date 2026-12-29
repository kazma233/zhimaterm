# BDD：回滚恢复、Kitty 图像与渲染增量（RS / GX / RN）

ghostty 核心独有的三项能力接入：用 libghostty-vt 的二进制快照保存与恢复
会话（RS），补齐 Kitty 图像协议的探针、动画与介质（GX），视口按脏行增量
物化（RN）。总纲、原则与验收门禁见
[bdd-terminal-overview.md](bdd-terminal-overview.md)。

调研依据（2026-12-26，对照 `GHOSTTY.lock` pin 的 libghostty-vt 1.0.0 源码）：

- 库自带快照 API（`include/ghostty/vt/snapshot.h`、`src/terminal/snapshot/`），
  文档原话是「Use this to save a terminal and bring it back later」。格式含：
  终端级状态（制表位、调色板覆盖、pwd、标题、尺寸、滚动区域、当前 / 保存 /
  默认模式、kitty 键盘 flag、光标样式、鼠标协议与形状）、主屏与备用屏各自
  的滚动历史（按页）、Kitty 图像存储 / 像素 / 放置、未解析完的流续段。每条
  记录带长度与 CRC32C，解码器跳过不认识的记录类型。
- 快照格式独立于库的 ABI 承诺、单独定版本；解码器返回的是一个**新**终端，
  不能灌进已有终端。
- 库对 `a=q` 的实现是「完整加载后丢弃」（`graphics_exec.zig` 的 `query`），
  全库没有 dummy 传输处理：`t=d` 且不带数据的探针必然失败。
- 库默认图像存储上限 10 MB（lib 产物）；介质有 direct / file /
  temporary_file / shared_memory 四种，由选项逐个放开。

## 范围与边界

> 注记（2026-12-28）：SSH/SFTP 已随 [ADR-079](../decisions/079-remove-ssh-sftp.md) 整体移除，本文中 SSH 门控场景与「Windows 验收走 SSH 会话」的口径作废；Windows 本地 ConPTY 不转发 OSC 的平台事实不变，相关验收只能在 macOS/Linux 进行。其余场景映射仍有效。


- 做：
  - ghostty 本地会话的回滚文件改为核心二进制快照；alacritty 会话维持现有
    JSONL 转录（ADR-040），两后端文件格式与扩展名不同。
  - 恢复流程按核心语义：按落盘尺寸解码，再 resize 到当前可信尺寸；旧内容
    整体进历史区并保留分界行。
  - 滚动历史空闲压缩（核心 `compress`），恢复时边读边压。
  - Kitty 图像：无载荷探针由核心原样应答、动画、file / temp file / shared memory 介质、
    存储上限提到 64 MiB。
  - ghostty 后端视口按脏行增量物化。
- 不做：
  - alacritty 的回滚格式、恢复流程与上限口径不动。
  - 不再有 SSH 会话类型：全部本地会话（含 WSL）都记录回滚。
  - 快照里的 pwd 与标题不使用：新会话的工作目录仍来自 workspace.json
    （ADR-039），标题由新程序自己设置。
  - 把一个会话恢复成「同一进程继续」的崩溃续跑：本仓恢复的是新进程，流
    续段在恢复后丢弃。
- 边界：
  - ADR-040「只写结构化数据，不写原始转义序列」的安全意图对 ghostty 文件
    继续成立：二进制快照由核心解码器校验结构，文件内容不会被当作转义序列
    回放。需要在 ADR-040 加修订段说明两种文件并存。
  - 旧程序留下的终端模式与未完成序列属于「上个进程的状态」，不带入新会话
    （RS-09 / RS-10）；这是恢复流程的一部分，不是与 alacritty 对齐的胶水。
  - 渲染增量只改 ghostty 后端内部的物化方式。对外的视口帧语义不变
    （不可变、可整体替换，ADR-003）。

## 契约

- 文件：`scrollback/<编号>.snapshot`。首行文本头
  `#zhimaterm-snapshot v1 lib=<libghostty-vt 版本>` 加换行，其后是
  `ghostty_snapshot_encode` 的原始字节。原子写沿用临时文件 + rename。
  `session_number_of` 同时认 `.log` / `.snapshot` 及各自的 `.tmp`。
  头里的 lib 版本在编译期取自 `ffi/ghostty-vt-sys/GHOSTTY.lock` 的 `version`
  （session crate 拿不到运行时版本导出；build.rs 正是按这份 pin 下载并校验
  链接的库，两者同源）。
- 落盘时机不变：输出停止 2 秒后写一次（`SCROLLBACK_IDLE`），会话退出时补写
  一次。备用屏期间不再跳过。
- 创建 ghostty 终端时打开流续段跟踪（`continuation_max_bytes`，上限取 kitty
  APC 缓冲上限），否则输出停在半个序列里时快照会失败。失败处理同现状：保留
  上一份文件，只告警一次。
- 恢复入口：`TerminalModel` 新增从快照构造 ghostty 后端的路径。顺序固定：
  1. 等到可信尺寸（ADR-049 门控不变；等待期间不写盘）。
  2. 校验文件头 → `ghostty_snapshot_decoder_new_buf` → 打开「边读边压」与
     64 MiB 图像上限 → `ghostty_snapshot_decoder_decode`，得到新终端。
  3. 安装本仓的选项与回调（此时才装，见 RS-11），按当前设置设滚动历史上限。
  4. 丢弃流续段；若在备用屏则回到主屏。
  5. 用普通 VT 字节把主屏整体推入滚动历史，写入分界行，复位模式与光标。
     这些字节由核心自己解释，宿主不直接改网格。
  6. resize 到可信尺寸。
  7. 放行 PTY 输出。
- 任一步失败都按「没有可恢复内容」处理：正常启动会话，不弹窗，文件保留到
  下次落盘覆盖。
- Kitty 图像选项（仅 ghostty 后端）：`kitty_image_storage_limit` = 64 MiB；
  本地会话放开 `kitty_image_medium_file`、`kitty_image_medium_temp_file`
  （临时目录走系统临时目录）、`kitty_image_medium_shared_memory`（库在
  Windows 上不支持该介质，选项照设、由核心如实应答）；全部会话都全开 file / temp / shared memory（ADR-079 后无会话类型差异）。
- 无载荷探针由核心原样应答（2026-12-27 验收对账，ADR-065 修订段）：宿主不在
  字节流上观察或改写任何应答，原块直写核心。libghostty-vt 1.0.0 对无载荷
  `a=q` 探针的行为：尺寸合法时回 `EINVAL: invalid data`（完整加载后丢弃，
  空载荷失败，不分配图像）；`s` 或 `v` 任一超过核心单边上限，或两者都给出且按
  格式算出的字节数超过存储上限 → `EINVAL: dimensions too large`；声明的介质
  未放开 → `EINVAL: unsupported medium`。其他命令的应答同样来自核心。
- 动画调度归 worker：调核心的 `animation_tick` 推进播放中的动画并取下一帧
  时刻，按它排唤醒（每次调用每个动画至多前进一帧）；会话结束、图像删除、
  进入备用屏时停止。
- 滚动历史压缩：调核心的 `compress`，分批做；缓存 `compression_activity`，
  变化时重新安排。核心报告本平台不支持压缩（或图像存储为 0）时不排。
  触发与节拍（阶段 2 定值）：自最近一次输出起空闲满 5 秒跑第一批（与 2 秒
  空闲落盘错开），每轮一批、批间隔 2 ms；新输出到达即让路并重置触发；
  alacritty 会话与核心不支持时不装调度器，恒不排唤醒。
- 增量物化用核心的渲染态脏行信息；选区、搜索高亮、光标、resize、回看偏移
  变化把受影响行标脏。

## 场景

### Feature: ghostty 会话的回滚用核心快照保存

#### Scenario: RS-01 落盘的是核心快照
```gherkin
Given ghostty 后端的本地会话，restore_scrollback 开启
When 输出 200 行，含颜色、反显、OSC 8 链接、宽字符，并用制表符对齐，然后空闲 2 秒
Then 生成 <编号>.snapshot：首行是 "#zhimaterm-snapshot v1 lib=…"，其后是核心二进制快照
And 同目录下没有同编号的 .log
```

#### Scenario: RS-02 备用屏期间照常保存
```gherkin
Given 前台是全屏程序（备用屏），主屏历史里有 100 行
When 空闲落盘
Then 文件照常写出，解码后主屏历史仍是 100 行
```

#### Scenario: RS-03 会话退出时补写最后一屏
```gherkin
Given 会话刚输出了 "done" 并随即退出（不满 2 秒空闲）
When 会话结束
Then 文件被重写，恢复后能在历史里找到 "done"
```

#### Scenario: RS-04 输出停在半个序列里也能保存
```gherkin
Given 输出停在一个未写完的 OSC 序列中间
When 空闲落盘
Then 快照成功，此前已上屏的内容都在
```

#### Scenario: RS-05 落盘不改动终端
```gherkin
Given 会话有 5 万行历史
When 落盘
Then 不向 PTY 写字节，不产出任何请求或控制事件，屏上内容与光标位置不变
```

### Feature: 重启后恢复

#### Scenario: RS-06 恢复内容与原会话一致
```gherkin
Given 上次留下了 RS-01 的快照文件
When 新会话在可信尺寸下开工
Then 历史区里的 200 行与原会话逐格一致：文字、颜色、反显、链接、宽字符、制表位
```

#### Scenario: RS-07 旧内容在历史区，新屏干净
```gherkin
Given 上次会话最后一屏停在一个提示符上
When 恢复完成
Then 旧内容整体位于滚动历史
And 历史的最后一行是 "—— 上次会话结束于 <文件修改时间> ——"
And 屏幕为空、光标在左上角，新提示符从屏幕顶部开始
```

#### Scenario: RS-08 Windows 开机清屏不影响恢复
```gherkin
Given Windows 本地会话，ConPTY 在程序启动时会清屏并把光标移到左上角
When 新程序启动
Then 历史区与分界行原样保留（清屏只作用于空屏）
```

#### Scenario: RS-09 尺寸不同时按核心语义重排
```gherkin
Given 上次会话是 120 列，这次是 80 列
When 恢复
Then 先按 120 列解码，再 resize 到 80 列；重排结果与核心对真实会话做同样 resize 的结果一致
And 历史行数不因恢复流程本身减少
```

#### Scenario: RS-10 旧程序的模式不带入新会话
```gherkin
Given 上次会话结束时前台程序留下了这些状态：开着鼠标上报（1000 / 1002 / 1003 / 1005 / 1006 / 1015 / 1016）、括号粘贴、焦点上报、备用屏滚轮、同步输出、modifyOtherKeys，进了备用屏，隐藏了光标，开了原点模式、插入模式、应用小键盘与图形字符集，关了自动换行，设了滚动区域，并推入过 kitty 键盘 flag
When 恢复后新 shell 启动
Then 上述模式全部复位（标准模式走软复位 DECSTR，私有小模式逐个关闭），指针是文本光标
And 新 shell 自己开启的模式照常生效
```

#### Scenario: RS-11 未完成序列不会接上新程序的输出
```gherkin
Given 上次的输出停在半个 OSC 52 里
When 新程序的第一批输出到达
Then 两者不拼成一条完整的 OSC 52，系统剪贴板没有被写
```

#### Scenario: RS-12 恢复期间不外泄
```gherkin
Given 快照里带有标题、pwd、铃声与通知类状态
When 解码与整形期间
Then 不向 PTY 写字节，不写剪贴板，不响铃，不发标题、通知、进度事件
```

#### Scenario: RS-13 图像随历史恢复
```gherkin
Given 上次会话里有两张 kitty 图像，其中一张已滚入历史
When 恢复后回看
Then 两张图像都在原来的位置显示
```

#### Scenario: RS-14 尺寸门控与上限沿用
```gherkin
Given 开工尺寸不可信（超时兜底）
When 会话启动
Then 快照留到首个 Resize 之后才恢复，等待期间不写盘
Given 落盘后把 scrolling_history 从 10000 调到 1000
When 恢复
Then 历史按当前上限裁剪（核心原生裁剪），不报错
```

#### Scenario: RS-15 损坏或版本不符的文件被忽略
```gherkin
Given 文件分别是：首行不是本格式、zhima 版本不是 1、lib 版本不同、字节被截断、中间被篡改
When 新会话启动
Then 五种情况都按「没有可恢复内容」正常启动，不弹窗
And 文件保留，直到下一次落盘把它覆盖
```

#### Scenario: RS-16 关闭设置清掉文件
```gherkin
Given 该格已有 <编号>.snapshot
When 运行中关闭 restore_scrollback
Then 停止写盘，并删掉该文件与它的 .tmp
```

#### Scenario: RS-17 后端换了以后旧文件不恢复
```gherkin
Given 同编号下留着 alacritty 的 .log，而新会话是 ghostty 后端
When 会话启动
Then 不恢复该文件；该格下次落盘或关闭记录时把它清掉
Given 留着的是 .snapshot 而新会话是 alacritty 后端
When 会话启动
Then 同样不恢复、下次落盘或关闭记录时清掉
```

#### Scenario: RS-18 alacritty 会话不受影响
```gherkin
Given alacritty 后端的本地会话
When 落盘与恢复
Then 文件仍是 "#zhimaterm-scrollback v2" 的 JSONL，恢复行为与 ADR-039/040/049 一致
```

### Feature: 滚动历史压缩

#### Scenario: RS-19 空闲时压缩历史
```gherkin
Given ghostty 会话，滚动历史 5 万行
When 会话空闲达到压缩触发条件
Then 分批调用核心压缩，每批的工作量有上限，期间按键回显不超过一个帧间隔
And 核心报告压缩活动变化时重新安排后续批次
Given 核心报告本平台不支持滚动历史压缩
When 会话空闲
Then 不排压缩唤醒，worker 回到空闲等待
```

#### Scenario: RS-20 恢复时边读边压
```gherkin
Given 一个含 5 万行历史的快照
When 恢复
Then 解码过程中历史按页压缩，恢复完成后的内存占用明显低于不解码压缩时（人工验收记录数值）
```

### Feature: Kitty 图像探针

> 2026-12-27 验收对账：Kitty 无载荷探针由核心原样应答，宿主不代答、不改写
> （ADR-065 修订段）；以下 GX-01–03b 场景已按此改写。

#### Scenario: GX-01 无载荷探针由核心原样应答
```gherkin
Given ghostty 后端的会话，图像功能可用
When 程序发出 "a=q,f=24,s=10,v=10,i=31" 且不带数据
Then 写回 "ESC_Gi=31;EINVAL: invalid data ESC\"（核心原样应答，宿主不改写）
And 终端状态不变：没有新增图像，没有放置
```

#### Scenario: GX-02 超限与不可用介质如实应答
```gherkin
When 程序发出尺寸超限的无载荷探针
Then 写回 "EINVAL: dimensions too large"（来自核心）
Given 一个已放开的图像介质（file/temp/shared）
When 程序发出 t=f 的无载荷探针
Then 写回 "EINVAL: unsupported medium"（来自核心）
```

#### Scenario: GX-03 其他命令的应答原样来自核心
```gherkin
Given ghostty 后端的会话
When 程序依次发出：带 e= 的特性查询、q=1 与 q=2 的静默探针、带 m= 的分块探针、带 I= 图像编号的探针、带真实载荷的 a=q、a=T 显示命令
Then 应答全部来自核心，与直接喂给核心时逐字节相同
```

#### Scenario: GX-03b 跨读取块的探针由核心应答
```gherkin
Given ghostty 后端的会话
When 一条无载荷探针被拆成两次读取（控制数据与结束符分属两块）
Then 仍得到核心原样应答，不重复应答，应答不跨到下一条序列
```

### Feature: Kitty 图像动画与介质

#### Scenario: GX-04 多帧动画按帧间隔播放
```gherkin
Given 程序上传了一个 2 帧动画，每帧间隔 100 毫秒
When 画面稳定
Then 两帧交替出现，间隔约 100 毫秒
When 程序发送停止动画的控制命令
Then 停在当前帧，不再为它排唤醒；恢复命令后继续播放
```

#### Scenario: GX-04b 快照与图像代次
```gherkin
Given 有动画正在播放
When 同一图像 id 被新图替换，或被删除
Then 纹理缓存按图像代次失效，不显示旧帧的残影
```

#### Scenario: GX-05 动画调度随会话停止
```gherkin
Given 有动画正在播放
When 图像被删除、程序进入备用屏，或会话结束
Then 不再为它排唤醒帧，worker 回到空闲等待
```

#### Scenario: GX-06 本地会话支持文件类介质
```gherkin
Given 非 Windows 的本地会话
When 程序分别以 file、temp file、shared memory 介质发送同一张图
Then 三种都显示；临时文件介质按协议校验目录与命名，不合规时回 "EINVAL"
Given Windows 本地会话
When 程序以 shared memory 介质发图
Then 按核心应答回错，不崩溃、不显示残图
```

#### Scenario: GX-07 存储上限 64 MiB
```gherkin
Given 图像累计存储接近 64 MiB
When 再上传一张新图使总量超出
Then 最旧的图像被丢弃，新图显示；文本内容不受影响
```

#### Scenario: GX-08 既有口径不变
```gherkin
Given PNG 数据损坏，或是 Windows 本地 / WSL 会话
When 程序发图
Then 前者仍回 "EINVAL"；后者仍不显示图像（conhost 不转发 APC，ADR-065）
```

### Feature: 视口按脏行增量物化

#### Scenario: RN-01 增量结果与全量逐格相等
```gherkin
Given ghostty 后端的会话
When 依次发生：少量输出、整屏滚动、resize、选区拖动、搜索高亮变化、光标移动、回看偏移变化
Then 每一帧增量物化得到的视口帧，都与同一时刻全量物化的结果逐格相等
```

#### Scenario: RN-02 小更新时物化成本下降
```gherkin
Given 200×80 的视口
When 一帧里只有 1 行发生变化
Then 物化耗时比全量物化低一半以上（release 构建的基准用例）
```

#### Scenario: RN-03 性能验收不回归
```gherkin
Given runbooks/perf-acceptance.md 的本地性能用例
When 改动完成后复跑
Then 全部通过，刷屏输入 P95 不高于改动前的记录值
```

## 场景 → 测试映射

RS 的自动化用例在 `crates/session/src/scrollback.rs`、`crates/session/src/worker.rs`
与 `crates/session/src/tests/session_e2e.rs`，核心能力部分在
`crates/terminal/src/backend/ghostty/` 的内联测试。落盘 / 恢复走真实文件与
真实核心，不 mock。下表是**实际测试名**（验收时逐条核对过），括号里标出
所在 crate。SSH 门控场景已随 ADR-079 移除，下表不再含 SSH 门控用例。

| 场景 | 测试 |
|---|---|
| RS-01 | `snapshot_file_carries_the_core_snapshot`（session）/ `ghostty_snapshot_is_written_on_exit_and_restored`（session e2e） |
| RS-02 / RS-03 | `snapshot_is_written_on_the_alternate_screen`（session）/ `ghostty_snapshot_is_written_on_exit_and_restored`（session e2e） |
| RS-04 | `snapshot_survives_an_unfinished_sequence`（session） |
| RS-05 | `snapshot_encode_leaves_the_terminal_untouched`（terminal） |
| RS-06 / RS-07 | `snapshot_restore_round_trip_and_reshape`（terminal）/ `snapshot_restore_round_trips_through_the_core`（session） |
| RS-08（Windows） | `ghostty_snapshot_is_written_on_exit_and_restored`（session e2e，真实 ConPTY） |
| RS-09 | `restored_snapshot_resizes_like_a_live_terminal`（terminal） |
| RS-10 / RS-11 | `restored_modes_are_reset_before_the_new_program` / `restored_continuation_never_meets_new_output`（terminal） |
| RS-12 | `restore_emits_no_requests`（terminal）/ `snapshot_restore_round_trips_through_the_core`（session） |
| RS-13 | `restored_images_keep_their_placements`（terminal） |
| RS-14 | `snapshot_restore_waits_for_a_trusted_size` / `restored_history_is_trimmed_to_the_setting`（session） |
| RS-15 | `bad_or_foreign_snapshot_files_are_ignored`（session） |
| RS-16 / RS-17 | `disabling_restore_removes_the_snapshot_file` / `scrollback_files_of_the_other_backend_are_not_restored` / `session_numbers_come_from_both_file_kinds`（session） |
| RS-18 | 现有 scrollback.rs 与 session_e2e.rs 回滚用例全量保持通过 |
| RS-19 | `history_is_compressed_in_bounded_batches_when_idle` / `compression_is_not_scheduled_for_unsupported_cores`（session） |
| RS-20 | 人工验收项（记录恢复前后内存），见总纲 |
| GX-01 – GX-03 | `kitty_dummy_probe_is_answered_by_the_core` / `kitty_probe_side_over_core_max_reports_too_large` / `kitty_probe_reports_size_and_medium_errors` / `kitty_probe_rewrite_leaves_other_commands_alone`（terminal；核心原样应答，宿主不代答） |
| GX-03b | `kitty_probe_split_across_reads_is_answered_by_the_core`（terminal） |
| GX-04 / GX-04b / GX-05 | `kitty_animation_advances_by_frame_delay` / `image_generation_change_invalidates_cached_frames` / `kitty_animation_stops_with_the_session`（terminal）；worker 半边 `animation_scheduler_wakes_at_frame_delays_and_stops` / `animation_scheduler_pauses_on_the_alt_screen`（session） |
| GX-06 / GX-07 | `kitty_file_media_work_for_local_sessions` / `kitty_storage_limit_evicts_oldest`（terminal）；会话类型放开介质的半边由 session 的本地用例覆盖（SSH e2e 已随 ADR-079 移除） |
| GX-08 | 现有 ADR-065 用例守护 |
| RN-01 | `incremental_viewport_matches_full_materialization`（terminal） |
| RN-02 | `one_dirty_row_costs_less_than_full_rows`（terminal，benchmark，release） |
| RN-03 | `perf-acceptance.md` 的本地性能用例，**两后端各一遍**（`ZHIMATERM_PERF_BACKEND`；验收修订 2026-12-27——此前固定在 alacritty 上，ghostty 路径不在覆盖内；SSH 项已随 ADR-079 删除） |

既有用例的去向：断言「备用屏期间不写」与 `<编号>.log` 文件名的 ghostty
相关用例随行为改写；alacritty 的同名用例不动。
