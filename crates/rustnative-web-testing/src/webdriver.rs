//! Firefox and Safari, which do not speak the `DevTools` protocol, through
//! their WebDriver servers (`geckodriver`, `safaridriver`): the few
//! `DevTools` commands [`Page`](crate::Page)'s own steps are made of, each
//! as WebDriver's. Any other command is refused by name, so a test that
//! needs the `DevTools` protocol fails there rather than passing unasked.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Error, NAVIGATED, Result};

/// The `DevTools` commands [`Driver::call`] answers; it refuses any other.
const SERVED: &[&str] = &[
    "Browser.getVersion",
    "Browser.close",
    "Target.createTarget",
    "Target.attachToTarget",
    "Page.enable",
    "Runtime.enable",
    "Network.enable",
    "Log.enable",
    "Emulation.setFocusEmulationEnabled",
    "Page.navigate",
    "Page.reload",
    "Runtime.evaluate",
    "Input.dispatchMouseEvent",
    "Input.insertText",
    "Input.dispatchKeyEvent",
];

/// What is said of a list of statements that a page's policy refused.
const STATEMENTS: &str = "the script is no single expression, so it needs the page's `eval`, \
     which the page's policy refuses: write it as `(() => { … })()`\n";

/// What Firefox answers where the page's policy refuses its `eval`.
const REFUSED: &str = "rustnative: the page's policy refuses `eval`";

/// What is said of an `import()` that would not be the page's.
const OWN_MODULES: &str = "in Firefox `import()` needs the page's `eval`, which the page's \
     policy refuses: a driver's script is given modules of its own, not the page's";

/// A script given to Firefox, which does `run` and answers with its value.
///
/// Firefox runs a driver's script in a sandbox, new for each, whose global
/// inherits from the page's window: what a script sets on `globalThis` or
/// declares stays there, and `import()` gives it modules of its own. A
/// function is no value there: Firefox leaves it out, and what waits for one
/// would wait on. It is `{}`, as `DevTools` has it.
///
/// After an `await`, as in [`Driver::call`]'s for Safari.
fn for_firefox(run: &str) -> String {
    format!(
        "const done = arguments[1]; \
         (async () => {{ await null; {run} }})().then( \
         (value) => done({{ value: value === undefined ? null : typeof value === 'function' ? {{}} : value }}), \
         (error) => done({{ error: `${{error}}\\n${{(error && error.stack) || ''}}` }}))"
    )
}

/// Whether a WebDriver server gives a test `need`: a `DevTools` command, or
/// a switch (`--…`) of Chromium's, of which it gives none.
pub(crate) fn serves(need: &str) -> bool {
    SERVED.contains(&need)
}

/// The browser `executable` drives, if it is a WebDriver server.
pub(crate) fn browser_of(executable: &Path) -> Option<&'static str> {
    match executable.file_stem()?.to_str()? {
        "geckodriver" => Some("firefox"),
        "safaridriver" => Some("safari"),
        _ => None,
    }
}

/// The command that starts the server at `executable`, and its port: 0 for one
/// that takes a free port itself and says in its log which. Firefox's profiles
/// go into `folder`, which goes with the browser: geckodriver removes its own
/// only if it is let finish, and it is killed where that takes too long.
///
/// A port taken here to be let go is not free at once: a process that another
/// thread starts at that moment holds it until its `exec`, and would be taken
/// for the server. That is left for Safari's, which was not seen to take one.
pub(crate) fn command(executable: &Path, folder: &Path) -> Result<(Command, u16)> {
    let mut command = Command::new(executable);
    let port = if browser_of(executable) == Some("firefox") {
        command.arg("--profile-root").arg(folder);
        0
    } else {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port()
    };
    command.args(["--port", &port.to_string()]).stdin(Stdio::null());
    Ok((command, port))
}

/// The port that geckodriver says in its log, `said`, that it listens on. A
/// line is whole once it has ended.
fn listening(said: &str) -> Option<u16> {
    said.split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n')?.split_once("Listening on ")?.1.rsplit_once(':'))
        .find_map(|(_, port)| port.trim_end().parse().ok())
}

/// `error`, of a server that did not start, with the `state` it was in and
/// the end of what it wrote to the file `log`.
pub(crate) fn with_what_it_said(error: Error, state: &str, log: &Path) -> Error {
    let said = std::fs::read(log).unwrap_or_default();
    let end = said.get(said.len().saturating_sub(4000)..).unwrap_or_default();
    let end = String::from_utf8_lossy(end);
    let end = end.trim();
    let said = if end.is_empty() { " and said nothing" } else { "; the WebDriver server said:\n" };
    let quoted = |error: &str| format!("{error}; it {state}{said}{end}");
    match error {
        Error::Io(error) => {
            Error::Io(std::io::Error::new(error.kind(), quoted(&error.to_string())))
        }
        Error::Socket(error) => Error::Socket(quoted(&error)),
        Error::Protocol(error) => Error::Protocol(quoted(&error)),
        Error::Script(error) => Error::Script(quoted(&error)),
        Error::Timeout(what) => Error::Timeout(quoted(&what)),
    }
}

/// What a script answered, as `Runtime.evaluate` has it.
fn evaluated(answer: &Value) -> Value {
    match answer.get("error") {
        Some(error) => json!({ "exceptionDetails": { "text": error } }),
        None => json!({ "result": { "value": answer["value"] } }),
    }
}

/// One WebDriver session.
pub(crate) struct Driver {
    port: u16,
    session: String,
    version: String,
    firefox: bool,
    /// The windows opened, and the one the session is in, the last asked.
    windows: Vec<String>,
}

impl Driver {
    /// Waits for the server at `port`, or at the one it says in the file `log`
    /// if that is 0, for as long as it has not `ended`, and opens a session of
    /// `browser`.
    pub(crate) fn connect(
        port: u16,
        log: &Path,
        browser: &str,
        expired: &AtomicBool,
        ended: impl Fn() -> bool,
    ) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let port = loop {
            let port = match port {
                0 => std::fs::read_to_string(log).ok().and_then(|said| listening(&said)),
                port => Some(port),
            };
            match port {
                Some(port) if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() => {
                    break port;
                }
                _ => {}
            }
            if expired.load(Ordering::Acquire) || ended() || Instant::now() > deadline {
                return Err(Error::Timeout("the WebDriver server".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut wanted = json!({ "browserName": browser });
        if browser == "firefox" {
            wanted["moz:firefoxOptions"] = json!({ "args": ["-headless"] });
        }
        let body = json!({ "capabilities": { "alwaysMatch": wanted } });
        let opened = request(port, "POST", "/session", &body, Duration::from_secs(60))?;
        let text = |pointer: &str| opened.pointer(pointer).and_then(Value::as_str);
        let session = text("/sessionId")
            .ok_or_else(|| Error::Protocol(format!("no WebDriver session: {opened}")))?;
        let version = format!(
            "{}/{}",
            text("/capabilities/browserName").unwrap_or(browser),
            text("/capabilities/browserVersion").unwrap_or("unknown"),
        );
        let (session, firefox) = (session.to_owned(), browser == "firefox");
        Ok(Self { port, session, version, firefox, windows: Vec::new() })
    }

    fn post(&self, path: &str, body: &Value, timeout: Duration) -> Result<Value> {
        request(self.port, "POST", &format!("/session/{}/{path}", self.session), body, timeout)
    }

    fn act(&self, source: &Value, timeout: Duration) -> Result<Value> {
        self.post("actions", &json!({ "actions": [source] }), timeout)?;
        Ok(json!({}))
    }

    fn keys(&self, actions: &[Value], timeout: Duration) -> Result<Value> {
        self.act(&json!({ "type": "key", "id": "keyboard", "actions": actions }), timeout)
    }

    /// The value of `expression` in Firefox, by the page's own `eval`: there it
    /// is a script of the page's, a list of statements too, as in `DevTools`.
    ///
    /// Where the page's policy refuses that (and tells the page's listeners and
    /// the server so), it is an expression of the driver's own script, which no
    /// policy forbids. Its names, `globalThis` among them, are the window's.
    fn evaluate_in_firefox(&self, expression: &str, timeout: Duration) -> Result<Value> {
        let ask = |run: &str| {
            let body = json!({ "script": for_firefox(run), "args": [expression] });
            self.post("execute/async", &body, timeout).map_err(|error| match error {
                // Not asked again: what it began may be what left the page.
                Error::Protocol(error) if error.contains("Document was unloaded") => {
                    Error::Protocol(format!("{NAVIGATED}: {error}"))
                }
                error => error,
            })
        };
        // Asked with nothing first: a refusal is then no error of the script's.
        let refused = json!(REFUSED);
        let answer = ask(&format!(
            "try {{ window.eval(''); }} catch {{ return {refused}; }} \
             return window.eval(arguments[0]);"
        ))?;
        if answer["value"] != REFUSED {
            return Ok(answer);
        }
        if expression.contains("import(") {
            return Ok(json!({ "error": OWN_MODULES }));
        }
        match ask(&format!("with (window) {{ return ({expression}\n); }}")) {
            // It does not parse, so nothing of it has run.
            Err(Error::Protocol(error)) if error.contains("SyntaxError") => {
                Ok(json!({ "error": format!("{STATEMENTS}{error}") }))
            }
            answer => answer,
        }
    }

    /// Whether the window that the session is in is still there.
    fn is_open(&self, timeout: Duration) -> bool {
        let path = format!("/session/{}/window/handles", self.session);
        let open = request(self.port, "GET", &path, &Value::Null, timeout);
        let open = open.as_ref().ok().and_then(Value::as_array);
        self.windows.last().is_some_and(|window| {
            open.is_some_and(|open| open.iter().any(|handle| handle == window.as_str()))
        })
    }

    /// The session drives the window `page` from here on.
    fn enter(&mut self, page: &str, timeout: Duration) -> Result<()> {
        if self.windows.last().is_none_or(|last| last != page) {
            self.post("window", &json!({ "handle": page }), timeout)?;
            self.windows.retain(|window| window != page);
            self.windows.push(page.to_owned());
        }
        Ok(())
    }

    /// The `DevTools` command `method`, as WebDriver's, in the window `page`.
    pub(crate) fn call(
        &mut self,
        page: Option<&str>,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        if !serves(method) {
            return Err(Error::Protocol(format!("{method} needs the DevTools protocol")));
        }
        if let Some(page) = page {
            self.enter(page, timeout)?;
        }
        match method {
            "Browser.getVersion" => {
                Ok(json!({ "product": self.version, "protocolVersion": "WebDriver" }))
            }
            "Browser.close" => {
                let path = format!("/session/{}", self.session);
                request(self.port, "DELETE", &path, &Value::Null, timeout)
            }
            // The session opens with a window, which is the first page.
            "Target.createTarget" => {
                let window = if self.windows.is_empty() {
                    let path = format!("/session/{}/window", self.session);
                    request(self.port, "GET", &path, &Value::Null, timeout)?
                } else {
                    self.post("window/new", &json!({ "type": "tab" }), timeout)?["handle"].take()
                };
                let window = window
                    .as_str()
                    .ok_or_else(|| Error::Protocol(format!("no window: {window}")))?
                    .to_owned();
                self.enter(&window, timeout)?;
                Ok(json!({ "targetId": window }))
            }
            "Target.attachToTarget" => Ok(json!({ "sessionId": params["targetId"] })),
            // The window that is driven is the one in front, and has the focus.
            "Page.enable"
            | "Runtime.enable"
            | "Network.enable"
            | "Log.enable"
            | "Emulation.setFocusEmulationEnabled" => Ok(json!({})),
            // Answers once the page has loaded.
            "Page.navigate" => {
                self.post("url", &json!({ "url": params["url"] }), timeout)?;
                Ok(json!({}))
            }
            "Page.reload" => {
                self.post("refresh", &json!({}), timeout)?;
                Ok(json!({}))
            }
            "Runtime.evaluate" => {
                // As an expression of the driver's own script, which no
                // page's policy forbids. What is none (a list of statements)
                // does not parse, so nothing of it has run: the page's own
                // `eval` gives the value of the last one, as `DevTools` does,
                // where the page's policy lets it.
                //
                // After an `await`, so that it runs as a page's own script
                // does: Safari's driver calls it from outside of any, and
                // there what the page puts off to the end of the script
                // (`queueMicrotask`) runs when the first listener returns.
                let expression = &params["expression"];
                if self.firefox {
                    let expression = expression.as_str().unwrap_or_default();
                    return self.evaluate_in_firefox(expression, timeout).map(|it| evaluated(&it));
                }
                let ask = |value: &str| {
                    let script = format!(
                        "const done = arguments[1]; \
                         (async () => {{ await null; return ({value}\n); }})().then( \
                         (value) => done({{ value: value === undefined ? null : value }}), \
                         (error) => done({{ error: `${{error}}\\n${{(error && error.stack) || ''}}` }}))"
                    );
                    let body = json!({ "script": script, "args": [expression] });
                    self.post("execute/async", &body, timeout).map_err(|error| match error {
                        // Said also of a page that is just loading another one.
                        Error::Protocol(error)
                            if error.contains("no such window") && self.is_open(timeout) =>
                        {
                            Error::Protocol(format!("{NAVIGATED}: {error}"))
                        }
                        error => error,
                    })
                };
                let answer = match ask(expression.as_str().unwrap_or_default()) {
                    Err(Error::Protocol(error)) if error.contains("javascript error") => {
                        let mut answer = ask("(0, eval)(arguments[0])")?;
                        if let Some(Value::String(error)) = answer.get_mut("error")
                            && error.starts_with("EvalError")
                        {
                            error.insert_str(0, STATEMENTS);
                        }
                        answer
                    }
                    answer => answer?,
                };
                Ok(evaluated(&answer))
            }
            "Input.dispatchMouseEvent" => {
                // A whole number of pixels, as the protocol wants it.
                let at = |axis: &str| {
                    let place = params[axis].as_f64().unwrap_or_default();
                    format!("{place:.0}").parse::<i64>().unwrap_or_default()
                };
                let step = match params["type"].as_str() {
                    Some("mousePressed") => json!({ "type": "pointerDown", "button": 0 }),
                    Some("mouseReleased") => json!({ "type": "pointerUp", "button": 0 }),
                    _ => {
                        json!({ "type": "pointerMove", "duration": 0, "x": at("x"), "y": at("y") })
                    }
                };
                let mouse = json!({
                    "type": "pointer", "id": "mouse",
                    "parameters": { "pointerType": "mouse" }, "actions": [step],
                });
                self.act(&mouse, timeout)
            }
            "Input.insertText" => {
                let text = &params["text"];
                let steps = ["keyDown", "keyUp"].map(|kind| json!({ "type": kind, "value": text }));
                self.keys(&steps, timeout)
            }
            // The whole press at once: Safari's driver loses events of a key
            // that one request presses and the next releases.
            "Input.dispatchKeyEvent" if params["type"] == "keyUp" => Ok(json!({})),
            "Input.dispatchKeyEvent" => {
                let held = params["modifiers"].as_u64().unwrap_or_default();
                let mut keys: Vec<&str> =
                    [(1, "\u{e00a}"), (2, "\u{e009}"), (4, "\u{e03d}"), (8, "\u{e008}")]
                        .into_iter()
                        .filter(|(bit, _)| held & bit != 0)
                        .map(|(_, key)| key)
                        .collect();
                keys.push(key(params["key"].as_str().unwrap_or_default()));
                let step = |kind: &str, key: &&str| json!({ "type": kind, "value": key });
                let down = keys.iter().map(|key| step("keyDown", key));
                let up = keys.iter().rev().map(|key| step("keyUp", key));
                self.keys(&down.chain(up).collect::<Vec<_>>(), timeout)
            }
            _ => Err(Error::Protocol(format!("{method} is served, and nothing answers it"))),
        }
    }
}

/// WebDriver's character for a named key; any other key is itself.
fn key(name: &str) -> &str {
    match name {
        "Tab" => "\u{e004}",
        "Enter" => "\u{e007}",
        "Escape" => "\u{e00c}",
        "Backspace" => "\u{e003}",
        "Space" => " ",
        "ArrowLeft" => "\u{e012}",
        "ArrowUp" => "\u{e013}",
        "ArrowRight" => "\u{e014}",
        "ArrowDown" => "\u{e015}",
        "Delete" => "\u{e017}",
        "Home" => "\u{e011}",
        "End" => "\u{e010}",
        other => other,
    }
}

/// One request to the server at `port`: the answer's `value`.
fn request(port: u16, method: &str, path: &str, body: &Value, timeout: Duration) -> Result<Value> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    stream.set_read_timeout(Some(timeout))?;
    let body = if body.is_null() { String::new() } else { body.to_string() };
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).map_err(|error| match error.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            Error::Timeout(format!("an answer to {method} {path}"))
        }
        _ => Error::Io(error),
    })?;
    let (head, body) = parts(&answer)
        .ok_or_else(|| Error::Protocol(format!("{method} {path}: not a whole HTTP answer")))?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|error| Error::Protocol(format!("{method} {path}: {error}: {body}")))?["value"]
        .take();
    if head.split(' ').nth(1) == Some("200") {
        Ok(value)
    } else {
        Err(Error::Protocol(format!("{method} {path}: {}: {}", value["error"], value["message"])))
    }
}

/// The head and the body of an HTTP answer, whose body may have come in
/// chunks; `None` for one that is not whole.
fn parts(answer: &[u8]) -> Option<(String, String)> {
    let split = |bytes: &[u8], at: &[u8]| {
        let index = bytes.windows(at.len()).position(|window| window == at)?;
        Some((bytes[..index].to_vec(), bytes[index + at.len()..].to_vec()))
    };
    let (head, mut rest) = split(answer, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let chunked = head.lines().filter_map(|line| line.split_once(':')).any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    });
    if !chunked {
        return Some((head, String::from_utf8_lossy(&rest).into_owned()));
    }
    let mut body = Vec::new();
    loop {
        let (size, after) = split(&rest, b"\r\n")?;
        // What follows a `;` says something about the chunk.
        let size = String::from_utf8(size).ok()?;
        let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        if size == 0 {
            return Some((head, String::from_utf8_lossy(&body).into_owned()));
        }
        body.extend(after.get(..size)?);
        rest = after.get(size..)?.strip_prefix(b"\r\n")?.to_vec();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::{Driver, SERVED, browser_of, parts, serves};

    #[test]
    fn an_answer_in_chunks_is_put_together() {
        let answer = |body: &str| {
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n";
            parts(format!("{head}{body}").as_bytes()).map(|(_, body)| body)
        };
        // A chunk may hold what looks like the end.
        let whole = "6;note=1\r\n{\"a\":\"\r\nB\r\n\\r\\n\r\n0\r\n\"}\r\n0\r\n\r\n";
        assert_eq!(answer(whole).as_deref(), Some("{\"a\":\"\\r\\n\r\n0\r\n\"}"));
        assert_eq!(answer("5\r\n{\"a\""), None, "cut off");
        let plain = parts(b"HTTP/1.1 200 OK\r\n\r\n{}").unwrap();
        assert_eq!(plain, ("HTTP/1.1 200 OK".to_owned(), "{}".to_owned()));
    }

    /// A server that answers a session and keeps what else it is asked.
    fn server(asked: Arc<Mutex<Vec<(String, Value)>>>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let (mut first, mut length) = (String::new(), 0);
                // The probe that waits for the server sends nothing.
                if reader.read_line(&mut first).unwrap_or(0) == 0 {
                    continue;
                }
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.strip_prefix("Content-Length: ") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let path = first.rsplit_once(' ').unwrap().0.to_owned();
                let (status, value) = if path == "POST /session" {
                    let capabilities = json!({ "browserName": "firefox", "browserVersion": "9" });
                    (200, json!({ "sessionId": "s", "capabilities": capabilities }))
                } else if path == "GET /session/s/window" {
                    (200, json!("first"))
                } else if path.ends_with("/window/new") {
                    (200, json!({ "handle": "second", "type": "tab" }))
                } else if body["args"][0] == "leave()" {
                    (
                        500,
                        json!({ "error": "javascript error", "message": "Error: Document was unloaded" }),
                    )
                } else if body["args"][0].as_str().is_some_and(|script| script.contains("closed"))
                    && body["script"].as_str().unwrap().contains("window.eval")
                {
                    // Firefox, on such a page.
                    (200, json!({ "value": super::REFUSED }))
                } else if body["args"][0] == "closed = 1; closed" {
                    (
                        500,
                        json!({ "error": "javascript error", "message": "SyntaxError: missing )" }),
                    )
                } else if body["args"][0] == "closed.gone()" {
                    let message = "TypeError: closed.gone is not a function";
                    (500, json!({ "error": "javascript error", "message": message }))
                } else if path.ends_with("/execute/async") && body["args"][0] == "a = 1; a" {
                    // No expression, on a page whose policy forbids `eval`.
                    if body["script"].as_str().unwrap().contains("eval") {
                        (200, json!({ "error": "EvalError: Refused to evaluate a string" }))
                    } else {
                        (500, json!({ "error": "javascript error", "message": "SyntaxError" }))
                    }
                } else if path.ends_with("/execute/async") && body["args"][0] == "reload()" {
                    (404, json!({ "error": "no such window", "message": "" }))
                } else if path.ends_with("/window/handles") {
                    (200, json!(["first"]))
                } else if path.ends_with("/execute/async") {
                    (200, json!({ "value": 7 }))
                } else if path.ends_with("/url") && body["url"] == "bad" {
                    (400, json!({ "error": "invalid argument", "message": "no such address" }))
                } else {
                    (200, Value::Null)
                };
                asked.lock().unwrap().push((path, body));
                let text = json!({ "value": value }).to_string();
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} x\r\nContent-Length: {}\r\n\r\n{text}",
                    text.len()
                )
                .unwrap();
            }
        });
        port
    }

    // A browser in some 250 did not start (Firefox, 31 December 2026): the port
    // that was taken for its driver and let go was held by a process that
    // another test began, which was asked for the session.
    #[test]
    fn geckodriver_takes_its_port_itself_and_is_asked_where_it_says() {
        let folder = Path::new("/tmp/of-this-browser");
        let (command, port) = super::command(Path::new("/usr/bin/geckodriver"), folder).unwrap();
        assert_eq!(port, 0, "no port is let go for another to hold");
        // 15 profiles of a loaded machine's stayed in its temporary folder.
        let given = ["--profile-root", "/tmp/of-this-browser", "--port", "0"];
        assert_eq!(command.get_args().collect::<Vec<_>>(), given);
        let (command, port) = super::command(Path::new("/usr/bin/safaridriver"), folder).unwrap();
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--port", &*port.to_string()]);
        assert_ne!(port, 0);

        let log = std::env::temp_dir().join(format!("rn-geckodriver-{}.log", std::process::id()));
        std::fs::write(&log, "").unwrap();
        let driver = {
            let log = log.clone();
            std::thread::spawn(move || {
                Driver::connect(0, &log, "firefox", &AtomicBool::new(false), || false)
                    .map(|it| it.port)
            })
        };
        let port = server(Arc::default());
        let line = format!("1767175804123\tgeckodriver\tINFO\tListening on 127.0.0.1:{port}");
        // It may be read before all of it is written.
        for length in 0..=line.len() {
            assert_eq!(super::listening(&line.chars().take(length).collect::<String>()), None);
        }
        std::fs::write(&log, format!("a warning: 1\n{line}\n")).unwrap();
        assert_eq!(driver.join().unwrap().unwrap(), port);
        std::fs::remove_file(&log).unwrap();
    }

    #[test]
    fn a_driver_that_does_not_listen_is_not_asked() {
        // The near end of a connection: nobody listens there, and as long as it
        // is open nobody else gets that port.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let port = taken.local_addr().unwrap().port();
        let connected =
            Driver::connect(port, Path::new(""), "firefox", &AtomicBool::new(true), || false);
        assert!(
            matches!(connected, Err(crate::Error::Timeout(_))),
            "waited for until the time is up"
        );
    }

    #[test]
    fn a_pages_steps_are_asked_of_a_webdriver_server() {
        let asked = Arc::default();
        let port = server(Arc::clone(&asked));
        let wait = Duration::from_secs(5);
        let mut driver =
            Driver::connect(port, Path::new(""), "firefox", &AtomicBool::new(false), || false)
                .unwrap();
        let version = driver.call(None, "Browser.getVersion", &json!({}), wait).unwrap();
        assert_eq!(version["product"], "firefox/9");
        let seven = driver.call(None, "Runtime.evaluate", &json!({ "expression": "3 + 4" }), wait);
        assert_eq!(seven.unwrap(), json!({ "result": { "value": 7 } }));
        asked.lock().unwrap().clear();

        let down = json!({ "type": "keyDown", "key": "Tab", "modifiers": 8 });
        driver.call(None, "Input.dispatchKeyEvent", &down, wait).unwrap();
        let up = json!({ "type": "keyUp", "key": "Tab", "modifiers": 8 });
        driver.call(None, "Input.dispatchKeyEvent", &up, wait).unwrap();
        let keys: Vec<Value> = asked
            .lock()
            .unwrap()
            .iter()
            .map(|(_, body)| body["actions"][0]["actions"].clone())
            .collect();
        let step = |kind: &str, key: &str| json!({ "type": kind, "value": key });
        let (shift, tab) = ("\u{e008}", "\u{e004}");
        let press = [
            step("keyDown", shift),
            step("keyDown", tab),
            step("keyUp", tab),
            step("keyUp", shift),
        ];
        assert_eq!(keys, [json!(press)], "a press is one request");

        // Each page is a window: the first is the session's own.
        let open = json!({ "url": "about:blank" });
        let mut page =
            || driver.call(None, "Target.createTarget", &open, wait).unwrap()["targetId"].clone();
        assert_eq!((page(), page()), (json!("first"), json!("second")));
        asked.lock().unwrap().clear();
        for page in ["second", "first", "first"] {
            driver.call(Some(page), "Page.enable", &json!({}), wait).unwrap();
        }
        let entered = [("POST /session/s/window".to_owned(), json!({ "handle": "first" }))];
        assert_eq!(*asked.lock().unwrap(), entered, "only another window is entered");

        let bad = driver.call(None, "Page.navigate", &json!({ "url": "bad" }), wait).unwrap_err();
        assert!(bad.to_string().contains("no such address"), "{bad}");
        let refused = driver.call(None, "Network.emulateNetworkConditions", &json!({}), wait);
        assert!(refused.unwrap_err().to_string().contains("DevTools protocol"));
    }

    // Two tests in Safari (30 December 2026): what a page put off came inside
    // `dispatchEvent`. All of the script, so that no other browser's needs
    // change what Safari is given.
    #[test]
    fn a_script_runs_in_safari_as_a_pages_own() {
        let asked = Arc::default();
        let port = server(Arc::clone(&asked));
        let wait = Duration::from_secs(5);
        let mut driver =
            Driver::connect(port, Path::new(""), "safari", &AtomicBool::new(false), || false)
                .unwrap();
        let script = json!({ "expression": "3 + 4" });
        let seven = driver.call(None, "Runtime.evaluate", &script, wait).unwrap();
        assert_eq!(seven, json!({ "result": { "value": 7 } }));
        let script = "const done = arguments[1]; \
             (async () => { await null; return (3 + 4\n); })().then( \
             (value) => done({ value: value === undefined ? null : value }), \
             (error) => done({ error: `${error}\\n${(error && error.stack) || ''}` }))";
        let (_, body) = asked.lock().unwrap().last().unwrap().clone();
        assert_eq!(body, json!({ "script": script, "args": ["3 + 4"] }));
    }

    // One wait in CI's Safari (31 December 2026) ended with "no such window"
    // while its page loaded itself again.
    #[test]
    fn a_page_that_loads_another_in_safari_is_no_window_that_is_gone() {
        let port = server(Arc::default());
        let wait = Duration::from_secs(5);
        let mut driver =
            Driver::connect(port, Path::new(""), "safari", &AtomicBool::new(false), || false)
                .unwrap();
        let mut told = |window: &str| {
            let script = json!({ "expression": "reload()" });
            driver.call(Some(window), "Runtime.evaluate", &script, wait).unwrap_err().to_string()
        };
        assert!(told("first").contains(crate::NAVIGATED));
        // One that was closed is told as what it is.
        let gone = told("second");
        assert!(gone.contains("no such window") && !gone.contains(crate::NAVIGATED), "{gone}");
    }

    // The first run in Firefox (31 December 2026), 28 tests: what a script set
    // was not the page's, `import()` gave it another runtime than the page's,
    // and a function that a test waited for was no answer.
    #[test]
    fn a_script_runs_in_firefox_as_the_pages_own() {
        let asked: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let port = server(Arc::clone(&asked));
        let wait = Duration::from_secs(5);
        let mut driver =
            Driver::connect(port, Path::new(""), "firefox", &AtomicBool::new(false), || false)
                .unwrap();
        let mut scripts = |expression: &str| {
            asked.lock().unwrap().clear();
            let script = json!({ "expression": expression });
            let answer = driver.call(None, "Runtime.evaluate", &script, wait);
            let asked = asked.lock().unwrap();
            assert!(asked.iter().all(|(_, body)| body["args"] == json!([expression])));
            let script = |body: &Value| body["script"].as_str().unwrap().to_owned();
            (answer, asked.iter().map(|(_, body)| script(body)).collect::<Vec<_>>())
        };
        let by_the_page = "return window.eval(arguments[0]);";
        // An expression, one with a module, and a list of statements alike.
        for expression in ["3 + 4", "import('/rn.js').then((rn) => rn.go('/'))", "b = 1; b"] {
            let (answer, scripts) = scripts(expression);
            assert_eq!(answer.unwrap(), json!({ "result": { "value": 7 } }), "{expression}");
            let [script] = scripts.as_slice() else { panic!("{expression}: {scripts:?}") };
            assert!(script.contains("(async () => { await null; try {"), "{script}");
            assert!(script.contains(by_the_page), "{script}");
            assert!(script.contains("typeof value === 'function' ? {} : value"), "{script}");
        }

        // A page whose policy forbids it: the window's names, all the same.
        let (answer, asked) = scripts("closed");
        assert_eq!(answer.unwrap(), json!({ "result": { "value": 7 } }));
        assert_eq!(asked.len(), 2);
        assert!(asked[1].contains("await null; with (window) { return (closed\n); }"), "{asked:?}");
        let said = |answer: crate::Result<Value>| {
            answer.unwrap()["exceptionDetails"]["text"].as_str().unwrap().to_owned()
        };
        let (answer, _) = scripts("closed = 1; closed");
        let answer = said(answer);
        assert!(answer.starts_with("the script is no single expression"), "{answer}");
        // Any other error is told as what it is.
        let (answer, asked) = scripts("closed.gone()");
        let error = answer.unwrap_err().to_string();
        assert!(error.contains("closed.gone is not a function"), "{error}");
        assert!(!error.contains(crate::NAVIGATED), "{error}");
        assert_eq!(asked.len(), 2);
        // No module of its own passes for the page's.
        let (answer, asked) = scripts("import('/closed.js')");
        assert!(said(answer).starts_with("in Firefox `import()` needs"));
        assert_eq!(asked.len(), 1);

        // What left the page is not done again in the next one.
        let (answer, asked) = scripts("leave()");
        assert!(answer.unwrap_err().to_string().contains(crate::NAVIGATED));
        assert_eq!(asked.len(), 1);
    }

    // Two tests in Safari (30 December 2026): the page's policy was named,
    // and nothing said that it was the test's script.
    #[test]
    fn statements_that_a_pages_policy_refuses_are_called_so() {
        let port = server(Arc::default());
        let wait = Duration::from_secs(5);
        let mut driver =
            Driver::connect(port, Path::new(""), "safari", &AtomicBool::new(false), || false)
                .unwrap();
        let script = json!({ "expression": "a = 1; a" });
        let answer = driver.call(None, "Runtime.evaluate", &script, wait).unwrap();
        let said = answer["exceptionDetails"]["text"].as_str().unwrap();
        assert!(said.starts_with("the script is no single expression"), "{said}");
        assert!(said.ends_with("EvalError: Refused to evaluate a string"), "{said}");
    }

    // What a test is skipped for is what the driver refuses, and no more.
    #[test]
    fn every_command_that_is_served_is_answered() {
        let asked = Arc::default();
        let port = server(Arc::clone(&asked));
        let wait = Duration::from_secs(5);
        let mut driver =
            Driver::connect(port, Path::new(""), "firefox", &AtomicBool::new(false), || false)
                .unwrap();
        for method in SERVED {
            assert!(serves(method));
            driver.call(None, method, &json!({}), wait).unwrap();
        }
        let refreshed = ("POST /session/s/refresh".to_owned(), json!({}));
        assert!(asked.lock().unwrap().contains(&refreshed), "a reload");
        for need in ["Accessibility.enable", "Emulation.setEmulatedMedia", "--window-size=1,1"] {
            assert!(!serves(need), "{need}");
        }
    }

    #[test]
    fn only_a_webdriver_server_is_driven_as_one() {
        assert_eq!(browser_of(Path::new("/usr/bin/geckodriver")), Some("firefox"));
        assert_eq!(browser_of(Path::new("/usr/bin/safaridriver")), Some("safari"));
        assert_eq!(browser_of(Path::new("/usr/bin/google-chrome")), None);
    }
}
