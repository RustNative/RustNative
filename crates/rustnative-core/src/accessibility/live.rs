//! When a live region is spoken: the one rule for every backend that
//! announces regions itself (UI Automation, GTK, Android). A browser speaks
//! `aria-live` by its own rule, and a terminal has no way to speak.
//!
//! - **What a region says** is its value, else its name, else the text of
//!   what is in it ([`AccessibilityTree::live_name_of`]).
//! - **What is spoken** is a text the person has not heard: one that differs
//!   from what the region last said. So a value that is back at what was
//!   last spoken is not spoken again. A region that appears, is shown again,
//!   or becomes live has said nothing yet, and says its text; so does one
//!   that was empty in between.
//! - **What comes with its surroundings is known**, for a screen reader reads
//!   a new window, and a person goes to a new page or row to hear it. That is
//!   what a window shows first, and a polite region whose holder (its nearest
//!   exposed ancestor; a virtual element's is its node) appears or is shown
//!   again in the same render, or is a virtual list: a tab's page, a
//!   dialog's text, rows scrolled in. It speaks when it changes. An assertive
//!   region, and one whose role is [`AccessibilityRole::Alert`], always
//!   speaks. So put the live mode of a message that arrives in a container
//!   of its own on that container, or make it an alert.
//! - **Polite regions share one interval** ([`LiveAnnouncements::INTERVAL`])
//!   for the window: a change at rest is spoken at once, and what changes
//!   after it when the interval is over, with what it says by then. So a
//!   counter at 60 Hz is spoken once a second, not 60 times, and the value it
//!   comes to rest at always is.
//! - **At most [`LiveAnnouncements::TOGETHER`] of them speak at a time**, the
//!   one that has waited longest first, those of one render in the order of
//!   the tree. The rest wait for the next interval.
//! - **An assertive region waits for itself only**, at most once per
//!   interval, never behind another one, and is first of those that are due.
//!   Several that are due together are all given, in the same order: a host
//!   that can cut short what is being said does so once, for the first one
//!   it has something to announce by, or each would cut short the one before
//!   it. One that comes in a later render does cut short what is being said,
//!   an assertive one too: that is what assertive asks for. Focus does not
//!   pass through here at all.
//! - A region that is gone, hidden, or no longer live has nothing waiting.
//! - The value of a masked field is neither kept nor spoken, and a field
//!   whose mask is put on or taken off has not changed what it says; a new
//!   name that came with that, or waited then, is spoken.
//! - [`LiveAnnouncements::next_deadline`] is `None` while nothing waits, and
//!   then the host has no timer.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use super::tree::typed_in;
use super::{
    AccessibilityInfo, AccessibilityRole, AccessibilityTree, AccessibleNode, AccessibleValue,
    LiveRegion,
};
use crate::identity::NodeId;
use crate::reconcile::TreeSnapshot;

/// A live region's change, to be spoken now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    /// The node that is the region, or holds it.
    pub node: NodeId,
    /// The virtual element of `node` that is the region, if one is.
    pub element: Option<NodeId>,
    /// What it says: its value, else its name, else the text of what is in
    /// it.
    pub text: String,
    /// Whether it interrupts ([`LiveRegion::Assertive`]) or waits its turn.
    pub live: LiveRegion,
}

/// One window's live regions, and which of them wait to be announced. See
/// the module documentation for the rule.
///
/// The time is the host's: any clock that does not go back, always the same
/// one.
///
/// # Example
///
/// <!-- single-syntax: the example is about when a region speaks, which is the same for a tree from either syntax -->
///
/// ```
/// use std::collections::HashSet;
/// use std::time::Duration;
///
/// use rustnative_core::{
///     AccessibilityInfo, AccessibilityRole, AccessibilityTree, LiveAnnouncements, LiveRegion,
///     Node, TreeSnapshot,
/// };
///
/// let mut snapshot = TreeSnapshot::default();
/// let mut tree = AccessibilityTree::default();
/// let mut live = LiveAnnouncements::default();
/// let mut show = |live: &mut LiveAnnouncements, count: u32| {
///     let status = AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite);
///     let node = Node::label("count", count.to_string()).with_accessibility(status);
///     let diff = snapshot.update(&node, None)?;
///     let touched = AccessibilityTree::touched(&snapshot, &diff, &mut HashSet::new(), |_| {});
///     tree.update(&snapshot, &diff);
///     live.commit(&tree, &snapshot, &touched);
///     Ok::<(), rustnative_core::TreeError>(())
/// };
///
/// show(&mut live, 0)?;
/// assert_eq!(live.next_deadline(), None, "a screen reader reads a new window itself");
/// show(&mut live, 1)?;
/// assert_eq!(live.take_due(Duration::ZERO)[0].text, "1");
/// show(&mut live, 2)?;
/// show(&mut live, 3)?;
/// assert!(live.take_due(Duration::from_millis(16)).is_empty());
/// assert_eq!(live.next_deadline(), Some(LiveAnnouncements::INTERVAL));
/// assert_eq!(live.take_due(LiveAnnouncements::INTERVAL)[0].text, "3");
/// assert_eq!(live.next_deadline(), None);
/// # Ok::<(), rustnative_core::TreeError>(())
/// ```
#[derive(Debug, Default)]
pub struct LiveAnnouncements {
    /// A node's own region, then those of its virtual elements, in order.
    regions: HashMap<NodeId, Vec<Region>>,
    /// Whether the window has shown something.
    begun: bool,
    /// The elements the last commit left exposed.
    shown: HashSet<NodeId>,
    /// How many commits there were: how long a region waits is counted in it.
    turn: u64,
    /// When polite regions were last announced.
    polite: Option<Duration>,
}

/// A live region as the last commit left it.
#[derive(Debug)]
struct Region {
    element: Option<NodeId>,
    live: LiveRegion,
    /// Whether it speaks also when it comes with its surroundings.
    urgent: bool,
    masked: bool,
    /// Its name, or the text in it, which it says when it has no value.
    name: Option<String>,
    /// What it says now, if anything.
    text: Option<String>,
    /// A name to say before that: it is new, and the mask went with it.
    renamed: Option<String>,
    /// Whether it is no longer there.
    gone: bool,
    /// What the person last heard of it, or saw as the window opened.
    said: Option<String>,
    /// When it was last announced as an assertive one.
    announced: Option<Duration>,
    /// The commit since which it waits, if it does.
    since: u64,
    /// Where its node is in the tree, while several regions wait.
    place: Vec<usize>,
}

impl Region {
    fn new(
        element: Option<NodeId>,
        info: &AccessibilityInfo,
        masked: bool,
        name: impl FnOnce() -> Option<String>,
    ) -> Option<Self> {
        let live = info.live_region();
        if live == LiveRegion::Off {
            return None;
        }
        let value = info.value().filter(|_| !masked).map(|value| match value {
            AccessibleValue::Text(text) => text.clone(),
            AccessibleValue::Range { current, .. } => current.get().to_string(),
        });
        let name = name().filter(|name| !name.is_empty());
        let text = value.filter(|value| !value.is_empty()).or_else(|| name.clone());
        Some(Self {
            element,
            live,
            urgent: live == LiveRegion::Assertive || info.role() == AccessibilityRole::Alert,
            masked,
            name,
            text,
            renamed: None,
            gone: false,
            said: None,
            announced: None,
            since: 0,
            place: Vec::new(),
        })
    }

    /// Takes over what the person heard of `old`, this region as it was.
    fn follow(&mut self, old: Self) {
        self.announced = old.announced;
        if old.masked == self.masked {
            // Emptied, what it says next is news again.
            self.said = old.said.filter(|_| self.text.is_some());
            self.renamed = old.renamed.and(self.name.clone());
            return;
        }
        // The name they know it by: heard, or beside a value.
        let known = match old.renamed {
            Some(_) => None,
            None if old.text == old.name => old.said,
            None => old.name,
        };
        if self.text == self.name {
            self.said = known;
        } else {
            self.said.clone_from(&self.text);
            self.renamed = self.name.clone().filter(|name| known.as_ref() != Some(name));
        }
    }

    fn waits(&self) -> bool {
        self.renamed.is_some() || (self.text.is_some() && self.text != self.said)
    }

    /// The earliest time it may be announced; `polite` is when polite ones
    /// last were.
    fn due(&self, polite: Option<Duration>) -> Duration {
        let last = if self.live == LiveRegion::Assertive { self.announced } else { polite };
        last.map_or(Duration::ZERO, |at| at.saturating_add(LiveAnnouncements::INTERVAL))
    }
}

/// The live regions of `node`: itself, then its virtual elements.
fn regions_of(
    tree: &AccessibilityTree,
    snapshot: &TreeSnapshot,
    node: &AccessibleNode,
) -> Vec<Region> {
    let masked = snapshot.get(node.id).is_some_and(|node| node.masked);
    // Without a name and a value, what it holds is still said: a slider the
    // application described by its role alone.
    let held = || node.text.clone().filter(|_| !typed_in(snapshot, node));
    let name = || tree.live_name_of(snapshot, node.id).or_else(held);
    let mut regions: Vec<_> = Region::new(None, &node.info, masked, name).into_iter().collect();
    let mut elements: Vec<_> = node.info.elements().iter().rev().collect();
    while let Some(element) = elements.pop() {
        let info = element.info();
        let name = || info.name_hint().map(str::to_owned);
        regions.extend(Region::new(Some(element.id()), info, false, name));
        elements.extend(info.elements().iter().rev());
    }
    regions
}

impl LiveAnnouncements {
    /// The shortest time between two announcements: of a window's polite
    /// regions together, and of one assertive region.
    pub const INTERVAL: Duration = Duration::from_secs(1);

    /// The most polite regions announced at a time.
    pub const TOGETHER: usize = 3;

    /// Notes what the live regions say after a render: `tree` and `snapshot`
    /// as that render left them, `touched` the nodes it may have changed
    /// ([`AccessibilityTree::touched`]). Then the host takes what is due
    /// ([`Self::take_due`]) and sets its timer for [`Self::next_deadline`].
    ///
    /// What the first commit shows is not announced: keep one of these for
    /// as long as the window's native views, and start with a new one when
    /// the views are made again.
    pub fn commit(
        &mut self,
        tree: &AccessibilityTree,
        snapshot: &TreeSnapshot,
        touched: &[NodeId],
    ) {
        let opens = !std::mem::replace(&mut self.begun, true);
        self.turn += 1;
        for id in touched {
            if tree.node(*id).is_some_and(|node| holds_region(&node.info)) {
                self.regions.entry(*id).or_default();
            }
        }
        // ponytail: every region there is, is read again at each render, a
        // cost of the regions, not the tree: what is in one changes without
        // it. Its ancestors from each touched node, if a window has hundreds.
        for (id, regions) in &mut self.regions {
            let mut before = std::mem::take(regions);
            let mut parent = None;
            if let Some(node) = tree.node(*id) {
                *regions = regions_of(tree, snapshot, node);
                parent = node.parent;
            }
            // Whether what is new in `holder` (`None`: the window) comes with
            // it, or as a row does.
            let arrives = |holder: Option<NodeId>| {
                holder.is_some_and(|holder| {
                    let list = snapshot.get(holder).is_some_and(|it| it.virtualization.is_some());
                    list || !self.shown.contains(&holder)
                })
            };
            for region in &mut *regions {
                let old = before.iter().position(|old| old.element == region.element);
                let old = old.map(|at| before.swap_remove(at));
                let appears = old.as_ref().is_none_or(|old| old.gone);
                region.since =
                    old.as_ref().filter(|old| old.waits()).map_or(self.turn, |old| old.since);
                if let Some(old) = old {
                    region.follow(old);
                }
                let holder = region.element.map_or(parent, |_| Some(*id));
                if appears && (opens || (!region.urgent && arrives(holder))) {
                    region.said.clone_from(&region.text);
                    region.renamed = None;
                }
            }
            // One that is gone is kept while it may not be announced again,
            // or one that comes and goes would be announced each time.
            regions.extend(before.into_iter().filter(|old| old.announced.is_some()).map(|old| {
                Region { gone: true, name: None, text: None, renamed: None, said: None, ..old }
            }));
        }
        self.regions.retain(|_, regions| !regions.is_empty());
        for id in touched {
            if tree.node(*id).is_some() {
                self.shown.insert(*id);
            } else {
                self.shown.remove(id);
            }
        }
        if self.shown.len() != tree.ids().len() {
            // Some were removed, which `touched` does not name.
            self.shown = tree.ids().collect();
        }
        let mut waiting: Vec<_> =
            self.regions.iter_mut().filter(|(_, all)| all.iter().any(Region::waits)).collect();
        if waiting.len() > 1 {
            let mut indices = HashMap::new();
            for (id, regions) in &mut waiting {
                let place = tree.place_of(**id, &mut indices);
                regions.iter_mut().for_each(|region| region.place.clone_from(&place));
            }
        }
    }

    /// The announcements to make at `now`: every assertive one that is due,
    /// then at most [`Self::TOGETHER`] polite ones, each kind by how long it
    /// has waited and then in the order of the tree. Each is given once.
    #[must_use]
    pub fn take_due(&mut self, now: Duration) -> Vec<Announcement> {
        let polite = self.polite;
        let mut due = Vec::new();
        for (node, regions) in &mut self.regions {
            regions.retain(|region| !region.gone || region.due(polite) > now);
            for (index, region) in regions.iter_mut().enumerate() {
                if !region.waits() || region.due(polite) > now {
                    continue;
                }
                let assertive = region.live == LiveRegion::Assertive;
                let order = (!assertive, region.since, region.place.clone(), index);
                due.push((order, *node, region));
            }
        }
        due.sort_by(|(one, ..), (other, ..)| one.cmp(other));
        let assertive = due.iter().filter(|((polite, ..), ..)| !polite).count();
        due.truncate(assertive + Self::TOGETHER);
        if due.len() > assertive {
            self.polite = Some(now);
        }
        let said = due.into_iter().filter_map(|(_, node, region)| {
            let text = region.renamed.take().or_else(|| {
                region.said.clone_from(&region.text);
                region.text.clone()
            })?;
            let Region { element, live, .. } = *region;
            if live == LiveRegion::Assertive {
                region.announced = Some(now);
            }
            Some(Announcement { node, element, text, live })
        });
        said.collect()
    }

    /// When [`Self::take_due`] next has something to give: `None` while
    /// nothing waits. A time already past means now.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        let regions = self.regions.values().flatten();
        regions.filter(|region| region.waits()).map(|region| region.due(self.polite)).min()
    }
}

/// Whether what `info` describes, or a virtual element of it, is a region.
fn holds_region(info: &AccessibilityInfo) -> bool {
    info.live_region() != LiveRegion::Off
        || info.elements().iter().any(|element| holds_region(element.info()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::super::{AccessibilityRole, VirtualElement};
    use super::*;
    use crate::layout::Rect;
    use crate::node::Node;
    use crate::virtualization::{ItemExtent, VirtualListStyle};

    const FRAME: Duration = Duration::from_millis(16);

    /// A window as a backend keeps it, on a clock the test moves.
    #[derive(Default)]
    struct Host {
        snapshot: TreeSnapshot,
        tree: AccessibilityTree,
        watched: HashSet<NodeId>,
        live: LiveAnnouncements,
        now: Duration,
    }

    impl Host {
        /// Renders `nodes` and says what is spoken then.
        fn show(&mut self, nodes: impl IntoIterator<Item = Node>) -> Vec<String> {
            let diff = self.snapshot.update(&Node::column("root", nodes), None).unwrap();
            let touched =
                AccessibilityTree::touched(&self.snapshot, &diff, &mut self.watched, |_| {});
            self.tree.update(&self.snapshot, &diff);
            self.live.commit(&self.tree, &self.snapshot, &touched);
            self.speak()
        }

        fn speak(&mut self) -> Vec<String> {
            self.live.take_due(self.now).into_iter().map(|said| said.text).collect()
        }

        /// Sleeps until the timer, as a host does.
        fn timer(&mut self) -> Vec<String> {
            self.now = self.now.max(self.live.next_deadline().expect("a timer"));
            self.speak()
        }
    }

    fn status(key: &str, text: &str, live: LiveRegion) -> Node {
        Node::label(key, text)
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Status).live(live))
    }

    fn polite(text: &str) -> [Node; 1] {
        [status("status", text, LiveRegion::Polite)]
    }

    // L3.7.4
    #[test]
    fn a_counter_at_60_hz_is_spoken_once_an_interval_and_its_last_value_always() {
        let mut host = Host::default();
        assert!(host.show(polite("0")).is_empty(), "the window opens with it");
        let mut spoken = Vec::new();
        for count in 1..=300 {
            host.now += FRAME;
            let said = host.show(polite(&count.to_string()));
            assert!(said.iter().all(|text| *text == count.to_string()), "the value of now");
            spoken.extend(said.into_iter().map(|text| (host.now, text)));
        }
        spoken.extend(host.timer().into_iter().map(|text| (host.now, text)));
        assert_eq!(spoken.first().unwrap().1, "1", "the first change at once");
        assert_eq!(spoken.last().unwrap().1, "300", "the value it rests at");
        assert!(spoken.len() <= 6, "300 changes in 4.8 s: {spoken:?}");
        assert!(
            spoken.windows(2).all(|two| two[1].0 >= two[0].0 + LiveAnnouncements::INTERVAL),
            "{spoken:?}"
        );
        assert_eq!(host.live.next_deadline(), None, "and no timer after it");
    }

    #[test]
    fn a_region_at_rest_speaks_at_once() {
        let mut host = Host::default();
        host.show(polite("Ready"));
        assert_eq!(host.show(polite("Saving")), ["Saving"]);
        assert_eq!(host.show(polite("Saving")), [] as [&str; 0]);
        assert_eq!(host.live.next_deadline(), None);
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show(polite("Saved")), ["Saved"]);
    }

    #[test]
    fn an_assertive_region_waits_for_no_polite_one() {
        let mut host = Host::default();
        let both = |status_text: &str, alarm: &str| {
            [
                status("status", status_text, LiveRegion::Polite),
                status("alarm", alarm, LiveRegion::Assertive),
            ]
        };
        host.show(both("a", "none"));
        assert_eq!(host.show(both("b", "none")), ["b"]);
        host.now += FRAME;
        assert!(host.show(both("c", "none")).is_empty(), "the polite one waits");
        assert_eq!(host.show(both("c", "Fire")), ["Fire"], "the assertive one does not");
        assert!(host.show(both("c", "Flood")).is_empty(), "at most once an interval");
        assert_eq!(host.show(both("c", "Fire")).len(), 0);
        assert_eq!(host.timer(), ["c"]);
        host.now += LiveAnnouncements::INTERVAL * 2;
        assert_eq!(host.show(both("d", "Out")), ["Out", "d"], "and it is first");
    }

    #[test]
    fn a_region_that_becomes_assertive_does_not_wait_out_what_it_said_politely() {
        let mut host = Host::default();
        host.show(polite("a"));
        assert_eq!(host.show(polite("b")), ["b"]);
        host.now += FRAME;
        let urgent = |text| [status("status", text, LiveRegion::Assertive)];
        assert_eq!(host.show(urgent("c")), ["c"]);
        host.now += FRAME;
        assert!(host.show(urgent("d")).is_empty(), "assertive ones are limited too");
        assert_eq!(host.timer(), ["d"]);
    }

    #[test]
    fn a_region_that_is_gone_hidden_or_off_says_nothing_and_leaves_no_timer() {
        let ends: [fn() -> Vec<Node>; 4] = [
            Vec::new,
            || polite("c").map(|node| node.hidden(true)).to_vec(),
            || vec![status("status", "c", LiveRegion::Off)],
            || polite("").to_vec(),
        ];
        for (which, end) in ends.into_iter().enumerate() {
            let mut host = Host::default();
            host.show(polite("a"));
            host.show(polite("b"));
            host.show(polite("c"));
            assert!(host.live.next_deadline().is_some(), "`c` waits");
            assert!(host.show(end()).is_empty(), "end {which}");
            assert_eq!(host.live.next_deadline(), None, "end {which}");
            host.now += LiveAnnouncements::INTERVAL * 2;
            assert!(host.speak().is_empty(), "end {which}");
        }
    }

    #[test]
    fn a_virtual_element_is_a_region_of_its_own() {
        let mut host = Host::default();
        let chart = |name: &str| {
            let point = AccessibilityInfo::new(AccessibilityRole::Status)
                .name(name)
                .live(LiveRegion::Polite);
            let point = VirtualElement::new("point", point, Rect::new(0, 0, 1, 1));
            [Node::column("chart", []).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::Canvas).name("Chart").element(point),
            )]
        };
        host.show(chart("Jan"));
        host.show(chart("Feb"));
        host.show(chart("Mar"));
        host.now += LiveAnnouncements::INTERVAL;
        let said = host.live.take_due(host.now);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].node, NodeId::from_key("chart"));
        assert_eq!(said[0].element, Some(NodeId::from_key("point")));
        assert_eq!(said[0].text, "Mar");
    }

    // U36b review, L1: a field's error, which appears with its text, was
    // never spoken.
    #[test]
    fn a_region_that_appears_or_is_shown_again_says_its_text_and_a_new_window_nothing() {
        let mut host = Host::default();
        assert!(host.show(polite("Welcome")).is_empty(), "the window opens with it");
        let error = |text: &str| {
            [
                status("status", "Welcome", LiveRegion::Polite),
                status("error", text, LiveRegion::Assertive),
            ]
        };
        assert_eq!(host.show(error("Too short")), ["Too short"], "it appears");
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show(polite("Welcome")), [] as [&str; 0]);
        assert_eq!(host.show(error("Too short")), ["Too short"], "it appears again");
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show(error("Too short").map(|node| node.hidden(true))), [] as [&str; 0]);
        assert_eq!(host.show(error("Too short")), ["Too short", "Welcome"], "they are shown again");
        host.now += FRAME;
        host.show(polite("Welcome"));
        assert!(host.show(error("Too short")).is_empty(), "one that comes and goes waits too");
        assert_eq!(host.timer(), ["Too short"]);
        // An activity made again has new views, and a new list of them.
        let mut again = Host::default();
        assert_eq!(again.show(error("Too short")), [] as [&str; 0]);
    }

    // U36b review, L2: a toast is a row with a label in it.
    #[test]
    #[cfg_attr(miri, ignore = "it takes minutes there")]
    fn a_region_without_a_name_says_what_is_in_it() {
        let toast = |children: Vec<Node>| {
            let info = AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite);
            [Node::row("toast", children).with_accessibility(info)]
        };
        let typed = |text: &str, masked: bool| Node::text_input("typed", text).masked(masked);
        let label = |text: &str| Node::column("inner", [Node::label("text", text)]);
        let mut host = Host::default();
        host.show([]);
        let shown = toast(vec![label("Saved"), Node::button("undo", "Undo")]);
        assert_eq!(host.show(shown), ["Saved Undo"], "in the order of the tree");
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show(toast(vec![label("Sent")])), ["Sent"], "only the label changed");
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show(toast(vec![label("Sent"), typed("s3cret", true)])), [] as [&str; 0]);
        assert_eq!(host.show(toast(vec![label("Sent"), typed("s3cret", false)])), [] as [&str; 0]);
        let own = status("own", "Mine", LiveRegion::Polite);
        assert_eq!(host.show(toast(vec![label("Sent"), own])), ["Mine"], "it speaks for itself");
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show(toast(vec![label("")])).len(), 0);
        let many = (0..5_000).map(|at| Node::label(format!("{at}"), "ab")).collect();
        assert_eq!(host.show(toast(many))[0].len(), AccessibilityTree::REGION_ELEMENTS * 3 - 1);
        host.now += LiveAnnouncements::INTERVAL;
        let long = host.show(toast(vec![label(&"é".repeat(5_000))]));
        assert_eq!(long[0].chars().count(), AccessibilityTree::REGION_CHARS);
    }

    // U36b review, L4 and L6.
    #[test]
    fn only_a_text_the_person_has_not_heard_is_news() {
        let mut host = Host::default();
        host.show(polite("a"));
        assert_eq!(host.show(polite("b")), ["b"]);
        host.now += FRAME;
        host.show(polite("c"));
        assert!(host.live.next_deadline().is_some());
        host.show(polite("b"));
        assert_eq!(host.live.next_deadline(), None, "it is back at what was spoken");
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.speak(), [] as [&str; 0]);
        host.show(polite(""));
        assert_eq!(host.show(polite("b")), ["b"], "emptied, it is news again");

        for name in [None, Some("Code")] {
            let field = |masked: bool| {
                let info = AccessibilityInfo::new(AccessibilityRole::TextInput);
                let info = name.map_or(info.clone(), |name| info.name(name));
                let field = Node::text_input("field", "s3cret")
                    .with_accessibility(info.text_value("s3cret").live(LiveRegion::Polite));
                [field.masked(masked)]
            };
            let mut host = Host::default();
            host.show(field(true));
            assert!(host.show(field(false)).is_empty(), "the mask alone went, {name:?}");
            assert!(host.show(field(true)).is_empty(), "and is back, {name:?}");
        }
    }

    // U36b review, L8.
    #[test]
    fn polite_regions_share_one_interval_and_the_first_to_wait_speaks_first() {
        let mut host = Host::default();
        let three = |texts: [&str; 3]| {
            let [one, two, three] = texts;
            [("one", "a", one), ("two", "b", two), ("three", "c", three)].map(
                |(column, key, text)| Node::column(column, [status(key, text, LiveRegion::Polite)]),
            )
        };
        host.show(three(["1", "1", "1"]));
        assert_eq!(host.show(three(["1", "2", "1"])), ["2"]);
        host.now += FRAME;
        assert!(host.show(three(["1", "2", "3"])).is_empty(), "another region waits as well");
        assert_eq!(host.show(three(["1", "4", "3"])), [] as [&str; 0]);
        assert_eq!(host.show(three(["5", "4", "3"])), [] as [&str; 0]);
        assert_eq!(host.timer(), ["3", "4", "5"], "the one that waited longest first");
        assert_eq!(host.live.next_deadline(), None);
    }

    // U36b re-review, M1.
    #[test]
    fn what_comes_with_its_surroundings_is_known_and_an_alert_speaks() {
        let page = |key: &str, shown: bool, inside: Vec<Node>| {
            Node::column(key, inside)
                .hidden(!shown)
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::TabPanel))
        };
        let said = |key: &str, text: &str| status(key, text, LiveRegion::Polite);
        // A tab's page that is shown, with a chart's elements in it.
        let point = AccessibilityInfo::new(AccessibilityRole::Status);
        let point = point.name("Jan").live(LiveRegion::Polite);
        let chart = AccessibilityInfo::new(AccessibilityRole::Canvas).element(VirtualElement::new(
            "point",
            point,
            Rect::new(0, 0, 1, 1),
        ));
        let tabs = |at: usize, count: &str| {
            let chart = Node::column("chart", []).with_accessibility(chart.clone());
            let two = Node::column("two", [said("second", count), chart]);
            [page("a", at == 0, vec![said("first", "one")]), page("b", at == 1, vec![two])]
        };
        let mut host = Host::default();
        host.show(tabs(0, "two"));
        assert!(host.show(tabs(1, "two")).is_empty(), "a tab switch");
        assert_eq!(host.live.next_deadline(), None);
        assert_eq!(host.show(tabs(1, "three")), ["three"], "what changes there is news");
        host.now += LiveAnnouncements::INTERVAL;
        assert!(host.show(tabs(0, "three")).is_empty(), "and back");

        // A container that is inserted, removed, and inserted again.
        let mut host = Host::default();
        host.show([]);
        for _ in 0..2 {
            let form = page("form", true, vec![said("hint", "Eight letters")]);
            assert!(host.show([form]).is_empty(), "a region in a container that appears");
            let more = vec![said("hint", "Eight letters"), said("more", "Too short")];
            assert_eq!(host.show([page("form", true, more)]), ["Too short"], "in a shown one");
            host.show([]);
            host.now += LiveAnnouncements::INTERVAL;
        }
        let live = AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite);
        let live = Node::row("box", [Node::label("text", "Saved")]).with_accessibility(live);
        assert_eq!(host.show([live]), ["Saved"], "a container that is the region");
        host.now += LiveAnnouncements::INTERVAL;
        // Structure alone is not a holder.
        let plain = page("plain", true, vec![said("sent", "Sent")])
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::None));
        assert_eq!(host.show([plain]), ["Sent"]);
        host.now += LiveAnnouncements::INTERVAL;
        let alert = AccessibilityInfo::new(AccessibilityRole::Alert).live(LiveRegion::Polite);
        let alert = Node::label("alert", "Offline").with_accessibility(alert);
        let urgent = status("urgent", "Fire", LiveRegion::Assertive);
        let shown = host.show([page("new", true, vec![alert, urgent])]);
        assert_eq!(shown, ["Fire", "Offline"], "these always speak");
        // One that was assertive is kept for a while, for its interval.
        host.show([]);
        assert_eq!(host.show([page("form", true, vec![said("urgent", "Hint")])]), [] as [&str; 0]);
        assert_eq!(host.live.next_deadline(), None);
    }

    // U36b re-review, M1.
    #[test]
    fn rows_scrolled_into_a_virtual_list_are_known() {
        let list = |rows: std::ops::Range<usize>, first: &str| {
            let rows: Vec<Node> = rows
                .map(|at| {
                    let text = if at == 2 { first.to_owned() } else { format!("row {at}") };
                    status(&format!("row-{at}"), &text, LiveRegion::Polite).with_item_index(at)
                })
                .collect();
            let style = VirtualListStyle::new(100, ItemExtent::Fixed(20));
            [Node::virtual_list("list", style, rows)]
        };
        let mut host = Host::default();
        host.show(list(0..3, "row 2"));
        assert_eq!(host.show(list(2..6, "row 2")), [] as [&str; 0]);
        assert_eq!(host.show(list(2..6, "paid")), ["paid"], "a row that changes is news");
    }

    // U36b re-review, M2.
    #[test]
    fn what_a_person_types_is_not_read_in_any_control() {
        let editor = AccessibilityInfo::new(AccessibilityRole::TextInput);
        let line = Node::column("line", [Node::label("letters", "typed")]);
        let date = crate::CalendarDate::new(2026, 12, 26).unwrap();
        let controls = [
            Node::multiline_text("control", "typed"),
            Node::spinner("control", 7, 0, 9),
            Node::date_picker("control", date),
            Node::column("control", [line]).with_accessibility(editor),
            Node::text_input("control", "typed"),
        ];
        for control in controls {
            let info = control.accessibility().clone();
            let region = |inside: Vec<Node>| {
                let status = AccessibilityInfo::new(AccessibilityRole::Status);
                Node::row("region", inside).with_accessibility(status.live(LiveRegion::Polite))
            };
            let mut host = Host::default();
            host.show([]);
            let shown = host.show([region(vec![Node::label("a", "Amount"), control.clone()])]);
            assert_eq!(shown, ["Amount"], "{control:?}");
            host.now += LiveAnnouncements::INTERVAL;
            let named = control.clone().with_accessibility(info.clone().name("Sum"));
            assert_eq!(host.show([region(vec![named])]), ["Sum"], "its name may be: {control:?}");
            host.now += LiveAnnouncements::INTERVAL;
            // Another role makes a control no less typed in. An editor drawn with
            // labels is one by its role alone.
            if !matches!(control, Node::Column(_)) {
                let list = AccessibilityInfo::new(AccessibilityRole::ListItem);
                let other = region(vec![control.clone().with_accessibility(list)]);
                host.show([]);
                assert_eq!(host.show([other]), [] as [&str; 0], "in another role: {control:?}");
                host.now += LiveAnnouncements::INTERVAL;
            }
            // As a region itself, it says its value if it has one.
            let own = control.clone().with_accessibility(info.live(LiveRegion::Polite));
            let id = own.id();
            host.show([own]);
            assert_eq!(host.tree.live_name_of(&host.snapshot, id), None, "{control:?}");
        }
    }

    // U51k: what a slider holds is not its name any more, and is still said.
    #[test]
    fn a_control_described_by_its_role_alone_says_what_it_holds() {
        let slider = |value| {
            let info = AccessibilityInfo::new(AccessibilityRole::Slider);
            Node::control("held", crate::Control::Slider { value, min: 0, max: 9 })
                .with_accessibility(info.live(LiveRegion::Polite))
        };
        let mut host = Host::default();
        host.show([slider(3)]);
        host.now += LiveAnnouncements::INTERVAL;
        assert_eq!(host.show([slider(4)]), ["4"]);
        let id = slider(4).id();
        assert_eq!(host.tree.live_name_of(&host.snapshot, id), None);
    }

    // U36b re-review, M4.
    #[test]
    fn a_name_that_changes_with_the_mask_is_spoken() {
        let field = |name: &str, masked: bool| {
            let info = AccessibilityInfo::new(AccessibilityRole::TextInput)
                .name(name)
                .text_value("s3cret")
                .live(LiveRegion::Polite);
            [Node::text_input("field", "s3cret").with_accessibility(info).masked(masked)]
        };
        for masked in [true, false] {
            let mut host = Host::default();
            host.show(field("Code", masked));
            let shown = host.show(field("Wrong code", !masked));
            assert_eq!(shown, ["Wrong code"], "in that render, masked before: {masked}");
            assert_eq!(host.live.next_deadline(), None);
        }
        let mut host = Host::default();
        host.show(field("Code", true));
        assert_eq!(host.show(field("Wrong", true)), ["Wrong"]);
        host.now += FRAME;
        assert!(host.show(field("Locked", true)).is_empty(), "it waits");
        assert!(host.show(field("Locked", false)).is_empty(), "it waits still");
        assert_eq!(host.timer(), ["Locked"]);
        assert_eq!(host.live.next_deadline(), None, "and the value is no news");
    }

    // U36b re-review, M5.
    #[test]
    fn many_polite_regions_take_turns_the_longest_waiting_first() {
        let rows = |render: usize, changed: std::ops::Range<usize>| {
            (0..50).map(move |at| {
                let text =
                    if changed.contains(&at) { format!("{at}.{render}") } else { "-".into() };
                status(&format!("row-{at}"), &text, LiveRegion::Polite)
            })
        };
        let mut host = Host::default();
        host.show(rows(0, 0..0));
        assert_eq!(host.show(rows(1, 10..50)), ["10.1", "11.1", "12.1"]);
        host.now += FRAME;
        assert_eq!(host.show(rows(2, 5..50)), [] as [&str; 0]);
        assert_eq!(host.timer(), ["13.2", "14.2", "15.2"], "before those above them, as they are");
        let mut said = 6;
        while host.live.next_deadline().is_some() {
            let before = host.now;
            let now = host.timer();
            assert!(now.len() <= LiveAnnouncements::TOGETHER && host.now > before);
            said += now.len();
        }
        // The first three changed again, and five more did.
        assert_eq!(said, 40 + 3 + 5, "each that waited is heard once");
    }

    #[test]
    fn many_waiting_regions_read_their_siblings_once() {
        let steps = |count: usize| {
            let mut host = Host::default();
            for text in ["-", "news"] {
                let rows = (0..count).map(|at| status(&format!("{at}"), text, LiveRegion::Polite));
                let diff = host.snapshot.update(&Node::column("root", rows), None).unwrap();
                host.tree.update(&host.snapshot, &diff);
                let touched: Vec<_> = host.tree.ids().collect();
                let _earlier = crate::perf::take_visits();
                host.live.commit(&host.tree, &host.snapshot, &touched);
            }
            let steps = crate::perf::take_visits();
            assert_eq!(host.speak(), ["news"; LiveAnnouncements::TOGETHER]);
            steps
        };
        let rows = if cfg!(miri) { 10 } else { 100 };
        let (few, many) = (steps(rows), steps(10 * rows));
        // An optimized build counts nothing.
        assert!(!cfg!(debug_assertions) || few >= rows, "counted: {few}");
        assert!(many <= few * 11, "ten times the regions: {few}, then {many}");
    }

    #[test]
    fn a_value_is_spoken_before_a_name_and_a_masked_one_never() {
        let mut host = Host::default();
        let field = |value: &str, masked: bool| {
            let info = AccessibilityInfo::new(AccessibilityRole::TextInput)
                .name("Code")
                .text_value(value)
                .live(LiveRegion::Polite);
            let field = Node::text_input("field", value).with_accessibility(info);
            [field.masked(masked)]
        };
        host.show(field("1", false));
        assert_eq!(host.show(field("12", false)), ["12"]);
        let mut host = Host::default();
        host.show(field("1", true));
        assert_eq!(host.show(field("12", true)), [] as [&str; 0]);
        assert_eq!(host.live.next_deadline(), None);
    }
}
