//! Where a statement ends without a `;`: at the `}` of its own block.
//!
//! In a block, Rust ends a statement that is an item with a body, a macro
//! call in braces, an `if`, `match`, `for`, `while`, or `loop`, or a block of
//! any kind but `async` at its closing brace, and begins the next one there.
//! So a `<` after that brace begins an element, as it does after a `;`:
//! `if done { return end(); } <Column …>`. A block that is a part of a larger
//! expression ends nothing, and a `<` after it compares: `({ a } < b)`,
//! `let x = match a { … } < b;`, `if { a } < b { … }`.
//!
//! It is read from the tokens: the header of an item at its own level, where
//! `<` and `>` are always generics, and a condition by `syn`
//! ([`crate::parse::until_body`]). A condition too long for that ends no
//! statement here, and the `<` stays as it is.

use proc_macro2::{Delimiter, TokenTree};

use crate::rsx_file::function_body;

/// Where in `tokens` the group is with which the statement that starts at
/// `at` ends, if it ends with one of its own and so needs no `;`.
pub(crate) fn block_end(tokens: &[TokenTree], mut at: usize) -> Option<usize> {
    while is_punct(tokens, at, '#') {
        at += 1 + usize::from(is_punct(tokens, at + 1, '!'));
        group(tokens, at, Delimiter::Bracket)?;
        at += 1;
    }
    // A label: `'name:`.
    if is_punct(tokens, at, '\'') && is_punct(tokens, at + 2, ':') {
        at += 3;
    }
    if let Some(block) = group(tokens, at, Delimiter::Brace) {
        return Some(block);
    }
    let Some(TokenTree::Ident(word)) = tokens.get(at) else { return call(tokens, at) };
    match word.to_string().as_str() {
        "if" => if_end(tokens, at),
        "while" | "match" => body(tokens, at + 1),
        "for" => body(tokens, in_word(tokens, at)? + 1),
        name if name != "extern" && group(tokens, at + 1, Delimiter::Brace).is_some() => {
            crate::parse::is_block(&tokens[at..=at + 1]).then_some(at + 1)
        }
        _ => call(tokens, at).or_else(|| item_end(tokens, at)),
    }
}

/// The last block of the `if` at `at`.
fn if_end(tokens: &[TokenTree], mut at: usize) -> Option<usize> {
    loop {
        let then = body(tokens, at + 1)?;
        if !is_word(tokens, then + 1, "else") {
            return Some(then);
        }
        if !is_word(tokens, then + 2, "if") {
            return group(tokens, then + 2, Delimiter::Brace);
        }
        at = then + 2;
    }
}

/// The body after the condition that starts at `at`.
fn body(tokens: &[TokenTree], at: usize) -> Option<usize> {
    let length = crate::parse::until_body(tokens.get(at..)?)?;
    group(tokens, at + length, Delimiter::Brace)
}

/// The `in` of the `for` at `at`: no pattern has one.
fn in_word(tokens: &[TokenTree], at: usize) -> Option<usize> {
    (at..tokens.len())
        .take_while(|&at| !is_punct(tokens, at, ';'))
        .find(|&at| is_word(tokens, at, "in"))
}

/// The braces of the macro call at `at`, `macro_rules! name { … }` too.
fn call(tokens: &[TokenTree], mut at: usize) -> Option<usize> {
    let colons = |at| is_punct(tokens, at, ':') && is_punct(tokens, at + 1, ':');
    if colons(at) {
        at += 2;
    }
    // `return !{ … }` calls nothing.
    if ["return", "break", "yield", "become"].iter().any(|word| is_word(tokens, at, word)) {
        return None;
    }
    while let Some(TokenTree::Ident(_)) = tokens.get(at) {
        at += 1;
        if !colons(at) {
            break;
        }
        at += 2;
    }
    if !is_punct(tokens, at, '!') {
        return None;
    }
    at += 1;
    if let Some(TokenTree::Ident(_)) = tokens.get(at) {
        at += 1;
    }
    group(tokens, at, Delimiter::Brace)
}

/// The body of the item at `at`, whatever words (`pub`, `const`, `default`)
/// are before the one that says what it is. No expression has such a word
/// after its first, but `union` is a name too.
fn item_end(tokens: &[TokenTree], mut at: usize) -> Option<usize> {
    while let Some(TokenTree::Ident(word)) = tokens.get(at) {
        at += 1;
        let named = matches!(tokens.get(at), Some(TokenTree::Ident(_)));
        match word.to_string().as_str() {
            "pub" => at += usize::from(group(tokens, at, Delimiter::Parenthesis).is_some()),
            "extern" => {
                at += usize::from(matches!(tokens.get(at), Some(TokenTree::Literal(_))));
                if let Some(block) = group(tokens, at, Delimiter::Brace) {
                    return Some(block);
                }
            }
            "fn" if named => return function_body(tokens, at - 1).ok().map(|(body, _)| body),
            "impl" => return after_header(tokens, at),
            "struct" | "enum" | "union" | "trait" | "mod" if named => {
                return after_header(tokens, at);
            }
            _ => {}
        }
    }
    None
}

/// The first braces from `at` on that no `<…>` is around: those in one are a
/// constant's.
fn after_header(tokens: &[TokenTree], at: usize) -> Option<usize> {
    let mut angles = 0_usize;
    for at in at..tokens.len() {
        if angles == 0 && group(tokens, at, Delimiter::Brace).is_some() {
            return Some(at);
        } else if is_punct(tokens, at, ';') {
            return None;
        } else if is_punct(tokens, at, '<') {
            angles += 1;
        } else if is_punct(tokens, at, '>') && !is_punct(tokens, at - 1, '-') {
            angles = angles.saturating_sub(1);
        }
    }
    None
}

/// `at`, if a group in `delimiter` is there.
fn group(tokens: &[TokenTree], at: usize, delimiter: Delimiter) -> Option<usize> {
    matches!(tokens.get(at), Some(TokenTree::Group(group)) if group.delimiter() == delimiter)
        .then_some(at)
}

fn is_punct(tokens: &[TokenTree], at: usize, character: char) -> bool {
    matches!(tokens.get(at), Some(TokenTree::Punct(punct)) if punct.as_char() == character)
}

fn is_word(tokens: &[TokenTree], at: usize, word: &str) -> bool {
    matches!(tokens.get(at), Some(TokenTree::Ident(ident)) if ident == word)
}
