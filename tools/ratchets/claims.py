#!/usr/bin/env python3
"""Checks that the documents' claims name things that exist (Task 1.10).

Usage: python3 -I tools/ratchets/claims.py [--self-test]

1. Every test the documents name exists, and is a test. Two kinds of
   document are read:
   - tables (`docs/guarantees.md`, the new-backend checklist): every
     backtick span in a row past its leading cells (the number and the
     obligation; the guarantee) is a test reference, whatever its word count;
   - prose (README, `docs/formats.md`, `docs/vendored-data.md`): a span is a
     test reference when it is `<file>.rs::<name>` or its last segment is a
     test-like name (lower case, at least three words), and a path when it
     holds a `/`.
   A reference is read as:
   - `<file>.rs::[<module>::]<name>`: a file whose path ends with `<file>.rs`
     exists and defines the test `<name>`;
   - `[<crate>::][<module>::…]<name>`, lower case: `<name>` is a test or a
     module in the file of `<module>` (one ending `<module>.rs` or
     `<module>/mod.rs`; the segments after the longest prefix that is a file
     are inline modules), or anywhere when no module is given (in a table, a
     single word with no `_` is not read as a reference);
   - a path with a `/`: a file or directory whose path ends with it exists;
   anything else (types, constants, JavaScript, prose, URLs, addresses that
   start with `/`, patterns with `<`, `{` or `*`) is not checked. A test is
   a `fn` at the start of a line (so not one in a comment) under an
   attribute naming `test` (`#[test]`, `#[tokio::test]`, …), inside a
   `proptest!` block, or a non-private `fn` (a shared suite, a device test
   a harness registers, the API a row cites); a private helper is not one.
   In a column that is a backend's (its `name` in `docs/status.toml`), a
   reference resolves only in that backend's `crates` and the shared ones
   (`SHARED`: the core and the conformance suites every backend runs),
   unless it names its crate (`rustnative-server/tests/…`,
   `rustnative_core::…`): another backend's test of the same name does not
   count.
2. Each backend in `docs/status.toml`'s `[backends.<key>]` tables has the
   checklist column its `name` names, unless it is `planned`; its
   `checklist_percent` is the share of that column's rows that are not
   `—` (rounded down), and a backend whose `state` is `complete` has no `—`.
3. README's "Current status" sentence "The working backends are …" names
   exactly the backends whose state is not `planned` (by `name`, any case),
   and `BUILD_STATUS.md` names every one of them.

Prints each failure and exits 1. `--self-test` runs the checks over the
canary under `canaries/claims/`, where each kind of false claim is planted,
and fails unless exactly those are rejected.
"""
import pathlib
import re
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SPAN = re.compile(r"`([^`]+)`")
FN = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_]\w*)"
)
TEST_ATTRIBUTE = re.compile(r"#\[\s*(?:\w+::)*\w*test\w*\s*[\](]")
TEST_NAME = re.compile(r"^[a-z][a-z0-9]*(_[a-z0-9]+){2,}$")
SNAKE = re.compile(r"^[a-z][a-z0-9_]*$")
MOD = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([a-z_]\w*)")
SHARED = ["rustnative-core", "rustnative-conformance"]
# Each table document, and how many leading cells of a row are not test columns.
TABLES = {"docs/guarantees.md": 1, "docs/conformance/new-backend-checklist.md": 2}
PROSE = ("README.md", "docs/formats.md", "docs/vendored-data.md")
CHECKLIST = "docs/conformance/new-backend-checklist.md"
STATES = ("complete", "built", "planned")
WORKING = re.compile(r"The working backends? (?:are|is)\s(.*?)\.(?:\s|$)", re.S)


def tests_in(text):
    """The names of the tests (as defined above) and the inline modules a
    Rust file defines."""
    names = set()
    lines = text.splitlines()
    depth, proptest_depth = 0, None
    for i, line in enumerate(lines):
        if proptest_depth is None and re.match(r"\s*(?:\w+::)?proptest!\s*\{", line):
            proptest_depth = depth
        module = MOD.match(line)
        if module:
            names.add(module.group(1))
        match = FN.match(line)
        if match:
            # The attributes and comments above it, which may span lines.
            j, attributed = i - 1, False
            while j >= 0:
                above = lines[j].strip()
                if not above or (above.endswith((";", "{", "}")) and not above.startswith("#")):
                    break
                attributed |= bool(TEST_ATTRIBUTE.search(above))
                j -= 1
            public = line.lstrip().startswith("pub")
            if attributed or public or proptest_depth is not None:
                names.add(match.group(1))
        depth += line.count("{") - line.count("}")
        if proptest_depth is not None and depth <= proptest_depth:
            proptest_depth = None
    return names


def index(root):
    """Every `.rs` file under `crates/` and `examples/` → the tests it defines."""
    files = {}
    for top in ("crates", "examples"):
        for path in (root / top).rglob("*.rs"):
            if "target" in path.relative_to(root).parts:
                continue
            files[path.relative_to(root).as_posix()] = tests_in(
                path.read_text(encoding="utf-8", errors="replace")
            )
    return files


# Build output a document may name, which is never in the repository.
GENERATED = {"target"}


def paths(root):
    out = set(GENERATED)
    for top in ("budgets", "crates", "examples", "docs", "tools", ".github"):
        out.add(top)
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


class Resolver:
    def __init__(self, root, crates_of):
        self.files, self.all_paths = index(root), paths(root)
        self.crates_of = crates_of  # column name → the crates it resolves in

    def scope_of(self, column):
        crates = self.crates_of.get(column)
        return crates + SHARED if crates else None

    @staticmethod
    def in_scope(path, scope):
        return scope is None or any(path.startswith(f"crates/{crate}/") for crate in scope)

    @staticmethod
    def where(scope):
        return f" in {', '.join(scope)}" if scope else " under crates/ or examples/"

    def module_files(self, modules, scope):
        """The files that hold `modules`' code: the longest prefix of them
        that is a file (what follows it is inline)."""
        for k in range(len(modules), 0, -1):
            rel = "/".join(modules[:k])
            ends = (f"/{rel}.rs", f"/{rel}/mod.rs")
            found = [p for p in self.files if self.in_scope(p, scope) and p.endswith(ends)]
            if found:
                return found
        return []

    def check(self, span, scope, test_column):
        """Why `span` names nothing, or None. `scope` is the crates a backend
        column resolves in (None: anywhere)."""
        if any(mark in span for mark in "*<{ ") or "://" in span:
            return None
        if ".rs::" in span:
            file, rest = span.split(".rs::", 1)
            file += ".rs"
            name = rest.split("::")[-1]
            if re.match(r"(crates/)?rustnative[-\w]*/", file):
                scope = None
            candidates = [
                p
                for p in self.files
                if (p == file or p.endswith("/" + file)) and self.in_scope(p, scope)
            ]
            if not candidates:
                return f"names no file ending in {file}" + self.where(scope)
            if not any(name in self.files[p] for p in candidates):
                return f"names no test `{name}` in {file}"
            return None
        if span.startswith("/"):
            return None  # an address the application serves, not a file
        if "/" in span:
            span = span.rstrip("/")
            if span in self.all_paths or any(p.endswith("/" + span) for p in self.all_paths):
                return None
            return "names no such file"
        segments = span.split("::")
        if segments[0].startswith("rustnative_") and len(segments) > 1:
            scope, segments = [segments[0].replace("_", "-")], segments[1:]
        name, modules = segments[-1], segments[:-1]
        if not SNAKE.match(name) or not all(SNAKE.match(m) for m in modules):
            return None
        if test_column:
            if "_" not in name and not modules:
                return None
        elif not TEST_NAME.match(name):
            return None
        if self.module_files(segments, scope):
            return None  # the reference is a module, and its file exists
        if modules:
            candidates = self.module_files(modules, scope)
            if not candidates:
                return f"names no module {'::'.join(modules)}" + self.where(scope)
        else:
            candidates = [p for p in self.files if self.in_scope(p, scope)]
        if not any(name in self.files[p] for p in candidates):
            return f"names no test or module `{name}`" + self.where(scope)
        return None


def table_failures(text, skip, resolver):
    bad, header = [], []
    for number, cells, is_header in rows(text):
        if is_header:
            header = cells
            continue
        for column, cell in list(zip(header, cells))[skip:]:
            scope = resolver.scope_of(column)
            for span in SPAN.findall(cell):
                problem = resolver.check(span.strip(), scope, True)
                if problem:
                    bad.append(f"line {number}: `{span}` {problem}")
    return bad


def prose_failures(text, resolver):
    bad = []
    for number, line in enumerate(text.splitlines(), 1):
        for span in SPAN.findall(line):
            problem = resolver.check(span.strip(), None, False)
            if problem:
                bad.append(f"line {number}: `{span}` {problem}")
    return bad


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
    working = WORKING.search(section(readme, "Current status"))
    if not working:
        bad.append('README\'s "Current status" has no "The working backends are …" sentence')
    working = working.group(1).lower() if working else ""
    for key, backend in status.get("backends", {}).items():
        name, state = backend.get("name", key), backend.get("state")
        named = re.search(rf"\b{re.escape(name.lower())}\b", working)
        if state not in STATES:
            bad.append(f"backends.{key}: state {state!r} is not one of {STATES}")
            continue
        if state == "planned":
            if named:
                bad.append(f"backends.{key}: planned, but README calls {name} a working backend")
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
        if not named:
            bad.append(f"backends.{key}: README's working backends do not name {name}")
        if name.lower() not in build_status.lower():
            bad.append(f"backends.{key}: BUILD_STATUS.md does not name {name}")
    return bad


def run(root, docs_root):
    read = lambda name: (docs_root / name).read_text(encoding="utf-8")
    status = tomllib.loads(read("docs/status.toml"))
    crates_of = {
        backend["name"]: backend["crates"]
        for backend in status.get("backends", {}).values()
        if "crates" in backend
    }
    resolver = Resolver(root, crates_of)
    bad = []
    for doc, skip in TABLES.items():
        bad += [f"{doc} {problem}" for problem in table_failures(read(doc), skip, resolver)]
    for doc in PROSE:
        bad += [f"{doc} {problem}" for problem in prose_failures(read(doc), resolver)]
    bad += status_failures(status, read(CHECKLIST), read("README.md"), read("BUILD_STATUS.md"))
    return bad


def self_test():
    canary = HERE / "canaries" / "claims"
    bad = run(ROOT, canary)
    expected = [
        "`a_test_that_was_never_written`",
        "`crates/rustnative-core/tests/no_such_suite.rs`",
        "`affinity.rs::no_such_test_in_this_file`",
        # A `fn` that is not a test (a helper) is not one.
        "`architecture.rs::module_map` names no test",
        # Another backend's test of the same name does not count.
        "`capability_tests::capabilities_only_advertise_realized_backend_features` names no module",
        # Two words in a test column are a test's name too.
        "`ghost_test` names no test or module",
        # Tests and files cited in prose are checked.
        "README.md line 7: `a_test_nobody_ever_wrote`",
        "docs/formats.md line 5: `fixture_v9_that_was_never_frozen`",
        "docs/vendored-data.md line 5: `vendor/no-such-table.css`",
        "backends.alpha: complete, but checklist rows [2]",
        "backends.beta: checklist_percent is 100, the checklist says 66",
        "backends.beta: README's working backends do not name Beta",
        "backends.gamma: planned, but README calls Gamma a working backend",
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
