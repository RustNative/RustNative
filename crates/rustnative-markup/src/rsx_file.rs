//! The `.rsx` compiler: markup as a plain expression in a Rust file.
//!
//! A `.rsx` file is Rust with one more kind of expression — an element —
//! written wherever an expression is valid, with no wrapper. The host
//! compiler does not accept it, so this compiler lowers the file first, and
//! it does exactly one thing: it finds each markup expression and wraps it
//! in `::rustnative_core::rsx!(…)`, inserting the enclosing function's
//! component context where a component element needs one. Every other byte
//! is emitted where it was, lines never move, and parsing, lowering, and
//! diagnostics stay in the macro — so a `.rsx` file cannot accept anything
//! `rsx!` rejects (`PLAN.md` 2.9).
//!
//! # The disambiguation rule
//!
//! In expression-start position — at the start of a group, after one of
//! `= ( [ { , ; => ! & * | || && + - / % ^ == != <= >= < > :` or the
//! keywords `return`, `break`, `in`, or in a block after the `}` that ends a
//! statement (`if done { … } <Column …>`; `statement.rs` says which do)
//! — a `<` followed by an identifier, by `::`, or by `>` begins an element. A
//! qualified path (`<T>::item`, `<T as Trait>::f`) is recognized by the `::`
//! after its closing `>` or the `as` inside it, and stays Rust. `<` after
//! anything else is a comparison or generics. An `rsx!(…)` written in the file
//! is a call of the macro like any other: its element is not wrapped again,
//! only the markup in the Rust inside it is. The file is tokenized by the host
//! language's own lexer, so the rule is applied to exactly the tokens `rustc`
//! will see.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{Delimiter, Literal, Spacing, Span, TokenStream, TokenTree};
use quote::ToTokens;
use serde::{Deserialize, Serialize};
use syn::parse::{ParseStream, Parser};

use crate::ast::{Element, first_component, rust_expressions};
use crate::modules::{Folder, absolute, path_attributes, within};
use crate::parse::MAX_GROUP_DEPTH;
use crate::statement::block_end;

/// Where a `.rsx` file lives, so its `mod` declarations can be resolved.
#[derive(Debug, Clone)]
pub struct CompileOptions {
    /// The `.rsx` file.
    pub source_path: PathBuf,
    /// The crate's `src` directory; lowered files mirror paths under it.
    pub src_root: PathBuf,
    /// The macro path each markup expression is wrapped in; `None` for
    /// `::rustnative_core::rsx!`. The formatter uses a private marker, so it
    /// can tell the wrappers it must remove from `rsx!` calls a developer
    /// wrote. With one, the wrappers are all that changes: a `mod name;` and
    /// an inner doc comment stay as written, for the formatter gives the file
    /// back.
    pub wrapper: Option<String>,
}

/// A compiled `.rsx` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RsxOutput {
    /// The lowered Rust source.
    pub code: String,
    /// How to map positions in `code` back to the `.rsx` file.
    pub map: SourceMap,
}

/// A problem found while compiling a `.rsx` file, at a 1-based position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RsxError {
    /// The line.
    pub line: usize,
    /// The column, in characters.
    pub column: usize,
    /// What is wrong.
    pub message: String,
}

impl std::fmt::Display for RsxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

/// Columns inserted on each line of a lowered file: `(lowered column, how
/// many characters were inserted there)`, 1-based. Lines themselves never
/// move, so this is the whole mapping.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMap {
    /// The `.rsx` file this was lowered from.
    pub source: String,
    /// Per line, the insertions on it.
    pub lines: BTreeMap<usize, Vec<(usize, isize)>>,
}

impl SourceMap {
    /// The `.rsx` position of `(line, column)` in the lowered file. A
    /// column inside inserted text maps to where the insertion was made.
    #[must_use]
    pub fn to_source(&self, line: usize, column: usize) -> (usize, usize) {
        let Some(edits) = self.lines.get(&line) else { return (line, column) };
        let mut shift: isize = 0;
        for (at, inserted) in edits {
            if column < *at {
                break;
            }
            let end = at.saturating_add_signed(*inserted);
            if *inserted > 0 && column < end {
                return (line, at.saturating_add_signed(-shift));
            }
            shift += inserted;
        }
        (line, column.saturating_add_signed(-shift))
    }

    /// The lowered position of `(line, column)` in the `.rsx` file.
    #[must_use]
    pub fn to_lowered(&self, line: usize, column: usize) -> (usize, usize) {
        let Some(edits) = self.lines.get(&line) else { return (line, column) };
        let mut shift: isize = 0;
        for (at, inserted) in edits {
            let source_at = at.saturating_add_signed(-shift);
            if column < source_at {
                break;
            }
            shift += inserted;
        }
        (line, column.saturating_add_signed(shift))
    }

    /// Serializes the map (written beside the lowered file).
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads a map written by [`Self::to_json`].
    #[must_use]
    pub fn from_json(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }
}

/// What precedes a token, for the disambiguation rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prev {
    Start,
    ExprStart,
    Other,
}

#[derive(Debug)]
struct Site {
    start: usize,
    end: usize,
    context: Option<String>,
}

/// A change of the text that lowers it.
#[derive(Debug, Clone)]
pub(crate) struct Edit {
    pub(crate) start: usize,
    end: usize,
    replacement: String,
}

impl Edit {
    /// The same change in the text from `start` on.
    pub(crate) fn back(&self, start: usize) -> Self {
        let replacement = self.replacement.clone();
        Self { start: self.start - start, end: self.end - start, replacement }
    }
}

/// What a text was read as.
pub(crate) struct Reading {
    /// The changes that lower it, in order.
    pub(crate) edits: Vec<Edit>,
    /// Every problem found in it: with one, it does not lower.
    pub(crate) errors: Vec<RsxError>,
    /// Where a line starts after a top-level item: nothing before such a
    /// place has a say in how what follows is read, nor the other way.
    pub(crate) cuts: Vec<usize>,
    /// Whether its end is such a place too.
    pub(crate) closed: bool,
    /// Where it declares a module of another file.
    pub(crate) modules: Vec<usize>,
}

struct Scanner<'a> {
    options: &'a CompileOptions,
    source: &'a str,
    sites: Vec<Site>,
    edits: Vec<Edit>,
    errors: Vec<RsxError>,
    /// As in [`Reading`].
    cuts: Vec<usize>,
    closed: bool,
    modules: Vec<usize>,
    /// Where the modules declared here have their files.
    folder: Folder,
}

/// The function context a component element in this group may use.
#[derive(Debug, Clone)]
pub(crate) enum FnContext {
    None,
    One(String),
    Ambiguous(Vec<String>),
}

/// Compiles one `.rsx` file.
///
/// # Errors
///
/// Every problem found: a markup expression that does not parse, a
/// component element with no (or more than one) `ComponentContext`
/// parameter to use, an inner attribute (which `include!` cannot carry),
/// or a file the host lexer rejects.
pub fn compile(source: &str, options: &CompileOptions) -> Result<RsxOutput, Vec<RsxError>> {
    on_own_thread(|| compile_here(source, options))
}

/// The stack [`on_own_thread`] gives its work: [`crate::MAX_DEPTH`] is measured
/// to fit 2 MiB, and a build script or editor gains nothing by running
/// close to that (U32 fix round 1, M3). Address space, not memory: pages
/// are committed only as they are touched.
const WORK_STACK: usize = 16 << 20;

/// Runs `work` on a thread of its own, so the source map `proc_macro2`
/// keeps per thread for the text it lexed (it never forgets a file) is
/// freed with the thread: an editor that recompiles a file on every
/// keystroke does not grow by the file each time (L2-F26). The thread has
/// [`WORK_STACK`]. Runs it here if no thread can be started.
pub(crate) fn on_own_thread<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    let mut work = Some(work);
    let mut result = None;
    std::thread::scope(|scope| {
        let spawned = std::thread::Builder::new()
            .name("rustnative-markup".to_owned())
            .stack_size(WORK_STACK)
            .spawn_scoped(scope, || work.take().map(|work| work()));
        if let Ok(handle) = spawned {
            match handle.join() {
                Ok(done) => result = done,
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
    });
    match (result, work) {
        (Some(result), _) => result,
        // No thread could be started: the work never moved.
        (None, Some(work)) => work(),
        (None, None) => unreachable!("a thread that took the work returned its result"),
    }
}

fn compile_here(source: &str, options: &CompileOptions) -> Result<RsxOutput, Vec<RsxError>> {
    let reading = read(source, options)?;
    if reading.errors.is_empty() {
        Ok(apply_edits(source, &reading.edits, &options.source_path))
    } else {
        Err(reading.errors)
    }
}

/// Reads `source`.
///
/// # Errors
///
/// The text does not lex, or nests too deeply to be read.
pub(crate) fn read(source: &str, options: &CompileOptions) -> Result<Reading, Vec<RsxError>> {
    let tokens = TokenStream::from_str(source).map_err(|error| {
        let start = error.span().start();
        vec![RsxError { line: start.line, column: start.column + 1, message: error.to_string() }]
    })?;
    // Bounded before anything reads it: `syn` buffers a stream by recursing
    // once per group (L2-F39).
    if let Err(error) = crate::parse::shallow(&tokens) {
        let (line, column) = position(error.span());
        return Err(vec![RsxError { line, column, message: error.to_string() }]);
    }
    let mut scanner = Scanner {
        options,
        source,
        sites: Vec::new(),
        edits: Vec::new(),
        errors: Vec::new(),
        cuts: Vec::new(),
        closed: true,
        modules: Vec::new(),
        folder: Folder::of(&options.source_path),
    };
    scanner.scan(tokens, &FnContext::None, 0, false);
    let Scanner { mut edits, errors, cuts, closed, modules, .. } = scanner;
    if options.wrapper.is_some() {
        edits.clear();
    }
    let wrapper = options.wrapper.as_deref().unwrap_or("::rustnative_core::rsx!");
    for site in scanner.sites {
        let prefix = site
            .context
            .map_or_else(|| format!("{wrapper}("), |context| format!("{wrapper}(in {context}, "));
        edits.push(Edit { start: site.start, end: site.start, replacement: prefix });
        edits.push(Edit { start: site.end, end: site.end, replacement: ")".to_owned() });
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    Ok(Reading { edits, errors, cuts, closed, modules })
}

#[allow(clippy::string_slice, reason = "edits start and end at token spans or at an ASCII `//!`")]
pub(crate) fn apply_edits(source: &str, edits: &[Edit], path: &Path) -> RsxOutput {
    let mut code = String::with_capacity(source.len() + edits.len() * 24);
    let mut map = SourceMap { source: path.display().to_string(), lines: BTreeMap::new() };
    // Where the end of `code` is, kept up to date as it grows rather than
    // recounted over the whole output per edit (L2-F24).
    let mut line = 1;
    let mut column = 1;
    let advance = |line: &mut usize, column: &mut usize, text: &str| match text.rfind('\n') {
        Some(last) => {
            *line += text.matches('\n').count();
            *column = text[last + 1..].chars().count() + 1;
        }
        None => *column += text.chars().count(),
    };
    let mut cursor = 0;
    for edit in edits {
        let before = &source[cursor..edit.start];
        code.push_str(before);
        advance(&mut line, &mut column, before);
        // The position of the edit in the *lowered* file.
        let (edit_line, edit_column) = (line, column);
        let removed = source[edit.start..edit.end].chars().count();
        let inserted = edit.replacement.chars().count();
        code.push_str(&edit.replacement);
        advance(&mut line, &mut column, &edit.replacement);
        #[allow(clippy::cast_possible_wrap, reason = "line lengths are far below isize::MAX")]
        let delta = inserted as isize - removed as isize;
        if delta != 0 {
            map.lines.entry(edit_line).or_default().push((edit_column, delta));
        }
        cursor = edit.end;
    }
    code.push_str(&source[cursor..]);
    RsxOutput { code, map }
}

fn position(span: Span) -> (usize, usize) {
    let start = span.start();
    (start.line, start.column + 1)
}

impl Scanner<'_> {
    fn error(&mut self, span: Span, message: impl Into<String>) {
        let (line, column) = position(span);
        self.errors.push(RsxError { line, column, message: message.into() });
    }

    /// Scans one token stream at `depth` groups and markup expressions
    /// deep: every element in it is a site, and the Rust inside an element
    /// is scanned in turn. `block` says that it may be statements.
    fn scan(&mut self, stream: TokenStream, context: &FnContext, depth: usize, block: bool) {
        let scanned =
            (|input: ParseStream<'_>| self.scan_in(input, context, depth, block)).parse2(stream);
        if let Err(error) = scanned {
            self.error(error.span(), error.to_string());
        }
    }

    /// [`Self::scan`] over one group's content, read by one `ParseStream`
    /// for the whole stream: a group is entered in place and an element is
    /// parsed where it stands, so nothing after it is copied and a group
    /// costs its own tokens however many elements it holds (L2-F24; U32
    /// fix round 1, M5).
    fn scan_in(
        &mut self,
        input: ParseStream<'_>,
        context: &FnContext,
        depth: usize,
        block: bool,
    ) -> syn::Result<()> {
        // The group's own trees, for looking around a token; a nested
        // group is shared, not copied.
        let tokens: Vec<TokenTree> = input.fork().parse::<TokenStream>()?.into_iter().collect();
        if depth > MAX_GROUP_DEPTH {
            if let Some(first) = tokens.first() {
                self.error(
                    first.span(),
                    format!(
                        "nested too deeply: more than {MAX_GROUP_DEPTH} levels of groups and markup"
                    ),
                );
            }
            input.parse::<TokenStream>()?;
            return Ok(());
        }
        let mut prev = Prev::Start;
        // The function whose signature was just read: its body's index in
        // `tokens`, and the context that body may use.
        let mut pending_fn: Option<(usize, FnContext)> = None;
        // How far a token read so far was looked past, for the cuts between
        // the items of the file.
        let mut looked = 0;
        // Where a statement starts, none after it known to.
        let mut statement = 0;
        let mut index = 0;
        while index < tokens.len() {
            let token = &tokens[index];
            if let TokenTree::Punct(punct) = token {
                // The second `<` of `<<` (and `<<=`) is an operator, not a
                // tag (L2-F34).
                let shift = matches!(
                    index.checked_sub(1).and_then(|previous| tokens.get(previous)),
                    Some(TokenTree::Punct(p)) if p.as_char() == '<' && p.spacing() == Spacing::Joint
                );
                let tag = punct.as_char() == '<' && !shift;
                if tag && prev == Prev::Other && block && starts_element(&tokens[index..]) {
                    while let Some(end) = block_end(&tokens, statement).filter(|end| *end < index) {
                        statement = end + 1;
                    }
                    if statement == index {
                        prev = Prev::ExprStart;
                    }
                }
                if tag && prev != Prev::Other {
                    // How far this looks is not known here, so there is no
                    // cut after a top-level one (`type A = <B as C>::D;`).
                    if depth == 0 && starts_element(&tokens[index..]) {
                        (looked, self.closed) = (usize::MAX, false);
                    }
                    if let Some(consumed) = self.element_at(input, &tokens[index..], context, depth)
                    {
                        index += consumed.max(1);
                        prev = Prev::Other;
                        continue;
                    }
                }
                if depth == 0 && punct.as_char() == '#' {
                    self.inner_attribute(&tokens[index..]);
                }
            }
            match token {
                TokenTree::Group(group) => {
                    let inner_context = match pending_fn.take() {
                        Some((body, fn_context)) if body == index => fn_context,
                        other => {
                            pending_fn = other;
                            context.clone()
                        }
                    };
                    let call = calls_rsx(&tokens[..index]);
                    let inside = self.folder_inside(&tokens[..=index]);
                    let outside = inside.map(|inside| std::mem::replace(&mut self.folder, inside));
                    self.scan_group(input, group, &inner_context, depth + 1, call)?;
                    if let Some(outside) = outside {
                        self.folder = outside;
                    }
                    if depth == 0 {
                        self.item_end(&tokens[index..], pending_fn.is_none() && index >= looked);
                    }
                    prev = Prev::Other;
                    index += 1;
                    continue;
                }
                TokenTree::Ident(ident) => {
                    let name = ident.to_string();
                    // `fn name` begins a function item; `fn(` is a
                    // function-pointer type, which has no body (L2-F37).
                    if name == "fn" && matches!(tokens.get(index + 1), Some(TokenTree::Ident(_))) {
                        pending_fn = match function_body(&tokens, index) {
                            Ok(body) => Some(body),
                            Err(end) => {
                                looked = looked.max(end);
                                None
                            }
                        };
                    } else if name == "mod" {
                        self.module_declaration(&tokens, index);
                    }
                    prev = if matches!(name.as_str(), "return" | "break" | "in") {
                        Prev::ExprStart
                    } else {
                        Prev::Other
                    };
                }
                TokenTree::Punct(punct) => {
                    if punct.as_char() == ';' {
                        statement = index + 1;
                    }
                    prev = classify_punct(
                        punct.as_char(),
                        punct.spacing(),
                        tokens.get(index + 1),
                        index.checked_sub(1).and_then(|previous| tokens.get(previous)),
                    );
                }
                TokenTree::Literal(_) => prev = Prev::Other,
            }
            if depth == 0 {
                self.item_end(&tokens[index..], pending_fn.is_none() && index >= looked);
            }
            input.step(|cursor| match cursor.token_tree() {
                Some((_, next)) => Ok(((), next)),
                None => Err(cursor.error("the scan lost its place")),
            })?;
            index += 1;
        }
        Ok(())
    }

    /// Notes a cut after the first of the top-level `tokens` if an item can
    /// end with it, nothing before it is still open (`settled`), and its line
    /// ends there. A `<` starts no piece: what it is depends on the token
    /// before it.
    fn item_end(&mut self, tokens: &[TokenTree], settled: bool) {
        let end = match tokens.first() {
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => {
                group.span_close()
            }
            Some(token) if is_semicolon(token) => token.span(),
            _ => {
                self.closed = false;
                return;
            }
        };
        self.closed = settled;
        let tag = matches!(tokens.get(1), Some(TokenTree::Punct(p)) if p.as_char() == '<');
        if !settled || tag {
            return;
        }
        let end = end.byte_range().end;
        let rest = self.source.get(end..).unwrap_or_default();
        if let Some((blank, after)) = rest.split_once('\n')
            && blank.trim().is_empty()
            && !after.is_empty()
        {
            self.cuts.push(end + blank.len() + 1);
        }
    }

    /// Enters the group next in `input` and scans its content, that of an
    /// `rsx!` with `call`.
    fn scan_group(
        &mut self,
        input: ParseStream<'_>,
        group: &proc_macro2::Group,
        context: &FnContext,
        depth: usize,
        call: bool,
    ) -> syn::Result<()> {
        let inside;
        match group.delimiter() {
            Delimiter::Brace => {
                syn::braced!(inside in input);
            }
            Delimiter::Parenthesis => {
                syn::parenthesized!(inside in input);
            }
            Delimiter::Bracket => {
                syn::bracketed!(inside in input);
            }
            // Never made by lexing text; scanned on its own if it comes.
            Delimiter::None => {
                input.step(|cursor| match cursor.token_tree() {
                    Some((_, next)) => Ok(((), next)),
                    None => Err(cursor.error("the scan lost its place")),
                })?;
                self.scan(group.stream(), context, depth, false);
                return Ok(());
            }
        }
        if call && (inside.peek(syn::Token![<]) || inside.peek(syn::Token![in])) {
            self.call_in(&inside, context, depth);
            return Ok(());
        }
        self.scan_in(&inside, context, depth, group.delimiter() == Delimiter::Brace)
    }

    /// Scans the markup in an `rsx!(…)`, which the macro reads as it stands.
    /// The context it names is the one for the markup in the Rust inside it:
    /// the function may have none, which is why a person names one.
    fn call_in(&mut self, input: ParseStream<'_>, context: &FnContext, depth: usize) {
        match crate::parse::scan_markup(input) {
            Ok(markup) => {
                let named = markup.context.map(|named| named.to_token_stream().to_string());
                let context = named.map_or_else(|| context.clone(), FnContext::One);
                self.rust_in(&markup.root, &context, depth);
            }
            Err(error) => {
                self.error(error.span(), error.to_string());
                drop(input.parse::<TokenStream>());
            }
        }
    }

    /// Scans the Rust inside `element` — attribute values, braced children,
    /// conditions — which is `.rsx` Rust too, and may hold markup of its own.
    fn rust_in(&mut self, element: &Element, context: &FnContext, depth: usize) {
        for expr in rust_expressions(element) {
            if let syn::Expr::Verbatim(stream) = expr {
                // One expression (`parse_whole_expr`), so no statement ends in it.
                self.scan(stream.clone(), context, depth + 1, false);
            }
        }
    }

    /// The element starting at `tokens[0]`, next in `input` (a `<` in
    /// expression-start position), recorded as a site, with the Rust inside
    /// it scanned; returns the tokens it occupies, or `None` (and `input`
    /// untouched) when this `<` does not begin an element. A malformed
    /// element is an error, and the rest of the group is skipped.
    ///
    /// The element is read by the macro's own parser (L2-F5): there is one
    /// grammar, so where an element ends here is where `rsx!` will find it
    /// ending.
    fn element_at(
        &mut self,
        input: ParseStream<'_>,
        tokens: &[TokenTree],
        context: &FnContext,
        depth: usize,
    ) -> Option<usize> {
        if !starts_element(tokens) {
            return None;
        }
        match is_qualified_path(input) {
            Ok(true) => return None,
            Ok(false) => {}
            Err(error) => {
                self.error(error.span(), error.to_string());
                drop(input.parse::<TokenStream>());
                return Some(tokens.len());
            }
        }
        let before = input.cursor();
        // The site's budget starts afresh, as `rsx!`'s does for the wrapped
        // site: the Rust around it is plain Rust, bounded by `depth`.
        let element = match crate::parse::scan_element(input) {
            Ok(element) => element,
            Err(error) => {
                self.error(error.span(), error.to_string());
                drop(input.parse::<TokenStream>());
                return Some(tokens.len());
            }
        };
        let (after, mut cursor, mut consumed) = (input.cursor(), before, 0);
        while cursor != after {
            let Some((_, next)) = cursor.token_tree() else { break };
            cursor = next;
            consumed += 1;
        }
        let site_context = first_component(&element).and_then(|component| match context {
            FnContext::One(name) => Some(name.clone()),
            FnContext::None => {
                self.error(
                    component.open_span,
                    "a component element needs a `ComponentContext`, and the enclosing \
                     function has no such parameter; write `rsx!(in context, …)` instead",
                );
                None
            }
            FnContext::Ambiguous(names) => {
                self.error(
                    component.open_span,
                    format!(
                        "the enclosing function has more than one `ComponentContext` \
                         parameter ({}); name one with `rsx!(in context, …)`",
                        names.join(", ")
                    ),
                );
                None
            }
        });
        self.sites.push(Site {
            start: element.open_span.byte_range().start,
            end: element.close_span.byte_range().end,
            context: site_context,
        });
        self.rust_in(&element, context, depth);
        Some(consumed)
    }

    /// Where the modules inside the inline module have their files whose body
    /// `tokens` ends with; `None` if it ends with something else.
    fn folder_inside(&self, tokens: &[TokenTree]) -> Option<Folder> {
        let [
            before @ ..,
            TokenTree::Ident(keyword),
            TokenTree::Ident(name),
            TokenTree::Group(body),
        ] = tokens
        else {
            return None;
        };
        if keyword != "mod" || body.delimiter() != Delimiter::Brace {
            return None;
        }
        let paths = path_attributes(tokens, item_start(tokens, before.len()));
        Some(self.folder.inside(&module_name(name), &paths))
    }

    /// Rewrites `mod name;` so a `.rsx` module can have `.rs` and `.rsx`
    /// children alike (the lowered file lives in `OUT_DIR`, where a plain
    /// `mod name;` would look in the wrong directory; `modules.rs` has the
    /// rules). `tokens[at]` is the `mod`; a visibility before it (`pub`,
    /// `pub(crate)`) stays where it is (L2-F2).
    fn module_declaration(&mut self, tokens: &[TokenTree], at: usize) {
        let (Some(TokenTree::Ident(name)), Some(semi)) = (tokens.get(at + 1), tokens.get(at + 2))
        else {
            return;
        };
        if !is_semicolon(semi) {
            return;
        }
        self.modules.push(tokens[at].span().byte_range().start);
        // The formatter leaves the declaration as it is, whatever files
        // there are.
        if self.options.wrapper.is_some() {
            return;
        }
        if !self.folder.certain {
            self.error(
                name.span(),
                "the folder of this module depends on the `cfg_attr(…, path = …)` of a module \
                 around it; write that module once for each folder, with `#[cfg(…)]`",
            );
            return;
        }
        let item = item_start(tokens, at);
        let mut conditions = Vec::new();
        for path in path_attributes(tokens, item) {
            let file = self.folder.file(&path.value);
            let is_rsx = file.extension().is_some_and(|extension| extension == "rsx");
            if !is_rsx {
                let literal = path.span.byte_range();
                self.edits.push(Edit {
                    start: literal.start,
                    end: literal.end,
                    replacement: Literal::string(&absolute(file)).to_string(),
                });
            } else if path.condition.is_some() {
                self.error(path.span, CHOSEN);
            } else if file.exists() {
                self.include(&file, semi.span());
            } else {
                self.error(path.span, format!("there is no file `{}`", file.display()));
            }
            match path.condition {
                Some(condition) => conditions.push(condition),
                None => return,
            }
        }
        let Some((file, is_rsx)) = self.folder.child(&module_name(name)) else {
            return;
        };
        if !is_rsx {
            // `#[path = "…"]` before the whole item, visibility included:
            // an attribute after `pub` does not parse.
            let start = tokens[item].span().byte_range().start;
            let path = format!("path = {}", Literal::string(&absolute(file)));
            let attribute = if conditions.is_empty() {
                path
            } else {
                format!("cfg_attr(not(any({})), {path})", conditions.join(", "))
            };
            self.edits.push(Edit { start, end: start, replacement: format!("#[{attribute}] ") });
        } else if conditions.is_empty() {
            self.include(&file, semi.span());
        } else {
            self.error(name.span(), CHOSEN);
        }
    }

    /// Makes `mod name;` the inline module of the lowered `file`: the
    /// visibility before `mod` applies to it as it did to the declaration.
    /// Only the `;` is replaced, so a declaration split over lines keeps
    /// every line where it was (U32 fix round 1).
    fn include(&mut self, file: &Path, semi: Span) {
        let Some(place) = within(&file.with_extension("rs"), &self.options.src_root) else {
            self.error(
                semi,
                format!(
                    "`{}` is not in `{}`, whose `.rsx` files are compiled",
                    file.display(),
                    self.options.src_root.display()
                ),
            );
            return;
        };
        let location = Literal::string(&format!("/rsx/{place}"));
        self.edits.push(Edit {
            start: semi.byte_range().start,
            end: semi.byte_range().end,
            replacement: format!(" {{ include!(concat!(env!(\"OUT_DIR\"), {location})); }}"),
        });
    }

    /// `include!` cannot carry inner attributes at the top of a file, so an
    /// inner doc comment there becomes an ordinary comment (same length)
    /// and any other inner attribute is an error naming the fix. Read from
    /// the tokens (`#`, `!`, `[…]`), so text inside a string literal is
    /// never mistaken for one (L2-F4).
    #[allow(clippy::string_slice, reason = "a token's span starts at a character boundary")]
    fn inner_attribute(&mut self, tokens: &[TokenTree]) {
        let (
            Some(TokenTree::Punct(pound)),
            Some(TokenTree::Punct(bang)),
            Some(TokenTree::Group(group)),
        ) = (tokens.first(), tokens.get(1), tokens.get(2))
        else {
            return;
        };
        if bang.as_char() != '!' || group.delimiter() != Delimiter::Bracket {
            return;
        }
        let start = pound.span().byte_range().start;
        let text = self.source.get(start..).unwrap_or_default();
        if let Some(opener) = ["//!", "/*!"].into_iter().find(|opener| text.starts_with(opener)) {
            self.edits.push(Edit {
                start,
                end: start + 3,
                replacement: format!("{} ", &opener[..2]),
            });
        } else {
            self.error(
                pound.span(),
                "a `.rsx` module is included into its parent, which cannot carry inner attributes; \
                 put this attribute on the `rsx_mod!` declaration instead",
            );
        }
    }
}

/// What a condition cannot do: a `.rsx` module is an `include!` and no `#[path]`.
const CHOSEN: &str = "a `.rsx` module cannot be chosen with `cfg_attr(…, path = …)`; \
                      declare it once for each file, with `#[cfg(…)]`";

/// Where the item begins whose `mod` is `tokens[at]`: at its visibility, if
/// it has one, and after its attributes.
fn item_start(tokens: &[TokenTree], at: usize) -> usize {
    let is_pub = |token: &TokenTree| matches!(token, TokenTree::Ident(word) if word == "pub");
    match tokens.get(..at) {
        Some([.., before]) if is_pub(before) => at - 1,
        Some([.., before, TokenTree::Group(group)])
            if group.delimiter() == Delimiter::Parenthesis && is_pub(before) =>
        {
            at - 2
        }
        _ => at,
    }
}

/// The name of a module as its file has it: `mod r#type;` is `type.rs`.
fn module_name(name: &proc_macro2::Ident) -> String {
    let name = name.to_string();
    name.strip_prefix("r#").map(str::to_owned).unwrap_or(name)
}

fn is_semicolon(token: &TokenTree) -> bool {
    matches!(token, TokenTree::Punct(punct) if punct.as_char() == ';')
}

/// Whether the tokens at a `<` may begin an element: `<` then an identifier,
/// a path from its root (`<::ui::Card …>`), or `>`.
fn starts_element(tokens: &[TokenTree]) -> bool {
    match tokens.get(1) {
        Some(TokenTree::Ident(_)) => true,
        Some(TokenTree::Punct(punct)) if punct.as_char() == ':' => {
            matches!(tokens.get(3), Some(TokenTree::Ident(_)))
        }
        Some(TokenTree::Punct(punct)) => punct.as_char() == '>',
        _ => false,
    }
}

/// Whether `before` ends with `rsx!`, by whatever path.
fn calls_rsx(before: &[TokenTree]) -> bool {
    matches!(before, [.., TokenTree::Ident(name), TokenTree::Punct(bang)]
        if name == "rsx" && bang.as_char() == '!')
}

/// `<T>::item` or `<T as Trait>::item`: whether `input` begins a
/// qualified path, by `syn`'s own reading of one (L2-F5), or an error when
/// it nests too deeply for `syn` to read ([`crate::parse::bounded_syn`]).
///
/// The candidate is found flat first: the `<…>`, then every `::`, segment,
/// and `<…>` after it, up to the first token that cannot go on a path
/// (U32 re-review 2, R1: the old scan stopped at the qualified type's `>`,
/// so a turbofish after it, `<u8>::f::<Vec<…>>()`, reached `syn` unbounded).
fn is_qualified_path(input: ParseStream<'_>) -> syn::Result<bool> {
    let span = input.span();
    let mut cursor = input.cursor();
    let mut taken: Vec<TokenTree> = Vec::new();
    let mut depth = 0_usize;
    let mut arrow = false;
    // A `::` after the `<…>`: without one, it is no qualified path (an
    // element's tag, however long, is never read by `syn` here).
    let mut tail = false;
    while let Some((tree, next)) = cursor.token_tree() {
        if depth == 0 && !taken.is_empty() {
            let after_colon =
                matches!(taken.last(), Some(TokenTree::Punct(p)) if p.as_char() == ':');
            let goes_on = match &tree {
                TokenTree::Punct(punct) => matches!(punct.as_char(), ':' | '<'),
                TokenTree::Ident(_) => after_colon,
                _ => false,
            };
            if !goes_on {
                break;
            }
            tail |= matches!(&tree, TokenTree::Punct(punct) if punct.as_char() == ':');
        }
        if let TokenTree::Punct(punct) = &tree {
            match punct.as_char() {
                '<' => depth += 1,
                // The `>` of a `->` closes nothing.
                '>' if !arrow => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        arrow = matches!(&tree, TokenTree::Punct(punct) if punct.as_char() == '-');
        taken.push(tree);
        cursor = next;
    }
    if !tail {
        return Ok(false);
    }
    crate::parse::bounded_syn(taken.into_iter().collect(), crate::MAX_DEPTH, span, |input| {
        let qualified = input.parse::<syn::ExprPath>().is_ok_and(|path| path.qself.is_some());
        input.parse::<TokenStream>()?;
        Ok(qualified)
    })
}

fn classify_punct(
    character: char,
    spacing: Spacing,
    next: Option<&TokenTree>,
    previous: Option<&TokenTree>,
) -> Prev {
    // `::` is a path separator, never an expression start.
    let part_of_path = character == ':'
        && (spacing == Spacing::Joint
            || matches!(previous, Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == Spacing::Joint));
    if part_of_path {
        return Prev::Other;
    }
    // `->` (a return type) is not an expression start either.
    if character == '>'
        && matches!(previous, Some(TokenTree::Punct(p)) if p.as_char() == '-' && p.spacing() == Spacing::Joint)
    {
        return Prev::Other;
    }
    if character == '-'
        && spacing == Spacing::Joint
        && matches!(next, Some(TokenTree::Punct(p)) if p.as_char() == '>')
    {
        return Prev::Other;
    }
    if matches!(
        character,
        '=' | ',' | ';' | '!' | '&' | '*' | '|' | '+' | '-' | '/' | '%' | '^' | '<' | '>' | ':'
    ) {
        Prev::ExprStart
    } else {
        Prev::Other
    }
}

/// The body of the function item whose `fn` is `tokens[at]`, and the
/// `ComponentContext` parameter it may use: the signature is read by
/// `syn`, up to the first brace after which it parses (L2-F5: a generic
/// bound's `Fn(u8)` is not the parameter list; a const generic's braces
/// are not the body). For a signature without one, the token that ends it,
/// or `usize::MAX` where nothing does.
pub(crate) fn function_body(tokens: &[TokenTree], at: usize) -> Result<(usize, FnContext), usize> {
    for (offset, token) in tokens[at..].iter().enumerate() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == ';' => return Err(at + offset),
            // One still being typed, with the next item after it.
            TokenTree::Ident(_) if offset > 0 && starts_item(tokens, at + offset) => {
                return Err(at + offset);
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                let signature: TokenStream = tokens[at..at + offset].iter().cloned().collect();
                // A signature nesting past the budget (`-> &&…u8`, deep
                // generics) is read as having no context parameter.
                let read = crate::parse::bounded_syn(
                    signature,
                    crate::MAX_DEPTH,
                    tokens[at].span(),
                    <syn::Signature as syn::parse::Parse>::parse,
                );
                if let Ok(signature) = read {
                    return Ok((at + offset, context_parameter(&signature)));
                }
            }
            _ => {}
        }
    }
    Err(usize::MAX)
}

/// Whether the word `tokens[at]` starts an item wherever it stands, so that
/// no signature goes on past it. Not every word that starts one is here:
/// `use`, `impl`, and `const` are found in signatures too, as is `fn` before
/// a `(`.
fn starts_item(tokens: &[TokenTree], at: usize) -> bool {
    let Some(TokenTree::Ident(word)) = tokens.get(at) else { return false };
    // `'type` is a lifetime to the lexer.
    let quote = at.checked_sub(1).and_then(|before| tokens.get(before));
    if matches!(quote, Some(TokenTree::Punct(punct)) if punct.as_char() == '\'') {
        return false;
    }
    if word == "fn" {
        return matches!(tokens.get(at + 1), Some(TokenTree::Ident(_)));
    }
    ["struct", "enum", "trait", "type", "mod", "pub"].iter().any(|item| word == item)
}

/// Whether `tokens` name `ComponentContext` anywhere.
fn names_context(tokens: TokenStream) -> bool {
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(ident) => ident == "ComponentContext",
        TokenTree::Group(group) => names_context(group.stream()),
        _ => false,
    })
}

/// The parameters of `signature` whose type names `ComponentContext`.
fn context_parameter(signature: &syn::Signature) -> FnContext {
    let mut names: Vec<String> = signature
        .inputs
        .iter()
        .filter_map(|input| match input {
            syn::FnArg::Typed(typed) => Some(typed),
            syn::FnArg::Receiver(_) => None,
        })
        .filter(|typed| names_context(typed.ty.to_token_stream()))
        .filter_map(|typed| match &*typed.pat {
            syn::Pat::Ident(binding) => Some(binding.ident.to_string()),
            _ => None,
        })
        .collect();
    match names.len() {
        0 => FnContext::None,
        1 => FnContext::One(names.remove(0)),
        _ => FnContext::Ambiguous(names),
    }
}

#[cfg(test)]
#[allow(clippy::string_slice, reason = "tests slice at offsets they checked")]
mod tests {
    use super::*;
    use crate::parse::MAX_DEPTH;

    fn options() -> CompileOptions {
        CompileOptions {
            source_path: PathBuf::from("src/screen.rsx"),
            src_root: PathBuf::from("src"),
            wrapper: None,
        }
    }

    fn lowered(source: &str) -> String {
        compile(source, &options())
            .map_or_else(|errors| format!("ERR {errors:?}"), |output| output.code)
    }

    #[test]
    fn markup_in_expression_position_is_wrapped_and_nothing_else_changes() {
        let source =
            "fn view() -> Node {\n    let x = <Label key=\"a\" text=\"hi\" />;\n    x\n}\n";
        let code = lowered(source);
        assert_eq!(
            code,
            "fn view() -> Node {\n    let x = ::rustnative_core::rsx!(<Label key=\"a\" text=\"hi\" />);\n    x\n}\n"
        );
    }

    #[test]
    fn comparisons_generics_and_qualified_paths_stay_rust() {
        for source in [
            "fn f(a: i32, b: i32) -> bool { a < b }\n",
            "fn f() -> Vec<u8> { Vec::<u8>::new() }\n",
            "fn f() -> u8 { <u8 as Default>::default() }\n",
            "fn f() -> u8 { <u8>::default() }\n",
            "fn f<T: Default>() -> T { T::default() }\n",
            "fn f() -> Option<Vec<u8>> { None }\n",
            "impl<T> S<T> { fn g(&self) -> bool { 1 < 2 } }\n",
            "fn f(x: &[u8]) -> bool { x.len() <= 3 }\n",
        ] {
            assert_eq!(lowered(source), source, "unchanged: {source}");
        }
    }

    #[test]
    fn markup_is_found_in_every_expression_position() {
        let cases = [
            "fn f() -> Node { <Label key=\"a\" text=\"x\" /> }",
            "fn f() -> Node { return <Label key=\"a\" text=\"x\" />; }",
            "fn f(b: bool) -> Node { if b { <Label key=\"a\" text=\"x\" /> } else { <Label key=\"b\" text=\"y\" /> } }",
            "fn f(v: u8) -> Node { match v { 0 => <Label key=\"a\" text=\"x\" />, _ => <Label key=\"b\" text=\"y\" /> } }",
            "fn f() -> Vec<Node> { vec![<Label key=\"a\" text=\"x\" />, <Label key=\"b\" text=\"y\" />] }",
            "fn f() -> Node { g(<Label key=\"a\" text=\"x\" />) }",
            "fn f() -> impl Fn() -> Node { || <Label key=\"a\" text=\"x\" /> }",
        ];
        for source in cases {
            let code = lowered(source);
            let count = code.matches("::rustnative_core::rsx!(").count();
            let expected = source.matches("<Label").count();
            assert_eq!(count, expected, "{source}\n=> {code}");
        }
    }

    // The element after it was left as it was, and `rustc` refused the file at
    // its first attribute.
    #[test]
    fn markup_after_a_statement_that_ends_with_its_block_is_wrapped() {
        for statement in [
            "if a { return b(); }",
            "if a { 1; } else { 2; }",
            "if a {} else if let Some(b) = c {} else if { d } {} else {}",
            "if x == (S { a: 1 }) && { b } < c {}",
            "if let S { a, .. } = b {}",
            "if a as Vec<u8> == b {} if c {}",
            "match a { 1 => {} _ => {} }",
            "match match a { _ => b } { _ => {} }",
            "while a {}",
            "while let Some(a) = { b } {}",
            "for a in 0.. {}",
            "for S { a } in { b } {}",
            "for a in b { c < d; }",
            "loop { break; }",
            "'a: loop { break 'a; }",
            "'a: { break 'a; }",
            "{ a(); }",
            "unsafe { a(); }",
            "const { a() }",
            "#[cfg(a)] #[allow(b)] { a(); }",
            "a! { b }",
            "a::b! { c < d }",
            "::a::b! {}",
            "macro_rules! a { () => {}; }",
            "fn a<T: Fn(u8)>(b: T) -> Wrap<{ 3 }> where T: C { 1 }",
            "pub(crate) const unsafe extern \"C\" fn a() {}",
            "async fn a() {}",
            "struct A<const B: usize = { 3 }> { c: Vec<u8> }",
            "pub struct A;\n enum B { C { d: u8 }, E }",
            "union A { b: u8 }",
            "trait A: Fn(u8) -> u8 { fn b(&self) -> bool { 1 < 2 } }",
            "impl<const N: usize> A<{ N }> for fn() -> u8 where u8: B {}",
            "unsafe impl A for B {}",
            "mod a { fn b() {} }",
            "unsafe extern \"C\" { fn a(); }",
            "extern { fn a(); }",
            "let a = 1; if a < b {} { c } loop {}",
            "let a = if b { 1 } else { 2 } < c; if d {}",
        ] {
            for (before, after) in [("", ""), ("return ", ";"), ("", ".with_id(1)")] {
                let file = |markup: &str| {
                    format!("fn f() -> Node {{\n    {statement}\n    {before}{markup}{after}\n}}\n")
                };
                let source = file("<Label key=\"a\" text=\"x\" />");
                let expected = file("::rustnative_core::rsx!(<Label key=\"a\" text=\"x\" />)");
                assert_eq!(lowered(&source), expected);
                assert_rust(&expected);
            }
        }
    }

    // The other reading of a `<` after a `}`, in every place where it is one.
    #[test]
    fn a_comparison_with_a_block_stays_rust() {
        for body in [
            "({ a } < b)",
            "(if a { 1 } else { 2 } < b)",
            "[{ a } < b]",
            "f({ a } < b, S { c } < d)",
            "let x = { a } < b;",
            "let x = if a { 1 } else { 2 } < b;",
            "let x = match a { _ => 1 } < b;",
            "let x = unsafe { a } < b;",
            "x = loop { break 1 } < b;",
            "x += (match a { _ => 1 } < b) as u8;",
            "return { a } < b;",
            "return !{ a } < b;",
            "return m! { a } < b;",
            "S { a } < b",
            "a::S { b } < c",
            "async { a } < b",
            "async move { a } < b",
            "|| { a } < b",
            "x == m! { a } < b",
            "if { a } < b {}",
            "if a {} else if { a } < b {}",
            "while { a } < b {}",
            "match { a } < b { _ => {} }",
            "for x in { a } < b {}",
            "if a == match b { _ => 1 } < c {}",
            "if a {} <u8>::f()",
            "if a {} <u8 as Default>::default()",
            "match a { _ if { b } < c => {} _ => {} }",
            "a.b(|| if c { 1 } else { 2 } < d)",
            "union { a } < b",
            "default { a } < b",
        ] {
            let source = format!("fn f() -> bool {{ {body} }}\n");
            assert_eq!(lowered(&source), source, "unchanged");
        }
        // One expression, not statements.
        let source = "fn f() -> Node { <Label key=\"a\" text={{ a } < b} /> }";
        assert_eq!(lowered(source).matches("rsx!(").count(), 1);
    }

    #[test]
    fn the_context_is_found_from_the_enclosing_function() {
        let source = "fn render(&mut self, context: &mut ComponentContext<'_, Msg>) -> Node {\n    <Column key=\"r\"><Screen key=\"s\" /></Column>\n}\n";
        let code = lowered(source);
        assert!(code.contains("::rustnative_core::rsx!(in context, <Column"), "{code}");
    }

    // It was wrapped once more, and `rsx!(in context, rsx!(…))` is refused:
    // the way out that the error for a missing context names was none.
    #[test]
    fn a_macro_call_is_left_as_it_is_and_the_markup_in_its_rust_is_wrapped() {
        for call in ["rsx!", "rsx !", "rustnative_core::rsx!", "$crate::rsx!"] {
            for (open, close) in [("(", ")"), ("[", "]"), (" {", "}")] {
                let source = format!(
                    "fn f(c: C) {{ {call}{open}in c.cx, <Column key=\"a\"><Card key=\"b\" /></Column>{close} }}"
                );
                assert_eq!(lowered(&source), source, "unchanged");
            }
        }
        let inside = |context: &str, wrapped: &str| {
            format!(
                "fn f(cx: &mut ComponentContext<'_, ()>) -> Node {{ rsx!({context}<Column key=\"a\">\
                 {{a.map(|a| {wrapped})}} if a {{ {{ g({wrapped}) }} }}</Column>) }}"
            )
        };
        let card = "<Card key=\"b\" />";
        for (context, used) in [
            ("in c.cx, ", "c . cx"),
            ("in (C::<A, B>::get()), ", "(C ::< A , B >:: get ())"),
            ("", "cx"),
        ] {
            let wrapped = format!("::rustnative_core::rsx!(in {used}, {card})");
            assert_eq!(lowered(&inside(context, card)), inside(context, &wrapped));
        }
        // A macro's own `rsx!` that takes any tokens is no call yet.
        let any = "macro_rules! m { ($($t:tt)*) => { rsx! { $($t)* } }; }";
        assert_eq!(lowered(any), any);
        // What the macro would refuse is an error where it stands.
        let errors = compile("fn f() {\n    rsx!(in c <Card key=\"b\" />)\n}", &options())
            .expect_err("no comma");
        assert_eq!(errors[0].line, 2, "{errors:?}");
    }

    // An element moves between `rsx!` and an `.rsx` file unchanged.
    #[test]
    fn an_element_named_from_the_root_is_markup() {
        let source = "fn f(cx: &mut ComponentContext<'_, ()>) -> Node { <::ui::Card key=\"a\" /> }";
        assert_eq!(
            lowered(source),
            source.replace(
                "<::ui::Card key=\"a\" />",
                "::rustnative_core::rsx!(in cx, <::ui::Card key=\"a\" />)"
            )
        );
        for rust in [
            "fn f() -> u8 { <::a::B>::c() }",
            "fn f() -> u8 { <::a::B as ::c::D>::e() }",
            "fn f(a: A<::b::C>) -> bool { a < ::b::C }",
            "type A = <::b::C as D>::E;",
        ] {
            assert_eq!(lowered(rust), rust, "unchanged");
        }
    }

    #[test]
    fn a_component_element_without_a_context_is_an_error_at_the_element() {
        let source = "fn view() -> Node {\n    <Screen key=\"s\" />\n}\n";
        let errors = compile(source, &options()).expect_err("no context");
        assert_eq!((errors[0].line, errors[0].column), (2, 5));
        assert!(errors[0].message.contains("no such parameter"));

        let two = "fn f(a: &mut ComponentContext<'_, ()>, b: &mut ComponentContext<'_, ()>) -> Node { <Screen key=\"s\" /> }";
        let errors = compile(two, &options()).expect_err("ambiguous");
        assert!(errors[0].message.contains("more than one"), "{errors:?}");
    }

    #[test]
    fn source_maps_round_trip_every_column_outside_insertions() {
        let source = "fn f() -> Node { let x = <Label key=\"a\" text=\"b\" />; x }\n";
        let output = compile(source, &options()).expect("compiles");
        let map = &output.map;
        // The `<` of the element, and something after the element.
        let source_lt = source.find('<').expect("<") + 1;
        let (line, lowered_lt) = map.to_lowered(1, source_lt);
        assert_eq!(map.to_source(line, lowered_lt), (1, source_lt));
        let source_x = source.rfind('x').expect("x") + 1;
        let (_, lowered_x) = map.to_lowered(1, source_x);
        assert_eq!(&output.code[lowered_x - 1..lowered_x], "x");
        assert_eq!(map.to_source(1, lowered_x), (1, source_x));
        assert_eq!(SourceMap::from_json(&map.to_json()).as_ref(), Some(map));
    }

    #[test]
    fn inner_doc_comments_become_ordinary_comments_of_the_same_length() {
        let source = "//! A screen.\nfn f() -> u8 { 1 }\n";
        let code = lowered(source);
        assert_eq!(code, "//  A screen.\nfn f() -> u8 { 1 }\n");
    }

    /// Runs `test` on a thread with a 2 MiB stack, so a missing depth
    /// bound overflows here rather than passing by luck on a larger one.
    fn on_small_stack(test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(test)
            .expect("spawns")
            .join()
            .expect("no panic, no overflow");
    }

    // U32 fix round 1, M3: the `.rsx` compiler's own passes at the deepest
    // markup the budget allows fit a 2 MiB stack too (it gives itself
    // more), and one level more is an error, for every construct.
    #[test]
    fn the_deepest_markup_allowed_compiles_on_a_small_stack() {
        use crate::parse::tests::{KINDS, deepest, nested};
        for kind in KINDS {
            on_small_stack(move || {
                let file = |n| format!("fn f() -> Node {{ {} }}\n", nested(kind, n));
                compile_here(&file(deepest(kind)), &options())
                    .unwrap_or_else(|errors| panic!("{kind}: {errors:?}"));
                let errors = compile_here(&file(deepest(kind) + 1), &options())
                    .expect_err(&format!("{kind} one level past the budget"));
                assert!(errors[0].message.contains("nested too deeply"), "{kind}: {errors:?}");
            });
        }
    }

    // U32 fix round 2, N2/N3 in a `.rsx` file: angle brackets nested past
    // the budget in a qualified path (`syn` recursed once per `<`), and a
    // spread with generics past it, are errors, not a stack overflow; at
    // the budget a qualified path still reads as one.
    #[test]
    fn deep_angle_brackets_and_generic_spreads_are_errors_on_a_small_stack() {
        on_small_stack(|| {
            let n = 20_000;
            let path =
                format!("fn f() -> u8 {{ <{}u8{}>::MAX }}\n", "Vec<".repeat(n), ">".repeat(n));
            assert!(compile_here(&path, &options()).is_err());
            let fine = "fn f() -> u8 { <u8>::MAX }\n";
            compile_here(fine, &options()).unwrap_or_else(|errors| panic!("{errors:?}"));
            let spread = format!(
                "fn f() -> Node {{ <Label key=\"l\" ..f::<{}u8{}> /> }}\n",
                "Vec<".repeat(n),
                ">".repeat(n)
            );
            assert!(compile_here(&spread, &options()).is_err());
        });
    }

    // U32 re-review 2, R1: a turbofish after a qualified path (the old scan
    // stopped at the qualified type's `>`), and a signature nesting past the
    // budget, never reach `syn` unbounded: an error, or a signature read as
    // having no context, never a stack overflow; at the budget a qualified
    // path with a turbofish still reads as one.
    #[test]
    fn a_turbofish_after_a_qualified_path_and_deep_signatures_fit_a_small_stack() {
        on_small_stack(|| {
            let turbofish = |n: usize| {
                format!("fn f() -> u8 {{ <u8>::f::<{}u8{}>() }}\n", "Vec<".repeat(n), ">".repeat(n))
            };
            // `<u8>` costs 2 once closed and `::f::<` 6 and `ANGLE_COST`,
            // then `Vec` and `<` a level, and the innermost `u8`, while every
            // `<` is open.
            let angle = crate::parse::ANGLE_COST;
            let deepest = (MAX_DEPTH - 9 - angle) / (2 + angle);
            for n in [1, deepest] {
                let code = compile_here(&turbofish(n), &options())
                    .unwrap_or_else(|errors| panic!("{n}: {errors:?}"))
                    .code;
                assert!(!code.contains("rsx!"), "read as a qualified path, not an element");
            }
            for n in [deepest + 1, 150, 600, 2_000, 20_000] {
                let errors = compile_here(&turbofish(n), &options()).expect_err("too deep");
                assert!(errors[0].message.contains("nested too deeply"), "{n}: {errors:?}");
            }
            for signature in [
                format!("fn f() -> {}u8 {{ 1 }}\n", "& ".repeat(20_000)),
                format!("fn f() -> {}u8{} {{ 1 }}\n", "Vec<".repeat(20_000), ">".repeat(20_000)),
                format!("fn f() -> {}u8 {{ 1 }}\n", "impl Fn() -> ".repeat(20_000)),
            ] {
                compile_here(&signature, &options()).unwrap_or_else(|errors| panic!("{errors:?}"));
            }
        });
    }

    // U32 fix round 1 (review F-10): the rewrite of a `mod` declaration split
    // over lines removed its newlines, so every later line moved.
    #[test]
    fn a_module_declaration_split_over_lines_keeps_every_line() {
        let src = std::env::temp_dir()
            .join(format!("rustnative-rsx-split-mod-{}", std::process::id()))
            .join("src");
        std::fs::create_dir_all(src.join("screen")).expect("dirs");
        std::fs::write(src.join("screen/child.rsx"), "").expect("write");
        let options = CompileOptions {
            source_path: src.join("screen.rsx"),
            src_root: src.clone(),
            wrapper: None,
        };
        let source =
            "pub mod\n    child\n    ;\nfn f() -> Node { <Label key=\"l\" text=\"x\" /> }\n";
        let code = compile(source, &options).expect("compiles").code;
        assert_eq!(code.lines().count(), source.lines().count(), "{code}");
        assert!(code.lines().nth(3).is_some_and(|line| line.contains("rsx!(<Label")), "{code}");
        assert_rust(&code);
        drop(std::fs::remove_dir_all(src.parent().expect("a parent")));
    }

    /// The lowered file is Rust: with every site wrapped, `syn` reads it.
    fn assert_rust(code: &str) {
        syn::parse_file(code).unwrap_or_else(|error| panic!("not Rust: {error}\n{code}"));
    }

    // The file of a module in an inline one was looked for beside those of
    // the file itself, a `#[path]` was not read, and `mod r#type;` had none.
    #[test]
    fn a_module_has_the_file_that_rust_would_read() {
        let root =
            std::env::temp_dir().join(format!("rustnative-rsx-folders-{}", std::process::id()));
        let src = root.join("src");
        for file in [
            "beside.rs",
            "beside.rsx",
            "other/x.rs",
            "other/deep/x.rs",
            "screen/child.rs",
            "screen/type.rs",
            "screen/type/x.rs",
            "screen/outer/child.rs",
            "screen/outer/x.rs",
            "screen/outer/view.rsx",
            "screen/outer/deep/x.rs",
        ] {
            let file = src.join(file);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("dirs");
            std::fs::write(file, "").expect("write");
        }
        let options = |file: &str, wrapper: Option<&str>| CompileOptions {
            source_path: src.join(file),
            src_root: src.clone(),
            wrapper: wrapper.map(str::to_owned),
        };
        // `<<x.rs>>` is the whole path of `x.rs` as a literal, and `[[x]]`
        // the body of a module that is `x.rsx`.
        let expected = |template: &str| {
            let mut out = String::new();
            let mut rest = template;
            while let Some((before, (path, after))) = rest
                .split_once("<<")
                .and_then(|(before, rest)| Some((before, rest.split_once(">>")?)))
            {
                out += before;
                out += &Literal::string(&absolute(src.join(path))).to_string();
                rest = after;
            }
            out += rest;
            out.replace("[[", "{ include!(concat!(env!(\"OUT_DIR\"), \"/rsx/")
                .replace("]]", ".rs\")); }")
        };
        let cases = [
            (
                "mod outer { mod child; }",
                "mod outer { #[path = <<screen/outer/child.rs>>] mod child; }",
            ),
            ("mod outer { pub mod view; }", "mod outer { pub mod view [[screen/outer/view]] }"),
            (
                "mod outer { mod deep { pub mod x; } mod child; } mod child;",
                "mod outer { mod deep { #[path = <<screen/outer/deep/x.rs>>] pub mod x; } \
                 #[path = <<screen/outer/child.rs>>] mod child; } \
                 #[path = <<screen/child.rs>>] mod child;",
            ),
            ("mod r#type;", "#[path = <<screen/type.rs>>] mod r#type;"),
            ("mod r#type { mod x; }", "mod r#type { #[path = <<screen/type/x.rs>>] mod x; }"),
            // `#[path]`: from the folder of the file, not of its children.
            ("#[path = \"beside.rs\"] mod child;", "#[path = <<beside.rs>>] mod child;"),
            (
                "#[path = r\"beside.rs\"]\n/// It.\n#[path = \"no.rs\"]\npub(crate) mod child;",
                "#[path = <<beside.rs>>]\n/// It.\n#[path = \"no.rs\"]\npub(crate) mod child;",
            ),
            (
                "mod outer { #[path = \"x.rs\"] mod child; }",
                "mod outer { #[path = <<screen/outer/x.rs>>] mod child; }",
            ),
            (
                "#[path = \"other\"] pub mod outer { mod x; mod deep { #[path = \"x.rs\"] mod y; } }",
                "#[path = \"other\"] pub mod outer { #[path = <<other/x.rs>>] mod x; \
                 mod deep { #[path = <<other/deep/x.rs>>] mod y; } }",
            ),
            (
                "#[path = \"beside.rsx\"] mod child;",
                "#[path = \"beside.rsx\"] mod child [[beside]]",
            ),
            (
                "#[path = \"screen/.././beside.rsx\"] mod child;",
                "#[path = \"screen/.././beside.rsx\"] mod child [[beside]]",
            ),
            // Where the condition does not hold, the file is the usual one.
            (
                "#[cfg_attr(windows, doc = \"It.\", path = \"beside.rs\")] pub mod child;",
                "#[cfg_attr(windows, doc = \"It.\", path = <<beside.rs>>)] \
                 #[cfg_attr(not(any(windows)), path = <<screen/child.rs>>)] pub mod child;",
            ),
            (
                "#[cfg_attr(unix, cfg_attr(test, path = \"beside.rs\"))] \
                 #[cfg_attr(windows, path = \"other/x.rs\")] mod child;",
                "#[cfg_attr(unix, cfg_attr(test, path = <<beside.rs>>))] \
                 #[cfg_attr(windows, path = <<other/x.rs>>)] \
                 #[cfg_attr(not(any(all(unix, test), windows)), path = <<screen/child.rs>>)] \
                 mod child;",
            ),
            (
                "#[cfg_attr(windows, path = \"beside.rs\")] #[path = \"other/x.rs\"] mod child;",
                "#[cfg_attr(windows, path = <<beside.rs>>)] #[path = <<other/x.rs>>] mod child;",
            ),
            // No file of a module, and no module.
            ("mod outer { mod absent; }", "mod outer { mod absent; }"),
            ("fn child() { mod_child; }", "fn child() { mod_child; }"),
        ];
        for (source, template) in cases {
            let code = compile(source, &options("screen.rsx", None)).expect("compiles").code;
            assert_eq!(code, expected(template), "{source}");
            assert_rust(&code);
            let kept = compile(source, &options("screen.rsx", Some("m!"))).expect("compiles").code;
            assert_eq!(kept, source, "the formatter's reading changes no module");
        }
        // The children of a `mod.rsx` are beside it.
        let code = compile("mod child; mod outer { mod child; }", &options("screen/mod.rsx", None))
            .expect("compiles")
            .code;
        let template = "#[path = <<screen/child.rs>>] mod child; \
                        mod outer { #[path = <<screen/outer/child.rs>>] mod child; }";
        assert_eq!(code, expected(template));
        for (source, column, message) in [
            ("#[path = \"absent.rsx\"] mod child;", 10, "there is no file"),
            ("#[path = \"../beside.rsx\"] mod child;", 10, "there is no file"),
            ("#[cfg_attr(windows, path = \"beside.rsx\")] mod child;", 28, "cannot be chosen"),
            (
                "mod outer { #[cfg_attr(windows, path = \"x.rs\")] mod view; }",
                53,
                "cannot be chosen",
            ),
            (
                "#[cfg_attr(windows, path = \"other\")] mod outer { mod deep { mod x; } }",
                65,
                "depends on the `cfg_attr(…, path = …)`",
            ),
        ] {
            let errors = compile(source, &options("screen.rsx", None)).expect_err(source);
            let [error] = errors.as_slice() else { panic!("one: {errors:?}") };
            assert!(error.message.contains(message), "{source}: {error:?}");
            assert_eq!((error.line, error.column), (1, column), "{source}: {error:?}");
            assert!(compile(source, &options("screen.rsx", Some("m!"))).is_ok(), "{source}");
        }
        std::fs::write(root.join("away.rsx"), "").expect("write");
        let errors = compile("#[path = \"../away.rsx\"] mod child;", &options("screen.rsx", None))
            .expect_err("not compiled");
        assert!(errors[0].message.contains("is not in"), "{errors:?}");
        drop(std::fs::remove_dir_all(root));
    }

    // L2-F2: a visibility ended up before the inserted attribute
    // (`pub #[path = …] mod`). L2-F36: the path went into the literal
    // unescaped, and every `\` became `/`.
    #[test]
    fn module_declarations_keep_their_visibility_and_their_exact_paths() {
        // A directory name that needs escaping where the file system
        // allows it.
        let odd = if cfg!(windows) { "it's {#1}" } else { "we\"ird\\dir" };
        let root = std::env::temp_dir()
            .join(format!("rustnative-rsx-mods-{}", std::process::id()))
            .join(odd);
        let src = root.join("src");
        std::fs::create_dir_all(src.join("screen")).expect("dirs");
        std::fs::write(src.join("screen/child.rs"), "").expect("write");
        std::fs::write(src.join("screen/view.rsx"), "").expect("write");
        let options = CompileOptions {
            source_path: src.join("screen.rsx"),
            src_root: src.clone(),
            wrapper: None,
        };
        let source = "pub mod child;\npub(crate) mod view;\nmod absent;\n";
        let code = compile(source, &options).expect("compiles").code;
        let file = syn::parse_file(&code).unwrap_or_else(|error| panic!("{error}: {code}"));
        let [syn::Item::Mod(child), syn::Item::Mod(view), syn::Item::Mod(absent)] = &file.items[..]
        else {
            panic!("three modules: {code}");
        };
        assert!(matches!(child.vis, syn::Visibility::Public(_)), "{code}");
        assert!(matches!(view.vis, syn::Visibility::Restricted(_)), "{code}");
        assert!(absent.attrs.is_empty() && absent.content.is_none(), "left alone: {code}");
        let path = child
            .attrs
            .iter()
            .find(|attr| attr.path().is_ident("path"))
            .and_then(|attr| match &attr.meta {
                syn::Meta::NameValue(syn::MetaNameValue {
                    value: syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. }),
                    ..
                }) => Some(path.value()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a `#[path]`: {code}"));
        assert_eq!(
            std::fs::canonicalize(&path).ok(),
            std::fs::canonicalize(src.join("screen/child.rs")).ok(),
            "`{path}` names the child"
        );
        let included =
            view.content.as_ref().map(|(_, items)| quote::quote!(#(#items)*).to_string());
        assert!(included.is_some_and(|text| text.contains("\"/rsx/screen/view.rs\"")), "{code}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(root.parent().unwrap_or(&root));
    }

    // L2-F1: a half-typed arm indexed an empty slice and panicked.
    #[test]
    fn a_half_typed_match_arm_is_an_error_not_a_panic() {
        for source in [
            "fn f(v: u8) -> Node { <Column key=\"c\"> match v { 0 => } </Column> }",
            "fn f(v: u8) -> Node { <Column key=\"c\"> match v { 0 => <Label key=\"a\" text=\"x\" />, _ => } </Column> }",
            "fn f(v: u8) -> Node { <Column key=\"c\"> match v { 0 = </Column> }",
            "fn f() -> Node { <Column key=\"c\"> for x in </Column> }",
            "fn f() -> Node { <Column key=\"c\"> if </Column> }",
            "fn f() -> Node { <",
            "fn f() -> Node { <Label",
        ] {
            assert!(compile(source, &options()).is_err(), "refused: {source}");
        }
        // Every prefix of a file with every construct is answered.
        let whole = "fn f(v: u8, b: bool, items: &[u8]) -> Node {\n    <Column key=\"c\" gap=4>\n        if b { <Label key=\"a\" text=\"x\" /> } else if !b { <></> } else { {g()} }\n        match v { 0 => <Label key=\"m\" text=\"0\" />, n if n > 1 => { <Label key=\"n\" text=\"n\" /> } _ => {} }\n        for i in items.iter() { <Label key={i.to_string()} text={format!(\"{i}\")} ..{h} /> }\n    </Column>\n}\n";
        for end in (0..=whole.len()).filter(|end| whole.is_char_boundary(*end)) {
            drop(compile(&whole[..end], &options()));
        }
    }

    // L2-F5: the condition's extent is `syn`'s, so a block in it (`unsafe
    // { … }`, `{ … }`) is not taken for the body.
    #[test]
    fn a_block_in_a_condition_is_part_of_the_condition() {
        let source = "fn f(v: Vec<u8>) -> Node {\n    <Column key=\"c\">\n        if v.iter().any(|x| { *x > 1 }) { <Label key=\"a\" text=\"x\" /> } else { <Label key=\"e\" text=\"z\" /> }\n        if unsafe { ready() } { <Label key=\"u\" text=\"u\" /> } else { <Label key=\"v\" text=\"v\" /> }\n        match { v.len() } { 0 => <Label key=\"z\" text=\"0\" />, _ => {} }\n        match v.iter().find(|x| { **x == 2 }) { Some(_) => <Label key=\"b\" text=\"y\" />, None => {} }\n        for x in v.iter().filter(|x| { **x > 0 }) { {x.to_string()} }\n    </Column>\n}\n";
        let code = lowered(source);
        assert_eq!(code.matches("::rustnative_core::rsx!(").count(), 1, "{code}");
        assert_rust(&code);
        // Markup in a closure inside a condition is found and wrapped too.
        let nested = "fn f(v: Vec<u8>) -> Node { <Column key=\"c\"> if v.iter().map(|x| <Label key=\"k\" text={x.to_string()} />).count() > 0 { <Label key=\"a\" text=\"x\" /> } </Column> }";
        let code = lowered(nested);
        assert_eq!(code.matches("::rustnative_core::rsx!(").count(), 2, "{code}");
        assert_rust(&code);
    }

    // L2-F5: a generic bound's `Fn(u8)` is not the parameter list, and a
    // const generic's braces are not the body.
    #[test]
    fn the_context_parameter_is_read_from_the_whole_signature() {
        for source in [
            "fn f<T: Fn(u8)>(ctx: &mut ComponentContext<'_, ()>, t: T) -> Node { <Screen key=\"s\" /> }",
            "fn f<const N: usize>(ctx: &mut ComponentContext<'_, ()>) -> Wrap<{ N }> { <Screen key=\"s\" /> }",
            "fn f(mut ctx: &mut ComponentContext<'_, ()>) -> Node where u8: Copy { <Screen key=\"s\" /> }",
        ] {
            let code = lowered(source);
            assert!(code.contains("rsx!(in ctx, <Screen"), "{source}\n=> {code}");
        }
    }

    // L2-F37: a function-pointer type is not a function.
    #[test]
    fn a_function_pointer_type_keeps_the_enclosing_context() {
        for source in [
            "fn f(ctx: &mut ComponentContext<'_, ()>) -> fn(u8) -> u8 { let _ = <Screen key=\"s\" />; g }",
            "fn f(ctx: &mut ComponentContext<'_, ()>) -> Node { let h = |cb: fn(u8)| cb(1); <Screen key=\"s\" /> }",
        ] {
            let code = lowered(source);
            assert!(code.contains("rsx!(in ctx, <Screen"), "{source}\n=> {code}");
        }
    }

    // L2-F34: `<<` by an identifier is a shift.
    #[test]
    fn a_shift_by_an_identifier_stays_rust() {
        for source in [
            "fn f(s: u32) -> u32 { 1 << s }\n",
            "fn f(mut m: u32, s: u32) -> u32 { m <<= s; m }\n",
            "fn f(s: u32) -> u32 { (1u32 << s) | (2 << self_bits) }\n",
        ] {
            assert_eq!(lowered(source), source, "unchanged: {source}");
        }
        let inside = "fn f(s: u32) -> Node { <Label key=\"a\" text={(1 << s).to_string()} /> }";
        let code = lowered(inside);
        assert_eq!(code.matches("::rustnative_core::rsx!(").count(), 1, "{code}");
    }

    // L2-F4: `//!` and `#![` inside a string are the string's own bytes.
    #[test]
    fn text_inside_string_literals_is_never_rewritten() {
        let source = "//! Docs.\nfn f() -> (&'static str, &'static str) {\n    (\"a\n//! not a comment\", r#\"\n#![not an attribute]\"#)\n}\n";
        let code = lowered(source);
        assert_eq!(code, source.replacen("//!", "// ", 1), "{code}");
        let block = "/*! Docs. */\nfn f() -> u8 { 1 }\n";
        assert_eq!(lowered(block), "/*  Docs. */\nfn f() -> u8 { 1 }\n");
        let attribute = "#![allow(dead_code)]\nfn f() -> u8 { 1 }\n";
        let errors = compile(attribute, &options()).expect_err("an inner attribute");
        assert!(errors[0].message.contains("inner attributes"), "{errors:?}");
        // Inside an inline module, inner attributes are the module's own and
        // `include!` carries them.
        let nested = "mod m {\n    //! Docs.\n    #![allow(dead_code)]\n}\n";
        assert_eq!(lowered(nested), nested);
    }

    // L2-F40: the error is at the component, wherever it sits.
    #[test]
    fn a_missing_context_is_reported_at_the_component() {
        let source = "fn view(b: bool) -> Node {\n    <Column key=\"c\"> if b { <Card key=\"s\" /> } </Column>\n}\n";
        let errors = compile(source, &options()).expect_err("no context");
        let column = source.lines().nth(1).and_then(|line| line.find("<Card")).expect("card") + 1;
        assert_eq!((errors[0].line, errors[0].column), (2, column), "{errors:?}");
    }

    // L2-F6, L2-F39: nesting is bounded everywhere the compiler recurses.
    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        on_small_stack(|| {
            let depth = 10_000;
            let parens = format!("fn f() -> u8 {{ {}1{} }}", "(".repeat(depth), ")".repeat(depth));
            let errors = compile(&parens, &options()).expect_err("too deep");
            assert!(errors[0].message.contains("nested too deeply"), "{errors:?}");
            let markup = format!(
                "fn f() -> Node {{ {}{} }}",
                "<Column key=\"c\">".repeat(depth),
                "</Column>".repeat(depth)
            );
            let errors = compile(&markup, &options()).expect_err("too deep");
            assert!(errors[0].message.contains("nested too deeply"), "{errors:?}");
        });
        // The deepest nesting allowed compiles.
        on_small_stack(|| {
            let depth = MAX_DEPTH - 1;
            let markup = format!(
                "fn f() -> Node {{ {}{} }}",
                "<Column key=\"c\">".repeat(depth),
                "</Column>".repeat(depth)
            );
            assert!(compile(&markup, &options()).is_ok());
        });
    }

    #[test]
    fn a_malformed_element_is_reported_where_it_is() {
        let source = "fn f() -> Node {\n    <Column key=\"a\">\n}\n";
        let errors = compile(source, &options()).expect_err("unclosed");
        assert_eq!(errors[0].line, 2, "{errors:?}");
    }
}
