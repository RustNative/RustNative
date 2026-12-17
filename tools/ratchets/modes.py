#!/usr/bin/env python3
"""Scripts keep their executable bit.

Usage: python3 -I tools/ratchets/modes.py [--tree REV | --self-test]

Every tracked `*.sh`, and every tracked file a workflow in
`.github/workflows/` runs directly (`tools/gate/gate.sh lint`, not
`python3 tools/x.py`), must be mode 100755 in the index (or, with `--tree`,
in that commit). A private-index commit can write 100644 without anyone
noticing until a Linux runner says "Permission denied" (U26 re-review 1,
item 2: `gate.sh` lost its bit in 91d7dad). PowerShell scripts are
exempt: Windows runs them without the bit. `--self-test` checks the
rule against a planted index and workflow.
"""
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
WORKFLOWS = ".github/workflows"
# A repository path run as a command: the first word of a command, after
# any `VAR=value` assignments.
PATH = re.compile(r"^(?:\./)?((?:tools|crates|examples|fuzz|scripts)/[\w./-]+)$")
SEPARATORS = re.compile(r"&&|\|\||;|\||\$\(|\(|`")
ASSIGNMENT = re.compile(r"^\w+=")
KEY = re.compile(r"^\s*(?:-\s*)?([\w-]+):(?:\s+|$)(.*)$")
NOT_COMMANDS = {"name", "uses", "path", "key", "working-directory", "if", "shell"}


def run_paths(text):
    """The repository paths a workflow runs as commands: in `run:` values,
    block scalars, and matrix values that a step runs."""
    found = set()
    for line in text.splitlines():
        if line.lstrip().startswith("#"):
            continue
        key = KEY.match(line)
        if key:
            if key.group(1) in NOT_COMMANDS:
                continue
            line = key.group(2)
        for command in SEPARATORS.split(line):
            words = [word for word in command.split() if word not in ("!", "time", "exec")]
            while words and ASSIGNMENT.match(words[0]):
                words.pop(0)
            if words:
                match = PATH.match(words[0].strip("'\""))
                if match:
                    found.add(match.group(1))
    return found


def check(entries, workflows):
    """`entries` maps path to mode; `workflows` maps name to text."""
    wanted = {path for path in entries if path.endswith(".sh")}
    for name, text in workflows.items():
        for path in run_paths(text):
            if path in entries and not path.endswith(".ps1"):
                wanted.add(path)
    return [f"{path} is {entries[path]}, not 100755: `git update-index --chmod=+x {path}`" for path in sorted(wanted) if entries[path] != "100755"]


def index(tree):
    if tree:
        lines = subprocess.run(["git", "ls-tree", "-r", tree], cwd=ROOT, capture_output=True, text=True, check=True).stdout
        return {line.split("\t", 1)[1]: line.split()[0] for line in lines.splitlines()}
    lines = subprocess.run(["git", "ls-files", "-s"], cwd=ROOT, capture_output=True, text=True, check=True).stdout
    return {line.split("\t", 1)[1]: line.split()[0] for line in lines.splitlines()}


def self_test():
    entries = {
        "tools/a.sh": "100644",  # planted: a shell script without the bit
        "tools/b.sh": "100755",
        "tools/run-me": "100644",  # planted: run directly by the workflow
        "tools/x.py": "100644",  # run through python: no bit needed
        "tools/sup.txt": "100644",  # only named inside another path
        "tools/w.ps1": "100644",  # PowerShell: exempt
    }
    workflow = (
        "      - name: tools/x.py is not run here\n"
        "        run: tools/run-me lint && python3 -I tools/x.py\n"
        '        run: X="$PWD/tools/sup.txt" tools/b.sh\n'
        "        run: tools/w.ps1\n"
        "      # tools/a.sh in a comment\n"
    )
    bad = check(entries, {"ci.yml": workflow})
    expected = ["tools/a.sh is 100644", "tools/run-me is 100644"]
    if len(bad) != len(expected) or not all(any(line.startswith(want) for line in bad) for want in expected):
        print("SELF-TEST FAILED", *bad, sep="\n  ")
        return 1
    print(f"self-test ok: the {len(expected)} planted modes were rejected")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if argv and (len(argv) != 2 or argv[0] != "--tree"):
        print(__doc__)
        return 2
    workflows = {path.name: path.read_text(encoding="utf-8") for path in sorted((ROOT / WORKFLOWS).glob("*.yml"))}
    bad = check(index(argv[1] if argv else None), workflows)
    for line in bad:
        print(line)
    if not bad:
        print("modes: every script is executable")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
