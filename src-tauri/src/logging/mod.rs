//! Bounded asynchronous application log writer.
//!
//! Log persistence used to run inline in `system.rs`: every call resolved the
//! app log directory, created it, applied permissions, took a process-wide file
//! lock, rotated, and wrote synchronously. That put file I/O and a persistence
//! lock on the input/window hot paths. This module keeps exactly the same
//! on-disk semantics (redaction, newline/control escaping, per-entry length
//! limit, 0700 directory, 0600 file, 2 MiB rotation to `app.log.1`, and the
//! `<millis> <level> <message>` line format) while moving all of that work to a
//! single background writer.
//!
//! Callers only enqueue a message: they never wait for disk I/O. The queue is
//! bounded and has an explicit priority policy:
//!
//! - `trace`/`debug`/`info` are low priority. They may only occupy
//!   `capacity - reserve` slots, so a flood of those can never consume the
//!   slots reserved for `warn`/`error`.
//! - A low-priority message that does not fit is dropped and counted; the
//!   call returns `Ok(())` because backpressure drops are expected.
//! - A `warn`/`error` message that finds the whole queue full evicts the oldest
//!   queued low-priority entry and is still enqueued. If every slot is already
//!   `warn`/`error`, the incoming high-priority message is dropped, counted in
//!   `LogStats::dropped_high_priority`, and reported as an `Err` instead of
//!   being silently lost.
//!
//! The writer is the only thread that touches `app.log`, so entry order and
//! rotation stay FIFO. `flush` waits until every entry accepted before the call
//! has been written, and `shutdown` closes the queue, drains every queued entry,
//! and joins the writer; both are deterministic and used by tests and exit
//! paths.
//!
//! The implementation is split into focused submodules: `policy` owns log
//! levels, runtime switches, and gated macros; `redaction` owns secret scanning
//! and control escaping; `queue` owns the bounded priority queue, drop policy,
//! and statistics; `writer` owns line formatting, rotation, and file
//! permissions; `logger` owns the single background writer thread and its
//! lifecycle.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};
use tauri::{AppHandle, Manager};

mod logger;
mod policy;
mod queue;
mod redaction;
mod writer;

#[cfg(test)]
mod tests;

pub(crate) use logger::Logger;
use policy::global_policy;
#[allow(unused_imports)]
pub(crate) use policy::info_log;
#[allow(unused_imports)]
pub(crate) use policy::{
    debug_enabled, debug_log, debug_message, info_enabled, info_message, set_debug_enabled,
    set_info_enabled, Level, LogPolicy,
};
pub(crate) use queue::LogStats;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// Global logging service
// ---------------------------------------------------------------------------

static GLOBAL_LOGGER: OnceLock<Arc<Logger>> = OnceLock::new();
static INIT_LOCK: Mutex<()> = Mutex::new(());

/// Initialize the process-wide logger from the Tauri app log directory. Call
/// once from `lib.rs` setup before the first diagnostic/reset message. Later
/// calls are no-ops; if initialization failed, callers may retry.
pub(crate) fn init(app: &AppHandle) -> Result<(), String> {
    let directory = app
        .path()
        .app_log_dir()
        .map_err(|error| error.to_string())?;
    init_directory(directory)
}

fn init_directory(directory: PathBuf) -> Result<(), String> {
    if GLOBAL_LOGGER.get().is_some() {
        return Ok(());
    }
    let _guard = lock(&INIT_LOCK);
    if GLOBAL_LOGGER.get().is_some() {
        return Ok(());
    }
    let logger = Arc::new(Logger::start(directory, global_policy().clone())?);
    let _ = GLOBAL_LOGGER.set(logger);
    Ok(())
}

fn global_logger(app: &AppHandle) -> Result<Arc<Logger>, String> {
    if let Some(logger) = GLOBAL_LOGGER.get() {
        return Ok(Arc::clone(logger));
    }
    // Lazy fallback in case a startup diagnostic runs before init; the
    // directory is still created only once, not per write.
    let directory = app
        .path()
        .app_log_dir()
        .map_err(|error| error.to_string())?;
    init_directory(directory)?;
    GLOBAL_LOGGER
        .get()
        .map(Arc::clone)
        .ok_or_else(|| "logging service is not initialized".to_string())
}

/// Compatibility entry point used by `system::write_message` and all existing
/// call sites. It validates the level and enqueues without waiting for disk.
pub(crate) fn write_message(app: &AppHandle, level: &str, message: &str) -> Result<(), String> {
    let level = Level::parse(level).ok_or_else(|| "unsupported log level".to_string())?;
    let logger = global_logger(app)?;
    logger.log(level, message)
}

/// Wait until every entry accepted before this call is written. Returns the
/// writer's latest error, if any.
pub(crate) fn flush() -> Result<(), String> {
    match GLOBAL_LOGGER.get() {
        Some(logger) => logger.flush(),
        None => Ok(()),
    }
}

/// Deterministically drain and stop the global writer. Idempotent; called from
/// every process exit path.
pub(crate) fn shutdown() {
    if let Some(logger) = GLOBAL_LOGGER.get() {
        logger.shutdown();
    }
}

/// Global queue/backpressure counters; `None` until the service is initialized.
#[allow(dead_code)]
pub(crate) fn stats() -> Option<LogStats> {
    GLOBAL_LOGGER.get().map(|logger| logger.stats())
}
