//! What a browser's session calls the components inside it (`L7-F17`), over a
//! deploy: the instance that takes it over names them as the one before did.
//! The page's side is `live_first_frame_browser.rs` in `rustnative-server`.
#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, ComponentContext, Event, Node, NodeId};
use rustnative_sync::live::{LiveApp, LiveServer};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// A row that counts its clicks.
struct Row {
    clicks: u32,
}

impl Component for Row {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { clicks: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::row("row", [Node::button("add", format!("{} clicks", self.clicks))])
    }
    fn update(&mut self, _: Event) {
        self.clicks += 1;
    }
}

/// As many rows as were asked for, the newest first.
struct Rows {
    count: u64,
}

impl Component for Rows {
    type Props = u64;
    type Message = ();
    fn new(count: u64) -> Self {
        Self { count }
    }
    fn props(&self) -> &u64 {
        &self.count
    }
    fn set_props(&mut self, count: u64) {
        self.count = count;
    }
    fn view(&self) -> Node {
        Node::column("rows", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let rows = (0..self.count).rev();
        let rows: Vec<Node> = rows
            .map(|row| context.child_with_props::<Row, _>(format!("row {row}"), (), Row::new))
            .collect();
        let buttons = [Node::button("more", "More"), Node::button("less", "Less")];
        Node::column("rows", buttons.into_iter().chain(rows).collect::<Vec<_>>())
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("more")) {
            self.count += 1;
        }
        if matches!(event, Event::Click { target } if target == NodeId::from_key("less")) {
            self.count -= 1;
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!(self.count))
    }
}

struct App;

impl LiveApp for App {
    type Root = Rows;
    fn root(&self, snapshot: Option<Value>) -> Rows {
        Rows::new(snapshot.and_then(|count| count.as_u64()).unwrap_or(1))
    }
}

async fn instance() -> String {
    let server = LiveServer::new(App, Duration::from_secs(30));
    let key = rustnative_server::config::Secret::new([7; 32]);
    server.seal_snapshots(
        rustnative_server::auth::session::Sealer::new(&key),
        Duration::from_secs(120),
    );
    server.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(server.serve(listener));
    url
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn next(socket: &mut Socket, frame: &str) -> Value {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(20), socket.next());
        if let Message::Text(text) = next.await.unwrap().unwrap().unwrap() {
            let read: Value = serde_json::from_str(&text).unwrap();
            if read["frame"] == frame {
                return read;
            }
        }
    }
}

async fn send_click(socket: &mut Socket, sequence: u64, target: &str) {
    let event = json!({ "event": "click", "target": target });
    let event = json!({ "frame": "event", "sequence": sequence, "event": event });
    socket.send(Message::Text(event.to_string())).await.unwrap();
}

async fn click(socket: &mut Socket, sequence: u64, target: &str) -> Value {
    send_click(socket, sequence, target).await;
    next(socket, "dom").await
}

/// What the rows in `frame` say, the newest first.
fn rows(frame: &Value) -> Vec<String> {
    let texts = ids(frame).into_iter().map(|it| it.1);
    texts.filter(|text| text.contains("clicks")).collect()
}

/// The ids in `frame`, with the text of each element that has one.
fn ids(frame: &Value) -> Vec<(String, String)> {
    fn walk(element: &Value, found: &mut Vec<(String, String)>) {
        let attributes = element["a"].as_array().into_iter().flatten();
        let id = attributes.clone().find(|pair| pair[0] == "id");
        if let Some(id) = id {
            let text = element["c"][0].as_str().unwrap_or_default();
            found.push((id[1].as_str().unwrap().to_owned(), text.to_owned()));
        }
        for child in element["c"].as_array().into_iter().flatten() {
            walk(child, found);
        }
    }
    let mut found = Vec::new();
    walk(&frame["element"], &mut found);
    found
}

// L7-F17: a component mounted after the first frame went by its number, which
// the next instance gave to another, or to none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_added_later_has_its_name_after_a_deploy() {
    let dom = json!({ "scope": "i0-", "flow": null });
    let hello = json!({ "frame": "hello", "session": null, "dom": dom });
    let (mut old, _) = tokio_tungstenite::connect_async(instance().await).await.unwrap();
    old.send(Message::Text(hello.to_string())).await.unwrap();
    let welcome = next(&mut old, "welcome").await;
    next(&mut old, "dom").await;
    click(&mut old, 1, "more").await;
    let before = click(&mut old, 2, "more").await;
    let newest = "/row%32;2~add";
    assert!(ids(&before).iter().any(|(id, _)| *id == format!("i0-{newest}")), "{before}");

    let resume = json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
        "sealed": before["sealed"], "dom": dom,
    });
    let (mut new, _) = tokio_tungstenite::connect_async(instance().await).await.unwrap();
    new.send(Message::Text(resume.to_string())).await.unwrap();
    assert_eq!(next(&mut new, "welcome").await["session"], welcome["session"]);
    let after = next(&mut new, "dom").await;
    assert_eq!(ids(&after), ids(&before), "the browser keeps every element");
    // A click made on the way is sent again, and finds its row.
    let clicked = click(&mut new, 3, newest).await;
    assert_eq!(rows(&clicked), ["1 clicks", "0 clicks", "0 clicks"]);
}

// L7-F17: a click on its way while its row went and another came under the
// same key hit the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_on_a_row_that_went_does_not_reach_the_one_that_came_under_its_key() {
    let hello =
        json!({ "frame": "hello", "session": null, "dom": { "scope": "i0-", "flow": null } });
    let (mut socket, _) = tokio_tungstenite::connect_async(instance().await).await.unwrap();
    socket.send(Message::Text(hello.to_string())).await.unwrap();
    let shown = next(&mut socket, "dom").await;
    let first = "/row%32;0~add";
    assert!(ids(&shown).iter().any(|(id, _)| *id == format!("i0-{first}")), "{shown}");
    assert_eq!(rows(&click(&mut socket, 1, "less").await), [""; 0]);
    assert_eq!(rows(&click(&mut socket, 2, "more").await), ["0 clicks"]);
    send_click(&mut socket, 3, first).await;
    assert_eq!(rows(&click(&mut socket, 4, "more").await), ["0 clicks", "0 clicks"]);
}
