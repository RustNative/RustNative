//! The Fluent subset's behaviour at the edges the layer-solidity review
//! found (`docs/superpowers/plans/layer-solidity/L2-syntax-build.md`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use rustnative_i18n::{Arg, Catalogues, PluralCategory, parse, plural_category};

/// U+2068 FIRST STRONG ISOLATE and U+2069 POP DIRECTIONAL ISOLATE.
fn isolated(text: &str) -> String {
    format!("\u{2068}{text}\u{2069}")
}

#[test]
fn languages_outside_the_old_list_take_their_own_cldr_rules() {
    // L2-F13: these used to get English's rules.
    use PluralCategory::{Few, Many, One, Other};
    assert_eq!(plural_category("uk", 2), Few);
    assert_eq!(plural_category("uk", 5), Many);
    assert_eq!(plural_category("pt", 0), One);
    assert_eq!(plural_category("pt-PT", 0), Other, "Portugal's rule differs from Brazil's");
    assert_eq!(plural_category("cs", 3), Few);
    assert_eq!(plural_category("lt", 21), One);
    assert_eq!(plural_category("ga", 2), PluralCategory::Two);
    assert_eq!(plural_category("hi", 0), One);
    assert_eq!(plural_category("sl", 102), PluralCategory::Two);
    // A language CLDR does not know has only `other` (CLDR's root).
    assert_eq!(plural_category("tlh", 1), Other);
}

#[test]
fn a_catalogue_for_a_language_without_plural_rules_is_refused() {
    // L2-F13, L2.20: a plural selector in a language CLDR has no rules for.
    let errors = Catalogues::parse(
        "en",
        &[
            ("en", "n = { $n ->\n    [one] one\n   *[other] many\n}\n"),
            ("tlh", "n = { $n ->\n    [one] wa'\n   *[other] law'\n}\n"),
        ],
    )
    .unwrap_err();
    let [error] = errors.errors() else { panic!("{errors:?}") };
    assert_eq!((error.locale.as_str(), error.line), ("tlh", Some(1)));
    assert!(error.message.contains("no plural rules for `tlh`"), "{error}");
}

#[test]
fn nested_selectors_select_on_both_variables() {
    // L2-F12: gender × plural.
    let source = "invited = { $gender ->\n    [feminine] { $n ->\n        [one] She invited one person.\n       *[other] She invited { $n } people.\n    }\n   *[other] { $n ->\n        [one] They invited one person.\n       *[other] They invited { $n } people.\n    }\n}\n";
    let catalogues = Catalogues::parse("en", &[("en", source)]).unwrap();
    let format = |gender: &str, n: i64| {
        catalogues.format("en", "invited", &[("gender", gender.into()), ("n", Arg::Number(n))])
    };
    assert_eq!(format("feminine", 1), "She invited one person.");
    assert_eq!(format("feminine", 3), format!("She invited {} people.", isolated("3")));
    assert_eq!(format("x", 1), "They invited one person.");
}

#[test]
fn a_string_literal_can_hold_a_brace() {
    // L2-F12.
    let catalogues =
        Catalogues::parse("en", &[("en", "open = Type { \"{\" } to open, { \"}\" } to close\n")])
            .unwrap();
    assert_eq!(catalogues.format("en", "open", &[]), "Type { to open, } to close");
}

#[test]
fn a_byte_order_mark_is_not_part_of_the_first_name() {
    // L2-F12: Notepad saves UTF-8 with a BOM.
    let bundle = parse("\u{feff}hello = Hello\n").unwrap();
    assert!(bundle.messages.contains_key("hello"));
}

#[test]
fn what_the_subset_lacks_says_so() {
    // L2-F12, L2-F29: functions, message references, term arguments, and
    // attributes each name what is missing.
    for (source, says) in [
        ("a = { NUMBER($n) }\n", "function"),
        ("a = { other }\n", "message reference"),
        ("a = { -brand(case: \"gen\") }\n-brand = B\n", "term argument"),
        ("a = A\n    .title = T\n", "attribute"),
    ] {
        let errors = parse(source).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains(says)), "{source:?}: {errors:?}");
    }
}

#[test]
fn placeables_nested_too_deeply_are_an_error_not_a_stack_overflow() {
    // L2-F6, run on a small stack so an unbounded recursion overflows here
    // rather than passing by luck on the main thread's.
    let depth = 2_000;
    let mut source = String::from("deep = ");
    for _ in 0..depth {
        source.push_str("{ $a ->\n *[x] ");
    }
    source.push('x');
    for _ in 0..depth {
        source.push_str("\n }");
    }
    source.push('\n');
    let result = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || parse(&source).map(|_| ()).map_err(|errors| errors[0].message.clone()))
        .unwrap()
        .join()
        .expect("no stack overflow");
    let error = result.expect_err("too deep");
    assert!(error.contains("nested too deeply"), "{error}");
}

#[test]
fn a_translation_missing_a_plural_category_of_its_locale_is_refused() {
    // L2-F14: Polish needs one, few, many, and other.
    let en = "inbox = { $n ->\n    [one] One\n   *[other] { $n }\n}\n";
    let pl = "inbox = { $n ->\n    [one] Jedna\n   *[other] { $n }\n}\n";
    let errors = Catalogues::parse("en", &[("en", en), ("pl", pl)]).unwrap_err();
    assert_eq!(
        errors.to_string(),
        "pl.ftl:1: `inbox` selects on `$n` without the pl plural categories [few], [many]"
    );
}

#[test]
fn a_translation_cannot_change_how_a_variable_selects() {
    // L2-F14: the source passes `$name` as text; selecting on it by plural
    // category would always take the default.
    let en = "a = Hello { $name }\nb = { $n ->\n    [one] One\n   *[other] Many\n}\n";
    let de = "a = { $name ->\n    [one] Eins\n   *[other] Hallo\n}\nb = { $n ->\n    [feminine] Eine\n   *[other] Viele\n}\n";
    let errors = Catalogues::parse("en", &[("en", en), ("de", de)]).unwrap_err();
    assert_eq!(errors.errors().len(), 2, "{errors:?}");
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.message.contains("`a`") && error.message.contains("$name")),
        "{errors:?}"
    );
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.message.contains("`b`") && error.message.contains("$n")),
        "{errors:?}"
    );
}

#[test]
fn a_translation_reading_what_the_source_never_passes_is_refused_at_run_time_too() {
    // L2-F14: the same check the build makes holds for a live edit.
    let catalogues = Catalogues::parse("en", &[("en", "hello = Hello, { $name }\n")]).unwrap();
    let errors = catalogues.with_file("pl", "hello = Cześć, { $nick }\n").unwrap_err();
    assert!(errors.errors().iter().any(|error| error.message.contains("$nick")), "{errors:?}");
}

#[test]
fn placeables_are_isolated_from_the_text_around_them() {
    // L2-F15: an LTR name in an Arabic sentence, and the reverse.
    let catalogues = Catalogues::parse(
        "en",
        &[
            ("en", "hello = Hello, { $name }!\nonly = { $name }\n"),
            ("ar", "hello = مرحبا { $name }!\n"),
        ],
    )
    .unwrap();
    let name = [("name", Arg::from("Ada"))];
    assert_eq!(catalogues.format("ar", "hello", &name), format!("مرحبا {}!", isolated("Ada")));
    assert_eq!(
        catalogues.format("en", "hello", &[("name", "علي".into())]),
        format!("Hello, {}!", isolated("علي"))
    );
    assert_eq!(
        catalogues.format("en", "only", &name),
        "Ada",
        "a lone placeable needs no isolation"
    );
}

#[test]
fn locale_fallback_ignores_case_and_keeps_the_script() {
    // L2-F16.
    let en = "hello = Hello\n";
    let catalogues = Catalogues::parse(
        "en",
        &[
            ("en", en),
            ("pt-BR", "hello = Olá\n"),
            ("zh", "hello = 你好 (Hans)\n"),
            ("zh-Hant", "hello = 你好 (Hant)\n"),
        ],
    )
    .unwrap();
    assert_eq!(catalogues.format("pt-br", "hello", &[]), "Olá");
    assert_eq!(catalogues.format("pt_BR", "hello", &[]), "Olá");
    assert_eq!(catalogues.format("zh-Hant-TW", "hello", &[]), "你好 (Hant)");
    assert_eq!(
        catalogues.format("zh-TW", "hello", &[]),
        "你好 (Hant)",
        "Taiwan writes Traditional"
    );
    assert_eq!(catalogues.format("zh-CN", "hello", &[]), "你好 (Hans)");
    let without_hant = Catalogues::parse("en", &[("en", en), ("zh", "hello = 你好\n")]).unwrap();
    assert_eq!(
        without_hant.format("zh-Hant-TW", "hello", &[]),
        "Hello",
        "Simplified is not shown for Traditional: the source is"
    );
}

#[test]
fn a_locale_reads_its_parents_texts_before_its_languages() {
    // CLDR names these parents (`src/parent-locales.txt`).
    let catalogues = Catalogues::parse(
        "en",
        &[
            ("en", "bus = bus\ncar = car\n"),
            ("es", "bus = autobús\ncar = coche\n"),
            ("es-419", "car = carro\n"),
            ("pt", "bus = ônibus\ncar = carro\n"),
            ("pt-PT", "bus = autocarro\n"),
            ("no", "bus = buss\ncar = bil\n"),
        ],
    )
    .unwrap();
    for (locale, bus, car) in [
        ("es-MX", "autobús", "carro"),
        ("es-ES", "autobús", "coche"),
        ("pt-AO", "autocarro", "carro"),
        ("pt-BR", "ônibus", "carro"),
        ("nb-NO", "buss", "bil"),
    ] {
        let texts = ["bus", "car"].map(|id| catalogues.format(locale, id, &[]));
        assert_eq!(texts, [bus, car], "{locale}");
    }
}

#[test]
fn a_term_defined_twice_is_an_error() {
    // L2-F16.
    assert!(parse("-brand = A\n-brand = B\n").is_err());
}

#[test]
fn terms_fall_back_across_locales_and_are_checked() {
    // L2-F29.
    let en = "-brand = RustNative\nabout = About { -brand }\n";
    let catalogues =
        Catalogues::parse("en", &[("en", en), ("ar", "about = حول { -brand }\n")]).unwrap();
    assert_eq!(catalogues.format("ar", "about", &[]), "حول RustNative");
    let errors =
        Catalogues::parse("en", &[("en", en), ("de", "about = Über { -brnad }\n")]).unwrap_err();
    assert!(errors.errors().iter().any(|error| error.message.contains("-brnad")), "{errors:?}");
}

#[test]
fn a_term_that_expands_without_bound_is_refused() {
    // L2-F30: each level quadruples the text; eight levels is 4^8 copies.
    let mut source = String::from(
        "-t0 = xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n",
    );
    for level in 1..=8 {
        let previous = level - 1;
        let line = format!(
            "-t{level} = {{ -t{previous} }}{{ -t{previous} }}{{ -t{previous} }}{{ -t{previous} }}\n"
        );
        source.push_str(&line);
    }
    source.push_str("big = { -t8 }\n");
    let errors = Catalogues::parse("en", &[("en", &source)]).expect_err("refused");
    assert!(errors.errors().iter().any(|error| error.message.contains("-t")), "{errors:?}");
    let cyclic = Catalogues::parse("en", &[("en", "-a = { -b }\n-b = { -a }\nm = { -a }\n")]);
    assert!(cyclic.is_err(), "a cycle of terms is refused");
}

/// ERR-1: every refusal says which file and line, as one error that `?` passes
/// on, whether a line does not parse or the catalogues do not fit together.
#[test]
fn a_refused_catalogue_names_its_file_and_line() {
    fn both() -> Result<Catalogues, Box<dyn std::error::Error>> {
        Ok(Catalogues::parse("en", &[("en", "a = fine\n?\n"), ("pl", "b\n")])?)
    }
    let refused = both().unwrap_err();
    let errors = refused.downcast_ref::<rustnative_i18n::CatalogueErrors>().unwrap().errors();
    let at: Vec<_> = errors.iter().map(|error| (error.locale.as_str(), error.line)).collect();
    assert_eq!(at, [("en", Some(2)), ("pl", Some(1))]);
    let said = refused.to_string();
    assert!(said.starts_with("en.ftl:2: ") && said.contains("; pl.ftl:1: "), "{said}");
    let twice = [("pt-BR", "a = a\n"), ("pt_br", "a = a\n")];
    let refused = Catalogues::parse("pt-BR", &twice).unwrap_err();
    assert_eq!(refused.to_string(), "pt-BR.ftl: two catalogues are for the locale `pt-BR`");
}
