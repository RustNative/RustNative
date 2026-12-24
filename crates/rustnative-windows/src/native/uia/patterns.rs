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

use rustnative_core::{AccessibleAction, AccessibleActionKind, AccessibleValue, NodeKind, Scalar};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, IExpandCollapseProvider, IInvokeProvider, IRangeValueProvider,
    IRawElementProviderSimple, IScrollItemProvider, ISelectionItemProvider, IToggleProvider,
    IValueProvider, ToggleState, UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_PATTERN_ID,
    UIA_RangeValuePatternId, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BOOL, BSTR, IUnknown, Interface, PCWSTR, Result};

use super::properties::{expand_collapse_state, toggle_state};
use super::target::{Resolved, Target, invalid_operation};

/// Whether `resolved` supports `pattern`, for a target that is `native`
/// (backed by a system control whose own proxy may already provide it).
///
/// A system control's own behaviour always wins over a re-implemented one:
/// a native edit control already exposes and edits its value. A native
/// button's Invoke is offered here, though, and performed as the button's
/// own click (what its `BN_CLICKED` delivers): once this backend answers `WM_GETOBJECT` for the
/// button's window, UI Automation no longer consults the system's button
/// proxy, so without it a screen reader could not invoke a plain button
/// (found by the conformance Invoke suite, U38 fix round 1).
pub(crate) fn supports(resolved: &Resolved, native_proxy: bool, pattern: UIA_PATTERN_ID) -> bool {
    let info = &resolved.info;
    match pattern {
        UIA_InvokePatternId => {
            info.supports(AccessibleActionKind::Invoke)
                || (native_proxy && resolved.kind == NodeKind::Button)
        }
        UIA_ValuePatternId => {
            let textual = matches!(info.value(), Some(AccessibleValue::Text(_)))
                || (info.value().is_none() && info.supports(AccessibleActionKind::SetValue));
            textual && !(native_proxy && resolved.kind == NodeKind::TextInput)
        }
        UIA_RangeValuePatternId => matches!(info.value(), Some(AccessibleValue::Range { .. })),
        UIA_TogglePatternId => info.checked_state().is_some(),
        UIA_ExpandCollapsePatternId => info.expanded_state().is_some(),
        UIA_SelectionItemPatternId => info.selected_state().is_some(),
        UIA_ScrollItemPatternId => info.supports(AccessibleActionKind::ScrollIntoView),
        _ => false,
    }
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

/// A native button clicks itself, so the invocation arrives as the
/// ordinary click; anything else must have declared Invoke.
fn invoke_target(target: &Target) -> Result<()> {
    let resolved = target.resolve()?;
    if resolved.kind != NodeKind::Button || !super::properties::has_native_proxy(target, &resolved)
    {
        return perform(target, AccessibleAction::Invoke);
    }
    if resolved.disabled {
        return Err(invalid_operation());
    }
    // What the button's own `BN_CLICKED` delivers (`message_loop.rs`).
    let node = target.node;
    target.with_runtime(|runtime| {
        if runtime.dispatch_or_quit(rustnative_core::Event::Click { target: node }) {
            Ok(())
        } else {
            Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
        }
    })
}

/// Requires `action` to have been declared, then delivers it.
fn perform(target: &Target, action: AccessibleAction) -> Result<()> {
    let resolved = target.resolve()?;
    if !resolved.info.supports(action.kind()) || resolved.disabled {
        return Err(invalid_operation());
    }
    target.act(action)
}

fn range(resolved: &Resolved) -> Result<(f64, f64, f64, f64)> {
    match resolved.info.value() {
        Some(AccessibleValue::Range { min, max, current, step }) => Ok((
            f64::from(min.get()),
            f64::from(max.get()),
            f64::from(current.get()),
            f64::from(step.get()),
        )),
        _ => Err(invalid_operation()),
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
                let resolved = self.target.resolve()?;
                if resolved.info.is_read_only() {
                    return Err(invalid_operation());
                }
                perform(&self.target, AccessibleAction::SetValue(value))
            })
        }

        fn Value(&self) -> Result<BSTR> {
            guarded_com("IValueProvider::Value", self.target.window, || {
                let resolved = self.target.resolve()?;
                Ok(match resolved.info.value() {
                    Some(AccessibleValue::Text(text)) => BSTR::from(text.as_str()),
                    _ => BSTR::new(),
                })
            })
        }

        fn IsReadOnly(&self) -> Result<BOOL> {
            guarded_com("IValueProvider::IsReadOnly", self.target.window, || {
                let resolved = self.target.resolve()?;
                let editable = resolved.info.supports(AccessibleActionKind::SetValue)
                    && !resolved.info.is_read_only()
                    && !resolved.disabled;
                Ok(BOOL::from(!editable))
            })
        }
    }

    impl IRangeValueProvider_Impl for Patterns_Impl {
        fn SetValue(&self, value: f64) -> Result<()> {
            guarded_com("IRangeValueProvider::SetValue", self.target.window, || {
                let resolved = self.target.resolve()?;
                let (min, max, ..) = range(&resolved)?;
                if resolved.info.is_read_only() {
                    return Err(invalid_operation());
                }
                if !(min..=max).contains(&value) {
                    return Err(windows::core::Error::from_hresult(
                        windows::Win32::Foundation::E_INVALIDARG,
                    ));
                }
                // A range value's precision is `f32` throughout the portable
                // model; UI Automation's `f64` narrows to it here.
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "range values are `f32` throughout the portable model"
                )]
                let narrowed = value as f32;
                perform(&self.target, AccessibleAction::SetRangeValue(Scalar::new(narrowed)))
            })
        }

        fn Value(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::Value", self.target.window, || {
                range(&self.target.resolve()?).map(|(_, _, current, _)| current)
            })
        }

        fn IsReadOnly(&self) -> Result<BOOL> {
            guarded_com("IRangeValueProvider::IsReadOnly", self.target.window, || {
                let resolved = self.target.resolve()?;
                Ok(BOOL::from(
                    resolved.info.is_read_only()
                        || resolved.disabled
                        || !resolved.info.supports(AccessibleActionKind::SetValue),
                ))
            })
        }

        fn Maximum(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::Maximum", self.target.window, || {
                range(&self.target.resolve()?).map(|(_, max, ..)| max)
            })
        }

        fn Minimum(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::Minimum", self.target.window, || {
                range(&self.target.resolve()?).map(|(min, ..)| min)
            })
        }

        fn LargeChange(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::LargeChange", self.target.window, || {
                // The model has one step size; a "large" change is ten of them,
                // the proportion native Windows sliders use by default.
                range(&self.target.resolve()?).map(|(.., step)| step * 10.0)
            })
        }

        fn SmallChange(&self) -> Result<f64> {
            guarded_com("IRangeValueProvider::SmallChange", self.target.window, || {
                range(&self.target.resolve()?).map(|(.., step)| step)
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
                perform(&self.target, AccessibleAction::Select)
            })
        }

        fn AddToSelection(&self) -> Result<()> {
            guarded_com("ISelectionItemProvider::AddToSelection", self.target.window, || {
                // The portable model has one selection operation; adding to a
                // multiple selection is the component's decision to make from it.
                perform(&self.target, AccessibleAction::Select)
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
                Ok(BOOL::from(resolved.info.selected_state().unwrap_or(false)))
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
