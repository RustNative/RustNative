//! Keys, system back, game controllers, and input methods on a real device
//! (Phase 3): input is injected through the instrumentation, so it arrives
//! the way a person's does.

use std::time::Duration;

use rustnative_core::command::standard::BACK;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, ColumnStyle, Command, Component,
    ComponentContext, Composition, DrawList, EdgeInsets, Event, GamepadButton, GamepadInput,
    GridPlacement, GridStyle, InputInterest, InputRequests, LayoutStyle, Node, NodeId, Overflow,
    Rect, Size, SizeMode, Track, Window, WindowId, keys,
};

use super::harness::{Harness, Instrumentation, java, keep, on_main, with_kept};
use crate::backend::Work;
use crate::jni_host::{Arg, Class, JavaRef, Ret, call};

/// A column that takes text. Android gives nothing without a size the focus.
fn editor(children: impl IntoIterator<Item = Node>) -> Node {
    let layout = LayoutStyle::new().height(SizeMode::Fixed(120));
    Node::column_with_layout("editor", children, layout, ColumnStyle::default()).with_accessibility(
        AccessibilityInfo::new(AccessibilityRole::TextInput).name("Editor").focusable(true),
    )
}

/// The node the backend has the focus in.
fn focused(harness: &Harness) -> Option<NodeId> {
    harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].input.focused)
}

/// Records what input reached it, one line per event.
struct Recorder {
    seen: Vec<String>,
    depth: u32,
    input: Option<InputRequests>,
    /// Whether there is a button to give the focus to.
    other: bool,
    /// Whether the pad and the editor have a size, and hear a press.
    pressed: bool,
}

impl Component for Recorder {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { seen: Vec::new(), depth: 2, input: None, other: false, pressed: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let place = |key: &str, interest: InputInterest| {
            if self.pressed {
                let sized = LayoutStyle::new().height(SizeMode::Fixed(60));
                Node::column_with_layout(key, [], sized, ColumnStyle::default())
                    .with_input(interest.pointer())
            } else {
                Node::column(key, []).with_input(interest)
            }
        };
        let mut children = vec![
            place("pad", InputInterest::new().gamepad()),
            if self.pressed {
                editor([]).with_input(InputInterest::new().pointer())
            } else {
                editor([])
            },
            Node::label("seen", self.seen.join("\n")),
            Node::label("depth", format!("{}", self.depth)),
        ];
        if self.other {
            children.push(Node::button("other", "Other"));
        }
        Node::column("root", children)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(BACK, "Back").enabled(self.depth > 1));
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::KeyDown { key, .. } => self.seen.push(format!("down {key:?}")),
            Event::Command { id } if id == BACK => self.depth -= 1,
            Event::Gamepad {
                input: GamepadInput::Button { button: GamepadButton::South, pressed },
                ..
            } => {
                self.seen.push(format!("south {pressed}"));
            }
            Event::Composition { composition, .. } => {
                if let (Some(input), Composition::Updated { .. }) = (&self.input, &composition) {
                    input.set_caret_area("editor", Rect::new(12, 3, 2, 20));
                }
                self.seen.push(match composition {
                    Composition::Started => "compose".to_owned(),
                    Composition::Updated { text, .. } => format!("composing {text}"),
                    Composition::Committed { text } => format!("committed {text}"),
                    Composition::Cancelled => "cancelled".to_owned(),
                });
            }
            Event::TextInput { text, .. } => self.seen.push(format!("text {text}")),
            Event::PointerDown { .. } => self.seen.push("press".to_owned()),
            _ => {}
        }
    }
}

fn launch() {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Recorder::new(()),
            Window::new("Input", Size::new(360, 400)),
        )));
    });
}

fn seen() -> String {
    on_main(|| with_kept(|harness| harness.text("seen").unwrap_or_default()))
}

pub(super) fn a_key_reaches_the_application(instrumentation: &Instrumentation) {
    let _keys = instrumentation.past_keyboard();
    launch();
    // KEYCODE_A.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asserts on the effect below, not on what the call returns"
    )]
    let _ = call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(29)]);
    instrumentation.wait_for("the key", Duration::from_secs(5), || {
        on_main(|| {
            with_kept(|harness| harness.text("seen").is_some_and(|seen| seen.contains("down")))
        })
    });
    // Tab goes to the next control and is told to neither.
    let before = seen();
    instrumentation.tab(0);
    assert_eq!(seen(), before);
}

/// The commands of [`Asking`]: to confirm, and to cancel.
const ASKED: [rustnative_core::CommandId; 2] =
    [rustnative_core::CommandId::new("input.confirm"), rustnative_core::CommandId::new("input.no")];

/// A dialog in the window, whose confirming command Enter is given to.
struct Dialog;

impl Component for Dialog {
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
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Name it");
        let asked = [
            Node::text_input("name", ""),
            Node::text_input("other", ""),
            Node::button("no", "No").with_command(ASKED[1]),
        ];
        Node::column("naming", asked).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(ASKED[0], rustnative_core::Shortcut::ENTER);
        self.view()
    }
}

/// Shows what the dialog in it was answered.
struct Asking(Vec<&'static str>);

impl Component for Asking {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Vec::new())
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("answers", self.0.join(" "))
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for command in ASKED {
            context.command(Command::new(command, "Answer"));
        }
        let dialog = context.child::<Dialog>("dialog");
        Node::column("root", [dialog, self.view()])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.0.push(if id == ASKED[0] { "yes" } else { "no" });
        }
    }
}

/// Gives the test activity a key going down (0) or up (1), pressed or
/// repeated. What it answers says nothing: a field takes most keys itself.
fn strike(harness: &Harness, action: i32, code: i32, repeat: i32, meta: i32) {
    java(
        Class::Probe,
        "key",
        "(Ldev/rustnative/android/RnActivity;IIII)Z",
        &[
            Arg::Obj(&super::harness::test_activity()),
            Arg::Int(action),
            Arg::Int(code),
            Arg::Int(repeat),
            Arg::Int(meta),
        ],
    );
    harness.pump();
}

/// `KEYCODE_ENTER`.
const ENTER: i32 = 66;

/// A field of several lines, and a command with a shortcut of its own.
struct Sending(u32);

impl Component for Sending {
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
        let sent = Node::label("sent", self.0.to_string());
        Node::column("root", [Node::multiline_text("note", "Hello"), sent])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let send = rustnative_core::Shortcut::ctrl(rustnative_core::KeyCode::Enter);
        context.command(Command::new(ASKED[0], "Send").shortcut(send));
        self.view()
    }
    fn update(&mut self, event: Event) {
        self.0 += u32::from(matches!(event, Event::Command { .. }));
    }
}

// Held a little too long, it would send again and again.
pub(super) fn a_shortcut_that_is_held_down_runs_once(instrumentation: &Instrumentation) {
    let _keys = instrumentation.touch_mode(false);
    on_main(|| {
        let window = Window::new("Sending", Size::new(360, 400));
        keep(Harness::launch(Application::new(Sending::new(()), window)));
        with_kept(|harness| {
            let note = harness.expect("note");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&note)]);
            harness.pump();
            // Ctrl may be up before Enter is.
            for (sent, held) in [("1", 0x1000), ("2", 0)] {
                let ctrl = 0x1000;
                strike(harness, 0, ENTER, 0, ctrl);
                strike(harness, 0, ENTER, 1, held);
                strike(harness, 0, ENTER, 2, held);
                strike(harness, 1, ENTER, 0, held);
                assert_eq!(harness.text("sent").as_deref(), Some(sent), "once for each press");
                assert_eq!(harness.text("note").as_deref(), Some("Hello"), "the field heard it");
            }
            // One that no command takes is the field's.
            strike(harness, 0, ENTER, 0, 0);
            assert_ne!(harness.text("note").as_deref(), Some("Hello"), "a line of its own");
        });
    });
}

// Android moves the focus out of a field by the release of Enter alone.
pub(super) fn enter_in_a_dialog_is_one_press_and_leaves_the_focus(
    instrumentation: &Instrumentation,
) {
    let _keys = instrumentation.touch_mode(false);
    on_main(|| {
        let window = Window::new("Asking", Size::new(360, 400));
        keep(Harness::launch(Application::new(Asking::new(()), window)));
        with_kept(|harness| {
            let enter = |action: i32, repeat: i32| strike(harness, action, ENTER, repeat, 0);
            let focus = |key: &str| {
                let view = harness.expect(key);
                java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&view)]);
                harness.pump();
            };
            let has_focus = |key: &str| {
                call(&harness.expect(key), "isFocused", "()Z", &[]).is_ok_and(Ret::bool)
            };
            let answers = || harness.text("answers").unwrap_or_default();
            focus("name");
            assert!(has_focus("name"), "the field has the focus");
            enter(0, 0);
            enter(0, 1);
            enter(0, 2);
            assert_eq!(answers(), "yes", "once for each press");
            enter(1, 0);
            assert!(has_focus("name"), "the release moved the focus");
            // It is a key like any other again, and this is what one does.
            enter(1, 0);
            assert!(!has_focus("name"), "a release that is nobody's is the field's");
            // Its release belongs to who had the press.
            focus("no");
            enter(0, 0);
            enter(0, 1);
            enter(1, 0);
            harness.pump();
        });
    });
    instrumentation.wait_idle();
    let answers = on_main(|| {
        with_kept(|harness| {
            harness.pump();
            harness.text("answers").unwrap_or_default()
        })
    });
    assert_eq!(answers, "yes no", "a button answers Enter itself");
}

/// A choice in a dialog that Enter confirms and Escape cancels, and what was
/// answered.
struct Choosing {
    chosen: usize,
    answers: Vec<&'static str>,
}

impl Component for Choosing {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { chosen: 0, answers: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Choose one");
        let options = ["One", "Two", "Three"];
        let choice = Node::select("choice", options, Some(self.chosen));
        let answers = format!("{} {}", options[self.chosen], self.answers.join(" "));
        let dialog = Node::column("choosing", [choice]).with_accessibility(info);
        Node::column("root", [dialog, Node::label("answers", answers)])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_core::{KeyCode, KeyModifiers, Shortcut};
        for command in ASKED {
            context.command(Command::new(command, "Answer"));
        }
        context.bind_shortcut(ASKED[0], Shortcut::ENTER);
        context.bind_shortcut(ASKED[1], Shortcut::new(KeyCode::Escape, KeyModifiers::default()));
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { id } => self.answers.push(if id == ASKED[0] { "yes" } else { "no" }),
            Event::SelectionChanged { index, .. } => self.chosen = index.unwrap_or_default(),
            _ => {}
        }
    }
}

// The list is a window of its own over the dialog, and its keys are its own.
pub(super) fn a_list_open_over_a_dialog_has_the_keys(instrumentation: &Instrumentation) {
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    on_main(|| {
        let window = Window::new("Choosing", Size::new(360, 400));
        keep(Harness::launch(Application::new(Choosing::new(()), window)));
        with_kept(|harness| {
            let choice = harness.expect("choice");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&choice)]);
            harness.pump();
        });
    });
    // As a keyboard gives them, with what Android makes of one nobody takes.
    let press = |key: &str| {
        instrumentation.shell(&format!("input keyevent KEYCODE_{key}"));
        instrumentation.wait_idle();
    };
    let list_is = |open: bool| {
        instrumentation.wait_for("the list", Duration::from_secs(10), move || {
            let activity = super::harness::test_activity();
            let focused = call(&activity, "hasWindowFocus", "()Z", &[]);
            focused.is_ok_and(Ret::bool) != open
        });
    };
    let answers_are = |wanted: &'static str| {
        instrumentation.wait_for(wanted, Duration::from_secs(10), move || {
            with_kept(|harness| {
                harness.pump();
                harness.text("answers").as_deref() == Some(wanted)
            })
        });
    };
    list_is(false);
    press("DPAD_CENTER");
    list_is(true);
    press("ESCAPE");
    list_is(false);
    answers_are("One ");
    press("ESCAPE");
    answers_are("One no");
    press("DPAD_CENTER");
    list_is(true);
    press("DPAD_DOWN");
    press("ENTER");
    list_is(false);
    answers_are("Two no");
    // Nor does the dialog hear the rest of a key that is held on.
    for key in ["ESCAPE", "ENTER"] {
        press("DPAD_CENTER");
        list_is(true);
        instrumentation.shell(&format!("input keyevent --longpress KEYCODE_{key}"));
        instrumentation.wait_idle();
        list_is(false);
        answers_are("Two no");
    }
}

/// One of each control that Enter or Space acts on, and what was done.
struct Acting {
    on: [bool; 3],
    done: Vec<&'static str>,
}

/// The controls of [`Acting`], except the choice, which opens a list.
const ACTING: [&str; 5] = ["button", "check", "radio", "switch", "link"];

impl Component for Acting {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { on: [false; 3], done: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::button("button", "Send"),
                Node::checkbox("check", "Check", self.on[0]),
                Node::radio("radio", "Radio", self.on[1]),
                Node::toggle("switch", "Switch", self.on[2]),
                Node::link("link", "Link"),
                Node::select("choice", ["One", "Two", "Three"], Some(0)),
                Node::label("done", self.done.join(" ")),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let (Event::Click { target }
        | Event::Toggled { target, .. }
        | Event::SelectionChanged { target, .. }) = event
        else {
            return;
        };
        let known = ACTING.into_iter().chain(["choice"]);
        let key = known.into_iter().find(|key| target == rustnative_core::NodeId::from_key(key));
        self.done.push(key.expect("one of the controls"));
        for (index, key) in ["check", "radio", "switch"].iter().enumerate() {
            self.on[index] ^= target == rustnative_core::NodeId::from_key(key);
        }
    }
}

// A repeated press could send or delete twice, so it is one on every host.
pub(super) fn a_held_enter_or_space_acts_once(instrumentation: &Instrumentation) {
    /// `KEYCODE_SPACE`.
    const SPACE: i32 = 62;
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    on_main(|| {
        let window = Window::new("Acting", Size::new(360, 600));
        keep(Harness::launch(Application::new(Acting::new(()), window)));
    });
    // The key goes to the control that has the focus, as a keyboard's does.
    let hold = |control: &'static str, code: i32| {
        on_main(move || {
            with_kept(|harness| {
                let view = harness.expect(control);
                java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&view)]);
                harness.pump();
                assert!(
                    call(&view, "isFocused", "()Z", &[]).is_ok_and(Ret::bool),
                    "{control} has the focus"
                );
                for repeat in 0..5 {
                    strike(harness, 0, code, repeat, 0);
                }
                strike(harness, 1, code, 0, 0);
            });
        });
        instrumentation.wait_idle();
    };
    let done = || {
        on_main(|| {
            with_kept(|harness| {
                harness.pump();
                harness.text("done").unwrap_or_default()
            })
        })
    };
    let mut wanted: Vec<&str> = Vec::new();
    for control in ACTING {
        for code in [ENTER, SPACE] {
            hold(control, code);
            wanted.push(control);
            assert_eq!(done(), wanted.join(" "), "{control}, key {code}");
        }
    }
    // It opens its list once, and the key that did chooses nothing in it.
    for code in [ENTER, SPACE] {
        hold("choice", code);
        let list_is = |open: bool| {
            instrumentation.wait_for("the list", Duration::from_secs(10), move || {
                let activity = super::harness::test_activity();
                let focused = call(&activity, "hasWindowFocus", "()Z", &[]);
                focused.is_ok_and(Ret::bool) != open
            });
        };
        list_is(true);
        assert_eq!(done(), wanted.join(" "), "the choice, key {code}");
        instrumentation.shell("input keyevent KEYCODE_BACK");
        list_is(false);
    }
}

/// Asks before it destroys something, with a check box before its buttons or
/// with the one that confirms first of all.
struct Destroys(bool);

impl Component for Destroys {
    type Props = bool;
    type Message = ();
    fn new(boxed: bool) -> Self {
        Self(boxed)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, boxed: bool) {
        self.0 = boxed;
    }
    fn view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Delete it");
        let asked = self.0.then(|| Node::checkbox("all", "All of them", false));
        let answers = [("yes", ASKED[0]), ("no", ASKED[1])];
        let answers = answers.map(|(key, id)| Node::button(key, key).with_command(id));
        Node::column("deleting", asked.into_iter().chain(answers)).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        const NOTHING: rustnative_core::CommandId = rustnative_core::CommandId::new("test.nothing");
        context.command(Command::new(NOTHING, "").enabled(false));
        context.bind_shortcut(NOTHING, rustnative_core::Shortcut::ENTER);
        self.view()
    }
}

/// Shows [`Destroys`], and what it was answered. Its own confirming command
/// has Enter.
struct Destroying {
    boxed: bool,
    answers: Vec<&'static str>,
}

impl Component for Destroying {
    type Props = bool;
    type Message = ();
    fn new(boxed: bool) -> Self {
        Self { boxed, answers: Vec::new() }
    }
    fn props(&self) -> &bool {
        &self.boxed
    }
    fn set_props(&mut self, boxed: bool) {
        self.boxed = boxed;
    }
    fn view(&self) -> Node {
        Node::label("answers", self.answers.join(" "))
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let confirm = Command::new(ASKED[0], "Answer");
        context.command(confirm.shortcut(rustnative_core::Shortcut::ENTER));
        context.command(Command::new(ASKED[1], "Answer"));
        let dialog = context.child_with_props::<Destroys, _>("dialog", self.boxed, Destroys::new);
        Node::column("root", [dialog, self.view()])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.answers.push(if id == ASKED[0] { "yes" } else { "no" });
        }
    }
}

// The shared suite presses Enter outside touch mode. After a tap Android takes
// the first key to go to the first control, which may be the one that confirms.
pub(super) fn the_first_enter_after_a_tap_destroys_nothing(instrumentation: &Instrumentation) {
    /// The control Enter is pressed at, if any, and all that was answered then.
    type Press = (Option<&'static str>, &'static str);
    let _keys = instrumentation.past_keyboard();
    let boxed: &'static [Press] =
        &[(None, ""), (Some("all"), ""), (Some("yes"), "yes"), (Some("no"), "yes no")];
    let bare: &'static [Press] = &[(None, ""), (Some("yes"), "yes")];
    for (has_box, presses) in [(true, boxed), (false, bare)] {
        let _touch = instrumentation.touch_mode(true);
        on_main(move || {
            let window = Window::new("Destroying", Size::new(360, 400));
            keep(Harness::launch(Application::new(Destroying::new(has_box), window)));
        });
        instrumentation.wait_idle();
        for (step, (at, answers)) in presses.iter().enumerate() {
            // The first control has the focus by the key before it.
            if step > 1 {
                instrumentation.tab(0);
            }
            let (now, node) = on_main(move || {
                with_kept(|harness| {
                    harness.pump();
                    (focused(harness), at.and_then(|key| harness.node(key)))
                })
            });
            assert_eq!(now, node, "with a box: {has_box}, before press {step}");
            call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(ENTER)])
                .expect("a key");
            instrumentation.wait_idle();
            let heard = on_main(|| {
                with_kept(|harness| {
                    harness.pump();
                    harness.text("answers").unwrap_or_default()
                })
            });
            assert_eq!(heard, *answers, "with a box: {has_box}, Enter at {at:?}");
        }
    }
}

/// Two columns of two buttons, side by side in one container.
struct Columns;

impl Component for Columns {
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
        let cells = [("a1", 0, 0), ("a2", 1, 0), ("b1", 0, 1), ("b2", 1, 1)];
        Node::grid(
            "root",
            GridStyle::new([Track::Fraction(1), Track::Fraction(1)]),
            LayoutStyle::new(),
            cells.map(|(key, row, column)| {
                let cell = LayoutStyle::new().grid(GridPlacement::at(row, column));
                Node::button_with_layout(key, "Go", cell)
            }),
        )
    }
    fn update(&mut self, _event: Event) {}
}

// Tab follows the tree, down one column and then the next, as on every
// other backend; Android's own order goes across the columns, but only
// where one container has them all: it sorts each container's children.
pub(super) fn tab_follows_the_tree_and_not_the_screen(instrumentation: &Instrumentation) {
    const KEYCODE_TAB: i32 = 61;
    let _keys = instrumentation.past_keyboard();
    on_main(|| {
        keep(Harness::launch(Application::new(
            Columns,
            Window::new("Columns", Size::new(360, 400)),
        )));
    });
    instrumentation.wait_idle();
    let mut order = Vec::new();
    for _ in 0..5 {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test asserts on the effect below, not on what the call returns"
        )]
        let _ = call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(KEYCODE_TAB)]);
        order.push(on_main(|| {
            with_kept(|harness| {
                ["a1", "a2", "b1", "b2"].into_iter().find(|key| {
                    java(
                        Class::Views,
                        "hasFocus",
                        "(Landroid/view/View;)Z",
                        &[Arg::Obj(&harness.expect(key))],
                    )
                    .bool()
                })
            })
        }));
    }
    assert_eq!(order, ["a1", "a2", "b1", "b2", "a1"].map(Some));
}

/// Rows between two buttons of which only the current one takes the focus, and
/// what its component hears. A click makes a row the current one.
struct Rows {
    current: usize,
    seen: Vec<String>,
}

impl Component for Rows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { current: 0, seen: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let row = |at: usize| {
            let key = format!("row-{at}");
            let info = AccessibilityInfo::new(AccessibilityRole::ListItem).name(&key);
            Node::button(&key, &key).with_accessibility(info.focusable(at == self.current))
        };
        let list = AccessibilityInfo::new(AccessibilityRole::List).name("Rows");
        Node::column(
            "root",
            [
                Node::button("before", "Before"),
                Node::column("list", (0..3).map(row)).with_accessibility(list),
                Node::button("after", "After"),
                Node::label("seen", self.seen.join(" ")),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let (sign, target) = match event {
            Event::FocusGained { target } => ("+", target),
            Event::Click { target } => ("!", target),
            _ => return,
        };
        let key = target.local_key().unwrap_or_default();
        if let Some(at) = key.strip_prefix("row-").filter(|_| sign == "!") {
            self.current = at.parse().expect("a row's number");
        }
        self.seen.push(format!("{sign}{key}"));
    }
}

// Android has every button take the focus, so Tab went from row to row. A row
// that Tab passes by is still a button to a finger and to a screen reader.
pub(super) fn tab_stops_at_the_current_row_and_all_can_be_pressed(
    instrumentation: &Instrumentation,
) {
    /// `AccessibilityNodeInfo.ACTION_CLICK`.
    const CLICK: i32 = 16;
    const SHIFT: i32 = 1;
    let launch = || {
        on_main(|| {
            let window = Window::new("Rows", Size::new(360, 400));
            keep(Harness::launch(Application::new(Rows::new(()), window)));
        });
        instrumentation.wait_idle();
    };
    let seen_is = |wanted: &'static str| {
        instrumentation.wait_for(wanted, Duration::from_secs(5), move || {
            with_kept(|harness| {
                harness.pump();
                harness.text("seen").as_deref() == Some(wanted)
            })
        });
    };
    let keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    launch();
    for _ in 0..4 {
        instrumentation.tab(0);
    }
    seen_is("+before +row-0 +after +before");
    for _ in 0..2 {
        instrumentation.tab(SHIFT);
    }
    seen_is("+before +row-0 +after +before +after +row-0");
    // From a row that is current no more, it goes on from where that is.
    on_main(|| with_kept(|harness| harness.click("row-1")));
    instrumentation.tab(0);
    seen_is("+before +row-0 +after +before +after +row-0 !row-1 +row-1");
    instrumentation.tab(0);
    seen_is("+before +row-0 +after +before +after +row-0 !row-1 +row-1 +after");
    drop(keys);

    launch();
    let row = on_main(|| with_kept(|harness| harness.expect("row-2")));
    instrumentation.tap(&row);
    seen_is("!row-2");
    assert!(instrumentation.perform_accessibility_action("row-1", CLICK, 0.0), "a service has it");
    seen_is("!row-2 !row-1");
}

/// Three buttons, and what its component hears of the focus. Keys pressed at
/// `one` take it away (`g`), hide it (`h`) or disable it (`d`), and ask for the
/// focus at `two`; `b` has it back, and asks for it there.
struct Gone {
    way: char,
    input: Option<InputRequests>,
    seen: Vec<String>,
}

impl Component for Gone {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { way: 'b', input: None, seen: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let one = Node::button("one", "One").hidden(self.way == 'h').disabled(self.way == 'd');
        let mut nodes = vec![Node::button("before", "Before")];
        nodes.extend((self.way != 'g').then_some(one));
        nodes.push(Node::button("two", "Two"));
        nodes.push(Node::label("seen", self.seen.join(" ")));
        Node::column("root", nodes)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::FocusGained { target } => {
                self.seen.push(format!("+{}", target.local_key().unwrap_or_default()));
            }
            Event::KeyDown { key: rustnative_core::KeyCode::Character(key), .. } => {
                self.way = key;
                if let Some(input) = &self.input {
                    input.focus(if key == 'b' { "one" } else { "two" });
                }
            }
            _ => {}
        }
    }
}

// Android gives the focus of a view that goes to the first that takes it, which
// was taken for the person: what the component asked for was dropped.
pub(super) fn a_button_that_goes_hands_the_focus_to_the_one_asked_for(
    instrumentation: &Instrumentation,
) {
    /// `KeyEvent.KEYCODE_A`, which the alphabet follows.
    const A: i32 = 29;
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    on_main(|| {
        let window = Window::new("Gone", Size::new(360, 400));
        keep(Harness::launch(Application::new(Gone::new(()), window)));
    });
    instrumentation.wait_idle();
    instrumentation.tab(0);
    instrumentation.tab(0);
    let mut wanted = "+before +one".to_owned();
    for (key, to) in [('g', "two"), ('b', "one"), ('h', "two"), ('b', "one"), ('d', "two")] {
        let code = A + i32::from(u8::try_from(key).expect("a letter") - b'a');
        call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(code)]).expect("a key");
        wanted = format!("{wanted} +{to}");
        let shown = wanted.clone();
        instrumentation.wait_for(&wanted, Duration::from_secs(5), move || {
            with_kept(|harness| {
                harness.pump();
                harness.text("seen").as_deref() == Some(shown.as_str())
            })
        });
    }
}

/// The controls as an older Android needs them, until it goes: 0 is this one.
struct ControlsAs;

impl ControlsAs {
    fn android(sdk: i32) -> Self {
        on_main(move || drop(java(Class::Probe, "controlsAs", "(I)V", &[Arg::Int(sdk)])));
        Self
    }
}

impl Drop for ControlsAs {
    fn drop(&mut self) {
        crate::jni_host::best_effort(Class::Probe, "controlsAs", "(I)V", &[Arg::Int(0)]);
    }
}

/// A slider at 5 whose component takes a new value, or never does.
struct Dial {
    takes: bool,
    value: i64,
    asked: Vec<i64>,
}

impl Component for Dial {
    type Props = bool;
    type Message = ();
    fn new(takes: bool) -> Self {
        Self { takes, value: 5, asked: Vec::new() }
    }
    fn props(&self) -> &bool {
        &self.takes
    }
    fn set_props(&mut self, takes: bool) {
        self.takes = takes;
    }
    fn view(&self) -> Node {
        let asked = Node::label("asked", format!("{:?}", self.asked));
        Node::column("root", [Node::slider("dial", self.value, 0, 10), asked])
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Event::ValueChanged { value, .. } = event {
            self.asked.push(value);
            if self.takes {
                self.value = value;
            }
        }
    }
}

// An arrow key has the thumb glide to the new value. Before Android 12 the
// glide went on when the component kept the old one, and the slider showed a
// value it had not.
pub(super) fn a_sliders_thumb_is_where_its_value_is(instrumentation: &Instrumentation) {
    const RIGHT: i32 = 22;
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    let shown = || {
        let dial = view("dial");
        let said = on_main(move || {
            java(
                Class::Probe,
                "shown",
                "(Landroid/view/View;)Ljava/lang/String;",
                &[Arg::Obj(&dial)],
            )
            .string()
            .expect("what it shows")
        });
        let (value, thumb) = said.split_once(" at ").expect("a value and a place");
        (value.parse::<i64>().expect("a value"), thumb.parse::<i32>().expect("a place"))
    };
    for sdk in [0, 26] {
        let _as = ControlsAs::android(sdk);
        for takes in [false, true] {
            on_main(move || {
                let window = Window::new("Dial", Size::new(360, 400));
                keep(Harness::launch(Application::new(Dial::new(takes), window)));
                with_kept(|harness| {
                    let dial = harness.expect("dial");
                    java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&dial)]);
                    harness.pump();
                });
            });
            instrumentation.wait_idle();
            let (value, before) = shown();
            assert_eq!(value, 5);
            for press in 1..=2 {
                call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(RIGHT)])
                    .expect("a key");
                instrumentation.wait_idle();
                // A glide takes 80 ms.
                std::thread::sleep(Duration::from_millis(300));
                let (value, thumb) = shown();
                let case = format!("as Android {sdk}, taken: {takes}, press {press}");
                if takes {
                    assert_eq!(value, 5 + press, "{case}");
                    assert!(thumb > before, "{case}: the thumb at {thumb}, before at {before}");
                } else {
                    assert_eq!((value, thumb), (5, before), "{case}: the slider stands");
                }
            }
            let asked = on_main(|| with_kept(|harness| harness.text("asked").expect("a label")));
            assert_eq!(asked, if takes { "[6, 7]" } else { "[6, 6]" }, "it was asked each time");
        }
    }
}

/// A tab bar between two buttons, and what its component hears of the focus
/// and of a chosen tab. Keys change it: `r` its last label, `n` adds a tab
/// at the end and `x` takes that away, `f` takes the first, and `d` disables it
/// or enables it again.
struct Strip {
    tabs: Vec<String>,
    chosen: usize,
    disabled: bool,
    seen: Vec<String>,
}

impl Component for Strip {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let tabs = ["One", "Two", "Three"].map(str::to_owned).to_vec();
        Self { tabs, chosen: 1, disabled: false, seen: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::button("before", "Before"),
                Node::tab_bar("tabs", self.tabs.clone(), self.chosen, LayoutStyle::new())
                    .disabled(self.disabled),
                Node::button("after", "After"),
                Node::label("seen", self.seen.join(", ")),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let name = |node: NodeId| node.local_key().unwrap_or_default();
        match event {
            Event::FocusGained { target } => self.seen.push(format!("+{}", name(target))),
            Event::FocusLost { target } => self.seen.push(format!("-{}", name(target))),
            Event::TabSelected { index, .. } => {
                self.chosen = index;
                self.seen.push(format!("tab {index}"));
            }
            Event::KeyDown { key: rustnative_core::KeyCode::Character(key), .. } => match key {
                'r' => self.tabs.iter_mut().last().expect("a tab").push('!'),
                'x' => drop(self.tabs.pop()),
                'n' => self.tabs.push("New".to_owned()),
                'f' => drop(self.tabs.remove(0)),
                'd' => self.disabled = !self.disabled,
                _ => {}
            },
            _ => {}
        }
    }
}

/// Shows a [`Strip`], the focus on the button before it.
fn launch_strip(instrumentation: &Instrumentation) {
    on_main(|| {
        let window = Window::new("Strip", Size::new(360, 400));
        keep(Harness::launch(Application::new(Strip::new(()), window)));
        with_kept(|harness| {
            let before = harness.expect("before");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&before)]);
            harness.pump();
        });
    });
    instrumentation.wait_idle();
}

/// The tabs of a [`Strip`] of which `View.what()` holds, by index.
fn tabs_that_are(what: &'static str) -> Vec<i32> {
    on_main(move || {
        with_kept(|harness| {
            let bar = harness.expect("tabs");
            let count = call(&bar, "getChildCount", "()I", &[]).expect("a count").int();
            let holds = |index: &i32| {
                call(&bar, "getChildAt", "(I)Landroid/view/View;", &[Arg::Int(*index)])
                    .ok()
                    .and_then(Ret::obj)
                    .is_some_and(|tab| call(&tab, what, "()Z", &[]).is_ok_and(Ret::bool))
            };
            (0..count).filter(holds).collect()
        })
    })
}

// Every tab was a stop of Tab, and the component never heard that its tab bar
// had the focus.
pub(super) fn a_tab_bar_is_one_stop_and_the_arrows_go_along_it(instrumentation: &Instrumentation) {
    const LEFT: i32 = 21;
    const RIGHT: i32 = 22;
    const SHIFT: i32 = 0x1;
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    launch_strip(instrumentation);
    let press = |code: i32| {
        call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(code)]).expect("a key");
        instrumentation.wait_idle();
    };
    // Another application's screen around the tree searches by these.
    let found = |direction: i32| {
        on_main(move || {
            let root = with_kept(Harness::root).expect("the root");
            let list = [Arg::Int(direction)];
            let found = call(&root, "getFocusables", "(I)Ljava/util/ArrayList;", &list)
                .ok()
                .and_then(Ret::obj)
                .expect("a list");
            call(&found, "size", "()I", &[]).expect("a size").int()
        })
    };
    assert_eq!([2, 1, 17, 66].map(found), [3, 3, 5, 5], "forward, backward, left, right");
    // The tab with the focus, and what was heard since the last look.
    let told = std::cell::Cell::new(seen().len());
    let now = || {
        let tab = tabs_that_are("isFocused").first().copied();
        let seen = seen();
        let heard = seen
            .get(told.replace(seen.len())..)
            .unwrap_or_default()
            .trim_start_matches(", ")
            .to_owned();
        (tab, heard)
    };
    let heard = |tab: Option<i32>, heard: &str| (tab, heard.to_owned());
    instrumentation.tab(0);
    assert_eq!(now(), heard(Some(1), "-before, +tabs"), "at the selected tab");
    press(RIGHT);
    assert_eq!(now(), heard(Some(2), ""), "along the bar");
    press(LEFT);
    press(LEFT);
    assert_eq!(now(), heard(Some(0), ""), "and back to its first");
    press(ENTER);
    assert_eq!(now(), heard(Some(0), "tab 0"), "a key chooses it");
    press(RIGHT);
    assert_eq!(now(), heard(Some(1), ""));
    instrumentation.tab(0);
    assert_eq!(now(), heard(None, "-tabs, +after"), "out of it");
    instrumentation.tab(SHIFT);
    assert_eq!(now(), heard(Some(0), "-after, +tabs"), "back to the selected tab");
    press(RIGHT);
    assert_eq!(now(), heard(Some(1), ""));
    instrumentation.tab(SHIFT);
    assert_eq!(now(), heard(None, "-tabs, +before"), "out at the other end");
    // The application gives the focus to the bar.
    on_main(|| {
        with_kept(|harness| {
            let bar = harness.expect("tabs");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&bar)]);
            harness.pump();
        });
    });
    assert_eq!(now(), heard(Some(0), "-before, +tabs"), "the selected tab has it");
}

/// Presses the letter `key`, which a [`Strip`] changes by.
fn letter(instrumentation: &Instrumentation, key: u8) {
    // `KEYCODE_A` is 29, and the alphabet follows it.
    let code = [Arg::Int(29 + i32::from(key - b'a'))];
    call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &code).expect("a key");
    instrumentation.wait_idle();
}

// A new label made every tab anew, and the focus went to another control of
// the window. It stays at its place in the bar: a tab has no key to follow.
pub(super) fn a_tab_bar_keeps_its_focus_as_its_labels_change(instrumentation: &Instrumentation) {
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    launch_strip(instrumentation);
    instrumentation.tab(0);
    call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(22)]).expect("a key");
    instrumentation.wait_idle();
    assert_eq!(tabs_that_are("isFocused"), [2]);
    let heard = seen();
    for (key, at, what) in [
        (b'r', 2, "another label"),
        (b'n', 2, "one more after it"),
        (b'f', 2, "one less before it"),
        (b'x', 1, "its place went: the selected one"),
    ] {
        letter(instrumentation, key);
        assert_eq!((tabs_that_are("isFocused"), seen()), (vec![at], heard.clone()), "{what}");
    }
}

// The tabs that a new label made could be used while the bar was disabled.
pub(super) fn a_disabled_tab_bar_takes_nothing_with_new_labels_too(
    instrumentation: &Instrumentation,
) {
    /// `AccessibilityNodeInfo.ACTION_CLICK`, a screen reader's.
    const CLICK: i32 = 16;
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    launch_strip(instrumentation);
    let tab = |index: i32| {
        on_main(move || {
            let bar = with_kept(|harness| harness.expect("tabs"));
            let tab = call(&bar, "getChildAt", "(I)Landroid/view/View;", &[Arg::Int(index)]);
            tab.ok().and_then(Ret::obj).expect("a tab")
        })
    };
    let chosen = || seen().split(", ").filter(|line| line.starts_with("tab ")).count();
    // A screen reader's click, the focus and Enter, and a tap, on each tab:
    // whether it took the focus, and how often a tab was chosen.
    let used = |count: i32| {
        let before = chosen();
        let mut focused = 0;
        for index in 0..count {
            let view = tab(index);
            focused += on_main(move || {
                let click = [Arg::Int(CLICK), Arg::Null];
                let act = "performAccessibilityAction";
                call(&view, act, "(ILandroid/os/Bundle;)Z", &click).expect("a click");
                i32::from(call(&view, "requestFocus", "()Z", &[]).is_ok_and(Ret::bool))
            });
            instrumentation.wait_idle();
            call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(ENTER)])
                .expect("a key");
            instrumentation.wait_idle();
        }
        for index in 0..count {
            instrumentation.tap(&tab(index));
        }
        (focused, chosen() - before)
    };
    letter(instrumentation, b'd');
    instrumentation.tab(0);
    assert!(seen().ends_with("-before, +after"), "Tab passes it: {}", seen());
    assert_eq!(used(3), (0, 0), "disabled");
    letter(instrumentation, b'r');
    assert_eq!(used(3), (0, 0), "with another label");
    letter(instrumentation, b'n');
    assert_eq!(used(4), (0, 0), "with one more tab");
    assert_eq!(tabs_that_are("isEnabled"), [0; 0], "what a screen reader is told");
    letter(instrumentation, b'd');
    assert_eq!(tabs_that_are("isEnabled"), [0, 1, 2, 3]);
    assert_eq!(used(4), (4, 12), "enabled again: each way chooses each");
}

/// Every control that takes the focus, after a button; the key `d` disables
/// all but the button, or enables them, and fills the list that is empty. The
/// last four are only read: two always, and two while they are disabled.
struct Kinds {
    disabled: bool,
    filled: bool,
}

const KINDS: [&str; 18] = [
    "button",
    "field",
    "notes",
    "check",
    "switch",
    "radio",
    "slider",
    "select",
    "list",
    "empty",
    "date",
    "spinner",
    "link",
    "tabs",
    "read",
    "counted",
    "field-then",
    "spinner-then",
];

impl Component for Kinds {
    /// Whether they are disabled at first.
    type Props = bool;
    type Message = ();
    fn new(disabled: bool) -> Self {
        Self { disabled, filled: false }
    }
    fn props(&self) -> &bool {
        &self.disabled
    }
    fn set_props(&mut self, _: bool) {}
    fn view(&self) -> Node {
        let options = ["One", "Two"];
        let date = rustnative_core::CalendarDate::new(2026, 10, 6).unwrap_or_default();
        let read = |control: Node, only: bool| {
            let role = AccessibilityRole::TextInput;
            control.with_accessibility(AccessibilityInfo::new(role).read_only(only))
        };
        let controls = vec![
            Node::button("button", "Button"),
            Node::text_input("field", "typed"),
            Node::multiline_text("notes", "typed"),
            Node::checkbox("check", "Check", false),
            Node::toggle("switch", "Switch", false),
            Node::radio("radio", "Radio", false),
            Node::slider("slider", 5, 0, 10),
            Node::select("select", options, Some(0)),
            Node::list_box("list", options, Some(0)),
            Node::list_box("empty", options.into_iter().filter(|_| self.filled), None),
            Node::date_picker("date", date),
            Node::spinner("spinner", 5, 0, 10),
            Node::link("link", "Link"),
            Node::tab_bar("tabs", options, 0, LayoutStyle::new()),
            read(Node::text_input("read", "typed"), true),
            read(Node::spinner("counted", 5, 0, 10), true),
            read(Node::text_input("field-then", "typed"), self.disabled),
            read(Node::spinner("spinner-then", 5, 0, 10), self.disabled),
        ];
        let controls = controls.into_iter().map(|control| control.disabled(self.disabled));
        Node::column("root", [Node::button("before", "Before")].into_iter().chain(controls))
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.view()
    }
    fn update(&mut self, event: Event) {
        let d = rustnative_core::KeyCode::Character('d');
        if matches!(event, Event::KeyDown { key, .. } if key == d) {
            self.filled |= self.disabled;
            self.disabled = !self.disabled;
        }
    }
}

// Before Android 9 an arrow key gave a disabled control the focus, and Enter
// used it.
pub(super) fn a_disabled_control_takes_no_focus(instrumentation: &Instrumentation) {
    const DOWN: i32 = 20;
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    let asked = |method: &'static str, key: &'static str| {
        let view = view(key);
        on_main(move || {
            let returns = if method == "takesFocus" { "Z" } else { "Ljava/lang/String;" };
            let descriptor = format!("(Landroid/view/View;){returns}");
            java(Class::Probe, method, &descriptor, &[Arg::Obj(&view)])
        })
    };
    let how = || KINDS.map(|key| asked("focusable", key).string().expect("how it takes it"));
    let focus_before = || {
        let before = view("before");
        on_main(move || {
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&before)]);
            with_kept(Harness::pump);
        });
        instrumentation.wait_idle();
    };
    let has = || on_main(|| with_kept(|harness| focused(harness).and_then(NodeId::local_key)));
    let launch = |disabled: bool| {
        on_main(move || {
            let window = Window::new("Kinds", Size::new(360, 1_000));
            keep(Harness::launch(Application::new(Kinds::new(disabled), window)));
        });
        instrumentation.wait_idle();
        focus_before();
    };
    for sdk in [0, 26] {
        let _as = ControlsAs::android(sdk);
        launch(false);
        let mut enabled = how();
        assert!(KINDS.iter().zip(&enabled).all(|(key, how)| *key == "empty" || how != "-"));
        // It has rows later, as the list beside it.
        let list = enabled[8].clone();
        enabled[9] = list;
        for first in ["enabled", "disabled"] {
            let case = format!("as Android {sdk}, {first} at first");
            if first == "disabled" {
                launch(true);
            } else {
                letter(instrumentation, b'd');
            }
            if sdk == 26 {
                // What keeps an arrow key and the start of a window from it there.
                let none = enabled.clone().map(|how| "-".repeat(how.len()));
                assert_eq!(how(), none, "{case}: none of them says it takes the focus");
            }
            for key in KINDS {
                assert!(!asked("takesFocus", key).bool(), "{case}: {key} is disabled");
            }
            call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(DOWN)])
                .expect("a key");
            instrumentation.wait_idle();
            assert_eq!(has().as_deref(), Some("before"), "{case}: an arrow key stays");
            letter(instrumentation, b'd');
            assert_eq!(how(), enabled, "{case}: enabled again");
            for key in KINDS {
                assert!(asked("takesFocus", key).bool(), "{case}: {key} is enabled");
            }
        }
    }
}

pub(super) fn system_back_is_the_back_command_while_it_is_enabled(
    instrumentation: &Instrumentation,
) {
    let _keys = instrumentation.past_keyboard();
    launch();
    let depth = || on_main(|| with_kept(|harness| harness.text("depth").unwrap_or_default()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asserts on the effect below, not on what the call returns"
    )]
    let _ = call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(4)]);
    instrumentation.wait_for("back", Duration::from_secs(5), move || {
        on_main(|| with_kept(|harness| harness.text("depth").as_deref() == Some("1")))
    });
    assert_eq!(depth(), "1", "back went back one screen");
    // With nothing to go back to, BACK is disabled and the activity's own
    // back would happen — not pressed here, since it would end the suite's
    // activity.
    let handled = on_main(|| {
        with_kept(|harness| {
            harness.with_application(|application| {
                application.handles_back(rustnative_core::WindowId::PRIMARY, None)
            })
        })
    });
    assert!(!handled, "back is the system's once the stack is at its root");
}

pub(super) fn a_controller_button_reaches_the_node_that_wants_it(
    instrumentation: &Instrumentation,
) {
    launch();
    // KEYCODE_BUTTON_A.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asserts on the effect below, not on what the call returns"
    )]
    let _ = call(&instrumentation.0, "gamepadButton", "(I)V", &[Arg::Int(96)]);
    instrumentation.wait_for("the button", Duration::from_secs(5), || {
        on_main(|| {
            with_kept(|harness| {
                harness.text("seen").is_some_and(|seen| seen.contains("south false"))
            })
        })
    });
    let seen = seen();
    assert!(seen.contains("south true"), "the press, then the release: {seen}");
}

pub(super) fn an_input_method_composes_into_a_custom_text_target(
    instrumentation: &Instrumentation,
) {
    launch();
    on_main(|| {
        with_kept(|harness| {
            let editor = harness.expect("editor");
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test asserts on the effect below, not on what the call returns"
            )]
            let _ = call(&editor, "requestFocus", "()Z", &[]);
            harness.pump();
            let connected = java(
                Class::Instrumentation,
                "ime",
                "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;)Z",
                &[Arg::Obj(&editor), Arg::Str("he"), Arg::Str("hello")],
            )
            .bool();
            assert!(connected, "a focused text target offers an input method a connection");
        });
    });
    instrumentation.wait_for("the commit", Duration::from_secs(5), || {
        on_main(|| {
            with_kept(|harness| harness.text("seen").is_some_and(|seen| seen.contains("text kept")))
        })
    });
    let seen = seen();
    assert!(
        seen.contains(
            "compose\ncomposing he\ncommitted hello\ntext hello\n\
             compose\ncomposing kept\ncommitted kept\ntext kept"
        ),
        "the composition's steps, in order: {seen}"
    );
    // L6-F66: the input method hears where the caret is, on screen.
    on_main(|| {
        with_kept(|harness| {
            let editor = harness.expect("editor");
            let at = java(
                Class::Views,
                "screenPosition",
                "(Landroid/view/View;)[I",
                &[Arg::Obj(&editor)],
            )
            .ints();
            let caret = java(
                Class::Instrumentation,
                "caretOnScreen",
                "(Landroid/view/View;)[F",
                &[Arg::Obj(&editor)],
            )
            .floats();
            let px = |length| crate::units::to_px(length, harness.density());
            #[allow(clippy::cast_possible_truncation, reason = "whole pixels")]
            let caret: Vec<i32> = caret.iter().map(|length| length.round() as i32).collect();
            assert_eq!(caret, [at[0] + px(14), at[1] + px(3), at[1] + px(23)]);
        });
    });
}

// U41b, I2 on Android: a keyboard's deletion never reached the application,
// and was a key for each UTF-16 unit; and it was told of no text.
pub(super) fn a_keyboard_deletes_one_character_with_each_backspace(_: &Instrumentation) {
    launch();
    on_main(|| {
        with_kept(|harness| {
            let editor = harness.expect("editor");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&editor)]);
            harness.pump();
            // What the keyboard finds before the caret, and what the
            // component heard, since the last step.
            let mut before = harness.text("seen").unwrap_or_default().len();
            let mut heard = || {
                harness.pump();
                let seen = harness.text("seen").unwrap_or_default();
                let new = seen.get(before..).unwrap_or(&seen).trim().to_owned();
                before = seen.len();
                new
            };
            let keyboard = |what: &str, text: &str, first: i32, second: i32| {
                java(
                    Class::Instrumentation,
                    "type",
                    "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;II)Ljava/lang/String;",
                    &[
                        Arg::Obj(&editor),
                        Arg::Str(what),
                        Arg::Str(text),
                        Arg::Int(first),
                        Arg::Int(second),
                    ],
                )
                .string()
                .unwrap_or_default()
            };
            let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
            assert_eq!(keyboard("connect", "", 0, 0), "");
            assert_eq!(keyboard("commit", &format!("a{family}"), 0, 0), format!("a{family}"));
            assert_eq!(heard(), format!("text a{family}"));
            let units = i32::try_from(family.encode_utf16().count()).expect("a few");
            assert_eq!(keyboard("delete", "", units, 0), "a");
            assert_eq!(heard(), "down Backspace");
            assert_eq!(keyboard("commit", "e\u{301}\u{1F600}", 0, 0), "ae\u{301}\u{1F600}");
            heard();
            assert_eq!(keyboard("delete points", "", 3, 1), "a");
            assert_eq!(heard(), "down Backspace\ndown Backspace\ndown Delete");
            assert_eq!(keyboard("commit", " wrd", 0, 0), "a wrd");
            heard();
            assert_eq!(keyboard("compose again", "", 2, 5), "a wrd");
            let three = "down Backspace\ndown Backspace\ndown Backspace";
            assert_eq!(heard(), format!("{three}\ncompose\ncomposing wrd"));
            assert_eq!(keyboard("commit", "word", 0, 0), "a word");
            assert_eq!(heard(), "committed word\ntext word");
            assert_eq!(keyboard("replace", "ward", 2, 6), "a ward");
            assert_eq!(heard().lines().last(), Some("text ward"));
            // A key that moves the caret: what was typed is not before it.
            let key = crate::input::KeyFrame {
                action: 0,
                key_code: 21,
                meta: 0,
                unicode: 0,
                repeat: 0,
                source: 0,
                aside: false,
            };
            harness
                .with_registry(|registry| crate::input::key(registry, WindowId::PRIMARY, &key))
                .expect("a key");
            assert_eq!(heard(), "down ArrowLeft");
            assert_eq!(keyboard("", "", 0, 0), "");
            assert_eq!(keyboard("delete", "", 1, 0), "");
            assert_eq!(heard(), "down Backspace", "what is not known goes too");
            assert_eq!(keyboard("delete", "", 2, 0), "");
            assert_eq!(heard(), "down Backspace", "two units may be one character");
            // Shift and `KEYCODE_FOCUS`, a camera's; then Ctrl+V and a letter.
            let ctrl = 0x1000;
            for (code, meta, left) in [(59, 0, "ab"), (80, 0, "ab"), (50, ctrl, ""), (30, 0, "")] {
                keyboard("commit", "ab", 0, 0);
                java(
                    Class::Probe,
                    "key",
                    "(Ldev/rustnative/android/RnActivity;II)Z",
                    &[Arg::Obj(&super::harness::test_activity()), Arg::Int(code), Arg::Int(meta)],
                );
                harness.pump();
                let text = keyboard("", "", 0, 0);
                assert!(
                    text.ends_with(left) && text.is_empty() == left.is_empty(),
                    "{code}: {text}"
                );
            }
            heard();
        });
    });
}

// U41b review 3, 1: a keyboard is not told that a place was refused, and put
// "won" for "one" at the end of "one two".
pub(super) fn a_keyboard_that_is_refused_a_place_starts_over_once(_: &Instrumentation) {
    launch();
    on_main(|| {
        with_kept(|harness| {
            let editor = harness.expect("editor");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&editor)]);
            harness.pump();
            let seen = || {
                harness.pump();
                harness.text("seen").unwrap_or_default()
            };
            let keyboard = |what: &str, text: &str, first: i32, second: i32| {
                java(
                    Class::Instrumentation,
                    "type",
                    "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;II)Ljava/lang/String;",
                    &[
                        Arg::Obj(&editor),
                        Arg::Str(what),
                        Arg::Str(text),
                        Arg::Int(first),
                        Arg::Int(second),
                    ],
                )
                .string()
                .unwrap_or_default()
            };
            let connection = || java(Class::Instrumentation, "connection", "()I", &[]).int();
            for refused in ["compose again", "replace"] {
                keyboard("connect", "", 0, 0);
                keyboard("commit", "one two", 0, 0);
                let (typed, first) = (seen(), connection());
                assert!(typed.ends_with("text one two"), "{typed}");
                keyboard(refused, "won", 0, 3);
                let second = connection();
                assert_ne!(
                    second, first,
                    "a new connection, if the window has the focus: {refused}"
                );
                // The keyboard was not told, and goes on through the old one.
                keyboard("compose", "won", 0, 0);
                keyboard("finish", "", 0, 0);
                keyboard("commit", "won", 0, 0);
                keyboard("delete", "", 3, 0);
                assert_eq!(seen(), typed, "what it still says changes nothing: {refused}");
                // The new one knows of no text, and is not replaced for the
                // same again.
                assert_eq!(keyboard("current", "", 0, 0), "");
                keyboard(refused, "won", 0, 3);
                assert_eq!(connection(), second, "once: {refused}");
                assert_eq!(seen(), typed);
                assert_eq!(keyboard("commit", "x y", 0, 0), "x y");
                assert_eq!(seen(), format!("{typed}\ntext x y"));
                keyboard(refused, "z", 0, 1);
                assert_ne!(connection(), second, "the text has changed since: {refused}");
            }
        });
    });
}

// L6-F67: what an input method said to a view that is gone was typed into
// whatever had the focus instead.
pub(super) fn text_for_a_view_that_is_gone_is_typed_nowhere(_: &Instrumentation) {
    launch();
    on_main(|| {
        with_kept(|harness| {
            let root = harness.root().expect("the window has a root");
            java(
                Class::Views,
                "focus",
                "(Landroid/view/View;)V",
                &[Arg::Obj(&harness.expect("editor"))],
            );
            harness.pump();
            let editor =
                java(Class::Views, "focusedTag", "(Landroid/view/View;)I", &[Arg::Obj(&root)])
                    .int();
            let commit = |tag: i32, text: &str| {
                harness
                    .with_registry(|registry| {
                        let window = WindowId::PRIMARY;
                        crate::input::text_input(registry, window, tag, 2, text.to_owned(), 0)
                    })
                    .expect("a step");
                harness.pump();
                harness.text("seen").unwrap_or_default()
            };
            let seen = commit(i32::MAX, "stray");
            assert!(!seen.contains("stray"), "{seen}");
            let seen = commit(editor, "meant");
            assert!(seen.contains("text meant"), "the editor has the focus: {seen}");
        });
    });
}

// L6-F67: core enters what was composed as the focus leaves. The view's old
// connection finishes later, when the system closes it, and gave the same
// text again once the focus was back.
pub(super) fn composed_text_is_entered_once_when_focus_leaves_and_returns(
    instrumentation: &Instrumentation,
) {
    // The focus goes to a button and back.
    let _keys = instrumentation.touch_mode(false);
    for one_turn in [true, false] {
        on_main(move || {
            keep(Harness::launch(Application::new(
                Recorder { other: true, ..Recorder::new(()) },
                Window::new("Input", Size::new(360, 400)),
            )));
            with_kept(|harness| {
                let editor = harness.expect("editor");
                let other = harness.expect("other");
                let focus = |view: &JavaRef| {
                    java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(view)]);
                };
                // Composes; with no text, the connection is closed.
                let compose = |text: &str| {
                    let held = java(
                        Class::Instrumentation,
                        "composeHeld",
                        "(Landroid/view/View;Ljava/lang/String;)Z",
                        &[Arg::Obj(&editor), Arg::Str(text)],
                    );
                    assert!(held.bool(), "the editor offers a connection");
                    harness.pump();
                };
                focus(&editor);
                harness.pump();
                compose("word");
                if one_turn {
                    // While work runs, what the views report waits.
                    harness.with_registry(|_| {
                        focus(&other);
                        focus(&editor);
                    });
                } else {
                    focus(&other);
                    harness.pump();
                    focus(&editor);
                }
                harness.pump();
                compose("");
                let seen = harness.text("seen").unwrap_or_default();
                let times = seen.matches("text word").count();
                assert_eq!(times, 1, "in one turn: {one_turn}: {seen}");
            });
        });
    }
}

/// A text target and nothing else that takes the focus: it is disabled
/// until a click. The label says what it heard.
struct Late {
    ready: bool,
    seen: Vec<String>,
}

impl Component for Late {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { ready: false, seen: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::label("seen", self.seen.join("\n")), editor([]).disabled(!self.ready)],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.ready = true,
            Event::FocusGained { .. } => self.seen.push("gained".to_owned()),
            Event::TextInput { text, .. } => self.seen.push(format!("text {text}")),
            _ => {}
        }
    }
}

// With keys and no touch, Android gives the focus to a view that can take it
// again while nothing has it. In a render nobody heard, and what was typed
// there was dropped until the focus moved.
pub(super) fn a_target_a_render_gives_the_focus_is_typed_into(instrumentation: &Instrumentation) {
    let _keys = instrumentation.touch_mode(false);
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Late::new(()),
            Window::new("Late", Size::new(360, 400)),
        ));
        assert_eq!(focused(&harness), None, "there is nothing to focus");
        let target = harness.node("seen").expect("the label");
        harness
            .with_registry(|registry| registry.dispatch(WindowId::PRIMARY, Event::Click { target }))
            .expect("a click");
        harness.pump();
        let view = harness.expect("editor");
        let has = java(Class::Views, "hasFocus", "(Landroid/view/View;)Z", &[Arg::Obj(&view)]);
        assert!(has.bool(), "Android gave it the focus");
        assert_eq!(focused(&harness), harness.node("editor"), "keys are for it");
        assert_eq!(harness.text("seen").as_deref(), Some("gained"), "it hears so once");
        let typed = java(
            Class::Instrumentation,
            "ime",
            "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;)Z",
            &[Arg::Obj(&view), Arg::Str("he"), Arg::Str("hello")],
        );
        assert!(typed.bool(), "it offers a connection");
        harness.pump();
        let seen = harness.text("seen").unwrap_or_default();
        assert!(seen.contains("text hello"), "{seen}");
    });
}

/// An editor that draws its text, or two; a click takes the first away, and
/// another one shows it again. The label says what they heard.
struct Taken {
    two: bool,
    away: bool,
    seen: Vec<String>,
}

impl Component for Taken {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { two: false, away: false, seen: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let drawn = |key: &str| {
            let size = LayoutStyle::new().height(SizeMode::Fixed(60)).width(SizeMode::Fixed(200));
            Node::canvas(key, DrawList::new(), size).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).name(key).focusable(true),
            )
        };
        let mut children = vec![Node::label("seen", self.seen.join(", "))];
        if !self.away {
            children.push(drawn("first"));
        }
        if self.two {
            children.push(drawn("second"));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        let key = |target: Option<NodeId>| target.and_then(NodeId::local_key).unwrap_or_default();
        self.seen.push(match event {
            Event::Click { .. } => {
                self.away = !self.away;
                return;
            }
            Event::FocusGained { target } => format!("{} gained", key(Some(target))),
            Event::FocusLost { target } => format!("{} lost", key(Some(target))),
            Event::Composition { target, composition } => match composition {
                Composition::Started => format!("{} compose", key(target)),
                Composition::Updated { text, .. } => format!("{} composing {text}", key(target)),
                Composition::Committed { text } => format!("{} committed {text}", key(target)),
                Composition::Cancelled => format!("{} cancelled", key(target)),
            },
            Event::TextInput { text, .. } => format!("text {text}"),
            _ => return,
        });
    }
}

// A render that takes an editor away with a word open in it: its component
// heard of neither the word's end nor the focus's.
pub(super) fn an_editor_taken_away_in_a_word_says_so_once(instrumentation: &Instrumentation) {
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    // Android gives the focus to the next editor, if there is one, while the
    // view goes.
    for (touch, two) in [(true, false), (true, true), (false, true)] {
        let how = format!("by touch: {touch}, another editor: {two}");
        let _mode = instrumentation.touch_mode(touch);
        on_main(move || {
            keep(Harness::launch(Application::new(
                Taken { two, ..Taken::new(()) },
                Window::new("Taken", Size::new(360, 400)),
            )));
        });
        instrumentation.wait_idle();
        no_keyboard(instrumentation, &how);
        if touch {
            instrumentation.tap(&view("first"));
            assert!(keyboard_is(instrumentation, true), "a tap shows it");
        } else {
            on_main(|| {
                with_kept(|harness| {
                    let first = harness.expect("first");
                    java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&first)]);
                    harness.pump();
                });
            });
        }
        let click = |harness: &Harness| {
            let target = harness.node("seen").expect("the label");
            harness
                .with_registry(|registry| {
                    registry.dispatch(WindowId::PRIMARY, Event::Click { target })
                })
                .expect("a click");
            harness.pump();
        };
        let late = |harness: &Harness, view: &JavaRef, what: &str| {
            let word = [Arg::Obj(view), Arg::Str(what), Arg::Str("late"), Arg::Int(0), Arg::Int(0)];
            java(
                Class::Instrumentation,
                "type",
                "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;II)Ljava/lang/String;",
                &word,
            );
            harness.pump();
        };
        let said = move || on_main(|| with_kept(|h| h.text("seen").unwrap_or_default()));
        on_main(move || {
            with_kept(|harness| {
                let first = harness.expect("first");
                let held = java(
                    Class::Instrumentation,
                    "composeHeld",
                    "(Landroid/view/View;Ljava/lang/String;)Z",
                    &[Arg::Obj(&first), Arg::Str("word")],
                );
                assert!(held.bool(), "the editor offers a connection");
                harness.pump();
                click(harness);
                late(harness, &first, "commit");
                late(harness, &first, "finish");
            });
        });
        instrumentation.wait_idle();
        let mut heard = "first gained, first compose, first composing word, first cancelled, \
                         first lost"
            .to_owned();
        if two {
            heard.push_str(", second gained");
        }
        assert_eq!(said(), heard, "{how}");
        if touch {
            assert!(keyboard_is(instrumentation, two), "it is there to type with: {how}");
        }
        on_main(move || with_kept(click));
        instrumentation.wait_idle();
        assert_eq!(said(), heard, "shown again, {how}");
        let has = on_main(|| with_kept(|harness| focused(harness).and_then(NodeId::local_key)));
        assert_eq!(has.as_deref(), two.then_some("second"), "{how}");
    }
}

/// What can take the focus with keys: a plain container, one whose text is
/// only read, a canvas and a container that take text, and a button in the
/// last.
struct Targets {
    clicks: u32,
}

impl Component for Targets {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { clicks: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let row = LayoutStyle::new().height(SizeMode::Fixed(48));
        let named = |role| AccessibilityInfo::new(role).name("Target").focusable(true);
        Node::column(
            "root",
            [
                Node::label("clicks", format!("{}", self.clicks)),
                Node::column_with_layout("plain", [], row, ColumnStyle::default())
                    .with_accessibility(named(AccessibilityRole::Group)),
                Node::column_with_layout("log", [], row, ColumnStyle::default())
                    .with_accessibility(named(AccessibilityRole::TextInput).read_only(true)),
                Node::canvas("canvas", DrawList::new(), row.width(SizeMode::Fixed(200)))
                    .with_accessibility(named(AccessibilityRole::TextInput)),
                editor([Node::button("inside", "Inside")]),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

fn launch_targets(instrumentation: &Instrumentation) {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Targets::new(()),
            Window::new("Targets", Size::new(360, 400)),
        )));
    });
    instrumentation.wait_idle();
}

/// The view of `key` in the kept harness.
fn view(key: &'static str) -> JavaRef {
    on_main(move || with_kept(|harness| harness.expect(key)))
}

/// Whether the backend showed the soft keyboard for a custom text target.
fn keyboard_shown(harness: &Harness) -> bool {
    harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].input.keyboard_shown)
}

/// Waits until the system shows its keyboard, or shows it no more; whether it
/// came to that. Once it shows none, the next touch does not fall on it.
pub(super) fn keyboard_is(instrumentation: &Instrumentation, shown: bool) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let said = format!("mInputShown={shown}");
    while !instrumentation.shell("dumpsys input_method").contains(&said) {
        if std::time::Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !shown {
        no_touch_falls_on_the_keyboard(instrumentation);
    }
    true
}

/// Waits until the keyboard's window takes no touch any more. Android 8 says
/// that it shows no keyboard (`mInputShown`) as it asks the keyboard to hide;
/// until that has taken its window away, a touch there falls on it, and
/// Android refuses it to a test. What deals the touches out is asked, as the
/// list of windows is without the keyboard a little before that is.
///
/// One that stays is not this wait's to judge: a touch that it then takes
/// says so itself ([`Instrumentation::tap`]).
fn no_touch_falls_on_the_keyboard(instrumentation: &Instrumentation) {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while crate::on_screen::touches_reach_the_keyboard(&instrumentation.shell("dumpsys input"))
        && std::time::Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What decides whether Android shows a keyboard, for a test that saw none.
fn about_the_keyboard(instrumentation: &Instrumentation) -> String {
    let setting = |name: &str| instrumentation.shell(&format!("settings get secure {name}"));
    let ours = super::services::package();
    let device = instrumentation.device(&ours);
    let config = crate::on_screen::config(&instrumentation.shell("am get-config"), device);
    let about = crate::on_screen::about_the_keyboard(
        &setting("default_input_method"),
        &instrumentation.shell("dumpsys window -a"),
        &instrumentation.shell("dumpsys input_method"),
        device,
    );
    let hard = setting("show_ime_with_hard_keyboard");
    format!("{config}; show_ime_with_hard_keyboard {}; {about}", hard.trim())
}

/// Has the backend forget that it was told of a keyboard.
fn forget_keyboard(harness: &Harness) {
    harness.with_registry(|registry| {
        let runtime = registry.windows.get_mut(&WindowId::PRIMARY).expect("the window");
        runtime.input.keyboard_shown = false;
    });
}

/// Whether the backend was told that the keyboard is shown.
fn told_of_keyboard() -> bool {
    on_main(|| {
        with_kept(|harness| {
            harness.pump();
            keyboard_shown(harness)
        })
    })
}

/// Has the system hide its keyboard, as nothing of an earlier test or step
/// may bring it back. It is asked at each look, as it may hear nobody at
/// first: the input method manager hides no keyboard for a window it serves
/// no view of, and the window hides, before Android 16, only one it has heard
/// of. The system says that a keyboard is shown before it tells the window.
pub(super) fn no_keyboard(instrumentation: &Instrumentation, before: &str) {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        on_main(|| {
            with_kept(|harness| {
                let root = harness.root().expect("the window has a root");
                java(Class::Input, "hide", "(Landroid/view/View;)V", &[Arg::Obj(&root)]);
            });
        });
        if instrumentation.shell("dumpsys input_method").contains("mInputShown=false") {
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "{before}: a keyboard stays that was to go before: {}",
            about_the_keyboard(instrumentation)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    no_touch_falls_on_the_keyboard(instrumentation);
}

// Android refuses the keyboard to a view it serves no input method: its
// window has not got the focus. The tap was forgotten then: the target had
// the focus and nothing to type with, while the backend took the keyboard
// for shown.
pub(super) fn a_tap_before_the_window_has_the_focus_shows_the_keyboard_then(
    instrumentation: &Instrumentation,
) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    for key in ["canvas", "editor"] {
        // A view that is served for the first time gets a connection with
        // the window's focus. One that had it keeps its own, and hears of
        // the focus only; Android 15 and 17 still serve it, and take the tap
        // for later. Android 15 drops it again when the keyboard that was
        // hidden before is only now gone, as the test does here itself. And a
        // window that has the focus, and only now may have a keyboard, tells
        // its view nothing but to connect.
        for when in ["first", "again, and dropped", "again", "with the focus"] {
            let case = format!("{key}, {when}");
            let again = when.starts_with("again");
            launch_targets(instrumentation);
            if again {
                // On a small screen the tap would fall on the last one's.
                no_keyboard(instrumentation, &case);
                instrumentation.tap(&view(key));
                assert!(keyboard_is(instrumentation, true), "{case}: a tap shows it");
            }
            no_keyboard(instrumentation, &case);
            let told = told_of_keyboard();
            assert_eq!(told, again, "{case}: only that tap is told of");
            on_main(|| with_kept(forget_keyboard));
            let (window, keys) = if when == "with the focus" {
                (None, Some(instrumentation.past_keyboard()))
            } else {
                (Some(instrumentation.without_window_focus()), None)
            };
            instrumentation.tap(&view(key));
            let early = told_of_keyboard();
            let target = view(key);
            let served = on_main(move || {
                java(
                    Class::Instrumentation,
                    "served",
                    "(Landroid/view/View;)Z",
                    &[Arg::Obj(&target)],
                )
                .bool()
            });
            // Android 8 serves the view at once in a window that has the focus.
            let at_once = when == "with the focus" && instrumentation.api_level() < 28;
            assert!(again || at_once || !served, "{case}: Android serves it no input method yet");
            let has = on_main(|| with_kept(|harness| focused(harness).and_then(NodeId::local_key)));
            assert_eq!(has.as_deref(), Some(key), "{case}: the tap gave it the focus");
            if when == "again, and dropped" {
                no_keyboard(instrumentation, &case);
            }
            drop((window, keys));
            assert!(
                keyboard_is(instrumentation, true),
                "{case}: the keyboard comes later: {}",
                about_the_keyboard(instrumentation)
            );
            assert!(at_once || !early, "{case}: nobody is told of one that is not there yet");
            assert!(told_of_keyboard(), "{case}: and is told of the one that came");
        }
    }
}

// Android hides no keyboard at the request of a window it serves no view of:
// one that had only just come when its text target went stayed. What a person
// meets every day, a field that has the keyboard and goes away, is
// `an_editor_taken_away_in_a_word_says_so_once`, on every version.
pub(super) fn a_keyboard_goes_when_nothing_is_left_to_type_in(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    launch_targets(instrumentation);
    no_keyboard(instrumentation, "at the start");
    // Served, and gone: a window that opened with nothing in focus would have
    // its root served in its place.
    on_main(|| {
        with_kept(|harness| {
            let editor = harness.expect("editor");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&editor)]);
            harness.pump();
        });
    });
    instrumentation.wait_idle();
    launch_targets(instrumentation);
    let shown = on_main(|| {
        with_kept(|harness| {
            assert_eq!(focused(harness), None, "nothing has the focus");
            let root = harness.root().expect("the window has a root");
            java(Class::Probe, "showKeyboard", "(Landroid/view/View;)Z", &[Arg::Obj(&root)]).bool()
        })
    });
    if !shown {
        super::harness::skip(
            "before Android 16 no keyboard can be shown for a window with no view to type in",
        );
    }
    assert!(
        keyboard_is(instrumentation, true),
        "the keyboard asked for did not come in 10 s: {}",
        about_the_keyboard(instrumentation)
    );
    on_main(|| {
        with_kept(|harness| {
            // As when a tap's report arrives after its target went.
            harness.with_registry(|registry| {
                crate::input::keyboard_asked(registry, WindowId::PRIMARY);
            });
        });
    });
    assert!(keyboard_is(instrumentation, false), "it goes, with no view that is typed in");
}

/// A text target, a field, or both; a click leaves what `then` says, and asks
/// for the focus at `asks`.
struct Handed {
    target: bool,
    field: bool,
    then: (bool, bool),
    asks: Option<&'static str>,
    input: Option<InputRequests>,
}

impl Component for Handed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { target: true, field: false, then: (false, false), asks: None, input: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut nodes = vec![Node::label("done", "done")];
        nodes.extend(self.target.then(|| editor([])));
        nodes.extend(self.field.then(|| Node::text_input("name", "typed")));
        Node::column("root", nodes)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            (self.target, self.field) = self.then;
            if let (Some(input), Some(key)) = (&self.input, self.asks) {
                input.focus(key);
            }
        }
    }
}

/// Shows `handed` and taps `key` in it: the keyboard is there for that.
fn type_in(
    instrumentation: &Instrumentation,
    case: &str,
    key: &'static str,
    handed: impl FnOnce() -> Handed + Send + 'static,
) {
    on_main(move || {
        let window = Window::new("Handed", Size::new(360, 400));
        keep(Harness::launch(Application::new(handed(), window)));
    });
    instrumentation.wait_idle();
    no_keyboard(instrumentation, case);
    instrumentation.tap(&view(key));
    has_keyboard(instrumentation, case, &view(key));
}

/// Waits until the system shows its keyboard and the window of `view` has it.
fn has_keyboard(instrumentation: &Instrumentation, case: &str, view: &JavaRef) {
    let heard = view.clone();
    let has = keyboard_is(instrumentation, true)
        && instrumentation.comes_true(Duration::from_secs(5), move || {
            java(Class::Probe, "hasKeyboard", "(Landroid/view/View;)Z", &[Arg::Obj(&heard)]).bool()
        });
    assert!(has, "{case}: a tap shows the keyboard: {}", about_the_keyboard(instrumentation));
}

/// Clicks the label of [`Handed`].
fn hand_over(harness: &Harness) {
    let target = harness.node("done").expect("the label");
    harness
        .with_registry(|registry| registry.dispatch(WindowId::PRIMARY, Event::Click { target }))
        .expect("a click");
    harness.pump();
}

fn take_focus(view: &JavaRef) {
    java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(view)]);
}

/// The keyboard in the window of `over` stays while `act` runs and after it:
/// it does not go down and come up again either.
fn keyboard_stays(
    instrumentation: &Instrumentation,
    case: &str,
    over: &JavaRef,
    act: impl FnOnce(),
) {
    let over = over.clone();
    on_main(move || {
        java(Class::Probe, "watchKeyboard", "(Landroid/view/View;)V", &[Arg::Obj(&over)]);
    });
    act();
    // Long enough for one that is asked to go to have gone.
    std::thread::sleep(Duration::from_secs(1));
    let went = on_main(|| java(Class::Probe, "keyboardWent", "()I", &[]).int());
    let shown = instrumentation.shell("dumpsys input_method").contains("mInputShown=true");
    assert!(
        shown && went == 0,
        "{case}: the keyboard went {went} times, and is shown: {shown}; {}",
        about_the_keyboard(instrumentation)
    );
}

// Android puts the keyboard away when the view it serves goes, but it may have
// forgotten which that is. The backend asked for nothing, as it had forgotten
// who had the focus: a keyboard stayed over a screen with nothing to type in.
pub(super) fn a_keyboard_goes_with_the_target_it_came_for(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    type_in(instrumentation, "the target goes", "editor", || Handed::new(()));
    assert!(told_of_keyboard(), "the backend is told of it");
    on_main(|| with_kept(hand_over));
    assert!(keyboard_is(instrumentation, false), "it goes with its target");
    assert!(!told_of_keyboard(), "and the backend counts on none");

    // What Android forgets cannot be had at will. What comes of it can, from
    // Android 16: a keyboard with no view served. The rest is what the tap
    // before and the render that took the target left.
    let shown = on_main(|| {
        with_kept(|harness| {
            let root = harness.root().expect("the window has a root");
            java(Class::Probe, "showKeyboard", "(Landroid/view/View;)Z", &[Arg::Obj(&root)]).bool()
        })
    });
    if !shown {
        return;
    }
    has_keyboard(instrumentation, "with no view served", &view("done"));
    on_main(|| {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                let runtime = registry.windows.get_mut(&WindowId::PRIMARY).expect("the window");
                runtime.input.keyboard_shown = true;
            });
            crate::backend::post(Work::FocusMoved(WindowId::PRIMARY));
            harness.pump();
        });
    });
    assert!(
        keyboard_is(instrumentation, false),
        "one that Android forgot goes too: {}",
        about_the_keyboard(instrumentation)
    );
}

// The backend hides a keyboard it was told of when its target loses the focus.
// Where a person goes on to type elsewhere, it is that field's now.
pub(super) fn a_keyboard_stays_for_what_is_typed_in_next(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    for (from, to) in [("editor", "name"), ("name", "editor")] {
        for how in ["in the same render", "right after the render", "by a tap", "asked for"] {
            let case = format!("from {from} to {to}, {how}");
            let goes = how.ends_with("render");
            type_in(instrumentation, &case, from, move || Handed {
                target: from == "editor" || !goes,
                field: from == "name" || !goes,
                then: (to == "editor" || !goes, to == "name" || !goes),
                asks: (how != "right after the render").then_some(to),
                input: None,
            });
            let root = on_main(|| with_kept(|harness| harness.root().expect("a root")));
            keyboard_stays(instrumentation, &case, &root, || {
                if how == "by a tap" {
                    instrumentation.tap(&view(to));
                } else {
                    on_main(move || {
                        with_kept(|harness| {
                            hand_over(harness);
                            if how == "right after the render" {
                                take_focus(&harness.expect(to));
                            }
                        });
                    });
                }
            });
            let has = on_main(|| with_kept(|harness| focused(harness).and_then(NodeId::local_key)));
            assert_eq!(has.as_deref(), Some(to), "{case}: it has the focus");
        }
    }
}

/// Something to type in that is not the application's, until the answer goes
/// (`RnProbe.hostsField`).
struct HostsField(JavaRef);

impl HostsField {
    fn new(instrumentation: &Instrumentation, at: &'static str) -> Self {
        let field = on_main(move || {
            java(
                Class::Probe,
                "hostsField",
                "(Landroid/app/Activity;Ljava/lang/String;)Landroid/view/View;",
                &[Arg::Obj(&super::harness::test_activity()), Arg::Str(at)],
            )
            .obj()
            .expect("the field")
        });
        let field = Self(field);
        let there = instrumentation.comes_true(Duration::from_secs(5), || {
            java(Class::Probe, "hostsFieldIsThere", "()Z", &[]).bool()
        });
        assert!(there, "the host's field did not come");
        field
    }
}

impl Drop for HostsField {
    fn drop(&mut self) {
        on_main(|| java(Class::Probe, "endHostsField", "()V", &[]));
    }
}

// An application shown in another's screen shares its window, and so do two of
// its own; a dialog of the host's lies over it. The keyboard of what is typed
// in there is not this root's to hide.
pub(super) fn a_keyboard_of_a_field_that_is_not_ours_stays(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    for (at, how) in [
        ("beside", "tapped"),
        ("beside", "focused"),
        ("beside", "focused as the target goes"),
        ("another root", "tapped"),
        ("another root", "focused"),
        ("another root", "focused as the target goes"),
        ("over", "as the target goes"),
    ] {
        let case = format!("{at}, {how}");
        type_in(instrumentation, &case, "editor", || Handed::new(()));
        let host = HostsField::new(instrumentation, at);
        if at == "over" {
            // That of the target goes first. A window this small is not told.
            std::thread::sleep(Duration::from_secs(1));
            assert!(
                keyboard_is(instrumentation, true),
                "{case}: the dialog has the keyboard: {}",
                about_the_keyboard(instrumentation)
            );
        }
        keyboard_stays(instrumentation, &case, &host.0, || {
            if how == "tapped" {
                instrumentation.tap(&host.0);
                return;
            }
            let field = host.0.clone();
            on_main(move || {
                if how.ends_with("goes") {
                    with_kept(hand_over);
                }
                if how.starts_with("focused") {
                    take_focus(&field);
                }
            });
        });
        drop(host);
    }
}

/// The safe area the application was told of (main thread).
fn safe_area() -> EdgeInsets {
    with_kept(|harness| {
        harness.with_application(|application| {
            application.environment_for(WindowId::PRIMARY, &keys::SAFE_AREA)
        })
    })
}

// CI's Android 15 told a test of the environment of a keyboard that an earlier
// one had. Whether an application hears that it has gone: the content would
// stay above a keyboard that nobody sees.
pub(super) fn the_safe_area_is_whole_again_once_the_keyboard_has_gone(
    instrumentation: &Instrumentation,
) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    let soon = Duration::from_secs(5);
    let covers = || on_main(super::host_keys::covers);
    // Under another application nothing in the window is typed in. Before
    // Android 11 `hide` cannot do it there: it needs a view that is.
    let ways = if instrumentation.api_level() < 30 { 1 } else { 2 };
    for gone in ["it was hidden", "it was hidden under another application"].into_iter().take(ways)
    {
        launch_targets(instrumentation);
        no_keyboard(instrumentation, &format!("{gone}, at the start"));
        let told = instrumentation
            .comes_true(soon, || super::host_keys::covers().ends_with("keyboard [0, 0, 0, 0]"));
        assert!(told, "a keyboard that was hidden covers the window: {}", covers());
        // A new application hears of its window's insets after the next layout.
        let heard = instrumentation.comes_true(soon, || safe_area().top > 0);
        assert!(heard, "the application was told of no insets ({})", covers());
        let without = on_main(safe_area);

        instrumentation.tap(&view("editor"));
        assert!(
            keyboard_is(instrumentation, true),
            "{gone}: a tap shows the keyboard: {}",
            about_the_keyboard(instrumentation)
        );
        let grown = instrumentation.comes_true(soon, move || safe_area().bottom > without.bottom);
        assert!(grown, "{gone}: {:?} with a keyboard ({})", on_main(safe_area), covers());

        if gone != "it was hidden" {
            launch_targets(instrumentation);
        }
        no_keyboard(instrumentation, gone);
        let whole = instrumentation.comes_true(soon, move || safe_area() == without);
        assert!(
            whole,
            "{gone}, and the application is told {:?}, not {without:?} ({})",
            on_main(safe_area),
            covers()
        );
    }
}

// Asking again later is only right while the person still wants it.
pub(super) fn a_keyboard_that_came_too_late_does_not_come(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    for given_up in ["the focus left", "back", "left for the launcher"] {
        launch();
        instrumentation.wait_idle();
        no_keyboard(instrumentation, given_up);
        let without = instrumentation.without_window_focus();
        instrumentation.tap(&view("editor"));
        match given_up {
            "the focus left" => on_main(|| {
                with_kept(|harness| {
                    let editor = harness.expect("editor");
                    java(
                        Class::Probe,
                        "leaveNothingFocused",
                        "(Landroid/view/View;)V",
                        &[Arg::Obj(&editor)],
                    );
                    harness.pump();
                    assert_eq!(focused(harness), None, "nothing has the focus");
                    // Back again, and nobody tapped.
                    java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&editor)]);
                });
            }),
            "back" => on_main(|| {
                let activity = [Arg::Obj(&super::harness::test_activity())];
                java(Class::Instrumentation, "goBack", "(Landroid/app/Activity;)V", &activity);
                with_kept(|harness| {
                    harness.pump();
                    assert_eq!(harness.text("depth").as_deref(), Some("1"), "it went back");
                });
            }),
            _ => instrumentation.leave_and_return(),
        }
        let has = on_main(|| {
            with_kept(|harness| {
                harness.pump();
                focused(harness).and_then(NodeId::local_key)
            })
        });
        assert_eq!(has.as_deref(), Some("editor"), "{given_up}: it has the focus");
        drop(without);
        // Long enough for one that was asked for to be there.
        std::thread::sleep(Duration::from_secs(1));
        assert!(keyboard_is(instrumentation, false), "{given_up}: no keyboard comes");
        assert!(!told_of_keyboard(), "{given_up}: and nobody is told of one");
    }
}

// The keyboard a person put away came back with a drag over the target that
// has the focus; a tap is what asks for it.
pub(super) fn back_hides_the_keyboard_and_only_a_tap_brings_it_again(
    instrumentation: &Instrumentation,
) {
    const KEYCODE_BACK: i32 = 4;
    let _touch = instrumentation.touch_mode(true);
    // An emulator has a hardware keyboard, and shows none then.
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    let shows = |wanted: bool| keyboard_is(instrumentation, wanted);
    launch_targets(instrumentation);
    instrumentation.tap(&view("editor"));
    assert!(shows(true), "a tap shows the keyboard");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asserts on the effect below, not on what the call returns"
    )]
    let _ = call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(KEYCODE_BACK)]);
    assert!(shows(false), "back hides it");
    let has = || on_main(|| with_kept(|harness| focused(harness).and_then(NodeId::local_key)));
    assert_eq!(has().as_deref(), Some("editor"), "and leaves the focus");
    instrumentation.drag(&view("editor"));
    // Long enough for one that was asked for to be there.
    std::thread::sleep(Duration::from_secs(1));
    assert!(shows(false), "a drag leaves it hidden");
    instrumentation.tap(&view("editor"));
    assert!(shows(true), "a tap brings it again");
}

/// A field that a click removes, beside a text target.
struct Submitted {
    done: bool,
}

impl Component for Submitted {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { done: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::label("done", format!("{}", self.done)), editor([])];
        if !self.done {
            children.push(Node::text_input("name", "typed"));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        self.done |= matches!(event, Event::Click { .. });
    }
}

// Android gives the focus to something else when what had it is removed, in
// touch mode too: the keyboard opened over a screen nobody tapped.
pub(super) fn a_focus_no_person_gave_shows_no_keyboard(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    // With a tap right after, before the components heard of the focus, the
    // keyboard is shown, and stays.
    for tapped in [false, true] {
        on_main(move || {
            let harness = Harness::launch(Application::new(
                Submitted::new(()),
                Window::new("Submitted", Size::new(360, 400)),
            ));
            let name = harness.expect("name");
            java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&name)]);
            harness.pump();
            assert_eq!(focused(&harness), harness.node("name"), "the field has the focus");
            let target = harness.node("done").expect("the label");
            let window = WindowId::PRIMARY;
            harness
                .with_registry(|registry| registry.dispatch(window, Event::Click { target }))
                .expect("a click");
            if tapped {
                let root = [Arg::Obj(&harness.root().expect("the window has a root"))];
                let tag = java(Class::Views, "focusedTag", "(Landroid/view/View;)I", &root).int();
                let event = crate::protocol::EV_KEYBOARD;
                crate::backend::post(Work::ViewEvent {
                    window,
                    tag,
                    event,
                    a: 0,
                    b: 0,
                    text: None,
                });
            }
            harness.pump();
            assert_eq!(focused(&harness), harness.node("editor"), "Android gave it the focus");
            assert_eq!(keyboard_shown(&harness), tapped, "only a tap shows the keyboard");
        });
    }
}

/// A text target that is disabled as it gains the focus and enabled as it
/// loses it, [`Restless::MOST`] times: without an end, a backend that never
/// lets go would hang the suite in place of failing it.
struct Restless {
    ready: bool,
    moves: u32,
}

impl Restless {
    const MOST: u32 = 100;
}

impl Component for Restless {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { ready: false, moves: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::label("moves", format!("{}", self.moves)), editor([]).disabled(!self.ready)],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.ready = true,
            Event::FocusGained { .. } | Event::FocusLost { .. } if self.moves < Self::MOST => {
                self.moves += 1;
                self.ready = matches!(event, Event::FocusLost { .. });
            }
            _ => {}
        }
    }
}

// Each answer moved the focus again, and all of it ran in one turn of the
// main looper: input and frames never got theirs.
pub(super) fn a_focus_that_never_rests_leaves_the_looper_its_turns(
    instrumentation: &Instrumentation,
) {
    // With keys, Android gives an enabled target the focus.
    let _keys = instrumentation.touch_mode(false);
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Restless::new(()),
            Window::new("Restless", Size::new(360, 400)),
        ));
        let target = harness.node("moves").expect("the label");
        harness
            .with_registry(|registry| registry.dispatch(WindowId::PRIMARY, Event::Click { target }))
            .expect("a click");
        // A few turns.
        harness.pump();
        let moves: u32 = harness.text("moves").and_then(|text| text.parse().ok()).expect("moves");
        assert!(moves > 0, "the focus moved");
        assert!(moves < Restless::MOST / 2, "{moves} moves in a few turns");
    });
}

// Only a tap showed the keyboard: with a remote or a D-pad nothing did, where
// a native field shows it for the centre key.
pub(super) fn the_centre_key_shows_the_keyboard_for_a_custom_text_target(
    instrumentation: &Instrumentation,
) {
    const KEYCODE_DPAD_CENTER: i32 = 23;
    let _keys = instrumentation.touch_mode(false);
    // An emulator has a hardware keyboard, and shows none then.
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    launch_targets(instrumentation);
    let focus = |key: &'static str| {
        on_main(move || {
            with_kept(|harness| {
                let view = harness.expect(key);
                java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&view)]);
                harness.pump();
                assert_eq!(focused(harness), harness.node(key), "{key} has the focus");
            });
        });
        instrumentation.wait_idle();
    };
    let press = |down| {
        let args = [Arg::Int(KEYCODE_DPAD_CENTER), Arg::Bool(down)];
        call(&instrumentation.0, "key", "(IZ)V", &args).expect("a key");
        instrumentation.wait_idle();
    };
    for key in ["editor", "canvas"] {
        no_keyboard(instrumentation, key);
        focus(key);
        on_main(|| with_kept(forget_keyboard));
        press(true);
        assert!(!told_of_keyboard(), "{key}: not before it is let go");
        press(false);
        assert!(keyboard_is(instrumentation, true), "{key}: the centre key shows the keyboard");
        assert!(told_of_keyboard(), "{key}: and the backend is told");
    }
    no_keyboard(instrumentation, "inside");
    focus("inside");
    on_main(|| with_kept(forget_keyboard));
    press(true);
    focus("editor");
    press(false);
    // Long enough for one that was asked for to be there.
    std::thread::sleep(Duration::from_secs(1));
    assert!(!told_of_keyboard(), "a key that went down on a button asks for none");
    assert!(keyboard_is(instrumentation, false), "and none comes");
}

// On a phone without a keyboard a custom text target never had the focus:
// it could not take it in touch mode, and no tap gave it.
pub(super) fn a_tap_gives_a_custom_text_target_the_focus(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    launch_targets(instrumentation);
    let state = || {
        on_main(|| {
            with_kept(|harness| {
                harness.pump();
                let key = focused(harness).and_then(NodeId::local_key);
                (key, keyboard_shown(harness), harness.text("clicks").unwrap_or_default())
            })
        })
    };
    let tap = |key: &'static str| {
        instrumentation.tap(&view(key));
        state()
    };
    let on = |key: &str| Some(key.to_owned());
    assert_eq!(tap("plain"), (None, false, "0".to_owned()), "a container that takes no text");
    assert_eq!(tap("log"), (None, false, "0".to_owned()), "one whose text is only read");
    assert_eq!(tap("inside"), (None, false, "1".to_owned()), "a button in one that does");
    instrumentation.drag(&view("editor"));
    assert_eq!(state(), (None, false, "1".to_owned()), "a drag over it");
    assert_eq!(tap("canvas"), (on("canvas"), true, "1".to_owned()), "a canvas");
    assert_eq!(tap("editor"), (on("editor"), true, "1".to_owned()), "a container");
    assert_eq!(tap("inside"), (on("editor"), true, "2".to_owned()), "the button in it, again");
    on_main(|| {
        with_kept(|harness| {
            let editor = harness.expect("editor");
            // A screen reader is told of nothing new: it taps where it is.
            assert!(!call(&editor, "isClickable", "()Z", &[]).expect("asked").bool());
            let typed = java(
                Class::Instrumentation,
                "ime",
                "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;)Z",
                &[Arg::Obj(&editor), Arg::Str("he"), Arg::Str("hello")],
            );
            assert!(typed.bool(), "it offers a connection");
        });
    });
}

// The first focus in a new activity hid a keyboard that was shown in the
// last one.
pub(super) fn a_new_activity_has_no_keyboard_of_the_last(instrumentation: &Instrumentation) {
    // With keys, Android would give the new views the focus at once.
    let _touch = instrumentation.touch_mode(true);
    launch_targets(instrumentation);
    instrumentation.tap(&view("editor"));
    on_main(|| {
        with_kept(|harness| {
            harness.pump();
            assert!(keyboard_shown(harness), "the editor has the keyboard");
            let root = harness.root().expect("the window has a root");
            harness
                .with_registry(|registry| {
                    let activity = super::harness::test_activity();
                    registry.attach_activity(WindowId::PRIMARY, activity, root, None)
                })
                .expect("attached again");
            harness.pump();
            assert!(!keyboard_shown(harness), "it is not shown for a view of this one");
            assert_eq!(focused(harness), None, "nothing has the focus yet");
        });
    });
}

// U41b, R4 on Android: a press while a word was composed left it composing, and
// the component heard the press and then the whole word, at the new caret.
pub(super) fn a_press_commits_what_is_composed_before_it(_: &Instrumentation) {
    for pressed in ["editor", "pad"] {
        on_main(move || {
            keep(Harness::launch(Application::new(
                Recorder { pressed: true, ..Recorder::new(()) },
                Window::new("Input", Size::new(360, 400)),
            )));
            with_kept(|harness| {
                let editor = harness.expect("editor");
                java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&editor)]);
                harness.settle();
                let seen = || {
                    harness.pump();
                    harness.text("seen").unwrap_or_default()
                };
                // Composes; with no text, the keyboard finishes what it composed.
                let compose = |text: &str| {
                    let held = java(
                        Class::Instrumentation,
                        "composeHeld",
                        "(Landroid/view/View;Ljava/lang/String;)Z",
                        &[Arg::Obj(&editor), Arg::Str(text)],
                    );
                    assert!(held.bool(), "the editor offers a connection");
                };
                // `ACTION_DOWN` and `ACTION_UP` of a mouse, with its first button.
                let mouse = |action: i32, buttons: i32| {
                    java(
                        Class::Probe,
                        "mouse",
                        "(Ldev/rustnative/android/RnActivity;Landroid/view/View;FFIIJJ)Z",
                        &[
                            Arg::Obj(&super::harness::test_activity()),
                            Arg::Obj(&harness.expect(pressed)),
                            Arg::Float(0.0),
                            Arg::Float(0.0),
                            Arg::Int(action),
                            Arg::Int(buttons),
                            Arg::Long(1_000),
                            Arg::Long(1_000),
                        ],
                    );
                };
                compose("word");
                let composed = "compose\ncomposing word";
                assert_eq!(seen(), composed);
                // With nothing run in between, as a person may be that quick.
                mouse(0, 1);
                let once = format!("{composed}\ncommitted word\ntext word\npress");
                assert_eq!(seen(), once, "pressed: {pressed}");
                compose("");
                assert_eq!(seen(), once, "the keyboard finishes it afterwards: {pressed}");
                let text = java(
                    Class::Instrumentation,
                    "type",
                    "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;II)Ljava/lang/String;",
                    &[Arg::Obj(&editor), Arg::Str(""), Arg::Str(""), Arg::Int(0), Arg::Int(0)],
                );
                assert_eq!(text.string().as_deref(), Some(""), "nor is it told of it: {pressed}");
                mouse(1, 0);
                // What it composes next is a word of its own.
                java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&editor)]);
                harness.pump();
                compose("next");
                compose("");
                let next = "compose\ncomposing next\ncommitted next\ntext next";
                assert_eq!(seen(), format!("{once}\n{next}"), "and goes on: {pressed}");
            });
        });
    }
}

/// A custom text target in a view that scrolls.
struct Scrolled(Option<InputRequests>);

impl Component for Scrolled {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(None)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let tall = LayoutStyle::new().height(SizeMode::Fixed(3_000));
        Node::column_with_layout(
            "scroll",
            [
                Node::button("caret", "Caret"),
                editor([]),
                Node::column_with_layout("tall", [], tall, ColumnStyle::default()),
            ],
            LayoutStyle::new().height(SizeMode::Fixed(300)),
            ColumnStyle::default().overflow(Overflow::Scroll),
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0 = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let (Event::Click { .. }, Some(input)) = (event, &self.0) {
            input.set_caret_area("editor", Rect::new(12, 3, 2, 20));
        }
    }
}

// L6-F66: the input method was told of the caret when the application said
// where it is in its node, and not when the node itself moved.
pub(super) fn an_input_method_follows_the_caret_as_its_view_moves(
    instrumentation: &Instrumentation,
) {
    fn told() -> Vec<f32> {
        java(Class::Instrumentation, "caretFollowed", "()[F", &[]).floats()
    }
    fn follow(on: bool) {
        with_kept(|harness| {
            java(
                Class::Instrumentation,
                "followCaret",
                "(Landroid/view/View;Z)V",
                &[Arg::Obj(&harness.expect("editor")), Arg::Bool(on)],
            );
        });
    }
    on_main(|| {
        keep(Harness::launch(Application::new(
            Scrolled::new(()),
            Window::new("Scrolled", Size::new(360, 400)),
        )));
        with_kept(|harness| {
            java(
                Class::Views,
                "focus",
                "(Landroid/view/View;)V",
                &[Arg::Obj(&harness.expect("editor"))],
            );
            follow(true);
            assert!(told().is_empty(), "nothing is said before a caret is");
            harness.click("caret");
        });
    });
    let soon = Duration::from_secs(5);
    instrumentation.wait_for("the caret", soon, || !told().is_empty());
    let top = on_main(|| told()[1]);
    let moved = on_main(|| {
        with_kept(|harness| {
            let pixels = crate::units::to_px(10, harness.density());
            java(
                Class::Views,
                "scrollTo",
                "(Landroid/view/View;II)V",
                &[Arg::Obj(&harness.expect("scroll")), Arg::Int(0), Arg::Int(pixels)],
            );
            i16::try_from(pixels).map(f32::from).expect("a few pixels")
        })
    });
    instrumentation
        .wait_for("the caret's new place", soon, move || (top - told()[1] - moved).abs() < 0.5);
    let follows = || java(Class::Instrumentation, "followsCaret", "()Z", &[]).bool();
    assert!(on_main(follows));
    on_main(|| follow(false));
    assert!(!on_main(follows), "with nobody following, no frame does anything");
}

// Back on an activity whose application is over was taken and answered by
// nobody. That the activity then finishes would end the suite's own.
pub(super) fn back_is_taken_only_while_an_application_is_there(_: &Instrumentation) {
    launch();
    on_main(|| {
        let activity = with_kept(|harness| {
            harness.with_registry(|registry| {
                registry.windows[&rustnative_core::WindowId::PRIMARY].activity_id
            })
        });
        let back = |activity| crate::backend::back(activity, crate::protocol::BACK_STARTED, 0.0, 0);
        assert!(back(activity));
        assert!(!back(0), "an activity no window has");
        super::harness::stop_running();
        assert!(!back(activity), "the application is over");
    });
}
