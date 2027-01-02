# BDD：终端应用层行为吸收（UX）

从 nsgo 终端吸收的、不属于任何终端核心的应用层行为：临时字号缩放、链接边界、
相对路径、最小对比度、留白延伸，以及 ghostty 核心原生事件的界面呈现（通知、
进度、命令标记导航）。总纲、原则与验收门禁见
[bdd-terminal-overview.md](bdd-terminal-overview.md)；核心能力归位见
[bdd-core-native.md](bdd-core-native.md)。

> 状态（2027-01-01，[ADR-081 实施修订](../decisions/081-nsh-ui-rewrite.md)）：终端改为纯 nsh Terminal 原样渲染。
> UX-18–24（最小对比度）与 UX-25–31（留白延伸）标记为
> `implementation-deferred`；本文保留需求与测试模型，不代表当前 UI 已落地。

## 范围与边界

> 注记（2026-12-28）：SSH/SFTP 已随 [ADR-079](../decisions/079-remove-ssh-sftp.md) 整体移除，本文中 SSH 门控场景与「Windows 验收走 SSH 会话」的口径作废；Windows 本地 ConPTY 不转发 OSC 的平台事实不变，相关验收只能在 macOS/Linux 进行。其余场景映射仍有效。


- 做：
  - 临时字号缩放（放大 / 缩小 / 复位，三对快捷键）。
  - 纯文本 URL 在中文标点与制表符处截断。
  - 相对路径识别为文件链接（按会话当前目录 + 存在性判定）。
  - 最小对比度（设置项，默认关）：`implementation-deferred`，当前纯 nsh
    Terminal 不提供。
  - 留白延伸底色（设置项，默认开）：`implementation-deferred`，当前不提供
    `padding_color` 与 Powerline/prompt 留白延伸。
  - 通知（OSC 9 / 777）与进度（OSC 9;4）的界面呈现；OSC 133 命令标记的
    上一个 / 下一个提示符导航。
- 不做：
  - Linux 主选区与中键粘贴：gpui 时期缺少接口，曾记入 `todo.md`；nsh 平台
    后端能力仍为平台待验项（ADR-081 实施修订），不能宣称已支持。
  - 右键菜单：ADR-063 已退役，不恢复。
  - 系统级桌面通知：产品口径是窗口内呈现，不接系统通知中心；nsh 后端是否
    提供系统级原生通知仍为平台待验项（ADR-081 实施修订）。
  - 折行 URL 合并：现有实现已把软换行的 URL 识别成一条链接
    （`url_soft_wrapped_mid_way_links_the_whole_url`），不动。
  - URL scheme 白名单不变（http / https / ftp，`file://` 与裸域名不识别，
    ADR-002）；只吸收边界规则。
- 边界：
  - 通知 / 进度 / 命令标记只有 ghostty 后端会产出（核心回调，见 CORE-22 – 24）；
    alacritty 会话里对应的界面不出现、导航键无动作。
  - **Windows 本地会话没有这些事件**（验收实测，2026-12-26）：ConPTY 不转发
    程序输出里的 OSC 序列（见 CORE 篇「边界」），所以 UX-32 – 43 里依赖
    OSC 9 / 777、9;4、133、22 的呈现只在 macOS / Linux 本地会话生效
    （原 SSH 通道已随 ADR-079 移除）；Windows 本地会话上相关界面不出现属平台限制。
  - 原规划的最小对比度与留白底色设置项（ADR-071）当前不提供；旧配置字段按
    未知字段忽略。6px 留白几何保留，但留白底色延伸只作为 deferred 设计，
    不是当前绘制行为。

## 契约

- 快捷键（全部 `Scope::Terminal`，只进 `SHORTCUTS` 表，由它派生 keymap 与
  设置页参考表）：

  | 动作 | macOS | 其他平台 | 说明 |
  |---|---|---|---|
  | 放大字号 | `cmd-=` | `ctrl-shift-=` | 焦点格字号 +1 |
  | 缩小字号 | `cmd--` | `ctrl-shift--` | 焦点格字号 −1 |
  | 复位字号 | `cmd-0` | `ctrl-shift-0` | 回到跟随设置 |
  | 上一个提示符 | `cmd-alt-up` | `ctrl-shift-up` | 视口滚到上一个提示符行 |
  | 下一个提示符 | `cmd-alt-down` | `ctrl-shift-down` | 视口滚到下一个提示符行 |

  非 macOS 用 Ctrl+Shift 的理由同既有表：单独 Ctrl+`=` / `-` / `0` 是终端
  控制字符（0x1D / 0x1F），必须留给前台程序。这五条都不写 PTY。
- 键位的**绑定拼写**按平台的到达形态（验收修订，2026-12-26）：Windows 与
  Linux 平台的键名约定是「Shift 只对大写字母保留」，Shift+符号键到达时键名已是
  上档字符、`shift` 为假（Shift+= → `+`、Shift+- → `_`、Shift+0 → `)`），方向键
  则保留 `shift`。所以非 macOS 上三条缩放键的绑定写成 `ctrl-+` / `ctrl-_` /
  `ctrl-)`，两条导航键仍是 `ctrl-shift-up` / `ctrl-shift-down`；**设置页参考表
  显示的是物理按键形态**（Ctrl+Shift+= 等），与上表一致。
- 临时字号是每个格（pane）自己的状态：`Option<f32>`，`None` = 跟随设置字号。
  不写设置、不进 workspace.json；新开的格与重启后都是 `None`。
- 历史设置契约（`implementation-deferred`，当前 schema 不包含这些字段）：
  - `minimum_contrast`：数字，1.0 – 21.0，默认 1.0（关闭）。与 Ghostty 的
    `minimum-contrast` 同名同义。
  - `padding_color`：`background` / `extend` / `extend-always`，默认 `extend`。
    与 Ghostty 的 `padding-color` 同名同义。
- `PointerShape` 扩展为能表达 OSC 22 的形状集合，每个形状映射到一个 nsh
  指针样式（见 CORE-26）。
- 新增控制事件（由 worker 产出，见 CORE-22 – 24）：
  `ControlEvent::Notify { title, body }`、`ControlEvent::Progress(ProgressState)`、
  `ControlEvent::CommandMarks(..)`；新增命令 `SessionCommand::JumpMark { direction }`。
- 相对路径的悬停查询（验收修订，2026-12-26 补记接口形态）：视图在快照里查不到
  链接时发 `SessionCommand::HoverCell { column, row }`，worker 调终端模型的
  `link_at`，只在结果与上次不同时发 `ControlEvent::HoveredLink(Option<TerminalLink>)`；
  新一帧到达后指针仍停在网格上时视图重发一次查询。返回的 `FilePath.path` 是
  相对路径原文，打开时由视图拼接会话当前目录。
- 拖选越出网格上 / 下缘时，视图发 `SessionCommand::DragSelection { column, row,
  side, overshoot }`（坐标已钳制到网格内，`overshoot` 是越界像素），按住期间
  约 30 次 / 秒重复；程序接管鼠标期间 worker 把它按普通鼠标移动上报给程序，
  不做本地选区延伸。
- 相对路径的识别目录是会话当前目录：最近一次 `CwdChanged` 的值；还没有时用
  会话的启动目录。目录变化时清空存在性缓存。

## 场景

### Feature: 临时字号缩放

#### Scenario: UX-01 放大与缩小只改焦点格
```gherkin
Given 一个分屏两个格的会话，设置字号 13，焦点在右格
When 按放大字号两次，再按缩小字号一次
Then 右格字号是 14，左格仍是 13
And 右格按新字号重排行列并经 Resize 命令同步 PTY（沿用 ADR-052 节流）
And 会话没有重启、焦点仍在右格、没有任何字节写进 PTY
```

#### Scenario: UX-02 复位回到跟随设置
```gherkin
Given 焦点格已被放大到 16，设置字号 13
When 按复位字号
Then 该格回到 13，状态回到「跟随设置」
And 此后把设置字号改成 15，该格跟随到 15
```

#### Scenario: UX-03 到边界不再变化
```gherkin
Given 焦点格字号已到 MAX_FONT_SIZE（72）
When 按放大字号
Then 字号仍是 72
Given 字号已到 MIN_FONT_SIZE（6）
When 按缩小字号
Then 字号仍是 6
```

#### Scenario: UX-04 缩放不持久
```gherkin
Given 焦点格已放大到 15
When 新开一个格，然后重启应用
Then 新格与重启后的所有格都是设置字号，workspace.json 里没有字号字段
```

#### Scenario: UX-05 键位进参考表且不撞键
```gherkin
Given SHORTCUTS 表加入了三对字号键位
When 跑键位表测试
Then 不存在重复键位，设置页的快捷键参考表里出现这三条
```

### Feature: URL 在中文标点与制表符处截断

#### Scenario: UX-06 中文标点结束 URL
```gherkin
Given 屏上一行是 "见https://example.com/x，另外见https://example.org/y。"
When 指针悬停在第一个 URL 上
Then 链接是 "https://example.com/x"，悬停下划线只画到 "/x"
When 悬停在第二个 URL 上
Then 链接是 "https://example.org/y"
```

#### Scenario: UX-07 制表符结束 URL
```gherkin
Given 屏上一行是 "│https://a.b/c│"
When 悬停在该 URL 上
Then 链接是 "https://a.b/c"，两个制表符都不属于链接
```

#### Scenario: UX-08 URL 内部的中文与 ASCII 标点不被截断
```gherkin
Given 屏上一行是 "https://example.com/路径,a=b"
When 悬停在该 URL 上
Then 整串是一条链接（只在前述中文标点与制表符处截断）
```

#### Scenario: UX-09 英文句末与括号配对规则不变
```gherkin
Given 屏上三处文本 "(see https://a.b/c_(d))."、"https://a.b/x."、"https://a.b/wiki(Page)"
When 依次悬停
Then 链接分别是 "https://a.b/c_(d)"、"https://a.b/x"、"https://a.b/wiki(Page)"
```

### Feature: 相对路径识别

#### Scenario: UX-10 相对路径成链并在编辑器里打开
```gherkin
Given 本地会话的当前目录是 D:\proj，其下存在 src\main.rs
And 屏上一行是 "错误出在 src/main.rs:12 附近"
When 悬停在 "src/main.rs:12" 上
Then 整体是一条文件链接：路径 "src/main.rs"、行 12
When ⌘/Ctrl + 点击并确认
Then 用设置的编辑器打开 D:\proj\src\main.rs 并定位到第 12 行
```

#### Scenario: UX-11 不存在的相对路径不成链
```gherkin
Given 当前目录下没有 foo 目录
And 屏上一行是 "见 foo/bar.rs"
When 悬停在 "foo/bar.rs" 上
Then 不是链接（没有悬停态，点击走普通鼠标语义）
```

#### Scenario: UX-12 引号里的文件名是一个整体
```gherkin
Given 当前目录下存在 "my file.txt"
And 屏上一行是 "写入 "my file.txt" 完成"
When 悬停在文件名任意位置
Then 链接是 my file.txt（引号不属于链接）
```

#### Scenario: UX-13 绝对路径、`~` 与 Windows 盘符规则不变
```gherkin
Given 屏上有 /etc/hosts、~/notes.md、C:\Windows\win.ini 三种写法且文件存在
When 依次悬停
Then 都按既有规则（ADR-055）成链，不依赖会话当前目录
```

#### Scenario: UX-14 只有本地会话识别相对路径
```gherkin
Given 一个 WSL 会话，屏上有 "src/main.rs"
When 悬停
Then 不是链接
```

#### Scenario: UX-15 存在性按当前目录判定并随目录变化失效
```gherkin
Given 当前目录 D:\proj 下存在 a.txt，不存在 b.txt；屏上同时有 "a.txt" 与 "b.txt"
When 悬停两处
Then a.txt 是链接，b.txt 不是
And 会话切到存在 b.txt 而不存在 a.txt 的目录后再悬停
Then b.txt 是链接，a.txt 不是
```

#### Scenario: UX-16 存在性检查只在悬停时做
```gherkin
Given 屏上有 200 个路径样式的 token
When 没有指针悬停，程序持续输出
Then 不做任何文件系统访问，快照构建耗时不变
When 悬停其中一个 token
Then 只对它做一次检查，同一（目录, 原文）不再重复检查
```

#### Scenario: UX-17 带 scheme 的 token 不当路径
```gherkin
Given 屏上有 "https://a.b/x" 与 Windows 上的 "C:\tmp\a.txt"
When 依次悬停
Then 前者只按 URL 规则处理；后者按盘符绝对路径处理
```

### Feature: 最小对比度（implementation-deferred）

#### Scenario: UX-18 默认关闭（implementation-deferred）
```gherkin
Given 设置里没有 minimum_contrast
When 程序输出深蓝（0x000080）前景在黑底上的一行
Then 画出来的仍是深蓝原色
```

#### Scenario: UX-19 达到设定对比度（implementation-deferred）
```gherkin
Given minimum_contrast 设为 4.5
When 程序输出深蓝（0x000080）前景在黑底上的一行
Then 该文字实际画出的颜色与黑底的对比度不小于 4.5
```

#### Scenario: UX-20 只移动到刚好达标的距离（implementation-deferred）
```gherkin
Given minimum_contrast 设为 4.5，底色是黑
When 计算 0x000080 的调整结果
Then 端点取黑与白中对比度更高的一端（白），结果朝白移动
And 再往回调一档就低于 4.5（二分逼近最小移动量）
```

#### Scenario: UX-21 已达标与 emoji 不调整（implementation-deferred）
```gherkin
Given minimum_contrast 设为 4.5
When 程序输出白字黑底，以及一行彩色 emoji
Then 白字仍是纯白；emoji 保持原样
```

#### Scenario: UX-22 按实际合成后的颜色计算（implementation-deferred）
```gherkin
Given minimum_contrast 设为 4.5，程序输出了带透明度（faint）的文字
When 计算调整
Then 以文字合成到格子底色之后的可见颜色为起点，不是合成前的前景色
```

#### Scenario: UX-23 同一对颜色只算一次（implementation-deferred）
```gherkin
Given minimum_contrast 设为 4.5，屏上有 5000 格同色文字
When 连续绘制 10 帧
Then 调整计算只发生 1 次（按（前景, 底色）缓存），刷新不回归性能验收阈值
```

#### Scenario: UX-24 设置值校验（implementation-deferred）
```gherkin
When 设置文件写 minimum_contrast 为 0、30、"abc" 或负数
Then 都回落到默认 1.0，其余设置项照常生效
```

### Feature: 留白延伸底色（implementation-deferred）

#### Scenario: UX-25 默认把边缘格底色延伸到留白（implementation-deferred）
```gherkin
Given padding_color 未设置（默认 extend）
When 程序输出一行整行红底后清屏，首行是蓝底、末行是绿底
Then 上方留白是蓝、下方留白是绿
And 每一行左右两侧的留白是该行首格与末格的底色
```

#### Scenario: UX-26 提示符行不向上延伸（implementation-deferred）
```gherkin
Given padding_color 是 extend，主屏，ghostty 后端，shell 发过 OSC 133
When 提示符落在首行且整行有底色
Then 首行上方的留白仍是终端底色；左右留白照常延伸
```

#### Scenario: UX-27 Powerline 行与混有默认底色的行不向上/下延伸（implementation-deferred）
```gherkin
Given padding_color 是 extend，主屏
When 首行含有 Powerline 字形（U+E0B0 – U+E0B7），或首行里有一格是默认底色
Then 上方留白是终端底色；左右留白照常延伸
```

#### Scenario: UX-28 备用屏与 extend-always 不设启发式（implementation-deferred）
```gherkin
Given 全屏程序（备用屏）把首行刷成整行紫底
When padding_color 是 extend
Then 上方留白是紫
Given 主屏首行是带默认底色格的提示符行，padding_color 改为 extend-always
When 重绘
Then 上方留白延伸首行各格底色
```

#### Scenario: UX-29 background 模式保持现状（implementation-deferred）
```gherkin
Given padding_color 是 background
When 首行是整行红底
Then 四周留白全是终端底色（含 OSC 11 改过的底色）
```

#### Scenario: UX-30 全块字形取前景色，宽字符占位格取前一格（implementation-deferred）
```gherkin
Given 首行第一格是 █（前景红、底色默认），末格是一个宽字符的后半格
When 计算左右留白颜色
Then 左留白是红；右留白取该宽字符前半格的底色
```

#### Scenario: UX-31 延伸矩形与格底色共用像素边界（implementation-deferred）
```gherkin
Given 一个行列尺寸不是整像素的窗口，首行整行红底
When 绘制
Then 首行与上方留白之间没有露出底色的发丝缝
```

### Feature: 桌面通知的界面呈现

#### Scenario: UX-32 前台会话的通知走窗口级 toast
```gherkin
Given ghostty 后端的会话是活动标签，焦点在它的格上
When 程序发出 OSC 9 "构建完成"
Then 右下角出现一条 Info toast，文案是「构建完成」，停留时长与同屏上限沿用 toast 既有规则
When 程序发出带标题的通知（标题「部署」，正文「完成」）
Then 文案是「部署 — 完成」
```

#### Scenario: UX-33 后台会话只点亮侧栏标记
```gherkin
Given ghostty 后端的会话在非活动标签里
When 程序发出 OSC 9 "构建完成"
Then 不弹 toast，侧栏该会话行出现「通知」标记
When 切到该标签
Then 标记清除
```

#### Scenario: UX-34 通知内容不落盘不进日志
```gherkin
Given 应用日志开着 debug
When 程序发出一条通知
Then 日志、诊断文件、回滚文件里都没有通知正文
```

#### Scenario: UX-35 alacritty 会话没有通知
```gherkin
Given alacritty 后端的会话
When 程序发出 OSC 9 "构建完成"
Then 没有任何界面变化
```

### Feature: 进度的界面呈现

#### Scenario: UX-36 侧栏会话行显示进度
```gherkin
Given ghostty 后端的会话
When 程序发出 OSC 9;4 的 1;37
Then 侧栏该会话行显示 37%
When 程序依次发出 3、4、2;80、0
Then 依次显示不确定、暂停、错误 80%、恢复为无进度
```

#### Scenario: UX-37 进度不抢焦点
```gherkin
Given 任一会话正在输入
When 程序发出任意 OSC 9;4
Then 不弹 toast、不动焦点、不改窗口标题
```

#### Scenario: UX-38 会话结束清除进度
```gherkin
Given 会话行显示着 37%
When 该会话结束
Then 进度显示清除
```

### Feature: 命令标记导航

#### Scenario: UX-39 跳到上一个提示符
```gherkin
Given ghostty 后端的会话，shell 发过 OSC 133，历史里有三个提示符
When 按「上一个提示符」两次
Then 视口停在第二个提示符的起始行
When 再按两次
Then 停在最早的提示符，再按不动
```

#### Scenario: UX-40 下一个提示符回到最新
```gherkin
Given 视口停在最早的提示符
When 按「下一个提示符」直到越过最新的提示符
Then 回到最底部（最新输出处）
```

#### Scenario: UX-41 没有标记或备用屏时无动作
```gherkin
Given 会话没有 OSC 133 标记，或前台是全屏程序（备用屏）
When 按上一个 / 下一个提示符
Then 视口不动，也没有字节写进 PTY
```

#### Scenario: UX-42 标记随历史裁剪同步
```gherkin
Given 历史里有五个提示符
When 输出把最早两个提示符挤出滚动历史
Then 「上一个提示符」最多停在当前历史里最早的那个
```

#### Scenario: UX-43 alacritty 会话无动作
```gherkin
Given alacritty 后端的会话
When 按上一个 / 下一个提示符
Then 视口不动，也没有字节写进 PTY
```

## 场景 → 测试映射

对比度调整与路径 token 化的纯计算部分保留不依赖 UI 框架的单元测试；留白矩形/
延伸因 implementation-deferred 未保留当前 UI 测试。需要真实网格与文件系统的
用例用临时目录与真实终端模型。标注人工的项进 `manual-acceptance.md`。下表是
场景与测试模型映射；标记 deferred 的条目不作为当前 UI 验收证据；未标 crate 的
在 `crates/app`。

| 场景 | 测试 |
|---|---|
| UX-01 – UX-04 | `zoom_step_follows_settings_and_resets_to_none` / `zoom_stops_at_font_size_limits` / `zoom_is_not_persisted`（「只改焦点格」由缩放状态是每个格自己的字段保证） |
| UX-05 | `shortcut_reference_lists_zoom_and_mark_navigation`（`crates/ui`）+ 既有 `bindings_have_no_duplicate_keystroke` |
| UX-06 – UX-09 | `url_ends_at_cjk_punctuation` / `url_ends_at_box_drawing` / `url_keeps_cjk_letters_and_ascii_punctuation` / `plain_text_url_loses_trailing_punctuation`、`plain_text_url_keeps_balanced_parens`（`crates/terminal`） |
| UX-10 – UX-17 | `relative_path_links_against_the_session_cwd` / `scheme_tokens_are_not_paths`（`crates/terminal`）；`hover_cell_reports_relative_links_from_the_startup_directory` / `hovered_link_is_emitted_once_per_change_and_follows_the_directory` / `remote_sessions_get_no_relative_path_directory`（`crates/session`）；`relative_link_target_joins_the_session_cwd` |
| UX-18 – UX-24（implementation-deferred） | `contrast_is_off_by_default` / `contrast_reaches_the_configured_ratio` / `contrast_moves_the_least_distance` / `contrast_judges_only_the_color_pair` / `contrast_uses_the_composited_color`（`crates/base`，仅纯函数测试模型）；当前设置 schema 与 nsh 渲染未接入，不构成 UI 已落地证据。 |
| UX-25 – UX-31（implementation-deferred） | 当前纯 nsh Terminal 未实现 `padding_color` 与留白延伸，历史测试模型不再对应当前 UI；不计入自动化或人工验收。 |
| UX-32 – UX-35 | `notification_toasts_in_the_active_tab` / `background_notification_marks_the_sidebar_row` / `notification_text_never_reaches_logs_or_disk` / `notification_text_joins_title_and_body` / `notification_mark_follows_arrival_and_viewing`（alacritty 无事件源属结构保证） |
| UX-36 – UX-38 | `sidebar_row_shows_progress_states`（含「effects 为空 = 不抢焦点」） / `progress_badge_follows_the_reported_states` / `session_exit_clears_progress_and_notification` |
| UX-39 – UX-43 | `jump_mark_command_moves_the_viewport_through_the_worker` / `alacritty_jump_mark_command_is_a_noop_in_the_worker` / `alacritty_jump_mark_is_a_noop_through_the_session`（`crates/session`）；`ghostty_command_marks_and_navigation` / `jump_mark_without_marks_or_on_alt_screen_is_a_noop` / `marks_follow_history_trimming`（`crates/terminal`）；原 ghostty 会话级用例随 SSH 门控一同删除（ADR-079） |
| CORE-26（映射） | `every_pointer_shape_maps_to_a_cursor_style` |
| CORE-11（视图半边） | `vertical_overshoot_measures_the_distance_beyond_the_edge` |
| UX-23（性能半边） | `runbooks/perf-acceptance.md` 的本地性能用例 |
| UX-31、UX-32 | UX-31（留白接缝）implementation-deferred，不适用于当前实现；UX-32 需人工验收真实指针下 toast 与侧栏标记 |
| UX-32 – UX-43（Windows） | 人工验收须在 macOS / Linux 本地会话进行：Windows 本地会话（ConPTY）收不到这些 OSC（原 SSH 通道已随 ADR-079 移除） |

文档去向：`features.md` 的「超链接」「鼠标与选区」「终端核心事件」三节按
本篇改写；ADR-055 加相对路径修订段；ADR-064 加留白颜色修订段；ADR-015 加
ghostty 匹配边界取库结果的修订段。
