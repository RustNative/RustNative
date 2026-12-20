# Vendored data

`data/plurals.xml` is the Unicode Common Locale Data Repository's cardinal
plural rules, copied unchanged from CLDR 49
(`https://raw.githubusercontent.com/unicode-org/cldr/release-49/common/supplemental/plurals.xml`,
SHA-256 `69a30c57a621de9c52ec6ca95fe7bf9f06df6f8c13ca71a72e447b532c92cff7`).
The data is © Unicode, Inc., used under the Unicode License v3
(https://www.unicode.org/license.txt; the file's own header carries the
notice and `SPDX-License-Identifier: Unicode-3.0`).

`src/plural.rs` embeds the file and reads its rules at run time; nothing is
transcribed. Its tests check every `@integer` and `@decimal` sample in the
file against the category the file names, and that every rule in the file
parses. To update, replace the file with a newer release's, update the
version and digest here and in `docs/vendored-data.md`, and run
`cargo test -p rustnative-i18n`.
