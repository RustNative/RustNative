// A50 (L0-F4): only a margin can be negative, in either syntax.
use rustnative_core::{ColumnStyle, EdgeInsets, LayoutStyle, Margin, rsx};

fn main() {
    let _ = LayoutStyle::new().margin(Margin::all(-4));
    let _ = ColumnStyle::new().padding(EdgeInsets::all(-4));
    let _ = rsx! { <Column key="root" padding={EdgeInsets::all(-4)}></Column> };
}
