//! A development panic names the `.rsx` column the markup crate's source
//! map gives (`L3-RP13`): the core reads the map with its own copy of the
//! rule (the core cannot depend on the markup crate), and this holds the
//! two to the same answers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use rustnative_markup::SourceMap;

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    // L3-RP13
    #[test]
    fn the_panic_column_is_the_source_maps(
        edits in proptest::collection::vec((1usize..80, -6isize..12), 0..5),
        column in 1usize..120,
    ) {
        let mut edits = edits;
        edits.sort_by_key(|(at, _)| *at);
        edits.dedup_by_key(|(at, _)| *at);
        let map = SourceMap {
            source: "src/app.rsx".into(),
            lines: BTreeMap::from([(7, edits)]),
        };
        let directory = std::env::temp_dir()
            .join(format!("rustnative-markup-columns-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let lowered = directory.join("app.rs").display().to_string();
        std::fs::write(format!("{lowered}.map"), serde_json::to_string(&map).unwrap()).unwrap();
        let core = rustnative_core::dev::markup_position(
            &lowered,
            7,
            u32::try_from(column).unwrap(),
        );
        let (_, expected) = map.to_source(7, column);
        prop_assert_eq!(core, Some(("src/app.rsx".to_owned(), u32::try_from(expected).unwrap())));
    }
}
