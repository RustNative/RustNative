//! What each class, variant and declaration comes to, and what is said of one
//! that is none.

#![allow(
    clippy::unwrap_used,
    clippy::string_slice,
    reason = "a failed expectation in an integration test is the test failing; slices are at ranges the parser reported"
)]

use rustnative_style::vocabulary::nearest;
use rustnative_style::{ConditionalDeclaration, Vocabulary};

fn text(declarations: &[ConditionalDeclaration]) -> String {
    declarations.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

fn class(class: &str) -> String {
    text(&Vocabulary::defaults().resolve_classes(class).unwrap())
}

fn refused(class: &str) -> String {
    Vocabulary::defaults().resolve_classes(class).unwrap_err().remove(0).message
}

#[test]
fn a_utility_sets_its_properties() {
    for (utility, lowered) in [
        ("hidden", "display: none"),
        ("block", "display: flex"),
        ("flex", "display: flex"),
        ("overflow-visible", "overflow: visible"),
        ("overflow-hidden", "overflow: hidden"),
        ("overflow-clip", "overflow: hidden"),
        ("overflow-scroll", "overflow: scroll"),
        ("overflow-auto", "overflow: scroll"),
        ("rounded", "border-radius: 0.25rem"),
        ("rounded-none", "border-radius: 0px"),
        ("rounded-full", "border-radius: 9999px"),
        ("shadow", "box-shadow: 0px 1px 3px 0px #0000001a, 0px 1px 2px -1px #0000001a"),
        ("shadow-none", "box-shadow: none"),
        ("items-center", "align-items: center"),
        ("self-end", "align-self: end"),
        ("w-px", "width: 1px"),
        ("-mt-px", "margin-top: -1px"),
        ("w-auto", "width: auto"),
        ("text-[3px]", "font-size: 3px"),
        ("text-[#010203]", "color: #010203"),
        ("opacity-[0.3]", "opacity: 0.3"),
    ] {
        assert_eq!(class(utility), lowered, "{utility}");
    }
}

#[test]
fn a_spacing_utility_sets_its_sides() {
    let [top, end, bottom, start] = ["top", "inline-end", "bottom", "inline-start"];
    for (sides, set) in [
        ("", vec![top, end, bottom, start]),
        ("x", vec![start, end]),
        ("y", vec![top, bottom]),
        ("t", vec![top]),
        ("b", vec![bottom]),
        ("s", vec![start]),
        ("e", vec![end]),
        ("l", vec![start]),
        ("r", vec![end]),
    ] {
        for (short, long) in [("p", "padding"), ("m", "margin")] {
            let lowered: Vec<_> = set.iter().map(|side| format!("{long}-{side}: 5px")).collect();
            assert_eq!(class(&format!("{short}{sides}-[5px]")), lowered.join("; "));
        }
    }
    for (utility, set) in [
        ("gap", "gap: 5px"),
        ("w", "width: 5px"),
        ("h", "height: 5px"),
        ("size", "width: 5px; height: 5px"),
        ("min-w", "min-width: 5px"),
        ("min-h", "min-height: 5px"),
        ("max-w", "max-width: 5px"),
        ("max-h", "max-height: 5px"),
    ] {
        assert_eq!(class(&format!("{utility}-[5px]")), set);
    }
}

#[test]
fn a_computed_length_is_0_only_where_it_is_below_it_and_cannot_be() {
    assert_eq!(class("pt-[calc(3px*2)]"), "padding-top: 6px");
    assert_eq!(class("pt-[calc(3px*-2)]"), "padding-top: 0px");
    assert_eq!(class("mt-[calc(3px*2)]"), "margin-top: 6px");
    assert_eq!(class("mt-[calc(3px*-2)]"), "margin-top: -6px");
}

#[test]
fn a_shorthand_sets_its_sides() {
    for (block, lowered) in [
        ("padding: 1px", [1, 1, 1, 1]),
        ("padding: 1px 2px", [1, 2, 1, 2]),
        ("padding: 1px 2px 3px", [1, 2, 3, 2]),
        ("padding: 1px 2px 3px 4px", [1, 2, 3, 4]),
    ] {
        for (block, name) in
            [(block.to_owned(), "padding"), (block.replace("padding", "margin"), "margin")]
        {
            let sides = ["top", "inline-end", "bottom", "inline-start"];
            let sides =
                sides.iter().zip(lowered).map(|(side, px)| format!("{name}-{side}: {px}px"));
            let declared = Vocabulary::defaults().resolve_declarations(&block).unwrap();
            assert_eq!(text(&declared), sides.collect::<Vec<_>>().join("; "), "{block}");
        }
    }
    for (block, lowered) in [
        ("padding-inline: 1px", "padding-inline-start: 1px; padding-inline-end: 1px"),
        ("padding-inline: 1px 2px", "padding-inline-start: 1px; padding-inline-end: 2px"),
        ("padding-block: 1px 2px", "padding-top: 1px; padding-bottom: 2px"),
        ("margin-inline: 1px 2px", "margin-inline-start: 1px; margin-inline-end: 2px"),
        ("margin-block: 1px 2px", "margin-top: 1px; margin-bottom: 2px"),
        ("padding-left: 1px", "padding-inline-start: 1px"),
        ("padding-right: 1px", "padding-inline-end: 1px"),
        ("margin-left: 1px", "margin-inline-start: 1px"),
        ("margin-right: 1px", "margin-inline-end: 1px"),
        ("background: #010203", "background-color: #010203"),
    ] {
        let declared = Vocabulary::defaults().resolve_declarations(block).unwrap();
        assert_eq!(text(&declared), lowered, "{block}");
    }
    for block in ["padding: 1px 2px 3px 4px 5px", "margin-inline: 1px 2px 3px", "row-gap: 1px"] {
        assert!(Vocabulary::defaults().resolve_declarations(block).is_err(), "{block}");
    }
}

#[test]
fn a_variant_says_when() {
    for (variant, when) in [
        ("hover:", "hover:"),
        ("focus:", "focus:"),
        ("focus-visible:", "focus-visible:"),
        ("active:", "active:"),
        ("disabled:", "disabled:"),
        ("dark:", "dark:"),
        ("rtl:", "rtl:"),
        ("ltr:", "ltr:"),
        ("motion-reduce:", "motion-reduce:"),
        ("motion-safe:", "motion-safe:"),
        ("pointer-coarse:", "pointer-coarse:"),
        ("pointer-fine:", "pointer-fine:"),
        ("md:", "min-[768px]:"),
        ("min-[10rem]:", "min-[160px]:"),
        // The same twice is no contradiction.
        ("dark:dark:", "dark:"),
    ] {
        assert_eq!(
            class(&format!("{variant}bg-[#010203]")),
            format!("{when}background-color: #010203")
        );
    }
    assert!(refused("rtl:ltr:p-4").contains("conflicts"));
}

#[test]
fn a_custom_variant_is_its_condition() {
    for (written, when) in [
        ("@media (prefers-color-scheme: dark)", "dark:"),
        ("@media (prefers-color-scheme: light)", "light:"),
        ("@media (prefers-reduced-motion: reduce)", "motion-reduce:"),
        ("@media (prefers-reduced-motion: no-preference)", "motion-safe:"),
        ("@media (pointer: coarse)", "pointer-coarse:"),
        ("@media (pointer: fine)", "pointer-fine:"),
        ("@media (min-width: 10px)", "min-[10px]:"),
        ("&:hover", "hover:"),
        ("&:focus", "focus:"),
        ("&:focus-visible", "focus-visible:"),
        ("&:active", "active:"),
        ("&:disabled", "disabled:"),
        ("&:dir(rtl)", "rtl:"),
        ("&:dir(ltr)", "ltr:"),
    ] {
        let source = format!("@custom-variant mine ({written});");
        let vocabulary = Vocabulary::with_style_file(&source).unwrap();
        let lowered = text(&vocabulary.resolve_classes("mine:bg-[#010203]").unwrap());
        assert_eq!(lowered, format!("{when}background-color: #010203"));
        assert!(vocabulary.variant_names().contains(&"mine".to_owned()));
    }
}

#[test]
fn a_class_that_is_none_says_why() {
    for (class, why) in [
        ("m-auto", "automatic margin"),
        ("border", "border width"),
        ("border-2", "border width"),
        ("border-[3px]", "border width"),
        ("border-t", "per-side"),
        ("border-t-red-500", "per-side"),
        ("rounded-t", "per-corner"),
        ("rounded-tl-lg", "per-corner"),
        ("shadow-red-500", "shadow's colour"),
        ("w-1/2", "fractional"),
        ("-p-4", "only margins"),
        ("flex-row", "<Row>"),
        ("@md:p-4", "container query"),
        ("max-md:p-4", "minimums"),
        ("!p-4", "important"),
    ] {
        assert!(refused(class).contains(why), "{class}: {}", refused(class));
    }
    for value in ["full", "screen", "svh", "dvh", "min", "max", "fit"] {
        assert!(refused(&format!("p-{value}")).contains("no typed equivalent"), "{value}");
    }
    assert!(!refused("p-auto").contains("margin"));
}

#[test]
fn an_error_stands_once_and_at_its_place() {
    for source in ["pading: 1px; color: a(", "pading: 1px; color: a)"] {
        let errors = Vocabulary::defaults().resolve_declarations(source).unwrap_err();
        let at: Vec<&str> = errors.iter().map(|error| &source[error.range.clone()]).collect();
        assert_eq!((at.len(), at.contains(&"pading: 1px")), (2, true), "{source}: {errors:?}");
    }
    // A reference to nothing is wrong whether a class uses it or not.
    let source = "@theme { --color-x: var(--color-none); }";
    let errors = Vocabulary::with_style_file(source).unwrap_err();
    assert!(errors[0].message.contains("not defined"), "{errors:?}");
}

#[test]
fn what_can_be_written_is_listed() {
    let vocabulary = Vocabulary::with_style_file("@utility card { padding: 1px; }").unwrap();
    assert!(vocabulary.token_names().any(|name| name == "color-blue-500"));
    let classes = vocabulary.class_names();
    for class in [
        "hidden",
        "p-4",
        "bg-blue-500",
        "text-blue-500",
        "border-blue-500",
        "text-sm",
        "font-bold",
        "rounded-lg",
        "shadow-md",
        "font-mono",
        "card",
    ] {
        assert!(classes.iter().any(|name| name == class), "{class}");
    }
    let variants = vocabulary.variant_names();
    for variant in ["hover", "disabled", "dark", "ltr", "pointer-coarse", "md"] {
        assert!(variants.iter().any(|name| name == variant), "{variant}");
    }
}

#[test]
fn every_class_that_is_listed_resolves() {
    // A border has no width and no sides, whatever a project's colours are called.
    let borders = "@theme { --color-2: #010203; --color-t: #010203; --color-x-1: #010203; }";
    // Two words that are no colour here, and one that is a size's too.
    let words = "@theme { --color-current: #010203; --color-inherit: #010203; \
                 --color-sm: #010203; --color-shadow-lg: #010203; }";
    // A theme with nothing of the default's, not even the scale of spacing.
    let own = "@theme { --*: initial; --color-ink: #010203; }";
    for source in ["", borders, words, own] {
        let vocabulary = Vocabulary::with_style_file(source).unwrap();
        let mut listed = vocabulary.class_names();
        for class in ["w-full", "rounded-full", "shadow-none"] {
            assert!(listed.iter().any(|name| name == class), "{source}: {class}");
        }
        let refused = listed.iter().filter(|class| vocabulary.resolve_classes(class).is_err());
        assert_eq!(refused.collect::<Vec<_>>(), Vec::<&String>::new());
        let all = listed.len();
        listed.sort_unstable();
        listed.dedup();
        assert_eq!(listed.len(), all, "{source}: one is listed twice");
    }
    assert!(!refused("text-shadow-lgg").contains("`text-shadow-lg`"));
}

#[test]
fn the_nearest_word_is_as_near_as_its_edits() {
    let near = |word, candidate| nearest(word, [candidate].into_iter()).is_some();
    // Two edits, or a third of the word where that is more.
    assert!(near("abcd", "ab") && near("ab", "abcd") && near("abcd", "xycd"));
    assert!(!near("abcd", "a") && !near("a", "abcd") && !near("abcd", "xyzd"));
    assert!(!near("abc", "") && !near("", "abc"));
    assert!(near("abcdefghi", "xyzdefghi") && !near("abcdefghi", "wxyzefghi"));
    assert_eq!(nearest("abcd", ["abxy", "abcx"].into_iter()), Some("abcx"));
}
