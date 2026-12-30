//! Two devices edit one document offline and converge when they reconnect
//! (`PLAN.md` Milestone 55's first "done when").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use collab_notes::{Doc, Editor, EditorProps, merge_policy};
use rustnative_core::{Component, Services, Size, Theme, Window};
use rustnative_headless::{HeadlessApp, Query};
use rustnative_sync::{
    Access, InMemory, Pull, PullReply, Push, PushReply, SyncError, SyncServer, SyncTransport,
};

fn device(replica: u64, transport: &InMemory) -> HeadlessApp {
    device_on(replica, Arc::new(transport.clone()))
}

fn device_on(replica: u64, transport: Arc<dyn SyncTransport>) -> HeadlessApp {
    let props = EditorProps { replica, doc: "shopping".into(), transport };
    HeadlessApp::launch_with(
        Window::new("Notes", Size::new(400, 300)),
        Services::default(),
        Theme::default(),
        move || Editor::new(props.clone()),
    )
}

fn text(app: &HeadlessApp) -> String {
    app.find(&Query::key("text"))
        .map(|node| node.text.clone().unwrap_or_default())
        .unwrap_or_default()
}

fn sync(app: &mut HeadlessApp) {
    app.click(&Query::key("sync")).unwrap();
    app.settle();
}

#[test]
fn offline_edits_on_two_devices_converge() {
    let server =
        Arc::new(Mutex::new(SyncServer::new().collection::<Doc>(merge_policy(), 1, Access::Owner)));
    let (laptop_link, phone_link) =
        (InMemory::new(Arc::clone(&server), "ada"), InMemory::new(Arc::clone(&server), "ada"));
    let mut laptop = device(1, &laptop_link);
    let mut phone = device(2, &phone_link);

    laptop.set_text(&Query::key("text"), "milk").unwrap();
    sync(&mut laptop);
    sync(&mut phone);
    assert_eq!(text(&phone), "milk");

    // Both go offline and edit the same line.
    laptop_link.set_online(false);
    phone_link.set_online(false);
    laptop.set_text(&Query::key("text"), "oat milk").unwrap();
    phone.set_text(&Query::key("text"), "milk, bread").unwrap();
    sync(&mut laptop);
    assert!(text(&laptop).contains("oat milk"), "offline, the device keeps its own edit");
    assert!(
        laptop
            .find(&Query::text("Offline — edits are kept (the server is unreachable: offline)"))
            .is_ok()
    );

    // Back online: both syncs, in either order, end in the same text.
    laptop_link.set_online(true);
    phone_link.set_online(true);
    sync(&mut phone);
    sync(&mut laptop);
    sync(&mut phone);
    assert_eq!(text(&laptop), text(&phone), "converged");
    assert_eq!(text(&laptop), "oat milk, bread", "both edits kept");
}

/// A link on which a push, and a pull, waits until it is let through.
struct Slow {
    inner: InMemory,
    under_way: AtomicBool,
    through: tokio::sync::Semaphore,
    pulls: tokio::sync::Semaphore,
}

impl Slow {
    fn new(server: &Arc<Mutex<SyncServer>>, pulls: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: InMemory::new(Arc::clone(server), "ada"),
            under_way: AtomicBool::new(false),
            through: tokio::sync::Semaphore::new(0),
            pulls: tokio::sync::Semaphore::new(pulls),
        })
    }
}

#[async_trait::async_trait]
impl SyncTransport for Slow {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.under_way.store(true, Ordering::SeqCst);
        self.through.acquire().await.unwrap().forget();
        self.inner.push(push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.pulls.acquire().await.unwrap().forget();
        self.inner.pull(pull).await
    }
}

// Review of server and sync, 12: the editor had no document while a sync ran,
// so what was typed then was gone with its answer.
#[test]
fn what_is_typed_while_a_sync_runs_is_kept() {
    let server =
        Arc::new(Mutex::new(SyncServer::new().collection::<Doc>(merge_policy(), 1, Access::Owner)));
    let slow = Slow::new(&server, 10);
    let link: Arc<dyn SyncTransport> = Arc::<Slow>::clone(&slow);
    let mut laptop = device_on(1, link);
    laptop.settle();
    laptop.set_text(&Query::key("text"), "milk").unwrap();
    sync(&mut laptop);
    assert!(slow.under_way.load(Ordering::SeqCst));
    laptop.set_text(&Query::key("text"), "milk, bread").unwrap();
    laptop.settle();
    assert!(laptop.find(&Query::text("1 unsent")).is_ok());
    slow.through.add_permits(10);
    laptop.settle();
    assert_eq!(text(&laptop), "milk, bread");

    sync(&mut laptop);
    assert!(laptop.find(&Query::text("0 unsent")).is_ok());
    let mut phone = device(2, &InMemory::new(server, "ada"));
    sync(&mut phone);
    assert_eq!(text(&phone), "milk, bread");
}

// The device's copy has what others wrote as soon as the push is answered, and
// the editor shows it only once the sync is over: what is typed in between is
// an edit of what is shown.
#[test]
fn what_is_typed_before_a_sync_has_ended_goes_where_it_was_typed() {
    let server =
        Arc::new(Mutex::new(SyncServer::new().collection::<Doc>(merge_policy(), 1, Access::Owner)));
    let slow = Slow::new(&server, 1);
    slow.through.add_permits(10);
    let link: Arc<dyn SyncTransport> = Arc::<Slow>::clone(&slow);
    let mut laptop = device_on(1, link);
    laptop.settle();
    laptop.set_text(&Query::key("text"), "oat").unwrap();
    laptop.settle();
    // Written later at the same place, so it stands before the other text.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let mut phone = device(2, &InMemory::new(Arc::clone(&server), "ada"));
    phone.set_text(&Query::key("text"), "milk ").unwrap();
    sync(&mut phone);

    sync(&mut laptop);
    assert_eq!(slow.through.available_permits(), 9, "the push is answered");
    assert_eq!(slow.pulls.available_permits(), 0, "and the pull is not");
    assert_eq!(text(&laptop), "oat");
    laptop.set_text(&Query::key("text"), "oats").unwrap();
    laptop.set_text(&Query::key("text"), "ats").unwrap();
    laptop.settle();
    slow.pulls.add_permits(10);
    laptop.settle();
    assert_eq!(text(&laptop), "milk ats");
    sync(&mut laptop);
    sync(&mut phone);
    assert_eq!(text(&phone), "milk ats");
}
