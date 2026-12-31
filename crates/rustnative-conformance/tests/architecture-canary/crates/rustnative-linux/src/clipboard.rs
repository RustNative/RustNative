//! Tests that write the clipboard, two of them without asking.

#[test]
fn it_copies_on_gtk() {
    window
        .clipboard()
        .set_text("copied");
}

#[tokio::test]
async fn it_copies_in_a_browser() {
    page.grant(&origin, &["clipboardReadWrite"]).unwrap();
}

#[test]
fn it_asks_first() {
    if clipboard_or_skip() {
        window.clipboard().set_text("copied");
    }
}

/// No test: whoever calls it asks.
fn copy() {
    window.clipboard().set_text("copied");
}
