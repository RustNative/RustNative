//! What changed and can stop or change an application, as `rustnative upgrade`
//! looks for it: one row for each change, under the heading of
//! `docs/migration.md` that has the code before and after.
//!
//! A row says how the change shows in the text of a project, if it does. What
//! does not show there is listed for a person to go through. A few rows name what
//! came after 80d185bcb and changed again: they are for a project that followed
//! the framework from commit to commit.

/// How a change shows in a project.
#[derive(Debug, Clone, Copy)]
pub enum Look {
    /// These tokens in a `.rs` or `.rsx` file, however they are spaced, in a
    /// macro too, and in no comment. A `…` is anything in between, in one
    /// statement and with its brackets closed. A text in quotes is that whole
    /// text.
    Code(&'static str),
    /// The same, in a file that has this name as well: for a word that much
    /// else is called by.
    Beside(&'static str, &'static str),
    /// A text that begins so, and does not go on with one of these.
    Text(&'static str, &'static [&'static str]),
    /// A crate that a `Cargo.toml` names.
    Dependency(&'static str),
}

use Look::{Beside, Code, Dependency, Text};

/// One change.
#[derive(Debug, Clone, Copy)]
pub struct Break {
    /// Where to look for it. Empty: only a person can tell, or a codemod does.
    pub looks: &'static [Look],
    /// Whether a codemod of the same release does it, and names each place that
    /// it leaves.
    pub codemod: bool,
    /// What it is now, and what to do.
    pub note: &'static str,
}

/// The changes under one heading of `docs/migration.md`.
#[derive(Debug, Clone, Copy)]
pub struct Part {
    /// The heading, without its `#`.
    pub heading: &'static str,
    /// The changes, in the order of the page.
    pub breaks: &'static [Break],
}

const fn find(looks: &'static [Look], note: &'static str) -> Break {
    Break { looks, codemod: false, note }
}

const fn ask(note: &'static str) -> Break {
    Break { looks: &[], codemod: false, note }
}

const fn done(note: &'static str) -> Break {
    Break { looks: &[], codemod: true, note }
}

/// The release that all of these came with: none was published before it.
pub const RELEASE: &str = "0.1.0";

/// Every heading of `docs/migration.md` that has changes, in its order.
pub const PARTS: &[Part] = &[
    Part {
        heading: "Give the platform the application itself",
        breaks: &[
            done("`Platform::run` and `rustnative_host::run` take the application itself"),
            done("`AppIdentity::new` and `with_app_id` check the id and answer a `Result`"),
            ask("a run whose platform and application both come from another file: rustc names it"),
            find(
                &[Code("Application::take"), Code("application.take()"), Code("app.take()")],
                "`Application::take` is gone: a backend of your own is given the application",
            ),
            find(
                &[Code("Platform for")],
                "a backend's `run` takes an `Application` and answers a `RunError`",
            ),
        ],
    },
    Part {
        heading: "Say what a computed length is below zero",
        breaks: &[
            find(
                &[Code(".margin(EdgeInsets"), Code("margin: EdgeInsets"), Code("margin={")],
                "a margin that may be negative is a `Margin`; a field `margin` always is one",
            ),
            find(
                &[Beside(".stroke_width", "Paint")],
                "a line's width is read with `Paint::line_width`",
            ),
            find(
                &[
                    Code("scroll_gutter"),
                    Code("set_keyboard_inset"),
                    Beside("slop", "GestureConfig"),
                ],
                "this length is a `u32`",
            ),
            ask(
                "a padding, a gap and a bound are `u32`: rustc names each computed one that was an \
                 `i32`; say what it is below zero",
            ),
        ],
    },
    Part {
        heading: "Match on errors, not on their text",
        breaks: &[
            find(
                &[Code("Result<…, String>")],
                "no function of the framework answers a `String` for an error, and none takes a \
                 function that does: return an `AppError`, of which `?` makes one",
            ),
            find(
                &[
                    Code("IconError::"),
                    Code("DocumentError::"),
                    Code("BuildError::"),
                    Code("DeviceError::"),
                ],
                "a `match` on this error needs a `_` arm",
            ),
            find(
                &[
                    Code("SyncError::Unreachable("),
                    Code("OperationState::Failed("),
                    Code("WorkflowError::Failed("),
                    Code("WorkflowError::Interrupted("),
                    Code("WorkerEvent::Failed"),
                    Code("StorageError("),
                    Code("MigrationError {"),
                ],
                "this holds an `AppError` where it held a `String`",
            ),
            ask("a few errors have another text: look at tests and logs that compare one"),
        ],
    },
    Part {
        heading: "An enum that may grow, a trait that is ours",
        breaks: &[
            ask(
                "a `match` on one of the enums that the page lists needs a `_` arm, and a `let` on \
                 one case an `else`: rustc names each",
            ),
            find(
                &[
                    Code("LocalExecutor for"),
                    Code("FieldValue for"),
                    Code("IntoChildren for"),
                    Beside("Handler<…> for", "rustnative_server"),
                    Code("LiveRoute for"),
                    Beside("Channel for", "rustnative_sync"),
                    Beside("Presence for", "rustnative_sync"),
                ],
                "this trait is the framework's own: use an `async fn` for a `Handler`, a `LocalHub` \
                 for the last two",
            ),
        ],
    },
    Part {
        heading: "An answer that says that there is none",
        breaks: &[
            find(
                &[
                    Code("Policy<…> for"),
                    Code("ChallengeStore for"),
                    Code("DeferredStore for"),
                    Code("DeploymentAdapter for"),
                    Beside("Authority for", "rustnative_sync"),
                    Code("PrintService for"),
                    Code("SerialService for"),
                    Code("WorkScheduler for"),
                    Beside("Conditions for", "rustnative_data"),
                ],
                "its answers are `Result`s: put each in `Ok`, and give an error, not a \"no\", \
                 where it could not be found out",
            ),
            find(
                &[Code("with_revocation("), Code("edge::serve"), Code("edge::answer")],
                "the function it is given answers a `Result`, and an error where it could not \
                 find out",
            ),
            find(
                &[
                    Code(".start_registration("),
                    Code(".start_sign_in("),
                    Code(".printers("),
                    Beside(".ports(", "SerialService"),
                    Beside(".is_pending(", "WorkScheduler"),
                    Code("AndroidWork::is_pending"),
                    Beside(".status(", "DeploymentAdapter"),
                ],
                "it answers a `Result`: pass its error on with `?`",
            ),
            find(
                &[Code("PasskeyError(")],
                "it is `PasskeyError::Refused(`; `PasskeyError::Store` is no wrong passkey: answer \
                 the error it holds",
            ),
        ],
    },
    Part {
        heading: "What is not public any more",
        breaks: &[
            find(
                &[
                    Code("NotSend"),
                    Code("client::Island"),
                    Code("client::Note"),
                    Code("IslandKind"),
                    Code("ServerRender::register"),
                    Code("css::layout_css"),
                    Code("css::node_rules"),
                    Code("dom::column_flow"),
                ],
                "it is not public any more, and an application should not need it",
            ),
            find(
                &[
                    Code("dom::Marks"),
                    Code("dom::Realizer"),
                    Code("client::rt"),
                    Code("ClientMessage"),
                    Code("rustnative_web::css"),
                    Code("mqtt::Packet"),
                    Code("rustnative_style::sheet"),
                    Code("rustnative_tui::decode"),
                    Code("rustnative_tui::edit"),
                    Code("rustnative_tui::probe"),
                    Code("rustnative_tui::term"),
                ],
                "it is for the framework's own tools and may change in any release; a signal is \
                 `rustnative_tui::Signal`",
            ),
        ],
    },
    Part {
        heading: "Rust 1.91",
        breaks: &[ask("the oldest Rust version is 1.91: `rustnative doctor` checks yours")],
    },
    Part {
        heading: "Who is let in, and what is kept",
        breaks: &[
            find(
                &[Code(".signed_in::<")],
                "a page behind a guard is kept for offline use only with `.kept_on_device()` after \
                 it",
            ),
            find(
                &[Code("current_sessions")],
                "a copy of the auth kit wraps this middleware in `turns_nobody_away`, or no page is \
                 kept for offline use",
            ),
            find(
                &[Code("LiveApp for")],
                "`handoff` says what an `Auto` part gives its client, by default nothing; `root` \
                 gets `None` for a new session",
            ),
            find(
                &[
                    Code(".secure_storage()"),
                    Code("secrets.get("),
                    Beside("storage.get(", "SecureStorage"),
                ],
                "a secret that Android cannot open, or in a locked keyring on Linux, is an error and \
                 not `None`",
            ),
            ask(
                "an application without the framework's sessions is known by its cookies alone, and \
                 a page gone back to begins anew when one changed: add `Sessions`, and set \
                 `PRINCIPAL_KEY`",
            ),
            ask("Live sessions begin afresh once, after the update"),
            ask("issue a bearer token's subject in the same words each time, or a write queued \
                 before is refused as another person's"),
            ask("on Windows a proxy that wants a Windows sign-in ends each request with its `407`"),
            ask(
                "on Android the main activity and a `launcher` have no task affinity: an activity \
                 of your own that joins the application's task is started without \
                 `FLAG_ACTIVITY_NEW_TASK`",
            ),
            find(
                &[Code("DeepLink")],
                "on Android a link arrives only with a scheme in `url-schemes`, or in the manifest \
                 of a Gradle project of your own",
            ),
            find(
                &[Code("ShareReceived")],
                "on Android a share arrives only with a type in `share-types`, each document of it \
                 too: text alone needs `text/plain`",
            ),
            ask("`{:?}` prints no values of requests, cookies, tokens, forms and configurations"),
        ],
    },
    Part {
        heading: "Dialogs, commands and shortcuts",
        breaks: &[
            find(
                &[Code("DialogProps {"), Code("<Dialog"), Code("Dialog::new")],
                "the component that performs the cancel command declares it; Enter confirms a \
                 dialog that is not `destructive`, and under one that is, no command of the page",
            ),
            find(
                &[Beside("KeyCode::Enter", "Shortcut")],
                "under a dialog Enter goes to what is in the dialog alone",
            ),
            find(
                &[Beside("KeyCode::Escape", "Shortcut")],
                "under a dialog Escape goes to what is in the dialog alone",
            ),
            find(
                &[Code("CommandPaletteProps {"), Code("<CommandPalette")],
                "`dismiss` is the command that Escape invokes; without one it does nothing",
            ),
            find(
                &[Beside(".hidden(", "Menu"), Beside(".hidden(", "with_command")],
                "a menu that is hidden takes its items' shortcuts with it: leave it out of the view",
            ),
            ask(
                "of several commands with one shortcut the one declared nearest the focus gets the \
                 key, then the first on the page",
            ),
        ],
    },
    Part {
        heading: "Controls",
        breaks: &[
            find(
                &[Code(".read_only(")],
                "this holds for every control with a value, on every host",
            ),
            find(
                &[Code("TreeViewProps {"), Code("<TreeView")],
                "`selected` and `activated` are stores that the component holds, or the selection \
                 is lost with each render; Enter on an item with children opens it and does not \
                 write `activated`",
            ),
            find(
                &[Code("ListViewProps {"), Code("<ListView")],
                "only the current row is a stop of Tab, and the arrows take the focus along; Enter \
                 and Space click it",
            ),
            find(
                &[Beside("KeyCode::Enter", "ListItem"), Beside("KeyCode::Enter", "TreeItem")],
                "a row that is a button answers Enter with `Event::Click` itself: answer one of \
                 the two",
            ),
            find(
                &[
                    Beside("<Toolbar", "rustnative_components"),
                    Beside("Toolbar::", "rustnative_components"),
                    Code("AccessibilityRole::Toolbar"),
                    Code("tab_bar"),
                    Code("TabList"),
                ],
                "its buttons or tabs are one stop of Tab, with the arrow keys along them",
            ),
            find(
                &[Code("AdaptiveNavigation")],
                "it shows whole names, and its sidebar is at least 240 wide",
            ),
            ask("a disabled link has no `href` on the web"),
            ask("what a parent sets on a child's output lasts until the parent renders again"),
            ask("a child's output that a component keeps in its state goes back to what it was \
                 when that component renders: show what is in the props"),
            ask("in a table \"NaN\" and \"inf\" are text; an opacity in brackets is rounded to a \
                 whole percentage"),
        ],
    },
    Part {
        heading: "Focus, keys and text",
        breaks: &[
            find(
                &[
                    Code("Event::KeyDown"),
                    Code("RecordedEvent::KeyDown"),
                    Code("WireEvent::KeyDown"),
                ],
                "it has `repeated`, whether the key is held down: `Event::key_down` builds a first \
                 press",
            ),
            ask("an Enter or a Space that is held down presses a button or runs a command once"),
            find(
                &[Code("FocusLost"), Code("FocusGained")],
                "a component hears `FocusLost` when a render removes the node with the focus, and a \
                 tab bar on Android tells both",
            ),
            find(
                &[Code("KeyCode::Tab")],
                "Tab arrives at no component on Android, and leaves a field of several lines on GTK",
            ),
            ask("on Android Tab passes by a control that is not `focusable`, as it does elsewhere"),
            ask("on Android a key that a shortcut or a dialog took is taken until it is up"),
            ask("on Windows a field of several lines gives and takes `\\n`"),
            ask(
                "on Windows and GTK a key pressed in an open list, calendar or menu is that one's alone",
            ),
            ask(
                "on Windows a text field takes text of any length: it stopped at some 30,000 characters",
            ),
            find(
                &[Code("AccessibilityInfo::new(")],
                "on GTK a button, check box or radio button named this way takes no focus without \
                 `.focusable(true)`, as elsewhere",
            ),
        ],
    },
    Part {
        heading: "Windows and the application's end",
        breaks: &[
            find(
                &[Code("WindowStateChanged")],
                "it comes only when the state changes: `Event::WindowResized` tells of the size",
            ),
            find(
                &[Code("WindowResized")],
                "in a terminal it comes only when the size changed, and not after `fg`: listen to \
                 `Lifecycle::Resuming`",
            ),
            find(&[Code("Lifecycle::Terminating")], "in a terminal no input comes after it"),
            ask(
                "on Windows and GTK a panic in answer to `Lifecycle::Terminating` is returned by `run`",
            ),
        ],
    },
    Part {
        heading: "How a page looks",
        breaks: &[ask(
            "a child is capped at what its parent offers: look at each page, and give a container \
             `Overflow::Scroll` where all of it is to be reached",
        )],
    },
    Part {
        heading: "Texts and pictures",
        breaks: &[
            ask("a locale's texts may come from its parent first, as `es-MX` from `es-419`"),
            ask(
                "two catalogues for one language are refused, as `iw.ftl` beside `he.ftl`: keep one \
                 (docs/i18n.md)",
            ),
            ask("a picture of more than 67,108,864 pixels is refused"),
            ask("on Linux, TGA, PNM, XPM, XBM and unusual TIFF pictures are refused"),
            ask("a photo is shown upright on Windows and Linux, as its camera was held"),
        ],
    },
    Part {
        heading: "Tests",
        breaks: &[
            find(
                &[
                    Beside(".click(", "rustnative_headless"),
                    Beside(".press(", "rustnative_headless"),
                    Beside(".tab(", "rustnative_headless"),
                ],
                "it reaches nothing behind an open dialog, and `press` does what the key does",
            ),
            find(
                &[Beside(".type_text(", "rustnative_headless")],
                "it is an error when the field stops taking text on the way",
            ),
            find(
                &[Code("relaunch_with_deep_link")],
                "it runs no destructor: call `flush` before it, or `terminate_and_relaunch`",
            ),
        ],
    },
    Part {
        heading: "Components",
        breaks: &[
            find(
                &[Beside("Strings {", "STRINGS")],
                "it has the fields `percent`, `sorted_ascending` and `sorted_descending`",
            ),
            find(
                &[
                    Code("DataTableProps {"),
                    Code("SectionedViewProps {"),
                    Code("<DataTable"),
                    Code("<SectionedView"),
                ],
                "it has a `label`, and a sectioned view an `activated`",
            ),
            find(
                &[Code("ListSelection"), Code("TreeNav"), Code("GridNav"), Code("DateEntry")],
                "its `key` takes `rtl`",
            ),
            find(
                &[Code("NavigationStyle"), Code("style_for"), Code("mark_destructive")],
                "it is gone",
            ),
            find(&[Code("next_radio")], "it is `next_in_group`"),
            find(&[Code("TextFieldProps {")], "it has the field `masked`"),
            find(
                &[Beside("\"list\"", "ListView"), Beside("\"tree\"", "TreeView")],
                "neither `list` nor `tree` takes the focus: a test gives it to a row",
            ),
        ],
    },
    Part {
        heading: "Client modules",
        breaks: &[
            find(
                &[Code("rustnative_web::client]"), Code("#[client]")],
                "build the page's client module: it is refused where its JavaScript would not do \
                 what the Rust does, and the message has the line to write",
            ),
            ask("an `impl` of a trait inside a client module is refused, but for `Default`, \
                 `ServerFn`, `ApiSchema` and a trait of the module's own: move one that only the \
                 server uses outside the module"),
            ask(
                "some pages show something else without a change, as the browser does now what Rust \
                 does: look at `contains`, at `x += f()` and at an `f32` that is printed",
            ),
        ],
    },
    Part {
        heading: "The web's runtime",
        breaks: &[
            find(
                &[Code("BrowserEncoding"), Code("event_from_json"), Code("live::encode(")],
                "it takes other arguments",
            ),
            find(
                &[Code("note_form"), Code("note_link"), Code("note_pending")],
                "write `form::form`, `form::link` and `pending`",
            ),
            find(
                &[Code("rustnative_web::client::Traits"), Code("client::Traits")],
                "it is `rustnative_core::wire::WireTraits`",
            ),
            find(
                &[Beside(".publish(", "Effects")],
                "what an island publishes ends with its page: keep what pages share in `fx.store`",
            ),
            find(
                &[Beside(".notify(", "Effects")],
                "in Chrome on Android it needs `ServerApp::pwa`",
            ),
            ask("the ids of child components' elements are other ones: look at styles and tests"),
        ],
    },
    Part {
        heading: "Live sessions",
        breaks: &[
            find(
                &[Beside(".mount(", "LiveServer")],
                "it takes who is let in: `mount::<User>(app, path, |route| \
                 route.signed_in::<User>())`",
            ),
            find(
                &[Code("LiveClient")],
                "its last clone ends the connection and the session: keep one for as long as \
                 something shows it",
            ),
            find(
                &[Code("LiveClient::connect"), Code("LiveClient::connect_as")],
                "it answers a `Result`; to a server on another machine it is `LiveConnect::to` with \
                 `wss://` and your TLS",
            ),
            find(
                &[
                    Code("ServerFrame::"),
                    Code("ClientFrame::"),
                    Code("WireNode {"),
                    Code("HostFacts {"),
                ],
                "the frames have other fields and new variants",
            ),
            find(
                &[Beside(".now(", "LiveClient")],
                "a view of your own hands on `Seen::carets` and `Seen::focus`",
            ),
            find(
                &[Beside(".drain(", "LiveServer")],
                "it gives a `Result`, and goes only to an address that `LiveServer::instances` \
                 names, written with `ws://` or `wss://`; a page stays at its own scheme, host \
                 and port",
            ),
            ask("a native client goes on after a drain to another address only if that is in its \
                 `.instances`"),
            ask("the names of live parts are ASCII letters, digits, `-` and `_`"),
            ask("a client of another make that closes with code 1000 ends its session"),
        ],
    },
    Part {
        heading: "Sync, MQTT and devices",
        breaks: &[
            find(
                &[Code("Push {"), Code("Pull {"), Code("PushReply {"), Code("SyncReport {")],
                "it has other fields: `epoch`, and a report `skewed`",
            ),
            find(&[Code("SyncError::")], "it has `TooLarge`, for a `413`"),
            find(
                &[Code("take_reports")],
                "it is gone: read `report()`, and call `sent(&report)` once it is sent",
            ),
            find(&[Beside(".report(", "Twin")], "it answers a `Reported`"),
            find(
                &[Beside(".incoming(", "MqttClient"), Beside(".incoming(", "LocalBus")],
                "it is an `Incoming`, with the same `recv` and `try_recv`",
            ),
            find(
                &[Code("MqttClient::connect"), Code("MqttClientOptions {")],
                "with a login a broker on another machine wants `MqttClient::over` with TLS, or the \
                 new field `allow_plain_http`",
            ),
            find(
                &[
                    Code("server_fn::call"),
                    Code("fetch_component"),
                    Code("HttpSync::new"),
                    Code("ClientConfig {"),
                    Beside("follow(", "rustnative_durable"),
                    Beside("cancel(", "rustnative_durable"),
                ],
                "it sends headers to another machine only by `https`, or where `allow_plain_http` \
                 says that plain text is meant",
            ),
            find(
                &[Beside(".publish(", "MqttClient")],
                "it returns when the message is written; `publish_confirmed` when the broker has it",
            ),
            find(
                &[Code("MqttLimits"), Code("BrokerLimits"), Beside("Packet::", "mqtt")],
                "it has more fields or variants; a client that takes less than `min_send_rate` is \
                 cut off, so set that below your slowest line",
            ),
            find(
                &[Beside("LocalHub", "rustnative_sync")],
                "it drops a silent member at its timeout by itself, and that one has to `join` again",
            ),
        ],
    },
    Part {
        heading: "Server and deployment",
        breaks: &[
            find(
                &[Code("Db::get"), Beside(".run(|", "Db"), Beside(".get(|", "Db")],
                "it only reads: write through `Db::write` or `Db::transaction`",
            ),
            find(&[Dependency("rusqlite")], "it has to be 0.41, or use `db::rusqlite`"),
            find(&[Code("encrypt_with"), Dependency("p256")], "the `SecretKey` is `p256` 0.14's"),
            find(
                &[Beside(".promote(", "LocalAdapter")],
                "to less than 100 percent it is refused where nothing can serve the rest",
            ),
            find(
                &[Code("Unalterable")],
                "it has `possible_renames`; a new `NOT NULL` column needs a default",
            ),
            find(
                &[Beside(".deploy(", "LocalAdapter")],
                "a revision on another machine wants `allow_plain_http()`",
            ),
            find(
                &[
                    Beside("StatusCode::", "Page"),
                    Beside(".headers_mut()", "Page"),
                    Beside("StatusCode::", "ServerError"),
                    Beside(".headers_mut()", "ServerError"),
                ],
                "a status, a cookie or a header that a handler sets on a page or an error is \
                 sent now: a content policy among them needs the page's nonce, and one that \
                 `after` middleware adds too is sent twice",
            ),
            ask("a migration that leaves rows without the row they refer to is refused"),
            ask("a `401`, a `403`, a sign-in and a sign-out are not cached"),
            ask("`deploy export` names no `RUSTNATIVE_RESOURCE_*`, and the files of `compliance` \
                 have other names in them"),
        ],
    },
    Part {
        heading: "Stored data",
        breaks: &[
            find(
                &[Code("Planned {"), Code("dry_run(")],
                "`Planned::from` is an `Option<u32>`: `None` if the store could not read the key",
            ),
            find(
                &[Beside(".restore(", "SyncedCollection")],
                "it refuses a snapshot that does not say whose it is, as each from before: call \
                 `set_owner` first, and `restore_unowned` for an old one",
            ),
        ],
    },
    Part {
        heading: "Durable work",
        breaks: &[
            find(
                &[Beside(".signal(", "LocalEngine"), Code("signal_raw")],
                "it answers `Signalled`: start the execution first, or the signal is refused",
            ),
            find(
                &[Code("EdgeRequest"), Code("edge::answer"), Code("AlarmClock for")],
                "a request has a `key`, an answer `headers` to send, and an alarm clock `noted` and \
                 `note`",
            ),
            find(
                &[Code("supervise("), Code("spawn_supervised(")],
                "all restarts come back after a run that was long enough",
            ),
        ],
    },
    Part {
        heading: "Files that programs exchange",
        breaks: &[
            find(&[Code("FormatTable")], "the encoders take one, with a version"),
            ask(
                "the update manifest, the bodies of `/_sync/*` and the package index have a `format`",
            ),
        ],
    },
    Part {
        heading: "Linux and Windows",
        breaks: &[
            find(
                &[Code("Tray::show")],
                "it takes a last argument, `refused`: `|_| {}` to go without",
            ),
            ask("an answer that breaks off is an error on Windows"),
            ask("on Linux a request's own `User-Agent` goes out alone"),
            ask(
                "on Windows a cookie that a redirecting answer sets is not sent on with the next request",
            ),
        ],
    },
    Part {
        heading: "An application that updates itself",
        breaks: &[
            find(
                &[
                    Code("Updater::new"),
                    Code("mark_interactive"),
                    Code("update::activate"),
                    Beside(".stage(", "Updater"),
                    Code("AndroidUpdater::"),
                    Beside(".install(", "AndroidUpdater"),
                ],
                "it takes `TrustedKey`s, a `Version` and a reader",
            ),
            find(
                &[
                    Beside("Installation", "rustnative_update"),
                    Beside("Installation", "Updater"),
                    Beside("Installation", "AndroidUpdater"),
                    Code("UpdateManifest"),
                    Beside("Decision::", "rustnative_update"),
                    Beside("Decision::", "Updater"),
                    Beside("Decision::", "AndroidUpdater"),
                    Code("UpdateError::"),
                ],
                "a version is a `Version`, only what `check` answers can be staged, and there are \
                 new variants",
            ),
            find(
                &[Code("stage_model"), Code("from_play")],
                "it takes the same two arguments as `stage`, and `from_play` answers a `Result`",
            ),
            find(
                &[Code("version_matches"), Code("PackageError::")],
                "it answers a `Result`; `PackageError` has `Unreadable`",
            ),
            ask("publish each update manifest again: one of an older format is refused"),
        ],
    },
    Part {
        heading: "Backends and interop",
        breaks: &[
            find(
                &[Dependency("rustnative-conformance")],
                "a driver has new methods and suites: write them, or name a gap for each",
            ),
            find(
                &[Code("InputRequest::"), Code("RenderCause::")],
                "there is a new variant: `Focus`, `Child`",
            ),
            find(
                &[Code("ServiceError {"), Code("ServiceError::new")],
                "it has a `kind`: `ServiceError::unavailable` where the platform's part is missing",
            ),
            find(
                &[Code("Registration"), Beside("deliver(", "rustnative_interop")],
                "a `Registration` comes from `Deliveries::register`, and `deliver` takes nothing \
                 more",
            ),
            find(
                // Of this machine, or the name of an SVG and not its address.
                &[Text("http://", &["localhost", "127.", "[::1]", "0.0.0.0", "www.w3.org"])],
                "Android 8 refuses an address in the clear too, as Android 9 does: serve over HTTPS",
            ),
            find(
                &[Code("inspect::request")],
                "it refuses an endpoint that is not on a loopback address: forward the port over SSH",
            ),
            ask("a debuggable Android build without `debug-assertions` leaves the inspector out: \
                 turn them on, or `inspect-in-release` of `rustnative-core`"),
            ask("a list of allowed crates gets one name more, `rustnative-file-access`"),
        ],
    },
    Part {
        heading: "Where the rest stands",
        breaks: &[
            find(
                &[Beside("deadline", "Constraints"), Beside("deadline", "WorkConstraints")],
                "`WorkConstraints::deadline` is `max_delay`, a time from when the job is scheduled",
            ),
            find(
                &[Code("Db::writer"), Beside(".writer(", "Db")],
                "it is `Db::blocking_writer` (docs/server.md)",
            ),
            find(
                &[Beside(".enqueue(", "Jobs"), Beside(".enqueue(", "jobs")],
                "it is async: add `.await` (docs/server.md)",
            ),
            find(
                &[
                    Code("Query::new"),
                    Code("with_hosts"),
                    Code("schema::diff"),
                    Code("Schema::parse"),
                ],
                "it answers a `Result` (docs/server.md)",
            ),
            find(&[Code("add_missing_columns")], "it takes `&'static str`s (docs/server.md)"),
            find(&[Code("RowPolicies")], "a rule returns a `Condition` (docs/server.md)"),
            find(
                &[
                    Beside("parse2::<Markup", "rustnative_markup"),
                    Beside(": Markup", "rustnative_markup"),
                ],
                "call `parse_markup`: it does not implement `Parse` (docs/components.md)",
            ),
            find(
                &[Code("take_written(")],
                "it keeps at most 1 MiB: `take_written_counted` says what it left out (docs/tui.md)",
            ),
            ask("scripts: the options and answers of the command line are in docs/cli.md, \
                 \"Migration notes\""),
            ask("a copy of a feature kit: docs/packages.md has a security advisory"),
            ask(
                "styles that were read leniently are refused: docs/styling.md, \"Migration notes\"",
            ),
            ask(
                "markup evaluates each attribute value once, in the order it is written, and nests \
                 within `MAX_DEPTH`; a spread with generic arguments goes in braces \
                 (docs/components.md, \"Migration notes\")",
            ),
            ask("a broken `rustnative.toml` is a compile error"),
            ask("read the \"Migration\" notes of the crates and pages you use"),
        ],
    },
];
