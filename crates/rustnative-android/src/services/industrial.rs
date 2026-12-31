//! Printing and serial ports.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rustnative_core::ServiceError;
use rustnative_core::industrial::{
    PrintJob, PrintService, SerialPort, SerialService, SerialSettings,
};

use super::{cache_dir, checked, java};
use crate::jni_host::{Arg, Class};

/// Printing: the job laid out as a PDF (`PdfDocument`, A4), written to
/// `job.output` when it names a file, else handed to the print UI
/// (`PrintManager`), where the person picks a printer or saves a PDF. A line
/// wider than the paper is broken, and lines past its end go to another
/// sheet: nothing of the job is left out. A page of the job begins a sheet,
/// an empty one if it has no lines, as has a job without pages.
///
/// The print UI is started on Android's main thread, and the call returns once
/// it was: not to be made while the main thread waits for the caller.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidPrinting;

impl PrintService for AndroidPrinting {
    /// Android does not list printers to applications: its print UI finds
    /// them through the installed print services. So this is always an
    /// error, and `job.printer` is not consulted.
    fn printers(&self) -> Result<Vec<String>, ServiceError> {
        Err(ServiceError::unavailable("Android lists no printers to an application"))
    }

    fn print(&self, job: &PrintJob) -> Result<(), ServiceError> {
        let mut lines = Vec::new();
        let mut starts = Vec::new();
        for page in &job.pages {
            starts.push(i32::try_from(lines.len()).unwrap_or(i32::MAX));
            lines.extend(page.iter().cloned());
        }
        if starts.is_empty() {
            // A PDF without a sheet is none that opens.
            starts.push(0);
        }
        let Some(output) = &job.output else {
            let path = waiting(&cache_dir()?)?;
            let handed = write(&path, &lines, &starts).and_then(|()| {
                checked(java(
                    Class::Services,
                    "printPdf",
                    "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                    &[Arg::Str(&job.title), Arg::Str(&path.to_string_lossy())],
                )?)
            });
            if handed.is_err() {
                remove(&path);
            }
            return handed;
        };
        write(output, &lines, &starts)
    }
}

fn write(path: &Path, lines: &[String], starts: &[i32]) -> Result<(), ServiceError> {
    checked(java(
        Class::Services,
        "writePdf",
        "(Ljava/lang/String;[Ljava/lang/String;[I)Ljava/lang/String;",
        &[Arg::Str(&path.to_string_lossy()), Arg::Strs(lines), Arg::Ints(starts)],
    )?)
}

/// A new file for a job that waits for the print UI, which reads it only
/// once the person has chosen a printer, and removes it when it is done
/// with it (`RnServices.PdfAdapter`). The first of a process removes what
/// an ended one left.
fn waiting(cache: &Path) -> Result<PathBuf, ServiceError> {
    static JOBS: Mutex<u64> = Mutex::new(0);
    let directory = cache.join("rustnative-print");
    let mut jobs = JOBS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *jobs == 0 {
        for left in std::fs::read_dir(&directory).into_iter().flatten().flatten() {
            remove(&left.path());
        }
        std::fs::create_dir_all(&directory)
            .map_err(|error| ServiceError::new(format!("{}: {error}", directory.display())))?;
    }
    *jobs += 1;
    Ok(directory.join(format!("{jobs}.pdf")))
}

fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        rustnative_core::log::error(&format!("{}: {error}", path.display()));
    }
}

const NO_SERIAL: &str = "Android gives applications no serial ports: a USB serial adapter needs the USB host API \
     and a driver for its chip, which this backend does not include";

/// Serial ports: unavailable, saying why.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidSerial;

impl SerialService for AndroidSerial {
    fn ports(&self) -> Result<Vec<String>, ServiceError> {
        Err(ServiceError::unavailable(NO_SERIAL))
    }

    fn open(
        &self,
        _port: &str,
        _settings: SerialSettings,
    ) -> Result<Box<dyn SerialPort>, ServiceError> {
        Err(ServiceError::new(NO_SERIAL))
    }
}
