use rustnative_core::rsx;

fn main() {
    let (x, y) = ("a", "b");
    let _ = rsx! { <Label key="l" text={x, y} /> };
}
