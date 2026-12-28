//! Parsing markup from Rust tokens.
//!
//! Markup is parsed from a token stream, not from text: a `rsx!` body is
//! already tokens, and a `.rsx` file is tokenized by the host language's
//! own lexer (`proc_macro2`). That is why the grammar has no bare text —
//! loose prose is not a token stream — and why it is identical in both
//! carriers by construction.

use std::str::FromStr;

use proc_macro2::{Delimiter, Group, Spacing, Span, TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream, Parser};
use syn::{Expr, Ident, Lit, Pat, Path, Token, braced};

use crate::ast::{Attr, AttrValue, Child, Element, ElseBranch, IfChild, Markup, MatchArm};

/// How deep markup may nest, as a budget (L2-F6; U32 fix rounds 1 and 2,
/// M3).
///
/// Each element, fragment, and `if`/`match`/`for` child costs 1 where it
/// opens; each bracket (`(…)`, `[…]`, `{…}`) of the Rust inside markup
/// (an attribute value, a braced child, a condition, a guard, a pattern)
/// costs [`RUST_GROUP_COST`], counted from the level the Rust stands at.
///
/// The Rust itself is never parsed here: it is kept as written
/// (`Expr::Verbatim`) and rustc parses it, as it parses any Rust, with a
/// stack that grows (U32 fix round 2, N3: `syn` recursed once per prefix
/// operator, closure, cast, or binary operator, which no bracket count
/// saw). Only where a condition, a scrutinee, an iterated expression, a
/// guard, or a pattern *ends* is found with `syn`, over a copy whose
/// brackets are emptied (`extent`), so that work recurses at most once
/// per token at the Rust's own level; each such token costs a level too,
/// checked before `syn` reads it.
///
/// Every pass over the tree (parse, lowering, formatting, the `.rsx`
/// compiler) recurses at most once per unit, and markup at the full
/// budget — of any construct, or any mix — parses, lowers, and formats on
/// a 2 MiB thread stack in an unoptimized build (the tests check each
/// construct at the bound). Past it, the markup is an error, never a stack
/// overflow. It was 256 nested levels of any kind until U32's fix round
/// 1, which overflowed that stack for `if` children and for Rust brackets.
pub const MAX_DEPTH: usize = 160;

/// What one bracket of the Rust inside markup costs against [`MAX_DEPTH`]
/// (see there).
pub const RUST_GROUP_COST: usize = 3;

/// Tokens of a condition, guard, or pattern that cost no level, so `if c`
/// and `x in xs` still fit at the deepest level (see [`extent`]).
const FREE_TOKENS: usize = 8;

/// How deep the token groups of a whole input (a `rsx!` body, a `.rsx`
/// file) may nest, checked without recursion before anything recurses over
/// them (`syn` buffers a stream one frame per group, a few hundred bytes
/// each). Looser than [`MAX_DEPTH`], which bounds markup and the Rust in
/// it: a `match` child opens two groups a level, and a `.rsx` file's plain
/// Rust is only scanned.
pub(crate) const MAX_GROUP_DEPTH: usize = 4 * MAX_DEPTH;

/// Where the parse stands. The Rust inside markup is always kept as
/// written (`Expr::Verbatim`): rustc parses it, and in a `.rsx` file it
/// may still hold markup the compiler has not wrapped yet.
#[derive(Debug, Clone, Copy)]
struct Mode {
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
        Ok(Self { depth: self.depth + 1 })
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

/// What a token costs [`syn_cost`] beyond its own level where `syn` goes
/// deeper for it than for a plain token, measured as the stack `syn` takes
/// per level on a small stack (U32 re-review 2, R1): an `<…>` (a generic
/// argument is a type, read some four times as deep as a parenthesis), a
/// group (a parenthesis or bracket around a type is twice as deep), and a
/// `&` or `*` before a type or a `->` (a level of type each).
pub(crate) const ANGLE_COST: usize = 8;
const GROUP_COST: usize = 2;
const TYPE_COST: usize = 4;

/// How deep `syn` can recurse reading `tokens`, found flat (no recursion):
/// every token costs a level while each bracket it stands in is open, a
/// group or an angle bracket `<…>` alike, and the brackets and prefixes
/// that `syn` reads as types cost more (`ANGLE_COST` and the rest). `syn`
/// reads at least one token per frame it enters and leaves a bracket's
/// frames when the bracket closes, so this bounds its depth whatever the
/// tokens are: prefix operators, closures, casts, `&` and `impl` chains,
/// generic arguments (U32 re-review 2, R1: `<` is no group, so a turbofish
/// nested past the budget reached `syn` unseen). An unclosed `<` (a
/// comparison) only overcounts, and a `&` or `*` costs more only while a
/// run of them lasts, so `a && b && c` stays cheap.
fn syn_cost(tokens: &TokenStream) -> usize {
    // Per open bracket, the tokens read in it; per open group, where its
    // count starts (its unclosed `<` go with it) and the `&`/`*` run open
    // before it, which lasts until the group closes.
    let mut counts: Vec<usize> = vec![0];
    let mut streams = vec![(tokens.clone().into_iter(), 0_usize, 0_usize)];
    let (mut sum, mut worst, mut run) = (0_usize, 0_usize, 0_usize);
    let (mut after_minus, mut after_quote) = (false, false);
    while let Some((stream, base, before)) = streams.last_mut() {
        let (base, before) = (*base, *before);
        let Some(token) = stream.next() else {
            streams.pop();
            sum -= run + before + counts.drain(base..).sum::<usize>();
            (run, after_minus, after_quote) = (0, false, false);
            continue;
        };
        let punct = |c: char| matches!(&token, TokenTree::Punct(p) if p.as_char() == c);
        // The `>` of `->` closes nothing; any other closes the innermost
        // `<` of this group, and is read in the bracket around it.
        let arrow = punct('>') && after_minus;
        if punct('>') && !arrow && counts.len() - 1 > base {
            sum -= counts.pop().unwrap_or_default();
        }
        let prefix = punct('&') || punct('*');
        let weight = 1 + if arrow || prefix { TYPE_COST } else { 0 };
        if let Some(count) = counts.last_mut() {
            *count += usize::from(!prefix) * weight;
        }
        if prefix {
            run += weight;
        }
        sum += weight;
        // A run of `&`/`*` goes on through `mut`, `const`, and lifetimes.
        let goes_on = prefix
            || punct('\'')
            || matches!(&token, TokenTree::Ident(ident)
                if after_quote || ident == "mut" || ident == "const");
        after_minus = matches!(&token, TokenTree::Punct(p)
            if p.as_char() == '-' && p.spacing() == proc_macro2::Spacing::Joint);
        after_quote = punct('\'');
        match &token {
            TokenTree::Group(group) => {
                counts.push(GROUP_COST);
                sum += GROUP_COST;
                streams.push((group.stream().into_iter(), counts.len() - 1, run));
                run = 0;
            }
            TokenTree::Punct(punct) if punct.as_char() == '<' => {
                counts.push(ANGLE_COST);
                sum += ANGLE_COST;
            }
            _ => {}
        }
        worst = worst.max(sum);
        if !goes_on && !matches!(&token, TokenTree::Group(_)) {
            sum -= run;
            run = 0;
        }
    }
    worst
}

/// The one way this crate has `syn` read Rust (U32 re-review 2, R1): an
/// error at `span` when `syn_cost` of `tokens` passes `budget` (itself
/// never past [`MAX_DEPTH`] and `FREE_TOKENS`), checked before `parser`
/// runs over them. `parser` must read them all, as `Parser::parse2`
/// requires. The `every_syn_parse_goes_through_bounded_syn` ratchet fails
/// when a direct `syn` parse of Rust appears anywhere else.
pub(crate) fn bounded_syn<T>(
    tokens: TokenStream,
    budget: usize,
    span: Span,
    parser: impl FnOnce(ParseStream<'_>) -> syn::Result<T>,
) -> syn::Result<T> {
    let budget = budget.min(MAX_DEPTH + FREE_TOKENS);
    let cost = syn_cost(&tokens);
    if cost > budget {
        return Err(syn::Error::new(
            span,
            format!(
                "nested too deeply: reading this Rust would go {cost} levels deep, past the \
                 budget of {budget} (each token counts a level inside each bracket, `<…>` \
                 included); bind part of it to a name"
            ),
        ));
    }
    Parser::parse2(parser, tokens)
}

/// The Rust at the start of `input` that `rule` would read, as written:
/// its extent is found flat ([`extent`], whose tokens are charged against
/// the budget before `syn` reads them) and its brackets counted.
fn bounded_rust(
    input: ParseStream<'_>,
    mode: Mode,
    rule: fn(ParseStream<'_>) -> syn::Result<()>,
) -> syn::Result<TokenStream> {
    let span = input.span();
    let tokens = extent(input, rule, mode)?;
    mode.fits_rust(group_depth(&tokens), span)?;
    Ok(tokens)
}

/// A pattern (a `match` arm's, a `for`'s), bounded like any Rust in markup.
fn bounded_pat(input: ParseStream<'_>, mode: Mode) -> syn::Result<Pat> {
    bounded_rust(input, mode, |input| Pat::parse_multi_with_leading_vert(input).map(drop))
        .map(Pat::Verbatim)
}

const TOP: Mode = Mode { depth: 0 };

/// A whole markup expression. Private, and reached only through
/// [`parse_markup`], which bounds the tokens' nesting first: a public
/// `Parse` impl let callers skip that bound (U32 fix round 1, M4).
fn markup(input: ParseStream<'_>) -> syn::Result<Markup> {
    let context = if input.peek(Token![in]) {
        input.parse::<Token![in]>()?;
        Some(component_context(input)?)
    } else {
        None
    };
    if input.peek(Token![<]) && input.peek2(Token![>]) {
        return Err(input.error(
            "a markup expression evaluates to one `Node`, so its root must be an element, not a fragment",
        ));
    }
    if !input.peek(Token![<]) {
        if context.is_some() {
            // The context ends at its first `,` outside brackets, and `<…>`
            // is not a bracket (U32 re-review 2, R4).
            return Err(input.error(
                "expected an element after the component context; a context with a `,` of \
                 its own (generic arguments: `in Ctx::<A, B>::get(), …`) goes in parentheses: \
                 `in (Ctx::<A, B>::get()), <Column key=\"…\">…</Column>`",
            ));
        }
        return Err(input.error("expected an element: `<Column key=\"…\">…</Column>`"));
    }
    let root = parse_element(input, TOP)?;
    if !input.is_empty() {
        return Err(input.error(
            "a markup expression has exactly one root element; wrap several in a container",
        ));
    }
    Ok(Markup { context, root })
}

/// `rsx!(in context, …)`'s context, as written, and the `,` after it: the
/// tokens up to the first `,` outside brackets (U32 fix round 2, N2: it
/// was parsed by `syn` with no budget).
#[inline(never)]
fn component_context(input: ParseStream<'_>) -> syn::Result<Expr> {
    let span = input.span();
    let tokens = input.step(|cursor| {
        let mut cursor = *cursor;
        let mut taken = Vec::new();
        while let Some((tree, next)) = cursor.token_tree() {
            if matches!(&tree, TokenTree::Punct(punct) if punct.as_char() == ',') {
                return Ok((taken, cursor));
            }
            taken.push(tree);
            cursor = next;
        }
        Err(syn::Error::new(
            span,
            "expected `,` after the component context: `in context, <Element …/>`",
        ))
    })?;
    if tokens.is_empty() {
        return Err(syn::Error::new(span, "expected the component context after `in`"));
    }
    input.parse::<Token![,]>()?;
    Ok(Expr::Verbatim(tokens.into_iter().collect()))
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
        let element = parse_element(input, TOP)?;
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
    parse_element(input, TOP)
}

/// The content of an `rsx!` in a `.rsx` file, whose Rust may hold markup of
/// its own; bounded as [`scan_element`] is.
pub(crate) fn scan_markup(input: ParseStream<'_>) -> syn::Result<Markup> {
    markup(input)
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
                // A plain path. Generic arguments would be parsed by `syn`
                // with no budget (U32 fix round 2, N2), so they go in braces.
                let braces = "a spread outside braces is a plain path; anything else, generic \
                              arguments too, is written in braces: `..{path::<T>()}`";
                let path = input.call(Path::parse_mod_style).map_err(|_| input.error(braces))?;
                if input.peek(Token![<]) {
                    return Err(input.error(braces));
                }
                Expr::Path(syn::ExprPath { attrs: Vec::new(), qself: None, path })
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
                AttrValue::Expr(Expr::Verbatim(quote::quote_spanned!(minus.span=> -#lit)))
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
    // One expression: a top-level `;` would end a statement, and a `,`
    // outside generic arguments and closure parameters would start another
    // value; both are errors here. A `,` this flat look cannot place (after
    // a comparison's `<`) still cannot split the value: the lowering puts it
    // in braces of its own (U32 re-review 2, R3: `on_change={|x| x,
    // secret: 2}` set another prop).
    if let Some(comma) = second_value(&tokens) {
        return Err(syn::Error::new(
            comma,
            "the braces hold one expression, and this `,` would start another; a tuple goes in \
             parentheses: `{(a, b)}`",
        ));
    }
    if let Some(semi) = tokens
        .clone()
        .into_iter()
        .find(|token| matches!(token, TokenTree::Punct(punct) if punct.as_char() == ';'))
    {
        return Err(syn::Error::new(
            semi.span(),
            "the braces hold one expression, and `;` ends a statement; for statements, write \
             a block inside them: `{ { a; b } }`",
        ));
    }
    mode.fits_rust(1 + group_depth(&tokens), span)?;
    Ok(Expr::Verbatim(tokens))
}

/// Where the first `,` of `tokens` stands outside any group, `<…>`, or
/// closure parameter list (`|a, b|`, `move |a, b|`), if one does.
///
/// It must never refuse what rustc accepts, so in doubt it answers `None`
/// and the lowering's braces keep the value whole for rustc to judge (U32
/// re-review 2 follow-up: a list opened right after another closed,
/// `|x| |a, b| a + b`, was taken for a binary `||`). A `|` is a binary
/// operator only after something that ends a value (a name that is no
/// keyword, a literal, a group, `?`), or as the second half of such a
/// `||`; any other `|` opens a parameter list, which only loses a refusal
/// if wrong.
fn second_value(tokens: &TokenStream) -> Option<Span> {
    /// Words after which an expression (and so a closure) may start.
    const BEFORE_EXPRESSION: [&str; 17] = [
        "async", "become", "box", "break", "do", "else", "gen", "if", "in", "let", "match", "move",
        "mut", "return", "static", "try", "yield",
    ];
    #[derive(PartialEq)]
    enum Last {
        // The start, an operator, a keyword, a closed parameter list.
        Other,
        // A complete operand: a `|` after it is binary.
        Value,
        // The first half of a binary `||`.
        Bar,
    }
    let (mut angles, mut params, mut after_arrow) = (0_usize, false, false);
    let (mut last, mut after_quote) = (Last::Other, false);
    for token in tokens.clone() {
        let next = match &token {
            TokenTree::Punct(punct) => match punct.as_char() {
                ',' if angles == 0 && !params => return Some(punct.span()),
                '<' => {
                    angles += 1;
                    Last::Other
                }
                '>' if !after_arrow => {
                    angles = angles.saturating_sub(1);
                    Last::Other
                }
                '|' if params => {
                    params = false;
                    Last::Other
                }
                '|' if last == Last::Value && punct.spacing() == Spacing::Joint => Last::Bar,
                '|' if last == Last::Value || last == Last::Bar => Last::Other,
                '|' => {
                    params = true;
                    Last::Other
                }
                '?' => Last::Value,
                _ => Last::Other,
            },
            // A label (`'a`) may come before a closure: `break 'a |x| x`.
            TokenTree::Ident(ident)
                if after_quote || BEFORE_EXPRESSION.iter().any(|word| ident == word) =>
            {
                Last::Other
            }
            TokenTree::Ident(_) | TokenTree::Literal(_) | TokenTree::Group(_) => Last::Value,
        };
        (after_arrow, after_quote) = match &token {
            TokenTree::Punct(punct) => (
                matches!(punct.as_char(), '-' | '=') && punct.spacing() == Spacing::Joint,
                punct.as_char() == '\'',
            ),
            _ => (false, false),
        };
        last = next;
    }
    None
}

#[inline(never)]
fn condition(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    rust_until_body(input, mode)
}

const UNTIL_BODY: fn(ParseStream<'_>) -> syn::Result<()> =
    |input| Expr::parse_without_eager_brace(input).map(drop);

/// The condition of an `if`, the scrutinee of a `match`, or the iterated
/// expression of a `for`: Rust up to the body's brace, by `syn`'s own rule
/// for where such an expression ends (L2-F5).
fn rust_until_body(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    bounded_rust(input, mode, UNTIL_BODY).map(Expr::Verbatim)
}

/// A match arm's guard, which runs to its `=>`.
fn rust_guard(input: ParseStream<'_>, mode: Mode) -> syn::Result<Expr> {
    bounded_rust(input, mode, |input| input.parse::<Expr>().map(drop)).map(Expr::Verbatim)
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
///
/// `syn` recurses up to once per token of the copy (a prefix operator, a
/// closure's bars, a cast, a binary operator, a pattern's `&` or `@`), so
/// each token costs a level: a copy longer than the levels left at `mode`
/// (and [`FREE_TOKENS`]) is an error before `syn` reads it (U32 fix round
/// 2, N3).
fn extent(
    input: ParseStream<'_>,
    rule: fn(ParseStream<'_>) -> syn::Result<()>,
    mode: Mode,
) -> syn::Result<TokenStream> {
    let mut cursor = input.cursor();
    let ahead = std::iter::from_fn(|| {
        let (tree, next) = cursor.token_tree()?;
        cursor = next;
        Some(tree)
    });
    let consumed = extent_of(ahead, input.span(), rule, mode)?;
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

/// How many of `tokens`, which start at `span`, [`extent`] takes.
fn extent_of(
    tokens: impl Iterator<Item = TokenTree>,
    span: Span,
    rule: fn(ParseStream<'_>) -> syn::Result<()>,
    mode: Mode,
) -> syn::Result<usize> {
    let left = MAX_DEPTH.saturating_sub(mode.depth) + FREE_TOKENS;
    let mut tokens = tokens.peekable();
    let mut copy: Vec<TokenTree> = Vec::new();
    loop {
        let mut before_arrow = false;
        let mut at_end = true;
        while let Some(tree) = tokens.next() {
            if let TokenTree::Punct(punct) = &tree {
                let arrow = punct.as_char() == '='
                    && punct.spacing() == proc_macro2::Spacing::Joint
                    && matches!(tokens.peek(), Some(TokenTree::Punct(after)) if after.as_char() == '>');
                if arrow && !copy.is_empty() {
                    before_arrow = true;
                    at_end = false;
                    break;
                }
            }
            let brace =
                matches!(&tree, TokenTree::Group(group) if group.delimiter() == Delimiter::Brace);
            if copy.len() >= left {
                return Err(syn::Error::new(
                    tree.span(),
                    format!(
                        "markup is nested too deeply: the Rust here runs past {left} tokens at \
                         markup level {}, past the budget of {MAX_DEPTH} (a token counts a \
                         level); bind it to a name before the markup",
                        mode.depth
                    ),
                ));
            }
            copy.push(placeholder(&tree));
            if brace {
                at_end = false;
                break;
            }
        }
        let total = copy.len();
        let read = bounded_syn(copy.iter().cloned().collect(), left, span, |stream| {
            rule(stream)?;
            let after: TokenStream = stream.parse()?;
            Ok(total - after.into_iter().count())
        });
        match read {
            Ok(consumed) if consumed < total || before_arrow || at_end => return Ok(consumed),
            // Nothing after a `=>` can mend an expression before it.
            Err(error) if at_end || before_arrow => return Err(error),
            // Read to the end of a stretch that the expression may go on
            // past, or refused where more tokens may mend it: read on.
            Ok(_) | Err(_) => {}
        }
    }
}

/// Whether `tokens`, a word and its braces, are a loop or a block that is a
/// statement by itself, and not a struct's value or an `async` block.
pub(crate) fn is_block(tokens: &[TokenTree]) -> bool {
    let Some(first) = tokens.first() else { return false };
    let copy = tokens.iter().map(placeholder).collect();
    let read = bounded_syn(copy, MAX_DEPTH, first.span(), Expr::parse);
    matches!(read, Ok(Expr::Unsafe(_) | Expr::Const(_) | Expr::Loop(_)))
}

/// How many of `tokens` are the condition, scrutinee, or iterated expression
/// they start with, up to the body's brace; `None` for one that cannot be read
/// or is longer than [`extent`] takes.
pub(crate) fn until_body(tokens: &[TokenTree]) -> Option<usize> {
    let span = tokens.first()?.span();
    extent_of(tokens.iter().cloned(), span, UNTIL_BODY, TOP).ok()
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

    // L2-F28
    #[test]
    fn an_attribute_set_twice_is_refused_at_the_second() {
        for (first, second) in [
            ("text=\"a\"", "text=\"b\""),
            ("text=\"a\"", "text={b}"),
            ("disabled", "disabled={false}"),
            ("class=\"p-4\"", "class=\"m-4\""),
        ] {
            let source = format!("<Label key=\"l\" {first} {second} />");
            let error = parse_markup(source.parse().expect("tokenizes")).expect_err(&source);
            let name = second.split('=').next().unwrap_or_default();
            assert_eq!(error.to_string(), format!("`{name}` is set twice"), "{source}");
            let at = "<Label key=\"l\" ".len() + first.len() + 1;
            assert_eq!(error.span().start().column, at, "{source}");
        }
        // Each `transition` is of a property of its own.
        let source = "<Label key=\"l\" text=\"a\" transition={a} transition={b} />";
        parse_markup(source.parse().expect("tokenizes")).expect("two transitions");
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
            "spread" => {
                format!(
                    "<Label key=\"l\" text=\"x\" ..{{{}props{}}} />",
                    "(".repeat(n),
                    ")".repeat(n)
                )
            }
            "not" => format!("<Column key=\"c\">if {}c {{ {leaf} }}</Column>", "!".repeat(n)),
            "closures" => format!(
                "<Column key=\"c\">match m {{ _ if {}c => {leaf} }}</Column>",
                "|x| ".repeat(n)
            ),
            "context" => {
                format!("in {}c{}, <Label key=\"l\" text=\"x\" />", "(".repeat(n), ")".repeat(n))
            }
            // Angle brackets, which are no group (U32 re-review 2, R1).
            "angles" => format!(
                "<Column key=\"c\">if f::<{}u8{}>() {{ {leaf} }}</Column>",
                "Vec<".repeat(n),
                ">".repeat(n)
            ),
            "angle-pattern" => format!(
                "<Column key=\"c\">match m {{ E::<{}u8{}>::A => {leaf} }}</Column>",
                "Vec<".repeat(n),
                ">".repeat(n)
            ),
            _ => unreachable!("{kind}"),
        }
    }

    /// Kinds that are markup inside a function body, as a `.rsx` file has
    /// them (all but `context`, which only `rsx!(in context, …)` takes).
    pub(crate) const KINDS: [&str; 16] = [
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
        "spread",
        "not",
        "closures",
        "angles",
        "angle-pattern",
    ];

    pub(crate) fn deepest(kind: &str) -> usize {
        match kind {
            // The element itself is a level.
            "element" => MAX_DEPTH,
            // The column, then `n` levels, then the label.
            "if" | "else-if" | "for" | "match" | "fragment" => MAX_DEPTH - 2,
            // The label, then its (or the spread's) braces and `n` brackets
            // inside them.
            "blocks" | "parens" | "brackets" | "spread" => (MAX_DEPTH - 1) / RUST_GROUP_COST - 1,
            // The column and the `if`/`match`, then `n` brackets.
            "condition" | "pattern" => (MAX_DEPTH - 2) / RUST_GROUP_COST,
            // Tokens at the `if`'s level (2): `n` of `!`, `c`, and the body,
            // a group.
            "not" => MAX_DEPTH - 2 + FREE_TOKENS - 2 - GROUP_COST,
            // The pattern's extent runs to the `=>`: `_ if`, three tokens a
            // closure, and `c`.
            "closures" => (MAX_DEPTH - 2 + FREE_TOKENS - 3) / 3,
            // At the `if`'s level (2), or the pattern's: `f` or `E`, `::`,
            // `<`, then `Vec` and `<` a level, and `u8`, while every `<` is
            // open.
            "angles" | "angle-pattern" => {
                (MAX_DEPTH - 2 + FREE_TOKENS - 5 - ANGLE_COST) / (2 + ANGLE_COST)
            }
            // Kept as written and parsed by rustc: only the whole input's
            // group nesting bounds it.
            "context" => MAX_GROUP_DEPTH,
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
        for kind in KINDS.into_iter().chain(["context"]) {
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

    // U32 fix round 2, N3: Rust that recurses in `syn` without brackets —
    // prefix operators, closures, casts, binary chains, `else if` — is
    // kept as written for rustc, whose parser grows its stack, so any
    // depth of it parses, lowers, and formats on a small stack; and where
    // the parse must find an extent with `syn` (a condition), too many
    // tokens are an error first.
    #[test]
    fn rust_that_recurses_without_brackets_is_kept_as_written_or_refused() {
        on_small_stack(|| {
            let n = 20_000;
            for value in [
                format!("{}t", "!".repeat(n)),
                format!("{}1", "- ".repeat(n)),
                format!("{}t", "& ".repeat(n)),
                format!("1{}", " as u8".repeat(n)),
                format!("1{}", " + 1".repeat(n)),
                format!("{}1", "|x| ".repeat(n)),
                format!("if a {{1}}{} else {{1}}", " else if a {1}".repeat(n)),
            ] {
                let source = format!("<Label key=\"l\" text={{{value}}} />");
                let markup = parse_markup(source.parse().expect("tokenizes"))
                    .unwrap_or_else(|error| panic!("{error}"));
                lower(&markup).unwrap_or_else(|error| panic!("{error}"));
                assert!(format_markup(&markup, &source, 0).contains("<Label"));
            }
            for head in [
                format!("if {}c {{ <Label /> }}", "!".repeat(n)),
                format!("match m {{ {}x => <Label /> }}", "& ".repeat(n)),
                format!("match m {{ _ if {}c => <Label /> }}", "|x| ".repeat(n)),
                format!("for x in {}y {{ <Label /> }}", "- ".repeat(n)),
            ] {
                let source = format!("<Column key=\"c\">{head}</Column>");
                let error = parse_markup(source.parse().expect("tokenizes"))
                    .expect_err("too many tokens for syn to read");
                assert!(error.to_string().contains("nested too deeply"), "{error}");
            }
        });
    }

    // U32 fix round 2, N2: a spread outside braces is a plain path; one with
    // generic arguments (which `syn` parsed with no budget) goes in braces.
    #[test]
    fn a_spread_outside_braces_is_a_plain_path() {
        on_small_stack(|| {
            let plain = parse_markup("<Label key=\"l\" ..defaults::label />".parse().unwrap());
            assert!(plain.is_ok(), "{plain:?}");
            let generic =
                format!("<Label key=\"l\" ..f::<{}u8{}> />", "(".repeat(630), ")".repeat(630));
            let error = parse_markup(generic.parse().unwrap()).expect_err("generics need braces");
            assert!(error.to_string().contains("in braces"), "{error}");
        });
    }

    // U32 re-review 2, R1: what `syn` may read is measured flat, angle
    // brackets included, and refused before `syn` reads it.
    #[test]
    fn rust_too_deep_for_syn_is_refused_before_syn_reads_it() {
        on_small_stack(|| {
            let n = 20_000;
            let read = |tokens: TokenStream| {
                bounded_syn(tokens, MAX_DEPTH, Span::call_site(), |input| {
                    input.parse::<syn::ExprPath>().map(drop)
                })
            };
            let turbofish = format!("<u8>::f::<{}u8{}>", "Vec<".repeat(n), ">".repeat(n));
            let error = read(turbofish.parse().unwrap()).expect_err("too deep for syn");
            assert!(error.to_string().contains("nested too deeply"), "{error}");
            let refs = format!("{}u8", "& ".repeat(n));
            let error = bounded_syn(refs.parse().unwrap(), MAX_DEPTH, Span::call_site(), |input| {
                input.parse::<syn::Type>().map(drop)
            })
            .expect_err("too deep for syn");
            assert!(error.to_string().contains("nested too deeply"), "{error}");
            read("<u8>::f::<Vec<u8>>".parse().unwrap()).unwrap();
            // A closed bracket costs nothing more; a `->` closes no angle
            // bracket; a `&` costs more only while a run of them lasts.
            assert_eq!(syn_cost(&"a<b>c".parse().unwrap()), 3 + ANGLE_COST);
            assert_eq!(syn_cost(&"((a))((b))".parse().unwrap()), 4 + 2 * GROUP_COST);
            assert_eq!(syn_cost(&"F<fn() -> u8>".parse().unwrap()), 7 + ANGLE_COST + TYPE_COST);
            assert_eq!(syn_cost(&"a && b && c && d".parse().unwrap()), 6 + 2 * TYPE_COST);
            assert_eq!(syn_cost(&"& &'a mut u8".parse().unwrap()), 6 + 2 * TYPE_COST);
        });
    }

    // U32 re-review 2, R1: whatever `bounded_syn` lets through, `syn` reads
    // on a small stack: at the edge of the budget in every bracket kind
    // (groups and `<…>`) and every prefix that `syn` reads as a type.
    #[test]
    fn the_most_bounded_syn_allows_of_every_bracket_and_type_fits_a_small_stack() {
        type Rule = fn(ParseStream<'_>) -> syn::Result<()>;
        let expr: Rule = |input| input.parse::<Expr>().map(drop);
        let ty: Rule = |input| input.parse::<syn::Type>().map(drop);
        let shapes: [(&str, &str, &str, Rule); 14] = [
            ("(", "x", ")", expr),
            ("[", "x", "]", expr),
            ("{", "x", "}", expr),
            ("f(", "x", ")", expr),
            ("|a| ", "x", "", expr),
            ("- ", "x", "", expr),
            ("& ", "x", "", expr),
            ("Vec<", "u8", ">", ty),
            ("[", "u8", "]", ty),
            ("(", "u8", ",)", ty),
            ("& ", "u8", "", ty),
            ("*const ", "u8", "", ty),
            ("fn() -> ", "u8", "", ty),
            ("impl Fn() -> ", "u8", "", ty),
        ];
        on_small_stack(move || {
            for (open, middle, close, rule) in shapes {
                let mut n = 0;
                loop {
                    let source = format!("{}{middle}{}", open.repeat(n + 1), close.repeat(n + 1));
                    let tokens = source.parse().expect("tokenizes");
                    match bounded_syn(tokens, MAX_DEPTH + FREE_TOKENS, Span::call_site(), rule) {
                        Ok(()) => n += 1,
                        Err(error) => {
                            assert!(
                                error.to_string().contains("nested too deeply"),
                                "{open}: {error}"
                            );
                            break;
                        }
                    }
                }
                assert!(n > 0, "`{open}` refused at the first level");
            }
        });
    }

    // U32 re-review 2, R1: turbofish values are kept as written, so any
    // depth of them parses, lowers, and formats on a small stack.
    #[test]
    fn turbofish_values_of_any_depth_are_kept_as_written() {
        on_small_stack(|| {
            let n = 20_000;
            let value = format!("f::<{}u8{}>()", "Vec<".repeat(n), ">".repeat(n));
            let source = format!("<Label key=\"l\" text={{{value}}} />");
            let markup = parse_markup(source.parse().unwrap()).unwrap_or_else(|e| panic!("{e}"));
            lower(&markup).unwrap_or_else(|error| panic!("{error}"));
            assert!(format_markup(&markup, &source, 0).contains("<Label"));
        });
    }

    // U32 re-review 2, R3: a brace value is one expression. A top-level
    // `;` is refused where it stands; a value with a top-level `,` is
    // emitted in braces of its own, so that `,` cannot split it into two
    // arguments or props.
    #[test]
    fn a_brace_value_is_exactly_one_expression() {
        let semi = parse_markup("<Label key=\"l\" text={a; b} />".parse().unwrap())
            .expect_err("a statement");
        assert!(semi.to_string().contains("`;` ends a statement"), "{semi}");
        assert_eq!(semi.span().start().column, 22, "at the `;`");
        let child = parse_markup("<Column key=\"c\">{a; b}</Column>".parse().unwrap());
        assert!(child.is_err());
        for (source, column) in [
            ("<Label key=\"l\" text={x, y} />", 22),
            ("<Column key=\"c\">{x, y}</Column>", 18),
            ("<Label key=\"l\" text=\"t\" on_click={|x| x, secret: 2} />", 39),
            ("<Label key=\"l\" text=\"t\" on_click={move || x, y} />", 43),
        ] {
            let comma = parse_markup(source.parse().unwrap()).expect_err(source);
            assert!(comma.to_string().contains("would start another"), "{source}: {comma}");
            assert_eq!(comma.span().start().column, column, "{source}: at the `,`");
        }
        // Commas a value holds of its own, and one the flat look cannot
        // place, which the lowering keeps from splitting the value.
        for (source, braced) in [
            ("<Column key=\"c\">{|a, b| a + b}</Column>", "{ | a , b | a + b }"),
            ("<Label key=\"l\" text={f::<A, B>()} />", "< A , B > () }"),
            ("<Label key=\"l\" text={a < b, c} />", "{ a < b , c }"),
        ] {
            let lowered = lower(&parse_markup(source.parse().unwrap()).unwrap()).unwrap();
            assert!(lowered.to_string().contains(braced), "{source}: {lowered}");
        }
        let plain =
            lower(&parse_markup("<Label key=\"l\" text={x} />".parse().unwrap()).unwrap()).unwrap();
        assert!(!plain.to_string().contains("{ x }"), "no braces where none are needed: {plain}");
    }

    // U32 re-review 2 follow-up: the `,` refusal never refuses a closure
    // rustc accepts, wherever one may start, and still refuses a second
    // value after one.
    #[test]
    fn closures_with_commas_of_their_own_are_one_value() {
        for value in [
            "|x| |a, b| a + b",
            "|| |a, b| a + b",
            "move |a, b| a + b",
            "move || |a, b| a",
            "async move |a, b| a",
            "async |a, b| a",
            "static |a, b| a",
            "|a: Vec<u8>, b: HashMap<u8, u8>| a",
            "|a: &dyn Fn(u8) -> u8, b| a(b)",
            "|(Ok(a) | Err(a)): Result<u8, u8>, b: u8| a + b",
            "|a: u8, b: u8| a < b",
            "x < y && f(|a, b| a)",
            "x || |a, b| a",
            "x | |a, b| a",
            "x? || |a, b| a",
            "return |a, b| a",
            "break |a, b| a",
            "break 'outer |a, b| a",
            "yield |a, b| a",
            "x as u8 == 1 || |a, b| a",
            "1 + |a, b| a",
            "!|a, b| a",
            "-|a, b| a",
            "*|a, b| a",
            "&|a, b| a",
            "&mut |a, b| a",
            "f::<A, B>()",
        ] {
            let tokens: TokenStream = value.parse().expect("tokenizes");
            assert!(second_value(&tokens).is_none(), "`{value}` refused");
        }
        for value in ["|x| x, y", "|| x, y", "move |a, b| a, c", "x || y, z", "f(a), b"] {
            let tokens: TokenStream = value.parse().expect("tokenizes");
            assert!(second_value(&tokens).is_some(), "`{value}` not refused");
        }
    }

    // U32 re-review 2, R4: the context ends at its first `,` outside
    // brackets; a context with generic arguments says to use parentheses.
    #[test]
    fn a_context_with_generic_arguments_is_written_in_parentheses() {
        let split =
            parse_markup("in Ctx::<A, B>::get(), <Label key=\"l\" text=\"x\" />".parse().unwrap())
                .expect_err("split at the generic arguments' `,`");
        assert!(split.to_string().contains("goes in parentheses"), "{split}");
        let markup = parse_markup(
            "in (Ctx::<A, B>::get()), <Label key=\"l\" text=\"x\" />".parse().unwrap(),
        )
        .unwrap();
        assert!(markup.context.is_some());
    }

    // U32 re-review 2, R1: `syn` reads Rust in this crate only through
    // `bounded_syn`. Every other line that has `syn` parse something is
    // listed here with why it cannot recurse past the budget; a new one
    // fails until it goes through `bounded_syn` or is justified here.
    #[test]
    fn every_syn_parse_goes_through_bounded_syn() {
        const ALLOWED: &[(&str, &str, &str)] = &[
            ("parse.rs", "Parser::parse2(parser, tokens)", "the gate itself"),
            (
                "parse.rs",
                "markup.parse2(tokens)",
                "the markup grammar: `shallow` first, then `Mode`",
            ),
            ("parse.rs", "parser.parse2(tokens)", "`parse_leading_element`: as `markup.parse2`"),
            (
                "parse.rs",
                "bounded_rust(input, mode, |input| Pat::parse_multi_with_leading_vert(input).map(drop))",
                "a rule `extent` runs through `bounded_syn`",
            ),
            (
                "parse.rs",
                "|input| Expr::parse_without_eager_brace(input).map(drop);",
                "a rule `extent` runs through `bounded_syn`",
            ),
            (
                "parse.rs",
                "bounded_rust(input, mode, |input| input.parse::<Expr>().map(drop)).map(Expr::Verbatim)",
                "a rule `extent` runs through `bounded_syn`",
            ),
            (
                "parse.rs",
                ".call(Path::parse_mod_style)",
                "a mod-style path has no generics: a loop",
            ),
            (
                "parse.rs",
                "let path = input.call(Path::parse_mod_style).map_err(|_| input.error(braces))?;",
                "a mod-style path has no generics: a loop",
            ),
            (
                "parse.rs",
                "let closing: Path = input.call(Path::parse_mod_style)?;",
                "a mod-style path has no generics: a loop",
            ),
            ("parse.rs", "let attr_name = Ident::parse_any(input).map_err(|error| {", "one token"),
            ("parse.rs", "AttrValue::Lit(input.parse()?)", "one token"),
            ("parse.rs", "let lit: Lit = input.parse()?;", "one token"),
            (
                "parse.rs",
                "let read = bounded_syn(copy, MAX_DEPTH, first.span(), Expr::parse);",
                "runs inside `bounded_syn`",
            ),
            (
                "rsx_file.rs",
                "(|input: ParseStream<'_>| self.scan_in(input, context, depth, block)).parse2(stream);",
                "the scan: `shallow` first, then its own depth check",
            ),
            (
                "rsx_file.rs",
                "let qualified = input.parse::<syn::ExprPath>().is_ok_and(|path| path.qself.is_some());",
                "runs inside `bounded_syn`",
            ),
            (
                "rsx_file.rs",
                "<syn::Signature as syn::parse::Parse>::parse,",
                "runs inside `bounded_syn`",
            ),
        ];
        const NEEDLES: &[&str] = &[
            "parse2",
            "parse_str",
            "parse_file",
            "parse_quote",
            "parse_macro_input",
            ".call(",
            "::parse(",
            "::parse,",
            "::parse)",
            "parse_without_eager_brace",
            "parse_multi",
            "parse_any",
            "parse_mod_style",
            ".parse::<",
            ".parse()",
        ];
        // Readers of one token or one group's tokens, which recurse not at
        // all (a group's buffering is bounded by `shallow`).
        let flat = |line: &str| {
            line.contains("parse::<Token![")
                || line.contains("parse::<TokenStream>")
                || (line.contains(": TokenStream = ") && line.contains(".parse()"))
        };
        // The folder itself, so that a new file is not forgotten here.
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let sources = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .map(|path| {
                let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                (name, std::fs::read_to_string(path).unwrap())
            })
            .collect::<Vec<_>>();
        assert!(sources.iter().any(|(file, _)| file == "incremental.rs"), "{folder}");
        let mut seen = Vec::new();
        for (file, source) in &sources {
            let code = source.split("#[cfg(test)]").next().unwrap_or_default();
            for line in code.lines().map(str::trim).filter(|line| !line.starts_with("//")) {
                if NEEDLES.iter().any(|needle| line.contains(needle)) && !flat(line) {
                    assert!(
                        ALLOWED.iter().any(|(at, allowed, _)| *at == file && *allowed == line),
                        "{file}: `{line}` has `syn` parse Rust directly; go through `bounded_syn`"
                    );
                    seen.push((file.as_str(), line));
                }
            }
        }
        for (file, line, _) in ALLOWED {
            assert!(seen.contains(&(*file, *line)), "{file}: `{line}` is gone; drop it here");
        }
    }
}
