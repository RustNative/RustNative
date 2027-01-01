# What `gate.sh` and `gate-android.sh` share: running their named steps, all
# of them or only those asked for. Sourced with OUT set, the folder of the
# steps' logs.
# Warnings are errors in every step that compiles, as in every job of `ci.yml`:
# clippy alone does not build all that CI does.
export RUSTFLAGS="${RUSTFLAGS--D warnings}" RUSTDOCFLAGS="${RUSTDOCFLAGS--D warnings}"
failed=()
only=""
ran=" "

# alone <arguments...>: a mode has nothing behind it.
alone() {
    [ $# -le 1 ] || { echo "$0: $1 is a mode and stands alone, not with: ${*:2}" >&2; exit 2; }
}

# run_only <step...>: from here on `step` runs these and passes over the
# others. A name the script has no step for is refused.
run_only() {
    local name script="tools/gate/${0##*/}"
    for name in "$@"; do
        if ! grep -qE "(^|\|\|) *step $name( |\$)" "$script"; then
            echo "$0: no step $name; its steps are: $(sed -nE 's/^(.*\|\|)? *step ([a-z][a-z-]*) .*/\2/p' "$script" | sort -u | tr '\n' ' ')" >&2
            exit 2
        fi
    done
    only=" $* "
}

# step <name> <command...>: runs the command with its output in $OUT/<name>.log.
step() {
    local name="$1"
    shift
    if [ -n "$only" ] && [[ "$only" != *" $name "* ]]; then return; fi
    ran+="$name "
    printf '== %s ... ' "$name"
    if "$@" > "$OUT/$name.log" 2>&1; then
        echo ok
        # What a green step tried, or could not try here.
        grep -E '^[^ ]+ (not )?tried' "$OUT/$name.log"
    else
        echo FAIL
        failed+=("$name")
        if [ -n "${CI:-}" ]; then
            cat "$OUT/$name.log"
        else
            grep -E '^(error|warning)|FAILED|panicked at|crashed|did not run|^[^ ].*: ' "$OUT/$name.log" | head -40
        fi
    fi
}

# finish [<what to add to "done">]: ends the script, saying which steps
# failed. One that was asked for and did not run (another system's) has failed.
finish() {
    local name
    for name in $only; do
        [[ "$ran" == *" $name "* ]] || { echo "== $name does not run on this system"; failed+=("$name"); }
    done
    if [ ${#failed[@]} -gt 0 ]; then
        echo "== failed: ${failed[*]} (logs in $OUT)"
        exit 1
    fi
    echo "== done${1:-}"
}
