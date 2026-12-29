# BDD：终端核心能力原生化与胶水移除（CORE）

把 ADR-060 的「原样接入」原则从 VT 入站扩展到全部核心能力：输入编码、选区、
搜索、cwd、通知类 OSC、状态导出。两个后端不再被要求表现一致，各自只用自己
核心原生提供的能力；为「让两个后端看起来一样」而写的共享逻辑全部移除。总纲、
原则与验收门禁见 [bdd-terminal-overview.md](bdd-terminal-overview.md)。

## 范围与边界

> 注记（2026-12-28）：SSH/SFTP 已随 [ADR-079](../decisions/079-remove-ssh-sftp.md) 整体移除，本文中 SSH 门控场景与「Windows 验收走 SSH 会话」的口径作废；Windows 本地 ConPTY 不转发 OSC 的平台事实不变，相关验收只能在 macOS/Linux 进行。其余场景映射仍有效。


- 做：
  - ghostty 后端的按键 / 鼠标 / 粘贴 / 焦点编码交给 libghostty-vt 的
    KeyEncoder / MouseEncoder / paste / focus encode。
  - ghostty 后端的选区交给 libghostty-vt 的 Selection gesture，字面量搜索交给
    libghostty-vt 的 Search。
  - ghostty 后端接入核心原生回调：OSC 7（PWD）、OSC 9 / 777 通知、OSC 9;4
    进度、OSC 133 语义提示、明暗方案应答（`CSI ? 996 n`）、OSC 22 指针形状。
  - 删除 ghostty 适配层里自述为「与 alacritty 一致」的逻辑：resize 回拉、
    历史上限钳制、同步输出按 BSU/ESU 切块。
  - alacritty 后端回到上游原生：选区用 `alacritty_terminal::selection`，搜索用
    `alacritty_terminal::term::search::RegexSearch`。
  - Shift 旁路鼠标上报（两后端共有的裁决规则，不属于任何核心能力）。
  - 行内尺寸上报（私有模式 2048）：核心已经原生支持，本批只补验证场景与
    支持矩阵记账。
- 不做：
  - 默认后端不切（仍是 alacritty）。ADR-060 步骤 3 的闸门不变。
  - 中性网格快照（`ViewportFrame` / `GridCell` / `TerminalCore` 读路径）不动：
    它是 gpui 绘制需要的渲染模型，与「表现一致」无关。
  - 回滚文件格式、Kitty 图像、渲染增量见
    [bdd-scrollback-graphics.md](bdd-scrollback-graphics.md)。
- 边界：
  - **alacritty 的最小编码保留**。alacritty_terminal 0.26.0 不提供按键 / 鼠标 /
    焦点 / 粘贴编码（`Event` 无 `Paste`，无编码模块），没有它就无法打字。保留
    一份只服务 alacritty 后端的最小编码：文本键、Ctrl、Alt（ESC 前缀与
    `option_as_alt`）、DECCKM、功能键、Shift+Tab、括号粘贴、鼠标三协议。其中
    属于胶水的部分移除：kitty 协议模拟、Alt+方向键 meta 翻译。
  - **OSC 7 的归属**：ghostty 后端改走核心原生 PWD，进核心前不再剥离 OSC 7。
    alacritty 核心不解析 OSC 7，现有应用层扫描器对它保留（见总纲决策 D2）。
    ADR-070 的设置 `powershell_cwd_integration` 语义随之收窄为「是否注入
    PowerShell 提示符包装」：ghostty 会话收到的 OSC 7 一律由核心处理。
  - **Windows 本地会话的 OSC 边界**（验收实测，2026-12-26）：ConPTY 的 conhost
    不转发程序输出里的 OSC 序列。本地 PowerShell 发出的 OSC 9 / 777、9;4、133、
    22 文字能到画面，但到不了核心——CORE-22 – 26 与依赖它们的界面呈现
    （通知、进度、命令标记导航、OSC 22 指针形状）在 Windows 本地会话上不生效，
    只在 macOS / Linux 本地会话可用（原 SSH 通道已随 ADR-079 移除）。这与 ADR-025 记录的 DECSET /
    OSC 10 / CSI 14t 被吞同源，属平台限制，不是缺陷，也不为此做宿主侧代答。
  - ConPTY 开机标题过滤、cwd 宿主侧采样（PEB / `/proc` / lsof）、
    `set_theme_defaults`、`set_cell_pixels`、OSC 7577 扫描器：有真实契约支撑或
    属本仓自有协议，不是胶水，保留。
  - 同步输出 150 ms 超时值保留（kitty 协议推荐值），只移除为对齐 vte 而写的
    切块逻辑。

## 契约

能力归位。`TerminalCore` 为每项核心能力提供原生方法；核心不提供的返回
`None` / `false`，共享层不得替它补齐。`TerminalModel` 只做转发。

| 能力 | ghostty 后端 | alacritty 后端 |
|---|---|---|
| 按键编码 | libghostty-vt KeyEncoder，从终端同步模式；`option_as_alt` 映射为库选项 | 应用层最小编码（alacritty 专属模块） |
| 鼠标 / 焦点 / 粘贴编码 | libghostty-vt MouseEncoder / focus encode / paste encode | 应用层最小编码 |
| kitty 键盘协议 | 核心原生（全部 flag） | 无 |
| modifyOtherKeys | 核心原生 | 无 |
| 选区 | libghostty-vt Selection gesture | `alacritty_terminal::selection::Selection` |
| 字面量搜索 | libghostty-vt Search | `RegexSearch` |
| 正则 / 区分大小写搜索 | 应用层正则扩展（沿用现行逐行扫描） | `RegexSearch` |
| cwd（OSC 7） | 核心原生 PWD | 应用层扫描器 |
| 通知 / 进度 / 命令标记 / 明暗 | 核心回调 | 无 |
| 滚动历史上限 | 行数上限，估计值（页粒度），原样上报 | 行数上限，精确 |
| resize 回拉 | Windows 关（ConPTY 自带一屏）；其他平台取核心默认 | 不变 |

- 鼠标归属裁决只有一处：`Shift` 按下 → 本地手势；否则核心接管 → 上报；否则
  备用屏滚轮转方向键；否则本地选区与滚动。
- 新增 `TermRequest`：`Notify { title, body }`、`Progress { state, value }`、
  `CommandMark { .. }`、`Cwd(PathBuf)`。ghostty 后端产出，alacritty 后端不产出。
- 共享的 `input.rs` / `selection.rs` / `search.rs` 不再是「两后端共用一份实现」：
  alacritty 最小编码归 alacritty 模块，ghostty 正则扩展归 ghostty 模块，其余删除。
- `contract.rs` 不再是「同一场景跑全部后端、一致断言」：跨后端只留结构不变量
  （随机脚本不破坏快照自洽），被删的一致断言逐条换成各后端原样断言，或删除并
  在 vt-support-matrix.md 记账。

## 场景

### Feature: ghostty 按键编码交给核心

#### Scenario: CORE-01 legacy 形态与核心一致
```gherkin
Given ghostty 后端的会话，未协商任何键盘协议
When 依次按下 Enter、Escape、Up，然后程序开启 DECCKM 后再按 Up
Then 写回 PTY 的字节依次是 "\r"、"\x1b"、"\x1b[A"、"\x1bOA"
```

#### Scenario: CORE-01b 上档符号按平台键名约定到达时照常打出
```gherkin
Given 任一后端的会话，未协商键盘协议
When 按下 Shift+1（Windows 与 Linux 的 gpui 约定「shift 只对大写字母保留」，到达的是键名 "!"、key_char "!"、shift 为假）
Then 写回 PTY 的字节是 "!"
When 依次按下 Shift+2、Shift+[、Shift+-、Shift+`
Then 写回的字节依次是 "@"、"{"、"_"、"~"
```

> ghostty 后端此时没有物理键码，按库的文本回退编码（物理键取
> `GHOSTTY_KEY_UNIDENTIFIED`、文本照传）；带 Ctrl / Alt 的组合以库的实际
> 输出为准，在守护测试里钉下来。

#### Scenario: CORE-02 kitty 键盘协议全部 flag 生效
```gherkin
Given ghostty 后端的会话，程序推入 "CSI > 31 u"（五个 flag 全开）
When 按下并松开 a 键
Then 按下与松开各写回一份上报（松开事件来自 flag 2），上报带 alternate key 与 associated text
And 写回字节与直接调用 libghostty-vt KeyEncoder（同一模式、同一按键事件）的输出逐字节相等
```

#### Scenario: CORE-03 modifyOtherKeys 生效
```gherkin
Given ghostty 后端的会话，程序开启 "CSI > 4 ; 2 m"
When 按 Ctrl+Shift+C
Then 写回字节与 libghostty-vt KeyEncoder 的输出逐字节相等
And 不是空字节（旧共享编码对不可编码组合返回 None）
```

#### Scenario: CORE-04 option-as-alt 走库选项
```gherkin
Given macOS 上 ghostty 后端的会话
When 在 option_as_alt 开启与关闭两种设置下按 Option+b
Then 写回字节分别等于 libghostty-vt KeyEncoder 以对应 option 设置的输出
```

#### Scenario: CORE-05 Alt+方向键不再被翻译成 meta（ghostty）
```gherkin
Given ghostty 后端的会话，未协商键盘协议
When 按 Alt+Left
Then 写回字节是 "\x1b[1;3D"（标准修饰序列）
And 不是 "\x1bb"
```

#### Scenario: CORE-06 Alt+方向键不再被翻译成 meta（alacritty）
```gherkin
Given alacritty 后端的会话
When 按 Alt+Right
Then 写回字节是 "\x1b[1;3C"
And 不是 "\x1bf"
```

### Feature: ghostty 鼠标、粘贴、焦点编码交给核心

#### Scenario: CORE-07 鼠标上报字节来自 MouseEncoder
```gherkin
Given ghostty 后端的会话，程序开启 1000 与 1006
When 在第 3 列第 2 行按下左键
Then 写回字节是 "\x1b[<0;3;2M"
When 程序改开 1005 或 1016 后重复同一手势
Then 写回字节与 libghostty-vt MouseEncoder 的输出逐字节相等
```

#### Scenario: CORE-08 Shift 旁路鼠标上报做本地选区
```gherkin
Given 任一后端的会话，程序开启鼠标上报（1002 + 1006），屏上有文本 "hello world"
When 按住 Shift 在 "hello" 上按下左键并拖到词尾后松开
Then 不向 PTY 写任何鼠标上报字节
And 选区文本是 "hello"
When 不按 Shift 重复同一手势
Then 写回鼠标上报字节，且选区为空
```

#### Scenario: CORE-09 粘贴编码来自核心
```gherkin
Given ghostty 后端的会话，程序开启 bracketed paste
When 粘贴含 ESC 的多行文本
Then 写回字节与 libghostty-vt paste encode 的输出逐字节相等
```

#### Scenario: CORE-10 焦点上报来自核心
```gherkin
Given ghostty 后端的会话，程序开启 1004
When 网格获得焦点，然后失去焦点
Then 写回字节依次是 "\x1b[I"、"\x1b[O"，与 libghostty-vt focus encode 的输出相等
```

### Feature: ghostty 选区交给核心

#### Scenario: CORE-11 单击拖动、双击选词、三击选行
```gherkin
Given ghostty 后端的会话，屏上第一行是 "hello world"
When 在 "hello" 的首格按下并拖到末格的右半格后松开
Then 选区文本是 "hello"
When 重新从首格拖到末格的左半格后松开
Then 选区文本是 "hell"（库的阈值是指针越过格宽 60% 才含入该格；右半格含入、左半格不含入）
When 在 "world" 上双击后松开
Then 选区文本是 "world"（词边界取 libghostty-vt Selection gesture），松开后选区保留
When 再击一次（三击）后松开
Then 选区文本是 "hello world"，松开后选区保留
When 在空白处单击且不拖动
Then 已有选区被清除（Ghostty 的单击清除语义）
```

#### Scenario: CORE-12 拖过视口边缘自动滚动
```gherkin
Given ghostty 后端的会话，滚动历史里有 30 行
When 在视口首行按下左键并把指针拖到视口上边缘之外
Then 视口向上滚动，选区延伸到滚入视口的历史行
And 这条路径有生产入口：延伸接口带指针相对视口的纵向越界量，视图层把越界的拖动传进来（只按格坐标调用的路径不触发自动滚动）
```

#### Scenario: CORE-13 矩形选区
```gherkin
Given ghostty 后端的会话，屏上有 3 行、每行 10 列的文本
When 按住 Alt 从第 1 行第 3 列拖到第 3 行第 5 列后松开
Then 选区是 3 行 × 3 列的矩形，复制文本每行 3 个字符
```

#### Scenario: CORE-14 复制文本按 Ghostty 口径
```gherkin
Given ghostty 后端的会话，一条长行软换行成 3 个物理行
When 选中这 3 个物理行并复制
Then 复制文本是一行（软换行被拼接），行尾空格被裁掉
```

#### Scenario: CORE-15 输出到达后选区跟随原文本
```gherkin
Given ghostty 后端的会话，已选中一行文本
When 程序输出 5 行新内容把该行推进历史
Then 选区仍附着在那行文本上，复制文本不变
```

### Feature: 搜索

#### Scenario: CORE-16 ghostty 字面量搜索走核心
```gherkin
Given ghostty 后端的会话，历史与视口里各有 "Error" 与 "error"
When 搜索 "error"
Then 4 处都命中（ASCII 字母不区分大小写），命中数与当前序号来自 libghostty-vt Search
When 搜索 "Error"
Then 仍然 4 处命中（不再是智能大小写）
```

#### Scenario: CORE-17 搜索分帧推进不阻塞输出
```gherkin
Given ghostty 后端的会话，滚动历史 10 万行
When 发起搜索后立刻持续输出
Then 搜索状态先为「搜索中」后为「完成」，输出照常上屏
```

#### Scenario: CORE-18 ghostty 的正则搜索是应用层扩展
```gherkin
Given ghostty 后端的会话，屏上有 "err" 与 "error"
When 开启正则开关并搜索 "err.r"
Then 只有 "error" 命中（核心不支持正则，由应用层正则给出）
When 搜索 "("
Then 搜索条显示「正则无效」，已有搜索状态不变
```

#### Scenario: CORE-19 alacritty 搜索回到上游 RegexSearch
```gherkin
Given alacritty 后端的会话
When 以字面量或正则搜索同一模式
Then 命中集合与大小写规则等于 alacritty_terminal RegexSearch 的结果
And 无效正则显示「正则无效」
```

#### Scenario: CORE-20 命中随输出更新
```gherkin
Given 任一后端的会话已有搜索命中
When 程序输出让命中行滚入历史，或输出新的匹配文本
Then 命中集合随之更新，当前序号保持有效
```

### Feature: ghostty 原生事件

#### Scenario: CORE-21 OSC 7 由核心上报
```gherkin
Given ghostty 后端的本地会话
When 程序发出 OSC 7 "file://host/home/me/proj"
Then 收到 CwdChanged，路径是 /home/me/proj（Windows 上按盘符规则转换）
And 该序列进入核心（不再在进核心前被剥离），应用层扫描器对 ghostty 会话关闭
And 核心报了 cwd 时它优先于宿主侧采样；核心没报时仍用采样
```

#### Scenario: CORE-21b 设置与远端路径的边界
```gherkin
Given ghostty 后端的本地会话，powershell_cwd_integration 关闭
When 用户自己的 shell 发出 OSC 7
Then 工作目录照样更新（ghostty 核心原生解析 OSC 7，设置只管是否注入 PowerShell 提示符包装）
Given ghostty 后端的 WSL 会话
When 子系统里的程序发出 OSC 7 "/home/tester/proj"
Then 路径只用于会话标题；不发 CwdChanged，不用于本地路径识别、新会话目录与回滚
```

#### Scenario: CORE-22 OSC 9 / 777 通知
```gherkin
Given ghostty 后端的会话
When 程序发出 OSC 9 "构建完成" 或 OSC 777 ";构建;完成" 的通知序列
Then 取到 Notify 请求，标题与正文取自序列
```

#### Scenario: CORE-23 OSC 9;4 进度
```gherkin
Given ghostty 后端的会话
When 程序依次发出 OSC 9;4 的 1;50、3、4、0
Then 取到 Progress 请求，状态分别是进行中 50、不确定、暂停、清除
```

#### Scenario: CORE-24 OSC 133 命令标记
```gherkin
Given ghostty 后端的会话，shell 依次发出 OSC 133 的 A、B、C、D;0
Then 标记列表有一条命令：行号与种类来自核心回调，退出码 0
And 命令文本取 B–C 之间被核心标为输入的格（提示符格不算，多行按行拼接）
Given shell 以 kitty 风格带出命令行：OSC 133;C;cmdline=<printf %q 风格转义> 或 cmdline_url=<百分号编码>
Then 命令文本直接用核心解码出的 cmdline，不再读输入行
But 解不开的 cmdline 与裸的 OSC 133;C;<文本> 都按「没带」处理，仍按输入行补全
When 触发「上一个提示符」再触发「下一个提示符」
Then 视口分别滚到该提示符起始行、回到最新输出
```

#### Scenario: CORE-25 明暗方案应答与上报
```gherkin
Given ghostty 后端的会话，当前是深色主题
When 程序查询 "CSI ? 996 n"
Then 应答是 "CSI ? 997 ; 1 n"（核心用 997 编码应答，1 = 深色）；切到浅色主题后应答 "CSI ? 997 ; 2 n"
Given 程序已开启私有模式 2031
When 主题由深切到浅
Then 写回 "CSI ? 997 ; 2 n"；由浅切回深写回 "CSI ? 997 ; 1 n"
```

#### Scenario: CORE-26 OSC 22 指针形状
```gherkin
Given ghostty 后端的会话
When 程序发出 OSC 22 "pointer"
Then 指针形状取该值
When 程序发出空的 OSC 22
Then 回落到默认规则：鼠标上报开启时为默认箭头，否则为文本光标
And 能映射到 gpui CursorStyle 的形状一一对应，其余回落默认箭头
```

### Feature: ghostty 适配层去对齐

#### Scenario: CORE-27 滚动历史上限原样上报
```gherkin
Given ghostty 后端的会话，scrolling_history 设为 1000
When 程序输出 5000 行
Then 历史行数上报核心实际保留的行数（不钳制到配置值）
And 该值是页粒度的估计值，可高于也可低于配置值（实测均匀短行大流量下会低于 1000）
And 全部上报的历史行都能回看（不再把回看偏移钳回配置上限）
```

#### Scenario: CORE-28 Windows 上 resize 不回拉历史
```gherkin
Given Windows 上 ghostty 后端的会话，历史 20 行、视口 5 行、光标在底行
When 窗口增高到 15 行
Then 历史行数不变，底部新增 10 个空行，屏上原有内容不动
```

#### Scenario: CORE-29 同步输出定格帧在回调时刻抓取
```gherkin
Given ghostty 后端的会话，视口停在稳定画面
When 一块输出里依次是 BSU、"NEW"、ESU 之后的 10 ms 内请求画面
Then 定格帧不含 "NEW"；ESU 后或 150 ms 超时后放出
And 适配层不再按 BSU/ESU 切块（单块直写核心）
```

### Feature: 行内尺寸上报（私有模式 2048）

#### Scenario: CORE-30 程序开启 2048 后收到尺寸上报
```gherkin
Given ghostty 后端的会话，网格 12×6，格 8×16 像素
When 程序发出 "CSI ? 2048 h"
Then 写回 "CSI 48 ; 6 ; 12 ; 96 ; 96 t"，DECRPM 查询 2048 应答为「已设置」
When 窗口 resize 到 5×3 格、格 10×20 像素
Then 写回 "CSI 48 ; 3 ; 5 ; 60 ; 50 t"
When 只变字号使格变成 12×24 像素
Then 写回 "CSI 48 ; 3 ; 5 ; 72 ; 60 t"
When 程序发出 "CSI ? 2048 l" 后再次 resize
Then 不再写回尺寸上报
```

#### Scenario: CORE-31 尺寸上报晚于 PTY 尺寸生效
```gherkin
Given 程序已开启 2048
When 处理一条 Resize 命令
Then PTY 的新尺寸先生效，核心产生的尺寸上报随后才写进 PTY（程序读到上报时查询到的终端尺寸已是新值）
And 关着 2048 时同样的 resize 不写回任何上报
```

### Feature: alacritty 后端只留原生

#### Scenario: CORE-32 kitty 协议模拟移除
```gherkin
Given alacritty 后端的会话
When 程序推入 "CSI > 1 u" 后按 Escape
Then 写回字节是 "\x1b"（不再是 "\x1b[27u"）
When 程序查询 "CSI ? u"
Then 没有应答
```

#### Scenario: CORE-33 选区回到上游
```gherkin
Given alacritty 后端的会话
When 双击、三击、Alt 拖动
Then 选区范围与复制文本等于 alacritty_terminal Selection 的结果
```

#### Scenario: CORE-34 最小编码保留
```gherkin
Given alacritty 后端的会话
When 按 Enter、Ctrl+C、F1、Shift+Tab，以及 DECCKM 开启后的 Up
Then 写回字节依次是 "\r"、"\x03"、"\x1bOP"、"\x1b[Z"、"\x1bOA"
When 开启 option_as_alt 后按 Option+b
Then 写回 "\x1bb"；关闭时写回系统合成的字符
```

#### Scenario: CORE-35 共享层不留副本
```gherkin
Given 终端 crate 的源码
When 检查 input / selection / search 的实现归属
Then 不存在被两个后端共用的编码、选区、搜索实现
And alacritty 最小编码位于 alacritty 模块，ghostty 正则扩展位于 ghostty 模块
```

#### Scenario: CORE-36 契约测试改口径
```gherkin
Given contract.rs
When 本批改动完成
Then 没有「同一场景在全部后端上断言一致」的测试
And 跨后端保留两类：结构不变量（随机脚本回放后快照自洽、不越界、选区可复制）
And 同一场景对每后端按规格各自断言的参数化测试（差异用 label 分支，不做两后端输出一致）
And 每条被删的一致断言在 vt-support-matrix.md 有去向（分后端原样断言或删除）
```

## 场景 → 测试映射

测试落在 `crates/terminal` 各模块的内联 `#[cfg(test)]`（标 session 的在
`crates/session`）；标注 Windows 的用例按 `#[cfg(windows)]` 门控。CORE-02/03/
04/07/09/10 的「与库输出逐字节相等」以测试内直接调用同一 FFI 的结果为基准。
下表是**实际测试名**（验收时逐条核对过）。

| 场景 | 测试 |
|---|---|
| CORE-01 | `ghostty_keys_match_legacy_forms` |
| CORE-01b | `ghostty_shifted_symbols_reach_the_core` / `alacritty_shifted_symbols_reach_the_pty` |
| CORE-02 | `ghostty_keys_follow_the_core_for_every_kitty_flag` |
| CORE-03 | `ghostty_keys_honour_modify_other_keys` |
| CORE-04 | `option_as_alt_reports_the_base_key_code_with_meta_prefix` / `composed_special_character_is_sent_as_plain_text_by_default`（macOS 实键手感为人工验收项） |
| CORE-05 / CORE-06 | `modified_navigation_keys_carry_the_xterm_modifier_parameter`（两后端） / `alt_arrow_is_not_translated_to_meta_ghostty` |
| CORE-07 | `ghostty_mouse_bytes_come_from_the_core` |
| CORE-08 | `shift_bypasses_mouse_reporting_for_local_selection` |
| CORE-09 / CORE-10 | `ghostty_paste_bytes_come_from_the_core` / `ghostty_focus_bytes_come_from_the_core` / `alacritty_focus_is_reported_only_when_asked` / `paste_encoding_follows_the_backend_core` |
| CORE-11 – CORE-15 | `ghostty_selection_click_drag_word_and_line` / `ghostty_finish_selection_keeps_semantic_selections` / `ghostty_selection_copy_joins_wrapped_lines` / `ghostty_selection_follows_scrolled_text` / `ghostty_selection_rectangle` / `ghostty_selection_autoscroll_at_edge` / `extend_selection_over_drives_edge_autoscroll` / `overshoot_without_a_selection_gesture_does_not_scroll` |
| CORE-16 – CORE-18 | `ghostty_literal_search_ignores_ascii_case` / `ghostty_search_converges_over_a_large_history` / `ghostty_literal_search_advances_within_a_line` / `ghostty_regex_search_is_app_level` |
| CORE-19 | `alacritty_search_matches_and_navigates` |
| CORE-20 | `alacritty_search_follows_output` / `ghostty_search_follows_output`（contract.rs，按后端分断言） |
| CORE-21 / CORE-21b | `ghostty_reports_cwd_from_the_core` / `core_pwd_respects_setting_and_remote_boundaries`（session） |
| CORE-22 / CORE-23 | `ghostty_desktop_notification_request` / `ghostty_progress_request` |
| CORE-24 | `ghostty_command_marks_and_navigation` / `ghostty_command_text_falls_back_to_input_cells` |
| CORE-25 | `ghostty_answers_and_reports_color_scheme` |
| CORE-26 | `ghostty_osc22_pointer_shape` |
| CORE-27 | `ghostty_history_reports_what_the_core_keeps` |
| CORE-28（Windows） | `ghostty_resize_appends_blank_rows_on_windows` |
| CORE-29 | `ghostty_sync_hold_freezes_the_frame_at_bsu` |
| CORE-30 / CORE-31 | `in_band_resize_reports_follow_the_core` / `in_band_resize_report_follows_the_pty_resize` |
| CORE-32 | `kitty_keyboard_protocol_follows_the_backend_core` |
| CORE-33 | `alacritty_selection_copies_word_line_block_and_hidden` / `ghostty_selection_click_drag_word_and_line` + `ghostty_selection_copy_joins_wrapped_lines`（按后端分断言） |
| CORE-34 | `function_keys_and_insert_use_xterm_encodings` / `backtab_and_ctrl_space_use_xterm_legacy_encodings` / `application_cursor_mode_switches_navigation_keys_to_ss3` / `option_as_alt_reports_the_base_key_code_with_meta_prefix` |
| CORE-35 | 代码评审项（无自动化测试），评审清单见总纲 |
| CORE-36 | `random_scripts_never_break_contract_invariants` 及 contract.rs 全量 |

CORE-22 – 26 的全链路（经 worker 到控制事件）另有 session crate 的
`plan_requests_maps_the_native_ghostty_variants`；Windows 本地 ConPTY 不转发 OSC，
该全链路在 macOS / Linux 本地会话验收（原 SSH 门控 e2e 已随 ADR-079 删除）。

既有测试的去向：`terminal::tests` 与 `key-encoding.md` 里断言 Alt+方向键翻译、
kitty disambiguate 的用例随行为删除或改为 CORE-05/06/30 的原样断言；
`alt-arrow-word-motion.md` 已移入 `docs/archive/` 并加归档注记。
