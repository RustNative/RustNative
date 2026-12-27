#!/usr/bin/env python3
"""Counts declared source patterns per member and fails when a count rises.

Usage: python3 -I tools/ratchets/count.py [--update | --self-test]

Every member (below) must have a table in `ratchets.toml` with a limit for
every pattern. A count above its limit, or a member or pattern with no
limit, fails (exit 1) and prints `member pattern current limit`. `--update`
lowers limits to the current counts and never raises one; it also writes a
table for a member that has none, at its current counts, so adding a crate
or example is a visible diff to that file. `--self-test` runs the counter
over the committed canary under `canaries/`, whose library code holds a
known number of each pattern, and fails unless every pattern is counted
exactly and the check rejects it.

Members are every directory with a `src/` under `crates/` (tables
`[crates."<name>"]`) and under `examples/` (`[examples."<name>"]`). Only
library code is counted: `src/**/*.rs` and `build.rs`, except files under
`tests/`, `benches/`, `fuzz/` and `device_tests/`, files named `tests.rs` or
ending in `_tests.rs` or `_integration.rs`, files with `#![cfg(test)]`, and
each item under `#[cfg(test)]` or `#[cfg(all(.., test, ..))]` wherever it
stands, with the file of a test-only `mod x;` (see `library_text`): the
code around such an item is counted.
Patterns are matched against the remaining text as a whole, so one may span
lines; the two `allow` patterns also see an `allow(` inside `cfg_attr(..)`.
"""
import pathlib
import re
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SKIP_PARTS = {"tests", "benches", "device_tests", "fuzz", "target"}
SKIP_SUFFIXES = ("_integration.rs", "_tests.rs")
# The ratcheted members: each directory with a `src/` under these has a
# table in its section of ratchets.toml.
SECTIONS = ("crates", "examples")
HEADER = """\
# Counted-pattern ratchets: per-member ceilings on library-code occurrences,
# for every crate under `crates/` and every example under `examples/`.
# Checked by `tools/gate/gate.sh lint` (which runs `python3 -I
# tools/ratchets/count.py --self-test` and then `count.py`; CI's lint job
# runs the gate). Lower a limit only with `--update` (which never raises
# one); see count.py's docs for what is counted.
"""

# `#[cfg(test)]` and `#[cfg(all(.., test, ..))]` make the next item
# test-only; `not(test)`, `any(test, ..)` and a string holding the word
# (`feature = "test-utils"`) do not.
TEST_CFG = re.compile(
    r"#\[cfg\((?:test|all\((?:(?!not\(test\))[^\]])*(?<![\"\w-])test(?![\"\w-])[^\]]*\))\)\]"
)


def _ident_before(text, i):
    return i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")


def _skip_literal(text, i):
    """If `text[i]` starts a comment, string or char literal, returns the
    index just past it; otherwise returns `i`."""
    if text.startswith("//", i):
        j = text.find("\n", i)
        return len(text) if j < 0 else j
    if text.startswith("/*", i):
        depth, j = 1, i + 2
        while j < len(text) and depth:
            if text.startswith("/*", j):
                depth, j = depth + 1, j + 2
            elif text.startswith("*/", j):
                depth, j = depth - 1, j + 2
            else:
                j += 1
        return j
    if _ident_before(text, i):
        return i
    raw = re.match(r'[bc]?r(#*)"', text[i : i + 300])
    if raw:
        end = text.find('"' + raw.group(1), i + raw.end())
        return len(text) if end < 0 else end + 1 + len(raw.group(1))
    plain = re.match(r'[bc]?"', text[i : i + 2])
    if plain:
        j = i + plain.end()
        while j < len(text) and text[j] != '"':
            j += 2 if text[j] == "\\" else 1
        return j + 1
    char = re.match(r"b?'(?:\\u\{[0-9a-fA-F]+\}|\\.|[^\\'])'", text[i : i + 14])
    if char:
        return i + char.end()
    return i


def _inside_literal(text, start, at):
    """Whether `at` lies inside a comment or literal, scanning from `start`
    (a point outside any)."""
    i = start
    while i < at:
        j = _skip_literal(text, i)
        if j == i:
            i += 1
        elif j > at:
            return True
        else:
            i = j
    return False


def _first_on_line(text, i):
    """Whether only spaces stand between the line's start and `i`."""
    return text[text.rfind("\n", 0, i) + 1 : i].strip() == ""


def _item_end(text, i):
    """The index just past the element starting at `i`: past any further
    attributes, to the `;` or `,` that ends it at depth 0, or to the brace
    that closes its body (and a `;` straight after it, as in `use a::{b};`).
    An element with no end of its own (a tail expression, or the last field,
    variant or arm before its enclosing closer) ends at that closer, which
    is not consumed. Angle brackets of generics count as depth, so the
    commas of `HashMap<K, V>` do not end a field; this reads `<` only
    straight after a name or `::`, and `>` straight after a non-space other
    than `-` or `=`, or first on its line (rustfmt's closer of a long
    generic). Only a `,` asks whether a generic is open: a `;` cannot stand
    inside generic arguments outside `[T; N]`, whose brackets are depth, so
    a depth-0 `;` ends the element whatever `<` came before (`x<y;`). A
    depth-0 comma that is not an element's end (a closure's `|a, b|`) cuts
    too little, which counts more, never less."""
    depth = angle = 0
    while i < len(text):
        j = _skip_literal(text, i)
        if j != i:
            i = j
            continue
        c = text[i]
        before = text[i - 1] if i else " "
        if c in "([{":
            depth += 1
        elif c in ")]}":
            if depth == 0:
                return i
            depth -= 1
            if depth == 0 and c == "}":
                k = i + 1
                while k < len(text) and text[k] in " \t\r\n":
                    k += 1
                return k + 1 if text.startswith(";", k) else i + 1
        elif c == "<" and (before.isalnum() or before in "_:"):
            angle += 1
        elif c == ">" and angle and before not in "-=" and (
            not before.isspace() or _first_on_line(text, i)
        ):
            angle -= 1
        elif depth == 0 and (c == ";" or (c == "," and not angle)):
            return i + 1
        i += 1
    return i


MOD_DECL = re.compile(r"^\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;\s*$")


def library_text(path, test_modules=None):
    """The file's text without its test-only items. An item under a
    test-only `#[cfg]` is cut out wherever it stands (a one-line `mod x;` or
    `use ..;`, a function in the middle of the file, a module nested at any
    indent) and the code after it is still counted. A file whose inner
    attributes say `#![cfg(test)]` is test-only as a whole."""
    text = path.read_text(encoding="utf-8")
    if re.search(r"^\s*#!\[cfg\(test\)\]", text, re.M):
        return ""
    out, i = [], 0
    while True:
        m = TEST_CFG.search(text, i)
        while m and _inside_literal(text, i, m.start()):
            m = TEST_CFG.search(text, m.end())
        if not m:
            out.append(text[i:])
            return "".join(out)
        out.append(text[i : m.start()])
        end = _item_end(text, m.end())
        declared = MOD_DECL.match(text[m.end() : end])
        if declared and test_modules is not None:
            test_modules.add(_child_module_dir(path) / declared.group(1))
        # The lines it stood on stay, empty, so a place found in what is left
        # has the line number of the file (`string_errors.py`).
        out.append("\n" * text.count("\n", m.start(), end))
        i = end


def _child_module_dir(path):
    """Where the modules `path` declares live: beside it for `lib.rs`,
    `main.rs`, `mod.rs` and `build.rs`, else in the folder named after it."""
    if path.name in ("lib.rs", "main.rs", "mod.rs", "build.rs"):
        return path.parent
    return path.parent / path.stem


def _declaration_order(path):
    """Sorts a file that declares modules before their files: by depth,
    `lib.rs`, `main.rs` and `mod.rs` counting one level up (their modules
    are their siblings)."""
    owns_siblings = path.name in ("lib.rs", "main.rs", "mod.rs")
    return (len(path.parts) - owns_siblings, not owns_siblings, path)


def library_files(member_dir):
    """Each file of the member's library code, with its `library_text`."""
    paths = sorted((member_dir / "src").rglob("*.rs"), key=_declaration_order)
    if (member_dir / "build.rs").is_file():
        paths.append(member_dir / "build.rs")
    # Modules declared by a test-only `mod x;`: their files (`x.rs`, and
    # everything under `x/`) are test code. Parents come before children
    # (`_declaration_order`), so a declaration is seen before its file.
    test_modules = set()
    for path in paths:
        stem = path.parent / path.stem if path.name != "mod.rs" else path.parent
        if any(stem == module or module in stem.parents for module in test_modules):
            continue
        rel = path.relative_to(member_dir)
        if (
            SKIP_PARTS & set(rel.parts)
            or path.name.endswith(SKIP_SUFFIXES)
            or path.name == "tests.rs"
        ):
            continue
        yield path, library_text(path, test_modules)


def library_texts(member_dir):
    return [text for _, text in library_files(member_dir)]


def check(root, conf, update):
    """Returns (failed, rows); with `update`, lowers `conf`'s limits in place."""
    patterns = {name: re.compile(rx) for name, rx in conf["patterns"].items()}
    failed, rows = False, []
    for section in SECTIONS:
        if not (root / section).is_dir():
            continue
        tables = conf.setdefault(section, {})
        for member in sorted(p for p in (root / section).iterdir() if (p / "src").is_dir()):
            texts = library_texts(member)
            label = member.name if section == "crates" else f"{section}/{member.name}"
            limits = tables.get(member.name)
            if limits is None:
                limits = {}
                if update:
                    tables[member.name] = limits
            for name, regex in patterns.items():
                current = sum(len(regex.findall(text)) for text in texts)
                limit = limits.get(name)
                if limit is None:
                    if update:
                        limits[name] = current
                        print(f"NEW   {label:28} {name:12} {current:5}")
                    else:
                        failed = True
                        print(f"NOLIM {label:28} {name:12} {current:5} (no limit in ratchets.toml)")
                elif current > limit:
                    failed = True
                    print(f"RISE  {label:28} {name:12} {current:5} > {limit}")
                elif current < limit and update:
                    limits[name] = current
                rows.append((label, name, current, limit))
    return failed, rows


def write(path, conf):
    out = [HEADER, "[patterns]"]
    for name, rx in conf["patterns"].items():
        assert "'" not in rx and "\n" not in rx, f"pattern {name} cannot be a TOML literal string"
        out.append(f"{name} = '{rx}'")
    for section in SECTIONS:
        for member, limits in sorted(conf.get(section, {}).items()):
            out.append(f'\n[{section}."{member}"]')
            out += [f"{k} = {v}" for k, v in limits.items()]
    path.write_text("\n".join(out) + "\n", encoding="utf-8", newline="\n")


# What the canary's library code holds, per pattern: `lib.rs` (two `allow`s,
# one bare and multi-line, one with its reason on a later line, prove that a
# reason is looked for across lines) and `layouts.rs` (library code after a
# test-only `mod x;`, `use ..;`, function and indented module, a `not(test)`
# item, a bare allow inside `cfg_attr`, a test-only field, variant, match
# arm and tail expression, a `feature = "test-utils"` item, and generics
# closed by a `>` alone on its line or a `<` that is a comparison).
EXPECTED = {
    "unsafe": 2,
    "allow": 3,
    "allow_bare": 2,
    "expect_attr": 2,
    "unwrap": 11,
    "expect": 3,
    "panic": 2,
    "let_ignore": 2,
    "raw_catch": 1,
}


def self_test():
    conf = tomllib.loads((HERE / "ratchets.toml").read_text(encoding="utf-8"))
    if set(conf["patterns"]) != set(EXPECTED):
        print(f"SELF-TEST FAILED: the canary covers {sorted(EXPECTED)}, ratchets.toml declares {sorted(conf['patterns'])}")
        return 1
    # The real patterns, each against a limit one below the canary's count:
    # every one must be reported as a rise, at exactly the expected count.
    conf["crates"] = {"canary": {name: n - 1 for name, n in EXPECTED.items()}}
    conf.pop("examples", None)
    failed, rows = check(HERE / "canaries", conf, update=False)
    counted = {name: current for _, name, current, _ in rows}
    if not failed or counted != EXPECTED:
        print(f"SELF-TEST FAILED: rejected={failed} counted={counted} expected={EXPECTED}")
        return 1
    print(f"self-test ok: the canary's {len(EXPECTED)} patterns were counted exactly and rejected")
    return 0


def main():
    if "--self-test" in sys.argv:
        sys.exit(self_test())
    update = "--update" in sys.argv
    conf_path = HERE / "ratchets.toml"
    conf = tomllib.loads(conf_path.read_text(encoding="utf-8"))
    failed, _ = check(ROOT, conf, update)
    if update:
        write(conf_path, conf)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
