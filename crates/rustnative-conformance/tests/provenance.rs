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

// Outside a string `\'` is an escape (`L1-F5`, fix round 2): it opens no
// string, so the declaration after it is not swallowed.
#[test]
fn an_escaped_quote_opens_no_string() {
    let set = styles!(r"font-family: Foo\'s; padding-top: 4px");
    let sources: Vec<_> = (0..set.declarations().len()).map(|index| set.source(index)).collect();
    assert_eq!(sources, [Some(r"font-family: Foo\'s"), Some("padding-top: 4px")]);
}
