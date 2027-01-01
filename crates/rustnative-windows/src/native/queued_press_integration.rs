//! Presses on a button that are in the window's queue before the first of
//! them is answered, where that answer takes the button out of the window.
//!
//! The button is a child component's, which its page goes on asking for
//! (`ComponentContext::child_with_props`) and no longer shows: the core still
//! has the component, and would answer for it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Barrier;

use rustnative_core::{
    Application, Callback, Component, ComponentContext, Event, Node, Size, Window, WindowId,
};
use windows::Win32::UI::Accessibility::{IUIAutomationInvokePattern, UIA_InvokePatternId};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, GetParent, PostMessageW, SendMessageW, WM_COMMAND, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP,
};

use super::harness::NativeHarness;
use super::input_integration::client_point;
use super::uia_integration::{client, element, with_client};

/// What happens while the first press is answered.
pub(super) type Meanwhile = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

#[derive(Clone)]
struct PayProps {
    pressed: Callback<()>,
    meanwhile: Meanwhile,
}

impl PartialEq for PayProps {
    fn eq(&self, other: &Self) -> bool {
        self.pressed == other.pressed
    }
}

/// The button.
struct Pay(PayProps);

impl Component for Pay {
    type Props = PayProps;
    type Message = ();
    fn new(props: PayProps) -> Self {
        Self(props)
    }
    fn props(&self) -> &PayProps {
        &self.0
    }
    fn set_props(&mut self, props: PayProps) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        Node::button("pay", "Pay")
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            let meanwhile = self.0.meanwhile.borrow_mut().take();
            if let Some(meanwhile) = meanwhile {
                meanwhile();
            }
            self.0.pressed.send(());
        }
    }
}

/// Pays at each press, and shows the button until then, or always.
struct Shop {
    paid: Rc<Cell<u32>>,
    keeps: bool,
    meanwhile: Meanwhile,
}

impl Component for Shop {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        unreachable!("made by hand")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("shop", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.paid.set(self.paid.get() + 1);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = PayProps { pressed: context.callback(), meanwhile: self.meanwhile.clone() };
        let pay = context.child_with_props("pay", props, Pay::new);
        let shows = self.keeps || self.paid.get() == 0;
        let paid = Node::label("paid", format!("Paid {} times", self.paid.get()));
        Node::column("shop", if shows { vec![pay, paid] } else { vec![paid] })
    }
}

pub(super) fn post(hwnd: HWND, messages: &[(u32, WPARAM, LPARAM)]) {
    for &(message, wparam, lparam) in messages {
        // SAFETY: a live window of this thread; none of these messages
        // carries a pointer.
        assert_ne!(unsafe { PostMessageW(hwnd, message, wparam, lparam) }, 0, "{message:#x}");
    }
}

/// How often a page was paid that `press` pressed the button of. The page
/// goes on showing the button, if it `keeps` it, or shows it until it was paid.
fn paid(keeps: bool, press: impl FnOnce(&mut NativeHarness, HWND, &Meanwhile)) -> u32 {
    let (paid, meanwhile) = (Rc::<Cell<u32>>::default(), Meanwhile::default());
    let shop = Shop { paid: paid.clone(), keeps, meanwhile: meanwhile.clone() };
    let mut application = Application::new(shop, Window::new("shop", Size::new(320, 200)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let button = harness.expect_control(WindowId::PRIMARY, "pay");
    press(&mut harness, button, &meanwhile);
    harness.pump();
    assert_eq!(NativeHarness::window_exists(button), keeps, "the button is there");
    paid.get()
}

/// Three presses of `press` count where the button stays, and one where the
/// first takes it out of the window.
fn counts_once(way: &str, press: impl Fn(&mut NativeHarness, HWND, &Meanwhile)) {
    assert_eq!(paid(true, &press), 3, "{way}: each gets to a button that stays");
    assert_eq!(paid(false, &press), 1, "{way}: presses on a button that went");
}

// The core alone counted all three once (found with generated pages). What
// holds here without it is that the window renders before it takes the next
// message, and looks for the button a message is about only when it is that
// message's turn.
#[test]
fn native_presses_waiting_for_a_button_that_goes_count_once() {
    let at = client_point(8, 8);
    counts_once("the mouse", |_, button, _| {
        post(button, &[(WM_LBUTTONDOWN, 1, at), (WM_LBUTTONUP, 0, at)].repeat(3));
    });
    counts_once("the space bar", |_, button, _| {
        let space = usize::from(VK_SPACE);
        post(button, &[(WM_KEYDOWN, space, 0), (WM_KEYUP, space, 0)].repeat(3));
    });
    counts_once("its own click", |_, button, _| post(button, &[(BM_CLICK, 0, 0); 3]));
    // `BN_CLICKED` is 0. The parent stays, and with it what waits for it.
    counts_once("what it tells its parent", |_, button, _| {
        // SAFETY: a live window of this thread.
        let parent = unsafe { GetParent(button) };
        post(parent, &[(WM_COMMAND, 0, button as LPARAM); 3]);
    });
    counts_once("while the first is answered", |_, button, meanwhile| {
        *meanwhile.borrow_mut() = Some(Box::new(move || {
            for _ in 0..2 {
                // SAFETY: a live window of this thread and its parent, and a
                // message without a pointer.
                unsafe { SendMessageW(GetParent(button), WM_COMMAND, 0, button as LPARAM) };
            }
        }));
        post(button, &[(BM_CLICK, 0, 0)]);
    });
}

/// Three calls of Invoke by `clients` at the same time, each of which found the
/// button before the first call.
fn call_three_times(harness: &mut NativeHarness, button: HWND, clients: usize) {
    let button = button as usize;
    with_client(harness, move |_| {
        let all = Barrier::new(clients);
        let call = || {
            client(|automation| {
                // SAFETY: plain UI Automation client calls, on an element that
                // is live when it is found.
                unsafe {
                    let invoke = element(automation, button)
                        .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                        .expect("a button's pattern");
                    all.wait();
                    for _ in 0..3 / clients {
                        // Refused where the button has gone: the count tells.
                        drop(invoke.Invoke());
                    }
                }
            });
        };
        std::thread::scope(|scope| {
            for _ in 0..clients {
                scope.spawn(call);
            }
        });
    });
}

#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_invocations_of_a_button_that_goes_count_once() {
    counts_once("one client", |harness, button, _| call_three_times(harness, button, 1));
    counts_once("three clients", |harness, button, _| call_three_times(harness, button, 3));
}
