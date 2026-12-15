#!/usr/bin/env python3
"""Counts declared source patterns per crate and fails when a count rises.

Usage: python3 -I tools/ratchets/count.py [--update | --self-test]

Every crate under `crates/` must have a `[crates."<name>"]` table in
`ratchets.toml` with a limit for every pattern. A count above its limit, or
a crate or pattern with no limit, fails (exit 1) and prints
`crate pattern current limit`. `--update` lowers limits to the current
counts and never raises one; it also writes a table for a crate that has
none, at its current counts, so adding a crate is a visible diff to that
file. `--self-test` runs the counter over the committed canary under
`canaries/`, whose library code holds a known number of each pattern, and
fails unless every pattern is counted exactly and the check rejects it.

Only library code is counted: files under `tests/`, `benches/`, `fuzz/` and
`device_tests/`, files named `tests.rs` or ending in `_tests.rs` or
`_integration.rs`, and everything from a line starting with `#[cfg(test)]`
(at column 0) to the end of its file are skipped. Patterns are matched
against the remaining text as a whole, so one may span lines.
"""
import pathlib
import re
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SKIP_PARTS = {"tests", "benches", "device_tests", "fuzz", "target"}
SKIP_SUFFIXES = ("_integration.rs", "_tests.rs")
HEADER = """\
# Counted-pattern ratchets: per-crate ceilings on library-code occurrences.
# Checked by `python3 -I tools/ratchets/count.py` in CI's lint job. Lower a
# limit only with `--update` (which never raises one); see count.py's docs
# for what is counted.
"""


def library_text(path):
    lines = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("#[cfg(test)]"):
            break
        lines.append(line)
    return "\n".join(lines)


def library_texts(crate_dir):
    texts = []
    for path in sorted((crate_dir / "src").rglob("*.rs")):
        rel = path.relative_to(crate_dir)
        if (
            SKIP_PARTS & set(rel.parts)
            or path.name.endswith(SKIP_SUFFIXES)
            or path.name == "tests.rs"
        ):
            continue
        texts.append(library_text(path))
    return texts


def check(root, conf, update):
    """Returns (failed, rows); with `update`, lowers `conf`'s limits in place."""
    patterns = {name: re.compile(rx) for name, rx in conf["patterns"].items()}
    crates = conf.setdefault("crates", {})
    failed, rows = False, []
    for crate_dir in sorted(p for p in (root / "crates").iterdir() if (p / "src").is_dir()):
        texts = library_texts(crate_dir)
        limits = crates.get(crate_dir.name)
        if limits is None:
            limits = {}
            if update:
                crates[crate_dir.name] = limits
        for name, regex in patterns.items():
            current = sum(len(regex.findall(text)) for text in texts)
            limit = limits.get(name)
            if limit is None:
                if update:
                    limits[name] = current
                    print(f"NEW   {crate_dir.name:28} {name:12} {current:5}")
                else:
                    failed = True
                    print(f"NOLIM {crate_dir.name:28} {name:12} {current:5} (no limit in ratchets.toml)")
            elif current > limit:
                failed = True
                print(f"RISE  {crate_dir.name:28} {name:12} {current:5} > {limit}")
            elif current < limit and update:
                limits[name] = current
            rows.append((crate_dir.name, name, current, limit))
    return failed, rows


def write(path, conf):
    out = [HEADER, "[patterns]"]
    for name, rx in conf["patterns"].items():
        assert "'" not in rx and "\n" not in rx, f"pattern {name} cannot be a TOML literal string"
        out.append(f"{name} = '{rx}'")
    for crate, limits in sorted(conf["crates"].items()):
        out.append(f'\n[crates."{crate}"]')
        out += [f"{k} = {v}" for k, v in limits.items()]
    path.write_text("\n".join(out) + "\n", encoding="utf-8", newline="\n")


# What the canary's library code holds, per pattern. Two `allow`s (one bare
# and multi-line, one with its reason on a later line) prove that a reason
# is looked for across lines.
EXPECTED = {
    "unsafe": 1,
    "allow": 2,
    "allow_bare": 1,
    "expect_attr": 1,
    "unwrap": 1,
    "expect": 1,
    "panic": 1,
    "let_ignore": 1,
}


def self_test():
    conf = tomllib.loads((HERE / "ratchets.toml").read_text(encoding="utf-8"))
    if set(conf["patterns"]) != set(EXPECTED):
        print(f"SELF-TEST FAILED: the canary covers {sorted(EXPECTED)}, ratchets.toml declares {sorted(conf['patterns'])}")
        return 1
    # The real patterns, each against a limit one below the canary's count:
    # every one must be reported as a rise, at exactly the expected count.
    conf["crates"] = {"canary": {name: n - 1 for name, n in EXPECTED.items()}}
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
