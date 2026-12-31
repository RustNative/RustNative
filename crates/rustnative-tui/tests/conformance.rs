//! The terminal backend under the shared suites (`PLAN.md` Milestone 41):
//! the guarantee suites, run through [`ConformanceHost`] on the synthetic
//! terminal, and layout conformance on the reference screen — plain,
//! pseudo-localized, mirrored, and in wide characters — at several
//! terminal sizes.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use rustnative_conformance::host::{ConformanceHost, Driver, Means, Offer, Unsupported};
use rustnative_conformance::reference::{ReferenceScreen, Variant};
use rustnative_core::{
    Component, Control, IntrinsicMeasurer, KeyCode, KeyModifiers, Lifecycle, Node, NodeKind, Rect,
    Size, Window,
};
use rustnative_drawlist::GridRect;
use rustnative_tui::term::Signal;
use rustnative_tui::{TuiHarness, TuiMeasurer};

struct TuiHost;

/// The harness, and whether a job-control stop has been continued since.
struct TuiDriver(TuiHarness, bool);

impl Driver for TuiDriver {
    fn click(&mut self, key: &str) {
        self.0.click_key(key);
    }

    fn type_text(&mut self, key: &str, text: &str) {
        if self.0.focused_key().as_deref() != Some(key) {
            self.0.click_key(key);
        }
        self.0.type_text(text);
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        let node = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` to scroll"));
        let cells = node.visible_cells;
        let cell = |value: i32| u16::try_from(value).expect("a shown node is on the screen");
        let (column, row) = (cell(cells.x + cells.width / 2), cell(cells.y + cells.height / 2));
        // A notch scrolls three rows (48 logical pixels).
        let notches = (dy.abs() / 48).max(1);
        for _ in 0..notches {
            self.0.wheel(column, row, dy > 0);
        }
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        let node = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` to read"));
        i32::try_from(node.scroll.y).unwrap_or(i32::MAX)
    }

    fn advance(&mut self, duration: Duration) {
        self.0.advance(duration);
    }

    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        let cells = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` to read")).cells;
        Ok(Rect::new(cells.x, cells.y, cells.width, cells.height))
    }

    fn realized_objects(&self) -> usize {
        self.0.model().nodes().count()
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        self.0.press(key, modifiers);
        Ok(())
    }

    fn open_list(&mut self, key: &str) -> Result<(), Unsupported> {
        self.go_to(key);
        self.plain(KeyCode::Space);
        Ok(())
    }

    // Its last entry stands nowhere else on the screen.
    fn list_is_open(&self, key: &str) -> Result<bool, Unsupported> {
        let node = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` is shown"));
        let Some(Control::Select { options, .. }) = node.control else { return Err(Unsupported) };
        Ok(options.last().is_some_and(|last| self.boxed(last).is_some()))
    }

    // As a terminal tells it that says that a key repeats (the kitty
    // protocol's event types): most send the press again (docs/tui.md).
    fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let (code, ends) = match key {
            KeyCode::Enter => (13, 'u'),
            KeyCode::Space => (32, 'u'),
            KeyCode::Function(2) => (1, 'Q'),
            _ => return Err(Unsupported),
        };
        let KeyModifiers { shift, alt, ctrl, .. } = modifiers;
        let held = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
        for event in [1, 2, 2, 2] {
            self.0.send(format!("\x1b[{code};{held}:{event}{ends}").as_bytes());
        }
        Ok(())
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        Ok(self.0.focused_key())
    }

    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        // Cells of 8 × 16 logical pixels (`rustnative_style::TUI_UNITS`).
        let cells = |pixels: u32, per: u32| u16::try_from(pixels / per).unwrap_or(u16::MAX);
        self.0.resize(cells(size.width, 8), cells(size.height, 16));
        Ok(())
    }

    // U38 re-review 1 (R2): a terminal application's close is Ctrl+C, which
    // the session turns into the top window's close request
    // (`Session::close`), as a keypress from the terminal does.
    fn request_close(&mut self) -> Result<bool, Unsupported> {
        self.0
            .press(KeyCode::Character('c'), KeyModifiers { ctrl: true, ..KeyModifiers::default() });
        Ok(self.0.session().is_finished())
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let (column, row) = self.centre(key);
        self.0.hover(column, row);
        Ok(())
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let (column, row) = self.centre(key);
        let moved = |cell: u16, pixels: i32, per: i32| {
            u16::try_from(i32::from(cell) + pixels / per).expect("the drag stays on the screen")
        };
        self.0.drag((column, row), (moved(column, dx, 8), moved(row, dy, 16)));
        Ok(())
    }

    // U38 fix round 1 (review H1): job control. A stop (`SIGTSTP`) makes the
    // session raise Suspending, give the terminal back, and — once the
    // process is continued — retake it and raise Resuming
    // (`Session::suspend`); so Resuming is the second half of that stop and
    // is reached only after one.
    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        match lifecycle {
            Lifecycle::Suspending => {
                self.0.signal(Signal::Suspend);
                self.1 = true;
                Ok(())
            }
            Lifecycle::Resuming if self.1 => {
                self.1 = false;
                Ok(())
            }
            _ => Err(Unsupported),
        }
    }

    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        if self.0.focused_key().as_deref() != Some(key) {
            self.0.click_key(key);
        }
        self.0.press(KeyCode::End, KeyModifiers::default());
        self.0.paste(text);
        Ok(())
    }

    // A terminal has one keyboard and no controls: a click at the node's own
    // cells is how a person would give it the focus, and what is typed then
    // goes wherever the focus is. A hidden node has no cells.
    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        let shown = self.0.node(key).is_some_and(|node| !node.visible_cells.is_empty());
        match input {
            Offer::Click if shown => self.0.click_key(key),
            Offer::Click => {}
            Offer::Key(character) | Offer::Text(character) => {
                if shown && self.0.focused_key().as_deref() != Some(key) {
                    self.0.click_key(key);
                }
                self.0.type_text(&character.to_string());
            }
            Offer::Invoke => return Err(Unsupported),
        }
        Ok(())
    }

    fn change(&mut self, key: &str, means: Means) -> Result<(), Unsupported> {
        let node = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` is shown"));
        match means {
            Means::Keyboard => {
                self.go_to(key);
                match node.control {
                    None | Some(Control::MultilineText { .. }) => self.0.type_text("c"),
                    Some(
                        Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. },
                    ) => self.plain(KeyCode::Space),
                    Some(Control::Slider { .. } | Control::Spinner { .. }) => {
                        self.plain(KeyCode::ArrowRight);
                    }
                    Some(Control::Select { .. } | Control::ListBox { .. }) => {
                        self.plain(KeyCode::ArrowDown);
                    }
                    Some(Control::DatePicker { .. }) => self.plain(KeyCode::ArrowUp),
                    _ => return Err(Unsupported),
                }
            }
            Means::Pointer => {
                let cells = node.visible_cells;
                let cell = |value: i32| u16::try_from(value).expect("it is on the screen");
                let (left, top) = (cell(cells.x), cell(cells.y));
                match node.control {
                    Some(
                        Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. },
                    ) => self.0.click_key(key),
                    Some(Control::Slider { .. }) => self.0.click(left, top),
                    // The left half of `< 5 >` steps down.
                    Some(Control::Spinner { .. }) => {
                        self.0.click(left, cell(cells.y + (cells.height - 1) / 2));
                    }
                    Some(Control::ListBox { items, .. }) => {
                        let last = items.len() - 1;
                        self.0.click(left, top + u16::try_from(last).expect("a short list"));
                    }
                    Some(Control::Select { options, .. }) => {
                        self.0.click_key(key);
                        // Where its list came up, if one did.
                        let last = options.last().expect("a select with options");
                        if let Some((column, row)) = self.boxed(last) {
                            self.0.click(column, row);
                        }
                    }
                    _ => return Err(Unsupported),
                }
            }
            Means::Paste if node.is_text_field() => self.paste(key, "c")?,
            _ => return Err(Unsupported),
        }
        Ok(())
    }

    fn shown(&self, key: &str) -> Result<String, Unsupported> {
        let node = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` is shown"));
        Ok(match &node.control {
            Some(Control::MultilineText { .. }) | None => node.text.clone().unwrap_or_default(),
            Some(control) => format!("{control:?}"),
        })
    }

    fn copied(&mut self, key: &str) -> Result<String, Unsupported> {
        self.go_to(key);
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        // The clipboard is this test's own terminal's.
        self.0.terminal().with_emulator(|terminal| terminal.set_clipboard("nothing was copied"));
        self.0.press(KeyCode::Character('a'), ctrl);
        self.0.press(KeyCode::Character('c'), ctrl);
        Ok(self
            .0
            .terminal()
            .with_emulator(|terminal| terminal.clipboard().map(str::to_owned))
            .unwrap_or_default())
    }
}

impl TuiDriver {
    fn plain(&mut self, key: KeyCode) {
        self.0.press(key, KeyModifiers::default());
    }

    /// Gives `key` the focus as the keyboard does: a click could change it.
    /// Tab stops at one radio button of a container, and an arrow goes on to
    /// the others.
    fn go_to(&mut self, key: &str) {
        let is_radio = |terminal: &TuiHarness, key: &str| {
            let control = terminal.node(key).and_then(|node| node.control);
            matches!(control, Some(Control::Radio { .. }))
        };
        for _ in 0..16 {
            let focused = self.0.focused_key();
            if focused.as_deref() == Some(key) {
                return;
            }
            let among = focused.is_some_and(|focused| is_radio(&self.0, &focused));
            let next =
                if among && is_radio(&self.0, key) { KeyCode::ArrowDown } else { KeyCode::Tab };
            self.plain(next);
        }
        panic!("the keyboard does not reach `{key}`");
    }

    /// Where `text` stands in a drawn frame: an open list's item.
    fn boxed(&self, text: &str) -> Option<(u16, u16)> {
        let screen = self.0.screen();
        (0..screen.rows()).find_map(|row| {
            let line = screen.row_text(row);
            let at = line.find(text).filter(|_| line.contains('│'))?;
            let column = line.get(..at)?.chars().count();
            Some((u16::try_from(column).ok()?, row))
        })
    }

    fn centre(&self, key: &str) -> (u16, u16) {
        let cells = self.0.node(key).unwrap_or_else(|| panic!("no `{key}` is shown")).visible_cells;
        let cell = |value: i32| u16::try_from(value).expect("a shown node is on the screen");
        (cell(cells.x + cells.width / 2), cell(cells.y + cells.height / 2))
    }
}

impl ConformanceHost for TuiHost {
    fn name(&self) -> &'static str {
        "terminal"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let mut driver = TuiDriver(TuiHarness::launch(window, 100, 60, root), false);
        script(&mut driver);
    }
}

#[test]
fn the_guarantee_suites_hold_on_the_synthetic_terminal() {
    rustnative_conformance::suites::all(&mut TuiHost);
}

/// Starts, on its first render, a task that only sleeps.
struct Sleeper;

impl Component for Sleeper {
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
        Node::label("sleeper", "asleep")
    }
    fn update(&mut self, _event: rustnative_core::Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        context.spawn_local(context.sleep(Duration::from_secs(1)));
        self.view()
    }
}

/// R3: a task that is only waiting leaves the screen settled; settling
/// used to count it as a change and now would have panicked.
#[test]
fn a_task_that_only_sleeps_leaves_the_harness_settled() {
    let mut terminal = TuiHarness::launch(common::window("sleeper"), 40, 10, || Sleeper);
    terminal.settle();
    terminal.advance(Duration::from_millis(100));
}

/// What layout conformance asks of a realized screen: no text clipped, no
/// siblings overlapping in cells, every focusable control reachable by Tab
/// and at least a cell in size, and nothing outside its parent.
fn problems(terminal: &TuiHarness, context: &str) -> Vec<String> {
    let model = terminal.model();
    let measurer = TuiMeasurer::new(terminal.session().mapping(), terminal.session().width());
    let mut problems = Vec::new();
    for node in model.nodes() {
        let name = node.key.clone().unwrap_or_default();
        if node.hidden {
            continue;
        }
        if let (Some(text), NodeKind::Label | NodeKind::TabBar) = (&node.text, node.kind) {
            let needed = measurer.measure(node.kind, Some(text), Some(node.rect.width));
            if i32::try_from(needed.height).unwrap_or(i32::MAX) > node.rect.height {
                problems.push(format!("{context}: `{name}` clips its text"));
            }
        }
        if node.accessibility.is_focusable() && !node.disabled && node.cells.is_empty() {
            problems.push(format!("{context}: `{name}` takes no cell"));
        }
        // What a node draws stays inside what its parent shows (a row too
        // narrow for its children clips them, as the portable layout says).
        if let Some(parent) = node.parent.and_then(|parent| model.get(parent)) {
            let visible = node.visible_cells;
            if !visible.is_empty() && visible.intersect(&parent.visible_cells) != visible {
                problems.push(format!(
                    "{context}: `{name}` draws at {visible:?}, outside its parent's {:?}",
                    parent.visible_cells
                ));
            }
        }
        let children: Vec<GridRect> = node
            .children
            .iter()
            .filter_map(|child| model.get(*child))
            .filter(|c| !c.hidden)
            .map(|c| c.cells)
            .collect();
        for (index, a) in children.iter().enumerate() {
            for b in &children[index + 1..] {
                if !a.intersect(b).is_empty() {
                    problems.push(format!("{context}: children of `{name}` overlap: {a:?} {b:?}"));
                }
            }
        }
    }
    let mut reachable = BTreeSet::new();
    let mut place = rustnative_core::FocusPlace::default();
    while let Some(stop) = model.snapshot().next_focus(&place, false, |_| true, |_| true) {
        if !reachable.insert(stop) {
            break;
        }
        place.follow(model.snapshot(), Some(stop));
    }
    for node in model.nodes() {
        if node.accessibility.is_focusable()
            && !node.disabled
            && !node.hidden
            && !reachable.contains(&node.id)
        {
            problems.push(format!("{context}: `{:?}` cannot be reached by Tab", node.key));
        }
    }
    problems
}

#[test]
fn the_reference_screen_lays_out_cleanly_plain_pseudo_localized_and_mirrored() {
    let mut all = Vec::new();
    for (columns, rows) in [(80, 40), (60, 50), (120, 40)] {
        for variant in [
            Variant { pseudo: false, right_to_left: false },
            Variant { pseudo: true, right_to_left: false },
            Variant { pseudo: false, right_to_left: true },
            Variant { pseudo: true, right_to_left: true },
        ] {
            let terminal =
                TuiHarness::launch(common::window("reference"), columns, rows, move || {
                    ReferenceScreen::new(variant)
                });
            all.extend(problems(&terminal, &format!("{columns}x{rows} {variant:?}")));
        }
    }
    assert!(all.is_empty(), "{}", all.join("\n"));
}

/// The same checks over text in wide characters, combining marks, and
/// emoji, in a narrow terminal where it has to wrap.
#[test]
fn wide_characters_wrap_within_their_cells() {
    struct Wide;
    impl Component for Wide {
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
            common::dense(
                "root",
                [
                    Node::label("cjk", "設定を保存すると、変更はすぐに反映されます。"),
                    Node::label("korean", "변경 사항은 저장할 때 적용됩니다"),
                    Node::label("marks", "ạ̈ccệnts and e\u{301}moji 👩‍👩‍👧 🇯🇵 together"),
                    Node::row(
                        "actions",
                        [Node::button("save", "保存"), Node::button("cancel", "取消")],
                    ),
                    Node::text_input("field", "日本語の入力"),
                ],
            )
        }
        fn update(&mut self, _event: rustnative_core::Event) {}
    }
    for columns in [20_u16, 13, 9] {
        let terminal = TuiHarness::launch(common::window("wide"), columns, 30, || Wide);
        let found = problems(&terminal, &format!("{columns} columns"));
        assert!(found.is_empty(), "{}", found.join("\n"));
        // No wide character is cut at the screen's edge.
        let screen = terminal.screen();
        for row in 0..screen.rows() {
            let last = screen.row(row).last().unwrap();
            assert!(last.width != 2, "a wide character straddles the edge on row {row}");
        }
        let text = terminal.text();
        assert!(text.contains("設定"), "{text}");
    }
}
