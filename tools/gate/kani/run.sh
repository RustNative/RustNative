#!/usr/bin/env bash
# Runs a crate's proofs with Kani, and holds the run to all of them: with no
# proof found, Kani ends well too.
#
#   tools/gate/kani/run.sh <crate>
set -euo pipefail
cd "$(dirname "$0")/../../.."
planned="$(grep -rhF '#[kani::proof]' "crates/$1/src" | wc -l | tr -d ' ' || true)"
log="$(mktemp)"
cargo kani -p "$1" 2>&1 | tee "$log"
if [ "$planned" = 0 ] || ! grep -qE "\b$planned successfully verified harnesses, 0 failures" "$log"; then
    echo "$1: not each of its $planned proofs was verified"
    exit 1
fi
