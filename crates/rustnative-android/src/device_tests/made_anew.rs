//! What a render changes is all it may leave another way than a window that
//! shows the last tree alone: the shared random walks, and one node that is
//! every kind of view after every other, while it, what is around it, or the
//! window turns. A view made anew was told nothing yet, and what went into it
//! lies from where its own content starts.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rustnative_conformance::walk::{Step, Walk, steps};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, Application, Axis, ColumnStyle,
    Component as _, Control, EdgeInsets, LayoutDirection, LayoutStyle, Locale, Node, Overflow,
    RowStyle, Size, SizeMode, Window,
};

use super::harness::{Harness, Instrumentation, java, on_main};
use crate::jni_host::{Arg, Class, JavaRef, Ret, call};

/// A node's key and its view's class, where it lies in its parent, whether it
/// reads from the right, and how far it is scrolled, in pixels.
type Lies = (String, [i32; 4], bool, Vec<i32>);

fn reads_from_right(view: &JavaRef) -> bool {
    java(Class::Probe, "style", "(Landroid/view/View;)[F", &[Arg::Obj(view)]).floats()[7] > 0.5
}

fn scrolled_to(view: &JavaRef) -> Vec<i32> {
    java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(view)]).ints()
}

fn lies(harness: &Harness, key: &str) -> Lies {
    // Laid out first: a scroll view goes back to its content's end there.
    let frame = harness.frame(key);
    let (view, class) = (harness.expect(key), harness.class_of(key));
    let scrolled = if class.ends_with("ScrollView") { scrolled_to(&view) } else { Vec::new() };
    (format!("{key}, {class}"), frame, reads_from_right(&view), scrolled)
}

/// What of `seen` is not as in `fresh`, to a pixel, and to two in how far it
/// is scrolled.
fn odd(seen: &[Lies], fresh: &[Lies]) -> Option<String> {
    let near = |one: &[i32], other: &[i32], by| {
        one.len() == other.len()
            && one.iter().zip(other).all(|(one, other)| (one - other).abs() <= by)
    };
    assert_eq!(seen.len(), fresh.len(), "the same nodes");
    let mut pairs = seen.iter().zip(fresh);
    let found = pairs.find(|(one, other)| {
        (&one.0, one.2) != (&other.0, other.2)
            || !near(&one.1, &other.1, 1)
            || !near(&one.3, &other.3, 2)
    });
    found.map(|(one, other)| format!("{one:?}, not {other:?}"))
}

fn launch(view: &Node) -> (Harness, Rc<RefCell<Node>>) {
    let shown = Rc::new(RefCell::new(view.clone()));
    let walk = Walk::new(Rc::clone(&shown));
    (Harness::launch(Application::new(walk, Window::new("Walk", Size::new(400, 700)))), shown)
}

fn show(harness: &Harness, shown: &RefCell<Node>, view: Node, locale: &'static str) {
    *shown.borrow_mut() = view;
    harness.with_registry(|registry| {
        registry.with_application(|application| application.set_locale(Locale::new(locale)));
    });
    harness.click("next");
}

/// Scrolls each container to as far from its start.
fn scroll_to(harness: &Harness, places: &[(&'static str, Axis, u32)]) {
    for (key, axis, to) in places {
        let view = harness.expect(key);
        let to = crate::units::to_px(i32::try_from(*to).unwrap_or(i32::MAX), harness.density());
        let put = |x, y| {
            let args = [Arg::Obj(&view), Arg::Int(x), Arg::Int(y)];
            java(Class::Views, "scrollTo", "(Landroid/view/View;II)V", &args);
        };
        if *axis == Axis::Vertical {
            put(0, to);
            continue;
        }
        // The scroll view itself always reads from the left.
        let content = call(&view, "getChildAt", "(I)Landroid/view/View;", &[Arg::Int(0)]);
        let content = content.ok().and_then(Ret::obj).expect("a scroll view holds its content");
        if reads_from_right(&content) {
            put(1 << 20, 0);
            put(scrolled_to(&view)[0] - to, 0);
        } else {
            put(to, 0);
        }
    }
    harness.pump();
}

/// What each of `walk` leaves of its nodes in one window that shows them in
/// turn, and is scrolled in between; or, of the one `alone`, in a window
/// scrolled to where the other must still be.
fn walked(walk: &[Step], alone: bool) -> Vec<Vec<Lies>> {
    let (harness, shown) = launch(&walk[0].view);
    let seen = |step: &Step| {
        show(&harness, &shown, step.view.clone(), step.locale);
        if alone {
            scroll_to(&harness, &step.kept);
        }
        let seen = step.nodes.iter().map(|(key, _)| lies(&harness, key)).collect();
        scroll_to(&harness, &step.scrolled);
        seen
    };
    walk.iter().map(seen).collect()
}

pub(super) fn a_tree_lies_and_reads_the_same_whatever_was_shown_before(_: &Instrumentation) {
    on_main(|| {
        for seed in 0..8 {
            let walk = steps(seed, 8);
            for (at, (step, seen)) in walk.iter().zip(walked(&walk, false)).enumerate() {
                let fresh = walked(std::slice::from_ref(step), true).remove(0);
                let odd = odd(&seen, &fresh);
                assert!(odd.is_none(), "seed {seed}, step {at}, in {}: {odd:?}", step.locale);
            }
        }
    });
}

/// How many kinds [`tree`] tells apart; those from [`HOLDS`] on hold others.
const KINDS: usize = 20;
const HOLDS: usize = 14;

/// What `it` is; and by `0` nothing, `1` left to right, `2` right to left,
/// what it says of its direction, and what the row around it says; and
/// whether the window reads from the right.
type Shown = (usize, usize, usize, bool);

fn side(width: u32, height: u32) -> LayoutStyle {
    let size = LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height));
    size.align_self(Alignment::Start)
}

fn turned(mut layout: LayoutStyle, by: usize) -> LayoutStyle {
    layout.direction = [None, Some(LayoutDirection::Ltr), Some(LayoutDirection::Rtl)][by];
    layout
}

fn column(key: &str, children: Vec<Node>, layout: LayoutStyle, overflow: Overflow) -> Node {
    let style = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(overflow);
    Node::column_with_layout(key, children, layout, style)
}

fn row(key: &str, children: Vec<Node>, layout: LayoutStyle, overflow: Overflow) -> Node {
    let style = RowStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(overflow);
    Node::row_with_layout(key, children, layout, style)
}

/// What lies in `it`, wider and higher than it: what inherits its direction,
/// what has its own, and what scrolls sideways itself.
fn within() -> Vec<Node> {
    let label = |key, width| Node::label_with_layout(key, "Ab", side(width, 20));
    vec![
        label("in", 80),
        column("ltr", vec![label("deep", 90)], turned(side(150, 30), 1), Overflow::Visible),
        row("row", vec![label("wide", 260)], side(120, 30), Overflow::Scroll),
    ]
}

/// `it`, of one size whatever it is, so that no other node moves with it.
fn it(kind: usize, layout: LayoutStyle) -> Node {
    let text = || "Ab".to_owned();
    let control = match kind {
        0 => return Node::label_with_layout("it", "Ab", layout),
        1 => return Node::button_with_layout("it", "Ab", layout),
        2 => return Node::text_input_with_layout("it", "Ab", layout),
        3 => Control::Checkbox { label: text(), checked: false },
        4 => Control::Radio { label: text(), selected: false },
        5 => Control::Toggle { label: text(), on: false },
        6 => Control::Slider { value: 1, min: 0, max: 2 },
        7 => Control::Progress { percent: Some(40) },
        8 => Control::Select { options: vec![text()], selected: Some(0) },
        9 => Control::ListBox { items: vec![text()], selected: Some(0) },
        10 => Control::Spinner { value: 1, min: 0, max: 2 },
        11 => Control::Separator,
        12 => Control::Link { text: text() },
        13 => Control::MultilineText { value: text() },
        14 => return column("it", within(), layout, Overflow::Visible),
        15 => return column("it", within(), layout, Overflow::Scroll),
        16 => return column("it", within(), layout, Overflow::Clip),
        17 => return row("it", within(), layout, Overflow::Scroll),
        18 => return row("it", within(), layout, Overflow::Clip),
        _ => {
            return row("it", within(), layout, Overflow::Visible)
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Group));
        }
    };
    Node::control_with_layout("it", control, layout)
}

fn tree((kind, own, around, _): Shown) -> Node {
    let label =
        |key: String, width, height| Node::label_with_layout(key, "Ab", side(width, height));
    let turning = vec![it(kind, turned(side(200, 60), own)), label("beside".to_owned(), 60, 20)];
    // So many that stay that never all is laid out, and placed, again.
    let still = (0..12).map(|n| label(format!("still-{n}"), 20, 4)).collect();
    let children = vec![
        Node::button("next", "Next"),
        row("around", turning, turned(side(340, 80), around), Overflow::Visible),
        column("still", still, side(40, 60), Overflow::Visible),
    ];
    let fill = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
    column("root", children, fill, Overflow::Visible)
}

pub(super) fn a_view_of_any_kind_made_anew_is_as_in_a_fresh_window(_: &Instrumentation) {
    let see = |harness: &Harness, view: &RefCell<Node>, shown: Shown| -> Vec<Lies> {
        show(harness, view, tree(shown), if shown.3 { "ar-EG" } else { "en-GB" });
        let keys = ["around", "it", "beside", "in", "ltr", "deep", "row", "wide"];
        let there = if shown.0 >= HOLDS { keys.len() } else { 3 };
        keys[..there].iter().map(|key| lies(harness, key)).collect()
    };
    on_main(move || {
        let mut now: Shown = (0, 0, 0, false);
        let mut met = Vec::new();
        let (harness, view) = launch(&tree(now));
        // Every kind after every other: by each stride, from each kind. Every
        // fourth time something turns in the same render, each in its turn.
        for by in 1..KINDS {
            for from in 0..KINDS {
                now.0 = from;
                see(&harness, &view, now);
                let before = now;
                now.0 = (from + by) % KINDS;
                match met.len() % 12 {
                    3 => now.1 = (now.1 + 1 + by % 2) % 3,
                    7 => now.2 = (now.2 + 1 + by % 2) % 3,
                    11 => now.3 = !now.3,
                    _ => {}
                }
                met.push((before, now, see(&harness, &view, now)));
            }
        }
        // Only now: a test shows one window at a time.
        let mut fresh = HashMap::new();
        for (before, now, seen) in met {
            let fresh = fresh.entry(now).or_insert_with(|| {
                let (harness, view) = launch(&tree(now));
                see(&harness, &view, now)
            });
            let odd = odd(&seen, fresh);
            assert!(odd.is_none(), "{before:?}, then {now:?}: {odd:?}");
        }
    });
}
