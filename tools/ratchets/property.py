#!/usr/bin/env python3
"""The night runs every property test, with its own number of cases.

Usage: python3 -I tools/ratchets/property.py [--filters | --fewer | --self-test]

`--filters` prints the name of each `#[test]` in a `proptest!` block, for
`cargo test -- ...`: `nightly.yml` runs those, so a test has not to be called
or placed in a certain way. (It chose them by the word "property", and 18 of
74 had it neither in their name nor in their module's.)
`--fewer` prints those of `FEWER` instead, which have a step of their own.

With no option, the check (CI's lint job) fails on

- a `proptest!` that is not a block of `#[test]` functions: it has no name
  the night could ask for;
- a number of cases outside `#![proptest_config(...)]`, as for a `TestRunner`:
  it does not follow `PROPTEST_CASES`. Within, any number does: the macro
  puts the variable over it (proptest 1.11, `contextualize_config`);
- a nightly workflow that does not take its tests from `--filters` and from
  `--fewer`;
- a name in `FEWER` that is no property test, or that the filters of the others
  would run too.

A file counts when it says `proptest` outside comments and strings.

Not seen: a test that calls `run` on a `TestRunner` of its own, which is no
`proptest!` (none is in the tree; what makes a runner here draws samples, and
`client_subset_generated` has a step of its own at night); the macro under
another name; `cases` behind a field whose value has braces.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
WHERE = ("crates", "examples", "tools")
NIGHTLY = ".github/workflows/nightly.yml"
TAKES_THEM = ("tools/ratchets/property.py --filters", "tools/ratchets/property.py --fewer")
# These have fewer cases at night than the others. The job took 196 of its 300
# minutes before it had them, and 100 000 of each, 26 to 53 minutes side by
# side, would leave it too little. The laws of pages whose content goes up, and
# that are pressed and typed in. They are not the longest there: one of
# formatting takes 88 minutes, and the offline model about an hour.
FEWER = (
    "a_button_that_can_be_pressed_once_counts_once",
    "a_button_that_is_enabled_is_pressed",
    "content_that_goes_up_is_shown_as_a_full_render_shows_it",
    "what_is_typed_last_stays",
)
STRING_OR_COMMENT = re.compile(r'\bb?r(#*)".*?"\1|"(?:\\.|[^"\\])*"|\'(?:\\.[^\']*|[^\'\\])\'|//[^\n]*|/\*.*?\*/', re.S)
BLOCK = re.compile(r"\bproptest\s*!\s*(.)", re.S)
CONFIG = re.compile(r"\bproptest_config\s*(\()")
TEST = re.compile(r"#\[test\]\s*(?:#\[[^\]]*\]\s*)*fn\s+(?:r#)?(\w+)")
OWN_NUMBER = re.compile(r"\bwith_cases\s*\(|\b(?:Proptest)?Config\s*\{[^{}]*\bcases\s*[:,}]|\.\s*cases\s*=(?!=)")


def blank(text):
    return re.sub(r"[^\n]", " ", text)


def end_of(text, start):
    """Behind the bracket that closes the one at `start`."""
    depth = 0
    for at in range(start, len(text)):
        depth += {"{": 1, "(": 1, "}": -1, ")": -1}.get(text[at], 0)
        if depth == 0:
            return at + 1
    return len(text)


def read(files):
    """`(problems, names)` of `files`, a map from path to text."""
    problems, names = [], set()
    for path, text in sorted(files.items()):
        text = STRING_OR_COMMENT.sub(lambda found: blank(found.group()), text)
        if not re.search(r"\bproptest\b", text):
            continue
        line = lambda at: f"{path}:{text.count(chr(10), 0, at) + 1}"
        for found in BLOCK.finditer(text):
            tests = TEST.findall(text[found.start(1) : end_of(text, found.start(1))]) if found.group(1) == "{" else []
            names.update(tests)
            if not tests:
                problems.append(f"{line(found.start())}: this `proptest!` holds no `#[test]` the night could name")
        for found in CONFIG.finditer(text):
            start, end = found.start(1), end_of(text, found.start(1))
            text = text[:start] + blank(text[start:end]) + text[end:]
        for found in OWN_NUMBER.finditer(text):
            problems.append(f"{line(found.start())}: this number of cases does not follow PROPTEST_CASES: use a `proptest!` block")
    return problems, names


def workflow_problems(text):
    lines = [line for line in text.splitlines() if not line.lstrip().startswith("#")]
    return [f"{NIGHTLY}: does not run the tests of `{call}`" for call in TAKES_THEM if not any(call in line for line in lines)]


def fewer_problems(names, fewer):
    """`cargo test` runs each test that has a filter in its name."""
    problems = [f"FEWER: no property test is called {name}" for name in fewer if name not in names]
    for name in fewer:
        problems += [f"FEWER: {name} runs with the others too, as {other} is in its name" for other in sorted(names - set(fewer)) if other in name]
    return problems


def sources():
    paths = (path for top in WHERE for path in (ROOT / top).rglob("*.rs"))
    return {
        path.relative_to(ROOT).as_posix(): path.read_text(encoding="utf-8")
        for path in paths
        if not {"target", "node_modules"} & set(path.relative_to(ROOT).parts)
    }


def self_test():
    block = "proptest! {\n    %s\n    // it's one\n    #[test]\n    fn %s(a in \"}{\") {}\n}\n"
    config = "#![proptest_config(%s)]"
    use = "use proptest::test_runner::{Config, TestRunner};\n"
    planted = {
        # The night could not name these.
        "a.rs": "#[test]\nfn a() { proptest!(|(a in 0..4)| { }); }\n",
        "b.rs": "proptest! {\n    fn b(a in 0..4) {}\n}\n",
        # These run 64 whatever the variable says.
        "c.rs": use + "fn c() { TestRunner::new(Config::with_cases(64)); }\n",
        "d.rs": use + "fn d() { TestRunner::new(Config {\n cases: 64, ..Config::default() }); }\n",
        "e.rs": use + "fn e() { let mut c = Config::default(); c.cases = 64; }\n",
        # In order.
        "f.rs": block.replace("!", " !", 1) % ("", "r#f"),
        "g.rs": "mod within {\n" + block % (config % "ProptestConfig::with_cases(64)", "g") + "}\n",
        "h.rs": "proptest::" + block % (config % "ProptestConfig {\n cases: 64, ..ProptestConfig::default() }", "h"),
        "i.rs": "// proptest! and with_cases(64)\nstruct I { cases: u8 }\nfn i(i: &mut I) { i.cases = 1; }\n",
    }
    problems, names = read(planted)
    wrong = []
    if sorted(problem.split(":")[0] for problem in problems) != ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"]:
        wrong += ["the planted files", *problems]
    if names != set("fgh"):
        wrong.append(f"the names: {sorted(names)}")
    both = "".join(f"  names=$(python3 -I {call})\n" for call in TAKES_THEM)
    if workflow_problems(f"run: |\n{both}"):
        wrong.append("the workflow in order")
    for call in TAKES_THEM:
        if len(workflow_problems(both.replace(f"  names=$(python3 -I {call})", f"  # {call}"))) != 1:
            wrong.append(f"the workflow without {call}")
    if fewer_problems({"a_law", "a_law_of_two"}, ("a_law",)):
        wrong.append("the names of FEWER in order")
    if [len(fewer_problems(*planted)) for planted in (({"b"}, ("a",)), ({"a_law", "a_law_of_two"}, ("a_law_of_two",)))] != [1, 1]:
        wrong.append("the names of FEWER")
    if wrong:
        print("SELF-TEST FAILED", *wrong, sep="\n  ")
        return 1
    print("self-test ok: 2 tests without a name and 3 numbers of a test's own were rejected, 4 files in order were not; a step or a name that is missing was, and a name that runs twice")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if argv not in ([], ["--filters"], ["--fewer"]):
        print(__doc__)
        return 2
    problems, names = read(sources())
    problems += workflow_problems((ROOT / NIGHTLY).read_text(encoding="utf-8"))
    problems += fewer_problems(names, FEWER)
    if not names:
        problems.append("no property test found at all")
    if problems:
        print(*problems, sep="\n", file=sys.stderr)
        return 1
    asked = FEWER if argv == ["--fewer"] else sorted(names - set(FEWER))
    print(*asked, sep="\n") if argv else print(f"property: the night runs each of the {len(names)} property tests")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
