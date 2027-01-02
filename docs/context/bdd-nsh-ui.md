# BDD：nsh 0.12 界面层与 GPUI 移除（NSH）

状态：验收基线（2026-12-31，对应 ADR-081；2027-01-01 增补 NSH-41/NSH-42）

本批 BDD 只定义“从 gpui 迁到 nsh 0.12、并保持既有产品行为”的验收口径。
既有 [需求规格](requirements.md)、[核心原生化 BDD](bdd-core-native.md)、
[应用层行为 BDD](bdd-terminal-features.md)、[回滚/图像 BDD](bdd-scrollback-graphics.md)
继续有效；冲突时，本批只覆盖“UI 框架实现方式”变化，不降低原行为要求。

## 范围与边界

- 目标：nsh-core/nsh-base/nsh-ui 0.12 原生桌面后端；workspace 无 gpui/
  gpui_platform。
- 不在本批：SSH/SFTP、新终端协议、跨平台移动/Web/TUI。
- 终端行为归 worker 的范围不变：VT、scrollback、选区、搜索、命令标记、
  输入模式、PTY 字节和 query reply。
- nsh 只负责界面行为/渲染与输入法承载；领域 crate 不认识 nsh。
- 本批允许终端使用两种实现候选：
  1. nsh Terminal + app 交互/绘制叠加层；
  2. nsh Canvas 自绘终端 + 同一交互层。
  两者都必须满足下面相同的可观察场景，不能保留 gpui 作为退路。

## 契约

| 主题 | 契约 |
|---|---|
| 依赖 | `app`/`ui` 之外零 nsh；workspace 零 gpui；nsh 全部精确 pin |
| 版本 | `nsh-* = 0.12.0`，`nsh-ui = v0.3.0` 官方 tag（registry 发布后切回精确版本），`nsh-testing`/`nsh-engine` dev = 0.12.0 |
| 分层 | `app -> ui -> nsh/base/ui/core`；领域层 mutates 只经现有 worker/命令 |
| 平台 | macOS 14+；Windows 10 1809+；Linux GTK 4.14+ |
| UI 表现 | 主题 token 唯一源是 `base::theme`；ADR-072 的语义与 ADR-074 的紧凑档位保留 |
| 终端状态 | worker 是 VT/scrollback/selection/search/命令标记的唯一真源 |
| 终端显示 | nsh 只消费不可变快照并原样渲染文本；每批刷新一次，不建每帧队列；渲染叠加层受 nsh 公开 API 限制 |
| 输入 | 文本/IME 与 nsh 正确编码的键可经 nsh；其余键、鼠标、粘贴、焦点由 worker 编码 |
| 焦点 | 鼠标点工具栏/侧栏不抢终端；模态/浮层关闭后回到触发者；Esc 关最上层 |
| 窗口 | NSH 平台是窗口几何唯一所有者；应用只持久化布局 |
| 测试 | headless 用 nsh-testing/nsh-engine；禁止新增 gpui 测试 |

## 场景

### Feature: 依赖、版本与平台基线

#### Scenario: NSH-01 workspace 不再含 gpui
```gherkin
Given 迁移完成的工作区
When 查看 Cargo metadata、Cargo.toml 与源码依赖
Then 不存在 gpui 或 gpui_platform 的直接/开发依赖
And 不存在 #[gpui::test]、TestAppContext 或 VisualTestContext
```

#### Scenario: NSH-02 nsh 只出现在 app 与 ui
```gherkin
Given 迁移完成的工作区
When 检查 crate 依赖图
Then 只有 zhimaterm-app 与 zhimaterm-ui 依赖 nsh-core/nsh-base/nsh-ui
And base、terminal、local、session 均不依赖任何 nsh crate
```

#### Scenario: NSH-03 nsh 版本整组固定
```gherkin
Given 迁移完成的工作区
When 查看 Cargo.toml 与 Cargo.lock
Then nsh-core、nsh-base、所有启用的平台后端与 dev 测试 crate 都是 0.12.0
And nsh-ui 是 0.3.0
```

#### Scenario: NSH-04 平台下限被明确拒绝或满足
```gherkin
Given macOS 14+、Windows 10 1809+ 或 Linux GTK 4.14+
When 启动桌面应用
Then 平台后端正常创建窗口
And 低于下限的系统不被声明为受支持目标
And nsh.json 的 macos.infoPlist 声明 LSMinimumSystemVersion 为 14.0，nsh package 产出的 app bundle 与之匹配
```

#### Scenario: NSH-05 使用原生平台后端而非 gpui 后端
```gherkin
Given macOS、Windows 或 Linux 的构建
When 启动可执行文件
Then 使用 nsh-platform-macos/windows/linux 的原生窗口
And 不链接 nsh-platform-gpui，也不存在第二套 UI 事件循环
```

#### Scenario: NSH-06 内部 hook CLI 仍先于 GUI
```gherkin
Given 应用是 Agent hook 的内部 CLI 调用
When 启动可执行文件
Then hook CLI 在 nsh/平台初始化与诊断日志初始化之前分流
And 不以一次 hook 调用创建窗口或写应用进程日志
```

### Feature: UI 设计系统与组件

#### Scenario: NSH-07 主题切换由单一源桥接
```gherkin
Given 当前主题是 Default
When 切换到 Catppuccin Latte
Then 当前帧后所有 nsh-ui 组件的背景、文字、边框、焦点环与新主题一致
And ScopeTokens 的换代与 base::theme 的 tokens 来自同一代主题
And worker 收到的终端 ColorScheme 仍是同一主题
```

#### Scenario: NSH-08 页面没有原生视觉值
```gherkin
Given 任一迁移后的页面
When 搜索视图中颜色、间距、圆角、字号来源
Then 颜色来自主题 token，尺度来自 ui 语义档位或 nsh token
And 不存在新写的 raw hex/RGB/RGBA、文字图标或孤立间距值
```

#### Scenario: NSH-09 紧凑尺寸束保持
```gherkin
Given 同排并立的输入框与下拉触发器
When 两者都使用 SM 档
Then 解析后的高度都是 24
And XS/MD 档分别是 20/28
And 控件内边距、行高、图标、gap 与圆角随同一档变化
```

#### Scenario: NSH-10 通用控件使用 nsh 行为并进入焦点顺序
```gherkin
Given 一个含按钮、复选框、输入框与下拉的模态
When 按 Tab 遍历
Then 焦点按视觉顺序到达每个可交互控件
And Enter/Space 激活，焦点环可见
And 模态关闭后焦点回到触发它的控件
```

#### Scenario: NSH-11 鼠标点非输入控件不抢终端焦点
```gherkin
Given 终端持有键盘焦点
When 鼠标点击工具栏按钮、侧栏行或菜单触发器
Then 对应动作执行
And 键盘焦点仍在原终端输入，不进入被点按钮
```

#### Scenario: NSH-12 菜单、keymap 与参考表同源
```gherkin
Given SHORTCUTS 表
When 构建 macOS 应用菜单、nsh keymap 与设置页参考表
Then 三者从同一表派生
And 键位无重复，菜单项调用与快捷键相同的 action
And 终端持焦时裸 Tab 不进入界面命令
```

#### Scenario: NSH-13 图标、光标与动效语义保持
```gherkin
Given 一个纯图标刷新按钮和一个外部 URL
When 查看图标、悬停指针与按下反馈
Then 刷新按钮使用 SVG 图标、默认光标、可读 actions 名
And URL 使用手型光标
And 仅有解释性变化使用 motion token；终端网格不参与装饰动效
```

#### Scenario: NSH-14 隐藏标题栏保留原生窗口控件
```gherkin
Given 主窗口使用 hidden title bar，高 34
When 在 macOS 红绿灯、Windows caption 或 Linux 窗口按钮附近观察并拖动标题栏
Then NSH 为系统控件自动让位，拖动/双击移动窗口
And 应用自己的标题、主题/快捷键/设置入口仍可见且可操作
```

### Feature: 窗口与工作区状态

#### Scenario: NSH-15 窗口几何只有一个写入者
```gherkin
Given 用户移动窗口、调整尺寸并退出后再启动
When 应用恢复
Then 窗口矩形由 nsh 平台恢复一次
And workspace.json 不再同时写 window 矩形覆盖平台结果
And 标签与分屏布局仍按应用工作区恢复
```

#### Scenario: NSH-16 最小窗口与窄屏布局
```gherkin
Given 首次窗口为 1280×720，左侧栏默认 280、右侧运行面板默认展开 320
Then 终端获得约 680pt 净宽
When 窗口缩到 640×320
Then 标题栏、侧栏、终端和面板按现有夹取规则收缩，终端保底 240pt
And 不出现横向溢出或不可见的主操作
```

### Feature: 终端快照、输入与 resize

#### Scenario: NSH-17 nsh 只消费 worker 快照
```gherkin
Given 一个本地 Shell 会话
When 程序输出文本、颜色、宽字符、光标与图片
Then 终端视图只读 TerminalSnapshot，不持有 Term/parser/PTY
And nsh Terminal/Canvas 不解析程序输出，也不成为第二 VT 状态
```

#### Scenario: NSH-18 帧按 UI batch 合并刷新
```gherkin
Given worker 连续输出多帧
When UI 读取消队列
Then 排空本轮事件，只保留最新快照并 bump 一次 revision
And 每批最多触发一次终端视图刷新
And 关闭 pane 后对应泵、timer 与 registry 项被销毁
```

#### Scenario: NSH-19 纯文本与 IME 只发一次
```gherkin
Given 终端持焦
When 用输入法组合并提交“中文”
Then 组合文本在光标处可见，提交后写入 worker 的文本恰好一次
And 取消组合不向 PTY 写入组合串
```

#### Scenario: NSH-20 模式相关按键由 worker 编码
```gherkin
Given 任一后端、任一终端模式
When 按键进入 nsh Terminal
Then nsh 未正确编码或需要终端模式才能编码的组合被 app 旁路表转为 KeyInput
And worker 输出的字节与同一模式/同一按键直接调用 worker 编码逐字节相等
And 不会同时收到 nsh 与 worker 两份字节
```

#### Scenario: NSH-21 鼠标、滚轮与选区归 worker
```gherkin
Given 程序开启鼠标上报，或者程序未开启鼠标上报
When 在终端交互层点击、拖动、Shift 拖动或滚轮
Then 程序鼠标字节由 worker 产出；Shift 拖动保持本地选区不上报
And 滚轮改变 worker 的 display_offset，nsh 不维护第二滚动偏移
And 选区与复制语义沿用当前后端的 CORE BDD
```

#### Scenario: NSH-22 粘贴由 worker 编码
```gherkin
Given 终端持焦且程序开启括号粘贴
When 粘贴含 ESC 的多行文本
Then 应用从 nsh 剪贴板读取文本并交 worker 编码
And PTY 收到一份括号粘贴字节，nsh 隐藏输入不再重复插入
```

#### Scenario: NSH-23 resize 使用完整格几何
```gherkin
Given 用户改变窗口尺寸、分屏比例或终端字号
When 终端重新布局
Then app 以行列与格像素组成的完整 GridGeometry 去重并下发
And 只改格像素而行列不变时仍下发
And worker 顺序更新 VT 与 PTY 尺寸
```

#### Scenario: NSH-24 块元素、制表线通过；留白延伸 deferred
```gherkin
Given 一屏含 █▀▄│┌┼ 与 Powerline 字形的输出
When 终端绘制
Then 块元素按 ADR-034 几何表绘制，行列边界无字体留缝
And 留白延伸、prompt/Powerline/备用屏例外当前 implementation-deferred（ADR-081 实施修订）
```

#### Scenario: NSH-25 kitty 图像保持层序
```gherkin
Given ghostty 本地会话输出 BelowBackground/BelowText/AboveText 图像
When 滚动、切换备用屏、改变尺寸或更新同一 image_id
Then 图像按层与 z 序显示，裁剪、纹理缓存与 64 MiB 预算沿用现有规则
And Windows 本地会话仍明确无 kitty 图像能力
```

#### Scenario: NSH-26 链接、搜索、光标与标记可见
```gherkin
Given 一屏含 URL/本地路径、搜索结果、DECSCUSR 光标和回看标记
When 悬停、搜索、切换光标或滚动离开实时视图
Then 链接下划线与手型只出现在可打开目标上
And 搜索高亮、选区反相、光标形状/颜色/闪烁和回看标记按现有语义绘制
And SGR 下划线变体/颜色与块光标文字反相受 nsh API 限制，当前降级为单下划线/普通块光标
And 这些叠加层不拦截键盘输入法
```

#### Scenario: NSH-27 字体族与 OpenType 特性生效
```gherkin
Given 设置选择 Maple Mono 13 并保存 calt/ss01 特性
When 新建终端
Then 字形使用所选字体与字号，格宽由同一字体度量
And 保存的非默认 OpenType 特性实际影响终端文本
And 重新打开设置仍读到原值
```

#### Scenario: NSH-28 终端性能与队列有界
```gherkin
Given 200×80 的活动终端持续输出 10 MiB/s 文本
When 持续输入并观察 10 秒
Then 输入进入核心命令队列的 P95 不超过 50 ms
And UI 事件队列不无界增长，界面保持可交互
And 8 个本地会话并行时不因非活动标签渲染而空转
```

#### Scenario: NSH-29 终端渲染候选不改变产品契约
```gherkin
Given nsh Terminal 方案因字体特性、IME 或层序门槛未通过
When 切换到 app 内 nsh Canvas 渲染器
Then 仍使用同一 TerminalSnapshot、InteractionSurface 与 worker 命令
And NSH-17 至 NSH-28 的可观察行为全部保持
And 不新增 gpui 依赖或第二套终端状态
```

### Feature: 外壳与业务视图

#### Scenario: NSH-30 多会话与分屏语义不变
```gherkin
Given 标签内有左右/上下分屏
When 新建、关闭、切换、缩放焦点格
Then 焦点、会话事件、PTY resize 与关闭确认按现有规则工作
And 标签/格 id 稳定，重排不把行内 signal 带到另一个会话
```

#### Scenario: NSH-31 侧栏列表保持虚拟化与操作
```gherkin
Given 大量会话和长标题
When 搜索、滚动、拖拽重排、重命名、右键菜单
Then 只渲染可见行，过滤与重排按领域 id 保持状态
And 行的主操作可见，其余动作在菜单/行尾动作中，不依赖 hover 才能存在
And 长会话标题保持单行，从中间省略并保留首尾
```

#### Scenario: NSH-32 右侧运行面板保持 ADR-080
```gherkin
Given 运行面板展开且焦点在某个格
When 拖宽、收起、切标签或点另一格
Then 面板宽度按当前视口夹取
And 只有“面板展开 + 活动标签 + 聚焦格”驱动探针采样
And 收起销毁面板视图并停采样，再展开从 ProbeHandle 重建
```

#### Scenario: NSH-33 模态与浮层的 Esc 顺序
```gherkin
Given 设置模态里打开一个下拉
When 点模态空白、点外部、按一次 Esc、再按一次 Esc
Then 空白点击不关模态；外部点击只收下拉
And 第一次 Esc 收下拉，第二次 Esc 关模态并归还焦点
```

#### Scenario: NSH-34 设置页应用语义不变
```gherkin
Given 设置页有已保存值与未应用草稿
When 修改多个分类后应用，再改出一个非法值
Then 应用成功不关闭模态；非法值定位到所属分类并显示行内错误
And 保存失败不回滚已生效界面，但明确报错
And “恢复本页默认”只重置当前分类
```

#### Scenario: NSH-35 WSL 管理页在 Windows 保持功能
```gherkin
Given Windows 有零个或多个 WSL Distribution
When 打开管理页、新增安装、设置分发版、查看版本、关停 WSL、强制关停
Then 列表行主体打开分发版设置；行尾只有「连接」与非默认项的「默认」
And 默认分发版置顶并在名称后显示星标，运行中/已停止圆点图标按列表状态显示
And 标题行右侧「WSL 操作」菜单显示更新/关停/强制关停与版本/内核信息
And 底栏左侧为「新增 WSL / 刷新列表」，中间显示进行中/待确认/结果，右下为「关闭」
And 分发版设置页的终止在动作区、删除在「管理操作」组末尾
And Esc/遮罩先退子页/菜单再关管理页
And 目录选择使用 nsh 原生文件选择器
```

#### Scenario: NSH-36 探针与前台进程确认
```gherkin
Given 本地 Shell 格运行子进程
When 打开运行面板、查看详情、关闭会话
Then 进程树/端口/资源按现有采样数据显示
And 关闭确认在点击时实时查询前台子进程与备用屏
And 探针错误、空态和取消路径都有可见反馈
```

#### Scenario: NSH-37 通知与 toast 语义保持
```gherkin
Given 活动标签与后台标签的前台程序分别发出 OSC 通知
When 通知到达
Then 活动标签使用窗口级 toast，后台标签只点亮侧栏标记
And 通知正文不进入日志或磁盘
```

### Feature: 测试、移除与发布门禁

#### Scenario: NSH-38 headless 测试可驱动真实组件
```gherkin
Given nsh-testing 启动应用根
When 按 test id/可见文本操作、输入、按键、点按、布局查询
Then 可断言窗口、模态、菜单、列表、输入、焦点和几何
And 合成输入不需要真实窗口句柄
```

#### Scenario: NSH-39 当前实现不再引用 gpui
```gherkin
Given 完成迁移的工作区
When 搜索 Cargo、Rust 源码、测试、Taskfile/CI 与当前实现文档
Then 没有 active 的 gpui import、依赖、测试宏或构建步骤
And 历史文档可以保留 gpui 记录，但必须明确标注“GPUI 时期（历史资料，不作为当前实现指令）”
And 该标注只说明历史来源，不能作为恢复 gpui、保留第二套 UI 或继续沿用的依据
```

#### Scenario: NSH-40 三平台构建与人工交互验收
```gherkin
Given macOS 14+、Windows 10 1809+ 或 Linux GTK 4.14+ 环境
When 执行 cargo check --all-targets 与 task install，再人工操作
Then 窗口控件、菜单、IME、宽字符、鼠标/Shift、选区、图片、主题、字体特性和最少窗口均通过
And 未验证项在 platform-verification.md 明确记录，不宣称三平台全绿
```

#### Scenario: NSH-41 主题面板行内容左对齐
```gherkin
Given 顶栏三点色板打开右上角主题面板
When 查看字母序主题行
Then 每行「色板 + 主题名」从行首左对齐，不整体居中
And 点击任一项立即换肤并保持面板打开
```

#### Scenario: NSH-42 桌面模态使用淡入
```gherkin
Given 桌面端居中式 Dialog（设置、快捷键、进程详情、WSL 管理）
When 打开或关闭
Then 使用 ModalAnimation::Fade，不出现自底向上的 Slide
And reduce-motion 由 nsh 组件处理，终端网格不参与装饰动效
```

## 场景 → 测试映射

测试列只列仓库中真实存在的自动化测试，不再写“实施目标名”。`auto` 只表示所列
测试已经落地，不等于整条场景已经完成；仍需人工、对应平台或性能验收的行必须
保留 `manual-unverified` / `platform-unverified` / `perf-unverified` 标记；没有
可执行证据或仍受决策门约束的行写 `unverified`。该表由
`bdd_mapping_names_only_existing_tests_and_marks_unverified_evidence` 元测试守门。

| 场景 | 现有自动化测试 | 状态 | 未验证证据 |
|---|---|---|---|
| NSH-01 | `workspace_has_no_gpui_dependencies` | auto | — |
| NSH-02 | `nsh_is_confined_to_app_and_ui` / `domain_crates_have_zero_nsh_or_gpui_source_references` | auto | — |
| NSH-03 | `nsh_versions_are_pinned_as_one_set` | auto | — |
| NSH-04 | `platform_minimums_are_declared` | auto + platform-unverified | macOS、Windows、Linux 实机安装与启动未执行。 |
| NSH-05 | `standalone_uses_native_platform_backend` | auto + platform-unverified | 三平台原生窗口创建未实机确认。 |
| NSH-06 | 无 | manual-unverified | hook CLI 先于平台与诊断初始化的启动冒烟需人工执行。 |
| NSH-07 | `app_mounts_and_switches_theme` / `every_builtin_theme_maps_every_token_nsh_reads` / `the_mapping_is_a_parseable_nsh_theme` | auto + manual-unverified | 成帧视觉一致性与 worker ColorScheme 同步未人工核对。 |
| NSH-08 | 无 | unverified | 尚无页面视觉值源码 lint。 |
| NSH-09 | `compact_size_bundles_are_adr_values` / `the_control_scale_is_ordered` | auto | — |
| NSH-10 | `modals_and_dropdowns_keep_their_layout` | auto + manual-unverified | Tab 顺序、Enter/Space 激活与焦点归还仍需真人键盘验收。 |
| NSH-11 | `run_panel_defaults_open_toggles_and_follows_focused_pane` / `clicking_and_cycling_split_panes_moves_app_focus` | auto + manual-unverified | 工具栏与侧栏点击不抢终端焦点未完整覆盖。 |
| NSH-12 | `terminal_shortcut_set_is_complete_and_has_no_duplicate_keys` / `bindings_restore_physical_symbols_without_changing_the_table` / `reference_shows_the_physical_non_macos_symbol_keys` / `app_mounts_and_switches_theme` | auto | — |
| NSH-13 | `every_pointer_shape_maps_to_a_nsh_cursor` / `the_control_scale_is_ordered` | auto + manual-unverified | SVG、手型光标与动效观感需实机验收。 |
| NSH-14 | `app_mounts_and_switches_theme` | auto + manual-unverified | macOS 红绿灯、Windows/Linux caption 与拖动区需实机验收。 |
| NSH-15 | `roundtrips_the_disk_schema` | auto + manual-unverified | 平台窗口几何恢复与 workspace 旧字段行为未实机核对。 |
| NSH-16 | `narrow_window_clamps_sidebar_and_run_panel` | auto | — |
| NSH-17 | `snapshot_lines_are_exposed_to_the_terminal` | auto | — |
| NSH-18 | 无 | unverified | 尚无帧泵合并与关闭销毁的直接测试。 |
| NSH-19 | `ime_text_is_typed_into_the_pty_verbatim` | auto + manual-unverified | 真实中文输入法组合、提交与取消未人工验收。 |
| NSH-20 | `legacy_forwarded_keys_match_the_worker_encodings` / `kitty_forwarded_keys_match_the_worker_encodings` / `app_shortcuts_and_reserved_keys_are_never_forwarded` / `ghostty_keys_follow_the_core_for_every_kitty_flag` | auto | — |
| NSH-21 | `mouse_gestures_are_reported_only_when_the_program_asked` / `shift_bypasses_mouse_reporting_for_local_selection` / `mouse_reporting_reaches_the_program_instead_of_selecting` / `scroll_uses_history_and_user_input_returns_to_output` | auto | — |
| NSH-22 | `paste_encoding_follows_the_backend_core` / `ghostty_paste_bytes_come_from_the_core` | auto | — |
| NSH-23 | `resize_carries_cell_pixels_to_the_core` / `first_resize_sets_size_and_other_commands_are_deferred_in_order` / `resize_gate_applies_the_first_command_immediately` | auto | — |
| NSH-24 | `block_geometry_covers_every_block_element` / `lines_shades_and_blocks_use_the_expected_geometry` / `block_runs_use_geometry_only_when_undecorated` | auto + implementation-deferred | 块元素几何通过；留白延伸/prompt/Powerline 例外 deferred。 |
| NSH-25 | `kitty_images_follow_transmit_scroll_delete` / `kitty_layers_and_multiple_placements_share_pixels` / `restored_images_keep_their_placements` / `image_generation_change_invalidates_cached_frames` | auto + manual-unverified + platform-unverified | macOS/Linux 实际图像探针未执行；Windows ConPTY 无图是既有边界。 |
| NSH-26 | `file_links_resolve_relative_paths_against_the_session_cwd` / `search_reaches_scrollback_and_reports_highlight_in_frames` / `every_pointer_shape_maps_to_a_nsh_cursor` / `jump_mark_command_moves_the_viewport_through_the_worker` | auto + manual-unverified | 悬停下划线、搜索高亮、光标与回看标记的视觉观感未人工验收；SGR 下划线变体/颜色与块光标文字反相受 nsh API 限制，当前降级。 |
| NSH-27 | `effective_features_merge_ligatures_and_lenient_manual_pairs` / `font_features_validation_rules` / `effective_font_sizes_are_clamped_to_their_ranges` | auto + manual-unverified | 连字、OpenType 特性与缺字回退的实际渲染未人工验收。 |
| NSH-28 | `perf_input_p95_under_flood` / `perf_eight_sessions_run_concurrently` | perf-unverified | 性能验收门控尚未按 runbook 执行。 |
| NSH-29 | 无 | unverified | 仅在 Terminal 方案未过门槛后启用，当前决策门未触发。 |
| NSH-30 | `clicking_and_cycling_split_panes_moves_app_focus` / `sessions_keep_independent_state` / `split_and_close_keep_the_tree_consistent` / `pane_focus_cycles_in_tree_order_and_wraps` | auto | — |
| NSH-31 | `sidebar_filter_menu_and_drag_swap` / `long_session_titles_use_middle_ellipsis` / `drag_target_moves_by_row_heights_and_clamps` | auto + manual-unverified | 列表虚拟化与键盘焦点流未完整自动验证；中间省略的实际字形观感未人工验收。 |
| NSH-32 | `run_panel_defaults_open_toggles_and_follows_focused_pane` / `run_panel_effective_width_yields_to_the_terminal` / `probe_runs_only_for_the_open_panel_and_focused_entry` | auto | — |
| NSH-33 | `modals_and_dropdowns_keep_their_layout` | auto + manual-unverified | 焦点归还与多层浮层组合仍需真人键盘验收。 |
| NSH-34 | `edited_values_write_every_field_and_keep_the_theme` / `settings_survive_a_round_trip` / `store_applies_edits_and_persists_to_its_own_path` | auto + manual-unverified | 应用不关模态、保存失败与恢复默认的完整交互未人工验收。 |
| NSH-35 | `wsl_version_summary_splits_the_first_two_lines` / `wsl_version_summary_falls_back_to_what_exists` / `conf_bool_display_uses_official_defaults` / `conf_bool_toggle_writes_explicit_opposite` / `wsl_session_runs_distro_shell_from_home_and_exits` / `wsl_manager_content_does_not_collapse` | auto + manual-unverified + platform-unverified | 该自动化用例只断言列表不塌缩、标题菜单可开合与 Esc 退层；行操作组合、终止/删除入口和真实分发版安装仍未人工验收。 |
| NSH-36 | `run_panel_defaults_open_toggles_and_follows_focused_pane` / `probe_runs_only_for_the_open_panel_and_focused_entry` / `modals_and_dropdowns_keep_their_layout` / `foreground_probe_reaches_the_ui_and_tracks_child_programs` | auto + manual-unverified | 关闭确认对真实前台子进程的实时查询未人工验收。 |
| NSH-37 | `notification_text_joins_a_non_empty_title` / `ghostty_desktop_notification_request` / `progress_badge_maps_each_osc_state` | auto + manual-unverified | toast 与后台侧栏标记的对应关系、持续时长及“不落盘”需人工核对。 |
| NSH-38 | `app_mounts_and_switches_theme` / `modals_and_dropdowns_keep_their_layout` / `run_panel_defaults_open_toggles_and_follows_focused_pane` | auto | — |
| NSH-39 | `no_gpui_remaining_in_code_or_tests` | auto | — |
| NSH-40 | 无 | manual-unverified + platform-unverified | 三平台 cargo check、task install、启动与人工清单均未完成。 |
| NSH-41 | `theme_options_stay_left_aligned` | auto + manual-unverified | 主题行左对齐有 headless 布局断言；实际观感未人工验收。 |
| NSH-42 | 无 | manual-unverified | Fade 入场与 reduce-motion 观感尚无自动化证据。 |

## 验收门禁

1. `cargo fmt` 无差异。
2. `cargo clippy --workspace --all-targets` 0 warning。
3. `cargo test --workspace` 全绿；headless 测试不依赖真实窗口。
4. Windows 当前平台 `cargo check --all-targets`；macOS/Linux 各记录一次
   `cargo check --all-targets` 或在本机/CI 完成，并在
   `platform-verification.md` 写明范围。
5. `task install` 至少各平台人工验证一次；macOS 包内 Info.plist 下限为 14.0
   （由 `nsh.json` 的 `macos.infoPlist` 声明，nsh package 生成）。
6. 终端 BDD（CORE/UX/RS/GX）在 nsh 接缝下复跑；任何偏离单独列在汇报，
   不得用“UI 框架迁移”作为行为回退理由。
7. 人工验收至少覆盖 IME、宽字符、鼠标/Shift、选区、图片、字体特性、菜单、
   标题栏、最少窗口与字体缩放。
8. NSH-24 的留白延伸与 NSH-26 的下划线变体/块光标反相为
   implementation-deferred；不计入已验收能力，三平台与人工项仍按 NSH-40
   保持 unverified。

## 文档同步

| 文档 | 动作 |
|---|---|
| `decisions/081-nsh-ui-rewrite.md` | 新增并接受 |
| 本文 | 新增迁移 BDD |
| `context/nsh-ui-rewrite-design.md` | 新增实施设计 |
| ADR-001/003/007/008/057/072/074 | 修订段：只改 UI 框架实现，保留 worker/行为语义 |
| `context/requirements.md` | UI 基线改为 nsh 0.12/nsh-ui 0.3，登记平台下限 |
| `context/ui-guidelines.md` | 控件来源改 nsh-base/nsh-ui，保留语义与紧凑档位 |
| `context/development.md`、`AGENTS.md` | 实施阶段同步目标依赖图与工作规则 |
| `platform-verification.md`、`manual-acceptance.md`、`todo.md` | 记录三平台构建与人工验收，删已迁移 gpui 待办 |
| `THIRD_PARTY_NOTICES.md` | 加入 nsh/nsh-ui 的 Apache-2.0 声明 |
