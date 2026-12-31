#!/usr/bin/env python3
"""With which features a crate's public API is described (Task 1.12).

Usage: python3 -I tools/ratchets/api_features.py [CRATE [--default] | --self-test]

docs.rs and the snapshots in `docs/api/crates/` show the same API, as both
take it from the crate's `[package.metadata.docs.rs]`: its `features`, over
the default ones, and its `default-target`. With CRATE, prints that as
arguments for `cargo public-api`.

Such a snapshot does not say what who takes the default features gets. For a
crate with more, `--default` prints the first line of a second file,
`docs/api/features/`, which `public-api.sh` fills with what differs between
the two; for another crate it prints nothing.

Without CRATE, checks that no crate has a feature that neither shows. A feature
is on by default, or named there, or turned on by one that is; or it is for
tests alone and named in `[package.metadata.public-api]` as `not-api`.
All features of a crate build together (`tools/gate/features.py`), so one
description holds what each adds. What is there only without a feature stands
in the second file.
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
    return metadata.get("docs", {}).get("rs", {}), metadata.get("public-api", {}).get("not-api", [])


def arguments(package):
    docs, _ = tables(package)
    found = []
    if "default-target" in docs:
        found += ["--target", docs["default-target"]]
    # Last: `public-api.sh` cuts them off for the default ones.
    if docs.get("features"):
        found += ["--features", ",".join(docs["features"])]
    return found


def heading(package):
    """What says which features are on by default, where docs.rs shows more."""
    docs, _ = tables(package)
    if not docs.get("features"):
        return []
    on = sorted(shown(package["features"], []) - {"default"})
    more = sorted(shown(package["features"], docs["features"]) - {"default"} - set(on))
    return [f"# On by default: {', '.join(on) or 'none'}. Shown as well: {', '.join(more) or 'none'}."]


def wrong(package):
    """What is wrong with one crate's two lists."""
    name, features = package["name"], package["features"]
    docs, not_api = tables(package)
    chosen = docs.get("features", [])
    bad = [f"{name}: there is no feature `{feature}`" for feature in [*chosen, *not_api] if feature not in features]
    bad += [
        f"{name}: `{key}` in `[package.metadata.docs.rs]`: the snapshot would not show what docs.rs does"
        for key in ("no-default-features", "all-features")
        if docs.get(key)
    ]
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
        metadata = {"docs": {"rs": {"features": chosen, **more}}, "public-api": {"not-api": not_api}}
        return {"name": "it", "features": features, "metadata": metadata}

    assert wrong(package(["b"], ["probe"])) == [], "`c` comes with `b`"
    assert [w.split("`")[1] for w in wrong({"name": "it", "features": features, "metadata": None})] == ["b", "c", "probe"]
    assert wrong({"name": "it", "features": {}, "metadata": None}) == []
    assert wrong(package(["b", "gone"], ["probe"])) == ["it: there is no feature `gone`"]
    assert wrong(package(["b", "probe"], ["probe"])) == ["it: `probe` is `not-api` and shown all the same"]
    assert arguments(package(["b", "c"], [], **{"default-target": "t"})) == ["--target", "t", "--features", "b,c"]
    assert arguments({"name": "it", "features": features, "metadata": None}) == []
    assert wrong(package(["b"], ["probe"], **{"no-default-features": True}))[0].startswith("it: `no-default-features`")
    assert heading(package(["b"], [])) == ["# On by default: a. Shown as well: b, c."]
    assert heading(package([], ["probe"])) == [], "nothing more is shown: one file is enough"
    fewer = {**package(["b"], []), "features": {**features, "default": []}}
    assert heading(fewer) == ["# On by default: none. Shown as well: b, c."], "a feature that is no default any more"
    print("self-test ok: a feature that is not shown, not there, or for tests and shown is reported")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    members = crates()
    if argv and argv[0] in members and argv[1:] in ([], ["--default"]):
        print(*(heading if argv[1:] else arguments)(members[argv[0]]))
        return 0
    if argv:
        print(__doc__)
        return 2
    bad = [line for package in members.values() for line in wrong(package)]
    print("\n".join(bad) or f"api features: the API of {len(members)} crates is shown with every feature that has one")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
