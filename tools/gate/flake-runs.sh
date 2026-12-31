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
# which count from the start of this. How many passes there were, and what
# they said, `flakes.py` judges; only tests that do not build are an error here.
set -euo pipefail
# Interrupted, nextest writes its file with the tests that had ended: no whole pass.
trap 'exit 130' INT TERM
passes="$1" minutes="$2" folder="$3"
shift 3
junit="${CARGO_TARGET_DIR:-target}/nextest/ci/junit.xml"
end=$(($(date +%s) + minutes * 60))
mkdir -p "$folder"
cargo nextest run "$@" --profile ci --no-run
longest_many=0 longest_one=0
for pass in $(seq 1 "$passes"); do
    if [ $((pass % 2)) -eq 1 ]; then at_once=64; else at_once=1; fi
    needs="$longest_many"
    if [ "$at_once" -eq 1 ] && [ "$longest_one" -gt "$needs" ]; then needs="$longest_one"; fi
    begun="$(date +%s)"
    if [ $((begun + needs)) -gt "$end" ]; then
        echo "pass $pass of $passes ($at_once at once) not begun: it needs $((needs / 60)) minutes, $(((end - begun) / 60)) are left"
        continue
    fi
    rm -f "$junit"
    cargo nextest run "$@" --profile ci --test-threads "$at_once" || true
    [ -s "$junit" ] || { echo "pass $pass of $passes ($at_once at once) did not run the tests"; continue; }
    mv "$junit" "$folder/$pass-$at_once.xml"
    took=$(($(date +%s) - begun))
    echo "pass $pass of $passes ($at_once at once) took $((took / 60)) minutes"
    if [ "$at_once" -eq 1 ]; then
        if [ "$took" -gt "$longest_one" ]; then longest_one="$took"; fi
    elif [ "$took" -gt "$longest_many" ]; then longest_many="$took"; fi
done
