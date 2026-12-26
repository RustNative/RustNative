//! The API schema (`C35`): an `OpenAPI` 3.1 document derived from the
//! routes and the server functions' types, served at `/openapi.json`;
//! a contract check that fails when a published version breaks; and a
//! TypeScript client generated from the document.

use std::fmt::Write as _;

use rustnative_core::api_schema::ApiSchema;
use rustnative_core::server_fn::ServerFn;
use serde_json::{Map, Value, json};

/// One described operation.
#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    /// Its path (`OpenAPI` form, `{id}`).
    pub path: String,
    /// Its method, lower case.
    pub method: String,
    /// Its operation id (a server function's path, dotted).
    pub id: String,
    /// The request body's schema.
    pub request: Option<Value>,
    /// The success response's schema.
    pub response: Value,
}

impl Operation {
    /// A server function's operation.
    #[must_use]
    pub fn function<F: ServerFn>(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            method: "post".into(),
            id: F::PATH.replace('/', "."),
            request: Some(F::Input::schema()),
            response: F::Output::schema(),
        }
    }
}

/// An `OpenAPI` path from a route pattern: `:id` becomes `{id}`.
fn openapi_path(pattern: &str) -> (String, Vec<String>) {
    let mut names = Vec::new();
    let path = pattern
        .split('/')
        .map(|segment| {
            if let Some(name) = segment.strip_prefix(':').or_else(|| segment.strip_prefix('*')) {
                names.push(name.to_owned());
                format!("{{{name}}}")
            } else {
                segment.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    (path, names)
}

/// The document for `routes` and `operations`.
#[must_use]
pub fn document(
    title: &str,
    version: &str,
    routes: &[crate::RouteInfo],
    operations: &[Operation],
) -> Value {
    let mut paths = Map::new();
    for route in routes {
        let (path, parameters) = openapi_path(&route.pattern);
        let entry = paths.entry(path.clone()).or_insert_with(|| json!({}));
        for method in &route.methods {
            let method = method.as_str().to_lowercase();
            let described = operations
                .iter()
                .find(|operation| operation.path == route.pattern && operation.method == method);
            let mut operation = json!({
                "parameters": parameters.iter().map(|name| json!({ "name": name, "in": "path", "required": true, "schema": { "type": "string" } })).collect::<Vec<_>>(),
                "responses": { "200": { "description": "OK" } },
                "x-access": route.access,
            });
            if route.access != "public" {
                operation["security"] = json!([{ "session": [] }, { "bearer": [] }]);
            }
            if let Some(described) = described {
                operation["operationId"] = json!(described.id);
                if let Some(request) = &described.request {
                    operation["requestBody"] = json!({ "required": true, "content": { "application/json": { "schema": request } } });
                }
                operation["responses"]["200"]["content"] =
                    json!({ "application/json": { "schema": described.response } });
            }
            entry[method.as_str()] = operation;
        }
    }
    json!({
        "openapi": "3.1.0",
        "info": { "title": title, "version": version },
        "paths": paths,
        "components": { "securitySchemes": {
            "session": { "type": "apiKey", "in": "cookie", "name": crate::auth::session::COOKIE },
            "bearer": { "type": "http", "scheme": "bearer" },
        } },
    })
}

fn required(schema: &Value) -> Vec<String> {
    schema["required"].as_array().map_or_else(Vec::new, |names| {
        names.iter().filter_map(|name| name.as_str().map(str::to_owned)).collect()
    })
}

fn properties(schema: &Value) -> Map<String, Value> {
    schema["properties"].as_object().cloned().unwrap_or_default()
}

/// The schemas a value may match: `schema`, or its alternatives (`anyOf`,
/// `oneOf`, a list of types), each with what `schema` says beside them.
fn alternatives(schema: &Value) -> Vec<Value> {
    let Some(object) = schema.as_object() else { return vec![schema.clone()] };
    let Some((key, options)) = ["anyOf", "oneOf", "type"]
        .iter()
        .find_map(|key| Some((*key, object.get(*key)?.as_array()?)))
    else {
        return vec![schema.clone()];
    };
    let mut beside = object.clone();
    beside.remove(key);
    let with = |option: &Value| {
        let option = if key == "type" { json!({ "type": option }) } else { option.clone() };
        let Value::Object(mut option) = option else { return option };
        for (key, value) in &beside {
            match option.get(key) {
                Some(own) if own != value && !ANNOTATIONS.contains(&key.as_str()) => {
                    // Both hold: no keyword that is understood says that.
                    option.insert(format!("{key} beside"), value.clone());
                }
                Some(_) => {}
                None => {
                    option.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(option)
    };
    options.iter().flat_map(|option| alternatives(&with(option))).collect()
}

/// The keywords that say nothing about which values fit.
const ANNOTATIONS: [&str; 6] =
    ["title", "description", "examples", "example", "deprecated", "$comment"];

/// The keywords [`compare_one`] compares by what they mean. Any other that
/// differs is a break.
const UNDERSTOOD: [&str; 8] = [
    "type",
    "enum",
    "const",
    "items",
    "prefixItems",
    "properties",
    "required",
    "additionalProperties",
];

/// The values `schema` lists, if it lists them.
fn listed(schema: &Value) -> Option<Vec<&Value>> {
    let object = schema.as_object()?;
    match object.get("const") {
        Some(value) => Some(vec![value]),
        None => Some(object.get("enum")?.as_array()?.iter().collect()),
    }
}

/// The schema of the item at `index`.
fn item(schema: &Value, index: usize) -> &Value {
    schema["prefixItems"].get(index).unwrap_or(&schema["items"])
}

/// Which way a schema's values travel: what breaks a client differs.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// The client sends them: the server must still take all it took.
    Request,
    /// The client reads them: the server may send nothing new.
    Response,
}

impl Way {
    const fn name(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Response => "response",
        }
    }
}

/// Whether the types of `inner`, one alternative, fit `outer`'s.
fn same_kind(inner: &Value, outer: &Value) -> bool {
    let (inner, outer) = (&inner["type"], &outer["type"]);
    // No type is any value. An integer is a number.
    outer.is_null() || inner == outer || (inner == "integer" && outer == "number")
}

/// Collects, in `breaks`, what of `new` breaks a client written against
/// `old`; `at` is the field they are, dotted, empty at the top. No schema
/// (`null`) and `true` are any value, `false` is none.
fn compare(old: &Value, new: &Value, way: Way, at: &str, breaks: &mut Vec<String>) {
    let name = way.name();
    // Every value the one side may produce, the other must take.
    let (from, to) = match way {
        Way::Request => (old, new),
        Way::Response => (new, old),
    };
    if from == to || *from == false {
        return;
    }
    if *to == false {
        breaks.push(format!("{name} field `{at}` no longer has one type"));
        return;
    }
    let targets = alternatives(to);
    for source in &alternatives(from) {
        let mut fits = targets.iter().filter(|target| same_kind(source, target)).peekable();
        if fits.peek().is_none() {
            breaks.push(if at.is_empty() {
                format!("the {name} changed type")
            } else {
                format!("{name} field `{at}` changed type")
            });
            return;
        }
        // Of several that fit (two objects), one that breaks nothing will
        // do; when each breaks something, the first says what.
        let mut first = None;
        for target in fits {
            let (old, new) = match way {
                Way::Request => (source, target),
                Way::Response => (target, source),
            };
            let mut found = Vec::new();
            compare_one(old, new, way, at, &mut found);
            let clean = found.is_empty();
            first.get_or_insert(found);
            if clean {
                first = None;
                break;
            }
        }
        breaks.extend(first.into_iter().flatten());
    }
}

/// [`compare`], for two schemas that are not alternatives and whose types
/// fit: every keyword of either.
fn compare_one(old: &Value, new: &Value, way: Way, at: &str, breaks: &mut Vec<String>) {
    let name = way.name();
    let (from, to) = match way {
        Way::Request => (old, new),
        Way::Response => (new, old),
    };
    let place = if at.is_empty() { format!("the {name}") } else { format!("{name} field `{at}`") };
    if let Some(taken) = listed(to) {
        if listed(from).is_none_or(|sent| sent.iter().any(|value| !taken.contains(value))) {
            breaks.push(format!("{place} changed its values"));
        }
    }
    let keywords = |schema: &Value| {
        let keys = schema.as_object().into_iter().flat_map(Map::keys);
        keys.cloned().collect::<std::collections::BTreeSet<_>>()
    };
    for key in keywords(old).union(&keywords(new)) {
        let known = UNDERSTOOD.iter().chain(&ANNOTATIONS).any(|known| known == key);
        if !known && old[key] != new[key] {
            breaks.push(format!("{place} changed its `{key}`"));
        }
    }
    let first = |schema: &Value| schema["prefixItems"].as_array().map_or(0, Vec::len);
    for index in 0..first(old).max(first(new)) {
        compare(item(old, index), item(new, index), way, &format!("{at}[{index}]"), breaks);
    }
    compare(&old["items"], &new["items"], way, &format!("{at}[]"), breaks);
    compare_fields(old, new, way, at, breaks);
}

/// [`compare_one`], for the fields of two objects.
fn compare_fields(old: &Value, new: &Value, way: Way, at: &str, breaks: &mut Vec<String>) {
    let name = way.name();
    let field =
        |field: &str| if at.is_empty() { field.to_owned() } else { format!("{at}.{field}") };
    let (was_required, now_required) = (required(old), required(new));
    let (old_fields, new_fields) = (properties(old), properties(new));
    // Of the fields that have no name: the values of a map.
    let (old_others, new_others) = (&old["additionalProperties"], &new["additionalProperties"]);
    match way {
        Way::Request => {
            for one in now_required.iter().filter(|one| !was_required.contains(one)) {
                breaks.push(format!("request field `{}` is now required", field(one)));
            }
        }
        Way::Response => {
            // One that may be missing now is one the client cannot count on.
            for one in was_required.iter().filter(|one| !now_required.contains(one)) {
                if new_fields.contains_key(one) {
                    breaks.push(format!("response field `{}` is now optional", field(one)));
                }
            }
        }
    }
    for (one, schema) in &old_fields {
        match new_fields.get(one) {
            Some(now) => compare(schema, now, way, &field(one), breaks),
            // A request field the server no longer knows breaks only a
            // server that refuses unknown ones, or takes them of one type.
            None if way == Way::Response || *new_others == false => {
                breaks.push(format!("{name} field `{}` was removed", field(one)));
            }
            None => compare(schema, new_others, way, &field(one), breaks),
        }
    }
    if old_others.is_object() {
        for (one, schema) in new_fields.iter().filter(|(one, _)| !old_fields.contains_key(*one)) {
            compare(old_others, schema, way, &field(one), breaks);
        }
    }
    // An answer may have fields its client does not know, unless the client
    // reads every one of them.
    if way == Way::Request || old_others.is_object() {
        compare(old_others, new_others, way, &field("*"), breaks);
    }
}

/// What in `current` breaks a client written against `published`:
/// operations removed, or no longer open to the same callers; and at any
/// depth, request fields newly required, removed, or taking less, and
/// response fields removed, newly optional, or of a new type or value.
/// Empty when `current` is compatible.
///
/// Compared by meaning: `type`, `enum`, `const`, `items`, `prefixItems`,
/// `properties`, `required`, `additionalProperties`, `anyOf`, and `oneOf`
/// (read as `anyOf`). Titles and descriptions are not compared. Any other
/// keyword that differs, in either direction, is reported. A `$ref` is not
/// followed: [`document`] writes none.
///
/// Migration, 2026-12 (`L9-F25`): nested fields, array items, map values,
/// listed values, alternatives, request types, and who may call are compared
/// too, so a check that passed may now name a break it missed.
#[must_use]
pub fn breaking_changes(published: &Value, current: &Value) -> Vec<String> {
    let mut breaks = Vec::new();
    let Some(paths) = published["paths"].as_object() else { return breaks };
    for (path, methods) in paths {
        let Some(methods) = methods.as_object() else { continue };
        for (method, old) in methods {
            let new = &current["paths"][path][method];
            let method = method.to_uppercase();
            if new.is_null() {
                breaks.push(format!("{method} {path} was removed"));
                continue;
            }
            let json = |body: &Value| body["content"]["application/json"]["schema"].clone();
            let mut found = Vec::new();
            let (was, is) = (&old["x-access"], &new["x-access"]);
            if is != was && !is.is_null() && is != "public" {
                let said = |access: &Value| access.as_str().unwrap_or("not said").to_owned();
                let (was, is) = (said(was), said(is));
                found.push(format!("who may call it changed from {was} to {is}"));
            }
            let (sent, taken) = (json(&old["requestBody"]), json(&new["requestBody"]));
            if sent.is_null() && !taken.is_null() {
                found.push("a request body is now required".to_owned());
            } else if !taken.is_null() {
                compare(&sent, &taken, Way::Request, "", &mut found);
            }
            let old_answer = json(&old["responses"]["200"]);
            let new_answer = json(&new["responses"]["200"]);
            if !old_answer.is_null() {
                compare(&old_answer, &new_answer, Way::Response, "", &mut found);
            }
            breaks.extend(found.into_iter().map(|what| format!("{method} {path}: {what}")));
        }
    }
    breaks
}

/// `name` as a TypeScript property name.
fn typescript_property(name: &str) -> String {
    let mut characters = name.chars();
    let plain = characters.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if plain { name.to_owned() } else { typescript_string(name) }
}

/// `text` as a TypeScript string literal, which JSON's is.
fn typescript_string(text: &str) -> String {
    Value::from(text).to_string()
}

/// The names a declaration may not take: TypeScript's reserved words and
/// own types, and what a generated client itself uses.
const TAKEN: [&str; 75] = [
    "Array",
    "Error",
    "JSON",
    "Promise",
    "Record",
    "any",
    "arguments",
    "as",
    "async",
    "await",
    "base",
    "bigint",
    "boolean",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "fetch",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "module",
    "namespace",
    "never",
    "new",
    "null",
    "number",
    "object",
    "of",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "set",
    "static",
    "string",
    "super",
    "switch",
    "symbol",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "unknown",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// `name` as a TypeScript identifier that means nothing else.
fn typescript_name(name: &str) -> String {
    let kept = |c: char| c.is_alphabetic() || c.is_ascii_digit() || matches!(c, '_' | '$');
    let name: String = name.chars().map(|c| if kept(c) { c } else { '_' }).collect();
    let first_fits = name.chars().next().is_some_and(|first| !first.is_ascii_digit());
    let taken = TAKEN.contains(&name.as_str());
    if first_fits && !taken { name } else { format!("_{name}") }
}

/// The interfaces declared so far, each with its name: a name is one
/// shape's, for TypeScript merges two declarations of it into one.
type Declarations = Vec<(String, String)>;

fn typescript_type(schema: &Value, declarations: &mut Declarations) -> String {
    if let Some(options) = schema["anyOf"].as_array() {
        return options
            .iter()
            .map(|option| typescript_type(option, declarations))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    match schema["type"].as_str() {
        Some("string") => "string".into(),
        Some("integer" | "number") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("null") => "null".into(),
        Some("array") => format!("Array<{}>", typescript_type(&schema["items"], declarations)),
        Some("object") => {
            let title = typescript_name(schema["title"].as_str().unwrap_or("Object"));
            let needed = required(schema);
            let mut body = String::new();
            for (field, field_schema) in properties(schema) {
                let optional = if needed.contains(&field) { "" } else { "?" };
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "formatting into a `String` cannot fail"
                )]
                let _ = writeln!(
                    body,
                    "  {}{optional}: {};",
                    typescript_property(&field),
                    typescript_type(&field_schema, declarations)
                );
            }
            // `Note`, and `Note2` for another shape of that title.
            let mut count = 1;
            loop {
                let name = if count == 1 { title.clone() } else { format!("{title}{count}") };
                match declarations.iter().find(|(declared, _)| *declared == name) {
                    None => declarations.push((name.clone(), body)),
                    Some((_, declared)) if *declared == body => {}
                    Some(_) => {
                        count += 1;
                        continue;
                    }
                }
                return name;
            }
        }
        _ => "unknown".into(),
    }
}

/// A TypeScript client for the document's operations with ids: one
/// `async` function per server function, typed by its schemas. A name that
/// means something else in TypeScript gets a `_` before it, and one that is
/// taken a number after it. A function throws for an error status, an `Error`
/// with the `response`: a caller that sends its own `Idempotency-Key` reads
/// `x-rn-first-status` there ([`crate::deferred`]).
#[must_use]
pub fn typescript_client(document: &Value) -> String {
    let mut declarations = Vec::new();
    let mut functions = String::new();
    let mut names = std::collections::HashSet::new();
    for (path, methods) in document["paths"].as_object().into_iter().flatten() {
        for (method, operation) in methods.as_object().into_iter().flatten() {
            let Some(id) = operation["operationId"].as_str() else { continue };
            let name = id
                .split('.')
                .enumerate()
                .map(|(index, part)| {
                    let mut characters = part.chars();
                    match characters.next() {
                        Some(first) if index > 0 => {
                            first.to_uppercase().chain(characters).collect()
                        }
                        _ => part.to_owned(),
                    }
                })
                .collect::<String>();
            // `a-b` and `a_b` are one name.
            let name = typescript_name(&name);
            let mut one = name.clone();
            let mut count = 1;
            while !names.insert(one.clone()) {
                count += 1;
                one = format!("{name}{count}");
            }
            let name = one;
            let input = typescript_type(
                &operation["requestBody"]["content"]["application/json"]["schema"],
                &mut declarations,
            );
            let output = typescript_type(
                &operation["responses"]["200"]["content"]["application/json"]["schema"],
                &mut declarations,
            );
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(
                functions,
                "export async function {name}(base: string, input: {input}, headers: Record<string, string> = {{}}): Promise<{output}> {{\n  \
                 const response = await fetch(base + {}, {{ method: \"{}\", headers: {{ \"content-type\": \"application/json\", accept: \"application/json\", ...headers }}, body: JSON.stringify(input) }});\n  \
                 if (!response.ok) throw Object.assign(new Error((await response.json().catch(() => null))?.error ?? response.statusText), {{ response }});\n  \
                 return await response.json();\n}}\n\n",
                typescript_string(path),
                method.to_uppercase()
            );
        }
    }
    let declarations: Vec<String> = declarations
        .iter()
        .map(|(name, body)| format!("export interface {name} {{\n{body}}}\n"))
        .collect();
    format!(
        "// Generated from the server's OpenAPI document; do not edit.\n\n{}\n{functions}",
        declarations.join("\n")
    )
}
