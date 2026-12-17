// Declared by a test-only `mod declared;` in `layouts.rs`: none of this is
// counted.

fn hidden() -> u8 {
    let _ = std::fs::remove_file("z");
    Some(1).unwrap()
}
