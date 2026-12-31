//! Native DOM realization (`PLAN.md` Web milestone B): each framework node
//! becomes the semantic element a browser already knows how to present,
//! focus, and announce — never a canvas painted to look like one.
//!
//! [`Element`] is the browser's form of the tree, and the only one: the
//! HTML renderer writes it, the runtime realizes and patches it, generated
//! client views build it, WebAssembly subtrees send it, and the live mode
//! streams it. [`Realizer::element`] is the one conversion from a core
//! [`Node`]; `docs/web/dom-mapping.md` is its table in prose.
//!
//! | Node | Element |
//! |---|---|
//! | `Label` | `<span>`, or `<h1>`–`<h6>` for a heading |
//! | `Button` | `<button type="button">` |
//! | `TextInput` | `<input type="text">`, or `type="password"` when masked |
//! | `Column`, `Row` | `<div>` (a flex container); `<ul>` of `<li>` for a list of list items; `<dialog>` for a dialog |
//! | grid | `<div>` (a grid container) |
//! | virtual list | a scrolling `<div>` with spacers for the unrealized items; a scroll sends `VisibleRangeChanged` |
//! | `TabBar` | `role="tablist"` of `role="tab"` buttons |
//! | check box, switch, radio | `<label>` around `<input type="checkbox">` (`role="switch"`) or `radio` |
//! | slider, spinner, date | `<input type="range">`, `number`, `date` |
//! | progress | `<progress>` |
//! | select, list box | `<select>`, `<select size>` |
//! | separator, link, multi-line text, image | `<hr>`, `<a>`, `<textarea>`, `<img>` |
//! | canvas | an inline `<svg>` drawn from its draw list |
//! | virtual elements (a chart's bars) | a visually hidden tree of ARIA elements inside the node, which becomes a `figure` |
//! | native surface, foreign object | a `<div>` carrying its accessible name |

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rustnative_core::accessibility::{CheckedState, LiveRegion};
use rustnative_core::wire::{ComponentNames, key_of};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleValue, Alignment, Children, ComponentId,
    Control, ExtentCache, ImageData, Node, NodeId, SurfaceContent, VirtualElement,
};
use serde::{Deserialize, Serialize};

use crate::client::Note;
use crate::css::{self, Container, Display, Flow, Layer, StyleSheet};
use crate::image::ImageFiles;

/// The longest content a virtual list is given, its spacers included. A
/// browser makes no element longer than 2^25 pixels of the screen, so this
/// holds where a pixel is up to eight of them (`LONGEST` in `rn.js`).
const LONGEST: u64 = 1 << 22;

/// How the realized items of a virtual list lie in its element's content
/// (`linear` in `rn.js` computes the same).
#[derive(Debug, PartialEq, Eq)]
struct Lying {
    /// Where in the list's content that of its element begins. It is near the
    /// most items in a row, which are those the browser asked for: where the
    /// list is scrolled is the browser's to know. Any other item may be one
    /// kept from elsewhere, because it has the focus, say.
    origin: u64,
    items: Vec<Item>,
    /// What is left after the last item.
    after: u64,
}

/// How one realized item lies ([`Lying`]).
#[derive(Debug, Default, PartialEq, Eq)]
struct Item {
    /// What is between it and the item before it, or the content's start.
    gap: u64,
    /// Where in the list it is, if the element's content does not reach that
    /// far, so that the item is held at an end of it.
    far: Option<u64>,
}

impl Lying {
    /// Of the items `indices` of a list of `extents`; one that says no index
    /// follows the one before it.
    fn of(extents: &ExtentCache, indices: &[Option<usize>]) -> Self {
        let realized: Vec<usize> = indices.iter().flatten().copied().collect();
        let (mut start, mut from, mut most) = (0, 0, 0);
        for (at, index) in realized.iter().enumerate() {
            if at > 0 && realized[at - 1].checked_add(1) != Some(*index) {
                from = at;
            }
            if at - from >= most {
                most = at - from + 1;
                start = extents.offset_of(realized[from]);
            }
        }
        let long = extents.total() > LONGEST;
        let step = 1 << 20;
        let origin = if long { (start / step * step).saturating_sub(step) } else { 0 };
        let rest = extents.total() - origin;
        let length = if long { rest.min(LONGEST) } else { rest };
        let size =
            |index: usize| extents.offset_of(index.saturating_add(1)) - extents.offset_of(index);
        // How long the items yet to come are, and where the last one ends.
        let mut left: u64 = realized.iter().map(|index| size(*index)).sum();
        let mut end = 0;
        let items = indices.iter().map(|index| {
            let Some(index) = *index else { return Item::default() };
            let offset = extents.offset_of(index);
            let place = offset.checked_sub(origin);
            let to = place.unwrap_or(0).min(length.saturating_sub(left)).max(end);
            let gap = to - end;
            end = to + size(index);
            left -= size(index);
            Item { gap, far: (place != Some(to)).then_some(offset) }
        });
        let items = items.collect();
        Self { origin, items, after: length.saturating_sub(end) }
    }
}

/// One element of the browser's tree.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    /// Its tag name.
    #[serde(rename = "t")]
    pub tag: String,
    /// The framework key of the node it realizes, for keyed updates of a
    /// container's children; `None` for an element that is part of
    /// another's structure (a check box's `<input>`, a tab).
    #[serde(rename = "k", default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Its attributes in order; a boolean attribute has the empty value.
    #[serde(rename = "a", default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<(String, String)>,
    /// Its children.
    #[serde(rename = "c", default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Child>,
}

/// A child of an [`Element`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum Child {
    /// Text.
    Text(String),
    /// An element.
    Element(Element),
}

/// Every part, but a secret attribute's value ([`Element::is_secret`]).
impl std::fmt::Debug for Element {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let attrs = self.attrs.iter().map(|(name, value)| {
            (name.as_str(), if self.is_secret(name) { "<masked>" } else { value.as_str() })
        });
        f.debug_struct("Element")
            .field("tag", &self.tag)
            .field("key", &self.key)
            .field("attrs", &attrs.collect::<Vec<_>>())
            .field("children", &self.children)
            .finish()
    }
}

impl Element {
    /// Whether attribute `name` holds a secret: the value of a password
    /// input. The browser gets it as the input's property only. As an
    /// attribute it would be in the server's markup and in every copy of the
    /// page's (L6-F28).
    #[must_use]
    pub fn is_secret(&self, name: &str) -> bool {
        name == "value" && self.tag == "input" && self.get("type") == Some("password")
    }

    /// An element with no attributes or children.
    #[must_use]
    pub fn new(tag: &str) -> Self {
        Self { tag: tag.to_owned(), key: None, attrs: Vec::new(), children: Vec::new() }
    }

    /// Adds an attribute.
    #[must_use]
    pub fn attr(mut self, name: &str, value: impl Into<String>) -> Self {
        self.set(name, value);
        self
    }

    /// Sets an attribute, replacing any earlier value.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        match self.attrs.iter_mut().find(|(existing, _)| existing == name) {
            Some((_, existing)) => *existing = value,
            None => self.attrs.push((name.to_owned(), value)),
        }
    }

    /// Adds a boolean attribute when `on`.
    #[must_use]
    pub fn flag(self, name: &str, on: bool) -> Self {
        if on { self.attr(name, "") } else { self }
    }

    /// Adds a text child; an empty text adds none (the document it becomes
    /// would parse with no node there).
    #[must_use]
    pub fn text(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.children.push(Child::Text(text));
        }
        self
    }

    /// Adds an element child.
    #[must_use]
    pub fn child(mut self, child: Self) -> Self {
        self.children.push(Child::Element(child));
        self
    }

    /// The value of attribute `name`, if set.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(existing, _)| existing == name).map(|(_, value)| value.as_str())
    }

    /// Every element in this subtree, this one first.
    pub fn walk(&self, visit: &mut impl FnMut(&Self)) {
        visit(self);
        for child in &self.children {
            if let Child::Element(element) = child {
                element.walk(visit);
            }
        }
    }
}

/// The role a browser gives an element on its own, so a node whose role is
/// the same needs no `role` attribute.
fn native_role(tag: &str, input_type: Option<&str>, size: bool) -> AccessibilityRole {
    match (tag, input_type) {
        ("span" | "label", _) => AccessibilityRole::Label,
        ("button", _) => AccessibilityRole::Button,
        ("input", Some("checkbox")) => AccessibilityRole::CheckBox,
        ("input", Some("radio")) => AccessibilityRole::RadioButton,
        ("input", Some("range")) => AccessibilityRole::Slider,
        ("input", Some("number")) => AccessibilityRole::SpinButton,
        ("input" | "textarea", _) => AccessibilityRole::TextInput,
        ("progress", _) => AccessibilityRole::ProgressBar,
        ("select", _) if size => AccessibilityRole::List,
        ("select", _) => AccessibilityRole::ComboBox,
        ("hr", _) => AccessibilityRole::Separator,
        ("a", _) => AccessibilityRole::Link,
        ("img", _) => AccessibilityRole::Image,
        ("ul", _) => AccessibilityRole::List,
        ("li", _) => AccessibilityRole::ListItem,
        ("dialog", _) => AccessibilityRole::Dialog,
        ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", _) => {
            let level = tag.strip_prefix('h').and_then(|digit| digit.parse().ok()).unwrap_or(1);
            AccessibilityRole::Heading { level }
        }
        _ => AccessibilityRole::None,
    }
}

/// A node's gesture policy as the page states it (`data-gestures`), when it
/// takes pointer input or gestures itself: the browser's side of the
/// arbitration table (`rustnative_core::input::arbitration`), applied by the
/// base style sheet and the runtime.
const fn gesture_policy(input: rustnative_core::InputInterest) -> Option<&'static str> {
    use rustnative_core::GesturePolicy;
    if !(input.wants_pointer() || input.wants_gestures()) {
        return None;
    }
    Some(match input.policy() {
        GesturePolicy::Exclusive => "exclusive",
        GesturePolicy::DeferToHost => "defer",
        GesturePolicy::Simultaneous => "simultaneous",
    })
}

/// A role's ARIA name, for an element whose own role differs.
const fn aria_role(role: AccessibilityRole) -> Option<&'static str> {
    Some(match role {
        AccessibilityRole::None | AccessibilityRole::Label | AccessibilityRole::ScrollView => {
            return None;
        }
        AccessibilityRole::Button => "button",
        AccessibilityRole::TextInput => "textbox",
        AccessibilityRole::Group => "group",
        AccessibilityRole::CheckBox => "checkbox",
        AccessibilityRole::RadioButton => "radio",
        AccessibilityRole::Slider => "slider",
        AccessibilityRole::ProgressBar => "progressbar",
        AccessibilityRole::List => "list",
        AccessibilityRole::ListItem => "listitem",
        AccessibilityRole::TabList => "tablist",
        AccessibilityRole::Tab => "tab",
        AccessibilityRole::TabPanel => "tabpanel",
        AccessibilityRole::Heading { .. } => "heading",
        AccessibilityRole::Image | AccessibilityRole::Canvas => "img",
        AccessibilityRole::Link => "link",
        AccessibilityRole::Dialog => "dialog",
        AccessibilityRole::Toolbar => "toolbar",
        AccessibilityRole::Menu => "menu",
        AccessibilityRole::MenuItem => "menuitem",
        AccessibilityRole::Tree => "tree",
        AccessibilityRole::TreeItem => "treeitem",
        AccessibilityRole::Table => "table",
        AccessibilityRole::Cell => "cell",
        AccessibilityRole::Status => "status",
        AccessibilityRole::ComboBox => "combobox",
        AccessibilityRole::SpinButton => "spinbutton",
        AccessibilityRole::Separator => "separator",
        AccessibilityRole::Alert => "alert",
        // A role added to the core after this table: announced as what
        // its element is, until the table names it.
        _ => return None,
    })
}

fn is_form_control(tag: &str) -> bool {
    matches!(tag, "button" | "input" | "select" | "textarea")
}

/// Whether HTML does nothing with `readonly` on `element`, a control whose
/// value a person changes.
fn is_changed_all_the_same(element: &Element) -> bool {
    element.tag == "select"
        || (element.tag == "input"
            && matches!(element.get("type"), Some("checkbox" | "radio" | "range")))
}

/// The value `element`, one of those, posts in a form.
fn posted(element: &Element) -> Option<&str> {
    if element.tag == "select" {
        return element.children.iter().find_map(|child| match child {
            Child::Element(option) if option.get("selected").is_some() => {
                option.get("value").filter(|value| !value.is_empty())
            }
            _ => None,
        });
    }
    let ticks = element.get("type") != Some("range");
    (!ticks || element.get("checked").is_some()).then(|| element.get("value").unwrap_or("on"))
}

fn is_focusable_tag(tag: &str) -> bool {
    matches!(tag, "button" | "input" | "select" | "textarea" | "a")
}

/// What a page render marks in the tree it realizes: which components are
/// interactive islands (by their index in the page data), which nodes are
/// forms that post without JavaScript, and the request-forgery token those
/// forms carry, which its `Debug` does not print.
#[derive(Clone, Default)]
pub struct Marks {
    /// Island owners, with each island's index.
    pub islands: HashMap<ComponentId, usize>,
    /// What the components said of their nodes: which is a form, and where
    /// each link goes.
    pub notes: HashMap<NodeId, Note>,
    /// The request-forgery token.
    pub csrf: String,
    /// Which of the islands are live: the server makes every tree of theirs.
    pub live: HashSet<ComponentId>,
    /// What the components in an island are called there, for each whose
    /// tree another process renders too, by its owner: a live subtree and a
    /// WebAssembly one, not one inside another. In that process's own tree,
    /// under [`ComponentId::ROOT`].
    pub names: HashMap<ComponentId, ComponentNames>,
    /// Islands are rendered by the browser (a client-only page): their
    /// markup is left empty for it.
    pub client_only: bool,
    /// Where images go as responsive files (`crate::image`), and the
    /// address the framework's assets are under; without it, images are
    /// inlined.
    pub images: Option<(std::sync::Arc<crate::image::ImageStore>, String)>,
    /// The key path of each component that rendered a node
    /// (`ComponentTree::node_component_path`): what the names in a form
    /// say of the components in it.
    pub paths: HashMap<ComponentId, String>,
}

impl std::fmt::Debug for Marks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Marks")
            .field("islands", &self.islands)
            .field("notes", &self.notes)
            .field("csrf", &crate::request::redacted(&self.csrf))
            .field("live", &self.live)
            .field("names", &self.names)
            .field("client_only", &self.client_only)
            .field("images", &self.images)
            .field("paths", &self.paths)
            .finish()
    }
}

/// Converts core nodes to [`Element`]s, collecting the stylesheet rules
/// they need.
pub struct Realizer<'a> {
    sheet: &'a mut StyleSheet,
    scope: String,
    keys: HashMap<(Option<ComponentId>, String), String>,
    marks: Marks,
    /// The island being realized: its owner's nodes go by their local keys
    /// under the island's scope, exactly as the browser realizes them.
    island: Option<ComponentId>,
    /// Whether the tree is a live session's ([`Self::island`]).
    session: bool,
    /// Each island, how it is laid out, and whether a container it is in
    /// is disabled.
    flows: Vec<(usize, Flow, bool)>,
    /// The path of the component whose form is being realized.
    form: Option<String>,
    /// What the read-only controls of that form post ([`Self::hold`]).
    held: Vec<Element>,
    /// What is wrong with the names of a form's fields.
    problems: Vec<String>,
    /// The files of the images placed.
    files: RefCell<Vec<ImageFiles>>,
    /// The container whose children are being realized: the radios directly
    /// in one are one group (`L7-F26`).
    container: Option<NodeId>,
    /// Whether an image has been placed yet (the first is fetched first).
    placed_image: bool,
    /// Whether the node being realized is disabled, itself or by a
    /// container it is in.
    disabled: bool,
}

impl std::fmt::Debug for Realizer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Realizer").field("scope", &self.scope).finish_non_exhaustive()
    }
}

impl<'a> Realizer<'a> {
    /// A realizer writing rules into `sheet`, prefixing element ids with
    /// `scope` (empty for a page, `i0-` for its first island, …), for the
    /// tree `root`.
    #[must_use]
    pub fn new(sheet: &'a mut StyleSheet, scope: &str, root: &Node) -> Self {
        Self::with_marks(sheet, scope, root, &Marks::default())
    }

    /// A realizer for a page render's tree, with its [`Marks`].
    #[must_use]
    pub fn with_marks(sheet: &'a mut StyleSheet, scope: &str, root: &Node, marks: &Marks) -> Self {
        let mut keys = HashMap::new();
        // Which island a component is in, of those with names.
        let within: HashMap<ComponentId, (&ComponentId, &ComponentNames)> = marks
            .names
            .iter()
            .flat_map(|(island, names)| names.components().map(move |it| (it, (island, names))))
            .collect();
        root.visit(&mut |node, _, _| {
            let id = node.id();
            if let Some(local) = id.local_key() {
                let owner = id.owner().unwrap_or(ComponentId::ROOT);
                let named = within.get(&owner);
                let island = marks.islands.get(named.map_or(&owner, |(island, _)| island));
                let scope = island.map_or_else(|| scope.to_owned(), |index| format!("i{index}-"));
                keys.entry((id.owner(), local.clone())).or_insert_with(|| match (named, island) {
                    (Some((_, called)), _) => scope + &called.key_of(id),
                    (None, Some(_)) => scope + &local,
                    (None, None) => scope + &key_of(id),
                });
            }
        });
        Self {
            sheet,
            scope: scope.to_owned(),
            keys,
            marks: marks.clone(),
            island: None,
            session: false,
            flows: Vec::new(),
            form: None,
            held: Vec::new(),
            problems: Vec::new(),
            files: RefCell::default(),
            container: None,
            placed_image: false,
            disabled: false,
        }
    }

    /// Each island realized, with how its parent lays it out and whether it
    /// is disabled with it (what the browser needs to realize it the same
    /// way), as JSON.
    #[must_use]
    pub fn island_flows(&self) -> Vec<(usize, serde_json::Value)> {
        self.flows
            .iter()
            .map(|(index, flow, disabled)| {
                let mut json = flow.to_json();
                if *disabled {
                    json["disabled"] = true.into();
                }
                (*index, json)
            })
            .collect()
    }

    /// The element for an island's `root`, laid out in `flow` as
    /// [`Self::island_flows`] wrote it.
    #[must_use]
    pub fn island(&mut self, root: &Node, flow: &serde_json::Value) -> Element {
        self.disabled = flow.get("disabled").and_then(serde_json::Value::as_bool) == Some(true);
        self.session = true;
        self.element(root, Flow::from_json(flow))
    }

    /// The files of the images realized, which their store keeps while
    /// these live.
    #[must_use]
    pub fn image_files(&self) -> Vec<ImageFiles> {
        self.files.borrow().clone()
    }

    /// The fields of the forms realized that a handler cannot tell apart,
    /// or cannot name: a mistake to report in development.
    #[must_use]
    pub fn field_problems(&self) -> &[String] {
        &self.problems
    }

    /// `id`'s key in the element tree: inside an island, what whoever goes on
    /// with it calls the node. In a client island that is the local key.
    fn wire(&self, id: NodeId) -> String {
        if let Some(names) = self.marks.names.get(&self.island.unwrap_or(ComponentId::ROOT)) {
            return names.key_of(id);
        }
        match (self.island, id.owner(), id.local_key()) {
            (Some(island), Some(owner), Some(local)) if island == owner => local,
            _ => key_of(id),
        }
    }

    /// The element id of `id`.
    #[must_use]
    pub fn element_id(&self, id: NodeId) -> String {
        format!("{}{}", self.scope, self.wire(id))
    }

    /// The element id of the node a relationship names, if the tree has it.
    fn related(&self, to: NodeId) -> Option<String> {
        self.keys.get(&(to.owner(), to.local_key()?)).cloned()
    }

    /// Whether what is being realized is a live subtree's, on its page or in
    /// a frame of its session: the two must agree.
    fn is_live(&self) -> bool {
        self.session || self.island.is_some_and(|island| self.marks.live.contains(&island))
    }

    /// The files of `image`, where it is one worth a request.
    fn place_image(&self, image: &ImageData) -> Option<ImageFiles> {
        let (store, assets) = self.marks.images.as_ref()?;
        let live = self.is_live();
        // Another island's images are the browser realizer's, which inlines
        // them: the two must agree.
        let worth = (live || self.island.is_none())
            && u64::from(image.width()) * u64::from(image.height())
                > u64::from(crate::image::INLINE_PIXELS);
        let files = match (worth, live) {
            (false, _) => None,
            (true, false) => store.add(image, assets),
            (true, true) => store.add_live(image, assets),
        }?;
        self.files.borrow_mut().push(files.clone());
        Some(files)
    }

    /// The name `id`'s value is posted under. In a form: its key, after the
    /// keys of the components from the form's own down to the one that
    /// rendered it, `size.group` (L7-F25). So a component used twice in a
    /// form posts two values, and one more beside them renames nothing.
    /// Elsewhere, and in an island, which the browser realizes with no form
    /// around it: its key.
    fn field_name(&self, id: NodeId) -> String {
        let mut name = String::new();
        if let (Some(form), None) = (&self.form, self.island) {
            let owner = id.owner().unwrap_or(ComponentId::ROOT);
            let path = self.marks.paths.get(&owner).map_or(form.as_str(), String::as_str);
            let below = path
                .strip_prefix(form.as_str())
                .filter(|below| below.is_empty() || below.starts_with('/'))
                .unwrap_or(path);
            for key in below.split('/').filter(|key| !key.is_empty()) {
                name.push_str(key);
                name.push('.');
            }
        }
        name.push_str(&id.local_key().unwrap_or_else(|| self.wire(id)));
        name
    }

    /// Lets `element`, a read-only control that a person can change without
    /// JavaScript, post what the page gave it whatever they do to it: a hidden
    /// field has its name.
    fn hold(&mut self, element: &mut Element) {
        if !self.in_form() || !is_changed_all_the_same(element) {
            return;
        }
        let value = posted(element).map(str::to_owned);
        let name = element.get("name").map(str::to_owned);
        element.attrs.retain(|(name, _)| name != "name");
        if let (Some(name), Some(value), false) = (name, value, self.disabled) {
            self.held.push(
                Element::new("input")
                    .attr("type", "hidden")
                    .attr("name", name)
                    .attr("value", value),
            );
        }
    }

    /// Whether what is being realized posts with a form the page renders. An
    /// island in one does not: the browser realizes it with no form around it.
    fn in_form(&self) -> bool {
        self.form.is_some() && self.island.is_none()
    }

    /// Notes the fields of `form` that share a name, and those named by no
    /// key: such a name is another one in the next render. An island's
    /// controls are in the browser's form too.
    fn check_fields(&mut self, form: &Element) {
        let title = form.get("id").unwrap_or("without a key").to_owned();
        let mut names = BTreeMap::new();
        let mut options = BTreeSet::new();
        form.walk(&mut |element| {
            let Some(name) = element.get("name").filter(|_| is_form_control(&element.tag)) else {
                return;
            };
            let radio = element.get("type") == Some("radio");
            // The radios of a group share its name.
            let shared =
                names.insert(name.to_owned(), radio).is_some_and(|other| !(radio && other));
            let key = name.rsplit('.').next().unwrap_or(name);
            if shared {
                self.problems.push(format!(
                    "the form {title:?} has several fields named {name:?}: their values cannot be \
                     told apart"
                ));
            } else if key.starts_with('#') || key.contains("~#") {
                self.problems.push(format!(
                    "the form {title:?} has a field without a key, which posts as {name:?} in this \
                     render only"
                ));
            } else if radio
                && !options.insert((name.to_owned(), element.get("value").map(str::to_owned)))
            {
                // Each option a component of its own, say, with a radio of
                // one key in it.
                self.problems.push(format!(
                    "the form {title:?} has several options of {name:?} that post {:?}: give each \
                     radio a key of its own",
                    element.get("value").unwrap_or_default()
                ));
            }
        });
    }

    /// The elements of `children`, realized as those of the container
    /// `parent`.
    fn children(&mut self, parent: &Node, children: &Children, flow: Flow) -> Vec<Element> {
        let outer = self.container.replace(parent.id());
        let elements = children.iter().map(|child| self.element(child, flow)).collect();
        self.container = outer;
        elements
    }

    /// The element for the tree `root`, laid out as the page's root.
    #[must_use]
    pub fn root(&mut self, root: &Node) -> Element {
        self.element(root, Flow::Root)
    }

    /// The element for `node`, laid out in `flow`.
    #[must_use]
    pub fn element(&mut self, node: &Node, flow: Flow) -> Element {
        let above = self.disabled;
        self.disabled = above || node.is_disabled();
        let element = self.placed(node, flow, above);
        self.disabled = above;
        element
    }

    /// `above`: whether a container `node` is in is disabled.
    fn placed(&mut self, node: &Node, flow: Flow, above: bool) -> Element {
        let island = node
            .id()
            .owner()
            .filter(|_| self.island.is_none())
            .and_then(|owner| self.marks.islands.get(&owner).map(|index| (owner, *index)));
        if let Some((owner, index)) = island {
            return self.placed_island(node, flow, above, owner, index);
        }
        if let Some(Note::Form(action)) = self.marks.notes.get(&node.id()) {
            let action = action.clone();
            return self.placed_form(node, flow, action.as_str());
        }
        self.kind(node, flow)
    }

    /// [`Self::placed`] for the root of the island `owner`, the page's
    /// `index`th.
    fn placed_island(
        &mut self,
        node: &Node,
        flow: Flow,
        above: bool,
        owner: ComponentId,
        index: usize,
    ) -> Element {
        let scope = std::mem::replace(&mut self.scope, format!("i{index}-"));
        self.island = Some(owner);
        // The browser realizes the island by itself: what it is in here
        // groups nothing in it.
        let container = self.container.take();
        let mut element = self.kind(node, flow);
        self.container = container;
        self.island = None;
        self.scope = scope;
        element.set("data-rn-i", index.to_string());
        if self.marks.client_only {
            // The browser renders it; the element holds its place.
            element.children.clear();
            element.set("data-rn-fresh", "");
        }
        self.flows.push((index, flow, above));
        element
    }

    /// [`Self::placed`] for a form that posts to `action`.
    fn placed_form(&mut self, node: &Node, flow: Flow, action: &str) -> Element {
        let owner = node.id().owner().unwrap_or(ComponentId::ROOT);
        let path = self.marks.paths.get(&owner).cloned().unwrap_or_default();
        let outer = self.form.replace(path);
        let mut element = self.kind(node, flow);
        self.form = outer;
        element.children.splice(0..0, self.held.drain(..).map(Child::Element));
        self.check_fields(&element);
        // A form that posts without JavaScript: the request-forgery
        // token rides along as a field.
        element.tag = "form".into();
        element.set("method", "post");
        element.set("action", action);
        let token = Element::new("input")
            .attr("type", "hidden")
            .attr("name", "_csrf")
            .attr("value", self.marks.csrf.clone());
        element.children.insert(0, Child::Element(token));
        element
    }

    /// The element for `node` alone: what is around it is [`Self::placed`]'s.
    ///
    /// A tree is realized by one call in another for each of its levels, up to
    /// [`Node::MAX_DEPTH`], on threads with 2 MiB of stack. An unoptimized
    /// build keeps room for all a function ever holds, so those that call
    /// themselves ([`Self::element`], `placed`, this one, [`Self::children`])
    /// hold little, and what makes an element of its parts is in others.
    fn kind(&mut self, node: &Node, flow: Flow) -> Element {
        let (children, inner) = match node {
            Node::Column(column) => (column.children(), column_inner(node)),
            Node::Row(row) => {
                (row.children(), Flow::Row(node.row_style().unwrap_or_default().align_items))
            }
            _ => return self.leaf(node, flow),
        };
        let items = self.children(node, children, inner);
        self.around(node, children, items, flow)
    }

    /// The element of the column, row or grid `node` around `items`, those of
    /// its `children`.
    fn around(
        &mut self,
        node: &Node,
        children: &Children,
        items: Vec<Element>,
        flow: Flow,
    ) -> Element {
        if let Node::Column(column) = node {
            if let Some(grid) = column.grid() {
                let mut element = Element::new("div");
                for item in items {
                    element = element.child(item);
                }
                return self.decorate(
                    element,
                    node,
                    flow,
                    "rn-grid",
                    Container::Grid(grid),
                    AccessibilityRole::None,
                    None,
                );
            }
            let container = Container::column(node.column_style().unwrap_or_default());
            return self.linear(node, children, items, flow, container, "rn-col");
        }
        let container = Container::row(node.row_style().unwrap_or_default());
        self.linear(node, children, items, flow, container, "rn-row")
    }

    #[allow(clippy::too_many_lines, reason = "one arm per node kind, the mapping table itself")]
    fn leaf(&mut self, node: &Node, flow: Flow) -> Element {
        let text = |value: &str| value.to_owned();
        match node {
            Node::Label(label) => {
                let (tag, native) = match node.accessibility().role() {
                    AccessibilityRole::Heading { level } if (1..=6).contains(&level) => {
                        (format!("h{level}"), node.accessibility().role())
                    }
                    _ => ("span".to_owned(), AccessibilityRole::Label),
                };
                let element = Element::new(&tag).text(text(label.text()));
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-label",
                    Container::None,
                    native,
                    Some(label.text()),
                )
            }
            Node::Button(button) => {
                let element = if self.in_form() {
                    // Inside a form, a button submits it, naming itself.
                    let name = self.field_name(node.id());
                    let key = node.id().local_key().unwrap_or_else(|| name.clone());
                    Element::new("button")
                        .attr("type", "submit")
                        .attr("name", name)
                        .attr("value", key)
                        .text(text(button.text()))
                } else {
                    Element::new("button").attr("type", "button").text(text(button.text()))
                };
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-button",
                    Container::None,
                    AccessibilityRole::Button,
                    Some(button.text()),
                )
            }
            Node::TextInput(input) => {
                let element = Element::new("input")
                    .attr("type", if input.is_masked() { "password" } else { "text" })
                    .attr("name", self.field_name(node.id()))
                    .attr("value", input.value());
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-input",
                    Container::None,
                    AccessibilityRole::TextInput,
                    None,
                )
            }
            Node::TabBar(bar) => {
                let id = self.element_id(node.id());
                let mut element = Element::new("div").attr("role", "tablist");
                let selected = bar.tabs().selected();
                for (index, label) in bar.tabs().labels().iter().enumerate() {
                    let tab = Element::new("button")
                        .attr("type", "button")
                        .attr("role", "tab")
                        .attr("id", format!("{id}.{index}"))
                        .attr("aria-selected", if index == selected { "true" } else { "false" })
                        .attr("tabindex", if index == selected { "0" } else { "-1" })
                        .attr("data-i", index.to_string())
                        .text(label.clone());
                    element = element.child(tab);
                }
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-tabs",
                    Container::None,
                    AccessibilityRole::TabList,
                    None,
                )
            }
            Node::Control(_) => self.control(node, flow),
            Node::Canvas(canvas) => {
                let svg = crate::svg::draw_list_with(canvas.draw_list(), &|image| {
                    self.place_image(image).map(|files| files.src)
                });
                let element = Element::new("div").child(svg);
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-canvas",
                    Container::None,
                    AccessibilityRole::None,
                    None,
                )
            }
            Node::Surface(surface) => {
                let mut element = Element::new("div");
                if let SurfaceContent::Foreign(kind) = surface.content() {
                    element = element.attr("data-foreign", kind.clone());
                }
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-surface",
                    Container::None,
                    AccessibilityRole::None,
                    None,
                )
            }
            Node::Column(_) | Node::Row(_) => unreachable!("`kind` realizes what has children"),
        }
    }

    fn linear(
        &mut self,
        node: &Node,
        children: &Children,
        mut items: Vec<Element>,
        flow: Flow,
        container: Container<'_>,
        kind: &str,
    ) -> Element {
        let role = node.accessibility().role();
        let list = role == AccessibilityRole::List
            && !children.is_empty()
            && children
                .iter()
                .all(|child| child.accessibility().role() == AccessibilityRole::ListItem);
        let (tag, native) = match role {
            AccessibilityRole::Dialog => ("dialog", AccessibilityRole::Dialog),
            _ if list => ("ul", AccessibilityRole::List),
            _ => ("div", AccessibilityRole::None),
        };
        let mut element = Element::new(tag);
        if tag == "dialog" {
            element = element.flag("open", true);
        }
        let virtual_list = node.virtualization();
        if list {
            items = items.into_iter().map(as_list_item).collect();
        }
        let kind =
            if virtual_list.is_some() { format!("{kind} rn-vlist") } else { kind.to_owned() };
        if let Some(style) = virtual_list {
            // The unrealized items are spacers the length the list's extents
            // say they are, so the scroll range is the whole list's.
            let extents = style.extents();
            let indices: Vec<_> = children.iter().map(Node::item_index).collect();
            let Lying { origin, items: lying, after } = Lying::of(&extents, &indices);
            let property = match style.axis {
                rustnative_core::Axis::Vertical => "height",
                rustnative_core::Axis::Horizontal => "width",
            };
            let spacer = |sheet: &mut StyleSheet, length: u64| {
                let mut spacer = Element::new("div").attr("aria-hidden", "true");
                let class = sheet.layout(&format!("{property}:{length}px;")).unwrap_or_default();
                spacer.set("class", format!("rn rn-spacer {class}"));
                spacer
            };
            if items.is_empty() {
                element = element.child(spacer(self.sheet, 0));
            }
            for (at, (item, lies)) in items.into_iter().zip(lying).enumerate() {
                if at == 0 || lies.gap > 0 {
                    element = element.child(spacer(self.sheet, lies.gap));
                }
                element = element.child(match lies.far {
                    Some(offset) => item.attr("data-far", offset.to_string()),
                    None => item,
                });
            }
            element = element.child(spacer(self.sheet, after));
            let axis = match style.axis {
                rustnative_core::Axis::Vertical => "column",
                rustnative_core::Axis::Horizontal => "row",
            };
            let extent = match style.extent {
                rustnative_core::ItemExtent::Fixed(length)
                | rustnative_core::ItemExtent::Estimated(length) => length,
            };
            // Axis, item count, item extent, overscan, and the origin when
            // there is one: what the browser runtime computes the visible
            // range from on scroll.
            let mut list = format!("{axis} {} {extent} {}", style.item_count, style.overscan);
            if origin > 0 {
                list = format!("{list} {origin}");
            }
            element = element.attr("data-vlist", list);
        } else {
            for item in items {
                element = element.child(item);
            }
        }
        self.decorate(element, node, flow, &kind, container, native, None)
    }

    fn link(&mut self, node: &Node, flow: Flow, text: &str) -> Element {
        // A real address where the page gave one: it works with no
        // JavaScript, opens in a new tab, and can be bookmarked.
        let href = match self.marks.notes.get(&node.id()) {
            Some(Note::Link(href)) => href.as_str(),
            _ => "#",
        };
        // One that is disabled goes nowhere, script or none. Without an
        // address HTML has no role for it: it says that it is a link.
        let mut element = Element::new("a").text(text);
        let native = if self.disabled {
            AccessibilityRole::None
        } else {
            element.set("href", href);
            AccessibilityRole::Link
        };
        self.decorate(element, node, flow, "rn-control", Container::None, native, Some(text))
    }

    fn control(&mut self, node: &Node, flow: Flow) -> Element {
        let Some(control) = node.control_state() else {
            return self.decorate(
                Element::new("div"),
                node,
                flow,
                "rn-control",
                Container::None,
                AccessibilityRole::None,
                None,
            );
        };
        let read_only = node.accessibility().is_read_only();
        match control {
            Control::Checkbox { label, checked } | Control::Toggle { label, on: checked } => {
                let switch = matches!(control, Control::Toggle { .. });
                let input =
                    Element::new("input").attr("type", "checkbox").flag("checked", *checked);
                let input = if switch { input.attr("role", "switch") } else { input };
                self.labelled_control(node, flow, input, label, AccessibilityRole::CheckBox)
            }
            Control::Radio { label, selected } => {
                let input = Element::new("input").attr("type", "radio").flag("checked", *selected);
                self.labelled_control(node, flow, input, label, AccessibilityRole::RadioButton)
            }
            Control::Slider { value, min, max } => {
                let element = Element::new("input")
                    .attr("type", "range")
                    .attr("min", min.to_string())
                    .attr("max", max.to_string())
                    .attr("value", value.to_string());
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::Slider,
                    None,
                )
            }
            Control::Spinner { value, min, max } => {
                let element = Element::new("input")
                    .attr("type", "number")
                    .attr("min", min.to_string())
                    .attr("max", max.to_string())
                    .attr("step", "1")
                    .attr("value", value.to_string());
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::SpinButton,
                    None,
                )
            }
            Control::Progress { percent } => {
                let mut element = Element::new("progress").attr("max", "100");
                if let Some(percent) = percent {
                    element = element.attr("value", percent.to_string());
                }
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::ProgressBar,
                    None,
                )
            }
            Control::Select { options, selected } => {
                let element =
                    options_element(Element::new("select"), options, *selected, read_only);
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::ComboBox,
                    None,
                )
            }
            Control::ListBox { items, selected } => {
                let size = items.len().clamp(2, 10);
                let element = options_element(
                    Element::new("select").attr("size", size.to_string()),
                    items,
                    *selected,
                    read_only,
                );
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::List,
                    None,
                )
            }
            Control::DatePicker { date } => {
                let element =
                    Element::new("input").attr("type", "date").attr("value", date.to_string());
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::TextInput,
                    None,
                )
            }
            Control::Separator => self.decorate(
                Element::new("hr"),
                node,
                flow,
                "rn-control",
                Container::None,
                AccessibilityRole::Separator,
                None,
            ),
            Control::Link { text } => self.link(node, flow, text),
            Control::MultilineText { value } => {
                let element = Element::new("textarea").text(value.clone());
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-input",
                    Container::None,
                    AccessibilityRole::TextInput,
                    None,
                )
            }
            Control::Image { image } => {
                let mut element = Element::new("img");
                if let Some(ImageFiles { src, srcset, .. }) = self.place_image(image) {
                    let sizes = match node.layout().width {
                        rustnative_core::SizeMode::Fixed(width) => {
                            format!("{}px", rustnative_core::SizeMode::px(width))
                        }
                        _ => "100vw".to_owned(),
                    };
                    element = element.attr("src", src).attr("srcset", srcset).attr("sizes", sizes);
                    // Which image of the page is its first, a live session
                    // does not know.
                    if !self.is_live() {
                        element = if self.placed_image {
                            element.attr("loading", "lazy")
                        } else {
                            element.attr("fetchpriority", "high")
                        };
                        self.placed_image = true;
                    }
                    element = element.attr("decoding", "async");
                } else {
                    element = element.attr("src", crate::png::data_uri(image));
                }
                let element = element
                    .attr("width", image.width().to_string())
                    .attr("height", image.height().to_string())
                    .attr("alt", node.accessibility().name_hint().unwrap_or_default());
                self.decorate(
                    element,
                    node,
                    flow,
                    "rn-control",
                    Container::None,
                    AccessibilityRole::Image,
                    None,
                )
            }
            _ => self.decorate(
                Element::new("div"),
                node,
                flow,
                "rn-control",
                Container::None,
                AccessibilityRole::None,
                None,
            ),
        }
    }

    /// A check box, switch, or radio: the `<input>` inside a `<label>` with
    /// its text, so clicking the text toggles it and the text names it. The
    /// label is the laid-out element; the input carries the id and the
    /// accessibility.
    fn labelled_control(
        &mut self,
        node: &Node,
        flow: Flow,
        input: Element,
        label: &str,
        native: AccessibilityRole,
    ) -> Element {
        let mut input = input.attr("id", self.element_id(node.id()));
        let name = self.field_name(node.id());
        if native == AccessibilityRole::RadioButton {
            // Arrow keys move within a radio group: the radios of one
            // container are one group (L7-F26). In a form it posts the
            // chosen radio's key under the container's name (L7-F25); elsewhere
            // its name is unique in the page, as the container's id is.
            let group = match self.container {
                Some(container) if self.in_form() => self.field_name(container),
                Some(container) => self.element_id(container),
                None => self.scope.clone(),
            };
            input.set("name", group);
            input.set("value", node.id().local_key().unwrap_or(name));
        } else {
            input.set("name", name);
        }
        if self.disabled {
            input.set("disabled", "");
        }
        self.accessibility(&mut input, node.accessibility(), native, Some(label));
        if node.accessibility().is_read_only() {
            self.hold(&mut input);
        }
        let wrapper = Element::new("label").child(input).text(label.to_owned());
        let mut wrapper = self.classes(
            wrapper,
            node,
            flow,
            "rn-control rn-check",
            &Container::None,
            Display::InlineFlex,
        );
        wrapper.key = Some(self.wire(node.id()));
        wrapper
    }

    #[allow(clippy::too_many_arguments, reason = "the mapping's inputs for one element")]
    fn decorate(
        &mut self,
        element: Element,
        node: &Node,
        flow: Flow,
        kind: &str,
        container: Container<'_>,
        native: AccessibilityRole,
        visible_text: Option<&str>,
    ) -> Element {
        let mut element = element;
        let local = node.id().local_key();
        if local.is_some() {
            element.set("id", self.element_id(node.id()));
        }
        element.key = Some(self.wire(node.id()));
        // A control posts under its key, whatever its kind (L7-F25).
        if matches!(element.tag.as_str(), "input" | "select" | "textarea")
            && element.get("name").is_none()
        {
            element.set("name", self.field_name(node.id()));
        }
        let display = match container {
            Container::Grid(_) => Display::Grid,
            Container::Linear { .. } => Display::Flex,
            Container::None => Display::Element,
        };
        let mut element = self.classes(element, node, flow, kind, &container, display);
        if self.disabled {
            if is_form_control(&element.tag) {
                element.set("disabled", "");
            } else {
                element.set("aria-disabled", "true");
            }
        }
        if let Some(policy) = gesture_policy(node.input()) {
            element.set("data-gestures", policy);
        }
        // An `<input>` says it by its type.
        if node.is_masked() && element.tag != "input" {
            element.set("data-rn-secret", "");
        }
        let native = if element.tag == "input" || element.tag == "select" {
            native_role(&element.tag, element.get("type"), element.get("size").is_some())
        } else {
            native
        };
        self.accessibility(&mut element, node.accessibility(), native, visible_text);
        if node.accessibility().is_read_only() {
            self.hold(&mut element);
        }
        let elements = node.accessibility().elements();
        if !elements.is_empty() {
            // An image's children are presentational to assistive
            // technology; a figure's are read.
            if element.get("role") == Some("img") || element.tag == "img" {
                element.set("role", "figure");
            }
            let owner = self.wire(node.id());
            element = element.child(Self::virtual_elements(&owner, elements));
        }
        crate::mappers::apply(&mut element, node);
        element
    }

    /// A node's virtual elements (a chart's bars, a canvas's regions) as an
    /// accessible tree the browser exposes and nobody sees: each element an
    /// element with its role, name, value, and states, nested as declared —
    /// what UI Automation fragments, AT-SPI children, and Android's virtual
    /// view hierarchy expose on the native backends.
    fn virtual_elements(owner: &str, elements: &[VirtualElement]) -> Element {
        let mut list = Element::new("div").attr("class", "rn-virtual");
        for element in elements {
            list = list.child(Self::virtual_element(owner, element));
        }
        list
    }

    fn virtual_element(owner: &str, element: &VirtualElement) -> Element {
        let info = element.info();
        let key = element.id().local_key().unwrap_or_else(|| element.id().get().to_string());
        let mut out = Element::new("div")
            .attr("role", aria_role(info.role()).unwrap_or("group"))
            .attr("data-element", format!("{owner}~{key}"));
        if let Some(level) = info.stated_level() {
            out = out.attr("aria-level", level.to_string());
        }
        if let Some(name) = info.name_hint() {
            out = out.attr("aria-label", name);
        }
        if let Some(description) = info.description_hint() {
            out = out.attr("aria-description", description);
        }
        match info.value() {
            Some(AccessibleValue::Range { min, max, current, .. }) => {
                out = out
                    .attr("aria-valuemin", css::fixed3(min.get()))
                    .attr("aria-valuemax", css::fixed3(max.get()))
                    .attr("aria-valuenow", css::fixed3(current.get()));
            }
            Some(AccessibleValue::Text(text)) => out = out.attr("aria-valuetext", text.clone()),
            _ => {}
        }
        if let Some(checked) = info.checked_state() {
            let state = match checked {
                CheckedState::Checked => "true",
                CheckedState::Unchecked => "false",
                CheckedState::Mixed => "mixed",
            };
            out = out.attr("aria-checked", state);
        }
        if let Some(selected) = info.selected_state() {
            out = out.attr("aria-selected", selected.to_string());
        }
        if let Some(expanded) = info.expanded_state() {
            out = out.attr("aria-expanded", expanded.to_string());
        }
        let actions: Vec<&str> =
            info.actions().map(rustnative_core::AccessibleActionKind::name).collect();
        if !actions.is_empty() {
            // What the island answers when assistive technology activates
            // the element (`rn.js`, `Host.listen`).
            out = out.attr("data-actions", actions.join(" ")).attr("tabindex", "-1");
        }
        for child in info.elements() {
            out = out.child(Self::virtual_element(owner, child));
        }
        out
    }

    /// The node's classes, `hidden`, `dir`, and framework attributes.
    fn classes(
        &mut self,
        mut element: Element,
        node: &Node,
        flow: Flow,
        kind: &str,
        container: &Container<'_>,
        display: Display,
    ) -> Element {
        let mut classes = vec!["rn".to_owned(), kind.to_owned()];
        let layout = node.layout();
        if let Some(class) = self.sheet.layout(&css::layout_css(&layout, flow, container)) {
            classes.push(class);
        }
        if let Some(rules) = css::visual_rules(node.visual_style(), node.opacity(), node.cursor()) {
            classes.push(self.sheet.add(Layer::Visual, &rules));
        }
        for set in node.declarations() {
            self.sheet.note_tokens(*set);
        }
        // One class for the node's state styles and all its sets, in the
        // order they were added (`L1-F1`): separate classes would order by
        // their names.
        let mut rules = css::state_rules(node.state_styles());
        rules.extend(css::node_declaration_rules(node.declarations()));
        if !rules.is_empty() {
            classes.push(self.sheet.add(Layer::Declarations, &rules));
        }
        if let Some(rules) = css::node_rules(&layout, flow, node.declarations(), display) {
            classes.push(self.sheet.add(Layer::Node, &rules));
        }
        classes.dedup();
        element.set("class", classes.join(" "));
        if node.is_hidden() {
            element.set("hidden", "");
        }
        if let Some(direction) = layout.direction {
            element.set("dir", if direction.is_rtl() { "rtl" } else { "ltr" });
        }
        if let Some(command) = node.command() {
            element.set("data-command", command.name());
        }
        if let Some(shared) = node.shared_id() {
            element.set("data-shared", self.wire(shared));
        }
        if let Some(index) = node.item_index() {
            element.set("data-index", index.to_string());
        }
        element
    }

    /// The node's accessibility, as the element's own semantics where HTML
    /// has them and ARIA where it does not.
    fn accessibility(
        &self,
        element: &mut Element,
        info: &AccessibilityInfo,
        native: AccessibilityRole,
        visible_text: Option<&str>,
    ) {
        let role = info.role();
        // A group with no name tells assistive technology nothing: a plain
        // container stays a plain element.
        let unnamed_group = role == AccessibilityRole::Group && info.name_hint().is_none();
        if role != native
            && !unnamed_group
            && let Some(name) = aria_role(role)
        {
            element.set("role", name);
        }
        // An `<h2>` is of level 2 as it is.
        let native_heading = role == native && matches!(role, AccessibilityRole::Heading { .. });
        if let Some(level) = info.stated_level().filter(|_| !native_heading) {
            element.set("aria-level", level.to_string());
        }
        if let Some(name) = info.name_hint()
            && visible_text != Some(name)
            && element.tag != "img"
        {
            element.set("aria-label", name);
        }
        if let Some(description) = info.description_hint() {
            element.set("aria-description", description);
        }
        if let Some(id) = info.automation_id_hint() {
            element.set("data-automation-id", id);
        }
        let natively_focusable = is_focusable_tag(&element.tag);
        // The tabs of a tab bar take the focus, so the bar itself is no stop.
        let by_itself = !natively_focusable && native != AccessibilityRole::TabList;
        if info.is_focusable() && by_itself && element.get("tabindex").is_none() {
            element.set("tabindex", "0");
        } else if !info.is_focusable()
            && natively_focusable
            && element.tag != "input"
            && element.tag != "select"
            && element.tag != "textarea"
        {
            element.set("tabindex", "-1");
        }
        let native_value = matches!(element.tag.as_str(), "progress" | "select" | "textarea")
            || (element.tag == "input"
                && matches!(
                    element.get("type"),
                    Some("range" | "number" | "text" | "password" | "date")
                ));
        match info.value() {
            Some(AccessibleValue::Range { min, max, current, .. }) if !native_value => {
                element.set("aria-valuemin", css::fixed3(min.get()));
                element.set("aria-valuemax", css::fixed3(max.get()));
                element.set("aria-valuenow", css::fixed3(current.get()));
            }
            Some(AccessibleValue::Text(text)) if !native_value => {
                element.set("aria-valuetext", text.clone());
            }
            _ => {}
        }
        let native_check =
            element.tag == "input" && matches!(element.get("type"), Some("checkbox" | "radio"));
        if let Some(checked) = info.checked_state()
            && !native_check
        {
            element.set(
                "aria-checked",
                match checked {
                    CheckedState::Checked => "true",
                    CheckedState::Unchecked => "false",
                    CheckedState::Mixed => "mixed",
                },
            );
        }
        if let Some(expanded) = info.expanded_state() {
            element.set("aria-expanded", expanded.to_string());
        }
        if let Some(selected) = info.selected_state() {
            element.set("aria-selected", selected.to_string());
        }
        if info.is_read_only() {
            if element.get("type") == Some("radio") {
                // ARIA knows a read-only group of radios, and no radio.
                element.set("aria-disabled", "true");
            } else if is_form_control(&element.tag) && !is_changed_all_the_same(element) {
                element.set("readonly", "");
                // Chromium tells nobody of a date that has the first alone.
                if element.get("type") == Some("date") {
                    element.set("aria-readonly", "true");
                }
            } else {
                element.set("aria-readonly", "true");
            }
        }
        if info.is_required() {
            if is_form_control(&element.tag) {
                element.set("required", "");
            } else {
                element.set("aria-required", "true");
            }
        }
        if info.is_busy() {
            element.set("aria-busy", "true");
        }
        match info.live_region() {
            LiveRegion::Off => {}
            LiveRegion::Polite => element.set("aria-live", "polite"),
            LiveRegion::Assertive => element.set("aria-live", "assertive"),
        }
        if let Some((index, size)) = info.position() {
            element.set("aria-posinset", index.to_string());
            element.set("aria-setsize", size.to_string());
        }
        if let Some(label) = info.labelled_by_node().and_then(|to| self.related(to)) {
            element.set("aria-labelledby", label);
        }
        let described: Vec<String> =
            info.described_by_nodes().filter_map(|to| self.related(to)).collect();
        if !described.is_empty() {
            element.set("aria-describedby", described.join(" "));
        }
        let controls: Vec<String> =
            info.controls_nodes().filter_map(|to| self.related(to)).collect();
        if !controls.is_empty() {
            element.set("aria-controls", controls.join(" "));
        }
    }
}

/// `select` with its `options`. A read-only one has no other to choose: HTML
/// has no such state for it.
fn options_element(
    mut select: Element,
    options: &[String],
    selected: Option<usize>,
    read_only: bool,
) -> Element {
    if selected.is_none() {
        // Nothing chosen: an empty, unselectable first option, so the
        // browser does not show the first real one as chosen.
        select = select.child(
            Element::new("option")
                .attr("value", "")
                .flag("selected", true)
                .flag("disabled", true)
                .flag("hidden", true),
        );
    }
    for (index, option) in options.iter().enumerate() {
        select = select.child(
            Element::new("option")
                .attr("value", index.to_string())
                .flag("selected", selected == Some(index))
                .flag("disabled", read_only && selected != Some(index))
                .text(option.clone()),
        );
    }
    select
}

/// A child of a `<ul>`: an element that can be a list item itself becomes
/// one; any other is wrapped in one.
fn as_list_item(mut item: Element) -> Element {
    if matches!(item.tag.as_str(), "span" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        "li".clone_into(&mut item.tag);
        item.attrs.retain(|(name, value)| !(name == "role" && value == "listitem"));
        return item;
    }
    let key = item.key.take();
    let mut wrapper = Element::new("li").attr("class", "rn").child(item);
    wrapper.key = key;
    wrapper
}

/// The flow the children of `node`, a column or a grid, are laid out in.
fn column_inner(node: &Node) -> Flow {
    node.grid_style().map_or_else(
        || Flow::Column(node.column_style().unwrap_or_default().align_items),
        |grid| Flow::Grid(grid.columns.len()),
    )
}

/// The flow a column's children are laid out in, for a caller realizing
/// one child outside a whole tree.
#[must_use]
pub const fn column_flow(align_items: Alignment) -> Flow {
    Flow::Column(align_items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, CalendarDate, ItemExtent, VirtualListStyle, rsx,
    };

    fn realize(node: &Node) -> (Element, StyleSheet) {
        let mut sheet = StyleSheet::new();
        let element = Realizer::new(&mut sheet, "", node).root(node);
        (element, sheet)
    }

    #[test]
    fn marks_do_not_print_the_forms_token() {
        let marks = Marks { csrf: "zq-marker".into(), ..Marks::default() };
        let printed = format!("{marks:?}");
        assert!(!printed.contains("zq-marker"), "{printed}");
    }

    #[test]
    fn a_label_is_a_span_and_a_heading_is_a_heading() {
        let (label, _) = realize(&Node::label("title", "Notes"));
        assert_eq!(label.tag, "span");
        assert_eq!(label.children, vec![Child::Text("Notes".into())]);
        let heading = Node::label("title", "Notes")
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Heading { level: 2 }));
        let (heading, _) = realize(&heading);
        assert_eq!(heading.tag, "h2");
        assert!(heading.get("role").is_none(), "an h2 needs no role");
    }

    // L6-F28
    #[test]
    fn a_masked_field_is_a_password_input_and_says_no_value() {
        let secret = Node::text_input("secret", "zq-marker")
            .with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).text_value("zq-marker"),
            )
            .masked(true);
        let (element, _) = realize(&secret);
        assert_eq!(element.get("type"), Some("password"));
        assert_eq!(element.get("aria-valuetext"), None);
        assert!(!crate::html::render(&element).contains("zq-marker"), "the page's markup");
        assert!(!format!("{element:?}").contains("zq-marker"), "{element:?}");
    }

    #[test]
    fn both_syntaxes_realize_the_same_element() {
        let builder =
            Node::column("root", [Node::button("go", "Go"), Node::text_input("name", "Ada")]);
        let markup = rsx! {
            <Column key="root">
                <Button key="go" text="Go" />
                <TextInput key="name" value="Ada" />
            </Column>
        };
        assert_eq!(realize(&builder), realize(&markup));
    }

    #[test]
    fn a_charts_virtual_elements_are_an_accessible_tree_inside_it() {
        let bar = |key: &str, name: &str| {
            VirtualElement::new(
                key,
                AccessibilityInfo::new(AccessibilityRole::Cell).name(name),
                rustnative_core::Rect::new(0, 0, 10, 10),
            )
        };
        let row = VirtualElement::new(
            "row",
            AccessibilityInfo::new(AccessibilityRole::Group)
                .name("Q1")
                .element(bar("sales", "Sales 1.2M"))
                .element(bar("costs", "Costs 0.8M")),
            rustnative_core::Rect::new(0, 0, 20, 10),
        );
        let chart = Node::column("chart", []).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Canvas).name("Sales").element(row),
        );
        let (element, _) = realize(&chart);
        assert_eq!(element.get("role"), Some("figure"), "an img would hide its children");
        let Some(Child::Element(tree)) = element.children.last() else { panic!("the tree") };
        assert_eq!(tree.get("class"), Some("rn-virtual"));
        let Child::Element(group) = &tree.children[0] else { panic!("the row") };
        assert_eq!((group.get("role"), group.get("aria-label")), (Some("group"), Some("Q1")));
        let Child::Element(cell) = &group.children[1] else { panic!("a bar") };
        assert_eq!(cell.get("role"), Some("cell"));
        assert_eq!(cell.get("aria-label"), Some("Costs 0.8M"));
        assert_eq!(cell.get("data-element"), Some("chart~costs"));
        assert_eq!(cell.get("data-actions"), None, "an element with no actions declares none");

        let bar = VirtualElement::new(
            "q1",
            AccessibilityInfo::new(AccessibilityRole::Button)
                .name("Q1")
                .action(rustnative_core::AccessibleActionKind::Invoke)
                .action(rustnative_core::AccessibleActionKind::Increment),
            rustnative_core::Rect::new(0, 0, 10, 10),
        );
        let chart = Node::column("chart", [])
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Canvas).element(bar));
        let (element, _) = realize(&chart);
        let Some(Child::Element(tree)) = element.children.last() else { panic!("the tree") };
        let Child::Element(bar) = &tree.children[0] else { panic!("the bar") };
        assert_eq!(bar.get("data-actions"), Some("invoke increment"));
        assert_eq!(
            bar.get("tabindex"),
            Some("-1"),
            "focusable by assistive technology, no tab stop"
        );
    }

    #[test]
    fn a_nodes_gesture_policy_is_stated_for_the_browser() {
        use rustnative_core::{GesturePolicy, InputInterest};
        let with = |policy| {
            realize(
                &Node::label("pad", "Pad")
                    .with_input(InputInterest::new().pointer().gesture_policy(policy)),
            )
            .0
        };
        assert_eq!(with(GesturePolicy::Exclusive).get("data-gestures"), Some("exclusive"));
        assert_eq!(with(GesturePolicy::DeferToHost).get("data-gestures"), Some("defer"));
        assert_eq!(realize(&Node::label("plain", "Plain")).0.get("data-gestures"), None);
    }

    #[test]
    fn a_list_of_list_items_is_a_ul() {
        let items = ["one", "two"].map(|text| {
            Node::label(text, text)
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::ListItem))
        });
        let list = Node::column("list", items)
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List));
        let (element, _) = realize(&list);
        assert_eq!(element.tag, "ul");
        let Child::Element(first) = &element.children[0] else { panic!("an element") };
        assert_eq!(first.tag, "li");
        assert!(first.get("role").is_none());
    }

    /// Where in the list each of its items lies in the element, and whether
    /// it says that it is elsewhere.
    fn lying(count: usize, indices: &[usize]) -> (u64, Vec<(u64, bool)>, u64) {
        let extents = VirtualListStyle::new(count, ItemExtent::Fixed(20)).extents();
        let indices: Vec<_> = indices.iter().copied().map(Some).collect();
        let Lying { origin, items, after } = Lying::of(&extents, &indices);
        let mut end = 0;
        let places = items.iter().zip(&indices).map(|(item, index)| {
            let place = end + item.gap;
            end = place + 20;
            let far = item.far.is_some();
            assert!(!far || item.far == index.map(|index| index as u64 * 20));
            (origin + place, far)
        });
        let places = places.collect();
        (origin, places, end + after)
    }

    // Found by U20c: a row kept realized far from the others lay against them.
    #[test]
    fn a_row_kept_from_elsewhere_in_a_list_lies_where_it_is() {
        let near = |index: u64| (index * 20, false);
        assert_eq!(
            lying(100, &[0, 50, 51, 52, 99]),
            (0, vec![near(0), near(50), near(51), near(52), near(99)], 2_000)
        );
        assert_eq!(lying(100, &[]), (0, vec![], 2_000));

        // In one longer than an element, as far as its content goes: past
        // that at its ends, and saying where it is.
        let count = 200_000_000;
        let step = 1 << 20;
        let start = 150_000_000 * 20_u64;
        let origin = (start / step - 1) * step;
        let rows = [0, 1, 149_990_000, 150_000_000, 150_000_001, 150_000_002, count - 1];
        let (from, places, length) = lying(count, &rows);
        assert_eq!((from, length), (origin, LONGEST));
        assert_eq!(places[..2], [(origin, true), (origin + 20, true)]);
        assert_eq!(places[2..6], [149_990_000, 150_000_000, 150_000_001, 150_000_002].map(near));
        assert_eq!(places[6], (origin + LONGEST - 20, true));
        // The end of the list is the end of the content.
        let (from, places, length) = lying(count, &[0, count - 2, count - 1]);
        assert_eq!(from + length, count as u64 * 20);
        assert_eq!(places[1..], [near(count as u64 - 2), near(count as u64 - 1)]);
    }

    #[test]
    fn controls_are_their_form_elements() {
        let (check, _) = realize(&Node::checkbox("agree", "I agree", true));
        assert_eq!(check.tag, "label");
        let Child::Element(input) = &check.children[0] else { panic!("an input") };
        assert_eq!(
            (input.get("type"), input.get("checked"), input.get("id")),
            (Some("checkbox"), Some(""), Some("agree"))
        );
        let (date, _) =
            realize(&Node::date_picker("when", CalendarDate::new(2026, 9, 27).expect("a date")));
        assert_eq!(date.get("value"), Some("2026-09-27"));
        let (toggle, _) = realize(&Node::toggle("wifi", "Wi-Fi", false));
        let Child::Element(input) = &toggle.children[0] else { panic!("an input") };
        assert_eq!(input.get("role"), Some("switch"));
    }

    // L7-F25: options that are components, each with a radio of the same key.
    #[test]
    fn options_that_post_one_value_are_reported() {
        let radio = |value: &str| {
            Element::new("input").attr("type", "radio").attr("name", "size").attr("value", value)
        };
        let problems = |values: [&str; 2]| {
            let mut sheet = StyleSheet::new();
            let mut realizer = Realizer::new(&mut sheet, "", &Node::label("root", ""));
            let form = Element::new("form").attr("id", "order");
            realizer.check_fields(&form.child(radio(values[0])).child(radio(values[1])));
            realizer.field_problems().join("\n")
        };
        assert_eq!(problems(["small", "large"]), "");
        assert!(problems(["radio", "radio"]).contains("post \"radio\""), "told apart by nobody");
    }

    #[test]
    fn disabled_hidden_and_relationships() {
        let tree = Node::column(
            "form",
            [
                Node::label("caption", "Volume"),
                Node::slider("volume", 3, 0, 10)
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::Slider).labelled_by("caption"),
                    )
                    .disabled(true),
                Node::label("gone", "x").hidden(true),
            ],
        );
        let (element, _) = realize(&tree);
        let Child::Element(slider) = &element.children[1] else { panic!() };
        assert_eq!(slider.get("aria-labelledby"), Some("caption"));
        assert_eq!(slider.get("disabled"), Some(""));
        let Child::Element(gone) = &element.children[2] else { panic!() };
        assert_eq!(gone.get("hidden"), Some(""));
    }

    // Web review, small: it said `aria-disabled`, and was followed.
    #[test]
    fn a_disabled_link_goes_nowhere() {
        let gone = Node::column("gone", [Node::link("inside", "x")]).disabled(true);
        let own = Node::link("own", "x").disabled(true);
        let tree = Node::column("page", [gone, own, Node::link("on", "x")]);
        let (element, _) = realize(&tree);
        let html = crate::html::render(&element);
        assert_eq!(html.matches("<a ").count(), 3, "{html}");
        assert_eq!(html.matches(" href=").count(), 1, "{html}");
        // And is still a link to a screen reader, a disabled one.
        assert_eq!(html.matches(" role=\"link\"").count(), 2, "{html}");
    }

    // L3-F46: a control in a disabled container could still be used.
    #[test]
    fn what_is_inside_a_disabled_container_is_disabled() {
        let form = Node::column("form", [Node::button("go", "Go"), Node::label("note", "x")]);
        let tree = Node::column("page", [form.disabled(true), Node::button("other", "Other")]);
        let (element, _) = realize(&tree);
        let Child::Element(form) = &element.children[0] else { panic!() };
        assert_eq!(form.get("aria-disabled"), Some("true"));
        let Child::Element(go) = &form.children[0] else { panic!() };
        assert_eq!(go.get("disabled"), Some(""));
        let Child::Element(other) = &element.children[1] else { panic!() };
        assert_eq!(other.get("disabled"), None, "not inside it");
    }
}
