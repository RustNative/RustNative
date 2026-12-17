//! `rustnative deploy` and `rustnative update` (`PLAN.md` Milestone 50).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use rustnative_server::deploy::container::{self, Service};
use rustnative_server::deploy::serverless;

use crate::error::{Error, Result};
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
        /// The loopback control port the other actions use.
        #[arg(long, default_value_t = 8081)]
        control: u16,
    },
    /// Add a revision (it takes no traffic until promoted, unless it is the first).
    Add {
        /// Its name.
        name: String,
        /// Where it listens (`127.0.0.1:9001`).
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
    },
    /// Send all traffic back to the previous revision.
    Rollback {
        /// The control port.
        #[arg(long, default_value_t = 8081)]
        control: u16,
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
/// for previews): a directory only this user can read
/// (`$XDG_RUNTIME_DIR/rustnative`, else `~/.rustnative/run`).
fn token_path(port: u16, kind: TokenKind) -> Result<PathBuf> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join("rustnative"))
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".rustnative").join("run"))
        })
        .ok_or_else(|| usage("no per-user directory (set HOME) to keep the control token in"))?;
    Ok(folder.join(match kind {
        TokenKind::Control => format!("deploy-{port}.token"),
        TokenKind::Preview => format!("deploy-{port}-preview.token"),
    }))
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
    let path = token_path(port, kind)?;
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(io(format!("create {}", folder.display())))?;
    let token = rustnative_server::random_token(32);
    // A new file, created private (never an old one whose mode someone else
    // set), then renamed into place so a client never reads half of it.
    let fresh = path.with_extension("token.new");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a leftover that cannot be removed makes the `create_new` below fail, and that error is returned"
    )]
    let _ = std::fs::remove_file(&fresh);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
            .map_err(io(format!("restrict {}", folder.display())))?;
        options.mode(0o600);
    }
    let mut file = options.open(&fresh).map_err(io(format!("create {}", fresh.display())))?;
    file.write_all(token.as_bytes()).map_err(io(format!("write {}", fresh.display())))?;
    std::fs::rename(&fresh, &path).map_err(io(format!("write {}", path.display())))?;
    Ok((token, path))
}

/// A plain HTTP/1.1 request to the loopback control API, with this run's
/// token.
fn control(port: u16, method: &str, path: &str, body: &str) -> Result<String> {
    let file = token_path(port, TokenKind::Control)?;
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

/// Runs a `deploy` command.
///
/// # Errors
///
/// The project cannot be read, a file cannot be written, or the
/// deployment refused.
pub fn run(here: &Path, command: DeployCommand) -> Result<()> {
    match command {
        DeployCommand::Export { target, port, build } => {
            let project = Project::find(here)?;
            let service = Service {
                name: project.config.app.name.clone(),
                binary: project.config.app.name.clone(),
                version: project.config.app.version.clone(),
                port,
                environment: project
                    .config
                    .resources
                    .keys()
                    .map(|name| format!("RUSTNATIVE_RESOURCE_{}", name.to_uppercase()))
                    .collect(),
                resources: project.config.resources.keys().cloned().collect(),
            };
            let out = project.root.join("deploy");
            std::fs::create_dir_all(&out).map_err(io(format!("create {}", out.display())))?;
            let all = target == "all";
            let mut wrote = false;
            let mut emit = |name: &str, text: String| -> Result<()> {
                let path = out.join(name);
                std::fs::write(&path, text).map_err(io(format!("write {}", path.display())))?;
                println!("deploy: wrote {}", path.display());
                wrote = true;
                Ok(())
            };
            if all || target == "container" {
                emit("Dockerfile", container::dockerfile(&service))?;
            }
            if all || target == "compose" {
                emit("compose.yaml", container::compose(&service))?;
            }
            if all || target == "kubernetes" {
                emit("kubernetes.yaml", container::kubernetes(&service))?;
            }
            if all || target == "systemd" {
                emit(&format!("{}.service", service.name), container::systemd(&service))?;
            }
            if all || target == "sam" {
                let function = serverless::Function {
                    name: service.name.clone(),
                    code: "../target/web/lambda".into(),
                    memory_mb: 128,
                    timeout_s: 10,
                    environment: service.environment.clone(),
                };
                emit("template.yaml", serverless::sam(&function))?;
            }
            if all || target == "spin" {
                let module = serverless::EdgeModule {
                    name: service.name.clone(),
                    source: format!("../target/web/wagi/{}.wasm", service.binary),
                    outbound: Vec::new(),
                    environment: service.environment.clone(),
                };
                emit("spin.toml", serverless::spin(&module))?;
            }
            if !wrote {
                return Err(usage(format!(
                    "{target:?}: expected container, compose, kubernetes, systemd, sam, spin, or all"
                )));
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
                    println!(
                        "deploy: Docker is not installed; the Dockerfile is written, the image is not built"
                    );
                }
            }
            Ok(())
        }
        DeployCommand::Local { action } => match action {
            LocalAction::Start { target, port, control: control_port } => {
                let runtime =
                    tokio::runtime::Runtime::new().map_err(io("start the runtime".into()))?;
                runtime.block_on(async {
                    let (preview, preview_file) = issue_token(control_port, TokenKind::Preview)?;
                    let adapter =
                        rustnative_server::deploy::LocalAdapter::for_target(target.into())
                            .with_preview_token(preview);
                    let proxy = tokio::net::TcpListener::bind(("0.0.0.0", port))
                        .await
                        .map_err(io(format!("listen on {port}")))?;
                    let controller = tokio::net::TcpListener::bind(("127.0.0.1", control_port))
                        .await
                        .map_err(io(format!("listen on {control_port}")))?;
                    let (token, file) = issue_token(control_port, TokenKind::Control)?;
                    println!(
                        "deploy: a {} on port {port}; control on 127.0.0.1:{control_port}, its token in {}",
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
            LocalAction::Promote { name, percent, control: port } => {
                let body = serde_json::json!({ "revision": name, "percent": percent }).to_string();
                println!("{}", control(port, "POST", "/promote", &body)?);
                Ok(())
            }
            LocalAction::Rollback { control: port } => {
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
        /// Where to write the secret key (keep it out of the repository).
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
        #[arg(long, default_value_t = 100)]
        rollout: u8,
        /// How long installations believe the manifest; republish before then.
        #[arg(long, default_value_t = 30)]
        expires_in_days: u64,
        /// The secret key file.
        #[arg(long)]
        key: PathBuf,
    },
}

fn secret(path: &Path) -> Result<[u8; 32]> {
    let text = std::fs::read_to_string(path).map_err(io(format!("read {}", path.display())))?;
    let bytes: Vec<u8> = (0..text.trim().len())
        .step_by(2)
        .filter_map(|at| u8::from_str_radix(text.trim().get(at..at + 2)?, 16).ok())
        .collect();
    bytes.try_into().map_err(|_| usage(format!("{} is not a 32-byte key", path.display())))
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
            let hex = hex(&key);
            std::fs::write(&out, hex).map_err(io(format!("write {}", out.display())))?;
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
                rollout: rollout.min(100),
                payload: rustnative_update::PayloadKind::Application,
                expires: now.saturating_add(expires_in_days.saturating_mul(86_400)),
            };
            let secret = secret(&key)?;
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
