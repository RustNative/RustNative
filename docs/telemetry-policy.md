# Telemetry policy

`PLAN.md` Milestone 51.

- **Off by default.** Nothing leaves the person's machine until they agree.
  `rustnative_observe::Telemetry` starts without consent, and the
  application stores the person's choice (`to_state` / `from_state`).
  Until then a `Tracer` calls none of its exporters, so nothing is written
  to a file or to standard output either, and `TracedHttp` adds no trace id
  of its own to a request.
- **What may be sent, with consent:** spans (names, durations, status, and
  attributes), logs, metrics, and crash reports. Span names carry the
  method and the route (`GET /notes/:id`), never a path, a query string, or
  a URL. Names, log messages, and failure texts are literals of the
  program. An attribute or a log field is sent only if its key is one of
  the semantic conventions' (`conventions::EXPORTED`) or one the
  application names with `Tracer::allowing`, and its text is cut off after
  1024 bytes. Metric names and labels are literals of the program too. A
  request's span names the host it was sent to, without the credentials.
- **What is never sent:** secrets (`Secret<T>` serializes as
  `[redacted]`), request and response bodies, text the person typed, and
  file contents. The same redaction rules apply to inspection recordings
  (Milestone 44).
- **Where it goes:** an OpenTelemetry collector the application's publisher
  names (`OtlpExporter`); there is no framework-operated endpoint.
- **Withdrawing consent** stops sending at once; batched data not yet sent
  is dropped, and is not sent if the person agrees again. A request already
  on its way to the collector is not recalled.
