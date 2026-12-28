//! A new web application, end to end (`PLAN.md` Web milestone J's
//! development loop, checked on Web milestone K's template): `rustnative
//! new --web` makes a project whose test passes; `rustnative dev web`
//! serves it; in Edge, the island counts; an edit rebuilds and reloads the
//! page with the island's state kept; a broken build shows its errors over
//! the page, and the fix takes them away.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// How long the browser may run from each edit on: a rebuild, for which a page
/// waits up to ten minutes, and what is looked at after it.
const REBUILD: Duration = Duration::from_secs(660);

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

struct Process(Child);

impl Process {
    /// Starts `command`, on Unix in a process group of its own.
    fn start(command: &mut Command) -> Self {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        Self(command.spawn().unwrap())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Its whole group, with the server and the build that `dev` started:
        // before the wait below, which gives the number back.
        #[cfg(unix)]
        {
            let kill = format!("kill -9 -{}", self.0.id());
            #[expect(clippy::let_underscore_must_use, reason = "the group may already be gone")]
            let _ = Command::new("sh").args(["-c", &kill]).status();
        }
        #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
        let _ = self.0.kill();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "only reaps the child; its exit status is not needed here"
        )]
        let _ = self.0.wait();
        // Stopping `dev` from outside leaves the server it started running
        // (Windows does not stop a process's children with it).
        if cfg!(windows) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "no stray server may be running, which is fine"
            )]
            let _ = Command::new("taskkill")
                .args(["/F", "/IM", "hello-web.exe"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Whether the application answers, and not `dev` in its place (`503`, while it
/// builds) or nothing.
fn is_up(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else { return false };
    write!(stream, "GET / HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n")
        .unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut status = [0; 12];
    stream.read_exact(&mut status).is_ok() && status.ends_with(b" 200")
}

#[test]
fn a_new_web_application_develops_in_the_browser() {
    let parent = std::env::temp_dir().join(format!("rn-new-web-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&parent);
    std::fs::create_dir_all(&parent).unwrap();
    // The framework's own target folder, so its dependencies are built once.
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace().join("target"), PathBuf::from);
    let status = Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(&parent)
        .args(["new", "hello-web", "--web", "--framework-path"])
        .arg(workspace())
        .status()
        .unwrap();
    assert!(status.success());
    let project = parent.join("hello-web");
    // With the workspace's versions, which are on this machine.
    std::fs::copy(workspace().join("Cargo.lock"), project.join("Cargo.lock")).unwrap();

    // Its test passes as generated.
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(&project)
        .arg("test")
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_NET_OFFLINE", "true")
        .status()
        .unwrap();
    assert!(status.success(), "the generated project's test");

    // `dev web` on a free port.
    let port = free_port();
    let config = project.join("rustnative.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("127.0.0.1:3000", &format!("127.0.0.1:{port}"))).unwrap();
    let mut dev = Process::start(
        Command::new(env!("CARGO_BIN_EXE_rustnative"))
            .current_dir(&project)
            .args(["dev", "web"])
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_NET_OFFLINE", "true")
            .stdout(Stdio::null()),
    );
    let built = (0..1200).any(|_| {
        assert!(dev.0.try_wait().unwrap().is_none(), "dev ended");
        is_up(port) || {
            std::thread::sleep(Duration::from_millis(500));
            false
        }
    });
    assert!(built, "dev never built the application");

    // After the builds: a browser runs under a time limit, which a cold build
    // would use up.
    let Some(browser) =
        rustnative_web_testing::browser_or_skip("a_new_web_application_develops_in_the_browser")
    else {
        return;
    };

    let page = browser.page().unwrap();
    // A page being replaced has no root element for a moment: hence the `?.`.
    page.goto(&format!("http://localhost:{port}/")).unwrap();
    page.wait_until(
        "document.documentElement?.hasAttribute('data-rn-ready')",
        Duration::from_secs(600),
    )
    .unwrap();
    page.click("#i0-click").unwrap();
    page.wait_until(
        "document.getElementById('i0-count').textContent === 'Clicked 1 times'",
        Duration::from_secs(20),
    )
    .unwrap();

    browser.set_hard_limit(REBUILD).unwrap();
    // An edit: rebuilt, restarted, and the page reloads, keeping the count.
    let lib = project.join("src/lib.rs");
    let source = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, source.replace("\"Hello from ", "\"Welcome to ")).unwrap();
    page.wait_until(
        "(document.getElementById('greeting') || {}).textContent === 'Welcome to hello-web'",
        Duration::from_secs(600),
    )
    .unwrap();
    page.wait_until(
        "document.documentElement?.hasAttribute('data-rn-ready') && document.getElementById('i0-count').textContent === 'Clicked 1 times'",
        Duration::from_secs(20),
    )
    .unwrap();

    browser.set_hard_limit(REBUILD).unwrap();
    // A broken build: its errors over the page.
    let edited = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, edited.replace("pub struct Home;", "pub struct Home")).unwrap();
    page.wait_until(
        "(document.getElementById('rn-dev-overlay') || {}).textContent?.includes('The build failed')",
        Duration::from_secs(600),
    )
    .unwrap();
    browser.set_hard_limit(REBUILD).unwrap();
    // Fixed: the page reloads without them.
    std::fs::write(&lib, edited).unwrap();
    page.wait_until(
        "!document.getElementById('rn-dev-overlay') && document.documentElement?.hasAttribute('data-rn-ready')",
        Duration::from_secs(600),
    )
    .unwrap();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&parent);
}
