#!/usr/bin/env python3
"""Formats every package of the workspace, or checks that each is formatted.

Usage: python3 -I tools/gate/format.py [--check | --self-test]

`cargo fmt --all` hands `rustfmt` the files of every target in one command
line. Windows ends one at 32767 characters, and with a folder such as
`C:\\Users\\name\\Projects\\RustNative` before each of some 370 files that is
too few: "The filename or extension is too long" (os error 206). So this asks
`cargo metadata` for the packages, as `--all` does, and calls `cargo fmt`
for as many at a time as fit. `--check` changes nothing and exits 1 when a
file is not formatted. `--self-test` plants one in a workspace of its own.
"""
import concurrent.futures
import json
import pathlib
import subprocess
import sys
import tempfile

# Far below Windows' 32767: rustfmt's own path and options come beside it,
# and shorter lines let the calls run side by side.
LIMIT = 8000


def batches(packages, limit=LIMIT):
    """The packages' names, in groups whose target files fit into one line."""
    groups, length = [], limit
    for package in packages:
        files = sum(len(target["src_path"]) + 3 for target in package["targets"])
        if length + files > limit:
            groups.append([])
            length = 0
        groups[-1].append(package["name"])
        length += files
    return groups


def cargo(root, *args):
    return subprocess.run(["cargo", *args], cwd=root, capture_output=True, encoding="utf-8", errors="replace")


def run(root, check, limit=LIMIT):
    """Exit code and output of formatting, or checking, all of `root`."""
    found = cargo(root, "metadata", "--no-deps", "--format-version", "1")
    if found.returncode:
        return found.returncode, found.stderr
    packages = json.loads(found.stdout)["packages"]
    if not packages:
        return 1, "error: no package to format"
    # All of them, also those a workspace leaves out by default.
    tail = ["--", "--check"] if check else []
    calls = [["fmt", *(word for name in group for word in ("-p", name)), *tail] for group in batches(packages, limit)]
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        done = list(pool.map(lambda call: cargo(root, *call), calls))
    code = next((one.returncode for one in done if one.returncode), 0)
    said = "".join(one.stdout + one.stderr for one in done)
    return code, said or f"format: {len(packages)} packages in {len(calls)} calls"


def self_test():
    many = [{"name": f"p{n}", "targets": [{"src_path": "x" * 97}] * 7} for n in range(100)]
    groups = batches(many)
    assert [name for group in groups for name in group] == [one["name"] for one in many], "a package is left out"
    assert len(groups) > 1 and all(len(group) * 700 <= LIMIT for group in groups), "a call is too long"
    # One that is too long by itself still has its turn.
    assert batches(many[:2], 10) == [["p0"], ["p1"]]
    with tempfile.TemporaryDirectory() as folder:
        root = pathlib.Path(folder)
        (root / "Cargo.toml").write_text('[workspace]\nresolver = "3"\nmembers = ["*/"]\n', encoding="utf-8")
        for name in ("first", "last"):
            (root / name / "src").mkdir(parents=True)
            (root / name / "tests").mkdir()
            manifest = f'[package]\nname = "{name}"\nversion = "0.0.0"\nedition = "2024"\n'
            (root / name / "Cargo.toml").write_text(manifest, encoding="utf-8")
            (root / name / "src" / "lib.rs").write_text("pub fn one() {}\n", encoding="utf-8")
            (root / name / "tests" / "all.rs").write_text("#[test]\nfn two() {}\n", encoding="utf-8")
        code, said = run(root, True, 1)
        assert code == 0, f"formatted files are refused: {said}"
        for planted in ("first/src/lib.rs", "last/tests/all.rs"):
            before = (root / planted).read_text(encoding="utf-8")
            (root / planted).write_text(before.replace("() {}", "( ) { }"), encoding="utf-8")
            code, said = run(root, True, 1)
            assert code and pathlib.Path(planted).name in said, f"{planted} is taken for formatted: {said}"
            code, said = run(root, False, 1)
            assert code == 0 and (root / planted).read_text(encoding="utf-8") == before, f"{planted}: not formatted: {said}"
        (root / "last" / "Cargo.toml").write_text("[package]\n", encoding="utf-8")
        assert run(root, True, 1)[0], "a workspace that cannot be read is taken for formatted"
    print("format self-test: ok")


if __name__ == "__main__":
    arguments = sys.argv[1:]
    if arguments == ["--self-test"]:
        self_test()
    elif arguments in ([], ["--check"]):
        code, said = run(pathlib.Path(__file__).resolve().parents[2], bool(arguments))
        # A diff may hold letters that a pipe on Windows does not.
        sys.stdout.reconfigure(errors="backslashreplace")
        print(said)
        sys.exit(code)
    else:
        sys.exit(__doc__)
