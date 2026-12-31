//! The style file's parse and definitions: nothing is silently swallowed
//! (indicator L1.11), nothing silently shadowed (L1.12), and no condition
//! silently always holds (L1.14).

#![allow(
    clippy::unwrap_used,
    clippy::string_slice,
    reason = "a failed expectation in an integration test is the test failing; slices are at ranges the parser reported"
)]

use rustnative_style::sheet::{self, Item};
use rustnative_style::{
    Condition, ConditionalDeclaration, Declaration, DeclarationSet, Fixed, Pointer, SetKind,
    StyleError, StyleErrors, StyleProperty, StyleValue, Vocabulary,
};

fn errors(source: &str) -> Vec<StyleError> {
    match Vocabulary::with_style_file(source) {
        Ok(_) => Vec::new(),
        Err(errors) => errors,
    }
}

fn utilities(source: &str) -> Vec<String> {
    sheet::parse(source)
        .unwrap()
        .items
        .into_iter()
        .filter_map(|item| match item {
            Item::Utility { name, .. } => Some(name),
            _ => None,
        })
        .collect()
}

// L1-F4
#[test]
fn an_unclosed_comment_is_an_error_covering_what_it_swallows() {
    let source = "@utility a {\n  padding: 1px;\n}\n/* a note\n@utility b {\n  padding: 2px;\n}\n";
    let errors = sheet::parse(source).unwrap_err();
    let error = errors.iter().find(|error| error.message.contains("never closed")).unwrap();
    assert_eq!(&source[error.range.clone()], &source[source.find("/*").unwrap()..]);
}

// L1-F4
#[test]
fn a_comment_opener_inside_a_string_is_text() {
    let source = "@theme {\n  --font-x: \"a/*b\";\n}\n@utility card {\n  padding: 1rem;\n}\n";
    let sheet = sheet::parse(source).unwrap();
    let Item::Theme { tokens, .. } = &sheet.items[0] else { panic!("a theme") };
    assert_eq!(tokens[0].value, "\"a/*b\"");
    assert_eq!(utilities(source), ["card"]);
}

// L1-F5
#[test]
fn a_stray_parenthesis_or_quote_stays_in_its_own_statement() {
    let source = "@theme {\n  --font-x: \"a\\\"b; c\";\n}\n@utility card {\n  padding: 1rem;\n}\n";
    assert_eq!(utilities(source), ["card"], "{source}");
    // A stray `)` is an error at it (fix round 3), and the rest of the file
    // is still read: the one error is the parenthesis's.
    let source = "@theme {\n  --x: 4px);\n}\n@utility card {\n  padding: 1rem;\n}\n";
    let errors = sheet::parse(source).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(&source[errors[0].range.clone()], ")");
    // A string left open ends at its line, so the rest of the file is still
    // read, and it is an error rather than a silent recovery (fix round 2):
    // the one error is the string's.
    let source = "@theme {\n  --font-x: \"Inter;\n}\n@utility card {\n  padding: 1rem;\n}\n";
    let errors = sheet::parse(source).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(&source[errors[0].range.clone()], "\"Inter;");
}

// L1-F6
#[test]
fn a_definition_never_silently_shadows_another() {
    for (source, expected) in [
        ("@utility hidden {\n  padding: 1px;\n}\n", "built-in utility"),
        ("@utility card {\n  padding: 1px;\n}\n@utility card {\n  padding: 2px;\n}\n", "twice"),
        ("@custom-variant dark (@media (prefers-color-scheme: light));\n", "built-in variant"),
        ("@custom-variant hover (&:focus);\n", "built-in variant"),
        ("@custom-variant md (@media (pointer: coarse));\n", "built-in variant"),
        (
            "@custom-variant touch (@media (pointer: coarse));\n\
             @custom-variant touch (@media (pointer: fine));\n",
            "twice",
        ),
    ] {
        let errors = errors(source);
        assert!(
            errors.iter().any(|error| error.message.contains(expected)),
            "{source}: {errors:?}"
        );
    }
}

// L1-F6: a breakpoint is a variant wherever in the file it stands. One written
// after the custom variant of its name was replaced in silence.
#[test]
fn a_custom_variant_and_a_breakpoint_of_one_name_are_refused_in_either_order() {
    let variant = "@custom-variant tablet (@media (pointer: coarse));\n";
    let breakpoint = "@theme {\n  --breakpoint-tablet: 50rem;\n}\n";
    for source in [format!("{variant}{breakpoint}"), format!("{breakpoint}{variant}")] {
        let errors = errors(&source);
        assert_eq!(errors.len(), 1, "{source}: {errors:?}");
        assert!(errors[0].message.contains("`tablet:` is a built-in variant"), "{errors:?}");
        let at = &source[errors[0].range.clone()];
        assert_eq!(at, "@media (pointer: coarse)", "at the custom variant");
    }
    // A breakpoint the file takes away leaves its name free, in either order.
    let variant = "@custom-variant md (@media (pointer: coarse));\n";
    let gone = "@theme {\n  --breakpoint-md: initial;\n}\n";
    for source in [format!("{variant}{gone}"), format!("{gone}{variant}")] {
        let vocabulary = Vocabulary::with_style_file(&source).expect("no breakpoint `md` is left");
        let declarations = vocabulary.resolve_classes("md:hidden").expect("the custom variant");
        assert_eq!(declarations[0].condition.pointer, Some(Pointer::Coarse), "{source}");
        assert_eq!(declarations[0].condition.min_width, None, "{source}");
    }
}

// L1-F7
#[test]
fn a_custom_variant_name_is_checked_like_a_utility_name() {
    for source in [
        "@custom-variant (@media (pointer: coarse));\n",
        "@custom-variant a b (@media (pointer: coarse));\n",
        "@custom-variant a:b (@media (pointer: coarse));\n",
    ] {
        assert!(!errors(source).is_empty(), "{source}");
    }
}

// L1-F9
#[test]
fn a_negative_minimum_width_is_an_error_not_always_true() {
    let errors = errors("@custom-variant wide (@media (min-width: -1px));\n");
    assert!(errors.iter().any(|error| error.message.contains("negative")), "{errors:?}");
    let class = Vocabulary::defaults().resolve_classes("min-[-1px]:p-4").unwrap_err();
    assert!(class[0].message.contains("negative"), "{class:?}");
}

static ONE: [ConditionalDeclaration; 1] = [ConditionalDeclaration {
    condition: Condition::ALWAYS,
    declaration: Declaration {
        property: StyleProperty::Opacity,
        value: StyleValue::Number(Fixed::ONE),
    },
}];

// L1-F15
#[test]
#[should_panic(expected = "one per declaration")]
fn sources_that_are_not_one_per_declaration_are_refused() {
    let _set = DeclarationSet::from_sources(&ONE, &["a", "b"], SetKind::Classes);
}

// L1-F15 / L1-F5 shape (fix round 1): a `;` inside a quoted value does not
// end its declaration, and each lowered declaration knows the text it came
// from.
#[test]
fn a_quoted_semicolon_stays_in_its_declaration() {
    let text = "font-family: \"A;B\", serif; padding-top: 4px";
    let lowered = Vocabulary::defaults().resolve_declarations_sourced(text).unwrap();
    let sources: Vec<&str> = lowered.iter().map(|(_, range)| &text[range.clone()]).collect();
    assert_eq!(sources, ["font-family: \"A;B\", serif", "padding-top: 4px"]);
}

// An open quote does not swallow the declarations after it (`L1-F5`), in a
// declaration block or in the style file, and outside a string `\'` is an
// escape that opens none. `styles!` is held by the compile-fail case
// `style_ui/unclosed_string.rs` and by `conformance/tests/provenance.rs`.
#[test]
fn an_open_quote_is_an_error_at_every_entry_point() {
    let vocabulary = Vocabulary::defaults();
    for text in ["font-family: Foo's; color: red", "font-family: \"unterminated; color: red"] {
        let errors = vocabulary.resolve_declarations_sourced(text).unwrap_err();
        // Reported once: the family parser does not report it again.
        assert!(
            matches!(errors.as_slice(), [e] if e.message.contains("never closed")
                && text[e.range.clone()].starts_with(['\'', '"'])),
            "{text}: {errors:?}"
        );
        let file = format!("@utility probe {{ {text}; }}\n");
        let errors = sheet::parse(&file).unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("never closed")), "{file}: {errors:?}");
        assert!(
            !errors.iter().any(|e| e.message.starts_with("`font-family`")),
            "{file}: {errors:?}"
        );
    }
    let text = r"font-family: Foo\'s; padding-top: 4px";
    // It splits there, and the family it leaves is decoded (fix round 4).
    let lowered = vocabulary.resolve_declarations_sourced(text).unwrap();
    let sources: Vec<&str> = lowered.iter().map(|(_, range)| &text[range.clone()]).collect();
    assert_eq!(sources, [r"font-family: Foo\'s", "padding-top: 4px"]);
    let file = format!("@utility probe {{ {text}; }}");
    let Some(Item::Utility { items, .. }) = sheet::parse(&file).unwrap().items.into_iter().next()
    else {
        panic!("{file} defines a utility");
    };
    assert_eq!(items.len(), 2, "{file}: {items:?}");
}

// One structural rule (fix round 3, `L1-F5`): every construct left
// unbalanced — each opener never closed, each closer with nothing open — is
// an error at every entry point, so none can swallow what follows it. The
// reviewer's probes are the `(` rows: `font-family: Foo(; color: #f00` was
// one family, and the second utility of the style file silently vanished.
#[test]
fn every_unbalanced_construct_is_an_error_at_every_entry_point() {
    let vocabulary = Vocabulary::defaults();
    for construct in ["'", "\"", "/*", "(", "[", "{", ")", "]", "}"] {
        let block = format!("font-family: Foo{construct}; color: #f00");
        assert!(vocabulary.resolve_declarations_sourced(&block).is_err(), "{block}");
        let file = format!(
            "@utility zzone {{ font-family: Foo{construct}; color: #f00; }}\n@utility zztwo {{ color: #00f; }}\n"
        );
        assert!(!errors(&file).is_empty(), "{file}");
        let class = format!("font-[Foo{construct}]");
        assert!(vocabulary.resolve_classes(&class).is_err(), "{class}");
    }
    let class = "hover:font-['a:b]";
    assert!(vocabulary.resolve_classes(class).is_err(), "{class}");
    // An escaped `;` does not split, and the family it leaves is refused:
    // `color:` is not a name.
    assert!(vocabulary.resolve_declarations(r"font-family: A\; color: #f00").is_err());
    // A balanced file with both utilities is still read whole.
    let file =
        "@utility zzone { font-family: Foo; color: #f00; }\n@utility zztwo { color: #00f; }\n";
    assert!(errors(file).is_empty(), "{:?}", errors(file));
}

// A comment inside a declaration value is blanked, as in a style file.
#[test]
fn a_comment_in_a_declaration_value_is_ignored() {
    let text = "padding-top: 4px /* c */; color: #f00";
    let lowered = Vocabulary::defaults().resolve_declarations_sourced(text).unwrap();
    let sources: Vec<&str> = lowered.iter().map(|(_, range)| &text[range.clone()]).collect();
    assert_eq!(sources, ["padding-top: 4px", "color: #f00"]);
}

#[test]
fn an_error_stands_at_what_it_is_about() {
    for (source, at) in [
        ("@theme { }\n.card { gap: 1px; }", 11..17),
        ("@utility y { gap: 1px; }\n@utility y { gap: 2px; }", 34..35),
        ("@theme { }\n@utility m-* { gap: 1px; }", 20..23),
        ("@utility a { gap: 1px; @apply p-4  no-such; }", 35..42),
    ] {
        let found: Vec<_> = errors(source).into_iter().map(|error| error.range).collect();
        assert_eq!(found, [at], "{source}");
    }
}

#[test]
fn errors_are_said_one_after_another() {
    let of = |messages: &[&str]| {
        let error = |message: &&str| StyleError { message: (*message).to_owned(), range: 0..0 };
        StyleErrors::from(messages.iter().map(error).collect::<Vec<_>>())
    };
    assert_eq!(of(&["one"]).to_string(), "one");
    assert_eq!(of(&["one", "two", "three"]).to_string(), "one; two; three");
    assert_eq!(of(&["one", "two"]).errors().len(), 2);
}
