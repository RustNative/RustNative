//! The markup formatter: one style for both carriers.
//!
//! Formatting works from the parsed tree plus the original source text:
//! element structure is re-laid-out, while every Rust expression, pattern,
//! and literal is copied byte for byte from what the developer wrote (by
//! the spans the parser recorded), so formatting never rewrites Rust it
//! does not own — `rustfmt` owns that.
//!
//! The parse tree holds no comments (the lexer drops them), so the
//! formatter carries them from the source: each comment between markup
//! tokens is written at the next place the formatter starts a line —
//! before the next child, attribute, or closing tag — and a comment that
//! trailed code stays on that code's line. A blank line between children
//! is kept (one, however many the source had). Comments inside copied
//! Rust travel with it, and one between a keyword and its block's `{` stays
//! between them. No comment is dropped.

use std::ops::Range;
use std::str::FromStr as _;

use proc_macro2::Span;
use syn::spanned::Spanned;

use crate::ast::{AttrValue, Child, Element, ElseBranch, IfChild, Markup, MatchArm};

/// The widest line the formatter produces before breaking an element's
/// attributes onto their own lines.
pub const MAX_WIDTH: usize = 100;

/// Formats `markup`, whose spans index into `source`, at `indent` spaces.
/// The first line is not indented (it continues wherever the markup
/// started); following lines are.
#[must_use]
pub fn format_markup(markup: &Markup, source: &str, indent: usize) -> String {
    let range = markup_start(markup)..markup.root.close_span.byte_range().end;
    format_markup_within(markup, source, range, indent)
}

/// [`format_markup`] for markup that sits in `source[within]` (a macro
/// call's body) with only comments and whitespace around it: those
/// comments are kept too, before and after the markup.
#[must_use]
pub fn format_markup_within(
    markup: &Markup,
    source: &str,
    within: Range<usize>,
    indent: usize,
) -> String {
    let mut f = Formatter::new(source, within);
    let pad = " ".repeat(indent);
    for comment in f.take(markup_start(markup)) {
        f.out.push_str(comment.text);
        f.out.push('\n');
        f.out.push_str(&pad);
    }
    if let Some(context) = &markup.context {
        f.out.push_str("in ");
        let text = f.copy(context.span());
        f.out.push_str(&text);
        f.out.push(',');
        f.flush(start_of(markup.root.open_span), indent);
        f.out.push('\n');
        f.out.push_str(&pad);
    }
    f.element(&markup.root, indent);
    f.flush(usize::MAX, indent);
    f.out
}

/// Formats one element (what a `.rsx` file contains at each markup site).
#[must_use]
pub fn format_element_at(element: &Element, source: &str, indent: usize) -> String {
    let range = start_of(element.open_span)..element.close_span.byte_range().end;
    let mut f = Formatter::new(source, range);
    f.element(element, indent);
    f.flush(usize::MAX, indent);
    f.out
}

fn markup_start(markup: &Markup) -> usize {
    markup
        .context
        .as_ref()
        .map_or(start_of(markup.root.open_span), |context| start_of(context.span()))
}

fn joined_span(first: Span, last: Span) -> Span {
    first.join(last).unwrap_or(first)
}

fn start_of(span: Span) -> usize {
    span.byte_range().start
}

/// The formatter's state: the output so far, and which of the source's
/// comments it has written (or copied inside Rust).
struct Formatter<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    comments: Vec<Comment<'a>>,
    taken: Vec<bool>,
    out: String,
    /// The last line written opens a list, where no blank line is kept.
    at_open: bool,
}

impl<'a> Formatter<'a> {
    fn new(source: &'a str, range: Range<usize>) -> Self {
        let mut tokens = Vec::new();
        let mut comments = Vec::new();
        let text = source.get(range.clone()).unwrap_or_default();
        if let Ok(stream) = proc_macro2::TokenStream::from_str(text) {
            flatten(stream, range.start, &mut tokens);
            tokens.sort_by_key(|token| token.start);
            let mut cursor = range.start;
            for (start, end) in
                tokens.iter().map(|token| (token.start, token.end)).chain([(range.end, 0)])
            {
                gap_comments(source, cursor, start, &mut comments);
                cursor = cursor.max(end);
            }
        }
        let taken = vec![false; comments.len()];
        Self { source, tokens, comments, taken, out: String::new(), at_open: true }
    }

    /// The source text of `span`; the comments inside it travel with it.
    fn copy(&mut self, span: Span) -> String {
        let range = span.byte_range();
        for (comment, taken) in self.comments.iter().zip(&mut self.taken) {
            if comment.start >= range.start && comment.end <= range.end {
                *taken = true;
            }
        }
        self.source.get(range).map_or_else(|| span.source_text().unwrap_or_default(), str::to_owned)
    }

    /// Takes every comment not yet written that starts before `limit`.
    fn take(&mut self, limit: usize) -> Vec<Comment<'a>> {
        let mut out = Vec::new();
        for (comment, taken) in self.comments.iter().zip(&mut self.taken) {
            if !*taken && comment.start < limit {
                *taken = true;
                out.push(comment.clone());
            }
        }
        out
    }

    /// Whether a comment not yet written starts before `limit`.
    fn pending_before(&self, limit: usize) -> bool {
        self.comments
            .iter()
            .zip(&self.taken)
            .any(|(comment, taken)| !taken && comment.start < limit)
    }

    /// Whether the source has a blank line just before `at`.
    fn blank_before(&self, at: usize) -> bool {
        let before = self.source.get(..at).unwrap_or_default();
        let code = before.trim_end_matches([' ', '\t', '\r', '\n']).len();
        before.get(code..).is_some_and(|gap| gap.matches('\n').count() >= 2)
    }

    /// Starts a line at `indent` for what begins at `at` in the source.
    fn line(&mut self, at: usize, indent: usize) {
        if !self.at_open && self.blank_before(at) {
            self.out.push('\n');
        }
        self.out.push('\n');
        self.out.push_str(&" ".repeat(indent));
        self.at_open = false;
    }

    /// Writes every comment before `limit` at `indent`, each on its own
    /// line unless it trailed code in the source.
    fn flush(&mut self, limit: usize, indent: usize) {
        for comment in self.take(limit) {
            if comment.trailing && !self.out.is_empty() && !self.out.ends_with('\n') {
                self.out.push(' ');
            } else {
                self.line(comment.start, indent);
            }
            self.out.push_str(comment.text);
        }
    }

    /// Ends a list opened at `indent`: the comments before `end` one level
    /// in, then `closer` on its own line at `indent`.
    fn close(&mut self, end: usize, indent: usize, closer: &str) {
        self.flush(end, indent + 4);
        self.out.push('\n');
        self.out.push_str(&" ".repeat(indent));
        self.out.push_str(closer);
        self.at_open = false;
    }

    /// The start of the last `ch` token before `before`.
    fn last_token(&self, before: usize, ch: char) -> Option<usize> {
        self.tokens
            .iter()
            .rev()
            .find(|token| token.start < before && token.ch == Some(ch))
            .map(|token| token.start)
    }

    /// The start of the first `ch` token at or after `from`.
    fn first_token(&self, from: usize, ch: char) -> Option<usize> {
        self.tokens
            .iter()
            .find(|token| token.start >= from && token.ch == Some(ch))
            .map(|token| token.start)
    }

    /// The first token at or after `from`.
    fn token_after(&self, from: usize) -> Option<Token> {
        self.tokens.iter().find(|token| token.start >= from).copied()
    }

    /// Where the closing brace starts of the first `{` at or after `from`.
    fn brace_after(&self, from: usize) -> Option<usize> {
        self.first_token(from, '{').and_then(|start| self.token_after(start)).map(|t| t.close)
    }

    /// What is inside the braces around the expression at `span`, trimmed:
    /// a comment beside the expression stays inside its braces.
    fn braced(&mut self, span: Span) -> String {
        let range = span.byte_range();
        let brace = self.tokens.iter().rev().find(|token| {
            token.ch == Some('{') && token.start < range.start && token.close >= range.end
        });
        let Some(&brace) = brace else { return self.copy(span) };
        // From the `{` to the expression's end: comments before the
        // expression stay inside the braces; those after it are left to
        // `flush`, which writes them after the `}` (a line comment there
        // would otherwise swallow the brace).
        let inner = brace.end..range.end;
        for (comment, taken) in self.comments.iter().zip(&mut self.taken) {
            if comment.start >= inner.start && comment.end <= inner.end {
                *taken = true;
            }
        }
        self.source.get(inner).map_or_else(|| self.copy(span), |text| text.trim_start().to_owned())
    }

    /// Where a child's own text begins.
    fn start(&self, child: &Child) -> Option<usize> {
        match child {
            Child::Element(element) => Some(start_of(element.open_span)),
            // A braced child, `if`, `match`, and `for` begin at the token
            // before what the tree records: the `{` or the keyword.
            Child::Expr(expr) | Child::Match { expr, .. } => {
                Some(self.token_before(start_of(expr.span())))
            }
            Child::Fragment(children) => {
                let inner = children.iter().find_map(|child| self.start(child))?;
                // The fragment's own `<>`: the last `<` before its first
                // child that a `>` follows directly.
                self.tokens
                    .windows(2)
                    .rev()
                    .find(|pair| {
                        pair[0].start < inner
                            && pair[0].ch == Some('<')
                            && pair[1].ch == Some('>')
                            && pair[1].start == pair[0].end
                    })
                    .map_or(Some(inner), |pair| Some(pair[0].start))
            }
            Child::If(branch) => Some(self.token_before(start_of(branch.cond.span()))),
            Child::For { pat, .. } => Some(self.token_before(start_of(pat.span()))),
        }
    }

    /// The start of the last token before `at` (or `at` when none is).
    fn token_before(&self, at: usize) -> usize {
        self.tokens.iter().rev().find(|token| token.start < at).map_or(at, |token| token.start)
    }

    fn attr_text(&mut self, name: &str, value: &AttrValue) -> String {
        match value {
            AttrValue::Flag => name.to_owned(),
            AttrValue::Lit(lit) => format!("{name}={}", self.copy(lit.span())),
            AttrValue::Expr(expr) => format!("{name}={{{}}}", self.braced(expr.span())),
        }
    }

    // `element`, `children`, `child`, `block`, and `if_child` are what a
    // nesting level passes through; they keep only small locals and leave
    // the text work to helpers that return before the next level starts,
    // so `MAX_DEPTH` levels fit a 2 MiB stack unoptimized (L2-F6).
    fn element(&mut self, element: &Element, indent: usize) {
        self.open_tag(element, indent);
        if element.children.is_empty() {
            return;
        }
        self.at_open = true;
        let close = start_of(element.close_span);
        let end = self.last_token(close, '<').unwrap_or(close);
        self.children(&element.children, indent + 4, end);
        self.close_tag(element, end, indent);
    }

    #[inline(never)]
    fn close_tag(&mut self, element: &Element, end: usize, indent: usize) {
        self.close(end, indent, &format!("</{}>", element.name_string()));
    }

    /// The opening tag, attributes and all.
    #[inline(never)]
    fn open_tag(&mut self, element: &Element, indent: usize) {
        let name = element.name_string();
        let mut last_end =
            element.name.segments.last().map_or(start_of(element.open_span), |segment| {
                segment.ident.span().byte_range().end
            });
        let mut attrs: Vec<(usize, String)> = Vec::new();
        for attr in &element.attrs {
            let text = self.attr_text(&attr.name.to_string(), &attr.value);
            let end = match &attr.value {
                AttrValue::Flag => attr.name.span().byte_range().end,
                value => value.span().byte_range().end,
            };
            last_end = last_end.max(end);
            attrs.push((start_of(attr.name.span()), text));
        }
        for spread in &element.spreads {
            let text = format!("..{{{}}}", self.copy(spread.span()));
            last_end = last_end.max(spread.span().byte_range().end);
            attrs.push((start_of(spread.span()), text));
        }
        // Where the opening tag ends: at its `/>`, or at its `>`.
        let tag_end = if element.self_closing {
            start_of(element.close_span)
        } else {
            self.first_token(last_end, '>').unwrap_or(last_end)
        };
        let closing = if element.children.is_empty() { " />" } else { ">" };
        let texts: Vec<&str> = attrs.iter().map(|(_, text)| text.as_str()).collect();
        let one_line = if texts.is_empty() {
            format!("<{name}{closing}")
        } else {
            format!("<{name} {}{closing}", texts.join(" "))
        };
        // A comment inside the tag puts each attribute on its own line.
        if !self.pending_before(tag_end) && indent + one_line.len() <= MAX_WIDTH {
            self.out.push_str(&one_line);
        } else {
            self.out.push('<');
            self.out.push_str(&name);
            self.at_open = true;
            for (start, text) in &attrs {
                self.flush(*start, indent + 4);
                self.line(*start, indent + 4);
                self.out.push_str(text);
            }
            self.close(tag_end, indent, if element.children.is_empty() { "/>" } else { ">" });
        }
    }

    /// Writes `children` at `indent`; `end` is where the list ends in the
    /// source (at its closing tag or brace).
    fn children(&mut self, children: &[Child], indent: usize, end: usize) {
        for (index, child) in children.iter().enumerate() {
            let next =
                children[index + 1..].iter().find_map(|child| self.start(child)).unwrap_or(end);
            let start = self.start(child).unwrap_or(next);
            self.flush(start, indent);
            self.line(start, indent);
            self.child(child, indent, next);
        }
    }

    /// A braced block of children whose `}` starts at `end`.
    fn block(&mut self, children: &[Child], indent: usize, end: usize) {
        self.out.push('{');
        self.at_open = true;
        self.children(children, indent + 4, end);
        self.close(end, indent, "}");
    }

    /// One child; `next` is where what follows it begins in the source.
    fn child(&mut self, child: &Child, indent: usize, next: usize) {
        match child {
            Child::Element(element) => self.element(element, indent),
            Child::Expr(expr) => self.expr_child(expr),
            Child::Fragment(children) => {
                self.out.push_str("<>");
                self.at_open = true;
                let end = self.last_token(next, '<').unwrap_or(next);
                self.children(children, indent + 4, end);
                self.close(end, indent, "</>");
            }
            Child::If(branch) => self.if_child(branch, indent, next),
            Child::Match { expr, arms } => {
                let close = self.match_head(expr, next, indent);
                for (index, arm) in arms.iter().enumerate() {
                    let body_end = self.arm_head(arms, index, close, indent);
                    self.block(&arm.body, indent + 4, body_end);
                }
                self.close(close, indent, "}");
            }
            Child::For { pat, expr, body } => {
                let close = self.for_head(pat, expr, next, indent);
                self.block(body, indent, close);
            }
        }
    }

    #[inline(never)]
    fn expr_child(&mut self, expr: &syn::Expr) {
        let text = self.braced(expr.span());
        self.out.push('{');
        self.out.push_str(&text);
        self.out.push('}');
    }

    /// Writes what the source has in `from..to`, between a keyword and the
    /// `{`, `=>`, or keyword that follows, and the space after it. That is
    /// `plain`, or the source's own text when a comment is among it: such a
    /// comment belongs to the condition, and must not become the first thing
    /// in the block (L10-F18).
    fn head(&mut self, from: usize, to: usize, plain: &str, indent: usize) {
        let mut last = None;
        for (comment, taken) in self.comments.iter().zip(&mut self.taken) {
            if comment.start >= from && comment.end <= to {
                *taken = true;
                last = Some(comment);
            }
        }
        let written = self.source.get(from..to).map(str::trim);
        let (Some(last), Some(written)) = (last, written) else {
            self.out.push_str(plain);
            self.out.push(' ');
            return;
        };
        self.out.push_str(written);
        if last.text.starts_with("//") && written.ends_with(last.text) {
            // What follows would be part of the line comment.
            self.out.push('\n');
            self.out.push_str(&" ".repeat(indent));
        } else {
            self.out.push(' ');
        }
    }

    /// Writes `else`, and the comments around it, from the end of the `}`
    /// before it to the `{` or `if` at `to`, with a space on either side. A
    /// comment the source starts a line with starts one here too.
    #[inline(never)]
    fn else_head(&mut self, from: usize, to: usize, indent: usize) {
        let at = self.token_after(from).map_or(from, |token| token.start);
        let mut parts = vec![(at, "else")];
        for (comment, taken) in self.comments.iter().zip(&mut self.taken) {
            if comment.start >= from && comment.end <= to {
                *taken = true;
                parts.push((comment.start, comment.text));
            }
        }
        parts.sort_unstable_by_key(|(start, _)| *start);
        let line = format!("\n{}", " ".repeat(indent));
        let (mut end, mut before) = (from, "}");
        for (start, text) in parts {
            let broken = self.source.get(end..start).is_some_and(|gap| gap.contains('\n'));
            let beside_comment = before.starts_with('/') || text.starts_with('/');
            let own_line = before.starts_with("//") || (beside_comment && broken);
            self.out.push_str(if own_line { &line } else { " " });
            self.out.push_str(text);
            (end, before) = (start + text.len(), text);
        }
        // What follows would be part of a line comment.
        self.out.push_str(if before.starts_with("//") { &line } else { " " });
    }

    /// Where the token that starts at `start` ends.
    fn token_end(&self, start: usize) -> usize {
        self.tokens.iter().find(|token| token.start == start).map_or(start, |token| token.end)
    }

    /// Where the head that ends in `expr` begins and its block's `{` is:
    /// the bounds of [`Self::head`] for the keyword before `first`.
    fn head_bounds(&self, first: Span, expr: Span) -> (usize, usize) {
        let end = expr.byte_range().end;
        let from = self.token_end(self.token_before(start_of(first)));
        (from, self.first_token(end, '{').unwrap_or(end))
    }

    /// `match scrutinee {`; returns where its `}` is.
    #[inline(never)]
    fn match_head(&mut self, expr: &syn::Expr, next: usize, indent: usize) -> usize {
        self.out.push_str("match ");
        let text = self.copy(expr.span());
        let (from, to) = self.head_bounds(expr.span(), expr.span());
        self.head(from, to, &text, indent);
        self.out.push('{');
        self.at_open = true;
        self.brace_after(expr.span().byte_range().end).unwrap_or(next)
    }

    /// `pattern if guard => ` of `arms[index]`; returns where its body ends.
    #[inline(never)]
    fn arm_head(&mut self, arms: &[MatchArm], index: usize, close: usize, indent: usize) -> usize {
        let arm = &arms[index];
        let start = start_of(arm.pat.span());
        let arm_next = arms.get(index + 1).map_or(close, |arm| start_of(arm.pat.span()));
        self.flush(start, indent + 4);
        self.line(start, indent + 4);
        let mut plain = self.copy(arm.pat.span());
        let mut head_end = arm.pat.span().byte_range().end;
        if let Some(guard) = &arm.guard {
            plain.push_str(" if ");
            plain.push_str(&self.copy(guard.span()));
            head_end = guard.span().byte_range().end;
        }
        let arrow = self.first_token(head_end, '>');
        let to = arrow.map_or(head_end, |arrow| self.token_before(arrow));
        self.head(start, to, &plain, indent + 4);
        self.out.push_str("=> ");
        // A braced body ends at its `}`; a bare one at the `,` before the
        // next arm, or at that arm: a comment after the `,` is not its own.
        arrow
            .and_then(|arrow| self.token_after(arrow + 1))
            .filter(|token| token.ch == Some('{') && token.start < arm_next)
            .map_or_else(
                || {
                    let last = self.token_before(arm_next);
                    if self.first_token(last, ',') == Some(last) { last } else { arm_next }
                },
                |token| token.close,
            )
    }

    /// `for pattern in expression `; returns where the body's `}` is.
    #[inline(never)]
    fn for_head(&mut self, pat: &syn::Pat, expr: &syn::Expr, next: usize, indent: usize) -> usize {
        self.out.push_str("for ");
        let plain = format!("{} in {}", self.copy(pat.span()), self.copy(expr.span()));
        let (from, to) = self.head_bounds(pat.span(), expr.span());
        self.head(from, to, &plain, indent);
        self.brace_after(expr.span().byte_range().end).unwrap_or(next)
    }

    /// `if condition `, up to the `{`.
    #[inline(never)]
    fn if_head(&mut self, cond: &syn::Expr, indent: usize) {
        self.out.push_str("if ");
        let plain = self.copy(cond.span());
        let (from, to) = self.head_bounds(cond.span(), cond.span());
        self.head(from, to, &plain, indent);
    }

    fn if_child(&mut self, branch: &IfChild, indent: usize, next: usize) {
        self.if_head(&branch.cond, indent);
        let then_close = self.brace_after(branch.cond.span().byte_range().end).unwrap_or(next);
        self.block(&branch.then, indent, then_close);
        match branch.otherwise.as_deref() {
            None => {}
            Some(ElseBranch::If(next_if)) => {
                let to = self.token_before(start_of(next_if.cond.span()));
                self.else_head(then_close + 1, to, indent);
                self.if_child(next_if, indent, next);
            }
            Some(ElseBranch::Block(children)) => {
                let to = self.first_token(then_close + 1, '{').unwrap_or(then_close + 1);
                self.else_head(then_close + 1, to, indent);
                let close = self.brace_after(then_close + 1).unwrap_or(next);
                self.block(children, indent, close);
            }
        }
    }
}

/// The span from an element's opening `<` to its final `>`.
#[must_use]
pub fn element_span(element: &Element) -> Span {
    joined_span(element.open_span, element.close_span)
}

/// One `//` or `/* */` comment in source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment<'a> {
    /// Byte offset of its first `/`.
    pub start: usize,
    /// Byte offset just past it (a line comment ends before its newline).
    pub end: usize,
    /// Its text, delimiters included.
    pub text: &'a str,
    /// Whether code precedes it on its line (a trailing comment).
    pub trailing: bool,
}

/// Every comment in `source` that the Rust lexer drops: the `//` and
/// `/* */` comments between tokens (doc comments are tokens, and comments
/// inside string literals are not comments). `None` when `source` does
/// not lex.
#[must_use]
pub fn comments(source: &str) -> Option<Vec<Comment<'_>>> {
    let stream = proc_macro2::TokenStream::from_str(source).ok()?;
    let mut tokens = Vec::new();
    flatten(stream, 0, &mut tokens);
    tokens.sort_by_key(|token| token.start);
    let mut out = Vec::new();
    let mut cursor = 0;
    for token in tokens.iter().map(|token| (token.start, token.end)).chain([(source.len(), 0)]) {
        gap_comments(source, cursor, token.0, &mut out);
        cursor = cursor.max(token.1);
    }
    Some(out)
}

/// A token's position, its character when it is punctuation or a
/// delimiter, and for an opening delimiter where its closing one starts.
#[derive(Debug, Clone, Copy)]
struct Token {
    start: usize,
    end: usize,
    ch: Option<char>,
    close: usize,
}

fn flatten(stream: proc_macro2::TokenStream, base: usize, out: &mut Vec<Token>) {
    use proc_macro2::{Delimiter, TokenTree};
    for tree in stream {
        let range = tree.span().byte_range();
        let (start, end) = (base + range.start, base + range.end);
        match tree {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Brace => ('{', '}'),
                    Delimiter::Parenthesis => ('(', ')'),
                    Delimiter::Bracket => ('[', ']'),
                    Delimiter::None => {
                        flatten(group.stream(), base, out);
                        continue;
                    }
                };
                let open_range = group.span_open().byte_range();
                let close_range = group.span_close().byte_range();
                out.push(Token {
                    start: base + open_range.start,
                    end: base + open_range.end,
                    ch: Some(open),
                    close: base + close_range.start,
                });
                flatten(group.stream(), base, out);
                out.push(Token {
                    start: base + close_range.start,
                    end: base + close_range.end,
                    ch: Some(close),
                    close: 0,
                });
            }
            TokenTree::Punct(punct) => {
                out.push(Token { start, end, ch: Some(punct.as_char()), close: 0 });
            }
            _ => out.push(Token { start, end, ch: None, close: 0 }),
        }
    }
}

/// The comments in `source[from..to]`, which holds only whitespace and
/// comments (the space between two tokens).
fn gap_comments<'a>(source: &'a str, from: usize, to: usize, out: &mut Vec<Comment<'a>>) {
    let bytes = source.as_bytes();
    let mut index = from;
    // Code precedes the gap unless it starts the text or follows a newline.
    let mut trailing = from > 0;
    while index + 1 < to {
        match (bytes[index], bytes[index + 1]) {
            (b'/', b'/') => {
                let line_end = source
                    .get(index..to)
                    .and_then(|rest| rest.find('\n'))
                    .map_or(to, |n| index + n);
                // A CRLF line's `\r` is the line ending, not the comment.
                let text = source.get(index..line_end).unwrap_or_default().trim_end_matches('\r');
                out.push(Comment { start: index, end: index + text.len(), text, trailing });
                index = line_end;
            }
            (b'/', b'*') => {
                let mut depth = 0usize;
                let mut end = index;
                while end + 1 < to {
                    match (bytes[end], bytes[end + 1]) {
                        (b'/', b'*') => {
                            depth += 1;
                            end += 2;
                        }
                        (b'*', b'/') => {
                            depth -= 1;
                            end += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => end += 1,
                    }
                }
                out.push(Comment {
                    start: index,
                    end,
                    text: source.get(index..end).unwrap_or_default(),
                    trailing,
                });
                index = end;
                trailing = true;
            }
            (b'\n', _) => {
                trailing = false;
                index += 1;
            }
            _ => index += 1,
        }
    }
}
