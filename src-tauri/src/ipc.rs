//! Single source of truth for the native IPC command surface.
//!
//! Each entry declares the command name, the windows allowed to invoke it, how
//! it is executed, and its handler. JSON bridge commands dispatch through the
//! function pointer stored in the registry; typed Tauri commands are generated
//! by `tauri::generate_handler!` from the same entry list, so registering a
//! command and exposing its handler cannot drift apart.
//!
//! Window scopes are derived from the official frontend chunks (the shared
//! entry chunk is loaded by every window), the local bridge scripts, and the
//! existing backend validation. Commands reachable from shared or dynamically
//! imported chunks explicitly allow every legal window label.

use serde::de::DeserializeOwned;
use serde_json::Value;
use tauri::{ipc::Invoke, AppHandle};

/// Webview window labels created by `windows::build_window` and
/// `windows::show_aux`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Main,
    Login,
    LoginDevices,
    About,
    Panel,
    Update,
    OssNotice,
    Toast,
}

impl Window {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 8] = [
        Self::Main,
        Self::Login,
        Self::LoginDevices,
        Self::About,
        Self::Panel,
        Self::Update,
        Self::OssNotice,
        Self::Toast,
    ];

    pub(crate) const fn from_label(label: &str) -> Option<Self> {
        match label.as_bytes() {
            b"main" => Some(Self::Main),
            b"login" => Some(Self::Login),
            b"login-devices" => Some(Self::LoginDevices),
            b"about" => Some(Self::About),
            b"panel" => Some(Self::Panel),
            b"update" => Some(Self::Update),
            b"oss-notice" => Some(Self::OssNotice),
            b"toast" => Some(Self::Toast),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Login => "login",
            Self::LoginDevices => "login-devices",
            Self::About => "about",
            Self::Panel => "panel",
            Self::Update => "update",
            Self::OssNotice => "oss-notice",
            Self::Toast => "toast",
        }
    }
}

/// A bit set of legal window labels. Unknown labels are never members.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowSet(u8);

impl WindowSet {
    const fn bit(window: Window) -> u8 {
        1 << window as u8
    }

    const fn contains(self, window: Window) -> bool {
        self.0 & Self::bit(window) != 0
    }
}

/// The windows allowed to invoke one command. `ALL` still accepts only labels
/// that name a real application window; unknown labels are rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowScope {
    all: bool,
    only: WindowSet,
}

impl WindowScope {
    pub(crate) const ALL: Self = Self {
        all: true,
        only: WindowSet(0),
    };
    pub(crate) const MAIN: Self = Self::one(Window::Main);
    pub(crate) const PANEL: Self = Self::one(Window::Panel);
    pub(crate) const UPDATE: Self = Self::one(Window::Update);
    pub(crate) const LOGIN: Self = Self::one(Window::Login);
    pub(crate) const LOGIN_DEVICES: Self = Self::one(Window::LoginDevices);

    const fn one(window: Window) -> Self {
        Self {
            all: false,
            only: WindowSet(WindowSet::bit(window)),
        }
    }

    pub(crate) const fn or(self, other: Self) -> Self {
        Self {
            all: self.all || other.all,
            only: WindowSet(self.only.0 | other.only.0),
        }
    }

    pub(crate) fn allows(self, label: &str) -> bool {
        match Window::from_label(label) {
            Some(window) => self.all || self.only.contains(window),
            None => false,
        }
    }

    #[cfg(test)]
    fn allows_any_legal_window(self) -> bool {
        Window::ALL
            .into_iter()
            .any(|window| self.allows(window.label()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Strategy {
    /// Mutable window/GTK state; dispatched with `run_on_main_thread`.
    MainThread,
    /// Filesystem, updater and autostart work, dispatched with
    /// `spawn_blocking`.
    Blocking,
    /// Commands registered directly with `tauri::generate_handler!`; their
    /// existing sync/async execution semantics are unchanged.
    Tauri,
}

pub(crate) type JsonHandler = fn(&AppHandle, &str, &Value) -> Result<Value, String>;

#[derive(Clone, Copy)]
enum Handler {
    Json(JsonHandler),
    Tauri,
}

pub(crate) struct Command {
    pub(crate) name: &'static str,
    pub(crate) scope: WindowScope,
    strategy: Strategy,
    handler: Handler,
}

impl Command {
    pub(crate) fn strategy(&self) -> Strategy {
        self.strategy
    }

    /// Reject invocations from windows outside the declared policy.
    pub(crate) fn authorize(&self, label: &str) -> Result<(), String> {
        if self.scope.allows(label) {
            Ok(())
        } else {
            Err(format!(
                "Command {} is not available to window {label}",
                self.name
            ))
        }
    }

    pub(crate) fn dispatch_json(
        &self,
        app: &AppHandle,
        label: &str,
        args: &Value,
    ) -> Result<Value, String> {
        match self.handler {
            Handler::Json(handler) => handler(app, label, args),
            Handler::Tauri => Err(format!("Command {} is not a JSON command", self.name)),
        }
    }
}

/// Decode top-level command arguments into a typed request.
pub(crate) fn parse_args<T: DeserializeOwned>(args: &Value) -> Result<T, String> {
    serde_json::from_value(args.clone()).map_err(|error| error.to_string())
}

/// Decode either `{ "payload": ... }` or the unwrapped payload object. The
/// official frontend sends the wrapped form for these commands; the fallback
/// preserves the previous bridge behaviour for direct callers.
pub(crate) fn parse_payload<T: DeserializeOwned>(args: &Value) -> Result<T, String> {
    let value = args.get("payload").unwrap_or(args);
    serde_json::from_value(value.clone()).map_err(|error| error.to_string())
}

macro_rules! ipc_commands {
    (
        $(
            $kind:ident $name:ident $scope:expr => $handler:path;
        )*
    ) => {
        pub(crate) const COMMANDS: &[Command] = &[
            $(
                ipc_commands!(@metadata $kind, $name, $scope, $handler)
            ),*
        ];

        pub(crate) fn dispatch_tauri(invoke: Invoke) -> bool {
            ipc_commands!(@dispatch invoke [ ] $( $kind $name $scope => $handler; )*)
        }
    };

    (@metadata json, $name:ident, $scope:expr, $handler:path) => {
        Command {
            name: stringify!($name),
            scope: $scope,
            strategy: Strategy::MainThread,
            handler: Handler::Json($handler),
        }
    };
    (@metadata blocking, $name:ident, $scope:expr, $handler:path) => {
        Command {
            name: stringify!($name),
            scope: $scope,
            strategy: Strategy::Blocking,
            handler: Handler::Json($handler),
        }
    };
    (@metadata tauri, $name:ident, $scope:expr, $handler:path) => {
        Command {
            name: stringify!($name),
            scope: $scope,
            strategy: Strategy::Tauri,
            handler: Handler::Tauri,
        }
    };

    (@dispatch $invoke:ident [ $($handlers:path,)* ]) => {
        {
            let handler: fn(Invoke) -> bool = tauri::generate_handler![ $($handlers),* ];
            handler($invoke)
        }
    };
    (@dispatch $invoke:ident [ $($handlers:path,)* ] tauri $name:ident $scope:expr => $handler:path; $($rest:tt)*) => {
        ipc_commands!(@dispatch $invoke [ $($handlers,)* $handler, ] $($rest)*)
    };
    (@dispatch $invoke:ident [ $($handlers:path,)* ] json $name:ident $scope:expr => $handler:path; $($rest:tt)*) => {
        ipc_commands!(@dispatch $invoke [ $($handlers,)* ] $($rest)*)
    };
    (@dispatch $invoke:ident [ $($handlers:path,)* ] blocking $name:ident $scope:expr => $handler:path; $($rest:tt)*) => {
        ipc_commands!(@dispatch $invoke [ $($handlers,)* ] $($rest)*)
    };
}

// Command registry.
//
// Scope evidence:
// - `WindowScope::ALL`: invoked from the shared entry chunk loaded by every
//   window, from a script injected into every window, or from the shared
//   dynamic modal chunk whose callers span multiple window routes.
// - `MAIN.or(PANEL)`: invoked from the shared `switchDisplayMonitor` chunk
//   statically imported by the main and panel windows.
// - `MAIN`: main route chunk or a bridge call guarded by `isMainWindow`.
// - `PANEL`: panel route chunk only.
// - `UPDATE`: update route chunk only.
// - `LOGIN`: `login_window_ready` is issued by the login window's patched
//   readiness listener and the handler has always required that label.
// - `MAIN.or(PANEL).or(LOGIN)`: `socket::validate_caller` already restricts
//   the WebSocket bridge to these three labels.
ipc_commands! {
    // Shared entry chunk, injected bridge, and shared modal chunk: every
    // legal window label.
    json close_about_window WindowScope::ALL => crate::windows::close_about_window;
    json close_login_window WindowScope::ALL => crate::windows::close_login_window;
    json close_oss_notice_window WindowScope::ALL => crate::windows::close_oss_notice_window;
    json close_update_window WindowScope::ALL => crate::windows::close_update_window;
    json open_about_window WindowScope::ALL => crate::windows::open_about_window;
    json open_login_window WindowScope::ALL => crate::windows::open_login_window;
    json open_oss_notice_window WindowScope::ALL => crate::windows::open_oss_notice_window;
    json open_update_window WindowScope::ALL => crate::windows::open_update_window;
    json open_login_devices_window WindowScope::ALL => crate::windows::open_login_devices_window;
    json set_latest_app_version WindowScope::ALL => crate::windows::set_latest_app_version;
    json resize_login_window_to_content WindowScope::ALL => crate::windows::resize_login_window_to_content;
    json hide_toast_overlay WindowScope::ALL => crate::windows::hide_toast_overlay;
    json is_force_update_locked WindowScope::ALL => crate::windows::is_force_update_locked;
    json open_maintenance_notice WindowScope::ALL => crate::windows::open_maintenance_notice;
    json restart_app WindowScope::ALL => crate::windows::restart_app;
    json show_toast_overlay WindowScope::ALL => crate::windows::show_toast_overlay;
    json sync_native_menu WindowScope::ALL => crate::windows::sync_native_menu;
    blocking write_app_log WindowScope::ALL => crate::system::write_app_log;
    blocking get_track_os_info WindowScope::ALL => crate::system::get_track_os_info;
    blocking get_login_device WindowScope::ALL => crate::system::get_login_device;
    blocking register_overseas_login_protocol WindowScope::ALL => crate::system::register_overseas_login_protocol;
    blocking check_app_update WindowScope::ALL => crate::updater::check;
    tauri load_key_press_count WindowScope::ALL => crate::storage::load_key_press_count;
    tauri save_key_press_count WindowScope::ALL => crate::storage::save_key_press_count;
    tauri load_cumulative_click_count WindowScope::ALL => crate::storage::load_cumulative_click_count;
    tauri save_cumulative_click_count WindowScope::ALL => crate::storage::save_cumulative_click_count;
    tauri load_reset_click_archive WindowScope::ALL => crate::storage::load_reset_click_archive;
    tauri run_network_diagnostics WindowScope::ALL => crate::system::run_network_diagnostics;
    tauri get_app_shortcuts WindowScope::ALL => crate::shortcuts::get_app_shortcuts;
    tauri set_shortcut_capture WindowScope::ALL => crate::shortcuts::set_shortcut_capture;
    tauri get_input_status WindowScope::ALL => crate::input::get_input_status;

    // switchDisplayMonitor: shared statically by the main and panel windows.
    json apply_main_window_position WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::apply_main_window_position;
    json close_panel_window WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::close_panel_window;
    json finish_main_window_monitor_switch WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::finish_main_window_monitor_switch;
    json get_main_desktop_safe_area WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::get_main_desktop_safe_area;
    json get_main_taskbar_insets WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::get_main_taskbar_insets;
    json open_panel_window WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::open_panel_window;
    json raise_panel_window_above_pets WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::raise_panel_window_above_pets;
    json set_main_window_fullscreen_shell WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::set_main_window_fullscreen_shell;
    json set_main_window_monitor_bounds WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::set_main_window_monitor_bounds;
    json set_panel_window_collapsed WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::set_panel_window_collapsed;
    json sync_aux_windows_to_main_monitor WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::sync_aux_windows_to_main_monitor;
    json sync_main_window_to_current_monitor WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::sync_main_window_to_current_monitor;
    json should_close_panel_on_toggle WindowScope::MAIN.or(WindowScope::PANEL) => crate::windows::should_close_panel_on_toggle;
    blocking is_elevated_autostart_enabled WindowScope::MAIN.or(WindowScope::PANEL) => crate::system::is_elevated_autostart_enabled;
    blocking set_elevated_autostart WindowScope::MAIN.or(WindowScope::PANEL) => crate::system::set_elevated_autostart;

    // Main route chunk or platform bridge call guarded by `isMainWindow`.
    json popup_main_dock_context_menu WindowScope::MAIN => crate::windows::popup_main_dock_context_menu;
    json report_webview_metrics WindowScope::MAIN => crate::windows::report_webview_metrics;
    json reset_local_data WindowScope::MAIN => crate::windows::reset_local_data;
    json set_main_force_cursor_ignore WindowScope::MAIN => crate::windows::set_main_force_cursor_ignore;
    json set_main_hit_region WindowScope::MAIN => crate::windows::set_main_hit_region;
    json set_main_skip_taskbar WindowScope::MAIN => crate::windows::set_main_skip_taskbar;
    json set_main_pet_sleeping WindowScope::MAIN => crate::windows::set_main_pet_sleeping;
    json set_main_swallow_mouse WindowScope::MAIN => crate::windows::set_main_swallow_mouse;
    json set_main_window_content_bounds WindowScope::MAIN => crate::windows::set_main_window_content_bounds;
    json set_native_input_cursor WindowScope::MAIN => crate::windows::set_native_input_cursor;
    json set_overlay_cursor WindowScope::MAIN => crate::windows::set_overlay_cursor;
    blocking get_boot_diagnostics WindowScope::MAIN => crate::system::get_boot_diagnostics;
    blocking is_devtools_hotkeys_build WindowScope::MAIN => crate::system::is_devtools_hotkeys_build;
    blocking is_internal_testing_build WindowScope::MAIN => crate::system::is_internal_testing_build;
    tauri resume_input_monitor WindowScope::MAIN => crate::input::resume_input_monitor;

    // Panel route chunk.
    tauri set_app_shortcuts WindowScope::PANEL => crate::shortcuts::set_app_shortcuts;
    json get_latest_app_version WindowScope::PANEL => crate::windows::get_latest_app_version;

    // Update route chunk.
    json exit_maintenance_app WindowScope::UPDATE => crate::windows::exit_maintenance_app;
    json get_app_update_detail WindowScope::UPDATE => crate::windows::get_app_update_detail;
    json get_maintenance_notice_payload WindowScope::UPDATE => crate::windows::get_maintenance_notice_payload;
    json has_maintenance_notice WindowScope::UPDATE => crate::windows::has_maintenance_notice;
    json hide_main_after_maintenance_notice_ready WindowScope::UPDATE => crate::windows::hide_main_after_maintenance_notice_ready;

    // quitApp: statically imported by main and panel, dynamically imported by
    // update.
    json exit_app WindowScope::MAIN.or(WindowScope::PANEL).or(WindowScope::UPDATE) => crate::windows::exit_app;
    json restart_desktop_app WindowScope::MAIN.or(WindowScope::PANEL).or(WindowScope::UPDATE) => crate::windows::restart_app;

    // Login modal readiness; the handler also enforces the label itself.
    json login_window_ready WindowScope::LOGIN => crate::windows::login_window_ready;

    // Login device list window.
    json close_login_devices_window WindowScope::LOGIN_DEVICES => crate::windows::close_login_devices_window;
    json get_login_devices_snapshot WindowScope::LOGIN_DEVICES => crate::windows::get_login_devices_snapshot;

    // WebSocket bridge; matches `socket::validate_caller`.
    tauri native_ws_connect WindowScope::MAIN.or(WindowScope::PANEL).or(WindowScope::LOGIN) => crate::socket::native_ws_connect;
    tauri native_ws_send WindowScope::MAIN.or(WindowScope::PANEL).or(WindowScope::LOGIN) => crate::socket::native_ws_send;
    tauri native_ws_close WindowScope::MAIN.or(WindowScope::PANEL).or(WindowScope::LOGIN) => crate::socket::native_ws_close;
}

pub(crate) fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::BTreeSet;

    const CONTRACTS: &str = include_str!("../../tests/contracts.json");

    /// Commands that exist only for the Linux bridge. Each entry names the
    /// committed script that issues the invoke.
    const LINUX_BRIDGE_COMMANDS: &[(&str, &str)] = &[
        ("restart_app", "scripts/frontend-patches.mjs (relaunch)"),
        (
            "report_webview_metrics",
            "scripts/platform.js (injected platform shim)",
        ),
        (
            "login_window_ready",
            "scripts/frontend-patches.mjs (login readiness listener)",
        ),
        (
            "get_input_status",
            "scripts/platform.js (injected platform shim)",
        ),
        (
            "resume_input_monitor",
            "scripts/platform.js (injected platform shim)",
        ),
        (
            "native_ws_connect",
            "scripts/websocket.js (injected WebSocket bridge)",
        ),
        (
            "native_ws_send",
            "scripts/websocket.js (injected WebSocket bridge)",
        ),
        (
            "native_ws_close",
            "scripts/websocket.js (injected WebSocket bridge)",
        ),
    ];

    fn official_runtime_commands(snapshot: &str, lock: &str, region: &str) -> BTreeSet<String> {
        let contract: Value = serde_json::from_str(snapshot).expect("valid contract snapshot");
        let upstream: Value = serde_json::from_str(lock).expect("valid upstream lock");
        assert_eq!(upstream["region"], region);
        assert_eq!(contract["sourceApplication"]["region"], region);
        assert_eq!(
            contract["sourceApplication"]["version"],
            upstream["version"]
        );
        let commands = contract["commands"]
            .as_array()
            .expect("contract has a commands array");
        commands
            .iter()
            .filter(|command| {
                command["kind"].as_str() == Some("application")
                    && command["scopes"].as_array().is_some_and(|scopes| {
                        scopes
                            .iter()
                            .any(|scope| scope.as_str() == Some("application-runtime"))
                    })
            })
            .map(|command| {
                command["name"]
                    .as_str()
                    .expect("contract command has a string name")
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn registry_matches_official_runtime_contract() {
        let official =
            official_runtime_commands(CONTRACTS, include_str!("../../upstream-cn.json"), "CN");
        let global = official_runtime_commands(
            include_str!("../../tests/contracts-global.json"),
            include_str!("../../upstream-global.json"),
            "GLOBAL",
        );
        assert_eq!(official, global, "regional runtime command sets diverged");
        assert_eq!(
            official.len(),
            68,
            "expected 68 official application-runtime commands"
        );

        let registered: BTreeSet<&str> = COMMANDS.iter().map(|command| command.name).collect();
        assert_eq!(
            registered.len(),
            COMMANDS.len(),
            "registry contains duplicate command names"
        );

        for name in &official {
            assert!(
                registered.contains(name.as_str()),
                "official runtime command `{name}` is not registered"
            );
        }

        let allowlist: BTreeSet<&str> = LINUX_BRIDGE_COMMANDS
            .iter()
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(
            allowlist.len(),
            LINUX_BRIDGE_COMMANDS.len(),
            "Linux bridge allowlist contains duplicate names"
        );
        for (name, source) in LINUX_BRIDGE_COMMANDS {
            assert!(
                registered.contains(name),
                "Linux bridge command `{name}` ({source}) is not registered"
            );
        }

        let mut bridge_count = 0;
        for command in COMMANDS {
            if official.contains(command.name) {
                continue;
            }
            bridge_count += 1;
            assert!(
                allowlist.contains(command.name),
                "command `{}` is neither in the official runtime contract nor in the Linux bridge allowlist",
                command.name
            );
        }
        assert_eq!(
            bridge_count,
            LINUX_BRIDGE_COMMANDS.len(),
            "registry and Linux bridge allowlist disagree"
        );
    }

    #[test]
    fn every_command_has_a_non_empty_window_policy_and_valid_labels() {
        for window in Window::ALL {
            assert_eq!(Window::from_label(window.label()), Some(window));
        }
        assert_eq!(Window::from_label("unknown"), None);

        for command in COMMANDS {
            assert!(
                command.scope.allows_any_legal_window(),
                "`{}` allows no window",
                command.name
            );
            assert!(
                !command.scope.allows("unknown"),
                "`{}` accepts an unknown window label",
                command.name
            );
        }
    }

    #[test]
    fn window_policies_cover_representative_commands() {
        let allows = |command: &str, label: &str| {
            find(command)
                .unwrap_or_else(|| panic!("missing command `{command}`"))
                .scope
                .allows(label)
        };

        assert!(allows("login_window_ready", "login"));
        assert!(!allows("login_window_ready", "main"));
        assert!(allows("report_webview_metrics", "main"));
        assert!(!allows("report_webview_metrics", "panel"));
        assert!(allows("resume_input_monitor", "main"));
        assert!(!allows("resume_input_monitor", "panel"));
        assert!(allows("set_app_shortcuts", "panel"));
        assert!(!allows("set_app_shortcuts", "main"));
        assert!(allows("exit_maintenance_app", "update"));
        assert!(!allows("exit_maintenance_app", "main"));
        assert!(allows("open_panel_window", "main"));
        assert!(allows("open_panel_window", "panel"));
        assert!(!allows("open_panel_window", "login"));
        assert!(allows("native_ws_connect", "panel"));
        assert!(allows("native_ws_connect", "login"));
        assert!(!allows("native_ws_connect", "update"));
        assert!(allows("get_login_devices_snapshot", "login-devices"));
        assert!(!allows("get_login_devices_snapshot", "main"));
        assert!(allows("close_login_devices_window", "login-devices"));
        assert!(!allows("close_login_devices_window", "login"));
        assert!(allows("get_latest_app_version", "panel"));
        assert!(!allows("get_latest_app_version", "main"));
        assert!(allows("restart_desktop_app", "update"));
        assert!(!allows("restart_desktop_app", "login"));
        assert!(allows("close_about_window", "toast"));
        assert!(allows("write_app_log", "oss-notice"));
        assert!(allows("load_cumulative_click_count", "about"));
    }
}
