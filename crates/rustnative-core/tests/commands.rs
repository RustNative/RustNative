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
