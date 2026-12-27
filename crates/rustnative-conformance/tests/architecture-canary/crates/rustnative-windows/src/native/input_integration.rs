//! Tests that send real input, all but one of them without saying so.

fn choose(item: &Item) {
    item.Select();
}

#[test]
fn it_asks_through_a_function() {
    choose(&item());
}

struct PutBack;

impl Drop for PutBack {
    fn drop(&mut self) {
        unsafe { SetCursorPos(0, 0) };
    }
}

#[test]
fn it_moves_the_cursor() {
    let _back = PutBack;
}

#[test]
fn it_asks_in_a_macro() {
    ask!(item, |it| it.Toggle());
}

#[test]
fn it_scrolls() {
    item().Scroll();
}

#[test]
fn it_closes() {
    item().Close();
}

#[test]
fn it_moves() {
    item().Move();
}

#[test]
fn it_resizes() {
    item().Resize();
}

#[test]
#[ignore = "run it on a desktop of its own"]
fn it_says_so() {
    choose(&item());
}

/// The keyboard within this process, which is no input.
#[test]
fn it_sends_none() {
    unsafe { SetFocus(window()) };
    drop(window());
}
