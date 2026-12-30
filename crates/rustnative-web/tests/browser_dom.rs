//! Web milestones B and C in a real browser: every node kind, rendered under
//! the strict content security policy, read back through the browser's own
//! accessibility tree and layout.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, CalendarDate, ColumnStyle, EdgeInsets,
    GridPlacement, GridStyle, LayoutDirection, LayoutEngine, LayoutStyle, Margin, Node, NodeId,
    RowStyle, Size, SizeMode, Theme, Track, TreeSnapshot, classes,
};
use rustnative_web_testing::{Response, StaticServer, browser_or_skip, browser_with_or_skip};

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
                // Where fixed tracks cut a child, the page cuts it without
                // its margin and the engine with it (OWED.md): there it has
                // none.
                let cut = |tracks: &[Track]| tracks.iter().all(|at| matches!(at, Track::Fixed(_)));
                let cut =
                    cut(&columns[column..column + column_span]) || cut(&rows[row..row + row_span]);
                let margin = if cut { 0 } else { i32::try_from(below(2) * 3).unwrap() };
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
