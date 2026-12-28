//! What the translator must write exactly or refuse: each module holds a
//! form whose JavaScript once ran and meant something else than its Rust.

use super::{agree, click};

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
