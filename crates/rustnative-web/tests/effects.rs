//! A client component's effects on a native host: a failure is answered
//! as a failure, and a subscription ends with its component.

#![allow(
    clippy::unwrap_used,
    clippy::must_use_candidate,
    clippy::needless_pass_by_value,
    missing_docs,
    reason = "tests, with client logic written as an application would"
)]

use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use rustnative_core::{
    Component as _, ComponentTree, HttpRequest, HttpResponse, HttpService, ManualExecutor,
    MemoryStorage, Scheduler, ServiceError, Services, StorageService, Theme,
};
use rustnative_web::{
    Client, Effects,
    capability::CapabilityError,
    client::{Navigate, Topics},
};
use serde_json::json;

/// A storage that is full, or broken.
struct Refusing;

#[async_trait::async_trait]
impl StorageService for Refusing {
    async fn get(&self, _: String) -> Result<Option<Vec<u8>>, ServiceError> {
        Err(ServiceError::new("the disk is gone"))
    }

    async fn set(&self, _: String, _: Vec<u8>) -> Result<(), ServiceError> {
        Err(ServiceError::new("the disk is full"))
    }

    async fn remove(&self, _: String) -> Result<(), ServiceError> {
        Ok(())
    }
}

/// What the effects `request` asks for answer on `services`, in order.
fn answers<M: Send + 'static>(
    services: &Services,
    request: impl FnOnce(&mut Effects<M>),
) -> Vec<Option<M>> {
    let mut fx = Effects::new();
    request(&mut fx);
    let mut context = Context::from_waker(Waker::noop());
    fx.take()
        .into_iter()
        .map(|effect| match effect.perform(services)?.as_mut().poll(&mut context) {
            Poll::Ready(answer) => answer,
            Poll::Pending => None,
        })
        .collect()
}

// L7-F9, L7-F17
#[test]
fn an_effect_that_failed_says_so() {
    fn said(text: &str) -> CapabilityError {
        CapabilityError::Failed(text.to_owned())
    }
    let kept = |services: &Services| {
        answers::<Result<(), CapabilityError>>(services, |fx| {
            fx.store("draft", &1, |kept| kept);
            fx.db_put("notes", "1", &1, |kept| kept);
            // Not a value the browser could keep, so not one kept here.
            fx.store("draft", &(1_i64 << 60), |kept| kept.map_err(|_| said("refused")));
        })
    };
    let read = |services: &Services| {
        answers::<Result<Option<i32>, CapabilityError>>(services, |fx| {
            fx.load("draft", |value| value);
            fx.db_get("notes", "1", |value| value);
        })
    };
    let refused = || Some(Err(said("refused")));

    let works = Services::default().with_storage(Arc::new(MemoryStorage::default()));
    assert_eq!(read(&works), [Some(Ok(None)), Some(Ok(None))], "nothing kept is no failure");
    assert_eq!(kept(&works), [Some(Ok(())), Some(Ok(())), refused()]);
    assert_eq!(read(&works), [Some(Ok(Some(1))), Some(Ok(Some(1)))]);

    let broken = Services::default().with_storage(Arc::new(Refusing));
    let full = || Some(Err(said("the disk is full")));
    let gone = || Some(Err(said("the disk is gone")));
    assert_eq!(kept(&broken), [full(), full(), refused()]);
    assert_eq!(read(&broken), [gone(), gone()]);

    // No service at all is not an empty one, and a file nobody could be
    // asked for is not one the person declined to choose.
    let none = Services::default();
    let missing = || Some(Err(CapabilityError::Unavailable));
    assert_eq!(kept(&none), [missing(), missing(), refused()]);
    assert_eq!(
        read(&none),
        [Some(Err(CapabilityError::Unavailable)), Some(Err(CapabilityError::Unavailable))]
    );
    let file = answers::<bool>(&none, |fx| fx.open_file(".txt", |file| file.is_err()));
    assert_eq!(file, [Some(true)]);
}

/// A server that finds nothing.
struct NotFound;

#[async_trait::async_trait]
impl HttpService for NotFound {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(404, vec![], b"no such page".to_vec()))
    }
}

// ERR-1: a component can tell a 404 from a network that is down.
#[test]
fn an_answer_that_is_no_success_is_its_status() {
    let services = Services::default().with_http(Arc::new(NotFound));
    let read = answers::<Result<String, CapabilityError>>(&services, |fx| {
        fx.http_get("/gone", |answer| answer);
        fx.http_post("/gone", "{}", |answer| answer);
    });
    let status = || Some(Err(CapabilityError::Status(404)));
    assert_eq!(read, [status(), status()]);
}

/// A host with a router of its own.
#[derive(Clone, Default)]
struct Router(Arc<Mutex<Vec<String>>>);

impl Navigate for Router {
    fn navigate(&self, url: &str) {
        self.0.lock().unwrap().push(format!("to {url}"));
    }

    fn back(&self) {
        self.0.lock().unwrap().push("back".to_owned());
    }
}

#[test]
fn a_hosts_own_router_is_told_where_a_component_goes() {
    let router = Router::default();
    let navigate: Box<dyn Navigate> = Box::new(router.clone());
    let services = Services::default().with_extension(Arc::new(navigate));
    let go = |services: &Services| {
        answers::<()>(services, |fx| {
            fx.navigate("/notes/2");
            fx.back();
        })
    };
    assert_eq!(go(&services), [None, None], "neither has an answer");
    assert_eq!(*router.0.lock().unwrap(), ["to /notes/2", "back"]);
    // Without a router nothing happens, and nothing fails.
    assert_eq!(go(&Services::default()), [None, None]);
}

#[rustnative_web::client]
pub mod listener {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Listener {
        pub heard: i32,
    }

    pub enum Msg {
        Heard(i32),
    }

    impl Listener {
        pub fn init(&mut self, fx: &mut Effects<Msg>) {
            fx.subscribe("total", Msg::Heard);
        }

        pub fn update(&mut self, _event: Event, _fx: &mut Effects<Msg>) {}

        pub fn message(&mut self, message: Msg, _fx: &mut Effects<Msg>) {
            match message {
                Msg::Heard(value) => self.heard = value,
            }
        }

        pub fn view(&self) -> Node {
            Node::label("heard", format!("{}", self.heard))
        }
    }
}

// L7-F15
#[test]
fn a_subscription_ends_with_its_component() {
    let topics = Arc::new(Topics::default());
    let services = Services::default().with_extension(Arc::clone(&topics));
    for _ in 0..3 {
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let listener = Client::<listener::Listener>::new(listener::Listener::default());
        let mut tree =
            ComponentTree::with_scheduler(listener, services.clone(), Theme::default(), scheduler);
        tree.render().unwrap();
        assert_eq!(topics.subscriber_count("total"), 1, "only the mounted one");
        topics.publish("total", json!(7));
        drop(tree);
        executor.run_until_stalled();
        assert_eq!(topics.subscriber_count("total"), 0);
    }
}

#[rustnative_web::client]
pub mod huge {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Huge {
        pub count: i64,
    }

    impl Huge {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}

        pub fn view(&self) -> Node {
            Node::label("count", format!("{}", self.count))
        }
    }
}

impl Default for huge::Huge {
    fn default() -> Self {
        Self { count: 1 << 60 }
    }
}

// L7-F17
#[test]
#[should_panic(expected = "starts from a state with named fields that crosses to the browser")]
fn an_element_whose_state_cannot_cross_is_refused_where_it_is_made() {
    let _element = rustnative_web::element::CustomElement::new::<huge::Huge>("huge-count");
}
