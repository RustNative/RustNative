// A50: a bound, a gesture's slop and a line's width are never negative.
use rustnative_core::{Color, Constraints, GestureConfig, Paint};

fn main() {
    let _ = Constraints::new().with_min_width(-5).with_max_height(-1);
    let _ = GestureConfig { slop: -8, ..GestureConfig::default() };
    let _ = Paint::color(Color::rgb(0, 0, 0)).stroke_width;
}
