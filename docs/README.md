# 文档目录

分层约定：

- `context/`：需求口径、排障记录、联调约束、临时决策。
- `decisions/`：ADR——阶段性技术决策与方案取舍；被取代的机制在文内修订段标注，不改写历史。
- `runbooks/`：可复用的排查、验证、清理步骤。
- `archive/`：已失效或已替代的文档，仅作历史依据，归档原因见各文件头部注记。

根目录另有 [GLOSSARY.md](../GLOSSARY.md)：领域术语表（ADR 与代码注释以「见 GLOSSARY」引用）。

## 核心文档

- [需求规格](context/requirements.md)：产品边界、验收范围和性能目标。
- [nsh 界面层技术设计](context/nsh-ui-rewrite-design.md)：ADR-081 的实施设计，覆盖依赖分层、主题/尺寸桥、终端快照与交互接缝、窗口/菜单、业务视图与移除清单。
- [功能行为说明](context/features.md)：各功能的实际行为与交互细节（多会话、分屏、搜索、主题、鼠标与输入法、性能设计等，README 的行为章节移此）。
- [按键编码对照](context/key-encoding.md)：用户按键 → 终端字节的完整形态表（legacy / DECCKM / kitty disambiguate / 粘贴），逐节标注守护测试。
- [VT 入站词汇支持面](context/vt-support-matrix.md)：程序发来的转义序列在 alacritty / ghostty 双核心各自的解析与应答事实清单（对照上游源码逐行核实），含接入层补偿表与上游怪癖记录。
- [开发指南](context/development.md)：构建、运行、安装、测试与验证、模块划分（README 的开发章节移此）。
- [界面规范](context/ui-guidelines.md)：`ui` 层归属、控件状态、图标/光标、键盘与焦点、菜单命令、动效与评审清单。
- [聚合待办](context/todo.md)：功能池、人工验收、平台验证、技术债与明确不做的唯一入口。
- [平台验证现状](context/platform-verification.md)：三平台构建与实机验证记录。
- [待人工验收清单](context/manual-acceptance.md)：需真人过一遍的操作步骤；当前按 nsh 窗口与原生输入后端验收（全空后删该文件）。

## 行为规格（BDD，`context/`）

现有终端 BDD 源自参照 nsgo 终端、把 ADR-060「原样接入」扩展到全部核心能力
并移除胶水的一批需求；ADR-081 另增 nsh UI 验收批。每篇都含范围、契约、
Gherkin 场景与「场景 → 测试映射」，是开发与验收的清单。

- [BDD 总纲](context/bdd-terminal-overview.md)：原则、胶水判定与移除清单、范围总表、显式后果、默认决策、分工与验收门禁。
- [BDD：核心能力原生化](context/bdd-core-native.md)：ghostty 的编码 / 选区 / 搜索 / 原生事件交给 libghostty-vt，alacritty 只留上游原生与最小编码，契约测试改口径（CORE）。
- [BDD：应用层行为吸收](context/bdd-terminal-features.md)：字号缩放、链接边界与相对路径、通知 / 进度 / 命令标记的界面呈现（UX）；最小对比度与留白延伸标记 implementation-deferred（ADR-081 实施修订）。
- [BDD：回滚恢复、Kitty 图像与渲染增量](context/bdd-scrollback-graphics.md)：ghostty 回滚改用核心二进制快照、滚动历史压缩、Kitty 无载荷探针（核心原样应答）/ 动画 / 介质、按脏行增量物化（RS / GX / RN）。
- [BDD：nsh 0.12 界面层与 GPUI 移除](context/bdd-nsh-ui.md)：依赖分层、主题/尺寸、窗口与焦点、终端快照/输入/鼠标/图像接缝、业务视图迁移、headless 测试与三平台门禁（NSH）。

## 决策记录（`decisions/`，按编号）

- [ADR-001：GPUI 与会话运行时边界](decisions/001-runtime-and-session-ownership.md)：worker 所有权与事件语义（SSH pump 半边已随 ADR-079 移除）。标题中的 GPUI 是历史 UI 名称，当前 UI 为 nsh 0.12（ADR-081）；2026-12-28 SSH/SFTP 整体移除（ADR-079），本文的 SSH 决策面失效。
- [ADR-002：SSH 信任、凭据与 SFTP 文件安全](decisions/002-ssh-and-sftp-safety.md)：（SSH/SFTP 整体移除，ADR-079，决策面失效）。
- [ADR-003：终端渲染与输入边界](decisions/003-terminal-rendering-and-input.md)：VT 状态、UI 视图、输入和 resize 的职责划分；ADR-081 起 UI 视图由 nsh 接续，worker/快照边界不变。
- [ADR-004：SSH 会话的传输层接缝与 libssh2 单线程 pump](decisions/004-ssh-session-transport.md)：（SSH 传输已随 ADR-079 移除，决策面失效）。
- [ADR-005：SFTP 子系统与 SSH 会话生命周期解耦](decisions/005-sftp-subsystem-and-session-lifecycle.md)：（SFTP 已随 ADR-079 移除，决策面失效）。
- [ADR-006：Windows 构建的 OpenSSL 后端与 Strawberry Perl](decisions/006-windows-openssl-build.md)：vendored OpenSSL 的 Perl 依赖与构建路径。2026-12-24 修订：迁移 russh 后退役，Windows 不再需要 Strawberry Perl。
- [ADR-007：模块边界与依赖方向](decisions/007-module-boundaries.md)：模块分层、依赖方向与装配职责。2026-12-23 修订十五：删除 reconnect/jump/agent_forward/forward_form 模块。2026-12-24 修订十六：删除 poll.rs、transport/tests.rs、base::wake 与 SSH/SFTP 探针。2026-12-28 修订十七：connections 与 recording crate 出仓，session 的 SSH/SFTP 传输面删除。
- [ADR-008：终端网格的立即模式渲染与字形回钉](decisions/008-terminal-grid-immediate-rendering.md)：逐帧网格绘制、字形定位与 resize 行为。
- [ADR-009：文本输入组件](decisions/009-text-input.md)：编辑核心分层、粘贴清洗与单行回车放行（掩码机制已随 ADR-079 的密码输入退场一并移除）。
- [ADR-010：SSH 认证信息叠加与 agent 参与](decisions/010-auth-credentials-stack.md)：（SSH 认证已随 ADR-079 移除，决策面失效）。
- [ADR-011：SSH 端口转发（本地与远程）](decisions/011-port-forwarding.md)：（端口转发已随 ADR-079 移除，决策面失效）。
- [ADR-012：agent 转发的 FFI 桥接边界](decisions/012-agent-forwarding-ffi.md)：（已退役，见 ADR-076）libssh2 回调与最小 FFI、请求时机、Windows 现状。
- [ADR-013：keepalive 心跳与断线自动重连](decisions/013-keepalive-and-reconnect.md)：（keepalive 与重连已随 ADR-079 移除，决策面失效）。
- [ADR-014：终端分屏](decisions/014-split-panes.md)：标签内的二分嵌套、新格会话类型、比例与键位（布局持久化见 ADR-037）。
- [ADR-015：终端内搜索](decisions/015-terminal-search.md)：worker 侧搜索、单行匹配边界、搜索条与高亮。2026-12-26 修订：大小写与匹配边界随后端核心（ghostty 字面量走核心 Search、alacritty 走上游 RegexSearch），按逻辑行匹配、软折行可跨（ADR-078）。
- [ADR-016：本地格不设底栏](decisions/016-local-pane-without-status-bar.md)：启动与故障信息进网格下方内联提示块；本地探针见 ADR-028（ADR-067 已迁至左侧栏运行段，ADR-080 再迁回终端区右侧运行面板）。
- [ADR-017：会话输出日志](decisions/017-session-output-log.md)：（已废止，见 ADR-066）只记输出、会话内运行时开关（底栏「记录」模态）、行转录与失败语义。
- [ADR-018：记住密码](decisions/018-remember-password.md)：OS 安全凭据存储、按条目 id 的条目键与删除时机。2026-12-23 修订：连接期临时密码询问退役，仅保留连接前密码框/读取（ADR-076）。（已随 ADR-079 整体失效：SSH 连接与钥匙串已移除。）
- [ADR-019：SSH 会话向远端发送 LANG](decisions/019-send-client-locale-env.md)：（随 SSH 移除失效，ADR-079）。
- [ADR-020：跳板机/ProxyJump（单级）](decisions/020-jump-host.md)：（已退役，见 ADR-076）回环桥、两次主机确认与凭据边界。
- [ADR-021：WSL 会话是本地 Shell 的一种](decisions/021-wsl-local-shell.md)：分发版枚举口径、入口交互与本地格语义。
- [ADR-022：主题系统](decisions/022-theme-system.md)：配色方案与 UI token 的推导模型、内嵌主题表与切换交互。2026-12-26 修订为历史设计：终端网格最小对比度 `minimum_contrast`（ADR-078）；当前纯 nsh Terminal 不提供（ADR-081 实施修订）。 2027-01-01 ADR-081 修订：主题入口打开右上角固定主题面板，旧锚定下拉/当前项居中/专用键盘导航退役。
- [ADR-023：右键上下文菜单](decisions/023-context-menus.md)：右键留给本地菜单不转发前台程序（SFTP 条目入口已随 ADR-079 移除）。
- [ADR-024：按钮基础组件与点击语义](decisions/024-button-click-semantics.md)：松开在按钮内才触发、命中区即按钮盒子。
- [ADR-025：自研本地 PTY 替换 portable-pty](decisions/025-selfhost-pty.md)：`crates/local/src/pty` 的语义基线、与 portable-pty 0.9.0 的差异和验证记录。
- [ADR-026：连接表单深化](decisions/026-connect-form-deepening.md)：自持建造与类型化出口（编辑态基线已按 ADR-048 移除）。（已随 ADR-079 整体失效：连接表单与 SSH 已移除。）
- [ADR-027：侧栏浮层与选择器类 UI 的归属](decisions/027-popover-species-ownership.md)：锚定浮层、主题选择器与实体化边界。 2027-01-01 ADR-081 修订：旧 ThemePicker 实体与 bounds 槽退役，主题面板状态归 `Modal::Theme`。
- [ADR-028：本地进程探针与侧栏运行段](decisions/028-local-probe-sidebar.md)：本地默认 Shell 格的进程树与 LISTEN 端口采集、三平台口径与面板生命周期；ADR-067 起从右侧停靠列迁到左侧栏运行段；ADR-080 起迁回终端区右侧运行面板。
- [ADR-029：跨平台代码的模式档位与抽象时机](decisions/029-cross-platform-code-conventions.md)：cfg 分叉、平台抽象与验证要求。2026-12-24 修订：档 3 的 `poll.rs` 例子随 SSH 栈迁移删除；2026-12-28：SSH 相关分叉面随 ADR-079 消失。
- [ADR-030：macOS 打包](decisions/030-macos-local-network-and-codesign.md)：本地网络权限声明与稳定签名身份（权限声明保留：探针等本地功能仍可触网）。2026-12-28：SSH 直连前提已随 ADR-079 移除。2027-01-02：Info.plist 改由 `nsh.json` `macos.infoPlist` 声明、nsh package 生成，固定签名身份重签流程不变（ADR-082）。
- [ADR-031：按键修饰键编码](decisions/031-kitty-keyboard-and-modifier-encoding.md)：xterm 修饰参数与 kitty 键盘协议。2026-12-26 修订：共享编码层、kitty 协议模拟与 Alt+方向键 meta 翻译退役，ghostty 走核心 KeyEncoder、alacritty 留最小编码（ADR-078）。2026-12-28：「ZhimaTerm 是 SSH 客户端」口径句随 ADR-079 失效。
- [ADR-032：终端保真补齐](decisions/032-terminal-fidelity-gaps.md)：F 键编码、文字属性进快照与两条绘制路径、备用屏滚轮、同步输出超时、光标形状与闪烁、COLORTERM。
- [ADR-033：⌥ 作为 Alt](decisions/033-option-as-alt.md)：option 修饰的语义与中文输入。
- [ADR-034：块元素按格子几何绘制](decisions/034-block-elements-as-geometry.md)：块元素的几何绘制路径。
- [ADR-035：滚动历史上限设置](decisions/035-scrolling-history-setting.md)：0–100,000 行、即时生效与 alacritty Config 单点构造。
- [ADR-036：默认本地 Shell 与工作目录](decisions/036-default-local-shell.md)：系统候选下拉、登录 Shell 语义、cwd 穿透 pty 与「不做初始尺寸」取舍。
- [ADR-037：窗口几何与本地布局持久化](decisions/037-workspace-persistence.md)：workspace.json、本地自动启动与屏外回退（SSH 格裁剪已随 ADR-079 移除）。
- [ADR-038：动态 SOCKS 转发与运行中增删](decisions/038-dynamic-socks-and-runtime-forwards.md)：（已退役，见 ADR-076）稳定规则 id、SOCKS5 握手与应答顺序、非阻塞监听、浮层增删与回写。
- [ADR-039：本地格重启恢复](decisions/039-restore-cwd-and-scrollback.md)：宿主侧 cwd 采集、回滚文件与分界行、容量/失败边界。2026-12-26 修订：ghostty 回滚改核心二进制快照，与 alacritty 的 `.log` 两格式并存、同编号互斥（ADR-078）。
- [ADR-040：本地格回滚全彩恢复](decisions/040-full-color-scrollback.md)：样式 run 转录、语义色与真彩色、版本化 JSONL、旧格式回退。2026-12-26 修订：v2 JSONL 只服务 alacritty 会话（ADR-078）。
- [ADR-041：侧栏底部动作行与主题色板入口](decisions/041-sidebar-actions-and-theme-swatch.md)：会话入口单行、设置移至顶栏、主题入口只留色板。
- [ADR-042：会话显示编号在空列表时重置](decisions/042-display-number-reset.md)：显示编号与回滚键分离、最后一个会话关闭后从 1 重新开始（已废弃，由 ADR-053 取代）。
- [ADR-043：弹窗焦点作用域](decisions/043-modal-focus-scope.md)：弹窗外壳是焦点归属层——打开不落输入框、点空白回到无焦点态、Tab 焦点环、关闭归还焦点（2026-12-05 修订：焦点环可含导航列表，见 ADR-071）。
- [ADR-044：统一浮层栈与 ModalView 接入规范](decisions/044-overlay-stack-and-modal-view.md)：OverlayHost 栈是浮层唯一归属（同物种互斥替换、跨物种叠放），业务模态实现 trait 任意视图一行呼出；通用 Dialog；操作记录模态入口收到底栏（「记录」模态部分已由 ADR-066 废止）。
- [ADR-045：全局记录门面（recorder）](decisions/045-global-recorder-facade.md)：（已废止，见 ADR-066）输出日志与操作记录的统一埋点入口，注册表按格注册/注销，句柄不再层层穿透。
- [ADR-046：会话在尺寸就绪后才开工](decisions/046-startup-size-gate.md)：worker 等 UI 首个 Resize（250ms 兜底）再开 PTY、建模型、灌回滚；恢复内容不被首次 resize 吸回视口。2026-12-26 修订：ghostty 快照恢复沿用同一门控（ADR-078）。
- [ADR-047：侧栏会话行手动重命名](decisions/047-sidebar-session-rename.md)：名字挂标签不挂格、右键菜单入口与 Esc 捕获、通用 Dialog prompt 首个消费方、随工作区落盘。
- [ADR-048：连接弹窗列表优先、编辑与连接分离、连接名称](decisions/048-connect-modal-list-first-and-names.md)：行主体点击叠开编辑模态（行上只剩「连接」显式按钮）、仅密码条目叠密码框、校验错误随编辑即时消长（单字段贴输入框、组合结论与钥匙串失败进底栏）。2026-12-11 第二批修订：编辑模态改顶部 tab（见 ADR-073）、删除移入标题行「⋯」菜单、移除「保存并连接」；2026-12-12 修订：连接名称退役，列表标题统一用 `用户@主机:端口`。（已随 ADR-079 整体失效：SSH 连接管理已移除。）
- [ADR-049：回滚恢复的尺寸信任与不变式守护](decisions/049-scrollback-restore-size-gate.md)：修订 ADR-046 的恢复口径，超时兜底尺寸此后只用于首次 PTY 建立、不再用于回滚重建，恢复格按落盘尺寸回放。2026-12-26 修订：非活跃标签的格几何由布局直接预推（不再停在 fallback），门控关闭期间不排写盘唤醒（修掉非活跃会话 worker 满核自旋）。同日再修订：ghostty 快照恢复分支沿用同一门控与恢复顺序（ADR-078）。
- [ADR-050：终端核心后端抽象与 termwiz 后端](decisions/050-terminal-backend-abstraction.md)：语义收共享层（快照/选区/搜索/转录只有一份）、字节→网格收后端（TerminalCore trait）；设置项选新会话后端、重连沿用原格；契约 + resize 差分测试保证换后端行为一致，已知有意分歧入表。终态 termwiz 已由 ADR-060 退役，现存 alacritty / ghostty 双后端。2026-12-26 修订：编码 / 选区 / 搜索归各后端核心原生化，契约测试不再要求换后端行为一致、跨后端只留结构不变量（ADR-078）。
- [ADR-051：ghostty 后端——libghostty-vt 作为第三个终端核心](decisions/051-ghostty-vt-backend.md)：仓内薄绑定 ffi/ghostty-vt-sys（Zig 编译、绑定预生成提交）、批量视口物化 + grid_ref 慢路径、回看偏移映射进视口、同步输出定格、颜色查询应答转共享层；始终编译、macOS 先行验证。2026-12-26 修订：物化、回拉、历史上限与同步输出改核心原生，视口按脏行增量物化（ADR-078）；2026-12-27 修订：mode 2027 库默认关、本仓构造显式开启，allowlist 97 函数、16 回调。
- [ADR-052：Resize 尾沿节流](decisions/052-resize-trailing-edge-throttle.md)：连续 resize 按 50ms 静默期节流（模型 reflow 与 PTY/SIGWINCH 同步节流、单次零延迟），投递失败回滚判重键；配套性能用例守住收敛上限。
- [ADR-053：侧栏自动标题改用工作目录](decisions/053-sidebar-cwd-title.md)：OSC 标题 > 工作目录（home 前缀缩写 `~`）> 来源标签；废弃 ADR-042 显示编号机制，`created`/叶编号不动。
- [ADR-054：新开本地会话继承发起格的工作目录](decisions/054-new-session-inherits-cwd.md)：⌘T/本地入口、分屏、关空补开都落在焦点格当前目录；设置默认目录退为回落（修订 ADR-036/014）。
- [ADR-055：文件路径点击与编辑器打开](decisions/055-file-path-click-and-editor.md)：输出里的本地路径识别为链接（TerminalLink 分轨 URL），仅本地会话经确认浮层用配置编辑器打开（系统默认/VS Code/Zed/自定义，发现链重解析，VS Code/Zed 带行号）。2026-12-26 修订：相对路径按会话当前目录识别、悬停时做存在性检查（ADR-078）；2026-12-28：SSH 边界随 ADR-079 移除。
- [ADR-056：WSL 管理命令层与管理页](decisions/056-wsl-management.md)：wsl.exe 子命令薄包装归 `local::wsl`，Windows 常显入口呼出管理模态（取代 ADR-021 选择模态），业务叠放链驱动 ADR-044 修订；安装设置一步确认、自定义用户名装后落地、wsl.conf GUI 原文基底合并。 2027-01-01 ADR-081 修订：nsh 管理模态的行操作、标题菜单、底栏与分发版设置控件摆放见文内新修订。
- [ADR-057：窗口顶栏——自绘标题栏统一承载全局入口](decisions/057-window-title-bar.md)：appears_transparent + app_owns_titlebar_drag（macOS）/ Client 装饰请求（Linux），会话入口、活动会话标题与设置/快捷键/主题色板收编进 34px 顶栏，拖拽状态机对齐 Zed，侧栏瘦身为纯会话列表（取代 ADR-041 §1/§2 位置约定）。 2027-01-01 ADR-081 修订：顶栏主题色板打开右上角固定面板，不再从色板下方展开锚定下拉。 2027-01-02 修订：侧栏会话标题改单行中间省略。
- [ADR-058：格右上角动作图标组](decisions/058-pane-action-row.md)：拆分/搜索/关闭的常驻图标行归 panes、点击先切树焦点再走既有动作、满格禁用；搜索条与转发卡片统一下移避让；右键菜单删搜索项（修订 ADR-015/023）。（已由 ADR-063 取代）
- [ADR-059：连字开关与手输字体特性](decisions/059-font-ligatures-and-features.md)：两个设置项只作用终端网格字体，calt 唯一所有者是连字开关，表单严格校验、手改文件跳坏项留好项，测量与渲染同源。
- [ADR-060：VT 后端原样接入与双后端收敛](decisions/060-as-is-vt-backend-convergence.md)：适配层只做「字节→网格」契约桥接，上游差异原样暴露、分歧表记账不修齐；终态 alacritty + ghostty 双后端。进度：步骤 1（砍兼容层）与步骤 3 删除部分（termwiz 退役、枚举收窄）已执行（2026-11-21）；剩余步骤 2（ghostty Linux 真实使用验证）与切默认。2026-12-26 进度注记：原样接入原则扩展到全部核心能力（ADR-078），步骤 2/3 闸门不变。
- [ADR-061：侧栏与 SFTP 文件列表的键盘导航](decisions/061-list-keyboard-navigation.md)：`⌘⇧E` 聚焦会话列表、↑↓/Home/End 切会话、Enter/Esc 回终端；列表聚焦不画边框（2026-12-06 修订），键盘落点与返回路径明确（SFTP 段与 `⌘⇧S` 已随 ADR-079 移除）。
- [ADR-062：锚定浮层的常驻滚动条](decisions/062-anchored-popover-scrollbar.md)：滚动条状态归浮层所有者，track/thumb 画在滚动容器外；`max_offset` 是正的可滚距离，拖动/轨道跳转/滚轮同一 offset 口径；字体/Shell/镜像下拉统一获得位置感。 2027-01-01 ADR-081 修订：主题改为固定面板，退出 anchored_popover，主题专用居中与滚动条规则退役。
- [ADR-063：终端右键菜单与格动作行退役](decisions/063-retire-terminal-context-menu-and-pane-actions.md)：终端右键回归鼠标上报管线、格右上角动作行删除，拆分/搜索/关闭只保留键位；搜索条与转发卡片回到右上角 8px（取代 ADR-058，修订 ADR-015/023）。
- [ADR-064：终端网格留白与分屏焦点标识](decisions/064-terminal-grid-padding-and-pane-focus.md)：网格四周 6px 内边距（绘制/命中/PTY/IME 同源）、多格时焦点格 2px 强调色描边（纯渲染覆盖，不触发 resize）。2026-12-26 修订为历史设计：留白底色三档 `padding_color`（ADR-078）；当前纯 nsh Terminal 不提供延伸（ADR-081 实施修订）。
- [ADR-065：kitty 图像协议接入（静态图闭环）](decisions/065-kitty-image-protocol.md)：仅 ghostty 后端；渲染态图像迭代器为放置权威源、(image_id, generation, source_rect) 纹理缓存键、快照携带放置 + Arc 位图；三层 z 序分层绘制、光标压在最上层；2026-12-26 修订：动画 tick、本地 file / temp / shared memory 介质放开、存储上限 64 MiB（ADR-078）；2026-12-27 验收对账：无载荷探针由核心原样应答、宿主不代答。澄清 ADR-051「关 glyph 协议」的两协议混淆。2026-11-30 实机验收修订：启动格像素缺口与 PNG 解码钩子两处当日修复；2026-12-01 收尾修正绘制裁剪、失败重试与绑定生成标准。Windows 本地/WSL 会话不发图，根因是系统自带 conhost 不转发 APC（OpenConsole 会转发，本仓未采用）。
- [ADR-066：退役 SSH 会话输出日志（「记录」）](decisions/066-retire-session-output-log.md)：整条「记录」链删除（UI、记录模态、recorder 门面、output_log 文件机制、SessionConfig.pane 与 LoggingStopped）；保留本地回滚；既有 logs/ 文件不主动清理（SFTP 操作历史已随 ADR-079 连同 recording crate 一并移除）。
- [ADR-067：控制台布局收敛——左栏三段、网格下阻塞提示与 toast 回执](decisions/067-sidebar-segments-and-inline-notices.md)：删除底栏与右侧停靠面板；阻塞态改为网格下方内联提示块，回执走窗口级 toast。2026-12-23 修订：运行段去 LANG、转发摘要不开详情浮层；提示块去等待密码与自动重连（ADR-076）。2026-12-26 修订：通知 toast / 侧栏通知标记与会话行进度（ADR-078）。2026-12-28（ADR-079）：左侧栏收为会话/运行两段 + 新建入口，SSH 监控与 SFTP 段移除。2026-12-29（ADR-080）：左栏去段收为纯会话列表，运行信息迁回右侧停靠面板。
- [ADR-068：进程诊断日志与 panic 报告](decisions/068-crash-diagnostics.md)：`<config>/diagnostics/` 下每次运行独立 app 日志与 panic 报告；hook 直接落盘、带 location/backtrace/日志尾部；libghostty-vt 核心日志经 `SysOption::LOG` 进入同一日志；与 ADR-066 退役的会话输出日志分离；原生崩溃仍由 OS 工件覆盖。2026-12-18 修订：级别控制与行格式以 ADR-075 为准。
- [ADR-069：Agent 会话恢复与 OSC 7577](decisions/069-agent-session-restore.md)：本地宿主格接入程序自报恢复命令；token/MAC/pid 校验、按会话编号私有落盘、重启后提示确认（默认不自动执行）；Claude/Codex/Grok/OpenCode 的 hook 过渡通道独立落盘、逐工具显式安装，7577 与 hook 按 `captured_at` 取新（时间相同 7577 优先），hook 恢复用基础模板；仅恢复 Agent CLI 自己的 resume 会话，WSL/tmux 后置（2026-12-05 修订：hooks 安装区独立成「Agent hooks」页并按状态先行，见 ADR-071）。
- [ADR-070：PowerShell 工作目录同步（OSC 7）](decisions/070-powershell-cwd-integration.md)：可选会话级 prompt 包装上报 cwd，不修改 `$PROFILE`；OSC 7 仅在本地会话且设置开启时接收，收到后以它代替 PEB 采样。2026-12-26 修订：ghostty 走核心原生 PWD 回调、与设置无关；设置语义收窄为是否注入提示符包装（ADR-078）。
- [ADR-071：设置模态的分类导航与左右分栏](decisions/071-settings-section-navigation.md)：左栏五类（字体 / 终端 / 新会话 / 会话记录 / Agent hooks）、右栏只画当前分类；单表单单「应用」（有改动才高亮，应用后不关模态）；切分类收下拉、焦点环只含本页、各页滚动位置独立；左栏按标签页语义持焦、↑/↓ 换分类；校验失败切到出错页；「恢复本页默认」在页尾、只重置当前分类；Agent hooks 页按状态先行（彩色状态标签、按状态出现的动作、未检测到提示）；修订 ADR-043 §3。2026-12-06 修订：静态说明收进标签/标题后的说明按钮，悬停展示；左栏导航持焦不画焦点边框。2026-12-18 修订：新增第六类「诊断」，承载编排追踪开关（ADR-075）。同日修订（其五）：六类并为四类——字体并入终端、新会话与会话记录并为「会话」、Agent hooks 更名「AI」——分类名不带「设置」后缀。同日修订（其六）：新增「基本」分类（界面字体与文本编辑器挪入），诊断不再单独成栏、整页并入「基本」。2026-12-26 修订：终端页新增「最小对比度」与「留白底色」两项（ADR-078）；当前纯 nsh Terminal 不提供（ADR-081 实施修订）。
- [ADR-072：界面语义基座与设计规范](decisions/072-ui-semantics-and-design-system.md)：`clickable` 成为键盘语义基座（焦点环、Enter/Space、鼠标不抢焦点）、SVG 图标替代文字字形/emoji、`LINK_CURSOR` 只给外部链接、macOS 完整应用菜单、间距/圆角/动效尺度、`bg_pressed` 与 `SharedString` 标题；设置页复选框/下拉/后端单选进入 Tab 环并按焦点分派 Enter，调试构建提供组件 gallery；Agent hooks 行内动作也可键盘到达（SFTP 列表虚拟化与 D/R 键已随 ADR-079 移除）。2026-12-26 修订（ADR-078 D7）：终端新增五条键位（字号缩放三对、提示符导航两条，含非 macOS 到达形态拼写）与通知图标，OSC 22 指针形状映射归会话视图。 2027-01-01 ADR-081 修订：菜单/popover 动效归 nsh，桌面模态用 Fade；旧“弹层动画尚未接入”为历史。
- [ADR-073：SSH 连接编辑模态分页与每条连接的行为设置](decisions/073-ssh-connection-behavior-settings.md)：（SSH 连接管理已随 ADR-079 整体移除，决策面失效）。
- [ADR-074：界面尺寸束与默认紧凑密度](decisions/074-ui-size-bundles-and-compact-density.md)：旧 `ui::size::ControlSize` 三档（XS 20 / SM 24 默认 / MD 28）把高度、内边距、行高、字号、图标、gap、圆角定成一束，等高契约由束定义承担（`CONTROL_HEIGHT` 废除）；tiny 是出厂默认档而非可选乘数，字号与命中区下限不进密度；行密度表（侧栏行 44→37、行卡 50→42、Card chrome 收紧）；彩底文字 token 化（`fg_on_*`）；`px(档位)`/`ui_rems(档位)` 双轨清理与主题入口等高失配修复。 2026-12-31 ADR-081 修订：ControlSize 与 size.rs 退役，尺寸束改为 nsh-ui token；当前实现见 `zhimaterm-ui::scale`。 2027-01-02 修订：会话行标题改单行中间省略，44px 行高节奏不变。
- [ADR-075：日志架构与编排追踪](decisions/075-logging-architecture-and-trace.md)：`log` 单门面单管线（不引 `tracing`）；级别 × 通道两轴与级别语义表；`ZHIMATERM_LOG` 按 target 的多条指令与运行时覆盖；日志行带线程列与 span 链；span 上下文恒在、进出两行受过滤；panic 报告带 `spans:` 快照；编排追踪通道 `zhimaterm_trace` 与会话根 span。2026-12-18 修订：设置里该开关的显示名改为「排查日志」（入口在「基本」页，ADR-071 其六）；2026-12-23 修订：自动重连与跳板桥日志事件退役（ADR-076）；2026-12-28：传输层记账与认证/SFTP 事件面随 ADR-079 移除。
- [ADR-076：SSH/SFTP 前置降级与连接期退让](decisions/076-downgrade-scope-and-connection-concessions.md)：（SSH/SFTP 整体移除，ADR-079，决策面失效）。
- [ADR-077：SSH 栈迁移到 russh + russh-sftp](decisions/077-ssh-stack-russh.md)：（russh 栈随 ADR-079 整体移除，决策面失效）。
- [ADR-078：终端核心能力全面原生化](decisions/078-core-native-terminal-capabilities.md)：把 ADR-060 的「原样接入」扩展到输入编码 / 选区 / 搜索 / cwd / 通知类 OSC / 状态导出；胶水判定标准、13 条移除清单与保留清单；ghostty 走 libghostty-vt 原生（KeyEncoder/MouseEncoder/Selection/Search/快照/压缩/动画/无载荷探针由核心原样应答），alacritty 只留最小编码，两后端不再要求一致。修订 ADR-031/050/051/015/039/040/046/049/065/070；应用层同批修订 ADR-022/055/064/067/071/072；进度注记 ADR-060。2026-12-28：Windows OSC 事件的「验收走 SSH 会话」口径随 ADR-079 失效（Windows 本地 ConPTY 不转发 OSC 的平台事实不变）。
- [ADR-079：移除 SSH/SFTP，聚焦本地终端](decisions/079-remove-ssh-sftp.md)：connections 与 recording crate 出仓、session 的 SSH/SFTP 传输面与全部 SSH/SFTP UI 删除；russh/russh-sftp/tokio/keyring 等依赖出仓（Windows 构建不再需要 NASM 与 MSVC C++）；左侧栏收为两段、死会话直接关闭、Windows 不支持 kitty 图像（原 SSH 通道移除）；遗留 connections.json / known_hosts / 钥匙串条目不迁移、由用户自行清理。
- [ADR-080：左栏纯会话列表与右侧运行面板](decisions/080-sidebar-sessions-and-right-run-panel.md)：左侧栏去掉「会话 / 运行」段切换、搜索上移；运行面板回到终端区右侧停靠列（默认展开、不持久化、左缘拖宽、窄窗口动态夹取），内容跟随活动标签聚焦格采样，唯一入口 `Ctrl + /`。修订 ADR-028/057/061/067/079。 2027-01-02 修订：默认窗口 1280×720、左栏 280、运行面板 320；会话标题单行中间省略。
- [ADR-081：以 nsh 0.12 重写界面层并移除 GPUI](decisions/081-nsh-ui-rewrite.md)：nsh-core/base/platform 0.12.0 精确 pin、nsh-ui `v0.3.0` tag；UI 框架只留 app/ui，领域 crate 零 nsh；接受 macOS 14+/Windows 10 1809+/GTK 4.14+；终端 worker 所有权不变，nsh 原样渲染文本/光标并由 app 保留快照、块元素、图像、搜索、链接等叠加；最小对比度/留白延伸 deferred。已删除 workspace 的 gpui 依赖与测试，剩余引用只作历史记录。 2027-01-01 实施修订：主题固定面板、Dialog Fade、受控菜单镜像与 WSL 控件摆放见文内。
- [ADR-082：桌面打包统一由 nsh package 接管](decisions/082-nsh-package-desktop-distribution.md)：Taskfile 的 package/install 改为 `nsh package`；`nsh.json` 成为唯一打包清单（图标、macOS Info.plist 下限/分类/本地网络说明）；`packaging/Info.plist` 与 `.desktop`、`[package.metadata.packager]`、`build.rs` 图标嵌入退役；macOS 仍以固定开发身份重签，Windows 改名保留 `zhimaterm.exe` 进程名，Linux 用 nsh 桌面入口与双符号链接。

## 背景与调研（`context/`）

- [Agent hooks 实验记录](context/agent-hooks-experiment.md)：Claude/Codex/Grok/OpenCode 的真实 hook 载荷、安装落点、OpenCode v2 plugin 形状与业界 argv 口径（ADR-069 修订）。
- [中文拼音输入排障](context/ime-pinyin-troubleshooting.md)：三层叠加假象的排查路径与可复用诊断方法（ADR-033）。
- [死会话裸键失灵排障](context/dead-session-key-focus-troubleshooting.md)：blur 落点到「无焦点」导致按键派发不经过应用层的根因；含 gpui 时期的焦点派发事实，仅作历史排障参考。
- [叠放模态滚动失效排障](context/overlay-stack-scroll-troubleshooting.md)：同名 id 滚动容器共用元素状态槽导致上层滚不动的根因、取证路径与叠层组件树的唯一 id 要求（ADR-044 修订）。
- [libghostty-vt C API 机制笔记](context/libghostty-vt-api-notes.md)：tagged get/set、sized 结构、两段式缓冲、回调协议等扩展 ghostty 后端前的依据（探索快照，用前二次确认）。
- [三个 VT 核心的上游动态与社区口径](context/vt-upstream-landscape.md)：alacritty/termwiz/libghostty-vt 的社区评价、alacritty #3975 立场性不修、wezterm #4223 簇口径碰撞与 mode 2027 谱系、libghostty-vt 1.0——ADR-060 的调研依据（2026-11 快照）。

## 运行手册（`runbooks/`）

- [性能验收](runbooks/perf-acceptance.md)：固定输入、目标环境、结果记录与人工交互清单。
- [ghostty 绑定](runbooks/ghostty-bindings.md)：FFI 绑定再生成、更新 pin 与离线构建。
- [崩溃与诊断日志排查](runbooks/crash-diagnostics.md)：app/panic 日志位置、行格式与过滤指令、排查日志开关、`spans:` 段判读、Windows WER、macOS `.ips`、Linux coredump 与符号化。

## 归档（`archive/`，仅作历史依据）

- [终端完备性盘点](archive/terminal-completeness-audit.md)：6 项自研层缺口的证据与排序依据（已由 ADR-032 落地）。
- [portable-pty 采用边界](archive/portable-pty-maintenance.md)：被自研 PTY 替换前的选型记录（ADR-025）。
- [Alacritty 可借鉴项](archive/alacritty-lessons.md)：调研结论已全部落地或定型（kitty 键盘协议随 ADR-031 落地）；唯一未做项 APP_KEYPAD 已移入聚合待办功能池；damage 增量快照的否定结论体现在 ADR-003。
- [tokio 迁移调研](archive/tokio-migration-research.md)：结论（不整体迁移、未来边界共存）由需求规格 §2 承接；事实段为 2026-10 快照。
- [SSH 转发与跳板机 e2e 验证记录（WSL tester）](archive/ssh-e2e-wsl-tester-verification.md)：2026-10-24 一次性验证记录。
- [ssh-agent 图解](archive/ssh-agent-explained.md)：SSH 内部概念入门；随 ADR-079 移除 SSH 归档。
- [SSH 转发与跳板机入门](archive/ssh-forward-vs-jump-host-primer.md)：转发与跳板机的通用概念；随 ADR-079 移除 SSH 归档。
- [与 MobaXterm 的能力差距与功能优先级](archive/mobaxterm-gap-and-priorities.md)：历史差距对比与 P2/P3 排序依据；SSH/SFTP 对比基线随 ADR-079 整体失效，本地终端条目仍有效。
- [SSH 时期性能与资源验收证据](archive/ssh-era-perf-acceptance.md)：ADR-079 前的 SSH/SFTP 性能实测数字、根因修复记录与门控环境（已不可复现，保留作当时证据）。
- [终端项目与 VT/PTY 库选型参考](archive/Ref.md)：立项期调研（当时 UI 为 gpui，现已由 ADR-081 改为 nsh 0.12）；终端栈为 alacritty_terminal + 自研 pty，SSH 栈已随 ADR-079 移除（原选型 russh），「portable-pty 首选」等推荐已被 ADR-025 替代。
- [⌥+方向键按词跳转调研](archive/alt-arrow-word-motion.md)：各终端让裸 shell 开箱即用的两条路线（kitty 集成绑定 vs Ghostty 终端层翻译）与口径选择依据；终端层翻译 `ESC b/f` 已被 ADR-078 取代（该胶水随共享编码层退役）。
