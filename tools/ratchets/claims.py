#!/usr/bin/env python3
"""Checks that the documents' claims name things that exist (Task 1.10).

Usage: python3 -I tools/ratchets/claims.py [--self-test]

1. Every test a table row of `docs/guarantees.md` or
   `docs/conformance/new-backend-checklist.md` names exists. A backtick
   span in a row (after its leading cells: the number and the obligation in
   the checklist, the guarantee in guarantees.md) is read as:
   - `<file>.rs::<name>` (or `<file>.rs::<module>::<name>`): a file whose
     path ends with `<file>.rs` exists and defines `fn <name>`;
   - `<a>::<b>::<name>`, or a bare `<name>`, when `<name>` is a test-like
     name (lower case, at least three words): some `.rs` file under
     `crates/` or `examples/` defines `fn <name>`;
   - a path with a `/` and no spaces: a file or directory whose path ends
     with it exists (one starting with `/` is an address, not checked);
   anything else (types, constants, JavaScript, prose) is not checked. A
   `*` stands for "every test there" and is not checked.
2. Each backend in `docs/status.toml`'s `[backends.<key>]` tables has the
   checklist column its `name` names, unless it is `planned`; its
   `checklist_percent` is the share of that column's rows that are not
   `—` (rounded down), and a backend whose `state` is `complete` has no `—`.
3. README's "Current status" section and `BUILD_STATUS.md` name every
   backend whose state is not `planned` (by its `name`, any case).

Prints each failure and exits 1. `--self-test` runs the checks over the
canary under `canaries/claims/` — a guarantee naming a missing test, a
complete backend with a `—`, a wrong percentage, and a README missing a
backend — and fails unless every one is rejected.
"""
import pathlib
import re
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SPAN = re.compile(r"`([^`]+)`")
FN = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")
TEST_NAME = re.compile(r"^[a-z][a-z0-9]*(_[a-z0-9]+){2,}$")
# Each document, and how many leading cells of a row are not test columns.
DOCS = {"docs/guarantees.md": 1, "docs/conformance/new-backend-checklist.md": 2}
CHECKLIST = "docs/conformance/new-backend-checklist.md"
STATES = ("complete", "built", "planned")


def index(root):
    """Every `.rs` file under `crates/` and `examples/` → the fns it defines."""
    files = {}
    for top in ("crates", "examples"):
        for path in (root / top).rglob("*.rs"):
            if "target" in path.relative_to(root).parts:
                continue
            files[path.relative_to(root).as_posix()] = set(
                FN.findall(path.read_text(encoding="utf-8", errors="replace"))
            )
    return files


def paths(root):
    out = set()
    for top in ("budgets", "crates", "examples", "docs", "tools"):
        for path in (root / top).rglob("*"):
            out.add(path.relative_to(root).as_posix())
    return out


def rows(text):
    """(line number, cells, is header) for each table row; separators are
    skipped, and a row followed by a separator is its table's header."""
    lines = text.splitlines()
    separator = lambda line: line.startswith("|") and set(line.strip()) <= set("|-: ")
    for i, line in enumerate(lines):
        if not line.startswith("|") or separator(line):
            continue
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        yield i + 1, cells, i + 1 < len(lines) and separator(lines[i + 1])


def unresolved(text, skip, files, all_paths):
    """Each reference in `text`'s tables, past the first `skip` cells of a
    row, that names nothing, with its line."""
    every_fn = set().union(*files.values()) if files else set()
    bad = []
    for number, cells, header in rows(text):
        if header:
            continue
        for cell in cells[skip:]:
            for span in SPAN.findall(cell):
                problem = check(span.strip(), files, every_fn, all_paths)
                if problem:
                    bad.append(f"line {number}: `{span}` {problem}")
    return bad


def check(span, files, every_fn, all_paths):
    if "*" in span or " " in span:
        return None
    if ".rs::" in span:
        file, name = span.split(".rs::", 1)
        file += ".rs"
        name = name.split("::")[-1]
        candidates = [path for path in files if path == file or path.endswith("/" + file)]
        if not candidates:
            return f"names no file ending in {file}"
        if not any(name in files[path] for path in candidates):
            return f"names no `fn {name}` in {file}"
        return None
    if span.startswith("/"):
        return None  # an address the application serves, not a file
    if "/" in span:
        span = span.rstrip("/")
        if span in all_paths or any(path.endswith("/" + span) for path in all_paths):
            return None
        return "names no such file"
    name = span.split("::")[-1]
    if TEST_NAME.match(name) and name not in every_fn:
        return f"names no `fn {name}` anywhere under crates/ or examples/"
    return None


def checklist_columns(text):
    """Column name → its cells, from the checklist's table."""
    table = list(rows(text))
    header = table[0][1]
    columns = {name: [] for name in header}
    for _, cells, _ in table[1:]:
        for name, cell in zip(header, cells):
            columns[name].append(cell)
    return columns


def section(text, heading):
    match = re.search(rf"^##+ {re.escape(heading)}\s*$(.*?)(?=^##+ |\Z)", text, re.M | re.S)
    return match.group(1) if match else ""


def status_failures(status, checklist, readme, build_status):
    bad = []
    columns = checklist_columns(checklist)
    current = section(readme, "Current status").lower()
    for key, backend in status.get("backends", {}).items():
        name, state = backend.get("name", key), backend.get("state")
        if state not in STATES:
            bad.append(f"backends.{key}: state {state!r} is not one of {STATES}")
            continue
        if state == "planned":
            continue
        cells = columns.get(name)
        if cells is None:
            bad.append(f"backends.{key}: the checklist has no column {name!r}")
            continue
        open_rows = [i + 1 for i, cell in enumerate(cells) if cell.strip() == "—"]
        percent = (len(cells) - len(open_rows)) * 100 // len(cells)
        if backend.get("checklist_percent") != percent:
            bad.append(
                f"backends.{key}: checklist_percent is {backend.get('checklist_percent')}, "
                f"the checklist says {percent} (rows without a test: {open_rows})"
            )
        if state == "complete" and open_rows:
            bad.append(f"backends.{key}: complete, but checklist rows {open_rows} hold `—`")
        if name.lower() not in current:
            bad.append(f"backends.{key}: README's \"Current status\" does not name {name}")
        if name.lower() not in build_status.lower():
            bad.append(f"backends.{key}: BUILD_STATUS.md does not name {name}")
    return bad


def run(root, docs_root):
    files, all_paths = index(root), paths(root)
    bad = []
    for doc, skip in DOCS.items():
        text = (docs_root / doc).read_text(encoding="utf-8")
        bad += [f"{doc} {problem}" for problem in unresolved(text, skip, files, all_paths)]
    read = lambda name: (docs_root / name).read_text(encoding="utf-8")
    status = tomllib.loads(read("docs/status.toml"))
    bad += status_failures(
        status, read(CHECKLIST), read("README.md"), read("BUILD_STATUS.md")
    )
    return bad


def self_test():
    canary = HERE / "canaries" / "claims"
    bad = run(ROOT, canary)
    expected = [
        "`a_test_that_was_never_written`",
        "`crates/rustnative-core/tests/no_such_suite.rs`",
        "`affinity.rs::no_such_test_in_this_file`",
        "backends.alpha: complete, but checklist rows [2]",
        "backends.beta: checklist_percent is 100, the checklist says 50",
        "backends.beta: README's \"Current status\" does not name Beta",
    ]
    missed = [want for want in expected if not any(want in line for line in bad)]
    if missed or len(bad) != len(expected):
        print("SELF-TEST FAILED: the canary's claims were not all rejected, or more was")
        print("expected:", *expected, sep="\n  ")
        print("reported:", *bad, sep="\n  ")
        return 1
    print(f"self-test ok: the canary's {len(expected)} false claims were rejected")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if argv:
        print(__doc__)
        return 2
    bad = run(ROOT, ROOT)
    print("\n".join(bad) or "claims: every named test exists, and the status follows the checklist")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
