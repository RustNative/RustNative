//! Why an Apple backend could not run, and the window and node it concerns.

use std::fmt;

use rustnative_core::{NodeId, WindowId};

/// Where a native failure happened, as far as it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NativeContext {
    /// The window the failing operation was realizing.
    pub window: Option<WindowId>,
    /// The node the failing operation was realizing.
    pub node: Option<NodeId>,
}

impl NativeContext {
    /// No window or node known.
    #[must_use]
    pub const fn none() -> Self {
        Self { window: None, node: None }
    }

    /// The same context, naming `window`.
    #[must_use]
    pub const fn with_window(mut self, window: WindowId) -> Self {
        self.window = Some(window);
        self
    }

    /// The same context, naming `node`.
    #[must_use]
    pub const fn with_node(mut self, node: NodeId) -> Self {
        self.node = Some(node);
        self
    }
}

impl fmt::Display for NativeContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.window, self.node) {
            (Some(window), Some(node)) => write!(f, " (window {}, node {node:?})", window.get()),
            (Some(window), None) => write!(f, " (window {})", window.get()),
            (None, Some(node)) => write!(f, " (node {node:?})"),
            (None, None) => Ok(()),
        }
    }
}

/// A failure of an Apple backend.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// This build is for another system than the backend's.
    UnsupportedHost {
        /// The system the backend runs on.
        needs: &'static str,
    },
    /// The application was started on another thread than the main one,
    /// which is the only one the toolkit answers on.
    NotMainThread,
    /// A toolkit operation failed.
    Toolkit {
        /// The operation.
        operation: &'static str,
        /// What is known of why.
        detail: String,
        /// The window and node it was for.
        context: NativeContext,
    },
    /// A foreign node's view could not be made.
    ForeignUnavailable {
        /// The node's foreign kind.
        kind: String,
        /// Why.
        reason: &'static str,
        /// Which node.
        context: NativeContext,
    },
    /// Two nodes in one window's tree have the same identity.
    DuplicateNodeId {
        /// The duplicated identity.
        node: NodeId,
    },
    /// A window's tree nests deeper than `rustnative_core::Node::MAX_DEPTH`.
    TreeTooDeep {
        /// The most levels a tree may nest.
        limit: usize,
    },
    /// A component panicked inside a toolkit callback. The panic was caught
    /// there, the application's panic policy was applied, and the run ended.
    ComponentPanicked {
        /// The panic's message, when it was a string.
        message: String,
    },
}

impl Error {
    /// Fills in context the failing site could not know, without overwriting
    /// what it did.
    #[must_use]
    pub fn or_context(self, context: NativeContext) -> Self {
        let fill = |own: NativeContext| NativeContext {
            window: own.window.or(context.window),
            node: own.node.or(context.node),
        };
        match self {
            Self::Toolkit { operation, detail, context } => {
                Self::Toolkit { operation, detail, context: fill(context) }
            }
            Self::ForeignUnavailable { kind, reason, context } => {
                Self::ForeignUnavailable { kind, reason, context: fill(context) }
            }
            other => other,
        }
    }

    /// The window and node this failure concerns, when known.
    #[must_use]
    pub const fn context(&self) -> NativeContext {
        match self {
            Self::Toolkit { context, .. } | Self::ForeignUnavailable { context, .. } => *context,
            Self::DuplicateNodeId { node } => NativeContext::none().with_node(*node),
            _ => NativeContext::none(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedHost { needs } => {
                write!(f, "this backend runs only on {needs}; this build is for another system")
            }
            Self::NotMainThread => f.write_str(
                "the application must be started on the main thread, the only one the system's \
                 toolkit answers on",
            ),
            Self::Toolkit { operation, detail, context } => {
                write!(f, "{operation} failed: {detail}{context}")
            }
            Self::ForeignUnavailable { kind, reason, context } => {
                write!(f, "no view for foreign kind `{kind}`: {reason}{context}")
            }
            Self::DuplicateNodeId { node } => {
                write!(f, "two nodes in one window share the identity {node:?}")
            }
            Self::TreeTooDeep { limit } => {
                write!(f, "a window's tree nests deeper than {limit} levels")
            }
            Self::ComponentPanicked { message } => {
                write!(f, "a component panicked inside a toolkit callback: {message}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<rustnative_core::TreeError> for Error {
    fn from(error: rustnative_core::TreeError) -> Self {
        match error {
            rustnative_core::TreeError::DuplicateNodeId(node) => Self::DuplicateNodeId { node },
            rustnative_core::TreeError::TooDeep { limit } => Self::TreeTooDeep { limit },
        }
    }
}

impl From<rustnative_core::RunError<Self>> for Error {
    fn from(error: rustnative_core::RunError<Self>) -> Self {
        error.into_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_is_filled_in_without_overwriting() {
        let error = Error::Toolkit {
            operation: "making a view",
            detail: "none".to_owned(),
            context: NativeContext::none().with_node(NodeId::from_key("a")),
        }
        .or_context(
            NativeContext::none().with_window(WindowId::PRIMARY).with_node(NodeId::from_key("b")),
        );
        assert_eq!(error.context().window, Some(WindowId::PRIMARY));
        assert_eq!(error.context().node, Some(NodeId::from_key("a")));
        assert!(error.to_string().starts_with("making a view failed: none (window"));
    }
}
