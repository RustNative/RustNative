//! A translator's file costs memory in proportion to its size, however its
//! terms multiply (review I1, L2-F30): parsing, checking, and replacing a
//! file hold no term's text written out.
//!
//! One test in its own binary, so the allocator below counts it alone.

#![allow(clippy::unwrap_used, reason = "a failed expectation is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustnative_i18n::Catalogues;

/// The system allocator, remembering the most bytes live at once.
struct Peak;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: every call is forwarded unchanged to `System`, which upholds
// `GlobalAlloc`'s contract; the only additions are atomic counters.
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's obligations for `alloc` pass through as is.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's obligations for `alloc_zeroed` pass through.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` came from `System` with this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        grew(new_size);
        // SAFETY: the caller's obligations for `realloc` pass through.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Peak = Peak;

#[test]
fn thousands_of_64_kib_terms_cost_only_their_source() {
    // The reviewer's 63 KB file: 14 lines build a 64 KiB term by doubling,
    // and 4 000 lines each name it once more.
    let mut source = String::from("-t0 = xxxxxxxx\n");
    for k in 1..=13 {
        writeln!(source, "-t{k} = {{-t{}}}{{-t{}}}", k - 1, k - 1).unwrap();
    }
    for k in 0..4000 {
        writeln!(source, "-u{k} = {{-t13}}").unwrap();
    }
    source.push_str("m = { -u7 }\n");
    assert!(source.len() < 64 * 1024, "{} bytes", source.len());
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let catalogues = Catalogues::parse("en", &[("en", &source)]).unwrap();
    let edited = catalogues.with_file("en", &source).unwrap();
    let used = PEAK.load(Ordering::Relaxed) - before;
    // Writing the terms out held 256 MiB for each copy.
    assert!(used < 16 << 20, "{} MiB at the peak", used >> 20);
    assert_eq!(edited.format("en", "m", &[]).len(), 64 * 1024);
}
