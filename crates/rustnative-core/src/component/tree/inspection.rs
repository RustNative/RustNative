//! What the inspector reads from, and edits through, a component tree
//! (`PLAN.md` Milestone 44).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::context::QueuedMessage;
use super::super::error::EditError;
use super::ComponentTree;
use crate::identity::{ComponentId, NodeId};
use crate::inspect::{ComponentInfo, PassInfo, RenderInfo};
use crate::wire::ComponentNames;

/// What `entry`'s component shows of its state. Looking at an application
/// must not fail it: a component that panics here shows nothing, and the
/// panic is said in the error log.
fn state_of(entry: &super::ComponentEntry) -> Option<serde_json::Value> {
    crate::panic::seen(entry.component.type_name(), || entry.component.inspect()).flatten()
}

impl ComponentTree {
    /// Every component, ordered by key path.
    #[must_use]
    pub fn inspect_components(&self) -> Vec<ComponentInfo> {
        let mut components: Vec<ComponentInfo> = self
            .components
            .iter()
            .map(|(id, entry)| ComponentInfo {
                id: id.get(),
                path: self.paths.get(id).cloned().unwrap_or_default(),
                type_name: entry.component.type_name().to_owned(),
                parent: self.parents.get(id).map(|parent| parent.get()),
                state: state_of(entry),
                tasks: entry.task_scope.task_count(),
            })
            .collect();
        components.sort_by(|a, b| a.path.cmp(&b.path));
        components
    }

    /// Each inspectable component's state, by key path.
    #[must_use]
    pub fn inspected_states(&self) -> BTreeMap<String, serde_json::Value> {
        self.components
            .iter()
            .filter_map(|(id, entry)| Some((self.paths.get(id)?.clone(), state_of(entry)?)))
            .collect()
    }

    /// The root component's key path: the window's state key (`main`, say).
    #[must_use]
    pub fn root_path(&self) -> &str {
        self.paths.get(&ComponentId::ROOT).map_or("", String::as_str)
    }

    /// Each inspectable component's state, by key path relative to the
    /// root (`""` for the root, `/child` below it) — how recordings name
    /// components, so a recording of one window replays in another whose
    /// state key is different.
    #[must_use]
    pub fn relative_states(&self) -> BTreeMap<String, serde_json::Value> {
        let root = self.root_path();
        self.inspected_states()
            .into_iter()
            .map(|(path, state)| (path.strip_prefix(root).unwrap_or(&path).to_owned(), state))
            .collect()
    }

    /// Sets `field` of the component at `path` to `value` through the
    /// message the component names for it ([`crate::Component::edit`]),
    /// delivered and rendered like any other message.
    ///
    /// # Errors
    ///
    /// No component has that path, or it does not make that field
    /// editable.
    pub fn edit_component(
        &mut self,
        path: &str,
        field: &str,
        value: &serde_json::Value,
    ) -> Result<(), EditError> {
        let id = self
            .component_at(path)
            .ok_or_else(|| EditError::NoComponent { path: path.to_owned() })?;
        let edit = || self.components.get(&id)?.component.edit(field, value);
        let message = crate::panic::catch(true, edit)
            .map_err(|payload| EditError::Panicked {
                path: path.to_owned(),
                field: field.to_owned(),
                message: crate::panic::spend(payload),
            })?
            .ok_or_else(|| EditError::NotEditable {
                path: path.to_owned(),
                field: field.to_owned(),
                value: value.clone(),
            })?;
        self.message_sink.borrow_mut().push_back(QueuedMessage {
            target: id,
            message: crate::panic::Kept::new("a message", message),
            priority: crate::scheduler::Priority::Normal,
            tracked: None,
        });
        self.drain_messages();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in `last_render_error`, which the host reads after the pass"
        )]
        let _ = self.render_pass(false);
        Ok(())
    }

    /// The component at key path `path`.
    #[must_use]
    pub fn component_at(&self, path: &str) -> Option<ComponentId> {
        self.paths.iter().find(|(_, candidate)| *candidate == path).map(|(id, _)| *id)
    }

    /// The key path of the component that rendered node `id`.
    #[must_use]
    pub fn node_component_path(&self, id: NodeId) -> Option<String> {
        self.paths.get(&id.owner().unwrap_or(ComponentId::ROOT)).cloned()
    }

    /// The component `above` renders that `below` is, or is inside of.
    #[must_use]
    pub fn child_above(&self, above: ComponentId, below: ComponentId) -> Option<ComponentId> {
        self.up_from(below).find(|id| self.parents.get(id) == Some(&above))
    }

    /// What the components `root` renders are called where another tree
    /// renders `root` too ([`ComponentNames`]).
    #[must_use]
    pub fn component_names(&self, root: ComponentId) -> ComponentNames {
        self.subtree_names([root]).remove(&root).unwrap_or_default()
    }

    /// [`Self::component_names`] of each of `roots`, but for one inside
    /// another: its components are the outer one's.
    #[must_use]
    pub fn subtree_names(
        &self,
        roots: impl IntoIterator<Item = ComponentId>,
    ) -> HashMap<ComponentId, ComponentNames> {
        let roots: HashSet<ComponentId> = roots.into_iter().collect();
        let mut below: HashMap<ComponentId, Vec<(ComponentId, &str)>> = HashMap::new();
        for (id, path) in &self.paths {
            let Some(root) = self.up_from(*id).filter(|id| roots.contains(id)).last() else {
                continue;
            };
            let above = self.paths.get(&root).map_or(0, String::len);
            below.entry(root).or_default().push((*id, path.get(above..).unwrap_or_default()));
        }
        below.into_iter().map(|(root, it)| (root, ComponentNames::below(it.into_iter()))).collect()
    }

    /// `id`, its parent, and so on to the root.
    fn up_from(&self, id: ComponentId) -> impl Iterator<Item = ComponentId> + '_ {
        std::iter::successors(Some(id), |id| self.parents.get(id).copied())
    }

    /// The node with key `key` — rendered by the component at `component`,
    /// when given — first in document order.
    #[must_use]
    pub fn find_node(&self, component: Option<&str>, key: &str) -> Option<NodeId> {
        let owner = match component {
            Some(path) => Some(self.component_at(path)?),
            None => None,
        };
        let mut found = None;
        self.root_view.as_ref()?.visit(&mut |node, _, _| {
            let id = node.id();
            if found.is_none()
                && id.local_key().as_deref() == Some(key)
                && owner.is_none_or(|owner| id.owner().unwrap_or(ComponentId::ROOT) == owner)
            {
                found = Some(id);
            }
        });
        found
    }

    /// What the most recent render pass did: who rendered and why, and who
    /// was skipped.
    #[must_use]
    pub fn last_pass(&self) -> PassInfo {
        let rendered: Vec<RenderInfo> = self
            .render_log
            .iter()
            .map(|record| RenderInfo {
                component: record.path.clone(),
                cause: record.cause.to_string(),
            })
            .collect();
        let mut skipped: Vec<String> = self
            .components
            .keys()
            .filter(|id| !self.render_log.iter().any(|record| record.component == **id))
            .filter_map(|id| self.paths.get(id).cloned())
            .collect();
        skipped.sort();
        PassInfo { rendered, skipped }
    }

    /// Replaces the message catalogues and re-renders exactly the
    /// components that show messages (those that read the locale).
    pub fn set_catalogues(&mut self, catalogues: std::sync::Arc<crate::i18n::Catalogues>) {
        let services = self.services.clone().with_catalogues(catalogues);
        self.services = crate::panic::Kept::new("the services", services);
        let locale = crate::environment::keys::LOCALE.name();
        let readers: Vec<ComponentId> = self
            .env_seen
            .iter()
            .filter(|(_, seen)| seen.contains_key(locale))
            .map(|(id, _)| *id)
            .collect();
        for id in readers {
            self.dirty.entry(id).or_insert(crate::component::RenderCause::Environment(locale));
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in `last_render_error`, which the host reads after the pass"
        )]
        let _ = self.render_pass(false);
    }

    /// What node `id`'s style conditions are evaluated against: its
    /// rendering component's environment.
    pub(crate) fn condition_env(&self, id: NodeId) -> rustnative_style::ConditionEnv {
        let owner = self.node_owners.get(&id).map(|(component, _)| *component);
        self.style_env(owner).condition
    }

    /// The last render's output as authored, before style resolution
    /// folded any declarations into it.
    pub(crate) fn authored_view(&self) -> Option<crate::node::Node> {
        self.unresolved_root.clone().or_else(|| self.root_view.clone())
    }
}
