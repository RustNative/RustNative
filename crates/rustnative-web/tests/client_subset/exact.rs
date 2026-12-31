//! What the translator must write exactly or refuse: each module holds a
//! form whose JavaScript once ran and meant something else than its Rust.

use rustnative_core::{ClipboardAction, Event};

use super::{agree, click, text};

/// Alternatives inside another pattern (web review 4).
#[rustnative_web::client]
pub mod alternatives {
    use rustnative_core::{Event, KeyCode, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Alternatives {
        pub log: Vec<String>,
        pub pressed: i32,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Move {
        By { x: i32, y: i32 },
        To(i32, i32),
        Stay,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    fn name(step: &Move) -> &'static str {
        match step {
            Move::By { x: 1 | 2, y: 3 } => "by one or two, three",
            Move::To(1 | 2, 3 | 4) => "to",
            Move::Stay | Move::By { x: 0, .. } => "stay",
            _ => "other",
        }
    }

    impl Alternatives {
        pub fn update(&mut self, event: Event, _fx: &mut Effects<Msg>) {
            if let Event::KeyDown { repeated: true, .. } = event {
                self.log.push("held".to_owned());
            }
            if let Event::KeyDown { key: KeyCode::Enter | KeyCode::Space, repeated, .. } = event {
                self.log.push(format!("{repeated}"));
                self.pressed += 1;
            }
            for pair in [(1, 3), (1, 9), (2, 3), (9, 3)] {
                self.log.push(format!("{}", matches!(pair, (1 | 2, 3))));
                let (1 | 2, _) = pair else {
                    self.log.push("else".to_owned());
                    continue;
                };
                self.log.push("let".to_owned());
            }
            for step in [
                Move::By { x: 1, y: 3 },
                Move::By { x: 2, y: 9 },
                Move::By { x: 0, y: 9 },
                Move::To(9, 4),
                Move::To(2, 4),
                Move::Stay,
            ] {
                self.log.push(name(&step).to_owned());
            }
            for some in [Some(1), Some(5), None] {
                if let Some(1 | 5..=6) = some {
                    self.log.push("some".to_owned());
                }
                #[allow(
                    clippy::wildcard_in_or_patterns,
                    reason = "an alternative that matches everything is one of the cases"
                )]
                match (some, self.pressed) {
                    (Some(1) | _, 0) => self.log.push("none pressed".to_owned()),
                    _ => self.log.push("pressed".to_owned()),
                }
            }
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn alternatives_inside_a_pattern_agree() {
    use rustnative_core::{Event, KeyCode, KeyModifiers};
    let modifiers = KeyModifiers::default();
    let events = [
        click("a"),
        Event::key_down(None, KeyCode::Space, modifiers),
        Event::KeyDown { target: None, key: KeyCode::Space, modifiers, repeated: true },
        Event::KeyUp { target: None, key: KeyCode::Space, modifiers },
        Event::key_down(None, KeyCode::Tab, modifiers),
    ];
    agree(alternatives::Alternatives::default(), &events, false);
}

/// Constants in patterns (web review 5).
#[rustnative_web::client]
pub mod named {
    use rustnative_core::{
        AccessibleAction, CheckedState, ClipboardAction, ControlState, Event, KeyCode, LiveRegion,
        Node,
    };
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    const LIMIT: i32 = 3;
    const LAST: i32 = 9;
    const HOME: &str = "home";
    const ORIGIN: (i32, i32) = (0, 0);
    const FIRST: Stage = Stage::Asked { by: 1 };
    const HALF: f64 = 0.5;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum Stage {
        Asked { by: i32 },
        Done,
    }
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Named {
        pub log: Vec<String>,
        pub typed: String,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    fn number(n: i32) -> &'static str {
        match n {
            LIMIT => "limit",
            4..=LAST => "up to the last",
            i32::MAX => "greatest",
            i32::MIN..=-1 => "less than none",
            _ => "other",
        }
    }

    fn stage(stage: Stage) -> &'static str {
        match stage {
            FIRST => "first",
            Stage::Done => "done",
            Stage::Asked { .. } => "asked",
        }
    }

    fn state(state: ControlState) -> &'static str {
        match state {
            ControlState::Hovered => "hovered",
            ControlState::Disabled => "disabled",
            _ => "normal",
        }
    }

    impl Named {
        pub fn update(&mut self, event: Event, _fx: &mut Effects<Msg>) {
            if let Event::Clipboard { action: ClipboardAction::PasteFailed, .. } = &event {
                self.log.push("not pasted".to_owned());
            }
            if let Event::TextChanged { value, .. } = event {
                self.typed = value;
            }
            for one in [ClipboardAction::Copy, ClipboardAction::Cut, ClipboardAction::PasteFailed] {
                self.log.push(format!("{}", matches!(one, ClipboardAction::PasteFailed)));
            }
            for n in [LIMIT, LAST, 4, i32::MAX, i32::MIN, 0] {
                self.log.push(number(n).to_owned());
                self.log.push(format!("{}", matches!(Some(n), Some(LIMIT | LAST))));
            }
            for one in [FIRST, Stage::Asked { by: 2 }, Stage::Done] {
                self.log.push(stage(one).to_owned());
            }
            for one in [ControlState::Hovered, ControlState::Disabled, ControlState::Normal] {
                self.log.push(state(one).to_owned());
            }
            for one in [CheckedState::Checked, CheckedState::Mixed] {
                self.log.push(format!("{}", matches!(one, CheckedState::Checked)));
            }
            for one in [LiveRegion::Off, LiveRegion::Polite] {
                self.log.push(format!("{}", matches!(one, LiveRegion::Off)));
            }
            for one in [AccessibleAction::Invoke, AccessibleAction::Focus] {
                self.log.push(format!("{}", matches!(one, AccessibleAction::Invoke)));
            }
            for one in [KeyCode::Enter, KeyCode::Tab, KeyCode::Character('x')] {
                self.log.push(format!("{}", matches!(one, KeyCode::Enter)));
            }
            let page: &str = &self.typed;
            let at = match page {
                HOME => "at home",
                _ => "away",
            };
            self.log.push(at.to_owned());
            for place in [(0, 0), (0, 1)] {
                self.log.push(format!("{}", matches!(place, ORIGIN)));
            }
            for part in [0.5, 0.25, f64::INFINITY] {
                self.log.push(format!("{}", matches!(part, HALF | f64::INFINITY)));
            }
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_constant_in_a_pattern_is_compared_alike() {
    let clipboard = |action| Event::Clipboard { target: None, action };
    let events = [
        text("page", "home"),
        text("page", "HOME"),
        clipboard(ClipboardAction::PasteFailed),
        clipboard(ClipboardAction::Copy),
    ];
    agree(named::Named::default(), &events, false);
}

/// `..` in patterns of elements by position (web review 6).
#[rustnative_web::client]
pub mod rest {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Rest {
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Four(i32, i32, i32, i32);

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct One(i32);

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Step {
        Moved(i32, i32, i32, i32),
        Named(String),
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Rest {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            let triple = (1, 2, 3);
            let (.., last) = triple;
            let (first, ..) = triple;
            let (start, .., end) = triple;
            let (x, y, z, ..) = triple;
            let (..) = triple;
            self.log.push(format!("{last} {first} {start} {end} {x} {y} {z}"));
            let four = Four(4, 5, 6, 7);
            let Four(from, .., to, by) = four;
            self.log.push(format!("{from} {to} {by}"));
            for step in [Step::Moved(1, 2, 3, 4), Step::Named("n".to_owned())] {
                match step {
                    Step::Moved(from, .., by) => self.log.push(format!("{from} {by}")),
                    Step::Named(.., name) => self.log.push(name),
                }
            }
            if let One(.., 8) = One(8) {
                self.log.push("eight".to_owned());
            }
            if let Some(.., n) = Some(9) {
                self.log.push(format!("{n}"));
            }
            for (.., n) in [(1, 2, 3), (4, 5, 6)] {
                self.log.push(format!("{n}"));
            }
            let lasts: Vec<i32> = [(1, 2, 3)].iter().map(|(.., n)| *n).collect();
            self.log.push(format!("{}", lasts[0]));
            let mut pairs = vec![(1, 2, 3)];
            pairs.push((4, 5, 6));
            if let Some((.., n)) = pairs.get_mut(0) {
                *n += 10;
            }
            self.log.push(format!("{} {}", pairs[0].1, pairs[0].2));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn the_elements_after_a_rest_pattern_count_from_the_end() {
    agree(rest::Rest::default(), &[click("a")], false);
}

/// Two server functions of one name.
pub mod notes {
    pub struct Remove;
    impl rustnative_core::server_fn::ServerFn for Remove {
        const PATH: &'static str = "notes/remove";
        type Input = i64;
        type Output = i64;
    }
}

pub mod users {
    pub struct Remove;
    impl rustnative_core::server_fn::ServerFn for Remove {
        const PATH: &'static str = "users/remove";
        type Input = i64;
        type Output = i64;
    }

    /// The name of a type the module below has too.
    #[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
    pub struct Click {
        pub at: i32,
    }
}

/// Paths whose last names are something else's too (web review 3).
#[rustnative_web::client]
pub mod namesakes {
    use super::{notes, users};
    use rustnative_core::server_fn::ServerFnError;
    use rustnative_core::{Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    /// Named like a type and a variant of the framework.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Event {
        Click { count: u8 },
        TextChanged(u8, u8),
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Click {
        pub count: i32,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Namesakes {
        pub log: Vec<String>,
        pub last: Event,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {
        Removed(Result<i64, ServerFnError>),
    }

    impl Event {
        fn next(&self) -> Self {
            match self {
                Self::Click { count } => Self::TextChanged(*count, 1),
                self::Event::TextChanged(a, b) => Self::Click { count: a + b },
            }
        }
    }

    impl Namesakes {
        pub fn update(&mut self, event: rustnative_core::Event, fx: &mut Effects<Msg>) {
            if let rustnative_core::Event::Click { target } = event {
                self.log.push(format!("{}", target == NodeId::from_key("a")));
                fx.call::<notes::Remove>(1, Msg::Removed);
                fx.call::<users::Remove>(1, Msg::Removed);
                fx.call::<notes::Remove>(2, Msg::Removed);
            }
            self.last = self.last.next();
            let own = Click { count: 1 };
            let other: users::Click = users::Click { at: 2 };
            let at: i32 = other.at;
            self.log.push(format!("{} {at}", own.count));
        }

        pub fn message(&mut self, message: Msg, _fx: &mut Effects<Msg>) {
            let Msg::Removed(answer) = message;
            self.log.push(format!("{}", answer.is_ok()));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_path_means_what_it_names_and_not_what_shares_its_last_name() {
    let last = namesakes::Event::Click { count: 1 };
    let start = namesakes::Namesakes { log: Vec::new(), last };
    agree(start, &[click("a"), click("b"), click("a")], false);
}

/// Values that began as a constant and are written into (web review 7).
#[rustnative_web::client]
pub mod constants {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Draft {
        pub title: String,
        pub rows: Vec<i32>,
        pub tags: Vec<Vec<i32>>,
    }

    const EMPTY: Draft = Draft { title: String::new(), rows: Vec::new(), tags: Vec::new() };
    const NONE: Vec<i32> = Vec::new();
    const MAYBE: Option<Vec<i32>> = Some(Vec::new());
    const PAIRS: [(i32, i32); 2] = [(1, 2), (3, 4)];
    const NAMES: &[&str] = &["a", "b"];
    const ALSO: Draft = EMPTY;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Constants {
        pub log: Vec<String>,
        pub draft: Draft,
        pub rows: Vec<i32>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Draft {
        fn total(&self) -> usize {
            self.rows.len() + self.title.len() + self.tags.len()
        }

        fn with(mut self, row: i32) -> Self {
            self.rows.push(row);
            self
        }
    }

    fn filled(mut draft: Draft) -> usize {
        draft.rows.push(1);
        draft.rows.len()
    }

    fn empty() -> Draft {
        EMPTY
    }

    impl Constants {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.draft = EMPTY;
            self.draft.rows.push(1);
            self.draft.tags.push(NONE);
            self.draft.tags[0].push(2);
            self.rows = EMPTY.rows;
            self.rows.push(3);
            let mut bound = NONE;
            bound.push(4);
            let mut again = if bound.is_empty() { bound } else { NONE };
            again.push(5);
            let mut given = empty();
            given.rows.push(6);
            let more: Draft = EMPTY.with(7);
            let filled = filled(EMPTY);
            self.log.push(format!("{} {} {filled}", more.rows.len(), given.rows.len()));
            match EMPTY {
                Draft { mut rows, title, .. } if title.is_empty() => rows.push(8),
                _ => self.log.push("a title".to_owned()),
            }
            let Draft { mut rows, .. } = EMPTY;
            rows.push(9);
            if let Some(mut list) = MAYBE {
                list.push(10);
            }
            let mut held = MAYBE.unwrap_or_default();
            held.push(11);
            let mut drafts = vec![EMPTY; 2];
            drafts[0].rows.push(12);
            drafts.push(ALSO);
            drafts[2].rows.push(13);
            for mut pair in PAIRS {
                pair.0 += 1;
                self.log.push(format!("{}", pair.0));
            }
            let part = Draft { title: "t".to_owned(), ..EMPTY };
            let kept: Option<Draft> = if self.rows.len() > 9 { None } else { Some(part) };
            let mut whole = kept.unwrap_or(EMPTY);
            whole.rows.push(14);
            let now = [
                EMPTY.total(),
                ALSO.total(),
                NONE.len(),
                MAYBE.unwrap_or_default().len(),
                drafts[1].rows.len(),
                NAMES.iter().map(|name| name.len()).sum(),
            ];
            for count in now {
                self.log.push(format!("{count}"));
            }
            self.log.push(format!("{} {}", PAIRS[0].0, PAIRS[1].0));
            self.log.push(format!("{} {}", self.draft == EMPTY, NAMES.contains(&"b")));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn what_is_written_into_a_value_never_changes_the_constant_it_was() {
    let draft = constants::Draft { title: "old".into(), rows: vec![1], tags: Vec::new() };
    let start = constants::Constants { log: Vec::new(), draft, rows: Vec::new() };
    agree(start, &[click("new"), click("new")], false);
}

/// Float literals whose type is decided somewhere else (web review 8).
#[rustnative_web::client]
#[allow(
    clippy::float_cmp,
    clippy::excessive_precision,
    clippy::unnecessary_cast,
    reason = "what the module is about"
)]
pub mod floats {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    const TENTH: f32 = 0.1;
    const SAME: bool = 0.1 == TENTH;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Floats {
        pub log: Vec<String>,
        pub scale: f32,
        pub wide: f64,
        pub count: i32,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    fn part(scale: f32) -> f32 {
        let part = 0.7;
        if scale > 0.05 { part } else { 0.7 * scale }
    }

    impl Floats {
        fn note(&mut self, name: &str, text: String) {
            self.log.push(format!("{name} {text}"));
        }

        pub fn update(&mut self, event: Event, _fx: &mut Effects<Msg>) {
            if let Event::Click { target } = event {
                if target == NodeId::from_key("float") {
                    assert!(self.scale > 0.25);
                }
                if target == NodeId::from_key("count") {
                    assert!(self.count + 1 > 25, "{} is too few", self.count);
                }
            }
            let scale = self.scale;
            self.note("left", format!("{} {}", 0.1 == scale, 0.1 < scale));
            self.note("product", format!("{} {}", 0.1 * scale, 1.0 / 3.0 * scale));
            let third = 1.0 / 3.0;
            self.note("before", format!("{third}"));
            self.note("after", format!("{}", third * scale));
            let step = 0.1;
            self.scale += step;
            self.note("step", format!("{} {}", self.scale, step * 3.0));
            let list = [0.1, 0.2, 0.7];
            let sum: f32 = list.iter().sum();
            self.note("sum", format!("{sum}"));
            let folded = list.iter().fold(0.0, |sum, part| sum + part * scale);
            self.note("fold", format!("{folded}"));
            let pick = if scale > 0.2 { 0.1 } else { scale };
            self.note("pick", format!("{}", pick * 3.0));
            let mut turns = 0;
            let found = loop {
                turns += 1;
                if turns > self.count {
                    break 0.1;
                }
                if turns > 5 {
                    break scale;
                }
            };
            let chosen = match turns {
                9 => 0.2,
                4 => 0.1,
                _ => scale,
            };
            self.note("found", format!("{} {}", found * 3.0, chosen * 3.0));
            let (low, high) = (0.1, 0.9);
            let pair: (f32, f64) = (low, high);
            self.note("pair", format!("{} {} {}", low * 3.0, high * 3.0, pair.0 == low));
            self.note("part", format!("{} {}", part(scale), part(0.01)));
            let some = if turns > 99 { None } else { Some(0.3) };
            self.note("some", format!("{}", some.unwrap_or(scale) * 3.0));
            self.note("wide", format!("{} {}", 0.1 * self.wide, 0.1 + 0.2));
            self.note("cast", format!("{} {}", (third * 1.0e8) as i32, 0.1 as f32 as f64));
            self.note("whole", format!("{}", 16_777_217_f32));
            self.note("near", format!("{}", 1.000_000_059_604_644_775_390_625_000_001_f32));
            self.note("greater", format!("{} {}", scale.max(0.1), 0.1_f32.min(scale)));
            self.note("same", format!("{} {}", SAME, 0.1 == TENTH));
            for angle in [0.1, 1.1, 2.3, 57.0, 123.456] {
                let wide = angle * self.wide;
                self.note("wide", format!("{} {}", wide.to_degrees(), wide.to_radians()));
            }
            for angle in [0.1, 1.1, 2.3, 57.0, 123.456] {
                let small = angle * scale;
                self.note("small", format!("{} {}", small.to_degrees(), small.to_radians()));
            }
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_float_literal_is_of_the_type_that_rust_gives_it() {
    let start = floats::Floats { log: Vec::new(), scale: 0.1, wide: 1.7, count: 3 };
    agree(start, &[click("a"), click("b"), click("count"), click("float")], false);
}

/// Types beside the state type that have its methods' names (web review 14).
#[rustnative_web::client]
pub mod parts {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Row {
        pub name: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Title {
        pub text: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Parts {
        pub title: Title,
        pub rows: Vec<Row>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {
        Named(String),
    }

    impl Row {
        fn view(&self) -> Node {
            Node::label(self.name.clone(), self.name.clone())
        }
    }

    impl Parts {
        pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {
            if let Event::Click { target } = event
                && target == NodeId::from_key("add")
            {
                self.title.text.push('.');
                fx.after(1, Msg::Named("row".to_owned()));
            }
        }

        pub fn message(&mut self, message: Msg, _fx: &mut Effects<Msg>) {
            let Msg::Named(name) = message;
            self.title.update(name, &mut self.rows);
        }
    }

    impl Parts {
        pub fn view(&self) -> Node {
            let mut nodes = vec![Node::label("title", self.title.text.clone())];
            for row in &self.rows {
                nodes.push(row.view());
            }
            Node::column("root", nodes)
        }
    }

    // The last `update` of the module, whose third parameter is a reference
    // to a type of one parameter as `&mut Effects<Msg>` is.
    impl Title {
        fn update(&mut self, name: String, rows: &mut Vec<Row>) {
            rows.push(Row { name });
            self.text = format!("rows {}", rows.len());
        }
    }
}

#[test]
fn a_part_with_a_view_or_an_update_is_not_the_state() {
    let title = parts::Title { text: "none".into() };
    agree(parts::Parts { title, rows: Vec::new() }, &[click("add"), click("b")], false);
}

/// Constants that need others, in an order of no meaning (web review 15).
#[rustnative_web::client]
pub mod ordered {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    const LAST: i32 = MIDDLE + 1;
    const MIDDLE: i32 = FIRST + STEP;
    const NAMES: [&str; 2] = [NAME, OTHER];
    const LIMITS: Limits = Limits { low: FIRST, high: LAST };
    const CALLED: i32 = doubled(1);
    const MADE: Limits = Limits::made();

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Limits {
        pub low: i32,
        pub high: i32,
    }

    impl Limits {
        const fn made() -> Self {
            Self { low: FACTOR, high: FACTOR }
        }
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Ordered {
        pub log: Vec<String>,
        pub limits: Limits,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    const fn doubled(value: i32) -> i32 {
        if value > FIRST { value } else { FACTOR }
    }

    impl Ordered {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.limits = LIMITS;
            self.log.push(format!("{} {} {}", LAST, MIDDLE, CALLED));
            self.log.push(format!("{} {}", NAMES[0], NAMES[1]));
            self.log.push(format!("{} {}", MADE.low, MADE.high));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }

    const FACTOR: i32 = 2;
    const FIRST: i32 = 1;
    const STEP: i32 = 10;
    const NAME: &str = "name";
    const OTHER: &str = "other";
}

#[test]
fn constants_are_made_in_the_order_they_need_each_other() {
    let limits = ordered::Limits { low: 0, high: 0 };
    agree(ordered::Ordered { log: Vec::new(), limits }, &[click("a")], false);
}

/// Names that Rust reads only with `r#` (web review 17).
#[rustnative_web::client]
pub mod raw {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    const r#LOOP: i32 = 3;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct r#Link {
        pub r#type: String,
        pub r#ref: Option<i32>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Kind {
        r#Plain,
        Typed { r#type: i32, r#in: r#Link },
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Raw {
        pub r#type: String,
        pub r#match: i32,
        pub link: Link,
        pub kind: Kind,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    fn r#yield(r#final: i32) -> i32 {
        let r#try = r#final + LOOP;
        r#try * 2
    }

    impl Raw {
        fn r#move(&self, r#type: &str) -> String {
            format!("{type} {}", self.r#type)
        }

        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.r#match = r#yield(self.r#match);
            self.r#type.push('!');
            let r#type = self.r#move("moved");
            self.link = r#Link { r#type, r#ref: Some(self.r#match) };
            let kind = match &self.kind {
                Kind::Plain => Kind::Typed { r#type: r#LOOP, r#in: self.link.clone() },
                Kind::Typed { r#type, r#in: Link { r#ref, .. } } => {
                    self.log.push(format!("{type} {}", r#ref.unwrap_or(*r#type)));
                    Kind::r#Plain
                }
            };
            self.kind = kind;
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_raw_name_is_the_name_without_its_mark() {
    let start = raw::Raw {
        r#type: "note".into(),
        r#match: 1,
        link: raw::Link { r#type: "none".into(), r#ref: None },
        kind: raw::Kind::Plain,
        log: Vec::new(),
    };
    agree(start, &[click("a"), click("b"), click("c")], false);
}

/// A loop's own counter, and a builder on a name used twice (web review, the
/// small ones).
#[rustnative_web::client]
pub mod counted {
    use rustnative_core::{Event, LayoutStyle, Node, SizeMode};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Counted {
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Counted {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            for mut index in 0..4 {
                index += 1;
                self.log.push(format!("{index}"));
                index *= 10;
                if index > 20 {
                    self.log.push(format!("{index}"));
                }
            }
            for mut index in 1..=2_u8 {
                index += 100;
                self.log.push(format!("{index}"));
            }
            let mut turns = 0;
            let found: i32 = 'turns: loop {
                turns += 1;
                for step in 0..3 {
                    if turns + step > 5 {
                        break 'turns turns * 10 + step;
                    }
                }
            };
            self.log.push(format!("{found}"));
        }

        pub fn view(&self) -> Node {
            let wide = LayoutStyle::default();
            let wide = wide.width(SizeMode::Fill);
            let wide = wide.height(SizeMode::Fixed(20));
            let wide = wide.width(SizeMode::Fixed(10));
            Node::label_with_layout("root", self.log.join("; "), wide)
        }
    }
}

#[test]
fn a_loops_own_variable_and_a_shadowed_builder_agree() {
    agree(counted::Counted { log: Vec::new() }, &[click("a")], false);
}

/// A `match` that is a statement of another one, both through a `&mut`: their
/// blocks had one label, and the module did not load.
#[rustnative_web::client]
#[allow(clippy::single_match, clippy::single_match_else, reason = "what the module is about")]
pub mod nested {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Step {
        Name(String),
        Age(u32),
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Page {
        Edit(Step),
        Done,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Nested {
        pub page: Page,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Nested {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            match self.page {
                Page::Edit(ref mut step) => match step {
                    Step::Name(name) => name.push('!'),
                    Step::Age(age) => match age {
                        3 => self.page = Page::Done,
                        _ => *age += 1,
                    },
                },
                Page::Done => {}
            }
            match &mut self.page {
                Page::Edit(step) => match step {
                    Step::Name(name) => match name.len() {
                        2 => *step = Step::Age(1),
                        _ => {}
                    },
                    Step::Age(age) => *age += 1,
                },
                Page::Done => self.log.push("done".to_owned()),
            }
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_match_directly_inside_another_agrees() {
    let events = [click("a"), click("b"), click("c")];
    for step in [nested::Step::Name("a".to_owned()), nested::Step::Age(1)] {
        let page = nested::Page::Edit(step);
        agree(nested::Nested { page, log: Vec::new() }, &events, false);
    }
}

/// An array's `map` makes an array, and one that is `Copy` is gone over as it
/// was when that began.
#[rustnative_web::client]
#[allow(clippy::explicit_into_iter_loop, reason = "what the module is about")]
pub mod arrays {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct Spot {
        pub x: i32,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Arrays {
        pub cells: [i32; 3],
        pub spots: [Spot; 2],
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Arrays {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.cells = self.cells.map(|cell| cell * 2);
            let words = self.cells.map(|cell| format!("{cell}"));
            self.log.push(format!("{} {}", words.len(), words.join("-")));
            self.log.push(words[2].clone());
            let mut moved = self.spots.map(|spot| spot);
            moved[0].x += 1;
            self.log.push(format!("{} {}", moved[0].x, self.spots[0].x));
            for cell in self.cells {
                self.cells[2] = 9;
                self.log.push(format!("{cell}"));
            }
            for spot in self.spots.into_iter() {
                self.spots[1].x = 50;
                self.log.push(format!("{}", spot.x));
            }
            let doubled = self.spots.map(|spot| {
                self.spots[1].x += 1;
                spot.x * 2
            });
            self.log.push(format!("{} {}", doubled[0], doubled[1]));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn an_array_is_mapped_and_gone_over_alike() {
    let start = arrays::Arrays {
        cells: [1, 2, 3],
        spots: [arrays::Spot { x: 1 }, arrays::Spot { x: 2 }],
        log: Vec::new(),
    };
    agree(start, &[click("a"), click("b")], false);
}

/// An index that does something does it once, in Rust as rewritten and in the
/// browser, and is not read again after what comes later.
#[rustnative_web::client]
// Rust 1.91 says that the write to `pair` inside its index is never read.
#[allow(
    clippy::single_char_add_str,
    clippy::useless_vec,
    unused_assignments,
    reason = "what the module is about"
)]
pub mod places {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Places {
        pub counts: Vec<i32>,
        pub sums: Vec<f64>,
        pub grid: Vec<Vec<i32>>,
        pub table: [[i32; 2]; 2],
        pub queue: Vec<usize>,
        pub turns: usize,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Places {
        fn turn(&mut self) -> usize {
            self.turns += 1;
            self.turns % 2
        }

        fn new_table(&mut self) -> usize {
            self.table = [[10, 20], [30, 40]];
            1
        }

        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.queue.push(0);
            self.queue.push(1);
            self.counts[self.queue.pop().unwrap()] += 5;
            self.counts[self.queue.pop().unwrap_or(0)] -= 1;
            let turn = self.turn();
            self.counts[turn] *= 2;
            let last = self.counts.len() - 1;
            self.counts[last] += 1;
            self.sums[self.queue.len()] += 0.5;
            let mut row = 0_usize;
            self.grid[row][{
                row += 1;
                row
            }] = 5;
            let mut at = 0_usize;
            let was = std::mem::replace(&mut self.counts[at], {
                at += 1;
                40
            });
            self.log.push(format!("{row} {at} {was}"));
            let mut grid = [[0, 0], [0, 0]];
            grid[self.turn()][0] = 1;
            grid[self.turn()][1] += 2;
            self.log.push(format!("{} {} {} {}", grid[0][0], grid[0][1], grid[1][0], grid[1][1]));
            let mut words = vec!["a".to_owned(), "b".to_owned()];
            words[self.turn()].push_str("c");
            self.log.push(format!("{} {}", words.join(" "), self.turns));
            let cell = self.table[self.new_table()][0];
            self.log.push(format!("{cell}"));
            self.table = [[1, 2], [3, 4]];
            let cell = self.table[self.turn()][self.new_table()];
            self.log.push(format!("{cell}"));
            self.table = [[1, 2], [3, 4]];
            let cell = self.table[0][{
                self.table = [[7, 8], [9, 9]];
                1
            }];
            self.log.push(format!("{cell}"));
            let mut pair = [1, 2];
            let one = pair[0]
                + pair[{
                    pair = [7, 8];
                    1
                }];
            self.log.push(format!("{one}"));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn an_index_is_computed_once_and_in_its_turn() {
    let start = places::Places {
        counts: vec![1, 2, 3],
        sums: vec![1.0],
        grid: vec![vec![0, 0], vec![0, 0]],
        table: [[1, 2], [3, 4]],
        queue: Vec::new(),
        turns: 0,
        log: Vec::new(),
    };
    agree(start, &[click("a"), click("b")], false);
}

/// A `Copy` receiver is read before the arguments, which may change the place
/// it came from; what the browser has no use for is still computed.
#[rustnative_web::client]
pub mod receivers {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct Spot {
        pub x: i32,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Receivers {
        pub chosen: Option<i32>,
        pub spot: Option<Spot>,
        pub turns: usize,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Receivers {
        fn turn(&mut self) -> usize {
            self.turns += 1;
            self.turns % 2
        }

        fn drop_chosen(&mut self) -> i32 {
            self.chosen = None;
            self.spot = None;
            7
        }

        fn drop_spot(&mut self) -> Spot {
            if let Some(spot) = &mut self.spot {
                spot.x += 100;
            }
            Spot { x: 7 }
        }

        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            let (chosen, spot) = (self.chosen, self.spot);
            let first = self.chosen.unwrap_or(self.drop_chosen());
            self.chosen = chosen;
            let second = self.chosen.map_or(self.drop_chosen(), |it| it + 1);
            self.chosen = chosen;
            let other = self.chosen.or(Some(self.drop_chosen()));
            self.log.push(format!("{first} {second} {}", other.unwrap_or(0)));
            self.chosen = chosen;
            let kept = self.chosen.filter(|it| {
                self.chosen = None;
                *it > 0
            });
            self.log.push(format!("{}", kept.is_some()));
            self.spot = spot;
            let was = self.spot.unwrap_or(self.drop_spot());
            self.log.push(format!("{}", was.x));
            self.chosen = chosen;
            self.spot = spot;
            let room: Vec<i32> = Vec::with_capacity(self.turn());
            let text = String::with_capacity(self.turn());
            self.log.push(format!("{} {} {}", room.len(), text.len(), self.turns));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_receiver_is_read_before_its_arguments() {
    let start = receivers::Receivers {
        chosen: Some(1),
        spot: Some(receivers::Spot { x: 3 }),
        turns: 0,
        log: Vec::new(),
    };
    agree(start, &[click("a"), click("b")], false);
}

/// A value made into another type is one of it.
#[rustnative_web::client]
#[allow(clippy::unnecessary_lazy_evaluations, reason = "what the module is about")]
pub mod conversions {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Conversions {
        pub numbers: Vec<u32>,
        pub floats: Vec<f64>,
        pub maybe: Option<u32>,
        pub board: [i32; 2],
        pub scale: Option<f32>,
        pub empty: Option<f32>,
        pub small: Vec<f32>,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    fn number(value: u32) -> u32 {
        value + 1
    }

    impl Conversions {
        fn whole(&mut self) {
            let flag = self.log.is_empty();
            let one: u32 = flag.into();
            let letter: u32 = 'a'.into();
            let byte: u8 = 200;
            let wide: u32 = byte.into();
            let wider: i64 = wide.into();
            let char: char = 65_u8.into();
            let half: f64 = 3_u32.into();
            self.numbers.push(one);
            self.numbers.push(letter + 1);
            self.numbers.push(number(true.into()));
            self.numbers.push(Into::<u32>::into(false));
            self.numbers.push(u32::from('b'));
            self.numbers.push(wide + 1);
            self.floats.push(half / 2.0);
            self.floats.push(f64::from(1.5_f32));
            self.maybe = one.into();
            self.log.push(format!("{one} {letter} {wider} {char} {}", one == 1));
            let text: String = 'x'.into();
            let more: String = "yz".into();
            self.log.push(format!("{text}{more}"));
            let mut list: Vec<i32> = self.board.into();
            list[0] += 1;
            self.log.push(format!("{} {}", list[0], self.board[0]));
            let total = [1_u8, 2].iter().map(|it| u32::from(*it)).sum::<u32>();
            self.log.push(format!("{total}"));
        }

        /// A literal beside an `f32` is one, wherever the two meet.
        fn small(&mut self) {
            for at in [self.scale, self.empty] {
                self.small.push(at.map_or(0.1, |it| it * 0.1));
                self.small.push(at.map_or_else(|| 0.2, |it| it + 0.2));
                self.small.push(at.or(Some(0.3)).unwrap_or(0.0));
                self.small.push(at.or_else(|| Some(0.4)).unwrap_or(0.0));
                self.small.push(at.unwrap_or_else(|| 0.7));
                self.small.push(at.xor(Some(0.6)).unwrap_or(0.0));
            }
            let mut slot = self.empty;
            self.small.push(*slot.get_or_insert_with(|| 0.9));
            let count = self.small.iter().map(|_| 0.1).sum::<f32>();
            self.log.push(format!("{count} {}", self.scale.map_or(0.1, |_| 0.1) + self.small[0]));
        }

        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.whole();
            self.small();
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_value_made_into_another_type_is_one_of_it() {
    let start = conversions::Conversions {
        numbers: Vec::new(),
        floats: Vec::new(),
        maybe: None,
        board: [4, 5],
        scale: Some(1.1),
        empty: None,
        small: Vec::new(),
        log: Vec::new(),
    };
    agree(start, &[click("a"), click("b")], false);
}

/// Variables called what the translator calls its own.
#[rustnative_web::client]
#[allow(
    clippy::many_single_char_names,
    clippy::unnecessary_sort_by,
    clippy::useless_vec,
    reason = "what the module is about"
)]
pub mod captured {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Captured {
        pub list: Vec<i32>,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Captured {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            let (x, a, b, e, i) = (9, 1, 2, 3, 4);
            self.log.push(format!("{} {}", self.list.contains(&x), self.list.contains(&a)));
            let (k, keyed, pair) = (vec![3, 1, 2], vec![2, 3, 1], vec![1, 2, 3]);
            let at = |list: &Vec<i32>, one: i32| list[(one - 1) as usize];
            let mut sorted = vec![1, 2, 3];
            sorted.sort_by_key(|one| at(&k, *one));
            self.log.push(format!("{} {}", sorted[0], sorted[1]));
            sorted.sort_by_key(|one| at(&keyed, *one));
            self.log.push(format!("{} {}", sorted[0], sorted[1]));
            sorted.sort_by_cached_key(|one| at(&pair, *one) * (i - 5));
            self.log.push(format!("{} {}", sorted[0], sorted[1]));
            sorted.sort_by(|one, two| (two * a).cmp(&(one * a)));
            let names: Vec<String> =
                sorted.iter().map(|one| format!("{:?}", one + b + e)).collect();
            self.log.push(names.join(","));
            let some: Vec<i32> = vec![Some(1), None, Some(x)].into_iter().flatten().collect();
            self.log.push(format!("{} {} {:?} {x} {a}", some.len(), some[1], "s"));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_variable_named_as_the_translators_own_is_not_taken_for_it() {
    let start = captured::Captured { list: vec![1, 2, 3], log: Vec::new() };
    agree(start, &[click("a")], false);
}

/// The value is computed before the place it is written to is read, and an
/// argument written to four sides is computed once.
#[rustnative_web::client]
pub mod written {
    use rustnative_core::{EdgeInsets, Event, Margin, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Part {
        pub b: i32,
        pub half: f64,
        pub name: String,
    }

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Written {
        pub count: i32,
        pub part: Part,
        pub list: Vec<i32>,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    impl Written {
        fn bump(&mut self) -> i32 {
            self.count += 10;
            self.part = Part { b: 7, half: 7.0, name: "new".to_owned() };
            self.list = vec![8, 9];
            1
        }

        fn side(&mut self) -> u32 {
            self.count += 1;
            4
        }

        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            self.count += self.bump();
            self.log.push(format!("{}", self.count));
            self.part.b = self.bump();
            self.log.push(format!("{} {}", self.part.b, self.part.name));
            self.part.b -= self.bump();
            self.part.half += f64::from(self.bump());
            self.log.push(format!("{} {}", self.part.b, self.part.half));
            self.list[0] = self.bump();
            self.list[1] += self.bump();
            self.log.push(format!("{} {}", self.list[0], self.list[1]));
            self.part.name = format!("{}{}", self.bump(), self.part.name);
            self.log.push(self.part.name.clone());
            self.part.b = 6;
            self.list[(self.part.b - 6) as usize] = self.bump();
            self.log.push(format!("{} {}", self.list[0], self.list[1]));
            let sides = EdgeInsets::all(self.side());
            let two = EdgeInsets::symmetric(self.side(), 2);
            let _margin = Margin::all(self.side() as i32);
            self.log.push(format!("{} {} {}", sides.top, two.top, self.count));
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_value_is_computed_before_its_place_is_read() {
    agree(written::Written { list: vec![1, 2], ..Default::default() }, &[click("a")], false);
}

/// A type that is known only later, and values with a second spelling.
#[rustnative_web::client]
#[allow(
    clippy::no_effect_underscore_binding,
    clippy::needless_late_init,
    clippy::vec_init_then_push,
    clippy::unit_arg,
    reason = "what the module is about"
)]
pub mod late {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Late {
        pub count: i32,
        pub log: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Msg {}

    fn nothing() {
        let _x = 1;
    }

    impl Late {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {
            let late;
            if self.count == 0 {
                late = 0.1_f32;
            } else {
                late = 0.2_f32;
            }
            self.log.push(format!("{late}"));
            let mut parts = vec![];
            parts.push((1, 0.1_f32));
            for (_, part) in &parts {
                self.log.push(format!("{part}"));
            }
            let mut more = Vec::new();
            more.extend(vec![0.7_f32]);
            more.insert(0, 0.3);
            self.log.push(format!("{} {}", more[0], more[1]));
            if let Some((_, second)) = Some(1).zip(Some(0.1_f32)) {
                self.log.push(format!("{second}"));
            }
            let done: Result<(), String> = Ok(());
            let made: Result<(), String> = Ok(nothing());
            self.log.push(format!("{}", done == made));
            let zero = -0;
            self.log.push(format!("{} {}", f64::from(zero), f64::from(-0_i32) * 1.0));
            for power in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, 2.0] {
                self.log.push(format!("{}", 1.0_f64.powf(power)));
                self.log.push(format!("{} {}", (-1.0_f64).powf(power), 2.0_f32.powf(1.5)));
            }
            self.log.push(format!("{:.2}|{:>6}|{:.0}|", true, false, true));
            if let Err(error) = "x".parse::<i32>() {
                self.log.push(format!("{error:.7}|{error:>40}|"));
            }
        }

        pub fn view(&self) -> Node {
            Node::label("root", self.log.join("; "))
        }
    }
}

#[test]
fn a_type_known_later_and_a_second_spelling_agree() {
    agree(late::Late::default(), &[click("a")], false);
}
