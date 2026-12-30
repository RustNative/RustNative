//! A value with a top-level `,` of its own (generic arguments) still means
//! what it says, and the braces the expansion gives it raise no
//! `unused_braces` warning (U32 re-review 2, R3).
#![deny(warnings)]

use rustnative_core::{Node, rsx};

fn first<A, B>(a: A, _: B) -> A {
    a
}

fn main() {
    let tree: Node = rsx! {
        <Column key="root" gap={first::<u32, u8>(4, 1)}>
            <Label key="a" text={first::<&str, u8>("x", 1)} />
            {first::<Vec<Node>, u8>(Vec::new(), 2)}
        </Column>
    };
    let Node::Column(column) = &tree else { panic!("a column") };
    assert_eq!(column.children().len(), 1);
}
