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
     exists, holds the inline module path named, and defines `<name>` in
     that module;
   - `[<crate>::][<module>::…]<name>`, lower case: either the whole path is
     a module (`<path>.rs`, `<path>/mod.rs`, or an inline `mod` at that
     path), or `<module>::…` is a module (the longest prefix that is a
     file, then the inline module path in it) that itself defines `<name>`
     (not a sibling or parent module); with no module, `<name>` is defined
     anywhere (in a table, a single word with no `_` is not read as a
     reference); `<module>::*` names a module that exists;
   - a path with a `/`: a file or directory whose path ends with it exists;
   anything else (types, constants, JavaScript, prose, URLs, addresses that
   start with `/`, patterns with `<`, `{` or `*`) is not checked.
   "Defines" means a test in a table's test column, and any `fn` in prose
   or after the word `API` in a table (API `native_handle`: an item a row
   relies on). A test is a `fn` at the start of a line (so not one in a
   comment) under an attribute naming `test` (`#[test]`, `#[tokio::test]`,
   …), inside a `proptest!` block, inside a `macro_rules!` body its crate
   invokes, or registered with a harness (`("module::name", module::name)`,
   the Android device tests' table); a `pub fn` is not one. A shared suite
   (a `fn` taking a `ConformanceHost`) is a test for a column when a test
   in that column's own crates runs it, directly or through another suite
   (`suites::all`): the call is in a test's body or a file under `tests/`,
   and comments never count, for a suite's call or a macro's invocation.
   Each backend cell that is not `—` or `n/a` cites at least one test (a
   test, a module holding tests, or a `.rs` file or a directory of them
   holding tests; trybuild fixtures do not), says it is the `same`
   as an earlier cell of its row that does, or, in a row the document says
   is "answered by a document", cites an existing document (`*.md`). An
   `API` name never counts as the test.
   In a column that is a backend's (its `name` in `docs/status.toml`), a
   reference resolves only in that backend's `crates` and the shared ones
   (`SHARED`: the core and the conformance suites every backend runs),
   unless it names its crate (`rustnative-server/tests/…`,
   `rustnative_core::…`): another backend's test of the same name does not
   count.
2. Each backend in `docs/status.toml`'s `[backends.<key>]` tables has the
   checklist column its `name` names, unless it is `planned`; its
   `checklist_percent` is the share of that column's rows that are not
   `—` (alone or with a reason after it; rounded down), and a backend whose `state` is `complete` has no `—`.
3. README's "Current status" sentence "The working backends are …" names
   exactly the backends whose state is not `planned` (by `name`, any case),
   and `BUILD_STATUS.md` names every one of them.

Prints each failure and exits 1. `--self-test` runs the checks over the
canary under `canaries/claims/`, where each kind of false claim is planted,
and fails unless exactly those are rejected.
"""
import functools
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


class Scope:
    """What one module of a Rust file defines: its tests, every `fn` (test
    or not), its shared suites, and its inline modules."""

    def __init__(self):
        self.tests, self.items, self.modules = set(), set(), set()
        self.suites = {}  # name → its body
        self.bodies = {}  # every `fn` here → its body
        self.children = []  # the scopes of its inline modules


class Defined:
    """What a Rust file defines, per module path inside it (`()` is the
    file's own module, `("tests",)` its inline `mod tests`), and the tests
    written inside each `macro_rules!` body (macro name → (path, test))."""

    def __init__(self):
        self.scopes, self.macro_tests = {(): Scope()}, {}

    def scope(self, path):
        return self.scopes.get(tuple(path))

    def all(self):
        return self.scopes.values()


def body_of(lines, start):
    """The text of the item starting at `lines[start]`, to its closing brace."""
    depth, opened, out = 0, False, []
    for line in lines[start:]:
        out.append(line)
        depth += line.count("{") - line.count("}")
        opened |= "{" in line
        if opened and depth <= 0:
            break
    return "\n".join(out)


COMMENT = re.compile(r"/\*.*?\*/|//[^\n]*", re.S)


@functools.lru_cache(maxsize=None)
def code_of(text):
    """`text` without its comments (line, block, and doc comments), for
    searching it for calls and invocations."""
    return COMMENT.sub(" ", text)


MACRO = re.compile(r"^\s*(?:#\[[^\]]*\]\s*)*macro_rules!\s*(\w+)")


def tests_in(text):
    """What a Rust file defines (see `Defined`). A test is a `fn` at the
    start of a line under an attribute naming `test`, or inside a
    `proptest!` block; a suite is a `fn` taking a `ConformanceHost`. Inline
    modules and macro bodies are followed by brace depth."""
    defined = Defined()
    lines = text.splitlines()
    depth, proptest_depth = 0, None
    stack = []  # (module name, depth before it opened)
    macro = None  # (macro name, depth before it opened)
    for i, line in enumerate(lines):
        path = tuple(name for name, _ in stack)
        here = defined.scopes[path]
        if proptest_depth is None and re.match(r"\s*(?:\w+::)?proptest!\s*\{", line):
            proptest_depth = depth
        if macro is None:
            named = MACRO.match(line)
            if named:
                macro = (named.group(1), depth)
        module = MOD.match(line)
        if module and macro is None:
            here.modules.add(module.group(1))
            if "{" in line.split("//")[0]:
                stack.append((module.group(1), depth))
                if path + (module.group(1),) not in defined.scopes:
                    inner = defined.scopes[path + (module.group(1),)] = Scope()
                    here.children.append(inner)
        match = FN.match(line)
        if match:
            name = match.group(1)
            # The attributes and comments above it, which may span lines.
            j, attributed = i - 1, False
            while j >= 0:
                above = lines[j].strip()
                if not above or (above.endswith((";", "{", "}")) and not above.startswith("#")):
                    break
                attributed |= bool(TEST_ATTRIBUTE.search(above))
                j -= 1
            if macro is not None:
                # Code only where the macro is invoked (see `index`).
                if attributed:
                    defined.macro_tests.setdefault(macro[0], []).append((path, name))
            else:
                here.items.add(name)
                here.bodies[name] = body_of(lines, i)
                if attributed or proptest_depth is not None:
                    here.tests.add(name)
                elif "ConformanceHost" in " ".join(lines[i : i + 3]):
                    here.suites[name] = body_of(lines, i)
        depth += line.count("{") - line.count("}")
        if proptest_depth is not None and depth <= proptest_depth:
            proptest_depth = None
        if macro is not None:
            if depth > macro[1]:
                macro = (macro[0], macro[1], True)
            elif len(macro) == 3:
                macro = None  # its body closed
        while stack and depth <= stack[-1][1]:
            stack.pop()
    return defined


# A test harness's registry entry: `("module::name", module::name)`, the
# Android device tests' table (`device_tests/mod.rs`).
REGISTERED = re.compile(r'"((?:\w+::)+)(\w+)",\s*\1\2\s*[,)]')


def crate_of(rel):
    parts = rel.split("/")
    return parts[1] if parts[0] == "crates" else "/".join(parts[:2])


def index(roots):
    """Every `.rs` file under each root's `crates/` and `examples/` → what
    it defines (`Defined`), with the tests a harness registers marked in
    the file that defines them, and a macro's tests where its crate
    invokes it. Also each file's text, for finding a suite's callers."""
    files, texts = {}, {}
    for root in roots:
        for top in ("crates", "examples"):
            if not (root / top).is_dir():
                continue
            for path in (root / top).rglob("*.rs"):
                rel = path.relative_to(root)
                if "target" in rel.parts:
                    continue
                texts[rel.as_posix()] = path.read_text(encoding="utf-8", errors="replace")
                files[rel.as_posix()] = tests_in(texts[rel.as_posix()])
    for rel, text in texts.items():
        here = pathlib.PurePosixPath(rel)
        module_dir = here.parent if here.name in ("mod.rs", "lib.rs", "main.rs") else here.with_suffix("")
        for modules, name in REGISTERED.findall(text):
            target = module_dir.joinpath(*modules.strip(":").split("::"))
            for candidate in (f"{target}.rs", f"{target}/mod.rs"):
                if candidate in files:
                    files[candidate].scopes[()].tests.add(name)
    crate_text = {}
    for rel, text in texts.items():
        crate_text.setdefault(crate_of(rel), []).append(text)
    for rel, defined in files.items():
        for macro, tests in defined.macro_tests.items():
            invoked = re.compile(rf"(?<!macro_rules!)(?<![\w!])\b{re.escape(macro)}!\s*[({{\[]")
            if any(invoked.search(code_of(text)) for text in crate_text[crate_of(rel)]):
                for path, name in tests:
                    defined.scopes.setdefault(path, Scope()).tests.add(name)
    return files, texts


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
    def __init__(self, roots, crates_of):
        self.files, self.texts = index(roots)
        self.all_paths = set().union(*(paths(root) for root in roots))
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

    def files_of(self, modules, scope):
        """The files whose whole path is `modules` (`a/b.rs` or `a/b/mod.rs`)."""
        rel = "/".join(modules)
        ends = (f"/{rel}.rs", f"/{rel}/mod.rs")
        return [p for p in self.files if self.in_scope(p, scope) and p.endswith(ends)]

    def holders(self, modules, scope):
        """The scopes holding the code of module path `modules`: the files
        of its longest prefix that is a file, and in each the inline module
        the rest of the path names (by path, not anywhere in the file)."""
        for k in range(len(modules), 0, -1):
            found = self.files_of(modules[:k], scope)
            if found:
                inline = modules[k:]
                return [(p, self.files[p].scope(inline)) for p in found if self.files[p].scope(inline)]
        return []

    def exists(self, path):
        """Whether a file or directory whose path ends with `path` exists."""
        return path in self.all_paths or any(p.endswith("/" + path) for p in self.all_paths)

    def path_holds_tests(self, span):
        """Whether the `.rs` file `span`, or a `.rs` file under the directory
        `span`, holds a test."""
        return any(
            self.holds_tests(defined.all())
            for rel, defined in self.files.items()
            if rel == span
            or rel.endswith("/" + span)
            or rel.startswith(span + "/")
            or "/" + span + "/" in rel
        )

    @staticmethod
    def holds_tests(scopes):
        """Whether any of `scopes`, or an inline module inside one, holds a test."""
        return any(s.tests or Resolver.holds_tests(s.children) for s in scopes)

    def called_by_a_test(self, suite, own, seen=()):
        """Whether a test in the crates `own` (None: any crate) runs the
        shared suite `suite`: the call, outside comments, is in a test's
        body or in a file under `tests/`, or in a suite that is itself run
        so (`suites::all`)."""
        call = re.compile(rf"(?<!fn )\b{re.escape(suite)}\s*\(")
        for rel, text in self.texts.items():
            if own is not None and not self.in_scope(rel, own):
                continue
            if "/tests/" in rel:
                if call.search(code_of(text)):
                    return True
                continue
            for scope in self.files[rel].all():
                if any(call.search(code_of(scope.bodies.get(test, ""))) for test in scope.tests):
                    return True
        return any(
            call.search(code_of(body)) and self.called_by_a_test(caller, own, seen + (suite,))
            for f in self.files.values()
            for scope in f.all()
            for caller, body in scope.suites.items()
            if caller != suite and caller not in seen
        )

    def check(self, span, scope, test_column, api=False, own=None):
        """(Why `span` names nothing or None, whether it cites a test).
        `scope` is the crates a backend column resolves in (None:
        anywhere), and `own` that backend's own crates. In a test column
        the name must be a test (a shared suite counts when a test in `own`
        runs it); in prose, or after `API`, any `fn` will do."""
        if api:
            test_column = False

        def defines(found, name):
            if not test_column:
                return name in found.items
            return name in found.tests or (
                name in found.suites and self.called_by_a_test(name, own)
            )

        kind = "test" if test_column else "test or fn"
        if span.endswith("::*") and SNAKE.match(span[:-3].replace("::", "_")):
            # Every test of a module: the module holds some.
            segments = span[:-3].split("::")
            found = [f for _, f in self.holders(segments, scope)] or [
                f for p in self.files_of(segments, scope) for f in [self.files[p].scope(())]
            ]
            if not found:
                return f"names no module {span[:-3]}" + self.where(scope), False
            return None, test_column and self.holds_tests(found)
        if any(mark in span for mark in "*<{ ") or "://" in span:
            return None, False
        if ".rs::" in span:
            file, rest = span.split(".rs::", 1)
            file += ".rs"
            *inline, name = rest.split("::")
            if re.match(r"(crates/)?rustnative[-\w]*/", file):
                scope = None
            candidates = [
                p
                for p in self.files
                if (p == file or p.endswith("/" + file)) and self.in_scope(p, scope)
            ]
            if not candidates:
                return f"names no file ending in {file}" + self.where(scope), False
            found = [self.files[p].scope(inline) for p in candidates if self.files[p].scope(inline)]
            if not found:
                return f"names no module {'::'.join(inline)} in {file}", False
            if not any(defines(f, name) for f in found):
                return f"names no {kind} `{name}` in {file}", False
            return None, test_column
        if span.startswith("/"):
            return None, False  # an address the application serves, not a file
        if "/" in span:
            span = span.rstrip("/")
            if span in self.all_paths or any(p.endswith("/" + span) for p in self.all_paths):
                # A `.rs` file, or a directory of them, cites tests when
                # one of them holds a test (not trybuild fixtures).
                return None, test_column and self.path_holds_tests(span)
            return "names no such file", False
        segments = span.split("::")
        if segments[0].startswith("rustnative_") and len(segments) > 1:
            scope, segments = [segments[0].replace("_", "-")], segments[1:]
        name, modules = segments[-1], segments[:-1]
        if not SNAKE.match(name) or not all(SNAKE.match(m) for m in modules):
            return None, False
        if test_column:
            if "_" not in name and not modules:
                return None, False
        elif not api and not TEST_NAME.match(name):
            return None, False
        # A module: its whole path is a file, or an inline module there. It
        # cites tests when it holds some.
        whole = self.files_of(segments, scope)
        if whole:
            return None, test_column and self.holds_tests(
                [s for p in whole for s in self.files[p].all()]
            )
        if modules:
            found = [f for _, f in self.holders(modules, scope)]
            if not found:
                return f"names no module {'::'.join(modules)}" + self.where(scope), False
            inline = [f for _, f in self.holders(segments, scope)]
            if inline:
                return None, test_column and self.holds_tests(inline)
        else:
            found = [f for p in self.files if self.in_scope(p, scope) for f in self.files[p].all()]
            if any(name in f.modules for f in found):
                inline = [
                    self.files[p].scopes[path]
                    for p in self.files
                    if self.in_scope(p, scope)
                    for path in self.files[p].scopes
                    if path and path[-1] == name
                ]
                return None, test_column and self.holds_tests(inline)
        if not any(defines(f, name) for f in found):
            return f"names no {kind} or module `{name}`" + self.where(scope), False
        return None, test_column


# A cell that answers with no test: open (`—`) or not applicable (`n/a`).
NO_TEST = re.compile(r"^(—|n/a)(\s|$)")


# The checklist's own rule for rows a document answers: "Rows 2 and 16 are
# answered by a document".
DOCUMENT_ROWS = re.compile(r"Rows?\s+([\d,\sand]+?)\s+(?:is|are)\s+answered\s+by\s+a\s+document")


def table_failures(text, skip, resolver):
    """Each reference that names nothing, and each backend cell that cites
    no test: a cell that is not `—` or `n/a` cites a test (or a module or
    test file holding tests), says `same` of an earlier cell of its row
    that does, or, in a row the document says a document answers, cites a
    document. An `API` name never counts as the test."""
    bad, header = [], []
    document_rows = {
        number
        for listed in DOCUMENT_ROWS.findall(text)
        for number in re.findall(r"\d+", listed)
    }
    for number, cells, is_header in rows(text):
        if is_header:
            header = cells
            continue
        row_cited = False
        for column, cell in list(zip(header, cells))[skip:]:
            scope = resolver.scope_of(column)
            own = resolver.crates_of.get(column)
            cited = False
            for found in SPAN.finditer(cell):
                span = found.group(1)
                # `API `name`` cites an item a row relies on, not a test.
                api = cell[: found.start()].endswith("API ")
                problem, test = resolver.check(span.strip(), scope, True, api, own)
                cited |= test or (
                    cells[0] in document_rows and span.endswith(".md") and resolver.exists(span)
                )
                if problem:
                    bad.append(f"line {number}: `{span}` {problem}")
            same = re.match(r"(the )?same\b", cell) and row_cited
            if own and not (cited or same or NO_TEST.match(cell)):
                bad.append(f"line {number}: the {column} cell cites no test")
            row_cited |= cited
    return bad


def prose_failures(text, resolver):
    bad = []
    for number, line in enumerate(text.splitlines(), 1):
        for span in SPAN.findall(line):
            problem, _ = resolver.check(span.strip(), None, False)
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
        open_rows = [i + 1 for i, cell in enumerate(cells) if re.match(r"—(\s|$)", cell.strip())]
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


def run(root, docs_root, extra=()):
    read = lambda name: (docs_root / name).read_text(encoding="utf-8")
    status = tomllib.loads(read("docs/status.toml"))
    crates_of = {
        backend["name"]: backend["crates"]
        for backend in status.get("backends", {}).values()
        if "crates" in backend
    }
    resolver = Resolver([root, *extra], crates_of)
    bad = []
    for doc, skip in TABLES.items():
        bad += [f"{doc} {problem}" for problem in table_failures(read(doc), skip, resolver)]
    for doc in PROSE:
        bad += [f"{doc} {problem}" for problem in prose_failures(read(doc), resolver)]
    bad += status_failures(status, read(CHECKLIST), read("README.md"), read("BUILD_STATUS.md"))
    return bad


def self_test():
    canary = HERE / "canaries" / "claims"
    # The canary's own Rust files (`canaries/claims/crates/…`) are read
    # beside the repository's.
    bad = run(ROOT, canary, [canary])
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
        "backends.beta: checklist_percent is 100, the checklist says 87",
        # A macro named only in a comment, a suite run only from production
        # code or named only in a comment, and a directory of fixtures
        # (U26 re-review 3, item 3).
        "`planted_probe::macro_test_only_mentioned_in_a_comment` names no test",
        "`planted_suites::suite_called_only_from_production` names no test",
        "`planted_suites::suite_named_only_in_a_comment` names no test",
        "line 11: the Alpha cell cites no test",
        "line 12: the Alpha cell cites no test",
        # A backend cell whose citations all fail cites no test (U26
        # re-review 2, item 1), and neither does one citing only an API.
        "line 7: the Alpha cell cites no test",
        "line 7: the Beta cell cites no test",
        "line 10: the Alpha cell cites no test",
        # A test in a sibling of the module named, one in an uninvoked
        # macro, and a suite no test runs (re-review 2, items 3 to 5).
        "`planted_probe::alpha::lives_in_beta_only` names no test",
        "`planted_probe::macro_only_never_invoked` names no test",
        "`planted_suites::suite_that_no_test_ever_runs` names no test",
        # A missing name under a module that exists (U26 re-review 1, item 1).
        "`platform::tests::a_test_nobody_ever_wrote` names no test",
        "README.md line 9: `platform::nothing_here_at_all`",
        "README.md line 10: `services::totally_made_up_test_name`",
        # A `pub fn` is not a test, unless cited as API `name`.
        "line 8: `native_window_handle` names no test",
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
