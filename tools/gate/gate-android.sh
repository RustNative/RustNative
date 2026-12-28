#!/usr/bin/env bash
# The Android gate: clippy for the device target, every ABI, the host
# tests, the MSRV build, rustdoc, and the device suite.
#
#   tools/gate/gate-android.sh [quick]     (`quick` skips the device suite)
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
failed=()

step() {
    local name="$1"
    shift
    printf '== %s ... ' "$name"
    if "$@" > "$OUT/$name.log" 2>&1; then
        echo ok
    else
        echo FAIL
        failed+=("$name")
        if [ -n "${CI:-}" ]; then cat "$OUT/$name.log"; else grep -E '^error|FAILED|panicked at|crashed|did not run' -A6 "$OUT/$name.log" | head -40; fi
    fi
}

clippy_android() {
    cargo clippy -p rustnative-android --no-deps --target aarch64-linux-android -- -D warnings &&
        cargo clippy -p rustnative-android --no-deps --target aarch64-linux-android --features device-tests -- -D warnings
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
if [ ${#failed[@]} -gt 0 ]; then
    echo "== failed: ${failed[*]} (logs in $OUT)"
    exit 1
fi
echo "== done"
