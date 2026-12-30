//! Where a host puts its own objects for the padding, margins, gap and
//! heights a tree asks for (L4-F10). A shadow is not among them: no backend
//! can read one back from its objects, only from the pixels it drew.

use rustnative_core::{
    ColumnStyle, Component, EdgeInsets, Event, LayoutStyle, Margin, Node, Rect, SizeMode,
};

use super::{run, window};
use crate::gaps;
use crate::host::{ConformanceHost, Driver, Unsupported};

/// The space a [`Spaced`] tree asks for. Every number is a multiple of 16,
/// so each is a whole number of a terminal's cells and of the pixels of any
/// display whose scale is in sixteenths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spacing {
    padding: EdgeInsets,
    margin: EdgeInsets,
    gap: u32,
    height: u32,
}

/// What the suite's tree asks for, each edge something of its own.
const ASKED: Spacing = Spacing {
    padding: EdgeInsets::logical(32, 48, 16, 16),
    margin: EdgeInsets::logical(16, 16, 32, 32),
    gap: 16,
    height: 32,
};

/// The width of the box, and of the node that says how large a logical
/// pixel is on the host.
const WIDTH: u32 = 256;
const RULER: (u32, u32) = (160, 32);

/// `ruler`, a node of a known size; and `box`, a padded column as high as
/// what is in it: `first`, `second` with a margin, and `third`.
struct Spaced(Spacing);

impl Component for Spaced {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(ASKED)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let Spacing { padding, margin, gap, height } = self.0;
        let block = |key: &'static str, width, height, margin| {
            let style =
                LayoutStyle::new().width(width).height(SizeMode::Fixed(height)).margin(margin);
            Node::column_with_layout(key, [], style, ColumnStyle::new())
        };
        let none = EdgeInsets::all(0);
        Node::column_with_layout(
            "root",
            [
                block("ruler", SizeMode::Fixed(RULER.0), RULER.1, none),
                Node::column_with_layout(
                    "box",
                    [
                        block("first", SizeMode::Fill, 16, none),
                        block("second", SizeMode::Fill, height, margin),
                        block("third", SizeMode::Fill, 16, none),
                    ],
                    LayoutStyle::new().width(SizeMode::Fixed(WIDTH)),
                    ColumnStyle::new().padding(padding).gap(gap),
                ),
            ],
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill),
            ColumnStyle::new().padding(none).gap(0),
        )
    }
    fn update(&mut self, _: Event) {}
}

/// Fails unless `got`, in the host's units, is `asked` logical pixels, where
/// `(units, pixels)` is what the ruler measured. It is that many exactly
/// where the host's units allow it, and within one of them otherwise.
fn assert_is(name: &str, what: &str, got: i32, asked: i32, (units, pixels): (i32, u32)) {
    let pixels = i64::from(pixels);
    let (got, asked) = (i64::from(got) * pixels, i64::from(asked) * i64::from(units));
    let off = (got - asked).abs();
    assert!(
        off == 0 || (asked % pixels != 0 && off < pixels),
        "{name}: {what} is {} of the host's units, not {}",
        got / pixels,
        asked / pixels
    );
}

/// The nodes of a [`Spaced`] tree are where [`ASKED`] says.
fn check(name: &str, driver: &dyn Driver) -> Result<(), Unsupported> {
    let ruler = driver.frame("ruler")?;
    assert!(ruler.width > 0 && ruler.height > 0, "{name}: the ruler is drawn: {ruler:?}");
    let (across, down) = ((ruler.width, RULER.0), (ruler.height, RULER.1));
    let outer = driver.frame("box")?;
    let Spacing { padding, margin, gap, height } = ASKED;
    let (padding, margin) = (Margin::from(padding), Margin::from(margin));
    let (gap, height) = (SizeMode::px(gap), SizeMode::px(height));
    let wide = SizeMode::px(WIDTH) - padding.start - padding.end;
    let second = padding.top + 16 + gap + margin.top;
    let third = second + height + margin.bottom + gap;
    for (key, x, y, width, height) in [
        ("first", padding.start, padding.top, wide, 16),
        ("second", padding.start + margin.start, second, wide - margin.start - margin.end, height),
        ("third", padding.start, third, wide, 16),
    ] {
        let Rect { x: left, y: top, width: across_it, height: down_it } = driver.frame(key)?;
        assert_is(name, &format!("the left of `{key}`"), left - outer.x, x, across);
        assert_is(name, &format!("the top of `{key}`"), top - outer.y, y, down);
        assert_is(name, &format!("the width of `{key}`"), across_it, width, across);
        assert_is(name, &format!("the height of `{key}`"), down_it, height, down);
    }
    let bottom = third + 16 + padding.bottom;
    assert_is(name, "the height of `box`", outer.height, bottom, down);
    Ok(())
}

fn with_spacing(host: &mut impl ConformanceHost, spacing: Spacing) -> Result<(), Unsupported> {
    let name = host.name();
    let mut outcome = Ok(());
    run(host, window(), move || Spaced(spacing), &mut |driver| outcome = check(name, driver));
    outcome
}

/// A host's own objects are as far from each other, and as high, as the
/// padding, margins, gap and heights of the tree say: each edge on its own,
/// in proportion to a node of a known size.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot read
/// where a node lies there and the gap is not declared.
pub fn padding_margin_gap_and_height_place_the_nodes(host: &mut impl ConformanceHost) {
    let suite = "padding_margin_gap_and_height_place_the_nodes";
    let name = host.name();
    match with_spacing(host, ASKED) {
        Ok(()) => gaps::reached(name, suite),
        Err(Unsupported) => gaps::unreachable(name, suite),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HeadlessHost;

    // A host that gets one of them wrong shows what another tree shows on
    // one that gets it right.
    #[test]
    fn one_wrong_edge_gap_or_height_is_noticed() {
        let padding = |padding| Spacing { padding, ..ASKED };
        let margin = |margin| Spacing { margin, ..ASKED };
        let more = |value: u32| value + 1;
        let EdgeInsets { top, end, bottom, start } = ASKED.padding;
        let outer = ASKED.margin;
        for (wrong, spacing) in [
            ("padding, top", padding(EdgeInsets::logical(more(top), end, bottom, start))),
            ("padding, end", padding(EdgeInsets::logical(top, more(end), bottom, start))),
            ("padding, bottom", padding(EdgeInsets::logical(top, end, more(bottom), start))),
            ("padding, start", padding(EdgeInsets::logical(top, end, bottom, more(start)))),
            ("margin, top", margin(EdgeInsets { top: more(outer.top), ..outer })),
            ("margin, end", margin(EdgeInsets { end: more(outer.end), ..outer })),
            ("margin, bottom", margin(EdgeInsets { bottom: more(outer.bottom), ..outer })),
            ("margin, start", margin(EdgeInsets { start: more(outer.start), ..outer })),
            ("gap", Spacing { gap: more(ASKED.gap), ..ASKED }),
            ("height", Spacing { height: more(ASKED.height), ..ASKED }),
        ] {
            let shown = std::panic::catch_unwind(|| with_spacing(&mut HeadlessHost, spacing));
            assert!(shown.is_err(), "{wrong}: one pixel off, and the suite passed");
        }
        assert_eq!(with_spacing(&mut HeadlessHost, ASKED), Ok(()));
    }

    #[test]
    fn a_host_whose_units_do_not_divide_the_space_may_round_it() {
        // 16 logical pixels at a scale of 1.3: 20.8.
        let ruler = (208, 160);
        for near in [20, 21] {
            assert_is("a host", "a gap", near, 16, ruler);
        }
        for (far, ruler) in [(19, ruler), (22, ruler), (17, (160, 160)), (2, (20, 160))] {
            let off = std::panic::catch_unwind(|| assert_is("a host", "a gap", far, 16, ruler));
            assert_eq!(off.is_err(), (far, ruler) != (2, (20, 160)), "{far} at {ruler:?}");
        }
    }
}
