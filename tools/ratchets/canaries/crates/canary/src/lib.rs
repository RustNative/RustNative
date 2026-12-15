// Ratchet canary: known-bad library code that `count.py --self-test` must
// count. Not a workspace member and never compiled. Each pattern appears in
// the library part below exactly as many times as `EXPECTED` in count.py
// says; the copies after `#[cfg(test)]`, in `tests.rs` and in `tests/` must
// not be counted.

#[allow(
    dead_code,
    clippy::needless_pass_by_value
)]
fn bare(value: Option<u8>) -> u8 {
    value.unwrap()
}

#[allow(
    dead_code,
    reason = "a reason on its own line still counts as one"
)]
#[expect(clippy::needless_pass_by_value, reason = "canary")]
fn reasoned(value: Option<u8>) -> u8 {
    let _ = std::fs::remove_file("x");
    if value.is_none() {
        panic!("canary");
    }
    // SAFETY: canary.
    unsafe { std::hint::unreachable_unchecked() }
}

fn checked(value: Result<u8, ()>) -> u8 {
    value.expect("canary")
}

#[cfg(test)]
mod tests {
    #[allow(dead_code)]
    fn hidden() {
        let _ = Some(1).unwrap();
        Some(1).expect("x");
        unsafe {}
        todo!()
    }
}
