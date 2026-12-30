//! What the proofs under `#[cfg(kani)]` use of Kani, without Kani: enough for
//! `gate.sh lint`'s `proofs` step to type-check them where it is not
//! installed. It proves nothing; the nightly `kani` job does.
#![allow(dead_code)]

extern crate kani_proof;
pub use kani_proof::proof;

pub trait Arbitrary {}
impl Arbitrary for u8 {}
impl Arbitrary for u32 {}
impl Arbitrary for i32 {}
impl<T: Arbitrary> Arbitrary for Option<T> {}

pub fn any<T: Arbitrary>() -> T {
    unimplemented!()
}

pub fn assume(_: bool) {}
