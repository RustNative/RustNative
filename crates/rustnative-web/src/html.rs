//! Writing the browser's tree as HTML text.
//!
//! One escaper serves every text node and every attribute value, and
//! [`Element`] has no way to carry unescaped markup, so there is no path by
//! which application text becomes markup (`W-SF-5`: escaping that cannot
//! be accidentally bypassed). The server writes its own documents with the
//! same [`escape_into`]. Whitespace is never added between elements: the
//! parsed document has exactly the element and text nodes the tree has,
//! which is what lets the runtime attach to it by walking both.
//!
//! Escaping keeps text from becoming markup, but some attributes are other
//! languages (`U26`). [`render_into`] is the one place an [`Element`]
//! becomes HTML, so it is where each attribute's context is enforced, for
//! every element whatever built it (the realizer, a mapper, a WebAssembly
//! subtree): a tag that is not a plain name, or that runs, loads, or
//! redirects something by itself ([`REFUSED_TAGS`]: `script`, `style`,
//! `base`, `iframe`, SVG `animate`/`set`, …), is written as a `span`; an
//! attribute name that is not a plain name is not written; an
//! event-handler attribute (`on…`) or `srcdoc` is not written;
//! and an address attribute (`href`, `src`, `action`, …) is written only
//! when it is a [`SafeUrl`] (or, on an image, a `data:image/` address),
//! otherwise `href` becomes `#` and the others are left out. The browser
//! runtime (`rn.js`) applies the same rules where it creates and patches
//! elements.
//!
//! The page shell's own addresses (`head.rs` links, the stylesheet, font,
//! and module links in `page.rs`) are written outside this sink:
//! both write every address (canonical, alternates, `og:image`, fonts,
//! module preloads, the stylesheet) through the same [`SafeUrl`] check,
//! as `#` when it fails.

use std::fmt::Write as _;

use crate::dom::{Child, Element};

/// Elements with no content and no end tag.
fn is_void(tag: &str) -> bool {
    matches!(tag, "input" | "hr" | "img" | "br" | "meta" | "link" | "source" | "col" | "wbr")
}

/// Appends `text` escaped for an HTML text node or a quoted attribute
/// value.
pub fn escape_into(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
}

/// `text` escaped for HTML.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_into(&mut out, text);
    out
}

/// An address a page may link to, post to, or load (`L7-F1`): an `http`,
/// `https`, `mailto`, or `tel` URL, or a relative one (a path, a query, a
/// fragment, or `//host/…`), with no control character anywhere and no
/// space at either end — a browser strips those before reading the scheme,
/// so `" javascript:…"`, or `java` and `script:…` with a tab between, is
/// `javascript:` to it.
/// Anything else, `javascript:`, `data:`, and `vbscript:` included, is
/// refused.
///
/// [`form::link`](crate::form::link) and [`form::form`](crate::form::form)
/// keep their addresses as `SafeUrl`s, and [`render_into`] writes no
/// address attribute that is not one; `rn.js`'s `safeUrl` is the same
/// check in the browser.
///
/// ```
/// use rustnative_web::SafeUrl;
///
/// assert!(SafeUrl::parse("https://example.com/a?b=1").is_some());
/// assert!(SafeUrl::parse("/notes/7").is_some());
/// assert!(SafeUrl::parse("mailto:someone@example.com").is_some());
/// assert!(SafeUrl::parse("javascript:alert(1)").is_none());
/// assert!(SafeUrl::parse(" javascript:alert(1)").is_none());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeUrl(String);

impl SafeUrl {
    /// The schemes an address may name.
    pub const SCHEMES: [&'static str; 4] = ["http", "https", "mailto", "tel"];

    /// `text` as an address, if it is a safe one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.chars().any(char::is_control) || text.starts_with(' ') || text.ends_with(' ') {
            return None;
        }
        // RFC 3986 / WHATWG: a scheme is what comes before the first `:`
        // when no `/`, `?`, or `#` comes first; otherwise it is relative.
        let scheme = text
            .split_once([':', '/', '?', '#'])
            .filter(|(before, _)| text.as_bytes().get(before.len()) == Some(&b':'))
            .map(|(before, _)| before);
        match scheme {
            None => Some(Self(text.to_owned())),
            Some(scheme)
                if Self::SCHEMES.iter().any(|allowed| allowed.eq_ignore_ascii_case(scheme)) =>
            {
                Some(Self(text.to_owned()))
            }
            Some(_) => None,
        }
    }

    /// Why [`Self::parse`] refuses `text`, for whoever wrote it: no more of
    /// it than the start of its scheme, since it can be a stranger's.
    pub(crate) fn refusal(text: &str) -> String {
        if text.chars().any(char::is_control) || text.starts_with(' ') || text.ends_with(' ') {
            return "it holds a control character, or a space at an end".to_owned();
        }
        let scheme: String = text.chars().take_while(|c| *c != ':').take(24).collect();
        format!("its scheme {scheme:?} is not one of {}", Self::SCHEMES.join(", "))
    }

    /// The address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `text` if it is a [`SafeUrl`], otherwise `#`: how the page shell
/// (`head.rs`, `page.rs`) writes an address it does not build itself.
pub(crate) fn address(text: &str) -> &str {
    if SafeUrl::parse(text).is_some() { text } else { "#" }
}

/// A tag or attribute name written as is: ASCII letters, digits, `-`,
/// `_`, `:`, and `.`, starting with a letter (`L7-F3`).
fn is_name(name: &str) -> bool {
    name.chars().next().is_some_and(|first| first.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

/// Attributes whose value is a URL.
const ADDRESS_ATTRIBUTES: [&str; 12] = [
    "href",
    "src",
    "action",
    "formaction",
    "xlink:href",
    "poster",
    "cite",
    "background",
    "ping",
    "manifest",
    "data",
    "codebase",
];

/// What `element`'s attribute `name` may be written as: `None` leaves it
/// out. Mirrored by `rn.js` `attrValue`.
fn attribute<'a>(tag: &str, name: &str, value: &'a str) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    if !is_name(name) || lower.starts_with("on") || lower == "srcdoc" {
        return None;
    }
    if !ADDRESS_ATTRIBUTES.contains(&lower.as_str()) {
        return Some(value);
    }
    let image = matches!(tag, "img" | "image") && matches!(lower.as_str(), "src" | "href");
    if SafeUrl::parse(value).is_some() || (image && value.starts_with("data:image/")) {
        Some(value)
    } else if lower == "href" {
        Some("#")
    } else {
        None
    }
}

/// Tags an element may not be written as (matched case-insensitively): each
/// runs script, loads or embeds another document or stylesheet, changes the
/// page's base address or metadata, or (SVG animation) sets an attribute,
/// such as `href`, to a value no address check sees. `rn.js` refuses the
/// same.
pub const REFUSED_TAGS: [&str; 19] = [
    "script",
    "style",
    "base",
    "meta",
    "link",
    "iframe",
    "frame",
    "frameset",
    "object",
    "embed",
    "applet",
    "portal",
    "noscript",
    "template",
    "animate",
    "set",
    "animatemotion",
    "animatetransform",
    "discard",
];

/// The tag `element` is written as: its own, or `span` when it is not a
/// plain name, has a prefix, or is a [`REFUSED_TAGS`] one.
fn tag_of(element: &Element) -> &str {
    let tag = element.tag.as_str();
    let refused = REFUSED_TAGS.iter().any(|refused| refused.eq_ignore_ascii_case(tag));
    // A prefix (`svg:script`) would name a refused element in a foreign
    // namespace, so a tag has none (review N1).
    if is_name(tag) && !tag.contains(':') && !refused { tag } else { "span" }
}

/// Appends `element` as HTML; see the [module documentation](self) for
/// what each tag and attribute may be.
pub fn render_into(out: &mut String, element: &Element) {
    let tag = tag_of(element);
    out.push('<');
    out.push_str(tag);
    for (name, value) in &element.attrs {
        if element.is_secret(name) {
            continue;
        }
        let Some(value) = attribute(tag, name, value) else { continue };
        out.push(' ');
        out.push_str(name);
        if !value.is_empty() {
            out.push_str("=\"");
            escape_into(out, value);
            out.push('"');
        }
    }
    out.push('>');
    if is_void(tag) {
        return;
    }
    // The parser drops a line break that comes first in these.
    if let ("textarea" | "pre", Some(Child::Text(text))) = (tag, element.children.first()) {
        if text.starts_with(['\n', '\r']) {
            out.push('\n');
        }
    }
    for child in &element.children {
        match child {
            Child::Text(text) => escape_into(out, text),
            Child::Element(child) => render_into(out, child),
        }
    }
    #[expect(clippy::let_underscore_must_use, reason = "formatting into a `String` cannot fail")]
    let _ = write!(out, "</{tag}>");
}

/// `element` as HTML.
///
/// ```
/// use rustnative_web::dom::Element;
/// use rustnative_web::html::render;
///
/// let element = Element::new("span").attr("title", "a \"b\"").text("<script>");
/// assert_eq!(render(&element), "<span title=\"a &quot;b&quot;\">&lt;script&gt;</span>");
/// ```
#[must_use]
pub fn render(element: &Element) -> String {
    let mut out = String::new();
    render_into(&mut out, element);
    out
}

/// A JSON value embedded in a `<script type="application/json">`: no
/// `</script`, `<!--`, or line/paragraph separator can end the element or
/// confuse a parser, because every `<`, `>`, `&`, U+2028, and U+2029 is a
/// JSON escape instead.
#[must_use]
pub fn json_for_script(value: &serde_json::Value) -> String {
    let text = value.to_string();
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_refuses_the_same_tags() {
        let line = crate::runtime::RUNTIME_JS
            .lines()
            .find(|line| line.starts_with("const REFUSED_TAGS = new Set(\""))
            .expect("rn.js names its refused tags");
        let names: Vec<&str> = line.split('"').nth(1).unwrap().split(' ').collect();
        assert_eq!(names, REFUSED_TAGS);
    }

    #[test]
    fn void_elements_have_no_end_tag_and_flags_no_value() {
        let input = Element::new("input").attr("value", "x").flag("disabled", true);
        assert_eq!(render(&input), "<input value=\"x\" disabled>");
    }

    // Web review, small: a text that began with an empty line lost it.
    #[test]
    fn a_first_line_break_is_written_twice_where_the_parser_drops_one() {
        for tag in ["textarea", "pre"] {
            let element = Element::new(tag).text("\none");
            assert_eq!(render(&element), format!("<{tag}>\n\none</{tag}>"));
            // The parser makes one line break of these two first.
            let element = Element::new(tag).text("\r\none");
            assert_eq!(render(&element), format!("<{tag}>\n\r\none</{tag}>"));
        }
        assert_eq!(render(&Element::new("p").text("\none")), "<p>\none</p>");
        assert_eq!(render(&Element::new("pre").text("one")), "<pre>one</pre>");
    }

    #[test]
    fn script_json_cannot_close_its_element() {
        let value = serde_json::json!({ "text": "</script><!-- & \u{2028}" });
        let json = json_for_script(&value);
        assert!(!json.contains('<') && !json.contains('>') && !json.contains('&'));
        let back: serde_json::Value = serde_json::from_str(&json).expect("still JSON");
        assert_eq!(back, value);
    }
}
