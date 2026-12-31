//! Tracing a `rustnative-server` application: every request is a server
//! span named by its route, continuing the trace of a caller it trusts.

use std::sync::{Arc, Mutex, PoisonError};

use rustnative_server::RequestContext;
use rustnative_server::app::{After, Before, Outcome, turns_nobody_away};

use crate::conventions::{HTTP_METHOD, HTTP_ROUTE, HTTP_STATUS, verb};
use crate::trace::{ActiveSpan, SpanContext, SpanKind, Tracer};

/// Whose `traceparent` header a server believes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Caller {
    /// Every request comes from the application's own clients or services,
    /// and continues the trace it names.
    Trusted,
    /// Anyone may call. A request starts a trace of its own: a stranger's
    /// header could otherwise file its requests under any trace it knows.
    Untrusted,
}

/// The request's span context, for handlers that start child spans; `None`
/// when the request is not traced.
#[derive(Debug, Clone, Default)]
pub struct RequestSpan(pub Option<SpanContext>);

impl rustnative_server::FromRequest for RequestSpan {
    fn from_request(request: &RequestContext) -> Result<Self, rustnative_server::ServerError> {
        Ok(request.value::<Self>().cloned().unwrap_or_default())
    }
}

/// The span in progress for a request (ended by the after-middleware).
struct Open(Arc<Mutex<Option<ActiveSpan>>>);

/// Writes how a request ended into its span: an answer, with its status, is
/// a failure from 500 on. An `interrupted` request is one whatever its
/// status: the server says `500` in place of a handler that panicked, and
/// `503` for one that took too long or was cancelled, whose span keeps the
/// text it began with.
fn conclude(span: &ActiveSpan, status: u16, interrupted: bool) {
    span.set(HTTP_STATUS, status);
    if !interrupted {
        span.answered();
        if status >= 500 {
            span.fail("server error");
        }
    } else if status == 500 {
        span.fail("panicked");
    }
}

/// The middleware pair that traces requests with `tracer`, continuing the
/// traces of a trusted `caller`.
///
/// A request whose handler panicked, took too long or was cancelled has a
/// span that says so and counts as a failure. One that a later middleware, a
/// gate or the CSRF check refused, and a deferred write answered from its
/// first run, have an answer like any other. Register the pair first for its
/// span to cover the others. Requests that reach no route have no span.
#[must_use]
pub fn middleware(tracer: Tracer, caller: Caller) -> (Before, After) {
    let before = turns_nobody_away(Arc::new(move |request: &mut RequestContext| {
        let parent = match caller {
            Caller::Trusted => {
                request.header("traceparent").and_then(SpanContext::from_traceparent)
            }
            Caller::Untrusted => None,
        };
        let span = tracer.start(SpanKind::Server, parent.as_ref(), || {
            format!("{} {}", verb(request.method().as_str()), request.route())
        });
        span.unanswered();
        span.set(HTTP_METHOD, verb(request.method().as_str()));
        span.set(HTTP_ROUTE, request.route());
        if let Some(context) = span.context() {
            request.insert(RequestSpan(Some(context.clone())));
        }
        if span.is_recording() {
            request.insert(Open(Arc::new(Mutex::new(Some(span)))));
        }
        Ok(())
    }));
    let after: After =
        Arc::new(|request: &RequestContext, response: &mut rustnative_server::Response| {
            if let Some(Open(open)) = request.value::<Open>() {
                // Out of the lock before the span ends: ending it calls the
                // exporters (CON-9).
                let span = open.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(span) = span {
                    let interrupted = request.outcome() == Some(Outcome::Interrupted);
                    conclude(&span, response.status().as_u16(), interrupted);
                }
            }
        });
    (before, after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Telemetry;
    use crate::memory::MemoryExporter;

    // U48 re-review R4: only an interrupted request is a failure whatever
    // its status; a refusal and a replay are answers like a handler's.
    #[test]
    fn a_span_fails_by_how_its_request_ended() {
        let exporter = MemoryExporter::default();
        let tracer = Tracer::new("server", &Telemetry::granted(), vec![Box::new(exporter.clone())]);
        for (status, interrupted, failure) in [
            (200, false, None),
            (403, false, None),
            (500, false, Some("server error")),
            (500, true, Some("panicked")),
            (503, true, Some("ended before an answer")),
        ] {
            let span = tracer.start(SpanKind::Server, None, String::new);
            span.unanswered();
            conclude(&span, status, interrupted);
            drop(span);
            let span = exporter.spans().pop().unwrap();
            assert_eq!(span.attributes[HTTP_STATUS], status);
            let said = span.error.as_deref();
            let matches = said.is_some() == failure.is_some()
                && said.unwrap_or_default().starts_with(failure.unwrap_or_default());
            assert!(matches, "{status}: said {said:?}, not {failure:?}");
        }
    }
}
