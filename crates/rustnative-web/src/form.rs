//! Forms that work without JavaScript (`W-IS-3`, progressive enhancement).
//!
//! [`form`] groups inputs and buttons as a form posting to `action`. On a
//! server-rendered page it is a real `<form method="post">` carrying the
//! request-forgery token, its buttons are submit buttons and its inputs
//! named fields — so a browser with scripts off still submits it, and the
//! handler at `action` reads the fields with the server's `Form<T>`
//! extractor. Everywhere else it is a column.
//!
//! # A field's name
//!
//! A field of the component that called [`form`] is named by its key:
//! `title`. One that a component inside the form rendered is named by the
//! keys of the components between, joined by dots, then its own: `size.group`
//! for the `group` of the child keyed `size`. So one component used twice in
//! a form posts two values, and adding a sibling renames nothing. `Form<T>`
//! reads such a name with `#[serde(rename = "size.group")]`. A submit
//! button's value, like a radio's, is its own key without the path, so the
//! options of a group need keys of their own even if each is a component.
//!
//! A field whose component is not inside the form's (the form is in a
//! wrapper, which was given the field by its parent) is named by its whole
//! path from the page's root component: `shop.name`.
//!
//! Two fields of one form that come to the same name, two options of a group
//! that post the same value, and a field with no key, are reported on
//! standard error in development. A client component
//! inside a form names its fields by its own keys only, because the browser
//! renders it too and knows no page around it: give those a key the form
//! uses nowhere else.
//!
//! ```
//! use rustnative_core::{Component, ComponentContext, Event, Node};
//! use rustnative_web::form::form;
//!
//! struct NewNote;
//! impl Component for NewNote {
//!     type Props = ();
//!     type Message = ();
//!     fn new(_: ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, _: ()) {}
//!     fn view(&self) -> Node { Node::column("new", []) }
//!     fn update(&mut self, _: Event) {}
//!     fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
//!         form(context, "new", "/notes", [Node::text_input("title", ""), Node::button("save", "Save")])
//!     }
//! }
//! ```

use rustnative_core::{ComponentContext, Node};

use crate::client::ServerRender;

/// `children` as a form keyed `key` that posts to `action`.
pub fn form<M: Send + 'static>(
    context: &ComponentContext<'_, M>,
    key: &str,
    action: &str,
    children: impl IntoIterator<Item = Node>,
) -> Node {
    if let Some(render) = context.services().extension::<ServerRender>() {
        render.note_form(crate::client::global_id(context.id(), key), action);
    }
    Node::column(key, children)
}

/// A link keyed `key` showing `text` that goes to `href`: on a
/// server-rendered page a real `<a href>`, which works without JavaScript
/// and which the runtime turns into a client-side navigation; everywhere
/// else a link node whose click is the application's to handle.
#[must_use]
pub fn link<M: Send + 'static>(
    context: &ComponentContext<'_, M>,
    key: &str,
    text: &str,
    href: &str,
) -> Node {
    if let Some(render) = context.services().extension::<ServerRender>() {
        render.note_link(crate::client::global_id(context.id(), key), href);
    }
    Node::link(key, text)
}
