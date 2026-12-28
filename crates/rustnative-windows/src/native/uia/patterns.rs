//! UI Automation control patterns, answered from the portable model.
//!
//! One object, [`Patterns`], implements every pattern this backend
//! supports; a provider hands it out (cast to the one interface asked for)
//! only when the target's semantics actually support that pattern — see
//! [`supports`]. Every *operation* a pattern offers turns into an
//! [`AccessibleAction`] delivered to the owning component, which decides
//! what it means; every *getter* reads the node's current semantics. The
//! component is the source of truth: after a toggle, `ToggleState` reports
//! whatever the component rendered next, not what the pattern assumed.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, AccessibleValue,
    CalendarDate, CheckedState, Control, Event, NodeKind, Scalar,
};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, IExpandCollapseProvider, IInvokeProvider, IRangeValueProvider,
    IRawElementProviderSimple, IScrollItemProvider, ISelectionItemProvider, IToggleProvider,
    IValueProvider, ToggleState, UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_PATTERN_ID,
    UIA_RangeValuePatternId, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BOOL, BSTR, IUnknown, Interface, PCWSTR, Result};

use super::super::rendering::native_controls;
use super::properties::{expand_collapse_state, toggle_state};
use super::target::{Edit, Resolved, Target, invalid_operation};

/// Every pattern this provider can answer, for [`promised`].
#[cfg(test)]
const PATTERNS: [UIA_PATTERN_ID; 7] = [
    UIA_InvokePatternId,
    UIA_ValuePatternId,
    UIA_RangeValuePatternId,
    UIA_TogglePatternId,
    UIA_ExpandCollapsePatternId,
    UIA_SelectionItemPatternId,
    UIA_ScrollItemPatternId,
];

/// Whether `resolved` supports `pattern`.
///
/// The proxy of a system control this crate answers for is never consulted again, so nothing here
/// may rely on it: a button's Invoke comes from this provider, performed as
/// the control's own click would be (U38 fix round 1), and so do a slider's
/// and a spinner's range and a date picker's date. An `EDIT` alone keeps its
/// proxy, for its Text; its Value is still this provider's, as the proxy's
/// writes into a field behind an open modal dialog and tells a masked one's
/// text to whoever asks in this process.
pub(crate) fn supports(resolved: &Resolved, pattern: UIA_PATTERN_ID) -> bool {
    let Resolved { kind, info, answered, control, edit, .. } = resolved;
    // The rest of a spinner is its arrows'.
    if *edit == Some(Edit::Number) {
        return pattern == UIA_ValuePatternId;
    }
    supports_for(*kind, info, *answered, control.as_ref(), pattern)
}

/// [`supports`], from a node's kind and accessibility metadata, and the
/// control its window shows if this crate answers for it.
fn supports_for(
    kind: NodeKind,
    info: &AccessibilityInfo,
    answered: bool,
    control: Option<&Control>,
    pattern: UIA_PATTERN_ID,
) -> bool {
    let value = value_of(info, control);
    match pattern {
        UIA_InvokePatternId => {
            info.supports(AccessibleActionKind::Invoke) || (answered && kind == NodeKind::Button)
        }
        UIA_ValuePatternId => {
            matches!(value, Some(Stated::Text(_)))
                || (value.is_none() && info.supports(AccessibleActionKind::SetValue))
                || (answered && kind == NodeKind::TextInput)
        }
        UIA_RangeValuePatternId => matches!(value, Some(Stated::Range(_))),
        UIA_TogglePatternId => {
            info.checked_state().is_some() && info.role() != AccessibilityRole::RadioButton
        }
        UIA_ExpandCollapsePatternId => info.expanded_state().is_some(),
        UIA_SelectionItemPatternId => selected(info).is_some(),
        UIA_ScrollItemPatternId => info.supports(AccessibleActionKind::ScrollIntoView),
        _ => false,
    }
}

/// The value a client reads of a target.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Stated {
    Text(String),
    Range(Range),
}

/// A value among others, as exactly as UI Automation has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Range {
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) current: f64,
    pub(super) step: f64,
}

/// The value `info` states, or else the one of the `control` this crate
/// answers for: an application that replaced a slider's accessibility to
/// name it has not said that it has no range.
pub(super) fn value_of(info: &AccessibilityInfo, control: Option<&Control>) -> Option<Stated> {
    if let Some([min, max, current]) = counted(info, control) {
        // The portable model's range is in `f32`, which rounds a count past
        // 16,777,216.
        #[expect(clippy::cast_precision_loss, reason = "UI Automation has no wider number")]
        let [min, max, current] = [min, max, current].map(|value| value as f64);
        return Some(Stated::Range(Range { min, max, current, step: 1.0 }));
    }
    let own = control.map(Control::accessibility);
    match info.value().or_else(|| own.as_ref()?.value())? {
        AccessibleValue::Text(text) => Some(Stated::Text(text.clone())),
        AccessibleValue::Range { min, max, current, step } => {
            let [min, max, current, step] =
                [min, max, current, step].map(|value| f64::from(value.get()));
            Some(Stated::Range(Range { min, max, current, step }))
        }
    }
}

/// The least, greatest and current count of a slider or spinner this crate
/// answers for, unless the application gave it a range of its own.
fn counted(info: &AccessibilityInfo, control: Option<&Control>) -> Option<[i64; 3]> {
    let control = control?;
    let (Control::Slider { value, min, max } | Control::Spinner { value, min, max }) = control
    else {
        return None;
    };
    let own = info.value().is_none() || info.value() == control.accessibility().value();
    own.then_some([*min, *max, *value])
}

/// Whether the item `info` describes is selected, if it is one. A radio
/// button is, and never a toggle: it does not cycle, so Microsoft's
/// `RadioButton` control type requires `SelectionItem` and forbids Toggle.
pub(super) fn selected(info: &AccessibilityInfo) -> Option<bool> {
    info.selected_state().or_else(|| {
        let checked = info.checked_state()?;
        (info.role() == AccessibilityRole::RadioButton).then_some(checked == CheckedState::Checked)
    })
}

/// The patterns `node` promises a UI Automation client: from this crate's
/// provider if it answers for the node's window, otherwise from the portable
/// model the system control's own proxy must honour.
#[cfg(test)]
pub(crate) fn promised(node: &rustnative_core::TreeNode) -> Vec<UIA_PATTERN_ID> {
    use windows::Win32::UI::Accessibility::UIA_SelectionPatternId;

    let info = &node.accessibility;
    let control = node.control.as_ref();
    let answered = super::subclass::answers_for(node.kind, control);
    let control = control.filter(|_| answered);
    let mut patterns: Vec<_> = PATTERNS
        .into_iter()
        .filter(|pattern| supports_for(node.kind, info, answered, control, *pattern))
        .collect();
    if node.kind == NodeKind::Control && info.role() == AccessibilityRole::List {
        // The chosen item is a list's selection, not its value (Microsoft's
        // `List` control type), and the proxy has the items.
        for pattern in &mut patterns {
            if *pattern == UIA_ValuePatternId {
                *pattern = UIA_SelectionPatternId;
            }
        }
    }
    patterns
}

/// The pattern object for `target`, as the interface `pattern` names.
pub(crate) fn provider(target: Target, pattern: UIA_PATTERN_ID) -> Option<IUnknown> {
    let object = Patterns { target };
    let unknown = match pattern {
        UIA_InvokePatternId => IInvokeProvider::from(object).cast::<IUnknown>(),
        UIA_ValuePatternId => IValueProvider::from(object).cast::<IUnknown>(),
        UIA_RangeValuePatternId => IRangeValueProvider::from(object).cast::<IUnknown>(),
        UIA_TogglePatternId => IToggleProvider::from(object).cast::<IUnknown>(),
        UIA_ExpandCollapsePatternId => IExpandCollapseProvider::from(object).cast::<IUnknown>(),
        UIA_SelectionItemPatternId => ISelectionItemProvider::from(object).cast::<IUnknown>(),
        UIA_ScrollItemPatternId => IScrollItemProvider::from(object).cast::<IUnknown>(),
        _ => return None,
    };
    unknown.ok()
}

/// A button this crate answers for clicks itself, so the invocation
/// arrives as the ordinary click; anything else must have declared Invoke.
fn invoke_target(target: &Target) -> Result<()> {
    let resolved = target.actionable()?;
    if resolved.kind != NodeKind::Button || !resolved.answered {
        return deliver(target, &resolved, AccessibleAction::Invoke);
    }
    // What the button's own `BN_CLICKED` delivers (`message_loop.rs`).
    dispatch(target, Event::Click { target: target.node })
}

/// Sets a text value: a field this crate answers for takes it as an edit
/// (what its `EN_CHANGE` delivers), and a date picker takes the date it
/// writes; anything else must have declared it.
fn set_text(target: &Target, value: String) -> Result<()> {
    let resolved = target.actionable()?;
    if resolved.info.is_read_only() {
        return Err(invalid_operation());
    }
    match resolved.edit {
        Some(Edit::Text) => {
            return dispatch(target, Event::TextChanged { target: target.node, value });
        }
        Some(Edit::Number) => {
            let value = value.trim().parse().map_err(|_| invalid_argument())?;
            return dispatch(target, Event::ValueChanged { target: target.node, value });
        }
        None => {}
    }
    if matches!(resolved.control, Some(Control::DatePicker { .. })) {
        let date = iso_date(&value).filter(|date| native_controls::system_time(*date).is_some());
        let date = date.ok_or_else(invalid_argument)?;
        return dispatch(target, Event::DateChanged { target: target.node, date });
    }
    deliver(target, &resolved, AccessibleAction::SetValue(value))
}

/// Sets a value in a range: a slider and a spinner this crate answers for
/// take the nearest one they can show, as when a person moves them;
/// anything else must have declared it.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a control counts in whole numbers, and range values are `f32` throughout the portable model"
)]
fn set_range(target: &Target, value: f64) -> Result<()> {
    let resolved = target.actionable()?;
    let Range { min, max, .. } = range(&resolved)?;
    if resolved.info.is_read_only() {
        return Err(invalid_operation());
    }
    if !(min..=max).contains(&value) {
        return Err(invalid_argument());
    }
    if let Some([min, max, _]) = counted(&resolved.info, resolved.control.as_ref()) {
        // Past 2^53 the bounds above are rounded too.
        let value = (value.round() as i64).clamp(min, max);
        return dispatch(target, Event::ValueChanged { target: target.node, value });
    }
    // A range value's precision is `f32` throughout the portable model; UI
    // Automation's `f64` narrows to it here.
    let narrowed = value as f32;
    deliver(target, &resolved, AccessibleAction::SetRangeValue(Scalar::new(narrowed)))
}

/// Selects the target. A radio button may have declared only Toggle, the
/// other name of the same act: one that is selected stays so.
fn select(target: &Target) -> Result<()> {
    let resolved = target.actionable()?;
    let radio = resolved.info.role() == AccessibilityRole::RadioButton;
    if !radio || resolved.info.supports(AccessibleActionKind::Select) {
        return deliver(target, &resolved, AccessibleAction::Select);
    }
    if selected(&resolved.info) == Some(true) {
        return Ok(());
    }
    deliver(target, &resolved, AccessibleAction::Toggle)
}

/// The day `text` writes exactly as `CalendarDate` does (`2026-01-02`).
fn iso_date(text: &str) -> Option<CalendarDate> {
    let mut parts = text.splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    // `parse` takes `+2026` and `1` too.
    CalendarDate::new(year, month, day).filter(|date| date.to_string() == text)
}

/// An `Err` meaning "not a value this element takes".
fn invalid_argument() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG)
}

/// Delivers `event` as the control's own notification would.
fn dispatch(target: &Target, event: Event) -> Result<()> {
    target.with_runtime(|runtime| {
        if runtime.dispatch_or_quit(event) {
            Ok(())
        } else {
            Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
        }
    })
}

/// Requires `action` to have been declared, then delivers it, if a person
/// could act on the target now ([`Target::actionable`]).
fn perform(target: &Target, action: AccessibleAction) -> Result<()> {
    let resolved = target.actionable()?;
    deliver(target, &resolved, action)
}

/// [`perform`], for a target already found actionable.
fn deliver(target: &Target, resolved: &Resolved, action: AccessibleAction) -> Result<()> {
    if !resolved.info.supports(action.kind()) {
        return Err(invalid_operation());
    }
    target.act(action)
}

fn range(resolved: &Resolved) -> Result<Range> {
    match value_of(&resolved.info, resolved.control.as_ref()) {
        Some(Stated::Range(range)) => Ok(range),
        _ => Err(invalid_operation()),
    }
}

impl Range {
    /// What a "large" change moves by. The model has one step size; this is
    /// ten of them, the proportion native Windows sliders use by default,
    /// and no further than there is to go.
    fn large_change(self) -> f64 {
        (self.step * 10.0).min(self.max - self.min).max(0.0)
    }
}

/// See the module documentation. Kept in its own module so the lint
/// exceptions `windows::core::implement`'s generated code needs stay scoped.
#[allow(
    clippy::ref_as_ptr,
    clippy::inline_always,
    clippy::wildcard_imports,
    reason = "`windows::core::implement` generates this module's COM plumbing; the module is \
              a thin COM face on its parent and speaks its parent's whole vocabulary"
)]
mod com {
    use super::*;
    use windows::Win32::Foundation::E_ACCESSDENIED;
    use windows::Win32::UI::Accessibility::{
        IExpandCollapseProvider_Impl, IInvokeProvider_Impl, IRangeValueProvider_Impl,
        IScrollItemProvider_Impl, ISelectionItemProvider_Impl, IToggleProvider_Impl,
        IValueProvider_Impl,
    };
    use windows::core::implement;

    use crate::native::message_loop::guarded_com;

    // `Agile = false`: `#[implement]` objects are agile by default —
    // they answer `IAgileObject` and aggregate the free-threaded marshaler,
    // so COM hands callers in *other* apartments a direct pointer and they
    // call in on their own threads. This object reaches the window's
    // `Runtime`, which belongs to the UI thread alone, so it must be
    // marshaled into the UI thread's single-threaded apartment instead.
    #[implement(
        IInvokeProvider,
        IValueProvider,
        IRangeValueProvider,
        IToggleProvider,
        IExpandCollapseProvider,
        ISelectionItemProvider,
        IScrollItemProvider,
        Agile = false
    )]
    pub(crate) struct Patterns {
        pub(crate) target: Target,
    }

    impl IInvokeProvider_Impl for Patterns_Impl {
        fn Invoke(&self) -> Result<()> {
            guarded_com("IInvokeProvider::Invoke", self.target.window, || {
                invoke_target(&self.target)
            })
        }
    }

    impl IValueProvider_Impl for Patterns_Impl {
        fn SetValue(&self, value: &PCWSTR) -> Result<()> {
            guarded_com("IValueProvider::SetValue", self.target.window, || {
                // SAFETY: UI Automation passes a valid NUL-terminated string for
                // the duration of this call.
                let value = unsafe { value.to_string() }.map_err(|_| invalid_operation())?;
                set_text(&self.target, native_controls::application_lines(&value))
            })
        }

        fn Value(&self) -> Result<BSTR> {
            guarded_com("IValueProvider::Value", self.target.window, || {
                let resolved = self.target.resolve()?;
                // Refused, as the system's own password field refuses it,
                // rather than answered empty: the field is not empty.
                if resolved.masked {
                    return Err(E_ACCESSDENIED.into());
                }
                Ok(match value_of(&resolved.info, resolved.control.as_ref()) {
                    Some(Stated::Text(text)) => BSTR::from(text.as_str()),
                    // A field this crate answers for reads as its contents.
                    _ if resolved.edit.is_some() => {
                        BSTR::from(resolved.text.as_deref().unwrap_or_default())
                    }
                    _ => BSTR::new(),
                })
            })
        }

        fn IsReadOnly(&self) -> Result<BOOL> {
            guarded_com("IValueProvider::IsReadOnly", self.target.window, || {
                let resolved = self.target.resolve()?;
                let settable = resolved.info.supports(AccessibleActionKind::SetValue)
                    || resolved.edit.is_some()
                    || matches!(resolved.control, Some(Control::DatePicker { .. }));
                let editable = settable && !resolved.info.is_read_only() && resolved.reach.enabled;
                Ok(BOOL::from(!editable))
            })
        }
    }

    impl IRangeValueProvider_Impl for Patterns_Impl {
        fn SetValue(&self, value: f64) -> Result<()> {
            guarded_com("IRangeValueProvider::SetValue", self.target.window, || {
                set_range(&self.target, value)
            })
        }

        fn Value(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::Value", self.target.window, || {
                range(&self.target.resolve()?).map(|range| range.current)
            })
        }

        fn IsReadOnly(&self) -> Result<BOOL> {
            guarded_com("IRangeValueProvider::IsReadOnly", self.target.window, || {
                let resolved = self.target.resolve()?;
                let settable = resolved.info.supports(AccessibleActionKind::SetValue)
                    || counted(&resolved.info, resolved.control.as_ref()).is_some();
                let editable = settable && !resolved.info.is_read_only() && resolved.reach.enabled;
                Ok(BOOL::from(!editable))
            })
        }

        fn Maximum(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::Maximum", self.target.window, || {
                range(&self.target.resolve()?).map(|range| range.max)
            })
        }

        fn Minimum(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::Minimum", self.target.window, || {
                range(&self.target.resolve()?).map(|range| range.min)
            })
        }

        fn LargeChange(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::LargeChange", self.target.window, || {
                range(&self.target.resolve()?).map(Range::large_change)
            })
        }

        fn SmallChange(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::SmallChange", self.target.window, || {
                range(&self.target.resolve()?).map(|range| range.step)
            })
        }
    }

    impl IToggleProvider_Impl for Patterns_Impl {
        fn Toggle(&self) -> Result<()> {
            guarded_com("IToggleProvider::Toggle", self.target.window, || {
                perform(&self.target, AccessibleAction::Toggle)
            })
        }

        fn ToggleState(&self) -> Result<ToggleState> {
            guarded_com("IToggleProvider::ToggleState", self.target.window, || {
                let resolved = self.target.resolve()?;
                resolved.info.checked_state().map(toggle_state).ok_or_else(invalid_operation)
            })
        }
    }

    impl IExpandCollapseProvider_Impl for Patterns_Impl {
        fn Expand(&self) -> Result<()> {
            guarded_com("IExpandCollapseProvider::Expand", self.target.window, || {
                perform(&self.target, AccessibleAction::Expand)
            })
        }

        fn Collapse(&self) -> Result<()> {
            guarded_com("IExpandCollapseProvider::Collapse", self.target.window, || {
                perform(&self.target, AccessibleAction::Collapse)
            })
        }

        fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
            guarded_com("IExpandCollapseProvider::ExpandCollapseState", self.target.window, || {
                let resolved = self.target.resolve()?;
                resolved
                    .info
                    .expanded_state()
                    .map(expand_collapse_state)
                    .ok_or_else(invalid_operation)
            })
        }
    }

    impl ISelectionItemProvider_Impl for Patterns_Impl {
        fn Select(&self) -> Result<()> {
            guarded_com("ISelectionItemProvider::Select", self.target.window, || {
                select(&self.target)
            })
        }

        fn AddToSelection(&self) -> Result<()> {
            guarded_com("ISelectionItemProvider::AddToSelection", self.target.window, || {
                // The portable model has one selection operation; adding to a
                // multiple selection is the component's decision to make from it.
                select(&self.target)
            })
        }

        fn RemoveFromSelection(&self) -> Result<()> {
            guarded_com("ISelectionItemProvider::RemoveFromSelection", self.target.window, || {
                // There is no portable "deselect" action; refusing is UI
                // Automation's documented response for an unsupported change.
                Err(invalid_operation())
            })
        }

        fn IsSelected(&self) -> Result<BOOL> {
            guarded_com("ISelectionItemProvider::IsSelected", self.target.window, || {
                let resolved = self.target.resolve()?;
                Ok(BOOL::from(selected(&resolved.info).unwrap_or(false)))
            })
        }

        fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
            guarded_com("ISelectionItemProvider::SelectionContainer", self.target.window, || {
                // No portable container relationship exists for selection yet;
                // `NULL` is the documented answer for "not in a container".
                Err(windows::core::Error::empty())
            })
        }
    }

    impl IScrollItemProvider_Impl for Patterns_Impl {
        fn ScrollIntoView(&self) -> Result<()> {
            guarded_com("IScrollItemProvider::ScrollIntoView", self.target.window, || {
                perform(&self.target, AccessibleAction::ScrollIntoView)
            })
        }
    }
}

use com::Patterns;

#[cfg(test)]
mod tests {
    use super::*;

    // U51 A31: a radio button promised Toggle, which Microsoft's RadioButton
    // control type forbids, and a screen reader found nothing to select.
    #[test]
    fn a_radio_button_is_an_item_to_select_and_never_a_toggle() {
        for (role, item) in
            [(AccessibilityRole::RadioButton, true), (AccessibilityRole::CheckBox, false)]
        {
            let info = AccessibilityInfo::new(role).checked(CheckedState::Checked);
            let offers = |pattern| supports_for(NodeKind::Control, &info, false, None, pattern);
            assert_eq!(offers(UIA_SelectionItemPatternId), item, "{role:?}");
            assert_eq!(offers(UIA_TogglePatternId), !item, "{role:?}");
            assert_eq!(selected(&info), item.then_some(true), "{role:?}");
        }
    }

    // U51 A31: a slider an application only names still has its range.
    #[test]
    fn a_control_given_other_accessibility_keeps_its_value() {
        let named = AccessibilityInfo::new(AccessibilityRole::Slider).name("Volume");
        let slider = Control::Slider { value: 3, min: 0, max: 10 };
        let offers = |control| {
            let kind = NodeKind::Control;
            supports_for(kind, &named, true, control, UIA_RangeValuePatternId)
        };
        assert!(offers(Some(&slider)));
        assert!(!offers(None));

        let named = AccessibilityInfo::new(AccessibilityRole::TextInput).name("Departure");
        let date = Control::DatePicker { date: CalendarDate::new(2026, 1, 2).unwrap() };
        let expected = Some(Stated::Text("2026-01-02".to_owned()));
        assert_eq!(value_of(&named, Some(&date)), expected);
        assert_eq!(value_of(&named, None), None);
    }

    // U51k review: a count past what `f32` holds was read rounded, and its
    // greatest value refused; a large change went past the end.
    #[test]
    fn a_count_is_read_exactly_and_a_large_change_stays_in_its_range() {
        let max = 16_777_217;
        let spinner = Control::Spinner { value: max, min: 0, max };
        let named = AccessibilityInfo::new(AccessibilityRole::SpinButton).name("Copies");
        for info in [spinner.accessibility(), named] {
            let expected = Range { min: 0.0, max: 16_777_217.0, current: 16_777_217.0, step: 1.0 };
            assert_eq!(value_of(&info, Some(&spinner)), Some(Stated::Range(expected)));
        }
        // An application's own range is not the control's count.
        let own = AccessibilityInfo::new(AccessibilityRole::Slider).range(0.0, 1.0, 0.5, 0.25);
        assert_eq!(counted(&own, Some(&spinner)), None);

        let change = |min, max| Range { min, max, current: min, step: 1.0 }.large_change();
        let changes = [change(0.0, 100.0), change(2.0, 5.0), change(3.0, 3.0)];
        assert_eq!(changes, [10.0, 3.0, 0.0]);
    }

    #[test]
    fn a_date_is_read_as_it_is_written() {
        for (year, month, day) in [(2026, 1, 2), (987, 12, 31)] {
            let date = CalendarDate::new(year, month, day).unwrap();
            assert_eq!(iso_date(&date.to_string()), Some(date));
        }
        for refused in [
            "",
            "2026-01",
            "2/1/2026",
            "2026-02-30",
            "2026-01-02-03",
            "2026-1-2",
            " 2026-01-02",
            "+2026-01-02",
            "02026-01-02",
        ] {
            assert_eq!(iso_date(refused), None, "{refused:?}");
        }
    }
}
