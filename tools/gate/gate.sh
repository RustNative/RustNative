#!/usr/bin/env bash
# The verification gate, one definition for contributors and CI (L11.1).
#
#   tools/gate/gate.sh [lint|notest|full]      (default: full)
#   tools/gate/gate.sh --self-test
#   tools/gate/gate.sh <step>...               one or more steps by name, such
#                                              as `msrv`, `deny` or `doc`,
#                                              which CI's jobs run this way
#
#   lint    (or `quick`) fmt, clippy (and release clippy for the crates with
#           debug-only code), the ratchets and quarantine, the documents'
#           claims, the public-API ratchets' self-test, typed errors, the
#           scripts' modes, the functions that hold a thread to write to the
#           database, the crates' publish order and package lists, pinned
#           actions, and the claimed-targets list — what CI's `lint` job runs
#   notest  lint, then rustdoc, the MSRV build, and cargo-deny
#   full    notest plus the workspace tests; on Linux the GTK backend's
#           tests run under `tools/linux-session.sh`, once per display
#           server in GATE_LINUX_SESSIONS (default `xvfb`; also
#           `wayland`, on a headless Weston, and `x11`)
#
# The tests need a browser and Node.js, and fail without. A machine that has
# not both says which it does without: GATE_WITHOUT=browser, or
# GATE_WITHOUT="browser node". The gate then ends by naming what it did not
# prove. For those two alone: it names each test that skipped for want of a
# JDK or of a packaging or signing tool, and is not to be told. A few still
# skip unseen, for a compiler for bindings or a display (OWED.md).
#
# Prints one line per step; each step's full output is in $GATE_OUT
# (default target/gate/<step>.log) and, under CI, printed when it fails.
# Exits non-zero when any step failed. Runs from Git Bash on Windows too.
# The Android gate is `tools/gate/gate-android.sh`.
set -u
cd "$(dirname "$0")/../.."
mode="${1:-full}"
. tools/gate/instruments.sh

# The gate over a cargo that stands for a machine with no browser and no
# Node.js: it fails, or names at its end each that it did without.
self_test() {
    local folder said without
    folder="$(mktemp -d)"
    trap "rm -rf '$folder'" EXIT
    cat > "$folder/cargo" <<'FAKE'
#!/bin/sh
[ "$1" != deny ] || echo "a-script not tried: no shell for it here"
[ "$1" = test ] || exit 0
[ -z "${RUSTNATIVE_BROWSER_REQUIRED:-}${RUSTNATIVE_NODE_REQUIRED:-}" ] || exit 101
echo "skipped a_page: no Chromium-family browser (set RUSTNATIVE_BROWSER)"
FAKE
    # As on Linux, with a desktop session that lacks something.
    printf '#!/bin/sh\necho Linux\n' > "$folder/uname"
    printf '#!/bin/sh\necho "skipped a-session::test: no session bus"\n' > "$folder/session"
    chmod +x "$folder/cargo" "$folder/uname" "$folder/session"
    # gate <GATE_WITHOUT>
    gate() {
        env -u CI PATH="$folder:$PATH" PYTHON=true GATE_OUT="$folder/out" GATE_SESSION="$folder/session" \
            RUSTNATIVE_BROWSER_REQUIRED="$2" RUSTNATIVE_NODE_REQUIRED="$2" GATE_WITHOUT="$1" \
            "$BASH" tools/gate/gate.sh full 2>&1
    }
    for without in "" browser node; do
        said="$(gate "$without" "")" &&
            { echo "green without both, told of '$without': $said"; return 1; }
        [[ "$said" == *"== failed: test "* ]] || { echo "failed for another reason: $said"; return 1; }
    done
    # Also where the variables are set already, and with a tab.
    said="$(gate $'browser\tnode' 1)" || { echo "red although told to do without: $said"; return 1; }
    for without in "every test that needs a browser" "every test that needs Node.js" \
        "skipped: a_page" "skipped: a-session::test" "== done, but"; do
        [[ "$said" == *"$without"* ]] || { echo "does not say '$without': $said"; return 1; }
    done
    gate nothing "" > /dev/null
    [ $? = 2 ] || { echo "GATE_WITHOUT=nothing is taken"; return 1; }
    # Workflows that cannot be read are not workflows in order.
    said="$(GATE_WORKFLOWS="$folder/none" gate "browser node" "")"
    [[ "$said" == *"== failed: pinned-actions toolchains "* ]] ||
        { echo "no fault found in workflows that are not there: $said"; return 1; }
    # One step by its name is that step alone, and one there is not is none.
    said="$(PATH="$folder:$PATH" PYTHON=true GATE_OUT="$folder/out" "$BASH" tools/gate/gate.sh deny 2>&1)"
    [ "$said" = $'== deny ... ok\na-script not tried: no shell for it here\n== done' ] || { echo "asked for deny: $said"; return 1; }
    for without in "deny no-step" "lint deny" "deny lint"; do
        PATH="$folder:$PATH" PYTHON=true GATE_OUT="$folder/out" "$BASH" tools/gate/gate.sh $without > /dev/null 2>&1
        [ $? = 2 ] || { echo "'$without' is taken"; return 1; }
    done
    # Nor does the log of a step that did not run now say anything.
    echo "skipped of-an-older-run: no browser" > "$folder/out/test.log"
    said="$(PATH="$folder:$PATH" PYTHON=true GATE_OUT="$folder/out" GATE_SESSION="$folder/session" \
        "$BASH" tools/gate/gate.sh test-linux-backend 2>&1)"
    [[ "$said" == *"skipped: a-session::test"* && "$said" != *of-an-older-run* ]] ||
        { echo "asked for test-linux-backend: $said"; return 1; }
    # And one that no check would read is not passed over.
    mkdir -p "$folder/workflows"
    cp .github/workflows/soak.yml "$folder/workflows/"
    cp .github/workflows/soak.yml "$folder/workflows/other.yaml"
    said="$(GATE_WORKFLOWS="$folder/workflows" gate "browser node" "")"
    [[ "$said" == *"== failed: pinned-actions toolchains "* ]] ||
        { echo "a workflow called .yaml is passed over: $said"; return 1; }
    # The one in PowerShell, on a machine without cargo.
    local shell tried=
    for shell in pwsh powershell; do
        shell="$(command -v "$shell")" || continue
        said="$(PATH="$folder/none" GATE_OUT="$folder/out" "$shell" -NoProfile -ExecutionPolicy Bypass \
            -File tools/gate/gate.ps1 no-cargo test 2>&1)" &&
            { echo "gate.ps1 is green without cargo: $said"; return 1; }
        [[ "$said" == *"exit=127 "* ]] || { echo "gate.ps1 failed for another reason: $said"; return 1; }
        echo "gate.ps1 tried in $shell"
        tried=1
    done
    [ -n "$tried" ] || echo "gate.ps1 not tried: no PowerShell here"
    PYTHON="$PYTHON" "$BASH" tools/gate/self-test.sh || return 1
    echo "gate self-test: ok"
}
# The first Python that runs: Windows' `python3` can be a Store stub.
for PYTHON in ${PYTHON:-python3 python}; do "$PYTHON" -c '' 2>/dev/null && break; done
if [ "$mode" = --self-test ]; then
    self_test
    exit
fi

OUT="${GATE_OUT:-target/gate}"
WORKFLOWS="${GATE_WORKFLOWS:-.github/workflows}"
mkdir -p "$OUT"
# shellcheck source=steps.sh
source tools/gate/steps.sh
case "$mode" in lint | quick | notest | full) alone "$@" ;; *) run_only "$@"; mode=full ;; esac

# What the workflows must hold to. Each check reads the workflow files it is
# given and prints what breaks its rule.

# Every `uses:` names a full commit SHA (L11-F4); the tag is a comment.
pinned_actions() {
    ! grep -HnE '^([^#]*[[:space:]{,])?uses:\s*[^.[:space:]]' "$@" | grep -vE 'uses:\s*[^[:space:]]+@[0-9a-f]{40}(\s|$)'
}

# The toolchains workflows install are the pinned one, the MSRV, nightly,
# or `stable` (the latest-stable lane): moving rust-toolchain.toml without
# the workflows fails here rather than as a missing target on CI. And
# `rust-toolchain.toml` wins over the toolchain an action installs, so a job
# that installs another one (`toolchain: X`) must also set
# `RUSTUP_TOOLCHAIN: X`, or its cargo quietly runs the pin.
toolchains_agree() {
    local pinned msrv file found=0
    pinned="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
    msrv="$(msrv_of_the_workspace)"
    grep -HnE '^([^#]*[[:space:]{,])?toolchain:\s' "$@" |
        grep -vE "toolchain: (${pinned//./\\.}|${msrv//./\\.}|nightly(-[0-9]{4}-[0-9]{2}-[0-9]{2})?|stable)\s*$" && found=1
    for file in "$@"; do
        awk -v pinned="$pinned" '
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

# A job runs a step of the gate by its name here, and does not write its
# commands out again (Task 1.15): a change in one place would miss the other.
no_step_repeated() {
    ! grep -HnE '^[^#]*\bcargo (deny|doc|(clippy|check|test) -p rustnative-android)\b|^[^#]*\bcargo \+' "$@"
}

# A job that may write (a permission of its token, or an attestation) runs no
# code of a dependency: a build script can read what its job may do. So it does
# not build, its checkout leaves no token behind, and it puts no expression into
# a script, where what another job found would be run. No workflow gives such a
# right to all its jobs, nor leaves their rights to the repository's setting.
# Not seen: an expression in the `script:` of `actions/github-script`.
writes_build_nothing() {
    local file found=0
    for file in "$@"; do
        awk '
            function say(what) { print FILENAME ": " (job == "" ? "every job" : "job " job) " may write, and " what }
            function flush(  i) {
                if (writes) {
                    for (i = 1; i <= n; i++) say(found[i])
                    if (kept > 0) say("its checkout keeps the token (persist-credentials: false)")
                }
                writes = kept = n = script = 0
            }
            /^---/ { flush(); job = ""; jobs = rights = 0; next } # the canary holds two
            /^[ \t]*$/ { next }
            { match($0, /^[ \t]*(- )?/); depth = RLENGTH }
            script && depth <= script { script = 0 }
            !script && /^[ \t]*#/ { next } # in a script it is filled in all the same
            /^permissions:/ { rights = 1 }
            /^jobs:/ {
                if (writes) say("no job asked for it")
                if (!rights) print FILENAME ": says nothing of permissions for the whole workflow"
                writes = 0; jobs = 1; next
            }
            jobs && /^  [A-Za-z0-9_-]+:[ \t]*$/ { flush(); job = $1; sub(/:$/, "", job); next }
            /^[ \t]*(- )?run:/ { script = depth }
            script && /\$\{\{/ { found[++n] = "runs an expression: " $0 }
            !/^[ \t]*(- )?name:/ && /(^|[ {,])[a-z-]+:[ \t]*["\047]?write["\047]?([ \t,}]|$)|write-all/ && !script { writes = 1 }
            /uses:.*actions\/checkout@/ { kept++ }
            /persist-credentials:[ \t]*false/ { kept-- }
            /(^|[^A-Za-z_-])(cargo|rustc|npm|make|pip|pipx) |build-cli|rust-toolchain@|rust-cache@|install-action@/ { found[++n] = "builds: " $0 }
            END { flush() }
        ' "$file" | grep . && found=1
    done
    [ "$found" = 0 ]
}

# refuses <count> <check>: `check` finds exactly the `count` lines planted
# in `canaries/<check>.yml`, so it can still fail (E12).
refuses() {
    local found
    found="$("$2" "tools/gate/canaries/$2.yml")" && { echo "$2 accepted its canary"; return 1; }
    [ "$(grep -c . <<< "$found")" = "$1" ] || { echo "$2: not the $1 planted lines:"; echo "$found"; return 1; }
}

# workflows <count> <check>: the check's canary, then this repository.
workflows() {
    local file
    for file in "$WORKFLOWS"/*.yaml; do
        [ ! -e "$file" ] || { echo "error: call it .yml, or no check reads $file"; return 1; }
    done
    for file in "$WORKFLOWS"/*.yml; do
        [ -r "$file" ] || { echo "error: cannot read $file"; return 1; }
    done
    refuses "$1" "$2" && "$2" "$WORKFLOWS"/*.yml
}

msrv_of_the_workspace() {
    sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml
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
# themselves are CI's `public-api` job's (Task 1.12). And that no feature
# is left out of them.
sealing() {
    "$PYTHON" -I tools/ratchets/sealing.py --self-test \
        && "$PYTHON" -I tools/ratchets/api_features.py --self-test && "$PYTHON" -I tools/ratchets/api_features.py
}

# No public signature of a published crate has text as its error (ERR-1).
typed_errors() {
    "$PYTHON" -I tools/ratchets/string_errors.py --self-test && "$PYTHON" -I tools/ratchets/string_errors.py
}

# Every shell script, and every script a workflow runs directly, keeps
# its executable bit (U26 re-review 1, item 2).
modes() {
    "$PYTHON" -I tools/ratchets/modes.py --self-test && "$PYTHON" -I tools/ratchets/modes.py
}

# No text and no comment names a session of ours ("by" and eight digits of
# its id): it says how a thing was found, which a reader can use.
session_names() {
    local form='(^|[^[:alnum:]])by [0-9a-f]{8}([^[:alnum:]]|$)' status=0
    printf '(found by %s)\n' 0a1b2c3d | grep -qE "$form" || return 1
    git grep -nIE "$form" || status=$?
    # 1: nothing found; more than that: git could not look.
    [ "$status" -eq 1 ]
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

# No function waits for the database's writer on a thread of the runtime
# (L9-F40).
writers() {
    "$PYTHON" -I tools/ratchets/writers.py --self-test && "$PYTHON" -I tools/ratchets/writers.py
}

quarantine() {
    "$PYTHON" -I tools/ratchets/quarantine.py --self-test &&
        "$PYTHON" -I tools/ratchets/quarantine.py &&
        "$PYTHON" -I tools/ratchets/quarantine.py --wallclock
}

# under_no_panic <folder>: each function there under the `no-panic` crate's
# attribute, as `<file>:<name>`.
under_no_panic() {
    grep -rl --include='*.rs' 'no_panic::no_panic' "$1" | tr '\n' '\0' | xargs -0 awk '
        /^[ \t]*#\[.*no_panic\)?\]/ { want = 1; next }
        want && match($0, /fn [a-z_0-9]+/) { print FILENAME ":" substr($0, RSTART + 3, RLENGTH - 3); want = 0 }'
}

# The small readers under a decoder are linked, optimized, with proof that no
# panic is in them (the `no-panic` crate; plan U3). A whole decoder allocates,
# and so may panic: the fuzz targets and property tests hold those.
never_panics() {
    local crate file name found crates=""
    found="$(under_no_panic tools/gate/canaries | wc -l)"
    [ "$found" -eq 3 ] || { echo "not the 3 functions planted in tools/gate/canaries/under_no_panic.rs"; return 1; }
    # What nothing calls is not linked, and would pass unproved: each has a
    # `#[used]` static that names it.
    while IFS=: read -r file name; do
        crate="${file#crates/}"
        crates+="${crate%%/*}"$'\n'
        grep -A1 -F '#[used]' "$file" | grep -qE "= $name;" || {
            echo "$file: \`$name\` is under \`no_panic\` and in no \`#[used]\` static"
            return 1
        }
    done < <(under_no_panic crates)
    [ -n "$crates" ] || { echo "no function is under \`no_panic\`"; return 1; }
    for crate in $(sort -u <<< "$crates"); do
        cargo rustc -p "$crate" --lib --profile=test -- --cfg never_panics -C opt-level=3 -C debug-assertions=off -C overflow-checks=off || return 1
    done
}

# The proofs for Kani still fit the code they are about (gap E.6): checked
# against a stand-in, since Kani itself runs only in the nightly `kani` job.
proofs() {
    local at=target/kani-stand-in crate
    mkdir -p "$at"
    rustc --edition 2024 --crate-type proc-macro --out-dir "$at" tools/gate/kani/kani_proof.rs &&
        rustc --edition 2024 --crate-type lib --emit metadata,link --out-dir "$at" -L "$at" tools/gate/kani/kani.rs || return 1
    for crate in rustnative-types rustnative-core; do
        cargo rustc -p "$crate" --lib --profile check -- --cfg kani --extern "kani=$PWD/$at/libkani.rmeta" -L "$PWD/$at" -A dead_code || return 1
    done
}

ci_scripts() {
    "$PYTHON" -I tools/gate/format.py --self-test &&
        "$PYTHON" -I tools/gate/targets.py --self-test &&
        "$PYTHON" -I tools/gate/targets.py --lint &&
        "$PYTHON" -I tools/gate/features.py --self-test &&
        "$PYTHON" -I tools/gate/flakes.py --self-test &&
        "$PYTHON" -I tools/gate/left.py --self-test &&
        "$PYTHON" -I tools/gate/ran.py --lint &&
        "$PYTHON" -I tools/gate/apt.py --self-test &&
        "$PYTHON" -I tools/gate/apt.py --lint &&
        "$PYTHON" -I tools/gate/mutants.py --self-test &&
        "$PYTHON" -I tools/gate/coverage.py --self-test &&
        "$PYTHON" -I tools/gate/zap.py --self-test &&
        "$PYTHON" -I tools/gate/zap.py --lint &&
        whole_pushes
}

# A job that compares with `HEAD~1` judges the last commit of a push alone.
whole_pushes() {
    ! grep -nE 'HEAD[~^]' "$WORKFLOWS"/*.yml || { echo "error: compare with what tools/gate/changed.sh says"; return 1; }
}

linux_backend() {
    local session
    for session in ${GATE_LINUX_SESSIONS:-xvfb}; do
        echo "== $session"
        "${GATE_SESSION:-tools/linux-session.sh}" "$session" cargo test -p rustnative-linux --no-fail-fast || return 1
    done
}

# Not `cargo fmt --all`: its one command line is longer than Windows takes.
step fmt "$PYTHON" -I tools/gate/format.py --check
step clippy cargo clippy --workspace --all-targets --all-features -- -D warnings
# Release drops `cfg(debug_assertions)` code: the crates that have some must
# still build without warnings there (CI's release jobs run -D warnings).
step clippy-release cargo clippy --release -p rustnative-core -p rustnative-headless -p rustnative-windows --all-targets --all-features -- -D warnings
step ratchets ratchets
step quarantine quarantine
step claims claims
step sealing sealing
step typed-errors typed_errors
step modes modes
step session-names session_names
step property property
step writers writers
step publishable publishable
step pinned-actions workflows 6 pinned_actions
step toolchains workflows 4 toolchains_agree
step repeated workflows 5 no_step_repeated
step write-rights workflows 9 writes_build_nothing
step proofs proofs
step never-panics never_panics
step ci-scripts ci_scripts
# Not in the gate that the self-test runs, whose cargo and Python are none.
[ "$PYTHON" = true ] || step gate-self-test "$BASH" tools/gate/gate.sh --self-test
if [ "$mode" = notest ] || [ "$mode" = full ]; then
    if [ "$mode" = full ]; then
        require_instruments
        if [ "$(uname -s)" = Linux ]; then
            step test cargo test --workspace --exclude rustnative-linux --no-fail-fast
            step test-linux-backend linux_backend
        else
            step test cargo test --workspace --no-fail-fast
        fi
    fi
    step doc cargo doc --workspace --no-deps
    step msrv cargo "+$(msrv_of_the_workspace)" check --workspace --all-targets
    step deny cargo deny check
fi
unproved=""
# Only what this run tested: a step's log stays there for the next one.
logs=()
for name in test test-linux-backend; do
    [[ "$ran" != *" $name "* ]] || logs+=("$OUT/$name.log")
done
[ ${#logs[@]} = 0 ] || unproved="$(not_proved "${logs[@]}")"
[ -z "$unproved" ] || echo "$unproved"
finish "${unproved:+, but for what is not proved}"
