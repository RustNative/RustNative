//! Structured errors for user-triggerable invalid component composition.
//!
//! The standards audit (P1.10) draws a deliberate line: an *internal*
//! impossible state (a bookkeeping map that must contain an entry the
//! runtime itself just inserted) is a framework bug and stays a `panic!`/
//! `debug_assert!` — no caller-facing API could do anything useful with it
//! anyway. A state an *application author* can trigger by writing an
//! ordinary — if mistaken — component is different: it deserves a value the
//! caller can inspect, log, or degrade against, not an opaque abort.
//!
//! [`RenderError`] covers exactly the latter category; see
//! [`crate::ComponentTree::render`] and [`crate::ComponentTree::last_render_error`]
//! for how they are produced and surfaced. While inspection is on they are
//! in the trace too ([`crate::inspect::TraceKind::RenderError`]), and each
//! distinct one is written once to the error log ([`crate::log`]).

use std::error::Error;
use std::fmt;

/// A problem detected while rendering the declarative component tree that
/// originates from how an application composed its own components, rather
/// than from a framework-internal invariant violation.
///
/// Rendering does not abort when one of these is detected: the tree still
/// completes a structurally consistent (if not fully correct) pass — the
/// offending duplicate is simply not registered a second time — so a host
/// can keep the application on screen and surface the error through its own
/// diagnostics rather than lose the whole session to one composition bug.
///
/// `component` is the component's key path in its window (`/list/row-7`,
/// under the window's state key), as in [`crate::RenderRecord::path`];
/// it is empty for a root with no state key.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RenderError {
    /// A component's own declarative `view`/`render` output used the same
    /// local node key more than once. Every node a component authors
    /// directly must have a unique key among that component's *own* output;
    /// nodes contributed by a nested managed child are scoped independently
    /// (see [`crate::identity`]) and never conflict with their parent's keys.
    DuplicateNodeKey {
        /// The component whose authored view contained the duplicate.
        component: String,
        /// The key used more than once.
        key: String,
    },
    /// A component composed two children under one key in a single render.
    /// The key names one component instance, so the second child takes the
    /// first one's place: the first is updated with the second's props, or
    /// removed when the second is of another type.
    DuplicateChildKey {
        /// The component that composed the children.
        component: String,
        /// The key used more than once.
        key: String,
    },
    /// A component called `ComponentContext::effect` with the same key more
    /// than once during a single render. Effect keys, like node keys, must
    /// be unique within one component's render.
    DuplicateEffectKey {
        /// The component that declared the duplicate effect.
        component: String,
        /// The key that was declared more than once.
        key: String,
    },
    /// A component used one key for two deferred values
    /// (`ComponentContext::deferred`) in a single render. The first one
    /// stands; the others were not computed.
    DuplicateDeferredKey {
        /// The component that declared the values.
        component: String,
        /// The key used more than once.
        key: String,
    },
    /// A component used a deferred value's key (`ComponentContext::deferred`)
    /// for a value of another type than in its last render. The new value
    /// replaced the earlier one and starts from nothing.
    DeferredType {
        /// The component that declared the values.
        component: String,
        /// The key used for both.
        key: String,
    },
    /// A task or effect produced a value that is not its component's
    /// `Message` type, so there was nothing to deliver it to and it was
    /// dropped. Work with no message goes through
    /// `ComponentContext::background`.
    MessageType {
        /// The component the value was addressed to.
        component: String,
        /// The component's type, whose `Message` was expected.
        component_type: &'static str,
    },
    /// Components kept invalidating each other: after the most passes one
    /// render makes, these still had to render again. Usually a provided
    /// value that a reader, by rendering, changes back. The next pump goes
    /// on with them, once; after that they wait for the tree's next change.
    Unsettled {
        /// The components still waiting to render.
        components: Vec<String>,
    },
    /// One transaction asked for more windows than it may open: usually
    /// windows that open windows from their first render. The ones asked
    /// for after that were not opened.
    TooManyWindows {
        /// The most windows one transaction opens.
        limit: usize,
    },
    /// A component's output nested deeper than [`crate::Node::MAX_DEPTH`]
    /// levels. The output is cut at that depth (containers there keep no
    /// children), so what fits stays on screen and no later pass recurses
    /// past the limit.
    ///
    /// Or components nested in one another as deep as the stack of the
    /// smallest main thread allows: at most as many as levels of nodes, and
    /// fewer where each takes much of it, as in a debug build. The child
    /// that would have been one too many is not made; an empty container
    /// stands in its place. Near that limit, a chain that was made when only
    /// its end rendered can be cut when all of it renders, which takes more
    /// of the stack: the child cut off goes, and its state with it.
    TooDeep {
        /// The component whose output was cut, or whose child was refused.
        component: String,
        /// How many levels it nested: the most a tree may, or as many
        /// components as were in one another.
        limit: usize,
    },
}

/// A component's path as a message names it.
struct Named<'a>(&'a str);

impl fmt::Display for Named<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            f.write_str("the root component")
        } else {
            write!(f, "component `{}`", self.0)
        }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateNodeKey { component, key } => write!(
                f,
                "{} used the node key {key:?} more than once in a single render; every node a \
                 component authors directly must have a unique key",
                Named(component)
            ),
            Self::DuplicateChildKey { component, key } => write!(
                f,
                "{} composed two children under the key {key:?} in a single render; each child \
                 needs its own key",
                Named(component)
            ),
            Self::DuplicateEffectKey { component, key } => write!(
                f,
                "{} registered the effect key {key:?} more than once in a single render; effect \
                 keys must be unique within one component's render",
                Named(component)
            ),
            Self::DuplicateDeferredKey { component, key } => write!(
                f,
                "{} used the key {key:?} for more than one deferred value in a single render; each \
                 deferred value needs its own key",
                Named(component)
            ),
            Self::DeferredType { component, key } => write!(
                f,
                "{} used the key {key:?} for deferred values of different types; each deferred \
                 value needs its own key",
                Named(component)
            ),
            Self::MessageType { component, component_type } => write!(
                f,
                "a task of {} finished with a value that is not `{component_type}`'s Message \
                 type, and it was dropped; use `background()` for work with no message",
                Named(component)
            ),
            Self::Unsettled { components } => {
                f.write_str("rendering did not settle: ")?;
                for (index, component) in components.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", Named(component))?;
                }
                f.write_str(
                    " still had to render again after the last pass; look for a provided value \
                     that a component reading it changes back",
                )
            }
            Self::TooManyWindows { limit } => write!(
                f,
                "more than {limit} windows were asked for at once; the rest were not opened"
            ),
            Self::TooDeep { component, limit } => write!(
                f,
                "{} rendered a tree nested deeper than {limit} levels; it was cut at that depth",
                Named(component)
            ),
        }
    }
}

impl Error for RenderError {}

/// Why [`crate::ComponentTree::edit_component`] changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EditError {
    /// No component has this key path.
    NoComponent {
        /// The key path asked for.
        path: String,
    },
    /// The component does not take this value for this field
    /// ([`crate::Component::edit`]).
    NotEditable {
        /// The component's key path.
        path: String,
        /// The field asked for.
        field: String,
        /// The value it was to have.
        value: serde_json::Value,
    },
    /// The component panicked over the value.
    Panicked {
        /// The component's key path.
        path: String,
        /// The field asked for.
        field: String,
        /// The panic's message.
        message: String,
    },
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoComponent { path } => write!(f, "no component at `{path}`"),
            Self::NotEditable { path, field, value } => {
                write!(f, "`{path}` does not make `{field}` editable to {value}")
            }
            Self::Panicked { path, field, message } => {
                write!(f, "`{path}` failed to edit `{field}`: {message}")
            }
        }
    }
}

impl Error for EditError {}
