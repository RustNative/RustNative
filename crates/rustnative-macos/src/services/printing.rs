//! Printing, by Core Printing: the pages are drawn to a PDF file, which is
//! what every printer of the system's takes, and handed to the printer's
//! queue. No panel is shown.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;

use objc2_core_foundation::{CFArray, CFRetained, CFString, CFURL, CGPoint, CGRect, CGSize};
use rustnative_apple::services::{Paper, pdf};
use rustnative_core::ServiceError;
use rustnative_core::industrial::{PrintJob, PrintService};

/// The system's printers.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosPrinting;

/// A printer, a session, a page format, or print settings.
type Object = *const c_void;

/// `PMRect`, counted from the upper left corner.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct Edges {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn PMRelease(object: Object) -> i32;
    fn PMServerCreatePrinterList(server: Object, printers: *mut *const CFArray) -> i32;
    fn PMPrinterGetName(printer: Object) -> *const CFString;
    fn PMPrinterIsDefault(printer: Object) -> u8;
    fn PMCreateSession(session: *mut Object) -> i32;
    fn PMSessionSetCurrentPMPrinter(session: Object, printer: Object) -> i32;
    fn PMCreatePageFormat(format: *mut Object) -> i32;
    fn PMSessionDefaultPageFormat(session: Object, format: Object) -> i32;
    fn PMGetUnadjustedPaperRect(format: Object, edges: *mut Edges) -> i32;
    fn PMGetUnadjustedPageRect(format: Object, edges: *mut Edges) -> i32;
    fn PMCreatePrintSettings(settings: *mut Object) -> i32;
    fn PMSessionDefaultPrintSettings(session: Object, settings: Object) -> i32;
    fn PMPrintSettingsSetJobName(settings: Object, name: &CFString) -> i32;
    fn PMPrinterPrintWithFile(
        printer: Object,
        settings: Object,
        format: Object,
        kind: &CFString,
        file: &CFURL,
    ) -> i32;
}

fn checked(status: i32, what: &str) -> Result<(), ServiceError> {
    if status == 0 {
        return Ok(());
    }
    Err(ServiceError::new(format!("{what}: Core Printing answered {status}")))
}

/// An object that is let go of when it is dropped.
struct Held(Object);

impl Held {
    /// What `make` makes.
    fn by(
        make: unsafe extern "C" fn(*mut Object) -> i32,
        what: &str,
    ) -> Result<Self, ServiceError> {
        let mut object = ptr::null();
        // SAFETY: each of them puts an object of its own in the place given.
        checked(unsafe { make(&raw mut object) }, what)?;
        if object.is_null() { Err(ServiceError::new(what)) } else { Ok(Self(object)) }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: made by `by`, and let go of here alone.
        unsafe { PMRelease(self.0) };
    }
}

/// The system's printers, which live as long as this does.
struct Printers(Option<CFRetained<CFArray>>);

impl Printers {
    fn read() -> Result<Self, ServiceError> {
        let mut list = ptr::null();
        // SAFETY: no server is this Mac's own, and the list is put in the
        // place given.
        let status = unsafe { PMServerCreatePrinterList(ptr::null(), &raw mut list) };
        checked(status, "list the printers")?;
        let list = ptr::NonNull::new(list.cast_mut());
        // SAFETY: a list that was created for the caller.
        Ok(Self(list.map(|list| unsafe { CFRetained::from_raw(list) })))
    }

    /// Each with its name.
    fn iter(&self) -> impl Iterator<Item = (Object, String)> {
        let count = self.0.as_ref().map_or(0, |list| list.count());
        (0..count).filter_map(|index| {
            // SAFETY: an index in the list, whose printer and its name live as
            // long as it.
            let (printer, name) = unsafe {
                let printer = self.0.as_ref()?.value_at_index(index);
                (printer, PMPrinterGetName(printer).as_ref())
            };
            Some((printer, name?.to_string()))
        })
    }

    /// The one called `name`, or else the one that the person prints on.
    fn find(&self, name: Option<&str>) -> Result<Object, ServiceError> {
        let found = match name {
            Some(name) => self.iter().find(|(_, its)| its == name),
            // SAFETY: a printer of the list.
            None => self
                .iter()
                .find(|(printer, _)| unsafe { PMPrinterIsDefault(*printer) } != 0)
                .or_else(|| self.iter().next()),
        };
        found.map(|(printer, _)| printer).ok_or_else(|| match name {
            Some(name) => ServiceError::new(format!("there is no printer {name:?}")),
            None => ServiceError::new("this Mac has no printer"),
        })
    }
}

/// What a job is printed with: the paper of `printer`, or of the one that the
/// person prints on.
struct Setup {
    session: Held,
    format: Held,
}

impl Setup {
    fn of(printer: Option<Object>) -> Result<Self, ServiceError> {
        let session = Held::by(PMCreateSession, "start printing")?;
        if let Some(printer) = printer {
            // SAFETY: a session, and a printer of the list.
            let set = unsafe { PMSessionSetCurrentPMPrinter(session.0, printer) };
            checked(set, "choose the printer")?;
        }
        let format = Held::by(PMCreatePageFormat, "choose the paper")?;
        // SAFETY: a session, and the format made above.
        let set = unsafe { PMSessionDefaultPageFormat(session.0, format.0) };
        checked(set, "choose the paper")?;
        Ok(Self { session, format })
    }

    fn paper(&self) -> Result<Paper, ServiceError> {
        let (mut paper, mut page) = (Edges::default(), Edges::default());
        // SAFETY: a format that was filled in, and room for the edges.
        unsafe {
            checked(PMGetUnadjustedPaperRect(self.format.0, &raw mut paper), "measure the paper")?;
            checked(PMGetUnadjustedPageRect(self.format.0, &raw mut page), "measure the page")?;
        }
        Ok(paper_of(paper, page))
    }
}

/// The paper whose sheet has the edges `paper`, and what is printed on it
/// those of `page`.
fn paper_of(paper: Edges, page: Edges) -> Paper {
    let corner = CGPoint::new(page.left - paper.left, paper.bottom - page.bottom);
    Paper {
        size: CGSize::new(paper.right - paper.left, paper.bottom - paper.top),
        printable: CGRect::new(corner, CGSize::new(page.right - page.left, page.bottom - page.top)),
    }
}

/// A file that is removed when it is dropped.
struct Scratch(PathBuf);

impl Scratch {
    /// A new file with `bytes`, which nobody else can read.
    fn with(bytes: &[u8]) -> Result<Self, ServiceError> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let name = objc2_foundation::NSUUID::new().UUIDString();
        let path = std::env::temp_dir().join(format!("rustnative-{name}.pdf"));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(ServiceError::from_error)?;
        let scratch = Self(path);
        file.write_all(bytes).map_err(ServiceError::from_error)?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The system clears the folder too.
        drop(std::fs::remove_file(&self.0));
    }
}

impl PrintService for MacosPrinting {
    fn printers(&self) -> Result<Vec<String>, ServiceError> {
        Ok(Printers::read()?.iter().map(|(_, name)| name).collect())
    }

    fn print(&self, job: &PrintJob) -> Result<(), ServiceError> {
        // Without one a file has the paper that the person set.
        let printers = Printers::read()?;
        let printer = match (&job.output, &job.printer) {
            (Some(_), None) => None,
            (_, name) => Some(printers.find(name.as_deref())?),
        };
        let setup = Setup::of(printer)?;
        let file = pdf(&job.title, &job.pages, setup.paper()?)?;
        let Some(printer) = printer.filter(|_| job.output.is_none()) else {
            let Some(output) = &job.output else { return Ok(()) };
            return std::fs::write(output, file).map_err(|error| {
                ServiceError::new(format!("write the printed file: {error}")).with_source(error)
            });
        };
        let settings = Held::by(PMCreatePrintSettings, "set the job up")?;
        // SAFETY: a session, the settings made above, and a string.
        unsafe {
            let set = PMSessionDefaultPrintSettings(setup.session.0, settings.0);
            checked(set, "set the job up")?;
            let title = CFString::from_str(&job.title);
            checked(PMPrintSettingsSetJobName(settings.0, &title), "name the job")?;
        }
        let scratch = Scratch::with(&file)?;
        let url = CFURL::from_file_path(&scratch.0)
            .ok_or_else(|| ServiceError::new("the system does not take the file to print"))?;
        let kind = CFString::from_str("application/pdf");
        // SAFETY: a printer of the list, which still lives, and what was made
        // for it. The queue has a copy of the file when this returns.
        let status =
            unsafe { PMPrinterPrintWithFile(printer, settings.0, setup.format.0, &kind, &url) };
        checked(status, "print")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(output: Option<PathBuf>, printer: Option<&str>) -> PrintJob {
        PrintJob {
            title: "Report".into(),
            pages: vec![vec!["first page".into()], vec!["second page".into()]],
            printer: printer.map(str::to_owned),
            output,
        }
    }

    // No job is ever sent to a printer: it would come out on paper.
    #[test]
    fn a_job_prints_to_a_pdf_file_on_the_persons_paper() {
        let output =
            std::env::temp_dir().join(format!("rustnative-macos-{}.pdf", std::process::id()));
        MacosPrinting.print(&job(Some(output.clone()), None)).expect("written");
        let file = std::fs::read(&output).expect("a file");
        std::fs::remove_file(&output).expect("it goes");
        assert!(file.starts_with(b"%PDF"));
        let paper = Setup::of(None).expect("a paper").paper().expect("its size");
        assert!(paper.size.width > 50.0 && paper.size.height > 50.0, "{paper:?}");
        let CGRect { origin, size } = paper.printable;
        assert!(origin.x >= 0.0 && origin.y >= 0.0 && size.width > 0.0, "{paper:?}");
        assert!(origin.x + size.width <= paper.size.width, "{paper:?}");
    }

    #[test]
    fn a_printer_that_is_not_there_prints_nothing() {
        let names = MacosPrinting.printers().expect("listed");
        let nowhere = "a printer that is not there";
        assert!(!names.iter().any(|name| name == nowhere));
        let error = MacosPrinting.print(&job(None, Some(nowhere))).expect_err("no such printer");
        assert!(error.to_string().contains(nowhere), "{error}");
    }

    #[test]
    fn the_printers_edges_are_turned_to_the_papers_corner() {
        let paper = Edges { top: -18.0, left: -12.0, bottom: 824.0, right: 583.0 };
        let page = Edges { top: 0.0, left: 0.0, bottom: 800.0, right: 570.0 };
        let paper = paper_of(paper, page);
        assert_eq!(paper.size, CGSize::new(595.0, 842.0));
        let printable = CGRect::new(CGPoint::new(12.0, 24.0), CGSize::new(570.0, 800.0));
        assert_eq!(paper.printable, printable);
    }

    #[test]
    fn what_is_handed_to_a_printer_is_readable_by_nobody_else_and_is_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::with(b"x").expect("a file");
        let path = scratch.0.clone();
        let mode = std::fs::metadata(&path).expect("a file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        drop(scratch);
        assert!(!path.exists());
    }
}
