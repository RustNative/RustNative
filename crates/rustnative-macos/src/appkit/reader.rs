//! What a screen reader gets of the application: the system's accessibility
//! interface for other programs, asked about this process.
//!
//! The system asks the person's leave before a program may read another, but
//! not before it reads itself. It answers itself on the thread that asks,
//! which has to be the main one, as it is when another program asks.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{NSObjectNSAccessibility as _, NSScreen, NSWindow};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};

use objc2_foundation::{NSPoint, NSString};

/// `AXUIElementRef` and its like, which are Core Foundation's objects.
type Ref = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(process: i32) -> Ref;
    fn AXUIElementSetMessagingTimeout(element: Ref, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(element: Ref, name: &CFString, value: *mut Ref) -> i32;
    fn AXUIElementIsAttributeSettable(element: Ref, name: &CFString, can: *mut u8) -> i32;
    fn AXUIElementSetAttributeValue(element: Ref, name: &CFString, value: &CFType) -> i32;
    fn AXUIElementCopyActionNames(element: Ref, names: *mut Ref) -> i32;
    fn AXUIElementCopyAttributeNames(element: Ref, names: *mut Ref) -> i32;
    fn AXUIElementPerformAction(element: Ref, name: &CFString) -> i32;
    fn AXValueGetValue(value: Ref, kind: u32, into: *mut c_void) -> bool;
}

/// What is read of one element.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Seen {
    pub(crate) role: String,
    pub(crate) subrole: String,
    /// Its label, or its title.
    pub(crate) name: String,
    pub(crate) help: String,
    pub(crate) value: String,
    pub(crate) enabled: bool,
    pub(crate) settable: bool,
    pub(crate) actions: Vec<String>,
    /// The facts it has beside these, each as `AXName=value`.
    pub(crate) facts: Vec<String>,
    /// From the top left of the first screen.
    pub(crate) frame: CGRect,
    pub(crate) inside: Vec<Self>,
}

impl Seen {
    /// The first element named `name`, this one included.
    pub(crate) fn named(&self, name: &str) -> Option<&Self> {
        if self.name == name {
            return Some(self);
        }
        self.inside.iter().find_map(|inside| inside.named(name))
    }
}

/// What is done with an element.
#[derive(Debug, Clone)]
pub(crate) enum Act {
    Perform(&'static str),
    SetNumber(f64),
}

struct Element(CFRetained<CFType>);

impl Element {
    /// # Safety
    ///
    /// `element` is an object that the caller was given to release, or null.
    unsafe fn owned(element: Ref) -> Option<Self> {
        let element = NonNull::new(element.cast_mut())?.cast::<CFType>();
        // SAFETY: this function's own contract.
        Some(Self(unsafe { CFRetained::from_raw(element) }))
    }

    fn application() -> Self {
        // SAFETY: any process may be named, and the answer is the caller's.
        unsafe {
            let id = i32::try_from(std::process::id()).expect("a process's number");
            let element = AXUIElementCreateApplication(id);
            AXUIElementSetMessagingTimeout(element, 5.0);
            let this = Self::owned(element).expect("this process");
            // It names the application in place of its windows then, and
            // whoever looks for one in there never comes to an end.
            let itself = this.inside().iter().any(|it| it.says("AXRole") == "AXApplication");
            assert!(!itself, "the screen is locked: the system tells a reader of no window");
            this
        }
    }

    fn raw(&self) -> Ref {
        CFRetained::as_ptr(&self.0).as_ptr().cast_const().cast()
    }

    fn ask(&self, name: &str) -> Option<CFRetained<CFType>> {
        let (name, mut value) = (CFString::from_str(name), std::ptr::null());
        // SAFETY: the element is one, and what it answers is the caller's.
        unsafe {
            AXUIElementCopyAttributeValue(self.raw(), &name, &raw mut value);
            Self::owned(value).map(|value| value.0)
        }
    }

    fn says(&self, name: &str) -> String {
        let Some(value) = self.ask(name) else { return String::new() };
        if let Some(text) = value.downcast_ref::<CFString>() {
            return text.to_string();
        }
        if let Some(number) = value.downcast_ref::<CFNumber>() {
            return number.as_f64().map(|number| number.to_string()).unwrap_or_default();
        }
        value.downcast_ref::<CFBoolean>().map(|is| is.as_bool().to_string()).unwrap_or_default()
    }

    fn place<T: Default>(&self, name: &str, kind: u32) -> T {
        let mut place = T::default();
        if let Some(value) = self.ask(name) {
            let value: Ref = CFRetained::as_ptr(&value).as_ptr().cast_const().cast();
            // SAFETY: `kind` is the number of `T`, as each caller gives it.
            unsafe { AXValueGetValue(value, kind, (&raw mut place).cast()) };
        }
        place
    }

    fn inside(&self) -> Vec<Self> {
        let Some(children) = self.ask("AXChildren") else { return Vec::new() };
        let Some(children) = children.downcast_ref::<CFArray>() else { return Vec::new() };
        // SAFETY: the children of an element are elements, which are objects.
        let children = unsafe { children.cast_unchecked::<CFType>() };
        children.iter().map(Self).collect()
    }

    /// The strings that `copy` gives of it.
    fn names(&self, copy: unsafe extern "C" fn(Ref, *mut Ref) -> i32) -> Vec<String> {
        let mut names = std::ptr::null();
        // SAFETY: the element is one, and what it answers is the caller's.
        let names = unsafe {
            copy(self.raw(), &raw mut names);
            Self::owned(names)
        };
        let Some(names) = &names else { return Vec::new() };
        let Some(names) = names.0.downcast_ref::<CFArray>() else { return Vec::new() };
        // SAFETY: the names are strings.
        let names = unsafe { names.cast_unchecked::<CFString>() };
        names.iter().map(|name| name.to_string()).collect()
    }

    /// What it says of these, if it has them at all.
    fn facts(&self) -> Vec<String> {
        const OPTIONAL: [&str; 4] = ["AXExpanded", "AXSelected", "AXDisclosureLevel", "AXIndex"];
        let has = self.names(AXUIElementCopyAttributeNames);
        let has = OPTIONAL.iter().filter(|name| has.iter().any(|it| it == *name));
        has.map(|name| format!("{name}={}", self.says(name))).collect()
    }

    fn read(&self) -> Seen {
        let mut settable = 0;
        // SAFETY: the element is one.
        unsafe {
            let value = CFString::from_static_str("AXValue");
            AXUIElementIsAttributeSettable(self.raw(), &value, &raw mut settable);
        }
        let label = self.says("AXDescription");
        Seen {
            role: self.says("AXRole"),
            subrole: self.says("AXSubrole"),
            name: if label.is_empty() { self.says("AXTitle") } else { label },
            help: self.says("AXHelp"),
            value: self.says("AXValue"),
            enabled: self.says("AXEnabled") == "true",
            settable: settable != 0,
            actions: self.names(AXUIElementCopyActionNames),
            facts: self.facts(),
            frame: CGRect::new(
                self.place::<CGPoint>("AXPosition", 1),
                self.place::<CGSize>("AXSize", 2),
            ),
            inside: self.inside().iter().map(Self::read).collect(),
        }
    }

    fn find(&self, name: &str) -> Option<Self> {
        if [self.says("AXDescription"), self.says("AXTitle")].iter().any(|it| it == name) {
            return Some(Self(self.0.clone()));
        }
        self.inside().iter().find_map(|inside| inside.find(name))
    }

    fn act(&self, act: &Act) -> bool {
        // SAFETY: the element is one, and a value is a number.
        let error = unsafe {
            match act {
                Act::Perform(name) => {
                    AXUIElementPerformAction(self.raw(), &CFString::from_str(name))
                }
                Act::SetNumber(value) => AXUIElementSetAttributeValue(
                    self.raw(),
                    &CFString::from_static_str("AXValue"),
                    &CFNumber::new_f64(*value),
                ),
            }
        };
        error == 0
    }
}

/// All that a screen reader finds in the windows.
pub(crate) fn windows() -> Seen {
    Element::application().read()
}

/// Does `act` to the element named `name`. Whether the system says it did.
pub(crate) fn act(name: &str, act: &Act) -> bool {
    Element::application().find(name).unwrap_or_else(|| panic!("nothing is {name:?}")).act(act)
}

/// The name of what is at `at` in `window`, from the top left of the first
/// screen. (The system's own question goes by what the person sees at that
/// place, where a test's window never is; this is what it asks the window.)
pub(crate) fn name_at(window: &NSWindow, at: CGPoint) -> String {
    let screens = NSScreen::screens(MainThreadMarker::from(window));
    let height = screens.firstObject().map_or(0.0, |first| first.frame().size.height);
    let found = window.accessibilityHitTest(NSPoint::new(at.x, height - at.y));
    // SAFETY: what is found is accessible, and so has the method.
    let name: Option<Retained<NSString>> =
        found.and_then(|found| unsafe { msg_send![&*found, accessibilityLabel] });
    name.map(|name| name.to_string()).unwrap_or_default()
}
