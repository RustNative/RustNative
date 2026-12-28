#!/usr/bin/env bash
# Builds the `rustnative` command as it is released for Linux: the same
# commit gives the same bytes in any folder (STANDARDS.md, SUP-7).
# `release.yml` builds what it attaches with it, and then twice more to
# compare. Whoever rebuilds a release runs it on the release's commit, with
# the toolchain of `rust-toolchain.toml` and the linker of the same system.
set -euo pipefail
cd "$(dirname "$0")/../.."
tree="$(pwd -P)"
SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
export SOURCE_DATE_EPOCH
# Of the prefixes that fit a path rustc takes the last. Cargo names symbols
# by a hash of its flags, but leaves these out of it.
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~"
CARGO_ENCODED_RUSTFLAGS+=$'\x1f'"--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=~/.cargo"
CARGO_ENCODED_RUSTFLAGS+=$'\x1f'"--remap-path-prefix=$tree=."
export CARGO_ENCODED_RUSTFLAGS
exec cargo build --release --locked -p rustnative-cli
