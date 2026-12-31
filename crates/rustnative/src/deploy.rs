//! `rustnative deploy` and `rustnative update` (`PLAN.md` Milestone 50).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use rustnative_core::secret;
use rustnative_server::deploy::container::{self, Service};
use rustnative_server::deploy::serverless;

use crate::error::{Error, Result};
use crate::files::Edits;
use crate::project::Project;

/// `rustnative deploy`.
#[derive(Debug, clap::Subcommand)]
pub enum DeployCommand {
    /// Write infrastructure descriptions to `deploy/`.
    Export {
        /// `container`, `compose`, `kubernetes`, `systemd`, `sam` (a
        /// function), `spin` (an edge module), or `all`.
        target: String,
        /// The port the server listens on.
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Build the container image too (needs Docker).
        #[arg(long)]
        build: bool,
        /// Replace descriptions that were edited since they were written.
        /// Without it, one that differs is named and nothing is written.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        edits: Edits,
    },
    /// Drive a local long-lived deployment.
    Local {
        /// What to do.
        #[command(subcommand)]
        action: LocalAction,
    },
}

/// `rustnative deploy local`.
#[derive(Debug, clap::Subcommand)]
pub enum LocalAction {
    /// Run the traffic-splitting proxy (in the foreground).
    Start {
        /// What the revisions are: servers, or `serve static`, `serve
        /// lambda`, or `serve wagi` emulators, each on its own port.
        #[arg(long, value_enum, default_value = "server")]
        target: DeployTarget,
        /// Where clients connect.
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// The address clients connect to: this machine only by default,
        /// `0.0.0.0` for every machine that can reach it.
        #[arg(long, default_value = "127.0.0.1")]
        address: std::net::IpAddr,
        /// Take revisions on other machines too. What visitors send, their
        /// cookies too, goes to them unencrypted: for a network that you trust.
        #[arg(long)]
        allow_plain_http: bool,
        /// The loopback control port the other actions use.
        #[arg(long, default_value_t = 8081)]
        control: u16,
    },
    /// Add a revision (it takes no traffic until promoted, unless it is the first).
    Add {
        /// Its name.
        name: String,
        /// Where it listens (`127.0.0.1:9001`); on another machine only if the
        /// deployment was started with `--allow-plain-http`.
        address: String,
        /// The control port.
        #[arg(long, default_value_t = 8081)]
        control: u16,
    },
    /// Send a percentage of traffic to a revision.
    Promote {
        /// The revision.
        name: String,
        /// Its share.
        #[arg(long, default_value_t = 100)]
        percent: u8,
        /// The control port.
        #[arg(long, default_value_t = 8081)]
        control: u16,
        #[command(flatten)]
        edits: Edits,
    },
    /// Send all traffic back to the previous revision.
    Rollback {
        /// The control port.
        #[arg(long, default_value_t = 8081)]
        control: u16,
        #[command(flatten)]
        edits: Edits,
    },
    /// Where traffic goes.
    Status {
        /// The control port.
        #[arg(long, default_value_t = 8081)]
        control: u16,
    },
}

/// What a local deployment's revisions are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum DeployTarget {
    /// Long-lived servers.
    Server,
    /// Static exports, each under `rustnative serve static`.
    Static,
    /// Functions, each under `rustnative serve lambda`.
    Function,
    /// Edge modules, each under `rustnative serve wagi`.
    Edge,
}

impl From<DeployTarget> for rustnative_server::deploy::Target {
    fn from(target: DeployTarget) -> Self {
        match target {
            DeployTarget::Server => Self::Server,
            DeployTarget::Static => Self::Static,
            DeployTarget::Function => Self::Function,
            DeployTarget::Edge => Self::Edge,
        }
    }
}

fn usage(error: impl std::fmt::Display) -> Error {
    Error::Usage(error.to_string())
}

fn io(what: String) -> impl FnOnce(std::io::Error) -> Error {
    move |cause| Error::Io { what, cause }
}

/// Where the deployment controlled on `port` keeps its token of `kind`
/// (`deploy-<port>.token` for the control API, `deploy-<port>-preview.token`
/// for previews): the user's own directory (`rustnative_core::secret`).
fn token_path(port: u16, kind: TokenKind) -> PathBuf {
    secret::user_directory("rustnative-deploy").join(match kind {
        TokenKind::Control => format!("deploy-{port}.token"),
        TokenKind::Preview => format!("deploy-{port}-preview.token"),
    })
}

/// The two tokens a local deployment issues.
#[derive(Clone, Copy)]
enum TokenKind {
    /// Drives the control API: moves all traffic.
    Control,
    /// Previews an unpromoted revision through the public proxy.
    Preview,
}

/// Makes a fresh token of `kind` for this run of the deployment controlled
/// on `port` and writes it where only this user can read it.
fn issue_token(port: u16, kind: TokenKind) -> Result<(String, PathBuf)> {
    let path = token_path(port, kind);
    let folder = path.parent().unwrap_or(Path::new("."));
    secret::private_directory(folder)
        .map_err(io(format!("make a private folder at {}", folder.display())))?;
    let token = rustnative_server::random_token(32);
    rustnative_core::fs::write_atomic_private(&path, token.as_bytes())
        .map_err(io(format!("write {}", path.display())))?;
    Ok((token, path))
}

/// A plain HTTP/1.1 request to the loopback control API, with this run's
/// token.
fn control(port: u16, method: &str, path: &str, body: &str) -> Result<String> {
    let file = token_path(port, TokenKind::Control);
    let token = std::fs::read_to_string(&file).map_err(io(format!(
        "read the control token in {} (is `rustnative deploy local start` running?)",
        file.display()
    )))?;
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .map_err(io(format!("reach the deployment on port {port}")))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        token.trim(),
        body.len()
    )
    .map_err(io("send to the deployment".into()))?;
    let mut response = String::new();
    stream.read_to_string(&mut response).map_err(io("read the deployment's answer".into()))?;
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    if !head.starts_with("HTTP/1.1 2") {
        return Err(usage(format!("the deployment refused: {}", body.trim())));
    }
    Ok(body.to_owned())
}

/// Writes `files` into `out`. A description that is there and says
/// something else was edited, or describes an older configuration: it is
/// replaced only with `force`, and until then nothing is written.
fn write_descriptions(
    out: &Path,
    files: &[(String, String)],
    force: bool,
    edits: Edits,
) -> Result<()> {
    let mut wanted = Vec::new();
    let mut edited = Vec::new();
    for (name, text) in files {
        let path = out.join(name);
        match crate::files::read_if_there(&path)? {
            // Git may have given the file this system's line ends.
            Some(there) if there.replace("\r\n", "\n") == *text => {
                println!("deploy: {} is up to date", path.display());
            }
            there => {
                if there.is_some() {
                    edited.push(path.display().to_string());
                }
                wanted.push((path, text));
            }
        }
    }
    if !(edited.is_empty() || force) {
        return Err(usage(format!(
            "{} differs from what would be written; nothing was written. Pass --force to replace it \
             and lose the changes made to it",
            edited.join(", ")
        )));
    }
    for (path, text) in wanted {
        if edits.write_in_folder(&path, text)? {
            println!("deploy: wrote {}", path.display());
        }
    }
    Ok(())
}

/// What sending `percent` of the traffic to `revision`, or all of it to the
/// previous one, would change in the deployment whose `/status` is `status`.
/// What the deployment would refuse is an error here too.
fn rehearsed(status: &str, revision: Option<&str>, percent: u8) -> Result<String> {
    let status: rustnative_server::deploy::DeploymentStatus = serde_json::from_str(status)
        .map_err(|error| {
            let why = rustnative_core::log::json_error(&error);
            usage(format!("the deployment's status cannot be read: {why}"))
        })?;
    let revision = match revision {
        Some(name) if status.revisions.iter().any(|revision| revision.name == name) => name,
        Some(name) => return Err(usage(format!("no revision {name}"))),
        None => status.previous.as_deref().ok_or_else(|| usage("there is no previous revision"))?,
    };
    let now = status.weights.iter().map(|(name, share)| format!("{name} has {share}%"));
    let now = now.collect::<Vec<_>>().join(", ");
    Ok(format!("dry run: would send {}% of the traffic to {revision}; now {now}", percent.min(100)))
}

/// `text` with [`RESOURCES`] below the line that names its generator.
fn with_note(text: &str) -> String {
    const GENERATED: &str = "# Generated by ";
    let found = text.split_once(GENERATED);
    match found.and_then(|(above, rest)| Some((above, rest.split_once('\n')?))) {
        Some((above, (by, below))) => format!("{above}{GENERATED}{by}\n{RESOURCES}{below}"),
        None => format!("{RESOURCES}{text}"),
    }
}

/// What a description says of a project that declares `[resources]`: it asks
/// the operator for none of them, because a release build reads none.
const RESOURCES: &str = "\
# `[resources]` in rustnative.toml is for `rustnative dev`: a release build takes its
# resources from the application's own configuration, such as the environment variables
# it reads with `rustnative_server::config::Config::env`.
";

/// Runs a `deploy` command.
///
/// # Errors
///
/// The project cannot be read, a file cannot be written, or the
/// deployment refused.
pub fn run(here: &Path, command: DeployCommand) -> Result<()> {
    match command {
        DeployCommand::Export { target, port, build, force, edits } => {
            let project = Project::find(here)?;
            let service = Service {
                name: project.config.app.name.clone(),
                binary: project.config.app.name.clone(),
                version: project.config.app.version.clone(),
                port,
                environment: Vec::new(),
                resources: project.config.resources.keys().cloned().collect(),
            };
            let all = target == "all";
            let mut files: Vec<(String, String)> = Vec::new();
            let mut emit = |name: &str, text: String| {
                let text = if service.resources.is_empty() { text } else { with_note(&text) };
                files.push((name.to_owned(), text));
            };
            if all || target == "container" {
                emit("Dockerfile", container::dockerfile(&service));
            }
            if all || target == "compose" {
                emit("compose.yaml", container::compose(&service));
            }
            if all || target == "kubernetes" {
                emit("kubernetes.yaml", container::kubernetes(&service));
            }
            if all || target == "systemd" {
                emit(&format!("{}.service", service.name), container::systemd(&service));
            }
            if all || target == "sam" {
                let function = serverless::Function {
                    name: service.name.clone(),
                    code: "../target/web/lambda".into(),
                    memory_mb: 128,
                    timeout_s: 10,
                    environment: service.environment.clone(),
                };
                emit("template.yaml", serverless::sam(&function));
            }
            if all || target == "spin" {
                let module = serverless::EdgeModule {
                    name: service.name.clone(),
                    source: format!("../target/web/wagi/{}.wasm", service.binary),
                    outbound: Vec::new(),
                    environment: service.environment.clone(),
                };
                emit("spin.toml", serverless::spin(&module));
            }
            if files.is_empty() {
                return Err(usage(format!(
                    "{target:?}: expected container, compose, kubernetes, systemd, sam, spin, or all"
                )));
            }
            write_descriptions(&project.root.join("deploy"), &files, force, edits)?;
            if build && edits.dry_run {
                println!("dry run: would build the container image; not checked: that it builds");
                return Ok(());
            }
            if build {
                let docker = std::process::Command::new("docker").arg("--version").output();
                if docker.is_ok_and(|output| output.status.success()) {
                    let status = std::process::Command::new("docker")
                        .current_dir(&project.root)
                        .args(["build", "-f", "deploy/Dockerfile", "-t", &service.name, "."])
                        .status()
                        .map_err(io("run docker".into()))?;
                    if !status.success() {
                        return Err(usage("docker build failed"));
                    }
                } else {
                    return Err(usage(
                        "Docker does not run here: the Dockerfile is written, the image is not built",
                    ));
                }
            }
            Ok(())
        }
        DeployCommand::Local { action } => match action {
            LocalAction::Start {
                target,
                port,
                address,
                allow_plain_http,
                control: control_port,
            } => {
                let runtime =
                    tokio::runtime::Runtime::new().map_err(io("start the runtime".into()))?;
                runtime.block_on(async {
                    let proxy = tokio::net::TcpListener::bind((address, port))
                        .await
                        .map_err(io(format!("listen on {address} port {port}")))?;
                    let controller = tokio::net::TcpListener::bind(("127.0.0.1", control_port))
                        .await
                        .map_err(io(format!("listen on {control_port}")))?;
                    // Only now: the token files are named by the control
                    // port, and until it is ours they are those of the
                    // deployment that has it.
                    let (preview, preview_file) = issue_token(control_port, TokenKind::Preview)?;
                    let (token, file) = issue_token(control_port, TokenKind::Control)?;
                    let mut adapter =
                        rustnative_server::deploy::LocalAdapter::for_target(target.into())
                            .with_preview_token(preview);
                    if allow_plain_http {
                        adapter = adapter.allow_plain_http();
                    }
                    println!(
                        "deploy: a {} on {address} port {port}; control on 127.0.0.1:{control_port}, its token in {}",
                        adapter.target().name(),
                        file.display()
                    );
                    println!(
                        "deploy: a preview (x-revision) needs x-preview-token, its value in {}",
                        preview_file.display()
                    );
                    tokio::spawn(adapter.splitter().serve(proxy));
                    adapter
                        .control(control_port, token)
                        .into_service()
                        .serve(controller, std::future::pending())
                        .await
                        .map_err(io("serve".into()))
                })
            }
            LocalAction::Add { name, address, control: port } => {
                let address: std::net::SocketAddr = address.parse().map_err(usage)?;
                let body = serde_json::json!({ "name": name, "address": address }).to_string();
                println!("{}", control(port, "POST", "/revisions", &body)?);
                Ok(())
            }
            LocalAction::Promote { name, percent, control: port, edits } => {
                if edits.dry_run {
                    let status = control(port, "GET", "/status", "")?;
                    println!("{}", rehearsed(&status, Some(&name), percent)?);
                    return Ok(());
                }
                let body = serde_json::json!({ "revision": name, "percent": percent }).to_string();
                println!("{}", control(port, "POST", "/promote", &body)?);
                Ok(())
            }
            LocalAction::Rollback { control: port, edits } => {
                if edits.dry_run {
                    let status = control(port, "GET", "/status", "")?;
                    println!("{}", rehearsed(&status, None, 100)?);
                    return Ok(());
                }
                println!("{}", control(port, "POST", "/rollback", "")?);
                Ok(())
            }
            LocalAction::Status { control: port } => {
                println!("{}", control(port, "GET", "/status", "")?);
                Ok(())
            }
        },
    }
}

/// `rustnative update`.
#[derive(Debug, clap::Subcommand)]
pub enum UpdateCommand {
    /// Make a publisher key pair.
    Keygen {
        /// Where to write the secret key (keep it out of the repository). A
        /// file that is there is refused: installed copies trust the key
        /// in it, and no other can sign their updates.
        #[arg(long)]
        out: PathBuf,
    },
    /// Write a signed update manifest for a package.
    Manifest {
        /// The version offered (Semantic Versioning 2.0.0, such as `1.2.0`).
        #[arg(long)]
        version: String,
        /// Where the package will be downloaded from.
        #[arg(long)]
        url: String,
        /// The package file.
        #[arg(long)]
        package: PathBuf,
        /// The share of installations offered it.
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u8).range(..=100))]
        rollout: u8,
        /// How long installations believe the manifest; republish before then.
        #[arg(long, default_value_t = 30)]
        expires_in_days: u64,
        /// The secret key file.
        #[arg(long)]
        key: PathBuf,
    },
}

/// The key in the file at `path`: 64 hexadecimal digits, and nothing a
/// damaged copy could be missing.
fn read_key(path: &Path) -> Result<[u8; 32]> {
    let text = std::fs::read_to_string(path).map_err(io(format!("read {}", path.display())))?;
    let digits: Option<Vec<u32>> = text.trim().chars().map(|digit| digit.to_digit(16)).collect();
    digits
        .filter(|digits| digits.len() == 64)
        .map(|digits| {
            digits
                .as_chunks::<2>()
                .0
                .iter()
                .filter_map(|pair| u8::try_from(pair[0] * 16 + pair[1]).ok())
                .collect::<Vec<u8>>()
        })
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| usage(format!("{} is not a 32-byte key", path.display())))
}

/// Writes the key `text` to the new file `out`, which only this user can
/// read (L10-F12).
fn write_key(out: &Path, text: &str) -> Result<()> {
    let mut file = secret::create_private_file(out).map_err(|cause| {
        if cause.kind() == std::io::ErrorKind::AlreadyExists {
            usage(format!(
                "{} already exists: a key that has signed an update cannot be replaced, because \
                 installed copies trust no other. Nothing was written",
                out.display()
            ))
        } else {
            Error::Io { what: format!("write {}", out.display()), cause }
        }
    })?;
    file.write_all(text.as_bytes()).and_then(|()| file.sync_all()).map_err(|cause| {
        if std::fs::remove_file(out).is_err() {
            rustnative_core::log::error(&format!(
                "warning: {} is unfinished and could not be removed",
                out.display()
            ));
        }
        Error::Io { what: format!("write {}", out.display()), cause }
    })
}

/// Runs an `update` command.
///
/// # Errors
///
/// A file cannot be read or written.
pub fn run_update(here: &Path, command: UpdateCommand) -> Result<()> {
    match command {
        UpdateCommand::Keygen { out } => {
            // A signing key comes from the operating system's
            // cryptographic random source, nothing weaker.
            let mut key = [0u8; 32];
            getrandom::getrandom(&mut key)
                .map_err(|error| usage(format!("no randomness: {error}")))?;
            write_key(&out, &hex(&key))?;
            println!(
                "update: the secret key is in {}; keep it out of the repository",
                out.display()
            );
            println!(
                "update: put this in rustnative.toml:\n[update]\npublic-key = \"{}\"",
                update_key(&key)
            );
            Ok(())
        }
        UpdateCommand::Manifest { version, url, package, rollout, expires_in_days, key } => {
            let project = Project::find(here)?;
            let bytes =
                std::fs::read(&package).map_err(io(format!("read {}", package.display())))?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            let version = version.parse().map_err(usage)?;
            let manifest = rustnative_update::UpdateManifest {
                app: project.config.app.id.clone(),
                version,
                url,
                sha256: rustnative_update::sha256_hex(&bytes),
                size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                rollout,
                payload: rustnative_update::PayloadKind::Application,
                expires: now.saturating_add(expires_in_days.saturating_mul(86_400)),
            };
            let secret = read_key(&key)?;
            let trusted = project.config.update.as_ref().map(|update| update.public_key.as_str());
            if trusted != Some(update_key(&secret).as_str()) {
                return Err(usage(format!(
                    "{} is not the key rustnative.toml's [update] public-key trusts; installed copies would refuse this update",
                    key.display()
                )));
            }
            println!("{}", String::from_utf8_lossy(&manifest.sign(&secret)));
            Ok(())
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn update_key(secret: &[u8; 32]) -> String {
    rustnative_update::public_key(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("rustnative-keys-{name}-{}", std::process::id()));
        crate::error::clear_directory(&folder).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    // L10-F12: a digit that is not one was skipped, and the rest used.
    #[test]
    fn a_damaged_key_file_is_not_a_key() {
        let folder = scratch("read");
        let file = folder.join("key");
        let good = "0f".repeat(32);
        std::fs::write(&file, format!("{good}\n")).unwrap();
        assert_eq!(read_key(&file).unwrap(), [15; 32]);
        for bad in [
            good.replacen("0f", "0x", 1),
            format!("{good}zz"),
            format!("+f{}", "0f".repeat(31)),
            "0f".repeat(31),
            "é".repeat(32),
            String::new(),
        ] {
            std::fs::write(&file, &bad).unwrap();
            assert!(read_key(&file).is_err(), "{bad:?}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // L10-F12: a start that fails must not replace the tokens of the
    // deployment that holds the port.
    #[test]
    fn a_start_that_cannot_listen_issues_no_token() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let control = held.local_addr().unwrap().port();
        let files = [TokenKind::Preview, TokenKind::Control].map(|kind| token_path(control, kind));
        let read = || files.clone().map(|file| std::fs::read_to_string(file).ok());
        let before = read();
        let start = LocalAction::Start {
            target: DeployTarget::Server,
            port: 0,
            address: std::net::Ipv4Addr::LOCALHOST.into(),
            allow_plain_http: false,
            control,
        };
        let refused = run(Path::new("."), DeployCommand::Local { action: start }).unwrap_err();
        assert!(refused.to_string().contains(&control.to_string()), "{refused}");
        assert_eq!(read(), before);
    }

    // L10.10
    #[test]
    fn a_dry_run_names_what_it_would_replace_and_replaces_nothing() {
        let folder = scratch("dry");
        let out = folder.join("deploy");
        let files = [("Dockerfile".to_owned(), "FROM scratch\n".to_owned())];
        let dry = Edits { dry_run: true };
        write_descriptions(&out, &files, false, dry).unwrap();
        assert!(!out.exists());
        write_descriptions(&out, &files, false, Edits::default()).unwrap();
        std::fs::write(out.join("Dockerfile"), "edited").unwrap();
        assert!(write_descriptions(&out, &files, false, dry).is_err(), "as without --dry-run");
        write_descriptions(&out, &files, true, dry).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("Dockerfile")).unwrap(), "edited");
        std::fs::remove_dir_all(&folder).unwrap();

        let status = r#"{"revisions":[{"name":"r1","address":"127.0.0.1:1"},
            {"name":"r2","address":"127.0.0.1:2"}],"weights":{"r2":100},"previous":"r1"}"#;
        let back = rehearsed(status, None, 100).unwrap();
        assert!(back.contains("100% of the traffic to r1") && back.contains("r2 has 100%"));
        assert!(rehearsed(status, Some("r2"), 10).unwrap().contains("10% of the traffic to r2"));
        assert!(rehearsed(status, Some("r3"), 10).is_err());
        assert!(rehearsed(&status.replace("\"r1\"}", "null}"), None, 100).is_err());
    }

    // L10-F12
    #[test]
    fn a_key_is_written_once_for_its_owner_only() {
        let folder = scratch("write");
        let file = folder.join("key");
        write_key(&file, "first").unwrap();
        let refused = write_key(&file, "second").unwrap_err();
        assert!(refused.to_string().contains("already exists"), "{refused}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
