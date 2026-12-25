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

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, CalendarDate, Component, Control, Event,
    LayoutStyle, Node, NodeId, Size, SizeMode, Window, WindowId,
};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState_Expanded, IUIAutomation, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationRangeValuePattern,
    IUIAutomationScrollItemPattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, TreeScope_Children, UIA_ExpandCollapsePatternId,
    UIA_InvokePatternId, UIA_PATTERN_ID, UIA_RangeValuePatternId, UIA_ScrollItemPatternId,
    UIA_SelectionItemPatternId, UIA_SelectionPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BSTR, HRESULT};

use super::harness::NativeHarness;
use super::uia::{
    UIA_E_ELEMENTNOTAVAILABLE, UIA_E_ELEMENTNOTENABLED, UIA_E_INVALIDOPERATION, promised,
    subclass::answers_for,
};
use super::uia_integration::{element, with_client};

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

/// One node of every kind realized as a system control.
struct Kinds {
    props: Props,
}

impl Component for Kinds {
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
        let control = |key: &str, control: Control| Node::control(key, control);
        Node::column(
            "root",
            vec![
                Node::label("label", "Caption"),
                Node::button("button", "Press"),
                Node::text_input("input", "typed"),
                Node::text_input("fixed", "kept").with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput).read_only(true),
                ),
                Node::tab_bar("tabs", ["One", "Two"], 0, fixed(200, 30)),
                control("check", Control::Checkbox { label: "Check".into(), checked: false }),
                control("toggle", Control::Toggle { label: "Toggle".into(), on: false }),
                control("radio", Control::Radio { label: "Radio".into(), selected: false }),
                control("slider", Control::Slider { value: 3, min: 0, max: 10 }),
                control("progress", Control::Progress { percent: Some(40) }),
                control(
                    "select",
                    Control::Select { options: vec!["a".into(), "b".into()], selected: Some(0) },
                ),
                control(
                    "list",
                    Control::ListBox { items: vec!["x".into(), "y".into()], selected: Some(0) },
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
    range: Option<f64>,
    read_only: bool,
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
                        match row.range {
                            Some(expected) if (current - expected).abs() > 0.5 => {
                                Err(format!("reads {current}, the node says {expected}"))
                            }
                            _ => Ok(()),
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
        if let Some(expected) = &row.text {
            if &current != expected {
                return Err(format!("reads {current:?}, the node says {expected:?}"));
            }
        }
        let read_only = pattern.CurrentIsReadOnly().map_err(|error| error.to_string())?.as_bool();
        if read_only != row.read_only {
            return Err(format!("IsReadOnly is {read_only}, the node says {}", row.read_only));
        }
        let set = pattern.SetValue(&BSTR::from("changed"));
        match (row.read_only, set) {
            (true, Ok(())) => Err("a read-only value took a new one".to_owned()),
            (true, Err(_)) => Ok(false),
            (false, Ok(())) => Ok(true),
            (false, Err(error)) => Err(format!("SetValue failed: {error}")),
        }
    }
}

/// Selects the second tab through the tab bar's items, as a screen reader
/// does; the bar must offer Selection and its items `SelectionItem`.
fn select_tab(automation: &IUIAutomation, hwnd: usize) -> Result<(), String> {
    let bar = element(automation, hwnd);
    // SAFETY: (whole block) navigation and pattern calls on live elements.
    unsafe {
        bar.GetCurrentPattern(UIA_SelectionPatternId)
            .map_err(|error| format!("tabs: Selection: {error}"))?;
        let all = automation.CreateTrueCondition().map_err(|error| error.to_string())?;
        let items = bar.FindAll(TreeScope_Children, &all).map_err(|error| error.to_string())?;
        let count = items.Length().map_err(|error| error.to_string())?;
        if count != 2 {
            return Err(format!("tabs: {count} items, not 2"));
        }
        items
            .GetElement(1)
            .and_then(|second| {
                second.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )
            })
            .and_then(|item| item.Select())
            .map_err(|error| format!("tabs: the second item's SelectionItem: {error}"))
    }
}

/// Every native kind offers a real client each pattern it promises, and
/// each one reads what the node says and reaches the component.
///
/// Catches: a pattern withheld on the assumption that the control's own
/// proxy provides it, when answering `WM_GETOBJECT` has switched that proxy
/// off (the Invoke defect of fix round 1, then Value on a text field); a
/// read-only field that takes a value; and a system control whose proxy
/// does not honour what the portable model declares.
#[test]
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
            let hwnd = harness.expect_control(WindowId::PRIMARY, key) as usize;
            harness.with_runtime(WindowId::PRIMARY, |runtime| {
                let node = runtime.renderer.snapshot.get(NodeId::from_key(key)).expect("the node");
                let info = &node.accessibility;
                let text = match info.value() {
                    Some(rustnative_core::AccessibleValue::Text(text)) => Some(text.clone()),
                    _ if answers_for(node.kind) => node.text.clone(),
                    _ => None,
                };
                let range = match info.value() {
                    Some(rustnative_core::AccessibleValue::Range { current, .. }) => {
                        Some(f64::from(current.get()))
                    }
                    _ => None,
                };
                Row {
                    key,
                    hwnd,
                    patterns: promised(node.kind, info, answers_for(node.kind)),
                    text,
                    range,
                    read_only: info.is_read_only(),
                }
            })
        })
        .collect();
    let tabs = harness.expect_control(WindowId::PRIMARY, "tabs") as usize;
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
        match select_tab(automation, tabs) {
            Ok(()) => acted.push(("tabs", "SelectionItem")),
            Err(problem) => problems.push(problem),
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
    let known: Vec<&(&str, &str, &str)> = KNOWN
        .iter()
        .filter(|(key, pattern, _)| {
            let prefix = format!("{key}: {pattern}: ");
            problems.iter().any(|problem| problem.starts_with(&prefix))
        })
        .collect();
    assert_eq!(
        known.len(),
        KNOWN.len(),
        "a KNOWN system-proxy defect no longer shows: remove it from KNOWN (and OWED.md)"
    );
    problems.retain(|problem| {
        !KNOWN.iter().any(|(key, pattern, _)| problem.starts_with(&format!("{key}: {pattern}: ")))
    });
    assert!(
        problems.is_empty(),
        "patterns missing or inert:\n{}\npromised:\n{}",
        problems.join("\n"),
        promises.join("\n")
    );
}

/// Controls this crate does not answer for, whose system proxy does not
/// honour what the portable model declares: key, pattern, and what the
/// proxy does instead. Found by the table test (U38 re-review 1); owed in
/// OWED.md. The test fails if one starts working, so the list only shrinks.
const KNOWN: &[(&str, &str, &str)] = &[
    ("radio", "Toggle", "BUTTON's radio proxy offers SelectionItem, not Toggle"),
    ("slider", "RangeValue", "the trackbar proxy reads the control's scaled position (30 for 3)"),
    ("list", "Value", "LISTBOX's proxy offers Selection, not the chosen item as a Value"),
    ("date", "Value", "the date picker's proxy reads the locale's date, not the model's ISO date"),
    ("spin", "RangeValue", "the spinner is an EDIT, whose proxy offers Value, not RangeValue"),
];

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
    assert_eq!(
        behind_modal,
        (Some(UIA_E_ELEMENTNOTENABLED), Some(UIA_E_ELEMENTNOTENABLED)),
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
