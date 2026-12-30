"""Check that every feature combination builds, two features deep (U1).

    python3 -I tools/gate/features.py [--every-depth] [--minutes N] <PACKAGE... | --except PACKAGE...>
        runs `cargo check -p PACKAGE --no-default-features --features ...` for
        no feature, each feature (`default` is one), each two, and all of
        them, once for every different set that comes to. With
        `--every-depth`, every number of them (weekly). All share the one
        target folder. With `--minutes`, no check starts after N minutes and
        the exit code is 75: the same command goes on from there, as cargo
        does not check again what is fresh.
    python3 -I tools/gate/features.py --self-test

What `cargo hack check --feature-powerset --depth 2 --no-dev-deps` does,
without the tool: one package at a time, so no other member turns a feature
on, and never with the features of its dev-dependencies, which resolver 2 and
later leave out of a `cargo check` of the library and the programs.
"""

import argparse
import itertools
import json
import pathlib
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
UNFINISHED = 75


def combinations(features, every_depth=False):
    """The feature sets to check, without those that enable the same things."""

    def enabled(names):
        everything, todo = set(), list(names)
        while todo:
            name = todo.pop()
            if name not in everything:
                everything.add(name)
                todo += features.get(name, [])
        return frozenset(everything)

    names = sorted(features)
    sizes = range(len(names) if every_depth else 3)
    sets = [c for size in sizes for c in itertools.combinations(names, size)] + [tuple(names)]
    found = {}
    for chosen in sets:
        found.setdefault(enabled(chosen), chosen)
    return list(found.values())


def metadata(root):
    command = ["cargo", "metadata", "--no-deps", "--format-version", "1"]
    data = json.loads(subprocess.run(command, cwd=root, check=True, stdout=subprocess.PIPE).stdout)
    return {package["name"]: package["features"] for package in data["packages"]}


def check(root, packages, every_depth=False, minutes=None, output=None, target=None):
    """The combinations that do not build, and how many were not reached."""
    todo = [(name, chosen) for name, features in packages.items() for chosen in combinations(features, every_depth)]
    started, failed = time.monotonic(), []
    for at, (name, chosen) in enumerate(todo):
        if minutes is not None and time.monotonic() - started >= minutes * 60:
            return failed, len(todo) - at
        command = ["cargo", "check", "-p", name, "--no-default-features", "--features", ",".join(chosen)]
        if target is not None:
            command += ["--target-dir", target]
        before = time.monotonic()
        passed = subprocess.run(command, cwd=root, stdout=output, stderr=output).returncode == 0
        took = time.monotonic() - before
        if output is None:
            print(f"== {at + 1}/{len(todo)} {name} [{' '.join(chosen)}] {'ok' if passed else 'FAIL'} {took:.1f} s", flush=True)
        if not passed:
            failed.append((name, chosen))
    return failed, 0


def self_test():
    features = {"default": ["a"], "a": [], "b": ["c"], "c": [], "d": ["dep:x"]}
    found = combinations(features)
    assert () in found and ("a", "b") in found and ("a", "b", "c", "d", "default") in found, found
    assert ("b", "c") not in found and ("a", "default") not in found, found
    deeper = set(combinations(features, every_depth=True)) - set(found)
    assert deeper == {("a", "b", "d"), ("a", "c", "d"), ("b", "d", "default"), ("c", "d", "default")}, deeper

    # A member that builds only with a feature its dev-dependency turns on,
    # and with `alone` only beside `other`: each is reported, nothing else.
    files = {
        "Cargo.toml": '[workspace]\nresolver = "3"\nmembers = ["low", "high"]\n',
        "low/Cargo.toml": '[package]\nname = "low"\nversion = "0.0.0"\nedition = "2024"\n[features]\nextra = []\n',
        "low/src/lib.rs": '#[cfg(feature = "extra")]\npub struct Extra;\n',
        "high/Cargo.toml": '[package]\nname = "high"\nversion = "0.0.0"\nedition = "2024"\n'
        '[features]\nalone = []\nother = []\nextra = ["low/extra"]\n'
        '[dependencies]\nlow = { path = "../low" }\n'
        '[dev-dependencies]\nlow = { path = "../low", features = ["extra"] }\n',
        "high/src/lib.rs": '#[cfg(all(feature = "alone", not(feature = "other")))]\ncompile_error!("needs other");\n'
        '#[cfg(feature = "alone")]\npub use low::Extra;\n',
    }
    with tempfile.TemporaryDirectory() as folder:
        root = pathlib.Path(folder)
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        packages = metadata(root)
        target = str(root / "target")
        failed, left = check(root, packages, output=subprocess.DEVNULL, target=target)
        assert left == 0 and failed == [("high", ("alone",)), ("high", ("alone", "extra")), ("high", ("alone", "other"))], failed
        assert check(root, packages, minutes=0) == ([], 10), "stops, and says how much is left"

    # Every member left out: nothing to check is a mistake, not a success.
    command = [sys.executable, "-I", __file__, "--except", *metadata(ROOT)]
    assert subprocess.run(command, stderr=subprocess.DEVNULL).returncode == 2, "nothing to check"
    print("features self-test: ok")
    return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("packages", nargs="*")
    parser.add_argument("--except", dest="without", action="store_true", help="every member but these")
    parser.add_argument("--every-depth", action="store_true", help="every set of features, not two deep")
    parser.add_argument("--minutes", type=float)
    parser.add_argument("--self-test", action="store_true")
    options = parser.parse_args()
    if options.self_test:
        return self_test()
    members = metadata(ROOT)
    unknown = [name for name in options.packages if name not in members]
    if unknown or not options.packages:
        parser.error(f"not a package of the workspace: {', '.join(unknown)}" if unknown else "name the packages")
    chosen = {name: f for name, f in members.items() if (name in options.packages) != options.without}
    if not chosen:
        parser.error("nothing to check")
    failed, left = check(ROOT, chosen, options.every_depth, options.minutes)
    for name, features in failed:
        print(f"failed: {name} with [{' '.join(features)}]")
    if left:
        print(f"features: {left} combinations left; run the same command again")
    return 1 if failed else UNFINISHED if left else 0


if __name__ == "__main__":
    sys.exit(main())
