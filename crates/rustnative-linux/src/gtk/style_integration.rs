//! Controls, styling, and host traits on real GTK widgets (Phase 2).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gtk::glib;
use gtk::prelude::*;
use rustnative_conformance::host_keys::{Feed, HostKeys};
use rustnative_core::{
    Application, CalendarDate, ColorScheme, ColumnStyle, Component, Contrast, Control, Event,
    Idioms, ImageData, LayoutDirection, LayoutStyle, Locale, MotionPreference, Node, NodeId,
    Overflow, Platform as _, Scalar, Size, SizeClasses, SizeMode, Typography, VisualStyle, Window,
    WindowId, keys,
};

use super::atspi_reader::{Answer, Request};
use super::callbacks::callback;
use super::rendering::secret::text_of;
use super::testing::{Harness, on_gtk};
use crate::desktop::fake_bus::{FakeService, Object};

type Log = Rc<RefCell<Vec<Event>>>;

/// Every control kind, each rendering the state its last event reported.
struct Controls {
    log: Log,
    checked: bool,
    radio: usize,
    on: bool,
    slider: i64,
    select: Option<usize>,
    list: Option<usize>,
    date: CalendarDate,
    spinner: i64,
    text: String,
}

impl Component for Controls {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self {
            log,
            checked: false,
            radio: 0,
            on: false,
            slider: 10,
            select: Some(0),
            list: None,
            date: CalendarDate::new(2026, 9, 29).unwrap_or_default(),
            spinner: 3,
            text: "one".to_owned(),
        }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let image = ImageData::rgba(2, 2, vec![255_u8; 16], false).expect("a 2×2 image");
        Node::column(
            "root",
            [
                Node::control(
                    "check",
                    Control::Checkbox { label: "Check".into(), checked: self.checked },
                ),
                Node::control(
                    "radio-a",
                    Control::Radio { label: "A".into(), selected: self.radio == 0 },
                ),
                Node::control(
                    "radio-b",
                    Control::Radio { label: "B".into(), selected: self.radio == 1 },
                ),
                Node::control("toggle", Control::Toggle { label: "Toggle".into(), on: self.on }),
                Node::control("slider", Control::Slider { value: self.slider, min: 0, max: 100 }),
                Node::control("progress", Control::Progress { percent: Some(40) }),
                Node::control(
                    "select",
                    Control::Select {
                        options: vec!["One".into(), "Two".into()],
                        selected: self.select,
                    },
                ),
                Node::control(
                    "list",
                    Control::ListBox {
                        items: vec!["x".into(), "y".into(), "z".into()],
                        selected: self.list,
                    },
                ),
                Node::control("date", Control::DatePicker { date: self.date }),
                Node::control("spinner", Control::Spinner { value: self.spinner, min: 0, max: 9 }),
                Node::control("separator", Control::Separator),
                Node::control("link", Control::Link { text: "More".into() }),
                Node::control("notes", Control::MultilineText { value: self.text.clone() }),
                Node::control("picture", Control::Image { image }),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        self.log.borrow_mut().push(event.clone());
        let key = |target: NodeId| target.local_key().unwrap_or_default();
        match event {
            Event::Toggled { target, on } => match key(target).as_str() {
                "check" => self.checked = on,
                "radio-a" if on => self.radio = 0,
                "radio-b" if on => self.radio = 1,
                "toggle" => self.on = on,
                _ => {}
            },
            Event::ValueChanged { target, value } => match key(target).as_str() {
                "slider" => self.slider = value,
                "spinner" => self.spinner = value,
                _ => {}
            },
            Event::SelectionChanged { target, index } => match key(target).as_str() {
                "select" => self.select = index,
                "list" => self.list = index,
                _ => {}
            },
            Event::DateChanged { date, .. } => self.date = date,
            Event::TextChanged { value, .. } => self.text = value,
            _ => {}
        }
    }
}

/// The control events `key` reported (focus moving onto it is not one).
fn events_of(log: &Log, key: &str) -> Vec<Event> {
    log.borrow()
        .iter()
        .filter(|event| event.target() == Some(NodeId::from_key(key)))
        .filter(|event| !matches!(event, Event::FocusGained { .. } | Event::FocusLost { .. }))
        .cloned()
        .collect()
}

/// Every control of [`Controls`], and the widget it is.
const KINDS: [(&str, &str); 14] = [
    ("check", "GtkCheckButton"),
    ("radio-a", "GtkCheckButton"),
    ("radio-b", "GtkCheckButton"),
    ("toggle", "GtkBox"),
    ("slider", "GtkScale"),
    ("progress", "GtkProgressBar"),
    ("select", "GtkDropDown"),
    ("list", "GtkListBox"),
    ("date", "GtkMenuButton"),
    ("spinner", "GtkSpinButton"),
    ("separator", "GtkSeparator"),
    ("link", "GtkButton"),
    ("notes", "GtkScrolledWindow"),
    ("picture", "GtkPicture"),
];

#[test]
fn every_control_kind_is_its_gtk_widget_and_reports_once() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application = Application::new(
            Controls::new(log.clone()),
            Window::new("Controls", Size::new(420, 900)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        for (key, type_name) in KINDS {
            assert_eq!(harness.expect(key).type_().name(), type_name, "{key}");
        }
        assert_eq!(harness.expect("link").accessible_role(), gtk::AccessibleRole::Link);

        harness.expect_as::<gtk::CheckButton>("check").set_active(true);
        harness.pump();
        assert_eq!(
            events_of(&log, "check"),
            vec![Event::Toggled { target: NodeId::from_key("check"), on: true }]
        );

        // Radios share a GTK group, and only the choice is reported.
        harness.expect_as::<gtk::CheckButton>("radio-b").set_active(true);
        harness.pump();
        assert_eq!(events_of(&log, "radio-a"), Vec::<Event>::new());
        assert_eq!(
            events_of(&log, "radio-b"),
            vec![Event::Toggled { target: NodeId::from_key("radio-b"), on: true }]
        );
        assert!(!harness.expect_as::<gtk::CheckButton>("radio-a").is_active());

        let switch =
            harness.expect("toggle").first_child().and_downcast::<gtk::Switch>().expect("a switch");
        switch.set_active(true);
        harness.pump();
        assert_eq!(events_of(&log, "toggle").len(), 1);

        harness.expect_as::<gtk::Scale>("slider").set_value(55.0);
        harness.pump();
        assert_eq!(
            events_of(&log, "slider"),
            vec![Event::ValueChanged { target: NodeId::from_key("slider"), value: 55 }]
        );

        harness.expect_as::<gtk::DropDown>("select").set_selected(1);
        harness.pump();
        assert_eq!(
            events_of(&log, "select"),
            vec![Event::SelectionChanged { target: NodeId::from_key("select"), index: Some(1) }]
        );

        let list = harness.expect_as::<gtk::ListBox>("list");
        list.select_row(list.row_at_index(2).as_ref());
        harness.pump();
        assert_eq!(
            events_of(&log, "list"),
            vec![Event::SelectionChanged { target: NodeId::from_key("list"), index: Some(2) }]
        );

        harness.expect_as::<gtk::SpinButton>("spinner").set_value(7.0);
        harness.pump();
        assert_eq!(
            events_of(&log, "spinner"),
            vec![Event::ValueChanged { target: NodeId::from_key("spinner"), value: 7 }]
        );

        let calendar = harness
            .expect_as::<gtk::MenuButton>("date")
            .popover()
            .and_then(|popover| popover.child())
            .and_downcast::<gtk::Calendar>()
            .expect("a calendar");
        calendar.select_day(&glib::DateTime::from_local(2027, 1, 2, 0, 0, 0.0).expect("a date"));
        harness.pump();
        let expected = CalendarDate::new(2027, 1, 2).expect("a date");
        assert_eq!(
            events_of(&log, "date"),
            vec![Event::DateChanged { target: NodeId::from_key("date"), date: expected }]
        );
        assert_eq!(
            harness.expect_as::<gtk::MenuButton>("date").label().as_deref(),
            Some("2027-01-02")
        );

        let view = harness
            .expect_as::<gtk::ScrolledWindow>("notes")
            .child()
            .and_downcast::<gtk::TextView>()
            .expect("a text view");
        view.buffer().set_text("two");
        harness.pump();
        assert_eq!(
            events_of(&log, "notes"),
            vec![Event::TextChanged { target: NodeId::from_key("notes"), value: "two".into() }]
        );

        assert!(harness.expect_as::<gtk::Picture>("picture").paintable().is_some());
        let progress = harness.expect_as::<gtk::ProgressBar>("progress");
        assert!((progress.fraction() - 0.4).abs() < 1e-9);
    });
}

/// Every control, and what changes from step to step, in a page that reads
/// as told; `apart` in it always reads from the left.
struct Reading {
    controls: Controls,
    step: usize,
}

impl Reading {
    /// Which way the page reads, how many options `many` has, and the day.
    /// The last two make parts anew and turn nothing.
    const STEPS: [(LayoutDirection, usize, u8); 5] = [
        (LayoutDirection::Rtl, 3, 1),
        (LayoutDirection::Ltr, 3, 1),
        (LayoutDirection::Rtl, 3, 1),
        (LayoutDirection::Rtl, 3, 2),
        (LayoutDirection::Rtl, 300, 2),
    ];
}

impl Component for Reading {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { controls: Controls::new(log), step: 0 }
    }
    fn props(&self) -> &Log {
        self.controls.props()
    }
    fn set_props(&mut self, log: Log) {
        self.controls.set_props(log);
    }
    fn view(&self) -> Node {
        let (direction, options, day) = Self::STEPS[self.step];
        let select = |key: &str| {
            let options = (0..options).map(|n| format!("Option {n}")).collect();
            Node::control(key, Control::Select { options, selected: Some(0) })
        };
        let date = CalendarDate::new(2026, 10, day).expect("a date");
        // Another control with each step: its widget is made anew.
        let changing = if self.step.is_multiple_of(2) {
            Control::Spinner { value: 1, min: 0, max: 9 }
        } else {
            Control::Toggle { label: "On".into(), on: false }
        };
        let left = LayoutStyle::new().direction(LayoutDirection::Ltr);
        let page =
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill).direction(direction);
        let children = [
            Node::button("next", "Next"),
            self.controls.view(),
            Node::text_input("field", "Text"),
            Node::text_input("secret", "Text").masked(true),
            Node::tab_bar("tabs", ["One", "Two"], 0, LayoutStyle::new()),
            Node::label("label", "Text"),
            select("many"),
            Node::control("day", Control::DatePicker { date }),
            Node::control("changing", changing),
            Node::column_with_layout("apart", [select("left")], left, ColumnStyle::new()),
        ];
        let style = ColumnStyle::new().overflow(Overflow::Scroll);
        Node::column_with_layout("page", children, page, style)
    }
    fn update(&mut self, event: Event) {
        if event == (Event::Click { target: NodeId::from_key("next") }) {
            self.step += 1;
        }
    }
}

/// `widget`, and all it is made of.
fn parts(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let children = std::iter::successors(widget.first_child(), gtk::Widget::next_sibling);
    std::iter::once(widget.clone()).chain(children.flat_map(|child| parts(&child))).collect()
}

/// The first part of `widget` that is a `W`.
fn part<W: IsA<gtk::Widget>>(widget: &gtk::Widget) -> W {
    let found = parts(widget).into_iter().find_map(|part| part.downcast::<W>().ok());
    found.unwrap_or_else(|| panic!("a {} has such a part", widget.type_().name()))
}

/// The options `select` lists, once it lists `option`.
fn listed(select: &gtk::Widget, option: &str) {
    super::testing::pump_until(option, std::time::Duration::from_secs(10), || {
        parts(part::<gtk::ListView>(select).upcast_ref())
            .iter()
            .filter_map(|part| part.downcast_ref::<gtk::Label>())
            .any(|label| label.text() == option)
    });
}

/// GTK hands a direction on to no child: the text of a field, the rows a
/// drop-down lists, a switch beside its label read from the left whichever
/// way the control read (U51c on U20c, for controls whose text wraps).
#[test]
fn every_part_of_every_control_reads_as_the_control_does() {
    on_gtk(|| {
        let mut application = Application::new(
            Reading::new(Rc::default()),
            Window::new("Reading", Size::new(420, 900)),
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let others =
            ["next", "field", "secret", "tabs", "label", "many", "day", "changing"].into_iter();
        let keys: Vec<&str> = KINDS.iter().map(|(key, _)| *key).chain(others).collect();
        let check = |step: usize| {
            let (direction, ..) = Reading::STEPS[step];
            let as_told = |key: &str, rtl: bool| {
                for part in parts(&harness.expect(key)) {
                    let reads = part.direction() == gtk::TextDirection::Rtl;
                    assert_eq!(reads, rtl, "a {} of {key}, step {step}", part.type_().name());
                }
            };
            for key in &keys {
                as_told(key, direction.is_rtl());
            }
            as_told("left", false);
            // Down to the content of the page, and no further.
            let page = harness.expect_as::<gtk::ScrolledWindow>("page");
            for part in [page.hscrollbar(), page.vscrollbar(), page.child().expect("a viewport")] {
                assert_eq!(part.direction(), page.direction(), "step {step}");
            }
        };
        for step in 0..Reading::STEPS.len() {
            if step > 0 {
                harness.click("next");
            }
            check(step);
            // The rows are made when they are to show.
            for key in ["many", "left"] {
                let select = harness.expect(key);
                let popover = part::<gtk::Popover>(&select);
                popover.set_autohide(false);
                popover.popup();
                listed(&select, "Option 2");
                check(step);
                let list = part::<gtk::ListView>(&select);
                let options = Reading::STEPS[step].1;
                // The list is as long as its options once it is laid out.
                super::testing::wait_frames(&select, 2);
                let down = list.vadjustment().expect("a list that scrolls");
                down.set_value(down.upper());
                listed(&select, &format!("Option {}", options - 1));
                check(step);
                popover.popdown();
            }
        }
    });
}

/// Set in the child below.
const MORE_OPTIONS: &str = "RUSTNATIVE_TEST_MORE_OPTIONS";

/// Only does something as the child of the test below: lists the options of
/// `many`, and again once there are more of them than fit.
#[test]
fn child_lists_more_options_than_it_had() {
    if std::env::var_os(MORE_OPTIONS).is_none() {
        return;
    }
    on_gtk(|| {
        let window = Window::new("More options", Size::new(420, 900));
        let mut application = Application::new(Reading::new(Rc::default()), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        for steps in [0, Reading::STEPS.len() - 1] {
            for _ in 0..steps {
                harness.click("next");
            }
            let select = harness.expect("many");
            let popover = part::<gtk::Popover>(&select);
            popover.set_autohide(false);
            popover.popup();
            listed(&select, "Option 2");
            super::testing::wait_frames(&select, 2);
            popover.popdown();
        }
    });
}

// Found in U51c, on its first run here: asking a row for its parent as it was
// bound freed it, and GTK went on with it until it aborted. In a process of
// its own, which such a fault ends.
#[test]
fn a_drop_down_keeps_its_rows_when_its_options_grow() {
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    child
        .args(["gtk::style_integration::child_lists_more_options_than_it_had", "--exact"])
        .arg("--nocapture")
        .env(MORE_OPTIONS, "1");
    let output = super::testing::alone_on_the_display(child);
    let [said, complained] =
        [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes));
    assert!(
        output.status.success() && said.contains("1 passed") && !complained.contains("CRITICAL"),
        "{}\n{said}\n{}",
        output.status,
        complained.lines().take(20).collect::<Vec<_>>().join("\n")
    );
}

/// A fake Settings portal answering `values` (shared, so a test can change
/// them and then announce the change).
fn settings_portal(values: Arc<Mutex<Vec<(String, String, glib::Variant)>>>) -> FakeService {
    let xml = r#"<node><interface name="org.freedesktop.portal.Settings">
        <method name="ReadOne"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
        <method name="Read"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
        <signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal>
        </interface></node>"#;
    FakeService::start(
        "org.freedesktop.portal.Desktop",
        vec![Object {
            path: "/org/freedesktop/portal/desktop".into(),
            xml: xml.into(),
            handler: Arc::new(move |_, parameters| {
                let (namespace, key) =
                    parameters.get::<(String, String)>().ok_or("bad arguments")?;
                let values = values.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let (_, _, value) = values
                    .iter()
                    .find(|(n, k, _)| *n == namespace && *k == key)
                    .ok_or_else(|| format!("{namespace}.{key} not found"))?;
                Ok(glib::Variant::tuple_from_iter([glib::Variant::from_variant(value)]))
            }),
        }],
    )
}

struct Scheme;

impl Component for Scheme {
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
        Node::column("root", [Node::label("title", "Scheme"), Node::button("go", "Go")])
    }
    fn update(&mut self, _: Event) {}
}

#[test]
fn the_desktops_scheme_and_text_scale_reach_the_environment_and_follow_changes() {
    on_gtk(|| {
        let values = Arc::new(Mutex::new(vec![
            (
                "org.freedesktop.appearance".to_owned(),
                "color-scheme".to_owned(),
                1_u32.to_variant(),
            ),
            (
                "org.gnome.desktop.interface".to_owned(),
                "text-scaling-factor".to_owned(),
                1.25_f64.to_variant(),
            ),
        ]));
        let portal = settings_portal(Arc::clone(&values));
        let mut application =
            Application::new(Scheme::new(()), Window::new("Scheme", Size::new(240, 120)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let scheme = |harness: &Harness| {
            harness.with_registry(|registry| {
                registry.with_application(|application| {
                    application.environment_for(WindowId::PRIMARY, &keys::COLOR_SCHEME)
                })
            })
        };
        assert_eq!(scheme(&harness), ColorScheme::Dark);
        let settings = gtk::Settings::default().expect("GTK settings");
        assert!(
            settings.is_gtk_application_prefer_dark_theme(),
            "GTK's own widgets follow the portal"
        );
        let text_scale = harness.with_registry(|registry| {
            registry.with_application(|application| {
                application.environment_for(WindowId::PRIMARY, &keys::TEXT_SCALE).get()
            })
        });
        assert!((text_scale - 1.25).abs() < f32::EPSILON);
        // What went over the wire: the portal's own method, on its own path.
        let reads = portal.calls_to("ReadOne");
        assert!(reads.iter().all(|call| call.path == "/org/freedesktop/portal/desktop"));
        assert!(reads.iter().any(|call| {
            call.parameters.get::<(String, String)>()
                == Some(("org.freedesktop.appearance".to_owned(), "color-scheme".to_owned()))
        }));
        // GTK reads the portal for its own settings too; everything anyone
        // asked of it was a read.
        assert!(portal.calls().iter().all(|call| call.method.starts_with("Read")));

        let button = harness.expect("go");
        values.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[0].2 = 2_u32.to_variant();
        portal.emit(
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "SettingChanged",
            (
                "org.freedesktop.appearance",
                "color-scheme",
                glib::Variant::from_variant(&2_u32.to_variant()),
            )
                .to_variant(),
        );
        super::testing::pump_until("the scheme change", std::time::Duration::from_secs(3), || {
            harness.pump();
            scheme(&harness) == ColorScheme::Light
        });
        assert!(!settings.is_gtk_application_prefer_dark_theme());
        assert_eq!(harness.expect("go"), button, "the same widget, restyled");
        drop(harness);
        drop(portal);
        settings.set_gtk_application_prefer_dark_theme(false);
    });
}

/// The window's thread waited for the portal, a second at most, each time a
/// setting of the desktop's changed.
#[test]
fn a_portal_that_hangs_over_a_change_holds_up_no_window() {
    on_gtk(|| {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let hangs = Arc::new(AtomicBool::new(false));
        let says = Arc::new(AtomicU32::new(2));
        let (held, said) = (Arc::clone(&hangs), Arc::clone(&says));
        let xml = r#"<node><interface name="org.freedesktop.portal.Settings">
            <method name="ReadOne"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
            <signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal>
            </interface></node>"#;
        let mut portal = FakeService::start(
            "org.freedesktop.portal.Desktop",
            vec![Object {
                path: "/org/freedesktop/portal/desktop".into(),
                xml: xml.into(),
                handler: Arc::new(move |_, _| {
                    let scheme = said.load(Ordering::SeqCst);
                    if held.load(Ordering::SeqCst) {
                        crate::desktop::fake_bus::hold();
                    }
                    let value = glib::Variant::from_variant(&scheme.to_variant());
                    Ok(glib::Variant::tuple_from_iter([value]))
                }),
            }],
        );
        let mut application =
            Application::new(Scheme::new(()), Window::new("Scheme", Size::new(240, 120)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let asked = portal.calls_to("ReadOne").len();
        hangs.store(true, Ordering::SeqCst);
        let change = || {
            portal.emit(
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
                "SettingChanged",
                (
                    "org.freedesktop.appearance",
                    "color-scheme",
                    glib::Variant::from_variant(&1_u32.to_variant()),
                )
                    .to_variant(),
            );
        };
        change();
        // No turn of the main loop is long while the portal says nothing.
        let context = glib::MainContext::default();
        let mut longest = std::time::Duration::ZERO;
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_millis(400) {
            let turn = std::time::Instant::now();
            if !context.iteration(false) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            longest = longest.max(turn.elapsed());
        }
        assert!(portal.calls_to("ReadOne").len() > asked, "it was asked");
        assert!(longest < std::time::Duration::from_millis(250), "{longest:?}");
        // What it answers now is what it said before this change: it is asked
        // again.
        says.store(1, Ordering::SeqCst);
        change();
        super::testing::pump_for(std::time::Duration::from_millis(50));
        portal.release();
        super::testing::pump_until("the scheme", std::time::Duration::from_secs(5), || {
            harness.pump();
            harness.with_registry(|registry| {
                registry.with_application(|application| {
                    application.environment_for(WindowId::PRIMARY, &keys::COLOR_SCHEME)
                })
            }) == ColorScheme::Dark
        });
    });
}

/// GNOME takes a dark scheme back with 0, "no preference", never with 2, and
/// the toolkit's own answer to that was the dark written into it before; a
/// high contrast that ended left its theme behind.
#[test]
fn a_desktop_that_has_no_preference_any_more_is_followed_back() {
    on_gtk(|| {
        let setting = |key: &str, value: u32| {
            ("org.freedesktop.appearance".to_owned(), key.to_owned(), value.to_variant())
        };
        let values = Arc::new(Mutex::new(vec![setting("color-scheme", 1), setting("contrast", 1)]));
        let portal = settings_portal(Arc::clone(&values));
        let settings = gtk::Settings::default().expect("GTK settings");
        let own = settings.gtk_theme_name();
        assert!(!settings.is_gtk_application_prefer_dark_theme(), "light before the run");
        let mut application =
            Application::new(Scheme::new(()), Window::new("Scheme", Size::new(240, 120)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let seen = || {
            harness.with_registry(|registry| {
                registry.with_application(|application| {
                    let of = WindowId::PRIMARY;
                    (
                        application.environment_for(of, &keys::COLOR_SCHEME),
                        application.environment_for(of, &keys::CONTRAST),
                    )
                })
            })
        };
        let say = |scheme: u32, contrast: u32| {
            *values.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                vec![setting("color-scheme", scheme), setting("contrast", contrast)];
            for (key, value) in [("color-scheme", scheme), ("contrast", contrast)] {
                let value = glib::Variant::from_variant(&value.to_variant());
                portal.emit(
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                    "SettingChanged",
                    ("org.freedesktop.appearance", key, value).to_variant(),
                );
            }
        };
        let becomes = |wanted: (ColorScheme, Contrast)| {
            super::testing::pump_until("the change", std::time::Duration::from_secs(5), || {
                harness.pump();
                seen() == wanted
            });
        };
        let theme = || settings.gtk_theme_name().map(|name| name.to_string());
        assert_eq!(seen(), (ColorScheme::Dark, Contrast::High));
        assert_eq!(theme().as_deref(), Some("Default-hc-dark"));

        say(0, 1);
        becomes((ColorScheme::Light, Contrast::High));
        assert_eq!(theme().as_deref(), Some("Default-hc"), "its light variant");
        assert!(!settings.is_gtk_application_prefer_dark_theme());

        say(1, 0);
        becomes((ColorScheme::Dark, Contrast::Standard));
        assert_eq!(settings.gtk_theme_name(), own, "the desktop's own theme again");

        say(0, 0);
        becomes((ColorScheme::Light, Contrast::Standard));
        say(1, 1);
        becomes((ColorScheme::Dark, Contrast::High));
        drop(harness);
        assert!(!settings.is_gtk_application_prefer_dark_theme(), "given back with the run");
        assert_eq!(settings.gtk_theme_name(), own);
        drop(portal);
    });
}

struct Written;

impl Component for Written {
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
        let font = Typography { family: "sans-serif".to_owned(), size: 20, weight: 400 };
        let declared = VisualStyle::new().typography(font);
        Node::column(
            "root",
            [Node::label("label", "Written").with_style(declared), Node::button("below", "Below")],
        )
    }
    fn update(&mut self, _: Event) {}
}

// L4-F8: the shared suites cannot change the text scale.
#[test]
fn a_declared_font_grows_with_the_text_scale_and_the_layout_follows() {
    on_gtk(|| {
        let mut application =
            Application::new(Written::new(()), Window::new("Written", Size::new(240, 160)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        // The font's height in pixels, the label's, and the button's top.
        let measured = |harness: &Harness| {
            let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
            let label = harness.expect("label").downcast::<gtk::Label>().expect("a label");
            let context = label.pango_context();
            let font = context.font_description().expect("a font");
            assert!(font.is_size_absolute(), "given in pixels");
            let bounds = |widget: &gtk::Widget| widget.compute_bounds(&window).expect("placed");
            let below = bounds(&harness.expect("below"));
            (font.size() / gtk::pango::SCALE, bounds(label.upcast_ref()).height(), below.y())
        };
        super::testing::wait_frames(&harness.expect("label"), 2);
        let before = measured(&harness);
        assert_eq!(before.0, 20, "the declared font");
        harness.with_registry(|registry| {
            registry.with_application(|application| {
                application.set_environment(&keys::TEXT_SCALE, Scalar::new(1.5));
            });
            registry.render(WindowId::PRIMARY).expect("rendered");
        });
        super::testing::wait_frames(&harness.expect("label"), 2);
        let after = measured(&harness);
        assert_eq!(after.0, 30, "one and a half times the declared font");
        assert!(after.1 > before.1 && after.2 > before.2, "{before:?}, then {after:?}");
    });
}

/// Who feeds each key in a window of this backend's.
const FEEDS: [(&str, Feed); 15] = [
    (keys::LOCALE.name(), Feed::Host),
    (keys::LAYOUT_DIRECTION.name(), Feed::Host),
    (keys::TEXT_SCALE.name(), Feed::Host),
    (keys::SIZE_CLASS.name(), Feed::Host),
    (keys::COLOR_SCHEME.name(), Feed::Host),
    (keys::REDUCED_MOTION.name(), Feed::Host),
    (keys::CONTRAST.name(), Feed::Host),
    (keys::POSTURE.name(), Feed::Nothing("a desktop window has no hinge")),
    (keys::SAFE_AREA.name(), Feed::Nothing("a desktop window has no insets")),
    (
        keys::WINDOW_MODE.name(),
        Feed::Nothing("not read: GDK says that a window is tiled, not its share of the display"),
    ),
    (keys::WINDOW_WIDTH.name(), Feed::Host),
    (keys::POINTER.name(), Feed::Nothing("not read: a tablet used by touch alone says fine")),
    // Once, before the first window: what changes later is not told (OWED.md).
    (keys::CAPABILITIES.name(), Feed::Host),
    (keys::KEY_NAMES.name(), Feed::Nothing("the machine the code runs on, which is its default")),
    (keys::IDIOMS.name(), Feed::Host),
];

// Task 3.6 step 2: through the platform's own entry, so that what `run` does
// before the first window is part of it.
#[test]
fn every_trait_the_desktop_feeds_arrives_in_a_real_window() {
    on_gtk(|| {
        /// Puts back what the traits change in this process's GTK.
        struct Restore(gtk::Settings, bool, bool, Option<glib::GString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::desktop::locale::STATED.set(None);
                self.0.set_gtk_application_prefer_dark_theme(self.1);
                self.0.set_gtk_enable_animations(self.2);
                self.0.set_gtk_theme_name(self.3.as_deref());
            }
        }
        const APPEARANCE: &str = "org.freedesktop.appearance";
        const GNOME: &str = "org.gnome.desktop.interface";
        let stated = |scheme: u32, contrast: u32, motion: u32, scale: f64| {
            vec![
                (APPEARANCE.to_owned(), "color-scheme".to_owned(), scheme.to_variant()),
                (APPEARANCE.to_owned(), "contrast".to_owned(), contrast.to_variant()),
                (APPEARANCE.to_owned(), "reduced-motion".to_owned(), motion.to_variant()),
                (GNOME.to_owned(), "text-scaling-factor".to_owned(), scale.to_variant()),
            ]
        };
        super::app::init().expect("GTK starts");
        let settings = gtk::Settings::default().expect("GTK settings");
        let _restore = Restore(
            settings.clone(),
            settings.is_gtk_application_prefer_dark_theme(),
            settings.is_gtk_enable_animations(),
            settings.gtk_theme_name(),
        );
        let values = Arc::new(Mutex::new(stated(1, 1, 1, 1.5)));
        let portal = settings_portal(Arc::clone(&values));
        crate::desktop::locale::STATED.set(Some("ar_EG.UTF-8".to_owned()));

        let mut seen = HostKeys::new("linux", &FEEDS);
        let platform = crate::LinuxPlatform::new();
        // Wide and flat: neither class is the default one.
        let mut application =
            Application::new(seen.root(), Window::new("Host keys", Size::new(900, 400)));
        platform
            .with_external(&mut application, |guest| {
                // In the first window from the start.
                seen.arrived(&keys::COLOR_SCHEME, &ColorScheme::Dark);
                seen.arrived(&keys::TEXT_SCALE, &Scalar::new(1.5));
                seen.arrived(&keys::CONTRAST, &Contrast::High);
                seen.arrived(&keys::REDUCED_MOTION, &MotionPreference::Reduced);
                seen.arrived(&keys::LOCALE, &Locale::new("ar-EG"));
                seen.arrived(&keys::LAYOUT_DIRECTION, &LayoutDirection::Rtl);
                seen.arrived(&keys::IDIOMS, &Idioms::gnome());
                seen.arrived(&keys::CAPABILITIES, &platform.capabilities());

                // The size GTK gave the window's content.
                let (width, height) = shown_size();
                let limit = std::time::Duration::from_secs(20);
                super::testing::pump_until("the window's size", limit, || {
                    seen.last(keys::WINDOW_WIDTH.name()) == Some(width.to_string())
                });
                seen.arrived(&keys::WINDOW_WIDTH, &width);
                seen.arrived(&keys::SIZE_CLASS, &SizeClasses::of(width, height));

                // Changed while it is open; the portal names one key, and
                // all are read again.
                *values.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    stated(2, 0, 0, 1.25);
                portal.emit(
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                    "SettingChanged",
                    (APPEARANCE, "color-scheme", glib::Variant::from_variant(&2_u32.to_variant()))
                        .to_variant(),
                );
                super::testing::pump_until("the changed traits", limit, || {
                    seen.last(keys::COLOR_SCHEME.name())
                        == Some(format!("{:?}", ColorScheme::Light))
                });
                seen.arrived(&keys::COLOR_SCHEME, &ColorScheme::Light);
                seen.arrived(&keys::TEXT_SCALE, &Scalar::new(1.25));
                seen.arrived(&keys::CONTRAST, &Contrast::Standard);
                seen.arrived(&keys::REDUCED_MOTION, &MotionPreference::Full);
                assert!(guest.take_error().is_none());
            })
            .expect("the window opens");
        seen.finish();
    });
}

/// The size of the content of the one window shown, once GTK allocated it.
fn shown_size() -> (u32, u32) {
    let content = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .filter(gtk::prelude::WidgetExt::is_mapped)
            .find(|window| window.title().as_deref() == Some("Host keys"))
            .and_then(|window| window.child())
            .map(|child| (child.width(), child.height()))
            .filter(|(width, height)| *width > 0 && *height > 0)
    };
    let limit = std::time::Duration::from_secs(20);
    super::testing::pump_until("the window to be allocated", limit, || content().is_some());
    let (width, height) = content().expect("it was allocated");
    (u32::try_from(width).unwrap_or(0), u32::try_from(height).unwrap_or(0))
}

/// A styled box and a translucent label.
struct Styled;

impl Component for Styled {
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
        use rustnative_core::{Color, ColumnStyle, LayoutStyle, SizeMode, VisualStyle};
        let fixed = LayoutStyle::new().width(SizeMode::Fixed(100)).height(SizeMode::Fixed(60));
        Node::column(
            "root",
            [
                Node::column_with_layout("box", [], fixed, ColumnStyle::new()).with_style(
                    VisualStyle::new()
                        .background(Color::rgb(200, 30, 30))
                        .border(Color::rgb(0, 0, 255))
                        .border_radius(20),
                ),
                Node::label("faint", "Faint").with_opacity(0.5),
            ],
        )
    }
    fn update(&mut self, _: Event) {}
}

/// The widget as GTK paints it, as RGBA rows.
fn pixels(widget: &gtk::Widget) -> (usize, usize, Vec<u8>) {
    let (width, height) = (widget.width().max(1), widget.height().max(1));
    let paintable = gtk::WidgetPaintable::new(Some(widget));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
    let node = snapshot.to_node().expect("the widget draws something");
    let renderer = widget.native().expect("in a window").renderer().expect("a renderer");
    // All of it: without a frame the texture is only what was drawn on.
    #[allow(clippy::cast_precision_loss, reason = "a window's size")]
    let frame = gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
    let texture = renderer.render_texture(&node, Some(&frame));
    let (width, height) = (
        usize::try_from(texture.width()).unwrap_or(0),
        usize::try_from(texture.height()).unwrap_or(0),
    );
    let mut bytes = vec![0_u8; width * height * 4];
    let mut downloader = gtk::gdk::TextureDownloader::new(&texture);
    downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
    let (data, stride) = downloader.download_bytes();
    for row in 0..height {
        let start = row * stride;
        bytes[row * width * 4..(row + 1) * width * 4]
            .copy_from_slice(&data[start..start + width * 4]);
    }
    (width, height, bytes)
}

#[test]
fn the_linux_capability_table_is_what_gtk_paints() {
    on_gtk(|| {
        let mut application =
            Application::new(Styled::new(()), Window::new("Styled", Size::new(240, 160)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let styled = harness.expect("box");
        super::testing::pump_until(
            "the box's allocation",
            std::time::Duration::from_secs(2),
            || styled.width() > 0,
        );
        let (width, height, bytes) = pixels(&styled);
        let at = |x: usize, y: usize| {
            let offset = (y * width + x) * 4;
            (bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3])
        };
        assert_eq!(at(width / 2, height / 2), (200, 30, 30, 255), "background");
        let (_, _, blue, _) = at(width / 2, 0);
        assert!(blue > 200, "a blue border along the top edge: {:?}", at(width / 2, 0));
        let (_, _, _, corner_alpha) = at(0, 0);
        assert!(corner_alpha < 64, "a rounded corner leaves its corner unpainted: {:?}", at(0, 0));
        let faint = harness.expect("faint").opacity();
        // GTK keeps a widget's opacity as an 8-bit alpha.
        assert!((faint - 0.5).abs() <= 1.0 / 255.0, "opacity: {faint}");
        assert_eq!(
            rustnative_core::Platform::style_capabilities(&crate::LinuxPlatform::new()).backend,
            "Linux"
        );
    });
}

/// One node for each row of the style table the painted box above does not
/// show.
struct Table;

impl Component for Table {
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
        use rustnative_core::{
            Color, ColumnStyle, LayoutStyle, Overflow, SizeMode, Typography, VisualStyle, classes,
        };
        let fixed = LayoutStyle::new().width(SizeMode::Fixed(100)).height(SizeMode::Fixed(40));
        let open = ColumnStyle::new().overflow(Overflow::Visible);
        Node::column(
            "root",
            [
                Node::label("title", "Title").with_style(
                    VisualStyle::new().foreground(Color::rgb(10, 120, 200)).typography(
                        Typography { family: "monospace".to_owned(), size: 22, weight: 700 },
                    ),
                ),
                Node::column_with_layout("card", [], fixed, ColumnStyle::new())
                    .with_class(classes!("bg-white shadow-lg")),
                Node::column_with_layout("open", [], fixed, open),
                Node::label("gone", "Gone").hidden(true),
            ],
        )
        .with_class(classes!("bg-white p-8"))
    }
    fn update(&mut self, _: Event) {}
}

// Plan 6.2: every row the table answers, read back from GTK. The match has
// no wildcard, so a new property does not compile until it is read here.
#[test]
fn every_row_of_the_style_table_is_read_back_from_gtk() {
    use rustnative_core::{StyleProperty as P, StyleSupport};
    on_gtk(|| {
        let mut application =
            Application::new(Table::new(()), Window::new("Table", Size::new(320, 320)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let title = harness.expect("title");
        let font = title.pango_context().font_description().expect("the title's font");
        let placed = harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY].renderer.placed_rects().clone()
        });
        let card = placed[&NodeId::from_key("card")];
        for (property, support) in rustnative_style::LINUX.rows() {
            assert!(!matches!(support, StyleSupport::Unavailable(_)), "{property}: {support:?}");
            match property {
                P::Foreground => {
                    let color = title.color();
                    assert!((color.green() - 120.0 / 255.0).abs() < 0.01, "{color}");
                }
                P::FontFamily => {
                    assert!(font.family().is_some_and(|family| family.starts_with("monospace")));
                }
                P::FontSize => {
                    assert!(font.is_size_absolute());
                    assert_eq!(font.size(), 22 * gtk::pango::SCALE);
                }
                P::FontWeight => assert_eq!(font.weight(), gtk::pango::Weight::Bold),
                // Below the card, where only its shadow darkens the page.
                P::Shadow => {
                    let root = harness.expect("root");
                    let (width, _, bytes) = pixels(&root);
                    let origin = gtk::graphene::Point::new(50.0, 43.0);
                    let below =
                        harness.expect("card").compute_point(&root, &origin).expect("one tree");
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "a pixel inside the window"
                    )]
                    let (x, y) = (below.x() as usize, below.y() as usize);
                    // The page's white is the window's to paint.
                    let at = (y * width + x) * 4;
                    let (red, alpha) = (u32::from(bytes[at]), u32::from(bytes[at + 3]));
                    let shown = 255 - (255 - red) * alpha / 255;
                    assert!(shown < 253, "a shadow below the card: {red} at {alpha}");
                }
                P::Overflow => {
                    assert_eq!(harness.expect("open").overflow(), gtk::Overflow::Visible);
                    assert_eq!(harness.expect("card").overflow(), gtk::Overflow::Hidden);
                }
                P::Display => assert!(!harness.expect("gone").is_visible()),
                // `the_linux_capability_table_is_what_gtk_paints`.
                P::Background | P::BorderColor | P::BorderRadius | P::Opacity => {}
                // The layout engine's (its own suites), which this backend
                // realizes by placing each widget where it says.
                P::PaddingTop
                | P::PaddingEnd
                | P::PaddingBottom
                | P::PaddingStart
                | P::MarginTop
                | P::MarginEnd
                | P::MarginBottom
                | P::MarginStart
                | P::Width
                | P::Height
                | P::MinWidth
                | P::MinHeight
                | P::MaxWidth
                | P::MaxHeight
                | P::Gap
                | P::AlignItems
                | P::AlignSelf => assert_eq!((card.width, card.height), (100, 40)),
                _ => panic!("{property} is new: say what shows it here"),
            }
        }
    });
}

/// A padded label beside a plain one.
struct Badges;

impl Component for Badges {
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
        Node::row(
            "root",
            [
                Node::label("badge", "Badge"),
                Node::label("padded", "Badge").with_style(
                    rustnative_core::VisualStyle::default().padding(rustnative_core::EdgeInsets {
                        top: 2,
                        end: 4,
                        bottom: 2,
                        start: 12,
                    }),
                ),
            ],
        )
    }
    fn update(&mut self, _: Event) {}
}

#[test]
fn a_labels_padding_insets_its_text_and_widens_it() {
    on_gtk(|| {
        let mut application = Application::new(Badges, Window::new("Badges", Size::new(360, 120)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let placed = harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY].renderer.placed_rects().clone()
        });
        let (plain, padded) =
            (placed[&NodeId::from_key("badge")], placed[&NodeId::from_key("padded")]);
        assert_eq!(padded.width, plain.width + 16, "the box reserves the padding");
        let padding = |key: &str| {
            #[allow(deprecated, reason = "GTK's own reading of the computed padding")]
            let border = harness.expect(key).style_context().padding();
            (border.left(), border.right())
        };
        assert_eq!(padding("badge"), (0, 0), "a plain label keeps its own");
        assert_eq!(padding("padded"), (12, 4), "the text is inset at its start");

        harness.with_registry(|registry| {
            registry.with_application(|application| {
                application.set_locale(rustnative_core::Locale::new("ar-EG"));
            });
            registry.render(WindowId::PRIMARY).expect("re-render after the locale change");
        });
        harness.pump();
        assert_eq!(padding("padded"), (4, 12), "right to left, the start is the right");
    });
}

/// One label, for measuring in the desktop's font.
struct Caption;

impl Component for Caption {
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
        Node::column("root", [Node::label("caption", "Measured in the desktop font")])
    }
    fn update(&mut self, _event: Event) {}
}

/// A new desktop font changes every measurement, so both caches start
/// over: the measurer's revision advances (which the layout cache sees, so
/// the window is laid out again), and the window is rendered again.
#[test]
fn a_font_change_measures_and_lays_the_window_out_again() {
    on_gtk(|| {
        let mut application =
            Application::new(Caption::new(()), Window::new("Caption", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let revision = || {
            harness.with_registry(|registry| {
                registry.windows[&WindowId::PRIMARY].renderer.measurer_revision()
            })
        };
        let settings = gtk::Settings::default().expect("a display");
        let previous = settings.gtk_font_name();
        let before = revision();
        let caption = harness.expect("caption");
        let height = caption.height();
        assert!(height > 0);
        settings.set_gtk_font_name(Some("Serif 40"));
        super::testing::pump_until(
            "the measurements made in the old font forgotten",
            std::time::Duration::from_secs(5),
            || {
                harness.pump();
                revision() > before
            },
        );
        // That the revision grew does not say what was measured.
        super::testing::pump_until(
            "the caption laid out in the new font",
            std::time::Duration::from_secs(5),
            || caption.height() > height,
        );
        settings.set_gtk_font_name(previous.as_deref());
        harness.settle();
    });
}

/// A field that hides what is typed until it is asked to show it, another
/// that does the opposite, and a progress bar that does not know how far it
/// is.
struct Secret {
    masked: bool,
    secret: String,
}

impl Component for Secret {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { masked: true, secret: "hunter2".to_owned() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::text_input("secret", self.secret.clone()).masked(self.masked),
                Node::text_input("open", "in clear").masked(!self.masked),
                Node::button("show", "Show"),
                Node::control("busy", Control::Progress { percent: None }),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.masked = !self.masked,
            Event::TextChanged { target, value } if target == NodeId::from_key("secret") => {
                self.secret = value;
            }
            _ => {}
        }
    }
}

/// What a screen reader is answered: every accessible's role and text, by the
/// Text interface, in the window titled `title`.
fn texts(title: &str) -> Vec<(String, Option<(String, i32)>)> {
    let window = super::atspi_reader::window(title);
    let mut found = Vec::new();
    let mut waiting = vec![window];
    while let Some(accessible) = waiting.pop() {
        let (bus, path) = (accessible.bus.clone(), accessible.path.clone());
        let Answer::Text(text) = super::atspi_reader::ask(Request::Text { bus, path }) else {
            unreachable!("a text request answers a text")
        };
        found.push((accessible.role.clone(), text));
        waiting.extend(accessible.children);
    }
    found
}

// L6-F28, U43 review B1: read from the bus by another client, as Orca does:
// the Text interface, and the events of what is typed.
#[test]
fn a_masked_field_is_drawn_and_told_as_marks() {
    on_gtk(|| {
        let mut application =
            Application::new(Secret::new(()), Window::new("Masked field", Size::new(240, 200)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let entry = harness.expect_as::<gtk::PasswordEntry>("secret");
        let text = text_of(&entry).expect("the text inside");
        assert!(!text.is_visible(), "GTK draws marks");
        assert_eq!(text.input_purpose(), gtk::InputPurpose::Password);

        // GTK tells the marks it draws, which are the font's; the field has ours.
        let drawn = |count: usize| text.invisible_char().to_string().repeat(count);
        let told = texts("Masked field");
        let password: Vec<_> = told.iter().filter(|(role, _)| role == "password text").collect();
        assert_eq!(password, [&("password text".to_owned(), Some((drawn(7), 7)))], "{told:?}");
        // The reader reads: the field in clear is there.
        assert!(told.iter().any(|(_, text)| *text == Some(("in clear".into(), 8))), "{told:?}");
        assert!(!format!("{told:?}").contains("hunter2"), "{told:?}");

        // Typed as GTK types: into the text inside, at the caret.
        let open = text_of(&harness.expect_as::<gtk::Entry>("open")).expect("the text inside");
        let heard = super::atspi_reader::listen("TextChanged", || {
            EditableExt::insert_text(&text, "Q", &mut 2);
            text.delete_text(0, 1);
            EditableExt::insert_text(&open, "Z", &mut 0);
        });
        assert!(heard.iter().any(|event| event.contains('Z')), "the listener hears: {heard:?}");
        assert!(heard.iter().any(|event| event.contains(&drawn(1))), "{heard:?}");
        assert!(!heard.iter().any(|event| event.contains(['Q', 'h'])), "{heard:?}");

        // Shown, it is the same field, with what was typed.
        harness.click("show");
        assert_eq!(harness.expect_as::<gtk::PasswordEntry>("secret"), entry, "the same field");
        assert!(text.is_visible());
        assert_eq!(entry.text(), "uQnter2", "the component had the characters");
        harness.click("show");
        assert!(!text.is_visible());
        assert_eq!(entry.text(), "\u{2022}".repeat(7));
    });
}

// U43 review B1: a field that becomes a masked one is another widget.
#[test]
fn a_field_masked_while_typed_in_keeps_the_keyboard_and_the_caret() {
    on_gtk(|| {
        let mut application =
            Application::new(Secret::new(()), Window::new("Masked later", Size::new(240, 200)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let open = harness.expect_as::<gtk::Entry>("open");
        open.grab_focus();
        open.select_region(2, 4);
        harness.click("show");
        let masked = harness.expect_as::<gtk::PasswordEntry>("open");
        let text = text_of(&masked).expect("the text inside");
        assert_eq!(masked.text(), "\u{2022}".repeat(8));
        let focus = masked.root().and_then(|root| RootExt::focus(&root));
        assert_eq!(focus, Some(text.clone().upcast()));
        assert_eq!(text.selection_bounds(), Some((2, 4)));
    });
}

// L6-F43
#[test]
fn an_unknown_progress_moves_without_a_render_and_stands_still_without_animations() {
    on_gtk(|| {
        let mut application =
            Application::new(Secret::new(()), Window::new("Busy", Size::new(240, 160)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let bar = harness.expect("busy");
        // How many places the block is at over a second.
        let places = || {
            let block = bar
                .last_child()
                .and_then(|trough| trough.first_child())
                .expect("a trough with its block");
            let seen = std::cell::RefCell::new(std::collections::BTreeSet::new());
            let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while std::time::Instant::now() < until {
                super::testing::pump_for(std::time::Duration::from_millis(50));
                if let Some(bounds) = block.compute_bounds(&bar) {
                    #[allow(clippy::cast_possible_truncation, reason = "a pixel in the window")]
                    seen.borrow_mut().insert(bounds.x() as i32);
                }
            }
            seen.into_inner().len()
        };
        let settings = gtk::Settings::default().expect("GTK settings");
        assert!(settings.is_gtk_enable_animations(), "the session animates");
        assert!(places() >= 3, "it moves by itself");
        settings.set_gtk_enable_animations(false);
        // GTK finishes the step it was drawing.
        super::testing::pump_for(std::time::Duration::from_millis(500));
        let still = places();
        // U43 review B6: and it costs no frames, which GTK's own animation
        // of a pulsing bar would.
        let clock = bar.frame_clock().expect("a shown bar has a frame clock");
        let frames = std::rc::Rc::new(std::cell::Cell::new(0_u32));
        let counted = std::rc::Rc::clone(&frames);
        let counting =
            clock.connect_after_paint(callback!("test frame counter", None, || (), move |_| {
                counted.set(counted.get() + 1);
            }));
        super::testing::pump_for(std::time::Duration::from_secs(1));
        clock.disconnect(counting);
        settings.set_gtk_enable_animations(true);
        assert!(still <= 1, "{still} places without animations");
        assert!(frames.get() < 5, "{} frames in a second for a still bar", frames.get());
        assert!(places() >= 3, "it moves again");
    });
}
