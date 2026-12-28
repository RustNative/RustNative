//! The command model: one declaration, bound by buttons, menus, and
//! shortcuts, routed through the focus chain.

use rustnative_core::{
    Application, Command, CommandId, Component, ComponentContext, Event, KeyCode, KeyModifiers,
    MenuBar, MenuItem, Node, NodeId, Shortcut, Size, Window, WindowId,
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
