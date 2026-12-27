//! `rustnative build <platform> --release --pgo`: a profile-guided release
//! build from a scripted startup (`PLAN.md` Milestone 42, `C62-2`).
//!
//! 1. Build instrumented (`-Cprofile-generate`) into `target/pgo`, with
//!    `--cfg rustnative_scripted_startup`: any other release build ignores
//!    the variable of the next step.
//! 2. Run it once with `RUSTNATIVE_EXIT_AT=interactive`: the backend quits
//!    the moment the application becomes interactive, so the profile is
//!    exactly the startup path.
//! 3. Merge the raw profiles with `llvm-profdata` (the `llvm-tools` rustup
//!    component).
//! 4. Build the release with `-Cprofile-use`.
//!
//! Both builds keep the rustflags the project already has: the profile's
//! are added to what a plain `cargo build --release` would use.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::project::Project;
use crate::toolchain::cargo;

/// How long the scripted startup may take before it is abandoned.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

fn tool_output(tool: &'static str, command: &mut Command) -> Result<String> {
    let output = command
        .output()
        .map_err(|cause| crate::toolchain::start_error(tool, cargo::HINT, command, cause))?;
    if !output.status.success() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        return Err(Error::ToolFailed { tool, code: output.status.code() });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Where `llvm-profdata` is for a toolchain whose sysroot is `sysroot` and
/// host triple is `host`.
#[must_use]
pub fn profdata_path(sysroot: &Path, host: &str) -> PathBuf {
    sysroot
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(format!("llvm-profdata{}", std::env::consts::EXE_SUFFIX))
}

/// The active toolchain's `llvm-profdata`.
fn llvm_profdata() -> Result<PathBuf> {
    let sysroot = tool_output("rustc", Command::new("rustc").args(["--print", "sysroot"]))?;
    let version = tool_output("rustc", Command::new("rustc").arg("-vV"))?;
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap_or_default()
        .trim()
        .to_owned();
    let path = profdata_path(Path::new(sysroot.trim()), &host);
    if path.is_file() {
        Ok(path)
    } else {
        Err(Error::ToolMissing {
            tool: "llvm-profdata",
            hint: "a profile-guided build merges its profiles with the `llvm-tools` component: \
                   run `rustup component add llvm-tools`"
                .into(),
            cause: Some(format!("not found at {}", path.display())),
        })
    }
}

/// The probe crate's build script: Cargo hands a build script the rustflags
/// it settled on, from wherever they were configured.
const PROBE_BUILD_RS: &str = "fn main() -> std::io::Result<()> {
    let flags = std::env::var_os(\"CARGO_ENCODED_RUSTFLAGS\").unwrap_or_default();
    let out = std::env::var_os(\"RUSTNATIVE_FLAGS_OUT\").unwrap_or_default();
    std::fs::write(out, flags.into_encoded_bytes())
}
";

/// The rustflags a build in the folder `cargo` runs in would use, one per
/// element. Cargo takes them from one of four places (its own two variables, `[target]`,
/// `[build]`) and offers no command that prints the outcome, so an empty
/// crate in `scratch` is checked and its build script says.
fn effective_rustflags(mut cargo: Command, scratch: &Path) -> Result<Vec<String>> {
    let probe = scratch.join("rustflags-probe");
    crate::error::clear_directory(&probe)?;
    std::fs::create_dir_all(probe.join("src"))
        .map_err(|cause| Error::Io { what: format!("create {}", probe.display()), cause })?;
    // Its own workspace, so the project's is not asked to include it.
    crate::files::write(
        &probe.join("Cargo.toml"),
        "[package]\nname = \"rustflags-probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )?;
    crate::files::write(&probe.join("src/lib.rs"), "")?;
    crate::files::write(&probe.join("build.rs"), PROBE_BUILD_RS)?;
    let out = probe.join("flags");
    cargo::status(
        cargo
            .args(["check", "--quiet", "--release", "--offline", "--manifest-path"])
            .arg(probe.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(probe.join("target"))
            .env("RUSTNATIVE_FLAGS_OUT", &out),
    )?;
    let flags = std::fs::read_to_string(&out)
        .map_err(|cause| Error::Io { what: "read the project's rustflags".to_owned(), cause })?;
    Ok(flags.split('\u{1f}').filter(|flag| !flag.is_empty()).map(str::to_owned).collect())
}

/// The cfg that lets a release build end by itself (`rustnative-core`'s
/// `env.rs`).
const SCRIPTED_STARTUP: &str = "rustnative_scripted_startup";

/// The rustflags of the build that is run to be profiled, which alone can
/// be told to end once it is interactive.
fn instrumented_flags(flags: &[String], profiles: &Path) -> OsString {
    let scripted = [flags, &["--cfg".to_owned(), SCRIPTED_STARTUP.to_owned()]].concat();
    encoded(&scripted, "-Cprofile-generate=", profiles)
}

/// The rustflags of the build that ships.
fn shipped_flags(flags: &[String], merged: &Path) -> OsString {
    encoded(flags, "-Cprofile-use=", merged)
}

/// `flags` and then `option` with `path`, as `CARGO_ENCODED_RUSTFLAGS`
/// takes them: separated by a character no path has, so one with spaces
/// stays one flag.
fn encoded(flags: &[String], option: &str, path: &Path) -> OsString {
    let mut encoded = OsString::new();
    for flag in flags {
        encoded.push(flag);
        encoded.push("\u{1f}");
    }
    encoded.push(option);
    encoded.push(path);
    encoded
}

fn cargo_build(root: &Path, target_dir: &Path, rustflags: &OsStr) -> Result<()> {
    cargo::status(
        cargo::command()
            .current_dir(root)
            .args(["build", "--release", "--target-dir"])
            .arg(target_dir)
            .env("CARGO_ENCODED_RUSTFLAGS", rustflags),
    )
}

/// Runs the instrumented executable through its startup. A run that fails
/// leaves no profile, or half of one, so it fails the build.
fn scripted_startup(mut command: Command) -> Result<()> {
    let mut child = command
        .env("RUSTNATIVE_EXIT_AT", "interactive")
        .spawn()
        .map_err(|cause| Error::Io { what: "run the instrumented build".to_owned(), cause })?;
    let started = Instant::now();
    loop {
        let exited = child
            .try_wait()
            .map_err(|cause| Error::Io { what: "wait for the scripted startup".into(), cause })?;
        if let Some(status) = exited {
            return if status.success() {
                Ok(())
            } else {
                Err(Error::Failed(format!(
                    "the instrumented run failed ({status}), so there is no startup profile to build from"
                )))
            };
        }
        if started.elapsed() > STARTUP_TIMEOUT {
            #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
            let _ = child.kill();
            return Err(Error::Failed(format!(
                "the scripted startup did not become interactive within {}s",
                STARTUP_TIMEOUT.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Builds `project` profile-guided.
pub fn build(project: &Project) -> Result<()> {
    // Checked first, so a missing tool is not found after a long build.
    let profdata = llvm_profdata()?;
    let target = cargo::target_dir(&project.root)?;
    let pgo = target.join("pgo");
    let profiles = pgo.join("profiles");
    crate::error::clear_directory(&profiles)?;
    std::fs::create_dir_all(&profiles)
        .map_err(|cause| Error::Io { what: format!("create {}", profiles.display()), cause })?;

    let mut probe = cargo::command();
    probe.current_dir(&project.root);
    let flags = effective_rustflags(probe, &pgo)?;

    println!("pgo: instrumented build");
    cargo_build(&project.root, &pgo.join("instrumented"), &instrumented_flags(&flags, &profiles))?;
    let name = format!("{}{}", project.config.app.name, std::env::consts::EXE_SUFFIX);
    println!("pgo: scripted startup");
    scripted_startup(Command::new(pgo.join("instrumented").join("release").join(&name)))?;

    println!("pgo: merging profiles");
    let merged = pgo.join("merged.profdata");
    tool_output(
        "llvm-profdata",
        Command::new(&profdata).arg("merge").arg("-o").arg(&merged).arg(&profiles),
    )?;

    println!("pgo: optimized build");
    cargo_build(&project.root, &target, &shipped_flags(&flags, &merged))?;
    println!("pgo: built {}", target.join("release").join(name).display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llvm_profdata_is_looked_for_in_the_toolchain_s_own_bin_folder() {
        let path = profdata_path(Path::new("/toolchain"), "x86_64-pc-windows-msvc");
        let expected = Path::new("/toolchain/lib/rustlib/x86_64-pc-windows-msvc/bin");
        assert_eq!(path.parent(), Some(expected));
        assert!(
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("llvm-profdata"))
        );
    }

    // L10-F22
    #[test]
    fn a_profile_path_with_spaces_is_one_flag_after_the_project_s_own() {
        let flags = ["-Ctarget-cpu=native".to_owned(), "--cfg".to_owned(), "fast".to_owned()];
        let encoded = encoded(&flags, "-Cprofile-use=", Path::new("/my projects/app/merged"));
        let encoded = encoded.into_string().unwrap();
        assert_eq!(
            encoded.split('\u{1f}').collect::<Vec<_>>(),
            ["-Ctarget-cpu=native", "--cfg", "fast", "-Cprofile-use=/my projects/app/merged"]
        );
    }

    // L6-F23: the build that is profiled ends by itself, and the one that
    // ships cannot be made to. A name the core does not know would leave the
    // profiled one running until it is given up.
    #[test]
    fn only_the_build_that_is_profiled_can_be_told_to_end() {
        let flags = ["-Ctarget-cpu=native".to_owned()];
        let split = |encoded: OsString| {
            let encoded = encoded.into_string().unwrap();
            encoded.split('\u{1f}').map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(
            split(instrumented_flags(&flags, Path::new("/profiles"))),
            ["-Ctarget-cpu=native", "--cfg", SCRIPTED_STARTUP, "-Cprofile-generate=/profiles"]
        );
        assert_eq!(
            split(shipped_flags(&flags, Path::new("/merged"))),
            ["-Ctarget-cpu=native", "-Cprofile-use=/merged"]
        );
        let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rustnative-core/src/env.rs");
        let core = std::fs::read_to_string(core).unwrap();
        assert!(core.contains(&format!("cfg!({SCRIPTED_STARTUP})")), "the core reads this cfg");
    }

    // L10-F22: whatever Cargo would use, from a configuration file or from
    // either of its variables, is what the profile's flag is added to.
    #[test]
    fn the_project_s_own_rustflags_are_read_from_cargo() {
        let root = std::env::temp_dir().join(format!("rustnative pgo {}", std::process::id()));
        crate::error::clear_directory(&root).unwrap();
        std::fs::create_dir_all(root.join(".cargo")).unwrap();
        std::fs::write(
            root.join(".cargo/config.toml"),
            "[build]\nrustflags = [\"--cfg\", \"from_the_project\"]\n",
        )
        .unwrap();
        let cargo = || {
            let mut cargo = cargo::command();
            cargo
                .current_dir(&root)
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env_remove("CARGO_BUILD_RUSTFLAGS");
            cargo
        };
        let configured = effective_rustflags(cargo(), &root.join("scratch")).unwrap();
        assert_eq!(configured, ["--cfg", "from_the_project"]);
        let mut with_variable = cargo();
        with_variable.env("RUSTFLAGS", "--cfg from_the_shell");
        let shell = effective_rustflags(with_variable, &root.join("scratch")).unwrap();
        assert_eq!(shell, ["--cfg", "from_the_shell"], "Cargo's own precedence");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // L10-F22: a crash while profiling must not be merged and built from.
    #[test]
    fn an_instrumented_run_that_fails_fails_the_build() {
        let mut fails = cargo::command();
        fails.arg("--no-such-flag").stderr(std::process::Stdio::null());
        let error = scripted_startup(fails).unwrap_err();
        assert!(matches!(error, Error::Failed(_)), "{error:?}");
        let mut works = cargo::command();
        works.arg("--version").stdout(std::process::Stdio::null());
        scripted_startup(works).unwrap();
    }
}
