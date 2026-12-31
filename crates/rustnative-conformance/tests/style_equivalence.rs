//! The style equivalence suite (`PLAN.md` Milestone 58): every documented
//! style property, spelled as a utility class and as typed properties,
//! resolves to the same node — and the conditional spellings follow the
//! environment and the theme without a re-render of their component.
//!
//! A property added to the vocabulary without a case here fails
//! `every_property_has_a_case`, and one without boundary values fails
//! `every_property_is_equal_at_its_boundaries` (L4-F9). The boundary tables
//! resolve their text with the `Vocabulary` the two macros call, so they can
//! also name what is refused, which a macro would refuse to compile.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::environment::keys;
use rustnative_core::layout::{Alignment, Constraints, Overflow};
use rustnative_core::style::decl::{ConditionalDeclaration, Fixed, StyleProperty, ValueKind};
use rustnative_core::{
    Color, ColorScheme, ColumnStyle, Component, ComponentContext, ComponentTree, ControlState,
    DeclarationSet, EdgeInsets, Event, LayoutStyle, Margin, Node, PointerPrecision, ShadowLayer,
    SizeMode, StyleOverride, StyleValue, Theme, Typography, VisualStyle, classes, styles,
};
use rustnative_style::Vocabulary;

/// Renders a fixed node.
struct Show(Node);

impl Component for Show {
    type Props = Node;
    type Message = ();
    fn new(node: Node) -> Self {
        Self(node)
    }
    fn props(&self) -> &Node {
        &self.0
    }
    fn set_props(&mut self, node: Node) {
        self.0 = node;
    }
    fn view(&self) -> Node {
        self.0.clone()
    }
    fn update(&mut self, _: Event) {}
}

fn resolved(node: Node) -> Node {
    ComponentTree::new(Show(node)).view()
}

/// The typed properties of two nodes are equal (the resolved one still
/// carries its declarations; that is the only difference allowed).
#[track_caller]
fn assert_typed_eq(utility: &Node, typed: &Node) {
    assert_eq!(utility.visual_style(), typed.visual_style(), "visual style");
    assert_eq!(utility.state_styles(), typed.state_styles(), "state styles");
    assert_eq!(utility.layout(), typed.layout(), "layout");
    assert_eq!(utility.column_style(), typed.column_style(), "container style");
    assert_eq!(utility.opacity().to_bits(), typed.opacity().to_bits(), "opacity");
    assert_eq!(utility.is_hidden(), typed.is_hidden(), "visibility");
}

fn typography(size: u16, weight: u16, family: &str) -> Typography {
    Typography { family: family.to_owned(), size, weight }
}

fn label() -> Node {
    Node::label("l", "text")
}

fn column(style: ColumnStyle) -> Node {
    Node::column_with_layout("c", [], LayoutStyle::default(), style)
}

fn color(name: &str) -> Color {
    match Theme::default().tokens().resolve(&StyleValue::Token(name.to_owned().into())) {
        Some(StyleValue::Color(color)) => color,
        other => panic!("{name}: {other:?}"),
    }
}

/// Every property: (the property, its utility spelling, its declaration
/// spelling, and the typed node both must equal).
#[allow(clippy::too_many_lines, reason = "one case per property: the table is the suite")]
fn cases() -> Vec<(StyleProperty, Node, Node, Node)> {
    let d = Typography::default();
    let layout = LayoutStyle::default;
    vec![
        (
            StyleProperty::Foreground,
            label().with_class(classes!("text-red-500")),
            label().with_declarations(styles!("color: var(--color-red-500)")),
            label().with_style(VisualStyle::new().foreground(color("color-red-500"))),
        ),
        (
            StyleProperty::Background,
            label().with_class(classes!("bg-[#1e90ff]")),
            label().with_declarations(styles!("background: #1e90ff")),
            label().with_style(VisualStyle::new().background(Color::rgb(0x1e, 0x90, 0xff))),
        ),
        (
            StyleProperty::BorderColor,
            label().with_class(classes!("border-black/50")),
            label().with_declarations(styles!("border-color: rgb(0 0 0 / 0.5)")),
            label().with_style(VisualStyle::new().border(Color::rgba(0, 0, 0, 128))),
        ),
        (
            StyleProperty::BorderRadius,
            label().with_class(classes!("rounded-lg")),
            label().with_declarations(styles!("border-radius: 0.5rem")),
            label().with_style(VisualStyle::new().border_radius(8)),
        ),
        (
            StyleProperty::FontSize,
            label().with_class(classes!("text-sm")),
            label().with_declarations(styles!("font-size: 14px")),
            label().with_style(VisualStyle::new().typography(typography(14, d.weight, &d.family))),
        ),
        (
            StyleProperty::FontWeight,
            label().with_class(classes!("font-bold")),
            label().with_declarations(styles!("font-weight: bold")),
            label().with_style(VisualStyle::new().typography(typography(d.size, 700, &d.family))),
        ),
        (
            StyleProperty::FontFamily,
            label().with_class(classes!("font-mono")),
            label().with_declarations(styles!("font-family: ui-monospace, monospace")),
            label().with_style(VisualStyle::new().typography(typography(
                d.size,
                d.weight,
                "monospace",
            ))),
        ),
        (
            StyleProperty::Shadow,
            label().with_class(classes!("shadow-none")),
            label().with_declarations(styles!("box-shadow: none")),
            label().with_style(VisualStyle::new().shadow(Vec::new())),
        ),
        (
            StyleProperty::PaddingTop,
            column(ColumnStyle::new()).with_class(classes!("pt-2")),
            column(ColumnStyle::new()).with_declarations(styles!("padding-top: 8px")),
            column(ColumnStyle::new().padding(EdgeInsets {
                top: 8,
                end: 24,
                bottom: 24,
                start: 24,
            })),
        ),
        (
            StyleProperty::PaddingEnd,
            column(ColumnStyle::new()).with_class(classes!("pe-2")),
            column(ColumnStyle::new()).with_declarations(styles!("padding-right: 8px")),
            column(ColumnStyle::new().padding(EdgeInsets {
                top: 24,
                end: 8,
                bottom: 24,
                start: 24,
            })),
        ),
        (
            StyleProperty::PaddingBottom,
            label().with_class(classes!("pb-1")),
            label().with_declarations(styles!("padding-bottom: 0.25rem")),
            label().with_style(VisualStyle::new().padding(EdgeInsets {
                top: 0,
                end: 0,
                bottom: 4,
                start: 0,
            })),
        ),
        (
            StyleProperty::PaddingStart,
            column(ColumnStyle::new()).with_class(classes!("ps-0")),
            column(ColumnStyle::new()).with_declarations(styles!("padding-inline-start: 0")),
            column(ColumnStyle::new().padding(EdgeInsets {
                top: 24,
                end: 24,
                bottom: 24,
                start: 0,
            })),
        ),
        (
            StyleProperty::MarginTop,
            label().with_class(classes!("-mt-1")),
            label().with_declarations(styles!("margin-top: -4px")),
            Node::label_with_layout(
                "l",
                "text",
                layout().margin(Margin { top: -4, end: 0, bottom: 0, start: 0 }),
            ),
        ),
        (
            StyleProperty::MarginEnd,
            label().with_class(classes!("me-3")),
            label().with_declarations(styles!("margin-inline-end: 12px")),
            Node::label_with_layout(
                "l",
                "text",
                layout().margin(Margin { top: 0, end: 12, bottom: 0, start: 0 }),
            ),
        ),
        (
            StyleProperty::MarginBottom,
            label().with_class(classes!("mb-px")),
            label().with_declarations(styles!("margin-bottom: 1px")),
            Node::label_with_layout(
                "l",
                "text",
                layout().margin(Margin { top: 0, end: 0, bottom: 1, start: 0 }),
            ),
        ),
        (
            StyleProperty::MarginStart,
            label().with_class(classes!("ms-[10px]")),
            label().with_declarations(styles!("margin-left: 10px")),
            Node::label_with_layout(
                "l",
                "text",
                layout().margin(Margin { top: 0, end: 0, bottom: 0, start: 10 }),
            ),
        ),
        (
            StyleProperty::Width,
            label().with_class(classes!("w-64")),
            label().with_declarations(styles!("width: 16rem")),
            Node::label_with_layout("l", "text", layout().width(SizeMode::Fixed(256))),
        ),
        (
            StyleProperty::Height,
            label().with_class(classes!("h-full")),
            label().with_declarations(styles!("height: 100%")),
            Node::label_with_layout("l", "text", layout().height(SizeMode::Fill)),
        ),
        (
            StyleProperty::MinWidth,
            label().with_class(classes!("min-w-10")),
            label().with_declarations(styles!("min-width: 40px")),
            Node::label_with_layout(
                "l",
                "text",
                layout().constraints(Constraints::new().with_min_width(40)),
            ),
        ),
        (
            StyleProperty::MinHeight,
            label().with_class(classes!("min-h-[3px]")),
            label().with_declarations(styles!("min-height: 3px")),
            Node::label_with_layout(
                "l",
                "text",
                layout().constraints(Constraints::new().with_min_height(3)),
            ),
        ),
        (
            StyleProperty::MaxWidth,
            label().with_class(classes!("max-w-md")),
            label().with_declarations(styles!("max-width: 28rem")),
            Node::label_with_layout(
                "l",
                "text",
                layout().constraints(Constraints::new().with_max_width(448)),
            ),
        ),
        (
            StyleProperty::MaxHeight,
            label().with_class(classes!("max-h-4")),
            label().with_declarations(styles!("max-height: calc(var(--spacing) * 4)")),
            Node::label_with_layout(
                "l",
                "text",
                layout().constraints(Constraints::new().with_max_height(16)),
            ),
        ),
        (
            StyleProperty::Gap,
            column(ColumnStyle::new()).with_class(classes!("gap-2")),
            column(ColumnStyle::new()).with_declarations(styles!("gap: 8px")),
            column(ColumnStyle::new().gap(8)),
        ),
        (
            StyleProperty::AlignItems,
            column(ColumnStyle::new()).with_class(classes!("items-center")),
            column(ColumnStyle::new()).with_declarations(styles!("align-items: center")),
            column(ColumnStyle::new().align_items(Alignment::Center)),
        ),
        (
            StyleProperty::AlignSelf,
            label().with_class(classes!("self-end")),
            label().with_declarations(styles!("align-self: flex-end")),
            Node::label_with_layout("l", "text", layout().align_self(Alignment::End)),
        ),
        (
            StyleProperty::Overflow,
            column(ColumnStyle::new()).with_class(classes!("overflow-scroll")),
            column(ColumnStyle::new()).with_declarations(styles!("overflow: auto")),
            column(ColumnStyle::new().overflow(Overflow::Scroll)),
        ),
        (
            StyleProperty::Opacity,
            label().with_class(classes!("opacity-50")),
            label().with_declarations(styles!("opacity: 50%")),
            label().with_opacity(0.5),
        ),
        (
            StyleProperty::Display,
            label().with_class(classes!("hidden")),
            label().with_declarations(styles!("display: none")),
            label().hidden(true),
        ),
    ]
}

#[test]
fn every_property_resolves_equally_in_both_spellings() {
    for (property, utility, declarations, typed) in cases() {
        let utility = resolved(utility);
        let declarations = resolved(declarations);
        let typed = resolved(typed);
        println!("{property}");
        assert_typed_eq(&utility, &typed);
        assert_typed_eq(&declarations, &typed);
    }
}

#[test]
fn every_property_has_a_case() {
    let covered: Vec<StyleProperty> = cases().into_iter().map(|(property, ..)| property).collect();
    for property in StyleProperty::ALL {
        assert!(covered.contains(property), "`{property}` has no equivalence case");
    }
    // Plan Task 2.2 step 3: one case per property, so the count of cases is
    // the count of properties the vocabulary documents.
    let mut distinct = covered.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), covered.len(), "a property has two cases");
    assert_eq!(covered.len(), StyleProperty::ALL.len());
}

/// What the macros make of `resolved`, for text written in a table.
fn set(resolved: Vec<ConditionalDeclaration>) -> DeclarationSet {
    DeclarationSet::from_static(resolved.leak())
}

/// `property`'s utility prefix: `<prefix>-[<value>]` sets it alone.
const fn prefix(property: StyleProperty) -> Option<&'static str> {
    Some(match property {
        StyleProperty::Foreground | StyleProperty::FontSize => "text",
        StyleProperty::Background => "bg",
        StyleProperty::BorderColor => "border",
        StyleProperty::BorderRadius => "rounded",
        StyleProperty::FontWeight | StyleProperty::FontFamily => "font",
        StyleProperty::Shadow => "shadow",
        StyleProperty::PaddingTop => "pt",
        StyleProperty::PaddingEnd => "pe",
        StyleProperty::PaddingBottom => "pb",
        StyleProperty::PaddingStart => "ps",
        StyleProperty::MarginTop => "mt",
        StyleProperty::MarginEnd => "me",
        StyleProperty::MarginBottom => "mb",
        StyleProperty::MarginStart => "ms",
        StyleProperty::Width => "w",
        StyleProperty::Height => "h",
        StyleProperty::MinWidth => "min-w",
        StyleProperty::MinHeight => "min-h",
        StyleProperty::MaxWidth => "max-w",
        StyleProperty::MaxHeight => "max-h",
        StyleProperty::Gap => "gap",
        StyleProperty::Opacity => "opacity",
        // Keywords, each a class of its own.
        StyleProperty::AlignItems
        | StyleProperty::AlignSelf
        | StyleProperty::Overflow
        | StyleProperty::Display => return None,
        _ => panic!("a new property: say which prefix sets it, or that its classes are keywords"),
    })
}

/// The node every spelling of `property` starts from.
fn unstyled(property: StyleProperty) -> Node {
    match property {
        StyleProperty::PaddingTop
        | StyleProperty::PaddingEnd
        | StyleProperty::PaddingBottom
        | StyleProperty::PaddingStart
        | StyleProperty::Gap
        | StyleProperty::AlignItems
        | StyleProperty::Overflow => column(ColumnStyle::new()),
        _ => label(),
    }
}

/// `property` set to `px` logical pixels through the typed properties.
fn typed_length(property: StyleProperty, px: i32) -> Node {
    let long = u32::try_from(px).unwrap_or(0);
    let padded = |edge: fn(&mut EdgeInsets) -> &mut u32| {
        let mut padding = EdgeInsets::all(24);
        *edge(&mut padding) = long;
        column(ColumnStyle::new().padding(padding))
    };
    let narrow = u16::try_from(px).unwrap_or(u16::MAX);
    let laid_out = |layout: LayoutStyle| Node::label_with_layout("l", "text", layout);
    let layout = LayoutStyle::default();
    let (bounds, none) = (Constraints::new(), Margin::default());
    match property {
        StyleProperty::BorderRadius => label().with_style(VisualStyle::new().border_radius(narrow)),
        StyleProperty::FontSize => {
            let d = Typography::default();
            label()
                .with_style(VisualStyle::new().typography(typography(narrow, d.weight, &d.family)))
        }
        StyleProperty::PaddingTop => padded(|padding| &mut padding.top),
        StyleProperty::PaddingEnd => padded(|padding| &mut padding.end),
        StyleProperty::PaddingBottom => padded(|padding| &mut padding.bottom),
        StyleProperty::PaddingStart => padded(|padding| &mut padding.start),
        StyleProperty::MarginTop => laid_out(layout.margin(Margin { top: px, ..none })),
        StyleProperty::MarginEnd => laid_out(layout.margin(Margin { end: px, ..none })),
        StyleProperty::MarginBottom => laid_out(layout.margin(Margin { bottom: px, ..none })),
        StyleProperty::MarginStart => laid_out(layout.margin(Margin { start: px, ..none })),
        StyleProperty::Width => laid_out(layout.width(SizeMode::Fixed(long))),
        StyleProperty::Height => laid_out(layout.height(SizeMode::Fixed(long))),
        StyleProperty::MinWidth => laid_out(layout.constraints(bounds.with_min_width(long))),
        StyleProperty::MinHeight => laid_out(layout.constraints(bounds.with_min_height(long))),
        StyleProperty::MaxWidth => laid_out(layout.constraints(bounds.with_max_width(long))),
        StyleProperty::MaxHeight => laid_out(layout.constraints(bounds.with_max_height(long))),
        StyleProperty::Gap => column(ColumnStyle::new().gap(long)),
        other => panic!("`{other}` is not a length"),
    }
}

/// `property`'s boundary values that are not lengths: the text of each, and
/// the typed node it is.
#[allow(clippy::too_many_lines, reason = "one block per kind of value: the table is the suite")]
fn boundary_values(property: StyleProperty) -> Vec<(String, Node)> {
    let d = Typography::default();
    let rows = |rows: Vec<(&str, Node)>| {
        rows.into_iter().map(|(text, node)| (text.to_owned(), node)).collect::<Vec<_>>()
    };
    let colored = |color: Color| {
        let style = VisualStyle::new();
        label().with_style(match property {
            StyleProperty::Foreground => style.foreground(color),
            StyleProperty::Background => style.background(color),
            _ => style.border(color),
        })
    };
    let styled =
        |typography: Typography| label().with_style(VisualStyle::new().typography(typography));
    let layout = LayoutStyle::default;
    let laid_out = |layout: LayoutStyle| Node::label_with_layout("l", "text", layout);
    let aligned = |alignment| laid_out(layout().align_self(alignment));
    let items = |alignment| column(ColumnStyle::new().align_items(alignment));
    let overflowing = |overflow| column(ColumnStyle::new().overflow(overflow));
    match property.kind() {
        ValueKind::Color => rows(vec![
            ("#000", colored(Color::rgb(0, 0, 0))),
            ("#ffffffff", colored(Color::rgb(255, 255, 255))),
            ("transparent", colored(Color::rgba(0, 0, 0, 0))),
            ("rgb(255 255 255 / 0%)", colored(Color::rgba(255, 255, 255, 0))),
            // A channel is brought into range, as CSS does; an alpha is not.
            ("rgb(-1 256 999999999999)", colored(Color::rgb(0, 255, 255))),
        ]),
        ValueKind::Weight => rows(vec![
            ("1", styled(typography(d.size, 1, &d.family))),
            ("1000", styled(typography(d.size, 1_000, &d.family))),
        ]),
        ValueKind::Ratio => rows(vec![
            ("0", label().with_opacity(0.0)),
            ("0%", label().with_opacity(0.0)),
            ("0.001", label().with_opacity(0.001)),
            ("1", label().with_opacity(1.0)),
            ("100%", label().with_opacity(1.0)),
        ]),
        ValueKind::Family => {
            let long = "x".repeat(10_000);
            vec![
                ("'x'".to_owned(), styled(typography(d.size, d.weight, "\"x\""))),
                (format!("'{long}'"), styled(typography(d.size, d.weight, &format!("\"{long}\"")))),
            ]
        }
        ValueKind::Shadow => {
            let layer = |offset: i32, color| ShadowLayer {
                x: Fixed::from_int(offset),
                y: Fixed::from_int(offset),
                blur: Fixed::ZERO,
                spread: Fixed::from_int(offset),
                color,
                inset: false,
            };
            let shadowed =
                |layers: Vec<ShadowLayer>| label().with_style(VisualStyle::new().shadow(layers));
            rows(vec![
                ("none", shadowed(Vec::new())),
                ("0 0 #0000", shadowed(vec![layer(0, Color::rgba(0, 0, 0, 0))])),
                ("-1px -1px 0 -1px #000", shadowed(vec![layer(-1, Color::rgb(0, 0, 0))])),
            ])
        }
        ValueKind::Size if property == StyleProperty::Width => rows(vec![
            ("auto", laid_out(layout().width(SizeMode::Auto))),
            ("100%", laid_out(layout().width(SizeMode::Fill))),
        ]),
        ValueKind::Size => rows(vec![
            ("auto", laid_out(layout().height(SizeMode::Auto))),
            ("100%", laid_out(layout().height(SizeMode::Fill))),
        ]),
        ValueKind::Alignment => rows(vec![
            ("start", items(Alignment::Start)),
            ("center", items(Alignment::Center)),
            ("end", items(Alignment::End)),
            ("stretch", items(Alignment::Stretch)),
        ]),
        ValueKind::SelfAlignment => rows(vec![
            ("auto", label()),
            ("start", aligned(Alignment::Start)),
            ("center", aligned(Alignment::Center)),
            ("end", aligned(Alignment::End)),
            ("stretch", aligned(Alignment::Stretch)),
        ]),
        ValueKind::Overflow => rows(vec![
            ("visible", overflowing(Overflow::Visible)),
            ("hidden", overflowing(Overflow::Clip)),
            ("scroll", overflowing(Overflow::Scroll)),
        ]),
        ValueKind::Display => rows(vec![("none", label().hidden(true)), ("flex", label())]),
        ValueKind::Length => Vec::new(),
    }
}

/// `text` as a class setting `property`.
fn class(property: StyleProperty, text: &str) -> String {
    if let Some(prefix) = prefix(property) {
        return format!("{prefix}-[{}]", text.replace(' ', "_"));
    }
    match property {
        StyleProperty::AlignItems => format!("items-{text}"),
        StyleProperty::AlignSelf => format!("self-{text}"),
        StyleProperty::Overflow => format!("overflow-{text}"),
        _ if text == "none" => "hidden".to_owned(),
        _ => text.to_owned(),
    }
}

// L4-F9: one typical value per property says nothing about its edges.
#[test]
fn every_property_is_equal_at_its_boundaries() {
    let vocabulary = Vocabulary::defaults();
    for property in StyleProperty::ALL.iter().copied() {
        let mut values = boundary_values(property);
        if matches!(property.kind(), ValueKind::Length | ValueKind::Size) {
            // The greatest is the greatest thousandth of a pixel an `i32`
            // holds, rounded.
            for (text, px) in
                [("0", 0), ("0px", 0), ("0.5px", 1), ("1px", 1), ("999999999999px", 2_147_484)]
            {
                values.push((text.to_owned(), typed_length(property, px)));
            }
        }
        assert!(!values.is_empty(), "`{property}` has no boundary value");
        for (text, typed) in values {
            let typed = resolved(typed);
            println!("{property}: {text:.60}");
            let utility = vocabulary.resolve_classes(&class(property, &text)).unwrap();
            assert_typed_eq(&resolved(unstyled(property).with_class(set(utility))), &typed);
            let declared = vocabulary.resolve_declarations(&format!("{property}: {text}")).unwrap();
            assert_typed_eq(&resolved(unstyled(property).with_declarations(set(declared))), &typed);
        }
    }
}

// L4-F9: `max-width: -4px` resolved to a width of nothing, and a negative
// radius or font size to 0, where a browser ignores the declaration.
#[test]
fn a_negative_length_is_ignored_by_everything_but_a_margin() {
    let vocabulary = Vocabulary::defaults();
    let lengths = StyleProperty::ALL
        .iter()
        .copied()
        .filter(|property| matches!(property.kind(), ValueKind::Length | ValueKind::Size));
    for property in lengths {
        println!("{property}");
        let margin = property.css_name().starts_with("margin");
        // The sign counts before the rounding.
        for (text, px) in [("-4px", -4), ("-0.4px", 0)] {
            let typed = resolved(typed_length(property, if margin { px } else { 40 }));
            let classes = format!("{} {}", class(property, "40px"), class(property, text));
            let utility = set(vocabulary.resolve_classes(&classes).unwrap());
            assert_typed_eq(&resolved(unstyled(property).with_class(utility)), &typed);
            let declared = format!("{property}: 40px; {property}: {text}");
            let declared = set(vocabulary.resolve_declarations(&declared).unwrap());
            assert_typed_eq(&resolved(unstyled(property).with_declarations(declared)), &typed);
        }
    }
}

// U51k review: a `calc()` that comes to a negative length is valid CSS, and
// 0 where a length cannot be negative; it was ignored like a literal. What
// the browser is sent comes to the same: `0px`, or a `calc()` it clamps.
#[test]
fn a_computed_negative_length_is_nothing_but_for_a_margin() {
    let source = "@theme inline {\n  --spacing-edge: 4px;\n}\n";
    let vocabulary = Vocabulary::with_style_file(source).unwrap();
    let lengths = StyleProperty::ALL
        .iter()
        .copied()
        .filter(|property| matches!(property.kind(), ValueKind::Length | ValueKind::Size));
    for property in lengths {
        for (text, sent) in [
            ("calc(1px - 5px)", ["-4px", "0px"]),
            ("calc(var(--spacing-edge) * -1)", ["-4px", "0px"]),
            ("calc(var(--spacing) * -1)", ["calc(var(--spacing) * -1)"; 2]),
        ] {
            println!("{property}: {text}");
            let margin = property.css_name().starts_with("margin");
            let typed = resolved(typed_length(property, if margin { -4 } else { 0 }));
            let declared = format!("{property}: 40px; {property}: {text}");
            let declared = vocabulary.resolve_declarations(&declared).unwrap();
            let last = declared.last().unwrap().declaration.value.to_string();
            assert_eq!(last, sent[usize::from(!margin)]);
            let node = unstyled(property).with_declarations(set(declared));
            assert_typed_eq(&resolved(node), &typed);
            // `text-[…]` with a token is a colour's.
            if property != StyleProperty::FontSize || !text.contains("var") {
                let classes = format!("{} {}", class(property, "40px"), class(property, text));
                let utility = set(vocabulary.resolve_classes(&classes).unwrap());
                assert_typed_eq(&resolved(unstyled(property).with_class(utility)), &typed);
            }
        }
    }
}

// U51k third review 4: multiplied by nothing, or by 1, a token in a `calc()`
// was the token itself, and a negative one ignored as if nobody computed it.
#[test]
fn a_negative_token_in_a_calc_is_nothing_but_for_a_margin() {
    let lengths = StyleProperty::ALL
        .iter()
        .copied()
        .filter(|property| matches!(property.kind(), ValueKind::Length | ValueKind::Size));
    let themes = ["", " inline"].map(|inline| {
        let source = format!("@theme{inline} {{\n  --spacing-edge: -4px;\n}}\n");
        Vocabulary::with_style_file(&source).unwrap()
    });
    for property in lengths {
        let margin = property.css_name().starts_with("margin");
        for (value, px) in [
            ("calc(var(--spacing-edge))", 0),
            ("calc(var(--spacing-edge) * 1)", 0),
            ("calc((var(--spacing-edge)))", 0),
            ("var(--spacing-edge)", 40),
        ] {
            println!("{property}: {value}");
            let typed = resolved(typed_length(property, if margin { -4 } else { px }));
            for vocabulary in &themes {
                let shown = |node| {
                    let mut tree = ComponentTree::new(Show(node));
                    let theme = Theme::default().with_tokens(vocabulary.token_table());
                    tree.set_theme(theme).unwrap();
                    tree.view()
                };
                let declared = format!("{property}: 40px; {property}: {value}");
                let declared = set(vocabulary.resolve_declarations(&declared).unwrap());
                let node = unstyled(property).with_declarations(declared);
                assert_typed_eq(&shown(node), &typed);
                // `text-[…]` with a token is a colour's.
                if property != StyleProperty::FontSize {
                    let classes = format!("{} {}", class(property, "40px"), class(property, value));
                    let utility = set(vocabulary.resolve_classes(&classes).unwrap());
                    assert_typed_eq(&shown(unstyled(property).with_class(utility)), &typed);
                }
            }
        }
    }
}

/// `property` after `40px` and then the token `--spacing-edge`, under a theme
/// that defines the token as `value`.
fn themed(property: StyleProperty, value: &str) -> Node {
    let source = format!("@theme {{\n  --spacing-edge: {value};\n}}\n");
    let vocabulary = Vocabulary::with_style_file(&source).unwrap();
    let declared = format!("{property}: 40px; {property}: var(--spacing-edge)");
    let declared = vocabulary.resolve_declarations(&declared).unwrap();
    let mut tree = ComponentTree::new(Show(unstyled(property).with_declarations(set(declared))));
    tree.set_theme(Theme::default().with_tokens(vocabulary.token_table())).unwrap();
    tree.view()
}

// U51k: a theme's own `calc()` was folded to a literal before any property
// was known, and so ignored where the same `calc()` in a declaration is 0.
#[test]
fn a_themes_computed_negative_length_is_nothing_but_for_a_margin() {
    let lengths = StyleProperty::ALL
        .iter()
        .copied()
        .filter(|property| matches!(property.kind(), ValueKind::Length | ValueKind::Size));
    for property in lengths {
        let margin = property.css_name().starts_with("margin");
        for (value, px) in
            [("calc(1px - 5px)", 0), ("calc(-4px)", 0), ("calc(-1 * 0.25rem)", 0), ("-4px", 40)]
        {
            println!("{property}: {value}");
            let typed = resolved(typed_length(property, if margin { -4 } else { px }));
            assert_typed_eq(&themed(property, value), &typed);
        }
    }
}

// U51k: `-m-[var(--x)]` was `m-[var(--x)]`: the minus was dropped, and
// nothing said so.
#[test]
fn a_negative_margin_of_a_token_is_negative() {
    let source = "@theme {\n  --spacing-edge: 4px;\n  --spacing-back: calc(1px - 5px);\n}\n\
                  @theme inline {\n  --spacing-in: 4px;\n  --spacing-out: calc(1px - 5px);\n}\n";
    let vocabulary = Vocabulary::with_style_file(source).unwrap();
    let theme = Theme::default().with_tokens(vocabulary.token_table());
    for (class, px) in [
        ("-m-[4px]", -4),
        ("-m-[calc(1px_-_5px)]", 4),
        ("-m-[var(--spacing-edge)]", -4),
        ("-m-(--spacing-edge)", -4),
        ("-m-[calc(var(--spacing-edge)*2)]", -8),
        ("-m-[calc(var(--spacing-edge)*-2)]", 8),
        ("-m-[var(--spacing-back)]", 4),
        ("-m-[var(--spacing-in)]", -4),
        ("-m-[var(--spacing-out)]", 4),
    ] {
        println!("{class}");
        let utility = set(vocabulary.resolve_classes(class).unwrap());
        let mut tree = ComponentTree::new(Show(label().with_class(utility)));
        tree.set_theme(theme.clone()).unwrap();
        let layout = LayoutStyle::new().margin(Margin::all(px));
        let typed = Node::label_with_layout("l", "text", layout);
        assert_typed_eq(&tree.view(), &resolved(typed));
    }
    let refused = vocabulary.resolve_classes("-m-[auto]");
    assert!(refused.is_err(), "`-m-[auto]` is {refused:?}");
}

// L4-F9 (L1-F11: `opacity: nan` was 0): what is not a value is refused, not
// brought into range.
#[test]
fn a_value_out_of_range_is_refused_in_both_spellings() {
    let vocabulary = Vocabulary::defaults();
    for property in StyleProperty::ALL.iter().copied() {
        let refused: &[&str] = match property.kind() {
            ValueKind::Color => &["", "#12", "rgb(0 0)", "rgb(0 0 0 / 1.1)", "rgb(nan 0 0)"],
            ValueKind::Length | ValueKind::Size => &["", "4", "nanpx", "infpx", "50%", "1vw"],
            ValueKind::Weight => &["", "0", "1001", "0.5"],
            ValueKind::Ratio => &["", "-0.1", "1.1", "101%", "nan", "inf", "-inf"],
            ValueKind::Family => &["", "''", "A,,B", "inherit"],
            ValueKind::Shadow => &["", "1px", "0 0 -1px #000", "1px 1px 1px 1px 1px", "1em 1em"],
            ValueKind::Alignment
            | ValueKind::SelfAlignment
            | ValueKind::Overflow
            | ValueKind::Display => &["", "nan", "-1"],
        };
        for text in refused {
            let declared = vocabulary.resolve_declarations(&format!("{property}: {text}"));
            assert!(declared.is_err(), "`{property}: {text}` is {declared:?}");
            let class = class(property, text);
            let utility = vocabulary.resolve_classes(&class);
            // An empty class string is no class, and `text-[…]` and
            // `font-[…]` spell two properties each.
            let another = |set: &[ConditionalDeclaration]| {
                set.iter().all(|one| one.declaration.property != property)
            };
            assert!(
                utility.as_deref().map_or(true, another),
                "`{class}` ({property}) is {utility:?}"
            );
        }
    }
    for class in [
        "opacity-101",
        "-opacity-50",
        "-p-4",
        "-w-4",
        "-min-w-4",
        "-min-h-4",
        "-max-w-4",
        "-max-h-4",
        "p-1.3",
        "w-1e2",
    ] {
        assert!(vocabulary.resolve_classes(class).is_err(), "`{class}` is not a class");
    }
}

// L4-F9: a class and a declaration that set one property on one node: the
// one added last wins, over the typed style below both.
#[test]
fn of_a_class_and_a_declaration_in_conflict_the_last_added_wins() {
    let node = || label().with_style(VisualStyle::new().background(Color::rgb(1, 1, 1)));
    let background = |node: Node| resolved(node).visual_style().background_override();
    let (class, declaration) = (classes!("bg-[#020202]"), styles!("background: #030303"));
    let classed = node().with_class(class);
    let declared = node().with_declarations(declaration);
    assert_eq!(
        background(classed.clone().with_declarations(declaration)),
        Some(Color::rgb(3, 3, 3))
    );
    assert_eq!(background(declared.with_class(class)), Some(Color::rgb(2, 2, 2)));
    assert_eq!(background(classed), Some(Color::rgb(2, 2, 2)));

    // Only what the later one names: the other edges keep the earlier one's.
    let padded = resolved(
        label().with_class(classes!("p-2")).with_declarations(styles!("padding-top: 20px")),
    );
    assert_eq!(
        padded.visual_style().padding_override(),
        Some(EdgeInsets { top: 20, ..EdgeInsets::all(8) })
    );
}

// L4-F9, L1-F1: breakpoints apply narrowest first however they are written,
// so the widest that holds wins, from the width it names on.
#[test]
fn breakpoints_apply_by_width_whatever_order_they_are_written_in() {
    for set in [
        classes!("w-10 md:w-20 lg:w-30"),
        classes!("lg:w-30 md:w-20 w-10"),
        classes!("md:w-20 w-10 lg:w-30"),
    ] {
        let mut tree = ComponentTree::new(Show(label().with_class(set)));
        for (window, width) in
            [(0, 40), (767, 40), (768, 80), (1_023, 80), (1_024, 120), (u32::MAX, 120)]
        {
            tree.set_environment(&keys::WINDOW_WIDTH, window);
            assert_eq!(tree.view().layout().width, SizeMode::Fixed(width), "{set} at {window}");
        }
    }
}

#[test]
fn a_state_variant_is_the_typed_state_style() {
    let utility =
        resolved(Node::button("b", "Go").with_class(classes!("bg-white hover:bg-[#ff0000]")));
    let typed = Node::button("b", "Go")
        .with_style(VisualStyle::new().background(Color::rgb(255, 255, 255)))
        .with_state_style(
            ControlState::Hovered,
            VisualStyle::new().background(Color::rgb(255, 0, 0)),
        );
    assert_typed_eq(&utility, &resolved(typed));
    // And the backend's resolution paints it in that state only.
    let theme = Theme::default();
    let style = |node: &Node, state| {
        let authored = StyleOverride::new(node.visual_style().clone())
            .with_states(node.state_styles().clone());
        theme.resolve(node.kind(), state, &authored).properties().background_override()
    };
    assert_eq!(style(&utility, ControlState::Hovered), Some(Color::rgb(255, 0, 0)));
    assert_eq!(style(&utility, ControlState::Normal), Some(Color::rgb(255, 255, 255)));
}

// L1-F1: `crates/rustnative-web/tests/precedence.rs` holds a browser to the
// same.
#[test]
fn a_typed_state_style_outweighs_a_class_without_a_state() {
    let (blue, red) = (Color::rgb(0, 0, 255), Color::rgb(255, 0, 0));
    let background = |set, state| {
        let node = resolved(
            Node::button("b", "Go")
                .with_state_style(ControlState::Hovered, VisualStyle::new().background(blue))
                .with_class(set),
        );
        let authored = StyleOverride::new(node.visual_style().clone())
            .with_states(node.state_styles().clone());
        Theme::default().resolve(node.kind(), state, &authored).properties().background_override()
    };
    let plain = classes!("bg-[#ff0000]");
    assert_eq!(background(plain, ControlState::Hovered), Some(blue));
    assert_eq!(background(plain, ControlState::Normal), Some(red));
    let hover = classes!("hover:bg-[#ff0000]");
    assert_eq!(background(hover, ControlState::Hovered), Some(red), "the class for that state");
}

#[test]
fn environment_variants_follow_the_environment_without_re_rendering() {
    let mut tree = ComponentTree::new(Show(label().with_class(classes!(
        "text-black dark:text-white md:w-10 rtl:ms-1 motion-reduce:hidden pointer-coarse:h-12"
    ))));
    let foreground = |tree: &ComponentTree| tree.view().visual_style().foreground_override();
    assert_eq!(foreground(&tree), Some(Color::rgb(0, 0, 0)));

    tree.set_environment(&keys::COLOR_SCHEME, ColorScheme::Dark);
    assert_eq!(foreground(&tree), Some(Color::rgb(255, 255, 255)));
    assert!(
        tree.last_render_log().is_empty(),
        "a scheme switch re-resolves; it does not re-render"
    );

    tree.set_environment(&keys::WINDOW_WIDTH, 700);
    assert_eq!(tree.view().layout().width, SizeMode::Fill, "a label fills below `md`");
    tree.set_environment(&keys::WINDOW_WIDTH, 800);
    assert_eq!(tree.view().layout().width, SizeMode::Fixed(40));

    tree.set_environment(&keys::LAYOUT_DIRECTION, rustnative_core::layout::LayoutDirection::Rtl);
    assert_eq!(tree.view().layout().margin.start, 4);

    tree.set_environment(
        &keys::REDUCED_MOTION,
        rustnative_core::animation::MotionPreference::Reduced,
    );
    assert!(tree.view().is_hidden());

    tree.set_environment(&keys::POINTER, PointerPrecision::Coarse);
    assert_eq!(tree.view().layout().height, SizeMode::Fixed(48));

    tree.set_environment(&keys::COLOR_SCHEME, ColorScheme::Light);
    assert_eq!(foreground(&tree), Some(Color::rgb(0, 0, 0)));
}

#[test]
fn rem_follows_the_text_scale() {
    let mut tree = ComponentTree::new(Show(label().with_class(classes!("w-4"))));
    assert_eq!(tree.view().layout().width, SizeMode::Fixed(16));
    tree.set_environment(&keys::TEXT_SCALE, rustnative_core::input::Scalar::new(1.5));
    assert_eq!(tree.view().layout().width, SizeMode::Fixed(24));
}

// L0-F4: a negative size is invalid CSS, so the declaration is ignored, as
// a browser ignores it, rather than reaching layout as a negative size.
#[test]
fn a_negative_width_or_height_is_ignored() {
    let unstyled = resolved(label());
    let node = resolved(label().with_declarations(styles!("width: -4px")));
    assert_eq!(node.layout(), unstyled.layout());
    let node = resolved(label().with_declarations(styles!("height: -1rem")));
    assert_eq!(node.layout(), unstyled.layout());
    let node = resolved(label().with_declarations(styles!("max-width: -4px; min-height: -1px")));
    assert_eq!(node.layout(), unstyled.layout());
}

// U37 (with L0-F4's rule): a negative padding or gap is invalid CSS too,
// so the declaration is ignored rather than reaching layout.
#[test]
fn a_negative_padding_or_gap_is_ignored() {
    let unstyled = resolved(column(ColumnStyle::default()));
    for (declaration, declarations) in [
        ("padding-top", styles!("padding-top: -4px")),
        ("padding-left", styles!("padding-left: -1rem")),
        ("gap", styles!("gap: -2px")),
    ] {
        let node = resolved(column(ColumnStyle::default()).with_declarations(declarations));
        assert_eq!(node.column_style(), unstyled.column_style(), "{declaration}");
    }
    let leaf = resolved(label().with_declarations(styles!("padding-bottom: -4px")));
    assert_eq!(leaf.visual_style(), resolved(label()).visual_style(), "a leaf's padding");
}

#[test]
fn a_theme_switch_re_resolves_every_token() {
    let mut tree = ComponentTree::new(Show(label().with_class(classes!("bg-blue-500 p-2"))));
    assert_eq!(tree.view().visual_style().background_override(), Some(color("color-blue-500")));
    let brand = Color::rgb(1, 2, 3);
    let theme = Theme::default().with_token("color-blue-500", StyleValue::Color(brand)).with_token(
        "spacing",
        StyleValue::Length(rustnative_core::style::decl::Length::Px(
            rustnative_core::style::decl::Fixed::from_int(5),
        )),
    );
    tree.set_theme(theme).unwrap();
    let view = tree.view();
    assert_eq!(view.visual_style().background_override(), Some(brand));
    assert_eq!(view.visual_style().padding_override(), Some(EdgeInsets::all(10)));
}

/// A subtree's provided scheme decides its own `dark:` classes.
#[test]
fn provided_environment_scopes_conditions() {
    struct Inner;
    impl Component for Inner {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("inner", "x").with_class(classes!("text-black dark:text-white"))
        }
        fn update(&mut self, _: Event) {}
    }
    struct Outer;
    impl Component for Outer {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("outer", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            context.provide_env(&keys::COLOR_SCHEME, ColorScheme::Dark);
            let inner = context.child::<Inner>("inner");
            Node::column(
                "outer",
                [Node::label("own", "y").with_class(classes!("text-black dark:text-white")), inner],
            )
        }
    }
    let tree = ComponentTree::new(Outer);
    let Node::Column(outer) = tree.view() else { panic!("a column") };
    assert_eq!(outer.children()[0].visual_style().foreground_override(), Some(Color::rgb(0, 0, 0)));
    let inner = &outer.children()[1];
    assert_eq!(inner.visual_style().foreground_override(), Some(Color::rgb(255, 255, 255)));
}
