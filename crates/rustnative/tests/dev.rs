//! The development loop's remote half and its restart (`PLAN.md` Milestone
//! 43): `rustnative dev-agent` receives a build over the wire, refuses a
//! wrong token, and starts what it is sent; `rustnative dev --once` restarts
//! an application keeping its state.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn rustnative() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rustnative"))
}

/// Sends `bytes` as the executable `name` to the agent at `addr`.
fn deploy(addr: &str, token: &str, name: &str, bytes: &[u8], args: &[&str]) -> Value {
    let mut stream = TcpStream::connect(addr).unwrap();
    let header =
        json!({ "format": 1, "token": token, "name": name, "size": bytes.len(), "args": args });
    writeln!(stream, "{header}").unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    if answer["ready"] != json!(true) {
        return answer;
    }
    stream.write_all(bytes).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn the_agent_runs_what_a_token_holder_sends_and_nothing_else() {
    let mut agent = rustnative()
        .args(["dev-agent", "--listen", "127.0.0.1:0", "--max-deployments", "2"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    BufReader::new(agent.stdout.take().unwrap()).read_line(&mut first).unwrap();
    // "rustnative dev-agent listening on <addr> token <token>"
    let words: Vec<&str> = first.split_whitespace().collect();
    let (addr, token) = (words[4], words[6]);

    // L10-F13: a connection that says nothing holds up no deployment, and is
    // not one.
    let _silent = TcpStream::connect(addr).unwrap();
    // A token holder reaches the running application through the agent, and
    // no other port of the machine; nobody else reaches either.
    let relay = |token: &str| {
        let mut stream = TcpStream::connect(addr).unwrap();
        writeln!(stream, "{}", json!({ "format": 1, "token": token, "relay": 22 })).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["error"].clone()
    };
    assert_eq!(relay("nobody's"), json!("wrong token"));
    assert_eq!(relay(token), json!("no application is running there"));

    let program = std::fs::read(env!("CARGO_BIN_EXE_rustnative")).unwrap();
    let refused = deploy(addr, &"0".repeat(token.len()), "app.exe", &program, &[]);
    assert_eq!(refused["error"], json!("wrong token"));

    // A program that is not inspectable runs and exits: the agent says so.
    let ran = deploy(addr, token, "../escape/app.exe", &program, &["--version"]);
    assert!(ran["error"].is_null(), "{ran}");
    assert!(ran["pid"].as_u64().unwrap() > 0);
    assert_eq!(ran["exited"], json!(0));
    assert!(agent.wait().unwrap().success());
    // Written under the user's own folder only — never the shared temporary
    // directory, nor outside the folder — and removed once it is done.
    let folder = rustnative_core::secret::user_directory("rustnative-dev-agent");
    assert!(!folder.with_file_name("escape").exists(), "the name's directories are dropped");
    assert!(!std::env::temp_dir().join("rustnative-dev-agent").join("app.exe").exists());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "the deployment is cleaned up");
    rustnative_core::secret::check_private_directory(&folder).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}

// L10-F13: the token and the executable travel as they are, so neither end
// talks to an address another machine can listen in on.
#[test]
fn the_remote_loop_refuses_an_address_off_this_machine() {
    for args in [
        &["dev-agent", "--listen", "0.0.0.0:0"][..],
        &["dev", "windows", "--remote", "192.0.2.1:7878"],
        &["inspect", "--addr", "192.0.2.1:7878", "hello"],
    ] {
        let output = rustnative()
            .args(args)
            .env("RUSTNATIVE_DEV_TOKEN", "t")
            .env("RUSTNATIVE_INSPECT_TOKEN", "t")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && text.contains("ssh -L"), "{args:?}: {text}");
    }
    // L10-F19: a token on the command line is readable by every program.
    let output = rustnative()
        .args(["inspect", "--addr", "127.0.0.1:1", "--token", "t", "hello"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("--token"), "refused");
    assert!(!output.status.success());
}

#[test]
#[ignore = "builds and runs a desktop application; the interactive CI pass runs it"]
fn a_restart_keeps_the_application_s_state() {
    let hello = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hello-label");
    let output =
        rustnative().current_dir(hello).args(["dev", "windows", "--once"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let restart: Value =
        stdout.lines().rev().find_map(|line| serde_json::from_str(line).ok()).unwrap();
    assert_eq!(restart["restored"], json!(2), "the counter's count and name: {restart}");
    assert_eq!(restart["refused"], json!(0));
}

#[test]
fn doctor_says_what_it_would_install_without_installing() {
    let output = rustnative().args(["doctor", "--install", "--dry-run"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("nothing to install") || text.contains("rustup component add llvm-tools"),
        "{text}"
    );
}
