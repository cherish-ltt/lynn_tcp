/// The result of an explicit, bounded server shutdown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShutdownOutcome {
    /// Accepted work, queued responses and transport shutdown finished successfully.
    /// This is not a business delivery acknowledgement.
    Drained,
    /// A handler, response enqueue or transport operation failed during draining.
    /// The underlying error is logged; all server tasks have been released.
    Incomplete,
    /// The shared grace period expired; cancellable tasks were forcibly released.
    TimedOut,
}

#[allow(
    unused_imports,
    reason = "re-exported for application/server modules and tests"
)]
pub(crate) use crate::infrastructure::connection::lifecycle::{Activity, ActivityGuard};
