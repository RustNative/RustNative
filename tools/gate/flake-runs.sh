#!/usr/bin/env bash
# The whole suite many times over, for `flakes.py` to count what passed.
#
#   tools/gate/flake-runs.sh <runs> <folder> <cargo nextest arguments>...
#
# Alternates one test at a time and sixty-four, and keeps each run's JUnit
# file as <folder>/run-<n>.xml. A test that fails is what this looks for; a
# run that does not start ends it, and did count the run before it again.
set -euo pipefail
runs="$1" folder="$2"
shift 2
junit="${CARGO_TARGET_DIR:-target}/nextest/ci/junit.xml"
mkdir -p "$folder"
for run in $(seq 1 "$runs"); do
    if [ $((run % 2)) -eq 1 ]; then threads=1; else threads=64; fi
    rm -f "$junit"
    cargo nextest run "$@" --profile ci --test-threads "$threads" || true
    [ -s "$junit" ] || { echo "run $run of $runs did not run the tests" >&2; exit 1; }
    cp "$junit" "$folder/run-$run.xml"
done
