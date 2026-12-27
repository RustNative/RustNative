//! `open_link [argument]... <link>` starts as any application does, says
//! which link it was started for, and ends. `tests/arguments.rs` starts it
//! with arguments that are not Unicode.

use rustnative_core::{Application, Component, Event, Node, Platform as _, Size, Window};
use rustnative_host::HostPlatform;

struct OpenLink;

impl Component for OpenLink {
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
        Node::label("waiting", "Waiting for a link")
    }

    fn update(&mut self, event: Event) {
        if let Event::DeepLink { url } = event {
            println!("opened {url}");
            std::process::exit(0);
        }
    }
}

fn main() {
    let window = Window::new("Open link", Size::new(240, 120));
    let mut application = Application::new(OpenLink::new(()), window);
    if let Err(error) = HostPlatform::new().run(&mut application) {
        eprintln!("{error}");
    }
    std::process::exit(1);
}
