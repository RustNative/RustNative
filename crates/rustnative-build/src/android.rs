//! The Android project an application is packaged through (`PLAN.md`
//! Milestone 35: "packaging: Gradle with the SDK and NDK, a manifest
//! generated from `rustnative.toml`, signing, and APK/AAB output").
//!
//! [`AndroidProject::files`] writes everything Gradle needs except the
//! compiled libraries and the backend's Java host library, which
//! `rustnative package android` copies in: the settings and build scripts,
//! the manifest (activities, deep-link and share filters, the widget
//! receiver and tile service, the permissions the application declares),
//! the theme, and the strings. The files are build outputs, regenerated on
//! every build and never edited by hand (`C63`); the same input writes the
//! same bytes.
//!
//! Every string from `rustnative.toml` is escaped for the file it lands in
//! (XML, or a single-quoted Groovy string), and every name that becomes a
//! path, a Gradle project, a resource, or a component is checked first:
//! [`AndroidProject::files`] refuses a project it cannot write faithfully
//! rather than writing a different one (L2-F20).
//!
//! Two choices are explicit, with safe defaults:
//!
//! - **Backup is off** unless `allow_backup` is set: the persisted state and
//!   the SQLite stores would otherwise go to cloud backup and to a new
//!   device. Off means `android:allowBackup="false"` and data-extraction
//!   rules that exclude every domain from both (Android 12 still transfers
//!   an application's data device to device when only `allowBackup` is
//!   false) (L2-F19).
//! - **The version code** is `major·1 000 000 + minor·1 000 + patch + 1`,
//!   which grows with every release version; a pre-release, or a part
//!   beyond what the scheme holds, needs an explicit `version_code`, since
//!   no formula keeps `1.3.0-beta.2` below `1.3.0` and both distinct
//!   (L2-F18).

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::fmt::Write as _;

/// What in a project cannot be written as it is ([`AndroidProject::files`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AndroidError {
    /// More widgets or tiles than [`SURFACE_SLOTS`].
    TooManySurfaces,
    /// Two widgets whose ids become the same resource name.
    SharedResourceName {
        /// The first widget's id.
        first: String,
        /// The second widget's id.
        second: String,
    },
    /// An asset pack's name is not a Gradle project name.
    AssetPackName(String),
    /// An asset pack's delivery is not one.
    AssetPackDelivery {
        /// The pack's name.
        name: String,
        /// Its delivery.
        delivery: String,
    },
    /// A password variable is not an environment variable's name.
    PasswordVariable(String),
    /// An explicit version code that Google Play does not accept.
    VersionCode(u32),
    /// This version is a pre-release, which no version code orders.
    PreRelease(String),
    /// This version is not `major.minor.patch`.
    NotAVersion(String),
    /// A part of this version is beyond what a version code holds.
    VersionTooLarge(String),
}

/// What to do about a version that gives no version code.
const EXPLICIT: &str = "set the version code explicitly ([android] version-code)";

impl std::fmt::Display for AndroidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManySurfaces => write!(
                f,
                "an application may declare at most {SURFACE_SLOTS} widgets and {SURFACE_SLOTS} tiles"
            ),
            Self::SharedResourceName { first, second } => write!(
                f,
                "widgets `{first}` and `{second}` would share the resource name `rn_widget_{}`",
                resource_name(second)
            ),
            Self::AssetPackName(name) => {
                write!(f, "asset pack `{name}`: a name is a letter, then letters, digits, and `_`")
            }
            Self::AssetPackDelivery { name, delivery } => write!(
                f,
                "asset pack `{name}`: delivery `{delivery}` is not install-time, fast-follow, or on-demand"
            ),
            Self::PasswordVariable(variable) => {
                write!(f, "`{variable}` is not an environment variable's name")
            }
            Self::VersionCode(code) => write!(
                f,
                "[android] version-code {code} is outside 1..={MAX_VERSION_CODE}, the codes Google \
                 Play accepts"
            ),
            Self::PreRelease(version) => {
                write!(f, "version `{version}` is a pre-release: {EXPLICIT}")
            }
            Self::NotAVersion(version) => {
                write!(f, "version `{version}` is not major.minor.patch: {EXPLICIT}")
            }
            Self::VersionTooLarge(version) => {
                write!(f, "version `{version}` is beyond 2099.999.999 in some part: {EXPLICIT}")
            }
        }
    }
}

impl std::error::Error for AndroidError {}

/// A home-screen widget the application declares (`[[android.widgets]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidWidget {
    /// Its id (`SurfaceCommand::UpdateWidget`'s `id`).
    pub id: String,
    /// What the widget picker calls it.
    pub label: String,
}

/// A quick-settings tile the application declares (`[[android.tiles]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidTile {
    /// Its id (`SurfaceCommand::UpdateTile`'s `id`).
    pub id: String,
    /// What the tile shows before the application updates it.
    pub label: String,
}

/// An asset pack in the application bundle (`[[android.asset-packs]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidAssetPack {
    /// Its module name.
    pub name: String,
    /// `install-time`, `fast-follow`, or `on-demand`.
    pub delivery: String,
}

/// Release signing: where the keystore is, and which environment variables
/// hold its passwords — never the passwords themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidSigning {
    /// The keystore file (absolute, or relative to the generated project).
    pub store: String,
    /// The key's alias.
    pub alias: String,
    /// The environment variable holding the store's password.
    pub store_password_env: String,
    /// The environment variable holding the key's password.
    pub key_password_env: String,
}

/// How many widgets, and how many tiles, an application may declare: each
/// needs a component of its own, and the host library has this many
/// (`RnWidgetProvider.Slot0`…, `RnTileService.Slot0`…).
pub const SURFACE_SLOTS: usize = 4;

/// Everything the generated project depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidProject {
    /// The application id (`com.example.notes`).
    pub application_id: String,
    /// The name shown to people.
    pub label: String,
    /// The version people see.
    pub version_name: String,
    /// The version Android compares, when it is not computed from
    /// `version_name` ([`version_code`]).
    pub version_code: Option<u32>,
    /// Whether Android backs the application's data up (cloud backup and
    /// device-to-device transfer). Off by default.
    pub allow_backup: bool,
    /// The Rust library's name: `lib<name>.so` in `jniLibs`.
    pub library: String,
    /// The oldest API level it runs on.
    pub min_sdk: u32,
    /// The API level it is built against and targets.
    pub target_sdk: u32,
    /// URL schemes it opens (`notes` for `notes://…`).
    pub url_schemes: Vec<String>,
    /// MIME types it accepts shares of (empty: not a share target).
    pub share_types: Vec<String>,
    /// Permissions it uses (`android.permission.CAMERA`).
    pub permissions: Vec<String>,
    /// Home-screen widgets.
    pub widgets: Vec<AndroidWidget>,
    /// Quick-settings tiles.
    pub tiles: Vec<AndroidTile>,
    /// Asset packs (in an application bundle).
    pub asset_packs: Vec<AndroidAssetPack>,
    /// Release signing, when the application has a keystore.
    pub signing: Option<AndroidSigning>,
    /// Whether the project carries the device suite's instrumentation.
    pub instrumentation: bool,
    /// Whether an icon is copied into `res/mipmap-*` (`ic_launcher`).
    pub icon: bool,
    /// The Android Gradle Plugin version.
    pub gradle_plugin: String,
    /// The application's own launcher activity (a host application that
    /// embeds `RustNativeView`), in place of `RnActivity`.
    pub launcher: Option<String>,
    /// The NDK the libraries were built with (`ndkVersion`), so the
    /// Android Gradle Plugin strips their symbols with it.
    pub ndk_version: Option<String>,
}

/// The configuration changes the activity handles itself — every one,
/// so the application outlives rotation, night mode, font scale, locale,
/// and resizing in place (`lifecycle.rs`).
pub const CONFIG_CHANGES: &str = "orientation|screenSize|smallestScreenSize|screenLayout|keyboard|keyboardHidden|navigation|uiMode|fontScale|locale|layoutDirection|density|touchscreen|colorMode|mcc|mnc|fontWeightAdjustment";

impl AndroidProject {
    /// A project for `application_id` with the defaults the backend
    /// supports: API 26 to 35, no extras.
    #[must_use]
    pub fn new(application_id: &str, label: &str, version: &str, library: &str) -> Self {
        Self {
            application_id: application_id_from(application_id),
            label: label.to_owned(),
            version_name: version.to_owned(),
            version_code: None,
            allow_backup: false,
            library: library.replace('-', "_"),
            min_sdk: 26,
            target_sdk: 35,
            url_schemes: Vec::new(),
            share_types: Vec::new(),
            permissions: Vec::new(),
            widgets: Vec::new(),
            tiles: Vec::new(),
            asset_packs: Vec::new(),
            signing: None,
            instrumentation: false,
            icon: false,
            gradle_plugin: "8.7.3".to_owned(),
            launcher: None,
            ndk_version: None,
        }
    }

    /// Every generated file, as a path relative to the project and its
    /// contents.
    ///
    /// # Errors
    ///
    /// What in the project cannot be written as it is: more widgets or
    /// tiles than [`SURFACE_SLOTS`], two widgets whose resource names are
    /// the same, an asset pack whose name is not a Gradle project name or
    /// whose delivery is unknown, a password variable that is not an
    /// environment variable's name, or a version with no version code.
    pub fn files(&self) -> Result<Vec<(String, String)>, AndroidError> {
        let version_code = self.check()?;
        let plugin = groovy(&self.gradle_plugin);
        let mut files = vec![
            ("settings.gradle".to_owned(), self.settings()),
            ("build.gradle".to_owned(), format!("plugins {{\n    id 'com.android.application' version {plugin} apply false\n    id 'com.android.asset-pack' version {plugin} apply false\n}}\n")),
            ("gradle.properties".to_owned(), "org.gradle.jvmargs=-Xmx2g -Dfile.encoding=UTF-8\nandroid.useAndroidX=false\nandroid.nonTransitiveRClass=true\n".to_owned()),
            ("app/build.gradle".to_owned(), self.app_build(version_code)),
            ("app/src/main/AndroidManifest.xml".to_owned(), self.manifest()),
            ("app/src/main/res/values/strings.xml".to_owned(), self.strings()),
            ("app/src/main/res/values/styles.xml".to_owned(), theme("@android:style/Theme.DeviceDefault.Light.NoActionBar")),
            ("app/src/main/res/values-night/styles.xml".to_owned(), theme("@android:style/Theme.DeviceDefault.NoActionBar")),
        ];
        if !self.allow_backup {
            files.push((
                "app/src/main/res/xml/rn_data_extraction_rules.xml".to_owned(),
                DATA_EXTRACTION_RULES.to_owned(),
            ));
        }
        if self.instrumentation {
            files.push((
                "app/src/main/res/xml/rn_loopback_cleartext.xml".to_owned(),
                LOOPBACK_CLEARTEXT.to_owned(),
            ));
        }
        if !self.widgets.is_empty() {
            files.push((
                "app/src/main/res/layout/rn_widget.xml".to_owned(),
                WIDGET_LAYOUT.to_owned(),
            ));
            for widget in &self.widgets {
                files.push((
                    format!("app/src/main/res/xml/rn_widget_{}.xml", resource_name(&widget.id)),
                    widget_info(widget),
                ));
            }
        }
        for pack in &self.asset_packs {
            files.push((format!("{}/build.gradle", pack.name), format!("plugins {{\n    id 'com.android.asset-pack'\n}}\n\nassetPack {{\n    packName = {}\n    dynamicDelivery {{\n        deliveryType = {}\n    }}\n}}\n", groovy(&pack.name), groovy(&pack.delivery))));
        }
        Ok(files)
    }

    /// Refuses what [`files`](Self::files) cannot write faithfully; returns
    /// the version code.
    fn check(&self) -> Result<u32, AndroidError> {
        if self.widgets.len() > SURFACE_SLOTS || self.tiles.len() > SURFACE_SLOTS {
            return Err(AndroidError::TooManySurfaces);
        }
        let mut names = std::collections::BTreeMap::new();
        for widget in &self.widgets {
            if let Some(other) = names.insert(resource_name(&widget.id), &widget.id) {
                return Err(AndroidError::SharedResourceName {
                    first: other.clone(),
                    second: widget.id.clone(),
                });
            }
        }
        for pack in &self.asset_packs {
            // A Gradle project and a directory of the generated project.
            let mut chars = pack.name.chars();
            if !chars.next().is_some_and(|first| first.is_ascii_alphabetic())
                || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(AndroidError::AssetPackName(pack.name.clone()));
            }
            if !matches!(pack.delivery.as_str(), "install-time" | "fast-follow" | "on-demand") {
                return Err(AndroidError::AssetPackDelivery {
                    name: pack.name.clone(),
                    delivery: pack.delivery.clone(),
                });
            }
        }
        if let Some(signing) = &self.signing {
            for variable in [&signing.store_password_env, &signing.key_password_env] {
                let mut chars = variable.chars();
                if !chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                    || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(AndroidError::PasswordVariable(variable.clone()));
                }
            }
        }
        match self.version_code {
            None => version_code(&self.version_name),
            Some(code @ 1..=MAX_VERSION_CODE) => Ok(code),
            Some(code) => Err(AndroidError::VersionCode(code)),
        }
    }

    fn settings(&self) -> String {
        let mut out = String::from(
            "pluginManagement {\n    repositories {\n        google()\n        mavenCentral()\n        gradlePluginPortal()\n    }\n}\ndependencyResolutionManagement {\n    repositories {\n        google()\n        mavenCentral()\n    }\n}\n",
        );
        // Not the label: Gradle refuses a project's name with a quote, a
        // colon, a slash, or a backslash in it.
        let _ = writeln!(out, "rootProject.name = {}", groovy(&self.library));
        out.push_str("include ':app'\n");
        for pack in &self.asset_packs {
            let _ = writeln!(out, "include {}", groovy(&format!(":{}", pack.name)));
        }
        out
    }

    fn app_build(&self, version_code: u32) -> String {
        let mut out = String::from("plugins {\n    id 'com.android.application'\n}\n\nandroid {\n");
        let _ = writeln!(out, "    namespace {}", groovy(&self.application_id));
        let _ = writeln!(out, "    compileSdk {}", self.target_sdk);
        if let Some(ndk) = &self.ndk_version {
            let _ = writeln!(out, "    ndkVersion {}", groovy(ndk));
        }
        out.push_str("    defaultConfig {\n");
        let _ = writeln!(out, "        applicationId {}", groovy(&self.application_id));
        let _ = writeln!(out, "        minSdk {}", self.min_sdk);
        let _ = writeln!(out, "        targetSdk {}", self.target_sdk);
        let _ = writeln!(out, "        versionCode {version_code}");
        let _ = writeln!(out, "        versionName {}", groovy(&self.version_name));
        out.push_str("    }\n");
        out.push_str("    compileOptions {\n        sourceCompatibility JavaVersion.VERSION_17\n        targetCompatibility JavaVersion.VERSION_17\n    }\n");
        if let Some(signing) = &self.signing {
            out.push_str("    signingConfigs {\n        release {\n");
            let _ = writeln!(
                out,
                "            storeFile file({})",
                groovy(&signing.store.replace('\\', "/"))
            );
            let _ = writeln!(
                out,
                "            storePassword System.getenv({})",
                groovy(&signing.store_password_env)
            );
            let _ = writeln!(out, "            keyAlias {}", groovy(&signing.alias));
            let _ = writeln!(
                out,
                "            keyPassword System.getenv({})",
                groovy(&signing.key_password_env)
            );
            out.push_str("        }\n    }\n");
        }
        out.push_str("    buildTypes {\n        release {\n            minifyEnabled false\n");
        if self.signing.is_some() {
            out.push_str("            signingConfig signingConfigs.release\n");
        }
        out.push_str("        }\n    }\n");
        out.push_str("    packagingOptions {\n        jniLibs {\n            useLegacyPackaging = false\n        }\n    }\n");
        if !self.asset_packs.is_empty() {
            let packs: Vec<String> =
                self.asset_packs.iter().map(|pack| groovy(&format!(":{}", pack.name))).collect();
            let _ = writeln!(out, "    assetPacks = [{}]", packs.join(", "));
        }
        out.push_str("}\n");
        out
    }

    fn strings(&self) -> String {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n");
        let _ = writeln!(
            out,
            "    <string name=\"app_name\" formatted=\"false\">{}</string>",
            resource_text(&self.label)
        );
        for widget in &self.widgets {
            let _ = writeln!(
                out,
                "    <string name=\"rn_widget_{}\" formatted=\"false\">{}</string>",
                resource_name(&widget.id),
                resource_text(&widget.label)
            );
        }
        out.push_str("</resources>\n");
        out
    }

    /// Every permission the manifest asks for, by name: the project's own
    /// and those the host library needs.
    #[must_use]
    pub fn manifest_permissions(&self) -> Vec<String> {
        let mut permissions = self.permissions.clone();
        // Normal permissions the host library always needs: constrained jobs
        // and the network condition read the connectivity state.
        permissions.push("android.permission.ACCESS_NETWORK_STATE".to_owned());
        if !self.tiles.is_empty() || !self.widgets.is_empty() {
            permissions.push("android.permission.POST_NOTIFICATIONS".to_owned());
        }
        permissions.sort();
        permissions.dedup();
        permissions
    }

    /// The manifest (part of [`files`](Self::files), which checks the
    /// project first).
    fn manifest(&self) -> String {
        let mut out = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n",
        );
        for permission in &self.manifest_permissions() {
            let _ = writeln!(out, "    <uses-permission android:name=\"{}\" />", xml(permission));
        }
        if self.instrumentation {
            let _ = writeln!(
                out,
                "    <instrumentation android:name=\"dev.rustnative.android.RnInstrumentation\" android:targetPackage=\"{}\" android:label=\"Rust Native device suite\" />",
                self.application_id
            );
        }
        out.push_str("    <application\n        android:label=\"@string/app_name\"\n");
        if self.icon {
            out.push_str("        android:icon=\"@mipmap/ic_launcher\"\n");
        }
        out.push_str("        android:theme=\"@style/RnTheme\"\n        android:enableOnBackInvokedCallback=\"true\"\n        android:supportsRtl=\"true\"\n");
        // What Android does by itself from 9 on: 8.0 and 8.1 allow plain HTTP
        // unless this says no.
        out.push_str("        android:usesCleartextTraffic=\"false\"\n");
        if self.instrumentation {
            out.push_str("        android:networkSecurityConfig=\"@xml/rn_loopback_cleartext\"\n");
        }
        if self.allow_backup {
            out.push_str("        android:allowBackup=\"true\">\n");
        } else {
            out.push_str("        android:allowBackup=\"false\"\n        android:fullBackupContent=\"false\"\n        android:dataExtractionRules=\"@xml/rn_data_extraction_rules\">\n");
        }
        let _ = writeln!(
            out,
            "        <meta-data android:name=\"dev.rustnative.library\" android:value=\"{}\" />",
            xml(&self.library)
        );
        out.push_str("        <uses-library android:name=\"androidx.window.extensions\" android:required=\"false\" />\n");
        // The launcher activity: window 0, the primary window — or the
        // application's own, which embeds `RustNativeView`. Neither has an
        // affinity: by default it is the application's name, and before
        // Android 11 a launch joins the task of whichever application's
        // activity claims that name, under what it shows.
        if let Some(launcher) = &self.launcher {
            let _ = writeln!(
                out,
                "        <activity\n            android:name=\"{}\"\n            android:exported=\"true\"\n            android:taskAffinity=\"\"\n            android:configChanges=\"{CONFIG_CHANGES}\">\n            <intent-filter>\n                <action android:name=\"android.intent.action.MAIN\" />\n                <category android:name=\"android.intent.category.LAUNCHER\" />\n            </intent-filter>\n        </activity>",
                xml(launcher)
            );
        }
        out.push_str("        <activity\n            android:name=\"dev.rustnative.android.RnActivity\"\n            android:exported=\"true\"\n            android:launchMode=\"singleTask\"\n            android:taskAffinity=\"\"\n");
        let _ = writeln!(out, "            android:configChanges=\"{CONFIG_CHANGES}\"");
        out.push_str("            android:windowSoftInputMode=\"adjustResize\">\n");
        if self.launcher.is_none() {
            out.push_str("            <intent-filter>\n                <action android:name=\"android.intent.action.MAIN\" />\n                <category android:name=\"android.intent.category.LAUNCHER\" />\n            </intent-filter>\n");
        }
        for scheme in &self.url_schemes {
            out.push_str("            <intent-filter>\n                <action android:name=\"android.intent.action.VIEW\" />\n                <category android:name=\"android.intent.category.DEFAULT\" />\n                <category android:name=\"android.intent.category.BROWSABLE\" />\n");
            let _ = writeln!(out, "                <data android:scheme=\"{}\" />", xml(scheme));
            out.push_str("            </intent-filter>\n");
        }
        if !self.share_types.is_empty() {
            for action in ["android.intent.action.SEND", "android.intent.action.SEND_MULTIPLE"] {
                out.push_str("            <intent-filter>\n");
                let _ = writeln!(out, "                <action android:name=\"{action}\" />");
                out.push_str("                <category android:name=\"android.intent.category.DEFAULT\" />\n");
                for mime in &self.share_types {
                    let _ = writeln!(
                        out,
                        "                <data android:mimeType=\"{}\" />",
                        xml(mime)
                    );
                }
                out.push_str("            </intent-filter>\n");
            }
        }
        out.push_str("        </activity>\n");
        // Every other window: another instance of the same activity, in a
        // task of its own.
        out.push_str("        <activity\n            android:name=\"dev.rustnative.android.RnWindowActivity\"\n            android:exported=\"false\"\n            android:documentLaunchMode=\"intoExisting\"\n");
        let _ = writeln!(out, "            android:configChanges=\"{CONFIG_CHANGES}\"");
        out.push_str("            android:windowSoftInputMode=\"adjustResize\" />\n");
        if self.instrumentation {
            out.push_str("        <activity\n            android:name=\"dev.rustnative.android.RnTestActivity\"\n            android:exported=\"false\"\n");
            let _ = writeln!(out, "            android:configChanges=\"{CONFIG_CHANGES}\"");
            out.push_str("            android:windowSoftInputMode=\"adjustResize\" />\n");
            // One of the application's own, with no word of what it handles.
            out.push_str("        <activity\n            android:name=\"dev.rustnative.android.RnTestHost\"\n            android:exported=\"false\" />\n");
            // An empty one, to share the screen with.
            out.push_str("        <activity\n            android:name=\"android.app.Activity\"\n            android:exported=\"false\" />\n");
            // The writer in a process of its own, which a test ends (L3-F37).
            let _ = writeln!(
                out,
                "        <provider\n            android:name=\"dev.rustnative.android.RnTestProvider\"\n            android:authorities=\"{id}.rn.test\"\n            android:exported=\"false\" />\n        <provider\n            android:name=\"dev.rustnative.android.RnTestWriter\"\n            android:authorities=\"{id}.rn.writer\"\n            android:process=\":writer\"\n            android:exported=\"false\" />",
                id = xml(&self.application_id)
            );
        }
        // Where a tap on a notification, a widget, a tile, or a shortcut
        // arrives: not exported, so no other application can forge one
        // (L6-F57). It shows nothing and leaves no trace in Recents.
        out.push_str("        <activity\n            android:name=\"dev.rustnative.android.RnSurfaceActivity\"\n            android:exported=\"false\"\n            android:theme=\"@android:style/Theme.NoDisplay\"\n            android:taskAffinity=\"\"\n            android:excludeFromRecents=\"true\"\n            android:noHistory=\"true\" />\n");
        // What the package installer answers about an update (L6-F59).
        out.push_str("        <receiver\n            android:name=\"dev.rustnative.android.RnUpdateReceiver\"\n            android:exported=\"false\" />\n");
        // Background work (`JobScheduler`), always present: the data
        // layer's constrained jobs run here.
        out.push_str("        <service\n            android:name=\"dev.rustnative.android.RnJobService\"\n            android:permission=\"android.permission.BIND_JOB_SERVICE\"\n            android:exported=\"false\" />\n");
        for (index, widget) in self.widgets.iter().enumerate() {
            let name = resource_name(&widget.id);
            let _ = writeln!(
                out,
                "        <receiver\n            android:name=\"dev.rustnative.android.RnWidgetProvider$Slot{index}\"\n            android:label=\"@string/rn_widget_{name}\"\n            android:exported=\"false\">",
            );
            out.push_str("            <intent-filter>\n                <action android:name=\"android.appwidget.action.APPWIDGET_UPDATE\" />\n            </intent-filter>\n");
            let _ = writeln!(
                out,
                "            <meta-data android:name=\"android.appwidget.provider\" android:resource=\"@xml/rn_widget_{name}\" />"
            );
            let _ = writeln!(
                out,
                "            <meta-data android:name=\"dev.rustnative.surface\" android:value=\"{}\" />",
                xml(&widget.id)
            );
            out.push_str("        </receiver>\n");
        }
        for (index, tile) in self.tiles.iter().enumerate() {
            let _ = writeln!(
                out,
                "        <service\n            android:name=\"dev.rustnative.android.RnTileService$Slot{index}\"\n            android:label=\"{}\"\n            android:permission=\"android.permission.BIND_QUICK_SETTINGS_TILE\"\n            android:exported=\"true\">",
                resource_text(&tile.label)
            );
            out.push_str("            <intent-filter>\n                <action android:name=\"android.service.quicksettings.action.QS_TILE\" />\n            </intent-filter>\n");
            let _ = writeln!(
                out,
                "            <meta-data android:name=\"dev.rustnative.surface\" android:value=\"{}\" />",
                xml(&tile.id)
            );
            out.push_str("        </service>\n");
        }
        out.push_str("    </application>\n</manifest>\n");
        out
    }
}

fn theme(parent: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n    <style name=\"RnTheme\" parent=\"{parent}\">\n        <item name=\"android:windowLightStatusBar\">?android:attr/isLightTheme</item>\n        <item name=\"android:statusBarColor\">@android:color/transparent</item>\n        <item name=\"android:navigationBarColor\">@android:color/transparent</item>\n    </style>\n</resources>\n"
    )
}

/// Plain HTTP to 127.0.0.1, where the device suite's own server listens;
/// only a build with the instrumentation carries it. Refused to any other,
/// which it says itself: the manifest's own word does not count beside it.
const LOOPBACK_CLEARTEXT: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>
<network-security-config>
    <base-config cleartextTrafficPermitted=\"false\" />
    <domain-config cleartextTrafficPermitted=\"true\">
        <domain includeSubdomains=\"false\">127.0.0.1</domain>
    </domain-config>
</network-security-config>
";

/// Every domain excluded from cloud backup and from device-to-device
/// transfer (Android 12 and later; earlier versions follow
/// `allowBackup="false"`).
const DATA_EXTRACTION_RULES: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>
<data-extraction-rules>
    <cloud-backup>
        <exclude domain=\"root\" path=\".\" />
        <exclude domain=\"file\" path=\".\" />
        <exclude domain=\"database\" path=\".\" />
        <exclude domain=\"sharedpref\" path=\".\" />
        <exclude domain=\"external\" path=\".\" />
        <exclude domain=\"device_root\" path=\".\" />
        <exclude domain=\"device_file\" path=\".\" />
        <exclude domain=\"device_database\" path=\".\" />
        <exclude domain=\"device_sharedpref\" path=\".\" />
    </cloud-backup>
    <device-transfer>
        <exclude domain=\"root\" path=\".\" />
        <exclude domain=\"file\" path=\".\" />
        <exclude domain=\"database\" path=\".\" />
        <exclude domain=\"sharedpref\" path=\".\" />
        <exclude domain=\"external\" path=\".\" />
        <exclude domain=\"device_root\" path=\".\" />
        <exclude domain=\"device_file\" path=\".\" />
        <exclude domain=\"device_database\" path=\".\" />
        <exclude domain=\"device_sharedpref\" path=\".\" />
    </device-transfer>
</data-extraction-rules>
";

const WIDGET_LAYOUT: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<LinearLayout xmlns:android=\"http://schemas.android.com/apk/res/android\"\n    android:id=\"@android:id/background\"\n    android:layout_width=\"match_parent\"\n    android:layout_height=\"match_parent\"\n    android:orientation=\"vertical\"\n    android:padding=\"12dp\"\n    android:background=\"@android:drawable/dialog_holo_light_frame\" />\n";

fn widget_info(widget: &AndroidWidget) -> String {
    let _ = widget;
    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<appwidget-provider xmlns:android=\"http://schemas.android.com/apk/res/android\"\n    android:minWidth=\"180dp\"\n    android:minHeight=\"110dp\"\n    android:targetCellWidth=\"3\"\n    android:targetCellHeight=\"2\"\n    android:resizeMode=\"horizontal|vertical\"\n    android:updatePeriodMillis=\"0\"\n    android:initialLayout=\"@layout/rn_widget\"\n    android:widgetCategory=\"home_screen\" />\n".to_owned()
}

/// An application id Android accepts from `rustnative.toml`'s `app.id`:
/// segments of letters, digits, and underscores, each starting with a
/// letter (`dev.rustnative.hello-label` → `dev.rustnative.hello_label`).
#[must_use]
pub fn application_id_from(id: &str) -> String {
    let segments: Vec<String> = id
        .split('.')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let cleaned: String = segment
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                .collect();
            if cleaned.starts_with(|c: char| c.is_ascii_alphabetic()) {
                cleaned
            } else {
                format!("a{cleaned}")
            }
        })
        .collect();
    match segments.len() {
        0 => "dev.rustnative.app".to_owned(),
        1 => format!("dev.rustnative.{}", segments[0]),
        _ => segments.join("."),
    }
}

/// The version code for a release `major.minor.patch`:
/// `major·1 000 000 + minor·1 000 + patch + 1`, so a later release always
/// has a larger code, the smallest is 1 (Android refuses 0), and the largest,
/// `2099.999.999`, is Google Play's limit of 2 100 000 000. Build metadata
/// (`+abc`) does not order versions and is ignored. Codes from the earlier
/// `major·10 000 + minor·100 + patch` scheme are never larger than this
/// one's for the same version, so updates still install.
///
/// # Errors
///
/// A pre-release (`1.3.0-beta.2` must sort below `1.3.0`, and no formula
/// keeps every pre-release distinct and below its release), a part beyond
/// the scheme (minor or patch over 999, major over 2099), or a version that
/// is not `major.minor.patch`: set the code explicitly (L2-F18).
pub fn version_code(version: &str) -> Result<u32, AndroidError> {
    let core = version.split('+').next().unwrap_or_default();
    if core.contains('-') {
        return Err(AndroidError::PreRelease(version.to_owned()));
    }
    let numbers: Vec<u32> = core
        .split('.')
        .map(|part| {
            part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse().ok()).flatten()
        })
        .collect::<Option<_>>()
        .unwrap_or_default();
    let &[major, minor, patch] = numbers.as_slice() else {
        return Err(AndroidError::NotAVersion(version.to_owned()));
    };
    if major > 2099 || minor > 999 || patch > 999 {
        return Err(AndroidError::VersionTooLarge(version.to_owned()));
    }
    Ok(major * 1_000_000 + minor * 1_000 + patch + 1)
}

/// The largest version code Google Play accepts.
const MAX_VERSION_CODE: u32 = 2_100_000_000;

/// `text` as a single-quoted Groovy string, which nothing interpolates.
fn groovy(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// `text` where Android reads a string resource: an element of
/// `strings.xml`, or an attribute of the manifest that may name one.
///
/// `aapt2` reads such a text again after XML has: a quote and a backslash
/// are its own there (an apostrophe alone ends the build), a leading `@` or
/// `?` names a resource, and spaces are joined and trimmed. An element also
/// needs `formatted="false"`, or a second `%` in it is an error.
fn resource_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut after_space = true;
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            '\\' | '\'' | '"' => out.extend(['\\', c]),
            '@' | '?' if out.is_empty() => out.extend(['\\', c]),
            ' ' if after_space || rest.peek().is_none() => out.push_str("\\u0020"),
            c if c.is_control() => out.extend(format!("\\u{:04x}", u32::from(c)).chars()),
            other => out.push(other),
        }
        after_space = c == ' ';
    }
    xml(&out)
}

fn resource_name(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect()
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_versions_become_what_android_accepts() {
        assert_eq!(application_id_from("dev.rustnative.hello-label"), "dev.rustnative.hello_label");
        assert_eq!(application_id_from("com.example.2do"), "com.example.a2do");
        assert_eq!(application_id_from("notes"), "dev.rustnative.notes");
        assert_eq!(version_code("1.2.3"), Ok(1_002_004));
        assert_eq!(version_code("0.1.0"), Ok(1_001));
        assert_eq!(version_code("0.0.0"), Ok(1));
        assert_eq!(version_code("2099.999.999"), Ok(2_100_000_000), "Google Play's largest");
    }

    #[test]
    fn later_versions_get_larger_codes_or_need_an_explicit_one() {
        // L2-F18, L2.22: `1.2.99`/`1.2.100` and `1.3.0-beta.2`/`1.3.0`
        // shared a code, and Play refuses the second upload.
        let parts = [0, 1, 2, 98, 99, 100, 101, 998, 999];
        let mut versions = Vec::new();
        for major in [0, 1, 2, 99, 100, 2099] {
            for minor in parts {
                for patch in parts {
                    versions.push((major, minor, patch));
                }
            }
        }
        versions.sort_unstable();
        let codes: Vec<u32> = versions
            .iter()
            .map(|(major, minor, patch)| version_code(&format!("{major}.{minor}.{patch}")).unwrap())
            .collect();
        assert!(codes.windows(2).all(|pair| pair[0] < pair[1]), "strictly increasing");
        for refused in ["1.3.0-beta.2", "1.2.1000", "2100.0.0", "1.2", "1.2.3.4", "1.x.0", "+1.2.3"]
        {
            assert!(version_code(refused).is_err(), "{refused}");
        }
        assert_eq!(version_code("1.2.3+build.7"), version_code("1.2.3"), "build metadata");
        let mut project =
            AndroidProject::new("dev.rustnative.notes", "Notes", "1.3.0-beta.2", "notes");
        assert!(project.files().is_err(), "a pre-release needs an explicit code");
        project.version_code = Some(1_002_999);
        let files = project.files().expect("explicit");
        assert!(file(&files, "app/build.gradle").contains("versionCode 1002999"));
    }

    #[test]
    fn an_explicit_version_code_play_refuses_is_refused() {
        let mut project = AndroidProject::new("dev.rustnative.notes", "Notes", "1.3.0", "notes");
        for refused in [0, 2_100_000_001, u32::MAX] {
            project.version_code = Some(refused);
            let error = project.files().expect_err("outside Play's range");
            assert_eq!(error, AndroidError::VersionCode(refused));
            assert!(error.to_string().contains("version-code"), "{error}");
        }
        project.version_code = Some(2_100_000_000);
        assert!(project.files().is_ok(), "Play's largest");
    }

    #[test]
    fn backup_is_off_unless_the_application_asks_for_it() {
        // L2-F19: `allowBackup="true"` sent the persisted state and the
        // SQLite stores to cloud backup and to a new device.
        let mut project = AndroidProject::new("dev.rustnative.notes", "Notes", "1.0.0", "notes");
        let files = project.files().expect("files");
        let manifest = file(&files, "app/src/main/AndroidManifest.xml");
        assert!(manifest.contains("android:allowBackup=\"false\""), "{manifest}");
        assert!(manifest.contains("@xml/rn_data_extraction_rules"), "{manifest}");
        let rules = file(&files, "app/src/main/res/xml/rn_data_extraction_rules.xml");
        for section in ["<cloud-backup>", "<device-transfer>"] {
            assert!(rules.contains(section), "{rules}");
        }
        assert_eq!(rules.matches("<exclude domain=\"database\"").count(), 2, "{rules}");
        project.allow_backup = true;
        let files = project.files().expect("files");
        let manifest = file(&files, "app/src/main/AndroidManifest.xml");
        assert!(manifest.contains("android:allowBackup=\"true\""), "{manifest}");
        assert!(!manifest.contains("dataExtractionRules"), "{manifest}");
    }

    #[test]
    fn a_project_the_files_cannot_express_is_refused() {
        // L2-F20: the check lived only in the CLI, and names reached Gradle
        // and the file system as they were.
        let base = AndroidProject::new("dev.rustnative.notes", "Notes", "1.0.0", "notes");
        let widget = |id: &str| AndroidWidget { id: id.into(), label: id.into() };
        let mut project = base.clone();
        project.widgets = (0..=SURFACE_SLOTS).map(|n| widget(&format!("w{n}"))).collect();
        assert!(project.files().is_err(), "a fifth widget names a class that does not exist");
        let mut project = base.clone();
        project.widgets = vec![widget("a-b"), widget("a_b")];
        let error = project.files().unwrap_err();
        assert!(matches!(error, AndroidError::SharedResourceName { .. }));
        assert!(error.to_string().contains("rn_widget_a_b"), "{error}");
        for (name, delivery) in
            [("../escape", "on-demand"), ("pack'x", "on-demand"), ("pack", "never")]
        {
            let mut project = base.clone();
            project.asset_packs =
                vec![AndroidAssetPack { name: name.into(), delivery: delivery.into() }];
            assert!(project.files().is_err(), "{name} {delivery}");
        }
        let mut project = base;
        project.signing = Some(AndroidSigning {
            store: "release.jks".into(),
            alias: "release".into(),
            store_password_env: "X') + evil + ('".into(),
            key_password_env: "KEY".into(),
        });
        assert!(project.files().is_err());
    }

    #[test]
    fn strings_from_the_configuration_cannot_end_a_groovy_string() {
        // L2-F20: `keyAlias`, `storeFile`, and the label were written
        // between quotes unescaped.
        let mut project =
            AndroidProject::new("dev.rustnative.notes", "Notes 'n' \"More\" $x", "1.0.0", "notes");
        project.signing = Some(AndroidSigning {
            store: "C:\\keys\\it's.jks".into(),
            alias: "o'brien".into(),
            store_password_env: "STORE".into(),
            key_password_env: "KEY".into(),
        });
        let files = project.files().expect("files");
        let build = file(&files, "app/build.gradle");
        assert!(build.contains("keyAlias 'o\\'brien'"), "{build}");
        assert!(build.contains("storeFile file('C:/keys/it\\'s.jks')"), "{build}");
        // Gradle takes no quote, colon, or slash in a project's name.
        let settings = file(&files, "settings.gradle");
        assert!(settings.contains("rootProject.name = 'notes'"), "{settings}");
    }

    // Found in the review of the command line and packaging, 3: "Ada's
    // Notes" ended the build with "unescaped apostrophe in string". Each
    // expected text is one `aapt2` 36.0.0 reads back as the label.
    #[test]
    fn every_label_is_shown_as_it_was_written() {
        for (label, written) in [
            ("Ada's Notes", "Ada\\&apos;s Notes"),
            ("The \"Best\" Notes", "The \\&quot;Best\\&quot; Notes"),
            ("C:\\Users", "C:\\\\Users"),
            ("?ask", "\\?ask"),
            ("@home", "\\@home"),
            ("ask@home?", "ask@home?"),
            (" two  spaces ", "\\u0020two \\u0020spaces\\u0020"),
            ("two\nlines", "two\\u000alines"),
            ("50% of 100%", "50% of 100%"),
            ("<Notes> & More", "&lt;Notes&gt; &amp; More"),
            ("Café", "Café"),
        ] {
            let mut project = AndroidProject::new("dev.rustnative.notes", label, "1.0.0", "notes");
            project.widgets = vec![AndroidWidget { id: "summary".into(), label: label.into() }];
            project.tiles = vec![AndroidTile { id: "quick".into(), label: label.into() }];
            let files = project.files().expect("files");
            let strings = file(&files, "app/src/main/res/values/strings.xml");
            for name in ["app_name", "rn_widget_summary"] {
                let line =
                    format!("<string name=\"{name}\" formatted=\"false\">{written}</string>");
                assert!(strings.contains(&line), "{label}: {strings}");
            }
            let manifest = file(&files, "app/src/main/AndroidManifest.xml");
            assert!(
                manifest.contains(&format!("android:label=\"{written}\"")),
                "{label}: {manifest}"
            );
        }
    }

    fn file<'a>(files: &'a [(String, String)], path: &str) -> &'a str {
        &files.iter().find(|(name, _)| name == path).unwrap_or_else(|| panic!("{path}")).1
    }

    #[test]
    fn the_manifest_declares_what_the_project_says() {
        let mut project =
            AndroidProject::new("dev.rustnative.notes", "Notes & More", "1.0.0", "notes-app");
        project.url_schemes = vec!["notes".into()];
        project.share_types = vec!["text/plain".into()];
        project.permissions = vec!["android.permission.CAMERA".into()];
        project.widgets = vec![AndroidWidget { id: "summary".into(), label: "Summary".into() }];
        project.tiles = vec![AndroidTile { id: "quick".into(), label: "Quick note".into() }];
        let plain = project.manifest();
        let asked = plain
            .lines()
            .filter_map(|line| line.trim().strip_prefix("<uses-permission android:name=\""))
            .filter_map(|rest| rest.strip_suffix("\" />"));
        assert_eq!(asked.collect::<Vec<_>>(), project.manifest_permissions());
        assert!(!plain.contains("networkSecurityConfig") && !plain.contains("RnTestActivity"));
        assert!(
            plain.contains("android:usesCleartextTraffic=\"false\""),
            "Android 8 allows plain HTTP to an application that does not refuse it"
        );
        project.instrumentation = true;
        let manifest = project.manifest();
        assert!(manifest.contains("android:networkSecurityConfig=\"@xml/rn_loopback_cleartext\""));
        assert!(manifest.contains("android:value=\"notes_app\""));
        assert!(manifest.contains("<data android:scheme=\"notes\" />"));
        assert!(manifest.contains("android.intent.action.SEND_MULTIPLE"));
        assert!(manifest.contains("android.permission.CAMERA"));
        assert!(manifest.contains("android.permission.POST_NOTIFICATIONS"));
        assert!(manifest.contains("android.permission.ACCESS_NETWORK_STATE"));
        assert!(manifest.contains("RnWidgetProvider$Slot0"));
        assert!(manifest.contains("RnTileService$Slot0"));
        assert!(manifest.contains("RnInstrumentation"));
        assert!(manifest.contains(CONFIG_CHANGES));
        assert!(
            manifest.contains("android:supportsRtl=\"true\""),
            "right to left is the framework's to decide"
        );
        let files = project.files().expect("files");
        let strings = file(&files, "app/src/main/res/values/strings.xml");
        assert!(strings.contains("Notes &amp; More"));
        let cleartext = file(&files, "app/src/main/res/xml/rn_loopback_cleartext.xml");
        assert_eq!(cleartext.matches("cleartextTrafficPermitted=\"true\"").count(), 1);
        assert!(cleartext.contains(">127.0.0.1</domain>"), "the suite's own server only");
        assert!(cleartext.contains("<base-config cleartextTrafficPermitted=\"false\" />"));
        // The same input writes the same bytes.
        assert_eq!(files, project.files().expect("files"));
    }

    // L6-F57, L6-F59: a surface's action and an update's status arrive at
    // components no other application can start.
    #[test]
    fn only_the_launcher_and_the_tiles_are_exported() {
        let mut project = AndroidProject::new("dev.rustnative.notes", "Notes", "1.0.0", "notes");
        project.widgets = vec![AndroidWidget { id: "summary".into(), label: "Summary".into() }];
        project.tiles = vec![AndroidTile { id: "quick".into(), label: "Quick".into() }];
        let manifest = project.manifest();
        let named = |exported: &str| -> Vec<String> {
            manifest
                .split("android:name=\"dev.rustnative.android.")
                .skip(1)
                .filter(|rest| {
                    let element = rest.split('>').next().unwrap_or_default();
                    element.contains(&format!("android:exported=\"{exported}\""))
                })
                .map(|rest| rest.split('"').next().unwrap_or_default().to_owned())
                .collect()
        };
        assert_eq!(named("true"), ["RnActivity", "RnTileService$Slot0"]);
        let closed = named("false");
        for component in
            ["RnWindowActivity", "RnSurfaceActivity", "RnUpdateReceiver", "RnWidgetProvider$Slot0"]
        {
            assert!(closed.iter().any(|name| name == component), "{component}: {closed:?}");
        }
        assert!(
            manifest.contains("android:permission=\"android.permission.BIND_QUICK_SETTINGS_TILE\""),
            "only the system binds an exported tile"
        );
    }

    // The host reads from the manifest which links the application opens.
    #[test]
    fn an_application_without_url_schemes_opens_no_address() {
        let mut project = AndroidProject::new("dev.rustnative.notes", "Notes", "1.0.0", "notes");
        assert!(!project.manifest().contains("android.intent.action.VIEW"));
        project.url_schemes = vec!["notes".into()];
        assert_eq!(project.manifest().matches("android.intent.action.VIEW").count(), 1);
    }

    // Before Android 11 an activity of any application whose affinity is this
    // one's name had the next launch, link or share open in its own task.
    #[test]
    fn what_others_can_start_joins_no_task_by_its_name() {
        let mut project = AndroidProject::new("dev.rustnative.notes", "Notes", "1.0.0", "notes");
        for launcher in [None, Some("dev.notes.HostActivity".to_owned())] {
            project.launcher = launcher;
            let manifest = project.manifest();
            let activities: Vec<_> = manifest
                .split("<activity\n")
                .skip(1)
                .map(|rest| rest.split('>').next().unwrap_or_default())
                .filter(|element| element.contains("android:exported=\"true\""))
                .collect();
            assert_eq!(activities.len(), 1 + usize::from(project.launcher.is_some()));
            for element in activities {
                assert!(element.contains("android:taskAffinity=\"\""), "{element}");
            }
        }
    }

    #[test]
    fn signing_names_environment_variables_never_passwords() {
        let mut project = AndroidProject::new("dev.rustnative.notes", "Notes", "1.0.0", "notes");
        project.signing = Some(AndroidSigning {
            store: "C:\\keys\\release.jks".into(),
            alias: "release".into(),
            store_password_env: "NOTES_STORE_PASSWORD".into(),
            key_password_env: "NOTES_KEY_PASSWORD".into(),
        });
        let build = project.app_build(1);
        assert!(build.contains("storeFile file('C:/keys/release.jks')"));
        assert!(build.contains("System.getenv('NOTES_STORE_PASSWORD')"));
        assert!(build.contains("signingConfig signingConfigs.release"));
    }
}
