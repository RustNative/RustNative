//! Where Rust looks for the file of a `mod name;`.
//!
//! A lowered `.rsx` file is included from the build's output, and Rust would
//! look for its modules there. So the compiler finds the file by Rust's own
//! rules, from the place of the `.rsx` file, and writes its whole path down:
//!
//! - the children of `screen.rsx` are in `screen/`, those of a `mod.rsx`
//!   beside it;
//! - an inline module is a folder more: `mod a { mod b; }` is `screen/a/b.rs`;
//! - a `#[path = "…"]` starts from the folder of the file, and from
//!   `screen/a/` in the inline module `a`. On an inline module it names the
//!   folder itself.

use std::path::{Component, Path, PathBuf};

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};

/// Where the modules declared at one place of a file have theirs.
#[derive(Debug, Clone)]
pub(crate) struct Folder {
    /// Where a `#[path]` starts from.
    path: PathBuf,
    /// The folder in it for the children of a file that is no `mod.rs`. An
    /// inline module is in it, and has none of its own.
    own: Option<String>,
    /// Whether that is the only place: no `cfg_attr` chooses the folder of a
    /// module around this one.
    pub(crate) certain: bool,
}

impl Folder {
    /// That of the file `path` itself.
    pub(crate) fn of(path: &Path) -> Self {
        let own = path.file_stem().and_then(|stem| stem.to_str());
        Self {
            path: path.parent().map_or_else(PathBuf::new, Path::to_path_buf),
            own: own.filter(|stem| !matches!(*stem, "mod" | "lib" | "main")).map(str::to_owned),
            certain: true,
        }
    }

    /// The file that a `#[path]` here names.
    pub(crate) fn file(&self, path: &str) -> PathBuf {
        self.path.join(path)
    }

    /// The file of `mod name;` without a `#[path]`, if there is one, and
    /// whether it is a `.rsx` file.
    pub(crate) fn child(&self, name: &str) -> Option<(PathBuf, bool)> {
        let base = self.children();
        [
            (base.join(format!("{name}.rs")), false),
            (base.join(name).join("mod.rs"), false),
            (base.join(format!("{name}.rsx")), true),
            (base.join(name).join("mod.rsx"), true),
        ]
        .into_iter()
        .find(|(path, _)| path.exists())
    }

    /// That inside the inline module `name`, whose `#[path]`s are `paths`.
    pub(crate) fn inside(&self, name: &str, paths: &[PathAttribute]) -> Self {
        let named = paths.iter().find(|path| path.condition.is_none());
        Self {
            path: named.map_or_else(|| self.children().join(name), |path| self.file(&path.value)),
            own: None,
            certain: self.certain && paths.iter().all(|path| path.condition.is_none()),
        }
    }

    fn children(&self) -> PathBuf {
        self.own.as_ref().map_or_else(|| self.path.clone(), |own| self.path.join(own))
    }
}

/// A `#[path = "…"]` that a person wrote on a module.
#[derive(Debug)]
pub(crate) struct PathAttribute {
    pub(crate) value: String,
    /// The literal.
    pub(crate) span: Span,
    /// The `cfg_attr` around it, as its condition.
    pub(crate) condition: Option<String>,
}

/// The `#[path]`s of the item that starts at `tokens[item]`, in order, as far
/// as the first without a condition: Rust reads no other after it.
pub(crate) fn path_attributes(tokens: &[TokenTree], item: usize) -> Vec<PathAttribute> {
    let mut groups = Vec::new();
    let mut at = item;
    while let Some([TokenTree::Punct(pound), TokenTree::Group(group)]) =
        at.checked_sub(2).and_then(|start| tokens.get(start..at))
    {
        if pound.as_char() != '#' || group.delimiter() != Delimiter::Bracket {
            break;
        }
        groups.push(group);
        at -= 2;
    }
    let mut out = Vec::new();
    for group in groups.into_iter().rev() {
        paths_in(group.stream(), None, &mut out);
    }
    if let Some(last) = out.iter().position(|path| path.condition.is_none()) {
        out.truncate(last + 1);
    }
    out
}

/// Adds the paths of one attribute to `out`, those inside a `cfg_attr` too.
fn paths_in(attribute: TokenStream, condition: Option<&str>, out: &mut Vec<PathAttribute>) {
    let tokens: Vec<TokenTree> = attribute.into_iter().collect();
    match tokens.as_slice() {
        [TokenTree::Ident(name), TokenTree::Punct(equals), TokenTree::Literal(literal)]
            if name == "path" && equals.as_char() == '=' =>
        {
            if let syn::Lit::Str(value) = syn::Lit::new(literal.clone()) {
                out.push(PathAttribute {
                    value: value.value(),
                    span: literal.span(),
                    condition: condition.map(str::to_owned),
                });
            }
        }
        [TokenTree::Ident(name), TokenTree::Group(group)] if name == "cfg_attr" => {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            let mut parts = inner
                .split(|token| matches!(token, TokenTree::Punct(comma) if comma.as_char() == ','))
                .map(|part| part.iter().cloned().collect::<TokenStream>());
            let own = parts.next().unwrap_or_default().to_string();
            let both =
                condition.map_or_else(|| own.clone(), |outer| format!("all({outer}, {own})"));
            for part in parts {
                paths_in(part, Some(&both), out);
            }
        }
        _ => {}
    }
}

/// Where `file` is in `root`, with `/` between the folders; `None` if it is
/// elsewhere.
pub(crate) fn within(file: &Path, root: &Path) -> Option<String> {
    let file = plain(file);
    let inside = file.strip_prefix(plain(root)).ok()?;
    let names = inside.components().map(|component| component.as_os_str().to_string_lossy());
    Some(names.collect::<Vec<_>>().join("/"))
}

/// `path` without `.` and `..`, as far as the text says what they are.
fn plain(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        let above = matches!(out.components().next_back(), Some(Component::Normal(_)));
        match component {
            Component::CurDir => {}
            Component::ParentDir if above => {
                out.pop();
            }
            _ => out.push(component),
        }
    }
    out
}

/// `path` from the root of the file system, as `rustc` takes it: without the
/// `\\?\` that Windows puts before it.
pub(crate) fn absolute(path: PathBuf) -> String {
    let path = path.canonicalize().unwrap_or(path);
    let path = path.to_string_lossy();
    path.strip_prefix(r"\\?\UNC\")
        .map(|share| format!(r"\\{share}"))
        .or_else(|| path.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| path.clone().into_owned())
}
