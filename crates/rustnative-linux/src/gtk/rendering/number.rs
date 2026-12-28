//! A field a number is typed into: `GtkSpinButton`.
//!
//! By itself it reads what was typed when a person presses Enter or leaves
//! it, and brings it into its range then. A number the range permits is told
//! as it is typed too, as on Windows; one it does not, the 5 on the way to 50
//! in a field from 10 on, is not. What is typed stays as it is until then,
//! whatever the component makes of it.

use std::cell::Cell;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{NodeId, WindowId};

use super::controls::rounded;
use crate::gtk::backend::{Work, post};
use crate::gtk::callbacks::callback;

/// What became of the number in a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Typed {
    /// A person is typing, and it is this one.
    Typing(i64),
    /// They are done, or stepped to it: this one, and whether it is the one
    /// last told as [`Self::Typing`].
    Done(i64, bool),
    /// Something wrote into it though it is read only.
    Refused,
}

thread_local! {
    /// The field whose number the component is answering while it is typed.
    static TYPING: Cell<Option<(WindowId, NodeId)>> = const { Cell::new(None) };
}

/// Runs `tell`, which tells the component a number a person is still typing
/// into `field`: its answer is not written over what they typed.
pub(crate) fn while_typing<R>(field: (WindowId, NodeId), tell: impl FnOnce() -> R) -> R {
    struct Before(Option<(WindowId, NodeId)>);
    impl Drop for Before {
        fn drop(&mut self) {
            TYPING.with(|typing| typing.set(self.0));
        }
    }
    let _before = Before(TYPING.with(|typing| typing.replace(Some(field))));
    tell()
}

/// A person is done with the number they typed, if `focus` is in such a field.
pub(crate) fn done(focus: Option<gtk::Widget>) {
    let spin = focus.and_then(|widget| widget.ancestor(gtk::SpinButton::static_type()));
    if let Some(spin) = spin.and_downcast::<gtk::SpinButton>() {
        spin.update();
    }
}

/// The field for `id`; what a person does to it is told by `signals`.
pub(super) fn field(
    window: WindowId,
    id: NodeId,
    signals: &mut Vec<(glib::Object, glib::SignalHandlerId)>,
) -> gtk::SpinButton {
    let spin = gtk::SpinButton::new(None::<&gtk::Adjustment>, 1.0, 0);
    // The number last told while typing. The arrows can come back to it: GTK
    // empties the field before it writes a number there, which forgets it.
    let told = Rc::new(Cell::new(None));
    let last = Rc::clone(&told);
    let typing = spin.connect_changed(callback!("connect_changed", None, || (), move |spin| {
        if !spin.is_editable() {
            // No person's: something wrote past GTK's own refusal.
            post(Work::Number(window, id, Typed::Refused));
            return;
        }
        let adjustment = spin.adjustment();
        let number = spin.text().trim().parse::<i64>().ok().filter(|number| {
            (rounded(adjustment.lower())..=rounded(adjustment.upper())).contains(number)
        });
        match number {
            // The value it has, which GTK also writes by itself, before it
            // says that there is another: only what was told is no news.
            Some(value) if value == rounded(adjustment.value()) => {
                last.set(number.filter(|_| last.get() == number));
            }
            _ => {
                last.set(number);
                if let Some(number) = number {
                    post(Work::Number(window, id, Typed::Typing(number)));
                }
            }
        }
    }));
    let done =
        spin.connect_value_changed(callback!("connect_value_changed", None, || (), move |spin| {
            let number = rounded(spin.value());
            let told = told.take() == Some(number);
            post(Work::Number(window, id, Typed::Done(number, told)));
        }));
    // Without a number in it GTK would take a 0 for one.
    spin.connect_input(callback!("connect_input", None, || None, move |spin| {
        let number = spin.text().trim().parse::<f64>();
        number.is_err().then(|| Ok(spin.value()))
    }));
    // Not one of `signals`: it stays while the framework writes. Answering
    // that the value is shown keeps GTK from writing it.
    spin.connect_output(callback!(
        "connect_output",
        None,
        || glib::Propagation::Proceed,
        move |_| {
            if TYPING.with(Cell::get) == Some((window, id)) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    ));
    for handler in [typing, done] {
        signals.push((spin.clone().upcast(), handler));
    }
    spin
}
