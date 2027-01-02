#!/usr/bin/env python3
"""The mutation score of a cargo-mutants run, held to a bar (Tasks 1.8, 4.2).

Usage: python3 -I tools/gate/mutants.py <name> <mutants.out>...
           [--least <percent>] [--none-missed] [--parts <n>]
       python3 -I tools/gate/mutants.py --self-test

Reads what cargo-mutants wrote: `mutants.json`, every mutant it was to test,
and `caught.txt`, `missed.txt`, `timeout.txt` and `unviable.txt`, a line for
each by how it ended. Several directories are the parts of one run, and
`--parts` says how many there have to be. The score is the share that the tests
noticed, of those that built: a mutant whose tests hang was noticed. So was one
that ran out of the memory `mutants.sh` gives a test program; how many did is
told beside it. Prints a Markdown table row, how many of how many mutants were
reached and of which part, and the missed ones.
Fails when one was not reached: half a run has no score. Fails too where the
machine broke, for a full disk ends a build or a test like a mutant does: when
a log in `log/` says so, and when most of ten or more did not build. With
`--least` it also fails under that score and when no mutant was tested, with
`--none-missed` when one was missed. Else a miss is only told.
"""
import argparse
import json
import pathlib
import re
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
ENDS = ("caught", "missed", "timeout", "unviable")
# What a build says that ended for want of room on the disk or in memory. The
# disk itself tells nothing afterwards: cargo-mutants has removed its copy.
BROKE = re.compile(r"No space left on device|ld terminated with signal|[/`]rustc[ `].*\(signal: 9\b")

# What a test program says that asked for more memory than it gets. Not the end of
# the first: threads that run out at once write into each other's lines.
FULL = re.compile(r"memory allocation of \d|Cannot allocate memory")


def judge(name, directories, least=None, none_missed=False, parts=None):
    """(the lines to print, whether the run passes)"""
    found = {end: [] for end in ENDS}
    planned, silent, full, broke = 0, 0, 0, []
    for directory in directories:
        for end in ENDS:
            path = directory / f"{end}.txt"
            if path.is_file():
                found[end] += path.read_text(encoding="utf-8").splitlines()
        made = directory / "mutants.json"
        if made.is_file():
            planned += len(json.loads(made.read_text(encoding="utf-8")))
        else:
            silent += 1
        for log in sorted(directory.glob("log/*.log")):
            said = log.read_text(encoding="utf-8", errors="replace")
            full += bool(FULL.search(said))
            if BROKE.search(said):
                broke.append(log.name)
    silent += max(0, (parts or 0) - len(directories))
    unreached = planned - sum(len(lines) for lines in found.values())
    noticed = len(found["caught"]) + len(found["timeout"])
    tested = noticed + len(found["missed"])
    counts = " | ".join(f"{len(found[end])} {end}" for end in ENDS)
    score = f"{100 * noticed / tested:.1f} %" if tested else "no score"
    bar = f", at least {least} %" if least else ""
    lines = [f"| {name} | {counts} | {full} out of memory | {unreached} not reached | {score}{bar} |"]
    wrong = []
    if silent:
        wrong.append(f"{silent} of its parts left no result")
    if parts and len(directories) > parts:
        wrong.append(f"{len(directories)} parts, not {parts}")
    if unreached:
        wrong.append(f"{unreached} of {planned} mutants were not reached: this run has no score")
    if broke:
        wrong.append(f"the machine had no room, says {broke[0]} (of {len(broke)}): no result here counts")
    if planned >= 10 and 2 * len(found["unviable"]) > planned:
        wrong.append(f"{len(found['unviable'])} of {planned} did not build: was it the mutants?")
    if least and not tested:
        wrong.append("no mutant was tested")
    elif least and 100 * noticed < least * tested:
        wrong.append(f"{score} is under {least} %")
    if none_missed and found["missed"]:
        wrong.append(f"the tests do not notice {len(found['missed'])} of them")
    # So that nobody reads a part as the whole.
    of = re.search(r" \d+/(\d+)$", name)
    share = f", one of {of[1]} parts that are counted apart" if of and int(of[1]) > 1 else ""
    lines += [f"{name}: {what}" for what in wrong]
    lines.append(f"{name}: {planned - unreached} of {planned} mutants reached{share}")
    return lines + [f"missed: {mutant}" for mutant in found["missed"]], not wrong


def self_test():
    def part(folder, planned, **ends):
        folder.mkdir()
        if planned is not None:
            (folder / "mutants.json").write_text(json.dumps([{}] * planned), encoding="utf-8")
        for end, count in ends.items():
            (folder / f"{end}.txt").write_text(f"src/{end}.rs:1:1: replace f with ()\n" * count, encoding="utf-8")
        return folder

    def run(planned, least=None, none_missed=False, **ends):
        with tempfile.TemporaryDirectory() as folder:
            return judge("canary", [part(pathlib.Path(folder) / "a", planned, **ends)], least, none_missed)

    lines, passed = run(12, 90, caught=8, timeout=1, missed=1, unviable=2)
    row = "| canary | 8 caught | 1 missed | 1 timeout | 2 unviable | 0 out of memory | 0 not reached | 90.0 %, at least 90 % |"
    assert passed and lines[0] == row, lines
    # Planted: each must fail.
    lines, passed = run(10, 90, caught=8, missed=2)
    assert not passed and lines[-1].startswith("missed: src/missed.rs"), lines
    with tempfile.TemporaryDirectory() as folder:
        directory = part(pathlib.Path(folder) / "a", 20, caught=11)
        for name, said in (("a 0/1", ""), ("a 2/3", ", one of 3 parts that are counted apart")):
            assert f"{name}: 11 of 20 mutants reached{said}" in judge(name, [directory])[0], name
    assert not run(1000, 90, caught=899, missed=101)[1], "89.9 % is not 90 %"
    lines, passed = run(20, 90, caught=10, missed=1)
    assert not passed and "9 not reached" in lines[0] and "9 of 20 mutants were not reached" in lines[1], lines
    assert lines[-1].startswith("missed: "), "half a run does not say what it missed"
    assert not run(5, 90, unviable=5)[1], "no mutant was tested"
    assert not run(None, 90, caught=5)[1] and not run(None)[1], "no output"
    assert not run(0, 90)[1], "a bar over no mutant at all"
    assert not run(10, none_missed=True, caught=9, missed=1)[1], "a miss passed"
    assert not run(10, none_missed=True, caught=4, unviable=6)[1], "most did not build"
    assert run(10, none_missed=True, caught=5, unviable=5)[1] and run(3, unviable=3)[1]
    for said, broken in (
        ("error: failed to write a.rmeta: No space left on device (os error 28)", True),
        ("collect2: fatal error: ld terminated with signal 7 [Bus error], core dumped", True),
        ("  process didn't exit successfully: `/t/bin/rustc --crate-name a` (signal: 9, SIGKILL: kill)", True),
        ("  process didn't exit successfully: `rustc --crate-name a` (signal: 9, SIGKILL: kill)", True),
        ("  process didn't exit successfully: `/t/debug/deps/a-0` (signal: 9, SIGKILL: kill)", False),
        ("assertion failed: no storage space", False),
    ):
        with tempfile.TemporaryDirectory() as folder:
            directory = part(pathlib.Path(folder) / "a", 1, caught=1)
            (directory / "log").mkdir()
            (directory / "log/a.log").write_text(f"before\n{said}\nafter\n", encoding="utf-8")
            assert judge("canary", [directory])[1] != broken, said
    for said in ("memory allocation of 1memory allocation of 12 bytes", "Os { code: 12, message: \"Cannot allocate memory\" }"):
        with tempfile.TemporaryDirectory() as folder:
            directory = part(pathlib.Path(folder) / "a", 2, caught=2)
            (directory / "log").mkdir()
            (directory / "log/a.log").write_text(f"before\n{said}\n{said}\n", encoding="utf-8")
            (directory / "log/b.log").write_text("test a ... FAILED\n", encoding="utf-8")
            lines, passed = judge("canary", [directory])
            assert passed and "2 caught" in lines[0] and "| 1 out of memory |" in lines[0], lines
    # Without a bar the score is told, and half a run still has none.
    assert run(10, caught=1, missed=9)[1] and not run(20, caught=10)[1]
    assert run(10, none_missed=True, caught=9, timeout=1)[1]
    # More parts than mutants: one has nothing to do.
    assert run(0)[1] and run(0, none_missed=True)[1]
    # The parts of one run count together, and each has to be there.
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        parts = [part(folder / "a", 10, caught=10), part(folder / "b", 10, caught=8, missed=2)]
        lines, passed = judge("canary", parts, 90, parts=2)
        assert passed and "18 caught | 2 missed" in lines[0] and "90.0 %" in lines[0], lines
        lines, passed = judge("canary", parts, 90, parts=3)
        assert not passed and "1 of its parts left no result" in lines[1], lines
        assert not judge("canary", parts, 90, parts=1)[1], "more parts than there are"
        assert not judge("canary", [*parts, part(folder / "c", None)], 90, parts=3)[1], "a part without a result"
    # A part that no job runs would be told nowhere.
    for workflow in ("ci.yml", "mutants.yml"):
        text = (ROOT / ".github/workflows" / workflow).read_text(encoding="utf-8")
        sets = {}
        for name, part, of in re.findall(r"^ +- \{ (?:set|crate): (\w+), part: (\d+)/(\d+) \}$", text, re.M):
            sets.setdefault(name, []).append((int(part), int(of)))
        assert len(sets) >= 3, f"{workflow}: only {sorted(sets)} found"
        for name, parts in sets.items():
            assert parts == [(k, len(parts)) for k in range(len(parts))], f"{workflow}: the parts of {name} are {parts}"
    print("mutants self-test: ok")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    options = argparse.ArgumentParser(usage=__doc__)
    options.add_argument("name")
    options.add_argument("directories", nargs="*", type=pathlib.Path)
    options.add_argument("--least", type=int)
    options.add_argument("--none-missed", action="store_true")
    options.add_argument("--parts", type=int)
    asked = options.parse_args(argv)
    if not asked.directories and not asked.parts:
        options.error("no mutants.out")
    lines, passed = judge(asked.name, asked.directories, asked.least, asked.none_missed, asked.parts)
    print("\n".join(lines))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
