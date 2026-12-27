//! Which declaration wins (`L1-F1`, `L1-F2`, `L1-F3`, indicator L1.10):
//! for every pair of variants the vocabulary has — each built-in and
//! theme variant from `Vocabulary::variant_names`, an arbitrary
//! `min-[…]:`, two `@custom-variant`s (one of them `light`), and stacked
//! variants across slots — that can hold together, in both write orders,
//! the browser's computed style, the native resolver's typed value, and
//! the documented order (`docs/styling.md`, "Which declaration wins")
//! agree.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::LazyLock;

use rustnative_core::environment::keys;
use rustnative_core::layout::LayoutDirection;
use rustnative_core::{
    ColorScheme, Component, ComponentTree, ControlState, DeclarationSet, Event, Node,
    PointerPrecision, SizeMode, StyleOverride, Theme, VisualStyle,
};
use rustnative_style::{Condition, Direction, Pointer, Scheme, State, Vocabulary};
use rustnative_web_testing::{Page, StaticServer, browser_or_skip, browser_with_or_skip};
use serde_json::json;

/// A project style file adding a custom width variant and `light-mode:`.
const STYLE: &str = "@custom-variant light-mode (@media (prefers-color-scheme: light));\n\
                     @custom-variant tablet (@media (min-width: 900px));\n";

static VOCABULARY: LazyLock<Vocabulary> =
    LazyLock::new(|| Vocabulary::with_style_file(STYLE).unwrap());

/// Every variant under test: none, each the vocabulary names, an arbitrary
/// width, and stacked variants that combine slots.
fn variants() -> Vec<String> {
    let mut variants = vec![String::new()];
    variants.extend(VOCABULARY.variant_names().into_iter().map(|name| format!("{name}:")));
    variants.push("min-[600px]:".to_owned());
    variants.extend(
        [
            "dark:md:",
            "rtl:lg:",
            "motion-safe:sm:",
            "pointer-coarse:dark:",
            "light-mode:tablet:",
            "md:hover:",
            "dark:focus:",
            "lg:active:",
            "rtl:disabled:",
            "motion-reduce:focus-visible:",
        ]
        .map(str::to_owned),
    );
    variants
}

/// The documented order, as the test's own key (so it does not lean on
/// `Condition::precedence`): a state weighs most, then pointer, colour
/// scheme, direction, width, and motion; within a slot, the order
/// `docs/styling.md` lists.
fn documented(condition: Condition) -> [u64; 6] {
    let state = match condition.state {
        None => 0,
        Some(State::Hover) => 1,
        Some(State::Focus) => 2,
        Some(State::FocusVisible) => 3,
        Some(State::Active) => 4,
        Some(State::Disabled) => 5,
    };
    let pointer = match condition.pointer {
        None => 0,
        Some(Pointer::Coarse) => 1,
        Some(Pointer::Fine) => 2,
    };
    let scheme = match condition.scheme {
        None => 0,
        Some(Scheme::Light) => 1,
        Some(Scheme::Dark) => 2,
    };
    let direction = match condition.direction {
        None => 0,
        Some(Direction::Ltr) => 1,
        Some(Direction::Rtl) => 2,
    };
    let width = condition.min_width.map_or(0, |width| u64::from(width) + 1);
    let motion = match condition.reduced_motion {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    [state, pointer, scheme, direction, width, motion]
}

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
    let declarations = VOCABULARY.resolve_classes(classes).unwrap();
    DeclarationSet::from_static(Box::leak(declarations.into_boxed_slice()))
}

fn condition(variant: &str) -> Condition {
    let declarations = VOCABULARY.resolve_classes(&format!("{variant}rounded")).unwrap();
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
    let variants = variants();
    let mut cases = Vec::new();
    for (first, a) in variants.iter().enumerate() {
        for b in &variants[first + 1..] {
            let (ca, cb) = (condition(a), condition(b));
            let Some(env) = both(ca, cb) else { continue };
            let (ra, rb) = (documented(ca), documented(cb));
            if ra == rb {
                continue;
            }
            // `a` sets value 1 and `b` value 2; the one later in the
            // documented order wins, written either way round.
            let expected = if ra < rb { 2 } else { 1 };
            for probe in [Probe::Radius, Probe::Width] {
                if probe == Probe::Width && env.state.is_some() {
                    continue;
                }
                for reversed in [false, true] {
                    let (x, y) = (probe.class(a, 1), probe.class(b, 2));
                    let classes = if reversed { format!("{y} {x}") } else { format!("{x} {y}") };
                    cases.push(Case {
                        id: format!("c{}", cases.len()),
                        probe,
                        classes,
                        env,
                        expected,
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
            let state = match env.state {
                None => ControlState::Normal,
                Some(State::Hover) => ControlState::Hovered,
                Some(State::Focus | State::FocusVisible) => ControlState::Focused,
                Some(State::Active) => ControlState::Pressed,
                Some(State::Disabled) => ControlState::Disabled,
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
    let Some(browser) = browser_with_or_skip(
        "every_backend_applies_variants_in_the_documented_order",
        &[
            "Emulation.setEmulatedMedia",
            "Emulation.setTouchEmulationEnabled",
            "Emulation.setDeviceMetricsOverride",
        ],
    ) else {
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
        emulate(&page, env);
        for case in cases.iter().filter(|case| {
            let mut own = case.env;
            own.state = None;
            own == env
        }) {
            enter(&page, &case.id, case.env.state);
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
            leave(&page, &case.id, case.env.state);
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

/// Two states at once, which only the page can be in: a native control is in
/// one, and which is its backend's to choose (`docs/styling.md`).
#[test]
fn of_two_states_that_hold_together_the_later_in_the_documented_order_wins() {
    let name = "of_two_states_that_hold_together_the_later_in_the_documented_order_wins";
    let Some(browser) = browser_or_skip(name) else {
        return;
    };
    // Each state sets a radius of its own, written in every order of three.
    let classes = ["hover:rounded-[1px]", "focus:rounded-[2px]", "active:rounded-[3px]"];
    let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let nodes = orders.iter().enumerate().map(|(index, order)| {
        let written = order.map(|which: usize| classes[which]).join(" ");
        Node::label(format!("s{index}"), "x").with_class(set(&written))
    });
    let theme = Theme::default();
    let rendered = rustnative_web::render(&Node::column("root", nodes), &theme);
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
    for (index, order) in orders.iter().enumerate() {
        let id = format!("s{index}");
        let states = |expected: [bool; 3], radius: &str| {
            let read = page
                .eval(&format!(
                    "(() => {{ const e = document.getElementById('{id}'); \
                     return [[':hover', ':focus', ':active'].map((state) => e.matches(state)), \
                     getComputedStyle(e).borderTopLeftRadius]; }})()"
                ))
                .unwrap();
            assert_eq!(read, json!([expected, radius]), "hover, focus, active; written {order:?}");
        };
        enter(&page, &id, Some(State::Hover));
        states([true, false, false], "1px");
        page.eval(&format!(
            "document.getElementById('{id}').tabIndex = 0; \
             document.getElementById('{id}').focus(); true"
        ))
        .unwrap();
        states([true, true, false], "2px");
        enter(&page, &id, Some(State::Active));
        states([true, true, true], "3px");
        leave(&page, &id, Some(State::Active));
        leave(&page, &id, Some(State::Focus));
        states([true, false, false], "1px");
    }
}

/// Puts the browser in `env` (its media, width, and direction).
fn emulate(page: &Page, env: Condition) {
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
}

/// Puts the element `id` in `state`: the pointer over it, keyboard focus
/// (so `:focus-visible` holds too), the pointer pressed on it, or
/// `aria-disabled`.
fn enter(page: &Page, id: &str, state: Option<State>) {
    match state {
        None => page.mouse("mouseMoved", 0.0, 0.0, 0).unwrap(),
        Some(State::Hover) => {
            let (x, y) = page.center(&format!("#{id}")).unwrap();
            page.mouse("mouseMoved", x, y, 0).unwrap();
        }
        Some(State::Focus | State::FocusVisible) => {
            page.mouse("mouseMoved", 0.0, 0.0, 0).unwrap();
            page.eval(&format!(
                "{{ for (const e of document.querySelectorAll('[tabindex]')) e.removeAttribute('tabindex'); \
                 const start = document.createElement('span'); start.id = 'focus-start'; \
                 start.tabIndex = -1; document.body.prepend(start); start.focus(); \
                 document.getElementById('{id}').tabIndex = 0; }}"
            ))
            .unwrap();
            for kind in ["keyDown", "keyUp"] {
                page.call(
                    "Input.dispatchKeyEvent",
                    json!({ "type": kind, "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9 }),
                )
                .unwrap();
            }
            page.eval("document.getElementById('focus-start').remove()").unwrap();
            let focused = page
                .eval(&format!(
                    "document.activeElement.id === '{id}' && \
                     document.activeElement.matches(':focus-visible')"
                ))
                .unwrap();
            assert_eq!(focused, json!(true), "keyboard focus reached #{id}");
        }
        Some(State::Active) => {
            let (x, y) = page.center(&format!("#{id}")).unwrap();
            page.mouse("mouseMoved", x, y, 0).unwrap();
            page.mouse("mousePressed", x, y, 1).unwrap();
        }
        Some(State::Disabled) => {
            page.mouse("mouseMoved", 0.0, 0.0, 0).unwrap();
            page.eval(&format!(
                "document.getElementById('{id}').setAttribute('aria-disabled', 'true')"
            ))
            .unwrap();
        }
    }
}

/// Undoes [`enter`].
fn leave(page: &Page, id: &str, state: Option<State>) {
    match state {
        Some(State::Focus | State::FocusVisible) => {
            page.eval(&format!(
                "document.getElementById('{id}').blur(); \
                 document.getElementById('{id}').removeAttribute('tabindex')"
            ))
            .unwrap();
        }
        Some(State::Active) => {
            let (x, y) = page.center(&format!("#{id}")).unwrap();
            page.mouse("mouseReleased", x, y, 1).unwrap();
        }
        Some(State::Disabled) => {
            page.eval(&format!("document.getElementById('{id}').removeAttribute('aria-disabled')"))
                .unwrap();
        }
        None | Some(State::Hover) => {}
    }
}

/// Sets apply in the order they were added, on every backend: a later
/// set's declaration wins over an earlier set's where both hold, whatever
/// the two sets' class names hash to — except that a state weighs most.
#[test]
fn a_later_set_wins_on_every_backend() {
    let md = Condition { min_width: Some(768), ..Condition::ALWAYS };
    let hover = Condition { state: Some(State::Hover), ..Condition::ALWAYS };
    // (first set, second set, environment, expected radius)
    let cases = [
        ("rounded-[1px]", "rounded-[2px]", Condition::ALWAYS, 2),
        ("rounded-[2px]", "rounded-[1px]", Condition::ALWAYS, 1),
        ("md:rounded-[1px]", "rounded-[2px]", md, 2),
        ("rounded-[2px]", "md:rounded-[1px]", md, 1),
        ("md:rounded-[1px]", "rounded-[2px]", Condition::ALWAYS, 2),
        ("rounded-[2px]", "md:rounded-[1px]", Condition::ALWAYS, 2),
        ("hover:rounded-[1px]", "rounded-[2px]", hover, 1),
    ];
    let node = |id: String, first: &str, second: &str| {
        Node::label(id, "x").with_class(set(first)).with_class(set(second))
    };
    for (index, (first, second, env, expected)) in cases.iter().enumerate() {
        let case = Case {
            id: format!("s{index}"),
            probe: Probe::Radius,
            classes: String::new(),
            env: *env,
            expected: *expected,
        };
        let mut tree = ComponentTree::new(Show(node(case.id.clone(), first, second)));
        tree.set_environment(&keys::WINDOW_WIDTH, width_for(*env));
        let view = tree.view();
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
        assert_eq!(
            format!("{}px", radius.unwrap_or(0)),
            case.probe.css(case.expected),
            "native: {first} then {second} under {env}"
        );
    }

    let Some(browser) = browser_with_or_skip(
        "a_later_set_wins_on_every_backend",
        &[
            "Emulation.setEmulatedMedia",
            "Emulation.setTouchEmulationEnabled",
            "Emulation.setDeviceMetricsOverride",
        ],
    ) else {
        return;
    };
    let view = Node::column(
        "root",
        cases
            .iter()
            .enumerate()
            .map(|(index, (first, second, ..))| node(format!("s{index}"), first, second)),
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
    for (index, (first, second, env, expected)) in cases.iter().enumerate() {
        let id = format!("s{index}");
        let mut media = *env;
        media.state = None;
        emulate(&page, media);
        enter(&page, &id, env.state);
        let web = page
            .eval(&format!("getComputedStyle(document.getElementById('{id}')).borderTopLeftRadius"))
            .unwrap();
        leave(&page, &id, env.state);
        assert_eq!(
            web.as_str(),
            Some(format!("{expected}px").as_str()),
            "web: {first} then {second} under {env}"
        );
    }
}

/// A typed state style wins over every class without a state, and a class
/// for the same state wins over it, on every backend.
#[test]
fn a_typed_state_style_wins_over_a_stateless_class_on_every_backend() {
    let radius = |radius| VisualStyle::new().border_radius(radius);
    let state = |state| Condition { state, ..Condition::ALWAYS };
    let md = Condition { min_width: Some(768), ..state(Some(State::Hover)) };
    // (typed state style, the node's sets, environment, expected radius):
    // the typed style sets 1, the classes 2 and 3.
    let cases = [
        (ControlState::Hovered, vec!["rounded-[2px]"], state(Some(State::Hover)), 1),
        (ControlState::Hovered, vec!["rounded-[2px]"], state(None), 2),
        (ControlState::Focused, vec!["rounded-[2px]"], state(Some(State::Focus)), 1),
        (ControlState::Pressed, vec!["rounded-[2px]"], state(Some(State::Active)), 1),
        (ControlState::Disabled, vec!["rounded-[2px]"], state(Some(State::Disabled)), 1),
        (ControlState::Hovered, vec!["md:rounded-[2px]"], md, 1),
        (
            ControlState::Hovered,
            vec!["rounded-[3px]", "rounded-[2px]"],
            state(Some(State::Hover)),
            1,
        ),
        (ControlState::Hovered, vec!["hover:rounded-[2px]"], state(Some(State::Hover)), 2),
        (
            ControlState::Hovered,
            vec!["hover:rounded-[2px]", "rounded-[3px]"],
            state(Some(State::Hover)),
            2,
        ),
    ];
    let node = |index: usize| {
        let (typed, sets, ..) = &cases[index];
        sets.iter().fold(
            Node::label(format!("t{index}"), "x")
                .with_style(radius(9))
                .with_state_style(*typed, radius(1)),
            |node, classes| node.with_class(set(classes)),
        )
    };
    for (index, (typed, sets, env, expected)) in cases.iter().enumerate() {
        let mut tree = ComponentTree::new(Show(node(index)));
        tree.set_environment(&keys::WINDOW_WIDTH, width_for(*env));
        let view = tree.view();
        let authored = StyleOverride::new(view.visual_style().clone())
            .with_states(view.state_styles().clone());
        let state = if env.state.is_some() { *typed } else { ControlState::Normal };
        let native = Theme::default().resolve(view.kind(), state, &authored);
        assert_eq!(
            native.properties().border_radius_override(),
            Some(*expected),
            "native: {typed:?} against {sets:?} under {env}"
        );
    }

    let Some(browser) =
        browser_or_skip("a_typed_state_style_wins_over_a_stateless_class_on_every_backend")
    else {
        return;
    };
    let theme = Theme::default();
    let rendered =
        rustnative_web::render(&Node::column("root", (0..cases.len()).map(node)), &theme);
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
    for (index, (typed, sets, env, expected)) in cases.iter().enumerate() {
        let id = format!("t{index}");
        emulate(&page, Condition { state: None, ..*env });
        enter(&page, &id, env.state);
        let web = page
            .eval(&format!("getComputedStyle(document.getElementById('{id}')).borderTopLeftRadius"))
            .unwrap();
        leave(&page, &id, env.state);
        assert_eq!(
            web.as_str(),
            Some(format!("{expected}px").as_str()),
            "web: {typed:?} against {sets:?} under {env}"
        );
    }
}
