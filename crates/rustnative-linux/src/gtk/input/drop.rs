//! Drop targets: a node that declared `drop_target` interest gets a
//! `GtkDropTarget` for files and text, and the drag negotiates through the
//! component — `DragEnter`/`DragOver` answered with
//! `ComponentContext::input().set_drop_effect`, then `Drop` or `DragLeave`.

use gtk::gdk;
use gtk::prelude::*;
use rustnative_core::{DragData, DropEffect, Event, Point, TreeNode, WindowId};

use super::super::backend::{Work, answer, post};
use super::super::registry::WindowRegistry;
use super::super::rendering::HostObject;

/// What GTK's drop value carries, as the portable drag data.
fn drag_data(value: Option<&gtk::glib::Value>) -> DragData {
    let Some(value) = value else { return DragData::new() };
    if let Ok(files) = value.get::<gdk::FileList>() {
        // A file with no local path cannot be named to the component. Taking
        // the others would lose it silently, so the drop is refused as a
        // whole and its source hears that it failed.
        let paths: Option<Vec<_>> = files.files().into_iter().map(|file| file.path()).collect();
        return paths.map_or_else(DragData::new, |paths| DragData::new().with_files(paths));
    }
    if let Ok(text) = value.get::<String>() {
        return DragData::new().with_text(text);
    }
    DragData::new()
}

const fn action_of(effect: DropEffect) -> gdk::DragAction {
    match effect {
        DropEffect::Copy => gdk::DragAction::COPY,
        DropEffect::Move => gdk::DragAction::MOVE,
        DropEffect::Link => gdk::DragAction::LINK,
        DropEffect::None => gdk::DragAction::empty(),
    }
}

#[allow(clippy::cast_possible_truncation, reason = "a pixel coordinate inside one window")]
fn point(x: f64, y: f64) -> Point {
    Point::new(x.floor() as i32, y.floor() as i32)
}

/// Gives `object` a drop target when `node` wants drops, and takes it away
/// when it no longer does.
pub(crate) fn sync_drop_target(object: &mut HostObject, node: &TreeNode, window: WindowId) {
    let wants = node.input.wants_drop();
    match (&object.drop, wants) {
        (None, true) => {
            let target = gtk::DropTarget::new(
                gtk::glib::Type::INVALID,
                gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK,
            );
            target.set_types(&[gdk::FileList::static_type(), String::static_type()]);
            // The value is loaded on enter, so the component sees what is
            // being dragged before deciding.
            target.set_preload(true);
            let id = node.id;
            target.connect_enter(crate::gtk::callbacks::callback!(
                "drop enter",
                Some(window),
                gdk::DragAction::empty,
                move |target, x, y| {
                    let data = drag_data(target.value().as_ref());
                    negotiate(window, Event::DragEnter { target: id, data, position: point(x, y) })
                }
            ));
            target.connect_motion(crate::gtk::callbacks::callback!(
                "drop motion",
                Some(window),
                gdk::DragAction::empty,
                move |target, x, y| {
                    let data = drag_data(target.value().as_ref());
                    negotiate(window, Event::DragOver { target: id, data, position: point(x, y) })
                }
            ));
            target.connect_leave(crate::gtk::callbacks::callback!(
                "connect_leave",
                None,
                || (),
                move |_| post(Work::Event(window, Event::DragLeave { target: id }))
            ));
            target.connect_drop(crate::gtk::callbacks::callback!(
                "drop",
                Some(window),
                || false,
                move |_, value, x, y| {
                    let data = drag_data(Some(value));
                    if data.is_empty() {
                        return false;
                    }
                    post(Work::Event(
                        window,
                        Event::Drop { target: id, data, position: point(x, y) },
                    ));
                    true
                }
            ));
            object.widget.add_controller(target.clone());
            object.drop = Some(target);
        }
        (Some(target), false) => {
            object.widget.remove_controller(target);
            object.drop = None;
        }
        _ => {}
    }
}

/// Delivers a drag step and answers GTK with the component's effect.
fn negotiate(window: WindowId, event: Event) -> gdk::DragAction {
    answer(window, |registry| registry.drag(window, event))
        .map_or(gdk::DragAction::empty(), action_of)
}

impl WindowRegistry {
    /// Delivers a drag step; the effect the component answered with.
    pub(crate) fn drag(
        &mut self,
        window: WindowId,
        event: Event,
    ) -> Result<DropEffect, crate::Error> {
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.input.drop_effect = DropEffect::None;
        }
        self.dispatch(window, event)?;
        Ok(self.windows.get(&window).map_or(DropEffect::None, |runtime| runtime.input.drop_effect))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_with_a_file_that_has_no_path_is_refused_whole() {
        crate::gtk::testing::on_gtk(|| {
            let local = gtk::gio::File::for_path("/tmp/a.txt");
            let remote = gtk::gio::File::for_uri("rustnative-test://host/b.txt");
            let of = |files: &[gtk::gio::File]| {
                drag_data(Some(&gdk::FileList::from_array(files).to_value()))
            };
            assert!(!of(std::slice::from_ref(&local)).is_empty());
            assert!(of(&[local, remote]).is_empty(), "one of two is not a drop");
        });
    }
}
