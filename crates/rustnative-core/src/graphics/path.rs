//! Arbitrary outlines: lines and Bézier curves, open or closed.

use std::sync::Arc;

use super::geometry::Vec2;

/// One step of a [`Path`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathSegment {
    /// Starts a new figure at a point, without drawing to it.
    MoveTo(Vec2),
    /// A straight line from the current point.
    LineTo(Vec2),
    /// A quadratic Bézier curve through one control point.
    QuadTo {
        /// The control point.
        control: Vec2,
        /// Where the curve ends.
        to: Vec2,
    },
    /// A cubic Bézier curve through two control points.
    CubicTo {
        /// The first control point.
        first: Vec2,
        /// The second control point.
        second: Vec2,
        /// Where the curve ends.
        to: Vec2,
    },
    /// Closes the current figure back to where it started. What is drawn
    /// after it without a [`Self::MoveTo`] starts there too.
    Close,
}

/// An outline built from [`PathSegment`]s, filled or stroked by a
/// [`super::DrawList`].
///
/// Cheap to clone: segments are shared, and copied only if a clone is then
/// extended.
///
/// Every figure in [`Path::segments`] starts with a [`PathSegment::MoveTo`]:
/// what is drawn after [`Path::close`] without one goes on from where the
/// closed figure started, and what is drawn in an empty path from `(0, 0)`,
/// and the path says so itself. So a backend has nothing to add, where each
/// graphics library has a rule of its own.
///
/// # Example
///
/// ```
/// use rustnative_core::Path;
///
/// // A triangle.
/// let triangle = Path::new().move_to(10.0, 0.0).line_to(20.0, 20.0).line_to(0.0, 20.0).close();
/// assert_eq!(triangle.segments().len(), 4);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Path {
    segments: Arc<Vec<PathSegment>>,
}

impl Path {
    /// An empty path.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn push(mut self, segment: PathSegment) -> Self {
        Arc::make_mut(&mut self.segments).push(segment);
        self
    }

    /// Whether a figure has begun that no [`Path::close`] has ended.
    fn in_figure(&self) -> bool {
        self.segments.last().is_some_and(|last| *last != PathSegment::Close)
    }

    /// Draws `segment`, in a new figure if none has begun.
    fn draw(self, segment: PathSegment) -> Self {
        if self.in_figure() {
            return self.push(segment);
        }
        let start = self.segments.iter().rev().find_map(|segment| match segment {
            PathSegment::MoveTo(start) => Some(*start),
            _ => None,
        });
        let start = start.unwrap_or_else(|| Vec2::new(0.0, 0.0));
        self.push(PathSegment::MoveTo(start)).push(segment)
    }

    /// Starts a new figure at `(x, y)`.
    #[must_use]
    pub fn move_to(self, x: f32, y: f32) -> Self {
        self.push(PathSegment::MoveTo(Vec2::new(x, y)))
    }

    /// A straight line to `(x, y)`.
    #[must_use]
    pub fn line_to(self, x: f32, y: f32) -> Self {
        self.draw(PathSegment::LineTo(Vec2::new(x, y)))
    }

    /// A quadratic curve to `(x, y)` bent toward `(cx, cy)`.
    #[must_use]
    pub fn quad_to(self, cx: f32, cy: f32, x: f32, y: f32) -> Self {
        self.draw(PathSegment::QuadTo { control: Vec2::new(cx, cy), to: Vec2::new(x, y) })
    }

    /// A cubic curve to `(x, y)` bent toward `(c1x, c1y)` then `(c2x, c2y)`.
    #[must_use]
    pub fn cubic_to(self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) -> Self {
        self.draw(PathSegment::CubicTo {
            first: Vec2::new(c1x, c1y),
            second: Vec2::new(c2x, c2y),
            to: Vec2::new(x, y),
        })
    }

    /// Closes the current figure, if one has begun.
    #[must_use]
    pub fn close(self) -> Self {
        if self.in_figure() { self.push(PathSegment::Close) } else { self }
    }

    /// The segments, in order.
    #[must_use]
    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_figure_says_where_it_starts() {
        let to = |x, y| PathSegment::MoveTo(Vec2::new(x, y));
        let line = |x, y| PathSegment::LineTo(Vec2::new(x, y));
        let close = PathSegment::Close;
        let path = Path::new().move_to(1.0, 2.0).line_to(3.0, 4.0).close();
        let first = [to(1.0, 2.0), line(3.0, 4.0), close];
        assert_eq!(path.clone().close().segments(), first, "nothing more to close");
        assert_eq!(
            path.clone().line_to(5.0, 6.0).line_to(7.0, 8.0).close().line_to(9.0, 0.0).segments(),
            [&first[..], &[to(1.0, 2.0), line(5.0, 6.0), line(7.0, 8.0), close]]
                .concat()
                .into_iter()
                .chain([to(1.0, 2.0), line(9.0, 0.0)])
                .collect::<Vec<_>>()
        );
        let curves =
            path.quad_to(1.0, 1.0, 2.0, 2.0).close().cubic_to(1.0, 1.0, 2.0, 2.0, 3.0, 3.0);
        let starts = curves.segments().iter().filter(|segment| **segment == to(1.0, 2.0));
        assert_eq!(starts.count(), 3);
        let bare = Path::new().close().line_to(5.0, 6.0);
        assert_eq!(bare.segments(), [to(0.0, 0.0), line(5.0, 6.0)]);
    }
}
