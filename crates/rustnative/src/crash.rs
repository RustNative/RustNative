//! `rustnative crash` (`PLAN.md` Milestone 51): the crash reports an
//! application left on this machine, in `rustnative_core::crash`'s format
//! and directory (`%LOCALAPPDATA%\<id>\crashes` on Windows,
//! `$XDG_STATE_HOME/<id>/crashes` on Linux). An Android application keeps
//! its reports in its own files directory on the device.

use std::path::Path;

use rustnative_core::crash::{directory, reports};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::project::Project;

/// `rustnative crash`.
#[derive(Debug, clap::Subcommand)]
pub enum CrashCommand {
    /// List the reports, newest first.
    List,
    /// Show one report: the message, the backtrace, and the tree at failure.
    Show {
        /// The report's id (from `list`).
        id: String,
    },
}

/// `text` with every control character shown and not sent: a panic message
/// can hold what a peer sent, and an escape sequence in it would drive the
/// reader's terminal (L10-F23). Line breaks and tabs stay when `lines`.
fn printable(text: &str, lines: bool) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut out, character| {
        if character.is_control() && !(lines && matches!(character, '\n' | '\t')) {
            out.extend(character.escape_default());
        } else {
            out.push(character);
        }
        out
    })
}

/// Runs a `crash` command.
///
/// # Errors
///
/// The project cannot be read, or there is no such report.
pub fn run(here: &Path, command: &CrashCommand) -> Result<()> {
    let project = Project::find(here)?;
    let id = &project.config.app.id;
    let directory = directory(id).ok_or_else(|| {
        Error::Usage(format!(
            "crash: no crash directory for {id:?}: the id is not a plain name, or none of LOCALAPPDATA, XDG_STATE_HOME, HOME is set"
        ))
    })?;
    let reports = reports(&directory);
    match command {
        CrashCommand::List => {
            if reports.is_empty() {
                println!("crash: no reports in {}", directory.display());
            }
            for report in &reports {
                let contained = if report.contained { "(contained) " } else { "" };
                println!(
                    "{}  {}  {contained}{}",
                    printable(&report.id, false),
                    printable(&report.app_version, false),
                    printable(&report.message, false)
                );
            }
            Ok(())
        }
        CrashCommand::Show { id } => {
            let report = reports.iter().find(|report| report.id == *id).ok_or_else(|| {
                Error::Usage(format!("no crash report {id} in {}", directory.display()))
            })?;
            println!("{}", printable(&report.message, true));
            println!(
                "version {}  {}",
                printable(&report.app_version, false),
                printable(&report.os, false)
            );
            if let Some(dump) = &report.dump {
                println!("dump {}", printable(dump, false));
            }
            println!("\n{}", printable(&report.backtrace, true));
            println!("\nThe tree when it failed:\n{}", tree_text(report.tree.as_deref()));
            Ok(())
        }
    }
}

/// A report's tree to print, or that it is missing and why.
fn tree_text(tree: Option<&str>) -> String {
    let Some(tree) = tree else {
        return "missing: the thread that failed had shown none, or it could not be read safely"
            .to_owned();
    };
    let pretty = serde_json::from_str::<Value>(tree)
        .ok()
        .and_then(|tree| serde_json::to_string_pretty(&tree).ok())
        .unwrap_or_else(|| tree.to_owned());
    printable(&pretty, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    // L10-F23
    #[test]
    fn a_report_cannot_drive_the_terminal() {
        let message = "bad header \u{1b}]0;owned\u{7}\r\nnext\tline \u{9b}2J caf\u{e9}";
        assert_eq!(
            printable(message, true),
            "bad header \\u{1b}]0;owned\\u{7}\\r\nnext\tline \\u{9b}2J caf\u{e9}"
        );
        assert!(!printable(message, false).contains(char::is_control), "one line in a list");
    }

    // L3-F30
    #[test]
    fn a_report_without_a_tree_says_so() {
        assert!(tree_text(None).starts_with("missing:"));
        assert_eq!(tree_text(Some("{}")), "{}");
    }
}
