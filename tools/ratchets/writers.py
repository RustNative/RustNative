#!/usr/bin/env python3
"""Where the framework and its examples hold a thread to write.

Usage: python3 -I tools/ratchets/writers.py [--self-test]

`Db::blocking_writer` waits for its turn on the thread that calls it, up to
5 seconds: every other task of a runtime's thread waits with it (`L9-F40`).
It cannot refuse there itself, since a thread of `spawn_blocking`, where it is
right, looks the same from inside. So this reads the code that ships (tests
and documentation comments apart) and fails when a function calls it that is
not in `ALLOWED`, when an `async fn` does whatever is in `ALLOWED`, and when
an entry has no such call any more. `Db::write` and `Db::transaction` wait
without a thread.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SOURCES = ("crates/*/src/**/*.rs", "crates/*/templates/**/*.rs", "examples/*/src/**/*.rs", "examples/*/server/**/*.rs")

START = "makes its tables, once, at the start"
# `path::function`, and why that thread may wait.
ALLOWED = {
    "crates/rustnative-durable/src/actor.rs::new": START,
    "crates/rustnative-durable/src/events.rs::new": START,
    "crates/rustnative-durable/src/workflow.rs::new": START,
    "crates/rustnative-server/src/auth/session.rs::new": START,
    "crates/rustnative-server/src/jobs.rs::new": START,
    "crates/rustnative-sync/src/live.rs::new": START,
    "crates/rustnative-sync/src/live.rs::write": "on the live session's own thread",
    "crates/rustnative-sync/src/replica.rs::push": "synchronous; `http::mount` runs it on the blocking pool",
    "crates/rustnative-sync/src/store.rs::open": START,
    "crates/rustnative/templates/kits/auth.rs::migrate": START,
    "crates/rustnative/templates/kits/commerce.rs::migrate": START,
    "examples/server-demo/src/lib.rs::database": START,
    "examples/soak-app/src/main.rs::durable": "before its runtime starts",
    "examples/web-notes/src/lib.rs::open": START,
}

# Called, or handed on as a function.
CALL = re.compile(r"\.blocking_writer\b|\bDb::blocking_writer\s*[(,)]")
FUNCTION = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(async\s+)?(?:unsafe\s+)?fn\s+(\w+)")
TESTS = re.compile(r"^(\s*)(?:pub(?:\([^)]*\))?\s+)?mod\s+\w*tests?\s*\{\s*$")


def calls(text):
    """`(line, function, is async)` for each call outside tests."""
    found, function, is_async, skip = [], None, False, None
    for number, line in enumerate(text.splitlines(), 1):
        if skip is not None:
            if line.rstrip() == skip + "}":
                skip = None
            continue
        if match := TESTS.match(line):
            skip = match.group(1)
            continue
        code = line.split("//", 1)[0]
        if match := FUNCTION.match(code):
            is_async, function = bool(match.group(1)), match.group(2)
            if function == "blocking_writer":
                continue
        if CALL.search(code):
            found.append((number, function, is_async))
    return found


def problems(files, allowed):
    found, used = [], set()
    for path, text in files.items():
        for line, function, is_async in calls(text):
            place = f"{path}::{function}"
            used.add(place)
            if is_async:
                found.append(f"{path}:{line}: `async fn {function}` holds its thread to write: use `Db::write` or `Db::transaction`")
            elif place not in allowed:
                found.append(f"{path}:{line}: `{function}` holds its thread to write: use `Db::write` or `Db::transaction`, or add it to ALLOWED in tools/ratchets/writers.py with why its thread may wait")
    found += [f"{place}: allowed, and calls `blocking_writer` no more (remove the entry)" for place in sorted(set(allowed) - used)]
    return found


def self_test():
    source = (
        "/// Use `Db::write`, not `blocking_writer`.\n"
        "impl Store {\n"
        "    pub fn new(db: Db) -> Self {\n"
        "        db.blocking_writer()?; // blocking_writer\n"
        "    }\n"
        "    pub(crate) async fn put(&self) {\n"
        "        self.0.blocking_writer()?;\n"
        "    }\n"
        "    fn get(&self) {\n"
        "        Db::blocking_writer(&self.0)?;\n"
        "    }\n"
        "}\n"
        "pub fn blocking_writer(&self) {}\n"
        "#[cfg(test)]\n"
        "mod tests {\n"
        "    fn row() {\n"
        "        db.blocking_writer();\n"
        "    }\n"
        "}\n"
        "fn after() {\n"
        "    db.blocking_writer();\n"
        "}\n"
    )
    allowed = {"a.rs::new": "", "a.rs::put": "", "a.rs::gone": ""}
    found = problems({"a.rs": source}, allowed)
    wanted = ["a.rs:7: `async fn put`", "a.rs:10: `get`", "a.rs:21: `after`", "a.rs::gone: allowed"]
    if len(found) != len(wanted) or not all(line.startswith(want) for line, want in zip(found, wanted)):
        print("SELF-TEST FAILED", *found, sep="\n  ")
        return 1
    print(f"self-test ok: the {len(wanted)} planted places were rejected")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if argv:
        print(__doc__)
        return 2
    files = {}
    for pattern in SOURCES:
        for path in ROOT.glob(pattern):
            files[path.relative_to(ROOT).as_posix()] = path.read_text(encoding="utf-8")
    bad = problems(dict(sorted(files.items())), ALLOWED)
    print("\n".join(bad) or f"writers: {len(ALLOWED)} functions hold their thread to write, and may")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
