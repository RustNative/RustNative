//! Task 2.6: every generator writes the same bytes from the same input,
//! names every input it read as a rebuild trigger, and writes files that
//! parse as what they are.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::android::{AndroidProject, AndroidWidget};
use crate::script::trace::{Trace, traced};
use crate::script::{self, Script};

/// The icon's width and height.
const SIDE: u32 = 48;

/// The icon's pixels, no two rows alike.
fn picture() -> Vec<u8> {
    (0..SIDE * SIDE).flat_map(u32::to_be_bytes).collect()
}

/// A project that uses every generator: resources with an icon, a style
/// file, two catalogues, a `.rsx` file, and assets.
fn project(name: &str) -> PathBuf {
    let root = script::tests::scratch(name);
    let write = |path: &str, contents: &[u8]| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, contents).expect("write");
    };
    write(
        "rustnative.toml",
        b"[app]\nname = \"demo\"\nid = \"dev.rustnative.demo\"\nversion = \"1.2.3\"\n\
          icon = \"icon.png\"\n\n[i18n]\nsource = \"en\"\n",
    );
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, SIDE, SIDE);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header().expect("header").write_image_data(&picture()).expect("pixels");
    write("icon.png", &png);
    write("app.css", b"@theme {\n  --color-primary: #0a84ff;\n}\n");
    write("locales/en.ftl", b"# Greets.\nhello = Hello, { $name }\n");
    write("locales/de.ftl", b"hello = Hallo, { $name }\n");
    write("src/app.rsx", b"fn f() -> Node { <Label key=\"a\" text=\"b\" /> }\n");
    write("assets/app.js", b"console.log(1)\n");
    write("assets/.env", b"SECRET=1\n");
    root
}

/// Runs every generator for `project` into `out`, tracing it.
fn generate(project: &Path, out: &Path) -> Trace {
    let script = Script { project: project.to_path_buf(), out: out.to_path_buf() };
    let ((), trace) = traced(|| {
        crate::prepare(&script).expect("resources");
        crate::styles::compile_styles_in(&script).expect("styles");
        crate::messages::compile_messages_in(&script).expect("messages");
        crate::markup::compile_rsx_in(&script).expect("rsx");
        crate::assets::embed_assets_in(&script, "assets").expect("assets");
    });
    let mut android = AndroidProject::new("dev.rustnative.demo", "Demo & co", "1.2.3", "demo-app");
    android.widgets = vec![AndroidWidget { id: "today".into(), label: "Today".into() }];
    for (path, contents) in android.files().expect("android") {
        script::write(&out.join("android").join(path), contents.as_bytes()).expect("write");
    }
    trace
}

/// Every file under `directory`, by relative path.
fn snapshot(directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    script::files(directory)
        .expect("walk")
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).expect("read");
            (path.strip_prefix(directory).expect("inside").to_path_buf(), bytes)
        })
        .collect()
}

#[test]
fn every_generator_writes_the_same_bytes_twice() {
    let project = project("determinism");
    generate(&project, &project.join("out-1"));
    generate(&project, &project.join("out-2"));
    let (first, second) = (snapshot(&project.join("out-1")), snapshot(&project.join("out-2")));
    assert!(first.len() >= 15, "every generator wrote: {:?}", first.keys().collect::<Vec<_>>());
    assert_eq!(first.keys().collect::<Vec<_>>(), second.keys().collect::<Vec<_>>());
    for (path, bytes) in &first {
        assert!(&second[path] == bytes, "{} differs between runs", path.display());
    }
}

#[test]
fn every_input_read_is_a_rebuild_trigger() {
    // L2.19, L2-F11, L2-F32
    let project = project("triggers");
    let trace = generate(&project, &project.join("out"));
    assert!(trace.read.contains(&project.join("icon.png")), "{trace:?}");
    assert!(trace.read.contains(&project.join("locales").join("de.ftl")), "{trace:?}");
    assert!(trace.unwatched().is_empty(), "read but not watched: {:?}", trace.unwatched());
    for watched in &trace.watched {
        assert!(watched.exists(), "{} is watched but does not exist", watched.display());
    }
}

#[test]
fn generated_files_parse_as_what_they_are() {
    let project = project("valid");
    let out = project.join("out");
    generate(&project, &out);
    let mut xml = 0;
    for (path, bytes) in snapshot(&out) {
        let name = path.to_string_lossy().replace('\\', "/");
        let text = String::from_utf8_lossy(&bytes);
        let extension = path.extension().and_then(|extension| extension.to_str());
        if matches!(extension, Some("xml" | "manifest")) {
            well_formed(&text).unwrap_or_else(|error| panic!("{name}: {error}\n{text}"));
            xml += 1;
        } else if extension == Some("rs") && name != "app_theme.rs" {
            syn::parse_file(&text).unwrap_or_else(|error| panic!("{name}: {error}\n{text}"));
        }
    }
    assert!(xml >= 7, "the Windows manifest and the Android XML files were checked");
    syn::parse_str::<syn::Expr>(&std::fs::read_to_string(out.join("app_theme.rs")).expect("theme"))
        .expect("the theme is an expression");
    ico_holds_the_picture(&std::fs::read(out.join("demo.ico")).expect("icon"));
}

// L2-F25: the executable carried the build machine's paths, by way of the
// Rust that includes a catalogue or an asset.
#[test]
fn generated_rust_names_no_directory_of_the_machine_that_built_it() {
    let project = project("paths");
    let out = project.join("out");
    generate(&project, &out);
    // The directory's own name is in every way of writing its path.
    let directory = project.file_name().expect("a name").to_string_lossy().into_owned();
    let mut included = 0;
    for (path, bytes) in snapshot(&out) {
        if path.extension().is_some_and(|extension| extension == "rs") {
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(&directory), "{}: {text}", path.display());
            included += text.matches("include_").count();
        }
    }
    assert!(included >= 3, "two catalogues and an asset: {included}");
}

#[test]
fn a_malformed_configuration_stops_every_reader() {
    // L2-F8, L2.17: each reader of `rustnative.toml` reports a broken file
    // rather than using its defaults.
    let project = project("malformed");
    std::fs::write(project.join("rustnative.toml"), "[app\nname = ").expect("write");
    let script = Script { project: project.clone(), out: project.join("out") };
    let errors = [
        crate::prepare(&script).map(|_| ()).map_err(|error| error.to_string()),
        crate::styles::compile_styles_in(&script).map_err(|error| error.to_string()),
        crate::messages::compile_messages_in(&script).map_err(|error| error.to_string()),
    ];
    for error in errors {
        let error = error.expect_err("refused");
        assert!(error.contains("rustnative.toml") || error.contains("TOML"), "{error}");
    }
}

/// Checks that `text` is one well-formed XML document: every tag closed in
/// order, attributes unique and quoted, entities known, one root.
fn well_formed(text: &str) -> Result<(), String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(text);
    let (mut depth, mut roots) = (0usize, 0usize);
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(element) | Event::Empty(element) if depth == 0 && roots > 0 => {
                return Err(format!("a second root <{:?}>", element.name()));
            }
            Event::Start(element) => {
                attributes(&element)?;
                roots += usize::from(depth == 0);
                depth += 1;
            }
            Event::Empty(element) => {
                attributes(&element)?;
                roots += usize::from(depth == 0);
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or("an end tag with no start")?,
            Event::Text(text) => {
                text.decode().map_err(|error| error.to_string())?;
            }
            Event::GeneralRef(reference) => {
                let name = reference.decode().map_err(|error| error.to_string())?;
                let known = matches!(&*name, "lt" | "gt" | "amp" | "quot" | "apos");
                if !known
                    && reference.resolve_char_ref().map_err(|error| error.to_string())?.is_none()
                {
                    return Err(format!("an unknown entity &{name};"));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 || roots != 1 {
        Err(format!("{depth} tags left open, {roots} roots"))
    } else {
        Ok(())
    }
}

fn attributes(element: &quick_xml::events::BytesStart<'_>) -> Result<(), String> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| error.to_string())?;
        attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Checks an `.ico`'s one directory entry points at a PNG of the size the
/// entry states, and that a real decoder reads the icon's own picture there.
fn ico_holds_the_picture(ico: &[u8]) {
    assert_eq!(&ico[..6], &[0, 0, 1, 0, 1, 0], "one image");
    let read = |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]);
    let (size, offset) = (read(14) as usize, read(18) as usize);
    assert_eq!(offset + size, ico.len(), "the image is the rest of the file");
    let mut reader =
        png::Decoder::new(std::io::Cursor::new(&ico[offset..])).read_info().expect("a PNG");
    let mut pixels = vec![0; reader.output_buffer_size().expect("a small picture")];
    let frame = reader.next_frame(&mut pixels).expect("the pixels");
    reader.finish().expect("nothing is cut off");
    assert_eq!((frame.width, frame.height), (SIDE, SIDE));
    assert_eq!([ico[6], ico[7]].map(u32::from), [SIDE, SIDE], "the entry states the size");
    assert!(pixels == picture(), "the pixels are the icon's");
}
