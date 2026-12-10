# 聚合待办（唯一入口）

本文件聚合 zhimaterm 全部待办：功能池、人工验收、平台验证、技术债、明确不做/后置。
新待办先入此处再排期；完成的条目直接删除（细节文档如需留档自行维护，不在此重复勾选）。
建立于 2026-10-21。此前待办分散于 platform-verification、manual-acceptance、
perf-acceptance §5、mobaxterm-gap-and-priorities，现以本文件为唯一入口。

## UI 迁移到 nsh 后的补齐项（ADR-072/073）

- 侧栏与 GPUI 基线差距同步已由 ADR-074 实现收口（响铃、点击焦点、列表
  键盘导航、右键锚定菜单、拖拽视觉、段徽标、SSH 曲线、SFTP 键盘、来源副
  行撤除、`~` 缩写）：无头测试 `tests/sidebar_parity.rs` 守过滤空态/右键
  菜单/拖拽换位三类，键盘流与 SFTP 徽点按已知限制走人工验收；逐项对照
  清单见 [侧栏对齐方案](sidebar-parity-plan.md)。
- 跨平台实机：Windows 已跑 `cargo check --workspace --all-targets`、
  clippy 与 `cargo test --workspace`（本地 PowerShell e2e 的 6 例既有环境
  失败见「平台验证」）；Linux 仍缺实机 check 与窗口冒烟。
- WSL：管理页已于 ADR-073 修订补齐 GPUI 基线全量（列表/行主体开会话/
  设默认/终止/设置（wsl.conf GUI + `--manage`）/删除/全部关闭/强制关闭/
  更新/刷新/版本两行/新增 WSL 在线安装；忙碌禁用、页内确认条与横幅）。
  剩余仅实机人工验收：装新分发版全程（含自定义用户名）、改 wsl.conf
  保存后终止重开生效、移动/resize、零分发版时新增入口可达。
- SFTP：重命名、覆盖确认、目录上传/下载已接回；覆盖上传的原子提交仍受
  vendored libssh2 限制（见「明确不做 / 后置」）。
- 端口转发：运行中浮层的新增/删除与「保存到连接」回写已接回；连接表单的
  离线规则编辑已接回；本地进程行已补 PID 与命令行/路径副行。（2026-12-10
  核对：本条原先写的「运行段仍缺 30 槽迷你曲线与独立端口详情」过时——SSH
  曲线已随 ADR-074 §6 落地，「独立端口详情」在 GPUI 基线里不存在，端口行
  点开详情是本地探针的进程详情卡，nsh 已有。）
- 终端保真：块元素几何、URL 悬停/点击、光标形状/闪烁、回看标记、Kitty
  图像三层近似已接回；文件路径链接、块光标文字反相、BelowText 背景抑制、
  严格图像 z 序/32 MB 预算、下划线种类/颜色仍受 nsh 文本渲染能力限制。
- 终端输入：Kitty CSI u、Option-as-Alt、焦点上报已由 `terminal_input`
  接管；reserved 键、非 US 布局的 `key_char`、粘贴 ESC 清洗仍待上游钩子。
- 设置模态：字体/Shell/编辑器候选下拉已恢复，浮层底色与行内边距、说明
  悬停卡、macOS 限定的 ⌥ 开关、Windows 的 PowerShell 工作目录同步、回滚
  目录点击打开、「恢复本页默认」与「应用」的脏标记/应用后基线推进已接回；
  界面字体与界面字号已生效（字号只缩放文字，控件尺寸/间距不跟随）；OpenType
  特性串仍只保存不渲染——nsh 0.9 的文本样式已暴露特性入口，但 `Terminal`
  组件仍无特性字段（核实记录见 ADR-072 修订段 2026-12-10），等上游。
- 人工交互：nsh 窗口的 IME、鼠标上报、选择复制、链接点击与快捷键需真机
  过一遍（本机自动化无辅助功能权限）。
- 键盘焦点环（决策待定，2026-12-10）：核实确认 nsh 的 `on_press` 不隐含
  focusable——全仓手搓按钮（按钮/行/分段/下拉触发器）Tab 不可达、无焦点
  环；nsh 有现成的 focus-visible 机制（`focus-visible:` 类 + Return/Space
  激活焦点控件）。选项：(a) widget 层全部可交互组件补 `.focusable(true)`
  加焦点环类（Tab 导航全 app 可用，改动集中在 widgets.rs）；(b) 维持现状
  （桌面终端以鼠标 + 快捷键为主，终端格本身可聚焦）。待拍板后实施。

## 待人工验收（合成输入进不了 gpui 窗口）

具体步骤见 `manual-acceptance.md`（该文件全空后删除）：

- Windows cwd 恢复、新开格不恢复旧输出、probe argv/可执行路径三项（2026-10-22 小节）。
- 探针结束进程（2026-10-28 小节，ADR-028 修订；macOS 已实机验收通过，
  Linux/Windows 剩余两端各验一遍，无机器时可跳过——类型已交叉 check）。
- 自动重连倒计时逐秒递减（2026-10-29 小节）。
- 侧栏会话行重命名（2026-10-27 小节，ADR-047）。
- 连接弹窗列表优先与连接名称（2026-10-27 小节，ADR-048）。
- 输入即保存与钥匙串读取时机（2026-10-29 小节，ADR-018/048 修订）。
- 连接期密码回退（2026-10-29 小节，ADR-018/048 修订）。
- 询问门与身份随行（2026-10-29 小节，ADR-018 修订补记；键盘交互-only 形态
  优先真机验收，测试容器改制只作降级路径）。
- 窗口顶栏与侧栏动作行（2026-11-16 小节，ADR-057 及修订）：macOS 全套
  （红绿灯留位、拖拽/双击、搜索过滤、图标入口、几何往返、全屏切换）；
  Windows/Linux 实机验证与冒烟步骤见小节。
- 终端搜索条位置（2026-11-16 小节，ADR-015 修订）：右上角浮动条的人工
  验收（不挤占网格、增量搜索与 Esc 语义不变）。
- 左栏三段与内联提示（2026-12-03 小节，ADR-067）：Windows 实机已用隔离
  `ZHIMATERM_CONFIG_DIR` + 自建 WSL sshd 走通分段点击/快捷键、信任与密码
  内联提示、运行监控、SFTP 浏览/新建/删除/历史圆点/历史模态、复制 toast、
  断线自动重连与关闭按钮、656×400 最小窗口；剩余仅 SFTP 原生选择器上传/
  下载与 toast 自动消失的逐秒观察。
- 2026-11-17 批次（ADR-058/059，ADR-015/023/055 修订）：格右上角动作
  图标行（三个图标动作生效、满 8 格拆分钮禁用、tooltip 与 hover；点哪格
  拆哪格、搜索开在本格）；搜索条与转发卡片下移后不与动作行重叠；右键
  菜单只剩两个拆分项；设置模态「打开设置文件」按钮（动作区与冻结横幅
  两处）在配置的编辑器里打开 settings.json；打开设置模态重读盘上值
  （手改 settings.json 后预填可见、应用不覆盖外部改动；修好坏文件后
  冻结解除）；连字开关即时生效（Fira Code 看 `->`）、字体特性非法输入
  报错、合法输入（如 `zero 1`）应用后生效。
  已验证部分：图标行在 macOS 实机渲染正确（三个图标形状与位置）；
  「打开设置文件」按钮与连字开关的存在/点击由渲染级测试守住
  （`the_settings_modal_renders_the_new_controls_and_the_open_file_button`）。
  连字成形的实测结论（2026-11-17，ADR-059 已知限制段）：macOS CoreText
  整形对 calt 完全不应用（默认与显式 calt=1 都逐字符），连字开关在
  macOS 两态同显——上游/平台限制，非设置实现缺陷；连字测试方法：字形
  数判据（`->` 成形 = 1 字形，逐字符 = 2 字形），生产侧经网格绘制探针
  或独立 CTLine 实验取证（`cargo test` 环境 gpui 字体枚举为空，整形
  无法在单测里验证）。
  未验证：Windows（DirectWrite）与 Linux 上连字开关/字体特性是否有
  可见效果，待实机验证——方法同上（字形数判据）；tooltip 文案、满格
  禁用态的实机观感需真人过一遍。
  2026-11-25 更新：格右上角动作行与终端右键菜单已由 ADR-063 退役，
  本批次中动作行/右键菜单相关的验收项作废；搜索条与转发卡片回到右上角
  8px，右键改为转发前台程序。
- 分屏焦点描边与网格留白（2026-11-25，ADR-064）：多格切焦点时 2px 描边
  跟随且框住整格（含停靠面板与状态底栏）、单格不显示；网格四周 6px 留白
  在单格/分屏/SFTP 与状态底栏在场时不遮挡文字；切焦点不触发 PTY 重排；
  点击留白只聚焦；回看标记在左侧留白内、颜色随主题 accent（明度偏一档）、
  沿实际滚动方向 10 行渐隐拖尾，停止滚动 1s 内整体淡出消失。
- kitty 图像协议静态图（2026-11-29，ADR-065，ghostty 后端）——2026-11-30
  Windows 实机验收过半（SSH 会话 + 自写发射器替代未安装的 `chafa`/`timg`，
  记录见 platform-verification）。已过：RGB 直传看图（色彩/位置/尺寸）、
  缺省动作仅传输不显示、滚出视口消失与回看重绘、`vim`/`top` 零回归、
  备用屏隔离与退出恢复、动图停在首帧不闪不崩、alacritty 后端静默忽略。
  验收暴露的两处缺口（启动格像素、PNG 解码钩子）当日已修（ADR-065 修订段
  1/2）。剩余待真人过（步骤见
  `manual-acceptance.md` 2026-11-30 小节；Windows 上必须走 SSH 会话）：
  `chafa`/`timg` 实机口径；分层 z 序、裁剪矩形、分块大图、删除命令的
  画面级效果（模型层已并入契约测试）；应用内 WSL 会话确认只有文本；
  macOS/Linux 实机。
- PowerShell 下「cd 后退出」的目录恢复：ADR-070 已提供默认开启的会话级
  OSC 7 prompt 包装（不改 `$PROFILE`）；待 Windows 实机用 PowerShell 5.1/7
  验收开启/关闭两种状态。
- Agent 会话恢复（ADR-069）：Pi 1.7+ 发一条消息后退出应用 → 重启 →
  网格下方出现恢复提示 → 点「恢复」回到原会话；点「忽略」后记录删除；
  带 `-t read` 等自定义限制参数的 Pi 不提供自动恢复；关闭设置后目录清空。
  三平台各过一遍（Windows 还需确认 `OSC7577_TOKEN` 经 ConPTY 继承）。
  2026-12-05：Claude Code/Codex/Grok/OpenCode 的显式安装 hook 通道已落地
  （独立 `agent-hooks` 状态、helper、设置页逐工具安装/卸载），恢复用基础
  resume 模板；7577 与 hook 按 `captured_at` 取新、时间相同 7577 优先，hook
  SessionEnd 不要求 cwd。人工验收待过：四工具各跑一次安装/重启提示/忽略/
  卸载，Codex 额外确认 `/hooks` 信任步骤；同格旧 Pi + 新 Claude 的取新规则、
  卸载后不再提示、Unix 配置 mode 保持。实测载荷见
  `docs/context/agent-hooks-experiment.md`。

## 平台验证

- 2026-12-09（nsh 0.9.0 升级 + WSL 设置读取修复）：`cargo check/clippy
  --workspace --all-targets`（0 warning）与 `cargo test --workspace` 全过
  （session 本地 PowerShell e2e 既有环境失败除外）。迁移点：剪贴板 API
  更名、无头测试拒绝穿透遮罩的按压（app 冒烟先收主题下拉）。WSL 分发版
  设置读不出 `/etc/wsl.conf` 的根因是任务在按压处理器的作用域里 spawn、
  切子视图销毁 owner 连带取消任务；全模态后台任务改挂组件作用域
  （`Owner::current` + `owner.run(spawn)`，nsh-base 组件同款模式）。
  待人工：实机复验设置读取（本机 dev 冷启动 `wsl -d dev` 约 11 秒）、
  `nsh` CLI 升到 0.9.0、`nsh-platform-*` 未开 `webp` 特性下 kitty 图像
  实机确认、Linux/macOS 侧交叉验证。
- 2026-12-09（Windows，ADR-073 对齐批次）：`cargo check --workspace
  --all-targets`、`cargo clippy --workspace --all-targets`（0 warning）与
  `cargo test --workspace` 已跑；`zhimaterm-session` 的本地 PowerShell
  e2e 6–11 例（sessions_keep_independent_state、
  pointer_shape_follows_mouse_reporting、
  search_reaches_scrollback_and_reports_highlight_in_frames、
  scroll_uses_history_and_user_input_returns_to_output、
  double_click_selects_the_word_under_the_pointer、
  selection_copy_round_trips_through_the_worker、
  local_scrollback_is_restored_by_the_next_session 等）仍因既有 PowerShell
  行编辑时序失败，名单随运行负载波动，与 ADR-073 无关。WSL 管理页与从管理页
  连接 `dev` 的实机冒烟通过：摘要/列表/按钮无空白区，连接后侧栏会话行与
  终端提示符正常。设置页的下拉浮层底色、说明悬停卡、Windows PowerShell
  开关、回滚目录路径与「恢复本页默认」按钮也在 Windows 实机冒烟通过。
  Linux 与 macOS 实机待复验。
- macOS 手工冒烟：键位惯例、菜单、字体回退、探针面板实机显示（libproc 修复后
  需重启应用确认；lsof unverified）。
- Linux 侧只记录过 `cargo check --all-targets`（2026-10-18），`cargo test` 与 perf
  套件在 Linux 的运行记录缺失（unverified）。2026-10-21 批次起的新 `#[cfg]` 分叉
  （ConPTY cwd 覆盖、`LocalShell::Program` 的 Windows 启动分支、WSL 格持久化恢复、
  2026-10-22 的 peb/probe 改动）Windows 侧已随当日 `cargo check --all-targets` +
  `cargo test` 全量验证；Linux 侧仍缺一次同款验证（本机 Linux 交叉 check 卡在
  wayland 系统依赖）。
- 2026-10-22 技术债批次（settings 测试 fixture 按平台取路径、known_hosts 文件锁
  与原子写，详见 ADR-002 落盘串行化段）macOS 已全量 `cargo test`（326 过 0 挂）；
  含 `#[cfg]` 分叉与 std 文件锁，Windows 待实机 `cargo check --all-targets` +
  `cargo test`——此前失败的 5 个 settings 用例应转绿，known_hosts 的 4 个新用例
  （合并、幂等、锁互斥 ×1 + forget 原有 2 个）应同过。
- 2026-10-23 之后的批次（连接弹窗列表优先、侧栏重命名、探针结束进程与详情弹层、
  连接期密码询问全链路、gpui-pre 0.3.10 升级）只在本机（macOS）验证过；
  Windows/Linux 无实机记录（Windows 侧编译门控 unverified）。
- 2026-12-03 ADR-067 收尾：Windows 实机 `cargo test --workspace` 中
  app/base/local/recording 全过；`zhimaterm-session` 的 5 个本地 shell e2e
  （double_click_selection、pointer_shape、selection_copy、sessions_keep、
  local_scrollback）在干净 HEAD 上同样失败（PowerShell 下 `printf` 用例不走
  本地 shell 命令语义），属既有平台环境问题，与本次布局改动无关。
- 窗口顶栏（ADR-057，2026-11-16）：macOS 全量收尾检查通过；Windows/Linux
  分支（caption 按钮、Client 装饰请求与按钮渲染）是同源 gpui API 的统一代码，
  rustc/clippy 在 macOS 侧已过，但两平台均未编译与实机验证——待 Windows/
  Linux 桌面各跑一遍 `cargo check --all-targets` + 冒烟（步骤见
  `manual-acceptance.md` 窗口顶栏小节）。Linux CSD 的阴影/圆角精修
  （`set_client_inset`/`set_client_corner_radii`）后置。
- 遗留（2026-11-16 发现，先于顶栏批次存在）：`wsl::tests::wsl2_size_reads_ext4_vhdx`
  与 `wsl1_size_sums_directory` 在 macOS 上失败（干净 main 同样失败，
  stash 对照确证；WSL 批次应只在 Windows 验证过）；`install_args` 的
  dead_code 警告已随本次补 `#[cfg(windows)]` 门。两个失败用例需要 WSL
  批次的作者在 Windows 上复核门控或修断言。
- CI 三平台 matrix：暂缓（见「明确不管/后置」）。
- ADR-060 步骤 2/3 剩余（2026-11-21）：ghostty 后端在 **Linux** 的真实使用
  验证（表格对齐、TUI、IME、SSH 长尾；Windows 已于同日实机过探针三内核
  对照，见 platform-verification）；验证通过后把默认后端从 alacritty 切到
  ghostty（切默认是单独决策，需先更新 ADR-060 再动行为）。
- 2026-11-30/12-01（Windows，kitty 图像验收批次）：清理诊断代码并修缺口后
  `cargo fmt` 通过、clippy（含 bindgen-tool 目标）0 warning；`cargo test
  --workspace` 中 `zhimaterm-session` 的本地 PowerShell `session_e2e` 失败
  6 例：`sessions_keep_independent_state`、
  `pointer_shape_follows_mouse_reporting`、
  `runtime_switch_pauses_and_resumes_without_backfill`、
  `double_click_selects_the_word_under_the_pointer`、
  `selection_copy_round_trips_through_the_worker`、
  `local_scrollback_is_restored_by_the_next_session`。根因已查清（详述见
  `manual-acceptance.md`「Windows 实机测试的相邻问题」）：上一条命令的输出
  出现后约 10–30ms 内送入的回车被 Windows PowerShell 的行编辑器丢弃；与本仓
  代码无关，`--test-threads=1` 仍失败。待定用例如何适配（键入下一条前等
  提示符就绪）。

## 功能池 P2 剩余

Zmodem（rz/sz）、GBK/编码切换、X11 转发、chmod/属主编辑、传输限速/断点续传/并行、
会话分组、密钥生成器、快捷键自定义/多窗口；另有兼容性小项：小键盘
APP_KEYPAD 编码（GPUI 不区分小键盘按键，缺能力；自 alacritty-lessons 调研
归档时移入）。（手动重命名已于 2026-10-27 落地，ADR-047。）
（背景与排序见 `mobaxterm-gap-and-priorities.md` §3 P2。）

## 技术债

- Windows 本地与 WSL 会话不显示图像：根因是**系统自带的 conhost 不转发 APC**
  （本仓直接链 kernel32 的 `CreatePseudoConsole`），不是 ConPTY 机制的固有
  限制——OpenConsole 会转发（2026-12-01 本机实测，ADR-065 修订段 6）。产品
  现状不变（仅 SSH 会话显示）。候选通路是应用自带 ConPTY 包，**是否立项
  待定**，前置条件见 ADR-065 修订段 7：拿到同时含「图像序列后复核光标」
  （microsoft/terminal #20009）与「输入方向转发 APC 应答」（#20953）的上游
  构建（后者 2026-11-30 才合并，已发布版本均不含）；用它接应用做画面级
  验证（本地 PowerShell 跑 `scripts/kitty-image-probe.py`，图后继续输出、
  滚动、TUI）；核实二进制来源与版本固定方式、许可声明、Windows 10 兼容
  下限；复核启动序列差异（DA1 查询、开机 OSC 0 标题）对既有应答与 ADR-053
  开机标题逻辑的影响；新 ADR 推翻 ADR-025「直接链 kernel32」的选择。
- **字体覆盖与 fallback**（2026-11-21 探针实测发现，决策单独处理）：主字体
  （JetBrains Mono）缺字形时无 fallback 链——块元素 `▔`(U+2594) `▁`(U+2581)
  `▏`(U+258F) 与双线制表符 `═║╔╗╚╝` 显示异常，键帽 `1️⃣`（VS16 序列）无
  emoji 字形回落、`⚠️` 呈文本样式。方向：调研 kitty/wezterm/ghostty 的
  字体 fallback 做法，给终端网格加可配置的 fallback 字体链（emoji 至少
  落 Segoe UI Emoji/平台等价物）；块元素/制表线先核对 ADR-034 几何表是否
  全覆盖（`▔▁▏` 理论上在 U+2580–259F 内，实测行为待查证是几何缺口还是
  字形路径）。关联 unverified：彩色 emoji 三平台字体回退表现。
- （2026-10-22 的两条——known_hosts 并发写丢失更新、settings 测试 fixture 的
  Unix 绝对路径——已修，见 ADR-002 落盘串行化段与 `settings::test_paths`。）

## unverified

- ~~连字（ligature）跨格成形未实测~~（2026-11-17 实测关闭：macOS CoreText
  对 calt 完全不应用，连字从不成形，见 ADR-059 已知限制段；Windows/Linux
  待实机用同一字形数判据验证）。
- 彩色 emoji 三平台字体回退表现。
- macOS lsof 实机输出（Windows 侧 lsof 对应项——GetExtendedTcpTable 参数序与
  字节序——已于 2026-10-22 用实机测试 `own_listening_sockets_appear_in_the_sample`
  验证）。
- known_hosts 跨进程文件锁的实机并发（Windows LockFileEx 的 per-handle 语义）；
  进程内合并、幂等、锁互斥已有单测守住（ADR-002 落盘串行化段）。

## 明确不做 / 后置 / 不管

- **后置（受 nsh 0.9 能力限制，2026-12-10）**：窗口最小尺寸（GPUI 基线
  ADR-057 修订的 640×320）。nsh 的 `WindowAttributes` 只暴露
  x/y/width/height/animated，没有 min-size 字段；上游暴露后按基线数值接线。
- **后置（确知当前做不了）**：SFTP 覆盖上传的原子提交。vendored libssh2 1.11 不分发
  posix-rename@openssh.com 扩展，`OVERWRITE|NATIVE` 仅 SFTP v5+ 生效；OpenSSH 等 v3
  服务端上覆盖上传总是回退直写（requirements §6 已按此口径改写，2026-10-21）。
  后续升级 libssh2 或换 SSH 栈时重评。
- **不管（2026-10-21 决定）**：CI 三平台 matrix（requirements §2 的要求保留，不排期）。
- **已落地（2026-10-30）**：固定 Rust 工具链（`rust-toolchain.toml`，编译期下限见
  `Cargo.toml` 的 `rust-version`）——原「不管」条目已按可复现构建的要求补上，
  CI matrix 部分仍按上面的口径不排期。
- **明确不做（2026-11-17 讨论）**：滚动历史上限按字节/内存设限。维持行数口径
  （ADR-035）：后端语义无法统一——alacritty 上游只有行数 API，ghostty 原生
  `SCROLLBACK_MAX_BYTES` 被有意留空（行数才是口径；讨论时的第三后端 termwiz
  已随 ADR-060 步骤 3 退役，结论不变）；用户可见
  单位与主流终端一致；性能验收也按行数断言。内存最坏 100k 行 150–200 MB 已写入
  设置注释。若将来真实痛点是宽窗口内存放大（内存 ≈ 列数 × 行数 × ≤72B/格），
  备选是内部派生守卫（按列数收紧有效行数上限），对用户不可见。
- **明确不做**：见 `mobaxterm-gap-and-priorities.md` §3 P3（本地编辑器编辑远端文件、
  命令片段、SFTP 双栏/拖放、Telnet/串口决策项、RDP/VNC/XDMCP/网络工具箱、内嵌
  X server、Mosh、`~/.ssh/config` 兼容、背景透明未立项）。
