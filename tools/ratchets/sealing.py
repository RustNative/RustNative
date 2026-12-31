#!/usr/bin/env python3
"""The public-API ratchets over the snapshots in `docs/api/crates/` (Task 1.12).

Usage: python3 -I tools/ratchets/sealing.py [--update | --self-test]

The snapshots are `cargo public-api --simplified` output, one per published
crate, which CI's `public-api` job regenerates. Two checks:

1. **Sealing.** A `pub enum` not marked `#[non_exhaustive]` cannot gain a
   variant, and a `pub trait` without a `Sealed` supertrait (the convention:
   a trait in a private module) cannot gain a method, without breaking
   users. Each such item is a row of `docs/api/sealing-audit.md` with the
   decision made about it (`pending`, `exhaustive` — deliberately complete,
   like `PointerPhase` — or `open` — users implement it). An unsealed item
   with no row fails: decide, then add the row (or seal it).
2. **String errors** (Task 2.4 step 2). A public signature returning
   `Result<…, alloc::string::String>` gives callers nothing to match on.
   None is allowed. `string_errors.py` says the same of the sources, on
   every machine; the snapshots have it from the compiler, which sees
   through a macro and knows what is reachable.

A row that no longer matches the snapshots (the item was sealed) fails
too, so the audit only ever shrinks: `--update` removes such rows and never
adds one — except that, while the audit has no rows yet, it writes one
`pending` row per unsealed item (the first snapshot's seeding).
`--self-test` runs the checks over the canary in
`canaries/public-api/` and fails unless each planted item is rejected.
"""
import pathlib
import re
import sys

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SNAPSHOTS = "docs/api/crates"
AUDIT = "docs/api/sealing-audit.md"
ITEM = re.compile(r"^(?P<attrs>(?:#\[[^\]]*\]\s*)*)pub (?:unsafe )?(?P<kind>enum|trait) (?P<path>\w+(?:::\w+)*)(?P<rest>.*)$")
RESULT = re.compile(r"\bResult<")


def string_errors(text):
    """How many `Result<T, E>` in `text` have `alloc::string::String` as E:
    the second of exactly two arguments at the Result's own depth, so a
    String nested in T (`Result<HashMap<K, String>, E>`) or the T of a
    one-argument alias (`io::Result<String>`) is not one."""
    count = 0
    for found in RESULT.finditer(text):
        depth, start, arguments = 1, found.end(), []
        for at in range(found.end(), len(text)):
            char = text[at]
            if char in "<([":
                depth += 1
            elif char in ">)]" and text[at - 1] != "-":  # not the `->` of a fn type
                depth -= 1
                if depth == 0:
                    arguments.append(text[start:at])
                    break
            elif char == "," and depth == 1:
                arguments.append(text[start:at])
                start = at + 1
        # A one-argument alias (`std::io::Result<String>`) fixes its own
        # error type: its argument is the value, not the error.
        count += len(arguments) == 2 and arguments[1].strip() == "alloc::string::String"
    return count
ROW = re.compile(r"^\| `(?P<item>[^`]+)` \| (?P<kind>enum|trait) \| (?P<decision>[a-z]+) \| (?P<why>.*) \|$")
DECISIONS = ("pending", "exhaustive", "open")
AUDIT_HEADER = """\
# Sealing audit

Every public enum that is not `#[non_exhaustive]` and every public trait
without a `Sealed` supertrait, from the public-API snapshots in
`docs/api/crates/` (Task 1.12). Adding a variant to such an enum, or a
method to such a trait, breaks users; each item here has a decision:

- `exhaustive` — complete by design (a new case would be a breaking change
  anyway, as with `PointerPhase`);
- `open` — users implement it, so it stays unsealed;
- `pending` — not yet decided.

`tools/ratchets/sealing.py` fails on an unsealed item with no row here, and
on a row whose item is no longer unsealed. Change a decision by editing its
row; seal an item by marking it `#[non_exhaustive]` or adding the `Sealed`
supertrait, then remove its row (`--update`).

| Item | Kind | Decision | Why |
|---|---|---|---|
"""


def unsealed(text):
    """(item, kind) for each unsealed enum and trait in a snapshot."""
    found = []
    for line in text.splitlines():
        match = ITEM.match(line.strip())
        if not match:
            continue
        kind, attrs, rest = match["kind"], match["attrs"], match["rest"]
        if kind == "enum" and "non_exhaustive" in attrs:
            continue
        if kind == "trait" and re.search(r"\bSealed\b", rest):
            continue
        found.append((match["path"], kind))
    return found


def snapshots(root):
    return {path.stem: path.read_text(encoding="utf-8") for path in sorted((root / SNAPSHOTS).glob("*.txt"))}


def audit_rows(root):
    path = root / AUDIT
    if not path.exists():
        return {}
    rows = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        match = ROW.match(line)
        if match:
            rows[match["item"]] = (match["kind"], match["decision"], match["why"])
    return rows


def check(root, update=False):
    crates = snapshots(root)
    if not crates:
        print(f"no snapshots in {SNAPSHOTS}: CI's public-api job generates them")
        return 1
    bad = []
    current = {}
    for text in crates.values():
        current.update(dict(unsealed(text)))
    rows = audit_rows(root)
    seeding = update and not rows
    for item, (kind, decision, _) in rows.items():
        if decision not in DECISIONS:
            bad.append(f"{AUDIT}: `{item}` has decision {decision!r}, not one of {DECISIONS}")
    new = sorted(set(current) - set(rows))
    gone = sorted(set(rows) - set(current))
    if not seeding:
        bad += [f"unsealed {current[item]} `{item}` has no row in {AUDIT}: seal it, or decide and add the row" for item in new]
    if not update:
        bad += [f"{AUDIT}: `{item}` is no longer unsealed: remove its row (--update)" for item in gone]
    if update:
        keep = {item: row for item, row in rows.items() if item in current}
        if seeding:
            keep = {item: (kind, "pending", "") for item, kind in current.items()}
        body = "".join(f"| `{item}` | {kind} | {decision} | {why} |\n" for item, (kind, decision, why) in sorted(keep.items()))
        (root / AUDIT).write_text(AUDIT_HEADER + body, encoding="utf-8", newline="\n")

    for name, text in crates.items():
        if count := string_errors(text):
            bad.append(f"{name}: {count} public signatures return Result<_, String>, none may")
    pending = sum(decision == "pending" for _, decision, _ in audit_rows(root).values())
    print("\n".join(bad) or f"public API: {len(crates)} snapshots, every unsealed item has its row ({pending} pending), no Result<_, String>")
    return 1 if bad else 0


def self_test():
    canary = HERE / "canaries" / "public-api"
    import contextlib
    import io

    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = check(canary)
    reported = out.getvalue().splitlines()
    expected = [
        "unsealed enum `canary::NewChoice`",
        "unsealed trait `canary::NewHook`",
        "unsealed trait `canary::NewPromise`",
        "`canary::GoneSince` is no longer unsealed",
        "canary: 2 public signatures return Result<_, String>, none may",
    ]
    missed = [want for want in expected if not any(want in line for line in reported)]
    if code != 1 or missed or len(reported) != len(expected):
        print("SELF-TEST FAILED: the canary was not rejected exactly")
        print("expected:", *expected, sep="\n  ")
        print("reported:", *reported, sep="\n  ")
        return 1
    print(f"self-test ok: the canary's {len(expected)} planted items were rejected")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if argv in ([], ["--update"]):
        return check(ROOT, update=argv == ["--update"])
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
