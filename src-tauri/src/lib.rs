#[cfg(wuwa_global)]
mod auth_callback;
mod geometry;
mod input;
mod interaction;
mod ipc;
mod layout;
mod lifecycle;
mod logging;
mod menu;
mod pointer;
mod shape;
mod shortcuts;
mod single_instance;
mod socket;
mod storage;
mod system;
mod windows;

use tauri::{
    ipc::{Invoke, InvokeBody},
    Emitter, Listener, Manager,
};

fn handle(invoke: Invoke) -> bool {
    let command = invoke.message.command().to_string();
    let Some(spec) = ipc::find(&command) else {
        return false;
    };
    let label = invoke.message.webview().label().to_string();
    if let Err(error) = spec.authorize(&label) {
        invoke.resolver.reject(error);
        return true;
    }
    if spec.strategy() == ipc::Strategy::Tauri {
        return ipc::dispatch_tauri(invoke);
    }
    let args = match invoke.message.payload() {
        InvokeBody::Json(value) => value.clone(),
        InvokeBody::Raw(_) => {
            invoke
                .resolver
                .reject("Native commands require JSON arguments");
            return true;
        }
    };
    let app = invoke.message.webview().app_handle().clone();
    match spec.strategy() {
        ipc::Strategy::Blocking => {
            invoke.resolver.respond_async(async move {
                tauri::async_runtime::spawn_blocking(move || {
                    spec.dispatch_json(&app, &label, &args)
                })
                .await
                .map_err(|error| tauri::ipc::InvokeError::from(error.to_string()))?
                .map_err(tauri::ipc::InvokeError::from)
            });
        }
        ipc::Strategy::MainThread => {
            let handle = app.clone();
            let resolver = invoke.resolver;
            let fallback = resolver.clone();
            if let Err(error) = app.run_on_main_thread(move || {
                let result = spec.dispatch_json(&handle, &label, &args);
                resolver.respond(result.map_err(tauri::ipc::InvokeError::from));
            }) {
                fallback.reject(error.to_string());
            }
        }
        ipc::Strategy::Tauri => unreachable!(),
    }
    true
}

/// rustls 0.23 requires a process-level crypto provider. tokio-tungstenite
/// builds rustls with default features off and enables no provider, so without
/// this the native WebSocket proxy panics while building its TLS client config
/// and socket.io never connects. Installing ring explicitly also keeps TLS
/// deterministic if another crate later enables a second provider feature.
pub(crate) fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn run() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--build-info")) {
        println!("{}", env!("WUWA_MARKER"));
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--auth-callback")) {
        #[cfg(wuwa_global)]
        if auth_callback::forward().is_ok() {
            return;
        }
        eprintln!("Cannot deliver login callback. Check the GLOBAL installation and quit any CN instance.");
        std::process::exit(1);
    }
    gtk::glib::set_prgname(Some(env!("WUWA_BINARY")));
    install_crypto_provider();
    // This lock covers direct binary launches and desktop entries that bypass
    // run.sh. Keep the guard alive until the event loop exits.
    let instance_lock = single_instance::SharedLock::new(match single_instance::acquire() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            eprintln!("Wuwa Tappo is already running. Quit the active CN or GLOBAL instance before switching regions.");
            return;
        }
        Err(error) => {
            eprintln!("Could not enforce a single instance: {error}");
            return;
        }
    });
    let builder = tauri::Builder::default();
    #[cfg(wuwa_global)]
    let builder = match auth_callback::bind() {
        Ok(listener) => builder.plugin(auth_callback::plugin(listener)),
        Err(_) => {
            eprintln!("Cannot secure GLOBAL login socket.");
            return;
        }
    };
    let app = builder
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .manage(windows::WindowState::default())
        .manage(instance_lock)
        .manage(lifecycle::Lifecycle::default())
        .manage(input::InputMonitor::new())
        .manage(socket::SocketState::default())
        .invoke_handler(handle)
        .setup(|app| {
            if app.config().identifier != env!("WUWA_IDENTIFIER")
                || app.package_info().name != env!("WUWA_TITLE")
            {
                return Err("Embedded Tauri identity mismatch".into());
            }
            let handle = app.handle().clone();
            // Start the bounded background log writer before the first
            // startup diagnostic or reset message so nothing is lost to an
            // uninitialized log directory.
            if let Err(error) = logging::init(&handle) {
                eprintln!("Could not initialize logging: {error}");
            }
            let data_dir = app.path().app_data_dir()?;
            // The login token lives in WebKit's localstorage beneath this
            // directory. Tighten it before WebKit or the counters create files,
            // but do not block startup if an unusual filesystem forbids chmod.
            if let Err(error) = storage::ensure_private_directory(&data_dir) {
                eprintln!("Could not secure app data directory: {error}");
            }
            // A local reset marks the directory because `clear_all_browsing_data`
            // is asynchronous and the WebView can write caches until the restart.
            // Finish the reset here, before any WebView exists, so a slow disk
            // cannot leave login state or click cache behind.
            shortcuts::setup(&handle)?;
            let counters = storage::CounterStore::new(data_dir.join("counters.json"));
            match counters.recover_reset(&data_dir, || shortcuts::reset(&handle)) {
                Ok(true) => {
                    let _ = system::write_message(
                        &handle,
                        "info",
                        "[RESET] removed leftover WebView data from a local reset",
                    );
                }
                Ok(false) => {}
                Err(error) => return Err(format!("Could not recover local data: {error}").into()),
            }
            app.manage(counters);
            menu::setup(&handle)?;
            windows::setup(&handle)?;
            // The official frontend asks the host to flush click counts and to
            // close its socket before quitting, then waits for the matching
            // `done` events. The counters themselves live in the webview and
            // are persisted by the frontend whenever a click report succeeds,
            // so acknowledge the flush instead of letting the webview time out.
            let persist = handle.clone();
            handle.listen("cat-persist-clicks-before-exit", move |_| {
                let _ = persist.emit("cat-persist-clicks-done", ());
            });
            let disconnect = handle.clone();
            handle.listen("cat-disconnect-socket-before-exit", move |_| {
                socket::shutdown(&disconnect);
                let _ = disconnect.emit("cat-disconnect-socket-done", ());
            });
            if let Err(error) = input::start(handle.clone()) {
                eprintln!("Global input unavailable: {error}");
            }
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            eprintln!("Could not start Wuwa Tappo Linux: {error}");
            return;
        }
    };
    app.run(move |app, event| {
        if let tauri::RunEvent::Exit = event {
            lifecycle::shutdown(app);
            logging::shutdown();
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn rustls_provider_is_available_before_socket_connect() {
        super::install_crypto_provider();
        // Constructing a client config is what the WebSocket proxy does; it
        // panics when rustls cannot select a process-level crypto provider.
        let _ = rustls::ClientConfig::builder();
        // rustls can auto-select the single enabled provider feature, so assert
        // that the explicit startup install really ran instead of relying on
        // that fallback.
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    #[test]
    fn rustls_offers_tls12_for_the_socket_endpoint() {
        // The official game endpoint only negotiates TLS 1.2. rustls is built
        // without default features here (to avoid pulling in a second crypto
        // provider), so the `tls12` feature must stay enabled or the server
        // answers the TLS 1.3-only ClientHello with a protocol_version alert.
        assert!(rustls::DEFAULT_VERSIONS
            .iter()
            .any(|version| std::ptr::eq(*version, &rustls::version::TLS12)));
    }
}
