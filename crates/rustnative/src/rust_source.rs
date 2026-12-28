//! Rust source as `rustnative`'s own checks read it: with what is inside
//! macros, and `.rsx` files as the Rust they are lowered to.
//!
//! `syn` leaves a macro's body as tokens, so a visitor that wants every
//! struct literal or every call has to ask for the body here. One that
//! cannot be read as Rust is `None`, for the caller to report rather than
//! pass over.

use std::path::Path;

use rustnative_markup::ast::rust_expressions;
use rustnative_markup::rsx_file::SourceMap;
use rustnative_markup::{CompileOptions, compile, parse_markup};
use syn::parse::Parser as _;
use syn::punctuated::Punctuated;
use syn::{Expr, Stmt, Token};

/// A file's Rust, and where each position in it is in the file.
pub struct Source {
    /// The Rust: the file itself, or a `.rsx` file lowered. Lines are the
    /// file's own either way.
    pub code: String,
    map: Option<SourceMap>,
}

impl Source {
    /// Reads `text`, the contents of the file at `path` in the crate whose
    /// sources are under `src_root`.
    ///
    /// # Errors
    ///
    /// A `.rsx` file that does not compile: the line (1-based) and why.
    pub(crate) fn read(text: &str, path: &Path, src_root: &Path) -> Result<Self, (usize, String)> {
        if path.extension().is_none_or(|extension| extension != "rsx") {
            return Ok(Self { code: text.to_owned(), map: None });
        }
        let options = CompileOptions {
            source_path: path.to_path_buf(),
            src_root: src_root.to_path_buf(),
            wrapper: None,
        };
        compile(text, &options)
            .map(|output| Self { code: output.code, map: Some(output.map) })
            .map_err(|errors| {
                errors.into_iter().next().map_or_else(
                    || (1, "it does not compile".to_owned()),
                    |error| (error.line, error.message),
                )
            })
    }

    /// Where the span position `line` (1-based), `column` (0-based) of
    /// [`Self::code`] is in the file, in the same terms.
    #[must_use]
    pub fn position(&self, line: usize, column: usize) -> (usize, usize) {
        self.map.as_ref().map_or((line, column), |map| {
            let (line, column) = map.to_source(line, column + 1);
            (line, column.saturating_sub(1))
        })
    }
}

/// Whether `mac` is `rsx!`, by any path.
#[must_use]
pub fn is_rsx(mac: &syn::Macro) -> bool {
    mac.path.segments.last().is_some_and(|segment| segment.ident == "rsx")
}

/// `expr`, parsed when it was kept as the tokens written (as markup keeps
/// every value).
#[must_use]
pub fn parsed(expr: &Expr) -> Option<Expr> {
    match expr {
        Expr::Verbatim(tokens) => syn::parse2(tokens.clone()).ok(),
        other => Some(other.clone()),
    }
}

/// The Rust inside `mac`: the expressions of an `rsx!`, the arguments of a
/// macro that takes expressions, or the statements of one that takes a
/// block. `None` when its body is none of these.
#[must_use]
pub fn macro_body(mac: &syn::Macro) -> Option<Vec<Stmt>> {
    let whole = |expr: Expr| Stmt::Expr(expr, None);
    if is_rsx(mac) {
        let markup = parse_markup(mac.tokens.clone()).ok()?;
        return rust_expressions(&markup.root)
            .into_iter()
            .map(|expr| parsed(expr).map(whole))
            .collect();
    }
    let tokens = || mac.tokens.clone();
    if let Ok(arguments) = Punctuated::<Expr, Token![,]>::parse_terminated.parse2(tokens()) {
        return Some(arguments.into_iter().map(whole).collect());
    }
    // `vec![value; count]` is read as two statements.
    syn::Block::parse_within.parse2(tokens()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> Option<usize> {
        let mac: syn::ExprMacro = syn::parse_str(text).unwrap();
        macro_body(&mac.mac).map(|statements| statements.len())
    }

    #[test]
    fn a_macro_s_rust_is_read_and_what_is_not_rust_is_said() {
        assert_eq!(body("vec![a, b { c: 1 }]"), Some(2));
        assert_eq!(body("vec![0; 4]"), Some(2));
        assert_eq!(body("format!(\"{}\", name = x)"), Some(2));
        assert_eq!(body("rsx! { <Label key=\"k\" text={a.b} /> }"), Some(1));
        assert_eq!(body("odd!(a => b)"), None);
    }
}
