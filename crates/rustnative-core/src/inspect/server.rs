//! The transport: line-delimited JSON over TCP.
//!
//! Each line a client sends is `{"token": …, "version": 1, "request":
//! {"request": "tree", …}}`; each line the server writes back is a
//! [`Reply`]. The listener binds loopback only, since nothing sent here is
//! encrypted: another machine is reached by a forwarded port (`ssh -L`, or
//! `adb forward` for a device). Nothing is answered without the token,
//! which is generated per process and handed to the client out of band
//! (the endpoint file `rustnative inspect` reads, or the host's own log).
//!
//! Connections are served on their own threads, at most
//! [`MAX_CONNECTIONS`] at once: one more takes the place of the oldest that
//! has not sent the token yet. Requests are answered on the UI thread,
//! which the server wakes and which drains them in [`InspectServer::poll`]
//! — the application is never touched off its thread. A line is at most
//! [`MAX_LINE`] bytes. A connection that has not yet sent the token may
//! send one line of at most [`MAX_FIRST_LINE`] bytes, all of it within
//! [`AUTH_TIMEOUT`] of being accepted; a longer request follows a short one
//! that carried the token, on the same connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::{PROTOCOL_VERSION, Reply, Request};
use crate::listen::accept_blocking;
use crate::lock::Lock;
use crate::pace::{PacedStream, unless_shut};
use crate::secret;

/// How long a connection waits for the UI thread to answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest line a client may send, in bytes (1 MiB). A longer one is
/// answered with an error and the connection is closed.
pub const MAX_LINE: usize = 1024 * 1024;

/// The longest first line, in bytes: the one that must carry the token. It
/// is short because anyone who reaches the port may send it.
pub const MAX_FIRST_LINE: usize = 4 * 1024;

/// The most connections served at once. One more closes the oldest that has
/// not sent the token and takes its place, so clients that only hold a
/// connection open keep nobody out; when every one of them has sent the
/// token, the new one is answered with an error and closed.
pub const MAX_CONNECTIONS: usize = 16;

/// How long a connection has to send the token, from being accepted and
/// however it spreads its bytes.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

/// Where an inspection server listens, and the token it requires.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// The address.
    pub addr: SocketAddr,
    /// The token.
    pub token: String,
    /// The serving process.
    pub pid: u32,
}

/// The format of an endpoint file ([`Endpoint::to_file`]).
const FILE_FORMAT: u64 = 1;

impl Endpoint {
    /// This endpoint as the file another program finds it by.
    ///
    /// # Errors
    ///
    /// It cannot be written as JSON.
    pub fn to_file(&self) -> io::Result<Vec<u8>> {
        #[derive(Serialize)]
        struct File<'a> {
            format: u64,
            #[serde(flatten)]
            endpoint: &'a Endpoint,
        }
        serde_json::to_vec(&File { format: FILE_FORMAT, endpoint: self }).map_err(io::Error::other)
    }

    /// The endpoint in a file that [`Self::to_file`] made; `None` for one
    /// that holds none, or not all of it yet.
    ///
    /// # Errors
    ///
    /// The file is in another format, so another version of Rust Native
    /// wrote it.
    pub fn from_file(contents: &[u8]) -> io::Result<Option<Self>> {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(contents) else {
            return Ok(None);
        };
        crate::format::check("the application's inspection endpoint", contents, FILE_FORMAT)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(serde_json::from_value(value).ok())
    }
}

/// Without the token: whoever has it drives the application.
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { addr, pid, .. } = self;
        formatter
            .debug_struct("Endpoint")
            .field("addr", addr)
            .field("token", &format_args!("{}", super::REDACTED))
            .field("pid", pid)
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    token: String,
    version: u32,
    request: Request,
}

/// A stream whose reads all fail once a deadline passes. A socket's own
/// timeouts restart with every byte, so a peer that drips bytes would never
/// meet one (L9-F45). It is written to as a [`PacedStream`].
struct Timed {
    stream: TcpStream,
    /// When its reads stop; `None` for never.
    deadline: Option<Instant>,
}

impl Timed {
    /// What is left until the deadline, as a socket timeout.
    fn left(&self) -> io::Result<Option<Duration>> {
        let Some(deadline) = self.deadline else { return Ok(None) };
        match deadline.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => Ok(Some(left)),
            _ => Err(io::ErrorKind::TimedOut.into()),
        }
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        unless_shut(self.stream.set_read_timeout(self.left()?))?;
        self.stream.read(buffer)
    }
}

struct Pending {
    request: Request,
    reply: Sender<Reply>,
}

/// A running inspection server.
pub struct InspectServer {
    endpoint: Endpoint,
    requests: Receiver<Pending>,
    file: Option<PathBuf>,
}

impl std::fmt::Debug for InspectServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InspectServer").field("addr", &self.endpoint.addr).finish_non_exhaustive()
    }
}

/// A token no other process can predict: 128 bits from the operating
/// system's cryptographic random number generator.
///
/// # Errors
///
/// The generator is unavailable.
pub fn new_token() -> io::Result<String> {
    let bytes = random_bytes()?;
    Ok(bytes.iter().fold(String::with_capacity(32), |mut token, byte| {
        use std::fmt::Write as _;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(token, "{byte:02x}");
        token
    }))
}

#[cfg(feature = "os-random")]
fn random_bytes() -> io::Result<[u8; 16]> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes)
}

/// The inspection server is a native host's: a build without the operating
/// system's random source (a browser subtree) has none, and refuses to start
/// one rather than serve a guessable token.
#[cfg(not(feature = "os-random"))]
fn random_bytes() -> io::Result<[u8; 16]> {
    Err(io::Error::other("this build has no random source for an inspection token"))
}

/// Refuses an `address` that other machines could reach, to listen on or to
/// send the token to.
pub(crate) fn loopback_only(address: SocketAddr) -> io::Result<()> {
    if address.ip().is_loopback() {
        return Ok(());
    }
    let why = "the inspector is on a loopback address only, because what is sent to it is \
               not encrypted; from another machine, forward its port \
               (`ssh -L <port>:127.0.0.1:<port> <host>`)";
    Err(io::Error::new(io::ErrorKind::InvalidInput, why))
}

impl InspectServer {
    /// Listens on `bind`, a loopback address, calling `wake` whenever a
    /// request is waiting for [`Self::poll`].
    ///
    /// # Errors
    ///
    /// The address cannot be bound, or is not a loopback address
    /// (`InvalidInput`).
    pub fn start(bind: SocketAddr, wake: Arc<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        Self::listen(bind, wake, AUTH_TIMEOUT)
    }

    /// [`Self::start`], giving a client `handshake` to send the token.
    fn listen(
        bind: SocketAddr,
        wake: Arc<dyn Fn() + Send + Sync>,
        handshake: Duration,
    ) -> io::Result<Self> {
        loopback_only(bind)?;
        let listener = TcpListener::bind(bind)?;
        let endpoint =
            Endpoint { addr: listener.local_addr()?, token: new_token()?, pid: std::process::id() };
        let (sender, requests) = mpsc::channel();
        let token = endpoint.token.clone();
        std::thread::Builder::new().name("rustnative-inspect".into()).spawn(move || {
            let connections = Arc::new(Lock::new(Connections::default()));
            // Until the listener itself is unusable.
            while let Ok((stream, _)) = accept_blocking(&listener) {
                // Without a second handle to close it by, it cannot be served.
                let Ok(handle) = stream.try_clone() else { continue };
                let writer = stream.try_clone().and_then(PacedStream::new);
                let Ok(mut writer) = writer else { continue };
                let stream = Timed { stream, deadline: Instant::now().checked_add(handshake) };
                let admitted = connections.lock().admit(handle);
                let Some(id) = admitted else {
                    let busy = Reply::Error("too many inspection connections".into());
                    refuse(&mut writer, &busy);
                    continue;
                };
                let slot = Slot { id, connections: Arc::clone(&connections) };
                let (sender, wake, token) = (sender.clone(), Arc::clone(&wake), token.clone());
                #[expect(clippy::let_underscore_must_use, reason = "a connection whose thread cannot be spawned is dropped, which the client sees as a closed connection")]
                let _ = std::thread::Builder::new()
                    .name("rustnative-inspect-connection".into())
                    .spawn(move || {
                        serve(stream, writer, &slot, &sender, wake.as_ref(), &token);
                    });
            }
        })?;
        Ok(Self { endpoint, requests, file: None })
    }

    /// Where it listens.
    #[must_use]
    pub const fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Writes the endpoint where `rustnative inspect` finds it:
    /// `<endpoint_directory>/<pid>.json`, removed when the server stops.
    /// The file holds the token, so the directory is created readable by
    /// this user alone (and refused if it is not), and the file is created
    /// afresh with mode `0600`, never following a link planted at its name.
    /// Returns the file's path.
    ///
    /// # Errors
    ///
    /// The directory is not private, or the file cannot be written.
    pub fn publish(&mut self) -> io::Result<PathBuf> {
        let directory = endpoint_directory();
        secret::private_directory(&directory)?;
        let path = directory.join(format!("{}.json", self.endpoint.pid));
        let contents = self.endpoint.to_file()?;
        let mut file = match secret::create_private_file(&path) {
            // Left by an earlier process with this id. The directory is
            // this user's alone, so so is the file; removing it unlinks
            // the name without following it.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                std::fs::remove_file(&path)?;
                secret::create_private_file(&path)?
            }
            created => created?,
        };
        file.write_all(&contents)?;
        self.file = Some(path.clone());
        Ok(path)
    }

    /// Answers every waiting request with `answer`. Returns how many.
    pub fn poll(&self, mut answer: impl FnMut(&Request) -> Reply) -> usize {
        let mut answered = 0;
        while let Ok(pending) = self.requests.try_recv() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = pending.reply.send(answer(&pending.request));
            answered += 1;
        }
        answered
    }
}

impl Drop for InspectServer {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "`Drop` has no caller to tell; a leftover address file names a server that no longer answers, which a reader finds on connecting"
            )]
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Where servers publish their endpoints: `rustnative-inspect` in this
/// user's own directory ([`secret::user_directory`]) — never the shared
/// temporary directory, where another local user could read the token.
#[must_use]
pub fn endpoint_directory() -> PathBuf {
    secret::user_directory("rustnative-inspect")
}

/// Every endpoint published in [`endpoint_directory`], with when each was
/// written. Nothing is read from a directory that is not private to this
/// user.
///
/// # Errors
///
/// The directory exists but is not private, or cannot be listed; or every
/// endpoint in it is in another format, so that none can be read.
pub fn published_endpoints() -> io::Result<Vec<(SystemTime, Endpoint)>> {
    let directory = endpoint_directory();
    match secret::check_private_directory(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        checked => checked?,
    }
    let read = |path: &Path| -> Option<io::Result<(SystemTime, Endpoint)>> {
        let modified = std::fs::metadata(path).and_then(|meta| meta.modified()).ok()?;
        let endpoint = endpoint_in(path).transpose()?;
        Some(endpoint.map(|endpoint| (modified, endpoint)))
    };
    let mut found = Vec::new();
    let mut other = None;
    for entry in std::fs::read_dir(&directory)?.flatten() {
        match read(&entry.path()) {
            Some(Ok(endpoint)) => found.push(endpoint),
            Some(Err(error)) => other = Some(error),
            None => {}
        }
    }
    match other {
        Some(error) if found.is_empty() => Err(error),
        _ => Ok(found),
    }
}

/// The endpoint process `pid` published, if it has (completely) yet.
///
/// # Errors
///
/// The directory exists but is not private, or the process published it in
/// another format.
pub fn published_endpoint(pid: u32) -> io::Result<Option<Endpoint>> {
    let directory = endpoint_directory();
    match secret::check_private_directory(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        checked => checked?,
    }
    let file = directory.join(format!("{pid}.json"));
    endpoint_in(&file)
}

/// The endpoint in the file at `path`; `None` if there is no such file, or
/// not all of it yet. The error names the file: one that a program left when
/// it was killed stays until somebody deletes it.
fn endpoint_in(path: &Path) -> io::Result<Option<Endpoint>> {
    let Ok(contents) = std::fs::read(path) else { return Ok(None) };
    Endpoint::from_file(&contents).map_err(|error| {
        let delete = "if the application no longer runs, delete the file";
        io::Error::new(error.kind(), format!("{}: {error}: {delete}", path.display()))
    })
}

/// The connections being served, oldest first.
#[derive(Default)]
struct Connections {
    /// The next connection's id.
    next: u64,
    /// Each connection's id, and until it sends the token a handle to close
    /// it by.
    open: Vec<(u64, Option<TcpStream>)>,
}

impl Connections {
    /// Takes a slot for the connection `handle` closes, closing the oldest
    /// without the token when none is free. `None` when every slot is an
    /// authenticated client's.
    fn admit(&mut self, handle: TcpStream) -> Option<u64> {
        if self.open.len() >= MAX_CONNECTIONS {
            let oldest = self.open.iter().position(|(_, waiting)| waiting.is_some())?;
            if let (_, Some(displaced)) = self.open.remove(oldest) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "it fails only on a connection that is closed already"
                )]
                let _ = displaced.shutdown(Shutdown::Both);
            }
        }
        let id = self.next;
        self.next += 1;
        self.open.push((id, Some(handle)));
        Some(id)
    }
}

/// A connection's slot, given back when its thread ends.
struct Slot {
    id: u64,
    connections: Arc<Lock<Connections>>,
}

impl Slot {
    /// Keeps the slot for good: its client sent the token. `false` when the
    /// connection was displaced first.
    fn authenticate(&self) -> bool {
        let mut connections = self.connections.lock();
        let slot = connections.open.iter_mut().find(|(id, _)| *id == self.id);
        let Some((_, waiting)) = slot else { return false };
        *waiting = None;
        true
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.connections.lock().open.retain(|(id, _)| *id != self.id);
    }
}

/// One line of at most `max` bytes, without its line ending: `Ok(None)` at
/// the end of the stream, an error for a longer line.
fn read_line(reader: &mut impl BufRead, max: usize) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(limit).read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    } else if line.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Writes the one answer a refused client gets, before the connection
/// ends.
fn refuse(writer: &mut impl Write, reply: &Reply) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the client may already be gone; the connection ends either way"
    )]
    let _ = writeln!(writer, "{}", encode(reply));
}

/// Serves one connection, read as `stream`, whose deadline is the one for its
/// token, and written to as `writer`.
fn serve(
    stream: Timed,
    mut writer: PacedStream,
    slot: &Slot,
    sender: &Sender<Pending>,
    wake: &(dyn Fn() + Send + Sync),
    token: &str,
) {
    let mut authenticated = false;
    let mut reader = BufReader::new(stream);
    loop {
        let max = if authenticated { MAX_LINE } else { MAX_FIRST_LINE };
        let line = match read_line(&mut reader, max) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(error) => {
                if error.kind() == io::ErrorKind::InvalidData {
                    refuse(&mut writer, &Reply::Error(format!("not a request: {error}")));
                }
                return;
            }
        };
        // Before the token, an empty line is a line that is not a request.
        if authenticated && line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Envelope>(&line) {
            // Before the token, a line that is not a request ends the
            // connection as a wrong token does: an unauthenticated client
            // gets one answer, not a parser to probe (`L3-F20`).
            Err(error) if !authenticated => {
                refuse(&mut writer, &Reply::Error(format!("not a request: {error}")));
                return;
            }
            Err(error) => Reply::Error(format!("not a request: {error}")),
            Ok(envelope)
                if !secret::constant_time_eq(envelope.token.as_bytes(), token.as_bytes()) =>
            {
                // Nothing further is read from a client without the token.
                refuse(&mut writer, &Reply::Error("wrong token".into()));
                return;
            }
            Ok(envelope) => {
                // With the token, a client may stay quiet as long as it likes.
                if !authenticated && !slot.authenticate() {
                    return;
                }
                authenticated = true;
                reader.get_mut().deadline = None;
                if envelope.version == PROTOCOL_VERSION {
                    let (reply, answer) = mpsc::channel();
                    if sender.send(Pending { request: envelope.request, reply }).is_err() {
                        return;
                    }
                    wake();
                    answer.recv_timeout(ANSWER_TIMEOUT).unwrap_or_else(|_| {
                        Reply::Error(
                            "the application did not answer (its UI thread is busy)".into(),
                        )
                    })
                } else {
                    Reply::Error(format!(
                        "this application speaks inspection protocol {PROTOCOL_VERSION}, not {}",
                        envelope.version
                    ))
                }
            }
        };
        // A client that stops reading cannot hold the thread on a reply.
        if writeln!(writer, "{}", encode(&reply)).is_err() {
            return;
        }
    }
}

fn encode(reply: &Reply) -> String {
    serde_json::to_string(reply).unwrap_or_else(|_| r#"{"error":"unencodable reply"}"#.into())
}

/// Sends one request to `endpoint` and waits for the reply — what the
/// `rustnative inspect` client does. A request longer than
/// [`MAX_FIRST_LINE`] (a style file) follows a [`Request::Hello`] that
/// carries the token.
///
/// A connection that ends without an answer is tried once more: a crowd of
/// other clients can displace this one before the server has read its token,
/// and nothing was done for it then. Displaced twice, it is an error.
///
/// # Errors
///
/// The endpoint is not on a loopback address, where no server of ours listens
/// and the token would be sent for others to read (`InvalidInput`; nothing is
/// sent). The server cannot be reached, or its reply cannot be read or does
/// not arrive in time.
pub fn request(endpoint: &Endpoint, request: &Request) -> io::Result<Reply> {
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    loopback_only(endpoint.addr)?;
    match ask(endpoint, request) {
        Err(error)
            if matches!(
                error.kind(),
                UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
            ) =>
        {
            ask(endpoint, request)
        }
        answered => answered,
    }
}

/// [`request`], over one connection.
fn ask(endpoint: &Endpoint, request: &Request) -> io::Result<Reply> {
    let stream = TcpStream::connect(endpoint.addr)?;
    let mut writer = PacedStream::new(stream.try_clone()?)?;
    let mut client = BufReader::new(Timed { stream, deadline: None });
    let line = envelope(endpoint, request)?;
    if line.len() > MAX_FIRST_LINE {
        let hello = exchange(&mut writer, &mut client, &envelope(endpoint, &Request::Hello)?)?;
        if matches!(hello, Reply::Error(_)) {
            return Ok(hello);
        }
    }
    exchange(&mut writer, &mut client, &line)
}

/// `request` as the line `endpoint` takes.
fn envelope(endpoint: &Endpoint, request: &Request) -> io::Result<String> {
    let envelope = Envelope {
        token: endpoint.token.clone(),
        version: PROTOCOL_VERSION,
        request: request.clone(),
    };
    serde_json::to_string(&envelope).map_err(io::Error::other)
}

/// Sends `line` and waits for its reply, for a little longer than the
/// server waits for the application.
fn exchange(
    writer: &mut PacedStream,
    client: &mut BufReader<Timed>,
    line: &str,
) -> io::Result<Reply> {
    writeln!(writer, "{line}")?;
    client.get_mut().deadline = Instant::now().checked_add(ANSWER_TIMEOUT + Duration::from_secs(5));
    let mut reply = String::new();
    if client.read_line(&mut reply)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    serde_json::from_str(&reply).map_err(io::Error::other)
}

#[cfg(all(test, feature = "os-random"))]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_prints_no_token() {
        let addr = ([127, 0, 0, 1], 7).into();
        let printed = format!("{:?}", Endpoint { addr, token: "t0ken".to_owned(), pid: 42 });
        assert_eq!(printed, "Endpoint { addr: 127.0.0.1:7, token: [redacted], pid: 42 }");
    }

    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn the_published_endpoint_is_readable_by_its_user_alone() {
        let mut server = InspectServer::start(([127, 0, 0, 1], 0).into(), Arc::new(|| {})).unwrap();
        let path = server.publish().unwrap();
        assert_eq!(path.parent(), Some(endpoint_directory().as_path()));
        assert_eq!(
            published_endpoint(std::process::id()).unwrap().as_ref(),
            Some(server.endpoint())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600, "the token file");
            assert_eq!(mode(&endpoint_directory()), 0o700, "its directory");
        }
        drop(server);
        assert!(!path.exists(), "removed when the server stops");
    }

    #[test]
    fn an_endpoint_of_another_format_is_refused_with_its_file() {
        let path = std::env::temp_dir().join(format!("rn-endpoint-{}.json", std::process::id()));
        std::fs::write(&path, r#"{"format":2,"addr":"127.0.0.1:1","token":"t0ken"}"#).unwrap();
        let refused = endpoint_in(&path).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        let refused = refused.to_string();
        assert!(refused.contains(&path.display().to_string()), "{refused}");
        assert!(refused.contains("format 2") && !refused.contains("t0ken"), "{refused}");
        assert_eq!(endpoint_in(&path).unwrap(), None, "it is gone");
    }

    // Windows takes one write of any size whole: no time limit on it ever began.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_client_that_reads_nothing_of_a_large_reply_is_cut_off() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let stream = listener.accept().unwrap().0;
        let window = Duration::from_millis(500);
        let rate = crate::pace::MIN_SEND_RATE;
        let writer = PacedStream::with_pace(stream.try_clone().unwrap(), window, rate).unwrap();
        let connections = Arc::new(Lock::new(Connections::default()));
        let id = connections.lock().admit(stream.try_clone().unwrap()).unwrap();
        let slot = Slot { id, connections };
        let (sender, requests) = mpsc::channel::<Pending>();
        let (ended, end) = mpsc::channel();
        std::thread::spawn(move || {
            serve(Timed { stream, deadline: None }, writer, &slot, &sender, &|| {}, "token");
            ended.send(()).unwrap();
        });
        let addr = client.peer_addr().unwrap();
        let endpoint = Endpoint { addr, token: "token".into(), pid: 0 };
        writeln!(client, "{}", envelope(&endpoint, &Request::Hello).unwrap()).unwrap();
        let size = 64 << 20;
        requests.recv().unwrap().reply.send(Reply::Error("x".repeat(size))).unwrap();
        // So long for a build that is watched: under ThreadSanitizer this took
        // 26 s on CI, and most of it is the reply being made a text.
        end.recv_timeout(Duration::from_secs(180)).expect("cut off for reading nothing");
        let (mut held, mut part) = (0, vec![0; 64 << 10]);
        while let Ok(more @ 1..) = client.read(&mut part) {
            held += more;
        }
        assert!(held < size / 4, "the system held {held} bytes nobody read");
    }

    /// Writes `bytes` to every stream over and over, as a client that is
    /// never quiet for long, until the server has closed them all.
    fn drip_until_closed(mut streams: Vec<TcpStream>, bytes: &[u8]) {
        for stream in &streams {
            stream.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        }
        let started = Instant::now();
        while !streams.is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{} dripping clients still hold a connection",
                streams.len()
            );
            streams.retain_mut(|stream| {
                if stream.write_all(bytes).is_err() {
                    return false;
                }
                match stream.read(&mut [0; 256]) {
                    Ok(read) => read > 0,
                    Err(error) => {
                        matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
                    }
                }
            });
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // The token is not encrypted. `0.0.0.0` is no loopback address, and yet
    // Linux and macOS lead it to this machine, so a listener here can say that
    // it heard nothing.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket")]
    fn the_token_is_sent_to_a_loopback_address_only() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        for host in ["0.0.0.0", "192.0.2.7", "[::ffff:127.0.0.1]"] {
            let addr = format!("{host}:{port}").parse().unwrap();
            let endpoint = Endpoint { addr, token: "secret".into(), pid: 0 };
            let refused = request(&endpoint, &Request::Hello).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{host}: {refused}");
            assert!(refused.to_string().contains("ssh -L"), "{host}: {refused}");
        }
        let heard = listener.accept().unwrap_err();
        assert_eq!(heard.kind(), io::ErrorKind::WouldBlock, "nobody connected");
    }

    // L9-F45: the deadline was per read, so a client that sent a byte, or
    // an empty line, now and then held its slot for good.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn clients_that_drip_bytes_or_empty_lines_do_not_keep_the_inspector_from_others() {
        for bytes in [&b"x"[..], b"\n"] {
            let server = InspectServer::listen(
                ([127, 0, 0, 1], 0).into(),
                Arc::new(|| {}),
                Duration::from_millis(500),
            )
            .unwrap();
            let endpoint = server.endpoint().clone();
            let held =
                (0..MAX_CONNECTIONS).map(|_| TcpStream::connect(endpoint.addr).unwrap()).collect();
            drip_until_closed(held, bytes);
            // The slots come back as the serving threads end.
            let client = std::thread::spawn(move || {
                let started = Instant::now();
                loop {
                    let reply = request(&endpoint, &Request::Hello);
                    if matches!(reply, Ok(Reply::Ok(_)))
                        || started.elapsed() > Duration::from_secs(5)
                    {
                        return reply;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            while !client.is_finished() {
                server.poll(|_| Reply::Ok(serde_json::Value::Null));
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(client.join().unwrap().unwrap(), Reply::Ok(serde_json::Value::Null));
        }
    }

    /// Asks `endpoint` for a hello from another thread while `server`
    /// answers.
    fn hello(server: &InspectServer) -> io::Result<Reply> {
        let endpoint = server.endpoint().clone();
        let client = std::thread::spawn(move || request(&endpoint, &Request::Hello));
        while !client.is_finished() {
            server.poll(|_| Reply::Ok(serde_json::Value::Null));
            std::thread::sleep(Duration::from_millis(5));
        }
        client.join().unwrap()
    }

    /// Whether the server closed `stream`, waiting up to `wait` for it.
    fn closed(stream: &mut TcpStream, wait: Duration) -> bool {
        stream.set_read_timeout(Some(wait)).unwrap();
        match stream.read(&mut [0; 1]) {
            Ok(read) => read == 0,
            Err(error) => {
                !matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
            }
        }
    }

    // L9-F45: idle clients held every slot until their deadline.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_new_client_takes_the_place_of_the_oldest_without_the_token() {
        let server = InspectServer::start(([127, 0, 0, 1], 0).into(), Arc::new(|| {})).unwrap();
        let addr = server.endpoint().addr;
        let mut idle: Vec<_> =
            (0..MAX_CONNECTIONS).map(|_| TcpStream::connect(addr).unwrap()).collect();
        assert_eq!(hello(&server).unwrap(), Reply::Ok(serde_json::Value::Null));
        assert!(closed(&mut idle[0], Duration::from_secs(5)), "the oldest gave way");
        for (at, stream) in idle.iter_mut().enumerate().skip(1) {
            assert!(!closed(stream, Duration::from_millis(20)), "idle client {at} was closed");
        }
    }

    // U36 R13: a client displaced before its first line was read failed.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_request_displaced_before_it_was_read_is_asked_again() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = Endpoint {
            addr: listener.local_addr().unwrap(),
            token: "token".to_owned(),
            pid: std::process::id(),
        };
        let server = std::thread::spawn(move || {
            let (displaced, _) = listener.accept().unwrap();
            displaced.shutdown(Shutdown::Both).unwrap();
            drop(displaced);
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let line = read_line(&mut reader, MAX_LINE).unwrap().unwrap();
            writeln!(reader.get_mut(), "{}", encode(&Reply::Ok(line.len().into()))).unwrap();
            line.len()
        });
        let reply = request(&endpoint, &Request::Hello).unwrap();
        assert_eq!(reply, Reply::Ok(server.join().unwrap().into()));
    }

    // L9-F45
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_client_with_the_token_is_never_displaced() {
        let server = InspectServer::start(([127, 0, 0, 1], 0).into(), Arc::new(|| {})).unwrap();
        // A version it does not speak is answered without the application.
        let other = Envelope {
            token: server.endpoint().token.clone(),
            version: PROTOCOL_VERSION + 1,
            request: Request::Hello,
        };
        let line = serde_json::to_string(&other).unwrap();
        let ask = |stream: &mut TcpStream| {
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            writeln!(stream, "{line}").unwrap();
            let mut reply = String::new();
            BufReader::new(stream).read_line(&mut reply).unwrap();
            assert!(reply.contains("protocol"), "{reply}");
        };
        let mut clients: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| {
                let mut stream = TcpStream::connect(server.endpoint().addr).unwrap();
                ask(&mut stream);
                stream
            })
            .collect();
        let refused = TcpStream::connect(server.endpoint().addr).unwrap();
        refused.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reply = String::new();
        BufReader::new(refused).read_line(&mut reply).unwrap();
        assert!(reply.contains("too many"), "{reply}");
        clients.iter_mut().for_each(ask);
    }

    // L9-F45: the short first line does not limit what the token's holder
    // may ask.
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_request_longer_than_the_first_line_is_answered() {
        let server = InspectServer::start(([127, 0, 0, 1], 0).into(), Arc::new(|| {})).unwrap();
        let endpoint = server.endpoint().clone();
        let long = Request::SetStyleFile { css: "x".repeat(MAX_FIRST_LINE * 4) };
        let client = {
            let long = long.clone();
            std::thread::spawn(move || request(&endpoint, &long).unwrap())
        };
        let mut asked = Vec::new();
        while !client.is_finished() {
            server.poll(|request| {
                asked.push(request.clone());
                Reply::Ok(serde_json::Value::Null)
            });
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(client.join().unwrap(), Reply::Ok(serde_json::Value::Null));
        assert_eq!(asked, [Request::Hello, long]);
    }

    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_line_over_the_limit_after_the_token_ends_the_connection() {
        let server = InspectServer::start(([127, 0, 0, 1], 0).into(), Arc::new(|| {})).unwrap();
        let mut stream = TcpStream::connect(server.endpoint().addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // A version it does not speak is answered without the application.
        let other = Envelope {
            token: server.endpoint().token.clone(),
            version: PROTOCOL_VERSION + 1,
            request: Request::Hello,
        };
        writeln!(stream, "{}", serde_json::to_string(&other).unwrap()).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        assert!(reply.contains("protocol"), "{reply}");
        stream.write_all(&vec![b'x'; MAX_LINE + 1]).unwrap();
        reply.clear();
        reader.read_line(&mut reply).unwrap();
        assert!(reply.contains("line too long"), "{reply}");
        reply.clear();
        assert!(!matches!(reader.read_line(&mut reply), Ok(1..)), "still open: {reply}");
    }

    // L3-F20
    #[test]
    #[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
    fn a_client_without_the_token_is_closed_after_its_first_bad_line() {
        let server = InspectServer::start(([127, 0, 0, 1], 0).into(), Arc::new(|| {})).unwrap();
        let mut stream = TcpStream::connect(server.endpoint().addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        writeln!(stream, "not json at all").unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        assert!(reply.contains("not a request"), "{reply}");
        // Whatever it sends next, nothing more is read or answered.
        #[expect(clippy::let_underscore_must_use, reason = "the server may already have closed it")]
        let _ = writeln!(stream, "still not json");
        let mut more = String::new();
        let read = reader.read_line(&mut more);
        assert!(matches!(read, Ok(0)) || read.is_err(), "the connection stayed open: {more:?}");
    }
}
