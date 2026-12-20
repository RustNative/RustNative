//! The vendored CLDR files are the ones `VENDORED.md` describes (review
//! M10): each hashes to the SHA-256 recorded there, and the default-script
//! table the crate embeds is derived from `likelySubtags.xml` unchanged.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::string_slice,
    reason = "a failed expectation in a test is the test failing"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn every_vendored_file_hashes_to_the_digest_vendored_md_records() {
    let record = std::fs::read_to_string(root().join("VENDORED.md")).unwrap();
    // Lines `- `data/<file>`: SHA-256 `<hex>`.`
    let recorded: BTreeMap<&str, &str> = record
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("- `")?;
            let (file, rest) = rest.split_once("`: SHA-256 `")?;
            Some((file, rest.strip_suffix("`.")?))
        })
        .collect();
    let mut vendored: Vec<String> = std::fs::read_dir(root().join("data"))
        .unwrap()
        .map(|entry| format!("data/{}", entry.unwrap().file_name().to_string_lossy()))
        .collect();
    vendored.sort();
    assert_eq!(
        recorded.keys().copied().collect::<Vec<_>>(),
        vendored,
        "VENDORED.md records each vendored file"
    );
    for (file, digest) in recorded {
        let bytes = std::fs::read(root().join(file)).unwrap();
        let actual = Sha256::digest(&bytes).iter().fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        });
        assert_eq!(actual, digest, "{file} is not the file VENDORED.md records");
    }
}

/// The table `data/default-scripts.txt` holds, derived from CLDR's likely
/// subtags: each language's likely script (`ha Latn`), then each
/// language-and-region whose likely script differs from its language's
/// (`zh_TW Hant`).
fn derive(likely: &str) -> String {
    let mut pairs = Vec::new();
    let mut rest = likely;
    while let Some(at) = rest.find("<likelySubtag from=\"") {
        rest = &rest[at + "<likelySubtag from=\"".len()..];
        let (from, after) = rest.split_once('"').unwrap();
        let (_, after) = after.split_once("to=\"").unwrap();
        let (to, _) = after.split_once('"').unwrap();
        pairs.push((from, to));
    }
    let script = |to: &str| to.split('_').nth(1).unwrap().to_owned();
    let languages: BTreeMap<&str, String> = pairs
        .iter()
        .filter(|(from, _)| !from.contains('_') && *from != "und")
        .map(|(from, to)| (*from, script(to)))
        .collect();
    let regions: BTreeMap<&str, String> = pairs
        .iter()
        .filter_map(|(from, to)| {
            let (language, region) = from.split_once('_')?;
            let plain = language != "und" && !region.contains('_') && region.len() != 4;
            (plain && languages.get(language) != Some(&script(to))).then(|| (*from, script(to)))
        })
        .collect();
    let mut out = String::new();
    for (tag, script) in languages.iter().chain(&regions) {
        writeln!(out, "{tag} {script}").unwrap();
    }
    out
}

#[test]
fn the_default_scripts_are_cldrs_likely_subtags() {
    let likely = std::fs::read_to_string(root().join("data/likelySubtags.xml")).unwrap();
    let table = std::fs::read_to_string(root().join("src/default-scripts.txt")).unwrap();
    assert!(
        derive(&likely) == table,
        "src/default-scripts.txt is not derived from data/likelySubtags.xml: regenerate it with this test's `derive`"
    );
}
