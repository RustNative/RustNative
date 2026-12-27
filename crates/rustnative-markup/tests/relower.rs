//! [`Lowering::update`] gives what `compile` gives for the same text, after
//! any edit, valid or not (task 9.3): the code, the source map, and every
//! error with its position.

#![allow(clippy::expect_used, reason = "a test: a failure is the test failing")]

use std::path::PathBuf;

use rustnative_markup::{CompileOptions, Lowering, compile};

/// Items of every kind that a cut between two of them could get wrong.
const ITEMS: [&str; 28] = [
    "fn view() -> Node {\n    <Column key=\"a\" gap=4>\n        <Label key=\"b\" text=\"é\" />\n    </Column>\n}\n",
    "fn screen(cx: &mut ComponentContext<'_, M>) -> Node {\n    <Screen key=\"s\" />\n}\n",
    "fn no_context() -> Node { <Screen key=\"s\" /> }\n",
    "//! about the file\n",
    "#![allow(dead_code)]\n",
    "/// about the next\n",
    "// a line } that ends nothing\n",
    "/* a block {\n;\n */\n",
    "const TOP: Node = <Label key=\"t\" text=\"x\" />;\n",
    "type Out = <u8 as Trait>::Out;\n",
    "<Label key=\"l\" text=\"x\" />\n",
    "const N: usize = { 3 }\n;\n",
    "fn bodiless()\n",
    "fn braces<const N: usize = { 1 }>(cx: ComponentContext) -> Node { <Screen key=\"s\" /> }\n",
    "fn half(\n",
    "fn refused { }\n{ <Screen key=\"s\" /> }\n;\n",
    "mod child;\n",
    "pub(crate) mod other;\n",
    "pub\n",
    "fn new_view\n",
    "fn typed(cx: ComponentContext) -> &'static Node\n",
    "const N: usi\n",
    "impl Out\n",
    "mod inner { mod child; }\n",
    "static S: &str = \"}\n;\n\";\n",
    "impl<T> S<T> { fn g(&self) -> bool { 1 < 2 } }",
    "struct A; struct B {}\r\n",
    "\n",
];

/// What typing puts in, a character or a word at a time.
const BITS: [&str; 24] = [
    "<",
    ">",
    "/>",
    "\"",
    "'",
    "{",
    "}",
    "(",
    ")",
    "#",
    "!",
    ";",
    "\n",
    "é",
    "/*",
    "*/",
    "//",
    "\u{feff}",
    " fn f",
    "mod child;",
    "<Label key=\"k\" text=\"x\" />",
    "x",
    " ",
    "cx: ComponentContext",
];

/// The same numbers every run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, end: usize) -> usize {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).expect("31 bits") % end.max(1)
    }

    fn boundary(&mut self, text: &str) -> usize {
        let at = self.below(text.len() + 1);
        (0..=at).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0)
    }
}

fn options(folder: &std::path::Path) -> CompileOptions {
    CompileOptions {
        source_path: folder.join("lib.rsx"),
        src_root: PathBuf::from(folder),
        wrapper: None,
    }
}

#[test]
fn an_edited_file_lowers_as_it_does_whole() {
    let folder = std::env::temp_dir().join(format!("rn-relower-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    std::fs::write(folder.join("child.rsx"), "").expect("a module");
    std::fs::write(folder.join("other.rs"), "").expect("a module");
    let options = options(&folder);
    let mut numbers = Numbers(1);
    let (mut lowered, mut refused) = (0, 0);
    for _ in 0..150 {
        let mut text = String::new();
        while text.is_empty() || compile(&text, &options).is_err() {
            text = (0..numbers.below(9)).map(|_| ITEMS[numbers.below(ITEMS.len())]).collect();
        }
        let mut lowering = Lowering::new(&text, options.clone()).expect("it compiles");
        for _ in 0..25 {
            let mut edited = text.clone();
            let (from, to) = (numbers.boundary(&edited), numbers.boundary(&edited));
            let to = if numbers.below(2) == 0 { from } else { to.max(from) };
            let new = match numbers.below(4) {
                0 => "",
                1 => ITEMS[numbers.below(ITEMS.len())],
                _ => BITS[numbers.below(BITS.len())],
            };
            edited.replace_range(from..to, new);
            let whole = compile(&edited, &options);
            let updated = lowering.update(&edited).map(|()| lowering.output());
            assert_eq!(updated, whole, "{text:?} became {edited:?}");
            if whole.is_ok() {
                (text, lowered) = (edited, lowered + 1);
            } else {
                refused += 1;
                let kept = compile(&text, &options).expect("it compiled");
                assert_eq!(lowering.output(), kept, "a refused edit changes nothing");
            }
        }
    }
    assert!(lowered > 500 && refused > 500, "{lowered} lowered, {refused} refused");
    std::fs::remove_dir_all(&folder).expect("removed");
}

/// The brace of the const generic ends a line, but not an item: the body
/// after it is read with the whole signature.
#[test]
fn a_body_is_read_with_the_signature_above_it() {
    let options = options(&std::env::temp_dir());
    let bodiless = "fn f<const N: usize = { 1 }\n>(cx: ComponentContext) -> Node;\nfn g() {}\n";
    let first = bodiless.replace(';', " { <Screen key=\"s\" /> }");
    let second = first.replace("\"s\"", "\"st\"");
    let mut lowering = Lowering::new(bodiless, options.clone()).expect("it compiles");
    for edited in [first, second] {
        let updated = lowering.update(&edited).map(|()| lowering.output());
        assert_eq!(updated, compile(&edited, &options));
        assert!(updated.expect("it compiles").code.contains("cx"));
    }
}

/// A bracket's error is told from the edited piece alone, so it must be the
/// one the whole file has: at the bracket, with items above and below it.
#[test]
fn a_bracket_that_does_not_match_is_the_error_of_the_whole_file() {
    let options = options(&std::env::temp_dir());
    let item = "fn f() -> Node {\n    <Label key=\"é\" text=\"x\" />\n}\n";
    let file = |middle: &str| format!("{0}{middle}{0}", item.repeat(3));
    let mut lowering = Lowering::new(&file(item), options.clone()).expect("it compiles");
    // What is typed, and the bracket at fault: its line there, and column.
    for (typed, line, column) in [
        ("fn g() { h( }\n", 1, 13),
        ("fn g() {\n    [1, (2]\n}\n", 2, 11),
        ("fn g() {}\n)\n", 2, 1),
        ("}\nfn g() {}\n", 1, 1),
        ("fn g(\n", 1, 5),
        ("fn g() {\n    h([1);\n", 2, 9),
        ("fn g() {\n    h(1);\n", 1, 8),
        ("#[derive(Debug)\nstruct S;\n", 1, 2),
    ] {
        let edited = file(typed);
        let whole = compile(&edited, &options).expect_err(typed);
        assert_eq!(lowering.update(&edited), Err(whole.clone()), "{typed:?}");
        let at: Vec<_> = whole.iter().map(|error| (error.line, error.column)).collect();
        assert_eq!(at, [(9 + line, column)], "{typed:?}");
    }
}

#[test]
fn a_module_that_appears_is_found_by_the_next_edit_elsewhere() {
    let folder = std::env::temp_dir().join(format!("rn-relower-mod-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    let text = "mod child;\nfn f() {}\nfn g() {}\n";
    let mut lowering = Lowering::new(text, options(&folder)).expect("it compiles");
    assert_eq!(lowering.output().code, text, "there is no such file");
    std::fs::write(folder.join("child.rsx"), "").expect("a module");
    lowering.update("mod child;\nfn f() {}\nfn g() { 1 }\n").expect("it compiles");
    assert!(lowering.output().code.contains("/rsx/child.rs"), "{}", lowering.output().code);
    std::fs::remove_dir_all(&folder).expect("removed");
}
