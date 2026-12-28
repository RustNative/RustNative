//! Every environment key a backend feeds, seen to arrive in one of its real
//! windows.
//!
//! A backend's own trait tests hand values to its `apply` function and read
//! an `Application` back; none of them notices a trait the running window
//! never hears of. Here the backend states, for every key in
//! [`keys::ALL`], whether its host feeds it ([`Feed`]); a component in a real
//! window reads them all; and the backend's test changes its host and says
//! what that component must now have read. [`HostKeys::finish`] fails for
//!
//! - a key of the core's that the table does not name, so a new key is a
//!   decision each backend has to make;
//! - a key the table says is fed and the test never saw arrive;
//! - a key the table says nothing feeds, and which arrived all the same.
//!
//! ```
//! use rustnative_conformance::host_keys::{Feed, HostKeys};
//! use rustnative_core::{Size, Window, keys};
//! use rustnative_headless::HeadlessApp;
//!
//! const FEEDS: [(&str, Feed); 1] = [(keys::WINDOW_WIDTH.name(), Feed::Host)];
//!
//! let mut host_keys = HostKeys::new("headless", &FEEDS);
//! let mut app = HeadlessApp::launch(Window::new("Keys", Size::new(500, 300)), {
//!     let root = host_keys.clone();
//!     move || root.root()
//! });
//! host_keys.arrived(&keys::WINDOW_WIDTH, &500);
//! app.resize(Size::new(700, 300));
//! host_keys.arrived(&keys::WINDOW_WIDTH, &700);
//! // `host_keys.finish()` would now fail: fourteen keys have no row in the table.
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::environment::EnvValue;
use rustnative_core::{Component, ComponentContext, EnvKey, Event, Node, keys};

/// Where one environment key's value comes from on one backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    /// The host, through the backend: a test has to see it arrive.
    Host,
    /// Nothing, for the reason given: every window reads the key's default.
    Nothing(&'static str),
}

/// What the component has read of each key, oldest first, without
/// repetitions.
type Read = BTreeMap<&'static str, Vec<String>>;

/// One backend's keys, and what a component in its window read of them. A
/// clone shares what was read, not which keys were checked.
#[derive(Debug, Clone)]
pub struct HostKeys {
    backend: &'static str,
    feeds: &'static [(&'static str, Feed)],
    read: Arc<Mutex<Read>>,
    /// The value each key had when it was last checked.
    checked: BTreeMap<&'static str, String>,
}

impl HostKeys {
    /// The keys of `backend`, fed as its table `feeds` says.
    #[must_use]
    pub fn new(backend: &'static str, feeds: &'static [(&'static str, Feed)]) -> Self {
        Self { backend, feeds, read: Arc::default(), checked: BTreeMap::new() }
    }

    /// The component to open the window with: it reads every key at each
    /// render.
    #[must_use]
    pub fn root(&self) -> KeyReader {
        KeyReader { read: Arc::clone(&self.read) }
    }

    /// What the component read last of the key called `name`.
    #[must_use]
    pub fn last(&self, name: &str) -> Option<String> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .and_then(|values| values.last().cloned())
    }

    /// Checks that the component has read `value` of `key`, now that the host
    /// says so.
    ///
    /// # Panics
    ///
    /// The component's last value is another one; or `value` is what the key
    /// had before the host changed (its default, at the first check), which
    /// a host that feeds nothing passes too.
    pub fn arrived<T: EnvValue>(&mut self, key: &EnvKey<T>, value: &T) {
        let (backend, name) = (self.backend, key.name());
        let value = format!("{value:?}");
        let before =
            self.checked.get(name).cloned().unwrap_or_else(|| format!("{:?}", key.default_value()));
        assert_ne!(
            value, before,
            "{backend}: `{name}` had this value before the host changed, so reading it proves nothing"
        );
        assert_eq!(
            self.last(name).as_deref(),
            Some(value.as_str()),
            "{backend}: the host's value of `{name}` did not reach the component in the window"
        );
        self.checked.insert(name, value);
    }

    /// Checks the table itself, once every key it says the host feeds was
    /// seen to arrive.
    ///
    /// # Panics
    ///
    /// See the [module](self): a key without a row, a row without a key, a
    /// fed key that no [`Self::arrived`] checked, or an unfed one that the
    /// component read another value of than its default.
    pub fn finish(self) {
        let faults = self.faults();
        assert!(faults.is_empty(), "{}:\n{}", self.backend, faults.join("\n"));
    }

    fn faults(&self) -> Vec<String> {
        let mut faults = Vec::new();
        let read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows = BTreeSet::new();
        for (name, _) in self.feeds {
            if !rows.insert(*name) {
                faults.push(format!("`{name}` has two rows in the table"));
            }
            if !keys::ALL.contains(name) {
                faults.push(format!("`{name}` has a row and is not one of the core's keys"));
            }
        }
        for name in keys::ALL {
            let Some(values) = read.get(name) else {
                faults.push(format!("`{name}` is not read by the component (`KeyReader`)"));
                continue;
            };
            match self.feeds.iter().find(|(row, _)| *row == name) {
                None => faults.push(format!(
                    "`{name}` has no row in the table: does this host feed it, or why not?"
                )),
                Some((_, Feed::Host)) if !self.checked.contains_key(name) => faults.push(format!(
                    "`{name}` is fed by the host, says the table, and no test saw it arrive"
                )),
                Some((_, Feed::Nothing(reason))) => {
                    let default = default_of(name);
                    if let Some(value) = values.iter().find(|value| **value != default) {
                        faults.push(format!(
                            "`{name}` is fed by nothing, says the table ({reason}), and the \
                             component read {value}"
                        ));
                    }
                }
                Some(_) => {}
            }
        }
        faults
    }
}

/// Calls `visit` with every key of the core's: one that is missing here is
/// a fault [`HostKeys::finish`] reports.
fn each_key(visit: &mut impl KeyVisitor) {
    visit.key(&keys::LOCALE);
    visit.key(&keys::LAYOUT_DIRECTION);
    visit.key(&keys::TEXT_SCALE);
    visit.key(&keys::SIZE_CLASS);
    visit.key(&keys::COLOR_SCHEME);
    visit.key(&keys::REDUCED_MOTION);
    visit.key(&keys::CONTRAST);
    visit.key(&keys::POSTURE);
    visit.key(&keys::SAFE_AREA);
    visit.key(&keys::WINDOW_MODE);
    visit.key(&keys::WINDOW_WIDTH);
    visit.key(&keys::POINTER);
    visit.key(&keys::CAPABILITIES);
    visit.key(&keys::KEY_NAMES);
    visit.key(&keys::IDIOMS);
}

/// A function over keys of every type.
trait KeyVisitor {
    fn key<T: EnvValue>(&mut self, key: &EnvKey<T>);
}

/// The default of the key called `name`, as the component writes a value.
fn default_of(name: &str) -> String {
    struct Default<'a>(&'a str, String);
    impl KeyVisitor for Default<'_> {
        fn key<T: EnvValue>(&mut self, key: &EnvKey<T>) {
            if key.name() == self.0 {
                self.1 = format!("{:?}", key.default_value());
            }
        }
    }
    let mut found = Default(name, String::new());
    each_key(&mut found);
    found.1
}

/// A component that reads every environment key at each render, as an
/// application's would.
#[derive(Debug)]
pub struct KeyReader {
    read: Arc<Mutex<Read>>,
}

impl Component for KeyReader {
    type Props = ();
    type Message = ();

    /// Reads for nobody; [`HostKeys::root`] makes one that is listened to.
    fn new((): ()) -> Self {
        Self { read: Arc::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("keys", "Host keys")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        struct Reading<'a, 'c>(&'a mut Read, &'a mut ComponentContext<'c, ()>);
        impl KeyVisitor for Reading<'_, '_> {
            fn key<T: EnvValue>(&mut self, key: &EnvKey<T>) {
                let value = format!("{:?}", self.1.env(key));
                let values = self.0.entry(key.name()).or_default();
                if values.last() != Some(&value) {
                    values.push(value);
                }
            }
        }
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        each_key(&mut Reading(&mut read, context));
        drop(read);
        self.view()
    }
    fn update(&mut self, _: Event) {}
}
