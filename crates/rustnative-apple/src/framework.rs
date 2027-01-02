//! Classes of frameworks that few applications use, loaded when first asked
//! for: an application that uses none of them does not start more slowly.

use std::ffi::{CStr, CString, c_char, c_void};

use objc2::runtime::AnyClass;

/// The class `name` of the system's `framework`, which is loaded if it is
/// not. `None` where the system has no such class.
#[must_use]
pub fn class(framework: &str, name: &CStr) -> Option<&'static AnyClass> {
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    }
    /// `RTLD_LAZY`
    const LAZY: i32 = 1;
    if let Some(class) = AnyClass::get(name) {
        return Some(class);
    }
    let path = format!("/System/Library/Frameworks/{framework}.framework/{framework}");
    if let Ok(path) = CString::new(path) {
        // SAFETY: a path that ends in a zero. The framework is the system's,
        // and stays loaded.
        unsafe { dlopen(path.as_ptr(), LAZY) };
    }
    AnyClass::get(name)
}
