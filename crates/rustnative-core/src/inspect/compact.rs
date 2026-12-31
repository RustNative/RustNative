//! The reduced form for constrained targets: deferred formatting.
//!
//! A device with no second screen, and no room for formatting code, emits
//! each diagnostic as a frame — a message id from a [`FormatTable`] both
//! sides share, then its arguments — over whatever it has (a debug probe,
//! a serial line); the host holds the table and formats. The device pays
//! for a few bytes per message and no format strings.
//!
//! A frame is the table's version (LEB128), `id` (LEB128), the argument count
//! (one byte), then each argument: tag `0` and a LEB128 integer, or tag `1`,
//! a LEB128 length, and UTF-8 bytes. Every frame names the version, because
//! a probe may be attached at any of them: a device whose table is not the
//! host's is said to be one, rather than shown with the wrong messages.
//!
//! ```
//! use rustnative_core::inspect::compact::{Arg, TRACE, decode, encode};
//!
//! let mut frames = Vec::new();
//! encode(&mut frames, &TRACE, 1, &[Arg::Text("Root/counter".into()), Arg::Text("event".into())]);
//! assert_eq!(decode(&frames, &TRACE)?, ["render Root/counter cause=event"]);
//! # Ok::<(), rustnative_core::inspect::compact::CompactError>(())
//! ```

use std::fmt;

use super::trace::{PassInfo, TraceEntry, TraceKind};

/// Message templates, by id; `{}` is replaced by each argument in turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatTable {
    version: u32,
    formats: &'static [&'static str],
}

impl FormatTable {
    /// Version `version` of a table: `formats`. Whatever a device in use
    /// was built with, a change to any of them is the next version.
    #[must_use]
    pub const fn new(version: u32, formats: &'static [&'static str]) -> Self {
        Self { version, formats }
    }
}

/// The trace's table: what [`encode_trace`] emits and [`format_trace`]
/// produces directly. Entry `n` is `TraceFrame` `n`'s format, so the two
/// cannot drift apart (`L3-F32`: a failure was framed with an id the table
/// did not have, and vanished).
pub const TRACE: FormatTable = FormatTable::new(1, &TraceFrame::FORMATS);

/// The frames a trace entry is made of; each one's discriminant is its
/// message id in [`TRACE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
enum TraceFrame {
    Event,
    Render,
    Skip,
    Tasks,
    Edit,
    Failure,
    RenderError,
}

impl TraceFrame {
    /// Every frame, in id order.
    const ALL: [Self; 7] = [
        Self::Event,
        Self::Render,
        Self::Skip,
        Self::Tasks,
        Self::Edit,
        Self::Failure,
        Self::RenderError,
    ];

    /// Every frame's format, in id order.
    const FORMATS: [&'static str; 7] = [
        Self::ALL[0].format(),
        Self::ALL[1].format(),
        Self::ALL[2].format(),
        Self::ALL[3].format(),
        Self::ALL[4].format(),
        Self::ALL[5].format(),
        Self::ALL[6].format(),
    ];

    const fn format(self) -> &'static str {
        match self {
            Self::Event => "event {} handled={} cost={}us",
            Self::Render => "render {} cause={}",
            Self::Skip => "skip {}",
            Self::Tasks => "tasks delivered cost={}us",
            Self::Edit => "edit {} field={} cost={}us",
            Self::Failure => "failure {} attempt={} message={}",
            Self::RenderError => "render error: {}",
        }
    }

    const fn id(self) -> u16 {
        self as u16
    }
}

/// One argument.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Arg {
    /// An integer.
    Int(u64),
    /// Text.
    Text(String),
}

impl fmt::Display for Arg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(value) => write!(f, "{value}"),
            Self::Text(value) => f.write_str(value),
        }
    }
}

/// A stream that does not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompactError {
    /// A frame of another version of the table: the two were built from
    /// different ones.
    OtherTable {
        /// The version the frame names.
        found: u64,
        /// The version of the table given.
        reads: u32,
    },
    /// The stream ends inside a frame.
    Truncated,
    /// A message id the table does not have.
    UnknownMessage(u64),
    /// An argument tag other than `0` or `1`.
    BadTag(u8),
    /// Text that is not UTF-8.
    BadText,
}

impl fmt::Display for CompactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherTable { found, reads } => write!(
                f,
                "the frame is of version {found} of the format table, and this program has \
                 version {reads}"
            ),
            Self::Truncated => f.write_str("the stream ends inside a frame"),
            Self::UnknownMessage(id) => write!(f, "message {id} is not in the format table"),
            Self::BadTag(tag) => write!(f, "argument tag {tag} is neither integer nor text"),
            Self::BadText => f.write_str("a text argument is not UTF-8"),
        }
    }
}

impl std::error::Error for CompactError {}

fn put(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

#[cfg_attr(never_panics, no_panic::no_panic)]
fn take(bytes: &[u8], at: &mut usize) -> Result<u64, CompactError> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at).ok_or(CompactError::Truncated)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(CompactError::Truncated)
}

/// The bytes of a text: their number, then they themselves.
#[cfg_attr(never_panics, no_panic::no_panic)]
fn text<'a>(bytes: &'a [u8], at: &mut usize) -> Result<&'a [u8], CompactError> {
    let length = usize::try_from(take(bytes, at)?).map_err(|_| CompactError::Truncated)?;
    let end = at.checked_add(length).ok_or(CompactError::Truncated)?;
    let text = bytes.get(*at..end).ok_or(CompactError::Truncated)?;
    *at = end;
    Ok(text)
}

/// Links them for the proof: what nothing calls is left out, and proves
/// nothing.
#[cfg(never_panics)]
mod linked {
    use super::{CompactError, take, text};

    #[used]
    static TAKE: fn(&[u8], &mut usize) -> Result<u64, CompactError> = take;
    #[used]
    static TEXT: for<'a> fn(&'a [u8], &mut usize) -> Result<&'a [u8], CompactError> = text;
}

/// Appends one frame: message `id` of `table` with `args`.
pub fn encode(out: &mut Vec<u8>, table: &FormatTable, id: u16, args: &[Arg]) {
    put(out, u64::from(table.version));
    put(out, u64::from(id));
    out.push(u8::try_from(args.len()).unwrap_or(u8::MAX));
    for arg in args.iter().take(usize::from(u8::MAX)) {
        match arg {
            Arg::Int(value) => {
                out.push(0);
                put(out, *value);
            }
            Arg::Text(text) => {
                out.push(1);
                put(out, u64::try_from(text.len()).unwrap_or(u64::MAX));
                out.extend_from_slice(text.as_bytes());
            }
        }
    }
}

/// Formats every frame in `bytes` with `table`.
///
/// # Errors
///
/// The first frame that does not decode.
pub fn decode(bytes: &[u8], table: &FormatTable) -> Result<Vec<String>, CompactError> {
    let mut at = 0;
    let mut lines = Vec::new();
    while at < bytes.len() {
        let found = take(bytes, &mut at)?;
        if found != u64::from(table.version) {
            return Err(CompactError::OtherTable { found, reads: table.version });
        }
        let id = take(bytes, &mut at)?;
        let format = usize::try_from(id)
            .ok()
            .and_then(|index| table.formats.get(index))
            .ok_or(CompactError::UnknownMessage(id))?;
        let count = *bytes.get(at).ok_or(CompactError::Truncated)?;
        at += 1;
        let mut args = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let tag = *bytes.get(at).ok_or(CompactError::Truncated)?;
            at += 1;
            args.push(match tag {
                0 => Arg::Int(take(bytes, &mut at)?),
                1 => {
                    let text = text(bytes, &mut at)?.to_vec();
                    Arg::Text(String::from_utf8(text).map_err(|_| CompactError::BadText)?)
                }
                other => return Err(CompactError::BadTag(other)),
            });
        }
        lines.push(fill(format, &args));
    }
    Ok(lines)
}

fn fill(format: &str, args: &[Arg]) -> String {
    let mut out = String::new();
    let mut args = args.iter();
    let mut pieces = format.split("{}").peekable();
    while let Some(piece) = pieces.next() {
        out.push_str(piece);
        if pieces.peek().is_some() {
            out.push_str(&args.next().map(ToString::to_string).unwrap_or_default());
        }
    }
    out
}

/// A trace entry's frames and their arguments, in order.
fn frames(entry: &TraceEntry) -> Vec<(TraceFrame, Vec<Arg>)> {
    let cost = Arg::Int(entry.micros);
    let text = |value: &str| Arg::Text(value.to_owned());
    let pass_frames = |pass: &PassInfo| {
        let rendered = pass
            .rendered
            .iter()
            .map(|render| (TraceFrame::Render, vec![text(&render.component), text(&render.cause)]));
        let skipped =
            pass.skipped.iter().map(|component| (TraceFrame::Skip, vec![text(component)]));
        rendered.chain(skipped).collect::<Vec<_>>()
    };
    let (head, pass) = match &entry.kind {
        TraceKind::Event { event, handled, pass, .. } => (
            (TraceFrame::Event, vec![text(event), text(if *handled { "yes" } else { "no" }), cost]),
            pass.as_ref(),
        ),
        TraceKind::Tasks { pass } => ((TraceFrame::Tasks, vec![cost]), Some(pass)),
        TraceKind::Edit { component, field, pass } => {
            ((TraceFrame::Edit, vec![text(component), text(field), cost]), Some(pass))
        }
        TraceKind::Failure { component, message, attempt } => (
            (
                TraceFrame::Failure,
                vec![text(component), Arg::Int(u64::from(*attempt)), text(message)],
            ),
            None,
        ),
        TraceKind::RenderError { message } => {
            ((TraceFrame::RenderError, vec![text(message)]), None)
        }
    };
    std::iter::once(head).chain(pass.map(pass_frames).unwrap_or_default()).collect()
}

/// `entry` as the device would emit it.
#[must_use]
pub fn encode_trace(entry: &TraceEntry) -> Vec<u8> {
    let mut out = Vec::new();
    for (frame, args) in frames(entry) {
        encode(&mut out, &TRACE, frame.id(), &args);
    }
    out
}

/// `entry` formatted directly — what the host shows after decoding.
#[must_use]
pub fn format_trace(entry: &TraceEntry) -> Vec<String> {
    frames(entry).into_iter().map(|(frame, args)| fill(frame.format(), &args)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect::RenderInfo;

    #[test]
    fn a_trace_round_trips_through_the_compact_form() {
        let entry = TraceEntry {
            seq: 3,
            window: 1,
            micros: 1_234_567,
            kind: TraceKind::Event {
                event: "Click { target: NodeId(5) }".into(),
                handled: true,
                target: None,
                pass: Some(PassInfo {
                    rendered: vec![RenderInfo { component: "Root".into(), cause: "event".into() }],
                    skipped: vec!["Root/list".into(), "Root/ünïcode".into()],
                }),
            },
        };
        let bytes = encode_trace(&entry);
        assert_eq!(decode(&bytes, &TRACE).unwrap(), format_trace(&entry));
        assert_eq!(
            format_trace(&entry)[0],
            "event Click { target: NodeId(5) } handled=yes cost=1234567us"
        );
        // Smaller than the JSON it replaces.
        assert!(bytes.len() < serde_json::to_vec(&entry).unwrap().len());
        // Every prefix of a valid stream but the whole is truncated or
        // decodes fewer frames; none panics.
        for end in 0..bytes.len() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "only that this does not panic is under test, not what it returns"
            )]
            let _ = decode(&bytes[..end], &TRACE);
        }
        assert_eq!(decode(&[1, 9, 0], &TRACE), Err(CompactError::UnknownMessage(9)));
        assert_eq!(decode(&[1, 0, 1, 7], &TRACE), Err(CompactError::BadTag(7)));
    }

    // OWED Task 1.9: a device built with another table was read with this
    // one's messages.
    #[test]
    fn a_frame_of_another_table_is_refused_by_its_version() {
        const LATER: FormatTable = FormatTable::new(2, &["event {}", "layout {}"]);
        let mut frames = Vec::new();
        encode(&mut frames, &TRACE, 2, &[Arg::Text("Root".into())]);
        encode(&mut frames, &LATER, 1, &[Arg::Text("Root".into())]);
        let refused = decode(&frames, &TRACE).unwrap_err();
        assert_eq!(refused, CompactError::OtherTable { found: 2, reads: 1 });
        let said = refused.to_string();
        assert!(said.contains("version 2") && said.contains("version 1"), "{said}");
    }

    // The table on the wire: a change to it is version 2, here and in
    // `docs/formats.md`.
    #[test]
    fn version_1_of_the_trace_table_is_frozen() {
        assert_eq!(TRACE.version, 1);
        assert_eq!(
            TRACE.formats,
            [
                "event {} handled={} cost={}us",
                "render {} cause={}",
                "skip {}",
                "tasks delivered cost={}us",
                "edit {} field={} cost={}us",
                "failure {} attempt={} message={}",
                "render error: {}",
            ]
        );
        let frames = [1, 2, 1, 1, 4, b'R', b'o', b'o', b't', 1, 3, 1, 0, 0xac, 0x02];
        assert_eq!(decode(&frames, &TRACE).unwrap(), ["skip Root", "tasks delivered cost=300us"]);
    }

    // L3-F32
    #[test]
    fn every_trace_kind_round_trips_through_the_compact_form() {
        let pass = PassInfo {
            rendered: vec![RenderInfo { component: "Root".into(), cause: "event".into() }],
            skipped: vec!["Root/list".into()],
        };
        // One of each kind, each named by the one before it: a new kind does
        // not build until it stands here.
        let after = |kind: Option<&TraceKind>| {
            Some(match kind {
                None => TraceKind::Event {
                    event: "Click".into(),
                    handled: false,
                    pass: None,
                    target: None,
                },
                Some(TraceKind::Event { .. }) => TraceKind::Tasks { pass: pass.clone() },
                Some(TraceKind::Tasks { .. }) => TraceKind::Edit {
                    component: "Root".into(),
                    field: "count".into(),
                    pass: pass.clone(),
                },
                Some(TraceKind::Edit { .. }) => TraceKind::Failure {
                    component: "Root/chart".into(),
                    message: "boom".into(),
                    attempt: 2,
                },
                Some(TraceKind::Failure { .. }) => {
                    TraceKind::RenderError { message: "twice".into() }
                }
                Some(TraceKind::RenderError { .. }) => return None,
            })
        };
        for kind in std::iter::successors(after(None), |kind| after(Some(kind))) {
            let entry = TraceEntry { seq: 1, window: 0, micros: 7, kind };
            let formatted = format_trace(&entry);
            assert!(formatted.iter().all(|line| !line.is_empty()), "{formatted:?}");
            assert_eq!(decode(&encode_trace(&entry), &TRACE), Ok(formatted), "{entry:?}");
        }
        for (id, frame) in TraceFrame::ALL.iter().enumerate() {
            assert_eq!(usize::from(frame.id()), id);
            assert_eq!(TRACE.formats[id], frame.format());
        }
    }
}
