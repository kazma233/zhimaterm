# ZhimaTerm

开发者向桌面终端：本地/SSH shell、多标签会话、分屏与内置 SFTP。

## Language

**连接表单（ConnectForm）**:
SSH 连接的编辑载体：自持全部输入实体、开关与转发草稿（ADR-026），外壳只经语义动作消费。取数只有两个类型化出口——保存走 `save`（产出保存计划，`saved_entry` 装配是其内部步骤），连接走 `connect_target`；口令只随出口交出去一次。
_Avoid_: 连接弹窗状态、connect form 状态机、表单字段集合

**连接行为设置（SavedBehavior / SshBehavior）**:
每条 SSH 连接随条目保存的连接期参数（ADR-073/076）：keepalive 间隔、整次连接超时、TERM、压缩。保存侧是 `connections::SavedBehavior`（落 `connections.json`，旧档缺字段按默认值读、旧自动重连字段忽略），会话侧是 `session::SshBehavior`（随 `SshTarget` 消费）；折算只有 `SavedBehavior::to_ssh` 一处。只影响下次连接，运行中的会话不热更；没有全局默认 / 单条覆盖三态。

_Avoid_: 连接设置（与设置模态的全局设置混淆）、advance options、profile 参数

**保存计划（SavePlan）**:
连接表单的保存出口：编辑态一次折算出的保存决定——要保存的条目（id 已定：编辑沿旧 id、新建新发）与手输密码（None = 不碰钥匙串，空框沿用已存的那份）。决策错误由表单自己贴到错误面（ADR-048 §5）；执行分两步，钥匙串先动、成功才落列表（ADR-018）。凭据按条目 id 挂钥匙串（ADR-018/048 修订），没有身份迁移这回事。
_Avoid_: 保存编排、persist 逻辑、钥匙串迁移规则（指散在外壳里的旧形态）

**设置表单（SettingsForm）**:
设置模态的编辑载体：打开时外壳先从盘上重读 `Store`（外部改动进预填不被陈旧值覆盖、修好的冻结文件自动解冻，ADR-055 修订），再按重读后的生效值（18 个）自建输入实体并预填，字段全私有；全部字段住在同一张表单里，当前**设置分类**也归它。取数只有一个类型化出口 `edited_settings`——18 个已校验的编辑值（`SettingsValues`，ADR-078 起新增最小对比度与留白底色），校验失败返回带分类的 `SettingsError`（出错字段可能在另一页，外壳据此切页），theme 不在其中（落盘时由外壳从现有设置抄回）。字体与 Shell 候选由外壳取一次经 `CandidateLists` 传入；生效扇出与落盘编排留在外壳，语义动作（应用 / 打开设置文件 / 取消）经 `ModalActions` 回壳（ADR-026 2026-10-21 对齐，ADR-055/059/071 修订）。
_Avoid_: 设置弹窗状态、settings 表单字段集合

**设置分类（SettingsSection）**:
设置模态左栏的一行：基本 / 终端 / 会话 / AI 四类之一（ADR-071，2026-12-18 修订：字体并入终端、新会话与会话记录并为「会话」、Agent hooks 更名「AI」，分类名不带「设置」后缀；同日新增「基本」承载界面字体、文本编辑器与原「诊断」页），按「用户要改什么」划，右栏只画当前分类；文档里的「页」就是某个分类在右栏的内容，同一个东西的两面。分类是表单状态，换分类不回壳；展开的下拉、焦点环里的输入框、滚动位置都只属于当前分类。
_Avoid_: 设置节、设置分区（指单列布局下按生效范围划的四节，已被 ADR-071 取代）、设置页（不限定时指整个设置模态）、带「设置」后缀的分类名（容器已叫设置）、独立成栏的「诊断」分类（已并入「基本」）

**说明按钮（info hint）**:
标签或标题之后的 `ⓘ`（`panel::info_hint`，ADR-071 2026-12-06 修订）：承载该设置项的静态说明，移上去立即以限宽 tooltip 展示（`ui::tooltip`）。说明先说能力、一行一点；开关类固定三行（功能描述 / 功能开 / 功能关闭），由勾选行函数拼接。静态说明收进去，动态内容（当前值、路径、状态标签、待办与错误）留在行内。它不是动作：落在可点的行里时自己接住按下；说明同时写进它的无障碍描述。展示 tooltip 是覆盖层，自身拦截点击，点击不会穿透到下层（滚轮仍滚页面）。
_Avoid_: 帮助图标、提示图标、tooltip 按钮（tooltip 是它的展示机制，不是它的名字）

**转发规则草稿（ForwardRuleDraft）**:
本地端口转发（ADR-011/076）的编辑草稿：三个窄输入框（监听端口、目标主机、目标端口）加「对外网开放」监听地址开关，经 `rule()` 校验投影成 `ForwardRule`。只有连接表单使用（`connections::forward_draft`）；绑定地址折算、端口校验与错误文案都在这一处。运行中增删转发的模态与草稿复用已随 ADR-076 退役。
_Avoid_: 转发行、forward 条目、两份草稿实现

**语义动作（ModalActions 的语义回调）**:
模态渲染层回到应用状态机的回调单位：一个动作对应一个用户意图（载入、保存、关表单），不是逐控件转发。逐控件交互（开关、转发草稿编辑、tab 切换、档位选择）经 `ConnectToggle` / `ForwardEdit` / 表单实体自身分发，不再各占一个回调（ADR-026/073）。
_Avoid_: 每控件回调、listener 集合、按钮 handler

**主题选择器（ThemePicker）**:
窗口顶栏右区的主题入口与向下弹出的下拉（ADR-057，取代 ADR-041 的侧栏底部位置：入口是三点色板，不显示主题名）：开合状态、入口行 bounds 槽与全部渲染住在 theme 领域（ADR-027），生效/扇出/落盘的编排留在外壳。交互契约（ADR-022）：点击一项立即切换并落盘、下拉不收起，收起只由点击下拉之外触发。
_Avoid_: 主题下拉状态、theme popover、配色切换器

**窗口顶栏（window title bar）**:
应用自绘的窗口标题栏（ADR-057）：一条定高 34px 的拖拽区，中区是活动会话标题、右区是主题色板/快捷键/设置（SVG 图标，ADR-072），Windows/Linux 端另有自绘最小化/最大化/关闭按钮，macOS 用系统红绿灯（左侧留 78px）；新建会话入口（SSH/WSL/本地 SVG 图标）与搜索框在**侧栏顶部动作行**（ADR-057 修订），归侧栏所有。与 ADR-041 语境里的「顶栏」（指侧栏 header 行）是两个东西；窗口标题文本继续跟随聚焦格标题，与顶栏中区的标签名无关。
_Avoid_: 顶栏（不限定时易与旧「侧栏顶栏」混称）、HeaderBar、TitleBar 组件（指 Zed 的 crate 名）

**锚定浮层（anchored popover）**:
以入口行的 bounds 槽定位的弹层物种：渲染帧把入口 bounds 写进槽位，浮层按它停靠（上方/下方），点击截断不冒泡。无输入实体的锚定浮层按 ADR-027 归属领域视图（普通结构体 + 渲染函数）；有输入实体的表单按 ADR-026 实体化。
_Avoid_: 弹窗、浮层组件、dropdown 控件

**工作区（Workspace）**:
`workspace.json` 里的持久化会话态：窗口几何、标签顺序与本地格的分屏树。SSH 格在保存时被裁剪，恢复动作只为本地格启动新 shell（ADR-037/039）。它与 `settings.json` 分开：布局是高频自动写入的会话态，不是用户显式偏好。
_Avoid_: 布局文件、会话快照、窗口配置

**回滚转录（scrollback transcript）**:
每个本地格回滚的持久化（ADR-039/040，ADR-078 后两种文件并存），存于 `<config>/scrollback/`。alacritty 会话写 `<编号>.log`：带版本头的 JSONL，每行一条逻辑行 + 样式 run（旧版纯文本按默认样式读取），索引色恢复时按当前主题解析、真彩色与程序改写槽固化；ghostty 会话写 `<编号>.snapshot`：核心二进制快照，首行 `#zhimaterm-snapshot v1 lib=<libghostty-vt 版本>`、其后是核心快照字节，结构合法性由核心解码器校验（逐记录 CRC32C），lib 版本不符按「没有可恢复内容」处理、文件保留到下次落盘覆盖。同编号两种文件互斥（RS-17）：解析侧两种都认，写侧按后端二选一，另一后端的旧格式文件在落盘成功或关闭记录时清掉。保留窗口跟设置「滚动历史行数」（默认 10,000）：JSONL 的写与读按它裁剪，快照的历史量由核心按同一设置原生裁剪、恢复时再二次裁剪。设置「关闭后恢复会话内容」开启时，恢复会灌进新会话的滚动历史，新旧内容之间插分界行；该设置默认关闭，关掉时运行中会话立即停写、删掉本格两种文件，新会话不再恢复。
_Avoid_: 历史日志、终端截屏

**按键优先级（key priority）**:
一个按键自上而下的接管顺序：应用级与上下文 keymap（含侧栏菜单在捕获阶段的 Esc）→ 视图覆盖层（右键菜单、搜索）→ 浮层栈自顶向下（ADR-044：每层自己的 key_action，Dialog 物种叠在业务模态之上、Esc 先归它；模态内下拉展开时先收下拉再关表单）→ 已结束的会话（R 重连/Enter 关格）→ 主机密钥确认的 Esc/Enter 与连接中 Ctrl+C → 终端编码。上层接管的键不再向下传递。覆盖层裸键动作（enter/escape/r）不与 ⌘/⌃/⌥/fn 组合——那些组合属于应用快捷键或终端控制字符；裁决收在浮层栈（`OverlayHost`）与各模态自己的 `key_action`，没有独立路由函数。
_Avoid_: 键盘路由表、按键分发顺序、overlay_key_route（ADR-044 栈化后已删除的旧单点）

**鼠标手势归属（MouseDispatch）**:
鼠标手势的裁决单点（`TerminalModel::dispatch_mouse`，ADR-078 起两后端共用一条规则）：`Shift` 按下 → 本地手势；否则程序接管鼠标时一律上报（该手势在当前协议下无需上报时字节为空，也不落回本地选区，避免和程序自己的高亮打架）→ 否则备用屏上的纵向滚轮转方向键（1007，字节经后端编码器产生，形式随 DECCKM）→ 其余归本地选区与滚动历史。顺序是终端语义，不是调用方的选择；worker 只按裁决写字节或跑本地选区状态机。
_Avoid_: 鼠标路由、滚轮转发开关

**IME 组合区（ImeComposition）**:
终端侧输入法组合的状态机：组合串 + 选区（UTF-16 口径）单点持有，钳制落在码点边界（代理对不劈开）。三查询契约（marked ⊆ 全程、selected ⊆ marked、全程读取 == 组合串）与组合→扩展→改选区→提交/取消的全部转移可无头测试；提交写 PTY 与重画留在视图适配层。表单输入（core.rs）的组合是大缓冲区内的标记子区间，模型不同、不共用。渲染三层归属：组合内容=视图、锚点与颜色=模型快照、几何=GridPainter。
_Avoid_: 输入法缓冲区、preedit 状态、组合区状态机（指散落在视图里的旧形态）

**查询应答（query reply）**:
终端查询（OSC 4/10/11/12 颜色、DA/DSR/CPR、CSI 14t 尺寸）的应答字节由各后端原生产生（ADR-060 步骤 1c）：alacritty 消费上游格式器、ghostty 直通核心自答——两者都按查询结尾镜像（BEL 查询回 BEL，实测含 ghostty 核心）。`TermRequest::PtyWrite` 是应答的唯一通道；主题默认色经 `TerminalCore::set_theme_defaults` 推入后端作为应答输入（程序改写槽优先），没推则不应答。CSI 14t 例外：alacritty 走 `TextAreaSizeRequest`，由 worker 按 Resize 记账的格像素拼装（`text_area_size_reply`），ghostty 核心自答。（termwiz 后端曾自答固定 ST，随 ADR-060 步骤 3 退役。）
_Avoid_: 共享层格式器、单点格式化、固定 ST 统一（已废除的旧口径）、ColorFormatter 闭包跨 TermRequest 传递（alacritty 的格式器止步其后端内部）

**原样接入（as-is VT integration）**:
VT 后端适配层的职责边界（ADR-060，ADR-078 修订）：核心按上游原样接入，适配层做契约桥接与事件翻译——字节原块直写核心（不切块、不在字节流上做观察）、`VtEvent` 排空成中性请求（查询应答直通、标题、铃声、剪贴板、cwd、通知/进度/语义提示）、调色板改写差分的刷新，外加 FFI 绑定与快照/物化形状对接；编码、选区、搜索等核心能力由各后端按自己核心的原生方式实现（ghostty 走库路径，alacritty 留最小编码）。后端间的上游差异（宽度口径、DA1 声明、应答结尾符等）原样暴露并在分歧表记账，不在适配层抹平。有真实契约支持的机制（如 mode 2026 渲染端定格）不算兜底，保留。
_Avoid_: 零适配（桥接仍然存在）、行为对齐层、兼容修复（指被本原则禁止的抹平逻辑）、字节流前置扫描（指在适配层剥序列/代解析的旧形态——ghostty 会话的 OSC 7 剥离已随 ADR-078 删除，alacritty 的扫描器是 session 域的独立路径）

**会话视图归约（SessionViewState）**:
每个终端格的事件状态机，两种输入物种：控制事件（`ControlEvent`，worker 侧报告的事）与**视图信号（SessionSignal）**（视图侧发生的事——用户取消连接、看过响铃、信任弹窗已答复、搜索上下文清除、手动重连开始、恢复工作目录）× 视图状态（结束态、状态文案、标题、指针、主机信任请求、工作目录、重连目标副本……）经 `views::session_state` 折进状态，产出 `SessionEffect`（写剪贴板、操作回执、关闭 SFTP 面板、通知落盘）由视图执行。自动重连、连接期密码询问与 LANG 状态已随 ADR-076 退役。折算器是状态的唯一写者，「会话结束焦点必离输入网格——落到格内非输入容器，不是无焦点（无焦点时按键派发不经过应用层，死会话裸键全部失灵）」是被测试锁定的不变量；面板句柄与状态流等资源事件留在视图适配。无头可测：输入 × 状态 → 状态 + 效果。按键裁决同族：`views::terminal_keys` 的 keydown 守卫链与死会话裸键只有一份纯决策（视图 keydown / IME 文本管道 / 应用层根节点共用）。
_Avoid_: 视图 reducer、事件处理器、事件消费循环、视图输入（与终端/表单输入撞词）、视图激励（弃用名）

**视口帧（ViewportFrame）**:
终端核心一次物化的整屏数据：视口每行的格、回看偏移、历史行数与光标状态，是画面快照的唯一数据来源；输出缓冲归调用方所有、跨帧复用。`TerminalCore::read_viewport` 的默认实现逐行 `read_row` 拼装（行式后端零改动）；批量快照形状的核心（ghostty 的 `RenderState`）按核心渲染态的脏行增量物化——未脏行沿用调用方上一帧的数据，整屏脏 / 尺寸或回看偏移变化 / 同步冻结才整屏重写，不为 `&self` 逐行读自建缓存（RN-01，ADR-078 修订 ADR-051 §2.2）。
_Avoid_: 渲染缓存、屏幕缓存、帧缓冲（指把「核心内部缓存」与「一次物化的输出」混为一谈）

**图像放置（image placement）**:
kitty 图像协议在网格上的一个绘制项（ADR-065）：渲染态图像迭代器给出「画在哪里」（视口列/行——已按回看偏移折算，渲染态按视口采集：只列与捕获行相交的放置，滚出视口即从快照消失、回看视口移动重新出现；格内偏移、裁剪矩形、层 BelowBackground/BelowText/AboveText、z），存储句柄按 `image_id` 给「画什么」（归一 RGBA8 位图）。`(image_id, generation)` 是后端像素缓存键，`(image_id, generation, source_rect)` 是视图纹理缓存键：generation 是像素代数，位图内容任何变化（含将来换帧）都会改变它；同图不同裁剪各成一张纹理。列表代数（放置列表变更计数）是另一层缓存键，滚动改变放置坐标也会推进它。快照携带放置元数据 + `Arc` 位图引用，不复制像素本体。注意与 APC 自定义字形协议（ghostty `GLYPH_PROTOCOL`，格字形级，本仓关闭）无关。
_Avoid_: kitty glyph 协议（与 APC 字形协议混淆的旧说法）、图片贴图（指元素树 `img()` 路径——网格内只有即时模式 `paint_image`）

**占位格（placeholder cell）**:
网格里不承载字形的格，两种：宽字符尾格（`spacer`，紧跟 width==2 的本格，归属前一格）与行末让位格（`leading_spacer`，折行时宽字符放不下留在上一行末列，归属下一行首列的宽字符）。遍历与归属语义只有一份实现，在 `backend` 共享层（`GridCell` 的两个占位标记 + `display_cells` / `content_cells` 两个遍历；快照、链接识别、搜索高亮与转录都取这里，ADR-078 后原共享行的 `owner_column` / `wrapped_wide_char` 行接口已删，宽字符归属折算进各后端的选区坐标换算）：渲染口径只跳尾格（让位格承载行末光标格），内容口径两类都跳。后端保证配对不变量（尾格随本格原子移动/删除），不得各自重新推导。
_Avoid_: 空占位、spacer 格、宽字符占位格（指把两种混为一谈的旧说法）

**手动重连（manual reconnect）**:
结束态按 `R` 或点「重连」按钮，用保存的 `SshTarget` 副本原地重建会话（ADR-005/076）：代数隔离丢弃旧连接的迟到事件，终端是新 PTY、画面清空，本地转发按配置重建，凭据随会话实体存活到会话关闭。自动重连（退避/上限/倒计时/看门狗/取消）已随 ADR-076 退役，`ExitReason` 只用于结束文案与关闭确认分类。
_Avoid_: 自动重连、ReconnectPlanner、重连状态机（已退役的旧机制）

**SSH pump（pump）**:
每个 SSH 会话独占的一条传输线程：持有 russh 会话，并以一个 tokio current-thread 运行时驱动全部远端 IO（ADR-004/005/077）。shell 收发、SFTP、远端监控与本地转发是它上面的协作任务；会话 worker 与 UI 只经传输层接缝（读写端、控制端）和 smol 通道与它往来，会话终态只由它产出。tokio 上下文不离开 SSH 传输层。
_Avoid_: SSH worker（ADR-001 对 pump 线程的旧称，与会话 worker 线程不是一条）、pump 轮 / 每轮循环（ADR-077 之前的轮转模型）、SSH 异步运行时（运行时是 pump 线程的实现细节，不是独立概念）

**两段式主机信任（two-stage host trust）**:
未知或指纹变化的主机密钥在第一次握手校验时先关闭该次连接，把 `TrustRequest` 交给 UI 确认；用户接受后写入/替换受管 `known_hosts` 再重新发起连接，拒绝则中止（ADR-002/076）。已记录且匹配的连接直接继续认证；等待确认期间连接预算暂停。

**传输临时文件（transfer temp file）**:
SFTP 传输的提交安全策略（ADR-002/076），一份实现两个轴：新文件上传先写远端同目录临时文件（点前缀 + 进程/任务标识防跨会话撞名），fsync 后不覆盖 rename 提交；**经用户确认的覆盖上传直接截断写目标**（非原子，不再尝试覆盖 rename，删除旧目标再 rename 始终禁止）；本地下载先写同目录临时文件，fsync 后同目录 rename 原子替换。失败与取消必须尝试清理本次临时文件，清理失败或超时时终态文案带上路径（或可能残留路径）。两个轴类型（`session::transport::sftp_temp` 的 `RemoteTempFile`/`LocalTempFile`）收住全部生命周期；两个任务状态机（单文件上传/下载）只声明阶段与流。
_Avoid_: 临时文件清理（指散在各任务状态机里自写的形态）、每任务自写 rename 提交

**远端路径（remote path）**:
SFTP 线上路径的字节形态（`sftp::RemotePath`，ADR-002/077）：服务端不保证文件名是 UTF-8，所以路径以原始字节保存、以原始字节回发，分隔符固定 `/`。展示与错误文案才做有损转换（非 UTF-8 字节显示为替换字符）。它不经过宿主 `Path`：Windows 的路径要求合法 UTF-16，且有损转换后的路径回发会指向不存在的名字。
_Avoid_: 远端 PathBuf（有损且宿主语义）、remote_join（旧的有损拼接，已由 `RemotePath::join` 取代）

**持久化冻结（persistence freeze）**:
用户手编配置（settings / 保存的连接）的防丢数据不变量：读盘失败的文件不许覆盖——再保存会把读不出来的内容覆盖成默认值或空列表，用户手改的就真丢了。冻结语义在拥有 schema 的域内单点裁决（`settings::Store` 与 `connections::SavedSources` 的写入口）：冻结时统一拒写并返回冻结文案，外壳编排不再自写 None 臂，联动副作用（钥匙串）也不随冻结路径执行。派生快照不适用：workspace（ADR-037）读失败只展示错误、继续写——布局可由会话重建，文件不属于用户手编域。
_Avoid_: 读不出来就不写（指散在各写点注释里的旧形态）、Option<Store> 手写守卫（指外壳各写点自查 None 的旧形态）

**格标识（pane identity）**:
持久化层只有一个标识空间：**工作区布局叶标识** `workspace::PaneId`（`workspace.json` 分屏树的磁盘投影，ADR-037）。进程内会话格曾有的记录门面注册键 `recorder::PaneId` 随会话输出日志退役（ADR-066），不再存在；跨域代码只使用 `workspace::PaneId`。
_Avoid_: 格 id 直接用 `gpui::EntityId`（UI 框架类型进会话内核的旧形态）、为进程内会话另建与工作区布局混用的标识、两个标识空间互相换算

**cwd 上报（OSC 7）**:
shell 集成在提示符前发送的当前目录转义序列（ADR-070）：`OSC 7;file://...`。ADR-078
起两条接收路径并存：ghostty 会话的序列原样进核心、由核心原生解析，经 PWD 回调出
`Cwd` 请求——不受「PowerShell cwd 集成」设置控制（该设置只管是否注入提示符包装）；
alacritty 核心不解析，宿主扫描器在进核心前剥离并代解析，只装在本地 + 设置开启的
会话上，解析出的目录须存在才接管。两条路径共用 `zhimaterm_base::cwd_uri` 一份解析
（file URI 与绝对路径、Windows 盘符 / UNC 同源）。只有本地会话消费：目录代替 PEB
采样（核心报了 cwd 时优先），SSH 的远端路径不发 `CwdChanged`、不进链接目录。它不
执行命令，也不修改用户的 shell profile。PowerShell 的 `Set-Location` 不改进程
cwd，这是 ADR-039 平台边界的可选补齐。
_Avoid_: 目录同步、OSC 7 标题、shell 工作目录钩子（指散在脚本里的旧说法）

**Agent 会话记录（AgentSessionRecord）**:
本地宿主格前台 Agent 的最小恢复记录（ADR-069）：工具、session id、cwd、程序自报的
恢复 argv 与接受时间，按会话编号存于 `<config>/agent-sessions/<number>.json`（Unix
0600）。它不包含对话正文，也不代表旧进程仍然存在；重启后只是恢复提示的数据源，
用户确认后 worker 才用白名单模板命令续接 Agent 自己的会话。
_Avoid_: Agent 状态、Agent 快照、会话缓存（指把 transcript 或进程状态混进来的说法）

**Agent hook（hook 过渡通道）**:
没有原生 7577 的 Agent 通过工具自己的 hook/plugin 把 session id 与 cwd 交给
`zhimaterm agent-hook` 的显式安装通道（ADR-069 修订）。命令带
`--owner zhimaterm` 归属标记；只写 hook 状态，不写 7577 的 Agent 会话记录。
_Avoid_: Agent 插件（OpenCode plugin 是其中一种实现）、hook 记录、静默注入

**Hook 状态（AgentHookState）**:
一格最近一次 hook 事件留下的 Set 状态，存于
`<config>/agent-hooks/<会话编号>.json`（Unix 0600）。helper 与应用共用
`agent-hooks/.lock` 做 set/clear/清理；Clear 只按 tool + session 条件删除，
不要求 cwd 仍存在。恢复选择按 `captured_at` 与 7577 记录取新。
_Avoid_: hook 会话记录（与 AgentSessionRecord 混称）、Agent 状态文件

**Hook 总开关（agent-hooks/enabled）**:
设置「重启后提示恢复 Agent 会话」在运行时的门控文件；关闭时 helper 在锁内
直接退出，已在途的旧进程也不能在清理之后写回。它与 hook 状态文件同目录，
不属于编号记录。
_Avoid_: hook 设置、Agent 开关

**程序恢复报告（OSC 7577）**:
前台程序通过 `ESC ] 7577 ; ...` 自报「重启后用什么 argv/cwd 恢复我」的终端协议
（ADR-069）。每个本地 PTY 一条随机 `OSC7577_TOKEN`；报告必须带 SHA-256 MAC、时间窗
与所属 pid 校验，终端在进 VT 核心前剥掉序列，只把通过校验的结果写成 Agent 会话记录。
_Avoid_: resume 序列、7577 标题、进程恢复钩子（指按进程名猜命令的旧思路）

**分发版（Distribution）**:
WSL 里注册的一个 Linux 实例。枚举只认注册表 `Lxss`（`Modern=1` 保留、过滤 docker-desktop/rancher-desktop 工具分发版，ADR-021），运行态只认 `wsl --list --running`——注册表 `State` 停止后不回写，不可作运行态来源（ADR-056）。文档叙述统一用「分发版」，UI 显示用英文 Distribution；「镜像」专指 `wsl --list --online` 的安装候选，不是已装的分发版。
_Avoid_: 发行版（ADR-021 等旧文档写法，同一物）、Linux 子系统、把镜像候选与已装分发版混称

**WSL 管理页（WslManagerPage）**:
左侧栏顶部动作行的 WSL 图标（Windows 常显）呼出的管理模态背后的页面实体：自持分发版列表状态与 wsl.exe 编排（阻塞调用进后台线程、完成后回写实体重绘），行操作（开会话/设默认/终止/设置/删除）、「新增 WSL」与分发版设置子模态、维护动作都在它名下；外壳只注入「开会话」回调并经浮层栈呼出模态，管理链的叠放是 ADR-044 修订（纯栈叠放）的直接动因（ADR-056）。
_Avoid_: WSL 管理器、WSL 面板、发行版选择模态（ADR-021 旧形态，已被取代）

**语义按钮（semantic button）**:
`ui::panel::clickable` / `clickable_named` / `primary_button` / `secondary_button` /
`danger_button` 的共同基座：除点击语义外，还声明键盘焦点（`tab_stop`）、
`focus_visible` 焦点环与 Enter/Space 激活；鼠标按下不抢焦点，终端输入不因点击
工具栏而中断（ADR-072）。复合控件（复选框、标签页、菜单项、行）在基座上追加
自己的 role 与状态。
_Avoid_: 可点 div、手搭按钮、只做鼠标的 clickable

**焦点环（focus ring）**:
键盘焦点到达控件时的 1px 内嵌强调色（`ui::focus_ring`，`focus_visible` 只在
键盘导航时出现）。鼠标点击不显示焦点环；焦点环不改变布局，也不依赖外描边
（紧凑控件里会被祖先裁剪）。
_Avoid_: 聚焦边框（指给整列/整行加外框的旧做法）、hover 高亮（不是焦点）

**界面图标（UI icon）**:
`ui::icon` 提供的 16×16 描边 SVG，按 `text_color` 染色、尺寸走 `ui_rems`。
GUI 里不用 `✕`、`▾`、`🔔` 这类文字字形或 emoji 当图标；键位徽章的 `⏎`、`esc`
是快捷键文本，不属于图标。Windows 标题栏的 Segoe MDL2 是记录在案的平台例外
（ADR-072）。
_Avoid_: 图标字体、emoji 图标、用字形当图标

**界面尺度（UI scale）**:
`ui::space`（2/4/6/8/12/16/24）、`ui::radius`（3/4/5/8）与 `ui_rems` 字号档位。
功能代码用档位而不是孤立字面量；hairline、终端格宽、窗口 inset 等物理边界是
记录在案的例外（ADR-072）。终端网格文字用显式 px，不参与界面缩放。
_Avoid_: 魔法数字、逐屏微调的 padding、把终端字号塞进 ui_rems

**尺寸束（control size bundle）**:
单行控件的一档尺寸（ADR-074）：`ui::size::ControlSize` 的 XS(20)/SM(24，默认)/
MD(28) 同时给定高度、内边距、行高、字号、图标、gap 与圆角；同排并立的单行
控件（输入框、下拉触发器）用同一档必然等高，等高契约由束定义承担而不是
一根高度常量。密度是束的档位选择，不是全局缩放因子；字号与命中区下限
（24px）不进密度。
_Avoid_: 逐控件手挑高度/内边距、靠注释对齐的“同排等高”、给 UI 套等比乘数

**行密度（row density）**:
列表行的档位表（ADR-074）：单行行贴内容行框 + 2px 竖向内边距；侧栏会话行
保留“恒两行”语义（行高节奏稳定）；行卡家族 py 6/gap 6。公式口径：
行高 = 文本行框 + 2×竖向内边距。
_Avoid_: 为某一屏单独发明行高、把双行块改成自适应单行（破坏节奏）

**变体三态（variant colors）**:
按钮/开关等控件的彩底文字色是主题 token（`fg_on_accent` / `fg_on_success` /
`fg_on_warn` / `fg_on_danger`，ADR-074），值由 `readable_on(承载底)` 的
语义固化而来；业务代码不现算彩底文字色，同一底色语义在所有页面同色。
_Avoid_: 渲染处调用 readable_on 现算、为每个变体手调颜色
