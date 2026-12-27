//! What host content may load (`foreign.rs`): the one rule for a web
//! view's first page, every page it goes on to, and a media source.
//!
//! `RnHost` asks it for each of them through `RnBridge.nativeSource`, so a
//! link, a redirect, or a script is held to what the application's own URL
//! is (L6-F44).

use rustnative_core::UrlPolicy;

/// What a source names, as `RnBridge.nativeSource` answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum Source {
    /// Nothing host content may load.
    Refused = 0,
    /// An `http` or `https` URL [`UrlPolicy`] allows.
    Web = 1,
    /// A `content:` URI, which `RnDocuments` holds to other applications'
    /// documents.
    Document = 2,
    /// A path: no scheme.
    File = 3,
}

/// What `source` names.
pub(crate) fn classify(source: &str) -> Source {
    let scheme = source.split_once(':').map(|(scheme, _)| scheme).filter(|scheme| {
        // A `/` first makes the `:` part of a path's name.
        !scheme.contains('/')
    });
    match scheme {
        None if source.is_empty() => Source::Refused,
        None => Source::File,
        Some(scheme) if scheme.eq_ignore_ascii_case("content") => Source::Document,
        Some(scheme)
            if ["http", "https"].iter().any(|web| scheme.eq_ignore_ascii_case(web))
                && UrlPolicy::standard().check(source).is_ok() =>
        {
            Source::Web
        }
        Some(_) => Source::Refused,
    }
}

#[cfg(test)]
mod tests {
    use super::{Source, classify};

    // L6-F44: a web view and a media view opened whatever URL they were
    // given, and a web view went wherever a page led.
    #[test]
    fn host_content_loads_the_web_a_document_or_a_path_and_nothing_else() {
        for (source, expected) in [
            ("https://example.com/a?b=c", Source::Web),
            ("HTTP://example.com/", Source::Web),
            ("content://media/external/video/7", Source::Document),
            ("/data/local/clip.mp4", Source::File),
            ("clips/intro.mp4", Source::File),
            ("/clips/a:b.mp4", Source::File),
            ("", Source::Refused),
            ("https://", Source::Refused),
            ("file:///data/data/dev.app/shared_prefs/x.xml", Source::Refused),
            ("file:///android_asset/x.html", Source::Refused),
            ("javascript:alert(1)", Source::Refused),
            ("intent://x#Intent;scheme=http;end", Source::Refused),
            ("smb://host/share", Source::Refused),
            ("data:text/html,x", Source::Refused),
            ("mailto:a@example.com", Source::Refused),
        ] {
            assert_eq!(classify(source), expected, "{source}");
        }
    }
}
