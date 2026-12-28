//! What the host library's Java must keep, read from its source: a test on
//! any machine says so when a second path to something guarded appears, or
//! when a method Rust calls by name is not the one Java has. Java runs in one
//! test, where there is a JDK: `RnTyped` needs no Android but its ICU.
#![expect(clippy::string_slice, reason = "every cut is at, or just past, an ASCII separator")]

use std::path::{Path, PathBuf};
use std::process::Command;

/// Every file with `extension` under `directory`: its name and its text.
fn sources(directory: &Path, extension: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut waiting: Vec<PathBuf> = vec![directory.to_owned()];
    while let Some(path) = waiting.pop() {
        for entry in std::fs::read_dir(&path).expect("a source directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                waiting.push(path);
            } else if path.extension().is_some_and(|found| found == extension) {
                let name = path.file_stem().expect("a name").to_string_lossy().into_owned();
                found.push((name, std::fs::read_to_string(&path).expect("readable")));
            }
        }
    }
    found
}

fn crate_directory() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// `java`, without its comments. What a string or a character spells is
/// neither the start nor the end of one: `"*/*"` is a type of document.
fn code(java: &str) -> String {
    let mut code = String::new();
    let mut rest = java;
    while let Some(first) = rest.chars().next() {
        if rest.starts_with("//") {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            code.push(' ');
            rest = comment.split_once("*/").map_or("", |(_, after)| after);
        } else {
            let length = if matches!(first, '"' | '\'') { quoted(rest) } else { first.len_utf8() };
            let (kept, after) = rest.split_at(length);
            code.push_str(kept);
            rest = after;
        }
    }
    code
}

/// The length of the literal `java` starts with, quotes included. One that
/// its line does not end is no literal, and ends there.
fn quoted(java: &str) -> usize {
    let quote = java.chars().next();
    let mut escaped = false;
    for (at, character) in java.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if Some(character) == quote || character == '\n' {
            return at + 1;
        }
    }
    java.len()
}

// A comment's end was looked for from inside a string, and the code up to it
// was seen by no rule.
#[test]
fn code_after_a_literal_is_read() {
    for (java, expected) in [
        (r#"a("*/*"); b(); /* c */ d();"#, r#"a("*/*"); b();   d();"#),
        (r#"a("/*"); b(); // "c""#, r#"a("/*"); b(); "#),
        (r#"a('"'); /* b */ c("\\"); // d"#, r#"a('"');   c("\\"); "#),
        (r#"a("\"/*"); b("http://c");"#, r#"a("\"/*"); b("http://c");"#),
    ] {
        assert_eq!(code(java), expected);
    }
    let services = include_str!("../java/dev/rustnative/android/RnServices.java");
    let (_, after) = services.split_once(r#""*/*""#).expect("the picker's any type");
    let next = after.lines().nth(1).expect("the line after it").trim();
    assert!(!next.is_empty() && !next.starts_with('/'), "a line of code: {next}");
    let (_, seen) =
        code(services).split_once(r#""*/*""#).map(|(a, b)| (a.len(), b.to_owned())).expect("kept");
    assert!(seen.contains(next), "{next}");
}

/// The files of the packaged host library that say `what`.
fn who_says(what: &str) -> Vec<String> {
    let mut files: Vec<String> = sources(&crate_directory().join("java"), "java")
        .into_iter()
        .filter(|(_, java)| code(java).contains(what))
        .map(|(name, _)| name)
        .collect();
    files.sort();
    files
}

// L6-F58: an address another application sent is opened in one place, which
// refuses this application's own documents.
#[test]
fn only_one_class_opens_what_another_application_sent() {
    for opening in
        ["openInputStream(", "openAssetFileDescriptor(", "coerceToText(", "Intent.EXTRA_STREAM"]
    {
        assert_eq!(who_says(opening), ["RnDocuments"], "{opening}");
    }
    for never in ["openFileDescriptor(", "openOutputStream(", "openTypedAssetFileDescriptor("] {
        assert_eq!(who_says(never), [""; 0], "{never}");
    }
    // The two that copy a document take an address as it is, so nobody gives
    // them one that was not asked about first.
    let services = code(include_str!("../java/dev/rustnative/android/RnServices.java"));
    for copy in ["copyOut(", "copyIn("] {
        assert_eq!(who_says(copy), ["RnDocuments", "RnServices"], "{copy}");
        let asked = format!("RnDocuments.{copy}context, RnDocuments.named(context, uri), file)");
        assert_eq!(services.matches(copy).count(), 1, "{copy}");
        assert!(services.contains(&asked), "{asked}");
    }
}

// L6-F33: every connection is made where its pins are checked.
#[test]
fn only_the_http_client_opens_connections() {
    assert_eq!(who_says("openConnection("), ["RnHttp"]);
    assert_eq!(who_says("new Socket("), [""; 0]);
}

// L6-F33: the verifier was installed only for a host whose name, as read
// here, had pins, and the connection reads the name its own way.
#[test]
fn every_https_connection_of_a_client_with_pins_is_checked_whatever_its_url_says() {
    let http = code(include_str!("../java/dev/rustnative/android/RnHttp.java"));
    let http = http.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(http.contains(
        "if (client != 0) { connection.setUseCaches(false); \
         if (connection instanceof HttpsURLConnection) { check = new Pins(client, response); \
         ((HttpsURLConnection) connection).setHostnameVerifier(check); } } connection.connect();"
    ));
    // The pool hands a connection on where these are equal.
    assert!(http.contains(
        "return other instanceof Pins && client == ((Pins) other).client \
         && names == ((Pins) other).names;"
    ));
    // What it decides by is the host it is handed.
    assert!(http.contains("RnBridge.nativePin(host, digest)"));
    // And the key, which a renewed certificate has too (CRY-5).
    assert!(http.contains("byte[] key = leaf.getPublicKey().getEncoded();"));
    assert!(http.contains("getInstance(\"SHA-256\").digest(key);"));
}

// Core's log takes a URL's secrets out of a line; one written past it, from
// Java or from here, keeps them.
#[test]
fn every_error_goes_through_the_frameworks_log() {
    for writing in ["util.Log", "System.out", "System.err", "printStackTrace("] {
        assert_eq!(who_says(writing), [""; 0], "{writing}");
    }
    // `natives` says why the library did not load: core has no log yet.
    for (name, rust) in sources(&crate_directory().join("src"), "rs") {
        let past = rust.contains("crate::log::error(") || rust.contains("eprintln!(");
        assert!(!past || matches!(name.as_str(), "natives" | "java_rules"), "{name}");
    }
}

// The runtime prints what an uncaught `java.lang.Error` says past core's log.
#[test]
fn a_panics_text_is_logged_and_not_thrown() {
    let jni = include_str!("jni_host/mod.rs");
    let (_, guard) = jni.split_once("pub(crate) fn guard<").expect("the guarded entry");
    let (guard, _) = guard.split_once("\n}").expect("its end");
    let (place, _) = guard
        .split_once("let place = ")
        .and_then(|(_, place)| place.split_once(';'))
        .expect("what is thrown");
    assert!(!place.contains("message"), "{place}");
    let thrown: Vec<&str> = jni.split("throw_new(").skip(1).collect();
    assert_eq!(thrown.len(), 1, "one place throws");
    assert!(thrown[0].starts_with("\"java/lang/Error\", &place)"), "the panic's text is thrown");
}

// L6-F44: host content loads only what `nativeSource` allowed.
#[test]
fn only_host_content_loads_addresses_and_it_asks_first() {
    for loading in ["loadUrl(", "setVideoURI("] {
        assert_eq!(who_says(loading), ["RnHost"], "{loading}");
    }
    assert_eq!(who_says("setVideoPath("), [""; 0]);
    let host = include_str!("../java/dev/rustnative/android/RnHost.java");
    // A page loads its address by itself, when it is made and made again.
    for made in ["loadUrl(", "new Page("] {
        assert_eq!(host.matches(made).count(), 1, "{made}");
    }
    for (method, loading) in
        [("static View web(", "new Page("), ("static View media(", "setVideoURI(")]
    {
        let body = host.split_once(method).expect("the method").1;
        let body = body.split_once("\n    }\n").expect("its end").0;
        let asked = body.find("nativeSource(").expect("it asks");
        let loads = body.find(loading).expect("it loads");
        assert!(asked < loads, "{method}: asked before it loads");
    }
}

// L6-F57, L6-F68: the exported activity takes nothing of the framework's own
// from its intent; what names a window or an action is not exported.
#[test]
fn the_exported_activity_reads_no_extra() {
    assert!(!who_says("Extra(").contains(&"RnActivity".to_owned()));
    let activity = code(include_str!("../java/dev/rustnative/android/RnActivity.java"));
    assert!(!activity.contains("getExtras("));
}

// L6-F48: what only the suite uses is not packaged with an application.
#[test]
fn the_suites_classes_are_not_in_the_host_library() {
    let packaged = sources(&crate_directory().join("java"), "java");
    for (name, _) in sources(&crate_directory().join("java-test"), "java") {
        assert!(!packaged.iter().any(|(packaged, _)| *packaged == name), "{name}");
    }
}

/// A Java type as its declaration spells it, without its package, its outer
/// class, and its type arguments.
fn spelled(declared: &str) -> String {
    let mut plain = String::new();
    let mut depth = 0_u32;
    for character in declared.chars() {
        match character {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => plain.push(character),
            _ => {}
        }
    }
    plain.trim().rsplit(['.', ' ']).next().unwrap_or_default().to_owned()
}

/// The types of a JNI method descriptor, as [`spelled`]: the parameters',
/// then the return type's.
fn described(descriptor: &str) -> Vec<String> {
    let mut types = Vec::new();
    let mut arrays = 0;
    let mut rest = descriptor;
    while let Some(first) = rest.chars().next() {
        rest = &rest[1..];
        let name = match first {
            '(' | ')' => continue,
            '[' => {
                arrays += 1;
                continue;
            }
            'V' => "void",
            'Z' => "boolean",
            'B' => "byte",
            'I' => "int",
            'J' => "long",
            'F' => "float",
            'D' => "double",
            'L' => {
                let (class, after) = rest.split_once(';').expect("a class ends");
                rest = after;
                class.rsplit(['/', '$']).next().unwrap_or(class)
            }
            other => panic!("`{other}` in {descriptor}"),
        };
        types.push(format!("{name}{}", "[]".repeat(arrays)));
        arrays = 0;
    }
    types
}

/// The types of every method `name` that `java` declares, as [`described`]
/// gives them.
fn declared(java: &str, name: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    for (at, _) in java.match_indices(&format!(" {name}(")) {
        // The declaration starts after the last thing that ended.
        let start = java[..at].rfind(['}', ';', '{']).map_or(0, |end| end + 1);
        let before = &java[start..at];
        if !before.split_whitespace().any(|word| word == "static") {
            continue;
        }
        let Some((parameters, _)) = java[at + name.len() + 2..].split_once(')') else { continue };
        let mut types: Vec<String> = parameters
            .split(',')
            .filter(|parameter| !parameter.trim().is_empty())
            .map(|parameter| {
                let words = parameter.trim();
                spelled(words.rsplit_once(char::is_whitespace).map_or(words, |(kind, _)| kind))
            })
            .collect();
        types.push(spelled(before));
        found.push(types);
    }
    found
}

/// The string literal `rust` starts with (after a `&format!(`, with the
/// constants these use filled in), if it does.
fn literal(rust: &str) -> Option<(String, &str)> {
    let rust = rust.trim_start();
    let rust = rust.strip_prefix("&format!(").unwrap_or(rust).trim_start();
    let (text, after) = rust.strip_prefix('"')?.split_once('"')?;
    let text = text
        .replace("{VIEW}", "Landroid/view/View;")
        .replace("{RESPONSE}", "Ldev/rustnative/android/RnHttp$Response;");
    // The end of the `format!`, where there was one.
    Some((text, after.strip_prefix(')').unwrap_or(after)))
}

/// Each static method `rust` calls by name: its class, its name, and its
/// descriptor.
fn calls(rust: &str) -> Vec<(String, String, String)> {
    let mut found = Vec::new();
    for (start, class) in [("Class::", None), ("views(", Some("Views"))] {
        for (at, _) in rust.match_indices(start) {
            let mut called = &rust[at + start.len()..];
            let class = class.unwrap_or_else(|| {
                let end = called.find(|c: char| !c.is_alphanumeric()).unwrap_or(called.len());
                let (name, after) = called.split_at(end);
                called = after.trim_start().strip_prefix(',').unwrap_or("");
                name
            });
            let Some((name, after)) = literal(called) else { continue };
            let after = after.trim_start().strip_prefix(',').unwrap_or("");
            let Some((descriptor, _)) = literal(after) else { continue };
            found.push((class.to_owned(), name, descriptor));
        }
    }
    found
}

/// `Rn` and the class's name, but for the ones named otherwise.
fn java_class(class: &str) -> String {
    match class {
        "Canvas" => "RnCanvasView".to_owned(),
        "Surface" => "RnSurfaceView".to_owned(),
        "Jobs" => "RnJobService".to_owned(),
        class => format!("Rn{class}"),
    }
}

#[test]
fn every_java_method_rust_calls_is_there() {
    let mut java = sources(&crate_directory().join("java"), "java");
    java.extend(sources(&crate_directory().join("java-test"), "java"));
    for (_, source) in &mut java {
        *source = code(source).split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let mut checked = 0;
    for (file, rust) in sources(&crate_directory().join("src"), "rs") {
        if file == "java_rules" {
            continue;
        }
        for (class, name, descriptor) in calls(&rust) {
            let class = java_class(&class);
            let (_, source) =
                java.iter().find(|(file, _)| *file == class).expect("a class of the host library");
            let has = declared(source, &name);
            assert!(
                has.contains(&described(&descriptor)),
                "{file}.rs calls {class}.{name}{descriptor}, and Java has {has:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 100, "only {checked} calls were found");
}

#[test]
fn every_native_method_is_registered_as_declared() {
    let bridge = code(include_str!("../java/dev/rustnative/android/RnBridge.java"));
    let bridge = bridge.split_whitespace().collect::<Vec<_>>().join(" ");
    let natives = include_str!("jni_host/natives.rs");
    let mut registered = 0;
    for (at, start) in natives.match_indices("method(") {
        let Some((name, after)) = literal(&natives[at + start.len()..]) else { continue };
        let (descriptor, _) =
            literal(after.trim_start().strip_prefix(',').unwrap_or("")).expect("a descriptor");
        assert_eq!(declared(&bridge, &name), [described(&descriptor)], "{name}");
        registered += 1;
    }
    assert_eq!(registered, bridge.matches("static native ").count(), "every native has a body");
}

// U41b, I2 on Android: what was typed is kept for the keyboard to ask for.
#[test]
fn only_views_that_hold_no_secret_keep_what_is_typed() {
    let mut offer: Vec<String> = sources(&crate_directory().join("java"), "java")
        .into_iter()
        .filter(|(_, java)| code(java).contains("RnInput.connect("))
        .map(|(name, _)| name)
        .collect();
    offer.sort();
    // A masked field is a `TextInput`, Android's own `EditText`.
    assert_eq!(offer, ["RnCanvasView", "RnLayout"]);
}

/// `tool` of the JDK in `JAVA_HOME`, or of the one on the path.
fn jdk(tool: &str) -> Command {
    let home = std::env::var_os("JAVA_HOME").filter(|home| !home.is_empty());
    Command::new(home.map_or_else(|| tool.into(), |home| Path::new(&home).join("bin").join(tool)))
}

// U41b, I2, R4 and R5 on Android: `RnTypedCheck` has the cases, and
// `RnTypedRandom` compares random work with a plain text. What is kept is
// cut at a word or a character, and never to nothing; a deletion past it is a
// key for every two units; and what was composed is not said again after a
// press.
#[test]
fn what_was_typed_is_kept_and_deleted_by_whole_characters() {
    let there = match jdk("javac").arg("-version").output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        ran => {
            let ran = ran.expect("javac starts");
            let said = String::from_utf8_lossy(&ran.stderr);
            // macOS has a `javac` that only says so where there is no JDK.
            let stub =
                cfg!(target_os = "macos") && said.contains("Unable to locate a Java Runtime");
            assert!(ran.status.success() || stub, "the JDK does not work: {said}");
            !stub
        }
    };
    if !there {
        assert!(std::env::var_os("RUSTNATIVE_JAVA_REQUIRED").is_none(), "no JDK");
        let name = "what_was_typed_is_kept_and_deleted_by_whole_characters";
        let said = format!("\nskipped {name}: no JDK (set JAVA_HOME)\n");
        std::io::Write::write_all(&mut std::io::stderr(), said.as_bytes()).expect("stderr");
        return;
    }
    let host = crate_directory().join("java-host");
    let classes = std::env::temp_dir().join(format!("rustnative-typed-{}", std::process::id()));
    let compiled = jdk("javac")
        .args(["-encoding", "UTF-8", "-d"])
        .arg(&classes)
        .arg(host.join("android/icu/text/BreakIterator.java"))
        .arg(host.join("dev/rustnative/android/RnTypedCheck.java"))
        .arg(host.join("dev/rustnative/android/RnTypedRandom.java"))
        .arg(crate_directory().join("java/dev/rustnative/android/RnTyped.java"))
        .output()
        .expect("javac runs");
    let ran = jdk("java")
        .args(["-Dstdout.encoding=UTF-8", "-cp"])
        .arg(&classes)
        .arg("dev.rustnative.android.RnTypedCheck")
        .output()
        .expect("java runs");
    drop(std::fs::remove_dir_all(&classes));
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let said = [ran.stdout, ran.stderr].concat();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&said));
}
