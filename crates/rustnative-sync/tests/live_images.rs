//! The images of a live subtree (`L7-F17`): a frame names each by its
//! address in the application's image store, and carries none of its bytes.
//! The browser's side is `live_images_browser.rs` in `rustnative-server`.
#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{
    Color, Component, DrawList, Event, ImageData, LayoutStyle, Node, NodeId, Paint, RectF,
};
use rustnative_server::{MethodRouter, Security, ServerApp};
use rustnative_sync::live::{LiveApp, LiveServer};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

/// An image of its own for every `seed`, which no compression makes small.
fn picture(seed: u32) -> ImageData {
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    let pixels = std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        [state.to_le_bytes()[0], state.to_le_bytes()[1], state.to_le_bytes()[2], 255]
    });
    let pixels: Vec<u8> = pixels.take(120 * 100).flatten().collect();
    ImageData::rgba(120, 100, pixels, false).unwrap()
}

/// A canvas with one image, an image, and a count that changes neither.
struct Board {
    image: u32,
    count: u32,
}

impl Component for Board {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { image: 0, count: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let area = RectF::new(0.0, 0.0, 120.0, 100.0);
        let drawing = DrawList::new()
            .fill_rect(area, Paint::color(Color::rgb(1, 2, 3)))
            .image(picture(self.image), area);
        Node::column(
            "board",
            [
                Node::label("count", self.count.to_string()),
                Node::canvas("drawing", drawing, LayoutStyle::default()),
                Node::image("photo", picture(self.image)),
                Node::button("next", "Next"),
                Node::button("add", "Add"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("next") => self.image += 1,
            Event::Click { target } if target == NodeId::from_key("add") => self.count += 1,
            _ => {}
        }
    }
}

/// Its sessions start with image `0`.
struct Boards;

impl LiveApp for Boards {
    type Root = Board;
    fn root(&self, _: Option<Value>) -> Board {
        Board::new(())
    }
}

fn live() -> Arc<LiveServer<Boards>> {
    let live = LiveServer::new(Boards, Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    live
}

/// Serves `app`, below `/app`, with the boards at `/live`; its address.
async fn serve(app: ServerApp) -> String {
    let app = live().mount::<()>(app.prefix("/app"), "/live", MethodRouter::public);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(app.into_service().serve(listener, std::future::pending()));
    address
}

/// A browser's connection to a session.
struct Browser {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    sequence: u64,
}

impl Browser {
    /// Connects and says hello; the first frame, as text.
    async fn open(url: &str) -> (Self, String) {
        let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let mut browser = Self { socket, sequence: 0 };
        let hello =
            json!({ "frame": "hello", "session": null, "dom": { "scope": "i0-", "flow": null } });
        browser.socket.send(Message::Text(hello.to_string())).await.unwrap();
        let frame = browser.frame().await;
        (browser, frame)
    }

    /// The next `dom` frame.
    async fn frame(&mut self) -> String {
        loop {
            let next = tokio::time::timeout(Duration::from_secs(20), self.socket.next());
            if let Message::Text(text) = next.await.unwrap().unwrap().unwrap() {
                if text.contains("\"frame\":\"dom\"") {
                    return text;
                }
            }
        }
    }

    /// Clicks `target`; the frame that answers it.
    async fn click(&mut self, target: &str) -> String {
        self.sequence += 1;
        let event = json!({ "frame": "event", "sequence": self.sequence, "event": { "event": "click", "target": target } });
        self.socket.send(Message::Text(event.to_string())).await.unwrap();
        self.frame().await
    }
}

/// The addresses of the frame's images: the canvas's and the image node's.
fn images(frame: &str) -> Vec<String> {
    fn walk(element: &Value, found: &mut Vec<String>) {
        if matches!(element["t"].as_str(), Some("image" | "img")) {
            for pair in element["a"].as_array().unwrap() {
                if pair[0] == "href" || pair[0] == "src" {
                    found.push(pair[1].as_str().unwrap().to_owned());
                }
            }
        }
        for child in element["c"].as_array().into_iter().flatten() {
            walk(child, found);
        }
    }
    let mut found = Vec::new();
    walk(&serde_json::from_str::<Value>(frame).unwrap()["element"], &mut found);
    assert_eq!(found.len(), 2, "the canvas's and the node's");
    found
}

/// What `address` answers a GET of `path` with: the head and the body.
async fn get(address: &str, path: &str) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    // 1.0: the body comes in one piece.
    let request = format!("GET {path} HTTP/1.0\r\nhost: {address}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    let end = answer.windows(4).position(|bytes| bytes == b"\r\n\r\n").unwrap();
    let body = answer.split_off(end + 4);
    (String::from_utf8(answer).unwrap(), body)
}

async fn served(address: &str, path: &str) -> bool {
    get(address, path).await.0.starts_with("HTTP/1.0 200")
}

// L7-F17
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_frame_names_its_images_and_every_session_names_them_alike() {
    let address = serve(ServerApp::new()).await;
    let url = format!("ws://{address}/app/live");
    let (mut one, first) = Browser::open(&url).await;
    assert!(!first.contains("data:image"), "{} bytes", first.len());
    let shown = images(&first);
    assert_eq!(shown[0], shown[1], "one image, one file");
    let (head, body) = get(&address, &shown[0]).await;
    assert!(
        head.starts_with("HTTP/1.0 200") && head.contains("content-type: image/webp"),
        "{head}"
    );
    assert!(body.starts_with(b"RIFF"));
    // Drawn again: in another frame, and by another session.
    assert_eq!(images(&one.click("add").await), shown);
    let (_two, theirs) = Browser::open(&url).await;
    assert_eq!(images(&theirs), shown);
    // Another image has an address of its own.
    let next = images(&one.click("next").await);
    assert_ne!(next, shown);
    assert!(served(&address, &next[0]).await);
}

// L7-F17
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_canvas_that_redraws_itself_fills_no_store_and_keeps_what_it_shows() {
    let limit = 400_000;
    let address = serve(ServerApp::new().image_bytes(limit)).await;
    let url = format!("ws://{address}/app/live");
    // It shows its first image all the while.
    let (_still, frame) = Browser::open(&url).await;
    let still = images(&frame).remove(0);
    let (mut busy, _) = Browser::open(&url).await;
    let mut drawn = Vec::new();
    for _ in 0..40 {
        drawn.push(images(&busy.click("next").await).remove(0));
    }
    assert!(drawn.iter().all(|address| address.starts_with("/app/_rn/img/")), "{drawn:?}");
    assert!(served(&address, &still).await, "it is still shown");
    assert!(served(&address, drawn.last().unwrap()).await, "it is shown now");
    let mut kept = 0;
    for path in &drawn {
        let (head, body) = get(&address, path).await;
        kept += if head.starts_with("HTTP/1.0 200") { body.len() } else { 0 };
    }
    // Half the store is the pages'.
    assert!(kept <= limit / 2, "{kept} bytes of {limit}");
}

// L7-F17: a session kept its images while it waited for its browser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_nobody_watches_takes_no_room_from_the_others() {
    // Live subtrees have half: room for one image.
    let address = serve(ServerApp::new().image_bytes(100_000)).await;
    let url = format!("ws://{address}/app/live");
    let (gone, first) = Browser::open(&url).await;
    assert!(images(&first)[0].starts_with("/app/_rn/img/"));
    let (mut here, _) = Browser::open(&url).await;
    let next = images(&here.click("next").await).remove(0);
    assert!(next.starts_with("data:"), "the other one's fills it");
    // Its session waits 30 s for it to come back.
    drop(gone);
    for _ in 0..200 {
        if images(&here.click("next").await)[0].starts_with("/app/_rn/img/") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("its image still fills the store");
}

// L7-F17: before, no image was a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_canvas_that_redraws_itself_uses_up_nobodys_requests() {
    let security =
        Security { rate_limit: Some((3, Duration::from_secs(3600))), ..Security::default() };
    let address = serve(ServerApp::new().security(security)).await;
    // One of the three.
    let (mut browser, first) = Browser::open(&format!("ws://{address}/app/live")).await;
    assert!(served(&address, &images(&first)[0]).await);
    for _ in 0..10 {
        let shown = images(&browser.click("next").await).remove(0);
        assert!(served(&address, &shown).await);
    }
    // An image that is not there is a request as any other: two are left.
    let missing = format!("/app/_rn/img/{}-120.webp", "0".repeat(64));
    for status in ["404", "404", "429"] {
        let (head, _) = get(&address, &missing).await;
        assert!(head.starts_with(&format!("HTTP/1.0 {status}")), "{head}");
    }
    // Each was for one image, once; a frame that names what the last one did
    // asks for nothing.
    let last = images(&browser.click("next").await).remove(0);
    for shown in [&images(&first)[0], &images(&browser.click("add").await)[0]] {
        let (head, _) = get(&address, shown).await;
        let is_new = *shown == last;
        assert_eq!(head.starts_with("HTTP/1.0 200"), is_new, "{head}");
    }
    assert!(get(&address, &last).await.0.starts_with("HTTP/1.0 429"));
    // Nor does one after it was fetched.
    assert_eq!(images(&browser.click("add").await)[0], last);
    assert!(get(&address, &last).await.0.starts_with("HTTP/1.0 429"));
}

// L7-F17: whoever could draw what a session may show found out which it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stranger_who_can_draw_the_image_does_not_find_it() {
    let key = |byte| rustnative_server::config::Secret::new([byte; 32]);
    let app = || ServerApp::new().owner_key(&key(1));
    let address = serve(app()).await;
    let (_browser, first) = Browser::open(&format!("ws://{address}/app/live")).await;
    let shown = images(&first).remove(0);
    let (head, _) = get(&address, &shown).await;
    // Nor does a shared cache keep it.
    assert!(head.starts_with("HTTP/1.0 200") && head.contains("private, max-age"), "{head}");
    // The names a page or an export would give what it may be.
    for guess in 0..4 {
        let own = rustnative_web::image::ImageStore::new().add(&picture(guess), "/app/_rn/");
        let own = own.unwrap().src;
        assert!(own != shown && !served(&address, &own).await, "{guess}");
    }
    // An instance with the same key names it alike, another one does not.
    for (app, alike) in [(app(), true), (ServerApp::new(), false)] {
        let address = serve(app).await;
        let (_browser, first) = Browser::open(&format!("ws://{address}/app/live")).await;
        assert_eq!(images(&first)[0] == shown, alike);
    }
}

// L7-F17
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_server_with_no_application_has_its_images_in_the_frame() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(live().serve(listener));
    let (_browser, frame) = Browser::open(&format!("ws://{address}")).await;
    assert!(images(&frame).iter().all(|image| image.starts_with("data:image/webp;base64,")));
}
