# Vendored data

Data files copied or transcribed from elsewhere into the repository (gap
E8). `cargo deny` checks crates, not these: this page is where their
source, version, and licence are recorded, and how each is regenerated and
checked. Updating one is deliberate — replace the data, change the version
here and in the owning crate's `VENDORED.md` or module docs, and run the
checks named below.

| Data | Committed file | Source | Version | Licence | Regenerate | Checked by |
|---|---|---|---|---|---|---|
| Tailwind CSS default theme | `crates/rustnative-style/vendor/tailwind-theme-4.1.13.css` | `https://cdn.jsdelivr.net/npm/tailwindcss@4.1.13/theme.css` (npm `tailwindcss`, `theme.css`) | 4.1.13 | MIT (`crates/rustnative-style/vendor/LICENSE-tailwindcss`) | download the file at the new version; rename it; update `crates/rustnative-style/VENDORED.md` (digest) and `DEFAULT_THEME` | `the_vendored_theme_is_the_one_vendored_md_records` (`crates/rustnative-style/tests/vendored.rs`: the SHA-256 in `VENDORED.md`, and that `DEFAULT_THEME` includes that file); the palette tests compare converted colours with the published values |
| Unicode character widths | `crates/rustnative-tui/src/width/table.rs` | `https://www.unicode.org/Public/17.0.0/ucd/`: `EastAsianWidth.txt`, `emoji-data.txt` (under `emoji`), `DerivedGeneralCategory.txt` (under `extracted`) | Unicode 17.0.0 (the version `unicode-segmentation`'s grapheme tables use) | Unicode License v3 (`https://www.unicode.org/license.txt`) | `RUSTNATIVE_UCD_DIR=<folder with the three files> cargo test -p rustnative-tui -- --ignored regenerate` | staleness: `nightly.yml`'s `property-nightly` job downloads the three files, regenerates, and fails on any difference (`git diff --exit-code`); the generator refuses files of another Unicode version |
| CLDR cardinal plural rules | `crates/rustnative-i18n/src/plural.rs` (transcribed as functions) | `https://github.com/unicode-org/cldr/blob/release-45/common/supplemental/plurals.xml` | CLDR 45 | Unicode License v3 | by hand: the rules are code, not a table, so there is nothing to regenerate offline; compare `plurals.xml` of the new version for the shipped locales (en, de, fr, ar, he, pl, ru, ja, zh, ko) | the module's tests are CLDR's own sample numbers for each category |
| Subset fonts | none committed | the application's own font files (`rustnative_web::fonts::Font::new`) | — | the application's | written per build from the application's fonts | — (no font data is vendored; the subsetter ships code only) |

A data file not in this table is not vendored data: generated files that
the build writes (`docs/api/framework.json`, budgets) are inventoried in
[`formats.md`](formats.md).
