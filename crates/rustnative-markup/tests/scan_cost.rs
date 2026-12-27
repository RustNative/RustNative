//! What the `.rsx` compiler's scan costs, counted in bytes allocated
//! rather than time (U32 fix round 1, M5; L2-F24): it copied the rest of a
//! group for every element in it, so a group of 2 000 sibling elements cost
//! four times what 1 000 did. Twice the siblings must cost about twice as
//! much. And an edit costs the item it is in, not the file (task 9.3). One
//! test, so that no other allocates while it counts (the compiler works on
//! a thread of its own).

#![allow(clippy::expect_used, reason = "a test: a failure is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustnative_markup::{CompileOptions, Lowering, compile};

/// Bytes allocated so far, over every thread.
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method forwards to `System` with the arguments it was
// given and returns what `System` returned; the counting touches only an
// atomic, never the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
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

/// A function returning `count` sibling elements in one group.
fn siblings(count: usize) -> String {
    let mut elements = String::new();
    for index in 0..count {
        elements.push_str("<Label key=\"k");
        elements.push_str(&index.to_string());
        elements.push_str("\" text=\"x\" />, ");
    }
    format!("fn f() -> Vec<Node> {{\n    vec![{elements}]\n}}\n")
}

#[test]
fn twice_the_sibling_elements_cost_about_twice_as_much_to_compile() {
    let options = CompileOptions {
        source_path: PathBuf::from("src/screen.rsx"),
        src_root: PathBuf::from("src"),
        wrapper: None,
    };
    let cost = |count: usize| {
        let source = siblings(count);
        let before = ALLOCATED.load(Ordering::Relaxed);
        let output = compile(&source, &options).expect("compiles");
        let bytes = ALLOCATED.load(Ordering::Relaxed) - before;
        assert_eq!(output.code.matches("rsx!(").count(), count);
        bytes
    };
    let _warm = cost(10);
    let (single, double) = (cost(1_000), cost(2_000));
    #[expect(clippy::cast_precision_loss, reason = "byte counts are far below 2^52")]
    let ratio = double as f64 / single as f64;
    // Linear is 2; the copying scan was about 4.
    assert!(
        ratio < 2.6,
        "2 000 siblings allocated {double} bytes, 1 000 allocated {single}: {ratio:.2}"
    );

    let file = |text: &str| {
        let function = "fn f() -> Node {\n    <Label key=\"k\" text=\"x\" />\n}\n";
        [
            function.repeat(500),
            function.replace("\"x\"", &format!("\"{text}\"")),
            function.repeat(499),
        ]
        .concat()
    };
    let before = ALLOCATED.load(Ordering::Relaxed);
    let mut lowering = Lowering::new(&file("x"), options).expect("compiles");
    let whole = ALLOCATED.load(Ordering::Relaxed) - before;
    let edited = file("xy");
    let before = ALLOCATED.load(Ordering::Relaxed);
    lowering.update(&edited).expect("compiles");
    let edit = ALLOCATED.load(Ordering::Relaxed) - before;
    assert!(edit < whole / 50, "an edit allocated {edit} bytes, the whole file {whole}");

    // A new item above the others, which has no end until its last letter.
    let mut top = String::new();
    for letter in "fn new_view(cx: &mut Cx, names: &[&str]) -> Node { todo!() }".chars() {
        top.push(letter);
        let mut edited = file("xy");
        let (middle, _) = edited.match_indices("fn f").nth(250).expect("1 000 functions");
        edited.insert_str(middle, &format!("{top}\n"));
        let before = ALLOCATED.load(Ordering::Relaxed);
        let lowered = lowering.update(&edited).is_ok();
        let edit = ALLOCATED.load(Ordering::Relaxed) - before;
        assert_eq!(
            lowered,
            top.matches(['(', '[', '{']).count() == top.matches([')', ']', '}']).count()
        );
        assert!(edit < whole / 50, "{top:?} allocated {edit} bytes, the whole file {whole}");
    }

    // An item that loses its end goes on into the next one.
    let (middle, _) = edited.match_indices("fn f").nth(250).expect("1 000 functions");
    let (above, below) = edited.split_at(middle);
    let with = |item: &str| [above, item, below].concat();
    lowering.update(&with("const A: u8 = 1;\n")).expect("compiles");
    let open = with("const A: u8 = 1\n");
    let before = ALLOCATED.load(Ordering::Relaxed);
    lowering.update(&open).expect("compiles");
    let edit = ALLOCATED.load(Ordering::Relaxed) - before;
    assert!(edit < whole / 50, "an open item allocated {edit} bytes, the whole file {whole}");
}
