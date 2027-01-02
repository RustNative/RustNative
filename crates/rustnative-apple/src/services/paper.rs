//! Pages of text on sheets of paper, as a PDF file: what the system prints.

use std::ptr;

use objc2_core_foundation::{
    CFAttributedString, CFDictionary, CFMutableData, CFRange, CFRetained, CFString, CGPoint,
    CGRect, CGSize, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
use objc2_core_graphics::{
    CGContext, CGDataConsumer, CGPDFContextBeginPage, CGPDFContextClose, CGPDFContextCreate,
    CGPDFContextEndPage, CGPath, kCGPDFContextTitle,
};
use objc2_core_text::{CTFont, CTFontUIFontType, CTFrame, CTFramesetter, kCTFontAttributeName};
use rustnative_core::ServiceError;

/// The size of the text, in points.
const TEXT: f64 = 12.0;

/// The margin above and left of the text, inside what the printer can print
/// on. Below and right the text goes to the edge of that.
const MARGIN: f64 = 72.0;

/// A sheet of paper, in points from its lower left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paper {
    /// Its size.
    pub size: CGSize,
    /// What the printer can print on.
    pub printable: CGRect,
}

impl Paper {
    /// Where the text goes.
    fn text(&self) -> CGRect {
        let CGRect { origin, size } = self.printable;
        // A receipt has no room for the whole margin.
        let margin = |extent: f64| MARGIN.min(extent / 4.0);
        CGRect::new(
            CGPoint::new(origin.x + margin(size.width), origin.y),
            CGSize::new(size.width - margin(size.width), size.height - margin(size.height)),
        )
    }
}

/// A dictionary of one `key`.
///
/// # Safety
///
/// `value` is an object of Core Foundation's.
unsafe fn only<T>(key: &CFString, value: &T) -> Option<CFRetained<CFDictionary>> {
    let mut key: *const std::ffi::c_void = ptr::from_ref(key).cast();
    let mut value: *const std::ffi::c_void = ptr::from_ref(value).cast();
    // SAFETY: one key and one value, objects both (the caller's promise for
    // the second), which the dictionary retains through these callbacks.
    unsafe {
        CFDictionary::new(
            None,
            &raw mut key,
            &raw mut value,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    }
}

/// The lines of a page of the job, which go on in the next row where they are
/// wider than the paper, and on the next sheet where there are more.
struct Text {
    setter: CFRetained<CTFramesetter>,
    length: isize,
}

impl Text {
    fn of(lines: &[String]) -> Option<Self> {
        let text = CFString::from_str(&lines.join("\n"));
        let length = text.length();
        // SAFETY: a purpose of the framework's, a size, and no language.
        let font = unsafe { CTFont::new_ui_font_for_language(CTFontUIFontType::User, TEXT, None) }?;
        // SAFETY: the attribute is the framework's constant, and its value a
        // font.
        let attributes = unsafe { only(kCTFontAttributeName, &*font) }?;
        // SAFETY: a string and the attributes of its text.
        let text = unsafe { CFAttributedString::new(None, Some(&text), Some(&attributes)) }?;
        // SAFETY: the text made above.
        let setter = unsafe { CTFramesetter::with_attributed_string(&text) };
        Some(Self { setter, length })
    }

    /// The text from `start` on that fits in `area`, and where the next sheet
    /// starts if it is not all.
    fn fill(&self, start: isize, area: CGRect) -> (CFRetained<CTFrame>, Option<isize>) {
        // As much as there is, or `length` of it.
        let set = |length, area| {
            // SAFETY: the path is a rectangle, and no transform is given.
            let path = unsafe { CGPath::with_rect(area, ptr::null()) };
            // SAFETY: a range that begins in the text, or at its end.
            unsafe { self.setter.frame(CFRange { location: start, length }, &path, None) }
        };
        let mut frame = set(0, area);
        // SAFETY: a question to the frame.
        let mut shown = unsafe { frame.visible_string_range() }.length;
        if shown == 0 && start < self.length {
            // A row that is higher than the sheet has one to itself. How much
            // is in it is known once there is room.
            let room = CGSize::new(area.size.width, area.size.height + 10_000.0);
            let below = CGPoint::new(area.origin.x, area.origin.y - 10_000.0);
            let roomy = set(0, CGRect::new(below, room));
            // SAFETY: as above.
            let lines = unsafe { roomy.lines() };
            if lines.count() > 0 {
                // SAFETY: the first of a frame's lines, which the frame holds.
                let row = unsafe {
                    let row: *const objc2_core_text::CTLine = lines.value_at_index(0).cast();
                    (*row).string_range()
                };
                shown = row.length;
                frame = set(shown, CGRect::new(below, room));
            }
        }
        let next = start + shown;
        // Without the last condition a sheet that takes nothing has no end.
        (frame, (next < self.length && shown > 0).then_some(next))
    }
}

/// `pages` of lines of text as a PDF file on `paper`, called `title`. A page
/// without lines is an empty sheet, and so is a job without pages.
///
/// # Errors
///
/// The system made no file.
pub fn pdf(title: &str, pages: &[Vec<String>], paper: Paper) -> Result<Vec<u8>, ServiceError> {
    let failed = || ServiceError::new("the system could not draw the pages");
    let sheet = CGRect::new(CGPoint::new(0.0, 0.0), paper.size);
    let data = CFMutableData::new(None, 0).ok_or_else(failed)?;
    let consumer = CGDataConsumer::with_cf_data(Some(&data)).ok_or_else(failed)?;
    // SAFETY: the key is the framework's constant, and its value a string.
    let named = unsafe { only(kCGPDFContextTitle, &*CFString::from_str(title)) };
    // SAFETY: the size of a sheet, which is read before this returns.
    let context =
        unsafe { CGPDFContextCreate(Some(&consumer), &raw const sheet, named.as_deref()) }
            .ok_or_else(failed)?;
    let empty = [Vec::new()];
    let pages = if pages.is_empty() { &empty[..] } else { pages };
    for lines in pages {
        let text = Text::of(lines).ok_or_else(failed)?;
        let mut next = Some(0);
        while let Some(start) = next {
            // SAFETY: the context is a PDF's, and no page of it is open.
            unsafe { CGPDFContextBeginPage(Some(&context), None) };
            let (frame, rest) = text.fill(start, paper.text());
            draw(&frame, &context);
            CGPDFContextEndPage(Some(&context));
            next = rest;
        }
    }
    CGPDFContextClose(Some(&context));
    drop(context);
    Ok(data.to_vec())
}

fn draw(frame: &CTFrame, context: &CGContext) {
    // SAFETY: a context that draws.
    unsafe { frame.draw(context) };
}

#[cfg(test)]
mod tests {
    use std::ptr::NonNull;

    use objc2_core_graphics::{CGDataProvider, CGPDFDocument};
    use objc2_core_text::CTLine;

    use super::*;

    const A4: CGSize = CGSize { width: 595.0, height: 842.0 };

    fn whole(size: CGSize) -> Paper {
        Paper { size, printable: CGRect::new(CGPoint::new(0.0, 0.0), size) }
    }

    fn sheets_of(pdf: &[u8]) -> usize {
        let data = objc2_core_foundation::CFData::from_bytes(pdf);
        let provider = CGDataProvider::with_cf_data(Some(&data)).expect("a provider");
        let document = CGPDFDocument::with_provider(Some(&provider)).expect("a PDF file");
        CGPDFDocument::number_of_pages(Some(&document))
    }

    fn line(number: usize) -> String {
        format!("line {number}")
    }

    #[test]
    fn pages_come_as_they_are_and_what_does_not_fit_goes_on_on_the_next_sheet() {
        let count = |pages: &[Vec<String>]| sheets_of(&pdf("t", pages, whole(A4)).expect("a file"));
        assert_eq!(count(&[vec![line(1)], Vec::new(), vec![line(2)]]), 3);
        assert_eq!(count(&[]), 1, "an empty sheet");
        let long = count(&[(0..200).map(line).collect(), vec![line(200)]]);
        assert!((4..=12).contains(&long), "{long} sheets");
        let wide = count(&[vec!["word ".repeat(4_000)]]);
        assert!((3..=12).contains(&wide), "{wide} sheets");
    }

    /// Each row of `lines` in an area, sheet by sheet: its text, and where it
    /// begins, ends, and stands.
    fn rows(lines: &[String], area: CGRect) -> Vec<Vec<(String, f64, f64, f64)>> {
        let joined: Vec<u16> = lines.join("\n").encode_utf16().collect();
        let text = Text::of(lines).expect("a text");
        let mut sheets = Vec::new();
        let mut next = Some(0);
        while let Some(start) = next {
            let (frame, rest) = text.fill(start, area);
            // SAFETY: what the frame has, for as long as it lives, and room
            // for a place of each line.
            let (held, places) = unsafe {
                let held = frame.lines();
                let count = usize::try_from(held.count()).expect("a count");
                let mut places = vec![CGPoint::ZERO; count.max(1)];
                let first = NonNull::new(places.as_mut_ptr()).expect("room");
                frame.line_origins(CFRange { location: 0, length: 0 }, first);
                (held, places)
            };
            let sheet = (0..held.count()).zip(places).map(|(index, place)| {
                // SAFETY: a line of the frame's.
                let (range, width) = unsafe {
                    let line: *const CTLine = held.value_at_index(index).cast();
                    let mut edges = [0.0; 3];
                    let [up, down, lead] = &mut edges;
                    let width = (*line).typographic_bounds(up, down, lead);
                    ((*line).string_range(), width - (*line).trailing_whitespace_width())
                };
                let from = usize::try_from(range.location).expect("in the text");
                let to = from + usize::try_from(range.length).expect("a length");
                let text = String::from_utf16(&joined[from..to]).expect("whole letters");
                (text, place.x, place.x + width, place.y)
            });
            sheets.push(sheet.collect());
            next = rest;
        }
        sheets
    }

    #[test]
    fn every_row_of_a_page_is_on_one_sheet_and_inside_it() {
        let mut lines: Vec<String> = (0..60).map(line).collect();
        lines.insert(30, "a line of many words ".repeat(80));
        lines.insert(10, String::new());
        lines.insert(5, "Aa".repeat(300));
        lines.insert(3, "שורה בעברית ".repeat(30));
        let area = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(200.0, 300.0));
        let sheets = rows(&lines, area);
        assert!(sheets.len() > 4, "{}", sheets.len());
        let all: String = sheets.iter().flatten().map(|(text, ..)| text.as_str()).collect();
        assert_eq!(all, lines.join("\n"), "each of them once, and no hyphen");
        for sheet in &sheets {
            let mut last = 300.0;
            for (text, left, right, baseline) in sheet {
                assert!(*baseline < last && *baseline > 0.0, "{text:?} at {baseline}");
                assert!(*left >= -0.5 && *right <= 200.5, "{text:?} from {left} to {right}");
                last = *baseline;
            }
        }
        // A line of Hebrew begins at the right.
        let hebrew = sheets.iter().flatten().find(|(text, ..)| text.starts_with('ש'));
        assert!(hebrew.is_some_and(|(_, left, right, _)| *right > 199.0 && *left > 0.0));
    }

    #[test]
    fn a_row_that_is_higher_than_the_paper_has_a_sheet_to_itself() {
        let low = CGSize::new(200.0, 8.0);
        let pages = [vec!["a".to_owned(), "b".to_owned()]];
        assert_eq!(sheets_of(&pdf("t", &pages, whole(low)).expect("a file")), 2);
    }

    #[test]
    fn the_text_keeps_clear_of_what_the_printer_cannot_reach() {
        let printable = CGRect::new(CGPoint::new(18.0, 20.0), CGSize::new(560.0, 800.0));
        let text = Paper { size: A4, printable }.text();
        assert_eq!(text, CGRect::new(CGPoint::new(90.0, 20.0), CGSize::new(488.0, 728.0)));
        let receipt = whole(CGSize::new(80.0, 200.0)).text();
        assert_eq!(receipt, CGRect::new(CGPoint::new(20.0, 0.0), CGSize::new(60.0, 150.0)));
    }
}
