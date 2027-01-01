//! Rows that leave and come in lists inside the rows of a list, step by step
//! as a dice says: after each step every window is its node's, and a press that
//! waited reached the row it was for or nobody (`rendering::pool`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rustnative_core::{
    Application, ColumnStyle, Component, Control, Event, InputInterest, ItemExtent, LayoutStyle,
    Node, NodeId, Size, SizeMode, VirtualListStyle, VirtualRange, Window, WindowId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{BM_CLICK, GA_PARENT};

use super::context::ancestor;
use super::harness::NativeHarness;
use super::queued_press_integration::post;
use super::registry::NativeObject;
use super::resting_rows_integration::{is_seen, send_press, told, windows};
use super::util::window_text;

/// What a press on "Go" does to the lists.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// The next page of the outer list.
    Page,
    /// The next page of the list in this row.
    PageOf(usize),
    Delete(usize),
    /// Every second row is hidden, or shown again.
    Hide,
    /// The outer list goes, or comes back.
    Close,
}

/// A list whose rows have a button, a control of two windows, a label that
/// hears of presses and a list of buttons each. Every button is named after
/// its key.
#[derive(Default)]
struct Lists {
    first: usize,
    /// The page of the list in a row.
    pages: HashMap<usize, usize>,
    gone: HashSet<usize>,
    ranges: HashMap<NodeId, VirtualRange>,
    hides: bool,
    closed: bool,
    steps: Rc<RefCell<Vec<Step>>>,
    heard: Rc<RefCell<Vec<String>>>,
}

fn high(height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(height))
}

impl Lists {
    fn range(&self, list: &str) -> VirtualRange {
        self.ranges.get(&NodeId::from_key(list)).copied().unwrap_or_default()
    }

    fn row(&self, number: usize) -> Node {
        let list = format!("list-{number}");
        let first = self.pages.get(&number).copied().unwrap_or_default() * 100;
        let range = self.range(&list);
        let items = (range.first..range.last_exclusive).map(|index| {
            let key = format!("item-{number}-{}", first + index);
            Node::button(&key, &key).with_item_index(index)
        });
        let style = VirtualListStyle::new(300, ItemExtent::Fixed(24)).overscan(1);
        let button = format!("button-{number}");
        let parts = [
            Node::button(&button, &button),
            Node::control(format!("count-{number}"), Control::Spinner { value: 1, min: 0, max: 9 }),
            Node::label(format!("note-{number}"), "Note")
                .with_input(InputInterest::new().pointer()),
            Node::virtual_list_with_layout(&list, style, high(50), items),
        ];
        Node::column_with_layout(format!("row-{number}"), parts, high(150), ColumnStyle::new())
            .hidden(self.hides && number % 2 == 1)
    }
}

impl Component for Lists {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("go", "go")];
        if !self.closed {
            let range = self.range("outer");
            let all = (self.first..).filter(|number| !self.gone.contains(number)).enumerate();
            let rows = all
                .take(range.last_exclusive)
                .skip(range.first)
                .map(|(index, number)| self.row(number).with_item_index(index));
            let style = VirtualListStyle::new(1000, ItemExtent::Fixed(150)).overscan(1);
            children.push(Node::virtual_list_with_layout("outer", style, high(420), rows));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { target, range } => {
                self.ranges.insert(target, range);
            }
            Event::Click { target } if target == NodeId::from_key("go") => {
                for step in std::mem::take(&mut *self.steps.borrow_mut()) {
                    match step {
                        Step::Page => self.first += 100,
                        Step::PageOf(number) => *self.pages.entry(number).or_default() += 1,
                        Step::Delete(number) => {
                            self.gone.insert(number);
                        }
                        Step::Hide => self.hides = !self.hides,
                        Step::Close => self.closed = !self.closed,
                    }
                }
            }
            Event::Click { target } => {
                self.heard.borrow_mut().push(target.local_key().expect("a node of a row"));
            }
            _ => {}
        }
    }
}

/// Compares every window with the tree, and answers the buttons of rows that
/// are shown.
fn check(harness: &NativeHarness, case: &str) -> Vec<(String, isize)> {
    let mut known = HashSet::new();
    let mut buttons = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let (snapshot, registry) = (&runtime.renderer.snapshot, &runtime.renderer.registry);
        let mut buttons = Vec::new();
        for node in snapshot.nodes() {
            let key = node.id.local_key().expect("a node of this test");
            let object = registry.get(node.id).expect("every node is realized");
            let hwnd = object.hwnd();
            let companion = match object {
                NativeObject::Control { companion, .. } => *companion,
                _ => None,
            };
            let hidden = snapshot.is_effectively_hidden(node.id);
            for its in [Some(hwnd), object.content_hwnd(), companion].into_iter().flatten() {
                assert!(known.insert(its as isize), "{key} has a window of another: {case}");
                assert_eq!(is_seen(its), !hidden, "{key}, hidden: {hidden}: {case}");
            }
            if let Some(above) = node.parent.and_then(|parent| registry.get(parent)) {
                let above = above.content_hwnd().unwrap_or_else(|| above.hwnd());
                assert_eq!(ancestor(hwnd, GA_PARENT), above, "{key} lies elsewhere: {case}");
            }
            if matches!(object, NativeObject::Button(_)) {
                assert_eq!(window_text(hwnd), key, "{case}");
                if key != "go" && !hidden {
                    buttons.push((key, hwnd as isize));
                }
            }
        }
        buttons
    });
    for hwnd in windows(harness).difference(&known) {
        assert!(!is_seen(*hwnd as HWND), "a window of no node is seen: {case}");
    }
    buttons.sort();
    buttons
}

/// The same numbers each time.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(self.0 >> 33).expect("31 bits") % sides
    }

    fn step(&mut self, shown: &[usize]) -> Step {
        let sides = self.roll(12);
        let row = (!shown.is_empty()).then(|| shown[self.roll(shown.len())]);
        match (sides, row) {
            (0..=3, Some(row)) => Step::PageOf(row),
            (4..=5, Some(row)) => Step::Delete(row),
            (6, _) => Step::Hide,
            (7, _) => Step::Close,
            _ => Step::Page,
        }
    }
}

/// Runs `test` with the window of `lists`.
fn with_lists(test: impl FnOnce(&mut NativeHarness, &RefCell<Vec<Step>>, &RefCell<Vec<String>>)) {
    let lists = Lists::default();
    let (steps, heard) = (lists.steps.clone(), lists.heard.clone());
    let mut application = Application::new(lists, Window::new("lists", Size::new(320, 480)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    test(&mut harness, &steps, &heard);
}

#[test]
fn rows_of_lists_in_lists_are_their_own_whatever_happens() {
    let (mut heard_of, mut of_rows_that_went) = (0, 0);
    with_lists(|harness, steps, heard| {
        let mut dice = Dice(7919);
        for number in 0..60 {
            let before = check(harness, &format!("step {number}"));
            let row = |(key, _): &(String, isize)| key.strip_prefix("button-")?.parse().ok();
            let shown: Vec<usize> = before.iter().filter_map(row).collect();
            let taken: Vec<_> = (0..=dice.roll(3)).map(|_| dice.step(&shown)).collect();
            let (at_once, go_first) = (dice.roll(2) == 0, dice.roll(2) == 0);
            let presses = if before.is_empty() { 0 } else { dice.roll(4) };
            let waiting: Vec<_> = (0..presses).map(|_| &before[dice.roll(before.len())]).collect();
            let case = format!(
                "step {number}, {taken:?} at once: {at_once}, or first: {go_first}; {waiting:?} wait"
            );
            steps.borrow_mut().extend(taken);
            let (parent, go) = told(harness, "go");
            if !at_once && go_first {
                post(parent, &go);
            }
            for (_, button) in &waiting {
                post(*button as HWND, &[(BM_CLICK, 0, 0)]);
            }
            if at_once {
                send_press(harness, "go");
                check(harness, &case);
            } else if !go_first {
                post(parent, &go);
            }
            // Now and then the next step comes before anything has its turn.
            if at_once && waiting.is_empty() && dice.roll(3) == 0 {
                continue;
            }
            harness.pump();
            let after = check(harness, &case);
            let told = heard.take();
            let mut left = waiting.iter();
            for key in &told {
                assert!(left.any(|(pressed, _)| pressed == key), "{key} was not pressed: {case}");
            }
            for press in &waiting {
                if after.contains(press) {
                    let asked = waiting.iter().filter(|other| *other == press).count();
                    let answered = told.iter().filter(|key| **key == press.0).count();
                    assert_eq!(answered, asked, "{} stays: {case}", press.0);
                } else {
                    of_rows_that_went += 1;
                }
            }
            heard_of += told.len();
        }
    });
    assert!(heard_of >= 10 && of_rows_that_went >= 10, "{heard_of}, {of_rows_that_went}");
}
