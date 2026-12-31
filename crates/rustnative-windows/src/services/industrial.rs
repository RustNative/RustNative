//! Printing and serial ports on Windows (`PLAN.md` Milestone 51): the
//! spooler through GDI (`StartDocW`), and COM ports through `std`'s files
//! and the communications API.

use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

use rustnative_core::ServiceError;
use rustnative_core::industrial::{
    PrintJob, PrintService, SerialPort, SerialService, SerialSettings,
};
use windows_sys::Win32::Devices::Communication::{
    COMMTIMEOUTS, DCB, GetCommState, SetCommState, SetCommTimeouts,
};
use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, GetDeviceCaps, GetTextExtentExPointW, HDC, HORZRES, TextOutW, VERTRES,
};
use windows_sys::Win32::Graphics::Printing::{
    EnumPrintersW, GetDefaultPrinterW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL,
    PRINTER_INFO_4W,
};
use windows_sys::Win32::Storage::Xps::{DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};

use crate::native::util::wide;

fn error(what: &str) -> ServiceError {
    let error = std::io::Error::last_os_error();
    ServiceError::new(format!("{what}: {error}")).with_source(error)
}

/// Windows printing.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsPrinting;

fn from_wide(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let text = windows::core::PCWSTR(pointer);
    // SAFETY: the spooler returns NUL-terminated strings inside the buffer
    // it filled, alive for the caller's use.
    String::from_utf16_lossy(unsafe { text.as_wide() })
}

/// Where the first row of a sheet begins, across and down, in dots.
const MARGIN: i32 = 200;

/// [`MARGIN`] on paper `extent` long; a receipt has no room for that.
fn margin(extent: i32) -> i32 {
    MARGIN.min(extent / 4)
}

/// From one row to the next.
const ROW: i32 = 120;
/// The longest text to measure at once, in units: Windows prints no more than
/// this and a space.
const LONGEST: usize = 8_191;

/// How many units of `text` go into `width` dots on `dc`, and how high it is.
fn measured(dc: HDC, text: &[u16], width: i32) -> (usize, i32) {
    let (mut fits, mut size) = (0, SIZE::default());
    let length = i32::try_from(text.len()).unwrap_or(0);
    // SAFETY: `text` is valid for its length, and both answers are written
    // before this returns; no width of each part is asked for.
    let known = unsafe {
        GetTextExtentExPointW(
            dc,
            text.as_ptr(),
            length,
            width,
            &raw mut fits,
            std::ptr::null_mut(),
            &raw mut size,
        )
    } != 0;
    // Not known: printed as it is.
    (if known { usize::try_from(fits).unwrap_or(0) } else { text.len() }, size.cy)
}

/// `line` in rows of which each fits, as `fits` counts the units that do:
/// broken after the last space that does, which stays in the upper row and may
/// itself lie beyond the edge, or else after the last whole character. (The
/// same on Android and GTK.)
fn rows(line: &str, fits: impl Fn(&[u16]) -> usize) -> Vec<Vec<u16>> {
    let units: Vec<u16> = line.encode_utf16().collect();
    let (mut rest, mut rows) = (units.as_slice(), Vec::new());
    loop {
        let most = rest.get(..LONGEST).unwrap_or(rest);
        let fit = fits(most).min(most.len());
        if fit == rest.len() {
            rows.push(rest.to_vec());
            return rows;
        }
        let space = rest.iter().take(fit + 1).rposition(|unit| *unit == u16::from(b' '));
        let end = space.map_or_else(
            || {
                let within =
                    |end: usize| rest.get(end).is_some_and(|unit| (0xDC00..0xE000).contains(unit));
                // At least a character, and both halves of one.
                match fit.max(1) {
                    1 if within(1) => 2,
                    end if within(end) => end - 1,
                    end => end,
                }
            },
            |space| space + 1,
        );
        let (row, after) = rest.split_at(end);
        rows.push(row.to_vec());
        if after.is_empty() {
            return rows;
        }
        rest = after;
    }
}

/// The sheets that `pages` take on paper whose printable height is `height`,
/// with text `text` high: for each, its rows with how far down they are. A
/// page begins a sheet and goes on on the next one where it is too long; one
/// without a line is an empty sheet, and so is a job without a page.
fn sheets(
    pages: &[Vec<String>],
    (height, text): (i32, i32),
    fits: impl Fn(&[u16]) -> usize,
) -> Vec<Vec<(i32, Vec<u16>)>> {
    let top = margin(height);
    let below = height.saturating_sub(top).saturating_sub(text);
    let room = if below < 0 { 1 } else { usize::try_from(below / ROW).unwrap_or(0) + 1 };
    let places = (0..).map(|row: i32| top.saturating_add(row.saturating_mul(ROW)));
    let mut sheets = Vec::new();
    for page in pages {
        let mut left = page.iter().flat_map(|line| rows(line, &fits)).peekable();
        loop {
            sheets.push(places.clone().zip(left.by_ref().take(room)).collect());
            if left.peek().is_none() {
                break;
            }
        }
    }
    if sheets.is_empty() {
        sheets.push(Vec::new());
    }
    sheets
}

impl PrintService for WindowsPrinting {
    fn printers(&self) -> Result<Vec<String>, ServiceError> {
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let (mut needed, mut count) = (0u32, 0u32);
        // SAFETY: a size query with no buffer.
        unsafe {
            EnumPrintersW(
                flags,
                std::ptr::null(),
                4,
                std::ptr::null_mut(),
                0,
                &raw mut needed,
                &raw mut count,
            )
        };
        let mut buffer = vec![0u64; usize::try_from(needed).unwrap_or(0).div_ceil(8)];
        // SAFETY: the buffer holds `needed` bytes, aligned for the structs.
        let ok = unsafe {
            EnumPrintersW(
                flags,
                std::ptr::null(),
                4,
                buffer.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
                &raw mut count,
            )
        } != 0;
        if !ok {
            return Err(error("EnumPrintersW"));
        }
        let infos = buffer.as_ptr().cast::<PRINTER_INFO_4W>();
        Ok((0..usize::try_from(count).unwrap_or(0))
            // SAFETY: the spooler wrote `count` records at the buffer's start.
            .map(|index| from_wide(unsafe { (*infos.add(index)).pPrinterName }))
            .collect())
    }

    fn print(&self, job: &PrintJob) -> Result<(), ServiceError> {
        let printer = if let Some(name) = &job.printer {
            name.clone()
        } else {
            let mut size = 256u32;
            let mut name = vec![0u16; 256];
            // SAFETY: a buffer of `size` characters.
            if unsafe { GetDefaultPrinterW(name.as_mut_ptr(), &raw mut size) } == 0 {
                return Err(ServiceError::new("there is no default printer"));
            }
            from_wide(name.as_ptr())
        };
        let (driver, device) = (wide("WINSPOOL"), wide(&printer));
        // SAFETY: NUL-terminated strings; no device mode.
        let dc = unsafe {
            CreateDCW(driver.as_ptr(), device.as_ptr(), std::ptr::null(), std::ptr::null())
        };
        if dc.is_null() {
            return Err(error(&format!("open printer {printer:?}")));
        }
        let title = wide(&job.title);
        let output = job.output.as_ref().map(|path| wide(path.as_os_str()));
        let info = DOCINFOW {
            cbSize: i32::try_from(std::mem::size_of::<DOCINFOW>()).unwrap_or(0),
            lpszDocName: title.as_ptr(),
            lpszOutput: output.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
            lpszDatatype: std::ptr::null(),
            fwType: 0,
        };
        let result = (|| {
            // SAFETY: a printer DC and a DOCINFOW whose strings outlive the call.
            if unsafe { StartDocW(dc, &raw const info) } <= 0 {
                return Err(error("StartDoc"));
            }
            // SAFETY: the printer's DC, asked for a number.
            let dots = |of| unsafe { GetDeviceCaps(dc, i32::try_from(of).unwrap_or(0)) };
            let (width, height) = (dots(HORZRES), dots(VERTRES));
            let left = margin(width);
            let paper = (height, measured(dc, &[u16::from(b' ')], width).1);
            let fits = |text: &[u16]| measured(dc, text, width - left).0;
            for sheet in sheets(&job.pages, paper, fits) {
                // SAFETY: an open document on this DC.
                if unsafe { StartPage(dc) } <= 0 {
                    return Err(error("StartPage"));
                }
                for (y, text) in sheet {
                    // SAFETY: `text` is valid for its length.
                    unsafe {
                        TextOutW(dc, left, y, text.as_ptr(), i32::try_from(text.len()).unwrap_or(0))
                    };
                }
                // SAFETY: the page started above.
                if unsafe { EndPage(dc) } <= 0 {
                    return Err(error("EndPage"));
                }
            }
            // SAFETY: the document started above.
            if unsafe { EndDoc(dc) } <= 0 {
                return Err(error("EndDoc"));
            }
            Ok(())
        })();
        // SAFETY: the DC this function created.
        unsafe { DeleteDC(dc) };
        result
    }
}

/// Windows COM ports.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsSerial;

struct Port(std::fs::File);

/// Opens the device `name` for this process alone, as a port must be.
fn open_port(name: &str, write: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(write).share_mode(0).open(format!(r"\\.\{name}"))
}

impl SerialPort for Port {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ServiceError> {
        std::io::Write::write(&mut self.0, bytes).map_err(ServiceError::from_error)
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, ServiceError> {
        std::io::Read::read(&mut self.0, buffer).map_err(ServiceError::from_error)
    }
}

impl SerialService for WindowsSerial {
    fn ports(&self) -> Result<Vec<String>, ServiceError> {
        // A port that opens is present; COM1–COM32 covers ordinary machines.
        Ok((1..=32)
            .map(|number| format!("COM{number}"))
            .filter(|name| {
                // One that is refused is another program's, and present.
                open_port(name, false)
                    .map_or_else(|error| error.raw_os_error() == Some(5), |_| true)
            })
            .collect())
    }

    fn open(
        &self,
        port: &str,
        settings: SerialSettings,
    ) -> Result<Box<dyn SerialPort>, ServiceError> {
        let file = open_port(port, true).map_err(|error| {
            ServiceError::new(format!("open {port}: {error}")).with_source(error)
        })?;
        let mut dcb = DCB {
            DCBlength: u32::try_from(std::mem::size_of::<DCB>()).unwrap_or(0),
            ..DCB::default()
        };
        let raw = file.as_raw_handle();
        // SAFETY: a comm handle and a DCB of the right size.
        if unsafe { GetCommState(raw, &raw mut dcb) } == 0 {
            return Err(error("GetCommState"));
        }
        dcb.BaudRate = settings.baud;
        dcb.ByteSize = settings.data_bits;
        dcb.StopBits = if settings.two_stop_bits { 2 } else { 0 };
        dcb.Parity = if settings.even_parity { 2 } else { 0 };
        let timeouts = COMMTIMEOUTS {
            ReadIntervalTimeout: 50,
            ReadTotalTimeoutMultiplier: 0,
            ReadTotalTimeoutConstant: 500,
            WriteTotalTimeoutMultiplier: 0,
            WriteTotalTimeoutConstant: 500,
        };
        // SAFETY: as above.
        let configured = unsafe { SetCommState(raw, &raw const dcb) } != 0;
        // SAFETY: a comm handle and a timeouts struct.
        if !configured || unsafe { SetCommTimeouts(raw, &raw const timeouts) } == 0 {
            return Err(error("configure the port"));
        }
        Ok(Box::new(Port(file)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paper with room for `units` in a row.
    fn room_for(units: usize) -> impl Fn(&[u16]) -> usize {
        move |text| text.len().min(units)
    }

    fn told(rows: &[Vec<u16>]) -> Vec<String> {
        rows.iter().map(|row| String::from_utf16(row).unwrap()).collect()
    }

    // Lines were placed ever further down, whatever the paper's length.
    #[test]
    fn a_page_longer_than_the_paper_goes_on_on_the_next_sheet() {
        let page = |lines: usize| (0..lines).map(|line| format!("line {line}")).collect::<Vec<_>>();
        // Letter at 600 dots an inch, a receipt, and a label.
        for (height, room) in [(6_600, 54), (1_000, 7), (100, 1)] {
            for lines in [1, room, room + 1, 3 * room, 200] {
                let pages = [page(lines), page(1)];
                let sheets = sheets(&pages, (height, 16), room_for(80));
                assert_eq!(sheets.len(), lines.div_ceil(room) + 1, "{lines} lines, {height} high");
                let printed: Vec<_> = sheets.iter().flatten().map(|(_, row)| row.clone()).collect();
                assert_eq!(told(&printed), pages.concat(), "every line once, in order");
                for sheet in &sheets {
                    assert_eq!(sheet.first().map(|(y, _)| *y), Some(margin(height)));
                    assert!(sheet.windows(2).all(|two| two[1].0 - two[0].0 == ROW));
                    let end = sheet.last().map_or(0, |(y, _)| y + 16);
                    assert!(end <= height, "{end} of {height}");
                }
            }
        }
        let count = |pages: &[Vec<String>]| sheets(pages, (6_600, 16), room_for(80)).len();
        assert_eq!(count(&[page(1), Vec::new(), page(1)]), 3, "an empty page stays");
        assert_eq!(count(&[]), 1);
        // A line in rows counts as many.
        assert_eq!(count(&[vec!["word ".repeat(16 * 54 + 1)]]), 2);
    }

    // What lay beyond the paper's right edge was lost.
    #[test]
    fn a_line_wider_than_the_paper_goes_on_in_the_next_row() {
        let of = |line: &str, units| told(&rows(line, room_for(units)));
        assert_eq!(of("", 5), [""]);
        assert_eq!(of("  a b", 5), ["  a b"], "it fits, spaces and all");
        assert_eq!(of("one two three", 7), ["one two ", "three"], "the space need not fit");
        assert_eq!(of("one two three", 6), ["one ", "two ", "three"]);
        assert_eq!(of("a wonderful b", 6), ["a ", "wonder", "ful b"]);
        assert_eq!(of("    indented", 3), ["    ", "ind", "ent", "ed"]);
        assert_eq!(of("one ", 3), ["one "], "no row for the space alone");
        // Both halves of a character stay together, also where neither fits.
        assert_eq!(of("a\u{1F600}\u{1F600}", 2), ["a", "\u{1F600}", "\u{1F600}"]);
        assert_eq!(of("\u{1F600}b", 0), ["\u{1F600}", "b"]);
        let most = "x".repeat(LONGEST);
        assert_eq!(
            of(&format!("{most}yy"), usize::MAX),
            [most.as_str(), "yy"],
            "all that prints at once"
        );
    }

    // The two answers of Windows, on a memory's DC instead of a printer's.
    #[test]
    fn windows_counts_what_fits() {
        use windows_sys::Win32::Graphics::Gdi::CreateCompatibleDC;

        // SAFETY: a DC of the screen's kind, for no window.
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        let text: Vec<u16> = "word ".repeat(50).encode_utf16().collect();
        let (all, height) = measured(dc, &text, i32::MAX);
        let (some, _) = measured(dc, &text, 100);
        // SAFETY: the DC made above.
        unsafe { DeleteDC(dc) };
        assert_eq!(all, text.len());
        assert!(height > 0);
        assert!((1..text.len()).contains(&some), "{some}");
    }
}
