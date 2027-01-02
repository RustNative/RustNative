//! `PermissionService` on Apple's systems: what the person lets the
//! application use, as each of the system's frameworks tells it.
//!
//! | Permission | Framework | `Info.plist` must say why in |
//! |---|---|---|
//! | Camera | `AVFoundation` | `NSCameraUsageDescription` |
//! | Microphone | `AVFoundation` | `NSMicrophoneUsageDescription` |
//! | Location | Core Location | `NSLocationWhenInUseUsageDescription` |
//! | Contacts | Contacts | `NSContactsUsageDescription` |
//! | Photos | `PhotoKit` | `NSPhotoLibraryUsageDescription` |
//! | Bluetooth | Core Bluetooth | `NSBluetoothAlwaysUsageDescription` |
//! | Notifications | User Notifications | (none) |
//!
//! The system ends an application that asks without having said why, so the
//! request is refused here before that. It asks a person once: what they
//! refused, only they can allow, in the system's settings.
//!
//! A framework is loaded when it is first asked, so that an application that
//! uses none of this does not start more slowly for it.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Mutex, PoisonError};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSBundle, NSString, ns_string};
use rustnative_core::{Permission, PermissionService, PermissionState, ServiceError};

use super::main_thread::{Reply, ask_main};
use super::notifications;

/// The permission service of Apple's systems.
#[derive(Debug, Clone)]
pub struct ApplePermissions {
    open_settings: fn(Permission) -> bool,
}

impl ApplePermissions {
    /// The service, whose settings pages `open_settings` opens: each system
    /// has its own way to them.
    #[must_use]
    pub const fn new(open_settings: fn(Permission) -> bool) -> Self {
        Self { open_settings }
    }
}

/// The class `name` of `framework`, which is loaded if it is not.
fn class(framework: &str, name: &CStr) -> Result<&'static AnyClass, ServiceError> {
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    }
    /// `RTLD_LAZY`
    const LAZY: i32 = 1;
    if let Some(class) = AnyClass::get(name) {
        return Ok(class);
    }
    let path = format!("/System/Library/Frameworks/{framework}.framework/{framework}");
    if let Ok(path) = CString::new(path) {
        // SAFETY: a path that ends in a zero. The framework is the system's,
        // and stays loaded.
        unsafe { dlopen(path.as_ptr(), LAZY) };
    }
    AnyClass::get(name)
        .ok_or_else(|| ServiceError::unavailable(format!("this system has no {framework}")))
}

/// What the numbers of every framework but the notifications' mean.
const fn told(status: isize) -> PermissionState {
    match status {
        0 => PermissionState::NotAsked,
        3 => PermissionState::Granted,
        4 => PermissionState::Limited,
        // Refused, or kept from the person too (by a parent, by a company).
        _ => PermissionState::PermanentlyDenied,
    }
}

/// The name that `AVFoundation` has for what `permission` is about.
fn media(permission: Permission) -> &'static NSString {
    if permission == Permission::Camera { ns_string!("vide") } else { ns_string!("soun") }
}

/// Contacts, and no part of them (`CNEntityTypeContacts`).
const CONTACTS: isize = 0;
/// To read and to add (`PHAccessLevelReadWrite`).
const READ_WRITE: isize = 2;

fn state(permission: Permission) -> Result<PermissionState, ServiceError> {
    let status: isize = match permission {
        Permission::Camera | Permission::Microphone => {
            let devices = class("AVFoundation", c"AVCaptureDevice")?;
            // SAFETY: the method takes a media type and answers a number.
            unsafe { msg_send![devices, authorizationStatusForMediaType: media(permission)] }
        }
        Permission::Location => {
            let manager = class("CoreLocation", c"CLLocationManager")?;
            // SAFETY: the method takes nothing and answers a number of 32 bits.
            let status: i32 = unsafe { msg_send![manager, authorizationStatus] };
            // Always, or while it is used: either is all that is asked for.
            if status == 4 { 3 } else { status.try_into().unwrap_or(0) }
        }
        Permission::Contacts => {
            let store = class("Contacts", c"CNContactStore")?;
            // SAFETY: the method takes a number and answers one.
            unsafe { msg_send![store, authorizationStatusForEntityType: CONTACTS] }
        }
        Permission::Photos => {
            let library = class("Photos", c"PHPhotoLibrary")?;
            // SAFETY: as above.
            unsafe { msg_send![library, authorizationStatusForAccessLevel: READ_WRITE] }
        }
        Permission::Bluetooth => {
            let manager = class("CoreBluetooth", c"CBManager")?;
            // SAFETY: the method takes nothing and answers a number.
            unsafe { msg_send![manager, authorization] }
        }
        Permission::Notifications => return notifications::state_now(),
        _ => return Err(unknown()),
    };
    Ok(told(status))
}

fn unknown() -> ServiceError {
    ServiceError::unavailable("Apple's systems have no such permission")
}

/// The line of `Info.plist` that says why the application asks.
const fn reason(permission: Permission) -> Option<&'static str> {
    Some(match permission {
        Permission::Camera => "NSCameraUsageDescription",
        Permission::Microphone => "NSMicrophoneUsageDescription",
        Permission::Location => "NSLocationWhenInUseUsageDescription",
        Permission::Contacts => "NSContactsUsageDescription",
        Permission::Photos => "NSPhotoLibraryUsageDescription",
        Permission::Bluetooth => "NSBluetoothAlwaysUsageDescription",
        _ => return None,
    })
}

fn says_why(key: &str) -> bool {
    NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str(key)).is_some()
}

struct Ivars {
    permission: Permission,
    reply: Mutex<Option<Reply<PermissionState>>>,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeAuthorization"]
    #[ivars = Ivars]
    /// Hears that the person answered, from a framework that tells its
    /// manager's delegate.
    struct Asking;

    impl Asking {
        #[unsafe(method(locationManagerDidChangeAuthorization:))]
        fn location(&self, _manager: &AnyObject) {
            self.look();
        }

        #[unsafe(method(centralManagerDidUpdateState:))]
        fn bluetooth(&self, _manager: &AnyObject) {
            self.look();
        }
    }
);

impl Asking {
    /// Answers, once the person has. The frameworks call before that too.
    fn look(&self) {
        let now = state(self.ivars().permission);
        if now == Ok(PermissionState::NotAsked) {
            return;
        }
        let mut reply = self.ivars().reply.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(reply) = reply.take() {
            // Refused only when nobody waits any more.
            drop(reply.send(now));
        }
    }
}

thread_local! {
    /// The managers that ask, each with its delegate, which it does not keep.
    static ASKING: RefCell<Vec<(Retained<AnyObject>, Retained<Asking>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Asks through a manager and its delegate.
fn ask_through_a_manager(
    permission: Permission,
    main: MainThreadMarker,
    reply: Reply<PermissionState>,
) {
    // Those that have their answer are done with.
    ASKING.with_borrow_mut(|asking| {
        asking.retain(|(_, delegate)| {
            let reply = delegate.ivars().reply.lock().unwrap_or_else(PoisonError::into_inner);
            reply.as_ref().is_some_and(|reply| !reply.is_closed())
        });
    });
    let location = permission == Permission::Location;
    let found = if location {
        class("CoreLocation", c"CLLocationManager")
    } else {
        class("CoreBluetooth", c"CBCentralManager")
    };
    let found = match found {
        Ok(found) => found,
        Err(error) => return drop(reply.send(Err(error))),
    };
    let ivars = Ivars { permission, reply: Mutex::new(Some(reply)) };
    let this = Asking::alloc(main).set_ivars(ivars);
    // SAFETY: the superclass's own initializer.
    let delegate: Retained<Asking> = unsafe { msg_send![super(this), init] };
    // SAFETY: each manager is made by its own initializer, and given a
    // delegate that lives as long as it in `ASKING`, and has the method that
    // is asked of one. Both are told of on the main thread, where they are
    // made.
    let manager: Retained<AnyObject> = unsafe {
        if location {
            let manager: Retained<AnyObject> = msg_send![found, new];
            let _: () = msg_send![&manager, setDelegate: &*delegate];
            let _: () = msg_send![&manager, requestWhenInUseAuthorization];
            manager
        } else {
            let manager: objc2::rc::Allocated<AnyObject> = msg_send![found, alloc];
            let queue: *const AnyObject = std::ptr::null();
            msg_send![manager, initWithDelegate: &*delegate, queue: queue]
        }
    };
    ASKING.with_borrow_mut(|asking| asking.push((manager, delegate)));
}

/// Has the system ask the person; the answer is then to be looked up.
fn ask(permission: Permission, main: MainThreadMarker, reply: Reply<PermissionState>) {
    if matches!(permission, Permission::Location | Permission::Bluetooth) {
        return ask_through_a_manager(permission, main, reply);
    }
    let reply = Mutex::new(Some(reply));
    let answered = move || {
        let reply = reply.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(reply) = reply {
            drop(reply.send(state(permission)));
        }
    };
    let asked = match permission {
        Permission::Camera | Permission::Microphone => {
            class("AVFoundation", c"AVCaptureDevice").map(|devices| {
                let heard = RcBlock::new(move |_: Bool| answered());
                // SAFETY: a media type, and a block that takes a truth value
                // and may run on any thread.
                unsafe {
                    let () = msg_send![
                        devices,
                        requestAccessForMediaType: media(permission),
                        completionHandler: &*heard
                    ];
                }
            })
        }
        Permission::Contacts => class("Contacts", c"CNContactStore").map(|store| {
            let heard = RcBlock::new(move |_: Bool, _: *mut AnyObject| answered());
            // SAFETY: a store of its own, a number, and a block that takes a
            // truth value and an error, and may run on any thread.
            unsafe {
                let store: Retained<AnyObject> = msg_send![store, new];
                let () = msg_send![&store, requestAccessForEntityType: CONTACTS, completionHandler: &*heard];
            }
        }),
        _ => class("Photos", c"PHPhotoLibrary").map(|library| {
            let heard = RcBlock::new(move |_: isize| answered());
            // SAFETY: a number, and a block that takes one and may run on any
            // thread.
            unsafe {
                let () = msg_send![library, requestAuthorizationForAccessLevel: READ_WRITE, handler: &*heard];
            }
        }),
    };
    // Without the framework the block is gone, and the reply with it. `state`
    // has said why by then.
    drop(asked);
}

#[async_trait::async_trait]
impl PermissionService for ApplePermissions {
    fn state(&self, permission: Permission) -> Result<PermissionState, ServiceError> {
        state(permission)
    }

    async fn request(&self, permission: Permission) -> Result<PermissionState, ServiceError> {
        if permission == Permission::Notifications {
            return notifications::request().await;
        }
        let now = state(permission)?;
        if now != PermissionState::NotAsked {
            return Ok(now);
        }
        let key = reason(permission).ok_or_else(unknown)?;
        if !says_why(key) {
            return Err(ServiceError::new(format!(
                "the application's Info.plist does not say why it asks: the system would end it; \
                 add `{key}`"
            )));
        }
        ask_main(move |main, reply| ask(permission, main, reply)).await
    }

    fn open_settings(&self, permission: Permission) -> bool {
        (self.open_settings)(permission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Permission; 6] = [
        Permission::Camera,
        Permission::Microphone,
        Permission::Location,
        Permission::Contacts,
        Permission::Photos,
        Permission::Bluetooth,
    ];

    // Looking asks nobody anything.
    #[test]
    fn every_permissions_state_is_told() {
        let service = ApplePermissions::new(|_| false);
        for permission in ALL {
            service.state(permission).unwrap_or_else(|error| panic!("{permission:?}: {error}"));
        }
        assert!(!service.open_settings(Permission::Camera));
    }

    // The system ends a process that asks without having said why.
    #[test]
    fn a_request_that_does_not_say_why_is_refused_and_names_what_is_missing() {
        let service = ApplePermissions::new(|_| false);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        for permission in ALL {
            let before = service.state(permission).expect("a state");
            let std::task::Poll::Ready(answer) =
                service.request(permission).as_mut().poll(&mut context)
            else {
                panic!("{permission:?}: the person is being asked");
            };
            match answer {
                // Answered before, for the program the tests were started by.
                Ok(now) => assert!(now == before && now != PermissionState::NotAsked),
                Err(error) => {
                    let key = reason(permission).expect("a key");
                    assert!(error.to_string().contains(key), "{error}");
                }
            }
        }
    }

    #[test]
    fn what_the_frameworks_say_is_told_as_it_is() {
        let states = [0, 1, 2, 3, 4].map(told);
        assert_eq!(
            states,
            [
                PermissionState::NotAsked,
                PermissionState::PermanentlyDenied,
                PermissionState::PermanentlyDenied,
                PermissionState::Granted,
                PermissionState::Limited,
            ]
        );
        assert!(class("NoSuchKit", c"RustNativeNoSuchClass").is_err());
    }
}
