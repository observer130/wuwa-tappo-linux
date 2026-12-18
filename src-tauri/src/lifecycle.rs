use crate::{input, single_instance, socket, windows};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Tauri's graceful exit tears WebKitGTK down from the event loop, which can
/// deadlock on this stack. Hide the UI, then let a separate thread run the
/// native cleanup and end the process after the current event handler returns.
const EXIT_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Restarting,
    Exiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestResult {
    Proceed,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownStep {
    Socket,
    Input,
    Logging,
    InstanceLock,
}

/// Native services must stop in this order before the process ends.
const SHUTDOWN_ORDER: [ShutdownStep; 4] = [
    ShutdownStep::Socket,
    ShutdownStep::Input,
    ShutdownStep::Logging,
    ShutdownStep::InstanceLock,
];

fn begin_exit(phase: &mut Phase) -> RequestResult {
    match phase {
        Phase::Running => {
            *phase = Phase::Exiting;
            RequestResult::Proceed
        }
        Phase::Restarting | Phase::Exiting => RequestResult::Ignore,
    }
}

fn begin_restart(phase: &mut Phase) -> RequestResult {
    match phase {
        Phase::Running => {
            *phase = Phase::Restarting;
            RequestResult::Proceed
        }
        Phase::Restarting | Phase::Exiting => RequestResult::Ignore,
    }
}

fn finish_restart(phase: &mut Phase) {
    debug_assert_eq!(*phase, Phase::Restarting);
    *phase = Phase::Exiting;
}

fn abort_restart(phase: &mut Phase) {
    debug_assert_eq!(*phase, Phase::Restarting);
    *phase = Phase::Running;
}

/// Coordinates the terminal actions that end the native process.
///
/// The official frontend can request `exit_app` or `restart_app`, the window
/// close handler can exit when no tray is available, and a local reset requests
/// a restart from its worker thread. Only the first terminal request may tear
/// down the runtime; later requests are ignored until this process ends.
pub struct Lifecycle {
    phase: Mutex<Phase>,
    /// A restart releases the single-instance lock before spawning the
    /// replacement process. If spawning fails, the original process retakes
    /// the lock and keeps it here until the next terminal request.
    fallback_lock: Mutex<Option<single_instance::InstanceLock>>,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self {
            phase: Mutex::new(Phase::Running),
            fallback_lock: Mutex::new(None),
        }
    }
}

impl Lifecycle {
    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn fallback_lock(&self) -> MutexGuard<'_, Option<single_instance::InstanceLock>> {
        self.fallback_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// End the process through the common cleanup path.
///
/// The caller must keep the current event handler non-blocking: the cleanup and
/// forced exit happen on a separate thread after the event handler returns.
pub(crate) fn request_exit(app: &AppHandle) {
    let lifecycle = app.state::<Lifecycle>();
    let mut phase = lifecycle.phase();
    if begin_exit(&mut phase) == RequestResult::Ignore {
        return;
    }
    drop(phase);

    windows::hide_windows(app);
    schedule_forced_exit(app);
}

/// Restart the application, or report the spawn failure without exiting.
///
/// The replacement process is spawned synchronously so the caller receives a
/// failure instead of losing the original process. Only after a successful
/// spawn is the UI hidden and the forced exit scheduled.
pub(crate) fn request_restart(app: &AppHandle) -> Result<(), String> {
    let lifecycle = app.state::<Lifecycle>();
    let mut phase = lifecycle.phase();
    if begin_restart(&mut phase) == RequestResult::Ignore {
        return Ok(());
    }

    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            abort_restart(&mut phase);
            drop(phase);
            let message = format!("Could not resolve the application path: {error}");
            eprintln!("{message}");
            return Err(message);
        }
    };
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

    // The replacement process tries to acquire the lock immediately, so it
    // must be released before spawning. Keep the terminal gate locked across
    // the attempt: if spawning fails, reacquire the lock and restore Running
    // before another exit request can observe a half-stopped process.
    release_instance_lock(app);
    match Command::new(&executable).args(&args).spawn() {
        Ok(_child) => {
            finish_restart(&mut phase);
            drop(phase);
            windows::hide_windows(app);
            schedule_forced_exit(app);
            Ok(())
        }
        Err(error) => {
            abort_restart(&mut phase);
            reacquire_instance_lock(app);
            drop(phase);
            let message = format!("Could not restart Wuwa Tappo Linux: {error}");
            eprintln!("{message}");
            Err(message)
        }
    }
}

fn schedule_forced_exit(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(EXIT_DELAY);
        shutdown(&app);
        std::process::exit(0);
    });
}

/// Stop native services in a single order for every exit path.
///
/// This is idempotent so the event-loop exit path can call it after it has
/// already run on the forced-exit worker thread.
pub(crate) fn shutdown(app: &AppHandle) {
    for step in SHUTDOWN_ORDER {
        match step {
            ShutdownStep::Socket => socket::shutdown(app),
            ShutdownStep::Input => {
                if let Some(monitor) = app.try_state::<input::InputMonitor>() {
                    if let Err(error) = monitor.stop() {
                        eprintln!("Input shutdown failed: {error}");
                    }
                }
            }
            ShutdownStep::Logging => {
                if let Err(error) = crate::logging::flush() {
                    eprintln!("Log flush failed: {error}");
                }
                crate::logging::shutdown();
            }
            ShutdownStep::InstanceLock => release_instance_lock(app),
        }
    }
}

fn release_instance_lock(app: &AppHandle) {
    if let Some(lock) = app.try_state::<single_instance::SharedLock>() {
        lock.release();
    }
    if let Some(lifecycle) = app.try_state::<Lifecycle>() {
        lifecycle.fallback_lock().take();
    }
}

fn reacquire_instance_lock(app: &AppHandle) {
    match single_instance::acquire() {
        Ok(Some(lock)) => {
            if let Some(lifecycle) = app.try_state::<Lifecycle>() {
                *lifecycle.fallback_lock() = Some(lock);
            }
        }
        Ok(None) => eprintln!(
            "Could not re-acquire the single-instance lock after a failed restart: another instance is running"
        ),
        Err(error) => eprintln!(
            "Could not re-acquire the single-instance lock after a failed restart: {error}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_order_stops_socket_and_input_then_flushes_logs_then_releases_lock() {
        assert_eq!(
            SHUTDOWN_ORDER,
            [
                ShutdownStep::Socket,
                ShutdownStep::Input,
                ShutdownStep::Logging,
                ShutdownStep::InstanceLock,
            ]
        );
    }

    #[test]
    fn first_exit_wins_and_duplicate_terminal_requests_are_ignored() {
        let mut phase = Phase::Running;
        assert_eq!(begin_exit(&mut phase), RequestResult::Proceed);
        assert_eq!(phase, Phase::Exiting);

        assert_eq!(begin_exit(&mut phase), RequestResult::Ignore);
        assert_eq!(begin_restart(&mut phase), RequestResult::Ignore);
        assert_eq!(phase, Phase::Exiting);
    }

    #[test]
    fn restart_is_single_flight_and_commits_to_exiting() {
        let mut phase = Phase::Running;
        assert_eq!(begin_restart(&mut phase), RequestResult::Proceed);
        assert_eq!(phase, Phase::Restarting);

        assert_eq!(begin_restart(&mut phase), RequestResult::Ignore);
        assert_eq!(begin_exit(&mut phase), RequestResult::Ignore);

        finish_restart(&mut phase);
        assert_eq!(phase, Phase::Exiting);
        assert_eq!(begin_exit(&mut phase), RequestResult::Ignore);
    }

    #[test]
    fn failed_restart_keeps_process_running_and_allows_retry_or_exit() {
        let mut phase = Phase::Running;
        assert_eq!(begin_restart(&mut phase), RequestResult::Proceed);

        abort_restart(&mut phase);
        assert_eq!(phase, Phase::Running);

        assert_eq!(begin_restart(&mut phase), RequestResult::Proceed);
        abort_restart(&mut phase);
        assert_eq!(begin_exit(&mut phase), RequestResult::Proceed);
        assert_eq!(phase, Phase::Exiting);
    }
}
