//! The component library on the headless backend (`PLAN.md` Milestone 48):
//! both syntaxes, bindings, commands, keyboard behaviour, accessibility, and
//! charts.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::time::Duration;

use rustnative_components::behaviour::TreeItem;
use rustnative_components::{
    ActionButton, ActionButtonProps, AdaptiveNavigation, AdaptiveNavigationProps, Badge,
    BadgeProps, ButtonVariant, Chart, ChartKind, ChartProps, CommandPalette, CommandPaletteProps,
    DataTable, DataTableProps, Dialog, DialogProps, IDIOMS, Idioms, ListView, ListViewProps,
    ProgressIndicator, ProgressIndicatorProps, RadioGroup, RadioGroupProps, STRINGS, SearchField,
    SearchFieldProps, Section, SectionLayout, SectionedView, SectionedViewProps, Series, Strings,
    TextField, TextFieldProps, Toast, ToastProps, Tone, TreeView, TreeViewProps, sorted_order,
    with_roles,
};
use rustnative_core::i18n::{Date, DateStyle, InvariantLocale, LocaleService, Time};
use rustnative_core::{
    AccessibilityRole, AccessibilityTree, Command, CommandId, Component, ComponentContext,
    ComponentTree, Event, InputRequest, KeyCode, KeyModifiers, LiveAnnouncements, Locale, Node,
    NodeId, Rect, Services, Shortcut, Size, Store, VirtualRange, Window, rsx,
};
use rustnative_headless::{HeadlessApp, Query};

const SAVE: CommandId = CommandId::new("gallery.save");
const OK: CommandId = CommandId::new("gallery.ok");
const CANCEL: CommandId = CommandId::new("gallery.cancel");

thread_local! {
    static INVOKED: RefCell<Vec<CommandId>> = const { RefCell::new(Vec::new()) };
    static STORES: RefCell<Option<Stores>> = const { RefCell::new(None) };
    static TEXT: RefCell<Option<Strings>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct Stores {
    name: Store<String>,
    size: Store<usize>,
    fruit: Store<Option<usize>>,
    sort: Store<Option<(usize, bool)>>,
    toast: Store<Option<String>>,
    palette: Store<String>,
    file: Store<Option<String>>,
    opened: Store<Option<String>>,
}

fn stores() -> Stores {
    STORES.with(|slot| slot.borrow().clone().unwrap())
}

struct Gallery {
    stores: Stores,
    /// Whether the two dialogs are shown, which have Enter and Escape then.
    asks: bool,
}

impl Component for Gallery {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { stores: stores(), asks: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("gallery", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id, .. } = event {
            INVOKED.with(|invoked| invoked.borrow_mut().push(id));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for (id, name) in [(SAVE, "Save"), (OK, "OK"), (CANCEL, "Cancel")] {
            context.command(Command::new(id, name));
        }
        if let Some(strings) = TEXT.with(|text| text.borrow().clone()) {
            context.provide_env(&rustnative_components::STRINGS, strings);
        }
        let s = self.stores.clone();
        let name = s.name.clone();
        // The markup spelling, composing through the context.
        let field = rsx! { in context, <TextField key="name" label="Name" value={name} /> };
        let save = context.child_with_props::<ActionButton, _>(
            "save",
            ActionButtonProps {
                text: "Save".into(),
                variant: ButtonVariant::Primary,
                command: Some(SAVE),
            },
            ActionButton::new,
        );
        let sizes = context.child_with_props::<RadioGroup, _>(
            "sizes",
            RadioGroupProps {
                label: "Size".into(),
                options: vec!["Small".into(), "Large".into()],
                selected: s.size,
            },
            RadioGroup::new,
        );
        let list = context.child_with_props::<ListView, _>(
            "fruit",
            ListViewProps {
                label: "Fruit".into(),
                items: vec!["Apple".into(), "Banana".into(), "Cherry".into()],
                sections: vec![(0, "A–B".into()), (2, "C".into())],
                selected: s.fruit,
                height: None,
            },
            ListView::new,
        );
        let table = context.child_with_props::<DataTable, _>(
            "table",
            DataTableProps {
                label: "People".into(),
                columns: vec!["Name".into(), "Age".into()],
                rows: vec![
                    vec!["Ada".into(), "36".into()],
                    vec!["Grace".into(), "85".into()],
                    vec!["Alan".into(), "41".into()],
                ],
                sort: s.sort,
                height: None,
            },
            DataTable::new,
        );
        let tree = context.child_with_props::<TreeView, _>(
            "tree",
            TreeViewProps {
                label: "Files".into(),
                items: vec![
                    TreeItem { id: "src".into(), parent: None, label: "src".into() },
                    TreeItem {
                        id: "main".into(),
                        parent: Some("src".into()),
                        label: "main.rs".into(),
                    },
                ],
                selected: s.file,
                activated: s.opened,
            },
            TreeView::new,
        );
        let dialog = context.child_with_props::<Dialog, _>(
            "dialog",
            DialogProps {
                title: "Delete file?".into(),
                message: "This cannot be undone.".into(),
                confirm: (OK, "Delete".into()),
                cancel: (CANCEL, "Cancel".into()),
                destructive: true,
            },
            Dialog::new,
        );
        let toast = context.child_with_props::<Toast, _>(
            "toast",
            ToastProps { message: s.toast, duration: Duration::from_secs(4) },
            Toast::new,
        );
        let palette = context.child_with_props::<CommandPalette, _>(
            "palette",
            CommandPaletteProps {
                commands: vec![(SAVE, "Save document".into()), (OK, "Open settings".into())],
                query: s.palette,
                dismiss: None,
            },
            CommandPalette::new,
        );
        let chart = context.child_with_props::<Chart, _>(
            "chart",
            ChartProps {
                kind: ChartKind::Bar,
                title: "Revenue".into(),
                categories: vec!["Jan".into(), "Feb".into(), "Mar".into()],
                series: vec![
                    Series::new("2025", [10.0, 20.0, 42.0]),
                    Series::new("2026", [12.0, 25.0, 40.0]),
                ],
                width: 300,
                height: 200,
            },
            Chart::new,
        );
        // The palette is a dialog too, and the last one shown is on top.
        let dialogs = [palette, dialog].into_iter().filter(|_| self.asks);
        let before = [field, save, sizes, list, table, tree];
        let gallery = before.into_iter().chain(dialogs).chain([toast, chart]);
        // The root is as high as the window; a column in it, as its content.
        Node::column("page", [Node::column("gallery", gallery)])
    }
}

fn launch() -> HeadlessApp {
    gallery(true)
}

fn gallery(asks: bool) -> HeadlessApp {
    STORES.with(|slot| {
        *slot.borrow_mut() = Some(Stores {
            name: Store::new("name", "Ada".to_owned()),
            size: Store::new("size", 0),
            fruit: Store::new("fruit", None),
            sort: Store::new("sort", None),
            toast: Store::new("toast", None),
            palette: Store::new("palette", String::new()),
            file: Store::new("file", None),
            opened: Store::new("opened", None),
        });
    });
    INVOKED.with(|invoked| invoked.borrow_mut().clear());
    HeadlessApp::launch_with(
        Window::new("Gallery", Size::new(900, 2400)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        move || Gallery { asks, ..Gallery::new(()) },
    )
}

fn text(app: &HeadlessApp, key: &str) -> String {
    app.find(&Query::key(key)).map(|node| node.text.clone().unwrap_or_default()).unwrap_or_default()
}

#[test]
fn a_bound_field_writes_its_store_and_follows_it() {
    let mut app = launch();
    assert_eq!(text(&app, "input"), "Ada");
    app.set_text(&Query::key("input"), "Grace").unwrap();
    assert_eq!(stores().name.get(), "Grace");
    stores().name.set("Alan".into());
    app.settle();
    assert_eq!(text(&app, "input"), "Alan");
}

#[test]
fn buttons_invoke_commands_the_parent_declared() {
    let mut app = launch();
    app.click(&Query::key("button")).unwrap();
    assert_eq!(INVOKED.with(|invoked| invoked.borrow().clone()), vec![SAVE]);
}

#[test]
fn a_radio_group_list_table_and_tree_behave() {
    let mut app = launch();
    app.toggle(&Query::key("option-1")).unwrap();
    assert_eq!(stores().size.get(), 1);

    app.click(&Query::key("item-2")).unwrap();
    assert_eq!(stores().fruit.get(), Some(2));
    assert!(app.find(&Query::key("section-1")).is_ok(), "section headers are rows");

    app.click(&Query::key("header-1")).unwrap();
    assert_eq!(stores().sort.get(), Some((1, true)));
    app.click(&Query::key("header-1")).unwrap();
    assert_eq!(stores().sort.get(), Some((1, false)));
    assert_eq!(text(&app, "header-1"), "Age ▼");

    assert!(app.find(&Query::key("node-main")).is_err(), "collapsed");
    app.click(&Query::key("node-src")).unwrap();
    assert!(app.find(&Query::key("node-main")).is_ok(), "expanded");
}

#[test]
fn a_list_in_a_page_that_sizes_to_its_content_is_as_high_as_its_rows() {
    // OWED U46: in such a page each list was 0 high, and a table's cells were
    // 0 high inside their rows' padding.
    let app = launch();
    let rect = |key: &str| app.find(&Query::key(key)).expect(key).window_rect;
    assert_eq!(rect("list").height, 5 * 28, "three items and two section headers");
    assert_eq!(rect("rows").height, 3 * 26);
    let (header, row, cell) = (rect("header-1"), rect("row-0"), rect("cell-0-1"));
    assert!(cell.height > 0, "{cell:?}");
    assert!(cell.y >= row.y && cell.y + cell.height <= row.y + row.height, "{cell:?} in {row:?}");
    assert_eq!((cell.x, cell.width), (header.x, header.width), "under its header");
}

#[test]
fn a_given_height_replaces_a_lists_own() {
    let app = HeadlessApp::launch_with(
        Window::new("Table", Size::new(600, 900)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        || {
            DataTable::new(DataTableProps {
                columns: vec!["Name".into()],
                rows: vec![vec!["Ada".into()], vec!["Grace".into()], vec!["Alan".into()]],
                height: Some(50),
                ..DataTableProps::default()
            })
        },
    );
    let height = app.find(&Query::key("rows")).unwrap().window_rect.height;
    assert_eq!(height, 50, "less than the three rows' 78, and less than the window has");
}

// A3 (U46): the list was ten rows high whatever its parent, and the rows
// past the parent's end could be scrolled to by nobody.
#[test]
fn a_table_in_a_window_lower_than_ten_rows_scrolls_to_its_last_row() {
    let window = Size::new(300, 150);
    let mut app = HeadlessApp::launch_with(
        Window::new("Table", window),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        || {
            DataTable::new(DataTableProps {
                columns: vec!["Name".into()],
                rows: (0..100).map(|row| vec![format!("Person {row}")]).collect(),
                ..DataTableProps::default()
            })
        },
    );
    let list = app.find(&Query::key("rows")).unwrap().window_rect;
    assert!(list.height > 0 && list.y + list.height <= 150, "{list:?}");
    app.scroll(&Query::key("rows"), 10_000).unwrap();
    let person = app.find(&Query::key("row-99")).unwrap();
    assert!(person.visible_rect.height > 0, "{person:?}");
    assert_eq!(person.window_rect.y + person.window_rect.height, list.y + list.height, "its end");
}

#[test]
fn a_dialog_follows_the_hosts_button_order() {
    let app = launch();
    let confirm = app.find(&Query::key("confirm")).unwrap().window_rect.x;
    let cancel = app.find(&Query::key("cancel")).unwrap().window_rect.x;
    assert!(confirm < cancel, "Windows: the confirming button first");
    let dialog = app.find_all(&Query::role(AccessibilityRole::Dialog));
    assert!(dialog.iter().any(|node| node.name.as_deref() == Some("Delete file?")));
}

/// Each host's idioms, as its backend gives them to the application.
#[test]
fn a_dialog_has_the_order_its_backend_gives_it() {
    for (idioms, confirm_first) in [
        (Idioms::windows(), true),
        (Idioms::macos(), false),
        (Idioms::gnome(), false),
        (Idioms::android(), false),
    ] {
        let mut app = launch();
        app.application_mut().set_environment(&IDIOMS, idioms);
        app.settle();
        let x = |key: &str| app.find(&Query::key(key)).unwrap().window_rect.x;
        assert_eq!(x("confirm") < x("cancel"), confirm_first, "{idioms:?}");
    }
}

/// What the parent heard since the last look.
fn invoked() -> Vec<CommandId> {
    INVOKED.with(|invoked| std::mem::take(&mut *invoked.borrow_mut()))
}

/// Presses Tab until the node `key` has the focus.
fn tab_to(app: &mut HeadlessApp, key: &str) {
    for _ in 0..100 {
        let focused = app.realized().focused().and_then(NodeId::local_key);
        if focused.as_deref() == Some(key) {
            return;
        }
        app.tab();
    }
    panic!("Tab does not reach `{key}`");
}

// The dialog declared the cancel command for the sake of its shortcut, so the
// invocation came to the dialog, which has no use for it, and not to the parent.
#[test]
fn a_dialogs_buttons_and_escape_reach_the_parent() {
    let mut app = launch();
    app.click(&Query::key("confirm")).unwrap();
    assert_eq!(invoked(), [OK], "the confirming button");
    app.click(&Query::key("cancel")).unwrap();
    assert_eq!(invoked(), [CANCEL], "the cancelling button");
    for inside in ["confirm", "cancel"] {
        tab_to(&mut app, inside);
        app.press(KeyCode::Escape, KeyModifiers::default());
        assert_eq!(invoked(), [CANCEL], "Escape on `{inside}`");
    }
}

/// Asks for a name when its button is pressed, and counts the presses.
struct Renames {
    /// Whether the dialog it opens destroys, and whether its OK is enabled.
    how: (bool, bool),
    open: bool,
    presses: u32,
}

impl Component for Renames {
    type Props = (bool, bool);
    type Message = ();
    fn new(how: (bool, bool)) -> Self {
        Self { how, open: false, presses: 0 }
    }
    fn props(&self) -> &(bool, bool) {
        &self.how
    }
    fn set_props(&mut self, how: (bool, bool)) {
        self.how = how;
    }
    fn view(&self) -> Node {
        Node::column("renames", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => {
                self.presses += 1;
                self.open = true;
            }
            Event::Command { id } => {
                INVOKED.with(|invoked| invoked.borrow_mut().push(id));
                self.open = false;
            }
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (destructive, enabled) = self.how;
        context.command(Command::new(OK, "OK").enabled(enabled));
        context.command(Command::new(CANCEL, "Cancel"));
        let dialog = self.open.then(|| {
            let props = DialogProps {
                title: "Rename?".into(),
                confirm: (OK, "Rename".into()),
                cancel: (CANCEL, "Cancel".into()),
                destructive,
                ..DialogProps::default()
            };
            context.child_with_props::<Dialog, _>("dialog", props, Dialog::new)
        });
        let page =
            [Node::button("ask", "Rename…"), Node::label("presses", self.presses.to_string())];
        Node::column("renames", page.into_iter().chain(dialog).collect::<Vec<_>>())
    }
}

/// A page with its dialog opened by Enter on the button, which has the focus.
fn asked(how: (bool, bool)) -> HeadlessApp {
    INVOKED.with(|invoked| invoked.borrow_mut().clear());
    let mut app = HeadlessApp::launch_with(
        Window::new("Rename", Size::new(400, 300)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        move || Renames::new(how),
    );
    app.tab();
    app.press(KeyCode::Enter, KeyModifiers::default());
    assert!(app.find(&Query::key("confirm")).is_ok(), "open");
    app
}

// Finding 9: the confirming button said it was the default one, and Enter did
// nothing.
#[test]
fn enter_confirms_a_dialog_once_it_is_pressed_again() {
    let none = KeyModifiers::default();
    let mut app = asked((false, true));
    // Still the press that opened it.
    for _ in 0..3 {
        app.hold(KeyCode::Enter, none);
    }
    assert!(invoked().is_empty(), "held down");
    app.press(KeyCode::Enter, none);
    assert_eq!(invoked(), [OK]);
    assert!(app.find(&Query::key("confirm")).is_err(), "closed");
    assert_eq!(text(&app, "presses"), "1", "the button under it was not pressed again");
}

#[test]
fn enter_does_not_confirm_what_destroys() {
    let none = KeyModifiers::default();
    let mut app = asked((true, true));
    app.press(KeyCode::Enter, none);
    assert_eq!(invoked(), []);
    assert_eq!(text(&app, "presses"), "1", "nor does it press the button under the dialog");
    // Only on the button itself.
    tab_to(&mut app, "confirm");
    app.press(KeyCode::Enter, none);
    assert_eq!(invoked(), [OK]);
}

/// A page with keys of its own under a dialog that destroys something, and
/// where it is `searched`, a command palette over that.
struct Shelf {
    searched: bool,
    /// Whether the page declares what the dialog confirms with Enter.
    keyed: bool,
    query: Store<String>,
    /// What closes the palette.
    dismiss: Option<CommandId>,
}

const CLOSE: CommandId = CommandId::new("test.close-palette");
const LEAVE: CommandId = CommandId::new("test.leave");

impl Component for Shelf {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let query = Store::new("shelf", String::new());
        Self { searched: false, keyed: false, query, dismiss: Some(CLOSE) }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("shelf", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            INVOKED.with(|invoked| invoked.borrow_mut().push(id));
            self.searched &= id != CLOSE;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let escape = Shortcut::new(KeyCode::Escape, KeyModifiers::default());
        context.command(Command::new(SAVE, "Save").shortcut(Shortcut::ENTER));
        context.command(Command::new(LEAVE, "Leave").shortcut(escape));
        let ok = Command::new(OK, OK.name());
        context.command(if self.keyed { ok.shortcut(Shortcut::ENTER) } else { ok });
        for id in [CANCEL, CLOSE] {
            context.command(Command::new(id, id.name()));
        }
        let props = DialogProps {
            title: "Delete?".into(),
            confirm: (OK, "Delete".into()),
            cancel: (CANCEL, "Keep".into()),
            destructive: true,
            ..DialogProps::default()
        };
        let dialog = context.child_with_props::<Dialog, _>("dialog", props, Dialog::new);
        let palette = self.searched.then(|| {
            let props = CommandPaletteProps {
                commands: vec![(LEAVE, "Leave".into()), (SAVE, "Save document".into())],
                query: self.query.clone(),
                dismiss: self.dismiss,
            };
            context.child_with_props::<CommandPalette, _>("palette", props, CommandPalette::new)
        });
        let page = [Node::text_input("name", ""), dialog].into_iter().chain(palette);
        Node::column("shelf", page)
    }
}

/// A [`Shelf`] with the focus in `at`, or nowhere.
fn shelf(flags: [bool; 2], query: &str, at: Option<&str>) -> HeadlessApp {
    shelf_closed_by(Some(CLOSE), flags, query, at)
}

fn shelf_closed_by(
    dismiss: Option<CommandId>,
    [searched, keyed]: [bool; 2],
    query: &str,
    at: Option<&str>,
) -> HeadlessApp {
    INVOKED.with(|invoked| invoked.borrow_mut().clear());
    let query = Store::new("shelf", query.to_owned());
    let mut app = HeadlessApp::launch_with(
        Window::new("Shelf", Size::new(400, 600)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        move || Shelf { searched, keyed, query: query.clone(), dismiss },
    );
    if let Some(at) = at {
        tab_to(&mut app, at);
    }
    app
}

// Second pass, C3: Enter saved the page under the question whether to delete.
// Found in review: it deleted, where the page declares that command with Enter.
#[test]
fn enter_under_a_dialog_that_destroys_reaches_no_command_of_the_page() {
    let none = KeyModifiers::default();
    for (at, enter) in [
        (None, None),
        (Some("name"), None),
        (Some("cancel"), Some(CANCEL)),
        (Some("confirm"), Some(OK)),
    ] {
        for keyed in [false, true] {
            let mut app = shelf([false, keyed], "", at);
            app.press(KeyCode::Enter, none);
            assert_eq!(invoked(), Vec::from_iter(enter), "at {at:?}, a key of its own: {keyed}");
            // Nor once more for each time that it repeats.
            app.hold(KeyCode::Enter, none);
            assert_eq!(invoked(), [], "held at {at:?}, a key of its own: {keyed}");
            app.press(KeyCode::Escape, none);
            assert_eq!(invoked().last(), Some(&CANCEL), "at {at:?}, a key of its own: {keyed}");
        }
    }
}

// Second pass, C2: under a palette both keys went to the dialog below it.
#[test]
fn a_palette_over_a_dialog_has_enter_and_escape_to_itself() {
    let none = KeyModifiers::default();
    // What is typed, and the first that is found.
    for (typed, found) in [("save", Some(SAVE)), ("e", Some(LEAVE)), ("", None), ("zz", None)] {
        for at in [None, Some("name"), Some("query"), Some("cancel")] {
            let mut app = shelf([true, false], typed, at);
            app.press(KeyCode::Enter, none);
            assert_eq!(invoked(), Vec::from_iter(found), "{typed:?} at {at:?}");
            app.press(KeyCode::Escape, none);
            assert_eq!(invoked().last(), Some(&CLOSE), "{typed:?} at {at:?}");
            // With the palette gone, the next one is the dialog's.
            app.press(KeyCode::Escape, none);
            assert_eq!(invoked().last(), Some(&CANCEL), "{typed:?} at {at:?}");
        }
    }
}

// Found in review: Escape ran the page's own command, which the palette offers.
#[test]
fn escape_does_nothing_in_a_palette_that_nothing_closes() {
    let none = KeyModifiers::default();
    for dismiss in [None, Some(CommandId::new("test.nobodys"))] {
        for typed in ["", "leave", "zz"] {
            for at in [None, Some("name"), Some("query"), Some("cancel")] {
                let mut app = shelf_closed_by(dismiss, [true, false], typed, at);
                app.press(KeyCode::Escape, none);
                assert_eq!(invoked(), [], "{dismiss:?}, {typed:?} at {at:?}");
            }
        }
    }
}

/// A dialog that shows a tree, and where it is `asked`, one over that.
struct Chooser {
    asked: Option<DialogProps>,
    file: Store<Option<String>>,
    opened: Store<Option<String>>,
}

impl Component for Chooser {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { asked: None, file: Store::new("file", None), opened: Store::new("opened", None) }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("chooser", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            INVOKED.with(|invoked| invoked.borrow_mut().push(id));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for id in [OK, CANCEL] {
            context.command(Command::new(id, id.name()));
        }
        let props = TreeViewProps {
            label: "Files".into(),
            items: vec![TreeItem { id: "main".into(), parent: None, label: "main.rs".into() }],
            selected: self.file.clone(),
            activated: self.opened.clone(),
        };
        let tree = context.child_with_props::<TreeView, _>("tree", props, TreeView::new);
        let lower = Node::column("lower", [tree]).with_accessibility(
            rustnative_core::AccessibilityInfo::new(AccessibilityRole::Dialog).name("Open"),
        );
        let upper = self
            .asked
            .clone()
            .map(|props| context.child_with_props::<Dialog, _>("upper", props, Dialog::new));
        Node::column("chooser", [lower].into_iter().chain(upper))
    }
}

// Second pass, C2: the row of a dialog under another one was opened by the
// Enter that the one on top has.
#[test]
fn enter_opens_no_item_of_a_tree_in_the_lower_of_two_dialogs() {
    let ask = |destructive| DialogProps {
        title: "Replace?".into(),
        confirm: (OK, "Replace".into()),
        cancel: (CANCEL, "Keep".into()),
        destructive,
        ..DialogProps::default()
    };
    for (asked, enter, open) in [
        (None, None, Some("main")),
        (Some(ask(true)), None, None),
        (Some(ask(false)), Some(OK), None),
    ] {
        INVOKED.with(|invoked| invoked.borrow_mut().clear());
        let (file, opened) = (Store::new("file", None), Store::new("opened", None));
        let stores = (file.clone(), opened.clone());
        let over = asked.is_some();
        let mut app = HeadlessApp::launch_with(
            Window::new("Chooser", Size::new(400, 600)),
            Services::default(),
            with_roles(rustnative_core::Theme::default()),
            move || {
                let (file, opened) = stores.clone();
                Chooser { asked: asked.clone(), file, opened }
            },
        );
        tab_to(&mut app, "node-main");
        app.press(KeyCode::Enter, KeyModifiers::default());
        assert_eq!(opened.get().as_deref(), open, "{enter:?}, a dialog over it: {over}");
        assert_eq!(invoked(), Vec::from_iter(enter), "a dialog over it: {over}");
    }
}

#[test]
fn enter_does_nothing_while_what_it_confirms_is_disabled() {
    let mut app = asked((false, false));
    app.press(KeyCode::Enter, KeyModifiers::default());
    assert_eq!(invoked(), []);
    assert_eq!(text(&app, "presses"), "1", "nor what is under the dialog");
    app.press(KeyCode::Escape, KeyModifiers::default());
    assert_eq!(invoked(), [CANCEL]);
}

#[test]
fn the_arrows_choose_a_destination_and_go_along_a_toolbar() {
    let selected = Store::new("destination", 1);
    let bound = selected.clone();
    let mut app = HeadlessApp::launch(Window::new("Bars", Size::new(1200, 400)), move || {
        AdaptiveNavigation::new(AdaptiveNavigationProps {
            destinations: vec!["Home".into(), "Mail".into(), "Files".into()],
            selected: bound.clone(),
            content: vec![
                Node::row("tools", ["cut", "copy"].map(|key| Node::button(key, key)))
                    .with_accessibility(rustnative_core::AccessibilityInfo::new(
                        AccessibilityRole::Toolbar,
                    )),
            ],
        })
    });
    let none = KeyModifiers::default();
    let at = |app: &HeadlessApp| app.realized().focused().and_then(NodeId::local_key).unwrap();
    app.tab();
    assert_eq!(at(&app), "destination-1", "the one shown");
    app.press(KeyCode::ArrowDown, none);
    assert_eq!((at(&app).as_str(), selected.get()), ("destination-2", 2));
    app.tab();
    app.press(KeyCode::ArrowRight, none);
    assert_eq!(at(&app), "copy");
    app.tab();
    assert_eq!(at(&app), "destination-2", "past the others, and round");
}

#[test]
fn a_toast_dismisses_itself() {
    let mut app = launch();
    stores().toast.set(Some("Saved".into()));
    app.settle();
    assert!(
        app.find(&Query::text("Saved")).is_ok(),
        "shown: {}",
        app.golden()
            .lines()
            .filter(|l| l.contains("toast") || l.contains("Saved"))
            .collect::<Vec<_>>()
            .join(
                "
"
            )
    );
    app.advance(Duration::from_secs(5));
    assert_eq!(stores().toast.get(), None);
    assert!(app.find(&Query::text("Saved")).is_err(), "gone");
}

// U36b re-review, M3: "Dismiss" was read out with the message.
#[test]
fn a_toast_announces_its_message_and_not_its_button() {
    let mut app = launch();
    let mut live = LiveAnnouncements::default();
    let mut spoken = |app: &HeadlessApp, now: u64| -> Vec<String> {
        let snapshot = app.realized().snapshot();
        let tree = AccessibilityTree::from_snapshot(snapshot);
        let all: Vec<NodeId> = snapshot.nodes().map(|node| node.id).collect();
        live.commit(&tree, snapshot, &all);
        live.take_due(Duration::from_secs(now)).into_iter().map(|said| said.text).collect()
    };
    assert!(spoken(&app, 0).is_empty(), "the window opens");
    for (now, text) in [(0, "Saved"), (2, "Sent")] {
        stores().toast.set(Some(text.into()));
        app.settle();
        assert_eq!(spoken(&app, now), [text]);
    }
    app.advance(Duration::from_secs(5));
    assert!(spoken(&app, 9).is_empty(), "it is gone");
    stores().toast.set(Some("Sent".into()));
    app.settle();
    assert_eq!(spoken(&app, 9), ["Sent"], "it is back");
}

#[test]
fn the_palette_filters_and_invokes() {
    let mut app = launch();
    app.set_text(&Query::key("query"), "open").unwrap();
    assert!(app.find(&Query::key("command-0")).is_err());
    app.click(&Query::key("command-1")).unwrap();
    assert_eq!(INVOKED.with(|invoked| invoked.borrow().clone()), vec![OK]);
}

#[test]
fn a_chart_is_a_table_of_its_points_and_reads_them_by_keyboard() {
    let mut app = launch();
    let plot = app.find(&Query::key("plot")).unwrap().clone();
    let info = &plot.accessibility;
    assert_eq!(info.role(), AccessibilityRole::Table);
    assert_eq!(info.elements().len(), 6, "every data point is a cell");
    assert!(
        info.description_hint().unwrap().starts_with("Bar chart of 2 series over 3 categories")
    );
    assert_eq!(info.elements()[2].info().name_hint(), Some("2025, Mar: 42"));

    let key = |key| Event::key_down(Some(plot.id), key, KeyModifiers::default());
    app.dispatch(key(KeyCode::ArrowRight));
    assert_eq!(text(&app, "point"), "2025, Jan: 10");
    app.dispatch(key(KeyCode::ArrowRight));
    app.dispatch(key(KeyCode::ArrowDown));
    assert_eq!(text(&app, "point"), "2026, Feb: 25");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only that this does not panic is under test, not what it returns"
    )]
    let _ = NodeId::from_key("unused");
}

#[test]
fn table_sorting_is_a_view_over_the_rows() {
    let rows = vec![vec!["b".into(), "10".into()], vec!["a".into(), "9".into()]];
    assert_eq!(sorted_order(&rows, Some((1, true))), vec![1, 0], "numbers compare as numbers");
    assert_eq!(sorted_order(&rows, Some((0, true))), vec![1, 0]);
    assert_eq!(sorted_order(&rows, None), vec![0, 1]);
}

#[test]
fn sections_lay_out_as_list_grid_and_carousel() {
    let section = |title: &str, layout, count: usize| Section {
        title: title.into(),
        layout,
        items: (0..count).map(|index| format!("{title} {index}")).collect(),
    };
    let props = SectionedViewProps {
        sections: vec![
            section("Recent", SectionLayout::List, 2),
            section("Photos", SectionLayout::Grid(3), 5),
            section("Albums", SectionLayout::Carousel, 4),
        ],
        label: "Library".into(),
        activated: Store::new("activated", None),
        height: None,
    };
    let activated = props.activated.clone();
    let mut app = HeadlessApp::launch_with(
        Window::new("Sections", Size::new(600, 900)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        move || SectionedView::new(props.clone()),
    );
    let rect = |key: &str| app.find(&Query::key(key)).expect(key).window_rect;
    assert_eq!(text(&app, "s1-title"), "Photos");
    assert_eq!(rect("sections").height, 900, "it fills the height its parent has");
    // A list stacks.
    assert!(rect("s0-1").y > rect("s0-0").y);
    // A grid of three fills a row, then wraps.
    assert_eq!(rect("s1-0").y, rect("s1-2").y);
    assert!(rect("s1-1").x > rect("s1-0").x);
    assert!(rect("s1-3").y > rect("s1-0").y);
    assert_eq!(rect("s1-3").x, rect("s1-0").x);
    // A carousel is one row.
    assert_eq!(rect("s2-0").y, rect("s2-3").y);
    assert!(rect("s2-3").x > rect("s2-0").x);
    // Each list has a name, and the one that chooses hears what was chosen.
    let name = |key: &str| app.find(&Query::key(key)).expect(key).name.clone();
    assert_eq!(name("sections").as_deref(), Some("Library"));
    assert_eq!(name("s1-body").as_deref(), Some("Photos"));
    app.click(&Query::key("s1-3")).unwrap();
    assert_eq!(activated.get(), Some((1, 3)));
}

/// A host that writes a comma before the decimals and sorts Ö beside O.
struct German;

impl LocaleService for German {
    fn format_number(&self, _: &Locale, value: f64, decimals: u8) -> String {
        format!("{value:.*}", usize::from(decimals)).replace('.', ",")
    }
    fn format_currency(&self, locale: &Locale, value: f64, currency: &str) -> String {
        InvariantLocale.format_currency(locale, value, currency)
    }
    fn format_date(&self, locale: &Locale, date: Date, style: DateStyle) -> String {
        InvariantLocale.format_date(locale, date, style)
    }
    fn format_time(&self, locale: &Locale, time: Time) -> String {
        InvariantLocale.format_time(locale, time)
    }
    fn compare(&self, _: &Locale, a: &str, b: &str) -> std::cmp::Ordering {
        a.replace('Ö', "O").cmp(&b.replace('Ö', "O"))
    }
    fn to_upper(&self, locale: &Locale, text: &str) -> String {
        InvariantLocale.to_upper(locale, text)
    }
    fn to_lower(&self, locale: &Locale, text: &str) -> String {
        InvariantLocale.to_lower(locale, text)
    }
}

fn german() -> Services {
    Services::default().with_locale_service(std::sync::Arc::new(German))
}

/// The names of a table's first column, from the top.
fn shown(app: &HeadlessApp) -> Vec<String> {
    let mut cells = app.find_all(&Query::role(AccessibilityRole::Cell));
    cells.sort_by_key(|cell| cell.window_rect.y);
    cells.iter().map(|cell| cell.text.clone().unwrap_or_default()).collect()
}

#[test]
fn a_table_sorts_as_the_host_does_and_says_so() {
    let names = ["Zoo", "Nan", "Öl", "Ada", "7", "inf"];
    let mut app = HeadlessApp::launch_with(
        Window::new("Table", Size::new(400, 500)),
        german(),
        with_roles(rustnative_core::Theme::default()),
        move || {
            DataTable::new(DataTableProps {
                label: "People".into(),
                columns: vec!["Name".into()],
                rows: names.iter().map(|name| vec![(*name).into()]).collect(),
                ..DataTableProps::default()
            })
        },
    );
    assert_eq!(shown(&app), names, "not sorted at first");
    let table = app.find(&Query::role(AccessibilityRole::Table)).unwrap();
    assert_eq!(table.name.as_deref(), Some("People"));
    let header = |app: &HeadlessApp| {
        let node = app.find(&Query::key("header-0")).unwrap();
        let description = node.accessibility.description_hint().map(str::to_owned);
        (node.name.clone().unwrap(), node.text.clone().unwrap(), description)
    };
    assert_eq!(header(&app), ("Name".into(), "Name".into(), None));
    app.click(&Query::key("header-0")).unwrap();
    // A number, and then names, two of which Rust would read as numbers.
    assert_eq!(shown(&app), ["7", "Ada", "Nan", "Öl", "Zoo", "inf"]);
    let up = Some("Sorted ascending".to_owned());
    assert_eq!(header(&app), ("Name".into(), "Name ▲".into(), up));
    app.click(&Query::key("header-0")).unwrap();
    assert_eq!(shown(&app), ["inf", "Zoo", "Öl", "Nan", "Ada", "7"]);
    let down = Some("Sorted descending".to_owned());
    assert_eq!(header(&app), ("Name".into(), "Name ▼".into(), down));
}

/// One badge of each tone.
struct Badges;

impl Component for Badges {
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
        Node::column("badges", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let badges =
            [("neutral", Tone::Neutral), ("accent", Tone::Accent), ("danger", Tone::Danger)].map(
                |(key, tone)| {
                    Node::column(
                        key,
                        [context.child_with_props::<Badge, _>(
                            key,
                            BadgeProps { text: key.to_owned(), tone },
                            Badge::new,
                        )],
                    )
                },
            );
        Node::column("badges", badges)
    }
}

/// WCAG 2's contrast ratio between two opaque colours.
fn contrast(a: rustnative_core::Color, b: rustnative_core::Color) -> f64 {
    let luminance = |color: rustnative_core::Color| {
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.039_28 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(color.red) + 0.7152 * channel(color.green) + 0.0722 * channel(color.blue)
    };
    let (light, dark) = {
        let (x, y) = (luminance(a), luminance(b));
        if x > y { (x, y) } else { (y, x) }
    };
    (light + 0.05) / (dark + 0.05)
}

/// A badge's text reads on its fill in a dark scheme too: a fill and a text
/// colour either both follow the host or both stay fixed, never one of each
/// (a fixed light fill under the host's light dark-mode text was
/// unreadable).
#[test]
fn every_badge_tone_reads_in_a_dark_scheme() {
    use rustnative_core::{Color, HostPalette};
    let dark = HostPalette {
        accent: Color::rgb(0x4c, 0xc2, 0xff),
        on_accent: Color::rgb(0x00, 0x00, 0x00),
        surface: Color::rgb(0x20, 0x20, 0x20),
        on_surface: Color::rgb(0xff, 0xff, 0xff),
        highlight: Color::rgb(0x4c, 0xc2, 0xff),
        on_highlight: Color::rgb(0x00, 0x00, 0x00),
        border: Color::rgb(0x6e, 0x6e, 0x6e),
        muted: Color::rgb(0xc5, 0xc5, 0xc5),
    };
    for palette in [HostPalette::default(), dark] {
        let mut app = HeadlessApp::launch_with(
            Window::new("Badges", Size::new(400, 300)),
            Services::default(),
            with_roles(rustnative_core::Theme::default()),
            || Badges::new(()),
        );
        app.application_mut().set_host_palette(palette);
        app.settle();
        for badge in app.find_all(&Query::key("badge")) {
            let style = badge.style.properties();
            let (Some(text), Some(fill)) =
                (style.foreground_override(), style.background_override())
            else {
                panic!("a badge sets its text and fill: {style:?}");
            };
            let ratio = contrast(text, fill);
            assert!(ratio >= 4.5, "{:?}: {text:?} on {fill:?} is {ratio:.2}:1", badge.name);
        }
    }
}

/// The sort key the table promises: numbers (by value) before text (by
/// lower-cased text).
fn table_key(cell: &str) -> (bool, f64, String) {
    match cell.parse::<f64>().ok().filter(|number| number.is_finite()) {
        Some(number) => (false, number, String::new()),
        None => (true, 0.0, cell.to_lowercase()),
    }
}

#[test]
fn sorting_a_column_of_mixed_numbers_and_text_is_a_total_order() {
    // L8-F11: the comparator mixed numeric and text comparison, which is not a
    // total order, and `sort_by` panics when it notices. Randomised (seeded)
    // whole-column sorts; the comparator's laws themselves are property-tested
    // in `widgets::tests`.
    let cells = [
        "n", "nx", "7n", "N/A", "—", "", "3 kg", "-2.5", "1e3", "NaN", "inf", "Ab", "ab", "-0", "0",
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..300 {
        let rows = (0..64)
            .map(|_| {
                let pick = usize::try_from(next() % 40).unwrap();
                let cell =
                    cells.get(pick).map_or_else(|| pick.to_string(), |cell| (*cell).to_owned());
                vec![cell]
            })
            .collect::<Vec<_>>();
        for ascending in [true, false] {
            let order = sorted_order(&rows, Some((0, ascending)));
            let mut rows_shown = order.clone();
            rows_shown.sort_unstable();
            assert_eq!(
                rows_shown,
                (0..rows.len()).collect::<Vec<_>>(),
                "a permutation of the rows"
            );
            for pair in order.windows(2) {
                let (a, b) = (table_key(&rows[pair[0]][0]), table_key(&rows[pair[1]][0]));
                let ordering = a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then_with(|| a.2.cmp(&b.2));
                let expected = if ascending { ordering.is_le() } else { ordering.is_ge() };
                assert!(expected, "{:?} then {:?}", rows[pair[0]], rows[pair[1]]);
            }
        }
    }
    let rows = vec![vec!["N/A".into()], vec!["10".into()], vec!["2".into()]];
    assert_eq!(sorted_order(&rows, Some((0, true))), vec![2, 1, 0], "numbers before text");
}

#[test]
fn a_dismissed_toasts_old_timer_leaves_a_new_toast_with_the_same_text() {
    // L8-F18: the timer was matched to its toast by text.
    let mut app = launch();
    stores().toast.set(Some("Saved".into()));
    app.settle();
    app.advance(Duration::from_secs(3));
    app.click(&Query::key("dismiss")).unwrap();
    assert_eq!(stores().toast.get(), None);
    stores().toast.set(Some("Saved".into()));
    app.settle();
    app.advance(Duration::from_secs(2));
    assert_eq!(stores().toast.get().as_deref(), Some("Saved"), "the first timer is stale");
    app.advance(Duration::from_secs(3));
    assert_eq!(stores().toast.get(), None, "its own timer dismisses it");
}

#[test]
fn showing_the_same_toast_again_restarts_its_timer() {
    // L8-F18: repeating the text did not extend it.
    let mut app = launch();
    stores().toast.set(Some("Saved".into()));
    app.settle();
    app.advance(Duration::from_secs(3));
    stores().toast.set(Some("Saved".into()));
    app.settle();
    app.advance(Duration::from_secs(2));
    assert_eq!(stores().toast.get().as_deref(), Some("Saved"));
    app.advance(Duration::from_secs(3));
    assert_eq!(stores().toast.get(), None);
}

#[test]
fn a_tree_view_keeps_what_was_expanded_when_an_item_is_added() {
    // L8-F15 (1): `set_props` rebuilt the navigation and collapsed the tree.
    let item = |id: &str, parent: Option<&str>| TreeItem {
        id: id.into(),
        parent: parent.map(Into::into),
        label: id.into(),
    };
    let mut tree = TreeView::new(TreeViewProps {
        label: "Files".into(),
        items: vec![item("src", None), item("main", Some("src"))],
        ..TreeViewProps::default()
    });
    tree.update(Event::Click { target: NodeId::from_key("node-src") });
    assert!(format!("{:?}", tree.view()).contains("main"), "expanded");
    tree.set_props(TreeViewProps {
        label: "Files".into(),
        items: vec![item("src", None), item("main", Some("src")), item("lib", Some("src"))],
        ..TreeViewProps::default()
    });
    let view = format!("{:?}", tree.view());
    assert!(view.contains("main") && view.contains("lib"), "still expanded: {view}");
}

#[test]
fn component_text_comes_from_the_environment() {
    // L8-F15 (4): fixed English.
    TEXT.with(|text| {
        *text.borrow_mut() = Some(Strings { dismiss: "Schließen".into(), ..Strings::default() });
    });
    let mut app = launch();
    stores().toast.set(Some("Gespeichert".into()));
    app.settle();
    assert!(app.find(&Query::text("Schließen")).is_ok(), "{}", app.golden());
}

/// A search field and a dialog whose props say nothing.
struct Untold;

impl Component for Untold {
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
        Node::column("untold", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if let Some(strings) = TEXT.with(|text| text.borrow().clone()) {
            context.provide_env(&rustnative_components::STRINGS, strings);
        }
        let search = context.child_with_props::<SearchField, _>(
            "search",
            SearchFieldProps::default(),
            SearchField::new,
        );
        let dialog = context.child_with_props::<Dialog, _>(
            "dialog",
            DialogProps { title: "?".into(), ..DialogProps::default() },
            Dialog::new,
        );
        Node::column("untold", [search, dialog])
    }
}

/// L8-F15 (4): a default nobody passed stayed English under translated
/// `Strings`.
#[test]
fn text_no_props_give_comes_from_the_environment() {
    let shown = |strings: Option<Strings>| {
        TEXT.with(|text| *text.borrow_mut() = strings);
        let app = HeadlessApp::launch(Window::new("Untold", Size::new(600, 400)), || Untold);
        let name = |key: &str| {
            let node = app.find(&Query::key(key)).unwrap();
            let named = node.accessibility.name_hint().map(str::to_owned);
            (node.text.clone().unwrap_or_default(), named)
        };
        (name("query").1, name("confirm").0, name("cancel").0)
    };
    let own =
        |search: &str, ok: &str, cancel: &str| (Some(search.into()), ok.into(), cancel.into());
    assert_eq!(shown(None), own("Search", "OK", "Cancel"));
    let german = Strings {
        search: "Suchen".into(),
        ok: "Übernehmen".into(),
        cancel: "Abbrechen".into(),
        ..Strings::default()
    };
    assert_eq!(shown(Some(german)), own("Suchen", "Übernehmen", "Abbrechen"));
}

/// L8-F15 (3): every click on an item gave each item before it a key for good.
#[test]
fn a_click_on_an_item_interns_no_key() {
    let mut list = ListView::new(ListViewProps {
        label: "Rows".into(),
        items: (0..500).map(|row| row.to_string()).collect(),
        ..ListViewProps::default()
    });
    list.update(Event::VisibleRangeChanged {
        target: NodeId::from_key("list"),
        range: VirtualRange { first: 0, last_exclusive: 500 },
    });
    let mut tree = TreeView::new(TreeViewProps {
        label: "Files".into(),
        items: (0..500)
            .map(|id| TreeItem { id: id.to_string(), parent: None, label: String::new() })
            .collect(),
        ..TreeViewProps::default()
    });
    let (item, node) = (NodeId::from_key("item-499"), NodeId::from_key("node-499"));
    let before = NodeId::interned_keys();
    list.update(Event::Click { target: item });
    tree.update(Event::Click { target: node });
    assert_eq!(NodeId::interned_keys(), before);
    assert_eq!(list.props().selected.get(), Some(499), "the click was found");
}

/// L6-F28: a password had no field of the library to go in.
#[test]
fn a_text_field_for_a_secret_is_masked_with_an_error_and_without() {
    for error in [None, Some("Too short".to_owned())] {
        for masked in [true, false] {
            let props = TextFieldProps {
                label: "Password".into(),
                value: Store::new("password", "hunter2".into()),
                error: error.clone(),
                masked,
            };
            let window = Window::new("Field", Size::new(400, 200));
            let app = HeadlessApp::launch(window, move || TextField::new(props.clone()));
            let input = app.find(&Query::key("input")).unwrap();
            let shown = if masked { "•••••••" } else { "hunter2" };
            assert_eq!(input.text.as_deref(), Some(shown), "{error:?}");
        }
    }
}

#[test]
fn a_percentage_is_translated() {
    struct Page;
    impl Component for Page {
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
            Node::column("page", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            context.provide_env(
                &STRINGS,
                Strings { percent: "{percent} %".into(), ..Strings::default() },
            );
            let half = ProgressIndicatorProps { label: "Upload".into(), percent: Some(50) };
            context.child_with_props::<ProgressIndicator, _>("p", half, ProgressIndicator::new)
        }
    }
    let app = HeadlessApp::launch_with(
        Window::new("Page", Size::new(400, 600)),
        german(),
        with_roles(rustnative_core::Theme::default()),
        || Page,
    );
    assert_eq!(text(&app, "status"), "50 %");
}

/// A list of `items`, which the test changes, bound to `fruit`.
fn list_of(items: &Store<Vec<String>>, sections: Vec<(usize, String)>) -> HeadlessApp {
    struct Listing(Store<Vec<String>>, Vec<(usize, String)>);
    impl Component for Listing {
        type Props = (Store<Vec<String>>, Vec<(usize, String)>);
        type Message = ();
        fn new((items, sections): Self::Props) -> Self {
            Self(items, sections)
        }
        fn props(&self) -> &Self::Props {
            unreachable!("a root")
        }
        fn set_props(&mut self, _: Self::Props) {}
        fn view(&self) -> Node {
            Node::column("page", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let items = context.select(&self.0, Vec::clone);
            let props = ListViewProps {
                label: "Fruit".into(),
                items,
                sections: self.1.clone(),
                selected: stores().fruit,
                height: Some(560),
            };
            Node::column(
                "page",
                [context.child_with_props::<ListView, _>("l", props, ListView::new)],
            )
        }
    }
    drop(launch());
    let items = items.clone();
    HeadlessApp::launch_with(
        Window::new("List", Size::new(300, 600)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        move || Listing::new((items.clone(), sections.clone())),
    )
}

/// Presses `key` in the node `key_of`.
fn press_in(app: &mut HeadlessApp, node: &str, key: KeyCode) {
    let target = Some(app.find(&Query::key(node)).unwrap().id);
    app.dispatch(Event::key_down(target, key, KeyModifiers::default()));
}

#[test]
fn a_list_goes_on_from_the_selection_whoever_made_it() {
    let items = Store::new("items", (0..60).map(|item| format!("Fruit {item}")).collect());
    let mut app = list_of(&items, vec![]);
    press_in(&mut app, "list", KeyCode::ArrowDown);
    assert_eq!(stores().fruit.get(), Some(0), "nothing was selected");
    press_in(&mut app, "list", KeyCode::ArrowDown);
    assert_eq!(stores().fruit.get(), Some(1));
    // The application's own.
    stores().fruit.set(Some(40));
    app.settle();
    press_in(&mut app, "list", KeyCode::ArrowDown);
    assert_eq!(stores().fruit.get(), Some(41));
    stores().fruit.set(None);
    app.settle();
    press_in(&mut app, "list", KeyCode::ArrowDown);
    assert_eq!(stores().fruit.get(), Some(41), "where the focus still is");
}

#[test]
fn a_letter_goes_to_the_item_of_a_list_that_begins_with_it() {
    let items = Store::new("items", vec!["Apple".to_owned(), "Banana".into(), "Avocado".into()]);
    let mut app = list_of(&items, vec![]);
    press_in(&mut app, "list", KeyCode::Character('b'));
    assert_eq!(stores().fruit.get(), Some(1));
    press_in(&mut app, "list", KeyCode::Character('a'));
    assert_eq!(stores().fruit.get(), Some(2));
}

#[test]
fn a_list_that_loses_the_selected_item_has_none_selected() {
    let items = Store::new("items", vec!["Apple".to_owned(), "Banana".into(), "Cherry".into()]);
    let mut app = list_of(&items, vec![]);
    stores().fruit.set(Some(2));
    app.settle();
    items.update(|items| items.truncate(2));
    app.settle();
    assert_eq!(stores().fruit.get(), None, "there is no third item");
    stores().fruit.set(Some(1));
    items.update(|items| items.push("Date".into()));
    app.settle();
    assert_eq!(stores().fruit.get(), Some(1), "one that is still there stays selected");
}

#[test]
fn a_list_whose_items_are_still_to_come_keeps_what_is_selected() {
    let items = Store::new("items", Vec::new());
    let mut app = list_of(&items, vec![]);
    stores().fruit.set(Some(1));
    app.settle();
    assert_eq!(stores().fruit.get(), Some(1), "restored before the items came");
    items.set(vec!["Apple".to_owned(), "Banana".into()]);
    app.settle();
    assert_eq!(stores().fruit.get(), Some(1));
}

#[test]
fn a_section_after_the_last_item_shows_its_header() {
    let items = Store::new("items", vec!["Apple".to_owned()]);
    let sections = vec![(0, "Here".to_owned()), (1, "Sold out".into()), (7, "Ordered".into())];
    let app = list_of(&items, sections);
    for (key, title) in [("section-1", "Sold out"), ("section-2", "Ordered")] {
        assert_eq!(text(&app, key), title);
    }
    let (sold, ordered) = (Query::key("section-1"), Query::key("section-2"));
    let top = |query| app.find(query).unwrap().window_rect.y;
    assert!(top(&sold) < top(&ordered));
}

#[test]
fn a_tree_opens_towards_its_children_from_right_to_left() {
    let mut app = launch();
    assert_eq!(text(&app, "node-src"), "▸ src");
    app.application_mut().set_locale(Locale::new("ar"));
    app.settle();
    assert_eq!(text(&app, "node-src"), "◂ src", "its children are to the left");
    press_in(&mut app, "tree", KeyCode::ArrowRight);
    assert!(app.find(&Query::key("node-main")).is_err(), "away from them");
    press_in(&mut app, "tree", KeyCode::ArrowLeft);
    assert!(app.find(&Query::key("node-main")).is_ok());
    assert_eq!(text(&app, "node-src"), "▾ src");
}

/// What the tree says of `node`: how deep it is, its place among its
/// siblings, and whether it is selected.
fn placed(app: &HeadlessApp, node: &str) -> (Option<u32>, Option<(u32, u32)>, Option<bool>) {
    let info = &app.find(&Query::key(node)).unwrap().accessibility;
    (info.stated_level(), info.position(), info.selected_state())
}

#[test]
fn a_tree_tells_which_item_was_chosen_and_where_it_is() {
    let mut app = gallery(false);
    let Stores { file, opened, .. } = stores();
    assert_eq!(placed(&app, "node-src"), (Some(1), Some((1, 1)), Some(false)));
    press_in(&mut app, "tree", KeyCode::ArrowDown);
    assert_eq!(file.get().as_deref(), Some("src"));
    press_in(&mut app, "tree", KeyCode::ArrowRight);
    press_in(&mut app, "tree", KeyCode::ArrowDown);
    assert_eq!(file.get().as_deref(), Some("main"));
    assert_eq!(placed(&app, "node-main"), (Some(2), Some((1, 1)), Some(true)));
    assert_eq!(opened.get(), None, "only moved to");
    // The keyboard is where the arrows went.
    app.press(KeyCode::Enter, KeyModifiers::default());
    assert_eq!(opened.get().as_deref(), Some("main"));

    // Another click on the same file is heard too.
    let before = opened.version();
    app.click(&Query::key("node-main")).unwrap();
    assert_ne!(opened.version(), before);
    // The mouse and the keyboard go on from each other.
    app.click(&Query::key("node-src")).unwrap();
    assert_eq!(file.get().as_deref(), Some("src"));
    assert!(app.find(&Query::key("node-main")).is_err(), "closed");
    press_in(&mut app, "tree", KeyCode::ArrowRight);
    press_in(&mut app, "tree", KeyCode::ArrowRight);
    assert_eq!(file.get().as_deref(), Some("main"));
}

#[test]
fn a_tree_goes_to_the_item_its_application_selects() {
    let mut app = launch();
    let file = stores().file;
    file.set(Some("main".into()));
    app.settle();
    assert_eq!(placed(&app, "node-main").2, Some(true), "what it is in opened");
    press_in(&mut app, "tree", KeyCode::ArrowUp);
    assert_eq!(file.get().as_deref(), Some("src"));
    file.set(Some("gone".into()));
    app.settle();
    assert_eq!(file.get(), None, "there is no such item");
}

/// Which node has the focus, by its key.
fn focused(app: &HeadlessApp) -> Option<String> {
    let tree = app.realized();
    tree.focused().and_then(|id| tree.get(id)?.key.clone())
}

/// The rows Tab stops at.
fn stops(app: &HeadlessApp, prefix: &str) -> Vec<String> {
    let tree = app.realized();
    let keys = tree.tab_order().into_iter().filter_map(|id| tree.get(id)?.key.clone());
    keys.filter(|key| key.starts_with(prefix)).collect()
}

#[test]
fn the_keyboard_the_choice_and_the_one_stop_of_tab_are_the_same_row() {
    let none = KeyModifiers::default();
    let items = Store::new("items", (0..60).map(|item| format!("Fruit {item}")).collect());
    let mut app = list_of(&items, vec![(0, "All".into())]);
    let fruit = stores().fruit;
    let check = |app: &HeadlessApp, item: usize, after: &str| {
        let row = format!("item-{item}");
        assert_eq!(fruit.get(), Some(item), "{after}");
        assert_eq!(focused(app).as_ref(), Some(&row), "{after}");
        assert_eq!(stops(app, "item-"), std::slice::from_ref(&row), "{after}");
        let row = app.find(&Query::key(&row)).unwrap();
        let list = app.find(&Query::key("list")).unwrap().window_rect;
        assert_eq!(row.accessibility.selected_state(), Some(true), "{after}");
        assert!(row.window_rect.y >= list.y, "above what shows: {after}");
        let bottom = |rect: Rect| rect.y + rect.height;
        assert!(bottom(row.window_rect) <= bottom(list), "below what shows: {after}");
    };
    assert_eq!(stops(&app, "item-"), ["item-0"], "nothing was chosen");
    app.press(KeyCode::Tab, none);
    assert_eq!((focused(&app).as_deref(), fruit.get()), (Some("item-0"), None), "Tab chooses none");
    app.press(KeyCode::ArrowDown, none);
    check(&app, 0, "the first arrow");
    for (key, item) in [
        (KeyCode::ArrowDown, 1),
        (KeyCode::End, 59),
        (KeyCode::ArrowUp, 58),
        (KeyCode::PageUp, 48),
        (KeyCode::Home, 0),
        (KeyCode::PageDown, 10),
    ] {
        app.press(key, none);
        check(&app, item, &format!("{key:?}"));
    }
    app.click(&Query::key("item-12")).unwrap();
    check(&app, 12, "a click");
    // A screen reader takes the focus to a row, which is the current one then.
    let target = app.find(&Query::key("item-14")).unwrap().id;
    app.dispatch(Event::FocusLost { target: app.realized().focused().unwrap() });
    app.dispatch(Event::FocusGained { target });
    assert_eq!((fruit.get(), stops(&app, "item-")), (Some(14), vec!["item-14".into()]));
    app.click(&Query::key("item-14")).unwrap();
    // The application's own choice takes the keyboard along, from a row.
    fruit.set(Some(40));
    app.settle();
    check(&app, 40, "the application's own");
}

#[test]
fn a_choice_of_the_application_takes_no_keyboard_that_is_elsewhere() {
    let mut app = launch();
    app.click(&Query::key("input")).unwrap();
    let before = focused(&app);
    assert!(before.is_some());
    stores().file.set(Some("main".into()));
    stores().fruit.set(Some(1));
    app.settle();
    assert_eq!(focused(&app), before);
}

/// The keyboard's key goes to the row that has the focus, as on every host, and
/// is told before the row is clicked by it.
#[test]
fn enter_opens_the_item_of_a_tree_that_the_arrows_reached_and_no_other() {
    let mut app = gallery(false);
    let Stores { file, opened, .. } = stores();
    let none = KeyModifiers::default();
    app.click(&Query::key("node-src")).unwrap();
    app.press(KeyCode::ArrowDown, none);
    assert_eq!(file.get().as_deref(), Some("main"));
    let before = opened.version();
    app.press(KeyCode::Enter, none);
    assert_eq!(opened.get().as_deref(), Some("main"), "what Enter opened");
    assert_eq!(opened.version(), before + 1, "opened once");
    assert_eq!(file.get().as_deref(), Some("main"), "what is selected after Enter");
    assert!(app.find(&Query::key("node-main")).is_ok(), "the folder clicked first is still open");
}

#[test]
fn enter_and_space_leave_the_selection_of_a_list_where_the_arrows_put_it() {
    let items = Store::new("items", vec!["Apple".to_owned(), "Banana".into(), "Cherry".into()]);
    for key in [KeyCode::Enter, KeyCode::Space] {
        let mut app = list_of(&items, vec![]);
        app.click(&Query::key("item-0")).unwrap();
        app.press(KeyCode::ArrowDown, KeyModifiers::default());
        app.press(KeyCode::ArrowDown, KeyModifiers::default());
        assert_eq!(stores().fruit.get(), Some(2));
        let before = stores().fruit.version();
        app.press(key, KeyModifiers::default());
        assert_eq!(stores().fruit.get(), Some(2), "{key:?}");
        assert_eq!(stores().fruit.version(), before + 1, "chosen once by {key:?}");
    }
}

/// A host far away tells of the focus late: of a row that the person has left
/// with the next arrow by then.
#[test]
fn news_of_the_focus_that_comes_late_does_not_take_the_choice_back() {
    let selected = Store::new("late", Some(0));
    let items = (0..5).map(|item| format!("Fruit {item}")).collect();
    let props = ListViewProps { items, selected: selected.clone(), ..Default::default() };
    let mut tree = ComponentTree::new(ListView::new(props));
    let row = |item: usize| NodeId::from_key(&format!("item-{item}"));
    let down = |at| Event::key_down(Some(row(at)), KeyCode::ArrowDown, KeyModifiers::default());
    let asked = |tree: &mut ComponentTree| match tree.take_input_requests()[..] {
        [InputRequest::Focus { node, .. }] => Some(node),
        _ => None,
    };
    let range = VirtualRange { first: 0, last_exclusive: 5 };
    tree.dispatch(Event::VisibleRangeChanged { target: NodeId::from_key("list"), range });
    tree.dispatch(Event::FocusGained { target: row(0) });
    // Two arrows, before the host tells of the first.
    for next in [1, 2] {
        tree.dispatch(down(0));
        assert_eq!((selected.get(), asked(&mut tree)), (Some(next), Some(row(next))));
    }
    for at in [1, 2] {
        tree.dispatch(Event::FocusLost { target: row(at - 1) });
        tree.dispatch(Event::FocusGained { target: row(at) });
        assert_eq!(selected.get(), Some(2), "told of row {at}");
    }
    // What nobody asked for is the person's own way.
    tree.dispatch(Event::FocusLost { target: row(2) });
    tree.dispatch(Event::FocusGained { target: row(4) });
    assert_eq!(selected.get(), Some(4));
}

fn navigation(width: u32) -> HeadlessApp {
    let mut app = HeadlessApp::launch_with(
        Window::new("Navigation", Size::new(width, 400)),
        Services::default(),
        with_roles(rustnative_core::Theme::default()),
        || {
            AdaptiveNavigation::new(AdaptiveNavigationProps {
                destinations: vec!["Overview".into(), "الإعدادات".into(), "👩‍👩‍👧 Family".into()],
                ..AdaptiveNavigationProps::default()
            })
        },
    );
    app.settle();
    app
}

#[test]
fn navigation_shows_whole_names_in_every_form() {
    let mut forms = Vec::new();
    for width in [400, 700, 1000] {
        let app = navigation(width);
        let names = [0, 1, 2].map(|index| text(&app, &format!("destination-{index}")));
        assert_eq!(names, ["Overview", "الإعدادات", "👩‍👩‍👧 Family"], "{width}");
        let rect = |key: &str| app.find(&Query::key(key)).unwrap().window_rect;
        let (first, second) = (rect("destination-0"), rect("destination-1"));
        forms.push((first.y == second.y, rect("destinations").width));
    }
    let [(bar, _), (rail, narrow), (sidebar, wide)] = forms[..] else { panic!("{forms:?}") };
    assert!(bar && !rail && !sidebar, "{forms:?}");
    assert!(narrow < wide && wide >= 240, "{forms:?}");
}

/// A chart of two years, alone in a window.
fn chart_alone(kind: ChartKind, services: Services) -> HeadlessApp {
    let years = [Series::new("2025", [1000.5, 20.0]), Series::new("2026", [12.0, 25.0])];
    let props = ChartProps {
        kind,
        title: "Revenue".into(),
        categories: vec!["Jan".into(), "Feb".into()],
        series: years.to_vec(),
        width: 300,
        height: 200,
    };
    HeadlessApp::launch_with(
        Window::new("Chart", Size::new(400, 500)),
        services,
        with_roles(rustnative_core::Theme::default()),
        move || Chart::new(props.clone()),
    )
}

#[test]
fn a_chart_shows_which_color_is_whose() {
    for (kind, names) in [(ChartKind::Line, ["2025", "2026"]), (ChartKind::Pie, ["Jan", "Feb"])] {
        let app = chart_alone(kind, Services::default());
        assert_eq!([text(&app, "legend-0"), text(&app, "legend-1")], names, "{kind:?}");
        let mark = app.find(&Query::key("legend-color-1")).unwrap();
        let color = mark.style.properties().background_override();
        assert_eq!(color, Some(rustnative_components::chart::PALETTE[1]), "{kind:?}");
        assert!(mark.window_rect.width > 0 && mark.window_rect.height > 0, "{kind:?}");
    }
}

#[test]
fn a_chart_is_dark_in_a_dark_scheme() {
    use rustnative_core::{Color, HostPalette};
    let mut app = chart_alone(ChartKind::Line, Services::default());
    // The drawing alone: behind it, a canvas has a container's background.
    let plot = |app: &HeadlessApp| {
        let id = app.find(&Query::key("plot")).unwrap().id;
        format!("{:?}", app.realized().snapshot().get(id).unwrap().draw_list)
    };
    let (white, dark) = (Color::rgb(0xff, 0xff, 0xff), Color::rgb(0x20, 0x20, 0x20));
    assert!(plot(&app).contains(&format!("{white:?}")));
    app.application_mut().set_host_palette(HostPalette {
        surface: dark,
        on_surface: Color::rgb(0xf0, 0xf0, 0xf0),
        border: Color::rgb(0x6e, 0x6e, 0x6e),
        muted: Color::rgb(0xc5, 0xc5, 0xc5),
        ..HostPalette::default()
    });
    app.settle();
    let drawn = plot(&app);
    assert!(drawn.contains(&format!("{dark:?}")), "{drawn}");
    assert!(!drawn.contains(&format!("{white:?}")), "{drawn}");
    let blue = rustnative_components::chart::PALETTE_DARK[0];
    assert!(drawn.contains(&format!("{blue:?}")));
}

#[test]
fn a_chart_writes_its_numbers_as_the_host_does() {
    let mut app = chart_alone(ChartKind::Bar, german());
    press_in(&mut app, "plot", KeyCode::Home);
    assert_eq!(text(&app, "point"), "2025, Jan: 1000,50");
}
