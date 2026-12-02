# VT 入站词汇支持面：双后端对照

前台程序发给终端的转义序列，alacritty 与 ghostty 两个核心各自解析并认到什么
程度——排障时查「程序发了 X 为什么没反应」用。出站方向（按键/粘贴 → 字节）见
[按键编码对照](key-encoding.md)；上游社区口径见
[vt-upstream-landscape.md](vt-upstream-landscape.md)。

**证据纪律**（Otty「对照源码验证，不信文档」口径）：每行标注源码位置；行为被
本仓测试钉住的另注测试名。核不实的标「？」，不猜。

- 版本：alacritty_terminal 0.26.0 + vte 0.15.0（Cargo.lock）；libghostty-vt
  1.0.0（GHOSTTY.lock pin，内含 Ghostty 1.4.1-dev 源码）。上游升级后本表需复核。
- 源码缩写：`VA` = vte `src/ansi.rs`（alacritty 的序列分发与应答格式都在 vte），
  `PT` = alacritty_terminal `src/term/mod.rs`（Handler 实现）；`stream` /
  `stream_terminal` / `modes` / `osc` / `dcs` / `sgr` / `csi` / `apc` =
  libghostty-vt `src/terminal/` 下同名文件。本地源码树在
  `target/debug/build/ghostty-vt-sys-*/out/src`（构建产物，随 pin 更新）。
- 状态：✓ 解析且生效 · ◐ 受限（部分生效 / 默认关靠补偿 / 收下不生效） ·
  ✗ 不支持（未解析或解析即丢弃） · ？未核实

## 0. 本仓接入层对上游默认的补偿与关闭

两核心都「原样接入」（ADR-060），上游默认与本仓行为的差异全部在这一层显式做出：

| 项 | 上游默认 | 本仓 | 证据 |
|---|---|---|---|
| mode 2027 字形簇宽度 | **库默认关**（mode 表无默认、C API 空选项构造；Ghostty 应用层才默认开） | 构造显式开启——簇口径是选 ghostty 的根因 | `modes.zig:413`、`c/terminal.zig:1564`；本仓 `vt.rs:103` `set_mode_default(GRAPHEME_CLUSTER, true)` |
| Glyph APC（Ghostty 字形上传通道） | 默认关 | 构造再显式关一遍 | 绑定文档「Disabled by default」；本仓 `mod.rs:85` |
| kitty 图形协议（APC G） | vt-feature 默认开（构建选项可裁） | **构建未裁剪**（2026-11-30 实机显示确认）：核心解析并存储图像（上限显式 10 MB），画面经 `TerminalSnapshot.images` 承载（ADR-065）；Windows 本地与 WSL 会话不可用（系统自带 conhost 不转发 APC，OpenConsole 会转发；本仓未采用），见 ADR-065 修订段 3/6 | `build_options.zig:160-165`；本仓 build.rs 未传 `-Dvt-features` |
| kitty PNG 解码 | 核心不带解码器，靠进程级钩子 `ghostty_sys_set(GHOSTTY_SYS_OPT_DECODE_PNG)`；不装则 PNG 恒被拒 | 构造 ghostty 后端时经 `Once` 安装 `image` 解码回调（进程级一次，ADR-065 修订段 2） | `include/ghostty/vt/sys.h`；`Terminal.zig` 的 `kitty_image_loading_limits` 注释；本仓 `vt.rs` `install_png_decoder` |
| kitty 压缩直传 | zlib 压缩的位图直传（`f=30,o=z`）探测查询回 `EINVAL: unsupported format` | 未接入（ADR-065 传输格式未含压缩，修订段 5） | `scripts/kitty-image-probe.py` 的 `probe` 项实测（2026-11-30） |
| alacritty kitty 键盘协议 | `Config.kitty_keyboard` 默认 false（`CSI ? u` 不应答、push/pop 全 no-op） | 显式开启（ADR-031 决策 1） | `PT:363`；本仓 `alacritty.rs:96` |
| ghostty DA1 应答 | 核心默认 VT220 + ANSI 色 `?62;22c`（经 DeviceAttributes 注入） | 沿用默认（ADR-060 步骤 1b 后原样自报） | `c/terminal.zig:664-667`；本仓 `vt.rs:117` |
| ghostty 回调面 | 全部默认 NULL（不装即关闭该效果） | 只装 write_pty / bell / title / clipboard_write / render_hold；**pwd、桌面通知、进度上报不装** = 关闭 | `vt.h` 各回调文档；本仓 `vt.rs:126-134`、ADR-051 §1 |
| ghostty 回滚上限 | 默认 10,000 字节（≈1 页） | 构造传设置值（字节 + 行数两个选项） | `SCROLLBACK_MAX_BYTES` 绑定文档；本仓 `vt.rs:102` |

## 1. C0 控制字符

| 控制字符 | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| BEL | ✓ → `Event::Bell`（`VA:1302`） | ✓ → bell 效果（`stream:1658`） | 契约 `title_and_bell_are_surfaced`（🔔 角标） |
| BS / HT / CR | ✓（`VA:1298-1300`） | ✓（`stream:1659-1662`） | ghostty 制表位核心自持真实 HTS/TBC；alacritty 固定 8 列（ADR-050 §4，本仓近似收 `GridView::tab_stop` 单点） |
| LF / VT / FF | ✓ 全按 LF（`VA:1301`） | ✓ 全按 LF（`stream:1661`） | |
| SO / SI（字符集切换） | ✓（`VA:1304-1305`） | ✓（`stream:1663-1664`） | DEC 特制图映射两家都支持（`VA:1212-1251`、`stream:3113-3141`） |
| ENQ | ✗（无应答） | ◐ 效果默认空 → 不应答（`stream_terminal:1804-1813`） | 本仓不装 enquiry 效果，同「无应答」 |
| CAN / SUB | 取消进行中的序列（`VL:440-443`） | 取消任何控制串（`osc:1092-1098`） | |
| DEL (0x7F) | 忽略不显示（`PT:1064-1067`） | 忽略（`stream:1666`） | |
| C1 单字节 (0x80-9F) | ✗ 按普通文本（`VL:632-634`） | ✓ 按 ESC 等价执行（`stream:1641-1649`） | **分歧**：8 位控制只有 ghostty 认 |

## 2. ESC 序列

| 序列 | alacritty | ghostty |
|---|---|---|
| DECSC/DECRC（ESC 7/8） | ✓（`PT:1619-1632`） | ✓（`stream:3183-3202`） |
| DECALN（ESC # 8） | ✓（`PT:1141-1153`） | ✓（`stream:3204-3209`） |
| RIS（ESC c） | ✓（`PT:1835-1858`） | ✓ 全复位 + 清剪贴板授权/进度（`stream:3332-3339`） |
| IND/NEL/HTS/RI（ESC D/E/H/M） | ✓（`VA:1801-1807`） | ✓（`stream:3244-3285`） |
| DECID（ESC Z） | ✓ 回 `\?6c`（`PT:1259-1263`） | ✓ 回 DA1 同款（`stream:3327-3330`） |
| DECKPAM/PNM（ESC =/>） | ✓ APP_KEYPAD 标志（`PT:2180-2189`） | ✓（`stream:3411-3427`） |
| SS2/SS3、LS2/LS3、SPA/EPA | ✗（`VA:1820` 忽略） | ✓（`stream:3287-3427`） |
| DECSTR 软复位 | ✗ | ✓ 经 **CSI ! p**（`stream:2438-2451`） |
| 字符集指定 | ✓ G0–G3 + DEC 图形（`VA:1783-1812`） | ✓ B/A/0；三字节槽 `ESC -./` ✗（`stream:3124`） |
| 其余 | 忽略（`VA:1820`） | 忽略（`stream:3435-3439`） |

## 3. CSI：光标与屏面

基础光标/擦除/滚区（CUU/CUD/CUF/CUB/CUP/HVP/CHA/VPA/CNL/CPL/SU/SD/DECSTBM/
ED/EL/IL/DL/ICH/DCH/ECH/REP/CHT/CBT/TBC）两家都 ✓。差异行：

| 序列 | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| ED `J` | ✓ 0/1/2/3（3 清回滚，`PT:1805-1814`） | ✓ 0/1/2/3 + **`?J` 选择性擦除**、**`CSI 22 J` 滚动后擦除**（kitty 扩展，`Terminal.zig:4417`） | 契约 `alt_screen_and_clear_operations`、`scroll_region_and_line_editing` |
| EL `K` | ✓ 0/1/2（`VA:1629-1641`） | ✓ 0/1/2 + **4**（遇待折行不擦，kitty/xterm 扩展）+ `?K`（`csi.zig:16-25`） | |
| DECSCUSR（`CSI Ps SP q`） | ✓ 形状 0–6（`PT:2204-2210`） | ✓ 0–6（`stream:2495-2517`） | 契约 `cursor_shape_blink_and_visibility`（ADR-032） |
| DECSCA（`CSI Ps " q` 保护擦除） | ✗（`VA:1711` 无臂） | ✓ + ESC V/W 保护区（`stream:2520-2541`） | |
| 列插删 DECIC/DECDC（`CSI }'/~'`） | ✗ | ✓（`stream:2897-2951`） | |
| DECSLRM（`CSI s` + mode 69） | `CSI s` = 保存光标（`VA:1737`） | ✓ 左右边距（mode 69 门控，`stream:2601-2612`） | |
| DECSASD（`CSI } $` 状态行区） | ✗ | ✓ 主/状态屏切换（`stream:2887-2932`） | |
| 标题栈 22/23 t | ✓ 深度 4096（`PT:2235-2256`） | ◐ 解析但**故意 no-op**（`stream_terminal:820-822`） | **分歧**：ghostty 侧标题回退无栈 |
| 制表位 DECSTBT（`CSI ?5 W`） | ◐ vte 解析、Handler 不覆写 → 忽略（`VA:616`） | ✓ 重置制表位（`stream:2082-2087`） | 两家都**不外露制表位表**，本仓按 8 列近似（ADR-050 §4） |
| HPB/VPB | ✗ | ？（探查未覆盖） | |

## 4. SGR

| 代码 | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| 1/2/3/7/8/9 与 22–29 复位 | ✓（`VA:1834-1856`） | ✓（`sgr.zig:247-326`） | 契约 `text_attributes_reach_the_snapshot`、`inverse_and_dim_apply_to_cells` |
| 4 + 4:0–4:5 下划线族 | ✓ 全（`VA:1838-1843`） | ✓ 全；未知 4:x 当单下划线（`sgr.zig:255-299`） | 契约 `underline_styles_and_color_are_distinguished` |
| 5/6 闪烁 | ✗ 解析即丢（无 BLINK 标志，`PT:1927-1929`） | ◐ 核心存属性，闪烁渲染归嵌入层 | 两后端可见效果同为无（本仓画面不渲染文字闪烁） |
| **21** | **取消粗体**（xterm 口径，`VA:1849`） | **双下划线**（`sgr.zig:312`） | **分歧**，ADR-050 §4 分歧表在案（termwiz 退役后无修齐层） |
| 38/48/58 颜色（256/真彩、分号+冒号形） | ✓ 冒号形含色彩空间参数（`VA:1921-1927`） | ✓ 同（`sgr.zig:332-424`） | 契约 `prints_text_and_sgr_colors` |
| 53/55 上划线 | ✗ | ✓ 属性存（`sgr.zig:396-397`） | 本仓快照无上划线承载 → 可见效果无 |
| 58/59 下划线颜色 | ✓（`VA:1885-1892`） | ✓（`sgr.zig:399-426`） | |
| 冒号子参数滥收 | 仅 4/38/48/58 接受冒号 | 同左；其余冒号序列整体当 unknown 消费（`sgr.zig:221-243`） | |

## 5. DEC 私有模式（DECSET/DECRST）

| 模式 | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| 1 DECCKM | ✓（`PT:1952`） | ✓（`modes.zig:375`） | 契约 `application_cursor_switches_navigation_keys`（双后端） |
| 3 DECCOLM | ◐ 清屏清滚区、**不换列宽**（注释 `PT:796`） | ◐ deccolm 动作；换列宽的 40 号开关是 no-op（`modes.zig:385`） | 两家实际口径一致 |
| 6 DECOM / 7 DECAWM / 25 光标可见 | ✓ | ✓（7/25 默认 ●，`modes.zig:380/384`） | |
| 12 光标闪烁 | ✓ + 事件（`PT:1987-1991`） | ◐ 存标志，语义归渲染层 | ADR-032 光标闪烁 |
| 47 / 1047 / 1048 / 1049 备用屏 | ✗ / ✗ / ✗ / ✓（`PT:1946-1950`） | ✓ 全（`modes.zig:387-410`） | 契约 `alt_screen_and_clear_operations` |
| 9 X10 鼠标 | ✗ | ✓（`modes.zig:382`） | |
| 1000/1002/1003 鼠标上报 | ✓ 互斥清其他（`PT:1954-1968`） | ✓（`stream_terminal:2063-2090`） | 契约 `mouse_gestures_are_reported_only_when_the_program_asked` |
| 1004 焦点上报 | ✓（`PT:1969`） | ✓ 存标志（`modes.zig:398`） | 契约 `focus_is_reported_only_when_asked` |
| 1005 / 1006 / 1015 / 1016 鼠标编码 | ✓ / ✓ / ✗ / ✗（`PT:1972-1979`） | ✓ 全四种（`modes.zig:399-403`） | 契约 `sgr_mouse_reporting_uses_decimal_coordinates`、`utf8_mouse_encoding_sends_coordinates_as_codepoints` |
| 1007 备用屏滚轮 | ✓ 默认 ●（`PT:1980`） | ✓ 默认 ●（`modes.zig:401`） | 契约 `alternate_scroll_turns_the_wheel_into_arrows` |
| 2004 括号粘贴 | ✓（`PT:1970`） | ✓（`modes.zig:411`） | 契约 `paste_encoding_follows_bracketed_paste_mode`（双后端） |
| 2026 同步输出 | ✓ **vte 内部缓冲** 150ms 超时、只认精确字节串（`VA:405-417`） | ✓ 核心**即时生效**，本仓渲染端定格等价（`stream_terminal:2009-2014`；ADR-051 §2） | 契约 `synchronized_output_buffers_until_esu_or_stop` |
| **2027 字形簇** | ✗（Unknown 丢弃，`PT:1937-1940`） | ✓ 但**库默认关**，本仓构造开启（§0） | 簇宽度唯一承载（ADR-060 终态：ghostty 单腿） |
| 2031 配色方案上报 | ✗ | ◐ 存标志，上报语义归嵌入层（`modes.zig:414`） | 本仓无此功能面 |
| 2048 带内 resize | ✗ | ◐ 开启即主动上报尺寸（`stream_terminal:1886-1895`），本仓未消费 | |
| 2033 可见性 / 5522 kitty 粘贴事件 | ✗ | ◐（5522 无剪贴板读效果时 DECRQM 报 not_recognized，`stream_terminal:1937-1943`） | 本仓未消费 |
| 1035/1036/1039/45/1045/66/67 等 | ✗ | ✓（多数服务 ghostty 自家按键编码器，本仓不用它） | 本仓按键编码在共享层，见 key-encoding.md |
| XTSAVE/XTRESTORE（`CSI ? Ps s/r`） | ✗ | ✓（`stream:2573-2626`） | |
| 其余编号 | 丢弃带日志（`PT:1937-1940`） | 丢弃带日志（`stream:2275`） | |

## 6. 查询与应答（应答字节由各核心原样产生，ADR-060 步骤 1c 后不修齐）

| 查询 | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| DA1（`CSI c`） | `\?6c`（VT102 固定，`PT:1257-1263`） | `\?62;22c`（VT220+ANSI 色，`device_attributes.zig:70`） | **分歧**：程序按 DA1 分支能力的差异显形（ADR-060 步骤 1b）；契约 `device_queries_are_answered` 分后端断言 |
| DA2（`CSI > c`） | `\>0;2600;1c`（带自身版本号，`PT:1264-1269`） | `\>1;0;0c`（`device_attributes.zig:91`） | 契约不锁（ADR-051） |
| DA3（`CSI = c`） | ✗ 不应答（`PT:1270`） | ✓ `DCS !\|` + 8 位十六进制（`device_attributes.zig:112`） | |
| DSR 5 / CPR 6 | ✓ `\?0n` / `{行};{列}R`（`PT:1332-1343`） | ✓ 同 + **DECXCPR `CSI ?6n`**（`device_status.zig:117`） | 契约 `device_queries_are_answered` |
| DECRQM | ✓ 有限集：ANSI 4/20；私有 1,3(恒不支持),6,7,12,25,1000-1007,1042,1049,2004；2026 恒报 Reset；未知报 0（`PT:2046-2095`） | ✓ 全模式表 + 状态 0–4（含 permanently_set/reset）（`modes.zig:311-316`） | |
| DECRQSS（`DCS $ q`） | ✗ 无 DCS 处理（`VA:1311-1326`） | ✓ SGR 快照/DECSTBM/DECSLRM/DECSCUSR（`dcs.zig:181-197`） | |
| XTGETTCAP（`DCS + q`） | ✗ | ✓ ~270 项 terminfo 能力；**未知键不答**（`stream_terminal:874`） | ghostty 血统白赚的一块 |
| XTVERSION（`CSI > q`） | ✗（`VA:1711` 只匹配 SP 中间字节） | ✓ 默认串 `libghostty`（`stream_terminal:1815-1825`） | |
| kitty 键盘 `CSI ? u` / `> u` / `< u` | 默认**全部 no-op / 不应答**，`kitty_keyboard=true` 后 ✓ 5 位 flags、栈深 4096（`PT:1275-1329`） | ✓ 栈顶 flags 应答（默认 0）、push/pop/set 8 层（`stream:2754-2808`） | 契约 `kitty_keyboard_query_is_answered`（双后端）；本仓只实现 flag 1（ADR-031） |
| CSI 14 / 16 / 18 t | ✓ 14t/18t（14t 经 `TextAreaSizeRequest` 由本仓 worker 拼装，`PT:2259-2271`） | ✓ 14/16/18/19t（14t 需装 size 效果，本仓 worker 随 Resize 记账喂入；ADR-051 §2） | 契约 `device_queries_are_answered` |
| CSI 21 t（标题上报） | ✗ | ◐ 默认关（`title_report=false`，`stream_terminal:69`） | |
| OSC 4/10/11/12 颜色查询 | ✓ **结尾符镜像查询**（BEL 问 BEL 答，`PT:1678-1685`） | ✓ 同样**镜像**（`osc.zig:326-340`） | ADR-051 §2.1 曾统一为固定 ST，ADR-060 步骤 1c 实测纠正为各自原样；契约 `color_queries_report_the_active_slot` |
| 主题默认色推入 | 不需要（上游自带默认） | 必须：不推 `set_theme_defaults` 则核心的 10/11/12 查询直接跳过不答（ADR-051 §2.1 复核） | 本仓 `set_theme_defaults` 留任 |

## 7. OSC

| OSC | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| 0 / 2 标题 | ✓ → Title / **ResetTitle** 事件（`VA:1350-1363`） | ✓ → Title；**无 reset 事件**（`stream_terminal:1897-1912`） | **分歧**（ADR-051 §3）：ghostty 侧标题复位语义丢弃 |
| 4 调色板 set/query + 104 复位 | ✓（`PT:1662-1701`） | ✓ 含 105、110–119（`stream_terminal:2101-2221`） | 契约 `color_queries_report_the_active_slot` |
| 7 cwd | ✗（`VA:1523`） | ✓ 存储上报（`stream_terminal:1914-1932`） | **本仓不装 pwd 回调** → 实际丢弃（侧栏标题只吃 OSC 0/2，ADR-053） |
| 8 超链接 | ✓ 存进 cell（`VA:1393-1419`） | ✓（`stream_terminal:755-756`） | 契约 `hyperlinks_reach_the_snapshot` |
| 9 通知 / 9;4 进度 / 9;9 cwd / 9;12 提示标记 | ✗ | ✓ 解析 → 效果回调（`osc9.zig`） | **本仓通知/进度回调不装** → 实际丢弃 |
| 10/11/12 动态色 | ✓ set/query/110-112 复位（`VA:1422-1453`） | ✓ 同 + 13–19 收下不存（`stream_terminal:2128-2158`） | |
| 22 鼠标指针形状 | ◐ 解析、默认 no-op（`VA:704-705`） | ✓ CSS 名（`stream:3019-3032`） | alacritty 的指针切换走模式变化事件（`MouseCursorDirty`） |
| 50 光标形状 | ✓（`PT:2213-2218`） | ？ | |
| 52 剪贴板 | ✓ 默认 OnlyCopy：写放行、读拒绝（`PT:372-384`） | ✓ 效果门控；读需授权（`stream_terminal:1017-1174`） | 契约 `osc52_allows_copy_and_denies_paste`（ADR-002 策略） |
| 133 shell 集成 | ✗ | ✓ 存语义提示符标记（`stream_terminal:925-978`） | 本仓无语义提示符功能面 → 实际丢弃 |
| 777 rxvt notify / 1337 iTerm2 | ✗ | 777 仅 notify ✓；1337 仅 `Copy`/`CurrentDir` ✓、其余 36 键收下丢弃（`iterm2.zig:167-176`） | |
| 5522 kitty 剪贴板 | ✗ | ✓ 带授权体系（`stream_terminal:1177-1676`） | 本仓剪贴板走 52 归一化回调 |
| 7501 程序状态 | ✗ | ✓（`stream_terminal:984-1010`） | 本仓无消费 |
| OSC 参数上限 | 16 参数 / 1024 字节（`VL:45-46`） | 标题 1024 字节、cwd 4096 字节截断 | 超长标题截断是正常行为 |

## 8. DCS / APC / PM / SOS

| 流 | alacritty | ghostty | 本仓要点 |
|---|---|---|---|
| DCS | **整体 ✗**（hook/put/unhook 全 no-op，`VA:1311-1326`） | ✓ XTGETTCAP / DECRQSS；sixel **✗ 无解析器**（`dcs.zig:36-39`）；tmux 控制模式需 oniguruma 构建、本仓未启用 | |
| APC | ✗（消费不分发，`VL:359`）——**kitty 图形协议无** | kitty 图形 ✓（构建特性默认开，本仓未裁）；Glyph APC 默认关 + 本仓显式关 | 图像经 `TerminalSnapshot.images` 进画面，PNG 经进程级解码钩子（ADR-065）；Windows 本地/WSL 会话的发图序列被系统自带 conhost 丢弃（OpenConsole 会转发，本仓未采用）——修订段 3/6 |
| PM / SOS | ✗ | ✗（走 APC 同管线、无人识别，`stream:1081-1104`） | |

## 9. 上游怪癖与缺陷记录（排障备用）

- **alacritty**：ANSI LNM(20) 存了标志、DECRQM 也应答，但对 LF **实际无效**——
  vte 0.15 的 `Handler::newline` 无调用点（`VA:565`/`PT:1470-1476`）；kitty 键盘
  push 栈溢出时误删 **title 栈**（`PT:1295-1301`）；DECCOLM(3) 清屏但不换列宽；
  SGR 25 无对应标志。
- **ghostty**：标题栈 22/23 t 故意 no-op；XTGETTCAP 未知键**不回**（而非回空值）；
  OSC 5/13-19 收下不存不答；DECSSDT 有枚举无分发；CSI 21 t / DECRQCRA 默认关；
  XTSAVE/XTRESTORE 深度行为未核。
- **vte 解析器**（alacritty 侧）：CSI 参数 32 个、中间字节 2 个上限，超出整序列
  丢弃；OSC 超 16 参数进 ignoring。

## 10. 本仓语义层消费面

核心模式只有进了中性层 `TermModes` 才被共享层使用：DECCKM、备用屏、
bracketed paste、焦点上报、鼠标 1000/1002/1003、SGR/UTF-8 鼠标、1007、
kitty disambiguate。**不进中性层**（核心自持、本仓不消费）：2026（两后端各自
机制达成同一可见语义，ADR-051 §2）、2027（ghostty 内部宽度口径）、
2031/2033/2048/5522、ghostty 的 66/67/1035/1036/1039（它自家按键编码器用，
本仓编码在共享层）。后端专属能力要进画面必须是 `TerminalSnapshot` 契约的显式
扩展（ADR-050）。

## 11. 维护与待办

- 上游升级（alacritty_terminal / GHOSTTY.lock pin）后复核本表；行为变更先改
  ADR，再改实现与本表；测试钉住的行为以测试为准。
- **待复核**（本表编制中发现的口径出入，行为修正需另行决策）：
  1. ADR-051「libghostty-vt 默认开启 mode 2027」对 **库 1.0.0 不成立**（默认
     关，Ghostty 应用层才默认开）——本仓行为正确（构造显式开启），但该 ADR
     前提句与 `vt-upstream-landscape.md` 的「ghostty 默认开启」表述需按库/应用
     两层改写。
  2. ADR-051「构造即关 glyph（kitty graphics）协议……不分配图像对象」把两件事
     合一了：Glyph APC 确实关闭（且默认即关）；**kitty 图形 G 协议本仓构建未
     裁剪**，核心解析并分配图像对象（≤10 MB）。方向已定：图像支持由独立工作
     承接（终端核心已按支持路径在收图，画面承载随该工作落地）；届时同步复核
     本表 §0/§7/§8 的图形相关行与 ADR-051 §1 的混写。**不要**按构建开关
     `-Dvt-features=-kitty_graphics` 裁剪——会拆掉在建支持的输入端。
     2026-11-30 已复核：ADR-065 落地画面承载，ADR-051 §1 已加修订，本表
     §0/§8 的图像行已同步；「不要裁剪」的结论保留。
- 参考：GLOSSARY「查询应答」「按键优先级」；ADR-050 §4 / ADR-051 §3 分歧表
  （记录的是本仓有意不修齐的差异，与本表的事实清单互补）；
  [key-encoding.md](key-encoding.md)（出站方向）。
