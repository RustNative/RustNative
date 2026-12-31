//! One definition, two realizations, one test: the runtime's JavaScript
//! realizer (`rn.realize`) and the Rust one (`dom::Realizer`) must produce
//! the same elements and the same rules for the same nodes; the runtime's
//! hash, number formatting, and string functions must agree with Rust's.
//! Runs the runtime in Node.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::approx_constant,
    clippy::cast_possible_truncation,
    reason = "formatting cases chosen for their digits; a failed expectation in an integration test is the test failing"
)]

use std::path::PathBuf;
use std::process::Command;

use rustnative_conformance::suites::read_only::{Kind, Value::Choice};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, CalendarDate, Color, ColumnStyle, Constraints,
    ControlState, Cursor, DrawList, EdgeInsets, GridPlacement, GridStyle, HttpRequest, ItemExtent,
    LayoutDirection, LayoutStyle, Margin, Method, Node, Paint, RectF, RowStyle, SizeMode, Track,
    Typography, VirtualListStyle, VisualStyle, classes,
};
use rustnative_web::css::StyleSheet;
use rustnative_web::dom::Realizer;
use serde_json::{Value, json};

/// A grid whose children are placed at, and span, every size of number.
fn far_grid<const N: usize>(columns: [Track; N]) -> Node {
    let numbers = [0, 1, 2, 3, 9_998, 9_999, 10_000, usize::MAX];
    let children = numbers.iter().flat_map(|&at| {
        numbers.iter().map(move |&span| {
            let placement =
                GridPlacement { row: at, column: at, row_span: span, column_span: span };
            let layout = LayoutStyle::new().grid(placement);
            Node::label_with_layout(format!("{at}-{span}"), "x", layout)
        })
    });
    let style = GridStyle::new(columns);
    Node::grid("far-grid", style, LayoutStyle::new(), children.collect::<Vec<_>>())
}

/// L1-F1: typed state styles before the rules of one set and of two.
fn stated() -> Node {
    let one = Node::label("stated", "s")
        .with_state_style(ControlState::Hovered, VisualStyle::new().border_radius(1))
        .with_state_style(ControlState::Disabled, VisualStyle::new().border_radius(2))
        .with_class(classes!("rounded-sm hover:rounded-lg"));
    let two = Node::label("stated-twice", "s")
        .with_style(VisualStyle::new().border_radius(3))
        .with_state_style(ControlState::Pressed, VisualStyle::new().border_radius(1))
        .with_class(classes!("rounded-sm"))
        .with_class(classes!("md:rounded-lg w-20"));
    Node::column("states", [one, two])
}

/// Lists with rows kept from elsewhere: each where it is, or at an end of
/// what an element holds.
fn kept_lists() -> [Node; 3] {
    [
        Node::virtual_list_with_layout(
            "kept-vlist",
            VirtualListStyle::new(100, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            [0, 40, 41, 42, 99].map(|index| {
                Node::label(format!("kept-{index}"), format!("Item {index}")).with_item_index(index)
            }),
        ),
        Node::virtual_list_with_layout(
            "held-vlist",
            VirtualListStyle::new(200_000_000, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            [0, 1, 149_990_000, 150_000_000, 150_000_001, 150_000_002, 199_999_999].map(|index| {
                Node::label(format!("held-{index}"), format!("Item {index}")).with_item_index(index)
            }),
        ),
        Node::virtual_list_with_layout(
            "none-vlist",
            VirtualListStyle::new(100, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            [],
        ),
    ]
}

fn in_family(key: &str, family: &str) -> Node {
    let typography = Typography { family: family.into(), size: 18, weight: 400 };
    Node::label(key, "a").with_style(VisualStyle::new().typography(typography))
}

/// Past `i32::MAX` both sides saturate (`SizeMode::px`).
fn huge() -> Node {
    let size = SizeMode::Fixed(u32::MAX);
    Node::label_with_layout("huge", "Huge", LayoutStyle::new().width(size).height(size))
        .with_style(VisualStyle::new().padding(EdgeInsets::all(u32::MAX)))
}

/// As [`huge`], a gap.
fn far_apart() -> Node {
    let style = RowStyle::new().gap(u32::MAX);
    Node::row_with_layout("far-apart", [Node::label("far", "Far")], LayoutStyle::new(), style)
}

/// Every kind of size with every alignment, with and without maxima of its
/// own, typed and declared, in every container.
fn every_size() -> Vec<Node> {
    use rustnative_core::{Alignment, Overflow};
    let alignments = [Alignment::Start, Alignment::Center, Alignment::End, Alignment::Stretch];
    let declared = [
        None,
        Some(classes!("w-[500px] max-w-[400px] md:h-auto md:max-h-[90px] dark:w-full")),
        Some(classes!("md:w-auto h-[70px] self-end dark:max-w-32 overflow-scroll")),
        Some(classes!("md:overflow-hidden overflow-visible h-full")),
    ];
    let children = |of: &str| {
        let mut children = Vec::new();
        for (index, own) in [None].into_iter().chain(alignments.map(Some)).enumerate() {
            for (size, mode) in
                [SizeMode::Auto, SizeMode::Fill, SizeMode::Fixed(500)].into_iter().enumerate()
            {
                for (max, declared) in declared.into_iter().enumerate() {
                    let mut layout = LayoutStyle::new().width(mode).height(mode);
                    if let Some(own) = own {
                        layout = layout.align_self(own);
                    }
                    if max % 2 == 1 {
                        let most = Constraints::new().with_max_width(200).with_max_height(80);
                        layout = layout.constraints(most);
                    }
                    let key = format!("{of}-{index}-{size}-{max}");
                    let style = RowStyle::new();
                    let node = Node::row_with_layout(key, [], layout, style);
                    children.push(match declared {
                        Some(set) => node.with_class(set),
                        None => node,
                    });
                }
            }
        }
        children
    };
    let mut out = vec![Node::grid(
        "cells",
        GridStyle::new([Track::Fixed(80), Track::Auto]),
        LayoutStyle::new(),
        children("cell"),
    )];
    for (index, align) in alignments.into_iter().enumerate() {
        for overflow in [Overflow::Visible, Overflow::Clip, Overflow::Scroll] {
            let (row, column) = (RowStyle::new(), ColumnStyle::new());
            let (row, column) = (row.align_items(align), column.align_items(align));
            let key = format!("in-{index}");
            let (plain, items) = (LayoutStyle::new(), children(&key));
            let style = row.overflow(overflow);
            out.push(Node::row_with_layout("row", items.clone(), plain, style));
            out.push(Node::column_with_layout("column", items, plain, column.overflow(overflow)));
        }
    }
    out
}

fn corpus() -> Vec<Node> {
    let item = |text: &str| {
        Node::label(text.to_lowercase(), text)
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::ListItem))
    };
    vec![
        Node::label("title", "Notes"),
        Node::label("pad", "Drag").with_input(
            rustnative_core::InputInterest::new()
                .pointer()
                .gesture_policy(rustnative_core::GesturePolicy::DeferToHost),
        ),
        Node::label("h", "Heading")
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading { level: 3 })),
        Node::label("deep", "Deep")
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading { level: 8 })),
        Node::button("go", "Go").disabled(true),
        Node::text_input("pin", "1234").masked(true),
        Node::column("code", [Node::label("marks", "••")])
            .with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).text_value("zq").focusable(true),
            )
            .masked(true),
        Node::text_input("name", "Ada")
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::TextInput).name("Name").focusable(true)),
        Node::tab_bar("tabs", ["One", "Two", "Three"], 1, LayoutStyle::new()),
        Node::checkbox("agree", "I agree", true),
        Node::toggle("wifi", "Wi-Fi", false),
        Node::radio("small", "Small", true),
        Node::row(
            "questions",
            ["first", "second"].map(|question| {
                Node::column(
                    question,
                    ["yes", "no"].map(|answer| {
                        Node::radio(format!("{question}-{answer}"), answer, answer == "no")
                    }),
                )
            }),
        ),
        Node::slider("volume", 3, 0, 10),
        Node::spinner("count", 2, 0, 9),
        Node::progress("load", Some(40)),
        Node::progress("busy", None),
        Node::select("size", ["S", "M", "L"], Some(1)),
        Node::select("none", ["A", "B"], None),
        Node::list_box("pick", ["x", "y", "z"], Some(0)),
        Node::date_picker("when", CalendarDate::new(2026, 9, 27).unwrap()),
        Node::separator("rule"),
        Node::link("more", "Read more"),
        Node::link("off", "Read more").disabled(true),
        Node::multiline_text("notes", "one\ntwo"),
        Node::canvas(
            "chart",
            DrawList::new().fill_rect(RectF::new(0.0, 0.0, 10.0, 10.0), Paint::color(Color::rgb(1, 2, 3))),
            LayoutStyle::new().height(SizeMode::Fixed(40)),
        ),
        Node::foreign("map", "map-view", LayoutStyle::new()),
        Node::column("list", ["Milk", "Bread"].map(item))
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List)),
        Node::column("mixed", [item("One"), Node::button("b", "B")])
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List)),
        Node::column("dialog", [Node::label("m", "Sure?")])
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Dialog).name("Confirm")),
        Node::column_with_layout(
            "sized",
            [
                Node::label_with_layout("fill", "Fill", LayoutStyle::new().height(SizeMode::Fill)),
                Node::label_with_layout(
                    "fixed",
                    "Fixed",
                    LayoutStyle::new()
                        .width(SizeMode::Fixed(120))
                        .margin(Margin::logical(1, 2, 3, -4))
                        .constraints(Constraints::new().with_min_width(10).with_max_height(90)),
                ),
                huge(),
                Node::label_with_layout(
                    "centered",
                    "Centered",
                    LayoutStyle::new().width(SizeMode::Auto).align_self(rustnative_core::Alignment::Center),
                ),
            ],
            LayoutStyle::new().width(SizeMode::Fixed(300)).direction(LayoutDirection::Rtl),
            ColumnStyle::new().gap(4).padding(EdgeInsets::all(8)).overflow(rustnative_core::Overflow::Scroll),
        ),
        Node::row_with_layout(
            "row",
            [Node::button("a", "A"), Node::button("c", "C")],
            LayoutStyle::new(),
            RowStyle::new().gap(0).align_items(rustnative_core::Alignment::End),
        ),
        far_apart(),
        Node::grid(
            "grid",
            GridStyle::new([Track::Fixed(80), Track::Fraction(2), Track::Auto]).gap(6).rows([Track::Auto]),
            LayoutStyle::new(),
            [
                Node::label_with_layout("g1", "1", LayoutStyle::new().grid(GridPlacement::at(1, 2))),
                Node::label_with_layout("g2", "2", LayoutStyle::new().width(SizeMode::Fixed(20))),
            ],
        ),
        // L3-F26: placements past the grid, brought into it alike.
        far_grid([Track::Auto, Track::Auto, Track::Auto]),
        far_grid([]),
        Node::virtual_list_with_layout(
            "vlist",
            VirtualListStyle::new(100, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            (10..14).map(|index| Node::label(format!("item-{index}"), format!("Item {index}")).with_item_index(index)),
        ),
        // Longer than an element can be: both sides cut its spacers alike.
        Node::virtual_list_with_layout(
            "far-vlist",
            VirtualListStyle::new(200_000_000, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            (150_000_000..150_000_004)
                .map(|index| Node::label(format!("far-{index}"), format!("Item {index}")).with_item_index(index)),
        ),
        // Items past the list's end are after all of it, whatever their number.
        Node::virtual_list_with_layout(
            "beyond-vlist",
            VirtualListStyle::new(10, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            [8, 10, (1 << 53) - 1]
                .map(|index| Node::label(format!("beyond-{index}"), "x").with_item_index(index)),
        ),
        // Longer than a JavaScript number counts: both sides stop at 2^53.
        Node::virtual_list_with_layout(
            "past-vlist",
            VirtualListStyle::new((1 << 53) - 1, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            (600_000_000_000_001..600_000_000_000_003)
                .map(|index| Node::label(format!("past-{index}"), format!("Item {index}")).with_item_index(index)),
        ),
        Node::label("styled", "Styled")
            .with_style(
                VisualStyle::new()
                    .foreground(Color::rgb(255, 0, 0))
                    .background(Color::rgba(0, 0, 0, 128))
                    .border(Color::rgb(0, 0, 255))
                    .border_radius(6)
                    .padding(EdgeInsets::symmetric(2, 4))
                    .typography(Typography { family: "Inter".into(), size: 18, weight: 600 }),
            )
            .with_state_style(rustnative_core::ControlState::Hovered, VisualStyle::new().background(Color::rgb(9, 9, 9)))
            .with_opacity(0.5)
            .with_cursor(Cursor::Pointer),
        Node::label("classes", "Classes").with_class(classes!(
            "p-4 md:p-8 hover:bg-[#ff0000] dark:text-white w-32 md:w-full hidden lg:flex self-center"
        )),
        Node::row(
            "responsive",
            [Node::label("r1", "r").with_class(classes!("w-16 md:w-auto lg:h-10 xl:self-end"))],
        ),
        // L1-F1/F2: variants written before the base, conditions that hold
        // together on different properties, and several sets on one node.
        Node::label("reversed", "r")
            .with_class(classes!("md:p-8 p-4 dark:bg-black bg-white rtl:ps-2 ps-4")),
        Node::row(
            "mixed",
            [Node::label("m1", "m").with_class(classes!("dark:w-8 md:h-10 rtl:self-end w-4"))],
        ),
        Node::label("sets", "s")
            .with_class(classes!("rounded-sm md:w-10"))
            .with_class(classes!("rounded-lg w-20 ltr:md:w-24")),
        stated(),
        Node::column(
            "related",
            [
                Node::label("caption", "Volume"),
                Node::slider("v", 3, 0, 10).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Slider)
                        .labelled_by("caption")
                        .described_by("help")
                        .focusable(true),
                ),
                Node::label("help", "Louder or quieter"),
                Node::column("group", []).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Group)
                        .name("Settings")
                        .description("All of them")
                        .expanded(true)
                        .required(true)
                        .busy(true)
                        .live(rustnative_core::accessibility::LiveRegion::Polite)
                        .position_in_set(2, 5)
                        .level(3)
                        .range(0.0, 1.0, 0.25, 0.1)
                        .focusable(true),
                ),
            ],
        ),
        Node::label("hidden", "gone").hidden(true),
        // L7-F17: an `&` of the application's own.
        in_family("ampersand", "Black & White"),
        // L1-F17: a family goes to the runtime as given, and is written once.
        in_family("family", "a\0b"),
    ]
}

fn node_program() -> Option<PathBuf> {
    rustnative_web_testing::find_node()
}

fn run_node(script: &str, input: &Value) -> Value {
    // A folder for each script: the tests run side by side, and in one they
    // share, a script could read `rn.mjs` just emptied by another's write.
    let directory = std::env::temp_dir().join(format!(
        "rn-runtime-test-{}-{}",
        std::process::id(),
        rustnative_web::hash::cyrb53(script)
    ));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("rn.mjs"), rustnative_web::runtime::RUNTIME_JS).unwrap();
    std::fs::write(directory.join("rn-live.mjs"), rustnative_web::runtime::RUNTIME_LIVE_JS)
        .unwrap();
    std::fs::write(directory.join("rn-wasm.mjs"), rustnative_web::runtime::RUNTIME_WASM_JS)
        .unwrap();
    // What the runtime loads from beside itself in a page of a development run,
    // as a module, though its name does not say so to node.
    std::fs::write(directory.join("rebuild.js"), rustnative_web::runtime::REBUILD_JS).unwrap();
    std::fs::write(directory.join("package.json"), r#"{"type":"module"}"#).unwrap();
    let script_path = directory.join("script.mjs");
    std::fs::write(&script_path, script).unwrap();
    let input_path =
        directory.join(format!("input-{}.json", rustnative_web::hash::cyrb53(&input.to_string())));
    std::fs::write(&input_path, input.to_string()).unwrap();
    let output =
        Command::new(node_program().unwrap()).arg(&script_path).arg(&input_path).output().unwrap();
    assert!(output.status.success(), "node failed:\n{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!("node's output was not JSON ({error}):\n{}", String::from_utf8_lossy(&output.stdout))
    })
}

#[test]
fn the_javascript_realizer_writes_what_the_rust_one_writes() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    // As a page's root, and as an island in a disabled container (U36 M7).
    let flows = [
        json!({ "t": "root" }),
        json!({ "t": "root", "disabled": true }),
        json!({ "t": "grid", "columns": 2 }),
    ];
    let mut corpus = corpus();
    corpus.extend(kept_lists());
    corpus.extend(Kind::ALL.iter().map(|kind| kind.node("held", &kind.first(), true)));
    corpus.push(Kind::Select.node("held", &Choice(None), true));
    corpus.extend(every_size());
    let cases: Vec<Value> = corpus
        .iter()
        .flat_map(|node| flows.iter().map(move |flow| (node, flow)))
        .map(|(node, flow)| {
            let mut sheet = StyleSheet::new();
            let element = Realizer::new(&mut sheet, "i0-", node).island(node, flow);
            json!({
                "node": rustnative_web::jsnode::from_node(node),
                "flow": flow,
                "element": serde_json::to_value(&element).unwrap(),
                "rules": sheet.entries(),
            })
        })
        .collect();
    let script = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
const cases = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = cases.map((c) => {
  const { element, sheet } = rn.realize(c.node, "i0-", c.flow);
  return { element, rules: sheet.entries() };
});
process.stdout.write(JSON.stringify(out));
"#;
    let results = run_node(script, &Value::Array(cases.clone()));
    let mut failures = Vec::new();
    for (index, (case, result)) in cases.iter().zip(results.as_array().unwrap()).enumerate() {
        if case["element"] != result["element"] {
            failures.push(format!(
                "case {index} element:\n  rust: {}\n  js:   {}",
                case["element"], result["element"]
            ));
        }
        let mut rust: Vec<Value> = case["rules"].as_array().unwrap().clone();
        let mut js: Vec<Value> = result["rules"].as_array().unwrap().clone();
        rust.sort_by_key(ToString::to_string);
        js.sort_by_key(ToString::to_string);
        if rust != js {
            failures.push(format!("case {index} rules:\n  rust: {rust:?}\n  js:   {js:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

// L3-F26: counting one past such an item overflowed. A JavaScript number
// cannot hold the index, so the corpus above has a smaller one.
#[test]
fn an_item_with_the_largest_index_is_after_the_whole_list() {
    let spacers = |last: usize| {
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(10, ItemExtent::Fixed(20)),
            LayoutStyle::new().height(SizeMode::Fixed(200)),
            [8, last].map(|index| Node::label(format!("item-{index}"), "x").with_item_index(index)),
        );
        let mut sheet = StyleSheet::new();
        let element =
            Realizer::new(&mut sheet, "i0-", &list).island(&list, &json!({ "t": "root" }));
        let element = serde_json::to_string(&element).unwrap();
        assert!(element.contains("rn-spacer"), "{element}");
        element.replace(&last.to_string(), "LAST")
    };
    assert_eq!(spacers(usize::MAX), spacers(987));
}

// L6-F28: as an attribute, the value was in every copy of the page's markup.
#[test]
fn a_masked_value_is_the_inputs_property_and_never_an_attribute() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const made = () => {
  const attrs = new Map();
  return {
    nodeType: 1, localName: "input", value: "", childNodes: [], firstChild: null,
    setAttribute: (name, value) => attrs.set(name, String(value)),
    removeAttribute: (name) => attrs.delete(name),
    getAttribute: (name) => attrs.get(name) ?? null,
    getRootNode: () => document,
  };
};
globalThis.document = { createElement: made, activeElement: null };
const field = (type, value) => ({ t: "input", a: [["type", type], ["value", value]] });
const seen = [];
const see = (dom) => seen.push([dom.getAttribute("value"), dom.value]);
const dom = rn.create(field("password", "one"));
see(dom);
rn.patch(dom, field("password", "one"), field("password", "two"));
see(dom);
rn.patch(dom, field("password", "two"), field("text", "two"));
see(dom);
rn.patch(dom, field("text", "two"), field("password", "two"));
see(dom);
// The server's markup, which leaves the value out, is adopted and filled.
const adopted = made();
adopted.setAttribute("type", "password");
seen.push([rn.mismatch(adopted, field("password", "one")), null]);
rn.fillSecrets(adopted, field("password", "one"));
see(adopted);
rn.fillSecrets(adopted, field("password", "typed over"));
see(adopted);
process.stdout.write(JSON.stringify(seen));
"#;
    let seen = run_node(script, &json!([]));
    assert_eq!(
        seen,
        json!([
            [null, "one"],
            [null, "two"],
            ["two", "two"],
            [null, "two"],
            [null, null],
            [null, "one"],
            [null, "one"]
        ])
    );
}

// U36 N2, for the browser: its own JSON error quotes the text, and a
// difference quoted both sides, on the page's console.
#[test]
fn what_a_page_cannot_use_is_reported_without_what_it_holds() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
globalThis.document = { cookie: "", querySelector: () => null };
globalThis.localStorage = { getItem: () => "hunter2" };
globalThis.fetch = async () => new Response("hunter2");
const loaded = await new Promise((deliver) => rn.perform({ deliver }, "load", ["key", (answer) => answer]));
const field = { nodeType: 1, localName: "input", childNodes: [], getAttribute: () => "hunter2" };
process.stdout.write(JSON.stringify([
  await rn.callServer("f", null), loaded,
  rn.mismatch(field, { t: "input", a: [["value", "hunter3"]] }),
  rn.mismatch({ nodeType: 3, nodeValue: "hunter2" }, "hunter3"),
]));
"#;
    let error = "it is not JSON";
    assert_eq!(
        run_node(script, &Value::Null),
        json!([{ "Err": { "Decode": error } }, { "Err": { "Failed": error } }, "/input: @value", ": text"])
    );
}

// U41 re-review of the landing merge, L1: a frame cut short was quoted, with
// the value of a masked field in it.
#[test]
fn a_frame_that_is_no_json_is_not_quoted() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
globalThis.location = new URL("https://example.test/");
let socket;
globalThis.WebSocket = class { constructor() { socket = this; } };
const errors = [];
// With a word that is waited for too: thrown later, it would take what the
// person did meanwhile with it.
for (const word of [null, {}]) {
  LiveIsland.prototype.connect.call({ spec: { url: "/live" }, ended: false, receive() {}, word, unsaid: [], inTurn: LiveIsland.prototype.inTurn });
  try { socket.onmessage({ data: 'hunter2' }); } catch (thrown) { errors.push(thrown.message); }
}
process.stdout.write(JSON.stringify(errors));
"#;
    assert_eq!(run_node(script, &Value::Null), json!(["it is not JSON", "it is not JSON"]));
    // Everything else is read by the same function.
    assert_eq!(rustnative_web::runtime::RUNTIME_JS.matches("JSON.parse(").count(), 1);
    assert_eq!(rustnative_web::runtime::RUNTIME_LIVE_JS.matches("JSON.parse(").count(), 0);
    assert_eq!(rustnative_web::runtime::RUNTIME_WASM_JS.matches("JSON.parse(").count(), 0);
    assert_eq!(rustnative_web::runtime::RUNTIME_INSPECT_JS.matches("JSON.parse(").count(), 0);
}

// The review of the letter that comes late, 3: a frame that threw as it was
// shown lost the presses and keys that waited behind it.
#[test]
fn what_waits_for_a_word_is_told_though_one_thing_throws() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
const told = [];
globalThis.reportError = (error) => told.push(error.message);
const { inTurn, goOn } = LiveIsland.prototype;
const host = { word: {}, unsaid: [], inTurn, goOn };
host.inTurn(() => told.push("word"));
host.inTurn(() => { throw new Error("a frame"); });
host.inTurn(() => { told.push("click"); host.word = {}; });
host.inTurn(() => told.push("key"));
const at = told.length;
host.goOn();
const before = told.splice(0);
host.goOn();
process.stdout.write(JSON.stringify([at, before, told]));
"#;
    assert_eq!(run_node(script, &Value::Null), json!([0, ["word", "a frame", "click"], ["key"]]));
}

// Found as the late letter was put on the live parts (`denied`): a server says
// why it closes, and closes, while the page waits for the word. What the person
// may not see any more does not wait.
#[test]
fn a_connection_that_closes_while_a_word_is_waited_for_is_heard_to_its_end() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
globalThis.location = new URL("https://example.test/");
globalThis.document = new EventTarget();
let socket;
globalThis.WebSocket = class { constructor() { socket = this; } };
const { connect, inTurn, goOn } = LiveIsland.prototype;
const seen = [];
for (const frame of ["denied", "drain", "dom"]) for (const word of [null, {}]) {
  const heard = [];
  const host = {
    spec: { url: "/live" }, ended: false, word, unsaid: [], connect, inTurn, goOn,
    retry: () => heard.push("retry"),
    receive({ frame }) { heard.push(frame); if (frame === "denied") this.ended = true; if (frame === "drain") this.socket = null; },
  };
  host.connect();
  socket.onmessage({ data: JSON.stringify({ frame }) });
  socket.onclose();
  const early = word ? heard.length : 0;
  host.goOn();
  seen.push([early, ...heard]);
}
process.stdout.write(JSON.stringify(seen));
"#;
    let seen = run_node(script, &Value::Null);
    assert_eq!(
        seen,
        json!([
            [0, "denied"],
            [1, "denied"],
            [0, "drain"],
            [0, "drain"],
            [0, "dom", "retry"],
            [0, "dom", "retry"],
        ])
    );
}

// The page's side of the Live wire's frozen shapes (`docs/formats.md`), which
// rustnative-sync's `live_wire_v1_still_reads_and_writes_the_same` holds the
// server to: it sends each event as the file has it, and acts on each frame.
#[test]
fn a_page_speaks_the_live_wire_as_it_is_frozen() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
import { readFileSync } from "node:fs";
const { client, server } = JSON.parse(readFileSync(process.argv[2], "utf8"));
const told = [];
globalThis.CSSStyleSheet = class { cssRules = []; insertRule() {} replaceSync() {} };
globalThis.location = new URL("https://example.test/");
globalThis.CustomEvent = class { constructor(type, { detail } = {}) { Object.assign(this, { type, detail }); } };
globalThis.document = { dispatchEvent: ({ type }) => { told.push(type); }, documentElement: { setAttribute: (name) => { told.push(name); } }, adoptedStyleSheets: [], getElementById: () => null, activeElement: null };
// The runtime adds the platform to a hello by itself: a frozen one that has
// none is an older page's.
const platform = "macOS";
Object.defineProperty(globalThis, "navigator", { configurable: true, value: { userAgentData: { platform } } });
let socket;
globalThis.WebSocket = class { constructor(url) { socket = this; this.url = String(url); this.readyState = 1; } send(text) { this.sent = JSON.parse(text); } close() {} };
let left = null;
document.createElement = () => ({ setAttribute(name, value) { this[name] = value; } });
const root = { contains: () => false, replaceWith: (nothing) => { left = nothing; } };
const make = () => {
  const island = new LiveIsland({ i: 0, url: "/live", flow: { t: "root" } }, root);
  for (const name of ["reportHost", "observe", "show", "putBack", "takeOver", "later"]) island[name] = () => {};
  return island;
};
const wrong = [];
const same = (what, got, want) => { if (JSON.stringify(got) !== JSON.stringify(want)) wrong.push([what, got, want]); };
const sorted = (value) => value && typeof value === "object" && !Array.isArray(value) ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, sorted(value[key])])) : value;

// The hello, with a session to resume and without: what is absent is `null`.
for (const hello of client.filter(({ frame }) => frame === "hello")) {
  const island = make();
  for (const name of ["session", "secret", "sealed"]) island[name] = hello[name] ?? null;
  const { platform: _, ...said } = hello.env ?? {};
  island.spec.env = said;
  island.connect();
  socket.onopen();
  const want = { secret: null, sealed: null, env: { platform }, ...hello, dom: hello.dom ?? { scope: "i0-", flow: { t: "root" } } };
  same("hello", sorted(socket.sent), sorted(want));
}

// The host facts: a page tells those it can measure.
const measured = client.filter(({ frame, traits }) => frame === "host" && traits);
globalThis.innerWidth = 1280;
globalThis.innerHeight = 720;
globalThis.matchMedia = (query) => ({ matches: /dark|contrast/.test(query) });
globalThis.getComputedStyle = () => ({ paddingTop: "20px", paddingRight: "5px", paddingBottom: "30px", paddingLeft: "7px", direction: "ltr" });
for (const facts of measured) {
  const island = make();
  let sent = null;
  Object.assign(island, { safeProbe: {}, watched: [], post: (what) => { sent = what; return true; } });
  island.tellHost();
  same("host", sorted(sent), sorted({ ...facts, focused: null, sizes: [] }));
}
if (measured.length === 0) wrong.push("no host facts with traits");

// The events, each from what the framework calls it.
const island = make();
island.connect();
const [shortcuts] = server.filter(({ frame }) => frame === "shortcuts");
const seen = new Set();
for (const { event, sequence } of client.filter(({ frame }) => frame === "event")) {
  const { event: name, first, last_exclusive, ...fields } = event;
  const type = name.replace(/(^|_)([a-z])/g, (all, before, letter) => letter.toUpperCase());
  const range = first === undefined ? undefined : { first, last_exclusive };
  let sent = null;
  island.send = (what) => { sent = what; };
  island.shortcuts = shortcuts.keys;
  const text = event.composition?.Committed?.text;
  if (text) island.dispatch({ type: "TextInput", target: event.target, text });
  // A key is sent if it is a shortcut, or goes along the rows of a list.
  else island.dispatch({ type, ...fields, ...(range && { range }) }, type === "KeyDown" ? { row: /^row-/.test(event.target), preventDefault() {} } : undefined);
  same(`event ${sequence}`, sorted(sent), sorted(event));
  seen.add(name);
}
delete island.send;

// The frames, each by what it does.
const does = {
  welcome: (island, frame) => [island.session, island.secret, island.welcomed, frame.session, frame.secret, true],
  // Remembered since when, and not told yet: `rn.js` and the server are of one version here.
  outdated: (island) => [typeof island.outdated, told.length, "number", 0],
  denied: (island, frame) => [island.ended, told.join(), left["data-rn-denied"], true, "rn:live-denied", frame.status],
  dom: (island, frame) => [island.shown, island.snapshot, island.sealed, frame.element, frame.snapshot, frame.sealed ?? null],
  acknowledged: (island, frame) => [island.unacknowledged.length, island.snapshot, island.sealed, 0, frame.snapshot, frame.sealed ?? null],
  watch: (island, frame) => [island.watched, frame.keys],
  caret: (island, frame) => [island.carets.get(frame.target), frame.area],
  focus: (island, frame) => [island.went, [frame.target, frame.from]],
  shortcuts: (island, frame) => [island.shortcuts, island.given ?? null, frame.keys, frame.given ?? null],
  // Its address is another server's, so it stays where it is.
  drain: (island, frame) => [island.sealed, island.spec.url, frame.sealed, "/live"],
};
const unread = [];
for (const frame of server) {
  const act = does[frame.frame];
  if (!act) { unread.push(frame.frame); continue; }
  const island = make();
  island.connect();
  island.edit = () => {};
  island.goTo = (...way) => { island.went = way; };
  told.length = 0;
  island.unacknowledged = [[{ event: "click", target: "pay" }, frame.acknowledged ?? 0]];
  island.receive(frame);
  const both = act(island, frame);
  same(frame.frame, both.slice(0, both.length / 2), both.slice(both.length / 2));
  same(`${frame.frame} refuses`, told.includes("rn:live-refused"), Boolean(frame.refused?.includes(frame.acknowledged)));
}

// Where a drain sends it: to another path of its own server, and for one that
// is elsewhere it asks again where it was. A part of a page stays its page's.
const page = "/app/salaries?year=26&_rn_live=table";
for (const [url, to, path, waits] of [
  ["/live", "wss://example.test/new?of=2", "/new?of=2", 7],
  ["/live", "ws://example.test/new", "/new", 7],
  ["/live", "/new", "/new", 7],
  ["/live", "", "/live", 7],
  ["/live", "wss://b.example/new", "/live", 100],
  ["/live", "wss://example.test:8443/new", "/live", 100],
  [page, "wss://b.example/new", page, 100],
  [page, "https://example.test/new", page, 7],
  [page, "", page, 7],
]) {
  const island = make();
  island.spec = { ...island.spec, url };
  const pauses = [];
  island.later = (run, delay) => { pauses.push(delay); if (pauses.length < 4) run(); };
  island.connect();
  island.welcomed = true;
  island.receive({ frame: "drain", to, after_ms: 7, acknowledged: 0 });
  same("the way of a drain", socket.url, `wss://example.test${path}`);
  // And one that only sends it on is asked less and less.
  while (pauses.length < 4) island.receive({ frame: "drain", to, after_ms: 0, acknowledged: 0 });
  same("the pauses of drains", pauses, waits === 7 ? [7, 100, 200, 400] : [100, 200, 400, 800]);
}

// The scheme an application wrote is kept, on a page without encryption too: the
// session's secret would go in the clear.
globalThis.location = new URL("http://example.test/");
for (const [url, asked] of [
  ["/live", "ws://example.test/live"],
  ["wss://example.test/live", "wss://example.test/live"],
  ["wss://other.test/live", "wss://other.test/live"],
]) {
  const island = make();
  island.spec = { ...island.spec, url };
  island.connect();
  same("the scheme of an address", socket.url, asked);
}

// After a drain, too.
{
  const island = make();
  island.spec = { ...island.spec, url: "wss://example.test/live" };
  island.later = (run) => run();
  island.connect();
  island.receive({ frame: "drain", to: "wss://example.test/new", after_ms: 0, acknowledged: 0 });
  same("the scheme after a drain", socket.url, "wss://example.test/new");
}

// What is done on the screen of a session that is over, before the next one has
// sent its own, is done to neither, and the page says so.
{
  const island = make();
  island.connect();
  const welcome = (session) => island.receive({ frame: "welcome", session, secret: "k" });
  const click = () => island.send({ event: "click", target: "pay" });
  welcome("one");
  click();
  same("a click in the first session", island.unacknowledged.length, 1);
  welcome("two");
  told.length = 0;
  click();
  same("a click before the next has shown", [island.unacknowledged.length, told.join()], [0, "rn:live-refused"]);
  // What a list shows nobody did, and it is told once: the next one needs it.
  island.send({ event: "visible_range_changed", target: "list", first: 0, last_exclusive: 5 });
  same("a list before the next has shown", [island.unacknowledged.length, told.join()], [1, "rn:live-refused"]);
  island.unacknowledged = [];
  island.edit = () => {};
  island.receive(server.find((frame) => frame.frame === "dom"));
  click();
  same("a click once it has", island.unacknowledged.length, 1);
}
process.stdout.write(JSON.stringify([wrong, [...new Set(unread)], seen.size]));
"#;
    let frozen: Value = serde_json::from_str(include_str!(
        "../../rustnative-sync/tests/fixtures/formats/live-wire-v1.json"
    ))
    .unwrap();
    // A browser is sent elements, and never the tree.
    assert_eq!(run_node(script, &frozen), json!([[], ["tree"], 11]));
}

// U41 landing merge: the session's first tree put its own value back into a
// masked field the person had emptied, which looks as if it held none.
#[test]
fn a_masked_field_emptied_before_the_first_frame_stays_empty() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
const shown = { t: "input", a: [["id", "pin"], ["type", "password"], ["value", "one"]] };
const first = (unanswered) => {
  const field = { nodeType: 1, localName: "input", id: "pin", type: "password", value: "", childNodes: [] };
  field.getAttribute = (name) => ({ id: "pin", type: "password" })[name] ?? null;
  globalThis.document = { getElementById: () => field };
  LiveIsland.prototype.show.call({ tree: null, root: field, shown, owed: false, unanswered: () => new Set(unanswered) });
  return field.value;
};
process.stdout.write(JSON.stringify([first([]), first(["pin"])]));
"#;
    assert_eq!(run_node(script, &Value::Null), json!(["one", ""]));
}

// U41 landing merge: the copy was made once the cache was open, when the page
// had read the answer already and it could not be copied any more.
#[test]
fn the_worker_copies_an_asset_for_its_cache_before_the_page_reads_it() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import { readFileSync } from "node:fs";
const worker = JSON.parse(readFileSync(process.argv[2], "utf8")).replace(/= __RN_\w+__;/g, "= [];");
const handlers = {};
const kept = [];
const waits = [];
globalThis.self = { location: new URL("https://example.test/_rn/sw.js"), addEventListener: (type, run) => { handlers[type] = run; } };
const headers = { "cache-control": "public, max-age=31536000, immutable" };
globalThis.fetch = async () => new Response("module", { headers });
const cache = { put: async (_, response) => { kept.push(await response.text()); } };
globalThis.caches = {
  match: async () => undefined,
  open: () => new Promise((opened) => setTimeout(() => opened(cache), 20)),
};
new Function(worker)();
const ask = async () => {
  let answer;
  handlers.fetch({
    request: new Request("https://example.test/_rn/rn.1.js"),
    respondWith: (response) => { answer = response; },
    waitUntil: (work) => waits.push(work),
  });
  const read = await (await answer).text();
  await Promise.all(waits);
  return read;
};
const read = await ask();
// A part of one is not the asset, and a cache that fails is not the server.
globalThis.fetch = async () => new Response("part", { status: 206, headers });
const part = await ask();
caches.match = async () => { throw new Error("the storage failed"); };
process.stdout.write(JSON.stringify([read, part, await ask(), kept]));
"#;
    let seen = run_node(script, &json!(rustnative_web::runtime::SW_JS));
    let expected = json!(["module", "part", "part", ["module"]]);
    assert_eq!(seen, expected, "what the page read, and what is kept");
}

// The split of the runtime: what is kept for a page without a network was
// answered by a list of names, which lacked the runtime's new part and, from
// the start, WebAssembly modules. A file says of itself whether it is kept.
#[test]
fn the_worker_answers_with_every_file_it_keeps_and_keeps_what_lasts() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import { readFileSync } from "node:fs";
const { sw, files } = JSON.parse(readFileSync(process.argv[2], "utf8"));
const handlers = {};
const kept = new Map();
const cache = { put: async (request, response) => { kept.set(request.url, await response.text()); } };
globalThis.self = { location: new URL("https://example.test/_rn/sw.js"), addEventListener: (type, run) => { handlers[type] = run; } };
globalThis.caches = {
  open: async () => cache,
  match: async (request) => (kept.has(request.url) ? new Response(kept.get(request.url)) : undefined),
};
new Function(sw.replace(/= __RN_\w+__;/g, "= [];"))();
const ask = async ({ url, accept, destination }) => {
  const request = new Request(`https://example.test${url}`, accept ? { headers: { accept } } : {});
  if (destination) Object.defineProperty(request, "destination", { value: destination });
  let answer = null;
  const waits = [];
  handlers.fetch({ request, respondWith: (response) => { answer = response; }, waitUntil: (work) => waits.push(work) });
  const read = answer && await (await answer).text().catch(() => "?");
  await Promise.all(waits);
  return read;
};
const seen = {};
for (const file of files) {
  globalThis.fetch = async () => new Response("sent", file.cache ? { headers: { "cache-control": file.cache } } : {});
  const online = await ask(file);
  globalThis.fetch = async () => { throw new Error("no network"); };
  const offline = await ask(file).catch(() => "nothing");
  seen[file.url] = [online, offline];
}
// Precached, as every file of an export: the answer, whatever it is.
kept.set("https://example.test/_rn/img/logo.webp", "kept");
seen.precached = await ask({ url: "/_rn/img/logo.webp", destination: "image" });
process.stdout.write(JSON.stringify(seen));
"#;
    let lasts = "public, max-age=31536000, immutable";
    let names: [fn(&str) -> String; 4] = [
        rustnative_web::runtime::runtime_url,
        rustnative_web::runtime::runtime_wasm_url,
        rustnative_web::runtime::runtime_inspect_url,
        rustnative_web::runtime::worker_url,
    ];
    let module = format!("/_rn/{}", rustnative_web::wasm::module_file("app", b"module"));
    let mut files = vec![
        json!({ "url": "/_rn/rebuild.js", "cache": "no-cache" }),
        json!({ "url": "/_rn/inspect.json" }),
        json!({ "url": "/_rn/img/live.webp", "cache": "private, max-age=31536000, immutable" }),
        json!({ "url": "/_rn/img/shown.webp", "cache": lasts, "destination": "image" }),
        json!({ "url": "/_rn/dev", "cache": "no-cache", "accept": "text/event-stream" }),
    ];
    let mut expected = json!({
        "/_rn/rebuild.js": ["sent", "nothing"],
        "/_rn/inspect.json": ["sent", "nothing"],
        "/_rn/img/live.webp": ["sent", "nothing"],
        "/_rn/img/shown.webp": ["sent", "nothing"],
        "/_rn/dev": [null, null],
        "precached": "kept",
    });
    for url in names.map(|name| name("/_rn/")).into_iter().chain([module]) {
        files.push(json!({ "url": url, "cache": lasts }));
        expected[url] = json!(["sent", "sent"]);
    }
    let seen = run_node(script, &json!({ "sw": rustnative_web::runtime::SW_JS, "files": files }));
    assert_eq!(seen, expected, "each file with a network, and then without one");
}

// U41 re-review of the landing merge, L2 and L3: a full or refused storage
// hid the page the server sent behind the offline page, and told the page
// that a call the server had run was queued.
#[test]
fn a_worker_whose_storage_fails_hands_back_what_the_server_said() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import { readFileSync } from "node:fs";
const worker = JSON.parse(readFileSync(process.argv[2], "utf8")).replace(/= __RN_\w+__;/g, "= [];");
const handlers = {};
globalThis.self = { location: new URL("https://example.test/_rn/sw.js"), addEventListener: (type, run) => { handlers[type] = run; } };
let log = [];
let full = false;
globalThis.caches = {
  match: async (_, { cacheName }) => (cacheName.startsWith("rn-assets") ? new Response("offline page") : undefined),
  open: async () => ({ put: async (_, response) => { if (full) throw new Error("full"); log.push(`kept ${await response.text()}`); } }),
  delete: async () => { log.push("pages dropped"); return true; },
};
const refuses = { open() { throw new Error("refused"); } };
// A full storage ends a transaction with `abort` alone.
const aborts = { open() {
  const open = { result: { close() {}, transaction: () => {
    const transaction = { error: new Error("full"), objectStore: () => ({ get: () => ({}), count: () => ({}) }) };
    setTimeout(() => transaction.onabort?.());
    return transaction;
  } } };
  setTimeout(() => open.onsuccess());
  return open;
} };
new Function(worker)();
const ask = async (path, storage, reply, init = {}) => {
  log = [];
  globalThis.indexedDB = storage;
  globalThis.fetch = async () => { if (!reply) throw new TypeError("no network"); return new Response(...reply); };
  const request = new Request(`https://example.test${path}`, init);
  if (!init.method) Object.defineProperty(request, "mode", { value: "navigate" });
  const waits = [];
  let answer;
  handlers.fetch({ request, respondWith: (response) => { answer = response; }, waitUntil: (work) => waits.push(work) });
  const response = await Promise.race([answer, new Promise((late) => setTimeout(() => late(new Response("no answer")), 500))]);
  const said = [response.status, await response.text(), response.headers.get("x-rn-queued")];
  await Promise.all(waits);
  return [...said, ...log];
};
const page = (headers) => ["page", { headers: { "x-rn-offline": "keep", ...headers } }];
const post = { method: "POST", body: "{}", headers: { "idempotency-key": "k" } };
const owner = { "x-rn-owner": "ada" };
const out = {
  kept: await ask("/", refuses, page({})),
  refused: await ask("/", refuses, page(owner)),
  aborted: await ask("/", aborts, page(owner)),
  offline: await ask("/", refuses, null),
  ran: await ask("/_fn/f", refuses, ["ran", { headers: owner }], post),
  "ran, aborted": await ask("/_fn/f", aborts, ["ran", { headers: owner }], post),
  running: await ask("/_fn/f", refuses, ["running", { status: 409, headers: { "retry-after": "5" } }], post),
  unsent: await ask("/_fn/f", refuses, null, post),
};
full = true;
out.full = await ask("/", refuses, page({}));
process.stdout.write(JSON.stringify(out));
"#;
    let dropped = |text: &str| json!([200, text, null, "pages dropped"]);
    assert_eq!(
        run_node(script, &json!(rustnative_web::runtime::SW_JS)),
        json!({
            "kept": [200, "page", null, "kept page"],
            "refused": dropped("page"),
            "aborted": dropped("page"),
            "offline": [200, "offline page", null],
            "ran": dropped("ran"),
            "ran, aborted": dropped("ran"),
            "running": [409, "running", null],
            "unsent": [503, r#"{"error":"offline: the call was not sent"}"#, null],
            "full": [200, "page", null],
        })
    );
}

/// The worker an application is served, in Node, before a server the test
/// writes (`pages`: a path's text, headers and status, or what gives them) and
/// the caches and the database a browser has. `offline` takes the network
/// away, `asked` is what the worker asked for by itself.
const SERVED_WORKER: &str = r#"
import { readFileSync } from "node:fs";
const input = JSON.parse(readFileSync(process.argv[2], "utf8"));
const at = (request) => new URL(request.url ?? request, "https://example.test");
const handlers = {};
const pages = {};
const sent = [];
const asked = [];
let offline = false;
globalThis.self = {
  location: at("/_rn/sw.js"),
  addEventListener: (type, run) => { handlers[type] = run; },
  clients: { matchAll: async () => [] },
  registration: { sync: { register: async () => {} } },
};
globalThis.fetch = async (request, init) => {
  if (offline) throw new TypeError("no network");
  if (init?.method === "POST") sent.push(init.body);
  const path = at(request).pathname, page = pages[path], signal = init?.signal;
  const lost = new Promise((_, fail) => signal?.addEventListener("abort", () => fail(signal.reason)));
  lost.catch(() => {});
  signal?.throwIfAborted();
  if (typeof request === "string" && !init?.method) asked.push(path);
  const answer = typeof page === "function" ? Promise.race([page(), lost]) : page;
  const [text, headers, status] = (await answer) ?? ["an asset", {}, 200];
  return new Response(text, { headers, status });
};
const kept = new Map();
const cache = (name) => {
  if (!kept.has(name)) kept.set(name, new Map());
  const held = kept.get(name);
  const put = async (request, response) => { held.set(at(request).pathname, [await response.text(), [...response.headers]]); };
  return { put, addAll: async (all) => { for (const one of all) await put(one, await fetch(one)); } };
};
globalThis.caches = {
  open: async (name) => cache(name),
  match: async (request, { cacheName }) => {
    const page = kept.get(cacheName)?.get(at(request).pathname);
    return page && new Response(page[0], { headers: page[1] });
  },
  delete: async (name) => kept.delete(name),
};
// Two stores. As in a browser, transactions run one after another, and one
// is over when it has answered what was asked in it, and in its answers.
const calls = new Map();
const meta = new Map([["owner", "ada"]]);
let refused = false;
let id = 0;
const stores = {
  meta: {
    get: (key) => meta.get(key),
    put: (value, key) => { meta.set(key, value); },
    delete: (key) => { meta.delete(key); },
  },
  calls: {
    add: (call) => { id += 1; calls.set(id, { ...call, id }); },
    count: () => calls.size,
    getAll: () => [...calls.values()],
    delete: (key) => { calls.delete(key); },
    openCursor: () => null,
  },
};
let turn = Promise.resolve();
const transaction = (name) => {
  const asked = [];
  const made = {
    objectStore: () => Object.fromEntries(Object.entries(stores[name]).map(([act, run]) => [act, (...given) => {
      const request = {};
      asked.push(() => { request.result = run(...given); request.onsuccess?.(); });
      return request;
    }])),
  };
  turn = turn.then(async () => {
    for (let next; (next = asked.shift());) {
      next();
      await new Promise((later) => setImmediate(later));
    }
    made.oncomplete();
  });
  return made;
};
globalThis.indexedDB = { open() {
  const open = { result: { close() {}, transaction }, error: new Error("no storage") };
  setImmediate(() => (refused ? open.onerror() : open.onsuccess()));
  return open;
} };
new Function(input.worker)();
/// Runs the worker's `type` event, and all it keeps the worker awake for.
const event = async (type, fields = {}) => {
  const waits = [];
  await handlers[type]({ ...fields, waitUntil: (work) => waits.push(work) });
  await Promise.all(waits);
};
/// The answer, and what the worker is kept awake for after it.
const answered = async (request) => {
  let answer;
  const waits = [];
  handlers.fetch({ request, respondWith: (response) => { answer = response; }, waitUntil: (work) => waits.push(work) });
  return [await answer, () => Promise.all(waits)];
};
const ask = async (request) => {
  const [response, rest] = await answered(request);
  await rest();
  return response;
};
const navigation = (path) => Object.defineProperty(new Request(at(path)), "mode", { value: "navigate" });
const visit = async (path) => (await ask(navigation(path))).text();
"#;

/// [`SERVED_WORKER`]'s input: the worker of an application that keeps
/// `precache` for offline use.
fn served_worker(precache: &[&str]) -> Value {
    let pwa = precache
        .iter()
        .fold(rustnative_web::pwa::Pwa::new("Notes"), |pwa, path| pwa.precache(*path));
    json!({
        "worker": pwa.service_worker("b", &["/_rn/rn.b.js".to_owned()]),
        "lifetime": rustnative_core::server_fn::DEFERRED_LIFETIME.as_millis(),
    })
}

/// L7-F24, L7-F7: the start page and the precached ones open offline
/// without a visit, and a page the server does not mark is kept neither at
/// install nor when it is visited.
#[test]
fn the_worker_keeps_the_pages_it_is_given_and_no_page_that_is_not_marked() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = [
        SERVED_WORKER,
        r#"
const keep = { "x-rn-offline": "keep" };
Object.assign(pages, {
  "/_rn/offline": ["offline", {}, 200],
  "/": ["start", keep, 200],
  "/about": ["about", keep, 200],
  "/account": ["Ada's account", {}, 200],
  "/gone": ["not found", keep, 404],
  "/visited": ["visited", keep, 200],
  "/inbox": ["Ada's inbox", {}, 200],
});
await event("install");
offline = true;
const out = {};
for (const path of ["/", "/about", "/account", "/gone", "/visited"]) out[path] = await visit(path);
offline = false;
out.online = [await visit("/visited"), await visit("/inbox")];
offline = true;
out.after = [await visit("/visited"), await visit("/inbox")];
process.stdout.write(JSON.stringify(out));
"#,
    ]
    .concat();
    assert_eq!(rustnative_web::pwa::OFFLINE, "/_rn/offline", "the page the script serves");
    assert_eq!(
        run_node(&script, &served_worker(&["/about", "/account", "/gone"])),
        json!({
            "/": "start",
            "/about": "about",
            "/account": "offline",
            "/gone": "offline",
            "/visited": "offline",
            "online": ["visited", "Ada's inbox"],
            "after": ["visited", "offline"],
        })
    );
}

/// [`SERVED_WORKER`] for the pages kept at install: what a browser holds when
/// nobody is known, pages of Ada's and of Bob's, and which pages it keeps.
const FIRST_OWNER: &str = r#"
const keep = { "x-rn-offline": "keep" };
const adas = { ...keep, "x-rn-owner": "ada" };
const bobs = { ...keep, "x-rn-owner": "bob" };
Object.assign(pages, {
  "/ada": ["Ada was here", adas, 200],
  "/ada/2": ["Ada was here too", adas, 200],
  "/bob": ["Bob was here", bobs, 200],
});
/// The server has the pages of the install no more: any that are there are
/// the ones that were kept then.
const install = async () => {
  Object.assign(pages, { "/": ["start", keep, 200], "/about": ["about", keep, 200] });
  await event("install");
  pages["/"] = pages["/about"] = ["gone", {}, 404];
};
const fresh = () => { kept.clear(); calls.clear(); meta.clear(); };
const held = () => [...(kept.get("rn-pages-b")?.keys() ?? [])].sort();
const tell = (value) => process.stdout.write(JSON.stringify(value));
"#;

/// What `script` tells after [`FIRST_OWNER`], or `None` without node.
fn first_owner(script: &str) -> Option<Value> {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return None;
    }
    let script = [SERVED_WORKER, FIRST_OWNER, script].concat();
    Some(run_node(&script, &served_worker(&["/about"])))
}

/// L7-F24, L7-F7: what the install kept was dropped with the first page that
/// came through the worker, as if it were another person's. It stays for the
/// first person, and for nobody after that one.
#[test]
fn what_the_install_kept_stays_for_the_first_person_and_for_no_other() {
    let Some(told) = first_owner(
        r#"
fresh();
await install();
const out = [[held(), Object.fromEntries(meta)]];
for (const path of ["/ada", "/ada/2", "/bob", "/ada"]) {
  await visit(path);
  out.push([held(), Object.fromEntries(meta)]);
}
tell(out);
"#,
    ) else {
        return;
    };
    let ada = json!({ "owner": "ada" });
    assert_eq!(
        told,
        json!([
            [["/", "/about"], { "nobody": ["b"] }],
            [["/", "/about", "/ada"], ada],
            [["/", "/about", "/ada", "/ada/2"], ada],
            [["/bob"], { "owner": "bob" }],
            [["/ada"], ada],
        ])
    );
}

/// L7-F7: only the install's own word that nobody is known yet lets pages
/// stay. Without it they may be anybody's.
#[test]
fn kept_pages_go_when_the_install_did_not_say_that_nobody_is_known() {
    let Some(told) = first_owner(
        r#"
const out = {};
const cases = {
  "no note": () => meta.clear(),
  "another build's": () => meta.set("nobody", ["a"]),
  "half a note": () => meta.set("nobody", []),
  "a note of names alone": () => meta.set("nobody", "b"),
  "not a note": () => meta.set("nobody", true),
  "somebody is known": () => meta.set("owner", "bob"),
};
for (const [name, change] of Object.entries(cases)) {
  fresh();
  await install();
  change();
  await visit("/ada");
  out[name] = [held(), meta.get("owner")];
}
// A storage that fails while the worker installs, from the start or before the
// note: it installs all the same.
const served = fetch;
for (const [name, early] of [["no storage", true], ["no storage for the note", false]]) {
  fresh();
  refused = early;
  globalThis.fetch = async (...given) => { refused = true; return served(...given); };
  await install();
  const before = [held(), meta.size];
  globalThis.fetch = served;
  refused = false;
  await visit("/ada");
  out[name] = [before, held(), meta.get("owner")];
}
tell(out);
"#,
    ) else {
        return;
    };
    let gone = json!([["/ada"], "ada"]);
    let unsaid = json!([[["/", "/about"], 0], ["/ada"], "ada"]);
    assert_eq!(
        told,
        json!({
            "no note": gone,
            "another build's": gone,
            "half a note": gone,
            "a note of names alone": gone,
            "not a note": gone,
            "somebody is known": gone,
            "no storage": unsaid,
            "no storage for the note": unsaid,
        })
    );
}

/// L7-F7, found by its review: the install's pages name who was signed in
/// then. They stayed for whoever came first, and the runtime, which takes a
/// page's word for who is there, forgot what that person had typed.
#[test]
fn the_installs_pages_stay_for_whom_they_name_alone() {
    let Some(told) = first_owner(
        r#"
const out = [];
for (const [at, first] of [["", ""], ["", "ada"], ["ada", "ada"], ["ada", "bob"], ["ada", ""], [null, "ada"]]) {
  fresh();
  const named = at === null ? keep : { ...keep, "x-rn-owner": at };
  pages["/"] = ["start", named, 200];
  pages["/about"] = ["about", keep, 200];
  await event("install");
  pages["/"] = pages["/about"] = ["gone", {}, 404];
  pages["/in"] = ["in", { "x-rn-owner": first }, 200];
  await visit("/in");
  out.push([at, first, held()]);
}
tell(out);
"#,
    ) else {
        return;
    };
    let both = json!(["/", "/about"]);
    assert_eq!(
        told,
        json!([
            ["", "", both],
            ["", "ada", []],
            ["ada", "ada", both],
            ["ada", "bob", []],
            ["ada", "", []],
            [null, "ada", both],
        ])
    );
}

/// L7-F7: somebody else may sign in while the worker installs, by a page that
/// is not the worker's yet. Without a network the pages of the person before
/// were theirs to see, also one behind a guard that would not let them in.
#[test]
fn the_install_keeps_no_page_of_somebody_who_has_left() {
    let Some(told) = first_owner(
        r#"
let who;
const here = (text) => () => [`${text} for ${who}`, { ...keep, "x-rn-owner": who }, 200];
const everybodys = (text) => () => [text, keep, 200];
const texts = () => [...(kept.get("rn-pages-b") ?? [])].map(([, [text]]) => text).sort();
const bob = () => { who = "bob"; };
const served = fetch, out = {};
// What happens once `after` was answered for the first time, and who comes then.
for (const [name, page, after, then, next] of [
  ["nobody else came", here, "/about", () => {}, "ada"],
  ["Bob came after the last page", here, "/about", bob, "bob"],
  ["Bob came between two pages", here, "/", bob, "bob"],
  ["the network went", here, "/about", () => { offline = true; }, "ada"],
  ["the server is busy", here, "/about", () => { pages["/about"] = ["busy", {}, 503]; }, "ada"],
  ["the pages name nobody", everybodys, "/about", bob, "bob"],
]) {
  fresh();
  who = "ada";
  const set = () => Object.assign(pages, { "/": page("start"), "/about": page("about"), "/in": here("in") });
  set();
  let once = then;
  globalThis.fetch = async (...given) => {
    const response = await served(...given);
    if (at(given[0]).pathname === after) { once(); once = () => {}; }
    return response;
  };
  asked.length = 0;
  await event("install");
  globalThis.fetch = served;
  const installed = [texts(), asked.filter((path) => !path.startsWith("/_rn/")).length];
  offline = false;
  set();
  who = next;
  await visit("/in");
  out[name] = [...installed, texts()];
}
tell(out);
"#,
    ) else {
        return;
    };
    let of = |who: &str| json!([format!("about for {who}"), format!("start for {who}")]);
    let then = |who: &str| {
        json!([format!("about for {who}"), format!("in for {who}"), format!("start for {who}")])
    };
    assert_eq!(
        told,
        json!({
            "nobody else came": [of("ada"), 3, then("ada")],
            "Bob came after the last page": [[], 3, then("bob")],
            "Bob came between two pages": [[], 3, then("bob")],
            "the network went": [[], 2, then("ada")],
            "the server is busy": [[], 3, then("ada")],
            "the pages name nobody": [["about", "start"], 2, ["about", "in for bob", "start"]],
        })
    );
}

/// L7-F7: however a page of another person came to be kept (a build that
/// installed before they left), it is not shown.
#[test]
fn a_kept_page_that_names_another_person_is_not_shown() {
    let Some(told) = first_owner(
        r#"
pages["/_rn/offline"] = ["offline", {}, 200];
fresh();
await event("install");
await visit("/ada");
await (await caches.open("rn-pages-b")).put("/all", new Response("everybody's"));
const show = async () => [await visit("/ada"), await visit("/all")];
offline = true;
const out = { ada: await show() };
// Its length is no longer what the server said.
await (await caches.open("rn-pages-b")).put("/long", new Response("Ada's", { headers: { ...adas, "content-length": "5" } }));
const long = await ask(navigation("/long"));
out.long = [await long.text(), long.headers.get("content-length")];
// Until a page came through the worker: whoever was there at the install.
offline = false;
fresh();
pages["/"] = ["start", adas, 200];
await event("install");
await (await caches.open("rn-pages-b")).put("/bob", new Response("Bob's", { headers: bobs }));
offline = true;
out.installed = [await visit("/"), await visit("/bob")];
meta.set("nobody", ["a", "ada"]);
out["another build's note"] = await visit("/");
offline = false;
fresh();
await event("install");
await visit("/ada");
await (await caches.open("rn-pages-b")).put("/all", new Response("everybody's"));
offline = true;
// Whatever a note says by then: an earlier worker leaves it where it is.
meta.set("owner", "bob");
meta.set("nobody", ["b", "ada"]);
out.bob = await show();
meta.clear();
out.nobody = await show();
meta.set("owner", "ada");
refused = true;
out["no storage"] = await show();
tell(out);
"#,
    ) else {
        return;
    };
    let hidden = json!(["offline", "everybody's"]);
    // The mark tells the runtime that the page may be of somebody who has left.
    let kept = |text: &str| format!("{text}<template id=\"rn-kept\"></template>");
    assert_eq!(
        told,
        json!({
            "ada": [kept("Ada was here"), "everybody's"],
            "long": [kept("Ada's"), null],
            "installed": [kept("start"), "offline"],
            "another build's note": "offline",
            "bob": hidden,
            "nobody": hidden,
            "no storage": hidden,
        })
    );
}

/// L7-F7: the note is taken once, however many pages load at the same time,
/// also in two workers, which know nothing of each other but the database.
#[test]
fn of_two_people_at_once_only_one_is_the_first() {
    let Some(told) = first_owner(
        r#"
const out = [];
const one = handlers.fetch;
new Function(input.worker)();
const two = handlers.fetch;
for (const both of [["/ada", "/bob"], ["/bob", "/ada"], ["/ada", "/ada/2"]]) {
  fresh();
  await install();
  await Promise.all(both.map((path, at) => { handlers.fetch = [one, two][at]; return visit(path); }));
  out.push([held().filter((path) => path === "/" || path === "/about"), meta.get("owner")]);
}
tell(out);
"#,
    ) else {
        return;
    };
    assert_eq!(told, json!([[[], "bob"], [[], "ada"], [["/", "/about"], "ada"]]));
}

/// L7-F7: a worker that installs where nobody is known drops what it finds,
/// which may be of somebody the browser has forgotten. Where somebody is
/// known it says nothing of nobody and leaves their pages.
#[test]
fn an_install_says_that_nobody_is_known_only_of_pages_of_its_own() {
    let Some(told) = first_owner(
        r#"
const out = [];
Object.assign(pages, { "/": ["start", keep, 200], "/about": ["about", keep, 200] });
for (const owner of [undefined, "ada"]) {
  fresh();
  if (owner) meta.set("owner", owner);
  await (await caches.open("rn-pages-b")).put("/left", new Response("whose?"));
  await event("install");
  out.push([held(), Object.fromEntries(meta)]);
}
// Somebody comes while it installs, by an earlier worker.
fresh();
const served = fetch;
globalThis.fetch = async (...given) => { meta.set("owner", "ada"); return served(...given); };
await event("install");
out.push([held(), Object.fromEntries(meta)]);
tell(out);
"#,
    ) else {
        return;
    };
    assert_eq!(
        told,
        json!([
            [["/", "/about"], { "nobody": ["b"] }],
            [["/", "/about", "/left"], { "owner": "ada" }],
            [["/", "/about"], { "owner": "ada" }],
        ])
    );
}

/// [`FIRST_OWNER`] with a server that knows who is signed in (`who`): Ada was
/// there first, and the worker has the pages kept at install.
const NEXT_OWNER: &str = r#"
let who = "ada";
const here = (text) => () => [`${text} for ${who}`, { ...keep, "x-rn-owner": who }, 200];
Object.assign(pages, { "/in": here("in"), "/in/2": here("in"), "/": here("start"), "/about": here("about") });
const texts = () => Object.fromEntries([...(kept.get("rn-pages-b") ?? [])].map(([path, [text]]) => [path, text]).sort());
/// Until all that can go on has.
const settle = async () => { for (let i = 0; i < 80; i += 1) await new Promise((next) => setImmediate(next)); };
/// Holds `path`'s next answer, made for who is signed in now, until it is let go.
const hold = (path) => {
  const page = pages[path];
  let go;
  const gone = new Promise((next) => { go = next; });
  pages[path] = async () => { pages[path] = page; const made = page(); await gone; return made; };
  return go;
};
fresh();
await event("install");
asked.length = 0;
await visit("/in");
"#;

/// What `script` tells after [`NEXT_OWNER`], or `None` without node.
fn next_owner(script: &str) -> Option<Value> {
    first_owner(&[NEXT_OWNER, script].concat())
}

/// L7-F24: signing in is a change of person too, and took the pages kept at
/// install with it. They are fetched again for whoever came, once.
#[test]
fn the_pages_kept_at_install_are_fetched_again_for_the_next_person() {
    let Some(told) = next_owner(
        r#"
const out = {};
const told = (name) => { out[name] = [asked.splice(0), texts()]; };
told("first");
// Signed out as it installs, and signed in before the next page.
fresh();
who = "";
await event("install");
asked.length = 0;
who = "ada";
await visit("/in");
told("first, signed in since");
who = "bob";
await visit("/in");
told("signed in");
await visit("/in");
told("again");
who = "";
await visit("/in");
told("signed out");
// Said by the answer of a server call, and of one that waited.
who = "bob";
pages["/_fn/save"] = () => ["{}", { "x-rn-owner": who }, 200];
await ask(new Request(at("/_fn/save"), { method: "POST", body: "1" }));
told("by a server call");
globalThis.setTimeout = () => 0;
for (const [next, type, fields] of [["cy", "message", { data: "rn:replay" }], ["dee", "sync", { tag: "rn-calls" }]]) {
  offline = true;
  await ask(new Request(at("/_fn/save"), { method: "POST", body: "2", headers: { "idempotency-key": next } }));
  offline = false;
  who = next;
  // The worker is kept awake until the last of them has come.
  const go = hold("/about");
  const done = event(type, fields);
  await settle();
  go();
  await done;
  told(`by one that waited for a ${type}`);
}
tell(out);
"#,
    ) else {
        return;
    };
    let both = json!(["/", "/about"]);
    let of = |who: &str| json!({ "/": format!("start for {who}"), "/about": format!("about for {who}") });
    let and_in = |who: &str| {
        let mut pages = of(who);
        pages["/in"] = format!("in for {who}").into();
        pages
    };
    assert_eq!(
        told,
        json!({
            "first": [[], and_in("ada")],
            "first, signed in since": [both, and_in("ada")],
            "signed in": [both, and_in("bob")],
            "again": [[], and_in("bob")],
            "signed out": [both, and_in("")],
            "by a server call": [both, of("bob")],
            "by one that waited for a message": [both, of("cy")],
            "by one that waited for a sync": [both, of("dee")],
        })
    );
}

/// L7-F7: nobody can say whose a page is that was asked for before somebody
/// came, and nothing kept is shown then. The first person is a change too.
#[test]
fn in_doubt_who_is_there_nothing_stays_kept() {
    let Some(told) = next_owner(
        r#"
const out = [];
const start = pages["/"];
for (const answers of [() => { throw new TypeError("no network"); }, () => ["the start page", {}, 200]]) {
  const goes = [hold("/in"), hold("/in/2")];
  who = "bob";
  const first = visit("/in");
  await settle();
  who = "ada";
  const second = visit("/in/2");
  await settle();
  pages["/"] = answers;
  goes[0]();
  await first;
  out.push(Object.keys(texts()));
  goes[1]();
  out.push([await second, Object.keys(texts())]);
  pages["/"] = start;
  await visit("/in");
}
// Asked for signed out, before the first page of Ada's.
fresh();
await event("install");
const go = hold("/in");
who = "";
const early = visit("/in");
await settle();
who = "ada";
await visit("/in/2");
go();
out.push([await early, meta.get("owner"), Object.keys(texts())]);
tell(out);
"#,
    ) else {
        return;
    };
    let gone = json!(["in for ada", []]);
    let first = json!(["in for ", "ada", ["/", "/about", "/in/2"]]);
    assert_eq!(told, json!([["/in"], gone, ["/in"], gone, first]));
}

/// L7-F7: a link that the runtime follows brings its page by a `fetch`, which
/// the worker let pass unseen: it knew the person before, and without a network
/// showed whoever came by such a link that person's pages.
#[test]
fn a_page_the_runtime_fetches_says_who_is_there() {
    let Some(told) = next_owner(
        r#"
const link = (path) => ask(new Request(at(path), { headers: { accept: "text/html" } })).then((it) => it.text(), () => "failed");
const out = {};
const told = (name, answer) => { out[name] = [answer, meta.get("owner"), texts()]; };
who = "bob";
told("Bob came", await link("/in/2"));
who = "";
told("he signed out", await link("/in/2"));
// A form whose answer is itself a page.
who = "bob";
const form = Object.defineProperty(new Request(at("/in/2"), { method: "POST", body: "name=bob" }), "mode", { value: "navigate" });
told("Bob came by a form", await (await ask(form)).text());
who = "";
await link("/in/2");
offline = true;
told("no network", await link("/"));
offline = false;
// Bob signs in by a call; a page fetched ahead and one that is loaded are
// asked for before its answer is there, and come after it: they name nobody.
who = "bob";
pages["/_fn/in"] = () => ["{}", { "x-rn-owner": who }, 200];
const goes = [hold("/_fn/in"), hold("/in/2"), hold("/in")];
const call = ask(new Request(at("/_fn/in"), { method: "POST", body: "1" }));
await settle();
who = "";
const early = link("/in/2"), loaded = visit("/in");
await settle();
who = "bob";
goes[0]();
await call;
goes[1]();
goes[2]();
told("answers from before", [await early, await loaded]);
// Nothing else a page asks for is the worker's.
const [other] = await answered(new Request(at("/in"), { headers: { accept: "application/json" } }));
out["another request"] = other === undefined;
tell(out);
"#,
    ) else {
        return;
    };
    let of = |who: &str| json!({ "/": format!("start for {who}"), "/about": format!("about for {who}") });
    assert_eq!(
        told,
        json!({
            "Bob came": ["in for bob", "bob", of("bob")],
            "he signed out": ["in for ", "", of("")],
            "Bob came by a form": ["in for bob", "bob", of("bob")],
            "no network": ["failed", "", of("")],
            "answers from before": [["in for ", "in for "], "bob", of("bob")],
            "another request": true,
        })
    );
}

/// L7-F7: what is still on its way for one person is not kept for the next,
/// whether the worker knows of the change by then or only the server does.
#[test]
fn a_page_fetched_for_one_person_is_not_kept_for_the_next() {
    let Some(told) = next_owner(
        r#"
const out = {};
// Somebody else comes while an answer is on its way.
asked.length = 0;
let go = hold("/");
who = "bob";
let [, rest] = await answered(navigation("/in"));
await settle();
who = "";
pages["/"] = pages["/about"] = ["gone", {}, 404];
await visit("/in");
go();
await rest();
out["on its way"] = [asked.splice(0), texts()];

// And as it is about to be kept.
const open = caches.open;
let opened;
const opening = new Promise((next) => { opened = next; });
Object.assign(pages, { "/": here("start") });
who = "bob";
caches.open = async (name) => { if (name === "rn-pages-b") await opening; return open(name); };
[, rest] = await answered(navigation("/in"));
await settle();
who = "";
pages["/"] = ["gone", {}, 404];
caches.open = open;
const next = await answered(navigation("/in"));
await settle();
opened();
await Promise.all([rest(), next[1]()]);
out["about to be kept"] = Object.keys(texts());

// The server knows of somebody the worker has not heard of yet. A page that
// names nobody is everybody's.
pages["/in"] = ["in for bob", { ...keep, "x-rn-owner": "bob" }, 200];
who = "cy";
pages["/"] = here("start");
pages["/about"] = ["about us", keep, 200];
await visit("/in");
out["not known yet"] = texts();

// The storage fails for the next one: nothing is kept, not for the last either.
pages["/in"] = here("in");
go = hold("/");
who = "dee";
[, rest] = await answered(navigation("/in"));
await settle();
refused = true;
who = "eve";
await visit("/in");
go();
await rest();
out["no storage"] = texts();
refused = false;
await visit("/in");
out["after it"] = Object.keys(texts());
tell(out);
"#,
    ) else {
        return;
    };
    assert_eq!(
        told,
        json!({
            "on its way": [["/", "/", "/about"], { "/in": "in for " }],
            "about to be kept": ["/in"],
            "not known yet": { "/about": "about us", "/in": "in for bob" },
            "no storage": {},
            "after it": ["/", "/about", "/in"],
        })
    );
}

/// L7-F7: whoever answers last is who is there, however quickly people change.
#[test]
fn quick_changes_of_person_end_with_the_last_ones_pages() {
    let Some(told) = next_owner(
        r#"
const visits = [];
for (who of ["bob", "ada"]) { visits.push(visit("/in")); await new Promise((next) => setImmediate(next)); }
await Promise.all(visits);
const out = [meta.get("owner"), texts()];
// A storage that answers nothing about Bob holds up his page, and Cy's for
// five seconds.
let timers = [];
globalThis.setTimeout = (run, wait) => { const timer = [run, wait]; timers.push(timer); return timer; };
globalThis.clearTimeout = (timer) => { timers = timers.filter((each) => each !== timer); };
const drop = caches.delete;
caches.delete = () => new Promise(() => {});
who = "bob";
visit("/in");
await settle();
caches.delete = drop;
who = "cy";
const page = visit("/in");
await settle();
const waits = timers.map(([, wait]) => wait);
for (const [run] of timers) run();
out.push(await page, meta.get("owner"), waits, timers);
tell(out);
"#,
    ) else {
        return;
    };
    let ada = json!({ "/": "start for ada", "/about": "about for ada", "/in": "in for ada" });
    assert_eq!(told, json!(["ada", ada, "in for cy", "cy", [5000, 5000], []]));
}

/// L7-F24: the person's own page waits for none of it, two pages at once ask
/// once, and what fails is not asked for again before somebody else comes.
#[test]
fn the_pages_fetched_again_hold_up_nothing_and_are_asked_for_once() {
    let Some(told) = next_owner(
        r#"
const out = {};
let go = hold("/");
who = "bob";
const [page, rest] = await answered(navigation("/in"));
out["the page came first"] = [await page.text(), asked.length];
go();
await rest();
asked.length = 0;

who = "cy";
await Promise.all(["/in", "/in/2"].map(visit));
out["two at once"] = [asked.splice(0), Object.keys(texts())];

// No network but for the page itself.
who = "bob";
const works = [pages["/"], pages["/about"]];
pages["/"] = pages["/about"] = async () => { throw new TypeError("no network"); };
await visit("/in");
await visit("/in");
await settle();
out["no network"] = [asked.splice(0), Object.keys(texts())];
// It goes in the middle: what came by then is there.
who = "dee";
pages["/"] = works[0];
await visit("/in");
out["half of it"] = [asked.splice(0), Object.keys(texts()), meta.get("owner")];
[pages["/"], pages["/about"]] = works;
await visit("/in");
out["the same person"] = asked.splice(0);
who = "cy";
await visit("/in");
out["the next"] = [asked.splice(0), Object.keys(texts())];
tell(out);
"#,
    ) else {
        return;
    };
    let both = json!(["/", "/about"]);
    assert_eq!(told["the page came first"][0], "in for bob");
    assert!(told["the page came first"][1].as_u64() <= Some(1), "{told}");
    assert_eq!(told["two at once"], json!([both, ["/", "/about", "/in", "/in/2"]]));
    assert_eq!(told["no network"], json!([both, ["/in"]]));
    assert_eq!(told["half of it"], json!([both, ["/", "/in"], "dee"]));
    assert_eq!(told["the same person"], json!([]));
    assert_eq!(told["the next"], json!([both, ["/", "/about", "/in"]]));
}

/// L7-F6: a call made offline is dropped unsent once its lifetime is over,
/// and sent until then.
#[test]
fn a_queued_call_is_sent_until_its_lifetime_ends_and_dropped_after_it() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = [
        SERVED_WORKER,
        r#"
let clock = 1_700_000_000_000;
Date.now = () => clock;
globalThis.setTimeout = () => 0;
const call = async (body) => {
  const response = await ask(new Request(at("/_fn/save"), { method: "POST", body, headers: { "idempotency-key": body } }));
  return [response.status, response.headers.get("x-rn-queued")];
};
offline = true;
const out = { first: await call("first") };
clock += 1;
out.second = await call("second");
offline = false;
clock += input.lifetime - 1;
await event("message", { data: "rn:replay" });
out.sent = sent;
out.left = calls.size;
process.stdout.write(JSON.stringify(out));
"#,
    ]
    .concat();
    assert_eq!(
        run_node(&script, &served_worker(&[])),
        json!({ "first": [503, "1"], "second": [503, "1"], "sent": ["second"], "left": 0 }),
        "at the end of the first call's lifetime, a millisecond before the second's"
    );
}

/// What each script about the worker's queue starts with: a storage and a
/// clock of its own, a browser without Background Sync (Safari), and
/// `network`, which says what becomes of a request.
const QUEUE: &str = r#"
import { readFileSync } from "node:fs";
const sw = JSON.parse(readFileSync(process.argv[2], "utf8"))
  .replace("__RN_LIFETIME__", "86400000").replace(/= __RN_\w+__;/g, "= [];");
const turn = () => new Promise((next) => setImmediate(next));
const settle = async () => { for (let i = 0; i < 80; i += 1) await turn(); };
let now = 1_000_000;
let timers = [];
Date.now = () => now;
globalThis.setTimeout = (run, wait) => { const timer = { at: now + wait, run }; timers.push(timer); return timer; };
globalThis.clearTimeout = (timer) => { timers = timers.filter((each) => each !== timer); };
AbortSignal.timeout = (wait) => {
  const late = new AbortController();
  setTimeout(() => late.abort(new DOMException("late", "TimeoutError")), wait).limit = true;
  return late.signal;
};
const pass = async (seconds) => {
  const end = now + seconds * 1000;
  for (;;) {
    const next = timers.filter((timer) => timer.at <= end).sort((a, b) => a.at - b.at)[0];
    if (!next) break;
    clearTimeout(next);
    now = Math.max(now, next.at);
    next.run();
    await settle();
  }
  now = end;
};
const calls = new Map();
let last = 0;
const asked = (result) => {
  const request = { result };
  queueMicrotask(() => request.onsuccess?.());
  return request;
};
const stores = {
  meta: { get: () => asked("ada"), put: () => asked() },
  calls: {
    count: () => asked(calls.size),
    get: (id) => asked(calls.get(id)),
    getAll: () => asked([...calls.values()]),
    add: (call) => { last += 1; calls.set(last, { ...call, id: last }); return asked(last); },
    put: (call) => { calls.set(call.id, call); return asked(call.id); },
    delete: (id) => { calls.delete(id); return asked(); },
  },
};
globalThis.indexedDB = { open: () => asked({ close() {}, transaction: (name) => {
  const transaction = { objectStore: () => stores[name] };
  turn().then(() => transaction.oncomplete());
  return transaction;
} }) };
const handlers = {};
globalThis.self = {
  location: new URL("https://example.test/_rn/sw.js"),
  addEventListener: (type, run) => { handlers[type] = run; },
  registration: {},
  clients: { matchAll: async () => [] },
};
let network;
const began = now;
// Each time the worker sent a queued call by itself: when, and which.
const sent = [];
globalThis.fetch = async (request, init) => {
  if (init) sent.push([(now - began) / 1000, Object.fromEntries(init.headers)["idempotency-key"]]);
  return network(init?.signal);
};
const none = async () => { throw new TypeError("no network"); };
const well = async () => new Response("{}");
const never = (signal) => new Promise((_, lost) => signal?.addEventListener("abort", () => lost(signal.reason)));
new Function(sw)();
const call = async (key) => {
  let answer;
  const request = new Request("https://example.test/_fn/f", { method: "POST", body: "{}", headers: { "idempotency-key": key } });
  handlers.fetch({ request, respondWith: (response) => { answer = response; }, waitUntil() {} });
  await settle();
  return (await answer).headers.get("x-rn-queued");
};
const page = async () => { handlers.message({ data: "rn:replay", waitUntil() {} }); await settle(); };
const left = () => [...calls.values()].map((call) => [call.key, call.stale ?? false]);
const tell = (value) => process.stdout.write(JSON.stringify(value));
"#;

/// What `script` tells of the worker's queue, or `None` without node.
fn queue(script: &str) -> Option<Value> {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return None;
    }
    Some(run_node(&format!("{QUEUE}{script}"), &json!(rustnative_web::runtime::SW_JS)))
}

// Safari on the iPhone (safari-queue): a call whose answer was lost while the
// network stayed waited for the next page that started, for hours.
#[test]
fn a_call_whose_answer_was_lost_is_sent_again_though_no_page_asks() {
    let told = queue(
        r#"
network = none;
const queued = await call("a");
network = well;
await pass(600);
tell([queued, sent, left()]);
"#,
    );
    let Some(told) = told else { return };
    assert_eq!(told, json!(["1", [[5, "a"]], []]), "once, with its key");
}

// The review of the plan for it: a timer for each call would ask as many
// times as often.
#[test]
fn calls_made_offline_are_tried_together_and_ever_less_often() {
    let told = queue(
        r#"
network = none;
for (const key of "abcdefghij") { await call(key); await pass(0.1); }
await pass(599);
const offline = sent.splice(0);
network = well;
await page();
tell([offline, sent.map(([, key]) => key).join(""), left(), timers.filter((timer) => !timer.limit).length]);
"#,
    );
    let Some(told) = told else { return };
    let rounds: Vec<Value> =
        [5, 10, 20, 40, 80, 160, 320].iter().map(|at| json!([at, "a"])).collect();
    assert_eq!(told, json!([rounds, "abcdefghij", [], 0]));
}

// As above: a request that never ended held the queue for as long as the
// worker lived, with each call made after it.
#[test]
fn a_request_that_never_ends_holds_the_queue_up_for_a_while_only() {
    let told = queue(
        r#"
network = none;
await call("a");
network = never;
await pass(10);
network = none;
await call("b");
await page();
await pass(100);
const held = sent.length;
network = well;
await pass(600);
tell([held, sent, left()]);
"#,
    );
    let Some(told) = told else { return };
    assert_eq!(told, json!([1, [[5, "a"], [125, "a"], [125, "b"]], []]));
}

#[test]
fn a_slow_answer_to_a_queued_call_is_waited_for() {
    let told = queue(
        r#"
network = none;
await call("a");
network = (signal) => new Promise((come, lost) => {
  signal?.addEventListener("abort", () => lost(signal.reason));
  setTimeout(() => come(new Response("{}")), 110_000);
});
await pass(10);
// Kept while the queue is being emptied, which has not seen it.
network = none;
await call("b");
network = well;
await pass(600);
tell([sent, left()]);
"#,
    );
    let Some(told) = told else { return };
    assert_eq!(told, json!([[[5, "a"], [115, "b"]], []]));
}

// A body that never came was read as a refusal, and the call dropped.
#[test]
fn a_refusal_that_breaks_off_is_asked_for_again() {
    let told = queue(
        r#"
network = none;
await call("a");
network = async (signal) => new Response(new ReadableStream({
  start(body) { signal?.addEventListener("abort", () => body.error(signal.reason)); },
}), { status: 409 });
await pass(126);
const held = left();
network = async () => Response.json({ error: "version" }, { status: 409 });
await pass(600);
tell([held, sent, left()]);
"#,
    );
    let Some(told) = told else { return };
    assert_eq!(told, json!([[["a", false]], [[5, "a"], [130, "a"]], [["a", true]]]));
}

// Found in review (2ef2e50d): the round had cleared the timer, and a storage
// that failed in it set no other, so the call waited for a page again.
#[test]
fn a_storage_that_fails_during_a_round_holds_no_call_back() {
    let told = queue(
        r#"
const fail = (nth) => {
  const open = indexedDB.open;
  indexedDB.open = () => {
    nth -= 1;
    if (nth > 0) return open();
    indexedDB.open = open;
    const request = { error: new Error("the storage is gone") };
    queueMicrotask(() => request.onerror());
    return request;
  };
};
network = none;
await call("a");
network = well;
// As the round reads the calls.
fail(1);
await pass(600);
network = none;
await call("b");
// After the request: the wait it asked for was known, and lost.
fail(2);
await pass(20);
network = well;
await pass(580);
tell([sent, left()]);
"#,
    );
    let Some(told) = told else { return };
    assert_eq!(told, json!([[[65, "a"], [605, "b"], [665, "b"]], []]));
}

// As above: a timer stands still while the machine sleeps, and the clock does
// not, so a new call waited out the rest of an old call's hour.
#[test]
fn a_call_made_after_a_sleep_does_not_wait_for_the_timer_from_before() {
    let told = queue(
        r#"
network = none;
await call("a");
await pass(400);
for (const timer of timers) timer.at += 7_200_000;
now += 7_200_000;
await call("b");
network = well;
await pass(3600);
tell([sent.slice(-3), left()]);
"#,
    );
    let Some(told) = told else { return };
    assert_eq!(told, json!([[[320, "a"], [7605, "a"], [7605, "b"]], []]));
}

// Re-review N2: the runtime kept every island's state in the browser's
// storage by itself, a login form's password with it.
#[test]
fn a_masked_value_reaches_no_storage_however_the_page_is_left() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
const listeners = () => {
  const all = {};
  return { addEventListener: (type, run) => { (all[type] ??= []).push(run); }, fire: (type, event = {}) => { for (const run of all[type] ?? []) run(event); } };
};
class Part {
  constructor(tag) { Object.assign(this, { nodeType: 1, localName: tag, childNodes: [], parentNode: null, value: "", style: {}, dataset: {}, attrs: new Map() }, listeners()); }
  get id() { return this.attrs.get("id") ?? ""; }
  get type() { return this.attrs.get("type") ?? "text"; }
  get firstChild() { return this.childNodes[0] ?? null; }
  setAttribute(name, value) { this.attrs.set(name, String(value)); }
  removeAttribute(name) { this.attrs.delete(name); }
  getAttribute(name) { return this.attrs.get(name) ?? null; }
  getRootNode() { return document; }
  contains(other) { return other === this || this.childNodes.some((child) => child.contains?.(other)); }
  appendChild(child) { child.parentNode = this; this.childNodes.push(child); return child; }
  insertBefore(child, before) {
    this.childNodes = this.childNodes.filter((each) => each !== child);
    const at = before ? this.childNodes.indexOf(before) : this.childNodes.length;
    child.parentNode = this;
    this.childNodes.splice(at, 0, child);
  }
  get nextSibling() { return this.parentNode?.childNodes[this.parentNode.childNodes.indexOf(this) + 1] ?? null; }
  remove() { this.parentNode.childNodes = this.parentNode.childNodes.filter((each) => each !== this); }
  replaceWith(next) {
    next.parentNode = this.parentNode;
    if (this.parentNode) this.parentNode.childNodes = this.parentNode.childNodes.map((each) => (each === this ? next : each));
  }
  getRootNode() { return document; }
  find(key) { return this.id.endsWith(`-${key}`) ? this : this.childNodes.map((child) => child.find?.(key)).find(Boolean); }
}
class Storage extends Map {
  get length() { return this.size; }
  key(index) { return [...this.keys()][index]; }
  getItem(name) { return this.get(name) ?? null; }
  setItem(name, value) { this.set(name, String(value)); }
  removeItem(name) { this.delete(name); }
}
const module = (body) => `data:text/javascript,${encodeURIComponent(`export default (rn) => ({ name: "it", ${body} })`)}`;
const typed = 'update(state, event) { if (event.type === "TextChanged") state.anything = event.value; if (event.type === "Click") state.step = 2; },';
const field = (masked) => `rn.masked(rn.textInput("field", state.anything ?? ""), ${masked})`;
const islands = [
  // A password under a name that does not say so.
  module(`${typed} view(state) { return ${field(true)}; }`),
  // Its input is no longer shown when the page is left.
  module(`${typed} view(state) { return rn.column("all", [state.step === 2 ? rn.label("field", "Done") : ${field(true)}, rn.button("next", "Next")]); }`),
  // The component keeps the text and never gives it back.
  module(`${typed} view(state) { return rn.masked(rn.textInput("field", ""), true); }`),
  // An ordinary field, which is kept.
  module(`${typed} view(state) { return ${field(false)}; }`),
  // A field drawn empty, then shown in clear, then typed into.
  module(`${typed} view(state) { return rn.column("all", [${field("state.step !== 2")}, rn.button("next", "Show")]); }`),
].map((m, i) => ({ kind: "client", i, m, name: `it${i}`, s: {}, fresh: true, persist: true }));
const roots = islands.map(() => { const root = new Part("div"); new Part("body").appendChild(root); return root; });
const data = { textContent: JSON.stringify({ config: { dev: true, sw: "/sw.js" }, islands }) };
globalThis.sessionStorage = new Storage();
globalThis.localStorage = new Storage();
// What an earlier version of the runtime kept.
localStorage.setItem("rn:persist:it0", '{"anything":"hunter2"}');
const page = listeners();
const source = listeners();
const worker = { postMessage() {} };
globalThis.CSSStyleSheet = class { cssRules = []; insertRule() {} replaceSync() {} };
globalThis.CustomEvent = class {};
globalThis.EventSource = class { constructor() { return source; } };
globalThis.DOMParser = class { parseFromString() { return { title: "", getElementById: () => null, head: new Page(), body: new Part("body"), documentElement: new Part("html"), querySelectorAll: () => [] }; } };
class Page extends Part { querySelector() { return null; } querySelectorAll() { return []; } }
globalThis.window = page;
globalThis.addEventListener = page.addEventListener;
globalThis.scrollX = globalThis.scrollY = 0;
globalThis.scrollTo = () => {};
globalThis.location = new URL("https://example.test/");
location.reload = () => {};
globalThis.history = { state: null, replaceState(state) { this.state = state; }, pushState(state) { this.state = state; } };
Object.defineProperty(globalThis, "navigator", { value: { serviceWorker: { addEventListener() {}, register: async () => ({ waiting: worker, addEventListener() {} }) } } });
globalThis.fetch = async () => ({ headers: new Map([["content-type", "text/html"]]), text: async () => "" });
globalThis.document = {
  ...listeners(), dispatchEvent() {}, adoptedStyleSheets: [], activeElement: null, head: new Page(), body: new Part("body"), documentElement: new Part("html"),
  createElement: (tag) => new Part(tag), createTextNode: (text) => ({ nodeType: 3, nodeValue: text }),
  getElementById: (id) => (id === "rn-data" ? data : null),
  querySelector: (selector) => roots[Number(/data-rn-i="(\d+)"/.exec(selector)?.[1])] ?? null,
  querySelectorAll: () => [], importNode: (node) => node,
};
const settle = () => new Promise((done) => setTimeout(done, 5));
await rn.start();
await settle();
const out = { old: [...localStorage.values()] };
rn.islands[4].root.fire("click", { target: rn.islands[4].root.find("next") });
// The same, but drawn masked only by the server, before the client module
// takes over.
const root = new Part("div");
new Part("body").appendChild(root);
const shown = module(`${typed} view(state) { return ${field(false)}; }`);
rn.islands[5] = new LiveIsland({ i: 5, m: shown, s: {} }, root);
for (const type of ["password", "text"]) rn.islands[5].receive({ frame: "dom", acknowledged: 0, snapshot: {}, element: { t: "input", k: "field", a: [["id", "i5-field"], ["type", type]] } });
await rn.islands[5].handoff();
await settle();
out.shown = [rn.islands[4], rn.islands[5]].map((island) => island.root.find("field").type);
for (const [index, island] of rn.islands.entries()) {
  const target = island.root.find("field");
  target.value = index === 3 ? "kept" : "hunter2";
  island.root.fire("input", { target });
  await settle();
}
rn.islands[1].root.fire("click", { target: rn.islands[1].root.find("next") });
await settle();
out.persisted = Object.fromEntries(localStorage);
const left = async (how) => {
  sessionStorage.clear();
  await how();
  out[how.name] = [...sessionStorage].map(([name, value]) => (name === "rn:restore" ? JSON.parse(value)[1] : JSON.parse(value)).states);
  out[`${how.name} clear`] = ![...sessionStorage.values()].join().includes("hunter2");
};
await left(function pagehide() { page.fire("pagehide"); });
await left(function reload() { source.fire("reload"); });
await left(function update() { rn.applyUpdate(); });
await left(async function navigation() { await rn.go("https://example.test/next"); });
process.stdout.write(JSON.stringify(out), () => process.exit(0));
"#;
    let kept = json!([{ "3": { "state": { "anything": "kept" } } }]);
    assert_eq!(
        run_node(script, &json!([])),
        json!({
            "old": [],
            "shown": ["text", "text"],
            "persisted": { "rn:persist:it3": r#"{"state":{"anything":"kept"}}"# },
            "pagehide": kept, "pagehide clear": true,
            "reload": kept, "reload clear": true,
            "update": kept, "update clear": true,
            "navigation": kept, "navigation clear": true,
        })
    );
}

#[test]
fn hashing_and_number_formatting_agree_with_rust() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    // A deterministic spread of doubles: halves and ties, tiny and huge
    // magnitudes, negatives, and the classic 0.1 + 0.2.
    #[expect(
        clippy::excessive_precision,
        reason = "the ties are exact: their last digit is the one in question"
    )]
    let mut values: Vec<f64> = vec![
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        1.5,
        2.5,
        -2.5,
        0.125,
        0.375,
        1e21,
        1e22,
        1.5e300,
        1e-7,
        5e-324,
        0.1 + 0.2,
        123_456.789,
        -0.001,
        9_007_199_254_740_993.0,
        3.141_592_653_589_793,
        2.675,
        1.005,
        // Exactly halfway between two shortest forms: Rust takes the one away
        // from zero, JavaScript's `String` the even one. The first is the
        // generated test's seed 777 value (`0.1 * 9007199254740992.0`).
        900_719_925_474_099.25,
        -900_719_925_474_099.25,
        249_982_661_704_812.125,
        2_961_913_118_793.906_25,
        f64::from_bits(0x3f12_a000_0000_0000),
        // `f32` powers of two whose shortest form is the decimal above the
        // nearest one of its length (the interval is wider above).
        f64::from(f32::from_bits(0x0f80_0000)),
        f64::from(f32::from_bits(0x6b00_0000)),
        -f64::from(f32::from_bits(0x6c80_0000)),
    ];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    for _ in 0..400 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let exponent = i32::try_from(seed % 60).unwrap() - 30;
        let mantissa = f64::from(u32::try_from(seed >> 40).unwrap()) / 16_777_216.0;
        let sign = if seed & 1 == 0 { 1.0 } else { -1.0 };
        values.push(sign * mantissa * 10_f64.powi(exponent));
    }
    let expected: Vec<Value> = values
        .iter()
        .map(|value| {
            json!({
                "value": value,
                "negative_zero": value.to_bits() == (-0.0_f64).to_bits(),
                "display": format!("{value}"),
                "debug": format!("{value:?}"),
                "p0": format!("{value:.0}"),
                "p2": format!("{value:.2}"),
                "p5": format!("{value:.5}"),
                "f32": format!("{}", *value as f32),
            })
        })
        .collect();
    let strings = ["", "a", "héllo 🚀", "\u{feff} x \u{3000}", "Σίσυφος", "ﬁ"];
    let text: Vec<Value> = strings
        .iter()
        .map(|text| {
            json!({
                "text": text,
                "hash": rustnative_web::hash::cyrb53(text),
                "len": text.len(),
                "trim": text.trim(),
                "upper": text.to_uppercase(),
                "lower": text.to_lowercase(),
                "debug": format!("{text:?}"),
            })
        })
        .collect();
    let script = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
const input = JSON.parse(readFileSync(process.argv[2], "utf8"));
const floats = input.floats.map((c) => {
  const v = c.negative_zero ? -0 : c.value;
  return { display: rn.float(v, "f64"), debug: rn.debugFloat(v), p0: rn.fixed(v, 0), p2: rn.fixed(v, 2), p5: rn.fixed(v, 5), f32: rn.float(Math.fround(v), "f32") };
});
const text = input.text.map((c) => ({ hash: rn.cyrb53(c.text), len: rn.utf8len(c.text),
  trim: rn.trim(c.text), upper: c.text.toUpperCase(), lower: c.text.toLowerCase(), debug: rn.debugString(c.text, '"') }));
process.stdout.write(JSON.stringify({ floats, text }));
"#;
    let results = run_node(script, &json!({ "floats": expected, "text": text }));
    let mut failures = Vec::new();
    for (case, result) in expected.iter().zip(results["floats"].as_array().unwrap()) {
        for field in ["display", "debug", "p0", "p2", "p5", "f32"] {
            if case[field] != result[field] {
                failures.push(format!(
                    "{} {field}: rust {} js {}",
                    case["value"], case[field], result[field]
                ));
            }
        }
    }
    for (case, result) in text.iter().zip(results["text"].as_array().unwrap()) {
        for field in ["hash", "len", "trim", "upper", "lower", "debug"] {
            if case[field] != result[field] {
                failures.push(format!(
                    "{:?} {field}: rust {} js {}",
                    case["text"], case[field], result[field]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.join("\n"));
}

// L1-F17: the runtime writes the family a client module gives it.
#[test]
fn a_family_list_is_written_alike_in_both_languages() {
    const PARTS: [&str; 48] = [
        "Inter",
        "serif",
        "SERIF",
        "ui-",
        "monospace",
        "inherit",
        "revert-layer",
        "default",
        "a",
        "_",
        "46",
        "D800",
        "110000",
        "é",
        "日本",
        "😀",
        "\u{85}",
        "\u{feff}",
        "\u{a0}",
        "\0",
        "\u{1}",
        " ",
        " ",
        "\t",
        "\n",
        "\r",
        "\r\n",
        "\u{c}",
        ",",
        ",",
        ", ",
        "\"",
        "\"",
        "'",
        "'",
        "\\",
        "\\",
        "\\46 ",
        "\\0",
        ";",
        "{",
        "}",
        "(",
        "/*",
        "*/",
        "&",
        "<",
        ":",
    ];
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed >> 33).unwrap() % below
    };
    let mut texts = vec![String::new()];
    for _ in 0..40_000 {
        // Half of them of what a list is made of, or few would be one.
        let few = next(2) == 0;
        let mut text = String::new();
        for _ in 0..=next(7) {
            let part = if few {
                ["Inter", "serif", "\\", "\\73 ", " ", ", ", "\"", "\"A, B\"", "'b'", "é"][next(10)]
            } else {
                PARTS[next(PARTS.len())]
            };
            text.push_str(part);
        }
        texts.push(text);
    }
    let lists = texts.iter().filter(|text| rustnative_style::family::parse_families(text).is_ok());
    assert!(lists.count() > 5000, "too few of the texts are lists");
    let script = r#"
import { fontFamilies } from "./rn.mjs";
import { readFileSync } from "node:fs";
process.stdout.write(JSON.stringify(JSON.parse(readFileSync(process.argv[2], "utf8")).map(fontFamilies)));
"#;
    let written = run_node(script, &json!(texts));
    let written = written.as_array().unwrap();
    assert_eq!(written.len(), texts.len());
    for (text, js) in texts.iter().zip(written) {
        assert_eq!(js, &json!(rustnative_style::web::font_families(text)), "{text:?}");
    }
}

/// U36 R2, R3: every kind of island hears the focus the page has already as
/// it takes over, and of text composed in a field its new value alone. (A
/// component heard the composition and the text it committed as well.)
#[test]
fn an_island_hears_the_focus_it_finds_and_composed_text_as_a_change() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
globalThis.addEventListener = () => {};
const wasm = (await import("./rn-wasm.mjs")).default(rn);
const heardBy = (make) => {
  const handlers = {};
  const root = {
    nodeType: 3, nodeValue: "shown", parentNode: null,
    addEventListener: (type, handler) => { (handlers[type] ??= []).push(handler); },
  };
  const field = { nodeType: 1, id: "i0-name", localName: "input", type: "text", value: "", parentNode: root, getAttribute: () => null };
  root.getRootNode = () => ({ activeElement: field });
  const heard = [];
  const island = make(root, (event) => { heard.push(event); });
  island.realize = () => "shown";
  island.schedule = () => {};
  island.attach();
  const fire = (type, data) => { for (const handler of handlers[type] ?? []) handler({ target: field, data }); };
  fire("compositionstart", "");
  fire("compositionupdate", "に");
  field.value = "日本";
  fire("input", "日本");
  fire("compositionend", "日本");
  return heard;
};
const spec = { i: 0, component: "c", s: null };
globalThis.location = { href: "http://site/" };
process.stdout.write(JSON.stringify([
  heardBy((root, hear) => new rn.Island(0, { update: (_, event) => hear(event) }, null, root, { t: "root" })),
  heardBy((root, hear) => Object.assign(new wasm.WasmIsland(spec, root), { subtree: { dispatch: hear } })),
  heardBy((root, hear) => Object.assign(new wasm.WorkerIsland(spec, root), { sent: 0, worker: { postMessage: ({ event }) => hear(event) } })),
]));
"#;
    let expected = json!([
        { "type": "FocusGained", "target": "name" },
        { "type": "TextChanged", "target": "name", "value": "日本" },
    ]);
    assert_eq!(run_node(script, &Value::Null), json!([expected, expected, expected]));
}

/// A page of one node that a person types in, without a browser. `modern`: it
/// has `EditContext`. `ime` changes the input method's text as a keyboard
/// does, and tells of it as each kind of browser does.
const EDITOR_PAGE: &str = r#"
import * as rn from "./rn.mjs";
const on_a = (platform) => { Object.defineProperty(globalThis, "navigator", { value: { platform }, configurable: true }); };
on_a("Win32");
globalThis.DOMRect = class { constructor(x, y, width, height) { Object.assign(this, { x, y, width, height }); } };
globalThis.CSSStyleSheet = class {};
globalThis.innerWidth = globalThis.innerHeight = 600;
globalThis.addEventListener = () => {};
const listeners = () => {
  const handlers = {};
  return {
    addEventListener: (type, handler, { signal } = {}) => { (handlers[type] ??= []).push((event) => { if (!signal?.aborted) handler(event); }); },
    fire: (type, event = {}) => { for (const handler of handlers[type] ?? []) handler(event); },
  };
};
globalThis.EditContext = class {
  text = "";
  selectionStart = 0;
  constructor() { Object.assign(this, listeners()); }
  updateText(start, end, text) { this.text = this.text.slice(0, start) + text + this.text.slice(end); }
  updateSelection(start) { this.selectionStart = start; }
  updateControlBounds() {}
  updateSelectionBounds(rect) { this.caret = [rect.x, rect.y, rect.width, rect.height]; }
};
const element = (name) => ({
  localName: name, nodeType: 1, style: {}, childNodes: [], attributes: {}, textContent: "",
  setAttribute(key, value) { this.attributes[key] = value; },
  getAttribute(key) { return this.attributes[key] ?? null; },
  append(...nodes) { for (const node of nodes) { this.childNodes.push(node); node.parent = this; } },
  prepend(node) { this.childNodes.unshift(node); node.parent = this; },
  get firstChild() { return this.childNodes[0]; },
  contains(node) { return this.childNodes.includes(node); },
  getRootNode() { return this.parent; },
  // Within one shadow root: the field that had the focus loses it.
  focus() {
    const { parent } = this;
    if (parent.activeElement === this || !parent.contains(this)) return;
    const before = parent.activeElement;
    parent.activeElement = this;
    before?.fire("focusout", { relatedTarget: this });
    this.fire("focus", { relatedTarget: before });
  },
  blur() { if (this.parent.activeElement === this) { this.parent.activeElement = null; this.fire("focusout", {}); } },
  remove() {
    const { parent } = this;
    if (!parent?.contains(this)) return;
    parent.childNodes.splice(parent.childNodes.indexOf(this), 1);
    if (parent.activeElement === this) parent.activeElement = null;
  },
});
const field = () => {
  let value = "";
  const made = Object.assign(element("textarea"), listeners(), { selectionStart: 0, getBoundingClientRect: () => ({ y: 0 }) });
  Object.defineProperty(made, "isConnected", { get: () => made.parent.contains(made) });
  // A new value puts the caret at its end.
  return Object.defineProperty(made, "value", { get: () => value, set(text) { value = text; made.selectionStart = text.length; } });
};
globalThis.document = { createElement: (name) => name === "textarea" ? field() : element(name), getElementById: () => null, adoptedStyleSheets: [], body: { appendChild() {} }, ...listeners() };
const page = (modern) => {
  const root = { nodeType: 3, nodeValue: "shown", parentNode: null, contains: () => true, ...listeners() };
  const node = {
    ...element("div"), id: "i0-editor", parentNode: root, isConnected: true, takes: true,
    ariaLabel: "Notes", ariaLabelledByElements: ["a heading"],
    // It is in no bar, and only the selector of editable nodes has a `not`.
    matches(selector) { return this.takes && /not\((.*)\)/.exec(selector)?.[1].split(",").includes(this.localName) === false; },
    getBoundingClientRect: () => ({ x: 100, y: 200, width: 300, height: 150, right: 400, bottom: 350 }),
    scrollLeft: 0, scrollTop: 0, parentElement: null,
    closest(selector) { return selector.includes("textbox") ? this : null; },
    attachShadow() { return this.shadowRoot = element("shadow"); },
    ...(modern && { editContext: null }),
  };
  root.getRootNode = () => ({ activeElement: node });
  node.getRootNode = listeners;
  const buffer = () => modern ? node.editContext : node.shadowRoot.firstChild;
  // Whether the browser's own answer to the event was prevented. What hidden
  // field `from` says goes through that field to the node.
  const on = (type, event = {}, from = null) => {
    let prevented = false;
    let stopped = false;
    const shadow = node.shadowRoot;
    // The hidden field has lost the focus by then, or it is the first in the
    // shadow that gets it (`delegatesFocus`).
    if (type === "focusout" && shadow) { const field = shadow.activeElement; shadow.activeElement = null; field?.fire("focusout", {}); }
    if (type === "focusin" && shadow) shadow.activeElement = shadow.firstChild;
    const said = { type, target: node, clientY: 200, preventDefault() { prevented = true; }, stopPropagation() { stopped = true; }, ...event };
    from?.fire(type, said);
    if (!stopped) root.fire(type, said);
    return prevented;
  };
  const text = () => buffer().text ?? buffer().value;
  let from = 0;
  const put = (text, caret = text.length) => {
    const to = buffer();
    if (modern) to.text = text; else to.value = text;
    to.selectionStart = caret;
    if (modern) to.fire("textupdate"); else on("input", {}, to);
  };
  const step = (type) => { if (modern) buffer().fire(type); else on(type, {}, buffer()); };
  const ime = {
    type: (typed) => put(text() + typed),
    // `back` units before the caret, or what there is of them, give way.
    // Where there is nothing to do nothing is said.
    replace: (back, typed) => { if (text() || typed) put(text().slice(0, Math.max(0, text().length - back)) + typed); },
    // Composes, from `back` units before the caret.
    start: (back = 0) => { from = text().length - back; step("compositionstart"); },
    update: (typed, caret = typed.length) => put(text().slice(0, from) + typed, from + caret),
    end: () => step("compositionend"),
  };
  const press = (key, held = {}) => on("keydown", { key, code: "", keyCode: 0, shiftKey: false, ctrlKey: false, altKey: false, metaKey: false, repeat: false, ...held });
  return { root, node, on, press, buffer, text, ime };
};
const island = (root, heard) => {
  const made = new rn.Island(0, { update: (_, event) => { heard.push(event); } }, null, root, { t: "root" });
  made.realize = () => "shown";
  made.schedule = () => {};
  made.attach();
  return made;
};
"#;

/// Runs `script` with [`EDITOR_PAGE`].
fn in_an_editor(script: &str) -> Value {
    run_node(&format!("{EDITOR_PAGE}{script}"), &Value::Null)
}

fn step(composition: &Value) -> Value {
    json!({ "type": "Composition", "composition": composition })
}

fn typed(text: &str) -> Value {
    json!({ "type": "TextInput", "text": text })
}

fn pressed(key: &str) -> Value {
    json!({
        "type": "KeyDown", "key": key, "repeated": false,
        "modifiers": { "shift": false, "ctrl": false, "alt": false, "meta": false },
    })
}

/// L6-F66, U41b: a node that draws its own text is composed in and typed in
/// where the browser has an `EditContext` and where a hidden field stands in
/// for one, alike: the core's sessions, the caret's place, and what a loss of
/// focus or of the right to type ends. (Nothing composed in such a node
/// arrived at all.)
#[test]
fn a_node_that_draws_its_own_text_is_typed_and_composed_in_alike_either_way() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
const wasm = (await import("./rn-wasm.mjs")).default(rn);
const out = {};
for (const modern of [true, false]) {
  const { root, node, on, buffer, ime } = page(modern);
  const heard = [];
  const host = island(root, heard);
  const did = (act) => { heard.length = 0; act(); return heard.map(({ target, ...event }) => event); };
  const caret = () => {
    if (modern) return buffer().caret;
    const { left, top, height } = buffer().style;
    // In the node, which is 300 by 150.
    const [x, y] = [[left, 300], [top, 150]].map(([place, all]) => {
      const [, scrolled, least, at, size] = /^calc\((.+)px \+ clamp\((.+)px,(.+)px,100% - (.+)px\)\)$/.exec(place).map(Number);
      return scrolled + Math.max(least, Math.min(at, all - size));
    });
    return [x, y, 1, parseFloat(height)];
  };
  const said = {};
  said.corner = caret();
  host.caret("editor", [12, 30, 1, 20]);
  said.caret = caret();
  said.composed = did(() => { ime.start(); ime.update("に"); ime.update("𠮷野", 2); ime.end(); });
  said.typed = did(() => { ime.type("a"); ime.type("b"); });
  said.cancelled = did(() => { ime.start(); ime.update("か"); ime.update(""); ime.end(); });
  // A hidden field's word is told once the browser has ended it.
  said.left = did(() => { ime.start(); ime.update("か"); const at = buffer(); on("focusout"); if (!modern) on("compositionend", {}, at); });
  on("focusin");
  said.refused = did(() => { ime.start(); ime.update("か"); node.takes = false; host.edit(); });
  node.takes = true;
  host.edit();
  said.again = did(() => ime.type("a"));
  if (!modern) {
    const field = buffer();
    // It scrolls with what the node shows, and stays in it.
    node.scrollTop = 40;
    host.caret("editor", [500, 900, 1, 20]);
    said.scrolled = caret();
    said.field = [field.localName, node.shadowRoot.activeElement === field, field.ariaLabel, field.ariaLabelledByElements];
  }
  out[modern ? "edit_context" : "hidden_field"] = said;
}
// A button that says it is a text box is the browser's.
out.others = ["button", "a"].map((name) => {
  const { root, node, on } = page(true);
  node.localName = name;
  island(root, []);
  return node.editContext;
});
// Where the server, and a WebAssembly module, say the caret is.
const live = new LiveIsland({ i: 0, s: null }, { nodeType: 3 });
live.root.getRootNode = () => ({ activeElement: null });
live.receive({ frame: "caret", target: "editor", area: [12, 30, 1, 20] });
const subtree = new wasm.WasmIsland({ i: 0, component: "notes", s: null }, { nodeType: 3 });
subtree.latest = { element: "shown", carets: [["editor", [1, 2, 3, 4]]] };
subtree.realize();
out.told = [[...live.carets], [...subtree.carets]];
process.stdout.write(JSON.stringify(out));
"#;
    let updated =
        |text: &str, cursor: usize| step(&json!({ "Updated": { "text": text, "cursor": cursor } }));
    let committed = |text: &str| step(&json!({ "Committed": { "text": text } }));
    let started = step(&json!("Started"));
    let cancelled = step(&json!("Cancelled"));
    let heard = |corner: Value| {
        json!({
            "corner": corner,
            "caret": [112, 230, 1, 20],
            // The cursor counts characters.
            "composed": [
                started, updated("に", 1), updated("𠮷野", 1), committed("𠮷野"), typed("𠮷野"),
            ],
            "typed": [typed("a"), typed("b")],
            "cancelled": [started, updated("か", 1), updated("", 0), cancelled],
            // What the person composed is theirs, before the focus goes.
            "left": [
                started, updated("か", 1), committed("か"), typed("か"), { "type": "FocusLost" },
            ],
            "refused": [started, updated("か", 1), cancelled],
            "again": [typed("a")],
        })
    };
    // The field that nobody sees is in the node, with a pixel before it.
    let mut hidden = heard(json!([1, 0, 1, 20]));
    hidden["caret"] = json!([12, 30, 1, 20]);
    hidden["scrolled"] = json!([299, 170, 1, 20]);
    // It has the focus and the node's name.
    hidden["field"] = json!(["textarea", true, "Notes", ["a heading"]]);
    assert_eq!(
        in_an_editor(script),
        json!({
            "edit_context": heard(json!([100, 200, 300, 150])),
            "hidden_field": hidden,
            "others": [null, null],
            "told": [[["editor", [12, 30, 1, 20]]], [["editor", [1, 2, 3, 4]]]],
        })
    );
}

/// U41b review, I2: a keyboard that changes text it typed before (a syllable
/// that grows, an accent, a corrected word) changes the component's the same
/// way, a Backspace for each character it takes. (Its text was empty after
/// every letter: Hangul on an iPhone was "ㅎ하", and Backspace on some
/// Android keyboards nothing.)
#[test]
fn a_keyboard_that_changes_what_it_typed_changes_the_components_text() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const out = [];
for (const modern of [true, false]) {
  const { root, node, on, press, buffer, text, ime } = page(modern);
  const heard = [];
  const host = island(root, heard);
  // From an empty text, each time.
  const did = (act) => { on("pointerdown"); heard.length = 0; act(); return heard.map(({ target, ...event }) => event); };
  const said = {};
  said.hangul = did(() => { ime.type("ㅎ"); ime.replace(1, "하"); ime.replace(1, "한"); });
  said.accent = did(() => { ime.type("e"); ime.replace(1, "é"); });
  said.corrected = did(() => { ime.type("teh"); ime.replace(3, "the "); });
  said.surrounding = did(() => { ime.type("abc"); ime.replace(2, ""); });
  said.past = did(() => { ime.type("a"); ime.replace(9, ""); ime.replace(9, ""); ime.replace(1, ""); ime.type("b"); });
  said.characters = did(() => { ime.type("👩‍👧"); ime.replace(5, ""); ime.type("e\u0301"); ime.replace(2, ""); });
  said.mark = did(() => { ime.type("\u0301"); ime.replace(1, ""); });
  // A space the person typed is theirs, and may be marked.
  said.space = did(() => { ime.type(" \u0301"); ime.replace(2, ""); });
  // Past the limit the word being typed is still there to correct, and no cut
  // is in a character.
  said.word = did(() => { ime.type("word ".repeat(19) + "correctd"); ime.replace(8, "corrected"); }).slice(1);
  said.spaced = did(() => { ime.type("word ".repeat(18) + "correctd  "); ime.replace(10, "corrected  "); }).slice(1);
  said.marked = did(() => { ime.type("कि".repeat(50)); ime.replace(1, "ी"); }).slice(1);
  // A word that was typed is composed again.
  said.recomposed = did(() => { ime.type("hello"); ime.start(5); ime.update("hell"); ime.update("help"); ime.end(); ime.type(" "); });
  // The input method's text after what may have moved the caret.
  const after = (act) => { on("pointerdown"); ime.type("e"); act(); return text(); };
  const patched = (content) => { node.textContent = content; host.edit(); };
  said.text = {
    typed: after(() => {}),
    key: after(() => press("ArrowLeft")),
    all: after(() => press("a", { ctrlKey: true })),
    letter: after(() => press("a")),
    pointer: after(() => on("pointerdown")),
    focus: after(() => { on("focusout"); on("focusin"); }),
    echo: after(() => patched("e")),
    other: after(() => { patched("ee"); patched("something else"); }),
    long: after(() => ime.type("a".repeat(100))),
    composing: after(() => { ime.start(); ime.update("か"); patched("e か"); patched("another"); }),
  };
  ime.end();
  // A press commits what is composed where it was. What the input method says
  // of it after that goes nowhere from an `EditContext`; in a hidden field it
  // is the letter that was typed last, which comes late.
  const old = buffer();
  said.press = did(() => {
    ime.start(); ime.update("hello");
    on("pointerdown");
    if (modern) { old.text = " hello x"; old.fire("textupdate"); old.fire("compositionend"); }
    else { old.value = " hello x"; on("input", {}, old); on("compositionend", {}, old); }
    ime.type("b");
  }).map(({ type, text, composition }) => text ?? composition ?? type);
  // What is composed while the node takes no text is told to nobody, also once
  // it takes text again.
  said.readOnly = did(() => {
    node.takes = false;
    ime.start(); ime.update("か"); ime.end();
    node.takes = true;
    ime.type("b");
  });
  // The browser's own shortcuts are left to it, off a Mac, and the caret may
  // have moved all the same.
  const shortcuts = () => [["ArrowLeft", { altKey: true }], ["Home", { altKey: true }], ["PageDown", { ctrlKey: true }], ["ArrowLeft", { ctrlKey: true }], ["Backspace", { altKey: true }]]
    .map(([key, held]) => { ime.type("e"); return [press(key, held), text()]; });
  // On a Mac these with Ctrl move and delete in any field. With Cmd as well
  // they are the system's (full screen).
  const letters = (more) => [..."bfaepndhktoB"].filter((key) => { ime.type("e"); return press(key, { ctrlKey: true, ...more }) && text() === " "; }).join("");
  said.windows = shortcuts();
  said.windowsLetters = letters();
  on_a("MacIntel");
  said.mac = shortcuts();
  said.macLetters = [letters(), letters({ metaKey: true })];
  on_a("Win32");
  said.pressed = did(() => { said.prevented = [press("Backspace"), press("Enter"), press("a", { repeat: true })]; });
  said.refused = ["insertText", "insertReplacementText", "deleteContentBackward", "historyUndo", "insertFromPaste", "insertParagraph", "formatBold",
    "insertFromComposition", "deleteByComposition", "deleteByCut", "deleteByDrag"]
    .filter((inputType) => on("beforeinput", { inputType }));
  // What was typed does not stay in the page when the focus leaves, also once
  // the host has ended.
  const left = () => { ime.type("typed"); const old = buffer(); on("focusout"); return modern ? node.editContext : old.value; };
  said.left = [left() || null];
  on("focusin");
  ime.type("e");
  const field = buffer();
  host.end();
  on("focusout");
  if (!modern) said.left.push(field.value || null); else said.left.push(null);
  out.push(said);
}
process.stdout.write(JSON.stringify(out));
"#;
    let back = || pressed("Backspace");
    let started = step(&json!("Started"));
    let expected = |last: &str| {
        json!({
            "hangul": [typed("ㅎ"), back(), typed("하"), back(), typed("한")],
            "accent": [typed("e"), back(), typed("é")],
            "corrected": [typed("teh"), back(), back(), typed("he ")],
            "surrounding": [typed("abc"), back(), back()],
            // What was there before it is asked for a character at a time.
            "past": [typed("a"), back(), back(), back(), back(), typed("b")],
            "characters": [typed("👩‍👧"), back(), typed("e\u{301}"), back()],
            "mark": [typed("\u{301}"), back()],
            "space": [typed(" \u{301}"), back()],
            "word": [back(), typed("ed")],
            "spaced": [back(), back(), back(), typed("ed  ")],
            "marked": [back(), typed("की")],
            "recomposed": [
                typed("hello"), started, step(&json!("Cancelled")), back(), started,
                step(&json!("Cancelled")), back(), started, composing("p"), step(&json!({ "Committed": { "text": "p" } })), typed("p"), typed(" "),
            ],
            "text": {
                "typed": " e", "key": " ", "all": " ", "letter": " e", "pointer": " ", "focus": " ",
                "echo": " e", "other": " ", "long": format!(" {}", "a".repeat(30)), "composing": " eか",
            },
            "press": [
                "Started", { "Updated": { "text": "hello", "cursor": 5 } },
                { "Committed": { "text": last } }, last, "PointerDown", "b",
            ],
            "readOnly": [typed("b")],
            "windows": [[false, " "], [false, " "], [false, " "], [true, " "], [true, " "]],
            "mac": [[true, " "], [true, " "], [true, " "], [true, " "], [true, " "]],
            "windowsLetters": "a",
            "macLetters": ["bfaepndhktoB", "a"],
            "left": [null, null],
            "pressed": [pressed("Backspace"), pressed("Enter"), {
                "type": "KeyDown", "key": { "Character": "a" }, "repeated": true,
                "modifiers": { "shift": false, "ctrl": false, "alt": false, "meta": false },
            }],
            "prevented": [true, true, false],
            "refused": [
                "historyUndo", "insertFromPaste", "insertParagraph", "formatBold", "deleteByCut", "deleteByDrag",
            ],
        })
    };
    assert_eq!(in_an_editor(script), json!([expected("hello"), expected("hello x")]));
}

/// What Safari does to the hidden field, as its events came on an iPhone and
/// on a Mac: `iphone` and `mac` are what each says for a press, whose
/// `mousedown` puts the field's caret at its start. `key` types a letter or
/// Backspace where the caret is.
const SAFARI: &str = r#"
const safari = (kind = island) => {
  const the = page(false);
  const heard = [];
  const host = kind(the.root, heard);
  const { on, buffer } = the;
  const say = (type, event) => on(type, event, buffer());
  const down = () => { on("pointerdown"); on("mousedown"); buffer().selectionStart = 0; };
  const iphone = () => { on("pointerdown"); on("pointerup"); on("mousedown"); buffer().selectionStart = 0; on("mouseup"); on("click"); };
  const mac = () => { down(); on("pointerup"); on("mouseup"); on("click"); };
  // The browser's own change of the text at the caret, which it asks for first.
  const change = (inputType, back, text) => {
    if (say("beforeinput", { inputType })) return;
    const field = buffer();
    const at = field.selectionStart;
    const kept = field.value.slice(0, Math.max(0, at - back)) + text;
    field.value = kept + field.value.slice(at);
    field.selectionStart = kept.length;
    say("input", { inputType });
  };
  const press = (key, held) => the.press(key, held);
  const key = (text) => { if (!press(text)) change("insertText", 0, text); };
  const brief = ({ type, text, composition, key }) => text ?? composition ?? (type === "KeyDown" ? key : type);
  // A letter's own key is heard as well, and is not what is typed.
  const did = (act) => { heard.length = 0; act(); return heard.filter(({ type, key }) => !key?.Character && type !== "PointerUp").map(brief); };
  // The keys of a composition are the input method's.
  const compose = (word) => { press("Process", { keyCode: 229 }); the.ime.start(); the.ime.update(word); };
  return { ...the, host, heard, say, down, iphone, mac, change, press, key, did, compose };
};
// What Safari says of a composition it ends, in the field it was in.
const endedBy = (on) => (field) => {
  for (const [type, inputType] of [["beforeinput", "deleteCompositionText"], ["input", "deleteCompositionText"], ["beforeinput", "insertFromComposition"], ["input", "insertFromComposition"], ["compositionend"]]) on(type, { inputType }, field);
};
const timers = () => new Promise((done) => setTimeout(done, 5));
"#;

/// Safari's first run, A: a press in the editor moves the hidden field's caret
/// before its space, once `pointerdown` has gone by, and the next letter is a
/// letter all the same. (It was a Backspace and the letter with a space.)
#[test]
fn a_press_in_safari_leaves_the_hidden_field_ready_for_the_next_letter() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const out = {};
for (const press of ["iphone", "mac"]) {
  const the = safari();
  const { on, down, key, did, change, compose, ime, buffer } = the;
  const said = out[press] = {};
  said.pressed = did(() => { key("a"); key("b"); the[press](); key("c"); key("d"); });
  // The press that brings the focus back from another field.
  said.returned = did(() => {
    on("focusout"); on("pointerdown"); on("focusin"); buffer().selectionStart = 0; on("mousedown"); on("mouseup"); on("click");
    key("e");
  });
  // One that was no click: a drag, or one that is held.
  said.dragged = did(() => { down(); key("f"); });
  // Text that comes without a key: dictated.
  said.dictated = did(() => { the[press](); change("insertText", 0, "so"); });
  // One that lasts while a word is begun leaves the word alone.
  said.between = did(() => { down(); compose("に"); on("mouseup"); on("click"); ime.update("にほ"); ime.end(); key("g"); });
}
process.stdout.write(JSON.stringify(out));
"#;
    let updated = |text: &str| composing(text)["composition"].clone();
    let expected = json!({
        "pressed": ["a", "b", "PointerDown", "Click", "c", "d"],
        "returned": ["FocusLost", "PointerDown", "FocusGained", "Click", "e"],
        "dragged": ["PointerDown", "f"],
        "dictated": ["PointerDown", "Click", "so"],
        "between": [
            "PointerDown", "Started", updated("に"), "Click", updated("にほ"),
            { "Committed": { "text": "にほ" } }, "にほ", "g",
        ],
    });
    assert_eq!(
        in_an_editor(&format!("{SAFARI}{script}")),
        json!({ "iphone": expected, "mac": expected })
    );
}

/// Safari's first run, B: a press while a word is composed commits it and gives
/// the keyboard another field, and the one it leaves stays as it is until
/// Safari has ended the composition there, whenever that is: nothing it says
/// is told but the word as it is in the end, and then what the person did
/// since. (The field was emptied, and no key typed any more.)
#[test]
fn a_press_while_composing_gives_the_keyboard_a_field_of_its_own() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const { root, node, on, buffer, ime, iphone, key, did, compose, host } = safari();
const shadow = node.shadowRoot;
const fields = () => shadow.childNodes.filter(({ localName }) => localName === "textarea");
const ended = endedBy(on);
const out = {};
const first = buffer();
key("a");
compose("に");
out.press = did(iphone);
out.fields = [fields().length, buffer() !== first, shadow.activeElement === buffer(), first.value, buffer().value, first.tabIndex, first.ariaHidden];
// Another press, a letter and a new word before the first field is done.
out.typed = did(() => { iphone(); key("b"); compose("ほ"); });
out.late = did(() => ended(first));
out.word = did(() => { ime.update("ほん"); ime.end(); key("c"); });
out.kept = fields().length;
await timers();
out.gone = [fields().length, fields()[0] === buffer()];
// The focus goes with a word that Safari ends late: the text does not stay,
// nor does the field.
const second = buffer();
compose("か");
// The page hears nothing of that end: another editor may be composed in.
let ends = 0;
root.addEventListener("compositionend", () => { ends++; });
out.left = did(() => { on("focusout"); ended(second); });
out.ends = ends;
await timers();
out.emptied = [fields().length, fields().includes(second), buffer().value];
on("focusin");
// Or it is back before that, and a second word is pressed out of too.
const away = buffer();
compose("き");
on("focusout"); on("focusin");
const third = buffer();
out.back = did(() => { key("d"); compose("く"); iphone(); key("e"); });
out.open = [third !== away, buffer() !== third, fields().length];
out.both = did(() => { ended(third); ended(away); key("f"); });
await timers();
out.last = [fields().length, fields()[0] === buffer()];
// And after the host has ended nothing of it stays either.
compose("け");
const old = buffer();
host.end();
on("focusout");
ended(old);
await timers();
out.after = [fields().length, fields().includes(old), buffer().value];
process.stdout.write(JSON.stringify(out));
"#;
    let updated = |text: &str| composing(text)["composition"].clone();
    let committed = |text: &str| json!({ "Committed": { "text": text } });
    assert_eq!(
        in_an_editor(&format!("{SAFARI}{script}")),
        json!({
            "press": [],
            "fields": [2, true, true, " aに", " ", -1, "true"],
            "typed": [],
            "late": [
                committed("に"), "に", "PointerDown", "Click", "PointerDown", "Click", "b",
                "Started", updated("ほ"),
            ],
            "word": [updated("ほん"), committed("ほん"), "ほん", "c"],
            "kept": 2,
            "gone": [1, true],
            "left": [committed("か"), "か", "FocusLost"],
            "ends": 0,
            "emptied": [1, false, ""],
            "back": [],
            "open": [true, true, 3],
            "both": [
                committed("き"), "き", "FocusLost", "FocusGained", "d", "Started", updated("く"),
                committed("く"), "く", "PointerDown", "Click", "e", "f",
            ],
            "last": [1, true],
            "after": [1, false, ""],
        })
    );
}

/// U41b round 6: a field whose word was given up is over for good, whatever
/// gave it up: a node that takes no text now, a window that was left with the
/// focus in it, or another host in the place of the one it was typed in. The
/// keyboard is in another field then, what the old one says is told to nobody
/// but as the end of its word, and it goes when its composition does, however late.
#[test]
fn a_field_whose_word_was_given_up_is_over_for_good() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const out = {};
for (const way of ["readOnly", "window", "host"]) {
  const the = safari();
  const { root, node, on, buffer, host, heard, did, compose, key } = the;
  const shadow = node.shadowRoot;
  const old = buffer();
  compose("か");
  const said = out[way] = {};
  said.given = did(() => {
    if (way === "readOnly") { node.takes = false; host.edit(); node.takes = true; host.edit(); }
    // The focus is where it was for the page.
    if (way === "window") { old.fire("focusout", { relatedTarget: null }); root.fire("focusout", { type: "focusout", target: node }); }
    if (way === "host") { host.end(); island(root, heard); }
  });
  await timers();
  const place = () => [shadow.activeElement === buffer(), buffer() !== old, shadow.contains(old)];
  said.open = place();
  if (way === "window") on("focusin");
  said.ended = did(() => endedBy(on)(old));
  await timers();
  said.over = place();
  said.next = did(() => key("a"));
}
process.stdout.write(JSON.stringify(out));
"#;
    let expected = |given: Value, ended: Value| json!({ "given": given, "open": [true, true, true], "ended": ended, "over": [true, true, false], "next": ["a"] });
    assert_eq!(
        in_an_editor(&format!("{SAFARI}{script}")),
        json!({
            "readOnly": expected(json!(["Cancelled"]), json!([])),
            // The word is told as it ends, and what came after it.
            "window": expected(
                json!([]),
                json!([{ "Committed": { "text": "か" } }, "か", "FocusLost", "FocusGained"]),
            ),
            "host": expected(json!(["FocusGained"]), json!([])),
        })
    );
}

/// Safari's first run, C: a Backspace takes of what is typed what it takes in
/// any field, in Hangul a letter of the syllable. With nothing typed there,
/// or where the session has a command for the key, it is the key as before.
/// (The island took a syllable, a live editor one from the second on.)
#[test]
fn a_backspace_takes_of_what_is_typed_what_the_browsers_own_field_does() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
globalThis.addEventListener = () => {};
globalThis.requestAnimationFrame = () => {};
globalThis.innerWidth = globalThis.innerHeight = 600;
globalThis.matchMedia = () => ({ matches: false, addEventListener() {} });
globalThis.getComputedStyle = () => ({});
const live = (root, heard) => {
  const host = new LiveIsland({ i: 0, s: null }, root);
  host.socket = { readyState: 1, close() {}, send(text) { const { event } = JSON.parse(text); if (event) heard.push(event.composition?.Committed ?? { type: event.key ? "KeyDown" : event.event, key: event.key }); } };
  host.receive({ frame: "welcome", session: "s", secret: "t" });
  host.listen();
  return host;
};
const out = [];
for (const kind of [island, live]) {
  const { node, on, press, key, did, change, host, iphone } = safari(kind);
  document.activeElement = node;
  // As the log has it: the syllable goes, and what is left of it comes.
  const back = (left = "") => { const prevented = press("Backspace"); if (!prevented) { change("deleteContentBackward", 1, ""); if (left) change("insertText", 0, left); } return prevented; };
  // The component's text, from what it hears.
  let text = [];
  const shown = (act) => { for (const heard of did(act)) if (heard === "Backspace") text.pop(); else if (!/^[A-Z]/.test(heard)) text.push(...heard); return text.join(""); };
  const said = {};
  said.typed = shown(() => { key("한"); key("글"); });
  said.backs = [shown(() => back("그")), shown(() => back("ㄱ")), shown(() => back()), shown(() => back("하"))];
  // Held, the browser takes words from some time on.
  said.held = shown(() => { key("a"); key(" "); key("b"); key("c"); press("Backspace"); change("deleteWordBackward", 2, ""); });
  // Nothing is typed there any more: the key itself, once.
  iphone();
  said.past = did(() => { said.prevented = back(); });
  key("d");
  said.withCtrl = did(() => { press("Backspace", { ctrlKey: true }); });
  // Nor is it the field's where the node takes no text for now, or is not the
  // one that has the key. What the field was given then is told to nobody.
  key("g");
  const button = { id: "i0-add", localName: "button", parentNode: node.parentNode, getAttribute: () => null, matches: () => false, closest: () => null };
  said.elsewhere = did(() => { press("Backspace", { target: button }); });
  node.takes = false;
  said.readOnly = did(() => { back(); change("insertText", 0, "x"); });
  node.takes = true;
  said.again = did(() => { key("h"); });
  if (kind === live) {
    host.shortcuts = [["Backspace", { shift: false, ctrl: false, alt: false, meta: false }]];
    key("e");
    said.declared = did(() => { said.command = back(); });
  }
  out.push(said);
}
process.stdout.write(JSON.stringify(out));
process.exit();
"#;
    let mut expected = json!({
        "typed": "한글",
        "backs": ["한그", "한ㄱ", "한", "하"],
        "held": "하a ",
        "past": ["Backspace"],
        "prevented": true,
        "withCtrl": ["Backspace"],
        "elsewhere": ["Backspace"],
        "readOnly": ["Backspace"],
        "again": ["h"],
    });
    let island = expected.clone();
    // A session has no command for either: the field's change tells it.
    expected["prevented"] = json!(false);
    for key in ["withCtrl", "elsewhere", "readOnly"] {
        expected[key] = json!([]);
    }
    expected["declared"] = json!(["Backspace"]);
    expected["command"] = json!(true);
    assert_eq!(in_an_editor(&format!("{SAFARI}{script}")), json!([island, expected]));
}

/// What is composed is `text`, with the caret after it.
fn composing(text: &str) -> Value {
    step(&json!({ "Updated": { "text": text, "cursor": text.chars().count() } }))
}

/// U41b review, I1, L2 to L4: the editor of a Live subtree. A client module
/// that takes over is typed in at once (the text went to the session that had
/// ended); a session is sent the Backspace a keyboard's change makes, a paste,
/// each move of the focus in its place, and what is typed with no connection
/// as one text for each stretch.
#[test]
fn a_live_editor_sends_what_is_typed_and_gives_it_to_the_client_module_that_takes_over() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
globalThis.addEventListener = () => {};
globalThis.requestAnimationFrame = () => {};
globalThis.innerWidth = globalThis.innerHeight = 600;
globalThis.matchMedia = () => ({ matches: false, addEventListener() {} });
globalThis.getComputedStyle = () => ({});
const out = [];
for (const modern of [true, false]) {
  const { root, node, on, press, buffer, ime } = page(modern);
  document.activeElement = node;
  const live = new LiveIsland({ i: 0, s: null }, root);
  live.listen();
  const wire = [];
  const socket = { readyState: 1, close() {}, send: (text) => { wire.push(JSON.parse(text)); } };
  const said = {};
  const brief = ({ frame, event, focused, sequence }) => frame === "host" ? `focus ${focused}` : `${sequence} ${event.key ?? JSON.stringify(event.composition)}`;
  const sent = () => wire.splice(0).map(brief);
  const leave = () => { document.activeElement = null; on("focusout"); };
  const enter = () => { document.activeElement = node; on("focusin"); };
  // No connection yet.
  ime.type("a"); ime.type("b");
  leave(); enter();
  ime.type("c"); ime.type("d");
  live.socket = socket;
  live.receive({ frame: "welcome", session: "s", secret: "t" });
  said.waited = sent();
  live.tellHost();
  said.known = sent();
  // Each text is sent as it is typed, and none is joined to one that was.
  ime.type("e"); leave(); enter(); ime.type("f");
  said.connected = sent();
  live.socket = null;
  ime.type("g"); ime.type("h");
  said.lost = live.unacknowledged.slice(-2).map(([event, sequence]) => brief({ event, sequence }));
  live.socket = socket;
  live.receive({ frame: "welcome", session: "another", secret: "t" });
  sent();
  // Until its first frame the screen is the other session's.
  document.dispatchEvent = live.show = () => {};
  ime.type("lost");
  live.receive({ frame: "dom", element: { t: "div" }, acknowledged: 0 });
  said.other = sent();
  ime.replace(1, "H");
  // The session has no command for the first, which changes the text instead.
  // Nor for a Mac's Ctrl+H, which is one. Ctrl+D deletes what is after the
  // caret: of that the field has nothing.
  said.kept = [press("Backspace")];
  on_a("MacIntel");
  said.kept.push(press("h", { ctrlKey: true }), press("d", { ctrlKey: true }));
  on_a("Win32");
  ime.replace(1, "");
  live.shortcuts = [["Backspace", { shift: false, ctrl: false, alt: false, meta: false }]];
  said.kept.push(press("Backspace"), on("paste", { clipboardData: { getData: () => "x\ny" } }));
  said.edited = sent();
  on("paste", { clipboardData: { getData: () => "z".repeat(90000) } });
  said.parts = wire.splice(0).map(({ event }) => event.composition.Committed.text.length);
  // The client module takes over in the editor.
  const old = buffer();
  live.end();
  const heard = [];
  island(root, heard);
  heard.length = 0;
  ime.type("i");
  ime.start(); ime.update("j"); ime.end();
  if (modern) { old.text = " k"; old.fire("textupdate"); old.fire("compositionstart"); }
  said.after = [heard.map(({ type, text }) => text ?? type), sent(), live.composing];
  out.push(said);
}
process.stdout.write(JSON.stringify(out));
"#;
    let text = |sequence: usize, text: &str| {
        format!("{sequence} {}", json!({ "Committed": { "text": text } }))
    };
    let expected = json!({
        "waited": [text(1, "ab"), "focus null", "focus editor", text(2, "cd")],
        "known": ["focus editor"],
        "connected": [text(3, "e"), "focus null", "focus editor", text(4, "f")],
        "lost": [text(4, "f"), text(5, "gh")],
        "other": [],
        "edited": [
            "6 Backspace", text(7, "H"), "8 Backspace", "9 Backspace", text(10, "x\ny"),
        ],
        "kept": [false, false, true, true, true],
        "parts": [40000, 40000, 10000],
        "after": [["i", "Composition", "Composition", "Composition", "j"], [], null],
    });
    assert_eq!(in_an_editor(script), json!([expected, expected]));
}

/// U41b re-review, R1, R3, R6: with no connection a composed word is part of
/// one text, sizes push out no move of the focus, and a client module that
/// takes over before there was a session hears typed text. (A word was an
/// event for each letter and two more, and of 30 words 18 were kept.)
#[test]
fn what_is_composed_offline_is_one_text_for_each_stay_in_the_editor() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
const LiveIsland = (await import("./rn-live.mjs")).default(rn);
let resized = 0;
globalThis.addEventListener = (type) => { resized += type === "resize"; };
globalThis.requestAnimationFrame = () => {};
globalThis.innerWidth = globalThis.innerHeight = 600;
globalThis.matchMedia = () => ({ matches: false, addEventListener() {} });
globalThis.getComputedStyle = () => ({});
globalThis.location = { href: "http://site/" };
globalThis.WebSocket = class { close() {} };
let refused = 0;
document.dispatchEvent = ({ type }) => { refused += type === "rn:live-refused"; };
const out = [];
for (const modern of [true, false]) {
  const { root, node, on, press, ime } = page(modern);
  document.activeElement = node;
  const live = new LiveIsland({ i: 0, s: null, url: "/live" }, root);
  resized = 0;
  live.begin();
  // As when its root is another.
  live.listen();
  const wire = [];
  const socket = { readyState: 1, close() {}, send: (text) => { wire.push(JSON.parse(text)); } };
  const brief = ({ frame, event, focused, sequence }) => frame === "host" ? `focus ${focused}` : event.composition ?? event.key;
  const kept = () => live.unacknowledged.map(([event]) => brief({ event }));
  const leave = () => { document.activeElement = null; on("focusout"); };
  const enter = () => { document.activeElement = node; on("focusin"); };
  const compose = (word) => { ime.start(); for (let end = 1; end <= word.length; end++) ime.update(word.slice(0, end)); };
  const said = { listeners: resized };
  live.tellHost();
  for (let word = 0; word < 30; word++) {
    compose("hello");
    // The keyboard's coming resizes the page, and moves no focus.
    innerHeight = 400 + word; live.tellHost();
    ime.end(); ime.type(" ");
  }
  said.words = [kept(), refused];
  compose("oh"); ime.update(""); ime.end();
  said.nothing = kept().length;
  leave(); enter();
  for (let size = 0; size < 70; size++) { innerWidth = size; live.tellHost(); }
  ime.type("b"); leave(); enter();
  compose("wor");
  said.moves = live.moves.map(([facts]) => brief(facts));
  said.width = live.moves[2][0].viewport[0];
  live.socket = socket;
  live.receive({ frame: "welcome", session: "s", secret: "t" });
  said.sent = wire.splice(0).map(brief).slice(1);
  // It has heard this one begin, so it hears it end.
  live.socket = null;
  ime.update("worl"); ime.update("world"); ime.end();
  innerHeight = 1; live.tellHost();
  ime.type("!");
  said.heard = kept().slice(-4);
  live.end();

  // A client module that takes over with no session before it.
  const second = page(modern);
  document.activeElement = second.node;
  const early = new LiveIsland({ i: 0, s: null, m: "data:text/javascript,export default () => globalThis.module" }, second.root);
  early.listen();
  second.ime.type("a");
  second.ime.start(); second.ime.update("b"); second.ime.end();
  const heard = [];
  globalThis.module = { name: "pad", update: (_, event) => { heard.push(event.text ?? event.type); } };
  rn.Island.prototype.realize = () => "shown";
  rn.Island.prototype.schedule = () => {};
  await early.load();
  said.early = heard;
  out.push(said);
}
process.stdout.write(JSON.stringify(out));
process.exit();
"#;
    let done = |text: &str| json!({ "Committed": { "text": text } });
    let now = |text: &str| json!({ "Updated": { "text": text, "cursor": text.len() } });
    let words = "hello ".repeat(30);
    let expected = json!({
        "listeners": 1,
        "words": [[done(&words)], 0],
        "nothing": 1,
        "moves": ["focus editor", "focus null", "focus editor", "focus null", "focus editor"],
        // The last of the 70 sizes, with the move they came after.
        "width": 69,
        "sent": [
            done(&words), "focus null", "focus editor", done("b"), "focus null", "focus editor",
            "Started", now("wor"),
        ],
        "heard": ["Started", now("wor"), now("world"), done("world!")],
        "early": ["FocusGained", "ab"],
    });
    assert_eq!(in_an_editor(script), json!([expected, expected]));
}

/// U36 M6: a shortcut is the same key on every layout.
#[test]
fn a_key_held_with_a_command_modifier_is_the_latin_letter_of_its_key() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const press = (key, code, held = {}, altGraph = false) =>
  rn.keyCode({ key, code, ...held, getModifierState: (name) => name === "AltGraph" && altGraph });
process.stdout.write(JSON.stringify([
  press("с", "KeyC", { ctrlKey: true }),
  press("å", "KeyA", { altKey: true }),
  press("с", "KeyC"),
  press("a", "KeyQ", { ctrlKey: true }),
  press("ł", "KeyL", { ctrlKey: true, altKey: true }, true),
  press("Enter", "Enter", { ctrlKey: true }),
]));
"#;
    let keys = run_node(script, &Value::Null);
    let character = |character: &str| json!({ "Character": character });
    assert_eq!(
        keys,
        json!([
            // Russian Ctrl+C; Option+A on a Mac; the letter as typed.
            character("c"),
            character("a"),
            character("с"),
            // A French keyboard's Ctrl+A is where English has Q.
            character("a"),
            // Polish AltGr+L types; no command modifier is held.
            character("ł"),
            "Enter",
        ])
    );
}

/// L3-F22: an island resumed after a pass that left tasks ready goes on as a
/// task of its own (`wake(-1)`), after what is already queued — never as a
/// microtask, which runs before the page's input and rendering.
#[test]
fn a_resume_runs_as_a_task_after_the_microtasks_already_queued() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const wasm = (await import("./rn-wasm.mjs")).default(rn);
const order = [];
wasm.macrotask(() => order.push("resume 1"));
queueMicrotask(() => order.push("microtask"));
wasm.macrotask(() => { order.push("resume 2"); queueMicrotask(() => order.push("its microtask")); });
wasm.macrotask(() => order.push("resume 3"));
setTimeout(() => process.stdout.write(JSON.stringify(order)), 50);
"#;
    let order = run_node(script, &Value::Null);
    assert_eq!(
        order,
        json!(["microtask", "resume 1", "resume 2", "its microtask", "resume 3"]),
        "resumes run in order, each as its own task"
    );
}

/// L3-F36: `setTimeout` counts milliseconds in 31 bits, and one asked for a
/// longer time fires at once: a subtree asleep for a month was asked again
/// and again without a pause.
#[test]
fn a_subtree_that_sleeps_for_months_is_not_asked_without_a_pause() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
const wasm = (await import("./rn-wasm.mjs")).default(rn);
const answers = JSON.parse(readFileSync(process.argv[2], "utf8"));
const exports = { rn_deadline: () => answers.shift() };
globalThis.fetch = async () => ({ ok: true, headers: { get: () => "application/wasm" } });
WebAssembly.instantiateStreaming = async () => ({ instance: { exports } });
const subtree = await wasm.loadSubtree("module.wasm", () => {}, () => {});
const waits = [];
while (answers.length) waits.push(subtree.deadline());
process.stdout.write(JSON.stringify(waits));
"#;
    let month = 31.0 * 24.0 * 60.0 * 60.0 * 1000.0;
    let waits = run_node(script, &json!([-1.0, 0.0, 1500.5, month, 1e22]));
    assert_eq!(waits, json!([-1, 0, 1500.5, 2_147_483_647, 2_147_483_647]));
}

/// L7-F14: a body and a stored value cross to a WebAssembly subtree and
/// back byte for byte, whatever they hold; what an earlier runtime stored
/// as text (frozen: `rn:w:`, until 2026-12) is read as the bytes it was.
#[test]
fn a_subtrees_bytes_arrive_as_they_were_sent() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import * as rn from "./rn.mjs";
const wasm = (await import("./rn-wasm.mjs")).default(rn);
const kept = new Map([["rn:w:old", "h\u00e9llo \ud83d\ude80"]]);
globalThis.localStorage = {
  getItem: (key) => kept.get(key) ?? null,
  setItem: (key, value) => { kept.set(key, String(value)); },
  removeItem: (key) => { kept.delete(key); },
};
globalThis.location = new URL("http://app.test/");
globalThis.fetch = async (url, options) => new Response(options.body, { status: 200 });
const all = String.fromCharCode(...Array(256).keys());
const same = {};
const echo = await wasm.serviceRequest({ kind: "fetch", method: "POST", url: "http://api.test/", body: all, headers: [] });
same.fetch = echo.body === all;
await wasm.serviceRequest({ kind: "storage_set", key: "all", value: all });
same.stored = (await wasm.serviceRequest({ kind: "storage_get", key: "all" })).value === all;
const text = async (key) => Buffer.from((await wasm.serviceRequest({ kind: "storage_get", key })).value, "latin1").toString("utf8");
same.old = await text("old") === "h\u00e9llo \ud83d\ude80";
await wasm.serviceRequest({ kind: "storage_set", key: "old", value: "new" });
same.rewritten = await text("old") === "new" && !kept.has("rn:w:old");
await wasm.serviceRequest({ kind: "storage_remove", key: "old" });
same.removed = (await wasm.serviceRequest({ kind: "storage_get", key: "old" })).value === null;
process.stdout.write(JSON.stringify(same));
"#;
    assert_eq!(
        run_node(script, &Value::Null),
        json!({ "fetch": true, "stored": true, "old": true, "rewritten": true, "removed": true })
    );
}

/// L7-F14: `fetch` is given the verb the request has, one of the
/// application's own too.
#[test]
fn a_subtrees_request_is_sent_with_its_own_verb() {
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let script = r#"
import { readFileSync } from "node:fs";
import * as rn from "./rn.mjs";
const wasm = (await import("./rn-wasm.mjs")).default(rn);
globalThis.location = new URL("http://app.test/");
const sent = [];
globalThis.fetch = async (_, options) => { sent.push(options.method); return new Response(""); };
for (const request of JSON.parse(readFileSync(process.argv[2], "utf8"))) {
  const answer = await wasm.serviceRequest(request);
  if (answer.error) sent.push(answer.error);
}
process.stdout.write(JSON.stringify(sent));
"#;
    let verbs = [
        "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "PROPFIND", "M-SEARCH", "Purge",
    ];
    let requests: Vec<Value> = verbs
        .iter()
        .map(|verb| {
            let verb = Method::parse(verb).unwrap();
            rustnative_web::wasm::fetch(&HttpRequest::new(verb, "http://api.test/"))
        })
        .collect();
    assert_eq!(run_node(script, &json!(requests)), json!(verbs));
}

/// Client logic shows a capability's error with the text that Rust shows,
/// from the form it has as a value in both.
#[test]
fn a_capabilitys_error_says_the_same_in_javascript() {
    use rustnative_web::capability::CapabilityError;
    if node_program().is_none() {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    }
    let errors = [
        CapabilityError::Unavailable,
        CapabilityError::Status(404),
        CapabilityError::Failed("the storage is full".into()),
        CapabilityError::Failed(String::new()),
    ];
    let script = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
const errors = JSON.parse(readFileSync(process.argv[2], "utf8"));
process.stdout.write(JSON.stringify(errors.map((error) => rn.errorText(error))));
"#;
    let said = run_node(script, &json!(errors));
    assert_eq!(said, json!(errors.each_ref().map(ToString::to_string)));
}
