use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tauri::AppHandle;
use tauri_plugin_autostart::ManagerExt;
use url::Url;

const OFFICIAL_API_HOST: &str = "api-mc-wuwatappo.kurogames-global.com";
const OFFICIAL_ASSET_HOST_SUFFIX: &str = ".kurogames-global.com";
const DIAGNOSTIC_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const DIAGNOSTIC_RUN_HISTORY: usize = 8;

fn os_release() -> (String, String) {
    let text = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let mut name = "Linux".to_string();
    let mut version = String::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
            name = value.trim_matches('"').to_string();
        } else if let Some(value) = line.strip_prefix("VERSION_ID=") {
            version = value.trim_matches('"').to_string();
        }
    }
    (name, version)
}

pub fn write_message(app: &AppHandle, level: &str, message: &str) -> Result<(), String> {
    crate::logging::write_message(app, level, message)
}

fn boot_diagnostics(app: &AppHandle) -> Value {
    let (os, version) = os_release();
    let displays = app
        .available_monitors()
        .map(|monitors| {
            monitors
                .iter()
                .map(|m| json!({"device_name": m.name(), "name": m.name()}))
                .collect::<Vec<_>>()
        })
        .ok();
    json!({
        "system": {
            "os": "Linux",
            "os_version": version,
            "os_build": null,
            "architecture": std::env::consts::ARCH,
            "model": os,
        },
        "runtime": {
            "webview_engine": "WebKitGTK",
            "webview_version": null,
            "tauri": tauri::VERSION,
            "reconstructed_backend": true,
        },
        "cpu": { "name": null, "physical_cores": null, "logical_cores": null },
        "memory": { "total_bytes": null },
        "gpus": null,
        "display_names": displays,
    })
}

fn recent_diagnostic_runs() -> &'static Mutex<VecDeque<String>> {
    static RUNS: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    RUNS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn validate_diagnostic_url(raw: &str, api: bool) -> Result<String, String> {
    let url =
        Url::parse(raw.trim()).map_err(|_| "network diagnostic url is invalid".to_string())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err("network diagnostic url must be an https origin".into());
    }
    let host = url.host_str().ok_or("network diagnostic url has no host")?;
    if api {
        if host != OFFICIAL_API_HOST {
            return Err("network diagnostic api host is not the official endpoint".into());
        }
    } else if host != OFFICIAL_API_HOST && !host.ends_with(OFFICIAL_ASSET_HOST_SUFFIX) {
        return Err("network diagnostic assets host is not an official endpoint".into());
    }
    Ok(host.to_owned())
}

async fn probe_diagnostic_host(host: &str) -> &'static str {
    match tokio::time::timeout(
        DIAGNOSTIC_CONNECT_TIMEOUT,
        tokio::net::TcpStream::connect((host, 443u16)),
    )
    .await
    {
        Ok(Ok(stream)) => {
            drop(stream);
            "complete"
        }
        Ok(Err(_)) => "network_error",
        Err(_) => "timeout",
    }
}

/// Remember a completed probe so a frontend retry reports `already_collected`.
/// Failed runs stay retryable: the frontend reuses a run id only when it did not
/// receive a result, and a transient outage must be able to recover.
fn remember_diagnostic_run(runs: &mut VecDeque<String>, run_id: &str, status: &str) {
    if status != "complete" {
        return;
    }
    runs.push_back(run_id.to_owned());
    while runs.len() > DIAGNOSTIC_RUN_HISTORY {
        runs.pop_front();
    }
}

/// Probe the official API and asset hosts for the settings diagnostics panel.
/// The frontend retries the same run id, so successful results are memoized per
/// run id to avoid repeating probes and to report `already_collected` on the
/// retry. Failed probes are not memoized so a retry can still recover.
#[derive(Serialize)]
pub(crate) struct NetworkDiagnosticsResult {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_source: Option<&'static str>,
}

#[tauri::command]
pub async fn run_network_diagnostics(
    app: AppHandle,
    region: String,
    api_base: String,
    assets_host: Option<String>,
    pre_release: bool,
    run_id: String,
) -> Result<NetworkDiagnosticsResult, String> {
    if cfg!(wuwa_global) {
        return Err("Native diagnostics are unavailable for GLOBAL".into());
    }
    let api_host = validate_diagnostic_url(&api_base, true)?;
    let assets_host = match assets_host.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(validate_diagnostic_url(raw, false)?),
        _ => None,
    };
    let region = region.trim().to_owned();
    if region.is_empty() {
        return Err("network diagnostic region is required".into());
    }
    let run_id = run_id.trim().to_owned();
    if run_id.is_empty() || run_id.len() > 128 {
        return Err("network diagnostic run id is invalid".into());
    }
    {
        let runs = recent_diagnostic_runs()
            .lock()
            .map_err(|_| "network diagnostic state poisoned")?;
        if runs.iter().any(|seen| seen == &run_id) {
            return Ok(NetworkDiagnosticsResult {
                status: "already_collected",
                resource_url: None,
                resource_source: None,
            });
        }
    }
    let api_status = probe_diagnostic_host(&api_host).await;
    let assets_status = match assets_host.as_deref() {
        Some(host) => Some(probe_diagnostic_host(host).await),
        None => None,
    };
    let status = if api_status != "complete" {
        api_status
    } else {
        assets_status.unwrap_or("complete")
    };
    let _ = write_message(
        &app,
        "info",
        &format!(
            "[NETWORK] diagnostics run={run_id} region={region} pre_release={pre_release} \
             api={api_host}:{api_status} assets={assets_status:?}"
        ),
    );
    let mut result = NetworkDiagnosticsResult {
        status,
        resource_url: None,
        resource_source: None,
    };
    if status == "complete" {
        if let Some(host) = assets_host {
            result.resource_url = Some(format!("https://{host}/app/json-host/latest_host.json"));
            result.resource_source = Some("native_assets_probe");
        }
    }
    if let Ok(mut runs) = recent_diagnostic_runs().lock() {
        remember_diagnostic_run(&mut runs, &run_id, status);
    }
    Ok(result)
}

#[derive(Deserialize)]
struct AppLogArgs {
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct AutostartArgs {
    #[serde(default)]
    enabled: Option<bool>,
}

pub(crate) fn write_app_log(app: &AppHandle, _label: &str, args: &Value) -> Result<Value, String> {
    let args = crate::ipc::parse_args::<AppLogArgs>(args)?;
    match (args.level, args.message) {
        (Some(level), Some(message)) => write_message(app, &level, &message).map(|_| Value::Null),
        _ => Err("write_app_log requires string level and message".into()),
    }
}

pub(crate) fn get_track_os_info(
    _app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let (_, version) = os_release();
    Ok(json!({"os": "Linux", "osVersion": version}))
}

pub(crate) fn get_boot_diagnostics(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    Ok(boot_diagnostics(app))
}

// The Linux rebuild has no signed updater; the UI falls back to "latest".
pub(crate) fn check_app_update(
    _app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    Ok(Value::Null)
}

pub(crate) fn is_devtools_hotkeys_build(
    _app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    Ok(json!(false))
}

pub(crate) fn is_internal_testing_build(
    _app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    Ok(json!(false))
}

pub(crate) fn is_elevated_autostart_enabled(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    app.autolaunch()
        .is_enabled()
        .map(Value::from)
        .map_err(|e| e.to_string())
}

pub(crate) fn set_elevated_autostart(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let enabled = crate::ipc::parse_args::<AutostartArgs>(args)?.enabled;
    match enabled {
        Some(true) => app
            .autolaunch()
            .enable()
            .map(|_| Value::Null)
            .map_err(|e| e.to_string()),
        Some(false) => app
            .autolaunch()
            .disable()
            .map(|_| Value::Null)
            .map_err(|e| e.to_string()),
        None => Err("set_elevated_autostart requires boolean enabled".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_accept_only_official_https_hosts() {
        assert_eq!(
            validate_diagnostic_url("https://api-mc-wuwatappo.kurogames-global.com", true).unwrap(),
            "api-mc-wuwatappo.kurogames-global.com"
        );
        assert_eq!(
            validate_diagnostic_url("https://mc-wuwatappo.kurogames-global.com", false).unwrap(),
            "mc-wuwatappo.kurogames-global.com"
        );
        assert!(
            validate_diagnostic_url("http://api-mc-wuwatappo.kurogames-global.com", true).is_err()
        );
        assert!(validate_diagnostic_url("https://example.com", true).is_err());
        assert!(validate_diagnostic_url("https://example.com", false).is_err());
        assert!(
            validate_diagnostic_url("https://api-mc-wuwatappo.kurogames-global.com", false).is_ok()
        );
    }

    #[test]
    fn diagnostics_memoize_only_complete_runs() {
        let mut runs = VecDeque::new();
        remember_diagnostic_run(&mut runs, "timeout-run", "timeout");
        assert!(runs.is_empty());
        remember_diagnostic_run(&mut runs, "complete-run", "complete");
        assert_eq!(runs.len(), 1);
        for index in 0..DIAGNOSTIC_RUN_HISTORY + 2 {
            remember_diagnostic_run(&mut runs, &format!("run-{index}"), "complete");
        }
        assert_eq!(runs.len(), DIAGNOSTIC_RUN_HISTORY);
        assert_eq!(runs.back().map(String::as_str), Some("run-9"));
    }
}
