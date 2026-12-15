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

/// A value that must not be logged: `Debug` and `Display` print
/// `[redacted]`, and reading it is an explicit [`Secret::expose`].
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    /// Wraps `value`.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The value, for the one place that needs it.
    pub const fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Secret<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self)
    }
}

/// Serializes as `"[redacted]"`, so a configuration dump cannot leak it.
impl<T> Serialize for Secret<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("[redacted]")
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

/// A configuration being layered.
#[derive(Debug, Clone, Default)]
pub struct Config {
    value: Map<String, Value>,
    sources: Vec<String>,
}

impl Config {
    /// No layers yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The defaults (typically the settings type's own default).
    ///
    /// # Errors
    ///
    /// They do not serialize as a table of settings (`L9-F21`; migration,
    /// 2026-11: this returns a `Result`).
    pub fn defaults(mut self, defaults: &impl Serialize) -> Result<Self, ConfigError> {
        match serde_json::to_value(defaults) {
            Ok(Value::Object(object)) => {
                merge(&mut self.value, object);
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
        let parsed: Value = toml::from_str(text).map_err(|error| ConfigError(error.to_string()))?;
        if let Value::Object(object) = parsed {
            merge(&mut self.value, object);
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
    #[must_use]
    pub fn env(self, prefix: &str) -> Self {
        self.pairs(std::env::vars(), prefix)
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
            set_path(&mut self.value, &path, Value::String(value.as_ref().to_owned()));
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
    /// A file in it cannot be read.
    pub fn secrets_dir(mut self, directory: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let directory = directory.as_ref();
        let Ok(entries) = std::fs::read_dir(directory) else { return Ok(self) };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || entry.path().is_dir() {
                continue;
            }
            let text = std::fs::read_to_string(entry.path())
                .map_err(|error| ConfigError(format!("{name}: {error}")))?;
            let path = name.split("__").map(str::to_lowercase).collect::<Vec<_>>();
            set_path(&mut self.value, &path, Value::String(text.trim().to_owned()));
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
    /// A value is missing or of the wrong type; the message names it.
    pub fn build<T: DeserializeOwned>(self) -> Result<T, ConfigError> {
        T::deserialize(Lenient(Value::Object(self.value)))
            .map_err(|error| ConfigError(error.to_string()))
    }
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

    // L9-F21
    #[test]
    fn defaults_that_are_not_a_table_are_refused() {
        assert!(Config::new().defaults(&7).is_err());
        assert!(Config::new().defaults(&serde_json::json!({ "port": 1 })).is_ok());
    }
}
