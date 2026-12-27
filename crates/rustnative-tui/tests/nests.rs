//! The terminal shows the focus as fully as the containers around it allow,
//! beside the bars of those that scroll down.

#![allow(
    clippy::unwrap_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use rustnative_conformance::nests::{Around, Nests, Numbers, check};
use rustnative_core::{KeyCode, KeyModifiers};
use rustnative_tui::TuiHarness;

#[test]
fn the_focus_is_seen_as_fully_as_the_containers_around_it_allow() {
    let (mut moves, mut bars, mut wrong) = (0, 0, vec![]);
    for seed in 1..=40 {
        let mut app = TuiHarness::launch(common::window("nests"), 25, 10, move || Nests(seed));
        let mut numbers = Numbers::new(!seed);
        for step in 0..60 {
            let shift = numbers.once_in(3);
            app.press(KeyCode::Tab, KeyModifiers { shift, ..KeyModifiers::default() });
            let model = app.model();
            let Some(focused) = model.focused().and_then(|id| model.get(id)) else { continue };
            let up = |id: Option<_>| id.and_then(|id| model.get(id));
            let around: Vec<_> = std::iter::successors(up(focused.parent), |node| up(node.parent))
                .inspect(|node| bars += i32::from(node.viewport != node.window_rect))
                .map(|node| Around::new(node.key.as_deref(), node.viewport, node.direction))
                .collect();
            moves += 1;
            if let Err(what) = check(focused.window_rect, focused.visible_rect, &around) {
                wrong.push(format!("seed {seed}, step {step}, {:?}: {what}", focused.key));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {moves} moves:\n{}", wrong.len(), wrong.join("\n"));
    assert_eq!(moves, 40 * 60, "each had somewhere to go");
    assert!(bars > moves, "{bars} bars");
}
