//! `rustnative.toml`: what a project says about itself.
//!
//! One file, one table, and every field either required or with an obvious
//! default. What is here is what the tooling needs and nothing else: the
//! application's identity (used for its state store, its single-instance
//! mutex, and — in Milestone 32 — its package), how it should be named to
//! a person, and which URL schemes it wants.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file a `rustnative` project is described by.
pub const FILE_NAME: &str = "rustnative.toml";

/// A problem with `rustnative.toml`, naming the field it is about.
#[derive(Debug)]
pub enum ConfigError {
    /// The file could not be read.
    Unreadable {
        /// Where it was looked for.
        path: PathBuf,
        /// Why reading failed.
        cause: std::io::Error,
    },
    /// The file is not valid TOML, or a field has the wrong type.
    Malformed {
        /// Where the file is.
        path: PathBuf,
        /// What the TOML parser said.
        cause: toml::de::Error,
    },
    /// A field's value cannot be used.
    Invalid {
        /// The field, as it is written in the file (`app.id`).
        field: &'static str,
        /// What is wrong with it.
        problem: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { path, cause } => {
                write!(f, "could not read {}: {cause}", path.display())
            }
            Self::Malformed { path, cause } => write!(f, "{}: {cause}", path.display()),
            Self::Invalid { field, problem } => write!(f, "{field}: {problem}"),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable { cause, .. } => Some(cause),
            Self::Malformed { cause, .. } => Some(cause),
            Self::Invalid { .. } => None,
        }
    }
}

/// A project's `rustnative.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The version of this file: 1, which it also is without one.
    /// [`Config::load`] refuses another before it reads the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<u32>,
    /// What the application is.
    pub app: App,
    /// Development resources (`[resources.<name>]`), provisioned by
    /// `rustnative dev` when absent and handed to the application as
    /// `RUSTNATIVE_RESOURCE_<NAME>` (`rustnative_core::dev::resource`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub resources: std::collections::BTreeMap<String, Resource>,
    /// Localization (`[i18n]`, Milestone 46).
    #[serde(default, skip_serializing_if = "I18n::is_default")]
    pub i18n: I18n,
    /// The style file (`[style] file = "…"`, Milestone 58), which the build
    /// compiles into the application's theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<Style>,
    /// What the native package declares (`[package]`, Milestone 50).
    #[serde(default, skip_serializing_if = "Package::is_empty")]
    pub package: Package,
    /// The key desktop updates are signed with (`[update]`, Milestone 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<Update>,
    /// The web platform (`[web]`, Web milestone J).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<crate::web::WebConfig>,
    /// The Android platform (`[android]`, Milestone 35).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android: Option<Android>,
    /// The macOS platform (`[macos]`, Milestone 33).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macos: Option<Macos>,
}

/// The `[macos]` table: what the application bundle declares beyond
/// `[app]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Macos {
    /// The bundle's identifier, when it is not `app.id` (by default it is
    /// `app.id` with every `_` made `-`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// The oldest macOS it runs on (at least `14.0`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_system: Option<String>,
    /// What kind of application it is, as the Mac App Store names it
    /// (`public.app-category.productivity`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The processors it is built for (`aarch64`, `x86_64`); both by default,
    /// in one file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    /// Whether it runs in the App Sandbox, which the Mac App Store asks for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sandbox: bool,
    /// Why it uses what the person is asked for (`camera = "To scan a
    /// receipt"`), for `camera`, `microphone`, `location`, `contacts`,
    /// `photos`, and `bluetooth`. The system shows the reason as it asks; an
    /// application without one may not ask.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub usage: std::collections::BTreeMap<String, String>,
    /// More entitlements, by Apple's names
    /// (`"com.apple.security.network.client" = true`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub entitlements: std::collections::BTreeMap<String, serde_json::Value>,
    /// More of `Info.plist`, by Apple's names: document types, say.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub info_plist: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Macos {
    fn validate(&self) -> Result<(), ConfigError> {
        use crate::package::macos;

        let part = |c: char| c.is_ascii_alphanumeric() || c == '-';
        invalid_if(
            self.bundle_id.as_ref().is_some_and(|id| {
                !id.contains('.') || id.split('.').any(|it| it.is_empty() || !it.chars().all(part))
            }),
            "macos.bundle-id",
            "must be two or more parts of ASCII letters, digits, and `-`, with a `.` between them",
        )?;
        let (major, minor) = macos::OLDEST_SYSTEM;
        let runs = |system: &String| {
            let numbers: Option<Vec<u32>> = system.split('.').map(|it| it.parse().ok()).collect();
            numbers.is_some_and(|it| it.len() <= 3 && it >= vec![major, minor])
        };
        invalid_if(
            self.minimum_system.as_ref().is_some_and(|system| !runs(system)),
            "macos.minimum-system",
            format!("must be a version of macOS, {major}.{minor} or newer"),
        )?;
        let known = |it: &String| macos::ARCHITECTURES.contains(&it.as_str());
        invalid_if(
            !self.architectures.iter().all(known),
            "macos.architectures",
            "names a processor that no Mac has: they are aarch64 and x86_64",
        )?;
        if let Some(name) = self.usage.keys().find(|it| macos::permissions().all(|one| one != *it))
        {
            let all = macos::permissions().collect::<Vec<_>>().join(", ");
            return Err(ConfigError::Invalid {
                field: "macos.usage",
                problem: format!("`{name}` is no permission of macOS: they are {all}"),
            });
        }
        invalid_if(
            self.usage.values().any(|reason| reason.trim().is_empty()),
            "macos.usage",
            "holds an empty reason, which the person would be shown",
        )
    }
}

/// The `[android]` table: what the generated Android project declares
/// beyond `[app]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Android {
    /// The application id, when `app.id` is not one Android accepts as it
    /// is (by default it is `app.id` with every `-` made `_`).
    #[serde(default)]
    pub application_id: Option<String>,
    /// The oldest API level it runs on (at least 26).
    #[serde(default)]
    pub min_sdk: Option<u32>,
    /// The API level it targets.
    #[serde(default)]
    pub target_sdk: Option<u32>,
    /// The ABIs it ships (`arm64-v8a`, `armeabi-v7a`, `x86_64`, `x86`);
    /// all four by default.
    #[serde(default)]
    pub abis: Vec<String>,
    /// Permissions it uses (`android.permission.CAMERA`).
    #[serde(default)]
    pub permissions: Vec<String>,
    /// MIME types it accepts shares of (`text/plain`, `image/*`).
    #[serde(default)]
    pub share_types: Vec<String>,
    /// Home-screen widgets.
    #[serde(default)]
    pub widgets: Vec<AndroidSurface>,
    /// Quick-settings tiles.
    #[serde(default)]
    pub tiles: Vec<AndroidSurface>,
    /// Asset packs in the bundle.
    #[serde(default)]
    pub asset_packs: Vec<AndroidAssetPack>,
    /// The application's own Java sources (a directory, relative to the
    /// project), compiled into the APK beside the host library — a host
    /// application embedding `RustNativeView`, say.
    #[serde(default)]
    pub java_sources: Option<PathBuf>,
    /// The application's own launcher activity (a class in
    /// `java-sources`), in place of `RnActivity`.
    #[serde(default)]
    pub launcher: Option<String>,
    /// The release keystore.
    #[serde(default)]
    pub keystore: Option<AndroidKeystore>,
    /// The version code, when `app.version` gives none: a pre-release, or
    /// a part beyond `2099.999.999` (`rustnative_build::android::version_code`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u32>,
    /// Whether Android backs the application's data up (cloud backup and
    /// device-to-device transfer). Off by default: the persisted state and
    /// the stores stay on the device.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_backup: bool,
}

/// A widget or tile (`[[android.widgets]]`, `[[android.tiles]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AndroidSurface {
    /// Its id, as the application names it.
    pub id: String,
    /// What people see it called.
    pub label: String,
}

/// An asset pack (`[[android.asset-packs]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AndroidAssetPack {
    /// Its module name.
    pub name: String,
    /// `install-time`, `fast-follow`, or `on-demand`.
    pub delivery: String,
    /// The folder, relative to the project, whose files it carries.
    pub path: PathBuf,
}

/// The release keystore (`[android.keystore]`): where it is and which
/// environment variables hold its passwords. The passwords themselves never
/// appear in the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AndroidKeystore {
    /// The keystore file (absolute, or relative to the project).
    pub store: PathBuf,
    /// The key's alias.
    pub alias: String,
    /// The environment variable with the store's password.
    pub store_password_env: String,
    /// The environment variable with the key's password.
    pub key_password_env: String,
}

/// The `[package]` table: what goes into the generated native project
/// files, which are build outputs and never edited by hand (`C63`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Package {
    /// MSIX capabilities (`internetClient`, `webcam`, `microphone`).
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl Package {
    fn is_empty(&self) -> bool {
        self.capabilities.is_empty()
    }
}

/// The `[update]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Update {
    /// The publisher's Ed25519 public key, hex (`rustnative update keygen`
    /// prints it); installed copies trust only updates it signed.
    pub public_key: String,
}

/// The `[style]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Style {
    /// The style file, relative to the project (`app.css` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The backends the application is realized on (`targets = ["windows",
    /// "web"]`): `classes!` and `styles!` reject a property any of them
    /// cannot realize, whatever machine compiles the project. Without it,
    /// the native backend of the operating system compiled for is checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
}

impl Style {
    /// Every name `targets` may hold: the shipped backends, then the
    /// planned ones (accepted, and checked once their tables exist).
    pub const TARGETS: &'static [&'static str] = &[
        "windows", "linux", "android", "web", "headless", "tui", "macos", "ios", "ipados",
        "embedded",
    ];
}

/// The `[i18n]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct I18n {
    /// The locale messages are written in first (`locales/<source>.ftl`).
    #[serde(default = "I18n::default_source")]
    pub source: String,
    /// Literal texts `rustnative i18n lint` accepts untranslated (a brand
    /// name, a symbol).
    #[serde(default)]
    pub allow: Vec<String>,
}

impl I18n {
    fn default_source() -> String {
        "en".to_owned()
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for I18n {
    fn default() -> Self {
        Self { source: Self::default_source(), allow: Vec::new() }
    }
}

/// One development resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Resource {
    /// What it is.
    pub kind: ResourceKind,
    /// A file or folder, relative to the project, it starts as a copy of.
    #[serde(default)]
    pub seed: Option<PathBuf>,
}

/// What a development resource is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResourceKind {
    /// A folder (a local stand-in for a bucket, a data directory).
    Directory,
    /// A file (a local database file, a settings file).
    File,
}

/// The `[app]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct App {
    /// The Cargo package name, and the executable's name.
    pub name: String,
    /// The application's stable identity: its state store's folder, its
    /// single-instance mutex, and its package identity.
    pub id: String,
    /// The name shown to people, which may contain anything.
    pub display_name: String,
    /// The version, as `major.minor.patch`.
    pub version: String,
    /// Who publishes it — an X.500 name for signing (Milestone 32).
    #[serde(default)]
    pub publisher: Option<String>,
    /// One sentence about the application.
    #[serde(default)]
    pub description: Option<String>,
    /// An icon, relative to the project root.
    #[serde(default)]
    pub icon: Option<PathBuf>,
    /// URL schemes the application handles (`myapp`, for `myapp://…`).
    #[serde(default)]
    pub url_schemes: Vec<String>,
}

impl Config {
    /// Reads and validates the `rustnative.toml` in `directory`.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] naming the file or the field that is wrong.
    pub fn load(directory: &Path) -> Result<Self, ConfigError> {
        let path = directory.join(FILE_NAME);
        let text = std::fs::read_to_string(&path)
            .map_err(|cause| ConfigError::Unreadable { path: path.clone(), cause })?;
        let mut config = Self::parse(&text, path)?;
        for path in config.paths() {
            *path = directory.join(&*path);
        }
        Ok(config)
    }

    /// Reads and validates `text`, which is that of the file at `path`.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] naming the file or the field that is wrong.
    pub fn parse(text: &str, path: PathBuf) -> Result<Self, ConfigError> {
        let malformed = |cause| ConfigError::Malformed { path, cause };
        // Before the fields: a later version's are not this one's.
        if let Ok(table) = text.parse::<toml::Table>() {
            rustnative_style::schema::check(FILE_NAME, table.get("schema")).map_err(|error| {
                ConfigError::Invalid { field: "schema", problem: error.to_string() }
            })?;
        }
        let config: Self = toml::from_str(text).map_err(malformed)?;
        config.validate()?;
        Ok(config)
    }

    /// Every path the file can name. [`Config::load`] makes each one a path
    /// from the project's folder, so whoever reads it uses it as it is.
    /// (`[style] file` is not here: the build script reads it too, and
    /// `rustnative_build::styles::style_path` is where both do.)
    fn paths(&mut self) -> Vec<&mut PathBuf> {
        let mut paths: Vec<&mut PathBuf> = self.app.icon.iter_mut().collect();
        paths.extend(self.resources.values_mut().filter_map(|resource| resource.seed.as_mut()));
        if let Some(android) = &mut self.android {
            paths.extend(&mut android.java_sources);
            paths.extend(android.asset_packs.iter_mut().map(|pack| &mut pack.path));
            paths.extend(android.keystore.iter_mut().map(|keystore| &mut keystore.store));
        }
        paths
    }

    /// Checks every field's value.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for the first field that cannot be used.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let app = &self.app;
        invalid_if(
            app.name.is_empty()
                || !app.name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
            "app.name",
            "must be a Cargo package name: ASCII letters, digits, `-`, and `_`",
        )?;
        // The rule the running application checks too
        // (`rustnative_host::AppIdentity::new`), so a project accepted here
        // never fails to start (L5-F1).
        rustnative_core::app_id::check(&app.id).map_err(|reason| ConfigError::Invalid {
            field: "app.id",
            problem: format!("{reason}: a reverse domain name like `com.example.app`"),
        })?;
        invalid_if(app.display_name.trim().is_empty(), "app.display-name", "must not be empty")?;
        if let Some(style) = &self.style {
            invalid_if(
                style.targets.iter().any(|target| !Style::TARGETS.contains(&target.as_str())),
                "style.targets",
                "names a target that does not exist: the targets are windows, linux, android, \
                 web, headless, macos, ios, ipados, tui, and embedded",
            )?;
        }
        let parts = app.version.split('.').collect::<Vec<_>>();
        invalid_if(
            parts.len() != 3
                || parts
                    .iter()
                    .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit())),
            "app.version",
            "must be `major.minor.patch`, all numbers",
        )?;
        self.refuse_control_characters()?;
        self.macos.as_ref().map_or(Ok(()), Macos::validate)?;
        for scheme in &app.url_schemes {
            invalid_if(
                scheme.is_empty()
                    || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    || !scheme.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.')
                    }),
                "app.url-schemes",
                format!("`{scheme}` is not a URL scheme: lower-case, starting with a letter"),
            )?;
        }
        Ok(())
    }

    /// Refuses a line break, a tab, or any other control character in every
    /// text the file holds. Each of them ends up as one line, field, or
    /// attribute of some file `rustnative` generates (a Debian `control`, a
    /// `.PKGINFO`, a desktop entry, a manifest), where a line break would
    /// start another. `[web] pwa` is the application's own data, which
    /// `rustnative` puts nowhere.
    fn refuse_control_characters(&self) -> Result<(), ConfigError> {
        fn found(value: &serde_json::Value, path: &str) -> Option<String> {
            use serde_json::Value;
            let join = |key: &str| {
                if path.is_empty() { key.to_owned() } else { format!("{path}.{key}") }
            };
            match value {
                Value::String(text) => text.contains(char::is_control).then(|| path.to_owned()),
                Value::Array(values) => values.iter().find_map(|value| found(value, path)),
                Value::Object(fields) => fields.iter().find_map(|(key, value)| {
                    let path = join(key);
                    if path == "web.pwa" {
                        None
                    } else if key.contains(char::is_control) {
                        Some(path)
                    } else {
                        found(value, &path)
                    }
                }),
                _ => None,
            }
        }
        let fields = serde_json::to_value(self).map_err(|cause| ConfigError::Invalid {
            field: FILE_NAME,
            problem: cause.to_string(),
        })?;
        match found(&fields, "") {
            None => Ok(()),
            Some(field) => Err(ConfigError::Invalid {
                field: FILE_NAME,
                problem: format!(
                    "`{}` holds a control character (a line break or a tab)",
                    field.escape_debug()
                ),
            }),
        }
    }

    /// A starting `rustnative.toml` for a new project called `name`.
    #[must_use]
    pub fn template(name: &str) -> Self {
        Self {
            schema: Some(rustnative_style::schema::SCHEMA),
            app: App {
                name: name.to_owned(),
                id: format!("com.example.{}", name.replace(['-', '_'], "")),
                display_name: name.to_owned(),
                version: "0.1.0".to_owned(),
                publisher: Some("CN=Example".to_owned()),
                description: Some(format!("{name}, a Rust Native application")),
                icon: None,
                url_schemes: Vec::new(),
            },
            resources: std::collections::BTreeMap::new(),
            i18n: I18n::default(),
            style: None,
            package: Package::default(),
            update: None,
            web: None,
            android: None,
            macos: None,
        }
    }
}

fn invalid_if(
    wrong: bool,
    field: &'static str,
    problem: impl Into<String>,
) -> Result<(), ConfigError> {
    if wrong { Err(ConfigError::Invalid { field, problem: problem.into() }) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(body: &str) -> Result<Config, ConfigError> {
        Config::parse(body, PathBuf::from(FILE_NAME))
    }

    const GOOD: &str = r#"
[app]
name = "demo"
id = "com.example.demo"
display-name = "Demo"
version = "1.2.3"
url-schemes = ["demo"]
"#;

    #[test]
    fn a_minimal_file_parses_and_validates() {
        let config = config(GOOD).expect("valid");
        assert_eq!(config.app.name, "demo");
        assert_eq!(config.app.url_schemes, vec!["demo".to_owned()]);
        assert_eq!(config.app.publisher, None, "optional fields stay unset");
    }

    #[test]
    fn every_invalid_field_is_named() {
        let cases = [
            ("name = \"demo\"", "name = \"not a name\"", "app.name"),
            ("id = \"com.example.demo\"", "id = \"nodots\"", "app.id"),
            // L5-F1: the id the running application would refuse.
            ("id = \"com.example.demo\"", "id = \"con.example\"", "app.id"),
            ("id = \"com.example.demo\"", "id = \"com.1example\"", "app.id"),
            ("display-name = \"Demo\"", "display-name = \"  \"", "app.display-name"),
            ("version = \"1.2.3\"", "version = \"1.2\"", "app.version"),
            ("url-schemes = [\"demo\"]", "url-schemes = [\"Demo!\"]", "app.url-schemes"),
        ];
        for (from, to, field) in cases {
            let broken = GOOD.replace(from, to);
            match config(&broken) {
                Err(ConfigError::Invalid { field: named, .. }) => assert_eq!(named, field),
                other => panic!("{to} should have been refused as {field}, got {other:?}"),
            }
        }
    }

    #[test]
    fn what_macos_would_refuse_is_named() {
        for (line, field) in [
            ("bundle-id = \"demo\"", "macos.bundle-id"),
            ("bundle-id = \"com..demo\"", "macos.bundle-id"),
            ("bundle-id = \"com.example.my_app\"", "macos.bundle-id"),
            ("minimum-system = \"13.6\"", "macos.minimum-system"),
            ("minimum-system = \"14.\"", "macos.minimum-system"),
            ("minimum-system = \"14.0.0.1\"", "macos.minimum-system"),
            ("architectures = [\"arm64\"]", "macos.architectures"),
            ("usage = { smell = \"To smell\" }", "macos.usage"),
            ("usage = { camera = \" \" }", "macos.usage"),
        ] {
            match config(&format!("{GOOD}[macos]\n{line}\n")) {
                Err(ConfigError::Invalid { field: named, .. }) => {
                    assert_eq!(named, field, "{line}");
                }
                other => panic!("{line} should have been refused as {field}, got {other:?}"),
            }
        }
        let good = "[macos]\nbundle-id = \"com.example.My-App\"\nminimum-system = \"15\"\n\
                    architectures = [\"x86_64\"]\nusage = { camera = \"To scan a receipt\" }\n";
        let macos = config(&format!("{GOOD}{good}")).unwrap().macos.unwrap();
        assert_eq!(macos.minimum_system.as_deref(), Some("15"));
        assert_eq!(macos.usage["camera"], "To scan a receipt");
    }

    // L10-F8, L10-F16 (3): one check for every text, whatever it is
    // written into.
    #[test]
    fn a_line_break_in_any_text_is_refused() {
        for (extra, field) in [
            ("publisher = \"CN=A\\nDepends: evil\"", "app.publisher"),
            ("description = \"\"\"a\nb\"\"\"", "app.description"),
            ("[package]\ncapabilities = [\"a\\tb\"]", "package.capabilities"),
            ("[[android.widgets]]\nid = \"w\"\nlabel = \"a\\u0007\"", "android.widgets.label"),
        ] {
            let error = config(&format!("{GOOD}{extra}\n")).unwrap_err().to_string();
            assert!(error.contains(field) && error.contains("control character"), "{error}");
        }
        let pwa = "[web]\npwa = { description = \"two\\nlines\" }";
        assert!(config(&format!("{GOOD}{pwa}\n")).is_ok(), "the application's own data");
    }

    // Task 9.3: a name is one folder's, never a path.
    #[test]
    fn a_name_that_is_a_path_is_refused() {
        for name in ["../../x", "a/b", "a\\\\b", "..", ".", "C:x", "/x", ""] {
            let broken = GOOD.replace("name = \"demo\"\nid", &format!("name = \"{name}\"\nid"));
            assert!(config(&broken).is_err(), "{name:?} was accepted");
        }
    }

    #[test]
    fn an_unknown_field_is_refused_rather_than_ignored() {
        let extra = format!("{GOOD}oops = true\n");
        assert!(matches!(config(&extra), Err(ConfigError::Malformed { .. })));
    }

    // OWED Task 1.9: a file of a later version is refused for being one, not
    // for the first key this version does not know.
    #[test]
    fn a_file_of_another_schema_is_refused_before_its_fields() {
        assert_eq!(config(GOOD).unwrap().schema, None);
        assert_eq!(config(&format!("schema = 1\n{GOOD}")).unwrap().schema, Some(1));
        for (schema, said) in [("2", "schema 2"), ("0", "schema 0"), ("\"1\"", "schema \"1\"")] {
            let error = config(&format!("schema = {schema}\nlater = true\n")).unwrap_err();
            assert!(matches!(error, ConfigError::Invalid { field: "schema", .. }), "{error}");
            let error = error.to_string();
            assert!(error.contains(said) && error.contains("reads schema 1"), "{error}");
        }
    }

    #[test]
    fn a_template_validates_and_round_trips() {
        let template = Config::template("my-app");
        template.validate().expect("the template must be valid");
        let text = toml::to_string_pretty(&template).expect("serializable");
        assert!(text.starts_with("schema = 1\n"), "{text}");
        assert_eq!(config(&text).expect("re-parses"), template);
    }

    // L10.14: every path, set to something other than its default, reaches
    // each command that uses it as a path from the project's folder,
    // wherever the command runs.
    #[test]
    fn every_configured_path_is_read_from_the_projects_folder() {
        let root = std::env::temp_dir().join(format!("rn-paths-{}", std::process::id()));
        crate::error::clear_directory(&root).unwrap();
        for folder in ["src/deep", "art", "keys", "platform/java", "packs/maps", "seeds", "style"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let toml = r#"
[style]
file = "style/brand.css"
[resources.notes]
kind = "file"
seed = "seeds/notes.db"
[android]
java-sources = "platform/java"
[[android.asset-packs]]
name = "maps"
delivery = "on-demand"
path = "packs/maps"
[android.keystore]
store = "keys/upload.jks"
alias = "upload"
store-password-env = "A"
key-password-env = "B"
"#;
        let app = GOOD.replace("version =", "icon = \"art/mark.png\"\nversion =");
        std::fs::write(root.join(FILE_NAME), format!("{app}{toml}")).unwrap();
        std::fs::write(root.join("seeds/notes.db"), "seed").unwrap();
        std::fs::write(root.join("style/brand.css"), "").unwrap();

        let project = crate::project::Project::find(&root.join("src/deep")).unwrap();
        let mut config = project.config.clone();
        let named = config.paths().into_iter().map(|path| path.clone()).collect::<Vec<_>>();
        let wanted =
            ["art/mark.png", "seeds/notes.db", "platform/java", "packs/maps", "keys/upload.jks"];
        assert_eq!(named, wanted.map(|path| root.join(path)));
        // A path field added to the file is one of `paths`.
        let source = include_str!("config.rs").split("impl Config {").next().unwrap();
        let fields = source
            .lines()
            .filter(|line| line.trim_start().starts_with("pub ") && line.contains("PathBuf"));
        assert_eq!(fields.count(), wanted.len());

        // Packaging, the development loop, and the style file's readers.
        let options = crate::package::android::Options::default();
        let android = crate::package::android::describe(&project.config, "demo", &options).unwrap();
        assert_eq!(Path::new(&android.signing.unwrap().store), root.join("keys/upload.jks"));
        let provisioned = crate::dev::provision(&project).unwrap();
        assert_eq!(std::fs::read_to_string(&provisioned[0].1).unwrap(), "seed");
        let style = rustnative_build::styles::style_path(&project.root).unwrap();
        assert_eq!(style, root.join("style/brand.css"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    mod property {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn any_edit_of_a_config_file_is_read_or_refused_without_a_panic(
                edits in prop::collection::vec((any::<prop::sample::Index>(), any::<bool>(), r"\PC{0,24}"), 0..6),
            ) {
                // `rustnative.toml`, which `fuzz/`'s `config` target reads
                // too. Each edit replaces a line's value or inserts a line,
                // starting from the template.
                let template = toml::to_string_pretty(&Config::template("demo")).expect("serializable");
                let mut lines: Vec<String> = template.lines().map(str::to_owned).collect();
                for (at, replace, text) in edits {
                    let at = at.index(lines.len() + 1);
                    match lines.get_mut(at) {
                        Some(line) if replace => {
                            let key = line.split_once('=').map_or("", |(key, _)| key).to_owned();
                            *line = format!("{key}= {text}");
                        }
                        _ => lines.insert(at, text),
                    }
                }
                #[expect(clippy::let_underscore_must_use, reason = "the property is that any input is read or refused without a panic")]
                let _ = config(&lines.join("\n"));
            }
        }
    }
}
