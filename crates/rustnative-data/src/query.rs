//! Queries: typed, keyed, cached asynchronous data (`PLAN.md` Milestone 47,
//! `C29`, `C30`).
//!
//! A component asks a [`QueryClient`] for a [`Query`] and gets back a
//! [`QueryState`] — an exhaustive type it must match: loading, empty,
//! failed, succeeded, or showing a stale value while it refreshes. The
//! client does the rest:
//!
//! - **Caching by key.** A result is kept under its [`QueryKey`] and shared
//!   by every component that asks for the same key.
//! - **Deduplication.** One key has at most one request in flight, however
//!   many components ask.
//! - **Two lifetimes.** A result is *fresh* for its stale time and *kept*
//!   for its retention (garbage-collection) time after its last observer
//!   leaves. A stale result is still shown — as
//!   [`QueryState::Refreshing`] — while it is fetched again
//!   (stale-while-revalidate).
//! - **Revalidation as policy** ([`Revalidate`]): when a component first
//!   observes the key, when the window regains focus
//!   ([`QueryClient::window_focused`]), when the network returns
//!   ([`QueryClient::set_online`]), and on an interval.
//! - **Retries** with exponential backoff and jitter; the jitter comes from
//!   a seeded generator, so under a [`rustnative_core::ManualExecutor`] a
//!   test sees the same delays every run.
//! - **Hierarchical invalidation.** [`QueryClient::invalidate`] marks every
//!   key under a prefix stale, and refetches the observed ones. One that
//!   arrives while a fetch is in flight is not lost: that fetch may have
//!   read the server before the change, so its result stays stale and is
//!   fetched again (`L8-F13`). Nor does a fetch's result replace data
//!   written ([`QueryClient::set_data`], an optimistic update) since the
//!   fetch began: the query is asked again, once an optimistic update is
//!   settled. What a [`Query::local`] fetch itself invalidates or writes
//!   under its own key counts as part of its answer, so it does not ask
//!   again forever.
//! - **Cancellation when unobserved.** A fetch nobody observes any more is
//!   cancelled, and the entry is collected after its retention time.
//! - **Structural sharing.** A result equal to the cached one keeps the
//!   cached value's identity, so no component re-renders for it.
//! - **Eviction.** Data is collected with its query whatever is pending on it:
//!   an optimistic update belongs to its mutation, and is made again on the
//!   next answer.
//! - **Pagination** ([`Query::infinite`], [`QueryClient::fetch_next_page`]).
//! - **Batching** of colocated requirements ([`crate::BatchLoader`]).
//!
//! # Which tree does the work
//!
//! A client belongs to no component tree, and has no thread: its fetches,
//! timers and mutations run as tasks of the trees that use it, and a tree
//! ends its tasks with itself. A tree is *attached* to the client from its
//! first use of it ([`QueryClient::use_query`], [`QueryClient::prefetch`],
//! [`QueryClient::bind`]) until it ends. Several can be, a window each.
//!
//! - New work runs in the tree that used the client last.
//! - When a tree ends, its observers go with it, and everything it ran for
//!   the client moves, in one step, to the tree that used the client last
//!   before it: a fetch that is still observed is started again, timers are
//!   set again, and the mutation being sent goes on where it was, so it is
//!   not sent twice for this.
//! - When the last tree ends, nothing runs. What is cached stays, without a
//!   retention time; mutations made are stored. The mutation being sent is
//!   cancelled, and stays in the queue. The next tree to attach starts the
//!   timers and sends the queue: that mutation again, under the same key.
//!
//! # Example
//!
//! ```
//! use std::rc::Rc;
//!
//! use rustnative_core::{Component, ComponentContext, Event, Node};
//! use rustnative_data::{Query, QueryClient, QueryError, QueryState};
//!
//! struct Todos;
//! impl Component for Todos {
//!     type Props = ();
//!     type Message = ();
//!     fn new((): ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, (): ()) {}
//!     fn view(&self) -> Node { Node::column("todos", []) }
//!     fn update(&mut self, _: Event) {}
//!     fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
//!         let client = context.scoped::<QueryClient>().expect("provided by the root");
//!         let query = Query::new(["todos"], || async {
//!             Ok::<_, QueryError>(vec!["write the docs".to_owned()])
//!         })
//!         .empty_when(Vec::is_empty);
//!         match client.use_query(context, query) {
//!             QueryState::Loading => Node::label("status", "Loading…"),
//!             QueryState::Empty => Node::label("status", "Nothing to do"),
//!             QueryState::Failure(error) => Node::label("status", error.message),
//!             QueryState::Success(todos) | QueryState::Refreshing(todos) => Node::column(
//!                 "todos",
//!                 todos.iter().enumerate().map(|(index, todo)| {
//!                     Node::label(format!("todo-{index}"), todo.clone())
//!                 }),
//!             ),
//!         }
//!     }
//! }
//! ```

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::Poll;
use std::time::Duration;

use rustnative_core::{Background, ComponentContext, ComponentId, Store, TaskHandle};

/// A boxed future that stays on the UI thread.
pub type LocalFuture<T> = Pin<Box<dyn Future<Output = T>>>;

pub(crate) type Erased = Rc<dyn Any>;
type Fetch = Rc<dyn Fn(&Background, Option<Erased>) -> LocalFuture<Result<Erased, QueryError>>>;
/// Loads the next page, and says whether there is one.
type More = (Fetch, fn(&dyn Any) -> bool);

/// A query's identity: a path of parts, so keys form a hierarchy that
/// [`QueryClient::invalidate`] can address by prefix.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct QueryKey(Vec<String>);

impl QueryKey {
    /// A key made of `parts`.
    pub fn new<S: Into<String>>(parts: impl IntoIterator<Item = S>) -> Self {
        Self(parts.into_iter().map(Into::into).collect())
    }

    /// Its parts.
    #[must_use]
    pub fn parts(&self) -> &[String] {
        &self.0
    }

    /// Whether `prefix`'s parts begin this key's.
    #[must_use]
    pub fn starts_with(&self, prefix: &Self) -> bool {
        self.0.starts_with(&prefix.0)
    }
}

impl fmt::Display for QueryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("/"))
    }
}

impl<const N: usize> From<[&str; N]> for QueryKey {
    fn from(parts: [&str; N]) -> Self {
        Self::new(parts)
    }
}

impl From<&str> for QueryKey {
    fn from(part: &str) -> Self {
        Self::new([part])
    }
}

impl From<Vec<String>> for QueryKey {
    fn from(parts: Vec<String>) -> Self {
        Self(parts)
    }
}

/// Why a query failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    /// What went wrong, for the person using the application.
    pub message: String,
    /// Whether trying again might succeed (a timeout, say, but not a 404).
    pub retryable: bool,
}

impl QueryError {
    /// A failure worth retrying.
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), retryable: true }
    }

    /// A failure retrying cannot fix.
    pub fn fatal(message: impl Into<String>) -> Self {
        Self { message: message.into(), retryable: false }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QueryError {}

impl From<rustnative_core::ServiceError> for QueryError {
    fn from(error: rustnative_core::ServiceError) -> Self {
        Self::new(error.to_string())
    }
}

/// What a component sees of a query; it must handle every case (`C29`).
#[derive(Debug, Clone, PartialEq)]
pub enum QueryState<T> {
    /// Nothing to show yet: the first fetch is under way.
    Loading,
    /// The fetch succeeded with nothing in it (see [`Query::empty_when`]).
    Empty,
    /// The fetch failed and there is no earlier value to show. (When there
    /// is one, it keeps being shown, as [`Self::Success`].)
    Failure(QueryError),
    /// The value, fresh or stale.
    Success(T),
    /// A stale value, shown while a fresh one is fetched.
    Refreshing(T),
}

impl<T> QueryState<T> {
    /// The value, if there is one to show.
    #[must_use]
    pub fn data(&self) -> Option<&T> {
        match self {
            Self::Success(data) | Self::Refreshing(data) => Some(data),
            _ => None,
        }
    }
}

/// When a query is fetched again (`C30`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revalidate {
    /// When a component starts observing a stale result.
    pub on_mount: bool,
    /// When the window regains focus ([`QueryClient::window_focused`]).
    pub on_focus: bool,
    /// When the network returns ([`QueryClient::set_online`]).
    pub on_reconnect: bool,
    /// Every this often, while observed.
    pub interval: Option<Duration>,
}

impl Default for Revalidate {
    fn default() -> Self {
        Self { on_mount: true, on_focus: true, on_reconnect: true, interval: None }
    }
}

#[derive(Debug, Clone, Copy)]
struct Options {
    stale: Duration,
    retain: Duration,
    retries: u32,
    retry_delay: Duration,
    revalidate: Revalidate,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            stale: Duration::ZERO,
            retain: Duration::from_secs(300),
            retries: 3,
            retry_delay: Duration::from_millis(500),
            revalidate: Revalidate::default(),
        }
    }
}

/// A request for data: its key, how to fetch it, and its policies.
pub struct Query<D> {
    key: QueryKey,
    fetch: Fetch,
    more: Option<More>,
    options: Options,
    empty: Option<fn(&D) -> bool>,
}

impl<D> fmt::Debug for Query<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query").field("key", &self.key).finish_non_exhaustive()
    }
}

fn erase<D: 'static>(data: D) -> Erased {
    Rc::new(data)
}

impl<D: PartialEq + 'static> Query<D> {
    /// A query for `key`, fetched by `fetch` on the executor — off the UI
    /// thread.
    pub fn new<F, Fut>(key: impl Into<QueryKey>, fetch: F) -> Self
    where
        F: Fn() -> Fut + 'static,
        Fut: Future<Output = Result<D, QueryError>> + Send + 'static,
        D: Send,
    {
        let fetch: Fetch = Rc::new(move |background, _| {
            let running = offloaded(background.clone(), fetch());
            Box::pin(async move { running.await.map(erase) })
        });
        Self { key: key.into(), fetch, more: None, options: Options::default(), empty: None }
    }

    /// A query whose fetch runs on the UI thread — for a fetch that awaits
    /// UI-thread work itself, such as a [`crate::BatchLoader`].
    pub fn local<F, Fut>(key: impl Into<QueryKey>, fetch: F) -> Self
    where
        F: Fn() -> Fut + 'static,
        Fut: Future<Output = Result<D, QueryError>> + 'static,
    {
        let fetch: Fetch = Rc::new(move |_, _| {
            let running = fetch();
            Box::pin(async move { running.await.map(erase) })
        });
        Self { key: key.into(), fetch, more: None, options: Options::default(), empty: None }
    }

    /// How long a result is fresh (default: zero — stale at once, so it is
    /// revalidated whenever the policy says).
    #[must_use]
    pub fn stale_time(mut self, stale: Duration) -> Self {
        self.options.stale = stale;
        self
    }

    /// How long a result is kept once nothing observes it (default: five
    /// minutes).
    #[must_use]
    pub fn retain_time(mut self, retain: Duration) -> Self {
        self.options.retain = retain;
        self
    }

    /// How many times a retryable failure is retried (default: 3), the
    /// first after `delay`, each later one after twice the one before,
    /// each lengthened by up to half again at random.
    #[must_use]
    pub fn retries(mut self, retries: u32, delay: Duration) -> Self {
        self.options.retries = retries;
        self.options.retry_delay = delay;
        self
    }

    /// When the result is fetched again.
    #[must_use]
    pub fn revalidate(mut self, revalidate: Revalidate) -> Self {
        self.options.revalidate = revalidate;
        self
    }

    /// Which results are [`QueryState::Empty`] rather than
    /// [`QueryState::Success`].
    #[must_use]
    pub fn empty_when(mut self, empty: fn(&D) -> bool) -> Self {
        self.empty = Some(empty);
        self
    }

    /// Its key.
    #[must_use]
    pub fn key(&self) -> &QueryKey {
        &self.key
    }
}

/// One page of an [`Query::infinite`] query, as its fetch returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<I, C> {
    /// The page's items.
    pub items: Vec<I>,
    /// Where the next page starts, or `None` after the last.
    pub next: Option<C>,
}

/// Every page an [`Query::infinite`] query has loaded so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pages<I, C> {
    /// The items of every loaded page, in order.
    pub items: Vec<I>,
    /// Where the next page starts, or `None` when all are loaded.
    pub next: Option<C>,
    /// How many pages are loaded.
    pub pages: usize,
}

impl<I, C> Query<Pages<I, C>>
where
    I: Clone + PartialEq + Send + 'static,
    C: Clone + PartialEq + Send + 'static,
{
    /// A paginated query: `fetch_page(None)` loads the first page, and
    /// [`QueryClient::fetch_next_page`] loads each next one from the cursor
    /// the page before returned. Fetching it again loads as many pages as
    /// were loaded, one after another from the first, and shows them once
    /// the last has arrived (`L8-F16`).
    pub fn infinite<F, Fut>(key: impl Into<QueryKey>, fetch_page: F) -> Self
    where
        F: Fn(Option<C>) -> Fut + 'static,
        Fut: Future<Output = Result<Page<I, C>, QueryError>> + Send + 'static,
    {
        let fetch_page = Rc::new(fetch_page);
        let again = Rc::clone(&fetch_page);
        let fetch: Fetch = Rc::new(move |background, current| {
            let loaded = current
                .and_then(|current| current.downcast_ref::<Pages<I, C>>().map(|all| all.pages))
                .unwrap_or(0);
            let background = background.clone();
            let fetch_page = Rc::clone(&again);
            Box::pin(async move {
                let mut all = Pages { items: Vec::new(), next: None, pages: 0 };
                loop {
                    let page = offloaded(background.clone(), fetch_page(all.next.take())).await?;
                    all.items.extend(page.items);
                    all.next = page.next;
                    all.pages += 1;
                    if all.next.is_none() || all.pages >= loaded {
                        return Ok(erase(all));
                    }
                }
            })
        });
        // ponytail: each page copies the items loaded so far; a persistent
        // list would make appending O(page) if lists grow to many thousands.
        let more: Fetch = Rc::new(move |background, current| {
            let loaded = current
                .and_then(|current| current.downcast_ref::<Pages<I, C>>().cloned())
                .unwrap_or(Pages { items: Vec::new(), next: None, pages: 0 });
            // Without a cursor (the data was replaced meanwhile) there is no
            // next page, and `None` would ask for the first one again.
            let next = loaded.next.clone();
            let running = next.map(|next| offloaded(background.clone(), fetch_page(Some(next))));
            Box::pin(async move {
                let Some(running) = running else { return Ok(erase(loaded)) };
                let page = running.await?;
                let mut all = loaded;
                all.items.extend(page.items);
                all.next = page.next;
                all.pages += 1;
                Ok(erase(all))
            })
        });
        Self {
            key: key.into(),
            fetch,
            more: Some((more, probe_pages::<I, C>)),
            options: Options::default(),
            empty: None,
        }
    }
}

/// Runs the future `make` returns; a panic in either is an `Err` with its
/// message.
pub(crate) async fn caught<F>(make: impl FnOnce() -> F) -> Result<F::Output, String>
where
    F: Future + Unpin,
{
    fn catch<R>(run: impl FnOnce() -> R) -> Result<R, String> {
        rustnative_core::panic::catch(true, run)
            .map_err(|panic| rustnative_core::panic::panic_message(&*panic))
    }
    let mut running = catch(make)?;
    std::future::poll_fn(move |context| match catch(|| Pin::new(&mut running).poll(context)) {
        Ok(polled) => polled.map(Ok),
        Err(panic) => Poll::Ready(Err(panic)),
    })
    .await
}

/// Runs a fetch off the UI thread. Where the executor ends before the fetch
/// does, there is no answer: this waits for the end of its tree, which hands
/// the fetch to the next one ([`QueryClient::detach`]).
async fn offloaded<T: Send + 'static>(
    background: Background,
    fetch: impl Future<Output = Result<T, QueryError>> + Send + 'static,
) -> Result<T, QueryError> {
    // The fetch's own panics are caught inside, and twice, as dropping it can
    // panic too; so is one of the executor, which may be the application's.
    // What is left is work that was dropped.
    let fetch = caught(move || Box::pin(caught(move || Box::pin(fetch))));
    let running = rustnative_core::panic::catch(true, || background.offload(fetch));
    let running = running.map_err(|panic| {
        QueryError::fatal(format!(
            "the fetch could not be started: {}",
            rustnative_core::panic::panic_message(&*panic)
        ))
    })?;
    match caught(move || running).await {
        Ok(Ok(Ok(answer))) => answer,
        Ok(Ok(Err(panic)) | Err(panic)) => Err(panicked(&panic)),
        Err(_dropped) => std::future::pending().await,
    }
}

fn panicked(panic: &str) -> QueryError {
    QueryError::fatal(format!("the fetch panicked: {panic}"))
}

/// The observable part of one cached query.
#[derive(Clone, Default)]
pub(crate) struct Slot {
    pub(crate) data: Option<Erased>,
    pub(crate) error: Option<QueryError>,
    pub(crate) fetching: bool,
    pub(crate) loading_more: bool,
}

/// Everything a [`QueryClient`] shows: its cached results and its
/// mutations' progress. Read slices of it with
/// [`ComponentContext::select`] on [`QueryClient::store`].
#[derive(Default)]
pub struct Cache {
    pub(crate) slots: HashMap<QueryKey, Slot>,
    pub(crate) mutations: crate::mutation::MutationStatus,
    /// How often the owner changed ([`QueryClient::set_owner`]): part of what
    /// a query's component observes, so every one renders again.
    pub(crate) owners: u64,
    pub(crate) held_up: Option<crate::mutation::HeldUp>,
    pub(crate) waiting: Vec<crate::mutation::Waiting>,
}

impl Cache {
    /// The mutations' progress.
    #[must_use]
    pub fn mutations(&self) -> crate::mutation::MutationStatus {
        self.mutations
    }

    /// The oldest queued mutation that does not wait for one without a handler
    /// ([`Self::waiting`]), when sending it has failed: the ones after it
    /// wait. `None` again once it has left the queue: accepted, rejected,
    /// expired, [discarded](QueryClient::discard), or sent by another
    /// process. So it is, too, once another process has made it one of a kind
    /// without a handler here ([`QueryClient::rename_mutation`]). It is
    /// one of [`QueryClient::unhandled_mutations`] then, and if its handler is
    /// registered here later, it is sent at once, without the delay that had
    /// grown.
    ///
    /// It is as of the last look at the queue. While no window uses the
    /// client, registering a handler is not one: until a window uses it again,
    /// or the queue is changed, an older mutation may have become one that can
    /// be sent.
    #[must_use]
    pub fn held_up(&self) -> Option<&crate::mutation::HeldUp> {
        self.held_up.as_ref()
    }

    /// The queued mutations that wait for one this client has no handler for,
    /// and for which, oldest first. [`QueryClient::unhandled_mutations`] lists
    /// that one, unless another client of this process sends it. Those that
    /// wait for the one that is [held up](Self::held_up), or for their turn,
    /// are not in it.
    #[must_use]
    pub fn waiting(&self) -> &[crate::mutation::Waiting] {
        &self.waiting
    }

    /// Whether `key` is loading its next page.
    #[must_use]
    pub fn loading_more(&self, key: &QueryKey) -> bool {
        self.slots.get(key).is_some_and(|slot| slot.loading_more)
    }
}

/// How often a query was invalidated and its data written, other than by a
/// fetch. A fetch compares what it was when it asked the server with what it
/// is on settling: a difference means the answer may be older than the
/// change (`L8-F13`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Changes {
    invalidations: u64,
    writes: u64,
}

/// The bookkeeping behind one cached query.
struct Meta {
    fetch: Fetch,
    more: Option<More>,
    same: fn(&dyn Any, &dyn Any) -> bool,
    options: Options,
    fetched_at: Option<Duration>,
    invalidated: bool,
    /// Whether `fetch` is from before the owner changed: it may ask with the
    /// previous person's credentials, so it is not used again.
    outdated: bool,
    changes: Changes,
    /// Whether a next page that was asked for is still to be loaded, once
    /// the pages before it have been.
    wants_page: bool,
    observers: HashMap<ObserverId, u32>,
    known: HashSet<ObserverId>,
    fetching: Option<Running>,
    interval: Option<Timer>,
    retention: Option<Timer>,
}

/// An observing component: ids repeat from one tree to the next, so its
/// tree's attachment is part of who it is.
type ObserverId = (AttachmentId, ComponentId);

/// Tells one attachment from every other, earlier ones included.
pub(crate) type AttachmentId = u64;

/// A timer, and the attachment whose tree runs it.
pub(crate) struct Timer {
    pub(crate) attachment: AttachmentId,
    pub(crate) task: TaskHandle,
}

/// The fetch in flight for a key.
struct Running {
    /// Tells it from a later one.
    id: u64,
    attachment: AttachmentId,
    /// Whether it loads the next page.
    more: bool,
    /// `None` while it is being spawned.
    task: Option<TaskHandle>,
}

impl Running {
    fn cancel(self) {
        if let Some(task) = self.task {
            task.cancel();
        }
    }
}

/// A tree that uses the client, for as long as it runs its tasks.
struct Attachment {
    id: AttachmentId,
    background: Background,
}

/// Lives in a task of an attached tree, which is dropped when the tree ends,
/// or at once when it already has: the one thing that ends an attachment.
/// What the tree ran for the client is cleared from here, and nowhere else,
/// so no state waits for a task that is gone (U46 review M4, N2-N4).
struct Attached {
    client: Weak<Inner>,
    id: AttachmentId,
}

impl Drop for Attached {
    fn drop(&mut self) {
        if let Some(inner) = self.client.upgrade() {
            QueryClient { inner }.detach(self.id);
        }
    }
}

impl Meta {
    fn new<D: PartialEq + 'static>(query: &Query<D>) -> Self {
        Self {
            fetch: Rc::clone(&query.fetch),
            more: query.more.clone(),
            same: same::<D>,
            options: query.options,
            fetched_at: None,
            invalidated: false,
            outdated: false,
            changes: Changes::default(),
            wants_page: false,
            observers: HashMap::new(),
            known: HashSet::new(),
            fetching: None,
            interval: None,
            retention: None,
        }
    }

    fn observed(&self) -> bool {
        !self.known.is_empty()
    }
}

fn same<D: PartialEq + 'static>(old: &dyn Any, new: &dyn Any) -> bool {
    matches!((old.downcast_ref::<D>(), new.downcast_ref::<D>()), (Some(old), Some(new)) if old == new)
}

pub(crate) struct Inner {
    pub(crate) cache: Store<Cache>,
    meta: RefCell<HashMap<QueryKey, Meta>>,
    /// The timers collecting data set under keys no query has asked for.
    unclaimed: RefCell<HashMap<QueryKey, Timer>>,
    /// The trees that use the client; the one that did last is last.
    attachments: RefCell<Vec<Attachment>>,
    attached: Cell<AttachmentId>,
    random: Cell<u64>,
    fetches: Cell<u64>,
    /// The key whose fetch is being polled now.
    polling: RefCell<Option<QueryKey>>,
    pub(crate) mutations: RefCell<crate::mutation::Mutations>,
    /// The disk caches of the image loaders made with the client, one for
    /// each directory.
    images: RefCell<Vec<crate::image::Disk>>,
}

/// The cache of queries and the runner of mutations; see the [module
/// documentation](self).
///
/// Clones share one cache. A client is provided to the components that use
/// it with [`ComponentContext::provide_scoped`] — usually by a window's
/// root, for a window-wide cache.
#[derive(Clone)]
pub struct QueryClient {
    pub(crate) inner: Rc<Inner>,
}

impl PartialEq for QueryClient {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}

impl fmt::Debug for QueryClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueryClient")
            .field("queries", &self.inner.meta.borrow().len())
            .finish_non_exhaustive()
    }
}

impl Default for QueryClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Keeps a component counted as an observer of a key for as long as the
/// selection that holds it is alive — that is, until the component renders
/// again or unmounts.
struct Observer {
    client: Weak<Inner>,
    key: QueryKey,
    id: ObserverId,
}

impl Drop for Observer {
    fn drop(&mut self) {
        let Some(inner) = self.client.upgrade() else { return };
        let client = QueryClient { inner };
        let released = {
            let Ok(mut meta) = client.inner.meta.try_borrow_mut() else { return };
            let Some(entry) = meta.get_mut(&self.key) else { return };
            let Some(count) = entry.observers.get_mut(&self.id) else { return };
            *count = count.saturating_sub(1);
            *count == 0
        };
        if released {
            // Decided after the render that dropped this: the component
            // may be observing again already.
            let key = self.key.clone();
            let id = self.id;
            let settle = client.clone();
            match client.background_of(id.0) {
                // If its tree ends first, the observer goes with it.
                Some(background) => {
                    background.spawn_local(async move { settle.settle_observer(&key, id) });
                }
                // It did already, or before this was rendered.
                None => settle.settle_observer(&key, id),
            }
        }
    }
}

/// Marks a key's fetch as the one being polled, while it is.
struct Polling<'a>(&'a RefCell<Option<QueryKey>>);

impl Drop for Polling<'_> {
    fn drop(&mut self) {
        *self.0.borrow_mut() = None;
    }
}

impl QueryClient {
    /// An empty client.
    #[must_use]
    pub fn new() -> Self {
        Self::with_seed(0x9E37_79B9_7F4A_7C15)
    }

    /// An empty client whose retry jitter comes from `seed`.
    #[must_use]
    pub fn with_seed(seed: u64) -> Self {
        Self {
            inner: Rc::new(Inner {
                cache: Store::new("queries", Cache::default()),
                meta: RefCell::new(HashMap::new()),
                unclaimed: RefCell::new(HashMap::new()),
                attachments: RefCell::new(Vec::new()),
                attached: Cell::new(0),
                random: Cell::new(seed.max(1)),
                fetches: Cell::new(0),
                polling: RefCell::new(None),
                mutations: RefCell::new(crate::mutation::Mutations::default()),
                images: RefCell::new(Vec::new()),
            }),
        }
    }

    /// The store behind the client: select slices of it to observe
    /// mutations' progress.
    #[must_use]
    pub fn store(&self) -> &Store<Cache> {
        &self.inner.cache
    }

    /// How many fetches the client has started — what a test counts to see
    /// deduplication and caching at work.
    #[must_use]
    pub fn fetch_count(&self) -> u64 {
        self.inner.fetches.get()
    }

    /// The tree of `background` uses the client now: its attachment. (One
    /// that has ended is refused: the attachment has ended when this
    /// returns.)
    pub(crate) fn attach(&self, background: Background) -> AttachmentId {
        let (id, first, tree) = {
            let mut attachments = self.inner.attachments.borrow_mut();
            if let Some(at) = attachments.iter().position(|one| one.background == background) {
                let used = attachments.remove(at);
                let id = used.id;
                attachments.push(used);
                return id;
            }
            let id = self.inner.attached.get() + 1;
            self.inner.attached.set(id);
            let tree = background.clone();
            attachments.push(Attachment { id, background });
            (id, attachments.len() == 1, tree)
        };
        let attached = Attached { client: Rc::downgrade(&self.inner), id };
        // Nothing is borrowed: a tree that has ended drops this right here.
        tree.spawn_upkeep(async move {
            let _attached = attached;
            std::future::pending::<()>().await;
        });
        if first && self.background_of(id).is_some() {
            self.resume();
        }
        id
    }

    /// Starts what waits for a tree: the timers of what nobody observes, and
    /// the queue.
    fn resume(&self) {
        let set = self.inner.cache.read(|cache| cache.slots.keys().cloned().collect::<Vec<_>>());
        for key in set {
            self.collect_if_unclaimed(&key);
        }
        let kept = {
            let meta = self.inner.meta.borrow();
            let kept = meta.iter().filter(|(_, entry)| !entry.observed());
            kept.map(|(key, _)| key.clone()).collect::<Vec<_>>()
        };
        for key in kept {
            self.schedule_retention(&key);
        }
        self.advance();
    }

    /// The tree of attachment `id` has ended. In one step, what it ran for
    /// the client goes on in the tree that used the client last before it,
    /// or, without one, waits for the next.
    fn detach(&self, id: AttachmentId) {
        let ended = {
            let mut attachments = self.inner.attachments.borrow_mut();
            let Some(at) = attachments.iter().position(|one| one.id == id) else { return };
            attachments.remove(at)
        };
        let (mut left, mut cut, mut timed) = (Vec::new(), Vec::new(), Vec::new());
        for (key, entry) in self.inner.meta.borrow_mut().iter_mut() {
            let was_observed = entry.observed();
            entry.observers.retain(|(attachment, _), _| *attachment != id);
            entry.known.retain(|(attachment, _)| *attachment != id);
            if was_observed && !entry.observed() {
                left.push(key.clone());
            }
            if let Some(fetch) = entry.fetching.take_if(|fetch| fetch.attachment == id) {
                cut.push((key.clone(), fetch.more));
            }
            let interval = entry.interval.take_if(|timer| timer.attachment == id);
            let retention = entry.retention.take_if(|timer| timer.attachment == id);
            if interval.is_some() || retention.is_some() {
                timed.push(key.clone());
            }
        }
        let unclaimed = {
            let mut unclaimed = self.inner.unclaimed.borrow_mut();
            let mut keys = Vec::new();
            unclaimed.retain(|key, timer| {
                if timer.attachment == id {
                    keys.push(key.clone());
                }
                timer.attachment != id
            });
            keys
        };
        for (key, more) in cut {
            self.update_slot(&key, |slot| {
                slot.fetching = false;
                slot.loading_more = false;
            });
            if self.observes(&key) {
                self.start_fetch(&key, more);
            } else {
                timed.push(key);
            }
        }
        for key in left {
            self.unobserved(&key);
        }
        for key in timed {
            if self.observes(&key) {
                self.start_interval(&key);
            } else {
                self.schedule_retention(&key);
            }
        }
        for key in unclaimed {
            self.collect_if_unclaimed(&key);
        }
        self.mutations_detached(id);
        // Last, with nothing borrowed: it may be all that keeps the tree's
        // executors.
        drop(ended);
    }

    /// Where new work runs: the tree that used the client last.
    pub(crate) fn current(&self) -> Option<(AttachmentId, Background)> {
        let attachments = self.inner.attachments.borrow();
        attachments.last().map(|one| (one.id, one.background.clone()))
    }

    pub(crate) fn background(&self) -> Option<Background> {
        self.current().map(|(_, background)| background)
    }

    fn background_of(&self, id: AttachmentId) -> Option<Background> {
        let attachments = self.inner.attachments.borrow();
        attachments.iter().find(|one| one.id == id).map(|one| one.background.clone())
    }

    fn observes(&self, key: &QueryKey) -> bool {
        self.inner.meta.borrow().get(key).is_some_and(Meta::observed)
    }

    pub(crate) fn update_slot(&self, key: &QueryKey, change: impl FnOnce(&mut Slot) + 'static) {
        let key = key.clone();
        self.inner.cache.update(move |cache| change(cache.slots.entry(key).or_default()));
    }

    /// The data cached under `key`, if it is a `D`.
    #[must_use]
    pub fn data<D: 'static>(&self, key: &QueryKey) -> Option<Rc<D>> {
        self.inner.cache.read(|cache| {
            cache.slots.get(key).and_then(|slot| slot.data.clone()).and_then(|d| d.downcast().ok())
        })
    }

    /// Replaces the data cached under `key` with `data` — as a mutation's
    /// optimistic update does. A fetch in flight does not replace it: its
    /// answer may be older, so the query is asked again when that fetch
    /// settles. Data set under a key no query asks for is kept for the
    /// default retention time.
    pub fn set_data<D: 'static>(&self, key: &QueryKey, data: D) {
        self.set_erased(key, Some(erase(data)));
        self.collect_if_unclaimed(key);
    }

    pub(crate) fn set_erased(&self, key: &QueryKey, data: Option<Erased>) {
        if !self.is_polling(key)
            && let Some(entry) = self.inner.meta.borrow_mut().get_mut(key)
        {
            entry.changes.writes += 1;
        }
        self.update_slot(key, move |slot| slot.data = data);
    }

    /// Drops the data under `key` after the default retention time, unless a
    /// query has asked for it by then (and collects it by its own).
    fn collect_if_unclaimed(&self, key: &QueryKey) {
        if self.contains(key) {
            return;
        }
        let Some((attachment, background)) = self.current() else { return };
        let client = self.clone();
        let set = key.clone();
        let sleeper = background.clone();
        let task = background.spawn_upkeep(async move {
            sleeper.sleep(Options::default().retain).await;
            client.inner.unclaimed.borrow_mut().remove(&set);
            if !client.contains(&set) {
                client.inner.cache.update(move |cache| {
                    cache.slots.remove(&set);
                });
            }
        });
        let timer = Timer { attachment, task };
        let previous = self.inner.unclaimed.borrow_mut().insert(key.clone(), timer);
        if let Some(previous) = previous {
            previous.task.cancel();
        }
    }

    pub(crate) fn erased(&self, key: &QueryKey) -> Option<Erased> {
        self.inner.cache.read(|cache| cache.slots.get(key).and_then(|slot| slot.data.clone()))
    }

    /// Asks for `query` on behalf of the component rendering with
    /// `context`, which re-renders when what it sees changes.
    pub fn use_query<D, M>(
        &self,
        context: &mut ComponentContext<'_, M>,
        query: Query<D>,
    ) -> QueryState<Rc<D>>
    where
        D: PartialEq + 'static,
        M: Send + 'static,
    {
        let id = (self.attach(context.background()), context.component_id());
        let (start, replaced) = {
            let mut meta = self.inner.meta.borrow_mut();
            let entry = meta.entry(query.key.clone()).or_insert_with(|| Meta::new(&query));
            // The latest render's fetch is the one used from now on.
            let replaced = (
                std::mem::replace(&mut entry.fetch, query.fetch),
                std::mem::replace(&mut entry.more, query.more),
            );
            entry.options = query.options;
            if let Some(retention) = entry.retention.take() {
                retention.task.cancel();
            }
            *entry.observers.entry(id).or_insert(0) += 1;
            let outdated = std::mem::take(&mut entry.outdated);
            (entry.known.insert(id) || outdated, replaced)
        };
        // The application's closures: dropped with nothing borrowed.
        drop(replaced);
        let (key, empty) = (query.key, query.empty);
        if start {
            self.mounted(&key);
        }
        let observer = Observer { client: Rc::downgrade(&self.inner), key: key.clone(), id };
        let (state, _) = context.select(&self.inner.cache, move |cache| {
            let _keep = &observer;
            (state_of::<D>(cache.slots.get(&key), empty), cache.owners)
        });
        state
    }

    /// Fetches `query` ahead of need, so a component that asks for it later
    /// finds it cached.
    pub fn prefetch<D: PartialEq + 'static>(&self, background: &Background, query: &Query<D>) {
        let attachment = self.attach(background.clone());
        let key = query.key.clone();
        self.inner.meta.borrow_mut().entry(key.clone()).or_insert_with(|| Meta::new(query));
        // In a tree that has ended there is nothing to fetch ahead for.
        if self.background_of(attachment).is_some() && self.is_stale(&key) {
            self.start_fetch(&key, false);
        }
        self.schedule_retention(&key);
    }

    /// Marks every query whose key starts with `prefix` stale, and fetches
    /// again the ones a component is observing — once the fetch in flight,
    /// if there is one, has settled.
    pub fn invalidate(&self, prefix: impl Into<QueryKey>) {
        let prefix = prefix.into();
        self.invalidate_where(|key| key.starts_with(&prefix));
    }

    pub(crate) fn invalidate_where(&self, matches: impl Fn(&QueryKey) -> bool) {
        let observed = {
            let mut meta = self.inner.meta.borrow_mut();
            meta.iter_mut()
                .filter(|(key, _)| matches(key))
                .filter_map(|(key, entry)| {
                    entry.invalidated = true;
                    if !self.is_polling(key) {
                        entry.changes.invalidations += 1;
                    }
                    entry.observed().then(|| key.clone())
                })
                .collect::<Vec<_>>()
        };
        for key in observed {
            self.start_fetch(&key, false);
        }
    }

    /// Loads the next page of the [`Query::infinite`] query `key`, unless the
    /// query is being fetched already or has no next page.
    pub fn fetch_next_page(&self, key: &QueryKey) {
        self.start_fetch(key, true);
    }

    /// Tells the client its window regained focus: observed stale queries
    /// whose policy says so are fetched again.
    pub fn window_focused(&self) {
        self.revalidate_where(|revalidate| revalidate.on_focus);
    }

    /// Tells the client whether the network is reachable. Coming back
    /// online fetches again the observed queries whose policy says so, and
    /// sends the mutations queued while offline.
    ///
    /// A client that was told `false` sends no mutation until it is told
    /// `true`. One that found the server unreachable by itself also shows
    /// itself offline, and tries again after a growing delay.
    pub fn set_online(&self, online: bool) {
        self.told_online(online);
        if !online {
            self.inner.cache.update(|cache| cache.mutations.online = false);
        } else if !self.is_online() {
            self.came_online();
            self.reconnected();
        }
    }

    /// Shows the client online, and fetches again the queries whose policy
    /// says so.
    pub(crate) fn came_online(&self) {
        self.inner.cache.update(|cache| cache.mutations.online = true);
        self.revalidate_where(|revalidate| revalidate.on_reconnect);
    }

    /// Whether the client believes the network is reachable.
    #[must_use]
    pub fn is_online(&self) -> bool {
        self.inner.cache.read(|cache| cache.mutations.online)
    }

    fn revalidate_where(&self, applies: impl Fn(&Revalidate) -> bool) {
        let keys = self
            .inner
            .meta
            .borrow()
            .iter()
            .filter(|(_, entry)| entry.observed() && applies(&entry.options.revalidate))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in keys {
            if self.is_stale(&key) {
                self.start_fetch(&key, false);
            }
        }
    }

    fn is_stale(&self, key: &QueryKey) -> bool {
        let now = self.background().map_or(Duration::ZERO, |background| background.now());
        let has_data = self.erased(key).is_some();
        self.inner.meta.borrow().get(key).is_some_and(|entry| {
            !has_data
                || entry.invalidated
                // Fetched "after now": in a tree with a clock of its own.
                || entry.fetched_at.and_then(|at| now.checked_sub(at)).is_none_or(|age| {
                    age >= entry.options.stale
                })
        })
    }

    /// A component started observing `key`.
    fn mounted(&self, key: &QueryKey) {
        let on_mount = {
            let meta = self.inner.meta.borrow();
            let Some(entry) = meta.get(key) else { return };
            entry.options.revalidate.on_mount
        };
        let has_data = self.erased(key).is_some();
        if (!has_data || on_mount) && self.is_stale(key) {
            self.start_fetch(key, false);
        }
        self.start_interval(key);
    }

    /// Fetches `key` again every so often, if its policy says so and it is
    /// not already.
    fn start_interval(&self, key: &QueryKey) {
        let Some((attachment, background)) = self.current() else { return };
        let every = {
            let meta = self.inner.meta.borrow();
            let entry = meta.get(key).filter(|entry| entry.interval.is_none());
            let Some(every) = entry.and_then(|entry| entry.options.revalidate.interval) else {
                return;
            };
            every
        };
        let client = self.clone();
        let polled = key.clone();
        let sleeper = background.clone();
        let task = background.spawn_upkeep(async move {
            loop {
                sleeper.sleep(every).await;
                client.start_fetch(&polled, false);
            }
        });
        if let Some(entry) = self.inner.meta.borrow_mut().get_mut(key) {
            entry.interval = Some(Timer { attachment, task });
        }
    }

    fn settle_observer(&self, key: &QueryKey, id: ObserverId) {
        {
            let mut meta = self.inner.meta.borrow_mut();
            let Some(entry) = meta.get_mut(key) else { return };
            if entry.observers.get(&id).copied().unwrap_or(0) > 0 {
                return;
            }
            entry.observers.remove(&id);
            if !entry.known.remove(&id) || entry.observed() {
                return;
            }
        }
        self.unobserved(key);
    }

    /// The last observer of `key` is gone: nobody wants it, so it is no
    /// longer fetched, and collected after its retention time.
    fn unobserved(&self, key: &QueryKey) {
        {
            let mut meta = self.inner.meta.borrow_mut();
            let Some(entry) = meta.get_mut(key) else { return };
            // `cancel` drops nothing itself (U35: the next pass does), so
            // `meta` may be borrowed.
            entry.wants_page = false;
            if let Some(fetch) = entry.fetching.take() {
                fetch.cancel();
            }
            if let Some(interval) = entry.interval.take() {
                interval.task.cancel();
            }
        }
        self.update_slot(key, |slot| {
            slot.fetching = false;
            slot.loading_more = false;
        });
        self.schedule_retention(key);
    }

    fn schedule_retention(&self, key: &QueryKey) {
        let Some((attachment, background)) = self.current() else { return };
        let Some(retain) = self.inner.meta.borrow().get(key).map(|entry| entry.options.retain)
        else {
            return;
        };
        let client = self.clone();
        let collected = key.clone();
        let sleeper = background.clone();
        let task = background.spawn_upkeep(async move {
            sleeper.sleep(retain).await;
            client.evict_unobserved(&collected);
        });
        if let Some(entry) = self.inner.meta.borrow_mut().get_mut(key)
            && let Some(previous) = entry.retention.replace(Timer { attachment, task })
        {
            previous.task.cancel();
        }
    }

    /// Drops the cached query `key` if no component observes it and no
    /// fetch for it is running; `true` when it did. (Its retention timer, if
    /// any, then finds nothing to do.)
    pub(crate) fn evict_unobserved(&self, key: &QueryKey) -> bool {
        let remove = self
            .inner
            .meta
            .borrow()
            .get(key)
            .is_some_and(|entry| !entry.observed() && entry.fetching.is_none());
        if remove {
            // Its own statement: the application's closures in it are
            // dropped with nothing borrowed.
            let removed = self.inner.meta.borrow_mut().remove(key);
            drop(removed);
            let key = key.clone();
            self.inner.cache.update(move |cache| {
                cache.slots.remove(&key);
            });
        }
        remove
    }

    /// The keys of the cached queries that start with `prefix`.
    pub(crate) fn keys_under(&self, prefix: &QueryKey) -> Vec<QueryKey> {
        self.inner.meta.borrow().keys().filter(|key| key.starts_with(prefix)).cloned().collect()
    }

    /// The disk cache of images in `directory`: the same for every loader
    /// that names it, so that a loader can be made anew for each render.
    pub(crate) fn image_disk(&self, directory: std::path::PathBuf) -> crate::image::Disk {
        let mut images = self.inner.images.borrow_mut();
        if let Some(disk) = images.iter().find(|disk| disk.directory() == directory) {
            return disk.clone();
        }
        let disk = crate::image::Disk::new(directory);
        images.push(disk.clone());
        disk
    }

    /// Removes the images `owner` fetched from the disk.
    pub(crate) fn remove_images_of(&self, owner: &crate::mutation::Owner) {
        for disk in self.inner.images.borrow().iter() {
            disk.remove(Some(owner));
        }
    }

    /// Whether a cached query `key` exists.
    #[must_use]
    pub fn contains(&self, key: &QueryKey) -> bool {
        self.inner.meta.borrow().contains_key(key)
    }

    fn next_random(&self) -> u64 {
        // xorshift64: deterministic for a seed, which is all jitter needs.
        let mut x = self.inner.random.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.inner.random.set(x);
        x
    }

    /// The delay before retry `attempt` (from 1): `base` doubled per
    /// attempt, lengthened by up to half again at random.
    pub(crate) fn backoff(&self, base: Duration, attempt: u32) -> Duration {
        let doubled =
            base.saturating_mul(1_u32.checked_shl(attempt.saturating_sub(1)).unwrap_or(u32::MAX));
        let jitter = self.next_random() % 500;
        doubled.saturating_add(doubled.saturating_mul(u32::try_from(jitter).unwrap_or(0)) / 1000)
    }

    fn start_fetch(&self, key: &QueryKey, more: bool) {
        let Some((attachment, background)) = self.current() else { return };
        let id = self.inner.fetches.get() + 1;
        let (fetch, options) = {
            let mut meta = self.inner.meta.borrow_mut();
            let Some(entry) = meta.get_mut(key) else { return };
            if entry.fetching.is_some() || entry.outdated {
                return; // one request per key in flight; none for someone else
            }
            let fetch = if more {
                match (&entry.more, self.erased(key)) {
                    (Some((more, has_next)), Some(data)) if has_next(data.as_ref()) => {
                        Rc::clone(more)
                    }
                    _ => return,
                }
            } else {
                Rc::clone(&entry.fetch)
            };
            entry.fetching = Some(Running { id, attachment, more, task: None });
            (fetch, entry.options)
        };
        self.inner.fetches.set(id);
        self.update_slot(key, move |slot| {
            if more {
                slot.loading_more = true;
            } else {
                slot.fetching = true;
            }
        });
        let (client, fetched) = (self.clone(), key.clone());
        let runner = background.clone();
        let task = background.spawn_local(async move {
            let (client, fetched) = (&client, &fetched);
            let mut attempt = 0;
            let (asked, outcome) = loop {
                // Read as each attempt asks, not once: a change before a
                // retry is one the retry's answer includes.
                let asked = client.changes(fetched);
                let answer = client.polled(fetched, || fetch(&runner, client.erased(fetched)));
                let answer = answer.await.unwrap_or_else(|panic| Err(panicked(&panic)));
                match answer {
                    Ok(data) => break (asked, Ok(data)),
                    Err(error) if error.retryable && attempt < options.retries => {
                        attempt += 1;
                        runner.sleep(client.backoff(options.retry_delay, attempt)).await;
                    }
                    Err(error) => break (asked, Err(error)),
                }
            };
            client.settle_fetch(fetched, more, asked, outcome);
        });
        if let Some(entry) = self.inner.meta.borrow_mut().get_mut(key)
            && let Some(fetch) = entry.fetching.as_mut().filter(|fetch| fetch.id == id)
        {
            fetch.task = Some(task);
        }
    }

    /// Runs a fetch of `key`: while it is polled, what it changes under its
    /// own key is not a change made since it asked.
    async fn polled<T>(
        &self,
        key: &QueryKey,
        make: impl FnOnce() -> LocalFuture<T>,
    ) -> Result<T, String> {
        let polling = || {
            *self.inner.polling.borrow_mut() = Some(key.clone());
            Polling(&self.inner.polling)
        };
        let mut running = std::pin::pin!(caught(make));
        std::future::poll_fn(|context| {
            let _polling = polling();
            running.as_mut().poll(context)
        })
        .await
    }

    fn is_polling(&self, key: &QueryKey) -> bool {
        self.inner.polling.borrow().as_ref() == Some(key)
    }

    /// Forgets every query's data and stops every fetch, because another
    /// person is signed in. Every component observing a query renders again,
    /// which gives the query the fetch to ask with from now on.
    pub(crate) fn start_over(&self) {
        let mut forgotten = Vec::new();
        {
            let mut meta = self.inner.meta.borrow_mut();
            for (key, mut entry) in std::mem::take(&mut *meta) {
                if let Some(fetch) = entry.fetching.take() {
                    fetch.cancel();
                }
                entry.fetched_at = None;
                entry.invalidated = false;
                entry.wants_page = false;
                entry.outdated = true;
                if entry.observed() {
                    meta.insert(key, entry);
                } else {
                    forgotten.push(entry);
                }
            }
        }
        let unclaimed = std::mem::take(&mut *self.inner.unclaimed.borrow_mut());
        let timers =
            forgotten.iter_mut().flat_map(|entry| [entry.interval.take(), entry.retention.take()]);
        for timer in timers.flatten().chain(unclaimed.into_values()) {
            timer.task.cancel();
        }
        // The application's closures: dropped with nothing borrowed.
        drop(forgotten);
        self.inner.cache.update(|cache| {
            cache.slots.clear();
            cache.owners += 1;
        });
    }

    fn changes(&self, key: &QueryKey) -> Changes {
        self.inner.meta.borrow().get(key).map_or_else(Changes::default, |entry| entry.changes)
    }

    /// Records the `outcome` of a fetch (of the next page, when `more`) that
    /// asked the server when the query's changes were `asked`.
    fn settle_fetch(
        &self,
        key: &QueryKey,
        more: bool,
        asked: Changes,
        outcome: Result<Erased, QueryError>,
    ) {
        let now = self.background().map_or(Duration::ZERO, |background| background.now());
        // The server may have answered before it had the mutation.
        let optimistic = self.inner.mutations.borrow().is_optimistic(key);
        let ok = outcome.is_ok();
        // There is nothing newer to keep where nothing is shown: after an
        // eviction, say, with the mutation still on its way (N1).
        let has_data = self.erased(key).is_some();
        let (same, dropped, next) = {
            let mut meta = self.inner.meta.borrow_mut();
            let Some(entry) = meta.get_mut(key) else { return };
            entry.fetching = None;
            let written = optimistic || entry.changes.writes != asked.writes;
            let invalidated = entry.changes.invalidations != asked.invalidations;
            // One more page says nothing about the pages before it.
            if ok && !more && !written && !invalidated {
                entry.fetched_at = Some(now);
                entry.invalidated = false;
            }
            let dropped = ok && written && (has_data || more);
            // A page dropped for newer data is still wanted.
            entry.wants_page |= dropped && more && entry.observed();
            let next = if !entry.observed() {
                AfterFetch::Retain
            } else if optimistic {
                // Settling the mutation invalidates the key.
                entry.invalidated = true;
                AfterFetch::Nothing
            } else if invalidated || (ok && written && !more) {
                AfterFetch::Fetch
            } else if ok && std::mem::take(&mut entry.wants_page) {
                AfterFetch::NextPage
            } else {
                AfterFetch::Nothing
            };
            (entry.same, dropped, next)
        };
        self.update_slot(key, move |slot| {
            slot.fetching = false;
            slot.loading_more = false;
            match outcome {
                // Written since it was asked for: the answer may be older.
                Ok(_) if dropped => {}
                Ok(data) => {
                    // Structural sharing: an equal result keeps the cached
                    // value's identity, and so re-renders nobody.
                    let unchanged =
                        slot.data.as_ref().is_some_and(|old| same(old.as_ref(), data.as_ref()));
                    if !unchanged {
                        slot.data = Some(data);
                    }
                    slot.error = None;
                }
                Err(error) => slot.error = Some(error),
            }
        });
        if optimistic && ok && !dropped {
            self.reapply(key);
        }
        match next {
            // Prefetched: its retention time starts now that it is here.
            AfterFetch::Retain => self.schedule_retention(key),
            AfterFetch::Fetch => self.start_fetch(key, false),
            AfterFetch::NextPage => self.start_fetch(key, true),
            AfterFetch::Nothing => {}
        }
    }
}

/// What a settled fetch leaves to do.
enum AfterFetch {
    Nothing,
    Retain,
    Fetch,
    NextPage,
}

fn probe_pages<I: 'static, C: 'static>(data: &dyn Any) -> bool {
    data.downcast_ref::<Pages<I, C>>().is_some_and(|pages| pages.next.is_some())
}

fn state_of<D: 'static>(slot: Option<&Slot>, empty: Option<fn(&D) -> bool>) -> QueryState<Rc<D>> {
    let Some(slot) = slot else { return QueryState::Loading };
    match (&slot.data, &slot.error) {
        (Some(data), _) => match Rc::clone(data).downcast::<D>() {
            Ok(data) if slot.fetching => QueryState::Refreshing(data),
            Ok(data) if empty.is_some_and(|empty| empty(&data)) => QueryState::Empty,
            Ok(data) => QueryState::Success(data),
            Err(_) => QueryState::Failure(QueryError::fatal(
                "two queries used the same key for different types",
            )),
        },
        (None, Some(error)) if !slot.fetching => QueryState::Failure(error.clone()),
        _ => QueryState::Loading,
    }
}
