//! What expanding markup costs, counted in allocations rather than time
//! (plan Task 2.3, E10): ten times the elements is at most the budgeted
//! ratio more work (`budgets/core.toml`, `markup_expand_ratio_2000_200`),
//! and looking an element up in the grammar's table allocates nothing
//! (L2-F24).

#![allow(clippy::expect_used, reason = "a test: a failure is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use proc_macro2::TokenStream;

thread_local! {
    /// Allocations made on this thread: each test counts its own.
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every method forwards to `System` with the arguments it was
// given and returns what `System` returned; the counting touches only a
// thread-local counter, never the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // A thread whose locals are gone counts nothing.
        ALLOCATIONS.try_with(|count| count.set(count.get() + 1)).unwrap_or_default();
        // SAFETY: the caller upholds `alloc`'s contract, which is `System`'s.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` came from this allocator, so from `System`.
        unsafe { System.dealloc(pointer, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations_in(work: impl FnOnce()) -> usize {
    let before = ALLOCATIONS.with(Cell::get);
    work();
    ALLOCATIONS.with(Cell::get) - before
}

/// A column of `count` labels, each with an attribute expression.
fn column(count: usize) -> TokenStream {
    let labels = (0..count)
        .map(|index| format!("<Label key=\"l{index}\" text={{text({index})}} width={{w}} />"))
        .collect::<Vec<_>>()
        .concat();
    format!("<Column key=\"root\" gap=4>{labels}</Column>").parse().expect("tokenizes")
}

#[test]
fn expanding_ten_times_the_elements_is_at_most_the_budgeted_ratio_more_work() {
    let budget = include_str!("../../../budgets/core.toml");
    let max: f64 = budget
        .lines()
        .find(|line| line.starts_with("markup_expand_ratio_2000_200"))
        .and_then(|line| line.split("max = ").nth(1))
        .and_then(|rest| rest.split([',', ' ', '}']).next())
        .and_then(|max| max.parse().ok())
        .expect("budgets/core.toml has markup_expand_ratio_2000_200 = { max = N, ... }");
    let cost = |count: usize| {
        let tokens = column(count);
        allocations_in(|| drop(rustnative_markup::expand(tokens).expect("expands")))
    };
    let _warm = cost(10);
    let (small, large) = (cost(200), cost(2000));
    #[expect(clippy::cast_precision_loss, reason = "allocation counts are far below 2^52")]
    let ratio = large as f64 / small as f64;
    assert!(ratio <= max, "2000 elements cost {large} allocations, 200 cost {small}: {ratio:.2}");
}

#[test]
fn looking_an_element_up_allocates_nothing() {
    std::hint::black_box(rustnative_markup::table::is_builtin("Column"));
    let allocations = allocations_in(|| {
        for name in ["Column", "Label", "Grid", "Card"] {
            std::hint::black_box(rustnative_markup::table::is_builtin(name));
        }
    });
    assert_eq!(allocations, 0, "the element table is built once");
}
