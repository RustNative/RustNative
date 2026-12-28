//! What a colour's alpha and a node's opacity do to the cells: mixed with a
//! background that is known, full (or faint) over one that is not, and
//! nothing at all at 0.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use rustnative_core::{
    Color, Component, Control, DrawList, Event, ImageData, LayoutStyle, Node, Paint, RectF,
    SizeMode, Theme, Vec2, VisualStyle,
};
use rustnative_tui::TuiHarness;
use rustnative_tui::emulator::Answers;
use rustnative_tui::grid::{Attrs, Cell};

const WHITE: Color = Color::rgb(255, 255, 255);
const BLUE: Color = Color::rgb(0, 0, 200);

/// `color` with `alpha`.
const fn sheer(color: Color, alpha: u8) -> Color {
    Color::rgba(color.red, color.green, color.blue, alpha)
}

struct Shown(fn() -> Node);

impl Component for Shown {
    type Props = fn() -> Node;
    type Message = ();
    fn new(view: fn() -> Node) -> Self {
        Self(view)
    }
    fn props(&self) -> &fn() -> Node {
        &self.0
    }
    fn set_props(&mut self, view: fn() -> Node) {
        self.0 = view;
    }
    fn view(&self) -> Node {
        (self.0)()
    }
    fn update(&mut self, _: Event) {}
}

/// `view` in a terminal that said its background is black, and in one that
/// said nothing.
fn both(view: fn() -> Node) -> [TuiHarness; 2] {
    [Answers::modern(), Answers::silent()].map(|answers| {
        TuiHarness::launch_with(
            common::window("sheer"),
            30,
            8,
            answers,
            Theme::default(),
            move || Shown(view),
        )
    })
}

fn cell(terminal: &TuiHarness, key: &str, column: i32) -> Cell {
    let cells = terminal.node(key).unwrap().cells;
    terminal.screen().get(cells.x + column, cells.y).unwrap().clone()
}

fn text(key: &str, color: Color) -> Node {
    Node::label(key, "secret").with_style(VisualStyle::new().foreground(color))
}

fn on_blue(key: &str, child: Node) -> Node {
    common::dense(key, [child]).with_style(VisualStyle::new().background(BLUE))
}

#[test]
fn transparent_text_is_not_drawn_and_leaves_its_background() {
    for terminal in both(|| on_blue("root", text("text", sheer(WHITE, 0)))) {
        assert!(!terminal.text().contains("secret"), "{}", terminal.text());
        assert_eq!(cell(&terminal, "text", 0).style.bg, Some(BLUE));
        let text = terminal.node("text").unwrap().text;
        assert_eq!(text.as_deref(), Some("secret"), "it is still what assistive technology reads");
    }
}

#[test]
fn a_transparent_drawing_leaves_what_is_there() {
    let view = || {
        let clear = sheer(WHITE, 0);
        let whole = RectF::new(0.0, 0.0, 80.0, 16.0);
        let list = DrawList::new()
            .text(Vec2::new(0.0, 0.0), "under", 16.0, WHITE)
            .text(Vec2::new(0.0, 0.0), "OVER", 16.0, clear)
            .fill_rect(whole, Paint::color(clear))
            .stroke_rect(whole, Paint::color(clear))
            .image(ImageData::rgba(1, 2, vec![0; 8], false).unwrap(), whole);
        let layout = LayoutStyle::new().height(SizeMode::Fixed(32));
        common::dense("root", [Node::canvas("canvas", list, layout)])
    };
    for terminal in both(view) {
        assert!(terminal.text().contains("under"), "{}", terminal.text());
    }
}

#[test]
fn translucent_text_is_mixed_with_a_background_that_is_known() {
    let [known, unknown] = both(|| {
        common::dense(
            "root",
            [text("bare", sheer(WHITE, 51)), on_blue("box", text("boxed", sheer(WHITE, 51)))],
        )
    });
    assert_eq!(cell(&known, "bare", 0).style.fg, Some(Color::rgb(51, 51, 51)));
    assert_eq!(cell(&unknown, "bare", 0).style.fg, Some(WHITE), "full over an unknown one");
    for terminal in [known, unknown] {
        let style = cell(&terminal, "boxed", 0).style;
        assert_eq!(style.fg, Some(Color::rgb(51, 51, 211)), "a box's background is known");
        assert_eq!((style.bg, style.attrs), (Some(BLUE), Attrs::NONE));
    }
}

#[test]
fn the_parents_opacity_is_taken_into_every_colour() {
    let [known, unknown] = both(|| {
        let plain = Node::label("plain", "plain").with_opacity(0.5);
        let colored = text("colored", WHITE).with_opacity(0.5);
        common::dense("root", [on_blue("box", common::dense("inner", [plain, colored]))])
            .with_opacity(0.8)
    });
    // The box is 0.8 of blue over black, its text 0.4 of white over that.
    let style = cell(&known, "colored", 0).style;
    assert_eq!(
        (style.fg, style.bg),
        (Some(Color::rgb(102, 102, 198)), Some(Color::rgb(0, 0, 160)))
    );
    assert_eq!(style.attrs, Attrs::NONE, "mixed, so not faint as well");
    for terminal in [&known, &unknown] {
        let style = cell(terminal, "plain", 0).style;
        assert_eq!((style.fg, style.attrs), (None, Attrs::DIM), "0.4 of the terminal's own colour");
    }
    assert_eq!(cell(&unknown, "colored", 0).style.bg, Some(BLUE), "full from one half");
}

#[test]
fn a_box_below_one_half_over_an_unknown_background_is_left_out() {
    let [known, unknown] = both(|| {
        common::dense("root", [on_blue("box", Node::label("text", "a")).with_opacity(0.4)])
    });
    assert_eq!(cell(&known, "text", 0).style.bg, Some(Color::rgb(0, 0, 80)));
    assert_eq!(cell(&unknown, "text", 0).style.bg, None);
}

#[test]
fn text_on_a_translucent_background_has_the_mixed_one_of_its_box() {
    let [terminal, _] = both(|| {
        let label = Node::label("text", "a b")
            .with_style(VisualStyle::new().foreground(WHITE).background(sheer(BLUE, 128)));
        let button = Node::button("button", "Go")
            .with_style(VisualStyle::new().background(sheer(BLUE, 128)));
        common::dense("root", [label, button])
    });
    for key in ["text", "button"] {
        assert_eq!(cell(&terminal, key, 0).style.bg, Some(Color::rgb(0, 0, 100)), "{key}");
    }
}

#[test]
fn a_half_transparent_image_draws_the_half_that_is_there() {
    let [_, terminal] = both(|| {
        let pixels = [[0, 0, 0, 0], [255, 0, 0, 255]].concat();
        let image = ImageData::rgba(1, 2, pixels, false).unwrap();
        common::dense("root", [Node::control("image", Control::Image { image })])
    });
    let half = cell(&terminal, "image", 0);
    assert_eq!((half.text.as_str(), half.style.fg), ("▄", Some(Color::rgb(255, 0, 0))));
    assert_eq!(half.style.bg, None, "nothing invented above it");
}

#[test]
fn a_control_in_a_transparent_colour_draws_nothing() {
    for terminal in both(|| {
        let clear = VisualStyle::new().foreground(sheer(WHITE, 0));
        let check = Control::Checkbox { label: "agree".into(), checked: true };
        common::dense(
            "root",
            [
                Node::control("check", check).with_style(clear.clone()),
                Node::text_input("field", "typed").with_style(clear.clone()),
                Node::button("button", "Go").with_style(clear),
            ],
        )
    }) {
        assert_eq!(terminal.text(), "");
        assert_eq!(cell(&terminal, "field", 0).style.attrs, Attrs::NONE, "no line of a field");
    }
}
