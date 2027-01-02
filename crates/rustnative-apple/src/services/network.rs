//! Whether the device has a network, by the system's own watch over its paths
//! (`PLAN.md` Milestone 47).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use dispatch2::DispatchQueue;
use rustnative_core::ServiceError;

/// How long the system may take to say it for the first time.
const FIRST: Duration = Duration::from_secs(2);

/// `nw_path_status_satisfied`, and `nw_path_status_satisfiable`: there is a
/// path, or there will be one once it is asked for.
const PATHS: [i32; 2] = [1, 3];

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> Option<NonNull<c_void>>;
    fn nw_path_monitor_set_queue(monitor: NonNull<c_void>, queue: &DispatchQueue);
    fn nw_path_monitor_set_update_handler(
        monitor: NonNull<c_void>,
        handler: &DynBlock<dyn Fn(NonNull<c_void>)>,
    );
    fn nw_path_monitor_start(monitor: NonNull<c_void>);
    fn nw_path_get_status(path: NonNull<c_void>) -> i32;
}

/// What the system said last, and that it said something.
static SAID: (Mutex<Option<bool>>, Condvar) = (Mutex::new(None), Condvar::new());

/// Whether the network is reachable, as the system sees it: that there is a
/// way out of this device, and not that a server answers.
///
/// The first call starts the watch, which goes on for as long as the process
/// runs, and waits for what it says: a few milliseconds.
///
/// # Errors
///
/// The system did not say.
pub fn network() -> Result<bool, ServiceError> {
    static WATCH: OnceLock<bool> = OnceLock::new();
    if !WATCH.get_or_init(watch) {
        return Err(ServiceError::new("the system gave no watch over the network"));
    }
    let said = SAID.0.lock().unwrap_or_else(PoisonError::into_inner);
    let (said, _) = SAID
        .1
        .wait_timeout_while(said, FIRST, |said| said.is_none())
        .unwrap_or_else(PoisonError::into_inner);
    said.ok_or_else(|| ServiceError::new("the system did not say whether there is a network"))
}

fn watch() -> bool {
    // SAFETY: no requirement. The monitor is the caller's, and is never let go
    // of: it watches to the process's end.
    let Some(monitor) = (unsafe { nw_path_monitor_create() }) else { return false };
    let heard = RcBlock::new(|path: NonNull<c_void>| {
        // SAFETY: the path that the watch hands over, for this call.
        let status = unsafe { nw_path_get_status(path) };
        *SAID.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(PATHS.contains(&status));
        SAID.1.notify_all();
    });
    let queue = DispatchQueue::new("dev.rustnative.network", None);
    // SAFETY: a live monitor, which keeps the queue and a copy of the block;
    // that holds nothing, and may run on any thread.
    unsafe {
        nw_path_monitor_set_queue(monitor, &queue);
        nw_path_monitor_set_update_handler(monitor, &heard);
        nw_path_monitor_start(monitor);
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_system_says_whether_there_is_a_network() {
        let started = std::time::Instant::now();
        let said = super::network().expect("the system says it");
        // A machine with a route out has a network, whatever it is named.
        let route = std::net::UdpSocket::bind("0.0.0.0:0")
            .and_then(|socket| socket.connect("192.0.2.1:9"))
            .is_ok();
        assert_eq!(said, route);
        assert!(started.elapsed() < super::FIRST);
        assert_eq!(super::network().ok(), Some(said), "and again, at once");
    }
}
