#!/usr/bin/env python3
"""Publishing the crates to crates.io: the order, the checks, the upload.

Usage: python3 -I tools/release/publish.py
           [--check [--tag TAG] | --order | --dry-run | --notes --tag TAG
            | --execute --tag TAG | --self-test]

The order comes from `cargo metadata`: a crate follows every workspace crate
its published manifest names. A dev-dependency with a version is one of
those; one with only a `path` is not, because cargo removes it from the
published manifest. That is how two crates may test each other.

`--check` (the default; `gate.sh lint` runs it, and it compiles nothing)
fails when
- a crate under `crates/` is missing from the order, a package elsewhere is
  not `publish = false`, or a published crate needs one that is not;
- the dependencies form a cycle, or one has a path and no version;
- the crates do not share one version, or one asks for another at any other;
- a crate asks for one that writes Rust code (`writes_code`) without `=`: a
  newer one may write calls that the older crates beside it do not have;
- a crate's `cargo package --list` holds test data (`LEFT_OUT`) or a stray
  file (`STRAY`), or lacks a licence, the README, a target's root file, or a
  file its code names in `include!`, `include_str!`, `include_bytes!` or
  `#[path]`; one of those it cannot read fails too, unless `UNREAD` has it;
- a crate exceeds a crates.io limit, or there is nothing to look at;
- with `--tag`, the version is not the tag's (`v0.1.0`), or `CHANGELOG.md`
  has no notes for it. `--notes` prints those.
Not seen: a crate that writes Rust code without `quote`; a `#[cfg_attr(…, path = "…")]` whose condition holds a `]`; a file
named to another crate's macro (`include_dir!`, `sqlx::migrate!`); what a
build script reads. A `#[path]` in an inline module is read from the wrong
directory if it starts its line, which rustfmt prevents.

`--dry-run` runs `cargo publish --dry-run` once with every crate named, not
once per crate: a crate alone cannot be checked before its dependencies are
on crates.io, but in one run cargo resolves them from the packages it has
just made. Each package is then built from its own files, for the host only.

`--execute` UPLOADS, which cannot be undone. It runs only in `release.yml`'s
`publish-crates` job, for a clean checkout of the tag's commit, on master.
Tag and master are the refs that job's checkout has just fetched: asking
`origin` again would need a credential in a private repository. Before the first upload it looks up every
crate: one already there at this version must have been packaged from this
very commit, and one there at other versions from this repository's history;
any other answer stops the run. It then uploads what is missing, in order,
so the same run can be started again after a failure. When crates.io refuses
for its rate limit, it waits and tries again.
"""
import fnmatch
import hashlib
import io
import json
import os
import pathlib
import posixpath
import re
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[2]
# Test data, by the crate's own top directory (RLS-6).
LEFT_OUT = ("tests", "benches", "proptest-regressions")
LICENSES = ("LICENSE-APACHE", "LICENSE-MIT")
STRAY = ("*.log", "*.stackdump", "*.rej", "*.orig", "*.actual.bmp", ".env", ".env.*")
SIZE_LIMIT = 10_000_000  # crates.io's, for the compressed file; compared uncompressed
# Strings are kept, so code that generates an `include!` is seen; comments go.
STRING_OR_COMMENT = re.compile(r'(?P<keep>\bb?r(#*)".*?"\2|"(?:\\.|[^"\\])*"|\'(?:\\.[^\']*|[^\'\\])\')|//[^\n]*|/\*.*?\*/', re.S)
NAMES_A_FILE = re.compile(r'\binclude(?:_str|_bytes)?\s*!\s*[(\[{]?|\binclude(?:_str|_bytes)?\s+as\b|#\s*!?\s*\[\s*(?:cfg_attr\s*\([^\]]*?,\s*)?path\s*=')
LITERAL = r'(?:r(?P<hash>#*)"(?P<raw>[^"]+)"(?P=hash)|"(?P<plain>[^"\\]+)")'
CONCAT_ENV = r'(?:::)?(?:core::|std::)?concat!\s*\(\s*(?:::)?(?:core::|std::)?env!\s*\(\s*"%s"\s*\)\s*,\s*'
BESIDE = re.compile(rf"\s*{LITERAL}\s*,?\s*[)\]}}]")
FROM_ROOT = re.compile(rf"\s*{CONCAT_ENV % 'CARGO_MANIFEST_DIR'}{LITERAL}\s*,?\s*\)\s*,?\s*[)\]}}]")
GENERATED = re.compile(rf"\s*{CONCAT_ENV % 'OUT_DIR'}")
# Files with an `include` or `#[path]` the check cannot read, and how many. None
# includes anything here: they write such code for an application, but for
# `laws.rs`, whose tests give the formatter a file that has a `#[path]`.
UNREAD = {
    "rustnative-build": {"src/assets.rs": 1, "src/messages.rs": 1},
    "rustnative-cli": {"src/markup/laws.rs": 1},
    "rustnative-macros": {"src/lib.rs": 2},
    "rustnative-markup": {"src/rsx_file.rs": 1},
    "rustnative-server-macros": {"src/lib.rs": 1},
    "rustnative-webgen": {"src/lib.rs": 1},
}
# An inline test module, as rustfmt writes it: it ends at the first closing
# brace with its own indentation.
TEST_MODULE = re.compile(r"^([ \t]*)#\[cfg\(test\)\]\n(?:\1#\[.*\n)*\1(?:pub(?:\(.*?\))? )?mod \w+ \{\n.*?^\1\}\n", re.M | re.S)
RATE_LIMITED = re.compile(r"\bstatus:? 429\b|\b429 Too Many Requests\b", re.I)
RATE_WAIT = 605  # seconds; crates.io's interval for new crates, about ten minutes, is from memory
RATE_TRIES = 12


def needs(package, members):
    """The workspace crates that must be on crates.io before `package`."""
    return {
        dep["name"]
        for dep in package["dependencies"]
        if dep["name"] in members and dep["name"] != package["name"] and not (dep["kind"] == "dev" and dep["req"] == "*")
    }


def publish_order(packages):
    """(names in publishing order, names in or between cycles)."""
    members = {package["name"] for package in packages}
    waiting = {p["name"]: needs(p, members) for p in packages if p["publish"] != []}
    # An unpublished dependency is `graph_problems`' to report, not a cycle.
    waiting = {name: deps & waiting.keys() for name, deps in waiting.items()}
    order = []
    while ready := sorted(name for name, deps in waiting.items() if deps <= set(order)):
        order += ready
        for name in ready:
            del waiting[name]
    # What only waits for a cycle is not part of one.
    while behind := waiting.keys() - set().union(*waiting.values()):
        waiting = {name: deps for name, deps in waiting.items() if name not in behind}
    return order, sorted(waiting)


def writes_code(package):
    """Whether it writes Rust code: a procedural macro, or a library of one."""
    return any("proc-macro" in target["kind"] for target in package["targets"]) or any(
        dep["name"] == "quote" and dep["kind"] != "dev" for dep in package["dependencies"]
    )


def graph_problems(packages, crate_dirs, order, stuck, tag=None):
    """`crate_dirs` maps each directory under `crates/` to its package name."""
    found = []
    by_name = {package["name"]: package for package in packages}
    if not order and not stuck:
        found.append("no crate to publish")
    if stuck:
        found.append(f"cycle: none of {', '.join(stuck)} can be published first (a dev-dependency in it needs `path` without `version`)")
    for directory, name in sorted(crate_dirs.items()):
        if name not in order and not stuck:
            found.append(f"crates/{directory}: missing from the publish order")
    for name in sorted({*order, *stuck} - set(crate_dirs.values())):
        found.append(f"{name}: outside crates/ and not `publish = false`")
    done = set()
    for name in order:
        for dep in sorted(needs(by_name[name], by_name.keys()) - done):
            found.append(f"{name}: comes before {dep}, or needs it unpublished")
        done.add(name)
        for dep in by_name[name]["dependencies"]:
            if dep.get("path") and dep["req"] == "*" and dep["kind"] != "dev":
                found.append(f"{name}: dependency {dep['name']} has a path and no version")
            elif dep["name"] in by_name and dep["req"] != "*":
                needed = by_name[dep["name"]]
                if dep["req"].lstrip("^=") != needed["version"]:
                    found.append(f"{name}: needs {dep['name']} {dep['req']}, which is at {needed['version']}")
                elif dep["req"].startswith("=") != writes_code(needed):
                    why = "it writes" if writes_code(needed) else "it does not write"
                    sign = "=" if writes_code(needed) else "^"
                    found.append(f"{name}: needs {dep['name']} {dep['req']}, not {sign}{needed['version']}, and {why} Rust code")
        for key in ("description", "license", "repository", "readme"):
            if not by_name[name].get(key):
                found.append(f"{name}: no {key}")
        keywords = by_name[name]["keywords"]
        if len(keywords) > 5 or any(len(word) > 20 for word in keywords) or len(by_name[name]["categories"]) > 5:
            found.append(f"{name}: crates.io takes 5 keywords of 20 characters, and 5 categories")
    versions = sorted({by_name[name]["version"] for name in order})
    if len(versions) > 1:
        found.append(f"the crates have different versions: {', '.join(versions)}")
    elif tag is not None and versions and tag != f"v{versions[0]}":
        found.append(f"the tag is {tag}, the crates are {versions[0]}")
    return found


def included(path, text):
    """(files, relative to the crate, that `path` names outside its test
    modules and comments; how many it names in a way this cannot read)."""
    text = TEST_MODULE.sub("", text.replace("\r\n", "\n"))
    text = STRING_OR_COMMENT.sub(lambda match: match["keep"] or " ", text)
    found, unread = [], 0
    for match in NAMES_A_FILE.finditer(text):
        if GENERATED.match(text, match.end()):
            continue
        beside, from_root = BESIDE.match(text, match.end()), FROM_ROOT.match(text, match.end())
        # In an inline module `#[path]` starts from another directory.
        inline = match[0].startswith("#") and match.start() > 0 and text[match.start() - 1] != "\n"
        if inline or not (beside or from_root):
            unread += 1
        elif from_root:
            found.append(posixpath.normpath((from_root["raw"] or from_root["plain"]).lstrip("/")))
        else:
            found.append(posixpath.normpath(posixpath.join(posixpath.dirname(path), beside["raw"] or beside["plain"])))
    return found, unread


def include_problems(name, files, roots, read, allowed):
    found, seen, counts = [], set(), {}
    waiting = [path for path in files if path.endswith(".rs") and (path.startswith("src/") or path in roots)]
    while waiting:
        path = waiting.pop()
        if path in seen or (data := read(path)) is None:
            continue
        seen.add(path)
        targets, unread = included(path, data.decode("utf-8"))
        if unread:
            counts[path] = unread
        for target in targets:
            if target not in files:
                found.append(f"{name}: {path} includes {target}, which is not in the package")
            elif target.endswith(".rs"):
                waiting.append(target)
    for path in sorted(counts.keys() | allowed.keys()):
        if counts.get(path, 0) != allowed.get(path, 0):
            found.append(f"{name}: {path} has {counts.get(path, 0)} includes this check cannot read, UNREAD says {allowed.get(path, 0)}")
    return found


def list_problems(name, files, roots, read, allowed):
    """`files` is the package list, `roots` its targets' root files, and
    `read(path)` gives a file's bytes, or None (what cargo generates)."""
    if not files:
        return [f"{name}: the package list is empty"]
    found, size = [], 0
    for path in files:
        *directories, base = path.split("/")
        if "target" in directories or (path != "Cargo.toml.orig" and any(fnmatch.fnmatch(base, stray) for stray in STRAY)):
            found.append(f"{name}: stray file {path}")
        if directories and directories[0] in LEFT_OUT:
            found.append(f"{name}: ships {path} (exclude.workspace = true leaves tests out)")
        size += len(read(path) or b"")
    found += include_problems(name, files, roots, read, allowed)
    for path in (*LICENSES, "README.md", *roots):
        if path not in files:
            found.append(f"{name}: {path} is not in the package")
    if size > SIZE_LIMIT:
        found.append(f"{name}: {size} bytes, over the {SIZE_LIMIT} crates.io takes")
    return found


def package_problems(package):
    name, directory = package["name"], pathlib.Path(package["manifest_path"]).parent
    # `--allow-dirty`: a stray file is untracked, and must be listed.
    listed = subprocess.run(
        ["cargo", "package", "--list", "--allow-dirty", "-p", name], cwd=ROOT, capture_output=True, text=True, encoding="utf-8"
    )
    if listed.returncode != 0:
        return [f"{name}: cargo package --list failed: {listed.stderr.strip()}"]
    files = [line.replace("\\", "/") for line in listed.stdout.splitlines() if line]
    roots = [
        pathlib.Path(target["src_path"]).relative_to(directory).as_posix()
        for target in package["targets"]
        if not {"test", "bench", "example"} & set(target["kind"])
    ]

    def read(path):
        return (directory / path).read_bytes() if (directory / path).is_file() else None

    found = list_problems(name, files, roots, read, UNREAD.get(name, {}))
    for license_file in LICENSES:
        if license_file in files and (read(license_file) or b"").split() != (ROOT / license_file).read_bytes().split():
            found.append(f"{name}: {license_file} differs from the workspace's")
    return found


def workspace():
    text = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"], cwd=ROOT, check=True, stdout=subprocess.PIPE
    ).stdout
    packages = json.loads(text)["packages"]
    # From the disk, not from cargo: a crate the workspace leaves out is
    # missing from the order too.
    crate_dirs = {}
    for manifest in sorted(ROOT.glob("crates/*/Cargo.toml")):
        name = re.search(r'^name = "(.+)"', manifest.read_text(encoding="utf-8"), re.M)
        crate_dirs[manifest.parent.name] = name.group(1) if name else "?"
    return packages, crate_dirs


def notes(changelog, tag):
    """The text under `## <tag>` in the changelog, or None."""
    section = re.search(rf"^## {re.escape(tag)}(?![\w.+-])[^\n]*\n(.*?)(?=^## |\Z)", changelog, re.M | re.S)
    return section[1].strip() or None if section else None


def read_notes(tag):
    changelog = ROOT / "CHANGELOG.md"
    return notes(changelog.read_text(encoding="utf-8"), tag) if changelog.is_file() else None


class Stop(Exception):
    """A reason not to upload anything more."""


def fetch(url):
    """(HTTP status, body)."""
    request = urllib.request.Request(url, headers={"User-Agent": "publish-script", "Cache-Control": "no-cache"})
    try:
        with urllib.request.urlopen(request, timeout=60) as answer:
            return answer.status, answer.read()
    except urllib.error.HTTPError as error:
        return error.code, b""


def packaged_from(name, entry, fetch):
    """The commit a published version was packaged from, as cargo recorded it."""
    version = entry["vers"]
    status, crate = fetch(f"https://static.crates.io/crates/{name}/{name}-{version}.crate")
    if status != 200 or hashlib.sha256(crate).hexdigest() != entry["cksum"]:
        raise Stop(f"{name} {version} is on crates.io, but its package could not be read (status {status})")
    with tarfile.open(fileobj=io.BytesIO(crate), mode="r:gz") as package:
        try:
            info = json.load(package.extractfile(f"{name}-{version}/.cargo_vcs_info.json"))
        except KeyError:
            raise Stop(f"{name} {version} on crates.io does not say which commit it is from: is the name somebody else's?") from None
    if info["git"].get("dirty"):
        raise Stop(f"{name} {version} on crates.io was packaged from a changed checkout")
    return info["git"]["sha1"]


def is_ours(name, version, head, in_history, fetch):
    """True when crates.io has `name` at `version` from the commit `head`,
    False when it has no such version. Raises `Stop` for a version from
    another commit, a name whose newest version is not from this
    repository's history, and any answer that is not understood."""
    try:
        # The sparse index cargo itself reads: one JSON object per version.
        status, body = fetch(f"https://index.crates.io/{name[:2]}/{name[2:4]}/{name}")
        if status in (404, 410):
            return False
        entries = [json.loads(line) for line in body.splitlines()]
        if status != 200 or not entries:
            raise Stop(f"the index's answer for {name} is not understood (status {status}, {len(entries)} versions)")
        for entry in entries:
            if entry["vers"] == version:
                if entry["yanked"]:
                    raise Stop(f"{name} {version} is yanked: release a new version")
                if (commit := packaged_from(name, entry, fetch)) != head:
                    raise Stop(f"{name} {version} is on crates.io from commit {commit}, not {head}: release a new version")
                return True
        if not in_history(commit := packaged_from(name, entries[-1], fetch)):
            raise Stop(f"{name} on crates.io is from commit {commit}, not in this repository's history: is the name somebody else's?")
        return False
    except (OSError, EOFError, ValueError, KeyError, TypeError, AttributeError, tarfile.TarError) as error:
        raise Stop(f"crates.io's answer for {name} could not be read ({error!r}); nothing more was uploaded, start the job again") from error


def git(*args):
    """(succeeded, output)."""
    done = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    return done.returncode == 0, done.stdout.strip()


def releasable_head(version, tag, env, git):
    """HEAD, once nothing about the job, the tag or the checkout forbids an
    upload; raises `Stop` otherwise."""
    job = {"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_JOB": "publish-crates"}
    if any(env.get(key) != value for key, value in job.items()) or "/.github/workflows/release.yml@" not in env.get("GITHUB_WORKFLOW_REF", ""):
        raise Stop("only release.yml's publish-crates job uploads (CONTRIBUTING.md, Releasing)")
    if not env.get("CARGO_REGISTRY_TOKEN"):
        raise Stop("no crates.io token: add the secret CRATES_IO_TOKEN to the environment crates-io")
    if tag != f"v{version}":
        raise Stop(f"the tag is {tag}, the crates are {version}")
    read, head = git("rev-parse", "HEAD")
    if not read or not head:
        raise Stop("HEAD cannot be read")
    if git("status", "--porcelain") != (True, ""):
        raise Stop("the checkout has changes")
    if git("rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}") != (True, head):
        raise Stop(f"the tag {tag} is not at {head}")
    if not git("merge-base", "--is-ancestor", head, "refs/remotes/origin/master")[0]:
        raise Stop(f"{head} is not on origin's master")
    return head


def upload_missing(order, ours, upload, wait):
    """Uploads, in order, what crates.io lacks. `ours` gives whether a crate
    is there, and is asked for every crate before the first upload; `upload`
    gives (succeeded, output). Raises `Stop` at the first real failure."""
    there = {name for name in order if ours(name)}
    for name in order:
        if name in there:
            print(f"publish: {name} is already on crates.io, from this commit")
            continue
        for attempt in range(1, RATE_TRIES + 1):
            succeeded, output = upload(name)
            if succeeded:
                break
            if attempt == RATE_TRIES or not RATE_LIMITED.search(output):
                raise Stop(f"stopped at {name}. If nothing in the release has to change, start the job again; otherwise release a new version")
            print(f"publish: crates.io's rate limit; {name} again in {RATE_WAIT} s", flush=True)
            wait(RATE_WAIT)


def execute(order, version, tag, env, git, fetch, upload, wait):
    try:
        head = releasable_head(version, tag, env, git)

        def in_history(commit):
            return git("merge-base", "--is-ancestor", commit, head)[0]

        upload_missing(order, lambda name: is_ours(name, version, head, in_history, fetch), upload, wait)
    except Stop as stop:
        print(f"publish: {stop}")
        return 1
    print(f"publish: every crate is on crates.io at {version}")
    return 0


def cargo_publish(name):
    # `--no-verify`: the `packages` job has built every package from this
    # commit on Linux and Windows (not the Android device, wasm32 or Apple
    # code), and no build script or macro may run beside the token.
    process = subprocess.Popen(
        ["cargo", "publish", "--no-verify", "-p", name],
        cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace",
    )  # fmt: skip
    output = []
    for line in process.stdout:
        print(line, end="", flush=True)
        output.append(line)
    return process.wait() == 0, "".join(output)


def self_test():
    def package(name, *deps, publish=None, version="0.1.0", kind="lib"):
        return {
            "name": name, "version": version, "publish": publish, "keywords": [], "categories": [],
            "description": "d", "license": "l", "repository": "r", "readme": "README.md", "targets": [{"kind": [kind]}],
            "dependencies": [{"name": n, "kind": kind, "req": req, "path": n} for n, kind, req in deps],
        }  # fmt: skip

    def problems(packages, dirs=None, order=None, tag=None):
        derived, stuck = publish_order(packages)
        dirs = {p["name"]: p["name"] for p in packages if p["publish"] != []} if dirs is None else dirs
        return graph_problems(packages, dirs, order or derived, stuck, tag)

    v, exact = "^0.1.0", "=0.1.0"
    # `a` tests itself with `b`, by path only: no cycle. `demo` is unpublished.
    good = [package("a", ("b", "dev", "*")), package("b", ("a", None, v)), package("c", ("b", "build", v)), package("demo", ("a", None, "*"), publish=[])]
    assert publish_order(good) == (["a", "b", "c"], [])
    assert problems(good, tag="v0.1.0") == [], problems(good)

    # A macro, the library that writes for it, and who asks for them.
    def writers(library, macro, plain=v, version="0.1.0"):
        return problems([
            package("a", version=version), package("lib", ("quote", None, "^1"), ("a", None, plain), version=version),
            package("mac", ("lib", None, library), version=version, kind="proc-macro"),
            package("user", ("mac", None, macro), ("a", None, plain), version=version),
        ])  # fmt: skip

    assert writers(exact, exact) == [], writers(exact, exact)
    assert writers("=0.2.0", "=0.2.0", "^0.2.0", "0.2.0") == []
    planted = {
        "cycle: none of a, b can": problems([package("a", ("b", "dev", v)), package("b", ("a", None, v)), package("c", ("b", None, v))]),
        "b: comes before a": problems(good, order=["b", "a", "c"]),
        "crates/d: missing from the publish order": problems(good, dirs={"a": "a", "b": "b", "c": "c", "d": "d"}),
        "c: outside crates/": problems(good, dirs={"a": "a", "b": "b"}),
        "a: comes before demo, or needs it unpublished": problems([package("a", ("demo", None, v)), package("demo", publish=[])]),
        "b: dependency a has a path and no version": problems([package("a"), package("b", ("a", None, "*"))]),
        "b: needs a ^0.1.0, which is at 0.2.0": problems([package("a", version="0.2.0"), package("b", ("a", None, v), version="0.2.0")]),
        "mac: needs lib ^0.1.0, not =0.1.0, and it writes": writers(v, exact),
        "user: needs mac ^0.1.0, not =0.1.0, and it writes": writers(exact, v),
        "b: needs a =0.1.0, not ^0.1.0, and it does not": problems([package("a"), package("b", ("a", None, exact))]),
        # A new version that left the exact ones behind.
        "user: needs mac =0.1.0, which is at 0.2.0": writers("=0.2.0", exact, "^0.2.0", "0.2.0"),
        "the crates have different versions: 0.1.0, 0.2.0": problems([package("a"), package("b", version="0.2.0")]),
        "the tag is v0.2.0": problems(good, tag="v0.2.0"),
        "no crate to publish": problems([]),
    }
    source = (
        'const A: &str = include_str!("a.txt");\n// include_str!("comment.txt")\n/* include_str!("block.txt") */\n'
        'const B: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/data/b.txt"));\n'
        'const C: &str = include_str!(\n    "../../outside.txt"\n);\n'
        '#[cfg(test)]\nmod tests {\n    fn f() {\n        include_str!("../../test-only.txt");\n    }\n}\n'
        'const D: (&str, &str) = ("https://x", include_str!("after.txt"));\n'
        'include!(concat!(env!("OUT_DIR"), "/made.rs"));\n'
    )
    assert included("src/lib.rs", source) == (["src/a.txt", "data/b.txt", "../outside.txt", "src/after.txt"], 0)
    # Every other way to name a file is read, or counted as unread.
    for text, want in {
        'include_str!(r"../../o.txt")': (["../o.txt"], 0),
        'include_str!(r#"../../o.txt"#)': (["../o.txt"], 0),
        'include_bytes!["../../o.txt"]': (["../o.txt"], 0),
        'include_str!{"../../o.txt"}': (["../o.txt"], 0),
        'include_str! ( /*x*/ "../../o.txt", )': (["../o.txt"], 0),
        '#[path = "../../o.rs"] mod o;': (["../o.rs"], 0),
        '#[cfg_attr(unix, path = "../../o.rs")]\nmod o;': (["../o.rs"], 0),
        'mod m {\n    #[path = "../../o.rs"]\n    mod o;\n}': ([], 1),
        'include_str!(concat!("../../", "o.txt"))': ([], 1),
        'include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/..", "/o.txt"))': ([], 1),
        'include_str!("../../o\\u{2e}txt")': ([], 1),
        "include_str!($path)": ([], 1),
        'use core::include_str as text;': ([], 1),
    }.items():
        assert included("src/lib.rs", text) == want, (text, included("src/lib.rs", text))
    fine = ["Cargo.toml.orig", *LICENSES, "README.md", "src/lib.rs"]

    def listed(files, contents=None, allowed=None):
        return list_problems("x", files, ["src/lib.rs"], (contents or {}).get, allowed or {})

    assert listed(fine) == [], listed(fine)
    for stray in ("target/debug/x", "sub/target/x", "run.log", "bash.exe.stackdump", "src/a.rs.orig", ".env"):
        planted[f"x: stray file {stray}"] = listed([*fine, stray])
    for shipped in ("tests/a.rs", "benches/b.rs", "tests/goldens/a.bmp", "proptest-regressions/a.txt"):
        planted[f"x: ships {shipped}"] = listed([*fine, shipped])
    assert listed([*fine, "tests.manifest", "src/tests/a.rs"]) == []
    unread = {"src/lib.rs": b"include!($a);"}
    assert listed(fine, unread, {"src/lib.rs": 1}) == []
    planted |= {
        "x: src/lib.rs has 1 includes": listed(fine, unread),
        "x: src/lib.rs has 0 includes": listed(fine, {"src/lib.rs": b""}, {"src/lib.rs": 1}),
        # A file outside src/ that the crate compiles is read too.
        "x: gen/o.rs includes ../p.txt": listed(
            [*fine, "gen/o.rs"], {"src/lib.rs": b'#[path = "../gen/o.rs"]\nmod o;', "gen/o.rs": b'include_str!("../../p.txt")'}
        ),
        "x: src/lib.rs includes ../outside.txt": listed([*fine, "src/a.txt", "data/b.txt", "src/after.txt"], {"src/lib.rs": source.encode()}),
        "x: LICENSE-MIT is not in the package": listed([f for f in fine if f != "LICENSE-MIT"]),
        "x: src/lib.rs is not in the package": listed(fine[:-1]),
        "x: 10000001 bytes": listed(fine, {"README.md": b"x" * (SIZE_LIMIT + 1)}),
        "x: the package list is empty": listed([]),
    }
    for want, found in planted.items():
        assert len(found) == 1 and found[0].startswith(want), (want, found)

    log = "# Changelog\n\n## v0.2.0 (soon)\n\n## v0.1.0\n\nFirst.\n\n### Breaking\n\n- none\n\n## v0.0.1\n\nOld.\n"
    assert notes(log, "v0.1.0") == "First.\n\n### Breaking\n\n- none"
    assert notes(log, "v0.0.1") == "Old."
    # An empty section, one that is not there, and only a longer version.
    assert [notes(log, tag) for tag in ("v0.2.0", "v0.3.0", "v0.1", "v0.1.0-rc.1")] == [None] * 4

    stops = upload_self_test()
    print(f"publish self-test: ok ({len(planted)} planted defects found, {stops} uploads stopped)")
    return 0


def upload_self_test():
    """`execute` over a fake repository and a fake crates.io. Gives how many
    planted situations stopped it before an upload."""
    head, older, foreign = "a" * 40, "b" * 40, "f" * 40
    ci = {
        "GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_JOB": "publish-crates",
        "GITHUB_WORKFLOW_REF": "o/r/.github/workflows/release.yml@refs/heads/master", "CARGO_REGISTRY_TOKEN": "t",
    }  # fmt: skip
    tag_commit, on_master = "rev-parse --verify --quiet refs/tags/v0.1.0^{commit}", f"merge-base --is-ancestor {head} refs/remotes/origin/master"
    repository = {
        "rev-parse HEAD": (True, head), "status --porcelain": (True, ""), tag_commit: (True, head),
        on_master: (True, ""), f"merge-base --is-ancestor {older} {head}": (True, ""),
    }  # fmt: skip

    def crate(name, version="0.1.0", sha=head, dirty=False, file=".cargo_vcs_info.json", yanked=False, cksum=None):
        """What crates.io answers for one published version."""
        data = json.dumps({"git": {"sha1": sha} | ({"dirty": True} if dirty else {})}).encode()
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode="w:gz") as package:
            member = tarfile.TarInfo(f"{name}-{version}/{file}")
            member.size = len(data)
            package.addfile(member, io.BytesIO(data))
        entry = {"vers": version, "yanked": yanked, "cksum": cksum or hashlib.sha256(packed.getvalue()).hexdigest()}
        return {
            f"https://index.crates.io/{name[:2]}/{name[2:4]}/{name}": (200, json.dumps(entry).encode()),
            f"https://static.crates.io/crates/{name}/{name}-{version}.crate": (200, packed.getvalue()),
        }

    def run(answers=(), env=ci, repo=repository, tag="v0.1.0", outputs=()):
        """(exit code, the crates uploaded, the seconds waited)."""
        site, uploaded, waits, outputs = dict(answers), [], [], list(outputs)

        def fetch(url):
            answer = site.get(url, (404, b""))
            if isinstance(answer, Exception):
                raise answer
            return answer

        def upload(name):
            output = outputs.pop(0) if outputs else None
            if output is None:
                uploaded.append(name)
            return output is None, output or ""

        def fake_git(*args):
            return repo.get(" ".join(args), (False, ""))

        real, sys.stdout = sys.stdout, io.StringIO()
        try:
            code = execute(["crate-a", "crate-b", "crate-c"], "0.1.0", tag, env, fake_git, fetch, upload, waits.append)
        finally:
            said, sys.stdout = sys.stdout.getvalue(), real
        return code, uploaded, waits, said

    everything = ["crate-a", "crate-b", "crate-c"]
    limited = "error: the remote server responded with an error (status 429 Too Many Requests): slow down"
    index_b = "https://index.crates.io/cr/at/crate-b"
    assert run()[:3] == (0, everything, [])
    # Continued after a stop, and the release after an older one.
    assert run(crate("crate-a"))[:3] == (0, everything[1:], [])
    assert run(crate("crate-a", "0.0.9", older))[:3] == (0, everything, [])
    # The rate limit is waited out, but not for ever, nor after the last try.
    assert run(outputs=[None, limited, limited])[:3] == (0, everything, [RATE_WAIT] * 2)
    assert run(outputs=[limited] * RATE_TRIES)[:3] == (1, [], [RATE_WAIT] * (RATE_TRIES - 1))
    # Any other failure stops at once, whatever number its output holds.
    assert run(outputs=[None, "Packaged 429 files\nerror: could not compile"])[:3] == (1, ["crate-a"], [])

    stopped = {
        "only release.yml's": [
            run(env={}), run(env=ci | {"GITHUB_JOB": "build"}), run(env=ci | {"GITHUB_EVENT_NAME": "push"}),
            run(env=ci | {"GITHUB_ACTIONS": ""}), run(env=ci | {"GITHUB_WORKFLOW_REF": "o/r/.github/workflows/ci.yml@refs/heads/master"}),
        ],
        "no crates.io token": [run(env=ci | {"CARGO_REGISTRY_TOKEN": ""})],
        "the tag is v0.2.0": [run(tag="v0.2.0")],
        "HEAD cannot be read": [run(repo={})],
        "the checkout has changes": [run(repo=repository | {"status --porcelain": answer}) for answer in ((True, " M a"), (False, ""))],
        "the tag v0.1.0 is not at": [run(repo=repository | {tag_commit: answer}) for answer in ((False, ""), (True, older))],
        f"{head} is not on origin's master": [run(repo=repository | {on_master: (False, "")})],
        # The tag moved after some crates were uploaded, or a taken name.
        f"crate-b 0.1.0 is on crates.io from commit {older}": [run(crate("crate-b", sha=older))],
        "crate-b 0.1.0 is yanked": [run(crate("crate-b", yanked=True))],
        "crate-b 0.1.0 on crates.io was packaged from a changed": [run(crate("crate-b", dirty=True))],
        "crate-b 0.1.0 on crates.io does not say": [run(crate("crate-b", file="Cargo.toml"))],
        f"crate-b on crates.io is from commit {foreign}": [run(crate("crate-b", "3.0.0", foreign))],
        "crate-b 0.1.0 is on crates.io, but its package": [
            run(crate("crate-b", cksum="0")),
            run(crate("crate-b") | {"https://static.crates.io/crates/crate-b/crate-b-0.1.0.crate": (403, b"")}),
        ],
        "the index's answer for crate-b": [run({index_b: (200, b"")}), run({index_b: (503, crate("crate-b")[index_b][1])})],
        "crates.io's answer for crate-b": [
            run({index_b: answer})
            for answer in ((200, b"<html>"), (200, b"[]"), (200, b"{}"), TimeoutError("slow"), urllib.error.URLError("down"))
        ],
    }  # fmt: skip
    for want, runs in stopped.items():
        for code, uploaded, _, said in runs:
            assert (code, uploaded) == (1, []) and said.startswith(f"publish: {want}"), (want, code, uploaded, said)
    return sum(map(len, stopped.values()))


def main(argv):
    mode, rest = (argv[0], argv[1:]) if argv else ("--check", [])
    tag = rest[1] if len(rest) == 2 and rest[0] == "--tag" else None
    modes = {"--check": tag or not rest, "--order": not rest, "--dry-run": not rest, "--self-test": not rest, "--notes": tag, "--execute": tag}
    if not modes.get(mode):
        print(__doc__)
        return 2
    if mode == "--self-test":
        return self_test()
    if mode == "--notes":
        text = read_notes(tag)
        print(text or f"CHANGELOG.md has no notes under `## {tag}`", file=sys.stdout if text else sys.stderr)
        return 0 if text else 1
    packages, crate_dirs = workspace()
    order, stuck = publish_order(packages)
    found = graph_problems(packages, crate_dirs, order, stuck, tag)
    if tag and not read_notes(tag):
        found.append(f"CHANGELOG.md has no notes under `## {tag}`")
    by_name = {package["name"]: package for package in packages}
    if mode in ("--check", "--execute"):
        for name in order:
            found += package_problems(by_name[name])
    if found:
        print("\n".join(found))
        return 1
    if mode == "--dry-run":
        selected = [arg for name in order for arg in ("-p", name)]
        return subprocess.run(["cargo", "publish", "--dry-run", *selected], cwd=ROOT).returncode
    if mode == "--execute":
        return execute(order, by_name[order[0]]["version"], tag, os.environ, git, fetch, cargo_publish, time.sleep)
    print("\n".join(order))
    if mode == "--check":
        print(f"publish: {len(order)} crates, in this order; every package list is clean")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
