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
            if let Event::KeyDown { key: KeyCode::Enter | KeyCode::Space, .. } = event {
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
        Event::KeyDown { target: None, key: KeyCode::Space, modifiers },
        Event::KeyUp { target: None, key: KeyCode::Space, modifiers },
        Event::KeyDown { target: None, key: KeyCode::Tab, modifiers },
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
