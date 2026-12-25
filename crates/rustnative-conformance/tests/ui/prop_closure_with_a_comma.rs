use rustnative_core::{Component, ComponentContext, Event, Node, rsx};

#[derive(Clone, PartialEq, Default)]
struct Props {
    on_change: Option<fn(u8) -> u8>,
    secret: u8,
}

struct Field(Props);
impl Component for Field {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self { Self(props) }
    fn props(&self) -> &Props { &self.0 }
    fn set_props(&mut self, props: Props) { self.0 = props; }
    fn view(&self) -> Node { Node::label("x", "") }
    fn update(&mut self, _: Event) {}
}

struct Screen;
impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self { Self }
    fn props(&self) -> &() { &() }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node { Node::label("s", "") }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        // The `,` would end the closure and set `secret` as a prop of its own.
        rsx! { in context, <Field key="f" on_change={|x| x, secret: 2} /> }
    }
}

fn main() {}
