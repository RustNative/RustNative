//! Content that goes up in a preference is shown as it is now, too: whoever
//! reads it shows it, gives it as its own output, sets something on it, or hands
//! it on to a card, which may give it up again (`docs/invalidation.md`,
//! "Content"). The pages are those of the law for content in props, and some of
//! their components give away what they would have shown.

use super::*;
use crate::{Preference, PreferenceKey, RenderError, Store};
use std::collections::BTreeMap;

/// What a component gives away, by the number of its preference.
const UPS: [PreferenceKey<Up>; 9] = [
    PreferenceKey::new("up.0"),
    PreferenceKey::new("up.1"),
    PreferenceKey::new("up.2"),
    PreferenceKey::new("up.3"),
    PreferenceKey::new("up.4"),
    PreferenceKey::new("up.5"),
    PreferenceKey::new("up.6"),
    PreferenceKey::new("up.7"),
    PreferenceKey::new("up.8"),
];

/// What each that gives something to one key gave.
#[derive(Clone, Debug, PartialEq)]
struct Up(Vec<Content>);

impl Preference for Up {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

/// What each that gives something to a store gave, by its key and its number.
type Given = BTreeMap<(usize, usize), Vec<Node>>;

/// The store of the page that component `me` is of.
pub(super) fn store(me: usize, context: &mut ComponentContext<'_, ()>) -> Store<Given> {
    if me == 0 {
        return context.provide_scoped_with(|| Store::new("given", Given::new()));
    }
    context.scoped().expect("the page gives one")
}

/// What is in the preferences and the slices of the store that `role` reads in
/// any of its looks.
pub(super) fn read(
    role: &Role,
    store: &Store<Given>,
    context: &mut ComponentContext<'_, ()>,
) -> HashMap<usize, Vec<Node>> {
    let handed = role.children.iter().flat_map(|(_, hands)| hands);
    let looks = role.looks.iter().flat_map(|look| look.shows.iter().chain(&look.gives));
    let keys = handed.chain(looks).filter_map(|shown| match shown.from {
        Read(key) => Some(key),
        Handed(_) | Child(_) => None,
    });
    let keys = keys.collect::<std::collections::BTreeSet<_>>();
    let all = keys.into_iter().map(|key| {
        let mut all = context.select(store, move |given| {
            given
                .range((key, 0)..(key + 1, 0))
                .flat_map(|(_, all)| all)
                .cloned()
                .collect::<Vec<_>>()
        });
        if let Some(Up(given)) = context.preference(&UPS[key]) {
            all.extend(given.iter().flat_map(Content::all).cloned());
        }
        (key, all)
    });
    all.collect()
}

/// The key in the store of what component `child` is handed.
const fn slot(child: usize) -> (usize, usize) {
    (UPS.len() + child, 0)
}

/// What component `me` is handed in the store.
pub(super) fn handed(
    me: usize,
    store: &Store<Given>,
    context: &mut ComponentContext<'_, ()>,
) -> Vec<Node> {
    context.select(store, move |given| given.get(&slot(me)).cloned().unwrap_or_default())
}

/// Hands component `child` `all` in the store.
pub(super) fn hand(
    child: usize,
    all: Vec<Node>,
    store: &Store<Given>,
    context: &mut ComponentContext<'_, ()>,
) {
    let store = store.clone();
    context.effect(format!("hand-{child}"), all.clone(), move |_| {
        store.update(move |given| drop(given.insert(slot(child), all)));
        Box::new(move || store.update(move |given| drop(given.remove(&slot(child)))))
    });
}

pub(super) fn give(
    me: usize,
    (key, way): (usize, Way),
    all: Vec<Node>,
    store: &Store<Given>,
    context: &mut ComponentContext<'_, ()>,
) {
    match way {
        Way::Preference { .. } if all.is_empty() => {}
        Way::Preference { shared } => {
            context.prefer(&UPS[key], Up(vec![Content::new(shared, all)]));
        }
        Way::Store => {
            let store = store.clone();
            context.effect("give", all.clone(), move |_| {
                store.update(move |given| drop(given.insert((key, me), all)));
                Box::new(move || store.update(move |given| drop(given.remove(&(key, me)))))
            });
        }
    }
}

/// Renders `tree` whole, and where something goes up as often again as it takes
/// until each has what those below it gave when all had rendered. Whether nobody
/// showed two nodes of one key, as two columns are that went up as one. That it
/// comes to rest is no question of what is shown, so nobody takes it for one.
pub(super) fn render_whole(tree: &mut ComponentTree) -> bool {
    let is_late = |role: &&Role| role.up.is_some() || role.comes != Comes::Props;
    let late = PAGE.with_borrow(|page| page.iter().filter(is_late).count());
    (0..=late).all(|_| match tree.render() {
        Ok(()) => true,
        Err(wrong @ RenderError::Unsettled { .. }) => panic!("{wrong:?}"),
        Err(_) => false,
    })
}

/// The numbers of component `of` and of those below it.
fn below(page: &[Role], of: usize) -> Vec<usize> {
    let mut all = vec![of];
    let mut at = 0;
    while at < all.len() {
        all.extend(page[all[at]].children.iter().map(|(child, _)| *child));
        at += 1;
    }
    all
}

/// The keys that only those below the first `first` children of component `of`
/// give something to. So what is read goes only to children after those who
/// gave it, and nothing comes round to them.
fn given_before(page: &[Role], of: usize, first: usize) -> Vec<usize> {
    let keys = |children: &[(usize, Vec<Shown>)]| {
        let all = children.iter().flat_map(|(child, _)| below(page, *child));
        all.filter_map(|one| page[one].up.map(|(key, _)| key)).collect::<HashSet<_>>()
    };
    let (before, after) = page[of].children.split_at(first);
    let mut all = keys(before).difference(&keys(after)).copied().collect::<Vec<_>>();
    all.sort_unstable();
    all
}

/// Has some of the components give away what they would have shown, and others
/// above them read it.
fn carry_up(choices: &mut Choices, page: &mut [Role]) {
    for parent in 0..page.len() {
        let children = page[parent].children.iter().map(|(child, _)| *child).collect::<Vec<_>>();
        let mut last = None;
        for child in children {
            if !choices.one_in(2) {
                continue;
            }
            // Two of them may give to one key.
            let key = last.filter(|_| choices.one_in(3)).unwrap_or(child);
            last = Some(key);
            let way = match choices.below(4) {
                2 => Way::Preference { shared: true },
                1 => Way::Store,
                _ => Way::Preference { shared: false },
            };
            page[child].up = Some((key, way));
            page[child].once = choices.one_in(2);
            // What is in its props is seen there: it does not show all of it.
            page[child].shared = false;
        }
    }
    for of in 0..page.len() {
        for at in 0..page[of].children.len() {
            for key in given_before(page, of, at) {
                // A store is read by anybody.
                if page.iter().any(|role| role.up == Some((key, Way::Store))) && choices.one_in(3) {
                    let child = page[of].children[at].0;
                    for look in page[child].looks.iter_mut().skip(1) {
                        if choices.one_in(2) {
                            look.shows.push(plain(Read(key)));
                        }
                    }
                } else if choices.one_in(2) {
                    let (child, hands) = &mut page[of].children[at];
                    hands.push(plain(Read(key)));
                    // Each of several is handed by itself.
                    let places = hands.len() - 1..hands.len() + 1;
                    for look in page[*child].looks.iter_mut().skip(1) {
                        for place in places.clone() {
                            if choices.one_in(2) {
                                look.shows.push(plain(Handed(place)));
                            }
                        }
                    }
                }
            }
        }
        let keys = given_before(page, of, page[of].children.len());
        let gives_up = page[of].up.is_some();
        for (number, look) in page[of].looks.iter_mut().enumerate() {
            for key in keys.iter().filter(|_| number > 0) {
                if choices.one_in(2) {
                    let framed = choices.one_in(3);
                    look.shows.push(Shown { sets: choices.sets(0), framed, ..plain(Read(*key)) });
                }
            }
            if gives_up {
                let (gives, shows) = look.shows.iter().partition(|_| choices.one_in(2));
                (look.gives, look.shows) = (gives, shows);
                look.bare = look.bare.filter(|_| look.gives.is_empty());
            }
        }
    }
}

/// Has some of what children give be a part of it, and not the whole: of those
/// that always have a column of their own, as who takes a part of an output reads
/// it, and is not told when it has none. What is first in it may be another.
fn take_parts(choices: &mut Choices, page: &mut [Role]) {
    let has_column =
        |role: &Role| !role.bounded && role.looks.iter().all(|look| look.bare.is_none());
    let have_column = page.iter().map(has_column).collect::<Vec<_>>();
    for role in page {
        let children = role.children.iter().map(|(child, _)| have_column[*child]);
        let children = children.collect::<Vec<_>>();
        let hands = role.children.iter_mut().flat_map(|(_, hands)| hands);
        for look in &mut role.looks {
            look.label = choices.one_in(4);
        }
        let looks = role.looks.iter_mut();
        let shows = looks
            .flat_map(|look| look.bare.iter_mut().chain(&mut look.shows).chain(&mut look.gives));
        for shown in hands.chain(shows) {
            if matches!(shown.from, Child(at) if children[at]) && choices.one_in(4) {
                shown.part = Part::First;
            }
        }
    }
}

/// Has some be handed what they are handed by a provided value or in a store; and
/// some take out of what a child gives what is not that one's own, as a button
/// out of a card, and show, give or hand on that.
fn take_content(choices: &mut Choices, page: &mut [Role]) {
    if !choices.one_in(2) {
        return;
    }
    for role in page.iter_mut().skip(1) {
        role.comes = match choices.below(8) {
            4 | 5 => Comes::Provided { late: false },
            6 => Comes::Provided { late: true },
            7 => Comes::Stored,
            _ => Comes::Props,
        };
        role.once |= choices.one_in(3);
    }
    for role in page {
        let is_it = |shown: &Shown, at| matches!(shown.from, Child(one) if one == at);
        for at in 0..role.children.len() {
            if choices.one_in(2) {
                for look in &mut role.looks {
                    if choices.one_in(4) {
                        continue;
                    }
                    // It is not shown as a whole then, or that would stand twice.
                    look.bare = look.bare.filter(|shown| !is_it(shown, at));
                    look.shows.retain(|shown| !is_it(shown, at));
                    look.shows.push(Shown { part: Part::Content, ..plain(Child(at)) });
                }
            }
        }
        let hands = role.children.iter_mut().flat_map(|(_, hands)| hands);
        for shown in hands.filter(|shown| matches!(shown.from, Child(_))) {
            if choices.one_in(6) {
                shown.part = Part::Content;
            }
        }
    }
}

/// Has some provide their value only once they have asked for who says it: one bit
/// of `late` for each that does.
fn provide_late(late: u32, page: &mut [Role]) {
    let looks = page.iter_mut().flat_map(|role| &mut role.looks);
    for (at, look) in looks.filter(|look| look.provides.is_some()).enumerate() {
        look.late = late.rotate_right(u32::try_from(at % 32).unwrap_or(0)) & 1 == 1;
    }
}

type DrawnUp = ((u8, Vec<u8>, Vec<Drawn>), u32, Vec<u8>);

/// As [`pages`], and what [`provide_late`] and [`take_content`] choose by.
fn pages_up() -> impl Strategy<Value = DrawnUp> {
    (pages(), any::<u32>(), proptest::collection::vec(any::<u8>(), 100))
}

fn page_up(may: u8, choices: Vec<u8>, late: u32, taken: Vec<u8>) -> Vec<Role> {
    let mut choices = Choices(choices.into_iter());
    let mut page = choices.page(may);
    carry_up(&mut choices, &mut page);
    take_parts(&mut choices, &mut page);
    provide_late(late, &mut page);
    take_content(&mut Choices(taken.into_iter()), &mut page);
    page
}

fn run_up(((may, choices, steps), late, taken): DrawnUp) -> Result<(usize, usize), TestCaseError> {
    take(&page_up(may, choices, late, taken), &steps)
}

/// What is judged of a page, however it looks.
#[derive(Clone, Copy, PartialEq)]
enum Judged {
    /// How often the buttons that can be pressed once were.
    Once,
    /// Whether each button that is enabled takes a press.
    Enabled,
    /// What is typed in the fields.
    Typed,
}

/// The same pages, each step with a press, and nothing judged but what a person
/// does there.
fn run_presses(
    judged: Judged,
    ((may, choices, mut steps), late, taken): DrawnUp,
) -> Result<(usize, usize), TestCaseError> {
    let mut page = page_up(may, choices, late, taken);
    for role in &mut page {
        role.once = judged == Judged::Once;
        role.types = judged == Judged::Typed;
    }
    for (at, look, _, _, presses) in &mut steps {
        *presses = presses.or(Some(*at + *look));
    }
    let trees = Trees { only_presses: true, ..Trees::new(page.clone()) };
    take_in(trees, &page, &steps)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..super::super::config() })]

    #[test]
    fn content_that_goes_up_is_shown_as_a_full_render_shows_it(drawn in pages_up()) {
        run_up(drawn)?;
    }

    /// Whatever way a button went, and however old the one in the window is, one
    /// that disables itself when it is pressed is not pressed again.
    #[test]
    fn a_button_that_can_be_pressed_once_counts_once(drawn in pages_up()) {
        run_presses(Judged::Once, drawn)?;
    }

    /// And one that is enabled is pressed. They are disabled and enabled again from
    /// step to step, by who made them and by who shows them.
    #[test]
    fn a_button_that_is_enabled_is_pressed(drawn in pages_up()) {
        run_presses(Judged::Enabled, drawn)?;
    }

    /// What is typed last stands in the field and in its component, wherever that
    /// field is shown.
    #[test]
    fn what_is_typed_last_stays(drawn in pages_up()) {
        run_presses(Judged::Typed, drawn)?;
    }
}

/// `role`, which gives `up` what is in `gives` in each of its looks.
fn up(up: (usize, Way), role: Role, gives: &[&[Shown]]) -> Role {
    let looks = role.looks.into_iter().zip(gives);
    let looks = looks.map(|(look, gives)| Look { gives: gives.to_vec(), ..look }).collect();
    Role { up: Some(up), looks, ..role }
}

const PREFERENCE: Way = Way::Preference { shared: false };

/// Both ways; under Miri, where a page takes a minute, one.
fn ways() -> impl Iterator<Item = Way> {
    [PREFERENCE, Way::Store].into_iter().take(if SMALL { 1 } else { 2 })
}

/// A box gives its text as its own output, and hands it to a card, which gives
/// it to the page. The page shows it, and not the box.
#[test]
fn what_a_box_gives_itself_and_its_card_gives_up_is_shown_as_it_is() {
    let card =
        |gives: &[&[Shown]]| up((5, PREFERENCE), role(5, &[], &[shows(&[]), shows(&[])]), gives);
    let page = [
        role(0, &[(1, &[]), (3, &[])], &[shows(&[Read(5)])]),
        role(2, &[(2, &[]), (4, &[Child(0)])], &[gives(Child(0)), shows(&[])]),
        text(),
        role(3, &[], &[shows(&[]), shows(&[])]),
        card(&[&[plain(Handed(0))], &[]]),
    ];
    // The text changes, and then the page renders for another reason.
    holds(&page, &[(1, 1)]);
    holds_too(&page, &[(1, 1), (3, 1), (1, 0), (3, 0)]);
    // The box shows itself, and the text is the card's alone.
    holds_too(&page, &[(2, 1), (1, 1), (2, 0), (1, 0)]);
}

/// The same with who shows it in a panel beside the box, which the page hands it
/// to, and where the box begins to show itself only then.
#[test]
fn what_a_box_gives_no_more_is_still_shown_from_its_card() {
    let page = [
        role(0, &[(1, &[]), (3, &[Read(5)])], &[shows(&[Child(1)])]),
        role(2, &[(2, &[]), (4, &[Child(0)])], &[gives(Child(0)), shows(&[])]),
        text(),
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
        up((5, PREFERENCE), role(5, &[], &[shows(&[])]), &[&[plain(Handed(0))]]),
    ];
    holds(&page, &[(3, 1), (2, 1), (1, 1)]);
    holds_too(&page, &[(3, 1), (1, 1), (2, 1), (1, 0)]);
}

/// A card gives up a box that it made with the text it was handed. The text
/// changes while nobody shows the box.
#[test]
fn a_box_that_went_up_unseen_has_its_text_as_it_is() {
    let page = [
        role(0, &[(1, &[]), (5, &[Read(3)])], &[shows(&[Child(1)])]),
        role(2, &[(2, &[]), (3, &[Child(0)])], &[shows(&[Child(1)])]),
        text(),
        up((3, PREFERENCE), role(3, &[(4, &[Handed(0)])], &[shows(&[])]), &[&[plain(Child(0))]]),
        role(4, &[], &[shows(&[Handed(0)])]),
        role(5, &[], &[shows(&[]), shows(&[Handed(0)])]),
    ];
    holds(&page, &[(1, 1), (5, 1)]);
    holds_too(&page, &[(1, 1), (5, 1), (1, 0)]);
    holds_too(&page, &[(5, 1), (1, 1), (5, 0), (1, 0), (5, 1)]);
}

/// A card hides or disables the text that it gives up, and then does not, while
/// the text says the same of itself. Once the text says it no more, what the card
/// did last holds.
#[test]
fn what_is_set_on_what_goes_up_is_told_apart_from_what_it_says() {
    for way in ways() {
        for sets in [DISABLED, HIDDEN].into_iter().skip(usize::from(SMALL)) {
            let set = Shown { sets, ..plain(Handed(0)) };
            let page = [
                role(0, &[(1, &[]), (2, &[Child(0)])], &[shows(&[Read(3)])]),
                role(1, &[], &[shows(&[]), Look { sets, ..Look::default() }]),
                up(
                    (3, way),
                    role(2, &[], &[shows(&[]), shows(&[])]),
                    &[&[set], &[plain(Handed(0))]],
                ),
            ];
            holds(&page, &[(1, 1), (2, 1)]);
            holds_too(&page, &[(1, 1), (2, 1), (1, 0)]);
            holds_too(&page, &[(1, 1), (2, 1), (2, 0), (1, 0), (2, 1)]);
        }
    }
}

/// Two cards, neither of them shown, give as their own output what went up, and
/// one says that it is a dialog. The page shows it as it went up, in a window
/// with a style.
#[test]
fn what_went_up_is_not_told_as_a_card_that_is_not_shown_has_it() {
    let dialog = Look { bare: Some(Shown { sets: DIALOG, ..plain(Handed(0)) }), ..Look::default() };
    let giver = role(2, &[(4, &[])], &[Look { dark: true, ..Look::default() }]);
    let page = [
        role(0, &[(1, &[]), (2, &[Read(2)]), (3, &[Child(1)])], &[shows(&[Read(2)])]),
        up((2, PREFERENCE), giver, &[&[plain(Child(0))]]),
        role(3, &[], &[gives(Handed(0))]),
        role(3, &[], &[dialog]),
        text(),
    ];
    holds(&page, &[(1, 1)]);
    holds_too(&page, &[(1, 1), (1, 0)]);
}

/// The same where a panel has it both from the page and from the card, so that
/// the page sees it in the hands of one that it handed it to; or has the card,
/// too, whose own output is as it was.
#[test]
fn what_is_set_on_what_goes_up_lasts_in_a_panel_that_has_both() {
    let set = Shown { sets: HIDDEN, ..plain(Handed(0)) };
    let all = ways().flat_map(|way| [(way, Child(0)), (way, Child(1))]);
    for (way, beside) in all.take(if SMALL { 1 } else { 4 }) {
        let page = [
            role(0, &[(1, &[]), (2, &[Child(0)]), (3, &[beside, Read(4)])], &[shows(&[Child(2)])]),
            role(1, &[], &[shows(&[]), Look { sets: HIDDEN, ..Look::default() }]),
            up((4, way), role(2, &[], &[shows(&[]), shows(&[])]), &[&[plain(Handed(0))], &[set]]),
            role(3, &[], &[shows(&[]), shows(&[Handed(1)])]),
        ];
        holds(&page, &[(1, 1), (2, 1), (2, 0), (3, 1), (1, 0)]);
    }
}

/// A card disables the text that it was handed by a box, and a panel shows it as
/// the card gave it up. No press goes through once the box has rendered alone,
/// whether it gives the text as its own output or not.
#[test]
fn what_a_card_disabled_and_gave_up_stays_disabled() {
    let disabled = Shown { sets: DISABLED, ..plain(Handed(0)) };
    for first in [gives(Child(0)), shows(&[])].into_iter().take(if SMALL { 1 } else { 2 }) {
        let other = Look { root: first.bare.is_none(), ..first.clone() };
        let card = role(3, &[], &[shows(&[]), shows(&[])]);
        let page = [
            role(0, &[(1, &[]), (4, &[Read(3)])], &[shows(&[Child(1)])]),
            role(2, &[(2, &[]), (3, &[Child(0)])], &[first, other]),
            text(),
            up((3, PREFERENCE), card, &[&[disabled], &[disabled]]),
            role(4, &[], &[shows(&[Handed(0)])]),
        ];
        holds(&page, &[(3, 1), (2, 1), (3, 0), (1, 1)]);
    }
}

/// A card disables the text of a box and gives it up, and a panel shows it that
/// stands in another, which has the box, too, and leaves it out. It stays
/// disabled when the box renders alone.
#[test]
fn what_a_card_disabled_stays_so_in_a_panel_within_a_panel() {
    let disabled = Shown { sets: DISABLED, ..plain(Handed(0)) };
    let page = [
        role(0, &[(1, &[]), (2, &[Read(4)]), (5, &[Child(0), Child(1)])], &[shows(&[Child(2)])]),
        role(2, &[(3, &[]), (4, &[Child(0)])], &[shows(&[]), gives(Child(0))]),
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
        text(),
        up((4, PREFERENCE), role(3, &[], &[shows(&[]), shows(&[])]), &[&[], &[disabled]]),
        role(3, &[], &[shows(&[]), shows(&[Handed(1)])]),
    ];
    holds(&page, &[(2, 1), (3, 1), (2, 2), (2, 4)]);
}

/// A panel that the page asks for before the text has it from a card, in a list
/// that is equal where it is the same one. It renders alone after the text.
#[test]
fn what_goes_up_to_one_that_was_asked_for_before_it_is_shown_as_it_is() {
    let card = up((2, PREFERENCE), role(4, &[], &[shows(&[])]), &[&[plain(Handed(0))]]);
    let mut page = [
        role(0, &[(1, &[]), (2, &[Child(0)]), (3, &[Read(2)])], &[shows(&[]), shows(&[Child(2)])]),
        text(),
        card,
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
    ];
    page[0].looks[0].asks.clear();
    page[0].looks[1].asks = vec![2, 0, 1];
    page[3].shared = true;
    holds(&page, &[(0, 1), (3, 1), (1, 1), (3, 3)]);
}

/// For one round of a pass a text stands in the page, which disables it, and in a
/// panel that still reads what its card gave up. Then it stands in the page.
#[test]
fn what_stood_twice_for_a_round_is_where_it_is_left() {
    let disabled = Shown { sets: DISABLED, ..plain(Child(0)) };
    let open = Look { shows: vec![disabled, plain(Child(1))], ..Look::default() };
    let mut page = [
        role(0, &[(1, &[]), (2, &[Child(0)])], &[open]),
        text(),
        role(2, &[(3, &[Handed(0)])], &[shows(&[]), shows(&[Read(3)])]),
        up((3, PREFERENCE), role(3, &[], &[shows(&[])]), &[&[plain(Handed(0))]]),
    ];
    // Without the card.
    page[2].looks[1].asks.clear();
    holds(&page, &[(2, 1), (1, 1)]);
}

/// A page asks no more for a card that gave a part of the text as its own output,
/// and shows that part itself.
#[test]
fn a_part_that_a_card_gave_is_followed_once_the_card_is_gone() {
    let part = Shown { part: Part::First, ..plain(Child(0)) };
    let open = Look { shows: vec![part, plain(Child(2))], ..Look::default() };
    let mut page = [
        role(0, &[(1, &[]), (2, &[]), (3, &[Child(0)])], &[shows(&[]), open]),
        text(),
        role(2, &[], &[gives(Handed(0))]),
        role(3, &[], &[shows(&[])]),
    ];
    page[0].children[1].1 = vec![part];
    page[0].looks[0].asks = vec![0, 1];
    page[0].looks[1].asks = vec![0, 2];
    holds(&page, &[(0, 1), (1, 1)]);
}

/// A page hands a card what is first in a text: its label, which then is no more.
/// The card shows that place only after.
#[test]
fn a_part_that_is_no_more_is_not_shown() {
    let named = Look { label: true, ..Look::default() };
    let mut page = [
        role(0, &[(1, &[]), (2, &[Child(0)]), (3, &[Child(0)])], &[shows(&[Child(1), Child(2)])]),
        role(1, &[], &[named, shows(&[])]),
        role(2, &[], &[shows(&[]), shows(&[Handed(0)])]),
        role(3, &[], &[shows(&[])]),
    ];
    page[0].children[1].1[0].part = Part::First;
    holds(&page, &[(1, 1), (2, 1)]);
    holds_too(&page, &[(2, 1), (1, 1), (1, 0), (2, 0), (1, 1), (2, 1)]);
}

/// What went up while nobody showed it has changed since, in itself.
#[test]
fn what_went_up_unseen_is_shown_as_it_is() {
    for way in ways() {
        let page = [
            role(0, &[(1, &[]), (4, &[Read(3)])], &[shows(&[Child(0), Child(1)])]),
            role(2, &[(2, &[]), (3, &[Child(0)])], &[shows(&[Child(1)])]),
            text(),
            up((3, way), role(3, &[], &[shows(&[])]), &[&[plain(Handed(0))]]),
            role(4, &[], &[shows(&[]), shows(&[Handed(0)])]),
        ];
        holds(&page, &[(1, 1), (4, 1)]);
        holds_too(&page, &[(4, 1), (1, 1), (4, 0), (1, 0), (4, 1)]);
    }
}

/// A page provides a value only once it has asked for the text that says it, and
/// that is not in its place: it went up, nobody has it, or a panel that says the
/// value, too, was handed it, and shows it or not.
#[test]
fn a_value_provided_after_the_asking_is_said_wherever_the_text_went() {
    let late =
        |provides, shown: &[Source]| Look { provides: Some(provides), late: true, ..shows(shown) };
    let screen = |children: &[(usize, &[Source])], shown: &[Source]| {
        role(2, children, &[late(1, shown), late(2, shown)])
    };
    for way in ways() {
        let page = [
            role(0, &[(1, &[])], &[shows(&[Child(0), Read(1)])]),
            up((1, way), screen(&[(2, &[])], &[]), &[&[plain(Child(0))], &[plain(Child(0))]]),
            text(),
        ];
        holds(&page, &[(2, 1), (1, 1), (2, 0)]);
    }
    let page = [role(0, &[(1, &[])], &[shows(&[Child(0)])]), screen(&[(2, &[])], &[]), text()];
    holds_too(&page, &[(2, 1), (1, 1), (2, 0)]);
    let page = [
        role(0, &[(1, &[])], &[shows(&[Child(0)])]),
        screen(&[(2, &[]), (3, &[Child(0)])], &[Child(1)]),
        text(),
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
    ];
    holds_too(&page, &[(2, 1), (3, 1), (1, 1), (2, 0), (3, 0), (2, 1)]);
}

/// A card takes the button out of a text, disables it and gives it as its own
/// output, which nobody shows. Another was handed the button as the text has it
/// and gives it away: who shows it from there shows that one, and not the card's.
#[test]
fn a_part_that_was_given_away_is_not_as_the_card_has_it() {
    let button = Shown { part: Part::First, ..plain(Child(0)) };
    let card = |sets| Look { bare: Some(Shown { sets, ..button }), ..Look::default() };
    let unasked = Look { shows: vec![plain(Read(6))], ..Look::default() };
    let mut first =
        role(1, &[(3, &[]), (4, &[])], &[card(DISABLED), card(DISABLED | FADED), unasked]);
    first.children[1].1 = vec![button];
    first.looks[2].asks = Vec::new();
    let page = [
        role(0, &[(1, &[]), (2, &[Child(0), Read(6)])], &[shows(&[Child(1)])]),
        first,
        role(2, &[], &[shows(&[Handed(1)])]),
        text(),
        up((6, PREFERENCE), role(3, &[], &[shows(&[])]), &[&[plain(Handed(0))]]),
    ];
    holds(&page, &[(1, 2), (1, 0)]);
    holds_too(&page, &[(1, 1), (1, 2), (1, 1), (1, 0)]);
}

/// A step that is not taken is not judged: most are.
#[test]
#[cfg_attr(miri, ignore = "what is drawn is the same there, and the law above takes such steps")]
fn most_steps_with_content_that_goes_up_are_taken() {
    let mut runner = TestRunner::deterministic();
    let (mut taken, mut all) = (0, 0);
    for _ in 0..64 {
        let drawn = pages_up().new_tree(&mut runner).expect("a page").current();
        let (here, of) = run_up(drawn).expect("as a full render shows it");
        (taken, all) = (taken + here, all + of);
    }
    assert!(taken * 10 > all * 7, "only {taken} of {all} steps were taken");
}
