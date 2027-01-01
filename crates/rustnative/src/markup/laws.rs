//! The formatter's laws over generated markup (Task 2.3 step 3): for any
//! markup the grammar accepts, however it is laid out and wherever its
//! comments stand,
//!
//! - formatting what is formatted changes nothing,
//! - the formatted markup parses to the same tree and lowers to the same
//!   tokens, and
//! - every comment is in it exactly once.
//!
//! The strategies build markup token by token, and each token brings the gap
//! before it: spaces, line endings, and comments. A gap may stand between any
//! two tokens, so a comment is tried in every place where the lexer allows
//! one. All of it parses: generated markup that does not is a fault here and
//! fails the test.
//!
//! In a `.rsx` file the Rust around the markup is written plainly: `rustfmt`
//! lays that out, and its own laws are not ours to test.

use std::path::Path;

use proc_macro2::TokenStream;
use proptest::prelude::*;
use rustnative_markup::ast::{AttrValue, Child, Element, ElseBranch, IfChild};
use rustnative_markup::{lower, parse_markup};

use super::tests::{comment_texts, lowered_calls, meaning};
use super::{compile_rsx, forget_lexed_text, format_text, is_rsx, macro_sites};

/// One token as written, and what stands before it.
#[derive(Debug, Clone)]
struct Token {
    gap: String,
    text: String,
}

type Tokens = Vec<Token>;

/// Comments whose text a formatter could take for something else. (A comment
/// that starts `///`, `//!`, `/**`, or `/*!` is a doc comment, which is a
/// token, not a comment.)
const LINE_COMMENTS: &[&str] = &[
    "//",
    "// a comment",
    "//no space",
    "//// four",
    "// trailing spaces  ",
    "// </Column> { ( \" ' /* */",
    "// é 日本語 🦀",
];

const BLOCK_COMMENTS: &[&str] = &[
    "/**/",
    "/***/",
    "/* a comment */",
    "/*tight*/",
    "/* outer /* inner */ */",
    "/* ! { <A> // \" */",
    "/* two\n   lines */",
    "/*\n * é\n\n * 日本語\n */",
];

const SPACES: &[&str] =
    &[" ", "  ", "\t", "\n", "\n    ", "\n\n", " \n \n\n\t", "\u{c}", "\u{200e}"];

fn comment() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(LINE_COMMENTS).prop_map(|text| format!("{text}\n")),
        prop::sample::select(BLOCK_COMMENTS).prop_map(str::to_owned),
        "[ -~é日🦀]{0,12}".prop_map(|text| format!("// {text}\n")),
    ]
}

/// What stands between two tokens: mostly little, at times much.
fn gap() -> impl Strategy<Value = String> {
    let space = || prop::sample::select(SPACES).prop_map(str::to_owned);
    prop_oneof![
        24 => Just(String::new()),
        8 => space(),
        2 => prop::collection::vec(prop_oneof![comment(), space()], 1..5)
            .prop_map(|parts| parts.concat()),
    ]
}

fn token(text: impl Into<String>) -> impl Strategy<Value = Token> {
    let text = text.into();
    gap().prop_map(move |gap| Token { gap, text: text.clone() })
}

/// `text` with a comment before it, always.
fn commented(text: &'static str) -> BoxedStrategy<Tokens> {
    comment().prop_map(move |gap| vec![Token { gap, text: text.to_owned() }]).boxed()
}

/// `source`'s tokens, which spaces separate; `~` in a token is a space.
fn tokens(source: &str) -> BoxedStrategy<Tokens> {
    source
        .split_whitespace()
        .map(|text| token(text.replace('~', " ").replace('¶', "\n")).boxed())
        .collect::<Vec<_>>()
        .boxed()
}

fn joined(parts: Vec<BoxedStrategy<Tokens>>) -> BoxedStrategy<Tokens> {
    parts.prop_map(|parts| parts.concat()).boxed()
}

fn one_of(sources: &'static [&'static str]) -> BoxedStrategy<Tokens> {
    prop::sample::select(sources).prop_flat_map(tokens).boxed()
}

fn list(item: BoxedStrategy<Tokens>, size: std::ops::Range<usize>) -> BoxedStrategy<Tokens> {
    prop::collection::vec(item, size).prop_map(|items| items.concat()).boxed()
}

fn maybe(item: BoxedStrategy<Tokens>) -> BoxedStrategy<Tokens> {
    prop::option::of(item).prop_map(Option::unwrap_or_default).boxed()
}

/// Rust that may stand in braces.
const EXPRESSIONS: &[&str] = &[
    "a",
    "a . b ( )",
    "f ( a , b , )",
    "| x | x + 1",
    "move | x : u32 , y | { x ; y }",
    "{ let a = 1 ; a }",
    "\"é~//~no~comment~{}\"",
    "\"\\\"~\\\\\"",
    "\"two¶~~~lines\"",
    "r#\"raw~\"~/*~<A>\"#",
    "'/'",
    "'\"'",
    "'日'",
    "format ! ( \"{}~/*~no~*/\" , a )",
    "vec ! [ 1 , 2 ]",
    "S { a : 1 , .. b }",
    "if a { b } else { c }",
    "match a { Some ( x ) => x , _ => { b } }",
    "( a , b )",
    "a < b",
    "a > b",
    "a / * b",
    "- 1",
    "- a",
    "& a [ 0 ]",
    "a as u32",
    "f :: < A , B > ( )",
    "xs . iter ( ) . map ( | x | { g ( x ) } )",
    "0 .. 9",
    "été",
];

/// Rust that may stand before a body's `{`.
const CONDITIONS: &[&str] = &[
    "a",
    "! a",
    "a . b ( )",
    "a && b || c",
    "a < b",
    "a > b",
    "a == \"{\"",
    "f ( | x | { x } )",
    "( S { a : 1 } )",
    "m ! { a }",
];

const PATTERNS: &[&str] = &[
    "_",
    "x",
    "Some ( x )",
    "| A | B",
    "A | B | C",
    "S { a , .. }",
    "1 ..= 2",
    "\"}\"",
    "( a , & b )",
    "x @ 1",
    "[ a , .. ]",
];

const LITERALS: &[&str] = &[
    "8",
    "0.5",
    "1u8",
    "- 4",
    "\"Save\"",
    "\"é~\\\"{}\\\"~//\"",
    "true",
    "'>'",
    "r\"\\\"",
    "b\"x\"",
];

/// `{ expression }`, or an expression with markup in it.
fn braced() -> BoxedStrategy<Tokens> {
    let nested = prop_oneof![Just("{ xs . map ( | x | rsx ! { <"), Just("{ g ( rsx ! ( <"),]
        .prop_flat_map(|open| {
            let close = if open.ends_with("( <") { "/ > ) ) }" } else { "/ > } ) }" };
            joined(vec![tokens(open), tokens("Label key = \"k\" text = { x }"), tokens(close)])
        });
    prop_oneof![
        8 => joined(vec![tokens("{"), one_of(EXPRESSIONS), tokens("}")]),
        1 => nested,
    ]
    .boxed()
}

fn attribute(name: &'static str) -> BoxedStrategy<Tokens> {
    let value = prop_oneof![one_of(LITERALS), braced()].boxed();
    joined(vec![tokens(name), tokens("="), value])
}

/// Attributes in any order: `required`, some of `optional`, some of `flags`,
/// and spreads among them.
fn attributes(
    required: &'static [&'static str],
    optional: &'static [&'static str],
    flags: &'static [&'static str],
) -> BoxedStrategy<Tokens> {
    let spread = prop_oneof![
        joined(vec![tokens(".."), braced()]),
        one_of(&[".. base", ".. looks :: card"]),
    ]
    .boxed();
    let optional = prop::sample::subsequence(optional, 0..=optional.len().min(3))
        .prop_flat_map(|names| names.into_iter().map(attribute).collect::<Vec<_>>());
    let flags = prop::sample::subsequence(flags, 0..=flags.len())
        .prop_flat_map(|names| names.into_iter().map(tokens).collect::<Vec<_>>());
    let required: Vec<_> = required.iter().map(|name| attribute(name)).collect();
    (required, optional, flags, prop::collection::vec(spread, 0..4))
        .prop_map(|(a, b, c, d)| [a, b, c, d].concat())
        .prop_shuffle()
        .prop_map(|attributes| attributes.concat())
        .boxed()
}

const EVERY_ELEMENT: &[&str] = &["width", "margin", "opacity", "class", "transition", "input"];
const CONTAINERS: &[&str] = &["width", "margin", "gap", "padding", "class"];
const FLAGS: &[&str] = &["disabled", "hidden"];

/// An element with nothing but a comment between its tags, or in the last one.
fn comment_only() -> BoxedStrategy<Tokens> {
    let end = prop_oneof![
        2 => joined(vec![commented("<"), tokens("/ Row >")]),
        1 => joined(vec![tokens("< /"), commented("Row"), tokens(">")]),
        1 => joined(vec![tokens("< / Row"), commented(">")]),
    ];
    let open = joined(vec![tokens("< Row"), attributes(&["key"], CONTAINERS, FLAGS), tokens(">")]);
    joined(vec![open, end.boxed()])
}

/// An element without children; `components` too, which need a context.
fn leaf(components: bool) -> BoxedStrategy<Tokens> {
    let built_in = joined(vec![
        tokens("< Label"),
        attributes(&["key", "text"], EVERY_ELEMENT, FLAGS),
        one_of(&["/ >", "> < / Label >"]),
    ]);
    let component = |name: &str| {
        joined(vec![
            tokens("<"),
            tokens(name),
            attributes(&["key"], &["title", "r#type", "on_press"], &["wide"]),
            prop_oneof![tokens("/ >"), joined(vec![tokens("> < /"), tokens(name), tokens(">")]),]
                .boxed(),
        ])
    };
    let built_in = prop_oneof![5 => built_in, 1 => comment_only()].boxed();
    if !components {
        return built_in;
    }
    prop_oneof![
        3 => built_in,
        1 => component("Card"),
        1 => component("ui :: Card"),
        1 => component(":: ui :: Card"),
        1 => component("Größe"),
    ]
    .boxed()
}

fn container(children: BoxedStrategy<Tokens>) -> BoxedStrategy<Tokens> {
    prop::sample::select(&["Column", "Row"][..])
        .prop_flat_map(move |name| {
            joined(vec![
                tokens("<"),
                tokens(name),
                attributes(&["key"], CONTAINERS, FLAGS),
                tokens(">"),
                children.clone(),
                tokens("< /"),
                tokens(name),
                tokens(">"),
            ])
        })
        .boxed()
}

fn child(components: bool) -> BoxedStrategy<Tokens> {
    let smallest = prop_oneof![2 => leaf(components), 1 => braced(), 1 => tokens("< > < / >")];
    smallest
        .prop_recursive(4, 24, 3, |child| {
            let child = child.boxed();
            let children = list(child.clone(), 0..4);
            let open = prop_oneof![6 => tokens("{"), 1 => commented("{")].boxed();
            let block = joined(vec![open, children.clone(), tokens("}")]);
            let condition = prop_oneof![3 => one_of(CONDITIONS), 1 => joined(vec![
                tokens("let"), one_of(PATTERNS), tokens("="), one_of(CONDITIONS),
            ])]
            .boxed();
            let if_head = joined(vec![tokens("if"), condition, block.clone()]);
            // After `=>` a brace opens the arm's children, not an expression.
            let bare = child.prop_filter_map("an expression", |tokens| {
                tokens.first().is_some_and(|first| first.text != "{").then_some(tokens)
            });
            let arm = joined(vec![
                one_of(PATTERNS),
                maybe(joined(vec![tokens("if"), one_of(CONDITIONS)])),
                tokens("=>"),
                prop_oneof![block.clone(), bare].boxed(),
                maybe(tokens(",")),
            ]);
            prop_oneof![
                3 => container(children.clone()),
                1 => joined(vec![tokens("< >"), children, tokens("< / >")]),
                2 => joined(vec![
                    if_head.clone(),
                    list(joined(vec![tokens("else"), if_head]), 0..2),
                    maybe(joined(vec![tokens("else"), block.clone()])),
                ]),
                1 => joined(vec![
                    tokens("match"), one_of(CONDITIONS), tokens("{"), list(arm, 0..4), tokens("}"),
                ]),
                1 => joined(vec![
                    tokens("for"), one_of(PATTERNS), tokens("in"), one_of(CONDITIONS), block,
                ]),
            ]
        })
        .boxed()
}

/// An element; `components` too, which need a context.
fn root(components: bool) -> BoxedStrategy<Tokens> {
    prop_oneof![1 => leaf(components), 4 => container(list(child(components), 0..4))].boxed()
}

/// A whole markup expression, with a component context or without one.
fn markup() -> BoxedStrategy<Tokens> {
    let contexts =
        one_of(&["in cx ,", "in & mut self . cx ,", "in ( Cx :: < A , B > :: get ( ) ) ,"]);
    prop_oneof![3 => joined(vec![contexts, root(true)]), 1 => root(false)].boxed()
}

/// The tokens as text. A gap that would join two tokens into another one, or
/// a `/` with a comment after it into a line comment, gets a space.
fn text(tokens: &[Token]) -> String {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '"' | '\'' | '#');
    let mut out = String::new();
    for token in tokens {
        let last = out.chars().last().unwrap_or(' ');
        let next = token.gap.chars().chain(token.text.chars()).next().unwrap_or(' ');
        if (word(last) && word(next)) || (last == '/' && matches!(next, '/' | '*')) {
            out.push(' ');
        }
        out.push_str(&token.gap);
        out.push_str(&token.text);
    }
    out
}

/// A Rust file with `rsx!` calls in it.
fn rust_file() -> impl Strategy<Value = String> {
    let call = (
        one_of(&["rsx !", ":: rustnative_core :: rsx !", "rsx~!"]),
        prop::sample::select(&[("{", "}"), ("(", ")"), ("[", "]")][..]),
        markup(),
        gap(),
        gap(),
        prop::sample::select(&["", "    ", "\t", "    let é = ", "  /* c */ "][..]),
        prop::sample::select(&[";\n", ";\n", "; ", ";"][..]),
    )
        .prop_map(|(head, (open, close), markup, before, after, indent, end)| {
            format!("{indent}{}{before}{open}{}{after}{close}{end}", text(&head), text(&markup))
        });
    // Which line endings are `\r\n`, over and over: none, all, or some.
    let endings = prop_oneof![
        Just(vec![false]),
        Just(vec![true]),
        prop::collection::vec(any::<bool>(), 2..9)
    ];
    (prop::collection::vec(call, 1..4), endings).prop_map(|(calls, crlf)| {
        let file = format!("fn v() {{\n{}}}\n", calls.concat());
        let mut crlf = crlf.iter().cycle();
        file.split_inclusive('\n')
            .map(|line| match line.strip_suffix('\n') {
                Some(line) if crlf.next() == Some(&true) => format!("{line}\r\n"),
                _ => line.to_owned(),
            })
            .collect()
    })
}

/// What may be at the top of a `.rsx` file.
const HEADS: &[&str] = &[
    "",
    "//! A screen.\n",
    "mod child;\n",
    "pub(crate) mod view;\n\n",
    "mod a {\n    mod b;\n}\n",
    "#[path = \"c.rs\"]\nmod b;\n",
];

/// Statements with markup between their halves. `rustfmt` puts a long body of a
/// closure or an arm in braces, so these have theirs: a bare one that long is
/// formatted by no test (`markup_file.rsx` has short ones).
const AROUND: &[(&str, &str)] = &[
    ("let x = ", ";"),
    ("g(a, ", ");"),
    ("return ", ";"),
    ("let x = |a| { b(a); ", " };"),
    ("let x = if a { ", " } else { b };"),
    ("let x = match a { 1 => { b(); ", " } _ => b };"),
    ("g(rsx!(in a.cx, ", "));"),
    ("let x = rsx! { in cx, ", " };"),
];

/// Statements that end without a `;`, and one that compares with a block.
const BLOCKS: &[&str] = &[
    "if a < b { return c; }",
    "if let Some(a) = b { a(); } else if { a } < b { c(); } else { d(); }",
    "match a { 1 => b(), _ => {} }",
    "for a in 0..b { c(a); }",
    "unsafe { a() }",
    "macro_rules! a { () => {}; }",
    "struct S<const N: usize = { 3 }> { a: Vec<u8> }",
    "let a = if b { 1 } else { 2 } < c;",
];

/// A `.rsx` file: functions whose tail is an element, and more before it.
fn rsx_file() -> impl Strategy<Value = String> {
    // What stands before the first `<` is not the markup's. And `rustfmt`
    // refuses a call that has a space at the end of a line (OWED.md).
    let element = || {
        root(true).prop_map(|mut tokens| {
            if let Some(first) = tokens.first_mut() {
                first.gap.clear();
            }
            text(&tokens).split('\n').map(str::trim_end).collect::<Vec<_>>().join("\n")
        })
    };
    let statement = (prop::sample::select(AROUND), element())
        .prop_map(|((before, after), element)| format!("    {before}{element}{after}\n"));
    let block = prop::sample::select(BLOCKS).prop_map(|block| format!("    {block}\n"));
    let statement = prop_oneof![statement, block];
    let tail = prop_oneof![
        3 => element(),
        1 => element().prop_map(|element| format!("rsx!(in cx, {element})")),
    ];
    let function = (prop::collection::vec(statement, 0..3), tail).prop_map(|(body, tail)| {
        let head = "fn v(cx: &mut ComponentContext<'_, ()>) -> Node {\n";
        format!("{head}{}    {tail}\n}}\n", body.concat())
    });
    (prop::sample::select(HEADS), prop::collection::vec(function, 1..3))
        .prop_map(|(head, functions)| format!("{head}{}", functions.join("\n")))
}

/// Rust as the laws compare it: by its tokens, and by what the markup in it
/// lowers to.
fn written(rust: TokenStream) -> String {
    lowered_calls(rust).to_string()
}

/// An element's parse, written out: what [`parse_markup`] found, without
/// where it found it.
fn tree(element: &Element, out: &mut Vec<String>) {
    let name = &element.name;
    out.push(format!("<{}", quote::quote!(#name)));
    for attribute in &element.attrs {
        let value = match &attribute.value {
            AttrValue::Flag => String::new(),
            AttrValue::Lit(value) => quote::quote!(= #value).to_string(),
            AttrValue::Expr(value) => written(quote::quote!(= #value)),
        };
        out.push(format!("{} {value}", attribute.name));
    }
    out.extend(
        element.spreads.iter().map(|spread| format!("..{}", written(quote::quote!(#spread)))),
    );
    trees(&element.children, out);
}

fn trees(children: &[Child], out: &mut Vec<String>) {
    out.push("[".to_owned());
    for child in children {
        match child {
            Child::Element(element) => tree(element, out),
            Child::Expr(value) => out.push(format!("{{{}}}", written(quote::quote!(#value)))),
            Child::Fragment(children) => trees(children, out),
            Child::If(branch) => if_tree(branch, out),
            Child::Match { expr, arms } => {
                out.push(written(quote::quote!(match #expr)));
                for arm in arms {
                    let (pattern, guard) = (&arm.pat, &arm.guard);
                    out.push(format!(
                        "{} if {}",
                        quote::quote!(#pattern),
                        written(quote::quote!(#guard))
                    ));
                    trees(&arm.body, out);
                }
            }
            Child::For { pat, expr, body } => {
                out.push(written(quote::quote!(for #pat in #expr)));
                trees(body, out);
            }
        }
    }
    out.push("]".to_owned());
}

fn if_tree(branch: &IfChild, out: &mut Vec<String>) {
    let condition = &branch.cond;
    out.push(written(quote::quote!(if #condition)));
    trees(&branch.then, out);
    match branch.otherwise.as_deref() {
        None => {}
        Some(ElseBranch::If(next)) => {
            out.push("else".to_owned());
            if_tree(next, out);
        }
        Some(ElseBranch::Block(children)) => {
            out.push("else".to_owned());
            trees(children, out);
        }
    }
}

/// The tree of all markup in `source`, all of which parses and lowers.
fn parsed(path: &Path, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rust = source.replace("\r\n", "\n");
    if is_rsx(path) {
        rust = compile_rsx(path, &rust, None).unwrap_or_else(|error| panic!("{error}:\n{source}"));
    }
    for site in macro_sites(&rust, "rsx").expect("lexes") {
        let markup = parse_markup(site.body).unwrap_or_else(|error| panic!("{error}:\n{source}"));
        lower(&markup).unwrap_or_else(|error| panic!("{error}:\n{source}"));
        let context = &markup.context;
        out.push(written(quote::quote!(in #context)));
        tree(&markup.root, &mut out);
    }
    out
}

/// The laws, for the text of the file `name`.
fn obeys_the_laws(name: &str, source: &str) {
    let path = Path::new(name);
    let before = parsed(path, source);
    let once = format_text(path, source).unwrap_or_else(|error| panic!("{error}:\n{source}"));
    assert_eq!(parsed(path, &once), before, "same parse:\n{source}\nformats to\n{once}");
    assert_eq!(
        meaning(path, &once),
        meaning(path, source),
        "same meaning:\n{source}\nformats to\n{once}"
    );
    assert_eq!(
        comment_texts(&once.replace("\r\n", "\n")),
        comment_texts(&source.replace("\r\n", "\n")),
        "same comments:\n{source}\nformats to\n{once}"
    );
    let twice = format_text(path, &once).unwrap_or_else(|error| panic!("{error}:\n{once}"));
    assert_eq!(twice, once, "a fixed point, from:\n{source}");
    // Between files, as `rustnative fmt` does: 100 000 cases in one thread
    // keep gigabytes otherwise.
    forget_lexed_text();
}

#[test]
fn the_laws_keep_none_of_the_text_they_read() {
    let earlier = "before".parse::<TokenStream>().expect("lexes").into_iter().next();
    let earlier = earlier.expect("one token").span();
    assert_eq!(earlier.start().line, 1);
    obeys_the_laws("named.rs", "fn v() {\n    rsx! { in cx, <Row key=1 /> }\n}\n");
    let kept = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| earlier.start()));
    assert!(kept.is_err(), "this thread still holds what it has read");
}

proptest! {
    #[test]
    fn formatting_generated_markup_obeys_the_laws(source in rust_file()) {
        obeys_the_laws("generated.rs", &source);
    }
}

proptest! {
    // `rustfmt` is started some five times for each.
    #![proptest_config(ProptestConfig {
        cases: ProptestConfig::default().cases / 8,
        ..ProptestConfig::default()
    })]
    #[test]
    fn formatting_a_generated_rsx_file_obeys_the_laws(source in rsx_file()) {
        obeys_the_laws("generated.rsx", &source);
    }
}

/// `rsx! { in cx, markup }` formats to `expected`, under the laws. Both
/// are written without the function and the call around them.
fn formats(markup: &str, expected: &str) {
    let source = format!("fn v() {{\n    rsx! {{ in cx, {markup} }}\n}}\n");
    obeys_the_laws("named.rs", &source);
    let inner: String = expected
        .lines()
        .map(|line| if line.is_empty() { "\n".to_owned() } else { format!("        {line}\n") })
        .collect();
    assert_eq!(
        format_text(Path::new("named.rs"), &source).expect("formats"),
        format!("fn v() {{\n    rsx! {{\n        in cx,\n{inner}    }}\n}}\n")
    );
}

// The laws themselves: a call inside other markup is laid out too, which is no
// change of what is written.
#[test]
fn the_layout_of_a_call_inside_other_markup_is_no_change() {
    obeys_the_laws(
        "named.rsx",
        "fn v(cx: &mut ComponentContext<'_, ()>) -> Node {
    <Column key=8><Label key={g(rsx!(<Label key=\"k\" text={x}/ >))} text=8/></Column>
}
",
    );
}

// And one that cannot be read comes back token for token, which the laws see.
#[test]
fn a_call_inside_other_markup_that_cannot_be_read_comes_back_as_it_was() {
    let file = |text: &str| {
        format!(
            "fn v() {{ rsx! {{ <Label key={{g(rsx!(<Label text=\"{text}\" / > junk))}} text=8/> }} }}\n"
        )
    };
    let path = Path::new("named.rs");
    obeys_the_laws("named.rs", &file("a"));
    assert_ne!(parsed(path, &file("a")), parsed(path, &file("b")));
    assert_ne!(meaning(path, &file("a")), meaning(path, &file("b")));
}

// L2-F27 said that this went wrong. It never did: the sign is read as a part
// of the number.
#[test]
fn a_negative_number_is_written_as_it_was() {
    formats("<Label key=1 text=1 margin=-4 />", "<Label key=1 text=1 margin=-4 />");
    formats(
        "<Row key=1>if a { <Label key=2 margin=-4 text={-1} /> }</Row>",
        "<Row key=1>\n    if a {\n        <Label key=2 margin=-4 text={-1} />\n    }\n</Row>",
    );
}

// A blank line after the dots became one before them, which the next run
// took away.
#[test]
fn a_spread_begins_at_its_dots() {
    formats("<Card key=1 // c\n..\n\nbase />", "<Card\n    key=1 // c\n    ..{base}\n/>");
    formats("<Card key=1 ..{ /* why */ base } />", "<Card key=1 ..{/* why */ base} />");
    // One without braces has none around it, though an `if` has.
    formats(
        "<Row key=1>if a { <Card key=2 ..base /> }</Row>",
        "<Row key=1>\n    if a {\n        <Card key=2 ..{base} />\n    }\n</Row>",
    );
}

// The spreads went last and left their comments behind.
#[test]
fn a_spread_stays_where_it_was_with_its_comment() {
    formats(
        "<Card ..base // the look\n key=1 // the key\n/>",
        "<Card\n    ..{base} // the look\n    key=1 // the key\n/>",
    );
}

// An empty fragment was taken to begin where what follows it does, blank
// line and all.
#[test]
fn an_empty_fragment_begins_at_its_own_tag() {
    formats("<Row key=1>{a}<></>\n\n</Row>", "<Row key=1>\n    {a}\n    <>\n    </>\n</Row>");
    formats(
        "<Row key=1>{a}\n\n<><>/* in */</></>{b}</Row>",
        "<Row key=1>\n    {a}\n\n    <>\n        <> /* in */\n        </>\n    </>\n    {b}\n</Row>",
    );
}

// Two comments that trailed different lines met on one, where the second
// became part of the first.
#[test]
fn a_line_comment_takes_no_other_comment_into_it() {
    formats("<Card key // 1\n = // 2\n 1 />", "<Card\n    key=1 // 1\n    // 2\n/>");
}

// The leading `::` was left out, which names another component.
#[test]
fn a_path_keeps_its_leading_colons() {
    formats("<::ui::Card key=1></::ui::Card>", "<::ui::Card key=1 />");
}

// It was written after the element, and an `.rsx` file was refused for it.
#[test]
fn a_comment_alone_stays_between_the_tags() {
    formats("<Row key=1>\n// nothing yet\n</Row>", "<Row key=1>\n    // nothing yet\n</Row>");
    formats("<Row key=1>\n</Row>", "<Row key=1 />");
}

// It went behind the element. There, at the end of a function in an `.rsx`
// file, it is Rust, and `rustfmt` refuses a block comment after a line comment.
#[test]
fn a_comment_in_the_last_tag_stays_in_the_element() {
    formats("<Row key=1></ // c\nRow>", "<Row key=1>\n    // c\n</Row>");
    formats("<Row key=1>{a}\n</Row /* c */>", "<Row key=1>\n    {a}\n    /* c */\n</Row>");
    for end in ["></ // a\n/* b */Row>", "/ // a\n/* b */>"] {
        obeys_the_laws(
            "named.rsx",
            &format!(
                "fn v(cx: &mut ComponentContext<'_, ()>) -> Node {{\n    <Row key=1{end}\n}}\n"
            ),
        );
    }
}

// The second was laid out by the line it stood on, not by the one it stands
// on now, and moved at the next run.
#[test]
fn a_call_is_laid_out_by_the_line_it_ends_up_on() {
    let source = "fn v() {\n    f(rsx! { <Row key=1>\n</Row> }, rsx! { <Row key=2 /> });\n}\n";
    obeys_the_laws("named.rs", source);
    assert_eq!(
        format_text(Path::new("named.rs"), source).expect("formats"),
        "fn v() {\n    f(rsx! {\n        <Row key=1 />\n    }, rsx! {\n        <Row key=2 />\n    });\n}\n"
    );
}

// They were left out, and the file refused for it.
#[test]
fn comments_before_the_delimiter_stay() {
    for (between, expected) in
        [("/* a ! */", " /* a ! */ {"), ("// a\n /* b */ // c\n", " // a\n    /* b */ // c\n    {")]
    {
        let source = format!("fn v() {{\n    rsx! {between} {{ in cx, <A key=1 /> }}\n}}\n");
        obeys_the_laws("named.rs", &source);
        assert_eq!(
            format_text(Path::new("named.rs"), &source).expect("formats"),
            format!(
                "fn v() {{\n    rsx!{expected}\n        in cx,\n        <A key=1 />\n    }}\n}}\n"
            )
        );
    }
}

// The spaces at its end hid that the line was over: the brace went into it,
// and the file was refused.
#[test]
fn a_comment_that_ends_in_spaces_keeps_the_brace_out() {
    for (head, body, written) in [
        ("if a", "<A key=2 />", "        <A key=2 />\n"),
        ("for a in b", "<A key=2 />", "        <A key=2 />\n"),
        ("match a", "", ""),
    ] {
        formats(
            &format!("<Row key=1>{head} // why  \n{{ {body} }}</Row>"),
            &format!("<Row key=1>\n    {head} // why  \n    {{\n{written}    }}\n</Row>"),
        );
    }
    formats(
        "<Row key=1>match a { 1 // why  \n => { <A key=2 /> } }</Row>",
        "<Row key=1>\n    match a {\n        1 // why  \n        => {\n            <A key=2 />\n        }\n    }\n</Row>",
    );
}

// A comment above an arm went into the arm before it, when that had no
// braces of its own.
#[test]
fn a_comment_above_an_arm_stays_there() {
    formats(
        "<Row key=1>match a { 1 => <A key=3 /> // one\n // others\n _ => <A key=2 />, // last\n }</Row>",
        "<Row key=1>\n    match a {\n        1 => {\n            <A key=3 />\n        } // one\n        // others\n        _ => {\n            <A key=2 />\n        } // last\n    }\n</Row>",
    );
}
