//! Compatibility with the two operations used by the pinned Update class.
mod archive;
mod github;

use crate::single_instance::SharedLock;
use serde_json::{json, Value};
use std::{
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    sync::{Arc, Mutex, Once},
    time::Duration,
};
use tauri::{ipc::Channel, AppHandle, Manager, WebviewWindow};

const VERSION: &str = env!("CARGO_PKG_VERSION");
#[derive(Clone, Copy, PartialEq)]
enum Region {
    Cn,
    Global,
}
impl Region {
    fn name(self) -> &'static str {
        match self {
            Self::Cn => "cn",
            Self::Global => "global",
        }
    }
}
const REGION: Region = if cfg!(wuwa_global) {
    Region::Global
} else {
    Region::Cn
};

fn authorize(window: &WebviewWindow) -> Result<(), String> {
    let url = window.url().map_err(|_| "Invalid update window")?;
    if !matches!(window.label(), "main" | "panel" | "about" | "update")
        || url.port().is_some()
        || !matches!(
            (url.scheme(), url.host_str()),
            ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
        )
    {
        return Err("Invalid update origin".into());
    }
    Ok(())
}

pub fn check(app: &AppHandle, label: &str, args: &Value) -> Result<Value, String> {
    let window = app
        .get_webview_window(label)
        .ok_or("Missing update window")?;
    authorize(&window)?;
    if args["endpoint"] != github::ENDPOINT {
        return Err("Invalid update endpoint".into());
    }
    if archive::installation().is_none() {
        return Ok(Value::Null);
    }
    let Some(update) = github::latest()? else {
        return Ok(Value::Null);
    };
    let mut detail = json!({
        "currentVersion": VERSION,
        "version": update.version,
        "body": update.notes,
        "rawJson": {"notes": update.notes}
    });
    let mut table = window.resources_table();
    // Silent checks can recur for the lifetime of the main window.
    let previous: Vec<_> = table
        .names()
        .filter(|(_, name)| name.as_ref() == std::any::type_name::<github::Update>())
        .map(|(id, _)| id)
        .collect();
    for id in previous {
        // A download or staged installation still owns the previous handle.
        if table
            .get::<github::Update>(id)
            .is_ok_and(|u| Arc::strong_count(&u) == 2)
        {
            let _ = table.close(id);
        }
    }
    detail["rid"] = json!(table.add(update));
    Ok(detail)
}

// Across all windows allow one active transfer, including the gap while
// the official frontend flushes counters and disconnects its socket.
static TRANSFER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

struct Download {
    _permit: tokio::sync::SemaphorePermit<'static>,
    update: Arc<github::Update>,
    stage: Mutex<Option<archive::Staged>>,
}
impl tauri::Resource for Download {}

#[tauri::command]
async fn download(
    window: WebviewWindow,
    rid: u32,
    on_event: Channel<Value>,
) -> Result<u32, String> {
    authorize(&window)?;
    let permit = TRANSFER
        .try_acquire()
        .map_err(|_| "Update already in progress")?;
    let update = window
        .resources_table()
        .get::<github::Update>(rid)
        .map_err(|_| "Expired update")?;
    tauri::async_runtime::spawn_blocking(move || {
        let send = |event| {
            on_event
                .send(event)
                .map_err(|_| String::from("Update window closed"))
        };
        let mut file = tempfile::tempfile().map_err(|_| "Cannot create temporary file")?;
        send(json!({"event":"Started","data":{"contentLength":update.size}}))?;
        update.download(&mut file, |size| {
            send(json!({"event":"Progress","data":{"chunkLength":size}}))
        })?;
        let stage = archive::Staged::prepare(file, &update.version)?;
        send(json!({"event":"Finished"}))?;
        Ok(window.resources_table().add(Download {
            _permit: permit,
            update,
            stage: Mutex::new(Some(stage)),
        }))
    })
    .await
    .map_err(|_| "Download worker failed")?
}

#[tauri::command]
async fn install(window: WebviewWindow, update_rid: u32, bytes_rid: u32) -> Result<(), String> {
    authorize(&window)?;
    let stage = {
        let mut table = window.resources_table();
        let update = table
            .get::<github::Update>(update_rid)
            .map_err(|_| "Expired update")?;
        let downloaded = table
            .take::<Download>(bytes_rid)
            .map_err(|_| "Missing download")?;
        if !Arc::ptr_eq(&update, &downloaded.update) {
            return Err("Download mismatch".into());
        }
        let mut guard = downloaded.stage.lock().map_err(|_| "Invalid stage")?;
        guard.take().ok_or("Already installed")?
    };
    tauri::async_runtime::spawn_blocking(move || {
        let app = window.app_handle();
        let original = stage.root.join("bin").join(env!("WUWA_BINARY"));
        let mut failed_start = false;
        let result = crate::lifecycle::restart_for_update(app, || {
            stage.activate(|root| {
                let (mut parent, child) =
                    UnixStream::pair().map_err(|_| "Cannot create startup channel")?;
                parent
                    .set_read_timeout(Some(Duration::from_secs(30)))
                    .map_err(|_| "Cannot set startup timeout")?;
                let mut command = Command::new(root.join("bin").join(env!("WUWA_BINARY")));
                command
                    .current_dir(root)
                    .env_remove("GIO_LAUNCHED_DESKTOP_FILE_PID")
                    .arg("--updated")
                    .stdin(Stdio::from(OwnedFd::from(child)));
                let mut replacement = app
                    .state::<SharedLock>()
                    .spawn_replacement(command)
                    .map_err(|_| "Cannot start update")?;
                let mut ack = [0];
                if std::io::Read::read_exact(&mut parent, &mut ack).is_err() || ack != [1] {
                    let _ = replacement.kill();
                    let _ = replacement.wait();
                    failed_start = true;
                    return Err("New version failed to initialize. Update rolled back.".into());
                }
                Ok(())
            })
        });
        // The replacement may already have rebound GLOBAL's callback socket.
        // Restart the restored executable only after a successful exchange back.
        if failed_start
            && archive::installation()
                .is_some_and(|root| root.join("bin").join(env!("WUWA_BINARY")) == original)
        {
            let _ = crate::lifecycle::request_restart(app);
        }
        result
    })
    .await
    .map_err(|_| "Install worker failed")?
}

pub fn ready() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--updated"))
            && std::env::var_os("WUWA_TAPPO_RESTART_LOCK_FD").is_some()
        {
            // SAFETY: send only to the inherited socket. Never write a file or terminal.
            unsafe {
                libc::send(0, [1u8].as_ptr().cast(), 1, libc::MSG_NOSIGNAL);
            }
        }
    });
}

pub fn plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("updater")
        .invoke_handler(tauri::generate_handler![download, install])
        .build()
}
