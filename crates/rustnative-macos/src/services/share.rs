//! The system's list of what a text or a link can be shared through.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSSharingService, NSSharingServicePicker, NSSharingServicePickerDelegate, NSView,
};
use objc2_foundation::{NSArray, NSRectEdge, NSString, NSURL};
use rustnative_apple::run_loop::defer;
use rustnative_apple::services::on_main;
use rustnative_core::services::{ShareRequest, ShareService};
use rustnative_core::{ServiceError, WindowId};

/// The share menu.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosShare;

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeShare"]
    #[ivars = Option<String>]
    #[derive(Debug)]
    /// Gives the chosen way of sharing the request's subject.
    struct Chooser;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Chooser {}

    // SAFETY: the method has the signature that the protocol gives it.
    unsafe impl NSSharingServicePickerDelegate for Chooser {
        #[unsafe(method(sharingServicePicker:didChooseSharingService:))]
        fn chosen(&self, _picker: &NSSharingServicePicker, service: Option<&NSSharingService>) {
            if let (Some(subject), Some(service)) = (self.ivars(), service) {
                service.setSubject(Some(&NSString::from_str(subject)));
            }
        }
    }
);

/// What is shown of a request, and what hears of it.
#[derive(Debug)]
struct Shown {
    picker: Retained<NSSharingServicePicker>,
    /// The picker does not keep it.
    _chooser: Retained<Chooser>,
}

thread_local! {
    /// The last one shown, which the system keeps no reference to.
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

/// The things that `request` shares.
fn items(request: &ShareRequest) -> Result<Retained<NSArray>, ServiceError> {
    let mut items: Vec<Retained<NSObject>> = Vec::new();
    if !request.text.is_empty() {
        items.push(Retained::into_super(NSString::from_str(&request.text)));
    }
    if let Some(url) = &request.url {
        let url = NSURL::URLWithString(&NSString::from_str(url))
            .ok_or_else(|| ServiceError::new("the system does not take this link"))?;
        items.push(Retained::into_super(url));
    }
    if items.is_empty() {
        return Err(ServiceError::new("there is nothing to share"));
    }
    let items: Vec<_> = items.into_iter().map(Retained::into_super).collect();
    Ok(NSArray::from_retained_slice(&items))
}

impl Shown {
    fn of(request: &ShareRequest, main: MainThreadMarker) -> Result<Self, ServiceError> {
        let items = items(request)?;
        let chooser = Chooser::alloc(main).set_ivars(request.subject.clone());
        // SAFETY: the superclass's own initializer.
        let chooser: Retained<Chooser> = unsafe { msg_send![super(chooser), init] };
        // SAFETY: a string, a link, or both, which are what can be shared.
        let picker = unsafe {
            NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &items)
        };
        picker.setDelegate(Some(ProtocolObject::from_ref(&*chooser)));
        Ok(Self { picker, _chooser: chooser })
    }

    /// Opens the menu below `beside`.
    fn open(self, beside: &NSView) {
        let picker = self.picker.clone();
        SHOWN.replace(Some(self));
        // A test's would be on the person's screen.
        if !cfg!(test) {
            picker.showRelativeToRect_ofView_preferredEdge(
                beside.bounds(),
                beside,
                NSRectEdge::MinY,
            );
        }
    }
}

/// What the menu opens beside: the node that `request` names, or else the
/// window.
fn beside(request: &ShareRequest) -> Option<Retained<NSView>> {
    let window = request.owner.unwrap_or(WindowId::PRIMARY);
    request
        .anchor
        .and_then(|node| crate::appkit::view_of(window, node))
        .or_else(|| crate::appkit::window_of(window)?.contentView())
}

#[async_trait::async_trait]
impl ShareService for MacosShare {
    async fn share(&self, request: ShareRequest) -> Result<(), ServiceError> {
        on_main(move |main| {
            let shown = Shown::of(&request, main)?;
            let beside = beside(&request)
                .ok_or_else(|| ServiceError::new("no window is open to share from"))?;
            // The menu has a loop of its own, and while that runs in here no
            // other service would be served.
            defer(main, move || shown.open(&beside));
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::NSImage;

    use super::*;
    use crate::appkit::testing;

    // The menu itself is never shown: it would be on the person's screen.
    #[test]
    fn a_text_and_its_link_are_shared_with_the_subject() {
        testing::on_main(|main| {
            let request = ShareRequest::text("a text").subject("About").url("https://example.com/");
            assert_eq!(items(&request).expect("two things").count(), 2);
            let only = ShareRequest { url: request.url.clone(), ..ShareRequest::default() };
            assert_eq!(items(&only).expect("one thing").count(), 1);
            items(&ShareRequest::default()).expect_err("nothing");

            let shown = Shown::of(&request, main).expect("a menu");
            let service = NSSharingService::initWithTitle_image_alternateImage_handler(
                NSSharingService::alloc(),
                &NSString::from_str("a service"),
                &NSImage::new(),
                None,
                &block2::RcBlock::new(|| {}),
            );
            let delegate = shown.picker.delegate().expect("it has one");
            delegate.sharingServicePicker_didChooseSharingService(&shown.picker, Some(&service));
            assert_eq!(service.subject().map(|it| it.to_string()).as_deref(), Some("About"));
            delegate.sharingServicePicker_didChooseSharingService(&shown.picker, None);
        });
    }

    #[test]
    fn without_a_window_nothing_is_shared() {
        let shared = testing::serving(|| {
            rustnative_conformance::services::block_on(MacosShare.share(ShareRequest::text("x")))
        });
        let error = shared.expect_err("no window");
        assert!(error.to_string().contains("window"), "{error}");
    }
}
