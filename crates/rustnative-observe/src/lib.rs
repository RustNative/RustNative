//! Observability (`PLAN.md` Milestone 51): structured logs, metrics, and
//! traces in an OpenTelemetry-shaped model (`C70`), exported as JSON to
//! stdout, a file, or an OTLP/HTTP collector — and one trace across the
//! client and the server, through the `traceparent` header.
//!
//! ```
//! use rustnative_observe::{Level, Telemetry, Tracer, memory::MemoryExporter};
//!
//! // Off until the person agrees; the application keeps their choice.
//! let telemetry = Telemetry::default();
//! telemetry.set_consent(true);
//! let exporter = MemoryExporter::default();
//! let tracer = Tracer::new("notes", &telemetry, vec![Box::new(exporter.clone())])
//!     .allowing(&["rows"]);
//! {
//!     let span = tracer.span("render", None).attribute("rustnative.component", "NoteList");
//!     tracer.log(Level::Info, "rendered", &[("rows", 12.into())], span.context());
//! }
//! assert_eq!(exporter.spans()[0].name, "render");
//! assert_eq!(exporter.logs()[0].trace_id.as_ref(), Some(&exporter.spans()[0].trace_id));
//! assert_eq!(exporter.logs()[0].attributes["rows"], 12);
//! ```
//!
//! **Consent.** Telemetry is opt-in: [`Telemetry`] starts off and remembers
//! the person's choice, and a [`Tracer`] calls no exporter without it
//! (`docs/telemetry-policy.md`). A process that is not about a person at the
//! machine, such as a server, uses [`Telemetry::granted`].
//!
//! **Privacy.** Names, messages and failures are literals of the program,
//! and an attribute is exported only when its key is listed
//! ([`conventions::EXPORTED`], [`Tracer::allowing`]). Requests are described
//! by route, never by path or URL.
//!
//! **Values.** An [`Exporter`] is given a value as it was recorded, control
//! characters and all: one that writes text escapes them. The lines of
//! [`StdoutExporter`] and [`FileExporter`] are JSON with every control
//! character escaped, so a value neither ends a line nor reaches a terminal.
//!
//! # Migration (layer solidity, U48)
//!
//! - **`Tracer::new`** takes the [`Telemetry`] second, and every exporter is
//!   behind it: standard output, files and your own too. **A server that
//!   logged before writes nothing until it passes `&Telemetry::granted()`**;
//!   `Telemetry::default()` compiles there and is silent.
//! - **Attributes and log fields** outside [`conventions::EXPORTED`] are left
//!   out, counted ([`Tracer::left_out`]), and each key is named once in a
//!   warning; name yours with [`Tracer::allowing`]. Keys are
//!   `&'static str`, and text past [`trace::MAX_TEXT`] bytes is cut off.
//!   `URL_FULL`, `URL_PATH` and `path_of` are gone; `HTTP_ROUTE`,
//!   `URL_TEMPLATE`, `SERVER_ADDRESS` and `host_of` stand in their place.
//! - **A service name** is a `&'static str`, in `Tracer::new` and in
//!   [`Exporter`]; `String::leak` makes one of a name read at the start.
//! - **Span names, log messages and [`ActiveSpan::fail`]** take a
//!   `&'static str`; put a value in an attribute.
//! - **[`ActiveSpan::context`]** is an `Option`: a span that is not recorded
//!   has only its parent's. `server::RequestSpan` holds an `Option` too, and
//!   no longer fails a handler when tracing is not set up. [`SpanContext`]
//!   has methods in place of its fields, knows whether it is `sampled`, and
//!   is serialized as its `traceparent`; reading one refuses upper-case
//!   digits, a zero span id and version `ff`, as W3C says.
//! - **[`TracedHttp`]** wraps an `Arc<dyn HttpService>`. `within` returns a
//!   service for that parent instead of changing the shared one. A client
//!   span is named by its method, and by its route after
//!   [`TracedHttp::route`]; it no longer carries the path. As before, an
//!   answer with a 4xx or 5xx status is not a failed span.
//! - **`server::middleware`** takes a `server::Caller`: only a `Trusted` one
//!   continues the trace it sends. Server spans are named by route, and one
//!   without an answer is a failure.
//! - **[`OtlpExporter::new`]** takes the [`Telemetry`] by reference and an
//!   `Executor`, and sends by itself; `ready` is gone, `flush` takes a
//!   time limit and says what became of the records ([`Flushed`]), clones
//!   share one queue, and logs are sent as well.
//!   `otlp_traces` takes each record with its service. A span that did not
//!   fail has no OTLP status, where it had `OK`.
//! - **[`FileExporter::open`]** takes the size at which the file is replaced.
//! - **Lost records** are reported by the exporter that lost them, as a log
//!   record with [`conventions::LOST`], with what it next exports.
//! - **[`Metrics`]** refuses a wrong name where it was written into the
//!   text ([`MetricError`]). Names are `&'static str`, a value of your own
//!   goes in a label, and a histogram leaves out a value that is not finite.
//!
//! # Migration (layer solidity, U51)
//!
//! - **[`Exporter::span`] and [`Exporter::log`]** take the [`Consent`] the
//!   record was made under, after the service. One that sends or writes at
//!   once can ignore it; one that keeps records keeps it with each, and asks
//!   [`Consent::is_current`] before the record goes out.
//! - **`StdoutExporter`** is made with [`StdoutExporter::new`], which can
//!   fail. It and [`FileExporter`] write on a thread of their own: a line is
//!   in the file after `flush(limit)`, or once the exporter is dropped, not
//!   when the span ends. Call `flush` before `std::process::exit`.
//! - **[`OtlpExporter`]** loses the records of a tracer that was given
//!   another [`Telemetry`] than it was.
//! - **A second `FileExporter`** on a file that one has open is an error,
//!   whichever process has it open. Give each process that runs at the same
//!   time a file of its own. An empty file stays beside a log, `<log>.lock`.
//!
//! # Migration (2026-12, typed errors)
//!
//! `SpanContext::try_from` returns a [`NotATraceparent`] instead of a
//! `&'static str`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod conventions;
pub mod export;
pub mod memory;
pub mod metrics;
mod otlp;
#[cfg(feature = "server")]
pub mod server;
pub mod trace;

pub use export::{Exporter, FileExporter, Flushed, OtlpExporter, StdoutExporter};
pub use metrics::{Counter, Histogram, MetricError, Metrics};
pub use trace::{
    ActiveSpan, Consent, Level, LogRecord, NotATraceparent, SpanContext, SpanKind, SpanRecord,
    Telemetry, TracedHttp, Tracer,
};
