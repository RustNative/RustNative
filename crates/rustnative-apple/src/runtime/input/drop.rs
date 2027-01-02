//! What is dragged over the window: the nearest node under it that wants
//! drops hears of it, and its component says what a drop there would do.

use rustnative_core::{DragData, DropEffect, Event, InputInterest, NodeId, WindowId};

use super::super::{Registry, Toolkit};
use crate::Error;

impl<T: Toolkit> Registry<T> {
    /// What `data` would do if it were dropped at `at` in the root.
    ///
    /// # Errors
    ///
    /// What a component did with it could not be realized.
    pub fn dragged(
        &mut self,
        window: WindowId,
        at: (f64, f64),
        data: DragData,
    ) -> Result<DropEffect, Error> {
        let covered = self.is_covered(window);
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(DropEffect::None) };
        let under = runtime.node_at(at.0, at.1);
        let target = runtime.interested(under, InputInterest::wants_drop).filter(|_| !covered);
        let before = std::mem::replace(&mut runtime.input.dragged_over, target);
        runtime.input.drop_effect = DropEffect::None;
        if let Some(before) = before.filter(|before| Some(*before) != target) {
            self.dispatch(window, Event::DragLeave { target: before })?;
        }
        let Some(target) = target else { return Ok(DropEffect::None) };
        let position = self.place_in(window, target, at);
        self.dispatch(
            window,
            if before == Some(target) {
                Event::DragOver { target, data, position }
            } else {
                Event::DragEnter { target, data, position }
            },
        )?;
        Ok(self.windows.get(&window).map_or(DropEffect::None, |runtime| runtime.input.drop_effect))
    }

    /// What was dragged over the window left it, or was let go elsewhere.
    ///
    /// # Errors
    ///
    /// What a component did with it could not be realized.
    pub fn drag_left(&mut self, window: WindowId) -> Result<(), Error> {
        let over = self.windows.get_mut(&window).and_then(|it| it.input.dragged_over.take());
        over.map_or(Ok(()), |target| self.dispatch(window, Event::DragLeave { target }))
    }

    /// `data` is dropped at `at` in the root. Whether a node took it.
    ///
    /// # Errors
    ///
    /// What a component did with it could not be realized.
    pub fn dropped(
        &mut self,
        window: WindowId,
        at: (f64, f64),
        data: DragData,
    ) -> Result<bool, Error> {
        let over = self.windows.get_mut(&window).and_then(|it| it.input.dragged_over.take());
        let Some(target) = over else { return Ok(false) };
        if data.is_empty() || self.is_covered(window) {
            self.dispatch(window, Event::DragLeave { target })?;
            return Ok(false);
        }
        let position = self.place_in(window, target, at);
        self.dispatch(window, Event::Drop { target, data, position })?;
        Ok(true)
    }

    fn place_in(&self, window: WindowId, node: NodeId, at: (f64, f64)) -> rustnative_core::Point {
        self.windows
            .get(&window)
            .map_or(rustnative_core::Point::new(0, 0), |runtime| runtime.local(node, at.0, at.1))
    }
}
