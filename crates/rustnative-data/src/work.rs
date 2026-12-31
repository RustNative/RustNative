//! Constrained background work (`PLAN.md` Milestone 47): jobs that wait
//! for the network, for external power, or until they have waited long
//! enough — the contract both mobile hosts impose on background work, stated portably.
//!
//! On a desktop there is no scheduler outside the process for an ordinary
//! application: work runs while the application runs, when its constraints
//! hold. The host answers the constraints through [`Conditions`] — on
//! Windows, `rustnative_windows::WindowsConditions` asks the power and
//! network APIs.
//!
//! Jobs live in memory only: a job still waiting when the application exits
//! is gone (its closure cannot be saved). Work that must survive an exit,
//! or run while the application does not, goes to the host's scheduler,
//! `rustnative_core::services::WorkScheduler`, which names jobs instead.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{Background, ServiceError, TaskHandle};

use crate::query::LocalFuture;

/// What must hold before a job runs: the core's portable statement of it,
/// shared with the host schedulers (`rustnative_core::services::WorkScheduler`).
pub use rustnative_core::services::WorkConstraints as Constraints;

/// The host's answers about the device. [`BackgroundWork`] asks for what a
/// waiting job needs, at each of its checks and on its own thread.
pub trait Conditions: Send + Sync {
    /// Whether the network is reachable.
    ///
    /// # Errors
    ///
    /// The host cannot say. A job that needs the network waits then, as it
    /// does without one, and the log says why.
    fn network(&self) -> Result<bool, ServiceError>;
    /// Whether the device is on external power.
    ///
    /// # Errors
    ///
    /// The host cannot say. A job that needs the power waits then, as it
    /// does without it, and the log says why.
    fn charging(&self) -> Result<bool, ServiceError>;
}

/// Conditions that are whatever they are set to — for tests and hosts
/// without the APIs.
#[derive(Debug, Default)]
pub struct FixedConditions {
    network: std::sync::atomic::AtomicBool,
    charging: std::sync::atomic::AtomicBool,
}

impl FixedConditions {
    /// Conditions with these answers.
    #[must_use]
    pub fn new(network: bool, charging: bool) -> Self {
        Self { network: network.into(), charging: charging.into() }
    }

    /// Changes the network answer.
    pub fn set_network(&self, network: bool) {
        self.network.store(network, std::sync::atomic::Ordering::Relaxed);
    }

    /// Changes the power answer.
    pub fn set_charging(&self, charging: bool) {
        self.charging.store(charging, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Conditions for FixedConditions {
    fn network(&self) -> Result<bool, ServiceError> {
        Ok(self.network.load(std::sync::atomic::Ordering::Relaxed))
    }
    fn charging(&self) -> Result<bool, ServiceError> {
        Ok(self.charging.load(std::sync::atomic::Ordering::Relaxed))
    }
}

type Job = Box<dyn FnOnce() -> LocalFuture<()>>;

struct Waiting {
    name: String,
    constraints: Constraints,
    /// When it runs whatever its constraints say, on the background's clock.
    due: Option<Duration>,
    job: Job,
}

/// Jobs waiting for their constraints; see the [module
/// documentation](self). They run in the tree of the [`Background`] it is
/// given: when that ends, its checks end too, and what still waits never
/// runs.
pub struct BackgroundWork {
    background: Background,
    conditions: Arc<dyn Conditions>,
    waiting: Rc<RefCell<Vec<Waiting>>>,
    ran: Rc<RefCell<VecDeque<String>>>,
    poller: RefCell<Option<TaskHandle>>,
    /// Whether the log has said that the network, or the power, cannot be
    /// asked for: once until it can be again.
    said: [Cell<bool>; 2],
}

impl fmt::Debug for BackgroundWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackgroundWork")
            .field("waiting", &self.waiting.borrow().len())
            .finish_non_exhaustive()
    }
}

impl BackgroundWork {
    /// How many of the latest started jobs' names [`Self::started`] keeps.
    pub const STARTED_KEPT: usize = 64;

    /// A work queue asking `conditions`, checked every `every`.
    pub fn new(
        background: &Background,
        conditions: Arc<dyn Conditions>,
        every: Duration,
    ) -> Rc<Self> {
        let work = Rc::new(Self {
            background: background.clone(),
            conditions,
            waiting: Rc::new(RefCell::new(Vec::new())),
            ran: Rc::new(RefCell::new(VecDeque::new())),
            poller: RefCell::new(None),
            said: [Cell::new(false), Cell::new(false)],
        });
        let weak = Rc::downgrade(&work);
        let sleeper = background.clone();
        let poller = background.spawn_upkeep(async move {
            loop {
                sleeper.sleep(every).await;
                match weak.upgrade() {
                    Some(work) => work.check(),
                    None => break,
                }
            }
        });
        *work.poller.borrow_mut() = Some(poller);
        work
    }

    /// Queues `job` to run once `constraints` hold, or their
    /// [`max_delay`](Constraints::max_delay) from now is over.
    pub fn schedule<F, Fut>(&self, name: impl Into<String>, constraints: Constraints, job: F)
    where
        F: FnOnce() -> Fut + 'static,
        Fut: std::future::Future<Output = ()> + 'static,
    {
        self.waiting.borrow_mut().push(Waiting {
            name: name.into(),
            constraints,
            due: constraints.max_delay.map(|delay| self.background.now().saturating_add(delay)),
            job: Box::new(move || Box::pin(job())),
        });
        self.check();
    }

    /// Runs every job whose constraints hold now.
    pub fn check(&self) {
        let now = self.background.now();
        let needed = |needs: fn(&Constraints) -> bool| {
            self.waiting.borrow().iter().any(|job| needs(&job.constraints))
        };
        let network = needed(|constraints| constraints.network)
            && self.holds(0, "the network", self.conditions.network());
        let charging = needed(|constraints| constraints.charging)
            && self.holds(1, "external power", self.conditions.charging());
        let ready = {
            let mut waiting = self.waiting.borrow_mut();
            let (ready, rest): (Vec<_>, Vec<_>) = waiting.drain(..).partition(|job| {
                let due = job.due.is_some_and(|due| now >= due);
                due || ((!job.constraints.network || network)
                    && (!job.constraints.charging || charging))
            });
            *waiting = rest;
            ready
        };
        for job in ready {
            let mut ran = self.ran.borrow_mut();
            if ran.len() == Self::STARTED_KEPT {
                ran.pop_front();
            }
            ran.push_back(job.name);
            drop(ran);
            self.background.spawn_local((job.job)());
        }
    }

    /// Whether `answer` says that `what` is there; one that is no answer is
    /// logged, once until there is an answer again.
    fn holds(&self, said: usize, what: &str, answer: Result<bool, ServiceError>) -> bool {
        let before = self.said[said].replace(answer.is_err());
        answer.unwrap_or_else(|error| {
            if !before {
                rustnative_core::log::error(&format!(
                    "rustnative-data: the host cannot say whether there is {what}, so the jobs \
                     that need it wait: {error}"
                ));
            }
            false
        })
    }

    /// The names of the latest jobs started (at most
    /// [`Self::STARTED_KEPT`]), oldest first.
    #[must_use]
    pub fn started(&self) -> Vec<String> {
        self.ran.borrow().iter().cloned().collect()
    }

    /// How many jobs are waiting.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.waiting.borrow().len()
    }
}

impl Drop for BackgroundWork {
    fn drop(&mut self) {
        if let Some(poller) = self.poller.borrow_mut().take() {
            poller.cancel();
        }
    }
}
