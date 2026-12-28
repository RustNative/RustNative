//! `rustnative add` and `rustnative search` (`PLAN.md` Milestone 52,
//! `C71`): capability packages, checked against the project before they
//! are added.

use std::path::{Path, PathBuf};

use rustnative_core::package::{FRAMEWORK_VERSION, version_matches};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::project::Project;

/// The index shipped with this version of the tool; `--index` names
/// another (a file an organization keeps, say). Beside this file: a crate
/// on crates.io holds only its own directory.
const BUILT_IN_INDEX: &str = include_str!("packages.json");

/// One package as an index lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct IndexEntry {
    /// Its crate name.
    pub name: String,
    /// Its latest version.
    pub version: String,
    /// What it does.
    pub description: String,
    /// The contract it implements.
    pub contract: String,
    /// The backends it has code for.
    pub backends: Vec<String>,
    /// The framework versions it works with.
    pub framework: String,
    /// The grants it needs.
    #[serde(default)]
    pub grants: Vec<String>,
}

/// A package's `[package.metadata.rustnative]`.
#[derive(Debug, Clone, Deserialize)]
struct Metadata {
    contract: String,
    backends: Vec<String>,
    framework: String,
    #[serde(default)]
    grants: Vec<String>,
}

/// An index: the packages, and the version of the file (`schema`, 1 where it
/// is left out), which is looked at before they are read.
#[derive(Deserialize)]
struct Index {
    packages: Vec<IndexEntry>,
}

/// Refuses what is written in a later `schema` than this tool reads.
fn check_schema(
    what: &'static str,
    schema: Option<impl std::fmt::Display>,
) -> std::result::Result<(), String> {
    rustnative_style::schema::check(what, schema).map_err(|error| error.to_string())
}

fn index(path: Option<&Path>) -> Result<Vec<IndexEntry>> {
    let text = match path {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|cause| Error::Io { what: format!("read {}", path.display()), cause })?,
        None => BUILT_IN_INDEX.to_owned(),
    };
    let malformed =
        |error: serde_json::Error| Error::Usage(format!("the package index is malformed: {error}"));
    let value: serde_json::Value = serde_json::from_str(&text).map_err(malformed)?;
    check_schema("the package index", value.get("schema")).map_err(Error::Usage)?;
    let index: Index = serde_json::from_value(value).map_err(malformed)?;
    Ok(index.packages)
}

/// The backends the project around `here` is realized on: the ones its
/// `[style] targets` names, else this machine's.
fn project_backends(project: Option<&Project>) -> Vec<String> {
    project
        .and_then(|project| project.config.style.as_ref())
        .map(|style| style.targets.clone())
        .filter(|targets| !targets.is_empty())
        .unwrap_or_else(|| vec![std::env::consts::OS.to_owned()])
}

/// Why a package cannot be used by a project on the backends `wanted`, if
/// it cannot.
fn incompatible(wanted: &[String], backends: &[String], framework: &str) -> Option<String> {
    let missing: Vec<&str> =
        wanted.iter().filter(|backend| !backends.contains(backend)).map(String::as_str).collect();
    if !missing.is_empty() {
        return Some(format!(
            "it has no code for the {} backend (the project's backends are `[style] targets` in \
             rustnative.toml, else this machine's)",
            missing.join(", ")
        ));
    }
    match version_matches(framework, FRAMEWORK_VERSION) {
        Ok(true) => None,
        Ok(false) => {
            Some(format!("it works with framework {framework}; this is {FRAMEWORK_VERSION}"))
        }
        Err(error) => Some(format!("its framework range cannot be read: {error}")),
    }
}

/// `manifest` (a `Cargo.toml`) with the dependency `name = value` first in
/// its `[dependencies]`, the rest of it byte for byte; `None` when it has
/// that dependency already.
fn with_dependency(manifest: &str, name: &str, value: &str) -> Result<Option<String>> {
    let line = format!("{name} = {value}");
    let by_hand = |why: &str| {
        Error::Usage(format!(
            "Cargo.toml: {why}; nothing was changed. Add this to its [dependencies] by hand: {line}"
        ))
    };
    let mut wanted: toml::Table = toml::from_str(manifest)
        .map_err(|error| by_hand(&format!("it does not parse: {error}")))?;
    let added: toml::Table = toml::from_str(&line)
        .map_err(|error| by_hand(&format!("`{line}` is not TOML: {error}")))?;
    let dependencies = wanted
        .entry("dependencies")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| by_hand("`dependencies` is not a table"))?;
    let renamed =
        |value: &toml::Value| value.get("package").and_then(toml::Value::as_str) == Some(name);
    if dependencies.contains_key(name) || dependencies.values().any(renamed) {
        return Ok(None);
    }
    for (name, value) in added {
        dependencies.insert(name, value);
    }

    // The header is found as TOML reads it: `[ dependencies ] # note` is one.
    let is_header = |line: &str| {
        line.trim_start().starts_with('[')
            && toml::from_str::<toml::Table>(line).is_ok_and(|table| {
                table.len() == 1
                    && table
                        .get("dependencies")
                        .and_then(toml::Value::as_table)
                        .is_some_and(toml::Table::is_empty)
            })
    };
    let end = if manifest.contains("\r\n") { "\r\n" } else { "\n" };
    let mut updated = String::with_capacity(manifest.len() + line.len() + 32);
    let mut placed = false;
    for part in manifest.split_inclusive('\n') {
        updated.push_str(part);
        if !placed && is_header(part) {
            if !part.ends_with('\n') {
                updated.push_str(end);
            }
            updated.push_str(&line);
            updated.push_str(end);
            placed = true;
        }
    }
    if !placed {
        updated.truncate(updated.trim_end().len());
        for part in [end, end, "[dependencies]", end, &line, end] {
            updated.push_str(part);
        }
    }
    // Whatever the file's shape was, the result says what it said and the
    // one thing more (L10-F28).
    match toml::from_str::<toml::Table>(&updated) {
        Ok(found) if found == wanted => Ok(Some(updated)),
        _ => Err(by_hand("its [dependencies] is written in a way this command cannot add to")),
    }
}

/// `rustnative search <term>`.
///
/// # Errors
///
/// The index cannot be read.
pub fn search(here: &Path, term: &str, index_path: Option<&Path>) -> Result<()> {
    let backends = project_backends(Project::find(here).ok().as_ref());
    let term = term.to_lowercase();
    let found: Vec<IndexEntry> = index(index_path)?
        .into_iter()
        .filter(|entry| {
            [&entry.name, &entry.description, &entry.contract]
                .iter()
                .any(|field| field.to_lowercase().contains(&term))
        })
        .collect();
    if found.is_empty() {
        println!("search: no package matches {term:?}");
    }
    for entry in found {
        let note = incompatible(&backends, &entry.backends, &entry.framework)
            .map_or_else(String::new, |why| format!("  (not usable: {why})"));
        println!(
            "{} {} — {} [{}]{note}",
            entry.name,
            entry.version,
            entry.description,
            entry.backends.join(", ")
        );
    }
    Ok(())
}

/// `rustnative add <package>`: a path to the package's crate, or a name
/// from the index.
///
/// # Errors
///
/// The package is unknown or incompatible, or the project's `Cargo.toml`
/// cannot be updated.
pub fn add(
    here: &Path,
    package: &str,
    index_path: Option<&Path>,
    edits: crate::files::Edits,
) -> Result<()> {
    let project = Project::find(here)?;
    let as_path = PathBuf::from(package);
    let (name, dependency, backends, framework, grants, contract) =
        if as_path.join("Cargo.toml").is_file() {
            let path = std::path::absolute(&as_path)
                .map_err(|cause| Error::Io { what: format!("find {package}"), cause })?;
            let text = std::fs::read_to_string(path.join("Cargo.toml")).map_err(|cause| {
                Error::Io { what: format!("read {}", path.join("Cargo.toml").display()), cause }
            })?;
            let cargo: toml::Value =
                toml::from_str(&text).map_err(|error| Error::Usage(error.to_string()))?;
            let name = cargo
                .get("package")
                .and_then(|table| table.get("name"))
                .and_then(toml::Value::as_str)
                .ok_or_else(|| Error::Usage(format!("{package}: its Cargo.toml names no package")))?
                .to_owned();
            let metadata = cargo
            .get("package")
            .and_then(|table| table.get("metadata"))
            .and_then(|table| table.get("rustnative"))
            .cloned()
            .ok_or_else(|| {
                Error::Usage(format!(
                    "{name} has no [package.metadata.rustnative]: it is not a capability package"
                ))
            })?;
            check_schema("[package.metadata.rustnative]", metadata.get("schema"))
                .map_err(|error| Error::Usage(format!("{name}: {error}")))?;
            let metadata: Metadata = metadata.try_into().map_err(|error: toml::de::Error| {
                Error::Usage(format!("{name}'s [package.metadata.rustnative]: {error}"))
            })?;
            let dependency = format!("{{ path = {:?} }}", crate::project::normalized(&path));
            (
                name,
                dependency,
                metadata.backends,
                metadata.framework,
                metadata.grants,
                metadata.contract,
            )
        } else {
            let entry = index(index_path)?
                .into_iter()
                .find(|entry| entry.name == package)
                .ok_or_else(|| {
                    Error::Usage(format!(
                        "no package {package} in the index (`rustnative search` lists them)"
                    ))
                })?;
            let dependency = format!("{:?}", entry.version);
            (entry.name, dependency, entry.backends, entry.framework, entry.grants, entry.contract)
        };
    if let Some(why) = incompatible(&project_backends(Some(&project)), &backends, &framework) {
        return Err(Error::Usage(format!("{name} cannot be added: {why}")));
    }

    let manifest = project.root.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)
        .map_err(|cause| Error::Io { what: format!("read {}", manifest.display()), cause })?;
    let Some(updated) = with_dependency(&text, &name, &dependency)? else {
        println!("add: {name} is already a dependency");
        return Ok(());
    };
    if edits.write(&manifest, updated)? {
        println!(
            "add: {name} ({contract}) added; install it with `Services::install(&…, backend)`"
        );
    }
    if !grants.is_empty() {
        println!("add: it asks for these grants: {}", grants.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // L10-F28: the shapes a `Cargo.toml` can have.
    #[test]
    fn a_dependency_is_added_to_the_table_however_it_is_written() {
        for (before, after) in [
            ("[dependencies]\r\na = \"1\"\r\n", "[dependencies]\r\nnew = \"2\"\r\na = \"1\"\r\n"),
            (
                "[dependencies] # ours\na = \"1\"\n",
                "[dependencies] # ours\nnew = \"2\"\na = \"1\"\n",
            ),
            ("[ dependencies ]\n", "[ dependencies ]\nnew = \"2\"\n"),
            ("[dependencies]", "[dependencies]\nnew = \"2\"\n"),
            (
                "[package]\nname = \"p\"\n",
                "[package]\nname = \"p\"\n\n[dependencies]\nnew = \"2\"\n",
            ),
            (
                "[dev-dependencies]\nnew = \"1\"\n[dependencies.a]\nversion = \"1\"\n",
                "[dev-dependencies]\nnew = \"1\"\n[dependencies.a]\nversion = \"1\"\n\n[dependencies]\nnew = \"2\"\n",
            ),
            ("[package]\ndescription = '''\n[dependencies]\n'''\n[dependencies]\n", ""),
        ] {
            let done = with_dependency(before, "new", "\"2\"");
            if after.is_empty() {
                assert!(done.is_err(), "{before:?} is refused, not broken: {done:?}");
            } else {
                assert_eq!(done.unwrap().as_deref(), Some(after), "{before:?}");
            }
        }
        for there in [
            "[dependencies]\nnew=\"1\"\n",
            "[dependencies.new]\npath = \"x\"\n",
            "[dependencies]\n\"new\" = \"1\"\n",
            "[dependencies]\nother = { package = \"new\", version = \"1\" }\n",
        ] {
            assert_eq!(with_dependency(there, "new", "\"2\"").unwrap(), None, "{there:?}");
        }
        assert!(with_dependency("dependencies.a = \"1\"\n", "new", "\"2\"").is_err());
        assert!(with_dependency("not toml", "new", "\"2\"").is_err());
        assert!(with_dependency("", "two words", "\"2\"").is_err());
    }

    // L10-F19 (6)
    #[test]
    fn a_package_is_checked_against_the_project_s_own_backends() {
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<Vec<_>>();
        let package = names(&["windows", "linux"]);
        assert_eq!(incompatible(&names(&["linux"]), &package, ">=0.1"), None);
        let why = incompatible(&names(&["linux", "android"]), &package, ">=0.1").unwrap();
        assert!(why.contains("no code for the android backend"), "{why}");
        assert_eq!(project_backends(None), [std::env::consts::OS]);
    }

    // L5-F5: `>=x` was read as `>=0`, and the package was added.
    #[test]
    fn a_framework_range_that_cannot_be_read_is_said_before_anything_is_added() {
        let why = |range| incompatible(&[], &[], range);
        assert_eq!(why(">=0.1, <0.2"), None);
        for range in [">=x", "^x", ""] {
            let why = why(range).unwrap_or_default();
            assert!(why.contains(&format!("{range:?}")), "{range:?}: {why}");
        }
    }
}
