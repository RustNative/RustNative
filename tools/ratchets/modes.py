#!/usr/bin/env python3
"""Scripts keep their executable bit.

Usage: python3 -I tools/ratchets/modes.py [--tree REV | --self-test]

Every tracked `*.sh`, and every tracked file a workflow in
`.github/workflows/` runs directly (`tools/gate/gate.sh lint`, not
`python3 tools/x.py`), must be mode 100755 in the index (or, with `--tree`,
in that commit). A private-index commit can write 100644 without anyone
noticing until a Linux runner says "Permission denied" (U26 re-review 1,
item 2: `gate.sh` lost its bit in 91d7dad). PowerShell scripts are
exempt: Windows runs them without the bit. In WSL, a worktree Windows git
created names its gitdir by drive letter; git is retried with that path
under `/mnt` (never with another source, such as HEAD's tree, which would
miss a staged mode). `--self-test` checks the rule against a planted index
and workflow, and the gitdir translation.
"""
import os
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


def linux_gitdir(dot_git_text, mounts="/mnt"):
    """The Linux path of a Windows-created worktree's gitdir: `.git` holds
    `gitdir: E:/Users/…`, which Linux git cannot open, and the drive is
    mounted at `/mnt/e`. None when the line names no drive."""
    match = re.match(r"gitdir:\s*([A-Za-z]):[\\/](.*?)\s*$", dot_git_text.strip())
    if not match:
        return None
    return f"{mounts}/{match.group(1).lower()}/" + match.group(2).replace("\\", "/")


def git(*args):
    """`git *args` in the checkout. When it fails on Linux because `.git`
    names a Windows drive (a worktree Windows git created, read from WSL),
    it runs again with GIT_DIR translated to `/mnt/<drive>/…` and
    GIT_WORK_TREE set to the checkout. Never falls back to another source:
    a failure exits non-zero, saying why and what to do."""
    command = ["git", *args]
    first = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
    if first.returncode == 0:
        return first.stdout
    dot_git = ROOT / ".git"
    gitdir = linux_gitdir(dot_git.read_text(encoding="utf-8")) if dot_git.is_file() else None
    if gitdir and sys.platform.startswith("linux") and pathlib.Path(gitdir).is_dir():
        env = dict(os.environ, GIT_DIR=gitdir, GIT_WORK_TREE=str(ROOT))
        second = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, env=env)
        if second.returncode == 0:
            return second.stdout
        first = second
    sys.exit(
        f"modes: `{' '.join(command)}` failed: {first.stderr.strip()}\n"
        "git cannot read this checkout's index (a worktree created by Windows git, read "
        "from Linux?): run the gate from Windows, or set GIT_DIR to the worktree's gitdir "
        "under /mnt and GIT_WORK_TREE to the checkout"
    )


def index(tree):
    lines = git("ls-tree", "-r", tree) if tree else git("ls-files", "-s")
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
    translated = [
        (linux_gitdir("gitdir: E:/Users/me/repo/.git/worktrees/x\n"), "/mnt/e/Users/me/repo/.git/worktrees/x"),
        (linux_gitdir("gitdir: c:\\work\\repo\\.git"), "/mnt/c/work/repo/.git"),
        (linux_gitdir("gitdir: /home/me/repo/.git/worktrees/x"), None),
        (linux_gitdir("gitdir: ../repo/.git/worktrees/x"), None),
    ]
    wrong = [(got, want) for got, want in translated if got != want]
    if wrong:
        print("SELF-TEST FAILED: gitdir translation", *wrong, sep="\n  ")
        return 1
    bad = check(entries, {"ci.yml": workflow})
    expected = ["tools/a.sh is 100644", "tools/run-me is 100644"]
    if len(bad) != len(expected) or not all(any(line.startswith(want) for line in bad) for want in expected):
        print("SELF-TEST FAILED", *bad, sep="\n  ")
        return 1
    print(
        f"self-test ok: the {len(expected)} planted modes were rejected, "
        f"and {len(translated)} gitdir lines translate"
    )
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
