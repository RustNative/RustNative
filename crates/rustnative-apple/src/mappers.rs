//! Per-property native mappers (`C24`): the escape hatch at the granularity
//! applications actually need, and the same contract as on every backend.
//!
//! Every property that a backend applies to a view goes through the mappers
//! for that `(node kind, property)`. The built-in one is the default; an
//! application may **extend** it (its function runs after the default, with
//! the view) or **replace** it (its function runs instead). A mapper is for
//! every node of a kind, or for the one node with a key.
//!
//! Each backend keeps a [`Mappers`] of its own kind of view on its main
//! thread.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{NodeKind, TreeNode};

/// A property the backend applies to views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MappedProperty {
    /// What the view shows: a caption, a field's text, a control's value and
    /// choices.
    Text,
    /// Font, colours, the box around it, and the pointer's shape over it.
    Style,
    /// What assistive technology is told of it.
    Accessibility,
    /// Shown or hidden.
    Visibility,
}

/// What a mapper applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MapperTarget {
    /// Every node of this kind.
    Kind(NodeKind),
    /// The one node created with this key.
    Key(String),
}

/// How a registered mapper relates to the built-in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MapperMode {
    /// Runs after the built-in mapper.
    Extend,
    /// Runs instead of the built-in mapper.
    Replace,
}

/// What a mapper is given.
#[derive(Debug)]
pub struct MapperContext<'a, V: ?Sized> {
    /// The system's view for the node: the one that has the keyboard and that
    /// assistive technology reads, where it is of several.
    pub view: &'a V,
    /// The node being applied, as the backend sees it.
    pub node: &'a TreeNode,
}

/// One active customization, for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapperInfo {
    /// What it applies to.
    pub target: MapperTarget,
    /// Which property.
    pub property: MappedProperty,
    /// Extend or replace.
    pub mode: MapperMode,
}

type MapperFn<V> = Rc<dyn Fn(&MapperContext<'_, V>)>;

struct Registration<V: ?Sized> {
    info: MapperInfo,
    mapper: MapperFn<V>,
}

/// The mappers of one thread, for views of class `V`.
pub struct Mappers<V: ?Sized> {
    registered: RefCell<Vec<Registration<V>>>,
}

impl<V: ?Sized> std::fmt::Debug for Mappers<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.active()).finish()
    }
}

impl<V: ?Sized> Default for Mappers<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: ?Sized> Mappers<V> {
    /// None yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { registered: RefCell::new(Vec::new()) }
    }

    /// Registers `mapper`. A later one for the same target, property, and
    /// mode takes the place of an earlier one.
    pub fn register(
        &self,
        target: MapperTarget,
        property: MappedProperty,
        mode: MapperMode,
        mapper: impl Fn(&MapperContext<'_, V>) + 'static,
    ) {
        let info = MapperInfo { target, property, mode };
        let mut registered = self.registered.borrow_mut();
        registered.retain(|existing| existing.info != info);
        registered.push(Registration { info, mapper: Rc::new(mapper) });
    }

    /// Removes every one.
    pub fn clear(&self) {
        self.registered.borrow_mut().clear();
    }

    /// Every one that is registered.
    #[must_use]
    pub fn active(&self) -> Vec<MapperInfo> {
        self.registered.borrow().iter().map(|it| it.info.clone()).collect()
    }

    /// Applies `property` to `view` for `node`: the replacement if one is
    /// registered, otherwise `built_in`; then every extension.
    pub fn apply(
        &self,
        view: &V,
        node: &TreeNode,
        property: MappedProperty,
        built_in: impl FnOnce(),
    ) {
        if self.registered.borrow().is_empty() {
            return built_in();
        }
        let context = MapperContext { view, node };
        match self.matching(node, property, MapperMode::Replace).first() {
            Some(replace) => replace(&context),
            None => built_in(),
        }
        for extend in self.matching(node, property, MapperMode::Extend) {
            extend(&context);
        }
    }

    /// Those that apply, in order. They are cloned out, as one may register
    /// another.
    fn matching(
        &self,
        node: &TreeNode,
        property: MappedProperty,
        mode: MapperMode,
    ) -> Vec<MapperFn<V>> {
        let key = node.id.local_key();
        let (mut kind, mut keyed) = (Vec::new(), Vec::new());
        let registered = self.registered.borrow();
        for it in registered.iter().filter(|it| it.info.property == property) {
            if it.info.mode != mode {
                continue;
            }
            match &it.info.target {
                MapperTarget::Kind(target) if *target == node.kind => {
                    kind.push(Rc::clone(&it.mapper));
                }
                MapperTarget::Key(target) if key.as_deref() == Some(target.as_str()) => {
                    keyed.push(Rc::clone(&it.mapper));
                }
                _ => {}
            }
        }
        // One for a key is more specific than one for a kind: it replaces in
        // its place, and extends after it.
        match mode {
            MapperMode::Replace => keyed.into_iter().chain(kind).take(1).collect(),
            MapperMode::Extend => kind.into_iter().chain(keyed).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::{Node, TreeSnapshot};

    use super::*;

    type Said = RefCell<Vec<&'static str>>;

    fn applied(mappers: &Mappers<Said>) -> Vec<&'static str> {
        let mut snapshot = TreeSnapshot::default();
        snapshot.update(&Node::button("go", "Go"), None).expect("a tree");
        let node = snapshot.nodes().next().expect("the button");
        let said = Said::default();
        mappers.apply(&said, node, MappedProperty::Text, || said.borrow_mut().push("built in"));
        said.into_inner()
    }

    fn says(word: &'static str) -> impl Fn(&MapperContext<'_, Said>) {
        move |context| context.view.borrow_mut().push(word)
    }

    #[test]
    fn a_key_replaces_before_its_kind_and_extends_after_it() {
        let mappers = Mappers::new();
        let (kind, key) = (MapperTarget::Kind(NodeKind::Button), MapperTarget::Key("go".into()));
        let (text, extend) = (MappedProperty::Text, MapperMode::Extend);
        assert_eq!(applied(&mappers), ["built in"]);
        mappers.register(key.clone(), text, extend, says("key"));
        mappers.register(kind.clone(), text, extend, says("kind"));
        mappers.register(kind.clone(), MappedProperty::Style, extend, says("another property"));
        mappers.register(MapperTarget::Key("other".into()), text, extend, says("another key"));
        assert_eq!(applied(&mappers), ["built in", "kind", "key"]);
        mappers.register(kind.clone(), text, extend, says("kind again"));
        assert_eq!(applied(&mappers), ["built in", "kind again", "key"]);
        mappers.register(kind, text, MapperMode::Replace, says("instead, by kind"));
        assert_eq!(applied(&mappers)[0], "instead, by kind");
        mappers.register(key, text, MapperMode::Replace, says("instead, by key"));
        assert_eq!(applied(&mappers), ["instead, by key", "kind again", "key"]);
        assert_eq!(mappers.active().len(), 6);
        mappers.clear();
        assert_eq!(applied(&mappers), ["built in"]);
    }
}
