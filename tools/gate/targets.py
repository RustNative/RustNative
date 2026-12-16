"""Check every target triple `docs/status.toml` claims (gap E11).

    python3 -I tools/gate/targets.py <ubuntu|windows|macos>
        runs `cargo check --target <triple> <check...>` for each claimed
        triple whose runner is the one named, after `rustup target add`.
    python3 -I tools/gate/targets.py --lint
        fails when a workflow names a triple `docs/status.toml` neither
        claims nor lists as unsupported, so the claimed list cannot drift
        from what CI builds.
    python3 -I tools/gate/targets.py --self-test
"""

import pathlib
import re
import subprocess
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[2]
TRIPLE = re.compile(
    r"\b(?:x86_64|aarch64|i686|armv7|thumbv7em|wasm32|riscv64)-[a-z0-9_]+(?:-[a-z0-9_]+){0,2}\b"
)


def load(text):
    data = tomllib.loads(text)
    claimed = {entry["triple"]: entry for entry in data.get("target", [])}
    unsupported = set(data.get("unsupported", {}).get("triples", []))
    return claimed, unsupported


def unlisted(workflow_text, claimed, unsupported):
    return sorted(
        {match for match in TRIPLE.findall(workflow_text) if match not in claimed and match not in unsupported}
    )


def lint():
    claimed, unsupported = load((ROOT / "docs/status.toml").read_text(encoding="utf-8"))
    bad = []
    for workflow in sorted((ROOT / ".github/workflows").glob("*.yml")):
        for triple in unlisted(workflow.read_text(encoding="utf-8"), claimed, unsupported):
            bad.append(f"{workflow.relative_to(ROOT)}: {triple} is neither claimed nor unsupported in docs/status.toml")
    print("\n".join(bad) or "targets: every triple CI names is in docs/status.toml")
    return 1 if bad else 0


def check(runner):
    claimed, _ = load((ROOT / "docs/status.toml").read_text(encoding="utf-8"))
    failed = []
    for triple, entry in claimed.items():
        if entry["runner"] != runner:
            continue
        subprocess.run(["rustup", "target", "add", triple], check=True)
        command = ["cargo", "check", "--target", triple, *entry["check"]]
        print("==", " ".join(command), flush=True)
        if subprocess.run(command, cwd=ROOT).returncode != 0:
            failed.append(triple)
    if failed:
        print("failed:", ", ".join(failed))
    return 1 if failed else 0


def self_test():
    claimed, unsupported = load(
        '[[target]]\ntriple = "aarch64-linux-android"\nrunner = "ubuntu"\ncheck = []\n'
        '[unsupported]\ntriples = ["aarch64-pc-windows-msvc"]\n'
    )
    text = "targets: aarch64-linux-android, aarch64-pc-windows-msvc\n--target i686-linux-android\n"
    assert unlisted(text, claimed, unsupported) == ["i686-linux-android"], unlisted(text, claimed, unsupported)
    assert unlisted("runs-on: ubuntu-latest", claimed, unsupported) == []
    print("targets self-test: ok")
    return 0


if __name__ == "__main__":
    argument = sys.argv[1] if len(sys.argv) > 1 else ""
    if argument == "--lint":
        sys.exit(lint())
    if argument == "--self-test":
        sys.exit(self_test())
    if argument in ("ubuntu", "windows", "macos"):
        sys.exit(check(argument))
    sys.exit(__doc__)
