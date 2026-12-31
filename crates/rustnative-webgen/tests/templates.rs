//! The JavaScript the translator writes around a program's own names binds
//! only names with a `$`, which no Rust name has. `list.contains(&x)` was
//! `list.some((x) => rn.eq(x, x))`, and always true.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use proc_macro2::{TokenStream, TokenTree};

/// The texts in `tokens`, without those of attributes (its comments).
fn texts(tokens: TokenStream, found: &mut Vec<String>) {
    let mut attribute = false;
    for token in tokens {
        match token {
            TokenTree::Group(group) if !attribute => texts(group.stream(), found),
            TokenTree::Literal(literal) => {
                if let Ok(syn::Lit::Str(text)) = syn::parse_str(&literal.to_string()) {
                    found.push(text.value());
                }
            }
            TokenTree::Punct(punct) if punct.as_char() == '#' => {
                attribute = true;
                continue;
            }
            _ => {}
        }
        attribute = false;
    }
}

/// What the functions and declarations in a piece of JavaScript bind.
fn bound(js: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut functions: Vec<&str> = js.split("=>").collect();
    // What follows the last arrow is a body.
    functions.pop();
    for before in functions {
        let before = before.trim_end();
        let params = match before.strip_suffix(')') {
            Some(list) => list.rsplit('(').next(),
            None => before.rsplit([' ', '(', ',']).next(),
        };
        names.extend(params.unwrap_or_default().split(',').map(str::to_owned));
    }
    for keyword in ["const ", "let "] {
        let declared = js.split(keyword).skip(1);
        names.extend(
            declared.filter_map(|rest| rest.split([' ', '=', ';']).next()).map(str::to_owned),
        );
    }
    let trimmed = names.iter().map(|name| name.trim_matches([' ', '[', ']', '.']).to_owned());
    trimmed.filter(|name| !name.is_empty()).collect()
}

/// Whether a program cannot have the name: it has a `$`, or is put in by the
/// translator, which asks for one that is free (`Cx::bind`, `Cx::temp`).
fn free(name: &str) -> bool {
    name.starts_with('$') || name.starts_with('{')
}

#[test]
fn a_template_binds_no_name_a_program_can_have() {
    assert_eq!(
        bound("(a, $b) => { const c = 1; for (let i = 0;;) x => 1 }"),
        ["a", "$b", "x", "c", "i"]
    );
    let sources = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut seen = 0;
    let mut taken = Vec::new();
    for entry in std::fs::read_dir(sources).unwrap() {
        let path = entry.unwrap().path();
        let tokens = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let mut found = Vec::new();
        texts(tokens, &mut found);
        // A message to the author quotes Rust, between backticks.
        for text in found.iter().filter(|text| !text.contains('`')) {
            let names = bound(text);
            seen += names.len();
            let bad = names.into_iter().filter(|name| !free(name));
            taken.extend(bad.map(|name| format!("{}: `{name}` in {text}", path.display())));
        }
    }
    assert!(seen > 20, "only {seen} names were read");
    assert_eq!(taken, Vec::<String>::new());
}
