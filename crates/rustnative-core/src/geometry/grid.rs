//! Grids (`PLAN.md` Milestone 48, `C18-1`): a container that places its
//! children in rows and columns, with each child's placement as typed
//! layout data the container owns.
//!
//! A grid is a [`crate::Node::grid`]: its tracks are a [`GridStyle`], and a
//! child says where it goes with [`crate::LayoutStyle::grid`] — the same
//! `LayoutStyle` every node has, so both syntaxes carry it
//! (`grid={GridPlacement::at(0, 1)}` in markup). A child without a
//! placement takes the next free cell, row by row.
//!
//! Tracks are [`Track::Fixed`] (pixels), [`Track::Auto`] (the largest
//! natural size of what sits in that track alone), or [`Track::Fraction`]
//! (a share of the space left over, like CSS's `fr`). Rows beyond the
//! declared ones are `Auto`.

/// The size of one row or column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Track {
    /// Exactly this many pixels — never fewer than none, so a negative
    /// track is not representable (2026-12, `U37`: was `i32`, clamped at
    /// layout).
    Fixed(u32),
    /// As large as its content wants.
    Auto,
    /// This many shares of the space the other tracks leave.
    Fraction(u16),
}

/// A grid's tracks, gap, and padding.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GridStyle {
    /// The columns, from the start edge.
    pub columns: Vec<Track>,
    /// The rows, from the top; rows past these are [`Track::Auto`].
    pub rows: Vec<Track>,
    /// The space between tracks.
    pub gap: i32,
    /// The space inside the grid's edges.
    pub padding: super::EdgeInsets,
}

impl GridStyle {
    /// A grid with `columns`.
    #[must_use]
    pub fn new(columns: impl IntoIterator<Item = Track>) -> Self {
        Self { columns: columns.into_iter().collect(), ..Self::default() }
    }

    /// With `rows`.
    #[must_use]
    pub fn rows(mut self, rows: impl IntoIterator<Item = Track>) -> Self {
        self.rows = rows.into_iter().collect();
        self
    }

    /// With `gap` between tracks.
    #[must_use]
    pub const fn gap(mut self, gap: i32) -> Self {
        self.gap = gap;
        self
    }

    /// With `padding`.
    #[must_use]
    pub const fn padding(mut self, padding: super::EdgeInsets) -> Self {
        self.padding = padding;
        self
    }
}

/// Where a child of a grid goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct GridPlacement {
    /// The first row it occupies. A grid has at most 10,000 rows: a later
    /// row is moved to the last one (where it may overlap what is there),
    /// and a span is cut to end there, so an index from data cannot decide
    /// how much memory layout takes.
    pub row: usize,
    /// The first column it occupies.
    pub column: usize,
    /// How many rows it spans (at least 1).
    pub row_span: usize,
    /// How many columns it spans (at least 1).
    pub column_span: usize,
}

impl GridPlacement {
    /// The cell at `row`, `column` (`row` at most 9,999; see
    /// [`GridPlacement::row`]).
    #[must_use]
    pub const fn at(row: usize, column: usize) -> Self {
        Self { row, column, row_span: 1, column_span: 1 }
    }

    /// Spanning `rows` rows and `columns` columns.
    #[must_use]
    pub const fn span(mut self, rows: usize, columns: usize) -> Self {
        self.row_span = if rows == 0 { 1 } else { rows };
        self.column_span = if columns == 0 { 1 } else { columns };
        self
    }

    /// Where this goes in a grid of `columns` columns (at least 1): on its
    /// last column at most, on its 10,000th row at most (see
    /// [`GridPlacement::row`]), and with each span cut to end there. Every
    /// layout places a child by this, the browser's too, so any numbers can
    /// be added up afterwards.
    #[must_use]
    pub fn within(self, columns: usize) -> Self {
        let columns = columns.max(1);
        let row = self.row.min(MAX_GRID_ROWS - 1);
        let column = self.column.min(columns - 1);
        Self {
            row,
            column,
            row_span: self.row_span.clamp(1, MAX_GRID_ROWS - row),
            column_span: self.column_span.clamp(1, columns - column),
        }
    }
}

/// The most rows an explicit [`GridPlacement`] can reach: a placement's row
/// and span are clamped so it ends by this row. The rows of a grid are
/// allocated up to the last one used, so an index taken from data
/// (`row: 1_000_000_000`) must not decide how much memory layout takes
/// (L3-F26). Children placed automatically after it still get rows of
/// their own.
pub(crate) const MAX_GRID_ROWS: usize = 10_000;

/// Where each child goes: explicit placements as given (clamped to the
/// columns and to [`MAX_GRID_ROWS`]), the rest in the next free cell, row
/// by row.
#[must_use]
pub(crate) fn place(columns: usize, placements: &[Option<GridPlacement>]) -> Vec<GridPlacement> {
    let columns = columns.max(1);
    let mut taken: Vec<Vec<bool>> = Vec::new();
    let occupy = |placement: &GridPlacement, taken: &mut Vec<Vec<bool>>| {
        for row in placement.row..placement.row + placement.row_span {
            while taken.len() <= row {
                taken.push(vec![false; columns]);
            }
            let end = (placement.column + placement.column_span).min(columns);
            for cell in taken[row].iter_mut().take(end).skip(placement.column) {
                *cell = true;
            }
        }
    };
    let mut placed = vec![None; placements.len()];
    for (index, placement) in placements.iter().enumerate() {
        if let Some(placement) = placement {
            let clamped = placement.within(columns);
            occupy(&clamped, &mut taken);
            placed[index] = Some(clamped);
        }
    }
    let mut cursor = 0_usize;
    for slot in &mut placed {
        if slot.is_some() {
            continue;
        }
        loop {
            let (row, column) = (cursor / columns, cursor % columns);
            cursor += 1;
            if taken.get(row).is_none_or(|cells| !cells[column]) {
                let placement = GridPlacement::at(row, column);
                occupy(&placement, &mut taken);
                *slot = Some(placement);
                break;
            }
        }
    }
    placed.into_iter().map(|slot| slot.unwrap_or(GridPlacement::at(0, 0))).collect()
}

/// Sizes `count` tracks (those past `tracks` are `Auto`) to fill `available`
/// minus the gaps: fixed first, then auto at `natural`, then fractions share
/// what is left, all of it. With no `available` (measuring), fractions are as
/// long as makes each fit what is in it, as CSS makes them.
#[must_use]
pub(crate) fn size_tracks(
    tracks: &[Track],
    count: usize,
    natural: &[i32],
    gap: i32,
    available: Option<i32>,
) -> Vec<i32> {
    let track = |index: usize| tracks.get(index).copied().unwrap_or(Track::Auto);
    let natural = |index: usize| natural.get(index).copied().unwrap_or(0);
    let mut sizes = (0..count)
        .map(|index| match track(index) {
            Track::Fixed(size) => i32::try_from(size).unwrap_or(i32::MAX),
            Track::Auto => natural(index),
            Track::Fraction(_) => 0,
        })
        .collect::<Vec<_>>();
    let share = |index: usize| match track(index) {
        Track::Fraction(share) => u32::from(share),
        Track::Fixed(_) | Track::Auto => 0,
    };
    let all = (0..count).map(|index| u64::from(share(index))).sum::<u64>();
    let left = available.map_or_else(
        || {
            // As long together as gives each what is in it.
            let together = |index: usize| {
                let wanted = u128::try_from(natural(index)).unwrap_or(0);
                let own = u128::from(share(index));
                (own > 0).then(|| (wanted * u128::from(all)).div_ceil(own))
            };
            i64::try_from((0..count).filter_map(together).max().unwrap_or(0)).unwrap_or(i64::MAX)
        },
        |available| i64::from(available).saturating_sub(length(&sizes, gap)),
    );
    let mut shares = Shares::new(left, all);
    for (index, size) in sizes.iter_mut().enumerate() {
        *size = size.saturating_add(shares.next(share(index)));
    }
    sizes
}

/// `sizes` and the gaps between them.
fn length(sizes: &[i32], gap: i32) -> i64 {
    let gaps = i64::try_from(sizes.len().saturating_sub(1)).unwrap_or(i64::MAX);
    sizes
        .iter()
        .map(|size| i64::from(*size))
        .fold(i64::from(gap.max(0)).saturating_mul(gaps), i64::saturating_add)
}

/// Divides a length in whole pixels, nothing left over. Neighbours are
/// together at least their part of it rounded down, so a length of which
/// their part is as long as a child holds that child.
struct Shares {
    length: u128,
    all: u128,
    counted: u128,
    given: u128,
}

impl Shares {
    /// `length` (nothing if below none) among `all` shares.
    fn new(length: i64, all: u64) -> Self {
        let length = u128::try_from(length).unwrap_or(0);
        Self { length, all: all.into(), counted: 0, given: 0 }
    }

    /// The part of the next `shares`.
    fn next(&mut self, shares: u32) -> i32 {
        if shares == 0 {
            return 0;
        }
        self.counted += u128::from(shares);
        let until = (self.length * self.counted).div_ceil(self.all.max(1));
        let part = until - self.given;
        self.given = until;
        i32::try_from(part).unwrap_or(i32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_fills_free_cells_row_by_row_around_explicit_ones() {
        let placed = place(
            2,
            &[
                Some(GridPlacement::at(0, 1)),
                None,
                None,
                Some(GridPlacement::at(1, 0).span(1, 2)),
                None,
            ],
        );
        assert_eq!(placed[1], GridPlacement::at(0, 0));
        assert_eq!(placed[2], GridPlacement::at(2, 0), "row 1 is taken by the span");
        assert_eq!(placed[4], GridPlacement::at(2, 1));
    }

    // L3-F26: a placement from data cannot make the grid allocate a row
    // per unit of its index, or overflow adding its span.
    #[test]
    fn a_placement_far_down_the_grid_is_clamped_not_allocated() {
        let far =
            GridPlacement { row: 1_000_000_000, column: 0, row_span: usize::MAX, column_span: 1 };
        // Rows are allocated up to the last one of a placement returned here.
        let placed = place(2, &[Some(far), None]);
        assert_eq!(placed[0].row, MAX_GRID_ROWS - 1);
        assert_eq!(placed[0].row_span, 1);
        assert_eq!(placed[1], GridPlacement::at(0, 0), "the rest still fill from the top");
    }

    #[test]
    fn a_placement_from_data_ends_within_its_grid() {
        for number in [0, 1, 4, 9_999, 10_000, usize::MAX] {
            for columns in [0, 1, 4, usize::MAX] {
                let any = GridPlacement {
                    row: number,
                    column: number,
                    row_span: number,
                    column_span: number,
                };
                let within = any.within(columns);
                assert!(within.row_span > 0 && within.column_span > 0);
                assert!(within.row + within.row_span <= MAX_GRID_ROWS, "{within:?}");
                assert!(within.column + within.column_span <= columns.max(1), "{within:?}");
                assert_eq!(within.within(columns), within);
            }
        }
        let inside = GridPlacement::at(2, 1).span(3, 2);
        assert_eq!(inside.within(3), inside, "one that fits is left as it is");
    }

    #[test]
    fn fractions_share_what_fixed_and_auto_tracks_leave() {
        let sizes = size_tracks(
            &[Track::Fixed(100), Track::Auto, Track::Fraction(1), Track::Fraction(3)],
            4,
            &[0, 50, 0, 0],
            10,
            Some(400),
        );
        // 400 - 100 - 50 - 3 gaps of 10 = 220, shared 1:3.
        assert_eq!(sizes, vec![100, 50, 55, 165]);
        // Nothing of what is left is lost to rounding.
        assert_eq!(size_tracks(&[Track::Fraction(1); 3], 3, &[], 0, Some(100)), [34, 33, 33]);
    }

    // While a grid measures itself, its fractions are long enough for each to
    // hold what is in it once they share just that length.
    #[test]
    fn measured_fractions_hold_what_is_in_them() {
        let one = Track::Fraction(1);
        assert_eq!(size_tracks(&[one, one], 2, &[100, 0], 0, None), [100, 100]);
        assert_eq!(size_tracks(&[one, Track::Fraction(3)], 2, &[100, 50], 0, None), [100, 300]);
        assert_eq!(size_tracks(&[Track::Auto, one], 2, &[40, 30], 8, None), [40, 30]);
        for shares in [[2, 3, 5], [7, 1, 65_535], [1, 1, 1]] {
            let tracks = shares.map(Track::Fraction);
            for natural in [[1, 0, 0], [0, 99, 0], [0, 7, 101], [33, 34, 35]] {
                let measured = size_tracks(&tracks, 3, &natural, 0, None);
                let whole = measured.iter().sum();
                assert_eq!(size_tracks(&tracks, 3, &[], 0, Some(whole)), measured);
                let fits = measured.iter().zip(natural).all(|(size, wanted)| *size >= wanted);
                assert!(fits, "{shares:?}: {measured:?} around {natural:?}");
            }
        }
    }
}
