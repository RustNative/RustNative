//! Text written as a literal where a person will read it
//! (`rustnative i18n lint`, L10-F26).
//!
//! The project's Rust is parsed, markup and macro bodies included, and each
//! place that shows text is asked what it can show: the text argument of a
//! `Node` constructor, a `Control`'s label, an element's `text` or `label`,
//! an accessible name. The answer follows what a value is made of
//! (`String::from`, `.into()`, `format!`, both arms of an `if`, a `const`)
//! and not how it is spelled.
//!
//! What it does not follow: a value that arrives through a local variable,
//! a parameter, a field, or a function of the project's own.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rustnative_markup::ast::{AttrValue, Child, Element, ElseBranch, IfChild};
use rustnative_markup::parse_markup;
use rustnative_markup::table::is_builtin;
use syn::spanned::Spanned as _;
use syn::visit::Visit;
use syn::{Expr, Stmt};

use crate::rust_source::{is_rsx, macro_body, parsed};

/// One literal: where it is shown from, and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    /// The line, 1-based.
    pub line: usize,
    /// The text as written.
    pub text: String,
    /// Whether it is a `format!` template, whose `{…}` are not text.
    template: bool,
}

impl Literal {
    /// Whether there is anything to translate: a letter outside a
    /// template's placeholders.
    fn is_text(&self) -> bool {
        let mut depth = 0_usize;
        self.text.chars().any(|character| {
            match character {
                '{' if self.template => depth += 1,
                '}' if self.template => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && character.is_alphabetic()
        })
    }
}

/// What each constant of the project can show, by its name.
type Constants = BTreeMap<String, Vec<Literal>>;

/// The literals shown by `files` (each a path and its parsed Rust), except
/// those in `allow`.
#[must_use]
pub fn shown_in(files: &[(PathBuf, syn::File)], allow: &[String]) -> Vec<(PathBuf, Literal)> {
    let mut constants = ConstantNames::default();
    for (_, file) in files {
        constants.visit_file(file);
    }
    let mut found = Vec::new();
    for (path, file) in files {
        let mut places = Places { constants: &constants.0, found: Vec::new() };
        places.visit_file(file);
        places.found.retain(|literal| literal.is_text() && !allow.contains(&literal.text));
        places.found.sort_by_key(|literal| literal.line);
        found.extend(places.found.into_iter().map(|literal| (path.clone(), literal)));
    }
    found
}

/// Collects the project's constants.
#[derive(Default)]
struct ConstantNames(Constants);

impl ConstantNames {
    fn add(&mut self, name: &syn::Ident, value: &Expr) {
        let mut shows = Vec::new();
        shown(value, &Constants::new(), &mut shows);
        if !shows.is_empty() {
            self.0.entry(name.to_string()).or_default().extend(shows);
        }
    }
}

impl<'ast> Visit<'ast> for ConstantNames {
    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        self.add(&node.ident, &node.expr);
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        self.add(&node.ident, &node.expr);
    }

    fn visit_impl_item_const(&mut self, node: &'ast syn::ImplItemConst) {
        self.add(&node.ident, &node.expr);
    }
}

/// Adds to `found` every literal the value of `expr` can be made of.
fn shown(expr: &Expr, constants: &Constants, found: &mut Vec<Literal>) {
    match expr {
        Expr::Lit(literal) => {
            if let syn::Lit::Str(text) = &literal.lit {
                let line = text.span().start().line;
                found.push(Literal { line, text: text.value(), template: false });
            }
        }
        Expr::Paren(inner) => shown(&inner.expr, constants, found),
        Expr::Group(inner) => shown(&inner.expr, constants, found),
        Expr::Reference(inner) => shown(&inner.expr, constants, found),
        Expr::Array(array) => shown_all(&array.elems, constants, found),
        Expr::Binary(sum) if matches!(sum.op, syn::BinOp::Add(_)) => {
            shown_all([&*sum.left, &*sum.right], constants, found);
        }
        Expr::MethodCall(call) => {
            let same_text = [
                "to_string",
                "to_owned",
                "into",
                "as_str",
                "as_ref",
                "clone",
                "trim",
                "into_iter",
                "iter",
                "to_vec",
                "join",
                "concat",
                "to_uppercase",
                "to_lowercase",
            ];
            if same_text.iter().any(|method| call.method == method) {
                shown(&call.receiver, constants, found);
            }
        }
        Expr::Call(call) => {
            let wraps = ["from", "into", "Some", "Borrowed", "Owned", "to_string", "to_owned"];
            if last_segment(&call.func).is_some_and(|name| wraps.contains(&name.as_str())) {
                shown_all(&call.args, constants, found);
            }
        }
        Expr::Macro(call) => shown_by_macro(&call.mac, constants, found),
        Expr::If(choice) => {
            shown_by_block(&choice.then_branch, constants, found);
            if let Some((_, otherwise)) = &choice.else_branch {
                shown(otherwise, constants, found);
            }
        }
        Expr::Match(choice) => {
            shown_all(choice.arms.iter().map(|arm| &*arm.body), constants, found);
        }
        Expr::Block(block) => shown_by_block(&block.block, constants, found),
        Expr::Path(path) => {
            let line = path.span().start().line;
            let values = last_segment(expr).and_then(|name| constants.get(&name));
            found.extend(
                values.into_iter().flatten().map(|value| Literal { line, ..value.clone() }),
            );
        }
        Expr::Verbatim(_) => {
            if let Some(expr) = parsed(expr).filter(|expr| !matches!(expr, Expr::Verbatim(_))) {
                shown(&expr, constants, found);
            }
        }
        _ => {}
    }
}

fn shown_all<'a>(
    exprs: impl IntoIterator<Item = &'a Expr>,
    constants: &Constants,
    found: &mut Vec<Literal>,
) {
    for expr in exprs {
        shown(expr, constants, found);
    }
}

fn shown_by_block(block: &syn::Block, constants: &Constants, found: &mut Vec<Literal>) {
    if let Some(Stmt::Expr(value, None)) = block.stmts.last() {
        shown(value, constants, found);
    }
}

fn shown_by_macro(mac: &syn::Macro, constants: &Constants, found: &mut Vec<Literal>) {
    let name = mac.path.segments.last().map(|segment| segment.ident.to_string());
    let template = matches!(name.as_deref(), Some("format" | "format_args"));
    if !template && !matches!(name.as_deref(), Some("concat" | "vec")) {
        return;
    }
    let before = found.len();
    for statement in macro_body(mac).into_iter().flatten() {
        match statement {
            // `format!("{name}", name = value)`
            Stmt::Expr(Expr::Assign(named), _) => shown(&named.right, constants, found),
            Stmt::Expr(expr, _) => shown(&expr, constants, found),
            _ => {}
        }
    }
    if let Some(first) = found.get_mut(before).filter(|_| template) {
        first.template = true;
    }
}

/// The last segment of the path `expr` is, if it is one.
fn last_segment(expr: &Expr) -> Option<String> {
    let Expr::Path(path) = expr else { return None };
    path.path.segments.last().map(|segment| segment.ident.to_string())
}

/// Collects the literals in every place that shows text.
struct Places<'a> {
    constants: &'a Constants,
    found: Vec<Literal>,
}

/// The `Node` constructors whose second argument is shown.
const CONSTRUCTORS: [&str; 14] = [
    "label",
    "label_with_layout",
    "button",
    "button_with_layout",
    "text_input",
    "text_input_with_layout",
    "multiline_text",
    "checkbox",
    "radio",
    "toggle",
    "link",
    "tab_bar",
    "select",
    "list_box",
];

/// Whether an element's attribute (or a `Control`'s field) is shown.
fn is_shown(name: &str, builtin: bool) -> bool {
    matches!(name, "text" | "label" | "labels" | "title" | "placeholder")
        || (builtin && matches!(name, "value" | "options" | "items"))
}

impl Places<'_> {
    fn element(&mut self, element: &Element) {
        let builtin = is_builtin(&element.name_string());
        for attr in element.attrs.iter().filter(|attr| is_shown(&attr.name.to_string(), builtin)) {
            match &attr.value {
                AttrValue::Flag => {}
                AttrValue::Lit(lit) => {
                    let lit = Expr::Lit(syn::ExprLit { attrs: Vec::new(), lit: lit.clone() });
                    shown(&lit, self.constants, &mut self.found);
                }
                AttrValue::Expr(expr) => shown(expr, self.constants, &mut self.found),
            }
        }
        self.children(&element.children);
    }

    fn children(&mut self, children: &[Child]) {
        for child in children {
            match child {
                Child::Element(element) => self.element(element),
                Child::Fragment(children) | Child::For { body: children, .. } => {
                    self.children(children);
                }
                Child::If(choice) => self.choice(choice),
                Child::Match { arms, .. } => {
                    for arm in arms {
                        self.children(&arm.body);
                    }
                }
                // Read with the rest of the Rust inside the markup.
                Child::Expr(_) => {}
            }
        }
    }

    fn choice(&mut self, choice: &IfChild) {
        self.children(&choice.then);
        match choice.otherwise.as_deref() {
            Some(ElseBranch::If(next)) => self.choice(next),
            Some(ElseBranch::Block(children)) => self.children(children),
            None => {}
        }
    }
}

/// Whether the chain of calls `expr` starts at an `AccessibilityInfo`.
fn describes_accessibility(mut expr: &Expr) -> bool {
    while let Expr::MethodCall(call) = expr {
        expr = &call.receiver;
    }
    let Expr::Call(call) = expr else { return false };
    let Expr::Path(path) = &*call.func else { return false };
    path.path.segments.iter().any(|segment| segment.ident == "AccessibilityInfo")
}

impl<'ast> Visit<'ast> for Places<'_> {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        // Nobody reads what a test shows.
        let test = node.attrs.iter().any(|attr| {
            attr.path().is_ident("cfg")
                && attr.parse_args::<syn::Path>().is_ok_and(|path| path.is_ident("test"))
        });
        if !test {
            syn::visit::visit_item_mod(self, node);
        }
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*node.func {
            let names: Vec<String> =
                path.path.segments.iter().rev().take(2).map(|s| s.ident.to_string()).collect();
            if let [constructor, node_type] = names.as_slice() {
                if node_type == "Node" && CONSTRUCTORS.contains(&constructor.as_str()) {
                    if let Some(text) = node.args.iter().nth(1) {
                        shown(text, self.constants, &mut self.found);
                    }
                }
            }
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        if node.path.segments.iter().rev().nth(1).is_some_and(|s| s.ident == "Control") {
            for field in &node.fields {
                if let syn::Member::Named(name) = &field.member {
                    if is_shown(&name.to_string(), true) {
                        shown(&field.expr, self.constants, &mut self.found);
                    }
                }
            }
        }
        syn::visit::visit_expr_struct(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let spoken = ["name", "description", "text_value"];
        if spoken.iter().any(|method| node.method == method)
            && describes_accessibility(&node.receiver)
        {
            if let Some(text) = node.args.first() {
                shown(text, self.constants, &mut self.found);
            }
        }
        syn::visit::visit_expr_method_call(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if is_rsx(node) {
            if let Ok(markup) = parse_markup(node.tokens.clone()) {
                self.element(&markup.root);
            }
        }
        for statement in macro_body(node).into_iter().flatten() {
            // Parsed here, so it does not live as long as the file: read by
            // a visitor of its own.
            let mut inner = Places { constants: self.constants, found: Vec::new() };
            inner.visit_stmt(&statement);
            self.found.append(&mut inner.found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lint(text: &str, allow: &[&str]) -> Vec<(usize, String)> {
        let file = syn::parse_file(text).unwrap();
        let allow: Vec<String> = allow.iter().map(|&text| text.to_owned()).collect();
        shown_in(&[(PathBuf::from("lib.rs"), file)], &allow)
            .into_iter()
            .map(|(_, literal)| (literal.line, literal.text))
            .collect()
    }

    // L10-F26: every form the finding names, and their neighbours.
    #[test]
    fn text_is_found_however_the_value_is_made() {
        for shows in [
            r#"rsx! { <Label key="k" text="Click me" /> }"#,
            r#"rsx! { <Label key="k" text={"Click me"} /> }"#,
            r##"rsx! { <Label key="k" text=r#"Click me"# /> }"##,
            r#"rsx! { <Checkbox key="k" label="Click me" checked={true} /> }"#,
            r#"rsx! { <Radio key="k" label={"Click me"} selected={true} /> }"#,
            r#"rsx! { <Column key="c">if a { <Toggle key="k" label="Click me" on={b} /> }</Column> }"#,
            r#"rsx! { <Column key="c">{ items.map(|i| Node::label(i, "Click me")) }</Column> }"#,
            r#"rsx! { <TabBar key="k" labels={["Click me", other]} selected=1 /> }"#,
            r#"Node::label("k", "Click me")"#,
            r##"Node::label("k", r#"Click me"#)"##,
            r#"Node::label(format!("a,{}", b), "Click me")"#,
            r#"Node::button("k", String::from("Click me"))"#,
            r#"Node::button("k", "Click me".to_owned())"#,
            r#"Node::button("k", if a { "Click me" } else { b })"#,
            r#"Node::toggle("k", match a { _ => "Click me" }, true)"#,
            r#"Node::button("k", TITLE)"#,
            r#"Node::control("k", Control::Link { text: "Click me".into() })"#,
            r#"vec![Node::link("k", "Click me")]"#,
            r#"AccessibilityInfo::new(role).focusable(true).name("Click me")"#,
        ] {
            let text = format!("const TITLE: &str = \"Click me\";\nfn f() {{ {shows}; }}\n");
            assert_eq!(lint(&text, &[]), [(2, "Click me".to_owned())], "{shows}");
            assert!(lint(&text, &["Click me"]).is_empty(), "allowed: {shows}");
        }
        assert_eq!(
            lint("fn f() { Node::label(\"k\", format!(\"Clicked {} times\", n)); }", &[]),
            [(1, "Clicked {} times".to_owned())]
        );
    }

    #[test]
    fn what_nobody_reads_is_not_text() {
        for quiet in [
            r#"Node::label("k", messages::hello())"#,
            r#"Node::label("k", Message::new("hello"))"#,
            r#"Node::label("k", format!("{count}: {}", other))"#,
            r#"Node::label("k", "→")"#,
            r#"Node::foreign("k", "video", layout)"#,
            r#"rsx! { <Label key="click" class="font-bold" text={messages::hello()} /> }"#,
            r#"thread.name("worker")"#,
            r#"// Node::label("k", "Click me")"#,
        ] {
            assert!(lint(&format!("fn f() {{\n{quiet}\n}}\n"), &[]).is_empty(), "{quiet}");
        }
        let test = "#[cfg(test)]\nmod tests {\n fn f() { Node::label(\"k\", \"Click me\"); }\n}\n";
        assert_eq!(lint(test, &[]), Vec::<(usize, String)>::new());
    }
}
