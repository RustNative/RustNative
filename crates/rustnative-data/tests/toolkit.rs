//! Forms, migrations, tables, HTTP interceptors, background work,
//! operations, state machines, and images (`PLAN.md` Milestone 47).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, HttpRequest, HttpResponse,
    HttpService, ManualExecutor, MemoryStateStore, Node, Scheduler, ServiceError, Services,
    StateChange, StateStore, Theme,
};
use rustnative_data::{
    BackgroundWork, BearerAuth, Changeset, Constraints, Endpoint, Field, FixedConditions, Form,
    HttpClient, ImageDecoder, LocalTable, Logging, MachineProblem, MachineState, Migrations,
    NoValue, Operation, OperationState, PagingSource, PortableDecoder, QueryError, ResponseCache,
    Row, Rule, Schema, StateMachine, Submission, SubmitError, VersionedStore,
};
use serde::{Deserialize, Serialize};

/// A tree whose only job is to hand out its background, on virtual time.
struct Host;
impl Component for Host {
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
        Node::column("host", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        BACKGROUND.with(|slot| *slot.borrow_mut() = Some(context.background()));
        self.view()
    }
}

thread_local! {
    static BACKGROUND: RefCell<Option<Background>> = const { RefCell::new(None) };
}

fn host() -> (ManualExecutor, ComponentTree, Background) {
    let executor = ManualExecutor::new();
    let tree = ComponentTree::with_scheduler(
        Host,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    let background = BACKGROUND.with(|slot| slot.borrow().clone().unwrap());
    (executor, tree, background)
}

fn settle(executor: &ManualExecutor, tree: &mut ComponentTree) {
    for _ in 0..10 {
        executor.run_until_stalled();
        tree.pump_tasks();
    }
}

// ---------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------

const NAME: Field<String> = Field::text("name");
const EMAIL: Field<String> = Field::text("email");
const AGE: Field<i64> = Field::integer("age");

fn schema() -> Schema {
    Schema::new()
        .field(NAME, [Rule::Required, Rule::MinLength(2)])
        .field(EMAIL, [Rule::Required, Rule::Email])
        .field(AGE, [Rule::Range(13, 130)])
        .constraint("users_email_key", EMAIL, "is already registered")
}

#[test]
fn the_same_schema_checks_a_changeset_and_raw_server_input() {
    let schema = schema();
    let mut changes = Changeset::new(&schema);
    assert!(!changes.is_dirty());
    changes.set(NAME, "A");
    changes.set(EMAIL, "not-an-email");
    changes.set(AGE, "twelve");
    assert!(changes.is_dirty() && changes.field_dirty(NAME) && changes.raw(NAME) == "A");
    let errors = changes.validate().unwrap_err();
    let codes =
        |field| errors.get(field).unwrap().iter().map(|e| e.code.clone()).collect::<Vec<_>>();
    assert_eq!(codes("name"), ["form-too-short"]);
    assert_eq!(codes("email"), ["form-email"]);
    assert_eq!(codes("age"), ["form-not-a-number"]);

    // The server receives the raw values and checks them with the same
    // schema: the same errors, the same messages.
    assert_eq!(schema.check(changes.raw_values()).unwrap_err(), errors);

    changes.set(NAME, "Ada");
    changes.set(EMAIL, "ada@example.com");
    changes.set(AGE, "36");
    let valid = changes.validate().unwrap();
    assert_eq!((valid.get(NAME), valid.get(AGE)), (Ok("Ada".to_owned()), Ok(36)));
}

#[test]
fn a_submission_maps_a_storage_violation_back_to_its_field() {
    let schema = schema();
    let mut form = Form::new(&schema);
    form.changes.set(NAME, "Ada");
    form.changes.set(EMAIL, "ada@example.com");
    assert!(form.submit().unwrap().is_ok());
    assert_eq!(form.submission(), &Submission::Submitting);
    assert!(form.submit().is_none(), "one submission at a time");
    form.finish(Err(SubmitError::Constraint("users_email_key".into())));
    assert_eq!(form.changes.errors().get("email").unwrap()[0].message, "is already registered");
    assert!(matches!(form.submission(), Submission::Failed(_)));
}

#[test]
fn only_what_the_schema_checked_is_valid_output() {
    // L8-F16 (1): `get` cast the raw input of a field nobody checked; then
    // (U46 review M9) it gave a default nobody could tell from an answer.
    const ROLE: Field<String> = Field::text("role");
    const NEWS: Field<bool> = Field::boolean("news");
    const NAME_AS_NUMBER: Field<i64> = Field::integer("name");
    let raw = [("name", "42"), ("email", "ada@example.com"), ("role", "admin")]
        .map(|(field, value)| (field.to_owned(), value.to_owned()));
    let valid = schema().field(NEWS, []).check(&raw.into()).unwrap();
    assert_eq!(valid.get(NAME), Ok("42".to_owned()));
    assert_eq!(valid.get(ROLE), Err(NoValue::NotInSchema("role")));
    assert_eq!(valid.get(NAME_AS_NUMBER), Err(NoValue::OtherType("name")));
    assert_eq!(valid.get(AGE), Err(NoValue::Blank("age")), "not required, and not given");
    assert_eq!(valid.get(NEWS), Ok(false), "a box left alone sends nothing");
}

#[test]
#[should_panic(expected = "has a field \"name\" already")]
fn a_schema_has_each_field_once() {
    // M9, the same shape: the second one's rules were checked, and the
    // first one's value read.
    drop(schema().field(Field::integer("name"), []));
}

#[test]
#[should_panic(expected = "Rule::Range on \"name\", which is not a number")]
fn a_range_on_a_text_field_is_refused() {
    // M9, the same shape: it checked nothing, and nobody was told.
    drop(Schema::new().field(NAME, [Rule::Range(1, 5)]));
}

#[test]
fn a_constraint_the_schema_does_not_map_never_shows_its_name() {
    // L8-F16 (2)
    let schema = schema();
    let mut form = Form::new(&schema);
    form.finish(Err(SubmitError::Constraint("orders_customer_fk".into())));
    let Submission::Failed(message) = form.submission() else { panic!("{form:?}") };
    assert!(!message.contains("orders_customer_fk"), "{message}");
    assert!(form.changes.errors().is_empty());
}

// ---------------------------------------------------------------------
// Migrations
// ---------------------------------------------------------------------

fn migrations() -> Migrations {
    Migrations::new().step(
        2,
        |value| Ok(serde_json::json!({ "count": value, "unit": "items" })),
        |value| Ok(value["count"].clone()),
    )
}

#[test]
fn a_versioned_store_migrates_what_an_earlier_version_persisted() {
    let raw = Arc::new(MemoryStateStore::new());
    raw.save("counter", b"41").unwrap(); // written before versioning: version 1
    let dry = migrations().dry_run(&*raw, &["counter", "missing"], 2);
    assert_eq!(dry.len(), 1);
    assert_eq!(dry[0].outcome.as_ref().unwrap()["count"], 41);
    assert_eq!(raw.load("counter").unwrap().unwrap(), b"41", "a dry run writes nothing");

    let store = VersionedStore::new(raw.clone(), migrations());
    let loaded: serde_json::Value =
        serde_json::from_slice(&store.load("counter").unwrap().unwrap()).unwrap();
    assert_eq!(loaded, serde_json::json!({ "count": 41, "unit": "items" }));
    store.save("counter", br#"{"count":42,"unit":"items"}"#).unwrap();
    let raw_text = String::from_utf8(raw.load("counter").unwrap().unwrap()).unwrap();
    assert!(raw_text.contains("\"$version\":2"), "{raw_text}");

    // Downgrading moves it back down.
    assert_eq!(migrations().migrate(loaded, 2, 1).unwrap(), 41);
}

// ---------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Message {
    id: u32,
    text: String,
    read: bool,
}

impl Row for Message {
    fn id(&self) -> String {
        format!("{:06}", self.id)
    }
}

#[test]
fn a_paging_source_fills_only_the_gaps_and_the_table_persists() {
    let (executor, mut tree, background) = host();
    let store = Arc::new(MemoryStateStore::new());
    let table =
        LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let fetched = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&fetched);
    let source = PagingSource::new(table.clone(), 10, &background, move |page| {
        log.lock().push(page);
        async move {
            let start = u32::try_from(page * 10).unwrap();
            Ok::<_, QueryError>(
                (start..start + 10)
                    .map(|id| Message { id, text: format!("#{id}"), read: false })
                    .collect(),
            )
        }
    });
    source.ensure(0..15);
    source.ensure(5..12); // already loading: nothing new
    settle(&executor, &mut tree);
    source.ensure(8..25);
    settle(&executor, &mut tree);
    assert_eq!(*fetched.lock(), [0, 1, 2], "each page once");
    assert_eq!(table.len(), 30);

    let reopened = LocalTable::<Message>::persisted("inbox", store, "inbox", &background).unwrap();
    assert_eq!(reopened.get("000029").unwrap().text, "#29", "read back from the store");
}

/// Counts the writes to a store.
#[derive(Default)]
struct CountingStore {
    inner: MemoryStateStore,
    saves: Mutex<usize>,
}

impl StateStore for CountingStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        *self.saves.lock() += 1;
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
        self.inner.update(key, &mut |stored| {
            let change = change(stored);
            if matches!(change, StateChange::Save(_)) {
                *self.saves.lock() += 1;
            }
            change
        })
    }
}

fn message(id: u32) -> Message {
    Message { id, text: format!("#{id}"), read: false }
}

#[test]
fn a_table_filled_row_by_row_is_saved_twice_not_once_a_row() {
    // L8-F16 (5): each row wrote the whole table.
    let (executor, mut tree, background) = host();
    let store = Arc::new(CountingStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    for id in 0..100 {
        table.upsert(message(id));
    }
    assert_eq!((*store.saves.lock(), open().len()), (1, 1), "the first change is saved at once");
    settle(&executor, &mut tree);
    assert_eq!((*store.saves.lock(), open().len()), (2, 100), "the rest when the turn ends");

    table.remove("000000");
    table.remove("000001");
    table.flush().unwrap();
    assert_eq!((*store.saves.lock(), open().len()), (4, 98), "or when asked");
    settle(&executor, &mut tree);
    assert_eq!(*store.saves.lock(), 4, "nothing is owed after that");
}

/// What a panic is raised with, whose own drop panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's own drop");
    }
}

/// A store that refuses writes, or panics on them, while told to.
#[derive(Default)]
struct BrokenStore {
    inner: MemoryStateStore,
    /// How many writes it was asked for.
    asked: Mutex<u32>,
    refuses: Mutex<bool>,
    panics: Mutex<bool>,
    bombs: Mutex<bool>,
}

impl BrokenStore {
    fn writes(&self) {
        *self.asked.lock() += 1;
        assert!(!*self.panics.lock(), "the store panics");
        if *self.bombs.lock() {
            std::panic::panic_any(Bomb);
        }
    }
}

impl StateStore for BrokenStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.writes();
        if *self.refuses.lock() {
            return Err(ServiceError::new("the disk is full"));
        }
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
        let mut refused = Ok(());
        self.inner.update(key, &mut |stored| match change(stored) {
            StateChange::Save(value) => {
                self.writes();
                if *self.refuses.lock() {
                    refused = Err(ServiceError::new("the disk is full"));
                    return StateChange::Keep;
                }
                StateChange::Save(value)
            }
            other => other,
        })?;
        refused
    }
}

#[test]
fn a_table_whose_save_failed_still_owes_it() {
    // U46 review M7: a failed save was forgotten, and `flush` said nothing.
    let (executor, mut tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    *store.refuses.lock() = true;
    table.upsert(message(1));
    settle(&executor, &mut tree);
    assert!(table.flush().is_err(), "nothing was saved, and it says so");
    *store.refuses.lock() = false;
    table.flush().unwrap();
    assert_eq!(open().len(), 1);
}

/// Moves the clock on by `seconds`, one at a time.
fn pass(executor: &ManualExecutor, tree: &mut ComponentTree, seconds: u32) {
    for _ in 0..seconds {
        executor.advance(Duration::from_secs(1));
        settle(executor, tree);
    }
}

#[test]
fn a_table_whose_save_was_refused_is_saved_without_another_change() {
    // Found from a red `state_store` test: a disk that stalled for some
    // seconds refused a save, and a person's last change was never written.
    let (executor, mut tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    *store.refuses.lock() = true;
    for id in 0..2 {
        table.upsert(message(id));
        settle(&executor, &mut tree);
    }
    assert_eq!(*store.asked.lock(), 4, "at each change, and as each turn ends");
    pass(&executor, &mut tree, 60);
    assert_eq!(*store.asked.lock(), 7, "after 5, 10 and 20 s more, once for both");
    *store.refuses.lock() = false;
    pass(&executor, &mut tree, 5);
    assert_eq!((open().len(), *store.asked.lock()), (2, 8), "30 s after the last, and not 40");
    pass(&executor, &mut tree, 300);
    assert_eq!(*store.asked.lock(), 8, "nothing is owed after that");

    *store.refuses.lock() = true;
    table.upsert(message(2));
    settle(&executor, &mut tree);
    *store.refuses.lock() = false;
    pass(&executor, &mut tree, 5);
    assert_eq!(open().len(), 3, "a later refusal is tried again just as soon");
}

#[test]
fn a_table_that_is_dropped_before_its_save_was_taken_is_saved_later() {
    let (executor, mut tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    *store.refuses.lock() = true;
    table.upsert(message(1));
    settle(&executor, &mut tree);
    drop(table);
    *store.refuses.lock() = false;
    pass(&executor, &mut tree, 5);
    assert_eq!(open().len(), 1);
}

#[test]
fn a_table_that_waits_to_save_again_does_so_as_the_application_ends() {
    let (executor, mut tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    *store.refuses.lock() = true;
    table.upsert(message(1));
    settle(&executor, &mut tree);
    *store.refuses.lock() = false;
    drop(tree);
    assert_eq!(open().len(), 1);

    // Refused as it ends too: that is the end of it, and not of the process.
    *store.refuses.lock() = true;
    let asked = *store.asked.lock();
    table.upsert(message(2));
    assert_eq!(*store.asked.lock() - asked, 3, "the change, its turn, and once more");
    *store.refuses.lock() = false;
    table.flush().unwrap();
    assert_eq!(open().len(), 2, "it is still owed");
}

#[test]
fn a_table_whose_save_panicked_is_saved_when_the_turn_ends() {
    // M7: the turn never ended after it, so later changes were not saved.
    let (executor, mut tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    *store.panics.lock() = true;
    let row = std::panic::AssertUnwindSafe(|| table.upsert(message(1)));
    assert!(std::panic::catch_unwind(row).is_err());
    *store.panics.lock() = false;
    table.upsert(message(2));
    table.upsert(message(3));
    settle(&executor, &mut tree);
    assert_eq!(open().len(), 3);
}

#[test]
fn a_table_whose_save_panics_twice_does_not_end_the_process() {
    // The first save's panic unwinds through the end of the turn, whose own
    // save panics too: letting that one out there ended the process, which
    // is why this runs in one of its own.
    const ALONE: &str = "RUSTNATIVE_TEST_ALONE";
    if std::env::var_os(ALONE).is_none() {
        let name = "a_table_whose_save_panics_twice_does_not_end_the_process";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && said.contains("1 passed"), "{}\n{said}", output.status);
        return;
    }
    let (_executor, _tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let table =
        LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    *store.bombs.lock() = true;
    let upsert = std::panic::AssertUnwindSafe(|| table.upsert(message(1)));
    let Err(payload) = std::panic::catch_unwind(upsert) else { panic!("the first goes on") };
    assert!(payload.is::<Bomb>());
    // Its own drop would panic here.
    std::mem::forget(payload);
}

#[test]
fn a_table_whose_save_panics_twice_at_the_end_of_a_turn_ends_it() {
    let (executor, mut tree, background) = host();
    let store = Arc::new(BrokenStore::default());
    let open =
        || LocalTable::<Message>::persisted("inbox", store.clone(), "inbox", &background).unwrap();
    let table = open();
    table.upsert(message(1));
    table.upsert(message(2));
    *store.bombs.lock() = true;
    // The end of the turn saves the second, in a destructor.
    settle(&executor, &mut tree);
    *store.bombs.lock() = false;
    table.upsert(message(3));
    settle(&executor, &mut tree);
    assert_eq!(open().len(), 3);
}

#[test]
fn a_page_asked_for_before_a_refresh_does_not_count_as_loaded_after_it() {
    // L8-F13, the same shape: the page in flight was marked loaded, so what
    // the refresh was for was never fetched.
    let (executor, mut tree, background) = host();
    let table = LocalTable::<Message>::new("inbox");
    let asked = Arc::new(Mutex::new(0));
    let count = Arc::clone(&asked);
    let source = PagingSource::new(table.clone(), 1, &background, move |_| {
        *count.lock() += 1;
        let text = format!("answer {}", *count.lock());
        async move { Ok::<_, QueryError>(vec![Message { id: 0, text, read: false }]) }
    });
    source.ensure(0..1);
    source.refresh();
    settle(&executor, &mut tree);
    assert_eq!((source.loaded_pages(), table.len()), (vec![], 0), "the older answer is dropped");
    source.ensure(0..1);
    settle(&executor, &mut tree);
    assert_eq!(source.loaded_pages(), [0]);
    assert_eq!(table.get("000000").unwrap().text, "answer 2");
}

struct Unread {
    table: LocalTable<Message>,
}
thread_local! {
    static RENDERS: Cell<u32> = const { Cell::new(0) };
}
impl Component for Unread {
    type Props = LocalTable<Message>;
    type Message = ();
    fn new(table: LocalTable<Message>) -> Self {
        Self { table }
    }
    fn props(&self) -> &LocalTable<Message> {
        &self.table
    }
    fn set_props(&mut self, table: LocalTable<Message>) {
        self.table = table;
    }
    fn view(&self) -> Node {
        Node::label("unread", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        RENDERS.with(|renders| renders.set(renders.get() + 1));
        let unread = self.table.live(context, |m| !m.read, |a, b| b.id.cmp(&a.id));
        Node::label("unread", unread.iter().map(|m| m.text.clone()).collect::<Vec<_>>().join(","))
    }
}

#[test]
fn a_live_query_re_renders_only_when_its_result_changes() {
    let table = LocalTable::<Message>::new("inbox");
    table.upsert(Message { id: 1, text: "hi".into(), read: false });
    let mut tree = ComponentTree::new(Unread::new(table.clone()));
    let text = |tree: &ComponentTree| {
        let mut found = String::new();
        tree.view().visit(&mut |node, _, _| {
            if let Node::Label(label) = node {
                found = label.text().to_owned();
            }
        });
        found
    };
    table.upsert(Message { id: 2, text: "yo".into(), read: false });
    tree.pump_tasks();
    assert_eq!(text(&tree), "yo,hi");
    let before = RENDERS.with(Cell::get);
    table.upsert(Message { id: 3, text: "old".into(), read: true });
    tree.pump_tasks();
    assert_eq!(RENDERS.with(Cell::get), before, "a read message is not in the result");
}

// ---------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------

/// A server that wants token "fresh", tags `/todo/1` with an `ETag`, and
/// fails `/flaky` once.
#[derive(Default)]
struct FakeServer {
    seen: Mutex<Vec<String>>,
    flaky: Mutex<u32>,
}

#[async_trait::async_trait]
impl HttpService for FakeServer {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let header = |name: &str| {
            request
                .headers()
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        self.seen.lock().push(format!(
            "{} {}",
            request.url(),
            header("if-none-match").unwrap_or_default()
        ));
        if header("authorization").as_deref() != Some("Bearer fresh") {
            return Ok(HttpResponse::new(401, vec![], vec![]));
        }
        if request.url().ends_with("/flaky") {
            let mut flaky = self.flaky.lock();
            *flaky += 1;
            if *flaky == 1 {
                return Ok(HttpResponse::new(503, vec![], vec![]));
            }
        }
        if header("if-none-match").as_deref() == Some("v1") {
            return Ok(HttpResponse::new(304, vec![], vec![]));
        }
        Ok(HttpResponse::new(
            200,
            vec![("ETag".into(), "v1".into())],
            br#"{"title":"Write docs"}"#.to_vec(),
        ))
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Todo {
    title: String,
}

const TODO: Endpoint<(), Todo> = Endpoint::get("todo/{id}");

#[test]
fn the_interceptor_chain_authenticates_retries_logs_and_caches() {
    let server = Arc::new(FakeServer::default());
    let refreshes = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&refreshes);
    let logging = Logging::new();
    let client = HttpClient::new(server.clone(), "https://api.example.com/")
        .with(logging.clone())
        .with(BearerAuth::new("stale", move || {
            *counted.lock() += 1;
            Box::pin(async { Ok("fresh".to_owned()) })
        }))
        .with(rustnative_data::Retry { attempts: 2 })
        .with(ResponseCache::new());
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();

    let todo = runtime.block_on(TODO.call(&client, &[("id", "1")], None)).unwrap();
    assert_eq!(todo, Todo { title: "Write docs".into() });
    assert_eq!(*refreshes.lock(), 1, "refreshed once after the 401");

    // Revalidated with the ETag; the 304 is answered from the cache.
    let again = runtime.block_on(TODO.call(&client, &[("id", "1")], None)).unwrap();
    assert_eq!(again.title, "Write docs");
    assert!(server.seen.lock().last().unwrap().ends_with(" v1"));

    let flaky = runtime.block_on(client.execute(HttpRequest::get(client.url("flaky")))).unwrap();
    assert_eq!(flaky.status(), 200, "the 503 was retried");
    let log = logging.entries();
    assert!(log.iter().any(|line| line == "GET https://api.example.com/todo/1 -> 200"), "{log:?}");
}

/// Records each request's URL and access token, and answers with the next of
/// `answers`, or a 200.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<(String, Option<String>)>>,
    answers: Mutex<Vec<HttpResponse>>,
}

#[async_trait::async_trait]
impl HttpService for Recorder {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let token = request
            .headers()
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.clone());
        self.seen.lock().push((request.url().to_owned(), token));
        let mut answers = self.answers.lock();
        if answers.is_empty() {
            return Ok(HttpResponse::new(200, vec![], b"null".to_vec()));
        }
        Ok(answers.remove(0))
    }
}

/// What the server saw of a `GET` of `path` from a client based at `base`.
fn sent(base: &str, path: &str) -> Result<Option<String>, ServiceError> {
    let server = Arc::new(Recorder::default());
    let auth =
        BearerAuth::new("secret", || Box::pin(async { Err(ServiceError::new("no refresh")) }));
    let client = HttpClient::new(server.clone(), base).with(auth);
    block_on(client.execute(HttpRequest::get(client.url(path))))?;
    let seen = server.seen.lock().pop().unwrap();
    Ok(seen.1)
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
}

#[test]
fn the_access_token_stays_with_the_clients_own_origin() {
    // L8-F12
    const BASE: &str = "https://api.example.com/v1";
    let token = Some("Bearer secret".to_owned());
    for own in ["todos", "https://api.example.com/next", "https://API.example.com:443/next"] {
        assert_eq!(sent(BASE, own).unwrap(), token, "{own}");
    }
    for foreign in [
        "http://tracker.example.net/collect",
        "https://tracker.example.net/collect",
        "http://api.example.com/next",
        "https://api.example.com:8443/next",
        "https://api.example.com.evil.net/",
        "https://api.example.com@evil.net/",
        "https://evil.net\\@api.example.com/",
        "https://api.example.com\\@evil.net/",
    ] {
        assert_eq!(sent(BASE, foreign).unwrap(), None, "{foreign}");
    }
}

#[test]
fn an_answer_that_does_not_decode_is_not_quoted() {
    // U46, after U36 N2: the error, which a screen shows and a page's load
    // logs, quoted what the server had sent.
    let server = Arc::new(Recorder::default());
    server.answers.lock().push(HttpResponse::new(200, vec![], br#""typed""#.to_vec()));
    let client = HttpClient::new(server, "https://api.example.com");
    let error = block_on(TODO.call(&client, &[("id", "1")], None)).unwrap_err().to_string();
    assert!(error.starts_with("Data error at line 1") && !error.contains("typed"), "{error}");
}

#[test]
fn a_foreign_401_refreshes_nothing() {
    // L8-F12: a foreign host could make the client spend its refresh token.
    let server = Arc::new(Recorder::default());
    server.answers.lock().push(HttpResponse::new(401, vec![], vec![]));
    let auth =
        BearerAuth::new("secret", || Box::pin(async { Err(ServiceError::new("refreshed")) }));
    let client = HttpClient::new(server, "https://api.example.com").with(auth);
    let answer = block_on(client.execute(HttpRequest::get("https://evil.net/"))).unwrap();
    assert_eq!(answer.status(), 401);
}

#[test]
fn the_access_token_is_not_sent_in_the_clear_unless_asked() {
    // L8-F12
    assert!(sent("http://api.example.com", "todos").is_err());
    for local in ["http://localhost:8080", "http://127.0.0.1:8080", "http://[::1]:8080"] {
        assert!(sent(local, "todos").unwrap().is_some(), "{local}");
    }
    assert!(sent("http://127.0.0.1.evil.net", "todos").is_err());
    let server = Arc::new(Recorder::default());
    let auth = BearerAuth::new("secret", || Box::pin(async { Ok(String::new()) }));
    let client = HttpClient::new(server.clone(), "http://intranet").with(auth.allow_plain_http());
    block_on(client.execute(HttpRequest::get(client.url("todos")))).unwrap();
    assert!(server.seen.lock()[0].1.is_some());
}

#[test]
fn a_path_parameter_is_one_segment_whatever_it_holds() {
    // L8-F12
    const USER: Endpoint<(), ()> = Endpoint::get("users/{id}/posts?tag={tag}");
    let path = |id: &str, tag: &str| USER.path(&[("id", id), ("tag", tag)]);
    assert_eq!(path("7", "a&b=c#d").unwrap(), "users/7/posts?tag=a%26b%3Dc%23d");
    assert_eq!(
        path("../admin/everything?x=", "").unwrap(),
        "users/..%2Fadmin%2Feverything%3Fx%3D/posts?tag="
    );
    assert_eq!(path("{tag}", "é").unwrap(), "users/%7Btag%7D/posts?tag=%C3%A9");
    for other_endpoint in [".", "..", ""] {
        assert!(path(other_endpoint, "x").is_err(), "{other_endpoint:?}");
    }
    assert!(USER.path(&[("id", "7")]).is_err(), "a placeholder without a value");
}

#[test]
fn requests_answered_401_together_share_one_refresh() {
    // L8-F16 (4): a refresh token that works once was used once by each.
    let server = Arc::new(FakeServer::default());
    let refreshes = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&refreshes);
    let client = HttpClient::new(server, "https://api.example.com").with(BearerAuth::new(
        "stale",
        move || {
            *counted.lock() += 1;
            Box::pin(async {
                tokio::task::yield_now().await;
                Ok("fresh".to_owned())
            })
        },
    ));
    let get = || client.execute(HttpRequest::get(client.url("todo/1")));
    let (a, b, c) = block_on(async { tokio::join!(get(), get(), get()) });
    for answer in [a, b, c] {
        assert_eq!(answer.unwrap().status(), 200);
    }
    assert_eq!(*refreshes.lock(), 1);
}

#[test]
fn a_refresh_goes_on_when_the_request_that_began_it_is_dropped() {
    // L8-F16 (4): the others wait for the refresh, not for that request.
    let server = Arc::new(FakeServer::default());
    let refreshes = Arc::new(Mutex::new(0));
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    let gate = Mutex::new(Some(gate));
    let counted = Arc::clone(&refreshes);
    let client = HttpClient::new(server, "https://api.example.com").with(BearerAuth::new(
        "stale",
        move || {
            *counted.lock() += 1;
            let gate = gate.lock().take();
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.await.unwrap();
                }
                Ok("fresh".to_owned())
            })
        },
    ));
    let get = || client.execute(HttpRequest::get(client.url("todo/1")));
    block_on(async {
        let (mut first, mut second) = (get(), get());
        std::future::poll_fn(|context| {
            assert!(first.as_mut().poll(context).is_pending());
            assert!(second.as_mut().poll(context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        drop(first);
        open.send(()).unwrap();
        assert_eq!(second.await.unwrap().status(), 200);
    });
    assert_eq!(*refreshes.lock(), 1);
}

#[test]
fn a_failed_refresh_fails_the_requests_waiting_and_the_next_one_tries_again() {
    let server = Arc::new(FakeServer::default());
    let refreshes = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&refreshes);
    let client = HttpClient::new(server, "https://api.example.com").with(BearerAuth::new(
        "stale",
        move || {
            *counted.lock() += 1;
            let first = *counted.lock() == 1;
            Box::pin(async move {
                tokio::task::yield_now().await;
                if first { Err(ServiceError::new("signed out")) } else { Ok("fresh".to_owned()) }
            })
        },
    ));
    let get = || client.execute(HttpRequest::get(client.url("todo/1")));
    let (a, b) = block_on(async { tokio::join!(get(), get()) });
    assert!(a.is_err() && b.is_err());
    assert_eq!(*refreshes.lock(), 1);
    assert_eq!(block_on(get()).unwrap().status(), 200);
}

#[test]
fn a_401_that_arrives_after_a_failed_refresh_starts_another() {
    // U46 review L6: it was handed the failure of a refresh it never waited
    // for.
    let server = Arc::new(FakeServer::default());
    let refreshes = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&refreshes);
    let (open, gate) = tokio::sync::oneshot::channel::<()>();
    let slow = Arc::new(SlowOnce { server, gate: Mutex::new(Some(gate)) });
    let client = HttpClient::new(slow, "https://api.example.com").with(BearerAuth::new(
        "stale",
        move || {
            *counted.lock() += 1;
            let first = *counted.lock() == 1;
            Box::pin(async move {
                if first { Err(ServiceError::new("offline")) } else { Ok("fresh".to_owned()) }
            })
        },
    ));
    let get = || client.execute(HttpRequest::get(client.url("todo/1")));
    block_on(async {
        let mut late = get();
        std::future::poll_fn(|context| {
            assert!(late.as_mut().poll(context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert!(get().await.is_err(), "its own refresh failed");
        open.send(()).unwrap();
        assert_eq!(late.await.unwrap().status(), 200);
    });
    assert_eq!(*refreshes.lock(), 2);
}

/// Answers the first request only once its gate opens.
struct SlowOnce {
    server: Arc<FakeServer>,
    gate: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl HttpService for SlowOnce {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let gate = self.gate.lock().take();
        if let Some(gate) = gate {
            gate.await.unwrap();
        }
        self.server.execute(request).await
    }
}

#[test]
fn a_refresh_through_its_own_client_fails_instead_of_waiting_for_itself() {
    // U46 review L7
    let itself = Arc::new(std::sync::OnceLock::<HttpClient>::new());
    let own = Arc::clone(&itself);
    let client = HttpClient::new(Arc::new(FakeServer::default()), "https://api.example.com").with(
        BearerAuth::new("stale", move || {
            let own = own.get().unwrap().clone();
            Box::pin(async move {
                let answer = own.execute(HttpRequest::get(own.url("token"))).await?;
                Ok(String::from_utf8_lossy(answer.body_bytes()).into_owned())
            })
        }),
    );
    assert!(itself.set(client.clone()).is_ok());
    let failed = block_on(async {
        let get = client.execute(HttpRequest::get(client.url("todo/1")));
        tokio::select! {
            biased;
            answer = get => answer.unwrap_err(),
            () = tokio::task::yield_now() => panic!("it waits for itself"),
        }
    });
    assert!(failed.to_string().contains("without this BearerAuth"), "{failed}");
}

#[test]
fn a_client_whose_base_has_no_origin_says_that_it_sends_no_token() {
    // U46 review M8: every request went out without the token, unsaid.
    for base in ["api.example.com/v1", "https://ada:pw@api.example.com", ""] {
        let error = sent(base, "todos").unwrap_err().to_string();
        assert!(error.contains("has no origin") && !error.contains("pw"), "{base}: {error}");
    }
}

#[test]
fn a_cached_response_belongs_to_the_account_that_got_it() {
    // L8-F16 (3): the next account's request carried the last one's ETag.
    // The cache is added first, and still sees the token.
    let server = Arc::new(FakeServer::default());
    let cache = ResponseCache::new();
    let get = |account: &'static str| {
        let auth = BearerAuth::new(account, || Box::pin(async { Ok("fresh".to_owned()) }));
        let client = HttpClient::new(server.clone(), "https://api.example.com")
            .with(cache.clone())
            .with(auth);
        block_on(client.execute(HttpRequest::get(client.url("todo/1")))).unwrap()
    };
    assert_eq!(get("fresh").status(), 200);
    assert_eq!(get("fresh").body_bytes(), br#"{"title":"Write docs"}"#, "a 304 from the cache");
    assert!(server.seen.lock().last().unwrap().ends_with(" v1"));
    get("other");
    let seen = server.seen.lock().clone();
    assert!(!seen[2].contains("v1"), "the other account's request sends no ETag: {seen:?}");
    cache.clear();
    get("fresh");
    assert!(!server.seen.lock().last().unwrap().contains("v1"), "cleared at sign-out");
}

#[test]
fn a_response_cache_prints_no_access_token() {
    let cache = ResponseCache::new();
    let client = HttpClient::new(Arc::new(FakeServer::default()), "https://api.example.com")
        .with(cache.clone())
        .with(BearerAuth::new("fresh", || Box::pin(async { Ok(String::new()) })));
    let answer = block_on(client.execute(HttpRequest::get(client.url("todo/1")))).unwrap();
    assert_eq!(answer.status(), 200, "the token was right, and the answer is kept");
    let printed = format!("{cache:?} {client:?}");
    assert!(!printed.contains("fresh") && !printed.contains("Bearer"), "{printed}");
}

#[test]
fn a_form_prints_its_fields_and_not_what_was_typed() {
    let schema = Schema::new().field(NAME, []).field(EMAIL, []);
    let mut form = Form::new(&schema);
    form.changes.set(NAME, "zq-marker");
    let printed = format!("{form:?}");
    assert!(!printed.contains("zq-marker"), "{printed}");
    assert!(printed.contains(r#"changed: ["name"]"#) && printed.contains("email"), "{printed}");

    let valid = form.changes.validate().unwrap();
    let printed = format!("{valid:?}");
    assert!(!printed.contains("zq-marker") && printed.contains("name"), "{printed}");
}

#[test]
fn a_response_cache_is_bounded_and_keeps_nothing_marked_no_store() {
    // L8-F16 (3)
    let tagged = |headers: &[(&str, &str)]| {
        let headers = headers.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        HttpResponse::new(200, headers.collect(), b"null".to_vec())
    };
    let server = Arc::new(FakeServer::default());
    let client = HttpClient::new(server.clone(), "https://api.example.com")
        .with(ResponseCache::with_capacity(2))
        .with(BearerAuth::new("fresh", || Box::pin(async { Ok(String::new()) })));
    let revalidated = |path: &str| {
        block_on(client.execute(HttpRequest::get(client.url(path)))).unwrap();
        server.seen.lock().last().unwrap().ends_with(" v1")
    };
    assert_eq!(["a", "b", "a", "c"].map(revalidated), [false, false, true, false]);
    assert_eq!(["a", "b"].map(revalidated), [true, false], "b was used longest ago");

    let secret = Arc::new(Recorder::default());
    secret.answers.lock().extend([
        tagged(&[("ETag", "v1"), ("Cache-Control", "private, No-Store")]),
        tagged(&[("ETag", "v1")]),
        HttpResponse::new(304, vec![], vec![]),
    ]);
    let client = HttpClient::new(secret, "https://api.example.com").with(ResponseCache::new());
    let get = || block_on(client.execute(HttpRequest::get(client.url("pay")))).unwrap().status();
    assert_eq!([get(), get(), get()], [200, 200, 200], "the third is the second's, revalidated");
}

#[test]
fn a_response_cache_is_bounded_in_bytes_too() {
    // U46 review L8: 256 responses of any size.
    let large = || {
        let body = vec![b'0'; ResponseCache::MAX_BYTES / 2];
        HttpResponse::new(200, vec![("ETag".into(), "v1".into())], body)
    };
    let not_modified = || HttpResponse::new(304, vec![], vec![]);
    let server = Arc::new(Recorder::default());
    server.answers.lock().extend([large(), large(), not_modified(), not_modified()]);
    let client = HttpClient::new(server, "https://api.example.com").with(ResponseCache::new());
    let get = |path| block_on(client.execute(HttpRequest::get(client.url(path)))).unwrap();
    assert_eq!([get("a").status(), get("b").status()], [200, 200]);
    assert_eq!(get("b").status(), 200, "the later one is kept");
    assert_eq!(get("a").status(), 304, "the older one made room for it");
}

#[test]
fn the_log_is_bounded_and_records_no_query_or_password() {
    // L8-F16 (3)
    let logging = Logging::new();
    let client = HttpClient::new(Arc::new(Recorder::default()), "https://api.example.com")
        .with(logging.clone());
    let url = "https://ada:hunter2@api.example.com/reset?token=abc#top";
    block_on(client.execute(HttpRequest::get(url))).unwrap();
    assert_eq!(logging.entries(), ["GET https://api.example.com/reset?… -> 200"]);
    block_on(async {
        for page in 0..Logging::KEPT {
            client.execute(HttpRequest::get(client.url(&format!("p/{page}")))).await.unwrap();
        }
    });
    let entries = logging.entries();
    assert_eq!(entries.len(), Logging::KEPT);
    assert_eq!(entries[0], "GET https://api.example.com/p/0 -> 200", "the oldest is dropped");
}

// ---------------------------------------------------------------------
// Background work, operations, state machines
// ---------------------------------------------------------------------

#[test]
fn a_job_waits_for_its_constraints_or_its_longest_delay() {
    let (executor, mut tree, background) = host();
    // The application has run for an hour: the delay counts from now.
    executor.advance(Duration::from_secs(3600));
    let conditions = Arc::new(FixedConditions::new(false, false));
    let work = BackgroundWork::new(&background, conditions.clone(), Duration::from_secs(1));
    let done = Rc::new(Cell::new(0));
    let (a, b) = (Rc::clone(&done), Rc::clone(&done));
    work.schedule(
        "sync",
        Constraints { network: true, ..Constraints::default() },
        move || async move {
            a.set(a.get() + 1);
        },
    );
    work.schedule(
        "backup",
        Constraints {
            charging: true,
            max_delay: Some(Duration::from_secs(30)),
            ..Constraints::default()
        },
        move || async move { b.set(b.get() + 10) },
    );
    settle(&executor, &mut tree);
    assert_eq!(work.waiting(), 2);

    conditions.set_network(true);
    executor.advance(Duration::from_secs(1));
    settle(&executor, &mut tree);
    assert_eq!(work.started(), ["sync"]);

    for _ in 0..28 {
        executor.advance(Duration::from_secs(1));
        settle(&executor, &mut tree);
    }
    assert_eq!(work.started(), ["sync"], "29 seconds after it was scheduled");
    executor.advance(Duration::from_secs(1));
    settle(&executor, &mut tree);
    assert_eq!(work.started(), ["sync", "backup"], "30 seconds, and still no power");
    assert_eq!(done.get(), 11);
}

#[test]
fn a_newer_goal_pre_empts_a_running_operation() {
    let (executor, mut tree, background) = host();
    let operation = Operation::<u32, String>::new("export", background.clone());
    let sleeper = background.clone();
    operation.start("first", move |progress| async move {
        progress.report(10);
        sleeper.sleep(Duration::from_secs(5)).await;
        Ok("first done".to_owned())
    });
    settle(&executor, &mut tree);
    assert_eq!(
        operation.store().get(),
        OperationState::Running { goal: "first".into(), progress: Some(10) }
    );
    operation.start("second", |_| async { Ok("second done".to_owned()) });
    executor.advance(Duration::from_secs(10));
    settle(&executor, &mut tree);
    assert_eq!(operation.store().get(), OperationState::Succeeded("second done".into()));

    let sleeper = background.clone();
    operation.start("third", move |_| async move {
        sleeper.sleep(Duration::from_secs(5)).await;
        Ok(String::new())
    });
    operation.cancel();
    assert_eq!(operation.store().get(), OperationState::Cancelled);
}

// ERR-1
#[test]
fn work_that_fails_leaves_its_own_error_in_the_state() {
    let (executor, mut tree, background) = host();
    let operation = Operation::<u32, String>::new("export", background);
    operation.start("notes.zip", |_| async {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        Err(full.into())
    });
    settle(&executor, &mut tree);
    let OperationState::Failed(error) = operation.store().get() else { panic!("it failed") };
    let kind = error.as_error().downcast_ref().map(std::io::Error::kind);
    assert_eq!(kind, Some(std::io::ErrorKind::StorageFull), "{error:?}");
}

#[test]
fn a_finished_runs_progress_never_reaches_a_newer_run() {
    // L8-F16 (7): work that outlives its run (a thread, say) holds a
    // `Progress` of a run that is over.
    let (executor, mut tree, background) = host();
    let operation = Operation::<u32, String>::new("export", background);
    let kept = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&kept);
    operation.start("first", move |progress| {
        *slot.borrow_mut() = Some(progress);
        std::future::pending()
    });
    operation.start("second", |progress| {
        progress.report(1);
        std::future::pending()
    });
    let first = kept.borrow_mut().take().unwrap();
    first.report(99);
    settle(&executor, &mut tree);
    assert_eq!(
        operation.store().get(),
        OperationState::Running { goal: "second".into(), progress: Some(1) }
    );
}

#[derive(Debug, Clone, PartialEq)]
enum Sync {
    Idle,
    Polling,
}

thread_local! {
    static POLLS: Cell<u32> = const { Cell::new(0) };
}

impl MachineState for Sync {
    type Event = bool;
    fn next(&self, start: &bool) -> Option<Self> {
        Some(if *start { Self::Polling } else { Self::Idle })
    }
    fn name(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Polling => "Polling",
        }
    }
    fn transitions() -> &'static [(&'static str, &'static str, &'static str)] {
        &[("Idle", "start", "Polling"), ("Polling", "stop", "Idle")]
    }
    fn enter(&self, scope: &rustnative_data::StateScope) {
        if *self == Self::Polling {
            let sleeper = scope.background().clone();
            scope.spawn(async move {
                loop {
                    sleeper.sleep(Duration::from_secs(1)).await;
                    POLLS.with(|polls| polls.set(polls.get() + 1));
                }
            });
        }
    }
}

#[test]
fn leaving_a_state_cancels_the_work_it_started() {
    let (executor, mut tree, background) = host();
    let mut machine = StateMachine::new(Sync::Idle, Some(background));
    assert!(machine.send(&true));
    for _ in 0..3 {
        settle(&executor, &mut tree);
        executor.advance(Duration::from_secs(1));
    }
    settle(&executor, &mut tree);
    let polled = POLLS.with(Cell::get);
    assert!(polled >= 2, "{polled}");
    assert!(machine.send(&false));
    for _ in 0..3 {
        executor.advance(Duration::from_secs(1));
        settle(&executor, &mut tree);
    }
    assert_eq!(POLLS.with(Cell::get), polled, "no polling once idle");
    assert!(StateMachine::<Sync>::to_mermaid().contains("Polling --> Idle : stop"));
}

/// A machine whose declaration has a state nothing leads to, and two
/// transitions from one state on one event.
#[derive(Debug, Clone, PartialEq)]
struct Misdeclared;

impl MachineState for Misdeclared {
    type Event = ();
    fn next(&self, (): &()) -> Option<Self> {
        None
    }
    fn name(&self) -> &'static str {
        "Idle"
    }
    fn transitions() -> &'static [(&'static str, &'static str, &'static str)] {
        &[
            ("Idle", "start", "Busy"),
            ("Busy", "stop", "Idle"),
            ("Busy", "stop", "Failed"),
            ("Paused", "resume", "Busy"),
        ]
    }
}

#[test]
fn a_machine_reports_its_unreachable_states_and_dead_transitions() {
    // L8.7
    assert_eq!(StateMachine::<Sync>::check(&Sync::Idle), []);
    assert_eq!(
        StateMachine::check(&Misdeclared),
        [
            MachineProblem::Unreachable { state: "Paused" },
            MachineProblem::Dead { from: "Busy", event: "stop", to: "Failed" },
            MachineProblem::Dead { from: "Paused", event: "resume", to: "Busy" },
        ]
    );
}

#[test]
fn the_portable_decoder_downscales_keeping_the_aspect_ratio() {
    let mut ppm = b"P6\n4 2\n255\n".to_vec();
    for pixel in 0..8_u8 {
        ppm.extend_from_slice(&[pixel * 10, 0, 0]);
    }
    let image = PortableDecoder.decode(&ppm, Some((2, 2))).unwrap();
    assert_eq!((image.width(), image.height()), (2, 1));
    assert_eq!(&image.pixels()[..4], &[0, 0, 0, 255]);
    assert!(PortableDecoder.decode(b"GIF89a", None).is_err());
}
