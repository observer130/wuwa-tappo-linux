//! Logger state, the single background writer thread, and lifecycle operations.

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{
    lock,
    policy::{Level, LogPolicy},
    queue::{EnqueueOutcome, Entry, LogStats, Queue, QueueLimits, MAX_ENTRY_BYTES},
    writer::{prepare_directory, write_entry},
};

pub(crate) struct Logger {
    policy: LogPolicy,
    queue: Arc<Queue>,
    worker: Mutex<Option<JoinHandle<()>>>,
    filtered: AtomicU64,
}

impl Logger {
    /// Create the log directory with private permissions once, then start the
    /// single writer thread.
    pub(crate) fn start(directory: PathBuf, policy: LogPolicy) -> Result<Self, String> {
        Self::start_with_limits(directory, policy, QueueLimits::DEFAULT)
    }

    pub(super) fn start_with_limits(
        directory: PathBuf,
        policy: LogPolicy,
        limits: QueueLimits,
    ) -> Result<Self, String> {
        prepare_directory(&directory)?;
        let queue = Arc::new(Queue::new(limits));
        let worker_queue = Arc::clone(&queue);
        let worker_directory = directory;
        let worker = thread::Builder::new()
            .name("wuwa-log-writer".to_string())
            .spawn(move || {
                struct ExitGuard(Arc<Queue>);
                impl Drop for ExitGuard {
                    fn drop(&mut self) {
                        self.0.mark_worker_exited();
                    }
                }
                let _exit = ExitGuard(Arc::clone(&worker_queue));
                while let Some(entry) = worker_queue.pop_or_wait() {
                    let result = write_entry(&worker_directory, &entry);
                    worker_queue.complete(entry.seq, result);
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            policy,
            queue,
            worker: Mutex::new(Some(worker)),
            filtered: AtomicU64::new(0),
        })
    }

    /// Enqueue a message without waiting for file I/O. Returns an error only for
    /// a dropped high-priority message or a closed logger.
    pub(crate) fn log(&self, level: Level, message: &str) -> Result<(), String> {
        if !self.policy.allows(level) {
            self.filtered.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_millis();
        // Never truncate raw credentials: a cut can remove the delimiter
        // needed by the writer's redactor (e.g. the @ in URL userinfo).
        let message = if message.len() > MAX_ENTRY_BYTES {
            "[oversized log message omitted]"
        } else {
            message
        };
        let entry = Entry {
            seq: 0,
            timestamp_ms,
            level,
            message: message.to_owned(),
        };
        match self.queue.push(entry) {
            EnqueueOutcome::Queued | EnqueueOutcome::DroppedLowPriority => Ok(()),
            EnqueueOutcome::DroppedHighPriority => {
                Err("log queue is full; dropped high-priority message".to_string())
            }
            EnqueueOutcome::Closed => Err("logging service is shut down".to_string()),
        }
    }

    pub(crate) fn flush(&self) -> Result<(), String> {
        self.queue.flush()
    }

    /// Close the queue, drain every accepted entry, and join the writer. Safe
    /// to call more than once and from the exit path after earlier shutdown
    /// work has emitted its final log lines.
    pub(crate) fn shutdown(&self) {
        self.queue.close();
        let handle = lock(&self.worker).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        } else {
            self.queue.wait_worker_exited();
        }
    }

    pub(crate) fn stats(&self) -> LogStats {
        self.queue.snapshot(self.filtered.load(Ordering::Relaxed))
    }

    /// Test hook: stop the writer from draining the queue so backpressure can
    /// be observed deterministically. `shutdown` ignores the pause and drains.
    #[cfg(test)]
    pub(super) fn pause_worker(&self) {
        let mut state = lock(&self.queue.state);
        state.paused = true;
    }

    #[cfg(test)]
    pub(super) fn resume_worker(&self) {
        let mut state = lock(&self.queue.state);
        state.paused = false;
        drop(state);
        self.queue.wake.notify_all();
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.shutdown();
    }
}
