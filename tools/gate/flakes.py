#!/usr/bin/env python3
"""Counts each test's passes over repeated nextest runs (plan Task 1.6).

Usage: python3 -I tools/gate/flakes.py <runs> <junit.xml>... | --self-test

Reads one JUnit file per run (`cargo nextest run --profile ci`), and prints
a Markdown list of every test that passed fewer than <runs> times, with
its count; prints nothing when every test passed every run. A test missing
from a run counts as not passing it. Exit 0 either way: the caller decides
what a flake list does (CI files it as an issue).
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


def report(counts, runs):
    flaky = sorted((count, name) for name, count in counts.items() if count < runs)
    return "".join(f"- `{name}`: {count}/{runs}\n" for count, name in flaky)


def self_test():
    run = '<testsuites><testsuite><testcase classname="core" name="a"/><testcase classname="core" name="b">{}</testcase></testsuite></testsuites>'
    counts = passes([run.format(""), run.format("<failure/>"), run.format("")])
    assert counts == {"core::a": 3, "core::b": 2}, counts
    assert report(counts, 3) == "- `core::b`: 2/3\n"
    assert report({"core::a": 3}, 3) == ""
    print("flakes self-test: ok")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--self-test"]:
        self_test()
    elif len(sys.argv) > 2:
        texts = [open(path, encoding="utf-8").read() for path in sys.argv[2:]]
        sys.stdout.write(report(passes(texts), int(sys.argv[1])))
    else:
        sys.exit(__doc__)
