//! State machines on enums (`PLAN.md` Milestone 47, `C10`), whose states
//! own their work: entering a state may start tasks, and leaving it cancels
//! them.
//!
//! [`MachineState::transitions`] is the machine's declared shape: what the
//! diagram draws and what [`StateMachine::check`] reads. A debug build
//! reports what is wrong with it in the framework's log when a machine is made,
//! and a transition the machine makes that is not declared when it makes it.

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::rc::Rc;

use rustnative_core::{Background, TaskHandle};

/// A state of a [`StateMachine`], usually an enum.
pub trait MachineState: Clone + PartialEq + fmt::Debug + 'static {
    /// What the machine reacts to.
    type Event;

    /// The state `event` leads to from this one, or `None` when this state
    /// ignores it.
    fn next(&self, event: &Self::Event) -> Option<Self>;

    /// The state's name in the diagram.
    fn name(&self) -> &'static str;

    /// Every transition, as `(from, event, to)` names, for the diagram and
    /// for [`StateMachine::check`].
    fn transitions() -> &'static [(&'static str, &'static str, &'static str)];

    /// Runs on entering this state. Tasks started through `scope` are
    /// cancelled when the machine leaves it.
    fn enter(&self, scope: &StateScope) {
        let _ = scope;
    }
}

/// Something wrong with a machine's declared transitions; see
/// [`StateMachine::check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MachineProblem {
    /// No path of transitions leads from the initial state to this one.
    Unreachable {
        /// The state's name.
        state: &'static str,
    },
    /// The transition is never taken: the state it leaves is unreachable, or
    /// an earlier transition leaves that state on the same event. Where the
    /// state entered depends on more than the event, its name says on what:
    /// `failed [retries left]` and `failed [no retries]`.
    Dead {
        /// The state it leaves.
        from: &'static str,
        /// The event.
        event: &'static str,
        /// The state it enters.
        to: &'static str,
    },
}

impl fmt::Display for MachineProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable { state } => write!(f, "state {state} is unreachable"),
            Self::Dead { from, event, to } => {
                write!(f, "transition {from} --> {to} : {event} is never taken")
            }
        }
    }
}

/// The work belonging to one visit to one state.
pub struct StateScope {
    background: Background,
    tasks: RefCell<Vec<TaskHandle>>,
}

impl fmt::Debug for StateScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateScope")
            .field("tasks", &self.tasks.borrow().len())
            .finish_non_exhaustive()
    }
}

impl StateScope {
    /// Starts `work`, cancelled when the machine leaves the state.
    pub fn spawn(&self, work: impl Future<Output = ()> + 'static) {
        let handle = self.background.spawn_local(work);
        self.tasks.borrow_mut().push(handle);
    }

    /// The background work handle, for delays and offloading.
    #[must_use]
    pub fn background(&self) -> &Background {
        &self.background
    }
}

impl Drop for StateScope {
    fn drop(&mut self) {
        for task in self.tasks.borrow_mut().drain(..) {
            task.cancel();
        }
    }
}

/// A current state and its scope.
///
/// ```
/// use rustnative_data::{MachineState, StateMachine};
///
/// #[derive(Debug, Clone, PartialEq)]
/// enum Upload { Idle, Sending, Done }
/// enum Event { Start, Finish, Reset }
///
/// impl MachineState for Upload {
///     type Event = Event;
///     fn next(&self, event: &Event) -> Option<Self> {
///         match (self, event) {
///             (Self::Idle, Event::Start) => Some(Self::Sending),
///             (Self::Sending, Event::Finish) => Some(Self::Done),
///             (_, Event::Reset) => Some(Self::Idle),
///             _ => None,
///         }
///     }
///     fn name(&self) -> &'static str {
///         match self { Self::Idle => "Idle", Self::Sending => "Sending", Self::Done => "Done" }
///     }
///     fn transitions() -> &'static [(&'static str, &'static str, &'static str)] {
///         &[("Idle", "Start", "Sending"), ("Sending", "Finish", "Done"), ("Done", "Reset", "Idle")]
///     }
/// }
///
/// let diagram = StateMachine::<Upload>::to_mermaid();
/// assert!(diagram.contains("Idle --> Sending : Start"));
/// ```
pub struct StateMachine<S: MachineState> {
    state: S,
    scope: Option<Rc<StateScope>>,
    background: Option<Background>,
}

impl<S: MachineState> fmt::Debug for StateMachine<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateMachine").field("state", &self.state).finish_non_exhaustive()
    }
}

impl<S: MachineState> StateMachine<S> {
    /// A machine in `initial`, which is entered now when `background` is
    /// given (the state's work needs somewhere to run).
    ///
    /// A debug build writes what [`Self::check`] finds to the framework's log. It
    /// is not an error here, because a machine may be made in a later state
    /// (restored from storage, say) from which not every state is reachable:
    /// assert that `check` of the first state is empty in a test.
    pub fn new(initial: S, background: Option<Background>) -> Self {
        if cfg!(debug_assertions) {
            for problem in Self::check(&initial) {
                rustnative_core::log::error(&format!(
                    "rustnative-data: {}, starting at {}: {problem}",
                    std::any::type_name::<S>(),
                    initial.name()
                ));
            }
        }
        let mut machine = Self { state: initial, scope: None, background };
        machine.enter();
        machine
    }

    fn enter(&mut self) {
        self.scope = None; // leaving: the previous state's tasks end here
        if let Some(background) = &self.background {
            let scope = Rc::new(StateScope {
                background: background.clone(),
                tasks: RefCell::new(Vec::new()),
            });
            self.state.enter(&scope);
            self.scope = Some(scope);
        }
    }

    /// What is wrong with the declared transitions of a machine starting at
    /// `initial`: the states it cannot reach, in the order they are declared,
    /// then the transitions it never takes.
    ///
    /// It reads [`MachineState::transitions`] alone. It cannot tell that the
    /// list leaves out a state altogether, nor that
    /// [`MachineState::next`] never takes a transition the list has.
    #[must_use]
    pub fn check(initial: &S) -> Vec<MachineProblem> {
        let transitions = S::transitions();
        let mut reached = vec![initial.name()];
        let mut next = 0;
        while let Some(&state) = reached.get(next) {
            for (from, _, to) in transitions {
                if *from == state && !reached.contains(to) {
                    reached.push(to);
                }
            }
            next += 1;
        }
        let mut problems: Vec<MachineProblem> = Vec::new();
        for state in transitions.iter().flat_map(|(from, _, to)| [*from, *to]) {
            let problem = MachineProblem::Unreachable { state };
            if !reached.contains(&state) && !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        for (index, &(from, event, to)) in transitions.iter().enumerate() {
            let taken_before = transitions[..index]
                .iter()
                .any(|(earlier, on, _)| (*earlier, *on) == (from, event));
            if taken_before || !reached.contains(&from) {
                problems.push(MachineProblem::Dead { from, event, to });
            }
        }
        problems
    }

    /// The current state.
    pub fn state(&self) -> &S {
        &self.state
    }

    /// Feeds `event`; returns whether the state changed.
    pub fn send(&mut self, event: &S::Event) -> bool {
        match self.state.next(event) {
            Some(next) if next != self.state => {
                let (from, to) = (self.state.name(), next.name());
                // A change within one named state is not a transition.
                if cfg!(debug_assertions)
                    && from != to
                    && !S::transitions().iter().any(|(f, _, t)| (*f, *t) == (from, to))
                {
                    rustnative_core::log::error(&format!(
                        "rustnative-data: {} went from {from} to {to}, which its transitions() \
                         does not declare",
                        std::any::type_name::<S>()
                    ));
                }
                self.state = next;
                self.enter();
                true
            }
            _ => false,
        }
    }

    /// The machine's diagram, in Mermaid's state-diagram syntax.
    #[must_use]
    pub fn to_mermaid() -> String {
        use std::fmt::Write as _;
        let mut diagram = String::from("stateDiagram-v2\n");
        for (from, event, to) in S::transitions() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(diagram, "    {from} --> {to} : {event}");
        }
        diagram
    }
}
