//! `rustnative bench`: the budget harness (`PLAN.md` Milestone 42).
//!
//! It measures the framework's budget scenarios for a target and compares
//! each measurement with `budgets/<target>.toml`:
//!
//! - the scenarios `examples/bench-app` runs, built in release;
//!   (including the markup and style compile steps, against the same parser
//!   and vocabulary the build uses);
//! - the size of an application as it ships (`BenchTarget::shipped`);
//! - with `--build-times`, a clean and an incremental build of
//!   `examples/hello-label`, the development loop's restart on it, and the
//!   first-run target (new project to running application).
//!
//! It writes `target/budget-report.json`. With `--check` it fails on any
//! measurement over its budget, beyond the key's declared noise tolerance,
//! and on any measurement the budget file does not declare, so the file
//! cannot fall behind what is measured. So does a budgeted key that was not
//! measured, unless the file says why it may be missing, and a run that
//! measured nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::toolchain::cargo;

/// The targets with a budget file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BenchTarget {
    /// The Windows backend.
    Windows,
    /// The Linux backend (GTK 4), measured on a Linux host.
    Linux,
    /// The headless reference backend.
    Headless,
    /// The web backend, in headless Edge (`examples/web-bench`).
    Web,
    /// The serverless shapes (`examples/web-notes` as a function and as an
    /// edge module), under the emulators.
    Serverless,
    /// The Android backend, on the attached device (`examples/hello-label`).
    Android,
    /// The terminal backend, on the synthetic terminal (`examples/tui-bench`).
    Tui,
}

impl BenchTarget {
    const fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Headless => "headless",
            Self::Web => "web",
            Self::Serverless => "serverless",
            Self::Android => "android",
            Self::Tui => "tui",
        }
    }

    /// The package whose binary runs this target's scenarios.
    const fn package(self) -> &'static str {
        match self {
            Self::Windows | Self::Linux | Self::Headless => "bench-app",
            Self::Web => "web-bench",
            Self::Serverless => "web-notes",
            Self::Android => "hello-label",
            Self::Tui => "tui-bench",
        }
    }

    /// The package whose size is this target's `artifact_size_kb`: an
    /// application of the shape people ship, not the harness, which grows
    /// with what it measures.
    const fn shipped(self) -> Option<&'static str> {
        match self {
            Self::Windows | Self::Linux => Some("reference-app"),
            Self::Tui => Some("tui-demo"),
            // Measured with their own scenarios, or not an artifact.
            Self::Headless | Self::Web | Self::Serverless | Self::Android => None,
        }
    }

    /// The bench-app scenarios this target runs, with how many times each.
    const fn scenarios(self) -> &'static [(&'static str, usize)] {
        match self {
            Self::Windows | Self::Linux => &[
                ("startup", 5),
                ("interaction", 3),
                ("filter", 3),
                ("animation", 1),
                ("core", 1),
                ("compile", 1),
            ],
            Self::Headless => &[("headless", 3), ("core", 1), ("compile", 1)],
            Self::Web => &[("web", 3)],
            Self::Tui => &[("tui", 3)],
            // Measured in this process, under the emulators; on the device.
            Self::Serverless | Self::Android => &[],
        }
    }
}

/// One budgeted key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// The most it may measure.
    pub max: f64,
    /// The fraction above `max` a measurement may reach before failing: the
    /// declared noise of this measurement on a shared runner.
    #[serde(default)]
    pub tolerance: f64,
    /// Why a run may leave it unmeasured. Without a reason, one that does
    /// fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional: Option<String>,
    /// Whether it times frames a display paces (frame intervals): a
    /// measurement only a machine with a real display can make. A hosted CI
    /// runner's virtual display paces nothing, so there it is reported but
    /// not enforced (`--unpaced-display`).
    #[serde(default)]
    pub display_paced: bool,
}

/// The version of the budget files' format this reads (`budgets/SCHEMA.md`).
const SCHEMA: u32 = 2;

/// A budget file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetFile {
    /// The version of its format.
    pub schema: u32,
    /// The target it is for.
    pub target: String,
    /// Each key's budget.
    pub budget: BTreeMap<String, Budget>,
}

impl BudgetFile {
    /// Reads a budget file's text.
    ///
    /// # Errors
    ///
    /// It is not TOML, is of another version, has a key this does not know,
    /// or makes a measurement optional without saying why.
    pub(crate) fn read(text: &str) -> std::result::Result<Self, String> {
        let table: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
        // Asked first: another version's keys would be reported as mistakes.
        let schema = table.get("schema").and_then(toml::Value::as_integer);
        if schema != Some(i64::from(SCHEMA)) {
            return Err(format!(
                "it needs `schema = {SCHEMA}` (budgets/SCHEMA.md says what changed in it)"
            ));
        }
        let file: Self = table.try_into().map_err(|error| error.to_string())?;
        match file
            .budget
            .iter()
            .find(|(_, budget)| budget.optional.as_deref().is_some_and(|why| why.trim().is_empty()))
        {
            Some((key, _)) => Err(format!("`{key}`: `optional` says why it may be missing")),
            None => Ok(file),
        }
    }
}

/// One key's verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verdict {
    /// What was measured.
    pub measured: f64,
    /// Its budget.
    pub max: f64,
    /// The most it may measure with the tolerance.
    pub limit: f64,
    /// Whether it is within the limit.
    pub within: bool,
    /// Whether it is reported but not enforced: a display-paced key on a
    /// machine whose display paces nothing.
    pub advisory: bool,
}

/// What a bench run found.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    /// The target.
    pub target: String,
    /// Whether the low-end profile was used.
    pub low_end: bool,
    /// Whether the machine was declared to have no display that paces
    /// frames, so display-paced keys were advisory.
    pub unpaced_display: bool,
    /// Each budgeted key's verdict.
    pub verdicts: BTreeMap<String, Verdict>,
    /// Measurements the budget file does not declare.
    pub unbudgeted: Vec<String>,
    /// Budgeted keys that were not measured (and are not optional).
    pub unmeasured: Vec<String>,
    /// Optional keys that were not measured, and why they may be missing.
    pub skipped: BTreeMap<String, String>,
}

impl Report {
    /// Whether something was measured, and everything is within budget and
    /// accounted for.
    #[must_use]
    pub fn passes(&self) -> bool {
        !self.verdicts.is_empty()
            && self.verdicts.values().all(|verdict| verdict.within || verdict.advisory)
            && self.unbudgeted.is_empty()
            && self.unmeasured.is_empty()
    }
}

/// Compares `measured` with `budgets`; with `unpaced_display`, a
/// display-paced key is reported but not enforced.
#[must_use]
pub fn judge(
    budgets: &BudgetFile,
    measured: &BTreeMap<String, f64>,
    low_end: bool,
    unpaced_display: bool,
) -> Report {
    let mut verdicts = BTreeMap::new();
    let mut unbudgeted = Vec::new();
    for (key, value) in measured {
        match budgets.budget.get(key) {
            Some(budget) => {
                let limit = budget.max * (1.0 + budget.tolerance);
                verdicts.insert(
                    key.clone(),
                    Verdict {
                        measured: *value,
                        max: budget.max,
                        limit,
                        within: *value <= limit,
                        advisory: unpaced_display && budget.display_paced,
                    },
                );
            }
            None => unbudgeted.push(key.clone()),
        }
    }
    let mut unmeasured = Vec::new();
    let mut skipped = BTreeMap::new();
    for (key, budget) in budgets.budget.iter().filter(|(key, _)| !measured.contains_key(*key)) {
        match &budget.optional {
            Some(why) => {
                skipped.insert(key.clone(), why.clone());
            }
            None => unmeasured.push(key.clone()),
        }
    }
    Report {
        target: budgets.target.clone(),
        low_end,
        unpaced_display,
        verdicts,
        unbudgeted,
        unmeasured,
        skipped,
    }
}

/// The repository root: the nearest ancestor holding `budgets/`.
pub(crate) fn root(here: &Path) -> Result<PathBuf> {
    here.ancestors().find(|dir| dir.join("budgets").is_dir()).map(Path::to_path_buf).ok_or_else(
        || {
            Error::Usage(format!(
                "no `budgets/` folder above {} — `rustnative bench` measures the framework's own \
             budgets and runs in its repository",
                here.display()
            ))
        },
    )
}

pub(crate) fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    let what = what.into();
    move |cause| Error::Io { what, cause }
}

pub(crate) fn checked(tool: &'static str, mut command: Command) -> Result<std::process::Output> {
    let output = command
        .output()
        .map_err(|cause| crate::toolchain::start_error(tool, cargo::HINT, &command, cause))?;
    if output.status.success() {
        return Ok(output);
    }
    // What the tool said, so the failure is actionable.
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    Err(Error::ToolFailed { tool, code: output.status.code() })
}

/// The median of each key over several runs.
fn medians(runs: &[BTreeMap<String, f64>]) -> BTreeMap<String, f64> {
    let mut keys: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for run in runs {
        for (key, value) in run {
            keys.entry(key.clone()).or_default().push(*value);
        }
    }
    keys.into_iter()
        .map(|(key, mut values)| {
            values.sort_by(f64::total_cmp);
            let middle = values[values.len() / 2];
            (key, middle)
        })
        .collect()
}

fn numbers(value: &Value) -> BTreeMap<String, f64> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_f64()?)))
        .collect()
}

/// A clean and an incremental build of `examples/hello-label`, in its own
/// target folder so nothing else's cache helps.
fn build_times(root: &Path) -> Result<BTreeMap<String, f64>> {
    let target = root.join("target").join("bench-build");
    crate::error::clear_directory(&target)?;
    let build = || {
        let mut command = cargo::command();
        command.current_dir(root).args(["build", "-p", "hello-label", "--target-dir"]).arg(&target);
        let started = Instant::now();
        checked("cargo", command).map(|_| started.elapsed().as_secs_f64())
    };
    let clean = build()?;
    // An edit to the application: its main file is rewritten unchanged,
    // which is what an editor's save does to the timestamp.
    let main = root.join("examples/hello-label/src/main.rs");
    let text = std::fs::read(&main).map_err(io("read hello-label's main.rs"))?;
    crate::files::write(&main, text)?;
    let incremental = build()?;
    Ok(BTreeMap::from([
        ("build_time_clean_s".to_owned(), clean),
        ("build_time_incremental_s".to_owned(), incremental),
        ("dev_loop_restart_ms".to_owned(), dev_loop(root)?),
        ("first_run_s".to_owned(), first_run(root, &target)?),
    ]))
}

/// The development loop's restart: `rustnative dev windows --once` on
/// `examples/hello-label` — a save, the rebuild, the restart, and the
/// state restored (Milestone 43).
fn dev_loop(root: &Path) -> Result<f64> {
    let exe = std::env::current_exe().map_err(io("find rustnative itself"))?;
    let mut command = Command::new(exe);
    command.current_dir(root.join("examples/hello-label")).args(["dev", host_platform(), "--once"]);
    let output = checked("rustnative dev", command)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let restart: crate::dev::Restart = text
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
        .ok_or_else(|| Error::Usage("`rustnative dev --once` reported no restart".into()))?;
    Ok(restart.total_ms)
}

/// The first-run target (Milestone 43): the three documented commands —
/// `rustnative new`, `cd`, `rustnative run windows` — timed from creation
/// to the application interactive. The dependencies are already compiled
/// in `target` (the clean build above), which excludes their first
/// download and build, as the target states.
fn first_run(root: &Path, target: &Path) -> Result<f64> {
    let exe = std::env::current_exe().map_err(io("find rustnative itself"))?;
    // Outside the framework's workspace, as a developer's project is.
    let parent = std::env::temp_dir().join("rustnative-bench-first-run");
    crate::error::clear_directory(&parent)?;
    std::fs::create_dir_all(&parent).map_err(io("create the first-run folder"))?;
    let started = Instant::now();
    let mut new = Command::new(&exe);
    new.current_dir(&parent)
        .args(["new", "first-run", "--syntax", "builder", "--framework-path"])
        .arg(root);
    checked("rustnative new", new)?;
    let mut run = Command::new(&exe);
    run.current_dir(parent.join("first-run"))
        .args(["run", host_platform()])
        .env("CARGO_TARGET_DIR", target)
        .env("RUSTNATIVE_EXIT_AT", "interactive");
    checked("rustnative run", run)?;
    Ok(started.elapsed().as_secs_f64())
}

/// The desktop platform this machine builds for.
const fn host_platform() -> &'static str {
    if cfg!(target_os = "linux") { "linux" } else { "windows" }
}

/// How a run measures and judges.
#[derive(Debug, Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools, reason = "independent command-line switches")]
pub struct Options {
    /// Fail on a measurement over budget or unaccounted for.
    pub check: bool,
    /// Pin the scenarios to one core: the low-end reference profile.
    pub low_end: bool,
    /// No display paces frames here: display-paced keys are advisory.
    pub unpaced_display: bool,
    /// Also time builds, the development loop, and the first run.
    pub build: bool,
}

/// Runs the harness.
pub fn run(here: &Path, target: BenchTarget, options: Options) -> Result<()> {
    let Options { check, low_end, unpaced_display, build } = options;
    if low_end && !(cfg!(windows) && target.package() == "bench-app") {
        // The report says that the figures are one core's.
        let cores = std::thread::available_parallelism().map_or(0, std::num::NonZero::get);
        if cores != 1 {
            return Err(Error::Usage(format!(
                "--low-end: `bench --target {}` does not pin itself to one core here, and this \
                 process may use {cores}: run it under `taskset -c 0`",
                target.name()
            )));
        }
    }
    let root = root(here)?;
    let budget_path = root.join("budgets").join(format!("{}.toml", target.name()));
    let text = std::fs::read_to_string(&budget_path)
        .map_err(io(format!("read {}", budget_path.display())))?;
    let budgets = BudgetFile::read(&text)
        .map_err(|error| Error::Usage(format!("{}: {error}", budget_path.display())))?;

    if target == BenchTarget::Serverless {
        let measured = serverless(&root)?;
        return finish(&root, &budgets, &budget_path, &measured, (low_end, unpaced_display), check);
    }
    if target == BenchTarget::Android {
        let measured = android(&root)?;
        return finish(&root, &budgets, &budget_path, &measured, (low_end, unpaced_display), check);
    }

    println!("bench: building the scenarios (release)");
    let mut command = cargo::command();
    command.current_dir(&root).args(["build", "--release", "-p", target.package()]);
    checked("cargo", command)?;
    let exe = cargo::target_dir(&root)?.join("release").join(format!(
        "{}{}",
        target.package(),
        std::env::consts::EXE_SUFFIX
    ));

    let mut measured = BTreeMap::new();
    for (scenario, runs) in target.scenarios() {
        println!("bench: {scenario} ×{runs}");
        let mut results = Vec::new();
        for _ in 0..*runs {
            let mut command = Command::new(&exe);
            command.args(["--scenario", scenario]);
            if low_end {
                command.arg("--low-end");
            }
            if target == BenchTarget::Linux {
                // A compositor releases a closed client's surfaces (and a
                // virtual GPU its buffers) after the process exits; a launch
                // in that window measures the release, not the application.
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            let output = checked("bench-app", command)?;
            let line = String::from_utf8_lossy(&output.stdout);
            let value: Value = serde_json::from_str(line.trim()).map_err(|error| {
                Error::Usage(format!("bench-app {scenario} printed no measurement: {error}"))
            })?;
            results.push(numbers(&value));
        }
        measured.extend(medians(&results));
    }
    measured.remove("frames");
    if let Some(package) = target.shipped() {
        println!("bench: building {package} as it ships (release, stripped)");
        let mut command = cargo::command();
        // Stripped as it is linked, so its dependencies are the ones built
        // for the scenarios.
        command.current_dir(&root).args(["rustc", "--release", "-p", package, "--bin", package]);
        command.args(["--", "-C", "strip=symbols"]);
        checked("cargo", command)?;
        let exe = cargo::target_dir(&root)?
            .join("release")
            .join(format!("{package}{}", std::env::consts::EXE_SUFFIX));
        measured.insert("artifact_size_kb".to_owned(), kilobytes(&exe)?);
    }
    if build {
        println!("bench: clean and incremental builds");
        measured.extend(build_times(&root)?);
    }

    finish(&root, &budgets, &budget_path, &measured, (low_end, unpaced_display), check)
}

/// The Android budgets, on the attached device: `examples/hello-label`
/// built optimized for the device's ABI (debug-signed, so it installs),
/// launched cold five times — `am start -W`'s total time, and the startup
/// trace the backend logs (`rustnative startup: {…}`) — then its memory
/// (`dumpsys meminfo`'s total PSS) and the APK's size.
fn android(root: &Path) -> Result<BTreeMap<String, f64>> {
    use crate::package::android;
    let project = root.join("examples").join("hello-label");
    let config = crate::config::Config::load(&project)?;
    let toolchain = android::toolchain()?;
    let adb = |arguments: &[&str]| android::adb(&toolchain, arguments);
    let abi = adb(&["shell", "getprop", "ro.product.cpu.abi"])?.trim().to_owned();
    println!("bench: building hello-label for {abi} (optimized)");
    let apk = android::build(
        &project,
        &config,
        &android::Options {
            abis: vec![abi],
            // Optimized, but signed with the debug key so it installs: the
            // release profile's settings on the debug build. Not incremental,
            // for the units it is compiled in then are the release's too. No
            // number of units is named: that alone makes another library.
            cargo_env: &[
                ("CARGO_PROFILE_DEV_OPT_LEVEL", "3"),
                ("CARGO_PROFILE_DEV_DEBUG", "0"),
                ("CARGO_PROFILE_DEV_DEBUG_ASSERTIONS", "false"),
                ("CARGO_PROFILE_DEV_OVERFLOW_CHECKS", "false"),
                ("CARGO_PROFILE_DEV_INCREMENTAL", "false"),
            ],
            ..android::Options::default()
        },
    )?;
    android::install(&toolchain, &apk)?;
    let package = android::application_id(&config, false)?;
    let component = format!("{package}/dev.rustnative.android.RnActivity");
    let mut runs = Vec::new();
    for run in 0..5 {
        println!("bench: cold start {}/5", run + 1);
        adb(&["shell", "am", "force-stop", &package])?;
        std::thread::sleep(std::time::Duration::from_secs(2));
        adb(&["logcat", "-c"])?;
        // `-W` waits for the first draw; a launch that never draws (a crash
        // dialog, an emulator that stalled) must fail the run, not hang it.
        let started = adb(&["shell", "timeout", "60", "am", "start", "-W", "-n", &component])?;
        let total = started
            .lines()
            .find_map(|line| line.trim().strip_prefix("TotalTime:"))
            .and_then(|value| value.trim().parse::<f64>().ok())
            .ok_or_else(|| {
                Error::Usage(format!(
                    "am start -W reported no total time:
{started}"
                ))
            })?;
        let mut measured = BTreeMap::from([("cold_start_ms".to_owned(), total)]);
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let log = adb(&["logcat", "-d", "-s", "RustNative"])?;
            if let Some(json) = log.lines().find_map(|line| {
                line.split_once("rustnative startup: ").map(|(_, json)| json.to_owned())
            }) {
                let value: Value = serde_json::from_str(json.trim())
                    .map_err(|error| Error::Usage(format!("the startup trace: {error}")))?;
                measured.extend(numbers(&value));
                break;
            }
            if Instant::now() > deadline {
                return Err(Error::Usage("hello-label logged no startup trace".to_owned()));
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        runs.push(measured);
    }
    let mut measured = medians(&runs);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let memory = adb(&["shell", "dumpsys", "meminfo", &package])?;
    let pss = memory
        .lines()
        .find_map(|line| {
            let line = line.trim();
            line.strip_prefix("TOTAL PSS:")
                .or_else(|| line.strip_prefix("TOTAL:"))
                .or_else(|| line.strip_prefix("TOTAL"))
        })
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kilobytes| kilobytes.parse::<f64>().ok());
    if let Some(kilobytes) = pss {
        measured.insert("resident_memory_mb".to_owned(), kilobytes / 1024.0);
    }
    measured.insert("artifact_size_kb".to_owned(), packed_kilobytes(&apk)?);
    adb(&["shell", "am", "force-stop", &package])?;
    Ok(measured)
}

/// Judges `measured`, writes the report, and prints the verdicts.
fn finish(
    root: &Path,
    budgets: &BudgetFile,
    budget_path: &Path,
    measured: &BTreeMap<String, f64>,
    (low_end, unpaced_display): (bool, bool),
    check: bool,
) -> Result<()> {
    let report = judge(budgets, measured, low_end, unpaced_display);
    let report_path = root.join("target/budget-report.json");
    std::fs::create_dir_all(root.join("target")).map_err(io("create target"))?;
    crate::files::write(&report_path, serde_json::to_vec_pretty(&report).unwrap_or_default())?;
    for (key, verdict) in &report.verdicts {
        println!(
            "{} {key:<28} {:>10.3}  (budget {}, limit {:.3})",
            match (verdict.within, verdict.advisory) {
                (true, _) => "ok  ",
                (false, true) => "INFO",
                (false, false) => "OVER",
            },
            verdict.measured,
            verdict.max,
            verdict.limit
        );
    }
    if report.unpaced_display {
        println!("bench: --unpaced-display: display-paced keys are reported, not enforced (INFO)");
    }
    for key in &report.unbudgeted {
        println!("NEW  {key:<28} {:>10.3}  (not in {})", measured[key], budget_path.display());
    }
    for key in &report.unmeasured {
        println!("MISS {key:<28} (budgeted, not measured)");
    }
    for (key, why) in &report.skipped {
        println!("skip {key:<28} ({why})");
    }
    println!(
        "bench: {} measured, {} skipped; report in {}",
        measured.len(),
        report.skipped.len(),
        report_path.display()
    );
    if check && !report.passes() {
        return Err(Error::Usage(format!(
            "over budget or unaccounted for (see {})",
            report_path.display()
        )));
    }
    Ok(())
}

/// One `GET path` against `port`: the time to the whole response, and its
/// headers.
fn timed_get(port: u16, path: &str) -> Result<(f64, Vec<(String, String)>)> {
    use std::io::{Read, Write};
    let started = Instant::now();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
        .map_err(io(format!("connect to 127.0.0.1:{port}")))?;
    write!(stream, "GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
        .map_err(io("send a request"))?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).map_err(io("read a response"))?;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    let head = String::from_utf8_lossy(&response).into_owned();
    if !head.starts_with("HTTP/1.1 200") {
        return Err(Error::Usage(format!(
            "bench: GET {path} was not answered: {}",
            head.lines().next().unwrap_or_default()
        )));
    }
    let headers = head
        .split("\r\n\r\n")
        .next()
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Ok((elapsed, headers))
}

/// What an archive's entries take as they are in it (kilobytes): deflated, or
/// whole where they are stored, as an APK's native library is. Gradle's
/// incremental packager leaves gaps in an APK, so its size on disk overstates
/// it. Read from the zip's central directory.
fn packed_kilobytes(path: &Path) -> Result<f64> {
    let bytes = std::fs::read(path).map_err(io(format!("read {}", path.display())))?;
    let malformed = || Error::Usage(format!("{} is not a zip archive", path.display()));
    let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at =
        |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // The end-of-central-directory record: its signature, searched from the end.
    let end = (0..bytes.len().saturating_sub(21))
        .rev()
        .find(|at| u32_at(*at) == Some(0x0605_4b50))
        .ok_or_else(malformed)?;
    let entries = u16_at(end + 10).ok_or_else(malformed)?;
    let mut at =
        usize::try_from(u32_at(end + 16).ok_or_else(malformed)?).map_err(|_| malformed())?;
    let mut total: u64 = 0;
    for _ in 0..entries {
        if u32_at(at) != Some(0x0201_4b50) {
            return Err(malformed());
        }
        total += u64::from(u32_at(at + 20).ok_or_else(malformed)?);
        let name = usize::from(u16_at(at + 28).ok_or_else(malformed)?);
        let extra = usize::from(u16_at(at + 30).ok_or_else(malformed)?);
        let comment = usize::from(u16_at(at + 32).ok_or_else(malformed)?);
        at += 46 + name + extra + comment;
    }
    #[allow(clippy::cast_precision_loss, reason = "kilobytes")]
    Ok(total as f64 / 1024.0)
}

fn kilobytes(path: &Path) -> Result<f64> {
    let size = std::fs::metadata(path).map_err(io(format!("read {}", path.display())))?.len();
    #[allow(clippy::cast_precision_loss, reason = "kilobytes")]
    Ok(size as f64 / 1024.0)
}

/// What a process holds at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Usage {
    /// Its resident set (working set on Windows), in megabytes.
    pub resident_mb: f64,
    /// The largest its resident set has been, in megabytes. No tool of macOS
    /// tells it of another process.
    pub peak_resident_mb: Option<f64>,
    /// Its open handles (Windows) or file descriptors (Linux, macOS).
    pub handles: f64,
    /// Its threads.
    pub threads: f64,
}

/// What process `pid` holds now: `/proc/<pid>` on Linux, `ps` and `lsof` on
/// macOS, `Get-Process` on Windows. `None` once it has exited, when it cannot
/// be read, or elsewhere.
pub(crate) fn usage(pid: u32) -> Option<Usage> {
    if cfg!(target_os = "linux") {
        return usage_linux(&Path::new("/proc").join(pid.to_string()));
    }
    if cfg!(target_os = "macos") {
        return usage_macos(pid);
    }
    if !cfg!(windows) {
        return None;
    }
    // One line, always: a process that is gone answers `gone`, so the
    // reader never waits for output that will not come.
    let line = powershell_line(&format!(
        "try {{ $p = Get-Process -Id {pid} -ErrorAction Stop; \
         \"$($p.WorkingSet64) $($p.PeakWorkingSet64) $($p.HandleCount) $($p.Threads.Count)\" }} \
         catch {{ 'gone' }}"
    ))?;
    let numbers: Vec<f64> =
        line.split_whitespace().map(str::parse).collect::<std::result::Result<_, _>>().ok()?;
    let [resident, peak, handles, threads] = numbers[..] else { return None };
    let megabytes = 1024.0 * 1024.0;
    Some(Usage {
        resident_mb: resident / megabytes,
        peak_resident_mb: Some(peak / megabytes),
        handles,
        threads,
    })
}

/// How long [`powershell_line`] waits for an answer before it gives the
/// shell up as wedged.
const SHELL_ANSWER: std::time::Duration = std::time::Duration::from_secs(30);

/// Runs one single-line PowerShell `command` that prints exactly one line,
/// and returns that line. One PowerShell, reading commands from its
/// standard input, serves every call: starting one per sample costs a
/// second or more on a loaded machine. A thread reads its answers, so one
/// that does not come within [`SHELL_ANSWER`] is `None`; a shell that died,
/// or did not answer in time, is killed and the next call starts another.
/// It exits with this process (its input closes).
fn powershell_line(command: &str) -> Option<String> {
    use std::io::{BufRead, Write};
    struct Shell {
        child: std::process::Child,
        input: std::process::ChildStdin,
        answers: std::sync::mpsc::Receiver<String>,
    }
    static SHELL: std::sync::Mutex<Option<Shell>> = std::sync::Mutex::new(None);
    let mut shell = SHELL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if shell.is_none() {
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let (input, output) = (child.stdin.take()?, child.stdout.take()?);
        let (send, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(output).lines().map_while(std::io::Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        *shell = Some(Shell { child, input, answers });
    }
    let running = shell.as_mut()?;
    // A late answer to a call that timed out is not this call's.
    while running.answers.try_recv().is_ok() {}
    let answer = writeln!(running.input, "{command}")
        .and_then(|()| running.input.flush())
        .ok()
        .and_then(|()| running.answers.recv_timeout(SHELL_ANSWER).ok());
    if answer.is_none()
        && let Some(mut dead) = shell.take()
    {
        // Killing a shell that already exited fails; either way it is gone.
        if dead.child.kill().is_ok() {
            drop(dead.child.wait());
        }
    }
    answer
}

/// A Linux process's usage from its `/proc` directory: `VmRSS`, `VmHWM`,
/// and `Threads` from `status`, and the entries of `fd`.
fn usage_linux(process: &Path) -> Option<Usage> {
    let status = status_linux(process)?;
    let descriptors = std::fs::read_dir(process.join("fd")).ok()?.count();
    let handles = f64::from(u32::try_from(descriptors).unwrap_or(u32::MAX));
    Some(Usage {
        resident_mb: status_field(&status, "VmRSS:")? / 1024.0,
        peak_resident_mb: Some(status_field(&status, "VmHWM:")? / 1024.0),
        handles,
        threads: status_field(&status, "Threads:")?,
    })
}

/// The `status` of a Linux process's `/proc` directory. The name in it is cut
/// as in [`comm`], so it may not be UTF-8.
fn status_linux(process: &Path) -> Option<String> {
    let status = std::fs::read(process.join("status")).ok()?;
    Some(String::from_utf8_lossy(&status).into_owned())
}

/// `pid` as macOS' own tools tell it.
fn usage_macos(pid: u32) -> Option<Usage> {
    let pid = pid.to_string();
    let told = |program: &str, arguments: &[&str]| {
        let output = Command::new(program).args(arguments).args(["-p", &pid]).output().ok()?;
        // Each fails for a process that is gone, `lsof` also for one that
        // has ended and is not yet waited for.
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let kilobytes: f64 = told("/bin/ps", &["-o", "rss="])?.trim().parse().ok()?;
    // A line for each thread, under a line of titles. `-c`: the program's
    // arguments, which may have lines of their own, are left out.
    let threads = told("/bin/ps", &["-M", "-c"])?.lines().skip(1).count();
    // A line `f<number>` for each descriptor, and one for the process.
    let descriptors = told("/usr/sbin/lsof", &["-nP", "-a", "-d", "0-1048575", "-Ff"])?;
    let descriptors = descriptors.lines().filter(|line| line.starts_with('f')).count();
    Some(Usage {
        resident_mb: kilobytes / 1024.0,
        peak_resident_mb: None,
        handles: f64::from(u32::try_from(descriptors).ok()?),
        threads: f64::from(u32::try_from(threads).ok()?),
    })
}

/// The number after `key` in a `/proc/<pid>/status` (kilobytes for the
/// `Vm*` fields).
fn status_field(status: &str, key: &str) -> Option<f64> {
    let value = status.lines().find_map(|line| line.strip_prefix(key))?;
    value.trim().trim_end_matches("kB").trim().parse().ok()
}

/// The largest the running process named `name` has been, in megabytes:
/// its peak working set on Windows, its peak resident set (`VmHWM`) on
/// Linux. `None` elsewhere, or when no such process is running.
fn peak_memory_mb(name: &str) -> Option<f64> {
    if cfg!(target_os = "linux") {
        return peak_resident_linux(name);
    }
    if !cfg!(windows) {
        return None;
    }
    let output = Command::new("powershell")
        .args(["-NoProfile", "-Command"])
        .arg(format!(
            "(Get-Process -Name '{name}' | Measure-Object PeakWorkingSet64 -Maximum).Maximum"
        ))
        .output()
        .ok()?;
    let bytes: f64 = String::from_utf8_lossy(&output.stdout).trim().parse().ok()?;
    Some(bytes / (1024.0 * 1024.0))
}

/// What Linux keeps of the name of a process: its first 15 bytes, though they
/// may end inside a character.
fn comm(name: &str) -> &[u8] {
    &name.as_bytes()[..name.len().min(15)]
}

/// The largest `VmHWM` among running processes named `name`.
fn peak_resident_linux(name: &str) -> Option<f64> {
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter(|entry| {
            std::fs::read(entry.path().join("comm"))
                .is_ok_and(|found| found.strip_suffix(b"\n") == Some(comm(name)))
        })
        .filter_map(|entry| {
            let status = status_linux(&entry.path())?;
            Some(status_field(&status, "VmHWM:")? / 1024.0)
        })
        .reduce(f64::max)
}

/// The serverless budgets' measurements (`W-SL-1`, `W-ED-2`): the notes
/// application's sign-in page, as a function under the Lambda emulator and
/// as an edge module under the WAGI emulator, from a cold start and warm.
fn serverless(root: &Path) -> Result<BTreeMap<String, f64>> {
    if cfg!(debug_assertions) {
        eprintln!(
            "bench: this `rustnative` is a debug build; the edge interpreter's timings will be slow"
        );
    }
    println!("bench: building the function and the edge module (release)");
    let mut function = cargo::command();
    function.current_dir(root).args([
        "build",
        "--release",
        "-p",
        "web-notes",
        "--bin",
        "web-notes-lambda",
    ]);
    checked("cargo", function)?;
    let mut module = cargo::command();
    module.current_dir(root).args([
        "build",
        "--release",
        "-p",
        "web-notes",
        "--bin",
        "web-notes-edge",
        "--target",
        "wasm32-wasip1",
        "--no-default-features",
    ]);
    checked("cargo", module)?;
    let target = cargo::target_dir(root)?;
    let binary =
        target.join("release").join(format!("web-notes-lambda{}", std::env::consts::EXE_SUFFIX));
    let module_path = target.join("wasm32-wasip1/release/web-notes-edge.wasm");
    let mut measured = BTreeMap::from([
        ("lambda_artifact_kb".to_owned(), kilobytes(&binary)?),
        ("edge_artifact_kb".to_owned(), kilobytes(&module_path)?),
    ]);
    let median = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    };

    // The function: the first request starts the process (a cold start).
    println!("bench: the function, cold and warm");
    let repeats = 5;
    // A release build does not start without its session key; nothing here
    // signs in, so a fixed one does.
    let key = ("NOTES_SECRET_KEY".to_owned(), "5a".repeat(32));
    let serve = |requests: usize| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(io("bind a port"))?;
        let port = listener.local_addr().map_err(io("read the port"))?.port();
        let (binary, env) = (binary.clone(), vec![key.clone()]);
        let emulator = std::thread::spawn(move || {
            let options = crate::emulate::lambda::LambdaOptions {
                requests: Some(requests),
                env,
                ..crate::emulate::lambda::LambdaOptions::default()
            };
            crate::emulate::lambda::serve_on(&listener, &binary, options)
        });
        Ok::<_, Error>((port, emulator))
    };
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the worker's panic, if any, was already reported by the panic hook"
    )]
    let ended = |emulator: std::thread::JoinHandle<Result<()>>| {
        let _ = emulator.join();
    };
    // The first start of a file that was just linked is not the function's to
    // answer for: on Windows it took 1.6 to 9.7 s, however long the file had
    // lain there, and the starts after it 14 to 37 ms. The system looks a new
    // file through then, it seems. So one start goes before those that are
    // measured.
    let (port, emulator) = serve(1)?;
    timed_get(port, "/")?;
    ended(emulator);
    // The cold request, the warm ones, and one that closes it after the
    // memory is read.
    let (port, emulator) = serve(2 + repeats)?;
    measured.insert("lambda_cold_start_ms".to_owned(), timed_get(port, "/")?.0);
    let mut warm = Vec::new();
    for _ in 0..repeats {
        warm.push(timed_get(port, "/")?.0);
    }
    if let Some(memory) = peak_memory_mb("web-notes-lambda") {
        measured.insert("lambda_memory_mb".to_owned(), memory);
    }
    timed_get(port, "/")?;
    measured.insert("lambda_warm_ms".to_owned(), median(warm));
    ended(emulator);

    // The edge module: compiled once per host, instantiated per request.
    println!("bench: the edge module, cold and warm");
    let started = Instant::now();
    let host = crate::emulate::wagi::Host::new(
        &module_path,
        crate::emulate::wagi::WagiOptions {
            env: vec![key],
            ..crate::emulate::wagi::WagiOptions::default()
        },
    )?;
    let request = crate::emulate::HttpRequest {
        method: "GET".into(),
        target: "/".into(),
        ..crate::emulate::HttpRequest::default()
    };
    let first = host.answer(&request, None);
    measured.insert("edge_cold_start_ms".to_owned(), started.elapsed().as_secs_f64() * 1000.0);
    let header = |outcome: &crate::emulate::wagi::Outcome, name: &str| {
        outcome
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.parse::<f64>().ok())
            .unwrap_or(f64::MAX)
    };
    if first.status != 200 {
        return Err(Error::Usage(format!("bench: the edge module answered {}", first.status)));
    }
    measured.insert("edge_memory_mb".to_owned(), header(&first, "x-rn-memory") / (1024.0 * 1024.0));
    let mut warm = Vec::new();
    let mut last = first;
    for _ in 0..5 {
        let started = Instant::now();
        last = host.answer(&request, None);
        warm.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    measured.insert("edge_warm_ms".to_owned(), median(warm));
    // A route's CPU budget, in millions of fuel units: the sign-in page,
    // warm (the first request also pays to compile what it calls).
    measured.insert("edge_fuel_sign_in_mfuel".to_owned(), header(&last, "x-rn-fuel") / 1_000_000.0);
    Ok(measured)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 9.1.1: the name was cut after 15 characters, and the kernel cuts it after
    // 15 bytes.
    #[test]
    fn a_process_is_known_by_the_bytes_the_kernel_keeps_of_its_name() {
        assert_eq!(comm("web-notes-lambda"), b"web-notes-lambd");
        assert_eq!(comm("sleep"), b"sleep");
        assert_eq!(comm("fourteen-bytesé"), b"fourteen-bytes\xC3", "inside the character");
    }

    // Its name, cut inside a character, is in its `status` too.
    #[test]
    fn a_process_whose_name_ends_inside_a_character_has_a_usage_on_linux() {
        let process =
            std::env::temp_dir().join(format!("rustnative-bench-status-{}", std::process::id()));
        std::fs::create_dir_all(process.join("fd")).unwrap();
        std::fs::write(process.join("fd/0"), "").unwrap();
        let status =
            b"Name:\tfourteen-bytes\xC3\nVmHWM:\t 4096 kB\nVmRSS:\t 2048 kB\nThreads:\t3\n";
        std::fs::write(process.join("status"), status).unwrap();
        let usage = usage_linux(&process);
        std::fs::remove_dir_all(&process).unwrap();
        let usage = usage.unwrap();
        assert_eq!((usage.resident_mb, usage.peak_resident_mb), (2.0, Some(4.0)));
        assert_eq!((usage.handles, usage.threads), (1.0, 3.0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_process_s_peak_memory_is_read_on_linux() {
        use std::os::unix::process::CommandExt;
        // Its name is longer than what the kernel keeps, which ends inside `é`.
        let name = format!("peak-{:09}é-of-a-process", std::process::id() % 1_000_000_000);
        let link = std::env::temp_dir().join(&name);
        // The shell, which ends with the pipe: `sleep` is one program with other
        // tools on some systems, and looks for its own name in this one.
        std::os::unix::fs::symlink("/bin/sh", &link).unwrap();
        let mut waiting = Command::new(&link);
        waiting.arg0("sh").args(["-c", "read line"]).stdin(std::process::Stdio::piped());
        let mut running = waiting.spawn().unwrap();
        let peak = peak_resident_linux(&name);
        running.kill().unwrap();
        running.wait().unwrap();
        std::fs::remove_file(&link).unwrap();
        assert!(peak.unwrap() > 0.0, "{peak:?}");
        assert_eq!(peak_resident_linux("no-such-process-anywhere"), None);
    }

    // Task 9.1 step 1, shared with the soak harness: this process's own
    // resident set, peak, descriptors, and threads, read by pid.
    #[test]
    fn a_process_s_usage_is_read_by_its_id() {
        if !cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            return;
        }
        let usage = usage(std::process::id()).unwrap();
        assert!(usage.resident_mb > 0.0, "{usage:?}");
        let peak = usage.peak_resident_mb;
        assert_eq!(peak.is_none(), cfg!(target_os = "macos"), "{usage:?}");
        assert!(peak.is_none_or(|peak| peak >= usage.resident_mb), "{usage:?}");
        assert!(usage.handles >= 3.0, "standard input, output, and error at least: {usage:?}");
        assert!(usage.threads >= 1.0, "{usage:?}");
        assert_eq!(super::usage(u32::MAX), None, "no such process");
    }

    // What the soak judges: memory, descriptors and threads that a process
    // took are seen.
    #[cfg(target_os = "macos")]
    #[test]
    fn what_a_process_takes_is_seen_in_its_usage_on_macos() {
        // In a process of its own: the other tests of this one end threads
        // and close files meanwhile.
        const ALONE: &str = "RUSTNATIVE_TEST_ALONE";
        if std::env::var_os(ALONE).is_none() {
            let name = "bench::tests::what_a_process_takes_is_seen_in_its_usage_on_macos";
            let mut alone = Command::new(std::env::current_exe().unwrap());
            let alone = alone.args(["--exact", name]).env(ALONE, "1").output().unwrap();
            let said = String::from_utf8_lossy(&alone.stdout);
            assert!(alone.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let of_this = || usage(std::process::id()).unwrap();
        let before = of_this();
        let memory = std::hint::black_box(vec![1u8; 64 << 20]);
        let files: Vec<_> = (0..100).map(|_| std::fs::File::open("/dev/null").unwrap()).collect();
        let all = std::sync::Arc::new(std::sync::Barrier::new(21));
        let threads = [(); 20].map(|()| {
            let all = all.clone();
            std::thread::spawn(move || all.wait())
        });
        let after = of_this();
        all.wait();
        drop((files, memory));
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(after.resident_mb > before.resident_mb + 32.0, "{before:?} {after:?}");
        assert!(after.handles > before.handles + 80.0, "{before:?} {after:?}");
        assert!(after.threads > before.threads + 10.0, "{before:?} {after:?}");

        // One that has ended uses nothing, which is not a low reading.
        let mut ended = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let running = usage(ended.id());
        ended.kill().unwrap();
        let gone = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            usage(ended.id()).is_none()
        });
        ended.wait().unwrap();
        assert!(running.is_some());
        assert!(gone, "an ended process still has a usage");
    }

    #[test]
    fn the_web_budget_fails_an_inflated_route() {
        let text = include_str!("../../../budgets/web.toml");
        let budgets = BudgetFile::read(text).unwrap();
        let measured = |route: f64, growth: f64| {
            BTreeMap::from([
                ("route_script_kb".to_owned(), route),
                ("runtime_js_kb".to_owned(), 130.0),
                ("runtime_live_js_kb".to_owned(), 14.0),
                ("runtime_wasm_js_kb".to_owned(), 7.0),
                ("runtime_all_js_kb".to_owned(), 151.0),
                ("unrelated_routes_script_growth_kb".to_owned(), growth),
                ("startup_ms".to_owned(), 1800.0),
                ("lcp_ms".to_owned(), 900.0),
                ("cls".to_owned(), 0.0),
                ("inp_ms".to_owned(), 30.0),
                ("js_heap_mb".to_owned(), 0.8),
            ])
        };
        assert!(judge(&budgets, &measured(122.7, 0.0), false, false).passes());
        // A module inflated past the route's budget fails the build.
        assert!(!judge(&budgets, &measured(200.0, 0.0), false, false).passes());
        // So does a route that grows because others were added.
        assert!(!judge(&budgets, &measured(122.7, 0.5), false, false).passes());
    }

    #[test]
    fn the_serverless_budget_fails_a_route_over_its_fuel() {
        let text = include_str!("../../../budgets/serverless.toml");
        let budgets = BudgetFile::read(text).unwrap();
        let measured = |fuel: f64| {
            let mut measured: BTreeMap<String, f64> =
                budgets.budget.iter().map(|(key, budget)| (key.clone(), budget.max)).collect();
            measured.insert("edge_fuel_sign_in_mfuel".to_owned(), fuel);
            measured
        };
        assert!(judge(&budgets, &measured(2.2), false, false).passes());
        // With the smaller of the two causes back: the browser runtime's name
        // worked out for every page.
        assert!(!judge(&budgets, &measured(2.2 + 8.4), false, false).passes());
    }

    fn budgets() -> BudgetFile {
        BudgetFile::read(
            r#"
            schema = 2
            target = "test"
            [budget]
            cold_start_ms = { max = 100, tolerance = 0.2 }
            build_time_clean_s = { max = 60, optional = "only with --build-times" }
            layout_us_1k_nodes = { max = 500 }
            "#,
        )
        .unwrap()
    }

    #[test]
    fn a_regression_beyond_the_tolerance_fails_and_within_it_passes() {
        let measured = |cold: f64| {
            BTreeMap::from([
                ("cold_start_ms".to_owned(), cold),
                ("layout_us_1k_nodes".to_owned(), 400.0),
            ])
        };
        assert!(judge(&budgets(), &measured(119.0), false, false).passes());
        let over = judge(&budgets(), &measured(121.0), false, false);
        assert!(!over.passes());
        assert!(!over.verdicts["cold_start_ms"].within);
    }

    #[test]
    fn a_display_paced_key_is_advisory_only_without_a_pacing_display() {
        let budgets = BudgetFile::read(
            r#"
            schema = 2
            target = "test"
            [budget]
            frame_time_p50_ms = { max = 17.5, display_paced = true }
            cold_start_ms = { max = 100 }
            "#,
        )
        .unwrap();
        let measured = |frame: f64, cold: f64| {
            BTreeMap::from([
                ("frame_time_p50_ms".to_owned(), frame),
                ("cold_start_ms".to_owned(), cold),
            ])
        };
        // On a machine with a real display, a slow frame fails.
        assert!(!judge(&budgets, &measured(65.0, 50.0), false, false).passes());
        // Without one it is reported, not enforced...
        let unpaced = judge(&budgets, &measured(65.0, 50.0), false, true);
        assert!(unpaced.passes());
        assert!(unpaced.verdicts["frame_time_p50_ms"].advisory);
        assert!(!unpaced.verdicts["frame_time_p50_ms"].within);
        // ...and every other key still is.
        assert!(!judge(&budgets, &measured(65.0, 500.0), false, true).passes());
    }

    #[test]
    fn unbudgeted_and_unmeasured_keys_fail() {
        let measured = BTreeMap::from([
            ("cold_start_ms".to_owned(), 50.0),
            ("layout_us_1k_nodes".to_owned(), 1.0),
            ("new_metric".to_owned(), 1.0),
        ]);
        assert_eq!(judge(&budgets(), &measured, false, false).unbudgeted, ["new_metric"]);
        let missing = BTreeMap::from([("cold_start_ms".to_owned(), 50.0)]);
        // The optional build time is not required; the layout key is.
        assert_eq!(judge(&budgets(), &missing, false, false).unmeasured, ["layout_us_1k_nodes"]);
    }

    // Task 9.1, L10.15
    #[test]
    fn a_key_goes_unmeasured_only_for_a_stated_reason_and_never_every_key() {
        let file = |key: &str| {
            BudgetFile::read(&format!(
                "schema = 2\ntarget = \"t\"\n[budget]\na = {{ max = 1{key} }}\n"
            ))
        };
        let skipping = file(", optional = \"no display here\"").unwrap();
        let report = judge(&skipping, &BTreeMap::new(), false, false);
        assert_eq!(report.skipped["a"], "no display here");
        assert_eq!(report.unmeasured, Vec::<String>::new());
        assert!(!report.passes(), "nothing was measured");
        for refused in [", optional = true", ", optional = \" \"", ", tolerence = 0.1"] {
            assert!(file(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_budget_file_of_another_version_is_refused_by_its_version() {
        for text in [
            "target = \"t\"\n[budget]\na = { max = 1, optional = true }\n",
            "schema = 3\ntarget = \"t\"\n[other]\n",
        ] {
            let refused = BudgetFile::read(text).unwrap_err();
            assert!(refused.contains("schema = 2"), "{refused}");
        }
    }

    #[test]
    fn every_budget_file_reads_and_names_its_target() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../budgets");
        let mut read = 0;
        for path in crate::files::with_extension(&folder, "toml").unwrap() {
            let file = BudgetFile::read(&std::fs::read_to_string(&path).unwrap())
                .unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            assert_eq!(path.file_stem().unwrap(), file.target.as_str());
            read += 1;
        }
        assert!(read >= 8, "{read}");
    }

    // Second pass, T2: the build times of Linux had limits that nobody
    // measured.
    #[test]
    fn every_limit_is_measured_in_ci_or_its_file_says_that_it_is_not() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        let ci = read(".github/workflows/ci.yml");
        let schema = read("budgets/SCHEMA.md");
        for target in <BenchTarget as clap::ValueEnum>::value_variants() {
            let name = target.name();
            let text = read(&format!("budgets/{name}.toml"));
            let budgets = BudgetFile::read(&text).unwrap().budget;
            let asked = format!("bench --target {name} ");
            let job = ci
                .lines()
                .find(|line| line.contains(&asked) && line.contains(" --check"))
                .unwrap_or_else(|| panic!("no job checks budgets/{name}.toml"));
            for (key, budget) in &budgets {
                if let Some(why) = &budget.optional {
                    let option = why.strip_prefix("only with ").unwrap_or_else(|| {
                        panic!("{name}, {key}: \"{why}\" names no option of `bench`")
                    });
                    assert!(job.contains(option), "{name}, {key}: CI's job is without {option}");
                }
                let held = !(budget.display_paced && job.contains("--unpaced-display"));
                assert!(
                    held || (text.contains("# Not measured in CI")
                        && schema.contains(&format!("`{key}`"))),
                    "{name}, {key}: no job holds it, and nothing says so"
                );
            }
        }
        // Not a target of `bench`: each key is read by name where it is held.
        let holders = [
            "tools/gate/instructions.py",
            "crates/rustnative-core/src/reconcile/diff.rs",
            "crates/rustnative-core/src/reconcile/incremental.rs",
            "crates/rustnative-core/tests/property_tests.rs",
            "crates/rustnative-core/tests/view_memory.rs",
            "crates/rustnative-markup/tests/expansion_cost.rs",
            "crates/rustnative-observe/tests/tracing_off.rs",
        ]
        .map(read);
        for key in BudgetFile::read(&read("budgets/core.toml")).unwrap().budget.keys() {
            let quoted = format!("\"{key}\"");
            assert!(holders.iter().any(|text| text.contains(&quoted)), "nobody reads {key}");
        }
    }
}
