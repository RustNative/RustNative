//! The heap plateaus while every frame brings new node ids and new
//! colours (U32): every cache keyed by values the application chooses is
//! bounded or tied to a live owner. The same screen as the soak app's
//! `headless-churn` and `tui-churn` scenarios, here in minutes' worth of
//! frames instead of hours.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use rustnative_core::{
    Color, Component, Event, KeyCode, KeyModifiers, Node, NodeId, Size, VisualStyle, Window,
};
use rustnative_headless::HeadlessApp;
use rustnative_tui::TuiHarness;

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

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as `dealloc`; `new_size` meets `realloc`'s contract by the
        // caller's.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            LIVE.fetch_add(new_size as isize - layout.size() as isize, Ordering::Relaxed);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A screen whose every frame has new node ids and new colours.
struct Churn {
    frame: u32,
}

impl Component for Churn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { frame: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let [red, green, blue, _] = self.frame.to_le_bytes();
        let rows = (0..16_u8)
            .map(|row| {
                Node::label(format!("item-{}-{row}", self.frame), format!("frame {}", self.frame))
                    .with_style(
                        VisualStyle::new()
                            .foreground(Color::rgb(red, green, blue ^ row))
                            .background(Color::rgb(blue, red ^ row, green)),
                    )
            })
            .collect::<Vec<_>>();
        Node::column(format!("root-{}", self.frame), rows)
    }
    fn update(&mut self, event: Event) {
        if let Event::KeyDown { key: KeyCode::Function(5), .. } = event {
            self.frame = self.frame.wrapping_add(1);
        }
    }
}

/// How often the heap is compared with what it was one sweep before.
const STEPS: usize = 9;

/// The bytes a frame leaves behind, from `frame`, which advances the screen
/// one frame.
///
/// The heap is read right after each sweep of the key table: between two
/// sweeps it holds the names of the frames since. And the answer is the median
/// of the steps from one reading to the next, not their sum: a hash table may
/// double at any frame, the 500th or the 10,000th, by up to 45 KB and once.
/// That is one step of nine, where what a frame leaves behind is in each.
///
/// Not seen: a leak in fewer than every second sweep, so one rarer than about
/// 480 frames. The weekly soak (`headless-churn`, `tui-churn`) is for that.
fn growth(mut frame: impl FnMut()) -> isize {
    let mut heap = Vec::with_capacity(STEPS + 2);
    let mut keys = NodeId::interned_keys();
    for at in 0_isize.. {
        frame();
        let now = NodeId::interned_keys();
        if now < keys {
            heap.push((at, LIVE.load(Ordering::Relaxed)));
            // The first step is still the start of the application.
            if heap.len() == STEPS + 2 {
                break;
            }
        }
        keys = now;
        assert!(at < 6_000, "the key table is no longer swept: {now} keys");
    }
    let mut steps: Vec<_> =
        heap.windows(2).skip(1).map(|two| (two[1].1 - two[0].1) / (two[1].0 - two[0].0)).collect();
    steps.sort_unstable();
    steps[STEPS / 2]
}

/// Each backend's test runs on its own thread, so another test's
/// allocations (the harness runs tests in parallel) would blur the count:
/// the two run one after the other in one test.
#[test]
fn the_heap_plateaus_while_every_frame_has_new_ids_and_colours() {
    let mut app = HeadlessApp::launch(Window::new("Churn", Size::new(480, 600)), || Churn::new(()));
    let headless = growth(|| {
        app.press(KeyCode::Function(5), KeyModifiers::default());
        app.settle();
    });
    drop(app);

    let mut terminal =
        TuiHarness::launch(Window::new("Churn", Size::new(0, 0)), 100, 30, || Churn::new(()));
    let tui = growth(|| {
        terminal.press(KeyCode::Function(5), KeyModifiers::default());
        terminal.settle();
        // A terminal takes what is written each frame; the kept
        // output's own bound is the harness's test.
        drop(terminal.take_written());
    });
    eprintln!(
        "bytes a frame: headless {headless}, terminal {tui}; interned keys {}",
        NodeId::interned_keys()
    );
    assert!(headless < 8, "headless grows {headless} bytes a frame");
    assert!(tui < 8, "terminal grows {tui} bytes a frame");
}
