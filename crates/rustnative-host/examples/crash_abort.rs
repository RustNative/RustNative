//! `crash_abort <where>` turns crash capture on and panics: on the `main`
//! thread, on another `thread`, on two at once (`twice`), in a `callback` the
//! framework calls, or in a component's `task`. `tests/crash_abort.rs` builds
//! it with `panic = "abort"`, where no panic is caught, and reads the report.
//!
//! It exits with 2 when a panic was caught or capture is off.

use rustnative_core::{Component, ComponentContext, ComponentTree, Event, Node};
use rustnative_host::{AppIdentity, install_crash_capture};

/// Spawns, on its first render, a task that panics.
struct Doomed {
    spawned: bool,
}

impl Component for Doomed {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { spawned: false }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        Node::label("doomed", "doomed")
    }

    fn update(&mut self, _: Event) {}

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !std::mem::replace(&mut self.spawned, true) {
            context.spawn_local(async { fail("task") });
        }
        self.view()
    }
}

#[expect(clippy::panic, reason = "what the program is for")]
fn fail(place: &str) {
    panic!("on purpose, in {place}");
}

fn main() -> Result<(), rustnative_host::InvalidAppId> {
    let place = std::env::args().nth(1).unwrap_or_default();
    let app = AppIdentity::new("dev.rustnative.crash-abort", "Crash")?;
    if install_crash_capture(&app, "1.2.3") {
        match place.as_str() {
            "main" => fail("main"),
            "thread" => drop(std::thread::spawn(|| fail("thread")).join()),
            "twice" => {
                let both = std::sync::Barrier::new(2);
                let at_once = || {
                    both.wait();
                    fail("twice");
                };
                std::thread::scope(|scope| {
                    scope.spawn(at_once);
                    scope.spawn(at_once);
                });
            }
            "callback" => drop(rustnative_core::panic::catch(true, || fail("callback"))),
            "task" => {
                ComponentTree::new(Doomed::new(())).pump_tasks();
            }
            _ => {}
        }
    }
    std::process::exit(2);
}
