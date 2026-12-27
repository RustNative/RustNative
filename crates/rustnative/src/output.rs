//! This program's own output, kept out of the hands of what it starts.
//!
//! A program that reads what `rustnative` prints reads until every process
//! that holds the pipe is gone. Gradle leaves a daemon running for hours,
//! and on Windows a child holds every handle that may be inherited, our own
//! output among them, whatever its own output is: a build script that ran
//! `rustnative package android` and read its output waited for the daemon.

use std::fs::File;
use std::io::{ErrorKind, Result, Write};
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::Duration;

/// How often what a program printed is passed on.
const PASS_ON: Duration = Duration::from_millis(50);

/// Runs `command` as [`Command::status`] does, printing what it prints, but
/// only until it ends: a process it leaves running holds none of our output.
/// What it is given to print to are two files in `folder`, `stdout.log` and
/// `stderr.log`, which stay.
///
/// # Errors
///
/// The files could not be made, or the program not started or waited for.
pub fn status(command: &mut Command, folder: &Path) -> Result<ExitStatus> {
    keep_our_handles()?;
    let (out, mut printed) = log(&folder.join("stdout.log"))?;
    let (err, mut complained) = log(&folder.join("stderr.log"))?;
    let mut child = command.stdout(out).stderr(err).spawn()?;
    loop {
        // Asked before reading: once it has ended, all it wrote is there.
        let ended = child.try_wait()?;
        // Nobody may be reading our output any more; that ends no build.
        drop(pass_on(&mut printed, &mut std::io::stdout()));
        drop(pass_on(&mut complained, &mut std::io::stderr()));
        if let Some(status) = ended {
            return Ok(status);
        }
        std::thread::sleep(PASS_ON);
    }
}

/// Writes what was added to the file since the last time.
fn pass_on(from: &mut File, to: &mut impl Write) -> Result<()> {
    if std::io::copy(from, to)? > 0 {
        to.flush()?;
    }
    Ok(())
}

/// A new file at `path`, to write to and to read. Not the last one emptied: a
/// process an earlier run left may still hold that.
fn log(path: &Path) -> Result<(File, File)> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    Ok((File::create_new(path)?, File::open(path)?))
}

/// Has no program started from now on inherit our own output. One that is
/// given it as its output still gets it: that is a copy.
#[cfg(windows)]
fn keep_our_handles() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

    for handle in [std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
        // None: this program was started without an output.
        if handle.is_null() {
            continue;
        }
        // SAFETY: `handle` is this process's own standard handle, which
        // nothing closes; the call changes one flag of it.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Elsewhere a child holds only what it is given.
#[cfg(not(windows))]
#[expect(clippy::unnecessary_wraps, reason = "it can fail on Windows")]
fn keep_our_handles() -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Set for the process that takes the part of `rustnative`: its folder.
    const INNER: &str = "RUSTNATIVE_TEST_LEAVES_A_DAEMON";

    /// A program that prints on both outputs, leaves another running for a
    /// minute that holds what it was given, and fails.
    fn leaves_a_daemon() -> Command {
        let (shell, option, script) = if cfg!(windows) {
            ("cmd", "/c", "echo built& echo warned 1>&2& start /b ping -n 60 127.0.0.1& exit 3")
        } else {
            ("sh", "-c", "echo built; echo warned >&2; sleep 60 & exit 3")
        };
        let mut command = Command::new(shell);
        command.args([option, script]);
        command
    }

    // What `Gradle` does with its daemon.
    #[test]
    fn what_a_program_leaves_running_does_not_hold_our_output() {
        if std::env::var_os(INNER).is_some() {
            let folder = PathBuf::from(std::env::var_os(INNER).unwrap());
            // The second time, the first one's daemon still holds its files.
            for _ in 0..2 {
                let status = status(&mut leaves_a_daemon(), &folder).unwrap();
                println!("ended with {:?}", status.code());
            }
            return;
        }
        let folder = std::env::temp_dir().join(format!("rn-output-{}", std::process::id()));
        crate::error::clear_directory(&folder).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let begun = std::time::Instant::now();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("output::tests::what_a_program_leaves_running_does_not_hold_our_output")
            .env(INNER, &folder)
            .output()
            .unwrap();
        let took = begun.elapsed();
        let (out, err) =
            (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert_eq!(out.matches("built").count(), 2, "{out}\n{err}");
        assert_eq!(out.matches("ended with Some(3)").count(), 2, "{out}\n{err}");
        assert_eq!(err.matches("warned").count(), 2, "{out}\n{err}");
        assert!(took.as_secs() < 45, "it waited {took:?} for what was left running");
        // Not what was left running, which holds the files for a minute.
        drop(std::fs::remove_dir_all(&folder));
    }
}
