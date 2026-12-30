//! Syntax equivalence (`PLAN.md` 2.9): the builder spelling, the `rsx!`
//! spelling, and the `.rsx` spelling of every case produce equal `Node`
//! values — and every node kind and modifier the grammar knows has a case.
//!
//! One typical value proves the names line up, not what happens at the
//! edges, so `every_attribute_is_equal_at_its_boundaries` gives every
//! attribute the grammar knows its least, greatest, zero, negative, not-a-
//! number, empty and very long values (L4-F9). It compares the builder with
//! `rsx!`: a `.rsx` file is lowered by the same `rustnative_markup` code.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::collections::BTreeSet;
use std::time::Duration;

use rustnative_conformance::{builder_cases, macro_cases, markup_file};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, AnimatedProperty, CalendarDate, Color,
    ColumnStyle, CommandId, Component, ComponentContext, ComponentTree, Constraints, Control,
    Cursor, DrawList, EdgeInsets, Event, GridPlacement, GridStyle, ImageData, InputInterest,
    ItemExtent, LayoutDirection, LayoutStyle, Margin, Node, Overflow, Paint, RectF, RowStyle,
    SizeMode, Track, Transition, VirtualListStyle, VisualStyle, classes, rsx, styles,
};

#[test]
fn every_case_is_equal_in_all_three_spellings() {
    let builder = builder_cases::cases();
    let macro_ = macro_cases::cases();
    let file = markup_file::cases();
    let names =
        |cases: &[(&'static str, Node)]| cases.iter().map(|(name, _)| *name).collect::<Vec<_>>();
    assert_eq!(names(&builder), names(&macro_), "the rsx! cases are the builder cases");
    assert_eq!(names(&builder), names(&file), "the .rsx cases are the builder cases");
    for (((name, built), (_, from_macro)), (_, from_file)) in builder.iter().zip(&macro_).zip(&file)
    {
        assert_eq!(built, from_macro, "`{name}`: builder and rsx! differ");
        assert_eq!(built, from_file, "`{name}`: builder and .rsx differ");
    }
}

/// L3-F7: what no host can show is brought into range where a node is made, so
/// markup gives what the builder gives, and that is in range.
#[test]
fn a_value_out_of_range_is_the_same_in_markup_and_in_the_builder() {
    let one = || vec!["S".to_owned()];
    let cases = [
        (
            rsx! { <Slider key="c" value=50 min=10 max=0 /> },
            Node::slider("c", 50, 10, 0),
            Control::Slider { value: 10, min: 0, max: 10 },
        ),
        (
            rsx! { <Spinner key="c" value={-5} min=0 max=10 /> },
            Node::spinner("c", -5, 0, 10),
            Control::Spinner { value: 0, min: 0, max: 10 },
        ),
        (
            rsx! { <Progress key="c" percent={Some(200)} /> },
            Node::progress("c", Some(200)),
            Control::Progress { percent: Some(100) },
        ),
        (
            rsx! { <Select key="c" options={["S"]} selected={Some(1)} /> },
            Node::select("c", ["S"], Some(1)),
            Control::Select { options: one(), selected: None },
        ),
        (
            rsx! { <ListBox key="c" items={["S"]} selected={Some(1)} /> },
            Node::list_box("c", ["S"], Some(1)),
            Control::ListBox { items: one(), selected: None },
        ),
    ];
    for (from_macro, built, in_range) in cases {
        assert_eq!(from_macro, built);
        assert_eq!(from_macro.control_state(), Some(&in_range));
    }
}

#[test]
fn every_node_kind_and_modifier_has_a_case() {
    let covered: BTreeSet<&str> =
        builder_cases::cases().into_iter().map(|(name, _)| name).collect();
    for element in rustnative_markup_names() {
        assert!(
            covered.contains(element.as_str()),
            "no equivalence case for element or attribute `{element}`"
        );
    }
}

/// The element and modifier names the suite must cover, from the grammar's
/// own table — so a new element or modifier without a case fails here.
fn rustnative_markup_names() -> Vec<String> {
    let mut names = BTreeSet::new();
    let kinds = [
        ("Label", "label"),
        ("Button", "button"),
        ("TextInput", "text_input"),
        ("Canvas", "canvas"),
        ("Surface", "surface"),
        ("Foreign", "foreign"),
        ("TabBar", "tab_bar"),
        ("Checkbox", "checkbox"),
        ("Radio", "radio"),
        ("Toggle", "toggle"),
        ("Slider", "slider"),
        ("Progress", "progress"),
        ("Select", "select"),
        ("ListBox", "list_box"),
        ("DatePicker", "date_picker"),
        ("Spinner", "spinner"),
        ("Separator", "separator"),
        ("Link", "link"),
        ("MultilineText", "multiline_text"),
        ("Image", "image"),
        ("Column", "column"),
        ("Row", "row"),
        ("VirtualList", "virtual_list"),
        ("Grid", "grid"),
    ];
    let table = rustnative_markup::element_table();
    for spec in &table {
        let case = kinds.iter().find(|(element, _)| *element == spec.name).map(|(_, case)| *case);
        names.insert(case.unwrap_or(spec.name).to_owned());
        for attr in &spec.attrs {
            if attr.kind == rustnative_markup::AttrKind::Modifier {
                names.insert(attr.name.to_owned());
            }
        }
    }
    names.into_iter().collect()
}

/// Every attribute, each at its boundary values: `same` records the
/// attribute and compares the two spellings.
#[allow(clippy::too_many_lines, reason = "one block per attribute: the table is the suite")]
fn boundaries(same: &mut impl FnMut(&str, &Node, &Node)) {
    // One attribute every element takes, on a label.
    macro_rules! layout {
        ($attribute:ident in $values:expr) => {
            for value in $values {
                same(
                    stringify!($attribute),
                    &Node::label_with_layout("n", "", LayoutStyle::default().$attribute(value)),
                    &rsx! { <Label key="n" text="" $attribute={value} /> },
                );
            }
        };
    }
    macro_rules! modifier {
        ($method:ident, $attribute:ident in $values:expr) => {
            for value in $values {
                same(
                    stringify!($attribute),
                    &Node::label("n", "").$method(value),
                    &rsx! { <Label key="n" text="" $attribute={value} /> },
                );
            }
        };
    }
    // A container's own attribute, on both containers.
    macro_rules! container {
        ($attribute:ident in $values:expr) => {
            for value in $values {
                same(
                    concat!("Column.", stringify!($attribute)),
                    &Node::column_with_layout(
                        "n",
                        [],
                        LayoutStyle::default(),
                        ColumnStyle::default().$attribute(value),
                    ),
                    &rsx! { <Column key="n" $attribute={value}></Column> },
                );
                same(
                    concat!("Row.", stringify!($attribute)),
                    &Node::row_with_layout(
                        "n",
                        [],
                        LayoutStyle::default(),
                        RowStyle::default().$attribute(value),
                    ),
                    &rsx! { <Row key="n" $attribute={value}></Row> },
                );
            }
        };
    }

    let long = "x".repeat(100_000);
    let texts = ["", " ", "\0", long.as_str()];
    let pixels = [0, -1, i32::MIN, i32::MAX];
    let insets = [0, 1, i32::MAX.unsigned_abs(), u32::MAX]
        .map(EdgeInsets::all)
        .into_iter()
        .chain([EdgeInsets::logical(u32::MAX, 0, 2, 1)]);
    let margins = pixels.map(Margin::all).into_iter().chain([Margin::logical(i32::MIN, 0, -1, 1)]);
    let alignments = [Alignment::Start, Alignment::Center, Alignment::End, Alignment::Stretch];
    let flags = [false, true];

    for value in texts {
        same("key", &Node::label(value, ""), &rsx! { <Label key={value} text="" /> });
    }
    let sizes = [SizeMode::Auto, SizeMode::Fixed(0), SizeMode::Fixed(u32::MAX), SizeMode::Fill];
    layout!(width in sizes);
    layout!(height in sizes);
    layout!(margin in margins);
    layout!(margin in insets.clone());
    layout!(align_self in alignments);
    layout!(constraints in [0, 5, i32::MAX.unsigned_abs(), u32::MAX].map(|bound| {
        // The minimum above the maximum, at each end of the range.
        Constraints::new()
            .with_max_width(bound)
            .with_min_width(1)
            .with_min_height(bound)
            .with_max_height(1)
    }));
    layout!(direction in [LayoutDirection::Ltr, LayoutDirection::Rtl]);
    layout!(grid in [
        GridPlacement::at(0, 0).span(0, 0),
        GridPlacement::at(usize::MAX, usize::MAX).span(usize::MAX, usize::MAX),
    ]);

    let described = |name: &str| AccessibilityInfo::new(AccessibilityRole::Slider).name(name);
    for value in [
        described(""),
        described(&long),
        described("empty").range(0.0, 0.0, 0.0, 0.0),
        described("not a number").range(-f32::MAX, f32::MAX, f32::NAN, f32::INFINITY),
        described("reversed").range(1.0, -1.0, 2.0, -1.0),
    ] {
        same(
            "accessibility",
            &Node::label("n", "").with_accessibility(value.clone()),
            &rsx! { <Label key="n" text="" accessibility={value.clone()} /> },
        );
    }
    same(
        "class",
        &Node::label("n", "").with_class(classes!("")),
        &rsx! { <Label key="n" text="" class="" /> },
    );
    same(
        "class",
        &Node::label("n", "").with_class(classes!("opacity-0 opacity-100 w-0 -m-96")),
        &rsx! { <Label key="n" text="" class="opacity-0 opacity-100 w-0 -m-96" /> },
    );
    same(
        "style",
        &Node::label("n", "").with_declarations(styles!("")),
        &rsx! { <Label key="n" text="" style="" /> },
    );
    same(
        "style",
        &Node::label("n", "").with_declarations(styles!("opacity: 0; width: 999999999999px")),
        &rsx! { <Label key="n" text="" style="opacity: 0; width: 999999999999px" /> },
    );
    for value in [
        VisualStyle::new(),
        VisualStyle::new().border_radius(0).foreground(Color::rgba(0, 0, 0, 0)).shadow(Vec::new()),
        VisualStyle::new().border_radius(u16::MAX).padding(EdgeInsets::all(u32::MAX)),
    ] {
        same(
            "style",
            &Node::label("n", "").with_style(value.clone()),
            &rsx! { <Label key="n" text="" style={value.clone()} /> },
        );
    }
    let every_input = InputInterest::new().pointer().wheel().gestures().drop_target().gamepad();
    modifier!(with_input, input in [InputInterest::new(), every_input]);
    modifier!(with_opacity, opacity in [
        0.0, 1.0, -1.0, 2.0, f32::MIN_POSITIVE, f32::NAN, f32::INFINITY, f32::NEG_INFINITY,
    ]);
    for duration in [Duration::ZERO, Duration::MAX] {
        let value = (AnimatedProperty::Opacity, Transition::new(duration));
        same(
            "transition",
            &Node::label("n", "").with_transition(value.0, value.1),
            &rsx! { <Label key="n" text="" transition={value} /> },
        );
    }
    modifier!(with_item_index, item_index in [0, usize::MAX]);
    modifier!(with_command, command in [CommandId::new(""), CommandId::new(" ")]);
    modifier!(with_cursor, cursor in [Cursor::Default, Cursor::Help]);
    modifier!(with_shared_id, shared_id in texts);
    modifier!(disabled, disabled in flags);
    modifier!(hidden, hidden in flags);
    for value in flags {
        same(
            "masked",
            &Node::text_input("n", &long).masked(value),
            &rsx! { <TextInput key="n" value={long.as_str()} masked={value} /> },
        );
    }

    container!(padding in insets);
    container!(gap in [0, 1, 100_000, u32::MAX]);
    container!(align_items in alignments);
    container!(overflow in [Overflow::Visible, Overflow::Clip, Overflow::Scroll]);

    for value in texts {
        same("Label.text", &Node::label("n", value), &rsx! { <Label key="n" text={value} /> });
        same("Button.text", &Node::button("n", value), &rsx! { <Button key="n" text={value} /> });
        same(
            "TextInput.value",
            &Node::text_input("n", value),
            &rsx! { <TextInput key="n" value={value} /> },
        );
        same(
            "Foreign.kind",
            &Node::foreign("n", value, LayoutStyle::default()),
            &rsx! { <Foreign key="n" kind={value} /> },
        );
        same("Link.text", &Node::link("n", value), &rsx! { <Link key="n" text={value} /> });
        same(
            "MultilineText.value",
            &Node::multiline_text("n", value),
            &rsx! { <MultilineText key="n" value={value} /> },
        );
        for flag in flags {
            let (built, marked) = (
                Node::checkbox("n", value, flag),
                rsx! { <Checkbox key="n" label={value} checked={flag} /> },
            );
            same("Checkbox.label", &built, &marked);
            same("Checkbox.checked", &built, &marked);
            let (built, marked) = (
                Node::radio("n", value, flag),
                rsx! { <Radio key="n" label={value} selected={flag} /> },
            );
            same("Radio.label", &built, &marked);
            same("Radio.selected", &built, &marked);
            let (built, marked) = (
                Node::toggle("n", value, flag),
                rsx! { <Toggle key="n" label={value} on={flag} /> },
            );
            same("Toggle.label", &built, &marked);
            same("Toggle.on", &built, &marked);
        }
    }

    // A value in, below, above and at the ends of the range, of no range,
    // and of one written backwards.
    for (value, min, max) in [
        (0, 0, 0),
        (-1, 0, 100),
        (101, 0, 100),
        (5, 100, 0),
        (i64::MIN, i64::MIN, i64::MAX),
        (i64::MAX, i64::MIN, i64::MAX),
        (0, i64::MAX, i64::MIN),
    ] {
        let slider = rsx! { <Slider key="n" value={value} min={min} max={max} /> };
        let spinner = rsx! { <Spinner key="n" value={value} min={min} max={max} /> };
        for name in ["Slider.value", "Slider.min", "Slider.max"] {
            same(name, &Node::slider("n", value, min, max), &slider);
        }
        for name in ["Spinner.value", "Spinner.min", "Spinner.max"] {
            same(name, &Node::spinner("n", value, min, max), &spinner);
        }
    }
    // L3-F7: 150 was clamped by the builder and not by `rsx!`.
    for value in [None, Some(0), Some(100), Some(101), Some(150), Some(u8::MAX)] {
        let marked = rsx! { <Progress key="n" percent={value} /> };
        same("Progress.percent", &Node::progress("n", value), &marked);
        let Some(Control::Progress { percent }) = marked.control_state() else {
            panic!("a progress bar: {marked:?}");
        };
        assert_eq!(*percent, value.map(|percent| percent.min(100)));
    }
    for choices in [vec![], vec![""], vec![long.as_str(), ""]] {
        for selected in [None, Some(0), Some(choices.len()), Some(usize::MAX)] {
            let options = choices.clone();
            let marked = rsx! { <Select key="n" options={options} selected={selected} /> };
            let built = Node::select("n", choices.clone(), selected);
            same("Select.options", &built, &marked);
            same("Select.selected", &built, &marked);
            let items = choices.clone();
            let marked = rsx! { <ListBox key="n" items={items} selected={selected} /> };
            let built = Node::list_box("n", choices.clone(), selected);
            same("ListBox.items", &built, &marked);
            same("ListBox.selected", &built, &marked);
        }
        for selected in [0, choices.len(), usize::MAX] {
            let labels = choices.clone();
            let marked = rsx! { <TabBar key="n" labels={labels} selected={selected} /> };
            let built = Node::tab_bar("n", choices.clone(), selected, LayoutStyle::default());
            same("TabBar.labels", &built, &marked);
            same("TabBar.selected", &built, &marked);
        }
    }

    for value in [CalendarDate::new(1, 1, 1), CalendarDate::new(CalendarDate::MAX_YEAR, 12, 31)] {
        let value = value.unwrap();
        same(
            "DatePicker.date",
            &Node::date_picker("n", value),
            &rsx! { <DatePicker key="n" date={value} /> },
        );
    }
    let everywhere = RectF::new(-f32::MAX, -f32::MAX, f32::MAX, f32::MAX);
    for value in [
        DrawList::new(),
        DrawList::new().fill_rect(everywhere, Paint::color(Color::rgba(0, 0, 0, 0))),
    ] {
        same(
            "Canvas.draw_list",
            &Node::canvas("n", value.clone(), LayoutStyle::default()),
            &rsx! { <Canvas key="n" draw_list={value.clone()} /> },
        );
    }
    for (height, bytes) in [(1, 4), (4_096, 16_384)] {
        let value = ImageData::rgba(1, height, vec![0; bytes], true).unwrap();
        same(
            "Image.image",
            &Node::image("n", value.clone()),
            &rsx! { <Image key="n" image={value.clone()} /> },
        );
    }
    for value in [
        VirtualListStyle::new(0, ItemExtent::Fixed(0)),
        VirtualListStyle::new(usize::MAX, ItemExtent::Fixed(u32::MAX)),
        VirtualListStyle::new(usize::MAX, ItemExtent::Estimated(u32::MAX)),
    ] {
        same(
            "VirtualList.list",
            &Node::virtual_list_with_layout("n", value, LayoutStyle::default(), []),
            &rsx! { <VirtualList key="n" list={value}></VirtualList> },
        );
    }
    for value in [
        GridStyle::new([]),
        GridStyle::new([Track::Fixed(0), Track::Fraction(0)]).gap(0),
        GridStyle::new([Track::Fixed(u32::MAX), Track::Fraction(u16::MAX)]).gap(u32::MAX),
    ] {
        same(
            "Grid.tracks",
            &Node::grid("n", value.clone(), LayoutStyle::default(), []),
            &rsx! { <Grid key="n" tracks={value.clone()}></Grid> },
        );
    }
}

// L4-F9, L3-F7: a value out of range was clamped in one spelling only, and
// no case gave an attribute anything but a typical value.
#[test]
fn every_attribute_is_equal_at_its_boundaries() {
    let mut covered = BTreeSet::new();
    boundaries(&mut |attribute, built, marked| {
        assert_eq!(built, marked, "`{attribute}`: builder and rsx! differ");
        covered.insert(attribute.to_owned());
    });
    for element in rustnative_markup::element_table() {
        for attribute in &element.attrs {
            let name = match attribute.kind {
                rustnative_markup::AttrKind::Argument | rustnative_markup::AttrKind::Container => {
                    format!("{}.{}", element.name, attribute.name)
                }
                _ => attribute.name.to_owned(),
            };
            assert!(covered.contains(&name), "no boundary case for `{name}`");
        }
    }
}

/// Renders the component-element case through a real component tree, so
/// composition is compared, not just construction.
struct Host {
    spelling: u8,
}

impl Component for Host {
    type Props = u8;
    type Message = ();
    fn new(spelling: u8) -> Self {
        Self { spelling }
    }
    fn props(&self) -> &u8 {
        &self.spelling
    }
    fn set_props(&mut self, spelling: u8) {
        self.spelling = spelling;
    }
    fn view(&self) -> Node {
        Node::column("empty", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        match self.spelling {
            0 => builder_cases::components(context),
            1 => macro_cases::components(context),
            2 => markup_file::components(context),
            _ => markup_file::held(&mut markup_file::Held { context }),
        }
    }
}

#[test]
fn a_component_element_composes_like_the_builder() {
    let views: Vec<Node> =
        (0..4).map(|spelling| ComponentTree::new(Host::new(spelling)).view()).collect();
    assert_eq!(views[0], views[1], "builder and rsx! compose the same tree");
    assert_eq!(views[0], views[2], "builder and .rsx compose the same tree");
    assert_eq!(views[0], views[3], "and so does an rsx! with a named context in an .rsx file");
}

// It was left as it was, and `rustc` refused the file.
#[test]
fn an_element_is_a_functions_tail_below_a_block() {
    assert_eq!(markup_file::tail(&[]), Node::label("empty", "Nothing here"));
    assert_eq!(markup_file::tail(&["a"]), Node::column("items", [Node::label("a", "a")]));
}

// `rustc` looked for them in the build's output.
#[test]
fn a_module_in_an_inline_module_of_a_markup_file_has_its_own_file() {
    use markup_file::inner::{drawn, named};
    assert_eq!(drawn::view(), Node::label("drawn", "markup_file/inner"));
    assert_eq!(named::FILE, "elsewhere.rs");
}
