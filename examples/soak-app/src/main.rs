//! The long-running scenarios `rustnative soak` measures (plan task 1.7).
//!
//! `soak-app --scenario <name>` runs one scenario until it is killed, and
//! prints `heap <bytes> ops <count>` four times a second: the bytes the
//! process's allocations hold right now (the counting allocator below; a
//! growth signal that does not depend on how the system allocator returns
//! pages), and how many rounds of the scenario have finished, so the
//! harness can tell a scenario that stalled from one that stayed flat.
//!
//! - `server`: the notes server (`examples/server-demo`) on loopback, fed
//!   a fixed mix over keep-alive connections: the sign-in page and the
//!   signed-in page, each with a new query string each time, a path never
//!   asked for before, the sitemap, and two form posts (a sign-in as a name
//!   no one has, and one with a forged CSRF token), each round from a new
//!   client address; a new connection every 20 rounds, and a real sign-in
//!   through the form every 500 (it hashes a password: 19 MiB);
//! - `live`: Live sessions opened at 10 a second on a server holding at
//!   most 64, kept at that limit: a refused hello closes the oldest open
//!   session;
//! - `sync`: three replicas writing and deleting random records of 200
//!   and syncing through one server;
//! - `durable`: the order workflow (`examples/workflow-crash`) started and
//!   run to completion, again and again; its journal keeps what finished in
//!   the last seconds, and its rows and its file stay within that;
//! - `tui`: the to-do list (`examples/tui-demo`) on the synthetic terminal,
//!   one session for the whole run, holding 20 tasks: each round adds a
//!   task through the field and Ctrl+S, ticks it done, and removes it;
//! - `headless`: the reference screen mounted, realized, and unmounted;
//! - `headless-churn`, `tui-churn`: one screen whose every frame has new
//!   node ids and new colours (U32: every cache keyed by data the
//!   application chooses must plateau).
//!
//! A scenario that fails a step prints why and exits 1: a soak of
//! something that is not working measures nothing.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the harness reads the counters from standard output; a failed step is reported on standard error"
)]

mod screens;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt as _, StreamExt as _};
use rustnative_conformance::reference::{ReferenceScreen, Variant};
use rustnative_core::{Component as _, KeyCode, KeyModifiers, Size, Window};
use rustnative_durable::{LocalEngine, Status, WorkflowEngine};
use rustnative_headless::HeadlessApp;
use rustnative_server::db::Db;
use rustnative_server::jobs::Jobs;
use rustnative_sync::live::{ClientFrame, LiveApp, LiveServer};
use rustnative_sync::replica::Access;
use rustnative_sync::{ConflictPolicy, HlcClock, InMemory, Record, SyncServer, SyncedCollection};
use rustnative_tui::TuiHarness;
use serde::{Deserialize, Serialize};
use tokio_tungstenite::tungstenite::Message;

use screens::{Churn, OPS};

/// The bytes live allocations hold. Signed: a free on one thread can be
/// counted before the allocation it frees, made on another, is.
static LIVE: AtomicIsize = AtomicIsize::new(0);

/// The system allocator, counting what is live.
struct Counting;

#[expect(
    clippy::cast_possible_wrap,
    reason = "no allocation exceeds isize::MAX bytes (Layout guarantees it)"
)]
// SAFETY: every method forwards to `System` with the arguments it was
// given and returns what `System` returned; the counting touches only an
// atomic, never the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract, which is `System`'s.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` came from this allocator, so from `System`, with
        // `layout`.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as `dealloc`; `new_size` meets `realloc`'s contract by the
        // caller's.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            LIVE.fetch_add(new_size as isize - layout.size() as isize, Ordering::Relaxed);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn done() {
    OPS.fetch_add(1, Ordering::Relaxed);
}

fn fail(what: &str, why: impl std::fmt::Display) -> ! {
    eprintln!("soak-app: {what}: {why}");
    std::process::exit(1);
}

trait OrFail<T> {
    fn or_fail(self, what: &str) -> T;
}

impl<T, E: std::fmt::Display> OrFail<T> for Result<T, E> {
    fn or_fail(self, what: &str) -> T {
        self.unwrap_or_else(|error| fail(what, error))
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let (Some("--scenario"), Some(scenario)) = (arguments.next().as_deref(), arguments.next())
    else {
        eprintln!("usage: soak-app --scenario <name>");
        std::process::exit(2);
    };
    std::thread::spawn(|| {
        loop {
            let heap = LIVE.load(Ordering::Relaxed).max(0);
            let ops = OPS.load(Ordering::Relaxed);
            let mut out = std::io::stdout().lock();
            if writeln!(out, "heap {heap} ops {ops}").and_then(|()| out.flush()).is_err() {
                // The harness has gone: so does the scenario.
                std::process::exit(0);
            }
            drop(out);
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    match scenario.as_str() {
        "server" => server(),
        "live" => live(),
        "sync" => sync(),
        "durable" => durable(),
        "tui" => tui(),
        "headless" => headless(),
        "headless-churn" => headless_churn(),
        "tui-churn" => tui_churn(),
        other => {
            eprintln!("soak-app: no scenario {other}");
            std::process::exit(2);
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().or_fail("start a runtime")
}

/// A database file of this process's own, empty.
fn scratch_database(name: &str) -> String {
    let path =
        std::env::temp_dir().join(format!("rustnative-soak-{name}-{}.db", std::process::id()));
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.clone().into_os_string();
        file.push(suffix);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "an absent file is the state wanted; any other failure shows when the database opens"
        )]
        let _ = std::fs::remove_file(file);
    }
    path.to_string_lossy().into_owned()
}

fn server() {
    let runtime = runtime();
    let (settings, _) = server_demo::settings(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../server-demo"
    )))
    .or_fail("read the notes server's settings");
    drop(settings);
    let db = Db::open(&scratch_database("server"), 4).or_fail("open the database");
    server_demo::database(&db).or_fail("create the schema");
    let jobs = Jobs::new(db.clone()).or_fail("start the jobs").register::<server_demo::IndexNote>();
    let application = server_demo::app(&db, &jobs, [9; 32]).or_fail("read the schema");
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).or_fail("listen");
    let address = listener.local_addr().or_fail("read the address");
    runtime.spawn(async move {
        application.into_service().serve(listener, std::future::pending()).await.or_fail("serve");
    });
    runtime.spawn({
        let jobs = jobs.clone();
        async move { jobs.run(Duration::from_secs(1), std::future::pending()).await }
    });
    let mut connection: Option<BufReader<TcpStream>> = None;
    let (mut cookies, mut csrf) = (String::new(), String::new());
    for round in 0..=u64::MAX {
        // A new connection every 20 rounds (80 requests), keep-alive in
        // between; signed in again through the form every 500 rounds (a
        // sign-in hashes a password: 19 MiB and most of a round's time).
        if round % 20 == 0 {
            connection = None;
        }
        let stream = connection.get_or_insert_with(|| {
            BufReader::new(TcpStream::connect(address).or_fail("connect to the server"))
        });
        let from = client(round);
        if round % 500 == 0 {
            (cookies, csrf) = sign_in(stream, &from);
        }
        let (status, _) = exchange(stream, &from, "GET", &format!("/?q={round}"), &[], "");
        expect_status("the sign-in page", status, 200);
        let (status, _) =
            exchange(stream, &from, "GET", &format!("/?page={round}"), &[&cookies], "");
        expect_status("the signed-in page", status, 200);
        let (status, _) = exchange(stream, &from, "GET", &format!("/never/{round}"), &[], "");
        expect_status("a new path", status, 404);
        let (status, _) = exchange(stream, &from, "GET", "/sitemap.xml", &[], "");
        expect_status("the sitemap", status, 200);
        // Form posts at volume, without a password hash each: a name no one
        // has (the form, its CSRF check, and the lookup), and a forged token.
        let token = csrf.trim_start_matches("__Host-csrf=");
        let body = format!("name=nobody-{round}&password=x&_csrf={token}");
        let (status, _) = exchange(stream, &from, "POST", "/sign-in", &[&csrf], &body);
        expect_status("signing in as no one", status, 401);
        let body = format!("name=ada&password=x&_csrf=forged{round}");
        let (status, _) = exchange(stream, &from, "POST", "/sign-in", &[&csrf], &body);
        expect_status("a forged form", status, 403);
        done();
    }
}

/// Signs in through the form, as a browser does: the CSRF cookie from the
/// sign-in page, then the post. The cookies a signed-in request carries,
/// and the CSRF cookie alone.
fn sign_in(stream: &mut BufReader<TcpStream>, from: &str) -> (String, String) {
    let (status, cookies) = exchange(stream, from, "GET", "/", &[], "");
    expect_status("the sign-in page", status, 200);
    let csrf = cookies
        .iter()
        .find(|cookie| cookie.starts_with("__Host-csrf="))
        .cloned()
        .unwrap_or_else(|| fail("the sign-in page", "no CSRF cookie"));
    let token = csrf.trim_start_matches("__Host-csrf=");
    let body = format!("name=ada&password=analytical+engine&_csrf={token}");
    let (status, cookies) = exchange(stream, from, "POST", "/sign-in", &[&csrf], &body);
    expect_status("signing in", status, 303);
    let session = cookies
        .iter()
        .find(|cookie| cookie.starts_with("__Host-session="))
        .unwrap_or_else(|| fail("signing in", "no session cookie"));
    (format!("{csrf}; {session}"), csrf)
}

fn expect_status(what: &str, status: u16, expected: u16) {
    if status != expected {
        fail(what, format!("answered {status}, not {expected}"));
    }
}

/// The client round `round` speaks for: a new address each round, given
/// as a loopback proxy does (`x-forwarded-for`), so the server's per-client
/// rate limiter meets a new key every round, as it does on the internet.
fn client(round: u64) -> String {
    let [a, b, c, ..] = round.to_le_bytes();
    format!("10.{c}.{b}.{a}")
}

/// One request on a keep-alive connection, from client address `from`: the
/// status and the cookies set (each `name=value`). The body is read and
/// dropped.
fn exchange(
    stream: &mut BufReader<TcpStream>,
    from: &str,
    method: &str,
    path: &str,
    cookies: &[&str],
    body: &str,
) -> (u16, Vec<String>) {
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nhost: localhost\r\nx-forwarded-for: {from}\r\n");
    if !cookies.is_empty() {
        request = request + "cookie: " + &cookies.join("; ") + "\r\n";
    }
    if method == "POST" {
        request = request
            + "content-type: application/x-www-form-urlencoded\r\ncontent-length: "
            + &body.len().to_string()
            + "\r\n";
    }
    request = request + "\r\n" + body;
    stream.get_mut().write_all(request.as_bytes()).or_fail("send a request");
    let mut line = String::new();
    stream.read_line(&mut line).or_fail("read a status line");
    let status = line.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    let (mut length, mut chunked, mut set) = (0_usize, false, Vec::new());
    loop {
        line.clear();
        stream.read_line(&mut line).or_fail("read a header");
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else { continue };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().or_fail("read the content length"),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "set-cookie" => set.push(value.split(';').next().unwrap_or_default().to_owned()),
            _ => {}
        }
    }
    if chunked {
        loop {
            line.clear();
            stream.read_line(&mut line).or_fail("read a chunk's size");
            let size = usize::from_str_radix(line.trim(), 16).or_fail("read a chunk's size");
            // The chunk, then its CRLF (the last chunk's CRLF ends the body).
            std::io::copy(&mut stream.by_ref().take(size as u64 + 2), &mut std::io::sink())
                .or_fail("read a chunk");
            if size == 0 {
                break;
            }
        }
    } else {
        std::io::copy(&mut stream.by_ref().take(length as u64), &mut std::io::sink())
            .or_fail("read a body");
    }
    (status, set)
}

/// The Live application: the reference screen.
struct Reference;

impl LiveApp for Reference {
    type Root = ReferenceScreen;
    fn root(&self, _snapshot: Option<serde_json::Value>) -> ReferenceScreen {
        ReferenceScreen::new(Variant::default())
    }
}

/// The most sessions the `live` scenario's server holds; the scenario keeps
/// it at that limit.
const MAX_SESSIONS: usize = 64;

fn live() {
    let runtime = runtime();
    runtime.block_on(async {
        let server = LiveServer::new(Reference, Duration::from_secs(1));
        server.set_max_sessions(MAX_SESSIONS);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.or_fail("listen");
        let url = format!("ws://{}", listener.local_addr().or_fail("read the address"));
        tokio::spawn(Arc::clone(&server).serve(listener));
        let hello = serde_json::to_string(&ClientFrame::Hello {
            protocol: rustnative_sync::live::LIVE_PROTOCOL,
            session: None,
            secret: None,
            sealed: None,
            env: None,
            dom: None,
        })
        .or_fail("encode the hello");
        let mut open = VecDeque::new();
        // When each of the last sessions closed: the server holds a closed
        // one through its grace (1 s), so a refusal is right only while the
        // open ones and these are at `MAX_SESSIONS`.
        let mut closed: VecDeque<std::time::Instant> = VecDeque::new();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        loop {
            tick.tick().await;
            let (mut socket, _) =
                tokio_tungstenite::connect_async(url.as_str()).await.or_fail("connect");
            socket.send(Message::Text(hello.clone())).await.or_fail("send the hello");
            match socket.next().await {
                Some(Ok(Message::Text(welcome))) => {
                    let frame: serde_json::Value =
                        serde_json::from_str(&welcome).or_fail("read the welcome");
                    if frame["frame"] != "welcome" {
                        fail("the welcome", welcome);
                    }
                    open.push_back(socket);
                }
                // At `MAX_SESSIONS` (the open ones and the closed ones still
                // in their grace) a hello is refused: the connection closes
                // without a session. Then the oldest goes, to free a place
                // once its grace ends.
                Some(Ok(Message::Close(_)) | Err(_)) | None => {
                    // The grace, and a margin for the server to see a close.
                    while closed.front().is_some_and(|at| at.elapsed() > Duration::from_secs(3)) {
                        closed.pop_front();
                    }
                    let held = open.len() + closed.len();
                    if held < MAX_SESSIONS {
                        fail(
                            "a hello",
                            format!("refused with {held} sessions held, under {MAX_SESSIONS}"),
                        );
                    }
                    if let Some(mut oldest) = open.pop_front() {
                        oldest.close(None).await.or_fail("close a session");
                        closed.push_back(std::time::Instant::now());
                    }
                }
                other => fail("the welcome", format!("{other:?}")),
            }
            done();
        }
    });
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Item {
    id: String,
    value: u64,
}

impl Record for Item {
    const COLLECTION: &'static str = "items";
    fn id(&self) -> String {
        self.id.clone()
    }
}

/// A xorshift generator: the ops need to vary, not to be unpredictable.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn sync() {
    let server = Arc::new(Mutex::new(SyncServer::new().collection::<Item>(
        ConflictPolicy::LastWriterWins,
        1,
        Access::Everyone,
    )));
    let links = ["ada", "grace", "edsger"].map(|name| InMemory::new(Arc::clone(&server), name));
    let mut replicas =
        [1, 2, 3].map(|id| SyncedCollection::<Item>::new(Arc::new(HlcClock::new(id))));
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .or_fail("start a runtime");
    runtime.block_on(async {
        loop {
            for (replica, link) in replicas.iter_mut().zip(&links) {
                for _ in 0..4 {
                    let roll = next(&mut random);
                    let id = format!("item-{}", roll % 200);
                    if roll.is_multiple_of(4) {
                        replica.delete(&id);
                    } else {
                        replica.put(&Item { id, value: roll }).or_fail("write a record");
                    }
                }
                replica.sync(link).await.or_fail("sync");
            }
            done();
        }
    });
}

/// How long the `durable` scenario's journal keeps a finished workflow.
const KEPT: Duration = Duration::from_secs(2);

/// What the harness cannot see: the journal on disk.
struct Journal {
    db: Db,
    path: String,
    /// When the workflows finished that it may still hold.
    finished: VecDeque<Instant>,
    /// The most of them there have been: the file keeps the room they took.
    most: u64,
}

impl Journal {
    /// The rows of a workflow: its own, and one for each of its steps.
    const ROWS: u64 = 4;
    /// The room of one, in bytes: a page is more than its rows and their
    /// entries in the indexes take.
    const ROOM: u64 = 4096;
    /// The room for the tables, and for SQLite's log, which is written back
    /// each 4 MiB.
    const BASE: u64 = 16 * 1024 * 1024;

    /// Notes that a workflow finished, in the run that began at `began`.
    fn note(&mut self, began: Instant) {
        self.finished.push_back(Instant::now());
        // As long again, for a run that is slow to delete them. From before
        // the run: it deletes by a time of its own, and a pause after that
        // must not count what it kept as too old.
        self.finished.retain(|finished| began.duration_since(*finished) <= 2 * KEPT);
        let held = u64::try_from(self.finished.len()).unwrap_or(u64::MAX);
        self.most = self.most.max(held);
    }

    /// Fails when the journal holds more than the workflows of the last
    /// [`KEPT`], or takes more room than those need.
    fn check(&self) {
        let rows: i64 = self
            .db
            .get()
            .or_fail("get a connection")
            .query_row(
                "SELECT (SELECT COUNT(*) FROM _workflows) + (SELECT COUNT(*) FROM _workflow_steps)
                    + (SELECT COUNT(*) FROM _workflow_signals)
                    + (SELECT COUNT(*) FROM _workflow_versions)",
                [],
                |row| row.get(0),
            )
            .or_fail("count the journal's rows");
        let most = u64::try_from(self.finished.len()).unwrap_or(u64::MAX) * Self::ROWS;
        if u64::try_from(rows).unwrap_or(0) > most {
            fail("the journal", format!("holds {rows} rows, and may hold {most}"));
        }
        let size = |suffix| {
            std::fs::metadata(format!("{}{suffix}", self.path)).map_or(0, |file| file.len())
        };
        let (bytes, most) = (size("") + size("-wal"), Self::BASE + self.most * Self::ROOM);
        if bytes > most {
            fail("the journal", format!("takes {bytes} bytes, and may take {most}"));
        }
    }
}

fn durable() {
    let path = scratch_database("durable");
    let db = Db::open(&path, 1).or_fail("open the database");
    workflow_crash::schema(&db.blocking_writer().or_fail("get a connection"))
        .or_fail("create the schema");
    let mut journal = Journal { db: db.clone(), path, finished: VecDeque::new(), most: 0 };
    let engine = LocalEngine::new(db)
        .or_fail("start the engine")
        .retain(KEPT)
        .register(workflow_crash::Fulfil);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .or_fail("start a runtime");
    runtime.block_on(async {
        for order in 0..=u64::MAX {
            let id = format!("order-{order}");
            engine
                .start::<workflow_crash::Fulfil>(
                    &id,
                    &workflow_crash::Order { id: order.to_string(), amount: 1999 },
                )
                .await
                .or_fail("start a workflow");
            let began = Instant::now();
            engine.run_until_idle().await;
            match engine.status(&id).or_fail("read a workflow's status") {
                Some(Status::Completed(_)) => done(),
                other => fail("a workflow", format!("ended {other:?}")),
            }
            // The application's own rows are its own to delete.
            journal
                .db
                .write(|connection| Ok(connection.execute("DELETE FROM effects", [])?))
                .await
                .or_fail("delete the order's effects");
            journal.note(began);
            if order % 50 == 49 {
                journal.check();
            }
        }
    });
}

fn tui() {
    let control = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    // One session for the whole run: what grows inside a session (realized
    // nodes, commands, the list's and the field's state) is never freed by
    // a restart.
    let mut terminal = TuiHarness::launch(Window::new("To do", Size::new(0, 0)), 100, 30, || {
        tui_demo::Todo::new(())
    });
    terminal.settle();
    let add = |terminal: &mut TuiHarness, title: &str| {
        terminal.click_key("draft");
        terminal.type_text(title);
        terminal.press(KeyCode::Character('s'), control);
        terminal.settle();
    };
    // The demo's 3 tasks and 17 more: the list holds 20 from here on.
    for task in 0..17 {
        add(&mut terminal, &format!("held {task}"));
    }
    for round in 0..=u64::MAX {
        // Added (and so selected), ticked done, removed.
        add(&mut terminal, &format!("task {round}"));
        terminal.click_key("done");
        terminal.click_key("remove");
        terminal.settle();
        if round % 100 == 0 && !terminal.text().contains("1 of 20 done") {
            fail("the to-do list", format!("does not hold 20 tasks:\n{}", terminal.text()));
        }
        done();
    }
}

fn headless() {
    loop {
        let mut app = HeadlessApp::launch(Window::new("Reference", Size::new(480, 600)), || {
            ReferenceScreen::new(Variant::default())
        });
        app.settle();
        app.resize(Size::new(360, 640));
        app.settle();
        drop(app.golden());
        drop(app);
        done();
    }
}

fn headless_churn() {
    let mut app = HeadlessApp::launch(Window::new("Churn", Size::new(480, 600)), || Churn::new(()));
    loop {
        app.press(KeyCode::Function(5), KeyModifiers::default());
        app.settle();
    }
}

fn tui_churn() {
    let mut terminal =
        TuiHarness::launch(Window::new("Churn", Size::new(0, 0)), 100, 30, || Churn::new(()));
    loop {
        terminal.press(KeyCode::Function(5), KeyModifiers::default());
        terminal.settle();
    }
}
