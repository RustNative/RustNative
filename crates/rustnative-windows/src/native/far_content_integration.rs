//! What lies further down a container than a window reaches, against real
//! windows (OWED.md, found in U20c).
//!
//! Windows keeps a window's place in 16 bits: 32 767 device pixels. A container that is longer than that inside a scrolled one is a
//! window Windows cut, and what lay in it past the cut lay on one spot. The
//! tests compute where everything lies by themselves, and read where Windows
//! has it.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::inspect::InspectBackend;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Color, ColumnStyle, Component, EdgeInsets,
    Event, LayoutDirection, LayoutStyle, Node, NodeId, Overflow, Point, Rect, RowStyle, Size,
    SizeMode, VisualStyle, Window, WindowId,
};
use windows::Win32::UI::Accessibility::{IUIAutomationElement, IUIAutomationTreeWalker};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, CreateRectRgn, DeleteDC, DeleteObject, GetDC,
    GetPixel, GetUpdateRect, GetWindowRgn, PtInRegion, ReleaseDC, SelectObject, SetViewportOrgEx,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, ReleaseCapture, SetCapture, SetFocus,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW,
    GW_CHILD, GW_HWNDNEXT, GetWindow, OBJID_CARET, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT,
    WM_ERASEBKGND,
};

use super::dpi::{node_point, to_logical};
use super::harness::NativeHarness;
use super::input::ime::{WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION};
use super::rendering::shape::{box_of, cut_box, set_box};
use super::runtime::Runtime;
use super::util::{client_rect, window_rect};

/// A container, or with no children a block, of a size of its own. What is
/// in it is no larger across than it is ([`Self::fitted`]), as layout has it.
#[derive(Clone, PartialEq)]
struct Block {
    width: i32,
    height: i32,
    row: bool,
    /// Whether it scrolls, and how far it is scrolled: the tests keep it as
    /// they scroll it.
    scrolled: Option<(i32, i32)>,
    children: Vec<Self>,
}

impl Block {
    const fn leaf(width: i32, height: i32) -> Self {
        Self { width, height, row: false, scrolled: None, children: Vec::new() }
    }

    /// Around `children`, one below or beside the other, and as large as they
    /// are together.
    fn around(row: bool, children: Vec<Self>) -> Self {
        let sum = |of: fn(&Self) -> i32| children.iter().map(of).sum::<i32>();
        let most = |of: fn(&Self) -> i32| children.iter().map(of).max().unwrap_or(0);
        let (width, height) = if row {
            (sum(|child| child.width), most(|child| child.height))
        } else {
            (most(|child| child.width), sum(|child| child.height))
        };
        Self { width, height, row, scrolled: None, children }
    }

    /// One that shows `width` and `height` of `child` and scrolls the rest.
    fn scrolling(row: bool, width: i32, height: i32, child: Self) -> Self {
        Self { width, height, row, scrolled: Some((0, 0)), children: vec![child] }
    }

    /// As it is laid out: in a column nothing is wider than the column, and in
    /// a row nothing taller, so that each scrolls one way alone.
    fn fitted(mut self) -> Self {
        for child in &mut self.children {
            if self.row {
                child.height = child.height.min(self.height);
            } else {
                child.width = child.width.min(self.width);
            }
        }
        self.children = self.children.into_iter().map(Self::fitted).collect();
        self
    }

    /// How far it scrolls.
    fn range(&self) -> (i32, i32) {
        let inside = Self::around(self.row, self.children.clone());
        ((inside.width - self.width).max(0), (inside.height - self.height).max(0))
    }

    fn at(&mut self, path: &[usize]) -> &mut Self {
        path.iter().fold(self, |block, index| &mut block.children[*index])
    }

    fn node(&self, key: &str, direction: LayoutDirection) -> Node {
        let fixed = |length: i32| SizeMode::Fixed(length.unsigned_abs());
        let layout = LayoutStyle::new()
            .width(fixed(self.width))
            .height(fixed(self.height))
            .direction(direction);
        let children = self
            .children
            .iter()
            .enumerate()
            .map(|(index, child)| child.node(&format!("{key}.{index}"), direction));
        let overflow = if self.scrolled.is_some() { Overflow::Scroll } else { Overflow::Visible };
        let none = EdgeInsets::all(0);
        if self.row {
            let style = RowStyle::new().gap(0).padding(none).overflow(overflow);
            Node::row_with_layout(key, children, layout, style)
        } else {
            let style = ColumnStyle::new().gap(0).padding(none).overflow(overflow);
            Node::column_with_layout(key, children, layout, style)
        }
    }
}

/// `node` in the corner of a window, which its outermost node always fills.
fn in_corner(node: Node) -> Node {
    let plain = ColumnStyle::new().gap(0).padding(EdgeInsets::all(0));
    Node::column_with_layout("window", [node], LayoutStyle::new(), plain)
}

/// A window with a [`Block`] in it, `0`, that reads as told.
struct Nest((Rc<Block>, LayoutDirection));

impl Component for Nest {
    type Props = (Rc<Block>, LayoutDirection);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn update(&mut self, _event: Event) {}
    fn view(&self) -> Node {
        in_corner(self.0.0.node("0", self.0.1))
    }
}

/// From, to, on one axis.
type Span = (i64, i64);

const fn common(one: Span, other: Span) -> Span {
    let from = if one.0 > other.0 { one.0 } else { other.0 };
    let to = if one.1 < other.1 { one.1 } else { other.1 };
    (from, if to > from { to } else { from })
}

/// A block as it is to be seen: its key, where it lies counted from the start
/// of the whole nest, and what the containers around it show of the window,
/// in logical pixels, down and along the line that is read.
struct Seen {
    key: String,
    lies: [Span; 2],
    shown: [Span; 2],
    container: bool,
}

fn lay(block: &Block, key: String, from: [i64; 2], shown: [Span; 2], out: &mut Vec<Seen>) {
    let lies =
        [(from[0], from[0] + i64::from(block.width)), (from[1], from[1] + i64::from(block.height))];
    let inside = [common(shown[0], lies[0]), common(shown[1], lies[1])];
    let (x, y) = block.scrolled.unwrap_or_default();
    let mut next = [from[0] - i64::from(x), from[1] - i64::from(y)];
    for (index, child) in block.children.iter().enumerate() {
        lay(child, format!("{key}.{index}"), next, inside, out);
        let along = if block.row { child.width } else { child.height };
        next[usize::from(!block.row)] += i64::from(along);
    }
    out.push(Seen { key, lies, shown, container: !block.children.is_empty() });
}

/// Asserts that everything in `block` that is to be seen is where it is to be
/// seen, and nothing else in sight; and that a point of a container is told
/// the place it has in it.
fn assert_in_place(
    harness: &NativeHarness,
    block: &Block,
    direction: LayoutDirection,
    dpi: u32,
    what: &str,
) {
    let whole = window_rect(harness.expect_control(WindowId::PRIMARY, "0")).expect("its place");
    let device = |value: i64| {
        super::dpi::to_device(i32::try_from(value.clamp(-1 << 24, 1 << 24)).expect("near"), dpi)
    };
    // Each length on the way is rounded to a device pixel.
    let slack = if dpi == 96 { 0 } else { 3 };
    let mut all = Vec::new();
    let everything = (i64::from(i32::MIN), i64::from(i32::MAX));
    lay(block, "0".into(), [0, 0], [everything; 2], &mut all);
    let mut in_sight = 0;
    for seen in all {
        let hwnd = harness.expect_control(WindowId::PRIMARY, &seen.key);
        let has = window_rect(hwnd).expect("its place");
        // Along the line: from the right where that is where it starts.
        let along = if direction == LayoutDirection::Rtl {
            (whole.right - has.right, whole.right - has.left)
        } else {
            (has.left - whole.left, has.right - whole.left)
        };
        let has = [along, (has.top - whole.top, has.bottom - whole.top)];
        let clip = |lies: (i32, i32), shown: Span| {
            let (from, to) = (device(shown.0), device(shown.1));
            (lies.0.clamp(from, to.max(from)), lies.1.clamp(from, to.max(from)))
        };
        let wanted = [0, 1].map(|axis| {
            clip((device(seen.lies[axis].0), device(seen.lies[axis].1)), seen.shown[axis])
        });
        let got = [0, 1].map(|axis| clip(has[axis], seen.shown[axis]));
        let empty = |[across, down]: [(i32, i32); 2]| across.0 >= across.1 || down.0 >= down.1;
        let near = |one: i32, other: i32| (one - other).abs() <= slack;
        let same = (0..2)
            .all(|axis| near(wanted[axis].0, got[axis].0) && near(wanted[axis].1, got[axis].1));
        let hidden = |[across, down]: [(i32, i32); 2]| {
            across.1 - across.0 <= slack || down.1 - down.0 <= slack
        };
        assert!(
            same || (hidden(wanted) && hidden(got)),
            "{what}: {} is seen at {got:?} and not at {wanted:?} (its window is at {has:?})",
            seen.key
        );
        if empty(wanted) {
            continue;
        }
        in_sight += 1;
        if !seen.container {
            continue;
        }
        // The middle of what is seen of it, and the same place in it.
        let middle = wanted.map(|(from, to)| i32::midpoint(from, to));
        let x = if direction == LayoutDirection::Rtl {
            whole.right - 1 - middle[0]
        } else {
            whole.left + middle[0]
        };
        let screen = POINT { x, y: whole.top + middle[1] };
        let id = NodeId::from_key(seen.key.as_str());
        harness.with_runtime(WindowId::PRIMARY, |runtime| {
            let place = super::dpi::node_point(&runtime.renderer, id, screen).expect("a place");
            for (axis, told) in [(0, place.x), (1, place.y)] {
                let from = device(seen.lies[axis].0);
                let told = super::dpi::to_device(told, dpi);
                let wanted = middle[axis] - from;
                assert!(
                    (told - wanted).abs() <= slack + 1,
                    "{what}: a point {wanted} down {} on axis {axis} is told as {told}",
                    seen.key
                );
            }
            // And the way back.
            let area = Rect::new(place.x, place.y, 10, 10);
            let back = super::dpi::on_screen(&runtime.renderer, id, area).expect("a place");
            let start =
                if direction == LayoutDirection::Rtl { back.x + back.width } else { back.x };
            assert!(
                (start - screen.x).abs() <= slack + 2 && (back.y - screen.y).abs() <= slack + 2,
                "{what}: the place {place:?} in {} is shown at {back:?}, not at {}, {}",
                seen.key,
                screen.x,
                screen.y
            );
        });
    }
    assert!(in_sight > 1, "{what}: something is in sight");
}

/// Scrolls the block at `path` by as much, as a wheel does, and `nest` with it.
fn scroll(harness: &mut NativeHarness, nest: &mut Block, path: &[usize], by: (i32, i32)) {
    let block = nest.at(path);
    let (right, down) = block.range();
    let at = block.scrolled.expect("it scrolls");
    block.scrolled = Some(((at.0 + by.0).clamp(0, right), (at.1 + by.1).clamp(0, down)));
    let key = path.iter().fold("0".to_owned(), |key, index| format!("{key}.{index}"));
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.renderer.scroll_container(NodeId::from_key(key.as_str()), by.0, by.1);
    });
}

/// Runs `test` with a window that holds `nest`, at `dpi`.
fn shown(
    nest: &Block,
    direction: LayoutDirection,
    dpi: u32,
    test: impl FnOnce(&mut NativeHarness, &mut Block),
) {
    let _scale = super::dpi::force_dpi(dpi);
    let window = Window::new("far content", Size::new(320, 400));
    let mut nest = nest.clone();
    let component = Nest::new((Rc::new(nest.clone()), direction));
    let mut application = Application::new(component, window);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    test(&mut harness, &mut nest);
}

/// Two hundred tall rows in a column in a scrolled one, under something else:
/// Windows places none of them further than 32 767 pixels down that column.
#[test]
fn rows_of_a_tall_column_in_a_scrolled_one_are_where_they_are_scrolled_to() {
    let rows = |row: bool| {
        let one = if row { Block::leaf(200, 30) } else { Block::leaf(30, 200) };
        Block::around(row, vec![one; 200])
    };
    let under = |row: bool, child: Block| {
        let head = if row { Block::leaf(333, 30) } else { Block::leaf(30, 333) };
        Block::around(row, vec![head, child])
    };
    for (row, direction) in
        [(false, LayoutDirection::Ltr), (true, LayoutDirection::Ltr), (true, LayoutDirection::Rtl)]
    {
        for dpi in [96, 144, 192] {
            // In one column, and in four that lie in one another.
            for depth in [1, 4] {
                let inside = (0..depth).fold(rows(row), |inside, _| under(row, inside));
                let nest = Block::scrolling(row, 210, 210, inside);
                shown(&nest, direction, dpi, |harness, nest| {
                    for by in [0, 5_003, 11_000, 20_000, 7, 1_500, -30_000, 28_991, -90_000] {
                        scroll(harness, nest, &[], if row { (by, 0) } else { (0, by) });
                        let what = format!("{direction:?}, row {row}, {dpi}, {depth} deep, {by}");
                        assert_in_place(harness, nest, direction, dpi, &what);
                    }
                });
            }
        }
    }
}

/// Three long containers that scroll, in one another: how far each may be
/// scrolled past where its content begins adds up. The steps of the inner ones
/// are smaller, so that together they stay within what a window reaches.
#[test]
fn rows_in_three_long_containers_that_scroll_are_where_they_are_scrolled_to() {
    let rows = Block::around(false, vec![Block::leaf(30, 200); 330]);
    let inner = Block::scrolling(false, 30, 48_000, rows);
    let middle = Block::scrolling(false, 30, 30_000, inner);
    let nest = Block::scrolling(false, 210, 210, middle);
    for dpi in [96, 144, 192] {
        shown(&nest, LayoutDirection::Ltr, dpi, |harness, nest| {
            for by in [16_000, -7_000, 8_000, -17_000, 16_000] {
                for path in [&[][..], &[0], &[0, 0]] {
                    scroll(harness, nest, path, (0, by));
                    let what = format!("{dpi}, {by} further, {} deep", path.len());
                    assert_in_place(harness, nest, LayoutDirection::Ltr, dpi, &what);
                }
            }
        });
    }
}

/// The rare scroll that moves every row of a long column does it at once:
/// one window after the other took Windows a second and more.
#[test]
fn a_scroll_that_moves_two_thousand_rows_holds_nobody_up() {
    let rows = Block::around(false, vec![Block::leaf(30, 60); 2_000]);
    let nest = Block::scrolling(false, 210, 210, rows);
    shown(&nest, LayoutDirection::Ltr, 96, |harness, nest| {
        // How many of the four rows in sight are to be drawn, `down` rows down.
        let undrawn = |runtime: &Runtime, down: i32| {
            let waits = |row: &i32| {
                let id = NodeId::from_key(format!("0.0.{row}").as_str());
                let row = runtime.renderer.registry.get(id).expect("a row");
                let content = row.content_hwnd().expect("a container");
                // SAFETY: a live window; no rectangle is asked for.
                unsafe { GetUpdateRect(content, std::ptr::null_mut(), 0) != 0 }
            };
            (down..down + 4).filter(waits).count()
        };
        for by in [30_000, 60_000, -48_000] {
            // Whole rows, so that four are in sight.
            let to = nest.scrolled.expect("it scrolls").1 + by;
            let down = to / 60;
            nest.scrolled = Some((0, to));
            // They move undrawn: what is in sight then waits to be drawn, and
            // is.
            let began = std::time::Instant::now();
            let waiting = harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                runtime.renderer.scroll_container(NodeId::from_key("0"), 0, by);
                undrawn(runtime, down)
            });
            let took = began.elapsed();
            assert_eq!(waiting, 4, "{by} further: what is in sight is to be drawn");
            let waiting = harness.with_runtime(WindowId::PRIMARY, |runtime| undrawn(runtime, down));
            assert_eq!(waiting, 0, "{by} further: and is drawn");
            assert_in_place(harness, nest, LayoutDirection::Ltr, 96, &format!("{by} further"));
            assert!(took < Duration::from_millis(500), "{by} further took {took:?}");
        }
    });
}

/// A fixed run of numbers.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, end: i32) -> i32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let end = u64::from(end.unsigned_abs().max(1));
        i32::try_from(self.0 % end).expect("below an i32")
    }

    /// A nest of `left` levels, longer the way its container runs.
    fn block(&mut self, left: u32, row: bool) -> Block {
        if left == 0 || self.below(5) == 0 {
            let (long, short) = (20 + self.below(9_000), 20 + self.below(300));
            return if row { Block::leaf(long, short) } else { Block::leaf(short, long) };
        }
        // Most run as what is around them, and so get as long as that.
        let turned = if self.below(4) == 0 { !row } else { row };
        let count = 2 + self.below(4);
        let children = (0..count).map(|_| self.block(left - 1, turned)).collect();
        let inside = Block::around(turned, children);
        match self.below(3) {
            // One that scrolls may itself be longer than a window is.
            0 => {
                let show = |all: i32, by: i32| (all - by).clamp(20, 60_000);
                let (width, height) = (inside.width, inside.height);
                let (across, down) = (self.below(width), self.below(height));
                Block::scrolling(turned, show(width, across), show(height, down), inside)
            }
            _ => inside,
        }
    }
}

fn scrolling_paths(block: &Block, path: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    if block.scrolled.is_some() {
        out.push(path.clone());
    }
    for (index, child) in block.children.iter().enumerate() {
        path.push(index);
        scrolling_paths(child, path, out);
        path.pop();
    }
}

/// Nests of columns and rows of any length, some of which scroll, and some of
/// those longer than a window themselves, scrolled anywhere.
#[test]
fn whatever_is_in_a_nest_of_long_containers_is_where_it_is_scrolled_to() {
    for seed in 1..=40 {
        let mut numbers = Numbers(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        for _ in 0..8 {
            let _: i32 = numbers.below(2);
        }
        let row = numbers.below(2) == 0;
        let inside = numbers.block(4, row);
        let inside = Block::around(row, vec![Block::leaf(40, 40), inside]);
        let nest = Block::scrolling(row, 300, 300, inside).fitted();
        let direction =
            if numbers.below(3) == 0 { LayoutDirection::Rtl } else { LayoutDirection::Ltr };
        let dpi = [96, 144, 192][usize::try_from(numbers.below(3)).expect("an index")];
        let mut paths = Vec::new();
        scrolling_paths(&nest, &mut Vec::new(), &mut paths);
        shown(&nest, direction, dpi, |harness, nest| {
            for step in 0..30 {
                // The one around all more often than each of the others.
                let at = usize::try_from(numbers.below(2 * 1_000)).expect("an index");
                let path = paths.get(at % (2 * paths.len())).unwrap_or(&paths[0]).clone();
                let (right, down) = nest.at(&path).range();
                let (x, y) = nest.at(&path).scrolled.expect("it scrolls");
                let by = if numbers.below(3) == 0 {
                    (numbers.below(900) - 450, numbers.below(900) - 450)
                } else {
                    (numbers.below(right + 1) - x, numbers.below(down + 1) - y)
                };
                scroll(harness, nest, &path, by);
                let what = format!("nest {seed}, step {step}, {direction:?}, {dpi}");
                assert_in_place(harness, nest, direction, dpi, &what);
            }
        });
    }
}

/// What a [`Page`] shows and has heard.
#[derive(Default, PartialEq)]
struct Told {
    height: Cell<i32>,
    heard: RefCell<Vec<String>>,
}

/// A scrolled column, `scroller`, of a head and a framed column as tall as
/// it is told, `tall`, in the middle of which, two containers down, are a text
/// field and a container one types into.
struct Page(Rc<Told>);

const HEAD: i32 = 333;
/// What is before the two fields in a `tall` that has them.
const ABOVE: i32 = 25_000;
/// The longest `tall` that does not have them.
const PLAIN: i32 = 48_000;

impl Page {
    fn attach(height: i32) -> (Rc<Told>, Application) {
        let told = Rc::new(Told { height: Cell::new(height), ..Told::default() });
        let window = Window::new("far content", Size::new(320, 400));
        (Rc::clone(&told), Application::new(Self(told), window))
    }
}

impl Component for Page {
    type Props = Rc<Told>;
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn update(&mut self, event: Event) {
        self.0.heard.borrow_mut().push(format!("{event:?}"));
    }
    fn view(&self) -> Node {
        let fixed = |width: i32, height: i32| {
            LayoutStyle::new()
                .width(SizeMode::Fixed(width.unsigned_abs()))
                .height(SizeMode::Fixed(height.unsigned_abs()))
        };
        let plain = || ColumnStyle::new().gap(0).padding(EdgeInsets::all(0));
        let height = self.0.height.get();
        let fields = (height > PLAIN).then(|| {
            let editor = Node::column_with_layout("editor", [], fixed(120, 30), plain())
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
                );
            let field = Node::text_input_with_layout("field", "abcdef", fixed(120, 24));
            let above = Node::column_with_layout("above", [], fixed(10, ABOVE), plain());
            let inner = Node::column_with_layout("inner", [field, editor], fixed(120, 60), plain());
            Node::column_with_layout("around", [above, inner], fixed(120, ABOVE + 60), plain())
        });
        let frame = VisualStyle::new()
            .background(Color::rgb(0, 0, 255))
            .border(Color::rgb(255, 0, 0))
            .border_radius(12);
        let tall = Node::column_with_layout("tall", fields, fixed(180, height), plain())
            .with_style(frame)
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Group));
        let head = Node::column_with_layout("head", [], fixed(10, HEAD), plain());
        in_corner(Node::column_with_layout(
            "scroller",
            [head, tall],
            fixed(210, 210),
            plain().overflow(Overflow::Scroll),
        ))
    }
}

fn scroll_page(harness: &mut NativeHarness, by: i32) {
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.renderer.scroll_container(NodeId::from_key("scroller"), 0, by);
    });
}

/// How much of `tall` its window leaves out before it, in device pixels.
fn cut_before(harness: &NativeHarness) -> i32 {
    let tall = harness.expect_control(WindowId::PRIMARY, "tall");
    cut_box(tall).map_or(0, |all| -all.top)
}

/// Asserts that the border which `tall`'s window draws is at its side, and at
/// its top and its bottom only where `tall`, `height` long, begins and ends;
/// and that its corners are cut off there alone. In a picture, what is in the
/// column lies over the border, and a corner anywhere else is out of sight.
fn assert_border(harness: &mut NativeHarness, height: i32, dpi: u32) {
    let height = super::dpi::to_device(height, dpi);
    let tall = harness.expect_control(WindowId::PRIMARY, "tall");
    let area = client_rect(tall).expect("its size");
    let places = [(0, area.bottom / 2), (area.right / 2, 0), (area.right / 2, area.bottom - 1)];
    let drawn = places.map(|(x, y)| {
        // SAFETY: a bitmap of one pixel in a memory context, both given up
        // here; `WM_ERASEBKGND` draws into the context it is given.
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let (memory, bitmap) =
                (CreateCompatibleDC(screen), CreateCompatibleBitmap(screen, 1, 1));
            let before = SelectObject(memory, bitmap);
            SetViewportOrgEx(memory, -x, -y, std::ptr::null_mut());
            harness.send(tall, WM_ERASEBKGND, memory as usize, 0);
            let color = GetPixel(memory, x, y);
            SelectObject(memory, before);
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);
            color == 0x0000_00FF
        }
    });
    let cut = cut_before(harness);
    // At 150 % it begins at half a device pixel, `HEAD`, and is no longer for
    // it.
    let end = cut + area.bottom;
    assert!(end <= height, "{height} long, {cut} left out, {} there", area.bottom);
    let (begins, ends) = (cut == 0, end == height);
    let what = format!("{height} long, {cut} left out, {} there", area.bottom);
    assert_eq!(drawn, [true, begins, ends], "{what}: its border");
    // SAFETY: a region of this function's own, given up here, that the one of
    // a live window is copied into.
    let there = unsafe {
        let region = CreateRectRgn(0, 0, 0, 0);
        assert_ne!(GetWindowRgn(tall, region), 0, "{what}: it has corners");
        let there = [0, area.bottom - 1].map(|y| PtInRegion(region, 0, y) != 0);
        DeleteObject(region);
        there
    };
    assert_eq!(there, [!begins, !ends], "{what}: its corners");
}

/// What the scrolled column looks like, once it has painted.
fn picture(harness: &mut NativeHarness) -> super::capture::Capture {
    let scroller = harness.expect_control(WindowId::PRIMARY, "scroller");
    for _ in 0..40 {
        harness.pump();
        let taken = super::capture::capture_client(scroller);
        if let Some(taken) = taken.filter(|taken| !taken.is_uniform()) {
            return taken;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("the scrolled column paints");
}

/// Asserts that two pictures are one, and says in which rows they are not.
fn assert_same(one: &super::capture::Capture, other: &super::capture::Capture, what: &str) {
    assert_eq!((one.width, one.height), (other.width, other.height), "{what}");
    let row = one.width as usize * 4;
    let rows = one.bgra.chunks(row).zip(other.bgra.chunks(row)).enumerate();
    let differ = rows.filter(|(_, (one, other))| one != other).map(|(at, _)| at);
    assert_eq!(differ.collect::<Vec<_>>(), [0_usize; 0], "{what}: rows of {}", one.height);
}

/// The frame of a column is that of all of it: its corners and its ends are
/// where it begins and ends, and nowhere else, whatever part its window is.
#[test]
fn a_frame_looks_the_same_around_a_long_container_and_a_short_one() {
    for dpi in [96, 144] {
        // Where each is looked at: over its start, along it, over its end.
        // Along it, the steps move what the window of the long one begins at.
        let look = |height: i32| {
            let _scale = super::dpi::force_dpi(dpi);
            let (_told, mut application) = Page::attach(height);
            // SAFETY: `application` is declared first, so it outlives the
            // harness.
            let mut harness = unsafe { NativeHarness::attach(&mut application) };
            scroll_page(&mut harness, HEAD - 40);
            let start = picture(&mut harness);
            let mut along = Vec::new();
            for _ in 0..4 {
                scroll_page(&mut harness, (height - 400) / 4);
                along.push((cut_before(&harness), picture(&mut harness)));
                assert_border(&mut harness, height, dpi);
            }
            scroll_page(&mut harness, height);
            let end = (cut_before(&harness), picture(&mut harness));
            scroll_page(&mut harness, -2 * height);
            scroll_page(&mut harness, HEAD - 40);
            assert_same(&start, &picture(&mut harness), &format!("{dpi}: back at the start"));
            (start, along, end)
        };
        let (short, long) = (look(2_000), look(PLAIN));
        assert_eq!(short.2.0, 0, "the short one is one window");
        assert!(long.2.0 > 0, "the long one is a part");
        let parts = long.1.iter().map(|(cut, _)| cut).collect::<HashSet<_>>();
        assert!(parts.len() > 2, "{dpi}: the long one was several parts: {parts:?}");
        assert_same(&long.0, &short.0, &format!("{dpi}: the start of a frame"));
        assert_same(&long.2.1, &short.2.1, &format!("{dpi}: the end of a frame"));
        for (cut, along) in &long.1 {
            let what = format!("{dpi}: the sides of a frame, {cut} left out");
            assert_same(along, &short.1[0].1, &what);
        }
        assert!(long.0 != long.2.1 && long.0 != long.1[0].1, "and they are not one picture");
    }
}

thread_local! {
    static EVENTS: RefCell<Vec<(u32, i32)>> = const { RefCell::new(Vec::new()) };
}

/// What Windows tells a screen reader of this thread's windows, while it
/// lives: which windows and carets come, go, show, hide, get the focus and
/// move.
struct Events(HWINEVENTHOOK);

impl Events {
    fn listen() -> Self {
        unsafe extern "system" fn hear(
            _: HWINEVENTHOOK,
            event: u32,
            hwnd: HWND,
            object: i32,
            _: i32,
            _: u32,
            _: u32,
        ) {
            // Each event, and what of a window it is about.
            super::message_loop::guarded(
                "test listener",
                hwnd,
                || (),
                || EVENTS.with_borrow_mut(|events| events.push((event, object))),
            );
        }
        EVENTS.with_borrow_mut(Vec::clear);
        let events = EVENT_OBJECT_CREATE..=EVENT_OBJECT_LOCATIONCHANGE;
        // SAFETY: no module, as the procedure is this program's own, which
        // hears of this thread from this thread's message loop.
        let hook = unsafe {
            let (process, thread) = (GetCurrentProcessId(), GetCurrentThreadId());
            let (first, last) = (*events.start(), *events.end());
            let none = std::ptr::null_mut();
            SetWinEventHook(first, last, none, Some(hear), process, thread, WINEVENT_OUTOFCONTEXT)
        };
        assert!(!hook.is_null(), "it listens");
        Self(hook)
    }

    fn heard(self) -> Vec<(u32, i32)> {
        drop(self);
        EVENTS.take()
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        // SAFETY: the hook this set, ended once, on its thread.
        assert_ne!(unsafe { UnhookWinEvent(self.0) }, 0);
    }
}

/// What has the focus, a selection, the mouse or an open composition keeps
/// it when what is around it begins elsewhere: its window is moved, never
/// made anew.
#[test]
fn typing_far_down_goes_on_while_what_is_around_it_begins_elsewhere() {
    const EM_GETSEL: u32 = 0x00B0;
    const EM_SETSEL: u32 = 0x00B1;
    let (told, mut application) = Page::attach(60_000);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    scroll_page(&mut harness, HEAD + ABOVE - 50);
    for key in ["field", "editor"] {
        let window = harness.expect_control(WindowId::PRIMARY, key);
        // SAFETY: `window` is a live window of this thread.
        unsafe { SetFocus(window) };
        // One message, as the loop looks at the focus after each.
        harness.post(harness.hwnd(WindowId::PRIMARY), 0, 0, 0);
        let selected = if key == "field" {
            harness.send(window, EM_SETSEL, 1, 3);
            harness.send(window, EM_GETSEL, 0, 0)
        } else {
            harness.send(window, WM_IME_STARTCOMPOSITION, 0, 0);
            0
        };
        // SAFETY: as above.
        unsafe { SetCapture(window) };
        harness.pump();
        told.heard.borrow_mut().clear();
        let events = Events::listen();
        let mut parts = HashSet::new();
        for by in [9_000, 9_000, -18_000, -12_000, -12_000, 24_000, 0] {
            scroll_page(&mut harness, by);
            parts.insert(cut_before(&harness));
            assert_eq!(harness.expect_control(WindowId::PRIMARY, key), window, "{key} is kept");
            // SAFETY: neither takes an argument.
            let (focus, capture) = unsafe { (GetFocus(), GetCapture()) };
            assert_eq!(focus, window, "{key} keeps the focus, {by} further");
            assert_eq!(capture, window, "{key} keeps the mouse, {by} further");
        }
        assert!(parts.len() > 2, "what is around it began elsewhere: {parts:?}");
        if key == "field" {
            assert_eq!(harness.send(window, EM_GETSEL, 0, 0), selected, "and its selection");
        }
        harness.pump();
        let events = events.heard();
        assert!(
            events.contains(&(EVENT_OBJECT_LOCATIONCHANGE, OBJID_WINDOW)),
            "it is told that they moved"
        );
        let mut others = events;
        others.retain(|event| event.0 != EVENT_OBJECT_LOCATIONCHANGE);
        // A field takes its caret away while it moves, and shows it again.
        let caret = [(EVENT_OBJECT_HIDE, OBJID_CARET), (EVENT_OBJECT_SHOW, OBJID_CARET)];
        assert!(
            others.chunks(2).all(|pair| *pair == caret),
            "{key}: a screen reader is told of nothing else: {others:x?}"
        );
        assert_eq!(*told.heard.borrow(), Vec::<String>::new(), "{key}: nothing ended");
        // SAFETY: as above.
        unsafe { ReleaseCapture() };
        harness.send(
            harness.expect_control(WindowId::PRIMARY, "editor"),
            WM_IME_ENDCOMPOSITION,
            0,
            0,
        );
        harness.pump();
    }
}

/// A long container that gets short under somebody at its end is one window
/// again, and in sight, by the end of the same render.
#[test]
fn a_long_container_that_gets_short_is_in_sight_at_once() {
    let (told, mut application) = Page::attach(60_000);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let places = |runtime: &Runtime| {
        let of = |key: &str| runtime.renderer.registry.get(NodeId::from_key(key)).unwrap().hwnd();
        let (scroller, tall) = (window_rect(of("scroller")).unwrap(), window_rect(of("tall")));
        let (tall, all) = (tall.unwrap(), box_of(of("tall")).unwrap());
        let from = tall.top - scroller.top;
        // Its window, and all of it.
        [(from, tall.bottom - scroller.top), (from + all.top, from + all.bottom)]
    };
    scroll_page(&mut harness, 100_000);
    let mut offset = HEAD + 60_000 - 210;
    for height in [24_000, 700, 60_000, 90, 2_000] {
        told.height.set(height);
        let [window, all] = harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            runtime.dispatch_or_quit(Event::Click { target: NodeId::from_key("tall") });
            runtime.render().unwrap();
            places(runtime)
        });
        offset = offset.min(HEAD + height - 210);
        assert_eq!(all, (HEAD - offset, HEAD - offset + height), "{height}: where it is");
        let seen = |(from, to): (i32, i32)| (from.max(0), to.min(210));
        assert_eq!(seen(window), seen(all), "{height}: what is in sight of it is there");
        assert!(height > 2_000 || window == all, "{height}: a short one is one window");
        scroll_page(&mut harness, 100_000);
        offset = HEAD + height - 210;
        let [window, all] = harness.with_runtime(WindowId::PRIMARY, places);
        assert_eq!(all, (210 - height, 210), "{height}: scrolled to its end");
        assert_eq!(seen(window), seen(all), "{height}: what is in sight of its end is there");
    }
}

/// A place past the largest length is the largest, and no overflow.
#[test]
fn a_place_past_every_length_in_a_long_container_is_the_largest() {
    let (_told, mut application) = Page::attach(60_000);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let tall = harness.expect_control(WindowId::PRIMARY, "tall");
    let at = window_rect(tall).expect("its place");
    let window = Rect::new(0, 40, 180, 90);
    set_box(tall, Rect::new(0, i32::MIN, 180, i32::MAX), window);
    let begins = box_of(tall).expect("its box").top;
    let (point, dpi) = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let screen = POINT { x: at.left, y: at.top + 7 };
        let renderer = &runtime.renderer;
        (node_point(renderer, NodeId::from_key("tall"), screen), renderer.scale_dpi())
    });
    assert_eq!(begins, -i32::MAX);
    assert_eq!(point, Some(Point::new(0, to_logical(i32::MAX, dpi))));
}

/// Who asks for the size of a long container is told all of it, and not the
/// part that its window is: an inspector, and a screen reader.
#[test]
fn a_long_container_is_as_large_as_it_is_for_whoever_asks() {
    let (_told, mut application) = Page::attach(60_000);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for by in [0, 25_000, 100_000] {
        scroll_page(&mut harness, by);
        let scroller = window_rect(harness.expect_control(WindowId::PRIMARY, "scroller")).unwrap();
        let name = rustnative_core::inspect::node_name(NodeId::from_key("tall"));
        let rect = harness.with_runtime(WindowId::PRIMARY, |runtime| {
            let inspect = super::inspect::WindowsInspect {
                window: WindowId::PRIMARY,
                renderer: &runtime.renderer,
            };
            let realized = inspect.realized(WindowId::PRIMARY);
            realized.into_iter().find(|object| object.node == name).unwrap().rect.unwrap()
        });
        assert_eq!(rect[2..], [180, 60_000], "the inspector, {by} further");

        let tall = harness.expect_control(WindowId::PRIMARY, "tall") as usize;
        let read = super::uia_integration::with_client(&mut harness, move |automation| {
            let tall = super::uia_integration::element(automation, tall);
            // SAFETY: a plain property read on a live element.
            let place = unsafe { tall.CurrentBoundingRectangle() }.unwrap();
            [place.left, place.top, place.right, place.bottom]
        });
        let start = scroller.top + HEAD - by.min(HEAD + 60_000 - 210);
        assert_eq!(
            read,
            [scroller.left, start, scroller.left + 180, start + 60_000],
            "a screen reader, {by} further"
        );
    }
}

/// A scrolled column of what a screen reader stops at, `one` to `five`, some
/// of it in a container that says nothing of itself, `plain`, as tall as
/// told, and in one in that, `inner`.
struct Passed(i32);

impl Component for Passed {
    type Props = i32;
    type Message = ();
    fn new(height: i32) -> Self {
        Self(height)
    }
    fn props(&self) -> &i32 {
        &self.0
    }
    fn set_props(&mut self, height: i32) {
        self.0 = height;
    }
    fn update(&mut self, _event: Event) {}
    fn view(&self) -> Node {
        let fixed = |width: u32, height: i32| {
            let height = SizeMode::Fixed(height.unsigned_abs());
            LayoutStyle::new().width(SizeMode::Fixed(width)).height(height)
        };
        let plain = || ColumnStyle::new().gap(0).padding(EdgeInsets::all(0));
        // A column is a group unless it says that it is only there for the
        // layout.
        let silent =
            |node: Node| node.with_accessibility(AccessibilityInfo::new(AccessibilityRole::None));
        let button = |key: &str| Node::button_with_layout(key, key, fixed(120, 30));
        let filler =
            silent(Node::column_with_layout("filler", [], fixed(10, self.0 - 90), plain()));
        let inner =
            silent(Node::column_with_layout("inner", [button("three")], fixed(120, 30), plain()));
        let label = Node::label_with_layout("two", "two", fixed(120, 30));
        let within = [label, inner, filler, button("four")];
        let within = silent(Node::column_with_layout("plain", within, fixed(180, self.0), plain()));
        in_corner(silent(Node::column_with_layout(
            "scroller",
            [button("one"), within, button("five")],
            fixed(210, 210),
            plain().overflow(Overflow::Scroll),
        )))
    }
}

/// An element of a tree of UI Automation's: how deep it is, its window, its
/// name, whether it is a control, content, and takes the keyboard, and its
/// left, top, right and bottom on the screen.
type Element = (usize, usize, String, [bool; 3], [i32; 4]);

fn elements(
    walker: &IUIAutomationTreeWalker,
    of: &IUIAutomationElement,
    depth: usize,
    out: &mut Vec<Element>,
) {
    // SAFETY: plain reads of live elements; no child, or no other after one,
    // is an error of the bindings.
    let mut next = unsafe { walker.GetFirstChildElement(of) }.ok();
    while let Some(element) = next {
        // SAFETY: as above.
        unsafe {
            let window = element.CurrentNativeWindowHandle().expect("its window").0 as usize;
            let name = element.CurrentName().expect("its name").to_string();
            let is = [
                element.CurrentIsControlElement(),
                element.CurrentIsContentElement(),
                element.CurrentIsKeyboardFocusable(),
            ];
            let is = is.map(|is| is.expect("a flag").as_bool());
            let place = element.CurrentBoundingRectangle().expect("its place");
            let place = [place.left, place.top, place.right, place.bottom];
            out.push((depth, window, name, is, place));
            elements(walker, &element, depth + 1, out);
            next = walker.GetNextSiblingElement(&element).ok();
        }
    }
}

/// The windows in `of`, each with how deep it is, as they lie.
fn windows_in(of: HWND, depth: usize, out: &mut Vec<(usize, usize)>) {
    // SAFETY: live windows of this thread.
    let mut next = unsafe { GetWindow(of, GW_CHILD) };
    while !next.is_null() {
        out.push((depth, next as usize));
        windows_in(next, depth + 1, out);
        // SAFETY: as above.
        next = unsafe { GetWindow(next, GW_HWNDNEXT) };
    }
}

/// A screen reader passes through a container that says nothing of itself, to
/// what is in it, in its order: also through one that is a part of itself.
#[test]
fn a_screen_reader_passes_through_a_plain_container_short_or_long() {
    for (height, scrolls) in [(300, [0, 100]), (60_000, [0, 30_000])] {
        let window = Window::new("far content", Size::new(320, 400));
        let mut application = Application::new(Passed(height), window);
        // SAFETY: `application` is declared first, so it outlives the harness.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        for by in scrolls {
            let what = format!("{height} long, {by} further");
            scroll_page(&mut harness, by);
            let plain = harness.expect_control(WindowId::PRIMARY, "plain");
            assert_eq!(cut_box(plain).is_some(), height > 300, "{what}: a part of itself");
            let root = harness.expect_control(WindowId::PRIMARY, "window");
            let of = root as usize;
            let trees = super::uia_integration::with_client(&mut harness, move |automation| {
                let root = super::uia_integration::element(automation, of);
                // SAFETY: the three walkers every client has.
                let walkers = unsafe {
                    [
                        automation.ControlViewWalker(),
                        automation.ContentViewWalker(),
                        automation.RawViewWalker(),
                    ]
                };
                walkers.map(|walker| {
                    let mut all = Vec::new();
                    elements(&walker.expect("a walker"), &root, 0, &mut all);
                    all
                })
            });
            let [control, content, raw] = trees;
            for (view, stops) in [("controls", control), ("content", content)] {
                let stops: Vec<_> =
                    stops.iter().map(|(depth, _, name, ..)| (*depth, name.as_str())).collect();
                // Each next to the others: nothing says that there is anything
                // around it.
                let wanted = ["one", "two", "three", "four", "five"].map(|name| (0, name));
                assert_eq!(stops, wanted, "{what}: the {view} it stops at");
            }
            // All of it is there for who asks for it, as the windows lie.
            let mut windows = Vec::new();
            windows_in(root, 0, &mut windows);
            let told: Vec<_> = raw.iter().map(|(depth, window, ..)| (*depth, *window)).collect();
            assert_eq!(told, windows, "{what}: what is in what");
            for key in ["scroller", "plain", "inner", "filler"] {
                let hwnd = harness.expect_control(WindowId::PRIMARY, key);
                let (.., name, is, place) =
                    raw.iter().find(|element| element.1 == hwnd as usize).expect("an element");
                assert_eq!((name.as_str(), *is), ("", [false; 3]), "{what}: {key} is no stop");
                // One that is no part of itself is where its window is.
                if cut_box(hwnd).is_none() {
                    let at = window_rect(hwnd).expect("its window's place");
                    let at = [at.left, at.top, at.right, at.bottom];
                    assert_eq!(*place, at, "{what}: where {key} is");
                }
            }
        }
    }
}
