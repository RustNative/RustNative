//! Every place in the workspace that makes a request or opens a connection of
//! its own, and what it can carry of who somebody is. `architecture.rs` holds
//! the sources to this list, and `logins.rs` tries each client named here.

/// What a place carries.
pub enum Carries {
    /// Who somebody is: the clients by their names in `logins.rs`, which sees
    /// that they do not send it in plain text.
    Login(&'static [&'static str]),
    /// Nothing of the kind, or it is kept in another way: which.
    Not(&'static str),
}

use Carries::{Login, Not};

/// The file, how many such places it has outside its tests, and what they carry.
pub const PLACES: &[(&str, usize, Carries)] = &[
    ("crates/rustnative/src/bench.rs", 1, Not("a measurement on this machine")),
    ("crates/rustnative/src/deploy.rs", 1, Not("the control token, on this machine")),
    ("crates/rustnative/src/emulate/wagi.rs", 1, Not("the request of a module being emulated")),
    ("crates/rustnative/src/net.rs", 1, Not("the development agent's token, on this machine")),
    ("crates/rustnative/src/web.rs", 1, Not("asks a server on this machine if it is up")),
    ("crates/rustnative-conformance/src/services.rs", 6, Not("a suite's own requests")),
    ("crates/rustnative-core/src/inspect/server.rs", 1, Not("its token, to a loopback address")),
    ("crates/rustnative-core/src/product.rs", 1, Not("a fetch of public flags")),
    ("crates/rustnative-core/src/server_fn.rs", 2, Login(&["call", "fetch_component"])),
    // Its own requests, and the copy that `BearerAuth` puts the token on.
    ("crates/rustnative-data/src/http.rs", 2, Login(&["BearerAuth"])),
    ("crates/rustnative-data/src/image.rs", 1, Not("a fetch of an image")),
    ("crates/rustnative-durable/src/operations.rs", 2, Login(&["follow", "cancel"])),
    ("crates/rustnative-observe/src/otlp.rs", 1, Not("signals, with no header of the caller's")),
    ("crates/rustnative-observe/src/trace.rs", 1, Not("a copy of a request that was made")),
    (
        "crates/rustnative-server/src/auth/oauth.rs",
        1,
        Not("a code, by https or on this machine: `only_https_or_this_machine_is_private`"),
    ),
    (
        "crates/rustnative-server/src/deploy.rs",
        1,
        Not("what a visitor sent, to this machine or by the operator's `allow_plain_http`: \
             `a_revision_on_another_machine_is_refused_unless_plain_http_is_allowed`"),
    ),
    ("crates/rustnative-server/src/push.rs", 1, Not("a token, by https to a known host only")),
    (
        "crates/rustnative-server/src/serverless.rs",
        2,
        Not("the platform's own interface, and a request that was made"),
    ),
    ("crates/rustnative-sync/src/http.rs", 1, Login(&["HttpSync"])),
    ("crates/rustnative-sync/src/live/dial.rs", 2, Login(&["LiveClient"])),
    ("crates/rustnative-sync/src/mqtt.rs", 1, Login(&["MqttClient"])),
    ("crates/rustnative-web/src/capability.rs", 2, Not("no header of the caller's")),
    ("crates/rustnative-web/src/client.rs", 1, Login(&["Effects::call"])),
    ("crates/rustnative-web-testing/src/lib.rs", 1, Not("a browser on this machine")),
    ("crates/rustnative-web-testing/src/webdriver.rs", 2, Not("a driver on this machine")),
];
