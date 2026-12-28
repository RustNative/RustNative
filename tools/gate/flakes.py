#!/usr/bin/env python3
"""Counts each test's passes over repeated nextest runs (plan Task 1.6).

Usage: python3 -I tools/gate/flakes.py <runs> <junit.xml>... | --self-test

Reads one JUnit file per run (`cargo nextest run --profile ci`), and prints
a Markdown list of every test that passed fewer than <runs> times, with
its count; prints nothing when every test passed every run. A test missing
from a run counts as not passing it. Exit 0 either way: the caller decides
what a flake list does (CI files it as an issue). Another number of files
than <runs>, or one without a test, is an error: no flake was looked for.
"""
import sys
import xml.etree.ElementTree as ElementTree
from collections import Counter


def passes(junit_texts):
    seen, passed = set(), Counter()
    for text in junit_texts:
        for case in ElementTree.fromstring(text).iter("testcase"):
            name = f"{case.get('classname')}::{case.get('name')}"
            seen.add(name)
            if case.find("failure") is None and case.find("error") is None and case.find("skipped") is None:
                passed[name] += 1
    return {name: passed[name] for name in seen}


def not_run(junit_texts, runs):
    empty = sum(next(ElementTree.fromstring(text).iter("testcase"), None) is None for text in junit_texts)
    if len(junit_texts) != runs or empty:
        return f"flakes: {len(junit_texts)} runs of {runs}, {empty} of them without a test"
    return None


def report(counts, runs):
    flaky = sorted((count, name) for name, count in counts.items() if count < runs)
    return "".join(f"- `{name}`: {count}/{runs}\n" for count, name in flaky)


def self_test():
    run = '<testsuites><testsuite><testcase classname="core" name="a"/><testcase classname="core" name="b">{}</testcase></testsuite></testsuites>'
    counts = passes([run.format(""), run.format("<failure/>"), run.format("")])
    assert counts == {"core::a": 3, "core::b": 2}, counts
    assert report(counts, 3) == "- `core::b`: 2/3\n"
    assert report({"core::a": 3}, 3) == ""
    assert not_run([run.format("")] * 3, 3) is None
    assert not_run([run.format("")] * 2, 3) == "flakes: 2 runs of 3, 0 of them without a test"
    assert not_run([run.format(""), "<testsuites/>"], 2) == "flakes: 2 runs of 2, 1 of them without a test"
    print("flakes self-test: ok")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--self-test"]:
        self_test()
    elif len(sys.argv) > 2:
        texts = [open(path, encoding="utf-8").read() for path in sys.argv[2:]]
        runs = int(sys.argv[1])
        if wrong := not_run(texts, runs):
            sys.exit(wrong)
        sys.stdout.write(report(passes(texts), runs))
    else:
        sys.exit(__doc__)
