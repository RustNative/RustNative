//! What becomes of a control as its node changes, and of the keys and the
//! pointer that are at it meanwhile, in a real window.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{
    NSButton, NSColor, NSControlSize, NSEvent, NSEventModifierFlags, NSEventType,
    NSForegroundColorAttributeName, NSScrollView, NSScroller, NSScrollerStyle, NSTextField,
    NSTextInputClient, NSView,
};
use objc2_foundation::{NSNotFound, NSPoint, NSRange, NSSize, NSString};
use rustnative_apple::run_loop;
use rustnative_apple::runtime::Toolkit as _;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole as Role, Application, ClipboardAction, ColumnStyle,
    Component, ControlState, Cursor, Event, InputInterest, KeyCode, KeyModifiers, LayoutDirection,
    LayoutStyle, Node, Overflow, Size, SizeMode, Window, WindowId, classes,
};

use super::person;
use super::reader;
use super::testing::{Harness, on_main, pump_for};
use super::window::RnWindow;

type Log = Rc<RefCell<Vec<Event>>>;

/// Shows what `view` makes of the step it is at, which a link names.
struct Steps {
    log: Log,
    step: usize,
    view: fn(usize) -> Node,
}

impl Component for Steps {
    type Props = (Log, fn(usize) -> Node);
    type Message = ();
    fn new((log, view): Self::Props) -> Self {
        Self { log, step: 0, view }
    }
    fn props(&self) -> &Self::Props {
        unreachable!("nobody gives it others")
    }
    fn set_props(&mut self, _: Self::Props) {}
    fn view(&self) -> Node {
        (self.view)(self.step)
    }
    fn update(&mut self, event: Event) {
        if let Event::DeepLink { url } = &event {
            self.step = url.parse().expect("a step");
        } else {
            self.log.borrow_mut().push(event);
        }
    }
}

struct Stage<'a> {
    harness: &'a Harness,
    log: Log,
    main: MainThreadMarker,
}

fn shown(view: fn(usize) -> Node, test: impl FnOnce(&Stage<'_>) + Send + 'static) {
    on_main(move |main| {
        let log = Log::default();
        let window = Window::new("Steps", Size::new(320, 320));
        let mut application = Application::new(Steps::new((Rc::clone(&log), view)), window);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        log.take();
        test(&Stage { harness: &harness, log, main });
    });
}

impl Stage<'_> {
    fn step(&self, step: usize) {
        let event = Event::DeepLink { url: step.to_string() };
        super::post(super::Work::Event(WindowId::PRIMARY, event));
        self.harness.pump();
    }

    fn window(&self) -> Retained<RnWindow> {
        self.harness.window(WindowId::PRIMARY).expect("a window")
    }

    fn focus(&self, key: &str) {
        let speaker = self.harness.object(WindowId::PRIMARY, key, |object| object.part.speaker());
        assert!(self.window().makeFirstResponder(speaker.as_deref().map(AsRef::as_ref)), "{key}");
        self.harness.pump();
    }

    fn press(&self, key: KeyCode, modifiers: KeyModifiers) {
        assert!(person::press(&self.window(), key, modifiers, 0));
        self.harness.pump();
    }

    /// What was told since it was asked last.
    fn told(&self) -> Vec<Event> {
        self.harness.pump();
        self.log.take()
    }

    fn face(&self, key: &str) -> Option<ControlState> {
        let state = |object: &super::HostObject| object.face().map(|face| face.state());
        self.harness.object(WindowId::PRIMARY, key, state).expect("an object")
    }

    fn mouse(&self, kind: NSEventType, view: &NSView) {
        let window = self.window();
        window.sendEvent(&person::mouse(&window, kind, person::point_in(view, [0.5, 0.5])));
        self.harness.pump();
    }
}

const COMMAND: KeyModifiers = KeyModifiers { shift: false, ctrl: false, alt: false, meta: true };

fn drawn(key: &str) -> Node {
    let size = LayoutStyle::new().width(SizeMode::Fixed(120)).height(SizeMode::Fixed(40));
    Node::column_with_layout(key, [Node::label("x", "x")], size, ColumnStyle::new())
}

fn drawn_button(key: &str) -> Node {
    let info = AccessibilityInfo::new(Role::Button).name(key).focusable(true);
    drawn(key).with_accessibility(info)
}

#[test]
fn a_control_that_gains_or_loses_its_box_stays_in_its_place() {
    fn view(step: usize) -> Node {
        let class = [classes!("opacity-50"), classes!("opacity-50 bg-green-500")];
        let parts = |key: &str, now: usize| Node::button(key, "Save").with_class(class[now]);
        Node::column(
            "root",
            [Node::label("above", "Above"), parts("gains", step % 2), parts("loses", 1 - step % 2)],
        )
        .with_class(classes!("p-8 gap-4 items-start"))
    }
    shown(view, |stage| {
        let root = stage.window().contentView().expect("a root");
        // Where the button is seen, without the shade around the system's.
        let seen = |key: &str| {
            let button = stage.harness.native::<NSButton>(key);
            let within = button.alignmentRectForFrame(button.frame());
            let around = super::parent_of(&button).expect("a container");
            let view: &NSView = &button;
            assert!((view.alphaValue() * around.alphaValue() - 0.5).abs() < 0.01, "{key}");
            around.convertRect_toView(within, Some(&root))
        };
        let (gains, loses) = (seen("gains"), seen("loses"));
        assert!(gains.origin.x >= 32.0 && gains.origin.y > 32.0, "{gains:?}");
        for step in 1..4 {
            stage.step(step);
            assert_eq!((seen("gains"), seen("loses")), (gains, loses), "at {step}");
        }
    });
}

#[test]
fn what_has_the_keyboard_or_the_mouse_wears_its_own_look() {
    fn view(_: usize) -> Node {
        let class = classes!("bg-white focus:bg-red-500 active:bg-blue-500");
        let card = drawn_button("card").with_class(class);
        Node::column(
            "root",
            [
                card,
                Node::text_input("field", "abc").with_class(class),
                Node::multiline_text("text", "abc").with_class(class),
                Node::button("plain", "Plain"),
            ],
        )
        .with_class(class)
    }
    const ALL: [&str; 4] = ["card", "field", "text", "root"];
    shown(view, |stage| {
        for key in ["card", "field", "text"] {
            stage.focus(key);
            for other in ALL {
                let wanted =
                    if other == key { ControlState::Focused } else { ControlState::Normal };
                assert_eq!(stage.face(other), Some(wanted), "{other} while {key} has it");
            }
        }
        stage.focus("plain");
        assert!(ALL.iter().all(|key| stage.face(key) == Some(ControlState::Normal)));

        let (card, word) = (stage.harness.outer("card"), stage.harness.outer("x"));
        stage.mouse(NSEventType::LeftMouseDown, &word);
        // All that the pointer presses on, as on a page.
        assert_eq!(stage.face("card"), Some(ControlState::Pressed));
        assert_eq!(stage.face("root"), Some(ControlState::Pressed));
        assert_eq!(stage.face("field"), Some(ControlState::Normal));
        stage.mouse(NSEventType::LeftMouseUp, &card);
        assert_eq!(stage.face("card"), Some(ControlState::Normal));
    });
}

/// The colour of the words on the button `key`.
fn title_colour(stage: &Stage<'_>, key: &str) -> Option<Retained<NSColor>> {
    let title = stage.harness.native::<NSButton>(key).attributedTitle();
    // SAFETY: the title has characters, nobody asks how far the colour goes,
    // and the key is the framework's constant.
    let colour: Option<Retained<AnyObject>> = unsafe {
        title.attribute_atIndex_effectiveRange(
            NSForegroundColorAttributeName,
            0,
            std::ptr::null_mut(),
        )
    };
    colour.and_then(|colour| colour.downcast().ok())
}

fn is_red(colour: &NSColor) -> bool {
    let (red, green) = (colour.redComponent(), colour.greenComponent());
    red > 0.8 && green < 0.4
}

#[test]
fn new_words_keep_their_colour_and_the_state_gives_them_another() {
    fn view(step: usize) -> Node {
        Node::column(
            "root",
            [
                Node::button("button", format!("Save {step}")).with_class(classes!("text-red-500")),
                Node::link("link", format!("Link {step}")).with_class(classes!("text-red-500")),
                Node::button("hovered", "Hover").with_class(classes!("hover:text-red-500")),
                Node::label("off", "Off")
                    .with_class(classes!("text-green-500 disabled:text-red-500"))
                    .disabled(true),
            ],
        )
    }
    shown(view, |stage| {
        for step in 0..3 {
            stage.step(step);
            for key in ["button", "link"] {
                assert!(is_red(&title_colour(stage, key).expect("a colour")), "{key} at {step}");
            }
        }
        let off = stage.harness.native::<NSTextField>("off").textColor().expect("a colour");
        assert!(is_red(&off), "{off:?}");
        let button = stage.harness.native::<NSButton>("hovered");
        assert!(button.isBordered(), "it has no box of its own");
        let natural = button.intrinsicContentSize().height;
        assert!(button.frame().size.height >= natural, "{:?}", button.frame());
        let outer = stage.harness.outer("hovered");
        let red = || title_colour(stage, "hovered").is_some_and(|colour| is_red_named(&colour));
        assert!(!red());
        let event = person::mouse(&stage.window(), NSEventType::MouseMoved, NSPoint::ZERO);
        outer.mouseEntered(&event);
        stage.harness.pump();
        assert!(red(), "the pointer is over it");
        outer.mouseExited(&event);
        stage.harness.pump();
        assert!(!red(), "it has gone");
    });
}

/// [`is_red`] of a colour that may be one of the system's names.
fn is_red_named(colour: &NSColor) -> bool {
    let space = objc2_app_kit::NSColorSpace::sRGBColorSpace();
    colour.colorUsingColorSpace(&space).is_some_and(|colour| is_red(&colour))
}

#[test]
fn a_cursor_is_shown_over_any_control() {
    fn view(_: usize) -> Node {
        let button = Node::button("button", "B").with_cursor(Cursor::Pointer);
        Node::column("root", [button, Node::label("label", "L").with_cursor(Cursor::Wait)])
    }
    shown(view, |stage| {
        for key in ["button", "label"] {
            assert!(stage.face(key).is_some(), "{key} has nobody to show it");
        }
        assert!(stage.harness.native::<NSButton>("button").isBordered());
    });
}

#[test]
fn a_mouses_scroll_bar_leaves_nothing_to_scroll_sideways() {
    fn view(_: usize) -> Node {
        let rows = (0..30).map(|row| Node::label(format!("row{row}"), format!("Row {row}")));
        let size = LayoutStyle::new().width(SizeMode::Fixed(200)).height(SizeMode::Fixed(100));
        let style = ColumnStyle::new().overflow(Overflow::Scroll);
        Node::column("root", [Node::column_with_layout("list", rows, size, style)])
    }
    shown(view, |stage| {
        let scroll = stage.harness.outer("list").downcast::<NSScrollView>().expect("it scrolls");
        for (style, direction) in [
            (NSScrollerStyle::Overlay, LayoutDirection::Ltr),
            (NSScrollerStyle::Legacy, LayoutDirection::Ltr),
            (NSScrollerStyle::Legacy, LayoutDirection::Rtl),
        ] {
            scroll.setScrollerStyle(style);
            let (size, regular) = (scroll.bounds().size, NSControlSize::Regular);
            let gutter = if style == NSScrollerStyle::Legacy {
                NSScroller::scrollerWidthForControlSize_scrollerStyle(regular, style, stage.main)
            } else {
                0.0
            };
            // As layout leaves room for the bar.
            let content = Size::new(super::view::whole(size.width - gutter), 600);
            stage.harness.with_registry(|registry| {
                let objects = &registry.windows[&WindowId::PRIMARY].renderer.objects;
                let (_, list) = objects
                    .iter()
                    .find(|(id, _)| id.local_key().as_deref() == Some("list"))
                    .expect("the list");
                list.turn(direction);
                registry.toolkit().set_content(list, content);
            });
            let shown = scroll.contentView().bounds().size;
            let content = scroll.documentView().expect("a content");
            let NSSize { width, height } = content.frame().size;
            assert!((width - shown.width).abs() < 0.01, "{style:?}: {width} in {shown:?}");
            assert!((height - 600.0).abs() < 0.01);
            assert!((shown.width - size.width + gutter).abs() < 0.01, "{style:?}: {shown:?}");
            let sideways = scroll.horizontalScroller().is_some_and(|bar| !bar.isHidden());
            assert!(!sideways, "{style:?}");
            // Layout counts from the container's right end, past the bar.
            let past = if direction.is_rtl() { gutter } else { 0.0 };
            assert!((content.bounds().origin.x - past).abs() < 0.01, "{:?}", content.bounds());
        }
    });
}

#[test]
fn the_pointer_leaves_with_the_window_and_not_with_a_part_of_it() {
    fn view(_: usize) -> Node {
        let pad = drawn("pad").with_input(InputInterest::new().pointer());
        Node::column("root", [pad, Node::button("b", "B").with_class(classes!("hover:bg-white"))])
    }
    shown(view, |stage| {
        let (window, pad) = (stage.window(), stage.harness.outer("pad"));
        stage.mouse(NSEventType::MouseMoved, &pad);
        let over = |event: &Event| matches!(event, Event::PointerEnter { .. });
        assert!(stage.told().iter().any(over));
        let event = person::mouse(&window, NSEventType::MouseMoved, NSPoint::ZERO);
        stage.harness.outer("b").mouseExited(&event);
        assert_eq!(stage.told(), [], "another part's pointer");
        let root = window.contentView().expect("a root");
        assert_eq!(root.trackingAreas().len(), 1, "the system tells it");
        root.mouseExited(&event);
        let left = |event: &Event| matches!(event, Event::PointerLeave { .. });
        assert!(stage.told().iter().any(left));
    });
}

#[test]
fn a_click_that_brings_a_window_forward_does_nothing_else() {
    fn view(_: usize) -> Node {
        let interest = InputInterest::new().pointer().gestures();
        Node::column("root", [drawn("pad").with_input(interest)])
    }
    shown(view, |stage| {
        let (window, pad) = (stage.window(), stage.harness.outer("pad"));
        window.lose_key();
        assert!(!window.isKeyWindow());
        person::click(&pad, [0.5, 0.5]);
        let acts = |event: &Event| {
            matches!(
                event,
                Event::Gesture { .. } | Event::PointerDown { .. } | Event::PointerUp { .. }
            )
        };
        let told = stage.told();
        assert!(!told.iter().any(acts), "{told:?}");
        window.appear();
        person::click(&pad, [0.5, 0.5]);
        let told = stage.told();
        assert!(told.iter().filter(|event| acts(event)).count() >= 3, "{told:?}");
    });
}

#[test]
fn a_command_key_is_told_once_and_reaches_the_clipboard() {
    fn view(_: usize) -> Node {
        let info = AccessibilityInfo::new(Role::TextInput).name("t").focusable(true);
        Node::column("root", [drawn("t").with_accessibility(info)])
    }
    shown(view, |stage| {
        let downs = |told: &[Event]| {
            told.iter().filter(|event| matches!(event, Event::KeyDown { .. })).count()
        };
        // With nothing focused the window has the key, and asks again.
        for focused in [false, true] {
            if focused {
                stage.focus("t");
            }
            stage.told();
            stage.press(KeyCode::Character('k'), COMMAND);
            let told = stage.told();
            assert_eq!(downs(&told), 1, "{told:?}");
        }
        for (key, wanted) in [
            ('c', ClipboardAction::Copy),
            ('x', ClipboardAction::Cut),
            ('v', ClipboardAction::Paste { text: None }),
        ] {
            stage.press(KeyCode::Character(key), COMMAND);
            let told = stage.told();
            assert!(
                told.iter().any(
                    |event| matches!(event, Event::Clipboard { action, .. } if *action == wanted)
                ),
                "{key}: {told:?}"
            );
            // The Edit menu asks for the same.
            let asks = match key {
                'c' => sel!(copy:),
                'x' => sel!(cut:),
                _ => sel!(paste:),
            };
            let first = stage.window().firstResponder().expect("somebody");
            // SAFETY: nobody reads the sender.
            assert!(unsafe { first.tryToPerform_with(asks, None) });
            let told = stage.told();
            assert!(
                matches!(&told[..], [Event::Clipboard { action, target: Some(_) }] if *action == wanted),
                "{key}: {told:?}"
            );
        }
    });
}

#[test]
fn enter_submits_the_number_that_was_typed() {
    fn view(_: usize) -> Node {
        Node::column("root", [Node::spinner("number", 20, 10, 50)])
    }
    shown(view, |stage| {
        stage.focus("number");
        let field = stage.harness.native::<NSTextField>("number");
        let editor = person::editor(&stage.window()).expect("an editor");
        // SAFETY: nobody reads the sender.
        unsafe { editor.selectAll(None) };
        person::types(&editor, '9');
        stage.harness.says_it_was_typed_in(&field);
        assert!(
            !stage.told().iter().any(|event| matches!(event, Event::ValueChanged { .. })),
            "9 may be on its way to 90"
        );
        stage.press(KeyCode::Enter, KeyModifiers::default());
        let told = stage.told();
        let number = told.iter().position(|it| matches!(it, Event::ValueChanged { value: 10, .. }));
        let enter =
            told.iter().position(|it| matches!(it, Event::KeyDown { key: KeyCode::Enter, .. }));
        assert!(number.is_some() && number < enter, "{told:?}");
    });
}

#[test]
fn a_key_held_past_the_end_of_a_composition_goes_on() {
    fn view(_: usize) -> Node {
        Node::column("root", [Node::text_input("field", "abcdef")])
    }
    const NOWHERE: NSRange = NSRange { location: NSNotFound.cast_unsigned(), length: 0 };
    shown(view, |stage| {
        stage.focus("field");
        let window = stage.window();
        let editor = person::editor(&window).expect("an editor");
        person::to_the_end(&editor);
        // SAFETY: a string, and a range in it.
        let marks = |text: &str, caret: usize| unsafe {
            let caret = NSRange::new(caret, 0);
            editor.setMarkedText_selectedRange_replacementRange(
                &NSString::from_str(text),
                caret,
                NOWHERE,
            );
        };
        let backspace = |kind, repeated| {
            let typed = NSString::from_str("\u{7f}");
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.5, window.windowNumber(), None, &typed, &typed, repeated, 51,
            );
            window.seated(|seat| super::events::heard(seat, &event.expect("a key")))
        };
        marks("k", 1);
        stage.told();
        assert!(!backspace(NSEventType::KeyDown, false), "the input method's");
        backspace(NSEventType::KeyUp, false);
        let told = stage.told();
        assert!(!told.iter().any(|it| matches!(it, Event::KeyUp { .. })), "{told:?}");
        assert!(!backspace(NSEventType::KeyDown, false));
        marks("", 0);
        assert!(!backspace(NSEventType::KeyDown, true), "the field deletes on");
        let told = stage.told();
        assert!(told.iter().any(|it| matches!(it, Event::KeyDown { .. })), "{told:?}");
    });
}

#[test]
fn what_runs_when_the_loop_is_idle_is_drawn_at_once() {
    fn view(_: usize) -> Node {
        Node::column("root", [Node::label("l", "x")])
    }
    shown(view, |stage| {
        let root = stage.window().contentView().expect("a root");
        root.setWantsLayer(true);
        pump_for(Duration::from_millis(300));
        let layer = root.layer().expect("a layer");
        // Once as the loop goes on with its work, which settles what the
        // window still had to draw, and once as it has none left.
        for (idle, border) in [(false, 2.0), (true, 3.0)] {
            let (committed, start) = (Rc::new(Cell::new(None)), Instant::now());
            let (done, layer) = (Rc::clone(&committed), layer.clone());
            let draws = move || {
                let done = block2::RcBlock::new(move || done.set(Some(start.elapsed())));
                let block: &block2::DynBlock<dyn Fn()> = &done;
                // SAFETY: the class method takes a block that takes nothing.
                unsafe {
                    let () =
                        objc2::msg_send![objc2::class!(CATransaction), setCompletionBlock: block];
                }
                layer.setBorderWidth(border);
            };
            if idle {
                run_loop::when_idle(stage.main, draws);
            } else {
                run_loop::defer(stage.main, draws);
            }
            // Nothing else happens in this time that would turn the loop.
            // SAFETY: the mode is the framework's constant.
            let mode = unsafe { objc2_core_foundation::kCFRunLoopDefaultMode };
            objc2_core_foundation::CFRunLoop::run_in_mode(mode, 0.6, false);
            // (At the end of it, what waits is drawn in any case.)
            let soon = committed.get().is_some_and(|after| after < Duration::from_millis(300));
            assert!(soon, "it waits for the next event: {:?}", committed.get());
        }
    });
}

#[test]
fn a_button_that_is_something_else_says_so_until_it_no_longer_is() {
    fn view(step: usize) -> Node {
        let info = AccessibilityInfo::new(Role::Button).name("It").focusable(true);
        let tab = AccessibilityInfo::new(Role::Tab).name("It").focusable(true);
        let info = match step {
            0 => tab.selected(true).expanded(true).position_in_set(2, 5),
            1 => tab.selected(false).expanded(false).position_in_set(2, 5),
            _ => info,
        };
        let button = Node::button("it", "It").with_accessibility(info.clone());
        let named = |info: AccessibilityInfo| info.name("Drawn");
        Node::column("root", [button, drawn("drawn").with_accessibility(named(info))])
    }
    shown(view, |stage| {
        for name in ["It", "Drawn"] {
            for (step, chosen) in [(0, true), (1, false)] {
                stage.step(step);
                let seen = reader::windows();
                let tab = seen.named(name).expect("the tab");
                assert_eq!(
                    (tab.role.as_str(), tab.subrole.as_str()),
                    ("AXRadioButton", "AXTabButton")
                );
                assert_eq!(tab.value, if chosen { "1" } else { "0" }, "{tab:?}");
                let facts = [
                    format!("AXExpanded={chosen}"),
                    format!("AXSelected={chosen}"),
                    "AXIndex=1".to_owned(),
                ];
                assert_eq!(tab.facts, facts, "{name}");
            }
            stage.step(2);
            let seen = reader::windows();
            let button = seen.named(name).expect("the button");
            assert_eq!((button.role.as_str(), button.subrole.as_str()), ("AXButton", ""));
            assert_eq!(button.facts, [""; 0], "{name}");
            assert_eq!(button.value, "");
        }
    });
}
