//! Which targets read which option.
//!
//! A command that takes a target shows the options of all of them, and one
//! that the named target does not read used to be taken and to do nothing:
//! `build web --release --pgo` built without a profile and ended well. Each
//! option of such a command has a row here, and one given for a target that
//! is not in its row is refused by name. A test asks for the row of every
//! option.

use clap::parser::ValueSource;
use clap::{ArgMatches, ValueEnum as _};

use crate::error::{Error, Result};
use crate::platform::Platform;

/// One option of a command that takes a target.
struct Row {
    /// The command's full name (`deploy export`).
    command: &'static str,
    /// The option's long name.
    option: &'static str,
    /// The targets that read it, or none here where all of them do.
    only: Option<&'static [&'static str]>,
    /// What to do instead, by target; `*` for every other one.
    instead: &'static [(&'static str, &'static str)],
}

/// An option that every target reads.
const fn all(command: &'static str, option: &'static str) -> Row {
    Row { command, option, only: None, instead: &[] }
}

/// An option that `targets` alone read.
const fn only(
    command: &'static str,
    option: &'static str,
    targets: &'static [&'static str],
    instead: &'static [(&'static str, &'static str)],
) -> Row {
    Row { command, option, only: Some(targets), instead }
}

const DESKTOP: &[&str] = &["windows", "macos", "linux", "tui"];

const ROWS: &[Row] = &[
    all("build", "release"),
    only("build", "pgo", DESKTOP, &[]),
    only("build", "cache", DESKTOP, &[]),
    only("build", "mode", &["web"], &[]),
    only("build", "host", &["web"], &[]),
    only("build", "abi", &["android"], &[]),
    only("build", "instrumentation", &["android"], &[]),
    all("run", "release"),
    only(
        "run",
        "inspect",
        &["android"],
        &[
            ("web", "a page is inspected through `rn-inspect.js` (docs/web.md)"),
            ("*", "start it with RUSTNATIVE_INSPECT=1 in the environment"),
        ],
    ),
    only("dev", "remote", DESKTOP, &[]),
    only("dev", "token-env", DESKTOP, &[]),
    all("dev", "once"),
    only("package", "format", &["windows", "macos", "linux", "android", "tui"], &[]),
    only(
        "package",
        "sign",
        &["windows", "macos"],
        &[(
            "android",
            "an Android package is signed with the keystore that `[android.keystore]` names in \
             rustnative.toml",
        )],
    ),
    only("package", "password-env", &["windows"], &[]),
    only(
        "package",
        "timestamp",
        &["windows"],
        &[("macos", "a signature with --sign is always stamped, by Apple")],
    ),
    only("package", "notarize", &["macos"], &[]),
    only("package", "homebrew", &["tui"], &[]),
    only("package", "appinstaller", &["windows"], &[]),
    all("bench", "check"),
    only("bench", "low-end", &["windows", "linux", "headless", "tui"], &[]),
    // The targets whose budget file has a key that a display paces, and one
    // for the time of a build.
    only("bench", "unpaced-display", &["windows", "linux"], &[]),
    only("bench", "build-times", &["windows", "linux"], &[]),
    // A function and an edge module listen on no port, and the unit of
    // `systemd` leaves it to the application's own configuration.
    only("deploy export", "port", &["container", "compose", "kubernetes", "all"], &[]),
    all("deploy export", "build"),
    all("deploy export", "force"),
    all("deploy export", "dry-run"),
    all("deploy local start", "port"),
    all("deploy local start", "address"),
    all("deploy local start", "allow-plain-http"),
    all("deploy local start", "control"),
];

/// The arguments that name a command's target.
const TARGETS: [&str; 2] = ["platform", "target"];

/// Refuses the first option in `matches`, of `command`, that the target
/// named beside it does not read.
///
/// # Errors
///
/// [`Error::Usage`], with the option and the targets it is for.
pub(crate) fn check(command: &clap::Command, matches: &ArgMatches) -> Result<()> {
    let (mut command, mut matches, mut name) = (command, matches, String::new());
    while let Some((inner, inner_matches)) = matches.subcommand() {
        let Some(found) = command.find_subcommand(inner) else { return Ok(()) };
        (command, matches) = (found, inner_matches);
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(inner);
    }
    let target = TARGETS
        .iter()
        .find_map(|id| matches.try_get_raw(id).ok().flatten()?.next())
        .and_then(std::ffi::OsStr::to_str);
    let Some(target) = target else { return Ok(()) };
    // That it has no backend yet says more.
    if Platform::from_str(target, false).is_ok_and(|platform| platform.backend().is_none()) {
        return Ok(());
    }
    for argument in command.get_arguments() {
        let given =
            matches.value_source(argument.get_id().as_str()) == Some(ValueSource::CommandLine);
        let Some(option) = argument.get_long().filter(|_| given) else { continue };
        let row = ROWS.iter().find(|row| row.command == name && row.option == option);
        if let Some(message) = row.and_then(|row| refusal(row, target)) {
            return Err(Error::Usage(message));
        }
    }
    Ok(())
}

/// Why `target` does not take the option of `row`, if it does not.
fn refusal(row: &Row, target: &str) -> Option<String> {
    let only = row.only.filter(|only| !only.contains(&target))?;
    let named: Vec<String> = only
        .iter()
        .map(|target| match row.command {
            "bench" => format!("`bench --target {target}`"),
            command => format!("`{command} {target}`"),
        })
        .collect();
    let named = match named.split_last() {
        Some((last, before)) if !before.is_empty() => {
            format!("{} and {last}", before.join(", "))
        }
        _ => named.concat(),
    };
    let instead = row
        .instead
        .iter()
        .find(|(of, _)| *of == target || *of == "*")
        .map_or("leave it out", |(_, instead)| *instead);
    Some(format!("--{} is for {named} only: {instead}", row.option))
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, FromArgMatches as _};

    use super::*;
    use crate::cli::Cli;

    fn asked(line: &str) -> std::result::Result<Cli, String> {
        let command = Cli::command();
        let matches = command
            .clone()
            .try_get_matches_from(line.split(' '))
            .map_err(|error| error.to_string())?;
        check(&command, &matches).map_err(|error| error.to_string())?;
        Cli::from_arg_matches(&matches).map_err(|error| error.to_string())
    }

    /// Every command under `command` that takes a target, by its full name.
    fn with_a_target(
        command: &clap::Command,
        name: &str,
        found: &mut Vec<(String, clap::Command)>,
    ) {
        if command.get_arguments().any(|argument| TARGETS.contains(&argument.get_id().as_str())) {
            found.push((name.to_owned(), command.clone()));
        }
        for inner in command.get_subcommands() {
            with_a_target(inner, format!("{name} {}", inner.get_name()).trim(), found);
        }
    }

    // A new option gets its row, and says there who reads it.
    #[test]
    fn every_option_beside_a_target_says_which_targets_read_it() {
        let mut commands = Vec::new();
        with_a_target(&Cli::command(), "", &mut commands);
        for name in ["build", "run", "dev", "package", "bench", "deploy export"] {
            assert!(commands.iter().any(|(command, _)| command == name), "{name} takes a target");
        }
        let mut options = Vec::new();
        for (name, command) in &commands {
            let target = command
                .get_arguments()
                .find(|argument| TARGETS.contains(&argument.get_id().as_str()))
                .unwrap();
            let targets: Vec<String> = target
                .get_possible_values()
                .iter()
                .map(|value| value.get_name().to_owned())
                .collect();
            for option in command.get_arguments().filter_map(clap::Arg::get_long) {
                if Some(option) == target.get_long() {
                    continue;
                }
                let row = ROWS.iter().find(|row| row.command == name && row.option == option);
                let row = row.unwrap_or_else(|| {
                    panic!("`{name} --{option}`: say in ROWS which targets read it")
                });
                for known in row.only.unwrap_or_default() {
                    assert!(
                        targets.is_empty() || targets.iter().any(|target| target == known),
                        "`{name}` has no target {known}"
                    );
                }
                options.push((name.as_str(), option));
            }
        }
        for row in ROWS {
            let found = options.iter().filter(|of| **of == (row.command, row.option)).count();
            assert_eq!(found, 1, "`{} --{}` is no option", row.command, row.option);
        }
    }

    #[test]
    fn an_option_the_target_does_not_read_is_refused_by_name() {
        for (line, expected) in [
            (
                "rustnative build web --release --pgo",
                "--pgo is for `build windows`, `build macos`, `build linux` and `build tui` only: leave it out",
            ),
            ("rustnative build android --cache", "--cache is for `build windows`,"),
            ("rustnative build windows --mode server", "--mode is for `build web` only"),
            ("rustnative build tui --abi x86_64", "--abi is for `build android` only"),
            (
                "rustnative run windows --inspect",
                "--inspect is for `run android` only: start it with RUSTNATIVE_INSPECT=1",
            ),
            ("rustnative run web --inspect", "--inspect is for `run android` only: a page is"),
            ("rustnative dev web --remote 127.0.0.1:1", "--remote is for `dev windows`,"),
            ("rustnative dev android --remote 127.0.0.1:1", "--remote is for `dev windows`,"),
            ("rustnative package web --format all", "--format is for `package windows`,"),
            ("rustnative package android --sign a.pfx", "[android.keystore]"),
            (
                "rustnative bench --target serverless --low-end",
                "--low-end is for `bench --target windows`,",
            ),
            ("rustnative bench --target android --build-times", "--build-times is for"),
            ("rustnative deploy export sam --port 80", "--port is for `deploy export container`,"),
        ] {
            let error = asked(line).expect_err(line);
            assert!(error.contains(expected), "{line}: {error}");
        }
        // Each is refused for what it is given with, not for its target.
        for line in [
            "rustnative build windows --release --pgo --cache",
            "rustnative run android --release --inspect",
            "rustnative dev windows --token-env TOKEN",
            "rustnative inspect --token-env TOKEN hello",
            "rustnative preview card --headless",
            "rustnative doctor --install --json",
        ] {
            let error = asked(line).expect_err(line);
            assert!(!error.contains("is for"), "{line}: {error}");
        }
    }

    #[test]
    fn what_a_target_reads_and_what_nobody_wrote_is_taken() {
        for line in [
            "rustnative build web",
            "rustnative build web --mode serverless --host lambda",
            "rustnative build linux --release --pgo",
            "rustnative build android --abi x86_64 --instrumentation",
            "rustnative run android --inspect",
            "rustnative dev tui --remote 127.0.0.1:1 --token-env TOKEN",
            "rustnative dev web --once",
            "rustnative package web",
            "rustnative bench --check --low-end --build-times --unpaced-display",
            "rustnative deploy export all --port 80",
            // Refused for its platform, when it runs.
            "rustnative build ios --release --pgo",
            "rustnative package macos --sign me --notarize profile",
        ] {
            assert!(asked(line).is_ok(), "{line}: {}", asked(line).unwrap_err());
        }
    }

    #[test]
    fn a_target_has_the_options_of_the_keys_in_its_budgets() {
        let budgets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../budgets");
        let row = |option: &str| ROWS.iter().find(|row| row.option == option).unwrap();
        for target in crate::bench::BenchTarget::value_variants() {
            let name = target.to_possible_value().unwrap().get_name().to_owned();
            let text = std::fs::read_to_string(budgets.join(format!("{name}.toml"))).unwrap();
            let budgets = crate::bench::BudgetFile::read(&text).unwrap().budget;
            let paced = budgets.values().any(|budget| budget.display_paced);
            assert_eq!(refusal(row("unpaced-display"), &name).is_none(), paced, "{name}");
            let builds = budgets.contains_key("build_time_clean_s");
            assert_eq!(refusal(row("build-times"), &name).is_none(), builds, "{name}");
        }
    }
}
