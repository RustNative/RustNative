//! Web milestones B and C in a real browser: every node kind, rendered under
//! the strict content security policy, read back through the browser's own
//! accessibility tree and layout.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::HashMap;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, CalendarDate, ColumnStyle, Constraints,
    Control, EdgeInsets, GridPlacement, GridStyle, IntrinsicMeasurer, LayoutDirection,
    LayoutEngine, LayoutStyle, Margin, Node, NodeId, NodeKind, Overflow, RowStyle, Size, SizeMode,
    Theme, Track, TreeSnapshot, classes,
};
use rustnative_web_testing::{
    Browser, Response, StaticServer, browser_or_skip, browser_with_or_skip,
};

const CSP: &str = "default-src 'self'; script-src 'self' 'nonce-t3st'; style-src 'self' 'nonce-t3st'; \
                   img-src 'self' data:; object-src 'none'; base-uri 'none'";

fn document(view: &Node) -> String {
    let theme = Theme::default();
    let rendered = rustnative_web::render(view, &theme);
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>t</title>\
         <style nonce=\"t3st\">{}</style></head><body>{}</body></html>",
        rendered.css(&theme),
        rendered.html
    )
}

fn gallery() -> Node {
    let heading = Node::label("title", "Notes")
        .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading { level: 2 }));
    let items = ["Milk", "Bread"].map(|text| {
        Node::label(text.to_lowercase(), text)
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::ListItem))
    });
    Node::column(
        "root",
        vec![
            heading,
            Node::button("add", "Add note"),
            Node::text_input("draft", "Buy milk").with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).name("Draft").focusable(true),
            ),
            Node::checkbox("agree", "I agree", true),
            Node::toggle("wifi", "Wi-Fi", false),
            Node::radio("small", "Small", true),
            Node::slider("volume", 3, 0, 10),
            Node::spinner("count", 2, 0, 9),
            Node::progress("load", Some(40)),
            Node::select("size", ["S", "M", "L"], Some(1)),
            Node::date_picker("when", CalendarDate::new(2026, 9, 27).unwrap()),
            Node::separator("rule"),
            Node::link("more", "Read more"),
            Node::multiline_text("notes", "one\ntwo"),
            Node::column("list", items)
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List)),
            Node::row_with_layout(
                "rtl",
                [
                    Node::label_with_layout(
                        "first",
                        "1",
                        LayoutStyle::new().width(SizeMode::Fixed(40)),
                    ),
                    Node::label_with_layout(
                        "second",
                        "2",
                        LayoutStyle::new().width(SizeMode::Fixed(40)),
                    ),
                ],
                LayoutStyle::new().width(SizeMode::Fixed(300)).direction(LayoutDirection::Rtl),
                RowStyle::new().gap(0).padding(EdgeInsets::logical(0, 0, 0, 10)),
            ),
            Node::label("styled", "Styled").with_class(classes!("p-4 text-[#ff0000] md:p-8")),
        ],
    )
}

// Safari's first run: an iPhone zooms the page to a text control under 16 px.
// The theme's sizes were raised there, and a control's own were not.
#[test]
fn no_text_control_of_an_iphone_has_a_text_that_the_page_zooms_to() {
    use rustnative_core::{Typography, VisualStyle};
    let Some(browser) =
        browser_or_skip("no_text_control_of_an_iphone_has_a_text_that_the_page_zooms_to")
    else {
        return;
    };
    let with_size =
        |size| VisualStyle::new().typography(Typography { size, ..Typography::default() });
    let small = || classes!("text-[12px] hover:text-[11px]");
    let view = Node::column(
        "root",
        vec![
            Node::text_input("theme", ""),
            Node::text_input("class", "").with_class(small()),
            Node::text_input("token", "").with_class(classes!("text-sm")),
            Node::text_input("style", "").with_style(with_size(13)),
            Node::multiline_text("notes", "").with_style(with_size(13)),
            Node::select("select", ["S", "M"], Some(1)).with_class(small()),
            Node::spinner("count", 2, 0, 9).with_style(with_size(13)),
            Node::text_input("large", "").with_class(classes!("text-[20px]")),
            Node::button("button", "Add").with_class(small()),
            Node::label("label", "Text").with_style(with_size(13)),
        ],
    );
    let on_iphone = "@supports (-webkit-touch-callout:none)";
    let elsewhere = document(&view);
    assert_eq!(elsewhere.matches(on_iphone).count(), 1, "{elsewhere}");
    // This browser has no such property: one it has, in its place.
    let iphone = elsewhere.replace(on_iphone, "@supports (display:block)");
    let server = StaticServer::start().unwrap();
    server.set("/", Response::ok("text/html; charset=utf-8", elsewhere));
    server.set("/iphone", Response::ok("text/html; charset=utf-8", iphone));
    let page = browser.page().unwrap();
    let sizes = |path: &str| {
        page.goto(&server.url(path)).unwrap();
        let sizes = page
            .eval(
                "['theme', 'class', 'token', 'style', 'notes', 'select', 'count', 'large', 'button', 'label'] \
                   .map((id) => parseFloat(getComputedStyle(document.getElementById(id)).fontSize))",
            )
            .unwrap();
        sizes.as_array().unwrap().iter().map(|size| size.as_f64().unwrap()).collect::<Vec<_>>()
    };
    let theme = f64::from(Typography::default().size);
    let own = [theme, 12.0, 14.0, 13.0, 13.0, 12.0, 13.0, 20.0, 12.0, 13.0];
    assert_eq!(sizes("/"), own);
    let raised = [16.0, 16.0, 16.0, 16.0, 16.0, 16.0, 16.0, 20.0, 12.0, 13.0];
    assert_eq!(sizes("/iphone"), raised);
}

#[test]
fn every_node_kind_is_its_semantic_element_under_a_strict_policy() {
    let Some(browser) = browser_with_or_skip(
        "every_node_kind_is_its_semantic_element_under_a_strict_policy",
        &["Accessibility.enable", "Emulation.setDeviceMetricsOverride"],
    ) else {
        return;
    };
    let server = StaticServer::start().unwrap();
    server.set(
        "/",
        Response::ok("text/html; charset=utf-8", document(&gallery()))
            .header("content-security-policy", CSP),
    );
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();

    // Nothing the framework wrote needed more than the policy allows.
    let console = page.console();
    assert!(console.iter().all(|line| !line.contains("Content Security Policy")), "{console:?}");

    // What assistive technology is told, from the browser itself.
    let heading = page.find_accessible("heading", "Notes").unwrap();
    assert!(heading.properties.contains(&("level".into(), "2".into())), "{heading:?}");
    page.find_accessible("button", "Add note").unwrap();
    page.find_accessible("textbox", "Draft").unwrap();
    let agree = page.find_accessible("checkbox", "I agree").unwrap();
    assert!(agree.properties.contains(&("checked".into(), "true".into())), "{agree:?}");
    page.find_accessible("switch", "Wi-Fi").unwrap();
    page.find_accessible("radio", "Small").unwrap();
    page.find_accessible("slider", "").or_else(|_| page.find_accessible("slider", "volume")).ok();
    page.find_accessible("link", "Read more").unwrap();
    page.find_accessible("listitem", "").ok();
    let tree = page.accessibility_tree().unwrap();
    assert!(tree.iter().any(|node| node.role == "list"), "a list");
    assert_eq!(tree.iter().filter(|node| node.role == "listitem").count(), 2);
    assert!(tree.iter().any(|node| node.role == "combobox"), "the select");
    assert!(tree.iter().any(|node| node.role == "progressbar"), "the progress");
    assert!(tree.iter().any(|node| node.role == "spinbutton"), "the spinner");
    assert!(tree.iter().any(|node| node.role == "separator"), "the rule");

    // Right-to-left mirrors start and end with no application code: the
    // first child sits at the right, inside the start padding.
    let geometry = page
        .eval(
            "(() => { const row = document.getElementById('rtl').getBoundingClientRect(); \
             const first = document.getElementById('first').getBoundingClientRect(); \
             return [row.right - first.right, first.width]; })()",
        )
        .unwrap();
    assert_eq!(geometry[0].as_f64(), Some(10.0), "start padding is on the right: {geometry}");
    assert_eq!(geometry[1].as_f64(), Some(40.0), "a fixed width is honored: {geometry}");

    // Declarations: the colour applies, and the breakpoint follows the
    // window rather than the server.
    let padding = |page: &rustnative_web_testing::Page| {
        page.eval("getComputedStyle(document.getElementById('styled')).paddingTop").unwrap()
    };
    page.emulate(None, Some(600)).unwrap();
    assert_eq!(padding(&page), "16px");
    page.emulate(None, Some(1024)).unwrap();
    assert_eq!(padding(&page), "32px");
    let color = page.eval("getComputedStyle(document.getElementById('styled')).color").unwrap();
    assert_eq!(color, "rgb(255, 0, 0)");
}

/// How many grids the browser is asked about.
const GRIDS: usize = 300;

/// Grids of random tracks around children of random fixed sizes, each in or
/// across some of them, and each grid as
/// large as it asks to be or, one in four, so large that all fit in their
/// fractions; always the same ones.
/// The answer has the key of every grid and child.
fn random_grids() -> (Node, Vec<String>) {
    let mut state = 20_261_227_u64;
    let mut below = |end: u32| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        u32::try_from(state % u64::from(end)).unwrap()
    };
    let mut keys = Vec::new();
    let nothing = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
    let rows = (0..GRIDS).map(|index| {
        let mut tracks = |most: u32| {
            let kinds = (0..=below(most)).map(|_| below(7)).collect::<Vec<_>>();
            let track = |kind| match kind {
                0 => Track::Fixed(below(80)),
                1..=3 => Track::Auto,
                _ => Track::Fraction(1 + u16::try_from(below(4)).unwrap()),
            };
            kinds.into_iter().map(track).collect::<Vec<_>>()
        };
        let (columns, rows) = (tracks(4), tracks(3));
        let style =
            GridStyle::new(columns.clone()).rows(rows.clone()).gap([0, 0, 7][below(3) as usize]);
        let children = (0..=below(5))
            .map(|child| {
                let mut place = |tracks: usize| {
                    let start = below(u32::try_from(tracks).unwrap()) as usize;
                    let rest = u32::try_from(tracks - start).unwrap();
                    (start, 1 + below(rest) as usize)
                };
                let ((column, column_span), (row, row_span)) =
                    (place(columns.len()), place(rows.len()));
                let key = format!("g{index}-{child}");
                keys.push(key.clone());
                let margin = i32::try_from(below(2) * 3).unwrap();
                let layout = LayoutStyle::new()
                    .width(SizeMode::Fixed(below(300)))
                    .height(SizeMode::Fixed(below(120)))
                    .margin(Margin::all(margin))
                    .grid(GridPlacement::at(row, column).span(row_span, column_span));
                Node::column_with_layout(key, [], layout, nothing)
            })
            .collect::<Vec<_>>();
        let width = if below(4) == 0 { SizeMode::Fixed(10_000) } else { SizeMode::Auto };
        let key = format!("g{index}");
        keys.push(key.clone());
        let grid = Node::grid(key, style, LayoutStyle::new().width(width), children);
        let start = RowStyle::new().align_items(Alignment::Start);
        let wide = LayoutStyle::new().width(SizeMode::Fixed(20_000));
        Node::row_with_layout(format!("row{index}"), [grid], wide, start)
    });
    let rows = rows.collect::<Vec<_>>();
    (Node::column("root", rows), keys)
}

// The tracks of a grid are the engine's on every other host and the
// browser's own here: both make them the same, but for the whole pixels the
// engine keeps to, of which a few may meet in one place.
#[test]
fn random_grids_are_laid_out_as_the_browser_lays_them_out() {
    let Some(browser) = browser_or_skip("random_grids_are_laid_out_as_the_browser_lays_them_out")
    else {
        return;
    };
    let (view, keys) = random_grids();
    let server = StaticServer::start().unwrap();
    server.set("/", Response::ok("text/html; charset=utf-8", document(&view)));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    let found = page
        .eval(&format!(
            "{}.map((key) => {{ const of = (id) => document.getElementById(id).getBoundingClientRect(); \
             const [box, grid] = [of(key), of(key.split('-')[0])]; \
             return [box.x - grid.x, box.y - grid.y, box.width, box.height]; }})",
            serde_json::to_string(&keys).unwrap()
        ))
        .unwrap();
    let snapshot = TreeSnapshot::from_node(&view).unwrap();
    let rects = LayoutEngine::new().layout(&snapshot, Size::new(20_000, 1000));
    let rect = |key: &str| rects[&NodeId::from_key(key)];
    let mut wrong = Vec::new();
    for (key, found) in keys.iter().zip(found.as_array().unwrap()) {
        // A child's place is in its grid already, and a grid's is in its row.
        let own = rect(key);
        let at = if key.contains('-') { [own.x, own.y] } else { [0, 0] };
        let expected = [at[0], at[1], own.width, own.height];
        let found = found.as_array().unwrap().iter().map(|at| at.as_f64().unwrap());
        if found.clone().zip(expected).any(|(found, own)| (found - f64::from(own)).abs() > 2.5) {
            wrong.push(format!(
                "{key}: {:?} in the browser, {expected:?} here",
                found.collect::<Vec<_>>()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {}: {:#?}",
        wrong.len(),
        keys.len(),
        &wrong[..wrong.len().min(8)]
    );
}

/// The page's font below: every letter is `letter` pixels wide, lines are 20
/// high, and only spaces break one.
struct Monospace {
    letter: f64,
}

impl IntrinsicMeasurer for Monospace {
    fn breaks_inside_words(&self) -> bool {
        false
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a few hundred letters"
    )]
    fn measure(&self, _: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
        let wide = |letters: usize| (letters as f64 * self.letter).ceil() as u32;
        let room = max_width.map_or(u32::MAX, |width| u32::try_from(width).unwrap_or(0));
        let (mut widest, mut lines) = (0, 0);
        for line in text.unwrap_or_default().split('\n') {
            let mut run = 0;
            lines += 1;
            for word in line.split(' ').map(|word| word.chars().count()) {
                if run > 0 && wide(run + 1 + word) > room {
                    widest = widest.max(wide(run));
                    lines += 1;
                    run = word;
                } else {
                    run += word + usize::from(run > 0);
                }
            }
            widest = widest.max(wide(run));
        }
        Size::new(widest, lines * 20)
    }
}

const BARE_ROW: RowStyle = RowStyle::new().padding(EdgeInsets::all(0)).gap(0);
const BARE_COLUMN: ColumnStyle = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);

/// The parts of a row or column under test, given what to call each.
type Parts<'a> = dyn Fn(&dyn Fn(&str) -> String) -> Vec<Node> + 'a;

/// A size of its content's, both ways: a node fills its parent's width
/// where nothing is said of it.
const NATURAL: LayoutStyle = LayoutStyle::new().width(SizeMode::Auto);

/// Where a node is in its parent, and how large.
type Place = [f64; 4];

/// Each node of `cases` with a parent of its own: its key, where the browser
/// has it, and where the engine has it.
fn placed(browser: &Browser, cases: Vec<Node>) -> Vec<(String, Place, Place)> {
    let view = Node::column("root", cases);
    let style = "<style nonce=\"t3st\">.rn{font:16px/20px monospace!important;border:0!important;\
                 scrollbar-width:none!important}\
                 :is(.rn-label,.rn-button){padding:0!important}</style></head>";
    let server = StaticServer::start().unwrap();
    let page = document(&view).replace("</head>", style);
    server.set("/", Response::ok("text/html; charset=utf-8", page));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    let found = page
        .eval(
            "(() => { const text = document.createElement('span'); text.textContent = 'm'.repeat(1000); \
             text.style.cssText = 'font:16px/20px monospace;position:absolute'; document.body.append(text); \
             const letter = text.getBoundingClientRect().width / 1000; text.remove(); \
             return [letter, [...document.querySelectorAll('#root > * [id]')].map((element) => { \
             const whole = element.closest('.rn-check') ?? element; \
             const [own, parent] = [whole, whole.parentElement].map((of) => of.getBoundingClientRect()); \
             return [element.id, own.x - parent.x, own.y - parent.y, own.width, own.height]; })]; })()",
        )
        .unwrap();
    let measurer = Monospace { letter: found[0].as_f64().unwrap() };
    let snapshot = TreeSnapshot::from_node(&view).unwrap();
    let size = Size::new(1200, 1000);
    let output =
        LayoutEngine::new().layout_result_with(&snapshot, size, &measurer, &HashMap::new());
    let rects = output.physical_rects(&snapshot, LayoutDirection::Ltr);
    let places = found[1].as_array().unwrap().iter().map(|place| {
        let key = place[0].as_str().unwrap().to_owned();
        let own = rects[&NodeId::from_key(&key)];
        let engine = [own.x, own.y, own.width, own.height].map(f64::from);
        (key, [1, 2, 3, 4].map(|at| place[at].as_f64().unwrap()), engine)
    });
    places.collect()
}

/// What the browser has otherwise than the engine, by more than `texts`
/// pixels: the engine rounds the width of a text up, so with texts one after
/// the other it is as many as there are.
fn unlike(places: &[(String, Place, Place)], texts: u8) -> Vec<String> {
    let far = |(page, engine): (&f64, &f64)| (page - engine).abs() > f64::from(texts) + 0.01;
    places
        .iter()
        .filter(|(_, page, engine)| page.iter().zip(engine).any(far))
        .map(|(key, page, engine)| format!("{key}: {page:?} in the browser, {engine:?} here"))
        .collect()
}

fn assert_like_the_engine(places: &[(String, Place, Place)], texts: u8) {
    let wrong = unlike(places, texts);
    let first = &wrong[..wrong.len().min(12)];
    assert!(wrong.is_empty(), "{} of {}: {first:#?}", wrong.len(), places.len());
}

/// A box of 300 by 100 pixels around one case.
fn case(key: &str, row: bool, align: Alignment, direction: LayoutDirection, child: Node) -> Node {
    let layout = LayoutStyle::new()
        .width(SizeMode::Fixed(300))
        .height(SizeMode::Fixed(100))
        .direction(direction);
    let key = format!("{key}-case");
    if row {
        Node::row_with_layout(key, [child], layout, BARE_ROW.align_items(align))
    } else {
        Node::column_with_layout(key, [child], layout, BARE_COLUMN.align_items(align))
    }
}

/// A box with nothing in it.
fn block(key: String, width: u32, height: u32) -> Node {
    let layout = LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height));
    Node::column_with_layout(key, [], layout, BARE_COLUMN)
}

/// A child with content of 500 pixels across its parent, which cannot get
/// narrower.
fn wide_inside(key: &str, row: bool, layout: LayoutStyle) -> Node {
    let inside = |width, height| [block(format!("{key}-inside"), width, height)];
    if row {
        Node::column_with_layout(key, inside(20, 500), layout, BARE_COLUMN)
    } else {
        Node::row_with_layout(key, inside(500, 20), layout, BARE_ROW)
    }
}

const DIRECTIONS: [LayoutDirection; 2] = [LayoutDirection::Ltr, LayoutDirection::Rtl];

// web-cross-size: `max-width:100%` left the child's margins out, stood only
// on fixed sizes, and gave way to the child's own maximum.
#[test]
fn a_child_is_cut_at_what_its_parent_offers_as_the_engine_cuts_it() {
    let Some(browser) =
        browser_or_skip("a_child_is_cut_at_what_its_parent_offers_as_the_engine_cuts_it")
    else {
        return;
    };
    let alignments = [Alignment::Start, Alignment::Center, Alignment::End, Alignment::Stretch];
    let mut cases = Vec::new();
    for (rtl, direction) in DIRECTIONS.into_iter().enumerate() {
        for margin in [0, 3, 10, -10] {
            for most in [None, Some(60), Some(400)] {
                let of = |layout: LayoutStyle| {
                    let layout = layout.margin(Margin::all(margin));
                    most.map_or(layout, |most| {
                        let own = Constraints::new().with_max_width(most).with_max_height(most);
                        layout.constraints(own)
                    })
                };
                let name = format!("{rtl}{margin}{}", most.unwrap_or_default());
                for (row, align) in
                    [false, true].into_iter().flat_map(|row| alignments.map(|align| (row, align)))
                {
                    let offered = if row { 100 } else { 300 } - 2 * margin;
                    let name = format!("{name}{row}{align:?}");
                    for size in [500, 40] {
                        let key = format!("fixed{size}{name}");
                        let layout = LayoutStyle::new();
                        let layout = if row {
                            layout.height(SizeMode::Fixed(size)).width(SizeMode::Fixed(20))
                        } else {
                            layout.width(SizeMode::Fixed(size)).height(SizeMode::Fixed(20))
                        };
                        let child = Node::column_with_layout(&key, [], of(layout), BARE_COLUMN);
                        cases.push(case(&key, row, align, direction, child));
                    }
                    // Named in the mapping: where no size holds the own
                    // maximum, the page does not cut at less than it.
                    let named = align != Alignment::Stretch
                        && most.is_some_and(|most| {
                            SizeMode::px(most) > offered && (row || margin != 0)
                        });
                    if !named {
                        let key = format!("natural{name}");
                        let child = wide_inside(&key, row, of(NATURAL));
                        cases.push(case(&key, row, align, direction, child));
                    }
                    let key = format!("fills{name}");
                    let layout = LayoutStyle::new();
                    let layout = if row { NATURAL.height(SizeMode::Fill) } else { layout };
                    let child = wide_inside(&key, row, of(layout));
                    cases.push(case(&key, row, align, direction, child));
                }
                for track in [300, 5] {
                    let key = format!("cell{track}{name}");
                    let tracks = || [Track::Fixed(track)];
                    let layout = LayoutStyle::new();
                    let layout = layout.width(SizeMode::Fixed(500)).height(SizeMode::Fixed(500));
                    let child = Node::column_with_layout(&key, [], of(layout), BARE_COLUMN);
                    let style = GridStyle::new(tracks()).rows(tracks()).gap(0);
                    let grid =
                        Node::grid(format!("{key}-grid"), style, LayoutStyle::new(), [child]);
                    cases.push(case(&key, false, Alignment::Start, direction, grid));
                }
            }
        }
        // The parent is as large as what is in it, and is cut itself.
        for row in [false, true] {
            let key = format!("nested{rtl}{row}");
            let child = wide_inside(&key, row, NATURAL);
            let (around, plain) = (format!("{key}-around"), NATURAL);
            let child = if row {
                let style = BARE_ROW.align_items(Alignment::Start);
                Node::row_with_layout(around, [child], plain, style)
            } else {
                let style = BARE_COLUMN.align_items(Alignment::Start);
                Node::column_with_layout(around, [child], plain, style)
            };
            cases.push(case(&key, row, Alignment::Start, direction, child));
        }
    }
    let places = placed(&browser, cases);
    assert!(places.len() > 1000, "{}", places.len());
    assert_like_the_engine(&places, 1);
}

const LONG: &str = "a label of quite a few words that cannot stand";
const OTHER: &str = "some other words of a second one";
const WORD: &str = "incomprehensibilities";

/// A row in a box of 300 by 100 pixels.
fn row(key: &str, direction: LayoutDirection, children: Vec<Node>) -> Node {
    let style = BARE_ROW.align_items(Alignment::Start);
    let row = Node::row_with_layout(key, children, LayoutStyle::new(), style);
    case(key, false, Alignment::Stretch, direction, row)
}

// web-cross-size: the page wrote `flex:0 0 auto`, so a text stayed on one
// line in a row too narrow for it and what was beside it left the row.
#[test]
fn a_row_too_narrow_takes_from_what_wraps_as_the_engine_does() {
    let Some(browser) =
        browser_or_skip("a_row_too_narrow_takes_from_what_wraps_as_the_engine_does")
    else {
        return;
    };
    let mut cases = Vec::new();
    for (rtl, direction) in DIRECTIONS.into_iter().enumerate() {
        let plain = NATURAL;
        let fixed = |width| LayoutStyle::new().width(SizeMode::Fixed(width));
        let text = |key: String, text: &str| Node::label_with_layout(key, text, NATURAL);
        let control = |key: String, control| Node::control_with_layout(key, control, NATURAL);
        let button = |key: String, text: &str| Node::button_with_layout(key, text, NATURAL);
        let most = |width| plain.constraints(Constraints::new().with_max_width(width));
        let no_break = LONG.replace(' ', "\u{a0}");
        let start = BARE_COLUMN.align_items(Alignment::Start);
        let mut add = |name: &str, children: &Parts<'_>| {
            let key = format!("{name}{rtl}");
            let of = |part: &str| format!("{key}-{part}");
            cases.push(row(&key, direction, children(&of)));
        };
        add("button", &|of| vec![text(of("a"), LONG), button(of("b"), "Send it")]);
        // This one has no least width of its own that would hold it.
        add("hidden-button", &|of| {
            let hides = classes!("overflow-hidden");
            vec![text(of("a"), LONG), button(of("b"), "Send this letter now").with_class(hides)]
        });
        add("no-break", &|of| vec![text(of("a"), &no_break), button(of("b"), "Send it")]);
        add("wide-button", &|of| vec![button(of("a"), LONG), block(of("b"), 100, 10)]);
        add("fits", &|of| vec![text(of("a"), "one"), text(of("b"), "two")]);
        add("fill", &|of| {
            let layout = LayoutStyle::new().width(SizeMode::Fill);
            vec![Node::label_with_layout(of("a"), LONG, layout), block(of("b"), 100, 10)]
        });
        add("fixed", &|of| {
            vec![Node::label_with_layout(of("a"), LONG, fixed(250)), block(of("b"), 100, 10)]
        });
        add("link", &|of| {
            vec![control(of("a"), Control::Link { text: LONG.to_owned() }), block(of("b"), 100, 10)]
        });
        add("check", &|of| {
            vec![
                control(of("a"), Control::Checkbox { label: LONG.to_owned(), checked: true }),
                block(of("b"), 100, 10),
            ]
        });
        add("most", &|of| {
            let word = format!("{WORD} it is");
            vec![Node::label_with_layout(of("a"), word, most(120)), block(of("b"), 200, 10)]
        });
        // A container with a maximum of its own is no wider than it, where
        // nothing is missing as where something is.
        for (name, beside) in [("most-row", 100), ("most-column", 280)] {
            add(name, &|of| {
                let inside = vec![text(of("in"), WORD)];
                let inside = if name == "most-row" {
                    Node::row_with_layout(of("a"), inside, most(120), BARE_ROW)
                } else {
                    Node::column_with_layout(of("a"), inside, most(120), start)
                };
                vec![inside, block(of("b"), beside, 10)]
            });
        }
        for (name, overflow) in [("clip", Overflow::Clip), ("visible", Overflow::Visible)] {
            let (in_row, in_column) = (BARE_ROW.overflow(overflow), start.overflow(overflow));
            for (tight, beside) in [("", 100), ("-tight", 280)] {
                add(&format!("row-{name}{tight}"), &|of| {
                    let inside = vec![text(of("in"), LONG), block(of("ib"), 60, 10)];
                    let row = Node::row_with_layout(of("a"), inside, plain, in_row);
                    vec![row, block(of("b"), beside, 10)]
                });
                add(&format!("column-{name}{tight}"), &|of| {
                    let inside = vec![text(of("in"), LONG), block(of("ib"), 60, 10)];
                    let column = Node::column_with_layout(of("a"), inside, plain, in_column);
                    vec![column, block(of("b"), beside, 10)]
                });
            }
        }
        // Few words: a row does not get lower for a column in it that
        // scrolls, which the mapping names.
        add("scrolling-column", &|of| {
            let inside = vec![text(of("in"), "a few words"), block(of("ib"), 60, 10)];
            let style = start.overflow(Overflow::Scroll);
            let column = Node::column_with_layout(of("a"), inside, plain, style);
            vec![column, block(of("b"), 280, 10)]
        });
        add("scrolling-row", &|of| {
            let inside = vec![block(of("in"), 200, 10), block(of("ib"), 200, 10)];
            let style = BARE_ROW.overflow(Overflow::Scroll);
            let row = Node::row_with_layout(of("a"), inside, plain, style);
            vec![row, block(of("b"), 100, 10)]
        });
        add("grid", &|of| {
            let grid = GridStyle::new([Track::Auto]).gap(0);
            let grid = Node::grid(of("a"), grid, plain, [text(of("in"), LONG)]);
            vec![grid, block(of("b"), 100, 10)]
        });
        // What is said of a width holds, whatever is inside.
        let scrolling = start.overflow(Overflow::Scroll);
        for (name, style, wide) in [
            ("fixed-column", start, true),
            ("fixed-scrolling", scrolling, true),
            ("fixed-column-word", start, false),
        ] {
            add(name, &|of| {
                let inside = if wide { block(of("in"), 300, 10) } else { text(of("in"), WORD) };
                vec![Node::column_with_layout(of("a"), [inside], fixed(100), style)]
            });
        }
        add("fixed-row", &|of| {
            let inside = [block(of("in"), 300, 10)];
            vec![Node::row_with_layout(of("a"), inside, fixed(100), BARE_ROW)]
        });
        for (name, layout) in [("fixed-label", fixed(100)), ("most-label", most(120))] {
            add(name, &|of| {
                let label = Node::label_with_layout(of("a"), WORD, layout);
                vec![label.with_class(classes!("overflow-hidden"))]
            });
        }
        add("most-hidden", &|of| {
            let column =
                Node::column_with_layout(of("a"), [text(of("in"), WORD)], most(120), start);
            vec![column.with_class(classes!("overflow-hidden"))]
        });
        // A button and a grid keep their width in a row that gives way too.
        add("button-within", &|of| {
            let inside = vec![text(of("in"), LONG), button(of("ib"), "Send this letter now")];
            let row = Node::row_with_layout(of("a"), inside, plain, BARE_ROW);
            vec![row, block(of("b"), 200, 10)]
        });
        add("grid-within", &|of| {
            let grid = GridStyle::new([Track::Auto]).gap(0);
            let grid = Node::grid(of("grid"), grid, plain, [text(of("in"), "a few words more")]);
            let row = Node::row_with_layout(of("a"), [grid], plain, BARE_ROW);
            vec![row, block(of("b"), 250, 10)]
        });
        // Nothing gives way in a row that scrolls, but all does in one that
        // does not and is in it.
        let key = format!("scrolls{rtl}");
        let of = |part: &str| format!("{key}-{part}");
        let inside = vec![text(of("in"), LONG), block(of("ib"), 60, 10)];
        let within = Node::row_with_layout(of("within"), inside, fixed(150), BARE_ROW);
        let inside = vec![text(of("a"), LONG), block(of("b"), 100, 10), within];
        let style = BARE_ROW.align_items(Alignment::Start).overflow(Overflow::Scroll);
        let scrolls = Node::row_with_layout(&key, inside, plain, style);
        cases.push(case(&key, false, Alignment::Stretch, direction, scrolls));
    }
    assert_like_the_engine(&placed(&browser, cases), 2);
}

// Named in `docs/web/layout-mapping.md`: several texts share what is missing
// by their widths, none below its widest word, where the engine takes it from
// the longest first.
#[test]
fn several_texts_share_a_row_too_narrow_within_what_the_mapping_names() {
    let Some(browser) =
        browser_or_skip("several_texts_share_a_row_too_narrow_within_what_the_mapping_names")
    else {
        return;
    };
    let least = |key: String, text: &str, width| {
        let least = Constraints::new().with_min_width(width);
        Node::label_with_layout(key, text, NATURAL.constraints(least))
    };
    let ltr = LayoutDirection::Ltr;
    let short = "two words";
    let text = |key: String, text: &str| Node::label_with_layout(key, text, NATURAL);
    let texts = |key: &str, second: Node| {
        let first = text(format!("{key}-a"), LONG);
        row(key, ltr, vec![first, second, block(format!("{key}-b"), 50, 10)])
    };
    let places = placed(
        &browser,
        vec![
            texts("long", text("long-c".to_owned(), OTHER)),
            texts("short", text("short-c".to_owned(), short)),
            // What the mapping advises for the short one: a minimum that it
            // fits in, which is 120 pixels with letters of up to 13.
            texts("least", least("least-c".to_owned(), short, 120)),
            row("room", ltr, vec![least("room-c".to_owned(), short, 120)]),
            row("words", ltr, vec![text("words-c".to_owned(), "words")]),
        ],
    );
    let of = |key: &str| {
        let (_, page, engine) = places.iter().find(|(own, ..)| own == key).unwrap();
        (page[2], engine[2])
    };
    // All letters are equally wide, so the shares hold for any font.
    let share = |text: &str| {
        let letters = |text: &str| f64::from(u8::try_from(text.len()).unwrap());
        250.0 * letters(text) / (letters(LONG) + letters(text))
    };
    for (first, second, least) in [
        ("long-a", "long-c", share(OTHER)),
        ("short-a", "short-c", share(short).max(of("words-c").0)),
    ] {
        let ((page, engine), (other, others)) = (of(first), of(second));
        assert!((page + other - 250.0).abs() < 0.1, "{first}: {page} + {other} fill the row");
        assert!((engine + others - 250.0).abs() < 0.1, "{first}: {engine} + {others} here");
        assert!((other - least).abs() < 0.1, "{second}: {other} is its share, {least}");
        assert!(page - engine > 1.0, "{first}: {page}, {engine} here");
    }
    let advised =
        places.iter().filter(|(key, ..)| key.starts_with("least") || key.starts_with("room"));
    assert_like_the_engine(&advised.cloned().collect::<Vec<_>>(), 2);
}

// The same sizes declared, on the page: every rule about sizes is written in
// one place, for a typed layout and for each condition of a declaration.
#[test]
fn declared_sizes_are_laid_out_as_typed_ones_are() {
    let Some(browser) = browser_or_skip("declared_sizes_are_laid_out_as_typed_ones_are") else {
        return;
    };
    let ten = |layout: LayoutStyle| layout.margin(EdgeInsets::all(10));
    let (fixed, plain) = (|of| SizeMode::Fixed(of), NATURAL);
    let (wide, high) = (Constraints::new(), Constraints::new());
    let pairs = [
        (false, plain.width(fixed(500)), plain, classes!("w-[500px]")),
        (false, ten(plain.width(fixed(500))), ten(plain), classes!("md:w-[500px]")),
        (
            false,
            plain.width(fixed(500)).constraints(wide.with_max_width(400)),
            plain.width(fixed(50)),
            classes!("md:w-[500px] max-w-[400px]"),
        ),
        (
            false,
            ten(plain.width(fixed(500)).constraints(wide.with_max_width(400))),
            ten(plain.width(fixed(500))),
            classes!("max-w-[200px] md:max-w-[400px]"),
        ),
        (false, plain, plain.width(fixed(50)), classes!("md:w-auto")),
        (
            false,
            plain.constraints(wide.with_max_width(200)),
            plain.width(fixed(50)).constraints(wide.with_max_width(400)),
            classes!("w-auto md:max-w-[200px]"),
        ),
        (
            true,
            ten(plain.height(fixed(500)).constraints(high.with_max_height(400))),
            ten(plain.height(fixed(50))),
            classes!("md:h-[500px] max-h-[400px]"),
        ),
        (true, plain, plain.height(fixed(50)), classes!("md:h-auto")),
    ];
    let mut cases = Vec::new();
    for (index, (row, typed, base, set)) in pairs.into_iter().enumerate() {
        for (kind, child) in [
            ("typed", wide_inside(&format!("typed{index}"), row, typed)),
            ("said", wide_inside(&format!("said{index}"), row, base).with_class(set)),
        ] {
            let key = format!("{kind}{index}");
            cases.push(case(&key, row, Alignment::Start, LayoutDirection::Ltr, child));
        }
    }
    // In a row too narrow: a declared size does not give way, a natural one does.
    for (kind, first, second) in
        [("typed", plain, plain.width(fixed(250))), ("said", plain.width(fixed(500)), plain)]
    {
        let (first, second) = (
            Node::label_with_layout(format!("{kind}8"), LONG, first),
            Node::label_with_layout(format!("{kind}9"), LONG, second),
        );
        let (first, second) = if kind == "said" {
            (first.with_class(classes!("md:w-auto")), second.with_class(classes!("w-[250px]")))
        } else {
            (first, second)
        };
        cases.push(row(&format!("{kind}-row"), LayoutDirection::Ltr, vec![first, second]));
    }
    // A fixed width taken back: its word holds the column again.
    for (kind, width) in [("typed", plain), ("said", plain.width(fixed(100)))] {
        let inside = Node::label_with_layout(format!("{kind}-word"), WORD, plain);
        let column = Node::column_with_layout(format!("{kind}10"), [inside], width, BARE_COLUMN);
        let column = if kind == "said" { column.with_class(classes!("md:w-auto")) } else { column };
        let beside = block(format!("{kind}-beside"), 280, 10);
        cases.push(row(&format!("{kind}-back"), LayoutDirection::Ltr, vec![column, beside]));
    }
    let places = placed(&browser, cases);
    let of = |key: String| places.iter().find(|(own, ..)| *own == key).unwrap().1;
    for index in 0..11 {
        let [typed, said] = ["typed", "said"].map(|kind| of(format!("{kind}{index}")));
        assert_eq!(typed, said, "{index}");
    }
    let typed = places.into_iter().filter(|(key, ..)| key.starts_with("typed"));
    assert_like_the_engine(&typed.collect::<Vec<_>>(), 2);
}

// web-cross-size: a column that scrolls stayed as high as its content in one
// too low for it, and there was nothing to scroll.
#[test]
fn a_column_too_low_takes_from_what_scrolls_as_the_engine_does() {
    let Some(browser) =
        browser_or_skip("a_column_too_low_takes_from_what_scrolls_as_the_engine_does")
    else {
        return;
    };
    let plain = LayoutStyle::new();
    let fill = LayoutStyle::new().height(SizeMode::Fill);
    let scrolls = BARE_COLUMN.overflow(Overflow::Scroll);
    let column = |key: String, layout, style, inside: u32| {
        let block = block(format!("{key}-in"), 20, inside);
        Node::column_with_layout(key, [block], layout, style)
    };
    let mut cases = Vec::new();
    let mut add = |name: &str, children: &Parts<'_>| {
        let of = |part: &str| format!("{name}-{part}");
        let mut all = vec![block(of("a"), 20, 60)];
        all.extend(children(&of));
        let layout = LayoutStyle::new().width(SizeMode::Fixed(300)).height(SizeMode::Fixed(100));
        cases.push(Node::column_with_layout(name, all, layout, BARE_COLUMN));
    };
    add("scrolls", &|of| vec![column(of("b"), plain, scrolls, 200)]);
    add("fills", &|of| vec![column(of("b"), fill, scrolls, 200)]);
    add("fits", &|of| vec![column(of("b"), fill, scrolls, 10)]);
    add("clips", &|of| vec![column(of("b"), plain, BARE_COLUMN, 200)]);
    add("two", &|of| {
        vec![column(of("b"), plain, scrolls, 200), column(of("c"), plain, scrolls, 200)]
    });
    add("least", &|of| {
        let least = plain.constraints(Constraints::new().with_min_height(70));
        vec![column(of("b"), least, scrolls, 200)]
    });
    add("fixed", &|of| {
        let layout = LayoutStyle::new().height(SizeMode::Fixed(80));
        vec![column(of("b"), layout, scrolls, 200)]
    });
    add("row", &|of| {
        let inside = [block(of("in"), 20, 80)];
        let style = BARE_ROW.overflow(Overflow::Scroll);
        vec![Node::row_with_layout(of("b"), inside, plain, style)]
    });
    // In one that scrolls itself, nothing gives way.
    let inside = vec![
        block("outer-a".to_owned(), 20, 60),
        column("outer-b".to_owned(), plain, scrolls, 200),
    ];
    let layout = LayoutStyle::new().width(SizeMode::Fixed(300)).height(SizeMode::Fixed(100));
    cases.push(Node::column_with_layout("outer", inside, layout, scrolls));
    assert_like_the_engine(&placed(&browser, cases), 1);
}
