#!/usr/bin/env bash
# Builds the fuzz targets (fuzz/) with libFuzzer's coverage instrumentation
# on a stable toolchain — the flags `cargo fuzz build --sanitizer none
# --no-cfg-fuzzing` passes, without its nightly requirement — and runs one.
#
#   tools/fuzz-stable.sh build
#   tools/fuzz-stable.sh run <target> [libFuzzer flags…]
#
# CARGO_TARGET_DIR defaults to fuzz/target. No AddressSanitizer: that needs
# nightly (`cargo +nightly fuzz run --no-cfg-fuzzing`, the CI jobs).
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$here/fuzz/target}"
export RUSTFLAGS="-Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=4 \
-Cllvm-args=-sanitizer-coverage-inline-8bit-counters -Cllvm-args=-sanitizer-coverage-pc-table \
-Cllvm-args=-sanitizer-coverage-trace-compares -Cdebug-assertions -Coverflow-checks ${EXTRA_RUSTFLAGS:-}"
# An explicit target keeps the instrumentation off build scripts and proc
# macros, which run on the host (as `cargo fuzz` does).
host="$(rustc -vV | sed -n 's/^host: //p')"
case "${1:-}" in
  build) cargo build --release --target "$host" --manifest-path "$here/fuzz/Cargo.toml" --bins ;;
  run)
    target="$2"; shift 2
    corpus="$here/fuzz/corpus/$target"; mkdir -p "$corpus" "$here/fuzz/artifacts/$target"
    work="${FUZZ_WORK:-$CARGO_TARGET_DIR/corpus/$target}"; mkdir -p "$work"
    "$CARGO_TARGET_DIR/$host/release/$target" -artifact_prefix="$here/fuzz/artifacts/$target/" "$@" "$work" "$corpus" ;;
  *) echo "usage: $0 build | run <target> [flags]" >&2; exit 2 ;;
esac
