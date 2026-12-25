//! Closures whose own parameter lists hold a `,` are one value in a
//! brace, wherever the list stands: curried, after `||`, `move`, with
//! typed and generic parameters, an or-pattern in parentheses, a
//! comparison in the body (U32 re-review 2 follow-up: `|x| |a, b| a + b`
//! was refused as a second value). The braces the expansion may add raise
//! no `unused_braces` warning.
#![deny(unused_braces)]
#![allow(dead_code)]

use std::collections::HashMap;

use rustnative_core::{Component, ComponentContext, Event, Node, rsx};

type Pair = fn(u8, u8) -> u8;

#[derive(Clone)]
struct Props {
    curried: fn(u8) -> Pair,
    after_bars: fn() -> Pair,
    moved: Pair,
    typed: fn(Vec<u8>, HashMap<u8, u8>) -> u8,
    pattern: fn(Result<u8, u8>, u8) -> u8,
    compare: fn(u8, u8) -> bool,
}

impl Default for Props {
    fn default() -> Self {
        Self {
            curried: |_| |a, _| a,
            after_bars: || |a, _| a,
            moved: |a, _| a,
            typed: |_, _| 0,
            pattern: |_, b| b,
            compare: |_, _| false,
        }
    }
}

// Props are compared to skip a render; these never change.
impl PartialEq for Props {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

struct Field(Props);
impl Component for Field {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Props {
        &self.0
    }
    fn set_props(&mut self, props: Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        let p = &self.0;
        let sum = (p.curried)(1)(2, 3)
            + (p.after_bars)()(4, 5)
            + (p.moved)(6, 7)
            + (p.typed)(vec![1, 2], HashMap::from([(1, 8)]))
            + (p.pattern)(Err(9), 10)
            + u8::from((p.compare)(1, 2));
        Node::label("sum", sum.to_string())
    }
    fn update(&mut self, _: Event) {}
}

struct Screen;
impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("s", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        rsx! { in context,
            <Field
                key="f"
                curried={|_x| |a, b| a + b}
                after_bars={|| |a, b| a * b}
                moved={move |a, b| a + b}
                typed={|v: Vec<u8>, m: HashMap<u8, u8>| v.len() as u8 + m.get(&1).copied().unwrap_or(0)}
                pattern={|(Ok(a) | Err(a)): Result<u8, u8>, b: u8| a + b}
                compare={|a: u8, b: u8| a < b}
            />
        }
    }
}

fn main() {
    // What the markup sets is checked by type: a value split at a `,`
    // would not compile.
    let _ = Field::new(Props::default()).view();
}
