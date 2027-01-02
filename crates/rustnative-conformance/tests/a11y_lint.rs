//! Every example is an accessibility test (Task 3.8, L3.7.1, L8.1): each
//! example with a portable root, on every screen its test reaches, and each
//! component of `rustnative-components` in each of its states, is realized
//! headlessly and read as assistive technology reads it.
//!
//! What the lint asks:
//!
//! - what takes keyboard focus or can be operated has a role and a name. A
//!   field's name is a name it was given or its label's: what is typed in
//!   it, which core falls back to, is its value;
//! - an image, a dialog, and a progress bar have a name. A decorative image
//!   says so by having no role;
//! - what reports status is a live region, and a live region is exposed;
//! - every virtual element of a drawn node has a name.
//!
//! [`every_example_is_linted_or_has_no_screen`] holds the list to
//! `examples/`: an example added there is linted here, or named in
//! [`NO_SCREEN`] with the reason. Nothing holds the components' states to
//! the components: they are listed by hand, so a state a component gains is
//! linted only once it is added here.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

// The screens of the examples that are binaries alone.
#[path = "../../../examples/adoption-appkit/src/screens.rs"]
mod adoption_appkit;
#[path = "../../../examples/adoption-foreign/src/screens.rs"]
mod adoption_foreign;
#[path = "../../../examples/adoption-gtk/src/screens.rs"]
mod adoption_gtk;
#[path = "../../../examples/adoption-subtree/src/screens.rs"]
mod adoption_subtree;
#[path = "../../../examples/bench-app/src/screens.rs"]
mod bench_app;
#[path = "../../../examples/soak-app/src/screens.rs"]
mod soak_app;
#[path = "../../../examples/tui-bench/src/screens.rs"]
mod tui_bench;
#[allow(
    clippy::needless_pass_by_value,
    clippy::semicolon_if_nothing_returned,
    reason = "client logic written as an application would, as the example's own crate says"
)]
#[path = "../../../examples/web-bench/src/screens.rs"]
mod web_bench;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_components::behaviour::TreeItem;
use rustnative_components::{
    ActionButton, ActionButtonProps, AdaptiveNavigation, AdaptiveNavigationProps, Avatar,
    AvatarProps, Badge, BadgeProps, ButtonVariant, Card, CardProps, Chart, ChartKind, ChartProps,
    CommandPalette, CommandPaletteProps, DataTable, DataTableProps, Dialog, DialogProps,
    EmptyState, EmptyStateProps, ListView, ListViewProps, ProgressIndicator,
    ProgressIndicatorProps, RadioGroup, RadioGroupProps, SearchField, SearchFieldProps, Section,
    SectionLayout, SectionedView, SectionedViewProps, Series, TabView, TabViewProps, TextField,
    TextFieldProps, Toast, ToastProps, Tone, Toolbar, ToolbarProps, TreeView, TreeViewProps,
    role_theme,
};
use rustnative_conformance::reference::{ReferenceScreen, Variant};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, CommandId, Component, Event, ImageData, KeyCode,
    KeyModifiers, LiveRegion, Node, NodeId, Rect, Relation, Services, Size, Store, Theme,
    VirtualElement, Window, WindowId,
};
use rustnative_headless::{HeadlessApp, HeadlessTree, Query};

/// Whether an optional text says nothing.
fn blank(text: Option<&str>) -> bool {
    text.is_none_or(|text| text.trim().is_empty())
}

/// What assistive technology could not say about `tree`, one line each.
fn faults(tree: &HeadlessTree) -> Vec<String> {
    use AccessibilityRole as Role;
    let mut faults = Vec::new();
    // A hidden node is not there to be announced.
    for node in tree.nodes().filter(|node| !node.hidden) {
        let info = &node.accessibility;
        let role = info.role();
        let mut fault = |what: &str| {
            let key = node.key.as_deref().unwrap_or("?");
            faults.push(format!("{:?} #{key} ({role:?}) {what}", node.kind));
        };
        if info.is_focusable() && role == Role::None {
            fault("takes focus and has no role");
        }
        let label = || {
            let accessible = tree.accessibility();
            let label = *accessible.resolve(node.id, Relation::LabelledBy).first()?;
            accessible.name_of(label)
        };
        let unnamed = match role {
            // Its text is its value.
            Role::TextInput
            | Role::ComboBox
            | Role::SpinButton
            | Role::Slider
            | Role::ProgressBar
            | Role::List => blank(info.name_hint()) && blank(label().as_deref()),
            // Focus in a tab list is announced as the selected tab.
            Role::TabList => node
                .tabs
                .as_ref()
                .is_some_and(|tabs| tabs.labels().iter().any(|label| label.trim().is_empty())),
            _ => blank(node.name.as_deref()),
        };
        let operated = matches!(
            role,
            Role::Button
                | Role::TextInput
                | Role::CheckBox
                | Role::RadioButton
                | Role::Slider
                | Role::ComboBox
                | Role::SpinButton
                | Role::Link
                | Role::Tab
                | Role::MenuItem
        );
        let shown = matches!(role, Role::Image | Role::Dialog | Role::ProgressBar);
        if unnamed && (info.is_focusable() || operated || shown) {
            fault("has no name");
        }
        let live = info.live_region() != LiveRegion::Off;
        if matches!(role, Role::Status | Role::Alert) && !live {
            fault("reports status and is not a live region");
        }
        if live && role == Role::None {
            fault("is a live region nothing exposes");
        }
        for element in info.elements() {
            if blank(element.info().name_hint()) {
                fault("draws an element with no name");
            }
        }
    }
    faults
}

/// Lints `app` as it is now, then with the keyboard on each focusable node
/// in turn: some say more once focused.
fn lint(what: &str, app: &mut HeadlessApp) {
    assert_eq!(faults(app.realized()), Vec::<String>::new(), "{what}");
    for stop in 0..app.realized().tab_order().len() {
        app.tab();
        assert_eq!(faults(app.realized()), Vec::<String>::new(), "{what}, focus stop {stop}");
    }
}

fn launch<C: Component>(
    services: Services,
    theme: Theme,
    size: Size,
    root: impl Fn() -> C + 'static,
) -> HeadlessApp {
    HeadlessApp::launch_with(Window::new("lint", size), services, theme, root)
}

fn click(app: &mut HeadlessApp, key: &str) {
    app.click(&Query::key(key)).expect(key);
    app.settle();
}

/// A tree a function builds, as a root.
struct Page(Node);

impl Component for Page {
    type Props = Node;
    type Message = ();
    fn new(page: Node) -> Self {
        Self(page)
    }
    fn props(&self) -> &Node {
        &self.0
    }
    fn set_props(&mut self, page: Node) {
        self.0 = page;
    }
    fn view(&self) -> Node {
        self.0.clone()
    }
    fn update(&mut self, _: Event) {}
}

fn page(node: Node) -> HeadlessApp {
    let size = Size::new(400, 400);
    launch(Services::default(), Theme::default(), size, move || Page(node.clone()))
}

// The lint itself: each rule finds what it is for.
#[test]
fn the_lint_finds_what_cannot_be_announced() {
    let info = AccessibilityInfo::new;
    let app = page(Node::column(
        "root",
        [
            Node::button("icon", ""),
            Node::text_input("typed", "what was typed"),
            Node::column("pad", [])
                .with_accessibility(info(AccessibilityRole::None).focusable(true)),
            Node::progress("bar", Some(3)),
            Node::label("saved", "Saved").with_accessibility(info(AccessibilityRole::Status)),
            Node::label("fine", "Fine"),
            Node::button("ok", "OK"),
        ],
    ));
    let found = faults(app.realized());
    let of = |key: &str| found.iter().filter(|fault| fault.contains(&format!("#{key} "))).count();
    // The pad has neither a role nor a name.
    let counts = ["icon", "typed", "pad", "bar", "saved", "fine", "ok"].map(of);
    assert_eq!(counts, [1, 1, 2, 1, 1, 0, 0], "{found:#?}");
}

/// The faults of one node with `info`, without the node they name.
fn faults_of(info: &AccessibilityInfo) -> Vec<String> {
    let node = Node::column("it", []).with_accessibility(info.clone());
    let found = faults(page(Node::column("root", [node])).realized());
    let what = |fault: String| fault.split_once(") ").expect("names its node").1.to_owned();
    found.into_iter().map(what).collect()
}

#[test]
fn the_lint_asks_a_name_of_each_role_that_needs_one() {
    use AccessibilityRole as Role;
    for role in [
        // Shown.
        Role::Image,
        Role::Dialog,
        Role::ProgressBar,
        // Operated.
        Role::Button,
        Role::TextInput,
        Role::CheckBox,
        Role::RadioButton,
        Role::Slider,
        Role::ComboBox,
        Role::SpinButton,
        Role::Link,
        Role::Tab,
        Role::MenuItem,
    ] {
        let info = AccessibilityInfo::new(role);
        assert_eq!(faults_of(&info), ["has no name"], "{role:?}");
        assert_eq!(faults_of(&info.clone().name(" ")), ["has no name"], "{role:?}, a blank one");
        assert_eq!(faults_of(&info.name("Named")), [""; 0], "{role:?}, named");
    }
    // A list needs one only where the keyboard stops at it.
    let list = AccessibilityInfo::new(Role::List);
    assert_eq!(faults_of(&list), [""; 0]);
    assert_eq!(faults_of(&list.focusable(true)), ["has no name"]);
    // A decorative image has no role.
    assert_eq!(faults_of(&AccessibilityInfo::new(Role::None)), [""; 0]);
}

#[test]
fn the_lint_finds_a_live_region_nothing_exposes_and_a_status_that_is_none() {
    use AccessibilityRole as Role;
    let live = |role, live| AccessibilityInfo::new(role).name("Saved").live(live);
    for region in [LiveRegion::Polite, LiveRegion::Assertive] {
        let nothing = faults_of(&live(Role::None, region));
        assert_eq!(nothing, ["is a live region nothing exposes"], "{region:?}");
        for role in [Role::Status, Role::Alert, Role::Group] {
            assert_eq!(faults_of(&live(role, region)), [""; 0], "{role:?}, {region:?}");
        }
    }
    for role in [Role::Status, Role::Alert] {
        let off = faults_of(&live(role, LiveRegion::Off));
        assert_eq!(off, ["reports status and is not a live region"], "{role:?}");
    }
}

#[test]
fn the_lint_finds_a_drawn_element_with_no_name() {
    use AccessibilityRole as Role;
    let bar = |key, info| VirtualElement::new(key, info, Rect::new(0, 0, 10, 10));
    let chart = AccessibilityInfo::new(Role::Canvas)
        .name("Sales by quarter")
        .element(bar("q1", AccessibilityInfo::new(Role::Image).name("Q1: 40")));
    assert_eq!(faults_of(&chart), [""; 0]);
    let chart = chart.element(bar("q2", AccessibilityInfo::new(Role::Image)));
    assert_eq!(faults_of(&chart), ["draws an element with no name"]);
}

#[test]
fn the_reference_screen_can_be_announced() {
    for pseudo in [false, true] {
        for right_to_left in [false, true] {
            let variant = Variant { pseudo, right_to_left };
            let size = Size::new(480, 600);
            let mut app = launch(Services::default(), Theme::default(), size, move || {
                ReferenceScreen::new(variant)
            });
            lint(&format!("reference-app {variant:?}"), &mut app);
        }
    }
}

#[test]
fn every_page_of_the_gallery_can_be_announced() {
    let size = Size::new(900, 1400);
    let mut app = launch(Services::default(), gallery::theme(), size, || gallery::Gallery::new(()));
    lint("gallery, overview", &mut app);
    click(&mut app, "destination-1");
    lint("gallery, data", &mut app);
    click(&mut app, "destination-2");
    lint("gallery, settings", &mut app);
    click(&mut app, "button");
    assert!(app.find(&Query::text("Saved Ada")).is_ok(), "the toast is up");
    lint("gallery, with a toast", &mut app);
}

#[test]
fn both_screens_of_the_filter_demo_can_be_announced() {
    let size = Size::new(520, 640);
    let root = || filter_demo::App::new(());
    let mut app = launch(Services::default(), Theme::default(), size, root);
    lint("filter-demo", &mut app);
    click(&mut app, "open-details");
    lint("filter-demo, details", &mut app);
}

#[test]
fn every_state_of_the_task_board_can_be_announced() {
    let server = data_demo::DemoServer::new(12, Duration::ZERO);
    let services = Services::default().with_http(Arc::new(server.clone()));
    let mut app = launch(services, Theme::default(), Size::new(560, 520), move || {
        data_demo::Board::new(server.clone())
    });
    lint("data-demo, its weather failed", &mut app);
    app.advance(Duration::from_secs(10));
    lint("data-demo", &mut app);
    click(&mut app, "network");
    click(&mut app, "add");
    lint("data-demo, offline with a queued task", &mut app);
}

#[test]
fn the_inbox_can_be_announced_in_every_language() {
    let services = Services::default().with_catalogues(i18n_demo::messages::catalogues());
    let size = Size::new(520, 360);
    let mut app = launch(services, Theme::default(), size, || i18n_demo::Demo::new(()));
    for (tag, _) in i18n_demo::LOCALES {
        click(&mut app, &format!("locale-{tag}"));
        lint(&format!("i18n-demo, {tag}"), &mut app);
    }
}

#[test]
fn the_notes_can_be_announced() {
    use notes_shared::{Note, notes_view};
    lint("notes-shared, none", &mut page(notes_view("Ada", &[], "")));
    let note = |id: i64, indexed| Note { id, title: format!("Note {id}"), indexed };
    lint("notes-shared", &mut page(notes_view("Ada", &[note(1, true), note(2, false)], "draft")));
}

#[test]
fn the_shared_editor_can_be_announced() {
    use collab_notes::{Doc, Editor, EditorProps, merge_policy};
    use rustnative_sync::{Access, InMemory, SyncServer};
    let server = SyncServer::new().collection::<Doc>(merge_policy(), 1, Access::Everyone);
    let transport = Arc::new(InMemory::new(Arc::new(Mutex::new(server)), "ada"));
    let props = EditorProps { replica: 1, doc: "shopping".into(), transport };
    let mut app = launch(Services::default(), Theme::default(), Size::new(420, 320), move || {
        Editor::new(props.clone())
    });
    lint("collab-notes", &mut app);
    app.type_text(&Query::key("text"), "milk").unwrap();
    lint("collab-notes, unsent", &mut app);
    click(&mut app, "sync");
    lint("collab-notes, synced", &mut app);
}

/// Lints root component `C` as it first shows.
fn root<C: Component>(what: &str, props: C::Props) {
    let size = Size::new(520, 640);
    let mut app =
        launch(Services::default(), Theme::default(), size, move || C::new(props.clone()));
    lint(what, &mut app);
}

#[test]
fn every_window_of_hello_label_can_be_announced() {
    let size = Size::new(640, 360);
    let mut app = launch(Services::default(), Theme::default(), size, hello_label::app);
    lint("hello-label", &mut app);
    for item in ["new-settings-window", "input-lab", "long-list", "preferences"] {
        let item = NodeId::from_key(&format!("file.{item}"));
        app.application_mut().dispatch(Event::MenuAction { window: WindowId::PRIMARY, item });
        app.settle();
    }
    let windows = app.application().window_ids();
    assert_eq!(windows.len(), 5, "every window is open");
    for window in windows {
        app.focus_window(window);
        lint(&format!("hello-label, {window:?}"), &mut app);
    }
    root::<hello_label::AuxiliaryWindow>("hello-label, auxiliary", ());
}

#[test]
fn the_small_examples_can_be_announced() {
    root::<adoption_android::Counter>("adoption-android", ());
    root::<adoption_appkit::Planner>("adoption-appkit", ());
    root::<adoption_foreign::Planner>("adoption-foreign", ());
    root::<adoption_gtk::Planner>("adoption-gtk", ());
    root::<counter::CounterModel>("adoption-library", 0);
    root::<adoption_subtree::Counter>("adoption-subtree", ());
    root::<live_counter::Counter>("live-counter", None);
    root::<product_services::Product>("product-services", ());
    root::<span::Thermostat>("span", ());
    root::<tui_demo::Todo>("tui-demo", ());
    // Without a server it stays at signing in; the notes it shows once
    // signed in are `notes-shared`'s view.
    root::<server_client::NotesClient>(
        "server-client",
        server_client::Connection {
            base: "https://notes.example.com".into(),
            name: "ada".into(),
            password: String::new(),
        },
    );
}

#[test]
fn the_measured_screens_can_be_announced() {
    root::<bench_app::Screen>("bench-app, form", ());
    root::<bench_app::Animated>("bench-app, animation", ());
    root::<bench_app::List>("bench-app, list", ());
    root::<soak_app::Churn>("soak-app", ());
    root::<tui_bench::Screen>("tui-bench", ());
    root::<web_bench::Route>("web-bench, home", true);
    root::<web_bench::Route>("web-bench, report", false);
}

#[test]
fn the_web_examples_can_be_announced() {
    use web_notes::{NotesPage, NotesProps, SignInPage};
    root::<SignInPage>("web-notes, signing in", false);
    root::<SignInPage>("web-notes, refused", true);
    let note = |id, indexed| web_notes::Note { id, title: format!("Note {id}"), indexed };
    let notes = vec![note(1, true), note(2, false)];
    root::<NotesPage>("web-notes", NotesProps { name: "Ada".into(), notes });
    lint("web-subtree, counter", &mut page(web_subtree::counter::Counter::default().view()));
    root::<web_subtree::notes::Notes>(
        "web-subtree, notes",
        web_subtree::notes::NotesProps::default(),
    );
    root::<web_subtree::editor::Editor>("web-subtree, editor", ());
}

/// The examples with nothing to lint, and why.
const NO_SCREEN: [(&str, &str); 8] = [
    ("android-device-tests", "each of its tests realizes a tree of its own"),
    ("device-desired", "a device and its cloud, over MQTT"),
    ("edge-actors", "actors, with no view"),
    ("gdi-font-diagnostic", "Win32 alone, without the framework"),
    ("kits", "server routes"),
    ("package-battery", "a service, with no view"),
    ("server-demo", "it serves `notes-shared`'s view"),
    ("workflow-crash", "a workflow, with no view"),
];

/// An example added to the repository is added here.
#[test]
fn every_example_is_linted_or_has_no_screen() {
    let examples = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
    let mut names: Vec<String> = std::fs::read_dir(examples)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert!(names.len() >= 32, "{names:?}");
    for (name, why) in NO_SCREEN {
        assert!(names.iter().any(|example| example == name), "no example {name} ({why})");
    }
    let lint = include_str!("a11y_lint.rs");
    names.retain(|name| {
        // The label it is linted under: its name, then the state.
        let linted = ["\"", ",", " {"].iter().any(|end| lint.contains(&format!("\"{name}{end}")));
        !linted && NO_SCREEN.iter().all(|(example, _)| example != name)
    });
    assert_eq!(names, Vec::<String>::new(), "neither linted nor said to have no screen");
}

const DO: CommandId = CommandId::new("lint.do");
const UNDO: CommandId = CommandId::new("lint.undo");

/// The roles `docs/components.md` promises of each component of the library.
const ROLES: [(&str, &[AccessibilityRole]); 20] = {
    use AccessibilityRole as R;
    [
        ("ActionButton", &[R::Button]),
        ("TextField", &[R::TextInput, R::Alert]),
        ("SearchField", &[R::TextInput]),
        ("RadioGroup", &[R::Group, R::RadioButton]),
        ("Card", &[R::Group, R::Heading { level: 3 }]),
        ("Badge", &[R::Label]),
        ("Avatar", &[R::Image]),
        ("EmptyState", &[R::Heading { level: 2 }]),
        ("ProgressIndicator", &[R::ProgressBar]),
        ("Toolbar", &[R::Toolbar, R::Button]),
        ("Dialog", &[R::Dialog]),
        ("Toast", &[R::Status]),
        ("TabView", &[R::TabList, R::TabPanel]),
        ("ListView", &[R::List, R::ListItem]),
        ("SectionedView", &[R::List, R::Heading { level: 3 }]),
        ("DataTable", &[R::Table, R::Cell]),
        ("TreeView", &[R::Tree, R::TreeItem]),
        ("CommandPalette", &[R::Dialog, R::List]),
        ("AdaptiveNavigation", &[R::TabList, R::Tab]),
        ("Chart", &[R::Table]),
    ]
};

#[test]
fn the_guides_table_of_components_is_the_one_whose_roles_are_asserted() {
    let guide = include_str!("../../../docs/components.md");
    let (_, table) = guide.split_once("| Component | Realized as |").unwrap();
    let (table, _) = table.split_once("\n\n").unwrap();
    let named = table.lines().filter_map(|row| row.strip_prefix("| `")?.split('`').next());
    assert!(named.eq(ROLES.map(|(name, _)| name)), "{table}");
}

/// Lints component `C` in each of `states`, as a root of its own, and looks
/// for the roles it is promised to have.
fn states<C: Component>(name: &str, states: impl IntoIterator<Item = (&'static str, C::Props)>) {
    let mut found = Vec::new();
    for (state, props) in states {
        // Three widths: compact, medium, and expanded.
        for width in [400, 700, 1000] {
            let props = props.clone();
            let size = Size::new(width, 600);
            let root = move || C::new(props.clone());
            let mut app = launch(Services::default(), role_theme(), size, root);
            lint(&format!("{name}, {state}, {width} wide"), &mut app);
            found.extend(app.realized().nodes().map(|node| node.accessibility.role()));
        }
    }
    let (_, promised) = ROLES.iter().find(|(component, _)| name.ends_with(component)).unwrap();
    for role in *promised {
        assert!(found.contains(role), "{name} has no {role:?}");
    }
}

fn texts<const N: usize>(texts: [&str; N]) -> Vec<String> {
    texts.map(str::to_owned).to_vec()
}

// No command is declared here, so a button bound to one is disabled: the
// state is a button's, not a component's prop.
#[test]
fn every_button_and_field_can_be_announced_in_every_state() {
    let button = |variant, command| ActionButtonProps { text: "Delete".into(), variant, command };
    states::<ActionButton>(
        "ActionButton",
        [
            ("plain", button(ButtonVariant::Secondary, None)),
            ("primary", button(ButtonVariant::Primary, None)),
            ("disabled", button(ButtonVariant::Destructive, Some(DO))),
        ],
    );
    let field = |value: &str, error: Option<&str>| TextFieldProps {
        label: "Email".into(),
        value: Store::new("email", value.to_owned()),
        error: error.map(str::to_owned),
        masked: false,
    };
    states::<TextField>(
        "TextField",
        [
            ("empty", field("", None)),
            ("filled", field("ada@example.com", None)),
            ("error", field("ada", Some("Not an address"))),
            ("masked", TextFieldProps { masked: true, ..field("hunter2", None) }),
        ],
    );
    let search = |query: &str| SearchFieldProps {
        query: Store::new("query", query.to_owned()),
        label: "Search".into(),
    };
    states::<SearchField>("SearchField", [("empty", search("")), ("filled", search("tea"))]);
    let radios = |options| RadioGroupProps {
        label: "Size".into(),
        options,
        selected: Store::new("size", 0),
    };
    states::<RadioGroup>(
        "RadioGroup",
        [("empty", radios(vec![])), ("chosen", radios(texts(["Small", "Large"])))],
    );
}

#[test]
fn every_container_and_status_can_be_announced_in_every_state() {
    let card = |body| CardProps { title: "Status".into(), body };
    states::<Card>(
        "Card",
        [("empty", card(vec![])), ("filled", card(vec![Node::label("body", "All good")]))],
    );
    let badge = |tone| BadgeProps { text: "New".into(), tone };
    states::<Badge>(
        "Badge",
        [
            ("neutral", badge(Tone::Neutral)),
            ("accent", badge(Tone::Accent)),
            ("danger", badge(Tone::Danger)),
        ],
    );
    let picture = ImageData::rgba(1, 1, vec![0, 0, 0, 255], false).unwrap();
    let avatar = |image| AvatarProps { name: "Ada Lovelace".into(), image };
    states::<Avatar>("Avatar", [("initials", avatar(None)), ("picture", avatar(Some(picture)))]);
    let empty = |action| EmptyStateProps {
        title: "No notes".into(),
        message: "Write the first one.".into(),
        action,
    };
    states::<EmptyState>(
        "EmptyState",
        [("plain", empty(None)), ("with an action", empty(Some((DO, "New note".into()))))],
    );
    let progress = |percent| ProgressIndicatorProps { label: "Uploading".into(), percent };
    states::<ProgressIndicator>(
        "ProgressIndicator",
        [("loading", progress(None)), ("part way", progress(Some(40)))],
    );
    let tools = |items| ToolbarProps { items };
    states::<Toolbar>(
        "Toolbar",
        [
            ("empty", tools(vec![])),
            ("filled", tools(vec![(DO, "Do".into()), (UNDO, "Undo".into())])),
        ],
    );
    let dialog = |destructive| DialogProps {
        title: "Delete file?".into(),
        message: "This cannot be undone.".into(),
        destructive,
        ..DialogProps::default()
    };
    states::<Dialog>("Dialog", [("plain", dialog(false)), ("destructive", dialog(true))]);
    let toast = |message: Option<&str>| ToastProps {
        message: Store::new("toast", message.map(str::to_owned)),
        duration: Duration::from_secs(4),
    };
    states::<Toast>("Toast", [("hidden", toast(None)), ("shown", toast(Some("Saved")))]);
}

#[test]
fn every_collection_can_be_announced_in_every_state() {
    let tabs = |labels, pages| TabViewProps { labels, pages, selected: Store::new("tab", 0) };
    let pages = ["Mail", "Files"].map(|text| Node::label(text, text)).to_vec();
    states::<TabView>(
        "TabView",
        [("empty", tabs(vec![], vec![])), ("filled", tabs(texts(["Mail", "Files"]), pages))],
    );
    let list = |items, selected| ListViewProps {
        label: "Fruit".into(),
        items,
        sections: vec![(0, "A–B".into())],
        selected: Store::new("fruit", selected),
        height: None,
    };
    states::<ListView>(
        "ListView",
        [("empty", list(vec![], None)), ("selected", list(texts(["Apple", "Banana"]), Some(1)))],
    );
    let section =
        |title: &str, layout| Section { title: title.into(), layout, items: texts(["One", "Two"]) };
    states::<SectionedView>(
        "SectionedView",
        [
            (
                "empty",
                SectionedViewProps { label: "Library".into(), ..SectionedViewProps::default() },
            ),
            (
                "filled",
                SectionedViewProps {
                    sections: vec![
                        section("Recent", SectionLayout::List),
                        section("Photos", SectionLayout::Grid(2)),
                        section("Albums", SectionLayout::Carousel),
                    ],
                    label: "Library".into(),
                    ..SectionedViewProps::default()
                },
            ),
        ],
    );
    let table = |rows, sort| DataTableProps {
        label: "People".into(),
        columns: texts(["Name", "Age"]),
        rows,
        sort: Store::new("sort", sort),
        height: None,
    };
    states::<DataTable>(
        "DataTable",
        [
            ("empty", table(vec![], None)),
            ("sorted", table(vec![texts(["Ada", "36"]), texts(["Alan", "41"])], Some((0, true)))),
        ],
    );
    let item = |id: &str, parent: Option<&str>| TreeItem {
        id: id.into(),
        parent: parent.map(Into::into),
        label: id.into(),
    };
    states::<TreeView>(
        "TreeView",
        [
            ("empty", TreeViewProps { label: "Files".into(), ..TreeViewProps::default() }),
            (
                "filled",
                TreeViewProps {
                    label: "Files".into(),
                    items: vec![item("src", None), item("lib.rs", Some("src"))],
                    ..TreeViewProps::default()
                },
            ),
        ],
    );
    let palette = |query: &str| CommandPaletteProps {
        commands: vec![(DO, "Do".into()), (UNDO, "Undo".into())],
        query: Store::new("palette", query.to_owned()),
        dismiss: None,
    };
    states::<CommandPalette>(
        "CommandPalette",
        [("every command", palette("")), ("no match", palette("zzz"))],
    );
    let navigation = |destinations| AdaptiveNavigationProps {
        destinations,
        selected: Store::new("page", 0),
        content: vec![Node::label("body", "Home")],
    };
    states::<AdaptiveNavigation>(
        "AdaptiveNavigation",
        [("empty", navigation(vec![])), ("filled", navigation(texts(["Overview", "Settings"])))],
    );
}

#[test]
fn every_kind_of_chart_can_be_announced_in_every_state() {
    let chart = |kind, series| ChartProps {
        kind,
        title: "Revenue".into(),
        categories: texts(["Jan", "Feb"]),
        series,
        width: 300,
        height: 200,
    };
    for kind in
        [ChartKind::Line, ChartKind::Area, ChartKind::Bar, ChartKind::Scatter, ChartKind::Pie]
    {
        let series = vec![Series::new("2025", [1.0, 2.0]), Series::new("2026", [f64::NAN])];
        states::<Chart>(
            &format!("{kind:?} Chart"),
            [
                ("empty", chart(kind, vec![])),
                ("filled, with a value missing", chart(kind, series.clone())),
            ],
        );
        // A point is read out once the arrows are on it.
        let props = chart(kind, series);
        let size = Size::new(400, 400);
        let mut app =
            launch(Services::default(), role_theme(), size, move || Chart::new(props.clone()));
        app.tab();
        app.press(KeyCode::ArrowRight, KeyModifiers::default());
        assert_eq!(faults(app.realized()), Vec::<String>::new(), "{kind:?} Chart, on a point");
    }
}

/// A component added to the library is added here.
#[test]
fn every_component_of_the_library_is_linted() {
    let library = [
        include_str!("../../rustnative-components/src/widgets.rs"),
        include_str!("../../rustnative-components/src/chart.rs"),
    ];
    let lint = include_str!("a11y_lint.rs");
    let components: Vec<&str> = library
        .iter()
        .flat_map(|source| source.lines())
        .filter_map(|line| line.strip_prefix("pub struct ")?.split_once("Props")?.0.into())
        .collect();
    assert!(components.len() >= 19, "{components:?}");
    for component in components {
        assert!(lint.contains(&format!("states::<{component}>(")), "{component} is linted");
    }
}
