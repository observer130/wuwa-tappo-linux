use serde::Serialize;
use std::fs::File;
use std::io::Read;
use std::{
    collections::BTreeSet,
    os::fd::AsRawFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

use crate::interaction::{InteractionReader, InteractionSnapshot};

mod devices;
mod evdev;
mod pointer_hover;

use devices::{
    is_mouse_button, is_pointer_motion, AbsSnapshot, DeviceId, DeviceRemoval, FrameBuffer,
    FrameStep, InputRouter, KeyEventEffect, MouseButtonChange,
};
use evdev::{
    abs_value, decode_events, read_key_bitmap, scan_devices, PollFd, RawEvent, ABS_BRAKE, ABS_GAS,
    ABS_HAT0X, ABS_HAT0Y, ABS_RZ, ABS_Z, EV_ABS, EV_KEY, READ_BUFFER_BYTES,
};
use pointer_hover::{button_targets_ui, PointerHover};

/// Re-exported for the GTK thread's shape-transition witness, matching the
/// previous public module path.
pub(crate) use pointer_hover::shape_uncovered;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputStatus {
    pub granted: bool,
    pub running: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct MousePosition {
    pub x: f64,
    pub y: f64,
    #[serde(rename = "memberId", skip_serializing_if = "Option::is_none")]
    pub member_id: Option<u64>,
}

/// CSS-space offset for the synthetic out-of-region payload. It is deliberately
/// far from the origin so a stale cached window position (the official frontend
/// caches `innerPosition`/scale) still maps to a negative viewport coordinate.
pub const POINTER_LEAVE_CSS_OFFSET: f64 = -100000.0;

/// Sentinel `mouse-move` payload sent as the companion of an out-of-region
/// button. The frontend converts a `mouse-move` payload back to viewport CSS
/// coordinates with `(payload - windowOrigin) / tauriScale`, so derive the
/// payload from the live window origin and scale instead of hardcoding a screen
/// position: the result stays outside every hit region even when the window
/// origin is negative (a monitor left of or above the primary one).
pub fn pointer_leave_position(origin_x: f64, origin_y: f64, tauri_scale: f64) -> MousePosition {
    let scale = if tauri_scale.is_finite() && tauri_scale > 0.0 {
        tauri_scale
    } else {
        1.0
    };
    MousePosition {
        x: origin_x + POINTER_LEAVE_CSS_OFFSET * scale,
        y: origin_y + POINTER_LEAVE_CSS_OFFSET * scale,
        member_id: None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct MouseButton {
    button: &'static str,
    action: &'static str,
    #[serde(rename = "memberId", skip_serializing_if = "Option::is_none")]
    member_id: Option<u64>,
}

struct MonitorState {
    running: AtomicBool,
    granted: AtomicBool,
    pointer: PointerHover,
    pointer_emit_lock: Mutex<()>,
    error: Mutex<Option<String>>,
}

impl MonitorState {
    fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            granted: AtomicBool::new(false),
            pointer: PointerHover::new(),
            pointer_emit_lock: Mutex::new(()),
            error: Mutex::new(None),
        }
    }

    fn error(&self, message: String) {
        if let Ok(mut error) = self.error.lock() {
            *error = Some(message);
        }
    }

    /// Tag the uncovered witness with the current motion epoch. See
    /// `PointerHover::uncovered_motion_epoch`.
    fn mark_pointer_uncovered(&self) {
        self.pointer.mark_uncovered();
    }

    fn status(&self) -> InputStatus {
        let running = self.running.load(Ordering::Acquire);
        let granted = self.granted.load(Ordering::Acquire);
        let error = if running {
            None
        } else {
            self.error
                .lock()
                .ok()
                .and_then(|error| error.clone())
                .or_else(|| Some("input_monitor_not_running".into()))
        };
        InputStatus {
            granted,
            running,
            error,
        }
    }
}

struct WorkerHandle {
    stop: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

impl WorkerHandle {
    /// Signal the worker and reap it on a detached thread. `stop` can run on
    /// the GTK main thread, which must never block waiting for the input
    /// worker: an event dispatch may itself still need the main loop.
    fn stop_and_reap(self) -> Arc<AtomicBool> {
        self.stop.store(true, Ordering::Release);
        let exited = self.exited.clone();
        let join = self.join;
        if let Err(error) = thread::Builder::new()
            .name("wuwatappo-input-reap".into())
            .spawn(move || {
                let _ = join.join();
            })
        {
            // A failed spawn drops the closure together with the join handle,
            // detaching the worker instead of waiting on the caller.
            eprintln!("[input] worker reaper spawn failed: {error}");
        }
        exited
    }
}

/// Marks a worker as exited when `run_monitor` returns, including its early
/// permission-failure path.
struct WorkerExit(Arc<AtomicBool>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub struct InputMonitor {
    state: Arc<MonitorState>,
    worker: Mutex<Option<WorkerHandle>>,
    /// Exit token of the most recently stopped worker. The next worker waits
    /// for it (bounded) before scanning so a quick stop/start cycle cannot
    /// process the same evdev event twice.
    retiring: Mutex<Option<Arc<AtomicBool>>>,
}

impl Default for InputMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl InputMonitor {
    pub fn new() -> Self {
        Self {
            state: Arc::new(MonitorState::new()),
            worker: Mutex::new(None),
            retiring: Mutex::new(None),
        }
    }

    pub fn status(&self) -> InputStatus {
        self.state.status()
    }

    /// Whether the pointer is currently inside the shaped input region. Outside
    /// it XWayland only reports the frozen last-inside position, so polled
    /// coordinates must not drive hover, drag or click hit-testing.
    pub fn pointer_inside(&self) -> bool {
        self.state.pointer.inside()
    }

    /// Latest pointer sample in main-window CSS coordinates, frozen or live.
    pub(crate) fn pointer_sample(&self) -> Option<(f64, f64)> {
        self.state.pointer.sample()
    }

    /// Witness that the current input shape does not cover the pointer sample.
    /// Called from `apply_main_input_shape` and from the polling loop; a region
    /// that later re-covers a parked pointer may only re-enter after this. The
    /// witness is tagged with the motion epoch: a later physical move makes it
    /// stale and the next leave requires a fresh transition.
    pub(crate) fn mark_pointer_uncovered(&self) {
        self.state.mark_pointer_uncovered();
    }

    /// The pointer entered the shaped input region. Ask the polling loop to
    /// report the next sample even when its coordinates did not change:
    /// XWayland freezes the pointer position while it is outside the region, so
    /// a re-entry at the same pixel as the leave point would otherwise not end
    /// the cleared hover state.
    pub fn mark_pointer_entered(&self) {
        self.state.pointer.mark_entered();
    }

    /// The pointer left the shaped input region. Cancel a pending forced
    /// resync: when an enter is immediately followed by a leave, the forced
    /// report would replay XWayland's frozen last-inside position and re-open
    /// the hover that the leave handler has just cleared. The polling loop also
    /// drops its last sample while outside, so no residual move is emitted.
    pub fn mark_pointer_left(&self) {
        self.state.pointer.mark_left();
    }

    /// Emit a pointer move. Serialized with leave and button events so a click
    /// never observes a move that was produced after it.
    pub(crate) fn emit_pointer_move(&self, app: &AppHandle, position: MousePosition) {
        let _guard = self.state.pointer_emit_lock.lock();
        let _ = app.emit("mouse-move", position);
    }

    /// Emit a pointer leave. The frontend listens for `mouse-leave` and clears
    /// its hover state; it no longer hit-tests an out-of-region position.
    pub(crate) fn emit_pointer_leave(&self, app: &AppHandle) {
        let _guard = self.state.pointer_emit_lock.lock();
        let _ = app.emit("mouse-leave", ());
    }

    fn emit_pointer_button(
        &self,
        app: &AppHandle,
        move_position: MousePosition,
        button: MouseButton,
    ) {
        let _guard = self.state.pointer_emit_lock.lock();
        let _ = app.emit("mouse-move", move_position);
        let _ = app.emit("mouse-button", button);
    }

    pub fn start(&self, app: AppHandle) -> Result<InputStatus, String> {
        let mut worker = self
            .worker
            .lock()
            .map_err(|_| "input_worker_lock_poisoned")?;
        if self.state.running.load(Ordering::Acquire) {
            return Ok(self.status());
        }
        // The previous worker is joined by the new worker thread, never by
        // this caller: a stopped worker may still be finishing its last
        // dispatch, and this caller is usually the GTK main thread.
        let mut previous_exited = self
            .retiring
            .lock()
            .ok()
            .and_then(|mut exited| exited.take());
        if let Some(previous) = worker.take() {
            previous_exited = Some(previous.stop_and_reap());
        }
        *self
            .state
            .error
            .lock()
            .map_err(|_| "input_status_lock_poisoned")? = None;
        let state = self.state.clone();
        let worker_app = app.clone();
        let interaction = app
            .state::<crate::windows::WindowState>()
            .interaction_reader();
        let shortcuts = crate::shortcuts::shared(&app);
        let stop = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_exited = exited.clone();
        let start_stopped = stop.clone();
        // A rendezvous prevents a late worker entering the event loop after timeout.
        let (ready_sender, ready_receiver) = mpsc::sync_channel(0);
        let handle = thread::Builder::new()
            .name("wuwatappo-input".into())
            .spawn(move || {
                run_monitor(MonitorLaunch {
                    app: worker_app,
                    state,
                    stop: worker_stop,
                    exited: worker_exited,
                    previous_exited,
                    interaction,
                    shortcuts,
                    ready: ready_sender,
                })
            })
            .map_err(|error| format!("input_worker_spawn_failed: {error}"))?;
        *worker = Some(WorkerHandle {
            stop,
            exited,
            join: handle,
        });
        drop(worker);
        let ready = await_ready(ready_receiver, Duration::from_secs(3));
        let mut worker = self
            .worker
            .lock()
            .map_err(|_| "input_worker_lock_poisoned")?;
        if !worker
            .as_ref()
            .is_some_and(|w| Arc::ptr_eq(&w.stop, &start_stopped))
        {
            return Ok(self.status());
        }
        if let Err(error) = ready {
            if let Some(failed) = worker.take() {
                let exited = failed.stop_and_reap();
                if let Ok(mut retiring) = self.retiring.lock() {
                    *retiring = Some(exited);
                }
            }
            if error == "input_permission_required" {
                self.state.granted.store(false, Ordering::Release);
            }
            self.state.error(error.clone());
            self.state.running.store(false, Ordering::Release);
            drop(worker);
            let _ = self.emit_status(&app);
            return Err(error);
        }
        self.state.granted.store(true, Ordering::Release);
        self.state.running.store(true, Ordering::Release);
        drop(worker);
        let status = self.emit_status(&app)?;
        Ok(status)
    }

    fn emit_status(&self, app: &AppHandle) -> Result<InputStatus, String> {
        let status = self.status();
        app.emit("wuwa-input-status", &status)
            .map_err(|error| format!("input_status_delivery_failed: {error}"))?;
        Ok(status)
    }

    pub fn stop(&self) -> Result<(), String> {
        let mut slot = self
            .worker
            .lock()
            .map_err(|_| "input_worker_lock_poisoned")?;
        self.state.running.store(false, Ordering::Release);
        if let Some(worker) = slot.take() {
            let exited = worker.stop_and_reap();
            if let Ok(mut retiring) = self.retiring.lock() {
                *retiring = Some(exited);
            }
        }
        Ok(())
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub fn start(app: AppHandle) -> Result<InputStatus, String> {
    app.state::<InputMonitor>().start(app.clone())
}

#[tauri::command]
pub fn get_input_status(app: AppHandle) -> InputStatus {
    app.state::<InputMonitor>().status()
}

#[tauri::command]
pub fn resume_input_monitor(app: AppHandle) -> Result<InputStatus, String> {
    start(app)
}

struct Device {
    id: DeviceId,
    path: PathBuf,
    file: File,
    frame: FrameBuffer,
}

/// Open newly appeared devices and register fresh per-device ownership state.
fn scan_and_add_devices(
    devices: &mut Vec<Device>,
    known: &mut BTreeSet<PathBuf>,
    router: &mut InputRouter,
) {
    for opened in scan_devices(known) {
        let id = router.add_device(opened.trigger_ranges);
        devices.push(Device {
            id,
            path: opened.path,
            file: opened.file,
            frame: FrameBuffer::new(),
        });
    }
}

fn key_label(code: u16) -> String {
    let label = match code {
        1 => "Escape",
        2 => "1",
        3 => "2",
        4 => "3",
        5 => "4",
        6 => "5",
        7 => "6",
        8 => "7",
        9 => "8",
        10 => "9",
        11 => "0",
        12 => "-",
        13 => "=",
        14 => "Backspace",
        15 => "Tab",
        16 => "q",
        17 => "w",
        18 => "e",
        19 => "r",
        20 => "t",
        21 => "y",
        22 => "u",
        23 => "i",
        24 => "o",
        25 => "p",
        26 => "[",
        27 => "]",
        28 => "Enter",
        29 => "ControlLeft",
        30 => "a",
        31 => "s",
        32 => "d",
        33 => "f",
        34 => "g",
        35 => "h",
        36 => "j",
        37 => "k",
        38 => "l",
        39 => ";",
        40 => "'",
        41 => "`",
        42 => "ShiftLeft",
        43 => "\\",
        44 => "z",
        45 => "x",
        46 => "c",
        47 => "v",
        48 => "b",
        49 => "n",
        50 => "m",
        51 => ",",
        52 => ".",
        53 => "/",
        54 => "ShiftRight",
        55 => "NumpadMultiply",
        56 => "AltLeft",
        57 => " ",
        58 => "CapsLock",
        59 => "F1",
        60 => "F2",
        61 => "F3",
        62 => "F4",
        63 => "F5",
        64 => "F6",
        65 => "F7",
        66 => "F8",
        67 => "F9",
        68 => "F10",
        69 => "NumLock",
        70 => "ScrollLock",
        71 => "Numpad7",
        72 => "Numpad8",
        73 => "Numpad9",
        74 => "NumpadSubtract",
        75 => "Numpad4",
        76 => "Numpad5",
        77 => "Numpad6",
        78 => "NumpadAdd",
        79 => "Numpad1",
        80 => "Numpad2",
        81 => "Numpad3",
        82 => "Numpad0",
        83 => "NumpadDecimal",
        87 => "F11",
        88 => "F12",
        96 => "NumpadEnter",
        97 => "ControlRight",
        98 => "NumpadDivide",
        99 => "PrintScreen",
        100 => "AltRight",
        102 => "Home",
        103 => "ArrowUp",
        104 => "PageUp",
        105 => "ArrowLeft",
        106 => "ArrowRight",
        107 => "End",
        108 => "ArrowDown",
        109 => "PageDown",
        110 => "Insert",
        111 => "Delete",
        113 => "AudioVolumeMute",
        114 => "AudioVolumeDown",
        115 => "AudioVolumeUp",
        119 => "Pause",
        125 => "MetaLeft",
        126 => "MetaRight",
        127 => "ContextMenu",
        _ => return format!("Key{code}"),
    };
    label.to_owned()
}

/// Pointer sample expressed in the payload, CSS and global CSS coordinate
/// spaces derived from a published window-geometry snapshot.
struct PointerSample {
    position: MousePosition,
    css_x: f64,
    css_y: f64,
    global_css_x: f64,
    global_css_y: f64,
}

fn sample_from_snapshot(
    geometry: crate::windows::MainGeometry,
    cursor_x: f64,
    cursor_y: f64,
) -> PointerSample {
    // The official frontend converts the payload with Tauri's scale factor and
    // inner position. Convert physical -> CSS with WebKit's real DPR, then back
    // to the payload coordinate space the frontend expects.
    let (css_x, css_y) = crate::geometry::physical_to_css(
        cursor_x,
        cursor_y,
        geometry.origin_x,
        geometry.origin_y,
        geometry.dpr,
    );
    let (x, y) = crate::geometry::css_to_payload(
        css_x,
        css_y,
        geometry.origin_x,
        geometry.origin_y,
        geometry.tauri_scale.max(f64::EPSILON),
    );
    PointerSample {
        position: MousePosition {
            x,
            y,
            member_id: None,
        },
        css_x,
        css_y,
        // Auxiliary windows store their regions in global CSS coordinates.
        global_css_x: geometry.origin_x / geometry.dpr + css_x,
        global_css_y: geometry.origin_y / geometry.dpr + css_y,
    }
}

/// Sample the pointer without touching a Tauri window getter: the input
/// worker thread must never dispatch work that the GTK main thread has to
/// answer. Geometry, scale and the cursor fallback come from snapshots the
/// main thread publishes.
fn mouse_sample(
    app: &AppHandle,
    snapshot: &InteractionSnapshot,
    pointer: Option<&crate::pointer::PointerReader>,
) -> Option<(MousePosition, f64, f64)> {
    let geometry = snapshot.main_geometry()?;
    let (cursor_x, cursor_y) = pointer
        .and_then(crate::pointer::PointerReader::position)
        .or_else(|| snapshot.cursor_position())?;
    let mut sample = sample_from_snapshot(geometry, cursor_x, cursor_y);
    let state = app.state::<InputMonitor>();
    // Share the CSS sample with the GTK thread: `apply_main_input_shape`
    // witnesses fast region transitions against it.
    state
        .state
        .pointer
        .record_sample(sample.css_x, sample.css_y);
    let (x, y) = (sample.position.x, sample.position.y);
    sample.position.member_id = snapshot.member_at_payload(x, y);
    Some((sample.position, sample.global_css_x, sample.global_css_y))
}

/// The synthetic out-of-region position used when the pointer is outside the
/// shaped input region. Derived from the live window origin/scale so it stays
/// outside every hit region even on monitors with negative coordinates.
fn pointer_leave_payload(snapshot: &InteractionSnapshot) -> MousePosition {
    let (origin_x, origin_y, scale) = snapshot
        .main_geometry()
        .map(|geometry| (geometry.origin_x, geometry.origin_y, geometry.tauri_scale))
        .unwrap_or((0.0, 0.0, 1.0));
    pointer_leave_position(origin_x, origin_y, scale)
}

fn update_reenter_proof(
    state: &MonitorState,
    snapshot: &InteractionSnapshot,
    css_x: f64,
    css_y: f64,
) -> bool {
    state
        .pointer
        .update_reenter_proof(css_x, css_y, |x, y| snapshot.main_shape_covers(x, y))
}

/// The official frontend keeps the shortcut table in the native layer. The same
/// evdev stream that counts key presses therefore also drives `app-shortcut`.
fn dispatch_shortcut(
    app: &AppHandle,
    shortcuts: &crate::shortcuts::Shortcuts,
    held: &BTreeSet<u16>,
    key: Option<u32>,
) {
    let Some(key) = key else {
        return;
    };
    let modifiers = crate::shortcuts::modifiers_from(held);
    if let Some(action) = shortcuts.action_for(key, modifiers) {
        // If the window was hidden into the tray, F9 must be able to restore
        // it even on desktops whose tray host does not render AppIndicator
        // icons. Keep the pet's own visibility state untouched in that case.
        if action == "togglePet" && crate::menu::hidden_to_tray() {
            crate::menu::show_main(app);
            return;
        }
        let _ = app.emit("app-shortcut", action);
    }
}

struct MouseSample {
    position: MousePosition,
    css_x: f64,
    css_y: f64,
    auxiliary: bool,
    interaction: Arc<InteractionSnapshot>,
}

fn sample_mouse_event_with(
    app: &AppHandle,
    interaction: Arc<InteractionSnapshot>,
    pointer: Option<&crate::pointer::PointerReader>,
) -> Option<MouseSample> {
    let (position, css_x, css_y) = mouse_sample(app, &interaction, pointer)?;
    Some(MouseSample {
        position,
        css_x,
        css_y,
        auxiliary: interaction.auxiliary_contains(css_x, css_y),
        interaction,
    })
}

fn sample_mouse_event(
    app: &AppHandle,
    interaction: &InteractionReader,
    pointer: Option<&crate::pointer::PointerReader>,
) -> Option<MouseSample> {
    sample_mouse_event_with(app, interaction.snapshot(), pointer)
}

fn emit_mouse_event(
    app: &AppHandle,
    sample: &MouseSample,
    button: &'static str,
    action: &'static str,
    main_target: bool,
) {
    let monitor = app.state::<InputMonitor>();
    let inside = monitor.pointer_inside();
    let swallow = sample.interaction.swallow_active();
    let ui_target = button_targets_ui(inside, swallow);
    crate::logging::debug_log!(
        app,
        "[MOUSE] {button} {action} payload=({:.0},{:.0}) css=({:.0},{:.0}) aux={} target={main_target} inside={inside} ui={ui_target}",
        sample.position.x,
        sample.position.y,
        sample.css_x,
        sample.css_y,
        sample.auxiliary
    );
    if !main_target {
        return;
    }
    // Outside the shaped input region the sampled position is XWayland's
    // frozen last-inside coordinate. Keep sending the button for the global
    // click counter, but replace the companion move with an out-of-region
    // sentinel so the official frontend cannot hit-test the pet or reward UI.
    let move_position = if ui_target {
        sample.position
    } else {
        pointer_leave_payload(&sample.interaction)
    };
    let payload = MouseButton {
        button,
        action,
        member_id: if ui_target {
            sample.position.member_id
        } else {
            None
        },
    };
    monitor.emit_pointer_button(app, move_position, payload);
}

fn handle_mouse_button_event(
    context: &EventContext<'_>,
    router: &mut InputRouter,
    device_id: DeviceId,
    code: u16,
    value: i32,
) {
    match router.mouse_button_event(device_id, code, value) {
        MouseButtonChange::Press { button } => {
            let Some(sample) =
                sample_mouse_event(context.app, context.interaction, context.pointer)
            else {
                router.cancel_mouse_press(device_id, code);
                return;
            };
            let main_target = !sample.auxiliary;
            router.commit_mouse_press(button, main_target);
            emit_mouse_event(context.app, &sample, button, "press", main_target);
        }
        MouseButtonChange::Release {
            button,
            main_target,
        } => {
            let Some(sample) =
                sample_mouse_event(context.app, context.interaction, context.pointer)
            else {
                return;
            };
            emit_mouse_event(context.app, &sample, button, "release", main_target);
        }
        MouseButtonChange::Ignored => {}
    }
}

fn key_label_for(layout: Option<&crate::layout::KeyLayout>, code: u16) -> String {
    layout
        .and_then(|layout| layout.label(code))
        .unwrap_or_else(|| key_label(code))
}

fn counting_paused(app: &AppHandle) -> bool {
    app.try_state::<crate::windows::WindowState>()
        .is_some_and(|state| state.pet_sleeping())
}

fn apply_key_effect(
    app: &AppHandle,
    router: &InputRouter,
    layout: Option<&crate::layout::KeyLayout>,
    shortcuts: &crate::shortcuts::Shortcuts,
    effect: KeyEventEffect,
) {
    match effect {
        KeyEventEffect::KeyPress { code } => {
            let key_code = if crate::shortcuts::is_modifier(code) {
                None
            } else {
                layout
                    .and_then(|layout| layout.dom_key_code(code))
                    .or_else(|| crate::shortcuts::dom_key_code(code))
            };
            dispatch_shortcut(app, shortcuts, router.pressed_keys(), key_code);
            if !counting_paused(app) {
                let _ = app.emit("key-press", key_label_for(layout, code));
            }
        }
        KeyEventEffect::KeyRelease { code } => {
            if !counting_paused(app) {
                let _ = app.emit("key-release", key_label_for(layout, code));
            }
        }
        KeyEventEffect::GamepadPress => {
            if !counting_paused(app) {
                let _ = app.emit("gamepad-button-press", ());
            }
        }
        KeyEventEffect::None => {}
    }
}

struct DeviceFrameEvent {
    device_id: DeviceId,
    event: RawEvent,
}

struct EventContext<'a> {
    app: &'a AppHandle,
    interaction: &'a InteractionReader,
    pointer: Option<&'a crate::pointer::PointerReader>,
    layout: Option<&'a crate::layout::KeyLayout>,
    shortcuts: &'a crate::shortcuts::Shortcuts,
}

fn apply_frame_event(
    state: &MonitorState,
    router: &mut InputRouter,
    frame: DeviceFrameEvent,
    context: &EventContext<'_>,
) {
    let DeviceFrameEvent { device_id, event } = frame;
    if is_pointer_motion(event) {
        // Any pointer motion invalidates the "frozen sample is still true"
        // assumption behind the region re-enter check, so every relative or
        // absolute pointer packet bumps the epoch.
        state.pointer.note_motion();
        return;
    }
    match event.type_ {
        EV_ABS => {
            let presses = router.abs_event(device_id, event.code, event.value);
            for _ in 0..presses {
                if !counting_paused(context.app) {
                    let _ = context.app.emit("gamepad-button-press", ());
                }
            }
        }
        EV_KEY => {
            if is_mouse_button(event.code) {
                handle_mouse_button_event(context, router, device_id, event.code, event.value);
            } else {
                let effect = router.key_event(device_id, event.code, event.value);
                apply_key_effect(
                    context.app,
                    router,
                    context.layout,
                    context.shortcuts,
                    effect,
                );
            }
        }
        _ => {}
    }
}

/// Re-synchronize a device after `SYN_DROPPED` ended with `SYN_REPORT`.
///
/// `EVIOCGKEY` is the authoritative current key/button bitmap: only presses
/// this device had announced and that are now up produce release events.
/// Keys down in the bitmap but never announced by this device are not turned
/// into synthetic presses, so a key held before monitoring began or data
/// corrupted during the drop cannot cause a spurious click. Gamepad hat and
/// trigger axes use `EVIOCGABS` to clear stale state without emitting presses.
fn resync_device_state(context: &EventContext<'_>, router: &mut InputRouter, device: &Device) {
    if let Some(bitmap) = read_key_bitmap(&device.file) {
        let releases = router.resync_releases(device.id, &bitmap);
        for code in releases {
            if is_mouse_button(code) {
                if let MouseButtonChange::Release {
                    button,
                    main_target,
                } = router.mouse_button_event(device.id, code, 0)
                {
                    if let Some(sample) =
                        sample_mouse_event(context.app, context.interaction, context.pointer)
                    {
                        emit_mouse_event(context.app, &sample, button, "release", main_target);
                    }
                }
            } else {
                let effect = router.key_event(device.id, code, 0);
                apply_key_effect(
                    context.app,
                    router,
                    context.layout,
                    context.shortcuts,
                    effect,
                );
            }
        }
    }
    let snapshot = AbsSnapshot {
        hat: [
            abs_value(&device.file, ABS_HAT0X),
            abs_value(&device.file, ABS_HAT0Y),
        ],
        triggers: [
            abs_value(&device.file, ABS_Z).or_else(|| abs_value(&device.file, ABS_GAS)),
            abs_value(&device.file, ABS_RZ).or_else(|| abs_value(&device.file, ABS_BRAKE)),
        ],
    };
    router.resync_abs(device.id, snapshot);
}

fn emit_device_removal(context: &EventContext<'_>, removal: DeviceRemoval) {
    let DeviceRemoval {
        released_keys,
        released_mouse_buttons,
        released_gamepad_buttons: _,
    } = removal;
    for code in released_keys {
        let _ = context
            .app
            .emit("key-release", key_label_for(context.layout, code));
    }
    for (button, main_target) in released_mouse_buttons {
        if let Some(sample) = sample_mouse_event(context.app, context.interaction, context.pointer)
        {
            emit_mouse_event(context.app, &sample, button, "release", main_target);
        }
    }
}

fn await_ready(
    receiver: mpsc::Receiver<Result<(), String>>,
    timeout: Duration,
) -> Result<(), String> {
    receiver
        .recv_timeout(timeout)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => "input_worker_initialization_timeout",
            mpsc::RecvTimeoutError::Disconnected => "input_worker_initialization_failed",
        })?
}

struct MonitorLaunch {
    app: AppHandle,
    state: Arc<MonitorState>,
    stop: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    previous_exited: Option<Arc<AtomicBool>>,
    interaction: InteractionReader,
    shortcuts: crate::shortcuts::Shortcuts,
    ready: mpsc::SyncSender<Result<(), String>>,
}

fn run_monitor(launch: MonitorLaunch) {
    let MonitorLaunch {
        app,
        state,
        stop,
        exited,
        previous_exited,
        interaction,
        shortcuts,
        ready,
    } = launch;
    let _exit = WorkerExit(exited);
    if let Some(previous) = previous_exited {
        // Let a retiring worker drain its last event batch before this one
        // starts scanning. The wait is bounded and runs here, never on the
        // main thread.
        let deadline = Instant::now() + Duration::from_millis(250);
        while !previous.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
    }
    let mut devices = Vec::new();
    let mut known = BTreeSet::new();
    let mut router = InputRouter::new();
    let pointer = crate::pointer::PointerReader::new();
    let layout = crate::layout::KeyLayout::new();
    if layout.is_none() {
        eprintln!("[input] xkb keymap unavailable; using the US fallback mapping");
    }
    scan_and_add_devices(&mut devices, &mut known, &mut router);
    if devices.is_empty() {
        let error = "input_permission_required".to_owned();
        let _ = ready.send(Err(error));
        return;
    }
    if ready.send(Ok(())).is_err() {
        return;
    }
    let context = EventContext {
        app: &app,
        interaction: &interaction,
        pointer: pointer.as_ref(),
        layout: layout.as_ref(),
        shortcuts: &shortcuts,
    };

    let mut last_scan = Instant::now();
    let mut last_position: Option<(f64, f64)> = None;
    let mut last_move_emit = Instant::now() - Duration::from_millis(100);
    let mut buffer = [0u8; READ_BUFFER_BYTES];

    while !stop.load(Ordering::Acquire) {
        if last_scan.elapsed() > Duration::from_secs(2) {
            scan_and_add_devices(&mut devices, &mut known, &mut router);
            last_scan = Instant::now();
        }
        let mut pollfds: Vec<PollFd> = devices
            .iter()
            .map(|device| PollFd {
                fd: device.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let polled = unsafe {
            libc::poll(
                pollfds.as_mut_ptr() as *mut libc::pollfd,
                pollfds.len() as libc::nfds_t,
                16,
            )
        };
        if polled > 0 {
            let mut stale = Vec::new();
            for (index, pollfd) in pollfds.iter().enumerate() {
                if pollfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    stale.push(index);
                    continue;
                }
                if pollfd.revents & libc::POLLIN == 0 {
                    continue;
                }
                let bytes = match devices[index].file.read(&mut buffer) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                    // A keyboard/mouse was unplugged. Forget the path so the
                    // next scan can reopen it if the device comes back.
                    Err(_) => {
                        stale.push(index);
                        continue;
                    }
                };
                for event in decode_events(&buffer[..bytes]) {
                    let step = devices[index].frame.push(event);
                    match step {
                        FrameStep::Collecting => {}
                        FrameStep::Ready => {
                            let device_id = devices[index].id;
                            let frame = devices[index].frame.take_frame();
                            for frame_event in frame {
                                apply_frame_event(
                                    &state,
                                    &mut router,
                                    DeviceFrameEvent {
                                        device_id,
                                        event: frame_event,
                                    },
                                    &context,
                                );
                            }
                        }
                        FrameStep::Resync => {
                            resync_device_state(&context, &mut router, &devices[index]);
                        }
                    }
                }
            }
            for index in stale.into_iter().rev() {
                if index < devices.len() {
                    let device = devices.remove(index);
                    known.remove(&device.path);
                    let removal = router.remove_device(device.id);
                    emit_device_removal(&context, removal);
                }
            }
        }
        // Cursor movement is polled so it also works for absolute/touchpad devices.
        if state.pointer.take_resync() && state.pointer.inside() {
            last_position = None;
        }
        let snapshot = interaction.snapshot();
        if !state.pointer.inside() && !snapshot.swallow_active() {
            // Outside the shaped input region XWayland reports the frozen
            // last-inside coordinate while the pointer travels over native
            // Wayland surfaces, and stays live while it is over other X
            // windows. Neither sample may reach the official frontend as a
            // mouse move: the frozen one is not the true position, and a live
            // one taken over another window still hit-tests against THIS
            // window's CSS coordinates, so it re-lights the pet hover when
            // that window overlaps the pet rect. The GDK leave already
            // emitted one `mouse-leave` that closed the hover and a press
            // outside re-sends its own out-of-region sentinel move, and the
            // auto-hide unhide path is likewise driven by the leave event —
            // nothing else is emitted until a crossing or a rebuilt shape
            // proves a re-entry.
            if last_move_emit.elapsed() >= Duration::from_millis(33) {
                last_move_emit = Instant::now();
                if let Some(sample) = sample_mouse_event_with(&app, snapshot, pointer.as_ref()) {
                    if sample.auxiliary {
                        last_position = None;
                    } else if update_reenter_proof(
                        &state,
                        &sample.interaction,
                        sample.css_x,
                        sample.css_y,
                    ) {
                        // No motion since the leave, the sample is the true
                        // position, it lands on the current shape, and the
                        // shape went through an uncovered moment since the
                        // leave: a region rebuilt around the parked pointer.
                        // Re-arm the inside state (resync forces the next
                        // sample out) because KWin will not.
                        state.pointer.mark_entered();
                        last_position = None;
                        crate::logging::debug_log!(
                            &app,
                            "[POINTER] re-entered hit region without motion"
                        );
                    }
                }
            }
        } else if last_move_emit.elapsed() >= Duration::from_millis(33) {
            if let Some(sample) = sample_mouse_event_with(&app, snapshot, pointer.as_ref()) {
                if !sample.auxiliary {
                    let position = sample.position;
                    let changed = last_position
                        .map(|(x, y)| {
                            (x - position.x).abs() > 0.01 || (y - position.y).abs() > 0.01
                        })
                        .unwrap_or(true);
                    if changed {
                        last_position = Some((position.x, position.y));
                        app.state::<InputMonitor>()
                            .emit_pointer_move(&app, position);
                    }
                } else {
                    last_position = None;
                }
                last_move_emit = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_timeout_rejects_late_workers_and_distinguishes_disconnect() {
        let (tx, rx) = mpsc::sync_channel(0);
        assert_eq!(
            await_ready(rx, Duration::ZERO).unwrap_err(),
            "input_worker_initialization_timeout"
        );
        assert!(tx.send(Ok(())).is_err());
        let (tx, rx) = mpsc::sync_channel(0);
        drop(tx);
        assert_eq!(
            await_ready(rx, Duration::from_secs(1)).unwrap_err(),
            "input_worker_initialization_failed"
        );
    }
    use crate::input::devices::*;
    use crate::input::evdev::{
        ABS_X, ABS_Y, EV_REL, EV_SYN, REL_X, REL_Y, SYN_DROPPED, SYN_REPORT,
    };
    use crate::input::pointer_hover::{pointer_reenter_proven, POINTER_LEAVE_EPOCH_UNSET};

    #[test]
    fn pointer_leave_payload_maps_outside_the_viewport() {
        for (origin_x, origin_y, scale) in
            [(0.0, 0.0, 1.0), (2560.0, 0.0, 1.5), (-3840.0, -120.0, 1.25)]
        {
            let payload = pointer_leave_position(origin_x, origin_y, scale);
            let css_x = (payload.x - origin_x) / scale;
            let css_y = (payload.y - origin_y) / scale;
            assert!(
                (css_x - POINTER_LEAVE_CSS_OFFSET).abs() < 1e-6,
                "{origin_x}/{scale}"
            );
            assert!(
                (css_y - POINTER_LEAVE_CSS_OFFSET).abs() < 1e-6,
                "{origin_y}/{scale}"
            );
            assert!(css_x < 0.0 && css_y < 0.0);
            assert!(payload.member_id.is_none());
        }
        let serialized =
            serde_json::to_value(pointer_leave_position(0.0, 0.0, 1.0)).expect("serialize leave");
        assert!(serialized.get("memberId").is_none());
    }

    #[test]
    fn pointer_leave_payload_survives_a_stale_window_origin() {
        // The official frontend caches innerPosition/scale; a sentinel written
        // right after a monitor switch may still be converted with the previous
        // origin.
        let scale = 1.5;
        let payload = pointer_leave_position(2560.0, 0.0, scale);
        for stale_origin_x in [-5120.0, -2560.0, 0.0, 2560.0, 5120.0] {
            assert!(
                (payload.x - stale_origin_x) / scale < 0.0,
                "{stale_origin_x}"
            );
            assert!((payload.y - 0.0) / scale < 0.0);
        }
    }

    #[test]
    fn pointer_crossing_state_gates_ui_events() {
        let monitor = InputMonitor::new();
        assert!(!monitor.pointer_inside());
        assert!(!monitor.state.pointer.resync_pending());

        monitor.mark_pointer_entered();
        assert!(monitor.pointer_inside());
        assert!(monitor.state.pointer.take_resync());
        assert!(button_targets_ui(true, false));

        monitor.mark_pointer_left();
        assert!(!monitor.pointer_inside());
        assert!(!monitor.state.pointer.resync_pending());
        assert!(!button_targets_ui(false, false));
        assert!(
            button_targets_ui(false, true),
            "swallow keeps live coordinates"
        );

        monitor.mark_pointer_entered();
        assert!(monitor.state.pointer.take_resync());
    }

    #[test]
    fn mark_pointer_left_snapshots_the_motion_epoch() {
        let monitor = InputMonitor::new();
        assert_eq!(
            monitor.state.pointer.leave_motion_epoch(),
            POINTER_LEAVE_EPOCH_UNSET
        );
        for _ in 0..3 {
            monitor.state.pointer.note_motion();
        }
        monitor.mark_pointer_left();
        assert_eq!(monitor.state.pointer.leave_motion_epoch(), 3);
    }

    #[test]
    fn pointer_uncovered_witness_is_tagged_with_the_motion_epoch() {
        let monitor = InputMonitor::new();
        assert_eq!(
            monitor.state.pointer.uncovered_motion_epoch(),
            POINTER_LEAVE_EPOCH_UNSET
        );
        for _ in 0..4 {
            monitor.state.pointer.note_motion();
        }
        monitor.mark_pointer_uncovered();
        assert_eq!(monitor.state.pointer.uncovered_motion_epoch(), 4);
        // A leave does not erase the witness: a region churn may be applied
        // before the leave reaches the GTK thread, and that transition still
        // happened after the last physical motion.
        for _ in 0..5 {
            monitor.state.pointer.note_motion();
        }
        monitor.mark_pointer_left();
        assert_eq!(monitor.state.pointer.uncovered_motion_epoch(), 4);
        // After a real move the old witness cannot prove the re-entry; a new
        // uncovered moment is tagged with the new epoch and does.
        assert!(!pointer_reenter_proven(9, 9, true, 4));
        monitor.mark_pointer_uncovered();
        assert!(pointer_reenter_proven(9, 9, true, 9));
    }

    #[test]
    fn pointer_reenter_requires_a_leave_coverage_and_a_matching_witness() {
        // Before any leave the sentinel epoch blocks the check: a boot-time
        // frozen sample may predate the window and must not re-arm inside.
        assert!(!pointer_reenter_proven(
            0,
            POINTER_LEAVE_EPOCH_UNSET,
            true,
            0
        ));
        assert!(!pointer_reenter_proven(0, 0, false, 0));
        // A physical exit freezes inside the unchanged pet rect: no uncovered
        // moment shares the leave epoch, so the shape never rebuilt under the
        // pointer and the sample must not re-open the hover.
        assert!(!pointer_reenter_proven(0, 0, true, 1));
        assert!(pointer_reenter_proven(0, 0, true, 0));
        // Motion after the leave: the sample may be stale, so only a real
        // crossing event may re-arm the inside state.
        assert!(!pointer_reenter_proven(1, 0, true, 0));
        // A witness recorded before the last move proves nothing either.
        assert!(!pointer_reenter_proven(2, 2, true, 1));
    }

    #[test]
    fn shape_uncovered_compares_the_sample_against_the_applied_shape() {
        let pet = |x: f64, y: f64| (100.0..200.0).contains(&x) && (100.0..200.0).contains(&y);
        // Mode 0 ignores all input and covers nothing, even without a sample.
        assert!(shape_uncovered(true, None, pet));
        // Mode 1 without a sample cannot witness anything yet.
        assert!(!shape_uncovered(false, None, pet));
        // A sample outside the new shape is the region moving off the pointer.
        assert!(shape_uncovered(false, Some((10.0, 120.0)), pet));
        // A sample inside the new shape is the pointer staying put.
        assert!(!shape_uncovered(false, Some((150.0, 150.0)), pet));
    }

    #[test]
    fn gamepad_buttons_stay_out_of_keyboard_and_mouse_ranges() {
        for code in [0x120, 0x12b, 0x130, 0x13f, 0x220, 0x223, 0x2c0, 0x2e7] {
            assert!(is_gamepad_button(code), "expected gamepad button {code}");
        }
        for code in [1, 65, 272, 274, 0x100, 0x110, 0x119, 0x224, 0x2e8] {
            assert!(!is_gamepad_button(code), "unexpected gamepad button {code}");
        }
    }

    #[test]
    fn hat_axes_cover_both_dpad_directions() {
        assert_eq!(hat_axis(ABS_HAT0X), Some(0));
        assert_eq!(hat_axis(ABS_HAT0Y), Some(1));
        assert_eq!(hat_axis(0x00), None);
    }

    #[test]
    fn dpad_diagonals_emit_each_direction_transition() {
        assert_eq!(hat_directions(0, 0), [false, false, false, false]);
        assert_eq!(hat_directions(1, 0), [false, false, false, true]);
        assert_eq!(hat_directions(1, -1), [true, false, false, true]);
        assert_eq!(hat_directions(-1, 1), [false, true, true, false]);
    }

    #[test]
    fn auto_repeat_is_not_a_key_release() {
        assert_eq!(key_edge(1), Some(true));
        assert_eq!(key_edge(0), Some(false));
        assert_eq!(key_edge(2), None);
        assert_eq!(key_edge(-1), None);
    }

    #[test]
    fn trigger_axes_cover_analog_and_alternate_names() {
        assert_eq!(trigger_axis(ABS_Z), Some(0));
        assert_eq!(trigger_axis(ABS_GAS), Some(0));
        assert_eq!(trigger_axis(ABS_RZ), Some(1));
        assert_eq!(trigger_axis(ABS_BRAKE), Some(1));
        assert_eq!(trigger_axis(ABS_HAT0X), None);
        assert!(!trigger_pressed(64, (0, 255)));
        assert!(trigger_pressed(200, (0, 255)));
        assert!(trigger_pressed(6, (0, 10)));
        assert!(!trigger_pressed(5, (0, 10)));
    }

    #[test]
    fn granted_reports_permission_separately_from_the_worker_state() {
        let state = MonitorState {
            running: AtomicBool::new(false),
            granted: AtomicBool::new(true),
            pointer: PointerHover::new(),
            pointer_emit_lock: Mutex::new(()),
            error: Mutex::new(Some("input_monitor_not_running".into())),
        };
        let status = state.status();
        assert!(status.granted);
        assert!(!status.running);
        assert_eq!(status.error.as_deref(), Some("input_monitor_not_running"));

        state.granted.store(false, Ordering::Release);
        let status = state.status();
        assert!(!status.granted);
        assert!(!status.running);
    }

    #[test]
    fn pointer_sample_maps_fractional_scale_and_negative_origin() {
        let geometry = crate::windows::MainGeometry {
            origin_x: -3840.0,
            origin_y: 75.0,
            tauri_scale: 1.0,
            dpr: 1.5,
            available: true,
        };
        let sample = sample_from_snapshot(geometry, -3540.0, 375.0);
        assert!((sample.css_x - 200.0).abs() < 1e-9);
        assert!((sample.css_y - 200.0).abs() < 1e-9);
        assert!((sample.position.x - (-3640.0)).abs() < 1e-9);
        assert!((sample.position.y - 275.0).abs() < 1e-9);
        assert!((sample.global_css_x - (-3840.0 / 1.5 + 200.0)).abs() < 1e-9);
        assert!((sample.global_css_y - (75.0 / 1.5 + 200.0)).abs() < 1e-9);

        // A Tauri scale different from WebKit's DPR only affects the payload
        // conversion, never the CSS hit-test position.
        let geometry = crate::windows::MainGeometry {
            origin_x: 200.0,
            origin_y: 100.0,
            tauri_scale: 2.0,
            dpr: 1.5,
            available: true,
        };
        let sample = sample_from_snapshot(geometry, 500.0, 400.0);
        assert!((sample.css_x - 200.0).abs() < 1e-9);
        assert!((sample.css_y - 200.0).abs() < 1e-9);
        assert!((sample.position.x - 600.0).abs() < 1e-9);
        assert!((sample.position.y - 500.0).abs() < 1e-9);
    }

    #[test]
    fn syn_dropped_data_frame_does_not_update_pointer_epoch_or_sample() {
        let monitor = InputMonitor::new();
        monitor.state.pointer.record_sample(12.0, 34.0);
        let pointer = &monitor.state.pointer;
        let mut frame = FrameBuffer::new();
        let dropped = [
            RawEvent {
                type_: EV_SYN,
                code: SYN_DROPPED,
                value: 0,
            },
            RawEvent {
                type_: EV_REL,
                code: REL_X,
                value: 7,
            },
            RawEvent {
                type_: EV_REL,
                code: REL_Y,
                value: -3,
            },
            RawEvent {
                type_: EV_ABS,
                code: ABS_X,
                value: 500,
            },
            RawEvent {
                type_: EV_ABS,
                code: ABS_Y,
                value: 700,
            },
            RawEvent {
                type_: EV_SYN,
                code: SYN_REPORT,
                value: 0,
            },
        ];
        for event in dropped {
            match frame.push(event) {
                FrameStep::Ready => {
                    for frame_event in frame.take_frame() {
                        if is_pointer_motion(frame_event) {
                            pointer.note_motion();
                        }
                    }
                }
                FrameStep::Collecting | FrameStep::Resync => {}
            }
        }
        assert_eq!(pointer.motion_epoch(), 0);
        assert_eq!(pointer.sample(), Some((12.0, 34.0)));

        // A complete valid frame is delivered and bumps the epoch.
        assert_eq!(
            frame.push(RawEvent {
                type_: EV_REL,
                code: REL_X,
                value: 2,
            }),
            FrameStep::Collecting
        );
        assert_eq!(
            frame.push(RawEvent {
                type_: EV_SYN,
                code: SYN_REPORT,
                value: 0,
            }),
            FrameStep::Ready
        );
        for frame_event in frame.take_frame() {
            if is_pointer_motion(frame_event) {
                pointer.note_motion();
            }
        }
        assert_eq!(pointer.motion_epoch(), 1);
    }

    #[test]
    fn stopping_the_worker_does_not_join_on_the_caller_thread() {
        let monitor = Arc::new(InputMonitor::new());
        let stop = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_exited = exited.clone();
        let worker_release = release.clone();
        let join = thread::spawn(move || {
            let _exit = WorkerExit(worker_exited);
            while !worker_stop.load(Ordering::Acquire) || !worker_release.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
        });
        *monitor.worker.lock().unwrap() = Some(WorkerHandle {
            stop,
            exited: exited.clone(),
            join,
        });
        let (done_sender, done_receiver) = mpsc::channel();
        let stopper = monitor.clone();
        let start = Instant::now();
        let stopper_thread = thread::spawn(move || {
            let _ = done_sender.send(stopper.stop());
        });
        let result = done_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("stop must not wait for the worker's exit");
        assert!(result.is_ok());
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(!exited.load(Ordering::Acquire));
        assert!(monitor.worker.lock().unwrap().is_none());
        assert!(monitor.retiring.lock().unwrap().is_some());
        release.store(true, Ordering::Release);
        stopper_thread.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !exited.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(exited.load(Ordering::Acquire));
    }
}
