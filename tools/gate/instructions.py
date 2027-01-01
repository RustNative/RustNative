#!/usr/bin/env python3
"""The core's instruction counts, held to `budgets/core.toml` (Linux).

    python3 -I tools/gate/instructions.py

Runs each case of `crates/rustnative-observe/benches/instructions.rs` under
`valgrind --tool=callgrind`, which counts what the case's `counted_by_callgrind` executes:
the same on a busy machine as on an idle one, where a time is not. Fails when
a count, a ratio or a difference is over its budget.

`VALGRIND` names the program, if it is not on the path.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from concurrent.futures import ThreadPoolExecutor

# Rust's maps hash with random numbers, so that two runs of one case differ (a
# request's by 0.3 %): each count is the mean of this many.
RUNS = 4
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BENCH = os.path.join(ROOT, "crates", "rustnative-observe", "benches", "instructions.rs")
with open(BENCH, encoding="utf-8") as file:
    # How many requests one count of a request case holds.
    REQUESTS = int(re.search(r"^const REQUESTS: usize = (\d+);$", file.read(), re.M)[1])
# The budget's key, the cases counted, and what is held of their counts.
KEYS = [
    ("diff_1e4_instructions", ["diff-1e4"], lambda count: count),
    ("diff_ratio_1e5_1e4", ["diff-1e5", "diff-1e4"], lambda large, small: large / small),
    ("layout_ratio_1e4_1e3", ["layout-1e4", "layout-1e3"], lambda large, small: large / small),
    ("render_1e4_instructions", ["render-1e4"], lambda count: count),
    # Not over the plain request: that share grows as the server gets faster.
    ("tracing_off_request_instructions", ["request-traced", "request-plain"],
     lambda traced, plain: (traced - plain) / REQUESTS),
]


def program():
    build = ["cargo", "bench", "--locked", "-p", "rustnative-observe", "--bench", "instructions",
             "--no-run", "--message-format=json-render-diagnostics"]
    out = subprocess.run(build, cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True).stdout
    made = [json.loads(line).get("executable") for line in out.splitlines()]
    return [path for path in made if path][-1]


def count(executable, case):
    with tempfile.TemporaryDirectory() as folder:
        out = os.path.join(folder, "out")
        run = subprocess.run(
            [os.environ.get("VALGRIND", "valgrind"), "--tool=callgrind",
             "--toggle-collect=*counted_by_callgrind*", f"--callgrind-out-file={out}", executable, case],
            capture_output=True, text=True)
        if run.returncode:
            sys.exit(f"{case}: exit {run.returncode}\n{run.stdout}{run.stderr}")
        with open(out, encoding="utf-8") as file:
            counted = int(re.search(r"^(?:summary|totals): (\d+)", file.read(), re.M)[1])
    if not counted:
        sys.exit(f"{case}: nothing was counted: is `counted_by_callgrind` still a function of its own?")
    return counted


def main():
    with open(os.path.join(ROOT, "budgets", "core.toml"), "rb") as file:
        budget = tomllib.load(file)["budget"]
    executable = program()
    cases = sorted({case for _, counted, _ in KEYS for case in counted})
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        runs = list(pool.map(lambda case: count(executable, case), cases * RUNS))
    counts = {case: sum(runs[at::len(cases)]) // RUNS for at, case in enumerate(cases)}
    for case in cases:
        print(f"{case:16} {counts[case]:>14,} instructions")
    over = 0
    for key, counted, held in KEYS:
        value = held(*(counts[case] for case in counted))
        limit = budget[key]["max"] * (1 + budget[key]["tolerance"])
        over += value > limit
        print(f"{'OVER' if value > limit else 'ok':4} {key} = {value:,.4g} (at most {limit:,.4g})")
    return 1 if over else 0


if __name__ == "__main__":
    sys.exit(main())
