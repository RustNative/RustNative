//! Constrained background work through `JobScheduler` (`M-FP-2`): a job
//! waits for the network, external power, or its longest delay, and runs even
//! when the application is not — in a process `JobScheduler` starts with
//! no activity.
//!
//! Because that process never runs `main`, a job's handler is registered
//! where every process start reaches it: in the function named by
//! `export_main!(main, work = register_work)`, which runs when the library
//! loads.
//!
//! ```no_run
//! # #[cfg(target_os = "android")]
//! # mod example {
//! use rustnative_android::AndroidWork;
//! use rustnative_data::Constraints;
//!
//! fn register_work() {
//!     AndroidWork::register("sync", || {
//!         // Upload what changed; `false`: done.
//!         false
//!     });
//! }
//!
//! fn schedule() {
//!     let constraints = Constraints { network: true, ..Constraints::default() };
//!     AndroidWork::schedule("sync", constraints).expect("scheduled");
//! }
//! # }
//! ```

use std::collections::HashMap;
use std::sync::Mutex;

use rustnative_core::ServiceError;
use rustnative_data::Constraints;

use super::{checked, java};
use crate::jni_host::{Arg, Class};

/// A job's handler: runs on a thread of its own, one run of a job at a
/// time; `true` asks `JobScheduler` to run it again later (with back-off),
/// as a panic does. Android may stop it before it is done, and runs it again
/// then: one that takes long asks [`AndroidWork::is_stopped`] now and again.
pub type JobHandler = fn() -> bool;

static HANDLERS: Mutex<Option<HashMap<String, JobHandler>>> = Mutex::new(None);

/// Jobs `JobScheduler` runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct AndroidWork;

/// The job id of `name`: stable, so scheduling a name again replaces it.
pub(crate) fn job_id(name: &str) -> i32 {
    let hash = name
        .bytes()
        .fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    i32::try_from(hash >> 1).unwrap_or(i32::MAX)
}

impl AndroidWork {
    /// Registers `handler` as job `name`'s work. Call it from the function
    /// `export_main!(main, work = …)` names, so a process started for the
    /// job knows it.
    pub fn register(name: &str, handler: JobHandler) {
        let mut handlers = HANDLERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        handlers.get_or_insert_with(HashMap::new).insert(name.to_owned(), handler);
    }

    /// Schedules job `name` to run once `constraints` hold (or their
    /// longest delay is over). Scheduling it again replaces the pending one.
    ///
    /// # Errors
    ///
    /// `JobScheduler` refused it.
    pub fn schedule(name: &str, constraints: Constraints) -> Result<(), ServiceError> {
        let max_delay = constraints
            .max_delay
            .map_or(-1, |delay| i64::try_from(delay.as_millis()).unwrap_or(i64::MAX));
        checked(java(
            Class::Jobs,
            "schedule",
            "(ILjava/lang/String;ZZJ)Ljava/lang/String;",
            &[
                Arg::Int(job_id(name)),
                Arg::Str(name),
                Arg::Bool(constraints.network),
                Arg::Bool(constraints.charging),
                Arg::Long(max_delay),
            ],
        )?)
    }

    /// Cancels job `name` if it is pending.
    ///
    /// # Errors
    ///
    /// The scheduler could not be reached.
    pub fn cancel(name: &str) -> Result<(), ServiceError> {
        java(Class::Jobs, "cancel", "(I)V", &[Arg::Int(job_id(name))]).map(drop)
    }

    /// Whether Android has stopped the job whose handler asks (on the thread
    /// it was called on): its constraints hold no longer, its time is over,
    /// or it was cancelled or scheduled anew. The handler returns soon then;
    /// what it answers counts no longer. `false` anywhere else.
    #[must_use]
    pub fn is_stopped() -> bool {
        java(Class::Jobs, "stopped", "()Z", &[]).is_ok_and(crate::jni_host::Ret::bool)
    }

    /// Whether job `name` is waiting to run.
    ///
    /// # Errors
    ///
    /// Android's scheduler could not be asked.
    pub fn is_pending(name: &str) -> Result<bool, ServiceError> {
        java(Class::Jobs, "pending", "(I)Z", &[Arg::Int(job_id(name))])
            .map(crate::jni_host::Ret::bool)
    }
}

/// The portable contract, so a component schedules work through
/// `Services::work` without naming Android.
impl rustnative_core::services::WorkScheduler for AndroidWork {
    fn schedule(&self, name: &str, constraints: Constraints) -> Result<(), ServiceError> {
        Self::schedule(name, constraints)
    }

    fn cancel(&self, name: &str) -> Result<(), ServiceError> {
        Self::cancel(name)
    }

    fn is_pending(&self, name: &str) -> Result<bool, ServiceError> {
        Self::is_pending(name)
    }
}

/// `RnJobService` runs job `name` (on its own thread): its handler's
/// answer, `true` when that panicked, or `false` when none is registered.
pub(crate) fn run(name: &str) -> bool {
    #[cfg(feature = "device-tests")]
    if name == "rn.suite.write-document" {
        crate::device_tests::write_document_in_this_process();
        return false;
    }
    let handler = HANDLERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|handlers| handlers.get(name).copied());
    if let Some(handler) = handler {
        // Nothing of an application waits for it, and there may be none: a
        // job that panicked has failed, and is tried again.
        rustnative_core::panic::guarded("a background job", true, handler).unwrap_or_else(
            |message| {
                rustnative_core::log::error(&format!(
                    "job `{name}` panicked, to be tried again: {message}"
                ));
                true
            },
        )
    } else {
        rustnative_core::log::error(&format!(
            "job `{name}` ran, but no handler is registered (export_main!(main, work = …))"
        ));
        false
    }
}
