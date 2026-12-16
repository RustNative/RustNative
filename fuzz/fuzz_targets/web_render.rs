//! The XSS oracle: application text put everywhere it can go — into each
//! node kind that carries text, and into every attribute-bearing element —
//! adds no element, attribute, or comment, as a browser's tokenizer (html5ever,
//! switching to raw text inside `textarea`, `title`, `script`, `style`)
//! reads the output. The structure must be the one a placeholder text
//! renders, apart from what the text names (a tag, an attribute name), which
//! is written only when it is a plain name, and an image address that is not
//! a `SafeUrl`.
#![no_main]
use std::cell::RefCell;

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use libfuzzer_sys::fuzz_target;
use rustnative_core::{Node, Theme};
use rustnative_web::dom::Element;

/// Each start or end tag (`/name` for an end tag), with its attribute
/// names, and `!--` for a comment.
#[derive(Default)]
struct Structure(RefCell<Vec<(String, Vec<String>)>>);

impl TokenSink for Structure {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => {
                let name = tag.name.to_string();
                let names = tag.attrs.iter().map(|attr| attr.name.local.to_string()).collect();
                let start = tag.kind == TagKind::StartTag;
                let label = if start { name.clone() } else { format!("/{name}") };
                self.0.borrow_mut().push((label, names));
                if start {
                    return match name.as_str() {
                        "textarea" | "title" => TokenSinkResult::RawData(RawKind::Rcdata),
                        "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                            TokenSinkResult::RawData(RawKind::Rawtext)
                        }
                        "script" => TokenSinkResult::RawData(RawKind::ScriptData),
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

fn structure(html: &str) -> Vec<(String, Vec<String>)> {
    let tokenizer = Tokenizer::new(Structure::default(), TokenizerOpts::default());
    let queue = BufferQueue::default();
    queue.push_back(StrTendril::from_slice(html));
    let _ = tokenizer.feed(&queue);
    tokenizer.end();
    tokenizer.sink.0.take()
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

    let view = rustnative_web::render(&hostile_view(text), &Theme::default()).html;
    let placeholder = rustnative_web::render(&hostile_view("p"), &Theme::default()).html;
    assert_eq!(structure(&view), structure(&placeholder), "{view}");

    let html = rustnative_web::html::render(&hostile_tree(text));
    let placeholder = rustnative_web::html::render(&hostile_tree("p"));
    let (mut found, mut expected) = (structure(&html), structure(&placeholder));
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
    if rustnative_web::SafeUrl::parse(text).is_none() && !text.starts_with("data:image/") {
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
