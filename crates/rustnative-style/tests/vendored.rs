//! The vendored files are the ones `VENDORED.md` describes (L1-F19): the
//! theme's bytes hash to the SHA-256 recorded there, and the file
//! `DEFAULT_THEME` includes is the one named there.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

#[test]
fn the_vendored_theme_is_the_one_vendored_md_records() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let record = std::fs::read_to_string(root.join("VENDORED.md")).unwrap();
    let file = record
        .lines()
        .find_map(|line| line.strip_prefix("## `")?.strip_suffix('`'))
        .expect("VENDORED.md names the theme file in a `## ` heading");
    let digest = record
        .lines()
        .find_map(|line| line.strip_prefix("- SHA-256: `")?.strip_suffix("`."))
        .expect("VENDORED.md records the theme's SHA-256");
    let bytes = std::fs::read(root.join(file)).unwrap();
    let actual = Sha256::digest(&bytes).iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").unwrap();
        hex
    });
    assert_eq!(actual, digest, "{file} is not the file VENDORED.md records");
    assert_eq!(
        rustnative_style::vocabulary::DEFAULT_THEME.as_bytes(),
        bytes,
        "DEFAULT_THEME includes another file than {file}"
    );
}
