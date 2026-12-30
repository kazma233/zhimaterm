# 按键编码对照（键盘 → 终端字节）

用户按键写进 PTY 的字节形态查阅表。**ADR-078 起编码按后端分家**：ghostty
走 libghostty-vt 的 KeyEncoder / MouseEncoder / paste / focus encode（模式
由库从终端状态同步，kitty 键盘协议五 flag 与 modifyOtherKeys 全部核心原生）；
alacritty 保留一份最小编码（`crates/terminal/src/backend/alacritty.rs`，文本键、
Ctrl、Alt、DECCKM、功能键、Shift+Tab、括号粘贴、鼠标三协议）——上游
alacritty_terminal 0.26 不提供编码模块，没有它默认后端无法打字。两后端不再
被要求一致：本文按后端分列，`TerminalModel::encode_key` 等仍是 worker 的
唯一入口，内部转发各自后端。

本文是行为口径的查阅面，不是决策记录：口径变更先改 ADR（见文末索引），再改
实现与本文。每节标注的守护测试是行为的权威定义，本文与之逐行对应；两者不一致
时以测试发现为准、停下来分析。

## 1. 到不了编码层的按键

编码层只看到活会话、网格持焦、无浮层接管时的按键。以下按键在上游就被消费
（裁决顺序见 GLOSSARY「按键优先级」）：

| 按键形态 | 去向 |
|---|---|
| 带 platform（macOS ⌘）或 function（Fn）修饰 | 应用快捷键领地，提取层丢弃，不进终端 |
| macOS ⌘ 档 / 其他平台 Ctrl+Shift 档组合 | `SHORTCUTS` 表声明的应用快捷键（退出、标签、复制粘贴、分屏等），绑定命中即被 action 消费（ADR-003）；**单独 Ctrl+字母永远不在其列**，留给终端控制字符。唯一例外是 `Ctrl + /`（三平台统一）——右侧运行面板开合入口（ADR-080），它不再传给前台程序 |
| 焦点不在终端网格 | 复制/粘贴/搜索/分屏等终端上下文绑定不命中，按键归输入框或侧栏 |
| 浮层栈顶在场 / 死会话 / 连接中 | 浮层键裁决、死会话裸键（R/Esc/Enter）、连接中 Ctrl+C 依次接管，其余吞掉不进 PTY |
| IME 组合期间 | 按键归输入法，提交文本走 IME 管道（见 features.md「输入法」） |

约定：下文 `ESC` = `\x1b`，`CSI` = `ESC [`，`SS3` = `ESC O`；「无输入」指
`encode_key` 返回 `None`，不写字节。

## 2. 修饰参数

功能键与 kitty CSI u 共用的 xterm/kitty 修饰参数：`m = 1 + shift + 2·alt + 4·ctrl`。

| 修饰组合 | m | 修饰组合 | m |
|---|---|---|---|
| 无 | （省略） | Ctrl | 5 |
| Shift | 2 | Shift+Ctrl | 6 |
| Alt | 3 | Alt+Ctrl | 7 |
| Shift+Alt | 4 | Shift+Alt+Ctrl | 8 |

守护测试：`modified_navigation_keys_carry_the_xterm_modifier_parameter`。

## 3. Legacy 模式（默认）

### 3.1 文本键

| 组合 | 输出 |
|---|---|
| 无修饰 / 仅 Shift | 字符本身（Shift 已并入 `key_char`，如 `C`） |
| Alt+文本键 | `ESC` + 字符（Meta 语义，如 Alt+B → `ESC b`） |
| ⌥ 合成特殊字符（macOS，⌥ 不当 Alt，ADR-033） | 合成字符原样直发，不叠 `ESC`（如 ⌥+B → `∫`） |
| ⌥ 当 Alt 开启（ADR-033） | 基础键码 + `ESC` 前缀（如 ⌥+B → `ESC b`），程序收到的是「带 Alt 的 b」而不是 `∫` |

守护测试：`encodes_text_control_and_navigation_keys`、
`composed_special_character_is_sent_as_plain_text_by_default`、
`option_as_alt_reports_the_base_key_code_with_meta_prefix`。

### 3.2 Ctrl + 单字符 → 控制字节

| 组合 | 输出 |
|---|---|
| Ctrl+字母（a–z / A–Z） | `0x01`–`0x1A`（如 Ctrl+C → `0x03`） |
| Ctrl+`@` | `NUL`（0x00；xterm 口径的 ctrl+@） |
| Ctrl+`[` `\` `]` `^` `_` | `0x1B`–`0x1F`（Ctrl+[ 即 `ESC`） |
| Ctrl+Space | `NUL`（0x00，键名 `space` 走专门分支；emacs set-mark、tmux 前缀靠它） |
| Ctrl+数字 / 上述区间外的标点 | 无输入 |
| Ctrl+功能键表外的多字符键名 | 无输入 |

守护测试：`encodes_text_control_and_navigation_keys`、
`unencodable_control_combinations_yield_nothing`、
`backtab_and_ctrl_space_use_xterm_legacy_encodings`。

### 3.3 编辑键（Enter / Tab / Backspace / Esc）

| 组合 | 输出 | 备注 |
|---|---|---|
| Enter | `\r` | Shift+Enter 同为 `\r`（legacy 协议无法表达，与 xterm 一致） |
| Ctrl+Enter | `\r` | 同上——kitty 模式才能拆开（§4） |
| Alt+Enter | `ESC \r` | |
| Tab | `\t` | Ctrl+Tab 同为 `\t`（legacy 歧义，与 xterm 一致；Alt+Tab 见下行） |
| Shift+Tab | `CSI Z`（backtab） | fish/zsh 反向补全、fzf 反向选择；Shift 已由 `Z` 表达，不再报参数 |
| Ctrl/Alt+Shift+Tab | `CSI 1;6Z` / `CSI 1;4Z` | ctrl/alt 并入修饰参数，Alt 不叠 `ESC` |
| Alt+Tab | `ESC \t` | tab 无 Shift 不算功能键，走文本键的 Meta 前缀 |
| Backspace | `0x7f` | |
| Alt+Backspace | `ESC 0x7f` | zsh 默认的 backward-kill-word |
| Esc | `ESC` | 孤立字节，与转义序列开头同形——kitty 模式才可区分 |

守护测试：`backtab_and_ctrl_space_use_xterm_legacy_encodings`、
`alt_editing_keys_take_the_meta_prefix_and_shift_stays_inert`、
`ghostty_keys_match_legacy_forms`（ghostty 侧 legacy 形态）。随 kitty 协议
模拟退役（ADR-078），原守护 disambiguate 改报的
`kitty_disambiguate_mode_encodes_modified_editing_keys_as_csi_u`（含其
legacy 基线段）随实现一并删除。

### 3.4 光标键与 Home/End

形式随 DECCKM（应用光标模式，`CSI ?1 h/l`）切换；**带修饰时统一用 CSI 参数
形式**——SS3 无法表达修饰键：

| 组合 | 普通 | DECCKM |
|---|---|---|
| ↑↓←→ | `CSI A` / `B` / `C` / `D` | `SS3 A` / `B` / `C` / `D` |
| Home / End | `CSI H` / `CSI F` | `SS3 H` / `SS3 F` |
| 修饰+方向键 | `CSI 1;m X`（如 Ctrl+← → `CSI 1;5D`） | 同左 |
| 修饰+Home/End | `CSI 1;5H` / `CSI 1;5F` | 同左 |

`CSI 1;m D/C` 是 shell 与 TUI 的 ctrl/alt+方向键按词移动通道。

守护测试：`modified_navigation_keys_carry_the_xterm_modifier_parameter`、
`application_cursor_mode_switches_navigation_keys_to_ss3`、contract 场景
`alacritty_navigation_keys_follow_decckm` / `ghostty_navigation_keys_follow_
decckm`（分后端原样）。

### 3.5 翻页 / 插删 / F 键

| 键 | 无修饰 | 带修饰 |
|---|---|---|
| Insert | `CSI 2~` | `CSI 2;m~` |
| Delete | `CSI 3~` | `CSI 3;m~` |
| PageUp / PageDown | `CSI 5~` / `CSI 6~` | `CSI 5;m~` / `CSI 6;m~` |
| F1–F4 | `SS3 P`–`SS3 S`（PF 键，**不随 DECCKM 变**） | `CSI 1;m P`–`S` |
| F5–F12 | `CSI 15/17/18/19/20/21/23/24~` | `CSI n;m~` |

功能键的 Alt 并入修饰参数、**不叠 `ESC` 前缀**（`CSI` 序列再叠 `ESC` 是程序
不认识的双 `ESC` 废序列）；kitty 键盘协议下的按键形态按后端核心原样（§4）。

守护测试：`function_keys_and_insert_use_xterm_encodings`、
`modified_navigation_keys_carry_the_xterm_modifier_parameter`。

### 3.6 纯 Alt+←/→ 的 meta 翻译（已随 ADR-078 退役）

曾有的特例：legacy、纯 Alt（无 Ctrl/Shift）的 Alt+←/→ 翻译成 `ESC b` / `ESC f`
（ADR-031 2026-11-10 修订），为吃主流 shell 默认键表的 meta 按词移动。
ADR-078 把它判定为「在一个核心里模拟另一个终端才有的能力」的胶水并删除
（移除清单 2）：两后端的 Alt+方向键都发标准修饰序列 `CSI 1;3 D/C`，裸 shell
的按词移动回到用户键位绑定。调研与各家口径见
[alt-arrow-word-motion.md](../archive/alt-arrow-word-motion.md)（已归档，口径已被 ADR-078 取代）。

守护测试：`modified_navigation_keys_carry_the_xterm_modifier_parameter`
（断言 Alt+方向键发标准修饰序列）。

## 4. kitty 键盘协议（分后端）

**ghostty**：协议五 flag（disambiguate / 事件类型 / 备用键码 / 全部事件 /
关联文本）与 modifyOtherKeys 全部核心原生——库 KeyEncoder 每次编码从终端
状态同步（`ghostty_key_encoder_set_from_terminal`），本仓不含任何模式分支。
程序 push `CSI > N u` 后按键按 kitty 形态编码（Esc = `CSI 27 u`、带修饰带
修饰参数）；macOS 的 option_as_alt 映射为库选项 `GHOSTTY_KEY_ENCODER_OPT_
MACOS_OPTION_AS_ALT`（ADR-033 的选项点）。守护测试：
`ghostty_keys_match_legacy_forms`、`ghostty_keys_follow_the_core_for_every_
kitty_flag`、`ghostty_keys_honour_modify_other_keys`。

**alacritty**：上游不提供 kitty 协议，本仓不再模拟（ADR-078 删除清单 1/4、
CORE-32）：`Config::kitty_keyboard` 保持上游默认（false），程序查询 `CSI ? u`
无应答、push 后按键仍是 legacy 形态。曾有的 Alt+方向键 meta 翻译
（ADR-031 2026-11-10 修订）一并退役：alt+←/→ 发标准修饰序列
`CSI 1;3 D/C`（两后端一致），裸 shell 按词移动回到用户键位绑定——排障
历史见 [alt-arrow-word-motion](../archive/alt-arrow-word-motion.md)（已归档，
口径已被 ADR-078 取代）。
守护测试：contract `kitty_keyboard_protocol_follows_the_backend_core`。

## 5. 粘贴（分后端）

形式随 bracketed paste（`CSI ?2004 h/l`）切换；包裹开关两边一致，内容的
净化语义随后端：

| 模式 | 输出 |
|---|---|
| 关闭 | ghostty：库 paste encode，`\n` 转 `\r`、`\r` 原样保留（CRLF 产生两连 CR）；alacritty：内容剔除 `\r`，其余（含 `ESC`）原样透传 |
| 开启 | `CSI 200~` + 内容 + `CSI 201~` 包裹；`ESC` 处理分后端——ghostty 换成空格（库的净化语义），alacritty **剔除**（防粘贴内容伪造控制序列）；`\r` 保留由前台程序处理 |

守护测试：contract 场景 `paste_encoding_follows_the_backend_core`（分后端
原样断言）。随共享编码层退役（ADR-078），原守护共享语义的
`paste_is_wrapped_only_when_the_program_enabled_bracketed_paste` 与 contract
场景 `paste_encoding_follows_bracketed_paste_mode`（双后端一致）一并删除。

## 6. 口径来源索引

- ADR-003：终端渲染与输入边界（编码归属）
- ADR-031：修饰参数与 kitty 键盘协议（§2–§4 的主决策；2026-11-10 修订即 §3.6）
- ADR-032：保真补齐（F 键编码、同步输出等相邻缺口）
- ADR-033：⌥ 作为 Alt（§3.1 的 macOS 双态）
- GLOSSARY「按键优先级」：§1 的裁决顺序
- [alt-arrow-word-motion.md](../archive/alt-arrow-word-motion.md)：§3.6 的调研与各家口径（已归档）
- [vt-support-matrix.md](vt-support-matrix.md)：入站方向的对照表（程序发来的序列双核心各自认什么）
- features.md「输入法」「鼠标与选区」：IME 组合与鼠标上报（不在本文范围）
