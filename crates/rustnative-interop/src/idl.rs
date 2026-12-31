//! The interface description (`.ril`): one typed description of a
//! library's surface, with ownership and threading annotated, from which
//! every host language's binding is generated (`PLAN.md` Milestone 40,
//! concept `C66`).
//!
//! ```text
//! /// A counter a host application drives.
//! format 1;
//! library counter;
//!
//! service Counter [thread = owner] {
//!     new(start: u32);
//!     fn increment(&mut self) -> u32;
//!     fn value(&self) -> u32 [thread = any];
//!     fn name(&self) -> string;
//!     fn rename(&mut self, name: string);
//!     event changed(value: u32);
//! }
//! ```
//!
//! - **format**: the version of this grammar, 1; a description without the
//!   line is in format 1, and one of another is refused by its number;
//! - **types**: `bool`, `i32`, `u32`, `i64`, `u64`, `f64`, `string` (UTF-8);
//! - **ownership**: a service instance is owned by the host through an
//!   opaque handle it frees; a `string` argument is borrowed for the call;
//!   a returned `string` is owned by the caller, who frees it with the
//!   library's `string_free`;
//! - **threading**: `[thread = owner]` (the default) — callable only on the
//!   thread that created the instance, checked on every call;
//!   `[thread = any]` — callable from any thread (the instance is
//!   serialized by the handle table: a call waits while another thread is
//!   in one); `free` may be called from any thread;
//! - **events**: callbacks the host registers (and unregisters), invoked
//!   on the thread that raised them as soon as the call that raised them
//!   returns, so a handler may call back into the instance;
//! - **names**: every name must compile in every generated language. The
//!   generators keep a name from meaning anything else — a parameter is
//!   spelled `rn_arg_<name>` in C and Rust and `@<name>` in C#, and the
//!   generated code names every type it uses by its full path — so what is
//!   refused is only what no spelling can save: the keywords of C, C++, C#,
//!   and Rust, the `rn_` prefix (the generated code's own), the types the
//!   C# binding declares beside each service, two names the bindings
//!   would spell alike ([`check_names`]), and a library name that is not
//!   lower-case letters and digits (it begins every C name, `rn_<library>_`,
//!   and must keep two libraries' names apart) or is a Windows device name
//!   (`con`, `nul`, `com1`…: Windows cannot load a DLL of that name);
//! - **documentation**: `///` text is escaped for each language's
//!   comments; a control character, a line or paragraph separator, or a
//!   bidirectional-text control in it is refused (C# ends a comment at
//!   U+0085, U+2028, or U+2029, and Rust refuses a bare CR or a bidi
//!   control in one), so no documentation can become code (L5-F24).

use std::fmt;

/// A parse error, with its 1-based line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlError {
    /// What is wrong.
    pub message: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub column: usize,
}

impl fmt::Display for IdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for IdlError {}

/// A value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Type {
    /// `bool`.
    Bool,
    /// `i32`.
    I32,
    /// `u32`.
    U32,
    /// `i64`.
    I64,
    /// `u64`.
    U64,
    /// `f64`.
    F64,
    /// `string`: UTF-8.
    String,
}

impl Type {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "bool" => Self::Bool,
            "i32" => Self::I32,
            "u32" => Self::U32,
            "i64" => Self::I64,
            "u64" => Self::U64,
            "f64" => Self::F64,
            "string" => Self::String,
            _ => return None,
        })
    }

    /// Its IDL spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::I32 => "i32",
            Self::U32 => "u32",
            Self::I64 => "i64",
            Self::U64 => "u64",
            Self::F64 => "f64",
            Self::String => "string",
        }
    }
}

/// Which threads may call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Threading {
    /// Only the thread that created the instance.
    #[default]
    Owner,
    /// Any thread.
    Any,
}

/// A named, typed parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    /// Its name.
    pub name: String,
    /// Its type.
    pub ty: Type,
}

/// How a method receives the instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Receiver {
    /// `&self`.
    Shared,
    /// `&mut self`.
    Exclusive,
}

/// A method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    /// Its name.
    pub name: String,
    /// Its receiver.
    pub receiver: Receiver,
    /// Its parameters.
    pub params: Vec<Param>,
    /// Its return type, if any.
    pub returns: Option<Type>,
    /// Which threads may call it.
    pub threading: Threading,
    /// Its documentation.
    pub doc: Vec<String>,
}

/// An event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Its name.
    pub name: String,
    /// What it carries.
    pub params: Vec<Param>,
    /// Its documentation.
    pub doc: Vec<String>,
}

/// A service: a type the host creates, calls, and frees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Its name.
    pub name: String,
    /// Its default threading.
    pub threading: Threading,
    /// The constructor's parameters.
    pub constructor: Vec<Param>,
    /// Its methods.
    pub methods: Vec<Method>,
    /// Its events.
    pub events: Vec<Event>,
    /// Its documentation.
    pub doc: Vec<String>,
}

/// A whole description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idl {
    /// The library's name: the prefix of every C symbol.
    pub library: String,
    /// Its services.
    pub services: Vec<Service>,
}

/// The version of the grammar [`parse_idl`] reads (`format 1;`).
const FORMAT: u32 = 1;

/// Parses a description.
///
/// # Errors
///
/// It is in another format; or the first thing that is not the grammar, at its position.
pub fn parse_idl(source: &str) -> Result<Idl, IdlError> {
    Parser::new(source).idl()
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Punct(char),
    Arrow,
    Doc(String),
    /// Documentation holding a character no generated comment can: why.
    Refused(String),
}

struct Parser {
    tokens: Vec<(Token, usize, usize)>,
    position: usize,
    end: (usize, usize),
}

fn is_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The keywords of every language a binding is generated in — C (to C23),
/// C++ (the header is `extern "C"` for it too), C#, and Rust (with its
/// reserved words) — and `stdint.h`'s types (L5-F19): one word per line of
/// `keywords.txt`, which is data rather than code.
const KEYWORDS: &str = include_str!("keywords.txt");

/// Whether `name` is one of [`KEYWORDS`].
fn is_keyword(name: &str) -> bool {
    KEYWORDS.lines().any(|line| !line.starts_with('#') && line.trim() == name)
}

/// The types the C# binding declares in each service's namespace (it
/// names every other type by its full `global::` path).
const CSHARP_TYPES: &[&str] = &["InteropException", "Native", "Subscription"];

/// Whether `c` may not appear in documentation: a control character (C#
/// ends a comment at U+0085, Rust refuses a bare CR), a line or paragraph
/// separator (C# ends a comment at either), or a bidirectional-text control
/// (Rust's `text_direction_codepoint_in_comment` refuses one) — L5-F24.
fn refused_in_documentation(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// What a declared name is, for [`reserved`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Declared {
    Library,
    Service,
    Method,
    Event,
    Param,
}

/// Whether `name` (lower case) is a Windows device name: `con`, `prn`,
/// `aux`, `nul`, `com1`…`com9`, `lpt1`…`lpt9`.
fn is_windows_device(name: &str) -> bool {
    matches!(name, "con" | "prn" | "aux" | "nul")
        || (name.len() == 4
            && (name.starts_with("com") || name.starts_with("lpt"))
            && name.ends_with(|c: char| ('1'..='9').contains(&c)))
}

/// Why `name`, declared as `kind`, cannot be used, if it cannot.
fn reserved(name: &str, kind: Declared) -> Option<String> {
    let keyword = is_keyword;
    if keyword(name) || (kind == Declared::Service && keyword(&name.to_ascii_lowercase())) {
        return Some(format!("`{name}` is a keyword in a language a binding is generated in"));
    }
    // The library begins every C name (`rn_<library>_…`): without `_` it
    // ends at the next `_`, so two libraries' exports never meet, nor the
    // framework's own (`rn_init`, `rn_kv_get`, at most three parts against
    // the four of `rn_<library>_last_error`); lower case keeps two
    // libraries from sharing `RN_<LIBRARY>_` macros, a C# namespace, or a
    // file name where case is ignored (RR1-1).
    if kind == Declared::Library
        && !(name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
    {
        return Some(format!(
            "`{name}`: a library name is lower-case letters and digits, starting with a letter"
        ));
    }
    // Windows reserves its device names in every directory, with any
    // extension: it cannot create or load `con.dll`, and the C# binding
    // loads `DllImport("<library>")`.
    if kind == Declared::Library && is_windows_device(name) {
        return Some(format!(
            "`{name}` is a Windows device name: Windows cannot create or load a library \
             called `{name}.dll`, which the C# binding loads"
        ));
    }
    if kind == Declared::Service && CSHARP_TYPES.contains(&name) {
        return Some(format!("`{name}` is a type the C# binding declares"));
    }
    if name.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("rn_")) {
        return Some(format!("`{name}`: the `rn_` prefix is the generated code's own"));
    }
    None
}

/// `name` in `PascalCase`, as C# spells a method or event: `foo_bar` →
/// `FooBar`.
#[must_use]
pub fn pascal(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect()
}

/// The start of every C function and type name generated for `library`.
/// A platform header owns names a library and service name could spell
/// (`ERROR_BUSY`, `INT32_MAX`, `s_addr`, `int8_t`, `static_assert`); none
/// starts `rn_` or `RN_` (RR1-1).
pub(crate) fn c_name(library: &str) -> String {
    format!("rn_{library}")
}

/// The start of every C macro generated for `library`: see [`c_name`].
pub(crate) fn c_macro(library: &str) -> String {
    format!("RN_{}", library.to_ascii_uppercase())
}

/// The first pair of names the bindings would spell alike, or `None` —
/// L5-F19's collisions, each of which would fail to compile in one
/// language: two C symbols the same (`Foo` + `bar_baz` and `Foo_bar` +
/// `baz`), two type names the same (`Foo` + `FooEvents`), two services
/// differing only in case (one Rust static and macro metavariable each),
/// two members of a C# class spelled alike (`foo_bar` and `fooBar`, or a
/// method `dispose` beside `Dispose`, or one named as its class).
#[must_use]
pub fn check_names(idl: &Idl) -> Option<String> {
    fn first_repeat(names: Vec<String>) -> Option<String> {
        let mut seen = std::collections::BTreeSet::new();
        names.into_iter().find(|name| !seen.insert(name.clone()))
    }
    let library = c_name(&idl.library);
    let upper = c_macro(&idl.library);
    let mut symbols: Vec<String> = [
        "OK",
        "PANICKED",
        "WRONG_THREAD",
        "INVALID_HANDLE",
        "INVALID_ARGUMENT",
        "BUSY",
        "POISONED",
        "TIMED_OUT",
        "H",
    ]
    .iter()
    .map(|name| format!("{upper}_{name}"))
    .chain([format!("{library}_last_error"), format!("{library}_string_free")])
    .collect();
    let mut types = vec![];
    let mut services = vec![];
    for service in &idl.services {
        let name = &service.name;
        services.push(name.to_ascii_lowercase());
        types.extend([name.clone(), format!("{name}Events"), format!("{name}Instance")]);
        let symbol = |member: &str| format!("{library}_{name}_{member}");
        symbols.extend([format!("{library}_{name}"), symbol("new"), symbol("free")]);
        let mut members = vec![name.clone(), "Dispose".to_owned(), "Finalize".to_owned()];
        members.extend(
            ["ToString", "Equals", "GetHashCode", "GetType", "MemberwiseClone", "ReferenceEquals"]
                .map(str::to_owned),
        );
        for method in &service.methods {
            symbols.push(symbol(&method.name));
            members.push(pascal(&method.name));
        }
        for event in &service.events {
            symbols.extend([
                symbol(&format!("on_{}", event.name)),
                symbol(&format!("off_{}", event.name)),
                symbol(&format!("{}_fn", event.name)),
            ]);
            members.push(format!("On{}", pascal(&event.name)));
            types.push(format!("{name}{}Fn", pascal(&event.name)));
        }
        if let Some(member) = first_repeat(members) {
            return Some(format!("service `{name}` has two members C# spells `{member}`"));
        }
    }
    if let Some(service) = first_repeat(services) {
        return Some(format!("two services differ only in case: `{service}`"));
    }
    if let Some(name) = first_repeat(types) {
        return Some(format!("two generated types are named `{name}`"));
    }
    first_repeat(symbols).map(|symbol| format!("two C names are `{symbol}`"))
}

impl Parser {
    #[allow(
        clippy::string_slice,
        reason = "every index comes from `char_indices`, or follows an ASCII `///`"
    )]
    fn new(source: &str) -> Self {
        let mut tokens = Vec::new();
        let mut line = 1;
        for text in source.lines() {
            let mut chars = text.char_indices().peekable();
            while let Some((index, c)) = chars.next() {
                let column = text[..index].chars().count() + 1;
                if c.is_whitespace() {
                    continue;
                }
                if text[index..].starts_with("///") {
                    let doc = &text[index + 3..];
                    let token = match doc.char_indices().find(|(_, c)| refused_in_documentation(*c))
                    {
                        Some((at, c)) => {
                            let column = text[..index + 3 + at].chars().count() + 1;
                            tokens.push((Token::Refused(format!(
                                "documentation may not hold U+{:04X}: a control character, a line or paragraph separator, or a bidirectional-text control could turn it into code in a binding",
                                u32::from(c)
                            )), line, column));
                            break;
                        }
                        None => Token::Doc(doc.trim().to_owned()),
                    };
                    tokens.push((token, line, column));
                    break;
                }
                if text[index..].starts_with("//") {
                    break;
                }
                if text[index..].starts_with("->") {
                    chars.next();
                    tokens.push((Token::Arrow, line, column));
                    continue;
                }
                if c.is_ascii_alphanumeric() || c == '_' {
                    let mut end = index + c.len_utf8();
                    while let Some(&(next, n)) = chars.peek() {
                        if n.is_ascii_alphanumeric() || n == '_' {
                            end = next + n.len_utf8();
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    tokens.push((Token::Ident(text[index..end].to_owned()), line, column));
                    continue;
                }
                tokens.push((Token::Punct(c), line, column));
            }
            line += 1;
        }
        Self { tokens, position: 0, end: (line, 1) }
    }

    fn here(&self) -> (usize, usize) {
        self.tokens.get(self.position).map_or(self.end, |(_, line, column)| (*line, *column))
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, IdlError> {
        let (line, column) = self.here();
        Err(IdlError { message: message.into(), line, column })
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position).map(|(token, _, _)| token)
    }

    fn docs(&mut self) -> Result<Vec<String>, IdlError> {
        let mut docs = Vec::new();
        loop {
            match self.peek() {
                Some(Token::Doc(text)) => docs.push(text.clone()),
                Some(Token::Refused(problem)) => return self.error(problem.clone()),
                _ => return Ok(docs),
            }
            self.position += 1;
        }
    }

    fn ident(&mut self, what: &str) -> Result<String, IdlError> {
        match self.peek() {
            Some(Token::Ident(name)) if is_ident(name) => {
                let name = name.clone();
                self.position += 1;
                Ok(name)
            }
            _ => self.error(format!("expected {what} (a letter, then letters, digits, and `_`)")),
        }
    }

    /// A name the description declares: an identifier every target
    /// language can use.
    fn name(&mut self, what: &str, kind: Declared) -> Result<String, IdlError> {
        let name = self.ident(what)?;
        if let Some(problem) = reserved(&name, kind) {
            self.position -= 1;
            return self.error(problem);
        }
        Ok(name)
    }

    fn keyword(&mut self, keyword: &str) -> bool {
        if matches!(self.peek(), Some(Token::Ident(name)) if name == keyword) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn punct(&mut self, c: char) -> Result<(), IdlError> {
        if self.peek() == Some(&Token::Punct(c)) {
            self.position += 1;
            Ok(())
        } else {
            self.error(format!("expected `{c}`"))
        }
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(&Token::Punct(c)) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn idl(mut self) -> Result<Idl, IdlError> {
        self.docs()?;
        if self.keyword("format") {
            self.format()?;
            self.docs()?;
        }
        if !self.keyword("library") {
            return self.error(
                "a description starts with `library <name>;`, with `format 1;` before it or not",
            );
        }
        let library = self.name("the library name", Declared::Library)?;
        self.punct(';')?;
        let mut idl = Idl { library, services: Vec::new() };
        loop {
            let doc = self.docs()?;
            if self.peek().is_none() {
                break;
            }
            if !self.keyword("service") {
                return self.error("expected `service`");
            }
            idl.services.push(self.service(doc)?);
            if let Some(problem) = check_names(&idl) {
                self.position -= 1;
                return self.error(problem);
            }
        }
        Ok(idl)
    }

    /// The number after `format`: the first thing read, so that a
    /// description of a later grammar is refused for being one.
    fn format(&mut self) -> Result<(), IdlError> {
        match self.peek() {
            Some(Token::Ident(number)) if *number == FORMAT.to_string() => self.position += 1,
            Some(Token::Ident(number)) => {
                return self.error(format!(
                    "the description is in format {number}, and this version of Rust Native \
                     reads format {FORMAT}"
                ));
            }
            _ => return self.error(format!("expected the format's number, `format {FORMAT};`")),
        }
        self.punct(';')
    }

    fn threading(&mut self) -> Result<Option<Threading>, IdlError> {
        if !self.eat('[') {
            return Ok(None);
        }
        if !self.keyword("thread") {
            return self.error("the only annotation is `[thread = owner|any]`");
        }
        self.punct('=')?;
        let threading = match self.ident("`owner` or `any`")?.as_str() {
            "owner" => Threading::Owner,
            "any" => Threading::Any,
            _ => return self.error("expected `owner` or `any`"),
        };
        self.punct(']')?;
        Ok(Some(threading))
    }

    fn params(&mut self) -> Result<Vec<Param>, IdlError> {
        let mut params = Vec::new();
        while !self.eat(')') {
            if !params.is_empty() {
                self.punct(',')?;
                if self.eat(')') {
                    break;
                }
            }
            let name = self.name("a parameter name", Declared::Param)?;
            self.punct(':')?;
            let ty = self.ty()?;
            if params.iter().any(|param: &Param| param.name == name) {
                return self.error(format!("`{name}` is declared twice"));
            }
            params.push(Param { name, ty });
        }
        Ok(params)
    }

    fn ty(&mut self) -> Result<Type, IdlError> {
        let name = self.ident("a type")?;
        if let Some(ty) = Type::parse(&name) {
            return Ok(ty);
        }
        self.position -= 1;
        self.error(format!("`{name}` is not a type: bool, i32, u32, i64, u64, f64, string"))
    }

    fn service(&mut self, doc: Vec<String>) -> Result<Service, IdlError> {
        let name = self.name("the service name", Declared::Service)?;
        let threading = self.threading()?.unwrap_or_default();
        self.punct('{')?;
        let mut service = Service {
            name,
            threading,
            constructor: Vec::new(),
            methods: Vec::new(),
            events: Vec::new(),
            doc,
        };
        let mut has_constructor = false;
        loop {
            let doc = self.docs()?;
            if self.eat('}') {
                break;
            }
            if self.keyword("new") {
                if has_constructor {
                    return self.error("a service has one constructor");
                }
                has_constructor = true;
                self.punct('(')?;
                service.constructor = self.params()?;
                self.punct(';')?;
            } else if self.keyword("fn") {
                let name = self.name("a method name", Declared::Method)?;
                if ["free", "new"].contains(&name.as_str())
                    || name.starts_with("on_")
                    || name.starts_with("off_")
                {
                    return self.error(format!("`{name}` is reserved for the generated binding"));
                }
                self.punct('(')?;
                self.punct('&')?;
                let receiver =
                    if self.keyword("mut") { Receiver::Exclusive } else { Receiver::Shared };
                if !self.keyword("self") {
                    return self.error("a method takes `&self` or `&mut self` first");
                }
                let params = if self.eat(',') {
                    self.params()?
                } else {
                    self.punct(')')?;
                    Vec::new()
                };
                let returns = if self.peek() == Some(&Token::Arrow) {
                    self.position += 1;
                    Some(self.ty()?)
                } else {
                    None
                };
                let threading = self.threading()?.unwrap_or(service.threading);
                self.punct(';')?;
                if service.methods.iter().any(|method| method.name == name) {
                    return self.error(format!("`{name}` is declared twice"));
                }
                service.methods.push(Method { name, receiver, params, returns, threading, doc });
            } else if self.keyword("event") {
                let name = self.name("an event name", Declared::Event)?;
                self.punct('(')?;
                let params = self.params()?;
                self.punct(';')?;
                if service.events.iter().any(|event| event.name == name) {
                    return self.error(format!("event `{name}` is declared twice"));
                }
                service.events.push(Event { name, params, doc });
            } else {
                return self.error("expected `new`, `fn`, `event`, or `}`");
            }
        }
        if !has_constructor {
            return self.error(format!("service `{}` has no `new(…)` constructor", service.name));
        }
        Ok(service)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const COUNTER: &str = "/// A counter.\nlibrary counter;\n\n/// Counts.\nservice Counter {\n    new(start: u32);\n    /// Adds one.\n    fn increment(&mut self) -> u32;\n    fn value(&self) -> u32 [thread = any];\n    fn name(&self) -> string;\n    fn rename(&mut self, name: string);\n    event changed(value: u32);\n}\n";

    #[test]
    fn a_description_parses() {
        let idl = parse_idl(COUNTER).unwrap();
        assert_eq!(idl.library, "counter");
        let counter = &idl.services[0];
        assert_eq!(counter.constructor, vec![Param { name: "start".into(), ty: Type::U32 }]);
        assert_eq!(counter.methods.len(), 4);
        assert_eq!(counter.methods[0].receiver, Receiver::Exclusive);
        assert_eq!(counter.methods[0].doc, vec!["Adds one."]);
        assert_eq!(counter.methods[1].threading, Threading::Any);
        assert_eq!(counter.methods[2].returns, Some(Type::String));
        assert_eq!(counter.events[0].name, "changed");
    }

    #[test]
    fn mistakes_are_reported_where_they_are() {
        let error =
            parse_idl("library x;\nservice S {\n    new();\n    fn f(&self) -> float;\n}\n")
                .unwrap_err();
        assert_eq!((error.line, error.column), (4, 20));
        assert!(error.message.contains("not a type"), "{error}");
        let error = parse_idl("library x;\nservice S {\n    fn f(&self);\n}\n").unwrap_err();
        assert!(error.message.contains("no `new(…)`"), "{error}");
    }

    // OWED Task 1.9
    #[test]
    fn a_description_may_name_its_format_and_another_one_is_refused_first() {
        let plain = parse_idl(COUNTER).unwrap();
        assert_eq!(parse_idl(&format!("format 1;\n{COUNTER}")).unwrap(), plain);
        assert_eq!(parse_idl(&format!("/// Text.\nformat 1;\n{COUNTER}")).unwrap(), plain);
        // Whatever follows it: that is the later grammar's.
        let error = parse_idl("format 2;\nmodule x { }").unwrap_err();
        assert_eq!((error.line, error.column), (1, 8));
        assert!(error.message.contains("in format 2"), "{error}");
        assert!(error.message.contains("reads format 1"), "{error}");
        for source in ["format;", "format 1 library x;", "format = 1;"] {
            assert!(parse_idl(source).is_err(), "{source}");
        }
        assert_eq!(parse_idl("library format;").unwrap().library, "format");
    }

    fn refusal(source: &str) -> String {
        parse_idl(source).map_or_else(|error| error.message, |_| String::new())
    }

    // L5-F19: a name any target language cannot compile is refused here.
    #[test]
    fn names_every_binding_cannot_compile_are_refused() {
        for (declaration, wanted) in [
            ("fn f(&self, ref: u32);", "keyword"),
            ("fn f(&self, match: u32);", "keyword"),
            ("fn f(&self, default: u32);", "keyword"),
            ("fn f(&self, object: u32);", "keyword"),
            ("fn lock(&self);", "keyword"),
            ("fn f(&self, rn_this: u32);", "`rn_`"),
            ("fn f(&self, RN_X: u32);", "`rn_`"),
            ("fn dispose(&self);", "Dispose"),
            ("fn s(&self);", "`S`"),
            ("fn foo_bar(&self);\n    fn fooBar(&self);", "FooBar"),
            ("event e();\n    event e();", "declared twice"),
            ("fn new(&self);", "keyword"),
            ("fn off_e(&self);", "reserved"),
            ("fn f(&self, _x: u32);", "expected a parameter name"),
        ] {
            let source = format!("library x;\nservice S {{\n    new();\n    {declaration}\n}}\n");
            let message = refusal(&source);
            assert!(message.contains(wanted), "{declaration}: {message:?}");
        }
        for (services, wanted) in [
            ("service Foo { new(); }\nservice FOO { new(); }", "only in case"),
            ("service Foo { new(); }\nservice FooEvents { new(); }", "FooEvents"),
            (
                "service Foo { new(); fn bar_baz(&self); }\nservice Foo_bar { new(); fn baz(&self); }",
                "x_Foo_bar_baz",
            ),
            ("service Crate { new(); }", "keyword"),
            ("service Native { new(); }", "C# binding declares"),
            ("service Subscription { new(); }", "C# binding declares"),
        ] {
            let message = refusal(&format!("library x;\n{services}\n"));
            assert!(message.contains(wanted), "{services}: {message:?}");
        }
        // RR1-1: a library name keeps two libraries' C names apart: no `_`
        // (`a_b` + `X` and `a` + `b_X` would export the same symbols), no
        // upper case (`a` and `A` would share macros and a file name).
        for library in ["a_b", "Lib", "INT32", "x_"] {
            let message = refusal(&format!("library {library};\nservice S {{ new(); }}\n"));
            assert!(message.contains("lower-case letters and digits"), "{library}: {message:?}");
        }
        // A Windows device name is no DLL name: Windows cannot create or
        // load `con.dll`, and the C# binding loads `DllImport("<library>")`.
        let devices = ["con", "prn", "aux", "nul"]
            .map(String::from)
            .into_iter()
            .chain((1..=9).flat_map(|n| [format!("com{n}"), format!("lpt{n}")]));
        for library in devices {
            let message = refusal(&format!("library {library};\nservice S {{ new(); }}\n"));
            assert!(message.contains("Windows device name"), "{library}: {message:?}");
        }
        for library in ["con1", "com0", "com10", "lpt", "nuls", "aux2"] {
            assert_eq!(refusal(&format!("library {library};\nservice S {{ new(); }}\n")), "");
        }
        assert_eq!(refusal("library int32;\nservice MAX { new(); }"), "");
        assert_eq!(
            refusal("library ok;\nservice Counter { new(); fn value(&self, value: u32); }"),
            ""
        );
        // R2: names that collide with something in a language but which the
        // generated spelling keeps apart are accepted (`hostile_names.rs`
        // compiles them in every binding).
        assert_eq!(
            refusal(
                "library lib;\nservice Send { new(LIB_OK: u32, INT32_MAX: u32, Ok: u32, None: u32, IntPtr: u32); fn native(&self); fn check(&self); }\nservice u8 { new(); }"
            ),
            ""
        );
    }

    // L5-F24: no character that can end a comment, or that a language
    // refuses in one, reaches a binding.
    #[test]
    fn documentation_that_could_become_code_is_refused() {
        for c in [
            '\r', '\0', '\t', '\u{1b}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}', '\u{202e}',
            '\u{2066}',
        ] {
            for source in [
                format!(
                    "library x;\nservice S {{\n    new();\n    /// a{c}public static int Injected = 1; //\n    fn m(&self);\n}}\n"
                ),
                format!("/// a{c}b\nlibrary x;\n"),
                format!("library x;\n/// a{c}b\nservice S {{ new(); }}\n"),
            ] {
                let error = parse_idl(&source).unwrap_err();
                assert!(error.message.contains("documentation may not hold"), "{c:?}: {error}");
                assert_eq!(
                    error.column,
                    source.lines().find(|line| line.contains("///")).map_or(0, |line| line
                        .chars()
                        .position(|d| d == c)
                        .unwrap_or(0)
                        + 1),
                    "{c:?}"
                );
            }
        }
        // A CRLF line ending is a line ending, not a CR in the text.
        assert!(parse_idl("/// a\r\nlibrary x;\r\n").is_ok());
        let idl = parse_idl("library x;\n/// caf\u{e9} \u{2713} & <T> */\nservice S { new(); }\n")
            .unwrap();
        assert_eq!(idl.services[0].doc, vec!["caf\u{e9} \u{2713} & <T> */"]);
    }

    // Task 2.3 (IDL): the parser is not recursive, so it has no depth to
    // limit; it is total — any input is a description or an error.
    #[test]
    fn any_input_parses_or_is_refused_without_panicking() {
        let pieces = [
            "library", "service", "new", "fn", "event", "x", "S", "&", "mut", "self", "(", ")",
            "{", "}", "[", "]", "thread", "=", "any", ";", ",", ":", "->", "u32", "string", "///",
            "//", "\n", " ", "\u{e9}", "_",
        ];
        let mut seed = 0x9e37_79b9_u32;
        for _ in 0..20_000 {
            let length = (seed % 40) as usize;
            let source: String = (0..length)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    pieces[seed as usize % pieces.len()]
                })
                .collect();
            if let Ok(idl) = parse_idl(&source) {
                assert!(check_names(&idl).is_none(), "{source:?}");
            }
        }
    }
}
