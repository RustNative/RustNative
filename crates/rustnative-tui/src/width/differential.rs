//! `Width` against the crate `unicode-width`, a second reading of the same
//! Unicode data by other hands. Where the two differ is written down here
//! with its reason, and nothing else may: a slip in the table, or in the rules
//! over it, is a difference no list has.

use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use super::{Class, Width, class, graphemes};

/// The first and last character, the cells we give each, and the cells
/// `unicode-width` does.
type Range = (u32, u32, usize, usize);

/// Characters of Unicode 18, which `unicode-width` 0.2.3 knows and Unicode 17,
/// the version of our table, has not.
#[rustfmt::skip]
const UNASSIGNED: &[Range] = &[
    (0x05C8, 0x05C9, 1, 0), (0x0B53, 0x0B54, 1, 0), (0x1ADE, 0x1ADF, 1, 0),
    (0x1AEC, 0x1AF0, 1, 0), (0x10ECB, 0x10ECF, 1, 0), (0x10EF0, 0x10EF9, 1, 0),
    (0x11DF0, 0x11DF0, 1, 0), (0x18CD6, 0x18CDA, 1, 2), (0x18D1F, 0x18D20, 1, 2),
    (0x18E00, 0x19191, 1, 2), (0x191A0, 0x191D2, 1, 2), (0x1B123, 0x1B128, 1, 2),
    (0x1B168, 0x1B168, 1, 2), (0x1D127, 0x1D128, 1, 0), (0x1D250, 0x1D252, 1, 0),
    (0x1D25B, 0x1D25C, 1, 0), (0x1D25F, 0x1D25F, 1, 0), (0x1D280, 0x1D281, 1, 0),
    (0x1F1AE, 0x1F1AE, 1, 2), (0x1F6D9, 0x1F6D9, 1, 2), (0x1F7DA, 0x1F7DA, 1, 2),
    (0x1FA8B, 0x1FA8D, 1, 2), (0x1FACC, 0x1FACC, 1, 2), (0x1FADD, 0x1FADD, 1, 2),
    (0x1FAEB, 0x1FAEB, 1, 2), (0x1FAF9, 0x1FAFA, 1, 2),
];

/// What a font draws nothing for (`Default_Ignorable_Code_Point`): two fillers
/// that terminals give their cells to, and code points not yet assigned.
#[rustfmt::skip]
const IGNORABLE: &[Range] = &[
    (0x2065, 0x2065, 1, 0), (0x3164, 0x3164, 2, 0), (0xFFA0, 0xFFA0, 1, 0),
    (0xFFF0, 0xFFF8, 1, 0), (0xE0000, 0xE0000, 1, 0), (0xE0002, 0xE001F, 1, 0),
    (0xE0080, 0xE00FF, 1, 0), (0xE01F0, 0xE0FFF, 1, 0),
];

/// Spacing marks, and letters that join a neighbour. In text they are inside a
/// cluster, which is as wide as its first character; alone they are drawn, and
/// need a cell.
#[rustfmt::skip]
const MARKS: &[Range] = &[
    (0x09BE, 0x09BE, 1, 0), (0x09D7, 0x09D7, 1, 0), (0x0B3E, 0x0B3E, 1, 0),
    (0x0B57, 0x0B57, 1, 0), (0x0BBE, 0x0BBE, 1, 0), (0x0BD7, 0x0BD7, 1, 0),
    (0x0CC0, 0x0CC0, 1, 0), (0x0CC2, 0x0CC2, 1, 0), (0x0CC7, 0x0CC8, 1, 0),
    (0x0CCA, 0x0CCB, 1, 0), (0x0CD5, 0x0CD6, 1, 0), (0x0D3E, 0x0D3E, 1, 0),
    (0x0D4E, 0x0D4E, 1, 0), (0x0D57, 0x0D57, 1, 0), (0x0DCF, 0x0DCF, 1, 0),
    (0x0DDF, 0x0DDF, 1, 0), (0x1715, 0x1715, 1, 0), (0x1734, 0x1734, 1, 0),
    (0x1B35, 0x1B35, 1, 0), (0x1B3B, 0x1B3B, 1, 0), (0x1B3D, 0x1B3D, 1, 0),
    (0x1B43, 0x1B44, 1, 0), (0x1BAA, 0x1BAA, 1, 0), (0x1BF2, 0x1BF3, 1, 0),
    (0x302E, 0x302F, 2, 0), (0xA953, 0xA953, 1, 0), (0xA9C0, 0xA9C0, 1, 0),
    (0x111C0, 0x111C0, 1, 0), (0x111C2, 0x111C3, 1, 0), (0x11235, 0x11235, 1, 0),
    (0x1133E, 0x1133E, 1, 0), (0x1134D, 0x1134D, 1, 0), (0x11357, 0x11357, 1, 0),
    (0x113B8, 0x113B8, 1, 0), (0x113C2, 0x113C2, 1, 0), (0x113C5, 0x113C5, 1, 0),
    (0x113C7, 0x113C9, 1, 0), (0x113CF, 0x113CF, 1, 0), (0x113D1, 0x113D1, 1, 0),
    (0x114B0, 0x114B0, 1, 0), (0x114BD, 0x114BD, 1, 0), (0x115AF, 0x115AF, 1, 0),
    (0x116B6, 0x116B6, 1, 0), (0x11930, 0x11930, 1, 0), (0x1193D, 0x1193D, 1, 0),
    (0x1193F, 0x1193F, 1, 0), (0x11941, 0x11941, 1, 0), (0x11A84, 0x11A89, 1, 0),
    (0x11D46, 0x11D46, 1, 0), (0x11F02, 0x11F02, 1, 0), (0x11F41, 0x11F41, 1, 0),
    (0x16FF0, 0x16FF1, 2, 0), (0x1D165, 0x1D166, 1, 0), (0x1D16D, 0x1D172, 1, 0),
];

/// Format characters and separators, none of which our table gives a cell;
/// `unicode-width` counts those a font may draw.
#[rustfmt::skip]
const FORMAT: &[Range] = &[
    (0x0600, 0x0604, 0, 1), (0x06DD, 0x06DD, 0, 1), (0x2028, 0x2029, 0, 1),
    (0xFFF9, 0xFFFB, 0, 1), (0x110BD, 0x110BD, 0, 1), (0x110CD, 0x110CD, 0, 1),
    (0x13430, 0x1343F, 0, 1),
];

/// The soft hyphen, one cell as `wcwidth` has it; a Khmer vowel and a Khmer
/// abbreviation that `unicode-width` measures by the letters they stand for;
/// two signs it makes an exception of; and code points not assigned among the
/// Hangul vowels and finals.
#[rustfmt::skip]
const OTHERS: &[Range] = &[
    (0x00AD, 0x00AD, 1, 0), (0x17A4, 0x17A4, 1, 2), (0x17D8, 0x17D8, 1, 3),
    (0x2D7F, 0x2D7F, 0, 1), (0xA8FA, 0xA8FA, 1, 0), (0xD7C7, 0xD7CA, 0, 1),
    (0xD7FC, 0xD7FF, 0, 1),
];

/// In a CJK context, letters and accents that are East Asian Ambiguous: two
/// cells for us, as for every ambiguous character. `unicode-width` keeps them
/// at one.
#[rustfmt::skip]
const CJK_LETTERS: &[Range] = &[
    (0x00A8, 0x00A8, 2, 1), (0x00AA, 0x00AA, 2, 1), (0x00B4, 0x00B4, 2, 1),
    (0x00B8, 0x00B8, 2, 1), (0x00BA, 0x00BA, 2, 1), (0x00C6, 0x00C6, 2, 1),
    (0x00D0, 0x00D0, 2, 1), (0x00D8, 0x00D8, 2, 1), (0x00DE, 0x00E1, 2, 1),
    (0x00E6, 0x00E6, 2, 1), (0x00E8, 0x00EA, 2, 1), (0x00EC, 0x00ED, 2, 1),
    (0x00F0, 0x00F0, 2, 1), (0x00F2, 0x00F3, 2, 1), (0x00F8, 0x00FA, 2, 1),
    (0x00FC, 0x00FC, 2, 1), (0x00FE, 0x00FE, 2, 1), (0x0101, 0x0101, 2, 1),
    (0x0111, 0x0111, 2, 1), (0x0113, 0x0113, 2, 1), (0x011B, 0x011B, 2, 1),
    (0x0126, 0x0127, 2, 1), (0x012B, 0x012B, 2, 1), (0x0131, 0x0133, 2, 1),
    (0x0138, 0x0138, 2, 1), (0x013F, 0x0142, 2, 1), (0x0144, 0x0144, 2, 1),
    (0x0148, 0x014B, 2, 1), (0x014D, 0x014D, 2, 1), (0x0152, 0x0153, 2, 1),
    (0x0166, 0x0167, 2, 1), (0x016B, 0x016B, 2, 1), (0x01CE, 0x01CE, 2, 1),
    (0x01D0, 0x01D0, 2, 1), (0x01D2, 0x01D2, 2, 1), (0x01D4, 0x01D4, 2, 1),
    (0x01D6, 0x01D6, 2, 1), (0x01D8, 0x01D8, 2, 1), (0x01DA, 0x01DA, 2, 1),
    (0x01DC, 0x01DC, 2, 1), (0x0251, 0x0251, 2, 1), (0x0261, 0x0261, 2, 1),
    (0x02C4, 0x02C4, 2, 1), (0x02C7, 0x02C7, 2, 1), (0x02C9, 0x02CB, 2, 1),
    (0x02CD, 0x02CD, 2, 1), (0x02D0, 0x02D0, 2, 1), (0x02D8, 0x02DB, 2, 1),
    (0x02DD, 0x02DD, 2, 1), (0x02DF, 0x02DF, 2, 1), (0x0391, 0x03A1, 2, 1),
    (0x03A3, 0x03A9, 2, 1), (0x03B1, 0x03C1, 2, 1), (0x03C3, 0x03C9, 2, 1),
    (0x0401, 0x0401, 2, 1), (0x0410, 0x044F, 2, 1), (0x0451, 0x0451, 2, 1),
    (0x207F, 0x207F, 2, 1), (0x2113, 0x2113, 2, 1), (0x2126, 0x2126, 2, 1),
    (0x212B, 0x212B, 2, 1),
];

/// In a CJK context, symbols that are not East Asian Ambiguous and that
/// `unicode-width` widens for being like some that are.
#[rustfmt::skip]
const CJK_SYMBOLS: &[Range] = &[
    (0x0387, 0x0387, 1, 2), (0x2150, 0x2152, 1, 2), (0x2155, 0x215A, 1, 2),
    (0x219A, 0x219B, 1, 2), (0x21AE, 0x21AE, 1, 2), (0x21CE, 0x21CF, 1, 2),
    (0x2204, 0x2204, 1, 2), (0x2209, 0x2209, 1, 2), (0x220C, 0x220C, 1, 2),
    (0x2224, 0x2224, 1, 2), (0x2226, 0x2226, 1, 2), (0x2241, 0x2241, 1, 2),
    (0x2249, 0x2249, 1, 2), (0x2262, 0x2262, 1, 2), (0x2270, 0x2271, 1, 2),
    (0x2284, 0x2285, 1, 2), (0x2288, 0x2289, 1, 2), (0x24EA, 0x24EA, 1, 2),
    (0x2574, 0x2574, 1, 2), (0x2616, 0x2617, 1, 2), (0x2780, 0x2793, 1, 2),
    (0x1F10B, 0x1F10C, 1, 2),
];

/// Every character of Unicode; a surrogate is none.
fn characters() -> impl Iterator<Item = char> {
    '\0'..=char::MAX
}

/// Our cells for `text`, and `unicode-width`'s.
fn both(text: &str, cjk: bool) -> (usize, usize) {
    let ours = Width::with_ambiguous_wide(cjk).of(text);
    (ours, if cjk { text.width_cjk() } else { text.width() })
}

/// The characters that differ, each with both answers.
fn differing(cjk: bool) -> Vec<(char, usize, usize)> {
    characters()
        // `unicode-width` has no answer for a control character.
        .filter(|character| character.width().is_some())
        .filter_map(|character| {
            let (ours, theirs) = both(character.encode_utf8(&mut [0; 4]), cjk);
            (ours != theirs).then_some((character, ours, theirs))
        })
        .collect()
}

/// The characters of `lists`, in order, each with both answers.
fn listed(lists: &[&[Range]]) -> Vec<(char, usize, usize)> {
    let mut all: Vec<_> = lists
        .iter()
        .flat_map(|list| list.iter())
        .flat_map(|&(first, last, ours, theirs)| {
            (first..=last).filter_map(char::from_u32).map(move |it| (it, ours, theirs))
        })
        .collect();
    all.sort_unstable();
    all
}

/// Fails with what is in one of the two only.
fn assert_same(found: &[(char, usize, usize)], written: &[(char, usize, usize)]) {
    let only = |these: &[(char, usize, usize)], those: &[(char, usize, usize)]| {
        let only = these.iter().filter(|it| those.binary_search(it).is_err());
        only.map(|(it, ours, theirs)| format!("U+{:04X} {ours} {theirs}", u32::from(*it)))
            .collect::<Vec<_>>()
    };
    let (new, gone) = (only(found, written), only(written, found));
    assert!(new.is_empty(), "differ (ours, theirs), and no list says so: {new:?}");
    assert!(gone.is_empty(), "are listed, and do not differ so: {gone:?}");
}

#[test]
fn a_character_is_as_wide_as_unicode_width_has_it_but_for_the_listed() {
    let shared = [UNASSIGNED, IGNORABLE, MARKS, FORMAT, OTHERS];
    assert_same(&differing(false), &listed(&shared));
    let cjk = [&shared[..], &[CJK_LETTERS, CJK_SYMBOLS]].concat();
    assert_same(&differing(true), &listed(&cjk));
}

#[test]
fn a_presentation_selector_changes_the_width_unicode_width_has_it_change() {
    for cjk in [false, true] {
        let alike = |character: &char| {
            let (ours, theirs) = both(character.encode_utf8(&mut [0; 4]), cjk);
            !character.is_control() && ours == theirs
        };
        for character in characters().filter(alike) {
            for shown in ["\u{FE0F}", "\u{FE0F}\u{20E3}"] {
                let (ours, theirs) = both(&format!("{character}{shown}"), cjk);
                assert_eq!(ours, theirs, "{character:?} drawn as an emoji, CJK {cjk}");
            }
            // Ours makes one cell of every emoji followed by VS15;
            // `unicode-width` only of those Unicode registers the pair for,
            // and in a CJK context of none.
            let (ours, theirs) = both(&format!("{character}\u{FE0E}"), cjk);
            let ours_alone = class(character) == Class::Emoji && (ours, theirs) == (1, 2);
            assert!(
                ours == theirs || ours_alone,
                "{character:?} drawn as text, CJK {cjk}: {ours}, {theirs}"
            );
            // After what takes no skin tone `unicode-width` counts the tone
            // as well, and the terminal is given one cluster.
            let (ours, theirs) = both(&format!("{character}\u{1F3FD}"), cjk);
            assert!(theirs != 2 || ours == 2, "{character:?} with a skin tone, CJK {cjk}: {ours}");
        }
    }
}

#[test]
fn a_cluster_is_as_wide_as_unicode_width_has_it_but_for_the_listed() {
    for text in [
        "e\u{301}",
        "\u{1112}\u{1161}\u{11AB}", // a Hangul syllable from its three parts
        "か\u{3099}",
        "ក\u{17D2}ក",
        "🇯🇵",
        "🇫",
        "👩\u{200D}👩\u{200D}👧",
        "👩🏽\u{200D}🚀",
        "⛹🏽\u{200D}♂\u{FE0F}",
        "🏳\u{FE0F}\u{200D}🌈",
        "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
    ] {
        assert_eq!(graphemes(text).count(), 1, "{text:?} is one cluster");
        let (ours, theirs) = both(text, false);
        assert_eq!(ours, theirs, "{text:?}");
    }
    // `unicode-width` adds up the characters of these; a cluster is one place
    // to us, as wide as its first character.
    for (text, expected) in [
        ("कि", (1, 2)),
        ("क\u{94D}षि", (1, 3)),
        ("กำ", (1, 2)),
        ("நி", (1, 2)),
        ("❤\u{200D}🔥", (1, 3)), // joined, with the first left as text
        ("\u{600}\u{661}", (1, 2)),
    ] {
        assert_eq!(graphemes(text).count(), 1, "{text:?} is one cluster");
        assert_eq!(both(text, false), expected, "{text:?}");
    }
}
