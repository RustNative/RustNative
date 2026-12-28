//! Whether one security descriptor allows somebody what another does not:
//! read from their bytes (the self-relative form, [MS-DTYP] 2.4.6), without
//! asking the system.

/// What generic rights mean for a file (`FILE_GENERIC_READ` and so on).
const GENERIC: [(u32, u32); 4] = [
    (0x8000_0000, 0x0012_0089),
    (0x4000_0000, 0x0012_0116),
    (0x2000_0000, 0x0012_00a0),
    (0x1000_0000, ALL),
];
/// `FILE_ALL_ACCESS`: every right there is on a file.
const ALL: u32 = 0x001f_01ff;
/// An entry that is only handed down, and says nothing about the file.
const INHERIT_ONLY: u8 = 0x08;
const EVERYONE: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
const OWNER_RIGHTS: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0];

/// An entry of an access list.
#[derive(PartialEq, Eq)]
struct Entry<'a> {
    allow: bool,
    rights: u32,
    /// The SID; with what stands behind it where the entry has a condition
    /// or names a kind of object. Two of those are then the same only if
    /// all of it is.
    who: &'a [u8],
}

/// Who may write to the file by the integrity of their process (and, if it
/// says so, read or run it).
#[derive(Clone, Copy)]
struct Label {
    level: u32,
    refuses: u32,
}

/// What a file has that has none: medium, not written to from below.
const UNLABELLED: Label = Label { level: 0x2000, refuses: 1 };

struct Descriptor<'a> {
    /// None: there is no list, and everybody may do everything.
    entries: Option<Vec<Entry<'a>>>,
    label: Label,
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn short(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

/// The entries of the list at `at`: each one's kind, flags, and what
/// follows its header.
fn entries(bytes: &[u8], at: usize) -> Option<Vec<(u8, u8, &[u8])>> {
    let list = bytes.get(at..)?;
    let list = list.get(..usize::from(short(list, 2)?))?;
    let mut rest = list.get(8..)?;
    let mut found = Vec::new();
    for _ in 0..short(list, 4)? {
        let entry = rest.get(..usize::from(short(rest, 2)?))?;
        found.push((*entry.first()?, *entry.get(1)?, entry.get(4..)?));
        rest = rest.get(entry.len()..)?;
    }
    Some(found)
}

/// Reads a descriptor. None: it is damaged, or has a kind of entry this
/// does not know.
fn read(bytes: &[u8]) -> Option<Descriptor<'_>> {
    const LIST: u16 = 0x0004;
    const SYSTEM_LIST: u16 = 0x0010;
    // The one revision there is.
    if *bytes.first()? != 1 {
        return None;
    }
    let control = short(bytes, 2)?;
    // Where the part is that `flag` says is there, if it is.
    let part = |flag, at| {
        let offset = number(bytes, at)?;
        Some((control & flag != 0 && offset != 0).then_some(usize::try_from(offset).ok()?))
    };

    let mut label = UNLABELLED;
    if let Some(at) = part(SYSTEM_LIST, 12)? {
        for (kind, flags, body) in entries(bytes, at)? {
            if kind == 0x11 && flags & INHERIT_ONLY == 0 {
                // The level is the last number of the SID.
                let level = number(body, body.len().checked_sub(4)?)?;
                label = Label { level, refuses: number(body, 0)? };
            }
        }
    }

    let Some(at) = part(LIST, 16)? else {
        return Some(Descriptor { entries: None, label });
    };
    let mut list = Vec::new();
    for (kind, flags, body) in entries(bytes, at)? {
        // Plain; for a kind of object; with a condition; with both.
        let allow = match kind {
            0x00 | 0x05 | 0x09 | 0x0b => true,
            0x01 | 0x06 | 0x0a | 0x0c => false,
            _ => return None,
        };
        // What an entry for a kind of object begins with says which of two
        // names follow, and nothing else.
        if matches!(kind, 0x05 | 0x06 | 0x0b | 0x0c) && number(body, 4)? > 3 {
            return None;
        }
        let mask = number(body, 0)?;
        let rights = GENERIC
            .iter()
            .filter(|(generic, _)| mask & generic != 0)
            .fold(mask, |rights, (_, meant)| rights | meant);
        if flags & INHERIT_ONLY == 0 {
            list.push(Entry { allow, rights: rights & ALL, who: body.get(4..)? });
        }
    }
    Some(Descriptor { entries: Some(list), label })
}

/// How long the SID is that `who` begins with. None for an entry for a kind
/// of object, which begins with a number from 0 to 3 (`read`): no SID does,
/// each has at least one part.
fn sid_length(who: &[u8]) -> Option<usize> {
    let [1, parts, ..] = who else { return None };
    (*parts > 0).then(|| 8 + 4 * usize::from(*parts))
}

/// Whether everyone `who` stands for is in Everyone too. Not somebody who
/// did not sign in (7), not a process that gave rights up (12, 33: it needs
/// an entry for what it kept as well), and not an application's package or
/// capability: a sandboxed application needs an entry of its own.
fn in_everyone(who: &[u8]) -> bool {
    let authority = who.get(2..8);
    let first = number(who, 8);
    sid_length(who).is_some()
        && !(authority == Some(&[0, 0, 0, 0, 0, 5]) && matches!(first, Some(7 | 12 | 33))
            || authority == Some(&[0, 0, 0, 0, 0, 15]))
}

/// Whether `new` allows nobody anything that `old` does not.
///
/// The first entry that names a right and somebody decides for them, so for
/// each right each entry of `new` that allows it is held against `old`, for
/// a person in that group alone (and in Everyone), and for one who is also
/// in a group that `old` refuses first and `new` does not. Groups that only
/// happen to have the same members are taken for different ones: it can say
/// no where a look at every account would say yes, but not the reverse.
fn allows_no_more(old: &[Entry<'_>], new: &[Entry<'_>]) -> bool {
    // The usual case, and one that ends at once however long the list is.
    if old == new {
        return true;
    }
    // Without such an entry the owner may always change the list. In the old
    // one it counts in any form, with a condition too; in the new one only
    // plain, as it then holds whatever the condition says.
    let limited = old
        .iter()
        .any(|entry| entry.who.windows(OWNER_RIGHTS.len()).any(|part| part == OWNER_RIGHTS));
    if limited && !new.iter().any(|entry| entry.who == OWNER_RIGHTS) {
        return false;
    }
    let rights = (0..u32::BITS).map(|bit| 1 << bit).filter(|right| ALL & right != 0);
    rights.into_iter().all(|right| allows_no_more_of_one(&about(old, right), &about(new, right)))
}

/// What the list says about one right: whether it allows it, and whom.
fn about<'a>(list: &[Entry<'a>], right: u32) -> Vec<(bool, &'a [u8])> {
    let entries = list.iter().filter(|entry| entry.rights & right != 0);
    entries.map(|entry| (entry.allow, entry.who)).collect()
}

/// [`allows_no_more`] for one right: who is allowed it or refused it, in
/// the lists' order.
fn allows_no_more_of_one(old: &[(bool, &[u8])], new: &[(bool, &[u8])]) -> bool {
    new.iter().enumerate().filter(|(_, (allow, _))| *allow).all(|(at, &(_, who))| {
        let is_them = |other: &[u8]| other == who || (other == EVERYONE && in_everyone(who));
        let refused_before =
            |them: &dyn Fn(&[u8]) -> bool| new[..at].iter().any(|(allow, who)| !allow && them(who));
        if refused_before(&is_them) {
            return true;
        }
        let Some(decides) = old.iter().position(|(_, who)| is_them(who)) else {
            return false;
        };
        old[decides].0
            && old[..decides]
                .iter()
                .enumerate()
                // Allowed by an entry before it, if they are in that group;
                // not by one with a condition: where that cannot be decided,
                // it allows nobody, and the same in a refusal refuses.
                .filter(|(at, (allow, group))| {
                    let plain = sid_length(group) == Some(group.len());
                    !allow
                        && !old[..*at]
                            .iter()
                            .any(|(allowed, earlier)| earlier == group && (plain || !allowed))
                })
                .all(|(_, &(_, group))| refused_before(&|other| other == group))
    })
}

/// Whether a file with the descriptor `new` allows nobody anything that one
/// with `old` does not. A descriptor that cannot be read allows too much.
pub(crate) fn no_more_open(old: &[u8], new: &[u8]) -> bool {
    let (Some(old), Some(new)) = (read(old), read(new)) else {
        return false;
    };
    let labelled = [1, 2, 4].into_iter().all(|what| {
        old.label.refuses & what == 0
            || (new.label.refuses & what != 0 && new.label.level >= old.label.level)
    });
    labelled
        && match (&old.entries, &new.entries) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(old), Some(new)) => allows_no_more(old, new),
        }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
pub(crate) mod tests {
    use super::*;

    const READ: u32 = 0x0012_0089;
    const WRITE: u32 = 0x0012_0116;
    pub(crate) const ALLOW: u8 = 0;
    const DENY: u8 = 1;

    pub(crate) fn sid(authority: u8, numbers: &[u32]) -> Vec<u8> {
        let count = u8::try_from(numbers.len()).unwrap();
        let mut sid = vec![1, count, 0, 0, 0, 0, 0, authority];
        sid.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        sid
    }
    fn everyone() -> Vec<u8> {
        sid(1, &[0])
    }
    fn ana() -> Vec<u8> {
        sid(5, &[21, 1, 2, 3, 1001])
    }
    fn staff() -> Vec<u8> {
        sid(5, &[21, 1, 2, 3, 2001])
    }

    pub(crate) fn entry(kind: u8, flags: u8, mask: u32, who: &[u8]) -> Vec<u8> {
        let size = u16::try_from(8 + who.len()).unwrap().to_le_bytes();
        let mut entry = vec![kind, flags, size[0], size[1]];
        entry.extend(mask.to_le_bytes());
        entry.extend(who);
        entry
    }

    fn list(entries: &[Vec<u8>]) -> Vec<u8> {
        let body = entries.concat();
        let size = u16::try_from(8 + body.len()).unwrap().to_le_bytes();
        let count = u16::try_from(entries.len()).unwrap().to_le_bytes();
        [vec![2, 0, size[0], size[1], count[0], count[1], 0, 0], body].concat()
    }

    /// A descriptor with this access list, and this label.
    pub(crate) fn descriptor(access: Option<&[Vec<u8>]>, label: Option<Vec<u8>>) -> Vec<u8> {
        let label = label.map(|label| list(&[label])).unwrap_or_default();
        let access = access.map(list).unwrap_or_default();
        let after = 20 + u32::try_from(label.len()).unwrap();
        let mut control = 0x8000_u16;
        control |= if label.is_empty() { 0 } else { 0x10 };
        control |= if access.is_empty() { 0 } else { 0x04 };
        let mut bytes = vec![1, 0];
        bytes.extend(control.to_le_bytes());
        bytes.extend([0; 8]);
        bytes.extend((if label.is_empty() { 0 } else { 20_u32 }).to_le_bytes());
        bytes.extend((if access.is_empty() { 0 } else { after }).to_le_bytes());
        [bytes, label, access].concat()
    }
    fn with(entries: &[Vec<u8>]) -> Vec<u8> {
        descriptor(Some(entries), None)
    }

    #[test]
    fn another_form_of_the_same_access_is_accepted() {
        let both = with(&[entry(ALLOW, 0, READ | WRITE, &ana())]);
        let apart =
            with(&[entry(ALLOW, 0x10, WRITE, &ana()), entry(ALLOW, 0, 0x8000_0000, &ana())]);
        assert!(no_more_open(&both, &apart), "in two entries, inherited, with a generic right");
        assert!(no_more_open(&apart, &both));
        let named = with(&[entry(ALLOW, 0, READ, &ana()), entry(ALLOW, 0, READ, &everyone())]);
        let alone = with(&[entry(ALLOW, 0, READ, &everyone())]);
        assert!(no_more_open(&alone, &named), "she is in Everyone");
        let handed_down = with(&[
            entry(ALLOW, 0, READ, &everyone()),
            entry(ALLOW, INHERIT_ONLY, ALL, &everyone()),
        ]);
        assert!(no_more_open(&alone, &handed_down), "an entry that is only handed down");
    }

    #[test]
    fn something_stricter_is_accepted() {
        let old = with(&[entry(ALLOW, 0, ALL, &ana()), entry(ALLOW, 0, READ, &staff())]);
        assert!(no_more_open(&old, &with(&[entry(ALLOW, 0, ALL, &ana())])));
        assert!(no_more_open(&old, &with(&[])), "a list that allows nobody anything");
        let refused = [
            entry(DENY, 0, READ, &staff()),
            entry(ALLOW, 0, ALL, &ana()),
            entry(ALLOW, 0, READ, &staff()),
        ];
        assert!(no_more_open(&old, &with(&refused)));
        assert!(no_more_open(&descriptor(None, None), &old), "there was no list");
    }

    #[test]
    fn whatever_allows_somebody_more_is_refused() {
        let old = with(&[entry(ALLOW, 0, ALL, &ana()), entry(ALLOW, 0, READ, &staff())]);
        for (new, why) in [
            (vec![entry(ALLOW, 0, READ | WRITE, &staff())], "one more right"),
            (vec![entry(ALLOW, 0, READ, &everyone())], "somebody else"),
            (vec![entry(ALLOW, 0, READ, &staff()), entry(ALLOW, 0, 1, &everyone())], "at the end"),
        ] {
            assert!(!no_more_open(&old, &with(&new)), "{why}");
        }
        assert!(!no_more_open(&old, &descriptor(None, None)), "no list at all");
    }

    #[test]
    fn a_refusal_that_is_gone_or_comes_too_late_is_refused() {
        let refused = entry(DENY, 0, READ, &staff());
        let allowed = entry(ALLOW, 0, READ, &everyone());
        let old = with(&[refused.clone(), allowed.clone()]);
        assert!(no_more_open(&old, &old));
        assert!(!no_more_open(&old, &with(std::slice::from_ref(&allowed))), "gone");
        assert!(!no_more_open(&old, &with(&[allowed.clone(), refused.clone()])), "too late");
        // Behind an entry that allows it, it refused nobody.
        let idle = with(&[entry(ALLOW, 0, READ, &staff()), refused, allowed.clone()]);
        assert!(no_more_open(&idle, &with(&[allowed])));
    }

    #[test]
    fn everyone_is_not_a_package_nor_who_did_not_sign_in_or_gave_rights_up() {
        let old = with(&[entry(ALLOW, 0, READ, &everyone())]);
        for who in [sid(15, &[2, 1]), sid(5, &[7]), sid(5, &[12]), sid(5, &[33])] {
            let new = with(&[entry(ALLOW, 0, READ, &everyone()), entry(ALLOW, 0, READ, &who)]);
            assert!(!no_more_open(&old, &new), "{who:?}");
        }
    }

    #[test]
    fn an_entry_for_a_kind_of_object_is_only_the_same_as_itself() {
        // Which names follow, one name, and who it is for.
        let object = |which: u32| [which.to_le_bytes().to_vec(), vec![7; 16], ana()].concat();
        let old = with(&[entry(ALLOW, 0, READ, &everyone())]);
        for which in 0..5 {
            let new = with(&[entry(0x05, 0, READ, &object(which))]);
            assert!(!no_more_open(&old, &new), "{which}: who it is for was not read");
            assert_eq!(no_more_open(&new, &new), which < 4, "{which}");
        }
    }

    #[test]
    fn a_refusal_behind_an_allowance_with_the_same_condition_counts() {
        let when = [staff(), b"artx".to_vec(), b"1234".to_vec()].concat();
        let all = entry(ALLOW, 0, READ, &everyone());
        let old = with(&[entry(0x09, 0, READ, &when), entry(0x0a, 0, READ, &when), all.clone()]);
        assert!(!no_more_open(&old, &with(&[all])), "refused where nobody can decide it");
        assert!(no_more_open(&old, &old));
    }

    #[test]
    fn a_limit_on_the_owner_and_a_condition_are_not_lost() {
        let limited = with(&[entry(ALLOW, 0, READ, OWNER_RIGHTS)]);
        assert!(!no_more_open(&limited, &with(&[])), "the owner may change the list again");
        let sometimes = [OWNER_RIGHTS, b"artx1234"].concat();
        let sometimes = with(&[entry(0x09, 0, READ, &sometimes)]);
        assert!(!no_more_open(&sometimes, &with(&[])), "limited where the condition holds");
        assert!(!no_more_open(&limited, &sometimes), "and only there");
        let when = |condition: &[u8]| {
            with(&[entry(0x09, 0, READ, &[ana(), b"artx".to_vec(), condition.to_vec()].concat())])
        };
        assert!(no_more_open(&when(b"1234"), &when(b"1234")));
        assert!(!no_more_open(&when(b"1234"), &when(b"5678")));
    }

    #[test]
    fn a_label_is_not_lost() {
        let label = |level, refuses| {
            descriptor(Some(&[]), Some(entry(0x11, 0, refuses, &sid(16, &[level]))))
        };
        let unlabelled = with(&[]);
        assert!(!no_more_open(&label(0x3000, 1), &unlabelled), "written to from medium");
        assert!(!no_more_open(&label(0x2000, 3), &unlabelled), "read from below");
        assert!(!no_more_open(&unlabelled, &label(0x1000, 1)), "written to from low");
        assert!(no_more_open(&label(0x1000, 1), &unlabelled), "stricter");
        assert!(no_more_open(&label(0x3000, 3), &label(0x3000, 3)));
    }

    #[test]
    fn a_descriptor_that_cannot_be_read_allows_too_much() {
        let good = with(&[entry(ALLOW, 0, READ, &ana()), entry(DENY, 0, WRITE, &staff())]);
        for length in 0..good.len() {
            assert!(!no_more_open(&good[..length], &good), "the old one, cut at {length}");
            assert!(!no_more_open(&good, &good[..length]), "the new one, cut at {length}");
        }
        let unknown = with(&[entry(0x04, 0, READ, &ana())]);
        assert!(!no_more_open(&unknown, &unknown));
    }

    /// Every pair of short lists over one right, held against the rule by
    /// trying every person: which of three groups they are in, all of them
    /// in Everyone.
    #[test]
    fn it_agrees_with_trying_every_person() {
        let who = [everyone(), ana(), staff(), sid(5, &[32, 545])];
        let mut lists: Vec<Vec<(bool, usize)>> = vec![vec![]];
        let mut from = 0;
        for _ in 0..3 {
            let to = lists.len();
            for at in from..to {
                for next in 0..8 {
                    let mut longer = lists[at].clone();
                    longer.push((next % 2 == 0, next / 2));
                    lists.push(longer);
                }
            }
            from = to;
        }
        let allowed = |list: &[(bool, usize)], person: usize| {
            list.iter()
                .find(|(_, group)| *group == 0 || person & (1 << (group - 1)) != 0)
                .is_some_and(|(allow, _)| *allow)
        };
        let named: Vec<Vec<(bool, &[u8])>> = lists
            .iter()
            .map(|list| list.iter().map(|(allow, group)| (*allow, &*who[*group])).collect())
            .collect();
        let (mut yes, mut no) = (0, 0);
        for (old, old_named) in lists.iter().zip(&named) {
            for (new, new_named) in lists.iter().zip(&named) {
                let want = (0..8).all(|person| !allowed(new, person) || allowed(old, person));
                let got = allows_no_more_of_one(old_named, new_named);
                assert_eq!(got, want, "{old:?} replaced by {new:?}");
                if want { yes += 1 } else { no += 1 }
            }
        }
        assert!(yes > 10_000 && no > 10_000, "{yes} and {no}: too few of one answer");
    }
}
