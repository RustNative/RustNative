#!/usr/bin/env python3
"""Line and branch coverage of each crate, as a Markdown table (Task 1.8, E.3).

Usage: python3 -I tools/gate/coverage.py <summary.json> | --red <log> | --self-test

`summary.json` is what `cargo llvm-cov --branch --json --summary-only` writes.
A branch counts twice, taken and not taken, so a condition no test makes false
shows here and not among the lines. Reported, not gated: the bar for code that
must not break is its mutation score. Fails only when the file holds no
branches, which is a run without `--branch`.

`--red <log>` names the tests that were red in what `cargo llvm-cov` said, for
the job's summary, and fails if there was one: `--ignore-run-fail` counts over
them, and ends well.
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


def red(log):
    """What to say of a log's red tests: nothing where all were green."""
    # A name stands again in the list after its program's failures: another
    # output can have split the line that said it first.
    lists = re.findall(r"^failures:\n((?:    \S.*\n)+)", log, re.M)
    names = {name.strip() for names in lists for name in names.splitlines()}
    names |= set(re.findall(r"^test (\S+)(?: - should panic)? \.\.\. FAILED", log, re.M))
    programs = sorted(set(re.findall(r"test failed, to rerun pass `([^`]+)`", log)))
    if not names and not programs:
        return []
    return [
        f"**Red tests in this run: {len(names)}, test programs: {len(programs)}. The figure may be too low.**",
        "",
        *(f"- `{name}`" for name in sorted(names)),
        *(f"- in `{program}`" for program in programs),
    ]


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
    # A red test, one whose line was split, and a program that ended without one.
    log = (
        "test a::b ... ok\ntest c ... FAILED\n\nfailures:\n\n---- c stdout ----\n\nfailures:\n    c\n    d::e\n\n"
        "error: test failed, to rerun pass `-p x --lib`\nerror: test failed, to rerun pass `-p y --test z`\n"
    )
    said = red(log)
    assert said[0].startswith("**Red tests in this run: 2, test programs: 2.") and said[2:] == [
        "- `c`",
        "- `d::e`",
        "- in `-p x --lib`",
        "- in `-p y --test z`",
    ], said
    assert red("test a::b ... ok\ntest result: ok. 1 passed; 0 failed;\n") == []
    print("coverage self-test: ok")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    if len(argv) == 2 and argv[0] == "--red":
        said = red(pathlib.Path(argv[1]).read_text(encoding="utf-8", errors="replace"))
        print("\n".join(said))
        if said:
            print("::error title=red tests::" + said[0].strip("*"), file=sys.stderr)
        return 1 if said else 0
    if len(argv) != 1:
        sys.exit(__doc__)
    lines, branches = table(json.loads(pathlib.Path(argv[0]).read_text(encoding="utf-8")))
    print("\n".join(lines))
    if not branches:
        print("coverage: no branch was counted: was `--branch` given?", file=sys.stderr)
    return 0 if branches else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
