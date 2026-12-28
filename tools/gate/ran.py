"""Run a command that runs tests, and fail when the tests it is for did not.

    python3 -I tools/gate/ran.py [<name>...] -- <command>...
        runs the command and shows what it prints. Fails as the command
        does, and also when no test ran whose name holds one of the names,
        or none at all. `cargo test` is content with a name that nothing
        has: a renamed test is "0 passed", and the step is green.
    python3 -I tools/gate/ran.py --lint
        fails when a workflow or a script under tools/ picks tests by name,
        or the ignored ones, without this.
    python3 -I tools/gate/ran.py --self-test
"""

import io
import os
import pathlib
import re
import shlex
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
COLOUR = re.compile(r"\x1b\[[0-9;]*[A-Za-z]|\x1b\(B")
TEST = re.compile(r"^test (.+?) \.\.\. ?(.*)$")
# The options of `cargo test` and of a test binary that take the next word.
TAKES = set(
    "-p --package --test --bin --example --bench --features -F --target --profile --exclude -j --jobs "
    "-Z --manifest-path --target-dir --color --message-format --config "
    "--test-threads --skip --format --logfile --shuffle-seed".split()
)
# What belongs to one command. A quote that opens a word belongs to it; any
# other ends what `sh -c "..."` runs.
WORDS = r"""(?:[^\n;|&"']|(?<=\s)"[^"\n]*"|(?<=\s)'[^'\n]*')"""
CARGO_TEST = re.compile(rf"\bcargo\b{WORDS}*?\stest\b({WORDS}*)")
# What the steps that keep their output in a file ask of it.
COUNTED = "test result: ok. 1 passed"


def name_of_test(line):
    """The test that `line` says ran."""
    match = TEST.match(COLOUR.sub("", line).strip())
    return match.group(1) if match and not match.group(2).startswith("ignored") else None


def missing(ran, names):
    if not ran:
        return ["no test ran"]
    return [f"no test ran whose name holds '{name}'" for name in names if not any(name in test for test in ran)]


def run(names, command, out=None):
    out = out or sys.stdout.buffer
    ran = []
    with subprocess.Popen(command, stdout=subprocess.PIPE) as process:
        for line in process.stdout:
            out.write(line)
            out.flush()
            name = name_of_test(line.decode("utf-8", "replace"))
            if name:
                ran.append(name)
    if process.returncode != 0:
        # A signal's number is negative, and an exit code is not.
        return process.returncode if process.returncode > 0 else 1
    wrong = missing(ran, names)
    for line in wrong:
        print(f"ran.py: {line}: {' '.join(command)}", file=sys.stderr)
    return 1 if wrong else 0


def picks(arguments):
    """Whether `cargo test <arguments>` runs only some of its tests."""
    words = iter(shlex.split(arguments))
    if "--no-run" in arguments:
        return False
    for word in words:
        if word in TAKES or re.fullmatch(r"\d?>+", word):
            next(words, None)
        elif re.match(r"\d?>", word):
            continue
        elif word in ("--ignored", "--include-ignored", "--exact") or not word.startswith("-"):
            return True
    return False


def asked(before):
    """Whether the command after `before`, on the same line, is ran.py's."""
    _, ran, between = before.rpartition("ran.py")
    # What is in quotes, one still open too, is an argument of ran.py's.
    return bool(ran) and not re.search(r"[;|&]", re.sub(r""""[^"]*("|$)|'[^']*('|$)""", "", between))


def unproved(text, starts):
    """The commands in `text`, whose blocks each begin at `starts`, that pick
    tests and do not ask whether any ran."""
    # Not its comments, and not what a step is called.
    text = re.sub(r"^\s*#.*|(?<=\bname:) .*", "", text, flags=re.M)
    text = re.sub(r"\\\n\s*", " ", text)
    found = []
    for block in re.split(starts, text, flags=re.M):
        if COUNTED in block:
            continue
        for line in block.splitlines():
            for match in CARGO_TEST.finditer(line):
                if picks(match.group(1)) and not asked(line[: match.start()]):
                    found.append(match.group(0).strip())
    return found


def lint():
    bad = []
    # A step of a workflow, and a line of a script.
    files = [(path, r"^\s*- (?=\w+:)") for path in sorted((ROOT / ".github/workflows").glob("*.yml"))]
    files += [(path, r"\n") for path in sorted((ROOT / "tools").rglob("*.sh"))]
    for path, starts in files:
        for command in unproved(path.read_text(encoding="utf-8"), starts):
            bad.append(f"{path.relative_to(ROOT)}: may run no test, and is green then (tools/gate/ran.py): {command}")
    print("\n".join(bad) or "ran: every step that picks tests by name fails when it ran none")
    return 1 if bad else 0


def self_test():
    lines = ["test a::soak::one ... ok\r\n", "test a::soak::two ... ignored, takes long\n"]
    lines += ["test b::three ... \x1b[32mok\x1b[0m\n", "test result: ok. 0 passed; 0 failed\n", "running 0 tests\n"]
    assert [name_of_test(line) for line in lines] == ["a::soak::one", None, "b::three", None, None]
    assert missing(["a::soak::one"], ["soak::"]) == [] and missing(["a::one"], []) == []
    assert missing([], []) and missing(["a::one"], ["one", "two"]) == ["no test ran whose name holds 'two'"]

    def says(code, *output):
        return [sys.executable, "-I", "-c", f"import sys; print({chr(10).join(output)!r}); sys.exit({code})"]

    quiet, sys.stderr = sys.stderr, open(os.devnull, "w", encoding="utf-8")
    codes = [
        run(["one"], says(0, "test one ... ok"), io.BytesIO()),
        run(["two"], says(0, "test one ... ok"), io.BytesIO()),
        run([], says(0, "running 0 tests", "test result: ok. 0 passed"), io.BytesIO()),
        run(["one"], says(101, "test one ... FAILED"), io.BytesIO()),
    ]
    sys.stderr = quiet
    assert codes == [0, 1, 1, 101], codes

    for all_of_them in (" > log 2>", "", " -p a --test b", " --workspace --exclude c", " -p a -- --test-threads 1", " --no-run -p a b"):
        assert not picks(all_of_them), all_of_them
    for some in (" -p a android", " -p a -- soak::", " -p a -- --ignored", " -- --test-threads 1 one", " > log one"):
        assert picks(some), some
    step = "- name: a\n  run: {}cargo test -p a -- --ignored \\\n    one\n- name: b\n  run: python3 -I tools/gate/ran.py\n"
    starts = r"^\s*- (?=\w+:)"
    assert unproved(step.format(""), starts) == ["cargo test -p a -- --ignored  one"], unproved(step.format(""), starts)
    assert unproved(step.format("python3 -I tools/gate/ran.py one -- "), starts) == []
    # Each command of a step asks for itself, and a name may stand in quotes.
    ran = "python3 -I tools/gate/ran.py one -- "
    gone = "cargo test -p y gone"
    for one in (f"{ran}cargo test -p a one\n    {gone}", f"{ran}cargo test -p a one && {gone}", f"{ran}true; {gone}"):
        assert unproved(f"- run: |\n    {one}\n", starts) == [gone], one
    for name in ('"soak::"', "'soak::'", '"$NAME"'):
        assert unproved(f"- run: cargo test -p a -- {name}\n", starts) == [f"cargo test -p a -- {name}"], name
    script = 'sh -c "stty rows 30; cargo test -p a -- --ignored" /dev/null'
    assert unproved(f"- run: {script}\n", starts) == ["cargo test -p a -- --ignored"]
    assert unproved(f"- run: {ran}{script}\n", starts) == []
    print("ran self-test: ok")
    return 0


if __name__ == "__main__":
    given = sys.argv[1:]
    if given == ["--lint"]:
        sys.exit(lint())
    if given == ["--self-test"]:
        sys.exit(self_test())
    if "--" not in given or given[-1] == "--":
        sys.exit(__doc__)
    sys.exit(run(given[: given.index("--")], given[given.index("--") + 1 :]))
