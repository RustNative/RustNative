//! Event and render tracing, state history, and the per-application
//! inspection state they live in.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use super::overlay::OverlayMode;
use super::record::Recorder;
use super::server::InspectServer;
use super::{HistoryEntry, HttpTape};

/// How many trace entries, and history entries, are kept.
const KEPT: usize = 512;

/// `event`'s kind (`Click`, `Clipboard`, …), never its payload.
pub(crate) fn event_name(event: &crate::event::Event) -> String {
    // Every variant's debug text starts with its name; the payload after it
    // is discarded here, before anything keeps it.
    let debug = format!("{event:?}");
    debug.chars().take_while(char::is_ascii_alphanumeric).collect()
}

/// What the trace keeps of `event` (`L3-F41`): its kind and its target's
/// wire key (a chosen menu item's, for one), as `Click 12~save`, and that
/// key.
pub(crate) fn describe(event: &crate::event::Event) -> (String, Option<String>) {
    let name = event_name(event);
    let target = match event {
        crate::event::Event::MenuAction { item, .. } => Some(*item),
        event => event.target(),
    };
    match target.map(crate::wire::key_of) {
        Some(key) => (format!("{name} {key}"), Some(key)),
        None => (name, None),
    }
}

/// One component that rendered, and why (`C04-2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderInfo {
    /// The component's key path.
    pub component: String,
    /// Why it rendered: `initial`, `event`, `message`, `props`,
    /// `environment(<key>)`, `preference(<key>)`, `theme`, `store`, `failure`,
    /// or `forced`.
    pub cause: String,
}

/// What one render pass did: every component either rendered, with its
/// cause, or was skipped because nothing it depends on changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PassInfo {
    /// The components that rendered.
    pub rendered: Vec<RenderInfo>,
    /// The components whose previous output was reused.
    pub skipped: Vec<String>,
}

/// What one trace entry records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TraceKind {
    /// An event dispatched to a window.
    Event {
        /// The event: its kind and its target's wire key
        /// ([`crate::wire::key_of`]) — never its payload, so no typed text,
        /// pasted text, dropped path, or opened URL reaches the trace
        /// (`L3-F41`).
        event: String,
        /// Whether a component handled it.
        handled: bool,
        /// The target's wire key, if the event has one: what the overlay
        /// highlights.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// The render pass it caused, if any.
        pass: Option<PassInfo>,
    },
    /// Completed tasks delivered their results.
    Tasks {
        /// The render pass they caused.
        pass: PassInfo,
    },
    /// The inspector edited a component's state.
    Edit {
        /// The component's key path.
        component: String,
        /// The field.
        field: String,
        /// The render pass it caused.
        pass: PassInfo,
    },
    /// An error boundary contained a failure (`PLAN.md` Milestone 47).
    Failure {
        /// The boundary's key path.
        component: String,
        /// `"[redacted]"`: a panic's message is free text (it may quote
        /// what was typed), so the trace keeps that a boundary contained a
        /// failure, not why; the panic hook still prints it (U37 fix round
        /// 4). A trace from before that holds the message.
        message: String,
        /// How many failures the boundary has contained.
        attempt: u32,
    },
    /// A render found a composition mistake ([`crate::RenderError`]).
    RenderError {
        /// The error's message.
        message: String,
    },
}

/// One traced happening.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    /// Its sequence number, increasing from 1.
    pub seq: u64,
    /// The window it happened in.
    pub window: u64,
    /// How long handling it took, in microseconds — the frame cost the
    /// overlay graphs.
    pub micros: u64,
    /// What happened.
    pub kind: TraceKind,
}

/// One application's inspection state. Tracing and history cost nothing
/// until something turns inspection on: a server, an overlay, or a
/// recording.
#[derive(Default)]
pub(crate) struct Inspection {
    pub(crate) enabled: bool,
    pub(crate) seq: u64,
    pub(crate) trace: VecDeque<TraceEntry>,
    pub(crate) history: VecDeque<HistoryEntry>,
    pub(crate) server: Option<InspectServer>,
    pub(crate) overlay: Option<OverlayMode>,
    pub(crate) recorder: Option<Recorder>,
    pub(crate) http: Option<HttpTape>,
    pub(crate) quit: bool,
}

impl std::fmt::Debug for Inspection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inspection")
            .field("enabled", &self.enabled)
            .field("trace", &self.trace.len())
            .field("overlay", &self.overlay)
            .field("recording", &self.recorder.is_some())
            .finish_non_exhaustive()
    }
}

impl Inspection {
    /// Whether anything is watching.
    pub(crate) const fn active(&self) -> bool {
        self.enabled || self.overlay.is_some() || self.recorder.is_some()
    }

    /// Appends an entry, returning its sequence number.
    pub(crate) fn push(&mut self, window: u64, micros: u64, kind: TraceKind) -> u64 {
        self.seq += 1;
        if self.trace.len() == KEPT {
            self.trace.pop_front();
        }
        self.trace.push_back(TraceEntry { seq: self.seq, window, micros, kind });
        self.seq
    }

    /// Records inspectable components' state after change `seq`, when it
    /// differs from the last recorded.
    pub(crate) fn remember(
        &mut self,
        seq: u64,
        cause: String,
        states: BTreeMap<String, serde_json::Value>,
    ) {
        if states.is_empty() || self.history.back().is_some_and(|last| last.states == states) {
            return;
        }
        if self.history.len() == KEPT {
            self.history.pop_front();
        }
        self.history.push_back(HistoryEntry { seq, cause, states });
    }
}
