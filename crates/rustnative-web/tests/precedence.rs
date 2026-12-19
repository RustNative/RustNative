//! Which declaration wins (`L1-F1`, `L1-F2`, `L1-F3`, indicator L1.10):
//! for every pair of variants that can hold together, in both write
//! orders, the browser's computed style, the native resolver's typed
//! value, and the documented vocabulary order (`Condition::precedence`,
//! Tailwind CSS v4's variant order) agree.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::environment::keys;
use rustnative_core::layout::LayoutDirection;
use rustnative_core::{
    ColorScheme, Component, ComponentTree, ControlState, DeclarationSet, Event, Node,
    PointerPrecision, SizeMode, StyleOverride, Theme,
};
use rustnative_style::{Condition, Direction, Pointer, Scheme, State, Vocabulary};
use rustnative_web_testing::{StaticServer, browser_or_skip};
use serde_json::json;

/// The variants under test, in the documented order: where two hold, the
/// later one wins.
const ORDER: [&str; 11] = [
    "",
    "motion-safe:",
    "motion-reduce:",
    "md:",
    "lg:",
    "ltr:",
    "rtl:",
    "dark:",
    "pointer-coarse:",
    "pointer-fine:",
    "hover:",
];

/// A property the two classes set, the value each sets, and how a backend
/// reads it back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Probe {
    /// `border-radius`: visual, so a state variant may set it.
    Radius,
    /// `width`: contextual on the Web (the node's own class).
    Width,
}

impl Probe {
    fn class(self, variant: &str, which: usize) -> String {
        match self {
            Self::Radius => format!("{variant}rounded-[{which}px]"),
            Self::Width => format!("{variant}w-[{}px]", which * 10),
        }
    }

    fn css(self, which: usize) -> String {
        match self {
            Self::Radius => format!("{which}px"),
            Self::Width => format!("{}px", which * 10),
        }
    }
}

struct Case {
    id: String,
    probe: Probe,
    classes: String,
    env: Condition,
    expected: usize,
}

fn set(classes: &str) -> DeclarationSet {
    let declarations = Vocabulary::defaults().resolve_classes(classes).unwrap();
    DeclarationSet::from_static(Box::leak(declarations.into_boxed_slice()))
}

fn condition(variant: &str) -> Condition {
    let declarations =
        Vocabulary::defaults().resolve_classes(&format!("{variant}rounded")).unwrap();
    declarations[0].condition
}

/// Both conditions at once (the test's own, so it does not lean on the
/// code under test), or `None` when they contradict.
fn both(a: Condition, b: Condition) -> Option<Condition> {
    fn one<T: PartialEq + Copy>(a: Option<T>, b: Option<T>, out: &mut bool) -> Option<T> {
        if a.is_some() && b.is_some() && a != b {
            *out = false;
        }
        a.or(b)
    }
    let mut ok = true;
    let condition = Condition {
        state: one(a.state, b.state, &mut ok),
        scheme: one(a.scheme, b.scheme, &mut ok),
        min_width: a.min_width.max(b.min_width),
        direction: one(a.direction, b.direction, &mut ok),
        reduced_motion: one(a.reduced_motion, b.reduced_motion, &mut ok),
        pointer: one(a.pointer, b.pointer, &mut ok),
    };
    ok.then_some(condition)
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (first, a) in ORDER.iter().enumerate() {
        for b in ORDER.iter().skip(first + 1) {
            let Some(env) = both(condition(a), condition(b)) else { continue };
            for probe in [Probe::Radius, Probe::Width] {
                if probe == Probe::Width && env.state.is_some() {
                    continue;
                }
                // `a` sets value 1 and `b` value 2; `b` is later in the
                // documented order, so 2 wins, written either way round.
                for reversed in [false, true] {
                    let (x, y) = (probe.class(a, 1), probe.class(b, 2));
                    let classes = if reversed { format!("{y} {x}") } else { format!("{x} {y}") };
                    cases.push(Case {
                        id: format!("c{}", cases.len()),
                        probe,
                        classes,
                        env,
                        expected: 2,
                    });
                }
            }
        }
    }
    cases
}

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

fn width_for(env: Condition) -> u32 {
    env.min_width.map_or(500, |width| width + 32)
}

/// What the native resolver gives, as CSS text.
fn native(case: &Case) -> String {
    let node = Node::label(case.id.clone(), "x").with_class(set(&case.classes));
    let mut tree = ComponentTree::new(Show(node));
    let env = case.env;
    tree.set_environment(
        &keys::COLOR_SCHEME,
        if env.scheme == Some(Scheme::Dark) { ColorScheme::Dark } else { ColorScheme::Light },
    );
    tree.set_environment(&keys::WINDOW_WIDTH, width_for(env));
    tree.set_environment(
        &keys::LAYOUT_DIRECTION,
        if env.direction == Some(Direction::Rtl) {
            LayoutDirection::Rtl
        } else {
            LayoutDirection::Ltr
        },
    );
    tree.set_environment(
        &keys::REDUCED_MOTION,
        if env.reduced_motion == Some(true) {
            rustnative_core::animation::MotionPreference::Reduced
        } else {
            rustnative_core::animation::MotionPreference::Full
        },
    );
    tree.set_environment(
        &keys::POINTER,
        if env.pointer == Some(Pointer::Coarse) {
            PointerPrecision::Coarse
        } else {
            PointerPrecision::Fine
        },
    );
    let view = tree.view();
    match case.probe {
        Probe::Radius => {
            let state = if env.state == Some(State::Hover) {
                ControlState::Hovered
            } else {
                ControlState::Normal
            };
            let authored = StyleOverride::new(view.visual_style().clone())
                .with_states(view.state_styles().clone());
            let radius = Theme::default()
                .resolve(view.kind(), state, &authored)
                .properties()
                .border_radius_override();
            format!("{}px", radius.unwrap_or(0))
        }
        Probe::Width => match view.layout().width {
            SizeMode::Fixed(width) => format!("{width}px"),
            other => format!("{other:?}"),
        },
    }
}

#[test]
fn every_backend_applies_variants_in_the_documented_order() {
    let cases = cases();
    assert!(cases.len() > 150, "the table covers every pair: {}", cases.len());
    // The native resolver and the documented order, everywhere.
    for case in &cases {
        assert_eq!(
            native(case),
            case.probe.css(case.expected),
            "native: `{}` under {}",
            case.classes,
            case.env
        );
    }

    // The browser, where one is installed.
    let Some(browser) = browser_or_skip("every_backend_applies_variants_in_the_documented_order")
    else {
        return;
    };
    let view = Node::column(
        "root",
        cases.iter().map(|case| Node::label(case.id.clone(), "x").with_class(set(&case.classes))),
    );
    let theme = Theme::default();
    let rendered = rustnative_web::render(&view, &theme);
    let page_text = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>t</title>\
         <style>{}</style></head><body>{}</body></html>",
        rendered.css(&theme),
        rendered.html
    );
    let server = StaticServer::start().unwrap();
    server.set("/", rustnative_web_testing::Response::ok("text/html; charset=utf-8", page_text));
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();

    let mut environments: Vec<Condition> = Vec::new();
    for case in &cases {
        let mut env = case.env;
        env.state = None;
        if !environments.contains(&env) {
            environments.push(env);
        }
    }
    let mut checked = 0;
    for env in environments {
        let scheme = if env.scheme == Some(Scheme::Dark) { "dark" } else { "light" };
        let motion = if env.reduced_motion == Some(true) { "reduce" } else { "no-preference" };
        let pointer = if env.pointer == Some(Pointer::Coarse) { "coarse" } else { "fine" };
        page.call(
            "Emulation.setEmulatedMedia",
            json!({ "features": [
                { "name": "prefers-color-scheme", "value": scheme },
                { "name": "prefers-reduced-motion", "value": motion },
            ] }),
        )
        .unwrap();
        // `pointer` is not a feature `setEmulatedMedia` takes: a primary
        // touch pointer is what makes the browser's pointer coarse.
        page.call(
            "Emulation.setTouchEmulationEnabled",
            json!({ "enabled": pointer == "coarse", "maxTouchPoints": 1 }),
        )
        .unwrap();
        page.emulate(None, Some(width_for(env))).unwrap();
        let dir = if env.direction == Some(Direction::Rtl) { "rtl" } else { "ltr" };
        page.eval(&format!("document.documentElement.dir = '{dir}'")).unwrap();
        let emulated = page
            .eval(&format!(
                "[matchMedia('(pointer: {pointer})').matches, \
                 matchMedia('(prefers-reduced-motion: {motion})').matches, \
                 matchMedia('(prefers-color-scheme: {scheme})').matches]"
            ))
            .unwrap();
        assert_eq!(emulated, json!([true, true, true]), "the browser emulates {env}");
        for case in cases.iter().filter(|case| {
            let mut own = case.env;
            own.state = None;
            own == env
        }) {
            if case.env.state == Some(State::Hover) {
                let (x, y) = page.center(&format!("#{}", case.id)).unwrap();
                page.mouse("mouseMoved", x, y, 0).unwrap();
            } else {
                page.mouse("mouseMoved", 0.0, 0.0, 0).unwrap();
            }
            let property = match case.probe {
                Probe::Radius => "borderTopLeftRadius",
                Probe::Width => "width",
            };
            let web = page
                .eval(&format!(
                    "getComputedStyle(document.getElementById('{}')).{property}",
                    case.id
                ))
                .unwrap();
            assert_eq!(
                web.as_str(),
                Some(case.probe.css(case.expected).as_str()),
                "web: `{}` under {} ({property})",
                case.classes,
                case.env
            );
            checked += 1;
        }
    }
    assert_eq!(checked, cases.len());
}

/// Sets apply in the order they were added, on every backend: a later
/// set's declaration wins over an earlier set's, whatever the two sets'
/// class names hash to.
#[test]
fn a_later_set_wins_on_every_backend() {
    let node = |first: &str, second: &str| {
        Node::label("n", "x").with_class(set(first)).with_class(set(second))
    };
    for (first, second, expected) in [
        ("rounded-[1px]", "rounded-[2px]", "2px"),
        ("rounded-[2px]", "rounded-[1px]", "1px"),
        ("md:rounded-[1px]", "rounded-[2px]", "2px"),
    ] {
        let view = ComponentTree::new(Show(node(first, second))).view();
        assert_eq!(
            format!("{}px", view.visual_style().border_radius_override().unwrap_or(0)),
            expected,
            "native: {first} then {second}"
        );
        let rendered = rustnative_web::render(&node(first, second), &Theme::default());
        let css = rendered.css(&Theme::default());
        let class = rendered
            .html
            .split("class=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap()
            .split(' ')
            .filter(|class| class.starts_with('d'))
            .collect::<Vec<_>>();
        assert_eq!(class.len(), 1, "one declarations class for the node: {class:?}");
        // The class's rules end with the second set's.
        let rule = css.split(&format!(".{}", class[0])).last().unwrap();
        assert!(rule.contains(&format!("border-radius:{}", second_value(second))), "{css}");
    }
}

fn second_value(classes: &str) -> String {
    classes.rsplit('[').next().unwrap().trim_end_matches(']').to_owned()
}
