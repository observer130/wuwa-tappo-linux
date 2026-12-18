use crate::geometry::{work_area_insets, HitRegion};
use gtk::prelude::{Cast, ContainerExt, WidgetExt, WidgetExtManual};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex, RwLock,
    },
};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Rectangle};
use x11rb::rust_connection::RustConnection;

pub const COMMANDS: &[&str] = &[
    "apply_main_window_position",
    "close_about_window",
    "close_login_window",
    "close_oss_notice_window",
    "close_panel_window",
    "close_update_window",
    "exit_app",
    "exit_maintenance_app",
    "finish_main_window_monitor_switch",
    "get_app_update_detail",
    "get_main_desktop_safe_area",
    "get_main_taskbar_insets",
    "get_maintenance_notice_payload",
    "has_maintenance_notice",
    "hide_main_after_maintenance_notice_ready",
    "hide_toast_overlay",
    "is_force_update_locked",
    "open_about_window",
    "open_login_window",
    "open_maintenance_notice",
    "open_oss_notice_window",
    "open_panel_window",
    "open_update_window",
    "reset_local_data",
    "restart_app",
    "popup_main_dock_context_menu",
    "report_webview_metrics",
    "raise_panel_window_above_pets",
    "resize_login_window_to_content",
    "set_main_force_cursor_ignore",
    "set_main_hit_region",
    "set_main_skip_taskbar",
    "set_main_swallow_mouse",
    "set_main_window_content_bounds",
    "set_main_window_fullscreen_shell",
    "set_main_window_monitor_bounds",
    "set_native_input_cursor",
    "set_overlay_cursor",
    "set_panel_window_collapsed",
    "show_toast_overlay",
    "sync_aux_windows_to_main_monitor",
    "sync_main_window_to_current_monitor",
    "sync_native_menu",
    "login_window_ready",
];

#[derive(Default)]
pub struct WindowState {
    hit: RwLock<HitState>,
    update: Mutex<Value>,
    maintenance: Mutex<Option<Value>>,
    panel_collapsed: Mutex<bool>,
    pending_login: Mutex<Option<Value>>,
    login_ready: AtomicBool,
    auxiliary: RwLock<BTreeMap<String, HitRegion>>,
    main_geometry: RwLock<MainGeometry>,
    main_cursor: RwLock<Option<(f64, f64)>>,
    hit_synced: AtomicBool,
    hit_last: Mutex<Option<(usize, usize, bool, bool)>>,
    webview_scale: RwLock<Option<f64>>,
    shape: Mutex<Option<crate::shape::InputShape>>,
    shape_last: Mutex<Option<(u8, usize)>>,
    /// The cursor kind last commanded by the frontend. WebKitGTK re-asserts
    /// its DOM-derived cursor on state changes and the frontend never re-sends
    /// an unchanged kind, so the main loop re-applies this value while the
    /// pointer is inside the shaped region.
    desired_cursor: Mutex<Option<String>>,
    /// Last cursor error reported by the maintenance loop. Repeated failures
    /// with the same message would otherwise flood the log at the loop rate.
    cursor_warning: Mutex<Option<String>>,
}

impl WindowState {
    /// Geometry snapshot published by the main thread for the input worker.
    pub(crate) fn main_geometry(&self) -> Option<MainGeometry> {
        self.main_geometry
            .read()
            .ok()
            .and_then(|geometry| geometry.published())
    }

    /// Last pointer position sampled on the main thread; the input worker's
    /// fallback when its X11 pointer query is unavailable.
    pub(crate) fn main_cursor_position(&self) -> Option<(f64, f64)> {
        self.main_cursor.read().ok().and_then(|cursor| *cursor)
    }

    fn publish_main_geometry(&self, geometry: MainGeometry) -> Result<(), String> {
        *self.main_geometry.write().map_err(err)? = geometry;
        Ok(())
    }

    fn update_main_dpr(&self, dpr: f64) {
        if let Ok(mut geometry) = self.main_geometry.write() {
            geometry.dpr = dpr;
        }
    }

    fn publish_main_cursor(&self, position: Option<(f64, f64)>) {
        if let Ok(mut cursor) = self.main_cursor.write() {
            *cursor = position;
        }
    }

    /// Whether the frontend temporarily swallowed the whole window (dock drag
    /// or native click forwarding). Live pointer coordinates are valid then even
    /// when the pointer is outside the normal hit regions.
    pub(crate) fn swallow_active(&self) -> bool {
        self.hit.read().map(|hit| hit.swallow).unwrap_or(false)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct MainGeometry {
    /// Tauri logical window origin, in the units of `tauri_scale`.
    pub(crate) origin_x: f64,
    pub(crate) origin_y: f64,
    pub(crate) tauri_scale: f64,
    /// WebKit device pixel ratio reported through `report_webview_metrics`.
    pub(crate) dpr: f64,
    pub(crate) available: bool,
}

impl MainGeometry {
    /// Only snapshots published with valid numbers may be consumed by the
    /// input worker; the initial default value and failed refreshes stay hidden.
    fn published(self) -> Option<Self> {
        (self.available
            && self.origin_x.is_finite()
            && self.origin_y.is_finite()
            && self.tauri_scale.is_finite()
            && self.tauri_scale > 0.0
            && self.dpr.is_finite()
            && self.dpr > 0.0)
            .then_some(self)
    }

    /// Convert a payload position in Tauri logical units to the CSS position
    /// used by the frontend hit regions.
    pub(crate) fn payload_to_css(self, x: f64, y: f64) -> (f64, f64) {
        let scale = self.tauri_scale.max(f64::EPSILON);
        (
            x / scale - self.origin_x / scale,
            y / scale - self.origin_y / scale,
        )
    }
}

#[derive(Default)]
struct HitState {
    regions: Vec<HitRegion>,
    input_regions: Vec<HitRegion>,
    window_passthrough: bool,
    /// Official 1.0.6 flag: while a treasure chest is ready in game mode the
    /// frontend narrows `input_regions` to the reward buttons. The XShape must
    /// follow that set even though `window_passthrough` stays false; otherwise
    /// the full pet silhouette keeps swallowing clicks outside the buttons.
    chest_only_input: bool,
    force_ignore: bool,
    monitor_ignore: bool,
    swallow: bool,
}

/// Whether the shape must drop every input rectangle. Only the monitor latch
/// qualifies. The frontend's `set_main_force_cursor_ignore(true)` marks the
/// fullscreen shell as passthrough and relies on its global hook stream,
/// which reports true pointer coordinates even outside the window, to deliver
/// the next interaction. Wayland has no equivalent stream, so the XShape
/// region stays interactive — it is the only source of pointer truth over the
/// pet — and the flag is kept for bookkeeping only.
fn ignores_input(hit: &HitState) -> bool {
    hit.monitor_ignore
}

/// The region set that drives the main window's XShape.
///
/// `input_regions` is the frontend's input-only set. It is authoritative when
/// the window is passthrough or when the official 1.0.6 chest-only mode
/// restricts interaction to the reward buttons; otherwise the full visual
/// `regions` are used.
fn active_input_regions(hit: &HitState) -> &[HitRegion] {
    if hit.window_passthrough || hit.chest_only_input {
        &hit.input_regions
    } else {
        &hit.regions
    }
}

fn apply_hit_update(hit: &mut HitState, update: HitUpdate) -> (usize, usize) {
    hit.regions = update.regions;
    if update.update_native_input {
        hit.input_regions = update.input_regions;
    }
    hit.window_passthrough = update.window_passthrough;
    hit.chest_only_input = update.chest_only_input;
    // The first region sync after startup, or after a drag restored
    // passthrough, re-enables the interactive shape. Monitor switching has its
    // own latch, so this must not be confused with it.
    hit.force_ignore = false;
    (hit.regions.len(), hit.input_regions.len())
}

/// Log deduplication key for `set_main_hit_region`. Region counts alone miss
/// state-only changes such as toggling chest-only mode while the shape stays
/// the same size.
fn hit_log_signature(counts: (usize, usize), hit: &HitState) -> (usize, usize, bool, bool) {
    (
        counts.0,
        counts.1,
        hit.window_passthrough,
        hit.chest_only_input,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HitUpdate {
    regions: Vec<HitRegion>,
    #[serde(default)]
    input_regions: Vec<HitRegion>,
    #[serde(default)]
    update_native_input: bool,
    #[serde(default)]
    window_passthrough: bool,
    #[serde(default)]
    chest_only_input: bool,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn main_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "Main window is unavailable".into())
}

/// CSS pixels per physical pixel as seen by the embedded WebKit view.
///
/// Tauri/tao reports the X11 monitor scale (often 1.0), while GTK may apply a
/// fractional XSettings scale such as 1.5. Hit regions arrive in CSS pixels, so
/// every pointer comparison has to use the value reported by the webview.
/// The fallback reads a Tauri window getter and must stay on the main thread;
/// the input worker consumes the published `MainGeometry` snapshot instead.
pub fn webview_scale(app: &AppHandle) -> f64 {
    let reported = app
        .try_state::<WindowState>()
        .and_then(|state| state.webview_scale.read().ok().and_then(|value| *value));
    reported
        .filter(|value| value.is_finite() && *value > 0.0)
        .or_else(|| {
            app.get_webview_window("main")
                .and_then(|window| window.scale_factor().ok())
        })
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0)
}

/// Multiplier converting CSS pixels to the logical units Tauri uses for window
/// sizes and positions. When Tauri's X11 scale matches WebKit's DPR this is 1.
fn css_to_logical(app: &AppHandle) -> f64 {
    let tauri_scale = app
        .get_webview_window("main")
        .and_then(|window| window.scale_factor().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0);
    (webview_scale(app) / tauri_scale).max(f64::EPSILON)
}

/// Scripts every window depends on: the WebSocket bridge and the platform
/// shims (input-group hints, log redaction, webview metrics, suppressed input
/// events).
fn initialize(label: &str) -> Result<String, String> {
    let mut initialization = format!(
        "{}\n{}",
        include_str!("../../scripts/websocket.js"),
        include_str!("../../scripts/platform.js")
    );
    if label == "main" && cfg!(debug_assertions) && std::env::args().any(|arg| arg == "--self-test")
    {
        initialization.push_str(include_str!("../../scripts/runtime-smoke.js"));
    }
    Ok(initialization)
}

/// Login-only enhancement, injected as its own script so a top-level failure
/// in it cannot take down the shared cookie/WebSocket shims.
fn login_history_script(label: &str) -> &'static str {
    if label == "login" {
        include_str!("../../scripts/login-account-history.js")
    } else {
        ""
    }
}

fn refresh_geometry(app: &AppHandle, label: &str) -> Result<(), String> {
    let window = app
        .get_webview_window(label)
        .ok_or("Window geometry unavailable")?;
    let scale = window.scale_factor().map_err(err)?;
    let pos = window.inner_position().map_err(err)?;
    let state = app.state::<WindowState>();
    // Auxiliary hit tests compare against the CSS space the frontend uses.
    let dpr = webview_scale(app);
    if label == "main" {
        state.publish_main_geometry(MainGeometry {
            origin_x: pos.x as f64,
            origin_y: pos.y as f64,
            tauri_scale: scale,
            dpr,
            available: true,
        })?;
    } else if label != "toast" {
        let pos = window.outer_position().map_err(err)?;
        let size = window.outer_size().map_err(err)?;
        state.auxiliary.write().map_err(err)?.insert(
            label.to_string(),
            HitRegion {
                left: pos.x as f64 / dpr,
                top: pos.y as f64 / dpr,
                width: size.width as f64 / dpr,
                height: size.height as f64 / dpr,
                member_id: None,
            },
        );
    }
    Ok(())
}

/// Sample the GDK pointer position on the main thread so the input worker's
/// fallback never dispatches a Tauri window getter from its own thread.
fn refresh_main_cursor(app: &AppHandle) {
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let position = app
        .get_webview_window("main")
        .and_then(|window| window.cursor_position().ok())
        .map(|position| (position.x, position.y));
    state.publish_main_cursor(position);
}

fn apply_main_input_shape(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<WindowState>();
    let dpr = webview_scale(app);
    let (mode, rectangles) = {
        let hit = state.hit.read().map_err(err)?;
        if hit.swallow {
            let mode = 2;
            let size = main_window(app)?.inner_size().map_err(err)?;
            (
                mode,
                vec![Rectangle {
                    x: 0,
                    y: 0,
                    width: size.width.min(u16::MAX as u32) as u16,
                    height: size.height.min(u16::MAX as u32) as u16,
                }],
            )
        } else if ignores_input(&hit) {
            (0, Vec::new())
        } else {
            let regions = active_input_regions(&hit);
            let mode = 1;
            (
                mode,
                regions
                    .iter()
                    .filter(|region| region.is_valid() && region.width > 0. && region.height > 0.)
                    .map(|region| Rectangle {
                        x: (region.left * dpr).round().clamp(0., i16::MAX as f64) as i16,
                        y: (region.top * dpr).round().clamp(0., i16::MAX as f64) as i16,
                        width: (region.width * dpr).round().clamp(1., u16::MAX as f64) as u16,
                        height: (region.height * dpr).round().clamp(1., u16::MAX as f64) as u16,
                    })
                    .collect(),
            )
        }
    };
    let mut shape = state.shape.lock().map_err(err)?;
    if shape.is_none() {
        *shape = Some(crate::shape::InputShape::for_window(&main_window(app)?)?);
    }
    let result = shape
        .as_ref()
        .ok_or("Input shape is unavailable")?
        .apply(&rectangles);
    match &result {
        Ok(()) => {
            if mode != 2 {
                // Witness fast region transitions against the latest pointer
                // sample: the 33ms poll can step over a 26ms union-then-final
                // churn during a dock drag release, and a parked pointer needs
                // that uncovered moment to allow the later region re-entry.
                // The witness is taken after a successful apply and without
                // consulting the inside flag: the leave notification for a
                // shape change reaches the GTK thread after the apply, so
                // gating on it would drop exactly these transitions.
                if let Some(monitor) = app.try_state::<crate::input::InputMonitor>() {
                    let uncovered = crate::input::shape_uncovered(
                        mode == 0,
                        monitor.pointer_sample(),
                        |x, y| main_shape_covers(app, x, y),
                    );
                    if uncovered {
                        monitor.mark_pointer_uncovered();
                    }
                }
            }
            let signature = (mode, rectangles.len());
            let changed = state
                .shape_last
                .lock()
                .map(|mut last| last.replace(signature) != Some(signature))
                .unwrap_or(false);
            if changed {
                let message = format!(
                    "[SHAPE] mode={} rects={}",
                    match mode {
                        2 => "full",
                        1 => "regions",
                        _ => "empty",
                    },
                    rectangles.len()
                );
                let _ = crate::system::write_message(app, "info", &message);
            }
        }
        Err(error) => {
            let message = format!("[SHAPE] apply failed: {error}");
            let _ = crate::system::write_message(app, "warn", &message);
            // The frontend retries native input synchronization when its shape
            // and pointer witness drift apart.
            let _ = app.emit("native-input-sync-failed", ());
        }
    }
    result
}

/// Whether the current main-window input shape covers the given window
/// relative CSS coordinate. Mirrors the mode-1 branch of
/// `apply_main_input_shape` so the input worker can detect a region that
/// appeared around a stationary pointer — KWin generates no EnterNotify for
/// that case.
pub(crate) fn main_shape_covers(app: &AppHandle, css_x: f64, css_y: f64) -> bool {
    let Some(state) = app.try_state::<WindowState>() else {
        return false;
    };
    let Ok(hit) = state.hit.read() else {
        return false;
    };
    if hit.swallow || hit.monitor_ignore {
        return false;
    }
    let regions = active_input_regions(&hit);
    regions
        .iter()
        .any(|region| region.is_valid() && region.contains(css_x, css_y))
}

/// The shaped X11 window receives crossing notifications when the pointer
/// enters or leaves the pet's input region. On X11 the events can be delivered
/// to the native child that owns the pointer (the WebKit view), not only to the
/// toplevel, so handlers are installed on every native widget in the window
/// hierarchy.
fn watch_main_pointer_crossing(app: &AppHandle) -> Result<(), String> {
    let gtk_window = main_window(app)?.gtk_window().map_err(err)?;
    install_crossing_handlers(gtk_window.upcast_ref::<gtk::Widget>(), app);
    Ok(())
}

fn install_crossing_handlers(widget: &gtk::Widget, app: &AppHandle) {
    {
        widget.add_events(
            gtk::gdk::EventMask::ENTER_NOTIFY_MASK | gtk::gdk::EventMask::LEAVE_NOTIFY_MASK,
        );
        let handle = app.clone();
        widget.connect_leave_notify_event(move |_, _| {
            if let Some(monitor) = handle.try_state::<crate::input::InputMonitor>() {
                // Stop the polling loop before forwarding the leave: XWayland
                // keeps reporting the frozen last-inside position, and that
                // sample must not re-open the hover after the synthetic move
                // below closes it.
                monitor.mark_pointer_left();
            }
            emit_pointer_leave(&handle);
            gtk::glib::Propagation::Proceed
        });
        let handle = app.clone();
        widget.connect_enter_notify_event(move |_, _| {
            if let Some(monitor) = handle.try_state::<crate::input::InputMonitor>() {
                monitor.mark_pointer_entered();
            }
            gtk::glib::Propagation::Proceed
        });
    }
    if let Some(container) = widget.downcast_ref::<gtk::Container>() {
        for child in container.children() {
            install_crossing_handlers(&child, app);
        }
    }
}

/// Cursor names vary by theme and server age: bare Xvfb resolves "grab" but
/// not "default", older servers only know the core-font names. Try the CSS
/// name first (the official Windows glyph), then the traditional aliases.
fn resolve_cursor(display: &gtk::gdk::Display, kind: &str) -> Option<gtk::gdk::Cursor> {
    let candidates: &[&str] = match kind {
        "pointer" => &["pointer", "hand2", "hand"],
        "grab" => &["grab", "closed-hand", "hand2"],
        "grabbing" => &["grabbing", "closed-hand", "hand2"],
        _ => &["default", "left_ptr", "arrow"],
    };
    candidates
        .iter()
        .find_map(|name| gtk::gdk::Cursor::from_name(display, name))
}

/// The frontend drives the dock pet's hover cursor through this command: the
/// CSS has no cursor rule on the pet body (only the room cats and the chest
/// buttons do), and on Windows the global input hook makes the window
/// cursor authoritative. On X11 the displayed cursor is the one defined by
/// the deepest window under the pointer, so a toplevel-only update is always
/// overridden by the WebKit view's own cursor. Walk the whole GDK window
/// tree and set the cursor on every layer, the WebKit view included.
fn set_native_cursor(app: &AppHandle, kind: &str) -> Result<(), String> {
    let window = main_window(app)?;
    let cursor = match kind {
        "pointer" => tauri::CursorIcon::Hand,
        "grab" => tauri::CursorIcon::Grab,
        "grabbing" => tauri::CursorIcon::Grabbing,
        _ => tauri::CursorIcon::Default,
    };
    window.set_cursor_icon(cursor).map_err(err)?;
    let gtk_window = window.gtk_window().map_err(err)?;
    let gdk_window = gtk_window.window().ok_or("Main window is not realized")?;
    let display = gtk_window.display();
    let cursor =
        resolve_cursor(&display, kind).ok_or_else(|| format!("Unknown cursor kind '{kind}'"))?;
    set_cursor_tree(&gdk_window, Some(&cursor));
    Ok(())
}

fn set_cursor_tree(gdk_window: &gtk::gdk::Window, cursor: Option<&gtk::gdk::Cursor>) {
    gdk_window.set_cursor(cursor);
    for child in gdk_window.children() {
        set_cursor_tree(&child, cursor);
    }
}

/// Re-apply the frontend-commanded cursor on the main window's GDK tree while
/// the pointer is inside the shaped region. WebKitGTK recomputes its
/// DOM-derived cursor on state changes (hover UI mounting, CSS transitions)
/// and asserts it on the view's window, silently overwriting the tree walk
/// done for the original command; on Windows the global hook keeps feeding
/// moves and `SetCursor` is window-global, but on X11 the frontend's `er`
/// latch never re-sends an unchanged kind, so native maintenance is the only
/// writer that can win. Runs on the main GTK loop, which also keeps it
/// working when the evdev monitor is unavailable.
fn reassert_main_cursor(app: &AppHandle) {
    let inside = app
        .try_state::<crate::input::InputMonitor>()
        .is_some_and(|monitor| monitor.pointer_inside());
    if !inside {
        return;
    }
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let Some(kind) = state
        .desired_cursor
        .lock()
        .ok()
        .and_then(|desired| desired.clone())
    else {
        return;
    };
    match set_native_cursor(app, &kind) {
        Ok(()) => {
            if let Ok(mut last) = state.cursor_warning.lock() {
                *last = None;
            }
        }
        Err(error) => {
            // The command path already logged the first failure; the loop must
            // not repeat the same message 30 times per second (the log rotates
            // at 2 MiB).
            let first_report = state
                .cursor_warning
                .lock()
                .map(|mut last| {
                    if last.as_deref() == Some(error.as_str()) {
                        false
                    } else {
                        *last = Some(error.clone());
                        true
                    }
                })
                .unwrap_or(true);
            if first_report {
                let _ = crate::system::write_message(
                    app,
                    "warn",
                    &format!("[CURSOR] re-assert '{kind}' failed: {error}"),
                );
            }
        }
    }
}

/// Apply a frontend cursor command: update the native cursor, remember the
/// kind for the maintenance loop, and point the stylesheet at the same kind.
fn apply_cursor_command(app: &AppHandle, kind: &str) -> Result<(), String> {
    // Remember and mirror the intent before touching the native cursor. The
    // 33ms maintenance loop retries the native side, and the stylesheet has to
    // follow the commanded kind even when this theme cannot resolve it;
    // otherwise WebKit keeps computing its own cursor and the two writers
    // disagree again.
    if let Some(state) = app.try_state::<WindowState>() {
        if let Ok(mut desired) = state.desired_cursor.lock() {
            *desired = Some(kind.to_string());
        }
    }
    mirror_cursor_to_stylesheet(app, kind);
    if let Err(error) = set_native_cursor(app, kind) {
        let message = format!("[CURSOR] native cursor '{kind}' failed: {error}");
        let _ = crate::system::write_message(app, "warn", &message);
    }
    Ok(())
}

/// Mirror the commanded kind into the stylesheet custom property that the dock
/// pet subtree resolves its cursor from. WebKitGTK re-derives the cursor from
/// CSS for the element under the pointer on every move, so a stylesheet that
/// disagrees with the native cursor produces two competing kinds and the pet
/// flickers. The official frontend already commands the right kind per
/// position (hand while dragging is enabled, arrow once it is disabled,
/// pointer over the chest); the stylesheet follows that value instead of
/// hard-coding one.
fn mirror_cursor_to_stylesheet(app: &AppHandle, kind: &str) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let script =
        format!("document.documentElement.style.setProperty('--wuwa-pet-cursor','{kind}')");
    if let Err(error) = window.eval(&script) {
        let _ = crate::system::write_message(
            app,
            "warn",
            &format!("[CURSOR] mirror '{kind}' into the stylesheet failed: {error}"),
        );
    }
}

/// Re-apply the mirrored kind so the stylesheet recovers the value after the
/// frontend reloads its document (login, session restore), which drops the
/// inline property while the commanded kind is still latched natively.
fn resync_stylesheet_cursor(app: &AppHandle) {
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let Some(kind) = state
        .desired_cursor
        .lock()
        .ok()
        .and_then(|desired| desired.clone())
    else {
        return;
    };
    mirror_cursor_to_stylesheet(app, &kind);
}

/// A swallow (native click forwarding or dock drag) temporarily makes the whole
/// window interactive. A leave then means the pointer left the window, not the
/// pet, and feeding a synthetic position into the official drag handler would
/// teleport the dock. Only the region-shaped state reports a pet hover leaving.
fn emit_pointer_leave(app: &AppHandle) {
    if app
        .try_state::<WindowState>()
        .is_some_and(|state| state.swallow_active())
    {
        return;
    }
    match app.try_state::<crate::input::InputMonitor>() {
        Some(monitor) => monitor.emit_pointer_leave(app),
        None => {
            let _ = app.emit("mouse-leave", ());
        }
    }
}

fn build_window(
    app: &AppHandle,
    label: &str,
    route: &str,
    size: (f64, f64),
    focus: bool,
) -> Result<WebviewWindow, String> {
    let css_scale = css_to_logical(app);
    let window = WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::App(format!("index.html#{route}").into()),
    )
    .title(if label == "main" {
        "Wuwa Tappo CN Linux"
    } else {
        "Wuwa Tappo"
    })
    .initialization_script(initialize(label)?)
    .initialization_script(login_history_script(label))
    .on_page_load(|window, payload| {
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
            crate::socket::close_window(window.app_handle(), window.label());
            // A reload replaces the JS listener that acknowledges
            // `login_window_ready`, and may leave shortcut capture latched in
            // a destroyed document. Reset the native half of both protocols.
            if window.label() == "login" {
                if let Some(state) = window.app_handle().try_state::<WindowState>() {
                    state.login_ready.store(false, Ordering::Release);
                }
            }
            if window.label() == "panel" {
                crate::shortcuts::shared(window.app_handle()).set_capture(false);
            }
        }
    })
    .inner_size(size.0 * css_scale, size.1 * css_scale)
    // Every official route is a rounded card. An opaque native window leaves
    // its white background visible around those corners (panel/login/about).
    .transparent(true)
    .decorations(false)
    .shadow(false)
    // Only the main pet follows the official "show taskbar icon" setting.
    // Panel/login/about/update/toast are auxiliary tool windows and must not
    // add separate taskbar entries.
    .skip_taskbar(label != "main")
    // The login window must stay GTK-resizable: GTK silently ignores
    // GtkWindow::resize on non-resizable windows, and the official frontend
    // drives the login card through `resize_login_window_to_content`. Fixed
    // min=max constraints (set right after the build) keep the size locked,
    // so the WM never offers interactive resizing.
    .resizable(label == "panel" || label == "login")
    .maximizable(false)
    .visible(false)
    .focused(focus)
    .focusable(focus)
    .always_on_top(true)
    .disable_drag_drop_handler()
    .build()
    .map_err(err)?;
    if label == "panel" {
        window
            .set_min_size(Some(LogicalSize::new(1100. * css_scale, 760. * css_scale)))
            .map_err(err)?;
    }
    if label == "login" {
        // Fixed-size card like the official client, but GTK-resizable so the
        // content fit can actually apply. tao converts these constraints to
        // physical pixels with the GTK scale, which is what css_scale
        // already compensates for.
        let fixed = LogicalSize::new(size.0 * css_scale, size.1 * css_scale);
        window.set_min_size(Some(fixed)).map_err(err)?;
        window.set_max_size(Some(fixed)).map_err(err)?;
    }
    window.on_window_event({
        let app = app.clone();
        let label = label.to_string();
        move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                crate::socket::close_window(&app, &label);
                if label == "panel" {
                    // Never leave shortcut recording latched after the panel goes away.
                    crate::shortcuts::shared(&app).set_capture(false);
                }
                if label == "login" {
                    // A replacement login window must wait for its own readiness event.
                    app.state::<WindowState>()
                        .login_ready
                        .store(false, Ordering::Release);
                }
            }
            if matches!(
                event,
                tauri::WindowEvent::Moved(_)
                    | tauri::WindowEvent::Resized(_)
                    | tauri::WindowEvent::ScaleFactorChanged { .. }
            ) {
                let tracked = label == "main"
                    || app
                        .state::<WindowState>()
                        .auxiliary
                        .read()
                        .is_ok_and(|windows| windows.contains_key(&label));
                if tracked {
                    if let Err(error) = refresh_geometry(&app, &label) {
                        eprintln!("Could not refresh {label} geometry: {error}");
                    }
                }
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if label == "main" {
                    // The official client hides to the tray on close. Without
                    // a usable tray, exit instead of leaving an unreachable
                    // process holding the single-instance lock.
                    if crate::menu::hide_main_to_tray(&app) {
                        return;
                    }
                    // Tearing down WebKit synchronously from a GTK window
                    // event deadlocks or aborts. Hide first, then terminate
                    // from a separate thread after the event handler returns.
                    // Tauri's graceful exit still runs GTK teardown in this
                    // state, so use the process exit path that leaves no
                    // lingering lock or webview child.
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                    }
                    std::thread::spawn(|| {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        std::process::exit(0);
                    });
                    return;
                }
                if let Ok(mut windows) = app.state::<WindowState>().auxiliary.write() {
                    windows.remove(&label);
                }
                if let Some(w) = app.get_webview_window(&label) {
                    if let Err(error) = w.hide() {
                        eprintln!("Could not hide {label}: {error}");
                    }
                }
                if label == "panel" {
                    // Closing through the WM button hides the window, so the
                    // Destroyed handler will not run. Release the shortcut
                    // recorder latch here as well.
                    crate::shortcuts::shared(&app).set_capture(false);
                    if let Err(error) = app.emit("cat-panel-window-closed", ()) {
                        eprintln!("Panel close event failed: {error}");
                    }
                }
                if label == "login" {
                    if let Err(error) = app.emit("cat-login-overlay", json!({"open":false})) {
                        eprintln!("Login close event failed: {error}");
                    }
                }
            }
        }
    });
    Ok(window)
}

fn show_aux(
    app: &AppHandle,
    label: &str,
    route: &str,
    size: (f64, f64),
) -> Result<(WebviewWindow, bool), String> {
    let existing = app.get_webview_window(label);
    let existed = existing.is_some();
    let window = match existing {
        Some(w) => w,
        None => build_window(app, label, route, size, true)?,
    };
    window.show().map_err(err)?;
    // A reused auxiliary window may carry a content-fit size (login), so
    // center it for its current size; a fresh one is still at `size`.
    center_on_main(app, &window, existed.then_some(size))?;
    window.set_focus().map_err(err)?;
    refresh_geometry(app, label)?;
    Ok((window, existed))
}

/// Work-area center for a window of `physical` size, in physical pixels.
/// Rounding is half away from zero (`f64::round`), which keeps the placement
/// symmetric around the work-area center when the difference is odd.
fn centered_work_area_position(
    origin: (f64, f64),
    work_size: (f64, f64),
    physical: (f64, f64),
) -> PhysicalPosition<i32> {
    PhysicalPosition::new(
        (origin.0 + (work_size.0 - physical.0) / 2.).round() as i32,
        (origin.1 + (work_size.1 - physical.1) / 2.).round() as i32,
    )
}

fn center_on_main(
    app: &AppHandle,
    window: &WebviewWindow,
    size: Option<(f64, f64)>,
) -> Result<(), String> {
    let main = main_window(app)?;
    let monitor = main
        .current_monitor()
        .map_err(err)?
        .or(main.primary_monitor().map_err(err)?)
        .ok_or("No display is available")?;
    let dpr = webview_scale(app);
    let physical = match size {
        Some((width, height)) => ((width * dpr).round(), (height * dpr).round()),
        None => {
            let size = window.outer_size().map_err(err)?;
            (size.width as f64, size.height as f64)
        }
    };
    let work = monitor.work_area();
    let target = centered_work_area_position(
        (work.position.x as f64, work.position.y as f64),
        (work.size.width as f64, work.size.height as f64),
        physical,
    );
    window.set_position(target).map_err(err)
}

fn fullscreen_shell(app: &AppHandle) -> Result<(), String> {
    let w = main_window(app)?;
    let monitor = w
        .current_monitor()
        .map_err(err)?
        .or(w.primary_monitor().map_err(err)?)
        .ok_or("No display is available")?;
    w.set_position(*monitor.position()).map_err(err)?;
    w.set_size(*monitor.size()).map_err(err)?;
    Ok(())
}

fn safe_area(app: &AppHandle) -> Result<Value, String> {
    let w = main_window(app)?;
    let m = w
        .current_monitor()
        .map_err(err)?
        .ok_or("No current display")?;
    let p = m.position();
    let s = m.size();
    let a = m.work_area();
    let insets = work_area_insets(
        (p.x as f64, p.y as f64, s.width as f64, s.height as f64),
        (
            a.position.x as f64,
            a.position.y as f64,
            a.size.width as f64,
            a.size.height as f64,
        ),
        webview_scale(app),
    );
    let (foreground, application_fullscreen, auto_hide_edge) = desktop_state(&m, &insets);
    Ok(json!({
        "insets": insets,
        "autoHideEdge": auto_hide_edge,
        "foregroundFullscreen": foreground,
        "foregroundApplicationFullscreen": application_fullscreen,
    }))
}

fn x11_property_u32(connection: &RustConnection, window: u32, property: u32) -> Vec<u32> {
    connection
        .get_property(false, window, property, AtomEnum::ANY, 0, 64)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .and_then(|reply| reply.value32().map(|values| values.collect()))
        .unwrap_or_default()
}

fn x11_intern(connection: &RustConnection, name: &str) -> Option<u32> {
    connection
        .intern_atom(false, name.as_bytes())
        .ok()?
        .reply()
        .ok()
        .map(|reply| reply.atom)
}

/// Foreground fullscreen and auto-hide taskbar state from EWMH properties.
///
/// X11 exposes `_NET_ACTIVE_WINDOW` / `_NET_WM_STATE_FULLSCREEN`; panels that
/// hide themselves keep a dock window at the monitor edge without reserving
/// work area, which is the same signal the official backend uses to decide
/// whether the pet has to avoid a hidden taskbar.
fn desktop_state(
    monitor: &tauri::Monitor,
    insets: &crate::geometry::Insets,
) -> (bool, bool, Option<&'static str>) {
    let Ok((connection, screen)) = x11rb::connect(None) else {
        return (false, false, None);
    };
    let Some(root) = connection
        .setup()
        .roots
        .get(screen)
        .map(|screen| screen.root)
    else {
        return (false, false, None);
    };
    let Some(active_atom) = x11_intern(&connection, "_NET_ACTIVE_WINDOW") else {
        return (false, false, None);
    };
    let Some(state_atom) = x11_intern(&connection, "_NET_WM_STATE") else {
        return (false, false, None);
    };
    let Some(fullscreen_atom) = x11_intern(&connection, "_NET_WM_STATE_FULLSCREEN") else {
        return (false, false, None);
    };
    let Some(pid_atom) = x11_intern(&connection, "_NET_WM_PID") else {
        return (false, false, None);
    };
    let active = x11_property_u32(&connection, root, active_atom)
        .first()
        .copied()
        .unwrap_or(0);
    let own_pid = std::process::id();
    let active_pid = x11_property_u32(&connection, active, pid_atom)
        .first()
        .copied();
    let foreground = active != 0
        && active_pid != Some(own_pid)
        && x11_property_u32(&connection, active, state_atom).contains(&fullscreen_atom);
    // X11 only reports one fullscreen state (`_NET_WM_STATE_FULLSCREEN` on the
    // active window); the official contract asks for foreground and
    // application fullscreen separately, so both carry the same answer.
    let application_fullscreen = foreground;

    let Some(client_list_atom) = x11_intern(&connection, "_NET_CLIENT_LIST") else {
        return (foreground, application_fullscreen, None);
    };
    let Some(window_type_atom) = x11_intern(&connection, "_NET_WM_WINDOW_TYPE") else {
        return (foreground, application_fullscreen, None);
    };
    let Some(dock_atom) = x11_intern(&connection, "_NET_WM_WINDOW_TYPE_DOCK") else {
        return (foreground, application_fullscreen, None);
    };
    let monitor_bounds = (
        monitor.position().x,
        monitor.position().y,
        monitor.size().width,
        monitor.size().height,
    );
    let auto_hide_edge = x11_property_u32(&connection, root, client_list_atom)
        .into_iter()
        .filter(|window| *window != 0)
        .filter(|window| {
            x11_property_u32(&connection, *window, pid_atom)
                .first()
                .copied()
                != Some(own_pid)
        })
        .filter(|window| {
            x11_property_u32(&connection, *window, window_type_atom).contains(&dock_atom)
        })
        .find_map(|window| {
            let geometry = connection.get_geometry(window).ok()?.reply().ok()?;
            dock_edge(
                (
                    geometry.x as i32,
                    geometry.y as i32,
                    u32::from(geometry.width),
                    u32::from(geometry.height),
                ),
                monitor_bounds,
                insets,
            )
        });
    (foreground, application_fullscreen, auto_hide_edge)
}

fn dock_edge(
    window: (i32, i32, u32, u32),
    monitor: (i32, i32, u32, u32),
    insets: &crate::geometry::Insets,
) -> Option<&'static str> {
    let (left, top, width, height) = window;
    let (monitor_left, monitor_top, monitor_width, monitor_height) = monitor;
    let right = left + width as i32;
    let bottom = top + height as i32;
    let monitor_right = monitor_left + monitor_width as i32;
    let monitor_bottom = monitor_top + monitor_height as i32;
    let intersects = left < monitor_right
        && right > monitor_left
        && top < monitor_bottom
        && bottom > monitor_top;
    if !intersects {
        return None;
    }
    if top <= monitor_top + 2 && height <= 160 && width >= monitor_width / 3 && insets.top < 1.0 {
        return Some("top");
    }
    if bottom >= monitor_bottom - 2
        && height <= 160
        && width >= monitor_width / 3
        && insets.bottom < 1.0
    {
        return Some("bottom");
    }
    if left <= monitor_left + 2 && width <= 160 && height >= monitor_height / 3 && insets.left < 1.0
    {
        return Some("left");
    }
    if right >= monitor_right - 2
        && width <= 160
        && height >= monitor_height / 3
        && insets.right < 1.0
    {
        return Some("right");
    }
    None
}

fn payload(args: &Value) -> &Value {
    args.get("payload").unwrap_or(args)
}
fn number(args: &Value, name: &str) -> Result<f64, String> {
    args.get(name)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("Invalid {name}"))
}

fn close(app: &AppHandle, label: &str) -> Result<Value, String> {
    app.state::<WindowState>()
        .auxiliary
        .write()
        .map_err(err)?
        .remove(label);
    if let Some(w) = app.get_webview_window(label) {
        w.hide().map_err(err)?;
    }
    if label == "panel" {
        // The settings panel owns shortcut recording; closing it must release
        // the capture latch even if the webview never saw a blur event.
        crate::shortcuts::shared(app).set_capture(false);
        app.emit("cat-panel-window-closed", ()).map_err(err)?;
    }
    if label == "login" {
        app.emit("cat-login-overlay", json!({"open": false}))
            .map_err(err)?;
    }
    Ok(Value::Null)
}

pub fn dispatch(
    app: &AppHandle,
    label: &str,
    command: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    match command {
        "open_about_window" => {
            let (w, existed) = show_aux(app, "about", "/about", (680., 700.))?;
            if existed {
                w.emit("about-open", ()).map_err(err)?;
            }
        }
        "open_oss_notice_window" => {
            let (w, existed) = show_aux(app, "oss-notice", "/oss-notice", (780., 680.))?;
            if existed {
                w.emit("oss-notice-open", ()).map_err(err)?;
            }
        }
        "open_login_window" => {
            let intent = args
                .get("intent")
                .and_then(Value::as_str)
                .unwrap_or("login");
            if !["login", "show"].contains(&intent) {
                return Err("Unknown login intent".into());
            }
            *state.pending_login.lock().map_err(err)? =
                Some(json!({"intent":intent,"compact":args.get("compact")}));
            let (w, _) = match show_aux(app, "login", "/login", (600., 660.)) {
                Ok(window) => window,
                Err(error) => {
                    *state.pending_login.lock().map_err(err)? = None;
                    return Err(error);
                }
            };
            app.emit("cat-login-overlay", json!({"open": true}))
                .map_err(err)?;
            if state.login_ready.load(Ordering::Acquire) {
                if let Some(pending) = state.pending_login.lock().map_err(err)?.take() {
                    w.emit("login-modal-open", pending).map_err(err)?;
                }
            }
        }
        "login_window_ready" => {
            if label != "login" {
                return Err("Login readiness requires the login window".into());
            }
            state.login_ready.store(true, Ordering::Release);
            if let Some(pending) = state.pending_login.lock().map_err(err)?.take() {
                app.get_webview_window("login")
                    .ok_or("Login window is unavailable")?
                    .emit("login-modal-open", pending)
                    .map_err(err)?;
            }
        }
        "open_panel_window" => {
            let tab = payload(args)
                .get("tab")
                .and_then(Value::as_str)
                .unwrap_or("bag");
            if !["bag", "atlas", "exchange", "room", "setting"].contains(&tab) {
                return Err("Unknown panel tab".into());
            }
            let (w, existed) = show_aux(app, "panel", &format!("/panel?tab={tab}"), (1100., 760.))?;
            if existed {
                w.emit("panel-open-tab", tab).map_err(err)?;
            }
        }
        "open_update_window" => {
            *state.update.lock().map_err(err)? = args.get("detail").cloned().unwrap_or(Value::Null);
            let (w, _) = show_aux(app, "update", "/update", (600., 500.))?;
            w.emit("update-modal-open", ()).map_err(err)?;
            w.emit(
                "cat-app-update-available",
                args.get("detail").cloned().unwrap_or(Value::Null),
            )
            .map_err(err)?;
        }
        "open_maintenance_notice" => {
            let notice = args.get("payload").cloned().filter(|v| !v.is_null());
            *state.maintenance.lock().map_err(err)? = Some(notice.clone().unwrap_or(Value::Null));
            let (w, _) = show_aux(app, "update", "/update", (600., 500.))?;
            w.emit("maintenance-notice-open", notice).map_err(err)?;
        }
        "close_about_window" => return close(app, "about"),
        "close_oss_notice_window" => return close(app, "oss-notice"),
        "close_login_window" => return close(app, "login"),
        "close_panel_window" => return close(app, "panel"),
        "close_update_window" => return close(app, "update"),
        "get_app_update_detail" => return Ok(state.update.lock().map_err(err)?.clone()),
        "get_maintenance_notice_payload" => {
            return Ok(state
                .maintenance
                .lock()
                .map_err(err)?
                .clone()
                .unwrap_or(Value::Null))
        }
        "has_maintenance_notice" => {
            return Ok(json!(state.maintenance.lock().map_err(err)?.is_some()))
        }
        "is_force_update_locked" => {
            let detail = state.update.lock().map_err(err)?;
            return Ok(json!(detail
                .get("forceUpdate")
                .or_else(|| detail.get("forced"))
                .and_then(Value::as_bool)
                .unwrap_or(false)));
        }
        "hide_main_after_maintenance_notice_ready" => main_window(app)?.hide().map_err(err)?,
        "resize_login_window_to_content" => {
            let p = payload(args);
            let width = number(p, "width")?;
            let height = number(p, "height")?;
            if width <= 0. || height <= 0. {
                return Err("Login dimensions must be positive".into());
            }
            let w = app
                .get_webview_window("login")
                .ok_or("Login window is unavailable")?;
            let dpr = webview_scale(app);
            let physical =
                PhysicalSize::new((width * dpr).round() as u32, (height * dpr).round() as u32);
            // The WM clamps every resize request against the current min/max
            // size hints, so move the fixed-size constraints to the requested
            // size first, then resize, then center for that same size.
            // Resizing without moving the constraints was silently clamped
            // away and the window was centered for a size it never took,
            // leaving it offset toward the bottom-right of the work area
            // instead of exactly centered.
            w.set_min_size(Some(physical)).map_err(err)?;
            w.set_max_size(Some(physical)).map_err(err)?;
            w.set_size(physical).map_err(err)?;
            center_on_main(app, &w, Some((width, height)))?;
        }
        "raise_panel_window_above_pets" => {
            let w = app
                .get_webview_window("panel")
                .ok_or("Panel window is unavailable")?;
            w.set_always_on_top(true).map_err(err)?;
            w.set_focus().map_err(err)?;
        }
        "set_panel_window_collapsed" => {
            let w = app
                .get_webview_window("panel")
                .ok_or("Panel window is unavailable")?;
            let collapsed = payload(args)
                .get("collapsed")
                .and_then(Value::as_bool)
                .ok_or("Missing collapsed state")?;
            let mut previous = state.panel_collapsed.lock().map_err(err)?;
            if *previous != collapsed {
                let dpr = webview_scale(app);
                let size = w.inner_size().map_err(err)?;
                let css_width = size.width as f64 / dpr;
                let css_height = size.height as f64 / dpr;
                let min_width = if collapsed { 958. } else { 1100. };
                let min_height = 760.;
                w.set_min_size(Some(PhysicalSize::new(
                    (min_width * dpr).round() as u32,
                    (min_height * dpr).round() as u32,
                )))
                .map_err(err)?;
                let width = (css_width + if collapsed { -142. } else { 142. }).max(min_width);
                w.set_size(PhysicalSize::new(
                    (width * dpr).round() as u32,
                    (css_height.max(min_height) * dpr).round() as u32,
                ))
                .map_err(err)?;
                *previous = collapsed;
            }
        }
        "set_main_hit_region" => {
            let update: HitUpdate = match serde_json::from_value(payload(args).clone()) {
                Ok(update) => update,
                Err(error) => {
                    let message = format!("[HIT] rejected payload: {error}");
                    let _ = crate::system::write_message(app, "warn", &message);
                    return Err(error.to_string());
                }
            };
            if update
                .regions
                .iter()
                .chain(update.input_regions.iter())
                .any(|r| !r.is_valid())
            {
                let _ = crate::system::write_message(
                    app,
                    "warn",
                    "[HIT] rejected payload: invalid region geometry",
                );
                return Err("Invalid hit region geometry".into());
            }
            let mut hit = state.hit.write().map_err(err)?;
            let counts = apply_hit_update(&mut hit, update);
            let signature = hit_log_signature(counts, &hit);
            let changed = state
                .hit_last
                .lock()
                .map(|mut last| last.replace(signature) != Some(signature))
                .unwrap_or(false);
            if changed {
                let message = format!(
                    "[HIT] regions={} input_regions={} window_passthrough={} chest_only_input={}",
                    counts.0, counts.1, hit.window_passthrough, hit.chest_only_input,
                );
                let _ = crate::system::write_message(app, "info", &message);
            }
            if counts.0 > 0 && !state.hit_synced.swap(true, Ordering::Relaxed) {
                let sample = hit
                    .regions
                    .iter()
                    .take(12)
                    .map(|region| {
                        format!(
                            "({:.0},{:.0},{:.0}x{:.0})",
                            region.left, region.top, region.width, region.height
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                let message = format!("[HIT] first non-empty regions: {sample}");
                let _ = crate::system::write_message(app, "info", &message);
            }
            drop(hit);
            apply_main_input_shape(app)?;
        }
        "set_main_force_cursor_ignore" => {
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or("Missing enabled state")?;
            // Bookkeeping only: the shape stays interactive (see
            // `ignores_input`). A later hit-region sync clears the flag via
            // `apply_hit_update`.
            let changed = {
                let mut hit = state.hit.write().map_err(err)?;
                let changed = hit.force_ignore != enabled;
                hit.force_ignore = enabled;
                changed
            };
            if changed {
                let message = format!("[SHAPE] force_ignore={enabled} (regions kept)");
                let _ = crate::system::write_message(app, "info", &message);
            }
        }
        "set_main_swallow_mouse" => {
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or("Missing enabled state")?;
            state.hit.write().map_err(err)?.swallow = enabled;
            apply_main_input_shape(app)?;
        }
        "set_main_window_fullscreen_shell" => fullscreen_shell(app)?,
        "set_main_window_monitor_bounds" => {
            let p = payload(args);
            let x = number(p, "x")?;
            let y = number(p, "y")?;
            let width = number(p, "width")?;
            let height = number(p, "height")?;
            if width <= 0. || height <= 0. {
                return Err("Monitor dimensions must be positive".into());
            }
            let w = main_window(app)?;
            // Validate the target before touching the input shape. If this
            // command fails, the frontend does not send the matching
            // `finish_main_window_monitor_switch`, so leaving the shape empty
            // here would make the overlay permanently click-through.
            w.available_monitors()
                .map_err(err)?
                .into_iter()
                .find(|m| {
                    m.position().x == x as i32
                        && m.position().y == y as i32
                        && m.size().width == width as u32
                        && m.size().height == height as u32
                })
                .ok_or("Selected display is no longer available")?;
            state.hit.write().map_err(err)?.monitor_ignore = true;
            if let Err(error) = apply_main_input_shape(app) {
                state.hit.write().map_err(err)?.monitor_ignore = false;
                let _ = apply_main_input_shape(app);
                return Err(error);
            }
            let result = (|| -> Result<(), String> {
                // The payload comes from Tauri's monitor.position/size, so it
                // is already physical. Using LogicalPosition here would apply
                // the source monitor's scale and land on the wrong pixels when
                // the two monitors use different DPI.
                w.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))
                    .map_err(err)?;
                w.set_size(PhysicalSize::new(
                    width.round() as u32,
                    height.round() as u32,
                ))
                .map_err(err)?;
                Ok(())
            })();
            if let Err(error) = result {
                state.hit.write().map_err(err)?.monitor_ignore = false;
                let _ = apply_main_input_shape(app);
                return Err(error);
            }
        }
        "finish_main_window_monitor_switch" => {
            state.hit.write().map_err(err)?.monitor_ignore = false;
            apply_main_input_shape(app)?;
        }
        "set_main_window_content_bounds" => {
            let p = payload(args);
            let width = number(p, "width")?;
            let height = number(p, "height")?;
            if width <= 0. || height <= 0. {
                return Err("Window dimensions must be positive".into());
            }
            let w = main_window(app)?;
            let dpr = webview_scale(app);
            if p.get("x").is_some() || p.get("y").is_some() {
                w.set_position(PhysicalPosition::new(
                    (number(p, "x")? * dpr).round() as i32,
                    (number(p, "y")? * dpr).round() as i32,
                ))
                .map_err(err)?;
            }
            w.set_size(PhysicalSize::new(
                (width * dpr).round() as u32,
                (height * dpr).round() as u32,
            ))
            .map_err(err)?;
        }
        "apply_main_window_position" => {
            let top = payload(args)
                .get("alwaysOnTop")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            main_window(app)?.set_always_on_top(top).map_err(err)?;
            // In the original fullscreen shell the Vue dock, not the OS window,
            // applies the selected corner; moving this window would move it twice.
            fullscreen_shell(app)?;
        }
        "sync_main_window_to_current_monitor" => {
            let w = main_window(app)?;
            w.set_visible_on_all_workspaces(true).map_err(err)?;
        }
        "sync_aux_windows_to_main_monitor" => {
            for (name, w) in app.webview_windows() {
                if name != "main" && name != "toast" {
                    center_on_main(app, &w, None)?;
                }
            }
        }
        "report_webview_metrics" => {
            let metrics = payload(args);
            let scale = number(metrics, "devicePixelRatio")?;
            let width = number(metrics, "innerWidth")?;
            let height = number(metrics, "innerHeight")?;
            if !(0.5..=4.0).contains(&scale) || width <= 0. || height <= 0. {
                return Err("Invalid webview metrics".into());
            }
            let changed = {
                let mut current = state.webview_scale.write().map_err(err)?;
                let changed = current.is_none_or(|value| (value - scale).abs() > f64::EPSILON);
                *current = Some(scale);
                changed
            };
            if changed {
                state.update_main_dpr(scale);
                let message =
                    format!("[WEBVIEW] devicePixelRatio={scale} inner={width:.0}x{height:.0}");
                let _ = crate::system::write_message(app, "info", &message);
                // Auxiliary regions are stored in CSS coordinates too; refresh
                // them when the webview scale changes (startup or monitor move).
                for (label, _) in app.webview_windows() {
                    if label != "main" && label != "toast" {
                        let _ = refresh_geometry(app, &label);
                    }
                }
            }
        }
        "get_main_desktop_safe_area" => return safe_area(app),
        "get_main_taskbar_insets" => return Ok(safe_area(app)?["insets"].clone()),
        "set_overlay_cursor" | "set_native_input_cursor" => {
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("default");
            if !matches!(kind, "default" | "pointer" | "grab" | "grabbing") {
                return Err("Unsupported cursor".into());
            }
            apply_cursor_command(app, kind)?;
        }
        "set_main_skip_taskbar" => {
            let skip = args
                .get("skip")
                .and_then(Value::as_bool)
                .ok_or("Missing skip state")?;
            main_window(app)?.set_skip_taskbar(skip).map_err(err)?;
        }
        "show_toast_overlay" => {
            // A new toast window is still hidden here. Show it before making
            // it click-through: tao unwraps the GDK window, which is absent
            // until the window has been realized.
            let w = if let Some(w) = app.get_webview_window("toast") {
                w
            } else {
                build_window(app, "toast", "/toast", (620., 160.), false)?
            };
            // Realize the window before making it click-through: tao unwraps
            // the GDK window, which is absent while the window is still hidden.
            w.show().map_err(err)?;
            w.set_ignore_cursor_events(true).map_err(err)?;
            center_on_main(app, &w, Some((620., 160.)))?;
        }
        "hide_toast_overlay" => {
            if let Some(w) = app.get_webview_window("toast") {
                w.hide().map_err(err)?;
            }
        }
        "sync_native_menu" => return crate::menu::sync(app, args),
        "popup_main_dock_context_menu" => {
            return crate::menu::popup(
                app,
                &main_window(app)?,
                number(args, "x")?,
                number(args, "y")?,
            )
        }
        "exit_app" => terminate_process(app),
        // The maintenance notice covers the whole app. Its exit button has no
        // in-app destination, so it closes the process like the original client.
        "exit_maintenance_app" => terminate_process(app),
        "reset_local_data" => return reset_local_data(app, args),
        // The patched relaunch() calls this instead of the process plugin,
        // whose main-thread restart tears down WebKitGTK before the next
        // process can start.
        "restart_app" => restart_process(app),
        _ => return Err(format!("Unsupported native command {command} from {label}")),
    }
    Ok(Value::Null)
}

fn hide_windows(app: &AppHandle) {
    for label in [
        "main",
        "panel",
        "login",
        "about",
        "oss-notice",
        "update",
        "toast",
    ] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.hide();
        }
    }
}

/// Terminate without Tauri's graceful teardown.
///
/// Destroying WebKitGTK webviews synchronously from the event loop can deadlock
/// on this stack (the close path hits the same problem), so hide the UI and let
/// a separate thread end the process after the current event handler returns.
fn terminate_process(app: &AppHandle) {
    hide_windows(app);
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::process::exit(0);
    });
}

fn restart_process(app: &AppHandle) {
    // Release the single-instance lock first: the replacement process starts
    // right away and would otherwise exit because the old process still owns
    // the lock.
    if let Some(lock) = app.try_state::<crate::single_instance::SharedLock>() {
        lock.release();
    }
    let executable = std::env::current_exe();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    hide_windows(app);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        match executable {
            Ok(executable) => {
                if let Err(error) = std::process::Command::new(executable).args(args).spawn() {
                    eprintln!("Could not restart Wuwa Tappo Linux: {error}");
                }
            }
            Err(error) => eprintln!("Could not resolve the application path: {error}"),
        }
        std::process::exit(0);
    });
}

/// Clear the local counters, shortcuts and WebView storage, then restart.
///
/// The official settings action calls this after it disposed its listeners and
/// persisted the pending click counters. The archived cumulative total is the
/// larger of the displayed and cumulative counts so a later login can restore
/// the gross count the user had before the reset.
fn reset_local_data(app: &AppHandle, args: &Value) -> Result<Value, String> {
    let environment = args
        .get("environment")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or("Invalid environment")?;
    let local_count = count(args, "localCount")?;
    let cumulative_count = match args.get("cumulativeCount") {
        None | Some(Value::Null) => None,
        Some(_) => Some(count(args, "cumulativeCount")?),
    };
    let cuid = args
        .get("cuid")
        .and_then(Value::as_str)
        .ok_or("Invalid cuid")?;
    // failureMessage is the settings row's localized error text; it is only
    // echoed back by the frontend, so validating its presence is enough.
    args.get("failureMessage")
        .and_then(Value::as_str)
        .ok_or("Invalid failureMessage")?;

    let store = app.state::<crate::storage::CounterStore>();
    store.save_reset_archive(
        environment,
        cuid,
        local_count.max(cumulative_count.unwrap_or(0)),
    )?;
    store.reset_environment(environment)?;
    crate::shortcuts::reset(app)?;

    // WebKit's clear call is asynchronous and the WebView keeps running until
    // the restart, so the next startup removes its data before opening a
    // WebView. Keep going if the marker cannot be written.
    if let Ok(directory) = app.path().app_data_dir() {
        if let Err(error) = crate::storage::mark_reset_pending(&directory) {
            eprintln!("Could not mark the pending local reset: {error}");
        }
    }

    let handle = app.clone();
    std::thread::spawn(move || {
        // Let the invoke resolver deliver its response before the webview is
        // torn down. The dispatcher proxies `clear_all_browsing_data` to the
        // main loop, so this worker may call it; the pending reset marker
        // covers the rest because WebKit clears asynchronously.
        std::thread::sleep(std::time::Duration::from_millis(150));
        if let Some(window) = handle.get_webview_window("main") {
            if let Err(error) = window.clear_all_browsing_data() {
                eprintln!("Could not clear the WebView browsing data: {error}");
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(800));
        restart_process(&handle);
    });
    Ok(Value::Null)
}

fn count(args: &Value, name: &str) -> Result<u64, String> {
    args.get(name)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value.trunc() as u64)
        .ok_or_else(|| format!("Invalid {name}"))
}

pub fn setup(app: &AppHandle) -> Result<(), String> {
    let w = build_window(app, "main", "/", (900., 650.), false)?;
    fullscreen_shell(app)?;
    refresh_geometry(app, "main")?;
    w.show().map_err(err)?;
    refresh_main_cursor(app);
    std::thread::sleep(std::time::Duration::from_millis(50));
    if let Err(error) = apply_main_input_shape(app) {
        eprintln!("Initial input shape failed: {error}");
    }
    if let Err(error) = watch_main_pointer_crossing(app) {
        eprintln!("Main window hover tracking failed: {error}");
    }
    if cfg!(debug_assertions) && std::env::args().any(|arg| arg == "--inspect") {
        w.open_devtools();
    }
    let app_for_input = app.clone();
    app.state::<crate::input::InputMonitor>()
        .set_member_resolver(move |x, y| {
            let state = app_for_input.state::<WindowState>();
            let geometry = state.main_geometry()?;
            let (x, y) = geometry.payload_to_css(x, y);
            let hit = state.hit.read().ok()?;
            hit.input_regions
                .iter()
                .chain(hit.regions.iter())
                .rev()
                .find(|r| r.contains(x, y))
                .and_then(|r| r.member_id)
        })?;
    let app_for_auxiliary = app.clone();
    app.state::<crate::input::InputMonitor>()
        .set_auxiliary_hit_test(move |x, y| {
            let state = app_for_auxiliary.state::<WindowState>();
            state
                .auxiliary
                .read()
                .is_ok_and(|regions| regions.values().any(|region| region.contains(x, y)))
        })?;
    // Cursor maintenance: WebKitGTK re-asserts its DOM-derived cursor on state
    // changes and the frontend never re-sends an unchanged kind (its `er`
    // latch), so the commanded cursor is re-applied on every tick while the
    // pointer is inside the shaped region.
    {
        let handle = app.clone();
        // Resync the stylesheet property about once a second; the native cursor
        // itself is re-applied on every tick.
        let tick = std::sync::Arc::new(AtomicUsize::new(0));
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(33), move || {
            refresh_main_cursor(&handle);
            reassert_main_cursor(&handle);
            if tick.fetch_add(1, Ordering::Relaxed) % 30 == 0 {
                resync_stylesheet_cursor(&handle);
            }
            gtk::glib::ControlFlow::Continue
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_monitor_latch_ignores_input() {
        let mut hit = HitState::default();
        assert!(!ignores_input(&hit));

        // The frontend's force-ignore marks the fullscreen shell passthrough
        // but must not drop the XShape: Wayland has no global hook stream to
        // deliver the next interaction, and dropping the shape would strand a
        // stationary pointer (no EnterNotify around a restored region).
        hit.force_ignore = true;
        assert!(!ignores_input(&hit));

        hit.monitor_ignore = true;
        assert!(ignores_input(&hit));

        hit.force_ignore = false;
        assert!(ignores_input(&hit));

        hit.monitor_ignore = false;
        assert!(!ignores_input(&hit));
    }

    #[test]
    fn chest_only_input_narrows_the_shape_to_input_regions() {
        let region = |left: f64, width: f64| HitRegion {
            left,
            top: 0.0,
            width,
            height: 10.0,
            member_id: None,
        };
        let mut hit = HitState {
            regions: vec![region(0.0, 100.0)],
            input_regions: vec![region(40.0, 20.0)],
            ..HitState::default()
        };

        assert_eq!(active_input_regions(&hit)[0].left, 0.0);
        assert_eq!(active_input_regions(&hit)[0].width, 100.0);

        hit.chest_only_input = true;
        assert_eq!(active_input_regions(&hit)[0].left, 40.0);
        assert_eq!(active_input_regions(&hit)[0].width, 20.0);

        // Passthrough keeps using the input-only set, and turning chest-only
        // off must restore the full visual region.
        hit.window_passthrough = true;
        assert_eq!(active_input_regions(&hit)[0].left, 40.0);
        hit.window_passthrough = false;
        hit.chest_only_input = false;
        assert_eq!(active_input_regions(&hit)[0].left, 0.0);
    }

    #[test]
    fn hit_update_reads_chest_only_input_from_camel_case() {
        let update: HitUpdate = serde_json::from_value(serde_json::json!({
            "regions": [],
            "inputRegions": [],
            "updateNativeInput": false,
            "windowPassthrough": false,
            "chestOnlyInput": true
        }))
        .expect("camelCase HitUpdate payload");
        assert!(update.chest_only_input);
        assert!(!update.update_native_input);
    }

    #[test]
    fn hit_log_signature_changes_with_state_only_flags() {
        let mut hit = HitState::default();
        let first = hit_log_signature((2, 1), &hit);

        // Same region counts, but chest-only and passthrough must still make
        // the next payload loggable.
        hit.chest_only_input = true;
        let second = hit_log_signature((2, 1), &hit);
        assert_ne!(first, second);
        assert_eq!(second, (2, 1, false, true));

        hit.window_passthrough = true;
        let third = hit_log_signature((2, 1), &hit);
        assert_ne!(second, third);
        assert_eq!(third, (2, 1, true, true));
    }

    #[test]
    fn dock_edges_are_only_reported_when_the_taskbar_does_not_reserve_space() {
        use crate::geometry::Insets;
        let monitor = (0, 0, 1920, 1080);
        let no_insets = Insets::default();
        assert_eq!(
            dock_edge((0, 0, 1920, 32), monitor, &no_insets),
            Some("top")
        );
        assert_eq!(
            dock_edge((0, 1048, 1920, 32), monitor, &no_insets),
            Some("bottom")
        );
        assert_eq!(
            dock_edge((0, 0, 32, 1080), monitor, &no_insets),
            Some("left")
        );
        assert_eq!(
            dock_edge((1888, 0, 32, 1080), monitor, &no_insets),
            Some("right")
        );
        assert_eq!(dock_edge((600, 500, 300, 200), monitor, &no_insets), None);
        assert_eq!(dock_edge((3000, 3000, 20, 20), monitor, &no_insets), None);
        let top_reserved = Insets {
            top: 32.0,
            ..Insets::default()
        };
        assert_eq!(dock_edge((0, 0, 1920, 32), monitor, &top_reserved), None);
    }

    #[test]
    fn login_account_history_is_injected_only_into_the_login_window() {
        let login = login_history_script("login");
        assert!(login.contains("wuwatappo-login-accounts"));
        assert!(login.contains("wuwatappo-login-phones"));
        // The enhancement is its own script, never part of the shared
        // initialization string: a failure there must not disable cookies or
        // the WebSocket bridge for every window.
        let shared = initialize("login").expect("login initialization");
        assert!(!shared.contains("wuwatappo-login-accounts"));
        assert!(!shared.contains("wuwatappo-login-phones"));
        assert_eq!(login_history_script("main"), "");
        assert_eq!(login_history_script("panel"), "");
    }

    #[test]
    fn work_area_centering_matches_the_reported_geometry() {
        // 2560x1440 monitor with a 75px panel on top. The login window opens
        // at 900x990 physical (600x660 CSS at dpr 1.5) and the frontend then
        // fits it to 599x612 CSS (899x918 physical). Both placements must
        // center exactly in the work area; before the constraint fix the
        // resize was clamped away and the window was still moved to the
        // 899x918 target, which left it below and right of its own center.
        let origin = (0., 75.);
        let work = (2560., 1365.);
        assert_eq!(
            centered_work_area_position(origin, work, (900., 990.)),
            PhysicalPosition::new(830, 263)
        );
        assert_eq!(
            centered_work_area_position(origin, work, (899., 918.)),
            PhysicalPosition::new(831, 299)
        );
        // Odd differences round half away from zero, not toward the origin.
        assert_eq!(
            centered_work_area_position((0., 0.), (101., 101.), (50., 50.)),
            PhysicalPosition::new(26, 26)
        );
    }

    #[test]
    fn region_sync_releases_temporary_passthrough_but_not_the_monitor_latch() {
        let mut hit = HitState {
            force_ignore: true,
            monitor_ignore: true,
            ..HitState::default()
        };
        let counts = apply_hit_update(
            &mut hit,
            HitUpdate {
                regions: Vec::new(),
                input_regions: Vec::new(),
                update_native_input: false,
                window_passthrough: false,
                chest_only_input: true,
            },
        );
        assert_eq!(counts, (0, 0));
        assert!(!hit.force_ignore);
        assert!(hit.monitor_ignore);
        assert!(hit.chest_only_input);
    }

    #[test]
    fn published_main_geometry_feeds_worker_coordinates() {
        let state = WindowState::default();
        assert!(state.main_geometry().is_none());
        assert!(state.main_cursor_position().is_none());
        state
            .publish_main_geometry(MainGeometry {
                origin_x: -3840.0,
                origin_y: 75.0,
                tauri_scale: 1.25,
                dpr: 1.5,
                available: true,
            })
            .unwrap();
        let geometry = state.main_geometry().expect("valid snapshot");
        assert_eq!(geometry.dpr, 1.5);
        let payload = (
            geometry.origin_x + 200.0 * geometry.tauri_scale,
            geometry.origin_y + 180.0 * geometry.tauri_scale,
        );
        let css = geometry.payload_to_css(payload.0, payload.1);
        assert!((css.0 - 200.0).abs() < 1e-9);
        assert!((css.1 - 180.0).abs() < 1e-9);
        state.update_main_dpr(2.0);
        let geometry = state.main_geometry().unwrap();
        assert_eq!(geometry.dpr, 2.0);
        assert_eq!(geometry.origin_x, -3840.0);

        state.publish_main_cursor(Some((123.0, 456.0)));
        assert_eq!(state.main_cursor_position(), Some((123.0, 456.0)));
        state.publish_main_cursor(None);
        assert!(state.main_cursor_position().is_none());

        state
            .publish_main_geometry(MainGeometry {
                available: true,
                origin_x: f64::NAN,
                ..MainGeometry::default()
            })
            .unwrap();
        assert!(state.main_geometry().is_none());
        state
            .publish_main_geometry(MainGeometry {
                available: true,
                tauri_scale: 1.0,
                dpr: 1.0,
                ..MainGeometry::default()
            })
            .unwrap();
        assert!(state.main_geometry().is_some());
        state
            .publish_main_geometry(MainGeometry {
                available: false,
                tauri_scale: 1.0,
                dpr: 1.0,
                ..MainGeometry::default()
            })
            .unwrap();
        assert!(state.main_geometry().is_none());
    }
}
