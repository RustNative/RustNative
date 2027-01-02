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

# A pass that did not run leaves the file of the pass before it, and one that
# cannot end in time would take the count with it.
flake_runs() {
    local at="$folder/flakes" said
    fake "$at" date <<'FAKE'
cat "$CARGO_TARGET_DIR/clock"
FAKE
    # Takes the minutes of its kind; pass BROKEN runs no tests, pass CUT is interrupted.
    fake "$at" cargo <<'FAKE'
junit="$CARGO_TARGET_DIR/nextest/ci/junit.xml"
case " $* " in
    *" --no-run "*) minutes="$BUILD" ;;
    *" --test-threads 64 "*) minutes="$MANY" ;;
    *" --test-threads 1 "*) minutes="$ONE" ;;
esac
echo $(($(cat "$CARGO_TARGET_DIR/clock") + minutes * 60)) > "$CARGO_TARGET_DIR/clock"
case " $* " in *" --no-run "*) exit "${BUILDS:-0}" ;; esac
echo pass >> "$CARGO_TARGET_DIR/begun"
[ "$(wc -l < "$CARGO_TARGET_DIR/begun")" -ne "${BROKEN:-0}" ] || exit 101
mkdir -p "$(dirname "$junit")"
echo '<testsuites><testcase classname="a" name="b"><failure/></testcase></testsuites>' > "$junit"
[ "$(wc -l < "$CARGO_TARGET_DIR/begun")" -ne "${CUT:-0}" ] || kill -INT "$PPID"
exit 100
FAKE
    # passes <how many> <in minutes>: the kept files
    passes() {
        rm -rf "$at/out" "$at/begun"; echo 1700000000 > "$at/clock"
        mkdir -p "$at/nextest/ci"; echo '<testsuites/>' > "$at/nextest/ci/junit.xml" # an earlier build's
        # A shell in the background ignores an interrupt, and so would this.
        PATH="$at:$PATH" CARGO_TARGET_DIR="$at" perl -e '$SIG{INT} = "DEFAULT"; exec @ARGV' \
            tools/gate/flake-runs.sh "$1" "$2" "$at/out" --workspace > "$at/said" 2>&1 || return 1
        (cd "$at/out" && echo *.xml)
    }
    export PYTHON="$python" BUILD=10 MANY=20 ONE=60
    said="$(passes 4 200)" && [ "$said" = "1-64.xml 2-1.xml 3-64.xml 4-1.xml" ] || fail "flake-runs: not each pass of its kind is kept: $said"
    said="$(passes 5 150)"
    [ "$said" = "1-64.xml 2-1.xml 3-64.xml 5-64.xml" ] || fail "flake-runs: begins a pass that cannot end, or leaves out one that can: $said"
    grep -q '^pass 4 of 5 (1 at once) not begun: it needs 60 minutes, 40 are left$' "$at/said" || fail "flake-runs: does not say what it left out: $(cat "$at/said")"
    said="$(MANY=60 passes 2 100)" && [ "$said" = "1-64.xml" ] || fail "flake-runs: one at a time is no faster than many: $said"
    said="$(BROKEN=1 passes 3 200)" && [ "$said" = "2-1.xml 3-64.xml" ] || fail "flake-runs: takes an earlier file for a pass that did not run, or ends with it: $said"
    grep -q '^did not run the tests' "$at/out/1-64.txt" || fail "flake-runs: does not keep why a pass did not run"
    PYTHON=false passes 2 200 > /dev/null && fail "flake-runs: goes on beside a program that an earlier pass left"
    [ "$(cat "$at/begun")" = pass ] && grep -q '^did not run: what an earlier pass' "$at/out/2-1.txt" || fail "flake-runs: does not say what stopped it"
    CUT=2 passes 3 200 > /dev/null && fail "flake-runs: goes on after an interrupt"
    [ "$(cd "$at/out" && echo *)" = "1-64.xml" ] || fail "flake-runs: takes a pass that was cut off for a whole one"
    BUILDS=101 passes 2 200 > /dev/null && fail "flake-runs: is green over tests that do not build"
    unset BUILD MANY ONE
    return 0
}

# The legs of one system are one issue, each with its text.
flake_issue() {
    local at="$folder/issue" said leg
    fake "$at" gh <<'FAKE'
[ "$1 $2" != "issue list" ] || { echo "$OPEN"; exit; }
[ "$1" != issue ] || { echo "$1 $2 $*"; cat body.md; } >> gh.txt
FAKE
    sed -n '/^      - name: file each$/,$p' .github/workflows/nightly.yml | sed '1,/^        run: |$/d; s/^          //' > "$at/file-each"
    # filed <the open issue's number>
    filed() {
        rm -f "$at/gh.txt"
        (cd "$at" && OPEN="$1" PATH="$at:$PATH" GITHUB_SERVER_URL=u GITHUB_REPOSITORY=r GITHUB_RUN_ID=1 GITHUB_SHA=c bash -eo pipefail file-each) > /dev/null || return 1
        cat "$at/gh.txt" 2> /dev/null
    }
    said="$(filed "" || true)" && [ -z "$said" ] || fail "file each: files nothing found: $said"
    for leg in 1 2 10; do
        mkdir -p "$at/found/issue-flaky-ubuntu-latest-$leg"
        { echo "Leg $leg of 10:"; seq 1 20000; } > "$at/found/issue-flaky-ubuntu-latest-$leg/body.txt"
    done
    for said in "$(filed "")" "$(filed 7)"; do
        [ "$(grep -c '^issue ' <<< "$said")" = 1 ] || fail "file each: not one issue for the legs of one system"
        [ "$(grep -c '^    Leg [0-9]* of 10:$' <<< "$said")" = 3 ] || fail "file each: leaves out a leg"
        [ "$(grep -c "^    (cut here; .* issue-flaky-ubuntu-latest-[0-9]*)$" <<< "$said")" = 3 ] || fail "file each: does not say where it cut"
        [ "${#said}" -lt 65536 ] || fail "file each: more than an issue holds"
    done
    rm -r "$at/found/"*-10; echo "Leg 1 of 10:" > "$at/found/issue-flaky-ubuntu-latest-1/body.txt"
    [ "$(filed 7 | grep -c "(cut here")" = 1 ] || fail "file each: says that it cut what is whole"
    [[ "$said" == "issue comment issue comment 7 "* ]] || fail "file each: opens a second issue"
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
    local at="$folder/cross" library name names file stuck
    library="$at/sysroot/lib/rustlib"
    mkdir -p "$library/src/rust/library" "$library/x86_64-pc-windows-gnu/lib"
    touch "$library/src/rust/library/Cargo.lock" "$library"/x86_64-pc-windows-gnu/lib/rs{begin,end}.o
    fake "$at" rustc <<< 'case "$*" in "--print sysroot") echo "$SYSROOT" ;; *) printf "commit-hash: 0\nrelease: 0\n" ;; esac'
    fake "$at" wine <<< 'echo "running $*"; [ -n "${NO_TEST:-}" ] || echo "test a ... ok"'
    fake "$at" timeout <<< '[ -z "${ENDS:-}" ] || { printf "test stuck ... "; exit "$ENDS"; }; echo "limit $3"; shift 3; "$@"'
    fake "$at" cargo <<'FAKE'
[ "$1" = test ] || exit 0
for name in $BUILT; do
    echo '{"reason":"compiler-artifact","target":{"name":"'"$name"'","kind":["lib"]},"profile":{"test":true},"executable":"/new/'"$name"'.exe"}'
done
FAKE
    cross() { SYSROOT="$at/sysroot" ENDS="${3:-}" PATH="$at:$PATH" BUILT="$1" NO_TEST="${2:-}" tools/windows-cross-test.sh 2>&1; }
    said="$(cross "rustnative_core rustnative_windows")" && [ "$(grep -c '^running /new/rustnative_core.exe ' <<< "$said")" = 1 ] ||
        fail "windows-cross-test: does not run what was built: $said"
    cross rustnative_core > /dev/null && fail "windows-cross-test: is green without the backend's tests"
    cross "rustnative_core rustnative_windows" none > /dev/null && fail "windows-cross-test: is green where no test ran"
    [[ "$said" != *"running /new/rustnative_windows.exe"* ]] || fail "windows-cross-test: runs the backend's tests: $said"
    [[ "$said" == *"limit 15m"* ]] || fail "windows-cross-test: a test may hang for ever: $said"
    stuck="$(cross "rustnative_core rustnative_windows" "" 124)" && fail "windows-cross-test: is green where a test hung"
    [[ "$stuck" == *"test stuck ..."* ]] || fail "windows-cross-test: does not say which test hung: $stuck"
    # What is left out under Wine is there, and left out by its whole name.
    [[ "$said" == *" --exact --skip "* ]] || fail "windows-cross-test: leaves out parts of names: $said"
    names="$(grep -o -- '--skip [^ ]*' <<< "$said" | sort -u | cut -d' ' -f2)"
    [ -n "$names" ] || fail "windows-cross-test: leaves nothing out"
    for name in $names; do
        file="${name%::*}" file="${file%::tests}" file="src/${file//:://}.rs"
        git grep -qw "fn ${name##*::}" -- "crates/rustnative-core/$file" ||
            fail "windows-cross-test: leaves out $name, which is no test"
    done
    return 0
}

# A git that fails looks like a push without a change.
pre_push() {
    local at="$folder/hook"
    fake "$at" cargo <<< 'exit 0'
    fake "$at" git <<< 'case "$1" in rev-parse) echo base ;; grep) exit 1 ;; diff) [ -z "${BROKEN:-}" ] || exit 128 ;; esac'
    hook() { BROKEN="$1" PATH="$at:$PATH" PYTHON=true GATE_OUT="$at/out" tools/gate/hooks/pre-push > "$at/said" 2>&1; }
    hook "" || fail "pre-push: refuses a push without a change: $(cat "$at/said")"
    hook 1 && fail "pre-push: takes a git that fails for a push without a change"
    return 0
}

# Where one test program does not compile, Cargo still lists the others; and
# a program that ended in the middle, a stop that only the log of another
# process than the last tells, and a log that is not there or cannot be read
# are no success, and none of them hides the rest.
appverif() {
    local at="$folder/appverif" case shell own verifier debugger program said tried=
    mkdir -p "$at/package"; : > "$at/package/Cargo.toml"
    # One file stands for Cargo, a test program and the verifier. Python says
    # its process id as the script sees it: under Windows that of the `.cmd`.
    cat > "$at/stand-in.py" <<'FAKE'
import json, os, pathlib, sys, time
at, (me, *args) = pathlib.Path(__file__).parent, sys.argv[1:]
case, logs = os.environ["CASE"], at / "logs"
def log(pid, entry=""):
    with logs.open("a") as f: print(f'<l:logfile xmlns:l="Application Verifier"><l:logSession TimeStarted="now" PID="{pid}">{entry}</l:logSession></l:logfile>', file=f)
if me == "cargo":
    program = at / ("program.cmd" if os.name == "nt" else "program")
    for executable in ([at / "gone"] if case == "gone" else []) + [program]:
        print(json.dumps({"reason": "compiler-artifact", "profile": {"test": True}, "executable": str(executable), "manifest_path": str(at / "package" / "Cargo.toml")}))
    sys.exit(101 if case == "compile" else 0)
if me == "debugger":
    print("debugged", *args[-2:], "in the package" if pathlib.Path.cwd() == at / "package" else "elsewhere", "stack" if "kv 60;" in " ".join(args) else "")
    sys.exit(1)
if me == "verifier":
    if args[:2] == ["-delete", "logs"]: logs.write_text("")
    if args[:2] == ["-export", "log"]:
        given = dict(a.split("=", 1) for a in args if "=" in a)
        written = logs.read_text().splitlines()
        back = 1 - int(given.get("Log", 0))
        if case == "clamp" and back < 9: back = min(back, len(written))
        if case == "clamp" and back == 9: sys.exit("asked for the same log again and again")
        if case == "gap": back = 0 if back == 1 else back - 1
        if 0 < back <= len(written): pathlib.Path(given["To"]).write_text(written[-back])
    sys.exit(0)
own = os.getppid() if os.name == "nt" else os.getpid()
if case != "no-log": log(own, '<l:logEntry LayerName="Heaps" StopCode="0x13" Severity="Error"/>' if case == "stop" else "")
log(own + 1)
if case == "unread": logs.write_text("<cut\n\n")
if pathlib.Path.cwd() != at / "package" or os.environ.get("CARGO_MANIFEST_DIR") != str(at / "package"):
    print("not started as Cargo starts it"); sys.exit(101)
without = [args[i + 1] for i, a in enumerate(args) if a == "--skip"]
ends = {"middle": ["b"], "often": "abcdefg", "leaves": ["b"], "unread": ["b"]}.get(case, "")
for test in "abcdefgh":
    if test in without: continue
    print(f"test {test} ... ", end="", flush=True)
    if case == "hangs" and test == "b":
        while not (at / "seen").exists(): time.sleep(0.1)
    if test in ends: sys.exit(0 if case == "leaves" else 9)
    print("ok")
print("test result: ok.")
FAKE
    own="$("$python" -c 'import sys; print(getattr(sys, "_base_executable", sys.executable))')"
    for program in cargo program verifier debugger; do
        fake "$at" "$program" <<< "exec '$own' -I '$at/stand-in.py' $program \"\$@\""
        printf '@"%s" -I "%%~dp0stand-in.py" %s %%*\r\n' "$own" "$program" > "$at/$program.cmd"
    done
    case "$(uname -s)" in MINGW* | MSYS*) verifier="$(cygpath -w "$at/verifier.cmd")" ;; *) verifier="$at/verifier" ;; esac
    debugger="${verifier/verifier/debugger}"
    # verified <case>: what the script says, and whether it is green.
    verified() {
        CASE="$1" PATH="$at:$PATH" "$shell" -NoProfile -ExecutionPolicy Bypass -File tools/sanitizers/appverif.ps1 \
            -AppVerif "$verifier" -Logs "$at/xml" -Debugger "${DEBUGGER-$debugger}" 2>&1 | tee "$at/said" | tr -d '\r\n'
        return "${PIPESTATUS[0]}"
    }
    for shell in pwsh powershell; do
        command -v "$shell" > /dev/null || continue
        said="$(verified good)" || fail "appverif.ps1 is red over a good run: $said"
        # Not known of the real one: what it does where there is no such log.
        said="$(verified clamp)" && [[ "$said" != *"again and again"* ]] || fail "appverif.ps1 reads one log for ever: $said"
        # red <case> <what it has to say>...
        red() {
            local case="$1" part; shift
            said="$(verified "$case")" && fail "appverif.ps1 is green over '$case': $said"
            for part; do [[ "$said" == *"$part"* ]] || fail "appverif.ps1 does not say '$part' over '$case': $said"; done
        }
        red compile "ended with 101"
        red middle "ended with 0x00000009 in the middle of b" "test h ... ok"
        [[ "$said" == *"debugged --exact b in the package stack"* ]] || fail "appverif.ps1 does not ask the debugger: $said"
        DEBUGGER="$at/none" red middle "no debugger here" "test h ... ok"
        red leaves "ended with 0x00000000 in the middle of b"
        red often "in the middle of a" "in the middle of d"
        [[ "$said" != *"in the middle of e"* ]] || fail "appverif.ps1 begins again without end: $said"
        rm -rf "$at/xml"
        red stop "verifier: Heaps 0x13 (program"
        [ "$(ls "$at/xml" | wc -l)" -eq 2 ] || fail "appverif.ps1 does not keep the log of each process: $(ls "$at/xml")"
        red no-log "no log of the program itself"
        red gap "no log to read of 1 of the processes"
        red unread "ended with 0x00000009 in the middle of b" "; a log cannot be read" "no log of the program itself" "test h ... ok"
        red gone "gone : " "test h ... ok"
        # The name of a test that hangs is there while it hangs.
        : > "$at/said"; rm -f "$at/seen"
        verified hangs > /dev/null &
        for _ in $(seq 300); do ! grep -q 'test b \.\.\. ' "$at/said" || break; sleep 0.2; done
        said="$(cat "$at/said")"; : > "$at/seen"; wait "$!" || fail "appverif.ps1 is red over a slow test"
        [[ "$said" == *"test b ... "* ]] || fail "appverif.ps1 does not name a test that hangs: $said"
        echo "appverif.ps1 tried in $shell"
        tried=1
    done
    [ -n "$tried" ] || echo "appverif.ps1 not tried: no PowerShell here"
}

# A run that its limit stopped says how many it did not reach.
mutants() {
    local at="$folder/mutants" said
    fake "$at" timeout <<'FAKE'
while [[ "$1" == --* ]]; do shift; done
echo "limit $1"; shift
"$@"; code=$?
exit "${ENDS:-$code}"
FAKE
    fake "$at" cargo-mutants <<'FAKE'
echo "asked: $*, with ${RUSTFLAGS-no flags}, by ${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER-nothing}"
[ -n "${PLANNED:-}" ] || exit "$CODE"
mkdir -p mutants/mutants.out
echo "$PLANNED" > mutants/mutants.out/mutants.json
echo "src/lib.rs:1:1: replace a with ()" > mutants/mutants.out/caught.txt
[ "$CODE" != 2 ] || echo "src/lib.rs:2:1: replace b with ()" > mutants/mutants.out/missed.txt
exit "$CODE"
FAKE
    # part <planned> <code> [<how `timeout` ends>] [<none missed>]
    part() {
        rm -rf "$at/run"; mkdir "$at/run"
        (cd "$at/run" && PLANNED="$1" CODE="$2" ENDS="${3:-}" NONE_MISSED="${4:-}" PATH="$at:$PATH" PYTHON="$python" \
            GITHUB_STEP_SUMMARY="$at/run/summary" "$root/tools/gate/mutants.sh" a 0/2 100 --in-diff d 2>&1)
    }
    said="$(part '[{}]' 0)" || fail "mutants.sh: refuses a good run: $said"
    [[ "$said" == *"limit 100m"*"--shard 0/2 "*"--cargo-arg=--tests --in-diff d"*"1 caught | 0 missed"*"0 not reached"* ]] ||
        fail "mutants.sh: not the run it was asked for: $said"
    said="$(TESTS="--lib --test b" part '[{}]' 0)" && [[ "$said" == *"--cargo-arg=--lib --cargo-arg=--test --cargo-arg=b --in-diff d"* ]] ||
        fail "mutants.sh: not the tests it was asked for: $said"
    said="$(RUSTFLAGS="-D warnings" part '[{}]' 0)" && [[ "$said" == *"with no flags"* ]] ||
        fail "mutants.sh: a warning keeps a mutant from the tests: $said"
    if [ "$(uname -sm)" = "Linux x86_64" ]; then
        [[ "$said" == *"by prlimit --data="* ]] || fail "mutants.sh: a mutant may fill the memory: $said"
        # What it asks for is not only accepted: a program that keeps all ends.
        prlimit --data=268435456 "$python" -I -c 'bytearray(1 << 29)' 2> /dev/null && fail "prlimit limits nothing here"
    fi
    grep -q '^| a 0/2 | 1 caught' "$at/run/summary" || fail "mutants.sh: nothing in the summary"
    said="$(part '[{},{}]' 2)" && [[ "$said" == *"missed: src/lib.rs:2:1"* ]] || fail "mutants.sh: does not tell a miss: $said"
    part '[{},{}]' 2 "" 1 > /dev/null && fail "mutants.sh: is green over a miss"
    said="$(part '[{},{},{}]' 0 124)" && fail "mutants.sh: is green over half a run: $said"
    [[ "$said" == *"2 of 3 mutants were not reached"* ]] || fail "mutants.sh: does not say how many it did not reach: $said"
    said="$(part "" 0)" && [[ "$said" == *"no mutant in what changed"* ]] || fail "mutants.sh: a change without a mutant: $said"
    part "" 4 > /dev/null && fail "mutants.sh: is green where the tests fail without a mutant"
    grep -q '^| a 0/2 | NO mutant was tried: the tests are red without one |$' "$at/run/summary" ||
        fail "mutants.sh: does not say in the summary that it tried no mutant"
    part "" 70 > /dev/null && fail "mutants.sh: is green where cargo-mutants fails"
    grep -q 'NO mutant was tried: cargo-mutants ended with 70' "$at/run/summary" || fail "mutants.sh: does not say how it ended"
    part "" 0 124 > /dev/null && fail "mutants.sh: is green where the limit came before the first mutant"
    return 0
}

"$python" -I tools/gate/ran.py --self-test > /dev/null || exit 1
(changed) || exit 1
flake_runs
flake_issue
released_cli
# It is for Linux; the last line of a path there is no Windows program.
case "$(uname -s)" in MINGW* | MSYS*) echo "windows-cross-test.sh not tried: it is for Linux" ;; *) cross_test ;; esac
pre_push
mutants
appverif
echo "scripts self-test: ok"
