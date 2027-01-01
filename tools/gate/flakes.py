#!/usr/bin/env python3
"""Tells flakes from failures over repeated nextest runs (plan Task 1.6).

Usage: python3 -I tools/gate/flakes.py <passes> <folder> | --self-test

Reads the JUnit files `flake-runs.sh` kept, one for each whole pass of the
suite. Prints as Markdown how many passes there were of the <passes> wanted,
how many tests each had, and each test that was red: in all of them, which is
a failure, or in some, which is a flake; and with how many tests at once.
Of one pass alone it says that its red tests are neither yet.
A test that a pass does not have was red in it. A file that cannot be read or
has no test is no pass. Each pass that is missing comes first, with the reason
`flake-runs.sh` wrote.
Exit 1 when a test was red, when passes are missing, or when there was none
with one test at a time or none with sixty-four at once.
"""
import pathlib
import sys
import tempfile
import xml.etree.ElementTree as ElementTree
from collections import Counter

RED = ("failure", "error", "skipped")
KINDS = {"64": "sixty-four tests at once", "1": "one at a time"}


def outcomes(path):
    """Whether each test passed; empty when this is no whole pass."""
    try:
        cases = ElementTree.parse(path).iter("testcase")
        return {f"{case.get('classname')}::{case.get('name')}": all(case.find(tag) is None for tag in RED) for case in cases}
    except ElementTree.ParseError:
        return {}


def judge(wanted, folder):
    """The report, and whether everything was green."""
    passes, ran = [], set()
    for path in sorted(pathlib.Path(folder).glob("*-*.xml")):
        if tests := outcomes(path):
            number, kind = path.stem.split("-")
            passes.append((kind, tests))
            ran.add(int(number))
    made, kinds = len(passes), Counter(kind for kind, _ in passes)
    text = f"{made} of {wanted} passes made: " + ", ".join(f"{kinds[kind]} with {name}" for kind, name in KINDS.items()) + "\n"
    for number in sorted({*range(1, wanted + 1)} - ran):
        why = [path.read_text(encoding="utf-8").strip() for path in pathlib.Path(folder).glob(f"{number}-*.txt")]
        text += f"Pass {number} {why[0] if why else 'did not come to its end'}\n"
    if passes:
        text += "Tests in each: " + ", ".join(str(len(tests)) for _, tests in passes) + "\n"
    red = []
    for name in sorted(set().union(*(tests for _, tests in passes))):
        in_kinds = [kind for kind, tests in passes if not tests.get(name)]
        if in_kinds:
            red.append((made - len(in_kinds), name, " and with ".join(KINDS[kind] for kind in KINDS if kind in in_kinds)))
    every = "Red in every pass, so a failure" if made > 1 else "Red in the only pass, which cannot tell a flake from a failure"
    for title, tests in (
        # First, for an issue may have no room for the last.
        (every, [one for one in red if not one[0]]),
        ("Red in some passes, so a flake", [one for one in red if one[0]]),
    ):
        if tests:
            text += f"\n{title}:\n\n" + "".join(f"- `{name}`: passed {count} of {made}, red with {kind}\n" for count, name, kind in tests)
    return text, not red and made >= wanted and all(kinds[kind] for kind in KINDS)


def self_test():
    def said(wanted, **files):
        with tempfile.TemporaryDirectory() as folder:
            for name, cases in files.items():
                if isinstance(cases, dict):
                    cases = "".join(f'<testcase classname="core" name="{test}">{inside}</testcase>' for test, inside in cases.items())
                    cases = f"<testsuites><testsuite>{cases}</testsuite></testsuites>"
                suffix = ".xml" if cases.startswith("<") else ".txt"
                pathlib.Path(folder, name.replace("_", "-").strip("-") + suffix).write_text(cases, encoding="utf-8")
            return judge(wanted, folder)

    green, red = {"a": "", "b": ""}, {"a": "", "b": "<failure/>"}
    none = "{} of 2 passes made: {} with sixty-four tests at once, {} with one at a time\n"
    head = none + "Tests in each: 2, 2\n"
    ended = "Pass {} did not come to its end\n"
    one = none + ended.format(2) + "Tests in each: 2\n"
    assert said(2, _1_64=green, _2_1=green) == (head.format(2, 1, 1), True)
    flake = "\nRed in some passes, so a flake:\n\n- `core::b`: passed 1 of 2, red with {}\n"
    assert said(2, _1_64=red, _2_1=green) == (head.format(2, 1, 1) + flake.format("sixty-four tests at once"), False)
    assert said(2, _1_64=green, _2_1={"a": ""}) == (none.format(2, 1, 1) + "Tests in each: 2, 1\n" + flake.format("one at a time"), False), "a pass without the test"
    failure = "\nRed in every pass, so a failure:\n\n- `core::b`: passed 0 of 2, red with sixty-four tests at once and with one at a time\n"
    assert said(2, _1_64=red, _2_1=red) == (head.format(2, 1, 1) + failure, False)
    both = said(2, _1_64={"a": "<error/>", "b": "<failure/>"}, _2_1=red)[0]
    at = both.find("a failure:\n\n- `core::b`")
    assert 0 < at < both.find("a flake:\n\n- `core::a`"), both
    # What was cut off tells what there is, and is not green.
    assert said(2, _1_64=green) == (one.format(1, 1, 0), False)
    only = "\nRed in the only pass, which cannot tell a flake from a failure:\n\n- `core::b`: passed 0 of 1, red with sixty-four tests at once\n"
    assert said(2, _1_64=red) == (one.format(1, 1, 0) + only, False)
    why = one.replace("did not come to its end", "did not run the tests")
    assert said(2, _1_64=red, _2_1="did not run the tests\n") == (why.format(1, 1, 0) + only, False), "why there is no second pass"
    assert said(4, _1_64=green, _2_1=green) == (head.replace("Tests", ended.format(3) + ended.format(4) + "Tests").format(2, 1, 1).replace("of 2", "of 4"), False)
    nothing = none.format(0, 0, 0) + ended.format(1) + ended.format(2)
    assert said(2) == (nothing, False)
    assert said(2, _1_64=green, _2_1="<testsuites/>") == (one.format(1, 1, 0), False), "a pass without a test"
    assert said(2, _1_64=green, _2_1="<testsuites><testca") == (one.format(1, 1, 0), False), "half a file"
    assert said(2, _1_64=green, _3_64=green) == (head.replace("Tests", ended.format(2) + "Tests").format(2, 2, 0), False), "no pass of the other kind"
    assert judge(2, "no such folder") == (nothing, False)
    print("flakes self-test: ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    elif len(sys.argv) == 3:
        report, green = judge(int(sys.argv[1]), sys.argv[2])
        sys.stdout.write(report)
        sys.exit(not green)
    else:
        sys.exit(__doc__)
