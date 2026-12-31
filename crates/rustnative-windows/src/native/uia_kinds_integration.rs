//! What a real UI Automation client finds on every native kind, and what it
//! is refused (U38 re-review 1: R1, R3, R9).
//!
//! Once this backend answers `WM_GETOBJECT` for a system control, UI
//! Automation stops consulting the control's own proxy, so a pattern the
//! proxy used to offer silently disappears unless this backend's provider
//! offers it (the button's Invoke, then the field's Value). The table test
//! below asks the client, through the same marshaled round trip a screen
//! reader uses (`uia_integration::with_client`), for every pattern each kind
//! promises (`uia::promised`), and operates each one: a pattern that is
//! missing, reads wrong, or does nothing fails.
#![allow(
    non_upper_case_globals,
    reason = "matching on the `windows` crate's UI Automation id constants, which keep Microsoft's names"
)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, CalendarDate, Component, Control, Event,
    LayoutStyle, Node, NodeId, Size, SizeMode, Window, WindowId,
};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState_Expanded, IUIAutomation, IUIAutomationElement, IUIAutomationElementArray,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationRangeValuePattern,
    IUIAutomationScrollItemPattern, IUIAutomationSelectionItemPattern,
    IUIAutomationSelectionPattern, IUIAutomationTextPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, TextUnit_Character, TreeScope_Children, TreeScope_Subtree,
    UIA_ControlTypePropertyId, UIA_EditControlTypeId, UIA_ExpandCollapsePatternId,
    UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId, UIA_ListItemControlTypeId, UIA_PATTERN_ID,
    UIA_RangeValuePatternId, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId,
    UIA_SelectionPatternId, UIA_TextPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BSTR, HRESULT, HSTRING};

use super::harness::NativeHarness;
use super::uia::{
    UIA_E_ELEMENTNOTAVAILABLE, UIA_E_ELEMENTNOTENABLED, UIA_E_INVALIDOPERATION, promised,
    subclass::answers_for,
};
use super::uia_integration::{element, pump_until, with_client};

type Log = Rc<RefCell<Vec<Event>>>;

#[derive(Clone)]
struct Props {
    log: Log,
}

impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.log, &other.log)
    }
}

fn fixed(width: u32, height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
}

/// One node of every kind realized as a system control. Those with items
/// show the chosen one; the others go on showing the same.
struct Kinds {
    props: Props,
    chosen: [usize; 3],
}

impl Component for Kinds {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self { props, chosen: [0; 3] }
    }

    fn props(&self) -> &Props {
        &self.props
    }

    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let control = |key: &str, control: Control| Node::control(key, control);
        let [tab, select, list] = self.chosen;
        let [select, list] = [select, list].map(Some);
        Node::column(
            "root",
            vec![
                Node::label("label", "Caption"),
                Node::button("button", "Press"),
                Node::text_input("input", "typed"),
                Node::text_input("fixed", "kept").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).read_only(true),
                ),
                Node::tab_bar("tabs", ["One", "Two"], tab, fixed(200, 30)),
                control("check", Control::Checkbox { label: "Check".into(), checked: false }),
                control("toggle", Control::Toggle { label: "Toggle".into(), on: false }),
                control("radio", Control::Radio { label: "Radio".into(), selected: false }),
                control("slider", Control::Slider { value: 3, min: 0, max: 10 }),
                control("progress", Control::Progress { percent: Some(40) }),
                control(
                    "select",
                    Control::Select { options: vec!["a".into(), "b".into()], selected: select },
                ),
                control(
                    "list",
                    Control::ListBox { items: vec!["x".into(), "y".into()], selected: list },
                ),
                control(
                    "date",
                    Control::DatePicker { date: CalendarDate::new(2026, 1, 2).expect("a date") },
                ),
                control("spin", Control::Spinner { value: 2, min: 0, max: 9 }),
                control("link", Control::Link { text: "Open".into() }),
                control("multi", Control::MultilineText { value: "lines".into() }),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::TabSelected { index, .. } => self.chosen[0] = index,
            Event::SelectionChanged { target, index: Some(index) } => {
                self.chosen[if target == NodeId::from_key("select") { 1 } else { 2 }] = index;
            }
            _ => {}
        }
        self.props.log.borrow_mut().push(event);
    }
}

/// Every key in [`Kinds`], in order.
const KEYS: [&str; 16] = [
    "label", "button", "input", "fixed", "tabs", "check", "toggle", "radio", "slider", "progress",
    "select", "list", "date", "spin", "link", "multi",
];

/// What the client is asked about one node.
struct Row {
    key: &'static str,
    hwnd: usize,
    patterns: Vec<UIA_PATTERN_ID>,
    text: Option<String>,
    /// What its Value is set to.
    new_text: &'static str,
    range: Option<f64>,
    /// Whether a person moves its range value.
    moves: bool,
    read_only: bool,
    /// Whether its element takes the keyboard, if this crate answers for it.
    focusable: Option<bool>,
}

fn pattern_name(pattern: UIA_PATTERN_ID) -> &'static str {
    match pattern {
        UIA_InvokePatternId => "Invoke",
        UIA_ValuePatternId => "Value",
        UIA_RangeValuePatternId => "RangeValue",
        UIA_TogglePatternId => "Toggle",
        UIA_ExpandCollapsePatternId => "ExpandCollapse",
        UIA_SelectionItemPatternId => "SelectionItem",
        UIA_ScrollItemPatternId => "ScrollItem",
        UIA_SelectionPatternId => "Selection",
        _ => "?",
    }
}

/// Asks for and operates every promised pattern of `row`; returns what was
/// wrong, and the operations that must have reached the component.
fn exercise(
    automation: &IUIAutomation,
    row: &Row,
) -> (Vec<String>, Vec<(&'static str, &'static str)>) {
    let element = element(automation, row.hwnd);
    let mut problems = Vec::new();
    let mut acted = Vec::new();
    let key = row.key;
    if let Some(focusable) = row.focusable {
        // SAFETY: plain property reads on a live element.
        let state = unsafe { (element.CurrentIsKeyboardFocusable(), element.CurrentIsEnabled()) };
        let state = (
            state.0.map(windows::core::BOOL::as_bool).ok(),
            state.1.map(windows::core::BOOL::as_bool).ok(),
        );
        if state != (Some(focusable), Some(true)) {
            problems.push(format!("{key}: focusable is {state:?}, the node says {focusable}"));
        }
    }
    for &pattern in &row.patterns {
        let name = pattern_name(pattern);
        // SAFETY: (whole block) pattern calls on a live element.
        let outcome: Result<(), String> = unsafe {
            match pattern {
                UIA_InvokePatternId => element
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(pattern)
                    .and_then(|invoke| invoke.Invoke())
                    .map(|()| acted.push((key, name)))
                    .map_err(|error| error.to_string()),
                UIA_ValuePatternId => value(&element, row).map(|set| {
                    if set {
                        acted.push((key, name));
                    }
                }),
                UIA_RangeValuePatternId => element
                    .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(pattern)
                    .map_err(|error| error.to_string())
                    .and_then(|range| {
                        let current = range.CurrentValue().map_err(|error| error.to_string())?;
                        if let Some(expected) = row.range
                            && (current - expected).abs() > 0.5
                        {
                            return Err(format!("reads {current}, the node says {expected}"));
                        }
                        if !row.moves {
                            return Ok(());
                        }
                        if range.CurrentIsReadOnly().map_err(|e| e.to_string())?.as_bool() {
                            return Err("IsReadOnly, and a person can move it".to_owned());
                        }
                        // The nearest value the control can show.
                        range.SetValue(6.6).map_err(|e| format!("SetValue failed: {e}"))?;
                        acted.push((key, name));
                        Ok(())
                    }),
                // Its items are operated below ([`select_second`]).
                UIA_SelectionPatternId => element
                    .GetCurrentPatternAs::<IUIAutomationSelectionPattern>(pattern)
                    .and_then(|selection| selection.GetCurrentSelection()?.GetElement(0))
                    .and_then(|chosen| chosen.CurrentName())
                    .map_err(|error| error.to_string())
                    .and_then(|chosen| {
                        let chosen = chosen.to_string();
                        if Some(&chosen) == row.text.as_ref() {
                            Ok(())
                        } else {
                            Err(format!("{chosen:?} is chosen, the node says {:?}", row.text))
                        }
                    }),
                UIA_TogglePatternId => element
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(pattern)
                    .and_then(|toggle| toggle.Toggle())
                    .map(|()| acted.push((key, name)))
                    .map_err(|error| error.to_string()),
                UIA_SelectionItemPatternId => element
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(pattern)
                    .and_then(|item| item.Select())
                    .map(|()| acted.push((key, name)))
                    .map_err(|error| error.to_string()),
                UIA_ExpandCollapsePatternId => element
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(pattern)
                    .map_err(|error| error.to_string())
                    .and_then(|expand| {
                        expand.Expand().map_err(|error| error.to_string())?;
                        let state =
                            expand.CurrentExpandCollapseState().map_err(|e| e.to_string())?;
                        let _collapsed = expand.Collapse();
                        if state == ExpandCollapseState_Expanded {
                            Ok(())
                        } else {
                            Err("Expand left it collapsed".to_owned())
                        }
                    }),
                UIA_ScrollItemPatternId => element
                    .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(pattern)
                    .and_then(|item| item.ScrollIntoView())
                    .map_err(|error| error.to_string()),
                _ => Err("no check written for this pattern".to_owned()),
            }
        };
        if let Err(problem) = outcome {
            problems.push(format!("{key}: {name}: {problem}"));
        }
    }
    (problems, acted)
}

/// Reads the Value pattern and, unless the field is read-only, sets it;
/// returns whether it set it.
///
/// # Safety
///
/// `element` is a live element.
unsafe fn value(element: &IUIAutomationElement, row: &Row) -> Result<bool, String> {
    // SAFETY: (whole block) pattern calls on a live element.
    unsafe {
        let pattern = element
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .map_err(|error| error.to_string())?;
        let current = pattern.CurrentValue().map_err(|error| error.to_string())?.to_string();
        if let Some(expected) = &row.text
            && &current != expected
        {
            return Err(format!("reads {current:?}, the node says {expected:?}"));
        }
        let read_only = pattern.CurrentIsReadOnly().map_err(|error| error.to_string())?.as_bool();
        if read_only != row.read_only {
            return Err(format!("IsReadOnly is {read_only}, the node says {}", row.read_only));
        }
        if row.key == "date" {
            // Before Windows' calendar: the control could not show it.
            let refused = pattern.SetValue(&BSTR::from("1600-12-31"));
            if refused.as_ref().err().map(windows::core::Error::code) != Some(E_INVALIDARG) {
                return Err(format!("SetValue of 1600-12-31: {refused:?}"));
            }
        }
        let set = pattern.SetValue(&BSTR::from(row.new_text));
        match (row.read_only, set) {
            (true, Ok(())) => Err("a read-only value took a new one".to_owned()),
            (true, Err(_)) => Ok(false),
            (false, Ok(())) => Ok(true),
            (false, Err(error)) => Err(format!("SetValue failed: {error}")),
        }
    }
}

/// Opens a combo box, for its `count` items: its list is there a moment after
/// the box says it is open, and closes when another window is given the
/// keyboard, which may be what a person at this desktop does.
fn opened_items(
    automation: &IUIAutomation,
    combo: &IUIAutomationElement,
    count: i32,
) -> windows::core::Result<IUIAutomationElementArray> {
    let started = Instant::now();
    // SAFETY: (whole block) navigation and pattern calls on a live element.
    unsafe {
        let open = combo.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
            UIA_ExpandCollapsePatternId,
        )?;
        let kind = VARIANT::from(UIA_ListItemControlTypeId.0);
        let item = automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &kind)?;
        open.Expand()?;
        loop {
            let items = combo.FindAll(TreeScope_Subtree, &item)?;
            if items.Length()? == count || started.elapsed() > Duration::from_secs(10) {
                return Ok(items);
            }
            if open.CurrentExpandCollapseState()? != ExpandCollapseState_Expanded {
                open.Expand()?;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The second of a tab bar's, a list's or a combo box's two items, the last
/// of which it opens.
pub(super) fn second_item(
    automation: &IUIAutomation,
    key: &str,
    hwnd: usize,
) -> windows::core::Result<IUIAutomationElement> {
    let container = element(automation, hwnd);
    // SAFETY: (whole block) navigation on live elements.
    unsafe {
        let items = if key == "select" {
            opened_items(automation, &container, 2)?
        } else {
            container.FindAll(TreeScope_Children, &automation.CreateTrueCondition()?)?
        };
        items.GetElement(1)
    }
}

/// Selects item `index` of the `count` that a list has, or a `combo` box,
/// which it opens and closes again.
pub(super) fn item(
    automation: &IUIAutomation,
    combo: bool,
    hwnd: usize,
    count: i32,
    index: i32,
) -> windows::core::Result<()> {
    let container = element(automation, hwnd);
    // SAFETY: (whole block) navigation and pattern calls on live elements.
    unsafe {
        let items = if combo {
            opened_items(automation, &container, count)?
        } else {
            container.FindAll(TreeScope_Children, &automation.CreateTrueCondition()?)?
        };
        let chosen = items
            .GetElement(index)?
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .and_then(|item| item.Select());
        if combo {
            container
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )?
                .Collapse()?;
        }
        chosen
    }
}

/// Selects [`second_item`], as a screen reader does; its container must
/// offer Selection (a combo box's list does, not the box) and the item
/// `SelectionItem`.
fn select_second(automation: &IUIAutomation, key: &str, hwnd: usize) -> Result<(), String> {
    let container = element(automation, hwnd);
    // SAFETY: (whole block) pattern calls on live elements.
    unsafe {
        if key != "select" {
            container
                .GetCurrentPattern(UIA_SelectionPatternId)
                .map_err(|error| format!("{key}: Selection: {error}"))?;
        }
        second_item(automation, key, hwnd)
            .and_then(|second| {
                second.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )
            })
            .and_then(|item| item.Select())
            .map_err(|error| format!("{key}: the second item's SelectionItem: {error}"))?;
        if key == "select" {
            container
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
                .and_then(|combo| combo.Collapse())
                .map_err(|error| format!("{key}: {error}"))?;
        }
        Ok(())
    }
}

/// Every native kind offers a real client each pattern it promises, and
/// each one reads what the node says and reaches the component.
///
/// Catches: a pattern withheld on the assumption that the control's own
/// proxy provides it, when answering `WM_GETOBJECT` has switched that proxy
/// off (the Invoke defect of fix round 1, then Value on a text field); a
/// read-only field that takes a value; and a system control whose proxy
/// does not honour what the portable model declares, as a trackbar's (30 for
/// 3), a date picker's (the locale's date), and a spinner's (no range) do
/// not (L4-F8, U51 A31).
///
/// That a radio button is not chosen a second time by the keyboard a client's
/// choice brings it shows here only on the desktop a person sees
/// ([`persons_desktop`]). On any other this test passes without it, and
/// `native_a_radio_button_is_not_chosen_by_the_keyboard_that_reaches_it` is
/// what proves it.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_every_native_kind_offers_what_it_promises() {
    let log = Log::default();
    let mut application = Application::new(
        Kinds::new(Props { log: log.clone() }),
        Window::new("kinds", Size::new(480, 1000)),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let rows: Vec<Row> = KEYS
        .iter()
        .map(|&key| {
            harness.with_runtime(WindowId::PRIMARY, |runtime| {
                let id = NodeId::from_key(key);
                let hwnd = runtime.renderer.registry.get(id).expect("a window").told_hwnd();
                let node = runtime.renderer.snapshot.get(id).expect("the node");
                let info = &node.accessibility;
                let text = match info.value() {
                    Some(rustnative_core::AccessibleValue::Text(text)) => Some(text.clone()),
                    _ if answers_for(node.kind, node.control.as_ref()) => node.text.clone(),
                    _ => None,
                };
                let control = node.control.as_ref();
                let range = match info.value() {
                    Some(rustnative_core::AccessibleValue::Range { current, .. }) => {
                        Some(f64::from(current.get()))
                    }
                    _ => None,
                };
                Row {
                    key,
                    hwnd: hwnd as usize,
                    patterns: promised(node),
                    text,
                    new_text: match control {
                        Some(Control::DatePicker { .. }) => "2026-03-04",
                        _ => "changed",
                    },
                    range,
                    moves: matches!(
                        control,
                        Some(Control::Slider { .. } | Control::Spinner { .. })
                    ),
                    read_only: info.is_read_only(),
                    // A spinner's field has an element of its own.
                    focusable: answers_for(node.kind, control)
                        .then(|| info.is_focusable() && key != "spin"),
                }
            })
        })
        .collect();
    let containers = ["tabs", "list", "select"]
        .map(|key| (key, harness.expect_control(WindowId::PRIMARY, key) as usize));
    let promises: Vec<String> = rows
        .iter()
        .map(|row| {
            let names: Vec<&str> = row.patterns.iter().map(|p| pattern_name(*p)).collect();
            format!("{}: {}", row.key, names.join(" "))
        })
        .collect();

    let (mut problems, acted) = with_client(&mut harness, move |automation| {
        let mut problems = Vec::new();
        let mut acted = Vec::new();
        for row in &rows {
            let (wrong, done) = exercise(automation, row);
            problems.extend(wrong);
            acted.extend(done);
        }
        for (key, hwnd) in containers {
            match select_second(automation, key, hwnd) {
                Ok(()) => acted.push((key, "SelectionItem")),
                Err(problem) => problems.push(problem),
            }
        }
        (problems, acted)
    });
    harness.pump();

    let log = log.borrow();
    for (key, pattern) in acted {
        let id = NodeId::from_key(key);
        if !log.iter().any(|event| event.target() == Some(id)) {
            problems.push(format!("{key}: {pattern}: nothing reached the component"));
        }
    }
    assert!(
        log.iter().any(|event| matches!(
            event,
            Event::TextChanged { target, value }
                if *target == NodeId::from_key("input") && value == "changed"
        )),
        "a Value set on a text field reaches the component as an edit: {log:?}"
    );
    assert!(
        problems.is_empty(),
        "patterns missing or inert:\n{}\npromised:\n{}",
        problems.join("\n"),
        promises.join("\n")
    );
    let id = NodeId::from_key;
    let date = CalendarDate::new(2026, 3, 4).expect("a date");
    for expected in [
        Event::Toggled { target: id("radio"), on: true },
        Event::ValueChanged { target: id("slider"), value: 7 },
        Event::ValueChanged { target: id("spin"), value: 7 },
        Event::DateChanged { target: id("date"), date },
        Event::SelectionChanged { target: id("list"), index: Some(1) },
        Event::SelectionChanged { target: id("select"), index: Some(1) },
        Event::TabSelected { target: id("tabs"), index: 1 },
    ] {
        let told = log.iter().filter(|event| **event == expected).count();
        assert_eq!(told, 1, "once, as a person's own change, {expected:?}: {log:?}");
    }
}

/// Whether this thread's desktop is the one a person sees and types on.
///
/// Only there does a client's `SetFocus` move the keyboard. Elsewhere each
/// call answers after two seconds that it did, and it did not.
fn persons_desktop() -> bool {
    use windows_sys::Win32::System::StationsAndDesktops::{
        GetThreadDesktop, GetUserObjectInformationW, UOI_IO,
    };
    let mut receives_input: windows_sys::core::BOOL = 0;
    // SAFETY: this thread's own desktop, whose handle is not to be closed,
    // and a writable `BOOL` with its size, as `UOI_IO` asks for.
    let known = unsafe {
        GetUserObjectInformationW(
            GetThreadDesktop(windows_sys::Win32::System::Threading::GetCurrentThreadId()),
            UOI_IO,
            (&raw mut receives_input).cast(),
            u32::try_from(size_of::<windows_sys::core::BOOL>()).expect("four bytes"),
            std::ptr::null_mut(),
        )
    } != 0;
    assert!(known, "Windows knows a thread's desktop");
    receives_input != 0
}

/// Asks `hwnd`'s element, and everything in it, for all a client can ask a
/// control to do, the keyboard included if `keyboard` ([`persons_desktop`]).
/// What comes of it is seen in the component.
///
/// But the default action of the control alone, not of an item, a link or a
/// button in it: for those the system's proxy moves the real mouse there and
/// clicks, which reaches whatever window is in front, perhaps another
/// application's. Such a click needs no test here, as Windows gives a disabled
/// window none.
fn ask_everything(automation: &IUIAutomation, hwnd: usize, keyboard: bool) {
    let own = element(automation, hwnd);
    // SAFETY: (whole block) navigation and pattern calls on live elements.
    unsafe {
        let open = own
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId);
        // Refused at once behind a dialog.
        let opened = open.is_ok() && opened_items(automation, &own, 2).is_ok();
        let all = automation.CreateTrueCondition().expect("a condition");
        // With the element itself.
        let within = own.FindAll(TreeScope_Subtree, &all).expect("elements");
        for index in 0..within.Length().expect("a count") {
            let Ok(asked) = within.GetElement(index) else { continue };
            macro_rules! ask {
                ($pattern:ident, $id:ident, $ask:expr) => {
                    if let Ok(pattern) = asked.GetCurrentPatternAs::<$pattern>($id) {
                        let ask: fn(&$pattern) -> windows::core::Result<()> = $ask;
                        drop(ask(&pattern));
                    }
                };
            }
            if index == 0 {
                ask!(IUIAutomationInvokePattern, UIA_InvokePatternId, |it| it.Invoke());
                ask!(IUIAutomationLegacyIAccessiblePattern, UIA_LegacyIAccessiblePatternId, |it| {
                    it.DoDefaultAction()
                });
            }
            ask!(IUIAutomationTogglePattern, UIA_TogglePatternId, |it| it.Toggle());
            ask!(IUIAutomationValuePattern, UIA_ValuePatternId, |it| {
                it.SetValue(&BSTR::from("5")).and(it.SetValue(&BSTR::from("2026-03-04")))
            });
            ask!(IUIAutomationRangeValuePattern, UIA_RangeValuePatternId, |it| it.SetValue(6.0));
            ask!(IUIAutomationSelectionItemPattern, UIA_SelectionItemPatternId, |it| it.Select());
            ask!(IUIAutomationScrollItemPattern, UIA_ScrollItemPatternId, |it| {
                it.ScrollIntoView()
            });
            ask!(IUIAutomationLegacyIAccessiblePattern, UIA_LegacyIAccessiblePatternId, |it| {
                let take_selection = 2;
                drop(it.Select(take_selection));
                it.SetValue(&HSTRING::from("4"))
            });
            if keyboard {
                drop(asked.SetFocus());
            }
        }
        if opened {
            drop(open.expect("it opened").Collapse());
        }
    }
}

/// What the control of `key` shows, in words.
fn shows(harness: &NativeHarness, key: &str) -> String {
    use super::rendering::{native_controls, tabs};
    let hwnd = harness.expect_control(WindowId::PRIMARY, key);
    match key {
        "tabs" => format!("{:?}", tabs::selection(hwnd)),
        "check" | "toggle" | "radio" => format!("{}", native_controls::is_checked(hwnd)),
        "slider" => format!("{}", native_controls::slider_value(hwnd)),
        "select" => format!("{:?}", native_controls::selection(hwnd, false)),
        "list" => format!("{:?}", native_controls::selection(hwnd, true)),
        "date" => format!("{:?}", native_controls::date(hwnd)),
        _ => super::util::window_text(hwnd),
    }
}

fn told_windows(harness: &NativeHarness, key: &str) -> Vec<usize> {
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let object = runtime.renderer.registry.get(NodeId::from_key(key)).expect("a window");
        let field = object.field_hwnd().map(|field| field as usize);
        std::iter::once(object.told_hwnd() as usize).chain(field).collect()
    })
}

/// U51k third review 1: a client that chose behind an open dialog was told
/// that it did not, and the component that it did.
///
/// Catches: a system proxy (a list box's, a tab bar's, a radio button's)
/// that acts behind the dialog. The keyboard a client puts there is caught
/// only on the desktop a person sees ([`persons_desktop`]); on any other,
/// `native_a_dialog_gets_the_keyboard_back_from_the_window_behind_it` is
/// what holds the dialog to it.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_no_client_reaches_a_component_behind_a_dialog() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN, WM_KEYUP};
    let keyboard = persons_desktop();
    if !keyboard {
        let line = "\nskipped native_uia_no_client_reaches_a_component_behind_a_dialog: a client that \
                    moves the keyboard, as this is not the desktop a person sees\n";
        std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
    }
    let log = Log::default();
    let mut application = Application::new(
        Kinds::new(Props { log: log.clone() }),
        Window::new("kinds", Size::new(480, 1000)),
    );
    let modal = application.open_window(
        Dialog,
        Window::new("modal", Size::new(200, 100)),
        Some(WindowId::PRIMARY),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let owner = harness.hwnd(WindowId::PRIMARY);
    log.borrow_mut().clear();
    let mut wrong = Vec::new();
    for key in KEYS {
        let before = shows(&harness, key);
        let windows = told_windows(&harness, key);
        with_client(&mut harness, move |automation| {
            for hwnd in &windows {
                ask_everything(automation, *hwnd, keyboard);
            }
        });
        // What a person types then, and wherever the client left the keyboard.
        let focus = super::util::focused_window();
        for (message, key) in [(WM_KEYDOWN, b'A'), (WM_CHAR, b'a'), (WM_KEYUP, b'A')] {
            harness.post(focus, message, usize::from(key), 0);
        }
        harness.pump();
        let heard = log.take();
        if !heard.is_empty() {
            wrong.push(format!("{key}: the component heard {heard:?}"));
        }
        let after = shows(&harness, key);
        if after != before {
            wrong.push(format!("{key}: shows {after}, not {before}"));
        }
        if super::context::root_window(super::util::focused_window()) == owner {
            wrong.push(format!("{key}: the keyboard is behind the dialog"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // The same reaches it when nothing is in front.
    harness.request_close(modal);
    harness.pump();
    log.borrow_mut().clear();
    for key in KEYS {
        let before = shows(&harness, key);
        let windows = told_windows(&harness, key);
        with_client(&mut harness, move |automation| {
            for hwnd in &windows {
                ask_everything(automation, *hwnd, keyboard);
            }
        });
        harness.pump();
        let id = NodeId::from_key(key);
        let heard = log.take();
        let told = heard.iter().any(|event| {
            event.target() == Some(id)
                && !matches!(event, Event::FocusGained { .. } | Event::FocusLost { .. })
        });
        // A link was only read, and one that is read only takes no change.
        let changes = !["label", "fixed", "progress", "link"].contains(&key);
        assert_eq!(told, changes, "{key}: {heard:?}");
        if !changes {
            assert_eq!(shows(&harness, key), before, "{key}");
        }
    }
}

/// U51k third review 1, for the clients that ask no pattern: the older
/// interface writes and clicks with plain messages, from its own thread.
#[test]
fn native_what_another_thread_does_behind_a_dialog_is_undone_and_untold() {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Controls::{NM_CLICK, NMHDR, TCM_SETCURSEL};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BM_CLICK, GetParent, LB_SETCURSEL, SendMessageW, WM_NOTIFY, WM_SETTEXT,
    };
    let log = Log::default();
    let mut application = Application::new(
        Kinds::new(Props { log: log.clone() }),
        Window::new("kinds", Size::new(480, 1000)),
    );
    let modal = application.open_window(
        Dialog,
        Window::new("modal", Size::new(200, 100)),
        Some(WindowId::PRIMARY),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let asked = [
        ("button", BM_CLICK, 0),
        ("check", BM_CLICK, 0),
        ("radio", BM_CLICK, 0),
        ("list", LB_SETCURSEL, 1),
        ("tabs", TCM_SETCURSEL, 1),
        // What it tells its parent once it is followed, which only a real
        // click or key does.
        ("link", WM_NOTIFY, 0),
        ("input", WM_SETTEXT, 0),
        ("spin", WM_SETTEXT, 0),
    ];
    for behind in [true, false] {
        for (key, message, wparam) in asked {
            log.borrow_mut().clear();
            let before = shows(&harness, key);
            let hwnd = harness.expect_control(WindowId::PRIMARY, key) as usize;
            let (sender, done) = std::sync::mpsc::channel();
            let other = std::thread::spawn(move || {
                let text = super::util::wide("7");
                let hwnd = hwnd as HWND;
                let followed = NMHDR { hwndFrom: hwnd, idFrom: 0, code: NM_CLICK };
                // SAFETY: a live control, whose thread is pumped until this
                // returns, and a text and a header that live as long.
                unsafe {
                    match message {
                        WM_SETTEXT => SendMessageW(hwnd, message, 0, text.as_ptr() as isize),
                        WM_NOTIFY => SendMessageW(
                            GetParent(hwnd),
                            message,
                            0,
                            (&raw const followed) as isize,
                        ),
                        _ => SendMessageW(hwnd, message, wparam, 0),
                    }
                };
                sender.send(()).expect("somebody waits");
            });
            pump_until(&mut harness, &done, Duration::from_secs(10));
            other.join().expect("the other thread");
            harness.pump();
            let id = NodeId::from_key(key);
            let heard = log.borrow().iter().any(|event| event.target() == Some(id));
            assert_eq!(heard, !behind, "{key}, behind {behind}: {:?}", log.borrow());
            if behind {
                assert_eq!(shows(&harness, key), before, "{key}");
            }
        }
        harness.request_close(modal);
        harness.pump();
    }
}

/// U51k third review 1, for the keyboard: a window behind a dialog still gets
/// it when a program activates the window.
///
/// Not left to the client above, which brings it there only on the desktop a
/// person sees.
#[test]
fn native_a_dialog_gets_the_keyboard_back_from_the_window_behind_it() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN, WM_KEYUP};
    let log = Log::default();
    let mut application = Application::new(
        Kinds::new(Props { log: log.clone() }),
        Window::new("kinds", Size::new(480, 1000)),
    );
    let modal = application.open_window(
        Dialog,
        Window::new("modal", Size::new(200, 100)),
        Some(WindowId::PRIMARY),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (owner, dialog) = (harness.hwnd(WindowId::PRIMARY), harness.hwnd(modal));
    let has_keyboard = || super::context::root_window(super::util::focused_window());
    log.borrow_mut().clear();
    for (message, key) in [(WM_KEYDOWN, b'A'), (WM_CHAR, b'a'), (WM_KEYUP, b'A')] {
        // SAFETY: a live window of this thread.
        unsafe { SetActiveWindow(owner) };
        assert_eq!(has_keyboard(), owner, "the keyboard is not behind the dialog");
        harness.post(owner, message, usize::from(key), 0);
        assert_eq!(has_keyboard(), dialog, "after message {message:#x}");
    }
    assert!(log.borrow().is_empty(), "{:?}", log.borrow());
}

/// A date being typed is told as the keyboard leaves, which is when a dialog
/// has already disabled the window: it is the person's, and is not lost to
/// the refusal of what a client does there.
#[test]
fn native_what_a_person_was_writing_when_a_dialog_opened_is_told() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_CHAR, WM_KILLFOCUS};
    let log = Log::default();
    let mut application = Application::new(
        Fields { props: Props { log: log.clone() } },
        Window::new("fields", Size::new(320, 320)),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let date = harness.expect_control(WindowId::PRIMARY, "date");
    super::util::focus_window(date);
    let owner = harness.hwnd(WindowId::PRIMARY);
    // SAFETY: (whole block) live windows of this thread, and plain values.
    unsafe {
        // Half of a day or a month, whichever this person's dates begin with.
        SendMessageW(date, WM_CHAR, usize::from(b'1'), 0);
        harness.pump();
        log.borrow_mut().clear();
        // As opening a dialog does.
        EnableWindow(owner, 0);
        super::util::focus_window(std::ptr::null_mut());
        SendMessageW(date, WM_KILLFOCUS, 0, 0);
        harness.pump();
        EnableWindow(owner, 1);
    }
    let told = |event: &Event| matches!(event, Event::DateChanged { .. });
    assert_eq!(log.borrow().iter().filter(|event| told(event)).count(), 1, "{:?}", log.borrow());
}

/// Catches: `oleacc`'s own proxy for a date picker, which UI Automation asks
/// where this crate's provider stands alone, and which ends the process.
#[test]
fn native_uia_every_native_kind_can_be_inspected() {
    let mut application = Application::new(
        Kinds::new(Props { log: Log::default() }),
        Window::new("kinds", Size::new(480, 1000)),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let windows: Vec<usize> = KEYS.iter().flat_map(|key| told_windows(&harness, key)).collect();
    let (asked, read) = (
        windows.len(),
        with_client(&mut harness, move |automation| {
            let read = |hwnd: &usize| {
                let element = element(automation, *hwnd);
                // SAFETY: (whole block) reads of a live element.
                unsafe {
                    let older = element
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        );
                    older.is_ok_and(|older| {
                        older.CurrentName().is_ok()
                            && older.CurrentRole().is_ok()
                            && older.CurrentValue().is_ok()
                            && older.CurrentState().is_ok()
                    })
                }
            };
            windows.iter().filter(|hwnd| read(hwnd)).count()
        }),
    );
    assert_eq!(read, asked);
}

/// U51k third review 7: Windows' radio button says it was clicked when it
/// gets the keyboard. Tab chose it, and a client's one choice was two.
#[test]
fn native_a_radio_button_is_not_chosen_by_the_keyboard_that_reaches_it() {
    let log = Log::default();
    let mut application = Application::new(
        Kinds::new(Props { log: log.clone() }),
        Window::new("kinds", Size::new(480, 1000)),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let radio = harness.expect_control(WindowId::PRIMARY, "radio");
    // Another window may take the keyboard, as a person at this desktop does.
    let started = Instant::now();
    while super::util::focused_window() != radio {
        assert!(started.elapsed() < Duration::from_secs(10), "it never has the keyboard");
        super::util::focus_window(radio);
        harness.pump();
    }
    let toggled = || {
        let told = |event: &&Event| matches!(event, Event::Toggled { .. });
        log.borrow().iter().filter(told).count()
    };
    assert_eq!(toggled(), 0, "{:?}", log.borrow());
    let space = windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;
    for message in [
        windows_sys::Win32::UI::WindowsAndMessaging::WM_KEYDOWN,
        windows_sys::Win32::UI::WindowsAndMessaging::WM_KEYUP,
    ] {
        harness.post(radio, message, usize::from(space), 0);
        harness.pump();
    }
    assert_eq!(toggled(), 1, "{:?}", log.borrow());
}

/// A spinner's field is still the system's `Edit`: a screen reader reads
/// what is typed in it by character, and sets it, and its arrows are the
/// `Spinner`, whose range it reads (U51k review).
///
/// Catches: answering for the field itself, which switches off its Value
/// and Text; and a disabled control that a client is told it can use.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_a_spinners_field_is_read_by_character() {
    let log = Log::default();
    let mut application = Application::new(
        Fields { props: Props { log: log.clone() } },
        Window::new("fields", Size::new(320, 320)),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let field = harness.expect_control(WindowId::PRIMARY, "count") as usize;
    let off = ["off-slide", "off-count", "off-date"].map(|key| {
        harness.with_runtime(WindowId::PRIMARY, |runtime| {
            let object = runtime.renderer.registry.get(NodeId::from_key(key));
            object.expect("a window").told_hwnd() as usize
        })
    });
    let (kind, name, first, states) = with_client(&mut harness, move |automation| {
        // SAFETY: (whole block) calls on live elements.
        unsafe {
            let field = element(automation, field);
            let text = field
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .and_then(|text| text.DocumentRange())
                .expect("the field's text");
            text.ExpandToEnclosingUnit(TextUnit_Character).expect("by character");
            let first = text.GetText(-1).expect("a character").to_string();
            let value = field
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .expect("the field's value");
            value.SetValue(&BSTR::from("38")).expect("a value a person can type");
            let states = off.map(|hwnd| {
                let off = element(automation, hwnd);
                let focusable = off.CurrentIsKeyboardFocusable().expect("a property").as_bool();
                (off.CurrentIsEnabled().expect("a property").as_bool(), focusable)
            });
            let kind = field.CurrentControlType().expect("a control type");
            (kind, field.CurrentName().expect("a name").to_string(), first, states)
        }
    });
    assert_eq!((kind, name.as_str(), first.as_str()), (UIA_EditControlTypeId, "Copies", "2"));
    assert_eq!(states, [(false, false); 3], "enabled and focusable, disabled");
    let target = NodeId::from_key("count");
    let log = log.borrow();
    assert!(log.contains(&Event::ValueChanged { target, value: 38 }), "{log:?}");
}

/// A named spinner, a date, and the three controls newly answered for,
/// disabled.
struct Fields {
    props: Props,
}

impl Component for Fields {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self { props }
    }

    fn props(&self) -> &Props {
        &self.props
    }

    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let count = Control::Spinner { value: 27, min: 0, max: 99 };
        let named = count.accessibility().name("Copies");
        let date = CalendarDate::new(2026, 5, 7).expect("a date");
        Node::column(
            "root",
            [
                Node::control("count", count.clone()).with_accessibility(named),
                Node::control("date", Control::DatePicker { date }),
                Node::control("off-slide", Control::Slider { value: 3, min: 0, max: 10 })
                    .disabled(true),
                Node::control("off-count", count).disabled(true),
                Node::control("off-date", Control::DatePicker { date }).disabled(true),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        self.props.log.borrow_mut().push(event);
    }
}

/// A component whose buttons a modal dialog, `disabled`, hiding, and their
/// own click put out of a person's reach.
struct Gate {
    props: Props,
    gone: bool,
}

impl Component for Gate {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self { props, gone: false }
    }

    fn props(&self) -> &Props {
        &self.props
    }

    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let mut children = vec![
            Node::button("go", "Go"),
            Node::button("off", "Off").disabled(true),
            Node::text_input("field", "text"),
            Node::text_input("frozen", "still").disabled(true),
        ];
        if !self.gone {
            children.push(Node::button("bye", "Bye"));
        }
        Node::column("root", children)
    }

    fn update(&mut self, event: Event) {
        if matches!(&event, Event::Click { target } if *target == NodeId::from_key("bye")) {
            self.gone = true;
        }
        self.props.log.borrow_mut().push(event);
    }
}

/// The modal dialog's own component.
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
        Node::label("dialog", "A dialog")
    }

    fn update(&mut self, _event: Event) {}
}

fn code<T>(result: &windows::core::Result<T>) -> Option<HRESULT> {
    result.as_ref().err().map(windows::core::Error::code)
}

/// Invoke and Value on a node a person cannot reach are refused, through
/// the one check every pattern operation shares (`Target::actionable`).
///
/// Catches: assistive technology pressing a button behind an open modal
/// dialog (the owner window is disabled, the node is not), acting on a
/// disabled or hidden control, and a pattern that keeps answering for a
/// button its own click removed.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_actions_are_refused_out_of_reach() {
    let log = Log::default();
    let mut application = Application::new(
        Gate::new(Props { log: log.clone() }),
        Window::new("gate", Size::new(320, 320)),
    );
    let modal = application.open_window(
        Dialog,
        Window::new("modal", Size::new(200, 100)),
        Some(WindowId::PRIMARY),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd =
        |harness: &NativeHarness, key| harness.expect_control(WindowId::PRIMARY, key) as usize;
    let (go, field) = (hwnd(&harness, "go"), hwnd(&harness, "field"));

    let behind_modal = with_client(&mut harness, move |automation| {
        // SAFETY: (whole block) pattern calls on live elements.
        unsafe {
            let invoke = element(automation, go)
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .expect("an Invoke pattern");
            let value = element(automation, field)
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .expect("a Value pattern");
            (code(&invoke.Invoke()), code(&value.SetValue(&BSTR::from("new"))))
        }
    });
    // UI Automation refuses Value itself on what says it is not enabled.
    assert_eq!(
        behind_modal,
        (Some(UIA_E_ELEMENTNOTENABLED), Some(UIA_E_INVALIDOPERATION)),
        "behind an open modal dialog, Invoke and Value are refused"
    );
    let typed = |value: &str| {
        log.borrow()
            .iter()
            .any(|event| matches!(event, Event::TextChanged { value: new, .. } if new == value))
    };
    let clicked = log.borrow().iter().any(|event| matches!(event, Event::Click { .. }));
    // Startup events (the field's first text, focus moving) are not actions.
    assert!(!clicked && !typed("new"), "nothing reached the owner: {:?}", log.borrow());

    harness.request_close(modal);
    harness.pump();
    let (off, frozen, bye) =
        (hwnd(&harness, "off"), hwnd(&harness, "frozen"), hwnd(&harness, "bye"));
    let reachable = with_client(&mut harness, move |automation| {
        // SAFETY: (whole block) pattern calls on live elements.
        unsafe {
            let pattern_of = |hwnd| {
                element(automation, hwnd)
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .expect("an Invoke pattern")
            };
            let go = code(&pattern_of(go).Invoke());
            let off = code(&pattern_of(off).Invoke());
            let frozen = code(
                &element(automation, frozen)
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .expect("a Value pattern")
                    .SetValue(&BSTR::from("new")),
            );
            let bye = pattern_of(bye);
            let first = code(&bye.Invoke());
            let again = code(&bye.Invoke());
            (go, off, frozen, first, again)
        }
    });
    assert_eq!(reachable.0, None, "once the dialog closes, Invoke works");
    assert_eq!(reachable.1, Some(UIA_E_ELEMENTNOTENABLED), "a disabled button is refused");
    // UI Automation refuses Value on a disabled window before asking the
    // provider (UIA_E_INVALIDOPERATION; the provider's SetValue never runs),
    // so only the refusal is pinned here; the event log below shows the field
    // took nothing.
    assert!(reachable.2.is_some(), "a disabled field is refused");
    assert_eq!(reachable.3, None, "a button can be invoked once");
    assert_eq!(
        reachable.4,
        Some(UIA_E_ELEMENTNOTAVAILABLE),
        "a button its own click removed is no longer available"
    );
    let clicks = |key| {
        log.borrow()
            .iter()
            .filter(|event| matches!(event, Event::Click { target } if *target == NodeId::from_key(key)))
            .count()
    };
    assert_eq!((clicks("go"), clicks("off"), clicks("bye")), (1, 0, 1));
    // Removing the invoked button disconnects its provider without a caught
    // panic or a quit.
    assert_eq!(harness.error_for(WindowId::PRIMARY), None, "no error was recorded");
    assert!(!harness.quit_requested(), "the application did not quit");
    assert!(
        !log.borrow().iter().any(|event| matches!(
            event,
            Event::TextChanged { target, value }
                if *target == NodeId::from_key("frozen") && value == "new"
        )),
        "the disabled field took nothing"
    );

    // A hidden button is refused.
    let go = hwnd(&harness, "go");
    // SAFETY: `go` is a live control of this harness's window.
    let _was_visible = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
            go as windows_sys::Win32::Foundation::HWND,
            windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
        )
    };
    harness.pump();
    let hidden = with_client(&mut harness, move |automation| {
        // SAFETY: a pattern call on a live element.
        unsafe {
            code(
                &element(automation, go)
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .expect("an Invoke pattern")
                    .Invoke(),
            )
        }
    });
    assert_eq!(hidden, Some(UIA_E_INVALIDOPERATION), "a hidden button is refused");
    assert_eq!(clicks("go"), 1, "the hidden button was not clicked");
}

/// A field and spinners, one of them past what its arrows can count.
struct Counts {
    props: Props,
}

impl Component for Counts {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self { props }
    }

    fn props(&self) -> &Props {
        &self.props
    }

    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let count = |value| Control::Spinner { value, min: 0, max: 10_000_000_000 };
        Node::column(
            "root",
            [
                Node::text_input("text", "text"),
                Node::control("few", count(3)),
                Node::control("many", count(5_000_000_000)),
                Node::control("off", count(3)).disabled(true),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        self.props.log.borrow_mut().push(event);
    }
}

/// U51k second review: whether an element is enabled and whether it acts
/// were two answers.
///
/// Catches: a spinner past 32 bits that reads enabled and refuses every
/// value, as its arrows are disabled there; and a control behind a modal
/// dialog that says it can be used.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_what_says_it_is_enabled_takes_a_value_and_nothing_else_does() {
    let log = Log::default();
    let mut application = Application::new(
        Counts::new(Props { log: log.clone() }),
        Window::new("counts", Size::new(320, 320)),
    );
    let modal = application.open_window(
        Dialog,
        Window::new("modal", Size::new(200, 100)),
        Some(WindowId::PRIMARY),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let windows: Vec<(String, usize)> = ["text", "few", "many", "off"]
        .into_iter()
        .flat_map(|key| {
            harness.with_runtime(WindowId::PRIMARY, |runtime| {
                let id = NodeId::from_key(key);
                let object = runtime.renderer.registry.get(id).expect("a window");
                if let Some(field) = object.field_hwnd() {
                    // As a render leaves the arrows; the layout after it
                    // makes them follow their field anew, which enables them.
                    let node = runtime.renderer.snapshot.get(id).expect("the node");
                    let control = node.control.as_ref();
                    super::rendering::native_controls::follow(field, object.told_hwnd(), control);
                }
                let field = object.field_hwnd().map(|field| (format!("{key} field"), field));
                [Some((key.to_owned(), object.told_hwnd())), field]
                    .into_iter()
                    .flatten()
                    .map(|(name, hwnd)| (name, hwnd as usize))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for (stage, usable) in [
        ("behind a dialog", &[][..]),
        ("in reach", &["text", "few", "few field", "many", "many field"][..]),
    ] {
        log.borrow_mut().clear();
        let asked = windows.clone();
        let told = with_client(&mut harness, move |automation| {
            let ask = |(name, hwnd): (String, usize)| {
                let element = element(automation, hwnd);
                // SAFETY: (whole block) reads and pattern calls on a live
                // element.
                unsafe {
                    let enabled = element.CurrentIsEnabled().expect("a property").as_bool();
                    let ranged = element
                        .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(
                            UIA_RangeValuePatternId,
                        )
                        .and_then(|range| range.SetValue(6.0));
                    let acted = ranged.or_else(|_| {
                        element
                            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
                            .SetValue(&BSTR::from("6"))
                    });
                    (name, enabled, acted.is_ok())
                }
            };
            asked.into_iter().map(ask).collect::<Vec<_>>()
        });
        let expected: Vec<_> = windows
            .iter()
            .map(|(name, _)| {
                let usable = usable.contains(&name.as_str());
                (name.clone(), usable, usable)
            })
            .collect();
        assert_eq!(told, expected, "{stage}: (window, enabled, took a value)");
        let heard = log.take();
        let set = heard.iter().filter(|event| {
            matches!(event, Event::ValueChanged { value: 6, .. } | Event::TextChanged { .. })
        });
        assert_eq!(set.count(), usable.len(), "{stage}: {heard:?}");
        harness.request_close(modal);
        harness.pump();
    }
}
