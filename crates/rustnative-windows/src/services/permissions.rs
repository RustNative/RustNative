//! `PermissionService` on Windows.
//!
//! Windows gates three resources for desktop applications — camera,
//! microphone, and location — through the privacy settings' consent store,
//! and never prompts an unpackaged application: the person decides in
//! Settings. So `request` reports the current state and `open_settings`
//! opens the right Settings page. `Granted` means "may be used now"
//! ([`PermissionState::allows_use`]), not that a person was asked: for what
//! Windows does not gate for a desktop application at all, it says that.
//!
//! | Permission | Source | Mapping |
//! |---|---|---|
//! | Camera, Microphone, Location | `…\CapabilityAccessManager\ConsentStore\<resource>` `Value` for the machine (`HKLM`) and the person (`HKCU`), and the person's `NonPackaged` subkey | any `Deny` → `PermanentlyDenied` (only Settings can change it); otherwise `Granted` |
//! | Notifications | `HKCU\…\PushNotifications` `ToastEnabled` | 0 → `PermanentlyDenied`; otherwise `Granted`. Settings can also silence one application, or all for a while; Windows tells a desktop application neither |
//! | Contacts, Photos, Bluetooth | none: not gated | `Granted` |
//!
//! A value that is not there was never set, which Windows treats as allowed.
//! One that cannot be read is an error, never an answer (L6-F20).

use rustnative_core::{Permission, PermissionService, PermissionState, ServiceError};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::native::util::wide;

/// Windows' permission service. Stateless: every answer is read from the
/// consent store when asked, so a change in Settings is seen immediately.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsPermissions;

impl WindowsPermissions {
    /// The service.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

fn consent_key(permission: Permission) -> Option<&'static str> {
    match permission {
        Permission::Camera => Some("webcam"),
        Permission::Microphone => Some("microphone"),
        Permission::Location => Some("location"),
        _ => None,
    }
}

fn settings_page(permission: Permission) -> Option<&'static str> {
    match permission {
        Permission::Camera => Some("ms-settings:privacy-webcam"),
        Permission::Microphone => Some("ms-settings:privacy-microphone"),
        Permission::Location => Some("ms-settings:privacy-location"),
        Permission::Notifications => Some("ms-settings:notifications"),
        Permission::Contacts => Some("ms-settings:privacy-contacts"),
        Permission::Photos => Some("ms-settings:privacy-pictures"),
        Permission::Bluetooth => Some("ms-settings:bluetooth"),
        _ => None,
    }
}

const CURRENT_VERSION: &str = r"Software\Microsoft\Windows\CurrentVersion";

/// Reads the value `name` of `subkey` into `buffer`; `false` when there is
/// none.
fn read<T>(
    root: HKEY,
    subkey: &str,
    name: &str,
    kind: REG_ROUTINE_FLAGS,
    buffer: &mut [T],
) -> Result<bool, ServiceError> {
    let (key, value) = (wide(subkey), wide(name));
    let mut size = u32::try_from(size_of_val(buffer)).unwrap_or(0);
    // SAFETY: both names are NUL-terminated; `buffer`/`size` describe a
    // writable buffer of that many bytes, and `kind` a type whose every
    // value is one of `T` (`u16` text, or a `u32`).
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            kind,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        status => {
            let error = std::io::Error::from_raw_os_error(i32::try_from(status).unwrap_or(0));
            Err(ServiceError::new(format!("reading {subkey}: {error}")).with_source(error))
        }
    }
}

fn denies(root: HKEY, subkey: &str) -> Result<bool, ServiceError> {
    let mut buffer = [0_u16; 64];
    let there = read(root, subkey, "Value", RRF_RT_REG_SZ, &mut buffer)?;
    let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    Ok(there && String::from_utf16_lossy(&buffer[..length]).eq_ignore_ascii_case("Deny"))
}

/// The state of a permission kept under `store`, which is
/// [`CURRENT_VERSION`] outside this module's tests.
fn state_in(store: &str, permission: Permission) -> Result<PermissionState, ServiceError> {
    let denied = if let Some(resource) = consent_key(permission) {
        let consent = format!(r"{store}\CapabilityAccessManager\ConsentStore\{resource}");
        denies(HKEY_LOCAL_MACHINE, &consent)?
            || denies(HKEY_CURRENT_USER, &consent)?
            || denies(HKEY_CURRENT_USER, &format!(r"{consent}\NonPackaged"))?
    } else if permission == Permission::Notifications {
        let mut enabled = [1_u32];
        let subkey = format!(r"{store}\PushNotifications");
        read(HKEY_CURRENT_USER, &subkey, "ToastEnabled", RRF_RT_REG_DWORD, &mut enabled)?
            && enabled == [0]
    } else {
        false
    };
    Ok(if denied { PermissionState::PermanentlyDenied } else { PermissionState::Granted })
}

#[async_trait::async_trait]
impl PermissionService for WindowsPermissions {
    fn state(&self, permission: Permission) -> Result<PermissionState, ServiceError> {
        state_in(CURRENT_VERSION, permission)
    }

    async fn request(&self, permission: Permission) -> Result<PermissionState, ServiceError> {
        // Windows does not prompt a desktop application; the answer is
        // whatever the person set in Settings.
        self.state(permission)
    }

    fn open_settings(&self, permission: Permission) -> bool {
        let Some(page) = settings_page(permission) else { return false };
        let verb = wide("open");
        let target = wide(page);
        // SAFETY: both strings are NUL-terminated and outlive the call; a
        // null window and directory are documented as allowed.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // `ShellExecuteW` reports success as a value greater than 32.
        result as isize > 32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_permission_has_an_answer_on_this_machine() {
        let service = WindowsPermissions::new();
        for permission in [
            Permission::Camera,
            Permission::Microphone,
            Permission::Location,
            Permission::Notifications,
            Permission::Contacts,
            Permission::Photos,
            Permission::Bluetooth,
        ] {
            let state = service.state(permission).expect("the consent store is readable");
            assert!(
                matches!(state, PermissionState::Granted | PermissionState::PermanentlyDenied),
                "{permission:?}: {state:?}"
            );
        }
    }

    /// A key of this test's own under `HKEY_CURRENT_USER`, removed with
    /// everything in it.
    struct Store(String);

    impl Store {
        fn new(name: &str) -> Self {
            Self(format!(r"Software\rustnative-test-{}-{name}", std::process::id()))
        }

        fn set(&self, subkey: &str, name: &str, kind: u32, data: &[u8]) {
            use windows_sys::Win32::System::Registry::RegSetKeyValueW;
            let (key, name) = (wide(format!(r"{}\{subkey}", self.0)), wide(name));
            // SAFETY: NUL-terminated names and a buffer of the length given.
            let status = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    kind,
                    data.as_ptr().cast(),
                    u32::try_from(data.len()).unwrap(),
                )
            };
            assert_eq!(status, ERROR_SUCCESS);
        }

        fn text(&self, subkey: &str, text: &str) {
            let data: Vec<u8> = wide(text).iter().flat_map(|unit| unit.to_le_bytes()).collect();
            self.set(subkey, "Value", windows_sys::Win32::System::Registry::REG_SZ, &data);
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let key = wide(&self.0);
            // SAFETY: a NUL-terminated name: this test's own key.
            unsafe {
                windows_sys::Win32::System::Registry::RegDeleteTreeW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                )
            };
        }
    }

    // L6-F20: a value that could not be read was "granted".
    #[test]
    fn a_permission_is_what_the_registry_says_and_an_error_when_it_cannot_say() {
        let store = Store::new("consent");
        let state = |permission| state_in(&store.0, permission);
        let webcam = r"CapabilityAccessManager\ConsentStore\webcam";
        assert_eq!(state(Permission::Camera).unwrap(), PermissionState::Granted, "never set");
        store.text(webcam, "Allow");
        store.text(&format!(r"{webcam}\NonPackaged"), "Deny");
        assert_eq!(state(Permission::Camera).unwrap(), PermissionState::PermanentlyDenied);
        store.text(&format!(r"{webcam}\NonPackaged"), "Allow");
        assert_eq!(state(Permission::Camera).unwrap(), PermissionState::Granted);
        // Longer than any answer there is.
        store.text(webcam, &"x".repeat(200));
        assert!(state(Permission::Camera).is_err());

        let toast = |value: u32| {
            let kind = windows_sys::Win32::System::Registry::REG_DWORD;
            store.set("PushNotifications", "ToastEnabled", kind, &value.to_le_bytes());
        };
        assert_eq!(state(Permission::Notifications).unwrap(), PermissionState::Granted);
        toast(0);
        assert_eq!(state(Permission::Notifications).unwrap(), PermissionState::PermanentlyDenied);
        toast(1);
        assert_eq!(state(Permission::Notifications).unwrap(), PermissionState::Granted);
    }
}
