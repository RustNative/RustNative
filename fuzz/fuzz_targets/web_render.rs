//! The XSS oracle. Application text goes everywhere it can: into each node
//! kind that carries text, into every attribute-bearing element (as values),
//! and, unprefixed, as a tag name and an attribute name. The output is read
//! the way a browser's tokenizer reads it (html5ever, switching to raw text
//! inside `textarea`, `title`, `script`, `style`, … and to plain text after
//! `plaintext`), and must hold three things:
//!
//! - the text adds no element, attribute, or comment: the structure is the
//!   one a placeholder text renders, apart from what the text names;
//! - a name the text gives is written only as `rustnative_web::html`
//!   documents: a tag that is not a plain name, has a prefix, or is refused
//!   becomes a `span`; an attribute that is not a plain name, is an `on…`
//!   handler, or is `srcdoc` is left out;
//! - every address attribute written holds a `SafeUrl` (`href` may be `#`,
//!   an image's `src`/`href` a `data:image/` address).
#![no_main]
use std::cell::RefCell;
use std::sync::OnceLock;

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use libfuzzer_sys::fuzz_target;
use rustnative_core::{Node, Theme};
use rustnative_web::SafeUrl;
use rustnative_web::dom::Element;

/// A start tag `name`, an end tag `/name`, or a comment `!--`, with the
/// start tag's attributes (name, value) as the tokenizer read them.
type Tag = (String, Vec<(String, String)>);

/// Tags with their attribute names only.
type Names = Vec<(String, Vec<String>)>;

#[derive(Default)]
struct Structure(RefCell<Vec<Tag>>);

impl TokenSink for Structure {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => {
                let name = tag.name.to_string();
                let attrs = tag
                    .attrs
                    .iter()
                    .map(|attr| (attr.name.local.to_string(), attr.value.to_string()))
                    .collect();
                let start = tag.kind == TagKind::StartTag;
                let label = if start { name.clone() } else { format!("/{name}") };
                self.0.borrow_mut().push((label, attrs));
                if start {
                    return match name.as_str() {
                        "textarea" | "title" => TokenSinkResult::RawData(RawKind::Rcdata),
                        "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                            TokenSinkResult::RawData(RawKind::Rawtext)
                        }
                        "script" => TokenSinkResult::RawData(RawKind::ScriptData),
                        "plaintext" => TokenSinkResult::Plaintext,
                        _ => TokenSinkResult::Continue,
                    };
                }
            }
            Token::CommentToken(_) => self.0.borrow_mut().push(("!--".to_owned(), Vec::new())),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn structure(html: &str) -> Vec<Tag> {
    let tokenizer = Tokenizer::new(Structure::default(), TokenizerOpts::default());
    let queue = BufferQueue::default();
    queue.push_back(StrTendril::from_slice(html));
    let _ = tokenizer.feed(&queue);
    tokenizer.end();
    tokenizer.sink.0.take()
}

/// Tags with attribute names only: what "the structure" compares.
fn names(tags: &[Tag]) -> Names {
    tags.iter()
        .map(|(tag, attrs)| (tag.clone(), attrs.iter().map(|(name, _)| name.clone()).collect()))
        .collect()
}

/// The attributes whose value is an address (`rustnative_web::html`'s
/// documented list).
const ADDRESSES: [&str; 12] = [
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

/// Every address attribute written holds a safe address.
fn assert_addresses(tags: &[Tag], html: &str) {
    for (tag, attrs) in tags {
        let image = matches!(tag.as_str(), "img" | "image");
        for (name, value) in attrs {
            if !ADDRESSES.contains(&name.as_str()) {
                continue;
            }
            let safe = SafeUrl::parse(value).is_some()
                || (name == "href" && value == "#")
                || (image
                    && matches!(name.as_str(), "src" | "href")
                    && value.starts_with("data:image/"));
            assert!(safe, "<{tag} {name}={value:?}> is not a safe address: {html}");
        }
    }
}

/// The tags `rustnative_web::html` documents it refuses (its own list is
/// pinned to `rn.js`'s by `the_runtime_refuses_the_same_tags`).
const REFUSED_TAGS: [&str; 19] = [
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

/// What never changes between inputs, made once: the theme, and the
/// structures the placeholder text "p" renders to.
struct Fixed {
    theme: Theme,
    view: Names,
    tree: Names,
}

fn fixed() -> &'static Fixed {
    static FIXED: OnceLock<Fixed> = OnceLock::new();
    FIXED.get_or_init(|| {
        let theme = Theme::default();
        let view = names(&structure(&rustnative_web::render(&hostile_view("p"), &theme).html));
        let tree = names(&structure(&rustnative_web::html::render(&hostile_tree("p"))));
        Fixed { theme, view, tree }
    })
}

/// A plain name, as the renderer defines it.
fn is_name(name: &str) -> bool {
    name.chars().next().is_some_and(|first| first.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

fn is_void(tag: &str) -> bool {
    matches!(tag, "input" | "hr" | "img" | "br" | "meta" | "link" | "source" | "col" | "wbr")
}

/// The same tree as `application_text_never_adds_an_element_or_attribute`
/// (`crates/rustnative-web/tests/contexts.rs`) builds.
fn hostile_tree(text: &str) -> Element {
    let named = format!("zz{text}");
    Element::new("div")
        .attr("id", text)
        .attr("class", text)
        .attr("title", text)
        .attr("aria-label", text)
        .attr("data-x", text)
        .text(text)
        .child(Element::new("a").attr("href", text).text(text))
        .child(Element::new("input").attr("value", text).attr("placeholder", text))
        .child(Element::new("img").attr("src", text).attr("alt", text))
        .child(Element::new("textarea").text(text))
        .child(Element::new("span").attr(&named, "x"))
        .child(Element::new(&named).text("inside"))
}

const SAFE: &str = "https://example.com/";

/// `text` itself as a tag name and as attribute names: one with a safe
/// value, one with `text` as its value.
fn named_tree(text: &str) -> Element {
    Element::new("div")
        .child(Element::new(text).attr(text, SAFE).text("inside"))
        .child(Element::new("span").attr(text, text))
}

/// Whether attribute `name` with `value` is written on `tag`.
fn written(tag: &str, name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let image = matches!(tag, "img" | "image") && matches!(lower.as_str(), "src" | "href");
    is_name(name)
        && !lower.starts_with("on")
        && lower != "srcdoc"
        && (!ADDRESSES.contains(&lower.as_str())
            || SafeUrl::parse(value).is_some()
            || lower == "href"
            || (image && value.starts_with("data:image/")))
}

/// What `named_tree(text)` must read as.
fn named_expected(text: &str) -> Names {
    let lower = text.to_ascii_lowercase();
    let refused = REFUSED_TAGS.contains(&lower.as_str());
    let tag = if is_name(text) && !text.contains(':') && !refused { text } else { "span" };
    let attrs = |on: &str, value: &str| {
        if written(on, text, value) { vec![lower.clone()] } else { Vec::new() }
    };
    let mut out =
        vec![("div".to_owned(), Vec::new()), (tag.to_ascii_lowercase(), attrs(tag, SAFE))];
    if tag.eq_ignore_ascii_case("plaintext") {
        // Everything after `<plaintext>` is text to a browser.
        return out;
    }
    if !is_void(tag) {
        out.push((format!("/{}", tag.to_ascii_lowercase()), Vec::new()));
    }
    out.push(("span".to_owned(), attrs("span", text)));
    out.push(("/span".to_owned(), Vec::new()));
    out.push(("/div".to_owned(), Vec::new()));
    out
}

/// Every node kind that shows application text, keyed by it too.
fn hostile_view(text: &str) -> Node {
    Node::column(
        format!("c{text}"),
        [
            Node::label(format!("l{text}"), text),
            Node::button(format!("b{text}"), text),
            Node::link(format!("a{text}"), text),
            Node::text_input(format!("t{text}"), text),
            Node::multiline_text(format!("m{text}"), text),
        ],
    )
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };

    let fixed = fixed();
    let view = rustnative_web::render(&hostile_view(text), &fixed.theme).html;
    let tags = structure(&view);
    assert_addresses(&tags, &view);
    assert_eq!(names(&tags), fixed.view, "{view}");

    let html = rustnative_web::html::render(&named_tree(text));
    let tags = structure(&html);
    assert_addresses(&tags, &html);
    assert_eq!(names(&tags), named_expected(text), "{html}");

    let html = rustnative_web::html::render(&hostile_tree(text));
    let tags = structure(&html);
    assert_addresses(&tags, &html);
    let (mut found, mut expected) = (names(&tags), fixed.tree.clone());
    let named = format!("zz{text}").to_ascii_lowercase();
    let plain =
        named.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'));
    for (tag, names) in &mut found {
        if *tag == named {
            "zzp".clone_into(tag);
        } else if *tag == format!("/{named}") {
            "/zzp".clone_into(tag);
        }
        for name in names.iter_mut() {
            if *name == named {
                "zzp".clone_into(name);
            }
        }
    }
    if SafeUrl::parse(text).is_none() && !text.starts_with("data:image/") {
        for (tag, names) in &mut expected {
            if tag == "img" {
                names.retain(|name| name != "src");
            }
        }
    }
    for (tag, names) in &mut expected {
        if !plain || named.contains(':') {
            if tag == "zzp" {
                "span".clone_into(tag);
            } else if tag == "/zzp" {
                "/span".clone_into(tag);
            }
        }
        if !plain {
            names.retain(|name| name != "zzp");
        }
    }
    assert_eq!(found, expected, "{html}");
});
