//! The translator finds the style file the server side finds (L7-F17): its
//! `rustnative.toml` reader and `rustnative-build`'s, which reads it as
//! `rustnative-macros` does, give the same file or both an error, on the
//! forms a hand-written reader got wrong.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::path::{Path, PathBuf};

/// `rustnative.toml`'s text, and what both readers find: the file's name,
/// `None` for no style file, or an error.
const TABLE: &[(&str, Result<Option<&str>, ()>)] = &[
    ("\u{feff}[style]\nfile = \"theme.css\"\n", Ok(Some("theme.css"))),
    ("[[style]]\nfile = \"theme.css\"\n", Err(())),
    ("[app]\nnotes = \"\"\"\n[style]\nfile = \"theme.css\"\n\"\"\"\n", Ok(Some("app.css"))),
    ("[app]\nnotes = '''\n[style]\nfile = \"theme.css\"\n'''\n", Ok(Some("app.css"))),
    ("[style]\nfile.x = 1\n", Err(())),
    ("[style.file]\nx = 1\n", Err(())),
    ("[style]]\n", Err(())),
    ("[\"a#b\"]\nk = 1\n[style]\nfile = \"theme.css\"\n", Ok(Some("theme.css"))),
    ("\"style\".\"file\" = \"theme.css\"\n", Ok(Some("theme.css"))),
    ("style . file = \"theme.css\"\n", Ok(Some("theme.css"))),
    ("style = { file = \"theme.css\" }\n", Ok(Some("theme.css"))),
    ("[style]\nfile = 'theme.css' # beside the crate\n", Ok(Some("theme.css"))),
    ("[style]\nfile = \"a\\e.css\"\n", Err(())),
    ("[style]\nfile = \"missing.css\"\n", Err(())),
    ("style = \"theme.css\"\n", Err(())),
    ("[package]\nname = \"x\"\n", Ok(Some("app.css"))),
    ("schema = 1\n[style]\nfile = \"theme.css\"\n", Ok(Some("theme.css"))),
    ("schema = 2\n[style]\nfile = \"theme.css\"\n", Err(())),
];

fn project(index: usize, config: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("style-config-{index}"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("rustnative.toml"), config).unwrap();
    std::fs::write(root.join("theme.css"), ".x { color: red; }\n").unwrap();
    std::fs::write(root.join("app.css"), ".y { color: blue; }\n").unwrap();
    root
}

#[test]
fn the_translator_and_the_build_read_rustnative_toml_alike() {
    for (index, (config, expected)) in TABLE.iter().enumerate() {
        let root = project(index, config);
        let translator = rustnative_webgen::style_file_in(&root);
        let build = rustnative_build::styles::style_file(&root);
        let name = |found: &Result<Option<PathBuf>, String>| {
            found
                .as_ref()
                .map(|path| {
                    path.as_ref()
                        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
                })
                .map_err(|_| ())
        };
        assert_eq!(name(&translator), name(&build), "{config:?}: {translator:?} / {build:?}");
        assert_eq!(
            name(&translator),
            (*expected).map(|name| name.map(str::to_owned)),
            "{config:?}: {translator:?}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn without_rustnative_toml_both_take_app_css() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("style-config-none");
    std::fs::create_dir_all(&root).unwrap();
    assert_eq!(rustnative_webgen::style_file_in(&root).unwrap(), None);
    assert_eq!(rustnative_build::styles::style_file(&root).unwrap(), None);
    std::fs::write(root.join("app.css"), ".y { color: blue; }\n").unwrap();
    assert_eq!(rustnative_webgen::style_file_in(&root).unwrap(), Some(root.join("app.css")));
    assert_eq!(rustnative_build::styles::style_file(&root).unwrap(), Some(root.join("app.css")));
    std::fs::remove_dir_all(&root).unwrap();
}
