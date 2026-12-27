//! `rustnative i18n` on a copy of `examples/i18n-demo` (`PLAN.md` Milestone
//! 46): lint finds literal text in builder calls and in markup, extract
//! adds the messages the code uses, merge brings translations up to the
//! source, and show finds a message's uses.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn rustnative(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A copy of the example's project files (no build), in a folder of its
/// own for each test.
fn project(name: &str) -> PathBuf {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/i18n-demo");
    let copy = std::env::temp_dir().join(format!("rustnative-i18n-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&copy);
    for folder in ["src", "locales"] {
        std::fs::create_dir_all(copy.join(folder)).unwrap();
        for entry in std::fs::read_dir(example.join(folder)).unwrap().flatten() {
            std::fs::copy(entry.path(), copy.join(folder).join(entry.file_name())).unwrap();
        }
    }
    std::fs::copy(example.join("rustnative.toml"), copy.join("rustnative.toml")).unwrap();
    copy
}

#[test]
fn the_translator_workflow_reads_both_syntaxes() {
    let root = project("workflow");
    let lint = rustnative(&root, &["i18n", "lint"]);
    assert!(lint.status.success(), "the example has no literals: {}", stdout(&lint));

    // A literal in a builder call and one in markup.
    let lib = root.join("src/lib.rs");
    let mut text = std::fs::read_to_string(&lib).unwrap();
    text.push_str("\npub fn stray() -> rustnative_core::Node {\n    rustnative_core::Node::label(\"k\", \"Forgotten text\")\n}\n");
    text.push_str("\npub fn marked() -> rustnative_core::Node {\n    rustnative_core::rsx! { <Label key=\"m\" text=\"Also forgotten\" /> }\n}\n");
    text.push_str(
        "\npub fn fresh() -> rustnative_core::i18n::Message {\n    messages::brand_new()\n}\n",
    );
    std::fs::write(&lib, text).unwrap();
    let lint = rustnative(&root, &["i18n", "lint"]);
    assert!(!lint.status.success());
    let found = stdout(&lint);
    assert!(
        found.contains("\"Forgotten text\"") && found.contains("\"Also forgotten\""),
        "{found}"
    );

    // L10-F26: a file that cannot be read is not one without literals.
    std::fs::write(root.join("src/broken.rs"), "fn f( {").unwrap();
    let unread = rustnative(&root, &["i18n", "lint"]);
    assert!(!unread.status.success());
    let why = String::from_utf8_lossy(&unread.stderr).into_owned();
    assert!(why.contains("broken.rs:1:"), "{why}");
    std::fs::remove_file(root.join("src/broken.rs")).unwrap();

    let extract = rustnative(&root, &["i18n", "extract"]);
    assert!(extract.status.success(), "{}", String::from_utf8_lossy(&extract.stderr));
    let english = std::fs::read_to_string(root.join("locales/en.ftl")).unwrap();
    assert!(english.contains("# Used in src"), "{english}");
    assert!(
        english.contains("brand-new = brand-new") || english.contains("brand_new = brand_new"),
        "{english}"
    );

    let merge = rustnative(&root, &["i18n", "merge"]);
    assert!(merge.status.success());
    let polish = std::fs::read_to_string(root.join("locales/pl.ftl")).unwrap();
    assert!(polish.contains("# needs-translation"), "{polish}");

    let show = rustnative(&root, &["i18n", "show", "inbox-count"]);
    let shown = stdout(&show);
    assert!(shown.contains("src/lib.rs:") || shown.contains("src\\lib.rs:"), "{shown}");
    assert!(shown.contains("ar: translated") && shown.contains("pl: translated"), "{shown}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

/// The patterns of `text`'s messages, by id.
fn patterns(text: &str) -> Vec<(String, Vec<rustnative_i18n::Element>)> {
    let bundle = rustnative_i18n::parse(text).unwrap();
    bundle.messages.into_iter().map(|(id, message)| (id, message.pattern)).collect()
}

// U33 re-review 2 addendum, E2: merge copies each missing message whole,
// and only it, because it copies the lines the parser read.
#[test]
fn merge_copies_each_message_whole_and_only_it() {
    let root = project("merge");
    let english = [
        // A continuation line holding only a no-break space is text.
        "a =\n    one\n    \u{a0}\n    two\nb = B\n",
        // ... and so is one that ends the message: copying stopped before it.
        "c =\n    one\n    \u{a0}\nd = D\n",
        // Blank lines inside a message and inside a selector.
        "g =\n    one\n\n    two\n\nh = { $n ->\n    [one] o\n\n   *[other] x\n}\nlast = L\n",
    ];
    for source in english {
        std::fs::write(root.join("locales/en.ftl"), source).unwrap();
        std::fs::write(root.join("locales/pl.ftl"), "").unwrap();
        std::fs::write(root.join("locales/ar.ftl"), "").unwrap();
        let merge = rustnative(&root, &["i18n", "merge"]);
        assert!(merge.status.success(), "{}", String::from_utf8_lossy(&merge.stderr));
        let polish = std::fs::read_to_string(root.join("locales/pl.ftl")).unwrap();
        assert_eq!(patterns(&polish), patterns(source), "{polish:?} from {source:?}");
    }

    // A no-break space before a name is an error, not a second message
    // that merging `m` would carry along.
    std::fs::write(root.join("locales/en.ftl"), "m = hi\n\u{a0}n = x\n").unwrap();
    std::fs::write(root.join("locales/pl.ftl"), "").unwrap();
    let merge = rustnative(&root, &["i18n", "merge"]);
    assert!(!merge.status.success(), "{}", stdout(&merge));
    assert_eq!(std::fs::read_to_string(root.join("locales/pl.ftl")).unwrap(), "");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

// L10-F26: a copied message brings the terms it shows, once, and the ones
// those use; a term the translation has is its own.
#[test]
fn merge_copies_the_terms_a_message_uses() {
    let root = project("terms");
    let english = "-brand = Rust\n    Native\n-maker = { -brand } makers\n-unused = U\n\n\
                   about = About { $n ->\n    [one] { -maker }\n   *[other] { -brand }\n}\nby = By { -maker }\n";
    std::fs::write(root.join("locales/en.ftl"), english).unwrap();
    std::fs::write(root.join("locales/pl.ftl"), "").unwrap();
    std::fs::write(root.join("locales/ar.ftl"), "-brand = B\n").unwrap();
    let merge = rustnative(&root, &["i18n", "merge"]);
    assert!(merge.status.success(), "{}", String::from_utf8_lossy(&merge.stderr));
    let source = rustnative_i18n::parse(english).unwrap();
    std::fs::write(root.join("locales/de.ftl"), "about = Info\nby = Von { -maker }\n").unwrap();
    assert!(rustnative(&root, &["i18n", "merge"]).status.success());
    let read = |locale: &str| {
        let text = std::fs::read_to_string(root.join(locale)).unwrap();
        rustnative_i18n::parse(&text).unwrap_or_else(|error| panic!("{error:?}\n{text}"))
    };
    let polish = read("locales/pl.ftl");
    assert_eq!(polish.terms.keys().collect::<Vec<_>>(), ["brand", "maker"]);
    assert_eq!(polish.terms["brand"], source.terms["brand"]);
    assert_eq!(polish.terms["maker"], source.terms["maker"]);
    let german = read("locales/de.ftl");
    assert_eq!(german.terms.len(), 2, "one merged before terms were copied is completed");
    let arabic = read("locales/ar.ftl");
    assert_ne!(arabic.terms["brand"], source.terms["brand"], "its own is kept");
    assert!(arabic.terms.contains_key("maker"));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

// U33 re-review 2, E3: a byte-order mark (Notepad's) starts a file and
// nothing else. Merging a marked source's first message copies the
// message, not the mark, and a marked translation keeps its own mark.
#[test]
fn merge_copies_no_byte_order_mark_and_keeps_the_translations() {
    let root = project("mark");
    let english = "\u{feff}first = First\nsecond = Second\n";
    std::fs::write(root.join("locales/en.ftl"), english).unwrap();
    std::fs::write(root.join("locales/ar.ftl"), "").unwrap();
    for (polish, marked) in [("other = O\n", false), ("\u{feff}other = O\n", true)] {
        std::fs::write(root.join("locales/pl.ftl"), polish).unwrap();
        let merge = rustnative(&root, &["i18n", "merge"]);
        assert!(merge.status.success(), "{}", String::from_utf8_lossy(&merge.stderr));
        let merged = std::fs::read_to_string(root.join("locales/pl.ftl")).unwrap();
        assert_eq!(merged.starts_with('\u{feff}'), marked, "{merged:?}");
        assert_eq!(merged.matches('\u{feff}').count(), usize::from(marked), "{merged:?}");
        let ids: Vec<String> =
            rustnative_i18n::parse(&merged).unwrap().messages.into_keys().collect();
        assert_eq!(ids, ["first", "other", "second"], "{merged:?}");
    }
    assert_eq!(std::fs::read_to_string(root.join("locales/en.ftl")).unwrap(), english);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}
