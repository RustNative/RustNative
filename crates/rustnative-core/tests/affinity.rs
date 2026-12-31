//! Thread affinity, proven by the compiler: every type that holds the
//! declarative tree is `!Send`, so it cannot be moved off the thread that
//! owns it. `assert_not_send::<_, T>()` only compiles when `T` is `!Send` —
//! for a `Send` type both `NotSend` impls apply and the marker is ambiguous
//! — so this file failing to build is the test failing.

use rustnative_core::{
    Application, ComponentContext, ComponentTree, LocalPool, NativeHandle, TaskScope, UiThread,
    Unchecked,
};

/// Every type has it with `()`, one that is `Send` with `u8` too: then the
/// marker cannot be inferred, which is the error wanted.
trait NotSend<Marker> {}
impl<T: ?Sized> NotSend<()> for T {}
impl<T: ?Sized + Send> NotSend<u8> for T {}

fn assert_not_send<M, T: ?Sized + NotSend<M>>() {}

#[test]
fn tree_holding_types_cannot_cross_threads() {
    assert_not_send::<_, Application>();
    assert_not_send::<_, ComponentTree>();
    assert_not_send::<_, ComponentContext<'static, ()>>();
    assert_not_send::<_, TaskScope>();
    assert_not_send::<_, LocalPool>();
    assert_not_send::<_, UiThread>();
    assert_not_send::<_, NativeHandle<Unchecked>>();
}

struct Probe;

impl rustnative_core::Component for Probe {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> rustnative_core::Node {
        rustnative_core::Node::column("root", [])
    }
    fn update(&mut self, _event: rustnative_core::Event) {}
}

/// Review Focus 5 / Appendix-1 D3: the proof is issued by the application,
/// for the thread it was built on (`UiThread::claim` is crate-private; the
/// compile-fail case `claim_is_private` in rustnative-conformance holds
/// that).
#[test]
fn the_application_issues_the_proof_for_the_thread_it_was_built_on() {
    let application = Application::new(
        Probe,
        rustnative_core::Window::new("affinity", rustnative_core::Size::new(10, 10)),
    );

    assert_eq!(application.ui_thread().id(), std::thread::current().id());
}
