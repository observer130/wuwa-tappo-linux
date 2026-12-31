use crate::geometry::work_area_insets;
use crate::interaction::{HitUpdate, InteractionReader, InteractionSnapshot, InteractionStore};
use gtk::prelude::{Cast, ContainerExt, WidgetExt, WidgetExtManual};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Rectangle};
use x11rb::rust_connection::RustConnection;

pub(crate) use crate::interaction::MainGeometry;

use crate::geometry::HitRegion;
use crate::ipc::{parse_args, parse_payload};

#[derive(Default)]
pub struct WindowState {
    /// Geometry, hit-test, auxiliary and input-decision state consumed by the
    /// input worker. Every mutation publishes a complete immutable snapshot
    /// through this store, so readers never see a half-applied combination.
    interaction: InteractionStore,
    update: Mutex<Value>,
    maintenance: Mutex<Option<Value>>,
    panel_collapsed: Mutex<bool>,
    pending_login: Mutex<Option<Value>>,
    login_devices: Mutex<Option<Value>>,
    latest_app_version: Mutex<Option<String>>,
    pet_sleeping: AtomicBool,
    login_ready: AtomicBool,
    hit_synced: AtomicBool,
    hit_last: Mutex<Option<(usize, usize, bool, bool)>>,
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
    /// Cheap handle for the input worker (or any reader that must not touch
    /// window, GTK or WebKit objects).
    pub(crate) fn interaction_reader(&self) -> InteractionReader {
        self.interaction.reader()
    }

    pub(crate) fn interaction_snapshot(&self) -> Arc<InteractionSnapshot> {
        self.interaction.snapshot()
    }

    fn publish_main_geometry(&self, geometry: MainGeometry) -> Result<(), String> {
        self.interaction.publish_main_geometry(geometry);
        Ok(())
    }

    fn publish_webview_scale(&self, scale: f64) -> bool {
        self.interaction.publish_webview_scale(scale)
    }

    fn publish_main_cursor(&self, position: Option<(f64, f64)>) {
        self.interaction.publish_cursor(position);
    }

    fn publish_hit_update(&self, update: HitUpdate) -> (usize, usize) {
        self.interaction.publish_hit_update(update)
    }

    fn set_force_ignore(&self, enabled: bool) -> bool {
        self.interaction.set_force_ignore(enabled)
    }

    fn set_swallow(&self, enabled: bool) {
        self.interaction.set_swallow(enabled);
    }

    fn set_monitor_ignore(&self, enabled: bool) {
        self.interaction.set_monitor_ignore(enabled);
    }

    fn insert_auxiliary(&self, label: &str, region: HitRegion) {
        self.interaction.insert_auxiliary(label, region);
    }

    fn remove_auxiliary(&self, label: &str) {
        self.interaction.remove_auxiliary(label);
    }

    fn reported_webview_scale(&self) -> Option<f64> {
        self.interaction.snapshot().webview_scale()
    }

    /// Whether the frontend temporarily swallowed the whole window (dock drag
    /// or native click forwarding). Live pointer coordinates are valid then even
    /// when the pointer is outside the normal hit regions.
    pub(crate) fn swallow_active(&self) -> bool {
        self.interaction.snapshot().swallow_active()
    }

    /// Device-sleep state reported by the main route. The official frontend
    /// already suppresses its own click accounting while sleeping; native key
    /// and controller counting events follow the same state, while pointer and
    /// mouse events must keep reaching the activation button. Entering sleep
    /// also hides the settings, About, OSS notice and login windows.
    pub(crate) fn pet_sleeping(&self) -> bool {
        self.pet_sleeping.load(Ordering::Acquire)
    }

    /// Update the pet-sleep state. Returns true only when the session enters
    /// sleep, so entering sleep hides the auxiliary windows exactly once.
    pub(crate) fn set_pet_sleeping(&self, sleeping: bool) -> bool {
        let previous = self.pet_sleeping.swap(sleeping, Ordering::AcqRel);
        sleeping && !previous
    }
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
        .and_then(|state| state.reported_webview_scale());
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
        "{}({:?});\n((globalBuild) => {{ {} }})({});",
        include_str!("../../scripts/websocket.js"),
        env!("WUWA_API_HOST"),
        include_str!("../../scripts/platform.js"),
        cfg!(wuwa_global)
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
    if !cfg!(wuwa_global) && label == "login" {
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
        state.insert_auxiliary(
            label,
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
    let interaction = state.interaction_snapshot();
    let dpr = interaction
        .webview_scale()
        .unwrap_or_else(|| webview_scale(app));
    let (mode, rectangles) = {
        if interaction.swallow_active() {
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
        } else if interaction.ignores_input() {
            (0, Vec::new())
        } else {
            let regions = interaction.active_input_regions();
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
    app.try_state::<WindowState>()
        .is_some_and(|state| state.interaction_snapshot().main_shape_covers(css_x, css_y))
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
    .data_directory(app.path().app_data_dir().map_err(err)?)
    .title(if label == "main" || cfg!(wuwa_global) {
        env!("WUWA_TITLE")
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
            .set_min_size(Some(LogicalSize::new(
                PANEL_EXPANDED_WIDTH * css_scale,
                PANEL_MIN_HEIGHT * css_scale,
            )))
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
                if label == "login-devices" {
                    if let Ok(mut snapshot) = app.state::<WindowState>().login_devices.lock() {
                        *snapshot = None;
                    }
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
                        .interaction_snapshot()
                        .contains_auxiliary(&label);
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
                    crate::lifecycle::close_without_tray(&app);
                    return;
                }
                app.state::<WindowState>().remove_auxiliary(&label);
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
                if label == "login-devices" {
                    if let Ok(mut snapshot) = app.state::<WindowState>().login_devices.lock() {
                        *snapshot = None;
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
    // Both frontends reset the sidebar on open. The expanded snapshot
    // reaches the panel after this call, so anticipate its pending resize.
    let state = app.state::<WindowState>();
    let collapsed_panel =
        if existed && label == "panel" && *state.panel_collapsed.lock().map_err(err)? {
            Some((window.inner_size().map_err(err)?, webview_scale(app)))
        } else {
            None
        };
    center_on_main(
        app,
        &window,
        center_size_for_show(existed, size, collapsed_panel),
    )?;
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

/// Size to pass to `center_on_main` when showing an auxiliary window.
///
/// Without a pending resize, reused windows keep their actual outer size
/// (including content-fitted login cards). Fresh windows use the configured size.
fn center_size_for_show(
    existed: bool,
    size: (f64, f64),
    collapsed_panel: Option<(PhysicalSize<u32>, f64)>,
) -> Option<(f64, f64)> {
    if !existed {
        return Some(size);
    }
    collapsed_panel.map(|(current, dpr)| panel_size_after_toggle(current, dpr, false))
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopSafeArea {
    insets: crate::geometry::Insets,
    auto_hide_edge: Option<&'static str>,
    foreground_fullscreen: bool,
    foreground_application_fullscreen: bool,
}

fn safe_area(app: &AppHandle) -> Result<DesktopSafeArea, String> {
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
    Ok(DesktopSafeArea {
        insets,
        auto_hide_edge,
        foreground_fullscreen: foreground,
        foreground_application_fullscreen: application_fullscreen,
    })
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyWindowPositionArgs {
    #[serde(default)]
    always_on_top: Option<bool>,
}

#[derive(Deserialize)]
struct OpenLoginArgs {
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    compact: Option<bool>,
}

#[derive(Deserialize)]
struct OpenPanelPayload {
    #[serde(default)]
    tab: Option<String>,
}

#[derive(Deserialize)]
struct OpenUpdateArgs {
    #[serde(default)]
    detail: Value,
}

#[derive(Deserialize)]
struct OpenMaintenanceArgs {
    #[serde(default)]
    payload: Option<Value>,
}

#[derive(Deserialize)]
struct ResizeLoginPayload {
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
struct ContentBoundsPayload {
    width: f64,
    height: f64,
    #[serde(default, deserialize_with = "deserialize_present_f64")]
    x: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_present_f64")]
    y: Option<Option<f64>>,
}

fn deserialize_present_f64<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<f64>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct MonitorBoundsPayload {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebviewMetrics {
    device_pixel_ratio: f64,
    inner_width: f64,
    inner_height: f64,
}

#[derive(Deserialize)]
struct EnabledArgs {
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct SkipTaskbarArgs {
    #[serde(default)]
    skip: Option<bool>,
}

#[derive(Deserialize)]
struct CursorArgs {
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct PopupMenuArgs {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
struct CollapsedArgs {
    #[serde(default)]
    collapsed: Option<bool>,
}

#[derive(Deserialize)]
struct LoginDevicesArgs {
    payload: Value,
}

#[derive(Deserialize)]
struct PetSleepingArgs {
    sleeping: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetLocalDataArgs {
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    local_count: Option<u64>,
    #[serde(default)]
    cumulative_count: Option<u64>,
    #[serde(default)]
    cuid: Option<String>,
    #[serde(default)]
    failure_message: Option<String>,
}

fn close(app: &AppHandle, label: &str) -> Result<Value, String> {
    app.state::<WindowState>().remove_auxiliary(label);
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

pub(crate) fn open_about_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let (w, existed) = show_aux(app, "about", "/about", (680., 700.))?;
    if existed {
        w.emit("about-open", ()).map_err(err)?;
    }
    Ok(Value::Null)
}

pub(crate) fn open_oss_notice_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let (w, existed) = show_aux(app, "oss-notice", "/oss-notice", (780., 680.))?;
    if existed {
        w.emit("oss-notice-open", ()).map_err(err)?;
    }
    Ok(Value::Null)
}

pub(crate) fn open_login_window(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let args = parse_args::<OpenLoginArgs>(args)?;
    let intent = args.intent.as_deref().unwrap_or("login");
    if !["login", "show"].contains(&intent) {
        return Err("Unknown login intent".into());
    }
    *state.pending_login.lock().map_err(err)? =
        Some(json!({"intent": intent, "compact": args.compact}));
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
    Ok(Value::Null)
}

pub(crate) fn login_window_ready(
    app: &AppHandle,
    label: &str,
    _args: &Value,
) -> Result<Value, String> {
    if label != "login" {
        return Err("Login readiness requires the login window".into());
    }
    let state = app.state::<WindowState>();
    state.login_ready.store(true, Ordering::Release);
    if let Some(pending) = state.pending_login.lock().map_err(err)?.take() {
        app.get_webview_window("login")
            .ok_or("Login window is unavailable")?
            .emit("login-modal-open", pending)
            .map_err(err)?;
    }
    Ok(Value::Null)
}

pub(crate) fn open_panel_window(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let payload = parse_payload::<OpenPanelPayload>(args)?;
    let tab = payload.tab.as_deref().unwrap_or("bag");
    if !["bag", "atlas", "exchange", "room", "setting"].contains(&tab) {
        return Err("Unknown panel tab".into());
    }
    let (w, existed) = show_aux(
        app,
        "panel",
        &format!("/panel?tab={tab}"),
        (PANEL_EXPANDED_WIDTH, PANEL_MIN_HEIGHT),
    )?;
    if existed {
        w.emit("panel-open-tab", tab).map_err(err)?;
    }
    Ok(Value::Null)
}

pub(crate) fn open_update_window(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let OpenUpdateArgs { detail } = parse_args(args)?;
    *state.update.lock().map_err(err)? = detail.clone();
    let (w, _) = show_aux(app, "update", "/update", (600., 500.))?;
    w.emit("update-modal-open", ()).map_err(err)?;
    w.emit("cat-app-update-available", detail).map_err(err)?;
    Ok(Value::Null)
}

pub(crate) fn open_maintenance_notice(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let OpenMaintenanceArgs { payload } = parse_args(args)?;
    let notice = payload.filter(|value| !value.is_null());
    *state.maintenance.lock().map_err(err)? = Some(notice.clone().unwrap_or(Value::Null));
    let (w, _) = show_aux(app, "update", "/update", (600., 500.))?;
    w.emit("maintenance-notice-open", notice).map_err(err)?;
    Ok(Value::Null)
}

pub(crate) fn close_about_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    close(app, "about")
}

pub(crate) fn close_oss_notice_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    close(app, "oss-notice")
}

pub(crate) fn close_login_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    close(app, "login")
}

pub(crate) fn open_login_devices_window(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    if state.pet_sleeping() {
        return Err("Login device list cannot be opened in the current app state".into());
    }
    let LoginDevicesArgs { payload } = parse_args(args)?;
    if !payload.is_object() {
        return Err("Login device snapshot must be an object".into());
    }
    let size = serde_json::to_vec(&payload).map_err(err)?.len();
    if size > 256 * 1024 {
        return Err("Login device snapshot is too large".into());
    }
    let previous = state.login_devices.lock().map_err(err)?.replace(payload);
    match show_aux(app, "login-devices", "/login-devices", (500., 600.)) {
        Ok((window, _)) => {
            window.emit("login-devices-changed", ()).map_err(err)?;
            Ok(Value::Null)
        }
        Err(error) => {
            *state.login_devices.lock().map_err(err)? = previous;
            Err(error)
        }
    }
}

pub(crate) fn close_login_devices_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    close(app, "login-devices")?;
    *app.state::<WindowState>()
        .login_devices
        .lock()
        .map_err(err)? = None;
    Ok(Value::Null)
}

pub(crate) fn get_login_devices_snapshot(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let snapshot = app
        .state::<WindowState>()
        .login_devices
        .lock()
        .map_err(err)?
        .clone()
        .unwrap_or(Value::Null);
    Ok(snapshot)
}

pub(crate) fn set_latest_app_version(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let version = match args.get("version") {
        Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
                return Err("Invalid latest app version".into());
            }
            Some(trimmed.to_owned())
        }
        _ => return Err("Invalid latest app version".into()),
    };
    *app.state::<WindowState>()
        .latest_app_version
        .lock()
        .map_err(err)? = version.clone();
    app.emit("cat-latest-app-version", version).map_err(err)?;
    Ok(Value::Null)
}

pub(crate) fn get_latest_app_version(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let version = app
        .state::<WindowState>()
        .latest_app_version
        .lock()
        .map_err(err)?
        .clone();
    Ok(version.map_or(Value::Null, Value::String))
}

const SLEEP_HIDDEN_WINDOWS: [&str; 4] = ["panel", "about", "oss-notice", "login"];

fn hide_windows_for_sleep(app: &AppHandle) {
    for label in SLEEP_HIDDEN_WINDOWS {
        let had_window = app.get_webview_window(label).is_some();
        if let Err(error) = close(app, label) {
            eprintln!("[pet-sleep] Could not hide {label}: {error}");
            continue;
        }
        if label == "login" && had_window {
            // The official host announces the hidden login modal separately.
            // The port's window close helper already emits cat-login-overlay(false)
            // for the bundled frontend.
            let _ = app.emit("login-modal-closed", ());
        }
    }
}

pub(crate) fn set_main_pet_sleeping(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let PetSleepingArgs { sleeping } = parse_args(args)?;
    if app.state::<WindowState>().set_pet_sleeping(sleeping) {
        hide_windows_for_sleep(app);
    }
    Ok(Value::Null)
}

pub(crate) fn should_close_panel_on_toggle(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let visible = app
        .get_webview_window("panel")
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false);
    Ok(json!(visible))
}

pub(crate) fn close_panel_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    close(app, "panel")
}

pub(crate) fn close_update_window(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    close(app, "update")
}

pub(crate) fn get_app_update_detail(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let update = state.update.lock().map_err(err)?.clone();
    Ok(update)
}

pub(crate) fn get_maintenance_notice_payload(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let notice = state
        .maintenance
        .lock()
        .map_err(err)?
        .clone()
        .unwrap_or(Value::Null);
    Ok(notice)
}

pub(crate) fn has_maintenance_notice(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let has_notice = state.maintenance.lock().map_err(err)?.is_some();
    Ok(json!(has_notice))
}

pub(crate) fn is_force_update_locked(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let detail = state.update.lock().map_err(err)?;
    Ok(json!(detail
        .get("forceUpdate")
        .or_else(|| detail.get("forced"))
        .and_then(Value::as_bool)
        .unwrap_or(false)))
}

pub(crate) fn hide_main_after_maintenance_notice_ready(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    main_window(app)?.hide().map_err(err)?;
    Ok(Value::Null)
}

pub(crate) fn resize_login_window_to_content(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let payload = parse_payload::<ResizeLoginPayload>(args)?;
    if payload.width <= 0. || payload.height <= 0. {
        return Err("Login dimensions must be positive".into());
    }
    let w = app
        .get_webview_window("login")
        .ok_or("Login window is unavailable")?;
    let dpr = webview_scale(app);
    let physical = PhysicalSize::new(
        (payload.width * dpr).round() as u32,
        (payload.height * dpr).round() as u32,
    );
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
    center_on_main(app, &w, Some((payload.width, payload.height)))?;
    Ok(Value::Null)
}

pub(crate) fn raise_panel_window_above_pets(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let w = app
        .get_webview_window("panel")
        .ok_or("Panel window is unavailable")?;
    w.set_always_on_top(true).map_err(err)?;
    w.set_focus().map_err(err)?;
    Ok(Value::Null)
}

const PANEL_EXPANDED_WIDTH: f64 = 1100.;
const PANEL_COLLAPSED_WIDTH: f64 = 958.;
const PANEL_MIN_HEIGHT: f64 = 760.;

fn panel_size_after_toggle(size: PhysicalSize<u32>, dpr: f64, collapsed: bool) -> (f64, f64) {
    let delta = PANEL_EXPANDED_WIDTH - PANEL_COLLAPSED_WIDTH;
    let width = size.width as f64 / dpr;
    let width = if collapsed {
        (width - delta).max(PANEL_COLLAPSED_WIDTH)
    } else {
        (width + delta).max(PANEL_EXPANDED_WIDTH)
    };
    (width, (size.height as f64 / dpr).max(PANEL_MIN_HEIGHT))
}

pub(crate) fn set_panel_window_collapsed(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let w = app
        .get_webview_window("panel")
        .ok_or("Panel window is unavailable")?;
    let collapsed = parse_payload::<CollapsedArgs>(args)?
        .collapsed
        .ok_or("Missing collapsed state")?;
    let mut previous = state.panel_collapsed.lock().map_err(err)?;
    if *previous != collapsed {
        let dpr = webview_scale(app);
        let size = w.inner_size().map_err(err)?;
        let (width, height) = panel_size_after_toggle(size, dpr, collapsed);
        let min_width = if collapsed {
            PANEL_COLLAPSED_WIDTH
        } else {
            PANEL_EXPANDED_WIDTH
        };
        w.set_min_size(Some(PhysicalSize::new(
            (min_width * dpr).round() as u32,
            (PANEL_MIN_HEIGHT * dpr).round() as u32,
        )))
        .map_err(err)?;
        w.set_size(PhysicalSize::new(
            (width * dpr).round() as u32,
            (height * dpr).round() as u32,
        ))
        .map_err(err)?;
        *previous = collapsed;
    }
    Ok(Value::Null)
}

pub(crate) fn set_main_hit_region(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let update: HitUpdate = match parse_payload(args) {
        Ok(update) => update,
        Err(error) => {
            let message = format!("[HIT] rejected payload: {error}");
            let _ = crate::system::write_message(app, "warn", &message);
            return Err(error);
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
    let counts = state.publish_hit_update(update);
    let snapshot = state.interaction_snapshot();
    let signature = snapshot.hit_state().log_signature(counts);
    let changed = state
        .hit_last
        .lock()
        .map(|mut last| last.replace(signature) != Some(signature))
        .unwrap_or(false);
    if changed {
        let message = format!(
            "[HIT] regions={} input_regions={} window_passthrough={} chest_only_input={}",
            counts.0,
            counts.1,
            snapshot.window_passthrough(),
            snapshot.chest_only_input(),
        );
        let _ = crate::system::write_message(app, "info", &message);
    }
    if counts.0 > 0 && !state.hit_synced.swap(true, Ordering::Relaxed) {
        let sample = snapshot
            .regions()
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
    apply_main_input_shape(app)?;
    Ok(Value::Null)
}

pub(crate) fn set_main_force_cursor_ignore(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let enabled = parse_args::<EnabledArgs>(args)?
        .enabled
        .ok_or("Missing enabled state")?;
    // Bookkeeping only: the shape stays interactive (see
    // `ignores_input`). A later hit-region sync clears the flag with
    // the same snapshot that publishes the new regions.
    let changed = state.set_force_ignore(enabled);
    if changed {
        let message = format!("[SHAPE] force_ignore={enabled} (regions kept)");
        let _ = crate::system::write_message(app, "info", &message);
    }
    Ok(Value::Null)
}

pub(crate) fn set_main_swallow_mouse(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let enabled = parse_args::<EnabledArgs>(args)?
        .enabled
        .ok_or("Missing enabled state")?;
    state.set_swallow(enabled);
    apply_main_input_shape(app)?;
    Ok(Value::Null)
}

pub(crate) fn set_main_window_fullscreen_shell(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    fullscreen_shell(app)?;
    Ok(Value::Null)
}

pub(crate) fn set_main_window_monitor_bounds(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let bounds = parse_payload::<MonitorBoundsPayload>(args)?;
    if bounds.width <= 0. || bounds.height <= 0. {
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
            m.position().x == bounds.x as i32
                && m.position().y == bounds.y as i32
                && m.size().width == bounds.width as u32
                && m.size().height == bounds.height as u32
        })
        .ok_or("Selected display is no longer available")?;
    state.set_monitor_ignore(true);
    if let Err(error) = apply_main_input_shape(app) {
        state.set_monitor_ignore(false);
        let _ = apply_main_input_shape(app);
        return Err(error);
    }
    let result = (|| -> Result<(), String> {
        // The payload comes from Tauri's monitor.position/size, so it
        // is already physical. Using LogicalPosition here would apply
        // the source monitor's scale and land on the wrong pixels when
        // the two monitors use different DPI.
        w.set_position(PhysicalPosition::new(
            bounds.x.round() as i32,
            bounds.y.round() as i32,
        ))
        .map_err(err)?;
        w.set_size(PhysicalSize::new(
            bounds.width.round() as u32,
            bounds.height.round() as u32,
        ))
        .map_err(err)?;
        Ok(())
    })();
    if let Err(error) = result {
        state.set_monitor_ignore(false);
        let _ = apply_main_input_shape(app);
        return Err(error);
    }
    Ok(Value::Null)
}

pub(crate) fn finish_main_window_monitor_switch(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    state.set_monitor_ignore(false);
    apply_main_input_shape(app)?;
    Ok(Value::Null)
}

pub(crate) fn set_main_window_content_bounds(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let bounds = parse_payload::<ContentBoundsPayload>(args)?;
    if bounds.width <= 0. || bounds.height <= 0. {
        return Err("Window dimensions must be positive".into());
    }
    let w = main_window(app)?;
    let dpr = webview_scale(app);
    if bounds.x.is_some() || bounds.y.is_some() {
        let x = bounds.x.flatten().ok_or("Invalid x")?;
        let y = bounds.y.flatten().ok_or("Invalid y")?;
        w.set_position(PhysicalPosition::new(
            (x * dpr).round() as i32,
            (y * dpr).round() as i32,
        ))
        .map_err(err)?;
    }
    w.set_size(PhysicalSize::new(
        (bounds.width * dpr).round() as u32,
        (bounds.height * dpr).round() as u32,
    ))
    .map_err(err)?;
    Ok(Value::Null)
}

pub(crate) fn apply_main_window_position(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let args = parse_payload::<ApplyWindowPositionArgs>(args)?;
    let top = args.always_on_top.unwrap_or(true);
    main_window(app)?.set_always_on_top(top).map_err(err)?;
    // In the original fullscreen shell the Vue dock, not the OS window,
    // applies the selected corner; moving this window would move it twice.
    fullscreen_shell(app)?;
    Ok(Value::Null)
}

pub(crate) fn sync_main_window_to_current_monitor(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    let w = main_window(app)?;
    w.set_visible_on_all_workspaces(true).map_err(err)?;
    Ok(Value::Null)
}

pub(crate) fn sync_aux_windows_to_main_monitor(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    for (name, w) in app.webview_windows() {
        if name != "main" && name != "toast" {
            center_on_main(app, &w, None)?;
        }
    }
    Ok(Value::Null)
}

pub(crate) fn report_webview_metrics(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<WindowState>();
    let metrics = parse_payload::<WebviewMetrics>(args)?;
    if !(0.5..=4.0).contains(&metrics.device_pixel_ratio)
        || metrics.inner_width <= 0.
        || metrics.inner_height <= 0.
    {
        return Err("Invalid webview metrics".into());
    }
    // The main WebView has loaded and its native bridge is responding.
    crate::updater::ready();
    // Publishing the reported scale and the derived geometry DPR in
    // one snapshot keeps input-thread reads internally consistent.
    let changed = state.publish_webview_scale(metrics.device_pixel_ratio);
    if changed {
        let message = format!(
            "[WEBVIEW] devicePixelRatio={} inner={:.0}x{:.0}",
            metrics.device_pixel_ratio, metrics.inner_width, metrics.inner_height
        );
        let _ = crate::system::write_message(app, "info", &message);
        // Auxiliary regions are stored in CSS coordinates too; refresh
        // them when the webview scale changes (startup or monitor move).
        for (label, _) in app.webview_windows() {
            if label != "main" && label != "toast" {
                let _ = refresh_geometry(app, &label);
            }
        }
    }
    Ok(Value::Null)
}

pub(crate) fn get_main_desktop_safe_area(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    serde_json::to_value(safe_area(app)?).map_err(err)
}

pub(crate) fn get_main_taskbar_insets(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    serde_json::to_value(safe_area(app)?.insets).map_err(err)
}

fn set_cursor_from_args(app: &AppHandle, args: &Value) -> Result<Value, String> {
    let args = parse_args::<CursorArgs>(args)?;
    let kind = args.kind.as_deref().unwrap_or("default");
    if !matches!(kind, "default" | "pointer" | "grab" | "grabbing") {
        return Err("Unsupported cursor".into());
    }
    apply_cursor_command(app, kind)?;
    Ok(Value::Null)
}

pub(crate) fn set_overlay_cursor(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    set_cursor_from_args(app, args)
}

pub(crate) fn set_native_input_cursor(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    set_cursor_from_args(app, args)
}

pub(crate) fn set_main_skip_taskbar(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let skip = parse_args::<SkipTaskbarArgs>(args)?
        .skip
        .ok_or("Missing skip state")?;
    main_window(app)?.set_skip_taskbar(skip).map_err(err)?;
    Ok(Value::Null)
}

// Tao also emits Resized on moves under X11. Only a new, valid size
// should trigger another move, otherwise centering can feed back on itself.
fn toast_size_changed(last: &mut Option<PhysicalSize<u32>>, size: PhysicalSize<u32>) -> bool {
    size.width > 0 && size.height > 0 && last.replace(size) != Some(size)
}

pub(crate) fn show_toast_overlay(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    const SIZE: (f64, f64) = (620., 160.);
    let existing = app.get_webview_window("toast");
    let existed = existing.is_some();
    let w = if let Some(w) = existing {
        w
    } else {
        let w = build_window(app, "toast", "/toast", SIZE, false)?;
        // GTK may enlarge the toast after show. The first configure event
        // supplies the actual physical size and populates Tao's geometry cache.
        let app = app.clone();
        let last = Mutex::new(None);
        w.on_window_event(move |event| {
            let tauri::WindowEvent::Resized(size) = event else {
                return;
            };
            let changed = last
                .lock()
                .is_ok_and(|mut last| toast_size_changed(&mut last, *size));
            if !changed {
                return;
            }
            if let Some(toast) = app.get_webview_window("toast") {
                if let Err(error) = center_on_main(&app, &toast, None) {
                    eprintln!("Could not center toast: {error}");
                }
            }
        });
        w
    };
    // Realize the window before making it click-through: tao unwraps
    // the GDK window, which is absent while the window is still hidden.
    w.show().map_err(err)?;
    w.set_ignore_cursor_events(true).map_err(err)?;
    center_on_main(app, &w, center_size_for_show(existed, SIZE, None))?;
    Ok(Value::Null)
}

pub(crate) fn hide_toast_overlay(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    if let Some(w) = app.get_webview_window("toast") {
        w.hide().map_err(err)?;
    }
    Ok(Value::Null)
}

pub(crate) fn sync_native_menu(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    crate::menu::sync(app, args)
}

pub(crate) fn popup_main_dock_context_menu(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let position = parse_args::<PopupMenuArgs>(args)?;
    crate::menu::popup(app, &main_window(app)?, position.x, position.y)
}

pub(crate) fn exit_app(app: &AppHandle, _label: &str, _args: &Value) -> Result<Value, String> {
    crate::lifecycle::request_exit(app);
    Ok(Value::Null)
}

// The maintenance notice covers the whole app. Its exit button has no
// in-app destination, so it closes the process like the original client.
pub(crate) fn exit_maintenance_app(
    app: &AppHandle,
    _label: &str,
    _args: &Value,
) -> Result<Value, String> {
    crate::lifecycle::request_exit(app);
    Ok(Value::Null)
}

// The patched relaunch() calls this instead of the process plugin,
// whose main-thread restart tears down WebKitGTK before the next
// process can start.
pub(crate) fn restart_app(app: &AppHandle, _label: &str, _args: &Value) -> Result<Value, String> {
    crate::lifecycle::request_restart(app)?;
    Ok(Value::Null)
}

pub(crate) fn hide_windows(app: &AppHandle) {
    for label in [
        "main",
        "panel",
        "login",
        "login-devices",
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

/// Clear the local counters, shortcuts and WebView storage, then restart.
///
/// The official settings action calls this after it disposed its listeners and
/// persisted the pending click counters. The archived cumulative total is the
/// larger of the displayed and cumulative counts so a later login can restore
/// the gross count the user had before the reset.
pub(crate) fn reset_local_data(
    app: &AppHandle,
    _label: &str,
    args: &Value,
) -> Result<Value, String> {
    let args = parse_args::<ResetLocalDataArgs>(args)?;
    let environment = args
        .environment
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or("Invalid environment")?;
    let local_count = args.local_count.ok_or("Invalid localCount")?;
    let cumulative_count = args.cumulative_count;
    let cuid = args.cuid.as_deref().ok_or("Invalid cuid")?;
    // failureMessage is the settings row's localized error text; it is only
    // echoed back by the frontend, so validating its presence is enough.
    args.failure_message
        .as_deref()
        .ok_or("Invalid failureMessage")?;

    let store = app.state::<crate::storage::CounterStore>();
    store.archive_and_reset(
        environment,
        cuid,
        local_count.max(cumulative_count.unwrap_or(0)),
    )?;
    crate::shortcuts::reset(app)?;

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
        // request_restart logs a spawn failure and leaves this process running.
        let _ = crate::lifecycle::request_restart(&handle);
    });
    Ok(Value::Null)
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
    use crate::interaction::HitState;

    #[test]
    fn entering_pet_sleep_only_hides_windows_on_the_transition() {
        let state = WindowState::default();
        assert!(!state.set_pet_sleeping(false));
        assert!(!state.pet_sleeping());
        assert!(state.set_pet_sleeping(true));
        assert!(state.pet_sleeping());
        assert!(!state.set_pet_sleeping(true));
        assert!(!state.set_pet_sleeping(false));
        assert!(!state.pet_sleeping());
        assert!(state.set_pet_sleeping(true));
    }

    #[test]
    fn only_the_monitor_latch_ignores_input() {
        let mut hit = HitState::default();
        assert!(!hit.ignores_input());

        // The frontend's force-ignore marks the fullscreen shell passthrough
        // but must not drop the XShape: Wayland has no global hook stream to
        // deliver the next interaction, and dropping the shape would strand a
        // stationary pointer (no EnterNotify around a restored region).
        hit.force_ignore = true;
        assert!(!hit.ignores_input());

        hit.monitor_ignore = true;
        assert!(hit.ignores_input());

        hit.force_ignore = false;
        assert!(hit.ignores_input());

        hit.monitor_ignore = false;
        assert!(!hit.ignores_input());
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
            regions: vec![region(0.0, 100.0)].into(),
            input_regions: vec![region(40.0, 20.0)].into(),
            ..HitState::default()
        };

        assert_eq!(hit.active_input_regions()[0].left, 0.0);
        assert_eq!(hit.active_input_regions()[0].width, 100.0);

        hit.chest_only_input = true;
        assert_eq!(hit.active_input_regions()[0].left, 40.0);
        assert_eq!(hit.active_input_regions()[0].width, 20.0);

        // Passthrough keeps using the input-only set, and turning chest-only
        // off must restore the full visual region.
        hit.window_passthrough = true;
        assert_eq!(hit.active_input_regions()[0].left, 40.0);
        hit.window_passthrough = false;
        hit.chest_only_input = false;
        assert_eq!(hit.active_input_regions()[0].left, 0.0);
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
        let first = hit.log_signature((2, 1));

        // Same region counts, but chest-only and passthrough must still make
        // the next payload loggable.
        hit.chest_only_input = true;
        let second = hit.log_signature((2, 1));
        assert_ne!(first, second);
        assert_eq!(second, (2, 1, false, true));

        hit.window_passthrough = true;
        let third = hit.log_signature((2, 1));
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
        if cfg!(wuwa_global) {
            assert!(login.is_empty());
            assert!(!initialize("main").unwrap().contains("api-mc-wuwatappo"));
        } else {
            assert!(login.contains("wuwatappo-login-accounts"));
            assert!(login.contains("wuwatappo-login-phones"));
        }
        // The enhancement is its own script, never part of the shared
        // initialization string: a failure there must not disable cookies or
        // the WebSocket bridge for every window.
        let shared = initialize("login").expect("login initialization");
        assert!(shared.contains(env!("WUWA_API_HOST")));
        assert!(shared.contains("native_ws_connect"));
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
        // A reused login window has been fitted to 500x458 CSS (750x687
        // physical). Centering it for the 600x660 CSS default (900x990
        // physical) leaves it 75 physical pixels left and 151 above its
        // actual center.
        assert_eq!(
            centered_work_area_position(origin, work, (750., 687.)),
            PhysicalPosition::new(905, 414)
        );
        // Odd differences round half away from zero, not toward the origin.
        assert_eq!(
            centered_work_area_position((0., 0.), (101., 101.), (50., 50.)),
            PhysicalPosition::new(26, 26)
        );
    }

    #[test]
    fn reused_auxiliary_windows_center_for_their_current_size() {
        // Fresh windows use the configured CSS size; reused windows report
        // their actual outer size when login has been content-fitted.
        assert_eq!(
            center_size_for_show(false, (600., 660.), None),
            Some((600., 660.))
        );
        assert_eq!(center_size_for_show(true, (600., 660.), None), None);
    }

    #[test]
    fn toast_reacts_to_gtk_size_changes_but_not_move_notifications() {
        let mut last = None;
        assert!(!toast_size_changed(&mut last, PhysicalSize::new(0, 0)));
        for (width, height) in [(620, 160), (620, 200), (930, 240), (1240, 400)] {
            let size = PhysicalSize::new(width, height);
            assert!(toast_size_changed(&mut last, size));
            assert!(!toast_size_changed(&mut last, size));
        }
        assert_eq!(center_size_for_show(true, (620., 160.), None), None);
    }

    #[test]
    fn reopened_panel_centers_for_the_expanded_sidebar() {
        for (dpr, expanded, collapsed, expected) in [
            (1., (1100, 760), (958, 760), (90, 132)),
            (1.5, (1650, 1140), (1437, 1140), (135, 198)),
            (1.5, (1800, 1200), (1587, 1200), (60, 168)),
        ] {
            let physical =
                |(w, h): (f64, f64)| ((w * dpr).round() as u32, (h * dpr).round() as u32);
            assert_eq!(
                physical(panel_size_after_toggle(
                    PhysicalSize::from(expanded),
                    dpr,
                    true
                )),
                collapsed
            );
            let panel = Some((PhysicalSize::from(collapsed), dpr));
            let target = physical(center_size_for_show(true, (1100., 760.), panel).unwrap());
            assert_eq!(target, expanded);
            assert_eq!(
                centered_work_area_position(
                    (0., 0.),
                    (1280. * dpr, 1024. * dpr),
                    (target.0 as f64, target.1 as f64)
                ),
                PhysicalPosition::from(expected)
            );
        }
    }

    #[test]
    fn region_sync_releases_temporary_passthrough_but_not_the_monitor_latch() {
        let mut hit = HitState {
            force_ignore: true,
            monitor_ignore: true,
            ..HitState::default()
        };
        let counts = hit.apply_update(HitUpdate {
            regions: Vec::new(),
            input_regions: Vec::new(),
            update_native_input: false,
            window_passthrough: false,
            chest_only_input: true,
        });
        assert_eq!(counts, (0, 0));
        assert!(!hit.force_ignore);
        assert!(hit.monitor_ignore);
        assert!(hit.chest_only_input);
    }

    #[test]
    fn published_main_geometry_feeds_worker_coordinates() {
        let state = WindowState::default();
        assert!(state.interaction_snapshot().main_geometry().is_none());
        assert!(state.interaction_snapshot().cursor_position().is_none());
        state
            .publish_main_geometry(MainGeometry {
                origin_x: -3840.0,
                origin_y: 75.0,
                tauri_scale: 1.25,
                dpr: 1.5,
                available: true,
            })
            .unwrap();
        let geometry = state
            .interaction_snapshot()
            .main_geometry()
            .expect("valid snapshot");
        assert_eq!(geometry.dpr, 1.5);
        let payload = (
            geometry.origin_x + 200.0 * geometry.tauri_scale,
            geometry.origin_y + 180.0 * geometry.tauri_scale,
        );
        let css = geometry.payload_to_css(payload.0, payload.1);
        assert!((css.0 - 200.0).abs() < 1e-9);
        assert!((css.1 - 180.0).abs() < 1e-9);
        assert!(state.publish_webview_scale(2.0));
        let geometry = state.interaction_snapshot().main_geometry().unwrap();
        assert_eq!(geometry.dpr, 2.0);
        assert_eq!(geometry.origin_x, -3840.0);

        state.publish_main_cursor(Some((123.0, 456.0)));
        assert_eq!(
            state.interaction_snapshot().cursor_position(),
            Some((123.0, 456.0))
        );
        state.publish_main_cursor(None);
        assert!(state.interaction_snapshot().cursor_position().is_none());

        state
            .publish_main_geometry(MainGeometry {
                available: true,
                origin_x: f64::NAN,
                ..MainGeometry::default()
            })
            .unwrap();
        assert!(state.interaction_snapshot().main_geometry().is_none());
        state
            .publish_main_geometry(MainGeometry {
                available: true,
                tauri_scale: 1.0,
                dpr: 1.0,
                ..MainGeometry::default()
            })
            .unwrap();
        assert!(state.interaction_snapshot().main_geometry().is_some());
        state
            .publish_main_geometry(MainGeometry {
                available: false,
                tauri_scale: 1.0,
                dpr: 1.0,
                ..MainGeometry::default()
            })
            .unwrap();
        assert!(state.interaction_snapshot().main_geometry().is_none());
    }
}
