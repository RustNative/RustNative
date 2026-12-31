//! `rustnative deploy` and `rustnative update` (`PLAN.md` Milestone 50):
//! infrastructure descriptions from the project, and update manifests the
//! installed application's updater accepts.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn project(name: &str) -> std::path::PathBuf {
    let project = std::env::temp_dir().join(format!("rustnative-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&project);
    std::fs::create_dir_all(&project).unwrap();
    project
}

fn run(project: &std::path::Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(project)
        .args(arguments)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `command` with the user's own directory (`rustnative_core::secret`) at
/// `folder`, on every system.
fn in_user_directory<'a>(command: &'a mut Command, folder: &std::path::Path) -> &'a mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // The XDG specification's own condition on it.
        std::fs::create_dir_all(folder).unwrap();
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    ["XDG_RUNTIME_DIR", "TMPDIR", "LOCALAPPDATA"]
        .into_iter()
        .fold(command, |command, variable| command.env(variable, folder))
}

const APP: &str = "[app]\nname = \"notes\"\nid = \"dev.rustnative.notes\"\ndisplay-name = \"Notes\"\nversion = \"1.0.0\"\n";

#[test]
fn export_writes_every_description() {
    let project = project("deploy");
    std::fs::write(
        project.join("rustnative.toml"),
        format!("{APP}\n[resources.data]\nkind = \"directory\"\n"),
    )
    .unwrap();
    stdout(&run(&project, &["deploy", "export", "all", "--port", "9000"]));
    let dockerfile = std::fs::read_to_string(project.join("deploy/Dockerfile")).unwrap();
    assert!(
        dockerfile.contains("COPY target/release/notes /app/notes")
            && dockerfile.contains("EXPOSE 9000")
    );
    assert!(
        project.join("deploy/kubernetes.yaml").is_file()
            && project.join("deploy/notes.service").is_file()
    );
    assert!(
        !run(&project, &["deploy", "export", "helm"]).status.success(),
        "an unknown target is refused"
    );

    // L10-F19 (2): what was edited is replaced only when asked.
    let edited = "FROM scratch\n";
    std::fs::write(project.join("deploy/Dockerfile"), edited).unwrap();
    std::fs::remove_file(project.join("deploy/compose.yaml")).unwrap();
    let refused = run(&project, &["deploy", "export", "all", "--port", "9000"]);
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(!refused.status.success() && why.contains("Dockerfile"), "{why}");
    assert!(!why.contains("kubernetes.yaml"), "one that is unchanged is no obstacle: {why}");
    assert_eq!(std::fs::read_to_string(project.join("deploy/Dockerfile")).unwrap(), edited);
    assert!(!project.join("deploy/compose.yaml").exists(), "nothing was written");
    stdout(&run(&project, &["deploy", "export", "all", "--port", "9000", "--force"]));
    assert_eq!(std::fs::read_to_string(project.join("deploy/Dockerfile")).unwrap(), dockerfile);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

/// The environment variables a release build reads, by `docs/env-vars.md`,
/// which `env_inventory.rs` keeps in step with the source.
fn read_in_release() -> Vec<String> {
    let page = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/env-vars.md");
    let page = std::fs::read_to_string(page).unwrap();
    page.lines()
        .filter_map(|line| {
            let mut cells = line.split('|').skip(1).map(str::trim);
            let name = cells.next()?.trim_matches('`').to_owned();
            cells.nth(1)?.starts_with("honoured").then_some(name)
        })
        .collect()
}

// Review of the command line, 4: it asked the operator for
// `RUSTNATIVE_RESOURCE_<NAME>`, which a release build ignores, and the
// Kubernetes pod did not start without it.
#[test]
fn an_exported_description_names_only_variables_a_release_build_reads() {
    let honoured = read_in_release();
    let project = project("deploy-variables");
    let declared = "[resources.data]\nkind = \"directory\"\n[resources.my-data]\nkind = \"file\"\n";
    for (resources, says) in [(declared, 1), ("", 0)] {
        std::fs::write(project.join("rustnative.toml"), format!("{APP}\n{resources}")).unwrap();
        stdout(&run(&project, &["deploy", "export", "all", "--force"]));
        let mut named = 0;
        for file in [
            "Dockerfile",
            "compose.yaml",
            "kubernetes.yaml",
            "notes.service",
            "template.yaml",
            "spin.toml",
        ] {
            let text = std::fs::read_to_string(project.join("deploy").join(file)).unwrap();
            let variables = text
                .split(|c: char| !c.is_ascii_uppercase() && !c.is_ascii_digit() && c != '_')
                .filter(|word| {
                    word.contains('_') && word.starts_with(|c: char| c.is_ascii_uppercase())
                });
            for variable in variables {
                assert!(honoured.iter().any(|name| name == variable), "{file} names {variable}");
                named += 1;
            }
            let note =
                "a release build takes its\n# resources from the application's own configuration";
            assert_eq!(text.matches(note).count(), says, "{file}:\n{text}");
            assert!(text.starts_with('#'), "{file}:\n{text}");
        }
        assert!(named >= 4, "RUSTNATIVE_DATA_DIR is found in four of them: {named}");
    }
    std::fs::remove_dir_all(project).unwrap();
}

// It said so and ended with success, so a script went on with no image.
#[test]
fn an_image_that_cannot_be_built_is_an_error() {
    let project = project("no-docker");
    std::fs::write(project.join("rustnative.toml"), APP).unwrap();
    let export = || {
        let output = Command::new(env!("CARGO_BIN_EXE_rustnative"))
            .current_dir(&project)
            .args(["deploy", "export", "container", "--build", "--force"])
            .env("PATH", &project)
            // No Docker that is found all the same builds anything.
            .env("DOCKER_HOST", "tcp://127.0.0.1:1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success(), "{said}");
        let written = project.join("deploy/Dockerfile").is_file();
        assert!(written, "the description is written all the same: {said}");
        said
    };
    let said = export();
    let none = said.contains("the image is not built");
    // Windows looks in its own folder before `PATH`, and some machines have
    // Docker there.
    assert!(none || cfg!(windows) && said.contains("docker build failed"), "{said}");
    // One that runs and cannot build.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let docker = project.join("docker");
        std::fs::write(&docker, "#!/bin/sh\n[ \"$1\" = --version ]\n").unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let said = export();
        assert!(said.contains("docker build failed"), "{said}");
    }
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn a_manifest_is_signed_only_with_the_trusted_key() {
    let project = project("update");
    std::fs::write(project.join("rustnative.toml"), APP).unwrap();
    let printed = stdout(&run(&project, &["update", "keygen", "--out", "publisher.key"]));
    let public =
        printed.split("public-key = \"").nth(1).unwrap().split('"').next().unwrap().to_owned();
    // An empty stored ZIP: its end-of-central-directory record alone.
    let package = [&0x0605_4b50u32.to_le_bytes()[..], &[0; 18]].concat();
    std::fs::write(project.join("package.zip"), &package).unwrap();
    let manifest = [
        "update",
        "manifest",
        "--version",
        "1.1.0",
        "--url",
        "https://example.com/notes-1.1.0.zip",
    ];
    let with = |key: &str| {
        let mut arguments = manifest.to_vec();
        arguments.extend(["--package", "package.zip", "--rollout", "100", "--key", key]);
        run(&project, &arguments)
    };

    assert!(
        !with("publisher.key").status.success(),
        "no [update] public-key: nothing is trusted yet"
    );
    std::fs::write(
        project.join("rustnative.toml"),
        format!("{APP}\n[update]\npublic-key = \"{public}\"\n"),
    )
    .unwrap();
    let signed = stdout(&with("publisher.key"));

    stdout(&run(&project, &["update", "keygen", "--out", "other.key"]));
    assert!(!with("other.key").status.success(), "a key the application does not trust is refused");

    #[cfg(windows)]
    {
        use rustnative_windows::update::{Decision, TrustedKey, UpdateError, Updater};
        let keys = [TrustedKey::new(&public).unwrap()];
        let updater =
            Updater::new(project.join("install"), "dev.rustnative.notes", &keys, "1.0.0").unwrap();
        let Ok(Decision::Update(taken)) = updater.check(signed.as_bytes()) else {
            panic!("the updater accepts what the CLI signed: {signed}")
        };
        let mut tampered = package.clone();
        tampered[21] = 1;
        assert_eq!(updater.stage(&taken, &tampered[..]), Err(UpdateError::BadDigest));
        assert!(
            updater.stage(&taken, &package[..]).is_ok(),
            "the digest the CLI wrote is the package's"
        );
        let other =
            Updater::new(project.join("other"), "dev.rustnative.other", &keys, "1.0.0").unwrap();
        assert!(
            matches!(other.check(signed.as_bytes()), Err(UpdateError::WrongApplication { .. })),
            "another application signed with the same key refuses it"
        );
    }
    #[cfg(not(windows))]
    let _ = signed;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(project);
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
        let _ = self.0.kill();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "only reaps the child; its exit status is not needed here"
        )]
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The status line of a raw request to the control port.
fn status_of(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response.lines().next().unwrap_or_default().to_owned()
}

/// A deployment started with `options`, once it answers.
fn deployment(runtime: &std::path::Path, proxy: u16, control: u16, options: &[&str]) -> Process {
    let deployment = Process(
        in_user_directory(&mut Command::new(env!("CARGO_BIN_EXE_rustnative")), runtime)
            .args(["deploy", "local", "start"])
            .args(["--port", &proxy.to_string(), "--control", &control.to_string()])
            .args(options)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let token_file = runtime.join("rustnative-deploy").join(format!("deploy-{control}.token"));
    let started = Instant::now();
    while !token_file.is_file() || TcpStream::connect(("127.0.0.1", control)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(60), "the deployment did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    deployment
}

#[test]
fn a_revision_on_another_machine_needs_a_deployment_that_allows_plain_http() {
    let runtime = project("deploy-far");
    for (options, allowed) in [(&[][..], false), (&["--allow-plain-http"][..], true)] {
        let (proxy, control) = (free_port(), free_port());
        let _deployment = deployment(&runtime, proxy, control, options);
        let far = in_user_directory(&mut Command::new(env!("CARGO_BIN_EXE_rustnative")), &runtime)
            .args(["deploy", "local", "add", "r1", "10.0.0.7:9001"])
            .args(["--control", &control.to_string()])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&far.stderr);
        assert_eq!(far.status.success(), allowed, "{said}");
        assert!(
            allowed || said.contains("10.0.0.7") && said.contains("--allow-plain-http"),
            "{said}"
        );
    }
    std::fs::remove_dir_all(runtime).unwrap();
}

/// `deploy local`'s other commands reach the control API with the token
/// `start` left for this user; nothing without it does.
#[test]
fn the_local_control_api_answers_only_this_user_s_cli() {
    let runtime = project("deploy-run");
    let (proxy, control) = (free_port(), free_port());
    let _deployment = deployment(&runtime, proxy, control, &[]);
    #[cfg(unix)]
    let token_file = runtime.join("rustnative-deploy").join(format!("deploy-{control}.token"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let preview =
            runtime.join("rustnative-deploy").join(format!("deploy-{control}-preview.token"));
        for file in [&token_file, &preview] {
            let mode = std::fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "only this user reads {}", file.display());
        }
    }
    let cli = |arguments: &[&str]| {
        in_user_directory(&mut Command::new(env!("CARGO_BIN_EXE_rustnative")), &runtime)
            .args(["deploy", "local"])
            .args(arguments)
            .args(["--control", &control.to_string()])
            .output()
            .unwrap()
    };
    stdout(&cli(&["add", "r1", "127.0.0.1:9001"]));
    stdout(&cli(&["add", "r2", "127.0.0.1:9002"]));
    stdout(&cli(&["promote", "r2", "--percent", "100"]));
    let status = stdout(&cli(&["status"]));
    assert!(status.contains(r#""weights":{"r2":100}"#), "{status}");

    let body = r#"{"revision":"r1","percent":100}"#;
    let forged = status_of(
        control,
        &format!(
            "POST /promote HTTP/1.1\r\nHost: 127.0.0.1:{control}\r\nContent-Type: text/plain;charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(forged.contains(" 401 "), "{forged}");
    let elsewhere =
        std::env::temp_dir().join(format!("rustnative-elsewhere-{}", std::process::id()));
    let other_user =
        in_user_directory(&mut Command::new(env!("CARGO_BIN_EXE_rustnative")), &elsewhere)
            .args(["deploy", "local", "rollback", "--control", &control.to_string()])
            .output()
            .unwrap();
    assert!(!other_user.status.success(), "no token, no control");
    assert!(stdout(&cli(&["status"])).contains(r#""weights":{"r2":100}"#));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(elsewhere);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(runtime);
}
