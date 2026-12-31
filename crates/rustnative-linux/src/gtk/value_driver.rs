//! What a person, or a client of AT-SPI, does to a control with a value, for
//! the shared suites (`guarantees`): with real keys and a real pointer on the
//! private X server, in the popover a control opens too.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use rustnative_conformance::host::Unsupported;
use rustnative_core::{Control, NodeId, TreeNode, WindowId};

use super::atspi_reader::{self, Accessible, Answer, Request};
use super::guarantees::{LinuxDriver, xdotool};
use super::rendering::secret;
use super::testing::{pump_for, pump_until};

const SOON: Duration = Duration::from_secs(5);

/// Everything in `widget`, itself first.
fn within(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![widget.clone()];
    let mut at = 0;
    while let Some(widget) = all.get(at).cloned() {
        all.extend(std::iter::successors(widget.first_child(), WidgetExt::next_sibling));
        at += 1;
    }
    all
}

/// Which other item than `selected` a person chooses.
fn another(selected: Option<usize>) -> usize {
    usize::from(selected == Some(0))
}

fn calendar(button: &gtk::MenuButton) -> (gtk::Popover, gtk::Calendar) {
    let popover = button.popover().expect("a popover");
    let calendar = popover.child().and_downcast().expect("a calendar");
    (popover, calendar)
}

impl LinuxDriver<'_> {
    /// The node `key` as the component rendered it last.
    pub(super) fn node(&self, key: &str) -> TreeNode {
        self.harness.with_registry(|registry| {
            let snapshot = &registry.windows[&WindowId::PRIMARY].renderer.snapshot;
            snapshot.get(NodeId::from_key(key)).unwrap_or_else(|| panic!("no `{key}`")).clone()
        })
    }

    /// What has the keyboard in the control `key`.
    fn typed_into(&self, key: &str) -> gtk::Widget {
        let widget = self.harness.expect(key);
        if let Some(field) = widget.dynamic_cast_ref::<gtk::Editable>() {
            return secret::text_of(field).expect("a text inside").upcast();
        }
        if let Some(list) = widget.downcast_ref::<gtk::ListBox>() {
            return list.selected_row().or_else(|| list.row_at_index(0)).expect("a row").upcast();
        }
        if let Some(scrolled) = widget.downcast_ref::<gtk::ScrolledWindow>() {
            return scrolled.child().expect("its text");
        }
        widget.first_child().filter(ObjectExt::is::<gtk::Switch>).unwrap_or(widget)
    }

    /// Gives `key` the keyboard, a text with its caret at the end.
    pub(super) fn caret_in(&self, key: &str) -> gtk::Widget {
        self.keyboard_to_window();
        let widget = self.typed_into(key);
        if let Some(text) = widget.downcast_ref::<gtk::Text>() {
            text.grab_focus_without_selecting();
            text.set_position(-1);
        } else {
            widget.grab_focus();
        }
        if let Some(view) = widget.downcast_ref::<gtk::TextView>() {
            let buffer = view.buffer();
            buffer.place_cursor(&buffer.end_iter());
        }
        self.settle();
        widget
    }

    /// GTK's switch slides for a tenth of a second and is switched then.
    fn slid(&self) {
        pump_for(Duration::from_millis(300));
        self.settle();
    }

    fn keys(&self, keys: &[&str]) {
        for key in keys {
            xdotool(&["key", key]);
            self.settle();
        }
    }

    pub(super) fn by_keys(&self, key: &str) -> Result<(), Unsupported> {
        let control = self.node(key).control;
        let widget = self.caret_in(key);
        let next = |up: bool, keys: [&'static str; 2]| keys[usize::from(up)];
        match control {
            None | Some(Control::MultilineText { .. }) => self.keys(&["c"]),
            Some(Control::Checkbox { .. } | Control::Radio { .. }) => self.keys(&["space"]),
            Some(Control::Toggle { .. }) => {
                self.keys(&["space"]);
                self.slid();
            }
            Some(Control::Slider { value, min, .. }) => {
                self.keys(&[next(value == min, ["Left", "Right"])]);
            }
            Some(Control::Spinner { value, min, .. }) => {
                self.keys(&[next(value == min, ["Down", "Up"])]);
            }
            Some(Control::ListBox { selected, .. }) => {
                self.keys(&[next(another(selected) == 0, ["Down", "Up"])]);
            }
            Some(Control::Select { selected, .. }) => {
                self.keys(&["space"]);
                self.rows(&widget);
                self.keys(&[next(another(selected) == 0, ["Down", "Up"]), "Return"]);
            }
            Some(Control::DatePicker { .. }) => {
                self.keys(&["space"]);
                let button = widget.downcast::<gtk::MenuButton>().expect("a menu button");
                let (popover, calendar) = calendar(&button);
                pump_until("the calendar", SOON, || calendar.is_mapped());
                // (A person gets to its days by Tab.)
                calendar.grab_focus();
                self.settle();
                // Another day.
                self.keys(&["Right", "space"]);
                popover.popdown();
                self.settle();
            }
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    /// Opens the list of the drop-down `key`.
    pub(super) fn opens_list(&self, key: &str) {
        let widget = self.caret_in(key);
        self.keys(&["space"]);
        self.rows(&widget);
    }

    /// Whether the list of the drop-down `key` is open.
    pub(super) fn shows_list(&self, key: &str) -> bool {
        let all = within(&self.harness.expect(key));
        all.iter().any(|widget| widget.is::<gtk::Popover>() && widget.is_mapped())
    }

    /// The rows of the open drop-down list `widget`.
    fn rows(&self, widget: &gtk::Widget) -> Vec<gtk::Widget> {
        let rows = || {
            let all = within(widget);
            let row = |widget: &gtk::Widget| {
                widget.type_().name() == "GtkListItemWidget" && widget.is_mapped()
            };
            // The button shows the chosen one in a list of its own.
            let list = all
                .iter()
                .filter(|widget| widget.is::<gtk::ListView>())
                .find(|list| list.native().is_some_and(|native| native.is::<gtk::Popover>()));
            list.map_or_else(Vec::new, |list| within(list).into_iter().filter(row).collect())
        };
        pump_until("the open list", SOON, || !rows().is_empty());
        self.settle();
        rows()
    }

    /// Clicks `widget` at these parts of its width and height, in whichever
    /// window it is.
    pub(super) fn click_at(&self, widget: &impl IsA<gtk::Widget>, [across, down]: [f32; 2]) {
        let widget = widget.as_ref();
        let native = widget.native().expect("a window around it");
        let surface = native.surface().and_downcast::<gdk4_x11::X11Surface>();
        let xid = surface.expect("an X11 surface (the private X server)").xid().to_string();
        #[expect(clippy::cast_precision_loss, reason = "a widget's size")]
        let (width, height) = (widget.width() as f32, widget.height() as f32);
        let at = gtk::graphene::Point::new(width * across, height * down);
        let at = widget.compute_point(&native, &at).expect("it is in there");
        let (left, top) = native.surface_transform();
        #[expect(clippy::cast_possible_truncation, reason = "a pixel inside the window")]
        let pixel = |at: f32, margin: f64| ((f64::from(at) + margin).round() as i32).to_string();
        xdotool(&["mousemove", "--window", &xid, &pixel(at.x(), left), &pixel(at.y(), top)]);
        self.settle();
        xdotool(&["click", "1"]);
        self.settle();
    }

    pub(super) fn by_pointer(&self, key: &str) -> Result<(), Unsupported> {
        let widget = self.harness.expect(key);
        let middle = [0.5, 0.5];
        self.window().present();
        match self.node(key).control {
            Some(Control::Checkbox { .. } | Control::Radio { .. }) => {
                self.click_at(&widget.first_child().expect("its mark"), middle);
            }
            Some(Control::Toggle { .. }) => {
                self.click_at(&self.typed_into(key), middle);
                self.slid();
            }
            Some(Control::Slider { value, min, .. }) => {
                self.click_at(&widget, [if value > min { 0.1 } else { 0.9 }, 0.5]);
            }
            Some(Control::Spinner { value, min, .. }) => {
                let class = if value > min { "down" } else { "up" };
                let button = within(&widget).into_iter().find(|child| child.has_css_class(class));
                self.click_at(&button.expect("its button"), middle);
            }
            Some(Control::ListBox { selected, .. }) => {
                let list = widget.downcast::<gtk::ListBox>().expect("a list");
                let row = list.row_at_index(i32::try_from(another(selected)).unwrap_or(0));
                self.click_at(&row.expect("a row"), middle);
            }
            Some(Control::Select { selected, .. }) => {
                self.click_at(&widget, middle);
                let rows = self.rows(&widget);
                self.click_at(&rows[another(selected)], middle);
            }
            Some(Control::DatePicker { date }) => {
                self.click_at(&widget, middle);
                let button = widget.downcast::<gtk::MenuButton>().expect("a menu button");
                let (popover, calendar) = calendar(&button);
                pump_until("the calendar", SOON, || calendar.is_mapped());
                self.settle();
                let day = within(calendar.upcast_ref()).into_iter().find(|child| {
                    let label = child.downcast_ref::<gtk::Label>();
                    child.has_css_class("day-number")
                        && !child.has_css_class("other-month")
                        && label.is_some_and(|label| label.text() != date.day().to_string())
                });
                self.click_at(&day.expect("another day"), middle);
                popover.popdown();
                self.settle();
            }
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    /// Has GTK's own input method compose `preedit` in `key`, whose keyboard
    /// it has, and commit `commit`; what the field showed meanwhile.
    pub(super) fn composed(&self, key: &str, preedit: &str, commit: &str) -> Vec<String> {
        let composed = self.composes(key, preedit, commit);
        xdotool(&["key", "Return"]);
        self.settle();
        composed
    }

    /// The same up to the key that commits, which is still to be pressed.
    ///
    /// By a compose file: its first key is one no text has and that needs no
    /// other held (xdotool holds Alt for F9), and Return commits, as with a
    /// real one.
    pub(super) fn composes(&self, key: &str, preedit: &str, commit: &str) -> Vec<String> {
        let letters = preedit.chars().map(|letter| letter.to_string()).collect::<Vec<_>>();
        let keys = [&["Pause".to_owned()], &letters[..], &["Return".to_owned()]].concat();
        let sequence = keys.iter().map(|key| format!("<{key}>")).collect::<Vec<_>>().join(" ");
        // By a name for each, always the same: GTK reads one of a name once in
        // a process, and keeps what it read in the user's cache.
        let name =
            (keys.concat() + commit).escape_unicode().to_string().replace(['\\', '{', '}'], "");
        let file = gtk::glib::user_runtime_dir().join(format!("rustnative-test-compose-{name}"));
        std::fs::write(&file, format!("{sequence} : \"{commit}\"\n")).expect("a compose file");
        gtk::IMContextSimple::new().add_compose_file(file.to_str().expect("a path in UTF-8"));

        let widget = self.typed_into(key);
        let composed = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&composed);
        let simple = Some("gtk-im-context-simple");
        let handler = if let Some(text) = widget.downcast_ref::<gtk::Text>() {
            text.set_im_module(simple);
            text.connect_preedit_changed(crate::gtk::callbacks::callback!(
                "test preedit",
                None,
                || (),
                move |_, preedit| seen.borrow_mut().push(preedit.to_owned())
            ))
        } else {
            let view = widget.downcast_ref::<gtk::TextView>().expect("a text");
            view.set_im_module(simple);
            view.connect_preedit_changed(crate::gtk::callbacks::callback!(
                "test preedit",
                None,
                || (),
                move |_, preedit| seen.borrow_mut().push(preedit.to_owned())
            ))
        };
        self.caret_in(key);
        let mut typed = vec!["key"];
        typed.extend(keys[..keys.len() - 1].iter().map(String::as_str));
        xdotool(&typed);
        self.settle();
        widget.disconnect(handler);
        composed.take()
    }

    /// The accessible of the control `key`, which is its name too.
    fn accessible(&self, key: &str) -> Accessible {
        let title = self.window().title().map(|title| title.to_string()).unwrap_or_default();
        let tree = atspi_reader::window(&title);
        tree.named(key).unwrap_or_else(|| panic!("no accessible `{key}`")).clone()
    }

    /// Through AT-SPI, from another connection, by what the control offers
    /// there to change it.
    pub(super) fn by_a_client(&self, key: &str) -> Result<(), Unsupported> {
        let node = self.node(key);
        let Accessible { bus, path, .. } = self.accessible(key);
        #[expect(clippy::cast_precision_loss, reason = "a small number")]
        let number =
            |value: i64, min: i64| (if value > min { value - 1 } else { value + 1 }) as f64;
        let request = match &node.control {
            None => {
                let text = format!("{}c", node.text.clone().unwrap_or_default());
                Request::SetText { bus, path, text }
            }
            Some(Control::MultilineText { value }) => {
                Request::SetText { bus, path, text: format!("{value}c") }
            }
            Some(Control::Slider { value, min, .. } | Control::Spinner { value, min, .. }) => {
                Request::SetValue { bus, path, value: number(*value, *min) }
            }
            Some(Control::ListBox { selected, .. }) => {
                let index = i32::try_from(another(*selected)).unwrap_or(0);
                Request::SelectChild { bus, path, index }
            }
            Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => {
                let asked = Request::Actions { bus: bus.clone(), path: path.clone() };
                let Answer::Actions(actions) = atspi_reader::ask(asked) else {
                    unreachable!("an actions request answers actions")
                };
                let changes = ["click", "toggle", "activate"];
                // One of an action group is called `group.name`.
                let index = actions.iter().position(|action| {
                    let name = action.rsplit('.').next().unwrap_or_default();
                    changes.contains(&name.to_ascii_lowercase().as_str())
                });
                let Some(index) = index else {
                    eprintln!("`{key}` offers a client these actions: {actions:?}");
                    return Err(Unsupported);
                };
                Request::DoAction { bus, path, index: i32::try_from(index).unwrap_or(0) }
            }
            _ => return Err(Unsupported),
        };
        let done = match atspi_reader::ask(request) {
            Answer::Done(done) => Some(done),
            Answer::Offered(done) => done,
            answer => unreachable!("not an answer to this: {answer:?}"),
        };
        if matches!(node.control, Some(Control::Toggle { .. })) {
            self.slid();
        }
        self.settle();
        if done.is_none() {
            eprintln!("`{key}` does not offer a client to change it");
            return Err(Unsupported);
        }
        assert!(
            done == Some(true) || node.accessibility.is_read_only(),
            "a client changes `{key}`"
        );
        Ok(())
    }

    pub(super) fn is_told_read_only(&self, key: &str) -> bool {
        self.accessible(key).has_state(atspi_reader::STATE_READ_ONLY)
    }

    /// What the control itself shows, in words.
    pub(super) fn shows(&self, key: &str) -> String {
        let widget = self.harness.expect(key);
        if let Some(entry) = widget.downcast_ref::<gtk::PasswordEntry>() {
            return secret::value(entry);
        }
        if let Some(field) = widget.dynamic_cast_ref::<gtk::Editable>() {
            return field.text().to_string();
        }
        if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
            return check.is_active().to_string();
        }
        if let Some(scale) = widget.downcast_ref::<gtk::Scale>() {
            return scale.value().to_string();
        }
        if let Some(select) = widget.downcast_ref::<gtk::DropDown>() {
            return select.selected().to_string();
        }
        if let Some(list) = widget.downcast_ref::<gtk::ListBox>() {
            return format!("{:?}", list.selected_row().map(|row| row.index()));
        }
        if let Some(button) = widget.downcast_ref::<gtk::MenuButton>() {
            // Not the calendar's own day: a person may look through that.
            return button.label().unwrap_or_default().to_string();
        }
        let inside = self.typed_into(key);
        if let Some(switch) = inside.downcast_ref::<gtk::Switch>() {
            return switch.is_active().to_string();
        }
        let buffer = inside.downcast::<gtk::TextView>().expect("a text").buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
    }

    /// Ctrl+A and Ctrl+C, read by another client of the X server.
    pub(super) fn copies(&self, key: &str) -> Result<String, Unsupported> {
        let other = self.copied_elsewhere("copied by nobody")?;
        let clipboard = self.window().clipboard();
        self.caret_in(key);
        self.keys(&["ctrl+a", "ctrl+c"]);
        pump_until("the copy", SOON, || clipboard.is_local());
        let read = Rc::new(RefCell::new(None));
        let answer = Rc::clone(&read);
        let theirs = other.clipboard();
        pump_until("the other client to hear of it", SOON, || !theirs.is_local());
        theirs.read_text_async(
            gtk::gio::Cancellable::NONE,
            crate::gtk::callbacks::callback!("test copy", None, || (), move |text| {
                answer.replace(Some(text));
            }),
        );
        pump_until("the text", SOON, || read.borrow().is_some());
        let text = read.take().expect("an answer").expect("a text was copied");
        Ok(text.map(|text| text.to_string()).unwrap_or_default())
    }
}
