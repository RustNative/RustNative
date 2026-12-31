#!/usr/bin/env bash
# Regenerates the public-API snapshots, `docs/api/crates/<crate>.txt`, one
# per published crate (Task 1.12), with `cargo public-api --simplified`.
# Needs the version of `cargo-public-api` that CI's `public-api` job
# installs, and that job's nightly toolchain in `RUSTUP_TOOLCHAIN` (rustdoc's
# JSON output is nightly-only). The job runs it and fails when the result
# differs from the committed files. The Windows and Android backends are
# described for their own targets, where their API is. Each crate is described
# with its default features only: Task 1.12 in OWED.md.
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
    case "$crate" in
        rustnative-windows) target=(--target x86_64-pc-windows-msvc) ;;
        rustnative-android) target=(--target aarch64-linux-android) ;;
        *) target=() ;;
    esac
    echo "== $crate"
    cargo public-api -p "$crate" --simplified "${target[@]}" > "docs/api/crates/$crate.txt"
done
