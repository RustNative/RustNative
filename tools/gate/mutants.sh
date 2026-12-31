#!/usr/bin/env bash
# One part of a run of cargo-mutants, and what came of it (plan tasks 1.8,
# 4.2). For CI's `mutants-diff` and the weekly `mutants-weekly`.
#
#   tools/gate/mutants.sh <name> <k/n> <minutes> [cargo-mutants options]
#
# Tests part k (from 0) of the n parts that all mutants the options choose are
# divided into, each with the tests of its own package. Ends after the minutes
# given, before the job's own limit does: `mutants.py` then says how many were
# not reached. The results are in `mutants/mutants.out`.
#
# No browser: a test that starts one takes longer than all others together. The
# job takes the browsers away, and those tests skip. A mutant that they alone
# would notice is missed here. It wants a test below the browser; where there
# can be none, `.cargo/mutants.toml` names it with its reason.
#
# NONE_MISSED=1: red where a mutant is missed. Else a miss is only told. A
# mutant that was not reached is red always.
set -euo pipefail

name="${1:?name}" part="${2:?k/n}" minutes="${3:?minutes}"
shift 3
unset RUSTNATIVE_BROWSER_REQUIRED
# Each mutant is one changed line of a package built before (rust-cache turns
# this off), and nobody debugs it.
export CARGO_INCREMENTAL=1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0

# Not through `cargo`, which would end at the signal, before its command does.
# `--tests`: the unit tests and those in `tests/`, not the documentation's.
# In turns: the parts end at about the same time.
code=0
timeout --signal=INT --kill-after=120 "${minutes}m" cargo-mutants mutants \
    --shard "$part" --sharding round-robin --no-shuffle --output mutants "$@" -- --tests || code=$?
# 2 is a mutant missed, 3 one that ran out of time, 124 and 137 the end of the
# minutes: for `mutants.py` to judge. Anything else is a run that did not work.
case $code in
0 | 2 | 3) ;;
124 | 137) echo "mutants: stopped after $minutes minutes" ;;
*) exit "$code" ;;
esac
if [ $code = 0 ] && [ ! -e mutants/mutants.out/mutants.json ]; then
    echo "| $name $part | no mutant in what changed |" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
    exit 0
fi
"${PYTHON:-python3}" -I "$(dirname "$0")/mutants.py" "$name $part" mutants/mutants.out ${NONE_MISSED:+--none-missed} |
    tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
