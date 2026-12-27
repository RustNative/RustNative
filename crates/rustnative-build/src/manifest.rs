//! The application manifest every Rust Native executable is built with.
//!
//! Five things it declares, each load-bearing:
//!
//! - **Per-monitor V2 DPI awareness**, so Windows does not stretch the
//!   window's pixels when it moves to a monitor with a different scale;
//! - **Common Controls version 6**, without which the system controls this
//!   framework realizes are drawn in their Windows 95 form and the tab
//!   control from Milestone 30 is unthemed;
//! - **`supportedOS` for Windows 8.1, 10, and 11**, which is what makes
//!   `GetVersion` and — the reason it is not optional here — *layered child
//!   windows* behave as documented, the mechanism Milestone 27 animates
//!   opacity with;
//! - **UTF-8 as the active code page**, so the `*A` entry points any
//!   dependency calls do not mangle non-ASCII text;
//! - **long-path awareness**, so a file dialog can return a path longer
//!   than 260 characters and the application can open it.

/// The manifest's XML, with `{{name}}` filled in.
const TEMPLATE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="{{name}}" version="{{version}}" processorArchitecture="*" />
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*" />
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 8.1, 10, and 11: without these a process is lied to about
           the Windows version, and layered child windows do not work. -->
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}" />
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />
    </application>
  </compatibility>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#;

/// An application's version as Windows holds it: four numbers from 0 to
/// 65535, and the text it was written as.
///
/// `rustnative.toml` carries `major.minor.patch`, perhaps with a
/// pre-release or build suffix (`1.3.0-beta.2`, `1.3.0+abc`). The numbers
/// are those before the suffix, padded with zeros to four; the suffix,
/// which no number can hold, stays in the text people read. A part that is
/// not a number, or does not fit in 16 bits, is an error — never 0 (L2-F20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    text: String,
    numbers: [u16; 4],
}

/// Why a version cannot be a Windows version ([`Version::parse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VersionError {
    /// It has more than four numbers.
    TooManyNumbers {
        /// The version as it was written.
        version: String,
    },
    /// A part is not a number from 0 to 65535.
    NotANumber {
        /// The version as it was written.
        version: String,
        /// The part.
        part: String,
    },
}

impl std::fmt::Display for VersionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyNumbers { version } => {
                write!(f, "version `{version}` has more than four numbers")
            }
            Self::NotANumber { version, part } => {
                write!(f, "version `{version}`: `{part}` is not a number from 0 to 65535")
            }
        }
    }
}

impl std::error::Error for VersionError {}

impl Version {
    /// Reads `text`.
    ///
    /// # Errors
    ///
    /// Why the version cannot be a Windows version.
    pub fn parse(text: &str) -> Result<Self, VersionError> {
        let numeric = text.split(['-', '+']).next().unwrap_or_default();
        let parts: Vec<&str> = numeric.split('.').collect();
        if parts.len() > 4 {
            return Err(VersionError::TooManyNumbers { version: text.to_owned() });
        }
        let mut numbers = [0; 4];
        for (number, part) in numbers.iter_mut().zip(&parts) {
            *number = part
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| part.parse::<u16>().ok())
                .flatten()
                .ok_or_else(|| VersionError::NotANumber {
                    version: text.to_owned(),
                    part: (*part).to_owned(),
                })?;
        }
        Ok(Self { text: text.to_owned(), numbers })
    }

    /// The four numbers.
    #[must_use]
    pub fn numbers(&self) -> [u16; 4] {
        self.numbers
    }

    /// The version as it was written.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The four numbers joined by `separator`.
    pub(crate) fn joined(&self, separator: &str) -> String {
        self.numbers.map(|number| number.to_string()).join(separator)
    }
}

/// The manifest for an application called `name` at `version`.
#[must_use]
pub fn application_manifest(name: &str, version: &Version) -> String {
    TEMPLATE.replace("{{name}}", &escape(name)).replace("{{version}}", &version.joined("."))
}

/// XML-escapes the characters that would otherwise end an attribute.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_declares_everything_this_framework_depends_on() {
        let manifest = application_manifest("demo", &Version::parse("1.2.3").unwrap());
        for required in [
            ">PerMonitorV2<",
            "Microsoft.Windows.Common-Controls",
            "6.0.0.0",
            ">UTF-8<",
            ">true<",
            "{1f676c76-80e1-4239-95bb-83d0f6d0da78}",
            "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}",
            "asInvoker",
        ] {
            assert!(manifest.contains(required), "the manifest declares {required}:\n{manifest}");
        }
        assert!(manifest.contains("name=\"demo\" version=\"1.2.3.0\""), "{manifest}");
    }

    #[test]
    fn a_name_with_xml_in_it_cannot_break_the_manifest() {
        let manifest =
            application_manifest("A & B\"</assembly>", &Version::parse("1.0.0").unwrap());
        assert!(manifest.contains("A &amp; B&quot;&lt;/assembly&gt;"), "{manifest}");
        assert_eq!(manifest.matches("</assembly>").count(), 1, "still one document");
    }

    #[test]
    fn versions_are_padded_to_four_parts() {
        let four = |text: &str| Version::parse(text).map(|version| version.joined("."));
        assert_eq!(four("1.2.3").unwrap(), "1.2.3.0");
        assert_eq!(four("1").unwrap(), "1.0.0.0");
        assert_eq!(four("1.3.0-beta.2").unwrap(), "1.3.0.0");
        assert_eq!(Version::parse("1.3.0-beta.2").unwrap().text(), "1.3.0-beta.2");
    }

    #[test]
    fn a_version_windows_cannot_hold_is_refused_not_zeroed() {
        // L2-F20: these became `1.0.0.0`, `0.0.0.0`, and `1.2.3.4`.
        for text in ["1.70000.0", "x.y.z", "1.2.3.4.5", "1..2", "+1.2.3", ""] {
            assert!(Version::parse(text).is_err(), "{text}");
        }
    }
}
