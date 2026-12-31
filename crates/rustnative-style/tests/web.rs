//! The CSS that is written for a declaration set: what a browser applies.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_style::web::{
    class_name, condition_css, conjunctions, custom_property, cyrb53, declaration_rules, implies,
    is_inert_value, node_declaration_rules, rule_css, set_descriptor,
};
use rustnative_style::{
    Condition, DeclarationSet, Direction, Pointer, Scheme, State, StyleProperty, Vocabulary,
};
use serde_json::json;

fn set(classes: &str) -> DeclarationSet {
    let declarations = Vocabulary::defaults().resolve_classes(classes).unwrap();
    DeclarationSet::from_static(Vec::leak(declarations))
}

fn condition(variants: &str) -> Condition {
    set(&format!("{variants}bg-black")).declarations()[0].condition
}

// The numbers and names are JavaScript's, of the same function.
#[test]
fn a_class_is_named_as_the_browser_names_it() {
    for (text, hash, name) in [
        ("", 3_338_908_027_751_811, "dwvjl67o803"),
        ("&{opacity:0.5;}", 1_597_372_458_359_297, "dfq7yryrt35"),
        ("&{gap:8px;}", 62_969_172_701_266, "dmbjmzlz6a"),
        ("Grüße 🌍", 3_912_001_569_392_424, "d12iosplj1go"),
    ] {
        assert_eq!((cyrb53(text), class_name("d", text).as_str()), (hash, name), "{text}");
    }
}

#[test]
fn a_variant_is_a_media_query_or_a_selector() {
    for (variants, media, selector) in [
        ("", "", ""),
        ("dark:", "(prefers-color-scheme: dark)", ""),
        ("md:", "(min-width: 768px)", ""),
        ("motion-reduce:", "(prefers-reduced-motion: reduce)", ""),
        ("motion-safe:", "(prefers-reduced-motion: no-preference)", ""),
        ("pointer-coarse:", "(pointer: coarse)", ""),
        ("pointer-fine:", "(pointer: fine)", ""),
        ("rtl:", "", ":where(:dir(rtl))"),
        ("ltr:", "", ":where(:dir(ltr))"),
        ("hover:", "", ":hover"),
        ("focus:", "", ":focus"),
        ("focus-visible:", "", ":focus-visible"),
        ("active:", "", ":active"),
        ("disabled:", "", ":is(:disabled,[aria-disabled=true])"),
        (
            "dark:md:rtl:hover:",
            "(prefers-color-scheme: dark) (min-width: 768px)",
            ":where(:dir(rtl)):hover",
        ),
    ] {
        let (queries, suffix) = condition_css(&condition(variants));
        assert_eq!((queries.join(" ").as_str(), suffix.as_str()), (media, selector), "{variants}");
    }
    let light = Condition { scheme: Some(Scheme::Light), ..Condition::ALWAYS };
    assert_eq!(condition_css(&light).0, ["(prefers-color-scheme: light)"]);
}

#[test]
fn a_sets_rules_say_what_it_declares_under_each_condition() {
    let rules = |classes| declaration_rules(set(classes));
    assert_eq!(
        rules("hover:bg-[#010203] pt-[2px] font-[650] dark:md:opacity-50").as_deref(),
        Some(
            "&{padding-top:2px;font-weight:650;}\
             @media (prefers-color-scheme: dark) and (min-width: 768px){&{opacity:0.5;}}\
             &:hover{background-color:#010203;}"
        )
    );
    // What scrolls says so to its children too.
    assert_eq!(
        rules("md:overflow-auto").as_deref(),
        Some(
            "@media (min-width: 768px){&{overflow:auto;--rn-min-x:var(--rn-scroll-x);--rn-scrolls:1;}}\
             @media (min-width: 768px){&>*{--rn-room:0;}}"
        )
    );
    let still = "--rn-min-x:min-content;--rn-scrolls:0;}&>*{--rn-room:1;}";
    assert_eq!(rules("overflow-hidden"), Some(format!("&{{overflow:hidden;{still}")));
    assert_eq!(rules("overflow-visible"), Some(format!("&{{overflow:visible;{still}")));
    // What hangs on the parent or on the node's kind is in no set's rules.
    assert_eq!(rules("w-4 h-4 max-w-4 max-h-4 self-center hidden"), None);
}

#[test]
fn a_nodes_sets_make_one_rule_text_in_their_order() {
    let sets = [set("pt-[1px]"), set("w-4"), set("pt-[2px]")];
    assert_eq!(
        node_declaration_rules(&sets).as_deref(),
        Some("&{padding-top:1px;}&{padding-top:2px;}")
    );
    assert_eq!(node_declaration_rules(&sets[1..2]), None);
    assert_eq!(
        rule_css("d", "d1", "@media (a){&:hover{background:url(\"a?b&c\");}}&{gap:0;}"),
        "@layer rn-d{@media (a){.d1:hover{background:url(\"a?b&c\");}}.d1{gap:0;}}"
    );
}

#[test]
fn a_descriptor_says_what_the_runtime_decides_for_itself() {
    let contextual = |classes| {
        let descriptor = set_descriptor(set(classes));
        assert_eq!((&descriptor["d"], &descriptor["rules"]), (&json!(null), &json!(null)));
        let context = descriptor["ctx"].as_array().unwrap().clone();
        context.iter().map(|one| (one["p"].clone(), one["v"].clone())).collect::<Vec<_>>()
    };
    for (class, property, value) in [
        ("hidden", "display", json!({ "t": "hidden" })),
        ("flex", "display", json!({ "t": "shown" })),
        ("self-start", "align-self", json!({ "t": "start" })),
        ("self-center", "align-self", json!({ "t": "center" })),
        ("self-end", "align-self", json!({ "t": "end" })),
        ("self-stretch", "align-self", json!({ "t": "stretch" })),
        ("self-auto", "align-self", json!({ "t": "auto" })),
        ("w-auto", "width", json!({ "t": "auto" })),
        ("w-full", "width", json!({ "t": "fill" })),
        ("w-[2px]", "width", json!({ "t": "len", "css": "2px" })),
        ("h-4", "height", json!({ "t": "len", "css": "calc(var(--spacing) * 4)" })),
        ("max-w-md", "max-width", json!({ "t": "len", "css": "var(--container-md)" })),
        ("max-h-[calc(1rem*2)]", "max-height", json!({ "t": "len", "css": "2rem" })),
    ] {
        assert_eq!(contextual(class), [(json!(property), value)], "{class}");
    }
    let descriptor = set_descriptor(set("dark:w-4 w-[1px] bg-red-500"));
    assert_eq!(descriptor["rules"], json!("&{background-color:var(--color-red-500);}"));
    assert_eq!(
        descriptor["d"],
        json!(class_name("d", "&{background-color:var(--color-red-500);}"))
    );
    assert_eq!(descriptor["tokens"], json!(["color-red-500", "spacing"]));
    // In the order they apply, each with when.
    let when = |index: usize| descriptor["ctx"][index]["c"]["scheme"].clone();
    assert_eq!((when(0), when(1)), (json!(null), json!("dark")));
}

#[test]
fn what_can_hold_together_comes_after_what_it_implies() {
    let [dark, md, lg, rtl] = ["dark:", "md:", "lg:", "rtl:"].map(condition);
    let light = Condition { scheme: Some(Scheme::Light), ..Condition::ALWAYS };
    let both = |a: Condition, b| a.and(b).unwrap();
    assert_eq!(conjunctions([both(dark, rtl), dark, dark]), [dark, both(dark, rtl)]);
    assert_eq!(conjunctions([lg, md]), [md, lg]);
    assert_eq!(conjunctions([light, dark]), [light, dark]);
    assert_eq!(
        conjunctions([dark, md, rtl]),
        [dark, rtl, md, both(dark, rtl), both(dark, md), both(md, rtl), both(both(dark, md), rtl)]
    );
}

#[test]
fn a_condition_implies_another_where_no_part_says_otherwise() {
    let all = Condition {
        state: Some(State::Hover),
        scheme: Some(Scheme::Dark),
        min_width: Some(768),
        direction: Some(Direction::Rtl),
        reduced_motion: Some(true),
        pointer: Some(Pointer::Coarse),
    };
    let one = Condition { state: all.state, ..Condition::ALWAYS };
    assert!(implies(&all, &all) && implies(&all, &Condition::ALWAYS) && implies(&all, &one));
    assert!(implies(&all, &Condition { min_width: Some(640), ..all }));
    for other in [
        Condition { state: Some(State::Focus), ..all },
        Condition { scheme: Some(Scheme::Light), ..all },
        Condition { min_width: Some(1024), ..all },
        Condition { direction: Some(Direction::Ltr), ..all },
        Condition { reduced_motion: Some(false), ..all },
        Condition { pointer: Some(Pointer::Fine), ..all },
    ] {
        assert!(!implies(&all, &other), "{other}");
        assert!(!implies(&Condition::ALWAYS, &other), "{other}");
    }
}

#[test]
fn a_name_and_a_value_cannot_end_where_they_stand() {
    assert_eq!(custom_property("spacing-1.5_x"), r"--spacing-1\2e 5_x");
    assert_eq!(custom_property("a\u{a0}b\u{80}c\u{e9}"), "--a\\a0 b\\80 c\u{e9}");
    for value in ["", "1px", "\"a\"", "'a' \"b\"", "f(g(1))"] {
        assert!(is_inert_value(value), "{value}");
    }
    for value in ["\"", "'", "'a' \"b", "f(1", "1)", "a;b", "a{", "a}", "<", ">", "\\", "/*", "*/"]
    {
        assert!(!is_inert_value(value), "{value}");
    }
}

#[test]
fn a_property_of_the_nodes_own_class_is_in_no_other() {
    let own: Vec<&str> = StyleProperty::ALL
        .iter()
        .filter(|property| rustnative_style::web::is_contextual(**property))
        .map(|property| property.css_name())
        .collect();
    assert_eq!(own, ["width", "height", "max-width", "max-height", "align-self", "display"]);
}
