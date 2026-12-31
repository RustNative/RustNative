//! Accessibility on a real device (Phase 4), read the way TalkBack reads
//! it: through `UiAutomation`'s `AccessibilityNodeInfo` tree, with the
//! actions a screen reader performs.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, Application,
    Color, Component, DrawList, Event, LayoutStyle, LiveRegion, Node, NodeId, Paint, Rect, RectF,
    Size, SizeMode, VirtualElement, Window,
};

use super::harness::{Harness, Instrumentation, java, keep, on_main, with_kept};
use crate::jni_host::{Arg, Class};

/// A settings form with every kind of annotation.
struct Form {
    wifi: bool,
    volume: i64,
    pressed: u32,
    element: Option<String>,
    /// Actions on the chart as a whole.
    chart: u32,
    launch: String,
}

/// What the next form shows, and no other: a tree without it is of the form
/// before ([`the_tree`]).
fn next_launch() -> String {
    static LAUNCHES: AtomicU32 = AtomicU32::new(1);
    format!("launch {}", LAUNCHES.fetch_add(1, Ordering::Relaxed))
}

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let launch = next_launch();
        Self { wifi: true, volume: 4, pressed: 0, element: None, chart: 0, launch }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let chart = DrawList::new()
            .fill_rect(RectF::new(0.0, 0.0, 50.0, 80.0), Paint::color(Color::rgb(30, 120, 200)))
            .fill_rect(RectF::new(60.0, 20.0, 50.0, 60.0), Paint::color(Color::rgb(200, 120, 30)));
        Node::column(
            "root",
            vec![
                Node::label("title", "Settings").with_accessibility(AccessibilityInfo::new(
                    AccessibilityRole::Heading { level: 1 },
                )),
                Node::checkbox("wifi", "Wi-Fi", self.wifi),
                Node::slider("volume", self.volume, 0, 10),
                Node::label("name-label", "Your name"),
                Node::text_input("name", "").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("name-label"),
                ),
                Node::column(
                    "custom",
                    [Node::label("custom-text", format!("Pressed {}", self.pressed))],
                )
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Button)
                        .name("Custom action")
                        .automation_id("custom")
                        .action(AccessibleActionKind::Invoke)
                        .focusable(true),
                ),
                Node::label(
                    "status",
                    format!("Element {}", self.element.as_deref().unwrap_or("none")),
                )
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite),
                ),
                Node::label("whole", format!("Chart {}", self.chart)),
                Node::label("launch", self.launch.clone()),
                Node::canvas("chart", chart, LayoutStyle::default().height(SizeMode::Fixed(90)))
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::Canvas)
                            .name("Chart")
                            .element(VirtualElement::new(
                                "bar-a",
                                AccessibilityInfo::new(AccessibilityRole::Image)
                                    .name("Bar A")
                                    .action(AccessibleActionKind::Invoke),
                                Rect::new(0, 0, 50, 80),
                            ))
                            .element(VirtualElement::new(
                                "bar-b",
                                AccessibilityInfo::new(AccessibilityRole::Image)
                                    .name("Bar B")
                                    .action(AccessibleActionKind::Invoke)
                                    .element(VirtualElement::new(
                                        "bar-b-label",
                                        AccessibilityInfo::new(AccessibilityRole::Label)
                                            .name("Bar B's label"),
                                        Rect::new(60, 20, 50, 20),
                                    )),
                                Rect::new(60, 20, 50, 60),
                            )),
                    ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Toggled { target, on } if target == NodeId::from_key("wifi") => self.wifi = on,
            Event::ValueChanged { target, value } if target == NodeId::from_key("volume") => {
                self.volume = value;
            }
            Event::AccessibilityAction { target, element, action: AccessibleAction::Invoke } => {
                if target == NodeId::from_key("custom") {
                    self.pressed += 1;
                } else if let Some(element) = element {
                    self.element = element.local_key();
                } else {
                    self.chart += 1;
                }
            }
            _ => {}
        }
    }
}

/// One node of the dumped tree.
#[derive(Debug, Clone)]
struct A11y {
    depth: usize,
    class: String,
    text: String,
    description: String,
    id: String,
    flags: String,
    range: String,
    labelled_by: String,
    bounds: String,
}

fn parse(dump: &str) -> Vec<A11y> {
    dump.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            (fields.len() >= 11).then(|| A11y {
                depth: fields[0].parse().unwrap_or(0),
                class: fields[1].to_owned(),
                text: fields[2].to_owned(),
                description: fields[3].to_owned(),
                id: fields[4].to_owned(),
                flags: fields[5].to_owned(),
                range: fields[6].to_owned(),
                labelled_by: fields[8].to_owned(),
                bounds: fields[10].to_owned(),
            })
        })
        .collect()
}

fn find<'a>(nodes: &'a [A11y], what: &str) -> &'a A11y {
    nodes
        .iter()
        .find(|node| node.id == what || node.text == what || node.description == what)
        .unwrap_or_else(|| panic!("no node `{what}` in the tree:\n{nodes:#?}"))
}

fn launch_form() {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Form::new(()),
            Window::new("Form", Size::new(360, 700)),
        )));
    });
}

fn label(key: &'static str) -> String {
    on_main(move || with_kept(|harness| harness.text(key).unwrap_or_default()))
}

/// Every element of the tree a screen reader sees. For a moment it still sees
/// what was on the screen before, which may be the same form.
fn the_tree(instrumentation: &Instrumentation) -> Vec<A11y> {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let launch = label("launch");
    loop {
        instrumentation.wait_idle();
        let tree = parse(&instrumentation.dump_accessibility());
        let shown = tree.iter().any(|node| node.text == launch);
        if shown {
            return tree;
        }
        assert!(std::time::Instant::now() < until, "a service sees the form: no {launch:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// Told in a list on every version, and outside one from Android 9 on only.
pub(super) fn a_title_is_told_as_a_heading(instrumentation: &Instrumentation) {
    if instrumentation.api_level() < 28 {
        super::harness::skip("before Android 9 a service hears of a heading in a list only");
    }
    launch_form();
    let tree = the_tree(instrumentation);
    let title = find(&tree, "Settings");
    assert!(title.flags.contains('h'), "the title is a heading: {title:?}");
}

pub(super) fn the_tree_carries_the_portable_model(instrumentation: &Instrumentation) {
    launch_form();
    let tree = the_tree(instrumentation);
    let wifi = find(&tree, "Wi-Fi");
    assert_eq!(wifi.class, "android.widget.CheckBox");
    assert!(
        wifi.flags.contains('c') && wifi.flags.contains('C'),
        "checkable and checked: {wifi:?}"
    );
    let volume =
        tree.iter().find(|node| node.class == "android.widget.SeekBar").expect("the slider");
    assert!(volume.range.starts_with("0.0:10.0:4.0"), "the range: {volume:?}");
    let name = tree.iter().find(|node| node.id == "name").expect("the field, found by its key");
    assert_eq!(name.labelled_by, "Your name", "labelled by its label: {name:?}");
    let custom = find(&tree, "custom");
    assert_eq!(custom.class, "android.widget.Button");
    assert_eq!(custom.description, "Custom action");
    assert!(
        custom.flags.contains('k'),
        "a container with an Invoke action is clickable: {custom:?}"
    );
    let bar = find(&tree, "Bar A");
    assert_eq!(bar.class, "android.widget.ImageView", "a virtual element, with its role: {bar:?}");
    // L6-F73: an element inside an element is found inside it.
    let at = tree.iter().position(|node| node.description == "Bar B").expect("the second bar");
    assert_eq!(tree[at + 1].description, "Bar B's label");
    assert_eq!(tree[at + 1].depth, tree[at].depth + 1);
}

pub(super) fn a_screen_readers_actions_reach_the_component(instrumentation: &Instrumentation) {
    launch_form();
    instrumentation.wait_idle();
    // ACTION_CLICK (16) on the custom control: the portable Invoke.
    assert!(
        instrumentation.perform_accessibility_action("custom", 16, 0.0),
        "the custom control took the click"
    );
    instrumentation
        .wait_for("the invoke", Duration::from_secs(5), || label("custom-text") == "Pressed 1");
    // ACTION_CLICK on a virtual element: Invoke with the element.
    assert!(
        instrumentation.perform_accessibility_action("Bar B", 16, 0.0),
        "the element took the click"
    );
    instrumentation.wait_for("the element's invoke", Duration::from_secs(5), || {
        label("status") == "Element bar-b"
    });
    // ACTION_SET_PROGRESS on the native seek bar: its own action, reported
    // as the person's value.
    assert!(
        instrumentation.perform_accessibility_action("volume", android_set_progress(), 7.0),
        "the slider took the value"
    );
    instrumentation.wait_for("the slider's value", Duration::from_secs(5), || {
        on_main(|| {
            with_kept(|harness| {
                harness.with_application(|application| {
                    format!("{:?}", application.view()).contains("Slider { value: 7")
                })
            })
        })
    });
}

/// `android.R.id.accessibilityActionSetProgress`.
const fn android_set_progress() -> i32 {
    0x0102_003d
}

pub(super) fn the_tree_is_served_to_a_running_talkback(instrumentation: &Instrumentation) {
    const TALKBACK: &str =
        "com.google.android.marvin.talkback/com.google.android.marvin.talkback.TalkBackService";
    let installed = instrumentation.shell("pm list packages com.google.android.marvin.talkback");
    if !installed.contains("talkback") && instrumentation.api_level() < 28 {
        super::harness::skip("Android 8's emulator image has no TalkBack");
    }
    assert!(installed.contains("talkback"), "TalkBack is installed on this device");
    // Put back in the other order: the service last.
    let _service = instrumentation.set("secure", "enabled_accessibility_services", TALKBACK);
    let _enabled = instrumentation.set("secure", "accessibility_enabled", "1");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !instrumentation.touch_exploration() {
        assert!(std::time::Instant::now() < deadline, "TalkBack did not start exploring by touch");
        std::thread::sleep(Duration::from_millis(200));
    }
    // TalkBack opens its own tutorial when it starts: the form comes
    // back in front of it.
    std::thread::sleep(Duration::from_secs(2));
    instrumentation.bring_to_front();
    launch_form();
    let tree = the_tree(instrumentation);
    assert!(find(&tree, "Settings").flags.contains('h'));
    // ACTION_ACCESSIBILITY_FOCUS (64) on a virtual element: the
    // provider moves TalkBack's focus there. TalkBack moves focus itself
    // as windows change, so the focus is asked for until it holds.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            instrumentation.perform_accessibility_action("Bar A", 64, 0.0),
            "Bar A took accessibility focus"
        );
        std::thread::sleep(Duration::from_millis(300));
        if find(&the_tree(instrumentation), "Bar A").flags.contains('a') {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "Bar A never held TalkBack's focus");
    }
}

/// Things to choose from, and what was chosen of them.
struct Choices {
    chosen: Vec<String>,
    launch: String,
}

impl Component for Choices {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { chosen: Vec::new(), launch: next_launch() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let item = |key: &str, selected| {
            AccessibilityInfo::new(AccessibilityRole::ListItem).name(key).selected(selected)
        };
        Node::column(
            "root",
            vec![
                Node::column("row", [Node::label("row-text", "A row")])
                    .with_accessibility(item("row", false)),
                Node::column("taken", [Node::label("taken-text", "Taken")])
                    .with_accessibility(item("taken", true)),
                Node::label("line", "A line").with_accessibility(item("line", false)),
                Node::button("tab", "A tab").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Tab).name("tab").selected(false),
                ),
                Node::canvas(
                    "drawn",
                    DrawList::new(),
                    LayoutStyle::new().height(SizeMode::Fixed(40)).width(SizeMode::Fixed(200)),
                )
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Canvas)
                        .element(VirtualElement::new(
                            "a-bar",
                            item("a bar", false),
                            Rect::new(0, 0, 50, 40),
                        ))
                        .element(VirtualElement::new(
                            "a-taken-bar",
                            item("a taken bar", true),
                            Rect::new(60, 0, 50, 40),
                        )),
                ),
                Node::column("busy", [Node::label("busy-text", "On its way")]).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Group).busy(true),
                ),
                Node::label("needed", "Terms").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Label).required(true),
                ),
                Node::text_input("field", "typed").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).required(true),
                ),
                Node::label("chosen", self.chosen.join(" ")),
                Node::label("launch", self.launch.clone()),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let (target, how) = match event {
            Event::AccessibilityAction { target, action: AccessibleAction::Select, .. } => {
                (target, "select")
            }
            Event::Click { target, .. } => (target, "click"),
            _ => return,
        };
        let key = ["row", "taken", "line", "tab", "drawn"]
            .into_iter()
            .find(|key| target == NodeId::from_key(key))
            .unwrap_or("another");
        self.chosen.push(format!("{key}:{how}"));
    }
}

fn launch_choices() {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Choices::new(()),
            Window::new("Choices", Size::new(360, 640)),
        )));
    });
}

// What can be selected could be chosen by touch, and not with a screen
// reader: its double tap is a click, which nothing took, and Android's own
// answer to the action that selects only drew it as chosen.
pub(super) fn a_screen_reader_can_choose_what_is_selectable(instrumentation: &Instrumentation) {
    const CLICK: i32 = 16;
    const SELECT: i32 = 4;
    launch_choices();
    let tree = the_tree(instrumentation);
    let offered = |key: &str| {
        let flags = &find(&tree, key).flags;
        assert!(!flags.contains('L'), "{key} offers to be chosen no more");
        (flags.contains('k'), flags.contains('S'), flags.contains('s'))
    };
    assert_eq!(offered("row"), (true, true, false), "(click, select, selected)");
    assert_eq!(offered("taken"), (true, false, true), "(click, select, selected)");
    assert_eq!(offered("line"), (true, true, false), "(click, select, selected)");
    assert_eq!(offered("tab"), (true, true, false), "(click, select, selected)");
    assert_eq!(offered("a bar"), (true, true, false), "(click, select, selected)");
    assert_eq!(offered("a taken bar"), (true, false, true), "(click, select, selected)");
    for (key, action) in [
        ("row", CLICK),
        ("row", SELECT),
        ("line", CLICK),
        ("line", SELECT),
        ("tab", SELECT),
        ("a bar", CLICK),
        ("a bar", SELECT),
    ] {
        assert!(instrumentation.perform_accessibility_action(key, action, 0.0), "{key} {action}");
        instrumentation.wait_idle();
    }
    instrumentation.wait_for("the choices", Duration::from_secs(5), || {
        label("chosen").split(' ').count() == 7
    });
    assert_eq!(
        label("chosen"),
        "row:select row:select line:select line:select tab:click drawn:select drawn:select"
    );
}

// Before API 30 an element has no state of its own to tell.
pub(super) fn an_older_android_is_told_the_state_too(instrumentation: &Instrumentation) {
    let as_android = |sdk: i32| {
        on_main(move || drop(java(Class::Probe, "accessibleAs", "(I)V", &[Arg::Int(sdk)])));
    };
    as_android(29);
    launch_choices();
    let tree = the_tree(instrumentation);
    as_android(0);
    let needed = find(&tree, "Terms");
    assert_eq!(needed.description, "Terms, Required");
    let field = tree.iter().find(|node| node.id == "field").expect("the field");
    assert_eq!((field.text.as_str(), field.description.as_str()), ("typed", ""), "{field:?}");
    // Nor is it read in place of what a container without a name has in it.
    let busy = tree.iter().find(|node| node.id == "busy").expect("the container");
    assert_eq!(busy.description, "", "{busy:?}");
}

/// Each kind of field, there or not.
struct Fields(bool);

const FIELDS: [&str; 6] = ["masked", "plain", "notes", "empty", "hidden", "number"];

impl Component for Fields {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(true)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("switch", "Switch")];
        if self.0 {
            children.push(Node::column(
                "fields",
                [
                    Node::text_input("masked", "hunter2").masked(true),
                    Node::text_input("plain", "a plain one"),
                    Node::multiline_text("notes", "One\nTwo"),
                    Node::text_input("empty", ""),
                    Node::text_input("hidden", "").masked(true),
                    Node::spinner("number", 30, 0, 50),
                ],
            ));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 = !self.0;
        }
    }
}

fn launch_fields() {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Fields::new(()),
            Window::new("Fields", Size::new(360, 640)),
        )));
    });
}

/// What a service is told of the field `key` on Android `sdk`. The nodes are
/// kept until `forgetNodes`.
fn told(harness: &Harness, key: &str, sdk: i32) -> Vec<String> {
    drop(java(Class::Probe, "accessibleAs", "(I)V", &[Arg::Int(sdk)]));
    let view = harness.expect(key);
    let told =
        java(Class::Probe, "told", "(Landroid/view/View;)[Ljava/lang/String;", &[Arg::Obj(&view)])
            .strings();
    drop(java(Class::Probe, "accessibleAs", "(I)V", &[Arg::Int(0)]));
    told
}

// Before Android 9 a node is given a field's text a second time, as a copy.
pub(super) fn an_older_android_is_told_the_same_of_a_field(_: &Instrumentation) {
    launch_fields();
    on_main(|| {
        with_kept(|harness| {
            let on = |name: &str, key: &str| {
                let view = harness.expect(key);
                drop(java(Class::Probe, name, "(Landroid/view/View;)V", &[Arg::Obj(&view)]));
            };
            for key in ["empty", "hidden", "plain"] {
                on("hint", key);
            }
            for key in ["masked", "plain", "notes"] {
                on("selectAll", key);
            }
            let same = |key: &str| {
                let (before, now) = (told(harness, key, 28), told(harness, key, 27));
                assert_eq!(before, now, "{key}");
                now
            };
            let all: Vec<Vec<String>> = FIELDS.iter().map(|key| same(key)).collect();
            let first: Vec<[&str; 4]> =
                all.iter().map(|told| [0, 1, 4, 5].map(|at| told[at].as_str())).collect();
            let dots = "\u{2022}".repeat(7);
            assert_eq!(
                first,
                [
                    [dots.as_str(), "true", "false", "0"],
                    ["a plain one", "false", "false", "0"],
                    ["One\nTwo", "false", "false", "0"],
                    ["A hint", "false", "true", "0"],
                    ["A hint", "true", "true", "0"],
                    ["30", "false", "false", "0"],
                ],
                "(text, a password, the hint is shown, links)"
            );
            assert!([1, 3, 4].iter().all(|at| all[*at][3] == "A hint"), "the hint: {all:?}");
            let selected: Vec<&str> = all.iter().take(3).map(|told| told[2].as_str()).collect();
            assert_eq!(selected, ["0 to 7", "0 to 11", "0 to 7"]);
            assert!(all.iter().flatten().all(|told| !told.contains("hunter2")), "{all:?}");
            on("link", "plain");
            assert_eq!(same("plain")[5], "1", "the link is told");
            drop(java(Class::Probe, "forgetNodes", "()V", &[]));
        });
    });
}

/// What is required or busy, of each kind that has a text. A button and a
/// label are named by it; a field, and a button that is a choice, are not.
struct States;

impl Component for States {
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
        let of = |state: &str| {
            let busy = state == "busy";
            let info = move |role| AccessibilityInfo::new(role).required(!busy).busy(busy);
            let field = move || info(AccessibilityRole::TextInput);
            let key = |kind: &str| format!("{kind}-{state}");
            [
                Node::text_input(key("read"), "hunter2")
                    .with_accessibility(field().read_only(true))
                    .masked(true),
                Node::text_input(key("disabled"), "hunter2")
                    .with_accessibility(field())
                    .masked(true)
                    .disabled(true),
                Node::text_input(key("plain"), "a plain one").with_accessibility(field()),
                Node::text_input(key("empty"), "")
                    .with_accessibility(field().description("A hint")),
                Node::button(key("button"), "Save")
                    .with_accessibility(info(AccessibilityRole::Button)),
                Node::button(key("choice"), "Paper")
                    .with_accessibility(info(AccessibilityRole::ComboBox)),
                Node::label(key("label"), "Terms")
                    .with_accessibility(info(AccessibilityRole::Label)),
            ]
        };
        Node::column("root", of("required").into_iter().chain(of("busy")))
    }
    fn update(&mut self, _: Event) {}
}

/// What a service is told of each `kind` of [`States`] on Android 10, the
/// required one and the busy one. The buttons draw their text in capitals.
fn told_of_states<const KINDS: usize>(kinds: [&'static str; KINDS]) -> Vec<Vec<String>> {
    on_main(move || {
        let harness = Harness::launch(Application::new(
            States::new(()),
            Window::new("States", Size::new(360, 640)),
        ));
        let states = ["required", "busy"];
        for key in states.iter().flat_map(|state| ["button", "choice"].map(|of| (of, state))) {
            let button = harness.expect(&format!("{}-{}", key.0, key.1));
            drop(java(Class::Probe, "capitals", "(Landroid/view/View;)V", &[Arg::Obj(&button)]));
        }
        let told = states
            .iter()
            .flat_map(|state| kinds.map(|kind| told(&harness, &format!("{kind}-{state}"), 29)))
            .collect();
        drop(java(Class::Probe, "forgetNodes", "()V", &[]));
        told
    })
}

// Before API 30 a state is told in the hint or beside the text.
pub(super) fn an_older_android_is_told_no_masked_text_with_a_state(_: &Instrumentation) {
    let told = told_of_states(["read", "disabled"]);
    let dots = "\u{2022}".repeat(7);
    assert!(told.iter().all(|told| told[0] == dots && told[1] == "true"), "{told:#?}");
    assert!(told.iter().flatten().all(|told| !told.contains("hunter2")), "{told:#?}");
}

pub(super) fn an_older_android_is_told_a_state_beside_the_text(_: &Instrumentation) {
    let told = told_of_states(["plain", "empty", "button", "choice", "label"]);
    let told: Vec<[&str; 3]> =
        told.iter().map(|told| [0, 3, 6].map(|at| told[at].as_str())).collect();
    assert_eq!(
        told,
        [
            ["a plain one", "Required", "null"],
            ["null", "A hint, Required", "null"],
            ["SAVE", "null", "Save, Required"],
            ["PAPER", "null", "Paper, Required"],
            ["Terms", "null", "Terms, Required"],
            ["a plain one", "Busy", "null"],
            ["null", "A hint, Busy", "null"],
            ["SAVE", "null", "Save, Busy"],
            ["PAPER", "null", "Paper, Busy"],
            ["Terms", "null", "Terms, Busy"],
        ],
        "(text, hint, description)"
    );
}

// The nodes are kept here as Android keeps those it uses again.
pub(super) fn an_older_androids_nodes_hold_no_field(instrumentation: &Instrumentation) {
    launch_fields();
    on_main(|| {
        with_kept(|harness| {
            for key in FIELDS {
                told(harness, key, 27);
                let view = harness.expect(key);
                drop(java(Class::Probe, "watch", "(Landroid/view/View;)V", &[Arg::Obj(&view)]));
            }
            harness.click("switch");
            harness.settle();
        });
    });
    instrumentation.wait_idle();
    let leaked = java(Class::Probe, "leaked", "()Ljava/lang/String;", &[]).string();
    let leaked = leaked.expect("the fields still held");
    let holders = if leaked.is_empty() { String::new() } else { super::heap::holders() };
    drop(java(Class::Probe, "forgetNodes", "()V", &[]));
    assert!(leaked.is_empty(), "a node holds a field that is gone:\n{leaked}{holders}");
}

// The link is looked for in the text the node was given first, so a text with
// one is not given a second time.
pub(super) fn a_link_in_a_field_is_pressed_on_an_older_android(instrumentation: &Instrumentation) {
    let as_android = |sdk: i32| {
        on_main(move || drop(java(Class::Probe, "accessibleAs", "(I)V", &[Arg::Int(sdk)])));
    };
    launch_fields();
    as_android(27);
    on_main(|| {
        with_kept(|harness| {
            let view = harness.expect("plain");
            drop(java(Class::Probe, "link", "(Landroid/view/View;)V", &[Arg::Obj(&view)]));
        });
    });
    instrumentation.wait_idle();
    let told = instrumentation.press_link("plain");
    instrumentation.wait_idle();
    let pressed = java(Class::Probe, "pressed", "()I", &[]).int();
    as_android(0);
    assert_eq!((told, pressed), (true, 1), "(a link is told, how often it was pressed)");
}

// A service keeps an element's number; one it still uses after the element
// went acted on the whole chart.
pub(super) fn an_action_on_an_element_that_is_gone_reaches_nothing(_: &Instrumentation) {
    launch_form();
    on_main(|| {
        with_kept(|harness| {
            let node = harness.node("chart").expect("the chart");
            let (activity, tag) = harness.with_registry(|registry| {
                let runtime = &registry.windows[&rustnative_core::WindowId::PRIMARY];
                let renderer = runtime.renderer.as_ref().expect("its views");
                (runtime.activity_id, renderer.registry.get(node).expect("its view").tag)
            });
            let act_on = |element| {
                let event = crate::protocol::EV_ACCESSIBILITY;
                crate::backend::view_event(activity, tag, event, 1, element, None);
                harness.pump();
                harness.text("whole").unwrap_or_default()
            };
            assert_eq!(act_on(9_999), "Chart 0", "an element that is not there");
            assert_eq!(act_on(-1), "Chart 1", "the chart itself");
        });
    });
}

// An element's bounds are sent in pixels, and were sent again only when the
// element changed.
pub(super) fn elements_keep_their_place_when_the_density_changes(
    instrumentation: &Instrumentation,
) {
    launch_form();
    let width = || {
        let tree = the_tree(instrumentation);
        let edges = find(&tree, "Bar A").bounds.clone();
        let edges: Vec<f32> = edges.split(' ').filter_map(|edge| edge.parse().ok()).collect();
        edges[2] - edges[0]
    };
    let before = width();
    // Half, so the bar stays inside its canvas.
    on_main(|| {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                let primary = rustnative_core::WindowId::PRIMARY;
                let runtime = registry.windows.get_mut(&primary).expect("the window");
                runtime.density /= 2.0;
                registry.render(primary).expect("rendered");
            });
        });
    });
    // The service hears of it a moment later.
    let mut after = width();
    for _ in 0..50 {
        if (after - before / 2.0).abs() <= 1.0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
        after = width();
    }
    panic!("{before} wide, then {after}");
}

// L3.7.4: the status line changes with each action on the chart's bars.
pub(super) fn a_busy_live_region_waits_its_turn_and_then_leaves_no_timer(
    instrumentation: &Instrumentation,
) {
    launch_form();
    let waits = || {
        on_main(|| {
            with_kept(|harness| {
                harness.with_registry(|registry| {
                    let runtime = &registry.windows[&rustnative_core::WindowId::PRIMARY];
                    let renderer = runtime.renderer.as_ref().expect("its views");
                    renderer.accessibility.announce.is_some()
                })
            })
        })
    };
    assert!(!waits(), "nothing was announced yet, so nothing waits");
    on_main(|| {
        with_kept(|harness| {
            let chart = harness.node("chart").expect("the chart");
            for bar in ["bar-a", "bar-b"] {
                harness.with_registry(|registry| {
                    let event = Event::AccessibilityAction {
                        target: chart,
                        element: Some(NodeId::from_key(bar)),
                        action: AccessibleAction::Invoke,
                    };
                    registry
                        .dispatch(rustnative_core::WindowId::PRIMARY, event)
                        .expect("dispatched");
                });
                harness.pump();
            }
        });
    });
    assert_eq!(label("status"), "Element bar-b");
    assert!(waits(), "the second change waits out the first's interval");
    instrumentation.wait_for("its announcement", Duration::from_secs(5), move || !waits());
}

/// Shows an alarm, an error and a toast at the first press, and another
/// toast at the second.
struct Notices {
    pressed: u32,
}

impl Component for Notices {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { pressed: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let live = |role, live| AccessibilityInfo::new(role).live(live);
        let mut shown = vec![Node::button("next", "Next")];
        if self.pressed > 0 {
            let text = if self.pressed == 1 { "Saved" } else { "Sent" };
            shown.extend([
                Node::row("toast", [Node::label("message", text)])
                    .with_accessibility(live(AccessibilityRole::Status, LiveRegion::Polite)),
                Node::label("alarm", "Fire")
                    .with_accessibility(live(AccessibilityRole::Alert, LiveRegion::Assertive)),
                Node::label("error", "Too short")
                    .with_accessibility(live(AccessibilityRole::Alert, LiveRegion::Assertive)),
            ]);
        }
        Node::column("root", shown)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
        }
    }
}

// U36b review, L1, L2, L7: what a service hears, not what the rule says.
pub(super) fn regions_that_appear_are_announced_with_what_is_in_them(
    instrumentation: &Instrumentation,
) {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Notices::new(()),
            Window::new("Notices", Size::new(360, 700)),
        )));
    });
    instrumentation.wait_idle();
    instrumentation.hear_announcements();
    for _ in 0..2 {
        on_main(|| {
            with_kept(|harness| {
                harness.click("next");
                harness.pump();
            });
        });
    }
    let texts = ["Fire", "Too short", "Saved", "Sent"];
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while instrumentation.announced().len() < texts.len() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Time for one too many to come.
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(instrumentation.announced(), texts, "each once, the assertive ones first");
}
