//! Who holds a view: the shortest way to it through a dump of the heap, from
//! a static field, a stack or a native reference. A test that finds a view
//! left behind says it, as the device it was found on may be out of reach.

use std::collections::{HashMap, VecDeque};

use super::harness::java;
use crate::jni_host::{Arg, Class};

/// A place in the dump's bytes. Past their end it reads zeros.
#[derive(Clone, Copy)]
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    /// How long an object's id is.
    id: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> &'a [u8] {
        let from = self.at.min(self.bytes.len());
        self.at = from.saturating_add(count).min(self.bytes.len());
        self.bytes.get(from..self.at).unwrap_or_default()
    }

    fn number(&mut self, count: usize) -> u64 {
        self.take(count).iter().fold(0, |number, byte| number << 8 | u64::from(*byte))
    }

    fn count(&mut self, bytes: usize) -> usize {
        usize::try_from(self.number(bytes)).unwrap_or(usize::MAX)
    }

    fn object(&mut self) -> u64 {
        self.number(self.id)
    }

    fn over(&self) -> bool {
        self.at >= self.bytes.len()
    }

    /// How long a value of `kind` is: an object, or a primitive's bytes.
    fn length(&self, kind: u64) -> usize {
        match kind {
            2 => self.id,
            5 | 9 => 2,
            6 | 10 => 4,
            7 | 11 => 8,
            _ => 1,
        }
    }
}

const OBJECT: u64 = 2;

#[derive(Default)]
struct Kind {
    name: u64,
    parent: u64,
    /// The objects its static fields hold, by the field's name.
    statics: Vec<(u64, u64)>,
    /// The name and the kind of each field of its own.
    fields: Vec<(u64, u64)>,
}

/// Where an object's fields or items are.
#[derive(Clone, Copy)]
enum Body {
    Fields { class: u64, at: usize },
    Items { count: usize, at: usize },
}

/// How an object is reached.
#[derive(Clone, Copy)]
enum Way {
    Root(&'static str),
    Field { of: u64, name: u64 },
    Item { of: u64, index: usize },
}

struct Heap<'a> {
    dump: Reader<'a>,
    names: HashMap<u64, &'a [u8]>,
    classes: HashMap<u64, Kind>,
    objects: HashMap<u64, Body>,
    roots: Vec<(u64, &'static str)>,
    /// Whether every part was one that is known.
    whole: bool,
}

impl<'a> Heap<'a> {
    fn read(bytes: &'a [u8]) -> Self {
        let start = bytes.iter().position(|byte| *byte == 0).unwrap_or(0) + 1;
        let mut dump = Reader { bytes, at: start, id: 4 };
        dump.id = dump.count(4);
        dump.take(8);
        let mut heap = Self {
            dump,
            names: HashMap::new(),
            classes: HashMap::new(),
            objects: HashMap::new(),
            roots: Vec::new(),
            whole: true,
        };
        while !dump.over() {
            let tag = dump.number(1);
            dump.take(4);
            let length = dump.count(4);
            let mut record = dump;
            dump.take(length);
            record.bytes = bytes.get(..dump.at).unwrap_or_default();
            match tag {
                0x01 => {
                    let id = record.object();
                    heap.names.insert(id, record.take(length));
                }
                0x02 => {
                    record.take(4);
                    let class = record.object();
                    record.take(4);
                    heap.classes.entry(class).or_default().name = record.object();
                }
                0x0c | 0x1c => {
                    while !record.over() {
                        if !heap.part(&mut record) {
                            heap.whole = false;
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        heap
    }

    /// One part of a heap's record; `false` at one that is not known, whose
    /// length is not either.
    fn part(&mut self, record: &mut Reader<'a>) -> bool {
        let tag = record.number(1);
        if tag == 0xfe {
            record.take(4 + record.id);
            return true;
        }
        let id = record.object();
        // What follows the id of a root, and what the root is. A string that
        // is only shared, and what nothing reaches, hold nothing.
        let (more, root) = match tag {
            0x01 => (record.id, Some("a native global reference")),
            0x02 => (8, Some("a native local reference")),
            0x03 => (8, Some("a thread's stack")),
            0x04 => (4, Some("a native stack")),
            0x05 => (0, Some("a class")),
            0x06 => (4, Some("a thread's block")),
            0x07 => (0, Some("a monitor")),
            0x08 => (8, Some("a thread")),
            0x8a => (0, Some("an object being finalized")),
            0x8b => (0, Some("a debugger")),
            0x8c => (0, Some("a reference being cleaned up")),
            0x8d => (0, Some("the virtual machine")),
            0x8e => (8, Some("a native monitor")),
            0xff => (0, Some("an unknown root")),
            0x89 | 0x90 => (0, None),
            0x20 => {
                self.class(id, record);
                (0, None)
            }
            0x21 => {
                record.take(4);
                let class = record.object();
                let length = record.count(4);
                self.objects.insert(id, Body::Fields { class, at: record.at });
                (length, None)
            }
            0x22 => {
                record.take(4);
                let count = record.count(4);
                record.object();
                self.objects.insert(id, Body::Items { count, at: record.at });
                (count.saturating_mul(record.id), None)
            }
            0x23 => {
                record.take(4);
                let count = record.count(4);
                let kind = record.number(1);
                (count.saturating_mul(record.length(kind)), None)
            }
            0xc3 => (9, None),
            _ => return false,
        };
        record.take(more);
        self.roots.extend(root.map(|root| (id, root)));
        true
    }

    fn class(&mut self, id: u64, record: &mut Reader<'a>) {
        record.take(4);
        let parent = record.object();
        record.take(5 * record.id + 4);
        for _ in 0..record.count(2) {
            record.take(2);
            let kind = record.number(1);
            record.take(record.length(kind));
        }
        let mut statics = Vec::new();
        for _ in 0..record.count(2) {
            let name = record.object();
            let kind = record.number(1);
            let value = record.number(record.length(kind));
            if kind == OBJECT {
                statics.push((name, value));
            }
        }
        let fields = (0..record.count(2)).map(|_| (record.object(), record.number(1))).collect();
        let class = self.classes.entry(id).or_default();
        (class.parent, class.statics, class.fields) = (parent, statics, fields);
    }

    fn name(&self, name: u64) -> String {
        String::from_utf8_lossy(self.names.get(&name).copied().unwrap_or(b"?")).into_owned()
    }

    fn class_name(&self, class: u64) -> String {
        self.classes.get(&class).map_or_else(|| "?".into(), |class| self.name(class.name))
    }

    /// Whether `object` is a soft reference, which a collection need not clear.
    fn softly(&self, object: u64) -> bool {
        let Some(Body::Fields { class, .. }) = self.objects.get(&object) else { return false };
        let mut class = *class;
        while let Some(known) = self.classes.get(&class) {
            if self.name(known.name) == "java.lang.ref.SoftReference" {
                return true;
            }
            class = known.parent;
        }
        false
    }

    /// What `object` holds, but not what a weak reference refers to.
    fn held(&self, object: u64) -> Vec<(u64, Way)> {
        let field = |name| Way::Field { of: object, name };
        if let Some(class) = self.classes.get(&object) {
            return class.statics.iter().map(|(name, held)| (*held, field(*name))).collect();
        }
        match self.objects.get(&object) {
            Some(Body::Items { count, at }) => {
                let mut items = Reader { at: *at, ..self.dump };
                (0..*count).map(|index| (items.object(), Way::Item { of: object, index })).collect()
            }
            Some(Body::Fields { .. }) => self
                .fields(object)
                .into_iter()
                .filter(|(_, name)| self.name(*name) != "referent" || self.softly(object))
                .map(|(held, name)| (held, field(name)))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The objects in the fields of `object`, with the fields' names.
    fn fields(&self, object: u64) -> Vec<(u64, u64)> {
        let Some(Body::Fields { class, at }) = self.objects.get(&object) else {
            return Vec::new();
        };
        let (mut values, mut class, mut held) =
            (Reader { at: *at, ..self.dump }, *class, Vec::new());
        // Its own fields come first, then those of the class it extends.
        while let Some(known) = self.classes.get(&class) {
            for (name, kind) in &known.fields {
                let value = values.number(values.length(*kind));
                if *kind == OBJECT {
                    held.push((value, *name));
                }
            }
            class = known.parent;
        }
        held
    }

    /// What the references of class `name` that are held refer to yet.
    fn referred(&self, name: &str, ways: &HashMap<u64, Way>) -> Vec<u64> {
        let classes: Vec<u64> =
            self.classes.keys().copied().filter(|class| self.class_name(*class) == name).collect();
        let mut referred: Vec<u64> = self
            .objects
            .iter()
            .filter(|(object, _)| ways.contains_key(object))
            .filter(
                |(_, body)| matches!(body, Body::Fields { class, .. } if classes.contains(class)),
            )
            .flat_map(|(object, _)| self.fields(*object))
            .filter(|(held, name)| *held != 0 && self.name(*name) == "referent")
            .map(|(held, _)| held)
            .collect();
        referred.sort_unstable();
        referred.dedup();
        referred
    }

    /// How each object that is held is reached first, the field `cut` of an
    /// object (that, and the field's name) left out.
    fn ways(&self, cut: Option<(u64, u64)>) -> HashMap<u64, Way> {
        let mut ways = HashMap::new();
        let mut next = VecDeque::new();
        for (object, root) in &self.roots {
            ways.entry(*object).or_insert_with(|| {
                next.push_back(*object);
                Way::Root(root)
            });
        }
        while let Some(object) = next.pop_front() {
            for (held, way) in self.held(object) {
                let left_out = matches!(way, Way::Field { of, name } if cut == Some((of, name)));
                if held != 0 && !left_out {
                    ways.entry(held).or_insert_with(|| {
                        next.push_back(held);
                        way
                    });
                }
            }
        }
        ways
    }

    /// The first field on the way to `object`: the object it is of, and its name.
    fn first_field(object: u64, ways: &HashMap<u64, Way>) -> Option<(u64, u64)> {
        let (mut first, mut at) = (None, object);
        loop {
            at = match ways.get(&at)? {
                Way::Root(_) => return first,
                Way::Item { of, .. } => *of,
                Way::Field { of, name } => {
                    first = Some((*of, *name));
                    *of
                }
            };
        }
    }

    /// The way to `object`, from its root on. A static field is one: its class
    /// is there however it is reached.
    fn told(&self, object: u64, ways: &HashMap<u64, Way>) -> String {
        let class = |object| match self.objects.get(&object) {
            Some(Body::Fields { class, .. }) => self.class_name(*class),
            _ => self.class_name(object),
        };
        let (mut steps, mut at) = (vec![class(object)], object);
        loop {
            let (of, step) = match ways.get(&at) {
                None => {
                    let read = if self.whole { "" } else { ", as far as the dump was read" };
                    return format!("nothing holds the {} any more{read}", steps.concat());
                }
                Some(Way::Root(root)) => {
                    steps.push(format!("{root}: "));
                    break;
                }
                Some(Way::Item { of, index }) => (*of, format!("[{index}] -> ")),
                Some(Way::Field { of, name }) => {
                    (*of, format!("{}.{} -> ", class(*of), self.name(*name)))
                }
            };
            steps.push(step);
            if self.classes.contains_key(&of) {
                steps.push("a static field: ".into());
                break;
            }
            at = of;
        }
        steps.reverse();
        steps.concat()
    }
}

/// Android's own list of a container's children, as it holds a view that was
/// taken out of a window's root.
///
/// To say in which order children are drawn, `ViewGroup` puts them in a list,
/// and from API 26 to 30 it leaves them there until the list is filled again
/// (`View.populateAccessibilityNodeInfoDrawingOrderInParent`, by the
/// published sources; from 31 on it empties it). There is one such list for
/// each container, so it does not grow. A view in it has what was in the view
/// when that has a list too: that is another way, and is not excused.
pub(super) const DRAWING_ORDER: &str = "a native global reference: \
    dev.rustnative.android.RnLayout.mPreSortedChildren -> java.util.ArrayList.elementData -> \
    [0] -> dev.rustnative.android.RnLayout";

/// Who holds each of the views that `RnProbe.leaked` found, a line for each.
pub(super) fn holders() -> String {
    holders_but(None).0
}

/// The same, without a view that is held in the way `excused` and in no
/// other, and how many such there were: one at most. Every other is told.
pub(super) fn holders_but(excused: Option<&str>) -> (String, usize) {
    let path = java(Class::Probe, "dump", "()Ljava/lang/String;", &[]).string();
    let path = path.expect("a dump of the heap");
    let bytes = std::fs::read(&path);
    std::fs::remove_file(&path).expect("the dump removed");
    let bytes = bytes.expect("the dump read");
    let heap = Heap::read(&bytes);
    let ways = heap.ways(None);
    let (mut lines, mut count) = (String::new(), 0);
    for view in heap.referred("dev.rustnative.android.RnProbe$Watched", &ways) {
        let told = heap.told(view, &ways);
        lines += &told;
        if excused == Some(told.as_str()) {
            // The shortest way hides another holder: without it, there may be none.
            let others = heap.ways(Heap::first_field(view, &ways));
            if others.contains_key(&view) {
                lines.extend([", and ", heap.told(view, &others).as_str()]);
            } else if heap.whole && count == 0 {
                lines.truncate(lines.len() - told.len());
                count = 1;
                continue;
            }
        }
        lines.push('\n');
    }
    (lines, count)
}

/// Whether the way to a view is told, one held by a field and one by a soft
/// reference, which a collection may leave as well.
pub(super) fn the_holder_of_a_view_is_named(_: &super::Instrumentation) {
    let hold = |held| java(Class::Probe, "hold", "(Z)V", &[Arg::Bool(held)]);
    hold(true);
    let told = holders();
    hold(false);
    let probe = "a static field: dev.rustnative.android.RnProbe";
    let mut lines: Vec<&str> = told.lines().collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            format!("{probe}.kept -> [1] -> android.view.View"),
            format!("{probe}.softly -> java.lang.ref.SoftReference.referent -> android.view.View"),
        ]
    );
}

/// Whether one view in a list like Android's is let pass, and one that has
/// another holder too, or a second one, is not.
pub(super) fn a_view_is_excused_for_one_holder_alone(_: &super::Instrumentation) {
    let way = "a native global reference: dev.rustnative.android.RnProbe$Ordered.views -> \
               java.util.ArrayList.elementData -> [0] -> android.view.View";
    let ordered = |also: bool| {
        super::harness::on_main(move || {
            let signature = "(Z)Ldev/rustnative/android/RnProbe$Ordered;";
            java(Class::Probe, "ordered", signature, &[Arg::Bool(also)]).obj().expect("the list")
        })
    };
    let list = ordered(false);
    assert_eq!(holders_but(Some(way)), (String::new(), 1), "one view in the list");
    drop(list);
    let list = ordered(false);
    assert_eq!(holders_but(None), (format!("{way}\n"), 0), "where no list is excused");
    drop(list);
    let list = ordered(true);
    let deep = "a static field: dev.rustnative.android.RnProbe.deep -> \
                [0] -> [0] -> [0] -> [0] -> [0] -> android.view.View";
    assert_eq!(holders_but(Some(way)), (format!("{way}, and {deep}\n"), 0), "another holder");
    drop(list);
    let lists = [ordered(false), ordered(false)];
    assert_eq!(holders_but(Some(way)), (format!("{way}\n"), 1), "a second view");
    drop(lists);
}
