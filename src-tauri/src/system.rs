use ring::digest::{digest, SHA256};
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

const API_HOST: &str = env!("WUWA_API_HOST");
const ASSET_HOST: &str = env!("WUWA_ASSET_HOST");
const REGION: &str = env!("WUWA_REGION_NAME");
const RESOURCE_URL: &str = env!("WUWA_RESOURCE_URL");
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

// Only a bare origin, with optional default port and root slash, is valid.
// Never use caller-supplied strings as DNS targets or resource URLs.
fn validate_diagnostic_url(raw: &str, host: &str) -> Result<(), String> {
    let authority = raw.strip_suffix('/').unwrap_or(raw);
    if authority
        .strip_prefix("https://")
        .map(|s| s.strip_suffix(":443").unwrap_or(s))
        != Some(host)
    {
        return Err("network diagnostic origin does not match this build".into());
    }
    Ok(())
}

fn diagnostic_targets(
    region: &str,
    api: &str,
    assets: Option<&str>,
) -> Result<Option<&'static str>, String> {
    if region != REGION {
        return Err("network diagnostic region does not match this build".into());
    }
    validate_diagnostic_url(api, API_HOST)?;
    if let Some(raw) = assets {
        validate_diagnostic_url(raw, ASSET_HOST)?;
        Ok(Some(ASSET_HOST))
    } else {
        Ok(None)
    }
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

async fn collect_diagnostics(
    assets_host: Option<&'static str>,
) -> (NetworkDiagnosticsResult, &'static str, Option<&'static str>) {
    let api_status = probe_diagnostic_host(API_HOST).await;
    let assets_status = match assets_host {
        Some(host) => Some(probe_diagnostic_host(host).await),
        None => None,
    };
    let status = if api_status != "complete" {
        api_status
    } else {
        assets_status.unwrap_or("complete")
    };
    let mut result = NetworkDiagnosticsResult {
        status,
        resource_url: None,
        resource_source: None,
    };
    if status == "complete" && assets_host.is_some() {
        result.resource_url = Some(RESOURCE_URL.to_owned());
        result.resource_source = Some("native_assets_probe");
    }
    (result, api_status, assets_status)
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
    let assets_host = diagnostic_targets(&region, &api_base, assets_host.as_deref())?;
    let api_host = API_HOST;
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
    let (result, api_status, assets_status) = collect_diagnostics(assets_host).await;
    let status = result.status;
    let _ = write_message(
        &app,
        "info",
        &format!(
            "[NETWORK] diagnostics region={region} pre_release={pre_release} api={api_host}:{api_status} assets={assets_status:?}"
        ),
    );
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

fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "Linux".to_owned())
}

fn machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .into_iter()
        .find_map(|path| {
            fs::read_to_string(path)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
}

fn login_device_id(machine: Option<&str>, host: &str) -> String {
    let seed = match machine.filter(|value| !value.is_empty()) {
        Some(machine) => format!("wuwatappo-linux:machine:{machine}"),
        None => format!("wuwatappo-linux:host:{host}"),
    };
    let hash = digest(&SHA256, seed.as_bytes());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = String::with_capacity(32);
    for byte in &hash.as_ref()[..16] {
        id.push(HEX[(byte >> 4) as usize] as char);
        id.push(HEX[(byte & 0x0f) as usize] as char);
    }
    id
}

fn login_device_name(host: &str) -> String {
    let name: String = host
        .chars()
        .filter(|character| !character.is_control())
        .take(32)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Linux".to_owned()
    } else {
        name.to_owned()
    }
}

fn login_device_payload(device_id: &str, device_name: &str) -> Value {
    json!({
        "device_id": device_id,
        "device_name": device_name,
        "platform": std::env::consts::OS,
    })
}

pub(crate) fn get_login_device(
    _app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    static DEVICE: OnceLock<(String, String)> = OnceLock::new();
    let (device_id, device_name) = DEVICE.get_or_init(|| {
        let host = hostname();
        let machine = machine_id();
        (
            login_device_id(machine.as_deref(), &host),
            login_device_name(&host),
        )
    });
    Ok(login_device_payload(device_id, device_name))
}

pub(crate) fn register_overseas_login_protocol(
    _app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    #[cfg(wuwa_global)]
    crate::auth_callback::register_protocol()?;
    Ok(Value::Null)
}

pub(crate) fn get_boot_diagnostics(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    Ok(boot_diagnostics(app))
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
    fn login_device_identity_is_stable_and_bounded() {
        let id = login_device_id(Some("machine-id"), "host");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(id, login_device_id(Some("machine-id"), "other-host"));
        assert_ne!(id, login_device_id(Some("another-id"), "host"));
        assert_eq!(login_device_id(None, "host"), login_device_id(None, "host"));
        assert_eq!(login_device_name("  my host  "), "my host");
        assert_eq!(login_device_name(""), "Linux");
        assert_eq!(login_device_name(&"x".repeat(40)).len(), 32);
    }

    #[test]
    fn login_device_payload_includes_the_platform() {
        let payload = login_device_payload("device-id", "host");
        assert_eq!(payload["device_id"].as_str(), Some("device-id"));
        assert_eq!(payload["device_name"].as_str(), Some("host"));
        assert_eq!(payload["platform"].as_str(), Some(std::env::consts::OS));
    }

    #[test]
    fn diagnostics_accept_only_official_https_hosts() {
        let (region, other, asset, foreign, pointer) = if cfg!(wuwa_global) {
            (
                "GLOBAL",
                "CN",
                "wutheringwaves-wuwatappo.kurogames-global.com",
                "mc-wuwatappo.kurogames-global.com",
                "latest-global_host.json",
            )
        } else {
            (
                "CN",
                "GLOBAL",
                "mc-wuwatappo.kurogames-global.com",
                "wutheringwaves-wuwatappo.kurogames-global.com",
                "latest_host.json",
            )
        };
        let api = format!("https://api-{asset}");
        let origin = format!("https://{asset}");
        assert_eq!(RESOURCE_URL, format!("{origin}/app/json-host/{pointer}"));
        assert_eq!(diagnostic_targets(region, &api, None).unwrap(), None);
        assert_eq!(
            diagnostic_targets(region, &api, Some(&format!("{origin}/"))).unwrap(),
            Some(asset)
        );
        assert!(diagnostic_targets(region, &format!("{api}:443/"), Some(&origin)).is_ok());
        for invalid in ["", other, "global", "cn", " CN"] {
            assert!(diagnostic_targets(invalid, &api, Some(&origin)).is_err());
        }
        assert!(diagnostic_targets(region, &format!("https://api-{foreign}"), None).is_err());
        assert!(diagnostic_targets(region, &api, Some(&format!("https://{foreign}"))).is_err());
        assert!(diagnostic_targets(region, &api, Some(&api)).is_err());
        assert!(diagnostic_targets(region, &origin, None).is_err());
        for host in [API_HOST, ASSET_HOST] {
            for invalid in [
                String::new(),
                "https://example.com".into(),
                format!("http://{host}"),
                format!("https://{host}.example"),
                format!("https://other.{host}"),
                format!("https://user@{host}"),
                format!("https://@{host}"),
                format!("https://{host}:444"),
                format!("https://{host}/x/.."),
                format!("https://{host}?key=x"),
                format!("https://{host}#"),
            ] {
                assert!(validate_diagnostic_url(&invalid, host).is_err());
            }
        }
    }

    #[tokio::test]
    #[ignore = "contacts the selected official API and asset hosts on port 443"]
    async fn live_regional_diagnostics() {
        let assets = diagnostic_targets(
            REGION,
            &format!("https://{API_HOST}"),
            Some(&format!("https://{ASSET_HOST}/")),
        )
        .unwrap();
        let (result, api, resources) = collect_diagnostics(assets).await;
        assert_eq!(api, "complete");
        assert_eq!(resources, Some("complete"));
        assert_eq!(result.status, "complete");
        assert_eq!(result.resource_url.as_deref(), Some(RESOURCE_URL));
        assert_eq!(result.resource_source, Some("native_assets_probe"));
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
