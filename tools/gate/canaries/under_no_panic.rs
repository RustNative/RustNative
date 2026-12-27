// Planted for `under_no_panic` in tools/gate/gate.sh: the attribute in the
// three ways it can be written.
#[cfg_attr(never_panics, no_panic::no_panic)]
fn conditional() {}

#[no_panic::no_panic]
#[inline]
fn bare() {}

use no_panic::no_panic;
#[no_panic]
pub(crate) fn imported() {}
