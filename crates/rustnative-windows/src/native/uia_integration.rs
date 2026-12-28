//! Milestone 26 native integration tests: a real UI Automation client
//! reading and operating this backend's providers.
//!
//! Each test runs the client — `IUIAutomation`, exactly what Narrator,
//! NVDA, Inspect, and test-automation tools use — on a worker thread in a
//! multithreaded apartment, while the test thread keeps pumping the UI
//! thread's messages through the production loop. That is the same
//! arrangement a screen reader in another process produces: its calls are
//! marshaled to the UI thread's apartment and run from the message loop,
//! and `WM_GETOBJECT` arrives as a cross-thread sent message. So these
//! tests exercise the real round trip — provider lookup, COM marshaling,
//! pattern calls turning into component events, re-render, and the
//! provider reporting the component's new state — not a direct call into
//! the provider objects.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, Application,
    CheckedState, ColumnStyle, Component, Event, LayoutStyle, LiveRegion, Node, NodeId, Rect, Size,
    SizeMode, VirtualElement, Window, WindowId,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomationElement, IUIAutomationEventHandler,
    IUIAutomationEventHandler_Impl, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationRangeValuePattern, IUIAutomationScrollItemPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    ToggleState_Off, ToggleState_On, TreeScope_Children, TreeScope_Subtree,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_CustomControlTypeId, UIA_EVENT_ID,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_LevelPropertyId,
    UIA_LiveRegionChangedEventId, UIA_PositionInSetPropertyId, UIA_RangeValuePatternId,
    UIA_ScrollItemPatternId, UIA_SelectionItemPatternId, UIA_SizeOfSetPropertyId,
    UIA_SliderControlTypeId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BSTR, Ref, implement};

use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::harness::NativeHarness;
use super::uia::{ANNOUNCE_TIMER_ID, raise, release_window};

type Log = Rc<RefCell<Vec<String>>>;

#[derive(Clone, PartialEq)]
struct Props {
    log: Log,
}

/// Every M26 surface in one component: overridden names, a labelled field,
/// a custom check box, a custom slider, a live status line, a positioned
/// list item, and a canvas with virtual elements.
struct Probe {
    props: Props,
    agreed: bool,
    volume: f32,
    status: String,
    bars: Vec<&'static str>,
}

fn fixed(width: u32, height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
}

impl Component for Probe {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self {
            props,
            agreed: false,
            volume: 30.0,
            status: "Idle".into(),
            bars: vec!["bar-a", "bar-b"],
        }
    }
    fn props(&self) -> &Props {
        &self.props
    }
    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let mut chart = AccessibilityInfo::new(AccessibilityRole::Canvas).name("Sales chart");
        for (index, bar) in (0..).zip(&self.bars) {
            chart = chart.element(VirtualElement::new(
                bar,
                AccessibilityInfo::new(AccessibilityRole::Button)
                    .name(format!("Bar {}", bar.trim_start_matches("bar-").to_uppercase()))
                    .action(AccessibleActionKind::Invoke),
                Rect::new(index * 30, 0, 20, 20),
            ));
        }
        Node::column(
            "root",
            [
                Node::label("caption", "Email address"),
                Node::text_input("email", "").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .labelled_by("caption")
                        .description("We never share it")
                        .automation_id("email-field")
                        .focusable(true),
                ),
                Node::button("submit", "OK").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Button)
                        .name("Confirm the payment")
                        .focusable(true),
                ),
                Node::column_with_layout("agree", [], fixed(120, 24), ColumnStyle::new())
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::CheckBox)
                            .name("I agree")
                            .checked(if self.agreed {
                                CheckedState::Checked
                            } else {
                                CheckedState::Unchecked
                            })
                            .action(AccessibleActionKind::Toggle)
                            .focusable(true),
                    ),
                Node::column_with_layout("volume", [], fixed(120, 24), ColumnStyle::new())
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::Slider)
                            .name("Volume")
                            .range(0.0, 100.0, self.volume, 5.0)
                            .action(AccessibleActionKind::SetValue)
                            .focusable(true),
                    ),
                Node::label("status", self.status.clone()).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite),
                ),
                Node::label("item", "Third").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TreeItem)
                        .position_in_set(3, 250)
                        .level(2),
                ),
                Node::column_with_layout("chart", [], fixed(120, 40), ColumnStyle::new())
                    .with_accessibility(chart),
                Node::button("advance", "Advance"),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        match &event {
            Event::AccessibilityAction { action: AccessibleAction::Toggle, .. } => {
                self.agreed = !self.agreed;
            }
            Event::AccessibilityAction {
                action: AccessibleAction::SetRangeValue(value), ..
            } => {
                self.volume = value.get();
            }
            Event::Click { target } if *target == NodeId::from_key("advance") => {
                self.status = "Saved".into();
                self.bars.retain(|bar| *bar != "bar-b");
            }
            _ => {}
        }
        if let Event::AccessibilityAction { target, element, action } = event {
            let element =
                element.map(|id| if id == NodeId::from_key("bar-a") { "bar-a" } else { "?" });
            let target = if target == NodeId::from_key("chart") {
                "chart".to_owned()
            } else {
                format!("{target:?}")
            };
            self.props.log.borrow_mut().push(format!("{target}:{element:?}:{action:?}"));
        }
    }
}

fn application(log: &Log) -> Application {
    Application::new(
        Probe::new(Props { log: log.clone() }),
        Window::new("uia", Size::new(480, 640)),
    )
}

/// Runs `client` on this thread, one that has no apartment yet.
///
/// A client that asks an element to do something has Windows press keys for
/// it, for real, on the desktop the test runs on (two a call, codes that no
/// keyboard has). Such a test is `#[ignore]`d for a desktop of its own, which
/// `rustnative-conformance`'s `tests/architecture.rs` checks.
///
/// `CUIAutomation8`, as screen readers use since Windows 8: the older
/// `CUIAutomation` finds no Text pattern on any `EDIT`, nor on one no
/// application answers for.
pub(super) fn client<R>(client: impl FnOnce(&IUIAutomation) -> R) -> R {
    // SAFETY: first COM call on this new thread.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().expect("MTA");
    // SAFETY: creates the in-process UI Automation client.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .expect("the UI Automation client");
    let result = client(&automation);
    drop(automation);
    // SAFETY: pairs the initialization above, after every COM object
    // this thread created has been released.
    unsafe { CoUninitialize() };
    result
}

/// Runs `client` on a fresh multithreaded-apartment thread with a UI
/// Automation client, pumping the UI thread until it finishes.
pub(super) fn with_client<R: Send + 'static>(
    harness: &mut NativeHarness,
    client: impl FnOnce(&IUIAutomation) -> R + Send + 'static,
) -> R {
    let (sender, receiver) = channel();
    let worker = std::thread::spawn(move || {
        let result = self::client(client);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the receiver may have hung up, and then no one is waiting for the answer"
        )]
        let _ = sender.send(result);
    });
    // On a desktop nobody looks at, each time a client gives a control the
    // keyboard Windows waits seconds for the window to come to the front.
    let result = pump_until(harness, &receiver, Duration::from_secs(180));
    worker.join().expect("the client thread must not panic");
    result
}

pub(super) fn pump_until<T>(
    harness: &mut NativeHarness,
    receiver: &Receiver<T>,
    timeout: Duration,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        harness.pump();
        if let Ok(value) = receiver.try_recv() {
            return value;
        }
        assert!(Instant::now() < deadline, "the UI Automation client did not finish in time");
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub(super) fn element(automation: &IUIAutomation, hwnd: usize) -> IUIAutomationElement {
    // SAFETY: `hwnd` is a live window of the application under test.
    unsafe { automation.ElementFromHandle(HWND(hwnd as *mut core::ffi::c_void)) }
        .expect("an element for a realized node's window")
}

fn name(element: &IUIAutomationElement) -> String {
    // SAFETY: a plain property read.
    unsafe { element.CurrentName() }.expect("a name").to_string()
}

fn hwnd(harness: &NativeHarness, key: &str) -> usize {
    harness.expect_control(WindowId::PRIMARY, key) as usize
}

/// Names, descriptions, control types, automation ids, the labelled-by
/// relationship, and set position, all read back by a real client.
///
/// Catches: a provider UI Automation never asks for (no `WM_GETOBJECT`
/// hook), overrides that lose to the native proxy (or the reverse: a
/// native button's type replaced by nothing), relationships left pointing
/// at local keys, and set position lost for virtualized items.
#[test]
fn native_uia_reads_names_types_relationships_and_positions() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (submit, email, agree, item) = (
        hwnd(&harness, "submit"),
        hwnd(&harness, "email"),
        hwnd(&harness, "agree"),
        hwnd(&harness, "item"),
    );

    let read = with_client(&mut harness, move |automation| {
        let submit = element(automation, submit);
        let email = element(automation, email);
        let agree = element(automation, agree);
        let item = element(automation, item);
        // SAFETY: (whole block) plain property reads on live elements.
        unsafe {
            let label = email.CurrentLabeledBy().expect("a labelled-by element");
            let position = item.GetCurrentPropertyValue(UIA_PositionInSetPropertyId).unwrap();
            let size = item.GetCurrentPropertyValue(UIA_SizeOfSetPropertyId).unwrap();
            let level = item.GetCurrentPropertyValue(UIA_LevelPropertyId).unwrap();
            (
                name(&submit),
                submit.CurrentControlType().unwrap(),
                email.CurrentHelpText().unwrap().to_string(),
                email.CurrentAutomationId().unwrap().to_string(),
                name(&email),
                name(&label),
                name(&agree),
                agree.CurrentControlType().unwrap(),
                i32::try_from(&position).unwrap(),
                i32::try_from(&size).unwrap(),
                i32::try_from(&level).unwrap(),
            )
        }
    });
    assert_eq!(read.0, "Confirm the payment", "an overridden name beats the caption");
    assert_eq!(read.1, UIA_ButtonControlTypeId);
    assert_eq!(read.2, "We never share it");
    assert_eq!(read.3, "email-field");
    assert_eq!(read.4, "Email address", "a field labelled by a caption is named by it");
    assert_eq!(read.5, "Email address", "LabeledBy resolves to the caption's element");
    assert_eq!(read.6, "I agree");
    assert_eq!(read.7, UIA_CheckBoxControlTypeId, "a custom container reports its declared role");
    assert_eq!((read.8, read.9), (3, 250), "a virtualized item reports its true position");
    assert_eq!(read.10, 2, "and how deep in the tree it is");
}

/// A client toggles the custom check box and sets the custom slider; each
/// arrives as the component's `AccessibilityAction`, and the provider then
/// reports the state the component rendered.
///
/// Catches: patterns offered but never wired to the component, a pattern
/// that reports its own assumed state instead of the component's, and
/// out-of-range values passed through.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_patterns_round_trip_through_the_component() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (agree, volume) = (hwnd(&harness, "agree"), hwnd(&harness, "volume"));

    let observed = with_client(&mut harness, move |automation| {
        let agree = element(automation, agree);
        let volume = element(automation, volume);
        // SAFETY: (whole block) pattern calls on live elements.
        unsafe {
            let toggle: IUIAutomationTogglePattern =
                agree.GetCurrentPatternAs(UIA_TogglePatternId).expect("a toggle pattern");
            let before = toggle.CurrentToggleState().unwrap();
            toggle.Toggle().expect("toggle");
            let after = toggle.CurrentToggleState().unwrap();

            let range: IUIAutomationRangeValuePattern =
                volume.GetCurrentPatternAs(UIA_RangeValuePatternId).expect("a range pattern");
            let initial = range.CurrentValue().unwrap();
            let maximum = range.CurrentMaximum().unwrap();
            range.SetValue(42.0).expect("set in range");
            let set = range.CurrentValue().unwrap();
            let rejected = range.SetValue(500.0).is_err();
            (before, after, initial, maximum, set, rejected, volume.CurrentControlType().unwrap())
        }
    });
    assert_eq!((observed.0, observed.1), (ToggleState_Off, ToggleState_On));
    assert!((observed.2 - 30.0).abs() < f64::EPSILON);
    assert!((observed.3 - 100.0).abs() < f64::EPSILON);
    assert!(
        (observed.4 - 42.0).abs() < f64::EPSILON,
        "the provider reports the component's new value"
    );
    assert!(observed.5, "an out-of-range value is refused, not clamped silently");
    assert_eq!(observed.6, UIA_SliderControlTypeId);
    let log = log.borrow();
    assert!(log.iter().any(|entry| entry.ends_with("None:Toggle")), "{log:?}");
    assert!(log.iter().any(|entry| entry.ends_with("None:SetRangeValue(Scalar(42.0))")), "{log:?}");
}

/// A canvas' virtual elements are navigable children with their own names
/// and patterns; invoking one reaches the component with its element id;
/// and an element the component stops declaring becomes unavailable to the
/// client that still holds it.
///
/// Catches: fragment navigation that never reaches the elements, invoke
/// actions that lose the element id, and a stale fragment that keeps
/// answering for an element that no longer exists.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_virtual_elements_are_navigable_invokable_and_disconnected() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let chart = hwnd(&harness, "chart");
    let advance = "advance";

    let (to_ui, from_client) = channel::<(String, Vec<String>)>();
    let (to_client, from_ui) = channel::<()>();
    let (done, finished) = channel::<(bool, bool)>();
    let worker = std::thread::spawn(move || {
        client_thread(chart, &to_ui, &from_ui, &done);
    });

    let (kind, names) = pump_until(&mut harness, &from_client, Duration::from_secs(30));
    assert_eq!(kind, format!("{UIA_CustomControlTypeId:?}"));
    assert_eq!(names, ["Bar A", "Bar B"]);
    assert!(
        log.borrow().iter().any(|entry| entry == "chart:Some(\"bar-a\"):Invoke"),
        "invoking a virtual element reaches the component with its id: {:?}",
        log.borrow()
    );

    // The component drops `bar-b` (and changes its live status line).
    harness.click(WindowId::PRIMARY, advance);
    to_client.send(()).unwrap();
    let (stale_is_gone, remaining_is_one) =
        pump_until(&mut harness, &finished, Duration::from_secs(30));
    worker.join().unwrap();
    assert!(stale_is_gone, "a removed element answers UIA_E_ELEMENTNOTAVAILABLE");
    assert!(remaining_is_one, "the canvas now has exactly one child");
}

fn client_thread(
    chart: usize,
    to_ui: &Sender<(String, Vec<String>)>,
    from_ui: &Receiver<()>,
    done: &Sender<(bool, bool)>,
) {
    // SAFETY: first COM call on this thread.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().expect("MTA");
    {
        // SAFETY: (whole block) UI Automation client calls on live objects.
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let chart = element(&automation, chart);
            // The control view — what assistive technology navigates.
            let all = automation.ControlViewCondition().unwrap();
            let children = chart.FindAll(TreeScope_Children, &all).unwrap();
            let count = children.Length().unwrap();
            let elements: Vec<_> = (0..count).map(|i| children.GetElement(i).unwrap()).collect();
            let names = elements.iter().map(name).collect();
            let invoke: IUIAutomationInvokePattern =
                elements[0].GetCurrentPatternAs(UIA_InvokePatternId).expect("an invoke pattern");
            invoke.Invoke().expect("invoke");
            to_ui.send((format!("{:?}", chart.CurrentControlType().unwrap()), names)).unwrap();

            from_ui.recv().unwrap();
            let stale = elements[1].CurrentName();
            let stale_is_gone = stale.is_err();
            let remaining = chart.FindAll(TreeScope_Children, &all).unwrap().Length().unwrap();
            drop(elements);
            done.send((stale_is_gone, remaining == 1)).unwrap();
        }
    }
    // SAFETY: pairs the initialization above.
    unsafe { CoUninitialize() };
}

/// Runs `act` with a client listening for live-region changes, and gives it
/// the name each region it heard of had when it read it.
#[allow(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "`windows::core::implement` generates the listener's COM plumbing"
)]
fn hearing_live_regions<R>(
    harness: &mut NativeHarness,
    act: impl FnOnce(&mut NativeHarness, &Receiver<String>) -> R,
) -> R {
    #[implement(IUIAutomationEventHandler)]
    struct Listener(std::sync::Mutex<Sender<String>>);

    impl IUIAutomationEventHandler_Impl for Listener_Impl {
        fn HandleAutomationEvent(
            &self,
            sender: Ref<'_, IUIAutomationElement>,
            _id: UIA_EVENT_ID,
        ) -> windows::core::Result<()> {
            let text = sender.as_ref().map(name).unwrap_or_default();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = self.0.lock().unwrap().send(text);
            Ok(())
        }
    }

    let top = harness.hwnd(WindowId::PRIMARY) as usize;
    let (events, heard) = channel::<String>();
    let (registered, is_registered) = channel::<()>();
    let (stop, should_stop) = channel::<()>();
    let worker = std::thread::spawn(move || {
        // SAFETY: (whole block) COM setup and client calls on this thread.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().expect("MTA");
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let root = element(&automation, top);
            let listener: IUIAutomationEventHandler =
                Listener(std::sync::Mutex::new(events)).into();
            automation
                .AddAutomationEventHandler(
                    UIA_LiveRegionChangedEventId,
                    &root,
                    TreeScope_Subtree,
                    None,
                    &listener,
                )
                .expect("subscribing to live-region changes");
            registered.send(()).unwrap();
            should_stop.recv().unwrap();
            automation.RemoveAllEventHandlers().unwrap();
            drop(listener);
            drop(root);
            drop(automation);
            CoUninitialize();
        }
    });
    pump_until(harness, &is_registered, Duration::from_secs(30));
    let result = act(harness, &heard);
    stop.send(()).unwrap();
    // Keep pumping while the client unsubscribes: removing handlers calls
    // back into this apartment.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !worker.is_finished() {
        harness.pump();
        assert!(Instant::now() < deadline, "the client did not unsubscribe in time");
        std::thread::sleep(Duration::from_millis(2));
    }
    worker.join().unwrap();
    result
}

/// A live-region change is announced to a client listening for it.
///
/// Catches: notifications raised inside the runtime borrow (a reentrancy
/// hazard this bridge is designed around) or never raised at all.
#[test]
fn native_uia_live_region_change_is_announced() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let announced = hearing_live_regions(&mut harness, |harness, heard| {
        harness.click(WindowId::PRIMARY, "advance");
        pump_until(harness, heard, Duration::from_secs(30))
    });
    assert_eq!(announced, "Saved", "the live region is announced with its new text");
}

/// A status line that says how often its button was pressed.
struct Counter {
    pressed: u32,
}

impl Component for Counter {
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
        Node::column(
            "root",
            [
                Node::label("status", self.pressed.to_string()).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite),
                ),
                Node::button("more", "More"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
        }
    }
}

/// L3.7.4: a region that changes with every click is announced once an
/// interval, its last value when it rests, and then no timer is left.
#[test]
fn native_uia_a_busy_live_region_is_announced_once_an_interval() {
    const PRESSES: usize = 30;
    let mut application =
        Application::new(Counter::new(()), Window::new("busy", Size::new(320, 200)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let waits = |harness: &mut NativeHarness| {
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            runtime.renderer.accessibility.uia_mut().announcement_waits()
        })
    };
    let heard = hearing_live_regions(&mut harness, |harness, heard| {
        for _ in 0..PRESSES {
            harness.click(WindowId::PRIMARY, "more");
        }
        let mut texts = Vec::new();
        while waits(harness) || texts.last().is_none_or(|text| text != "30") {
            texts.push(pump_until(harness, heard, Duration::from_secs(30)));
        }
        texts
    });
    assert_eq!(heard.last().map(String::as_str), Some("30"), "{heard:?}");
    // What was raised, not what was heard: a client reads a region some time
    // after the event, so the first that it hears of may be the last value.
    let announced = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime.renderer.accessibility.uia().announced()
    });
    // Clicks as slow as three a second would still pass.
    assert!(announced < PRESSES / 2, "{announced} announcements: {heard:?}");
}

/// L3.7.4: a window that closes while one of its regions waits.
#[test]
fn native_uia_nothing_waits_in_a_window_that_closed() {
    let mut application =
        Application::new(Counter::new(()), Window::new("closed", Size::new(320, 200)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let waits = |harness: &NativeHarness| {
        harness.with_runtime(WindowId::PRIMARY, |runtime| {
            runtime.renderer.accessibility.uia().announcement_waits()
        })
    };
    harness.click(WindowId::PRIMARY, "more");
    harness.click(WindowId::PRIMARY, "more");
    assert!(waits(&harness), "the second value waits");
    // Killing a timer says whether there was one.
    let timer = |harness: &NativeHarness| {
        let window = harness.hwnd(WindowId::PRIMARY);
        // SAFETY: `window` is live; a timer that is not set is not killed.
        unsafe { KillTimer(window, ANNOUNCE_TIMER_ID) != 0 }
    };
    assert!(timer(&harness), "the timer is set for it");
    // Set again, as it was: far enough away not to fire here.
    // SAFETY: `window` is live, and a null callback posts `WM_TIMER` to it.
    unsafe { SetTimer(harness.hwnd(WindowId::PRIMARY), ANNOUNCE_TIMER_ID, 60_000, None) };
    // What `WM_DESTROY` does first, on a window that can still be asked.
    let ready = harness.with_runtime_mut(WindowId::PRIMARY, release_window);
    raise(ready);
    assert!(!timer(&harness), "the timer is gone with what it was for");
    assert!(!waits(&harness), "nothing waits for a window that is gone");
    harness.request_close(WindowId::PRIMARY);
    assert!(!waits(&harness));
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

/// U36b review, L1, L2, L7: regions that appear with their text are heard,
/// and one without a name by what is in it.
#[test]
fn native_uia_regions_that_appear_are_announced_with_what_is_in_them() {
    let mut application =
        Application::new(Notices::new(()), Window::new("notices", Size::new(320, 200)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (mut first, then) = hearing_live_regions(&mut harness, |harness, heard| {
        let hear = |harness: &mut NativeHarness, count: usize| -> Vec<String> {
            harness.click(WindowId::PRIMARY, "next");
            (0..count).map(|_| pump_until(harness, heard, Duration::from_secs(30))).collect()
        };
        let first = hear(harness, 3);
        let mut then = hear(harness, 1);
        // Time for whatever else was raised to be delivered: a client's
        // whole round trip.
        with_client(harness, |_| ());
        then.extend(heard.try_iter());
        (first, then)
    });
    // A client's threads may take events of one moment in another order.
    first.sort();
    assert_eq!(first, ["Fire", "Saved", "Too short"]);
    assert_eq!(then, ["Sent"], "the toast alone changed");
}

/// Panics on any assistive-technology action.
struct Fragile;

impl Component for Fragile {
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
        Node::column(
            "root",
            [Node::column_with_layout("fragile", [], fixed(120, 24), ColumnStyle::new())
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Button)
                        .name("Fragile")
                        .action(AccessibleActionKind::Invoke),
                )],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::AccessibilityAction { .. } = event {
            panic!("a screen-reader action panicked on purpose");
        }
    }
}

/// A screen reader's action that panics follows the panic policy, as the
/// same panic from a mouse click does, instead of aborting the process
/// from inside a COM method (L6-F12).
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_an_action_that_panics_follows_the_panic_policy() {
    let mut application = Application::new(Fragile, Window::new("fragile", Size::new(320, 200)));
    application.set_panic_policy(rustnative_core::PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let fragile = hwnd(&harness, "fragile");

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let invoked = with_client(&mut harness, move |automation| {
        let fragile = element(automation, fragile);
        // SAFETY: pattern calls on a live element.
        unsafe {
            let invoke: IUIAutomationInvokePattern =
                fragile.GetCurrentPatternAs(UIA_InvokePatternId).expect("an invoke pattern");
            let first = invoke.Invoke().is_err();
            // Survivable twice, as `ReportAndContinue` promises.
            let second = invoke.Invoke().is_err();
            (first, second, name(&fragile))
        }
    });
    std::panic::set_hook(previous_hook);

    assert_eq!(invoked, (true, true, "Fragile".to_owned()), "each panic answers an error");
    assert!(!harness.quit_requested(), "the policy kept the application running");
    assert!(harness.error_for(WindowId::PRIMARY).is_none());
    assert!(NativeHarness::window_exists(harness.hwnd(WindowId::PRIMARY)));
}

/// One node for each pattern a client acts through; whatever it does there
/// is noted, and panics.
struct FragileKinds {
    heard: Log,
}

impl Component for FragileKinds {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { heard: Log::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        use AccessibilityRole as Role;
        use AccessibleActionKind as Kind;
        let of = |key: &str, info: AccessibilityInfo| {
            Node::column_with_layout(key, [], fixed(120, 24), ColumnStyle::new())
                .with_accessibility(info.name(key))
        };
        let info = AccessibilityInfo::new;
        Node::column(
            "root",
            [
                of("value", info(Role::TextInput).text_value("a").action(Kind::SetValue)),
                of("range", info(Role::Slider).range(0.0, 9.0, 1.0, 1.0).action(Kind::SetValue)),
                of(
                    "toggle",
                    info(Role::CheckBox).checked(CheckedState::Unchecked).action(Kind::Toggle),
                ),
                of(
                    "expand",
                    info(Role::Button).expanded(false).action(Kind::Expand).action(Kind::Collapse),
                ),
                of("select", info(Role::ListItem).selected(false).action(Kind::Select)),
                of("scroll", info(Role::ListItem).action(Kind::ScrollIntoView)),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::AccessibilityAction { action, .. } = event {
            self.heard.borrow_mut().push(format!("{:?}", action.kind()));
            panic!("a screen reader's {action:?} panicked on purpose");
        }
    }
}

/// Invoke is one of seven patterns a client acts through, each a COM object
/// of its own: a panic in any follows the panic policy (L6-F12).
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_a_panic_in_any_pattern_follows_the_panic_policy() {
    let component = FragileKinds::new(());
    let heard = component.heard.clone();
    let mut application =
        Application::new(component, Window::new("fragile kinds", Size::new(320, 400)));
    application.set_panic_policy(rustnative_core::PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let keys = ["value", "range", "toggle", "expand", "select", "scroll"];
    let windows = keys.map(|key| hwnd(&harness, key));

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let (refused, names) = with_client(&mut harness, move |automation| {
        let [value, range, toggle, expand, select, scroll] =
            windows.map(|window| element(automation, window));
        // SAFETY: (whole block) pattern calls and reads on live elements.
        unsafe {
            let text: IUIAutomationValuePattern =
                value.GetCurrentPatternAs(UIA_ValuePatternId).expect("a value pattern");
            let number: IUIAutomationRangeValuePattern =
                range.GetCurrentPatternAs(UIA_RangeValuePatternId).expect("a range pattern");
            let check: IUIAutomationTogglePattern =
                toggle.GetCurrentPatternAs(UIA_TogglePatternId).expect("a toggle pattern");
            let open: IUIAutomationExpandCollapsePattern =
                expand.GetCurrentPatternAs(UIA_ExpandCollapsePatternId).expect("an expand pattern");
            let item: IUIAutomationSelectionItemPattern = select
                .GetCurrentPatternAs(UIA_SelectionItemPatternId)
                .expect("a selection pattern");
            let view: IUIAutomationScrollItemPattern =
                scroll.GetCurrentPatternAs(UIA_ScrollItemPatternId).expect("a scroll pattern");
            let refused = [
                text.SetValue(&BSTR::from("b")).is_err(),
                number.SetValue(5.0).is_err(),
                check.Toggle().is_err(),
                open.Expand().is_err(),
                open.Collapse().is_err(),
                item.Select().is_err(),
                item.AddToSelection().is_err(),
                view.ScrollIntoView().is_err(),
            ];
            (refused, [value, range, toggle, expand, select, scroll].map(|of| name(&of)))
        }
    });
    std::panic::set_hook(previous_hook);

    // Heard, so each was refused for its panic and for nothing else.
    assert_eq!(
        *heard.borrow(),
        [
            "SetValue",
            "SetValue",
            "Toggle",
            "Expand",
            "Collapse",
            "Select",
            "Select",
            "ScrollIntoView"
        ]
    );
    assert_eq!(refused, [true; 8], "each panic answers an error");
    assert_eq!(names, keys, "and each element still answers");
    assert!(!harness.quit_requested(), "the policy kept the application running");
    assert!(NativeHarness::window_exists(harness.hwnd(WindowId::PRIMARY)));
}
