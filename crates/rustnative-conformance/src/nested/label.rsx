// A `.rsx` file in a directory, for `rsx_mod!(label in "nested")`.

use rustnative_core::Node;

/// The node this file writes.
pub fn view() -> Node {
    <Label key="nested" text="From a directory" />
}
