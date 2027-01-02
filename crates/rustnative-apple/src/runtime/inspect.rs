//! What the inspector is told of a window (`rustnative_core::inspect`), and
//! the overlay it draws over one.
//!
//! What realizes each node is the renderer's own table, so how the tree and
//! the views belong together is read, not worked out again.

use std::collections::HashMap;

use rustnative_core::inspect::{InspectBackend, Lifetimes, MapperEntry, RealizedObject, node_name};
use rustnative_core::{
    NodeId, PlatformCapabilities, Rect, StyleCapabilities, UnitMapping, WindowId,
};

use super::{Registry, Toolkit, WindowRuntime};
use crate::mappers::{MapperInfo, MapperTarget};

/// What a toolkit's view is, for the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    /// Its class.
    pub class: String,
    /// Its address.
    pub address: usize,
    /// Where it is in its container.
    pub rect: Option<Rect>,
}

/// What a backend can do, as it says itself.
#[derive(Debug)]
pub struct Tables {
    /// What it realizes.
    pub capabilities: PlatformCapabilities,
    /// What it shows of a style.
    pub styles: StyleCapabilities,
    /// What its units are.
    pub units: UnitMapping,
    /// What the application changed of its controls.
    pub mappers: Vec<MapperInfo>,
}

/// One window, answering for itself.
pub struct Inspected<'a, T: Toolkit> {
    /// The window.
    pub runtime: &'a WindowRuntime<T>,
    /// What made its views.
    pub toolkit: &'a T,
}

impl<T: Toolkit> std::fmt::Debug for Inspected<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inspected").field("runtime", &self.runtime).finish_non_exhaustive()
    }
}

impl<T: Toolkit> Inspected<'_, T> {
    /// Where every node is in the window, as its view is placed.
    fn window_rects(&self) -> HashMap<NodeId, Rect> {
        let objects = self.runtime.renderer.objects.iter();
        objects
            .inspect(|_| rustnative_core::perf::visit(1))
            .filter_map(|(id, object)| {
                Some((id, self.toolkit.rect_within(&self.runtime.root, object)?))
            })
            .collect()
    }
}

impl<T: Toolkit> InspectBackend for Inspected<'_, T> {
    fn name(&self) -> &'static str {
        T::NAME
    }

    fn realized(&self, window: WindowId) -> Vec<RealizedObject> {
        if window != self.runtime.id {
            return Vec::new();
        }
        let objects = self.runtime.renderer.objects.iter();
        let mut realized: Vec<_> = objects
            .map(|(id, object)| {
                let Described { class, address, rect } = self.toolkit.describe(object);
                RealizedObject {
                    node: node_name(id),
                    key: id.local_key(),
                    host_type: class,
                    handle: Some(format!("{address:#x}")),
                    rect: rect.map(|rect| [rect.x, rect.y, rect.width, rect.height]),
                }
            })
            .collect();
        realized.sort_by(|a, b| a.node.cmp(&b.node));
        realized
    }

    fn rects(&self, window: WindowId) -> Option<HashMap<NodeId, Rect>> {
        (window == self.runtime.id).then(|| self.runtime.renderer.layout_rects().clone())
    }

    fn lifetimes(&self) -> Lifetimes {
        let objects = &self.runtime.renderer.objects;
        Lifetimes {
            created: objects.created,
            destroyed: objects.destroyed,
            live: objects.created.saturating_sub(objects.destroyed),
            recent: Vec::new(),
        }
    }

    fn capabilities(&self) -> PlatformCapabilities {
        self.toolkit.tables().capabilities
    }

    fn style_capabilities(&self) -> StyleCapabilities {
        self.toolkit.tables().styles
    }

    fn unit_mapping(&self) -> Option<UnitMapping> {
        Some(self.toolkit.tables().units)
    }

    fn mappers(&self) -> Vec<MapperEntry> {
        let mappers = self.toolkit.tables().mappers.into_iter();
        mappers
            .map(|mapper| MapperEntry {
                target: match mapper.target {
                    MapperTarget::Kind(kind) => format!("every {kind:?}"),
                    MapperTarget::Key(key) => format!("the node `{key}`"),
                },
                property: format!("{:?}", mapper.property),
                mode: format!("{:?}", mapper.mode).to_lowercase(),
            })
            .collect()
    }
}

impl<T: Toolkit> Registry<T> {
    /// Answers what an inspector waits for of `window`. Whether it did.
    pub(super) fn inspect(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|runtime| {
            let inspected = Inspected { runtime, toolkit: &*self.toolkit };
            self.with_application(|application| application.poll_inspection(&inspected))
        })
    }

    /// Has the inspector's overlay over `window` be as the application has
    /// it: shown with what is there now, or gone.
    pub fn follow_overlay(&mut self, window: WindowId) {
        let Some(runtime) = self.windows.get(&window) else { return };
        // Asking every view where it is walks the whole tree: done only for
        // an overlay that is shown, which no places at all tell.
        let list = self
            .with_application(|application| application.overlay_draw_list(window, &HashMap::new()))
            .and_then(|_| {
                let rects = Inspected { runtime, toolkit: &*self.toolkit }.window_rects();
                self.with_application(|application| application.overlay_draw_list(window, &rects))
            });
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        match list {
            Some(list) => {
                let overlay =
                    self.toolkit.show_overlay(&runtime.root, runtime.overlay.as_ref(), &list);
                runtime.overlay = Some(overlay);
            }
            None => {
                if let Some(overlay) = runtime.overlay.take() {
                    self.toolkit.hide_overlay(&overlay);
                }
            }
        }
    }
}
