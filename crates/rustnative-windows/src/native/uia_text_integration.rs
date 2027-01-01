//! What a real UI Automation client reads of the `EDIT`s this backend
//! creates (U51k): the text by character, which is the system's, and the
//! name, description, error, required and read-only state, which are the
//! node's — from this process and from another one, as a screen reader is.
//!
//! The other process is this test binary again, running
//! [`child_reads_the_parents_fields`] or
//! [`child_listens_to_the_parents_fields`] alone. It is told the windows and
//! prints what it read or heard. Listening is done only there: with the
//! listener in this process, later calls to `ElementFromHandle` timed out in
//! six runs of eight; with it outside, in none of eight.

use std::io::{BufRead as _, BufReader};
use std::mem::ManuallyDrop;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Component, Control, Event, LiveRegion, Node,
    NodeId, Size, Window, WindowId,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationTextPattern, IUIAutomationTextRange, IUIAutomationValuePattern,
    TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit, TextUnit_Character,
    TextUnit_Word, TreeScope_Element, UIA_HelpTextPropertyId, UIA_LegacyIAccessiblePatternId,
    UIA_TextPatternId, UIA_ValuePatternId,
};
use windows::core::{IUnknown, Interface as _};
use windows_sys::Win32::UI::Controls::EM_SETSEL;
use windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR;

use super::harness::NativeHarness;
use super::uia_integration::{client, element, pump_until, with_client};

const CHILD: &str = "RUSTNATIVE_UIA_CHILD";
const LISTENER: &str = "RUSTNATIVE_UIA_LISTENER";
const SECRET: &str = "hunter2";

/// A form whose email field is refused at the second stage.
struct Form {
    refused: bool,
    email: String,
}

impl Component for Form {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { refused: false, email: "ada at example".to_owned() }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let of = |role, label: &str| {
            AccessibilityInfo::new(role)
                .labelled_by(label)
                .described_by("error")
                .required(true)
                .focusable(true)
        };
        let field = |label| of(AccessibilityRole::TextInput, label);
        let count = Control::Spinner { value: 27, min: 0, max: 99 };
        Node::column(
            "form",
            [
                Node::label("email label", "Email address"),
                Node::text_input("email", &self.email).with_accessibility(
                    field("email label")
                        .description(if self.refused { "No @ in it" } else { "Never shared" })
                        .automation_id("email-field"),
                ),
                Node::label("notes label", "Notes"),
                // The system names a field after the text before it, which is
                // the label of every other field here.
                Node::label("notes hint", "On one page"),
                Node::control("notes", Control::MultilineText { value: "two words".into() })
                    .with_accessibility(
                        field("notes label").description("Optional").automation_id("notes-field"),
                    ),
                Node::label("count label", "Copies"),
                Node::control("count", count).with_accessibility(
                    of(AccessibilityRole::SpinButton, "count label")
                        .description(if self.refused { "Too many" } else { "Per person" })
                        .automation_id("count-field"),
                ),
                Node::text_input("fixed", "kept").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .name("Order number")
                        .read_only(true)
                        .focusable(true),
                ),
                Node::text_input("unnamed secret", SECRET).masked(true),
                Node::text_input("secret", SECRET).masked(true).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .name("Password")
                        .focusable(true),
                ),
                Node::label("error", "Fix this first").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Alert).live(LiveRegion::Assertive),
                ),
                Node::button("send", "Send"),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.refused = true,
            Event::TextChanged { value, target } if target == NodeId::from_key("email") => {
                self.email = value;
            }
            _ => {}
        }
    }
}

fn form() -> Application {
    Application::new(Form::new(()), Window::new("form", Size::new(400, 700)))
}

const FIELDS: [&str; 6] = ["email", "notes", "count", "fixed", "unnamed secret", "secret"];

/// The windows that have the keyboard: a spinner's is its field.
fn fields(harness: &NativeHarness) -> Vec<usize> {
    FIELDS.map(|key| harness.expect_control(WindowId::PRIMARY, key) as usize).to_vec()
}

/// All a client learns of `field`, in words.
fn read(field: &IUIAutomationElement) -> String {
    // SAFETY: (whole block) reads of a live element.
    unsafe {
        let text = |unit: Option<TextUnit>| {
            let pattern =
                field.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
            let range = pattern.DocumentRange().ok()?;
            if let Some(unit) = unit {
                range.ExpandToEnclosingUnit(unit).ok()?;
            }
            range.GetText(-1).ok().map(|text| text.to_string())
        };
        let value =
            field.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).unwrap();
        let described = field.CurrentDescribedBy().and_then(|by| by.GetElement(0));
        let legacy = field
            .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                UIA_LegacyIAccessiblePatternId,
            )
            .unwrap();
        let legacy = [legacy.CurrentName(), legacy.CurrentValue()]
            .map(windows::core::Result::unwrap_or_default);
        format!(
            "name {:?}, help {:?}, id {:?}, type {:?}, required {}, described by {:?}, \
             enabled {}, focusable {}, password {}, read-only {}, value {:?}, text {:?}, \
             first character {:?}, first word {:?}, legacy {:?}, selected {:?}",
            field.CurrentName().unwrap().to_string(),
            field.CurrentHelpText().unwrap().to_string(),
            field.CurrentAutomationId().unwrap().to_string(),
            field.CurrentControlType().unwrap().0,
            field.CurrentIsRequiredForForm().unwrap().as_bool(),
            described.and_then(|by| by.CurrentName()).unwrap_or_default().to_string(),
            field.CurrentIsEnabled().unwrap().as_bool(),
            field.CurrentIsKeyboardFocusable().unwrap().as_bool(),
            field.CurrentIsPassword().unwrap().as_bool(),
            value.CurrentIsReadOnly().unwrap().as_bool(),
            value.CurrentValue().ok().map(|value| value.to_string()),
            text(None),
            text(Some(TextUnit_Character)),
            text(Some(TextUnit_Word)),
            legacy.map(|said| said.to_string()),
            selected(field),
        )
    }
}

fn read_all(automation: &IUIAutomation, fields: &[usize]) -> Vec<String> {
    fields.iter().map(|field| read(&element(automation, *field))).collect()
}

/// Does nothing unless [`read_by_another_process`] runs it.
#[test]
fn child_reads_the_parents_fields() {
    let Ok(fields) = std::env::var(CHILD) else { return };
    let fields: Vec<usize> = fields.split(',').map(|field| field.parse().unwrap()).collect();
    for said in client(|automation| read_all(automation, &fields)) {
        println!("\nREAD {said}");
    }
}

fn read_by_another_process(harness: &mut NativeHarness, fields: &[usize]) -> Vec<String> {
    let fields: Vec<String> = fields.iter().map(ToString::to_string).collect();
    let (sender, output) = channel();
    let child = std::thread::spawn(move || {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["native::uia_text_integration::child_reads_the_parents_fields", "--exact"])
            .args(["--nocapture", "--test-threads=1"])
            .env(CHILD, fields.join(","))
            .output();
        sender.send(output).unwrap();
    });
    let output = pump_until(harness, &output, Duration::from_secs(60)).unwrap();
    child.join().unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{said}\n{}", String::from_utf8_lossy(&output.stderr));
    said.lines().filter_map(|line| line.strip_prefix("READ ")).map(ToOwned::to_owned).collect()
}

/// Catches: this backend's provider in the place of the system's, which
/// alone has Text (U38 to U51k: no screen reader could read a field by
/// character or word); a name, description, error or state that only the
/// spinner's arrows, or nobody, told; a selection that only this process is
/// told; and a masked text in any answer, also by way of what is selected.
#[test]
fn native_uia_every_edit_is_read_by_character_and_says_what_its_node_says() {
    let mut application = form();
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let fields = fields(&harness);
    for (key, from, to) in [("email", 4, 6), ("unnamed secret", 3, 5), ("secret", 0, -1)] {
        let hwnd = harness.expect_control(WindowId::PRIMARY, key);
        harness.send(hwnd, EM_SETSEL, from, to);
    }
    let here = {
        let fields = fields.clone();
        with_client(&mut harness, move |automation| read_all(automation, &fields))
    };
    let there = read_by_another_process(&mut harness, &fields);
    let edit = "type 50004";
    let labelled = "required true, described by \"Fix this first\"";
    let expected = [
        format!(
            "name \"Email address\", help \"Never shared\", id \"email-field\", {edit}, \
             {labelled}, enabled true, focusable true, password false, read-only false, \
             value Some(\"ada at example\"), text Some(\"ada at example\"), \
             first character Some(\"a\"), first word Some(\"ada \")"
        ),
        format!(
            "name \"Notes\", help \"Optional\", id \"notes-field\", {edit}, \
             {labelled}, enabled true, focusable true, password false, read-only false, \
             value Some(\"two words\"), text Some(\"two words\"), \
             first character Some(\"t\"), first word Some(\"two \")"
        ),
        format!(
            "name \"Copies\", help \"Per person\", id \"count-field\", {edit}, \
             {labelled}, enabled true, focusable true, password false, read-only false, \
             value Some(\"27\"), text Some(\"27\"), \
             first character Some(\"2\"), first word Some(\"27\")"
        ),
    ];
    for (place, said) in [("here", &here), ("there", &there)] {
        println!("{place}: {said:#?}");
        assert_eq!(said.len(), FIELDS.len(), "{place}");
        for (said, expected) in said.iter().zip(&expected) {
            let (told, legacy) = said.split_once(", legacy ").unwrap();
            assert_eq!(told, expected, "{place}");
            // What an MSAA client is told: by the system's proxy, which
            // called a field after the text before it.
            let name = told.split('"').nth(1).unwrap();
            assert!(legacy.starts_with(&format!("[{name:?}, ")), "{place}: {said}");
        }
        assert!(said[0].ends_with("selected (\"at\", \"ada \")"), "{place}: {}", said[0]);
        assert!(said[3].contains("name \"Order number\""), "{place}: {}", said[3]);
        assert!(said[3].contains("read-only true, value Some(\"kept\")"), "{place}: {}", said[3]);
        assert!(said[4].contains("name \"\""), "{place}: {}", said[4]);
        assert!(said[5].contains("name \"Password\""), "{place}: {}", said[5]);
        for masked in &said[4..] {
            assert!(masked.contains("password true"), "{place}: {masked}");
            assert!(!masked.contains(SECRET), "{place}: {masked}");
            let (_, selected) = masked.rsplit_once(", selected ").unwrap();
            assert!(!selected.contains(|c| SECRET.contains(c)), "{place}: {masked}");
            for reading in ["value None", "first character None"] {
                let empty = reading.replace("None", "Some(\"\")");
                assert!(masked.contains(reading) || masked.contains(&empty), "{place}: {masked}");
            }
        }
    }
}

/// What is selected in `field`, and the text before it: up to the caret,
/// where nothing is selected.
fn selected(field: &IUIAutomationElement) -> (String, String) {
    // SAFETY: (whole block) reads of a live element.
    unsafe {
        let pattern = field.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId);
        let Ok(pattern) = pattern else { return ("-".to_owned(), String::new()) };
        let ranges = pattern.GetSelection().unwrap();
        assert_eq!(ranges.Length().unwrap(), 1);
        let range = ranges.GetElement(0).unwrap();
        let before = pattern.DocumentRange().unwrap();
        before
            .MoveEndpointByRange(
                TextPatternRangeEndpoint_End,
                &range,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap();
        let text = |range: &IUIAutomationTextRange| {
            range.GetText(-1).map(|text| text.to_string()).unwrap_or_default()
        };
        (text(&range), text(&before))
    }
}

/// Catches: a field that says its characters and not where the caret is or
/// what is selected, so that a person who types hears neither the letter nor
/// the place; and a masked text told by way of its selection.
#[test]
fn native_uia_a_field_says_where_its_caret_is_and_what_is_selected() {
    let mut application = form();
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let mut ask = |key: &str, from: usize, to: isize| {
        let hwnd = harness.expect_control(WindowId::PRIMARY, key);
        harness.send(hwnd, EM_SETSEL, from, to);
        let field = hwnd as usize;
        with_client(&mut harness, move |automation| selected(&element(automation, field)))
    };
    let said = |selected: &str, before: &str| (selected.to_owned(), before.to_owned());
    assert_eq!(ask("email", 4, 6), said("at", "ada "), "a selection");
    assert_eq!(ask("email", 3, 3), said("", "ada"), "a caret");
    assert_eq!(ask("notes", 4, 9), said("words", "two "), "a field of several lines");
    assert_eq!(ask("count", 1, 1), said("", "2"), "a spinner's field");
    for masked in ["secret", "unnamed secret"] {
        for (from, to) in [(0, -1), (3, 5)] {
            let (selected, before) = ask(masked, from, to);
            let told = [&selected, &before];
            assert!(told.iter().all(|text| !text.contains(|c| SECRET.contains(c))), "{told:?}");
        }
    }
    // The letter a person types is the one before the caret then.
    assert_eq!(ask("email", 3, 3).1, "ada");
    let field = harness.expect_control(WindowId::PRIMARY, "email");
    super::util::focus_window(field);
    harness.post(field, WM_CHAR, usize::from(b'm'), 0);
    let field = field as usize;
    let typed = with_client(&mut harness, move |automation| selected(&element(automation, field)));
    assert_eq!(typed, said("", "adam"));
}

/// The listener of [`child_listens_to_the_parents_fields`]. In a module of its
/// own, so that what the macros' code needs is allowed there alone.
#[allow(
    clippy::ref_as_ptr,
    clippy::inline_always,
    clippy::transmute_ptr_to_ptr,
    reason = "`windows::core` generates the listener's COM plumbing"
)]
mod listener {
    use std::mem::ManuallyDrop;

    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        IUIAutomationElement, IUIAutomationPropertyChangedEventHandler, UIA_PROPERTY_ID,
    };
    use windows::core::{
        IUnknown, IUnknown_Vtbl, Interface as _, Ref, Result, implement, interface,
    };

    use crate::native::message_loop::guarded_com;

    /// `IUIAutomationPropertyChangedEventHandler`, with the new value as what
    /// it is, the caller's. The crate's own declaration of it (`windows` 0.62)
    /// frees the value after the handler, and Windows then frees it again:
    /// <https://github.com/microsoft/windows-rs/issues/3818>.
    #[interface("40cd37d4-c756-4b0c-8c6f-bddfeeb13b50")]
    unsafe trait IPropertyListener: IUnknown {
        fn changed(
            &self,
            sender: Ref<'_, IUIAutomationElement>,
            property: UIA_PROPERTY_ID,
            new: ManuallyDrop<VARIANT>,
        ) -> Result<()>;
    }

    /// Says which field said what.
    #[implement(IPropertyListener)]
    struct Listener;

    impl IPropertyListener_Impl for Listener_Impl {
        unsafe fn changed(
            &self,
            sender: Ref<'_, IUIAutomationElement>,
            _property: UIA_PROPERTY_ID,
            new: ManuallyDrop<VARIANT>,
        ) -> Result<()> {
            guarded_com("the listener of a test", 0, || {
                // SAFETY: a read of a live element.
                match sender.ok().and_then(|sender| unsafe { sender.CurrentAutomationId() }) {
                    Ok(id) => println!("\nTOLD {id}: {}", *new),
                    Err(error) => println!("\nTOLD by a field that does not answer: {error}"),
                }
                Ok(())
            })
        }
    }

    /// One, as UI Automation takes it.
    pub(super) fn listener() -> IUIAutomationPropertyChangedEventHandler {
        IPropertyListener::from(Listener).cast().expect("the same interface")
    }
}

/// Catches: a listener that frees the value it is told, which is the caller's.
/// Windows frees it once more, and the listener's process may end by that after
/// the first thing it said.
#[test]
fn a_listener_leaves_the_value_it_is_told_to_whoever_tells_it() {
    let object: IUnknown = listener::listener().into();
    let references = || {
        // SAFETY: one reference more and the same one less, of a live object.
        unsafe {
            (object.vtable().AddRef)(object.as_raw());
            (object.vtable().Release)(object.as_raw())
        }
    };
    let value = VARIANT::from(object.clone());
    // One nobody counts on, so that one too few frees nothing that is in use.
    let spare = ManuallyDrop::new(object.clone());
    let before = references();
    // SAFETY: as UI Automation calls it, with a value that is ours.
    unsafe {
        listener::listener().HandlePropertyChangedEvent(None, UIA_HelpTextPropertyId, &value)
    }
    .expect("the listener answers");
    assert_eq!(references(), before, "what the value holds");
    drop(ManuallyDrop::into_inner(spare));
}

/// Does nothing unless [`ListenerProcess`] runs it: says which of the parent's
/// fields said what, until the parent closes its input.
#[test]
fn child_listens_to_the_parents_fields() {
    let Ok(fields) = std::env::var(LISTENER) else { return };
    client(|automation| {
        let listener = listener::listener();
        for field in fields.split(',').map(|field| field.parse().unwrap()) {
            // SAFETY: a subscription on a live element.
            unsafe {
                automation.AddPropertyChangedEventHandlerNativeArray(
                    &element(automation, field),
                    TreeScope_Element,
                    None,
                    &listener,
                    &[UIA_HelpTextPropertyId],
                )
            }
            .expect("subscribing to changes");
        }
        println!("\nREADY");
        std::io::stdin().read_line(&mut String::new()).unwrap();
        // SAFETY: ends the subscriptions above.
        unsafe { automation.RemoveAllEventHandlers() }.unwrap();
    });
}

/// Starts [`child_listens_to_the_parents_fields`]; what it says arrives line
/// by line. Killed when dropped.
struct ListenerProcess {
    child: Child,
    said: Receiver<String>,
}

impl ListenerProcess {
    fn start(fields: &[usize]) -> Self {
        let fields: Vec<String> = fields.iter().map(ToString::to_string).collect();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["native::uia_text_integration::child_listens_to_the_parents_fields", "--exact"])
            .args(["--nocapture", "--test-threads=1"])
            .env(LISTENER, fields.join(","))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, said) = channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let ours = line == "READY" || line.starts_with("TOLD ");
                if ours && sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, said }
    }
}

impl Drop for ListenerProcess {
    fn drop(&mut self) {
        // One that has ended cannot be killed, and need not be.
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// The `count` things that the listener says next, each within `limit` of the
/// one before. Where one does not come, it is waited for three times as long,
/// and the message says whether it was late or never came.
fn told_within(
    harness: &mut NativeHarness,
    listener: &mut ListenerProcess,
    count: usize,
    limit: Duration,
) -> Vec<String> {
    let mut told = Vec::new();
    while told.len() < count {
        let started = Instant::now();
        let said = loop {
            harness.pump();
            if let Ok(said) = listener.said.try_recv() {
                break Some(said);
            }
            if started.elapsed() > limit * 3 {
                break None;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let waited = started.elapsed();
        assert!(
            said.is_some() && waited <= limit,
            "after {told:?} came {said:?}, in {waited:?}; somebody listens: {}, the listener \
             ended: {:?}",
            // SAFETY: no arguments.
            unsafe { windows::Win32::UI::Accessibility::UiaClientsAreListening() }.as_bool(),
            listener.child.try_wait(),
        );
        told.extend(said);
    }
    told
}

/// Catches: a refusal told at a spinner's arrows alone, where the keyboard
/// is not; a provider over the system's own whose events reach nobody; and
/// one that answers no more after somebody listened to it.
#[test]
fn native_uia_an_error_that_appears_is_told_at_the_field_that_has_the_keyboard() {
    let mut application = form();
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let windows = fields(&harness);
    let (email, count) = (windows[0], windows[2]);
    let mut listener = ListenerProcess::start(&[email, count]);
    let ready = pump_until(&mut harness, &listener.said, Duration::from_secs(30));
    assert_eq!(ready, "READY");
    harness.click(WindowId::PRIMARY, "send");
    let mut told = told_within(&mut harness, &mut listener, 2, Duration::from_secs(10));
    told.sort();
    assert_eq!(told, ["TOLD count-field: Too many", "TOLD email-field: No @ in it"]);
    // It unsubscribes, which calls back into this process, and ends.
    drop(listener.child.stdin.take());
    let started = Instant::now();
    while listener.child.try_wait().unwrap().is_none() {
        assert!(started.elapsed() < Duration::from_secs(30), "the listener did not end");
        harness.pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    let after = with_client(&mut harness, move |automation| read_all(automation, &[email]));
    assert!(after[0].contains("help \"No @ in it\""), "{after:?}");
}

/// Fields after some text, whose labels come and go.
#[derive(Default)]
struct Labels {
    stage: usize,
}

impl Component for Labels {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self::default()
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let field = |key: &str, label: &str| {
            let info = AccessibilityInfo::new(AccessibilityRole::TextInput);
            Node::text_input(key, "").with_accessibility(info.labelled_by(label).focusable(true))
        };
        let gone = self.stage == 1;
        let mut nodes = vec![
            Node::button("send", "Send"),
            Node::label("before", "Some other text"),
            field("removed", "removed label"),
            field("emptied", "emptied label"),
            Node::label("emptied label", if gone { "" } else { "Second" }),
        ];
        if !gone {
            nodes.push(Node::label("removed label", "First"));
        }
        Node::column("form", nodes)
    }

    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.stage += 1;
        }
    }
}

/// U51k third review 3: a field was called what its label had said.
#[test]
fn native_uia_a_field_whose_label_goes_has_its_name_no_more() {
    let mut application =
        Application::new(Labels::default(), Window::new("labels", Size::new(300, 300)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for expected in [["First", "Second"], ["", ""], ["First", "Second"]] {
        let fields = ["removed", "emptied"]
            .map(|key| harness.expect_control(WindowId::PRIMARY, key) as usize);
        let names = with_client(&mut harness, move |automation| {
            // SAFETY: a plain property read.
            let name = |field| unsafe { element(automation, field).CurrentName() };
            fields.map(|field| name(field).expect("a name").to_string())
        });
        assert_eq!(names, expected);
        harness.click(WindowId::PRIMARY, "send");
        harness.pump();
    }
}
