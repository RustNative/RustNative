# Vendored data

The files in `data/` are from the Unicode Common Locale Data Repository, copied
unchanged from CLDR 49. The data is © Unicode, Inc., used under the
Unicode License v3 (https://www.unicode.org/license.txt). Each file's own
header carries the notice, `likelySubtags.xml`'s and `plurals.xml`'s with
`SPDX-License-Identifier: Unicode-3.0`.
`tests/vendored.rs` checks each file against the digest recorded here.

- `data/likelySubtags.xml`: SHA-256 `114019e183cffd98262c8c137d40d215124f80d9ba474a594d6ffa1b551b0a96`.
- `data/plurals.xml`: SHA-256 `69a30c57a621de9c52ec6ca95fe7bf9f06df6f8c13ca71a72e447b532c92cff7`.
- `data/supplementalData.xml`: SHA-256 `745150ec1408d50e1a272b65654a5dd645f3e60f5cc2898b576f725b28538d1a`.

## `data/plurals.xml`

The cardinal plural rules, from
`https://raw.githubusercontent.com/unicode-org/cldr/release-49/common/supplemental/plurals.xml`.
`src/plural.rs` embeds the file and reads its rules at run time; nothing is
transcribed. Its tests check every `@integer` and `@decimal` sample in the
file against the category the file names, and that every rule in the file
parses.

## `data/likelySubtags.xml`

The likely subtags, from
`https://raw.githubusercontent.com/unicode-org/cldr/release-49/common/supplemental/likelySubtags.xml`.
Locale fallback needs only each language's likely script, and the script a
region implies where it differs (`zh_TW` is Traditional), so the crate
embeds `src/default-scripts.txt` (66 KB) instead of the whole file (0.9 MB).
`tests/vendored.rs` derives that table from this file and fails if they
differ.

## `data/supplementalData.xml`

The parent locales, from
`https://raw.githubusercontent.com/unicode-org/cldr/release-49/common/supplemental/supplementalData.xml`
(the tag `release-49` was commit `96e54b273d2da4ec6fbad350ba19ff23fa24a588`).
Of the file (0.4 MB) the crate needs only the locales whose parent is not
the less specific tag (`es_MX`, whose parent is `es_419`), so it embeds
`src/parent-locales.txt` (2.6 KB). `tests/vendored.rs` derives that table
from this file and fails if they differ. The file has no such parents for
plural rules, so those go from a region to its language.

## `src/formats.txt`

How each locale writes numbers, percentages, money, times, and dates: CLDR
48's data as Node.js's `Intl` writes it, collected by
`tools/cldr/formats.mjs` (`docs/vendored-data.md`). It is not copied from a
file of CLDR's, so it has no digest: `tests/formats.rs` makes it anew and
compares.

## Updating

Replace a file with a newer release's, update the version, URL, and digest
here and in `docs/vendored-data.md`, regenerate `src/default-scripts.txt`
when `likelySubtags.xml` changed (the test's `derive` is the recipe) and
`src/parent-locales.txt` when `supplementalData.xml` did (`derive_parents`),
write `src/formats.txt` anew after either (its rows are shared along the
locales' parents), and run `cargo test -p rustnative-i18n`.
