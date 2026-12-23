//! A message's extent is the parser's to say (U33 re-review 2 addendum,
//! E2): `rustnative i18n merge` copies `Message::line..=Message::end_line`
//! instead of keeping its own copy of the continuation rule.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use rustnative_i18n::{Bundle, parse};

/// Message `id`'s lines as the parser read them, comment excluded.
fn lines_of<'a>(source: &'a str, bundle: &Bundle, id: &str) -> Vec<&'a str> {
    let message = &bundle.messages[id];
    let lines: Vec<&str> = source.lines().collect();
    lines[message.line - 1..message.end_line].to_vec()
}

// E2: a continuation line holding only a no-break space is text, so the
// message runs past it.
#[test]
fn a_message_ends_on_the_last_line_the_parser_read() {
    let source = "a =\n    one\n    \u{a0}\n    two\nb = B\n";
    let bundle = parse(source).unwrap();
    assert_eq!(lines_of(source, &bundle, "a"), ["a =", "    one", "    \u{a0}", "    two"]);
    assert_eq!(lines_of(source, &bundle, "b"), ["b = B"]);

    let source = "g =\n    one\n\n    two\n\nh = { $n ->\n    [one] o\n\n   *[other] x\n}\n";
    let bundle = parse(source).unwrap();
    assert_eq!(lines_of(source, &bundle, "g"), ["g =", "    one", "", "    two"]);
    assert_eq!(bundle.messages["h"].end_line, 10, "the closing `}}`, not the blank after it");
}

// E2: a no-break space before a name is not indentation, and not part of
// a name: the line is an error, not a second message.
#[test]
fn a_no_break_space_before_a_name_is_an_error() {
    let errors = parse("m = hi\n\u{a0}n = x\n").unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].line, 2, "{errors:?}");
    assert!(parse("m = hi\n\u{3000}n = x\n").is_err());
    // A space before `=` is still fine.
    assert!(parse("m   = hi\n").is_ok());
}

/// A small deterministic generator (no dependency): the files below are
/// every shape the continuation rule has to decide on, in random orders.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: usize) -> usize {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % bound
    }
}

const SHAPES: &[&str] = &[
    "NAME = text",
    "NAME =",
    "-NAME = term",
    "    one",
    "\ttabbed",
    "    \u{a0}",
    "    \u{a0}x\u{a0}",
    "  \u{3000}y",
    "",
    "   ",
    "\t",
    "# comment",
    "## group",
    "NAME = { $n ->",
    "    [one] o",
    "   *[other] x",
    "}",
    "  }",
    "    { \"  \" }",
    "    { -t0 } and { $v }",
    "\u{a0}",
    "\u{a0}NAME = x",
];

// E2: every message's lines, parsed alone, give the same message, for
// every file the parser accepts.
#[test]
fn every_messages_lines_reparse_alone_to_the_same_message() {
    let mut random = Lcg(0x5eed);
    let (mut accepted, mut multi_line) = (0, 0);
    for _ in 0..60_000 {
        let count = 1 + random.below(10);
        let mut source = String::new();
        for name in 0..count {
            let shape = SHAPES[random.below(SHAPES.len())];
            source.push_str(&shape.replace("NAME", &format!("m{name}")));
            source.push('\n');
        }
        let Ok(bundle) = parse(&source) else { continue };
        accepted += 1;
        for (id, message) in &bundle.messages {
            let alone = lines_of(&source, &bundle, id).join("\n");
            multi_line += usize::from(message.end_line > message.line);
            let again = parse(&alone)
                .unwrap_or_else(|errors| panic!("{alone:?} from {source:?}: {errors:?}"));
            assert_eq!(again.messages.len(), 1, "{alone:?} from {source:?}");
            let reparsed = &again.messages[id];
            assert_eq!(reparsed.pattern, message.pattern, "{alone:?} from {source:?}");
            assert_eq!(reparsed.end_line, message.end_line - message.line + 1);
        }
    }
    assert!(accepted > 2_000 && multi_line > 500, "{accepted} files, {multi_line} long messages");
}
