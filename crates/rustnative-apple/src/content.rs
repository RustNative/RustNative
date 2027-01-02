//! The system's own content as leaves of the tree (`PLAN.md` Milestone 48,
//! `C28`): what of [`HostContent`] is the same on every Apple system.
//!
//! | Host content | Made with |
//! |---|---|
//! | Web | `WKWebView` ([`Page`]) |
//! | Media | `AVPlayer` ([`Player`]), in the view each system has for it |
//! | Camera | `AVCaptureSession` ([`Camera`]), once the person lets the application use it |
//!
//! A page, and every page it goes on to, is on the web: a link, a redirect,
//! or a script is held to what the application's own address is. Media is a
//! file or on the web.
//!
//! The frameworks are loaded with the first content that needs them.

use std::cell::Cell;
use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::DynBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSArray, NSRect, NSString, NSURL, NSURLRequest, ns_string};
use rustnative_core::services::UrlPolicy;
use rustnative_core::{HostContent, Permission, PermissionService as _, PermissionState, Size};

use crate::foreign::NoView;
use crate::framework;
use crate::services::{ApplePermissions, detach};

/// The natural size of `content`, where layout does not fix one.
#[must_use]
pub const fn preferred_size(content: &HostContent) -> Size {
    match content {
        HostContent::Web { .. } => Size::new(640, 480),
        HostContent::Media { .. } => Size::new(480, 320),
        HostContent::Camera { .. } => Size::new(320, 240),
    }
}

/// Whether `url` is at a host of the web.
fn is_web(url: &NSURL) -> bool {
    let scheme = url.scheme().map(|scheme| scheme.to_string());
    let web = |scheme: String| ["http", "https"].iter().any(|it| scheme.eq_ignore_ascii_case(it));
    scheme.is_some_and(web) && url.host().is_some_and(|host| !host.is_empty())
}

/// `address`, which the application gives, as one of the web.
fn web_url(address: &str) -> Option<Retained<NSURL>> {
    // The policy is for what a program of the system reads, where a quote may
    // end an address. To a web server this one is the same as its escape.
    let address = address.replace('\'', "%27");
    UrlPolicy::standard().check(&address).ok()?;
    NSURL::URLWithString(&NSString::from_str(&address)).filter(|url| is_web(url))
}

fn class(framework: &str, name: &CStr) -> Result<&'static AnyClass, NoView> {
    framework::class(framework, name)
        .ok_or(NoView::because("this system has nothing to show it with"))
}

/// Where the media `source` is: a path, or a `file`, `http`, or `https` URL.
fn media_url(source: &str) -> Result<Retained<NSURL>, NoView> {
    const REFUSED: NoView =
        NoView::because("a media source is a path, or a file, http, or https URL");
    // In a path, a `:` may come after a `/`.
    let scheme = source.split_once(':').map(|(scheme, _)| scheme).filter(|it| !it.contains('/'));
    let words = NSString::from_str(source);
    match scheme {
        None if source.is_empty() => Err(REFUSED),
        None => Ok(NSURL::fileURLWithPath(&words)),
        Some(scheme) if scheme.eq_ignore_ascii_case("file") => {
            NSURL::URLWithString(&words).ok_or(REFUSED)
        }
        Some(_) => web_url(source).ok_or(REFUSED),
    }
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativePageGuard"]
    #[derive(Debug)]
    /// Asked before a page goes anywhere.
    struct Guard;

    impl Guard {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(&self, view: &AnyObject, action: &AnyObject, decision: &DynBlock<dyn Fn(isize)>) {
            // SAFETY: an action has a request, the frame that asked, and the
            // one it is for, which is none for a new window; each method takes
            // nothing.
            let (request, asked, main) = unsafe {
                let request: Retained<NSURLRequest> = msg_send![action, request];
                let source: Option<Retained<AnyObject>> = msg_send![action, sourceFrame];
                let asked: Option<bool> = source.map(|frame| msg_send![&frame, isMainFrame]);
                let frame: Option<Retained<AnyObject>> = msg_send![action, targetFrame];
                let main: Option<bool> = frame.map(|frame| msg_send![&frame, isMainFrame]);
                (request, asked, main)
            };
            let goes = request.URL().is_some_and(|url| is_web(&url));
            if main.is_none() && goes && asked == Some(true) {
                // There is no other window: it opens here. (A frame, which may
                // be another's, does not get to replace what it is in.)
                // SAFETY: a view of WebKit's, and a request.
                let _: Option<Retained<AnyObject>> =
                    unsafe { msg_send![view, loadRequest: &*request] };
            }
            // What is within a page may be made by it (`about:srcdoc`).
            decision.call((isize::from(main.is_some_and(|main| goes || !main)),));
        }
    }
);

/// A web page, in a view of its own.
#[derive(Debug)]
pub struct Page {
    view: Retained<AnyObject>,
    /// The view does not keep it.
    _guard: Retained<Guard>,
}

impl Page {
    /// Opens `address`. What pages store is kept for the next run if `kept`.
    ///
    /// # Errors
    ///
    /// It is no address of the web.
    pub fn open(address: &str, kept: bool, main: MainThreadMarker) -> Result<Self, NoView> {
        const REFUSED: NoView = NoView::because("a page is at an http or https URL");
        let url = web_url(address).ok_or(REFUSED)?;
        let web_view = class("WebKit", c"WKWebView")?;
        let configuration = class("WebKit", c"WKWebViewConfiguration")?;
        let store = class("WebKit", c"WKWebsiteDataStore")?;
        // SAFETY: the superclass's own initializer.
        let guard: Retained<Guard> =
            unsafe { msg_send![super(Guard::alloc(main).set_ivars(())), init] };
        // SAFETY: this is the main thread; each object is made by its own
        // initializer and given what it asks for; the delegate has the method
        // that is asked of one, and lives as long as the view.
        let view = unsafe {
            let configuration: Retained<AnyObject> = msg_send![configuration, new];
            if !kept {
                let store: Retained<AnyObject> = msg_send![store, nonPersistentDataStore];
                let () = msg_send![&configuration, setWebsiteDataStore: &*store];
            }
            let view: Allocated<AnyObject> = msg_send![web_view, alloc];
            let view: Retained<AnyObject> =
                msg_send![view, initWithFrame: NSRect::ZERO, configuration: &*configuration];
            let () = msg_send![&view, setNavigationDelegate: &*guard];
            let request = NSURLRequest::requestWithURL(&url);
            let _: Option<Retained<AnyObject>> = msg_send![&view, loadRequest: &*request];
            view
        };
        Ok(Self { view, _guard: guard })
    }

    /// The view it is in.
    #[must_use]
    pub const fn view(&self) -> &Retained<AnyObject> {
        &self.view
    }
}

/// What plays audio or video, which stops as this is dropped.
#[derive(Debug)]
pub struct Player(Retained<AnyObject>);

impl Player {
    /// A player of `source`, which waits for the person to start it.
    ///
    /// # Errors
    ///
    /// It may not play such a source.
    pub fn open(source: &str, _main: MainThreadMarker) -> Result<Self, NoView> {
        let url = media_url(source)?;
        let player = class("AVFoundation", c"AVPlayer")?;
        // SAFETY: a URL, on the main thread.
        Ok(Self(unsafe { msg_send![player, playerWithURL: &*url] }))
    }

    /// The system's own player.
    #[must_use]
    pub const fn player(&self) -> &Retained<AnyObject> {
        &self.0
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // A view that goes away slowly would play on.
        // SAFETY: the method takes nothing.
        unsafe { msg_send![&self.0, pause] }
    }
}

/// A session, which its own queue starts and stops: both take their time.
#[derive(Debug, Clone)]
struct Session(Retained<AnyObject>);

// SAFETY: a session may be used from any thread, one at a time, as Apple's
// guide says to do on a queue of one's own.
unsafe impl Send for Session {}

impl Session {
    /// Takes camera `device`, by the order the system lists them in: 0 is the
    /// one the person prefers. It is off still.
    fn take(&self, device: u32) -> Result<(), NoView> {
        let devices = class("AVFoundation", c"AVCaptureDevice")?;
        let inputs = class("AVFoundation", c"AVCaptureDeviceInput")?;
        let video = ns_string!("vide");
        // SAFETY: the methods take a media type, a device, an input, or
        // nothing, and the person lets the application use the camera. An
        // input is only added where there is room for it.
        unsafe {
            let first: Option<Retained<AnyObject>> =
                msg_send![devices, defaultDeviceWithMediaType: video];
            let chosen = if device == 0 {
                first
            } else {
                let all: Retained<NSArray<AnyObject>> =
                    msg_send![devices, devicesWithMediaType: video];
                let is_first = |it: &AnyObject| -> bool {
                    first.as_ref().is_some_and(|first| msg_send![it, isEqual: &**first])
                };
                let mut others = all.iter().filter(|it| !is_first(it));
                others.nth(usize::try_from(device).unwrap_or(usize::MAX) - 1)
            };
            let chosen = chosen.ok_or(NoView::because("there is no such camera"))?;
            let input: Option<Retained<AnyObject>> = msg_send![
                inputs,
                deviceInputWithDevice: &*chosen,
                error: std::ptr::null_mut::<*mut AnyObject>()
            ];
            let input = input.ok_or(NoView::because("the camera is not to be had"))?;
            let () = msg_send![&self.0, beginConfiguration];
            let fits: bool = msg_send![&self.0, canAddInput: &*input];
            if fits {
                let () = msg_send![&self.0, addInput: &*input];
            }
            let () = msg_send![&self.0, commitConfiguration];
        }
        Ok(())
    }

    /// Turns the camera that it has on or off.
    fn run(&self, on: bool) {
        // SAFETY: the methods take nothing.
        unsafe {
            if !on {
                let () = msg_send![&self.0, stopRunning];
            } else if self.has_camera() {
                let () = msg_send![&self.0, startRunning];
            }
        }
    }

    fn has_camera(&self) -> bool {
        // SAFETY: a session's inputs are an array.
        let inputs: Retained<NSArray<AnyObject>> = unsafe { msg_send![&self.0, inputs] };
        !inputs.is_empty()
    }

    fn is_running(&self) -> bool {
        // SAFETY: as above.
        unsafe { msg_send![&self.0, isRunning] }
    }
}

/// The live picture of a camera, until this is dropped.
#[derive(Debug)]
pub struct Camera {
    session: Session,
    layer: Retained<AnyObject>,
    queue: DispatchRetained<DispatchQueue>,
    /// Whether it is still to be shown, and seen now.
    wanted: Arc<AtomicBool>,
    seen: Arc<AtomicBool>,
    started: Cell<bool>,
}

impl Camera {
    /// One that shows nothing yet.
    ///
    /// # Errors
    ///
    /// This system has no cameras at all.
    pub fn new(_main: MainThreadMarker) -> Result<Self, NoView> {
        let session = class("AVFoundation", c"AVCaptureSession")?;
        let preview = class("AVFoundation", c"AVCaptureVideoPreviewLayer")?;
        // SAFETY: a session of its own, which the layer keeps.
        let (session, layer) = unsafe {
            let session: Retained<AnyObject> = msg_send![session, new];
            let layer: Retained<AnyObject> = msg_send![preview, layerWithSession: &*session];
            (session, layer)
        };
        Ok(Self {
            session: Session(session),
            layer,
            queue: DispatchQueue::new("dev.rustnative.camera", None),
            wanted: Arc::new(AtomicBool::new(true)),
            seen: Arc::new(AtomicBool::new(true)),
            started: Cell::new(false),
        })
    }

    /// The `AVCaptureVideoPreviewLayer` that the picture is in.
    #[must_use]
    pub const fn layer(&self) -> &Retained<AnyObject> {
        &self.layer
    }

    /// Shows camera `device` (0 is the one the person prefers) as soon as the
    /// person lets the application use it, and asks them if they have not
    /// said yet.
    pub fn start(&self, device: u32) {
        if self.started.replace(true) {
            return;
        }
        let (session, queue) = (self.session.clone(), Queue(self.queue.clone()));
        let (wanted, seen) = (Arc::clone(&self.wanted), Arc::clone(&self.seen));
        detach(async move {
            let may = ApplePermissions::new(|_| false).request(Permission::Camera).await;
            let refused = match may {
                Ok(PermissionState::Granted) => None,
                Ok(_) => Some("the person does not let the application use it".to_owned()),
                Err(error) => Some(error.to_string()),
            };
            if let Some(why) = refused {
                return rustnative_core::log::error(&format!("no camera is shown: {why}"));
            }
            queue.0.exec_async(move || {
                if !wanted.load(Ordering::Acquire) {
                    return;
                }
                match session.take(device) {
                    Ok(()) => session.run(seen.load(Ordering::Acquire)),
                    Err(why) => {
                        rustnative_core::log::error(&format!("no camera is shown: {why}"));
                    }
                }
            });
        });
    }

    /// Takes note whether anybody can see the picture: the camera, and its
    /// light, is on only while somebody can.
    pub fn set_seen(&self, seen: bool) {
        if self.seen.swap(seen, Ordering::AcqRel) != seen {
            let (session, latest) = (self.session.clone(), Arc::clone(&self.seen));
            self.queue.exec_async(move || session.run(latest.load(Ordering::Acquire)));
        }
    }

    /// Whether somebody can see it, as far as it was told.
    #[must_use]
    pub fn is_seen(&self) -> bool {
        self.seen.load(Ordering::Acquire)
    }

    /// Whether the camera is on.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.session.is_running()
    }
}

/// A queue, which every thread may give work to.
struct Queue(DispatchRetained<DispatchQueue>);

impl Drop for Camera {
    fn drop(&mut self) {
        self.wanted.store(false, Ordering::Release);
        let session = self.session.clone();
        self.queue.exec_async(move || session.run(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F44: what a page or a player is given must not reach the rest of
    // the system.
    #[test]
    fn a_page_is_on_the_web_and_media_is_a_file_or_there() {
        for (source, page, media) in [
            ("https://example.com/a?b=c", true, true),
            ("HTTP://example.com/", true, true),
            ("/Users/someone/clip.mp4", false, true),
            ("clips/a:b.mp4", false, true),
            ("file:///Users/someone/clip.mp4", false, true),
            ("", false, false),
            ("https://example.com/wiki/Hobson's_choice", true, true),
            ("https://", false, false),
            ("https://example.com/a b", false, false),
            ("javascript:alert(1)", false, false),
            ("data:text/html,x", false, false),
            ("about:blank", false, false),
            ("smb://host/share", false, false),
            ("mailto:a@example.com", false, false),
        ] {
            assert_eq!(web_url(source).is_some(), page, "{source}");
            assert_eq!(media_url(source).is_ok(), media, "{source}");
        }
    }
}
