//! Logical pixels (dp) and device pixels: the unit mapping
//! (`rustnative_style::ANDROID_UNITS`).

/// Device pixels to dp, rounded up.
pub(crate) fn to_dp(pixels: i32, density: f32) -> u32 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a view's size in pixels, small and non-negative"
    )]
    let dp = (pixels.max(0) as f32 / density.max(0.1)).ceil() as u32;
    dp
}

/// dp to device pixels, rounded half away from zero.
pub(crate) fn to_px(dp: i32, density: f32) -> i32 {
    // In `f64`: an `f32` is a pixel off from 2^23 on, which an item far down
    // a list is at.
    #[allow(clippy::cast_possible_truncation, reason = "rounded, and held at the ends of `i32`")]
    let px = (f64::from(dp) * f64::from(density)).round() as i32;
    px
}

/// Where a view that stands at pixel `at` goes when the dp it stands at
/// become `to` instead of `from`, as far from the new place's pixels as it
/// was from the old one's.
pub(crate) fn moved_px(at: i32, from: i32, to: i32, density: f32) -> i32 {
    at.saturating_sub(to_px(from, density)).saturating_add(to_px(to, density))
}

#[cfg(test)]
mod tests {
    #[test]
    fn units_round_the_right_way() {
        assert_eq!(super::to_dp(105, 2.75), 39); // 38.2 rounds up
        assert_eq!(super::to_px(10, 2.75), 28); // 27.5 rounds half away from zero
        assert_eq!(super::to_px(-10, 2.75), -28);
        // 7 875 018.375, which an `f32` rounds up to a half, and so to 19.
        assert_eq!(super::to_px(3_000_007, 2.625), 7_875_018);
    }

    // Review of U20c, P3: each step rounded what the one before had rounded.
    #[test]
    fn a_view_moved_many_times_ends_where_moving_it_once_would_put_it() {
        // A pixel past 100 dp: 262.5 is 263.
        let (start, density) = (264, 2.625);
        let mut at = start;
        for dp in 100..1_100 {
            at = super::moved_px(at, dp, dp + 1, density);
        }
        assert_eq!(at, super::moved_px(start, 100, 1_100, density));
        assert_eq!(at, super::to_px(1_100, density) + 1);
        for dp in (100..1_100).rev() {
            at = super::moved_px(at, dp + 1, dp, density);
        }
        assert_eq!(at, start);
    }
}
