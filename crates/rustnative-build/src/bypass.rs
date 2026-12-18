//! The check that every input, rebuild trigger, and Cargo message in this
//! crate goes through `script`: a read that bypasses it is not traced, so
//! `determinism::every_input_read_is_a_rebuild_trigger` cannot see it go
//! unwatched.
//!
//! Each file is parsed and walked, not searched as text, so a spelling
//! (`use std::{fs}; fs::read(p)`, `use std::fs as f`, `p.exists()`, code
//! below the tests module) cannot slip past a list of substrings. Only
//! `#[cfg(test)]` items are skipped.

use std::collections::BTreeMap;
use std::path::Path;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};

/// Files that may reach the file system, the environment, or Cargo
/// directly, and why.
const FILES_ALLOWED: &[(&str, &str)] = &[(
    "sdk.rs",
    "finding rc.exe inspects the machine, not the project; \
     `resource_compiler` watches RUSTNATIVE_RC_EXE",
)];

/// Methods that ask the file system about a path, on any receiver.
const METHODS: &[&str] = &[
    "exists",
    "try_exists",
    "metadata",
    "symlink_metadata",
    "canonicalize",
    "read_dir",
    "is_file",
    "is_dir",
];

/// Every way `source` reaches the file system, the environment, or Cargo
/// outside `#[cfg(test)]` items.
fn bypasses(source: &str) -> Vec<String> {
    let file = syn::parse_file(source).unwrap_or_else(|error| panic!("does not parse: {error}"));
    let mut walker = Walker { collecting: true, ..Walker::default() };
    walker.visit_file(&file);
    walker.collecting = false;
    walker.visit_file(&file);
    walker.found
}

#[derive(Default)]
struct Walker {
    /// First pass: record `use` aliases (a `use` anywhere in the file
    /// applies to code above it too).
    collecting: bool,
    aliases: BTreeMap<String, Vec<String>>,
    found: Vec<String>,
}

impl Walker {
    /// `path` with its first segment replaced by what a `use` made it.
    fn resolve(&self, path: &[String]) -> Vec<String> {
        match path.split_first() {
            Some((first, rest)) => match self.aliases.get(first) {
                Some(full) => full.iter().chain(rest).cloned().collect(),
                None => path.to_vec(),
            },
            None => Vec::new(),
        }
    }

    fn check(&mut self, path: &[String], what: &str) {
        let full = self.resolve(path);
        let under = |prefix: &[&str]| {
            full.len() >= prefix.len() && full.iter().zip(prefix).all(|(a, b)| a == b)
        };
        let forbidden = under(&["std", "fs"])
            || (under(&["std", "env"]) && full.get(2).is_some_and(|name| name.starts_with("var")))
            || (under(&["std"])
                && full.last().is_some_and(|name| METHODS.contains(&name.as_str())));
        if forbidden {
            self.found.push(format!("{what} {}", full.join("::")));
        }
    }

    fn use_tree(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.use_tree(prefix, &path.tree);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                let name = name.ident.to_string();
                let mut full = prefix.clone();
                if name != "self" {
                    full.push(name);
                }
                self.imported(full.last().cloned(), &full);
            }
            syn::UseTree::Rename(rename) => {
                let mut full = prefix.clone();
                if rename.ident != "self" {
                    full.push(rename.ident.to_string());
                }
                self.imported(Some(rename.rename.to_string()), &full);
            }
            syn::UseTree::Glob(_) => {
                let full = self.resolve(prefix);
                if !self.collecting
                    && (full == ["std"] || full.starts_with(&["std".to_owned(), "env".to_owned()]))
                {
                    self.found.push(format!("use {}::*", full.join("::")));
                }
                self.imported(None, prefix);
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.use_tree(prefix, tree);
                }
            }
        }
    }

    fn imported(&mut self, alias: Option<String>, full: &[String]) {
        if self.collecting {
            if let Some(alias) = alias {
                if alias != "_" {
                    let full = self.resolve(full);
                    self.aliases.insert(alias, full);
                }
            }
        } else {
            self.check(full, "use");
        }
    }
}

/// Whether `attributes` hold `#[cfg(test)]`.
fn test_only(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute.parse_args::<syn::Path>().is_ok_and(|path| path.is_ident("test"))
    })
}

fn item_attributes(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

impl<'ast> Visit<'ast> for Walker {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !test_only(item_attributes(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.use_tree(&mut Vec::new(), &item.tree);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if !self.collecting {
            let segments: Vec<String> =
                path.segments.iter().map(|segment| segment.ident.to_string()).collect();
            self.check(&segments, "path");
        }
        visit::visit_path(self, path);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if !self.collecting && METHODS.contains(&call.method.to_string().as_str()) {
            self.found.push(format!("method .{}()", call.method));
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if !self.collecting && mac.tokens.to_string().contains("cargo:") {
            self.found.push(format!("`cargo:` in {}!", segments(&mac.path)));
        }
        // `println!("{:?}", std::fs::read(p))`: the arguments are code too.
        if let Ok(arguments) =
            mac.parse_body_with(Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated)
        {
            for argument in &arguments {
                self.visit_expr(argument);
            }
        }
        visit::visit_macro(self, mac);
    }
}

fn segments(path: &syn::Path) -> String {
    path.segments.iter().map(|segment| segment.ident.to_string()).collect::<Vec<_>>().join("::")
}

#[test]
fn inputs_triggers_and_outputs_go_through_the_script_module() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // Modules declared `#[cfg(test)]` in lib.rs (this one, `determinism`)
    // are test code throughout, and `script.rs` is the module itself.
    let lib = syn::parse_file(&std::fs::read_to_string(src.join("lib.rs")).expect("lib.rs"))
        .expect("lib.rs parses");
    let mut skipped: Vec<String> = lib
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) if test_only(&module.attrs) => {
                Some(format!("{}.rs", module.ident))
            }
            _ => None,
        })
        .collect();
    skipped.push("script.rs".to_owned());
    skipped.extend(FILES_ALLOWED.iter().map(|(file, _)| (*file).to_owned()));

    let mut found = Vec::new();
    for entry in std::fs::read_dir(&src).expect("src") {
        let path = entry.expect("entry").path();
        let name = path.file_name().expect("name").to_string_lossy().into_owned();
        if path.extension().is_none_or(|extension| extension != "rs") || skipped.contains(&name) {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read");
        found.extend(bypasses(&text).into_iter().map(|bypass| format!("{name}: {bypass}")));
    }
    assert!(found.is_empty(), "outside script.rs:\n{}", found.join("\n"));
}

#[test]
fn every_spelling_of_a_bypass_is_found() {
    let flagged = [
        ("a grouped import", "use std::{fs}; fn f(p: &Path) { let _ = fs::read(p); }"),
        ("an imported type", "use std::{fs::File}; fn f() { let _ = File::open(\"x\"); }"),
        ("a renamed import", "use std::fs as f; fn g() { let _ = f::read(\"x\"); }"),
        ("a renamed std", "use std as s; fn g() { let _ = s::fs::read(\"x\"); }"),
        ("an env read", "use std::env; fn g() { let _ = env::var(\"X\"); }"),
        ("a glob", "use std::env::*; fn g() {}"),
        ("exists", "fn f(p: &Path) -> bool { p.exists() }"),
        ("try_exists", "fn f(p: &Path) -> bool { p.try_exists().is_ok() }"),
        ("metadata", "fn f(p: &Path) -> bool { p.metadata().is_ok() }"),
        ("canonicalize", "fn f(p: &Path) { let _ = p.canonicalize(); }"),
        (
            "a path method called as a function",
            "use std::path::Path; fn f(p: &Path) -> bool { Path::is_file(p) }",
        ),
        ("a macro argument", "fn f() { println!(\"{:?}\", std::fs::read(\"x\")); }"),
        ("a Cargo message", "fn f() { println!(\"cargo:rerun-if-changed=x\"); }"),
        (
            "code below the tests module",
            "#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n\nfn late() { let _ = std::fs::read_to_string(\"x\"); }",
        ),
    ];
    let missed: Vec<&str> = flagged
        .iter()
        .filter(|(_, source)| bypasses(source).is_empty())
        .map(|(what, _)| *what)
        .collect();
    assert!(missed.is_empty(), "not flagged: {missed:?}");
    let clean = [
        "use std::path::{Path, PathBuf}; fn f(p: &Path) -> PathBuf { p.join(\"x\") }",
        "fn f(p: &Path) { let _ = crate::script::read(p); }",
        "#[cfg(test)]\nmod tests {\n    fn t() { let _ = std::fs::read(\"x\"); }\n}",
    ];
    for source in clean {
        assert_eq!(bypasses(source), Vec::<String>::new(), "{source}");
    }
}
