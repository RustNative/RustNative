//! A masked text field, whose characters GTK never has.
//!
//! GTK draws an invisible field as marks, but answers assistive technology
//! from the text itself: through 4.14 at least, AT-SPI's `GetText` and its
//! text events carry the characters of any editable, a password entry
//! included (`gtkatspitext.c`). So the characters are kept out of the
//! editable (L6-F28): [`SecretBuffer`] is what the field's `GtkText` edits,
//! and while it is masked it answers, and announces, one mark for each
//! character it keeps. What reads the field through GTK (AT-SPI, a copy, the
//! primary selection, undo) then finds only marks, whichever way it reads.
//!
//! What is typed passes GTK's `insert-text` signal on its way in, which
//! AT-SPI hears too: the handler here ([`field`]) hands the characters to the
//! buffer and has marks inserted in their place.
//!
//! # Marks never become the text
//!
//! What GTK was given as marks it may hand back: undo puts back what was
//! deleted, an input method or an assistive technology puts back what it
//! read. So while a field is masked an insertion with a mark in it is
//! refused, whichever way it comes, with GTK's sound for a key that does
//! nothing; what tells it from the application's own value is that only
//! [`update`] says so ([`imp::SecretBuffer::given`]). Undo is off as well,
//! and its history goes, so none crosses a change of `masked`. The price: a
//! password with a `•` in it can be typed or pasted only while it is shown.
//!
//! GTK's own way to show the text (its menu item, and the `visibility`
//! property, which anything can set) is taken back at once: whether the
//! field is masked is the application's to say.
//!
//! # `GtkEntryBuffer`'s own storage
//!
//! The parent class keeps a text too, which is never filled. Its default
//! handlers and virtual functions work on that one, so none may run: with
//! nothing in it, a deletion is a move within a null pointer (re-review
//! B9). All six are overridden: `get_text`, `get_length`, `insert_text` and
//! `delete_text`, and the class handlers of `inserted-text` (which only
//! notifies) and `deleted-text` (which is where GTK deletes, and here too).
//! What is not virtual goes through those: `set_text` and the `text`
//! property (`delete_text`, `insert_text`), `get_bytes` (`get_text`),
//! `set_max_length` (`get_length`, `delete_text`; the limit itself is a
//! number of the parent's). Its finalizer accepts a text that was never made.
//!
//! The widget is a `GtkPasswordEntry`, the one kind GTK tells a screen reader
//! is a password, so that it does not speak the keys typed into it. A field
//! shown in clear afterwards is the same widget, with its caret and its
//! keyboard focus.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use rustnative_core::TreeNode;

use crate::gtk::callbacks::callback;

mod imp {
    use std::cell::{Cell, RefCell};

    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use rustnative_core::TreeNode;

    use crate::gtk::backend::guarded;

    /// As many marks as `count`.
    fn marks(count: u32) -> String {
        std::iter::repeat_n(TreeNode::MASK, usize::try_from(count).unwrap_or(0)).collect()
    }

    /// A character position as the bindings take it: a buffer holds fewer
    /// than 65 536.
    fn short(position: u32) -> u16 {
        u16::try_from(position).unwrap_or(u16::MAX)
    }

    #[derive(Default)]
    pub struct SecretBuffer {
        /// The characters, in GTK's memory for passwords, which is not
        /// swapped to disk where the system allows that.
        pub(super) kept: gtk::PasswordEntryBuffer,
        /// Whether they are answered as marks.
        pub(super) masked: Cell<bool>,
        /// What the next insertion stands for, while marks are inserted.
        pub(super) typed: RefCell<Option<String>>,
        /// Whether what is inserted is the application's value, which may
        /// have a mark in it.
        pub(super) given: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SecretBuffer {
        const NAME: &'static str = "RnSecretBuffer";
        type Type = super::SecretBuffer;
        type ParentType = gtk::EntryBuffer;
    }

    impl ObjectImpl for SecretBuffer {}

    impl EntryBufferImpl for SecretBuffer {
        fn text(&self) -> glib::GString {
            guarded("SecretBuffer::text", None, glib::GString::new, || {
                if self.masked.get() {
                    marks(u32::from(self.kept.length())).into()
                } else {
                    self.kept.text()
                }
            })
        }

        fn length(&self) -> u32 {
            guarded("SecretBuffer::length", None, || 0, || u32::from(self.kept.length()))
        }

        fn insert_text(&self, position: u32, chars: &str) -> u32 {
            guarded(
                "SecretBuffer::insert_text",
                None,
                || 0,
                || {
                    let typed = self.typed.take();
                    // Past the entry, straight into the buffer.
                    if typed.is_none() && self.refuses(chars) {
                        return 0;
                    }
                    let text: String = typed
                        .as_deref()
                        .unwrap_or(chars)
                        .chars()
                        .take(chars.chars().count())
                        .collect();
                    let inserted = u32::from(self.kept.insert_text(short(position), text.as_str()));
                    if inserted > 0 {
                        let told = if self.masked.get() {
                            marks(inserted)
                        } else {
                            text.chars().take(usize::try_from(inserted).unwrap_or(0)).collect()
                        };
                        self.obj().emit_inserted_text(position, &told, inserted);
                    }
                    inserted
                },
            )
        }

        /// Only announces it: whoever listens (undo) may still read what is
        /// going, and [`Self::deleted_text`], the last to hear, deletes it.
        fn delete_text(&self, position: u32, n_chars: Option<u32>) -> u32 {
            guarded(
                "SecretBuffer::delete_text",
                None,
                || 0,
                || {
                    let after = u32::from(self.kept.length()).saturating_sub(position);
                    let deleted = n_chars.unwrap_or(after).min(after);
                    if deleted > 0 {
                        self.obj().emit_deleted_text(position, deleted);
                    }
                    deleted
                },
            )
        }

        fn deleted_text(&self, position: u32, n_chars: Option<u32>) {
            guarded(
                "SecretBuffer::deleted_text",
                None,
                || (),
                || {
                    self.kept.delete_text(short(position), n_chars.map(short));
                    self.changed();
                },
            );
        }

        fn inserted_text(&self, _position: u32, _chars: &str) {
            guarded("SecretBuffer::inserted_text", None, || (), || self.changed());
        }
    }

    impl SecretBuffer {
        /// Whether `text`, which is not known to be the application's, may
        /// be marks coming back.
        pub(super) fn refuses(&self, text: &str) -> bool {
            self.masked.get() && !self.given.get() && text.contains(TreeNode::MASK)
        }

        /// What GTK's own handlers of an insertion and a deletion say; an
        /// entry's `changed` comes from it.
        fn changed(&self) {
            self.obj().notify("text");
            self.obj().notify("length");
        }
    }
}

glib::wrapper! {
    /// What a masked field edits: it keeps the characters, and answers marks.
    pub struct SecretBuffer(ObjectSubclass<imp::SecretBuffer>)
        @extends gtk::EntryBuffer;
}

impl SecretBuffer {
    /// The buffer `entry` edits, if it is a masked field's.
    fn of(entry: &gtk::PasswordEntry) -> Option<Self> {
        text_of(entry)?.buffer().downcast().ok()
    }
}

/// The `GtkText` inside an entry, which has its caret and its focus.
pub(crate) fn text_of(entry: &impl IsA<gtk::Editable>) -> Option<gtk::Text> {
    entry.as_ref().delegate()?.downcast().ok()
}

/// A masked field, empty. `None` if GTK made an entry with no text inside,
/// which could not be masked.
pub(crate) fn field(role: gtk::AccessibleRole) -> Option<gtk::PasswordEntry> {
    let entry: gtk::PasswordEntry =
        glib::Object::builder().property("accessible-role", role).build();
    let text = text_of(&entry)?;
    let buffer: SecretBuffer = glib::Object::new();
    buffer.imp().masked.set(true);
    text.set_buffer(&buffer);
    text.set_enable_undo(false);
    // "Show Text" in the field's menu: whether to show it is not GTK's to say.
    text.action_set_enabled("misc.toggle-visibility", false);
    text.connect_visibility_notify(callback!("secret visibility", None, || (), move |text| {
        let masked =
            text.buffer().downcast::<SecretBuffer>().is_ok_and(|buffer| buffer.imp().masked.get());
        if masked && text.is_visible() {
            text.set_visibility(false);
        }
    }));
    text.connect_insert_text(callback!(
        "secret text",
        None,
        // Nothing goes on in clear, whatever happened here.
        || text.stop_signal_emission_by_name("insert-text"),
        move |text, typed, position| {
            let Ok(buffer) = text.buffer().downcast::<SecretBuffer>() else { return };
            let secret = buffer.imp();
            // In clear, or the insertion made below.
            if !secret.masked.get() || secret.typed.borrow().is_some() {
                return;
            }
            text.stop_signal_emission_by_name("insert-text");
            if secret.refuses(typed) {
                text.error_bell();
                return;
            }
            secret.typed.replace(Some(typed.to_owned()));
            EditableExt::insert_text(text, &TreeNode::marks(typed), position);
            secret.typed.take();
        }
    ));
    Some(entry)
}

/// The characters `entry` holds, masked or not.
pub(crate) fn value(entry: &gtk::PasswordEntry) -> String {
    SecretBuffer::of(entry).map(|buffer| buffer.imp().kept.text().to_string()).unwrap_or_default()
}

/// Gives `entry` `value`, as marks or in clear. An unchanged value is left
/// alone: setting it would move the caret to the end mid-typing.
pub(crate) fn update(entry: &gtk::PasswordEntry, value: &str, masked: bool) {
    let (Some(text), Some(buffer)) = (text_of(entry), SecretBuffer::of(entry)) else { return };
    // The application's own value, whatever is in it.
    let give = |value: &str| {
        buffer.imp().given.set(true);
        text.set_text(value);
        buffer.imp().given.set(false);
    };
    let was_masked = buffer.imp().masked.get();
    if was_masked == masked {
        if self::value(entry) != value {
            give(value);
        }
        return;
    }
    // Whoever listens is told that the marks went and the characters came,
    // or the other way. The value that was there is never told in clear: it
    // may be another one than the value to be shown (review B7).
    let selection = text.selection_bounds().unwrap_or((text.position(), text.position()));
    if masked {
        // First: the history of what was typed in clear goes with it.
        text.set_enable_undo(false);
        buffer.imp().masked.set(true);
        text.set_visibility(false);
        give(value);
    } else {
        text.set_text("");
        buffer.imp().masked.set(false);
        give(value);
        // Last: undoing this would empty the field.
        text.set_visibility(true);
        text.set_enable_undo(true);
    }
    text.select_region(selection.0, selection.1);
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    /// A field with `value`, its text, and how often it said `changed`.
    fn filled(value: &str, masked: bool) -> (gtk::PasswordEntry, gtk::Text, Rc<Cell<u32>>) {
        let entry = field(gtk::AccessibleRole::TextBox).expect("a password entry");
        let text = text_of(&entry).expect("its text");
        update(&entry, value, masked);
        let changes = Rc::new(Cell::new(0));
        let counted = Rc::clone(&changes);
        entry.connect_changed(callback!("test changed", None, || (), move |_| {
            counted.set(counted.get() + 1);
        }));
        (entry, text, changes)
    }

    fn undo(text: &gtk::Text) {
        // An error where there is nothing to undo.
        drop(text.activate_action("text.undo", None));
    }

    // U43 re-review 1, B9: the component hears of a change through `changed`.
    #[test]
    fn a_deletion_is_heard_and_undo_in_clear_brings_it_back() {
        crate::gtk::testing::on_gtk(|| {
            for masked in [true, false] {
                let (entry, text, changes) = filled("hunter2", masked);
                text.delete_text(0, 2);
                assert_eq!((value(&entry).as_str(), changes.get()), ("nter2", 1), "{masked}");
                assert_eq!((entry.text().chars().count(), text.text_length()), (5, 5));
                // Typed over a selection: a deletion and an insertion.
                text.select_region(1, 3);
                text.delete_selection();
                EditableExt::insert_text(&text, "U", &mut 1);
                assert_eq!((value(&entry).as_str(), changes.get()), ("nUr2", 3), "{masked}");
                // Past the end, and to the end.
                text.delete_text(2, 99);
                text.delete_text(2, -1);
                assert_eq!((value(&entry).as_str(), changes.get()), ("nU", 4), "{masked}");
            }
            // As the Delete key does: GTK takes no other deletion back.
            let (entry, text, changes) = filled("hunter2", false);
            text.select_region(0, 2);
            text.emit_by_name::<()>("delete-from-cursor", &[&gtk::DeleteType::Chars, &1_i32]);
            assert_eq!((value(&entry).as_str(), changes.get()), ("nter2", 1));
            undo(&text);
            assert_eq!((value(&entry).as_str(), changes.get()), ("hunter2", 2));
        });
    }

    // U43 re-review 1, B10
    #[test]
    fn nothing_but_the_application_shows_a_masked_field() {
        crate::gtk::testing::on_gtk(|| {
            let (entry, text, _) = filled("hunter2", true);
            drop(text.activate_action("misc.toggle-visibility", None));
            assert!(!text.is_visible(), "the menu item");
            text.set_visibility(true);
            assert!(!text.is_visible(), "the property");
            // On and off with text, as the application says.
            for masked in [false, true, false] {
                update(&entry, "hunter2", masked);
                assert_eq!((text.is_visible(), value(&entry).as_str()), (!masked, "hunter2"));
            }
        });
    }

    // U43 re-review 1, B10
    #[test]
    fn no_undo_crosses_a_change_between_marks_and_clear() {
        crate::gtk::testing::on_gtk(|| {
            let (entry, text, _) = filled("", false);
            EditableExt::insert_text(&text, "clear", &mut 0);
            assert!(text.enables_undo());
            update(&entry, "clear", true);
            assert!(!text.enables_undo());
            text.delete_text(0, 1);
            undo(&text);
            assert_eq!(value(&entry), "lear", "nothing comes back while it is masked");
            update(&entry, "lear", false);
            undo(&text);
            assert_eq!(value(&entry), "lear", "nor afterwards");
            assert!(text.enables_undo());
        });
    }

    // U43 re-review 1, B10: undo is one way back; these are the others.
    #[test]
    fn marks_are_never_taken_for_typed_text() {
        crate::gtk::testing::on_gtk(|| {
            let (entry, text, changes) = filled("hunter2", true);
            let marks = entry.text();
            EditableExt::insert_text(&text, &marks, &mut 0);
            EditableExt::insert_text(&text, "a\u{2022}", &mut 0);
            text.buffer().insert_text(0, marks.as_str());
            assert_eq!((value(&entry).as_str(), changes.get()), ("hunter2", 0));
            // The application's own value may have one, and so may one in clear.
            update(&entry, "a\u{2022}b", true);
            assert_eq!(value(&entry), "a\u{2022}b");
            update(&entry, "a\u{2022}b", false);
            EditableExt::insert_text(&text, "\u{2022}", &mut 0);
            assert_eq!(value(&entry), "\u{2022}a\u{2022}b");
        });
    }

    // U43 review B1: whatever GTK is asked, it has only marks to give.
    #[test]
    fn a_masked_field_keeps_its_characters_from_gtk() {
        crate::gtk::testing::on_gtk(|| {
            let entry = field(gtk::AccessibleRole::TextBox).expect("a password entry");
            let text = text_of(&entry).expect("its text");
            let heard = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
            // As AT-SPI connects: to the insertion after it, to the deletion
            // before it.
            let recorded = std::rc::Rc::clone(&heard);
            text.connect_local(
                "insert-text",
                true,
                callback!("test insert", None, || None, move |values| {
                    let inserted = values.get(1).and_then(|value| value.get::<String>().ok());
                    recorded.borrow_mut().push_str(&inserted.unwrap_or_default());
                    None
                }),
            );
            let recorded = std::rc::Rc::clone(&heard);
            text.connect_delete_text(callback!(
                "test delete",
                None,
                || (),
                move |text, start, end| recorded.borrow_mut().push_str(&text.chars(start, end))
            ));

            update(&entry, "hunter2", true);
            // Typed in the middle, and a character over a selection.
            let mut at = 3;
            EditableExt::insert_text(&text, "né", &mut at);
            assert_eq!(at, 5, "the caret goes after what was typed");
            text.delete_text(0, 1);
            assert_eq!(value(&entry), "unnéter2");
            assert_eq!(entry.text(), "\u{2022}".repeat(8));
            assert_eq!(text.text_length(), 8);
            let told = heard.borrow().clone();
            assert!(!told.is_empty() && told.chars().all(|told| told == TreeNode::MASK), "{told}");

            // Shown, it is the new value that is told, and never the old.
            text.set_position(2);
            update(&entry, "shown", false);
            assert_eq!((entry.text().as_str(), text.position()), ("shown", 2));
            assert!(text.is_visible());
            assert!(!heard.borrow().contains("hunter"), "{}", heard.borrow());
            heard.borrow_mut().clear();
            EditableExt::insert_text(&text, "!", &mut 5);
            assert_eq!((value(&entry).as_str(), heard.borrow().as_str()), ("shown!", "!"));

            // Masked again, the value it is given then is not told either.
            heard.borrow_mut().clear();
            update(&entry, "next", true);
            assert!(!text.is_visible() && entry.text() == "\u{2022}".repeat(4));
            assert!(!heard.borrow().contains("next"), "{}", heard.borrow());
            assert_eq!(value(&entry), "next");
        });
    }
}
