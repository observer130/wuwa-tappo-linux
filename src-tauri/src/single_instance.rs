use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawFd, FromRawFd, RawFd},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Arc, Mutex},
};

const LOCK_FILE: &str = "wuwa-tappo-linux.instance.lock";
const RESTART_FD: &str = "WUWA_TAPPO_RESTART_LOCK_FD";

/// Holds the process-wide instance lock until dropped.
pub struct InstanceLock {
    file: File,
}

/// Shared handle to the process-wide instance lock.
///
/// During restart both processes hold the same Linux open file description.
/// Only closing its last descriptor releases the flock; never issue LOCK_UN.
#[derive(Clone)]
pub struct SharedLock {
    inner: Arc<Mutex<Option<InstanceLock>>>,
}

impl SharedLock {
    pub fn new(lock: InstanceLock) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(lock))),
        }
    }

    pub fn release(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.take();
        }
    }

    pub(crate) fn spawn_replacement(&self, mut command: Command) -> io::Result<Child> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let lock = guard
            .as_ref()
            .ok_or_else(|| io::Error::other("instance lock already released"))?;
        let fd = lock.file.as_raw_fd();
        command.env(RESTART_FD, fd.to_string());
        // SAFETY: the guard keeps the descriptor open through spawn. Only
        // async-signal-safe fcntl runs in the child, never changing the parent's
        // close-on-exec flag or leaking the lock to concurrent WebKit spawns.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.spawn()
    }
}

/// Try to become the one running instance.
///
/// `Ok(Some(_))` means this process owns the lock. `Ok(None)` means another
/// process already owns it. The lock is released by the kernel when the file
/// descriptor is closed, including after a crash.
pub fn acquire() -> Result<Option<InstanceLock>, String> {
    let path = lock_path();
    if let Some(fd) = std::env::var_os(RESTART_FD) {
        let fd = fd
            .to_str()
            .and_then(|s| s.parse::<RawFd>().ok())
            .filter(|&fd| fd >= 3)
            .ok_or("invalid restart lock descriptor")?;
        return inherit_at(&path, fd)
            .map_err(|error| format!("Could not inherit instance lock: {error}"));
    }
    acquire_at(&path).map_err(|error| format!("Could not acquire {}: {error}", path.display()))
}

fn inherit_at(path: &Path, fd: RawFd) -> io::Result<Option<InstanceLock>> {
    // This runs before Tauri starts. Never adopt an unrelated descriptor
    // based on the environment alone, including descriptors reused on exec.
    let expected = std::fs::symlink_metadata(path)?;
    let actual = std::fs::metadata(format!("/proc/self/fd/{fd}"))?;
    if !expected.is_file()
        || expected.dev() != actual.dev()
        || expected.ino() != actual.ino()
        || unsafe { libc::fcntl(fd, libc::F_GETFD) } != 0
    {
        return Err(io::Error::other(
            "restart descriptor does not match instance lock",
        ));
    }
    // SAFETY: the descriptor inherited across exec is live, refers to the
    // expected lock file and has not yet been handed to a Rust owner.
    try_lock(unsafe { File::from_raw_fd(fd) })
}

fn acquire_at(path: &Path) -> io::Result<Option<InstanceLock>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        // A lock file is never a symlink: refuse one instead of following a
        // planted link into another file. Only reachable when
        // XDG_RUNTIME_DIR is unset and the path falls back to /tmp.
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;

    try_lock(file)
}

fn try_lock(file: File) -> io::Result<Option<InstanceLock>> {
    // WebKit spawns child processes. Do not let them inherit the lock fd, or
    // the lock would outlive the app that owns it.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }

    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(Some(InstanceLock { file }));
    }

    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EWOULDBLOCK) => Ok(None),
        _ => Err(error),
    }
}

pub(crate) fn lock_path() -> PathBuf {
    lock_path_for(std::env::var_os("XDG_RUNTIME_DIR"), unsafe {
        libc::getuid()
    })
}

fn lock_path_for(runtime_dir: Option<OsString>, uid: u32) -> PathBuf {
    match runtime_dir.filter(|value| !value.is_empty()) {
        Some(base) => PathBuf::from(base).join(LOCK_FILE),
        // /tmp is shared between users. Include the uid so one user's instance
        // cannot make the app fail closed for another user.
        None => PathBuf::from("/tmp").join(format!("wuwa-tappo-linux-{uid}.instance.lock")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // fork temporarily duplicates every open flock in the test process,
    // including unrelated CLOEXEC descriptors, until the child execs.
    static PROCESS_TEST: Mutex<()> = Mutex::new(());

    fn temporary_lock() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "wuwa-tappo-instance-test-{}-{}.lock",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn runtime_dir_wins_and_tmp_is_the_fallback() {
        assert_eq!(
            lock_path_for(Some(OsString::from("/run/user/1000")), 1000),
            PathBuf::from("/run/user/1000/wuwa-tappo-linux.instance.lock")
        );
        assert_eq!(
            lock_path_for(Some(OsString::new()), 1000),
            PathBuf::from("/tmp/wuwa-tappo-linux-1000.instance.lock")
        );
        assert_eq!(
            lock_path_for(None, 1000),
            PathBuf::from("/tmp/wuwa-tappo-linux-1000.instance.lock")
        );
    }

    #[test]
    fn second_launch_is_rejected_and_lock_is_released_on_drop() {
        let _guard = PROCESS_TEST.lock().unwrap();
        let path = temporary_lock();
        let first = acquire_at(&path)
            .expect("open lock")
            .expect("first instance");
        assert!(acquire_at(&path).expect("open lock").is_none());

        drop(first);
        let second = acquire_at(&path)
            .expect("open lock")
            .expect("after release");
        drop(second);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn failed_exec_keeps_competitors_out() {
        let _guard = PROCESS_TEST.lock().unwrap();
        let path = temporary_lock();
        let shared = SharedLock::new(acquire_at(&path).unwrap().unwrap());
        let result = shared.spawn_replacement(Command::new(path.join("missing")));
        assert!(result.is_err());
        assert!(acquire_at(&path).unwrap().is_none());
        shared.release();
        assert!(acquire_at(&path).unwrap().is_some());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn restart_lock_survives_exec_and_parent_release() {
        const CHILD_PATH: &str = "WUWA_TEST_RESTART_PATH";
        if let Some(path) = std::env::var_os(CHILD_PATH) {
            use std::io::Read;
            let fd = std::env::var(RESTART_FD).unwrap().parse().unwrap();
            let lock = inherit_at(Path::new(&path), fd).unwrap().unwrap();
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, libc::FD_CLOEXEC);
            // Parent closes stdin only after checking a competing launch.
            assert_eq!(std::io::stdin().read(&mut [0]).unwrap(), 0);
            assert!(acquire_at(Path::new(&path)).unwrap().is_none());
            drop(lock);
            return;
        }
        let _guard = PROCESS_TEST.lock().unwrap();
        let path = temporary_lock();
        let shared = SharedLock::new(acquire_at(&path).unwrap().unwrap());
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "single_instance::tests::restart_lock_survives_exec_and_parent_release",
            ])
            .env(CHILD_PATH, &path)
            .stdin(std::process::Stdio::piped());
        let mut child = shared.spawn_replacement(command).unwrap();
        shared.release();
        assert!(acquire_at(&path).unwrap().is_none());
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert!(acquire_at(&path).unwrap().is_some());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shared_lock_can_be_released_before_exit() {
        let _guard = PROCESS_TEST.lock().unwrap();
        let path = temporary_lock();
        let first = acquire_at(&path)
            .expect("open lock")
            .expect("first instance");
        let shared = SharedLock::new(first);
        assert!(acquire_at(&path).expect("open lock").is_none());

        shared.release();
        assert!(acquire_at(&path).expect("open lock").is_some());
        let _ = std::fs::remove_file(path);
    }
}
