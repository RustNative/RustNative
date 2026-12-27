//! A `.rsx` file lowered again after an edit, for `rustnative lsp`, which
//! needs the lowered text after every keystroke.
//!
//! [`compile`](crate::compile) reads the whole file, so what it costs grows
//! with the file. A [`Lowering`] keeps the file in pieces, cut where a line
//! starts after a top-level item, and reads again only the pieces an edit is
//! in. An edited piece is taken by itself only when that cannot be told from
//! reading the whole file: it lexes alone, ends with its line, and closes
//! every item it opens. One that does not end takes in the pieces after it
//! until it does; one with an open quote or comment is read with the whole
//! file. Either way the answer is the one `compile` gives.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::rsx_file::{
    CompileOptions, Edit, Reading, RsxError, RsxOutput, SourceMap, apply_edits, on_own_thread, read,
};

/// The mark some editors start a file with. The lexer skips it there, and
/// refuses it anywhere else.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// A lowered `.rsx` file that can be lowered again after an edit.
#[derive(Debug, Clone)]
pub struct Lowering {
    options: CompileOptions,
    /// The text it is the lowering of, which the pieces divide.
    source: String,
    pieces: Vec<Piece>,
}

/// Some whole lines of the text, and what they lower to.
#[derive(Debug, Clone)]
struct Piece {
    /// Its bytes in the text.
    len: usize,
    /// Its line ends: as many in the lowered text, where lines never move.
    lines: usize,
    code: String,
    /// As [`SourceMap::lines`], counted from the piece's first line.
    inserted: BTreeMap<usize, Vec<(usize, isize)>>,
    /// Whether it declares a module in another file. What that lowers to
    /// depends on the files there are, so it is read again every time.
    modules: bool,
}

/// The pieces with these numbers, and those that take their place.
type Replaced = (Range<usize>, Vec<Piece>);

impl Lowering {
    /// Lowers `source`.
    ///
    /// # Errors
    ///
    /// As [`compile`](crate::compile).
    pub fn new(source: &str, options: CompileOptions) -> Result<Self, Vec<RsxError>> {
        let pieces = on_own_thread(|| whole(source, &options))?;
        Ok(Self { options, source: source.to_owned(), pieces })
    }

    /// Lowers `source`, which is the text of before with an edit in it. On
    /// an error, this stays the lowering of the text of before.
    ///
    /// # Errors
    ///
    /// As [`compile`](crate::compile).
    pub fn update(&mut self, source: &str) -> Result<(), Vec<RsxError>> {
        let edited = on_own_thread(|| match self.edited(source) {
            Some(edited) => edited,
            None => Ok(vec![(0..self.pieces.len(), whole(source, &self.options)?)]),
        })?;
        // From the last, so that the numbers of those before it still hold.
        for (old, new) in edited.into_iter().rev() {
            self.pieces.splice(old, new);
        }
        source.clone_into(&mut self.source);
        Ok(())
    }

    /// What [`compile`](crate::compile) gives for the text.
    #[must_use]
    pub fn output(&self) -> RsxOutput {
        let mut code =
            String::with_capacity(self.pieces.iter().map(|piece| piece.code.len()).sum());
        let mut lines = BTreeMap::new();
        let mut above = 0;
        for piece in &self.pieces {
            code.push_str(&piece.code);
            lines.extend(piece.inserted.iter().map(|(line, at)| (above + line, at.clone())));
            above += piece.lines;
        }
        let source = self.options.source_path.display().to_string();
        RsxOutput { code, map: SourceMap { source, lines } }
    }

    /// The pieces to replace, in order, and by what; `None` when the edit
    /// cannot be read by itself.
    fn edited(&self, source: &str) -> Option<Result<Vec<Replaced>, Vec<RsxError>>> {
        // What the edit left alone at either end.
        let (old, new) = (self.source.as_bytes(), source.as_bytes());
        let same = |(old, new): &(&u8, &u8)| old == new;
        let before = old.iter().zip(new).take_while(same).count();
        let rest = old.get(before..)?.iter().rev().zip(new.get(before..)?.iter().rev());
        let edit_end = old.len() - rest.take_while(same).count();

        // The pieces it is in, those it only touches included.
        let mut touched: Option<(Range<usize>, Range<usize>, usize)> = None;
        let (mut start, mut above) = (0, 0);
        for (index, piece) in self.pieces.iter().enumerate() {
            let end = start + piece.len;
            if start <= edit_end && end >= before {
                let (pieces, bytes, _) = touched.get_or_insert((index..index, start..start, above));
                (pieces.end, bytes.end) = (index + 1, end);
            }
            (start, above) = (end, above + piece.lines);
        }
        let (mut pieces, mut bytes, above) = touched?;
        let moved = |error: RsxError| RsxError { line: error.line + above, ..error };
        let (text, reading) = loop {
            let last = pieces.end == self.pieces.len();
            let text = source.get(bytes.start..source.len() - (old.len() - bytes.end))?;
            if bytes.start > 0 && text.starts_with(BYTE_ORDER_MARK) {
                return None;
            }
            let ends = last || text.is_empty() || text.ends_with('\n');
            match read(text, &self.options) {
                Ok(reading) if ends && (last || reading.closed) => break (text, reading),
                Err(errors) if !errors.iter().all(|error| at_delimiter(text, error)) => {
                    return None;
                }
                Err(errors) if ends => {
                    return Some(Err(errors.into_iter().map(moved).collect()));
                }
                Ok(_) | Err(_) => {}
            }
            // An item without its end takes in what follows it: as many
            // pieces again, so that all the readings together cost no more
            // than about twice the last.
            for piece in self.pieces.iter().skip(pieces.end).take(pieces.len()) {
                (pieces.end, bytes.end) = (pieces.end + 1, bytes.end + piece.len);
            }
        };
        if !reading.errors.is_empty() {
            return Some(Err(reading.errors.into_iter().map(moved).collect()));
        }
        let mut out = vec![(pieces.clone(), divide(text, &reading, &self.options))];
        let mut start = 0;
        for (index, piece) in self.pieces.iter().enumerate() {
            let end = start + piece.len;
            if piece.modules && !pieces.contains(&index) {
                let text = self.source.get(start..end)?;
                let reading = read(text, &self.options).ok()?;
                out.push((index..index + 1, divide(text, &reading, &self.options)));
            }
            start = end;
        }
        out.sort_by_key(|(pieces, _)| pieces.start);
        Some(Ok(out))
    }
}

/// Whether `error`, for which `text` could not be read, is at a bracket: one
/// that is never closed, or that closes nothing. The other pieces close all
/// they open, so the whole file has that error too, and no other before it.
/// A quote or a comment without its end may find one further down.
fn at_delimiter(text: &str, error: &RsxError) -> bool {
    let line = error.line.checked_sub(1).and_then(|line| text.lines().nth(line));
    let at = line.and_then(|line| line.chars().nth(error.column.checked_sub(1)?));
    at.is_some_and(|at| "()[]{}".contains(at))
}

/// The pieces of the whole text `source`.
fn whole(source: &str, options: &CompileOptions) -> Result<Vec<Piece>, Vec<RsxError>> {
    let reading = read(source, options)?;
    if reading.errors.is_empty() {
        Ok(divide(source, &reading, options))
    } else {
        Err(reading.errors)
    }
}

/// The pieces of `text`, which was read as `reading`.
fn divide(text: &str, reading: &Reading, options: &CompileOptions) -> Vec<Piece> {
    let mut edits = reading.edits.as_slice();
    let mut start = 0;
    reading
        .cuts
        .iter()
        .copied()
        .chain([text.len()])
        .map(|end| {
            // The last piece has what is put in at the very end too.
            let (own, after) =
                edits.split_at(edits.partition_point(|edit| edit.start < end || end == text.len()));
            edits = after;
            let own: Vec<Edit> = own.iter().map(|edit| edit.back(start)).collect();
            // A cut is just past a line end, so there is always such a text.
            let text = text.get(start..end).unwrap_or_default();
            let output = apply_edits(text, &own, &options.source_path);
            let piece = Piece {
                len: end - start,
                lines: text.matches('\n').count(),
                code: output.code,
                inserted: output.map.lines,
                modules: reading.modules.iter().any(|at| (start..end).contains(at)),
            };
            start = end;
            piece
        })
        .collect()
}
