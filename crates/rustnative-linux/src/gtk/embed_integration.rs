//! Embedding inward on GTK (Milestone 40, Phase 7): a GTK host places the
//! application's primary window as a widget in its own tree, the embedded
//! tree works under the host's loop, and the root's end leaves the host as
//! it was.

use std::time::Duration;

use gtk::prelude::*;
use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;
use rustnative_core::{
    Application, Component, Event, Node, NodeId, Platform as _, Services, Size, Window,
};

use super::testing::{on_gtk, pump_for, pump_until};

struct Counter {
    count: u32,
}

impl Component for Counter {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { count: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::button("more", "More"), Node::label("count", format!("count: {}", self.count))],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("more")) {
            self.count += 1;
        }
    }
}

/// The descendant of `widget` that is a `T` and satisfies `matches`.
fn find<T: IsA<gtk::Widget>>(widget: &gtk::Widget, matches: &impl Fn(&T) -> bool) -> Option<T> {
    if let Some(found) = widget.downcast_ref::<T>().filter(|candidate| matches(candidate)) {
        return Some(found.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, matches) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[test]
fn a_gtk_host_places_the_application_as_a_widget_and_gets_its_tree_back() {
    on_gtk(|| {
        let host = gtk::Window::new();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&gtk::Label::new(Some("The host's own label")));
        host.set_child(Some(&content));
        host.set_default_size(320, 240);

        let mut application =
            Application::new(Counter::new(()), Window::new("Embedded", Size::new(320, 200)));
        crate::LinuxPlatform::new()
            .embed(&mut application, |root| {
                root.widget().set_vexpand(true);
                content.append(root.widget());
                host.present();
                pump_until("the embedded tree to be laid out", Duration::from_secs(20), || {
                    root.widget().width() > 0 && root.widget().height() > 0
                });

                let button = find::<gtk::Button>(root.widget(), &|button| {
                    button.label().as_deref() == Some("More")
                })
                .expect("the button");
                button.emit_clicked();
                pump_for(Duration::from_millis(50));
                let label =
                    find::<gtk::Label>(root.widget(), &|label| label.text().starts_with("count:"))
                        .expect("the label");
                assert_eq!(
                    label.text(),
                    "count: 1",
                    "the embedded tree works under the host's loop"
                );
                assert!(!root.finished());
            })
            .expect("embedded");
        pump_for(Duration::from_millis(30));
        let children: Vec<gtk::Widget> =
            std::iter::successors(content.first_child(), gtk::Widget::next_sibling).collect();
        assert_eq!(children.len(), 1, "only the host's label is left");
        assert!(children[0].is::<gtk::Label>());
        drop(application);
        host.destroy();
    });
}

/// A store that takes nothing, as a full disk does.
struct Full;

impl rustnative_core::StateStore for Full {
    fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        Ok(None)
    }
    fn save(&self, _key: &str, _value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        Err(rustnative_core::ServiceError::new("the disk is full"))
    }
    fn remove(&self, _key: &str) -> Result<(), rustnative_core::ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        _key: &str,
        _change: &mut dyn FnMut(Option<&[u8]>) -> rustnative_core::StateChange,
    ) -> Result<(), rustnative_core::ServiceError> {
        Err(rustnative_core::ServiceError::new("the disk is full"))
    }
}

/// Has a persisted value it changes as it renders for the first time.
struct Keeper;

impl Component for Keeper {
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
        Node::label("kept", "")
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let value = context.persisted("value", 0_u32);
        if value.get() == 0 {
            value.set(&1);
        }
        self.view()
    }
    fn update(&mut self, _event: Event) {}
}

// The host learns that the last state was not saved (OWED, U22), and the
// guest's end is one end: closing again, and returning, do nothing more.
#[test]
fn a_host_that_closes_the_guest_learns_its_state_was_not_saved() {
    on_gtk(|| {
        let mut application = Application::with_services(
            Keeper,
            Window::new("Embedded", Size::new(320, 200)),
            Services::default().with_state_store(std::sync::Arc::new(Full)),
        );
        crate::LinuxPlatform::new()
            .embed(&mut application, |root| {
                let refused = root.close().expect_err("the store refuses");
                assert!(refused.to_string().contains("the disk is full"), "{refused}");
                assert!(root.finished());
                assert!(root.close().is_ok(), "closed once");
            })
            .expect("embedded");
    });
}

/// A store whose window placement cannot even be asked for: it is read as
/// the application starts, outside any callback's guard.
struct Broken;

impl rustnative_core::StateStore for Broken {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        assert!(!key.contains("window-placement"), "the store panicked on purpose");
        Ok(None)
    }
    fn save(&self, _key: &str, _value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        Ok(())
    }
    fn remove(&self, _key: &str) -> Result<(), rustnative_core::ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        _key: &str,
        _change: &mut dyn FnMut(Option<&[u8]>) -> rustnative_core::StateChange,
    ) -> Result<(), rustnative_core::ServiceError> {
        Err(rustnative_core::ServiceError::new("nothing here is changed in one step"))
    }
}

// U43 review B3: whoever starts an application, a panic while it starts
// leaves the thread free for the next.
#[test]
fn a_panic_while_starting_lets_the_next_application_run() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    on_gtk(|| {
        let start = |how: &str| {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let mut application = Application::with_services(
                    Counter::new(()),
                    Window::new("Stillborn", Size::new(90, 90)),
                    Services::default().with_state_store(std::sync::Arc::new(Broken)),
                );
                match how {
                    "external" => {
                        drop(crate::LinuxPlatform::new().with_external(&mut application, |_| ()));
                    }
                    "run" => drop(crate::LinuxPlatform::new().run(application)),
                    _ => {
                        // SAFETY: `application` outlives the harness, a
                        // temporary of this statement.
                        drop(unsafe { super::testing::Harness::attach(&mut application) });
                    }
                }
            }));
            assert!(outcome.is_err(), "{how}: the panic reaches the host");
            assert!(super::backend::current().is_none(), "{how}: nothing runs on the thread");
        };
        for how in ["external", "run", "harness"] {
            start(how);
            let mut next =
                Application::new(Counter::new(()), Window::new("Next", Size::new(200, 100)));
            crate::LinuxPlatform::new()
                .with_external(&mut next, |guest| assert!(!guest.finished()))
                .expect("the next application starts");
        }
    });
}

// L6-F54: what a host may do in safe code with what it is lent leaves
// nothing that reaches an application that is gone. Forgetting the `&mut`
// holds nothing; that the guest itself cannot leave the closure is
// `tests/borrow.rs`. A GTK object is
// the host's to keep, so its callbacks must find nothing to call.
#[test]
#[allow(
    forgetting_references,
    reason = "the point: a reference is all the host is lent, so forgetting it holds nothing"
)]
fn what_a_host_forgets_or_keeps_reaches_no_application_that_is_gone() {
    let titled = |title: &str| {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|window| window.title().as_deref() == Some(title))
    };
    let counter =
        |title: &str| Application::new(Counter::new(()), Window::new(title, Size::new(200, 100)));
    on_gtk(move || {
        let platform = crate::LinuxPlatform::new();
        let mut application = counter("Forgotten");
        platform
            .with_external(&mut application, |guest| {
                assert!(titled("Forgotten").is_some());
                std::mem::forget(guest);
            })
            .expect("external");
        assert!(super::backend::current().is_none(), "the thread names no application");
        drop(application);
        assert!(titled("Forgotten").is_none(), "and its window is gone");

        let mut application = counter("Kept");
        let (root, button) = platform
            .embed(&mut application, |root| {
                let kept = root.widget().clone();
                let button = find::<gtk::Button>(&kept, &|_| true).expect("the button");
                std::mem::forget(root);
                (kept, button)
            })
            .expect("embedded");
        assert!(super::backend::current().is_none(), "the thread names no application");
        drop(application);
        button.emit_clicked();
        pump_for(Duration::from_millis(50));

        // Nor does it reach the application that runs next.
        let mut next = counter("Next");
        platform
            .with_external(&mut next, |guest| {
                button.emit_clicked();
                pump_for(Duration::from_millis(50));
                assert!(!guest.finished());
                let window = titled("Next").expect("the next application's window");
                let label = find::<gtk::Label>(window.upcast_ref(), &|label| {
                    label.text().starts_with("count:")
                });
                assert_eq!(label.expect("the label").text(), "count: 0");
            })
            .expect("external");
        drop(root);
    });
}

// L6-F54: one application runs on a thread at a time. A second would have
// silenced the first, whose callbacks find the running backend by thread.
#[test]
fn a_second_application_on_the_thread_is_refused() {
    on_gtk(|| {
        let counter =
            || Application::new(Counter::new(()), Window::new("Embedded", Size::new(320, 200)));
        let (mut outer, mut inner) = (counter(), counter());
        crate::LinuxPlatform::new()
            .with_external(&mut outer, |guest| {
                let refused = crate::LinuxPlatform::new().embed(&mut inner, |_| ());
                let refused = refused.expect_err("one at a time").to_string();
                assert!(refused.contains("already running"), "{refused}");
                // `run` gives it back as it was.
                let refused = a_refused_start_leaves_it_unstarted(|application| {
                    crate::LinuxPlatform::new().run(application)
                });
                assert!(refused.to_string().contains("already running"), "{refused}");
                assert!(!guest.finished(), "the first runs on");
            })
            .expect("external");
    });
}
