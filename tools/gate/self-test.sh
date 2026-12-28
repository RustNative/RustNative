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

(changed) || exit 1
released_cli
echo "scripts self-test: ok"
