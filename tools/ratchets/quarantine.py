#!/usr/bin/env python3
"""Quarantined tests and gates, each with an owner and an expiry.

Usage: python3 -I tools/ratchets/quarantine.py
           [--skip | --nextest-filter | --wallclock [--update] | --self-test]

`quarantine.toml` holds two kinds of entry (plan Task 1.6, gap E14):

- `[[test]]`: a test kept out of CI runs, named `<package>::<path>`.
  `--skip` prints libtest's `--skip <last path segment>` for each entry,
  `--nextest-filter` one nextest filter expression excluding them all; CI
  passes these instead of naming tests.
- `[[gate]]`: a CI job that does not block (`continue-on-error: true`). A
  gate is never deleted to unblock master: it is quarantined here. New
  heavy jobs land quarantined too, until their first green runs. With
  `step`, the entry is for the step of that name and not for its job.

With no option, the check (CI's lint job): fails when an entry's `expires`
date has passed, when a `[[gate]]` names a job (or a step) that is not
non-blocking in its workflow, or when a job or a step is non-blocking with
no `[[gate]]` entry of its own (a step in a non-blocking job too). A
`continue-on-error` with any value but `false` is non-blocking: what an
expression gives is not known here. So nothing stays non-blocking or skipped
past a date without someone renewing it in a diff.

`--wallclock` counts `thread::sleep`, `Instant::now()` and
`SystemTime::now()` in every file under `crates/*/tests` and fails when a
file's count is above the one recorded in `quarantine.wallclock.txt` (a
file not listed has a limit of 0): a test that reads the wall clock is
quarantined from the deterministic suite until it moves to an injected
clock. `--update` lowers the recorded counts and never raises one.
"""
import datetime
import pathlib
import re
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WALLCLOCK = re.compile(r"thread::sleep|Instant::now\(\)|SystemTime::now\(\)")
JOB = re.compile(r"^  ([A-Za-z0-9_-]+):\s*(#.*)?$")
STEP = re.compile(r"^      - ")
NAME = re.compile(r"^        name:\s*(.*?)\s*$")
# Of a job at four spaces, and of a step at eight; one anywhere else counts
# as a step's, so that a layout this does not know is reported.
NON_BLOCKING = re.compile(r"^(\s*)continue-on-error:\s*(?!false\s*(?:#.*)?$)")


def non_blocking_jobs(workflow_text):
    """Job ids whose job-level `continue-on-error` is `true`."""
    return {job for job, step in non_blocking(workflow_text) if step is None}


def non_blocking(workflow_text):
    """`(job, None)` for each such job, and `(job, name)` for each such step,
    whose name is `""` when it has none."""
    found, current, step, in_jobs = [], None, {"name": ""}, False
    for line in workflow_text.splitlines():
        if line.startswith("jobs:"):
            in_jobs = True
            continue
        if in_jobs and line and not line.startswith((" ", "#")):
            in_jobs = False
        if not in_jobs:
            continue
        match = JOB.match(line)
        if match:
            current, step = match.group(1), {"name": ""}
            continue
        if STEP.match(line):
            step = {"name": ""}
            line = line.replace("- ", "  ", 1)
        if match := NAME.match(line):
            step["name"] = match.group(1).strip("\"'")
        elif current and (match := NON_BLOCKING.match(line)):
            # The step itself: its name may be on a later line.
            found.append((current, None if len(match.group(1)) == 4 else step))
    return {(job, step and step["name"]) for job, step in found}


def problems(entries, workflows, today):
    found = []
    gated = set()
    for kind, keys in (("test", ("name",)), ("gate", ("workflow", "job"))):
        for entry in entries.get(kind, []):
            label = entry.get("name") or entry.get("job")
            missing = [key for key in (*keys, "owner", "expires", "reason") if key not in entry]
            if missing:
                found.append(f"{kind} {label}: missing {', '.join(missing)}")
                continue
            wrong = [key for key in (*keys, "owner", "reason", *(("step",) if "step" in entry else ())) if not isinstance(entry[key], str)]
            if wrong:
                found.append(f"{kind} {label}: {', '.join(wrong)} must be strings")
                continue
            if kind == "test" and "::" not in entry["name"]:
                found.append(f"test {label}: name must be <crate>::<path>")
            # tomllib reads an unquoted date as `datetime.date`; a datetime
            # is a date too, so it is refused by name.
            if type(entry["expires"]) is not datetime.date:
                kind_of = type(entry["expires"]).__name__.replace("str", "a string")
                found.append(f"{kind} {label}: expires must be a TOML date (2027-01-31), not {kind_of}")
            elif entry["expires"] < today:
                found.append(f"{kind} {label}: quarantine expired {entry['expires']} (owner {entry['owner']})")
            if kind == "gate":
                gated.add((entry["workflow"], entry["job"], entry.get("step")))
    actual = {(name, *place) for name, text in workflows.items() for place in non_blocking(text)}
    order = lambda place: (place[0], place[1], place[2] is not None, place[2] or "")
    for name, job, step in sorted(actual - gated, key=order):
        what = f"job {job}" if step is None else f"step {step!r} of job {job}"
        found.append(f"{name}: {what} is continue-on-error with no [[gate]] entry")
    for name, job, step in sorted(gated - actual, key=order):
        what = "job" if step is None else f"step {step!r}"
        found.append(f"gate {name}:{job}: no such continue-on-error {what} (remove the entry)")
    return found


def skip_args(entries):
    return [arg for entry in entries.get("test", []) for arg in ("--skip", entry["name"].rsplit("::", 1)[-1])]


def nextest_filter(entries):
    terms = [
        f"(package({entry['name'].split('::', 1)[0]}) & test({entry['name'].split('::', 1)[1]}))"
        for entry in entries.get("test", [])
    ]
    return f"not ({' | '.join(terms)})" if terms else "all()"


def wallclock_counts(root):
    counts = {}
    for path in sorted(root.glob("crates/*/tests/**/*.rs")):
        hits = len(WALLCLOCK.findall(path.read_text(encoding="utf-8")))
        if hits:
            counts[path.relative_to(root).as_posix()] = hits
    return counts


def read_limits(text):
    limits = {}
    for line in text.splitlines():
        if line.strip() and not line.startswith("#"):
            count, path = line.split(maxsplit=1)
            limits[path] = int(count)
    return limits


def wallclock_over(counts, limits):
    return [f"{path}: {count} wall-clock reads, limit {limits.get(path, 0)}"
            for path, count in counts.items() if count > limits.get(path, 0)]


def wallclock(update):
    limits_file = HERE / "quarantine.wallclock.txt"
    text = limits_file.read_text(encoding="utf-8")
    limits, counts = read_limits(text), wallclock_counts(ROOT)
    over = wallclock_over(counts, limits)
    if update:
        header = [line for line in text.splitlines() if line.startswith("#")]
        kept = {path: min(limit, counts.get(path, 0)) for path, limit in limits.items()}
        body = [f"{count} {path}" for path, count in sorted(kept.items()) if count]
        limits_file.write_text("\n".join(header + body) + "\n", encoding="utf-8", newline="\n")
    lower = [path for path, limit in limits.items() if counts.get(path, 0) < limit]
    if lower and not update:
        print(f"wallclock: {len(lower)} file(s) below their limit; lower with --wallclock --update")
    print("\n".join(over) or "wallclock: no test file reads the wall clock more than recorded")
    return 1 if over else 0


def self_test():
    today = datetime.date(2026, 12, 1)
    workflow = (
        "on: push\njobs:\n  lint:\n    runs-on: x\n    steps:\n      - run: a\n"
        "        continue-on-error: true\n  heavy:\n    continue-on-error: true\n"
        "  other:\n    continue-on-error: true # quarantined\n"
    )
    assert non_blocking_jobs(workflow) == {"heavy", "other"}, non_blocking_jobs(workflow)
    entries = tomllib.loads(
        '[[test]]\nname = "rustnative-windows::native::hover"\nowner = "a"\nexpires = 2026-11-30\nreason = "r"\n'
        '[[test]]\nname = "rustnative-core::tree::moves"\nowner = "a"\nexpires = 2027-01-01\nreason = "r"\n'
        '[[gate]]\nworkflow = "ci.yml"\njob = "heavy"\nowner = "a"\nexpires = 2027-01-01\nreason = "r"\n'
        '[[gate]]\nworkflow = "ci.yml"\njob = "gone"\nowner = "a"\nexpires = 2027-01-01\nreason = "r"\n'
    )
    found = problems(entries, {"ci.yml": workflow}, today)
    assert found == [
        "test rustnative-windows::native::hover: quarantine expired 2026-11-30 (owner a)",
        "ci.yml: step '' of job lint is continue-on-error with no [[gate]] entry",
        "ci.yml: job other is continue-on-error with no [[gate]] entry",
        "gate ci.yml:gone: no such continue-on-error job (remove the entry)",
    ], found
    # One step that does not block, and one that is not there.
    named = workflow.replace("- run: a", "- name: verdict\n        run: a")
    assert non_blocking(named) == {("lint", "verdict"), ("heavy", None), ("other", None)}, non_blocking(named)
    steps = "".join(
        f'[[gate]]\nworkflow = "ci.yml"\njob = "lint"\nstep = "{step}"\nowner = "a"\nexpires = 2027-01-01\nreason = "r"\n'
        for step in ("verdict", "gone")
    )
    found = problems(tomllib.loads(steps), {"ci.yml": named}, today)
    assert found == [
        "ci.yml: job heavy is continue-on-error with no [[gate]] entry",
        "ci.yml: job other is continue-on-error with no [[gate]] entry",
        "gate ci.yml:lint: no such continue-on-error step 'gone' (remove the entry)",
    ], found
    # A step keeps its name whichever key comes first, never takes the one of
    # the job before, and needs an entry in a non-blocking job as well.
    keyed = (
        "jobs:\n  one:\n    steps:\n      - name: first\n        run: a\n"
        "  two:\n    continue-on-error: true\n    steps:\n"
        "      - continue-on-error: ${{ matrix.new }}\n        name: \"late\"\n"
        "      - uses: b\n        continue-on-error: false\n"
        "      - uses: c\n        continue-on-error: true\n"
    )
    assert non_blocking(keyed) == {("two", None), ("two", "late"), ("two", "")}, non_blocking(keyed)
    whole = '[[gate]]\nworkflow = "ci.yml"\njob = "two"\nowner = "a"\nexpires = 2027-01-01\nreason = "r"\n'
    found = problems(tomllib.loads(whole), {"ci.yml": keyed}, today)
    assert found == [
        "ci.yml: step '' of job two is continue-on-error with no [[gate]] entry",
        "ci.yml: step 'late' of job two is continue-on-error with no [[gate]] entry",
    ], found
    assert skip_args(entries) == ["--skip", "hover", "--skip", "moves"]
    # Malformed entries are problems, not crashes: a quoted date, a gate
    # without its workflow, a test name without its crate.
    bad = tomllib.loads(
        '[[test]]\nname = "hover"\nowner = "a"\nexpires = "2027-01-01"\nreason = "r"\n'
        '[[gate]]\njob = "heavy"\nowner = "a"\nexpires = 2027-01-01\nreason = "r"\n'
    )
    found = problems(bad, {"ci.yml": workflow}, today)
    assert found == [
        "test hover: name must be <crate>::<path>",
        "test hover: expires must be a TOML date (2027-01-31), not a string",
        "gate heavy: missing workflow",
        "ci.yml: job heavy is continue-on-error with no [[gate]] entry",
        "ci.yml: step '' of job lint is continue-on-error with no [[gate]] entry",
        "ci.yml: job other is continue-on-error with no [[gate]] entry",
    ], found
    assert nextest_filter(entries) == (
        "not ((package(rustnative-windows) & test(native::hover)) | (package(rustnative-core) & test(tree::moves)))"
    )
    assert nextest_filter({}) == "all()"
    assert wallclock_over({"a.rs": 2, "b.rs": 1}, read_limits("# h\n2 a.rs\n")) == ["b.rs: 1 wall-clock reads, limit 0"]
    print("quarantine self-test: ok")
    return 0


def main(args):
    if args[:1] == ["--self-test"]:
        return self_test()
    if args[:1] == ["--wallclock"]:
        return wallclock("--update" in args)
    entries = tomllib.loads((HERE / "quarantine.toml").read_text(encoding="utf-8"))
    if args[:1] == ["--skip"]:
        # One line and no newline: Windows' `\r\n` would otherwise end up
        # in the last argument of a shell's `$(…)`.
        sys.stdout.write(" ".join(skip_args(entries)))
        return 0
    if args[:1] == ["--nextest-filter"]:
        sys.stdout.write(nextest_filter(entries))
        return 0
    if args:
        sys.exit(__doc__)
    workflows = {path.name: path.read_text(encoding="utf-8") for path in sorted((ROOT / ".github/workflows").glob("*.yml"))}
    found = problems(entries, workflows, datetime.date.today())
    print("\n".join(found) or "quarantine: every entry is current and every non-blocking job and step is listed")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
