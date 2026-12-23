//! A set the `styles!` and `classes!` macros write records, for each
//! declaration, the class or declaration it came from (`C18-2`), split the
//! way the resolver split it (`L1-F15`, fix round 1): a `;` inside a quoted
//! value does not end its declaration, and the provenance is never dropped.

use rustnative_core::{classes, styles};

#[test]
fn every_macro_declaration_knows_the_text_it_came_from() {
    let set = styles!("font-family: \"A;B\", serif; padding: 4px");
    let sources: Vec<_> = (0..set.declarations().len()).map(|index| set.source(index)).collect();
    assert_eq!(
        sources,
        [
            Some("font-family: \"A;B\", serif"),
            Some("padding: 4px"),
            Some("padding: 4px"),
            Some("padding: 4px"),
            Some("padding: 4px"),
        ]
    );
    let set = classes!("px-4 rounded-[2px]");
    let sources: Vec<_> = (0..set.declarations().len()).map(|index| set.source(index)).collect();
    assert_eq!(sources, [Some("px-4"), Some("px-4"), Some("rounded-[2px]")]);
}

// A comment in a value is blanked before the value is read (fix round 3),
// and the declaration's source is the declaration without it.
#[test]
fn a_comment_stays_in_its_declarations_source() {
    let set = styles!("padding-top: 4px /* c */; color: #f00");
    let sources: Vec<_> = (0..set.declarations().len()).map(|index| set.source(index)).collect();
    assert_eq!(sources, [Some("padding-top: 4px"), Some("color: #f00")]);
}
