#!/usr/bin/env bash
# The verification gate, one definition for contributors and CI (L11.1).
#
#   tools/gate/gate.sh [lint|notest|full]      (default: full)
#
#   lint    (or `quick`) fmt, clippy (and release clippy for the crates with
#           debug-only code), the ratchets and quarantine, the documents'
#           claims, the public-API ratchets' self-test, the scripts' modes,
#           the crates' publish order and package lists, pinned actions, and the claimed-targets list — what CI's `lint`
#           job runs
#   notest  lint, then rustdoc, the MSRV build, and cargo-deny
#   full    notest plus the workspace tests; on Linux the GTK backend's
#           tests run under `tools/linux-session.sh`, once per display
#           server in GATE_LINUX_SESSIONS (default `xvfb`; also
#           `wayland`, on a headless Weston, and `x11`)
#
# Prints one line per step; each step's full output is in $GATE_OUT
# (default target/gate/<step>.log) and, under CI, printed when it fails.
# Exits non-zero when any step failed. Runs from Git Bash on Windows too.
# The Android gate is `tools/gate/gate-android.sh`.
set -u
cd "$(dirname "$0")/../.."
mode="${1:-full}"
case "$mode" in lint | quick | notest | full) ;; *) echo "usage: $0 [lint|notest|full]" >&2; exit 2 ;; esac
OUT="${GATE_OUT:-target/gate}"
mkdir -p "$OUT"
# The first Python that runs: Windows' `python3` can be a Store stub.
for PYTHON in ${PYTHON:-python3 python}; do "$PYTHON" -c '' 2>/dev/null && break; done
failed=()

# step <name> <command...>: runs the command with its output in $OUT/<name>.log.
step() {
    local name="$1"
    shift
    printf '== %s ... ' "$name"
    if "$@" > "$OUT/$name.log" 2>&1; then
        echo ok
    else
        echo FAIL
        failed+=("$name")
        if [ -n "${CI:-}" ]; then
            cat "$OUT/$name.log"
        else
            grep -E '^(error|warning)|FAILED|panicked at|^[^ ].*: ' "$OUT/$name.log" | head -40
        fi
    fi
}

# Every `uses:` names a full commit SHA (L11-F4); the tag is a comment.
pinned_actions() {
    ! grep -nE '^\s*(- )?uses:\s*[^.]' .github/workflows/*.yml | grep -vE '@[0-9a-f]{40}(\s|$)'
}

# The toolchains workflows install are the pinned one, the MSRV, nightly,
# or `stable` (the latest-stable lane): moving rust-toolchain.toml without
# the workflows fails here rather than as a missing target on CI.
toolchains_agree() {
    local pinned msrv
    pinned="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
    msrv="$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)"
    ! grep -nE '^\s*toolchain:' .github/workflows/*.yml | grep -vE "toolchain: ($pinned|$msrv|nightly(-[0-9]{4}-[0-9]{2}-[0-9]{2})?|stable)\s*$" &&
        overrides_agree "$pinned"
}

# `rust-toolchain.toml` wins over the toolchain an action installs, so a job
# that installs another one (`toolchain: X`) must also set
# `RUSTUP_TOOLCHAIN: X`, or its cargo quietly runs the pin.
overrides_agree() {
    local file found=0
    for file in .github/workflows/*.yml; do
        awk -v pinned="$1" '
            function flush(  v) {
                for (v in want) if (!(v in have)) print FILENAME ": job " job " installs " v " without RUSTUP_TOOLCHAIN: " v
                split("", want); split("", have)
            }
            /^  [A-Za-z0-9_-]+:[ \t]*$/ { flush(); job = $1; next }
            /^[ \t]*toolchain:/ { v = $2; gsub(/"/, "", v); if (v != pinned) want[v] = 1 }
            /^[ \t]*RUSTUP_TOOLCHAIN:/ { v = $2; gsub(/"/, "", v); have[v] = 1 }
            END { flush() }
        ' "$file" | grep . && found=1
    done
    [ "$found" = 0 ]
}

ratchets() {
    "$PYTHON" -I tools/ratchets/count.py --self-test && "$PYTHON" -I tools/ratchets/count.py
}

# The tests the guarantees and the checklist name exist, and each backend's
# state in docs/status.toml follows the checklist (Task 1.10).
claims() {
    "$PYTHON" -I tools/ratchets/claims.py --self-test && "$PYTHON" -I tools/ratchets/claims.py
}

# The public-API ratchets' own logic, over their canary: the snapshots
# themselves are CI's `public-api` job's (Task 1.12).
sealing() {
    "$PYTHON" -I tools/ratchets/sealing.py --self-test
}

# Every shell script, and every script a workflow runs directly, keeps
# its executable bit (U26 re-review 1, item 2).
modes() {
    "$PYTHON" -I tools/ratchets/modes.py --self-test && "$PYTHON" -I tools/ratchets/modes.py
}

# The night runs each property test, and each follows `PROPTEST_CASES`.
property() {
    "$PYTHON" -I tools/ratchets/property.py --self-test && "$PYTHON" -I tools/ratchets/property.py
}

# The crates can be published in an order, and each package holds what it
# needs and nothing stray (Task 9.4). Compiles nothing; CI's
# `publish-dry-run` job builds the packages.
publishable() {
    "$PYTHON" -I tools/release/publish.py --self-test && "$PYTHON" -I tools/release/publish.py --check
}

quarantine() {
    "$PYTHON" -I tools/ratchets/quarantine.py --self-test &&
        "$PYTHON" -I tools/ratchets/quarantine.py &&
        "$PYTHON" -I tools/ratchets/quarantine.py --wallclock
}

ci_scripts() {
    "$PYTHON" -I tools/gate/targets.py --self-test &&
        "$PYTHON" -I tools/gate/targets.py --lint &&
        "$PYTHON" -I tools/gate/flakes.py --self-test
}

linux_backend() {
    local session
    for session in ${GATE_LINUX_SESSIONS:-xvfb}; do
        echo "== $session"
        tools/linux-session.sh "$session" cargo test -p rustnative-linux --no-fail-fast || return 1
    done
}

step fmt cargo fmt --all -- --check
step clippy cargo clippy --workspace --all-targets --all-features -- -D warnings
# Release drops `cfg(debug_assertions)` code: the crates that have some must
# still build without warnings there (CI's release jobs run -D warnings).
step clippy-release cargo clippy --release -p rustnative-core -p rustnative-headless -p rustnative-windows --all-targets --all-features -- -D warnings
step ratchets ratchets
step quarantine quarantine
step claims claims
step sealing sealing
step modes modes
step property property
step publishable publishable
step pinned-actions pinned_actions
step toolchains toolchains_agree
step ci-scripts ci_scripts
if [ "$mode" = notest ] || [ "$mode" = full ]; then
    if [ "$mode" = full ]; then
        if [ "$(uname -s)" = Linux ]; then
            step test cargo test --workspace --exclude rustnative-linux --no-fail-fast
            step test-linux-backend linux_backend
        else
            step test cargo test --workspace --no-fail-fast
        fi
    fi
    step doc env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
    step msrv cargo "+$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)" check --workspace --all-targets
    step deny cargo deny check
fi
if [ ${#failed[@]} -gt 0 ]; then
    echo "== failed: ${failed[*]} (logs in $OUT)"
    exit 1
fi
echo "== done"
