#!/usr/bin/env python3
"""Line and branch coverage of each crate, as a Markdown table (Task 1.8, E.3).

Usage: python3 -I tools/gate/coverage.py <summary.json> | --self-test

`summary.json` is what `cargo llvm-cov --branch --json --summary-only` writes.
A branch counts twice, taken and not taken, so a condition no test makes false
shows here and not among the lines. Reported, not gated: the bar for code that
must not break is its mutation score. Fails only when the file holds no
branches, which is a run without `--branch`.
"""
import json
import pathlib
import re
import sys

MEMBER = re.compile(r"/((?:crates|examples)/[^/]+)/")


def table(summary):
    """The table's lines, and how many branches there are."""
    crates = {}
    for file in summary["data"][0]["files"]:
        member = MEMBER.search(file["filename"].replace("\\", "/"))
        counts = crates.setdefault(member.group(1) if member else "elsewhere", [0, 0, 0, 0])
        for at, kind in ((0, "lines"), (2, "branches")):
            counts[at] += file["summary"].get(kind, {}).get("covered", 0)
            counts[at + 1] += file["summary"].get(kind, {}).get("count", 0)
    crates["**all**"] = [sum(column) for column in zip(*crates.values())] or [0, 0, 0, 0]
    share = lambda covered, count: f"{100 * covered / count:.1f} % of {count}" if count else "none"
    rows = [f"| {name} | {share(*counts[:2])} | {share(*counts[2:])} |" for name, counts in crates.items()]
    return ["| Crate | Lines | Branches |", "| --- | --- | --- |", *rows], crates["**all**"][3]


def self_test():
    file = lambda name, lines, branches: {"filename": name, "summary": {"lines": dict(zip(("covered", "count"), lines)), "branches": dict(zip(("covered", "count"), branches))}}
    files = [file("/w/crates/a/src/lib.rs", (9, 10), (1, 4)), file("/w/crates/a/src/b.rs", (1, 10), (0, 0)), file("C:\\w\\examples\\c\\src\\main.rs", (0, 0), (1, 1))]
    lines, branches = table({"data": [{"files": files}]})
    assert branches == 5 and lines[2:] == [
        "| crates/a | 50.0 % of 20 | 25.0 % of 4 |",
        "| examples/c | none | 100.0 % of 1 |",
        "| **all** | 50.0 % of 20 | 40.0 % of 5 |",
    ], lines
    # Planted: a run without `--branch`, and an empty one.
    assert table({"data": [{"files": [file("/w/crates/a/src/lib.rs", (1, 2), (0, 0))]}]})[1] == 0
    assert table({"data": [{"files": []}]})[1] == 0
    print("coverage self-test: ok")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    if len(argv) != 1:
        sys.exit(__doc__)
    lines, branches = table(json.loads(pathlib.Path(argv[0]).read_text(encoding="utf-8")))
    print("\n".join(lines))
    if not branches:
        print("coverage: no branch was counted: was `--branch` given?", file=sys.stderr)
    return 0 if branches else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
