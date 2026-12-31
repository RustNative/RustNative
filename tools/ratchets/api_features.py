#!/usr/bin/env python3
"""With which features a crate's public API is described (Task 1.12).

Usage: python3 -I tools/ratchets/api_features.py [CRATE | --self-test]

docs.rs and the snapshots in `docs/api/crates/` show the same API, as both
take it from the crate's `[package.metadata.docs.rs]`: its `features`, over
the default ones, and its `default-target`. With CRATE, prints that as
arguments for `cargo public-api`.

Without one, checks that no crate has a feature that neither shows. A feature
is on by default, or named there, or turned on by one that is; or it is for
tests alone and named in `[package.metadata.rustnative]` as `not-api`.
All features of a crate build together (`tools/gate/features.py`), so one
description holds them all.
"""
import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]


def shown(features, chosen):
    """The features that are on with the default ones and `chosen`."""
    found, todo = set(), ["default", *chosen]
    while todo:
        name = todo.pop()
        if name in features and name not in found:
            found.add(name)
            todo += features[name]
    return found


def tables(package):
    metadata = package.get("metadata") or {}
    return metadata.get("docs", {}).get("rs", {}), metadata.get("rustnative", {}).get("not-api", [])


def arguments(package):
    docs, _ = tables(package)
    found = []
    if docs.get("features"):
        found += ["--features", ",".join(docs["features"])]
    if "default-target" in docs:
        found += ["--target", docs["default-target"]]
    return found


def wrong(package):
    """What is wrong with one crate's two lists."""
    name, features = package["name"], package["features"]
    docs, not_api = tables(package)
    chosen = docs.get("features", [])
    bad = [f"{name}: there is no feature `{feature}`" for feature in [*chosen, *not_api] if feature not in features]
    on = shown(features, chosen)
    bad += [f"{name}: `{feature}` is `not-api` and shown all the same" for feature in not_api if feature in on]
    bad += [
        f"{name}: no snapshot and no page of docs.rs shows `{feature}`: name it in `[package.metadata.docs.rs]`,"
        " or as `not-api` where it is for tests alone"
        for feature in sorted(set(features) - on - set(not_api) - {"default"})
    ]
    return bad


def crates():
    command = ["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"]
    data = json.loads(subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout)
    folder = ROOT / "crates"
    return {p["name"]: p for p in data["packages"] if pathlib.Path(p["manifest_path"]).is_relative_to(folder)}


def self_test():
    features = {"default": ["a"], "a": ["dep:x"], "b": ["c"], "c": ["other/y"], "probe": []}

    def package(chosen, not_api, **more):
        metadata = {"docs": {"rs": {"features": chosen, **more}}, "rustnative": {"not-api": not_api}}
        return {"name": "it", "features": features, "metadata": metadata}

    assert wrong(package(["b"], ["probe"])) == [], "`c` comes with `b`"
    assert [w.split("`")[1] for w in wrong({"name": "it", "features": features, "metadata": None})] == ["b", "c", "probe"]
    assert wrong({"name": "it", "features": {}, "metadata": None}) == []
    assert wrong(package(["b", "gone"], ["probe"])) == ["it: there is no feature `gone`"]
    assert wrong(package(["b", "probe"], ["probe"])) == ["it: `probe` is `not-api` and shown all the same"]
    assert arguments(package(["b", "c"], [], **{"default-target": "t"})) == ["--features", "b,c", "--target", "t"]
    assert arguments({"name": "it", "features": features, "metadata": None}) == []
    print("self-test ok: a feature that is not shown, not there, or for tests and shown is reported")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    members = crates()
    if len(argv) == 1 and argv[0] in members:
        print(*arguments(members[argv[0]]))
        return 0
    if argv:
        print(__doc__)
        return 2
    bad = [line for package in members.values() for line in wrong(package)]
    print("\n".join(bad) or f"api features: the API of {len(members)} crates is shown with every feature that has one")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
