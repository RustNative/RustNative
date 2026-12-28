//! What is on screen, held to what the server holds (U46 review, model gaps).
//!
//! `query_model.rs` repeats the client's rules, so it cannot tell when a rule
//! is wrong. This one knows only the truth: after any operations, once the
//! server has answered everything, the list shows the server's rows for the
//! person signed in, and at no time does it show anyone else's. The
//! operations are the ones that model leaves out: optimistic updates accepted
//! and refused, next pages, failures that are retried, sign-ins, screens left
//! for longer than their data is kept, and windows closed with the client in
//! the middle of its work, one or both.
//!
//! Before that, with mutations held back by a lost network, it shows a page
//! at least: nothing that waits hides what the server has said (U46
//! re-review N1).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use proptest::prelude::*;
use rustnative_core::{
    Background, Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node, Scheduler,
    Services, Theme,
};
use rustnative_data::{
    Mutation, MutationError, Owner, Page, Pages, Query, QueryClient, QueryError, QueryKey,
    QueryState,
};
use tokio::sync::oneshot;

const PAGE: usize = 2;

thread_local! {
    static CLIENT: RefCell<Option<QueryClient>> = const { RefCell::new(None) };
    /// Who is signed in.
    static PERSON: RefCell<usize> = const { RefCell::new(0) };
    /// Whether the windows are on the screen with the list.
    static LISTED: Cell<bool> = const { Cell::new(true) };
    static BACKGROUND: RefCell<Option<Background>> = const { RefCell::new(None) };
    /// The server's rows, by person; each row names its owner.
    static ROWS: RefCell<[Vec<String>; 2]> = const { RefCell::new([Vec::new(), Vec::new()]) };
    /// The requests the server has not answered, oldest first.
    static ASKED: RefCell<Vec<oneshot::Sender<bool>>> = const { RefCell::new(Vec::new()) };
}

fn client() -> QueryClient {
    CLIENT.with(|client| client.borrow().clone().unwrap())
}

/// Reaches the server, which answers later: `true` for yes.
async fn ask() -> bool {
    let (answer, asked) = oneshot::channel();
    ASKED.with(|requests| requests.borrow_mut().push(answer));
    asked.await.unwrap_or(false)
}

fn rows_of(person: usize) -> Query<Pages<String, usize>> {
    Query::infinite(["rows"], move |start: Option<usize>| async move {
        let start = start.unwrap_or(0);
        // What it held when it was asked: as old as an answer can be.
        let all = ROWS.with(|rows| rows.borrow()[person].clone());
        if !ask().await {
            return Err(QueryError::new("the server is busy"));
        }
        let items = all.iter().skip(start).take(PAGE).cloned().collect();
        Ok(Page { items, next: (start + PAGE < all.len()).then_some(start + PAGE) })
    })
    .retries(1, Duration::from_millis(100))
}

struct Rows;
impl Component for Rows {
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
        Node::column("rows", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        BACKGROUND.with(|slot| *slot.borrow_mut() = Some(context.background()));
        if !LISTED.get() {
            return self.view();
        }
        let person = PERSON.with(|person| *person.borrow());
        let rows = match client().use_query(context, rows_of(person)) {
            QueryState::Success(pages) | QueryState::Refreshing(pages) => pages.items.clone(),
            QueryState::Loading | QueryState::Empty | QueryState::Failure(_) => Vec::new(),
        };
        let labels =
            rows.into_iter().enumerate().map(|(row, text)| Node::label(row.to_string(), text));
        Node::column("rows", labels)
    }
}

#[derive(Debug, Clone)]
enum Op {
    /// The person adds a row, shown before the server has it.
    Add,
    /// The server gets a row from elsewhere, and says so.
    Arrives,
    NextPage,
    /// The server answers one of the requests waiting.
    Answer(usize, bool),
    SignIn(usize),
    /// The person leaves the screen, or returns to it.
    Listed(bool),
    /// A window opens or closes; the client stays.
    Open(usize),
    Close(usize),
    /// What the application is told of the network.
    Online(bool),
    /// Longer than data that nothing shows is kept.
    Away,
    /// One round of the tasks that can run.
    Step,
    /// The delay before a retry, or before a mutation is sent again.
    Wait,
}

struct Harness {
    executor: ManualExecutor,
    trees: [Option<ComponentTree>; 2],
    added: usize,
}

impl Harness {
    fn new() -> Self {
        let client = QueryClient::with_seed(7);
        client.register_mutation("add", |request| async move {
            if !ask().await {
                return Err(MutationError::Rejected("no".into()));
            }
            let (person, row): (usize, String) = serde_json::from_value(request.payload).unwrap();
            ROWS.with(|rows| {
                let rows = &mut rows.borrow_mut()[person];
                // Sent again, it is not run again.
                if !rows.contains(&row) {
                    rows.push(row);
                }
            });
            Ok(())
        });
        CLIENT.with(|slot| *slot.borrow_mut() = Some(client));
        PERSON.with(|person| *person.borrow_mut() = 0);
        LISTED.set(true);
        ASKED.with(|asked| asked.borrow_mut().clear());
        ROWS.with(|rows| {
            *rows.borrow_mut() = [0, 1].map(|person| (0..5).map(|row| name(person, row)).collect());
        });
        let mut harness = Self { executor: ManualExecutor::new(), trees: [None, None], added: 5 };
        harness.open(0);
        Self::sign_in(0);
        harness
    }

    fn open(&mut self, window: usize) {
        if self.trees[window].is_some() {
            return;
        }
        self.trees[window] = Some(ComponentTree::with_scheduler(
            Rows,
            Services::default(),
            Theme::default(),
            Scheduler::with_executor(Arc::new(self.executor.clone())),
        ));
        client().bind(BACKGROUND.with(|slot| slot.borrow().clone().unwrap()));
    }

    fn list(&mut self, listed: bool) {
        LISTED.set(listed);
        for tree in self.trees.iter_mut().flatten() {
            tree.render().expect("the tree renders");
        }
    }

    fn sign_in(person: usize) {
        PERSON.with(|slot| *slot.borrow_mut() = person);
        client().set_owner(Owner::Principal(format!("person {person}")));
    }

    fn step(&mut self) {
        self.executor.run_until_stalled();
        for tree in self.trees.iter_mut().flatten() {
            tree.pump_tasks();
        }
        let person = PERSON.with(|person| *person.borrow());
        for row in self.shown().concat() {
            assert!(row.starts_with(&name(person, "")), "person {person} is shown {row}");
        }
    }

    fn settle(&mut self) {
        for _ in 0..10 {
            self.step();
        }
    }

    /// The rows in each open window.
    fn shown(&self) -> Vec<Vec<String>> {
        let rows = self.trees.iter().flatten().map(|tree| {
            let mut shown = Vec::new();
            tree.view().visit(&mut |node, _, _| {
                if let Node::Label(label) = node {
                    shown.push(label.text().to_owned());
                }
            });
            shown
        });
        rows.collect()
    }

    /// The server answers everything, and the window is looked at again, so
    /// that a query that failed for good is asked again. Longer than the
    /// longest wait before a mutation is sent again.
    fn quiet(&mut self) {
        for round in 0..24 {
            if round == 12 {
                client().window_focused();
            }
            for _ in 0..8 {
                answer(|_| 0, true);
                self.settle();
            }
            // Shorter than the time a mutation has to be answered.
            self.executor.advance(Duration::from_secs(100));
        }
        let asked = ASKED.with(|asked| asked.borrow().iter().all(oneshot::Sender::is_closed));
        assert!(asked, "quiet");
    }

    fn apply(&mut self, op: &Op) {
        let person = PERSON.with(|person| *person.borrow());
        let key = QueryKey::from(["rows"]);
        match op {
            Op::Add => {
                let row = name(person, self.added);
                self.added += 1;
                let shown = row.clone();
                client()
                    .mutate(Mutation::new("add", (person, row)).optimistic::<Pages<String, usize>>(
                        ["rows"],
                        move |pages| {
                            pages.items.push(shown.clone());
                        },
                    ))
                    .unwrap();
            }
            Op::Arrives => {
                let row = name(person, self.added);
                self.added += 1;
                ROWS.with(|rows| rows.borrow_mut()[person].push(row));
                client().invalidate(key);
            }
            Op::NextPage => client().fetch_next_page(&key),
            Op::Answer(which, ok) => answer(|waiting| which % waiting, *ok),
            Op::SignIn(person) => Self::sign_in(*person),
            Op::Listed(listed) => self.list(*listed),
            Op::Open(window) => self.open(*window),
            Op::Close(window) => drop(self.trees[*window].take()),
            Op::Online(online) => client().set_online(*online),
            Op::Away => self.executor.advance(Duration::from_secs(10 * 60)),
            Op::Step => {}
            Op::Wait => self.executor.advance(Duration::from_secs(1)),
        }
        self.step();
    }
}

fn name(person: usize, row: impl std::fmt::Display) -> String {
    format!("person {person}'s {row}")
}

fn answer(which: impl FnOnce(usize) -> usize, ok: bool) {
    let request = ASKED.with(|asked| {
        let mut asked = asked.borrow_mut();
        // A cancelled one waits for nothing.
        asked.retain(|answer| !answer.is_closed());
        (!asked.is_empty()).then(|| {
            let index = which(asked.len());
            asked.remove(index)
        })
    });
    if let Some(request) = request {
        request.send(ok).ok();
    }
}

fn run(ops: &[Op]) {
    let mut harness = Harness::new();
    for op in ops {
        harness.apply(op);
    }
    harness.open(0);
    harness.list(true);
    harness.quiet();
    for shown in harness.shown() {
        assert!(shown.len() >= PAGE, "a page at least, whatever waits: {shown:?}");
    }
    client().set_online(true);
    harness.quiet();
    assert_eq!(client().queued_mutations(), [], "nothing is held up for good");
    let person = PERSON.with(|person| *person.borrow());
    let held = ROWS.with(|rows| rows.borrow()[person].clone());
    for shown in harness.shown() {
        assert!(shown.len() >= PAGE, "a page at least: {shown:?}");
        assert_eq!(shown, held[..shown.len().min(held.len())], "the screen (left) and the server");
    }
}

#[test]
fn data_collected_while_a_mutation_waits_is_shown_again() {
    // U46 re-review N1
    run(&[
        Op::Answer(0, true),
        Op::Online(false),
        Op::Add,
        Op::Listed(false),
        Op::Away,
        Op::Listed(true),
    ]);
}

#[test]
fn a_client_goes_on_when_its_windows_close_in_the_middle_of_its_work() {
    // U46 re-review N2-N4
    run(&[Op::Add, Op::Close(0), Op::Add, Op::Open(1), Op::Add, Op::Open(0), Op::Close(1)]);
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => Just(Op::Add),
        2 => Just(Op::Arrives),
        3 => Just(Op::NextPage),
        6 => (0..12_usize, prop::bool::weighted(0.7))
            .prop_map(|(which, ok)| Op::Answer(which, ok)),
        1 => (0..2_usize).prop_map(Op::SignIn),
        2 => any::<bool>().prop_map(Op::Listed),
        2 => (0..2_usize).prop_map(Op::Open),
        1 => (0..2_usize).prop_map(Op::Close),
        2 => any::<bool>().prop_map(Op::Online),
        1 => Just(Op::Away),
        3 => Just(Op::Step),
        2 => Just(Op::Wait),
    ]
}

proptest! {
    #[test]
    fn once_quiet_the_screen_shows_what_the_server_holds_for_the_person(
        ops in prop::collection::vec(op(), 1..40)
    ) {
        run(&ops);
    }
}
