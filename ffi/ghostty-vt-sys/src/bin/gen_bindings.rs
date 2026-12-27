//! 从 pin 的 Ghostty 头文件再生成 `src/bindings.rs`。
//!
//! `cargo run -p ghostty-vt-sys --features bindgen-tool --bin gen-bindings`。
//! 头文件解析顺序：`GHOSTTY_INCLUDE_DIR` → `GHOSTTY_SOURCE_DIR/include` →
//! workspace 构建缓存（`target/*/build/ghostty-vt-sys-*/out/src/include`，
//! 即 build.rs 下载解包的 pin 源码树）。步骤详见
//! docs/runbooks/ghostty-bindings.md。
//!
//! 改编自 libghostty-vt-sys 0.2.2（MIT OR Apache-2.0）：上游对全部
//! `ghostty_*` 符号生成绑定，这里改为精确 allowlist——只生成后端用到的
//! 函数与类型，用不到的不进本仓。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use bindgen::EnumVariation;
use bindgen::callbacks::{EnumVariantValue, IntKind, ItemInfo, ItemKind, ParseCallbacks};

use heck::ToShoutySnakeCase;

/// 后端用到的 C 函数。tagged get/set（`ghostty_terminal_get/set` 等）的
/// 载荷类型不出现在任何函数签名里，必须配合下面的 TYPES 显式放行。
const FUNCTIONS: &[&str] = &[
  // 生命周期 / 输入 / resize / 滚动
  "ghostty_terminal_new",
  "ghostty_terminal_free",
  "ghostty_terminal_vt_write",
  "ghostty_terminal_resize",
  "ghostty_terminal_scroll_viewport",
  // tagged 属性读写（模式、颜色、调色板、回调安装……）
  "ghostty_terminal_get",
  "ghostty_terminal_set",
  // 网格寻址（回看慢路径）
  "ghostty_terminal_grid_ref",
  "ghostty_grid_ref_cell",
  "ghostty_grid_ref_row",
  "ghostty_grid_ref_style",
  "ghostty_grid_ref_graphemes",
  "ghostty_grid_ref_hyperlink_uri",
  // 视口渲染快照
  "ghostty_render_state_new",
  "ghostty_render_state_free",
  "ghostty_render_state_update",
  "ghostty_render_state_get",
  // 视口渲染快照：脏行（ADR-078 / RN-01 增量物化）
  "ghostty_render_state_clean",
  "ghostty_render_state_row_iterator_new",
  "ghostty_render_state_row_iterator_free",
  "ghostty_render_state_row_iterator_next",
  "ghostty_render_state_row_get",
  "ghostty_render_state_row_cells_new",
  "ghostty_render_state_row_cells_free",
  "ghostty_render_state_row_cells_select",
  "ghostty_render_state_row_cells_get",
  // 视口渲染快照：图像放置（kitty graphics，ADR-065）
  "ghostty_render_state_image_iterator_new",
  "ghostty_render_state_image_iterator_free",
  "ghostty_render_state_image_iterator_next",
  "ghostty_render_state_image_get",
  // kitty graphics 存储（像素读取；句柄本身经 terminal_get(DATA_KITTY_GRAPHICS)
  // 取借用，存储代数查询用不上——放置列表代数已覆盖）
  "ghostty_kitty_graphics_image",
  "ghostty_kitty_graphics_image_get",
  // 构建特性探测（kitty graphics 在 pin 构建里可编译期禁用，ADR-065）
  "ghostty_build_info",
  // 进程级系统钩子（ADR-065 修订 2）：PNG 解码回调的安装，及其按头文件
  // 契约必须使用的分配器入口
  "ghostty_sys_set",
  "ghostty_alloc",
  "ghostty_free",
  // cell/row/style 低层 tagged get
  "ghostty_cell_get",
  "ghostty_row_get",
  // ADR-078：核心原生输入编码（ghostty 后端）
  "ghostty_key_encoder_new",
  "ghostty_key_encoder_free",
  "ghostty_key_encoder_set",
  "ghostty_key_encoder_set_from_terminal",
  "ghostty_key_encoder_encode",
  "ghostty_key_event_new",
  "ghostty_key_event_free",
  "ghostty_key_event_set_action",
  "ghostty_key_event_set_key",
  "ghostty_key_event_set_mods",
  "ghostty_key_event_set_consumed_mods",
  "ghostty_key_event_set_composing",
  "ghostty_key_event_set_utf8",
  "ghostty_key_event_set_unshifted_codepoint",
  "ghostty_mouse_encoder_new",
  "ghostty_mouse_encoder_free",
  "ghostty_mouse_encoder_set",
  "ghostty_mouse_encoder_set_from_terminal",
  "ghostty_mouse_encoder_encode",
  "ghostty_mouse_event_new",
  "ghostty_mouse_event_free",
  "ghostty_mouse_event_set_action",
  "ghostty_mouse_event_set_button",
  "ghostty_mouse_event_clear_button",
  "ghostty_mouse_event_set_mods",
  "ghostty_mouse_event_set_position",
  "ghostty_paste_encode",
  "ghostty_focus_encode",
  // ADR-078：核心原生选区（Selection gesture + 选择派生 + 坐标换算）
  "ghostty_selection_gesture_new",
  "ghostty_selection_gesture_free",
  "ghostty_selection_gesture_reset",
  "ghostty_selection_gesture_get",
  "ghostty_selection_gesture_event_new",
  "ghostty_selection_gesture_event_free",
  "ghostty_selection_gesture_event_set",
  "ghostty_selection_gesture_event",
  "ghostty_terminal_selection_ordered",
  "ghostty_terminal_point_from_grid_ref",
  // ADR-078：核心原生复制文本（Ghostty 口径：拼软换行、裁行尾空白）
  "ghostty_formatter_terminal_new",
  "ghostty_formatter_free",
  "ghostty_formatter_set",
  "ghostty_formatter_format_alloc",
  // ADR-078：核心原生搜索（字面量，分帧推进）
  "ghostty_search_new",
  "ghostty_search_free",
  "ghostty_search_set",
  "ghostty_search_get",
  "ghostty_search_feed",
  "ghostty_search_tick",
  "ghostty_search_select_next",
  "ghostty_search_select_prev",
  // ADR-078：核心二进制快照（回滚文件与恢复；只用一次性 decode，
  // 增量的 ready/next 与解码进度本仓不消费）
  "ghostty_snapshot_encode_buf",
  "ghostty_snapshot_decoder_new_buf",
  "ghostty_snapshot_decoder_free",
  "ghostty_snapshot_decoder_set",
  "ghostty_snapshot_decoder_decode",
  // ADR-078：滚动历史压缩与 kitty 动画推进
  "ghostty_terminal_compress",
  "ghostty_terminal_compression_activity",
  "ghostty_kitty_graphics_animation_tick",
  // ADR-078：明暗方案上报（模式 2031 开启时的主动上报）
  "ghostty_color_scheme_report_encode",
];

/// 直接按名引用的类型：不透明句柄、回调函数指针、tagged get/set 的载荷
/// 结构体与按值传递的 tagged union。allowlist 按 C 原名匹配（`Ghostty`
/// 前缀），`item_name` 回调只改输出名。
const TYPES: &[&str] = &[
  // 不透明句柄
  "GhosttyTerminalImpl",
  "GhosttyRenderStateImpl",
  "GhosttyRenderStateRowIteratorImpl",
  "GhosttyRenderStateRowCellsImpl",
  "GhosttyRenderStateImageIteratorImpl",
  "GhosttyKittyGraphicsImpl",
  "GhosttyKittyGraphicsImageImpl",
  "GhosttyKeyEncoderImpl",
  "GhosttyKeyEventImpl",
  "GhosttyMouseEncoderImpl",
  "GhosttyMouseEventImpl",
  "GhosttySelectionGestureImpl",
  "GhosttySelectionGestureEventImpl",
  "GhosttySearchImpl",
  "GhosttySnapshotDecoderImpl",
  "GhosttyFormatterImpl",
  "GhosttyTrackedGridRefImpl",
  // 回调（构造时经 terminal_set 安装）
  "GhosttyTerminalWritePtyFn",
  "GhosttyTerminalBellFn",
  "GhosttyTerminalTitleChangedFn",
  "GhosttyTerminalEnquiryFn",
  "GhosttyTerminalXtversionFn",
  "GhosttyTerminalSizeFn",
  "GhosttyTerminalColorSchemeFn",
  "GhosttyTerminalDeviceAttributesFn",
  "GhosttyTerminalClipboardWriteFn",
  "GhosttyTerminalRenderHoldFn",
  "GhosttyTerminalPwdChangedFn",
  "GhosttyTerminalDesktopNotificationFn",
  "GhosttyTerminalProgressReportFn",
  "GhosttyTerminalSemanticPromptFn",
  "GhosttyTerminalResetFn",
  // 回调载荷
  "GhosttyTerminalDesktopNotification",
  "GhosttyTerminalProgressReport",
  "GhosttyTerminalProgressState",
  "GhosttyTerminalSemanticPrompt",
  "GhosttySemanticPromptKind",
  "GhosttySemanticPromptPromptKind",
  "GhosttySizeReportSize",
  "GhosttyColorScheme",
  "GhosttyDeviceAttributes",
  "GhosttyDeviceAttributesPrimary",
  "GhosttyClipboardWrite",
  "GhosttyClipboardContent",
  "GhosttyClipboardWriteReply",
  "GhosttyClipboardWriteResult",
  // terminal tagged get/set 的载荷
  "GhosttyTerminalOption",
  "GhosttyTerminalData",
  "GhosttyTerminalModeConfig",
  "GhosttyMode",
  "GhosttyResult",
  "GhosttyTerminalScrollbar",
  "GhosttyTerminalScrollViewport",
  "GhosttyColorRgb",
  "GhosttyString",
  "GhosttyBuffer",
  "GhosttyGridRef",
  "GhosttyPoint",
  "GhosttyStyle",
  "GhosttyStyleColor",
  // 1.0 起 GhosttyStyleColor.tag 是裸 u8，枚举不再是字段依赖，显式放行
  "GhosttyStyleColorTag",
  "GhosttySgrUnderline",
  // render state 路径
  "GhosttyRenderStateData",
  "GhosttyRenderStateRowData",
  "GhosttyRenderStateRowCellsData",
  "GhosttyCursorStyle",
  "GhosttyRenderStateCursor",
  "GhosttyCell",
  "GhosttyCellData",
  "GhosttyCellSemanticContent",
  "GhosttyCellWide",
  "GhosttyRow",
  "GhosttyRowData",
  "GhosttyRowSemanticPrompt",
  // kitty graphics 路径（ADR-065）：只保留读路径实际用到的载荷类型；
  // 存储级代数（GhosttyKittyGraphicsData）与放置种类（KittyPlacementKind）
  // 本仓不消费，不进 allowlist。
  "GhosttyRenderStateImageData",
  "GhosttyImageProtocol",
  "GhosttyImageLayer",
  "GhosttyKittyGraphicsImageData",
  "GhosttyKittyImageFormat",
  "GhosttyBuildInfo",
  // 进程级系统钩子（ADR-065 修订 2、ADR-068）：选项枚举、PNG 解码回调、
  // 日志回调与出参结构体
  "GhosttySysOption",
  "GhosttySysDecodePngFn",
  "GhosttySysLogFn",
  "GhosttySysLogLevel",
  "GhosttySysImage",
  // ADR-078：键鼠事件与编码器选项（键值/修饰/动作与 option-as-alt）
  "GhosttyKey",
  "GhosttyKeyAction",
  "GhosttyMods",
  "GhosttyOptionAsAlt",
  "GhosttyKeyEncoderOption",
  "GhosttyMouseAction",
  "GhosttyMouseButton",
  "GhosttyMousePosition",
  "GhosttyMouseShape",
  "GhosttyMouseTrackingMode",
  "GhosttyMouseFormat",
  "GhosttyMouseEncoderOption",
  "GhosttyMouseEncoderSize",
  "GhosttyFocusEvent",
  // ADR-078：选区与手势
  "GhosttySelection",
  "GhosttySelectionBuffer",
  "GhosttySelectionGestureBehaviors",
  "GhosttySelectionGestureBehavior",
  "GhosttySelectionGestureGeometry",
  "GhosttySelectionGestureAutoscroll",
  "GhosttySelectionGestureData",
  "GhosttySelectionGestureEventType",
  "GhosttySelectionGestureEventOption",
  "GhosttySelectionOrder",
  "GhosttySurfacePosition",
  "GhosttyPointCoordinate",
  "GhosttyPointTag",
  "GhosttyTrackedGridRef",
  // ADR-078：复制文本 formatter
  "GhosttyFormatterOption",
  // ADR-078：搜索
  "GhosttySearchData",
  "GhosttySearchOption",
  "GhosttySearchStatus",
  "GhosttySearchScroll",
  // ADR-078：快照
  "GhosttySnapshotDecoderOption",
  "GhosttyTerminalScreen",
  // ADR-078：压缩
  "GhosttyTerminalCompressionMode",
  "GhosttyTerminalCompressionResult",
];

/// 直接引用的头文件宏常量（bindgen var）：DA 应答的 VT 级别/机型、
/// kitty keyboard 协议位、STYLE_UNDERLINE_SHIFT、键修饰位。GhosttyStyle 的
/// flags 位（1.0 起样式属性打包进位掩码）里只有 SHIFT 是纯字面量宏，能生成；
/// FLAG_* / MASK / UNDERLINE 都是 cast 或函数式宏，bindgen 一律不生成，
/// 位值在适配层 `vt.rs` 的 `style_flag` 按头文件位序手写。其余选项、
/// 模式与状态在头文件里是枚举而非宏，经 TYPES 放行后自然带出常量，不在这里。
const VARS: &[&str] = &[
  "GHOSTTY_DA_.*",
  "GHOSTTY_KITTY_KEY_.*",
  "GHOSTTY_STYLE_UNDERLINE_SHIFT",
  "GHOSTTY_MODS_.*",
];

fn main() {
  let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));

  let include_dir = resolve_include_dir(&manifest_dir);
  let header = include_dir.join("ghostty").join("vt.h");
  let out = manifest_dir.join("src").join("bindings.rs");

  let mut builder = bindgen::Builder::default()
    .header(header.to_string_lossy())
    .clang_arg(format!("-I{}", include_dir.to_string_lossy()))
    // 链接的是静态库，头文件不能带 dllimport/可见性属性。
    .clang_arg("-DGHOSTTY_STATIC")
    // 头文件用 `GHOSTTY_ENUM_TYPED`（C23 的 `: int`）钉死枚举底层类型；
    // 不指定标准时 Clang 按 C17 解析，底层类型退回目标 ABI（MSVC 为 int、
    // Darwin 为 unsigned），同一头文件在 macOS/Windows 生成出不同的
    // `c_uint`/`c_int`。固定 C23 让预生成绑定与平台无关。
    .clang_arg("-std=c23")
    .generate_cstr(true)
    .derive_default(true)
    .size_t_is_usize(true)
    .default_enum_style(EnumVariation::ModuleConsts)
    .parse_callbacks(Box::new(Callbacks));
  for function in FUNCTIONS {
    builder = builder.allowlist_function(function);
  }
  for ty in TYPES {
    builder = builder.allowlist_type(ty);
  }
  for var in VARS {
    builder = builder.allowlist_var(var);
  }

  let bindings = builder
    .generate()
    .expect("failed to generate bindings from include/ghostty/vt.h");

  bindings
    .write_to_file(&out)
    .unwrap_or_else(|error| panic!("failed to write bindings to {}: {error}", out.display()));
}

/// 头文件目录：环境变量优先，其次复用 build.rs 下载解包的 pin 源码树。
fn resolve_include_dir(manifest_dir: &Path) -> PathBuf {
  if let Ok(dir) = env::var("GHOSTTY_INCLUDE_DIR") {
    return PathBuf::from(dir);
  }
  if let Ok(src) = env::var("GHOSTTY_SOURCE_DIR") {
    return PathBuf::from(src).join("include");
  }
  let target = manifest_dir.join("..").join("..").join("target");
  for profile in ["debug", "release"] {
    let builds = target.join(profile).join("build");
    let Ok(entries) = fs::read_dir(&builds) else {
      continue;
    };
    let mut found: Vec<PathBuf> = entries
      .flatten()
      .map(|entry| entry.path().join("out").join("src").join("include"))
      .filter(|dir| dir.join("ghostty").join("vt.h").exists())
      .collect();
    if let Some(dir) = found.pop() {
      return dir;
    }
  }
  panic!(
    "could not find ghostty headers; build once so build.rs downloads the pinned \
         source, or set GHOSTTY_INCLUDE_DIR or GHOSTTY_SOURCE_DIR (see \
         docs/runbooks/ghostty-bindings.md)"
  );
}

/// 去掉 C 前缀后仍不唯一的枚举变体前缀。
const PREFIXES: &[(&str, &str)] = &[
  ("GhosttyTerminalOption", "GHOSTTY_TERMINAL_OPT"),
  ("GhosttyTerminalScrollViewportTag", "GHOSTTY_TERMINAL_SCROLL_VIEWPORT"),
  ("GhosttyStyleColorTag", "GHOSTTY_STYLE_COLOR"),
  ("GhosttyResult", "GHOSTTY_"),
  ("GhosttySysOption", "GHOSTTY_SYS_OPT"),
  // 变体 GHOSTTY_ROW_SEMANTIC_PROMPT 与按枚举名推出的前缀同形，整名被
  // 削成空；按更短的公共前缀切，变体才留得下名字
  ("GhosttyRowSemanticPrompt", "GHOSTTY_ROW_SEMANTIC_"),
];

#[derive(Debug)]
struct Callbacks;

impl ParseCallbacks for Callbacks {
  fn item_name(&self, item_info: ItemInfo) -> Option<String> {
    let prefix = match item_info.kind {
      // 函数不改名：bindgen 会给 link_name 加 `\u{1}` 前缀，Apple
      // 链接器不支持（rust-lang/rust-bindgen#1221）。
      ItemKind::Function => return None,
      ItemKind::Var => "GHOSTTY_",
      _ => "Ghostty",
    };
    Some(item_info.name.trim_start_matches(prefix).to_string())
  }

  fn enum_variant_name(
    &self,
    enum_name: Option<&str>,
    original_variant_name: &str,
    _variant_value: EnumVariantValue,
  ) -> Option<String> {
    let enum_name = enum_name?;

    // 去掉 C 枚举变体里的冗余前缀
    let prefix = PREFIXES
      .iter()
      .find(|(v, _)| *v == enum_name)
      .map(|(_, n)| n.to_string())
      .unwrap_or_else(|| enum_name.to_shouty_snake_case());

    let transformed = original_variant_name
      .trim_start_matches(&prefix)
      .trim_start_matches('_');

    Some(transformed.to_string())
  }

  fn process_comment(&self, comment: &str) -> Option<String> {
    Some(
      comment
        .lines()
        // doxygen 指令不是文档内容
        .filter(|s| !s.trim().starts_with("@"))
        .collect::<Vec<_>>()
        .join("\n"),
    )
  }

  fn int_macro(&self, name: &str, _value: i64) -> Option<IntKind> {
    // 少数宏的类型修正，减少调用侧手写 cast
    if name.starts_with("GHOSTTY_DA_") || name.starts_with("GHOSTTY_MODS_") {
      Some(IntKind::U16)
    } else if name.starts_with("GHOSTTY_KITTY_KEY_") {
      Some(IntKind::U8)
    } else {
      None
    }
  }
}
