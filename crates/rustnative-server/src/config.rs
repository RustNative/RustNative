//! Layered typed configuration: defaults, then a file, then the
//! environment, then a secrets directory — each layer overriding the one
//! before — validated into the application's own type at startup. There is
//! no global: the result is a value the application passes on, and a
//! [`Secret`] never prints.
//!
//! ```
//! use rustnative_server::config::{Config, Secret};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Serialize, Deserialize)]
//! struct Settings {
//!     port: u16,
//!     database: Database,
//! }
//! #[derive(Debug, Serialize, Deserialize)]
//! struct Database {
//!     url: String,
//!     password: Secret<String>,
//! }
//!
//! let settings: Settings = Config::new()
//!     .defaults(&serde_json::json!({ "port": 8080, "database": { "url": "app.db", "password": "" } }))
//!     .unwrap()
//!     .toml("port = 9000")
//!     .unwrap()
//!     .pairs([("APP_DATABASE__PASSWORD", "hunter2")], "APP_")
//!     .build()
//!     .unwrap();
//! assert_eq!(settings.port, 9000);
//! assert_eq!(settings.database.password.expose(), "hunter2");
//! assert!(!format!("{settings:?}").contains("hunter2"), "a secret never prints");
//! ```

use std::fmt;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use zeroize::Zeroize;

/// A value that must not be logged: `Debug` and `Display` print
/// `[redacted]`, and reading it is an explicit [`Secret::expose`]. It is
/// overwritten with zeros when it is dropped (a copy the program made of
/// what `expose` gave is the program's to clear).
///
/// Migration, 2026-12: `T` must be [`Zeroize`] (byte arrays, `String`, and
/// `Vec<u8>` are), and there is no `==`, whose time tells how much of a
/// guess was right; compare with [`crate::constant_time_eq`].
///
/// ```compile_fail,E0369
/// use rustnative_server::config::Secret;
/// let same = Secret::new([1u8; 32]) == Secret::new([1u8; 32]);
/// ```
#[derive(Clone, Default)]
pub struct Secret<T: Zeroize>(T);

impl<T: Zeroize> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> Secret<T> {
    /// Wraps `value`.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The value, for the one place that needs it.
    pub const fn expose(&self) -> &T {
        &self.0
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

impl<T: Zeroize> fmt::Display for Secret<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

impl<'de, T: Zeroize + Deserialize<'de>> Deserialize<'de> for Secret<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The error for a value of the wrong type quotes it. serde's for no
        // value at all has only the setting's name, which says what to set.
        T::deserialize(deserializer).map(Self).map_err(|error| {
            if error.to_string().starts_with("missing field `") {
                error
            } else {
                serde::de::Error::custom("a secret that cannot be read as its type")
            }
        })
    }
}

const REDACTED: &str = "[redacted]";

/// Serializes as `"[redacted]"`, so a configuration dump cannot leak it.
impl<T: Zeroize> Serialize for Secret<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(REDACTED)
    }
}

/// Why configuration could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "configuration: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

/// The 32-byte key (for [`crate::auth::session::Sessions`], a token signer,
/// a sealer) that `value`, the setting called `name`, spells in 64
/// hexadecimal digits.
///
/// Without one (`None`, or empty) a release build gets an error that says
/// how to make a key. A debug build gets a random key for this run, and
/// says so on standard error: what it sealed does not open after a restart.
/// There is no default key: one would be the same for everyone.
///
/// # Errors
///
/// The key is missing from a release build, or malformed in any build. The
/// message does not quote it.
pub fn key(name: &str, value: Option<&str>) -> Result<Secret<[u8; 32]>, ConfigError> {
    key_in(name, value, cfg!(debug_assertions))
}

fn key_in(
    name: &str,
    value: Option<&str>,
    development: bool,
) -> Result<Secret<[u8; 32]>, ConfigError> {
    let refused = |why: &str| {
        ConfigError(format!(
            "{name} {why}: it is 32 random bytes in 64 hexadecimal digits (`openssl rand -hex 32` makes one)"
        ))
    };
    let mut key = Secret::new([0; 32]);
    let digits = value.unwrap_or_default().trim().as_bytes();
    if digits.is_empty() {
        if !development {
            return Err(refused("is not set"));
        }
        rustnative_core::log::error(&format!(
            "rustnative-server: {name} is not set: using a random key for this run; what it seals (sessions, tokens) does not open after a restart"
        ));
        crate::security::fill_random(&mut key.0);
        return Ok(key);
    }
    if digits.len() != 64 {
        return Err(refused("is not a key"));
    }
    let digit = |byte: u8| char::from(byte).to_digit(16).and_then(|digit| u8::try_from(digit).ok());
    for (byte, pair) in key.0.iter_mut().zip(digits.chunks_exact(2)) {
        let (Some(high), Some(low)) = (digit(pair[0]), digit(pair[1])) else {
            return Err(refused("is not a key"));
        };
        *byte = (high << 4) | low;
    }
    Ok(key)
}

/// The layered values, any of which may be a secret whatever its field is
/// called: it prints as a table with nothing in it.
#[derive(Clone, Default)]
struct Layers(Map<String, Value>);

impl fmt::Debug for Layers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        Shape(&self.0).fmt(formatter)
    }
}

/// Prints a table's keys, at any depth.
struct Shape<'a>(&'a Map<String, Value>);

impl fmt::Debug for Shape<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = formatter.debug_map();
        for (key, value) in self.0 {
            match value {
                Value::Object(inner) => shown.entry(key, &Shape(inner)),
                _ => shown.entry(key, &format_args!("{REDACTED}")),
            };
        }
        shown.finish()
    }
}

/// A configuration being layered. It prints its keys and its sources, and
/// no value.
#[derive(Debug, Clone, Default)]
pub struct Config {
    value: Layers,
    sources: Vec<String>,
    /// Why [`Self::build`] refuses, found where nothing could be returned.
    refused: Option<ConfigError>,
}

impl Config {
    /// No layers yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The defaults (typically the settings type's own default). A
    /// [`Secret`] in them is no default: it serializes as `[redacted]`,
    /// which was then the secret in use, a text anyone can read here
    /// (`L9-F21`; migration, 2026-12). A later layer sets it, or its field
    /// has a `#[serde(default)]`; else [`Self::build`] names it as missing.
    ///
    /// # Errors
    ///
    /// They do not serialize as a table of settings (`L9-F21`; migration,
    /// 2026-11: this returns a `Result`).
    pub fn defaults(mut self, defaults: &impl Serialize) -> Result<Self, ConfigError> {
        match serde_json::to_value(defaults) {
            Ok(Value::Object(mut object)) => {
                drop_redacted(&mut object);
                merge(&mut self.value.0, object);
                self.sources.push("defaults".into());
                Ok(self)
            }
            Ok(_) => Err(ConfigError("the defaults are not a table of settings".into())),
            Err(error) => Err(ConfigError(format!("the defaults: {error}"))),
        }
    }

    /// A TOML document.
    ///
    /// # Errors
    ///
    /// It is not valid TOML.
    pub fn toml(mut self, text: &str) -> Result<Self, ConfigError> {
        // The error's own text quotes the line, which may hold a secret.
        let parsed: Value = toml::from_str(text).map_err(|error| {
            let before = error.span().and_then(|span| text.get(..span.start)).unwrap_or_default();
            let line = before.matches('\n').count() + 1;
            ConfigError(format!("line {line}: {}", error.message()))
        })?;
        if let Value::Object(object) = parsed {
            merge(&mut self.value.0, object);
        }
        self.sources.push("toml".into());
        Ok(self)
    }

    /// A TOML file; a missing file is skipped (it is an optional layer).
    ///
    /// # Errors
    ///
    /// It exists but cannot be read or parsed.
    pub fn file(self, path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut config = self.toml(&text)?;
                config.sources.pop();
                config.sources.push(path.display().to_string());
                Ok(config)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(self),
            Err(error) => Err(ConfigError(format!("{}: {error}", path.display()))),
        }
    }

    /// The process environment's variables starting with `prefix`
    /// (`APP_DATABASE__URL` sets `database.url`). A value is text until
    /// [`Self::build`] reads it as its field's type, so `123456` is a number
    /// for a number and text for a password (`L9-F21`). A field that takes
    /// any type (`serde_json::Value`, an untagged enum, a flattened map)
    /// gets the text (migration, 2026-11: it got a number when the text
    /// looked like one).
    ///
    /// A variable whose name starts with `prefix` and is not Unicode, or
    /// whose value is not, is refused by [`Self::build`]; other programs'
    /// variables are not read (migration, 2026-12: any such variable, of
    /// any name, was a panic).
    #[must_use]
    pub fn env(self, prefix: &str) -> Self {
        self.variables(std::env::vars_os(), prefix)
    }

    fn variables(
        mut self,
        variables: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
        prefix: &str,
    ) -> Self {
        let mut read = Vec::new();
        for (name, value) in variables {
            let shown = name.to_string_lossy().into_owned();
            if !shown.starts_with(prefix) {
                continue;
            }
            match (name.into_string(), value.into_string()) {
                (Ok(name), Ok(value)) => read.push((name, value)),
                _ => {
                    self.refused.get_or_insert_with(|| {
                        ConfigError(format!("the environment variable {shown} is not Unicode"))
                    });
                }
            }
        }
        self.pairs(read, prefix)
    }

    /// `pairs` as environment variables (see [`Self::env`]).
    #[must_use]
    pub fn pairs<K: AsRef<str>, V: AsRef<str>>(
        mut self,
        pairs: impl IntoIterator<Item = (K, V)>,
        prefix: &str,
    ) -> Self {
        for (key, value) in pairs {
            let Some(name) = key.as_ref().strip_prefix(prefix) else { continue };
            let path = name.split("__").map(str::to_lowercase).collect::<Vec<_>>();
            set_path(&mut self.value.0, &path, Value::String(value.as_ref().to_owned()));
        }
        self.sources.push(format!("environment {prefix}*"));
        self
    }

    /// A directory of secret files (one per value, as a container runtime
    /// mounts them): `database__password` sets `database.password` to the
    /// file's trimmed contents. A missing directory is skipped, and so are
    /// subdirectories and hidden entries — the `..data` and timestamped
    /// directories a Kubernetes secret mount keeps beside its files
    /// (`L9-F21`).
    ///
    /// # Errors
    ///
    /// The directory exists but cannot be listed, or a file in it cannot be
    /// read.
    pub fn secrets_dir(mut self, directory: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let directory = directory.as_ref();
        let unlisted =
            |error: std::io::Error| ConfigError(format!("{}: {error}", directory.display()));
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(self),
            Err(error) => return Err(unlisted(error)),
        };
        for entry in entries {
            let entry = entry.map_err(unlisted)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || entry.path().is_dir() {
                continue;
            }
            let text = std::fs::read_to_string(entry.path())
                .map_err(|error| ConfigError(format!("{name}: {error}")))?;
            let path = name.split("__").map(str::to_lowercase).collect::<Vec<_>>();
            set_path(&mut self.value.0, &path, Value::String(text.trim().to_owned()));
        }
        self.sources.push(format!("secrets {}", directory.display()));
        Ok(self)
    }

    /// The layers applied, in order, for the startup report.
    #[must_use]
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// The configuration as `T`.
    ///
    /// # Errors
    ///
    /// A value is missing or of the wrong type; the message names it. Or a
    /// value holds the text `[redacted]`, which is what a [`Secret`] prints
    /// as: a dumped configuration is not one to run with, and everyone
    /// knows that text (migration, 2026-12: it was used as the value).
    pub fn build<T: DeserializeOwned>(self) -> Result<T, ConfigError> {
        if let Some(refused) = self.refused {
            return Err(refused);
        }
        let value = Value::Object(self.value.0);
        if let Some(path) = redacted(&value) {
            return Err(ConfigError(format!(
                "{path} holds the text {REDACTED}, which stands for a secret that was not written \
                 down; set the secret itself"
            )));
        }
        T::deserialize(Lenient(value)).map_err(|error| ConfigError(error.to_string()))
    }
}

/// Where in `value` the text a [`Secret`] prints as is, if it is.
fn redacted(value: &Value) -> Option<String> {
    let below = |name: String, value: &Value| {
        let below = redacted(value)?;
        Some(if below.is_empty() { name } else { format!("{name}.{below}") })
    };
    match value {
        Value::String(text) => text.contains(REDACTED).then(String::new),
        Value::Array(items) => {
            items.iter().enumerate().find_map(|(index, item)| below(index.to_string(), item))
        }
        Value::Object(map) => map.iter().find_map(|(key, item)| below(key.clone(), item)),
        _ => None,
    }
}

/// Removes each field of the defaults that is a [`Secret`], at any depth.
/// One in a list stays, for [`Config::build`] to refuse: a list without it
/// would be another list.
fn drop_redacted(object: &mut Map<String, Value>) {
    object.retain(|_, value| {
        if let Value::Object(inner) = value {
            drop_redacted(inner);
        }
        value != REDACTED
    });
}

fn merge(into: &mut Map<String, Value>, from: Map<String, Value>) {
    for (key, value) in from {
        match (into.get_mut(&key), value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => merge(existing, incoming),
            (_, value) => {
                into.insert(key, value);
            }
        }
    }
}

fn set_path(into: &mut Map<String, Value>, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else { return };
    let mut at = into;
    for parent in parents {
        let entry = at.entry(parent.clone()).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let Value::Object(next) = entry else { return };
        at = next;
    }
    at.insert(last.clone(), value);
}

/// A configuration value read as its field asks: text from the environment
/// or a secret file is a number or a boolean for a field of that type, and
/// a number or a boolean (from TOML or the defaults) is text for a text
/// field.
struct Lenient(Value);

type LenientError = serde_json::Error;

impl serde::de::IntoDeserializer<'_, LenientError> for Lenient {
    type Deserializer = Self;
    fn into_deserializer(self) -> Self {
        self
    }
}

impl Lenient {
    /// The scalar a text value reads as, or the value itself.
    fn scalar(self) -> Value {
        match self.0 {
            Value::String(text) => serde_json::from_str::<Value>(&text)
                .ok()
                .filter(|value| value.is_number() || value.is_boolean())
                .unwrap_or(Value::String(text)),
            other => other,
        }
    }
}

macro_rules! lenient_scalar {
    ($($method:ident),* $(,)?) => {$(
        fn $method<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, LenientError> {
            self.scalar().$method(visitor)
        }
    )*};
}

impl<'de> Deserializer<'de> for Lenient {
    type Error = LenientError;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, LenientError> {
        match self.0 {
            Value::Object(map) => visitor.visit_map(serde::de::value::MapDeserializer::new(
                map.into_iter().map(|(key, value)| (key, Self(value))),
            )),
            Value::Array(items) => visitor
                .visit_seq(serde::de::value::SeqDeserializer::new(items.into_iter().map(Self))),
            other => other.deserialize_any(visitor),
        }
    }

    lenient_scalar! {
        deserialize_bool, deserialize_i8, deserialize_i16, deserialize_i32, deserialize_i64,
        deserialize_i128, deserialize_u8, deserialize_u16, deserialize_u32, deserialize_u64,
        deserialize_u128, deserialize_f32, deserialize_f64,
    }

    fn deserialize_str<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, LenientError> {
        match self.0 {
            Value::Number(number) => visitor.visit_string(number.to_string()),
            Value::Bool(flag) => visitor.visit_string(flag.to_string()),
            other => Self(other).deserialize_any(visitor),
        }
    }

    fn deserialize_string<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, LenientError> {
        self.deserialize_str(visitor)
    }

    fn deserialize_option<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, LenientError> {
        if self.0.is_null() { visitor.visit_none() } else { visitor.visit_some(self) }
    }

    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, LenientError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, LenientError> {
        self.0.deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        char bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
        identifier ignored_any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // U47: a missing or malformed key was 32 zero bytes in one example, a
    // key anyone can seal a session with, and ignored in another.
    #[test]
    fn a_key_that_is_missing_or_malformed_is_never_a_known_one() {
        let hex = "00112233445566778899aabbccddeeff00112233445566778899AABBCCDDEEFF";
        for development in [false, true] {
            let key = key_in("APP_KEY", Some(hex), development).unwrap();
            assert_eq!(key.expose()[..3], [0x00, 0x11, 0x22]);
            assert_eq!(key.expose()[31], 0xff);
            // Too short, too long, not hexadecimal, and 64 bytes with a
            // two-byte letter across the first pair.
            let letter = format!("aé{}", "0".repeat(61));
            for wrong in [
                hex.strip_prefix('0').unwrap(),
                &format!("{hex}00"),
                &hex.replace('A', "g"),
                &letter,
            ] {
                let error = key_in("APP_KEY", Some(wrong), development).unwrap_err().to_string();
                assert!(error.contains("APP_KEY is not a key"), "{error}");
                assert!(error.contains("openssl rand -hex 32"), "it says how: {error}");
                assert!(!error.contains(wrong), "it quotes nothing: {error}");
            }
        }
        for missing in [None, Some(""), Some(" ")] {
            let error = key_in("APP_KEY", missing, false).unwrap_err().to_string();
            assert!(error.contains("APP_KEY is not set"), "{error}");
            let made = [(); 2].map(|()| *key_in("APP_KEY", missing, true).unwrap().expose());
            assert_ne!(made[0], [0; 32]);
            assert_ne!(made[0], made[1], "one key for each run");
        }
    }

    #[derive(Debug, Deserialize)]
    struct Settings {
        port: u16,
        debug: bool,
        name: String,
        password: Secret<String>,
        timeout: Option<u32>,
    }

    // L9-F21
    #[test]
    fn an_environment_value_is_read_as_its_field_asks() {
        let settings: Settings = Config::new()
            .toml("name = 42\nport = 1")
            .unwrap()
            .pairs(
                [
                    ("APP_PORT", "9000"),
                    ("APP_DEBUG", "true"),
                    ("APP_PASSWORD", "123456"),
                    ("APP_TIMEOUT", "30"),
                ],
                "APP_",
            )
            .build()
            .unwrap();
        assert_eq!(settings.port, 9000);
        assert!(settings.debug);
        assert_eq!(settings.name, "42");
        assert_eq!(settings.password.expose(), "123456");
        assert_eq!(settings.timeout, Some(30));
    }

    // L9-F21
    #[test]
    fn a_kubernetes_secret_mount_reads_its_files_only() {
        #[derive(Deserialize)]
        struct Only {
            password: Secret<String>,
        }
        let directory = std::env::temp_dir().join(format!("rn-secrets-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("..2026_11_05_00_00_00.1")).unwrap();
        std::fs::create_dir_all(directory.join("..data")).unwrap();
        std::fs::write(directory.join("password"), "123456\n").unwrap();
        let config = Config::new().secrets_dir(&directory).unwrap();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(config.build::<Only>().unwrap().password.expose(), "123456");
    }

    // L9-F21: the default secret was the text `[redacted]`, known to all.
    #[test]
    fn a_secret_in_the_defaults_is_missing_not_redacted() {
        #[derive(Debug, Serialize, Deserialize)]
        struct Inner {
            key: Secret<String>,
        }
        #[derive(Debug, Serialize, Deserialize)]
        struct Outer {
            inner: Inner,
        }
        let defaults = Outer { inner: Inner { key: Secret::new("dev".to_owned()) } };
        let config = Config::new().defaults(&defaults).unwrap();
        let missing = config.clone().build::<Outer>().unwrap_err();
        assert!(missing.0.contains("key"), "{missing}");
        let set = config.pairs([("APP_INNER__KEY", "k")], "APP_").build::<Outer>().unwrap();
        assert_eq!(set.inner.key.expose(), "k");
    }

    // L9-F21 (review M5): in a list, or in a dump read back as a file, the
    // secret was still the text everyone knows.
    #[test]
    fn a_redacted_value_is_refused_wherever_it_is() {
        #[derive(Debug, Default, Serialize, Deserialize)]
        struct Settings {
            #[serde(default)]
            previous: Vec<Secret<String>>,
            #[serde(default)]
            url: String,
        }
        let defaults = Settings { previous: vec![Secret::new("k".into())], ..Settings::default() };
        let listed = Config::new().defaults(&defaults).unwrap();
        let replaced = listed.clone().toml("previous = [\"real\"]").unwrap();
        let inside = Config::new().toml("url = \"db://app:[redacted]@host\"").unwrap();
        for (config, path) in [(listed, "previous.0"), (inside, "url")] {
            let refused = config.build::<Settings>().unwrap_err().to_string();
            assert!(refused.contains(&format!("{path} holds the text [redacted]")), "{refused}");
        }
        assert_eq!(replaced.build::<Settings>().unwrap().previous[0].expose(), "real");
    }

    // Review M6: `Config` printed the secrets it had read.
    #[test]
    fn a_printed_configuration_shows_keys_and_no_value() {
        let config = Config::new()
            .toml("port = 9000\n[database]\nurl = \"db://ada:hunter2@host\"\nkeys = [\"hunter2\"]")
            .unwrap()
            .pairs([("APP_PASSWORD", "hunter2")], "APP_");
        let printed = format!("{config:?} {config:#?}");
        assert!(!printed.contains("hunter2") && !printed.contains("9000"), "{printed}");
        for key in ["password", "database", "url", "keys", "port"] {
            assert!(printed.contains(key), "{printed}");
        }
    }

    // L9-F21 (review L13): any variable that is not Unicode stopped the
    // server, whoever's it was.
    #[test]
    fn a_variable_that_is_not_unicode_is_refused_only_when_it_is_ours() {
        #[cfg(unix)]
        let broken = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(vec![0xff]);
        #[cfg(windows)]
        let broken =
            <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[0xd800]);
        let variables = |name: &str| [(name.into(), broken.clone()), ("APP_A".into(), "1".into())];
        let read = |name| Config::new().variables(variables(name), "APP_").build::<Value>();
        assert_eq!(read("OTHER").unwrap(), serde_json::json!({ "a": "1" }));
        let refused = read("APP_KEY").unwrap_err().to_string();
        assert!(refused.contains("APP_KEY is not Unicode"), "{refused}");
    }

    // L9-F21: an error quoted the value it could not read.
    #[test]
    fn no_error_quotes_a_secret() {
        #[derive(Debug, Deserialize)]
        struct Only {
            #[expect(dead_code, reason = "only read")]
            password: Secret<u32>,
        }
        let wrong = Config::new().toml("password = \"hunter2\"").unwrap().build::<Only>();
        let wrong = wrong.unwrap_err().to_string();
        assert!(!wrong.contains("hunter2"), "{wrong}");
        let broken = Config::new().toml("a = 1\npassword = \"hunter2").unwrap_err().to_string();
        assert!(!broken.contains("hunter2") && broken.contains("line 2"), "{broken}");
    }

    #[test]
    fn a_dropped_secret_is_cleared() {
        struct Watched<'a>(&'a std::cell::Cell<bool>);
        impl Zeroize for Watched<'_> {
            fn zeroize(&mut self) {
                self.0.set(true);
            }
        }
        let cleared = std::cell::Cell::new(false);
        drop(Secret::new(Watched(&cleared)));
        assert!(cleared.get());
    }

    // L9-F21
    #[test]
    fn defaults_that_are_not_a_table_are_refused() {
        assert!(Config::new().defaults(&7).is_err());
        assert!(Config::new().defaults(&serde_json::json!({ "port": 1 })).is_ok());
    }
}
