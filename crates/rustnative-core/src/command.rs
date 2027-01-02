//! The command model (`C20`): an action with identity, bound everywhere.
//!
//! A command is declared once — its label, icon, shortcut, and whether it
//! is enabled or checked right now — by the component that can perform it
//! ([`crate::ComponentContext::command`]). Menus ([`crate::MenuItem::command`]),
//! buttons ([`crate::Node::with_command`]), keyboard shortcuts, and host
//! surfaces bind to it by [`CommandId`]. So a disabled command is disabled
//! everywhere at once, a menu shows the shortcut that actually works, and
//! invoking it from any of them delivers the same [`crate::Event::Command`]
//! to the same component.
//!
//! When several components declare the same command — a "Copy" in each of
//! two editors — the invocation is routed through the focus chain, as every
//! desktop host routes it: the component owning the focused node, then its
//! ancestors, then (if none of them declares it) the first declarer in
//! tree order — where its output sits in the window's view, so a parent
//! before its descendants and siblings as they appear — whichever
//! rendered last. A control bound to a command shows the state of the
//! declaration it invokes, and no other's.
//!
//! A shortcut is one more way to do what a control does, never a way round
//! it (`L9-F3`). The declaration a key press reaches answers its shortcut
//!
//! - while one of the controls that invoke it could be used now, where
//!   there are any: a node bound to it that is neither disabled nor hidden
//!   ([`crate::Node::hidden`]), itself or through a container, or an enabled
//!   item of the window's menu; and none can while another window is modal to
//!   theirs. A style that hides a control (`hidden md:flex`) is about the
//!   room there is, not about what may be done, and does not count;
//! - by its own [`Command::enabled`] alone, where no control invokes it,
//!   also if one that invokes another component's declaration of the same
//!   command is disabled.
//!
//! Only a component that performs a command declares it. One that shows a
//! control for another's command, as a dialog does for its Cancel, may give
//! that command a key as well ([`crate::ComponentContext::bind_shortcut`]).
//! The key press invokes the declaration the component's own controls reach:
//! from it up its ancestors, then the first in tree order. It answers while
//! that declaration is enabled and one of those controls could be used, or,
//! where it shows none, one of any that invoke the declaration. Of several
//! that take the same key, the one nearest the focus does; but a key that the
//! dialog on top ([`crate::AccessibilityRole::Dialog`]) gives, which is the last
//! in tree order that is shown, comes before what is not in it, wherever the
//! focus is. A dialog under another, or a hidden one, gives nobody a key. What
//! is under the dialog on top does not get a key it gives a command that is
//! disabled: Escape does what the Cancel button does, and that does nothing. A
//! key whose command nobody declares is an ordinary key, and a development run
//! says so once.
//!
//! That is about keys that are given. A shortcut that a component declares goes
//! by the focus, then by the order in the tree, also where the component is a
//! dialog. But Enter and Escape, each alone, are the keys that answer a dialog:
//! while one is shown, only what is in the dialog on top answers them, given or
//! declared: a component there, one that has a control of its command there, or,
//! with a command that has no control, the one that shows the dialog as a node of
//! its own. If nothing there takes the key, it is that of the control with the
//! focus in the dialog. With the focus elsewhere the component that shows the
//! dialog hears it, as an `Event::KeyDown` without a target, and nothing under
//! the dialog does.
//!
//! A key that is given answers once for each press: while it is held on, it
//! goes nowhere, so that the Enter that opened a dialog does not confirm it
//! ([`crate::ComponentTree::repeat_shortcut`]). So does a shortcut of Enter or
//! Space that a component declares, such as Ctrl+Enter to send. And Enter alone
//! ([`Shortcut::ENTER`]) stays with the focused control beside it that answers
//! Enter itself: a button, a link, a choice, text of several lines, what draws
//! itself. A field of one line, a check box, a radio button and a slider leave
//! it to the command, on every host.
//!
//! That keeps a person, or a client that sends what it likes, to what the
//! interface offers. Whether they may do it at all is still for the code
//! that does it to check.
//!
//! # Migration notes (2026-12, `L9-F3`)
//!
//! - A shortcut used to ask its command alone. A menu of the application's
//!   own that is closed with [`crate::Node::hidden`] now takes the shortcuts
//!   of its items with it, unless something else that is shown invokes them:
//!   leave the closed menu out of the view instead.
//! - A control is disabled with the declaration it invokes, where it was
//!   with the first in the window.
//! - Of several different commands with one shortcut, the one declared nearest
//!   the focus gets the key, where it was the one declared first.
//! - The library's `Dialog` does not declare its cancel command any more, so the
//!   component that does now hears it, from the button and from Escape. Where
//!   nobody declares it, both do nothing.
//! - `CommandRegistry::for_shortcut` is gone: it could not know the
//!   controls. Use [`crate::ComponentTree::handle_shortcut`], or
//!   [`crate::ComponentTree::shortcuts`] to list what a key can invoke.
//!
//! ```
//! use rustnative_core::{Command, CommandId, KeyCode, KeyModifiers, Shortcut};
//!
//! const SAVE: CommandId = CommandId::new("app.save");
//! let save = Command::new(SAVE, "Save")
//!     .shortcut(Shortcut::new(KeyCode::Character('s'), KeyModifiers { ctrl: true, ..KeyModifiers::default() }))
//!     .enabled(true);
//! let label = if cfg!(target_vendor = "apple") { "⌃S" } else { "Ctrl+S" };
//! assert_eq!(save.shortcut_label().as_deref(), Some(label));
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::identity::ComponentId;
use crate::input::{KeyCode, KeyModifiers};
use crate::lock::{Guard, Lock};

/// The command names this process accepts off a wire, each kept once for
/// the life of the process: the commands its components have declared and
/// the ones [`crate::wire::accept_commands`] named. A bounded set — the
/// commands an application has — never names a peer sent (`L3-RP3`).
fn accepted() -> Guard<'static, HashSet<&'static str>> {
    static NAMES: std::sync::OnceLock<Lock<HashSet<&'static str>>> = std::sync::OnceLock::new();
    NAMES.get_or_init(Lock::default).lock()
}

/// Accepts `commands` as names a tree read off a wire may bind to.
pub(crate) fn accept_off_wire(commands: &[CommandId]) {
    let mut names = accepted();
    for command in commands {
        names.insert(command.name());
    }
}

/// How many command names are accepted off a wire.
#[cfg(test)]
pub(crate) fn accepted_count() -> usize {
    accepted().len()
}

/// The accepted command named `name`, if any.
pub(crate) fn accepted_off_wire(name: &str) -> Option<CommandId> {
    accepted().get(name).map(|name| CommandId::new(name))
}

/// A command's identity: a stable, namespaced name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommandId(&'static str);

impl CommandId {
    /// The command named `name` (for example `"app.save"`).
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self(name)
    }

    /// Its name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.0
    }
}

/// Well-known commands every host has a convention for. Declaring one of
/// these, rather than a private id, is what lets a backend bind it to the
/// host's own menu item or system shortcut.
pub mod standard {
    use super::CommandId;

    /// Undo the last change.
    pub const UNDO: CommandId = CommandId::new("rustnative.undo");
    /// Redo the last undone change.
    pub const REDO: CommandId = CommandId::new("rustnative.redo");
    /// Cut the selection.
    pub const CUT: CommandId = CommandId::new("rustnative.cut");
    /// Copy the selection.
    pub const COPY: CommandId = CommandId::new("rustnative.copy");
    /// Paste.
    pub const PASTE: CommandId = CommandId::new("rustnative.paste");
    /// Select everything.
    pub const SELECT_ALL: CommandId = CommandId::new("rustnative.select-all");
    /// Save the current document.
    pub const SAVE: CommandId = CommandId::new("rustnative.save");
    /// Open a document.
    pub const OPEN: CommandId = CommandId::new("rustnative.open");
    /// Create a new document.
    pub const NEW: CommandId = CommandId::new("rustnative.new");
    /// Close the current window or document.
    pub const CLOSE: CommandId = CommandId::new("rustnative.close");
    /// Find in the current view.
    pub const FIND: CommandId = CommandId::new("rustnative.find");
    /// Go back: pop a navigation stack, close a sheet, leave a mode.
    ///
    /// A component declares it enabled while it has somewhere to go back
    /// to (`NavigationStack::can_go_back`). A backend binds the host's own
    /// back to it — Android's system back and predictive back gesture, a
    /// mouse's back button — and asks before claiming the gesture
    /// (`Application::handles_back`): with no enabled declaration, the
    /// host's own back happens instead (leaving the application). Progress
    /// through a predictive gesture arrives first as
    /// [`crate::Event::BackProgress`].
    pub const BACK: CommandId = CommandId::new("rustnative.back");
}

/// What the modifier keys are called on a person's keyboard.
///
/// A component reads its reader's from the environment
/// ([`crate::keys::KEY_NAMES`]) and writes a shortcut with them
/// ([`Shortcut::label_for`]): a page's reader is not at the machine that
/// renders it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum KeyNames {
    /// `Ctrl+Alt+Shift+Win+S`.
    Windows,
    /// `⌃⌥⇧⌘S`.
    Apple,
    /// `Ctrl+Alt+Shift+Super+S`.
    Linux,
    /// `Ctrl+Alt+Shift+Meta+S`: Android's, and what a reader is shown whose
    /// platform is not known.
    Other,
}

impl KeyNames {
    /// Those of the machine this code runs on.
    #[must_use]
    pub fn host() -> Self {
        Self::of(std::env::consts::OS)
    }

    /// Those of `platform`, as [`std::env::consts::OS`] or a browser
    /// (`navigator.platform`, `Sec-CH-UA-Platform`) names it.
    ///
    /// ```
    /// use rustnative_core::KeyNames;
    ///
    /// assert_eq!(KeyNames::of("MacIntel"), KeyNames::Apple);
    /// assert_eq!(KeyNames::of("Win32"), KeyNames::Windows);
    /// assert_eq!(KeyNames::of(""), KeyNames::Other);
    /// ```
    #[must_use]
    pub fn of(platform: &str) -> Self {
        let platform = platform.to_ascii_lowercase();
        let begins = |names: &[&str]| names.iter().any(|name| platform.starts_with(name));
        if begins(&["win"]) {
            Self::Windows
        } else if begins(&["mac", "ios", "iphone", "ipad", "ipod"]) {
            Self::Apple
        } else if begins(&["linux", "freebsd", "openbsd", "netbsd", "dragonfly"]) {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// A key combination that invokes a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shortcut {
    /// The key.
    pub key: KeyCode,
    /// The modifiers that must be held — exactly these.
    pub modifiers: KeyModifiers,
}

impl Shortcut {
    /// `key` with `modifiers`.
    #[must_use]
    pub const fn new(key: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { key, modifiers }
    }

    /// Enter alone, which the default button of a dialog has.
    pub const ENTER: Self = Self {
        key: KeyCode::Enter,
        modifiers: KeyModifiers { shift: false, ctrl: false, alt: false, meta: false },
    };

    /// Ctrl plus `key`, also on an Apple system, whose own shortcuts have
    /// Command: see [`Self::primary`].
    #[must_use]
    pub const fn ctrl(key: KeyCode) -> Self {
        Self::new(key, KeyModifiers { shift: false, ctrl: true, alt: false, meta: false })
    }

    /// `key` with the modifier that this host's own shortcuts have: Command
    /// on an Apple system, Ctrl elsewhere. The host is the machine this code
    /// runs on.
    ///
    /// ```
    /// use rustnative_core::{KeyCode, Shortcut};
    ///
    /// let save = Shortcut::primary(KeyCode::Character('s'));
    /// assert_eq!(save.modifiers.meta, cfg!(target_vendor = "apple"));
    /// assert_eq!(save.modifiers.ctrl, !save.modifiers.meta);
    /// ```
    #[must_use]
    pub const fn primary(key: KeyCode) -> Self {
        let apple = cfg!(target_vendor = "apple");
        Self::new(key, KeyModifiers { shift: false, ctrl: !apple, alt: false, meta: apple })
    }

    /// Whether a key press matches, comparing letters case-insensitively
    /// (Shift is compared as a modifier, not through the letter's case).
    ///
    /// A shortcut names a key, not what the key types: on a keyboard whose
    /// layout writes another script, the backend reports the Latin letter
    /// of the key (see [`KeyCode::Character`]), so Ctrl+C is the same key
    /// on a Russian layout as on an English one.
    #[must_use]
    pub fn matches(&self, key: KeyCode, modifiers: KeyModifiers) -> bool {
        let same_key = match (self.key, key) {
            (KeyCode::Character(a), KeyCode::Character(b)) => a.eq_ignore_ascii_case(&b),
            (a, b) => a == b,
        };
        same_key && self.modifiers == modifiers
    }

    /// The label a menu on this host shows: `Ctrl+Shift+S`, or `⌃⇧S` on a
    /// Mac. The host is the machine this code runs on; a component that a
    /// server may render uses [`Self::label_for`].
    #[must_use]
    pub fn label(&self) -> String {
        self.label_for(KeyNames::host())
    }

    /// The label for a person whose keys are called `names`: in a component
    /// `context.env(&keys::KEY_NAMES)`, which on a page are the reader's.
    ///
    /// ```
    /// use rustnative_core::{KeyCode, KeyNames, Shortcut};
    ///
    /// let save = Shortcut::ctrl(KeyCode::Character('s'));
    /// assert_eq!(save.label_for(KeyNames::Windows), "Ctrl+S");
    /// assert_eq!(save.label_for(KeyNames::Apple), "⌃S");
    /// ```
    #[must_use]
    pub fn label_for(&self, names: KeyNames) -> String {
        let KeyModifiers { ctrl, alt, shift, meta } = self.modifiers;
        let apple = names == KeyNames::Apple;
        let names = match names {
            KeyNames::Apple => ["⌃", "⌥", "⇧", "⌘"],
            KeyNames::Windows => ["Ctrl", "Alt", "Shift", "Win"],
            KeyNames::Linux => ["Ctrl", "Alt", "Shift", "Super"],
            KeyNames::Other => ["Ctrl", "Alt", "Shift", "Meta"],
        };
        let mut parts = [ctrl, alt, shift, meta]
            .into_iter()
            .zip(names)
            .filter(|(held, _)| *held)
            .map(|(_, name)| name.to_owned())
            .collect::<Vec<_>>();
        parts.push(match self.key {
            KeyCode::Character(character) => character.to_uppercase().to_string(),
            KeyCode::Function(number) => format!("F{number}"),
            KeyCode::Enter => "Enter".to_owned(),
            KeyCode::Escape => "Esc".to_owned(),
            KeyCode::Delete => "Del".to_owned(),
            KeyCode::Tab => "Tab".to_owned(),
            KeyCode::Space => "Space".to_owned(),
            other => format!("{other:?}"),
        });
        parts.join(if apple { "" } else { "+" })
    }
}

/// A command as one component declares it for the current render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    id: CommandId,
    label: String,
    icon: Option<String>,
    shortcut: Option<Shortcut>,
    enabled: bool,
    checked: Option<bool>,
}

impl Command {
    /// Command `id`, labelled `label`, enabled, with no shortcut.
    #[must_use]
    pub fn new(id: CommandId, label: impl Into<String>) -> Self {
        Self { id, label: label.into(), icon: None, shortcut: None, enabled: true, checked: None }
    }

    /// Sets its shortcut.
    #[must_use]
    pub const fn shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    /// Sets whether it can be invoked right now.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Makes it a checkable command, currently `checked` or not.
    #[must_use]
    pub const fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    /// Sets its icon, named as the host's icon set names it.
    #[must_use]
    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Its identity.
    #[must_use]
    pub const fn id(&self) -> CommandId {
        self.id
    }

    /// Its label.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Its icon name.
    #[must_use]
    pub fn icon_name(&self) -> Option<&str> {
        self.icon.as_deref()
    }

    /// Its shortcut.
    #[must_use]
    pub const fn shortcut_key(&self) -> Option<Shortcut> {
        self.shortcut
    }

    /// Its shortcut, as a menu shows it.
    #[must_use]
    pub fn shortcut_label(&self) -> Option<String> {
        self.shortcut.map(|shortcut| shortcut.label())
    }

    /// Its shortcut, for a person whose keys are called `names`
    /// ([`Shortcut::label_for`]).
    #[must_use]
    pub fn shortcut_label_for(&self, names: KeyNames) -> Option<String> {
        self.shortcut.map(|shortcut| shortcut.label_for(names))
    }

    /// Whether it can be invoked.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether it is checked, for a checkable command.
    #[must_use]
    pub const fn is_checked(&self) -> Option<bool> {
        self.checked
    }
}

/// Where a declarer sits, for tree order: whether it is outside the view (those
/// go last); its child indices from the window's root; which of those at one
/// place is around the others, as the component tree has it: from the root down
/// to it, the number each one's parent asked for it with, the last first. For
/// one outside the view its depth in the component tree and its key path are in
/// the place of those. None of it depends on which declarer rendered last.
pub(crate) type Place = (bool, Vec<usize>, Vec<std::cmp::Reverse<usize>>, usize, String);

/// One command's declarations: each declarer's, with where it sits, and
/// the declarers in tree order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Declarations {
    by_owner: HashMap<ComponentId, (Place, Command)>,
    in_order: BTreeSet<(Place, ComponentId)>,
}

/// Every command declared in a window's last render, with who declared it.
///
/// Kept by owner as well as by command, so a component that renders again
/// costs its own declarations, not every declaration in the window
/// (L3-F30): clearing an owner's declarations, declaring one, and placing
/// a declarer in tree order are each about one entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandRegistry {
    /// Each command's declarations, in tree order once the window's view
    /// is placed ([`Self::order_by`]), so the one answering without a
    /// focus chain does not depend on which declarer rendered last.
    declared: HashMap<CommandId, Declarations>,
    /// The commands each component declares.
    owned: HashMap<ComponentId, Vec<CommandId>>,
    /// The commands in first-declaration order, by when each was first
    /// declared.
    order: BTreeMap<u64, CommandId>,
    first: HashMap<CommandId, u64>,
    next: u64,
    /// The components that declared since the last [`Self::order_by`]:
    /// their place is not known yet.
    unplaced: Vec<ComponentId>,
    /// The keys each component gives commands it does not declare.
    bound: HashMap<ComponentId, Vec<(CommandId, Shortcut)>>,
    /// How many declarations are disabled: a render asks whether any is.
    disabled: usize,
}

/// Where a declarer goes before it is placed: after every placed one.
const UNPLACED: Place = (true, Vec::new(), Vec::new(), 0, String::new());

impl CommandRegistry {
    pub(crate) fn clear_owner(&mut self, owner: ComponentId) {
        self.bound.remove(&owner);
        for id in self.owned.remove(&owner).unwrap_or_default() {
            crate::perf::visit(1);
            let Some(declarations) = self.declared.get_mut(&id) else { continue };
            if let Some((place, command)) = declarations.by_owner.remove(&owner) {
                self.disabled -= usize::from(!command.enabled);
                declarations.in_order.remove(&(place, owner));
            }
            if declarations.by_owner.is_empty() {
                self.declared.remove(&id);
                if let Some(at) = self.first.remove(&id) {
                    self.order.remove(&at);
                }
            }
        }
    }

    /// Records that `owner` gives `command` the key `shortcut`.
    pub(crate) fn bind(&mut self, owner: ComponentId, command: CommandId, shortcut: Shortcut) {
        self.bound.entry(owner).or_default().push((command, shortcut));
    }

    /// The keys `owner` gives commands it does not declare.
    pub(crate) fn bound_by(&self, owner: ComponentId) -> &[(CommandId, Shortcut)] {
        self.bound.get(&owner).map_or(&[], Vec::as_slice)
    }

    /// The components that give a command a key without declaring it, in no
    /// order.
    pub(crate) fn binders(&self) -> impl Iterator<Item = ComponentId> {
        self.bound.keys().copied()
    }

    /// Records `owner`'s declaration of `command`.
    pub(crate) fn declare(&mut self, owner: ComponentId, command: Command) {
        crate::perf::visit(1);
        let id = command.id;
        self.disabled += usize::from(!command.enabled);
        let declarations = self.declared.entry(id).or_default();
        if let Some((_, declared)) = declarations.by_owner.get_mut(&owner) {
            // Declared twice in one render: the last declaration counts.
            self.disabled -= usize::from(!declared.enabled);
            *declared = command;
            return;
        }
        declarations.by_owner.insert(owner, (UNPLACED, command));
        declarations.in_order.insert((UNPLACED, owner));
        self.owned.entry(owner).or_default().push(id);
        self.unplaced.push(owner);
        if !self.first.contains_key(&id) {
            // A declared command may be named by a tree read off a wire.
            accept_off_wire(&[id]);
            self.first.insert(id, self.next);
            self.order.insert(self.next, id);
            self.next += 1;
        }
    }

    /// Puts the declarations of each component that declared since the
    /// last call, and of each of `moved` (whose place may have changed),
    /// in tree order: by `place`, a declarer's child indices from the
    /// window's root, compared segment by segment, then the outer before what
    /// is in it (a component that renders a child's output as its own, or
    /// another's that it was handed, sits where that does, and comes first);
    /// a declarer not in the view goes last.
    pub(crate) fn order_by(
        &mut self,
        moved: impl IntoIterator<Item = ComponentId>,
        place: impl Fn(ComponentId) -> Place,
    ) {
        let mut owners = std::mem::take(&mut self.unplaced);
        owners.extend(moved.into_iter().filter(|owner| self.owned.contains_key(owner)));
        owners.sort_unstable();
        owners.dedup();
        for owner in owners {
            let Some(ids) = self.owned.get(&owner) else { continue };
            let now = place(owner);
            for id in ids {
                crate::perf::visit(1);
                let Some(declarations) = self.declared.get_mut(id) else { continue };
                let Some((was, _)) = declarations.by_owner.get_mut(&owner) else { continue };
                if *was != now {
                    let old = std::mem::replace(was, now.clone());
                    declarations.in_order.remove(&(old, owner));
                    declarations.in_order.insert((now.clone(), owner));
                }
            }
        }
    }

    /// The declaration of `id` that an invocation reaches, routed through
    /// `focus_chain` (the focused node's owner, then its ancestors).
    #[must_use]
    pub fn resolve(
        &self,
        id: CommandId,
        focus_chain: &[ComponentId],
    ) -> Option<(ComponentId, &Command)> {
        let declarations = self.declared.get(&id)?;
        focus_chain
            .iter()
            .find_map(|owner| {
                declarations.by_owner.get(owner).map(|(_, command)| (*owner, command))
            })
            .or_else(|| {
                let (_, owner) = declarations.in_order.first()?;
                declarations.by_owner.get(owner).map(|(_, command)| (*owner, command))
            })
    }

    /// The command a declared shortcut invokes, and who declares it, if any
    /// is declared, enabled, and `offered` by the declaration the key press reaches: whether one of
    /// its controls could be used, which the tree knows
    /// ([`crate::ComponentTree::handle_shortcut`]).
    pub(crate) fn for_shortcut(
        &self,
        key: KeyCode,
        modifiers: KeyModifiers,
        focus_chain: &[ComponentId],
        offered: impl Fn(ComponentId, CommandId) -> bool,
    ) -> Option<(ComponentId, CommandId)> {
        let answering = self.order.values().filter_map(|id| {
            let (owner, command) = self.resolve(*id, focus_chain)?;
            let answers = command.shortcut.is_some_and(|shortcut| shortcut.matches(key, modifiers))
                && command.enabled
                && offered(owner, *id);
            answers.then_some((owner, *id))
        });
        // Of several commands with one key, the one declared nearest the
        // focus; of those outside the chain, the first declared.
        answering.min_by_key(|(declarer, _)| {
            let near = focus_chain.iter().position(|owner| owner == declarer);
            near.unwrap_or(focus_chain.len())
        })
    }

    /// Every declaration, by command in first-declaration order and then in
    /// tree order.
    pub(crate) fn declarations(&self) -> impl Iterator<Item = (ComponentId, &Command)> {
        self.order.values().filter_map(|id| self.declared.get(id)).flat_map(|declarations| {
            declarations.in_order.iter().filter_map(|(_, owner)| {
                declarations.by_owner.get(owner).map(|(_, command)| (*owner, command))
            })
        })
    }

    /// Whether any declaration is disabled.
    pub(crate) const fn any_disabled(&self) -> bool {
        self.disabled > 0
    }

    /// The command `id` as the focus chain sees it — what a menu item or a
    /// button bound to it shows.
    #[must_use]
    pub fn state(&self, id: CommandId, focus_chain: &[ComponentId]) -> Option<&Command> {
        self.resolve(id, focus_chain).map(|(_, command)| command)
    }

    /// Every declared command, in first-declaration order — the palette a
    /// command-palette component lists (`C20-3`).
    pub fn commands(&self) -> impl Iterator<Item = &Command> {
        self.order.values().filter_map(|id| self.state(*id, &[]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COPY: CommandId = CommandId::new("test.copy");

    #[test]
    fn a_command_is_routed_to_the_focused_declarer_first() {
        let mut registry = CommandRegistry::default();
        let (first, second) = (ComponentId::ROOT, ComponentId::next(&mut 7));
        registry.declare(second, Command::new(COPY, "Copy selection"));
        registry.declare(first, Command::new(COPY, "Copy"));
        let places: [(ComponentId, &[usize]); 2] = [(first, &[]), (second, &[0])];
        registry.order_by([], |owner| {
            places.iter().find(|(id, _)| *id == owner).map_or(UNPLACED, |(_, place)| {
                (false, place.to_vec(), Vec::new(), 0, String::new())
            })
        });
        assert_eq!(registry.resolve(COPY, &[second]).map(|(owner, _)| owner), Some(second));
        assert_eq!(registry.resolve(COPY, &[]).map(|(owner, _)| owner), Some(first));
        registry.clear_owner(second);
        assert_eq!(registry.resolve(COPY, &[second]).map(|(owner, _)| owner), Some(first));
    }

    #[test]
    fn a_disabled_command_does_not_answer_its_shortcut() {
        let mut registry = CommandRegistry::default();
        let shortcut = Shortcut::ctrl(KeyCode::Character('c'));
        registry.declare(
            ComponentId::ROOT,
            Command::new(COPY, "Copy").shortcut(shortcut).enabled(false),
        );
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        let any = |_, _| true;
        assert!(registry.for_shortcut(KeyCode::Character('C'), ctrl, &[], any).is_none());
        registry.declare(ComponentId::ROOT, Command::new(COPY, "Copy").shortcut(shortcut));
        assert!(registry.for_shortcut(KeyCode::Character('C'), ctrl, &[], any).is_some());
        let none = KeyModifiers::default();
        assert!(registry.for_shortcut(KeyCode::Character('c'), none, &[], any).is_none());
        assert!(!registry.any_disabled(), "the first declaration counts no more");
        // Nor one whose controls cannot be used.
        assert!(registry.for_shortcut(KeyCode::Character('c'), ctrl, &[], |_, _| false).is_none());
    }

    // `userAgentData.platform`, `navigator.platform` and `consts::OS` each
    // spell a platform their own way.
    #[test]
    fn a_platform_is_known_however_a_browser_spells_it() {
        for (names, platforms) in [
            (KeyNames::Apple, &["macOS", "MacIntel", "iPhone", "iPad", "iOS", "macos"][..]),
            (KeyNames::Windows, &["Windows", "Win32", "windows"]),
            (KeyNames::Linux, &["Linux", "Linux x86_64", "FreeBSD amd64", "linux"]),
            (KeyNames::Other, &["Android", "Chrome OS", "Unknown", "", "\u{130}Mac"]),
        ] {
            for platform in platforms {
                assert_eq!(KeyNames::of(platform), names, "{platform}");
            }
        }
    }

    #[test]
    fn shortcut_labels_follow_the_host_convention() {
        let shortcut = Shortcut::new(
            KeyCode::Character('s'),
            KeyModifiers { ctrl: true, shift: true, ..KeyModifiers::default() },
        );
        assert_eq!(shortcut.label_for(KeyNames::of("windows")), "Ctrl+Shift+S");
        assert_eq!(shortcut.label(), shortcut.label_for(KeyNames::host()));
        assert_eq!(Shortcut::new(KeyCode::Function(5), KeyModifiers::default()).label(), "F5");
        // L3-F47: the label named the Windows key on every host.
        let every = KeyModifiers { shift: true, ctrl: true, alt: true, meta: true };
        let shortcut = Shortcut::new(KeyCode::Character('s'), every);
        assert_eq!(shortcut.label_for(KeyNames::of("windows")), "Ctrl+Alt+Shift+Win+S");
        assert_eq!(shortcut.label_for(KeyNames::of("linux")), "Ctrl+Alt+Shift+Super+S");
        assert_eq!(shortcut.label_for(KeyNames::of("android")), "Ctrl+Alt+Shift+Meta+S");
        assert_eq!(shortcut.label_for(KeyNames::of("macos")), "⌃⌥⇧⌘S");
    }
}
