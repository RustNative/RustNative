//! The query layer and mutations, on virtual time (`PLAN.md` Milestone 47).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, Executor, ExecutorHandle,
    HostExecutor, HostWake, HttpRequest, HttpResponse, HttpService, ManualClock, ManualExecutor,
    MemoryStateStore, Node, Resumed, Scheduler, ServiceError, Services, SleepFuture, StateChange,
    StateStore, Theme, scheduler::BoxedTask,
};
use rustnative_data::{
    BatchLoader, BearerAuth, ConflictPolicy, Endpoint, HttpClient, Interceptor, Mutation,
    MutationError, Next, Owner, Page, Pages, Query, QueryClient, QueryError, QueryKey, QueryState,
    Revalidate, Waiting,
};
use rustnative_server::AppService;
use rustnative_server::auth::session::{EndedSessions, MemoryEnded};

thread_local! {
    static BACKGROUND: RefCell<Option<Background>> = const { RefCell::new(None) };
    static CLIENT: RefCell<Option<QueryClient>> = const { RefCell::new(None) };
    static SHOW: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static FAILURES_LEFT: RefCell<u32> = const { RefCell::new(0) };
    static SERVER: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    // Thread-local: a `ManualExecutor` runs every task on the test's thread,
    // and tests run in parallel.
    static FETCHES: AtomicU32 = const { AtomicU32::new(0) };
    static BATCHES: AtomicU32 = const { AtomicU32::new(0) };
    /// Holds the next page a `Feed` asks for until it is sent to.
    static GATE: RefCell<Option<tokio::sync::oneshot::Receiver<()>>> = const { RefCell::new(None) };
    /// How often `todos_query` is asked again by itself.
    static EVERY: Cell<Option<Duration>> = const { Cell::new(None) };
    /// Another window, which ends inside the next render of a `Root`.
    static ENDING: RefCell<Option<Harness>> = const { RefCell::new(None) };
}

fn client() -> QueryClient {
    CLIENT.with(|client| client.borrow().clone().unwrap())
}

/// The root: provides the client, and shows one `Todos` per entry of SHOW.
struct Root;
impl Component for Root {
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
        Node::column("root", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.provide_scoped(client());
        BACKGROUND.with(|slot| *slot.borrow_mut() = Some(context.background()));
        drop(ENDING.with(|slot| slot.borrow_mut().take()));
        let shown = SHOW.with(|show| show.borrow().clone());
        let children = shown
            .into_iter()
            .map(|key| context.child_with_props::<Todos, _>(key, key, Todos::new))
            .collect::<Vec<_>>();
        Node::column("root", children)
    }
}

fn todos_query() -> Query<Vec<String>> {
    Query::new(["todos"], || {
        let fail = FAILURES_LEFT.with(|left| {
            let mut left = left.borrow_mut();
            let fail = *left > 0;
            *left = left.saturating_sub(1);
            fail
        });
        let items = SERVER.with(|server| server.borrow().clone());
        async move {
            FETCHES.with(|f| f.fetch_add(1, Ordering::SeqCst));
            if fail { Err(QueryError::new("the server is busy")) } else { Ok(items) }
        }
    })
    .empty_when(Vec::is_empty)
    .retries(3, Duration::from_millis(100))
    .stale_time(Duration::from_secs(10))
    .retain_time(Duration::from_secs(60))
    .revalidate(Revalidate {
        on_mount: true,
        on_focus: true,
        on_reconnect: true,
        interval: EVERY.get(),
    })
}

struct Todos {
    key: &'static str,
}
impl Component for Todos {
    type Props = &'static str;
    type Message = ();
    fn new(key: &'static str) -> Self {
        Self { key }
    }
    fn props(&self) -> &&'static str {
        &self.key
    }
    fn set_props(&mut self, key: &'static str) {
        self.key = key;
    }
    fn view(&self) -> Node {
        Node::label("state", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let client = context.scoped::<QueryClient>().unwrap();
        let text = match client.use_query(context, todos_query()) {
            QueryState::Loading => "loading".to_owned(),
            QueryState::Empty => "empty".to_owned(),
            QueryState::Failure(error) => format!("failed: {error}"),
            QueryState::Success(items) => format!("ok: {}", items.join(",")),
            QueryState::Refreshing(items) => format!("refreshing: {}", items.join(",")),
        };
        Node::label("state", text)
    }
}

struct Harness {
    executor: ManualExecutor,
    tree: ComponentTree,
}

impl Harness {
    fn new(show: &[&'static str], server: &[&str]) -> Self {
        FETCHES.with(|f| f.store(0, Ordering::SeqCst));
        CLIENT.with(|client| *client.borrow_mut() = Some(QueryClient::with_seed(7)));
        SHOW.with(|slot| *slot.borrow_mut() = show.to_vec());
        SERVER.with(|slot| *slot.borrow_mut() = server.iter().map(|s| (*s).to_owned()).collect());
        FAILURES_LEFT.with(|left| *left.borrow_mut() = 0);
        let executor = ManualExecutor::new();
        let tree = ComponentTree::with_scheduler(
            Root,
            Services::default(),
            Theme::default(),
            Scheduler::with_executor(Arc::new(executor.clone())),
        );
        let mut harness = Self { executor, tree };
        harness.settle();
        harness
    }

    /// Runs everything that can run without time passing.
    fn settle(&mut self) {
        for _ in 0..20 {
            self.step();
        }
    }

    fn step(&mut self) {
        self.executor.run_until_stalled();
        self.tree.pump_tasks();
    }

    fn advance(&mut self, by: Duration) {
        self.settle();
        self.executor.advance(by);
        self.settle();
    }

    fn states(&self) -> Vec<String> {
        let mut found = Vec::new();
        self.tree.view().visit(&mut |node, _, _| {
            if let Node::Label(label) = node {
                found.push(label.text().to_owned());
            }
        });
        found
    }

    fn show(&mut self, show: &[&'static str]) {
        SHOW.with(|slot| *slot.borrow_mut() = show.to_vec());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in the tree's `last_render_error`; these tests check what was shown"
        )]
        let _ = self.tree.render();
        self.settle();
    }
}

#[test]
fn two_components_asking_for_one_key_share_one_request() {
    let app = Harness::new(&["a", "b"], &["milk", "eggs"]);
    assert_eq!(app.states(), ["ok: milk,eggs", "ok: milk,eggs"]);
    assert_eq!(FETCHES.with(|f| f.load(Ordering::SeqCst)), 1, "deduplicated");
    assert_eq!(client().fetch_count(), 1);
}

#[test]
fn a_fresh_result_is_reused_and_a_stale_one_is_shown_while_it_refreshes() {
    let mut app = Harness::new(&["a"], &["milk"]);
    app.show(&[]);
    app.show(&["a"]);
    assert_eq!(
        FETCHES.with(|f| f.load(Ordering::SeqCst)),
        1,
        "fresh for ten seconds: not fetched again"
    );

    app.show(&[]);
    app.advance(Duration::from_secs(11));
    SERVER.with(|server| server.borrow_mut().push("eggs".into()));
    SHOW.with(|slot| *slot.borrow_mut() = vec!["a"]);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a render error is kept in the tree's `last_render_error`; these tests check what was shown"
    )]
    let _ = app.tree.render();
    app.executor.run_until_stalled();
    app.tree.pump_tasks();
    assert_eq!(app.states(), ["refreshing: milk"], "stale-while-revalidate");
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs"]);
}

#[test]
fn an_unobserved_result_is_collected_after_its_retention_time() {
    let mut app = Harness::new(&["a"], &["milk"]);
    let key = QueryKey::from(["todos"]);
    app.show(&[]);
    assert!(client().contains(&key));
    app.advance(Duration::from_secs(61));
    assert!(!client().contains(&key), "collected");
}

#[test]
fn retryable_failures_are_retried_with_backoff() {
    FAILURES_LEFT.with(|left| *left.borrow_mut() = 2);
    let mut app = Harness::new(&[], &["milk"]);
    FAILURES_LEFT.with(|left| *left.borrow_mut() = 2);
    app.show(&["a"]);
    assert_eq!(app.states(), ["loading"], "still trying");
    // 100 ms (+ jitter up to half again), then 200 ms (+ jitter).
    app.advance(Duration::from_millis(150));
    app.advance(Duration::from_millis(300));
    assert_eq!(app.states(), ["ok: milk"]);
    assert_eq!(FETCHES.with(|f| f.load(Ordering::SeqCst)), 3);
}

#[test]
fn exhausted_retries_show_the_failure_and_an_empty_result_is_empty() {
    let mut app = Harness::new(&[], &[]);
    FAILURES_LEFT.with(|left| *left.borrow_mut() = 10);
    app.show(&["a"]);
    for _ in 0..4 {
        app.advance(Duration::from_secs(2));
    }
    assert_eq!(app.states(), ["failed: the server is busy"]);

    FAILURES_LEFT.with(|left| *left.borrow_mut() = 0);
    client().invalidate("todos");
    app.settle();
    assert_eq!(app.states(), ["empty"]);
}

#[test]
fn invalidation_refetches_observed_queries_under_a_prefix() {
    let mut app = Harness::new(&["a"], &["milk"]);
    SERVER.with(|server| server.borrow_mut().push("eggs".into()));
    client().invalidate("todos");
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs"]);
    client().invalidate("unrelated");
    app.settle();
    assert_eq!(FETCHES.with(|f| f.load(Ordering::SeqCst)), 2);
}

#[test]
fn an_equal_result_keeps_its_identity_and_re_renders_nobody() {
    let mut app = Harness::new(&["a"], &["milk"]);
    let before = client().data::<Vec<String>>(&QueryKey::from(["todos"])).unwrap();
    client().invalidate("todos");
    app.executor.run_until_stalled();
    app.tree.pump_tasks(); // shows "refreshing"
    app.settle();
    let after = client().data::<Vec<String>>(&QueryKey::from(["todos"])).unwrap();
    assert!(Rc::ptr_eq(&before, &after), "structural sharing");
}

#[test]
fn optimistic_updates_apply_at_once_and_roll_back_when_rejected() {
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    client.register_mutation("add", |request| async move {
        let item = request.payload.as_str().unwrap_or_default().to_owned();
        if item == "poison" { Err(MutationError::Rejected("no".into())) } else { Ok(()) }
    });
    client
        .mutate(
            Mutation::new("add", "poison")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("poison".into())),
        )
        .unwrap();
    app.tree.pump_tasks();
    assert_eq!(app.states(), ["ok: milk,poison"], "shown before the server answers");
    app.settle();
    assert_eq!(app.states(), ["ok: milk"], "rolled back");
    assert_eq!(client.store().read(|cache| cache.mutations().rejected), 1);
}

#[test]
fn a_rejection_does_not_roll_back_over_newer_data() {
    // L8-F13, the same shape: rolling back put back what the cache held
    // before the mutation, over whatever had arrived since.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (reject, gate) = tokio::sync::oneshot::channel::<()>();
    let gate = parking_lot::Mutex::new(Some(gate));
    client.register_mutation("add", move |_| {
        let gate = gate.lock().take().unwrap();
        async move {
            gate.await.unwrap();
            Err(MutationError::Rejected("no".into()))
        }
    });
    client
        .mutate(
            Mutation::new("add", "poison")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("poison".into())),
        )
        .unwrap();
    app.settle();
    assert_eq!(app.states(), ["ok: milk,poison"]);
    SERVER.with(|server| server.borrow_mut().push("eggs".into()));
    client.set_data(&QueryKey::from(["todos"]), vec!["milk".to_owned(), "eggs".to_owned()]);
    reject.send(()).unwrap();
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs"]);
}

#[test]
fn offline_mutations_are_queued_durably_and_sent_in_order_on_reconnect() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        let log = Arc::clone(&log);
        async move {
            log.lock().push(request.payload.as_str().unwrap_or_default().to_owned());
            Ok(())
        }
    });
    client.set_online(false);
    for item in ["eggs", "bread"] {
        client
            .mutate(
                Mutation::new("add", item)
                    .optimistic::<Vec<String>>(["todos"], move |items| items.push(item.into()))
                    .invalidates("todos"),
            )
            .unwrap();
    }
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs,bread"], "optimistic while offline");
    assert_eq!(client.queued_mutations().len(), 2);
    let saved = store.load(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap().unwrap();
    assert!(String::from_utf8(saved).unwrap().contains("bread"), "kept across restarts");

    SERVER.with(|server| server.borrow_mut().extend(["eggs".into(), "bread".into()]));
    client.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["eggs", "bread"], "in order");
    assert_eq!(client.queued_mutations(), []);
    assert_eq!(app.states(), ["ok: milk,eggs,bread"]);
}

#[test]
fn a_conflict_is_resolved_by_the_merge_policy() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(
        store,
        ConflictPolicy::Merge(|client, server| {
            let (mine, theirs) = (client.as_str().unwrap(), server?.as_str().unwrap());
            Some(serde_json::json!(format!("{mine}+{theirs}")))
        }),
    );
    let sent = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("rename", move |request| {
        let log = Arc::clone(&log);
        async move {
            if request.force {
                log.lock().push(request.payload.as_str().unwrap().to_owned());
                Ok(())
            } else {
                Err(MutationError::Conflict { server: Some(serde_json::json!("theirs")) })
            }
        }
    });
    client.set_owner(Owner::SignedOut);
    client.mutate(Mutation::new("rename", "mine")).unwrap();
    app.settle();
    assert_eq!(*sent.lock(), ["mine+theirs"]);
}

// ---------------------------------------------------------------------
// Deferred writes: key, owner, expiry (`L8-F8`), and a queue the store
// could not read (`L8-F7`)
// ---------------------------------------------------------------------

#[test]
fn a_write_whose_answer_was_lost_has_one_effect_when_it_is_sent_again() {
    // U30 / L8-F8, against a RustNative server: the server applies the
    // write, the answer is lost, the client queues it and sends it again
    // with the same key and owner.
    use rustnative_server::{ServerApp, post};
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    let runtime =
        Arc::new(tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap());
    let effects = Arc::new(AtomicU32::new(0));
    let applied = Arc::clone(&effects);
    let service = ServerApp::new()
        .route(
            "/add",
            post(move || {
                let applied = Arc::clone(&applied);
                async move {
                    applied.fetch_add(1, Ordering::SeqCst);
                    "added"
                }
            })
            .csrf_exempt()
            .public(),
        )
        .route("/hello", post(|| async { "hello" }).csrf_exempt().public())
        .into_service();
    // The client learns its owner from an answer (`x-rn-owner`).
    let hello = http::Request::post("/hello").body(bytes::Bytes::new()).unwrap();
    let owner = runtime.block_on(service.handle(hello, None)).headers()["x-rn-owner"]
        .to_str()
        .unwrap()
        .to_owned();
    client.set_owner(Owner::Principal(owner));
    let attempts = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = Arc::clone(&attempts);
    client.register_mutation("add", move |request| {
        let (service, runtime, log) = (service.clone(), Arc::clone(&runtime), Arc::clone(&log));
        async move {
            let mut call = http::Request::post("/add").header("idempotency-key", &request.key);
            if let Some(owner) = &request.owner {
                call = call.header("x-rn-owner", owner);
            }
            let call = call.body(bytes::Bytes::from(request.payload.to_string())).unwrap();
            let answer = runtime.block_on(service.handle(call, None));
            let mut log = log.lock();
            log.push((request.key.clone(), answer.status().as_u16()));
            if log.len() == 1 {
                return Err(MutationError::Unreachable("the answer was lost".into()));
            }
            if answer.status().is_success() {
                Ok(())
            } else {
                Err(MutationError::Rejected(answer.status().to_string()))
            }
        }
    });
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    app.settle();
    assert_eq!(client.queued_mutations().len(), 1, "queued after the lost answer");
    client.set_online(true);
    app.settle();
    let attempts = attempts.lock().clone();
    assert_eq!(attempts.len(), 2, "sent twice");
    assert_eq!(attempts[0].0, attempts[1].0, "with one key");
    assert_eq!(attempts[1].1, 200, "the second answered from the server's record");
    assert_eq!(effects.load(Ordering::SeqCst), 1, "one effect");
    assert_eq!(client.queued_mutations(), []);
}

#[test]
fn a_mutation_still_running_when_sent_again_runs_once_its_first_run_fails() {
    // Re-review R3: the first attempt's answer is lost while it still
    // runs; the replay is told "not yet" (`409`, `Retry-After`) and kept;
    // the first run then fails (`503`, the key is released), and the retry
    // after the delay runs the write.
    use rustnative_server::{ServerApp, post};
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap(),
    );
    // The first run says it began (`started`), then waits for `gate`.
    let (began, started) = std::sync::mpsc::channel::<()>();
    let began = Arc::new(parking_lot::Mutex::new(Some(began)));
    let (effects, gate) = (Arc::new(AtomicU32::new(0)), Arc::new(tokio::sync::Notify::new()));
    let (applied, open) = (Arc::clone(&effects), Arc::clone(&gate));
    let service = ServerApp::new()
        .route(
            "/add",
            post(move || {
                let (applied, began, open) =
                    (Arc::clone(&applied), began.lock().take(), Arc::clone(&open));
                async move {
                    if let Some(began) = began {
                        began.send(()).unwrap();
                        open.notified().await;
                        return (http::StatusCode::SERVICE_UNAVAILABLE, "down");
                    }
                    applied.fetch_add(1, Ordering::SeqCst);
                    (http::StatusCode::OK, "added")
                }
            })
            .csrf_exempt()
            .public(),
        )
        .into_service();
    let first = Arc::new(parking_lot::Mutex::new(None));
    let attempts = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (held, log) = (Arc::clone(&first), Arc::clone(&attempts));
    client.register_mutation("add", move |request| {
        let (service, runtime) = (service.clone(), Arc::clone(&runtime));
        let (held, log) = (Arc::clone(&held), Arc::clone(&log));
        async move {
            let call = http::Request::post("/add")
                .header("idempotency-key", &request.key)
                .body(bytes::Bytes::from(request.payload.to_string()))
                .unwrap();
            if log.lock().is_empty() {
                // The first attempt runs on; its answer never arrives.
                log.lock().push(0);
                *held.lock() = Some(runtime.spawn(async move { service.handle(call, None).await }));
                return Err(MutationError::Unreachable("the answer was lost".into()));
            }
            let answer = runtime.block_on(service.handle(call, None));
            let status = answer.status();
            log.lock().push(status.as_u16());
            if status.is_success() {
                Ok(())
            } else if status.as_u16() == 429
                || status.is_server_error()
                || (status == http::StatusCode::CONFLICT
                    && answer.headers().contains_key(http::header::RETRY_AFTER))
            {
                Err(MutationError::NotYet(status.to_string()))
            } else {
                Err(MutationError::Rejected(status.to_string()))
            }
        }
    });
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    app.settle();
    started.recv().unwrap();
    client.set_online(true);
    app.settle();
    assert_eq!(*attempts.lock(), [0, 409], "the replay found the first run going");
    assert_eq!(client.queued_mutations().len(), 1, "kept, not dropped");

    gate.notify_one();
    let handle = first.lock().take().unwrap();
    let failed = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(handle);
    assert_eq!(failed.unwrap().status(), http::StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(effects.load(Ordering::SeqCst), 0, "the first run did not commit");

    app.advance(Duration::from_secs(5));
    assert_eq!(*attempts.lock(), [0, 409, 200], "sent again after the delay");
    assert_eq!(effects.load(Ordering::SeqCst), 1, "the write ran once");
    assert_eq!(client.queued_mutations(), []);
}

#[test]
fn a_mutation_queued_by_one_person_is_never_sent_for_the_next() {
    // U33 / L8-F8: Alice queues a write offline; Bob signs in before the
    // network is back.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let sent = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        let log = Arc::clone(&log);
        async move {
            log.lock().push(request.payload.as_str().unwrap_or_default().to_owned());
            Ok(())
        }
    });
    client.set_owner(Owner::Principal("alice".into()));
    client.set_online(false);
    client.mutate(Mutation::new("add", "alice's")).unwrap();
    app.settle();
    assert_eq!(client.queued_mutations()[0].owner, Owner::Principal("alice".into()));
    client.set_owner(Owner::Principal("bob".into()));
    client.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), Vec::<String>::new(), "nothing is sent");
    assert_eq!(client.queued_mutations(), []);
    // N6: Bob is not told how many Alice had.
    assert_eq!(client.store().read(|cache| cache.mutations().dropped), 0);
    let saved = store.load(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap().unwrap();
    assert!(!String::from_utf8(saved).unwrap().contains("alice's"), "gone from the store too");
}

#[test]
fn an_expired_mutation_and_one_stored_without_a_key_are_dropped_unsent() {
    let store = Arc::new(MemoryStateStore::new());
    // One from an earlier version (no key, owner, or expiry), one expired.
    store
        .save(
            rustnative_data::mutation::OFFLINE_QUEUE_KEY,
            br#"[{"kind":"add","payload":"old","invalidates":[]},
                {"kind":"add","payload":"stale","invalidates":[],"key":"k","owner":"SignedOut","expires":1}]"#,
        )
        .unwrap();
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    assert_eq!(client.queued_mutations(), [], "not known to be this person's yet");
    assert!(["old", "stale"].iter().all(|item| stored(&store).contains(item)));
    let sent = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&sent);
    client.register_mutation("add", move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    });
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.set_online(true);
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    assert_eq!(client.queued_mutations(), []);
    assert_eq!(client.store().read(|cache| cache.mutations().dropped), 2);
}

#[test]
fn a_queue_waits_for_its_owner_and_is_never_dropped_at_startup() {
    // Review finding 3: until the owner is known nothing is sent and
    // nothing is dropped; then only the owner's own mutations are sent.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let earlier = QueryClient::new().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    earlier.set_owner(Owner::Principal("alice".into()));
    earlier.set_online(false);
    earlier.mutate(Mutation::new("add", "alice's")).unwrap();
    drop(earlier);

    // The next run: the owner is not known yet.
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let sent = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        let log = Arc::clone(&log);
        async move {
            log.lock().push((
                request.payload.as_str().unwrap_or_default().to_owned(),
                request.owner.clone(),
            ));
            Ok(())
        }
    });
    client.set_online(false);
    client.set_online(true);
    client.mutate(Mutation::new("add", "made before sign-in")).unwrap();
    app.settle();
    assert_eq!(*sent.lock(), [], "nothing is sent while the owner is unknown");
    let queued = client.queued_mutations();
    assert_eq!(queued.len(), 1, "only the one made in this run is shown (N6)");
    assert_eq!(queued[0].payload, "made before sign-in");

    // Bob's session is restored: Alice's mutation is kept, not sent; the
    // one made meanwhile is Bob's.
    client.set_owner(Owner::Principal("bob".into()));
    app.settle();
    assert_eq!(*sent.lock(), [("made before sign-in".to_owned(), Some("bob".to_owned()))]);
    // N6: Bob is shown neither Alice's mutation nor that there is one.
    assert_eq!((client.queued_mutations(), status(&client).queued), (vec![], 0));
    assert!(stored(&store).contains("alice's"), "it is kept");
    assert_eq!(client.store().read(|cache| cache.mutations().dropped), 0);

    // Bob signs out and Alice signs in: Bob's would be dropped, Alice's sent.
    client.set_owner(Owner::Principal("alice".into()));
    app.settle();
    assert_eq!(sent.lock().last().unwrap(), &("alice's".to_owned(), Some("alice".to_owned())));
}

/// A store whose reads fail until `failures` reaches zero.
struct FlakyStore {
    inner: MemoryStateStore,
    failures: AtomicU32,
}

impl StateStore for FlakyStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, rustnative_core::ServiceError> {
        if self.failures.load(Ordering::SeqCst) > 0 {
            self.failures.fetch_sub(1, Ordering::SeqCst);
            return Err(rustnative_core::ServiceError::new("the file is locked"));
        }
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), rustnative_core::ServiceError> {
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), rustnative_core::ServiceError> {
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        if self.failures.load(Ordering::SeqCst) > 0 {
            self.failures.fetch_sub(1, Ordering::SeqCst);
            return Err(ServiceError::new("the file is locked"));
        }
        self.inner.update(key, change)
    }
}

#[test]
fn a_queue_the_store_could_not_read_is_never_overwritten() {
    // L8-F7: a transient read error must not start an empty queue that the
    // next write saves over the stored one.
    let memory = MemoryStateStore::new();
    let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
    let mut app = Harness::new(&["a"], &["milk"]);
    let earlier = client().with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
    earlier.set_online(false);
    earlier.mutate(Mutation::new("add", "from-last-run")).unwrap();
    app.settle();

    let flaky = Arc::new(FlakyStore { inner: memory.clone(), failures: AtomicU32::new(2) });
    let client = QueryClient::new().with_offline_queue(flaky, ConflictPolicy::ServerWins);
    assert!(client.store().read(|cache| cache.mutations().unsaved));
    client.set_online(false);
    client.mutate(Mutation::new("add", "while-locked")).unwrap();
    let stored = String::from_utf8(memory.load(key).unwrap().unwrap()).unwrap();
    assert!(stored.contains("from-last-run") && !stored.contains("while-locked"), "{stored}");
    assert!(client.store().read(|cache| cache.mutations().unsaved));

    client.mutate(Mutation::new("add", "unlocked")).unwrap();
    let stored = String::from_utf8(memory.load(key).unwrap().unwrap()).unwrap();
    let order = ["from-last-run", "while-locked", "unlocked"].map(|item| stored.find(item));
    assert!(order.iter().all(Option::is_some) && order.is_sorted(), "{stored}");
    assert!(!client.store().read(|cache| cache.mutations().unsaved));
}

#[test]
fn a_stored_queue_that_does_not_decode_is_set_aside_not_overwritten() {
    let memory = MemoryStateStore::new();
    let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
    memory.save(key, b"a queue of another version").unwrap();
    let client =
        QueryClient::new().with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
    client.set_online(false);
    client.mutate(Mutation::new("add", "new")).unwrap();
    assert_eq!(memory.quarantined(key).as_deref(), Some(&b"a queue of another version"[..]));
    assert!(String::from_utf8(memory.load(key).unwrap().unwrap()).unwrap().contains("new"));
}

/// tests/fixtures/offline-queue: v1 is the bare list written before the
/// queue had a version, v2 the envelope, v2-claimed that with a mutation
/// that was being sent, and v2-written what this version writes.
fn stored_queue(version: &str) -> Vec<u8> {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::read(fixtures.join(format!("offline-queue/v{version}.json"))).unwrap()
}

#[test]
fn the_frozen_offline_queue_formats_still_load() {
    let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
    for version in ["1", "2", "2-claimed", "2-written", "2-renamed"] {
        let memory = MemoryStateStore::new();
        memory.save(key, &stored_queue(version)).unwrap();
        let client = QueryClient::new()
            .with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
        // Each person's client is shown their own.
        let queued = [Owner::Principal("alice".into()), Owner::SignedOut].map(|owner| {
            let client = QueryClient::new()
                .with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
            client.set_owner(owner);
            let mut queued = client.queued_mutations();
            assert_eq!(queued.len(), 1, "v{version}");
            queued.remove(0)
        });
        assert_eq!((queued[0].kind.as_str(), queued[0].key.as_str()), ("add", "k-1"));
        assert_eq!(queued[0].payload, serde_json::json!({ "title": "eggs" }));
        assert_eq!(queued[0].invalidates, [QueryKey::from("todos")]);
        assert_eq!(queued[0].owner, Owner::Principal("alice".into()));
        assert_eq!((&queued[1].owner, queued[1].expires), (&Owner::SignedOut, 4_102_444_800_000));

        client.set_online(false);
        client.mutate(Mutation::new("add", "bread")).unwrap();
        let stored: serde_json::Value =
            serde_json::from_slice(&memory.load(key).unwrap().unwrap()).unwrap();
        assert_eq!(stored["version"], 2, "written as this version's");
        assert_eq!(stored["mutations"].as_array().unwrap().len(), 3);
    }
}

#[test]
fn a_queue_of_a_later_version_is_set_aside() {
    let memory = MemoryStateStore::new();
    let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
    let later = br#"{"version":3,"mutations":[]}"#;
    memory.save(key, later).unwrap();
    let client =
        QueryClient::new().with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
    assert_eq!(client.queued_mutations(), []);
    assert_eq!(memory.quarantined(key).as_deref(), Some(&later[..]));
}

// ---------------------------------------------------------------------
// Pagination and batching
// ---------------------------------------------------------------------

struct Feed;
impl Component for Feed {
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
        Node::label("feed", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let client = client();
        let query = Query::infinite(["feed"], |cursor: Option<u32>| {
            let gate = GATE.with(|gate| gate.borrow_mut().take());
            async move {
                if let Some(gate) = gate {
                    gate.await.unwrap();
                }
                let start = cursor.unwrap_or(0);
                Ok::<_, QueryError>(Page {
                    items: (start..start + 3).collect::<Vec<u32>>(),
                    next: (start < 6).then_some(start + 3),
                })
            }
        })
        .stale_time(Duration::from_secs(10));
        let text = match client.use_query(context, query) {
            QueryState::Success(pages) | QueryState::Refreshing(pages) => {
                let pages: &Pages<u32, u32> = &pages;
                format!("{:?} more={}", pages.items, pages.next.is_some())
            }
            other => format!("{other:?}"),
        };
        Node::label("feed", text)
    }
}

/// A mounted `Feed` with its first page loaded.
fn feed() -> Harness {
    CLIENT.with(|client| *client.borrow_mut() = Some(QueryClient::new()));
    let executor = ManualExecutor::new();
    let tree = ComponentTree::with_scheduler(
        Feed,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    let mut app = Harness { executor, tree };
    app.settle();
    app
}

#[test]
fn an_infinite_query_loads_page_after_page() {
    let mut app = feed();
    assert_eq!(app.states(), ["[0, 1, 2] more=true"]);
    let key = QueryKey::from(["feed"]);
    client().fetch_next_page(&key);
    app.settle();
    client().fetch_next_page(&key);
    app.settle();
    assert_eq!(app.states(), ["[0, 1, 2, 3, 4, 5, 6, 7, 8] more=false"]);
    client().fetch_next_page(&key);
    app.settle();
    assert_eq!(client().fetch_count(), 3, "no page after the last");
}

#[test]
fn revalidating_an_infinite_query_keeps_every_page_it_had() {
    // L8-F16 (6): the first page replaced them all.
    let mut app = feed();
    client().fetch_next_page(&QueryKey::from(["feed"]));
    app.settle();
    client().invalidate("feed");
    app.settle();
    assert_eq!(app.states(), ["[0, 1, 2, 3, 4, 5] more=true"]);
}

#[test]
fn a_next_page_does_not_make_the_pages_before_it_fresh() {
    // L8-F13, the same shape: any settled fetch stamped the whole result.
    let mut app = feed();
    app.advance(Duration::from_secs(6));
    client().fetch_next_page(&QueryKey::from(["feed"]));
    app.advance(Duration::from_secs(6));
    client().window_focused();
    app.settle();
    assert_eq!(client().fetch_count(), 3, "the first page is twelve seconds old");
}

#[test]
fn a_page_loading_while_the_list_is_written_is_added_to_what_was_written() {
    // L8-F13, the same shape: the page was appended to the list as it was
    // when the page was asked for.
    let mut app = feed();
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    GATE.with(|slot| *slot.borrow_mut() = Some(gate));
    let key = QueryKey::from(["feed"]);
    client().fetch_next_page(&key);
    app.settle();
    client().set_data(&key, Pages { items: vec![0_u32, 1, 2, 100], next: Some(3_u32), pages: 1 });
    open.send(()).unwrap();
    app.settle();
    assert_eq!(app.states(), ["[0, 1, 2, 100, 3, 4, 5] more=true"]);
}

struct Authors;
impl Component for Authors {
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
        Node::column("authors", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let background = context.background();
        let loader = context.provide_scoped_with(|| {
            BatchLoader::new(&background, |ids: Vec<u32>| async move {
                BATCHES.with(|f| f.fetch_add(1, Ordering::SeqCst));
                Ok::<_, QueryError>(
                    ids.into_iter()
                        .map(|id| (id, format!("author {id}")))
                        .collect::<HashMap<_, _>>(),
                )
            })
        });
        let rows = (1..=3)
            .map(|id| {
                context.child_with_props::<Author, _>(
                    format!("row-{id}"),
                    (id, loader.clone()),
                    Author::new,
                )
            })
            .collect::<Vec<_>>();
        Node::column("authors", rows)
    }
}

struct Author {
    props: (u32, BatchLoader<u32, String>),
}
impl Component for Author {
    type Props = (u32, BatchLoader<u32, String>);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::label("name", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (id, loader) = self.props.clone();
        let query =
            Query::local(vec!["author".to_owned(), id.to_string()], move || loader.load(id));
        let text = client()
            .use_query(context, query)
            .data()
            .map_or_else(String::new, |name| (**name).clone());
        Node::label("name", text)
    }
}

#[test]
fn colocated_requirements_are_batched_into_one_request() {
    CLIENT.with(|client| *client.borrow_mut() = Some(QueryClient::new()));
    BATCHES.with(|f| f.store(0, Ordering::SeqCst));
    let executor = ManualExecutor::new();
    let mut tree = ComponentTree::with_scheduler(
        Authors,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    for _ in 0..10 {
        executor.run_until_stalled();
        tree.pump_tasks();
    }
    let mut names = Vec::new();
    tree.view().visit(&mut |node, _, _| {
        if let Node::Label(label) = node {
            names.push(label.text().to_owned());
        }
    });
    assert_eq!(names, ["author 1", "author 2", "author 3"]);
    assert_eq!(BATCHES.with(|f| f.load(Ordering::SeqCst)), 1, "one request for three rows");
}

// ---------------------------------------------------------------------
// Fix round 1 of U46: one queue for every client, a key for every request
// ---------------------------------------------------------------------

/// Serves an application to an [`HttpClient`], and can leave the next
/// request without an answer after running it, as a crash does.
struct Backend {
    service: AppService,
    runtime: tokio::runtime::Runtime,
    silent: AtomicBool,
    /// Each request's idempotency key and answer.
    seen: Mutex<Vec<(String, u16)>>,
    /// The session every client of it shares, as a cookie.
    session: Mutex<Option<String>>,
}

/// Who each write ran as.
type RanAs = Arc<Mutex<Vec<Option<String>>>>;

impl Backend {
    /// `/add` counts the writes it runs; `/rename` answers 409 unless the
    /// payload says `force`; `/refuse` always answers 422; `/break` counts
    /// the write and panics; `/busy` answers 429 once, then counts the write.
    fn start() -> (Arc<Self>, Arc<AtomicU32>) {
        use rustnative_server::{Json, ServerApp, post};
        let effects = Arc::new(AtomicU32::new(0));
        let (added, renamed) = (Arc::clone(&effects), Arc::clone(&effects));
        let (broken, late) = (Arc::clone(&effects), Arc::clone(&effects));
        let busy = Arc::new(AtomicBool::new(true));
        let service = ServerApp::new()
            .route(
                "/add",
                post(move || {
                    let added = Arc::clone(&added);
                    async move {
                        added.fetch_add(1, Ordering::SeqCst);
                        "added"
                    }
                })
                .csrf_exempt()
                .public(),
            )
            .route(
                "/rename",
                post(move |Json(body): Json<serde_json::Value>| {
                    let renamed = Arc::clone(&renamed);
                    async move {
                        if body["force"] == true {
                            renamed.fetch_add(1, Ordering::SeqCst);
                            (http::StatusCode::OK, "\"renamed\"")
                        } else {
                            (http::StatusCode::CONFLICT, "\"theirs\"")
                        }
                    }
                })
                .csrf_exempt()
                .public(),
            )
            .route(
                "/refuse",
                post(|| async { (http::StatusCode::UNPROCESSABLE_ENTITY, "no") })
                    .csrf_exempt()
                    .public(),
            )
            .route(
                "/break",
                post(move || {
                    let broken = Arc::clone(&broken);
                    async move {
                        broken.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(broken.load(Ordering::SeqCst), 0, "the handler panics");
                        "never"
                    }
                })
                .csrf_exempt()
                .public(),
            )
            .route(
                "/busy",
                post(move || {
                    let (busy, late) = (Arc::clone(&busy), Arc::clone(&late));
                    async move {
                        if busy.swap(false, Ordering::SeqCst) {
                            return (http::StatusCode::TOO_MANY_REQUESTS, "not now");
                        }
                        late.fetch_add(1, Ordering::SeqCst);
                        (http::StatusCode::OK, "done")
                    }
                })
                .csrf_exempt()
                .public(),
            )
            .into_service();
        (Self::serving(service), effects)
    }

    fn serving(service: AppService) -> Arc<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (silent, seen) = (AtomicBool::new(false), Mutex::default());
        Arc::new(Self { service, runtime, silent, seen, session: Mutex::default() })
    }

    /// With the framework's sessions; `/add` and `/sign-out` say who they ran
    /// as.
    fn with_sessions() -> (Arc<Self>, RanAs) {
        Self::with_ended(Arc::new(MemoryEnded::default()))
    }

    /// The same, with `ended` told of each session that is signed out.
    fn with_ended(ended: Arc<dyn EndedSessions>) -> (Arc<Self>, RanAs) {
        use rustnative_server::auth::PRINCIPAL_KEY;
        use rustnative_server::auth::session::{Session, Sessions};
        use rustnative_server::{ServerApp, config::Secret, post};
        let ran_as = RanAs::default();
        let (log, out) = (Arc::clone(&ran_as), Arc::clone(&ran_as));
        let sessions =
            Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).with_ended(ended);
        let (before, after) = sessions.middleware();
        let add = move |session: Session| {
            log.lock().push(session.get::<String>(PRINCIPAL_KEY));
            async { "added" }
        };
        let sign_out = move |session: Session| {
            out.lock().push(session.get::<String>(PRINCIPAL_KEY));
            session.clear();
            async { "signed out" }
        };
        let sign_in = |session: Session| async move {
            session.set(PRINCIPAL_KEY, &"Ada");
            "signed in"
        };
        let service = ServerApp::new()
            .before(before)
            .after(after)
            .route("/add", post(add).csrf_exempt().public())
            .route("/sign-in", post(sign_in).csrf_exempt().public())
            .route("/sign-out", post(sign_out).csrf_exempt().public())
            .into_service();
        (Self::serving(service), ran_as)
    }

    /// Ada signs in to the session, and no client is told. The answer names
    /// whom a client is to call her.
    fn sign_in(&self) -> Owner {
        let request = http::Request::post("/sign-in").body(bytes::Bytes::new()).unwrap();
        let answer = self.runtime.block_on(self.service.handle(request, None));
        let cookies = answer.headers().get_all("set-cookie").iter();
        let mut cookies = cookies.map(|cookie| cookie.to_str().unwrap());
        let session = cookies.find(|cookie| cookie.starts_with("__Host-session=")).unwrap();
        *self.session.lock() = session.split(';').next().map(str::to_owned);
        Owner::Principal(answer.headers()["x-rn-owner"].to_str().unwrap().to_owned())
    }

    fn keys(&self) -> Vec<String> {
        self.seen.lock().iter().map(|(key, _)| key.clone()).collect()
    }

    fn answers(&self) -> Vec<u16> {
        self.seen.lock().iter().map(|(_, status)| *status).collect()
    }
}

#[async_trait::async_trait]
impl HttpService for Backend {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let path = request.url().trim_start_matches("https://api.example.com");
        let mut call = http::Request::builder().method(request.method().as_str()).uri(path);
        let mut key = String::new();
        for (name, value) in request.headers() {
            if name == "idempotency-key" {
                key.clone_from(value);
            }
            call = call.header(name, value);
        }
        if let Some(session) = &*self.session.lock() {
            call = call.header("cookie", session);
        }
        let call = call.body(bytes::Bytes::from(request.body_bytes().to_vec())).unwrap();
        let answer = self.runtime.block_on(self.service.handle(call, None));
        self.seen.lock().push((key, answer.status().as_u16()));
        if self.silent.swap(false, Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let headers = answer
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()));
        Ok(HttpResponse::new(answer.status().as_u16(), headers.collect(), answer.body().to_vec()))
    }
}

const ADD: Endpoint<serde_json::Value, ()> = Endpoint::post("add");
const RENAME: Endpoint<serde_json::Value, ()> = Endpoint::post("rename");

/// A run of an application whose handlers know nothing of keys.
fn run_with<S: StateStore + 'static>(
    store: &Arc<S>,
    backend: &Arc<Backend>,
    policy: ConflictPolicy,
) -> (Harness, QueryClient) {
    let app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), policy);
    let http = HttpClient::new(backend.clone(), "https://api.example.com");
    let rename = http.clone();
    for path in ["refuse", "break", "busy", "sign-out"] {
        let http = http.clone();
        client.register_mutation(path, move |request| {
            let http = http.clone();
            async move {
                let endpoint = Endpoint::<serde_json::Value, ()>::post(path);
                endpoint.write(&http, &[], Some(&request.payload)).await
            }
        });
    }
    client.register_mutation("add", move |request| {
        let http = http.clone();
        async move { ADD.write(&http, &[], Some(&request.payload)).await }
    });
    client.register_mutation("rename", move |request| {
        let http = rename.clone();
        async move {
            let body = serde_json::json!({ "name": request.payload, "force": request.force });
            RENAME.write(&http, &[], Some(&body)).await
        }
    });
    client.set_owner(Owner::SignedOut);
    (app, client)
}

/// Ends a run: its tree, its client, and whatever they were doing.
fn end((app, client): (Harness, QueryClient)) {
    drop(app);
    CLIENT.with(|slot| slot.borrow_mut().take());
    drop(client);
}

fn status(client: &QueryClient) -> rustnative_data::MutationStatus {
    client.store().read(rustnative_data::Cache::mutations)
}

#[test]
fn the_frozen_note_of_a_sign_out_still_loads() {
    use rustnative_data::mutation::{DROPPED_KEY, OFFLINE_QUEUE_KEY};
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let note = std::fs::read(fixtures.join("offline-queue/dropped-v1.json")).unwrap();
    let store = Arc::new(MemoryStateStore::new());
    store.save(DROPPED_KEY, &note).unwrap();
    store.save(OFFLINE_QUEUE_KEY, &stored_queue("2-written")).unwrap();
    let client = QueryClient::new().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::Principal("alice".into()));
    assert_eq!(client.queued_mutations(), [], "`k-1` was hers");
    client.set_owner(Owner::SignedOut);
    assert_eq!(client.queued_mutations().len(), 1, "`k-2` is nobody's");
}

fn stored(store: &MemoryStateStore) -> String {
    let queue = store.load(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap();
    String::from_utf8(queue.unwrap_or_default()).unwrap()
}

#[test]
fn a_write_the_server_ran_before_a_crash_is_not_run_again_by_the_next_run() {
    // U46 review H1, against a RustNative server: the handler does nothing
    // about the key, and the run ends after the write ran and before its
    // answer.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ServerWins);
    backend.silent.store(true, Ordering::SeqCst);
    run.1.mutate(Mutation::new("add", "eggs")).unwrap();
    run.0.settle();
    assert_eq!((effects.load(Ordering::SeqCst), status(&run.1).pending), (1, 1));
    end(run);

    let mut run = run_with(&store, &backend, ConflictPolicy::ServerWins);
    run.0.settle();
    let keys = backend.keys();
    assert_eq!(keys.len(), 2, "sent again");
    assert!(!keys[0].is_empty() && keys[0] == keys[1], "under one key: {keys:?}");
    assert_eq!(effects.load(Ordering::SeqCst), 1, "one effect");
    assert_eq!(run.1.queued_mutations(), []);
}

#[test]
fn a_mutation_made_signed_out_never_runs_as_who_has_signed_in_meanwhile() {
    // The review of dafe2165, against a RustNative server: another process
    // signed in to the session this one shares, and this one is not told.
    let (backend, ran_as) = Backend::with_sessions();
    let store = Arc::new(MemoryStateStore::new());
    let (mut app, client) = run_with(&store, &backend, ConflictPolicy::ServerWins);
    client.mutate(Mutation::new("add", "nobody is signed in")).unwrap();
    app.settle();
    assert_eq!(*ran_as.lock(), [None]);

    client.set_online(false);
    client.mutate(Mutation::new("add", "made signed out")).unwrap();
    backend.sign_in();
    client.set_online(true);
    app.settle();
    assert_eq!(*ran_as.lock(), [None], "it ran as Ada");
    assert_eq!((status(&client).rejected, client.queued_mutations().len()), (1, 0), "and is told");

    // As when this process is told of the sign-in before it sends.
    client.set_online(false);
    client.mutate(Mutation::new("add", "made signed out")).unwrap();
    client.set_owner(Owner::Principal("ada".into()));
    client.set_online(true);
    app.settle();
    assert_eq!((client.queued_mutations().len(), backend.keys().len()), (0, 2));
}

#[test]
fn a_refusal_lost_in_a_crash_is_still_a_refusal_for_the_next_run() {
    // U47 re-review 2 S1 b: the repeated answer has the first one's status.
    let (backend, _) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ClientWins);
    backend.silent.store(true, Ordering::SeqCst);
    run.1.mutate(Mutation::new("refuse", "eggs")).unwrap();
    run.0.settle();
    end(run);

    let mut run = run_with(&store, &backend, ConflictPolicy::ClientWins);
    run.0.settle();
    assert_eq!(backend.answers(), [422, 422]);
    assert_eq!((status(&run.1).rejected, status(&run.1).unknown), (1, 0));
    assert_eq!(run.1.queued_mutations(), []);
}

/// Keeps, of each request, whether it carried a key, and an owner, and
/// whether [`Next::to_own_origin`] called it the client's own.
#[derive(Clone, Default)]
struct Carried(Arc<Mutex<Vec<[bool; 3]>>>);

#[async_trait::async_trait]
impl Interceptor for Carried {
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError> {
        let has = |wanted: &str| request.headers().iter().any(|(name, _)| name == wanted);
        let own = next.to_own_origin(request.url());
        self.0.lock().push([has("idempotency-key"), has("x-rn-owner"), own]);
        Ok(HttpResponse::new(200, vec![], b"null".to_vec()))
    }
}

#[test]
fn a_write_carries_its_key_and_owner_only_to_the_clients_own_server() {
    // U46, U51: two URLs without an origin counted as the same one, so with a
    // browser client's relative base a write to any host carried both.
    const API: &str = "https://api.example.com";
    for (base, path, own) in [
        (API, "x", true),
        (API, "https://API.example.com:443/x", true),
        ("", "x", true),
        ("/v1", "x?next=https://evil.test/", true),
        (API, "https://evil.test/x", false),
        (API, "https://evil.test\\@api.example.com/x", false),
        ("", "https://evil.test/x", false),
        ("", "https://evil.test\\@x/", false),
        ("", "\\evil.test/x", false),
        ("", "\t/evil.test/x", false),
    ] {
        let mut app = Harness::new(&["a"], &["milk"]);
        let asked = Carried::default();
        let http = HttpClient::new(Backend::start().0, base).with(asked.clone());
        let client = client();
        client.register_mutation("go", move |_| {
            let http = http.clone();
            async move { Endpoint::<(), ()>::post(path).write(&http, &[], None).await }
        });
        client.set_owner(Owner::Principal("ada".into()));
        client.mutate(Mutation::new("go", ())).unwrap();
        app.settle();
        assert_eq!(*asked.0.lock(), [[own; 3]], "{path:?} from {base:?}");
    }
}

#[test]
fn a_client_that_cannot_tell_its_own_requests_sends_none_and_keeps_the_write() {
    // U51: such a client's writes went out without a key, unsaid, and one
    // sent again could run twice.
    for base in [
        "api",
        "ada:pw@api.example.com",
        "https://ada:pw@api.example.com",
        "//ada:pw@evil.test",
        "/\\evil.test",
    ] {
        let mut app = Harness::new(&["a"], &["milk"]);
        let (asked, said) = (Carried::default(), Arc::new(Mutex::new(Vec::new())));
        let http = HttpClient::new(Backend::start().0, base).with(asked.clone());
        let store = Arc::new(MemoryStateStore::new());
        let client = client().with_offline_queue(store, ConflictPolicy::ServerWins);
        let heard = Arc::clone(&said);
        client.register_mutation("go", move |_| {
            let (http, heard) = (http.clone(), Arc::clone(&heard));
            async move {
                // Its own path, and one with a host.
                for path in ["x", "https://api.example.com/x"] {
                    let called = Endpoint::<(), ()>::post(path).call(&http, &[], None).await;
                    heard.lock().push(called.unwrap_err().to_string());
                }
                Endpoint::<(), ()>::post("x").write(&http, &[], None).await
            }
        });
        client.set_owner(Owner::SignedOut);
        client.mutate(Mutation::new("go", ())).unwrap();
        app.settle();
        assert!(asked.0.lock().is_empty(), "{base:?}: something was sent");
        let said = said.lock();
        assert_eq!(said.len(), 2, "{base:?}");
        for error in said.iter() {
            assert!(error.contains("has no origin") && !error.contains("pw"), "{base:?}: {error}");
        }
        assert_eq!((status(&client).rejected, client.queued_mutations().len()), (0, 1), "{base:?}");
    }
}

#[test]
fn a_write_the_server_was_cut_off_in_is_neither_taken_for_sent_nor_sent_again() {
    // U47 re-review 2 S1 c: the handler panicked after its effect. The client
    // took the answer to the repeated key for success, and with another
    // reading `ClientWins` would have run it twice.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ClientWins);
    run.1
        .mutate(
            Mutation::new("break", "eggs")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("eggs".into())),
        )
        .unwrap();
    run.1.mutate(Mutation::new("add", "bread")).unwrap();
    run.0.settle();
    assert_eq!(backend.seen.lock().len(), 1, "a live 500 is not an answer yet");
    assert_eq!(run.0.states(), ["ok: milk,eggs"]);
    // What the server holds by now, which only a new fetch can show.
    SERVER.with(|server| server.borrow_mut().push("bread".into()));

    run.0.advance(Duration::from_secs(6));
    assert_eq!((status(&run.1).unknown, status(&run.1).rejected), (1, 0));
    assert_eq!(run.0.states(), ["ok: milk,bread"], "rolled back, and fetched again");
    assert!(status(&run.1).online);
    run.0.advance(Duration::from_secs(3600));
    let keys = backend.keys();
    assert_eq!(keys.len(), 3, "twice under its key, then the next mutation: {keys:?}");
    assert!(keys[0] == keys[1] && keys[1] != keys[2], "{keys:?}");
    assert_eq!(effects.load(Ordering::SeqCst), 2, "one effect each");
    assert_eq!(run.1.queued_mutations(), []);
    assert!(!stored(&store).contains("eggs"));
}

/// A run whose queue is in the files of `directory`, which it opens anew, as
/// an application that has just started does.
fn run_on_disk(
    directory: &std::path::Path,
    backend: &Arc<Backend>,
    policy: ConflictPolicy,
) -> (Harness, QueryClient) {
    let store = rustnative_core::services::FileStateStore::in_directory(directory).unwrap();
    run_with(&Arc::new(store), backend, policy)
}

#[test]
fn a_queue_in_a_file_is_sent_to_the_server_by_the_next_run_and_runs_once() {
    // Queue, file and server together: what the file keeps of a mutation is
    // what the server knows it by.
    let (backend, effects) = Backend::start();
    let directory = shared_directory("server");
    let mut run = run_on_disk(&directory, &backend, ConflictPolicy::ServerWins);
    backend.silent.store(true, Ordering::SeqCst);
    run.1.mutate(Mutation::new("add", "eggs")).unwrap();
    run.1.mutate(Mutation::new("add", "bread")).unwrap();
    run.0.settle();
    assert_eq!((effects.load(Ordering::SeqCst), run.1.queued_mutations().len()), (1, 2));
    end(run);

    let mut run = run_on_disk(&directory, &backend, ConflictPolicy::ServerWins);
    run.0.settle();
    let keys = backend.keys();
    assert_eq!(keys.len(), 3, "the first again, then the second: {keys:?}");
    assert!(keys[0] == keys[1] && keys[1] != keys[2], "{keys:?}");
    assert_eq!(effects.load(Ordering::SeqCst), 2, "one effect each");
    assert_eq!((status(&run.1).rejected, run.1.queued_mutations()), (0, vec![]));
    end(run);

    // The file has nothing left either.
    let mut run = run_on_disk(&directory, &backend, ConflictPolicy::ServerWins);
    run.0.settle();
    assert_eq!((run.1.queued_mutations(), backend.keys().len()), (vec![], 3));
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_conflict_whose_answer_was_lost_is_a_conflict_for_the_next_run() {
    // The repeated answer says `409` and has the server's version, which is
    // what the merge is given.
    let merge = ConflictPolicy::Merge(|client, server| {
        assert_eq!(
            (client.as_str(), server.and_then(serde_json::Value::as_str)),
            (Some("mine"), Some("theirs"))
        );
        Some(client.clone())
    });
    for policy in [ConflictPolicy::ClientWins, merge] {
        let (backend, effects) = Backend::start();
        let directory = shared_directory("conflict");
        let mut run = run_on_disk(&directory, &backend, policy);
        backend.silent.store(true, Ordering::SeqCst);
        run.1.mutate(Mutation::new("rename", "mine")).unwrap();
        run.0.settle();
        assert_eq!(backend.answers(), [409], "{policy:?}");
        end(run);

        let mut run = run_on_disk(&directory, &backend, policy);
        run.0.settle();
        assert_eq!(backend.answers(), [409, 409, 200], "{policy:?}");
        let keys = backend.keys();
        assert_eq!(keys[1], keys[0], "the same request, which did not run again");
        assert_eq!(keys[2], format!("{}-forced", keys[0]));
        assert_eq!(effects.load(Ordering::SeqCst), 1, "{policy:?}");
        assert_eq!((status(&run.1).rejected, run.1.queued_mutations()), (0, vec![]));
        assert_eq!(status(&run.1).unknown, 0, "{policy:?}");
        end(run);
        std::fs::remove_dir_all(&directory).ok();
    }
}

#[test]
fn a_handler_that_answers_not_now_runs_when_it_is_asked_again() {
    // A handler's `429` settles nothing: were it kept, the client that waits
    // and repeats would never get another answer.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ServerWins);
    run.1.mutate(Mutation::new("busy", "eggs")).unwrap();
    run.0.settle();
    assert_eq!((backend.answers(), effects.load(Ordering::SeqCst)), (vec![429], 0));
    assert_eq!(run.1.queued_mutations().len(), 1, "it waits");
    run.0.advance(Duration::from_secs(6));
    assert_eq!((backend.answers(), effects.load(Ordering::SeqCst)), (vec![429, 200], 1));
    let keys = backend.keys();
    assert_eq!(keys[0], keys[1]);
    assert_eq!((status(&run.1).rejected, run.1.queued_mutations()), (0, vec![]));
}

/// Fails to record the first session that ends, or records it and still
/// says that it failed.
struct Unsure {
    records: bool,
    fails: AtomicBool,
    ended: MemoryEnded,
}

#[async_trait::async_trait]
impl EndedSessions for Unsure {
    async fn end(&self, key: &str, until: u64) -> Result<(), rustnative_server::ServerError> {
        let fails = self.fails.swap(false, Ordering::SeqCst);
        if !fails || self.records {
            self.ended.end(key, until).await?;
        }
        if fails { Err(rustnative_server::ServerError::internal("down")) } else { Ok(()) }
    }

    fn has_ended(&self, key: &str) -> Result<bool, rustnative_server::ServerError> {
        self.ended.has_ended(key)
    }
}

#[test]
fn a_sign_out_whose_first_answer_was_an_error_is_never_taken_for_done_while_it_is_not() {
    for records in [false, true] {
        let ended = Unsure { records, fails: AtomicBool::new(true), ended: MemoryEnded::default() };
        let (backend, ran_as) = Backend::with_ended(Arc::new(ended));
        let owner = backend.sign_in();
        let store = Arc::new(MemoryStateStore::new());
        let mut run = run_with(&store, &backend, ConflictPolicy::ClientWins);
        run.1.set_owner(owner);
        run.1.mutate(Mutation::new("sign-out", ())).unwrap();
        run.0.settle();
        assert_eq!(backend.answers(), [500], "recorded {records}");
        assert_eq!((status(&run.1).unknown, run.1.queued_mutations().len()), (0, 1), "not yet");
        run.0.advance(Duration::from_secs(6));
        let keys = backend.keys();
        assert!(keys.len() == 2 && keys[0] == keys[1], "{keys:?}");
        let ada = || Some("Ada".to_owned());
        if records {
            // The session had ended: the repeat comes from someone signed
            // out, and is refused as hers. She is not told that it went well.
            assert_eq!(backend.answers(), [500, 403]);
            assert_eq!(*ran_as.lock(), [ada()], "it ran once");
            assert_eq!((status(&run.1).unknown, status(&run.1).rejected), (0, 1));
        } else {
            // It had not: she is still signed in, and is told that no one
            // knows, not that she is signed out.
            assert_eq!(backend.answers(), [500, 409]);
            assert_eq!(*ran_as.lock(), [ada()], "it ran once");
            assert_eq!((status(&run.1).unknown, status(&run.1).rejected), (1, 0));
        }
        assert_eq!(run.1.queued_mutations(), []);
        end(run);
    }
}

#[test]
fn a_forced_write_after_a_conflict_is_a_request_of_its_own() {
    // U46 review M1: sent under the first request's key, the server took it
    // for another request (422) or repeated its 409.
    for policy in
        [ConflictPolicy::ClientWins, ConflictPolicy::Merge(|client, _| Some(client.clone()))]
    {
        let (backend, effects) = Backend::start();
        let store = Arc::new(MemoryStateStore::new());
        let mut run = run_with(&store, &backend, policy);
        run.1.mutate(Mutation::new("rename", "mine")).unwrap();
        run.0.settle();
        let keys = backend.keys();
        assert_eq!(keys.len(), 2, "{policy:?}");
        assert_eq!(keys[1], format!("{}-forced", keys[0]), "tied to the one it supersedes");
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        assert_eq!((status(&run.1).rejected, run.1.queued_mutations()), (0, vec![]));
    }
}

#[test]
fn a_forced_write_the_server_ran_before_a_crash_is_not_run_again() {
    // H1 with M1: the crash comes after the forced write ran.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ClientWins);
    run.1.mutate(Mutation::new("rename", "first")).unwrap();
    run.0.settle();
    assert_eq!(effects.load(Ordering::SeqCst), 1);
    run.1.mutate(Mutation::new("rename", "mine")).unwrap();
    // The conflict is answered, then the forced write is not.
    for _ in 0..50 {
        if backend.seen.lock().len() == 3 {
            backend.silent.store(true, Ordering::SeqCst);
        }
        run.0.step();
    }
    assert_eq!((effects.load(Ordering::SeqCst), backend.keys().len()), (2, 4));
    assert!(stored(&store).contains("-forced"), "stored before it was sent");
    end(run);

    let mut run = run_with(&store, &backend, ConflictPolicy::ClientWins);
    run.0.settle();
    let keys = backend.keys();
    assert_eq!((keys.len(), &keys[4]), (5, &keys[3]), "only the forced one is sent again");
    assert_eq!(effects.load(Ordering::SeqCst), 2, "one effect each");
    assert_eq!(run.1.queued_mutations(), []);
}

#[test]
fn each_distinct_request_of_a_handler_has_its_own_key_on_every_attempt() {
    // H1: two writes under one key are one request to the server.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ServerWins);
    let http = HttpClient::new(backend.clone(), "https://api.example.com");
    let tries = Arc::new(AtomicU32::new(0));
    run.1.register_mutation("both", move |_| {
        let (http, tries) = (http.clone(), Arc::clone(&tries));
        async move {
            for item in ["one", "two", "one"] {
                ADD.write(&http, &[], Some(&item.into())).await?;
            }
            if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(MutationError::NotYet("busy".into()));
            }
            Ok(())
        }
    });
    run.1.mutate(Mutation::new("both", ())).unwrap();
    run.0.settle();
    run.0.advance(Duration::from_secs(5));
    let keys = backend.keys();
    let (one, two) = (keys[0].clone(), format!("{}.2", keys[0]));
    assert_eq!(keys, [&one, &two, &one, &one, &two, &one].map(Clone::clone));
    assert_eq!(effects.load(Ordering::SeqCst), 2, "each distinct write ran once");
}

#[test]
fn a_request_no_mutation_makes_carries_no_key() {
    // H1: the key is the mutation's, not the thread's.
    let (backend, _) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let mut run = run_with(&store, &backend, ConflictPolicy::ServerWins);
    run.1.mutate(Mutation::new("add", "eggs")).unwrap();
    run.0.settle();
    let http = HttpClient::new(backend.clone(), "https://api.example.com");
    let write = async { ADD.write(&http, &[], Some(&"eggs".into())).await };
    // Not on a runtime: the backend has its own.
    let mut write = std::pin::pin!(write);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(write.as_mut().poll(&mut context).is_ready());
    let keys = backend.keys();
    assert!(!keys[0].is_empty() && keys[1].is_empty(), "{keys:?}");
}

#[test]
fn mutations_are_sent_one_at_a_time_in_the_order_they_were_made() {
    // U46 review M3: made online they were sent together, and one queued
    // before a later one could arrive after it.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    let gate = Mutex::new(Some(gate));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("set", move |request| {
        log.lock().push(request.payload.as_u64().unwrap());
        let gate = gate.lock().take();
        async move {
            if let Some(gate) = gate {
                gate.await.unwrap();
            }
            Ok(())
        }
    });
    for value in 1..=3 {
        client.mutate(Mutation::new("set", value)).unwrap();
        app.settle();
    }
    assert_eq!(*sent.lock(), [1], "the others wait for the first");
    assert_eq!((status(&client).pending, status(&client).queued), (1, 2));
    open.send(()).unwrap();
    app.settle();
    assert_eq!(*sent.lock(), [1, 2, 3]);
}

#[test]
fn a_handler_that_panics_rejects_its_mutation_and_the_next_one_is_sent() {
    // U46 review M4 (its probe): the queue stopped for good.
    let mut app = Harness::new(&["a"], &["milk"]);
    let store = Arc::new(MemoryStateStore::new());
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        let log = Arc::clone(&log);
        async move {
            let item = request.payload.as_str().unwrap().to_owned();
            assert_ne!(item, "poison", "the handler panics");
            log.lock().push(item);
            Ok(())
        }
    });
    client.set_online(false);
    client
        .mutate(
            Mutation::new("add", "poison")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("poison".into())),
        )
        .unwrap();
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    client.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["eggs"]);
    assert_eq!((status(&client).rejected, status(&client).pending), (1, 0));
    assert_eq!(app.states(), ["ok: milk"], "rolled back");
    assert!(!stored(&store).contains("poison"));
}

#[test]
fn a_merge_that_panics_rejects_its_mutation() {
    // M4, the same shape: the merge function is the application's too.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let policy = ConflictPolicy::Merge(|_, _| panic!("the merge panics"));
    let mut run = run_with(&store, &backend, policy);
    run.1.mutate(Mutation::new("rename", "mine")).unwrap();
    run.1.mutate(Mutation::new("add", "eggs")).unwrap();
    run.0.settle();
    assert_eq!((status(&run.1).rejected, effects.load(Ordering::SeqCst)), (1, 1));
}

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

#[test]
fn a_merge_and_a_handler_whose_panics_panic_reject_their_mutations() {
    // The second handler panics before it returns its future, the third in it.
    let (backend, effects) = Backend::start();
    let store = Arc::new(MemoryStateStore::new());
    let policy = ConflictPolicy::Merge(|_, _| std::panic::panic_any(Bomb));
    let mut run = run_with(&store, &backend, policy);
    run.1.register_mutation("at once", |_| -> std::future::Ready<Result<(), MutationError>> {
        std::panic::panic_any(Bomb)
    });
    run.1.register_mutation("later", |_| async { std::panic::panic_any(Bomb) });
    run.1.mutate(Mutation::new("rename", "mine")).unwrap();
    run.1.mutate(Mutation::new("at once", "mine")).unwrap();
    run.1.mutate(Mutation::new("later", "mine")).unwrap();
    run.1.mutate(Mutation::new("add", "eggs")).unwrap();
    run.0.settle();
    assert_eq!((status(&run.1).rejected, effects.load(Ordering::SeqCst)), (3, 1));
}

#[test]
fn a_merge_that_refuses_rejects_its_mutation() {
    // U46 re-review 3 S3: without the server's version, all it could return
    // was a payload that overwrites it.
    let mut app = Harness::new(&["a"], &["milk"]);
    let store = Arc::new(MemoryStateStore::new());
    let policy = ConflictPolicy::Merge(|client, server| server.map(|_| client.clone()));
    let client = client().with_offline_queue(store, policy);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        let conflict = request.payload == "eggs" && !request.force;
        log.lock().push((request.payload.as_str().unwrap().to_owned(), request.force));
        async move { if conflict { Err(MutationError::Conflict { server: None }) } else { Ok(()) } }
    });
    client.set_owner(Owner::SignedOut);
    client.mutate(eggs()).unwrap();
    client.mutate(Mutation::new("add", "bread")).unwrap();
    app.settle();
    assert_eq!(
        *sent.lock(),
        [("eggs".to_owned(), false), ("bread".to_owned(), false)],
        "never forced"
    );
    assert_eq!((status(&client).rejected, client.queued_mutations()), (1, vec![]));
    assert_eq!(app.states(), ["ok: milk"], "rolled back");
}

#[test]
fn a_queue_whose_tree_is_gone_goes_on_in_the_next_one() {
    // M4, the same shape: the task the queue waited for was dropped with its
    // tree, and the client waited for it for good. That a tree drops its
    // remaining tasks with itself is U35's.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&sent);
    client.register_mutation("add", move |_| {
        let first = count.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            if first {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    });
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    app.settle();
    assert_eq!(status(&client).pending, 1);
    drop(app);

    let mut app = window(&ManualExecutor::new());
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 2, "sent again");
    assert_eq!((status(&client).pending, client.queued_mutations()), (0, vec![]));
}

#[test]
fn a_payload_json_cannot_hold_is_refused_before_anything_is_shown_or_stored() {
    // L8-F7: `null` was shown, stored, and sent as the write.
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let mut run = version(&["move"], &store, &asked);
    let moved = HashMap::from([((1, 2), "a knight")]);
    let made = run.1.mutate(
        Mutation::new("move", &moved)
            .optimistic::<Vec<String>>(["todos"], |items| items.push("a knight".into()))
            .invalidates("todos"),
    );
    // Before a turn passes: nothing waits, either.
    assert_eq!((status(&run.1).pending, run.1.queued_mutations()), (0, vec![]));
    assert!(!run.0.states().iter().any(|shown| shown.contains("a knight")));
    let stored = store.load(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap();
    let stored = String::from_utf8(stored.unwrap_or_default()).unwrap();
    assert!(!stored.contains("move"), "{stored}");
    run.0.settle();
    assert!(!run.0.states().iter().any(|shown| shown.contains("a knight")));
    assert_eq!(*asked.lock(), []);
    let refused = made.unwrap_err();
    assert_eq!(refused.kind(), "move");
    assert!(refused.to_string().contains("key must be a string"), "{refused}");

    // The next one is made.
    run.1.mutate(Mutation::new("move", "a rook")).unwrap();
    run.0.settle();
    assert_eq!(payloads(&asked), ["a rook"]);
}

/// What handlers were asked to send: the kind, the payload, and the key.
type Asked = Arc<Mutex<Vec<(String, String, String)>>>;

/// Registers a handler of `kind` with `client` that accepts everything.
fn accept(client: &QueryClient, kind: &str, asked: &Asked) {
    let asked = Arc::clone(asked);
    client.register_mutation(kind, move |request| {
        let payload = request.payload.as_str().unwrap().to_owned();
        asked.lock().push((request.kind, payload, request.key));
        async { Ok(()) }
    });
}

/// A run of a version of the application that has handlers of `kinds`.
fn version(kinds: &[&str], store: &Arc<MemoryStateStore>, asked: &Asked) -> (Harness, QueryClient) {
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    for kind in kinds {
        accept(&client, kind, asked);
    }
    client.set_owner(Owner::SignedOut);
    client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
    app.settle();
    (app, client)
}

fn payloads(asked: &Asked) -> Vec<String> {
    asked.lock().iter().map(|(_, payload, _)| payload.clone()).collect()
}

#[test]
fn a_mutation_whose_kind_has_no_handler_waits_for_one_over_a_restart() {
    // L8-F8: a version without the kind rejected what the person did offline.
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let run = version(&["rename"], &store, &asked);
    run.1.set_online(false);
    run.1.mutate(Mutation::new("rename", "eggs")).unwrap();
    let made = run.1.queued_mutations();
    end(run);

    for kinds in [&["add"][..], &[]] {
        let mut run = version(kinds, &store, &asked);
        run.0.advance(Duration::from_secs(3600));
        assert_eq!((payloads(&asked), status(&run.1).rejected), (vec![], 0), "{kinds:?}");
        assert_eq!(run.1.queued_mutations(), made, "{kinds:?}");
        assert!(stored(&store).contains("eggs"), "{kinds:?}: kept for the next run");
        if kinds.is_empty() {
            accept(&run.1, "rename", &asked);
            run.0.settle();
            assert_eq!(*asked.lock(), [("rename".into(), "eggs".into(), made[0].key.clone())]);
            assert_eq!(run.1.queued_mutations(), []);
            assert!(!stored(&store).contains("eggs"));
        }
        end(run);
    }
}

#[test]
fn only_what_may_be_about_the_same_waits_for_a_mutation_without_a_handler() {
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let run = version(&["rename", "add"], &store, &asked);
    run.1.set_online(false);
    let add = |item: &str| Mutation::new("add", item);
    run.1.mutate(Mutation::new("rename", "todo 1").invalidates(["todos", "1"])).unwrap();
    run.1.mutate(add("shown in the todos").optimistic::<Vec<String>>(["todos"], |_| {})).unwrap();
    run.1.mutate(add("a note").invalidates("notes")).unwrap();
    run.1
        .mutate(add("todo 1, and the tags").invalidates(["todos", "1", "tags"]).invalidates("tags"))
        .unwrap();
    run.1.mutate(add("todo 2").invalidates(["todos", "2"])).unwrap();
    run.1.mutate(add("a tag").invalidates(["tags", "7"])).unwrap();
    run.1.mutate(add("another note").invalidates("notes")).unwrap();
    run.1.mutate(add("about who knows what")).unwrap();
    run.1.mutate(add("a last note").invalidates("notes")).unwrap();
    let made = run.1.queued_mutations();
    end(run);

    let mut run = version(&["add"], &store, &asked);
    // `todo 2` is about nothing of the first's, but waits for the second,
    // which is about all of them.
    assert_eq!(payloads(&asked), ["a note", "another note"]);
    let waiting = run.1.store().read(|cache| cache.waiting().to_vec());
    let left = [1, 3, 4, 5, 7, 8].map(|at| Waiting {
        key: made[at].key.clone(),
        waits_for: made[0].key.clone(),
        kind: "rename".into(),
    });
    assert_eq!(waiting, left, "each says what it waits for in the end");
    asked.lock().clear();
    accept(&run.1, "rename", &asked);
    run.0.settle();
    let left = made.iter().map(|queued| queued.payload.as_str().unwrap().to_owned());
    let left = left.filter(|payload| !["a note", "another note"].contains(&payload.as_str()));
    assert_eq!(payloads(&asked), left.collect::<Vec<_>>(), "in the order they were made");
    assert_eq!(run.1.store().read(|cache| cache.waiting().to_vec()), []);
}

#[test]
fn a_mutation_without_a_handler_is_shown_and_can_be_renamed_or_dropped() {
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let run = version(&["rename"], &store, &asked);
    run.1.set_online(false);
    for item in ["eggs", "bread"] {
        run.1.mutate(Mutation::new("rename", item)).unwrap();
    }
    let [eggs, bread] = &run.1.queued_mutations()[..] else { panic!("two were made") };
    let (eggs, bread) = (eggs.clone(), bread.clone());
    end(run);

    let mut run = version(&["retitle"], &store, &asked);
    let client = run.1.clone();
    assert_eq!(client.unhandled_mutations(), [eggs.clone(), bread.clone()]);
    assert_eq!((status(&client).queued, status(&client).unhandled), (2, 2));
    // To another kind that has none, and on to one that has.
    for kind in ["rename it", "retitle"] {
        assert!(client.rename_mutation(&eggs.key, kind, "two eggs".into()), "{kind}");
        assert_eq!(client.queued_mutations()[0].kind, kind, "in its place");
    }
    assert!(!client.rename_mutation(&eggs.key, "retitle", "again".into()), "it has a handler");
    run.0.settle();
    assert_eq!(*asked.lock(), [("retitle".into(), "two eggs".into(), eggs.key.clone())]);
    assert!(!client.rename_mutation(&eggs.key, "retitle", "again".into()), "it was sent");
    assert_eq!((status(&client).queued, status(&client).unhandled), (1, 1));
    assert!(client.discard(&bread.key));
    assert_eq!((status(&client).queued, status(&client).unhandled), (0, 0));
    drop(client);
    end(run);

    let run = version(&["rename", "retitle"], &store, &asked);
    assert_eq!((run.1.queued_mutations(), asked.lock().len()), (vec![], 1), "for good");
}

#[test]
fn a_mutation_without_a_handler_expires_and_what_waited_for_it_is_sent() {
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let process = rustnative_data::mutation::Process::another();
    let client = client()
        .in_process(Arc::clone(&process))
        .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    accept(&client, "add", &asked);
    client.set_owner(Owner::SignedOut);
    client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
    client.mutate(Mutation::new("rename", "eggs")).unwrap();
    process.set_clock_ahead(3600);
    client.mutate(Mutation::new("add", "an hour later")).unwrap();
    app.settle();
    process.set_clock_ahead(24 * 3600 + 60);
    app.advance(Duration::from_secs(31));
    assert_eq!(payloads(&asked), ["an hour later"]);
    assert_eq!((status(&client).dropped, status(&client).unhandled), (1, 0));
    assert!(!stored(&store).contains("eggs"));
}

#[test]
fn a_window_with_the_handler_sends_what_one_without_it_made() {
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let [first, second] = [client(), QueryClient::new()]
        .map(|client| client.with_offline_queue(store.clone(), ConflictPolicy::ServerWins));
    for client in [&first, &second] {
        accept(client, "add", &asked);
        client.set_owner(Owner::SignedOut);
        client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
    }
    first.mutate(Mutation::new("rename", "eggs")).unwrap();
    first.mutate(Mutation::new("add", "after the eggs")).unwrap();
    app.settle();
    assert_eq!(payloads(&asked), [""; 0]);
    accept(&second, "rename", &asked);
    app.advance(Duration::from_secs(31));
    app.advance(Duration::from_secs(31));
    assert_eq!(payloads(&asked), ["eggs", "after the eggs"]);
    assert_eq!((first.queued_mutations(), second.queued_mutations()), (vec![], vec![]));
}

#[test]
fn a_window_that_gets_a_handler_late_waits_for_the_one_that_sends_the_earlier() {
    // Both were left by an earlier run: neither window made them.
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let start = || {
        let client =
            QueryClient::new().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
        client.set_owner(Owner::SignedOut);
        client
    };
    let before = start();
    before.mutate(Mutation::new("rename", "eggs")).unwrap();
    before.mutate(Mutation::new("add", "after the eggs")).unwrap();
    drop(before);
    let [first, second] = [start(), start()];
    for client in [&first, &second] {
        client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
    }
    // It holds the later one, which waits for the one without a handler.
    accept(&first, "add", &asked);
    app.settle();
    // The other sends that one, and is told to come again.
    let (log, tries) = (Arc::clone(&asked), Cell::new(0));
    second.register_mutation("rename", move |request| {
        let payload = request.payload.as_str().unwrap().to_owned();
        log.lock().push((request.kind, payload, request.key));
        tries.set(tries.get() + 1);
        let answer =
            if tries.get() == 1 { Err(MutationError::NotYet("busy".into())) } else { Ok(()) };
        async { answer }
    });
    app.settle();
    accept(&first, "rename", &asked);
    app.settle();
    assert_eq!(payloads(&asked), ["eggs"], "the later one waits still");
    app.advance(Duration::from_secs(61));
    app.advance(Duration::from_secs(11));
    assert_eq!(payloads(&asked), ["eggs", "eggs", "after the eggs"]);
}

#[test]
fn a_window_with_nothing_to_do_finds_what_another_cannot_send() {
    // It has the handler all along, and nothing that makes it look.
    let (store, asked) = (Arc::new(MemoryStateStore::new()), Asked::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let [first, second] = [client(), QueryClient::new()]
        .map(|client| client.with_offline_queue(store.clone(), ConflictPolicy::ServerWins));
    accept(&second, "rename", &asked);
    for client in [&first, &second] {
        client.set_owner(Owner::SignedOut);
        client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
    }
    first.mutate(Mutation::new("rename", "eggs")).unwrap();
    app.settle();
    assert_eq!(payloads(&asked), [""; 0]);
    app.advance(Duration::from_secs(10 * 60));
    assert_eq!(payloads(&asked), ["eggs"]);
}

/// Two windows' clients on one store, for the same person.
fn two_clients(
    store: &Arc<MemoryStateStore>,
    log: &Arc<Mutex<Vec<String>>>,
) -> (Harness, [QueryClient; 2]) {
    let app = Harness::new(&["a"], &["milk"]);
    let clients = [client(), QueryClient::new()]
        .map(|client| client.with_offline_queue(store.clone(), ConflictPolicy::ServerWins));
    for client in &clients {
        let log = Arc::clone(log);
        client.register_mutation("add", move |request| {
            log.lock().push(request.payload.as_str().unwrap().to_owned());
            async { Ok(()) }
        });
        client.bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
        client.set_owner(Owner::Principal("ada".into()));
        client.set_online(false);
    }
    (app, clients)
}

#[test]
fn two_clients_on_one_store_keep_each_others_mutations_and_send_each_once() {
    // U46 review H2: each wrote its own list over the other's.
    let store = Arc::new(MemoryStateStore::new());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let (mut app, [one, two]) = two_clients(&store, &sent);
    for (client, item) in [(&one, "1a"), (&two, "2a"), (&one, "1b"), (&two, "2b")] {
        client.mutate(Mutation::new("add", item)).unwrap();
    }
    let text = stored(&store);
    let places = ["1a", "2a", "1b", "2b"].map(|item| text.find(&format!("\"{item}\"")));
    assert!(places.iter().all(Option::is_some) && places.is_sorted(), "{text}");
    assert_eq!((one.queued_mutations().len(), two.queued_mutations().len()), (2, 2));

    one.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["1a", "1b"], "only what it made");
    let text = stored(&store);
    assert!(
        text.contains("\"2a\"") && text.contains("\"2b\"") && !text.contains("\"1a\""),
        "{text}"
    );
    two.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["1a", "1b", "2a", "2b"]);
    assert!(!stored(&store).contains("\"add\""));
}

#[test]
fn a_restart_in_a_test_ends_what_was_held_and_the_next_clients_share_theirs() {
    // U46: a harness restarts an application without ending the process, and
    // the killed one's client, which is never dropped, kept its mutations.
    let store = Arc::new(MemoryStateStore::new());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let (killed, clients) = two_clients(&store, &sent);
    clients[0].mutate(Mutation::new("add", "left")).unwrap();
    std::mem::forget((killed, clients));

    rustnative_core::persistence::begin_another_process();
    let (mut app, [one, two]) = two_clients(&store, &sent);
    let queued = || (one.queued_mutations().len(), two.queued_mutations().len());
    assert_eq!(queued(), (1, 0), "the first to look has it, and the other sees that");
    two.mutate(Mutation::new("add", "mine")).unwrap();
    assert_eq!(queued(), (1, 1));
    one.set_online(true);
    two.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["left", "mine"]);
}

#[test]
fn a_client_takes_over_what_a_closed_one_left() {
    // H2: what a closed window queued is not stranded until the next start.
    let store = Arc::new(MemoryStateStore::new());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let (mut app, [one, two]) = two_clients(&store, &sent);
    two.mutate(Mutation::new("add", "left")).unwrap();
    drop(two);
    one.mutate(Mutation::new("add", "mine")).unwrap();
    one.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["left", "mine"]);
}

#[test]
fn another_person_signing_in_sees_and_keeps_nothing_of_the_one_before() {
    // U46 review H3, M2: a fetch and a mutation in flight and one queued,
    // all of Alice's, when Bob signs in.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["alice's milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::Principal("alice".into()));
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    let gate = Mutex::new(Some(gate));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        log.lock().push((request.payload, request.owner));
        let gate = gate.lock().take();
        async move {
            if let Some(gate) = gate {
                gate.await.ok();
                return Err(MutationError::NotYet("busy".into()));
            }
            Ok(())
        }
    });
    client
        .mutate(
            Mutation::new("add", "alice's eggs")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("alice's eggs".into())),
        )
        .unwrap();
    client.mutate(Mutation::new("add", "alice's bread")).unwrap();
    app.settle();
    assert_eq!((status(&client).pending, status(&client).queued), (1, 1));
    // The fetch asks, and has not settled yet.
    client.invalidate("todos");
    app.tree.pump_tasks();

    SERVER.with(|server| *server.borrow_mut() = vec!["bob's tea".to_owned()]);
    client.set_owner(Owner::Principal("bob".into()));
    assert!(!stored(&store).contains("alice"), "gone from the store at once");
    assert_eq!(client.data::<Vec<String>>(&QueryKey::from(["todos"])), None);
    assert_eq!((status(&client).pending, status(&client).queued), (0, 0));
    assert_eq!(status(&client).dropped, 0, "nor is Bob told of them (N6)");
    app.tree.pump_tasks();
    assert!(!app.states()[0].contains("alice"), "{:?}", app.states());

    open.send(()).ok();
    client.mutate(Mutation::new("add", "bob's cake")).unwrap();
    app.settle();
    app.advance(Duration::from_secs(60 * 60));
    assert_eq!(app.states(), ["ok: bob's tea"], "fetched again, for Bob");
    let sent = sent.lock().clone();
    assert_eq!(sent.len(), 2, "Alice's is not sent again: {sent:?}");
    assert_eq!(sent[1], (serde_json::json!("bob's cake"), Some("bob".to_owned())));
    assert!(!stored(&store).contains("alice"));
}

#[test]
fn a_fetch_does_not_hide_an_optimistic_update_that_is_still_on_its_way() {
    // U46 review M5: a fetch that asked after the update and before the
    // server had it took the update off the screen.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    let gate = Mutex::new(Some(gate));
    client.register_mutation("add", move |_| {
        let gate = gate.lock().take().unwrap();
        async move {
            gate.await.unwrap();
            Ok(())
        }
    });
    client
        .mutate(
            Mutation::new("add", "eggs")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("eggs".into())),
        )
        .unwrap();
    client.invalidate("todos");
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs"]);
    let fetches = client.fetch_count();
    app.settle();
    assert_eq!(client.fetch_count(), fetches, "nor is it asked for again and again");

    SERVER.with(|server| server.borrow_mut().extend(["eggs".into(), "bread".into()]));
    open.send(()).unwrap();
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs,bread"], "settled: the server's own");
}

#[test]
fn a_mutation_that_expires_in_the_queue_is_rolled_back() {
    // M4, the same shape: it was dropped, and its update stayed on screen.
    // Its expiry is brought forward in the store, as time here is real.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client
        .mutate(
            Mutation::new("add", "eggs")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("eggs".into())),
        )
        .unwrap();
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs"]);
    let mut queue: serde_json::Value = serde_json::from_str(&stored(&store)).unwrap();
    queue["mutations"][0]["expires"] = 1.into();
    let queue = serde_json::to_vec(&queue).unwrap();
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &queue).unwrap();
    client.set_online(true);
    app.settle();
    assert_eq!((status(&client).dropped, app.states()), (1, vec!["ok: milk".to_owned()]));
}

#[test]
fn a_store_that_cannot_be_written_is_tried_again_without_another_change() {
    // U46 review L10: what a locked store refused waited for the next change.
    let memory = MemoryStateStore::new();
    let mut app = Harness::new(&["a"], &["milk"]);
    let flaky = Arc::new(FlakyStore { inner: memory.clone(), failures: AtomicU32::new(2) });
    let client = client().with_offline_queue(flaky, ConflictPolicy::ServerWins);
    client.set_online(false);
    client.mutate(Mutation::new("add", "while-locked")).unwrap();
    app.settle();
    assert!(status(&client).unsaved);
    app.advance(Duration::from_secs(5));
    assert!(!status(&client).unsaved);
    assert!(stored(&memory).contains("while-locked"));
}

#[test]
fn a_stored_entry_that_does_not_decode_does_not_cost_the_others() {
    // U46 review L9: one strange entry set the whole queue aside.
    let memory = MemoryStateStore::new();
    let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
    let queue = br#"{"version":2,"mutations":[
        {"kind":"strange","expires":4102444800000},
        {"kind":"strange"},
        {"kind":"add","payload":"eggs","invalidates":[],"key":"decodes","owner":"SignedOut","expires":4102444800000}]}"#;
    memory.save(key, queue).unwrap();
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
    let sent = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&sent);
    client.register_mutation("add", move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    });
    client.set_owner(Owner::SignedOut);
    app.settle();
    assert_eq!((sent.load(Ordering::SeqCst), status(&client).dropped), (1, 1));
    assert_eq!(memory.quarantined(key), None);
    assert_eq!(stored(&memory).matches("strange").count(), 1, "kept until it expires");
}

#[test]
fn the_offline_queue_of_a_build_without_keys_is_dropped_unsent() {
    // U46 review L14: tests/fixtures/offline-queue/v1-without-keys.json has
    // the fields the first queue had, before keys, owners, and expiry.
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let queue = std::fs::read(fixtures.join("offline-queue/v1-without-keys.json")).unwrap();
    let memory = MemoryStateStore::new();
    memory.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &queue).unwrap();
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(Arc::new(memory.clone()), ConflictPolicy::ServerWins);
    assert_eq!(stored(&memory).matches("\"kind\"").count(), 2);
    client.set_owner(Owner::SignedOut);
    app.settle();
    assert_eq!((status(&client).dropped, client.queued_mutations()), (2, vec![]));
    let set_aside = memory.quarantined(rustnative_data::mutation::OFFLINE_QUEUE_KEY);
    assert_eq!(set_aside, None, "it still decodes");
}

// ---------------------------------------------------------------------
// Fetches that panic, or change their own query (U46 review L2, L3)
// ---------------------------------------------------------------------

thread_local! {
    /// What `Local`'s next fetch does before it answers.
    static DURING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

struct Local;
impl Component for Local {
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
        Node::label("local", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let query = Query::local(["local"], || async {
            if let Some(during) = DURING.with(|during| during.borrow_mut().take()) {
                during();
            }
            Ok::<_, QueryError>(SERVER.with(|server| server.borrow().len()))
        });
        let state = client().use_query(context, query);
        Node::label("local", format!("{:?}", state.data()))
    }
}

/// A mounted `Local` whose first fetch does `during`.
fn local(during: impl FnOnce() + 'static) -> Harness {
    CLIENT.with(|client| *client.borrow_mut() = Some(QueryClient::new()));
    SERVER.with(|server| *server.borrow_mut() = vec![String::new()]);
    DURING.with(|slot| *slot.borrow_mut() = Some(Box::new(during)));
    let executor = ManualExecutor::new();
    let tree = ComponentTree::with_scheduler(
        Local,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    let mut app = Harness { executor, tree };
    app.settle();
    app
}

#[test]
fn a_query_that_panicked_can_be_fetched_again() {
    // L2 (the review's probe): the key counted as being fetched for good.
    let mut app = local(|| panic!("the fetch panics"));
    assert_eq!(app.states(), ["None"]);
    client().invalidate("local");
    app.settle();
    assert_eq!((client().fetch_count(), app.states()), (2, vec!["Some(1)".to_owned()]));
}

#[test]
fn a_query_whose_panic_panics_can_be_fetched_again() {
    let mut app = local(|| std::panic::panic_any(Bomb));
    assert_eq!(app.states(), ["None"]);
    client().invalidate("local");
    app.settle();
    assert_eq!((client().fetch_count(), app.states()), (2, vec!["Some(1)".to_owned()]));
}

#[test]
fn a_fetch_that_invalidates_its_own_query_ends() {
    // L3: it counted as a change made since the fetch began, so the query
    // was fetched again, and again.
    let mut app = local(|| {
        client().invalidate("local");
        client().set_data(&QueryKey::from(["local"]), 0_usize);
    });
    app.settle();
    assert_eq!((client().fetch_count(), app.states()), (1, vec!["Some(1)".to_owned()]));
}

#[test]
fn a_page_asked_for_before_an_invalidation_is_loaded_after_it() {
    // U46 review M6: the page was dropped with the list it was for, and
    // nobody asked for it again.
    let mut app = feed();
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    GATE.with(|slot| *slot.borrow_mut() = Some(gate));
    let key = QueryKey::from(["feed"]);
    client().fetch_next_page(&key);
    app.settle();
    client().set_data(&key, Pages { items: vec![0_u32, 1, 2], next: Some(3_u32), pages: 1 });
    client().invalidate("feed");
    open.send(()).unwrap();
    app.settle();
    assert_eq!(app.states(), ["[0, 1, 2, 3, 4, 5] more=true"]);
}

// ---------------------------------------------------------------------
// A client and the trees that use it (U46 review M4; re-review N2-N4)
// ---------------------------------------------------------------------

/// A window of the application on `executor`, not settled.
fn window(executor: &ManualExecutor) -> Harness {
    let tree = ComponentTree::with_scheduler(
        Root,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    Harness { executor: executor.clone(), tree }
}

fn background() -> Background {
    BACKGROUND.with(|slot| slot.borrow().clone().unwrap())
}

type Gate = tokio::sync::oneshot::Sender<()>;

/// Counts the "add" mutations sent; the first is answered once the gate
/// opens.
fn gated(client: &QueryClient) -> (Arc<AtomicU32>, Gate) {
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    let (gate, sent) = (Mutex::new(Some(gate)), Arc::new(AtomicU32::new(0)));
    let count = Arc::clone(&sent);
    client.register_mutation("add", move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        let gate = gate.lock().take();
        async move {
            if let Some(gate) = gate {
                gate.await.ok();
            }
            Ok(())
        }
    });
    (sent, open)
}

fn eggs() -> Mutation {
    Mutation::new("add", "eggs").optimistic::<Vec<String>>(["todos"], |items| {
        items.push("eggs".into());
    })
}

fn todos() -> Option<Vec<String>> {
    client().data::<Vec<String>>(&QueryKey::from(["todos"])).map(|items| (*items).clone())
}

/// Sets the first stored mutation's `field`, as time in the store is real.
fn rewrite(store: &MemoryStateStore, field: &str, value: serde_json::Value) {
    let mut queue: serde_json::Value = serde_json::from_str(&stored(store)).unwrap();
    queue["mutations"][0][field] = value;
    let queue = serde_json::to_vec(&queue).unwrap();
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &queue).unwrap();
}

/// `seconds` after the first stored mutation was made, by the client's own
/// clock: as an end of a claim is stored.
fn millis_after_made(store: &MemoryStateStore, seconds: u64) -> u64 {
    let queue: serde_json::Value = serde_json::from_str(&stored(store)).unwrap();
    let lifetime = rustnative_data::mutation::QUEUE_LIFETIME.as_secs() * 1000;
    queue["mutations"][0]["expires"].as_u64().unwrap() - lifetime + seconds * 1000
}

#[test]
fn a_client_that_outlives_its_first_tree_fetches_and_sends_in_the_next() {
    // N3 (the review's probe) and U35's re-review 3: the client kept to the
    // first tree it was used in, so what that tree had been fetching counted
    // as in flight for good, and mutations were lost.
    drop(Harness::new(&["a"], &["milk"]));
    CLIENT.with(|slot| *slot.borrow_mut() = Some(QueryClient::new()));
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (sent, open) = gated(&client);
    drop(open); // answered at once
    let first = window(&ManualExecutor::new());
    assert_eq!((first.states(), client.fetch_count()), (vec!["loading".to_owned()], 1));
    client.mutate(eggs()).unwrap();
    drop(first); // in the middle of both
    client.mutate(Mutation::new("add", "bread")).unwrap();
    assert_eq!((status(&client).pending, status(&client).queued), (0, 2), "kept meanwhile");

    // The components have the same ids as in the first tree, and the clock
    // of its executor starts again.
    let mut second = window(&ManualExecutor::new());
    second.settle();
    assert_eq!(second.states(), ["ok: milk"]);
    assert_eq!((status(&client).pending, client.queued_mutations()), (0, vec![]));
    assert_eq!(sent.load(Ordering::SeqCst), 2, "both are sent");
    drop(second);

    // And back once more, when the result is stale.
    SERVER.with(|server| server.borrow_mut().push("tea".into()));
    client.invalidate("todos");
    let mut third = window(&ManualExecutor::new());
    third.settle();
    assert_eq!(third.states(), ["ok: milk,tea"]);
}

#[test]
fn a_tree_that_has_ended_holds_nothing_up() {
    // N2: work given to a tree that had ended was recorded as running, and
    // nothing was left to clear it.
    let app = Harness::new(&[], &["milk"]);
    let ended = background();
    drop(app);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (sent, open) = gated(&client);
    drop(open);
    client.bind(ended.clone());
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    client.prefetch(&ended, &todos_query());
    client.window_focused();
    assert_eq!((status(&client).pending, client.fetch_count()), (0, 0));

    SHOW.with(|show| *show.borrow_mut() = vec!["a"]);
    let mut app = window(&ManualExecutor::new());
    app.settle();
    assert_eq!((app.states(), sent.load(Ordering::SeqCst)), (vec!["ok: milk".to_owned()], 1));
    assert_eq!(client.queued_mutations(), []);
}

#[test]
fn what_a_tree_ran_moves_to_the_other_one_in_one_step() {
    // Two windows with one client, either of which ends first: with the
    // mutation being sent, which must not be sent twice for it, and with a
    // fetch that the other window still observes.
    for ends_first in [0, 1] {
        let one = Harness::new(&["a"], &["milk"]);
        let executor = one.executor.clone();
        let mut windows = [one, window(&executor)].map(Some);
        for window in windows.iter_mut().flatten() {
            window.settle();
        }
        let client = client();
        client.set_owner(Owner::SignedOut);
        let (sent, open) = gated(&client);
        client.mutate(Mutation::new("add", "eggs")).unwrap();
        windows.iter_mut().flatten().for_each(Harness::settle);
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        SERVER.with(|server| server.borrow_mut().push("eggs".into()));
        client.invalidate("todos"); // asked for, not answered

        drop(windows[ends_first].take());
        assert_eq!(status(&client).pending, 1, "it goes on");
        let left = windows[1 - ends_first].as_mut().unwrap();
        left.settle();
        assert_eq!(left.states(), ["ok: milk,eggs"]);
        assert_eq!(sent.load(Ordering::SeqCst), 1, "window {ends_first} ended first");
        open.send(()).unwrap();
        left.settle();
        assert_eq!((status(&client).pending, client.queued_mutations()), (0, vec![]));
        assert_eq!(sent.load(Ordering::SeqCst), 1, "once");

        // The timers moved too: unobserved, the result is still collected.
        left.show(&[]);
        assert!(client.contains(&QueryKey::from(["todos"])));
        left.advance(Duration::from_secs(60));
        assert!(!client.contains(&QueryKey::from(["todos"])));
    }
}

#[test]
fn polling_a_query_ends_with_its_tree_and_goes_on_in_the_next() {
    // A loop around a delay is its tree's: left behind, it would wait for
    // good (U35's re-review 3), and nothing would poll the query again.
    let one = Harness::new(&[], &["milk"]);
    let minute = Duration::from_secs(60);
    EVERY.set(Some(minute));
    SHOW.with(|show| *show.borrow_mut() = vec!["a"]);
    let executor = one.executor.clone();
    let mut windows = vec![window(&executor), window(&executor)];
    windows.iter_mut().for_each(Harness::settle);
    let fetches = || client().fetch_count();
    assert_eq!(fetches(), 1);
    windows[0].advance(minute);
    windows[1].settle();
    assert_eq!(fetches(), 2, "once a minute, however many windows");
    for _ in 0..2 {
        let before = fetches();
        // The newest one first.
        windows.pop();
        executor.advance(minute);
        windows.iter_mut().for_each(Harness::settle);
        let left = u64::try_from(windows.len()).unwrap();
        assert_eq!(fetches() - before, left, "{left} windows left");
    }
    let mut next = window(&executor);
    next.settle();
    let before = fetches();
    next.advance(minute);
    assert_eq!(fetches() - before, 1, "and in the next window");
}

#[test]
fn a_tree_may_end_inside_the_render_of_another() {
    let mut one = Harness::new(&["a"], &["milk"]);
    let mut other = window(&one.executor);
    other.settle();
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (sent, open) = gated(&client);
    client.bind(background()); // `other`'s: it runs what follows
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    other.settle();
    ENDING.with(|slot| *slot.borrow_mut() = Some(other));
    one.show(&["a", "b"]);
    assert!(ENDING.with(|slot| slot.borrow().is_none()), "it ended while `one` rendered");
    open.send(()).unwrap();
    one.settle();
    assert_eq!(one.states(), ["ok: milk", "ok: milk"]);
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (1, vec![]));
}

#[test]
fn when_a_task_of_the_last_tree_ends_the_one_before_it_the_queue_waits() {
    // The one tree is dropped by a task of the other, as that is dropped by
    // its own tree: both are gone at the end.
    let one = Harness::new(&["a"], &["milk"]);
    let mut other = window(&one.executor);
    other.settle();
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (sent, _open) = gated(&client);
    let executor = one.executor.clone();
    background().spawn_local(async move {
        let _one = one;
        std::future::pending::<()>().await;
    });
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    other.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    drop(other);
    assert_eq!((status(&client).pending, client.queued_mutations().len()), (0, 1));

    let mut next = window(&executor);
    next.settle();
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (2, vec![]));
}

/// A window on an executor of its own.
fn window_of_a_host() -> (Arc<HostExecutor>, ComponentTree) {
    let host = Arc::new(HostExecutor::new(Arc::new(ManualClock::new())));
    let wake = HostWake::new(|| {}, || Resumed::Queued);
    let scheduler = Scheduler::with_host(Arc::clone(&host) as Arc<dyn Executor>, wake);
    let tree =
        ComponentTree::with_scheduler(Root, Services::default(), Theme::default(), scheduler);
    (host, tree)
}

#[test]
fn a_fetch_whose_executor_ends_is_made_again_not_failed() {
    let stays = Harness::new(&[], &["milk"]);
    SHOW.with(|show| *show.borrow_mut() = vec!["a"]);
    let (host, tree) = window_of_a_host();
    host.shutdown();
    let mut ends = Harness { executor: stays.executor.clone(), tree };
    ends.settle();
    assert_eq!(ends.states(), ["loading"], "the server has not failed");
    drop(ends);
    let mut next = window(&stays.executor);
    next.settle();
    assert_eq!(next.states(), ["ok: milk"]);
}

#[test]
fn a_mutation_whose_executor_ends_is_sent_again_not_rejected() {
    // A window on an executor of its own ends with the request unfinished.
    // Whether that ends the wait for it at once or leaves it to the send
    // limit, it says nothing about the mutation.
    let mut stays = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let (sent, _open) = gated(&client);
    let (host, mut ends) = window_of_a_host();
    client.bind(background());
    client.mutate(eggs()).unwrap();
    ends.pump_tasks(); // sent, and not answered
    assert_eq!((sent.load(Ordering::SeqCst), status(&client).pending), (1, 1));
    host.shutdown();
    drop(ends);
    stays.advance(Duration::from_secs(120));
    stays.advance(Duration::from_secs(5));
    assert_eq!((status(&client).rejected, client.queued_mutations()), (0, vec![]));
    assert_eq!(sent.load(Ordering::SeqCst), 2);
}

/// An executor of the application's that has no room.
struct Full(ManualExecutor);

impl Executor for Full {
    fn spawn(&self, _: BoxedTask) -> Box<dyn ExecutorHandle> {
        panic!("the pool is full")
    }
    fn sleep(&self, duration: Duration) -> SleepFuture {
        self.0.sleep(duration)
    }
    fn driven_by_host(&self) -> bool {
        false
    }
    fn bind_wake(&self, _: Arc<dyn Fn() + Send + Sync>) {}
}

#[test]
fn a_fetch_the_executor_panics_on_has_failed_and_says_so() {
    // U46 re-review 2 P11: it was taken for work that was dropped, and loaded
    // for good.
    let _app = Harness::new(&[], &["milk"]);
    SHOW.with(|show| *show.borrow_mut() = vec!["a"]);
    let tree = ComponentTree::with_scheduler(
        Root,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(Full(ManualExecutor::new()))),
    );
    let mut full = Harness { executor: ManualExecutor::new(), tree };
    full.settle();
    let state = full.states().remove(0);
    assert!(state.contains("could not be started: the pool is full"), "{state}");
}

#[test]
fn a_queue_the_store_refused_is_saved_from_the_next_tree() {
    // N4: the try that was to save it again ended with its tree, and no
    // other was made.
    let memory = MemoryStateStore::new();
    let app = Harness::new(&["a"], &["milk"]);
    let flaky = Arc::new(FlakyStore { inner: memory.clone(), failures: AtomicU32::new(0) });
    let client = client().with_offline_queue(flaky.clone(), ConflictPolicy::ServerWins);
    flaky.failures.store(1, Ordering::SeqCst);
    client.mutate(Mutation::new("add", "while-locked")).unwrap();
    assert!(status(&client).unsaved);
    drop(app);
    let _next = window(&ManualExecutor::new());
    assert!(!status(&client).unsaved);
    assert!(stored(&memory).contains("while-locked"));
}

#[test]
fn a_batch_whose_tree_has_ended_is_an_error_not_a_wait() {
    // N2, the same shape: the loader waited for its batch for good.
    let app = Harness::new(&[], &[]);
    let load = |ids: Vec<u32>| async move {
        Ok::<_, QueryError>(ids.into_iter().map(|id| (id, id)).collect::<HashMap<_, _>>())
    };
    let loader = BatchLoader::new(&background(), load);
    let waiting = loader.load(1);
    drop(app);
    for asked in [waiting, loader.load(2), loader.load(3)] {
        let mut asked = std::pin::pin!(asked);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let answer = asked.as_mut().poll(&mut context);
        assert!(matches!(answer, std::task::Poll::Ready(Err(_))), "{answer:?}");
    }
}

// ---------------------------------------------------------------------
// Optimistic updates that outlive what they were made on
// ---------------------------------------------------------------------

#[test]
fn an_update_is_made_again_on_the_first_answer_after_an_eviction() {
    // N1: the answer was dropped for being older than the update, so the
    // screen loaded for as long as the mutation waited: up to a day.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(eggs()).unwrap();
    app.show(&[]);
    app.advance(Duration::from_secs(60));
    assert_eq!(todos(), None, "collected, with the mutation on its way");
    app.show(&["a"]);
    assert_eq!(app.states(), ["ok: milk,eggs"]);

    // It is still the mutation's to roll back.
    client.register_mutation("add", |_| async { Err(MutationError::Rejected("no".into())) });
    client.set_online(true);
    app.settle();
    assert_eq!(app.states(), ["ok: milk"]);
}

#[test]
fn an_update_made_while_the_query_loads_is_shown_with_its_answer() {
    // N1, the same shape: there was nothing to update yet.
    let mut app = Harness::new(&[], &["milk"]);
    let client = client();
    client.set_online(false);
    SHOW.with(|show| *show.borrow_mut() = vec!["a"]);
    app.tree.render().unwrap();
    assert_eq!(app.states(), ["loading"]);
    client.mutate(eggs()).unwrap();
    app.settle();
    assert_eq!(app.states(), ["ok: milk,eggs"]);
}

#[test]
fn rolling_back_the_first_of_two_updates_takes_it_out_of_the_second() {
    // N12: the second one's rollback put the first one's rejected change
    // back. The query cannot be fetched again here, which would hide it.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    client.register_mutation("add", |request| async move {
        if request.payload == "poison" {
            return Err(MutationError::Rejected("no".into()));
        }
        Err(MutationError::NotYet("busy".into()))
    });
    FAILURES_LEFT.with(|left| *left.borrow_mut() = u32::MAX);
    client
        .mutate(
            Mutation::new("add", "poison")
                .optimistic::<Vec<String>>(["todos"], |items| items.push("poison".into())),
        )
        .unwrap();
    client.mutate(eggs()).unwrap();
    assert_eq!(todos().unwrap(), ["milk", "poison", "eggs"]);
    app.settle();
    assert_eq!(todos().unwrap(), ["milk", "eggs"], "the second one stays");
    let key = client.queued_mutations()[0].key.clone();
    assert!(client.discard(&key));
    assert_eq!(todos().unwrap(), ["milk"]);
}

#[test]
fn an_update_follows_its_mutation_to_the_client_that_sends_it() {
    // N15: once another client had taken the mutation over, this one rolled
    // its update back, although the write went on.
    let store = Arc::new(MemoryStateStore::new());
    let app = Harness::new(&["a"], &["milk"]);
    let one = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    one.set_owner(Owner::SignedOut);
    one.set_online(false);
    one.mutate(eggs()).unwrap();
    drop(app);

    let two = QueryClient::new().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    CLIENT.with(|slot| *slot.borrow_mut() = Some(two.clone()));
    let mut app = window(&ManualExecutor::new());
    let (sent, open) = gated(&two);
    two.set_owner(Owner::SignedOut);
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    CLIENT.with(|slot| *slot.borrow_mut() = Some(one.clone()));
    one.bind(background());
    assert_eq!(todos().unwrap(), ["milk", "eggs"], "still on its way");
    assert_eq!(one.queued_mutations(), [], "but not this one's to send");

    open.send(()).unwrap();
    app.settle();
    assert_eq!(two.queued_mutations(), []);
    app.advance(Duration::from_secs(10));
    // Its own data is from before the write: it is to ask for it again.
    assert_eq!(todos().unwrap(), ["milk"], "and seen to have ended");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[test]
fn an_offline_mutation_that_expires_is_rolled_back_when_it_does() {
    // N14: expiry was looked at only before sending.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(eggs()).unwrap();
    rewrite(&store, "expires", 1.into());
    app.advance(Duration::from_secs(24 * 60 * 60));
    assert_eq!((status(&client).dropped, app.states()), (1, vec!["ok: milk".to_owned()]));
    assert!(!stored(&store).contains("eggs"));
}

// ---------------------------------------------------------------------
// A queue that is held up, and one that is lost
// ---------------------------------------------------------------------

#[test]
fn a_mutation_without_an_answer_is_given_up_after_the_send_limit_and_sent_again() {
    // N5: a handler that never answered stopped the queue for good, and the
    // mutation it had was not even listed.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_send_limit(Duration::from_secs(20));
    client.set_owner(Owner::SignedOut);
    let (sent, _open) = gated(&client);
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    app.settle();
    assert_eq!((status(&client).pending, status(&client).queued), (1, 0));
    assert_eq!(client.queued_mutations().len(), 1, "listed while it is sent");
    app.advance(Duration::from_secs(20));
    let held_up = client.store().read(|cache| cache.held_up().cloned()).unwrap();
    assert_eq!(held_up.key, client.queued_mutations()[0].key);
    assert!(held_up.attempts == 1 && held_up.error.contains("no answer"), "{held_up:?}");
    app.advance(Duration::from_secs(5));
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (2, vec![]));
    assert_eq!(client.store().read(|cache| cache.held_up().cloned()), None);
}

#[test]
fn a_mutation_that_holds_the_queue_up_is_seen_and_can_be_discarded() {
    // N5: nothing overtakes it, and the person can give it up, whether it
    // waits to be sent again or is being sent.
    for answers in [true, false] {
        let mut app = Harness::new(&["a"], &["milk"]);
        let client = client();
        client.set_owner(Owner::SignedOut);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&sent);
        client.register_mutation("add", move |request| {
            let item = request.payload.as_str().unwrap().to_owned();
            log.lock().push(item.clone());
            async move {
                match item.as_str() {
                    "eggs" if answers => Err(MutationError::NotYet("out of eggs".into())),
                    "eggs" => std::future::pending().await,
                    _ => Ok(()),
                }
            }
        });
        client.mutate(eggs()).unwrap();
        client.mutate(Mutation::new("add", "bread")).unwrap();
        app.settle();
        app.advance(Duration::from_secs(5));
        let error = client.store().read(|cache| cache.held_up().map(|held| held.error.clone()));
        assert_eq!(error.as_deref(), answers.then_some("out of eggs"));
        assert!(!sent.lock().contains(&"bread".to_owned()), "the next one waits");

        let key = client.queued_mutations()[0].key.clone();
        assert!(client.discard(&key));
        app.settle();
        assert_eq!(sent.lock().last().unwrap(), "bread");
        assert_eq!(
            (app.states(), client.queued_mutations()),
            (vec!["ok: milk".to_owned()], vec![])
        );
        assert_eq!(client.store().read(|cache| cache.held_up().cloned()), None);
        assert!(!client.discard(&key), "it is not there any more");
    }
}

#[test]
fn mutations_made_before_the_queue_has_a_store_are_stored() {
    // N13: the store's queue replaced them.
    let store = Arc::new(MemoryStateStore::new());
    let app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_online(false);
    client.mutate(Mutation::new("add", "early")).unwrap();
    let client = client.with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    assert!(stored(&store).contains("early"));
    assert_eq!(client.queued_mutations().len(), 1);
    drop(app);
}

#[test]
fn a_client_that_is_dropped_tries_once_more_to_store_its_queue() {
    // N16
    let memory = MemoryStateStore::new();
    let flaky = Arc::new(FlakyStore { inner: memory.clone(), failures: AtomicU32::new(2) });
    let client = QueryClient::new().with_offline_queue(flaky, ConflictPolicy::ServerWins);
    client.mutate(Mutation::new("add", "last words")).unwrap();
    assert!(status(&client).unsaved && !stored(&memory).contains("last words"));
    drop(client);
    assert!(stored(&memory).contains("last words"));
}

#[test]
fn a_client_that_found_the_server_unreachable_tries_again_by_itself() {
    // N7: it waited for the application to say that the network was back,
    // which nobody does when it was never gone.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&sent);
    client.register_mutation("add", move |_| {
        let reached = count.fetch_add(1, Ordering::SeqCst) > 0;
        async move {
            if reached { Ok(()) } else { Err(MutationError::Unreachable("no route".into())) }
        }
    });
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    app.settle();
    assert!(!client.is_online() && sent.load(Ordering::SeqCst) == 1);

    // Told so, it waits to be told otherwise.
    client.set_online(false);
    app.advance(Duration::from_secs(60 * 60));
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    client.set_online(true);
    app.settle();
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (2, vec![]));

    sent.store(0, Ordering::SeqCst);
    client.mutate(Mutation::new("add", "bread")).unwrap();
    app.settle();
    assert!(!client.is_online());
    app.advance(Duration::from_secs(5));
    assert!(client.is_online(), "it was reached");
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (2, vec![]));
}

/// A transport that never gets through.
struct Unplugged;
#[async_trait::async_trait]
impl HttpService for Unplugged {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Err(ServiceError::new("no route to host"))
    }
}

/// A server that knows no token.
struct Locked;
#[async_trait::async_trait]
impl HttpService for Locked {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(401, Vec::new(), Vec::new()))
    }
}

#[test]
fn a_failed_write_says_whether_the_network_time_or_nothing_will_help() {
    // N7: all of these were `Unreachable`.
    let write = |http: HttpClient| {
        let write = async move { ADD.write(&http, &[], Some(&"eggs".into())).await };
        let mut write = std::pin::pin!(write);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match write.as_mut().poll(&mut context) {
            std::task::Poll::Ready(outcome) => outcome.unwrap_err(),
            std::task::Poll::Pending => panic!("nothing here waits"),
        }
    };
    let token = || {
        BearerAuth::new("old", || Box::pin(async { Err(ServiceError::new("the sign-in is down")) }))
    };
    let api = "https://api.example.com";
    let error = write(HttpClient::new(Arc::new(Unplugged), api).with(token()));
    assert!(matches!(error, MutationError::Unreachable(_)), "{error:?}");
    let error = write(HttpClient::new(Arc::new(Locked), api).with(token()));
    assert!(matches!(error, MutationError::NotYet(_)), "{error:?}");
    for base in ["http://api.example.com", "api.example.com", "", "/api"] {
        let error = write(HttpClient::new(Arc::new(Locked), base).with(token()));
        assert!(matches!(error, MutationError::NotSent(_)), "{base:?}: {error:?}");
    }
}

#[test]
fn a_write_the_client_is_not_set_up_to_send_waits_in_sight_for_one_that_is() {
    // U51: it was `Rejected`, so a mistake in the base URL lost the queue.
    for base in ["http://api.example.com", "", "/api"] {
        let mut app = Harness::new(&["a"], &["milk"]);
        let asked = Carried::default();
        let token = BearerAuth::new("old", || {
            Box::pin(async { Err(ServiceError::new("the sign-in is down")) })
        });
        let http = HttpClient::new(Backend::start().0, base).with(token).with(asked.clone());
        let client = client();
        client.register_mutation("go", move |_| {
            let http = http.clone();
            async move { Endpoint::<(), ()>::post("x").write(&http, &[], None).await }
        });
        client.set_owner(Owner::SignedOut);
        client.mutate(Mutation::new("go", 1)).unwrap();
        client.mutate(Mutation::new("go", 2)).unwrap();
        // At the usual pace, and not in silence.
        for (seconds, attempts) in [(0, 1), (4, 1), (1, 2), (9, 2), (1, 3)] {
            app.advance(Duration::from_secs(seconds));
            let held = held_up(&client).unwrap();
            assert_eq!(held.attempts, attempts, "{base:?}");
            assert!(held.error.contains("the access token"), "{base:?}: {held:?}");
        }
        assert!(asked.0.lock().is_empty(), "{base:?}: something was sent");
        assert_eq!((status(&client).rejected, client.queued_mutations().len()), (0, 2), "{base:?}");

        // The application is put right.
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sent);
        client.register_mutation("go", move |request| {
            seen.lock().push(request.payload);
            async { Ok(()) }
        });
        app.advance(Duration::from_secs(20));
        assert_eq!(*sent.lock(), [1, 2], "{base:?}");
        assert_eq!((held_up(&client), client.queued_mutations()), (None, vec![]), "{base:?}");
    }
}

/// Answers every request the same.
struct Scripted(u16, Vec<(&'static str, &'static str)>, &'static str);
#[async_trait::async_trait]
impl HttpService for Scripted {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let headers = self.1.iter().map(|(name, value)| ((*name).into(), (*value).into()));
        Ok(HttpResponse::new(self.0, headers.collect(), self.2.into()))
    }
}

#[test]
fn what_a_repeated_write_came_to_is_read_from_its_first_status_alone() {
    // U47 re-review 2 S1: every `409` with `duplicate:` was success.
    const DUPLICATE: &str = r#"{"error":"duplicate: this write has already run"}"#;
    let write = |status, headers: &[(&'static str, &'static str)], body| {
        let service = Scripted(status, headers.to_vec(), body);
        let http = HttpClient::new(Arc::new(service), "https://api.example.com");
        let write = async move { ADD.write(&http, &[], Some(&"eggs".into())).await };
        let mut write = std::pin::pin!(write);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match write.as_mut().poll(&mut context) {
            std::task::Poll::Ready(Ok(())) => "sent".to_owned(),
            std::task::Poll::Ready(Err(MutationError::Rejected(_))) => "rejected".to_owned(),
            std::task::Poll::Ready(Err(MutationError::NotYet(_))) => "not yet".to_owned(),
            std::task::Poll::Ready(Err(MutationError::OutcomeUnknown(_))) => "unknown".to_owned(),
            std::task::Poll::Ready(Err(MutationError::Conflict { server })) => {
                format!("{server:?}")
            }
            other => panic!("{other:?}"),
        }
    };
    let ran = ("x-rn-replayed", "1");
    // The first answer was not kept.
    for (first, outcome) in [
        ("200", "sent"),
        ("204", "sent"),
        ("303", "sent"),
        ("401", "rejected"),
        ("422", "rejected"),
        ("429", "rejected"),
        ("500", "unknown"),
        ("503", "unknown"),
        ("interrupted", "unknown"),
        ("", "unknown"),
        ("100", "unknown"),
        ("2000", "unknown"),
    ] {
        let headers = [ran, ("X-RN-First-Status", first)];
        assert_eq!(write(409, &headers, DUPLICATE), outcome, "first status {first:?}");
    }
    assert_eq!(write(409, &[ran], DUPLICATE), "unknown", "an older server");
    // A conflict: with the version it was refused for, without one, and with
    // one that is `null`.
    let conflict = [ran, ("x-rn-first-status", "409")];
    assert_eq!(write(409, &conflict, "7"), "Some(Number(7))");
    assert_eq!(write(409, &conflict, ""), "None");
    assert_eq!(write(409, &conflict, "null"), "Some(Null)");
    // The first answer was kept. The same key only gets it again.
    assert_eq!(write(200, &[ran], ""), "sent");
    assert_eq!(write(303, &[ran], ""), "sent");
    assert_eq!(write(422, &[ran], ""), "rejected");
    assert_eq!(write(429, &[ran], ""), "rejected");
    // Whatever the answer's own status, the first one decides.
    assert_eq!(write(503, &[ran, ("x-rn-first-status", "200")], ""), "sent");
    assert_eq!(write(200, &[ran, ("x-rn-first-status", "500")], ""), "unknown");
    assert_eq!(write(200, &[ran, ("x-rn-first-status", "interrupted")], ""), "unknown");
    assert_eq!(write(422, &[ran, ("x-rn-first-status", "422")], ""), "rejected");
    // Not repeated: as before.
    assert_eq!(write(303, &[], ""), "rejected", "a proxy's, perhaps");
    assert_eq!(write(429, &[], ""), "not yet");
    assert_eq!(write(500, &[], ""), "not yet");
    assert_eq!(write(409, &[("retry-after", "5")], DUPLICATE), "not yet");
    assert_eq!(write(409, &[], "7"), "Some(Number(7))");
}

#[test]
fn the_handlers_may_be_replaced_after_the_owner_is_named() {
    // The order of the two was a trap: what was queued went out with the
    // previous person's token.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store, ConflictPolicy::ServerWins);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let handler = |token: &'static str| {
        let log = Arc::clone(&sent);
        move |_| {
            log.lock().push(token);
            async { Ok(()) }
        }
    };
    client.register_mutation("add", handler("ada's"));
    client.set_owner(Owner::Principal("ada".into()));
    app.settle();
    client.set_owner(Owner::Principal("bob".into()));
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    client.register_mutation("add", handler("bob's"));
    app.settle();
    assert_eq!(*sent.lock(), ["bob's"]);
}

/// Registers a handler that is out of eggs; what it is asked for.
fn out_of_eggs(client: &QueryClient) -> Arc<Mutex<Vec<String>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    client.register_mutation("add", move |request| {
        let item = request.payload.as_str().unwrap().to_owned();
        log.lock().push(item.clone());
        async move {
            if item == "eggs" { Err(MutationError::NotYet("out of eggs".into())) } else { Ok(()) }
        }
    });
    asked
}

fn held_up(client: &QueryClient) -> Option<rustnative_data::HeldUp> {
    client.store().read(|cache| cache.held_up().cloned())
}

#[test]
fn a_mutation_that_leaves_the_queue_takes_its_delay_with_it() {
    // U46 re-review 2 P2: the next one waited for the rest of it, up to an
    // hour, and `held_up` named one that could not be discarded.
    for expires in [true, false] {
        let store = Arc::new(MemoryStateStore::new());
        let mut app = Harness::new(&["a"], &["milk"]);
        let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
        client.set_owner(Owner::SignedOut);
        let asked = out_of_eggs(&client);
        client.mutate(eggs()).unwrap();
        client.mutate(Mutation::new("add", "bread")).unwrap();
        for seconds in [0, 5, 10, 20, 40] {
            app.advance(Duration::from_secs(seconds));
        }
        assert_eq!(held_up(&client).unwrap().attempts, 5, "the next one is in 80 seconds");

        if expires {
            rewrite(&store, "claim", serde_json::json!({ "by": "whoever", "until": 1 }));
            rewrite(&store, "expires", 1.into());
        } else {
            // Another process has sent it.
            let mut queue: serde_json::Value = serde_json::from_str(&stored(&store)).unwrap();
            queue["mutations"].as_array_mut().unwrap().remove(0);
            let queue = serde_json::to_vec(&queue).unwrap();
            store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &queue).unwrap();
        }
        app.advance(Duration::from_secs(30));
        assert_eq!(asked.lock().last().unwrap(), "bread", "expires: {expires}");
        assert_eq!((held_up(&client), client.queued_mutations()), (None, vec![]));
        assert_eq!(
            (status(&client).dropped, app.states()),
            (expires.into(), vec!["ok: milk".into()])
        );
    }
}

#[test]
fn a_mutation_is_discarded_by_the_key_it_had_before_a_conflict() {
    // U46 re-review 2 P9
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ClientWins);
    client.set_owner(Owner::SignedOut);
    client.register_mutation("add", |request| async move {
        if request.force {
            return Err(MutationError::NotYet("busy".into()));
        }
        Err(MutationError::Conflict { server: None })
    });
    client.mutate(eggs()).unwrap();
    let key = client.queued_mutations()[0].key.clone();
    app.settle();
    assert_ne!(client.queued_mutations()[0].key, key, "it is another request now");
    assert_eq!(app.states(), ["ok: milk,eggs"]);
    assert!(client.discard(&key), "but the same mutation");
    app.settle();
    assert_eq!((held_up(&client), client.queued_mutations()), (None, vec![]));
    assert_eq!(app.states(), ["ok: milk"]);
    assert!(!stored(&store).contains("eggs"));
}

#[test]
fn a_server_that_answers_not_yet_has_been_reached() {
    // U46 re-review 2 P10: the client went on showing itself offline.
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client();
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&sent);
    client.register_mutation("add", move |_| {
        let reached = count.fetch_add(1, Ordering::SeqCst) > 0;
        async move {
            Err(if reached {
                MutationError::NotYet("busy".into())
            } else {
                MutationError::Unreachable("no route".into())
            })
        }
    });
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    app.settle();
    assert!(!client.is_online());
    app.advance(Duration::from_secs(5));
    assert!(client.is_online(), "it answered");
    // And is not asked again before its time.
    assert_eq!((sent.load(Ordering::SeqCst), held_up(&client).unwrap().attempts), (2, 2));
    app.advance(Duration::from_secs(9));
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    app.advance(Duration::from_secs(1));
    assert_eq!(sent.load(Ordering::SeqCst), 3);
}

/// Signs the first request, and then cannot reach the service that signs.
struct Signed(AtomicBool);
#[async_trait::async_trait]
impl Interceptor for Signed {
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError> {
        if self.0.swap(false, Ordering::SeqCst) {
            return next.run(request).await;
        }
        Err(ServiceError::new("no signature"))
    }
}

#[test]
fn a_mutation_that_could_not_be_sent_says_nothing_about_the_server() {
    // U46 re-review 3 Q2: an interceptor that failed on the same dead network
    // showed the client online.
    for reaches in [true, false] {
        let mut app = Harness::new(&["a"], &["milk"]);
        let client = client();
        client.set_owner(Owner::SignedOut);
        let http = HttpClient::new(Arc::new(Unplugged), "https://api.example.com")
            .with(Signed(reaches.into()));
        client.register_mutation("add", move |request| {
            let http = http.clone();
            async move { ADD.write(&http, &[], Some(&request.payload)).await }
        });
        client.mutate(Mutation::new("add", "eggs")).unwrap();
        app.settle();
        assert_eq!(client.is_online(), !reaches, "only the transport can tell");
        let fetches = FETCHES.with(|f| f.load(Ordering::SeqCst));
        app.advance(Duration::from_secs(5));
        let held = held_up(&client).unwrap();
        assert!(held.error.contains("no signature"), "{held:?}");
        assert_eq!((held.attempts, client.is_online()), (2, !reaches), "as it was");
        assert_eq!(FETCHES.with(|f| f.load(Ordering::SeqCst)), fetches, "no reconnection");
    }
}

// ---------------------------------------------------------------------
// Two processes on one store (U46 review H2)
// ---------------------------------------------------------------------

#[test]
fn a_mutation_another_process_is_sending_is_left_to_it_until_its_claim_lapses() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let (sent, open) = gated(&client);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(Mutation::new("add", "first")).unwrap();
    client.mutate(Mutation::new("add", "second")).unwrap();
    let claim = |until: u64| serde_json::json!({ "by": "another process", "until": until });
    rewrite(&store, "claim", claim(millis_after_made(&store, 25)));
    client.set_online(true);
    app.advance(Duration::from_secs(60));
    assert_eq!(sent.load(Ordering::SeqCst), 0, "nor does the second one overtake it");

    // That process ended; time in the store is real, so its claim lapses by
    // hand.
    rewrite(&store, "claim", claim(1));
    app.advance(Duration::from_secs(60));
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    let queue: serde_json::Value = serde_json::from_str(&stored(&store)).unwrap();
    let ours = &queue["mutations"][0]["claim"];
    assert!(ours["by"] != "another process" && ours["until"].as_u64().unwrap() > 1, "{ours}");
    assert!(queue["mutations"][1].get("claim").is_none(), "one at a time");
    open.send(()).unwrap();
    app.settle();
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (2, vec![]));
}

#[test]
fn a_change_stays_shown_when_another_process_met_the_conflict_of_its_mutation() {
    // U46 re-review 3 Q3: accepted under the forced key, the change was still
    // filed under the first one, so the old data came back until the fetch.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ClientWins);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        log.lock().push((request.key, request.force));
        async { Ok(()) }
    });
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(eggs()).unwrap();
    // The other process met the conflict, stored this, and ended.
    let forced = format!("{}-forced", client.queued_mutations()[0].key);
    rewrite(&store, "key", forced.clone().into());
    rewrite(&store, "force", true.into());
    // What the server has cannot be fetched for now.
    FAILURES_LEFT.with(|left| *left.borrow_mut() = 100);
    client.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), [(forced, true)]);
    assert_eq!(client.queued_mutations(), []);
    assert_eq!(todos().unwrap(), ["milk", "eggs"], "accepted, so not undone");
}

/// A store that another process gets before this one, every time: it claims
/// the oldest mutation while this one waits.
struct Overtaken {
    inner: MemoryStateStore,
    overtaken: AtomicBool,
}

impl StateStore for Overtaken {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        if self.overtaken.load(Ordering::SeqCst) {
            // It claims ten seconds after this one was called.
            let until = millis_after_made(&self.inner, 40);
            let claim = serde_json::json!({ "by": "another process", "until": until });
            rewrite(&self.inner, "claim", claim);
        }
        self.inner.update(key, change)
    }
}

#[test]
fn a_mutation_claimed_while_this_process_waited_for_the_store_is_left_alone() {
    // U46 re-review 2 P1: the claim ended later than this process, by the
    // time it had read before it waited, took to be possible.
    let store = Overtaken { inner: MemoryStateStore::new(), overtaken: false.into() };
    let store = Arc::new(store);
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let (sent, _open) = gated(&client);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(Mutation::new("add", "first")).unwrap();
    client.mutate(Mutation::new("add", "second")).unwrap();
    store.overtaken.store(true, Ordering::SeqCst);
    client.set_online(true);
    app.advance(Duration::from_secs(20));
    assert_eq!(sent.load(Ordering::SeqCst), 0, "one process sends it");
}

#[test]
fn a_claim_outlives_a_small_correction_of_the_clock() {
    // U46 re-review 2 P1
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let (sent, _open) = gated(&client);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(Mutation::new("add", "first")).unwrap();
    let until = millis_after_made(&store, 45); // made fifteen seconds ahead
    rewrite(&store, "claim", serde_json::json!({ "by": "another process", "until": until }));
    client.set_online(true);
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 0, "it is still being sent");
}

#[test]
fn an_expired_mutation_that_another_process_is_sending_is_waited_for() {
    // U46 re-review 2 P7: the next one was sent beside it.
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let (sent, open) = gated(&client);
    drop(open); // answered at once
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(Mutation::new("add", "first")).unwrap();
    client.mutate(Mutation::new("add", "second")).unwrap();
    let claim = |until: u64| serde_json::json!({ "by": "another process", "until": until });
    rewrite(&store, "claim", claim(millis_after_made(&store, 25)));
    rewrite(&store, "expires", 1.into());
    client.set_online(true);
    app.advance(Duration::from_secs(20));
    assert_eq!(sent.load(Ordering::SeqCst), 0, "the second one waits");

    rewrite(&store, "claim", claim(1));
    app.advance(Duration::from_secs(60));
    assert_eq!((sent.load(Ordering::SeqCst), status(&client).dropped), (1, 1));
    assert_eq!(client.queued_mutations(), []);
}

#[test]
fn a_claim_from_before_the_clock_was_set_back_holds_nothing() {
    let store = Arc::new(MemoryStateStore::new());
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &stored_queue("2-claimed")).unwrap();
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store, ConflictPolicy::ServerWins);
    let (sent, open) = gated(&client);
    drop(open);
    client.set_owner(Owner::Principal("alice".into()));
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[test]
fn a_claim_is_renewed_while_the_mutation_is_sent() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let (_sent, _open) = gated(&client);
    client.mutate(Mutation::new("add", "slow")).unwrap();
    app.settle();
    let until = |store: &MemoryStateStore| {
        let queue: serde_json::Value = serde_json::from_str(&stored(store)).unwrap();
        queue["mutations"][0]["claim"].clone()
    };
    let mut claim = until(&store);
    // As if eleven seconds had passed.
    let aged = claim["until"].as_u64().unwrap() - 11_000;
    claim["until"] = aged.into();
    rewrite(&store, "claim", claim);
    app.advance(Duration::from_secs(10));
    assert!(until(&store)["until"].as_u64().unwrap() > aged + 5_000, "{}", until(&store));
}

#[test]
fn a_mutation_whose_claim_lapsed_is_not_sent_before_the_store_has_a_new_one() {
    // Claimed, and then the computer slept: another process may have taken it
    // over, which a store that cannot be reached does not say.
    let process = rustnative_data::mutation::Process::another();
    let inner = MemoryStateStore::new();
    let flaky = Arc::new(FlakyStore { inner, failures: AtomicU32::new(0) });
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client()
        .in_process(Arc::clone(&process))
        .with_offline_queue(flaky.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let (sent, open) = gated(&client);
    drop(open); // answered at once
    client.mutate(Mutation::new("add", "slept on")).unwrap();
    process.set_clock_ahead(60);
    flaky.failures.store(1000, Ordering::SeqCst);
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 0, "its handler is not even called");
    assert_eq!(client.queued_mutations().len(), 1);
    assert!(status(&client).unsaved);

    flaky.failures.store(0, Ordering::SeqCst);
    app.advance(Duration::from_secs(5));
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (1, vec![]));
}

#[test]
fn a_claim_that_ends_before_its_renewal_is_renewed_before_the_request_begins() {
    let process = rustnative_data::mutation::Process::another();
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client()
        .in_process(Arc::clone(&process))
        .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let (sent, _open) = gated(&client);
    client.mutate(Mutation::new("add", "nearly late")).unwrap();
    process.set_clock_ahead(25);
    app.settle();
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    let queue: serde_json::Value = serde_json::from_str(&stored(&store)).unwrap();
    let until = queue["mutations"][0]["claim"]["until"].as_u64().unwrap();
    assert!(until >= millis_after_made(&store, 50), "five seconds were left: {queue}");
}

#[test]
fn a_mutation_that_no_store_ever_had_is_sent_without_one() {
    // Nobody else can know of it, so there is no claim to wait for.
    let inner = MemoryStateStore::new();
    let locked = Arc::new(FlakyStore { inner, failures: AtomicU32::new(1000) });
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(locked, ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let (sent, open) = gated(&client);
    drop(open); // answered at once
    client.mutate(Mutation::new("add", "never stored")).unwrap();
    app.settle();
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (1, vec![]));
    assert!(status(&client).unsaved);
}

/// A store that fails where a test says so.
#[derive(Default)]
struct Faulty {
    inner: MemoryStateStore,
    /// It cannot be written.
    full: AtomicBool,
    /// The executor cannot read it. It runs on the test's own thread: of three
    /// loads the UI thread makes the first and, told of the second's failure,
    /// the third.
    not_there: AtomicBool,
    loads: AtomicU32,
}

impl StateStore for Faulty {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        if key != rustnative_data::mutation::OFFLINE_QUEUE_KEY {
            return self.inner.load(key);
        }
        let nth = self.loads.fetch_add(1, Ordering::SeqCst);
        if self.not_there.load(Ordering::SeqCst) && nth % 3 == 1 {
            return Err(ServiceError::new("not on this thread"));
        }
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        if self.full.load(Ordering::SeqCst) {
            return Err(ServiceError::new("the disk is full"));
        }
        self.inner.update(key, change)
    }
}

#[test]
fn a_mutation_the_store_keeps_from_being_sent_says_why_and_goes_soon_after() {
    // The review of c90d197d: held for up to an hour, as for a server, and
    // "could not be asked" was all it said.
    let process = rustnative_data::mutation::Process::another();
    let store = Arc::new(Faulty::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client()
        .in_process(Arc::clone(&process))
        .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let (sent, open) = gated(&client);
    drop(open); // answered at once
    client.mutate(Mutation::new("add", "slept on")).unwrap();
    process.set_clock_ahead(60);
    store.full.store(true, Ordering::SeqCst);
    app.settle();
    let held = held_up(&client).expect("it is said to wait");
    assert_eq!((held.error.as_str(), held.attempts), ("the disk is full", 0));
    for _ in 0..12 {
        app.advance(Duration::from_secs(600));
    }
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    assert_eq!(held_up(&client), Some(held), "for as long as it does");

    store.full.store(false, Ordering::SeqCst);
    app.advance(Duration::from_secs(30));
    assert_eq!((sent.load(Ordering::SeqCst), client.queued_mutations()), (1, vec![]));
    assert_eq!(held_up(&client), None);
}

#[test]
fn a_store_the_executor_cannot_ask_holds_a_mutation_up_and_does_not_spin() {
    let store = Arc::new(Faulty::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let (called, open) = gated(&client);
    drop(open);
    store.loads.store(0, Ordering::SeqCst);
    store.not_there.store(true, Ordering::SeqCst);
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    for _ in 0..1000 {
        app.step();
    }
    assert_eq!(called.load(Ordering::SeqCst), 2, "tried once more, and then after a delay");
    assert_eq!(held_up(&client).unwrap().error, "not on this thread");
    store.not_there.store(false, Ordering::SeqCst);
    app.advance(Duration::from_secs(5));
    assert_eq!((held_up(&client), client.queued_mutations()), (None, vec![]));
}

#[test]
fn mutations_the_store_loses_before_they_are_sent_are_put_back() {
    // The review of c90d197d: none was sent, none was left, and nothing said so.
    let directory = shared_directory("damaged");
    for how in ["removed", "damaged", "the last write"] {
        std::fs::remove_dir_all(&directory).ok();
        let files = rustnative_core::services::FileStateStore::in_directory(&directory).unwrap();
        let store = Arc::new(files);
        let mut app = Harness::new(&["a"], &["milk"]);
        let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&sent);
        client.register_mutation("add", move |request| {
            log.lock().push(request.payload);
            async { Ok(()) }
        });
        client.set_owner(Owner::SignedOut);
        client.mutate(eggs()).unwrap();
        client.mutate(Mutation::new("add", "second")).unwrap();
        let files = std::fs::read_dir(&directory).unwrap().flatten().map(|file| file.path());
        for file in files.filter(|file| file.is_file()) {
            let extension = file.extension().unwrap().to_owned();
            match how {
                "removed" if extension != "lock" => std::fs::remove_file(file).unwrap(),
                "damaged" if extension != "lock" => std::fs::write(file, b"torn").unwrap(),
                "the last write" if extension == "state" => std::fs::write(file, b"torn").unwrap(),
                _ => {}
            }
        }
        app.settle();
        assert_eq!(*sent.lock(), ["eggs", "second"], "{how}");
        assert_eq!((client.queued_mutations(), status(&client).unsaved), (vec![], false));
    }
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn an_earlier_runs_mutations_are_put_back_too_and_another_processs_are_left_to_it() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let make = |what: &str| {
        let client = QueryClient::new()
            .in_process(rustnative_data::mutation::Process::another())
            .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
        client.set_owner(Owner::SignedOut);
        client.mutate(Mutation::new("add", what)).unwrap();
        client
    };
    drop(make("an earlier run's"));
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    let other = make("another process's");
    client.mutate(Mutation::new("add", "ours")).unwrap();
    assert_eq!(client.queued_mutations().len(), 3);

    store.remove(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap();
    client.set_online(true);
    client.set_online(false);
    let payloads = |client: &QueryClient| {
        let queued = client.queued_mutations().into_iter();
        queued.map(|queued| queued.payload).collect::<Vec<_>>()
    };
    assert_eq!(payloads(&client), ["an earlier run's", "ours"]);
    // That one puts back its own, though the store has a queue again.
    other.set_online(false);
    other.set_online(true);
    assert_eq!(payloads(&other), ["an earlier run's", "ours", "another process's"]);
    app.settle();
}

#[test]
fn a_mutation_given_up_in_the_write_the_store_lost_stays_given_up() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        log.lock().push(request.payload);
        async { Ok(()) }
    });
    client.set_online(false);
    client.mutate(Mutation::new("add", "first")).unwrap();
    client.mutate(Mutation::new("add", "given up")).unwrap();
    let before = stored(&store);
    assert!(client.discard(&client.queued_mutations()[1].key));
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, before.as_bytes()).unwrap();
    client.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["first"]);
    assert_eq!(client.queued_mutations(), []);
}

#[test]
fn a_sign_out_in_the_write_the_store_lost_stays_made() {
    let store = Arc::new(MemoryStateStore::new());
    let _app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let alice = || Owner::Principal("alice".into());
    client.set_owner(alice());
    client.set_online(false);
    client.mutate(Mutation::new("add", "of the first session")).unwrap();
    let before = stored(&store);
    client.set_owner(Owner::SignedOut);
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, before.as_bytes()).unwrap();
    client.set_owner(alice());
    client.mutate(Mutation::new("add", "of the second")).unwrap();
    let queued = client.queued_mutations().into_iter().map(|queued| queued.payload);
    assert_eq!(queued.collect::<Vec<_>>(), ["of the second"]);
}

#[test]
fn a_queue_the_store_refused_for_hours_is_saved_soon_after_it_is_mended() {
    let store = Arc::new(Faulty::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_online(false);
    store.full.store(true, Ordering::SeqCst);
    client.mutate(Mutation::new("add", "eggs")).unwrap();
    for _ in 0..12 {
        app.advance(Duration::from_secs(600));
    }
    assert!(status(&client).unsaved);
    store.full.store(false, Ordering::SeqCst);
    app.advance(Duration::from_secs(30));
    assert!(!status(&client).unsaved);
    assert!(stored(&store.inner).contains("eggs"));
}

#[test]
fn a_window_that_was_not_told_of_a_sign_out_puts_nothing_of_that_person_back() {
    let store = Arc::new(MemoryStateStore::new());
    let _app = Harness::new(&["a"], &["milk"]);
    let process = rustnative_data::mutation::Process::another();
    let [told, other] = [(); 2].map(|()| {
        let client = QueryClient::new()
            .in_process(Arc::clone(&process))
            .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
        client.set_owner(Owner::Principal("alice".into()));
        client.set_online(false);
        client
    });
    told.mutate(Mutation::new("add", "alice's")).unwrap();
    other.mutate(Mutation::new("add", "alice's too")).unwrap();
    other.set_online(true);
    told.set_online(true);
    told.set_owner(Owner::SignedOut);
    store.remove(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap();
    other.set_online(false);
    other.set_online(true);
    assert_eq!(other.queued_mutations(), []);
}

#[test]
fn a_sign_out_in_another_process_outlives_the_store_losing_the_queue() {
    // This process has not looked at the store since, so it still remembers
    // the mutation as its own; or the store has it again, going back a write.
    for (back, ended) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("going back: {back}, the other ended: {ended}");
        let store = Arc::new(MemoryStateStore::new());
        let mut app = Harness::new(&["a"], &["milk"]);
        let [here, there] = [client(), QueryClient::new()].map(|client| {
            let client = client
                .in_process(rustnative_data::mutation::Process::another())
                .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
            client.set_owner(Owner::Principal("alice".into()));
            client.set_online(false);
            client
        });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&sent);
        here.register_mutation("add", move |request| {
            log.lock().push(request.payload);
            async { Ok(()) }
        });
        here.mutate(Mutation::new("add", "before the sign-out")).unwrap();
        let before = stored(&store);
        there.set_owner(Owner::SignedOut);
        let there = (!ended).then_some(there);
        let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
        if back {
            store.save(key, before.as_bytes()).unwrap();
        } else {
            store.remove(key).unwrap();
        }
        here.set_online(true);
        app.settle();
        assert_eq!(*sent.lock(), Vec::<serde_json::Value>::new(), "{case}");
        assert_eq!(here.queued_mutations(), [], "{case}");
        assert!(!stored(&store).contains("before"), "{case}");
        // Here nobody signed out.
        here.mutate(Mutation::new("add", "after it")).unwrap();
        app.settle();
        assert_eq!(*sent.lock(), ["after it"], "{case}");
        drop(there);
    }
}

#[test]
fn what_another_process_signed_out_is_not_shown_while_the_store_is_full() {
    let store = Arc::new(Faulty::default());
    let _app = Harness::new(&["a"], &["milk"]);
    let [here, there] = [client(), QueryClient::new()].map(|client| {
        let client = client
            .in_process(rustnative_data::mutation::Process::another())
            .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
        client.set_owner(Owner::Principal("alice".into()));
        client.set_online(false);
        client
    });
    here.mutate(Mutation::new("add", "before the sign-out")).unwrap();
    there.set_owner(Owner::SignedOut);
    store.full.store(true, Ordering::SeqCst);
    here.mutate(Mutation::new("add", "after it")).unwrap();
    let queued = here.queued_mutations().into_iter().map(|queued| queued.payload);
    assert_eq!(queued.collect::<Vec<_>>(), ["after it"]);
}

/// What a version before `written` makes of the stored queue.
fn an_older_version_writes(store: &MemoryStateStore, keep: impl Fn(&serde_json::Value) -> bool) {
    let mut queue: serde_json::Value = serde_json::from_str(&stored(store)).unwrap();
    queue.as_object_mut().unwrap().remove("written").expect("this version names its writes");
    queue["mutations"].as_array_mut().unwrap().retain(keep);
    let queue = serde_json::to_vec(&queue).unwrap();
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &queue).unwrap();
}

/// `client`, offline, in `process` on `store`, where Alice is signed in; it
/// says in `sent` what it sends.
fn alices(
    client: QueryClient,
    process: &Arc<rustnative_data::mutation::Process>,
    store: &Arc<MemoryStateStore>,
    sent: &Sent,
) -> QueryClient {
    let client = client
        .in_process(Arc::clone(process))
        .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    let log = Arc::clone(sent);
    client.register_mutation("add", move |request| {
        log.lock().push(request.payload);
        async { Ok(()) }
    });
    client.set_owner(Owner::Principal("alice".into()));
    client.set_online(false);
    client
}

type Sent = Arc<Mutex<Vec<serde_json::Value>>>;

#[test]
fn an_older_version_that_writes_beside_a_new_one_loses_nothing() {
    // The review of dafe2165: it keeps no names of writes, so the next new
    // write began a queue of another name, which looked like a loss.
    for how in ["given up", "signed out", "signed out by the older one"] {
        let store = Arc::new(MemoryStateStore::new());
        let mut app = Harness::new(&["a"], &["milk"]);
        let (process, sent) = (rustnative_data::mutation::Process::another, Sent::default());
        let here = alices(client(), &process(), &store, &sent);
        here.mutate(Mutation::new("add", "over")).unwrap();
        let there = alices(QueryClient::new(), &process(), &store, &sent);
        match how {
            "given up" => assert!(there.discard(&there.queued_mutations()[0].key)),
            "signed out" => there.set_owner(Owner::SignedOut),
            _ => {}
        }
        // Without the note, as if the older one had done it.
        store.remove(rustnative_data::mutation::DROPPED_KEY).unwrap();
        assert_eq!(stored(&store).contains("over"), how == "signed out by the older one");
        an_older_version_writes(&store, |_| false);
        there.mutate(Mutation::new("add", "written by the new one")).unwrap();
        here.set_online(true);
        app.settle();
        assert!(!sent.lock().contains(&"over".into()), "{how}: {:?}", sent.lock());
    }
}

#[test]
fn a_queue_named_anew_after_an_older_version_still_shows_a_loss() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let sent = Sent::default();
    let here = alices(client(), &rustnative_data::mutation::Process::another(), &store, &sent);
    here.mutate(Mutation::new("add", "first")).unwrap();
    an_older_version_writes(&store, |_| true);
    here.mutate(Mutation::new("add", "second")).unwrap();
    store.remove(rustnative_data::mutation::OFFLINE_QUEUE_KEY).unwrap();
    here.set_online(true);
    app.settle();
    assert_eq!(*sent.lock(), ["first", "second"]);
}

#[test]
fn what_was_given_up_stays_given_up_for_every_window_and_the_next_run() {
    // The review of dafe2165: the store goes back one write, and another
    // window, or the next run, looks before the one that gave it up.
    use rustnative_data::mutation::Process;
    for who in ["another window", "another process", "the next run"] {
        let store = Arc::new(MemoryStateStore::new());
        let mut app = Harness::new(&["a"], &["milk"]);
        let (process, sent) = (Process::another(), Sent::default());
        let gives_up = alices(QueryClient::new(), &process, &store, &sent);
        gives_up.mutate(Mutation::new("add", "given up")).unwrap();
        let process = if who == "another window" { process } else { Process::another() };
        let look = || alices(client(), &process, &store, &sent);
        let mut looks = Some(who).filter(|who| *who != "the next run").map(|_| look());
        let before = stored(&store);
        assert!(gives_up.discard(&gives_up.queued_mutations()[0].key));
        store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, before.as_bytes()).unwrap();
        if looks.is_none() {
            std::mem::forget(gives_up); // it ends without another look
        }
        looks.get_or_insert_with(look).set_online(true);
        app.settle();
        assert_eq!(*sent.lock(), Vec::<serde_json::Value>::new(), "{who}");
        assert!(!stored(&store).contains("given up"), "{who}");
    }
}

#[test]
fn a_mutation_sent_in_the_write_the_store_lost_is_not_sent_again_here() {
    let store = Arc::new(MemoryStateStore::new());
    let mut app = Harness::new(&["a"], &["milk"]);
    let sent = Sent::default();
    let here = alices(client(), &rustnative_data::mutation::Process::another(), &store, &sent);
    here.mutate(Mutation::new("add", "sent")).unwrap();
    let before = stored(&store);
    here.set_online(true);
    app.settle();
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, before.as_bytes()).unwrap();
    here.mutate(Mutation::new("add", "next")).unwrap();
    app.settle();
    assert_eq!(*sent.lock(), ["sent", "next"]);
}

#[test]
fn an_expired_mutation_is_not_shown_while_the_store_is_full() {
    let store = Arc::new(Faulty::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let process = rustnative_data::mutation::Process::another();
    let client = client()
        .in_process(Arc::clone(&process))
        .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    client.set_online(false);
    client.mutate(Mutation::new("add", "old")).unwrap();
    store.full.store(true, Ordering::SeqCst);
    process.set_clock_ahead(25 * 60 * 60);
    client.mutate(Mutation::new("add", "new")).unwrap();
    let listed = || client.queued_mutations().into_iter().map(|queued| queued.payload);
    assert_eq!(listed().collect::<Vec<_>>(), ["new"]);
    assert_eq!(status(&client).dropped, 0, "it is still stored");
    store.full.store(false, Ordering::SeqCst);
    app.advance(Duration::from_secs(31));
    assert_eq!(listed().collect::<Vec<_>>(), ["new"]);
    assert_eq!(status(&client).dropped, 1);
}

#[test]
fn the_note_of_a_sign_out_goes_when_what_it_dropped_would_have_expired() {
    let store = Arc::new(MemoryStateStore::new());
    let _app = Harness::new(&["a"], &["milk"]);
    let process = rustnative_data::mutation::Process::another();
    let client = client()
        .in_process(Arc::clone(&process))
        .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_online(false);
    for day in 0..3 {
        process.set_clock_ahead(day * 25 * 60 * 60);
        client.set_owner(Owner::Principal("alice".into()));
        client.mutate(Mutation::new("add", day)).unwrap();
        client.set_owner(Owner::SignedOut);
        let note = store.load(rustnative_data::mutation::DROPPED_KEY).unwrap().unwrap();
        let note: serde_json::Value = serde_json::from_slice(&note).unwrap();
        assert_eq!(note["dropped"].as_object().unwrap().len(), 1, "day {day}");
    }
}

#[test]
fn a_person_whose_queue_was_wiped_does_not_get_it_back() {
    // Signing out wipes it, in each window; so does giving up each mutation.
    // The key is removed too, which on its own the queue outlives.
    let wipes: [fn(&QueryClient); 2] = [
        |client| client.set_owner(Owner::SignedOut),
        |client| {
            for queued in client.queued_mutations() {
                assert!(client.discard(&queued.key));
            }
        },
    ];
    for (wipe, apart) in [(0, false), (0, true), (1, false), (1, true)] {
        let store = Arc::new(MemoryStateStore::new());
        let _app = Harness::new(&["a"], &["milk"]);
        let shared = rustnative_data::mutation::Process::another();
        let clients = ["one", "two"].map(|window| {
            let another = rustnative_data::mutation::Process::another();
            let client = QueryClient::new()
                .in_process(if apart { another } else { Arc::clone(&shared) })
                .with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
            client.set_owner(Owner::Principal("alice".into()));
            client.set_online(false);
            client.mutate(Mutation::new("add", window)).unwrap();
            client
        });
        let key = rustnative_data::mutation::OFFLINE_QUEUE_KEY;
        for client in &clients {
            wipes[wipe](client);
        }
        store.remove(key).unwrap();
        for client in &clients {
            client.set_owner(Owner::SignedOut);
            client.set_online(true);
            client.mutate(Mutation::new("add", "somebody else's")).unwrap();
            client.set_owner(Owner::Principal("alice".into()));
            assert_eq!(client.queued_mutations(), [], "wiped by {wipe}, apart: {apart}");
        }
        assert!(!stored(&store).contains("one") && !stored(&store).contains("two"));
    }
}

#[test]
fn a_mutation_the_store_came_to_know_of_is_no_longer_sent_without_it() {
    // It was stored in the meantime, and another process sent it and took it
    // out: only a store that never had it lets it go without a claim.
    let store = Arc::new(Faulty::default());
    let mut app = Harness::new(&["a"], &["milk"]);
    let client = client().with_offline_queue(store.clone(), ConflictPolicy::ServerWins);
    client.set_owner(Owner::SignedOut);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    client.register_mutation("add", move |request| {
        log.lock().push(request.payload);
        async { Ok(()) }
    });
    store.full.store(true, Ordering::SeqCst);
    client.mutate(Mutation::new("add", "sent by another")).unwrap();
    store.full.store(false, Ordering::SeqCst);
    client.mutate(Mutation::new("add", "next")).unwrap();
    let mut queue: serde_json::Value = serde_json::from_str(&stored(&store.inner)).unwrap();
    queue["mutations"].as_array_mut().unwrap().remove(0);
    let queue = serde_json::to_vec(&queue).unwrap();
    store.save(rustnative_data::mutation::OFFLINE_QUEUE_KEY, &queue).unwrap();
    app.settle();
    assert_eq!(*sent.lock(), ["next"]);
}

const PROCESS: &str = "RUSTNATIVE_QUEUE_CHILD";

/// This test binary again, running only the test `name`, as another process
/// on `directory`.
fn another_process(name: &str, directory: &std::path::Path) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(PROCESS, directory)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

fn shared_directory(name: &str) -> std::path::PathBuf {
    let name = format!("rustnative-queue-{name}-{}", std::process::id());
    let directory = std::env::temp_dir().join(name);
    std::fs::remove_dir_all(&directory).ok();
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn file_client(directory: &std::path::Path) -> QueryClient {
    let store = rustnative_core::services::FileStateStore::in_directory(directory).unwrap();
    QueryClient::new().with_offline_queue(Arc::new(store), ConflictPolicy::ServerWins)
}

fn queue_some(directory: &std::path::Path) {
    let client = file_client(directory);
    client.set_owner(Owner::SignedOut);
    for item in 0..40 {
        client.mutate(Mutation::new("add", format!("{}-{item}", std::process::id()))).unwrap();
    }
    // Which process gets the store next is not said, so one can wait longer
    // than the store lets it.
    let mut turns = 0;
    while status(&client).unsaved {
        turns += 1;
        assert!(turns < 100, "it had its turn");
        client.set_online(false);
        client.set_online(true); // has it try again
    }
}

#[test]
fn queueing_process() {
    let Some(directory) = std::env::var_os(PROCESS) else { return };
    queue_some(std::path::Path::new(&directory));
}

/// Sends the queue in `directory` until nothing is left. Sending a mutation
/// is making a file, which only one can do, and then `sending`; `turn_ended`
/// runs after every turn.
fn send_all(directory: &std::path::Path, sending: fn(), mut turn_ended: impl FnMut()) {
    let mut app = Harness::new(&[], &[]);
    let client = file_client(directory);
    let to = directory.to_owned();
    client.register_mutation("add", move |request| {
        let sent = to.join(format!("sent-{}", request.payload.as_str().unwrap()));
        async move {
            if std::fs::File::create_new(&sent).is_err() {
                std::fs::write(sent.with_extension("twice"), b"").unwrap();
            }
            sending();
            Ok(())
        }
    });
    client.bind(background());
    client.set_owner(Owner::SignedOut);
    // Until the store has it too: what it still has is sent again. Each turn
    // waits for the store's lock, and so for the other process.
    let mut turns = 0;
    while !client.queued_mutations().is_empty() || status(&client).unsaved {
        turns += 1;
        assert!(turns < 10_000, "{:?}", status(&client));
        app.advance(Duration::from_secs(10));
        turn_ended();
    }
}

#[test]
fn sending_process() {
    let Some(directory) = std::env::var_os(PROCESS) else { return };
    // Says so, and is not done before the other process closes its input;
    // from then on this holds nothing up.
    let sending = || {
        println!("\nsending");
        std::io::stdin().read_line(&mut String::new()).unwrap();
    };
    send_all(std::path::Path::new(&directory), sending, || {});
}

#[test]
fn two_processes_on_one_store_lose_no_mutation_and_send_each_once() {
    use std::io::BufRead as _;
    // H2, between processes: one's load and save lost what the other had
    // saved in between, and each sent all it found.
    let directory = shared_directory("two");
    let mut child = another_process("queueing_process", &directory);
    queue_some(&directory);
    assert!(child.wait().unwrap().success());
    let queued = {
        let client = file_client(&directory);
        client.set_owner(Owner::SignedOut);
        client.queued_mutations().len()
    };
    assert_eq!(queued, 80, "both processes' mutations");

    // The other one is in the middle of its first while this one has a turn,
    // so both send at once whichever is the faster.
    let mut child = another_process("sending_process", &directory);
    let mut said = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(said.any(|line| line.unwrap() == "sending"), "the other process sends");
    send_all(&directory, || {}, || drop(child.stdin.take()));
    assert!(child.wait().unwrap().success());
    let files = std::fs::read_dir(&directory).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let sent = names.filter(|name| name.starts_with("sent-")).collect::<Vec<_>>();
    assert_eq!(sent.iter().filter(|name| name.contains(".twice")).count(), 0, "{sent:?}");
    assert_eq!(sent.len(), 80);
    std::fs::remove_dir_all(&directory).ok();
}
