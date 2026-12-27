//! Lowering markup to builder calls — and nothing else.
//!
//! Every element becomes a `Node` constructor call, every attribute the
//! builder method of the same name, every child construct the Rust control
//! flow it reads as. The output introduces no node kind, no runtime type,
//! and no helper beyond `IntoChildren` (which only extends a `Vec<Node>`),
//! which is what makes `PLAN.md` 2.9's "expands to builder calls and nothing
//! else" checkable in the expansion goldens.
//!
//! Generated tokens carry the spans of the markup they came from, so a type
//! error in an attribute's value is reported at that value, and a wrong
//! element or attribute at its name.
//!
//! Two rules hold for every element (L2-F7, L2-F38):
//!
//! - **The expansion's own bindings are hygienic.** `__layout`, `__node`,
//!   `__children` and the rest are `Span::mixed_site()` identifiers, so an
//!   expression in the markup can neither see nor shadow them: a name it
//!   uses is the developer's own.
//! - **Attribute values are evaluated in the order written**, then the
//!   children, then the spreads. Values are evaluated once, into a `match`
//!   on a tuple (whose temporaries live as long as the element's
//!   expression, as they would in a call), before the builder runs.
//!   Closures and literals stay where the builder uses them: evaluating
//!   them has no effect to order, and a closure needs the parameter it is
//!   passed to for its argument types.

use proc_macro2::{Delimiter, Group, Ident, Span, TokenStream, TokenTree};
use quote::{format_ident, quote, quote_spanned};
use syn::{Expr, Lit};

use crate::ast::{
    Attr, AttrValue, Child, Element, ElseBranch, IfChild, Markup, MatchArm, first_component,
};
use crate::table::{AttrKind, Constructor, ElementSpec, nearest, spec};

/// Lowers `markup` to the builder expression it means.
///
/// # Errors
///
/// An unknown element attribute, a missing required attribute, a flag
/// written where a value is needed, children on an element that takes
/// none, or a component element with no context — each spanned to what
/// the developer wrote.
pub fn lower(markup: &Markup) -> syn::Result<TokenStream> {
    let context = markup.context.as_ref();
    if let (None, Some(component)) = (context, first_component(&markup.root)) {
        return Err(syn::Error::new(
            component.open_span,
            "a component element needs the component context: write `rsx! { in context, … }` \
             (a `.rsx` file finds it from the enclosing function's `ComponentContext` parameter)",
        ));
    }
    lower_element(&markup.root, context)
}

// `lower_element` and `lower_child` are the functions a nesting level
// passes through; they keep only small locals and leave the token building
// to helpers that return before the next level starts, so `MAX_DEPTH`
// levels fit a 2 MiB stack in an unoptimized build (L2-F6).
fn lower_element(element: &Element, context: Option<&Expr>) -> syn::Result<TokenStream> {
    let Some(spec) = spec(&element.name_string()) else {
        return lower_component(element, context);
    };
    check_element(element, spec)?;
    let children = if spec.children {
        lower_children(&element.children, context)?
    } else {
        TokenStream::new()
    };
    Ok(assemble_element(element, spec, &children))
}

/// The span an element's errors and constructor point at: its name.
fn name_span(element: &Element) -> Span {
    element.name.segments.last().map_or(element.open_span, |segment| segment.ident.span())
}

/// Unknown attributes (with the nearest known one), missing required ones,
/// and children on a leaf.
#[inline(never)]
fn check_element(element: &Element, spec: &ElementSpec) -> syn::Result<()> {
    let name = element.name_string();
    let span = name_span(element);
    // Unknown attributes, with the nearest known one.
    for attr in &element.attrs {
        let attr_name = attr.name.to_string();
        let Some(attr_spec) = spec.attrs.iter().find(|candidate| candidate.name == attr_name)
        else {
            let suggestion = nearest(&attr_name, spec.attrs.iter().map(|candidate| candidate.name))
                .and_then(|near| spec.attrs.iter().find(|candidate| candidate.name == near))
                .map_or_else(String::new, |near| {
                    format!("; did you mean `{}` ({})?", near.name, near.method)
                });
            return Err(syn::Error::new(
                attr.name.span(),
                format!("`<{name}>` has no attribute `{attr_name}`{suggestion}"),
            ));
        };
        if matches!(attr.value, AttrValue::Flag) && !attr_spec.flag {
            return Err(syn::Error::new(
                attr.name.span(),
                format!("`{attr_name}` needs a value: `{attr_name}=\"…\"` or `{attr_name}={{…}}`"),
            ));
        }
    }
    for required in spec.attrs.iter().filter(|attr| attr.required) {
        if element.attr(required.name).is_none() {
            return Err(syn::Error::new(span, format!("`<{name}>` needs `{}`", required.name)));
        }
    }
    if !spec.children && !element.children.is_empty() {
        return Err(syn::Error::new(
            span,
            format!("`<{name}>` takes no children; its content is an attribute"),
        ));
    }

    Ok(())
}

/// The element's expression, its children already lowered.
#[inline(never)]
fn assemble_element(
    element: &Element,
    spec: &ElementSpec,
    children_tokens: &TokenStream,
) -> TokenStream {
    let span = name_span(element);
    let values = Values::of(&element.attrs);
    let arg = |attr_name: &str| -> TokenStream { values.get(&element.attrs, attr_name) };
    let key = arg("key");
    let layout_name = hygienic("__layout");
    let container_name = hygienic("__container");
    let node = hygienic("__node");

    let mut layout = quote_spanned!(span=> <::rustnative_core::LayoutStyle as ::core::default::Default>::default());
    let mut container = TokenStream::new();
    let style_type = match spec.constructor {
        Constructor::Column => Some(quote_spanned!(span=> ::rustnative_core::ColumnStyle)),
        Constructor::Row => Some(quote_spanned!(span=> ::rustnative_core::RowStyle)),
        _ => None,
    };
    if let Some(style_type) = &style_type {
        container = quote_spanned!(span=> <#style_type as ::core::default::Default>::default());
    }
    let mut modifiers = TokenStream::new();
    for (attr, value) in element.attrs.iter().zip(&values.tokens) {
        let attr_name = attr.name.to_string();
        let Some(attr_spec) = spec.attrs.iter().find(|candidate| candidate.name == attr_name)
        else {
            continue;
        };
        let method = format_ident!("{}", attr_name, span = attr.name.span());
        match attr_spec.kind {
            AttrKind::Key | AttrKind::Argument => {}
            AttrKind::Layout => {
                layout = quote_spanned!(attr.value.span()=> #layout.#method(#value));
            }
            AttrKind::Container => {
                container = quote_spanned!(attr.value.span()=> #container.#method(#value));
            }
            AttrKind::Modifier => modifiers.extend(lower_modifier(attr, &attr_name, value)),
        }
    }

    let construct = match spec.constructor {
        Constructor::Label => {
            let text = arg("text");
            quote_spanned!(span=> ::rustnative_core::Node::label_with_layout(#key, #text, #layout_name))
        }
        Constructor::Button => {
            let text = arg("text");
            quote_spanned!(span=> ::rustnative_core::Node::button_with_layout(#key, #text, #layout_name))
        }
        Constructor::TextInput => {
            let value = arg("value");
            quote_spanned!(span=> ::rustnative_core::Node::text_input_with_layout(#key, #value, #layout_name))
        }
        Constructor::Canvas => {
            let draw_list = arg("draw_list");
            quote_spanned!(span=> ::rustnative_core::Node::canvas(#key, #draw_list, #layout_name))
        }
        Constructor::Surface => {
            quote_spanned!(span=> ::rustnative_core::Node::native_surface(#key, #layout_name))
        }
        Constructor::Foreign => {
            let kind = arg("kind");
            quote_spanned!(span=> ::rustnative_core::Node::foreign(#key, #kind, #layout_name))
        }
        Constructor::TabBar => {
            let labels = arg("labels");
            let selected = arg("selected");
            quote_spanned!(span=> ::rustnative_core::Node::tab_bar(#key, #labels, #selected, #layout_name))
        }
        Constructor::Checkbox => {
            let label = arg("label");
            let checked = arg("checked");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Checkbox { label: ::core::convert::Into::into(#label), checked: #checked }, #layout_name))
        }
        Constructor::Radio => {
            let label = arg("label");
            let selected = arg("selected");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Radio { label: ::core::convert::Into::into(#label), selected: #selected }, #layout_name))
        }
        Constructor::Toggle => {
            let label = arg("label");
            let on = arg("on");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Toggle { label: ::core::convert::Into::into(#label), on: #on }, #layout_name))
        }
        Constructor::Slider => {
            let value = arg("value");
            let min = arg("min");
            let max = arg("max");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Slider { value: #value, min: #min, max: #max }, #layout_name))
        }
        Constructor::Progress => {
            let percent = arg("percent");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Progress { percent: #percent }, #layout_name))
        }
        Constructor::Select => {
            let options = arg("options");
            let selected = arg("selected");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Select { options: ::core::iter::IntoIterator::into_iter(#options).map(::core::convert::Into::into).collect(), selected: #selected }, #layout_name))
        }
        Constructor::ListBox => {
            let items = arg("items");
            let selected = arg("selected");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::ListBox { items: ::core::iter::IntoIterator::into_iter(#items).map(::core::convert::Into::into).collect(), selected: #selected }, #layout_name))
        }
        Constructor::DatePicker => {
            let date = arg("date");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::DatePicker { date: #date }, #layout_name))
        }
        Constructor::Spinner => {
            let value = arg("value");
            let min = arg("min");
            let max = arg("max");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Spinner { value: #value, min: #min, max: #max }, #layout_name))
        }
        Constructor::Separator => {
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Separator, #layout_name))
        }
        Constructor::Link => {
            let text = arg("text");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Link { text: ::core::convert::Into::into(#text) }, #layout_name))
        }
        Constructor::MultilineText => {
            let value = arg("value");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::MultilineText { value: ::core::convert::Into::into(#value) }, #layout_name))
        }
        Constructor::Image => {
            let image = arg("image");
            quote_spanned!(span=> ::rustnative_core::Node::control_with_layout(#key, ::rustnative_core::Control::Image { image: #image }, #layout_name))
        }
        Constructor::Column => quote_spanned!(span=>
            ::rustnative_core::Node::column_with_layout(#key, #children_tokens, #layout_name, #container_name)
        ),
        Constructor::Row => quote_spanned!(span=>
            ::rustnative_core::Node::row_with_layout(#key, #children_tokens, #layout_name, #container_name)
        ),
        Constructor::VirtualList => {
            let list = arg("list");
            quote_spanned!(span=>
                ::rustnative_core::Node::virtual_list_with_layout(#key, #list, #layout_name, #children_tokens)
            )
        }
        Constructor::Grid => {
            let tracks = arg("tracks");
            quote_spanned!(span=> ::rustnative_core::Node::grid(#key, #tracks, #layout_name, #children_tokens))
        }
    };
    let container_binding = if style_type.is_some() {
        quote!(let #container_name = #container;)
    } else {
        TokenStream::new()
    };
    let spreads = element.spreads.iter().map(|spread| {
        let span = syn::spanned::Spanned::span(spread);
        let spread = one_value(spread);
        quote_spanned!(span=> let #node = (#spread)(#node);)
    });
    values.around(quote! {
        {
            let #layout_name = #layout;
            #container_binding
            let #node = #construct;
            #modifiers
            #(#spreads)*
            #node
        }
    })
}

fn lower_modifier(attr: &Attr, name: &str, value: &TokenStream) -> TokenStream {
    let span = attr.value.span();
    let node = hygienic("__node");
    match name {
        "disabled" | "hidden" | "masked" => {
            let method = format_ident!("{}", name, span = attr.name.span());
            let value =
                if matches!(attr.value, AttrValue::Flag) { quote!(true) } else { value.clone() };
            quote_spanned!(span=> let #node = #node.#method(#value);)
        }
        // A class string is compiled where it is written; a computed one
        // could only be checked at run time, so it is refused (2.14).
        "class" => {
            if let AttrValue::Lit(syn::Lit::Str(classes)) = &attr.value {
                quote_spanned!(span=> let #node = #node.with_class(::rustnative_core::classes!(#classes));)
            } else {
                quote_spanned!(span=> ::core::compile_error!(
                    "`class` takes a string literal: a class name is resolved where it is written, so a \
                     computed class would style nothing silently — choose between literal class strings with \
                     `if`, or set typed properties with `style={…}`"
                );)
            }
        }
        "style" => {
            if let AttrValue::Lit(syn::Lit::Str(declarations)) = &attr.value {
                quote_spanned!(span=>
                    let #node = #node.with_declarations(::rustnative_core::styles!(#declarations));
                )
            } else {
                quote_spanned!(span=> let #node = #node.with_style(#value);)
            }
        }
        "transition" => {
            let (property, transition) = (hygienic("__property"), hygienic("__transition"));
            quote_spanned!(span=>
                let #node = {
                    let (#property, #transition) = #value;
                    #node.with_transition(#property, #transition)
                };
            )
        }
        _ => {
            let method = format_ident!("with_{}", name, span = attr.name.span());
            quote_spanned!(span=> let #node = #node.#method(#value);)
        }
    }
}

/// An identifier only the expansion can name (L2-F7).
fn hygienic(name: &str) -> Ident {
    Ident::new(name, Span::mixed_site())
}

/// Each attribute's value as the builder uses it, with the values that are
/// evaluated up front bound in written order (L2-F38).
struct Values {
    /// Per attribute, in the order written: the tokens standing for it.
    tokens: Vec<TokenStream>,
    /// The bound values: a hygienic name and the expression.
    bound: Vec<(Ident, Expr)>,
}

impl Values {
    fn of(attrs: &[Attr]) -> Self {
        let mut bound = Vec::new();
        let tokens = attrs
            .iter()
            .map(|attr| match &attr.value {
                AttrValue::Expr(expr) if evaluated_up_front(expr) => {
                    let span = syn::spanned::Spanned::span(expr);
                    // Hygienic, but located at the value, so a type error
                    // in it is still reported where it was written.
                    let name = Ident::new(
                        &format!("__value{}", bound.len()),
                        Span::mixed_site().located_at(span),
                    );
                    bound.push((name.clone(), expr.clone()));
                    quote!(#name)
                }
                value => value_tokens(value),
            })
            .collect();
        Self { tokens, bound }
    }

    /// The tokens for the attribute named `name`, or nothing.
    fn get(&self, attrs: &[Attr], name: &str) -> TokenStream {
        attrs
            .iter()
            .position(|attr| attr.name == name)
            .map_or_else(TokenStream::new, |index| self.tokens[index].clone())
    }

    /// `body`, run after the bound values are evaluated in written order.
    fn around(&self, body: TokenStream) -> TokenStream {
        if self.bound.is_empty() {
            return body;
        }
        let names = self.bound.iter().map(|(name, _)| name);
        let exprs = self.bound.iter().map(|(_, expr)| one_value(expr));
        quote!(match (#(#exprs,)*) { (#(#names,)*) => #body })
    }
}

/// Whether a value is evaluated before the builder runs: everything but a
/// closure (which takes its argument types from where it is passed) and a
/// literal (whose evaluation does nothing). Values are kept as written
/// (`Expr::Verbatim`, U32 fix round 2), so this reads their first tokens.
fn evaluated_up_front(expr: &Expr) -> bool {
    match expr {
        Expr::Closure(_) | Expr::Lit(_) => false,
        Expr::Unary(unary) => !matches!(&*unary.expr, Expr::Lit(_)),
        Expr::Verbatim(tokens) => {
            let tokens: Vec<TokenTree> = tokens.clone().into_iter().take(3).collect();
            !(is_closure(&tokens) || is_literal(&tokens))
        }
        _ => true,
    }
}

/// Whether tokens starting so begin a closure: `|…|`, `||`, `move |…|`,
/// `async |…|`, `async move |…|`.
fn is_closure(tokens: &[TokenTree]) -> bool {
    let bar = |token: Option<&TokenTree>| matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == '|');
    let word = |token: Option<&TokenTree>, name: &str| matches!(token, Some(TokenTree::Ident(ident)) if ident == name);
    bar(tokens.first())
        || (word(tokens.first(), "move") && bar(tokens.get(1)))
        || (word(tokens.first(), "async") && bar(tokens.get(1)))
        || (word(tokens.first(), "async") && word(tokens.get(1), "move") && bar(tokens.get(2)))
}

/// Whether tokens are a literal alone (`3`, `"x"`, `true`), or one after a
/// unary operator (`-3`, `!true`).
fn is_literal(tokens: &[TokenTree]) -> bool {
    let literal = |token: &TokenTree| match token {
        TokenTree::Literal(_) => true,
        TokenTree::Ident(ident) => ident == "true" || ident == "false",
        _ => false,
    };
    match tokens {
        [only] => literal(only),
        [TokenTree::Punct(op), only] => matches!(op.as_char(), '-' | '!' | '*') && literal(only),
        _ => false,
    }
}

fn value_tokens(value: &AttrValue) -> TokenStream {
    match value {
        AttrValue::Flag => quote!(true),
        AttrValue::Lit(lit) => quote!(#lit),
        AttrValue::Expr(expr) => one_value(expr),
    }
}

/// A braced value as exactly one expression where the expansion splices
/// it (U32 re-review 2, R3). A value is kept as written, so a top-level
/// `,` in it (`{|x| x, secret: 2}`) would split it into two arguments,
/// tuple fields, or props; such a value goes in braces of its own, where
/// that `,` is rustc's error at the very token, while `|a, b| …` and
/// `f::<A, B>()` still mean what they say. The braces take the expansion's
/// hygiene, so rustc does not lint them as unused. (A top-level `;` is
/// refused by the parser.)
fn one_value(expr: &Expr) -> TokenStream {
    let Expr::Verbatim(tokens) = expr else { return quote!(#expr) };
    let comma = tokens
        .clone()
        .into_iter()
        .any(|token| matches!(token, TokenTree::Punct(punct) if punct.as_char() == ','));
    if !comma {
        return tokens.clone();
    }
    let located =
        tokens.clone().into_iter().next().map_or_else(Span::call_site, |first| first.span());
    let mut group = Group::new(Delimiter::Brace, tokens.clone());
    group.set_span(Span::mixed_site().located_at(located));
    TokenTree::Group(group).into()
}

fn lower_children(children: &[Child], context: Option<&Expr>) -> syn::Result<TokenStream> {
    Ok(children_block(&lower_child_list(children, context)?))
}

#[inline(never)]
fn children_block(body: &TokenStream) -> TokenStream {
    let list = hygienic("__children");
    quote! {
        {
            let mut #list: ::std::vec::Vec<::rustnative_core::Node> = ::std::vec::Vec::new();
            #body
            #list
        }
    }
}

fn lower_child_list(children: &[Child], context: Option<&Expr>) -> syn::Result<TokenStream> {
    let mut out = TokenStream::new();
    for child in children {
        out.extend(lower_child(child, context)?);
    }
    Ok(out)
}

fn lower_child(child: &Child, context: Option<&Expr>) -> syn::Result<TokenStream> {
    match child {
        Child::Element(element) => Ok(push_child(&lower_element(element, context)?)),
        Child::Expr(expr) => Ok(extend_children(expr)),
        Child::Fragment(children) => lower_child_list(children, context),
        Child::If(branch) => lower_if(branch, context),
        Child::Match { expr, arms } => lower_match(expr, arms, context),
        Child::For { pat, expr, body } => {
            let body = lower_child_list(body, context)?;
            Ok(for_loop(pat, expr, &body))
        }
    }
}

#[inline(never)]
fn push_child(node: &TokenStream) -> TokenStream {
    let list = hygienic("__children");
    quote!(#list.push(#node);)
}

#[inline(never)]
fn extend_children(expr: &Expr) -> TokenStream {
    let list = hygienic("__children");
    let span = syn::spanned::Spanned::span(expr);
    let expr = one_value(expr);
    quote_spanned!(span=> ::rustnative_core::IntoChildren::extend_into(#expr, &mut #list);)
}

fn lower_match(expr: &Expr, arms: &[MatchArm], context: Option<&Expr>) -> syn::Result<TokenStream> {
    let mut lowered = Vec::new();
    for arm in arms {
        let body = lower_child_list(&arm.body, context)?;
        lowered.push(match_arm(arm, &body));
    }
    Ok(match_expression(expr, &lowered))
}

#[inline(never)]
fn match_arm(arm: &MatchArm, body: &TokenStream) -> TokenStream {
    let pat = &arm.pat;
    let guard = arm.guard.as_ref().map(|guard| quote!(if #guard));
    quote!(#pat #guard => { #body })
}

#[inline(never)]
fn match_expression(expr: &Expr, arms: &[TokenStream]) -> TokenStream {
    quote!(match #expr { #(#arms)* })
}

#[inline(never)]
fn for_loop(pat: &syn::Pat, expr: &Expr, body: &TokenStream) -> TokenStream {
    quote!(for #pat in #expr { #body })
}

fn lower_if(branch: &IfChild, context: Option<&Expr>) -> syn::Result<TokenStream> {
    let then = lower_child_list(&branch.then, context)?;
    let otherwise = match branch.otherwise.as_deref() {
        None => None,
        Some(ElseBranch::If(next)) => Some(lower_if(next, context)?),
        Some(ElseBranch::Block(children)) => {
            Some(else_block(&lower_child_list(children, context)?))
        }
    };
    Ok(if_expression(&branch.cond, &then, otherwise))
}

#[inline(never)]
fn else_block(children: &TokenStream) -> TokenStream {
    quote!({ #children })
}

#[inline(never)]
fn if_expression(cond: &Expr, then: &TokenStream, otherwise: Option<TokenStream>) -> TokenStream {
    let otherwise = otherwise.map(|otherwise| quote!(else #otherwise));
    quote!(if #cond { #then } #otherwise)
}

fn lower_component(element: &Element, context: Option<&Expr>) -> syn::Result<TokenStream> {
    let name = &element.name;
    let span = element.open_span;
    let Some(context) = context else {
        return Err(syn::Error::new(span, "a component element needs the component context"));
    };
    if !element.children.is_empty() {
        return Err(syn::Error::new(
            span,
            format!(
                "component element `<{}>` takes no children; pass them as a prop",
                element.name_string()
            ),
        ));
    }
    if element.attr("key").is_none() {
        return Err(syn::Error::new(
            span,
            format!(
                "`<{}>` needs `key`: a component's key is its identity among its siblings",
                element.name_string()
            ),
        ));
    }
    let values = Values::of(&element.attrs);
    let key = values.get(&element.attrs, "key");
    let props: Vec<(&Attr, &TokenStream)> =
        element.attrs.iter().zip(&values.tokens).filter(|(attr, _)| attr.name != "key").collect();
    let props_name = hygienic("__props");
    let props_value = if props.is_empty() {
        quote_spanned!(span=> ::core::default::Default::default())
    } else {
        let fields = props.iter().map(|(attr, bound)| {
            let field = &attr.name;
            let value = match &attr.value {
                AttrValue::Flag => quote_spanned!(attr.name.span()=> true),
                AttrValue::Lit(Lit::Str(lit)) => {
                    quote_spanned!(lit.span()=> ::core::convert::Into::into(#lit))
                }
                AttrValue::Lit(_) | AttrValue::Expr(_) => (*bound).clone(),
            };
            quote!(#field: #value)
        });
        // Props not written take their default, so an element names only
        // what it changes — which requires the props type to be `Default`,
        // as an element with no props already does.
        // ponytail: `__Props` is a type alias, which `mixed_site` cannot
        // hide (it hides locals only); the only Rust that can see it is a
        // closure or literal written as a prop's value, every other value
        // being evaluated outside this block.
        quote_spanned!(span=> {
            type __Props = <#name as ::rustnative_core::Component>::Props;
            #[allow(clippy::needless_update, reason = "every prop may be written")]
            let #props_name = __Props { #(#fields,)* ..::core::default::Default::default() };
            #props_name
        })
    };
    let node = hygienic("__node");
    let spreads = element.spreads.iter().map(|spread| {
        let span = syn::spanned::Spanned::span(spread);
        let spread = one_value(spread);
        quote_spanned!(span=> let #node = (#spread)(#node);)
    });
    let call_span: Span = span;
    Ok(values.around(quote_spanned! {call_span=>
        {
            let #node = (#context).child_with_props::<#name, _>(
                #key,
                #props_value,
                <#name as ::rustnative_core::Component>::new,
            );
            #(#spreads)*
            #node
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // U32 fix round 2: values are kept as written, and which run up front
    // is read from their first tokens as it was from `syn`'s parse.
    #[test]
    fn closures_and_literals_written_as_values_are_not_evaluated_up_front() {
        for (value, up_front) in [
            ("|x| x", false),
            ("move || 1", false),
            ("async move |x| x", false),
            ("3", false),
            ("-3", false),
            ("true", false),
            ("count", true),
            ("f(1)", true),
            ("-x", true),
            ("(1)", true),
            ("3 + 4", true),
        ] {
            let expr = Expr::Verbatim(value.parse().expect("tokenizes"));
            assert_eq!(evaluated_up_front(&expr), up_front, "{value}");
        }
    }
}
