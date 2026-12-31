//! The translator knows a framework type by its name (`ty::FRAMEWORK`), and
//! an application may have another of that name: `use crate::map::Point`.
//! Only rustc knows which one a name is, so the module asks it (web
//! review 3).

use std::collections::BTreeMap;

use proc_macro2::TokenStream;
use quote::quote_spanned;
use syn::spanned::Spanned;
use syn::visit::Visit;

use crate::emit::unraw;
use crate::items::derives;
use crate::ty::{FRAMEWORK, is_own, written};

/// Whether `path` begins with a crate whose names are the framework's.
pub fn is_root(path: &syn::Path) -> bool {
    path.segments.first().is_some_and(|root| {
        root.ident.to_string().starts_with("rustnative")
            || matches!(root.ident.to_string().as_str(), "std" | "core" | "alloc")
    })
}

/// The path of the framework's type called `name`.
pub fn path(name: &str) -> String {
    let module = match name {
        "ServerFnError" => "rustnative_core::server_fn",
        "ParseIntError" | "ParseFloatError" => "std::num",
        "ParseBoolError" => "std::str",
        "CapabilityError" | "Position" | "PermissionState" | "FileData" | "SocketEvent" => {
            "rustnative_web::capability"
        }
        _ => "rustnative_core",
    };
    format!("{module}::{name}")
}

/// For each type of `module` that does not derive `Copy`: an item that
/// compiles if it is not `Copy` by another way (`use std::marker::Copy as K;`
/// with `#[derive(K)]`, or an `impl` outside the module). A copy that the
/// translator does not see would be the same object in the browser.
pub fn moved(module: &syn::ItemMod) -> Vec<TokenStream> {
    let items = module.content.iter().flat_map(|(_, items)| items);
    let types = items.filter_map(|item| match item {
        syn::Item::Struct(item) => Some((&item.ident, &item.attrs)),
        syn::Item::Enum(item) => Some((&item.ident, &item.attrs)),
        _ => None,
    });
    let seen = |attrs: &[syn::Attribute]| derives(attrs).iter().any(|it| it == "Copy");
    let assertion = |(name, _): (&syn::Ident, _)| {
        quote_spanned!(name.span()=>
            const _: () = {
                use ::rustnative_web::client::rt::Moved as _;
                ::rustnative_web::client::rt::Is::<#name>::MOVED
            };
        )
    };
    types.filter(|(_, attrs)| !seen(attrs)).map(assertion).collect()
}

/// For each path in `module` whose type has the name of a framework type and
/// is not the module's own: an item that compiles if it is that type.
pub fn assertions(module: &syn::ItemMod) -> Vec<TokenStream> {
    #[derive(Default)]
    struct Names {
        own: Vec<String>,
        found: BTreeMap<String, syn::Path>,
    }
    impl<'ast> Visit<'ast> for Names {
        fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}

        fn visit_path(&mut self, path: &'ast syn::Path) {
            syn::visit::visit_path(self, path);
            // The type: the first name with a capital, as what stands
            // before it are modules and what follows its variant or method.
            let name = |it: &syn::PathSegment| unraw(&it.ident);
            let is_type = |it: &syn::PathSegment| name(it).starts_with(char::is_uppercase);
            let Some(at) = path.segments.iter().position(is_type) else { return };
            let mut ty = path.clone();
            ty.segments = path.segments.iter().take(at + 1).cloned().collect();
            let Some(last) = ty.segments.last_mut() else { return };
            last.arguments = syn::PathArguments::None;
            let last = unraw(&last.ident);
            let own = is_own(&ty, 0) && self.own.contains(&last);
            if !own && !is_root(&ty) && FRAMEWORK.iter().any(|(name, ..)| *name == last) {
                self.found.entry(written(&ty)).or_insert(ty);
            }
        }
    }
    let mut names = Names::default();
    for item in module.content.iter().flat_map(|(_, items)| items) {
        match item {
            syn::Item::Struct(item) => names.own.push(unraw(&item.ident)),
            syn::Item::Enum(item) => names.own.push(unraw(&item.ident)),
            _ => {}
        }
    }
    names.visit_item_mod(module);
    let assertion = |path: syn::Path| {
        let name = unraw(&path.segments.last()?.ident);
        let framework: syn::Path = syn::parse_str(&format!("::{}", self::path(&name))).ok()?;
        Some(quote_spanned!(path.span()=>
            const _: () = ::rustnative_web::client::rt::framework_type::<#path, #framework>();
        ))
    };
    names.found.into_values().filter_map(assertion).collect()
}
