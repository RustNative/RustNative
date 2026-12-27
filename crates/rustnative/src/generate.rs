//! `rustnative generate` (`PLAN.md` Milestone 43, `C57-1`): a component, a
//! screen wired into the application's routes, or a service — each with
//! its preview and its test, in the syntax the project is written in (a
//! project with `.rsx` files gets markup; otherwise builder calls).
//!
//! What is generated is registered where the project already declares
//! things:
//! - the module in `src/lib.rs` (`pub mod x;`, or `rsx_mod!(pub x);`);
//! - its preview in `previews()`;
//! - a screen's route in `router()`, which the first screen adds.
//!
//! Nothing that exists is overwritten, and a command that fails leaves the
//! project as it was: the files are written together, or not at all.

use std::path::Path;

use clap::Subcommand;

use crate::error::{Error, Result};
use crate::files::{Edits, keep_line_ends, read_if_there};
use crate::project::Project;

/// What to generate.
#[derive(Debug, Subcommand)]
pub enum Generate {
    /// A component, with its preview and a test.
    Component {
        /// Its name, in `PascalCase`.
        name: String,
    },
    /// A screen: a component with a route, wired into `router()`.
    Screen {
        /// Its name, in `PascalCase`.
        name: String,
        /// Its route (`/settings`, `/users/:id`).
        #[arg(long)]
        route: String,
    },
    /// A service: a trait the application asks through, an in-memory
    /// implementation for previews and tests, and a test.
    Service {
        /// Its name, in `PascalCase`.
        name: String,
    },
    /// A server resource (Milestone 49's server application model).
    ServerResource {
        /// Its name, in `PascalCase`.
        name: String,
    },
    /// A feature kit: working, tested accounts, administration, or a
    /// store, on the server application model (Milestone 52).
    Kit {
        /// Which kit.
        #[arg(value_enum)]
        kit: crate::kits::Kit,
    },
}

/// `PascalCase` to `snake_case`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.extend(character.to_lowercase());
        } else {
            out.push(character);
        }
    }
    out
}

/// Names the generated files import, which a type of their own would hide.
const IMPORTED: [&str; 14] = [
    "BTreeMap",
    "Component",
    "Event",
    "HeadlessApp",
    "Mutex",
    "Node",
    "Option",
    "Preview",
    "Query",
    "Send",
    "Size",
    "String",
    "Sync",
    "Window",
];

/// The module `name` is generated into: its `snake_case`.
fn module_of(name: &str) -> Result<String> {
    let mut characters = name.chars();
    let starts = characters.next().is_some_and(char::is_uppercase);
    if !(starts && characters.all(char::is_alphanumeric)) {
        return Err(Error::Usage(format!(
            "`{name}` is not a PascalCase name (`Settings`, `UserList`)"
        )));
    }
    let module = snake(name);
    // `Type` is a name, and `mod type;` is not Rust.
    if let Some(word) =
        [name, module.as_str()].into_iter().find(|word| syn::parse_str::<syn::Ident>(word).is_err())
    {
        return Err(Error::Usage(format!("`{name}` cannot be used: `{word}` is a word of Rust's")));
    }
    if IMPORTED.contains(&name) {
        return Err(Error::Usage(format!(
            "`{name}` cannot be used: the generated code uses a type of that name"
        )));
    }
    Ok(module)
}

/// Checks `route` as the application's router will read it.
fn check_route(route: &str) -> Result<()> {
    if !route.starts_with('/') || route.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err(Error::Usage(format!(
            "{route:?} is not a route: it starts with `/` and has no spaces (`/users/:id`)"
        )));
    }
    rustnative_core::Route::parse(route)
        .map(|_| ())
        .map_err(|error| Error::Usage(format!("{route:?} is not a route: {error}")))
}

/// Whether the project is written in markup: it has `.rsx` files.
fn markup(root: &Path) -> bool {
    fn any_rsx(folder: &Path) -> bool {
        std::fs::read_dir(folder).into_iter().flatten().flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                any_rsx(&path)
            } else {
                path.extension().is_some_and(|extension| extension == "rsx")
            }
        })
    }
    any_rsx(&root.join("src"))
}

fn component(name: &str, key: &str, markup: bool, route: Option<&str>) -> String {
    let route = route.map_or_else(String::new, |route| {
        format!("/// Where the application's router sends to this screen.\npub const ROUTE: &str = {route:?};\n\n")
    });
    let view = if markup {
        format!(
            "    fn view(&self) -> Node {{\n        <Column key=\"{key}\">\n            <Label key=\"{key}-title\" text=\"{name}\" />\n        </Column>\n    }}\n"
        )
    } else {
        format!(
            "    fn view(&self) -> Node {{\n        Node::column(\"{key}\", [Node::label(\"{key}-title\", \"{name}\")])\n    }}\n"
        )
    };
    format!(
        "//! The `{name}` {kind}.

use rustnative_core::{{Component, Event, Node}};

{route}/// {name}.
pub struct {name} {{
    props: (),
}}

impl Component for {name} {{
    type Props = ();
    type Message = ();

    fn new(props: Self::Props) -> Self {{
        Self {{ props }}
    }}

    fn props(&self) -> &Self::Props {{
        &self.props
    }}

    fn set_props(&mut self, props: Self::Props) {{
        self.props = props;
    }}

{view}
    fn update(&mut self, _event: Event) {{}}
}}
",
        kind = if route.is_empty() { "component" } else { "screen" },
    )
}

fn component_test(
    crate_name: &str,
    module: &str,
    name: &str,
    key: &str,
    route: Option<&str>,
) -> String {
    let route_test = route.map_or_else(String::new, |route| {
        format!(
            "
#[test]
fn the_router_sends_its_route_here() {{
    let router = {crate_name}::router().expect(\"the routes parse\");
    assert_eq!(router.resolve({route:?}).map(|(name, _)| name), Some(\"{module}\"));
}}
"
        )
    });
    format!(
        "//! `{name}`: it renders, on the headless backend.

use rustnative_core::{{Component, Size, Window}};
use rustnative_headless::{{HeadlessApp, Query}};
use {crate_name}::{module}::{name};

#[test]
fn it_renders_its_title() {{
    let app = HeadlessApp::launch(Window::new(\"{name}\", Size::new(480, 320)), || {name}::new(()));
    assert!(app.find(&Query::key(\"{key}-title\")).is_ok());
}}
{route_test}"
    )
}

fn service(name: &str) -> String {
    format!(
        "//! The `{name}` service: what the application asks through, so a
//! preview or a test can answer instead of the real thing.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// {name}.
pub trait {name}: Send + Sync {{
    /// The value stored under `key`.
    fn get(&self, key: &str) -> Option<String>;
    /// Stores `value` under `key`.
    fn set(&self, key: &str, value: String);
}}

/// A `{name}` kept in memory — for previews and tests.
#[derive(Debug, Default)]
pub struct InMemory{name} {{
    values: Mutex<BTreeMap<String, String>>,
}}

impl {name} for InMemory{name} {{
    fn get(&self, key: &str) -> Option<String> {{
        self.values.lock().ok()?.get(key).cloned()
    }}

    fn set(&self, key: &str, value: String) {{
        if let Ok(mut values) = self.values.lock() {{
            values.insert(key.to_owned(), value);
        }}
    }}
}}
"
    )
}

fn service_test(crate_name: &str, module: &str, name: &str) -> String {
    format!(
        "//! `{name}`: the in-memory implementation keeps what it is given.

use {crate_name}::{module}::{{InMemory{name}, {name}}};

#[test]
fn it_keeps_what_it_is_given() {{
    let service = InMemory{name}::default();
    assert_eq!(service.get(\"a\"), None);
    service.set(\"a\", \"1\".to_owned());
    assert_eq!(service.get(\"a\").as_deref(), Some(\"1\"));
}}
"
    )
}

fn parse_library(lib: &str) -> Result<syn::File> {
    syn::parse_file(lib)
        .map_err(|error| Error::Usage(format!("src/lib.rs does not parse: {error}")))
}

/// `lib.rs` with `declaration` placed after its last module declaration (or
/// after the imports, or the crate's documentation).
fn declare_module(lib: &str, declaration: &str) -> Result<String> {
    use syn::spanned::Spanned as _;
    let file = parse_library(lib)?;
    let declares = |item: &&syn::Item| match item {
        // An inline module (`mod tests { … }`) is not a declaration.
        syn::Item::Mod(module) => module.content.is_none(),
        syn::Item::Macro(call) => {
            call.mac.path.segments.last().is_some_and(|segment| segment.ident == "rsx_mod")
        }
        _ => false,
    };
    let after = file
        .items
        .iter()
        .rfind(declares)
        .or_else(|| file.items.iter().rfind(|item| matches!(item, syn::Item::Use(_))))
        .map(|item| item.span().end().line)
        .or_else(|| file.attrs.iter().map(|attr| attr.span().end().line).max())
        .unwrap_or(0);
    let mut lines: Vec<&str> = lib.lines().collect();
    lines.insert(after.min(lines.len()), declaration);
    Ok(lines.join("\n") + "\n")
}

/// The function `name` of `file`, as a byte range of its text.
fn function(file: &syn::File, name: &str) -> Option<std::ops::Range<usize>> {
    use syn::spanned::Spanned as _;
    file.items.iter().find_map(|item| match item {
        syn::Item::Fn(function) if function.sig.ident == name => Some(item.span().byte_range()),
        _ => None,
    })
}

/// `lib.rs` with `entry` added to `previews()`'s list; `None` when there is
/// no such function, or it does not return a `vec![…]`.
fn add_preview(lib: &str, entry: &str) -> Option<String> {
    let function = function(&parse_library(lib).ok()?, "previews")?;
    let open = function.start + lib.get(function)?.find("vec![")? + "vec![".len();
    Some(format!("{}\n        {entry},{}", lib.get(..open)?, lib.get(open..)?))
}

/// `lib.rs` with `route` added to `router()`, which is created on first use.
fn add_route(lib: &str, name: &str, route: &str) -> Result<String> {
    const MARKER: &str = "        // rustnative:routes";
    let mut lib = lib.to_owned();
    if !lib.contains(MARKER) {
        if function(&parse_library(&lib)?, "router").is_some() {
            return Err(Error::Usage(format!(
                "src/lib.rs has a `router()` without the line `{}`, which says where a route is \
                 added: put it after the last route. Nothing was written",
                MARKER.trim()
            )));
        }
        lib.push_str(
            "
/// The application's routes: `rustnative generate screen` adds to them.
///
/// # Errors
///
/// A route pattern that does not parse.
pub fn router() -> Result<rustnative_core::navigation::Router, rustnative_core::navigation::RouteError> {
    Ok(rustnative_core::navigation::Router::new())
        // rustnative:routes
}
",
        );
    }
    Ok(lib.replacen(
        MARKER,
        &format!("        .and_then(|router| router.route(\"{name}\", {route:?}))\n{MARKER}"),
        1,
    ))
}

/// Runs `generate` in the project around `here`.
///
/// # Errors
///
/// The name is not usable, a file exists, or the project has no library.
pub fn run(here: &Path, what: &Generate, edits: Edits) -> Result<()> {
    let project = Project::find(here)?;
    let root = &project.root;
    if let Generate::Kit { kit } = what {
        return crate::kits::generate(root, *kit, edits);
    }
    let crate_name = project.config.app.name.replace('-', "_");
    let markup = markup(root);
    let lib_path = root.join("src").join("lib.rs");
    let lib = read_if_there(&lib_path)?.ok_or_else(|| {
        Error::Usage(
            "the project has no src/lib.rs — `rustnative generate` adds to the library the \
             current templates make (the application in src/lib.rs, a thin src/main.rs)"
                .into(),
        )
    })?;
    let (name, route) = match what {
        Generate::Component { name } | Generate::Service { name } => (name, None),
        Generate::Screen { name, route } => (name, Some(route.as_str())),
        Generate::Kit { .. } => unreachable!("kits return above"),
        Generate::ServerResource { .. } => {
            return Err(Error::Usage(
                "`server-resource` generates against the server application model, which this \
                 project does not use: add a server crate first (`PLAN.md` Milestone 49)"
                    .into(),
            ));
        }
    };
    let module = module_of(name)?;
    if let Some(route) = route {
        check_route(route)?;
    }
    let key = module.replace('_', "-");
    let service_wanted = matches!(what, Generate::Service { .. });
    let (file, declaration) = if markup && !service_wanted {
        (format!("{module}.rsx"), format!("rustnative_core::rsx_mod!(pub {module});"))
    } else {
        (format!("{module}.rs"), format!("pub mod {module};"))
    };
    let (source, test) = if service_wanted {
        (service(name), service_test(&crate_name, &module, name))
    } else {
        (
            component(name, &key, markup, route),
            component_test(&crate_name, &module, name, &key, route),
        )
    };
    let mut previewed = true;
    let registered = keep_line_ends(&lib, |lib| {
        let mut lib = lib.to_owned();
        if !service_wanted {
            let preview = format!("Preview::component::<{module}::{name}>(\"{key}\", ())");
            match add_preview(&lib, &preview) {
                Some(with) => lib = with,
                None => previewed = false,
            }
        }
        lib = declare_module(&lib, &declaration)?;
        if let Some(route) = route {
            lib = add_route(&lib, &module, route)?;
        }
        // What was inserted is Rust where it was put.
        parse_library(&lib)?;
        Ok(lib)
    })?;
    let new = [
        (root.join("src").join(file), source),
        (root.join("tests").join(format!("{module}.rs")), test),
    ];
    if edits.write_together(&new, &[(lib_path, registered)])? {
        for (path, _) in &new {
            println!("generate: wrote {}", path.display());
        }
        println!("generate: registered `{module}` in src/lib.rs");
    }
    if !previewed {
        println!(
            "generate: by hand: src/lib.rs has no `previews()` with a `vec![…]`; add \
             `Preview::component::<{module}::{name}>(\"{key}\", ())` where the previews are"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIB: &str = "//! App.\n\nuse rustnative_core::preview::{Preview, PreviewMatrix};\n\npub mod existing;\n\npub fn previews() -> Vec<Preview> {\n    vec![Preview::component::<App>(\"app\", ())]\n}\n";

    #[test]
    fn names_and_registrations_land_where_the_project_declares_things() {
        assert_eq!(snake("UserList"), "user_list");
        assert_eq!(module_of("Settings").unwrap(), "settings");
        // L10-F18 (2): a keyword cannot be a module, nor `Self` a type.
        for refused in ["settings", "Bad Name", "Type", "Match", "Self", "Node", "../Up", ""] {
            assert!(module_of(refused).is_err(), "{refused:?}");
        }

        let lib = declare_module(LIB, "pub mod settings;").unwrap();
        assert!(lib.contains("pub mod existing;\npub mod settings;\n"), "{lib}");
        let lib = add_preview(&lib, "Preview::component::<settings::Settings>(\"settings\", ())")
            .unwrap();
        assert!(lib.contains("vec![\n        Preview::component::<settings::Settings>(\"settings\", ()),Preview::component::<App>"));
        let lib = add_route(&lib, "settings", "/settings").unwrap();
        let lib = add_route(&lib, "user_list", "/users").unwrap();
        assert_eq!(lib.matches("pub fn router()").count(), 1, "created once");
        let settings = lib.find("route(\"settings\"").unwrap();
        assert!(settings < lib.find("route(\"user_list\"").unwrap(), "in the order generated");
    }

    // L10-F18 (2)
    #[test]
    fn a_route_is_checked_and_written_as_a_string() {
        for refused in ["settings", "/a b", "/*rest/x", "/:", "/:id/:id", "/a\nb"] {
            assert!(check_route(refused).is_err(), "{refused:?}");
        }
        let odd = r#"/a"b\c"#;
        check_route(odd).unwrap();
        for text in [
            component("Odd", "odd", false, Some(odd)),
            component_test("app", "odd", "Odd", "odd", Some(odd)),
            add_route(LIB, "odd", odd).unwrap(),
        ] {
            assert!(text.contains(r#""/a\"b\\c""#), "{text}");
            assert!(syn::parse_file(&text).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_declaration_goes_beside_the_others_and_not_into_the_tests() {
        let lib = "//! App.\n\nuse a::{\n    b,\n};\n\nfn f() {}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n}\n";
        let with = declare_module(lib, "pub mod new;").unwrap();
        assert!(with.contains("};\npub mod new;\n"), "{with}");
        assert!(
            declare_module("//! App.\n", "pub mod new;").unwrap().ends_with("App.\npub mod new;\n")
        );
        let own = "pub fn router() {}\n";
        assert!(add_route(own, "a", "/a").is_err(), "a second `router()` would not compile");
        assert!(add_preview("fn other() { vec![1]; }\n", "x").is_none());
    }

    #[test]
    fn a_component_is_written_in_the_project_s_syntax() {
        let builder = component("Settings", "settings", false, None);
        assert!(builder.contains("Node::column(\"settings\""));
        let markup = component("Settings", "settings", true, Some("/settings"));
        assert!(markup.contains("<Column key=\"settings\">"));
        assert!(markup.contains("pub const ROUTE: &str = \"/settings\";"));
    }
}
