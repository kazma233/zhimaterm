# ADR-065：kitty 图像协议接入（静态图闭环）

状态：已接受（2026-11-29）

## 背景

[requirements §3.3](../context/requirements.md) 将 Kitty 图像协议列为「首版不包含、
未来作为独立模块评估」的后置项。本次启动评估并接入，评估先澄清了一个事实：

ADR-051「构造即关 glyph（kitty graphics）协议」把**两个互不相干的协议**混为一谈。
对照 pin vt-1.0.0 头文件（`vt/terminal.h` OPT 表）：`set_glyph_protocol_enabled(false)`
关的是 ghostty 的 **APC 自定义字形协议**（`GLYPH_PROTOCOL=25`，默认关，改变格子
字形绘制）；**kitty 图像协议**（`ESC _ G` 序列）由 `KITTY_IMAGE_STORAGE_LIMIT=16`
治理，**默认开启**（存储上限默认 10 MB，置 0 才整体关闭）——即 ghostty 后端此前
一直在接收并存储图像对象，只是适配层没有任何读路径，图像既不显示也不可见。

alacritty 上游无图像能力（原样接入，不修）；默认后端切换仍按 ADR-060 步骤 2
闸门，本 ADR 不改默认后端。

## 决策

### 1. 范围：静态图闭环

- 支持：RGBA/RGB/PNG 传输（含分块续传）、普通放置（含 `C/S/T` 裁剪矩形）、
  三层 z 序（背景下/文字下/文字上）、随滚动进历史与回看重绘（见决策 2 的
  视口采集口径）、删除命令、1049 主备屏隔离（备用屏图像随屏丢弃）。
  > 2026-11-30 实机验收修订：RGB/RGBA 直传与分块续传成立；PNG 直传验收时
  > 未生效（核心的 PNG 解码钩子未接），当日已修——见文末「修订」段 2。
- 后置（记账，不做）：动画（`animation_tick` 与多帧合成——需要跨 worker/视图的
  周期重绘调度，另行评估）、file/temp-file/shm 加载介质（默认关，维持）、
  存储上限用户设置（用核心默认值）。
- 存储上限显式设 10 MB（与核心默认同值；显式取值与 alacritty 后端
  「策略值不依赖隐式默认」的口径一致）。
- 放置模板需要核心的像素尺寸：`set_cell_pixels` 只同步共享层的应答输入，
  核心侧尺寸随 `resize()` 才写入——worker 的 Resize 命令两者都带，生产
  路径无缺口；测试与任何直接使用方都必须先设格像素再 resize。
  > 2026-11-30 实机验收修订：「生产路径无缺口」验收时不成立——启动路径不经
  > `apply_resize`，新会话在窗口尺寸变化前不显示图像、像素查询不应答；
  > 当日已修，见文末「修订」段 1。
- APC 字形协议维持关闭：它改变格子字形绘制，本仓渲染路径不消费其状态；
  保留构造时关闭调用，注释修正为实际语义。

### 2. 数据链路：渲染态图像迭代器为权威源

- 「画在哪里」只信渲染态：`render.update()` 后读
  `RENDER_STATE_DATA_IMAGE_ITERATOR`（放置含视口列/行、格宽高、格内偏移、
  像素尺寸、裁剪矩形、层、z）；`IMAGE_PLACEMENTS_GENERATION` 未变则跳过重读。
  放置坐标已按当前回看偏移折算成视口坐标，快照直接携带，视图不再做
  display_offset 换算。
- **渲染态按视口采集**：列表只含与捕获行（视口 + overscan）相交的放置。
  图像随内容滚出视口后从快照消失，回看（视口移动）重新出现——存储里的
  图像不丢，这是核心「不要同时画存储」的口径。随之两个推论：滚动会改变
  放置坐标，代数随之变化；全部图像不可见时列表为空、代数不变。视图纹理
  缓存因此不按「不在列表」逐出（否则回看滚动抖动），按字节预算整体清空。
- 「画什么」按 `image_id` 从存储句柄（`TERMINAL_DATA_KITTY_GRAPHICS=30`）读
  像素。像素是借用指针（下次变更性调用前有效），读路径即取即拷贝。
- 后端持 `image_cache`（键 `image_id`，存 `generation` + RGBA `Arc<[u8]>`）：
  `IMAGE_GENERATION`（像素代数）不变则复用，避免每帧整图 memcpy。generation
  变化即换帧，旧纹理自然失效。
- 像素统一归一为 RGBA8（RGB/GRAY 系格式展开），`Arc` 共享：同一图像多放置、
  快照跨帧引用都不拷贝位图本体。快照只带放置元数据 + `Arc` 位图引用，
  帧通道与 worker 零改动。
- FFI 最小集 6 函数：render 态图像迭代器 4 个（new/free/next/get）+ 存储侧
  2 个（`kitty_graphics_image`/`image_get`；存储句柄经 `terminal_get` 借用，
  存储级代数查询由放置列表代数覆盖，不接 `kitty_graphics_get` 与
  `animation_tick`）。

### 3. 渲染：视图纹理缓存 + 网格分层绘制

- 视图持纹理缓存（键 `(image_id, generation, source_rect)`，同图多裁剪
  各成一张），有界淘汰：字节预算 **32 MB/视图**，超限整体清空（与
  `OffsetsCache` 同纪律）。不按「不在快照」逐出：渲染态按视口采集，
  回看滚动会让图像反复进出列表，按缺失逐出会把纹理抖出（决策 2）。
  RGBA→BGRA 字节交换在构造 `RenderImage` 时一次完成（gpui 解码路径同款）。
- `GridPainter::paint` 按层拆序：`BelowBackground` → 背景/搜索高亮 →
  `BelowText` → 字形/装饰 → `AboveText` → 光标 → IME/回看标记。光标单独
  一趟重画（块状光标连文字一起），保证三层图像都在它下面。放置矩形 =
  视口原点 + 视口列/行 × 格尺寸 + 格内偏移；可见区用网格 `bounds` 与
  放置矩形求交（`paint_image(bounds, placement_rect, ...)`）。放置可以
  按完整尺寸越过视口（overscan、fixed/relative 的负坐标），不能拿放置
  矩形自己当裁剪区。
- `source_rect` 裁剪图（同图多裁剪）在纹理缓存键内预裁剪成独立纹理。

## 已知有意分歧

| | alacritty 后端 | ghostty 后端 |
|---|---|---|
| 图像协议 | 上游不解析，发图序列原样忽略（无应答、无放置） | 接收存储并显示 |
| 缺省动作 `a=t` | — | 仅传输不显示（kitty 规格的缺省语义，`a=T` 才传输并显示） |

程序经 `ESC _ Gi=1` 探测无应答即不发送图像，alacritty 后端不产生可见差异。
缺省动作 `t` 只传输、不显示是 kitty 规格本身，不是本 pin 的分歧；依赖
显示效果的客户端须显式发 `a=T`（`chafa`/`timg` 等工具的实机口径见人工
验收清单）。

## 后果

- `TerminalSnapshot` 新增 `images` 字段；契约测试整快照对比、fuzz 与回放
  一致性断言随之覆盖图像放置。
- 视图内存新增纹理副本：核心存储 ≤ 10 MB，视图纹理缓存按 32 MB/视图
  封顶（多代像素与多裁剪共用一个预算），另加 GPU 上传副本。
- FFI 绑定 +10 函数与载荷类型（图像迭代器 4 + 存储读取 2 + build_info 1 +
  PNG 解码钩子 3）；`libghostty-vt-api-notes` 的「刻意未接函数族」相应收窄。
- 动画依赖的周期重绘调度不存在，动图静态显示首帧——后置项启动时需先立
  重绘调度机制再接 `animation_tick`。

## 验证

- 契约测试（按 `image_protocol_enabled` 分档，未启用档断言消费并忽略）：
  `kitty_images_follow_transmit_scroll_delete`（放置几何、滚出视口、回看、
  1049 隔离、按 id 删除）、`kitty_png_transmission_decodes_to_rgba`（RGBA
  alpha、RGB 展开、坏 PNG 拒绝）、`kitty_layers_and_multiple_placements_share_pixels`
  （三层 z 序、同图多放置共享位图、`d=A`）、
  `kitty_source_rectangle_reaches_the_placement`（源矩形裁剪）、
  `kitty_chunked_transmission_completes_the_image`（分块续传）、
  `kitty_replacing_an_image_refreshes_the_pixels`（同 id 重传先删旧放置、
  重新放置用新像素）。fuzz/回放一致性断言补位图长度不变量。
- 收尾检查：`cargo fmt` + `cargo clippy --workspace --all-targets` +
  `cargo test --workspace`。Windows 本地 PowerShell 的 `session_e2e`
  有环境性失败（PSReadLine 丢回车，清单见 [todo](../context/todo.md)），
  与本功能无关；其余 target 全绿。
- 实机人工验收（[todo](../context/todo.md)）：ghostty 后端 `chafa`/`timg` 看图、
  回看滚动重绘、纯文本程序零回归、alacritty 后端发图序列不 panic。
  `chafa`/`timg` 应按 kitty 规格显式发 `a=T`；若实测不显示，先查工具发送的
  动作键，不要归因到缺省动作。

## 修订（2026-11-30 实机验收）

Windows 实机、ghostty 后端、SSH 会话，computer-use 驱动（逐项记录见
[platform-verification](../context/platform-verification.md)）。上文决策 1 的
两处表述以本段为准，原文不改写。

1. **启动路径不设格像素（已修，2026-11-30）**。ADR-046 的尺寸就绪开工
   流程里，worker 的 `await_layout` 消费首个 Resize 拿到行列与格像素，但只按
   行列建模型——`set_cell_pixels` 只在 `apply_resize` 调用。画布按几何判重，
   窗口不变就不再有 Resize，核心格像素停在 0×0：新会话发图只有文本，`CSI 14t`
   （文本区像素尺寸）不应答，改过窗口大小后才恢复。现象：清理诊断代码前的
   临时日志 `gen=0 BUT storage ids=[1]`；回归测试修复前断言 14t 应答为空。
   修法：几何整体落到模型——`TerminalCore::resize` 一次带行列与格像素（后端
   不再有单独的格像素入口），模型新增 `apply_geometry` 作唯一入口，
   `resize`/`set_cell_pixels` 是沿用另一半当前值的包装；worker 的启动
   （`new_terminal`）与 `apply_resize` 同走它，调用顺序不再重要。回归测试：
   `startup_geometry_reaches_the_core_before_any_resize`（经 worker 启动
   路径：14t 应答 + 未 resize 即放置）、
   `cell_pixels_apply_without_a_following_resize`、
   `resize_carries_cell_pixels_to_the_core`。
2. **PNG 直传未生效（已修，2026-11-30）**。验收时 `f=100` 回
   `EINVAL: unsupported format`：libghostty-vt 的 PNG 解码是进程级钩子
   `ghostty_sys_set(GHOSTTY_SYS_OPT_DECODE_PNG, fn)`，不装则 PNG 恒被拒
   （`include/ghostty/vt/sys.h`；`src/terminal/Terminal.zig` 对
   `kitty_image_loading_limits` 的注释），FFI 生成器的精确 allowlist 未纳入该族。
   修法：allowlist 增 `ghostty_sys_set`/`ghostty_alloc`/`ghostty_free` 与
   `GhosttySysOption`/`GhosttySysDecodePngFn`/`GhosttySysImage`（该次再生成
   在此前图像 API 已落盘后为纯新增；全量绑定 diff 中旧枚举的底层类型变化
   见修订段 9）；`vt.rs` 实现解码回调——`image` 的 png 特性解码后用库的分配器出
   RGBA8 缓冲，`GhosttyCore::new` 经 `Once` 安装（进程级，不随终端实例）。
   注意 `ghostty_sys_set` 的 `value` 是回调函数地址本身，不是指向函数指针的
   指针——传错会被当成代码地址调用（访问违例）。契约测试
   `kitty_png_transmission_decodes_to_rgba`：RGBA 保 alpha、RGB 展开、坏 PNG
   拒绝不 panic。`chafa`/`timg` 的实机口径仍未验。
3. **Windows 本地与 WSL 会话不可用（平台限制）**。ConPTY 会吞掉 APC：与仓内
   相同的 flag（`INHERIT_CURSOR | RESIZE_QUIRK | WIN32_INPUT_MODE`）下，
   子进程输出里 `ESC _ G` 计数为 0，同流的普通文本正常通过；WSL 会话是
   `wsl.exe` 作本地 pty 子进程（ADR-021），同一条路。`CreatePseudoConsole`
   的另外两个标志位（0x8、0x10）被接受但结果不变。口径：Windows 上只有 SSH
   会话（字节不经 ConPTY）显示图像，本地/WSL 会话的发图序列静默丢弃、无应答
   无残留；是否另寻通路另议（[todo](../context/todo.md)）。macOS/Linux 本地
   会话的 pty 字节透明，未实机验证。
   > 2026-12-01 复测修订：「ConPTY 会吞掉 APC」归因过宽——不转发的是系统
   > 自带的 conhost，OpenConsole 会转发；见文末「修订（2026-12-01）」段。
4. **已验证**：RGB 直传看图（色彩/位置/尺寸）、缺省动作 `a=t` 仅传输不显示
   （与 kitty 规格一致）、滚出视口消失与回看重绘、vim/top 零回归、备用屏隔离与
   退出恢复、动图停在首帧且放置代数不再变化、alacritty 后端静默忽略；模型层
   另过三层 z 序、源矩形裁剪、同图多放置、`d=A` 删除、分块 RGB 续传。
   未验：分层/裁剪/分块大图/删除命令的画面级效果（步骤见
   [manual-acceptance](../context/manual-acceptance.md)）。修复后经真实 SSH
   会话复验（生产启动路径：`AwaitLayout` + 首帧几何，此后不 resize）：RGB 与
   PNG 直传均进入快照（运行路径为临时验证；核心契约与启动几何现已入库，
   见上文）。画面验收的载荷是
   `scripts/kitty-image-probe.py`（能力探测 + 11 个展示项，逐项打印「预期」）。
5. **zlib 压缩直传未接入**。探测查询（`a=q`）对 `f=30,o=z` 回
   `EINVAL: unsupported format`（`scripts/kitty-image-probe.py` 的 `probe` 项，
   2026-11-30）；决策 1 的传输格式未含压缩，记账不修。

## 修订（2026-12-01：Windows 本地会话的根因收窄）

复测把修订段 3 的归因收窄，原文不改写，以本段为准。

6. **不转发 APC 的是系统自带的 conhost，不是 ConPTY 这套机制（本机实测）**。
   子进程依次写出 `TOP`、一条 kitty 放置序列（`ESC _ G … ESC \`）、`BOTTOM`，
   统计宿主收到的字节：

   | 托管方 | 版本 | `ESC _ G` |
   |---|---|---|
   | 系统 `conhost.exe`（`kernel32!CreatePseudoConsole`，本仓现状） | 10.0.26100.10068 | 丢弃（0/0），前后文本正常到达 |
   | OpenConsole（`conpty.dll` 托管；Zed 自带） | 1.25.260710002-preview | 原样到达（1/1） |
   | OpenConsole（同上；Windows Terminal 1.25.3131.0 自带的 `OpenConsole.exe`） | 1.25.261109001 | 原样到达（1/1） |

   - 系统 conhost 一行：经本仓生产启动路径（`zhimaterm_local::pty::spawn`）与
     按 `win.rs` 同参数的独立探针各测一次；PowerShell 与 Python 两种写入方、
     标志位 0x7/0xF/0x1F 结果一致。
   - OpenConsole 两行：取本机已安装应用目录里的文件（均为微软有效签名），
     **只证明字节到达宿主**，未接应用做画面级验证。上游记录一致：1.23 的
     ConPTY 已透传 APC（microsoft/terminal #19926）。
   - 产品现状不变：修订段 3 的「平台限制」读作「本仓现用的系统 conhost 的
     限制」，Windows 本地与 WSL 会话仍不显示图像，仅 SSH 会话显示。
7. **换用 OpenConsole 暂不决策**。候选通路是应用自带 ConPTY 包
   （`conpty.dll` + `OpenConsole.exe`），但它不是换一个 DLL 就能用
   （评估项与前置条件见 [todo](../context/todo.md)）：
   - **现有构建的两个缺口**。其一，图像序列之后不重新核对光标——本机两份
     1.25 实测都只有启动握手的一次 `ESC[6n`；核心放置后把光标移到图像下方，
     ConPTY 记录的行列随之与真实位置错开（microsoft/terminal #19926，修复
     #20009 挂 v1.26 里程碑，未在 1.26 构建上验证）。其二，终端回给程序的
     应答（`a=q` 探测的回复）在输入方向被丢弃、结尾 `ESC \` 变成按键
     （microsoft/terminal #20952；修复 #20953 于 2026-11-30 合并，晚于最新
     预览版 v1.26.3133.0 的发布日期，已发布版本均不含）。
   - **启动序列不同（实测）**：比系统 conhost 多发 `ESC[1t` 与 `ESC[c`，
     输出里也没有开机那条 OSC 0 标题。不应答 DA1 时子进程照常启动；应用
     VT 栈的应答、只应答 CPR 的冒烟用例、ADR-053 依赖开机标题的过滤逻辑
     是否受影响，需复核。
   - **分发与决策成本未核实**：它推翻 ADR-025「直接链 kernel32、不 sideload
     conpty.dll」的选择，需要新 ADR；随包分发的二进制来源与版本固定方式、
     许可声明、Windows 10 的兼容下限都未核实。

## 修订（2026-12-01：收尾修正）

8. **绘制裁剪与光标层序**。放置矩形可以按完整尺寸越过视口，`paint_image`
   的可见区必须用网格 `bounds` 与放置矩形求交；此前把放置矩形同时当裁剪区，
   overscan 图像会画进网格留白。光标改为独立的最后一趟（块状光标连文字
   重画），三层图像都在光标之下，与决策 3 的层序表一致。
9. **绑定生成标准固定为 C23**。头文件用 `GHOSTTY_ENUM_TYPED`（C23 的
   `: int`）钉死枚举底层类型；Clang 默认按 C17 解析时底层类型跟随目标 ABI
   （MSVC 为 `int`、Darwin 为 `unsigned`），同一 pin 会生成出 `c_uint`/`c_int`
   两套绑定。`gen-bindings` 显式传 `-std=c23`，预生成文件重新统一为
   `c_int`，与头文件意图一致且平台无关。
10. **PNG 解码限额**。解码发生在核心 10 MB 存储限额之前，`image` 默认允许
    512 MiB 单图分配；解码器显式压到 64 MiB，畸形 PNG 不再能瞬时拉大宿主
    内存。
11. **测试补位**：三层 z 序、同图多放置、源矩形裁剪、分块续传、`d=A`、
    同 id 重传换像素进入契约测试。读取迭代器的 attach/逐项失败不再把代数
    记为已消费，下一帧重试（FFI 失败无法在契约测试里稳定构造，按实现纪律
    守住）。

## 修订（2026-12-26）：探针代答、动画 tick、介质放开与 64 MiB（ADR-078）

核心对 `a=q` 无载荷探针是「完整加载后丢弃」，dummy 探针必然失败：按 nsgo
同款规则在喂入侧代答——只接管 `a=q`、无 `e=`、`q`/`m`/`I` 缺省或 0、
`o` 缺省或 `z`、`i` 合法、`f` 缺省或 24/32/100 的探针，只在结束探针的那
一个字节被喂入时接管，且只在核心应答与判定不一致时改写。动画经
`ghostty_kitty_graphics_animation_tick` 推进（每调用每动画至多一帧，
worker 按下一帧时刻排唤醒）。介质按会话类型放开：本地 file / temp file /
shared memory（库在 Windows 不支持该介质，选项照设由核心如实应答），SSH
只开直传。存储上限从 10 MB 提到 64 MiB（总纲决策 D9）。

## 修订（2026-12-27）：无载荷探针由核心原样应答（验收对账，取代上节代答方案）

ADR-078 验收对账确认 libghostty-vt 1.0.0 自身会对无载荷 `a=q` 探针应答：
尺寸合法时回 `EINVAL: invalid data`（「完整加载后丢弃」碰到空载荷失败，
不分配图像），尺寸超核心上限（单边 10000 或按格式超存储上限）回
`EINVAL: dimensions too large`，未放开的介质回 `EINVAL: unsupported medium`。
因此不再做喂入侧代答与应答改写：字节流原块直写核心，应答全部来自核心。
原 GX-01 期望的 `OK` 不再成立（核心原样行为），[BDD](../context/bdd-scrollback-graphics.md)
GX 场景与守护测试（`kitty_dummy_probe_is_answered_by_the_core` 等）已按此口径改写。
