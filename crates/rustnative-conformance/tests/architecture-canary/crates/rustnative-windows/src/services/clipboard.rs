//! Tests that open the clipboard, all but one of them without saying so.

fn test_lock() -> Guard {
    LOCK.lock()
}

#[test]
fn it_reads() {
    let _clipboard = test_lock();
}

#[test]
#[ignore = "slow"]
fn it_writes_slowly() {
    let _clipboard = super::clipboard::test_lock();
}

fn held() -> Guard {
    crate::services::clipboard::test_lock()
}

#[test]
#[ignore = "opens the clipboard, on a desktop its user's own"]
fn it_says_so() {
    let _clipboard = test_lock();
}

#[test]
#[ignore = "writes to the clipboard"]
fn it_copies() {
    send(field(), WM_COPY);
}

#[test]
fn it_holds_it() {
    let _held = crate::ffi::Clipboard::open();
}

/// On a window station of its own.
fn paste() {
    send(field(), WM_PASTE);
}
