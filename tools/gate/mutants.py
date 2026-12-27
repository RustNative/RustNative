#!/usr/bin/env python3
"""The mutation score of a cargo-mutants run, held to a bar (Tasks 1.8, 4.2).

Usage: python3 -I tools/gate/mutants.py <name> <mutants.out> [--least <percent>] | --self-test

Reads what cargo-mutants wrote: `mutants.json`, every mutant it made, and
`caught.txt`, `missed.txt`, `timeout.txt` and `unviable.txt`, a line for each
by how it ended. The score is the share that the tests noticed, of those that
built: a mutant whose tests hang was noticed. Prints a Markdown table row,
then the missed ones. Fails when the score is under the bar, when no mutant
was tested, and when the run ended before the last one: half a run has no
score. Without `--least` a low score is only told.
"""
import json
import pathlib
import sys
import tempfile

ENDS = ("caught", "missed", "timeout", "unviable")


def judge(name, directory, least):
    """(the lines to print, whether the run passes)"""
    found = {}
    for end in ENDS:
        path = directory / f"{end}.txt"
        found[end] = path.read_text(encoding="utf-8").splitlines() if path.is_file() else []
    made = directory / "mutants.json"
    planned = len(json.loads(made.read_text(encoding="utf-8"))) if made.is_file() else 0
    ended = sum(len(lines) for lines in found.values())
    noticed = len(found["caught"]) + len(found["timeout"])
    tested = noticed + len(found["missed"])
    counts = " | ".join(f"{len(found[end])} {end}" for end in ENDS)
    score = f"{100 * noticed / tested:.1f} %" if tested else "no score"
    lines = [f"| {name} | {counts} | {score}{f', at least {least} %' if least else ''} |"]
    if not tested or ended < planned or not planned:
        return lines + [f"{name}: {ended} of {planned} mutants have a result: this run has no score"], False
    if least and 100 * noticed < least * tested:
        return lines + [f"{name}: {score} is under {least} %; the tests notice none of these:", *found["missed"]], False
    return lines + [f"missed: {mutant}" for mutant in found["missed"]], True


def self_test():
    def run(planned, least, **ends):
        with tempfile.TemporaryDirectory() as folder:
            folder = pathlib.Path(folder)
            if planned is not None:
                (folder / "mutants.json").write_text(json.dumps([{}] * planned), encoding="utf-8")
            for end, count in ends.items():
                (folder / f"{end}.txt").write_text(f"src/{end}.rs:1:1: replace f with ()\n" * count, encoding="utf-8")
            return judge("canary", folder, least)

    lines, passed = run(12, 90, caught=8, timeout=1, missed=1, unviable=2)
    assert passed and lines[0] == "| canary | 8 caught | 1 missed | 1 timeout | 2 unviable | 90.0 %, at least 90 % |", lines
    # Planted: each must fail.
    lines, passed = run(10, 90, caught=8, missed=2)
    assert not passed and lines[-1].startswith("src/missed.rs"), lines
    assert not run(1000, 90, caught=899, missed=101)[1], "89.9 % is not 90 %"
    assert not run(20, 90, caught=10)[1], "half a run passed"
    assert not run(5, 90, unviable=5)[1], "no mutant was tested"
    assert not run(None, 90, caught=5)[1] and not run(None, None)[1], "no output"
    # Without a bar the score is told, and half a run still has none.
    assert run(10, None, caught=1, missed=9)[1] and not run(20, None, caught=10)[1]
    print("mutants self-test: ok")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    if len(argv) not in (2, 4) or (len(argv) == 4 and argv[2] != "--least"):
        sys.exit(__doc__)
    lines, passed = judge(argv[0], pathlib.Path(argv[1]), int(argv[3]) if len(argv) == 4 else None)
    print("\n".join(lines))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
