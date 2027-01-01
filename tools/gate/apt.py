"""Install Ubuntu's packages on a runner, and don't wait for a slow server.

    python3 -I tools/gate/apt.py <package>...
        fetches the packages' lists and the packages, and installs them. A
        server that stays slow is no error to apt, whose own timeout is for
        one that is silent. So a try has an end, and the next goes on where
        it stopped, without the mirror that came first if the system names
        another.
    python3 -I tools/gate/apt.py --lint
        fails when a step of a workflow installs without this. A `setup:`
        may: it runs in a container before the checkout.
    python3 -I tools/gate/apt.py --self-test
"""

import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
MIRRORS = "/etc/apt/apt-mirrors.txt"
TRIES = 3
# Seconds for one try. The slowest that came to their end took 98 for the
# lists, and 268 for a whole step.
LISTS, PACKAGES, INSTALL = 180, 300, 900
# What `timeout` ends with when it stopped the command, or had to kill it.
STOPPED = (124, 137)
ALONE = re.compile(r"\bapt(-get)?\s+(-\S+\s+)*(update|install)\b")


def others(mirrors):
    """`mirrors` without the one that apt asks first, or None if that is all."""
    lines = [line for line in mirrors.splitlines() if line.strip() and not line.lstrip().startswith("#")]

    def rank(line):
        found = re.search(r"\bpriority:(\d+)", line)
        return int(found[1]) if found else sys.maxsize

    if len(lines) < 2:
        return None
    lines.remove(min(lines, key=rank))
    return "\n".join(lines) + "\n"


def as_root(words, limit, text=None):
    """Ends the command after `limit` seconds. `timeout` runs as root too:
    nobody else may stop what root has begun."""
    root = [] if os.geteuid() == 0 else ["sudo"]
    command = [*root, "timeout", "-k", "10", str(limit), *words]
    return subprocess.run(command, input=text, stdout=None if text is None else subprocess.DEVNULL, text=True).returncode


def read_mirrors():
    try:
        return pathlib.Path(MIRRORS).read_text(encoding="utf-8")
    except FileNotFoundError:
        return ""


def fetch(words, limit, call, mirrors):
    for left in reversed(range(TRIES)):
        code = call(words, limit)
        if code == 0:
            return 0
        why = f"not done after {limit} seconds" if code in STOPPED else f"ended with {code}"
        print(f"apt.py: {' '.join(words[:2])}: {why}; tries left: {left}", file=sys.stderr, flush=True)
        rest = others(mirrors())
        if left and rest:
            print("apt.py: on without the first mirror", file=sys.stderr, flush=True)
            call(["tee", MIRRORS], 10, rest)
    return code


def install(packages, call=as_root, mirrors=read_mirrors):
    fetched = ["apt-get", "install", "--download-only", "-y", *packages]
    # Nothing is fetched any more in the last one, which is not stopped
    # lightly: it leaves packages half unpacked.
    return (
        fetch(["apt-get", "update"], LISTS, call, mirrors)
        or fetch(fetched, PACKAGES, call, mirrors)
        or call(["apt-get", "install", "-y", *packages], INSTALL)
    )


def alone(text):
    """The lines of a workflow that install without this."""
    lines = (line.strip() for line in text.splitlines())
    return [line for line in lines if ALONE.search(line) and not line.startswith(("#", "setup:"))]


def lint():
    bad = []
    for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
        for line in alone(path.read_text(encoding="utf-8")):
            bad.append(f"{path.relative_to(ROOT)}: waits for a slow server without an end (tools/gate/apt.py): {line}")
    print("\n".join(bad) or "apt: every step that installs Ubuntu's packages gives up on a slow server")
    return 1 if bad else 0


def self_test():
    three = "http://a/ubuntu/\tpriority:2\nhttp://b/ubuntu/\tpriority:1\n\n# c\nhttp://d/ubuntu/\n"
    assert others(three) == "http://a/ubuntu/\tpriority:2\nhttp://d/ubuntu/\n", others(three)
    assert others("http://a/ubuntu/\n") is None and others("") is None

    def told(codes, mirrors):
        """What is run, and its end, if the commands end with `codes`."""
        ran, now, codes = [], [mirrors], iter(codes)

        def call(words, limit, text=None):
            if words[0] == "tee":
                now[0] = text
                ran.append("mirrors")
                return 0
            ran.append(words[1] if "--download-only" not in words else "fetch")
            return next(codes)

        quiet, sys.stderr = sys.stderr, open(os.devnull, "w", encoding="utf-8")
        code = install(["one"], call, lambda: now[0])
        sys.stderr = quiet
        return code, ran, now[0]

    two = "http://a/ priority:1\nhttp://b/ priority:2\n"
    only = "http://b/ priority:2\n"
    assert told([0, 0, 0], two) == (0, ["update", "fetch", "install"], two)
    # Slow twice: the second try is without the first mirror, and the third
    # keeps the only one that is left.
    slow = (0, ["update", "fetch", "mirrors", "fetch", "fetch", "install"], only)
    assert told([0, 124, 137, 0, 0], two) == slow, told([0, 124, 137, 0, 0], two)
    assert told([124, 0, 0, 0], "") == (0, ["update", "update", "fetch", "install"], "")
    # Never done, and a package that there is not: nothing is installed.
    assert told([0, 124, 124, 124], "") == (124, ["update", "fetch", "fetch", "fetch"], "")
    assert told([0, 100, 100, 100], "")[0] == 100
    assert told([0, 0, 1], "") == (1, ["update", "fetch", "install"], "")

    steps = "run: sudo apt-get update && sudo apt-get install -y a\n  sudo apt-get -q install b\n"
    assert len(alone(steps)) == 2, alone(steps)
    assert alone("# apt-get update\nsetup: apt-get update\nrun: python3 -I tools/gate/apt.py a\n") == []
    print("apt self-test: ok")
    return 0


if __name__ == "__main__":
    given = sys.argv[1:]
    if given == ["--lint"]:
        sys.exit(lint())
    if given == ["--self-test"]:
        sys.exit(self_test())
    if not given or any(word.startswith("-") for word in given):
        sys.exit(__doc__)
    sys.exit(install(given))
