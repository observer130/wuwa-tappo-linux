use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const LOCK_FILE: &str = "wuwa-tappo-linux.instance.lock";

/// Holds the process-wide instance lock until dropped.
pub struct InstanceLock {
    _file: File,
}

/// Shared handle to the process-wide instance lock.
///
/// The managed handle lets the restart path release the lock before the
/// replacement process starts, while the event loop keeps its own clone for
/// the exit path.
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
}

/// Try to become the one running instance.
///
/// `Ok(Some(_))` means this process owns the lock. `Ok(None)` means another
/// process already owns it. The lock is released by the kernel when the file
/// descriptor is closed, including after a crash.
pub fn acquire() -> Result<Option<InstanceLock>, String> {
    let path = lock_path();
    acquire_at(&path).map_err(|error| format!("Could not acquire {}: {error}", path.display()))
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

    // WebKit spawns child processes. Do not let them inherit the lock fd, or
    // the lock would outlive the app that owns it.
    unsafe {
        libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }

    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(Some(InstanceLock { _file: file }));
    }

    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EWOULDBLOCK) => Ok(None),
        _ => Err(error),
    }
}

fn lock_path() -> PathBuf {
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
    fn shared_lock_can_be_released_before_exit() {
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
