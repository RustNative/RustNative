//! What is lent to a host's closure stays in it (L6-F54): each case fails
//! to compile with the error its `.stderr` records, and with no other. The
//! `compile_fail` example of `LinuxPlatform::with_external` passes on any
//! error at all, a typing mistake in it included: a stable `rustdoc` does
//! not read the error's code.

#![cfg(target_os = "linux")]

#[test]
fn what_a_host_is_lent_cannot_leave_its_closure() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/*.rs");
}
