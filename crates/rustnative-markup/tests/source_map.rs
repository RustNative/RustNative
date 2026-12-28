//! L2-F26: `proc_macro2` keeps, per thread, every text it has lexed (its
//! span source map never forgets a file). An editor or dev server that
//! recompiles a `.rsx` file on every keystroke must not grow by the file
//! each time.

#![allow(clippy::expect_used, reason = "a test: a failure is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use rustnative_markup::{CompileOptions, compile};

/// The bytes live allocations hold, over every thread.
static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

#[expect(
    clippy::cast_possible_wrap,
    reason = "no allocation exceeds isize::MAX bytes (Layout guarantees it)"
)]
// SAFETY: every method forwards to `System` with the arguments it was
// given and returns what `System` returned; the counting touches only an
// atomic, never the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract, which is `System`'s.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` came from this allocator, so from `System`.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn compiling_a_file_again_and_again_keeps_no_memory() {
    let screen = "fn row(i: u32) -> Node {\n    <Row key={format!(\"r{i}\")}><Label key=\"a\" text={i.to_string()} /></Row>\n}\n";
    let source = screen.repeat(200);
    let options = CompileOptions {
        source_path: PathBuf::from("src/screen.rsx"),
        src_root: PathBuf::from("src"),
        wrapper: None,
    };
    drop(compile(&source, &options).expect("compiles"));
    let mut heap = LIVE.load(Ordering::Relaxed);
    let mut kept: Vec<_> = (0..9)
        .map(|_| {
            for _ in 0..10 {
                drop(compile(&source, &options).expect("compiles"));
            }
            let before = std::mem::replace(&mut heap, LIVE.load(Ordering::Relaxed));
            (heap - before) / 10
        })
        .collect();
    // The median: a table that takes more room once is in one step of nine.
    println!("bytes kept a compile, in steps of ten: {kept:?}");
    kept.sort_unstable();
    assert!(kept[4] < 16, "{} bytes kept a compile of {} bytes", kept[4], source.len());
}
