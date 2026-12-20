//! Markup expands hygienically (L2-F7, plan Task 2.3 step 4): the
//! developer's own `Node`, `Option`, `Vec`, `std`, and `core` do not change
//! what an expansion means, and an expression naming the expansion's own
//! bindings (`__layout`, `__node`, `__children`) refers to the developer's
//! binding of that name. And attribute values are evaluated in the order
//! written (L2-F38).
#![allow(dead_code, non_camel_case_types, clippy::all)]

use rustnative_core::{Node as CoreNode, SizeMode, rsx};

struct Node;
struct Option;
struct Vec;
mod std {}
mod core {}

fn main() {
    let __layout = "layout";
    let __node = "node";
    let __children: ::std::vec::Vec<CoreNode> = ::std::vec::Vec::new();
    let __container = 3_i32;
    let tree: CoreNode = rsx! {
        <Column key="root" gap={__container}>
            <Label key="a" text={__layout.to_owned() + __node} />
            {__children}
        </Column>
    };
    let CoreNode::Column(column) = &tree else { panic!("a column") };
    let CoreNode::Label(label) = &column.children()[0] else { panic!("a label") };
    assert_eq!(label.text(), "layoutnode");
    assert_eq!(column.children().len(), 1);

    let log = ::std::cell::RefCell::new(::std::vec::Vec::new());
    let note = |what: &'static str| log.borrow_mut().push(what);
    let _ = rsx! {
        <Label
            key={{ note("key"); "k" }}
            opacity={{ note("opacity"); 0.5 }}
            text={{ note("text"); "t" }}
            width={{ note("width"); SizeMode::Fixed(1) }}
        />
    };
    assert_eq!(*log.borrow(), ["key", "opacity", "text", "width"]);
}
