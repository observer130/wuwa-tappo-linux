//! GLOBAL only. The launcher exits before GTK starts, leaving a clean argv.
//! Only the main WebView may drain the inbox. Events never carry credentials.
use crate::single_instance::{self, SharedLock};
use std::{
    fs::{self, DirBuilder},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};

const AUTH_ID: &str = "wuwa-tappo-global-auth.desktop";
const AUTH_MIME: &str = "x-scheme-handler/wuwa-buddy";

const LIMIT: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(1);
const TTL: Duration = Duration::from_secs(900);

fn valid(raw: &str) -> bool {
    let Some(query) = raw.strip_prefix("wuwa-buddy://auth/callback?") else {
        return false;
    };
    if raw.len() > LIMIT
        || !raw
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'#' | b'\\'))
        || query
            .split('%')
            .skip(1)
            .any(|s| s.len() < 2 || !s.as_bytes()[..2].iter().all(u8::is_ascii_hexdigit))
    {
        return false;
    }
    let mut seen = std::collections::HashSet::new();
    let mut state = false;
    let mut credential = false;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key.is_empty()
            || key.contains(char::is_control)
            || value.contains(char::is_control)
            || !seen.insert(key.clone())
        {
            return false;
        }
        match key.as_ref() {
            "state" => state = !value.trim().is_empty(),
            "code" | "access_token" | "token" => credential |= !value.trim().is_empty(),
            _ => (),
        }
    }
    state && credential && !(seen.contains("token") && seen.contains("access_token"))
}

fn address() -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let dir = single_instance::lock_path().with_file_name(format!("wuwa-global-{uid}"));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => (),
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir.join("auth.sock"))
}

pub fn bind() -> io::Result<UnixListener> {
    // Only the instance lock holder may replace a stale socket.
    let path = address()?;
    if let Ok(meta) = path.symlink_metadata() {
        if !meta.file_type().is_socket() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::remove_file(&path)?;
    }
    UnixListener::bind(path)
}

fn check_peer(stream: &UnixStream) -> io::Result<()> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SAFETY: the kernel writes at most size bytes into the live ucred.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if cred.uid != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let peer = fs::metadata(format!("/proc/{}/exe", cred.pid))?;
    let this = fs::metadata("/proc/self/exe")?;
    if (peer.dev(), peer.ino()) != (this.dev(), this.ino()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))
}

pub fn forward() -> io::Result<()> {
    let mut args = std::env::args_os().skip(2);
    let raw = args
        .next()
        .and_then(|a| a.into_string().ok())
        .filter(|s| valid(s) && args.next().is_none())
        .ok_or(io::ErrorKind::InvalidInput)?;
    if let Some(lock) = single_instance::acquire().map_err(io::Error::other)? {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        SharedLock::new(lock).spawn_replacement(command)?;
    }
    let path = address()?;
    let start = Instant::now();
    let mut stream = loop {
        match UnixStream::connect(&path) {
            Ok(s) => break s,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) && start.elapsed() < TIMEOUT =>
            {
                thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return Err(e),
        }
    };
    check_peer(&stream)?;
    stream.write_all(raw.as_bytes())?;
    stream.shutdown(Shutdown::Write)?;
    let mut ack = [0];
    stream.read_exact(&mut ack)?;
    if ack != [1] {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

#[derive(Default)]
struct Inbox(Mutex<Vec<(Instant, String)>>);

impl Inbox {
    fn receive(&self, mut stream: UnixStream) -> io::Result<()> {
        check_peer(&stream)?;
        let mut raw = String::new();
        (&stream).take(LIMIT as u64 + 1).read_to_string(&mut raw)?;
        if !valid(&raw) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        {
            let mut queue = self.0.lock().unwrap();
            queue.retain(|(at, _)| at.elapsed() < TTL);
            if !queue.iter().any(|(_, url)| url == &raw) {
                if queue.len() >= 8 {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                queue.push((Instant::now(), raw));
            }
        }
        let _ = stream.write_all(&[1]);
        Ok(())
    }

    fn drain(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .drain(..)
            .filter(|(at, _)| at.elapsed() < TTL)
            .map(|(_, url)| url)
            .collect()
    }
}

#[tauri::command]
async fn get_current(
    window: tauri::WebviewWindow,
    inbox: tauri::State<'_, Inbox>,
) -> Result<Vec<String>, ()> {
    let url = window.url().map_err(|_| ())?;
    if window.label() != "main"
        || url.port().is_some()
        || !matches!(
            (url.scheme(), url.host_str()),
            ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
        )
    {
        return Err(());
    }
    Ok(inbox.drain())
}

pub fn plugin(listener: UnixListener) -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("deep-link")
        .invoke_handler(tauri::generate_handler![get_current])
        .setup(move |app, _| {
            app.manage(Inbox::default());
            let handle = app.clone();
            thread::Builder::new()
                .name("global-auth".into())
                .spawn(move || {
                    for stream in listener.incoming().map_while(Result::ok) {
                        if handle.state::<Inbox>().receive(stream).is_ok() {
                            let _ =
                                handle.emit_to("main", "deep-link://new-url", Vec::<String>::new());
                        }
                    }
                })?;
            Ok(())
        })
        .build()
}

fn applications_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(base.join("applications"))
}

fn checked_executable() -> Result<String, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("Could not resolve the application path: {error}"))?;
    let text = executable
        .to_str()
        .ok_or_else(|| "Unsupported desktop entry path.".to_owned())?;
    if text.is_empty()
        || text.chars().any(|character| {
            character.is_control() || matches!(character, '%' | '"' | '$' | '`' | '\\')
        })
    {
        return Err("Unsupported desktop entry path.".into());
    }
    Ok(text.to_owned())
}

fn desktop_entry(executable: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Wuwa Tappo GLOBAL Login\nExec=\"{executable}\" --auth-callback %u\nMimeType={AUTH_MIME};\nTerminal=false\nNoDisplay=true\n"
    )
}

fn xdg_mime_query() -> Result<String, String> {
    let output = Command::new("xdg-mime")
        .args(["query", "default", AUTH_MIME])
        .output()
        .map_err(|_| {
            "Install desktop-file-utils and xdg-utils for GLOBAL browser login.".to_owned()
        })?;
    if !output.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn ensure_desktop_handler() -> Result<(), String> {
    let current = xdg_mime_query()?;
    if !current.is_empty() && current != AUTH_ID {
        return Err(
            "Another application handles wuwa-buddy. Check your desktop defaults first.".into(),
        );
    }
    let directory = applications_dir()
        .ok_or_else(|| "Cannot determine the desktop applications directory.".to_owned())?;
    let entry_path = directory.join(AUTH_ID);
    let executable = checked_executable()?;
    let entry = desktop_entry(&executable);
    let existing = fs::read_to_string(&entry_path).ok();
    if existing.as_deref() != Some(entry.as_str()) {
        fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create desktop applications directory: {error}"))?;
        let mut temporary = tempfile::Builder::new()
            .prefix(".wuwa-auth.")
            .tempfile_in(&directory)
            .map_err(|error| format!("Could not write login handler: {error}"))?;
        temporary
            .write_all(entry.as_bytes())
            .map_err(|error| format!("Could not write login handler: {error}"))?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| format!("Could not flush login handler: {error}"))?;
        temporary
            .persist(&entry_path)
            .map_err(|error| format!("Could not install login handler: {}", error.error))?;
        let status = Command::new("update-desktop-database")
            .arg(&directory)
            .status()
            .map_err(|_| {
                "Install desktop-file-utils and xdg-utils for GLOBAL browser login.".to_owned()
            })?;
        if !status.success() {
            return Err("Could not update the desktop database for GLOBAL browser login.".into());
        }
    }
    if current != AUTH_ID {
        let status = Command::new("xdg-mime")
            .args(["default", AUTH_ID, AUTH_MIME])
            .status()
            .map_err(|_| {
                "Install desktop-file-utils and xdg-utils for GLOBAL browser login.".to_owned()
            })?;
        if !status.success() {
            return Err("Could not select the GLOBAL browser login handler.".into());
        }
        if xdg_mime_query()? != AUTH_ID {
            return Err(
                "Select Wuwa Tappo GLOBAL Login for wuwa-buddy in desktop settings.".into(),
            );
        }
    }
    Ok(())
}

/// Called before the official frontend opens the browser login page. It keeps
/// the per-user desktop handler pointed at this executable and preserves
/// another application's handler instead of taking the scheme over.
pub fn register_protocol() -> Result<(), String> {
    ensure_desktop_handler()
}

#[cfg(test)]
mod tests {
    use super::*;
    const GOOD: &str = "wuwa-buddy://auth/callback?state=s&access_token=a%2Bb%3D&cuid=c";
    #[test]
    fn registration_desktop_entry_quotes_the_handler_path() {
        let entry = desktop_entry("/opt/Wuwa Tappo/wuwatappo-global-linux");
        assert!(entry.starts_with("[Desktop Entry]\nType=Application\n"));
        assert!(
            entry.contains("Exec=\"/opt/Wuwa Tappo/wuwatappo-global-linux\" --auth-callback %u\n")
        );
        assert!(entry.contains("MimeType=x-scheme-handler/wuwa-buddy;\n"));
        assert!(entry.ends_with("NoDisplay=true\n"));
    }
    #[test]
    fn exact_callback_only() {
        assert!(valid(GOOD));
        for bad in [
            "other://auth/callback",
            "wuwa-buddy://x@auth/callback",
            "wuwa-buddy://auth:1/callback",
            "wuwa-buddy://auth/../callback",
            "wuwa-buddy://auth/callback/",
            "wuwa-buddy://auth.invalid/callback",
        ] {
            assert!(!valid(&format!("{bad}?state=s&code=x")));
        }
        for suffix in [
            "#frag",
            "&%73tate=two",
            "&token=a",
            "&x=%",
            "&x=%0a",
            " raw",
        ] {
            assert!(!valid(&format!("{GOOD}{suffix}")));
        }
        assert!(!valid(&format!("{GOOD}{}", "x".repeat(LIMIT))));
        assert!(!valid("wuwa-buddy://auth/callback?state="));
    }
    #[test]
    fn private_handoff_preserves_encoding_and_consumes_once() {
        let inbox = Inbox::default();
        inbox
            .0
            .lock()
            .unwrap()
            .push((Instant::now() - TTL, "expired".into()));
        for _ in 0..2 {
            let (mut tx, rx) = UnixStream::pair().unwrap();
            tx.write_all(GOOD.as_bytes()).unwrap();
            tx.shutdown(Shutdown::Write).unwrap();
            inbox.receive(rx).unwrap();
            let mut ack = [0];
            tx.read_exact(&mut ack).unwrap();
            assert_eq!(ack, [1]);
        }
        assert_eq!(inbox.drain(), [GOOD]);
        assert!(inbox.drain().is_empty());
    }
}
