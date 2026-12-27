//! Application text everywhere a node can carry it, for the two oracles that
//! ask whether text ever becomes markup: `contexts.rs` here, and the fuzz
//! target `web_render`, which takes this file by its path.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Color, DrawList, ImageData, LayoutStyle, Node, Rect,
    Vec2, VirtualElement,
};

/// Every node kind that shows application text, keyed by it too, and each
/// with it as its accessible name, description, value and automation id. The
/// name is a little longer: one that says what the node shows is left out.
pub fn view(text: &str) -> Node {
    let layout = LayoutStyle::new;
    let drawing = DrawList::new().text(Vec2::new(0.0, 0.0), text, 12.0, Color::rgb(0, 0, 0));
    let picture = ImageData::rgba(1, 1, vec![0; 4], false).unwrap_or_else(|_| unreachable!());
    let part = AccessibilityInfo::new(AccessibilityRole::Button)
        .name(text)
        .description(text)
        .text_value(text);
    let part = VirtualElement::new(format!("e{text}"), part, Rect::new(0, 0, 1, 1));
    let with_part = |node: Node| {
        let info = node.accessibility().clone().element(part);
        node.with_accessibility(info)
    };
    let nodes = vec![
        Node::label(format!("l{text}"), text),
        Node::button(format!("b{text}"), text),
        Node::link(format!("a{text}"), text),
        Node::text_input(format!("t{text}"), text),
        Node::multiline_text(format!("m{text}"), text),
        Node::tab_bar(format!("tb{text}"), [text, text], 0, layout()),
        with_part(Node::canvas(format!("cv{text}"), drawing, layout())),
        Node::native_surface(format!("s{text}"), layout()),
        Node::foreign(format!("f{text}"), text, layout()),
        Node::checkbox(format!("cb{text}"), text, true),
        Node::radio(format!("r{text}"), text, true),
        Node::toggle(format!("tg{text}"), text, true),
        Node::select(format!("se{text}"), [text, text], Some(0)),
        Node::list_box(format!("lb{text}"), [text, text], Some(0)),
        Node::image(format!("i{text}"), picture),
    ];
    let described = nodes.into_iter().map(|node| {
        let info = node.accessibility().clone();
        let info = info.name(format!("{text}n")).description(text).text_value(text);
        node.with_accessibility(info.automation_id(text))
    });
    Node::column(format!("c{text}"), described)
}
