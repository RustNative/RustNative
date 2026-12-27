//! Embedding static assets into the binary (`PLAN.md` Milestone 50): the
//! single-artifact deployment. See `rustnative_server::assets` for serving
//! them.

use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::script::{self, Script};

/// The media type for a file name. A browser instantiates WebAssembly as
/// it streams only when it is served as `application/wasm` (L2-F22).
#[must_use]
pub fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let bits = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(
                    ALPHABET[usize::try_from((bits >> (18 - 6 * index)) & 63).unwrap_or(0)],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The Rust source declaring the assets under `directory` as a
/// `rustnative_server::assets::Asset` slice named `ASSETS`: each file with
/// its content-hashed name and integrity digest, its bytes included.
/// Names starting with a dot (`.env`, `.DS_Store`, `.git`) are not
/// embedded, so they are never served (L2-F22).
///
/// A file inside `project`, the package that compiles the source, is named
/// from `CARGO_MANIFEST_DIR`: the source holds no path of this machine.
///
/// # Errors
///
/// The directory cannot be read, or links to a directory that contains it.
pub fn assets_source(project: &Path, directory: &Path) -> std::io::Result<String> {
    let paths = script::files(directory)?;
    let mut source = String::from(
        "/// The embedded assets (`rustnative_build::embed_assets`).\npub static ASSETS: &[::rustnative_server::assets::Asset] = &[\n",
    );
    for path in paths {
        let bytes = script::read(&path)?;
        let digest = Sha256::digest(&bytes);
        let relative =
            path.strip_prefix(directory).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let short = digest.iter().take(4).fold(String::new(), |mut short, byte| {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(short, "{byte:02x}");
            short
        });
        let hashed = match relative.rsplit_once('.') {
            Some((stem, extension)) => format!("{stem}.{short}.{extension}"),
            None => format!("{relative}.{short}"),
        };
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(
            source,
            "    ::rustnative_server::assets::Asset {{ path: {relative:?}, hashed: {hashed:?}, content_type: {:?}, integrity: \"sha256-{}\", bytes: include_bytes!({}) }},",
            content_type(&relative),
            base64(&digest),
            script::literal(project, &path)
        );
    }
    source.push_str("];\n");
    Ok(source)
}

/// From a build script: embeds `directory` (relative to the package) as
/// `OUT_DIR/assets.rs`; include it with
/// `include!(concat!(env!("OUT_DIR"), "/assets.rs"))`.
///
/// # Panics
///
/// Outside a build script, or when the directory cannot be read — a build
/// that cannot embed its assets must not produce an artifact without them.
#[allow(clippy::panic, reason = "a build script reports failure by panicking")]
pub fn embed_assets(directory: &str) {
    if let Err(error) = Script::from_env()
        .map_err(Into::into)
        .and_then(|script| embed_assets_in(&script, directory))
    {
        panic!("{error}");
    }
}

/// [`embed_assets`] for one package and output directory. Unchanged
/// output is not rewritten, so nothing rebuilds for it.
pub(crate) fn embed_assets_in(
    script: &Script,
    directory: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = script.project.join(directory);
    script::watch(&directory);
    let source = assets_source(&script.project, &directory)
        .map_err(|error| format!("assets {}: {error}", directory.display()))?;
    script::write(&script.out.join("assets.rs"), source.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webassembly_and_fonts_are_served_as_what_they_are() {
        // L2-F22
        assert_eq!(content_type("app_bg.wasm"), "application/wasm");
        assert_eq!(content_type("font.woff"), "font/woff");
        assert_eq!(content_type("site.webmanifest"), "application/manifest+json");
        assert_eq!(content_type("LOGO.PNG"), "image/png");
        assert_eq!(content_type("font.ttf"), "font/ttf");
        assert_eq!(content_type("spinner.gif"), "image/gif");
        assert_eq!(content_type("photo.avif"), "image/avif");
        assert_eq!(content_type("intro.mp4"), "video/mp4");
        assert_eq!(content_type("app.js.map"), "application/json");
        assert_eq!(content_type("notes.unknown"), "application/octet-stream");
        assert_eq!(content_type("LICENSE"), "application/octet-stream");
    }

    #[test]
    fn unchanged_assets_leave_the_generated_file_as_it_is() {
        // L2-F22: written again, it made cargo build the crate again.
        let root = crate::script::tests::scratch("assets-unchanged");
        std::fs::create_dir_all(root.join("static")).expect("dir");
        std::fs::write(root.join("static").join("app.js"), "one").expect("write");
        let script = Script { project: root.clone(), out: root.join("out") };
        let generated = script.out.join("assets.rs");
        embed_assets_in(&script, "static").expect("embeds");
        // A time no write of now can give it.
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let file = std::fs::File::options().write(true).open(&generated).expect("open");
        file.set_modified(past).expect("a time of its own");
        drop(file);
        let written = || std::fs::metadata(&generated).and_then(|file| file.modified());
        embed_assets_in(&script, "static").expect("embeds");
        assert_eq!(written().expect("a time"), past, "nothing changed, and it was written");
        std::fs::write(root.join("static").join("app.js"), "two").expect("write");
        embed_assets_in(&script, "static").expect("embeds");
        assert_ne!(written().expect("a time"), past, "an asset changed, and it was not written");
    }

    #[test]
    fn dotfiles_are_never_embedded_but_well_known_is() {
        // L2-F22; App Links are served from `/.well-known/`.
        let root = crate::script::tests::scratch("assets-dotfiles");
        std::fs::write(root.join(".env"), "SECRET=1").expect("write");
        std::fs::write(root.join("app.js"), "x").expect("write");
        std::fs::create_dir_all(root.join(".well-known")).expect("dir");
        std::fs::write(root.join(".well-known").join("assetlinks.json"), "[]").expect("write");
        let source = assets_source(&root, &root).expect("source");
        assert!(source.contains("\"app.js\""), "{source}");
        assert!(source.contains("\".well-known/assetlinks.json\""), "{source}");
        assert!(!source.contains(".env"), "{source}");
    }

    #[test]
    fn integrity_is_standard_base64_of_sha256() {
        // echo -n "hello" | openssl dgst -sha256 -binary | base64
        assert_eq!(
            base64(&Sha256::digest(b"hello")),
            "LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ="
        );
    }
}
