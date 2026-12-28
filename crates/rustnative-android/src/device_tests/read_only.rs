//! Fields and controls that are only read (`AccessibilityInfo::read_only`), on
//! a real device: what the shared suites
//! (`rustnative_conformance::suites::read_only`) do not ask of every host.

use std::time::{Duration, Instant};

use rustnative_core::{
    AccessibleActionKind, Application, CalendarDate, Component, Control, Event, ItemExtent,
    LayoutStyle, Node, NodeId, Size, SizeMode, VirtualListStyle, VirtualRange, Window,
};

use super::harness::{Harness, Instrumentation, java, keep, on_main, with_kept};
use crate::jni_host::{Arg, Class, Ret, call};

/// Every kind of field a person types in, and what each holds at first.
const FIELDS: [(&str, &str); 4] =
    [("line", "read me"), ("secret", "hunter2"), ("lines", "one\ntwo"), ("number", "5")];

/// One field of every kind, all read-only or none of them, and a field that
/// never is.
struct Fields {
    read_only: bool,
    masked: bool,
    held: [String; 4],
    least: i64,
    heard: Vec<String>,
}

impl Component for Fields {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let held = FIELDS.map(|(_, text)| text.to_owned());
        Self { read_only: false, masked: true, held, least: 0, heard: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let [line, secret, lines, number] = &self.held;
        let fields = [
            Node::text_input("line", line.clone()),
            Node::text_input("secret", secret.clone()).masked(self.masked),
            Node::control("lines", Control::MultilineText { value: lines.clone() }),
            Node::control(
                "number",
                Control::Spinner { value: number.parse().unwrap(), min: self.least, max: 100 },
            ),
        ];
        let fields = fields.into_iter().map(|field| {
            let info = field.accessibility().clone().read_only(self.read_only);
            field.with_accessibility(info)
        });
        let around = [
            Node::button("flip", "Flip"),
            Node::label("heard", self.heard.join("; ")),
            Node::text_input("other", ""),
        ];
        let below = [Node::button("show", "Show"), Node::button("both", "Both")];
        Node::column("root", around.into_iter().chain(fields).chain(below))
    }
    fn update(&mut self, event: Event) {
        let (target, text) = match event {
            Event::Click { target, .. } => {
                self.read_only ^= target != NodeId::from_key("show");
                self.masked ^= target != NodeId::from_key("flip");
                return;
            }
            Event::TextChanged { target, value } => (target, value),
            Event::ValueChanged { target, value } => (target, value.to_string()),
            Event::AccessibilityAction { target, action, .. } => {
                self.heard.push(format!("{target:?} {action:?}"));
                return;
            }
            _ => return,
        };
        for (at, (key, _)) in FIELDS.iter().enumerate() {
            if target == NodeId::from_key(key) {
                self.heard.push(format!("{key} {text}"));
                self.held[at] = text;
                return;
            }
        }
    }
}

fn launch(least: i64) {
    on_main(move || {
        keep(Harness::launch(Application::new(
            Fields { least, ..Fields::new(()) },
            Window::new("Fields", Size::new(360, 640)),
        )));
    });
}

/// What a field holds, how much of it is selected, what is being composed in
/// it, whether a keyboard is shown for it, its input type, and whether it
/// shows dots (main thread).
fn entered(harness: &Harness, key: &str) -> Vec<String> {
    let view = [Arg::Obj(&harness.expect(key))];
    java(Class::Probe, "entered", "(Landroid/view/View;)[Ljava/lang/String;", &view).strings()
}

/// Enters `text` in the field `key` (main thread).
fn enter(harness: &Harness, key: &str, way: &str, text: &str) {
    let args = [Arg::Obj(&harness.expect(key)), Arg::Str(way), Arg::Str(text)];
    let signature = "(Landroid/view/View;Ljava/lang/String;Ljava/lang/String;)V";
    java(Class::Probe, "enter", signature, &args);
    harness.pump();
}

/// Gives the field `key` the focus, and says whether it took it (main
/// thread).
fn focus(harness: &Harness, key: &str) -> bool {
    let view = [Arg::Obj(&harness.expect(key))];
    let field =
        java(Class::Probe, "field", "(Landroid/view/View;)Landroid/widget/EditText;", &view)
            .obj()
            .expect("a field");
    let taken = call(&field, "requestFocus", "()Z", &[]).is_ok_and(Ret::bool);
    harness.pump();
    taken
}

/// Presses the hardware key `code`.
fn press(instrumentation: &Instrumentation, code: i32) {
    call(&instrumentation.0, "sendKeyDownUpSync", "(I)V", &[Arg::Int(code)]).expect("a key");
    instrumentation.wait_idle();
}

/// `KeyEvent.KEYCODE_7` and `KEYCODE_DEL`.
const KEYS: [i32; 2] = [14, 67];

// `read_only` told a screen reader that the field cannot be edited, and
// nothing told the field (found by reading, live-input).
pub(super) fn a_read_only_field_takes_nothing_a_person_enters(instrumentation: &Instrumentation) {
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    launch(0);
    on_main(|| {
        with_kept(|harness| {
            // Something to undo.
            for (key, _) in FIELDS {
                assert!(focus(harness, key), "`{key}` takes the focus");
                enter(harness, key, "commit", "1");
            }
            harness.click("flip");
        });
    });
    // All of what is wrong at once: each way is another door.
    let mut wrong = Vec::new();
    for (key, _) in FIELDS {
        let (before, heard) = on_main(move || {
            with_kept(|harness| {
                assert!(focus(harness, key), "`{key}` takes the focus while it is read-only");
                (entered(harness, key)[0].clone(), harness.text("heard"))
            })
        });
        for way in ["commit", "compose", "paste", "autofill", "screen reader", "undo"] {
            let after = on_main(move || {
                with_kept(|harness| {
                    enter(harness, key, way, "7");
                    (entered(harness, key)[0].clone(), harness.text("heard"))
                })
            });
            if after != (before.clone(), heard.clone()) {
                wrong.push(format!("{key} by {way}: {before:?} is {after:?}"));
            }
        }
        for code in KEYS {
            press(instrumentation, code);
            let after = on_main(move || {
                with_kept(|harness| (entered(harness, key)[0].clone(), harness.text("heard")))
            });
            if after != (before.clone(), heard.clone()) {
                wrong.push(format!("{key} by key {code}: {before:?} is {after:?}"));
            }
        }
        let (length, selected) = on_main(move || {
            with_kept(|harness| {
                let view = [Arg::Obj(&harness.expect(key))];
                java(Class::Probe, "selectAll", "(Landroid/view/View;)V", &view);
                let now = entered(harness, key);
                (now[0].chars().count().to_string(), now[1].clone())
            })
        });
        if selected != length {
            wrong.push(format!("{key}: {selected} of {length} selected"));
        }
        if key == "number" {
            let after = on_main(|| {
                with_kept(|harness| {
                    for child in [0, 2] {
                        let args = [Arg::Obj(&harness.expect("number")), Arg::Int(child)];
                        java(Class::Probe, "press", "(Landroid/view/View;I)V", &args);
                        harness.pump();
                    }
                    (entered(harness, "number")[0].clone(), harness.text("heard"))
                })
            });
            if after != (before.clone(), heard.clone()) {
                wrong.push(format!("number by its buttons: {before:?} is {after:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

pub(super) fn a_composition_ends_when_its_field_turns_read_only(_: &Instrumentation) {
    launch(0);
    let mut wrong = Vec::new();
    for (key, _) in FIELDS {
        let (before, after) = on_main(move || {
            with_kept(|harness| {
                assert!(focus(harness, key), "`{key}` takes the focus");
                enter(harness, key, "compose", "1");
                let composed = entered(harness, key);
                assert_eq!(composed[2], "1", "`{key}` composes");
                harness.click("flip");
                let before = (composed[0].clone(), String::new(), harness.text("heard"));
                enter(harness, key, "commit on", "12");
                let now = entered(harness, key);
                let after = (now[0].clone(), now[2].clone(), harness.text("heard"));
                harness.click("flip");
                (before, after)
            })
        });
        if after != before {
            wrong.push(format!("{key}: {before:?} is {after:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

pub(super) fn a_field_that_may_be_edited_again_takes_text(instrumentation: &Instrumentation) {
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    launch(0);
    for (key, _) in FIELDS {
        let [before, held, after] = on_main(move || {
            with_kept(|harness| {
                assert!(focus(harness, key), "`{key}` takes the focus");
                let before = entered(harness, key);
                harness.click("flip");
                let held = entered(harness, key);
                harness.click("flip");
                [before, held, entered(harness, key)]
            })
        });
        assert_eq!(held[3], "false", "no keyboard is shown for `{key}` meanwhile");
        assert_eq!(after, before, "`{key}` is as it was");
        press(instrumentation, KEYS[1]);
        press(instrumentation, KEYS[0]);
        let now = on_main(move || with_kept(|harness| entered(harness, key)[0].clone()));
        assert!(now.contains('7'), "`{key}` is typed in again: {now:?}");
    }
}

// Android asks the old input type whether the field was a password's, and one
// that is held has none: its text stayed dots (review of the read-only fields).
pub(super) fn a_read_only_password_is_shown_and_masked(_: &Instrumentation) {
    // What is clicked one after the other, and whether dots are shown then.
    let ways: [&[(&str, bool)]; 3] = [
        &[("flip", true), ("show", false), ("show", true), ("show", false), ("flip", false)],
        &[("flip", true), ("both", false)],
        &[("both", false), ("both", true)],
    ];
    let mut wrong = Vec::new();
    for way in ways {
        launch(0);
        wrong.extend(on_main(move || {
            with_kept(|harness| {
                let dots = |harness: &Harness| entered(harness, "secret")[5] == "true";
                assert!(dots(harness), "a masked field shows dots");
                let mut wrong = Vec::new();
                for (at, (key, wanted)) in way.iter().enumerate() {
                    harness.click(key);
                    if dots(harness) != *wanted {
                        wrong.push(format!("{:?}: dots {}", &way[..=at], !wanted));
                    }
                }
                wrong
            })
        }));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

pub(super) fn a_read_only_field_brings_up_no_keyboard(instrumentation: &Instrumentation) {
    let _touch = instrumentation.touch_mode(true);
    // An emulator has a hardware keyboard, and shows none then.
    let _soft = instrumentation.set("secure", "show_ime_with_hard_keyboard", "1");
    let shows = |wanted: bool| {
        let until = Instant::now() + Duration::from_secs(10);
        let said = format!("mInputShown={wanted}");
        while !instrumentation.shell("dumpsys input_method").contains(&said) {
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    };
    let view = |key: &'static str| on_main(move || with_kept(|harness| harness.expect(key)));
    let flip = || on_main(|| with_kept(|harness| harness.click("flip")));
    launch(0);
    instrumentation.wait_idle();
    flip();
    for key in ["line", "secret", "lines"] {
        instrumentation.tap(&view(key));
        // Long enough for one that was asked for to be there.
        std::thread::sleep(Duration::from_secs(1));
        assert!(shows(false), "a tap on `{key}` brings up no keyboard");
    }
    instrumentation.tap(&view("other"));
    assert!(shows(true), "a tap on a field that may be edited does");
    instrumentation.tap(&view("line"));
    assert!(shows(false), "it goes: `line` has no use for it");
    flip();
    instrumentation.tap(&view("line"));
    assert!(shows(true), "`line` may be edited again");
}

// A 5 typed in a field from 10 on is no value, and nothing was heard of it:
// the field went on showing it once it was left.
pub(super) fn a_number_left_half_typed_is_the_value_again(_: &Instrumentation) {
    launch(10);
    on_main(|| {
        with_kept(|harness| {
            assert!(focus(harness, "number"));
            let shown = entered(harness, "number")[0].clone();
            java(
                Class::Probe,
                "selectAll",
                "(Landroid/view/View;)V",
                &[Arg::Obj(&harness.expect("number"))],
            );
            enter(harness, "number", "commit", "5");
            assert_eq!(entered(harness, "number")[0], "5", "it is typed");
            assert!(focus(harness, "other"));
            assert_eq!(entered(harness, "number")[0], shown, "the value is shown again");
            assert_eq!(harness.text("heard").as_deref(), Some(""), "and was never another");
        });
    });
}

/// A control of each kind that opens something to choose from, or is dragged.
struct Controls {
    read_only: bool,
    heard: Vec<String>,
}

const CONTROLS: [&str; 4] = ["select", "none", "date", "toggle"];

impl Component for Controls {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { read_only: false, heard: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let day = CalendarDate::new(2026, 3, 15).unwrap();
        let toggle = Node::toggle("toggle", "Toggle", false);
        // It can be selected too, and has an action of the application's own.
        let selectable = toggle.accessibility().clone().selected(false);
        let selectable = selectable.action(AccessibleActionKind::Invoke);
        let controls = [
            Node::select("select", ["Red", "Green", "Blue"], Some(1)),
            Node::select("none", ["Red", "Green", "Blue"], None),
            Node::date_picker("date", day),
            toggle.with_accessibility(selectable),
        ]
        .into_iter()
        .map(|control| {
            let info = control.accessibility().clone().read_only(self.read_only);
            control.with_accessibility(info)
        });
        let around = [Node::button("flip", "Flip"), Node::label("heard", self.heard.join("; "))];
        Node::column("root", around.into_iter().chain(controls))
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.read_only = !self.read_only,
            Event::Toggled { on, .. } => self.heard.push(format!("toggle {on}")),
            Event::SelectionChanged { target, index } => {
                let key = if target == NodeId::from_key("none") { "none" } else { "select" };
                self.heard.push(format!("{key} {index:?}"));
            }
            Event::DateChanged { date, .. } => self.heard.push(format!("date {date}")),
            _ => {}
        }
    }
}

/// Runs the probe's `method` on the control `key` (main thread).
fn on_control(harness: &Harness, method: &str, key: &str) {
    java(
        Class::Probe,
        method,
        "(Ldev/rustnative/android/RnActivity;Landroid/view/View;)V",
        &[Arg::Obj(&super::harness::test_activity()), Arg::Obj(&harness.expect(key))],
    );
    harness.settle();
}

/// How many windows stand above the activity's own (main thread).
fn above() -> usize {
    let activity = super::harness::test_activity();
    java(Class::Probe, "above", "(Ldev/rustnative/android/RnActivity;)I", &[Arg::Obj(&activity)])
        .int()
        .try_into()
        .unwrap()
}

/// What `CONTROLS` show, and what was heard of them (main thread).
fn seen(harness: &Harness) -> Vec<Option<String>> {
    let shown = |key: &str| {
        let view = [Arg::Obj(&harness.expect(key))];
        java(Class::Probe, "shown", "(Landroid/view/View;)Ljava/lang/String;", &view).string()
    };
    CONTROLS.into_iter().map(shown).chain([harness.text("heard")]).collect()
}

/// What of a click and a selection a screen reader is offered for `key`, and
/// whether the control takes a selection (main thread).
fn offered(harness: &Harness, key: &str) -> (String, bool) {
    let ask = |method: &str, answer: &str| {
        let view = [Arg::Obj(&harness.expect(key))];
        java(Class::Probe, method, &format!("(Landroid/view/View;){answer}"), &view)
    };
    let actions = ask("offered", "Ljava/lang/String;").string().unwrap_or_default();
    let taken = ask("select", "Z").bool();
    harness.settle();
    (actions, taken)
}

// Selecting a widget is a click on it, so a read-only one that is not clicked
// is not offered to be selected either.
pub(super) fn a_read_only_control_is_not_offered_to_be_selected(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Controls::new(()),
            Window::new("Controls", Size::new(360, 640)),
        ));
        harness.settle();
        harness.click("flip");
        assert_eq!(offered(&harness, "toggle"), (String::new(), false), "while it is only read");
        assert_eq!(harness.text("heard").as_deref(), Some(""), "and nobody hears of it");
        harness.click("flip");
        assert_eq!(offered(&harness, "toggle"), ("click select".to_owned(), true), "after that");
        assert_eq!(harness.text("heard").as_deref(), Some("toggle true"));
    });
}

pub(super) fn a_read_only_control_opens_nothing_and_is_not_dragged(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Controls::new(()),
            Window::new("Controls", Size::new(360, 640)),
        ));
        harness.settle();
        let first = seen(&harness);
        let alone = above();

        // What was open when it turned read-only.
        for key in ["select", "none", "date"] {
            harness.click(key);
            assert_eq!(above(), alone + 1, "`{key}` opens something to choose from");
            harness.click("flip");
            on_control(&harness, "choose", key);
            assert_eq!(seen(&harness), first, "`{key}` was chosen in after it turned read-only");
            assert_eq!(above(), alone, "what `{key}` opened is closed");
            harness.click("flip");
        }

        harness.click("flip");
        for key in ["select", "none", "date"] {
            harness.click(key);
            assert_eq!(above(), alone, "a read-only `{key}` opens nothing");
        }
        on_control(&harness, "dragThumb", "toggle");
        assert_eq!(seen(&harness), first, "a read-only toggle was dragged");

        // It may be changed again.
        harness.click("flip");
        for key in ["select", "none", "date"] {
            harness.click(key);
            on_control(&harness, "choose", key);
        }
        on_control(&harness, "dragThumb", "toggle");
        assert_eq!(
            harness.text("heard").as_deref(),
            Some("select Some(0); none Some(1); date 2026-03-14; toggle true")
        );
    });
}

/// Ten thousand fields, the first five hundred of them read-only.
struct Rows(VirtualRange);

impl Component for Rows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(VirtualRange::EMPTY)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = self.0.indices().map(|index| {
            let row = Node::text_input(format!("row-{index}"), "text").with_item_index(index);
            let info = row.accessibility().clone().read_only(index < 500);
            row.with_accessibility(info)
        });
        Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(10_000, ItemExtent::Fixed(50)).overscan(0),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(400)),
            rows,
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.0 = range;
        }
    }
}

pub(super) fn a_read_only_row_s_view_is_handed_on_to_be_typed_in(_: &Instrumentation) {
    on_main(|| {
        let harness =
            Harness::launch(Application::new(Rows::new(()), Window::new("R", Size::new(360, 600))));
        let identity = |row: usize| {
            let view = [Arg::Obj(&harness.expect(&format!("row-{row}")))];
            java(Class::Probe, "identity", "(Landroid/view/View;)I", &view).int()
        };
        let first: Vec<i32> = (0..7).map(identity).collect();
        assert_eq!(entered(&harness, "row-1")[3], "false", "row 1 is read-only");
        let handed_on = |at: i32| -> Vec<usize> {
            let offset = crate::units::to_px(50 * at, harness.density());
            java(
                Class::Views,
                "scrollTo",
                "(Landroid/view/View;II)V",
                &[Arg::Obj(&harness.expect("list")), Arg::Int(0), Arg::Int(offset)],
            );
            harness.pump();
            let at = usize::try_from(at).unwrap();
            let rows: Vec<usize> =
                (at + 1..at + 7).filter(|row| first.contains(&identity(*row))).collect();
            assert!(!rows.is_empty(), "a view is handed on");
            rows
        };
        for row in handed_on(100) {
            let key = format!("row-{row}");
            enter(&harness, &key, "autofill", "typed");
            assert_eq!(harness.text(&key).as_deref(), Some("text"), "`{key}` is read-only too");
            assert_eq!(entered(&harness, &key)[3], "false", "`{key}` asks for no keyboard");
        }
        for row in handed_on(600) {
            let key = format!("row-{row}");
            enter(&harness, &key, "autofill", "typed");
            assert_eq!(harness.text(&key).as_deref(), Some("typed"), "`{key}`");
            assert_eq!(entered(&harness, &key)[3], "true", "`{key}` asks for a keyboard");
        }
    });
}

/// A select with `items` items, and what was heard of it.
struct Choice {
    items: usize,
    selected: Option<usize>,
    heard: Vec<String>,
}

const ITEMS: [&str; 3] = ["Red", "Green", "Blue"];

impl Component for Choice {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { items: 3, selected: None, heard: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::select("select", ITEMS[..self.items].iter().copied(), self.selected),
                Node::button("clear", "Clear"),
                Node::button("shorten", "Shorten"),
                Node::label("heard", self.heard.join("; ")),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::SelectionChanged { index, .. } => {
                self.heard.push(format!("{index:?}"));
                self.selected = index;
            }
            Event::Click { target, .. } => {
                self.selected = None;
                if target == NodeId::from_key("shorten") {
                    self.items = 1;
                }
            }
            _ => {}
        }
    }
}

// Android's spinner stands at its first item when nothing is selected. It
// showed that item, reported it as the person's choice by itself, and the
// person could not choose it.
pub(super) fn a_select_with_nothing_selected_waits_for_the_person(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Choice::new(()),
            Window::new("C", Size::new(360, 640)),
        ));
        harness.settle();
        let mut wrong = Vec::new();
        let mut see = |what: &str, drawn: &str, heard: &str| {
            // Android tells of a selection in a turn of the looper's own.
            java(Class::Probe, "turn", "(J)V", &[Arg::Long(100)]);
            harness.settle();
            let view = [Arg::Obj(&harness.expect("select"))];
            let now = java(Class::Probe, "drawn", "(Landroid/view/View;)Ljava/lang/String;", &view)
                .string()
                .unwrap_or_default();
            let told = harness.text("heard").unwrap_or_default();
            if (now.as_str(), told.as_str()) != (drawn, heard) {
                wrong.push(format!("{what}: {now:?} is drawn, {told:?} heard"));
            }
        };
        let pick = |at: i32| {
            harness.click("select");
            let activity = super::harness::test_activity();
            let signature = "(Ldev/rustnative/android/RnActivity;I)V";
            java(Class::Probe, "pick", signature, &[Arg::Obj(&activity), Arg::Int(at)]);
            harness.settle();
        };
        let click = |key: &str| {
            harness.click(key);
            harness.settle();
        };
        see("at first", "", "");
        pick(0);
        see("the first item is chosen", "Red", "Some(0)");
        pick(0);
        see("it is chosen again", "Red", "Some(0)");
        click("clear");
        see("nothing is selected again", "", "Some(0)");
        pick(2);
        see("the last item is chosen", "Blue", "Some(0); Some(2)");
        click("shorten");
        see("the chosen item is gone", "", "Some(0); Some(2)");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    });
}
