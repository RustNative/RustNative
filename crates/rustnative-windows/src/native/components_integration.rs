//! The component library on Windows (`PLAN.md` Milestone 48's "done
//! when"): an application built from `rustnative-components` and a token set
//! realizes as the system's own controls, and the roles its tokens mark
//! take the host's colors.

use std::cell::RefCell;

use rustnative_components::{
    ActionButton, ActionButtonProps, Badge, BadgeProps, ButtonVariant, Card, CardProps, Chart,
    ChartKind, ChartProps, Dialog, DialogProps, Series, TextField, TextFieldProps, Tone,
    with_roles,
};
use rustnative_core::{
    Application, Command, CommandId, Component, ComponentContext, Event, Node, Size, StyleValue,
    Theme, Window, WindowId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_ESCAPE, VK_PROCESSKEY, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, WM_KEYDOWN};

use super::harness::NativeHarness;

struct Showcase;

impl Component for Showcase {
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
        Node::column("showcase", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let field = context.child_with_props::<TextField, _>(
            "name",
            TextFieldProps { label: "Name".into(), ..TextFieldProps::default() },
            TextField::new,
        );
        let save = context.child_with_props::<ActionButton, _>(
            "save",
            ActionButtonProps {
                text: "Save".into(),
                variant: ButtonVariant::Primary,
                command: None,
            },
            ActionButton::new,
        );
        let badge = context.child_with_props::<Badge, _>(
            "new",
            BadgeProps { text: "New".into(), tone: Tone::Accent },
            Badge::new,
        );
        let card = context.child_with_props::<Card, _>(
            "card",
            CardProps { title: "Status".into(), body: vec![badge] },
            Card::new,
        );
        let chart = context.child_with_props::<Chart, _>(
            "chart",
            ChartProps {
                kind: ChartKind::Line,
                title: "Trend".into(),
                categories: vec!["A".into(), "B".into()],
                series: vec![Series::new("s", [1.0, 2.0])],
                width: 200,
                height: 120,
            },
            Chart::new,
        );
        Node::column("showcase", [field, save, card, chart])
    }
}

fn class(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 64];
    // SAFETY: a live window; the buffer's length is passed.
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

#[test]
fn native_library_components_are_host_controls_in_host_colors() {
    let mut application =
        Application::new(Showcase::new(()), Window::new("components", Size::new(600, 700)));
    application.set_theme(with_roles(Theme::default()));
    // What `run` does before the first window (`host_traits::apply`); the
    // harness leaves host traits out so other tests do not depend on the
    // machine's settings.
    application.set_host_palette(super::host_traits::palette());
    // SAFETY: `application` is declared first, so it outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let control = |key| harness.expect_control(WindowId::PRIMARY, key);

    assert_eq!(class(control("input")), "Edit", "a text field is the system's edit");
    assert_eq!(class(control("button")), "Button", "an action is the system's button");
    assert_eq!(class(control("badge")), "Static");
    assert!(harness.control(WindowId::PRIMARY, "plot").is_some(), "the chart's canvas");

    let accent = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime.with_application(|application| {
            application.theme().tokens().get("color-accent").cloned()
        })
    });
    assert_eq!(
        accent,
        Some(StyleValue::Color(super::host_traits::palette().accent)),
        "the accent role is the accent chosen in Settings"
    );
}

const DELETE: CommandId = CommandId::new("test.delete");
const KEEP: CommandId = CommandId::new("test.keep");

thread_local! {
    static HEARD: RefCell<Vec<CommandId>> = const { RefCell::new(Vec::new()) };
}

/// Asks whether to delete, and performs both answers; whether its dialog says
/// that this destroys something.
struct Asks(bool);

impl Component for Asks {
    type Props = bool;
    type Message = ();
    fn new(destructive: bool) -> Self {
        Self(destructive)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, destructive: bool) {
        self.0 = destructive;
    }
    fn view(&self) -> Node {
        Node::column("asks", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            HEARD.with(|heard| heard.borrow_mut().push(id));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(DELETE, "Delete"));
        context.command(Command::new(KEEP, "Keep"));
        let dialog = context.child_with_props::<Dialog, _>(
            "dialog",
            DialogProps {
                title: "Delete the file?".into(),
                message: "It cannot be brought back.".into(),
                confirm: (DELETE, "Delete".into()),
                cancel: (KEEP, "Keep".into()),
                destructive: self.0,
            },
            Dialog::new,
        );
        Node::column("asks", [dialog])
    }
}

// The dialog declared its cancel command for Escape's sake, and kept it from
// the component that performs it.
#[test]
fn native_dialog_buttons_and_escape_reach_the_parent() {
    let heard = || HEARD.with(|heard| std::mem::take(&mut *heard.borrow_mut()));
    let mut application =
        Application::new(Asks::new(true), Window::new("asks", Size::new(400, 300)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.click(WindowId::PRIMARY, "confirm");
    assert_eq!(heard(), [DELETE], "the confirming button");
    harness.click(WindowId::PRIMARY, "cancel");
    assert_eq!(heard(), [KEEP], "the cancelling button");
    for inside in ["confirm", "cancel"] {
        let button = harness.expect_control(WindowId::PRIMARY, inside);
        // SAFETY: a live control of this thread.
        unsafe { SetFocus(button) };
        harness.pump();
        harness.press_key(WindowId::PRIMARY, u32::from(VK_ESCAPE));
        assert_eq!(heard(), [KEEP], "Escape on `{inside}`");
        // Windows gives the application this key for each one the input method
        // takes, as the Escape that ends a composition.
        harness.press_key(WindowId::PRIMARY, u32::from(VK_PROCESSKEY));
        assert!(heard().is_empty(), "a key of the input method's");
    }
}

// Review of the components, 9: Enter confirmed no dialog, and pressed no button
// that had the focus either, as the system's own dialogs have it do both.
#[test]
fn native_enter_confirms_a_dialog_once_for_each_press() {
    let heard = || HEARD.with(|heard| std::mem::take(&mut *heard.borrow_mut()));
    for (destructive, inside, runs) in [
        (false, None, Some(DELETE)),
        (true, None, None),
        (false, Some("cancel"), Some(KEEP)),
        (true, Some("confirm"), Some(DELETE)),
    ] {
        let window = Window::new("asks", Size::new(400, 300));
        let mut application = Application::new(Asks::new(destructive), window);
        // SAFETY: `application` is declared first, so it outlives the harness.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let top = harness.hwnd(WindowId::PRIMARY);
        let focus = inside.map_or(top, |key| harness.expect_control(WindowId::PRIMARY, key));
        // SAFETY: a live window of this thread.
        unsafe { SetFocus(focus) };
        harness.pump();
        let case = format!("destructive: {destructive}, the focus in {inside:?}");
        // Bit 30: the key was down before, as when it opened the dialog.
        harness.post(top, WM_KEYDOWN, usize::from(VK_RETURN), 1 << 30);
        harness.pump();
        assert!(heard().is_empty(), "held down, {case}");
        // The Enter that ends a composition.
        harness.press_key(WindowId::PRIMARY, u32::from(VK_PROCESSKEY));
        assert!(heard().is_empty(), "the input method's, {case}");
        harness.press_key(WindowId::PRIMARY, u32::from(VK_RETURN));
        assert_eq!(heard(), Vec::from_iter(runs), "{case}");
    }
}
