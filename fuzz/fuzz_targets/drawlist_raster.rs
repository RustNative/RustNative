//! The cell rasterizer on any draw list: the input is read as a sequence
//! of drawing commands (any coordinates, including NaN and infinities,
//! unbalanced scopes, huge strokes), rasterized onto a small grid that
//! records every unit drawn. Nothing may be drawn, and no text clipped,
//! outside the grid.
#![no_main]
use libfuzzer_sys::arbitrary::{Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use rustnative_core::{Color, DrawList, ImageData, Paint, Path, RectF, Transform2D, Vec2};
use rustnative_drawlist::{GridMapping, GridRect, RasterTarget, rasterize};

const BOUNDS: GridRect = GridRect::new(0, 0, 40, 12);

struct Grid;

impl RasterTarget for Grid {
    fn bounds(&self) -> GridRect {
        BOUNDS
    }

    fn fill(&mut self, x: i32, y: i32, _color: Color) {
        assert!((0..40).contains(&x) && (0..12).contains(&y), "drew ({x}, {y}) off the grid");
    }

    fn text(&mut self, _x: i32, _y: i32, _text: &str, _rows: f32, _color: Color, clip: GridRect) {
        // Text is drawn only inside `clip`, so the clip is what must stay on the grid.
        if clip.width > 0 && clip.height > 0 {
            assert!(
                clip.x >= 0
                    && clip.y >= 0
                    && clip.x + clip.width <= 40
                    && clip.y + clip.height <= 12,
                "text clipped to {clip:?}, off the grid"
            );
        }
    }
}

fn number(input: &mut Unstructured<'_>) -> Result<f32> {
    // Mostly small values the fuzzer can steer, sometimes any bit pattern.
    Ok(if input.ratio(1, 8)? {
        input.arbitrary()?
    } else {
        f32::from(input.arbitrary::<i16>()?) / 4.0
    })
}

fn rect(input: &mut Unstructured<'_>) -> Result<RectF> {
    Ok(RectF::new(number(input)?, number(input)?, number(input)?, number(input)?))
}

fn paint(input: &mut Unstructured<'_>) -> Result<Paint> {
    let [r, g, b, a] = input.arbitrary::<[u8; 4]>()?;
    Ok(Paint::color(Color::rgba(r, g, b, a)).stroke_width(number(input)?))
}

fn path(input: &mut Unstructured<'_>) -> Result<Path> {
    let mut path = Path::new();
    for _ in 0..input.int_in_range(0..=8)? {
        path = match input.int_in_range(0..=4)? {
            0 => path.move_to(number(input)?, number(input)?),
            1 => path.line_to(number(input)?, number(input)?),
            2 => path.quad_to(number(input)?, number(input)?, number(input)?, number(input)?),
            3 => path.cubic_to(
                number(input)?,
                number(input)?,
                number(input)?,
                number(input)?,
                number(input)?,
                number(input)?,
            ),
            _ => path.close(),
        };
    }
    Ok(path)
}

fn list(input: &mut Unstructured<'_>) -> Result<DrawList> {
    let mut list = DrawList::new();
    while !input.is_empty() {
        list = match input.int_in_range(0..=14)? {
            0 => list.fill_rect(rect(input)?, paint(input)?),
            1 => list.stroke_rect(rect(input)?, paint(input)?),
            2 => list.fill_rounded_rect(rect(input)?, number(input)?, paint(input)?),
            3 => list.fill_ellipse(rect(input)?, paint(input)?),
            4 => list.stroke_line(
                Vec2::new(number(input)?, number(input)?),
                Vec2::new(number(input)?, number(input)?),
                paint(input)?,
            ),
            5 => list.fill_path(path(input)?, paint(input)?),
            6 => list.stroke_path(path(input)?, paint(input)?),
            7 => {
                let text: String = input.arbitrary()?;
                list.text(
                    Vec2::new(number(input)?, number(input)?),
                    text,
                    number(input)?,
                    paint(input)?.color,
                )
            }
            8 => {
                let (width, height) = (input.int_in_range(1..=4)?, input.int_in_range(1..=4)?);
                let pixels = input.bytes((width * height * 4) as usize)?.to_vec();
                match ImageData::rgba(width, height, pixels, input.arbitrary()?) {
                    Ok(image) => list.image(image, rect(input)?),
                    Err(_) => list,
                }
            }
            9 => list.push_transform(Transform2D::from_parts(
                number(input)?,
                number(input)?,
                number(input)?,
                number(input)?,
                number(input)?,
                number(input)?,
            )),
            10 => list.push_clip(rect(input)?),
            11 => list.push_opacity(number(input)?),
            12 => list.hit_region(input.arbitrary()?, rect(input)?),
            _ => list.pop(),
        };
    }
    Ok(list)
}

fuzz_target!(|data: &[u8]| {
    let mut input = Unstructured::new(data);
    let Ok(list) = list(&mut input) else { return };
    rasterize(&list, GridRect::new(-3, -2, 46, 16), GridMapping::new(8, 16), &mut Grid);
});
