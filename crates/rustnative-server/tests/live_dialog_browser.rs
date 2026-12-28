//! The library's `Dialog` in a live subtree, in a real browser: its Cancel
//! button and the Escape key reach the component that performs the command,
//! on the server.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use rustnative_components::{Dialog, DialogProps};
use rustnative_core::{Command, CommandId, Component, ComponentContext, Event, Node, NodeId};
use rustnative_server::{MethodRouter, ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::browser_with_or_skip;
use serde_json::{Value, json};

const DELETE: CommandId = CommandId::new("test.delete");
const KEEP: [CommandId; 2] = [CommandId::new("test.keep"), CommandId::new("test.stay")];

/// A note, and up to two dialogs about it, one over the other.
#[derive(Default)]
struct Note {
    open: usize,
    heard: Vec<&'static str>,
    text: String,
}

impl Component for Note {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("note", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("ask") => {
                self.open = (self.open + 1).min(KEEP.len());
            }
            // Or the session puts the field back to what it was.
            Event::TextChanged { value, .. } => self.text = value,
            Event::Command { id } => {
                self.heard.push(id.name());
                self.open -= 1;
            }
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for id in [DELETE].into_iter().chain(KEEP) {
            context.command(Command::new(id, "Answer"));
        }
        let shown = [
            Node::label("heard", self.heard.join(" ")),
            Node::text_input("text", self.text.clone()),
            Node::button("ask", "Delete…"),
        ];
        let dialogs = (0..self.open).map(|level| {
            let props = DialogProps {
                title: "Delete the note?".into(),
                message: "It cannot be brought back.".into(),
                confirm: (DELETE, "Delete".into()),
                cancel: (KEEP[level], "Keep".into()),
                destructive: true,
            };
            context.child_with_props::<Dialog, _>(format!("dialog-{level}"), props, Dialog::new)
        });
        Node::column("note", shown.into_iter().chain(dialogs).collect::<Vec<_>>())
    }
}

struct Notes;

impl LiveApp for Notes {
    type Root = Note;
    fn root(&self, _: Option<Value>) -> Note {
        Note::new(())
    }
}

/// The page the note is on.
struct Desk;

impl Component for Desk {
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
        Node::column("desk", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = LiveProps::server("/live", ());
        Node::column("desk", [context.child_with_props::<Live<Note>, _>("live", props, Live::new)])
    }
}

fn serve() -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let live = LiveServer::new(Notes, Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let page = || async {
        Page::new::<Desk>(Head::new("Desk", "A dialog, for its tests."), ()).lang("en")
    };
    let app = ServerApp::new().prefix("/app").route("/", get(page).public());
    let app = live.mount::<()>(app, "/live", MethodRouter::public);
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    format!("http://localhost:{port}/app/")
}

const WAIT: Duration = Duration::from_secs(20);

#[test]
fn a_live_dialogs_cancel_and_escape_reach_who_performs_them_in_a_browser() {
    let Some(browser) = browser_with_or_skip(
        "a_live_dialogs_cancel_and_escape_reach_who_performs_them_in_a_browser",
        &["Input.imeSetComposition"],
    ) else {
        return;
    };
    let origin = serve();
    let page = browser.page().unwrap();
    page.goto(&origin).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {live}?.frames > 0)()"), WAIT).unwrap();

    let open = |count: usize| {
        let shown = format!("document.querySelectorAll('dialog').length === {count}");
        page.wait_until(&shown, WAIT).unwrap();
        // The keys the session answers came with it, or right after.
        let escape = format!(
            "(async () => ({live}.shortcuts ?? []).length === {})()",
            usize::from(count > 0)
        );
        page.wait_until(&escape, WAIT).unwrap();
    };
    let heard = || page.eval("document.getElementById('i0-heard').textContent").unwrap();

    page.click("#i0-ask").unwrap();
    open(1);
    page.click("dialog button[id$=cancel]").unwrap();
    open(0);
    assert_eq!(heard(), "test.keep", "the button");

    // Pressed in the page under both, as nothing took the focus from there.
    page.click("#i0-ask").unwrap();
    open(1);
    page.click("#i0-ask").unwrap();
    open(2);
    page.press("Escape").unwrap();
    open(1);
    assert_eq!(heard(), "test.keep test.stay", "Escape closes the one on top");

    // While a word is composed the key is the input method's.
    page.focus("#i0-text").unwrap();
    page.call(
        "Input.imeSetComposition",
        json!({ "text": "にほ", "selectionStart": 2, "selectionEnd": 2 }),
    )
    .unwrap();
    page.press("Escape").unwrap();
    page.call("Input.insertText", json!({ "text": "日本" })).unwrap();
    page.wait_until("document.getElementById('i0-text').value === '日本'", WAIT).unwrap();
    page.press("Escape").unwrap();
    open(0);
    assert_eq!(heard(), "test.keep test.stay test.keep", "once, and not for the word");
}
