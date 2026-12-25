use rustnative_core::rsx;

fn main() {
    let (a, b) = ("a", "b");
    let _ = rsx! { <Label key="l" text={a; b} /> };
}
