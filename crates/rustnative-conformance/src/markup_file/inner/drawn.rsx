use rustnative_core::Node;

/// What it draws.
#[must_use]
pub fn view() -> Node {
    <Label key="drawn" text={super::below::FOLDER} />
}
