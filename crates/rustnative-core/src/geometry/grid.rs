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
//! natural size of what sits in that track alone, and a share of what a
//! child across several tracks still lacks), or [`Track::Fraction`] (a share
//! of the space left over, like CSS's `fr`). Rows beyond the declared ones
//! are `Auto`.

/// The size of one row or column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Track {
    /// Exactly this many pixels — never fewer than none, so a negative
    /// track is not representable (2026-12, `U37`: was `i32`, clamped at
    /// layout).
    Fixed(u32),
    /// As large as its content wants: what is in it alone, and a share of
    /// what a child across several tracks still lacks.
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
    /// The space between tracks; never negative, as in CSS.
    #[serde(with = "rustnative_types::as_i32")]
    pub gap: u32,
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
    pub const fn gap(mut self, gap: u32) -> Self {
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

/// A child along one axis of its grid.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spanning {
    /// Its first track.
    pub start: usize,
    /// How many tracks it covers.
    pub span: usize,
    /// How long it is with its margins.
    pub wanted: i32,
}

/// Sizes `count` tracks (those past `tracks` are `Auto`) around `children`
/// and `gap` as CSS does, in whole pixels:
///
/// - A `Fixed` track has its size, whatever is in it.
/// - An `Auto` track is as long as the longest child in it alone. Then the
///   children across two tracks share what they still lack among the `Auto`
///   ones they cover, equally: among those no child has sized yet if there
///   are any. Then the children across three, and so on. Children across
///   equally many are one step, so their order does not matter.
/// - `Fraction` tracks share what is left of `available`. With none
///   (measuring) they are as long as makes every child that covers one fit.
///   Such a child asks nothing of the `Auto` tracks it covers.
#[must_use]
pub(crate) fn size_tracks(
    tracks: &[Track],
    count: usize,
    mut children: Vec<Spanning>,
    gap: i32,
    available: Option<i32>,
) -> Vec<i32> {
    let track = |index: usize| tracks.get(index).copied().unwrap_or(Track::Auto);
    let covered = |child: &Spanning| {
        child.start.min(count)..child.start.saturating_add(child.span).min(count)
    };
    // What a child is longer than all it covers.
    let lack = |child: &Spanning, sizes: &[i32]| {
        let covered = &sizes[covered(child)];
        i64::from(child.wanted).saturating_sub(length(covered, gap))
    };
    let mut sizes = (0..count)
        .map(|index| match track(index) {
            Track::Fixed(size) => i32::try_from(size).unwrap_or(i32::MAX),
            Track::Auto | Track::Fraction(_) => 0,
        })
        .collect::<Vec<_>>();
    children.sort_by_key(|child| child.span);
    let mut grown = vec![false; count];
    for alike in children.chunk_by(|one, next| one.span == next.span) {
        let (before, grown_before) = (sizes.clone(), grown.clone());
        for child in alike.iter().filter(|child| !takes_fraction(tracks, child.start, child.span)) {
            let auto = || covered(child).filter(|index| track(*index) == Track::Auto);
            let new = auto().any(|index| !grown_before[index]);
            let takes = |index: usize| u32::from(!(new && grown_before[index]));
            let all = auto().map(|index| u64::from(takes(index))).sum();
            let mut shares = Shares::new(lack(child, &before), all);
            for index in auto() {
                let more = shares.next(takes(index));
                sizes[index] = sizes[index].max(before[index].saturating_add(more));
                grown[index] = true;
            }
        }
    }
    let share = |index: usize| match track(index) {
        Track::Fraction(share) => u32::from(share),
        Track::Fixed(_) | Track::Auto => 0,
    };
    let all = (0..count).map(|index| u64::from(share(index))).sum::<u64>();
    let left = available.map_or_else(
        || {
            // As long together as gives each child what it lacks.
            let together = |child: &Spanning| {
                let own = covered(child).map(|index| u128::from(share(index))).sum::<u128>();
                let lack = u128::try_from(lack(child, &sizes)).unwrap_or(0);
                (own > 0).then(|| (lack * u128::from(all)).div_ceil(own))
            };
            i64::try_from(children.iter().filter_map(together).max().unwrap_or(0))
                .unwrap_or(i64::MAX)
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
        .fold(i64::from(gap).saturating_mul(gaps), i64::saturating_add)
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

/// Whether the size of what covers `span` tracks from `start` can say
/// anything of theirs: of an `Auto` one, or of a `Fraction` while the grid is
/// `measuring` itself.
#[must_use]
pub(crate) fn follow_content(tracks: &[Track], start: usize, span: usize, measuring: bool) -> bool {
    if takes_fraction(tracks, start, span) {
        return measuring;
    }
    let end = start.saturating_add(span);
    end > tracks.len() || tracks[start..end].contains(&Track::Auto)
}

/// Whether one of `span` tracks from `start` takes a share of what is left.
fn takes_fraction(tracks: &[Track], start: usize, span: usize) -> bool {
    let covered = tracks.iter().skip(start).take(span);
    covered.into_iter().any(|track| matches!(track, Track::Fraction(share) if *share > 0))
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
        let tracks = [Track::Fixed(100), Track::Auto, Track::Fraction(1), Track::Fraction(3)];
        // 400 - 100 - 50 - 3 gaps of 10 = 220, shared 1:3.
        assert_eq!(sized(&tracks, 10, Some(400), &[(1, 1, 50)]), [100, 50, 55, 165]);
        // Nothing of what is left is lost to rounding.
        assert_eq!(sized(&[Track::Fraction(1); 3], 0, Some(100), &[]), [34, 33, 33]);
    }

    /// `tracks` around `children`: `(start, span, wanted)`.
    fn sized(
        tracks: &[Track],
        gap: i32,
        available: Option<i32>,
        children: &[(usize, usize, i32)],
    ) -> Vec<i32> {
        let children =
            children.iter().map(|&(start, span, wanted)| Spanning { start, span, wanted });
        size_tracks(tracks, tracks.len(), children.collect(), gap, available)
    }

    // L3-RP7: what lies across several tracks was left out of their size.
    // Each row is what Edge 159 answers for the same grid, in whole pixels.
    #[test]
    fn what_lies_across_auto_tracks_grows_them_by_exactly_what_it_lacks() {
        use Track::{Auto, Fixed};
        let auto = |gap, children: &[_]| sized(&[Auto; 3], gap, None, children);
        assert_eq!(auto(0, &[(0, 2, 200)]), [100, 100, 0]);
        assert_eq!(auto(8, &[(0, 2, 200)]), [96, 96, 0], "the gap counts");
        assert_eq!(auto(0, &[(0, 3, 101)]), [34, 34, 33], "33.7 each in a browser");
        assert_eq!(auto(0, &[(0, 1, 150), (0, 2, 100)]), [150, 0, 0], "it lacks nothing");
        // A track that nothing has sized yet comes first, also around one
        // that something of no size is in.
        assert_eq!(auto(0, &[(0, 1, 50), (0, 2, 200)]), [50, 150, 0]);
        assert_eq!(auto(0, &[(0, 1, 50), (0, 3, 200)]), [50, 75, 75]);
        assert_eq!(auto(0, &[(0, 1, 0), (0, 2, 200)]), [0, 200, 0]);
        assert_eq!(auto(0, &[(0, 1, 100), (0, 2, 50), (0, 3, 200)]), [100, 0, 100]);
        // Where all are sized, all take the same.
        assert_eq!(auto(0, &[(0, 1, 50), (1, 1, 10), (0, 2, 200)]), [120, 80, 0]);
        // A fixed track takes nothing.
        assert_eq!(sized(&[Fixed(50), Auto], 8, None, &[(0, 2, 200)]), [50, 142]);
        assert_eq!(sized(&[Fixed(50); 2], 0, None, &[(0, 2, 200)]), [50, 50]);
        // At the end of every coordinate.
        let far = [(0, 1, i32::MAX), (0, 2, i32::MAX)];
        assert_eq!(auto(i32::MAX, &far), [i32::MAX, 0, 0]);
        assert_eq!(sized(&[Fixed(u32::MAX), Auto], 1, None, &far), [i32::MAX, 0]);
    }

    #[test]
    fn what_covers_fewer_tracks_grows_them_first_in_whatever_order() {
        for (children, expected) in [
            ([(0, 2, 100), (0, 3, 130), (0, 1, 0)], [0, 100, 30]),
            ([(0, 2, 100), (1, 2, 60), (0, 3, 190)], [70, 70, 50]),
            ([(1, 1, 20), (0, 2, 100), (1, 2, 60)], [80, 20, 40]),
        ] {
            for turn in 0..3 {
                let mut children = children;
                children.rotate_left(turn);
                assert_eq!(sized(&[Track::Auto; 3], 0, None, &children), expected);
                children.swap(0, 1);
                assert_eq!(sized(&[Track::Auto; 3], 0, None, &children), expected);
            }
        }
    }

    // While a grid measures itself, its fractions are long enough for every
    // child to fit once they share just that length.
    #[test]
    fn measured_fractions_hold_what_covers_them() {
        use Track::{Auto, Fraction};
        let [one, three] = [Fraction(1), Fraction(3)];
        assert_eq!(sized(&[one, one], 0, None, &[(0, 2, 200)]), [100, 100]);
        assert_eq!(sized(&[one, three], 0, None, &[(0, 2, 200)]), [50, 150]);
        assert_eq!(sized(&[Auto, one], 0, None, &[(0, 2, 200)]), [0, 200]);
        assert_eq!(sized(&[Auto, one, three], 0, None, &[(0, 2, 100)]), [0, 100, 300]);
        assert_eq!(sized(&[one, one], 0, None, &[(0, 1, 100)]), [100, 100]);
        assert_eq!(sized(&[one, one], 0, None, &[(0, 1, 150), (0, 2, 200)]), [150, 150]);
        assert_eq!(sized(&[Auto, one], 0, Some(300), &[(0, 1, 40), (0, 2, 200)]), [40, 260]);
        assert_eq!(sized(&[Fraction(0), one], 0, None, &[(0, 1, 9), (0, 2, 7)]), [0, 7]);
        for shares in [[2, 3, 5], [7, 1, 65_535], [1, 1, 1]] {
            let tracks = shares.map(Fraction);
            for wanted in [1, 2, 99, 100, 101] {
                for (start, span) in [(0, 1), (1, 1), (2, 1), (0, 2), (1, 2), (0, 3)] {
                    let measured = sized(&tracks, 0, None, &[(start, span, wanted)]);
                    let placed = sized(&tracks, 0, Some(measured.iter().sum()), &[]);
                    assert_eq!(placed, measured);
                    let given = placed[start..start + span].iter().sum::<i32>();
                    assert!(given >= wanted, "{shares:?}: {given} of {wanted}");
                }
            }
        }
    }

    #[test]
    fn only_what_tracks_follow_is_measured() {
        use Track::{Auto, Fixed, Fraction};
        assert!(follow_content(&[Auto, Fixed(1)], 0, 2, false));
        assert!(follow_content(&[Fixed(1)], 0, 2, false), "a row past the declared is `Auto`");
        assert!(!follow_content(&[Fixed(1); 2], 0, 2, true));
        assert!(!follow_content(&[Auto, Fraction(1)], 0, 2, false));
        assert!(follow_content(&[Auto, Fraction(1)], 0, 2, true));
    }
}
