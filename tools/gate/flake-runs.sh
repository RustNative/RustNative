#!/usr/bin/env bash
# The whole suite several times over, for `flakes.py` to count what passed.
#
#   tools/gate/flake-runs.sh <passes> <minutes> <folder> <cargo nextest arguments>...
#
# By turns with sixty-four tests at once and with one at a time. The JUnit
# file of a pass goes to <folder>/<pass>-<tests at once>.xml when the pass has
# ended, so whatever stops this takes nothing from the passes before it. A
# pass is taken to need as long as the longest so far with as many tests at
# once or more, and is not begun when that would not end within the minutes,
# which count from the start of this. What a pass left running is waited for
# before the next (`left.py`): on Windows it would stop that one's build. Why a
# pass did not run goes to <folder>/<pass>-<tests at once>.txt. How many passes
# there were, and what they said, `flakes.py` judges; an error here is only
# tests that do not build, or a program that is left and may not be ended.
set -euo pipefail
# Interrupted, nextest writes its file with the tests that had ended: no whole pass.
trap 'exit 130' INT TERM
passes="$1" minutes="$2" folder="$3"
shift 3
target="${CARGO_TARGET_DIR:-target}"
end=$(($(date +%s) + minutes * 60))
# not_run <why>
not_run() {
    echo "pass $pass of $passes ($at_once at once) $1"
    echo "$1" > "$folder/$pass-$at_once.txt"
}
junit="$target/nextest/ci/junit.xml"
mkdir -p "$folder"
cargo nextest run "$@" --profile ci --no-run
longest_many=0 longest_one=0
for pass in $(seq 1 "$passes"); do
    if [ $((pass % 2)) -eq 1 ]; then at_once=64; else at_once=1; fi
    needs="$longest_many"
    if [ "$at_once" -eq 1 ] && [ "$longest_one" -gt "$needs" ]; then needs="$longest_one"; fi
    if [ "$pass" -gt 1 ] && ! "${PYTHON:-python3}" -I tools/gate/left.py "$target" 300; then
        not_run "did not run: what an earlier pass started still runs, or cannot be seen"
        exit 1
    fi
    begun="$(date +%s)"
    if [ $((begun + needs)) -gt "$end" ]; then
        not_run "not begun: it needs $((needs / 60)) minutes, $(((end - begun) / 60)) are left"
        continue
    fi
    rm -f "$junit"
    cargo nextest run "$@" --profile ci --test-threads "$at_once" || true
    [ -s "$junit" ] || { not_run "did not run the tests: the log says why, its build first"; continue; }
    mv "$junit" "$folder/$pass-$at_once.xml"
    took=$(($(date +%s) - begun))
    echo "pass $pass of $passes ($at_once at once) took $((took / 60)) minutes"
    if [ "$at_once" -eq 1 ]; then
        if [ "$took" -gt "$longest_one" ]; then longest_one="$took"; fi
    elif [ "$took" -gt "$longest_many" ]; then longest_many="$took"; fi
done
