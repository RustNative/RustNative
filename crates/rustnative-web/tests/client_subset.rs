//! The client subset, both ways (`PLAN.md` Web milestone A): each client
//! module below runs natively (its Rust, as rewritten by `#[client]`) and in
//! Node (its generated JavaScript, with the browser runtime), through the
//! same events. After every step the two must hold the same state, realize
//! the same elements, request the same effects, and fail — an overflow, an
//! out-of-bounds index, a division by zero — at the same step with the same
//! message.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::missing_const_for_fn,
    clippy::trivially_copy_pass_by_ref,
    clippy::must_use_candidate,
    clippy::uninlined_format_args,
    clippy::redundant_closure_for_method_calls,
    clippy::single_char_pattern,
    clippy::stable_sort_primitive,
    clippy::explicit_iter_loop,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::semicolon_if_nothing_returned,
    missing_docs,
    reason = "test modules written the way an application would write client logic"
)]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll, Waker};

use rustnative_core::{Event, KeyCode, KeyModifiers, NodeId, Services};
use rustnative_web::Effects;
use rustnative_web::client::{ClientLogic, event_json};
use rustnative_web::css::StyleSheet;
use rustnative_web::dom::Realizer;
use serde_json::{Value, json};

#[path = "client_subset/exact.rs"]
mod exact;

#[rustnative_web::client]
pub mod todo {
    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, Event, KeyCode, LayoutStyle, Node, NodeId, SizeMode,
        rsx,
    };
    use rustnative_web::Effects;
    use rustnative_web::capability::CapabilityError;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Item {
        pub id: u32,
        pub title: String,
        pub done: bool,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub enum Filter {
        #[default]
        All,
        Active,
        Done,
    }

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Todo {
        pub items: Vec<Item>,
        pub draft: String,
        pub filter: Filter,
        pub next_id: u32,
        pub notice: Option<String>,
    }

    pub enum Msg {
        Stored(Result<(), CapabilityError>),
    }

    fn visible(item: &Item, filter: Filter) -> bool {
        match filter {
            Filter::All => true,
            Filter::Active => !item.done,
            Filter::Done => item.done,
        }
    }

    impl Todo {
        fn add(&mut self, fx: &mut Effects<Msg>) {
            let title = self.draft.trim().to_string();
            if title.is_empty() {
                self.notice = Some("Write something first".to_string());
                return;
            }
            self.items.push(Item { id: self.next_id, title, done: false });
            self.next_id += 1;
            self.draft.clear();
            self.notice = None;
            fx.store("todos", &self.items, Msg::Stored);
        }

        pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {
            match event {
                Event::TextChanged { target, value } if target == NodeId::from_key("draft") => {
                    self.draft = value;
                }
                Event::Click { target } if target == NodeId::from_key("add") => self.add(fx),
                Event::KeyDown { key: KeyCode::Enter, .. } => self.add(fx),
                Event::Toggled { target, on } => {
                    for item in self.items.iter_mut() {
                        if target == NodeId::from_key(&format!("item-{}", item.id)) {
                            item.done = on;
                        }
                    }
                }
                Event::TabSelected { index, .. } => {
                    self.filter = match index {
                        0 => Filter::All,
                        1 => Filter::Active,
                        _ => Filter::Done,
                    };
                }
                Event::Click { target } if target == NodeId::from_key("clear") => {
                    self.items.retain(|item| !item.done);
                }
                _ => {}
            }
        }

        pub fn message(&mut self, message: Msg, _fx: &mut Effects<Msg>) {
            match message {
                Msg::Stored(Ok(())) => {}
                Msg::Stored(Err(error)) => self.notice = Some(error.to_string()),
            }
        }

        pub fn view(&self) -> Node {
            let left = self.items.iter().filter(|item| !item.done).count();
            let selected = match self.filter {
                Filter::All => 0,
                Filter::Active => 1,
                Filter::Done => 2,
            };
            rsx! {
                <Column key="todo" gap=8>
                    <Label key="title" text="Things to do" accessibility={AccessibilityInfo::new(AccessibilityRole::Heading { level: 1 })} />
                    <Row key="compose" gap=4>
                        <TextInput key="draft" value={self.draft.clone()} />
                        <Button key="add" text="Add" disabled={self.draft.trim().is_empty()} />
                    </Row>
                    if let Some(notice) = &self.notice {
                        <Label key="notice" text={notice.clone()} class="text-red-600" />
                    }
                    <TabBar key="filter" labels={vec!["All", "Active", "Done"]} selected={selected} />
                    <Column key="list" class="p-2 md:p-4">
                        for item in self.items.iter().filter(|item| visible(item, self.filter)) {
                            <Checkbox key={format!("item-{}", item.id)} label={item.title.clone()} checked={item.done} />
                        }
                    </Column>
                    <Label key="left" text={format!("{} left", left)} width={SizeMode::Fixed(120)} />
                    <Button key="clear" text="Clear done" hidden={self.items.iter().all(|item| !item.done)} />
                </Column>
            }
        }
    }

    // A builder-syntax helper, so both spellings are translated.
    pub fn footer(count: usize) -> Node {
        Node::label_with_layout(
            "footer",
            format!("{count} items"),
            LayoutStyle::new().height(SizeMode::Fill),
        )
    }
}

#[rustnative_web::client]
pub mod numbers {
    use rustnative_core::{AccessibleAction, Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Point {
        pub x: i32,
        pub y: i32,
    }

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Numbers {
        pub a: i32,
        pub b: i64,
        pub x: f64,
        pub small: u8,
        pub text: String,
        pub log: Vec<String>,
        pub points: Vec<Point>,
        pub scores: Vec<i32>,
        pub pick: Option<usize>,
    }

    impl Numbers {
        pub fn update(&mut self, event: Event, _fx: &mut Effects<()>) {
            let target = match event {
                Event::Click { target } => target,
                Event::TextChanged { value, .. } => {
                    self.text = value;
                    return;
                }
                Event::AccessibilityAction { element, action, .. } => {
                    let bar = match element {
                        Some(element) if element == NodeId::from_key("bar-1") => "bar",
                        Some(_) => "other",
                        None => "chart",
                    };
                    let what = match action {
                        AccessibleAction::Invoke => "invoke",
                        AccessibleAction::ScrollIntoView => "scroll",
                        _ => "else",
                    };
                    self.log.push(format!("{} {}", bar, what));
                    return;
                }
                _ => return,
            };
            let key = target.local_key().unwrap_or_default();
            match key.as_str() {
                "arith" => {
                    self.a = self.a * 3 + 7;
                    self.b -= 1000;
                    self.x = self.x / 3.0 + 0.1;
                    let half = self.a / 2;
                    let rest = self.a % 3;
                    self.log.push(format!("{} {} {} {}", half, rest, -self.a, self.b));
                }
                "format" => {
                    self.log.push(format!(
                        "[{:>8.2}|{:<4}|{:^7}|{:+}|{:x}|{:08.3}|{:?}|{}]",
                        self.x, self.a, "mid", self.a, self.small, self.x, self.text, self.x
                    ));
                    let precise = 0.125_f64;
                    self.log.push(format!("{:.2} {:.0} {:.1}", precise, 2.5_f64, -0.05_f64));
                }
                "text" => {
                    let trimmed = self.text.trim();
                    self.log.push(format!(
                        "{} {} {} {} {}",
                        trimmed.len(),
                        trimmed.chars().count(),
                        trimmed.to_uppercase(),
                        trimmed.contains("é"),
                        trimmed.replace("a", "4")
                    ));
                    match self.text.trim().parse::<i32>() {
                        Ok(value) => self.a = value,
                        Err(error) => self.log.push(error.to_string()),
                    }
                    let words: Vec<String> =
                        self.text.split_whitespace().map(|word| word.to_string()).collect();
                    self.log.push(words.join("+"));
                }
                "whole" => {
                    match self.text.parse::<i64>() {
                        Ok(value) => self.b = value,
                        Err(error) => self.log.push(error.to_string()),
                    }
                    match self.text.parse::<u64>() {
                        Ok(value) => self.log.push(value.to_string()),
                        Err(error) => self.log.push(error.to_string()),
                    }
                }
                "collections" => {
                    self.scores.push(self.a);
                    self.scores.push(self.small as i32 * 2);
                    self.scores.push(-4);
                    self.scores.sort();
                    let total: i32 = self.scores.iter().sum();
                    let best = self.scores.iter().max().copied().unwrap_or(0);
                    let first_negative = self.scores.iter().position(|score| *score < 0);
                    self.pick = first_negative;
                    let doubled: Vec<i32> = self
                        .scores
                        .iter()
                        .map(|score| score * 2)
                        .filter(|score| *score != 0)
                        .collect();
                    let labels: Vec<String> = doubled
                        .iter()
                        .enumerate()
                        .map(|(index, value)| format!("{index}:{value}"))
                        .collect();
                    self.log.push(format!(
                        "{} {} {} {}",
                        total,
                        best,
                        first_negative.map_or(-1, |index| index as i32),
                        labels.join(",")
                    ));
                    self.points.push(Point { x: self.a, y: best });
                    self.points.sort_by_key(|point| point.x);
                    let taken = std::mem::take(&mut self.scores);
                    self.log.push(format!("took {}", taken.len()));
                }
                "flow" => {
                    let mut count = 0;
                    let mut total = 0;
                    while count < 5 {
                        count += 1;
                        if count == 2 {
                            continue;
                        }
                        total += count;
                    }
                    let found = loop {
                        total -= 1;
                        if total % 4 == 0 {
                            break total;
                        }
                    };
                    let label = if matches!(self.pick, Some(index) if index > 0) {
                        "later"
                    } else {
                        "first-or-none"
                    };
                    let grade = match self.a {
                        i32::MIN..=-1 => "negative",
                        0 => "zero",
                        1..=99 => "small",
                        _ => "large",
                    };
                    let (left, right) = (self.a.min(10), self.a.max(10));
                    'outer: for i in 0..3 {
                        for j in 0..3 {
                            if i * j == 2 {
                                self.log.push(format!("pair {i} {j}"));
                                break 'outer;
                            }
                        }
                    }
                    if let Some(point) = self.points.first() {
                        if point.x > 0 {
                            self.log.push(format!("first point {}", point.x));
                        }
                    }
                    self.log.push(format!("{total} {found} {label} {grade} {left} {right}"));
                }
                "cast" => {
                    self.small = (self.x * 100.0) as u8;
                    self.a = self.a as u8 as i32;
                    self.log.push(format!("{} {} {}", self.small, self.a, (self.b as f64) / 2.0));
                }
                "overflow" => {
                    self.small += 200;
                }
                "divide" => {
                    self.a = 10 / (self.a - self.a);
                }
                "index" => {
                    self.a = self.scores[5];
                }
                _ => {}
            }
        }

        pub fn view(&self) -> Node {
            Node::column(
                "numbers",
                self.log
                    .iter()
                    .enumerate()
                    .map(|(index, line)| Node::label(format!("line-{index}"), line.clone())),
            )
        }
    }
}

#[rustnative_web::client]
pub mod effects {
    use rustnative_core::api_schema::ApiSchema;
    use rustnative_core::server_fn::{ServerFn, ServerFnError};
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use rustnative_web::capability::CapabilityError;
    use serde::{Deserialize, Serialize};

    pub struct Echo;
    impl ServerFn for Echo {
        const PATH: &'static str = "echo";
        type Input = String;
        type Output = String;
    }

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Effectful {
        pub ticks: u32,
        pub answer: String,
        pub loaded: Option<Vec<i32>>,
    }

    pub enum Reply {
        Tick,
        Answered(Result<String, ServerFnError>),
        Loaded(Result<Option<Vec<i32>>, CapabilityError>),
    }

    impl Effectful {
        pub fn init(&mut self, fx: &mut Effects<Reply>) {
            fx.load::<Vec<i32>>("numbers", Reply::Loaded);
        }

        pub fn update(&mut self, event: Event, fx: &mut Effects<Reply>) {
            if let Event::Click { target } = event {
                if target == NodeId::from_key("tick") {
                    fx.after(250, Reply::Tick);
                } else if target == NodeId::from_key("ask") {
                    fx.call::<Echo>(format!("tick {}", self.ticks), Reply::Answered);
                } else if target == NodeId::from_key("go") {
                    fx.navigate(format!("/items/{}", self.ticks));
                    fx.focus("tick");
                    fx.copy("copied");
                }
            }
        }

        pub fn message(&mut self, reply: Reply, _fx: &mut Effects<Reply>) {
            match reply {
                Reply::Tick => self.ticks += 1,
                Reply::Answered(Ok(text)) => self.answer = text,
                Reply::Answered(Err(error)) => self.answer = format!("failed: {}", error),
                Reply::Loaded(Ok(numbers)) => self.loaded = numbers,
                Reply::Loaded(Err(CapabilityError::Unavailable)) => {
                    self.answer = "nowhere".to_string();
                }
                Reply::Loaded(Err(error)) => self.answer = format!("{error}"),
            }
        }

        pub fn view(&self) -> Node {
            Node::column(
                "effects",
                [
                    Node::button("tick", format!("Ticks: {}", self.ticks)),
                    Node::button("ask", "Ask"),
                    Node::label("answer", self.answer.clone()),
                    Node::button("go", "Go"),
                ],
            )
        }
    }

    impl ApiSchema for Effectful {
        fn schema() -> serde_json::Value {
            serde_json::json!({})
        }
    }
}

#[rustnative_web::client]
pub mod gestures {
    use rustnative_core::{
        ClipboardAction, Composition, Event, Node, NodeId, PointerButton, PointerKind, WheelDelta,
    };
    use rustnative_web::Effects;
    use rustnative_web::capability::{CapabilityError, PermissionState, Position, SocketEvent};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Gestures {
        pub log: Vec<String>,
        pub dragging: bool,
        pub x: i32,
        pub y: i32,
    }

    pub enum Msg {
        Located(Result<Position, CapabilityError>),
        Permission(PermissionState),
        Socket(SocketEvent),
        Capabilities(Vec<String>),
        Online(bool),
        Put(Result<(), CapabilityError>),
    }

    impl Gestures {
        pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {
            match event {
                Event::PointerDown { target, pointer } if target == NodeId::from_key("pad") => {
                    let position = pointer.position();
                    self.dragging = true;
                    self.x = position.x;
                    self.y = position.y;
                    let primary = pointer.buttons().contains(PointerButton::Primary);
                    let pen = pointer.kind() == PointerKind::Pen;
                    let pressed = pointer.button() == Some(PointerButton::Primary);
                    let shift = pointer.modifiers().shift;
                    self.log.push(format!(
                        "down {} {primary} {pen} {pressed} {shift}",
                        pointer.pointer_id()
                    ));
                    fx.capture_pointer("pad", pointer.pointer_id());
                }
                Event::PointerMove { pointer, .. } if self.dragging => {
                    let position = pointer.position();
                    self.log.push(format!("move {} {}", position.x - self.x, position.y - self.y));
                }
                Event::PointerUp { pointer, .. } => {
                    self.dragging = false;
                    fx.release_pointer("pad", pointer.pointer_id());
                    self.log.push(format!("up {}", pointer.pressure().unwrap_or(-1.0)));
                }
                Event::Wheel { delta: WheelDelta::Lines { y, .. }, .. } => {
                    self.log.push(format!("lines {y}"))
                }
                Event::Wheel { delta: WheelDelta::Pixels { x, y }, .. } => {
                    self.log.push(format!("pixels {x} {y}"));
                }
                Event::Composition { composition: Composition::Started, .. } => {
                    self.log.push("started".to_owned());
                }
                Event::Composition {
                    composition: Composition::Updated { text, cursor }, ..
                } => {
                    self.log.push(format!("composing {text} {cursor}"));
                }
                Event::Composition { composition: Composition::Committed { text }, .. } => {
                    self.log.push(format!("committed {text}"));
                    fx.set_caret_area("pad", self.x, 2, 1, 14);
                }
                Event::Clipboard { action: ClipboardAction::Paste { text }, .. } => {
                    self.log.push(format!("paste {}", text.unwrap_or_default()));
                }
                Event::Clipboard { action: ClipboardAction::Copy, .. } => {
                    self.log.push("copy".to_owned())
                }
                Event::Click { target } if target == NodeId::from_key("where") => {
                    fx.locate(Msg::Located)
                }
                Event::Click { target } if target == NodeId::from_key("may") => {
                    fx.permission("geolocation", Msg::Permission);
                }
                Event::Click { target } if target == NodeId::from_key("socket") => {
                    fx.socket_open("chat", "/chat", Msg::Socket);
                }
                Event::Click { target } if target == NodeId::from_key("caps") => {
                    fx.capabilities(Msg::Capabilities);
                    fx.online(Msg::Online);
                    fx.db_put("notes", "a", &self.x, Msg::Put);
                    fx.vibrate(20);
                }
                _ => {}
            }
        }

        pub fn message(&mut self, message: Msg, fx: &mut Effects<Msg>) {
            let _ = fx;
            match message {
                Msg::Located(Ok(position)) => self.log.push(format!("at {}", position.latitude)),
                Msg::Located(Err(error)) => self.log.push(format!("nowhere: {error}")),
                Msg::Permission(PermissionState::Granted) => self.log.push("granted".to_owned()),
                Msg::Permission(state) => {
                    self.log.push(format!("unsupported {}", state == PermissionState::Unsupported))
                }
                Msg::Socket(SocketEvent::Message(text)) => self.log.push(text),
                Msg::Socket(SocketEvent::Failed(error)) => {
                    self.log.push(format!("failed: {error}"))
                }
                Msg::Socket(_) => {}
                Msg::Capabilities(names) => self.log.push(format!("caps [{}]", names.join(","))),
                Msg::Online(online) => self.log.push(format!("online {online}")),
                Msg::Put(Ok(())) => self.log.push("put".to_owned()),
                Msg::Put(Err(error)) => self.log.push(format!("not put: {error}")),
            }
        }

        pub fn view(&self) -> Node {
            Node::column(
                "gestures",
                self.log
                    .iter()
                    .enumerate()
                    .map(|(index, line)| Node::label(format!("l{index}"), line.clone())),
            )
        }
    }
}

/// Data from outside a client module, `Copy` or not: the translator is told
/// only its name.
pub mod outside {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
    pub struct Spot {
        pub x: i32,
        pub y: i32,
    }
}

#[rustnative_web::client]
pub mod copied {
    use super::outside::Spot;
    use rustnative_core::{
        ColumnStyle, Constraints, EdgeInsets, Event, KeyModifiers, LayoutStyle, Margin, Node,
        Point, SizeMode,
    };
    use rustnative_web::Effects;
    use rustnative_web::capability::Position;
    use serde::{Deserialize, Serialize};

    /// `Copy` values of the framework's types and of one from outside, each
    /// changed after it was copied (L7-F12).
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Copied {
        pub log: Vec<String>,
        pub spot: Spot,
        pub kept: Spot,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Copied {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            let a = EdgeInsets::all(1);
            let mut b = a;
            b.top = 9;
            self.log.push(format!("{} {}", a.top, b.top));

            let from: Point = Point { x: 1, y: 2 };
            let mut to = from;
            to.x = 7;
            self.log.push(format!("{} {}", from.x, to.x));

            let none = KeyModifiers { shift: false, ctrl: false, alt: false, meta: false };
            let mut held = none;
            held.shift = true;
            self.log.push(format!("{} {}", none.shift, held.shift));

            let here: Position = Position { latitude: 1.5, longitude: 2.5, accuracy: 0.5 };
            let mut there = here;
            there.latitude = 4.5;
            self.log.push(format!("{} {}", here.latitude, there.latitude));

            let pair = (a, from);
            let mut moved = pair;
            moved.0.start = 3;
            moved.1.y = 8;
            self.log.push(format!("{} {} {} {}", pair.0.start, moved.0.start, pair.1.y, moved.1.y));

            self.kept = self.spot;
            self.spot.x += 1;
            let mut other = self.spot;
            other.y = 40;
            self.log.push(format!("{} {} {}", self.kept.x, self.spot.y, other.y));

            // As the refusal of `self.spot.x == self.kept.x` says to write it.
            let x: i32 = self.spot.x;
            self.log.push(format!("{} {}", x == self.kept.x, x == self.kept.x + 1));
        }

        pub fn view(&self) -> Node {
            let base = LayoutStyle::new().margin(EdgeInsets::all(2));
            let limits = Constraints::new();
            let style = ColumnStyle::new().gap(3);
            Node::column_with_layout(
                "root",
                [
                    Node::label_with_layout("wide", "w", base.width(SizeMode::Fixed(10))),
                    Node::label_with_layout("high", "h", base.height(SizeMode::Fixed(20))),
                    Node::label_with_layout(
                        "limited",
                        "l",
                        base.constraints(limits.with_min_width(5)),
                    ),
                    Node::label_with_layout(
                        "most",
                        "m",
                        base.constraints(
                            limits.with_max_width(3).with_min_width(5).with_max_height(u32::MAX),
                        ),
                    ),
                    Node::label_with_layout("free", "f", base.constraints(limits)),
                    Node::label_with_layout("plain", "p", base),
                    Node::label_with_layout(
                        "over",
                        "o",
                        base.margin(Margin::logical(-4, 2, 0, -1)),
                    ),
                    Node::column_with_layout("tight", [], base, style.gap(1)),
                ],
                base,
                style,
            )
        }
    }
}

#[rustnative_web::client]
pub mod typeset {
    use rustnative_core::{ControlState, Event, Node, NodeId, Typography, VisualStyle};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    /// A text in a font a person names.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Typeset {
        pub family: String,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Typeset {
        pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {
            let _ = fx;
            if let Event::TextChanged { target, value } = event {
                if target == NodeId::from_key("family") {
                    self.family = value;
                }
            }
        }

        pub fn view(&self) -> Node {
            let font = Typography { family: self.family.clone(), size: 18, weight: 600 };
            Node::column(
                "root",
                [
                    Node::text_input("family", self.family.clone()),
                    // An `Option` as the list of its options (L7-F12).
                    Node::select("only", Some("ab"), None),
                    Node::label("sample", "Sample")
                        .with_style(VisualStyle::new().typography(font.clone()))
                        .with_state_style(
                            ControlState::Hovered,
                            VisualStyle::new().typography(font),
                        ),
                ],
            )
        }
    }
}

#[rustnative_web::client]
pub mod names {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    /// `rn` is the runtime's name in the generated module, so it is written
    /// as another.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Names {
        pub said: Vec<String>,
    }

    fn rn(number: i32) -> i32 {
        number + 1
    }

    fn rn_(number: i32) -> i32 {
        number * 10
    }

    impl Names {
        pub fn update(&mut self, event: Event, _fx: &mut Effects<()>) {
            match event {
                Event::Click { target } if target == NodeId::from_key("functions") => {
                    self.said.push(format!("{} {}", rn(4), rn_(4)));
                }
                Event::Click { target } if target == NodeId::from_key("variables") => {
                    let rn = 3;
                    let rn_ = 7;
                    self.said.push(format!("{} {}", rn, rn_));
                }
                _ => {}
            }
        }

        pub fn view(&self) -> Node {
            Node::label("said", self.said.join(", "))
        }
    }
}

/// Polls a future that is ready at once (an effect run with no services).
fn ready<T>(future: Pin<Box<dyn Future<Output = T> + Send>>) -> T {
    let mut future = future;
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("an effect with no services was not ready"),
    }
}

fn realize<S: ClientLogic>(state: &S) -> Value {
    let view = state.view();
    let mut sheet = StyleSheet::new();
    let element = Realizer::new(&mut sheet, "i0-", &view).root(&view);
    json!({ "element": serde_json::to_value(element).unwrap(), "rules": sheet.entries() })
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}

/// Runs `events` natively: after each, the state, the realized view, the
/// effects requested, and a panic's message if one happened.
fn native<S: ClientLogic + std::panic::UnwindSafe>(
    initial: S,
    events: &[Event],
    init: bool,
) -> Vec<Value> {
    let mut state = initial;
    let mut out = Vec::new();
    let step = |state: &mut S, run: &mut dyn FnMut(&mut S, &mut Effects<S::Message>)| -> Value {
        let mut fx = Effects::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(state, &mut fx)));
        let mut kinds = Vec::new();
        let mut messages = Vec::new();
        for effect in fx.take() {
            kinds.push(json!([effect.kind, effect.args.clone()]));
            messages.push(effect);
        }
        let mut record = json!({
            "state": serde_json::to_value(&*state).unwrap(),
            "view": realize(state),
            "effects": kinds,
            "panic": result.err().map(panic_message),
        });
        // Answer what a host with no services answers: a call or a load
        // fails, a timer fires.
        let services = Services::default();
        let mut replies = Vec::new();
        for effect in messages {
            if let Some(task) = effect.perform(&services) {
                if let Some(message) = ready(task) {
                    replies.push(message);
                }
            }
        }
        let mut after = Vec::new();
        for reply in replies {
            let mut fx = Effects::new();
            state.message(reply, &mut fx);
            after.push(
                json!({ "state": serde_json::to_value(&*state).unwrap(), "view": realize(state) }),
            );
        }
        record["replies"] = Value::Array(after);
        record
    };
    if init {
        out.push(step(&mut state, &mut |state, fx| state.init(fx)));
    }
    for event in events {
        let event = event.clone();
        out.push(step(&mut state, &mut |state, fx| state.update(event.clone(), fx)));
    }
    out
}

const HARNESS: &str = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
const input = JSON.parse(readFileSync(process.argv[2], "utf8"));
const loaded = await import(pathToFileURL(input.module).href);
const module = loaded.default(rn, input.fns);
// `update`, `message` and `init` return the state after the call (`*self = ..`).
let state = input.state;
const keep = (next) => { if (next !== undefined) state = next; };
const realize = () => { const { element, sheet } = rn.realize(module.view(state), "i0-"); return { element, rules: sheet.entries() }; };
const out = [];
const step = (run) => {
  const effects = [];
  const fx = new Proxy({}, { get: (_, kind) => (...args) => effects.push([kind, args]) });
  let panic = null;
  try { run(fx); } catch (error) { if (error instanceof rn.Panic) panic = error.message; else throw error; }
  const record = { state: JSON.parse(JSON.stringify(state)), view: realize(),
    effects: effects.map(([kind, args]) => [kind, kindArgs(kind, args)]), panic };
  const replies = [];
  for (const [kind, args] of effects) {
    let message;
    if (kind === "call") message = args[2]({ Err: { Transport: "no HTTP service" } });
    else if (kind === "after") message = args[1];
    else if (NO_SERVICES[kind]) message = NO_SERVICES[kind](args);
    else continue;
    keep(module.message(state, message, new Proxy({}, { get: () => () => {} })));
    replies.push({ state: JSON.parse(JSON.stringify(state)), view: realize() });
  }
  record.replies = replies;
  out.push(record);
};
// What a host with no services answers each capability with.
const UNAVAILABLE = "Unavailable";
const NO_SERVICES = {
  httpGet: (args) => args[1]({ Err: UNAVAILABLE }),
  httpPost: (args) => args[2]({ Err: UNAVAILABLE }),
  share: (args) => args[3]({ Err: UNAVAILABLE }),
  locate: (args) => args[0]({ Err: UNAVAILABLE }),
  permission: (args) => args[1]("Unsupported"),
  requestPermission: (args) => args[1]("Unsupported"),
  store: (args) => args[2]({ Err: UNAVAILABLE }),
  load: (args) => args[1]({ Err: UNAVAILABLE }),
  openFile: (args) => args[1]({ Err: UNAVAILABLE }),
  saveFile: (args) => args[2]({ Err: UNAVAILABLE }),
  dbPut: (args) => args[3]({ Err: UNAVAILABLE }),
  dbGet: (args) => args[2]({ Err: UNAVAILABLE }),
  cachePut: (args) => args[1]({ Err: UNAVAILABLE }),
  cacheGet: (args) => args[1]({ Err: UNAVAILABLE }),
  readClipboard: (args) => args[0]({ Err: UNAVAILABLE }),
  socketOpen: (args) => args[2]({ Failed: "this capability is not available on this platform" }),
  worker: (args) => args[2]({ Err: UNAVAILABLE }),
  online: (args) => args[0](true),
  media: (args) => args[2]({ Err: UNAVAILABLE }),
  bluetooth: (args) => args[1]({ Err: UNAVAILABLE }),
  sensor: (args) => args[1]({ Err: UNAVAILABLE }),
  capabilities: (args) => args[0]([]),
};
// The arguments the Rust side records (functions and messages are not data).
function kindArgs(kind, args) {
  switch (kind) {
    case "call": return [input.paths[args[0]] ?? args[0], args[1]];
    case "after": return [args[0]];
    case "load": return [args[0]];
    default: return args.filter((arg) => typeof arg !== "function");
  }
}
if (input.init && module.init) step((fx) => keep(module.init(state, fx)));
for (const event of input.events) step((fx) => keep(module.update(state, event, fx)));
process.stdout.write(JSON.stringify(out));
"#;

fn javascript<S: ClientLogic>(initial: &S, events: &[Event], init: bool) -> Option<Vec<Value>> {
    // One of its own for each call: tests of one module run side by side.
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let node = rustnative_web_testing::find_node()?;
    let module = S::MODULE;
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!(
        "rn-subset-{}-{}-{call}",
        std::process::id(),
        module.name
    ));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("rn.mjs"), rustnative_web::runtime::RUNTIME_JS).unwrap();
    let module_path = directory.join(format!("{}.mjs", module.name));
    std::fs::write(&module_path, module.js).unwrap();
    std::fs::write(directory.join("harness.mjs"), HARNESS).unwrap();
    let fns: serde_json::Map<String, Value> =
        module.server_fns.iter().map(|(name, path)| ((*name).to_owned(), json!(path))).collect();
    let paths: serde_json::Map<String, Value> =
        module.server_fns.iter().map(|(_, path)| ((*path).to_owned(), json!(path))).collect();
    let input = json!({
        "module": module_path,
        "fns": fns,
        "paths": paths,
        "state": serde_json::to_value(initial).unwrap(),
        "events": events.iter().map(|event| event_json(event).expect("a browser event")).collect::<Vec<_>>(),
        "init": init,
    });
    let input_path = directory.join("input.json");
    std::fs::write(&input_path, input.to_string()).unwrap();
    let output = std::process::Command::new(node)
        .arg(directory.join("harness.mjs"))
        .arg(&input_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the generated module failed in Node:\n{}\n--- module ---\n{}",
        String::from_utf8_lossy(&output.stderr),
        module.js
    );
    Some(serde_json::from_slice::<Value>(&output.stdout).unwrap().as_array().unwrap().clone())
}

fn sorted_rules(value: &mut Value) {
    if let Some(rules) = value.pointer_mut("/view/rules").and_then(Value::as_array_mut) {
        rules.sort_by_key(ToString::to_string);
    }
    if let Some(replies) = value.get_mut("replies").and_then(Value::as_array_mut) {
        for reply in replies {
            sorted_rules(reply);
        }
    }
}

/// JavaScript has one kind of number: `0.0` is written `0`.
fn one_kind_of_number(value: &mut Value) {
    match value {
        Value::Number(number) => {
            if let Some(whole) = number.as_f64().filter(|it| number.is_f64() && it.fract() == 0.0) {
                *value = json!(whole as i64);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(one_kind_of_number),
        Value::Object(fields) => fields.values_mut().for_each(one_kind_of_number),
        _ => {}
    }
}

fn agree<S: ClientLogic + std::panic::UnwindSafe>(initial: S, events: &[Event], init: bool) {
    let Some(js) = javascript(&initial, events, init) else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    };
    let rust = native(initial, events, init);
    assert_eq!(rust.len(), js.len());
    for (index, (mut rust, mut js)) in rust.into_iter().zip(js).enumerate() {
        sorted_rules(&mut rust);
        sorted_rules(&mut js);
        one_kind_of_number(&mut rust);
        one_kind_of_number(&mut js);
        for field in ["panic", "state", "effects", "view", "replies"] {
            assert!(
                rust[field] == js[field],
                "{} step {index}, {field}:\n  rust: {}\n  js:   {}\n--- module ---\n{}",
                S::MODULE.name,
                rust[field],
                js[field],
                S::MODULE.js
            );
        }
    }
}

fn click(key: &str) -> Event {
    Event::Click { target: NodeId::from_key(key) }
}

fn text(key: &str, value: &str) -> Event {
    Event::TextChanged { target: NodeId::from_key(key), value: value.to_owned() }
}

#[test]
fn a_todo_list_agrees_in_both_languages() {
    let events = vec![
        click("add"),
        text("draft", "  Buy milk  "),
        click("add"),
        text("draft", "Walk the dog"),
        Event::KeyDown {
            target: Some(NodeId::from_key("draft")),
            key: KeyCode::Enter,
            modifiers: KeyModifiers::default(),
        },
        Event::Toggled { target: NodeId::from_key("item-0"), on: true },
        Event::TabSelected { target: NodeId::from_key("filter"), index: 1 },
        Event::TabSelected { target: NodeId::from_key("filter"), index: 2 },
        click("clear"),
        Event::TabSelected { target: NodeId::from_key("filter"), index: 0 },
    ];
    agree(todo::Todo::default(), &events, false);
}

#[test]
fn numbers_text_and_control_flow_agree_including_their_failures() {
    let initial =
        numbers::Numbers { a: 7, b: 9_007_199_254_740_000, x: 1.0, small: 3, ..Default::default() };
    let events = vec![
        click("arith"),
        click("format"),
        text("t", "  héllo wörld  "),
        click("text"),
        text("t", "-42"),
        click("text"),
        click("collections"),
        click("flow"),
        click("cast"),
        click("arith"),
        click("overflow"),
        click("overflow"),
        click("divide"),
        click("index"),
    ];
    agree(initial, &events, false);
}

// U46's open point: what a person types past ±(2⁵³ − 1) is an `Err` the
// application shows, in both languages, and no panic
// (`client::parse_tests` holds the Rust side to that).
#[test]
fn a_number_too_large_for_the_browser_is_refused_alike() {
    let mut events = Vec::new();
    for typed in [
        "9007199254740991",
        "9007199254740992",
        "-9007199254740991",
        "-9007199254740992",
        "9223372036854775807",
        "18446744073709551615",
        "18446744073709551616",
        "+5",
        "-",
        "",
    ] {
        events.extend([text("t", typed), click("whole")]);
    }
    agree(numbers::Numbers::default(), &events, false);
}

#[test]
fn an_element_inside_a_canvas_is_acted_on_alike() {
    let act = |element: Option<&str>, action| Event::AccessibilityAction {
        target: NodeId::from_key("chart"),
        element: element.map(NodeId::from_key),
        action,
    };
    let events = vec![
        act(Some("bar-1"), rustnative_core::AccessibleAction::Invoke),
        act(Some("bar-2"), rustnative_core::AccessibleAction::ScrollIntoView),
        act(None, rustnative_core::AccessibleAction::Toggle),
    ];
    agree(numbers::Numbers::default(), &events, false);
}

// L7-F10
#[test]
fn a_function_named_as_the_runtime_is_not_the_one_named_with_an_underscore() {
    agree(names::Names::default(), &[click("functions"), click("variables")], false);
}

#[test]
fn effects_are_requested_and_answered_alike() {
    let events = vec![click("tick"), click("ask"), click("go"), click("tick")];
    agree(effects::Effectful::default(), &events, true);
}

/// Names of fonts that would add a declaration, a rule, or an element.
const HOSTILE: [&str; 5] = [
    "a} *{color:red} x{",
    "x;background-image:url(/stolen)",
    "x\"; } * { background-image: url(/stolen) } y {",
    "x\\",
    "</style><img src=/stolen>",
];

// L1-F17
#[test]
fn a_font_named_at_run_time_is_written_alike() {
    let names = HOSTILE.iter().chain(&["Inter", "\"A, B\", serif", ""]);
    let events: Vec<Event> = names.map(|name| text("family", name)).collect();
    agree(typeset::Typeset { family: "Black & White, serif".to_owned() }, &events, false);
}

// L1-F17: the family of a client module's text was written into the page's
// style as it was, so a `}` in it began rules for every element.
#[test]
fn a_font_named_in_the_browser_adds_no_declaration() {
    use rustnative_web_testing::{Response, StaticServer, browser_or_skip};
    let Some(browser) = browser_or_skip("a_font_named_in_the_browser_adds_no_declaration") else {
        return;
    };
    let module = <typeset::Typeset as ClientLogic>::MODULE;
    let server = StaticServer::start().unwrap();
    server.set("/rn.js", Response::ok("text/javascript", rustnative_web::runtime::RUNTIME_JS));
    server.set("/typeset.js", Response::ok("text/javascript", module.js));
    for name in HOSTILE {
        let island = json!({
            "i": 0, "kind": "client", "name": module.name, "m": "/typeset.js", "fresh": true,
            "s": { "family": name },
        });
        let data = json!({ "config": { "version": "v1" }, "islands": [island] });
        let data = data.to_string().replace('<', "\\u003c");
        let html = format!(
            "<!doctype html><html lang=\"en\" data-rn-build=\"v1\"><head><meta charset=\"utf-8\"><title>t</title>\
             <link rel=\"icon\" href=\"data:,\"></head><body><div data-rn-i=\"0\"></div>\
             <script type=\"application/json\" id=\"rn-data\">{data}</script>\
             <script type=\"module\" src=\"/rn.js\"></script></body></html>"
        );
        server.set("/", Response::ok("text/html; charset=utf-8", html));
        let page = browser.page().unwrap();
        page.goto(&server.url("/")).unwrap();
        let wait = std::time::Duration::from_secs(10);
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", wait).unwrap();
        let shown = page
            .eval(
                "(() => { const style = getComputedStyle(document.getElementById('i0-sample')); \
                 const other = getComputedStyle(document.body); \
                 return [style.backgroundImage, style.fontSize, style.fontFamily, other.color]; })()",
            )
            .unwrap();
        assert_eq!(shown[3], json!("rgb(0, 0, 0)"), "a rule for others from {name}: {shown}");
        assert_eq!([&shown[0], &shown[1]], [&json!("none"), &json!("18px")], "{name}: {shown}");
        let families = rustnative_style::family::parse_families(shown[2].as_str().unwrap());
        let named = rustnative_style::family::FontFamily::Named(name.to_owned());
        assert_eq!(families, Ok(vec![named]), "{name}: {shown}");
    }
}

#[test]
fn pointers_wheels_compositions_and_capabilities_agree() {
    use rustnative_core::{
        ClipboardAction, Composition, Point, PointerButton, PointerButtons, PointerEvent,
        PointerKind, WheelDelta,
    };
    let sample = |x: i32, y: i32| {
        PointerEvent::new(7, PointerKind::Pen, Point::new(x, y), std::time::Duration::ZERO)
            .with_buttons(PointerButtons::none().with(PointerButton::Primary))
            .with_modifiers(KeyModifiers { shift: true, ..KeyModifiers::default() })
    };
    let pad = || NodeId::from_key("pad");
    let events = vec![
        Event::PointerDown {
            target: pad(),
            pointer: sample(10, 20).with_button(PointerButton::Primary),
        },
        Event::PointerMove { target: pad(), pointer: sample(250, -5) },
        Event::PointerUp { target: pad(), pointer: sample(250, -5).with_pressure(0.5) },
        Event::Wheel { target: pad(), delta: WheelDelta::Lines { x: 0, y: 240 } },
        Event::Wheel { target: pad(), delta: WheelDelta::Pixels { x: -3, y: 17 } },
        Event::Composition { target: None, composition: Composition::Started },
        Event::Composition {
            target: None,
            composition: Composition::Updated { text: "にほ".into(), cursor: 2 },
        },
        Event::Composition {
            target: None,
            composition: Composition::Committed { text: "日本".into() },
        },
        Event::Clipboard {
            target: None,
            action: ClipboardAction::Paste { text: Some("pasted".into()) },
        },
        Event::Clipboard { target: None, action: ClipboardAction::Copy },
        Event::Clipboard { target: None, action: ClipboardAction::PasteFailed },
        click("where"),
        click("may"),
        click("socket"),
        click("caps"),
    ];
    agree(gestures::Gestures::default(), &events, false);
}

// L7-F12: in the browser `b.top = 9` changed the value `b` was copied from,
// and one layout's `width` every layout made from the same base.
#[test]
fn a_copy_of_a_value_from_outside_the_module_is_its_own() {
    let spot = outside::Spot { x: 3, y: 4 };
    let start = copied::Copied { log: Vec::new(), spot, kept: spot };
    agree(start, &[click("a"), click("b"), click("c")], false);
}

// L7-F12: whether a framework type is `Copy` is asked of the type. And web
// review 3: each has the path the translator gives it.
#[test]
fn every_framework_type_is_copied_as_rust_copies_it() {
    struct Of<T>(std::marker::PhantomData<T>);
    trait Copied {
        fn is_copy(&self) -> bool;
    }
    trait Moved {
        fn is_copy(&self) -> bool;
    }
    impl<T: Copy> Copied for Of<T> {
        fn is_copy(&self) -> bool {
            true
        }
    }
    // Asked only where the other does not hold: it needs a reference more.
    impl<T> Moved for &Of<T> {
        fn is_copy(&self) -> bool {
            false
        }
    }
    macro_rules! types {
        ($($ty:path,)*) => {
            [$((
                stringify!($ty).replace(' ', ""),
                (&Of::<$ty>(std::marker::PhantomData)).is_copy(),
            )),*]
        };
    }
    let rust: std::collections::BTreeMap<String, bool> = types![
        rustnative_core::Node,
        rustnative_core::NodeId,
        rustnative_core::RelationTarget,
        rustnative_core::Event,
        rustnative_core::KeyCode,
        rustnative_core::KeyModifiers,
        rustnative_core::CalendarDate,
        rustnative_core::Lifecycle,
        rustnative_core::LayoutStyle,
        rustnative_core::SizeMode,
        rustnative_core::EdgeInsets,
        rustnative_core::Margin,
        rustnative_core::Constraints,
        rustnative_core::Alignment,
        rustnative_core::Overflow,
        rustnative_core::LayoutDirection,
        rustnative_core::GridPlacement,
        rustnative_core::ColumnStyle,
        rustnative_core::RowStyle,
        rustnative_core::GridStyle,
        rustnative_core::Track,
        rustnative_core::VirtualListStyle,
        rustnative_core::ItemExtent,
        rustnative_core::Axis,
        rustnative_core::AccessibilityInfo,
        rustnative_core::AccessibilityRole,
        rustnative_core::AccessibleAction,
        rustnative_core::CheckedState,
        rustnative_core::LiveRegion,
        rustnative_core::VisualStyle,
        rustnative_core::Color,
        rustnative_core::Typography,
        rustnative_core::ControlState,
        rustnative_core::Cursor,
        rustnative_core::InputInterest,
        rustnative_core::GesturePolicy,
        rustnative_core::Control,
        rustnative_core::DeclarationSet,
        rustnative_core::server_fn::ServerFnError,
        std::num::ParseIntError,
        std::num::ParseFloatError,
        std::str::ParseBoolError,
        rustnative_core::PointerEvent,
        rustnative_core::Point,
        rustnative_core::PointerKind,
        rustnative_core::PointerButton,
        rustnative_core::PointerButtons,
        rustnative_core::WheelDelta,
        rustnative_core::Composition,
        rustnative_core::ClipboardAction,
        rustnative_web::capability::CapabilityError,
        rustnative_web::capability::Position,
        rustnative_web::capability::PermissionState,
        rustnative_web::capability::FileData,
        rustnative_web::capability::SocketEvent,
    ]
    .into_iter()
    .collect();
    let translator: std::collections::BTreeMap<String, bool> = rustnative_webgen::framework_types()
        .map(|(name, copy)| (rustnative_webgen::framework_path(name), copy))
        .collect();
    assert_eq!(translator, rust);
}
