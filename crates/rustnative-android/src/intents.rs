//! What an intent brings the application: a deep link (`ACTION_VIEW` with
//! one of its URL schemes, Milestone 30), content shared to it
//! (`ACTION_SEND`, a share target, Milestone 57). Any application can send
//! one. A tap on one of the application's own surfaces does not come this
//! way but through `RnSurfaceActivity`, which only the application can
//! reach (L6-F57).

use rustnative_core::SharedContent;
use rustnative_core::capability::SurfaceKind;

/// What an intent brought.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Incoming {
    DeepLink(String),
    Share(SharedContent),
    Nothing,
}

/// The surface a tap came from, as `RnSurfaceActivity` names it.
pub(crate) fn surface_kind(name: &str) -> SurfaceKind {
    match name {
        "widget" => SurfaceKind::Widget,
        "tile" => SurfaceKind::Tile,
        "ongoing" => SurfaceKind::LiveActivity,
        "shortcut" => SurfaceKind::JumpList,
        "extension" => SurfaceKind::Extension,
        // A notification belongs to the tray in the portable model.
        _ => SurfaceKind::TrayExtra,
    }
}

/// What `RnIntents.describe` said.
pub(crate) fn from_description(parts: &[String]) -> Incoming {
    match parts.first().map(String::as_str) {
        Some("view") => {
            parts.get(1).map_or(Incoming::Nothing, |url| Incoming::DeepLink(url.clone()))
        }
        Some("send") => {
            let text = parts.get(1).filter(|text| !text.is_empty()).cloned();
            let subject = parts.get(2).filter(|subject| !subject.is_empty()).cloned();
            let items = parts
                .get(3..)
                .unwrap_or_default()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| rustnative_core::SharedItem {
                    uri: pair[0].clone(),
                    mime_type: pair[1].clone(),
                })
                .collect();
            Incoming::Share(SharedContent { text, subject, items })
        }
        _ => Incoming::Nothing,
    }
}

/// What a drop carries, from the JSON object `RnDocuments.dropped` writes.
/// A document is carried as the drop's file (Android hands content URIs,
/// not paths). Text is only ever text, whatever it holds (L6-F36).
pub(crate) fn drop_data(described: &str) -> rustnative_core::DragData {
    let dropped: serde_json::Value = serde_json::from_str(described).unwrap_or_default();
    let files: Vec<std::path::PathBuf> = dropped["documents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(std::path::PathBuf::from)
        .collect();
    let data = rustnative_core::DragData::new().with_files(files);
    match dropped["text"].as_str().filter(|text| !text.is_empty()) {
        Some(text) => data.with_text(text),
        None => data,
    }
}

/// Reads `intent`. Any application can send one, with whatever extras it
/// likes: one that cannot be read brings nothing, and is no error of this
/// application's, which would end it.
#[cfg(target_os = "android")]
pub(crate) fn read(intent: &crate::jni_host::JavaRef) -> Incoming {
    use crate::jni_host::{Arg, Class, call_static};
    let described = call_static(
        Class::Intents,
        "describe",
        "(Landroid/content/Intent;)[Ljava/lang/String;",
        &[Arg::Obj(intent)],
    );
    match described {
        Ok(parts) => from_description(&parts.strings()),
        Err(error) => {
            rustnative_core::log::error(&format!("an intent could not be read: {error}"));
            Incoming::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F36: text and URIs were joined by U+0001, so dropped text that
    // held one arrived as a file of the receiving application's own.
    #[test]
    fn dropped_text_never_becomes_a_dropped_file() {
        let text = "a\u{1}/data/data/dev.app/files/secret";
        let described = serde_json::json!({ "text": text, "documents": ["content://a/1"] });
        let data = drop_data(&described.to_string());
        assert_eq!(data.text(), Some(text));
        assert_eq!(data.files(), [std::path::PathBuf::from("content://a/1")]);
        assert_eq!(drop_data(""), rustnative_core::DragData::new());
        assert!(drop_data(text).files().is_empty(), "what is not the object carries nothing");
    }

    #[test]
    fn descriptions_become_what_the_application_hears() {
        let parts =
            |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            from_description(&parts(&["view", "notes://open/42"])),
            Incoming::DeepLink("notes://open/42".into())
        );
        let Incoming::Share(share) =
            from_description(&parts(&["send", "hello", "", "content://a/1", "image/png"]))
        else {
            panic!("a share")
        };
        assert_eq!(share.text.as_deref(), Some("hello"));
        assert_eq!(share.subject, None);
        assert_eq!(share.items.len(), 1);
        assert_eq!(share.items[0].mime_type, "image/png");
        // L6-F57: an intent never brings a surface's action.
        assert_eq!(from_description(&parts(&["surface", "widget", "refresh"])), Incoming::Nothing);
        assert_eq!(from_description(&parts(&[""])), Incoming::Nothing);
    }
}
