//! What a page render knows about the request it answers.
//!
//! A server render puts a [`RequestInfo`] in the render's services; a
//! component reads it through [`request`]. Reading it makes the component
//! *dynamic*: a partially prerendered page (`C06-1`) renders its static
//! shell once, with no request, and each component that asked for the
//! request there renders its per-request part in a hole streamed later.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use rustnative_core::{ComponentContext, KeyNames};

use crate::client::ServerRender;

/// A part of a request that tells one person from another. That it was read is
/// noted, on every copy of the request, for a page that it may have shaped is
/// nobody else's: a browser keeps none of those for offline use
/// ([`RequestInfo::is_personal`], `L7-F7`).
///
/// It is read as the value it holds, and made from one with `into`.
#[derive(Clone, Default)]
pub struct Personal<T> {
    value: T,
    read: Arc<AtomicBool>,
}

impl<T> Personal<T> {
    /// The value, for what is no reading of it by the page.
    pub(crate) const fn peek(&self) -> &T {
        &self.value
    }

    fn note(&self) {
        self.read.store(true, Ordering::SeqCst);
    }
}

impl<T> From<T> for Personal<T> {
    fn from(value: T) -> Self {
        Self { value, read: Arc::default() }
    }
}

impl<T> std::ops::Deref for Personal<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.note();
        &self.value
    }
}

/// Says nothing of the value: it is one person's, and may let them in.
impl<T> std::fmt::Debug for Personal<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// The names of `pairs`, for a `Debug` that must not print their values.
pub(crate) fn names(pairs: &[(String, String)]) -> Vec<&str> {
    pairs.iter().map(|(name, _)| name.as_str()).collect()
}

/// What a `Debug` prints for a secret: whether there is one, as its want is a
/// common fault.
pub(crate) const fn redacted(value: &str) -> &'static str {
    if value.is_empty() { "" } else { "[redacted]" }
}

impl<T: PartialEq> PartialEq for Personal<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T: Eq> Eq for Personal<T> {}

/// The headers that say nothing of who asks: what the browser takes, which is
/// the same for whoever is at it.
const OF_THE_BROWSER: [&str; 2] = ["accept", "accept-language"];

/// The request a page answers. Its `Debug` names the headers and the
/// parameters and prints neither their values, the query, the tokens nor the
/// owner. It prints the path, and with it a token that is a part of one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RequestInfo {
    /// The path (`/notes/7`), as it was sent. It may begin with two slashes,
    /// and `//host/…` in a link or a form's address is another host's: begin
    /// an address made of it with one.
    pub path: String,
    /// The query string, without `?`.
    pub query: String,
    /// The request headers a page may read, lower-case names. A proxy that
    /// signs people in names them in one. Migration (2026-12, `L7-F7`): a
    /// [`Personal`], as `owner` is; give a struct literal `headers.into()`.
    pub headers: Personal<Vec<(String, String)>>,
    /// The route's parameters.
    pub params: Vec<(String, String)>,
    /// The request-forgery token forms and server calls carry.
    pub csrf: String,
    /// The nonce the response's content security policy allows.
    pub nonce: String,
    /// What the host allows this request (`W-SL-2`).
    pub limits: HostLimits,
    /// Who made it, as an opaque digest the server derives from who is
    /// signed in (`rustnative_server::deferred`): what the runtime keys an
    /// island's kept state by, so the next person on a shared browser does
    /// not start from the previous one's (`L7-F9`). Migration (2026-12):
    /// new; struct literals name it (`..RequestInfo::default()` covers it).
    pub owner: Personal<String>,
}

impl std::fmt::Debug for RequestInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestInfo")
            .field("path", &self.path)
            .field("query", &redacted(&self.query))
            .field("headers", &names(self.headers.peek()))
            .field("params", &names(&self.params))
            .field("csrf", &redacted(&self.csrf))
            .field("nonce", &redacted(&self.nonce))
            .field("limits", &self.limits)
            .field("owner", &redacted(self.owner.peek()))
            .finish()
    }
}

impl RequestInfo {
    /// A request for `path` (`/notes?sort=new`).
    #[must_use]
    pub fn get(path: &str) -> Self {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        Self { path: path.to_owned(), query: query.to_owned(), ..Self::default() }
    }

    /// Whether the page may be one person's: its render read the headers
    /// (other than `Accept` and `Accept-Language`, by [`Self::header`]) or the
    /// owner, or has parts to come that may. A browser then keeps no copy of
    /// it for offline use.
    #[must_use]
    pub fn is_personal(&self) -> bool {
        self.headers.read.load(Ordering::SeqCst) || self.owner.read.load(Ordering::SeqCst)
    }

    /// Parts of the page are still to come, and nobody knows yet what they
    /// read.
    pub(crate) fn note_more_to_come(&self) {
        self.headers.note();
    }

    /// Header `name` (any case), if sent.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        if !OF_THE_BROWSER.iter().any(|known| name.eq_ignore_ascii_case(known)) {
            self.headers.note();
        }
        self.sent(name)
    }

    /// Header `name`, for what is no reading of it by the page.
    fn sent(&self, name: &str) -> Option<&str> {
        self.headers
            .peek()
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// What the reader's modifier keys are called, as far as the request's
    /// `Sec-CH-UA-Platform` or `User-Agent` says; [`KeyNames::Other`] where
    /// neither does. That is the same for whoever is at the browser, so it
    /// makes no page one person's ([`Self::is_personal`]).
    #[must_use]
    pub fn key_names(&self) -> KeyNames {
        if let Some(platform) = self.sent("sec-ch-ua-platform") {
            return KeyNames::of(platform.trim_matches('"'));
        }
        let agent = self.sent("user-agent").unwrap_or_default();
        // An iPhone's says "like Mac OS X", an Android phone's "Linux".
        let platforms = [
            ("Android", KeyNames::Other),
            ("Windows", KeyNames::Windows),
            ("Mac OS X", KeyNames::Apple),
            ("Linux", KeyNames::Linux),
        ];
        let named = platforms.into_iter().find(|(platform, _)| agent.contains(platform));
        named.map_or(KeyNames::Other, |(_, names)| names)
    }

    /// Route parameter `name`, if the route has it.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// Query parameter `name`, percent-decoded, if present.
    #[must_use]
    pub fn query_param(&self, name: &str) -> Option<String> {
        self.query
            .split('&')
            .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
            .find_map(|(key, value)| (decode(key) == name).then(|| decode(value)))
    }

    /// What the host allows this request.
    #[must_use]
    pub const fn limits(&self) -> &HostLimits {
        &self.limits
    }

    /// The query string as `T` (`C13-2`): typed, validated by `T`'s
    /// deserialization, with `T`'s defaults for what is missing
    /// (`#[serde(default)]`). [`query_string`] writes the same shape back.
    ///
    /// # Errors
    ///
    /// A parameter is missing or does not parse as its field's type.
    pub fn query_as<T: DeserializeOwned>(&self) -> Result<T, FormError> {
        from_pairs(form_pairs(&self.query)?)
    }
}

/// The most fields a form body or a query string may have
/// ([`form_pairs`]): past it the text is refused before the rest is
/// decoded, so the work a request causes is bounded by this and its size
/// (`L7-F11`; migration, 2026-11: there was no bound). A larger form must
/// be sent as JSON.
pub const MAX_FIELDS: usize = 1000;

/// Why a query string or a form body was not read. Its `Debug` does not print
/// what [`Self::Mismatch`] says.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FormError {
    /// It has more than [`MAX_FIELDS`] fields.
    TooManyFields,
    /// A field is missing, or a value is not its field's type: which, and
    /// why. It may quote the value, which a person may have typed: it is
    /// for whoever sent it, not for a log.
    Mismatch(String),
}

impl std::fmt::Debug for FormError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyFields => f.write_str("TooManyFields"),
            Self::Mismatch(why) => f.debug_tuple("Mismatch").field(&redacted(why)).finish(),
        }
    }
}

impl std::fmt::Display for FormError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyFields => write!(f, "more than {MAX_FIELDS} fields"),
            Self::Mismatch(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for FormError {}

/// Decodes `application/x-www-form-urlencoded` text (a query string, a
/// form body) into its pairs, in order.
///
/// # Errors
///
/// It has more than [`MAX_FIELDS`] fields.
pub fn form_pairs(text: &str) -> Result<Vec<(String, String)>, FormError> {
    pairs_of(text.split('&'))
}

/// [`form_pairs`] of the text's `fields`, none looked at past the refusal.
fn pairs_of<'a>(fields: impl Iterator<Item = &'a str>) -> Result<Vec<(String, String)>, FormError> {
    let mut pairs = Vec::new();
    for pair in fields.filter(|pair| !pair.is_empty()) {
        if pairs.len() == MAX_FIELDS {
            return Err(FormError::TooManyFields);
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        pairs.push((decode(key), decode(value)));
    }
    Ok(pairs)
}

/// `T` from decoded `application/x-www-form-urlencoded` pairs (a query
/// string, a form body): each value is read as its field's type wants it —
/// a number, a boolean, text, or an `Option` of one — and a repeated name
/// is a sequence.
///
/// # Errors
///
/// A field is missing, or a value does not parse as its type.
pub fn from_pairs<T: DeserializeOwned>(pairs: Vec<(String, String)>) -> Result<T, FormError> {
    let map = serde::de::value::MapDeserializer::new(
        grouped(pairs).into_iter().map(|(key, values)| (key, Text(values))),
    );
    T::deserialize(map)
        .map_err(|error: serde::de::value::Error| FormError::Mismatch(error.to_string()))
}

/// The values of each name, names in the order they first come. Grouped
/// through an index, so the work is linear in the pairs.
fn grouped<K: Clone + Eq + std::hash::Hash>(pairs: Vec<(K, String)>) -> Vec<(K, Vec<String>)> {
    let mut index: std::collections::HashMap<K, usize> = std::collections::HashMap::new();
    let mut fields: Vec<(K, Vec<String>)> = Vec::new();
    for (key, value) in pairs {
        if let Some(&at) = index.get(&key) {
            fields[at].1.push(value);
        } else {
            index.insert(key.clone(), fields.len());
            fields.push((key, vec![value]));
        }
    }
    fields
}

/// A query value, read as whatever its field asks for.
struct Text(Vec<String>);

impl Text {
    fn last(&self) -> String {
        self.0.last().cloned().unwrap_or_default()
    }
}

impl serde::de::IntoDeserializer<'_, serde::de::value::Error> for Text {
    type Deserializer = Self;
    fn into_deserializer(self) -> Self {
        self
    }
}

macro_rules! parse_as {
    ($($method:ident => $visit:ident),* $(,)?) => {$(
        fn $method<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            let text = self.last();
            match text.parse() {
                Ok(value) => visitor.$visit(value),
                Err(_) => Err(serde::de::Error::invalid_value(serde::de::Unexpected::Str(&text), &visitor)),
            }
        }
    )*};
}

impl<'de> serde::Deserializer<'de> for Text {
    type Error = serde::de::value::Error;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_string(self.last())
    }

    parse_as! {
        deserialize_bool => visit_bool,
        deserialize_i8 => visit_i8,
        deserialize_i16 => visit_i16,
        deserialize_i32 => visit_i32,
        deserialize_i64 => visit_i64,
        deserialize_u8 => visit_u8,
        deserialize_u16 => visit_u16,
        deserialize_u32 => visit_u32,
        deserialize_u64 => visit_u64,
        deserialize_f32 => visit_f32,
        deserialize_f64 => visit_f64,
        deserialize_char => visit_char,
    }

    fn deserialize_option<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        if self.0.iter().all(String::is_empty) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_seq<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let items = self.0.into_iter().map(|value| Text(vec![value]));
        visitor.visit_seq(serde::de::value::SeqDeserializer::new(items))
    }

    fn deserialize_enum<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let text: serde::de::value::StringDeserializer<Self::Error> =
            serde::de::IntoDeserializer::into_deserializer(self.last());
        visitor.visit_enum(text)
    }

    serde::forward_to_deserialize_any! {
        i128 u128 str string bytes byte_buf unit unit_struct newtype_struct tuple
        tuple_struct map struct identifier ignored_any
    }
}

/// `value`'s fields as a query string (without `?`), sorted by name,
/// leaving out `None`: the inverse of [`RequestInfo::query_as`], so a
/// link built from a typed value reads back as the same value.
#[must_use]
pub fn query_string(value: &impl Serialize) -> String {
    let Ok(Value::Object(fields)) = serde_json::to_value(value) else { return String::new() };
    let mut out = String::new();
    for (key, value) in fields {
        let text = match value {
            Value::Null => continue,
            Value::String(text) => text,
            other => other.to_string(),
        };
        if !out.is_empty() {
            out.push('&');
        }
        encode_into(&mut out, &key);
        out.push('=');
        encode_into(&mut out, &text);
    }
    out
}

fn encode_into(out: &mut String, text: &str) {
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "writing into a `String` cannot fail"
                )]
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
}

/// `application/x-www-form-urlencoded` decoding: `+` is a space, `%XX` a
/// byte; malformed escapes stay as written.
#[must_use]
pub fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok());
                if let Some(byte) = hex {
                    out.push(byte);
                    index += 3;
                    continue;
                }
                out.push(b'%');
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The host's limits for one request, as capabilities an application can
/// ask about (`W-SL-2`): a function runtime's deadline, an edge sandbox's
/// memory and response ceilings. `None` is "no stated limit".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostLimits {
    /// How long the request may take, from when it arrived.
    pub deadline: Option<Duration>,
    /// Memory available to the request's work, in bytes.
    pub memory: Option<u64>,
    /// Whether a writable file system is available.
    pub filesystem: bool,
    /// The largest response body, in bytes.
    pub response_bytes: Option<u64>,
    /// The largest request body, in bytes.
    pub payload_bytes: Option<u64>,
}

/// The request the render answers, or `None` when there is none — a static
/// export, or the shell of a partially prerendered page. Asking marks the
/// component dynamic.
#[must_use]
pub fn request<M: Send + 'static>(context: &ComponentContext<'_, M>) -> Option<Arc<RequestInfo>> {
    if let Some(render) = context.services().extension::<ServerRender>() {
        render.note_dynamic(context.id());
    }
    context.services().extension::<RequestInfo>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_prints_the_names_of_its_headers_and_no_secret() {
        let request = RequestInfo {
            headers: vec![("cookie".to_owned(), "sid=zq-1".to_owned())].into(),
            csrf: "zq-2".into(),
            nonce: "zq-3".into(),
            owner: "zq-4".to_owned().into(),
            params: vec![("token".to_owned(), "zq-6".to_owned())],
            ..RequestInfo::get("/reset?code=zq-5")
        };
        let printed = format!("{request:?} {request:#?}");
        assert!(!printed.contains("zq-"), "{printed}");
        for shown in ["/reset", "cookie", "token"] {
            assert!(printed.contains(shown), "{shown}: {printed}");
        }
        assert!(!request.is_personal(), "printing it is no reading by the page");

        // That there was none is no secret, and what one looks for.
        let printed = format!("{:?}", RequestInfo::get("/reset"));
        for none in ["query", "csrf", "nonce", "owner"] {
            assert!(printed.contains(&format!("{none}: \"\"")), "{none}: {printed}");
        }
    }

    #[test]
    fn a_form_error_does_not_print_what_was_typed() {
        let typed = vec![("age".to_owned(), "zq-marker".to_owned())];
        let error = from_pairs::<std::collections::BTreeMap<String, u8>>(typed).unwrap_err();
        assert!(error.to_string().contains("zq-marker"), "who sent it is told: {error}");
        assert_eq!(format!("{error:?}"), "Mismatch(\"[redacted]\")");
    }

    #[test]
    fn a_personal_part_prints_nothing_of_its_value() {
        let cookie = Personal::from("zq-marker".to_owned());
        assert_eq!(format!("{cookie:?}"), "[redacted]");
    }

    #[test]
    fn a_typed_query_round_trips_through_the_address() {
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct Search {
            q: String,
            page: u32,
            #[serde(default)]
            exact: bool,
            tag: Option<String>,
        }
        let search = Search { q: "café & co".into(), page: 2, exact: true, tag: None };
        let query = query_string(&search);
        assert_eq!(query, "exact=true&page=2&q=caf%C3%A9+%26+co");
        let request = RequestInfo::get(&format!("/search?{query}"));
        assert_eq!(request.query_as::<Search>().unwrap(), search);
        // Defaults for what is missing; a wrong type is an error.
        let request = RequestInfo::get("/search?q=x&page=1");
        assert_eq!(
            request.query_as::<Search>().unwrap(),
            Search { q: "x".into(), page: 1, exact: false, tag: None }
        );
        // ERR-1: which of the two, and the value in the text alone.
        let error = RequestInfo::get("/search?q=x&page=first").query_as::<Search>().unwrap_err();
        assert!(matches!(error, FormError::Mismatch(_)), "{error}");
        assert!(std::error::Error::source(&error).is_none(), "{error:?}");
        let error = form_pairs(&"a=1&".repeat(MAX_FIELDS + 1)).unwrap_err();
        assert_eq!(error, FormError::TooManyFields);
        // A number-looking value where text is wanted is still text.
        let request = RequestInfo::get("/search?q=42&page=1&tag=7");
        assert_eq!(request.query_as::<Search>().unwrap().q, "42");
    }

    thread_local! {
        /// How often two [`Counted`] names were compared on this thread.
        static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[derive(Clone, Eq)]
    struct Counted(usize);

    impl std::hash::Hash for Counted {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            COMPARED.with(|compared| compared.set(compared.get() + 1));
            self.0 == other.0
        }
    }

    // L7-F11. The work is counted, not timed: a clock measures the machine's
    // load too.
    #[test]
    fn a_form_with_too_many_fields_is_refused_in_linear_time() {
        #[derive(serde::Deserialize)]
        struct Tags {
            tag: Vec<String>,
        }
        let many = (0..100_000).map(|index| format!("f{index}=x")).collect::<Vec<_>>().join("&");
        assert!(form_pairs(&many).is_err());
        let mut looked_at = 0;
        assert!(pairs_of(many.split('&').inspect(|_| looked_at += 1)).is_err());
        assert_eq!(looked_at, MAX_FIELDS + 1, "nothing past the first field too many");
        // Grouping is linear: the most fields allowed, all distinct, then
        // all one name. An index compares a name with its own and with the
        // few whose hashes are alike; a scan compares it with every other.
        for names in [MAX_FIELDS, 1] {
            let pairs = (0..MAX_FIELDS).map(|index| (Counted(index % names), String::new()));
            COMPARED.with(|compared| compared.set(0));
            assert_eq!(grouped(pairs.collect()).len(), names);
            let compared = COMPARED.with(std::cell::Cell::get);
            assert!(compared <= 2 * MAX_FIELDS, "{compared} comparisons for {names} names");
        }
        let distinct = (0..MAX_FIELDS).map(|index| (format!("f{index}"), "1".to_owned()));
        let map: std::collections::HashMap<String, u8> = from_pairs(distinct.collect()).unwrap();
        assert_eq!(map.len(), MAX_FIELDS);
        let repeated = form_pairs(&"tag=a&".repeat(MAX_FIELDS)).unwrap();
        assert_eq!(from_pairs::<Tags>(repeated).unwrap().tag.len(), MAX_FIELDS);
    }

    #[test]
    fn query_parameters_are_decoded() {
        let request = RequestInfo::get("/search?q=caf%C3%A9+au+lait&empty&bad=%zz");
        assert_eq!(request.path, "/search");
        assert_eq!(request.query_param("q").as_deref(), Some("café au lait"));
        assert_eq!(request.query_param("empty").as_deref(), Some(""));
        assert_eq!(request.query_param("bad").as_deref(), Some("%zz"));
        assert_eq!(request.query_param("missing"), None);
    }
}
