//! Upper and lower case where a language differs from Unicode's default:
//! Turkish and Azerbaijani (two letters i), Lithuanian (an i that keeps its
//! dot under an accent) and Greek (capitals without accents). As
//! `SpecialCasing.txt` and ICU have it; Greek in the monotonic spelling, so
//! an ancient text's breathings stay.

/// The letter Lithuanian keeps a dot on, where an accent follows.
const DOTTED: [char; 3] = ['I', 'J', 'Į'];
const ACCENTS: [char; 3] = ['\u{300}', '\u{301}', '\u{303}'];
const DOT: char = '\u{307}';

/// The language of `locale`, a BCP 47 tag.
fn language(locale: &str) -> String {
    locale.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase()
}

/// `text` upper-cased as `locale` (a BCP 47 tag) does.
#[must_use]
pub fn uppercase(locale: &str, text: &str) -> String {
    match language(locale).as_str() {
        "tr" | "az" => text.replace('i', "İ").to_uppercase(),
        "lt" => {
            let mut before = ' ';
            let mut kept = text.to_owned();
            kept.retain(|c| {
                let dotted = matches!(before, 'i' | 'j' | 'į');
                before = c;
                !(c == DOT && dotted)
            });
            kept.to_uppercase()
        }
        "el" => greek(text),
        _ => text.to_uppercase(),
    }
}

/// `text` lower-cased as `locale` (a BCP 47 tag) does.
#[must_use]
pub fn lowercase(locale: &str, text: &str) -> String {
    match language(locale).as_str() {
        "tr" | "az" => {
            text.replace("I\u{307}", "i").replace('İ', "i").replace('I', "ı").to_lowercase()
        }
        "lt" => {
            let text = text.replace('Ì', "I\u{300}").replace('Í', "I\u{301}");
            let text = text.replace('Ĩ', "I\u{303}");
            let mut out = String::with_capacity(text.len());
            let mut rest = text.chars().peekable();
            while let Some(c) = rest.next() {
                out.push(c);
                if DOTTED.contains(&c) && rest.peek().is_some_and(|next| ACCENTS.contains(next)) {
                    out.push(DOT);
                }
            }
            out.to_lowercase()
        }
        _ => text.to_lowercase(),
    }
}

/// Greek capitals: without the accent, and with a dialytika where only the
/// accent said that two vowels are not one sound (`Μάιος`, `ΜΑΪΟΣ`). The
/// word `ή` ("or") keeps its accent.
fn greek(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut accented = false;
    let mut before: Option<char> = None;
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        let letter = |c: Option<&char>| c.is_some_and(|c| c.is_alphabetic());
        let alone = !letter(before.as_ref()) && !letter(rest.peek());
        let plain = match c {
            'ή' | 'Ή' if alone => None,
            'ά' | 'Ά' => Some('Α'),
            'έ' | 'Έ' => Some('Ε'),
            'ή' | 'Ή' => Some('Η'),
            'ί' | 'Ί' => Some('Ι'),
            'ό' | 'Ό' => Some('Ο'),
            'ύ' | 'Ύ' => Some('Υ'),
            'ώ' | 'Ώ' => Some('Ω'),
            _ => None,
        };
        match (c, plain) {
            (_, Some(plain)) => out.push(plain),
            ('ΐ', _) => out.push('Ϊ'),
            ('ΰ', _) => out.push('Ϋ'),
            ('ι' | 'Ι', _) if accented => out.push('Ϊ'),
            ('υ' | 'Υ', _) if accented => out.push('Ϋ'),
            _ => out.extend(c.to_uppercase()),
        }
        accented = plain.is_some();
        before = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{lowercase, uppercase};

    // L2-F15, the web's half: each as `toLocaleUpperCase` and
    // `toLocaleLowerCase` write it.
    #[test]
    fn four_languages_have_a_case_of_their_own() {
        for (locale, text, upper, lower) in [
            ("tr", "Iğdır İzmir i", "IĞDIR İZMİR İ", "ığdır izmir i"),
            ("az-Latn", "Iğdır i", "IĞDIR İ", "ığdır i"),
            (
                "lt",
                "J\u{301}i\u{307}\u{300} Ìj",
                "J\u{301}I\u{300} ÌJ",
                "j\u{307}\u{301}i\u{307}\u{300} i\u{307}\u{300}j",
            ),
            // Only the dot of an i goes, and nothing else after one.
            ("lt", "kaip z\u{307}", "KAIP Z\u{307}", "kaip z\u{307}"),
            ("el", "Μάιος ή Αΐδης, ήλιος", "ΜΑΪΟΣ Ή ΑΪΔΗΣ, ΗΛΙΟΣ", "μάιος ή αΐδης, ήλιος"),
            ("el", "όλα και ώρα υγεία άυλος", "ΟΛΑ ΚΑΙ ΩΡΑ ΥΓΕΙΑ ΑΫΛΟΣ", "όλα και ώρα υγεία άυλος"),
            ("el", "νέος ύμνος, πραΰνω", "ΝΕΟΣ ΥΜΝΟΣ, ΠΡΑΫΝΩ", "νέος ύμνος, πραΰνω"),
            ("de", "Straße I", "STRASSE I", "straße i"),
            ("", "Iı", "II", "iı"),
        ] {
            assert_eq!(uppercase(locale, text), upper, "{locale}");
            assert_eq!(lowercase(locale, text), lower, "{locale}");
        }
    }
}
