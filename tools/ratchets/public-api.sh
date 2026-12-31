#!/usr/bin/env bash
# Regenerates the public-API snapshots, `docs/api/crates/<crate>.txt`, one
# per published crate (Task 1.12), with `cargo public-api --simplified`.
# Needs the version of `cargo-public-api` that CI's `public-api` job
# installs, and that job's nightly toolchain in `RUSTUP_TOOLCHAIN` (rustdoc's
# JSON output is nightly-only). The job runs it and fails when the result
# differs from the committed files. The features and the target a crate is
# described with are those docs.rs takes: `api_features.py`, beside this.
#
# Where those are more than the default ones, `docs/api/features/<crate>.txt`
# says what they change: `+` is there with them only, `-` without them only. So
# a part that goes behind a feature, or a feature that is no default any more,
# is a difference to be reviewed too.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p docs/api/crates docs/api/features
rm -f docs/api/features/*.txt
defaults="$(mktemp)"
trap 'rm -f "$defaults"' EXIT
# The lines of the second file that the first does not have, each after a sign.
# `grep` answers 1 where there is none.
only() { { grep -vxFf "$2" "$3" || [ $? = 1 ]; } | sed "s/^/$1 /"; }
for manifest in crates/*/Cargo.toml; do
    crate="$(basename "$(dirname "$manifest")")"
    # The `rustnative` command: its library is for `fuzz/`, hidden, and no API.
    if [ "$crate" = rustnative ]; then continue; fi
    # Not published, or no library: no API.
    if grep -q '^publish = false' "$manifest"; then continue; fi
    if [ ! -f "$(dirname "$manifest")/src/lib.rs" ] && ! grep -q '^\[lib\]' "$manifest"; then continue; fi
    with="$(python3 -I tools/ratchets/api_features.py "$crate")"
    echo "== $crate $with"
    # shellcheck disable=SC2086 # words, and none is one
    cargo public-api -p "$crate" --simplified $with > "docs/api/crates/$crate.txt"
    heading="$(python3 -I tools/ratchets/api_features.py "$crate" --default)"
    if [ -z "$heading" ]; then continue; fi
    # shellcheck disable=SC2086 # words, and none is one
    cargo public-api -p "$crate" --simplified ${with%--features *} > "$defaults"
    {
        echo "$heading"
        only - "docs/api/crates/$crate.txt" "$defaults"
        only + "$defaults" "docs/api/crates/$crate.txt"
    } > "docs/api/features/$crate.txt"
done
