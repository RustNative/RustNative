//! What `string_errors.py --self-test` must find: each line that ends with
//! the mark, and no other. Nothing compiles this.
//! pub fn in_a_comment() -> Result<(), String>;

mod aliases;
mod foreign;
mod held;
mod hidden;
mod stored;
#[cfg(test)]
mod tests;

pub fn plain() -> Result<(), String> { // counted
    let inside: Result<(), String> = Ok(());
    inside
}

pub fn full_path() -> core::result::Result<u8, std::string::String> { // counted
    Ok(1)
}

pub async fn borrowed() -> std::result::Result<(), &'static str> { // counted
    Ok(())
}

pub fn boxed() -> Result<(), Box<dyn std::error::Error + Send + Sync>> { // counted
    Ok(())
}

pub fn shared_text() -> Result<(), std::sync::Arc<str>> { // counted
    Ok(())
}

pub fn either_text() -> Result<(), std::borrow::Cow<'static, str>> { // counted
    Ok(())
}

pub const fn nothing() -> Result<(), ()> { // counted
    Ok(())
}

/// Its attribute and its text hold what ends a declaration: `};`.
#[allow(clippy::string_slice, reason = "a `;` and a `}`")]
pub fn over_lines<T, F>( // counted
    text: &str,
    work: F,
) -> Result<
    std::collections::HashMap<String, T>,
    String,
>
where
    F: Fn([u8; 4]) -> T,
{
    drop((text, work, ';', "pub fn in_text() -> Result<(), String> {"));
    Err(String::new())
}

pub fn given_to_a_callback(reply: impl FnOnce(Result<u8, String>)) { // counted
    reply(Ok(1));
}

pub fn from_a_future<F>(work: F) // counted
where
    F: Future<Output = Result<(), String>> + Send,
{
    drop(work);
}

pub struct Fields {
    pub shown: Result<u8, String>, // counted
    kept: Result<u8, String>,
}

pub enum Event {
    Read(Vec<u8>),
    Done(Result<u8, String>), // counted
}

enum Inner {
    Done(Result<u8, String>),
}

pub trait Hook {
    type Error;
    fn required(&self) -> Result<(), String>; // counted
    fn provided(&self) -> Result<(), String> { // counted
        Ok(())
    }
    fn typed(&self) -> Result<String, Self::Error>;
}

trait Private {
    fn required(&self) -> Result<(), String>;
}

impl Private for Fields {
    fn required(&self) -> Result<(), String> {
        fn helper() -> Result<(), String> {
            Ok(())
        }
        helper()
    }
}

impl TryFrom<u8> for Fields {
    type Error = &'static str; // counted

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Err("no")
    }
}

pub(crate) struct Stored(u8);

impl TryFrom<Stored> for Fields {
    type Error = String;

    fn try_from(stored: Stored) -> Result<Self, String> {
        Err(String::new())
    }
}

impl Fields {
    pub fn method(&self) -> Result<(), String> { // counted
        self.own()
    }

    fn own(&self) -> Result<(), String> {
        Ok(())
    }

    pub(crate) fn of_the_crate(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn typed(&self) -> Result<String, std::fmt::Error> {
        Ok(String::new())
    }

    pub fn text_is_the_value(&self) -> std::io::Result<String> {
        Ok(String::new())
    }

    #[cfg(test)]
    pub fn of_a_test(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn after_a_test(&self) -> Result<(), String> { // counted
        Ok(())
    }
}
