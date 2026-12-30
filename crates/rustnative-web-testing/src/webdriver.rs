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

use crate::{Error, Result};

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

/// The command that starts the server at `executable`, and its port.
pub(crate) fn command(executable: &Path) -> Result<(Command, u16)> {
    // Free now; the server binds it itself.
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    let mut command = Command::new(executable);
    command
        .args(["--port", &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok((command, port))
}

/// One WebDriver session.
pub(crate) struct Driver {
    port: u16,
    session: String,
    version: String,
    /// The windows opened, and the one the session is in, the last asked.
    windows: Vec<String>,
}

impl Driver {
    /// Waits for the server at `port` and opens a session of `browser`.
    pub(crate) fn connect(port: u16, browser: &str, expired: &AtomicBool) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            if expired.load(Ordering::Acquire) || Instant::now() > deadline {
                return Err(Error::Timeout("the WebDriver server".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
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
        Ok(Self { port, session: session.to_owned(), version, windows: Vec::new() })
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
                let ask = |value: &str| {
                    let script = format!(
                        "const done = arguments[1]; \
                         (async () => {{ await null; return ({value}\n); }})().then( \
                         (value) => done({{ value: value === undefined ? null : value }}), \
                         (error) => done({{ error: `${{error}}\\n${{(error && error.stack) || ''}}` }}))"
                    );
                    let body = json!({ "script": script, "args": [expression] });
                    self.post("execute/async", &body, timeout)
                };
                let answer = match ask(expression.as_str().unwrap_or_default()) {
                    Err(Error::Protocol(error)) if error.contains("javascript error") => {
                        let mut answer = ask("(0, eval)(arguments[0])")?;
                        if let Some(Value::String(error)) = answer.get_mut("error") {
                            if error.starts_with("EvalError") {
                                error.insert_str(0, STATEMENTS);
                            }
                        }
                        answer
                    }
                    answer => answer?,
                };
                Ok(match answer.get("error") {
                    Some(error) => json!({ "exceptionDetails": { "text": error } }),
                    None => json!({ "result": { "value": answer["value"] } }),
                })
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
    use std::net::TcpListener;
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
                } else if path.ends_with("/execute/async") && body["args"][0] == "a = 1; a" {
                    // No expression, on a page whose policy forbids `eval`.
                    if body["script"].as_str().unwrap().contains("eval") {
                        (200, json!({ "error": "EvalError: Refused to evaluate a string" }))
                    } else {
                        (500, json!({ "error": "javascript error", "message": "SyntaxError" }))
                    }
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

    #[test]
    fn a_pages_steps_are_asked_of_a_webdriver_server() {
        let asked = Arc::default();
        let port = server(Arc::clone(&asked));
        let wait = Duration::from_secs(5);
        let mut driver = Driver::connect(port, "firefox", &AtomicBool::new(false)).unwrap();
        let version = driver.call(None, "Browser.getVersion", &json!({}), wait).unwrap();
        assert_eq!(version["product"], "firefox/9");
        let seven = driver.call(None, "Runtime.evaluate", &json!({ "expression": "3 + 4" }), wait);
        assert_eq!(seven.unwrap(), json!({ "result": { "value": 7 } }));
        let script = asked.lock().unwrap().last().unwrap().1["script"].clone();
        let runs = "(async () => { await null; return (3 + 4\n); })()";
        assert!(script.as_str().unwrap().contains(runs), "as a page's own script runs: {script}");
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

    // Two tests in Safari (30 December 2026): the page's policy was named,
    // and nothing said that it was the test's script.
    #[test]
    fn statements_that_a_pages_policy_refuses_are_called_so() {
        let port = server(Arc::default());
        let wait = Duration::from_secs(5);
        let mut driver = Driver::connect(port, "safari", &AtomicBool::new(false)).unwrap();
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
        let mut driver = Driver::connect(port, "firefox", &AtomicBool::new(false)).unwrap();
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
