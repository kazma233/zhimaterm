# ADR-082:桌面打包统一由 nsh package 接管

状态:已接受(2027-01-02)

## 背景

ADR-081 把桌面 UI 迁到 nsh 0.12 后,安装包仍由 `Taskfile.yml` 手工组装:
`cargo build --release` 产出裸二进制,macOS 用 `packaging/Info.plist` 与图标手工
拼 `.app`,Linux 用 `packaging/<id>.desktop` 拼桌面入口,Windows 只复制 exe。
同时 `[package.metadata.packager]`、`crates/app/build.rs` 的 winresource 与
`crates/app/icons` 各自维护一套包元数据和图标。

nsh 0.12 的 `nsh package` 已能为 Rust 应用(按 `nsh.json` 的 `rust` + `root`)
构建本应用 runner,并生成各平台安装产物、桌面入口、图标与 Info.plist。继续维护
两套打包路径会让版本、包 ID、图标、最低系统版本与签名口径彼此漂移。

## 决策

### 1. 唯一打包入口

- `task package` = `nsh package --target {windows|macos|linux}`,产物唯一落在
  `.nsh/out/`;`task install` = `package` + 平台安装。
- Taskfile 不再执行 `cargo build --release`,也不手工拼 `.app`/`.desktop`/图标。
- 构建机新增 nsh 0.12 CLI 依赖;`nsh package` 自行调用 cargo 构建。

### 2. nsh.json 是唯一打包清单

- `name`/`id`/`version`/`build`/`icon` 与 `macos.infoPlist` 都写在 `nsh.json`;
  产物名取自 `name`(`ZhimaTerm`),单一来源。
- `macos.infoPlist` 声明 `LSMinimumSystemVersion = 14.0`、
  `LSApplicationCategoryType` 与 `NSLocalNetworkUsageDescription`(ADR-030 的
  本地网络授权口径不变,仅载体从 `packaging/Info.plist` 移到 nsh 清单)。
- `packaging/` 下的 `Info.plist`、`<id>.desktop` 与历史图标源退役;
  `[package.metadata.packager]` 退役;`build.rs` 的 winresource 图标嵌入退役
  (Windows 图标由 `nsh package` 嵌入 runner);`crates/app/icons/` 只保留
  `icon-1024.png`。

### 3. 平台安装口径

- macOS:`nsh package --target macos --sign -` 生成 ad hoc `.app`;安装时复制到
  `~/Applications/ZhimaTerm.app`,再以 `scripts/macos-signing.sh` 的固定开发
  身份重签。稳定签名身份是 ADR-030 的既有决策(本地网络/TCC 授权跨重编保留);
  分发签名用 `nsh package --sign <identity>`。
- Windows:整个 `.nsh/out/<name>/`(runner exe + `nsh/` bundle)装到
  `%LOCALAPPDATA%\Programs\zhimaterm`;安装时把 `ZhimaTerm.exe` 改名为
  `zhimaterm.exe`,保持既有进程名、快捷方式与 WER 口径;卸载清目录与快捷方式。
- Linux:整目录进 `~/.local/lib/zhimaterm`;`ZhimaTerm`(nsh 生成的 `.desktop`
  的 `Exec` 名)与 `zhimaterm`(命令行名)两个符号链接进 `~/.local/bin`;
  nsh 生成的 `<id>.desktop` 与 256px `<id>.png` 装进 XDG 目录。

## 备选方案

- **保留 Taskfile 手工组装**:两套元数据与图标来源继续漂移,拒绝。
- **只用 `cargo build` + cargo-packager**:`[package.metadata.packager]` 不生成
  nsh 运行时需要的 `nsh/` bundle,也拿不到 nsh 平台后端的窗口/资源约定,拒绝。
- **本地安装直接 `nsh package --sign <identity>`**:开发者钥匙串里没有自签身份
  时安装失败;先 ad hoc 出包、复制后再重签能复用 ADR-030 的自动建证书脚本,
  采用该路径。

## 后果

- 安装需要 `nsh` 0.12 CLI;没有 nsh 的机器不能再用 Taskfile 安装。
- `nsh.json` 的 `name` 决定产物名与 macOS `.app`/Windows exe 名;Windows 安装
  脚本通过改名保留 `zhimaterm.exe` 进程名,Linux 通过双符号链接保留
  `zhimaterm` 命令行入口。
- 图标、最低系统版本与本地网络说明只剩一处来源;仓库不再保留 `packaging/`
  配置或第二套包元数据。
- Linux 桌面入口改用 nsh 生成的 `<id>.desktop`(`Categories=Utility`),不再保留
  手工的 `GenericName`/`Comment`/`Keywords`/`TerminalEmulator` 分类;入口名与
  图标由 nsh 清单决定。
- 三平台 `task install` 的人工验收仍未完成,状态以
  [平台验证现状](../context/platform-verification.md) 为准(ADR-081 验证节)。

## 验证

- `nsh.json` 是合法 JSON,`nsh package` 能产出 `.nsh/out/<name>`;三平台
  `task package` 至少各执行一次。
- macOS 包内 `Info.plist` 的 `LSMinimumSystemVersion` 为 14.0 且包含
  `NSLocalNetworkUsageDescription`;重签后 `codesign -dv` 显示固定开发身份。
- Windows 安装后开始菜单快捷方式指向 `zhimaterm.exe`,运行进程名不变;
  Linux `.desktop` 的 `Exec` 能找到 `ZhimaTerm`,命令行 `zhimaterm` 也可用。

## 修订与取代

- 修订 ADR-007 关于 `[package.metadata.packager]`、`build.rs`/icons 随 crate
  迁移的打包描述(机制退役,分层口径不变)。
- 修订 ADR-030 的 Info.plist 载体与 `.app` 组装方式;稳定签名身份与授权恢复
  口径不变。
- ADR-081 的 Taskfile/CI 门禁（不再保留 active 的 gpui 路径）继续成立；本 ADR
  把打包机制一并统一到 nsh。
