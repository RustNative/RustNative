//! The headless backend shows the focus as fully as the containers around it
//! allow. The terminal's is in its own crate.

use rustnative_conformance::nests::{Around, Nests, Numbers, check};
use rustnative_core::{KeyCode, KeyModifiers, Size, Window};
use rustnative_headless::HeadlessApp;

// U51c fifth review 1: a move back towards the start by more than a held row
// is held at was cut short for the containers around the list.
#[test]
fn the_focus_is_seen_as_fully_as_the_containers_around_it_allow() {
    let (mut moves, mut empty, mut wrong) = (0, 0, vec![]);
    for seed in 1..=40 {
        let window = Window::new("nests", Size::new(200, 160));
        let mut app = HeadlessApp::launch(window, move || Nests(seed));
        let mut numbers = Numbers::new(!seed);
        for step in 0..60 {
            let shift = numbers.once_in(3);
            app.press(KeyCode::Tab, KeyModifiers { shift, ..KeyModifiers::default() });
            let tree = app.realized();
            let Some(focused) = tree.focused().and_then(|id| tree.get(id)) else { continue };
            let up = |id: Option<_>| id.and_then(|id| tree.get(id));
            let around: Vec<_> = std::iter::successors(up(focused.parent), |node| up(node.parent))
                .map(|node| Around::new(node.key.as_deref(), node.window_rect, node.direction))
                .collect();
            moves += 1;
            empty += i32::from(focused.visible_rect.width == 0);
            if let Err(what) = check(focused.window_rect, focused.visible_rect, &around) {
                wrong.push(format!("seed {seed}, step {step}, {:?}: {what}", focused.key));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {moves} moves:\n{}", wrong.len(), wrong.join("\n"));
    assert_eq!(moves, 40 * 60, "each had somewhere to go");
    assert!((1..moves / 2).contains(&empty), "{empty} hidden: some are, by what clips");
}
