# Architecture

The official static frontend owns the pet UI, account flows, inventory, rooms and game rules. The Rust host supplies desktop integration through Tauri 2, GTK 3 and WebKitGTK 4.1. The same codebase produces two separate applications.

## Build identity

| Property | CN | GLOBAL |
| --- | --- | --- |
| Application ID | `dev.w33d.wuwatappo.cn.linux` | `dev.w33d.wuwatappo.global.linux` |
| Launcher and icon ID | `wuwa-tappo-linux` | `wuwa-tappo-global-linux` |
| Executable and WM_CLASS instance | `wuwatappo-linux` | `wuwatappo-global-linux` |
| Product and autostart name | Wuwa Tappo CN Linux | Wuwa Tappo GLOBAL Linux |
| Counter environment | `cn-cn-prod` | `global-global-prod` |

`scripts/regions.mjs` defines the official origins and working paths. `scripts/build.mjs` selects an upstream lock, generates icons and prepares the embedded tree. `prepare-frontend.mjs` verifies the snapshot before changing a copy of the scripts and styles. Each patch checks its exact anchors and expected match count. An unexpected upstream change stops preparation.

`build-identity.mjs` binds the regional identifier, executable, Linux and upstream versions, source fingerprint, lock, prepared files and icons. `build.rs` checks the target and passes the same configuration to `tauri_build` and `generate_context!`. The native host checks its identity at startup. Language, account and launch arguments cannot change regions. The packager reads the binary marker without executing the file.

## Startup and shutdown

1. `run.sh` takes the launcher lock and selects X11 compositing. It can apply newly granted group membership through `newgrp`. The parent shell retains the lock and closes its descriptor in the child.
2. Direct launches and desktop entries also take a process lock in `single_instance.rs`. Both regions use `$XDG_RUNTIME_DIR/wuwa-tappo-linux.instance.lock`, with a UID-specific filename under `/tmp` as fallback. This prevents duplicate global input listeners. Descriptors are close-on-exec except for deliberate restart handoff.
3. The host initializes logging and secures the application data directory before creating WebViews. It restores shortcuts and finishes any interrupted reset before exposing counters, menus or windows. A failed recovery stops startup.
4. `windows.rs` creates the transparent main window. The input worker starts independently. The frontend supplies settings and translated menu labels. Rebuilding the GTK menu when submenu labels change also updates its exported D-Bus menu.

Closing the main window hides it if a tray is available. The official quit and restart paths ask the main WebView to persist clicks and then disconnect its socket. The WebView sends the two acknowledgements after the asynchronous handlers finish. Its deadlines are three seconds and two seconds respectively. Without a tray, closing dispatches `tray-quit` and schedules a six-second fallback if the frontend is unavailable.

`lifecycle.rs` serializes terminal requests. On restart, only the replacement inherits the locked file description. It validates the descriptor and restores close-on-exec. If spawning fails, the parent still owns the lock. The host hides the windows, waits 100 ms off the event loop, shuts down sockets, stops input, drains logs, releases the lock and exits. `RunEvent::Exit` shares the same idempotent cleanup. Synchronous WebKit teardown from a GTK callback can deadlock.

## IPC and window access

`ipc.rs` declares command names, window scopes and execution strategies. The dispatcher checks the caller label before dispatch. GTK work runs on the main thread, blocking handlers use `spawn_blocking`, and typed Tauri commands retain their own sync or async behavior. JSON adapters decode structured requests and encode responses. Optional fields retain defaults. Menu synchronization accepts dynamic labels and shortcut validation handles unknown actions and duplicate bindings.

Contract tests compare both snapshots and locks with the registry. They check unique runtime commands, explicitly allowed Linux additions, window labels and representative denials. Installer-only routes do not confer desktop privileges. See the [build guide](building.md#review-contract-changes) for snapshot review.

| Window | Behavior |
| --- | --- |
| `main` | Transparent, borderless, always on top, initially click-through |
| `panel` | Minimum 1100 × 760, or 958 pixels wide with the sidebar collapsed |
| `login` | Content-sized card, centered after applying updated minimum and maximum constraints |
| `login-devices` | Fixed device-list card opened from the sign-in limit prompt or Settings; hidden on close |
| `about`, `oss-notice`, `update` | Centered on the main window's monitor |
| `toast` | Centered on show and recentered when GTK reports a different physical size, including a larger initial height |

Auxiliary windows are created on demand, hidden on close and reused. Reused windows are centered using their actual outer size, including content-fitted login cards. Both frontends expand the sidebar when reopening the panel, so the host centers a collapsed panel using its upcoming expanded width and preserves any user resizing. Transparent surfaces preserve the frontend's rounded corners. GTK must keep the login window resizable for programmatic size changes. The equal minimum and maximum sizes keep the card fixed for the user. `login_window_ready` precedes `login-modal-open`.

## Sign-in and sessions

### Login devices and sleeping sessions

The official sign-in request includes a device identifier, name and platform. `get_login_device` derives the identifier and name locally: the identifier is a truncated SHA-256 digest of the machine id (or hostname when no machine id exists), and the name is the hostname. The platform is the Rust target OS name (`linux` on the supported target). The identifier and name are cached for the process lifetime; none of the fields are written to logs.

The device-limit prompt and the Settings device list open the `login-devices` window at `/login-devices`. `open_login_devices_window` stores the official payload only in native memory, shows or focuses the window, and emits `login-devices-changed`; the window reads it through `get_login_devices_snapshot`. Only that window may read or close the snapshot. `close_login_devices_window`, a window-manager close and window destruction clear it so removal tickets do not outlive the card. The snapshot is never logged.

The official frontend can put this device's session to sleep when another device signs in. It sets the sleeping cookie, emits `cat-device-sleep` for the other windows and calls `set_main_pet_sleeping`. While sleeping, the native input worker still forwards pointer and mouse events so the pet's activation button works, but it pauses key, key-release and controller counting events. The frontend already suppresses its own click accounting in that state. Entering sleep also hides the settings, About, OSS notice and login windows through the normal close paths; the device list window refuses to open while the session is sleeping.

Before opening the GLOBAL browser login page, the frontend calls `register_overseas_login_protocol`. The GLOBAL host points the per-user `wuwa-tappo-global-auth.desktop` entry at the current executable and sets the default `wuwa-buddy` handler with `xdg-mime`; it refuses to replace a handler owned by another application. CN treats the command as a no-op. The installer's `--register-callback` option remains a manual repair path.

`restart_desktop_app` uses the same locked restart path as the Linux `restart_app` bridge command.

### GLOBAL language selection

| UI | Internal value | Dictionary key | Login SDK |
| --- | --- | --- | --- |
| English, French, German, Spanish, Thai | `en fr de es th` | Same | Same |
| Traditional Chinese | `tw` | `tw` | `zh-Hant` |
| Japanese | `jp` | `jp` | `ja` |
| Korean | `kr` | `kr` | `ko` |
| Portuguese | `pt` | `pt_br` | `pt-BR` |

Selection starts with `wuwatappo-locale`, then the language cookie, browser preferences and English. Taiwanese, Hong Kong and Hant language tags select Traditional Chinese. The [dictionary index](https://wutheringwaves-wuwatappo.kurogames-global.com/app/json-host/dict_host.json) can list additional keys. The upstream selector defines the supported UI languages.

### GLOBAL browser callbacks

The official [login page](https://login-wutheringwaves-wuwatappo.kurogames-global.com/login/) receives state, scheme and language. The return route is `wuwa-buddy://auth/callback`. Keep query encoding intact. The GLOBAL browser flow sends `is_domestic=0` to `api/auth/player/query` and `api/auth/login`. The official frontend owns both HTTP requests.

The hidden desktop entry passes one URL directly to the GLOBAL executable with `--auth-callback`. The receiver validates the exact scheme, host, path, query fields, encoding and length before delivery. Cold startup passes the instance lock to a child without the URL in its arguments. Warm startup uses a Unix socket in a private directory beside the lock. Both peers check kernel credentials and the executable's device and inode through `/proc`. CN has no receiver.

The in-memory queue holds up to eight callbacks and discards expired entries on receipt or retrieval. The local `main` WebView alone has `deep-link:allow-get-current`. The `deep-link://new-url` event carries an empty array because generic listeners can observe directed events. The main window drains the queue before and after listener registration and on each notification. The official frontend checks pending state, the 15-minute lifetime and replay markers. It owns account queries, role selection and login. The host does not exchange a code, persist callbacks or replay them on restart.

### WebKit storage

WebKitGTK can hide JavaScript cookies written under `tauri://localhost`. The cookie patch reads cookies first, mirrors writes in same-origin LocalStorage and handles both day counts and absolute expiry dates. Expiration and logout clear the stored value. Windows in one profile share this state. Session restoration retries transport failures after one and two seconds. Business errors retain the official authentication handling. GLOBAL stops retrying after a token change.

Only the CN login window receives `login-account-history.js`. It records account or phone identifiers after the SDK confirms success, keeps five recent values per list and excludes passwords and codes. Missing SDK anchors disable suggestions without blocking sign-in.

## Network boundaries

The build selects one API host, one asset host and one resource pointer. See the [endpoint table](troubleshooting.md#network-diagnostics). The JavaScript bridge delegates non-target WebSockets to the browser. Native requests require a local `main`, `panel` or `login` window, the selected WSS host, port 443 and exactly `/socket.io/`. Both layers reject credentials, fragments and normalized path aliases. Query order and encoding survive the bridge.

`socket.rs` uses tokio-tungstenite and Tauri channels for open, text, binary, error and close events. It constructs the handshake without forwarding Cookie, Origin, Authorization or arbitrary headers. Window destruction clears its connections. App shutdown clears the rest. Rustls needs an explicitly installed ring provider and TLS 1.2 support for the official service.

`run_network_diagnostics` validates the region and distinct HTTPS origins before checking the run ID cache. The host probes TCP 443 with a timeout. Only successful runs enter the cache. Repeated successful IDs return `already_collected`. Failures remain retryable. The WebView checks HTTP separately, omits credentials, rejects redirects and falls back to the selected pointer if the activity response lacks a trusted resource origin.

### Linux release updates

The pinned frontend schedules checks while online and offers an interactive check. The exact entry patch bypasses the Windows manifest lookup for this operation. The Rust host accepts only the fixed latest-release endpoint for `observer130/wuwa-tappo-linux`. It compares the four numeric Linux version fields and selects exactly one matching regional x86_64 archive. Drafts, prereleases and downgrades are ineligible. The asset request uses the repository API and numeric asset ID, with at most one HTTPS redirect to the GitHub release asset CDN. No WebView headers or download URLs are accepted.

The check publishes its result through `set_latest_app_version`; the host stores the normalized version (or null) and emits `cat-latest-app-version`. The settings panel reads the current value with `get_latest_app_version` and refreshes from the event.

The local `main`, `panel`, `about` and `update` WebViews can use the updater. A successful check returns a resource in the calling WebView's table. The pinned frontend uses separate `plugin:updater|download` and `plugin:updater|install` calls. Download streams progress through the original channel, verifies the [signed digest](building.md#publish), checks the package layout and runs the offline identity probe. The archive limit is 256 MiB and the extraction limit is 512 MiB. A staged resource is tied to that specific update and caller. Neither arbitrary paths nor client-provided bytes are installable.

After the frontend persists counters and disconnects, native installation owns the restart. It exchanges the two directories with `RENAME_EXCHANGE` and starts the new executable at the original path with the inherited lock. The parent waits up to 30 seconds for the main WebView's first valid metrics report over the child's native bridge. The child acknowledges it through a private socket. Failed startup triggers rollback, with a restart of the restored program if the replacement may have taken over the callback socket. Successful updates retain the old folder for [manual recovery](troubleshooting.md#upgrades-and-resets).

## Geometry and input

### Coordinates and hit regions

GTK can apply fractional scaling when Tao still reports 1.0. `platform.js` reports the WebKit device pixel ratio and CSS viewport on load and resize. `geometry::physical_to_css` maps physical pointer samples into CSS hit rectangles. `geometry::css_to_payload` maps events back into the coordinate space expected by the frontend. Window sizes, centering, taskbar insets and the physical XShape boundary use the same conversion.

WebKitGTK snaps a CSS filter's output layer to device pixels. At a fractional scale such as 1.5, a rounded control whose `filter: drop-shadow(...)` or other filter has no blur margin can lose the rightmost device pixel of its border or antialiasing. Preparation appends a transparent `drop-shadow(0px 0px 1px transparent)` to every non-`none` filter declaration in the bundled stylesheets. The margin expands the filter region on every side and leaves the painted result unchanged. Exact filter values and counts are checked against the pinned official CSS, so a changed stylesheet stops preparation. Chromium-based WebView2 does not need this margin.

`set_main_hit_region` supplies CSS rectangles. Normally `regions` defines XShape's input area. During passthrough or chest-only interaction, `input_regions` narrows it to interactive targets such as the reward button or a member's pet. An update replaces these only when `update_native_input` is true. The Windows `nativeInput` hint does not toggle the Linux evdev worker. Mouse capture temporarily expands the shape to the full window. Auxiliary hit regions suppress forwarding to the main window.

### Pointer behavior

An independent XCB connection samples the root pointer every 33 ms. GTK crossing events maintain `pointer_inside`. On XWayland, coordinates can freeze after leave. The host emits one `mouse-leave`, suppresses outside motion and pairs outside button events with an offscreen coordinate near −100000 CSS pixels. Clicks still count without activating a target. Member IDs accompany only inside or captured events.

KWin can omit enter when the shape expands over a stationary pointer. Recovery requires evidence that the previous shape uncovered the sample, no evdev movement since leave and coverage by the new shape. Shape updates record short transitions synchronously. Captured drags keep real coordinates and suppress leave. Temporary force-ignore records state while preserving the shape so the next interaction remains possible.

The host applies cursor names recursively to GDK and WebKit child windows and mirrors them to `--wuwa-pet-cursor`. CSS on the pet subtree uses that value, preventing pointer flicker during DOM updates.

### Device events and shortcuts

The window thread publishes immutable `InteractionSnapshot` values containing geometry, scale, cursor, hit regions, auxiliary windows and flags. A worker reads a single coherent snapshot per decision without calling GTK getters. Devices under `/dev/input/event*` are rescanned every two seconds.

- Input is buffered through `SYN_REPORT`. On `SYN_DROPPED`, `EVIOCGKEY` and `EVIOCGABS` reconcile owned states. Removing a device releases only its own holds. A reconnected path starts with new ownership.
- Mouse codes 272–274 emit `mouse-button`. Keyboard codes below 256 use the active XKB layout for browser key names and DOM key codes. Auto-repeat does not release a held key.
- Gamepad button ranges, D-pad rising edges and analog triggers crossing their midpoint emit `gamepad-button-press`. A diagonal can produce two directions. The frontend counts these events.
- While the device session sleeps, key and controller counting events are withheld; pointer motion and mouse buttons remain available for the activation button.
- `shortcuts.json` stores bindings for game mode, screen switching and pet visibility. Defaults are F7, F8 and F9. Capture suspends matching. Duplicate bindings return `duplicate`. Valid changes broadcast `app-shortcuts-changed`. Matching works without focus when the input worker has permission.

### Counters, chests and logs

Counters are bucketed by environment and account. The upper bound is JavaScript's maximum safe integer. Writes use temporary files, fsync and rename. Directories use mode 0700 and counter files use 0600. Reset archives prior totals, clears the environment and records pending recovery atomically. Recovery blocks writes until shortcut and WebKit cleanup finishes, then clears the marker without archiving twice.

The chest patch initializes timers even if session restoration finishes before Vue mounts. It prefers official server time and falls back to local time. Hover visibility depends on loading, readiness and the 1000 and 2000 click thresholds. Always-show can display both timers while the service still controls claiming rewards.

`logging/` queues up to 1024 entries with reserved warning and error capacity. The writer redacts credentials, authorization, cookies, callback details and URL queries, escapes control characters and limits messages to 32K characters. Entries over 128 KiB become placeholders. The 2 MiB log rotates to `app.log.1`. Per-event debug tracing is off by default in release builds. The port adds no telemetry.
