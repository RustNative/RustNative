# Observability, security, and compliance

`PLAN.md` Milestone 51. This guide covers:

- diagnosing a running application: traces, logs, metrics, and crash
  reports;
- limiting what its parts can reach: grants and the isolated worker;
- generating the evidence a reviewer asks for.

## Traces, logs, and metrics

`rustnative-observe` follows OpenTelemetry's model (`C70`) and its semantic
conventions (`rustnative_observe::conventions`).

```rust
let stdout = StdoutExporter::new()?;
let tracer = Tracer::new("notes", &telemetry, vec![Box::new(stdout)]).allowing(&["rows"]);
let span = tracer.span("open notes", None).attribute(conventions::COMPONENT, "NoteList");
tracer.log(Level::Info, "loaded", &[("rows", 12.into())], span.context());
```

`telemetry` is the person's choice (see [Consent](#consent)). A server
traces its own work and passes `Telemetry::granted()`; with the default,
it writes nothing, not even to standard output.

- **What a record may say.** Span names, log messages, and failures are
  `&'static str`. Values go in attributes, and an attribute is exported only
  if its key is in `conventions::EXPORTED` or named with `allowing`; any
  other is left out. `Tracer::left_out()` counts those, and the first time
  a key is left out a warning names the key, not the value, under
  `rustnative.telemetry.left_out`. Name only keys whose values are never
  text a person typed or saw. Text past 1024 bytes is cut off, for every
  exporter.

- **One trace across the boundary.** `TracedHttp` wraps any
  `HttpService`. It traces each request as a client span and sends its
  context as `traceparent`. `http.within(span.context().cloned())` is the
  same service for requests made as children of that span, and
  `http.route("/notes/:id")` names their spans by route; without it a span
  is named by its method alone. On the server,
  `rustnative_observe::server::middleware(tracer, Caller::Trusted)` makes
  each request that reaches a route a server span that continues that
  trace, named by the route. With `Caller::Untrusted` each request starts
  its own trace: use it where anyone may call and the traces must not be
  joined by a stranger's header. A handler takes `RequestSpan` to start
  child spans.
  - The route leaves out `ServerApp::prefix`: give each mounted application
    a service name of its own.
  - A span the tracer records is always marked as sampled, also under a
    caller's that is not.
  - A span whose request got no answer is a failure and says so: a panic, a
    timeout, a cancelled request. A refusal by a later middleware, a gate or
    the CSRF check is an answer. One with a status of 500 or more is a
    failure on the server's span, not on the client's.
- **Exporters.**
  - `StdoutExporter` and `FileExporter` write one JSON object per line, on
    a thread of their own, so a slow disk holds up no request. Each holds at
    most 4096 records and 4 MiB; a record that finds no room is lost.
    Withdrawing consent drops what is held. Dropping the exporter writes the
    rest, for five seconds at most; call `flush(limit)` before
    `std::process::exit`. It answers `false` when the time was up, or when a
    record was lost since the flush before on the same thread, so each
    thread that asks is told of a loss once, by a flush whose time was not
    up (on a pool's threads, compare `lost()` instead).
    `FileExporter::open(path, max_bytes)` replaces a full file and keeps the
    one before as `<path>.1`; `lost()` counts what it could not write. Only
    a regular file is replaced: a link or `/dev/stdout` grows without a
    limit. The new file allows who the old one allowed to read and write it
    (its mode, owner, group and access list, as `rustnative_core::fs` says). A
    second exporter on a file is refused, whichever process has it open:
    give each a file of its own. An empty `<path>.lock` beside the file says
    that it is in use, and stays there. It belongs to the user who ran the
    first process: after one run as root, a service of another user is
    refused, with that file's name in the error, until it is removed. One dropped while its disk is stuck
    keeps the file after those five seconds, until the disk answers.
  - `OtlpExporter` sends spans and logs to an OpenTelemetry collector over
    OTLP/HTTP from one task on the executor it is given
    (`TokioExecutor::shared()` in an application or a server): a full batch
    at once, and the next one after it while the collector answers; the
    rest within five seconds.
    - It holds, of each signal, at most four batches and at most 4 MiB. A
      request carries one batch or about 1 MiB. A record that finds no
      room is lost.
    - When the collector is away or answers 429, 502, 503 or 504, the batch
      is tried again after a wait that doubles from five seconds to five
      minutes, shortened at random. `Retry-After`, in seconds or as a date,
      is kept to, up to five minutes. A batch that has failed for half an hour, and
      sixteen times, is given up: after 30 to 75 minutes by the waits,
      however often `flush` cuts one short. Records that came after it are
      not lost with it. A batch that is too large (413) is sent again in
      halves; one record that is too large alone is refused. Another answer
      refuses a batch at once.
    - One task sends both signals for every service: a request for spans
      that hangs holds up the logs, and a busy service can fill a queue for
      the others.
    - `flush(limit).await` on shutdown sends what is held and returns when
      the collector has answered for all of it, or after `limit`. It says
      how many records were accepted, refused, lost, and still held, and
      why. It waits out a `Retry-After`, but no other wait after a failure.
      When the executor has stopped the exporter's task, it says that
      instead of waiting.
    - A request that arrived but was not answered is sent again, so the
      collector may see a batch, or a report of losses, twice.
    - Give it the `Telemetry` its tracers have. It loses the records of a
      tracer with another one, and `lost()` counts them.
  - `MemoryExporter` is for tests.
  - An exporter of your own gets the `Consent` each record was made under.
    If it keeps the record, it keeps that too and asks `is_current()` before
    the record goes out.
- **Lost records are told of.** When `FileExporter` or `OtlpExporter` lost
  records, what it next exports carries a warning with how many, under
  `rustnative.telemetry.lost`. `OtlpExporter` sends it to `/v1/logs`, one
  for each service, within five seconds of the loss if the collector
  answers; if it refuses, the report goes with the next logs. In a file or
  on standard output, losses after the last record that is written are in no
  line: only `flush` and `lost()` tell of them, so ask before you drop the
  exporter.
- **Metrics.** `Metrics` holds counters and histograms, rendered in the
  Prometheus text format: `metrics.counter("jobs_total", &[("kind",
  "mail")])?`. Names and labels are `&'static str`, as what a record says
  is. A name Prometheus does not allow, or one used for two kinds of
  metric, is an error. A metric has at most 1000 sets of labels; the sets
  past that count together under `otel_metric_overflow="true"`. A histogram
  leaves out a value that is not finite.
- **Off costs nothing measurable.** Without consent a span allocates
  nothing (`budgets/core.toml`, `tracing_off_request_ratio`).

## Consent

Nothing leaves the machine unless the person agrees
(`docs/telemetry-policy.md`).

- **Off by default.** `Telemetry` starts off, and the application keeps
  the person's choice with `to_state` and `from_state`.
- **Enforced by the tracer.** A `Tracer` calls no exporter without
  consent, and a span that began before the person agreed is never
  exported. `OtlpExporter` checks again before it holds or sends.
- **Withdrawing it is final.** What was held is dropped, also when the
  person agrees again before the next send.

## Crash reports

`rustnative_host::install_crash_capture(&app, version)` turns crash capture on
for whichever backend the target uses, and returns whether it is on (its
docs list what each host captures: only Windows captures the process's own
failures, not just panics); the report format and its reader are
`rustnative_core::crash`, the same everywhere. Each report holds:

- the message;
- a backtrace, symbolicated in process where symbols are available;
- the application version and the operating system;
- **the UI tree as it stood**: the last tree the failing thread viewed, as
  wire JSON, as its structure alone. Every text is replaced and every key
  hashed. Numbers stay, and a key somebody can guess (`contact-` and an
  address) can be checked against its hash. Capture keeps the view itself, so
  a render costs the same with it on, and turns it into JSON only for a
  report. It is missing (`null`, and `crash show` says so) when that thread
  had viewed none or the view could not be read safely at that moment;
  nothing is waited for;
- on Windows, a minidump beside it, unless an error boundary contained the
  panic.

The report is on disk before its minidump is begun, and names it once it is
whole: a report without one is a dump that could not be written, or not in
time. Windows makes the dump from a snapshot of the process, so no other
thread is stopped for it. After a panic the thread that reports it waits for
the dump, ten seconds at most, and then goes on: the one that panicked, or for
a task's panic the one that hears of it. If that is the thread of the user
interface, its windows do not answer until then. An application that ends
meanwhile is not held up: it keeps the report and loses the dump. A crash
Windows itself raises has ten seconds to be reported in, except in the moment
before capture is fully on. Then the process is ended, at once if only the
dump is missing. If the report itself is not done it aborts, so that Windows'
own error reporting may leave a trace of the crash, and the end can come
later, as it is in Windows' hands. Of threads that crash at the same time the
first one has the dump, and a second one usually its report too, unless it
used its stack up. A crash waits for a dump already being written, so one
beside a dump that is stuck ends after ten seconds, not at once. A crash that
used the stack up is reported by another thread, or after five seconds by
itself, as too little is left there: its report has no backtrace and no tree,
and the dump has the stack. What a process leaves half-written when it ends in
the middle is removed at a later start, once it is an hour old.

Where reports go, and what each host adds:

| Host | Directory | Beyond a panic |
|---|---|---|
| Windows | `%LOCALAPPDATA%\<id>\crashes\` | a minidump per report where it can be written, except for a panic an error boundary contained; and a report for an unhandled structured exception |
| Linux | `$XDG_STATE_HOME/<id>/crashes/` (`~/.local/state/…`) | none: a fatal signal is not caught |
| Android | the package's `getFilesDir()/crashes/` | none: a native signal or an ANR is Android's own report (Play Console) |

`rustnative crash list` and `rustnative crash show <id>` read the reports.
Reports stay on the machine. Sending them is the application's choice,
under the same consent.

The tree carries no text, but two other parts can carry what a person typed.
One is the message, which is the panic's own text: `unwrap()` on an error that
quotes its input repeats that input. The other is the minidump, which holds the
stacks of the process's threads. Keep typed text out of panic messages, and
treat a minidump as personal data before you send it.

## Grants

`Services::scoped(grants)` gives one part of an application (a
third-party package, a plug-in) only what its `GrantSet` covers (`C68`).

- **Checked at every request.** HTTP is checked against the granted
  origins each time a request is made, not only when the service is
  handed out. A URL built at run time gets no further than a literal one.
- **Refused requests never leave.** They fail with "not granted".

## The isolated worker

`rustnative_windows::isolated::IsolatedWorker` runs untrusted or fragile
work in a sandboxed child process (`C67`).

- **The channel.** Messages are typed, one JSON message per line over
  pipes.
- **An AppContainer.** The worker cannot read or write the person's files,
  and cannot open a network connection. Send it the bytes it is to parse,
  not a path. It can read Windows' own files and part of the registry,
  the names of the person's installed programs included.
- **Its executable.** It may be anywhere the application can read, a
  per-user install included. It must need no DLL or file beside it: the
  container cannot open those outside `Program Files`.
- **Bounded messages.** A line over 16 MB ends the worker.
- **A job object.** The job denies the worker the clipboard, other windows,
  and system settings, and ends it when its owner drops it.
- **What is capped.** `Sandbox::memory` caps the memory the worker and every
  process it starts commit together (256 MB by default). At most 16 of them
  run at once.
- **What is not capped.** Processor time: a worker that never answers keeps
  `recv` waiting. Call `recv` where waiting is harmless.
- **Crashes.** A crash shows as the end of the channel. Restart the
  worker with `rustnative_durable::supervise`.

## Power loss

`FileStateStore` replaces files atomically with write-through. Each file
also carries a checksum, so a file torn by power loss reads as nothing
stored, never as a shorter value (`C80`). A test kills a process in the
middle of saving, and every value left behind is whole.

## Industrial services

`rustnative_core::industrial` defines `PrintService` and `SerialService`.
Windows implements them with the spooler (`WindowsPrinting`, which can also
print to a file through a document writer) and COM ports
(`WindowsSerial`).

## Accelerators

`Capability::Accelerator(AcceleratorKind::Gpu | Npu)` is answered from the
machine (`C89`):

- **GPU:** DXGI lists a hardware adapter.
- **NPU:** DXCore lists a machine-learning adapter that is not also a
  graphics adapter.

## Compliance evidence

`rustnative compliance [platform]` writes the evidence into
`target/compliance/`. It states what it has read from the project and
nothing else:

| File | Contents |
|---|---|
| `sbom.cdx.json` | CycloneDX 1.5 SBOM: the crates the application links |
| `licenses.md` | The same crates by license |
| `dependency-inventory.json` | The same crates, and where each comes from |
| `privacy-manifest.json`, `permissions.md` | What `rustnative.toml` declares, and the permissions in the Android manifest |
| `accessibility-report.json` | Accessibility results |
| `traceability.json` | Requirement traceability: each `// req: ID` comment above a test, mapped to that test |

- **The crates** are those of one build, which `sbom.cdx.json` and
  `licenses.md` name: the application's normal dependencies on `platform`
  (`rustnative compliance android`), or on what Cargo builds for by default.
  Run it once for each platform you ship. The WebAssembly subtrees are in
  the list for `web` and for the default. The crates of tests, build scripts
  and procedural macros are not, because no part of them is in the
  application's file; neither is the standard library. Only a crate from
  crates.io has a `purl`: for another it would name a stranger's crate. A
  crate that names a license file instead of a license is listed with that
  file.
- **Android permissions** are those the build puts into the manifest, the
  host library's own included. They are listed with an `[android]` table, or
  for `android`.
- **Telemetry** is `not known`, with the place to look: `rustnative.toml`
  does not say what an application sends.

See `docs/security/` for the threat models and the certification posture.
