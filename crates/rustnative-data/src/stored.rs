//! Changing a value kept in a [`StateStore`] that others change too.

use rustnative_core::{ServiceError, StateChange, StateStore};

/// Changes the value under `key` in one step ([`StateStore::update`]):
/// `change` is given what is stored, decoded, and returns the bytes to store
/// in its place, or `None` to leave it.
///
/// Bytes that `decode` refuses are set aside, never written over (`L8-F7`), and
/// its reason, which quotes nothing stored, is logged; `change` is then given
/// `None`, as when nothing is stored.
///
/// # Errors
///
/// As [`StateStore::update`]; or `change`'s own, and nothing was changed.
pub(crate) fn change<T>(
    store: &dyn StateStore,
    key: &str,
    decode: impl Fn(&[u8]) -> Result<T, String>,
    mut change: impl FnMut(Option<T>) -> Result<Option<Vec<u8>>, ServiceError>,
) -> Result<(), ServiceError> {
    let mut why = String::new();
    // Twice: once to set aside what does not decode.
    for _ in 0..2 {
        let mut outcome = Some(Ok(()));
        store.update(key, &mut |stored| {
            let value = match stored.map(&decode).transpose() {
                Ok(value) => value,
                Err(error) => {
                    (outcome, why) = (None, error);
                    return StateChange::SetAside;
                }
            };
            match change(value) {
                Ok(Some(bytes)) => StateChange::Save(bytes),
                Ok(None) => StateChange::Keep,
                Err(error) => {
                    outcome = Some(Err(error));
                    StateChange::Keep
                }
            }
        })?;
        if let Some(outcome) = outcome {
            return outcome;
        }
        rustnative_core::log::error(&format!(
            "rustnative-data: what is stored under {key} does not decode, set aside: {why}"
        ));
    }
    Err(ServiceError::new(format!("what is stored under `{key}` does not decode: {why}")))
}
