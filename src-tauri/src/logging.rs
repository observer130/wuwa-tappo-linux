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

use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MESSAGE_CHARS: usize = 32 * 1024;
// Admit every UTF-8 message that fits the character limit. With 1024 slots
// the queue retains at most 128 MiB of message bytes, excluding metadata.
const MAX_ENTRY_BYTES: usize = MAX_MESSAGE_CHARS * 4;
/// Maximum number of entries waiting for the writer.
const QUEUE_CAPACITY: usize = 1024;
/// Slots that low-priority entries (`trace`/`debug`/`info`) may not occupy.
const HIGH_PRIORITY_RESERVE: usize = 128;
const LOG_FILE_NAME: &str = "app.log";
const ROTATED_LOG_FILE_NAME: &str = "app.log.1";

// ---------------------------------------------------------------------------
// Log levels and policy
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "trace" => Some(Self::Trace),
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub(crate) fn is_high_priority(self) -> bool {
        matches!(self, Self::Warn | Self::Error)
    }
}

struct PolicyState {
    debug: AtomicBool,
    info: AtomicBool,
}

/// Runtime switches for verbose log levels. `trace`/`debug` share the debug
/// switch; `warn`/`error` are never filtered, only bounded by the queue.
#[derive(Clone)]
pub(crate) struct LogPolicy {
    state: Arc<PolicyState>,
}

impl LogPolicy {
    pub(crate) fn new(debug_enabled: bool, info_enabled: bool) -> Self {
        Self {
            state: Arc::new(PolicyState {
                debug: AtomicBool::new(debug_enabled),
                info: AtomicBool::new(info_enabled),
            }),
        }
    }

    /// Default policy for a build profile: per-event debug logs are disabled in
    /// release builds and available in debug builds; info logs stay enabled.
    pub(crate) fn default_for_build(debug_build: bool) -> Self {
        Self::new(debug_build, true)
    }

    pub(crate) fn debug_enabled(&self) -> bool {
        self.state.debug.load(Ordering::Relaxed)
    }

    pub(crate) fn info_enabled(&self) -> bool {
        self.state.info.load(Ordering::Relaxed)
    }

    #[allow(dead_code)] // Runtime switch used by integration tests and callers.
    pub(crate) fn set_debug_enabled(&self, enabled: bool) {
        self.state.debug.store(enabled, Ordering::Relaxed);
    }

    #[allow(dead_code)] // Runtime switch used by integration tests and callers.
    pub(crate) fn set_info_enabled(&self, enabled: bool) {
        self.state.info.store(enabled, Ordering::Relaxed);
    }

    fn allows(&self, level: Level) -> bool {
        match level {
            Level::Trace | Level::Debug => self.debug_enabled(),
            Level::Info => self.info_enabled(),
            Level::Warn | Level::Error => true,
        }
    }
}

static GLOBAL_POLICY: OnceLock<LogPolicy> = OnceLock::new();

fn global_policy() -> &'static LogPolicy {
    GLOBAL_POLICY.get_or_init(|| LogPolicy::default_for_build(cfg!(debug_assertions)))
}

/// Whether per-event debug logs (for example `[MOUSE]` coordinates) may be
/// formatted and enqueued. Hot paths must check this before `format!`; the
/// `debug_log!` macro does that.
pub(crate) fn debug_enabled() -> bool {
    global_policy().debug_enabled()
}

/// Whether `info` messages are accepted. `warn`/`error` are always accepted.
#[allow(dead_code)] // Public gate for callers that want to skip formatting.
pub(crate) fn info_enabled() -> bool {
    global_policy().info_enabled()
}

#[allow(dead_code)] // Public runtime switch for verbose logging.
pub(crate) fn set_debug_enabled(enabled: bool) {
    global_policy().set_debug_enabled(enabled);
}

#[allow(dead_code)] // Public runtime switch for info logging.
pub(crate) fn set_info_enabled(enabled: bool) {
    global_policy().set_info_enabled(enabled);
}

/// Format and enqueue a debug message only when debug logging is enabled. Use
/// this for rare debug messages whose formatting is already cheap.
pub(crate) fn debug_message(app: &AppHandle, message: &str) -> Result<(), String> {
    if !debug_enabled() {
        return Ok(());
    }
    write_message(app, "debug", message)
}

/// Format and enqueue an info message only when info logging is enabled.
#[allow(dead_code)] // Public API for info-gated call sites.
pub(crate) fn info_message(app: &AppHandle, message: &str) -> Result<(), String> {
    if !info_enabled() {
        return Ok(());
    }
    write_message(app, "info", message)
}

/// Gated debug log for hot paths: the arguments are only formatted when debug
/// logging is enabled, so release builds do not pay for coordinate formatting
/// or queue entries.
///
/// ```ignore
/// crate::logging::debug_log!(
///     &app,
///     "[MOUSE] {button} {action} css=({:.0},{:.0}) aux={auxiliary}",
///     css_x,
///     css_y
/// );
/// ```
macro_rules! debug_log {
    ($app:expr, $($arg:tt)*) => {{
        if $crate::logging::debug_enabled() {
            let _ = $crate::logging::debug_message($app, &format!($($arg)*));
        }
    }};
}

/// Gated info log; mirrors `debug_log!` for configurable info output.
#[allow(unused_macros)]
macro_rules! info_log {
    ($app:expr, $($arg:tt)*) => {{
        if $crate::logging::info_enabled() {
            let _ = $crate::logging::info_message($app, &format!($($arg)*));
        }
    }};
}

pub(crate) use debug_log;
#[allow(unused_imports)]
pub(crate) use info_log;

// ---------------------------------------------------------------------------
// Redaction and formatting (moved from system.rs; tests preserved)
// ---------------------------------------------------------------------------

fn is_secret_separator(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'=' | b':' | b'"' | b'\'')
}

fn is_value_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'"' | b'\'' | b'&' | b';' | b',' | b'}' | b'>' | b'\\'
        )
}

fn is_url_userinfo_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'%'
                | b'!'
                | b'$'
                | b'&'
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
        )
}

fn scan_quoted(bytes: &[u8], start: usize) -> (usize, bool) {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if index + 1 < bytes.len() => index += 2,
            byte if byte == quote => return (index + 1, true),
            b'\r' | b'\n' => return (index, false),
            _ => index += 1,
        }
    }
    (bytes.len(), false)
}

fn quoted_header_value_range(bytes: &[u8], value_start: usize) -> Option<(usize, usize)> {
    let quote = *bytes.get(value_start)?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let (after_quote, closed) = scan_quoted(bytes, value_start);
    if !closed {
        return Some((value_start + 1, after_quote));
    }
    let mut probe = after_quote;
    while matches!(bytes.get(probe), Some(b' ' | b'\t')) {
        probe += 1;
    }
    if matches!(bytes.get(probe), Some(b';' | b'=')) {
        return None;
    }
    Some((value_start + 1, after_quote - 1))
}

fn header_value_start(bytes: &[u8], key_end: usize) -> Option<usize> {
    let mut index = key_end;
    while matches!(bytes.get(index), Some(b' ' | b'\t' | b'"' | b'\'')) {
        index += 1;
    }
    if !matches!(bytes.get(index), Some(b':' | b'=')) {
        return None;
    }
    index += 1;
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    Some(index)
}

fn scan_cookie_header_value(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut last_content = start;
    let mut separator_before = true;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' | b'\n' | b',' | b'}' | b']' | b'>' => break,
            b';' | b'=' => {
                index += 1;
                last_content = index;
                separator_before = true;
            }
            b'"' | b'\'' if separator_before => {
                let (next, closed) = scan_quoted(bytes, index);
                if closed {
                    index = next;
                    last_content = index;
                    separator_before = false;
                } else {
                    last_content = next;
                    break;
                }
            }
            b'"' | b'\'' => break,
            b' ' | b'\t' => {
                let mut probe = index;
                while matches!(bytes.get(probe), Some(b' ' | b'\t')) {
                    probe += 1;
                }
                let continues = separator_before || matches!(bytes.get(probe), Some(b';' | b'='));
                if probe >= bytes.len() || !continues {
                    break;
                }
                index = probe;
            }
            _ => {
                index += 1;
                last_content = index;
                separator_before = false;
            }
        }
    }
    last_content
}

fn scan_authorization_header_value(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut last_content = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            index += 1;
            last_content = index;
        } else {
            break;
        }
    }
    let mut allow_space = true;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' | b'\n' | b'}' | b']' | b'>' => break,
            b',' | b';' | b'=' => {
                index += 1;
                last_content = index;
                allow_space = true;
            }
            b'"' | b'\'' => {
                let (next, closed) = scan_quoted(bytes, index);
                if closed {
                    index = next;
                    last_content = index;
                    allow_space = false;
                } else {
                    last_content = next;
                    break;
                }
            }
            b' ' | b'\t' => {
                let mut probe = index;
                while matches!(bytes.get(probe), Some(b' ' | b'\t')) {
                    probe += 1;
                }
                let continues = allow_space || matches!(bytes.get(probe), Some(b',' | b';' | b'='));
                if probe >= bytes.len() || !continues {
                    break;
                }
                index = probe;
            }
            _ => {
                index += 1;
                last_content = index;
                allow_space = false;
            }
        }
    }
    last_content
}

fn redact(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let bytes = message.as_bytes();
    let mut ranges = Vec::new();
    for scheme in ["https://", "http://", "wss://", "ws://", "wuwa-buddy://"] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(scheme) {
            let start = from + offset;
            let authority_start = start + scheme.len();
            let mut probe = authority_start;
            let mut last_at = None;
            while probe < bytes.len() {
                let byte = bytes[probe];
                if byte == b'@' {
                    last_at = Some(probe);
                } else if !is_url_userinfo_byte(byte) {
                    break;
                }
                probe += 1;
            }
            if let Some(at) = last_at {
                if at > authority_start {
                    ranges.push((authority_start, at));
                }
            }
            let end = bytes[start..]
                .iter()
                .position(|byte| is_value_terminator(*byte) && *byte != b'&')
                .map_or(bytes.len(), |offset| start + offset);
            if let Some(offset) = bytes[start..end]
                .iter()
                .position(|b| matches!(b, b'?' | b'#'))
            {
                ranges.push((start + offset, end));
            }
            from = end.max(start + scheme.len());
        }
    }
    for key in ["cookie", "set-cookie", "authorization"] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(key) {
            let start = from + offset;
            let key_end = start + key.len();
            from = key_end;
            if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
                continue;
            }
            if key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric() || bytes[key_end] == b'_')
            {
                continue;
            }
            let Some(value_start) = header_value_start(bytes, key_end) else {
                continue;
            };
            if value_start >= bytes.len() {
                continue;
            }
            if let Some((redact_start, redact_end)) = quoted_header_value_range(bytes, value_start)
            {
                if redact_end > redact_start {
                    ranges.push((redact_start, redact_end));
                }
                continue;
            }
            let end = if key == "authorization" {
                scan_authorization_header_value(bytes, value_start)
            } else {
                scan_cookie_header_value(bytes, value_start)
            };
            if end > value_start {
                ranges.push((value_start, end));
            }
        }
    }
    for key in [
        "access_token",
        "accesstoken",
        "refresh_token",
        "refreshtoken",
        "kuro_infotoken",
        "infotoken",
        "authorization",
        "cookie",
        "set-cookie",
        "password",
        "passwd",
        "token",
    ] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(key) {
            let start = from + offset;
            let key_end = start + key.len();
            from = key_end;
            if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
                continue;
            }
            if key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric() || bytes[key_end] == b'_')
            {
                continue;
            }
            let mut value_start = key_end;
            let mut separator_seen = false;
            while value_start < bytes.len() && is_secret_separator(bytes[value_start]) {
                separator_seen |= matches!(bytes[value_start], b'=' | b':');
                value_start += 1;
            }
            if !separator_seen {
                continue;
            }
            let value_end = bytes[value_start..]
                .iter()
                .position(|byte| is_value_terminator(*byte))
                .map_or(bytes.len(), |offset| value_start + offset);
            if value_end > value_start {
                ranges.push((value_start, value_end));
            }
        }
    }
    let mut from = 0;
    while let Some(offset) = lower[from..].find("bearer ") {
        let start = from + offset + "bearer ".len();
        let end = bytes[start..]
            .iter()
            .position(|byte| is_value_terminator(*byte))
            .map_or(bytes.len(), |offset| start + offset);
        if end > start {
            ranges.push((start, end));
        }
        from = end.max(start);
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    let mut safe = String::with_capacity(message.len());
    let mut cursor = 0;
    for (start, end) in merged {
        safe.push_str(&message[cursor..start]);
        safe.push_str("[REDACTED]");
        cursor = end;
    }
    safe.push_str(&message[cursor..]);
    escape_control_chars(&safe)
}

/// Escape CR/LF and every other control character so one message always stays
/// on one log line and cannot inject terminal escapes or NUL bytes. Standard
/// escapes (`\r`, `\n`, `\t`, `\u{..}`) match the wording the old writer used
/// for line breaks.
fn escape_control_chars(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}

fn format_entry(entry: &Entry) -> String {
    let safe = redact(&entry.message);
    let safe: String = safe.chars().take(MAX_MESSAGE_CHARS).collect();
    format!("{} {} {}\n", entry.timestamp_ms, entry.level.as_str(), safe)
}

/// Append one already-formatted line, rotating the current file to
/// `app.log.1` first when the result would exceed `max_bytes`. The worker is
/// the only caller, so the metadata check and rename happen under a single
/// writer and cannot race with another logger writer.
fn append_log_line(directory: &Path, line: &str, max_bytes: u64) -> Result<(), String> {
    let path = directory.join(LOG_FILE_NAME);
    match fs::metadata(&path) {
        Ok(metadata) if metadata.len() + line.len() as u64 > max_bytes => {
            fs::rename(&path, directory.join(ROTATED_LOG_FILE_NAME))
                .map_err(|error| error.to_string())?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Bounded queue and single writer
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Entry {
    seq: u64,
    timestamp_ms: u128,
    level: Level,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueueLimits {
    capacity: usize,
    reserve: usize,
}

impl QueueLimits {
    const DEFAULT: Self = Self {
        capacity: QUEUE_CAPACITY,
        reserve: HIGH_PRIORITY_RESERVE,
    };

    const fn low_limit(self) -> usize {
        self.capacity - self.reserve
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnqueueOutcome {
    Queued,
    DroppedLowPriority,
    DroppedHighPriority,
    Closed,
}

struct QueueState {
    entries: VecDeque<Entry>,
    low_count: usize,
    high_count: usize,
    next_seq: u64,
    written_seq: u64,
    enqueued: u64,
    written: u64,
    dropped_low_priority: u64,
    dropped_high_priority: u64,
    write_errors: u64,
    last_error: Option<String>,
    closing: bool,
    worker_exited: bool,
    #[cfg(test)]
    paused: bool,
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

struct Queue {
    limits: QueueLimits,
    state: Mutex<QueueState>,
    wake: Condvar,
    progress: Condvar,
}

impl Queue {
    fn new(limits: QueueLimits) -> Self {
        debug_assert!(limits.capacity > 1);
        debug_assert!(limits.reserve < limits.capacity);
        Self {
            limits,
            state: Mutex::new(QueueState::new()),
            wake: Condvar::new(),
            progress: Condvar::new(),
        }
    }

    fn push(&self, mut entry: Entry) -> EnqueueOutcome {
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

    fn pop_or_wait(&self) -> Option<Entry> {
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

    fn complete(&self, seq: u64, result: Result<(), String>) {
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

    fn close(&self) {
        let mut state = lock(&self.state);
        state.closing = true;
        drop(state);
        self.wake.notify_all();
    }

    fn mark_worker_exited(&self) {
        let mut state = lock(&self.state);
        if state.worker_exited {
            return;
        }
        state.worker_exited = true;
        drop(state);
        self.progress.notify_all();
    }

    fn wait_worker_exited(&self) {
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
    fn flush(&self) -> Result<(), String> {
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

    fn snapshot(&self, filtered: u64) -> LogStats {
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

// ---------------------------------------------------------------------------
// Logger
// ---------------------------------------------------------------------------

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

    fn start_with_limits(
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
    fn pause_worker(&self) {
        let mut state = lock(&self.queue.state);
        state.paused = true;
    }

    #[cfg(test)]
    fn resume_worker(&self) {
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

fn prepare_directory(directory: &Path) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Run once at initialization, never on the hot path or per write.
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        for name in [LOG_FILE_NAME, ROTATED_LOG_FILE_NAME] {
            let path = directory.join(name);
            match fs::metadata(&path) {
                Ok(metadata) => {
                    if metadata.permissions().mode() & 0o777 != 0o600 {
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                            .map_err(|error| error.to_string())?;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(())
}

fn write_entry(directory: &Path, entry: &Entry) -> Result<(), String> {
    let line = format_entry(entry);
    append_log_line(directory, &line, MAX_LOG_BYTES)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "wuwa-logging-test-{}-{}-{}",
            std::process::id(),
            label,
            unique
        ))
    }

    struct TempDir {
        root: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let root = temp_root(label);
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn log_dir(&self) -> PathBuf {
            self.root.join("logs")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn entry(level: Level, message: &str) -> Entry {
        Entry {
            seq: 0,
            timestamp_ms: 1,
            level,
            message: message.to_string(),
        }
    }

    // ---- redaction tests moved from system.rs (original assertions kept) ----

    #[test]
    fn redaction_covers_camel_case_credentials_and_websocket_queries() {
        let safe = redact(
            "accessToken=abc-123 refreshToken: def-456 Cookie: kuro_infoToken=ghi-789 \
             wss://host/socket.io/?token=jkl-012&roomNo=42",
        );
        for secret in ["abc-123", "def-456", "ghi-789", "jkl-012"] {
            assert!(!safe.contains(secret), "{secret} leaked: {safe}");
        }
        assert!(safe.contains("[REDACTED]"));
    }

    #[test]
    fn redaction_keeps_url_paths_and_benign_words() {
        let safe = redact("GET https://example.com/path?secret=1 tokenization is fine");
        assert!(safe.contains("https://example.com/path"));
        assert!(safe.contains("[REDACTED]"));
        assert!(!safe.contains("secret=1"));
        assert!(safe.contains("tokenization is fine"));
    }

    #[test]
    fn redaction_escapes_line_breaks() {
        assert_eq!(redact("a\nb"), "a\\nb");
    }

    #[test]
    fn redaction_escapes_other_control_characters() {
        let safe = redact("a\r\n\u{1b}[31m\u{0}\tb");
        assert_eq!(safe, "a\\r\\n\\u{1b}[31m\\u{0}\\tb");
        assert!(!safe.contains('\u{1b}'));
        assert!(!safe.contains('\u{0}'));
        assert!(!safe.contains('\r'));
        assert!(!safe.contains('\n'));
    }

    #[test]
    fn redaction_covers_multi_value_and_quoted_cookies() {
        let cases = [
            ("Cookie: a=FAKE_A; sid=FAKE_B", &["FAKE_A", "FAKE_B"][..]),
            (
                "Set-Cookie: session=FAKE_C; Path=/; HttpOnly; Secure",
                &["FAKE_C"][..],
            ),
            (
                "cookie:\t first = \"FAKE_D; value\" ;  second='FAKE_E'",
                &["FAKE_D", "FAKE_E"][..],
            ),
            (
                "\"cookie\": \"a=FAKE_F; sid=FAKE_G\", \"safe\": \"visible\"",
                &["FAKE_F", "FAKE_G"][..],
            ),
            ("Cookie: \"FAKE_H\"; sid=FAKE_I", &["FAKE_H", "FAKE_I"][..]),
        ];
        for (input, secrets) in cases {
            let safe = redact(input);
            for secret in secrets {
                assert!(!safe.contains(secret), "{secret} leaked: {safe}");
            }
            assert!(safe.contains("[REDACTED]"), "{safe}");
        }
        assert_eq!(
            redact("Cookie: a=FAKE_A; sid=FAKE_B next=visible"),
            "Cookie: [REDACTED] next=visible"
        );
        assert_eq!(
            redact("\"cookie\": \"a=FAKE_F; sid=FAKE_G\", \"safe\": \"visible\""),
            "\"cookie\": \"[REDACTED]\", \"safe\": \"visible\""
        );
    }

    #[test]
    fn redaction_covers_authorization_schemes() {
        let cases = [
            ("Authorization: Basic FAKE_BASIC", &["FAKE_BASIC"][..]),
            (
                "authorization: Bearer FAKE_BEARER",
                &["FAKE_BEARER"][..],
            ),
            (
                "Authorization: Digest username=\"FAKE_USER\", realm=\"FAKE_REALM\", response=\"FAKE_RESP\"",
                &["FAKE_USER", "FAKE_REALM", "FAKE_RESP"][..],
            ),
            (
                "Proxy-Authorization: Token FAKE_TOKEN",
                &["FAKE_TOKEN"][..],
            ),
            (
                "Authorization: Negotiate FAKE_NEG==",
                &["FAKE_NEG"][..],
            ),
            (
                "\"authorization\":\"Basic FAKE_JSON\",\"safe\":\"visible\"",
                &["FAKE_JSON"][..],
            ),
        ];
        for (input, secrets) in cases {
            let safe = redact(input);
            for secret in secrets {
                assert!(!safe.contains(secret), "{secret} leaked: {safe}");
            }
            assert!(safe.contains("[REDACTED]"), "{safe}");
        }
        assert_eq!(
            redact("Authorization: Basic   FAKE_SPACE next=visible"),
            "Authorization: [REDACTED] next=visible"
        );
        assert_eq!(
            redact("\"authorization\":\"Basic FAKE_JSON\",\"safe\":\"visible\""),
            "\"authorization\":\"[REDACTED]\",\"safe\":\"visible\""
        );
    }

    #[test]
    fn redaction_covers_url_userinfo() {
        let safe = redact(
            "GET https://user:FAKE_PASS@example.com/path?token=FAKE_Q \
             https://FAKE_USER@example.com wss://FAKE_WS@host/socket",
        );
        for secret in ["user:FAKE_PASS", "FAKE_Q", "FAKE_USER", "FAKE_WS"] {
            assert!(!safe.contains(secret), "{secret} leaked: {safe}");
        }
        assert!(safe.contains("https://[REDACTED]@example.com/path"));
        assert!(safe.contains("https://[REDACTED]@example.com "));
        assert!(safe.contains("wss://[REDACTED]@host/socket"));
        assert_eq!(
            redact("See \"https://user:FAKE@example.com/path\""),
            "See \"https://[REDACTED]@example.com/path\""
        );
        assert_eq!(
            redact("https://user:p@ss@example.com/path"),
            "https://[REDACTED]@example.com/path"
        );
    }

    // ---- format, length, permissions, rotation ----

    #[test]
    fn logger_formats_timestamp_level_and_escapes_newlines() {
        let temp = TempDir::new("format");
        let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
        logger.log(Level::Info, "hello\nworld").unwrap();
        logger.log(Level::Error, "second").unwrap();
        logger.flush().unwrap();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        assert_eq!(text.matches('\n').count(), 2, "{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        for (line, expected_level) in lines.iter().zip(["info", "error"]) {
            let (timestamp, rest) = line.split_once(' ').unwrap();
            assert!(timestamp.parse::<u128>().is_ok(), "{line}");
            let (level, message) = rest.split_once(' ').unwrap();
            assert_eq!(level, expected_level);
            assert!(!message.is_empty());
        }
        assert!(lines[0].ends_with(" info hello\\nworld"));
    }

    #[test]
    fn oversized_messages_keep_priority_but_never_log_a_raw_prefix() {
        let temp = TempDir::new("oversized");
        let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
        let exact = "😀".repeat(MAX_MESSAGE_CHARS);
        assert_eq!(exact.len(), MAX_ENTRY_BYTES);
        logger.log(Level::Info, &exact).unwrap();
        let oversized = format!("https://FAKE:{}@example.org", exact);
        logger.log(Level::Error, &oversized).unwrap();
        logger.flush().unwrap();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        assert!(text.contains(&exact));
        assert!(text.ends_with(" error [oversized log message omitted]\n"));
        assert!(!text.contains("FAKE"));
    }

    #[test]
    fn logger_truncates_messages_to_the_character_limit() {
        let message = "a".repeat(MAX_MESSAGE_CHARS + 128);
        let line = format_entry(&entry(Level::Info, &message));
        let body = line
            .split_once(' ')
            .and_then(|(_, rest)| rest.split_once(' '))
            .map(|(_, message)| message)
            .unwrap();
        let body = body.strip_suffix('\n').unwrap();
        assert_eq!(body.chars().count(), MAX_MESSAGE_CHARS);
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn log_directory_and_files_use_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new("permissions");
        let logs = temp.log_dir();
        fs::create_dir_all(&logs).unwrap();
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();
        let existing = logs.join(LOG_FILE_NAME);
        fs::write(&existing, "old\n").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o644)).unwrap();

        let logger = Logger::start(logs.clone(), LogPolicy::default_for_build(false)).unwrap();
        // Initialization already tightened an existing directory and log file,
        // before any entry was written.
        assert_eq!(
            fs::metadata(&logs).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
            0o600
        );

        logger.log(Level::Info, "hello").unwrap();
        logger.flush().unwrap();
        assert_eq!(
            fs::metadata(logs.join(LOG_FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn rotation_moves_current_file_to_app_log_1_at_the_size_limit() {
        let temp = TempDir::new("rotation");
        let logs = temp.log_dir();
        fs::create_dir_all(&logs).unwrap();
        prepare_directory(&logs).unwrap();

        let max_bytes = 20;
        append_log_line(&logs, "111 info first\n", max_bytes).unwrap();
        // 16 + 17 > 20: rotate before appending the second line.
        append_log_line(&logs, "222 info second\n", max_bytes).unwrap();
        assert_eq!(
            fs::read_to_string(logs.join(ROTATED_LOG_FILE_NAME)).unwrap(),
            "111 info first\n"
        );
        assert_eq!(
            fs::read_to_string(logs.join(LOG_FILE_NAME)).unwrap(),
            "222 info second\n"
        );

        // Fits in the current file (17 + 16 = 33 > 20 actually rotates again):
        // add a short line that fits, then verify a subsequent overflow rotates
        // the whole accumulated current file and replaces app.log.1.
        append_log_line(&logs, "3\n", max_bytes).unwrap();
        assert_eq!(
            fs::read_to_string(logs.join(LOG_FILE_NAME)).unwrap(),
            "222 info second\n3\n"
        );
        append_log_line(&logs, "4 info fourth\n", max_bytes).unwrap();
        assert_eq!(
            fs::read_to_string(logs.join(ROTATED_LOG_FILE_NAME)).unwrap(),
            "222 info second\n3\n"
        );
        assert_eq!(
            fs::read_to_string(logs.join(LOG_FILE_NAME)).unwrap(),
            "4 info fourth\n"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in [LOG_FILE_NAME, ROTATED_LOG_FILE_NAME] {
                assert_eq!(
                    fs::metadata(logs.join(name)).unwrap().permissions().mode() & 0o777,
                    0o600,
                    "{name}"
                );
            }
        }
    }

    // ---- queue policy and backpressure ----

    #[test]
    fn queue_full_drops_low_priority_and_keeps_high_priority() {
        let limits = QueueLimits {
            capacity: 8,
            reserve: 2,
        };
        let queue = Queue::new(limits);
        // Low-priority entries stop at capacity - reserve = 6.
        for index in 0..6 {
            assert_eq!(
                queue.push(entry(Level::Info, &format!("low-{index}"))),
                EnqueueOutcome::Queued
            );
        }
        assert_eq!(
            queue.push(entry(Level::Debug, "low-overflow")),
            EnqueueOutcome::DroppedLowPriority
        );
        let state = lock(&queue.state);
        assert_eq!(state.entries.len(), 6);
        assert_eq!(state.low_count, 6);
        assert_eq!(state.dropped_low_priority, 1);
        drop(state);

        // The reserved two slots accept warn/error even after the low flood.
        assert_eq!(
            queue.push(entry(Level::Warn, "warn-1")),
            EnqueueOutcome::Queued
        );
        assert_eq!(
            queue.push(entry(Level::Error, "error-1")),
            EnqueueOutcome::Queued
        );
        assert_eq!(lock(&queue.state).entries.len(), 8);

        // A full queue keeps the high-priority entry by evicting the oldest low
        // priority one instead of dropping the warning.
        assert_eq!(
            queue.push(entry(Level::Warn, "warn-2")),
            EnqueueOutcome::Queued
        );
        let state = lock(&queue.state);
        assert_eq!(state.entries.len(), 8);
        assert_eq!(state.high_count, 3);
        assert_eq!(state.low_count, 5);
        assert!(state
            .entries
            .iter()
            .any(|queued| queued.message == "warn-2"));
        assert!(!state.entries.iter().any(|queued| queued.message == "low-0"));
        assert_eq!(state.dropped_low_priority, 2);
        assert_eq!(state.dropped_high_priority, 0);
    }

    #[test]
    fn all_high_priority_full_queue_reports_instead_of_silent_loss() {
        let queue = Queue::new(QueueLimits {
            capacity: 2,
            reserve: 1,
        });
        assert_eq!(
            queue.push(entry(Level::Warn, "warn-1")),
            EnqueueOutcome::Queued
        );
        assert_eq!(
            queue.push(entry(Level::Error, "error-1")),
            EnqueueOutcome::Queued
        );
        assert_eq!(
            queue.push(entry(Level::Error, "error-2")),
            EnqueueOutcome::DroppedHighPriority
        );
        let state = lock(&queue.state);
        assert_eq!(state.dropped_high_priority, 1);
        assert_eq!(state.entries.len(), 2);
    }

    #[test]
    fn logger_backpressure_drops_low_priority_and_reports_high_priority_loss() {
        let temp = TempDir::new("backpressure");
        let logger = Logger::start_with_limits(
            temp.log_dir(),
            LogPolicy::default_for_build(true),
            QueueLimits {
                capacity: 4,
                reserve: 1,
            },
        )
        .unwrap();
        logger.pause_worker();

        // low_limit = 3
        for index in 0..3 {
            logger.log(Level::Info, &format!("low-{index}")).unwrap();
        }
        logger.log(Level::Info, "low-dropped").unwrap();
        assert_eq!(logger.stats().dropped_low_priority, 1);

        // Reserved slot plus eviction of the oldest low entry keep warnings.
        logger.log(Level::Warn, "warn-1").unwrap();
        logger.log(Level::Error, "error-1").unwrap();
        logger.log(Level::Warn, "warn-2").unwrap();
        let stats = logger.stats();
        assert_eq!(stats.pending, 4);
        assert_eq!(stats.dropped_low_priority, 3);
        assert_eq!(stats.dropped_high_priority, 0);

        // One low-priority entry is still queued; this evicts it, so the whole
        // queue is now high priority.
        logger.log(Level::Warn, "warn-3").unwrap();
        assert_eq!(logger.stats().dropped_low_priority, 4);

        // All four slots are now high priority; the next high-priority message
        // is not silently dropped: the call reports it and stats count it.
        assert!(logger.log(Level::Error, "error-dropped").is_err());
        assert_eq!(logger.stats().dropped_high_priority, 1);

        logger.resume_worker();
        logger.flush().unwrap();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        let messages: Vec<&str> = text
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .map(|rest| rest.split_once(' ').unwrap().1)
            .collect();
        assert_eq!(messages, ["warn-1", "error-1", "warn-2", "warn-3"]);
    }

    // ---- ordering, flush, shutdown, policy ----

    #[test]
    fn background_writer_preserves_fifo_order() {
        let temp = TempDir::new("order");
        let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(true)).unwrap();
        let levels = [
            Level::Debug,
            Level::Info,
            Level::Warn,
            Level::Error,
            Level::Trace,
        ];
        for index in 0..64 {
            logger
                .log(levels[index % levels.len()], &format!("entry-{index:03}"))
                .unwrap();
        }
        logger.flush().unwrap();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        let messages: Vec<&str> = text
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .map(|rest| rest.split_once(' ').unwrap().1)
            .collect();
        let expected: Vec<String> = (0..64).map(|index| format!("entry-{index:03}")).collect();
        assert_eq!(
            messages,
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
    }

    #[test]
    fn flush_waits_until_paused_writer_has_written_everything() {
        let temp = TempDir::new("flush");
        let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
        logger.pause_worker();
        logger.log(Level::Warn, "flushed-1").unwrap();
        logger.log(Level::Error, "flushed-2").unwrap();
        // While paused the writer cannot consume entries; resuming and flushing
        // must deterministically produce both lines.
        logger.resume_worker();
        logger.flush().unwrap();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        let messages: Vec<&str> = text
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .map(|rest| rest.split_once(' ').unwrap().1)
            .collect();
        assert_eq!(messages, ["flushed-1", "flushed-2"]);
    }

    #[test]
    fn shutdown_drains_every_enqueued_high_priority_entry() {
        let temp = TempDir::new("shutdown");
        let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
        logger.pause_worker();
        for index in 0..10 {
            logger
                .log(Level::Error, &format!("shutdown-{index}"))
                .unwrap();
        }
        // Shutdown ignores the test pause, drains, and joins the writer.
        logger.shutdown();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        let messages: Vec<&str> = text
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .map(|rest| rest.split_once(' ').unwrap().1)
            .collect();
        let expected: Vec<String> = (0..10).map(|index| format!("shutdown-{index}")).collect();
        assert_eq!(
            messages,
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
        // Shutdown is idempotent and later enqueues fail instead of losing data.
        logger.shutdown();
        assert!(logger.log(Level::Error, "after-shutdown").is_err());
    }

    #[test]
    fn release_debug_policy_filters_without_enqueuing_or_formatting() {
        // Default policy: release builds disable debug/trace, info stays on;
        // debug builds enable debug/trace.
        let release = LogPolicy::default_for_build(false);
        assert!(!release.debug_enabled());
        assert!(release.info_enabled());
        let debug_build = LogPolicy::default_for_build(true);
        assert!(debug_build.debug_enabled());

        let temp = TempDir::new("policy");
        let logger = Logger::start(temp.log_dir(), release.clone()).unwrap();
        logger.log(Level::Debug, "debug-filtered").unwrap();
        logger.log(Level::Trace, "trace-filtered").unwrap();
        logger.log(Level::Info, "info-kept").unwrap();
        logger.flush().unwrap();
        let stats = logger.stats();
        assert_eq!(stats.queued, 1);
        assert_eq!(stats.filtered, 2);
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        assert!(text.contains("info-kept"));
        assert!(!text.contains("debug-filtered"));
        assert!(!text.contains("trace-filtered"));

        // Runtime toggle: debug can be enabled, then info disabled while
        // warn/error remain available.
        release.set_debug_enabled(true);
        release.set_info_enabled(false);
        assert!(release.debug_enabled());
        assert!(!release.info_enabled());
        logger.log(Level::Debug, "debug-now-kept").unwrap();
        logger.log(Level::Info, "info-now-filtered").unwrap();
        logger.log(Level::Warn, "warn-kept").unwrap();
        logger.flush().unwrap();
        let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
        assert!(text.contains("debug-now-kept"));
        assert!(!text.contains("info-now-filtered"));
        assert!(text.contains("warn-kept"));
        assert!(release.allows(Level::Error));
    }

    #[test]
    fn unsupported_log_level_is_rejected_before_enqueue() {
        assert_eq!(Level::parse("verbose"), None);
        assert_eq!(Level::parse("info"), Some(Level::Info));
        assert_eq!(Level::parse("ERROR"), None);
    }
}
