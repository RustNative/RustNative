#!/usr/bin/env bash
# The scheduler's models (`rustnative-core/src/scheduler/models.rs`) in every
# order of their threads, with loom's locks and atomics in the scheduler's own
# code. `--cfg loom` goes to that one crate, not into RUSTFLAGS: Tokio and
# others have code of their own under it. Linux only, as the dependency is.
set -euo pipefail
cd "$(dirname "$0")/../.."
program="$(cargo rustc -p rustnative-core --lib --profile test --message-format=json-render-diagnostics -- --cfg loom |
    python3 -Ic 'import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("executable") and message["target"]["name"] == "rustnative_core":
        print(message["executable"])' | tail -1)"
status=0
said="$("$program" scheduler::models "$@")" || status=$?
echo "$said"
# A test program whose filter finds nothing is content too.
if [ $status = 0 ] && ! grep -q '^test result: ok\. [1-9]' <<< "$said"; then
    echo "loom.sh: no model ran" >&2
    exit 1
fi
exit $status
