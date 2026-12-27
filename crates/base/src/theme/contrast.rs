//! 最小对比度调整（UX-18–24，Ghostty `minimum-contrast` 同名同义）：把
//! 前景色朝黑/白一端移动到刚好达到设定的对比度。纯函数，渲染与单测共用。
//!
//! 口径（ADR-078 / bdd-terminal-features）：
//! - 输入是**实际画出来的颜色对**——快照 run 的前景已经是模型层合成后的
//!   可见颜色（dim/faint 已折算），这里不再做任何二次合成（UX-22）；
//! - 端点取黑与白中与底色对比度更高的一端（UX-20）；
//! - 只移动到刚好达标的距离：二分逼近最小移动量（UX-20）；
//! - 已达标不移动（UX-21）。emoji 的字形由彩色字体给出、绘制不经文字色，
//!   天然不受本函数影响——绘制侧照常传色即可。

/// WCAG 2.x 对比度：两色相对亮度之比（亮者在上），范围 [1, 21]。
pub fn contrast_ratio(a: u32, b: u32) -> f32 {
  let (la, lb) = (relative_luminance(a), relative_luminance(b));
  let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
  (hi + 0.05) / (lo + 0.05)
}

/// WCAG 2.x 相对亮度（sRGB 线性化后的加权通道和）。
fn relative_luminance(rgb: u32) -> f32 {
  let channel = |shift: u32| {
    let value = ((rgb >> shift) & 0xff) as f32 / 255.;
    if value <= 0.04045 {
      value / 12.92
    } else {
      ((value + 0.055) / 1.055).powf(2.4)
    }
  };
  0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// 逐通道朝端点插值：`t = 0` 是原色，`t = 1` 是端点。
fn toward(foreground: u32, endpoint: u32, t: f32) -> u32 {
  let channel = |shift: u32| {
    let from = ((foreground >> shift) & 0xff) as f32;
    let to = ((endpoint >> shift) & 0xff) as f32;
    (from + (to - from) * t).round().clamp(0., 255.) as u32
  };
  channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// 把前景色调整到与底色的对比度不低于 `minimum`（1.0–21.0），返回调整后
/// 的前景色。`minimum <= 1.0` 视为关闭（任何颜色对的对比度都不低于 1），
/// 原样返回；已达标原样返回；端点本身都达不到设定值（高 minimum 配中灰
/// 底即可发生，见测试）时返回对比度更高的那个端点。
pub fn adjust_for_minimum_contrast(foreground: u32, background: u32, minimum: f32) -> u32 {
  if minimum <= 1.0 || contrast_ratio(foreground, background) >= minimum {
    return foreground;
  }
  // 端点取黑与白中与底色对比度更高的一端（UX-20）：纯按对比度比较，
  // 不按亮度阈值猜——两者的分界点不是同一个数
  let toward_black = contrast_ratio(0x000000, background);
  let toward_white = contrast_ratio(0xffffff, background);
  let endpoint = if toward_white > toward_black {
    0xffffff
  } else {
    0x000000
  };
  if contrast_ratio(endpoint, background) < minimum {
    return endpoint;
  }
  // 二分逼近最小移动量（UX-20）：找到最小 t 使达标，再往回一步就不够。
  // 20 轮把区间压到 2^-20，远小于一个通道量子，视觉上就是「刚好达标」
  let mut low = 0.0f32;
  let mut high = 1.0f32;
  for _ in 0..20 {
    let mid = (low + high) / 2.;
    if contrast_ratio(toward(foreground, endpoint, mid), background) >= minimum {
      high = mid;
    } else {
      low = mid;
    }
  }
  toward(foreground, endpoint, high)
}

#[cfg(test)]
mod tests {
  use super::adjust_for_minimum_contrast as adjust;
  use super::contrast_ratio;

  /// 默认关闭（UX-18）：minimum = 1.0 时任何颜色对原样返回，深蓝在黑底上
  /// 画出来仍是深蓝。
  #[test]
  fn contrast_is_off_by_default() {
    assert_eq!(adjust(0x000080, 0x000000, 1.0), 0x000080);
    // 显式比 1 还小的值同样当作关闭（范围校验回落到默认 1.0 的另一层防线）
    assert_eq!(adjust(0x000080, 0x000000, 0.0), 0x000080);
  }

  /// 达到设定对比度（UX-19）：深蓝（0x000080）在黑底上调到 4.5 后，
  /// 实际画出的颜色与黑底的对比度不小于 4.5。
  #[test]
  fn contrast_reaches_the_configured_ratio() {
    let adjusted = adjust(0x000080, 0x000000, 4.5);
    assert!(
      contrast_ratio(adjusted, 0x000000) >= 4.5,
      "调整后 {adjusted:#x} 对黑底应 ≥ 4.5"
    );
    // 已达标的不动（UX-21）：白字黑底仍是纯白
    assert_eq!(adjust(0xffffff, 0x000000, 4.5), 0xffffff);
    assert_eq!(adjust(0x808080, 0x000000, 4.5), 0x808080, "4.98:1 已达标，原样返回");
  }

  /// 只移动到刚好达标的距离（UX-20）：端点取黑与白中对比度更高的一端
  /// （黑底上取白），结果朝白移动；再往回调一档（一个通道量子）就低于
  /// 设定值——二分逼近最小移动量。
  #[test]
  fn contrast_moves_the_least_distance() {
    let adjusted = adjust(0x000080, 0x000000, 4.5);
    // 朝白移动：每条通道都不小于原值
    assert!(adjusted >= 0x000080, "黑底上应朝白端移动，结果 {adjusted:#x}");
    assert_ne!(adjusted, 0x000080);
    // 端点选择：浅底上对比度更高的端点是黑
    let on_light = adjust(0xffdab9, 0xf5f5dc, 6.0);
    assert!(on_light <= 0xffdab9, "浅底上应朝黑端移动，结果 {on_light:#x}");

    // 回调一档（逐通道向原色退一个量子）后低于 4.5：结果没有越过边界
    let back_one = toward_channel_quantum(adjusted, 0x000080);
    assert!(
      contrast_ratio(back_one, 0x000000) < 4.5,
      "退一档后的 {back_one:#x} 不应再达标"
    );
  }

  /// 把调整结果朝原色方向退一个通道量子（测试辅助：构造「比最小移动量
  /// 再少一点」的候选）。
  fn toward_channel_quantum(adjusted: u32, original: u32) -> u32 {
    let channel = |shift: u32| {
      let a = ((adjusted >> shift) & 0xff) as i32;
      let o = ((original >> shift) & 0xff) as i32;
      (if a > o {
        a - 1
      } else if a < o {
        a + 1
      } else {
        a
      })
      .clamp(0, 255) as u32
    };
    channel(16) << 16 | channel(8) << 8 | channel(0)
  }

  /// 按实际合成后的颜色计算（UX-22）：输入就是模型层合成后的可见前景
  /// （dim/faint 已折算成实色），函数不做二次合成。带透明度的 faint 文字
  /// 在快照里已是「文字合成到格子底色之后」的颜色，以它为起点调整。
  #[test]
  fn contrast_uses_the_composited_color() {
    // faint 深蓝合成到黑底后的可见色（比原色更暗），以它为起点调到 4.5
    let faint_on_black = 0x000055;
    let adjusted = adjust(faint_on_black, 0x000000, 4.5);
    assert!(contrast_ratio(adjusted, 0x000000) >= 4.5);
    // 合成色的对比度本身就低，结果必须真的动过
    assert_ne!(adjusted, faint_on_black);
  }

  /// emoji 不调整（UX-21 的另一半）：彩色 emoji 的字形颜色来自字体本身，
  /// 绘制走 `paint_emoji`、不取文字色——文字色怎么调都不影响 emoji。
  /// 这里锁住契约的函数侧：判定只依赖传入的颜色对——交错调用不同颜色
  /// 对，各自结果与首次一致（无跨调用状态）。
  #[test]
  fn contrast_judges_only_the_color_pair() {
    let text = adjust(0x3060a0, 0x101010, 4.5);
    let emoji_segment = adjust(0x008020, 0x402060, 7.0);
    assert_eq!(adjust(0x3060a0, 0x101010, 4.5), text, "同颜色对不受其他调用影响");
    assert_eq!(emoji_segment, adjust(0x008020, 0x402060, 7.0));
  }

  /// 端点也够不着时返回对比度更高的端点：中灰底对黑约 5.3:1、对白约
  /// 3.9:1，minimum = 6.0 两端都达不到——黑端胜出。这条路径此前被注释
  /// 当成「反例不存在的防御分支」，实际在合法输入域内就能进入。
  #[test]
  fn contrast_returns_the_better_endpoint_when_unreachable() {
    assert_eq!(adjust(0x000080, 0x808080, 6.0), 0x000000);
  }

  /// 底色变亮后前景色可能本来就达标（0xa0a0a0 底上深蓝已 6.1:1）：已达标
  /// 原样返回，不朝任何端点移动（UX-21 的灰色底边界）。
  #[test]
  fn contrast_leaves_already_compliant_pairs_on_lighter_grounds() {
    assert_eq!(adjust(0x000080, 0xa0a0a0, 6.0), 0x000080);
  }
}
