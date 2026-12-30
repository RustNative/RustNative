//! `rustnative soak`: the soak harness (plan task 1.7).
//!
//! It builds `examples/soak-app` (or runs the one `--app` names), waits for
//! the scenario's first finished round, runs it for `--hours` from there,
//! and samples the process every 10 seconds (more often in a run too short
//! for that): its resident set and peak (none on macOS), its handles (file
//! descriptors on Linux and macOS), its threads — read by
//! [`crate::bench::usage`], the sampler `rustnative bench` uses — and the
//! live heap bytes and finished rounds the scenario prints from its
//! counting allocator. Every sample is a row of a CSV
//! (`target/soak-<scenario>.csv` unless `--csv` says otherwise).
//!
//! The verdict is a slope per measure: the least-squares fit over the last
//! 80 % of the samples (the first 20 % are warm-up), as a percentage of the
//! measure's mean per hour. A slope over `--max-slope-pct-per-hour`
//! (for threads, only when their floor rose too — see [`floor_rise`]: the
//! system's pool workers come and go, a leaked thread stays), a scenario
//! that exits, never finishes a first round, or finishes none for a while
//! anywhere in the run (see [`stall`]), or a process that cannot be read
//! [`MISSES`] times in a row, fails the run (exit 1). A sample that cannot
//! be read is skipped.

use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::bench::{Usage, checked, io, root, usage};
use crate::error::{Error, Result};
use crate::files::Edits;
use crate::toolchain::cargo;

/// The scenarios `examples/soak-app` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Scenario {
    /// The notes server (`examples/server-demo`) under a fixed request mix.
    Server,
    /// Live sessions opened and closed at 10 a second.
    Live,
    /// Three replicas syncing random writes through one server.
    Sync,
    /// The order workflow, run to completion again and again.
    Durable,
    /// The to-do list (`examples/tui-demo`) on the synthetic terminal.
    Tui,
    /// The reference screen mounted and unmounted on the headless backend.
    Headless,
    /// A headless screen whose every frame has new ids and colours.
    HeadlessChurn,
    /// The same screen on the synthetic terminal.
    TuiChurn,
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Live => "live",
            Self::Sync => "sync",
            Self::Durable => "durable",
            Self::Tui => "tui",
            Self::Headless => "headless",
            Self::HeadlessChurn => "headless-churn",
            Self::TuiChurn => "tui-churn",
        }
    }
}

/// What a run does.
#[derive(Debug, Clone)]
pub struct Options {
    /// The scenario.
    pub scenario: Scenario,
    /// How long, in hours.
    pub hours: f64,
    /// The steepest slope that passes, in percent of the mean per hour.
    pub max_slope_pct_per_hour: f64,
    /// Where the samples go (default `target/soak-<scenario>.csv`).
    pub csv: Option<PathBuf>,
    /// A `soak-app` already built, run instead of building one.
    pub app: Option<PathBuf>,
}

/// How long a scenario may take to finish its first round (a debug build
/// on a loaded machine: seconds to start a server, a password hash).
const STARTUP: Duration = Duration::from_secs(300);

/// The fewest samples a run takes: one shorter than [`MIN_SAMPLES`] samples
/// (a loaded machine's slow reads) is extended, by at most
/// [`MIN_SAMPLES_GRACE`].
const MIN_SAMPLES: usize = 3;

/// How far a run is extended to take [`MIN_SAMPLES`].
const MIN_SAMPLES_GRACE: Duration = Duration::from_secs(120);

/// Samples that may fail to read in a row before the run fails; one that
/// fails alone (a sampler restarting, a slow answer) is skipped.
const MISSES: u32 = 6;

/// One sample.
#[derive(Debug, Clone, Copy)]
struct Sample {
    seconds: f64,
    usage: Usage,
    heap_mb: f64,
    ops: u64,
}

/// A measure judged: its name, and how a sample gives it.
type Measure = (&'static str, fn(&Sample) -> f64);

/// The measures judged.
const MEASURES: [Measure; 4] = [
    ("resident_mb", |sample| sample.usage.resident_mb),
    ("heap_mb", |sample| sample.heap_mb),
    ("handles", |sample| sample.usage.handles),
    ("threads", |sample| sample.usage.threads),
];

/// The least-squares slope of `points` (`(hours, value)`) over their last
/// 80 %, as a percentage of those values' mean per hour. `None` with fewer
/// than two points there, all at one time, or a mean of zero.
fn slope_pct_per_hour(points: &[(f64, f64)]) -> Option<f64> {
    let tail = &points[points.len() / 5..];
    let count = f64::from(u32::try_from(tail.len()).unwrap_or(u32::MAX));
    if tail.len() < 2 {
        return None;
    }
    let mean_time = tail.iter().map(|point| point.0).sum::<f64>() / count;
    let mean_value = tail.iter().map(|point| point.1).sum::<f64>() / count;
    let spread: f64 = tail.iter().map(|point| (point.0 - mean_time).powi(2)).sum();
    let covariance: f64 =
        tail.iter().map(|point| (point.0 - mean_time) * (point.1 - mean_value)).sum();
    if spread == 0.0 || mean_value == 0.0 {
        return None;
    }
    Some(covariance / spread / mean_value * 100.0)
}

/// The longest the windows [`floor_rise`] compares may be: short enough
/// that a thread leaked a few minutes before the end of an hour's run is
/// seen, long enough that the 2↔3 alternation of the system's pool workers
/// (runs of up to a minute or two) never fills one.
const FLOOR_WINDOW_HOURS: f64 = 4.0 / 60.0;

/// How far the floor of `points` (`(hours, count)`) rose over the judged
/// samples: the minimum over the last window less the minimum over the
/// first, each window a fifth of the judged span and at most
/// [`FLOOR_WINDOW_HOURS`]. A pool worker that comes and goes leaves the
/// floor where it was, however steep its slope; a thread that leaked and
/// stayed raises it if it leaked inside the judged span and before the last
/// window (U32 fix round 1: a fit's rise missed a leak near either end).
/// Two blind spots remain, by design: the first fifth of the run is never
/// judged (warm-up), and a leak inside the last window leaves that
/// window's minimum where it was. On an hour's run that is a leak in about
/// the first 13 or the last 4 minutes, which passes (U32 fix round 2, N5);
/// a longer window would read a pool worker's run of a minute or two as a
/// leak.
fn floor_rise(points: &[(f64, f64)]) -> f64 {
    let judged = &points[points.len() / 5..];
    let (Some(first), Some(last)) = (judged.first(), judged.last()) else { return 0.0 };
    let window = ((last.0 - first.0) / 5.0).min(FLOOR_WINDOW_HOURS);
    let floor = |points: &mut dyn Iterator<Item = &(f64, f64)>| {
        points.map(|point| point.1).fold(f64::INFINITY, f64::min)
    };
    let lead = floor(&mut judged.iter().take_while(|point| point.0 <= first.0 + window));
    let trail = floor(&mut judged.iter().rev().take_while(|point| point.0 >= last.0 - window));
    trail - lead
}

/// Each measure's slope, and whether it is within `max`.
fn judge(samples: &[Sample], max: f64) -> Vec<(&'static str, Option<f64>, bool)> {
    MEASURES
        .iter()
        .map(|(name, read)| {
            let points: Vec<(f64, f64)> =
                samples.iter().map(|sample| (sample.seconds / 3600.0, read(sample))).collect();
            let slope = slope_pct_per_hour(&points);
            // Counts are whole: a rise under one is no rise.
            let within = slope.is_none_or(|slope| slope <= max)
                || (*name == "threads" && floor_rise(&points) < 0.5);
            (*name, slope, within)
        })
        .collect()
}

/// The scenario's process, killed when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.kill().is_ok() {
            drop(self.0.wait());
        }
    }
}

/// The process `command` starts, sampled for `duration` from its first
/// finished round, each sample read by `read_usage` and written to `csv`.
/// `name` names it in errors.
fn measure(
    mut command: Command,
    name: &str,
    duration: Duration,
    csv: &Path,
    read_usage: &mut dyn FnMut(u32) -> Option<Usage>,
) -> Result<Vec<Sample>> {
    let interval = (duration / 30).clamp(Duration::from_millis(250), Duration::from_secs(10));
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(io(format!("start the {name} scenario")))?;
    let stdout = child.stdout.take();
    let mut running = Running(child);
    // The latest `heap <bytes> ops <count>` the scenario printed.
    let latest = Arc::new(Mutex::new((0.0_f64, 0_u64)));
    if let Some(stdout) = stdout {
        let latest = Arc::clone(&latest);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(std::io::Result::ok) {
                let words: Vec<&str> = line.split_whitespace().collect();
                if let ["heap", heap, "ops", ops] = words[..] {
                    if let (Ok(heap), Ok(ops)) = (heap.parse(), ops.parse()) {
                        *latest.lock().unwrap_or_else(PoisonError::into_inner) = (heap, ops);
                    }
                }
            }
        });
    }
    let read = || *latest.lock().unwrap_or_else(PoisonError::into_inner);
    let exited = |running: &mut Running, seconds: f64| -> Result<()> {
        match running.0.try_wait().map_err(io("check on the scenario"))? {
            Some(status) => Err(Error::Failed(format!(
                "soak: the {name} scenario exited after {seconds:.0} s ({status})"
            ))),
            None => Ok(()),
        }
    };
    // Start-up is not soak: the window opens at the first finished round.
    let spawned = Instant::now();
    while read().1 == 0 {
        exited(&mut running, spawned.elapsed().as_secs_f64())?;
        if spawned.elapsed() > STARTUP {
            return Err(Error::Failed(format!(
                "soak: the {name} scenario never finished a round in {} s",
                STARTUP.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Written as it is sampled: a run that fails keeps what it measured.
    let mut file = std::fs::File::create(csv).map_err(io(format!("create {}", csv.display())))?;
    let mut write = |row: String| {
        file.write_all(row.as_bytes()).map_err(io(format!("write {}", csv.display())))
    };
    write("seconds,resident_mb,peak_resident_mb,heap_mb,handles,threads,ops\n".to_owned())?;
    let mut samples = Vec::new();
    let mut misses = 0;
    let started = Instant::now();
    let extended = duration + MIN_SAMPLES_GRACE;
    while started.elapsed() < duration
        || (samples.len() < MIN_SAMPLES && started.elapsed() < extended)
    {
        let left = duration.saturating_sub(started.elapsed());
        std::thread::sleep(if left.is_zero() { interval } else { interval.min(left) });
        let seconds = started.elapsed().as_secs_f64();
        exited(&mut running, seconds)?;
        let Some(usage) = read_usage(running.0.id()) else {
            misses += 1;
            if misses >= MISSES {
                return Err(Error::Failed(format!(
                    "soak: the {name} scenario's process could not be read {misses} times in a \
                     row, the last after {seconds:.0} s"
                )));
            }
            continue;
        };
        misses = 0;
        let (heap, ops) = read();
        let sample = Sample { seconds, usage, heap_mb: heap / (1024.0 * 1024.0), ops };
        write(format!(
            "{seconds:.1},{:.3},{},{:.3},{},{},{ops}\n",
            usage.resident_mb,
            usage.peak_resident_mb.map_or_else(String::new, |peak| format!("{peak:.3}")),
            sample.heap_mb,
            usage.handles,
            usage.threads
        ))?;
        samples.push(sample);
    }
    Ok(samples)
}

/// `exe`, started on `scenario`.
fn scenario_command(exe: &Path, scenario: Scenario) -> Command {
    let mut command = Command::new(exe);
    command.args(["--scenario", scenario.name()]);
    command
}

/// Runs the harness.
pub fn run(here: &Path, options: &Options, edits: Edits) -> Result<()> {
    let Options { scenario, hours, max_slope_pct_per_hour: max, ref csv, ref app } = *options;
    if !(hours.is_finite() && hours > 0.0) {
        return Err(Error::Usage(format!("--hours must be a positive number, not {hours}")));
    }
    if max.is_nan() || max < 0.0 {
        return Err(Error::Usage(format!(
            "--max-slope-pct-per-hour must be zero or more, not {max}"
        )));
    }
    let root = root(here)?;
    let csv = match csv {
        Some(csv) => csv.clone(),
        None => cargo::target_dir(&root)?.join(format!("soak-{}.csv", scenario.name())),
    };
    // Refused before the build and the run, not hours into them.
    crate::files::has_place(&csv, true)?;
    if edits.dry_run {
        edits.write_in_folder(&csv, "")?;
        println!(
            "dry run: would run {} for {hours} h; not checked: that soak-app {}",
            scenario.name(),
            if app.is_some() { "starts" } else { "builds and starts" }
        );
        return Ok(());
    }
    let exe = match app {
        Some(app) => app.clone(),
        None => build(&root)?,
    };
    crate::files::make_folder_of(&csv)?;
    println!("soak: {} for {hours} h, samples in {}", scenario.name(), csv.display());
    let samples = measure(
        scenario_command(&exe, scenario),
        scenario.name(),
        Duration::from_secs_f64(hours * 3600.0),
        &csv,
        &mut usage,
    )?;
    verdict(scenario, &samples, max)
}

/// How long a scenario may go without finishing a round, in seconds. Its
/// rounds take milliseconds, or a second where one hashes a password.
const STANDSTILL: f64 = 60.0;

/// The same in a run too short for [`STANDSTILL`]: a fifth of it, but not
/// less than this.
const SHORT_STANDSTILL: f64 = 10.0;

/// Where a scenario stood still for longer than it may, warm-up included:
/// the seconds into the run at which its rounds stopped, and for how long.
/// Counted between samples that show the same number of rounds, so a sample
/// that is missing never makes a standstill longer than it was. What begins
/// less than that long before the end is not seen.
fn stall(samples: &[Sample]) -> Option<(f64, f64)> {
    let whole = samples.last()?.seconds - samples.first()?.seconds;
    let allowed = (whole / 5.0).clamp(SHORT_STANDSTILL, STANDSTILL);
    samples
        .chunk_by(|one, next| one.ops == next.ops)
        .filter_map(|same| Some((same.first()?.seconds, same.last()?.seconds)))
        .map(|(from, to)| (from, to - from))
        .find(|(_, stood)| *stood > allowed)
}

/// Prints each measure's slope; fails on a slope over `max`, too few
/// samples, or a scenario that stopped finishing rounds.
fn verdict(scenario: Scenario, samples: &[Sample], max: f64) -> Result<()> {
    let name = scenario.name();
    if samples.len() < MIN_SAMPLES {
        return Err(Error::Failed(format!(
            "soak: {name} gave {} samples; a slope needs at least 3",
            samples.len()
        )));
    }
    let warm = samples[samples.len() / 5].ops;
    let last = samples[samples.len() - 1].ops;
    if last <= warm {
        return Err(Error::Failed(format!(
            "soak: {name} finished no round after warm-up ({last} in all): it stalled"
        )));
    }
    if let Some((from, stood)) = stall(samples) {
        return Err(Error::Failed(format!(
            "soak: {name} finished no round for {stood:.0} s, from {from:.0} s into the run on: \
             it stalled"
        )));
    }
    println!("soak: {name}: {} samples, {last} rounds", samples.len());
    let mut over = Vec::new();
    for (measure, slope, within) in judge(samples, max) {
        let shown = slope.map_or_else(|| "n/a".to_owned(), |slope| format!("{slope:+.3} %/h"));
        println!(
            "{} {measure:<12} {shown:>14}  (limit {max} %/h)",
            if within { "ok  " } else { "OVER" }
        );
        if !within {
            over.push(measure);
        }
    }
    if over.is_empty() {
        Ok(())
    } else {
        Err(Error::Failed(format!("soak: {name}: {} grew faster than {max} %/h", over.join(", "))))
    }
}

/// Builds `soak-app` in the profile this `rustnative` was built in (a
/// release build for a real soak; the tests' debug one reuses theirs).
fn build(root: &Path) -> Result<PathBuf> {
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    println!("soak: building soak-app ({profile})");
    let mut command = cargo::command();
    command.current_dir(root).args(["build", "--locked", "-p", "soak-app"]);
    if profile == "release" {
        command.arg("--release");
    }
    checked("cargo", command)?;
    Ok(cargo::target_dir(root)?
        .join(profile)
        .join(format!("soak-app{}", std::env::consts::EXE_SUFFIX)))
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;

    fn sample(seconds: f64, resident_mb: f64) -> Sample {
        let usage =
            Usage { resident_mb, peak_resident_mb: Some(resident_mb), handles: 50.0, threads: 4.0 };
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "test data")]
        let ops = seconds as u64;
        Sample { seconds, usage, heap_mb: resident_mb / 2.0, ops }
    }

    #[test]
    fn a_flat_series_has_no_slope_and_a_line_has_its_own() {
        let flat: Vec<(f64, f64)> = (0..100).map(|hour| (f64::from(hour), 200.0)).collect();
        assert_eq!(slope_pct_per_hour(&flat), Some(0.0));
        // 100 MB growing 1 MB an hour: over the last 80 % (hours 20..100)
        // the mean is 159.5, so the slope is 1 / 159.5 of it per hour.
        let line: Vec<(f64, f64)> =
            (0..100).map(|hour| (f64::from(hour), 100.0 + f64::from(hour))).collect();
        let slope = slope_pct_per_hour(&line).unwrap();
        assert!((slope - 100.0 / 159.5).abs() < 1e-9, "{slope}");
        let falling: Vec<(f64, f64)> =
            (0..100).map(|hour| (f64::from(hour), 300.0 - f64::from(hour))).collect();
        assert!(slope_pct_per_hour(&falling).unwrap() < 0.0);
    }

    #[test]
    fn warm_up_is_not_judged() {
        // The first 20 % climb steeply; the rest is flat.
        let points: Vec<(f64, f64)> = (0..50)
            .map(|step| {
                (f64::from(step) / 10.0, if step < 10 { f64::from(step) * 30.0 } else { 300.0 })
            })
            .collect();
        assert_eq!(slope_pct_per_hour(&points), Some(0.0));
    }

    #[test]
    fn too_few_points_or_a_zero_mean_give_no_slope() {
        assert_eq!(slope_pct_per_hour(&[]), None);
        assert_eq!(slope_pct_per_hour(&[(0.0, 1.0)]), None);
        assert_eq!(slope_pct_per_hour(&[(0.0, 0.0), (1.0, 0.0), (2.0, 0.0)]), None);
        assert_eq!(slope_pct_per_hour(&[(1.0, 5.0), (1.0, 6.0)]), None, "all at one time");
    }

    #[test]
    fn a_slope_over_the_limit_fails_and_a_stall_fails() {
        // Resident memory growing 1 % of its mean an hour, sampled hourly.
        let growing: Vec<Sample> = (0..20)
            .map(|hour| sample(f64::from(hour) * 3600.0, 1000.0 + f64::from(hour) * 11.0))
            .collect();
        let error = verdict(Scenario::Server, &growing, 0.5).unwrap_err();
        assert!(matches!(error, Error::Failed(_)), "{error}");
        assert!(error.to_string().contains("resident_mb, heap_mb"), "{error}");
        assert_eq!(error.exit_code(), 1);
        verdict(Scenario::Server, &growing, 2.0).unwrap();

        let stalled: Vec<Sample> = (0..20)
            .map(|hour| Sample { ops: 7, ..sample(f64::from(hour) * 3600.0, 1000.0) })
            .collect();
        let error = verdict(Scenario::Server, &stalled, 2.0).unwrap_err();
        assert!(error.to_string().contains("stalled"), "{error}");
        assert!(verdict(Scenario::Server, &growing[..2], 2.0).is_err(), "two samples are too few");
    }

    #[test]
    fn handles_growing_alone_fail_the_run() {
        let leaking: Vec<Sample> = (0..20)
            .map(|hour| {
                let mut sample = sample(f64::from(hour) * 3600.0, 1000.0);
                // 50 more an hour, of a mean of 675 over the judged hours: 7.4 %/h.
                sample.usage.handles = 100.0 + f64::from(hour) * 50.0;
                sample
            })
            .collect();
        let error = verdict(Scenario::Server, &leaking, 5.0).unwrap_err();
        assert!(error.to_string().ends_with(": handles grew faster than 5 %/h"), "{error}");
    }

    #[test]
    fn threads_that_come_and_go_pass_and_threads_that_pile_up_fail() {
        // The churn soaks' pattern: 5 at start, then 2 with runs of 3,
        // ending on 3 (+66 %/h by slope alone), sampled every 10 s.
        let pattern = |step: u32| match step {
            0..3 => 5.0,
            30..40 | 58..60 => 3.0,
            _ => 2.0,
        };
        let with_threads = |threads: fn(u32) -> f64| -> Vec<Sample> {
            (0..60)
                .map(|step| {
                    let mut sample = sample(f64::from(step) * 10.0, 100.0);
                    sample.usage.threads = threads(step);
                    sample
                })
                .collect()
        };
        let wobbling = with_threads(pattern);
        let judged = judge(&wobbling, 5.0);
        let threads = judged.iter().find(|(name, ..)| *name == "threads").unwrap();
        assert!(threads.1.unwrap() > 5.0, "steep by slope: {threads:?}");
        verdict(Scenario::TuiChurn, &wobbling, 5.0).unwrap();

        // One more thread every 50 s: 2 to 13 over the run.
        let piling = with_threads(|step| 2.0 + f64::from(step / 5));
        let error = verdict(Scenario::TuiChurn, &piling, 5.0).unwrap_err();
        assert!(error.to_string().ends_with(": threads grew faster than 5 %/h"), "{error}");
    }

    /// An hour sampled every 10 s, as the Windows release soak runs, with
    /// `threads(seconds)` threads.
    fn an_hour(threads: impl Fn(f64) -> f64) -> Vec<Sample> {
        (0..360)
            .map(|step| {
                let seconds = f64::from(step) * 10.0;
                let mut sample = sample(seconds, 100.0);
                sample.usage.threads = threads(seconds);
                sample
            })
            .collect()
    }

    // Found in the review of the command line, 7: only a run that finished
    // no round at all after its warm-up failed. A deadlock two hours into
    // eight passed, with every measure flat.
    #[test]
    fn a_stall_fails_whenever_in_the_run_it_begins() {
        // `ops` counted once a second, but for the seconds of the stall.
        let stalling = |samples: u32, every: f64, from: f64, until: f64| -> Vec<Sample> {
            (0..samples)
                .map(|step| {
                    let seconds = f64::from(step) * every;
                    let stood = (seconds.min(until) - from).max(0.0);
                    let ops = sample(1.0 + seconds - stood, 100.0).ops;
                    Sample { ops, ..sample(seconds, 100.0) }
                })
                .collect()
        };
        let hour = |from: f64, until: f64| {
            verdict(Scenario::Durable, &stalling(361, 10.0, from, until), 5.0)
        };
        for minute in [0.0, 1.0, 12.0, 15.0, 30.0, 45.0, 58.0] {
            let error = hour(minute * 60.0, f64::INFINITY).expect_err(&format!("at {minute} min"));
            assert!(error.to_string().ends_with("it stalled"), "{error}");
        }
        // It went on by itself after two minutes, as a wait with a limit does.
        let error = hour(1800.0, 1920.0).unwrap_err().to_string();
        assert_eq!(
            error,
            "soak: durable finished no round for 120 s, from 1800 s into the run on: it stalled"
        );
        // A round of half a minute is slow, and one that is still running at
        // the end was not waited for.
        hour(1800.0, 1830.0).unwrap();
        hour(3570.0, f64::INFINITY).unwrap();
        // Three minutes, sampled every six seconds.
        let short =
            |from: f64| verdict(Scenario::Durable, &stalling(31, 6.0, from, f64::INFINITY), 5.0);
        short(100.0).unwrap_err();
        short(160.0).unwrap();
    }

    // U32 fix round 1, F-7: passing a thread count whose fit rose by at
    // most one let one leaked thread through when it leaked near either
    // end of the run.
    #[test]
    fn one_thread_leaked_and_kept_fails_wherever_in_the_hour_it_leaked() {
        for minute in [15.0, 20.0, 30.0, 45.0, 50.0, 55.0] {
            let leaked = an_hour(|seconds| if seconds >= minute * 60.0 { 4.0 } else { 3.0 });
            let error = verdict(Scenario::Server, &leaked, 5.0)
                .expect_err(&format!("a thread leaked at {minute} min"));
            assert!(error.to_string().ends_with(": threads grew faster than 5 %/h"), "{error}");
        }
    }

    #[test]
    fn pool_workers_alternating_between_two_and_three_pass_for_an_hour() {
        // Mostly 2 for the first half, mostly 3 (runs of 60 s between single
        // 2s) for the second, ending on a 100 s run of 3: steep by slope,
        // but the floor stays at 2. Then an hour of 3s dipping to 2 now and
        // then.
        let step = |seconds: f64| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "test data"
            )]
            let step = (seconds / 10.0) as u32;
            step
        };
        let flickering = an_hour(|seconds| match step(seconds) {
            350.. => 3.0,
            step @ 200.. if step % 9 < 6 => 3.0,
            step @ ..200 if step % 37 < 4 => 3.0,
            _ => 2.0,
        });
        let judged = judge(&flickering, 5.0);
        let threads = judged.iter().find(|(name, ..)| *name == "threads").unwrap();
        assert!(threads.1.unwrap() > 5.0, "steep by slope: {threads:?}");
        verdict(Scenario::Server, &flickering, 5.0).unwrap();
        let dipping = an_hour(|seconds| if step(seconds) % 50 == 7 { 2.0 } else { 3.0 });
        verdict(Scenario::Server, &dipping, 5.0).unwrap();
    }

    /// A process that prints a finished round every 50 ms, as soak-app does.
    fn counter() -> Command {
        if cfg!(windows) {
            let mut command = Command::new("powershell");
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$i = 0; while ($true) { $i++; \"heap 1000 ops $i\"; Start-Sleep -Milliseconds 50 }",
            ]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "i=0; while :; do i=$((i+1)); echo \"heap 1000 ops $i\"; sleep 0.05; done",
            ]);
            command
        }
    }

    #[test]
    fn a_sample_that_cannot_be_read_is_skipped_and_too_many_in_a_row_fail() {
        let csv = std::env::temp_dir()
            .join(format!("rustnative-soak-test-misses-{}.csv", std::process::id()));
        let usage =
            Usage { resident_mb: 10.0, peak_resident_mb: Some(10.0), handles: 5.0, threads: 1.0 };
        // Every other read fails: those samples are skipped, the run goes on.
        let mut calls = 0;
        let mut flaky = |_pid: u32| {
            calls += 1;
            (calls % 2 == 0).then_some(usage)
        };
        let samples =
            measure(counter(), "counter", Duration::from_secs(3), &csv, &mut flaky).unwrap();
        assert!(!samples.is_empty() && samples.len() < calls, "{} of {calls}", samples.len());
        assert!(samples.iter().all(|sample| sample.ops > 0), "the window opens at a round");
        // Never readable: the run fails after `MISSES` in a row, not at the first.
        let mut calls = 0;
        let mut dead = |_pid: u32| -> Option<Usage> {
            calls += 1;
            None
        };
        let error =
            measure(counter(), "counter", Duration::from_secs(30), &csv, &mut dead).unwrap_err();
        assert!(error.to_string().contains("could not be read 6 times in a row"), "{error}");
        assert_eq!(calls, MISSES);
        std::fs::remove_file(csv).unwrap();
    }

    #[test]
    fn a_run_with_slow_reads_is_extended_to_three_samples() {
        let csv = std::env::temp_dir()
            .join(format!("rustnative-soak-test-slow-{}.csv", std::process::id()));
        let usage =
            Usage { resident_mb: 10.0, peak_resident_mb: Some(10.0), handles: 5.0, threads: 1.0 };
        // Each read takes longer than the whole one-second run.
        let mut slow = |_pid: u32| {
            std::thread::sleep(Duration::from_millis(1200));
            Some(usage)
        };
        let samples =
            measure(counter(), "counter", Duration::from_secs(1), &csv, &mut slow).unwrap();
        assert_eq!(samples.len(), MIN_SAMPLES);
        std::fs::remove_file(csv).unwrap();
    }

    #[test]
    fn a_scenario_that_exits_fails_the_run() {
        let mut command = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        command.args(if cfg!(windows) {
            ["/c", "echo heap 1000 ops 1"]
        } else {
            ["-c", "echo heap 1000 ops 1"]
        });
        let csv = std::env::temp_dir()
            .join(format!("rustnative-soak-test-exits-{}.csv", std::process::id()));
        let error =
            measure(command, "brief", Duration::from_secs(30), &csv, &mut usage).unwrap_err();
        assert!(error.to_string().contains("the brief scenario exited"), "{error}");
        // Seen to exit before its round was read, it measured nothing.
        if csv.exists() {
            std::fs::remove_file(csv).unwrap();
        }
    }

    #[test]
    fn nonsense_hours_and_limits_are_refused() {
        let here = std::env::current_dir().unwrap();
        for (hours, max) in [
            (0.0, 1.0),
            (-1.0, 1.0),
            (f64::NAN, 1.0),
            (f64::INFINITY, 1.0),
            (1.0, -1.0),
            (1.0, f64::NAN),
        ] {
            let options = Options {
                scenario: Scenario::Sync,
                hours,
                max_slope_pct_per_hour: max,
                csv: None,
                app: None,
            };
            let error = run(&here, &options, Edits::default()).unwrap_err();
            assert!(matches!(error, Error::Usage(_)), "{hours} {max}: {error}");
        }
    }

    /// `soak-app`, built once for every scenario test.
    fn soak_app() -> &'static Path {
        static EXE: OnceLock<PathBuf> = OnceLock::new();
        EXE.get_or_init(|| build(&root(&std::env::current_dir().unwrap()).unwrap()).unwrap())
    }

    /// Runs `scenario` for `hours` (0.002 h is 7.2 s) from its first round
    /// and checks the harness measured it: samples of a live process, rounds
    /// finished in the window, a slope for each measure, and the CSV. Whether the slopes pass, or
    /// rounds kept coming after warm-up, is not asked: a few seconds are all
    /// warm-up, and a debug build finishes few rounds where a round hashes
    /// a password or commits a workflow. `verdict` is tested above.
    fn soak_briefly(scenario: Scenario, hours: f64) {
        // One at a time: the scenarios compete for four cores otherwise.
        static ONE: Mutex<()> = Mutex::new(());
        let exe = soak_app();
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let csv = std::env::temp_dir().join(format!(
            "rustnative-soak-test-{}-{}.csv",
            scenario.name(),
            std::process::id()
        ));
        let samples = measure(
            scenario_command(exe, scenario),
            scenario.name(),
            Duration::from_secs_f64(hours * 3600.0),
            &csv,
            &mut usage,
        )
        .unwrap();
        assert!(samples.len() >= 3, "{scenario:?}: {samples:?}");
        let last = samples[samples.len() - 1];
        assert!(last.ops > samples[0].ops, "{scenario:?} finished rounds: {samples:?}");
        assert!(last.heap_mb > 0.0, "{scenario:?} reported its heap: {samples:?}");
        assert!(last.usage.resident_mb > 0.0 && last.usage.threads >= 1.0, "{last:?}");
        let judged = judge(&samples, f64::INFINITY);
        assert!(judged.iter().all(|(_, _, within)| *within), "{judged:?}");
        assert!(judged.iter().any(|(_, slope, _)| slope.is_some()), "{judged:?}");
        let text = std::fs::read_to_string(&csv).unwrap();
        assert_eq!(text.lines().count(), samples.len() + 1, "a header and a row a sample");
        assert!(
            text.starts_with("seconds,resident_mb,peak_resident_mb,heap_mb,handles,threads,ops\n")
        );
        std::fs::remove_file(csv).unwrap();
        println!("{scenario:?}: {} samples, {} rounds, {judged:?}", samples.len(), last.ops);
    }

    // Starting the server and each sign-in hash a password (Argon2, 19 MiB):
    // seconds apiece in a debug build.
    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_server_scenario_soaks() {
        soak_briefly(Scenario::Server, 0.01);
    }

    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_live_scenario_soaks() {
        soak_briefly(Scenario::Live, 0.002);
    }

    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_sync_scenario_soaks() {
        soak_briefly(Scenario::Sync, 0.002);
    }

    // Each workflow commits several transactions, each a disk sync.
    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_durable_scenario_soaks() {
        soak_briefly(Scenario::Durable, 0.004);
    }

    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_tui_scenario_soaks() {
        soak_briefly(Scenario::Tui, 0.002);
    }

    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_headless_scenario_soaks() {
        soak_briefly(Scenario::Headless, 0.002);
    }

    // U32: the cache-key churn variants.
    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_headless_churn_scenario_soaks() {
        soak_briefly(Scenario::HeadlessChurn, 0.002);
    }

    #[test]
    #[ignore = "builds and runs soak-app for minutes; CI runs these in one step with --ignored"]
    fn the_tui_churn_scenario_soaks() {
        soak_briefly(Scenario::TuiChurn, 0.002);
    }
}
