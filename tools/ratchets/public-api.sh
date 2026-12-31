#!/usr/bin/env bash
# Regenerates the public-API snapshots, `docs/api/crates/<crate>.txt`, one
# per published crate (Task 1.12), with `cargo public-api --simplified`.
# Needs the version of `cargo-public-api` that CI's `public-api` job
# installs, and that job's nightly toolchain in `RUSTUP_TOOLCHAIN` (rustdoc's
# JSON output is nightly-only). The job runs it and fails when the result
# differs from the committed files. The features and the target a crate is
# described with are those docs.rs takes: `api_features.py`, beside this.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p docs/api/crates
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
done
