//! Parsing markup from Rust tokens.
//!
//! Markup is parsed from a token stream, not from text: a `rsx!` body is
//! already tokens, and a `.rsx` file is tokenized by the host language's
//! own lexer (`proc_macro2`). That is why the grammar has no bare text —
//! loose prose is not a token stream — and why it is identical in both
//! carriers by construction.

use std::str::FromStr;

use proc_macro2::{Delimiter, Group, Span, TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream, Parser};
use syn::{Expr, Ident, Lit, Pat, Path, Token, braced};

use crate::ast::{Attr, AttrValue, Child, Element, ElseBranch, IfChild, Markup, MatchArm};

/// How deep markup may nest, as a budget (L2-F6; U32 fix round 1, M3).
///
/// Each element, fragment, and `if`/`match`/`for` child costs 1 where it
/// opens; each bracket (`(…)`, `[…]`, `{…}`) of the Rust inside markup
/// (an attribute value, a braced child, a condition, a guard, a pattern)
/// costs [`RUST_GROUP_COST`], counted from the level the Rust stands at.
/// `syn` recurses several frames per bracket it parses, so a bracket costs
/// a few markup levels' worth of stack. Every pass over the tree (parse,
/// lowering, formatting, the `.rsx` compiler) recurses at most once per
/// unit, and markup at the full budget — of any construct, or any mix —
/// parses, lowers, and formats on a 2 MiB thread stack in an unoptimized
/// build, with a third of it to spare (the tests check each construct at
/// the bound; a nested `if` costs about 9 KiB of stack, a bracket `syn`
/// parses about 22 KiB). Past it, the markup is an error, never a stack
/// overflow. It was 256 nested levels of any kind until U32's fix round
/// 1, which overflowed that stack for `if` children and for Rust brackets.
pub const MAX_DEPTH: usize = 160;

/// What one bracket of the Rust inside markup costs against [`MAX_DEPTH`]
/// (see there).
pub const RUST_GROUP_COST: usize = 3;

/// How deep the token groups of a whole input (a `rsx!` body, a `.rsx`
/// file) may nest, checked without recursion before anything recurses over
/// them (`syn` buffers a stream one frame per group, a few hundred bytes
/// each). Looser than [`MAX_DEPTH`], which bounds markup and the Rust in
/// it: a `match` child opens two groups a level, and a `.rsx` file's plain
/// Rust is only scanned.
pub(crate) const MAX_GROUP_DEPTH: usize = 4 * MAX_DEPTH;

/// How the parse reads the Rust inside markup.
#[derive(Debug, Clone, Copy)]
struct Mode {
    /// For the `.rsx` compiler: Rust is not parsed but kept as written
    /// (`Expr::Verbatim`), because in a `.rsx` file it may still hold
    /// markup the compiler has not wrapped yet. Only the extent is found,
    /// with the same `syn` rule the macro will apply to the wrapped tokens.
    verbatim: bool,
    /// Levels open around the construct being parsed.
    depth: usize,
}

impl Mode {
    /// One level deeper, or an error at `span` past [`MAX_DEPTH`].
    fn deeper(self, span: Span) -> syn::Result<Self> {
        if self.depth >= MAX_DEPTH {
            return Err(syn::Error::new(
                span,
                format!("markup is nested too deeply: more than {MAX_DEPTH} levels"),
            ));
        }
        Ok(Self { depth: self.depth + 1, ..self })
    }

    /// An error at `span` unless Rust whose brackets nest `groups` deep
    /// fits the budget at this level.
    fn fits_rust(self, groups: usize, span: Span) -> syn::Result<()> {
        if self.depth + groups * RUST_GROUP_COST > MAX_DEPTH {
            return Err(syn::Error::new(
                span,
                format!(
                    "markup is nested too deeply: the Rust here nests {groups} brackets deep at \
                     markup level {}, past the budget of {MAX_DEPTH} (a bracket counts \
                     {RUST_GROUP_COST} levels)",
                    self.depth
                ),
            ));
        }
        Ok(())
    }
}

/// How deep `tokens`' groups nest (no recursion).
fn group_depth(tokens: &TokenStream) -> usize {
    let mut deepest = 0;
    let mut pending: Vec<(TokenStream, usize)> = vec![(tokens.clone(), 0)];
    while let Some((stream, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        for token in stream {
            if let TokenTree::Group(group) = token {
                pending.push((group.stream(), depth + 1));
            }
        }
    }
    deepest
}

/// The Rust at the start of `input` that `rule` reads, bounded by the
/// budget before `rule` recurses over it: its extent is found flat
/// ([`extent`]), its brackets counted, and only then is it parsed — kept
/// as written in the `.rsx` compiler's mode (`Expr::Verbatim`), or by
/// `rule` otherwise.
fn bounded_rust<T>(
    input: ParseStream<'_>,
    mode: Mode,
    rule: fn(ParseStream<'_>) -> syn::Result<T>,
    verbatim: fn(TokenStream) -> T,
) -> syn::Result<T> {
    let span = input.span();
    let tokens = extent(input, rule)?;
    mode.fits_rust(group_depth(&tokens), span)?;
    if mode.verbatim {
        return Ok(verbatim(tokens));
    }
    whole(tokens, rule)
}

/// `rule` over all of `tokens`.
fn whole<T>(tokens: TokenStream, rule: fn(ParseStream<'_>) -> syn::Result<T>) -> syn::Result<T> {
    (|input: ParseStream<'_>| {
        let parsed = rule(input)?;
        if !input.is_empty() {
            return Err(input.error("unexpected token"));
        }
        Ok(parsed)
    })
    .parse2(tokens)
}

/// A pattern (a `match` arm's, a `for`'s), bounded like any Rust in markup.
fn bounded_pat(input: ParseStream<'_>, mode: Mode) -> syn::Result<Pat> {
    bounded_rust(
        input,
        Mode { verbatim: false, ..mode },
        Pat::parse_multi_with_leading_vert,
        |_| Pat::Verbatim(TokenStream::new()),
    )
}

const PARSED: Mode = Mode { verbatim: false, depth: 0 };

/// A whole markup expression. Private, and reached only through
/// [`parse_markup`], which bounds the tokens' nesting first: a public
/// `Parse` impl let callers skip that bound (U32 fix round 1, M4).
fn markup(input: ParseStream<'_>) -> syn::Result<Markup> {
    let context = if input.peek(Token![in]) {
        input.parse::<Token![in]>()?;
        let context = input.parse::<Expr>()?;
        input.parse::<Token![,]>().map_err(|error| {
            syn::Error::new(
                error.span(),
                "expected `,` after the component context: `in context, <Element …/>`",
            )
        })?;
        Some(context)
    } else {
        None
    };
    if input.peek(Token![<]) && input.peek2(Token![>]) {
        return Err(input.error(
            "a markup expression evaluates to one `Node`, so its root must be an element, not a fragment",
        ));
    }
    if !input.peek(Token![<]) {
        return Err(input.error("expected an element: `<Column key=\"…\">…</Column>`"));
    }
    let root = parse_element(input, PARSED)?;
    if !input.is_empty() {
        return Err(input.error(
            "a markup expression has exactly one root element; wrap several in a container",
        ));
    }
    Ok(Markup { context, root })
}

/// Parses one markup expression (what `rsx!` receives).
///
/// # Errors
///
/// The tokens are not a markup expression; the error is spanned to the
/// offending token.
pub fn parse_markup(tokens: TokenStream) -> syn::Result<Markup> {
    shallow(&tokens)?;
    markup.parse2(tokens)
}

/// An error when `tokens` nest groups more than [`MAX_GROUP_DEPTH`] deep. `syn`
/// recurses once per group just to read tokens, so this is checked first,
/// without recursion (L2-F6).
pub(crate) fn shallow(tokens: &TokenStream) -> syn::Result<()> {
    let mut pending: Vec<(TokenStream, usize)> = vec![(tokens.clone(), 0)];
    while let Some((stream, depth)) = pending.pop() {
        for token in stream {
            if let TokenTree::Group(group) = token {
                if depth >= MAX_GROUP_DEPTH {
                    return Err(syn::Error::new(
                        group.span_open(),
                        format!(
                            "markup is nested too deeply: groups nest more than {MAX_GROUP_DEPTH} deep"
                        ),
                    ));
                }
                pending.push((group.stream(), depth + 1));
            }
        }
    }
    Ok(())
}

/// Parses one element from the start of `tokens`, returning it and the
/// tokens after it — how the `.rsx` compiler finds where an element ends.
///
/// # Errors
///
/// The tokens do not start with a well-formed element.
pub fn parse_leading_element(tokens: TokenStream) -> syn::Result<(Element, TokenStream)> {
    shallow(&tokens)?;
    let parser = |input: ParseStream<'_>| {
        let element = parse_element(input, PARSED)?;
        let rest: TokenStream = input.parse()?;
        Ok((element, rest))
    };
    parser.parse2(tokens)
}

/// The `.rsx` compiler's view of the element next in `input`: the same
/// grammar, with every Rust expression kept as written (`Expr::Verbatim`),
/// read in place so the rest of the stream is never copied (U32 fix round
/// 1, M5). The caller has bounded the stream's group nesting.
pub(crate) fn scan_element(input: ParseStream<'_>) -> syn::Result<Element> {
    parse_element(input, Mode { verbatim: true, depth: 0 })
}

// The functions a nesting level passes through (`parse_element`,
// `parse_child`, `parse_children_*`, `parse_if`) keep only small locals and
// leave the token-by-token work to helpers that return before the next
// level starts: unoptimized builds give every temporary its own stack slot,
// and `MAX_DEPTH` levels must fit a 2 MiB stack (L2-F6).
fn parse_element(input: ParseStream<'_>, mode: Mode) -> syn::Result<Element> {
    let open = input.parse::<Token![<]>()?;
    let mode = mode.deeper(open.span)?;
    let (name, attrs, spreads) = parse_open_tag(input, open.span, mode)?;
    if input.peek(Token![/]) {
        let close = parse_self_close(input)?;
        return Ok(Element {
            name,
            attrs,
            spreads,
            children: Vec::new(),
            open_span: open.span,
            close_span: close,
            self_closing: true,
        });
    }
    input.parse::<Token![>]>()?;
    let children = parse_children_until_close(input, &name, open.span, mode)?;
    let close = parse_closing_tag(input, &name, open.span)?;
    Ok(Element {
        name,
        attrs,
        spreads,
        children,
        open_span: open.span,
        close_span: close,
        self_closing: false,
    })
}

/// An element's name and attributes, up to (not including) its `/>` or `>`.
#[inline(never)]
fn parse_open_tag(
    input: ParseStream<'_>,
    open: Span,
    mode: Mode,
) -> syn::Result<(Path, Vec<Attr>, Vec<Expr>)> {
    let name: Path = input
        .call(Path::parse_mod_style)
        .map_err(|error| syn::Error::new(error.span(), "expected an element name after `<`"))?;
    let mut attrs = Vec::new();
    let mut spreads = Vec::new();
    loop {
        if input.is_empty() {
            return Err(syn::Error::new(
                open,
                format!("`<{}>` is never closed", path_string(&name)),
            ));
        }
        if input.peek(Token![/]) || input.peek(Token![>]) {
            break;
        }
        if input.peek(Token![..]) {
            input.parse::<Token![..]>()?;
            let spread = if input.peek(syn::token::Brace) {
                let content;
                braced!(content in input);
                parse_whole_expr(&content, mode)?
            } else {
                Expr::Path(input.parse()?)
            };
            spreads.push(spread);
            continue;
        }
        if input.peek(Lit) {
            return Err(input.error("expected an attribute name; text is written as `text=\"…\"`"));
        }
        let attr_name = Ident::parse_any(input).map_err(|error| {
            syn::Error::new(error.span(), "expected an attribute name, `/>`, or `>`")
        })?;
        let value = if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            if input.peek(syn::token::Brace) {
                let content;
                braced!(content in input);
                AttrValue::Expr(parse_whole_expr(&content, mode)?)
            } else if input.peek(Lit) {
                AttrValue::Lit(input.parse()?)
            } else if input.peek(Token![-]) {
                // A negative number: `margin=-4`.
                let minus = input.parse::<Token![-]>()?;
                let lit: Lit = input.parse()?;
                AttrValue::Expr(syn::parse_quote_spanned!(minus.span=> -#lit))
            } else {
                return Err(input.error(format!(
                    "expected a value for `{attr_name}`: a literal (`{attr_name}=\"…\"`) or a braced expression (`{attr_name}={{…}}`)"
                )));
            }
        } else {
            AttrValue::Flag
        };
        if attrs.iter().any(|existing: &Attr| existing.name == attr_name)
            && attr_name != "transition"
        {
            return Err(syn::Error::new(attr_name.span(), format!("`{attr_name}` is set twice")));
        }
        attrs.push(Attr { name: attr_name, value });
    }
    Ok((name, attrs, spreads))
}

#[inline(never)]
fn parse_self_close(input: ParseStream<'_>) -> syn::Result<Span> {
    input.parse::<Token![/]>()?;
    Ok(input.parse::<Token![>]>()?.span)
}

/// `</name>`, which must match the element's own name.
#[inline(never)]
fn parse_closing_tag(input: ParseStream<'_>, name: &Path, open: Span) -> syn::Result<Span> {
    input.parse::<Token![<]>()?;
    input.parse::<Token![/]>()?;
    let closing: Path = input.call(Path::parse_mod_style)?;
    if path_string(&closing) != path_string(name) {
        return Err(syn::Error::new(
            open,
            format!(
                "`<{}>` is closed by `</{}>`; close it with `</{}>`",
                path_string(name),
                path_string(&closing),
                path_string(name)
            ),
        ));
    }
    Ok(input.parse::<Token![>]>()?.span)
}

fn parse_children_until_close(
    input: ParseStream<'_>,
    name: &Path,
    open: Span,
    mode: Mode,
) -> syn::Result<Vec<Child>> {
    let mut children = Vec::new();
    loop {
        if input.is_empty() {
            return Err(syn::Error::new(
                open,
                format!("`<{}>` is never closed", path_string(name)),
            ));
        }
        if input.peek(Token![<]) && input.peek2(Token![/]) {
            return Ok(children);
        }
        children.push(parse_child(input, mode)?);
    }
}

fn parse_children_to_end(input: ParseStream<'_>, mode: Mode) -> syn::Result<Vec<Child>> {
    let mut children = Vec::new();
    while !input.is_empty() {
        children.push(parse_child(input, mode)?);
    }
    Ok(children)
}

fn parse_child(input: ParseStream<'_>, mode: Mode) -> syn::Result<Child> {
    if input.peek(Token![<]) && input.peek2(Token![>]) {
        parse_fragment(input, mode)
    } else if input.peek(Token![<]) {
        Ok(Child::Element(parse_element(input, mode)?))
    } else if input.peek(syn::token::Brace) {
        parse_braced_child(input, mode)
    } else if input.peek(Token![if]) {
        Ok(Child::If(parse_if(input, mode)?))
    } else if input.peek(Token![match]) {
        parse_match(input, mode)
    } else if input.peek(Token![for]) {
        parse_for(input, mode)
    } else {
        Err(not_a_child(input))
    }
}

#[inline(never)]
fn not_a_child(input: ParseStream<'_>) -> syn::Error {
    if input.peek(Lit) {
        input.error(
            "text is not allowed between tags: write it as an attribute (`text=\"…\"`) or a braced expression (`{…}`)",
        )
    } else {
        input.error("expected an element, `{expression}`, `if`, `match`, `for`, or a closing tag")
    }
}

#[inline(never)]
fn parse_braced_child(input: ParseStream<'_>, mode: Mode) -> syn::Result<Child> {
    let content;
    braced!(content in input);
    Ok(Child::Expr(parse_whole_expr(&content, mode)?))
}

fn parse_fragment(input: ParseStream<'_>, mode: Mode) -> syn::Result<Child> {
    let open = input.parse::<Token![<]>()?;
    let mode = mode.deeper(open.span)?;
    input.parse::<Token![>]>()?;
    let mut children = Vec::new();
    loop {
        if input.is_empty() {
            return Err(syn::Error::new(open.span, "`<>` is never closed by `</>`"));
        }
        if fragment_closes(input)? {
            return Ok(Child::Fragment(children));
        }
        children.push(parse_child(input, mode)?);
    }
}

/// Takes a `</>` if one is next.
#[inline(never)]
fn fragment_closes(input: ParseStream<'_>) -> syn::Result<bool> {
    if input.peek(Token![<]) && input.peek2(Token![/]) && input.peek3(Token![>]) {
        input.parse::<Token![<]>()?;
        input.parse::<Token![/]>()?;
        input.parse::<Token![>]>()?;
        return Ok(true);
    }
    Ok(false)
}

fn parse_match(input: ParseStream<'_>, mode: Mode) -> syn::Result<Child> {
    let keyword = input.parse::<Token![match]>()?;
    let mode = mode.deeper(keyword.span)?;
    let expr = condition(input, mode)?;
    let content;
    braced!(content in input);
    let mut arms = Vec::new();
    while !content.is_empty() {
        let (pat, guard) = parse_arm_head(&content, mode)?;
        let body = parse_arm_body(&content, mode)?;
        if content.peek(Token![,]) {
            content.parse::<Token![,]>()?;
        }
        arms.push(MatchArm { pat, guard, body });
    }
    Ok(Child::Match { expr, arms })
}

/// A match arm's pattern and guard, and its `=>`.
#[inline(never)]
fn parse_arm_head(input: ParseStream<'_>, mode: Mode) -> syn::Result<(Pat, Option<Expr>)> {
    let pat = bounded_pat(input, mode)?;
    let guard = if input.peek(Token![if]) {
        input.parse::<Token![if]>()?;
        Some(rust_guard(input, mode)?)
    } else {
        None
    };
    input.parse::<Token![=>]>()?;
    Ok((pat, guard))
}

fn parse_arm_body(input: ParseStream<'_>, mode: Mode) -> syn::Result<Vec<Child>> {
    if input.peek(syn::token::Brace) {
        braced_children(input, mode)
    } else {
        Ok(vec![parse_child(input, mode)?])
    }
}

fn parse_for(input: ParseStream<'_>, mode: Mode) -> syn::Result<Child> {
    let keyword = input.parse::<Token![for]>()?;
    let mode = mode.deeper(keyword.span)?;
    let (pat, expr) = parse_for_head(input, mode)?;
    Ok(Child::For { pat, expr, body: braced_children(input, mode)? })
}

/// `pattern in expression`, up to the body.
#[inline(never)]
fn parse_for_head(input: ParseStream<'_>, mode: Mode) -> syn::Result<(Pat, Expr)> {
    let pat = bounded_pat(input, mode)?;
    input.parse::<Token![in]>()?;
    Ok((pat, rust_until_body(input, mode)?))
}

/// An `if` child, and each `else if` after it as one level deeper.
fn parse_if(input: ParseStream<'_>, mode: Mode) -> syn::Result<IfChild> {
    let keyword = input.parse::<Token![if]>()?;
    let mode = mode.deeper(keyword.span)?;
    let cond = condition(input, mode)?;
    let then = braced_children(input, mode)?;
    let otherwise = if !else_follows(input)? {
        None
    } else if input.peek(Token![if]) {
        Some(Box::new(ElseBranch::If(parse_if(input, mode)?)))
    } else {
        Some(Box::new(ElseBranch::Block(braced_children(input, mode)?)))
    };
    Ok(IfChild { cond, then, otherwise })
}

/// Takes an `else` if one is next.
#[inline(never)]
fn else_follows(input: ParseStream<'_>) -> syn::Result<bool> {
    if input.peek(Token![else]) {
        input.parse::<Token![else]>()?;
        return Ok(true);
    }
    Ok(false)
}

/// `{ children }`.
fn braced_children(input: ParseStream<'_>, mode: Mode) -> syn::Result<Vec<Child>> {
    let content;
    braced!(content in input);
    parse_children_to_end(&content, mode)
}

/// The whole content of an attribute's or a child's braces, at `mode`'s
/// level; the braces themselves are one bracket.
fn parse_whole_expr(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    if input.is_empty() {
        return Err(input.error("expected an expression inside the braces"));
    }
    let span = input.span();
    let tokens: TokenStream = input.parse()?;
    mode.fits_rust(1 + group_depth(&tokens), span)?;
    if mode.verbatim {
        return Ok(Expr::Verbatim(tokens));
    }
    (|input: ParseStream<'_>| {
        let expr = input.parse::<Expr>()?;
        if !input.is_empty() {
            return Err(input.error("expected one expression inside the braces"));
        }
        Ok(expr)
    })
    .parse2(tokens)
}

#[inline(never)]
fn condition(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    rust_until_body(input, mode)
}

/// The condition of an `if`, the scrutinee of a `match`, or the iterated
/// expression of a `for`: Rust up to the body's brace, by `syn`'s own rule
/// for where such an expression ends (L2-F5).
fn rust_until_body(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    bounded_rust(input, mode, Expr::parse_without_eager_brace, Expr::Verbatim)
}

/// A match arm's guard, which runs to its `=>`.
fn rust_guard(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    bounded_rust(input, mode, Expr::parse, Expr::Verbatim)
}

/// The extent of the Rust at the start of `input`, as written, found by
/// `rule` — the very parse the macro applies to it once
/// the `.rsx` compiler has wrapped any markup inside it.
///
/// The Rust may hold markup the compiler has not wrapped yet, which `syn`
/// would refuse, so `rule` runs over a copy in which every group's content
/// is a placeholder (`( _ )`, `[ _ ]`, `{}`). Where an expression ends
/// depends on the tokens at its own level — which group is the closure's
/// body, which is the `if`'s — never on what is inside a group, so the
/// copy ends where the wrapped original will.
///
/// The copy grows a stretch at a time, each stretch ending after a brace
/// group or before a `=>` (where such an expression can end), and `rule`
/// stops at the first stretch it does not read to the end: an `if` among
/// many siblings costs its own condition, not everything after it (U32 fix
/// round 1, M5).
fn extent<T>(
    input: ParseStream<'_>,
    rule: fn(ParseStream<'_>) -> syn::Result<T>,
) -> syn::Result<TokenStream> {
    let mut copy: Vec<TokenTree> = Vec::new();
    let mut cursor = input.cursor();
    let consumed = loop {
        let mut before_arrow = false;
        let mut at_end = true;
        while let Some((tree, next)) = cursor.token_tree() {
            if let TokenTree::Punct(punct) = &tree {
                let arrow = punct.as_char() == '='
                    && punct.spacing() == proc_macro2::Spacing::Joint
                    && next.punct().is_some_and(|(after, _)| after.as_char() == '>');
                if arrow && !copy.is_empty() {
                    before_arrow = true;
                    at_end = false;
                    break;
                }
            }
            let brace =
                matches!(&tree, TokenTree::Group(group) if group.delimiter() == Delimiter::Brace);
            copy.push(placeholder(&tree));
            cursor = next;
            if brace {
                at_end = false;
                break;
            }
        }
        let total = copy.len();
        let read = (|stream: ParseStream<'_>| {
            rule(stream)?;
            let after: TokenStream = stream.parse()?;
            Ok(total - after.into_iter().count())
        })
        .parse2(copy.iter().cloned().collect());
        match read {
            Ok(consumed) if consumed < total || before_arrow || at_end => break consumed,
            // Nothing after a `=>` can mend an expression before it.
            Err(error) if at_end || before_arrow => return Err(error),
            // Read to the end of a stretch that the expression may go on
            // past, or refused where more tokens may mend it: read on.
            Ok(_) | Err(_) => {}
        }
    };
    let taken = input.step(|cursor| {
        let mut cursor = *cursor;
        let mut taken = Vec::with_capacity(consumed);
        for _ in 0..consumed {
            let Some((tree, rest)) = cursor.token_tree() else { break };
            taken.push(tree);
            cursor = rest;
        }
        Ok((taken, cursor))
    })?;
    Ok(taken.into_iter().collect())
}

/// `token`, with a group's content replaced by a placeholder that is valid
/// wherever a group of that kind can stand (expression, pattern, type).
fn placeholder(token: &TokenTree) -> TokenTree {
    let TokenTree::Group(group) = token else { return token.clone() };
    let content = match group.delimiter() {
        Delimiter::Parenthesis | Delimiter::Bracket => {
            TokenStream::from_str("_").unwrap_or_default()
        }
        Delimiter::Brace | Delimiter::None => TokenStream::new(),
    };
    let mut copy = Group::new(group.delimiter(), content);
    copy.set_span(group.span());
    TokenTree::Group(copy)
}

pub(crate) fn path_string(path: &Path) -> String {
    path.segments.iter().map(|segment| segment.ident.to_string()).collect::<Vec<_>>().join("::")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{format_markup, lower};

    fn on_small_stack(test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(test)
            .expect("spawns")
            .join()
            .expect("no panic, no overflow");
    }

    // L2-F6 (plan Task 2.3 step 1), on a 2 MiB stack so it fails by
    // overflow, not by luck on a larger one.
    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        on_small_stack(|| {
            let depth = 10_000;
            let source = format!("{}{}", "<Column>".repeat(depth), "</Column>".repeat(depth));
            let tokens: TokenStream = source.parse().expect("tokenizes");
            let error = parse_markup(tokens).expect_err("too deep");
            assert!(error.to_string().contains("nested too deeply"), "{error}");
            for child in ["<>", "if c {", "match m { _ => {", "for x in y {"] {
                let close = match child {
                    "<>" => "</>",
                    "match m { _ => {" => "}}",
                    _ => "}",
                };
                let source = format!(
                    "<Column key=\"c\">{}{}</Column>",
                    child.repeat(depth),
                    close.repeat(depth)
                );
                let tokens: TokenStream = source.parse().expect("tokenizes");
                let error = parse_markup(tokens).expect_err("too deep");
                assert!(error.to_string().contains("nested too deeply"), "{child}: {error}");
            }
            let chain = format!(
                "<Column key=\"c\">if a {{}}{} else {{}}</Column>",
                " else if a {}".repeat(depth)
            );
            let error = parse_markup(chain.parse().expect("tokenizes")).expect_err("too deep");
            assert!(error.to_string().contains("nested too deeply"), "else-if chain: {error}");
        });
    }

    /// Markup nesting `kind` `n` deep inside one element, and the deepest
    /// `n` the budget allows for it (U32 fix round 1, M3).
    pub(crate) fn nested(kind: &str, n: usize) -> String {
        let leaf = "<Label key=\"l\" text=\"x\" />";
        let around = |open: &str, close: &str| {
            format!("<Column key=\"c\">{}{leaf}{}</Column>", open.repeat(n), close.repeat(n))
        };
        let rust = |open: &str, close: &str| {
            format!("<Label key=\"l\" text={{{}1{}}} />", open.repeat(n), close.repeat(n))
        };
        match kind {
            "element" => {
                format!("{}{leaf}{}", "<Column key=\"c\">".repeat(n - 1), "</Column>".repeat(n - 1))
            }
            "if" => around("if c {", "}"),
            "else-if" => format!(
                "<Column key=\"c\">if c {{}}{} else {{ {leaf} }}</Column>",
                " else if c {}".repeat(n - 1)
            ),
            "for" => around("for x in y {", "}"),
            "match" => around("match m { _ => {", "}}"),
            "fragment" => around("<>", "</>"),
            "blocks" => rust("{", "}"),
            "parens" => rust("(", ")"),
            "brackets" => rust("[", "]"),
            "condition" => format!(
                "<Column key=\"c\">if {}c{} {{ {leaf} }}</Column>",
                "(".repeat(n),
                ")".repeat(n)
            ),
            "pattern" => format!(
                "<Column key=\"c\">match m {{ {}x{} => {leaf} }}</Column>",
                "(".repeat(n),
                ")".repeat(n)
            ),
            _ => unreachable!("{kind}"),
        }
    }

    pub(crate) const KINDS: [&str; 11] = [
        "element",
        "if",
        "else-if",
        "for",
        "match",
        "fragment",
        "blocks",
        "parens",
        "brackets",
        "condition",
        "pattern",
    ];

    pub(crate) fn deepest(kind: &str) -> usize {
        match kind {
            // The element itself is a level.
            "element" => MAX_DEPTH,
            // The column, then `n` levels, then the label.
            "if" | "else-if" | "for" | "match" | "fragment" => MAX_DEPTH - 2,
            // The label, then its braces and `n` brackets inside them.
            "blocks" | "parens" | "brackets" => (MAX_DEPTH - 1) / RUST_GROUP_COST - 1,
            // The column and the `if`/`match`, then `n` brackets.
            "condition" | "pattern" => (MAX_DEPTH - 2) / RUST_GROUP_COST,
            _ => unreachable!("{kind}"),
        }
    }

    // The deepest markup the budget allows, of every construct, parses,
    // lowers, and formats on the same small stack, and one level more is
    // an error: the bound on the parse bounds every pass (L2-F6; U32 fix
    // round 1, M3 — Rust brackets inside markup and nested `if` children
    // within the old bound overflowed this stack).
    #[test]
    fn the_deepest_markup_allowed_parses_lowers_and_formats_on_a_small_stack() {
        for kind in KINDS {
            on_small_stack(move || {
                let source = nested(kind, deepest(kind));
                let markup = parse_markup(source.parse().expect("tokenizes"))
                    .unwrap_or_else(|error| panic!("{kind}: {error}"));
                lower(&markup).unwrap_or_else(|error| panic!("{kind}: {error}"));
                assert!(format_markup(&markup, &source, 0).contains("<Label"), "{kind}");
                let source = nested(kind, deepest(kind) + 1);
                let error = parse_markup(source.parse().expect("tokenizes"))
                    .expect_err(&format!("{kind} one level past the budget"));
                assert!(error.to_string().contains("nested too deeply"), "{kind}: {error}");
            });
        }
    }
}
