# 按键编码对照（键盘 → 终端字节）

用户按键写进 PTY 的字节形态查阅表。编码单点是共享层的
`TerminalModel::encode_key` / `encode_paste`（`crates/terminal/src/input.rs`，
ADR-003 的归属与 ADR-050 的共享层），**alacritty / ghostty 两后端共用同一套**——
差别只在前台程序经转义序列切换的终端模式，不在后端。

本文是行为口径的查阅面，不是决策记录：口径变更先改 ADR（见文末索引），再改
实现与本文。每节标注的守护测试是行为的权威定义，本文与之逐行对应；两者不一致
时以测试发现为准、停下来分析。

## 1. 到不了编码层的按键

编码层只看到活会话、网格持焦、无浮层接管时的按键。以下按键在上游就被消费
（裁决顺序见 GLOSSARY「按键优先级」）：

| 按键形态 | 去向 |
|---|---|
| 带 platform（macOS ⌘）或 function（Fn）修饰 | 应用快捷键领地，提取层丢弃，不进终端 |
| macOS ⌘ 档 / 其他平台 Ctrl+Shift 档组合 | `SHORTCUTS` 表声明的应用快捷键（退出、标签、复制粘贴、分屏等），绑定命中即被 action 消费（ADR-003）；**单独 Ctrl+字母永远不在其列**，留给终端控制字符 |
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
`kitty_disambiguate_mode_encodes_modified_editing_keys_as_csi_u`（legacy 基线段）。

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
`application_cursor_switches_navigation_keys`（双后端）。

### 3.5 翻页 / 插删 / F 键

| 键 | 无修饰 | 带修饰 |
|---|---|---|
| Insert | `CSI 2~` | `CSI 2;m~` |
| Delete | `CSI 3~` | `CSI 3;m~` |
| PageUp / PageDown | `CSI 5~` / `CSI 6~` | `CSI 5;m~` / `CSI 6;m~` |
| F1–F4 | `SS3 P`–`SS3 S`（PF 键，**不随 DECCKM 变**） | `CSI 1;m P`–`S` |
| F5–F12 | `CSI 15/17/18/19/20/21/23/24~` | `CSI n;m~` |

功能键的 Alt 并入修饰参数、**不叠 `ESC` 前缀**（`CSI` 序列再叠 `ESC` 是程序
不认识的双 `ESC` 废序列）；功能键不受 kitty disambiguate 改报（§4）。

守护测试：`function_keys_and_insert_use_xterm_encodings`、
`modified_navigation_keys_carry_the_xterm_modifier_parameter`。

### 3.6 纯 Alt+←/→ 的 meta 翻译（特例）

| 组合 | 输出 | 条件 |
|---|---|---|
| Alt+← / Alt+→ | `ESC b` / `ESC f` | 仅 legacy、纯 Alt（无 Ctrl/Shift） |

主流 shell 的默认键表只给 meta 形态绑了按词移动（zsh/bash/fish 的
`^[b`/`^[f`），修饰 CSI（`CSI 1;3D`）会被行编辑器当字面插入。Ctrl/Shift 组合
维持修饰参数（meta 表达不了 Ctrl）；kitty disambiguate 激活时不翻译（协商了
协议的程序要标准形式）。表里没有的纯 Alt 功能键（如 Alt+↑）不翻，维持
`CSI 1;3A`——其余功能键的 meta 形态是双 `ESC` 废序列，无主流绑定。
详见 ADR-031 修订与 [alt-arrow-word-motion.md](alt-arrow-word-motion.md)。

守护测试：`modified_navigation_keys_carry_the_xterm_modifier_parameter`、
`option_as_alt_reports_the_base_key_code_with_meta_prefix`。

## 4. kitty disambiguate 模式（`CSI > 1 u`）

程序经 `CSI > 1 u`（push flags）协商、`CSI < u`（pop）退出；`CSI ? u` 能力
查询由 parser 原样回显程序 push 的 flags。只实现 flag 1（disambiguate），
flag 2（release/repeat 事件）与 flag 4（alternate keys）不做（ADR-031）。
激活后，legacy 下有歧义的按键改报 CSI u；**其余维持 §3 形态**：

| 按键 | disambiguate 下的输出 | 解决的歧义 |
|---|---|---|
| Esc（带不带修饰） | `CSI 27u` / `CSI 27;m u` | 孤立 `ESC` 与转义序列开头同形 |
| Ctrl/Alt(+Shift)+文本键 | `CSI codepoint;m u`（键码取未按 Shift 的基础字符，如 Ctrl+C → `CSI 99;5u`） | 控制字节撞车（Ctrl+I 与 Tab 同为 `\t`）、`ESC` 前缀与「先 Esc 再键」无法区分 |
| ⌥ 合成字符 + Ctrl/Alt | 同上，合成字符被忽略（⌥+B → `CSI 98;3u`） | 键码是按键身份，不是合成结果 |
| 修饰+Enter | `CSI 13;m u`（如 Ctrl+Enter → `CSI 13;5u`） | legacy 下 Ctrl+Enter 与 Enter 同为 `\r` |
| 修饰+Tab | `CSI 9;m u` | 同上 |
| 修饰+Backspace | `CSI 127;m u` | 同上 |
| Ctrl/Alt+Space | `CSI 32;m u` | `NUL` / `ESC NUL` 的歧义 |

**豁免（仍走 §3 legacy 形态）**：无修饰的 Enter/Tab/Backspace（程序崩溃没来得及
pop 时 shell 里还能敲 `reset`）；无修饰与仅 Shift 的文本键（本身就是文本）；
全部功能键与光标键（§3.4/3.5 形态是协议认可的合法形态）。

守护测试：`kitty_disambiguate_mode_encodes_modified_editing_keys_as_csi_u`、
`kitty_disambiguate_mode_reports_escape_and_modified_text_keys_as_csi_u`、
`kitty_mode_reports_the_base_key_code_even_with_composed_key_char`、
`kitty_keyboard_mode_query_is_answered`、contract 场景
`kitty_keyboard_query_is_answered`（双后端）。

## 5. 粘贴

形式随 bracketed paste（`CSI ?2004 h/l`）切换：

| 模式 | 输出 |
|---|---|
| 关闭 | 内容剔除 `\r`，其余（含 `ESC`）原样透传 |
| 开启 | `CSI 200~` + 内容 + `CSI 201~` 包裹；内容中的 `ESC` **剔除**（防粘贴内容伪造控制序列），`\r` 保留由前台程序处理 |

守护测试：`paste_is_wrapped_only_when_the_program_enabled_bracketed_paste`、
contract 场景 `paste_encoding_follows_bracketed_paste_mode`（双后端）。

## 6. 口径来源索引

- ADR-003：终端渲染与输入边界（编码归属）
- ADR-031：修饰参数与 kitty 键盘协议（§2–§4 的主决策；2026-11-10 修订即 §3.6）
- ADR-032：保真补齐（F 键编码、同步输出等相邻缺口）
- ADR-033：⌥ 作为 Alt（§3.1 的 macOS 双态）
- GLOSSARY「按键优先级」：§1 的裁决顺序
- [alt-arrow-word-motion.md](alt-arrow-word-motion.md)：§3.6 的调研与各家口径
- [vt-support-matrix.md](vt-support-matrix.md)：入站方向的对照表（程序发来的序列双核心各自认什么）
- features.md「输入法」「鼠标与选区」：IME 组合与鼠标上报（不在本文范围）
