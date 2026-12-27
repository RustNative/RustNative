#!/usr/bin/env bash
# The Android gate: clippy for the device target, every ABI, the host
# tests, the MSRV build, rustdoc, and the device suite.
#
#   tools/gate/gate-android.sh [quick]     (`quick` skips the device suite)
#   tools/gate/gate-android.sh <step>...   one or more steps by name, as CI does
#
# Needs the SDK and NDK `tools/android-env.sh` finds (ANDROID_HOME,
# ANDROID_NDK_HOME) and, without `quick`, a phone or emulator on adb.
# One line per step; full output in $GATE_OUT (default target/gate-android).
set -u
cd "$(dirname "$0")/../.."
OUT="${GATE_OUT:-target/gate-android}"
mkdir -p "$OUT"
# shellcheck source=../android-env.sh
source tools/android-env.sh
export MSYS_NO_PATHCONV=1
# The first Python that runs: Windows' `python3` can be a Store stub.
for PYTHON in ${PYTHON:-python3 python}; do "$PYTHON" -c '' 2>/dev/null && break; done
# shellcheck source=steps.sh
source tools/gate/steps.sh
case "${1:-quick}" in quick) alone "$@" ;; *) run_only "$@" ;; esac

clippy_android() {
    local examples
    # What `export_main!` writes is linted where it is expanded: in every example that has it.
    examples="$(grep -rl 'export_main!' examples/*/src | cut -d/ -f2 | sort -u | sed 's/^/-p /')"
    [ -n "$examples" ] || { echo "error: found no example with export_main!"; return 1; }
    cargo clippy -p rustnative-android --no-deps --target aarch64-linux-android -- -D warnings &&
        cargo clippy -p rustnative-android --no-deps --target aarch64-linux-android --features device-tests -- -D warnings &&
        cargo clippy $examples --lib --no-deps --target aarch64-linux-android -- -D warnings
}
check_abis() {
    local target
    for target in armv7-linux-androideabi x86_64-linux-android i686-linux-android; do
        cargo check -p rustnative-android --target "$target" || return 1
    done
}
host_tests() {
    cargo test -p rustnative-android &&
        "$PYTHON" -I tools/gate/ran.py android -- cargo test -p rustnative-build android
}

step clippy-android clippy_android
step check-abis check_abis
step test-host host_tests
step msrv cargo "+$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)" check -p rustnative-android --target aarch64-linux-android
step device-verdict bash tools/android-device-test.sh --self-test
step doc env RUSTDOCFLAGS="-D warnings" cargo doc -p rustnative-android --target aarch64-linux-android --no-deps
if [ "${1:-}" != quick ]; then
    step device bash tools/android-device-test.sh
fi
finish
