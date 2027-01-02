//! The system's panels for opening, saving, and choosing a folder.
//!
//! A panel is a sheet of the window that asks for it, and a window of its own
//! where none does. It is taken back if the caller stops waiting.
//!
//! What a panel lets a person choose is a set of types, not a list of named
//! groups: an open panel takes what any group of the request takes, and a
//! save panel offers the same as formats, in the system's words for them,
//! from macOS 15 on.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel, NSSavePanel};
use objc2_foundation::{NSArray, NSObjectProtocol as _, NSString};
use rustnative_apple::services::{Reply, ask_main};
use rustnative_core::{FileDialogKind, FileDialogRequest, FileDialogService, ServiceError};

/// Native file dialogs.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosFileDialogs;

thread_local! {
    /// The panels that are open, each by its number.
    static OPEN: RefCell<Vec<(u64, Retained<NSSavePanel>)>> = const { RefCell::new(Vec::new()) };
}

/// Takes a panel back when nobody waits for it any more.
struct Waiting(u64);

impl Drop for Waiting {
    fn drop(&mut self) {
        let number = self.0;
        DispatchQueue::main().exec_async(move || {
            // Answered, as it mostly is, it is not among them.
            let open = OPEN.with_borrow(|open| {
                open.iter().find(|(its, _)| *its == number).map(|(_, panel)| panel.clone())
            });
            if let Some(panel) = open {
                // SAFETY: the action takes its sender, which may be nobody.
                unsafe { panel.cancel(None) };
            }
        });
    }
}

/// The types that files with the extensions of `groups` have. None: any.
fn types(groups: &[(String, Vec<String>)]) -> Vec<Retained<NSObject>> {
    // (The framework is loaded with `AppKit`.)
    let Some(class) = AnyClass::get(c"UTType") else { return Vec::new() };
    let mut types: Vec<Retained<NSObject>> = Vec::new();
    for extension in groups.iter().flat_map(|(_, extensions)| extensions) {
        let extension = extension.trim_start_matches('*').trim_start_matches('.');
        // A group that takes everything, as "All files" does.
        if extension.is_empty() {
            return Vec::new();
        }
        // The system knows a file by what is after its last dot.
        let last = extension.rsplit('.').next().unwrap_or(extension);
        // SAFETY: the method takes a string and returns a type, or nothing.
        let of: Option<Retained<NSObject>> =
            unsafe { msg_send![class, typeWithFilenameExtension: &*NSString::from_str(last)] };
        types.extend(of.filter(|of| !types.contains(of)));
    }
    types
}

/// The panel that `request` describes.
fn panel(request: &FileDialogRequest, main: MainThreadMarker) -> Retained<NSSavePanel> {
    let panel = if request.kind == FileDialogKind::SaveFile {
        let panel = NSSavePanel::savePanel(main);
        panel.setCanCreateDirectories(true);
        panel
    } else {
        let folder = request.kind == FileDialogKind::PickFolder;
        let panel = NSOpenPanel::openPanel(main);
        panel.setCanChooseDirectories(folder);
        panel.setCanChooseFiles(!folder);
        panel.setCanCreateDirectories(folder);
        panel.setAllowsMultipleSelection(false);
        Retained::into_super(panel)
    };
    if let Some(title) = &request.title {
        // A panel shows its title nowhere, and this above the files.
        panel.setMessage(Some(&NSString::from_str(title)));
    }
    let types = types(&request.filters);
    if !types.is_empty() && request.kind != FileDialogKind::PickFolder {
        let several = types.len() > 1;
        let types = NSArray::from_retained_slice(&types);
        // SAFETY: an array of types.
        let () = unsafe { msg_send![&panel, setAllowedContentTypes: &*types] };
        if request.kind == FileDialogKind::SaveFile
            && several
            && panel.respondsToSelector(sel!(setShowsContentTypes:))
        {
            panel.setShowsContentTypes(true);
        }
    }
    panel
}

/// What the person chose in `panel`.
fn chosen(response: NSModalResponse, panel: &NSSavePanel) -> Result<Option<String>, ServiceError> {
    if response != NSModalResponseOK {
        return Ok(None);
    }
    let path = panel.URL().and_then(|url| url.path());
    path.map(|path| Some(path.to_string()))
        .ok_or_else(|| ServiceError::new("the chosen file has no path on this computer"))
}

fn show(
    number: u64,
    request: &FileDialogRequest,
    main: MainThreadMarker,
    reply: Reply<Option<String>>,
) {
    let panel = panel(request, main);
    OPEN.with_borrow_mut(|open| open.push((number, panel.clone())));
    let reply = RefCell::new(Some(reply));
    let done = RcBlock::new(move |response: NSModalResponse| {
        let panel = OPEN.with_borrow_mut(|open| {
            let at = open.iter().position(|(its, _)| *its == number)?;
            Some(open.swap_remove(at).1)
        });
        if let (Some(panel), Some(reply)) = (panel, reply.take()) {
            // Refused only when nobody waits any more.
            drop(reply.send(chosen(response, &panel)));
        }
    });
    match request.owner.and_then(crate::appkit::window_of) {
        Some(owner) => panel.beginSheetModalForWindow_completionHandler(&owner, &done),
        None => panel.beginWithCompletionHandler(&done),
    }
}

#[async_trait::async_trait]
impl FileDialogService for MacosFileDialogs {
    async fn show(&self, request: FileDialogRequest) -> Result<Option<String>, ServiceError> {
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting(number);
        ask_main(move |main, reply| show(number, &request, main, reply)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appkit::testing;

    fn request(kind: FileDialogKind, groups: &[(&str, &[&str])]) -> FileDialogRequest {
        FileDialogRequest {
            kind,
            title: Some("Choose".to_owned()),
            filters: groups
                .iter()
                .map(|(label, extensions)| {
                    (
                        (*label).to_owned(),
                        extensions.iter().map(|extension| (*extension).to_owned()).collect(),
                    )
                })
                .collect(),
            owner: None,
        }
    }

    fn allowed(panel: &NSSavePanel) -> Vec<String> {
        // SAFETY: an array of types, each with a name.
        unsafe {
            let types: Retained<NSArray<NSObject>> = msg_send![panel, allowedContentTypes];
            types
                .iter()
                .map(|of| {
                    let name: Retained<NSString> = msg_send![&of, identifier];
                    name.to_string()
                })
                .collect()
        }
    }

    // The panels are made and looked at, and never shown.
    #[test]
    fn a_panel_offers_what_the_request_says() {
        testing::on_main(|main| {
            let images: (&str, &[&str]) = ("Images", &["*.png", ".jpg", "jpeg"]);
            let open = panel(&request(FileDialogKind::OpenFile, &[images]), main);
            assert_eq!(open.message().to_string(), "Choose");
            assert_eq!(allowed(&open), ["public.png", "public.jpeg"]);
            let open = open.downcast::<NSOpenPanel>().expect("a panel that opens");
            assert!(open.canChooseFiles() && !open.canChooseDirectories());
            assert!(!open.allowsMultipleSelection());

            let all = panel(&request(FileDialogKind::OpenFile, &[images, ("All", &["*"])]), main);
            assert!(allowed(&all).is_empty(), "everything");

            let save = panel(&request(FileDialogKind::SaveFile, &[("Text", &["txt"])]), main);
            assert!(save.downcast_ref::<NSOpenPanel>().is_none() && save.canCreateDirectories());
            assert_eq!(allowed(&save), ["public.plain-text"]);

            let folder = panel(&request(FileDialogKind::PickFolder, &[images]), main);
            assert_eq!(allowed(&folder), [""; 0]);
            let folder = folder.downcast::<NSOpenPanel>().expect("a panel that opens");
            assert!(folder.canChooseDirectories() && !folder.canChooseFiles());
        });
    }

    #[test]
    fn a_cancelled_panel_chose_nothing_and_an_extension_of_two_parts_is_its_last() {
        testing::on_main(|main| {
            let save = panel(&request(FileDialogKind::SaveFile, &[]), main);
            assert_eq!(chosen(objc2_app_kit::NSModalResponseCancel, &save), Ok(None));
            let of = |extension: &str| types(&[(String::new(), vec![extension.to_owned()])]);
            assert_eq!(of("tar.gz"), of("gz"));
            assert_eq!(of("gz").len(), 1);
        });
    }
}
