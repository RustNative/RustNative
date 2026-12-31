//! Printing and serial ports on Linux (`PLAN.md` Milestone 51): GTK's
//! print operation — CUPS's printers through GTK's print backends, the
//! same ones every GTK application's print dialog lists — and serial ports
//! through termios.

use std::os::fd::AsRawFd;

use gtk::pango;
use gtk::prelude::*;
use rustnative_core::ServiceError;
use rustnative_core::industrial::{
    PrintJob, PrintService, SerialPort, SerialService, SerialSettings,
};

use super::on_gtk_blocking;

/// GTK printing.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxPrinting;

/// The margin above and left of the text, inside what the printer can print
/// on. Below and right the text goes to the edge of that.
const MARGIN_POINTS: f64 = 72.0;

/// [`MARGIN_POINTS`] on paper `extent` long; a receipt has no room for that.
fn margin(extent: f64) -> f64 {
    MARGIN_POINTS.min(extent / 4.0)
}

/// Where a sheet starts in a page of the job: at which row of which line. A
/// line wider than the paper has more than one row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Start {
    line: usize,
    row: usize,
}

/// A length of Pango's, in points.
fn points(units: i32) -> f64 {
    f64::from(units) / f64::from(pango::SCALE)
}

/// Places the rows of `lines` from `from` on one below the other in `height`,
/// each through `draw` with its left end and its baseline, and says where the
/// next sheet starts when they do not all fit. A row higher than the sheet has
/// one to itself.
fn fill(
    layout: &pango::Layout,
    lines: &[String],
    from: Start,
    height: f64,
    mut draw: impl FnMut(&pango::LayoutLine, f64, f64),
) -> Option<Start> {
    let mut y = 0.0;
    for (line, text) in lines.iter().enumerate().skip(from.line) {
        // The same text is not broken again: a sheet may start within it.
        if layout.text() != text.as_str() {
            layout.set_text(text);
        }
        let mut rows = layout.iter();
        let mut row = 0;
        loop {
            if line > from.line || row >= from.row {
                let (_, extents) = rows.line_extents();
                let bottom = y + points(extents.height());
                if bottom > height && y > 0.0 {
                    return Some(Start { line, row });
                }
                if let Some(text) = rows.line_readonly() {
                    draw(&text, points(extents.x()), y + points(rows.baseline() - extents.y()));
                }
                y = bottom;
            }
            if !rows.next_line() {
                break;
            }
            row += 1;
        }
    }
    None
}

/// The sheets `pages` take with `height` for the text of each: the page of
/// the job, and where in it. A page without lines is an empty sheet.
fn sheets(layout: &pango::Layout, pages: &[Vec<String>], height: f64) -> Vec<(usize, Start)> {
    let mut sheets = Vec::new();
    for (page, lines) in pages.iter().enumerate() {
        let mut next = Some(Start::default());
        while let Some(start) = next {
            sheets.push((page, start));
            next = fill(layout, lines, start, height, |_, _, _| {});
        }
    }
    sheets
}

/// Has a line that is wider than `width` go on in the next row: after the last
/// space that fits (or where else Unicode lets a line end, as between two
/// Chinese characters), and within a word that is wider than the paper after
/// the last character that fits.
fn break_at(layout: &pango::Layout, width: f64) {
    #[expect(clippy::cast_possible_truncation, reason = "saturates: no paper is that wide")]
    layout.set_width((width * f64::from(pango::SCALE)) as i32);
    layout.set_wrap(pango::WrapMode::WordChar);
    // A hyphen that the job does not have would be read as part of a number
    // or an address.
    let attributes = pango::AttrList::new();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    layout.set_attributes(Some(&attributes));
}

/// The text of the lines, as wide as the paper leaves them.
fn text_layout(context: &gtk::PrintContext) -> pango::Layout {
    let layout = context.create_pango_layout();
    break_at(&layout, context.width() - margin(context.width()));
    layout
}

impl PrintService for LinuxPrinting {
    fn printers(&self) -> Result<Vec<String>, ServiceError> {
        on_gtk_blocking(|| {
            let names = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let found = std::sync::Arc::clone(&names);
            // `wait`: returns once every backend (CUPS, the file printer)
            // has listed its printers, so no other backend runs meanwhile;
            // GTK's binding asks for a closure that could cross threads.
            gtk::enumerate_printers(
                crate::gtk::callbacks::callback!(
                    @unbound "printer found",
                    None,
                    || false,
                    move |printer| {
                        found
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(printer.name().to_string());
                        false
                    }
                ),
                true,
            );
            Ok(std::mem::take(
                &mut *names.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            ))
        })
    }

    fn print(&self, job: &PrintJob) -> Result<(), ServiceError> {
        let job = job.clone();
        on_gtk_blocking(move || {
            let operation = gtk::PrintOperation::new();
            operation.set_job_name(&job.title);
            if let Some(printer) = &job.printer {
                let settings = gtk::PrintSettings::new();
                settings.set_printer(printer);
                operation.set_print_settings(Some(&settings));
            }
            let pages = std::rc::Rc::new(job.pages.clone());
            let plan = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            // Only now is the paper known, and with it how many sheets the
            // pages take.
            let (lines, planned) = (std::rc::Rc::clone(&pages), std::rc::Rc::clone(&plan));
            operation.connect_begin_print(crate::gtk::callbacks::callback!(
                "print begin",
                None,
                || (),
                move |operation, context| {
                    let height = context.height() - margin(context.height());
                    let sheets = sheets(&text_layout(context), &lines, height);
                    // A job without pages is an empty sheet.
                    operation.set_n_pages(i32::try_from(sheets.len().max(1)).unwrap_or(i32::MAX));
                    planned.replace(sheets);
                }
            ));
            operation.connect_draw_page(crate::gtk::callbacks::callback!(
                "print draw page",
                None,
                || (),
                move |_, context, sheet| {
                    let sheet = usize::try_from(sheet)
                        .ok()
                        .and_then(|sheet| plan.borrow().get(sheet).copied());
                    let Some((page, start)) = sheet else { return };
                    let cr = context.cairo_context();
                    let (left, top) = (margin(context.width()), margin(context.height()));
                    let height = context.height() - top;
                    fill(&text_layout(context), &pages[page], start, height, |row, x, baseline| {
                        cr.move_to(left + x, top + baseline);
                        pangocairo::functions::show_layout_line(&cr, row);
                    });
                }
            ));
            let action = if let Some(output) = &job.output {
                // A file instead of paper: GTK writes PDF.
                operation.set_export_filename(output);
                gtk::PrintOperationAction::Export
            } else {
                gtk::PrintOperationAction::Print
            };
            match operation.run(action, None::<&gtk::Window>) {
                Ok(gtk::PrintOperationResult::Error) | Err(_) => {
                    Err(ServiceError::new(format!("printing {:?} failed", job.title)))
                }
                Ok(gtk::PrintOperationResult::Cancel) => {
                    Err(ServiceError::new("printing was cancelled"))
                }
                Ok(_) => Ok(()),
            }
        })
    }
}

/// Serial ports through termios.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxSerial;

struct Port(std::fs::File);

impl SerialPort for Port {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ServiceError> {
        std::io::Write::write(&mut self.0, bytes).map_err(ServiceError::from_error)
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, ServiceError> {
        std::io::Read::read(&mut self.0, buffer).map_err(ServiceError::from_error)
    }
}

fn speed(baud: u32) -> Option<libc::speed_t> {
    Some(match baud {
        1200 => libc::B1200,
        2400 => libc::B2400,
        4800 => libc::B4800,
        9600 => libc::B9600,
        19_200 => libc::B19200,
        38_400 => libc::B38400,
        57_600 => libc::B57600,
        115_200 => libc::B115200,
        230_400 => libc::B230400,
        460_800 => libc::B460800,
        921_600 => libc::B921600,
        _ => return None,
    })
}

/// Raw mode with `settings`, reads waiting up to half a second (as on
/// Windows).
fn configure(file: &std::fs::File, settings: SerialSettings) -> Result<(), ServiceError> {
    let error = |what: &str| {
        let error = std::io::Error::last_os_error();
        ServiceError::new(format!("{what}: {error}")).with_source(error)
    };
    let speed = speed(settings.baud).ok_or_else(|| {
        ServiceError::new(format!("{} baud is not a standard rate", settings.baud))
    })?;
    // SAFETY: plain data, for which zeroes are valid, and an open descriptor
    // from which `tcgetattr` fills it.
    let current = unsafe {
        let mut options: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(file.as_raw_fd(), &raw mut options) == 0).then_some(options)
    };
    let mut options = current.ok_or_else(|| error("not a serial port"))?;
    // SAFETY: the structure `tcgetattr` filled.
    unsafe {
        libc::cfmakeraw(&raw mut options);
        libc::cfsetispeed(&raw mut options, speed);
        libc::cfsetospeed(&raw mut options, speed);
    }
    options.c_cflag &= !(libc::CSIZE | libc::CSTOPB | libc::PARENB | libc::PARODD);
    options.c_cflag |= libc::CLOCAL
        | libc::CREAD
        | match settings.data_bits {
            5 => libc::CS5,
            6 => libc::CS6,
            7 => libc::CS7,
            _ => libc::CS8,
        };
    if settings.two_stop_bits {
        options.c_cflag |= libc::CSTOPB;
    }
    if settings.even_parity {
        options.c_cflag |= libc::PARENB;
    }
    // A read returns what has arrived, or nothing after 0.5 s.
    options.c_cc[libc::VMIN] = 0;
    options.c_cc[libc::VTIME] = 5;
    // SAFETY: an open descriptor and a complete termios.
    if unsafe { libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, &raw const options) } != 0 {
        return Err(error("configure the port"));
    }
    Ok(())
}

impl SerialService for LinuxSerial {
    fn ports(&self) -> Result<Vec<String>, ServiceError> {
        // A tty with a device behind it is a real port (`ttyS0`, `ttyUSB0`,
        // `ttyACM0`); virtual consoles and pseudo-terminals have none. A
        // legacy `ttyS*` the kernel lists without hardware is filtered by
        // its UART type.
        let entries = std::fs::read_dir("/sys/class/tty").map_err(|error| {
            ServiceError::new(format!("list /sys/class/tty: {error}")).with_source(error)
        })?;
        let mut ports: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.path().join("device").exists())
            .filter(|entry| {
                std::fs::read_to_string(entry.path().join("type"))
                    .map_or(true, |kind| kind.trim() != "0")
            })
            .map(|entry| format!("/dev/{}", entry.file_name().to_string_lossy()))
            .collect();
        ports.sort();
        Ok(ports)
    }

    fn open(
        &self,
        port: &str,
        settings: SerialSettings,
    ) -> Result<Box<dyn SerialPort>, ServiceError> {
        use std::os::unix::fs::OpenOptionsExt as _;
        // A bare name (`ttyUSB0`) is under `/dev`.
        let path = if port.starts_with('/') { port.to_owned() } else { format!("/dev/{port}") };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(&path)
            .map_err(|failure| {
                ServiceError::new(format!("open {path}: {failure}")).with_source(failure)
            })?;
        configure(&file, settings)?;
        Ok(Box::new(Port(file)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_serial_port_is_configured_raw_and_carries_bytes_both_ways() {
        // A pseudo-terminal stands in for the device: the service opens the
        // follower side as it would `/dev/ttyUSB0`.
        // SAFETY: plain calls on the descriptor `posix_openpt` returns.
        let (leader, follower) = unsafe {
            let leader = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(leader >= 0 && libc::grantpt(leader) == 0 && libc::unlockpt(leader) == 0);
            let name =
                std::ffi::CStr::from_ptr(libc::ptsname(leader)).to_string_lossy().into_owned();
            (std::os::fd::FromRawFd::from_raw_fd(leader), name)
        };
        let mut leader: std::fs::File = leader;
        let mut port = LinuxSerial
            .open(&follower, SerialSettings { baud: 115_200, ..SerialSettings::default() })
            .expect("opens");
        port.write(b"ping").expect("writes");
        let mut buffer = [0_u8; 16];
        let read = std::io::Read::read(&mut leader, &mut buffer).expect("the device reads");
        assert_eq!(&buffer[..read], b"ping", "raw: no echo or translation");
        std::io::Write::write_all(&mut leader, b"pong\n").expect("the device writes");
        let read = port.read(&mut buffer).expect("reads");
        assert_eq!(&buffer[..read], b"pong\n", "raw: no line discipline");
        let started = std::time::Instant::now();
        assert_eq!(port.read(&mut buffer).expect("an empty read"), 0, "nothing arrived");
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(400),
            "waited for the timeout"
        );
        assert!(
            LinuxSerial
                .open(&follower, SerialSettings { baud: 1234, ..SerialSettings::default() })
                .is_err()
        );
        assert!(
            LinuxSerial.ports().expect("listed").iter().all(|port| port.starts_with("/dev/tty"))
        );
    }

    #[test]
    fn a_job_prints_to_a_pdf_file() {
        crate::gtk::testing::on_gtk(|| {
            let output =
                std::env::temp_dir().join(format!("rustnative-print-{}.pdf", std::process::id()));
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best-effort cleanup: the path may already be gone"
            )]
            let _ = std::fs::remove_file(&output);
            let job = PrintJob {
                title: "Report".into(),
                pages: vec![
                    vec!["first page".into()],
                    vec!["second page".into(), "line two".into()],
                ],
                printer: None,
                output: Some(output.clone()),
            };
            LinuxPrinting.print(&job).expect("exported");
            let pdf = std::fs::read(&output).expect("written");
            assert!(pdf.starts_with(b"%PDF"));
            // The page tree is compressed; an embedded font shows the text
            // was drawn.
            assert!(String::from_utf8_lossy(&pdf).contains("/Type /Font"), "text was drawn");
            LinuxPrinting.printers().expect("listed");
        });
    }

    /// How many sheets a PDF has. Cairo compresses its page tree, so its
    /// streams are read too.
    fn sheets_of(pdf: &[u8]) -> usize {
        let mut read = pdf.to_vec();
        let starts = pdf.windows(6).enumerate().filter(|(_, bytes)| *bytes == b"stream");
        for (start, _) in starts {
            let body = &pdf[start + 6..];
            let breaks = body.iter().take_while(|byte| matches!(byte, b'\r' | b'\n')).count();
            let packed =
                gtk::gio::MemoryInputStream::from_bytes(&gtk::glib::Bytes::from(&body[breaks..]));
            let unpack = gtk::gio::ZlibDecompressor::new(gtk::gio::ZlibCompressorFormat::Zlib);
            let stream = gtk::gio::ConverterInputStream::new(&packed, &unpack);
            // What is no such stream ends with an error.
            while let Ok(bytes) = stream.read_bytes(65_536, gtk::gio::Cancellable::NONE) {
                if bytes.is_empty() {
                    break;
                }
                read.extend_from_slice(&bytes);
            }
        }
        let text = String::from_utf8_lossy(&read);
        text.match_indices("/Type /Page")
            .filter(|(at, found)| {
                !text.get(at + found.len()..).is_some_and(|rest| rest.starts_with('s'))
            })
            .count()
    }

    // What did not fit on the paper was not printed: the job's pages were its
    // sheets, and nothing looked at how high and wide they are.
    #[test]
    fn a_page_longer_or_wider_than_the_paper_goes_on_on_the_next_sheet() {
        crate::gtk::testing::on_gtk(|| {
            let output =
                std::env::temp_dir().join(format!("rustnative-sheets-{}.pdf", std::process::id()));
            let printed = |pages: Vec<Vec<String>>| {
                let job = PrintJob {
                    title: "Report".into(),
                    pages,
                    printer: None,
                    output: Some(output.clone()),
                };
                LinuxPrinting.print(&job).expect("exported");
                let pdf = std::fs::read(&output).expect("written");
                std::fs::remove_file(&output).expect("it goes");
                sheets_of(&pdf)
            };
            let line = |number: usize| format!("line {number}");
            assert_eq!(printed(vec![vec![line(1)], Vec::new(), vec![line(2)]]), 3, "as they came");
            assert_eq!(printed(Vec::new()), 1, "an empty sheet");
            // Paper of A4 or Letter takes some fifty lines.
            let long = printed(vec![(0..200).map(line).collect(), vec![line(200)]]);
            assert!((4..=12).contains(&long), "{long} sheets");
            let wide = printed(vec![vec!["word ".repeat(4_000)]]);
            assert!((3..=12).contains(&wide), "{wide} sheets");
        });
    }

    #[test]
    fn a_wide_line_is_broken_after_a_space_and_a_wide_word_without_a_hyphen() {
        crate::gtk::testing::on_gtk(|| {
            let layout = gtk::Label::new(None).create_pango_layout(None);
            let rows = |line: &str| -> Vec<(String, f64)> {
                layout.set_text(line);
                (0..layout.line_count())
                    .map(|row| {
                        let row = layout.line_readonly(row).expect("a row");
                        let start = usize::try_from(row.start_index()).expect("in the text");
                        let end = start + usize::try_from(row.length()).expect("a length");
                        (
                            line.get(start..end).expect("whole letters").to_owned(),
                            points(row.extents().1.width()),
                        )
                    })
                    .collect()
            };
            let word = "Aa".repeat(100);
            let [(_, whole)] = rows(&word)[..] else { panic!("one row while it may be wide") };
            break_at(&layout, 200.0);
            let words = "some words ".repeat(20);
            let broken = rows(&words);
            assert!(broken.len() > 2, "{broken:?}");
            assert!(broken.iter().all(|(text, _)| text.ends_with(' ')), "{broken:?}");
            assert_eq!(broken.iter().map(|(text, _)| text.as_str()).collect::<String>(), words);
            let broken = rows(&word);
            assert!(broken.len() > 2, "{broken:?}");
            assert_eq!(broken.iter().map(|(text, _)| text.as_str()).collect::<String>(), word);
            // A hyphen is drawn and in no text: it makes its row wider.
            let together: f64 = broken.iter().map(|(_, width)| width).sum();
            #[expect(clippy::cast_precision_loss, reason = "a few rows")]
            let slack = broken.len() as f64;
            assert!((together - whole).abs() < slack, "{together} of {whole} in {slack} rows");
        });
    }

    #[test]
    fn every_row_of_a_page_is_on_one_sheet_and_inside_it() {
        crate::gtk::testing::on_gtk(|| {
            let layout = gtk::Label::new(None).create_pango_layout(None);
            break_at(&layout, 200.0);
            let mut lines: Vec<String> = (0..60).map(|number| format!("line {number}")).collect();
            lines.insert(30, "a line of many words ".repeat(80));
            lines.insert(10, String::new());
            lines.insert(5, "Aa".repeat(300));
            let rows: usize = lines
                .iter()
                .map(|line| {
                    layout.set_text(line);
                    usize::try_from(layout.line_count()).expect("a count")
                })
                .sum();
            assert!(rows > 100, "the long ones are broken: {rows}");
            let pages = [lines, Vec::new()];
            let sheets = sheets(&layout, &pages, 300.0);
            let mut placed = 0;
            for (index, (page, start)) in sheets.iter().enumerate() {
                let mut last = 0.0;
                let next = fill(&layout, &pages[*page], *start, 300.0, |row, x, baseline| {
                    placed += 1;
                    assert!(baseline > last && baseline < 300.0, "{baseline} after {last}");
                    last = baseline;
                    let right = x + points(row.extents().1.width());
                    assert!(right <= 200.5, "a row ends at {right}");
                });
                let follows = sheets.get(index + 1).filter(|(of, _)| of == page);
                assert_eq!(next, follows.map(|(_, start)| *start), "sheet {index}");
            }
            assert_eq!(placed, rows, "each of them once");
            assert_eq!(sheets.last(), Some(&(1, Start::default())), "the empty page");
            // Paper lower than a row still takes one row on each sheet.
            assert_eq!(super::sheets(&layout, &[vec!["a".into(), "b".into()]], 1.0).len(), 2);
        });
    }
}
