//! Log levels, runtime verbose switches, gating helpers, and gated macros.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};
use tauri::AppHandle;

use super::write_message;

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

    pub(super) fn allows(&self, level: Level) -> bool {
        match level {
            Level::Trace | Level::Debug => self.debug_enabled(),
            Level::Info => self.info_enabled(),
            Level::Warn | Level::Error => true,
        }
    }
}

static GLOBAL_POLICY: OnceLock<LogPolicy> = OnceLock::new();

pub(super) fn global_policy() -> &'static LogPolicy {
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
