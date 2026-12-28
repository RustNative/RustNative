#!/usr/bin/env python3
"""No public signature of a published crate has text as its error (ERR-1).

Usage: python3 -I tools/ratchets/string_errors.py [--self-test]

A caller can only show a `String`: it cannot match on it, and what caused it
is lost. This reads the library code of every crate under `crates/` that is
published (`count.py` says what library code is) and prints each place where
the error of a `Result`, or an `Error` or `Err` type of a trait's
implementation, is text (`String`, `&str`, a `Box`, `Rc`, `Arc` or `Cow` of
one), a boxed `dyn Error`, `()`, or a `Vec`, a slice, an array, an `Option` or
a tuple with one of these in it. The limit is 0, and no option raises it.

A place counts when it is part of

- an item, a field or a method that is `pub`, also in a private module, since
  a `pub use` elsewhere can export it;
- a `pub` enum's variant, or anything in a `pub` trait;
- an implementation of a trait, unless its first line names a trait or a
  type that the crate declares and nowhere makes `pub`: nobody outside can
  call `TryFrom<Stored>` when `Stored` is private. A name that comes from
  another crate, by its path or by a `use` in that file, or that is a trait
  of the standard library, is not the crate's.

It is found wherever it stands there: what a function returns, what a
callback it takes is given, what a future in a bound ends with. `Result` may
be written with any path, and the crate's own type aliases are expanded
first. An alias of another crate (`io::Result<String>`) has the error that
crate gives it. An error that the application chooses is a
`rustnative_core::AppError`.

It reads names, not types, so it does not see: a type or `Result` renamed by a
`use … as` (`String as Text`, `Error as Failure`), a `Pin<Box<dyn Error>>`,
`&'static String`, `OsString`, a `serde_json::Value`, an `impl Display`, a
function that a macro writes, an associated type of another name than `Error`
and `Err`, or a name that a glob (`use serde_json::*`) brings in where the crate
has a private type of that name. A review has to.

`--self-test` runs the check over `canaries/string-errors/` and fails unless
it finds each line marked `// counted` there, and no other.
"""
import pathlib
import re
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True
import count  # noqa: E402  (`-I` leaves this folder out of the path)

# Where a comment, a string or a char literal may start.
LITERAL = re.compile(r"""//|/\*|(?<!\w)[bc]?r(?=#*")|(?<!\w)[bc]?"|b?'(?=\\|[^\\']')""")
RESULT = re.compile(r"\bResult\s*<")
ASSOCIATED = re.compile(r"\btype\s+(?:Error|Err)\s*=\s*([^;]+);")
ALIAS = re.compile(r"\btype\s+(\w+)\s*(<[^=;]*(?:=[^=;]*)*>)?\s*=\s*([^;]+);")
TEXT = r"(?:(?:\w+\s*::\s*)*String|(?:'\w+\s*,\s*)?str)"
UNTYPED = re.compile(
    rf"""^(?: (?:\w+\s*::\s*)*String
          | &\s*(?:'\w+\s*)?(?:mut\s+)?str
          | (?:\w+\s*::\s*)*(?:Box|Rc|Arc|Cow)\s*<\s*{TEXT}\s*>
          | (?:(?:\w+\s*::\s*)*(?:Box|Rc|Arc)\s*<|&)\s*(?:'\w+\s*)?\(?\s*dyn\b[^<>]*\bError\b.*
          | \(\s*\)
          )$""",
    re.X | re.S,
)
# What holds several errors, or perhaps one, is as untyped as what it holds.
HOLDER = re.compile(r"^(?:\w+\s*::\s*)*(?:Vec|VecDeque|Option|Box|Rc|Arc|Cow)\s*<")
PATH = re.compile(r"(?:::\s*)?\b\w+(?:\s*::\s*\w+)*")
# A private type of one of these names is not what `impl TryFrom<…>` names.
STANDARD = frozenset(
    "AsMut AsRef Borrow Clone Debug Default Deref DerefMut Display Drop Error Extend Fn FnMut FnOnce From "
    "FromIterator FromStr Future Hash Index Into IntoFuture IntoIterator Iterator Ord PartialEq PartialOrd Read Seek "
    "ToString TryFrom TryInto Write".split()
)
ATTRIBUTES = re.compile(r"(?:\s*#\s*!?\[(?:[^\[\]]|\[[^\[\]]*\])*\])*\s*")
PUB = re.compile(ATTRIBUTES.pattern + r"pub\s+(?!\()")


def without_literals(text):
    """`text` with each comment and literal blanked, its line breaks kept."""
    out, i = [], 0
    while found := LITERAL.search(text, i):
        end = count._skip_literal(text, found.start())
        out.append(text[i : found.start()])
        if end == found.start():
            end += 1
            out.append(text[found.start()])
        else:
            out.append(re.sub(r"[^\n]", " ", text[found.start() : end]))
        i = end
    return "".join(out) + text[i:]


def arguments(text, at):
    """The generic arguments from `at`, just past their `<`, and where their
    `>` is."""
    depth, start, found = 1, at, []
    for i in range(at, len(text)):
        char = text[i]
        if char in "<([{":
            depth += 1
        elif char in ")]}" or (char == ">" and text[i - 1] not in "-="):
            depth -= 1
            if depth == 0:
                found.append(text[start:i])
                return [one.strip() for one in found if one.strip()], i
        elif char == "," and depth == 1:
            found.append(text[start:i])
            start = i + 1
    return [], len(text)


def aliases_of(text):
    """The type aliases `text` declares: name -> (parameters, body)."""
    found = {}
    for alias in ALIAS.finditer(text):
        name, parameters, body = alias.groups()
        if name in ("Error", "Err", "Output"):
            continue  # an associated type
        parameters = arguments(parameters, 1)[0] if parameters else []
        split = [(one.split("=")[0].split(":")[0].strip(), one.partition("=")[2].strip()) for one in parameters]
        found[name] = ([one for one in split if not one[0].startswith("'")], body.strip())
    return found


def expanded(text, aliases, depth=0):
    """`text` with the aliases in it written out."""
    if depth == 6:
        return text
    out, i = [], 0
    for name in re.finditer(r"(?<![\w:])(?:(?:crate|self|super)\s*::\s*(?:\w+\s*::\s*)*)?(\w+)", text):
        if name.start() < i or name.group(1) not in aliases:
            continue
        opening = re.compile(r"\s*(?:::\s*)?<").match(text, name.end())
        given, end = arguments(text, opening.end()) if opening else ([], name.end() - 1)
        given = [one for one in given if not one.startswith("'")]
        parameters, body = aliases[name.group(1)]
        # `Result<T, E>` where the alias `Result` takes one is the real one.
        if len(given) > len(parameters):
            continue
        values = given + [default for _, default in parameters[len(given) :]]
        for (parameter, _), value in zip(parameters, values):
            if value:
                body = re.sub(rf"\b{parameter}\b", lambda _: value, body)
        inner = {other: alias for other, alias in aliases.items() if other != name.group(1)}
        out += [text[i : name.start()], expanded(body, inner, depth + 1)]
        i = end + 1
    return "".join(out) + text[i:]


def is_untyped(error):
    """Whether nobody can match on `error`."""
    error = error.strip()
    if UNTYPED.match(error):
        return True
    slice_of = re.match(r"^&\s*(?:'\w+\s*)?(?:mut\s+)?(?=\[)", error)
    error = error[slice_of.end() :] if slice_of else error
    holder = HOLDER.match(error)
    if holder:
        held = arguments(error, holder.end())[0]
    elif error[:1] in ("[", "(") and error[-1:] in ("]", ")"):
        held = arguments(error, 1)[0]
        held = [held[0].split(";")[0]] if held and error[0] == "[" else held
    else:
        return False
    return any(is_untyped(one) for one in held)


def untyped(text):
    """The errors in `text` nobody can match on."""
    for result in RESULT.finditer(text):
        given, _ = arguments(text, result.end())
        if len(given) == 2 and is_untyped(given[1]):
            yield given[1]


def signatures(text):
    """Every declaration in `text`, without its body: (where it starts, its
    text, the heads of the blocks it is in, outermost first)."""
    blocks, start, depth = [], 0, 0
    for found in re.finditer(r"[;{}()\[\],]", text):
        at, char = found.start(), found.group()
        if char in "([":
            depth += 1
        elif char in ")]":
            depth -= 1
        elif depth:
            # `[u8; 4]`, or a block among a call's arguments: in a body.
            continue
        elif char == ",":
            # Between the fields of a type, not in a function's bounds.
            if blocks and re.search(r"\b(?:struct|enum|union)\b", blocks[-1]) and not open_generics(text[start:at]):
                yield start, text[start : at + 1], tuple(blocks)
                start = at + 1
        else:
            yield start, text[start : at + (char == ";")], tuple(blocks)
            if char == "{":
                blocks.append(text[start:at])
            elif char == "}" and blocks:
                blocks.pop()
            start = at + 1


def open_generics(text):
    return len(re.findall(r"(?<![-=])>", text)) < text.count("<")


def imported(text, modules):
    """The names that the `use` lines of `text` bring in from other crates."""

    def leaves(tree, root):
        for one in arguments(tree + ">", 0)[0]:
            path, brace, inner = one.partition("{")
            segments = re.findall(r"\w+", path)
            top = root or (segments[0] if segments else "")
            if brace:
                yield from leaves(inner.rsplit("}", 1)[0], top)
            elif segments and top not in modules:
                yield segments[-1]

    return {name for tree in re.findall(r"\buse\s+([^;]+);", text) for name in leaves(tree, "")}


def names_private(header, private, foreign, modules):
    """Whether `header`, an implementation's first line, names a trait or a
    type that only its crate knows."""
    for path in PATH.finditer(header):
        segments = re.findall(r"\w+", path.group())
        if len(segments) == 1 and segments[0] in foreign | STANDARD:
            continue
        if len(segments) > 1 and (path.group().startswith(":") or segments[0] not in modules | private):
            continue
        if not private.isdisjoint(segments):
            return True
    return False


def is_public(head, blocks, private, foreign, modules):
    if PUB.match(head):
        return True
    if not blocks:
        return False
    block = blocks[-1]
    if re.search(r"\b(?:trait|enum)\b", block) and PUB.match(block):
        return True
    implemented = re.search(r"\bimpl\b.*\bfor\b(?!\s*<)", block, re.S)
    if not implemented or not re.search(r"\b(?:fn|type|const)\b", head):
        return False
    return not names_private(re.split(r"\bwhere\b", block)[0], private, foreign, modules)


def places(crate):
    """Each place in the library code of `crate`: (path, line, the error, the
    signature)."""
    files = [(path, without_literals(text)) for path, text in count.library_files(crate)]
    declared = {}
    for _, text in files:
        for name, alias in aliases_of(text).items():
            # Of two with one name, the one that would be reported.
            if name not in declared or any(untyped(alias[1])):
                declared[name] = alias
    private, public = set(), set()
    for _, text in files:
        for item in re.finditer(r"(\bpub\s+)?(?:unsafe\s+)?\b(?:trait|struct|enum|union)\s+(\w+)", text):
            (public if item.group(1) else private).add(item.group(2))
    private -= public
    modules = {"crate", "self", "super", "Self"}
    modules |= {name for _, text in files for name in re.findall(r"\bmod\s+(\w+)", text)}
    named = re.compile(r"\b(?:" + "|".join(["Result", "type Err", *map(re.escape, declared)]) + r")")
    for path, text in files:
        if not named.search(text):
            continue
        aliases = declared | aliases_of(text)
        foreign = imported(text, modules)
        for start, head, blocks in signatures(text):
            if not is_public(head, blocks, private, foreign, modules):
                continue
            line = text.count("\n", 0, start + ATTRIBUTES.match(head).end()) + 1
            own = ALIAS.search(head)
            inside = expanded(own.group(3), aliases) if own else expanded(head, aliases)
            errors = list(untyped(inside))
            associated = ASSOCIATED.search(head)
            if associated and is_untyped(expanded(associated.group(1).strip(), aliases)):
                errors.append(associated.group(1).strip())
            for error in errors:
                yield path, line, error, " ".join(head.split())


def published(crate):
    manifest = tomllib.loads((crate / "Cargo.toml").read_text(encoding="utf-8"))
    return manifest.get("package", {}).get("publish", True) is not False


def check(root):
    crates = [one for one in sorted((root / "crates").iterdir()) if (one / "src").is_dir() and published(one)]
    return len(crates), [place for crate in crates for place in places(crate)]


def self_test():
    root = HERE / "canaries" / "string-errors"
    read, found = check(root)
    found = [(path.relative_to(root).as_posix(), line) for path, line, _, _ in found]
    marked = [
        (path.relative_to(root).as_posix(), number)
        for path in sorted(root.rglob("*.rs"))
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1)
        if line.endswith("// counted")
    ]
    if read != 1 or not marked or sorted(found) != marked:
        print("SELF-TEST FAILED: the canary's marked lines were not found exactly")
        print("missed:", *sorted(set(marked) - set(found)), sep="\n  ")
        print("not marked:", *sorted(set(found) - set(marked)), sep="\n  ")
        return 1
    print(f"self-test ok: the canary's {len(marked)} planted errors were found, and nothing else")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if argv:
        print(__doc__)
        return 2
    read, found = check(ROOT)
    for path, line, error, signature in found:
        print(f"{path.relative_to(ROOT).as_posix()}:{line}: the error is `{error}`: {signature[:160]}")
    print(f"typed errors: {len(found)} places in {read} published crates, the limit is 0")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
