#!/usr/bin/env bash
# The scripts CI's judgement rests on, each given what it must not take for
# a success: a program that did not start, no test, no history. Everything
# runs in a temporary folder over programs that stand for the real ones.
# `gate.sh --self-test` runs this.
set -u
cd "$(dirname "$0")/../.."
root="$(pwd -P)"
folder="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$folder"' EXIT
python="${PYTHON:-python3}"

fail() { echo "$*" >&2; exit 1; }
# fake <folder> <program>, with its script on stdin.
fake() { mkdir -p "$1"; { echo '#!/usr/bin/env bash'; cat; } > "$1/$2"; chmod +x "$1/$2"; }
commit() { git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m "$1"; git rev-parse HEAD; }

# A push is all its commits, and a commit that nobody knows is no reason to
# judge fewer.
changed() {
    local started second last forked fork empty said path=crates/a/lib.rs
    script="$root/tools/gate/changed.sh"
    git init -q "$folder/history" && cd "$folder/history" || return 1
    git config core.autocrlf false
    git checkout -q -b master
    mkdir -p crates/a crates/b
    echo 1 > "$path"; echo 1 > crates/b/lib.rs; git add .; started="$(commit started)"
    echo 2 > "$path"; git add .; second="$(commit second)"
    last="$(commit last)"
    git update-ref refs/remotes/origin/master "$last"
    empty="$(git hash-object -t tree /dev/null)"
    base() { BASE_SHA="$1" GITHUB_REF="$2" "$script" base 2> /dev/null; }
    [ "$(base "$started" refs/heads/master)" = "$started" ] || fail "changed: not since what was there before the push"
    "$script" diff "$started" out.diff crates/a > /dev/null && grep -q '^+2' out.diff ||
        fail "changed: the first of two commits is not in the diff"
    said="$("$script" diff "$second" out.diff crates/a)" && [[ "$said" == *"nothing changed since $second"* ]] ||
        fail "changed: does not say that nothing changed: $said"
    "$script" diff "$started" out.diff crates/a ':!crates/gone' 2> /dev/null && fail "changed: takes a path that is not there"
    [ "$(base 0000000000000000000000000000000000000000 refs/heads/master)" = "$empty" ] ||
        fail "changed: a forced push to master is not everything"
    "$script" diff "$empty" out.diff crates > /dev/null && [ "$(grep -c '^+++' out.diff)" = 2 ] ||
        fail "changed: everything is not in the diff"
    git checkout -q -b topic "$second"; fork="$second"; forked="$(commit forked)"
    for before in "" 0000000000000000000000000000000000000000 "$last"; do
        [ "$(base "$before" refs/heads/topic)" = "$fork" ] || fail "changed: a new branch is not judged from '$before' since it left master"
    done
    git update-ref -d refs/remotes/origin/master
    [ "$(base "" refs/heads/topic)" = "$empty" ] || fail "changed: without a master it is not everything"
    git clone -q --depth 1 "file://$folder/history" "$folder/shallow" 2> /dev/null && cd "$folder/shallow" || return 1
    base "$forked" refs/heads/topic > /dev/null && fail "changed: is content with a part of the history"
    cd "$root"
}

# A run that did not start leaves the file of the run before it.
flake_runs() {
    local at="$folder/flakes"
    fake "$at" cargo <<'FAKE'
junit="$CARGO_TARGET_DIR/nextest/ci/junit.xml"
echo run >> "$CARGO_TARGET_DIR/started"
[ "$(wc -l < "$CARGO_TARGET_DIR/started")" -le "$GOOD_RUNS" ] || exit 101
mkdir -p "$(dirname "$junit")"
echo '<testsuites><testcase classname="a" name="b"><failure/></testcase></testsuites>' > "$junit"
exit 100
FAKE
    runs() { rm -f "$at/started"; PATH="$at:$PATH" CARGO_TARGET_DIR="$at" GOOD_RUNS="$1" tools/gate/flake-runs.sh 3 "$at/out" --workspace > /dev/null 2>&1; }
    runs 3 || fail "flake-runs: a test that fails ends it"
    [ "$(ls "$at/out" | wc -l | tr -d ' ')" = 3 ] || fail "flake-runs: keeps not each run"
    runs 1 && fail "flake-runs: takes a run that did not start for the one before it"
    return 0
}

# The binary released and the ones it is compared with are built alike.
released_cli() {
    local tree=() at one two
    fake "$folder/release-bin" cargo <<'FAKE'
printf '%s\n' "$*" "$SOURCE_DATE_EPOCH" "${CARGO_ENCODED_RUSTFLAGS//$'\x1f'/$'\n'}"
FAKE
    for at in one two/deeper; do
        at="$folder/release/$at"
        mkdir -p "$at/tools/release"
        cp tools/release/build-cli.sh "$at/tools/release/"
        (cd "$at" && git init -q && GIT_COMMITTER_DATE="1700000000 +0000" commit released) > /dev/null
        PATH="$folder/release-bin:$PATH" "$at/tools/release/build-cli.sh" > "$at/said" || fail "build-cli: fails"
        # The last prefix that fits wins, and the tree is often below the home folder.
        [ "$(tail -1 "$at/said")" = "--remap-path-prefix=$at=." ] || fail "build-cli: the tree's own path is not the last: $(cat "$at/said")"
        [ "$(sed -n 2p "$at/said")" = 1700000000 ] || fail "build-cli: the time is not the commit's"
    done
    one="$(sed '$d' "$folder/release/one/said")" two="$(sed '$d' "$folder/release/two/deeper/said")"
    [ "$one" = "$two" ] || fail "build-cli: two folders are built differently: $one / $two"
    # Whoever builds it for a release does it with that script.
    ! grep -n 'cargo build.*rustnative-cli' .github/workflows/release.yml | grep -v 'build: cargo build --release --locked -p rustnative-cli$' ||
        fail "release.yml builds the command by itself"
    [ "$(grep -c 'tools/release/build-cli.sh"\{0,1\}$' .github/workflows/release.yml)" = 2 ] ||
        fail "release.yml: not both jobs build with build-cli.sh"
}

# Wine runs what this build made, not what an earlier one left.
cross_test() {
    local at="$folder/cross" library
    library="$at/sysroot/lib/rustlib"
    mkdir -p "$library/src/rust/library" "$library/x86_64-pc-windows-gnu/lib"
    touch "$library/src/rust/library/Cargo.lock" "$library"/x86_64-pc-windows-gnu/lib/rs{begin,end}.o
    fake "$at" rustc <<< 'case "$*" in "--print sysroot") echo "$SYSROOT" ;; *) printf "commit-hash: 0\nrelease: 0\n" ;; esac'
    fake "$at" wine <<< 'echo "running $1"; [ -n "${NO_TEST:-}" ] || echo "test a ... ok"'
    fake "$at" cargo <<'FAKE'
[ "$1" = test ] || exit 0
for name in $BUILT; do
    echo '{"reason":"compiler-artifact","target":{"name":"'"$name"'","kind":["lib"]},"profile":{"test":true},"executable":"/new/'"$name"'.exe"}'
done
FAKE
    cross() { SYSROOT="$at/sysroot" PATH="$at:$PATH" BUILT="$1" NO_TEST="${2:-}" tools/windows-cross-test.sh 2>&1; }
    said="$(cross "rustnative_core rustnative_windows")" && [[ "$said" == *"running /new/rustnative_windows.exe"* ]] ||
        fail "windows-cross-test: does not run what was built: $said"
    cross rustnative_core > /dev/null && fail "windows-cross-test: is green without the backend's tests"
    cross "rustnative_core rustnative_windows" none > /dev/null && fail "windows-cross-test: is green where no test ran"
    return 0
}

# A git that fails looks like a push without a change.
pre_push() {
    local at="$folder/hook"
    fake "$at" cargo <<< 'exit 0'
    fake "$at" git <<< 'case "$1" in rev-parse) echo base ;; diff) [ -z "${BROKEN:-}" ] || exit 128 ;; esac'
    hook() { BROKEN="$1" PATH="$at:$PATH" PYTHON=true GATE_OUT="$at/out" tools/gate/hooks/pre-push > "$at/said" 2>&1; }
    hook "" || fail "pre-push: refuses a push without a change: $(cat "$at/said")"
    hook 1 && fail "pre-push: takes a git that fails for a push without a change"
    return 0
}

# Where one test program does not compile, Cargo still lists the others.
appverif() {
    local at="$folder/appverif" shell verifier tried=
    fake "$at" cargo <<'FAKE'
echo '{"reason":"compiler-artifact","profile":{"test":true},"executable":"none"}'
exit 101
FAKE
    printf '@echo {"reason":"compiler-artifact","profile":{"test":true},"executable":"none"}\r\n@exit /b 101\r\n' > "$at/cargo.cmd"
    case "$(uname -s)" in MINGW* | MSYS*) verifier="$at/cargo.cmd" ;; *) verifier="$at/cargo" ;; esac
    for shell in pwsh powershell; do
        command -v "$shell" > /dev/null || continue
        said="$(PATH="$at:$PATH" "$shell" -NoProfile -ExecutionPolicy Bypass -File tools/sanitizers/appverif.ps1 \
            -AppVerif "$verifier" 2>&1)" && fail "appverif.ps1 is green although a test does not compile: $said"
        [[ "$said" == *"ended with 101"* ]] || fail "appverif.ps1 failed for another reason: $said"
        tried=1
    done
    [ -n "$tried" ] || echo "appverif.ps1 not tried: no PowerShell here"
}

"$python" -I tools/gate/ran.py --self-test > /dev/null || exit 1
(changed) || exit 1
flake_runs
released_cli
# It is for Linux; the last line of a path there is no Windows program.
case "$(uname -s)" in MINGW* | MSYS*) echo "windows-cross-test.sh not tried: it is for Linux" ;; *) cross_test ;; esac
pre_push
appverif
echo "scripts self-test: ok"
