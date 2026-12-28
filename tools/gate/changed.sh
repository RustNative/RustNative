#!/usr/bin/env bash
# What a push or a pull request changed, for the CI jobs that judge only
# that. `HEAD~1` is the last commit of a push, which can bring thirty.
#
#   tools/gate/changed.sh base
#       prints the commit it starts from. BASE_SHA is the one GitHub names:
#       a pull request's base, or what the branch was before the push. A
#       branch's first push, a forced one and a run by hand have none that
#       leads to HEAD: then the commit where the branch left master, and on
#       master itself, or without such a commit, the empty tree: everything
#       changed.
#   tools/gate/changed.sh diff <base> <file> <path>...
#       writes to <file> what changed at the paths (`:!path` leaves one
#       out), and says so where that is nothing.
set -euo pipefail

base() {
    local fork
    [ "$(git rev-parse --is-shallow-repository)" = false ] ||
        { echo "changed.sh: needs the whole history (fetch-depth: 0)" >&2; return 1; }
    if [ -n "${BASE_SHA:-}" ] && git merge-base --is-ancestor "$BASE_SHA" HEAD 2> /dev/null; then
        echo "changed: since $BASE_SHA" >&2
        git rev-parse "$BASE_SHA^{commit}"
        return
    fi
    fork="$(git merge-base refs/remotes/origin/master HEAD || true)"
    if [ -z "$fork" ] || { [ "${GITHUB_REF:-}" = refs/heads/master ] && [ "$fork" = "$(git rev-parse HEAD)" ]; }; then
        echo "changed: everything, as nothing says since when" >&2
        git hash-object -t tree /dev/null
        return
    fi
    echo "changed: since the branch left master at $fork" >&2
    echo "$fork"
}

write_diff() {
    local base="$1" file="$2" path
    shift 2
    # git finds no change at a path that is not there, a renamed one too.
    for path in "$@"; do
        [ -n "$(git ls-tree --name-only HEAD -- "${path#:!}")" ] ||
            { echo "changed.sh: there is no ${path#:!}" >&2; return 1; }
    done
    git diff "$base" HEAD -- "$@" > "$file"
    [ -s "$file" ] || echo "nothing changed since $base at: $*"
}

case "${1:-}" in
base) base ;;
diff) shift; write_diff "$@" ;;
*) echo "usage: $0 base | diff <base> <file> <path>..." >&2; exit 2 ;;
esac
