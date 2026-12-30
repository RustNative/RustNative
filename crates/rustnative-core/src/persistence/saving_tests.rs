//! When an application's persisted values reach its store, across windows
//! that close and open again and a store that refuses.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use super::{MemoryStateStore, Persisted, SAVE_DELAY, StateChange, StateStore, busy};
use crate::clock::{Clock as _, ManualClock};
use crate::services::ServiceError;
use crate::{
    Application, Component, ComponentContext, Event, Node, NodeId, Services, Size, Window, WindowId,
};

/// Shows a persisted count, one more with every click.
#[derive(Default)]
struct Counter {
    count: RefCell<Option<Persisted<u32>>>,
}

impl Component for Counter {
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
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let count = context.persisted("count", 0u32);
        let shown = count.get().to_string();
        self.count.replace(Some(count));
        Node::button("count", shown)
    }
    fn update(&mut self, event: Event) {
        if let (Event::Click { .. }, Some(count)) = (event, &*self.count.borrow()) {
            count.update(|count| *count += 1);
        }
    }
}

type Answer = Box<dyn FnMut(&str) -> Result<(), ServiceError> + Send>;

/// A store that answers a write of a key as it is told to.
#[derive(Clone, Default)]
struct Disk {
    inner: MemoryStateStore,
    answer: Arc<Mutex<Option<Answer>>>,
}

impl Disk {
    fn check(&self, key: &str) -> Result<(), ServiceError> {
        let mut answer = self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        answer.as_mut().map_or(Ok(()), |answer| answer(key))
    }

    fn answers(&self, answer: impl FnMut(&str) -> Result<(), ServiceError> + Send + 'static) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(answer));
    }

    fn fills(&self, full: bool) {
        self.answers(
            move |_| if full { Err(ServiceError::new("the disk is full")) } else { Ok(()) },
        );
    }

    fn stored(&self, key: &str) -> Option<String> {
        let value = self.inner.load(key).unwrap()?;
        Some(String::from_utf8(value).unwrap())
    }
}

impl StateStore for Disk {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.inner.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.check(key)?;
        self.inner.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.check(key)?;
        self.inner.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.check(key)?;
        self.inner.update(key, change)
    }
}

fn application(disk: &Disk) -> Application {
    Application::with_services(
        Counter::default(),
        Window::new("primary", Size::new(100, 100)),
        Services::default().with_state_store(Arc::new(disk.clone())),
    )
}

fn open(application: &mut Application, key: Option<&str>) -> WindowId {
    let window = Window::new("second", Size::new(100, 100));
    let window = match key {
        Some(key) => window.with_state_key(key),
        None => window,
    };
    application.open_window(Counter::default(), window, None)
}

fn click(application: &mut Application, window: WindowId) {
    let target = NodeId::from_key("count");
    application.dispatch_to_window(window, Event::Click { target });
}

fn shown(application: &Application, window: WindowId) -> String {
    let Some(Node::Button(button)) = application.view_for(window) else { panic!("a button") };
    button.text().to_owned()
}

// U51k second review 1: the window that opened again had a buffer of its
// own, which read the older value from the store, and the two then wrote
// their values over each other's.
#[test]
fn a_window_opened_again_goes_on_with_what_the_store_refused() {
    let disk = Disk::default();
    disk.inner.save("notes#count", b"5").unwrap();
    let mut application = application(&disk);
    let first = open(&mut application, Some("notes"));
    click(&mut application, first);
    disk.fills(true);
    application.close_window(first);

    let second = open(&mut application, Some("notes"));
    assert_eq!(shown(&application, second), "6", "the latest value, not the stored one");
    click(&mut application, second);
    // Closed and opened again while the store still refuses.
    application.close_window(second);
    let third = open(&mut application, Some("notes"));
    assert_eq!(shown(&application, third), "7");
    click(&mut application, third);

    disk.fills(false);
    application.flush_state().unwrap();
    assert_eq!(disk.stored("notes#count").as_deref(), Some("8"));
    assert!(!application.has_unsaved_state(), "no older buffer is left to write 6");
}

#[test]
fn a_window_opened_again_goes_on_with_what_is_on_its_way_to_the_store() {
    for refused in [false, true] {
        let disk = Disk::default();
        let mut application = application(&disk);
        let first = open(&mut application, Some("notes"));
        click(&mut application, first);
        disk.fills(true);
        application.close_window(first);
        application.next_save(Duration::ZERO);
        let on_their_way = application.take_due_writes(Duration::MAX).unwrap();

        let second = open(&mut application, Some("notes"));
        assert_eq!(shown(&application, second), "1");
        disk.fills(refused);
        assert_eq!(on_their_way.write().is_err(), refused);
        assert_eq!(disk.stored("notes#count").as_deref(), (!refused).then_some("1"));
        disk.fills(false);
        click(&mut application, second);
        application.flush_state().unwrap();
        assert_eq!(disk.stored("notes#count").as_deref(), Some("2"), "refused: {refused}");
        assert!(!application.has_unsaved_state());
    }
}

#[test]
fn only_the_window_with_its_key_takes_over_what_was_refused() {
    let disk = Disk::default();
    let mut application = application(&disk);
    let first = open(&mut application, Some("notes"));
    click(&mut application, first);
    disk.fills(true);
    application.close_window(first);

    // No key, one that cannot be used, another one, and one that is taken.
    for key in [None, Some("no/te"), Some("other"), Some("main")] {
        let window = open(&mut application, key);
        assert_eq!(shown(&application, window), "0", "{key:?}");
        click(&mut application, window);
        application.close_window(window);
    }
    let again = open(&mut application, Some("notes"));
    let twin = open(&mut application, Some("notes"));
    assert_eq!(shown(&application, again), "1");
    assert_eq!(shown(&application, twin), "0", "the key is taken");

    disk.fills(false);
    let reported = application.flush_state().unwrap_err().to_string();
    assert!(reported.contains("another open window has its state key"), "{reported}");
    assert!(!application.has_unsaved_state());
    let mut keys = disk.inner.keys();
    keys.sort();
    assert_eq!(keys, ["notes#count", "other#count"]);
    assert_eq!(disk.stored("notes#count").as_deref(), Some("1"));
}

/// What a save now writes, made here; how the store answered, or `None` when
/// nothing was due.
fn save(application: &mut Application, clock: &ManualClock) -> Option<Result<(), ServiceError>> {
    application.take_due_writes(clock.now()).map(super::StateWrites::write)
}

/// How long from now, in [`SAVE_DELAY`]s, the next save is.
fn pause(application: &mut Application, clock: &ManualClock) -> Option<f32> {
    let due = application.next_save(clock.now())?;
    Some(due.saturating_sub(clock.now()).as_secs_f32() / SAVE_DELAY.as_secs_f32())
}

/// Tries every save that is due, until as many pauses are over.
fn pauses(application: &mut Application, clock: &ManualClock, count: usize) -> Vec<f32> {
    let one = |_| {
        let pause = pause(application, clock).unwrap();
        clock.advance(SAVE_DELAY.mul_f32(pause));
        assert!(save(application, clock).is_some(), "due after {pause}");
        pause
    };
    (0..count).map(one).collect()
}

const FULL: &str = "the disk is full";

fn refuse_only(disk: &Disk, refused: &'static str) {
    disk.answers(move |key| match key {
        key if key == refused => Err(ServiceError::new(FULL)),
        _ => Ok(()),
    });
}

// U51k second review 10: an application that ticks every second never saved,
// because every event put the save off.
#[test]
fn a_changed_value_is_saved_after_the_pause_whatever_happens_in_between() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    assert_eq!(pause(&mut application, &clock), None, "nothing waits");
    for _ in 0..15 {
        assert!(save(&mut application, &clock).is_none());
        click(&mut application, WindowId::PRIMARY);
        assert!(pause(&mut application, &clock).unwrap() <= 1.0);
        clock.advance(SAVE_DELAY / 15);
    }
    assert_eq!(pause(&mut application, &clock), Some(0.0));
    save(&mut application, &clock).unwrap().unwrap();
    assert_eq!(disk.stored("main#count").as_deref(), Some("15"));
    assert_eq!(pause(&mut application, &clock), None, "nothing waits");
}

// U51k second review 2 and 3: the count of refusals was one for everything.
#[test]
fn a_value_the_store_refuses_waits_ever_longer_and_holds_up_no_other() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    let notes = open(&mut application, Some("notes"));
    refuse_only(&disk, "notes#count");
    click(&mut application, notes);
    assert_eq!(pauses(&mut application, &clock, 8), [1., 2., 4., 8., 16., 32., 32., 32.]);
    assert_eq!(pause(&mut application, &clock), Some(32.0), "48 s");

    click(&mut application, WindowId::PRIMARY);
    assert_eq!(pause(&mut application, &clock), Some(1.0));
    clock.advance(SAVE_DELAY);
    save(&mut application, &clock).unwrap().expect("the refused one is not due");
    assert_eq!(disk.stored("main#count").as_deref(), Some("1"));
    assert_eq!(pause(&mut application, &clock), Some(31.0), "nor put off");

    // What it changed to is new.
    click(&mut application, notes);
    assert_eq!(pause(&mut application, &clock), Some(1.0));
    clock.advance(SAVE_DELAY / 2);
    click(&mut application, notes);
    assert_eq!(pause(&mut application, &clock), Some(0.5), "and is not put off by a change");
    assert_eq!(pauses(&mut application, &clock, 2), [0.5, 32.0], "refused all the same");

    disk.fills(false);
    assert_eq!(pause(&mut application, &clock), Some(32.0));
    clock.advance(SAVE_DELAY * 32);
    save(&mut application, &clock).unwrap().unwrap();
    assert_eq!(disk.stored("notes#count").as_deref(), Some("3"));
    assert_eq!(pause(&mut application, &clock), None);
    disk.fills(true);
    click(&mut application, notes);
    assert_eq!(pauses(&mut application, &clock, 2), [1.0, 2.0], "starts again");
}

#[test]
fn a_refused_value_is_not_asked_for_with_the_others_of_its_window() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    let cache = application.state_caches().remove(0);
    let [refused, taken] = ["a", "b"].map(|key| Persisted::new(key.to_owned(), 0, cache.clone()));
    refuse_only(&disk, "a");
    refused.set(&1);
    assert_eq!(pauses(&mut application, &clock, 3), [1.0, 2.0, 4.0]);
    assert_eq!(pause(&mut application, &clock), Some(8.0));
    taken.set(&1);
    assert_eq!(pause(&mut application, &clock), Some(1.0));
    clock.advance(SAVE_DELAY);
    save(&mut application, &clock).unwrap().expect("only what is due is asked for");
    assert_eq!(disk.stored("b").as_deref(), Some("1"));
    assert_eq!(pause(&mut application, &clock), Some(7.0));
}

#[test]
fn a_problem_that_is_reported_is_no_refusal() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    let without_key = open(&mut application, None);
    // Another version's value, beside the count of the first window.
    disk.inner.save("other", b"\"text\"").unwrap();
    let cache = application.state_caches().remove(0);
    assert_eq!(Persisted::new("other".to_owned(), 7, cache).get(), 7);
    for expected in ["1", "2"] {
        click(&mut application, WindowId::PRIMARY);
        click(&mut application, without_key);
        assert_eq!(pause(&mut application, &clock), Some(1.0));
        clock.advance(SAVE_DELAY);
        // Said once: that the one window has no key, and what the other read.
        let reported = save(&mut application, &clock).unwrap();
        assert_eq!(reported.is_err(), expected == "1", "{reported:?}");
        assert_eq!(disk.stored("main#count").as_deref(), Some(expected));
        assert_eq!(pause(&mut application, &clock), None);
    }
}

// U51k second review 3: the thread counted its refusal after the flush that
// waited for it had stored everything, and the next save waited for nothing.
#[test]
fn a_flush_that_stores_everything_ends_the_pauses_also_of_writes_on_their_way() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    let mut asked = 0;
    disk.answers(move |_| {
        asked += 1;
        if asked < 4 { Err(ServiceError::new(FULL)) } else { Ok(()) }
    });
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(pauses(&mut application, &clock, 2), [1.0, 2.0]);
    pause(&mut application, &clock);
    clock.advance(SAVE_DELAY * 4);
    let on_their_way = application.take_due_writes(clock.now()).unwrap();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        on_their_way.write()
    });
    application.flush_state().expect("waited for the thread, and wrote it again");
    thread.join().unwrap().unwrap_err();
    assert_eq!(disk.stored("main#count").as_deref(), Some("1"));
    assert_eq!(pause(&mut application, &clock), None);
    disk.fills(true);
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(pauses(&mut application, &clock, 2), [1.0, 2.0]);
}

#[test]
fn a_value_that_changed_on_its_way_and_was_refused_stays_refused() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    disk.fills(true);
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(pauses(&mut application, &clock, 2), [1.0, 2.0]);
    pause(&mut application, &clock);
    clock.advance(SAVE_DELAY * 4);
    let on_their_way = application.take_due_writes(clock.now()).unwrap();
    click(&mut application, WindowId::PRIMARY);
    on_their_way.write().unwrap_err();
    assert_eq!(pauses(&mut application, &clock, 2), [1.0, 16.0], "the fourth refusal");
}

#[test]
fn a_flush_writes_at_once_what_is_not_due() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    disk.fills(true);
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(pauses(&mut application, &clock, 3), [1.0, 2.0, 4.0]);
    application.flush_state().unwrap_err();
    assert_eq!(pause(&mut application, &clock), Some(16.0), "one refusal more");
    disk.fills(false);
    application.flush_state().unwrap();
    assert_eq!(disk.stored("main#count").as_deref(), Some("1"));
}

#[test]
fn only_the_value_that_met_another_writer_waits_longer() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    let cache = application.state_caches().remove(0);
    let values = ["a", "b"].map(|key| Persisted::new(key.to_owned(), 0, cache.clone()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    disk.answers(move |key| {
        log.lock().unwrap().push(key.to_owned());
        Err(busy())
    });
    for value in &values {
        value.set(&1);
    }
    pauses(&mut application, &clock, 1);
    assert_eq!(*asked.lock().unwrap(), ["a"], "the other would have waited for the writer too");
    disk.fills(false);
    assert_eq!(pauses(&mut application, &clock, 1), [1.0]);
    assert_eq!((disk.stored("a"), disk.stored("b").as_deref()), (None, Some("1")));
    assert_eq!(pauses(&mut application, &clock, 1), [1.0], "3 s after it was refused");
    assert_eq!(disk.stored("a").as_deref(), Some("1"));
}

#[test]
fn a_store_that_panics_is_asked_ever_less_often() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    disk.answers(|_| panic!("the store panicked"));
    click(&mut application, WindowId::PRIMARY);
    for expected in [1.0, 2.0, 4.0] {
        assert_eq!(pause(&mut application, &clock), Some(expected));
        clock.advance(SAVE_DELAY.mul_f32(expected));
        let error = application.take_due_writes(clock.now()).unwrap().write().unwrap_err();
        assert!(error.to_string().contains("the store panicked"), "{error}");
    }
}

#[test]
fn writes_that_nobody_made_are_asked_for_ever_less_often() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    click(&mut application, WindowId::PRIMARY);
    for expected in [1.0, 2.0, 4.0] {
        assert_eq!(pause(&mut application, &clock), Some(expected));
        clock.advance(SAVE_DELAY.mul_f32(expected));
        drop(application.take_due_writes(clock.now()).unwrap());
    }
    application.flush_state().unwrap();
    assert_eq!(disk.stored("main#count").as_deref(), Some("1"));
}

/// Shows two persisted counts, one more of each with every click.
#[derive(Default)]
struct Two {
    counts: RefCell<Vec<Persisted<u32>>>,
}

impl Component for Two {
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
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.counts.replace(["bad", "good"].map(|key| context.persisted(key, 0u32)).into());
        Node::button("count", "")
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            self.counts.borrow().iter().for_each(|count| count.update(|count| *count += 1));
        }
    }
}

// U51k third review 2: the panic left the flush, and with it went every value
// the flush had taken, sorted after that key, and every window after its own.
#[test]
fn a_key_whose_store_panics_holds_back_no_other_and_loses_nothing() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = Application::with_services(
        Two::default(),
        Window::new("primary", Size::new(100, 100)),
        Services::default().with_state_store(Arc::new(disk.clone())),
    );
    let second = open(&mut application, Some("second"));
    let closing = open(&mut application, Some("closing"));
    let panics = |over: bool| {
        disk.answers(move |key| {
            let bad = key.ends_with("bad") || key.starts_with("closing");
            assert!(!(over && bad), "the store panicked");
            Ok(())
        });
    };
    let stored = || ["main#bad", "main#good", "second#count"].map(|key| disk.stored(key));
    let value = |value: &str| Some(value.to_owned());

    panics(true);
    click(&mut application, WindowId::PRIMARY);
    click(&mut application, second);
    let error = application.flush_state().unwrap_err();
    assert!(error.to_string().contains("the store panicked"), "{error}");
    let cause = std::error::Error::source(&error).and_then(|cause| cause.downcast_ref());
    let cause = cause.map(|panicked: &crate::panic::Panicked| panicked.message.as_str());
    assert_eq!(cause, Some("the store panicked"));
    assert_eq!(stored(), [None, value("1"), value("1")], "all but the one it panics over");

    // On a thread, with all that waits.
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(pause(&mut application, &clock), Some(1.0));
    clock.advance(SAVE_DELAY);
    application.take_due_writes(clock.now()).unwrap().write().unwrap_err();
    assert_eq!(stored(), [None, value("2"), value("1")]);

    // A window that closes writes what it has too.
    click(&mut application, closing);
    application.close_window(closing);
    assert_eq!(disk.stored("closing#count"), None);
    panics(false);
    application.flush_state().unwrap();
    assert_eq!(stored(), [value("2"), value("2"), value("1")], "it was kept");
    assert_eq!(disk.stored("closing#count"), value("1"));
}

// U43 re-review 1, and the whole of what a backend does.
#[test]
fn a_save_that_is_due_is_made_on_a_thread_that_nobody_waits_for() {
    let (disk, clock) = (Disk::default(), ManualClock::new());
    let mut application = application(&disk);
    let (open_gate, gate) = mpsc::channel::<()>();
    disk.answers(move |_| {
        // An end, so that one that waits fails the test and does not hang it.
        assert!(gate.recv_timeout(Duration::from_secs(10)).is_err(), "nothing is sent");
        Ok(())
    });
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(application.save_when_due(clock.now()), Some(SAVE_DELAY));
    clock.advance(SAVE_DELAY);
    let look = application.save_when_due(clock.now());
    assert_eq!(look, Some(SAVE_DELAY * 2), "looks what became of it");
    assert_eq!(disk.stored("main#count"), None, "nobody waited for the store");
    // What changes in the meantime waits no longer for that.
    click(&mut application, WindowId::PRIMARY);
    assert_eq!(application.save_when_due(clock.now()), look);
    clock.advance(SAVE_DELAY);
    assert_eq!(application.save_when_due(clock.now()), Some(SAVE_DELAY * 3));

    drop(open_gate);
    let started = std::time::Instant::now();
    while application.save_when_due(clock.now()).is_some() {
        assert!(started.elapsed() < Duration::from_secs(10), "it was not saved");
        std::thread::yield_now();
    }
    assert_eq!(disk.stored("main#count").as_deref(), Some("2"));
}
