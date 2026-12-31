//! Long-running operations across the client/server boundary (`C87`). The
//! server runs the work, and the client watches its progress and can
//! cancel it. The states are `rustnative_data::OperationState`'s, and
//! [`RemoteState::to_operation_state`] gives the client that type.
//!
//! - **Server:** an [`Operations`] registry mounted on a `rustnative-server`
//!   application, at `GET /_ops/:id` and `POST /_ops/:id/cancel`.
//! - **Client:** [`follow`] and [`cancel`], over the core `HttpService`, so
//!   the Windows application can watch a server job.
//! - **Owners:** an operation belongs to the principal that started it.
//!   Its id is unguessable, and only its owner can read or cancel it;
//!   anyone else gets `404`, as for an id that does not exist.
//! - **Retention:** a finished operation is kept for an hour (so its owner
//!   can read the result), then forgotten.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::clock::{WallClock, ms};
use crate::supervise::unwound;
use rustnative_core::panic::catch_async;
use rustnative_core::services::CallerHeaders;
use rustnative_core::{AppError, HttpRequest, HttpService, Method, ServiceError};
use rustnative_server::auth::Principal;
use rustnative_server::handler::{Guarded, MethodRouter};
use rustnative_server::{Json, Path, ServerApp, ServerError, get, post};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an operation is, as it travels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RemoteState {
    /// Working toward `goal`.
    Running {
        /// What it is doing.
        goal: String,
        /// The latest progress report.
        progress: Option<Value>,
    },
    /// Finished with a result.
    Succeeded {
        /// The result.
        result: Value,
    },
    /// Finished without one.
    Failed {
        /// Why.
        error: String,
    },
    /// Stopped before finishing.
    Cancelled,
}

impl RemoteState {
    /// Whether it is over.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        !matches!(self, Self::Running { .. })
    }

    /// The same state as the client's `OperationState`, with the progress
    /// and the result decoded from JSON — what a component watching a
    /// server operation stores.
    ///
    /// # Errors
    ///
    /// The progress or the result is not a `P` or an `R`; without quoting it.
    #[cfg(not(target_family = "wasm"))]
    pub fn to_operation_state<P, R>(
        &self,
    ) -> Result<rustnative_data::OperationState<P, R>, serde_json::Error>
    where
        P: serde::de::DeserializeOwned,
        R: serde::de::DeserializeOwned,
    {
        use rustnative_data::OperationState;
        use serde::de::Error;
        let unquoted = |error| serde_json::Error::custom(rustnative_core::log::json_error(&error));
        Ok(match self {
            Self::Running { goal, progress } => OperationState::Running {
                goal: goal.clone(),
                progress: progress
                    .clone()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(unquoted)?,
            },
            Self::Succeeded { result } => {
                OperationState::Succeeded(serde_json::from_value(result.clone()).map_err(unquoted)?)
            }
            Self::Failed { error } => OperationState::Failed(error.clone().into()),
            Self::Cancelled => OperationState::Cancelled,
        })
    }
}

/// What the work gets: a way to report progress, and a way to see a
/// cancellation.
#[derive(Clone)]
pub struct Reporter {
    state: Arc<Mutex<RemoteState>>,
    cancelled: Arc<AtomicBool>,
}

impl Reporter {
    /// Reports progress. What JSON cannot hold is logged, and the progress
    /// reported before it stays.
    pub fn report(&self, progress: impl Serialize) {
        let progress = match serde_json::to_value(progress) {
            Ok(progress) => progress,
            Err(error) => {
                rustnative_core::log::error(&format!(
                    "rustnative-durable: an operation's progress cannot be written: {}",
                    rustnative_core::log::json_error(&error)
                ));
                return;
            }
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let RemoteState::Running { progress: current, .. } = &mut *state {
            *current = Some(progress);
        }
    }

    /// Whether the client asked to cancel. The work stops at its next check,
    /// and its task is also aborted.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

struct Entry {
    owner: String,
    state: Arc<Mutex<RemoteState>>,
    cancelled: Arc<AtomicBool>,
    task: tokio::task::AbortHandle,
    /// When it finished (milliseconds since the epoch), or 0.
    ended: Arc<AtomicU64>,
}

/// The server's running operations.
#[derive(Clone)]
pub struct Operations {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    keep: Duration,
    clock: WallClock,
}

impl Default for Operations {
    fn default() -> Self {
        let keep = Duration::from_secs(3600);
        Self { entries: Arc::default(), keep, clock: WallClock::SYSTEM }
    }
}

impl Operations {
    /// No operations yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Uses `clock` (milliseconds since the epoch) instead of the system's,
    /// for tests of how long a finished operation is kept.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.clock = WallClock::given(clock);
        self
    }

    /// Keeps a finished operation for `keep` (default an hour).
    #[must_use]
    pub const fn keep(mut self, keep: Duration) -> Self {
        self.keep = keep;
        self
    }

    /// Starts `work` toward `goal` for `owner` (the principal that asked,
    /// as the application names it). Returns its id for the client: random,
    /// not a count.
    pub fn start<F, Fut>(&self, owner: &str, goal: &str, work: F) -> String
    where
        F: FnOnce(Reporter) -> Fut,
        Fut: Future<Output = Result<Value, AppError>> + Send + 'static,
    {
        let id = rustnative_server::random_token(16);
        let state =
            Arc::new(Mutex::new(RemoteState::Running { goal: goal.to_owned(), progress: None }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicU64::new(0));
        let reporter = Reporter { state: Arc::clone(&state), cancelled: Arc::clone(&cancelled) };
        let future = work(reporter);
        let (finished, ending) = (Arc::clone(&state), Arc::clone(&ended));
        let clock = self.clock.clone();
        let task = tokio::spawn(async move {
            let outcome = catch_async(future).await;
            let mut state = finished.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.is_finished() {
                *state = match outcome {
                    Ok(Ok(result)) => RemoteState::Succeeded { result },
                    Ok(Err(error)) => RemoteState::Failed { error: error.to_string() },
                    Err(payload) => {
                        RemoteState::Failed { error: unwound(&*payload, "the operation panicked") }
                    }
                };
            }
            ending.store(clock.now(), Ordering::SeqCst);
        })
        .abort_handle();
        self.kept()
            .insert(id.clone(), Entry { owner: owner.to_owned(), state, cancelled, task, ended });
        id
    }

    /// The operations, without those that finished long enough ago: whoever
    /// looks, nobody finds one after its time.
    fn kept(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let before = self.clock.now().saturating_sub(ms(self.keep));
        entries.retain(|_, entry| {
            let ended = entry.ended.load(Ordering::SeqCst);
            ended == 0 || ended > before
        });
        entries
    }

    /// Where operation `id` is, if `owner` started it.
    #[must_use]
    pub fn state(&self, owner: &str, id: &str) -> Option<RemoteState> {
        self.kept()
            .get(id)
            .filter(|entry| entry.owner == owner)
            .map(|entry| entry.state.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

    /// Cancels operation `id`, if `owner` started it. Returns its state.
    pub fn cancel(&self, owner: &str, id: &str) -> Option<RemoteState> {
        let entries = self.kept();
        let entry = entries.get(id).filter(|entry| entry.owner == owner)?;
        entry.cancelled.store(true, Ordering::SeqCst);
        entry.task.abort();
        let mut state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.is_finished() {
            *state = RemoteState::Cancelled;
            entry.ended.store(self.clock.now(), Ordering::SeqCst);
        }
        Some(state.clone())
    }

    /// Mounts `GET /_ops/:id` and `POST /_ops/:id/cancel` on `app`, each
    /// guarded by `guard`. Each request acts as its signed-in principal
    /// (`Principal<P>`, `401` without one), named by `owner` as it was at
    /// [`Operations::start`]; another principal's operation is `404`.
    #[must_use]
    pub fn mount<P, O>(
        &self,
        app: ServerApp,
        guard: impl Fn(MethodRouter) -> MethodRouter<Guarded>,
        owner: O,
    ) -> ServerApp
    where
        P: Clone + Send + Sync + 'static,
        O: Fn(&P) -> String + Clone + Send + Sync + 'static,
    {
        let (reading, cancelling) = (self.clone(), self.clone());
        let (read_owner, cancel_owner) = (owner.clone(), owner);
        app.route(
            "/_ops/:id",
            guard(get(move |Principal(principal): Principal<P>, Path(id): Path<String>| {
                let (operations, owner) = (reading.clone(), read_owner(&principal));
                async move {
                    operations.state(&owner, &id).map(Json).ok_or_else(ServerError::not_found)
                }
            })),
        )
        .route(
            "/_ops/:id/cancel",
            guard(post(move |Principal(principal): Principal<P>, Path(id): Path<String>| {
                let (operations, owner) = (cancelling.clone(), cancel_owner(&principal));
                async move {
                    operations.cancel(&owner, &id).map(Json).ok_or_else(ServerError::not_found)
                }
            })),
        )
    }
}

/// Why a server did not say where an operation is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RemoteError {
    /// Nothing was sent: a header cannot be, or not in plain text to another
    /// machine ([`CallerHeaders`]).
    Header(ServiceError),
    /// The server is unreachable.
    Unreachable(ServiceError),
    /// The server answered with another status than `200`: `404` when it
    /// does not know the operation (for this principal).
    Status {
        /// The status.
        status: u16,
        /// The operation.
        id: String,
    },
    /// The answer is not a [`RemoteState`]; what is wrong with it, without
    /// quoting it.
    NotAState(String),
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Header(error) | Self::Unreachable(error) => write!(formatter, "{error}"),
            Self::Status { status, id } => {
                write!(formatter, "the server answered {status} for operation {id}")
            }
            Self::NotAState(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for RemoteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Header(error) | Self::Unreachable(error) => Some(error),
            Self::Status { .. } | Self::NotAState(_) => None,
        }
    }
}

async fn state_of(
    http: &dyn HttpService,
    base: &str,
    id: &str,
    headers: &CallerHeaders,
) -> Result<RemoteState, RemoteError> {
    let request = headers
        .on(HttpRequest::get(format!("{}/_ops/{id}", base.trim_end_matches('/'))))
        .map_err(RemoteError::Header)?;
    let response = http.execute(request).await.map_err(RemoteError::Unreachable)?;
    if response.status() != 200 {
        return Err(RemoteError::Status { status: response.status(), id: id.to_owned() });
    }
    serde_json::from_slice(response.body_bytes())
        .map_err(|error| RemoteError::NotAState(rustnative_core::log::json_error(&error)))
}

/// Follows operation `id` on the server at `base` until it is over. Calls
/// `on_state` with each new state, and returns the last one. `headers` say who
/// asks, encrypted or to this machine only ([`CallerHeaders`]).
///
/// # Errors
///
/// The headers would go in plain text, the server is unreachable, or it does not know the operation (for this
/// principal).
pub async fn follow(
    http: &dyn HttpService,
    base: &str,
    id: &str,
    headers: impl Into<CallerHeaders>,
    poll: Duration,
    mut on_state: impl FnMut(&RemoteState),
) -> Result<RemoteState, RemoteError> {
    let headers = headers.into();
    let mut last: Option<RemoteState> = None;
    loop {
        let state = state_of(http, base, id, &headers).await?;
        if last.as_ref() != Some(&state) {
            on_state(&state);
            last = Some(state.clone());
        }
        if state.is_finished() {
            return Ok(state);
        }
        tokio::time::sleep(poll).await;
    }
}

/// Asks the server to cancel operation `id`. `headers` are as for [`follow`].
///
/// # Errors
///
/// The headers would go in plain text, the server is unreachable, or it does not know the operation (for this
/// principal).
pub async fn cancel(
    http: &dyn HttpService,
    base: &str,
    id: &str,
    headers: impl Into<CallerHeaders>,
) -> Result<(), RemoteError> {
    let url = format!("{}/_ops/{id}/cancel", base.trim_end_matches('/'));
    let request =
        headers.into().on(HttpRequest::new(Method::Post, url)).map_err(RemoteError::Header)?;
    let response = http.execute(request).await.map_err(RemoteError::Unreachable)?;
    if response.status() == 200 {
        Ok(())
    } else {
        Err(RemoteError::Status { status: response.status(), id: id.to_owned() })
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use rustnative_data::OperationState;
    use serde_json::json;

    use super::RemoteState;

    #[test]
    fn a_remote_state_is_the_clients_operation_state() {
        let running = RemoteState::Running { goal: "export".into(), progress: Some(json!(40)) };
        assert_eq!(
            running.to_operation_state::<u8, String>().ok(),
            Some(OperationState::Running { goal: "export".into(), progress: Some(40) })
        );
        let done = RemoteState::Succeeded { result: json!("notes.zip") };
        assert_eq!(
            done.to_operation_state::<u8, String>().ok(),
            Some(OperationState::Succeeded("notes.zip".to_owned()))
        );
        assert_eq!(
            RemoteState::Failed { error: "disk full".into() }
                .to_operation_state::<u8, String>()
                .ok(),
            Some(OperationState::Failed("disk full".into()))
        );
        let reached = RemoteState::Running { goal: "export".into(), progress: Some(json!("zq-1")) };
        let result = RemoteState::Succeeded { result: json!("zq-2") };
        for wrong in [reached, result] {
            let error = wrong.to_operation_state::<u8, u32>().unwrap_err();
            assert!(!format!("{error} {error:?}").contains("zq-"), "{error}");
        }
    }
}
