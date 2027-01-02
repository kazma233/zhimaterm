//! 块元素与制表线的几何表（ADR-034）：字符码点 → 格内矩形/灰度。
//!
//! nsh 的 Terminal 只按文本绘制，块元素在行高与字形框之间会留白缝；
//! 视图把这些 run 的字形隐藏后用 canvas 按几何表补画。表本身是纯数据，
//! 单测直接守护码点覆盖与关键形状。

/// 块元素与制表线的几何：格子内的矩形（x, y, w, h，均为格子尺寸的比例）
/// 或矩形组，或整格的半透明覆盖（灰度 shade，值为 alpha）。单个矩形按码点
/// 算（▁▂▃ 按 1/8 分档、线条沿格子中线），矩形组是静态表（象限组合、
/// 连接件的臂、虚线段）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BlockGeometry {
  Rect(f32, f32, f32, f32),
  Rects(&'static [(f32, f32, f32, f32)]),
  Shade(u8),
}

/// n 段虚线的矩形组：段长 = 间隔 = 1/(2n−1)，首尾贴边。vertical = 段沿
/// 格高分布、厚度沿格宽；否则段沿格宽、厚度沿格高。
pub(crate) const fn dash_rects<const N: usize>(vertical: bool, thick: f32) -> [(f32, f32, f32, f32); N] {
  let unit = 1. / (2. * N as f32 - 1.);
  let mut rects = [(0., 0., 0., 0.); N];
  let mut i = 0;
  while i < N {
    let start = (2 * i) as f32 * unit;
    rects[i] = if vertical {
      ((1. - thick) / 2., start, thick, unit)
    } else {
      (start, (1. - thick) / 2., unit, thick)
    };
    i += 1;
  }
  rects
}

/// 制表线（U+2500–U+2570、U+2574–U+257F）与块元素（U+2580–U+259F）的
/// 几何定义。制表线线宽：细线 = 竖线 1/8 格宽、横线 1/16 格高（默认字号
/// 下都 ≈1px），粗线 = 2× 细线；线沿格子中线；双线 ═║ 是中线 ±1/8 处的
/// 两条细线；圆角 ╭╮╰╯ 按直角画（quad 画不了弧，Alacritty/kitty 同约定）。
/// 对角线 ╱╲╳（U+2571–U+2573）与其余字符返回 None（走字形路径）。
pub(crate) fn block_geometry(ch: char) -> Option<BlockGeometry> {
  use BlockGeometry::{Rect, Rects, Shade};
  const E: f32 = 1. / 8.;
  const UL: (f32, f32, f32, f32) = (0., 0., 0.5, 0.5);
  const UR: (f32, f32, f32, f32) = (0.5, 0., 0.5, 0.5);
  const LL: (f32, f32, f32, f32) = (0., 0.5, 0.5, 0.5);
  const LR: (f32, f32, f32, f32) = (0.5, 0.5, 0.5, 0.5);
  // 线厚与双线偏移，注释见函数文档。臂矩形 = 连接件/半线字符的组成部分。
  const VL: f32 = 1. / 8.;
  const VH: f32 = 2. * VL;
  const HL: f32 = 1. / 16.;
  const HH: f32 = 2. * HL;
  const VX_L: f32 = (1. - VL) / 2.;
  const VX_H: f32 = (1. - VH) / 2.;
  const HY_L: f32 = (1. - HL) / 2.;
  const HY_H: f32 = (1. - HH) / 2.;
  const VL_VERT: (f32, f32, f32, f32) = (VX_L, 0., VL, 1.);
  const VL_UP: (f32, f32, f32, f32) = (VX_L, 0., VL, 0.5);
  const VL_DOWN: (f32, f32, f32, f32) = (VX_L, 0.5, VL, 0.5);
  const VH_VERT: (f32, f32, f32, f32) = (VX_H, 0., VH, 1.);
  const VH_UP: (f32, f32, f32, f32) = (VX_H, 0., VH, 0.5);
  const VH_DOWN: (f32, f32, f32, f32) = (VX_H, 0.5, VH, 0.5);
  const HL_HORZ: (f32, f32, f32, f32) = (0., HY_L, 1., HL);
  const HL_LEFT: (f32, f32, f32, f32) = (0., HY_L, 0.5, HL);
  const HL_RIGHT: (f32, f32, f32, f32) = (0.5, HY_L, 0.5, HL);
  const HH_HORZ: (f32, f32, f32, f32) = (0., HY_H, 1., HH);
  const HH_LEFT: (f32, f32, f32, f32) = (0., HY_H, 0.5, HH);
  const HH_RIGHT: (f32, f32, f32, f32) = (0.5, HY_H, 0.5, HH);
  const DV1_X: f32 = 0.375 - VL / 2.;
  const DV2_X: f32 = 0.625 - VL / 2.;
  const DH1_Y: f32 = 0.375 - HL / 2.;
  const DH2_Y: f32 = 0.625 - HL / 2.;
  const DV1_VERT: (f32, f32, f32, f32) = (DV1_X, 0., VL, 1.);
  const DV2_VERT: (f32, f32, f32, f32) = (DV2_X, 0., VL, 1.);
  const DV1_UP: (f32, f32, f32, f32) = (DV1_X, 0., VL, 0.5);
  const DV2_UP: (f32, f32, f32, f32) = (DV2_X, 0., VL, 0.5);
  const DV1_DOWN: (f32, f32, f32, f32) = (DV1_X, 0.5, VL, 0.5);
  const DV2_DOWN: (f32, f32, f32, f32) = (DV2_X, 0.5, VL, 0.5);
  const DH1_HORZ: (f32, f32, f32, f32) = (0., DH1_Y, 1., HL);
  const DH2_HORZ: (f32, f32, f32, f32) = (0., DH2_Y, 1., HL);
  const DH1_LEFT: (f32, f32, f32, f32) = (0., DH1_Y, 0.5, HL);
  const DH2_LEFT: (f32, f32, f32, f32) = (0., DH2_Y, 0.5, HL);
  const DH1_RIGHT: (f32, f32, f32, f32) = (0.5, DH1_Y, 0.5, HL);
  const DH2_RIGHT: (f32, f32, f32, f32) = (0.5, DH2_Y, 0.5, HL);
  const DASH2_H_L: [(f32, f32, f32, f32); 2] = dash_rects::<2>(false, HL);
  const DASH2_H_H: [(f32, f32, f32, f32); 2] = dash_rects::<2>(false, HH);
  const DASH2_V_L: [(f32, f32, f32, f32); 2] = dash_rects::<2>(true, VL);
  const DASH2_V_H: [(f32, f32, f32, f32); 2] = dash_rects::<2>(true, VH);
  const DASH3_H_L: [(f32, f32, f32, f32); 3] = dash_rects::<3>(false, HL);
  const DASH3_H_H: [(f32, f32, f32, f32); 3] = dash_rects::<3>(false, HH);
  const DASH3_V_L: [(f32, f32, f32, f32); 3] = dash_rects::<3>(true, VL);
  const DASH3_V_H: [(f32, f32, f32, f32); 3] = dash_rects::<3>(true, VH);
  const DASH4_H_L: [(f32, f32, f32, f32); 4] = dash_rects::<4>(false, HL);
  const DASH4_H_H: [(f32, f32, f32, f32); 4] = dash_rects::<4>(false, HH);
  const DASH4_V_L: [(f32, f32, f32, f32); 4] = dash_rects::<4>(true, VL);
  const DASH4_V_H: [(f32, f32, f32, f32); 4] = dash_rects::<4>(true, VH);
  Some(match ch {
    '\u{2500}' => Rects(&[HL_HORZ]),                                  // ─ 横细
    '\u{2501}' => Rects(&[HH_HORZ]),                                  // ━ 横粗
    '\u{2502}' => Rects(&[VL_VERT]),                                  // │ 竖细
    '\u{2503}' => Rects(&[VH_VERT]),                                  // ┃ 竖粗
    '\u{2504}' => Rects(&DASH3_H_L),                                  // ┄ 细3段虚横线
    '\u{2505}' => Rects(&DASH3_H_H),                                  // ┅ 粗3段虚横线
    '\u{2506}' => Rects(&DASH3_V_L),                                  // ┆ 细3段虚竖线
    '\u{2507}' => Rects(&DASH3_V_H),                                  // ┇ 粗3段虚竖线
    '\u{2508}' => Rects(&DASH4_H_L),                                  // ┈ 细4段虚横线
    '\u{2509}' => Rects(&DASH4_H_H),                                  // ┉ 粗4段虚横线
    '\u{250A}' => Rects(&DASH4_V_L),                                  // ┊ 细4段虚竖线
    '\u{250B}' => Rects(&DASH4_V_H),                                  // ┋ 粗4段虚竖线
    '\u{250C}' => Rects(&[VL_DOWN, HL_RIGHT]),                        // ┌ 下细+右细
    '\u{250D}' => Rects(&[VL_DOWN, HH_RIGHT]),                        // ┍ 下细+右粗
    '\u{250E}' => Rects(&[VH_DOWN, HL_RIGHT]),                        // ┎ 下粗+右细
    '\u{250F}' => Rects(&[VH_DOWN, HH_RIGHT]),                        // ┏ 下粗+右粗
    '\u{2510}' => Rects(&[VL_DOWN, HL_LEFT]),                         // ┐ 下细+左细
    '\u{2511}' => Rects(&[VL_DOWN, HH_LEFT]),                         // ┑ 下细+左粗
    '\u{2512}' => Rects(&[VH_DOWN, HL_LEFT]),                         // ┒ 下粗+左细
    '\u{2513}' => Rects(&[VH_DOWN, HH_LEFT]),                         // ┓ 下粗+左粗
    '\u{2514}' => Rects(&[VL_UP, HL_RIGHT]),                          // └ 上细+右细
    '\u{2515}' => Rects(&[VL_UP, HH_RIGHT]),                          // ┕ 上细+右粗
    '\u{2516}' => Rects(&[VH_UP, HL_RIGHT]),                          // ┖ 上粗+右细
    '\u{2517}' => Rects(&[VH_UP, HH_RIGHT]),                          // ┗ 上粗+右粗
    '\u{2518}' => Rects(&[VL_UP, HL_LEFT]),                           // ┘ 上细+左细
    '\u{2519}' => Rects(&[VL_UP, HH_LEFT]),                           // ┙ 上细+左粗
    '\u{251A}' => Rects(&[VH_UP, HL_LEFT]),                           // ┚ 上粗+左细
    '\u{251B}' => Rects(&[VH_UP, HH_LEFT]),                           // ┛ 上粗+左粗
    '\u{251C}' => Rects(&[VL_VERT, HL_RIGHT]),                        // ├ 竖细+右细
    '\u{251D}' => Rects(&[VL_VERT, HH_RIGHT]),                        // ┝ 竖细+右粗
    '\u{251E}' => Rects(&[VH_UP, HL_RIGHT, VL_DOWN]),                 // ┞ 上粗+右细+下细
    '\u{251F}' => Rects(&[VH_DOWN, HL_RIGHT, VL_UP]),                 // ┟ 下粗+右细+上细
    '\u{2520}' => Rects(&[VH_VERT, HL_RIGHT]),                        // ┠ 竖粗+右细
    '\u{2521}' => Rects(&[VL_DOWN, HH_RIGHT, VH_UP]),                 // ┡ 下细+右粗+上粗
    '\u{2522}' => Rects(&[VL_UP, HH_RIGHT, VH_DOWN]),                 // ┢ 上细+右粗+下粗
    '\u{2523}' => Rects(&[VH_VERT, HH_RIGHT]),                        // ┣ 竖粗+右粗
    '\u{2524}' => Rects(&[VL_VERT, HL_LEFT]),                         // ┤ 竖细+左细
    '\u{2525}' => Rects(&[VL_VERT, HH_LEFT]),                         // ┥ 竖细+左粗
    '\u{2526}' => Rects(&[VH_UP, HL_LEFT, VL_DOWN]),                  // ┦ 上粗+左细+下细
    '\u{2527}' => Rects(&[VH_DOWN, HL_LEFT, VL_UP]),                  // ┧ 下粗+左细+上细
    '\u{2528}' => Rects(&[VH_VERT, HL_LEFT]),                         // ┨ 竖粗+左细
    '\u{2529}' => Rects(&[VL_DOWN, HH_LEFT, VH_UP]),                  // ┩ 下细+左粗+上粗
    '\u{252A}' => Rects(&[VL_UP, HH_LEFT, VH_DOWN]),                  // ┪ 上细+左粗+下粗
    '\u{252B}' => Rects(&[VH_VERT, HH_LEFT]),                         // ┫ 竖粗+左粗
    '\u{252C}' => Rects(&[VL_DOWN, HL_HORZ]),                         // ┬ 下细+横细
    '\u{252D}' => Rects(&[HH_LEFT, HL_RIGHT, VL_DOWN]),               // ┭ 左粗+右细+下细
    '\u{252E}' => Rects(&[HH_RIGHT, HL_LEFT, VL_DOWN]),               // ┮ 右粗+左细+下细
    '\u{252F}' => Rects(&[VL_DOWN, HH_HORZ]),                         // ┯ 下细+横粗
    '\u{2530}' => Rects(&[VH_DOWN, HL_HORZ]),                         // ┰ 下粗+横细
    '\u{2531}' => Rects(&[HL_RIGHT, HH_LEFT, VH_DOWN]),               // ┱ 右细+左粗+下粗
    '\u{2532}' => Rects(&[HL_LEFT, HH_RIGHT, VH_DOWN]),               // ┲ 左细+右粗+下粗
    '\u{2533}' => Rects(&[VH_DOWN, HH_HORZ]),                         // ┳ 下粗+横粗
    '\u{2534}' => Rects(&[VL_UP, HL_HORZ]),                           // ┴ 上细+横细
    '\u{2535}' => Rects(&[HH_LEFT, HL_RIGHT, VL_UP]),                 // ┵ 左粗+右细+上细
    '\u{2536}' => Rects(&[HH_RIGHT, HL_LEFT, VL_UP]),                 // ┶ 右粗+左细+上细
    '\u{2537}' => Rects(&[VL_UP, HH_HORZ]),                           // ┷ 上细+横粗
    '\u{2538}' => Rects(&[VH_UP, HL_HORZ]),                           // ┸ 上粗+横细
    '\u{2539}' => Rects(&[HL_RIGHT, HH_LEFT, VH_UP]),                 // ┹ 右细+左粗+上粗
    '\u{253A}' => Rects(&[HL_LEFT, HH_RIGHT, VH_UP]),                 // ┺ 左细+右粗+上粗
    '\u{253B}' => Rects(&[VH_UP, HH_HORZ]),                           // ┻ 上粗+横粗
    '\u{253C}' => Rects(&[VL_VERT, HL_HORZ]),                         // ┼ 竖细+横细
    '\u{253D}' => Rects(&[HH_LEFT, HL_RIGHT, VL_VERT]),               // ┽ 左粗+右细+竖细
    '\u{253E}' => Rects(&[HH_RIGHT, HL_LEFT, VL_VERT]),               // ┾ 右粗+左细+竖细
    '\u{253F}' => Rects(&[VL_VERT, HH_HORZ]),                         // ┿ 竖细+横粗
    '\u{2540}' => Rects(&[VH_UP, VL_DOWN, HL_HORZ]),                  // ╀ 上粗+下细+横细
    '\u{2541}' => Rects(&[VH_DOWN, VL_UP, HL_HORZ]),                  // ╁ 下粗+上细+横细
    '\u{2542}' => Rects(&[VH_VERT, HL_HORZ]),                         // ╂ 竖粗+横细
    '\u{2543}' => Rects(&[HH_LEFT, VH_UP, HL_RIGHT, VL_DOWN]),        // ╃ 左粗+上粗+右细+下细
    '\u{2544}' => Rects(&[HH_RIGHT, VH_UP, HL_LEFT, VL_DOWN]),        // ╄ 右粗+上粗+左细+下细
    '\u{2545}' => Rects(&[HH_LEFT, VH_DOWN, HL_RIGHT, VL_UP]),        // ╅ 左粗+下粗+右细+上细
    '\u{2546}' => Rects(&[HH_RIGHT, VH_DOWN, HL_LEFT, VL_UP]),        // ╆ 右粗+下粗+左细+上细
    '\u{2547}' => Rects(&[VL_DOWN, VH_UP, HH_HORZ]),                  // ╇ 下细+上粗+横粗
    '\u{2548}' => Rects(&[VL_UP, VH_DOWN, HH_HORZ]),                  // ╈ 上细+下粗+横粗
    '\u{2549}' => Rects(&[HL_RIGHT, HH_LEFT, VH_VERT]),               // ╉ 右细+左粗+竖粗
    '\u{254A}' => Rects(&[HL_LEFT, HH_RIGHT, VH_VERT]),               // ╊ 左细+右粗+竖粗
    '\u{254B}' => Rects(&[VH_VERT, HH_HORZ]),                         // ╋ 竖粗+横粗
    '\u{254C}' => Rects(&DASH2_H_L),                                  // ╌ 细2段虚横线
    '\u{254D}' => Rects(&DASH2_H_H),                                  // ╍ 粗2段虚横线
    '\u{254E}' => Rects(&DASH2_V_L),                                  // ╎ 细2段虚竖线
    '\u{254F}' => Rects(&DASH2_V_H),                                  // ╏ 粗2段虚竖线
    '\u{2550}' => Rects(&[DH1_HORZ, DH2_HORZ]),                       // ═ 横双
    '\u{2551}' => Rects(&[DV1_VERT, DV2_VERT]),                       // ║ 竖双
    '\u{2552}' => Rects(&[VL_DOWN, DH1_RIGHT, DH2_RIGHT]),            // ╒ 下细+右双
    '\u{2553}' => Rects(&[DV1_DOWN, DV2_DOWN, HL_RIGHT]),             // ╓ 下双+右细
    '\u{2554}' => Rects(&[DV1_DOWN, DV2_DOWN, DH1_RIGHT, DH2_RIGHT]), // ╔ 下双+右双
    '\u{2555}' => Rects(&[VL_DOWN, DH1_LEFT, DH2_LEFT]),              // ╕ 下细+左双
    '\u{2556}' => Rects(&[DV1_DOWN, DV2_DOWN, HL_LEFT]),              // ╖ 下双+左细
    '\u{2557}' => Rects(&[DV1_DOWN, DV2_DOWN, DH1_LEFT, DH2_LEFT]),   // ╗ 下双+左双
    '\u{2558}' => Rects(&[VL_UP, DH1_RIGHT, DH2_RIGHT]),              // ╘ 上细+右双
    '\u{2559}' => Rects(&[DV1_UP, DV2_UP, HL_RIGHT]),                 // ╙ 上双+右细
    '\u{255A}' => Rects(&[DV1_UP, DV2_UP, DH1_RIGHT, DH2_RIGHT]),     // ╚ 上双+右双
    '\u{255B}' => Rects(&[VL_UP, DH1_LEFT, DH2_LEFT]),                // ╛ 上细+左双
    '\u{255C}' => Rects(&[DV1_UP, DV2_UP, HL_LEFT]),                  // ╜ 上双+左细
    '\u{255D}' => Rects(&[DV1_UP, DV2_UP, DH1_LEFT, DH2_LEFT]),       // ╝ 上双+左双
    '\u{255E}' => Rects(&[VL_VERT, DH1_RIGHT, DH2_RIGHT]),            // ╞ 竖细+右双
    '\u{255F}' => Rects(&[DV1_VERT, DV2_VERT, HL_RIGHT]),             // ╟ 竖双+右细
    '\u{2560}' => Rects(&[DV1_VERT, DV2_VERT, DH1_RIGHT, DH2_RIGHT]), // ╠ 竖双+右双
    '\u{2561}' => Rects(&[VL_VERT, DH1_LEFT, DH2_LEFT]),              // ╡ 竖细+左双
    '\u{2562}' => Rects(&[DV1_VERT, DV2_VERT, HL_LEFT]),              // ╢ 竖双+左细
    '\u{2563}' => Rects(&[DV1_VERT, DV2_VERT, DH1_LEFT, DH2_LEFT]),   // ╣ 竖双+左双
    '\u{2564}' => Rects(&[VL_DOWN, DH1_HORZ, DH2_HORZ]),              // ╤ 下细+横双
    '\u{2565}' => Rects(&[DV1_DOWN, DV2_DOWN, HL_HORZ]),              // ╥ 下双+横细
    '\u{2566}' => Rects(&[DV1_DOWN, DV2_DOWN, DH1_HORZ, DH2_HORZ]),   // ╦ 下双+横双
    '\u{2567}' => Rects(&[VL_UP, DH1_HORZ, DH2_HORZ]),                // ╧ 上细+横双
    '\u{2568}' => Rects(&[DV1_UP, DV2_UP, HL_HORZ]),                  // ╨ 上双+横细
    '\u{2569}' => Rects(&[DV1_UP, DV2_UP, DH1_HORZ, DH2_HORZ]),       // ╩ 上双+横双
    '\u{256A}' => Rects(&[VL_VERT, DH1_HORZ, DH2_HORZ]),              // ╪ 竖细+横双
    '\u{256B}' => Rects(&[DV1_VERT, DV2_VERT, HL_HORZ]),              // ╫ 竖双+横细
    '\u{256C}' => Rects(&[DV1_VERT, DV2_VERT, DH1_HORZ, DH2_HORZ]),   // ╬ 竖双+横双
    '\u{256D}' => Rects(&[VL_DOWN, HL_RIGHT]),                        // ╭ 圆角，直角绘制
    '\u{256E}' => Rects(&[VL_DOWN, HL_LEFT]),                         // ╮ 圆角，直角绘制
    '\u{256F}' => Rects(&[VL_UP, HL_LEFT]),                           // ╯ 圆角，直角绘制
    '\u{2570}' => Rects(&[VL_UP, HL_RIGHT]),                          // ╰ 圆角，直角绘制
    // 对角线 ╱╲╳（U+2571–U+2573）不在表内：轴对齐矩形画不出斜线，
    // 且它们单格内不成缝，模型也不标记为块，继续走字形路径。
    '\u{2574}' => Rects(&[HL_LEFT]),           // ╴ 左细
    '\u{2575}' => Rects(&[VL_UP]),             // ╵ 上细
    '\u{2576}' => Rects(&[HL_RIGHT]),          // ╶ 右细
    '\u{2577}' => Rects(&[VL_DOWN]),           // ╷ 下细
    '\u{2578}' => Rects(&[HH_LEFT]),           // ╸ 左粗
    '\u{2579}' => Rects(&[VH_UP]),             // ╹ 上粗
    '\u{257A}' => Rects(&[HH_RIGHT]),          // ╺ 右粗
    '\u{257B}' => Rects(&[VH_DOWN]),           // ╻ 下粗
    '\u{257C}' => Rects(&[HL_LEFT, HH_RIGHT]), // ╼ 左细+右粗
    '\u{257D}' => Rects(&[VL_UP, VH_DOWN]),    // ╽ 上细+下粗
    '\u{257E}' => Rects(&[HH_LEFT, HL_RIGHT]), // ╾ 左粗+右细
    '\u{257F}' => Rects(&[VH_UP, VL_DOWN]),    // ╿ 上粗+下细
    '\u{2580}' => Rect(0., 0., 1., 0.5),       // ▀ 上半
    // ▁▂▃▄▅▆▇：下部 n/8
    '\u{2581}'..='\u{2587}' => {
      let n = (ch as u32 - 0x2580) as f32;
      Rect(0., 1. - n * E, 1., n * E)
    }
    '\u{2588}' => Rect(0., 0., 1., 1.), // █ 整格
    // ▉▊▋▌▍▎▏：左侧 n/8（码点从 7/8 递减到 1/8）
    '\u{2589}'..='\u{258F}' => {
      let n = (0x2590 - ch as u32) as f32;
      Rect(0., 0., n * E, 1.)
    }
    '\u{2590}' => Rect(0.5, 0., 0.5, 1.),  // ▐ 右半
    '\u{2591}' => Shade(0x40),             // ░ 1/4 灰度
    '\u{2592}' => Shade(0x80),             // ▒ 1/2 灰度
    '\u{2593}' => Shade(0xC0),             // ▓ 3/4 灰度
    '\u{2594}' => Rect(0., 0., 1., E),     // ▔ 上部 1/8
    '\u{2595}' => Rect(1. - E, 0., E, 1.), // ▕ 右侧 1/8
    '\u{2596}' => Rects(&[LL]),            // ▖ 左下象限
    '\u{2597}' => Rects(&[LR]),            // ▗ 右下象限
    '\u{2598}' => Rects(&[UL]),            // ▘ 左上象限
    '\u{2599}' => Rects(&[UL, LL, LR]),    // ▙
    '\u{259A}' => Rects(&[UL, LR]),        // ▚
    '\u{259B}' => Rects(&[UL, UR, LL]),    // ▛
    '\u{259C}' => Rects(&[UL, UR, LR]),    // ▜
    '\u{259D}' => Rects(&[UR]),            // ▝ 右上象限
    '\u{259E}' => Rects(&[UR, LL]),        // ▞
    '\u{259F}' => Rects(&[UR, LL, LR]),    // ▟
    _ => return None,
  })
}

#[cfg(test)]
mod tests {
  use super::{BlockGeometry, block_geometry};

  /// 模型标记为块元素的每个字符都必须有几何；扩了模型范围而漏扩表时这里
  /// 直接红，不会出现「标记为块、绘制时命中 None 被静默跳过」的空白格。
  #[test]
  fn block_geometry_covers_every_block_element() {
    for code in 0u32..=char::MAX as u32 {
      let Ok(ch) = char::try_from(code) else {
        continue;
      };
      if zhimaterm_terminal::is_block_element(ch) {
        assert!(
          block_geometry(ch).is_some(),
          "U+{code:04X} ({ch}) 被模型标记为块元素但缺几何定义"
        );
      }
    }
    assert_eq!(block_geometry('a'), None);
    assert_eq!(block_geometry('╱'), None);
  }

  #[test]
  fn lines_shades_and_blocks_use_the_expected_geometry() {
    const VL: f32 = 1. / 8.;
    const HL: f32 = 1. / 16.;
    const VX: f32 = (1. - VL) / 2.;
    const HY: f32 = (1. - HL) / 2.;
    assert_eq!(block_geometry('│'), Some(BlockGeometry::Rects(&[(VX, 0., VL, 1.)])));
    assert_eq!(block_geometry('─'), Some(BlockGeometry::Rects(&[(0., HY, 1., HL)])));
    assert_eq!(
      block_geometry('┼'),
      Some(BlockGeometry::Rects(&[(VX, 0., VL, 1.), (0., HY, 1., HL)]))
    );
    assert_eq!(block_geometry('█'), Some(BlockGeometry::Rect(0., 0., 1., 1.)));
    assert_eq!(block_geometry('▀'), Some(BlockGeometry::Rect(0., 0., 1., 0.5)));
    assert_eq!(block_geometry('░'), Some(BlockGeometry::Shade(0x40)));
    assert_eq!(block_geometry('▓'), Some(BlockGeometry::Shade(0xC0)));
  }
}
