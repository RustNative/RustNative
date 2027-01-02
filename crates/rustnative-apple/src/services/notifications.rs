//! Notifications through the system's notification center, which every
//! application in a bundle has. A program that is in none (a development
//! build started from a terminal) has no name to show them under, and every
//! call says so.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString, NSUUID};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier,
    UNNotificationDismissActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSettings, UNNotificationSound,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use rustnative_core::surfaces::{NOTIFICATION, TrayMenuItem};
use rustnative_core::{PermissionState, ServiceError};
use tokio::sync::oneshot;

/// A notification to show.
#[derive(Debug, Clone, Default)]
pub struct Notice {
    /// Its title.
    pub title: String,
    /// Its text.
    pub body: String,
    /// Its buttons.
    pub actions: Vec<TrayMenuItem>,
    /// What it is grouped with.
    pub category: String,
    /// Whether what is chosen of it is told to who [`listen`]s.
    pub answers: bool,
}

/// How the name of a notification starts whose choices are told.
const ANSWERS: &str = "answers:";

/// Whether this process has the bundle that the notification center asks for.
/// It throws where there is none.
fn bundled() -> bool {
    let bundle = NSBundle::mainBundle();
    let path = std::path::PathBuf::from(bundle.bundlePath().to_string());
    bundle.bundleIdentifier().is_some() && path.extension().is_some_and(|it| it == "app")
}

fn center() -> Result<Retained<UNUserNotificationCenter>, ServiceError> {
    if !bundled() {
        return Err(ServiceError::unavailable(
            "only an application in a bundle has notifications: start the packaged application",
        ));
    }
    Ok(UNUserNotificationCenter::currentNotificationCenter())
}

/// What the person lets this application do.
///
/// # Errors
///
/// The process has no bundle, or the system did not answer.
pub async fn state() -> Result<PermissionState, ServiceError> {
    asked()?.await.map_err(|_| silent())
}

/// [`state`], for a caller that cannot await. It waits two seconds at most.
///
/// # Errors
///
/// As [`state`].
pub fn state_now() -> Result<PermissionState, ServiceError> {
    let mut answer = asked()?;
    // The system answers on a thread of its own.
    for _ in 0..200 {
        match answer.try_recv() {
            Ok(state) => return Ok(state),
            Err(oneshot::error::TryRecvError::Closed) => return Err(silent()),
            Err(oneshot::error::TryRecvError::Empty) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    Err(silent())
}

fn silent() -> ServiceError {
    ServiceError::new("the notification center did not answer")
}

fn asked() -> Result<oneshot::Receiver<PermissionState>, ServiceError> {
    let (reply, answer) = oneshot::channel();
    let heard = once(reply, |settings: std::ptr::NonNull<UNNotificationSettings>| {
        // SAFETY: the settings that the center hands over, for this call.
        told(unsafe { settings.as_ref() }.authorizationStatus())
    });
    center()?.getNotificationSettingsWithCompletionHandler(&heard);
    Ok(answer)
}

/// A block that sends what `read` makes of its first argument, once.
fn once<A, R: 'static>(
    reply: oneshot::Sender<R>,
    read: impl Fn(A) -> R + 'static,
) -> RcBlock<dyn Fn(A)>
where
    A: objc2::encode::EncodeArgument + 'static,
{
    let reply = Mutex::new(Some(reply));
    RcBlock::new(move |argument: A| {
        let reply = reply.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(reply) = reply {
            // Refused only when nobody waits any more.
            drop(reply.send(read(argument)));
        }
    })
}

fn told(status: UNAuthorizationStatus) -> PermissionState {
    match status {
        UNAuthorizationStatus::NotDetermined => PermissionState::NotAsked,
        // The system asks once.
        UNAuthorizationStatus::Denied => PermissionState::PermanentlyDenied,
        UNAuthorizationStatus::Authorized => PermissionState::Granted,
        // Shown without a sound, or for a while.
        _ => PermissionState::Limited,
    }
}

/// Asks the person, unless they have answered before.
///
/// # Errors
///
/// As [`state`], or the system could not ask.
pub async fn request() -> Result<PermissionState, ServiceError> {
    let error = put()?.await.map_err(|_| silent())?;
    // A person who said no is an error to the system, and an answer here.
    match (state().await?, error) {
        (PermissionState::NotAsked, Some(error)) => Err(ServiceError::new(format!(
            "the person could not be asked for notifications: {error}"
        ))),
        (state, _) => Ok(state),
    }
}

/// Puts the question to the person, and has the error told that came of it.
fn put() -> Result<oneshot::Receiver<Option<String>>, ServiceError> {
    let (reply, answer) = oneshot::channel();
    let reply = Mutex::new(Some(reply));
    let heard = RcBlock::new(move |_: Bool, error: *mut NSError| {
        // SAFETY: the error that the center hands over, for this call, or null.
        let error = unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string());
        let reply = reply.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(reply) = reply {
            drop(reply.send(error));
        }
    });
    let wanted = UNAuthorizationOptions::Alert
        | UNAuthorizationOptions::Sound
        | UNAuthorizationOptions::Badge;
    center()?.requestAuthorizationWithOptions_completionHandler(wanted, &heard);
    Ok(answer)
}

/// Shows `notice`, and asks the person first if nobody did.
///
/// # Errors
///
/// The process has no bundle, the person does not allow notifications, or the
/// system refused it.
pub async fn post(notice: Notice) -> Result<(), ServiceError> {
    let mut allowed = state().await?;
    if allowed == PermissionState::NotAsked {
        allowed = request().await?;
    }
    if !allowed.allows_use() {
        return Err(ServiceError::new(
            "the person does not allow this application's notifications; they can, in the \
             system's settings",
        ));
    }
    if !notice.actions.is_empty() {
        recall().await;
    }
    match hand_over(&notice)?.await.map_err(|_| silent())? {
        None => Ok(()),
        Some(error) => Err(ServiceError::new(format!("the notification was refused: {error}"))),
    }
}

/// Gives the system `notice`, and has the error told that came of it.
fn hand_over(notice: &Notice) -> Result<oneshot::Receiver<Option<String>>, ServiceError> {
    let (reply, answer) = oneshot::channel();
    let heard = once(reply, |error: *mut NSError| {
        // SAFETY: the error that the center hands over, for this call, or null.
        unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string())
    });
    let center = center()?;
    if let Some(category) = category(notice) {
        learn(&center, category);
    }
    let prefix = if notice.answers { ANSWERS } else { "" };
    let name = NSString::from_str(&format!("{prefix}{}", NSUUID::new().UUIDString()));
    let request =
        UNNotificationRequest::requestWithIdentifier_content_trigger(&name, &content(notice), None);
    center.addNotificationRequest_withCompletionHandler(&request, Some(&heard));
    Ok(answer)
}

/// What the system shows of `notice`.
fn content(notice: &Notice) -> Retained<UNMutableNotificationContent> {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&notice.title));
    content.setBody(&NSString::from_str(&notice.body));
    content.setThreadIdentifier(&NSString::from_str(&notice.category));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    if !notice.actions.is_empty() {
        content.setCategoryIdentifier(&NSString::from_str(&buttons(notice)));
    }
    content
}

/// The name of the buttons that `notice` has: the same for the same ones.
fn buttons(notice: &Notice) -> String {
    let pairs = notice.actions.iter().map(|action| (&action.id, &action.label));
    format!("{:?}", pairs.collect::<Vec<_>>())
}

fn category(notice: &Notice) -> Option<Retained<UNNotificationCategory>> {
    if notice.actions.is_empty() {
        return None;
    }
    let actions: Vec<_> = notice
        .actions
        .iter()
        .map(|action| {
            UNNotificationAction::actionWithIdentifier_title_options(
                &NSString::from_str(&action.id),
                &NSString::from_str(&action.label),
                // The application answers it, so it comes to the front.
                UNNotificationActionOptions::Foreground,
            )
        })
        .collect();
    Some(UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(&buttons(notice)),
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        UNNotificationCategoryOptions::empty(),
    ))
}

struct Known(Vec<Retained<UNNotificationCategory>>);

// SAFETY: a category cannot be changed once it is made.
unsafe impl Send for Known {}

/// The most sets of buttons the system is told of.
const SETS: usize = 32;

/// The sets that the system was told of, the last one last.
static KNOWN: Mutex<Known> = Mutex::new(Known(Vec::new()));

impl Known {
    fn has(&self, category: &UNNotificationCategory) -> bool {
        self.0.iter().any(|other| other.identifier().isEqualToString(&category.identifier()))
    }

    /// Adds `category`, in place of the one with its name.
    fn learn(&mut self, category: Retained<UNNotificationCategory>) {
        let name = category.identifier();
        self.0.retain(|other| !other.identifier().isEqualToString(&name));
        self.0.push(category);
        if self.0.len() > SETS {
            self.0.remove(0);
        }
    }

    /// Adds what an earlier run told of, where there is room.
    fn recall(&mut self, earlier: Self) {
        for category in earlier.0 {
            if self.0.len() < SETS && !self.has(&category) {
                self.0.insert(0, category);
            }
        }
    }
}

/// Recalls, once in a run, the buttons that an earlier one told the system
/// of: its notifications may still be there, and have none otherwise.
async fn recall() {
    static ASKED: AtomicBool = AtomicBool::new(false);
    if ASKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Ok(answer) = told_before() else { return };
    if let Ok(earlier) = answer.await {
        KNOWN.lock().unwrap_or_else(PoisonError::into_inner).recall(earlier);
    }
}

/// The sets of buttons that the system knows.
fn told_before() -> Result<oneshot::Receiver<Known>, ServiceError> {
    let (reply, answer) = oneshot::channel();
    let heard = once(reply, |known: std::ptr::NonNull<NSSet<UNNotificationCategory>>| {
        // SAFETY: the set that the center hands over, for this call.
        Known(unsafe { known.as_ref() }.to_vec())
    });
    center()?.getNotificationCategoriesWithCompletionHandler(&heard);
    Ok(answer)
}

/// Has `center` know `category` beside the ones it was told of before: it
/// takes them all at once.
fn learn(center: &UNUserNotificationCenter, category: Retained<UNNotificationCategory>) {
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known.learn(category);
    center.setNotificationCategories(&NSSet::from_retained_slice(&known.0));
}

/// What hears a choice: the button's id, or [`NOTIFICATION`].
type Heard = Box<dyn Fn(String) + Send + Sync>;

static HEARD: Mutex<Option<Heard>> = Mutex::new(None);

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RustNativeNotifications"]
    #[derive(Debug)]
    /// Hears what a person does with the application's notifications.
    struct Listener;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Listener {}

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl UNUserNotificationCenterDelegate for Listener {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            show: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // The system hides what comes while the application is in front.
            let all = UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound;
            show.call((all,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            drop(rustnative_core::panic::guarded("a notification", true, || {
                if response.notification().request().identifier().to_string().starts_with(ANSWERS) {
                    choose(&response.actionIdentifier());
                }
            }));
            done.call(());
        }
    }
);

/// Tells of the choice called `identifier`.
fn choose(identifier: &NSString) {
    // SAFETY: the framework's constants.
    let (opened, dismissed) =
        unsafe { (UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier) };
    if identifier.isEqualToString(dismissed) {
        return;
    }
    let choice = if identifier.isEqualToString(opened) {
        NOTIFICATION.to_owned()
    } else {
        identifier.to_string()
    };
    if let Some(heard) = HEARD.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        heard(choice);
    }
}

/// Has `heard` told what a person chose of the application's notifications,
/// on any thread: a button's id, or [`NOTIFICATION`] for the notification
/// itself. Call it before the application has finished starting, or the
/// choice that started it is lost.
pub fn listen(heard: impl Fn(String) + Send + Sync + 'static) {
    // The center keeps no reference to it.
    static LISTENER: OnceLock<Listening> = OnceLock::new();
    *HEARD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(heard));
    let Ok(center) = center() else { return };
    let listener = LISTENER.get_or_init(|| {
        // SAFETY: the superclass's own initializer.
        Listening(unsafe { msg_send![Listener::alloc(), init] })
    });
    center.setDelegate(Some(ProtocolObject::from_ref(&*listener.0)));
}

struct Listening(Retained<Listener>);

// SAFETY: the object has no state, and the center calls it on any thread.
unsafe impl Send for Listening {}
// SAFETY: as above.
unsafe impl Sync for Listening {}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice() -> Notice {
        Notice {
            title: "Saved".to_owned(),
            body: "two\nlines ✓".to_owned(),
            actions: vec![TrayMenuItem::new("undo", "Undo"), TrayMenuItem::new("open", "Open")],
            category: "files".to_owned(),
            answers: true,
        }
    }

    // The notification center throws where the process has no bundle, and with
    // that it would end a development build.
    #[test]
    fn a_process_without_a_bundle_is_told_that_it_has_no_notifications() {
        assert!(!bundled(), "the tests are in no bundle");
        for error in [center().map(drop).unwrap_err(), state_now().unwrap_err()] {
            assert_eq!(error.kind(), rustnative_core::ServiceErrorKind::Unavailable, "{error}");
        }
        listen(|_| ());
    }

    #[test]
    fn a_notice_has_its_words_and_its_buttons() {
        let notice = notice();
        let content = content(&notice);
        assert_eq!(content.title().to_string(), "Saved");
        assert_eq!(content.body().to_string(), "two\nlines ✓");
        assert_eq!(content.threadIdentifier().to_string(), "files");
        let category = category(&notice).expect("it has buttons");
        assert_eq!(content.categoryIdentifier(), category.identifier());
        let actions = category.actions();
        let named = |at| actions.objectAtIndex(at);
        assert_eq!(named(0).identifier().to_string(), "undo");
        assert_eq!(named(1).title().to_string(), "Open");
        let plain = Notice { actions: Vec::new(), ..notice };
        assert!(super::category(&plain).is_none());
        assert_eq!(super::content(&plain).categoryIdentifier().to_string(), "");
    }

    // A notification of an earlier run lost its buttons with the first one of
    // this run that had any.
    #[test]
    fn the_buttons_of_an_earlier_run_stay_known() {
        let set = |id: usize| {
            let actions = vec![TrayMenuItem::new(&id.to_string(), "Undo")];
            category(&Notice { actions, ..Notice::default() }).expect("it has buttons")
        };
        let names = |known: &Known| -> Vec<String> {
            known.0.iter().map(|it| it.identifier().to_string()).collect()
        };
        let (one, two, three) = (set(1), set(2), set(3));
        let wanted = [&three, &one, &two].map(|it| it.identifier().to_string());
        let mut known = Known(vec![one.clone(), two]);
        known.recall(Known(vec![one, three]));
        assert_eq!(names(&known), wanted);
        for id in 4..60 {
            known.learn(set(id));
        }
        assert_eq!(known.0.len(), SETS);
        known.recall(Known(vec![set(1)]));
        assert!(known.0.len() == SETS && !known.has(&set(1)), "the newer ones come first");
    }

    #[test]
    fn a_choice_is_told_by_its_name_and_a_dismissal_is_not() {
        let (sent, heard) = std::sync::mpsc::channel();
        listen(move |choice| sent.send(choice).expect("the test waits"));
        // SAFETY: the framework's constants.
        unsafe {
            choose(UNNotificationDefaultActionIdentifier);
            choose(UNNotificationDismissActionIdentifier);
        }
        choose(&NSString::from_str("undo"));
        assert_eq!(heard.try_iter().collect::<Vec<_>>(), [NOTIFICATION, "undo"]);
    }

    #[test]
    fn what_the_person_said_is_told_as_it_is() {
        assert_eq!(told(UNAuthorizationStatus::NotDetermined), PermissionState::NotAsked);
        assert_eq!(told(UNAuthorizationStatus::Denied), PermissionState::PermanentlyDenied);
        assert_eq!(told(UNAuthorizationStatus::Authorized), PermissionState::Granted);
        assert_eq!(told(UNAuthorizationStatus::Provisional), PermissionState::Limited);
    }
}
