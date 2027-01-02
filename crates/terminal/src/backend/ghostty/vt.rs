//! libghostty-vt C API 的仓内薄封装：只暴露适配层（本目录 mod.rs）用到的
//! 子集，unsafe 全部止步于本文件（ADR-051）。
//!
//! 行为口径对照移植自 ghostty-vt 0.8.0 的 terminal/render/screen/style
//! 模块中所用部分（MIT/Apache-2.0）：tagged get/set、sized 结构、两段式
//! 缓冲、回调协议与上游一致；C API 细节以官方 vt.h 文档为准。pwd / 桌面
//! 通知 / 进度上报 / 语义提示 / 复位是 ADR-078 新装的消费面（此前不装）。
//!
//! 扩充触面（新函数/回调/选项）前先读
//! docs/context/libghostty-vt-api-notes.md（探索快照，须对照 vt.h 二次确认）。

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::{Arc, Once};

use ghostty_vt_sys::bindings as ffi;
use ghostty_vt_sys::sized;

use ffi::TerminalData as Data;
use ffi::TerminalOption as Opt;

/// libghostty-vt 调用的失败原因（上游 Error 的所用子集；IO/限额/拒绝
/// 走不到，并入 InvalidValue）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VtError {
  OutOfMemory,
  InvalidValue,
  /// 出参缓冲不够；`required` 是 C 侧回写的所需容量（两段式缓冲协议）。
  OutOfSpace {
    required: usize,
  },
}

pub(super) type VtResult<T> = Result<T, VtError>;

fn vt_error(code: ffi::Result::Type, required: usize) -> VtError {
  match code {
    ffi::Result::OUT_OF_MEMORY => VtError::OutOfMemory,
    ffi::Result::OUT_OF_SPACE => VtError::OutOfSpace { required },
    _ => VtError::InvalidValue,
  }
}

/// 调用结果检查；`required` 是调用方回写容量的出参，`OUT_OF_SPACE` 时
/// 带回 C 侧给出的所需容量（两段式缓冲协议）。
fn check_with(code: ffi::Result::Type, required: usize) -> VtResult<()> {
  match code {
    ffi::Result::SUCCESS => Ok(()),
    code => Err(vt_error(code, required)),
  }
}

fn check(code: ffi::Result::Type) -> VtResult<()> {
  check_with(code, 0)
}

/// kitty graphics 特性是否编译进本链接的库（build_info 是进程常量，
/// 查一次即可）。构建可按 vt-features 裁掉该特性（裁掉后图像序列被核心
/// 消费并忽略）；契约测试据此分档断言，读路径本身无需分叉（ADR-065）。
pub(super) fn kitty_graphics_feature() -> bool {
  let mut enabled = false;
  // SAFETY: 出参指针在调用期内有效；build_info 不需要终端句柄。
  let result =
    unsafe { ffi::ghostty_build_info(ffi::BuildInfo::KITTY_GRAPHICS, std::ptr::from_mut(&mut enabled).cast()) };
  result == ffi::Result::SUCCESS && enabled
}

/// 256 色调色板的 ABI 形态（tagged get/set 的载荷）。
pub(super) type Palette = [ffi::ColorRgb; 256];

/// C 回调攒下的核心事件，供适配层 drain 消费。
#[derive(Debug)]
pub(super) enum VtEvent {
  /// 核心要写回 PTY 的字节（查询/模式应答）。
  PtyWrite(Vec<u8>),
  Bell,
  TitleChanged(String),
  /// 剪贴板写入（OSC 52 等）：MIME 表示列表。
  ClipboardWrite(Vec<ClipboardContent>),
  /// 同步输出（2026）开始/结束。
  RenderHold(bool),
  /// 工作目录变化（OSC 7 经核心 PWD 回调，CORE-21）。
  PwdChanged(String),
  /// 桌面通知（OSC 9 / OSC 777，CORE-22）。
  DesktopNotification {
    title: String,
    body: String,
  },
  /// 进度上报（OSC 9;4，CORE-23）。percent 为 None 表示序列缺省。
  ProgressReport {
    state: ProgressState,
    percent: Option<u8>,
  },
  /// 语义提示（OSC 133，CORE-24）。
  SemanticPrompt(SemanticPromptEvent),
  /// 程序全量复位（RIS）：指针回落等宿主侧状态随之复位（CORE-26）。
  Reset,
}

/// OSC 9;4 的进度状态（与核心 `TerminalProgressState` 一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProgressState {
  Remove,
  Set,
  Error,
  Indeterminate,
  Pause,
}

/// OSC 133 语义提示事件（CORE-24）。`row` 是事件发生时的「屏幕 +
/// 滚动历史」行号——在回调现场读取（drain 时的光标已漂移到块尾）。
#[derive(Debug)]
pub(super) struct SemanticPromptEvent {
  pub kind: SemanticKind,
  pub row: usize,
  /// OSC 133;C 带出的命令文本（可能为空）。
  pub command: String,
  /// OSC 133;D 带出的退出码（Shell 报了才有）。
  pub exit_code: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SemanticKind {
  PromptStart,
  InputStart,
  OutputStart,
  CommandEnd,
}

/// 剪贴板写入的一种 MIME 表示。
#[derive(Debug)]
pub(super) struct ClipboardContent {
  pub mime: String,
  pub data: Vec<u8>,
}

/// 回调与句柄共享的堆状态：Box 泄漏到稳定地址，userdata 指向它。
/// 别名纪律与上游一致——C 只在 vt_write 期间触碰它，而 vt_write 拿
/// `&mut Terminal`，不会与安全侧访问重叠。
struct Shared {
  events: Vec<VtEvent>,
  /// DA 应答：None = 装了回调但无值，核心不应答 DA 查询。
  device_attributes: Option<ffi::DeviceAttributes>,
  /// 尺寸应答（CSI 14/16/18 t）：核心不记几何，resize 时写入这里、
  /// SIZE 回调读这里（上游同款协议）。
  size: Option<ffi::SizeReportSize>,
  /// 明暗应答（CSI ? 996 n）的当前值（CORE-25）；快照恢复期间装回调前
  /// 的默认值是深色。
  color_scheme_dark: bool,
  /// 渲染态句柄（CORE-29 的回调时刻抓帧）：RenderHold(true) 在回调现场
  /// update 渲染态，定格帧才不含 BSU 之后的输出。GhosttyCore 构造后写入；
  /// 回调只在 vt_write 期间触发，那时终端与渲染态都活着。
  render: std::cell::Cell<*mut ffi::RenderStateImpl>,
}

/// ghostty 后端的终端句柄：独占 C 对象 + 泄漏的共享状态。
pub(super) struct Terminal {
  inner: NonNull<ffi::TerminalImpl>,
  shared: NonNull<Shared>,
}

impl Terminal {
  /// 新建终端。与上游 `Terminal::new` 相同的初始化：滚动区字节上限 +
  /// 打开字形簇模式（mode 2027，簇口径是选 ghostty 的根因）。
  pub(super) fn new(cols: u16, rows: u16, max_scrollback_bytes: usize) -> VtResult<Self> {
    let mut raw: ffi::Terminal = std::ptr::null_mut();
    let result = unsafe { ffi::ghostty_terminal_new(std::ptr::null(), &raw mut raw, cols, rows) };
    check(result)?;
    // SAFETY: 成功的 ghostty_terminal_new 返回独占的合法句柄。
    let this = unsafe { Self::from_raw(raw) }?;
    this.set_optional(Opt::SCROLLBACK_MAX_BYTES, Some(&max_scrollback_bytes))?;
    this.set_mode_default(Mode::GRAPHEME_CLUSTER, true)?;
    Ok(this)
  }

  /// 包裹独占的裸句柄并安装回调。新建与快照解码共用：新建的终端随后由
  /// [`Terminal::new`] 装选项；解码产出的终端已带网格与历史，本仓选项
  /// （历史上限、图像上限、明暗、续段跟踪）由恢复流程在固定位置显式安装。
  ///
  /// # Safety
  ///
  /// `raw` 必须是无人持有的合法终端。
  unsafe fn from_raw(raw: ffi::Terminal) -> VtResult<Self> {
    let inner = NonNull::new(raw).ok_or(VtError::OutOfMemory)?;
    let shared = NonNull::from(Box::leak(Box::new(Shared {
      events: Vec::new(),
      // 上游默认：ghostty 自带的 DA 应答（VT220 级 + ANSI 色）
      device_attributes: Some(ghostty_default_device_attributes()),
      size: None,
      color_scheme_dark: true,
      render: std::cell::Cell::new(std::ptr::null_mut()),
    })));
    let this = Self { inner, shared };
    this.set_ptr(Opt::USERDATA, shared.as_ptr().cast_const().cast())?;
    this.install_callbacks()?;
    Ok(this)
  }

  /// 程序经 OSC 22 请求的指针形状（CORE-26）：核心自记的权威值，初始与
  /// RIS 后都是 TEXT；宿主悬停覆盖不在这里。
  pub(super) fn mouse_shape(&self) -> VtResult<ffi::MouseShape::Type> {
    self.get(ffi::TerminalData::MOUSE_SHAPE)
  }

  /// 任一鼠标上报模式是否开启（核心聚合位，含 X10）。
  pub(super) fn mouse_tracking(&self) -> VtResult<bool> {
    self.get(ffi::TerminalData::MOUSE_TRACKING)
  }

  /// 活动区行数（快照解码出的终端在 resize 前仍是落盘行数）。
  pub(super) fn rows(&self) -> VtResult<usize> {
    Ok(self.get::<u16>(ffi::TerminalData::ROWS)? as usize)
  }

  /// 当前 kitty 键盘协议 flag（全弹出后为 0）。只有恢复整形后的断言读
  /// 它；生产编码路径经 KeyEncoder 从核心同步，不单独取值。读失败上抛：
  /// 断言里 None 会把「读不到」伪装成「flag 是 0」的反面证据。
  #[cfg(test)]
  pub(super) fn kitty_keyboard_flags(&self) -> VtResult<u8> {
    self.get::<u8>(ffi::TerminalData::KITTY_KEYBOARD_FLAGS)
  }

  /// 把渲染态句柄交给回调（CORE-29 的 BSU 现场抓帧用）。
  pub(super) fn attach_render_callback(&self, render: *mut ffi::RenderStateImpl) {
    // SAFETY: shared 是泄漏的 Box，写 Cell 不需要可变借用。
    unsafe { (*self.shared.as_ptr()).render.set(render) };
  }

  fn install_callbacks(&self) -> VtResult<()> {
    // 指针形态的选项：ABI 要的是回调指针本身，不是指向它的存储。
    macro_rules! install {
      ($opt:ident, $ty:ty, $cb:expr) => {{
        let f: $ty = Some($cb);
        self.set_ptr(Opt::$opt, f.map_or(std::ptr::null(), |p| p as *const c_void))?;
      }};
    }
    install!(WRITE_PTY, ffi::TerminalWritePtyFn, cb_write_pty);
    install!(BELL, ffi::TerminalBellFn, cb_bell);
    install!(TITLE_CHANGED, ffi::TerminalTitleChangedFn, cb_title_changed);
    install!(ENQUIRY, ffi::TerminalEnquiryFn, cb_enquiry);
    install!(XTVERSION, ffi::TerminalXtversionFn, cb_xtversion);
    install!(SIZE, ffi::TerminalSizeFn, cb_size);
    install!(COLOR_SCHEME, ffi::TerminalColorSchemeFn, cb_color_scheme);
    install!(DEVICE_ATTRIBUTES, ffi::TerminalDeviceAttributesFn, cb_device_attributes);
    install!(CLIPBOARD_WRITE, ffi::TerminalClipboardWriteFn, cb_clipboard_write);
    install!(RENDER_HOLD, ffi::TerminalRenderHoldFn, cb_render_hold);
    // ADR-078 新装：pwd / 通知 / 进度 / 语义提示 / 复位（此前「不装即关闭」，
    // 现在这些事件是核心原生的消费面）
    install!(PWD_CHANGED, ffi::TerminalPwdChangedFn, cb_pwd_changed);
    install!(
      DESKTOP_NOTIFICATION,
      ffi::TerminalDesktopNotificationFn,
      cb_desktop_notification
    );
    install!(PROGRESS_REPORT, ffi::TerminalProgressReportFn, cb_progress_report);
    install!(SEMANTIC_PROMPT, ffi::TerminalSemanticPromptFn, cb_semantic_prompt);
    install!(RESET, ffi::TerminalResetFn, cb_reset);
    Ok(())
  }

  fn shared_mut(&mut self) -> &mut Shared {
    // SAFETY: shared 是本句柄泄漏的 Box；C 只在 vt_write 期间触碰它，
    // 而 vt_write 拿 &mut self，不会与本借用重叠。
    unsafe { self.shared.as_mut() }
  }

  // ---------- 输入 / resize / 滚动 ----------

  /// 喂 VT 字节流。不会失败：错误输入由核心内部记日志，状态保持一致。
  pub(super) fn vt_write(&mut self, data: &[u8]) {
    // SAFETY: 句柄独占；借用切片在调用期间有效。
    unsafe { ffi::ghostty_terminal_vt_write(self.inner.as_ptr(), data.as_ptr(), data.len()) }
  }

  pub(super) fn resize(&mut self, cols: u16, rows: u16, cell_width_px: u32, cell_height_px: u32) -> VtResult<()> {
    let result =
      unsafe { ffi::ghostty_terminal_resize(self.inner.as_ptr(), cols, rows, cell_width_px, cell_height_px) };
    check(result)?;
    // 几何只在成功后记进共享状态（CSI 14/16/18t 的应答经 SIZE 回调读
    // 它）：失败时核心保持旧尺寸，不能让后续查询报出未生效的几何
    self.shared_mut().size = Some(ffi::SizeReportSize {
      rows,
      columns: cols,
      cell_width: cell_width_px,
      cell_height: cell_height_px,
    });
    Ok(())
  }

  pub(super) fn scroll_viewport(&mut self, scroll: ScrollViewport) {
    let raw: ffi::TerminalScrollViewport = scroll.into();
    // SAFETY: 句柄独占；tagged union 按值传递。
    let result = unsafe { ffi::ghostty_terminal_scroll_viewport(self.inner.as_ptr(), raw) };
    // 1.0 起返回 Result；失败仅 NULL 句柄或未知 tag，两者均不可达
    // （tagged union 由本 enum 构造，绑定与库同源）。失败即绑定与库
    // 错位，直接暴露。
    assert_eq!(result, ffi::Result::SUCCESS, "scroll_viewport failed");
  }

  // ---------- 网格寻址（慢路径） ----------

  pub(super) fn grid_ref(&self, point: ffi::Point) -> VtResult<GridRef> {
    // 1.0 起 GridRef 是固定布局（node+x+y），不再是 size 协商结构
    let mut grid_ref = ffi::GridRef::default();
    let result = unsafe { ffi::ghostty_terminal_grid_ref(self.inner.as_ptr(), point, &raw mut grid_ref) };
    check(result)?;
    Ok(GridRef { inner: grid_ref })
  }

  // ---------- 模式 / 光标 / 状态 ----------

  pub(super) fn mode(&self, mode: Mode) -> VtResult<bool> {
    let mut config = ffi::TerminalModeConfig {
      mode: mode.0,
      value: false,
    };
    let result =
      unsafe { ffi::ghostty_terminal_get(self.inner.as_ptr(), Data::MODE, std::ptr::from_mut(&mut config).cast()) };
    check(result)?;
    Ok(config.value)
  }

  pub(super) fn set_mode(&mut self, mode: Mode, value: bool) -> VtResult<()> {
    let config = ffi::TerminalModeConfig { mode: mode.0, value };
    self.set(Opt::MODE, &config)
  }

  pub(super) fn set_mode_default(&self, mode: Mode, value: bool) -> VtResult<()> {
    let config = ffi::TerminalModeConfig { mode: mode.0, value };
    self.set(Opt::MODE_DEFAULT, &config)
  }

  pub(super) fn cursor_x(&self) -> VtResult<u16> {
    self.get(Data::CURSOR_X)
  }

  pub(super) fn cursor_y(&self) -> VtResult<u16> {
    self.get(Data::CURSOR_Y)
  }

  pub(super) fn scrollbar(&self) -> VtResult<ffi::TerminalScrollbar> {
    self.get(Data::SCROLLBAR)
  }

  pub(super) fn scrollback_rows(&self) -> VtResult<usize> {
    self.get(Data::SCROLLBACK_ROWS)
  }

  // ---------- 颜色 / 调色板 ----------

  pub(super) fn color_palette(&self) -> VtResult<Palette> {
    self.get(Data::COLOR_PALETTE)
  }

  pub(super) fn default_color_palette(&self) -> VtResult<Palette> {
    self.get(Data::COLOR_PALETTE_DEFAULT)
  }

  pub(super) fn set_default_color_palette(&mut self, palette: Option<&Palette>) -> VtResult<()> {
    self.set_optional(Opt::COLOR_PALETTE, palette)
  }

  pub(super) fn fg_color(&self) -> VtResult<Option<ffi::ColorRgb>> {
    self.get_optional(Data::COLOR_FOREGROUND)
  }

  pub(super) fn default_fg_color(&self) -> VtResult<Option<ffi::ColorRgb>> {
    self.get_optional(Data::COLOR_FOREGROUND_DEFAULT)
  }

  pub(super) fn bg_color(&self) -> VtResult<Option<ffi::ColorRgb>> {
    self.get_optional(Data::COLOR_BACKGROUND)
  }

  pub(super) fn default_bg_color(&self) -> VtResult<Option<ffi::ColorRgb>> {
    self.get_optional(Data::COLOR_BACKGROUND_DEFAULT)
  }

  pub(super) fn cursor_color(&self) -> VtResult<Option<ffi::ColorRgb>> {
    self.get_optional(Data::COLOR_CURSOR)
  }

  pub(super) fn default_cursor_color(&self) -> VtResult<Option<ffi::ColorRgb>> {
    self.get_optional(Data::COLOR_CURSOR_DEFAULT)
  }

  pub(super) fn set_default_fg_color(&mut self, rgb: ffi::ColorRgb) -> VtResult<()> {
    self.set_optional(Opt::COLOR_FOREGROUND, Some(&rgb))
  }

  pub(super) fn set_default_bg_color(&mut self, rgb: ffi::ColorRgb) -> VtResult<()> {
    self.set_optional(Opt::COLOR_BACKGROUND, Some(&rgb))
  }

  pub(super) fn set_default_cursor_color(&mut self, rgb: ffi::ColorRgb) -> VtResult<()> {
    self.set_optional(Opt::COLOR_CURSOR, Some(&rgb))
  }

  // ---------- 配置 ----------

  pub(super) fn set_scrollback_max_lines(&mut self, max: Option<usize>) -> VtResult<()> {
    self.set_optional(Opt::SCROLLBACK_MAX_LINES, max.as_ref())
  }

  // 调用方只在 Windows 关 resize 回拉（ConPTY 自带一屏回拉，核心再拉会重复）；
  // 非 Windows 取核心默认。门控与调用点同在 `#[cfg(windows)]`。
  #[cfg(windows)]
  pub(super) fn set_resize_pull_scrollback(&mut self, enabled: bool) -> VtResult<()> {
    self.set(Opt::RESIZE_PULL_SCROLLBACK, &enabled)
  }

  pub(super) fn set_glyph_protocol_enabled(&mut self, enabled: bool) -> VtResult<()> {
    self.set(Opt::GLYPH_PROTOCOL, &enabled)
  }

  /// kitty 图像存储字节上限（ADR-065）。None 恢复核心默认 10 MB；
  /// 构建期禁用图像协议时核心报 UNSUPPORTED，随构造的 let _ = 容忍。
  pub(super) fn set_kitty_image_storage_limit(&mut self, limit: Option<u64>) -> VtResult<()> {
    self.set_optional(Opt::KITTY_IMAGE_STORAGE_LIMIT, limit.as_ref())
  }

  /// kitty 图像介质放开（ADR-078 / GX-06）：本地会话放开 file / temp file /
  /// shared memory。库在 Windows 不支持 shared memory，
  /// 选项照设、由核心如实应答。临时文件介质的选项值是 GhosttyString——
  /// 期望存放临时文件的目录（terminal.h；核心在 set 内拷贝），不是 bool，
  /// 目录口径按契约走系统临时目录。
  pub(super) fn set_kitty_image_medium(&mut self, file: bool, temp_file: bool, shared_memory: bool) -> VtResult<()> {
    self.set(Opt::KITTY_IMAGE_MEDIUM_FILE, &file)?;
    if temp_file {
      let directory = std::env::temp_dir();
      let path = directory.as_os_str().as_encoded_bytes();
      let string = ffi::String {
        ptr: path.as_ptr(),
        len: path.len(),
      };
      self.set(Opt::KITTY_IMAGE_MEDIUM_TEMP_FILE, &string)?;
    } else {
      self.set_optional(Opt::KITTY_IMAGE_MEDIUM_TEMP_FILE, None::<&ffi::String>)?;
    }
    self.set(Opt::KITTY_IMAGE_MEDIUM_SHARED_MEM, &shared_memory)
  }

  /// 流续段跟踪上限（RS-04）：输出停在半个序列里时快照才可能成功。
  /// 0 = 关闭跟踪。
  pub(super) fn set_continuation_max_bytes(&mut self, max: u64) -> VtResult<()> {
    self.set(Opt::CONTINUATION_MAX_BYTES, &max)
  }

  /// kitty 图像存储的借用句柄。出参指针借用自核心，到下一次变更性调用
  /// （vt_write/reset）前有效——读取方一趟内即取即用，不跨调用持有。
  /// 构建期禁用图像协议（UNSUPPORTED）与空句柄都归一为 None。
  pub(super) fn kitty_graphics(&self) -> Option<Graphics<'_>> {
    match self.get::<ffi::KittyGraphics>(Data::KITTY_GRAPHICS) {
      Ok(inner) if !inner.is_null() => Some(Graphics {
        inner,
        _borrow: std::marker::PhantomData,
      }),
      _ => None,
    }
  }

  /// 推进 kitty 动画到 now_ms（GX-04），返回下一帧时刻；没有播放中的
  /// 动画为 None（NO_VALUE），图像协议被裁掉的构建为 None（UNSUPPORTED）。
  pub(super) fn animation_tick(&self, now_ms: u64) -> Option<u64> {
    let graphics = self.kitty_graphics()?;
    let mut next = 0u64;
    // SAFETY: 出参指针在调用期内有效；句柄借用自本终端。
    let result =
      unsafe { ffi::ghostty_kitty_graphics_animation_tick(graphics.inner, now_ms, std::ptr::from_mut(&mut next)) };
    (result == ffi::Result::SUCCESS).then_some(next)
  }

  // ---------- 快照 / 压缩（RS / ADR-078） ----------

  /// 导出核心二进制快照（RS-01）。两段式缓冲：先问容量再取值。
  pub(super) fn snapshot_encode(&mut self) -> VtResult<Vec<u8>> {
    let mut needed = 0usize;
    // SAFETY: 借用切片在调用期内有效；首查传空缓冲。
    let result = unsafe {
      ffi::ghostty_snapshot_encode_buf(
        self.inner.as_ptr(),
        std::ptr::null_mut(),
        0,
        std::ptr::from_mut(&mut needed),
      )
    };
    if result != ffi::Result::OUT_OF_SPACE || needed == 0 {
      return Err(vt_error(result, needed));
    }
    let mut bytes = vec![0u8; needed];
    // SAFETY: 缓冲按回带容量分配。
    let result = unsafe {
      ffi::ghostty_snapshot_encode_buf(
        self.inner.as_ptr(),
        bytes.as_mut_ptr(),
        bytes.len(),
        std::ptr::from_mut(&mut needed),
      )
    };
    check(result)?;
    bytes.truncate(needed);
    Ok(bytes)
  }

  /// 空闲压缩步进（RS-19）：增量模式做一批有上限的工作。三态结果给
  /// 调度器：UNSUPPORTED（平台不支持）后不再排唤醒，不能与 COMPLETE 合流。
  pub(super) fn compress_step(&mut self) -> VtResult<ffi::TerminalCompressionResult::Type> {
    let mut result = ffi::TerminalCompressionResult::UNSUPPORTED;
    // SAFETY: 出参指针在调用期内有效。
    let code = unsafe {
      ffi::ghostty_terminal_compress(
        self.inner.as_ptr(),
        ffi::TerminalCompressionMode::INCREMENTAL,
        std::ptr::from_mut(&mut result),
      )
    };
    check(code)?;
    Ok(result)
  }

  /// 压缩活动代数（RS-19）：变化时才需要重新安排后续批次。
  pub(super) fn compression_activity(&self) -> VtResult<u64> {
    let mut activity = 0u64;
    // SAFETY: 出参指针在调用期内有效。
    let result =
      unsafe { ffi::ghostty_terminal_compression_activity(self.inner.as_ptr(), std::ptr::from_mut(&mut activity)) };
    check(result)?;
    Ok(activity)
  }

  // ---------- 工作目录 / 指针形状 / 选区 ----------

  /// 当前选区快照（核心持有选区状态，随输出自动跟踪，CORE-15）。
  pub(super) fn selection(&self) -> VtResult<ffi::Selection> {
    self.get(Data::SELECTION)
  }

  /// 安装选区（None 清除）。
  pub(super) fn set_selection(&mut self, selection: Option<&ffi::Selection>) -> VtResult<()> {
    self.set_optional(Opt::SELECTION, selection)
  }

  /// 选区端点按从左上到右下排序（复制文本的遍历基准）。
  pub(super) fn selection_ordered(&self, selection: &ffi::Selection) -> VtResult<ffi::Selection> {
    let mut ordered = ffi::Selection::default();
    // SAFETY: 出入参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_terminal_selection_ordered(
        self.inner.as_ptr(),
        std::ptr::from_ref(selection),
        ffi::SelectionOrder::FORWARD,
        std::ptr::from_mut(&mut ordered),
      )
    };
    check(result)?;
    Ok(ordered)
  }

  /// 网格引用 → 指定坐标系的坐标（选区范围与搜索匹配折算回本仓行号）。
  pub(super) fn point_from_ref(&self, r: &ffi::GridRef, tag: ffi::PointTag::Type) -> Option<ffi::PointCoordinate> {
    let mut out = ffi::PointCoordinate::default();
    // SAFETY: 出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_terminal_point_from_grid_ref(
        self.inner.as_ptr(),
        std::ptr::from_ref(r),
        tag,
        std::ptr::from_mut(&mut out),
      )
    };
    (result == ffi::Result::SUCCESS).then_some(out)
  }

  /// 选区的 Ghostty 口径复制文本（CORE-14）：软换行拼接、行尾空白裁剪，
  /// 经库 Formatter 产出。
  pub(super) fn selection_text(&self) -> Option<String> {
    let snapshot = self.selection().ok()?;
    let mut raw: ffi::Formatter = std::ptr::null_mut();
    // SAFETY: 出参指针在调用期内有效。
    let result = unsafe {
      ffi::ghostty_formatter_terminal_new(std::ptr::null(), std::ptr::from_mut(&mut raw), self.inner.as_ptr())
    };
    if result != ffi::Result::SUCCESS {
      return None;
    }
    // SAFETY: 成功调用返回非空句柄；下面统一 free。
    let formatter = unsafe { NonNull::new_unchecked(raw) };
    let yes = true;
    // SAFETY: 各选项值是 bool，借用至调用返回。
    unsafe {
      ffi::ghostty_formatter_set(
        formatter.as_ptr(),
        ffi::FormatterOption::GHOSTTY_FORMATTER_OPT_UNWRAP,
        std::ptr::from_ref(&yes).cast(),
      );
      ffi::ghostty_formatter_set(
        formatter.as_ptr(),
        ffi::FormatterOption::GHOSTTY_FORMATTER_OPT_TRIM,
        std::ptr::from_ref(&yes).cast(),
      );
      ffi::ghostty_formatter_set(
        formatter.as_ptr(),
        ffi::FormatterOption::GHOSTTY_FORMATTER_OPT_SELECTION,
        std::ptr::from_ref(&snapshot).cast(),
      );
    }
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len = 0usize;
    // SAFETY: formatter 句柄独占；出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_formatter_format_alloc(
        formatter.as_ptr(),
        std::ptr::null(),
        std::ptr::from_mut(&mut ptr),
        std::ptr::from_mut(&mut len),
      )
    };
    let text = (result == ffi::Result::SUCCESS && !ptr.is_null()).then(|| {
      // SAFETY: format_alloc 产出的缓冲按契约归调用方所有
      let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
      String::from_utf8_lossy(bytes).into_owned()
    });
    if !ptr.is_null() {
      // SAFETY: NULL 分配器配对的 ghostty_free 归还缓冲
      unsafe { ffi::ghostty_free(std::ptr::null(), ptr, len) };
    }
    // SAFETY: 句柄独占
    unsafe { ffi::ghostty_formatter_free(formatter.as_ptr()) };
    text.filter(|text| !text.is_empty())
  }

  // ---------- 搜索 / 选区手势句柄透出 ----------

  pub(super) fn raw(&self) -> ffi::Terminal {
    self.inner.as_ptr()
  }

  /// 设置明暗（CORE-25）：COLOR_SCHEME 查询应答与 2031 上报的输入。
  pub(super) fn set_color_scheme_dark(&mut self, dark: bool) {
    self.shared_mut().color_scheme_dark = dark;
  }

  /// 当前明暗值（变化检测用）。
  pub(super) fn dark_scheme(&self) -> bool {
    // SAFETY: shared 的别名纪律同 shared_mut：vt_write 期间 C 侧访问与
    // 本读取不会重叠（调用方都在 &mut self 上下文里）。
    unsafe { self.shared.as_ref().color_scheme_dark }
  }

  // ---------- 事件 ----------

  /// 取走回调攒下的事件（按 VT 流产生的顺序）。
  pub(super) fn events(&mut self) -> std::vec::Drain<'_, VtEvent> {
    self.shared_mut().events.drain(..)
  }

  // ---------- tagged get/set 底座 ----------

  fn get<T>(&self, tag: Data::Type) -> VtResult<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let result = unsafe { ffi::ghostty_terminal_get(self.inner.as_ptr(), tag, value.as_mut_ptr().cast()) };
    check(result)?;
    // SAFETY: 成功调用后出参已写入。
    Ok(unsafe { value.assume_init() })
  }

  fn get_optional<T>(&self, tag: Data::Type) -> VtResult<Option<T>> {
    let mut value = MaybeUninit::<T>::zeroed();
    let result = unsafe { ffi::ghostty_terminal_get(self.inner.as_ptr(), tag, value.as_mut_ptr().cast()) };
    match result {
      ffi::Result::SUCCESS => Ok(Some(unsafe { value.assume_init() })), // SAFETY: 同 get
      ffi::Result::NO_VALUE => Ok(None),
      code => Err(vt_error(code, 0)),
    }
  }

  fn set<T>(&self, tag: Opt::Type, value: &T) -> VtResult<()> {
    let result = unsafe { ffi::ghostty_terminal_set(self.inner.as_ptr(), tag, std::ptr::from_ref(value).cast()) };
    check(result)
  }

  fn set_ptr(&self, tag: Opt::Type, ptr: *const c_void) -> VtResult<()> {
    let result = unsafe { ffi::ghostty_terminal_set(self.inner.as_ptr(), tag, ptr) };
    check(result)
  }

  fn set_optional<T>(&self, tag: Opt::Type, value: Option<&T>) -> VtResult<()> {
    let ptr = value.map_or(std::ptr::null(), std::ptr::from_ref);
    let result = unsafe { ffi::ghostty_terminal_set(self.inner.as_ptr(), tag, ptr.cast()) };
    check(result)
  }
}

/// 一次性快照解码器（RS-06–11）：借调用方的字节缓冲，`Drop` 释放。
/// 解码产出的终端归调用方所有，不随解码器释放。
pub(super) struct SnapshotDecoder<'a> {
  inner: ffi::SnapshotDecoder,
  /// 解码器借用源缓冲直到释放：把生命周期钉在类型上。
  source: std::marker::PhantomData<&'a [u8]>,
}

impl<'a> SnapshotDecoder<'a> {
  /// 在快照字节上建解码器。
  pub(super) fn new(snapshot: &'a [u8]) -> VtResult<Self> {
    let mut decoder: ffi::SnapshotDecoder = std::ptr::null_mut();
    // SAFETY: 快照缓冲借用至解码器释放（生命周期参数保证）。
    let result = unsafe {
      ffi::ghostty_snapshot_decoder_new_buf(
        std::ptr::null(),
        std::ptr::from_mut(&mut decoder),
        snapshot.as_ptr(),
        snapshot.len(),
      )
    };
    check(result)?;
    // SAFETY: 成功的 new_buf 返回独占的合法解码器。
    Ok(Self {
      inner: decoder,
      source: std::marker::PhantomData,
    })
  }

  /// 设解码器选项（只能在解码开始前）。
  pub(super) fn set<T>(&self, option: ffi::SnapshotDecoderOption::Type, value: &T) -> VtResult<()> {
    // SAFETY: 选项值类型由调用点按文档给定，借用期覆盖调用。
    check(unsafe { ffi::ghostty_snapshot_decoder_set(self.inner, option, std::ptr::from_ref(value).cast()) })
  }

  /// 一次性解码整个快照。
  pub(super) fn decode(&self) -> VtResult<Terminal> {
    let mut raw: ffi::Terminal = std::ptr::null_mut();
    // SAFETY: 出参在调用期内有效。
    let result = unsafe { ffi::ghostty_snapshot_decoder_decode(self.inner, std::ptr::from_mut(&mut raw)) };
    check(result)?;
    if raw.is_null() {
      return Err(VtError::OutOfMemory);
    }
    // SAFETY: 解码器成功产出的合法终端，本仓独占接管。
    unsafe { Terminal::from_raw(raw) }
  }
}

impl Drop for SnapshotDecoder<'_> {
  fn drop(&mut self) {
    // SAFETY: 解码器是一次性对象，无论成败都释放；成功产出的终端不随它释放。
    unsafe { ffi::ghostty_snapshot_decoder_free(self.inner) };
  }
}

impl Drop for Terminal {
  fn drop(&mut self) {
    // SAFETY: 句柄独占；free 后不会再有回调触碰 shared。
    unsafe {
      ffi::ghostty_terminal_free(self.inner.as_ptr());
      drop(Box::from_raw(self.shared.as_ptr()));
    }
  }
}

// ---------- 渲染快照（视口行走） ----------

/// 视口渲染快照状态。update 之后、下次 update 之前可读；上游用
/// Snapshot/迭代器生命周期保证这一点，这里由 refresh 的调用范围保证
/// （适配层是唯一消费者，update 与读取都在 refresh 一趟内完成）。
pub(super) struct RenderState {
  inner: NonNull<ffi::RenderStateImpl>,
}

impl RenderState {
  pub(super) fn new() -> VtResult<Self> {
    let mut raw: ffi::RenderState = std::ptr::null_mut();
    let result = unsafe { ffi::ghostty_render_state_new(std::ptr::null(), &raw mut raw) };
    check(result)?;
    // SAFETY: 成功调用返回非空句柄。
    Ok(Self {
      // SAFETY: 同上。
      inner: unsafe { NonNull::new_unchecked(raw) },
    })
  }

  /// 从终端更新快照（消耗核心的脏状态，与内部渲染路径同款）。
  pub(super) fn update(&mut self, terminal: &Terminal) -> VtResult<()> {
    let result = unsafe { ffi::ghostty_render_state_update(self.inner.as_ptr(), terminal.inner.as_ptr()) };
    check(result)
  }

  /// 渲染态的底层句柄（BSU 现场抓帧回调经 Shared 持有；生命周期与
  /// RenderState 本体一致）。
  pub(super) fn as_mut_ptr(&mut self) -> *mut ffi::RenderStateImpl {
    self.inner.as_ptr()
  }

  /// 光标全量信息（形状/可见/闪烁）。
  pub(super) fn cursor(&self) -> VtResult<ffi::RenderStateCursor> {
    let mut raw = sized!(ffi::RenderStateCursor);
    let result = unsafe {
      ffi::ghostty_render_state_get(
        self.inner.as_ptr(),
        ffi::RenderStateData::CURSOR,
        std::ptr::from_mut(&mut raw).cast(),
      )
    };
    check(result)?;
    Ok(raw)
  }

  /// 把行迭代器装到本快照（ROW_ITERATOR 的出参就是迭代器句柄）。
  pub(super) fn attach(&self, rows: &mut RowIterator) -> VtResult<()> {
    let result = unsafe {
      ffi::ghostty_render_state_get(
        self.inner.as_ptr(),
        ffi::RenderStateData::ROW_ITERATOR,
        std::ptr::from_mut(&mut rows.inner).cast(),
      )
    };
    check(result)
  }

  /// 放置列表代数（ADR-065）：上次 update 后放置列表的变更计数，只比较
  /// 相等性。与上次一致 = 列表未变，可整表跳过重读；0 = 无图像或协议
  /// 禁用。读取失败按 0 处理（无图像）。
  pub(super) fn image_placements_generation(&self) -> u64 {
    let mut value = MaybeUninit::<u64>::zeroed();
    // SAFETY: 出参指针在调用期内有效。
    let result = unsafe {
      ffi::ghostty_render_state_get(
        self.inner.as_ptr(),
        ffi::RenderStateData::IMAGE_PLACEMENTS_GENERATION,
        value.as_mut_ptr().cast(),
      )
    };
    match result {
      ffi::Result::SUCCESS =>
      // SAFETY: 成功后已写入。
      unsafe { value.assume_init() },
      _ => 0,
    }
  }

  /// 脏档（RN-01）：0 全净（无需重画任何行）、1 局部（按行脏标记增量）、
  /// 2 全脏（整屏重物化）。
  pub(super) fn dirty_level(&self) -> u8 {
    let mut level = 0u32;
    // SAFETY: 出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_render_state_get(
        self.inner.as_ptr(),
        ffi::RenderStateData::DIRTY,
        std::ptr::from_mut(&mut level).cast(),
      )
    };
    if result == ffi::Result::SUCCESS {
      level.min(2) as u8
    } else {
      2
    }
  }

  /// 标记全部已画（RN-01）：物化完一帧后调用，脏行信息从此帧算起。
  pub(super) fn clean(&mut self) {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_clean(self.inner.as_ptr()) };
  }
}

impl Drop for RenderState {
  fn drop(&mut self) {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_free(self.inner.as_ptr()) }
  }
}

/// 视口行迭代器。attach 到快照后按行推进。
pub(super) struct RowIterator {
  inner: NonNull<ffi::RenderStateRowIteratorImpl>,
}

impl RowIterator {
  pub(super) fn new() -> VtResult<Self> {
    let mut raw: ffi::RenderStateRowIterator = std::ptr::null_mut();
    let result = unsafe { ffi::ghostty_render_state_row_iterator_new(std::ptr::null(), &raw mut raw) };
    check(result)?;
    Ok(Self {
      // SAFETY: 成功调用返回非空句柄。
      inner: unsafe { NonNull::new_unchecked(raw) },
    })
  }

  pub(super) fn attach(&mut self, render: &RenderState) -> VtResult<()> {
    render.attach(self)
  }

  /// 推进到下一行；false = 迭代结束。
  pub(super) fn next(&mut self) -> bool {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_row_iterator_next(self.inner.as_ptr()) }
  }

  /// 把格迭代器装到当前行（CELLS 的出参就是格迭代器句柄）。
  pub(super) fn attach_cells(&mut self, cells: &mut CellIterator) -> VtResult<()> {
    let result = unsafe {
      ffi::ghostty_render_state_row_get(
        self.inner.as_ptr(),
        ffi::RenderStateRowData::CELLS,
        std::ptr::from_mut(&mut cells.inner).cast(),
      )
    };
    check(result)
  }

  /// 当前行是否脏（RN-01 增量物化的行级判据）。
  pub(super) fn dirty(&mut self) -> bool {
    let mut dirty = false;
    // SAFETY: 出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_render_state_row_get(
        self.inner.as_ptr(),
        ffi::RenderStateRowData::DIRTY,
        std::ptr::from_mut(&mut dirty).cast(),
      )
    };
    result == ffi::Result::SUCCESS && dirty
  }
}

impl Drop for RowIterator {
  fn drop(&mut self) {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_row_iterator_free(self.inner.as_ptr()) }
  }
}

/// 行内格迭代器。attach 到某行后按列定位读取。
pub(super) struct CellIterator {
  inner: NonNull<ffi::RenderStateRowCellsImpl>,
}

impl CellIterator {
  pub(super) fn new() -> VtResult<Self> {
    let mut raw: ffi::RenderStateRowCells = std::ptr::null_mut();
    let result = unsafe { ffi::ghostty_render_state_row_cells_new(std::ptr::null(), &raw mut raw) };
    check(result)?;
    Ok(Self {
      // SAFETY: 成功调用返回非空句柄。
      inner: unsafe { NonNull::new_unchecked(raw) },
    })
  }

  /// 定位到指定列，后续读取都是该格。
  pub(super) fn select(&mut self, x: u16) -> VtResult<()> {
    let result = unsafe { ffi::ghostty_render_state_row_cells_select(self.inner.as_ptr(), x) };
    check(result)
  }

  pub(super) fn raw_cell(&self) -> VtResult<ffi::Cell> {
    self.get(ffi::RenderStateRowCellsData::RAW)
  }

  pub(super) fn style(&self) -> VtResult<ffi::Style> {
    // Style 1.0 起固定 16 字节布局，无 size 字段
    let mut value = ffi::Style::default();
    let result = unsafe {
      ffi::ghostty_render_state_row_cells_get(
        self.inner.as_ptr(),
        ffi::RenderStateRowCellsData::STYLE,
        std::ptr::from_mut(&mut value).cast(),
      )
    };
    check(result)?;
    Ok(value)
  }

  /// 当前格的字形簇 UTF-8 追加进 `out`。两段式缓冲：64 字节栈缓冲
  /// 不够时按回写长度扩容重试。
  pub(super) fn graphemes_utf8(&self, out: &mut String) -> VtResult<()> {
    let mut scratch = [0u8; 64];
    let mut buf = ffi::Buffer {
      ptr: scratch.as_mut_ptr(),
      cap: scratch.len(),
      len: 0,
    };
    let result = unsafe {
      ffi::ghostty_render_state_row_cells_get(
        self.inner.as_ptr(),
        ffi::RenderStateRowCellsData::GRAPHEMES_UTF8,
        std::ptr::from_mut(&mut buf).cast(),
      )
    };
    let bytes: Vec<u8>;
    let written: &[u8] = match result {
      ffi::Result::SUCCESS => &scratch[..buf.len],
      ffi::Result::OUT_OF_SPACE => {
        let mut grown = vec![0u8; buf.len];
        buf = ffi::Buffer {
          ptr: grown.as_mut_ptr(),
          cap: grown.len(),
          len: 0,
        };
        let result = unsafe {
          ffi::ghostty_render_state_row_cells_get(
            self.inner.as_ptr(),
            ffi::RenderStateRowCellsData::GRAPHEMES_UTF8,
            std::ptr::from_mut(&mut buf).cast(),
          )
        };
        check(result)?;
        grown.truncate(buf.len);
        bytes = grown;
        &bytes
      }
      code => return Err(vt_error(code, 0)),
    };
    // SAFETY: 核心写的是 UTF-8；损坏字节按无效值报错（同上游）
    let text = std::str::from_utf8(written).map_err(|_| VtError::InvalidValue)?;
    out.push_str(text);
    Ok(())
  }

  fn get<T>(&self, tag: ffi::RenderStateRowCellsData::Type) -> VtResult<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let result =
      unsafe { ffi::ghostty_render_state_row_cells_get(self.inner.as_ptr(), tag, value.as_mut_ptr().cast()) };
    check(result)?;
    Ok(unsafe { value.assume_init() }) // SAFETY: 成功后已写入
  }
}

impl Drop for CellIterator {
  fn drop(&mut self) {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_row_cells_free(self.inner.as_ptr()) }
  }
}

// ---------- kitty graphics（ADR-065：渲染态放置 + 存储像素） ----------

/// kitty 图像存储的借用句柄（出参指针借用自 Terminal，生命周期不外传）。
pub(super) struct Graphics<'a> {
  inner: ffi::KittyGraphics,
  _borrow: std::marker::PhantomData<&'a ()>,
}

impl Graphics<'_> {
  /// 按图像 ID 取图像句柄（同为借用指针）。空指针 = 该 ID 不存在。
  pub(super) fn image(&self, id: u32) -> Option<Image<'_>> {
    // SAFETY: 存储句柄在借用期内有效。
    let inner = unsafe { ffi::ghostty_kitty_graphics_image(self.inner, id) };
    if inner.is_null() {
      None
    } else {
      Some(Image {
        inner,
        _borrow: std::marker::PhantomData,
      })
    }
  }
}

/// 单个 kitty 图像：几何标量与解码完成的像素（PNG/zlib 在核心已解好）。
pub(super) struct Image<'a> {
  inner: ffi::KittyGraphicsImage,
  _borrow: std::marker::PhantomData<&'a ()>,
}

impl Image<'_> {
  fn get<T>(&self, tag: ffi::KittyGraphicsImageData::Type) -> VtResult<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let result = unsafe { ffi::ghostty_kitty_graphics_image_get(self.inner, tag, value.as_mut_ptr().cast()) };
    check(result)?;
    Ok(unsafe { value.assume_init() }) // SAFETY: 成功后已写入
  }

  /// 归一 RGBA8 的像素与尺寸。像素未到齐（NO_VALUE）、格式未知或长度
  /// 对不上时返回 None。核心内存即取即拷，函数返回后不依赖借用。
  pub(super) fn rgba_pixels(&self) -> Option<ImagePixels> {
    let width = self.get::<u32>(ffi::KittyGraphicsImageData::WIDTH).ok()?;
    let height = self.get::<u32>(ffi::KittyGraphicsImageData::HEIGHT).ok()?;
    let format = self
      .get::<ffi::KittyImageFormat::Type>(ffi::KittyGraphicsImageData::FORMAT)
      .ok()?;
    let raw = self.get::<ffi::String>(ffi::KittyGraphicsImageData::PIXELS).ok()?;
    let expected = usize::try_from(u64::from(width))
      .ok()?
      .checked_mul(usize::try_from(height).ok()?)?;
    let bytes =
      // SAFETY: 成功的 PIXELS 出参指向核心内存的 raw.len 字节，本趟读取内有效。
      unsafe { std::slice::from_raw_parts(raw.ptr, raw.len) };
    let rgba = match format {
      ffi::KittyImageFormat::RGBA if bytes.len() == expected * 4 => Arc::from(bytes),
      ffi::KittyImageFormat::RGB if bytes.len() == expected * 3 => expand_rgb(bytes),
      ffi::KittyImageFormat::GRAY_ALPHA if bytes.len() == expected * 2 => expand_gray_alpha(bytes),
      ffi::KittyImageFormat::GRAY if bytes.len() == expected => expand_gray(bytes),
      // PNG 不会出现（核心入库前已解码）；长度对不上按无像素处理
      _ => return None,
    };
    Some(ImagePixels { width, height, rgba })
  }
}

/// 归一后的图像像素。
pub(super) struct ImagePixels {
  pub(super) width: u32,
  pub(super) height: u32,
  pub(super) rgba: Arc<[u8]>,
}

fn expand_rgb(bytes: &[u8]) -> Arc<[u8]> {
  bytes
    .as_chunks::<3>()
    .0
    .iter()
    .flat_map(|px| [px[0], px[1], px[2], u8::MAX])
    .collect()
}

fn expand_gray_alpha(bytes: &[u8]) -> Arc<[u8]> {
  bytes
    .as_chunks::<2>()
    .0
    .iter()
    .flat_map(|px| [px[0], px[0], px[0], px[1]])
    .collect()
}

fn expand_gray(bytes: &[u8]) -> Arc<[u8]> {
  bytes.iter().flat_map(|&v| [v, v, v, u8::MAX]).collect()
}

/// 渲染态报出的一个图像放置（位图另行按 image_id 从存储读，ADR-065）。
#[derive(Debug)]
pub(super) struct PlacementMeta {
  pub(super) protocol: ffi::ImageProtocol::Type,
  pub(super) image_id: u32,
  pub(super) generation: u64,
  pub(super) layer: ffi::ImageLayer::Type,
  pub(super) z: i32,
  pub(super) viewport_col: i32,
  pub(super) viewport_row: i32,
  pub(super) cell_offset_x: u32,
  pub(super) cell_offset_y: u32,
  pub(super) pixel_width: u32,
  pub(super) pixel_height: u32,
  pub(super) source_x: u32,
  pub(super) source_y: u32,
  pub(super) source_width: u32,
  pub(super) source_height: u32,
}

/// 视口图像放置迭代器。attach 到快照后逐放置推进；像素未到齐的放置被
/// 上游跳过（不会产出读不到位图的项）。
pub(super) struct ImageIterator {
  inner: NonNull<ffi::RenderStateImageIteratorImpl>,
}

impl ImageIterator {
  pub(super) fn new() -> VtResult<Self> {
    let mut raw: ffi::RenderStateImageIterator = std::ptr::null_mut();
    // SAFETY: 出参指针在调用期内有效；成功返回非空句柄。
    let result = unsafe { ffi::ghostty_render_state_image_iterator_new(std::ptr::null(), &raw mut raw) };
    check(result)?;
    Ok(Self {
      // SAFETY: 同上。
      inner: unsafe { NonNull::new_unchecked(raw) },
    })
  }

  /// 装到本帧快照（IMAGE_ITERATOR 的出参就是迭代器句柄）。
  pub(super) fn attach(&mut self, render: &RenderState) -> VtResult<()> {
    let result = unsafe {
      ffi::ghostty_render_state_get(
        render.inner.as_ptr(),
        ffi::RenderStateData::IMAGE_ITERATOR,
        std::ptr::from_mut(&mut self.inner).cast(),
      )
    };
    check(result)
  }

  /// 推进到下一放置；false = 迭代结束。
  pub(super) fn next(&mut self) -> bool {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_image_iterator_next(self.inner.as_ptr()) }
  }

  /// 读全当前放置的绘制元数据。
  pub(super) fn placement(&self) -> VtResult<PlacementMeta> {
    Ok(PlacementMeta {
      // 当前只有 kitty；读取方按协议跳过未知来源，避免将来新增协议的
      // image_id 撞车画出别的存储里的图（上游文档要求消费方按协议分派）。
      protocol: self.get(ffi::RenderStateImageData::PROTOCOL)?,
      image_id: self.get(ffi::RenderStateImageData::IMAGE_ID)?,
      generation: self.get(ffi::RenderStateImageData::IMAGE_GENERATION)?,
      layer: self.get(ffi::RenderStateImageData::LAYER)?,
      z: self.get(ffi::RenderStateImageData::Z)?,
      viewport_col: self.get(ffi::RenderStateImageData::VIEWPORT_COL)?,
      viewport_row: self.get(ffi::RenderStateImageData::VIEWPORT_ROW)?,
      cell_offset_x: self.get(ffi::RenderStateImageData::CELL_OFFSET_X)?,
      cell_offset_y: self.get(ffi::RenderStateImageData::CELL_OFFSET_Y)?,
      pixel_width: self.get(ffi::RenderStateImageData::PIXEL_WIDTH)?,
      pixel_height: self.get(ffi::RenderStateImageData::PIXEL_HEIGHT)?,
      source_x: self.get(ffi::RenderStateImageData::SOURCE_X)?,
      source_y: self.get(ffi::RenderStateImageData::SOURCE_Y)?,
      source_width: self.get(ffi::RenderStateImageData::SOURCE_WIDTH)?,
      source_height: self.get(ffi::RenderStateImageData::SOURCE_HEIGHT)?,
    })
  }

  fn get<T>(&self, tag: ffi::RenderStateImageData::Type) -> VtResult<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let result = unsafe { ffi::ghostty_render_state_image_get(self.inner.as_ptr(), tag, value.as_mut_ptr().cast()) };
    check(result)?;
    Ok(unsafe { value.assume_init() }) // SAFETY: 成功后已写入
  }
}

impl Drop for ImageIterator {
  fn drop(&mut self) {
    // SAFETY: 句柄独占。
    unsafe { ffi::ghostty_render_state_image_iterator_free(self.inner.as_ptr()) }
  }
}

// ---------- grid_ref 慢路径 ----------

/// 已解析的网格位置引用：只在下一次终端更新前有效，取得后立即读取
/// （上游用生命周期保证，这里靠调用方即取即用）。
pub(super) struct GridRef {
  inner: ffi::GridRef,
}

impl GridRef {
  pub(super) fn cell(&self) -> VtResult<ffi::Cell> {
    let mut v = ffi::Cell::default();
    let result = unsafe { ffi::ghostty_grid_ref_cell(std::ptr::from_ref(&self.inner), &raw mut v) };
    check(result)?;
    Ok(v)
  }

  pub(super) fn row(&self) -> VtResult<ffi::Row> {
    let mut v = ffi::Row::default();
    let result = unsafe { ffi::ghostty_grid_ref_row(std::ptr::from_ref(&self.inner), &raw mut v) };
    check(result)?;
    Ok(v)
  }

  pub(super) fn style(&self) -> VtResult<ffi::Style> {
    let mut v = ffi::Style::default();
    let result = unsafe { ffi::ghostty_grid_ref_style(std::ptr::from_ref(&self.inner), &raw mut v) };
    check(result)?;
    Ok(v)
  }

  /// 字形簇码点写入 `buf`，返回写入数；缓冲不够时 Err(OutOfSpace)
  /// 带所需容量（两段式）。
  pub(super) fn graphemes(&self, buf: &mut [char]) -> VtResult<usize> {
    let mut len = 0;
    let result = unsafe {
      ffi::ghostty_grid_ref_graphemes(
        std::ptr::from_ref(&self.inner),
        std::ptr::from_mut(buf).cast(),
        buf.len(),
        &raw mut len,
      )
    };
    match result {
      ffi::Result::SUCCESS => Ok(len),
      code => Err(vt_error(code, len)),
    }
  }

  /// 超链接 URI 字节写入 `buf`，返回写入数；协议同 [`GridRef::graphemes`]。
  pub(super) fn hyperlink_uri(&self, buf: &mut [u8]) -> VtResult<usize> {
    let mut len = 0;
    let result = unsafe {
      ffi::ghostty_grid_ref_hyperlink_uri(
        std::ptr::from_ref(&self.inner),
        std::ptr::from_mut(buf).cast(),
        buf.len(),
        &raw mut len,
      )
    };
    match result {
      ffi::Result::SUCCESS => Ok(len),
      code => Err(vt_error(code, len)),
    }
  }
}

// ---------- cell/row 低层读取（tagged get 的自由函数） ----------

pub(super) fn cell_has_text(cell: ffi::Cell) -> VtResult<bool> {
  cell_get(cell, ffi::CellData::HAS_TEXT)
}

pub(super) fn cell_has_hyperlink(cell: ffi::Cell) -> VtResult<bool> {
  cell_get(cell, ffi::CellData::HAS_HYPERLINK)
}

pub(super) fn cell_wide(cell: ffi::Cell) -> VtResult<ffi::CellWide::Type> {
  cell_get(cell, ffi::CellData::WIDE)
}

/// 格的语义内容（OSC 133：输出 / 输入 / 提示符）。命令文本按它挑出 B–C
/// 区间的输入格。注意不是 `CONTENT_TAG`——那是格的内容种类（码点 / 字素）。
pub(super) fn cell_semantic_content(cell: ffi::Cell) -> VtResult<ffi::CellSemanticContent::Type> {
  cell_get(cell, ffi::CellData::SEMANTIC_CONTENT)
}

/// 无文字格是否携带直接背景色，以及颜色所在槽。数值来自公开 C 头文件
/// `screen.h` 的 GhosttyCellContentTag；绑定生成器没有为它生成模块。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CellBackgroundKind {
  None,
  Palette,
  Rgb,
}

pub(super) fn cell_background_kind(cell: ffi::Cell) -> VtResult<CellBackgroundKind> {
  const BG_COLOR_PALETTE: i32 = 2;
  const BG_COLOR_RGB: i32 = 3;
  Ok(match cell_get::<i32>(cell, ffi::CellData::CONTENT_TAG)? {
    BG_COLOR_PALETTE => CellBackgroundKind::Palette,
    BG_COLOR_RGB => CellBackgroundKind::Rgb,
    _ => CellBackgroundKind::None,
  })
}

/// background-only 格自带的真彩色背景。
pub(super) fn cell_bg_rgb(cell: ffi::Cell) -> VtResult<Option<ffi::ColorRgb>> {
  cell_get_optional(cell, ffi::CellData::COLOR_RGB)
}

/// background-only 格自带的调色板背景。
pub(super) fn cell_bg_palette(cell: ffi::Cell) -> VtResult<Option<ffi::ColorPaletteIndex>> {
  cell_get_optional(cell, ffi::CellData::COLOR_PALETTE)
}

pub(super) fn row_is_wrapped(row: ffi::Row) -> VtResult<bool> {
  row_get(row, ffi::RowData::WRAP)
}

/// 一行的语义提示种类（OSC 133）：无 / 提示符主行 / 提示符续行。注意与
/// 回调事件用的 `SemanticPromptKind`（A/B/C/D）是两个枚举，只是值 1 碰巧
/// 都叫「提示符」。
pub(super) fn row_semantic_prompt(row: ffi::Row) -> VtResult<ffi::RowSemanticPrompt::Type> {
  row_get(row, ffi::RowData::SEMANTIC_PROMPT)
}

fn row_get<T>(row: ffi::Row, tag: ffi::RowData::Type) -> VtResult<T> {
  let mut value = MaybeUninit::<T>::zeroed();
  let result = unsafe { ffi::ghostty_row_get(row, tag, value.as_mut_ptr().cast()) };
  check(result)?;
  Ok(unsafe { value.assume_init() }) // SAFETY: 成功后已写入
}

fn cell_get<T>(cell: ffi::Cell, tag: ffi::CellData::Type) -> VtResult<T> {
  let mut value = MaybeUninit::<T>::zeroed();
  let result = unsafe { ffi::ghostty_cell_get(cell, tag, value.as_mut_ptr().cast()) };
  check(result)?;
  Ok(unsafe { value.assume_init() }) // SAFETY: 成功后已写入
}

fn cell_get_optional<T>(cell: ffi::Cell, tag: ffi::CellData::Type) -> VtResult<Option<T>> {
  let mut value = MaybeUninit::<T>::zeroed();
  let result = unsafe { ffi::ghostty_cell_get(cell, tag, value.as_mut_ptr().cast()) };
  match result {
    ffi::Result::SUCCESS => Ok(Some(unsafe { value.assume_init() })), // SAFETY: 成功后已写入
    ffi::Result::NO_VALUE => Ok(None),
    code => Err(vt_error(code, 0)),
  }
}

// ---------- 回调 ----------

/// # Safety
///
/// `ud` 必须是 Terminal 安装的 userdata（指向泄漏的 Shared）。
unsafe fn shared_from_userdata<'a>(ud: *mut c_void) -> &'a mut Shared {
  unsafe { &mut *ud.cast::<Shared>() }
}

/// 回调期间借终端读标题/pwd 一类的字符串（tagged get TITLE/PWD）。
///
/// # Safety
///
/// `t` 必须是触发回调的合法终端；仅回调期间有效。
unsafe fn string_from_terminal(t: ffi::Terminal, tag: Data::Type) -> String {
  let mut value = MaybeUninit::<ffi::String>::zeroed();
  let result = unsafe { ffi::ghostty_terminal_get(t, tag, value.as_mut_ptr().cast()) };
  if result != ffi::Result::SUCCESS {
    return String::new();
  }
  // SAFETY: 字符串在回调期间有效
  let bytes = unsafe { value.assume_init().to_bytes() };
  String::from_utf8_lossy(bytes).into_owned()
}

unsafe extern "C" fn cb_write_pty(_t: ffi::Terminal, ud: *mut c_void, data: *const u8, len: usize) {
  let shared = unsafe { shared_from_userdata(ud) };
  let data = if data.is_null() || len == 0 {
    Vec::new()
  } else {
    // SAFETY: (data, len) 是核心借出的字节切片
    unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
  };
  // 核心自答的查询应答原样透传（ADR-060 步骤 1c）：不拦截、不重拼，也
  // 不替核心补答它选择不应答的查询（无载荷的 kitty 探针由核心自行处置）
  shared.events.push(VtEvent::PtyWrite(data));
}

unsafe extern "C" fn cb_bell(_t: ffi::Terminal, ud: *mut c_void) {
  let shared = unsafe { shared_from_userdata(ud) };
  shared.events.push(VtEvent::Bell);
}

unsafe extern "C" fn cb_title_changed(t: ffi::Terminal, ud: *mut c_void) {
  let shared = unsafe { shared_from_userdata(ud) };
  let title = unsafe { string_from_terminal(t, Data::TITLE) };
  shared.events.push(VtEvent::TitleChanged(title));
}

/// ENQ 应答：本仓不配置应答内容，固定无值（null ptr = 核心不应答 ENQ）。
unsafe extern "C" fn cb_enquiry(_t: ffi::Terminal, _ud: *mut c_void) -> ffi::String {
  ffi::String {
    ptr: std::ptr::null(),
    len: 0,
  }
}

/// XTVERSION 应答：固定无值，让核心报自带的版本串。
unsafe extern "C" fn cb_xtversion(_t: ffi::Terminal, _ud: *mut c_void) -> ffi::String {
  ffi::String {
    ptr: std::ptr::null(),
    len: 0,
  }
}

unsafe extern "C" fn cb_size(_t: ffi::Terminal, ud: *mut c_void, out: *mut ffi::SizeReportSize) -> bool {
  let shared = unsafe { shared_from_userdata(ud) };
  match shared.size {
    // SAFETY: out 由核心提供，回调期间有效
    Some(size) => {
      unsafe { *out = size };
      true
    }
    None => false,
  }
}

/// 颜色方案应答（CSI ? 996 n，CORE-25）：按宿主设置的主题明暗回答。
unsafe extern "C" fn cb_color_scheme(_t: ffi::Terminal, ud: *mut c_void, out: *mut ffi::ColorScheme::Type) -> bool {
  let shared = unsafe { shared_from_userdata(ud) };
  let scheme = if shared.color_scheme_dark {
    ffi::ColorScheme::DARK
  } else {
    ffi::ColorScheme::LIGHT
  };
  // SAFETY: out 由核心提供，回调期间有效
  unsafe { *out = scheme };
  true
}

unsafe extern "C" fn cb_device_attributes(_t: ffi::Terminal, ud: *mut c_void, out: *mut ffi::DeviceAttributes) -> bool {
  let shared = unsafe { shared_from_userdata(ud) };
  match shared.device_attributes {
    // SAFETY: out 由核心提供，回调期间有效
    Some(attrs) => {
      unsafe { *out = attrs };
      true
    }
    None => false,
  }
}

unsafe extern "C" fn cb_clipboard_write(_t: ffi::Terminal, ud: *mut c_void, write: *const ffi::ClipboardWrite) {
  let shared = unsafe { shared_from_userdata(ud) };
  // SAFETY: 核心保证回调期间 write 有效
  let raw = unsafe { &*write };
  let contents: &[ffi::ClipboardContent] = if raw.contents.is_null() {
    &[]
  } else {
    // SAFETY: (contents, contents_len) 是核心借出的切片
    unsafe { std::slice::from_raw_parts(raw.contents, raw.contents_len) }
  };
  let contents = contents
    .iter()
    .map(|content| ClipboardContent {
      // SAFETY: 借用字符串仅回调期间有效，立即拷出
      mime: String::from_utf8_lossy(unsafe { content.mime.to_bytes() }).into_owned(),
      data: unsafe { content.data.to_bytes() }.to_vec(),
    })
    .collect();
  shared.events.push(VtEvent::ClipboardWrite(contents));
  // 必须在回调返回前应答（协议要求）；固定策略：接受、不记忆授权
  let reply = ffi::ClipboardWriteReply {
    size: std::mem::size_of::<ffi::ClipboardWriteReply>(),
    result: ffi::ClipboardWriteResult::SUCCESS,
    remember: false,
  };
  if let Some(reply_fn) = raw.reply {
    // SAFETY: reply_fn 与 write 配对，由核心提供
    unsafe { reply_fn(write, &raw const reply) };
  }
}

unsafe extern "C" fn cb_render_hold(t: ffi::Terminal, ud: *mut c_void, held: bool) {
  let shared = unsafe { shared_from_userdata(ud) };
  // BSU 在回调现场抓帧（CORE-29）：此刻 BSU 之后的输出还没进核心，定格
  // 的渲染态正是「稳定画面」。句柄由 GhosttyCore 构造后写入。
  if held {
    let render = shared.render.get();
    if !render.is_null() {
      // SAFETY: render 指向 GhosttyCore 持有的合法渲染态；回调期间
      // vt_write 持有终端的独占借用，不会与安全侧的 render 借用重叠。
      unsafe { ffi::ghostty_render_state_update(render, t) };
    }
  }
  shared.events.push(VtEvent::RenderHold(held));
}

unsafe extern "C" fn cb_pwd_changed(t: ffi::Terminal, ud: *mut c_void) {
  let shared = unsafe { shared_from_userdata(ud) };
  let pwd = unsafe { string_from_terminal(t, Data::PWD) };
  shared.events.push(VtEvent::PwdChanged(pwd));
}

unsafe extern "C" fn cb_desktop_notification(
  _t: ffi::Terminal,
  ud: *mut c_void,
  notification: *const ffi::TerminalDesktopNotification,
) {
  let shared = unsafe { shared_from_userdata(ud) };
  // SAFETY: 核心保证回调期间载荷有效；字符串立即拷出
  let raw = unsafe { &*notification };
  let title = unsafe { raw.title.to_bytes() };
  let body = unsafe { raw.body.to_bytes() };
  shared.events.push(VtEvent::DesktopNotification {
    title: String::from_utf8_lossy(title).into_owned(),
    body: String::from_utf8_lossy(body).into_owned(),
  });
}

unsafe extern "C" fn cb_progress_report(
  _t: ffi::Terminal,
  ud: *mut c_void,
  report: *const ffi::TerminalProgressReport,
) {
  let shared = unsafe { shared_from_userdata(ud) };
  // SAFETY: 核心保证回调期间载荷有效
  let raw = unsafe { &*report };
  let state = match raw.state {
    ffi::TerminalProgressState::REMOVE => ProgressState::Remove,
    ffi::TerminalProgressState::SET => ProgressState::Set,
    ffi::TerminalProgressState::ERROR => ProgressState::Error,
    ffi::TerminalProgressState::INDETERMINATE => ProgressState::Indeterminate,
    _ => ProgressState::Pause,
  };
  let percent = u8::try_from(raw.progress).ok();
  shared.events.push(VtEvent::ProgressReport { state, percent });
}

unsafe extern "C" fn cb_semantic_prompt(t: ffi::Terminal, ud: *mut c_void, event: *const ffi::TerminalSemanticPrompt) {
  let shared = unsafe { shared_from_userdata(ud) };
  // SAFETY: 核心保证回调期间载荷有效；字符串立即拷出
  let raw = unsafe { &*event };
  let kind = match raw.kind {
    ffi::SemanticPromptKind::GHOSTTY_SEMANTIC_PROMPT_INPUT_START => SemanticKind::InputStart,
    ffi::SemanticPromptKind::GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START => SemanticKind::OutputStart,
    ffi::SemanticPromptKind::GHOSTTY_SEMANTIC_PROMPT_COMMAND_END => SemanticKind::CommandEnd,
    _ => SemanticKind::PromptStart,
  };
  let command = unsafe { raw.command.to_bytes() };
  let exit_code = raw.has_exit_code.then_some(raw.exit_code);
  // 行号在回调现场读（事件发生时的光标与历史长度）：滚动历史 + 光标行
  let mut scrollback: usize = 0;
  let mut cursor_y: u16 = 0;
  // SAFETY: 出参在调用期内有效；t 是触发回调的合法终端。
  unsafe {
    let r1 = ffi::ghostty_terminal_get(t, Data::SCROLLBACK_ROWS, std::ptr::from_mut(&mut scrollback).cast());
    let r2 = ffi::ghostty_terminal_get(t, Data::CURSOR_Y, std::ptr::from_mut(&mut cursor_y).cast());
    if r1 != ffi::Result::SUCCESS || r2 != ffi::Result::SUCCESS {
      scrollback = 0;
      cursor_y = 0;
    }
  }
  let row = scrollback + usize::from(cursor_y);
  shared.events.push(VtEvent::SemanticPrompt(SemanticPromptEvent {
    kind,
    row,
    command: String::from_utf8_lossy(command).into_owned(),
    exit_code,
  }));
}

unsafe extern "C" fn cb_reset(_t: ffi::Terminal, ud: *mut c_void) {
  let shared = unsafe { shared_from_userdata(ud) };
  shared.events.push(VtEvent::Reset);
}

// ---------- 进程级系统钩子：PNG 解码 ----------

/// 安装 PNG 解码钩子（进程级，只装一次）。libghostty-vt 不带 PNG 解码器，
/// `DECODE_PNG` 不装则 kitty 图像协议的 PNG 传输恒被拒（ADR-065 修订 2）。
/// `ghostty_sys_set` 自身不保证线程安全：`Once` 让并发首建在这里排队，
/// 装完才轮到各线程的 `Terminal::new`。
pub(super) fn install_png_decoder() {
  static PNG_DECODER: Once = Once::new();
  PNG_DECODER.call_once(|| {
    // value 是回调函数地址本身（sys.h 示例的 `&ghostty_sys_log_stderr` 在 C 里
    // 即函数指针），不是指向函数指针变量的指针——传错会被当成代码地址调用
    let callback: ffi::SysDecodePngFn = Some(cb_decode_png);
    let value = callback.map_or(std::ptr::null(), |decode| decode as *const c_void);
    // 构建期裁掉 kitty graphics 的核心不认该选项（UNSUPPORTED）：没有 PNG 可解
    let _ = unsafe { ffi::ghostty_sys_set(ffi::SysOption::DECODE_PNG, value) };
  });
}

// ---------- 进程级系统钩子：核心日志 ----------

/// 安装核心日志回调（进程级，只装一次）。不装时 libghostty-vt 的 error/warn
/// 被静默丢弃，原生 abort 前就没有任何上下文（ADR-068）。
pub(super) fn install_log_callback() {
  static LOG_CALLBACK: Once = Once::new();
  LOG_CALLBACK.call_once(|| {
    // 与 PNG 钩子相同：value 是回调函数地址本身，不是指向函数指针的指针。
    let callback: ffi::SysLogFn = Some(cb_log);
    let value = callback.map_or(std::ptr::null(), |log| log as *const c_void);
    let _ = unsafe { ffi::ghostty_sys_set(ffi::SysOption::LOG, value) };
  });
}

/// 核心日志回调：可能来自任意线程，C 指针只在调用期间有效，必须立即拷出。
unsafe extern "C" fn cb_log(
  _userdata: *mut c_void,
  level: ffi::SysLogLevel::Type,
  scope: *const u8,
  scope_len: usize,
  message: *const u8,
  message_len: usize,
) {
  // FFI 回调不能把 Rust panic 展开到 C 栈上；logger 自身出问题时吞掉本次日志。
  let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let scope = if scope.is_null() || scope_len == 0 {
      String::new()
    } else {
      // SAFETY: sys.h 保证 (scope, scope_len) 在回调期间有效。
      String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(scope, scope_len) }).into_owned()
    };
    let message = if message.is_null() || message_len == 0 {
      String::new()
    } else {
      // SAFETY: sys.h 保证 (message, message_len) 在回调期间有效。
      String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(message, message_len) }).into_owned()
    };
    let message = if scope.is_empty() {
      message
    } else {
      format!("{scope}: {message}")
    };
    // 保持上游级别：release 核心只发 info 及以上，debug 消息不会到这里。
    match level {
      ffi::SysLogLevel::ERROR => log::error!(target: "ghostty", "{message}"),
      ffi::SysLogLevel::WARNING => log::warn!(target: "ghostty", "{message}"),
      ffi::SysLogLevel::INFO => log::info!(target: "ghostty", "{message}"),
      ffi::SysLogLevel::DEBUG => log::debug!(target: "ghostty", "{message}"),
      _ => log::debug!(target: "ghostty", "{message}"),
    }
  }));
}

/// PNG 解码回调：按 sys.h 契约用库的分配器出像素缓冲，返回 true 后缓冲归库
/// 所有、由库用同一分配器释放。
///
/// # Safety
/// `allocator` 是库借出的分配器，仅回调期间有效，只可原样交回
/// `ghostty_alloc`/`ghostty_free`；`data`/`data_len` 是库借出的 PNG 字节；
/// `out` 由库清零后交来填写。
unsafe extern "C" fn cb_decode_png(
  _userdata: *mut c_void,
  allocator: *const ffi::Allocator,
  data: *const u8,
  data_len: usize,
  out: *mut ffi::SysImage,
) -> bool {
  if data.is_null() {
    return false;
  }
  // SAFETY: (data, data_len) 是库借出的字节切片
  let png = unsafe { std::slice::from_raw_parts(data, data_len) };
  let Some(rgba) = decode_png_rgba(png) else {
    return false;
  };
  let (width, height) = rgba.dimensions();
  let pixels = rgba.into_raw();
  // 分配器按单图内存上限拒配（返回 NULL）：按契约当失败处理
  let buffer = unsafe { ffi::ghostty_alloc(allocator, pixels.len()) };
  if buffer.is_null() {
    return false;
  }
  // SAFETY: 缓冲刚按 pixels.len() 分配；源是独立的 Rust 缓冲，两者不重叠
  unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), buffer, pixels.len()) };
  // SAFETY: out 由库提供、回调期间有效
  unsafe {
    out.write(ffi::SysImage {
      width,
      height,
      data: buffer,
      data_len: pixels.len(),
    })
  };
  true
}

/// PNG 字节 → `GhosttySysImage` 的像素布局（自上而下、无行距的 RGBA8）。
/// 16 位深、调色板与 tRNS 透明一律归一到 8 位 RGBA；解码失败是 None。
///
/// 解码发生在核心的存储限额之前，默认 `image` 限额允许单图 512 MiB：
/// 远端只要发一个畸形 PNG 就能让宿主瞬时分配大块内存。这里压到 64 MiB
/// ——核心的 10 MB 存储上限远小于它，正常图不受影响。
fn decode_png_rgba(png: &[u8]) -> Option<image::RgbaImage> {
  let mut reader = image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
  let mut limits = image::Limits::default();
  limits.max_alloc = Some(64 * 1024 * 1024);
  reader.limits(limits);
  Some(reader.decode().ok()?.into_rgba8())
}

// ---------- 输入编码器（ADR-078，CORE-01–10） ----------

/// libghostty-vt KeyEncoder + KeyEvent：按键 → 终端字节，模式从核心同步
/// （kitty 协议全 flag、modifyOtherKeys、DECCKM 都是核心原生）。
pub(super) struct KeyEncoder {
  encoder: NonNull<ffi::KeyEncoderImpl>,
  event: NonNull<ffi::KeyEventImpl>,
  /// set_utf8 只借用调用方文本到 encode 结束；编码期间持有，调用后置空。
  text_pin: std::ffi::CString,
}

impl KeyEncoder {
  pub(super) fn new() -> VtResult<Self> {
    let mut encoder: ffi::KeyEncoder = std::ptr::null_mut();
    // SAFETY: 出参指针在调用期内有效；成功返回非空句柄。
    let result = unsafe { ffi::ghostty_key_encoder_new(std::ptr::null(), std::ptr::from_mut(&mut encoder)) };
    check(result)?;
    let mut event: ffi::KeyEvent = std::ptr::null_mut();
    // SAFETY: 同上。
    let result = unsafe { ffi::ghostty_key_event_new(std::ptr::null(), std::ptr::from_mut(&mut event)) };
    if result != ffi::Result::SUCCESS {
      // SAFETY: encoder 是刚建好的合法句柄
      unsafe { ffi::ghostty_key_encoder_free(encoder) };
      return Err(vt_error(result, 0));
    }
    Ok(Self {
      // SAFETY: 同上
      encoder: unsafe { NonNull::new_unchecked(encoder) },
      // SAFETY: 同上
      event: unsafe { NonNull::new_unchecked(event) },
      text_pin: std::ffi::CString::default(),
    })
  }

  /// 从终端当前状态同步编码选项（键盘协议 flags、DECCKM、modifyOtherKeys、
  /// backspace 等），再叠宿主的 option_as_alt（库不随终端状态推断它）。
  pub(super) fn sync(&mut self, terminal: &Terminal, option_as_alt: bool) -> VtResult<()> {
    // SAFETY: 句柄都来自本仓封装，调用期内有效。
    let result = unsafe { ffi::ghostty_key_encoder_set_from_terminal(self.encoder.as_ptr(), terminal.inner.as_ptr()) };
    check(result)?;
    let mode = if option_as_alt {
      ffi::OptionAsAlt::TRUE
    } else {
      ffi::OptionAsAlt::FALSE
    };
    // SAFETY: 选项值是枚举，借用至调用返回。
    let result = unsafe {
      ffi::ghostty_key_encoder_set(
        self.encoder.as_ptr(),
        ffi::KeyEncoderOption::GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
        std::ptr::from_ref(&mode).cast(),
      )
    };
    check(result)
  }

  /// 按键事件 → 字节。`None` = 该事件不产生输出。
  pub(super) fn encode(
    &mut self,
    action: ffi::KeyAction::Type,
    key: ffi::Key::Type,
    mods: ffi::Mods,
    consumed_mods: ffi::Mods,
    text: Option<&str>,
    unshifted: u32,
  ) -> VtResult<Option<Vec<u8>>> {
    let event = self.event.as_ptr();
    let encoder = self.encoder.as_ptr();
    // SAFETY: 以下 setter 只写事件自身字段，指针在调用期内有效。
    unsafe {
      ffi::ghostty_key_event_set_action(event, action);
      ffi::ghostty_key_event_set_key(event, key);
      ffi::ghostty_key_event_set_mods(event, mods);
      ffi::ghostty_key_event_set_consumed_mods(event, consumed_mods);
      ffi::ghostty_key_event_set_composing(event, false);
      ffi::ghostty_key_event_set_unshifted_codepoint(event, unshifted);
    }
    // 文本指针必须活到 encode 调用：CString 保底 + encode 后清除。打字
    // 路径不产生内嵌 NUL；真出现时保留首段（NUL 是字符边界，前缀仍是
    // 合法 UTF-8）并记日志——静默清空会把「带文本的按键」编码成裸键
    match text {
      Some(text) => {
        self.text_pin = std::ffi::CString::new(text).unwrap_or_else(|error| {
          let nul = error.nul_position();
          log::warn!(target: "ghostty", "key text contains NUL, truncated at {nul}");
          std::ffi::CString::new(&text[..nul]).expect("NUL 前缀不再含 NUL")
        });
      }
      None => self.text_pin = std::ffi::CString::default(),
    }
    let utf8 = ffi::String {
      ptr: self.text_pin.as_ptr().cast(),
      len: self.text_pin.as_bytes().len(),
    };
    // SAFETY: utf8 指向本结构的缓冲，encode 调用期内有效。
    unsafe { ffi::ghostty_key_event_set_utf8(event, utf8) };

    let mut stack = [0u8; 128];
    let bytes = encode_with_grow(&mut stack, |buf, len, written| unsafe {
      ffi::ghostty_key_encoder_encode(encoder, event, buf, len, written)
    });
    // 文本借用到此结束：重置缓冲避免残留
    self.text_pin = std::ffi::CString::default();
    // SAFETY: 空串指针合法。
    unsafe {
      ffi::ghostty_key_event_set_utf8(
        event,
        ffi::String {
          ptr: std::ptr::null(),
          len: 0,
        },
      );
    }
    bytes
  }
}

impl Drop for KeyEncoder {
  fn drop(&mut self) {
    // SAFETY: 句柄独占
    unsafe {
      ffi::ghostty_key_event_free(self.event.as_ptr());
      ffi::ghostty_key_encoder_free(self.encoder.as_ptr());
    }
  }
}

/// libghostty-vt MouseEncoder + MouseEvent：指针手势 → 上报字节，模式与
/// 格式从核心同步（CORE-07）。
pub(super) struct MouseEncoder {
  encoder: NonNull<ffi::MouseEncoderImpl>,
  event: NonNull<ffi::MouseEventImpl>,
}

impl MouseEncoder {
  pub(super) fn new() -> VtResult<Self> {
    let mut encoder: ffi::MouseEncoder = std::ptr::null_mut();
    // SAFETY: 出参指针在调用期内有效。
    let result = unsafe { ffi::ghostty_mouse_encoder_new(std::ptr::null(), std::ptr::from_mut(&mut encoder)) };
    check(result)?;
    let mut event: ffi::MouseEvent = std::ptr::null_mut();
    // SAFETY: 同上。
    let result = unsafe { ffi::ghostty_mouse_event_new(std::ptr::null(), std::ptr::from_mut(&mut event)) };
    if result != ffi::Result::SUCCESS {
      // SAFETY: encoder 是刚建好的合法句柄
      unsafe { ffi::ghostty_mouse_encoder_free(encoder) };
      return Err(vt_error(result, 0));
    }
    let this = Self {
      // SAFETY: 成功调用返回非空句柄
      encoder: unsafe { NonNull::new_unchecked(encoder) },
      // SAFETY: 同上
      event: unsafe { NonNull::new_unchecked(event) },
    };
    // 动作移动按格去重（xterm 惯例：每格一份上报）
    let track = true;
    // SAFETY: 选项值是 bool。
    unsafe {
      ffi::ghostty_mouse_encoder_set(
        this.encoder.as_ptr(),
        ffi::MouseEncoderOption::GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL,
        std::ptr::from_ref(&track).cast(),
      )
    };
    Ok(this)
  }

  /// 从终端同步上报模式与格式；几何（屏幕/格像素）由宿主显式给出。
  pub(super) fn sync(
    &mut self,
    terminal: &Terminal,
    size: ffi::MouseEncoderSize,
    any_button_pressed: bool,
  ) -> VtResult<()> {
    // SAFETY: 各句柄/指针在调用期内有效。
    unsafe {
      ffi::ghostty_mouse_encoder_set_from_terminal(self.encoder.as_ptr(), terminal.inner.as_ptr());
      ffi::ghostty_mouse_encoder_set(
        self.encoder.as_ptr(),
        ffi::MouseEncoderOption::GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
        std::ptr::from_ref(&size).cast(),
      );
      ffi::ghostty_mouse_encoder_set(
        self.encoder.as_ptr(),
        ffi::MouseEncoderOption::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
        std::ptr::from_ref(&any_button_pressed).cast(),
      );
    }
    Ok(())
  }

  /// 指针事件 → 字节。`None` = 该事件按当前协议无需上报。
  pub(super) fn encode(
    &mut self,
    action: ffi::MouseAction::Type,
    button: Option<ffi::MouseButton::Type>,
    mods: ffi::Mods,
    x: f64,
    y: f64,
  ) -> VtResult<Option<Vec<u8>>> {
    let event = self.event.as_ptr();
    // SAFETY: 事件字段 setter 与 encode 的指针在调用期内有效。
    unsafe {
      ffi::ghostty_mouse_event_set_action(event, action);
      match button {
        Some(button) => {
          ffi::ghostty_mouse_event_set_button(event, button);
        }
        None => {
          ffi::ghostty_mouse_event_clear_button(event);
        }
      }
      ffi::ghostty_mouse_event_set_mods(event, mods);
      ffi::ghostty_mouse_event_set_position(
        event,
        ffi::MousePosition {
          x: x as f32,
          y: y as f32,
        },
      );
    }
    let mut stack = [0u8; 64];
    encode_with_grow(&mut stack, |buf, len, written| unsafe {
      ffi::ghostty_mouse_encoder_encode(self.encoder.as_ptr(), event, buf, len, written)
    })
  }
}

impl Drop for MouseEncoder {
  fn drop(&mut self) {
    // SAFETY: 句柄独占
    unsafe {
      ffi::ghostty_mouse_event_free(self.event.as_ptr());
      ffi::ghostty_mouse_encoder_free(self.encoder.as_ptr());
    }
  }
}

/// 两段式缓冲编码的共用形状（vt.rs 子代理 B3）：`call` 用给定的缓冲执行
/// 一次 C 调用并回写实际长度；缓冲不够时按 C 侧回带的容量扩容重试一次。
/// `None` = 成功但 0 字节（该事件按当前协议无需上报）；失败向上抛——
/// 调用方要能把「编码失败」与「无需上报」分开。
fn encode_with_grow(
  stack: &mut [u8],
  mut call: impl FnMut(*mut u8, usize, &mut usize) -> ffi::Result::Type,
) -> VtResult<Option<Vec<u8>>> {
  let mut written = 0usize;
  // SAFETY: 由各调用点保证缓冲与出参在调用期内有效。
  let result = call(stack.as_mut_ptr(), stack.len(), &mut written);
  match result {
    ffi::Result::SUCCESS => return Ok((written > 0).then(|| stack[..written].to_vec())),
    ffi::Result::OUT_OF_SPACE if written > 0 => {}
    code => return Err(vt_error(code, written)),
  }
  let needed = written;
  let mut grown = vec![0u8; needed];
  // SAFETY: 同上；缓冲按回带容量分配。
  let retry = call(grown.as_mut_ptr(), grown.len(), &mut written);
  check_with(retry, written)?;
  grown.truncate(written);
  Ok((written > 0).then_some(grown))
}

/// 粘贴编码（CORE-09）：ghostty_paste_encode 按 bracketed 包裹并净化控制
/// 字节。注意库会原地修改输入数据，喂拷贝。
pub(super) fn paste_encode(text: &str, bracketed: bool) -> VtResult<Vec<u8>> {
  if text.is_empty() {
    return Ok(Vec::new());
  }
  let mut stack = [0u8; 256];
  // 库会原地改写输入：每一趟都重新喂原文本的拷贝
  let mut input = Vec::new();
  let encoded = encode_with_grow(&mut stack, |buf, len, written| {
    input = text.as_bytes().to_vec();
    unsafe { ffi::ghostty_paste_encode(input.as_mut_ptr().cast(), input.len(), bracketed, buf, len, written) }
  })?;
  Ok(encoded.unwrap_or_default())
}

/// 焦点上报编码（CORE-10）：`\x1b[I` / `\x1b[O`。
pub(super) fn focus_encode(gained: bool) -> VtResult<Option<Vec<u8>>> {
  let event = if gained {
    ffi::FocusEvent::GHOSTTY_FOCUS_GAINED
  } else {
    ffi::FocusEvent::GHOSTTY_FOCUS_LOST
  };
  let mut stack = [0u8; 8];
  encode_with_grow(&mut stack, |buf, len, written| unsafe {
    ffi::ghostty_focus_encode(event, buf, len, written)
  })
}

/// 明暗上报编码（CORE-25）：模式 2031 开启时主题变化主动写回。
pub(super) fn color_scheme_report(dark: bool) -> VtResult<Vec<u8>> {
  let scheme = if dark {
    ffi::ColorScheme::DARK
  } else {
    ffi::ColorScheme::LIGHT
  };
  let mut stack = [0u8; 16];
  let encoded = encode_with_grow(&mut stack, |buf, len, written| unsafe {
    ffi::ghostty_color_scheme_report_encode(scheme, buf, len, written)
  })?;
  Ok(encoded.unwrap_or_default())
}

// ---------- 核心搜索（ADR-078，CORE-16/17） ----------

/// libghostty-vt Search 的仓内封装：字面量搜索（ASCII 字母不区分大小写），
/// feed/tick 分帧推进。本仓只用它拿「全部匹配」的列表，导航与高亮归
/// 适配层（核心的选中项不碰：`SearchScroll::NONE` 下选中也滚视口）。
pub(super) struct CoreSearch {
  inner: NonNull<ffi::SearchImpl>,
}

impl Drop for CoreSearch {
  fn drop(&mut self) {
    // SAFETY: 句柄独占，释放一次。
    unsafe { ffi::ghostty_search_free(self.inner.as_ptr()) };
  }
}

impl CoreSearch {
  pub(super) fn new(terminal: &Terminal) -> VtResult<Self> {
    let mut raw: ffi::Search = std::ptr::null_mut();
    // SAFETY: 出参指针在调用期内有效；成功返回非空句柄。
    let result =
      unsafe { ffi::ghostty_search_new(std::ptr::null(), std::ptr::from_mut(&mut raw), terminal.inner.as_ptr()) };
    check(result)?;
    let this = Self {
      // SAFETY: 同上
      inner: unsafe { NonNull::new_unchecked(raw) },
    };
    // 命中不自动滚视口：滚动决策归本仓（视口对齐到视口中部等口径）
    let none = ffi::SearchScroll::NONE;
    // SAFETY: 选项值是枚举。
    unsafe {
      ffi::ghostty_search_set(
        this.inner.as_ptr(),
        ffi::SearchOption::GHOSTTY_SEARCH_OPT_SELECT_SCROLL,
        std::ptr::from_ref(&none).cast(),
      )
    };
    Ok(this)
  }

  /// 设置搜索词（字面匹配，ASCII 字母不区分大小写）。空词清除。
  pub(super) fn set_needle(&mut self, needle: Option<&str>) {
    let mut owned = needle.map(str::as_bytes).map(Vec::from);
    let string = owned.as_mut().map(|bytes| ffi::String {
      ptr: bytes.as_mut_ptr().cast(),
      len: bytes.len(),
    });
    // SAFETY: string 借用至调用返回（set 会拷贝字节）。
    unsafe {
      ffi::ghostty_search_set(
        self.inner.as_ptr(),
        ffi::SearchOption::GHOSTTY_SEARCH_OPT_NEEDLE,
        string.map_or(std::ptr::null(), |s| std::ptr::from_ref(&s).cast()),
      );
    }
  }

  /// 读终端推进搜索（有界工作量，不持锁语义由调用方保证）。失败向上抛：
  /// 核心不可用与「没有命中」不能合流。
  pub(super) fn feed(&mut self) -> VtResult<()> {
    // SAFETY: 句柄独占。
    check(unsafe { ffi::ghostty_search_feed(self.inner.as_ptr()) })
  }

  /// 纯计算推进（不读终端），返回推进后的状态。失败向上抛：默认值
  /// COMPLETE 会把「核心已失效」伪装成「已收敛」，匹配列表随之残缺。
  pub(super) fn tick(&mut self) -> VtResult<ffi::SearchStatus::Type> {
    let mut status = ffi::SearchStatus::COMPLETE;
    // SAFETY: 出参在调用期内有效。
    check(unsafe { ffi::ghostty_search_tick(self.inner.as_ptr(), std::ptr::from_mut(&mut status)) })?;
    Ok(status)
  }

  /// 全部匹配的列表（两段式 SelectionBuffer）。读失败向上抛：调用方要
  /// 把「核心查询失败」与「没有命中」分开处理。
  pub(super) fn matches(&mut self) -> VtResult<Vec<ffi::Selection>> {
    let mut query = ffi::SelectionBuffer {
      ptr: std::ptr::null_mut(),
      cap: 0,
      len: 0,
    };
    // SAFETY: 空缓冲查询所需容量。
    let code = unsafe {
      ffi::ghostty_search_get(
        self.inner.as_ptr(),
        ffi::SearchData::MATCHES,
        std::ptr::from_mut(&mut query).cast(),
      )
    };
    // 头文件契约：空缓冲查容量，缓冲不够时回 OUT_OF_SPACE 并把所需
    // 容量写进 len——这是协议的一部分，不是失败
    if code != ffi::Result::SUCCESS && code != ffi::Result::OUT_OF_SPACE {
      return Err(vt_error(code, query.len));
    }
    if query.len == 0 {
      return Ok(Vec::new());
    }
    let mut selections = vec![ffi::Selection::default(); query.len];
    query = ffi::SelectionBuffer {
      ptr: selections.as_mut_ptr(),
      cap: selections.len(),
      len: 0,
    };
    // SAFETY: 缓冲按回带容量分配。
    check_with(
      unsafe {
        ffi::ghostty_search_get(
          self.inner.as_ptr(),
          ffi::SearchData::MATCHES,
          std::ptr::from_mut(&mut query).cast(),
        )
      },
      query.len,
    )?;
    selections.truncate(query.len);
    Ok(selections)
  }
}

// ---------- 选区手势（ADR-078，CORE-11–15） ----------

/// libghostty-vt Selection gesture：指针手势 → 核心选区。press 事件按
/// 本仓的 SelectionKind 配置行为（cell/word/line/矩形）。
pub(super) struct SelectionGesture {
  gesture: NonNull<ffi::SelectionGestureImpl>,
  press: NonNull<ffi::SelectionGestureEventImpl>,
  drag: NonNull<ffi::SelectionGestureEventImpl>,
  tick: NonNull<ffi::SelectionGestureEventImpl>,
  release: NonNull<ffi::SelectionGestureEventImpl>,
}

impl SelectionGesture {
  pub(super) fn new() -> VtResult<Self> {
    let mut gesture: ffi::SelectionGesture = std::ptr::null_mut();
    // SAFETY: 出参指针在调用期内有效。
    let result = unsafe { ffi::ghostty_selection_gesture_new(std::ptr::null(), std::ptr::from_mut(&mut gesture)) };
    if result != ffi::Result::SUCCESS {
      return Err(vt_error(result, 0));
    }
    let mut press: ffi::SelectionGestureEvent = std::ptr::null_mut();
    let mut drag: ffi::SelectionGestureEvent = std::ptr::null_mut();
    let mut tick: ffi::SelectionGestureEvent = std::ptr::null_mut();
    let mut release: ffi::SelectionGestureEvent = std::ptr::null_mut();
    // SAFETY: 四个事件句柄的出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_selection_gesture_event_new(
        std::ptr::null(),
        std::ptr::from_mut(&mut press),
        ffi::SelectionGestureEventType::PRESS,
      ) | ffi::ghostty_selection_gesture_event_new(
        std::ptr::null(),
        std::ptr::from_mut(&mut drag),
        ffi::SelectionGestureEventType::DRAG,
      ) | ffi::ghostty_selection_gesture_event_new(
        std::ptr::null(),
        std::ptr::from_mut(&mut tick),
        ffi::SelectionGestureEventType::AUTOSCROLL_TICK,
      ) | ffi::ghostty_selection_gesture_event_new(
        std::ptr::null(),
        std::ptr::from_mut(&mut release),
        ffi::SelectionGestureEventType::RELEASE,
      )
    };
    if result != ffi::Result::SUCCESS {
      // SAFETY: 按位或短路可能只建了部分句柄，null 检查后释放
      unsafe {
        for handle in [press, drag, tick, release] {
          if !handle.is_null() {
            ffi::ghostty_selection_gesture_event_free(handle);
          }
        }
        ffi::ghostty_selection_gesture_free(gesture, std::ptr::null_mut());
      }
      return Err(vt_error(result, 0));
    }
    Ok(Self {
      // SAFETY: 成功调用返回非空句柄
      gesture: unsafe { NonNull::new_unchecked(gesture) },
      // SAFETY: 同上
      press: unsafe { NonNull::new_unchecked(press) },
      // SAFETY: 同上
      drag: unsafe { NonNull::new_unchecked(drag) },
      // SAFETY: 同上
      tick: unsafe { NonNull::new_unchecked(tick) },
      // SAFETY: 同上
      release: unsafe { NonNull::new_unchecked(release) },
    })
  }

  /// 按下：ref 是指针下的格、position 是表面像素位置（nsgo 同款两者都
  /// 给），kind 决定行为档。
  pub(super) fn press(
    &mut self,
    terminal: &Terminal,
    r: ffi::GridRef,
    position: ffi::SurfacePosition,
    kind: crate::SelectionKind,
  ) -> VtResult<Option<ffi::Selection>> {
    let behaviors = ffi::SelectionGestureBehaviors {
      single_click: match kind {
        crate::SelectionKind::Word => ffi::SelectionGestureBehavior::WORD,
        crate::SelectionKind::Line => ffi::SelectionGestureBehavior::LINE,
        _ => ffi::SelectionGestureBehavior::CELL,
      },
      double_click: ffi::SelectionGestureBehavior::WORD,
      triple_click: ffi::SelectionGestureBehavior::LINE,
    };
    // SAFETY: 选项值在调用期内有效。rectangle 不是 press 的合法选项
    // （头文件：只对 DRAG / AUTOSCROLL_TICK 有效），矩形由 drag 承担。
    unsafe {
      ffi::ghostty_selection_gesture_event_set(
        self.press.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_BEHAVIORS,
        std::ptr::from_ref(&behaviors).cast(),
      );
      ffi::ghostty_selection_gesture_event_set(
        self.press.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF,
        std::ptr::from_ref(&r).cast(),
      );
      ffi::ghostty_selection_gesture_event_set(
        self.press.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION,
        std::ptr::from_ref(&position).cast(),
      );
    }
    self.apply(terminal, self.press.as_ptr())
  }

  /// 拖拽：geometry 是视口像素几何（边缘自动滚动判定用，CORE-12）。
  pub(super) fn drag(
    &mut self,
    terminal: &Terminal,
    r: ffi::GridRef,
    position: ffi::SurfacePosition,
    geometry: ffi::SelectionGestureGeometry,
    rectangle: bool,
  ) -> VtResult<Option<ffi::Selection>> {
    // SAFETY: 选项值在调用期内有效。
    unsafe {
      ffi::ghostty_selection_gesture_event_set(
        self.drag.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF,
        std::ptr::from_ref(&r).cast(),
      );
      ffi::ghostty_selection_gesture_event_set(
        self.drag.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION,
        std::ptr::from_ref(&position).cast(),
      );
      ffi::ghostty_selection_gesture_event_set(
        self.drag.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY,
        std::ptr::from_ref(&geometry).cast(),
      );
      ffi::ghostty_selection_gesture_event_set(
        self.drag.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_RECTANGLE,
        std::ptr::from_ref(&rectangle).cast(),
      );
    }
    self.apply(terminal, self.drag.as_ptr())
  }

  /// 松开。release 不产出选区（库语义：只更新手势状态）。
  pub(super) fn release(&mut self, terminal: &Terminal, r: Option<ffi::GridRef>) -> VtResult<()> {
    let mut held = r;
    // SAFETY: 选项值在调用期内有效。
    unsafe {
      ffi::ghostty_selection_gesture_event_set(
        self.release.as_ptr(),
        ffi::SelectionGestureEventOption::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF,
        held
          .as_mut()
          .map_or(std::ptr::null(), |held| std::ptr::from_ref(held).cast()),
      );
      ffi::ghostty_selection_gesture_event(
        self.gesture.as_ptr(),
        terminal.inner.as_ptr(),
        self.release.as_ptr(),
        std::ptr::null_mut(),
      );
    }
    Ok(())
  }

  /// 手势事件句柄透出（边缘自动滚动 tick 的原生入口走这条句柄）。
  pub(super) fn tick_event(&self) -> *mut ffi::SelectionGestureEventImpl {
    self.tick.as_ptr()
  }

  /// 手势句柄透出（状态读取的 get 调用用）。
  pub(super) fn handle(&self) -> ffi::SelectionGesture {
    self.gesture.as_ptr()
  }

  pub(super) fn reset(&mut self, terminal: &Terminal) {
    // SAFETY: 句柄配对。
    unsafe { ffi::ghostty_selection_gesture_reset(self.gesture.as_ptr(), terminal.inner.as_ptr()) };
  }

  fn apply(
    &mut self,
    terminal: &Terminal,
    event: *mut ffi::SelectionGestureEventImpl,
  ) -> VtResult<Option<ffi::Selection>> {
    let mut selection = ffi::Selection::default();
    // SAFETY: 手势/终端/事件句柄与出参在调用期内有效。
    let result = unsafe {
      ffi::ghostty_selection_gesture_event(
        self.gesture.as_ptr(),
        terminal.inner.as_ptr(),
        event,
        std::ptr::from_mut(&mut selection),
      )
    };
    if result == ffi::Result::SUCCESS {
      Ok(Some(selection))
    } else if result == ffi::Result::NO_VALUE {
      Ok(None)
    } else {
      Err(vt_error(result, 0))
    }
  }
}

impl Drop for SelectionGesture {
  fn drop(&mut self) {
    // SAFETY: 手势字段声明在 terminal 之后，Drop 时核心句柄已释放——
    // 按库契约传 NULL（终端先释放后跟踪引用已随页存储回收）。
    unsafe {
      ffi::ghostty_selection_gesture_free(self.gesture.as_ptr(), std::ptr::null_mut());
      ffi::ghostty_selection_gesture_event_free(self.press.as_ptr());
      ffi::ghostty_selection_gesture_event_free(self.drag.as_ptr());
      ffi::ghostty_selection_gesture_event_free(self.tick.as_ptr());
      ffi::ghostty_selection_gesture_event_free(self.release.as_ptr());
    }
  }
}

// ---------- 中性小类型 ----------

/// 终端模式（值 + DEC/ANSI 类别位）。u16 的第 15 位标 ANSI，与上游一致。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Mode(pub ffi::Mode);

impl Mode {
  const ANSI_BIT: ffi::Mode = 1 << 15;

  pub(super) const fn new(v: ffi::Mode, ansi: bool) -> Self {
    Self((v & 0x7fff) | if ansi { Self::ANSI_BIT } else { 0 })
  }

  pub(super) const DECCKM: Self = Self::new(1, false);
  pub(super) const ALT_SCREEN_LEGACY: Self = Self::new(47, false);
  pub(super) const NORMAL_MOUSE: Self = Self::new(1000, false);
  pub(super) const BUTTON_MOUSE: Self = Self::new(1002, false);
  pub(super) const ANY_MOUSE: Self = Self::new(1003, false);
  pub(super) const FOCUS_EVENT: Self = Self::new(1004, false);
  pub(super) const ALT_SCROLL: Self = Self::new(1007, false);
  pub(super) const ALT_SCREEN: Self = Self::new(1047, false);
  pub(super) const ALT_SCREEN_SAVE: Self = Self::new(1049, false);
  pub(super) const BRACKETED_PASTE: Self = Self::new(2004, false);
  pub(super) const SYNC_OUTPUT: Self = Self::new(2026, false);
  pub(super) const GRAPHEME_CLUSTER: Self = Self::new(2027, false);
  /// 明暗上报（CORE-25 的 2031）。
  pub(super) const REPORT_COLOR_SCHEME: Self = Self::new(2031, false);
}

/// 滚动视口指令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScrollViewport {
  Bottom,
  /// 相对滚动（上移为负）。
  Delta(isize),
  /// 滚到滚动区顶部往下第 n 行。
  Row(usize),
}

impl From<ScrollViewport> for ffi::TerminalScrollViewport {
  fn from(value: ScrollViewport) -> Self {
    match value {
      ScrollViewport::Bottom => Self {
        tag: ffi::TerminalScrollViewportTag::BOTTOM,
        value: ffi::TerminalScrollViewportValue::default(),
      },
      ScrollViewport::Delta(delta) => Self {
        tag: ffi::TerminalScrollViewportTag::DELTA,
        value: ffi::TerminalScrollViewportValue { delta },
      },
      ScrollViewport::Row(row) => Self {
        tag: ffi::TerminalScrollViewportTag::ROW,
        value: ffi::TerminalScrollViewportValue { row },
      },
    }
  }
}

/// 视口坐标点（x 列、y 视口行）。
pub(super) fn point_viewport(x: u16, y: u32) -> ffi::Point {
  point(ffi::PointTag::VIEWPORT, x, y)
}

/// 历史区坐标点（y 以滚动区顶部为原点）。
pub(super) fn point_history(x: u16, y: u32) -> ffi::Point {
  point(ffi::PointTag::HISTORY, x, y)
}

/// 活动区坐标点（与回看偏移无关）。
pub(super) fn point_active(x: u16, y: u32) -> ffi::Point {
  point(ffi::PointTag::ACTIVE, x, y)
}

fn point(tag: ffi::PointTag::Type, x: u16, y: u32) -> ffi::Point {
  ffi::Point {
    tag,
    value: ffi::PointValue {
      coordinate: ffi::PointCoordinate { x, y },
    },
  }
}

/// 样式色的安全读取结果（tagged union → 中性枚举）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StyleColorRepr {
  None,
  Palette(u8),
  Rgb(ffi::ColorRgb),
}

/// 读样式色 tagged union。未知 tag 按 None 处理：绑定与库同源
/// （同一 sha256 pin），tag 集合封闭，实际不可达；上游此路会报
/// InvalidValue 使整格按空白处理，这里简化为未设置色。
pub(super) fn read_style_color(color: ffi::StyleColor) -> StyleColorRepr {
  // 1.0 起 tag 是裸 u8（不再是枚举字段）；StyleColorTag 常量的 Type 是
  // c_int（ModuleConsts 按规范类型生成，再生成版本间稳定），升位对齐比较
  match i32::from(color.tag) {
    ffi::StyleColorTag::NONE => StyleColorRepr::None,
    // SAFETY: tag 为 PALETTE 时 union 活动字段是 palette
    ffi::StyleColorTag::PALETTE => StyleColorRepr::Palette(unsafe { color.value.palette }),
    // SAFETY: tag 为 RGB 时 union 活动字段是 rgb
    ffi::StyleColorTag::RGB => StyleColorRepr::Rgb(unsafe { color.value.rgb }),
    _ => StyleColorRepr::None,
  }
}

/// `GhosttyStyle.flags` 的属性位（style.h：bit0-7 逐位属性、bit8-10 是
/// GhosttySgrUnderline 值，位布局自 1.0 起冻结）。C 侧宏是 cast 表达式，
/// bindgen 不生成，这里按头文件位序展开。
pub(super) mod style_flag {
  use super::ffi;

  pub const BOLD: ffi::StyleFlags = 1 << 0;
  pub const ITALIC: ffi::StyleFlags = 1 << 1;
  pub const FAINT: ffi::StyleFlags = 1 << 2;
  pub const INVERSE: ffi::StyleFlags = 1 << 4;
  pub const INVISIBLE: ffi::StyleFlags = 1 << 5;
  pub const STRIKETHROUGH: ffi::StyleFlags = 1 << 6;

  /// 下划线值占 bit8-10（3 位，见 flags 文档表）。
  pub fn underline(flags: ffi::StyleFlags) -> ffi::SgrUnderline::Type {
    const SHIFT: ffi::StyleFlags = ffi::STYLE_UNDERLINE_SHIFT as ffi::StyleFlags;
    const MASK: ffi::StyleFlags = 0x7 << SHIFT;
    ((flags & MASK) >> SHIFT).into()
  }
}

/// ghostty 自带的 DA 应答（上游 Terminal::from_raw 的默认值）：VT220 级
/// + ANSI 色的 DA1、VT220/固件 10 的 DA2、unit id 0 的 DA3。
fn ghostty_default_device_attributes() -> ffi::DeviceAttributes {
  let mut features = [0u16; 64];
  features[0] = ffi::DA_FEATURE_ANSI_COLOR;
  ffi::DeviceAttributes {
    primary: ffi::DeviceAttributesPrimary {
      conformance_level: ffi::DA_CONFORMANCE_LEVEL_2,
      features,
      num_features: 1,
    },
    secondary: ffi::DeviceAttributesSecondary {
      device_type: ffi::DA_DEVICE_TYPE_VT220,
      firmware_version: 10,
      rom_cartridge: 0,
    },
    tertiary: ffi::DeviceAttributesTertiary { unit_id: 0 },
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn style_color_union_reads_by_tag() {
    let none = ffi::StyleColor {
      tag: ffi::StyleColorTag::NONE as u8,
      value: ffi::StyleColorValue { palette: 200 },
    };
    assert_eq!(read_style_color(none), StyleColorRepr::None);
    let palette = ffi::StyleColor {
      tag: ffi::StyleColorTag::PALETTE as u8,
      value: ffi::StyleColorValue { palette: 200 },
    };
    assert_eq!(read_style_color(palette), StyleColorRepr::Palette(200));
    let rgb = ffi::StyleColor {
      tag: ffi::StyleColorTag::RGB as u8,
      value: ffi::StyleColorValue {
        rgb: ffi::ColorRgb { r: 1, g: 2, b: 3 },
      },
    };
    assert_eq!(
      read_style_color(rgb),
      StyleColorRepr::Rgb(ffi::ColorRgb { r: 1, g: 2, b: 3 })
    );
  }

  #[test]
  fn point_builders_pick_the_right_tag() {
    assert_eq!(point_viewport(3, 7).tag, ffi::PointTag::VIEWPORT);
    assert_eq!(point_history(0, 9).tag, ffi::PointTag::HISTORY);
    assert_eq!(point_active(5, 2).tag, ffi::PointTag::ACTIVE);
    let point = point_viewport(11, 4);
    // SAFETY: tag 之外的字段读取属于测试断言的一部分
    let coord = unsafe { point.value.coordinate };
    assert_eq!((coord.x, coord.y), (11, 4));
  }

  #[test]
  fn scroll_viewport_maps_to_tagged_union() {
    let raw: ffi::TerminalScrollViewport = ScrollViewport::Bottom.into();
    assert_eq!(raw.tag, ffi::TerminalScrollViewportTag::BOTTOM);
    let raw: ffi::TerminalScrollViewport = ScrollViewport::Delta(-3).into();
    assert_eq!(raw.tag, ffi::TerminalScrollViewportTag::DELTA);
    // SAFETY: tag 决定活动字段
    assert_eq!(unsafe { raw.value.delta }, -3);
    let raw: ffi::TerminalScrollViewport = ScrollViewport::Row(42).into();
    assert_eq!(raw.tag, ffi::TerminalScrollViewportTag::ROW);
    // SAFETY: 同上
    assert_eq!(unsafe { raw.value.row }, 42);
  }

  /// 核心日志回调只做转发：级别保持、scope 进消息、指针内容立即拷出。
  /// 用进程级 capture logger 验证，不依赖上游是否真的产生某条日志。
  #[test]
  fn log_callback_preserves_level_and_scope() {
    #[derive(Clone)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl log::Log for Capture {
      fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
      }

      fn log(&self, record: &log::Record<'_>) {
        self
          .0
          .lock()
          .expect("capture lock")
          .push(format!("{} {}: {}", record.level(), record.target(), record.args()));
      }

      fn flush(&self) {}
    }

    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    // set_boxed_logger 全进程只能成功一次；logger 已被同进程其他捕获测试（或
    // 诊断初始化）先行设置时沿用现有管道，不因重复设置 panic——没抢到时
    // 下方断言会以空捕获失败，失败点仍留在测试自己的断言上。
    let _ = log::set_boxed_logger(Box::new(Capture(lines.clone())));
    log::set_max_level(log::LevelFilter::Trace);

    let scope = b"term";
    let message = b"boom";
    // SAFETY: 两个切片都在调用期间有效，回调只读并立即拷出。
    unsafe {
      cb_log(
        std::ptr::null_mut(),
        ffi::SysLogLevel::WARNING,
        scope.as_ptr(),
        scope.len(),
        message.as_ptr(),
        message.len(),
      );
    }

    let lines = lines.lock().expect("capture lock");
    assert!(
      lines
        .iter()
        .any(|line| line.contains("WARN") && line.contains("ghostty") && line.contains("term: boom")),
      "{lines:?}"
    );
  }

  #[test]
  fn mode_consts_are_dec_encoded() {
    // 所用模式全是 DEC（无 ANSI 位），数值与 DECSET 编号一致
    assert_eq!(Mode::DECCKM.0, 1);
    assert_eq!(Mode::ALT_SCREEN_SAVE.0, 1049);
    assert_eq!(Mode::BRACKETED_PASTE.0, 2004);
    assert_eq!(Mode::SYNC_OUTPUT.0, 2026);
    assert_eq!(Mode::GRAPHEME_CLUSTER.0, 2027);
  }

  #[test]
  fn ghostty_default_da_matches_upstream() {
    let da = ghostty_default_device_attributes();
    assert_eq!(da.primary.conformance_level, ffi::DA_CONFORMANCE_LEVEL_2);
    assert_eq!(da.primary.num_features, 1);
    assert_eq!(da.primary.features[0], ffi::DA_FEATURE_ANSI_COLOR);
    assert_eq!(da.secondary.device_type, ffi::DA_DEVICE_TYPE_VT220);
    assert_eq!(da.secondary.firmware_version, 10);
    assert_eq!(da.tertiary.unit_id, 0);
  }
}
