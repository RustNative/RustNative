//! Rebuilds the crate when a migration is added: `query!` checks against
//! them, and a macro cannot watch a directory itself.

fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
