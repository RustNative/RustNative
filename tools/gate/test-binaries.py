"""Print the test programs a build made, from what Cargo says of it.

    cargo test --no-run --message-format=json-render-diagnostics ... |
        python3 -I tools/gate/test-binaries.py <library>...

One path a line, of each library's own tests (`rustnative_core`). Fails when
one of them has none: the newest file of that name in `target/` can be an
earlier build's, and a loop over no file is green.
"""

import json
import sys


def programs(lines, libraries):
    found = {}
    for line in lines:
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact" or not message.get("executable"):
            continue
        target = message["target"]
        if message["profile"]["test"] and "lib" in target["kind"]:
            found[target["name"]] = message["executable"]
    lost = [library for library in libraries if library not in found]
    if lost:
        sys.exit(f"test-binaries: cargo built no tests of {', '.join(lost)}")
    return [found[library] for library in libraries]


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    print("\n".join(programs(sys.stdin, sys.argv[1:])))
