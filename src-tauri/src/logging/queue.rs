//! Bounded entry queue, priority reserve, drop policy, and statistics.

use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
};

use super::{lock, policy::Level};

pub(super) const MAX_MESSAGE_CHARS: usize = 32 * 1024;
// Admit every UTF-8 message that fits the character limit. With 1024 slots
// the queue retains at most 128 MiB of message bytes, excluding metadata.
pub(super) const MAX_ENTRY_BYTES: usize = MAX_MESSAGE_CHARS * 4;
/// Maximum number of entries waiting for the writer.
const QUEUE_CAPACITY: usize = 1024;
/// Slots that low-priority entries (`trace`/`debug`/`info`) may not occupy.
const HIGH_PRIORITY_RESERVE: usize = 128;

#[derive(Debug)]
pub(super) struct Entry {
    pub(super) seq: u64,
    pub(super) timestamp_ms: u128,
    pub(super) level: Level,
    pub(super) message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueueLimits {
    pub(super) capacity: usize,
    pub(super) reserve: usize,
}

impl QueueLimits {
    pub(super) const DEFAULT: Self = Self {
        capacity: QUEUE_CAPACITY,
        reserve: HIGH_PRIORITY_RESERVE,
    };

    const fn low_limit(self) -> usize {
        self.capacity - self.reserve
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EnqueueOutcome {
    Queued,
    DroppedLowPriority,
    DroppedHighPriority,
    Closed,
}

pub(super) struct QueueState {
    pub(super) entries: VecDeque<Entry>,
    pub(super) low_count: usize,
    pub(super) high_count: usize,
    pub(super) next_seq: u64,
    pub(super) written_seq: u64,
    pub(super) enqueued: u64,
    pub(super) written: u64,
    pub(super) dropped_low_priority: u64,
    pub(super) dropped_high_priority: u64,
    pub(super) write_errors: u64,
    pub(super) last_error: Option<String>,
    pub(super) closing: bool,
    pub(super) worker_exited: bool,
    #[cfg(test)]
    pub(super) paused: bool,
}

impl QueueState {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            low_count: 0,
            high_count: 0,
            next_seq: 1,
            written_seq: 0,
            enqueued: 0,
            written: 0,
            dropped_low_priority: 0,
            dropped_high_priority: 0,
            write_errors: 0,
            last_error: None,
            closing: false,
            worker_exited: false,
            #[cfg(test)]
            paused: false,
        }
    }
}

pub(super) struct Queue {
    limits: QueueLimits,
    pub(super) state: Mutex<QueueState>,
    pub(super) wake: Condvar,
    progress: Condvar,
}

impl Queue {
    pub(super) fn new(limits: QueueLimits) -> Self {
        debug_assert!(limits.capacity > 1);
        debug_assert!(limits.reserve < limits.capacity);
        Self {
            limits,
            state: Mutex::new(QueueState::new()),
            wake: Condvar::new(),
            progress: Condvar::new(),
        }
    }

    pub(super) fn push(&self, mut entry: Entry) -> EnqueueOutcome {
        let high_priority = entry.level.is_high_priority();
        let mut state = lock(&self.state);
        if state.closing {
            return EnqueueOutcome::Closed;
        }
        if !high_priority && state.low_count >= self.limits.low_limit() {
            state.dropped_low_priority += 1;
            return EnqueueOutcome::DroppedLowPriority;
        }
        if state.entries.len() >= self.limits.capacity {
            if high_priority {
                let Some(index) = state
                    .entries
                    .iter()
                    .position(|queued| !queued.level.is_high_priority())
                else {
                    state.dropped_high_priority += 1;
                    return EnqueueOutcome::DroppedHighPriority;
                };
                state.entries.remove(index);
                state.low_count -= 1;
                state.dropped_low_priority += 1;
            } else {
                state.dropped_low_priority += 1;
                return EnqueueOutcome::DroppedLowPriority;
            }
        }
        entry.seq = state.next_seq;
        state.next_seq += 1;
        if high_priority {
            state.high_count += 1;
        } else {
            state.low_count += 1;
        }
        state.entries.push_back(entry);
        state.enqueued += 1;
        drop(state);
        self.wake.notify_one();
        EnqueueOutcome::Queued
    }

    pub(super) fn pop_or_wait(&self) -> Option<Entry> {
        let mut state = lock(&self.state);
        loop {
            #[cfg(test)]
            let paused = state.paused && !state.closing;
            #[cfg(not(test))]
            let paused = false;
            if !paused {
                if let Some(entry) = state.entries.pop_front() {
                    if entry.level.is_high_priority() {
                        state.high_count -= 1;
                    } else {
                        state.low_count -= 1;
                    }
                    return Some(entry);
                }
            }
            if state.closing && state.entries.is_empty() {
                state.worker_exited = true;
                drop(state);
                self.progress.notify_all();
                return None;
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(super) fn complete(&self, seq: u64, result: Result<(), String>) {
        let mut state = lock(&self.state);
        state.written_seq = state.written_seq.max(seq);
        state.written += 1;
        if let Err(error) = result {
            state.write_errors += 1;
            state.last_error = Some(error);
        }
        drop(state);
        self.progress.notify_all();
    }

    pub(super) fn close(&self) {
        let mut state = lock(&self.state);
        state.closing = true;
        drop(state);
        self.wake.notify_all();
    }

    pub(super) fn mark_worker_exited(&self) {
        let mut state = lock(&self.state);
        if state.worker_exited {
            return;
        }
        state.worker_exited = true;
        drop(state);
        self.progress.notify_all();
    }

    pub(super) fn wait_worker_exited(&self) {
        let mut state = lock(&self.state);
        while !state.worker_exited {
            state = self
                .progress
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Wait until every entry accepted before this call has been handed to the
    /// writer and written (or failed). Returns the latest write error, if any.
    pub(super) fn flush(&self) -> Result<(), String> {
        let mut state = lock(&self.state);
        // Sequence numbers are assigned only to accepted entries and increase
        // monotonically; the single FIFO writer therefore completes them in
        // sequence. Dropped entries never consume a sequence number.
        let target = state.next_seq.saturating_sub(1);
        loop {
            if state.written_seq >= target {
                if state.write_errors > 0 {
                    return Err(state
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "log write failed".to_string()));
                }
                return Ok(());
            }
            if state.worker_exited {
                return Err(state
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "log worker stopped".to_string()));
            }
            state = self
                .progress
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(super) fn snapshot(&self, filtered: u64) -> LogStats {
        let state = lock(&self.state);
        LogStats {
            queued: state.enqueued,
            written: state.written,
            pending: state.entries.len(),
            dropped_low_priority: state.dropped_low_priority,
            dropped_high_priority: state.dropped_high_priority,
            filtered,
            write_errors: state.write_errors,
        }
    }
}

/// Observability for the explicit backpressure policy. `pending` is the number
/// of entries currently waiting; `filtered` counts messages skipped by policy
/// (for example debug logs in a release build).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LogStats {
    pub(crate) queued: u64,
    pub(crate) written: u64,
    pub(crate) pending: usize,
    pub(crate) dropped_low_priority: u64,
    pub(crate) dropped_high_priority: u64,
    pub(crate) filtered: u64,
    pub(crate) write_errors: u64,
}
