//! The command line itself, and what each command does.

use std::path::PathBuf;

use clap::{CommandFactory as _, FromArgMatches as _, Parser, Subcommand};

use crate::doctor::Report;
use crate::error::{Error, Result};
use crate::files::Edits;
use crate::platform::Platform;
use crate::project::{FrameworkSource, Project, create};
use crate::toolchain::cargo;

/// The version of the framework a generated project depends on when it is
/// not pointed at a checkout.
const FRAMEWORK_VERSION: &str = "0.1";

/// Create, build, run, and diagnose Rust Native applications.
#[derive(Debug, Parser)]
#[command(name = "rustnative", version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// What `rustnative` was asked to do.
/// `rustnative tokens`.
#[derive(Debug, clap::Subcommand)]
pub enum TokensCommand {
    /// Import a W3C Design Tokens file into the style file's `@theme` block.
    Import {
        /// The token file (`tokens.json`).
        file: PathBuf,
        /// The style file to write (default: the project's).
        #[arg(long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        edits: Edits,
    },
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create a new application.
    New {
        /// The project's name: a folder, a Cargo package, an executable.
        name: String,
        /// Where to create it (the current folder by default).
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
        /// Depend on a checkout of the framework rather than on published
        /// versions — what to use while working on the framework itself.
        #[arg(long, value_name = "DIR")]
        framework_path: Option<PathBuf>,
        /// Which syntax the project is written in. There is no default:
        /// neither is the one a developer should prefer (`PLAN.md` 2.9),
        /// and both templates are the same application.
        #[arg(long, value_enum, required_unless_present = "web")]
        syntax: Option<crate::project::Syntax>,
        /// A web application: a page with an interactive island, served by
        /// the application and exportable as static files (the builder
        /// syntax).
        #[arg(long)]
        web: bool,
    },
    /// Generate a binding from an interface description (`.ril`): the C
    /// header, the C# bindings, or the Rust implementation shims.
    Bindgen {
        /// The `.ril` file.
        file: PathBuf,
        /// The language to generate.
        #[arg(long, value_enum)]
        lang: BindgenLanguage,
        /// Where to write it (standard output if omitted).
        #[arg(long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        edits: Edits,
    },
    /// The translator's workflow: extract the messages the code uses, merge
    /// them into every translation, show where one is used, and lint for
    /// untranslated literals (`PLAN.md` Milestone 46).
    I18n {
        /// What to do.
        #[command(subcommand)]
        command: crate::i18n::I18nCommand,
        #[command(flatten)]
        edits: Edits,
    },
    /// Database migrations (`PLAN.md` Milestone 49).
    Db {
        /// What to do.
        #[command(subcommand)]
        command: crate::db::DbCommand,
    },
    /// Deploy the server: infrastructure descriptions, or a local
    /// deployment with revisions, traffic splitting, and rollback
    /// (`PLAN.md` Milestone 50).
    Deploy {
        /// What to do.
        #[command(subcommand)]
        command: crate::deploy::DeployCommand,
    },
    /// Sign desktop updates (`PLAN.md` Milestone 50).
    Update {
        /// What to do.
        #[command(subcommand)]
        command: crate::deploy::UpdateCommand,
    },
    /// Crash reports the application left on this machine (`PLAN.md`
    /// Milestone 51).
    Crash {
        /// What to do.
        #[command(subcommand)]
        command: crate::crash::CrashCommand,
    },
    /// Generate compliance evidence into `target/compliance/`: a software
    /// bill of materials, licenses, privacy and permission manifests,
    /// accessibility results, and requirement traceability (`PLAN.md`
    /// Milestone 51).
    Compliance {
        /// The platform whose crates it lists: what Cargo builds for on
        /// this machine by default.
        platform: Option<Platform>,
    },
    /// Add a capability package, after checking it supports this
    /// project's backends and framework version (`PLAN.md` Milestone 52).
    Add {
        /// A path to the package's crate, or a name from the index.
        package: String,
        /// Another index file.
        #[arg(long, value_name = "FILE")]
        index: Option<PathBuf>,
        #[command(flatten)]
        edits: Edits,
    },
    /// Search the capability-package index.
    Search {
        /// Words in a package's name, description, or contract.
        term: String,
        /// Another index file.
        #[arg(long, value_name = "FILE")]
        index: Option<PathBuf>,
    },
    /// Carry the project across breaking changes with codemods (`PLAN.md`
    /// Milestone 52, `docs/policy/stability.md`).
    Upgrade {
        /// The framework version the project was written for.
        #[arg(long)]
        from: String,
        /// Show what would change without writing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Describe the framework for tools: elements and their builder
    /// methods, utilities, capabilities, events, and services (`PLAN.md`
    /// Milestone 52).
    Describe {
        /// Print the whole description as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Design tokens (`PLAN.md` Milestone 48).
    Tokens {
        /// What to do.
        #[command(subcommand)]
        command: TokensCommand,
    },
    /// Generate a component, a screen, or a service, with its preview and
    /// its test, in the project's syntax (`PLAN.md` Milestone 43).
    Generate {
        /// What to generate.
        #[command(subcommand)]
        what: crate::generate::Generate,
        #[command(flatten)]
        edits: Edits,
    },
    /// Browse the application's previews in the preview catalogue — every
    /// preview across its configurations — or, with `--headless`, run them
    /// as golden tests (`PLAN.md` Milestone 43).
    Preview {
        /// The preview to open first.
        name: Option<String>,
        /// Run the previews as golden tests on the headless backend instead:
        /// all of them.
        #[arg(long, conflicts_with = "name")]
        headless: bool,
    },
    /// Measure the framework's budget scenarios for a target against
    /// `budgets/<target>.toml`, writing `target/budget-report.json`
    /// (`PLAN.md` Milestone 42). Run in the framework's repository.
    Bench {
        /// The target whose budget file to measure against.
        #[arg(long, value_enum, default_value = "windows")]
        target: crate::bench::BenchTarget,
        /// Fail on a measurement over budget, or one the budget file does
        /// not declare.
        #[arg(long)]
        check: bool,
        /// Pin the scenarios to one core: the low-end reference profile.
        /// Only `windows` pins them itself; elsewhere run the command under
        /// `taskset -c 0`.
        #[arg(long)]
        low_end: bool,
        /// This machine has no display that paces frames (a hosted CI
        /// runner): report the display-paced keys, but do not enforce them.
        #[arg(long)]
        unpaced_display: bool,
        /// Also time a clean and an incremental build.
        #[arg(long)]
        build_times: bool,
    },
    /// Run one long-running scenario (`examples/soak-app`) for hours,
    /// sampling its memory, live heap, handles, and threads into a CSV, and
    /// fail when one grows faster than the limit (plan task 1.7). Run in the
    /// framework's repository.
    Soak {
        /// The scenario.
        #[arg(long, value_enum)]
        scenario: crate::soak::Scenario,
        /// How long to run, in hours.
        #[arg(long, default_value_t = 1.0)]
        hours: f64,
        /// The steepest growth that passes: the least-squares slope over the
        /// last 80 % of the samples, in percent of the mean per hour.
        #[arg(long, default_value_t = 5.0)]
        max_slope_pct_per_hour: f64,
        /// Where to write the samples (default `target/soak-<scenario>.csv`).
        #[arg(long)]
        csv: Option<PathBuf>,
        /// A `soak-app` already built (`cargo build --release --locked -p
        /// soak-app`) to run instead of building it here.
        #[arg(long)]
        app: Option<PathBuf>,
        #[command(flatten)]
        edits: Edits,
    },
    /// Inspect a running application: its tree, components and state,
    /// layout and style explanations, trace, tasks, capabilities; the
    /// overlay; recording (`PLAN.md` Milestone 44).
    Inspect {
        /// Where the application is.
        #[command(flatten)]
        target: crate::inspect::Target,
        /// What to ask.
        #[command(subcommand)]
        question: crate::inspect::Question,
    },
    /// Print the builder form a file's markup lowers to — a `.rsx` file, or
    /// the `rsx!` calls in a `.rs` file — or, with `--classes`/`--styles`,
    /// the declarations and typed values a class string or declaration
    /// block lowers to, against the project's `app.css`.
    Expand {
        /// The file.
        #[arg(required_unless_present_any = ["classes", "styles"])]
        file: Option<PathBuf>,
        /// A class string to expand.
        #[arg(long, conflicts_with = "file")]
        classes: Option<String>,
        /// A declaration block to expand.
        #[arg(long, conflicts_with_all = ["file", "classes"])]
        styles: Option<String>,
    },
    /// Format `.rsx` files (Rust and markup together) and the `rsx!` calls
    /// in `.rs` files — every such file in the project if none is named.
    ///
    /// Every comment and the file's line endings are kept; a comment inside
    /// a closing tag (`</Name /* here */>`) moves before it. A file that
    /// cannot be formatted is named and left as it is; the others are
    /// formatted all the same, each replaced whole, and the command fails at
    /// the end.
    Fmt {
        /// The files to format.
        files: Vec<PathBuf>,
        /// Report files that would change, and fail, instead of writing.
        #[arg(long)]
        check: bool,
        #[command(flatten)]
        edits: Edits,
    },
    /// Serve the language server protocol for `.rsx` files, forwarding to
    /// `rust-analyzer` over the lowered files.
    Lsp {
        /// The language server to forward to (a program and its arguments).
        #[arg(long, default_value = "rust-analyzer")]
        server: String,
    },
    /// A stand-in language server the `lsp` tests forward to.
    #[command(hide = true, name = "__echo-lsp")]
    EchoLsp,
    /// Build the application.
    Build {
        /// Which platform to build for.
        platform: Platform,
        /// Build with optimizations.
        #[arg(long)]
        release: bool,
        /// Profile-guided: instrument, run a scripted startup, rebuild with
        /// the profile (needs `rustup component add llvm-tools`).
        #[arg(long, requires = "release", conflicts_with = "cache")]
        pgo: bool,
        /// Build through `sccache`, sharing compiled crates between local
        /// and CI builds (`C64`); without it installed, builds uncached.
        #[arg(long)]
        cache: bool,
        /// For `web`: how it is deployed.
        #[arg(long, value_enum, default_value = "server")]
        mode: crate::web::WebMode,
        /// For `web --mode serverless`: where it runs.
        #[arg(long, value_enum)]
        host: Option<crate::web::WebHost>,
        /// For `android`: the ABIs to build (repeatable; all of
        /// `[android] abis` by default).
        #[arg(long = "abi")]
        abis: Vec<String>,
        /// For `android`: carry the device suite's instrumentation.
        #[arg(long, hide = true)]
        instrumentation: bool,
    },
    /// Serve a build locally as its host would (`rustnative serve static
    /// target/web/client`).
    Serve {
        /// What to serve.
        #[command(subcommand)]
        command: ServeCommand,
    },
    /// Build and run the application.
    Run {
        /// Which platform to run on.
        platform: Platform,
        /// Build with optimizations.
        #[arg(long)]
        release: bool,
        /// For `android`: start it with the inspector attached, for
        /// `rustnative inspect --android`. A release build is not
        /// inspectable; elsewhere set `RUSTNATIVE_INSPECT=1`.
        #[arg(long, conflicts_with = "release")]
        inspect: bool,
    },
    /// Check the application compiles, without building it fully.
    Check {
        /// Which platform to check for.
        #[arg(default_value = "windows")]
        platform: Platform,
    },
    /// Run the application's tests.
    Test {
        /// Run the tests again on every save (`rustnative test --watch`).
        #[arg(long)]
        watch: bool,
        /// Require the browser tests to run: fail, rather than skip, when
        /// no browser is installed.
        #[arg(long)]
        browser: bool,
        /// Arguments passed through to `cargo test`, flags included
        /// (`rustnative test --offline -- --nocapture`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
    /// The development loop: build, run, and on every save either apply a
    /// token-only `app.css` change live or rebuild and restart with the
    /// application's state kept (`PLAN.md` Milestone 43).
    Dev {
        /// Which platform to run on.
        platform: Platform,
        /// Run a desktop or terminal application on another machine, through
        /// its `rustnative dev-agent`: the loopback address its port is forwarded to over SSH.
        #[arg(long)]
        remote: Option<std::net::SocketAddr>,
        /// The environment variable that holds the agent's token.
        #[arg(
            long,
            value_name = "VAR",
            default_value = "RUSTNATIVE_DEV_TOKEN",
            requires = "remote"
        )]
        token_env: String,
        /// Restart once after starting, print how long it took as JSON, and
        /// exit — what the budget harness measures.
        #[arg(long)]
        once: bool,
    },
    /// Receive builds from `rustnative dev --remote` and run them on this
    /// machine. It runs what a holder of the printed token sends, so it
    /// listens on loopback only; reach it over SSH.
    DevAgent {
        /// The loopback address to listen on.
        #[arg(long, default_value = "127.0.0.1:7878")]
        listen: std::net::SocketAddr,
        /// Stop after this many deployments.
        #[arg(long)]
        max_deployments: Option<usize>,
    },
    /// Build the application and package it for distribution.
    Package {
        /// Which platform to package for.
        platform: Platform,
        /// Which package to produce (`web` has one).
        #[arg(long, value_enum, default_value = "all")]
        format: crate::package::Format,
        /// What to sign with: a `.pfx` certificate for the MSIX (`package
        /// windows`), or the name of an identity in the keychain, `Developer
        /// ID Application: …` (`package macos`).
        #[arg(long, value_name = "CERT")]
        sign: Option<PathBuf>,
        /// Have Apple notarize what is signed, with the credentials that
        /// `xcrun notarytool store-credentials <PROFILE>` put into the
        /// keychain (`package macos`).
        #[arg(long, value_name = "PROFILE", requires = "sign")]
        notarize: Option<String>,
        /// Also write a Homebrew formula for an archive published under this
        /// URL, a folder (`package tui` on macOS).
        #[arg(long, value_name = "URL")]
        homebrew: Option<String>,
        /// The environment variable holding the certificate's password.
        #[arg(long, value_name = "VAR", requires = "sign")]
        password_env: Option<String>,
        /// The time stamp server (RFC 3161) `signtool` asks to stamp the
        /// signature, which then outlasts the certificate. Without one no
        /// server is asked.
        #[arg(long, value_name = "URL", requires = "sign")]
        timestamp: Option<String>,
        /// Also write an `.appinstaller` file for an MSIX published under
        /// this URL (a folder URL: the package and the file go there), so
        /// App Installer updates the installed copies.
        #[arg(long, value_name = "URL")]
        appinstaller: Option<String>,
    },
    /// Report what this machine can build.
    Doctor {
        /// Print the findings as JSON.
        #[arg(long, conflicts_with = "install")]
        json: bool,
        /// Install the missing toolchain pieces `rustup` can install
        /// (`PLAN.md` Milestone 43, `C90`).
        #[arg(long)]
        install: bool,
        /// With `--install`, print the commands instead of running them.
        #[arg(long, requires = "install")]
        dry_run: bool,
    },
}

impl Cli {
    /// The command this process was started as. Ends the process, as clap
    /// does, where the line cannot be read or asks for help.
    ///
    /// # Errors
    ///
    /// An option that the named target does not read.
    pub fn read() -> Result<Self> {
        let command = Self::command();
        let matches = command.clone().get_matches();
        crate::options::check(&command, &matches)?;
        Self::from_arg_matches(&matches).map_err(Error::usage)
    }

    /// Runs the command.
    ///
    /// # Errors
    ///
    /// Whatever the command could not do; see [`Error::exit_code`].
    #[allow(clippy::too_many_lines, reason = "one arm per command, each a few lines")]
    pub fn run(self) -> Result<()> {
        let here = std::env::current_dir()
            .map_err(|cause| Error::Io { what: "find the current folder".to_owned(), cause })?;
        if let Command::Package {
            platform: Platform::Windows, format, sign, appinstaller, ..
        } = &self.command
        {
            // An unsigned package would pass for signed. `--password-env`
            // and `--timestamp` do not go without `--sign`.
            for (option, given) in
                [("--sign", sign.is_some()), ("--appinstaller", appinstaller.is_some())]
            {
                if given && !format.wants_msix() {
                    return Err(Error::Usage(format!(
                        "{option} is for the MSIX of `package windows` only: give --format msix or all"
                    )));
                }
            }
        }
        match self.command {
            Command::New { name, path, framework_path, syntax, web } => {
                let parent = path.unwrap_or_else(|| here.clone());
                // A relative checkout path names a folder from here, not from
                // the new project, where Cargo will read it.
                let framework = framework_path.map_or_else(
                    || FrameworkSource::Published(FRAMEWORK_VERSION.to_owned()),
                    |path| {
                        FrameworkSource::Path(if path.is_absolute() {
                            path
                        } else {
                            here.join(path)
                        })
                    },
                );
                if web {
                    if syntax == Some(crate::project::Syntax::Markup) {
                        return Err(Error::Usage(
                            "the web template is written in the builder syntax; leave out --syntax"
                                .into(),
                        ));
                    }
                    let root = crate::project::create_web(&parent, &name, &framework)?;
                    println!("Created {}", root.display());
                    println!("  cd {name}");
                    println!("  rustnative dev web");
                    return Ok(());
                }
                let syntax = syntax.unwrap_or(crate::project::Syntax::Builder);
                let root = create(&parent, &name, &framework, syntax)?;
                println!("Created {}", root.display());
                println!("  cd {name}");
                println!(
                    "  rustnative run {}",
                    if cfg!(target_os = "linux") { "linux" } else { "windows" }
                );
                Ok(())
            }
            Command::Build { platform: Platform::Web, release, mode, host, .. } => {
                crate::web::build(&Project::find(&here)?, mode, host, release).map(|_| ())
            }
            Command::Run { platform: Platform::Web, release, .. } => {
                crate::web::run(&Project::find(&here)?, release)
            }
            Command::Dev { platform: Platform::Web, once, .. } => {
                crate::web::dev(&Project::find(&here)?, once)
            }
            Command::Package { platform: Platform::Web, .. } => {
                crate::web::package(&Project::find(&here)?).map(|_| ())
            }
            Command::Serve { command: ServeCommand::Static { folder, address, requests } } => {
                crate::web::serve_static(&folder, address, requests)
            }
            Command::Serve {
                command: ServeCommand::Lambda { binary, address, memory_mb, timeout, requests },
            } => crate::emulate::lambda::serve(
                &binary,
                address,
                crate::emulate::lambda::LambdaOptions {
                    memory_mb,
                    timeout: std::time::Duration::from_secs(timeout),
                    requests,
                    env: Vec::new(),
                },
            ),
            Command::Serve {
                command:
                    ServeCommand::Wagi {
                        module,
                        address,
                        fuel,
                        route_fuel,
                        memory_mb,
                        response_kb,
                        deadline_ms,
                        actors,
                        env,
                        allow_http,
                        requests,
                    },
            } => {
                let env = env
                    .into_iter()
                    .map(|name| {
                        let found = std::env::var(&name);
                        given(name, found)
                    })
                    .collect::<Result<Vec<_>>>()?;
                crate::emulate::wagi::serve(
                    &module,
                    address,
                    crate::emulate::wagi::WagiOptions {
                        fuel,
                        route_fuel,
                        memory_bytes: memory_mb.saturating_mul(1024 * 1024),
                        response_bytes: response_kb.saturating_mul(1024),
                        deadline: std::time::Duration::from_millis(deadline_ms),
                        actor_prefix: actors,
                        env,
                        allow_http,
                        requests,
                    },
                )
            }
            Command::Build {
                platform: Platform::Android, release, abis, instrumentation, ..
            } => {
                let project = Project::find(&here)?;
                let options = crate::package::android::Options {
                    release,
                    abis,
                    instrumentation,
                    ..Default::default()
                };
                let apk = crate::package::android::build(&project.root, &project.config, &options)?;
                println!("Built {}", apk.display());
                Ok(())
            }
            Command::Run { platform: Platform::Android, release, inspect } => {
                let project = Project::find(&here)?;
                crate::package::android::run(&project.root, &project.config, release, inspect)
            }
            Command::Run { platform: Platform::Macos, release, .. } => {
                own_host(Platform::Macos)?;
                let project = Project::find(&here)?;
                println!("run: {} for macos", project.config.app.display_name);
                crate::package::macos::run(&project.root, &project.config, release)
            }
            Command::Check { platform: Platform::Android } => {
                let project = Project::find(&here)?;
                let toolchain = crate::package::android::toolchain()?;
                cargo::status(
                    cargo::command()
                        .current_dir(&project.root)
                        .args(["check", "--lib", "--target", "aarch64-linux-android"])
                        .envs(toolchain.cargo_environment("aarch64-linux-android")),
                )
            }
            Command::Build { platform, release, pgo, cache, .. } => {
                if pgo {
                    if platform.backend().is_none() {
                        return Err(Error::NoBackend {
                            platform,
                            milestone: platform.planned_milestone(),
                        });
                    }
                    crate::pgo::build(&Project::find(&here)?)
                } else {
                    let cached = cache && sccache_installed();
                    if cache && !cached {
                        println!("build: sccache is not installed; building without the cache");
                    }
                    let wrapper: &[&str] =
                        if cached { &["--config", "build.rustc-wrapper=\"sccache\""] } else { &[] };
                    cargo_for(platform, &here, "build", release, wrapper)
                }
            }
            Command::Run { platform, release, .. } => {
                cargo_for(platform, &here, "run", release, &[])
            }
            Command::Check { platform } => cargo_for(platform, &here, "check", false, &[]),
            Command::Test { watch, browser, arguments } => {
                let project = Project::find(&here)?;
                let env: &[(&str, &str)] =
                    if browser { &[("RUSTNATIVE_BROWSER_REQUIRED", "1")] } else { &[] };
                let mut command = vec!["test".to_owned()];
                command.extend(arguments);
                if watch {
                    return crate::dev::watch_tests(&project, &command, env);
                }
                crate::diagnostics::run_cargo(&project.root, &command, env)
            }
            Command::Dev { platform, remote, token_env, once } => {
                if platform.backend().is_none() {
                    return Err(Error::NoBackend {
                        platform,
                        milestone: platform.planned_milestone(),
                    });
                }
                own_host(platform)?;
                let remote = match remote {
                    None => None,
                    Some(addr) => {
                        crate::net::loopback_only(addr, "--remote")?;
                        Some(crate::dev::Remote { addr, token: crate::net::token_in(&token_env)? })
                    }
                };
                crate::dev::run(&here, remote, platform, once)
            }
            Command::DevAgent { listen, max_deployments } => {
                crate::dev::agent(listen, max_deployments)
            }
            Command::Bindgen { file, lang, out, edits } => {
                let source = std::fs::read_to_string(&file).map_err(|cause| Error::Io {
                    what: format!("read {}", file.display()),
                    cause,
                })?;
                let idl = rustnative_interop::parse_idl(&source)
                    .map_err(|error| Error::Usage(format!("{}:{error}", file.display())))?;
                let text = match lang {
                    BindgenLanguage::C => rustnative_interop::generate::c(&idl),
                    BindgenLanguage::Csharp => rustnative_interop::generate::csharp(&idl),
                    BindgenLanguage::Rust => rustnative_interop::generate::rust(&idl),
                };
                match out {
                    Some(path) => {
                        edits.write(&path, text)?;
                    }
                    None => print!("{text}"),
                }
                Ok(())
            }
            Command::Inspect { target, question } => crate::inspect::run(&target, question),
            Command::Generate { what, edits } => crate::generate::run(&here, &what, edits),
            Command::I18n { command, edits } => crate::i18n::run(&here, &command, edits),
            Command::Db { command } => crate::db::run(&here, &command),
            Command::Add { package, index, edits } => {
                crate::packages::add(&here, &package, index.as_deref(), edits)
            }
            Command::Search { term, index } => {
                crate::packages::search(&here, &term, index.as_deref())
            }
            Command::Upgrade { from, dry_run } => {
                crate::upgrade::run(&Project::find(&here)?.root, &from, dry_run)
            }
            Command::Describe { json } => {
                crate::describe::run(json);
                Ok(())
            }
            Command::Crash { command } => crate::crash::run(&here, &command),
            Command::Compliance { platform } => crate::compliance::run(&here, platform),
            Command::Deploy { command } => crate::deploy::run(&here, command),
            Command::Update { command } => crate::deploy::run_update(&here, command),
            Command::Tokens { command: TokensCommand::Import { file, out, edits } } => {
                crate::tokens::import(&here, &file, out, edits)
            }
            Command::Preview { name, headless } => {
                let project = Project::find(&here)?;
                if headless {
                    let arguments = ["test".to_owned(), "--test".to_owned(), "previews".to_owned()];
                    return crate::diagnostics::run_cargo(&project.root, &arguments, &[]);
                }
                // The application's own `main` shows the catalogue when asked.
                cargo::status(
                    cargo::command()
                        .current_dir(&project.root)
                        .arg("run")
                        .env(rustnative_core::preview::PREVIEW_VARIABLE, name.unwrap_or_default()),
                )
            }
            Command::Bench { target, check, low_end, unpaced_display, build_times } => {
                let options =
                    crate::bench::Options { check, low_end, unpaced_display, build: build_times };
                crate::bench::run(&here, target, options)
            }
            Command::Soak { scenario, hours, max_slope_pct_per_hour, csv, app, edits } => {
                crate::soak::run(
                    &here,
                    &crate::soak::Options { scenario, hours, max_slope_pct_per_hour, csv, app },
                    edits,
                )
            }
            Command::Expand { file, classes, styles } => {
                let text = match (file, classes, styles) {
                    (Some(file), _, _) => crate::markup::expand_file(&file)?,
                    (None, Some(classes), _) => crate::markup::expand_style(&here, &classes, true)?,
                    (None, None, Some(styles)) => {
                        crate::markup::expand_style(&here, &styles, false)?
                    }
                    (None, None, None) => {
                        return Err(Error::Usage(
                            "name a file, `--classes`, or `--styles`".to_owned(),
                        ));
                    }
                };
                print!("{text}");
                Ok(())
            }
            Command::Fmt { files, check, edits } => {
                let files = if files.is_empty() {
                    let project = Project::find(&here)?;
                    crate::markup::project_files(&project.root.join("src"))
                } else {
                    files
                };
                crate::markup::format_files(&files, check, edits)
            }
            Command::Lsp { server } => crate::lsp::serve(&server),
            Command::EchoLsp => crate::lsp::echo_server(),
            Command::Package { platform: Platform::Android, format, .. } => {
                if !format.is_android() {
                    return Err(Error::Usage("Android packages are apk, aab, or all".to_owned()));
                }
                let project = Project::find(&here)?;
                let apk =
                    matches!(format, crate::package::Format::Apk | crate::package::Format::All);
                let aab =
                    matches!(format, crate::package::Format::Aab | crate::package::Format::All);
                for path in
                    crate::package::android::package(&project.root, &project.config, apk, aab)?
                {
                    println!("Packaged {}", path.display());
                }
                Ok(())
            }
            Command::Package { platform: Platform::Linux, format, .. } => {
                if !format.is_linux() {
                    return Err(Error::Usage(
                        "Linux packages are deb, rpm, pacman, tar, appimage, or all".to_owned(),
                    ));
                }
                own_host(Platform::Linux)?;
                let project = Project::find(&here)?;
                for path in crate::package::package_linux(
                    &project.root,
                    &project.config,
                    format,
                    crate::package::AppKind::Desktop,
                )? {
                    println!("Packaged {}", path.display());
                }
                Ok(())
            }
            Command::Package { platform: Platform::Macos, format, sign, notarize, .. } => {
                if !format.is_macos() {
                    return Err(Error::Usage(
                        "macOS packages are app, dmg, pkg, zip, or all".to_owned(),
                    ));
                }
                own_host(Platform::Macos)?;
                let project = Project::find(&here)?;
                let signing = sign.map(|identity| crate::package::macos::Signing {
                    identity: identity.to_string_lossy().into_owned(),
                    notarize,
                });
                let (root, config) = (&project.root, &project.config);
                for path in crate::package::macos::package(root, config, format, signing.as_ref())?
                {
                    println!("Packaged {}", path.display());
                }
                Ok(())
            }
            Command::Package { platform: Platform::Tui, format, homebrew, .. } => {
                // A terminal application is packaged in the host operating
                // system's own formats (`PLAN.md` Milestone 38).
                let project = Project::find(&here)?;
                if homebrew.is_some() && !cfg!(target_os = "macos") {
                    return Err(Error::Usage(
                        "--homebrew describes an archive for macOS, which is made there".to_owned(),
                    ));
                }
                let produced = if cfg!(target_os = "linux") {
                    if !format.is_linux() {
                        return Err(Error::Usage(
                            "terminal packages on Linux are deb, rpm, pacman, tar, appimage, or all".to_owned(),
                        ));
                    }
                    crate::package::package_linux(
                        &project.root,
                        &project.config,
                        format,
                        crate::package::AppKind::Terminal,
                    )?
                } else if cfg!(windows) {
                    if !matches!(format, crate::package::Format::Zip | crate::package::Format::All)
                    {
                        return Err(Error::Usage(
                            "terminal packages on Windows are zip (with SHA256SUMS)".to_owned(),
                        ));
                    }
                    crate::package::package(
                        &project.root,
                        &project.config,
                        crate::package::Format::Zip,
                        None,
                    )?
                    .0
                } else {
                    if !matches!(format, crate::package::Format::Tar | crate::package::Format::All)
                    {
                        return Err(Error::Usage(
                            "terminal packages on macOS are tar, with a formula for --homebrew"
                                .to_owned(),
                        ));
                    }
                    crate::package::macos::package_terminal(
                        &project.root,
                        &project.config,
                        homebrew.as_deref(),
                    )?
                };
                for path in produced {
                    println!("Packaged {}", path.display());
                }
                Ok(())
            }
            Command::Package {
                platform,
                format,
                sign,
                password_env,
                timestamp,
                appinstaller,
                ..
            } => {
                if platform.backend().is_none() {
                    return Err(Error::NoBackend {
                        platform,
                        milestone: platform.planned_milestone(),
                    });
                }
                if !format.is_windows() {
                    return Err(Error::Usage("Windows packages are zip, msix, or all".to_owned()));
                }
                let project = Project::find(&here)?;
                let signing = sign.map(|certificate| crate::package::sign::Signing {
                    certificate,
                    password_env,
                    timestamp,
                });
                let (produced, left) = crate::package::package(
                    &project.root,
                    &project.config,
                    format,
                    signing.as_ref(),
                )?;
                if let Some(base) = appinstaller {
                    let base = base.trim_end_matches('/');
                    let msix = produced
                        .iter()
                        .find(|path| path.extension().is_some_and(|extension| extension == "msix"));
                    let Some(msix) = msix else {
                        return Err(Error::Usage(
                            "--appinstaller needs an MSIX (--format msix or all)".to_owned(),
                        ));
                    };
                    let name = msix
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let file =
                        msix.with_file_name(format!("{}.appinstaller", project.config.app.name));
                    let text = crate::package::msix::appinstaller(
                        &project.config,
                        &format!("{base}/{}.appinstaller", project.config.app.name),
                        &format!("{base}/{name}"),
                    )?;
                    crate::files::write(&file, text)?;
                    println!("Packaged {}", file.display());
                }
                for path in produced {
                    println!("Packaged {}", path.display());
                }
                // Said last, and by how the command ends: a signing key left
                // on a machine is no line among others.
                left.map_or(Ok(()), Err)
            }
            Command::Doctor { json, install, dry_run } => {
                if install {
                    return crate::doctor::install(dry_run);
                }
                let report = Report::gather();
                if json {
                    let text = report.to_json().map_err(|cause| Error::Io {
                        what: "write the report".to_owned(),
                        cause: std::io::Error::other(cause.to_string()),
                    })?;
                    println!("{text}");
                } else {
                    print!("{}", report.to_text());
                }
                // A machine that cannot build is a failure a script should
                // see, not just read about.
                if report.is_healthy() {
                    Ok(())
                } else {
                    Err(Error::Usage(
                        "some toolchains are missing; see the report above".to_owned(),
                    ))
                }
            }
        }
    }
}

/// Runs one Cargo subcommand for `platform`, refusing the platforms that
/// have no backend.
/// Whether `sccache` runs.
fn sccache_installed() -> bool {
    std::process::Command::new("sccache")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn cargo_for(
    platform: Platform,
    here: &std::path::Path,
    subcommand: &str,
    release: bool,
    extra: &[&str],
) -> Result<()> {
    if platform.backend().is_none() {
        return Err(Error::NoBackend { platform, milestone: platform.planned_milestone() });
    }
    own_host(platform)?;
    let project = Project::find(here)?;
    println!("{subcommand}: {} for {platform}", project.config.app.display_name);
    let mut arguments = vec![subcommand.to_owned()];
    if release {
        arguments.push("--release".to_owned());
    }
    arguments.extend(extra.iter().map(|argument| (*argument).to_owned()));
    if platform == Platform::Tui && subcommand == "run" {
        // A binary that is both a GUI and a terminal application starts in
        // the terminal when asked (`rustnative_host::wants_terminal`): by
        // its `--tui` argument, which a release build honours too, where
        // `RUSTNATIVE_TARGET` is a debug-build switch only (L5-F2).
        arguments.extend(["--".to_owned(), "--tui".to_owned()]);
    }
    // Structured diagnostics, so positions in lowered `.rsx` files are
    // reported in the `.rsx` file (see `diagnostics`).
    crate::diagnostics::run_cargo(&project.root, &arguments, &[])
}

/// A Linux application is built on Linux (GTK and its libraries are the
/// host's; on Windows, WSL is a Linux host: `wsl rustnative run linux`), and
/// one for macOS on a Mac, where Apple's SDK and tools are.
fn own_host(platform: Platform) -> Result<()> {
    let message = match platform {
        Platform::Linux if !cfg!(target_os = "linux") => {
            "build for Linux on Linux (from Windows, inside WSL: `wsl rustnative run linux`)"
        }
        Platform::Macos if !cfg!(target_os = "macos") => {
            "build for macOS on a Mac: Apple's SDK and its tools run nowhere else"
        }
        _ => return Ok(()),
    };
    Err(Error::Usage(message.to_owned()))
}

/// `rustnative serve`.
#[derive(Debug, clap::Subcommand)]
pub enum ServeCommand {
    /// A static export, with the headers its `_headers` gives each file.
    Static {
        /// The export's folder.
        #[arg(default_value = "target/web/client")]
        folder: PathBuf,
        /// Where to listen.
        #[arg(long, default_value = "127.0.0.1:8080")]
        address: std::net::SocketAddr,
        /// Stop after this many requests (for tests).
        #[arg(long, hide = true)]
        requests: Option<usize>,
    },
    /// A function binary behind an emulated function runtime (AWS Lambda's
    /// runtime API), each request an API Gateway v2 event.
    Lambda {
        /// The function binary (built with `rustnative build web --mode
        /// serverless --host lambda`).
        binary: PathBuf,
        /// Where to listen.
        #[arg(long, default_value = "127.0.0.1:9000")]
        address: std::net::SocketAddr,
        /// The memory size reported to the function, in megabytes.
        #[arg(long, default_value_t = 128)]
        memory_mb: u64,
        /// How long an invocation may take, in seconds.
        #[arg(long, default_value_t = 10)]
        timeout: u64,
        /// Stop after this many requests (for tests).
        #[arg(long, hide = true)]
        requests: Option<usize>,
    },
    /// A `wasm32-wasip1` module run per request by an emulated edge host
    /// (WAGI), metered in fuel under a memory ceiling.
    Wagi {
        /// The module (built with `rustnative build web --mode serverless
        /// --host wagi`).
        module: PathBuf,
        /// Where to listen.
        #[arg(long, default_value = "127.0.0.1:9100")]
        address: std::net::SocketAddr,
        /// The CPU budget per request, in fuel.
        #[arg(long, default_value_t = 2_000_000_000)]
        fuel: u64,
        /// A route's own budget, `PREFIX=FUEL` (repeatable; the longest
        /// matching prefix wins).
        #[arg(long = "route-fuel", value_name = "PREFIX=FUEL", value_parser = route_fuel)]
        route_fuel: Vec<(String, u64)>,
        /// The memory ceiling, in megabytes.
        #[arg(long, default_value_t = 128)]
        memory_mb: u64,
        /// The largest response, in kilobytes.
        #[arg(long, default_value_t = 6144)]
        response_kb: u64,
        /// How long a request may take, in milliseconds.
        #[arg(long, default_value_t = 30_000)]
        deadline_ms: u64,
        /// Requests under this prefix are for the actor its next segment
        /// names, one at a time per actor.
        #[arg(long)]
        actors: Option<String>,
        /// A variable of this command's environment to give the module, for
        /// its configuration and secrets (repeatable). Only its name: other
        /// programs can read a command line.
        #[arg(long, value_name = "NAME", value_parser = variable_name)]
        env: Vec<String>,
        /// A `host:port` the module may send HTTP requests to (repeatable).
        #[arg(long = "allow-http", value_name = "HOST:PORT")]
        allow_http: Vec<String>,
        /// Stop after this many requests (for tests).
        #[arg(long, hide = true)]
        requests: Option<usize>,
    },
}

/// `PREFIX=FUEL`.
fn route_fuel(text: &str) -> std::result::Result<(String, u64), String> {
    let (prefix, fuel) = text.rsplit_once('=').ok_or("expected PREFIX=FUEL")?;
    if !prefix.starts_with('/') {
        return Err(format!("the prefix {prefix:?} does not start with `/`"));
    }
    let fuel = fuel.parse().map_err(|error| format!("{fuel:?} is not an amount: {error}"))?;
    Ok((prefix.to_owned(), fuel))
}

/// The variable `name` and its value, as `found` in this command's
/// environment. What is wrong with it is said here, because
/// [`std::env::VarError`] prints the value it could not read.
fn given(
    name: String,
    found: std::result::Result<String, std::env::VarError>,
) -> Result<(String, String)> {
    let why = match found {
        Ok(value) => return Ok((name, value)),
        Err(std::env::VarError::NotPresent) => "it is not set",
        Err(std::env::VarError::NotUnicode(_)) => "its value is not Unicode",
    };
    Err(Error::Usage(format!("--env {name} is read from this command's environment: {why}")))
}

/// An environment variable's name, and never its value.
fn variable_name(text: &str) -> std::result::Result<String, String> {
    match text.split_once('=') {
        None if !text.is_empty() => Ok(text.to_owned()),
        None => Err("expected a name".into()),
        Some((name, _)) => {
            Err(format!("set {name} in the environment, and pass `--env {name}` alone"))
        }
    }
}

/// The languages `rustnative bindgen` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BindgenLanguage {
    /// A C header.
    C,
    /// C# P/Invoke bindings.
    Csharp,
    /// The Rust implementation shims.
    Rust,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commands without `--dry-run`, and why each destroys nothing.
    const KEEPS: [(&str, &str); 28] = [
        ("new", "refuses a folder that is there"),
        ("update keygen", "refuses a file that is there"),
        ("update manifest", "prints"),
        ("deploy local start", "runs until it is stopped"),
        ("deploy local add", "a revision is never replaced"),
        ("deploy local status", "prints"),
        ("crash", "prints"),
        ("search", "prints"),
        ("describe", "prints"),
        ("expand", "prints"),
        ("inspect", "asks a running application, or changes its state until it ends"),
        ("compliance", "writes under target/"),
        ("bench", "writes under target/"),
        ("build", "writes under target/"),
        ("package", "writes under target/"),
        ("check", "writes under target/"),
        ("test", "writes under target/"),
        ("preview", "writes under target/"),
        ("run", "writes under target/"),
        ("dev", "writes under target/"),
        ("dev-agent", "runs until it is stopped"),
        ("serve", "runs until it is stopped"),
        ("lsp", "runs until it is stopped"),
        ("__echo-lsp", "runs until it is stopped"),
        ("doctor", "has it, with --install"),
        ("db diff", "writes the next pair, beside the others"),
        ("db squash", "keeps the previous history in migrations.before-squash"),
        ("db grant-admin", "makes the first administrator, and never replaces one"),
    ];

    /// Every command that does something, by its full name, and whether it
    /// takes `--dry-run`.
    fn leaves(command: &clap::Command, name: &str, dry: bool, found: &mut Vec<(String, bool)>) {
        let dry = dry || command.get_arguments().any(|argument| argument.get_id() == "dry_run");
        if command.get_subcommands().next().is_none() {
            found.push((name.to_owned(), dry));
        }
        for inner in command.get_subcommands() {
            leaves(inner, format!("{name} {}", inner.get_name()).trim(), dry, found);
        }
    }

    // L10.10: a new command has the option, or says here why it needs none.
    #[test]
    fn a_command_that_can_replace_something_has_a_dry_run() {
        let mut commands = Vec::new();
        leaves(&Cli::command(), "", false, &mut commands);
        let of = |name: &str, keeper: &str| {
            name.strip_prefix(keeper).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        };
        for (name, dry) in &commands {
            let kept = KEEPS.iter().any(|(keeper, _)| of(name, keeper));
            assert!(*dry || kept, "`{name}` has no --dry-run, and no reason not to");
        }
        for (keeper, _) in KEEPS {
            assert!(commands.iter().any(|(name, _)| of(name, keeper)), "no command `{keeper}`");
        }
        for name in [
            "db migrate",
            "db rollback",
            "deploy export",
            "deploy local promote",
            "deploy local rollback",
            "fmt",
        ] {
            assert!(commands.contains(&(name.to_owned(), true)), "{name}");
        }
    }

    // L10.10: the option is read wherever it is written.
    #[test]
    fn a_dry_run_can_be_asked_for_after_the_inner_command() {
        for line in [
            "rustnative generate --dry-run component Card",
            "rustnative generate component Card --dry-run",
        ] {
            match Cli::try_parse_from(line.split(' ')).unwrap().command {
                Command::Generate { edits, .. } => assert!(edits.dry_run, "{line}"),
                other => panic!("{other:?}"),
            }
        }
        Cli::command().debug_assert();
    }

    // L10-F8: a value that could not be read was printed.
    #[test]
    fn a_variable_that_cannot_be_read_is_not_printed() {
        use std::env::VarError;
        let secret = || Err(VarError::NotUnicode("hunter2".into()));
        let refused = given("TOKEN".to_owned(), secret()).unwrap_err().to_string();
        assert!(refused.contains("TOKEN") && !refused.contains("hunter2"), "{refused}");
        let unset = given("TOKEN".to_owned(), Err(VarError::NotPresent)).unwrap_err().to_string();
        assert!(unset.contains("not set"), "{unset}");
    }
}
