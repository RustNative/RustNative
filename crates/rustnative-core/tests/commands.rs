//! The command model: one declaration, bound by buttons, menus, and
//! shortcuts, routed through the focus chain.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, CalendarDate, Command, CommandId, Component,
    ComponentContext, ComponentTree, DrawList, Event, KeyCode, KeyModifiers, LayoutStyle, MenuBar,
    MenuItem, Node, NodeId, Shortcut, Size, Window, WindowId,
};

const SAVE: CommandId = CommandId::new("test.save");

struct Editor {
    dirty: bool,
    saves: u32,
}

impl Component for Editor {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { dirty: false, saves: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { id } if id == SAVE => {
                self.saves += 1;
                self.dirty = false;
            }
            Event::TextChanged { .. } => self.dirty = true,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(
            Command::new(SAVE, "Save")
                .shortcut(Shortcut::ctrl(KeyCode::Character('s')))
                .enabled(self.dirty),
        );
        Node::column(
            "root",
            [
                Node::text_input("body", ""),
                Node::button("save", "Save").with_command(SAVE),
                Node::label("saves", format!("saves: {}", self.saves)),
            ],
        )
    }
}

fn app() -> Application {
    Application::new(
        Editor::new(()),
        Window::new("Editor", Size::new(300, 200)).with_menu(MenuBar::new([MenuItem::submenu(
            "file",
            "File",
            [MenuItem::command("file-save", "Save", SAVE)],
        )])),
    )
}

fn button_disabled(application: &Application) -> bool {
    let mut disabled = false;
    application.view().visit(&mut |node, _, _| {
        if node.command() == Some(SAVE) {
            disabled = node.is_disabled();
        }
    });
    disabled
}

fn saves(application: &Application) -> String {
    let mut text = String::new();
    application.view().visit(&mut |node, _, _| {
        if let Node::Label(label) = node {
            label.text().clone_into(&mut text);
        }
    });
    text
}

#[test]
fn a_disabled_command_disables_every_node_bound_to_it() {
    let mut application = app();
    assert!(button_disabled(&application), "nothing to save yet");
    application
        .dispatch(Event::TextChanged { target: NodeId::from_key("body"), value: "x".into() });
    assert!(!button_disabled(&application));
    let state = application.command_state(WindowId::PRIMARY, SAVE, None).expect("declared");
    assert!(state.is_enabled());
    let label = if cfg!(target_vendor = "apple") { "⌃S" } else { "Ctrl+S" };
    assert_eq!(state.shortcut_label().as_deref(), Some(label));
}

#[test]
fn a_button_a_menu_item_and_a_shortcut_invoke_the_same_command() {
    let mut application = app();
    application
        .dispatch(Event::TextChanged { target: NodeId::from_key("body"), value: "x".into() });
    application.dispatch(Event::Click { target: NodeId::from_key("save") });
    assert_eq!(saves(&application), "saves: 1");

    application
        .dispatch(Event::TextChanged { target: NodeId::from_key("body"), value: "y".into() });
    application.dispatch(Event::MenuAction {
        window: WindowId::PRIMARY,
        item: NodeId::from_key("file-save"),
    });
    assert_eq!(saves(&application), "saves: 2");

    application
        .dispatch(Event::TextChanged { target: NodeId::from_key("body"), value: "z".into() });
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    assert!(application.handle_shortcut(WindowId::PRIMARY, KeyCode::Character('S'), ctrl, None));
    assert_eq!(saves(&application), "saves: 3");

    // Now clean: the command is disabled, so its shortcut is not taken and
    // the key press goes on to be an ordinary key event.
    assert!(!application.handle_shortcut(WindowId::PRIMARY, KeyCode::Character('s'), ctrl, None));
}

const COPY: CommandId = rustnative_core::command::standard::COPY;

/// Declares Copy, and shows how often it ran.
struct Pane(u32);

impl Component for Pane {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("pane", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Command { id } if id == COPY) {
            self.0 += 1;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let shortcut = Shortcut::ctrl(KeyCode::Character('c'));
        context.command(Command::new(COPY, "Copy").shortcut(shortcut));
        Node::column(
            "pane",
            [
                Node::text_input("body", ""),
                Node::button("copy", "Copy").with_command(COPY),
                Node::label("copies", self.0.to_string()),
            ],
        )
    }
}

/// Two panes, so two declarers of Copy.
struct Panes;

impl Component for Panes {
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
        Node::row("panes", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let panes = [context.child::<Pane>("a"), context.child::<Pane>("b")];
        Node::row("panes", panes)
    }
}

/// The ids of the nodes each pane keys `key`, in order.
fn in_each_pane(application: &Application, key: &str) -> Vec<NodeId> {
    let mut found = Vec::new();
    application.view().visit(&mut |node, _, _| {
        if node.id().local_key().as_deref() == Some(key) {
            found.push(node.id());
        }
    });
    found
}

fn copies(application: &Application) -> Vec<String> {
    let mut found = Vec::new();
    application.view().visit(&mut |node, _, _| {
        if let Node::Label(label) = node {
            found.push(label.text().to_owned());
        }
    });
    found
}

// L3-RP8 (L3.9.9): a menu item's command went to the first declarer,
// whatever had focus.
#[test]
fn every_route_to_a_command_resolves_the_same_declarer() {
    let menu = MenuBar::new([MenuItem::submenu(
        "edit",
        "Edit",
        [MenuItem::command("edit-copy", "Copy", COPY)],
    )]);
    let mut application =
        Application::new(Panes, Window::new("Panes", Size::new(300, 200)).with_menu(menu));
    let choose =
        Event::MenuAction { window: WindowId::PRIMARY, item: NodeId::from_key("edit-copy") };
    let [first, second] = in_each_pane(&application, "body")[..] else { panic!("two panes") };

    application.dispatch(Event::FocusGained { target: second });
    assert!(application.dispatch(choose.clone()));
    assert_eq!(copies(&application), ["0", "1"], "the menu, for the pane with focus");
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    let key = KeyCode::Character('c');
    assert!(application.handle_shortcut(WindowId::PRIMARY, key, ctrl, Some(second)));
    assert_eq!(copies(&application), ["0", "2"], "the shortcut");
    let button = in_each_pane(&application, "copy")[1];
    application.dispatch(Event::Click { target: button });
    assert_eq!(copies(&application), ["0", "3"], "the button");

    // Focus moving reports the loss first, or (a click elsewhere) the gain.
    application.dispatch(Event::FocusGained { target: first });
    application.dispatch(Event::FocusLost { target: second });
    application.dispatch(choose.clone());
    assert_eq!(copies(&application), ["1", "3"], "the menu follows the focus");
    application.dispatch(Event::FocusLost { target: first });
    application.dispatch(choose);
    assert_eq!(copies(&application), ["2", "3"], "with no focus, the first declarer");
}

const DELETE: CommandId = CommandId::new("test.delete");

/// How a delete button is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shown {
    Usable,
    Disabled,
    Hidden,
    InDisabled,
    InHidden,
    /// By a style alone, as where there is no room for it.
    StyledAway,
}

/// Declares Delete on Ctrl+D, enabled, with a button for each `Shown`, and
/// says how often it ran.
struct Bin {
    buttons: Vec<Shown>,
    ran: u32,
}

impl Component for Bin {
    type Props = Vec<Shown>;
    type Message = ();
    fn new(buttons: Vec<Shown>) -> Self {
        Self { buttons, ran: 0 }
    }
    fn props(&self) -> &Vec<Shown> {
        &self.buttons
    }
    fn set_props(&mut self, buttons: Vec<Shown>) {
        self.buttons = buttons;
    }
    fn view(&self) -> Node {
        let button = |(index, shown): (usize, &Shown)| {
            let button = Node::button(format!("delete-{index}"), "Delete").with_command(DELETE);
            let button = button.disabled(*shown == Shown::Disabled);
            let button = button.hidden(*shown == Shown::Hidden);
            let button = match shown {
                Shown::StyledAway => button.with_class(rustnative_core::classes!("hidden")),
                _ => button,
            };
            Node::row(format!("around-{index}"), [button])
                .disabled(*shown == Shown::InDisabled)
                .hidden(*shown == Shown::InHidden)
        };
        let mut inside =
            vec![Node::text_input("name", ""), Node::label("ran", self.ran.to_string())];
        inside.extend(self.buttons.iter().enumerate().map(button));
        Node::column("bin", inside)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Command { id } if id == DELETE) {
            self.ran += 1;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let shortcut = Shortcut::ctrl(KeyCode::Character('d'));
        context.command(Command::new(DELETE, "Delete").shortcut(shortcut));
        self.view()
    }
}

fn bin(buttons: &[Shown], window: Window) -> Application {
    Application::new(Bin::new(buttons.to_vec()), window)
}

fn window() -> Window {
    Window::new("Bin", Size::new(300, 200))
}

/// Presses Ctrl+D in `window` with the focus at `focused`; whether a command
/// took it.
fn press_delete(application: &mut Application, window: WindowId, focused: Option<NodeId>) -> bool {
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    application.handle_shortcut(window, KeyCode::Character('d'), ctrl, focused)
}

// L9-F3: the shortcut of an enabled command whose every button was disabled
// or hidden ran it all the same, for a Live client that sent the key itself.
#[test]
fn a_shortcut_does_nothing_that_no_control_of_its_command_offers() {
    use Shown::{Disabled, Hidden, InDisabled, InHidden, StyledAway, Usable};
    let cases: [(&[Shown], bool); 10] = [
        (&[Usable], true),
        (&[Disabled], false),
        (&[Hidden], false),
        (&[InDisabled], false),
        (&[InHidden], false),
        (&[Disabled, Hidden, InDisabled, InHidden], false),
        (&[Disabled, Usable], true),
        (&[Usable, InHidden], true),
        // Room is not permission.
        (&[StyledAway], true),
        // No control says anything of it: the command itself does.
        (&[], true),
    ];
    for (buttons, answers) in cases {
        for focused in [None, Some(NodeId::from_key("name"))] {
            let mut application = bin(buttons, window());
            assert_eq!(
                press_delete(&mut application, WindowId::PRIMARY, focused),
                answers,
                "{buttons:?}, the focus at {focused:?}"
            );
            let ran = if answers { "1" } else { "0" };
            assert_eq!(copies(&application), [ran], "{buttons:?}, the focus at {focused:?}");
            // As a click on each of them would.
            for index in 0..buttons.len() {
                let mut clicked = bin(buttons, window());
                clicked.dispatch(Event::Click {
                    target: NodeId::from_key(&format!("delete-{index}")),
                });
                let usable = matches!(buttons[index], Usable | StyledAway);
                let ran = if usable { "1" } else { "0" };
                assert_eq!(copies(&clicked), [ran], "{buttons:?}, a click on {index}");
            }
        }
    }
}

// L9-F3: what the menu offers has its shortcut, whatever the buttons say.
#[test]
fn an_enabled_menu_item_is_a_control_of_its_command() {
    let item = || MenuItem::command("edit-delete", "Delete", DELETE);
    let cases = [
        (MenuItem::submenu("edit", "Edit", [item()]), true),
        (MenuItem::submenu("edit", "Edit", [item().enabled(false)]), false),
        (MenuItem::submenu("edit", "Edit", [item()]).enabled(false), false),
        (MenuItem::submenu("edit", "Edit", [MenuItem::action("other", "Other")]), false),
    ];
    for (index, (menu, answers)) in cases.into_iter().enumerate() {
        let window = window().with_menu(MenuBar::new([menu.clone()]));
        let mut application = bin(&[Shown::Disabled], window);
        assert_eq!(
            press_delete(&mut application, WindowId::PRIMARY, None),
            answers,
            "menu {index}"
        );
        // With no button the menu alone says it, if it names the command.
        let window = self::window().with_menu(MenuBar::new([menu]));
        let mut application = bin(&[], window);
        let answers = answers || index == 3;
        assert_eq!(
            press_delete(&mut application, WindowId::PRIMARY, None),
            answers,
            "only {index}"
        );
    }
}

// L9-F3: under a modal window none of a window's controls can be used.
#[test]
fn a_window_under_a_modal_one_does_not_answer_for_its_controls() {
    let menu = MenuBar::new([MenuItem::command("delete", "Delete", DELETE)]);
    for (buttons, menu, answers) in
        [(&[Shown::Usable][..], None, false), (&[], Some(menu), false), (&[], None, true)]
    {
        let window = menu.into_iter().fold(window(), Window::with_menu);
        let mut application = bin(buttons, window);
        assert!(press_delete(&mut application, WindowId::PRIMARY, None), "{buttons:?}");
        let child = application.open_window(
            Bin::new(vec![Shown::Usable]),
            self::window(),
            Some(WindowId::PRIMARY),
        );
        assert_eq!(
            press_delete(&mut application, WindowId::PRIMARY, None),
            answers,
            "{buttons:?} under a modal window"
        );
        assert!(press_delete(&mut application, child, None), "the modal window itself");
        application.close_window(child);
        assert!(press_delete(&mut application, WindowId::PRIMARY, None), "once it has closed");
    }
}

/// Two bins, each with its own declaration of Delete.
struct Bins([Vec<Shown>; 2]);

impl Component for Bins {
    type Props = [Vec<Shown>; 2];
    type Message = ();
    fn new(bins: [Vec<Shown>; 2]) -> Self {
        Self(bins)
    }
    fn props(&self) -> &[Vec<Shown>; 2] {
        &self.0
    }
    fn set_props(&mut self, bins: [Vec<Shown>; 2]) {
        self.0 = bins;
    }
    fn view(&self) -> Node {
        Node::row("bins", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let [first, second] = self.0.clone();
        let bins = [
            context.child_with_props::<Bin, _>("a", first, Bin::new),
            context.child_with_props::<Bin, _>("b", second, Bin::new),
        ];
        Node::row("bins", bins)
    }
}

// L9-F3: another component's usable button says nothing of this one's.
#[test]
fn a_shortcut_asks_the_controls_of_the_declaration_it_reaches() {
    let mut application =
        Application::new(Bins([vec![Shown::Disabled], vec![Shown::Usable]]), window());
    let [first, second] = in_each_pane(&application, "name")[..] else { panic!("two bins") };
    for focused in [Some(first), None] {
        assert!(!press_delete(&mut application, WindowId::PRIMARY, focused), "{focused:?}");
    }
    assert_eq!(copies(&application), ["0", "0"]);
    assert!(press_delete(&mut application, WindowId::PRIMARY, Some(second)));
    assert_eq!(copies(&application), ["0", "1"]);
}

// Every control of a command was disabled with the first declaration of it,
// also those that invoke another: a second editor's Copy, with a selection,
// looked and was dead while the first had none.
#[test]
fn a_control_is_disabled_with_the_declaration_it_invokes() {
    /// Copy, as it is with a selection and without.
    struct Selection(bool, u32);
    impl Component for Selection {
        type Props = bool;
        type Message = ();
        fn new(selected: bool) -> Self {
            Self(selected, 0)
        }
        fn props(&self) -> &bool {
            &self.0
        }
        fn set_props(&mut self, selected: bool) {
            self.0 = selected;
        }
        fn view(&self) -> Node {
            let copy = Node::button("copy", "Copy").with_command(COPY);
            let bound = Node::row("bound", [Node::button("inside", "Inside")]).with_command(COPY);
            Node::column("selection", [copy, bound, Node::label("copies", self.1.to_string())])
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Command { id } if id == COPY) {
                self.1 += 1;
            }
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let shortcut = Shortcut::ctrl(KeyCode::Character('c'));
            context.command(Command::new(COPY, "Copy").shortcut(shortcut).enabled(self.0));
            self.view()
        }
    }
    struct Both(bool, bool);
    impl Component for Both {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(false, false)
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::row("both", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let sides = [
                context.child_with_props::<Selection, _>("a", self.0, Selection::new),
                context.child_with_props::<Selection, _>("b", self.1, Selection::new),
            ];
            Node::row("both", sides)
        }
    }
    for sides in [[false, true], [true, false], [true, true], [false, false]] {
        let mut application = Application::new(Both(sides[0], sides[1]), window());
        let mut disabled = Vec::new();
        application.view().visit(&mut |node, _, _| {
            if node.command() == Some(COPY) {
                disabled.push(node.is_disabled());
            }
        });
        let expected = [!sides[0], !sides[0], !sides[1], !sides[1]];
        assert_eq!(disabled, expected, "{sides:?}");
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        for (side, copy) in in_each_pane(&application, "copy").into_iter().enumerate() {
            let clicked = application.dispatch(Event::Click { target: copy });
            assert_eq!(clicked, sides[side], "{sides:?}, a click on side {side}");
            let key = KeyCode::Character('c');
            let pressed = application.handle_shortcut(WindowId::PRIMARY, key, ctrl, Some(copy));
            assert_eq!(pressed, sides[side], "{sides:?}, the shortcut on side {side}");
        }
    }
}

/// Counts the menu choices it hears.
struct Chosen(u32);

impl Component for Chosen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("chosen", self.0.to_string())
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::MenuAction { .. }) {
            self.0 += 1;
        }
    }
}

// L3-F12: a click that was under way chose an item that was disabled.
#[test]
fn a_disabled_menu_item_is_not_heard() {
    let menu = MenuBar::new([
        MenuItem::action("help", "Help").enabled(false),
        MenuItem::submenu(
            "file",
            "File",
            [
                MenuItem::action("open", "Open"),
                MenuItem::action("delete", "Delete").enabled(false),
                MenuItem::submenu("export", "Export", [MenuItem::action("pdf", "PDF")])
                    .enabled(false),
            ],
        ),
    ]);
    let window = Window::new("Files", Size::new(300, 200)).with_menu(menu);
    let mut application = Application::new(Chosen::new(()), window);
    let mut choose = |item: &str| {
        let item = NodeId::from_key(item);
        application.dispatch(Event::MenuAction { window: WindowId::PRIMARY, item });
        saves(&application)
    };
    assert_eq!(choose("open"), "1");
    for refused in ["help", "delete", "pdf"] {
        assert_eq!(choose(refused), "1", "{refused}");
    }
    assert_eq!(choose("open"), "2");
}

// The item is disabled in this one place: the command still runs from another.
#[test]
fn a_disabled_menu_item_does_not_run_its_command() {
    let menu = MenuBar::new([MenuItem::submenu(
        "edit",
        "Edit",
        [
            MenuItem::command("edit-copy", "Copy", COPY).enabled(false),
            MenuItem::command("edit-copy-too", "Copy", COPY),
        ],
    )]);
    let window = Window::new("Pane", Size::new(300, 200)).with_menu(menu);
    let mut application = Application::new(Pane::new(()), window);
    for (item, copied) in [("edit-copy", "0"), ("edit-copy-too", "1"), ("edit-copy", "1")] {
        let id = NodeId::from_key(item);
        application.dispatch(Event::MenuAction { window: WindowId::PRIMARY, item: id });
        assert_eq!(copies(&application), [copied], "{item}");
    }
}

const CLOSE: CommandId = CommandId::new("test.close");
const ESCAPE: Shortcut = Shortcut::new(
    KeyCode::Escape,
    KeyModifiers { shift: false, ctrl: false, alt: false, meta: false },
);

/// How a question stands in its [`Asks`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Asked {
    /// How the question's own button of Close is shown; `None`: it has none.
    button: Option<Shown>,
    /// Whether the parent's declaration of Close is disabled.
    disabled: bool,
    /// Whether nobody declares Close.
    undeclared: bool,
    /// How the parent's own button of Close is shown, if it has one.
    beside: Option<Shown>,
    /// Whether the parent gives its Delete the same key.
    contested: bool,
}

fn close_button(key: &str, shown: Shown) -> Node {
    let button = Node::button(key, "Close").with_command(CLOSE);
    button.disabled(shown == Shown::Disabled).hidden(shown == Shown::Hidden)
}

/// Gives Close a key without declaring it, as a dialog does its Cancel.
struct Question(Option<Shown>);

impl Component for Question {
    type Props = Option<Shown>;
    type Message = ();
    fn new(button: Option<Shown>) -> Self {
        Self(button)
    }
    fn props(&self) -> &Option<Shown> {
        &self.0
    }
    fn set_props(&mut self, button: Option<Shown>) {
        self.0 = button;
    }
    fn view(&self) -> Node {
        let button = self.0.map(|shown| close_button("no", shown));
        let mut inside = vec![Node::text_input("why", "")];
        inside.extend(button);
        Node::column("question", inside)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(CLOSE, ESCAPE);
        self.view()
    }
}

/// Performs Close and Delete, and shows which it was asked for.
struct Asks(Asked, String);

impl Component for Asks {
    type Props = Asked;
    type Message = ();
    fn new(asked: Asked) -> Self {
        Self(asked, String::new())
    }
    fn props(&self) -> &Asked {
        &self.0
    }
    fn set_props(&mut self, asked: Asked) {
        self.0 = asked;
    }
    fn view(&self) -> Node {
        Node::column("asks", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.1.push_str(if id == CLOSE { "close " } else { "delete " });
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.0.contested {
            context.command(Command::new(DELETE, "Delete").shortcut(ESCAPE));
        }
        if !self.0.undeclared {
            context.command(Command::new(CLOSE, "Close").enabled(!self.0.disabled));
        }
        let question = context.child_with_props::<Question, _>("q", self.0.button, Question::new);
        let mut inside =
            vec![Node::text_input("name", ""), Node::label("ran", self.1.clone()), question];
        inside.extend(self.0.beside.map(|shown| close_button("close", shown)));
        Node::column("asks", inside)
    }
}

/// What the parent heard of Escape pressed in the field `focused`.
fn escape(asked: Asked, focused: Option<&str>) -> String {
    let mut application = Application::new(Asks::new(asked), window());
    let focused = focused.map(|key| in_each_pane(&application, key)[0]);
    let none = KeyModifiers::default();
    let handled = application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, focused);
    let heard = copies(&application)[0].trim().to_owned();
    assert_eq!(handled, !heard.is_empty(), "{asked:?}, the focus in {focused:?}");
    heard
}

// A component that shows a control for another's command could give it a key
// only by declaring it, and so kept the command from who performs it.
#[test]
fn a_key_a_component_gives_anothers_command_reaches_who_performs_it() {
    let usable = Asked { button: Some(Shown::Usable), ..Asked::default() };
    let of = |button| Asked { button: Some(button), ..usable };
    let cases = [
        (usable, "close"),
        // It does what the button does, and no more.
        (of(Shown::Disabled), ""),
        (of(Shown::Hidden), ""),
        (Asked { beside: Some(Shown::Usable), ..of(Shown::Hidden) }, ""),
        (Asked { disabled: true, ..usable }, ""),
        (Asked { undeclared: true, ..usable }, ""),
        // With no button of its own, any that invokes the declaration says so.
        (Asked { button: None, ..usable }, "close"),
        (Asked { button: None, beside: Some(Shown::Usable), ..usable }, "close"),
        (Asked { button: None, beside: Some(Shown::Disabled), ..usable }, ""),
        // With no button at all, the declaration alone says so.
        (Asked { button: None, disabled: true, ..usable }, ""),
    ];
    for (asked, heard) in cases {
        for focused in [Some("why"), Some("name"), None] {
            assert_eq!(escape(asked, focused), heard, "{asked:?}, the focus in {focused:?}");
        }
        // What a Live client is told that a key can invoke.
        let tree = ComponentTree::new(Asks::new(asked));
        let known = if heard.is_empty() { &[][..] } else { &[ESCAPE] };
        assert_eq!(tree.shortcuts(), known, "{asked:?}");
    }
}

#[test]
fn of_two_that_take_a_key_the_nearer_to_the_focus_does() {
    let usable = Asked { button: Some(Shown::Usable), contested: true, ..Asked::default() };
    for (asked, focused, heard) in [
        (usable, Some("why"), "close"),
        (usable, Some("name"), "delete"),
        (usable, None, "delete"),
        (Asked { button: Some(Shown::Disabled), ..usable }, Some("why"), "delete"),
    ] {
        assert_eq!(escape(asked, focused), heard, "{asked:?}, the focus in {focused:?}");
    }
}

#[test]
fn with_no_focus_the_first_in_tree_order_that_gives_a_key_answers() {
    /// Eight questions side by side, each asked by a parent of its own.
    struct Many;
    impl Component for Many {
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
            Node::row("many", [])
        }
        fn update(&mut self, _: Event) {}
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let asked = Asked { button: Some(Shown::Usable), ..Asked::default() };
            let each = (0..8).map(|index| {
                context.child_with_props::<Asks, _>(format!("asks-{index}"), asked, Asks::new)
            });
            Node::row("many", each.collect::<Vec<_>>())
        }
    }
    let mut application = Application::new(Many::new(()), window());
    let none = KeyModifiers::default();
    assert!(application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, None));
    assert_eq!(copies(&application), ["close ", "", "", "", "", "", "", ""]);
    let fifth = in_each_pane(&application, "why")[4];
    assert!(application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, Some(fifth)));
    assert_eq!(copies(&application), ["close ", "", "", "", "close ", "", "", ""]);
}

#[test]
fn a_key_given_in_one_render_is_gone_with_the_component() {
    /// Asks until it is closed.
    struct Once(bool);
    impl Component for Once {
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
            Node::column("once", [])
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Command { id } if id == CLOSE) {
                self.0 = false;
            }
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            context.command(Command::new(CLOSE, "Close"));
            let question = self.0.then(|| {
                context.child_with_props::<Question, _>("q", Some(Shown::Usable), Question::new)
            });
            Node::column("once", question)
        }
    }
    let mut tree = ComponentTree::new(Once::new(()));
    let none = KeyModifiers::default();
    assert!(tree.handle_shortcut(KeyCode::Escape, none, None));
    assert!(!tree.handle_shortcut(KeyCode::Escape, none, None), "the question is gone");
    assert_eq!(tree.shortcuts(), []);
}

/// One of two dialogs: the command it gives Escape, and whether a [`Picker`]
/// is in it.
struct Over((CommandId, bool));

/// Declares Escape for itself, as an open list does.
struct Picker(u32);

impl Component for Picker {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("picker", [])
    }
    fn update(&mut self, _: Event) {
        self.0 += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(DELETE, "Pick nothing").shortcut(ESCAPE));
        Node::column(
            "picker",
            [Node::text_input("pick", ""), Node::label("picked", format!("{} picked", self.0))],
        )
    }
}

impl Component for Over {
    type Props = (CommandId, bool);
    type Message = ();
    fn new(props: (CommandId, bool)) -> Self {
        Self(props)
    }
    fn props(&self) -> &(CommandId, bool) {
        &self.0
    }
    fn set_props(&mut self, props: (CommandId, bool)) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        Node::column("over", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (close, picks) = self.0;
        context.bind_shortcut(close, ESCAPE);
        let picker = picks.then(|| context.child_with_props::<Picker, _>("p", (), Picker::new));
        let field = Node::text_input(close.name(), "");
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Over");
        Node::column("over", std::iter::once(field).chain(picker)).with_accessibility(info)
    }
}

const LOWER: CommandId = CommandId::new("test.lower");
const UPPER: CommandId = CommandId::new("test.upper");

/// A page with one dialog open over another, and a key of its own.
struct Stacked(Vec<CommandId>, String);

impl Component for Stacked {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(vec![LOWER, UPPER], String::new())
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.0.retain(|open| *open != id);
            self.1.push_str(id.name());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(CLOSE, "Close the page").shortcut(ESCAPE));
        context.command(Command::new(LOWER, "Close the lower"));
        context.command(Command::new(UPPER, "Close the upper"));
        let heard = [Node::label("heard", self.1.clone()), Node::text_input("name", "")];
        let open = self.0.iter().map(|id| {
            context.child_with_props::<Over, _>(id.name(), (*id, *id == UPPER), Over::new)
        });
        Node::column("page", heard.into_iter().chain(open).collect::<Vec<_>>())
    }
}

// Nothing takes the focus into a dialog that opens, so the key is pressed
// where the person was: in the page, or in the dialog under it.
#[test]
fn escape_closes_the_dialog_on_top_and_no_other() {
    for focused in [None, Some("name"), Some("test.lower"), Some("test.upper")] {
        let mut application = Application::new(Stacked::new(()), window());
        let press = |application: &mut Application| {
            let at = focused.and_then(|key| in_each_pane(application, key).first().copied());
            let none = KeyModifiers::default();
            assert!(application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, at));
            copies(application)[0].clone()
        };
        let mut heard = String::new();
        for next in ["test.upper", "test.lower", "test.close"] {
            heard.push_str(next);
            assert_eq!(press(&mut application), heard, "the focus in {focused:?}");
        }
    }
    // What is in the dialog, and nearer the focus, comes before it.
    let mut application = Application::new(Stacked::new(()), window());
    let pick = in_each_pane(&application, "pick")[0];
    let none = KeyModifiers::default();
    assert!(application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, Some(pick)));
    assert_eq!(copies(&application), ["", "1 picked"]);
}

/// What an open dialog does with Escape.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Layer {
    /// Gives it to a command that another performs.
    Gives(CommandId),
    /// Declares it for a command of its own.
    Takes,
    /// Declares a command of its own, and gives it the key as well.
    Keeps,
    /// Nothing.
    Leaves,
}
use Layer::{Gives, Keeps, Leaves, Takes};

/// A dialog, with what it was given to show in it.
struct Layered((Layer, Vec<Node>), u32);

impl Component for Layered {
    type Props = (Layer, Vec<Node>);
    type Message = ();
    fn new(props: (Layer, Vec<Node>)) -> Self {
        Self(props, 0)
    }
    fn props(&self) -> &(Layer, Vec<Node>) {
        &self.0
    }
    fn set_props(&mut self, props: (Layer, Vec<Node>)) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Layer");
        let own = [Node::text_input("in", ""), Node::label("own", format!("{} own", self.1))];
        Node::column("layer", own.into_iter().chain(self.0.1.iter().cloned()))
            .with_accessibility(info)
    }
    fn update(&mut self, event: Event) {
        self.1 += u32::from(matches!(event, Event::Command { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        match self.0.0 {
            Gives(id) => context.bind_shortcut(id, ESCAPE),
            Takes => context.command(Command::new(DELETE, "Leave").shortcut(ESCAPE)),
            Keeps => {
                context.command(Command::new(DELETE, "Leave"));
                context.bind_shortcut(DELETE, ESCAPE);
            }
            Leaves => {}
        }
        self.view()
    }
}

/// A page with dialogs, each over those before it.
struct Layers {
    /// Each dialog, and whether it is on a screen that is hidden.
    open: Vec<(Layer, bool)>,
    /// The commands the page performs, and whether each is enabled.
    performs: Vec<(CommandId, bool)>,
    /// Whether it has a command of its own for Escape.
    own: bool,
    /// Whether it gives the last dialog a [`Picker`] and a [`Question`] of its
    /// own to show.
    gives: bool,
    heard: String,
}

impl Component for Layers {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let (open, performs) = (Vec::new(), vec![(LOWER, true), (UPPER, true)]);
        Self { open, performs, own: false, gives: false, heard: String::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.heard.push_str(id.name());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.own {
            context.command(Command::new(CLOSE, "Close the page").shortcut(ESCAPE));
        }
        for (id, enabled) in &self.performs {
            context.command(Command::new(*id, "Close a dialog").enabled(*enabled));
        }
        let mut page = vec![Node::text_input("name", ""), Node::label("heard", self.heard.clone())];
        for (index, (layer, hidden)) in self.open.iter().enumerate() {
            let mut given = Vec::new();
            if self.gives && index + 1 == self.open.len() {
                given.push(context.child_with_props::<Picker, _>("p", (), Picker::new));
                given.push(context.child_with_props::<Question, _>("q", None, Question::new));
            }
            let props = (*layer, given);
            let key = format!("layer-{index}");
            let dialog = context.child_with_props::<Layered, _>(key.clone(), props, Layered::new);
            page.push(Node::column(format!("screen-{key}"), [dialog]).hidden(*hidden));
        }
        Node::column("page", page)
    }
}

/// Presses Escape with the focus nowhere, in the page, in the field of each
/// dialog and in what it was given: whether the key was taken, and what it did.
fn at_each(page: impl Fn() -> Layers) -> Vec<(String, (bool, String))> {
    let press = |field: Option<(&str, usize)>| {
        let mut application = Application::new(page(), window());
        let at = field.map(|(key, index)| in_each_pane(&application, key)[index]);
        let none = KeyModifiers::default();
        let taken = application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, at);
        let did = copies(&application).into_iter().filter(|text| !text.starts_with("0 "));
        (format!("the focus in {field:?}"), (taken, did.collect::<String>()))
    };
    let mut fields = vec![None, Some(("name", 0))];
    fields.extend((0..page().open.len()).map(|index| Some(("in", index))));
    if page().gives {
        fields.extend([Some(("pick", 0)), Some(("why", 0))]);
    }
    let came = fields.into_iter().map(press).collect::<Vec<_>>();
    // What a Live client is told is what a press can do somewhere.
    let known = ComponentTree::new(page()).shortcuts().contains(&ESCAPE);
    assert_eq!(known, came.iter().any(|(_, (_, did))| !did.is_empty()), "{came:?}");
    came
}

// Review of unit A, 1: with a Cancel that could not be used on top, Escape
// cancelled the dialog under it.
#[test]
fn no_dialog_under_the_one_on_top_answers_for_it() {
    // Whether the upper one's command is declared, and enabled; whether the
    // page has Escape itself; what comes of it.
    for (upper, own, did) in [
        (Some(true), true, "test.upper"),
        (Some(false), true, ""),
        (Some(false), false, ""),
        (None, true, ""),
        (None, false, ""),
    ] {
        let mut performs = vec![(LOWER, true)];
        performs.extend(upper.map(|enabled| (UPPER, enabled)));
        let page = || Layers {
            open: vec![(Gives(LOWER), false), (Gives(UPPER), false)],
            performs: performs.clone(),
            own,
            ..Layers::new(())
        };
        for (place, came) in at_each(page) {
            // The key of a command that nobody declares is an ordinary key, of
            // what has the focus in the upper one.
            let taken = upper.is_some() || !place.contains("(\"in\", 1)");
            assert_eq!(came, (taken, did.to_owned()), "{upper:?}, {own}, {place}");
        }
    }
}

// Review of unit A, 2: a dialog that gives nobody the key was not seen, and
// the one under it was taken for the one on top.
#[test]
fn a_dialog_that_gives_nobody_a_key_is_still_over_the_others() {
    // Second pass, C2: the page's own command answered under the dialog.
    let left = [(true, ""), (true, ""), (true, ""), (false, "")];
    for (upper, own, wanted) in [
        (Takes, true, [(true, "1 own"); 4]),
        (Takes, false, [(true, "1 own"); 4]),
        (Leaves, true, left),
        (Leaves, false, left),
    ] {
        let layers = || vec![(Gives(LOWER), false), (upper, false)];
        let came = at_each(|| Layers { open: layers(), own, ..Layers::new(()) });
        let did = came.iter().map(|(_, (taken, did))| (*taken, did.as_str())).collect::<Vec<_>>();
        assert_eq!(did, wanted, "{upper:?}, {own}: {came:?}");
    }
}

#[test]
fn a_dialog_has_a_key_everywhere_by_giving_it_to_a_command_of_its_own() {
    let open = || vec![(Gives(LOWER), false), (Keeps, false)];
    for (place, came) in at_each(|| Layers { open: open(), own: true, ..Layers::new(()) }) {
        assert_eq!(came, (true, "1 own".to_owned()), "{place}");
    }
}

// Review of unit A, 3: a dialog on a screen that is hidden counted as open.
#[test]
fn a_dialog_that_is_hidden_answers_no_key() {
    for (layers, own, taken, did) in [
        (vec![(Gives(LOWER), false), (Gives(UPPER), true)], true, true, "test.lower"),
        (vec![(Gives(UPPER), true)], true, true, "test.close"),
        (vec![(Gives(UPPER), true)], false, false, ""),
    ] {
        for (place, came) in at_each(|| Layers { open: layers.clone(), own, ..Layers::new(()) }) {
            assert_eq!(came, (taken, did.to_owned()), "{layers:?}, {own}, {place}");
        }
    }
}

// What a page gives a dialog to show is in the dialog, though it is the
// page's: what takes the key there is nearer the focus than the dialog.
#[test]
fn what_a_dialog_was_given_to_show_takes_a_key_before_it() {
    for enabled in [true, false] {
        let page = || Layers {
            open: vec![(Gives(LOWER), false)],
            performs: vec![(LOWER, enabled), (CLOSE, true)],
            gives: true,
            ..Layers::new(())
        };
        let lower = if enabled { "test.lower" } else { "" };
        let did = at_each(page).into_iter().map(|(_, (taken, did))| (taken, did));
        let wanted =
            [lower, lower, lower, "1 picked", "test.close"].map(|did| (true, did.to_owned()));
        assert_eq!(did.collect::<Vec<_>>(), wanted, "enabled: {enabled}");
    }
}

/// A component without a node of its own: what it gives is another's output.
#[derive(Clone, PartialEq)]
enum Wrap {
    /// Gives [`UPPER`] Escape, around a dialog it was handed.
    Handed(Box<Node>),
    /// The same, around a dialog that it makes.
    Makes,
    /// Takes Escape itself, around the next that it makes.
    Takes,
    /// A field, which has a node of its own.
    Field,
}

struct Wrapper(Wrap);

thread_local! {
    static WRAPPER_HEARD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

impl Component for Wrapper {
    type Props = Wrap;
    type Message = ();
    fn new(wrap: Wrap) -> Self {
        Self(wrap)
    }
    fn props(&self) -> &Wrap {
        &self.0
    }
    fn set_props(&mut self, wrap: Wrap) {
        self.0 = wrap;
    }
    fn view(&self) -> Node {
        Node::column("none", [])
    }
    fn update(&mut self, _: Event) {
        WRAPPER_HEARD.set(WRAPPER_HEARD.get() + 1);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let leaves = |given| (Leaves, given);
        match &self.0 {
            Wrap::Handed(dialog) => {
                context.bind_shortcut(UPPER, ESCAPE);
                Node::clone(dialog)
            }
            Wrap::Makes => {
                context.bind_shortcut(UPPER, ESCAPE);
                context.child_with_props::<Layered, _>("made", leaves(Vec::new()), Layered::new)
            }
            Wrap::Takes => {
                context.command(Command::new(DELETE, "Leave").shortcut(ESCAPE));
                context.child_with_props::<Self, _>("field", Wrap::Field, Self::new)
            }
            Wrap::Field => Node::text_input("why", ""),
        }
    }
}

/// A page with a key of its own and a dialog, in or around a [`Wrapper`].
struct Wrapped(&'static str, String);

impl Component for Wrapped {
    type Props = &'static str;
    type Message = ();
    fn new(how: &'static str) -> Self {
        Self(how, String::new())
    }
    fn props(&self) -> &&'static str {
        &self.0
    }
    fn set_props(&mut self, how: &'static str) {
        self.0 = how;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.1.push_str(id.name());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(CLOSE, "Close the page").shortcut(ESCAPE));
        let usable = self.0 != "disabled";
        context.command(Command::new(UPPER, "Close the dialog").enabled(usable));
        context.command(Command::new(LOWER, "Close what is in it"));
        let mut wrapper =
            |wrap| context.child_with_props::<Wrapper, _>("wrapper", wrap, Wrapper::new);
        let dialog = match self.0 {
            "makes" => wrapper(Wrap::Makes),
            "takes" => {
                let given = vec![wrapper(Wrap::Takes)];
                let props = (Gives(UPPER), given);
                context.child_with_props::<Layered, _>("dialog", props, Layered::new)
            }
            _ => {
                let gives = if self.0 == "both" { Gives(LOWER) } else { Leaves };
                let props = (gives, Vec::new());
                let dialog = context.child_with_props::<Layered, _>("dialog", props, Layered::new);
                context.child_with_props::<Wrapper, _>(
                    "wrapper",
                    Wrap::Handed(Box::new(dialog)),
                    Wrapper::new,
                )
            }
        };
        let own = [Node::label("heard", self.1.clone()), Node::text_input("name", "")];
        Node::column("page", own.into_iter().chain([dialog]))
    }
}

// Asked by the author of `core-parent-set`: a component that gives another's
// output as its own has no place recorded, and so was in no dialog.
#[test]
fn a_component_without_a_node_of_its_own_is_where_its_output_is() {
    let mut wrong = Vec::new();
    for (how, at, wanted) in [
        ("handed", None, "test.upper"),
        ("handed", Some("name"), "test.upper"),
        ("handed", Some("in"), "test.upper"),
        // Of two that give the key, the one around the other.
        ("both", None, "test.upper"),
        ("both", Some("in"), "test.lower"),
        ("makes", None, "test.upper"),
        ("makes", Some("name"), "test.upper"),
        ("makes", Some("in"), "test.upper"),
        ("takes", None, "test.upper"),
        ("takes", Some("in"), "test.upper"),
        ("takes", Some("why"), "the wrapper"),
    ] {
        WRAPPER_HEARD.set(0);
        let mut application = Application::new(Wrapped::new(how), window());
        let focused = at.map(|key| in_each_pane(&application, key)[0]);
        let none = KeyModifiers::default();
        application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, focused);
        let mut heard = copies(&application)[0].clone();
        if WRAPPER_HEARD.get() > 0 {
            heard.push_str("the wrapper");
        }
        if heard != wanted {
            wrong.push(format!("{how}, the focus in {at:?}: {heard:?} and not {wanted:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// The page behind does not get the key of what cannot be used now, and a host
// that has to know its keys before a press is told of this one.
#[test]
fn a_dialog_that_was_handed_to_who_gives_it_a_key_keeps_the_key_while_it_is_disabled() {
    for at in [None, Some("name"), Some("in")] {
        let mut application = Application::new(Wrapped::new("disabled"), window());
        let focused = at.map(|key| in_each_pane(&application, key)[0]);
        let none = KeyModifiers::default();
        let taken = application.handle_shortcut(WindowId::PRIMARY, KeyCode::Escape, none, focused);
        assert_eq!((taken, copies(&application)[0].as_str()), (true, ""), "the focus in {at:?}");
    }
    let tree = ComponentTree::new(Wrapped::new("disabled"));
    assert_eq!((tree.given_shortcuts(), tree.shortcuts()), (vec![ESCAPE], Vec::new()));
}

const YES: CommandId = CommandId::new("test.yes");
const NO: CommandId = CommandId::new("test.no");

/// How a [`Sheet`] stands on its [`Desk`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sheets {
    /// What the person can be at in it, by its name in [`control`].
    at: &'static str,
    /// How its buttons are shown.
    buttons: Shown,
    /// Whether the desk's Yes and No are enabled.
    enabled: bool,
}

const SHEET: Sheets = Sheets { at: "field", buttons: Shown::Usable, enabled: true };

fn control(name: &str) -> Node {
    let of = || ["One", "Two"];
    match name {
        "button" => Node::button(name, "Help"),
        "link" => Node::link(name, "Help"),
        "select" => Node::select(name, of(), None),
        "list" => Node::list_box(name, of(), None),
        "tabs" => Node::tab_bar(name, of(), 0, LayoutStyle::new()),
        "date" => CalendarDate::new(2026, 12, 28)
            .map_or_else(|| panic!("a day"), |day| Node::date_picker(name, day)),
        "lines" => Node::multiline_text(name, ""),
        "terms" => {
            let terms = Node::multiline_text(name, "");
            let info = terms.accessibility().clone().read_only(true);
            terms.with_accessibility(info)
        }
        "canvas" => Node::canvas(name, DrawList::new(), LayoutStyle::new()),
        "combo" => {
            let info = AccessibilityInfo::new(AccessibilityRole::ComboBox).name("Fruit");
            Node::text_input(name, "").with_accessibility(info)
        }
        "check" => Node::checkbox(name, "All", false),
        "switch" => Node::toggle(name, "All", false),
        "radio" => Node::radio(name, "All", false),
        "slider" => Node::slider(name, 1, 0, 9),
        "number" => Node::spinner(name, 1, 0, 9),
        _ => Node::text_input(name, ""),
    }
}

/// A dialog that gives another's Yes and No the keys Enter and Escape.
struct Sheet(Sheets);

impl Component for Sheet {
    type Props = Sheets;
    type Message = ();
    fn new(sheet: Sheets) -> Self {
        Self(sheet)
    }
    fn props(&self) -> &Sheets {
        &self.0
    }
    fn set_props(&mut self, sheet: Sheets) {
        self.0 = sheet;
    }
    fn view(&self) -> Node {
        let button = |key: &str, id| {
            let button = Node::button(key, key).with_command(id);
            let shown = self.0.buttons;
            button.disabled(shown == Shown::Disabled).hidden(shown == Shown::Hidden)
        };
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Sheet");
        Node::column("sheet", [control(self.0.at), button("yes", YES), button("no", NO)])
            .with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(YES, Shortcut::ENTER);
        context.bind_shortcut(NO, ESCAPE);
        self.view()
    }
}

/// Performs Yes and No, and has commands of its own for the same two keys.
struct Desk(Sheets, String);

impl Component for Desk {
    type Props = Sheets;
    type Message = ();
    fn new(sheet: Sheets) -> Self {
        Self(sheet, String::new())
    }
    fn props(&self) -> &Sheets {
        &self.0
    }
    fn set_props(&mut self, sheet: Sheets) {
        self.0 = sheet;
    }
    fn view(&self) -> Node {
        Node::column("desk", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.1.push_str(id.name());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(SAVE, "Save").shortcut(Shortcut::ENTER));
        context.command(Command::new(CLOSE, "Close").shortcut(ESCAPE));
        context.command(Command::new(YES, "Yes").enabled(self.0.enabled));
        context.command(Command::new(NO, "No").enabled(self.0.enabled));
        let sheet = context.child_with_props::<Sheet, _>("s", self.0, Sheet::new);
        let ran = Node::label("ran", self.1.clone());
        Node::column(
            "desk",
            [Node::text_input("name", ""), Node::button("open", "Open"), ran, sheet],
        )
    }
}

/// Whether `key` was taken at the control `focused`, pressed or `repeated`,
/// and what the desk heard of it.
fn answer(sheet: Sheets, key: KeyCode, focused: Option<&str>, repeated: bool) -> (bool, String) {
    let mut application = Application::new(Desk::new(sheet), window());
    let focused = focused.map(|key| in_each_pane(&application, key)[0]);
    let none = KeyModifiers::default();
    let taken = if repeated {
        application.repeat_shortcut(WindowId::PRIMARY, key, none, focused)
    } else {
        application.handle_shortcut(WindowId::PRIMARY, key, none, focused)
    };
    (taken, copies(&application)[0].clone())
}

// Finding 9: Enter in a dialog did nothing, but on the button with the focus.
#[test]
fn enter_confirms_a_dialog_but_where_a_control_in_it_answers_enter() {
    for at in ["field", "check", "switch", "radio", "slider", "number", "terms"] {
        let sheet = Sheets { at, ..SHEET };
        let heard = answer(sheet, KeyCode::Enter, Some(at), false);
        assert_eq!(heard, (true, "test.yes".into()), "at a {at}");
    }
    let buttons = ["button", "link", "select", "list", "tabs", "date"];
    for (at, once) in buttons.map(|at| (at, true)).into_iter().chain([
        ("lines", false),
        ("canvas", false),
        ("combo", false),
    ]) {
        let sheet = Sheets { at, ..SHEET };
        let kept = answer(sheet, KeyCode::Enter, Some(at), false);
        assert_eq!(kept, (false, String::new()), "the key of the {at}");
        // Held on, it writes another line, but presses no button again.
        let held = answer(sheet, KeyCode::Enter, Some(at), true);
        assert_eq!(held, (once, String::new()), "held on, at the {at}");
        // Only Enter is the control's.
        let escape = answer(sheet, KeyCode::Escape, Some(at), false);
        assert_eq!(escape, (true, "test.no".into()), "at the {at}");
    }
    // Nor does Cancel with the focus on it confirm; one in the page under the
    // dialog cannot be used, and has no Enter of its own.
    assert_eq!(answer(SHEET, KeyCode::Enter, Some("no"), false), (false, String::new()));
    for focused in [Some("open"), Some("name"), None] {
        let heard = answer(SHEET, KeyCode::Enter, focused, false);
        assert_eq!(heard, (true, "test.yes".into()), "the focus in {focused:?}");
    }
}

// The Enter that opened a dialog, still held down, is not its answer.
#[test]
fn a_key_that_is_held_down_answers_no_dialog() {
    for focused in [Some("field"), Some("open"), Some("name"), None] {
        for key in [KeyCode::Enter, KeyCode::Escape] {
            let heard = answer(SHEET, key, focused, true);
            assert_eq!(heard, (true, String::new()), "{key:?} with the focus in {focused:?}");
        }
    }
    // Nor does an Enter that sends, whoever declares it, send twice.
    let mut application = Application::new(Undoes::new(()), window());
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    for (key, count) in [(KeyCode::Enter, "1"), (KeyCode::Space, "2")] {
        assert!(application.handle_shortcut(WindowId::PRIMARY, key, ctrl, None));
        for _ in 0..3 {
            assert!(application.repeat_shortcut(WindowId::PRIMARY, key, ctrl, None), "taken");
        }
        assert_eq!(copies(&application), [count], "{key:?}");
    }
    // A command's own shortcut repeats, as an undo does.
    let mut application = Application::new(Undoes::new(()), window());
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    for _ in 0..2 {
        let undo = KeyCode::Character('z');
        assert!(application.repeat_shortcut(WindowId::PRIMARY, undo, ctrl, None));
    }
    assert_eq!(copies(&application), ["2"]);
}

/// Counts the undos, and what Ctrl+Enter and Ctrl+Space send.
struct Undoes(u32);

impl Component for Undoes {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("undone", self.0.to_string())
    }
    fn update(&mut self, event: Event) {
        self.0 += u32::from(matches!(event, Event::Command { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let undo = Shortcut::ctrl(KeyCode::Character('z'));
        context.command(Command::new(SAVE, "Undo").shortcut(undo));
        for (id, key) in [(YES, KeyCode::Enter), (NO, KeyCode::Space)] {
            context.command(Command::new(id, "Send").shortcut(Shortcut::ctrl(key)));
        }
        self.view()
    }
}

// The key of a button that cannot be used now went to the page under it.
#[test]
fn a_dialogs_key_whose_command_is_disabled_reaches_nothing_under_it() {
    let off = [
        Sheets { enabled: false, ..SHEET },
        Sheets { buttons: Shown::Disabled, ..SHEET },
        Sheets { buttons: Shown::Hidden, ..SHEET },
    ];
    for sheet in off {
        for focused in [Some("field"), Some("open"), Some("name"), None] {
            for key in [KeyCode::Enter, KeyCode::Escape] {
                let heard = answer(sheet, key, focused, false);
                assert_eq!(heard, (true, String::new()), "{key:?}, {sheet:?}, at {focused:?}");
            }
        }
        // A Live client is told to keep them from the page, too.
        let tree = ComponentTree::new(Desk::new(sheet));
        assert_eq!(tree.given_shortcuts(), [Shortcut::ENTER, ESCAPE], "{sheet:?}");
    }
}

/// A dialog that confirms with Enter, and shows what it was given.
struct Frame(Vec<Node>);

impl Component for Frame {
    type Props = Vec<Node>;
    type Message = ();
    fn new(given: Vec<Node>) -> Self {
        Self(given)
    }
    fn props(&self) -> &Vec<Node> {
        &self.0
    }
    fn set_props(&mut self, given: Vec<Node>) {
        self.0 = given;
    }
    fn view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Frame");
        Node::column("frame", self.0.clone()).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(YES, Shortcut::ENTER);
        self.view()
    }
}

/// Gives a [`Frame`] a component of its own to show, and hears its Yes.
struct Gallery(u32);

impl Component for Gallery {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, event: Event) {
        self.0 += u32::from(matches!(event, Event::Command { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(YES, "Yes"));
        let asks = Some(Shown::Usable);
        let given = vec![context.child_with_props::<Question, _>("q", asks, Question::new)];
        let frame = context.child_with_props::<Frame, _>("f", given, Frame::new);
        Node::column("page", [Node::label("heard", self.0.to_string()), frame])
    }
}

#[test]
fn a_button_that_a_page_gives_a_dialog_keeps_its_enter() {
    for (at, taken, heard) in [("why", true, "1"), ("no", false, "0")] {
        let mut application = Application::new(Gallery::new(()), window());
        let focused = Some(in_each_pane(&application, at)[0]);
        let none = KeyModifiers::default();
        let came = application.handle_shortcut(WindowId::PRIMARY, KeyCode::Enter, none, focused);
        assert_eq!((came, copies(&application).concat().as_str()), (taken, heard), "at the {at}");
    }
}

#[test]
fn only_the_dialog_on_top_keeps_a_key_from_the_page() {
    for (layers, given) in [
        (vec![(Gives(LOWER), false)], vec![ESCAPE]),
        (vec![(Gives(LOWER), false), (Leaves, false)], vec![]),
        (vec![(Gives(LOWER), true)], vec![]),
    ] {
        let page = Layers { open: layers.clone(), ..Layers::new(()) };
        assert_eq!(ComponentTree::new(page).given_shortcuts(), given, "{layers:?}");
    }
}

/// What a [`Copier`] shows: a button for Copy, or what it was handed, as its
/// own output or in a column.
#[derive(Debug, Clone, PartialEq)]
enum Shows {
    Button,
    Handed(Box<Node>),
    InColumn(Box<Node>),
}

/// Declares Copy where it is told whether it can, and notes its name when it
/// hears it.
#[derive(Debug, Clone, PartialEq)]
struct Copier(&'static str, Option<bool>, Shows);

thread_local! {
    static COPIED: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Component for Copier {
    type Props = Self;
    type Message = ();
    fn new(props: Self) -> Self {
        props
    }
    fn props(&self) -> &Self {
        self
    }
    fn set_props(&mut self, props: Self) {
        *self = props;
    }
    fn view(&self) -> Node {
        match &self.2 {
            Shows::Button => Node::column("own", [Node::button("copy", "Copy").with_command(COPY)]),
            Shows::Handed(node) => Node::clone(node),
            Shows::InColumn(node) => Node::column("own", [Node::clone(node)]),
        }
    }
    fn update(&mut self, _: Event) {
        COPIED.with_borrow_mut(|copied| copied.push(self.0));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if let Some(enabled) = self.1 {
            let shortcut = Shortcut::ctrl(KeyCode::Character('c'));
            context.command(Command::new(COPY, "Copy").shortcut(shortcut).enabled(enabled));
        }
        self.view()
    }
}

/// A card around a button that it was handed, and an editor after it.
struct Cards {
    column: bool,
    /// Whether what the card was handed declares Copy as well.
    given: Option<bool>,
    card: bool,
    editor: bool,
}

impl Component for Cards {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { column: false, given: None, card: true, editor: true }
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
        let mut child = |key, props| context.child_with_props::<Copier, _>(key, props, Copier::new);
        let given = Box::new(child("given", Copier("given", self.given, Shows::Button)));
        let shows = if self.column { Shows::InColumn(given) } else { Shows::Handed(given) };
        let card = child("card", Copier("card", Some(self.card), shows));
        let editor = child("editor", Copier("editor", Some(self.editor), Shows::Button));
        Node::column("page", [card, editor])
    }
}

/// Who copies by a click on the button that the card was handed, by the key and
/// by the menu, with nothing focused: `wanted` each time, whether the card gives
/// what it was handed as its own output or in a column.
fn copies_by_each_route(given: Option<bool>, [card, editor]: [bool; 2], wanted: [&[&str]; 3]) {
    let mut wrong = Vec::new();
    for column in [true, false] {
        let menu = MenuBar::new([MenuItem::submenu(
            "edit",
            "Edit",
            [MenuItem::command("edit-copy", "Copy", COPY)],
        )]);
        let page = Cards { column, given, card, editor };
        let mut application = Application::new(page, window().with_menu(menu));
        let target = in_each_pane(&application, "copy")[0];
        let copied = || COPIED.with_borrow_mut(std::mem::take);
        application.dispatch(Event::Click { target });
        let click = copied();
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        application.handle_shortcut(WindowId::PRIMARY, KeyCode::Character('c'), ctrl, None);
        let key = copied();
        let item = NodeId::from_key("edit-copy");
        application.dispatch(Event::MenuAction { window: WindowId::PRIMARY, item });
        let answers = [click, key, copied()];
        if answers != wanted {
            wrong.push(format!("in a column {column}: {answers:?} and not {wanted:?}"));
        }
    }
    assert!(wrong.is_empty(), "click, key, menu: {}", wrong.join("; "));
}

// Found by 67b0f628: a component that gives another's output as its own came
// after every other that declares the command, wherever it was.
#[test]
fn of_two_that_can_copy_the_first_on_the_page_does() {
    copies_by_each_route(None, [true, true], [&["card"]; 3]);
}

#[test]
fn a_button_is_not_dead_with_a_declaration_further_down() {
    copies_by_each_route(None, [true, false], [&["card"]; 3]);
}

#[test]
fn a_command_that_the_first_cannot_do_is_not_done_by_one_further_down() {
    copies_by_each_route(None, [false, true], [&[]; 3]);
}

/// The button is of what the card was handed, and so is its command; the card
/// is around both.
#[test]
fn what_is_around_a_component_that_declares_the_same_comes_before_it() {
    copies_by_each_route(Some(true), [true, true], [&["given"], &["card"], &["card"]]);
    copies_by_each_route(Some(false), [true, true], [&[], &["card"], &["card"]]);
    copies_by_each_route(Some(true), [false, true], [&["given"], &[], &[]]);
}

/// Who is around whom.
#[derive(Debug, Clone, Copy)]
enum Around {
    /// A page that can copy, around a card: the card is all it shows.
    PageAndCard,
    /// A card around another one, with these keys.
    TwoCards { outer: &'static str, inner: &'static str },
}

/// The components of an [`Around`], each giving what is in it as its own output
/// or in a column.
struct Nested(Around, bool);

impl Component for Nested {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Around::PageAndCard, false)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {
        COPIED.with_borrow_mut(|copied| copied.push("outer"));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if matches!(self.0, Around::PageAndCard) {
            let shortcut = Shortcut::ctrl(KeyCode::Character('c'));
            context.command(Command::new(COPY, "Copy").shortcut(shortcut));
        }
        let mut child = |key, props| context.child_with_props::<Copier, _>(key, props, Copier::new);
        let given = child("given", Copier("given", None, Shows::Button));
        let mut card = |key, name, node| {
            let shows = if self.1 { Shows::InColumn } else { Shows::Handed };
            child(key, Copier(name, Some(true), shows(Box::new(node))))
        };
        match self.0 {
            Around::PageAndCard => card("card", "inner", given),
            Around::TwoCards { outer, inner } => {
                let inner = card(inner, "inner", given);
                Node::column("page", [card(outer, "outer", inner)])
            }
        }
    }
}

// Found by the author of `core-parent-set`: the depth in the component tree
// and the keys said which of them came first.
#[test]
fn the_outer_of_two_at_one_place_comes_first_whatever_their_keys() {
    for around in [
        Around::PageAndCard,
        Around::TwoCards { outer: "b", inner: "a" },
        Around::TwoCards { outer: "a", inner: "b" },
    ] {
        for column in [true, false] {
            let mut application = Application::new(Nested(around, column), window());
            let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
            application.handle_shortcut(WindowId::PRIMARY, KeyCode::Character('c'), ctrl, None);
            let copied = COPIED.with_borrow_mut(std::mem::take);
            assert_eq!(copied, ["outer"], "{around:?}, in a column {column}");
        }
    }
}

/// Where a [`Kiosk`] has the button of its command.
#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    Page,
    Dialog,
    Both,
    /// In a component that is the dialog.
    Handed,
    /// In a component on the page.
    Child,
    Nowhere,
}

/// What shows what it is given, as `role` or as a column.
struct Holder((Option<AccessibilityRole>, Vec<Node>));

impl Component for Holder {
    type Props = (Option<AccessibilityRole>, Vec<Node>);
    type Message = ();
    fn new(given: Self::Props) -> Self {
        Self(given)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, given: Self::Props) {
        self.0 = given;
    }
    fn view(&self) -> Node {
        let (role, given) = &self.0;
        let column = Node::column("sheet", given.clone());
        let named = |role| AccessibilityInfo::new(role).name("Sure?");
        role.map_or(column.clone(), |role| column.with_accessibility(named(role)))
    }
    fn update(&mut self, _: Event) {}
}

/// A page that shows a dialog of its own making, with the commands of both;
/// or, `given` them, one that has Save from what is around it.
struct Kiosk {
    props: (At, bool),
    heard: u32,
}

impl Component for Kiosk {
    type Props = (At, bool);
    type Message = ();
    fn new(props: (At, bool)) -> Self {
        Self { props, heard: 0 }
    }
    fn props(&self) -> &(At, bool) {
        &self.props
    }
    fn set_props(&mut self, props: (At, bool)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, event: Event) {
        self.heard += u32::from(matches!(event, Event::Command { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (at, given) = self.props;
        if given {
            context.bind_shortcut(SAVE, Shortcut::ENTER);
        } else {
            context.command(Command::new(SAVE, "Save").shortcut(Shortcut::ENTER));
        }
        let find = Shortcut::ctrl(KeyCode::Character('f'));
        context.command(Command::new(CLOSE, "Find").shortcut(find));
        let button = |key: &str, shown: bool| {
            let button = Node::button(key, "Save").with_command(SAVE);
            shown.then_some(button)
        };
        let below = button("below", matches!(at, At::Page | At::Both | At::Child));
        let above = button("above", matches!(at, At::Dialog | At::Both | At::Handed));
        let inside = [Node::text_input("in", "")].into_iter().chain(above).collect::<Vec<_>>();
        let dialog = (Some(AccessibilityRole::Dialog), inside);
        let dialog = if at == At::Handed {
            context.child_with_props::<Holder, _>("frame", dialog, Holder::new)
        } else {
            Holder::new(dialog).view()
        };
        let below = below.map(|button| {
            let props = (None, vec![button.clone()]);
            let mut held =
                |props| context.child_with_props::<Holder, _>("held", props, Holder::new);
            if at == At::Child { held(props) } else { button }
        });
        let heard = (!given).then(|| Node::label("heard", self.heard.to_string()));
        let page = [Node::text_input("name", "")].into_iter().chain(heard);
        Node::column("page", page.chain(below).chain([dialog]))
    }
}

/// What is around a [`Kiosk`] and performs its Save.
struct Hall(At, u32);

impl Component for Hall {
    type Props = At;
    type Message = ();
    fn new(at: At) -> Self {
        Self(at, 0)
    }
    fn props(&self) -> &At {
        &self.0
    }
    fn set_props(&mut self, at: At) {
        self.0 = at;
    }
    fn view(&self) -> Node {
        Node::column("hall", [])
    }
    fn update(&mut self, event: Event) {
        self.1 += u32::from(matches!(event, Event::Command { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(SAVE, "Save"));
        let kiosk = context.child_with_props::<Kiosk, _>("kiosk", (self.0, true), Kiosk::new);
        Node::column("hall", [Node::label("heard", self.1.to_string()), kiosk])
    }
}

/// Whether Enter is the page's while its dialog is shown.
const HAS_ENTER: [(At, bool); 6] = [
    (At::Page, false),
    (At::Child, false),
    (At::Dialog, true),
    (At::Both, true),
    (At::Handed, true),
    (At::Nowhere, true),
];

// Second pass, C3: Enter ran the page's command under a dialog that asks.
#[test]
fn a_page_with_a_dialog_of_its_own_has_enter_where_its_button_is() {
    for (at, answers) in HAS_ENTER {
        let known = ComponentTree::new(Kiosk::new((at, false))).shortcuts();
        assert_eq!(known.contains(&Shortcut::ENTER), answers, "{at:?}");
        for focused in [None, Some("name"), Some("in")] {
            let mut application = Application::new(Kiosk::new((at, false)), window());
            // What has the focus in the dialog has the key if nobody takes it.
            let inside = focused == Some("in");
            let focused = focused.map(|key| in_each_pane(&application, key)[0]);
            let mut press = |key, ctrl| {
                let held = KeyModifiers { ctrl, ..KeyModifiers::default() };
                let taken = application.handle_shortcut(WindowId::PRIMARY, key, held, focused);
                (taken, copies(&application).concat())
            };
            let heard = u32::from(answers);
            let enter = press(KeyCode::Enter, false);
            assert_eq!(enter, (answers || !inside, heard.to_string()), "{at:?}, {focused:?}");
            // Any other shortcut goes to the page as before.
            let find = press(KeyCode::Character('f'), true);
            assert_eq!(find, (true, (heard + 1).to_string()), "{at:?}, {focused:?}");
        }
    }
}

// Found in review: not so where the page has the command from above and hands
// its button to the dialog.
#[test]
fn a_page_that_gives_anothers_command_enter_has_it_where_its_button_is() {
    for (at, answers) in HAS_ENTER {
        let known = ComponentTree::new(Hall::new(at)).shortcuts();
        assert_eq!(known.contains(&Shortcut::ENTER), answers, "{at:?}");
        let mut application = Application::new(Hall::new(at), window());
        let none = KeyModifiers::default();
        assert!(application.handle_shortcut(WindowId::PRIMARY, KeyCode::Enter, none, None));
        assert_eq!(copies(&application), [u32::from(answers).to_string()], "{at:?}");
    }
}

/// Dialogs that hear Enter and Escape as keys, each over those before it, and
/// what each heard.
struct Hears(usize, Vec<(KeyCode, Option<NodeId>)>);

impl Component for Hears {
    type Props = usize;
    type Message = ();
    fn new(over: usize) -> Self {
        Self(over, Vec::new())
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, over: usize) {
        self.0 = over;
    }
    fn view(&self) -> Node {
        Node::column("hears", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::KeyDown { target, key, .. } = event {
            self.1.push((key, target));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Sure?");
        let inside = [Node::button("yes", "Yes"), Node::label("heard", format!("{:?}", self.1))];
        let dialog = Node::column("sheet", inside).with_accessibility(info);
        let over = (self.0 > 0)
            .then(|| context.child_with_props::<Hears, _>("over", self.0 - 1, Hears::new));
        let page = [Node::button("below", "Below"), dialog];
        Node::column("hears", page.into_iter().chain(over))
    }
}

// Found in review: a page that closes its dialog at Escape as a key heard it
// only with the focus inside, where nobody puts it as the dialog opens.
#[test]
fn who_shows_the_dialog_on_top_hears_its_keys_from_outside_it() {
    for over in [0, 1] {
        for key in [KeyCode::Escape, KeyCode::Enter] {
            for at in [None, Some("below"), Some("yes")] {
                let mut application = Application::new(Hears::new(over), window());
                // The page's button, or the one in the dialog on top.
                let panes = at.map(|key| in_each_pane(&application, key));
                let focused = panes.map(|panes| panes[if at == Some("yes") { over } else { 0 }]);
                let none = KeyModifiers::default();
                let main = WindowId::PRIMARY;
                let held = application.repeat_shortcut(main, key, none, focused);
                let taken = application.handle_shortcut(main, key, none, focused);
                // What has the focus in the dialog gets it from the host.
                assert_eq!((held, taken), (at != Some("yes"), at != Some("yes")), "{at:?}");
                let heard = copies(&application);
                let once = if taken { format!("[({key:?}, None)]") } else { "[]".to_owned() };
                let mut wanted = vec!["[]".to_owned(); over];
                wanted.push(once);
                assert_eq!(heard, wanted, "{over} over it, {key:?} at {at:?}");
            }
        }
    }
}
