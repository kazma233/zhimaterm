# 073：nsh 迁移后的功能对齐批次

状态：已接受（2026-12-09）

## 背景

ADR-072 把桌面 UI 迁到 nsh 0.8.1 后，worker 与领域层几乎原样保留，但视图层
留下了几类与 GPUI 基线不一致的行为：终端按键由 nsh 自行编码、字体/Shell/
编辑器候选退化为文本框、工作区恢复丢 WSL 发行版、SFTP 与运行中转发缺少
若干入口、块元素等终端保真项只按字形绘制。本轮按「功能不变，UI 允许按
框架特性调整」的口径逐项对齐，并把 nsh 0.8 公开 API 做不到的部分记成
明确限制，而不是静默降级。

## 决策

### 1. 终端输入：worker 重新接管编码，UI 只做按键分流

- 保持 ADR-003 的所有权：VT 模式与字节编码只在 worker。快照新增
  `kitty_disambiguate`，与 `application_cursor`、`bracketed_paste` 一起
  作为 UI 按键分流的唯一依据。
- `terminal_input` 生成一张「nsh 编不对的键」表：Insert、修饰 F 键、
  修饰 Enter/Tab/Backspace/Esc、Ctrl/Alt+文本键、Ctrl+Space，以及 kitty
  下必须改报 CSI u 的键。命中时转成 `KeyInput` 走 `Session::key`；
  应用快捷键与 reserved 键在生成时过滤，纯文本与 IME 仍由 nsh 发送。
- 表用 `on_key_with(OverFocused::Always)` 注册，只在终端真实持焦时挂载；
  失焦、切格、搜索/模态打开即卸载，不会抢侧栏或输入框的键。
- 焦点上报改成边沿事件：窗口激活、格焦点、搜索/模态共同决定布尔值，
  `report_focus` 去重后交给 worker 的 `encode_focus`；切格/切标签/失焦
  会显式发 `false`。
- 已知限制：Windows/Linux 的 reserved 键（Ctrl+Q、F11）与 nsh 的
  `Keystroke` 规范化拿不到非 US 布局的 `key_char`；粘贴路径仍由 nsh 的
  `Term::paste` 处理，ESC 清洗与 bracketed paste 口径尚未完全回到
  worker。

### 2. 设置页：恢复下拉，诚实保留不可用项

- 新增 `zhimaterm-ui::fonts`：fontdb 扫描系统家族，nsh `measure_text`
  实测窄/宽步进复核等宽；终端字体与界面字体都从候选下拉选择，不再手输
  `Menlo`。Shell/编辑器候选复用 `local::shells` / `local::editors`，
  三态（系统默认/候选/自定义）与 GPUI 基线一致。
- 四个下拉共享受控 open，同一时间只开一个；模态的 Enter/Esc 让位给
  展开的下拉。nsh Select 默认不带外观：浮层用 `popup_style` 补底色/描边/
  圆角，行用 `item_class` 补内边距与 hover/selected 底色，不再是透明文字
  叠在表单上。
- 页面标题与字段标签后的「?」说明改走 `HoverCard`（`popup_style` + 内容
  自带底色/描边/阴影）：nsh 的 hint tooltip 在桌面端不画气泡背景，长说明
  会直接叠在表单上；悬停说明按钮即展开限宽说明卡。
- ⌥ 作为 Alt 只在 macOS 渲染；Windows 的「新会话」页恢复
  「PowerShell 工作目录同步」开关，并纳入应用/恢复默认的字段集合。
- 「会话记录」页展示回滚目录完整路径，点击路径建目录并用系统文件管理器
  打开；每页末尾恢复「恢复本页默认」按钮（原来只创建了按钮未挂进树）。
- 「应用」按钮只在表单值与最近一次应用（或打开时）不同时用主按钮高亮；
  干净态仍是可点的次按钮（重复应用无操作），应用成功后基线推进、按钮
  自动失去高亮。校验失败按有改动处理，方便用户停在错误上重试。
- nsh standalone 启动没有运行时 rem 根，也未暴露 `AppView::set_font_scale`：
  界面字号用 `zhimaterm-ui::scale::ui_text` 按比例缩放自绘文字（nsh 的
  font_scale 口径：只缩放文字，控件尺寸与间距不跟随）；界面字体在根视图
  显式设置，避免被 nsh 的 host `font-sans` token 覆盖。
- nsh Terminal 的字体度量在挂载时进入虚拟列表，单纯更新 props 不会重排
  已挂载的列表：终端字体/字号/行高变化时换承载节点的 key 强制重建视图侧
  列表，快照仍归 worker/entry 持有。OpenType 特性串仍只保存不渲染。

### 3. 业务视图补齐

- WSL：工作区恢复在 Windows 上按原发行版重建 `LocalShell::Wsl`；新增
  管理页（列表/连接/设默认/终止/删除/全部关闭/更新/版本）。管理页只展示
  `wsl --version` 的首行版本号，列表按内容高度出现并限高滚动，少量分发版
  时不再留下固定 320 高度的空白区。在线安装与发行版 `wsl.conf` 设置仍待
  后续批次（已于下方修订补齐）。
- 会话 signal 的 owner：从模态里打开的会话（WSL/SSH/本地新标签）必须在
  `AppState` 的根 owner 下创建 Tab 与 `SessionEntry` 的 signal；模态关闭会
  销毁其 owner，若信号挂在模态 owner 上，侧栏行与终端会在连接成功后立刻
  失效（表现为空白会话）。
- 会话：右键重命名（空串恢复自动标题）；会话行拖拽排序按 id 换位，
  活动标签按 id 保持，过滤列表用拖拽开始时的可见顺序换算目标。
- SFTP：重命名、覆盖确认、目录上传/下载入口接回；一次选多个文件时用
  待确认队列逐个确认；上传目录按合并语义，下载目录带覆盖确认。
- 端口转发：运行段改为结构化 `ForwardRuleView`（监听端口/失败/关闭/
  活跃连接），终端格右上角浮层支持新增/删除与「保存到连接」回写；
  回写按 host/port/user 匹配保存连接。新增规则 id 按当前表递增。
- 运行段本地进程行补 PID 与命令行/路径副行，端口行显示进程名并可点开
  进程详情；SSH 的 30 槽迷你曲线与独立端口详情仍待后续。
- 连接表单里的离线转发规则编辑仍沿用迁移前状态，不在本批补齐。

### 4. 终端保真：能叠加的用 app 层覆盖层补回

- 块元素/制表线：几何表从 GPUI 基线原样移植到 `terminal_geometry`；
  无下划线/删除线的块 run 隐藏字形，由 canvas 按格画矩形与灰度。
- 链接：悬停走快照 `run.link`，命中时提升下划线；⌘/Ctrl+点击 URL 用
  `open_url`，不把这一下发给 PTY。文件路径打开仍待接回。
- 光标：形状用 `cursor_class` 的宽/高类模拟 Beam/Underline，闪烁用
  500ms 开关，键入复位为亮；块光标的文字反相与窗口非激活空心 nsh 0.8
  做不到。
- 回看标记：滚轮离开实时视图时锚定内容行，在左侧 6px 留白画 4px
  标记，滚动停止 1s 后消失；10 行渐隐拖尾未实现。
- Kitty 图像：按层过滤并按 z 排序，BelowBackground/AboveText 叠加在
  Terminal 前后；BelowText 放在 Terminal 之前作为近似（没有背景抑制，
  部分透明图会看到格底色）。位图按 (image_id, generation, source) 缓存，
  裁剪在 app 侧完成；32 MB 预算与严格三层 z 序未实现。

### 5. 复用 GPUI 基线的单色 SVG

- 侧栏 SSH/本地会话与顶栏快捷键/设置入口改用 `crates/app/assets/icons` 下
  已在仓库里的 SVG，不再用 `⇋`/`＋`/`⌘`/`⚙` 字形占位；资产根节点补
  `fill="currentColor"`，nsh `svg()` 用元素文字色解析 `currentColor`，主题
  切换不需要另做染色。
- 设置页终端核心选择器用 Ghostty/Alacritty 品牌图（按原色绘制，保留渐变），
  与 GPUI 基线的图标单选一致；名称仍跟随选中态换色。
- 图标按钮共用 `zhimaterm-ui` 的外框与 tooltip（新增
  `header_icon_svg`），保持与文字图标按钮一致的命中区与无障碍标签。

## 后果

- 终端输入语义回到 ADR-003：Kitty CSI u、Option-as-Alt、焦点上报由
  worker 决定；nsh 升级后需用 `terminal_input` 的测试与 headless 优先级
  测试复核。
- 设置页恢复候选选择，终端字体不会因输错而静默回退；界面字体与界面字号
  会生效（字号只缩放文字，控件尺寸/间距不跟随），OpenType 特性串仍为
  「已保存、未渲染」。
- WSL 恢复、重命名/排序、SFTP 重命名/覆盖/目录传输、运行中转发编辑
  恢复可用；WSL 安装/发行版设置已于下方修订补齐，SFTP 覆盖原子提交
  仍按原待办跟踪。
- 块元素、图像、链接、光标、回看标记都有 app 层实现，但 nsh Terminal
  内部层序不可插：BelowText 背景抑制、光标永远压在最上层、块光标文字
  反相、严格 32 MB 图像预算仍是已知差异。
- 新增依赖：`crates/ui` 直接依赖 fontdb 0.24（本就在锁文件里，经 usvg
  传递引入）；领域 crate 仍零 UI 框架依赖。

## 备选方案

- **fork nsh-base 的 Terminal**：能一次解决输入钩子、层序、光标与字体
  特性，但每次 nsh 升级都要 rebase，且会把 UI 框架内部复制进本仓；本轮
  不做，保留为上游能力到位前的最后手段。
- **继续让 nsh 自行编码按键**：无法恢复 Kitty disambiguate、Option-as-Alt
  与焦点上报，且与 ADR-003 的编码所有权冲突，拒绝。
- **把字体特性映射到 nsh 的 5 个命名 variant**：语义不等价（没有 calt/
  zero/ss01），会造成「看起来生效」的假象，拒绝。
- **等上游暴露 `AppView::set_font_scale`**：能一次把文字与由文字撑开的盒子
  都按比例缩放；standalone 入口目前拿不到 `AppView`，本轮先用
  `ui_text` 按 nsh font_scale 的语义缩放文字，避免继续「保存了但看不见」。

## 修订（2026-12-09：WSL 管理补齐批次）

§3 的 WSL 条目收尾：管理页补齐 GPUI 基线的全部操作面——「新增 WSL」
在线安装（候选下拉/安装位置目录选择/自定义名/自定义用户名/磁盘大小/
三档位，装后用户名落地与 `--no-launch` 后终止按基线顺序）、行内「设置」
（`/etc/wsl.conf` 分组 GUI + `--manage` 稀疏/调整大小/移动）、强制关闭、
行主体点击开会话、默认 tag 与运行中 chip、副行补家族/WSL大版本/安装
路径、顶部版本恢复两行（WSL 版本 + 内核版本）、忙碌态全钮禁用；入口
图标改用与本地同一控制台 SVG + accent 色（`header_icon_svg_accent`）。
与基线的形态差异（功能不变、按 nsh 机制调整）：子模态改同一卡片内三
视图换页（`WslView` 信号在外壳，Esc/遮罩退一层回列表，见 ADR-056 的
nsh 接续口径），叠放确认/提示 Dialog 改页内确认条与红字/普通横幅，
目录选择由 GPUI 的 rfd 换 nsh `file_dialog`（无新依赖）；领域层
`local::wsl` 未动。领域层纯逻辑（枚举/解析/合并/安装参数）沿用既有
单测，新增视图侧测试只守版本摘要与 wsl.conf 布尔草稿语义。

## 修订（2026-12-10：设计尺度与图标收口）

§2 中「界面字号用 `scale::ui_text` 按比例缩放」的调用方式被 ADR-075 §1
取代：字号收为 `text_caption/text_meta/text_body/text_title` 四档语义角色，
`ui_text` 改为私有；缩放语义（只缩放文字、控件尺寸/间距不跟随）不变。
§5 的文字图标按钮 `icon_button`/`header_icon_button` 已删除，通用图标统一走
`widgets::icon(markup, size)` 的 SVG；响铃、目录/文件、进程树与删除按钮不再
使用字形或 emoji（ADR-075 §2）。
