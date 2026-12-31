# Troubleshooting

Start with the [installation guide](../README.md). CN and GLOBAL have separate profiles and share one running instance. Exit the active copy from the tray before starting another. If both start at login, only the first one to acquire the lock can run.

## GLOBAL verification

The GLOBAL build has been tested with synthetic callbacks on an isolated Linux desktop, including cold start, delivery to a hidden window, duplicate and expired state, and restart. Public activity configuration, all nine dictionaries, network diagnostics and Engine.IO handshakes and reconnections have also been checked against the official services.

**No GLOBAL account was available for end-to-end testing.** Real browser authorization and return, role selection, UID code delivery and sign-in, session renewal, logout and account recovery after an outage remain unverified. The same applies to account details, inventory, creating or joining rooms, rejoining a live room and server-side count synchronization. A successful transport test alone cannot establish those results.

The login device list, device limit prompt and sleeping-session activation flow use the same account services and have not been verified against a real account either. The manual [desktop regression checks](building.md#desktop-regression-checks) cover the native window, snapshot lifecycle and sleep behavior; automated tests cover IPC scopes, the login identity payload and contract shapes. The server-side device state transitions are not verified.

### The browser does not return to GLOBAL

From the extracted GLOBAL folder, as your desktop user, check the current handler.

Before opening the browser, the app refreshes the per-user `wuwa-tappo-global-auth.desktop` entry to point at its own executable and selects it for `wuwa-buddy`. It refuses to replace a handler owned by another application. If the browser still does not return, continue below.

```bash
xdg-mime query default x-scheme-handler/wuwa-buddy
```

The expected result is `wuwa-tappo-global-auth.desktop`.

- **No result** — Install `xdg-utils` and `desktop-file-utils`, then run `./install.sh --register-callback` without sudo. This does not change input permissions. In a source checkout, use `./install.sh --region global --register-callback` after building the release. If browser login fails, check the on-screen error and the app log for an `[AUTH] event=operation_failed ... stage=browser_open` entry; the log records a normalized reason code rather than the native message.
- **Another app owns the scheme** — Review your desktop's default applications. The installer will not silently change an existing selection. Only accept the browser prompt if it names the expected handler.
- **The wrong copy opens** — The launcher checks that the user entry points to the current executable, even if the handler name matches. A user entry takes precedence over the deb's system entry. Run `./install.sh --unregister-callback` in the old directory before moving or switching installations. Register again at the new path. Full uninstall removes a matching user entry.
- **The app is already running** — Exit CN or an older GLOBAL executable. The sender and receiver must be the same Linux user running the same executable. Check access to `/proc` and your private runtime directory. If GLOBAL is hidden, press F9 or open Settings from the tray.
- **Sign-in expired or was cancelled** — Start a new attempt from the app and finish on the newest page within 15 minutes. The official frontend requires an access token and account identifier. A code alone cannot complete this flow.

A desktop URL may appear briefly in the receiver's process arguments. Never paste a callback into a shell, bug report or chat. Do not share browser history or process listings containing arguments.

### Language or missing glyphs

GLOBAL offers English, Traditional Chinese, Japanese, Korean, French, German, Spanish, Portuguese and Thai. A saved choice overrides the language cookie, which takes priority over browser preferences. A Simplified-Chinese-only browser falls back to English. The selected language does not determine the server region.

Check the system font fallback with `fc-match :lang=ja` or `fc-match :lang=th`. Install appropriate CJK or Thai fonts if missing and restart the app. The tray starts with English labels on GLOBAL and accepts translated labels from the frontend.

## Logs

Set `region` to `cn` or `global` in the following shell examples.

```bash
region=cn
profile="${XDG_DATA_HOME:-$HOME/.local/share}/dev.w33d.wuwatappo.$region.linux"
log="$profile/logs/app.log"
tail -n 200 "$log"
```

You can also open the log directory from Settings or About. Logs rotate to `app.log.1`. During bursts, lower-priority messages can be dropped. Messages larger than 128 KiB produce a placeholder. Normal shutdown drains the queue. Forced termination can lose its final entries.

## Input and shortcuts

### Keys, clicks or shortcuts do nothing

Check both current session membership and device permissions.

```bash
id -nG
id -nG "$USER"
ls -l /dev/input/event*
grep '\[INPUT\]' "$log" | tail
```

A typical device belongs to `root:input` with mode 660. Membership grants access to input from other applications. If you accept this, run `./install.sh` or `sudo usermod -aG input "$USER"`, then sign out and back in. When only the second `id` command lists `input`, your current shell still needs the new membership. Try `./run.sh` or `newgrp input`.

Check for `granted=true running=true`. If permission exists but monitoring is stopped, retry in Settings or restart. `input_worker_initialization_timeout` means initialization exceeded three seconds. Check X11 and device responsiveness. For missing libraries, run `ldd bin/wuwatappo-linux | grep webkit`, substituting `bin/wuwatappo-global-linux` for GLOBAL.

If only pet interaction is disabled, check `game_mode=true` and try F7. Game mode persists across launches. Check any customized shortcuts in Settings. F7, F8 and F9 require the global input worker.

### Controller buttons do not count

Check `ls -l /dev/input/by-id/ | grep -iE 'joystick|gamepad'` and the same group permissions. Steam Input can translate the controller into keyboard or mouse events. Try native controller mode. After reconnecting a Bluetooth controller, allow two seconds for device discovery.

## Windows and pointer behavior

### Blank or transparent window

Run `GDK_BACKEND=x11 WEBKIT_FORCE_COMPOSITING_MODE=1 ./run.sh`. A direct launch supplies these defaults only when unset. Check for compositor effects and try an X11 session. Native Wayland is unsupported. Enable XWayland in GNOME or KDE.

### Buttons miss under fractional scaling

```bash
grep -E '\[(WEBVIEW|HIT|SHAPE|MOUSE)\]' "$log" | tail -40
```

Check the WebKit device pixel ratio against your display scale, then look for nonempty CSS hit regions and XShape rectangles. A persistent `rects=0` can indicate game mode or an empty frontend region. `force_ignore=true (regions kept)` preserves interaction after dragging. In a debug build, `target=true` indicates a forwarded event. `aux=true` suppresses delivery to the pet when the pointer is over another app window. Release builds normally omit per-event mouse coordinates.

With mixed display scales, move the pet to the target display and reopen the panel. The Linux host does not broadcast Windows display-change events on hotplug. Existing panels can require reopening after resolution or layout changes. Drag a clipped window by its title bar. The current-monitor synchronization command makes the main window visible across workspaces without moving it to a new monitor.

### Rounded controls lose a thin strip at fractional scaling

At fractional scales such as 150%, WebKitGTK can round a CSS filter's output to device pixels and cut off the rightmost pixel column of a rounded control's border or shadow. Preparation adds a transparent 1px blur margin to every non-`none` filter declaration in the official stylesheets so the filter region extends past the painted border. If this strip appears, confirm that the running binary embeds a prepared frontend; a stylesheet change that is not covered by the margin stops preparation. See [fractional scaling](architecture.md#coordinates-and-hit-regions).

### Hover, dragging and click-through

XWayland can freeze pointer coordinates outside the pet's input shape. The host suppresses stale motion and keeps counting outside clicks. On KWin a stationary pointer can require movement before hover returns. After dragging, the pet's input shape can consume clicks over another window, including fullscreen content. Use game mode to suspend normal pet interaction.

When only the reward button accepts input in game mode, hovering over the pet cannot reveal the chest timer. Disable game mode for hover timers. If the drag cursor stays an arrow, check the Disable Dragging setting and cursor theme. The host tries `grab`, `closed-hand` and `hand2`. For custom builds, check the pet cursor stylesheet patch.

## Sign-in and online features

CN offers recent accounts and phone numbers only after a successful SDK login. The suggestions depend on the official form anchors `anchor-account` and `anchor-phone`. If these change, the form remains usable without suggestions. GLOBAL does not inject this history.

Some panels wait for sign-in. If sign-in succeeds but subsequent requests lose the session, check that the build includes the WebKit cookie storage patch. Startup retries network failures up to three total attempts, with one- and two-second delays. Authentication errors such as `10002` or `10003` can require a fresh login. A login on another device can invalidate the old session.

### Login device list and sleeping session

The sign-in flow opens a device-limit window when the account reaches its concurrent device limit, and Settings can open the same list for the current account. The list is a separate `login-devices` window backed by a native in-memory snapshot; closing it clears the snapshot. Use it to sign this device in or to remove another device. Its error messages come from the official frontend.

If another device signs in, the active pet can enter a sleeping session. Click the activation button on the pet to reactivate this device. While sleeping, global keyboard and controller counting is paused, but mouse and pointer events still reach the button. Entering sleep also hides open Settings, About, OSS notice and login windows; the device list cannot be opened while the session is sleeping. If activation reports an error, check the network and retry from the pet; the frontend owns the activation request.

## Network diagnostics

| Region | API and Socket.IO host | Asset host | Pointer under `/app/json-host/` |
| --- | --- | --- | --- |
| CN | `api-mc-wuwatappo.kurogames-global.com` | `mc-wuwatappo.kurogames-global.com` | `latest_host.json` |
| GLOBAL | `api-wutheringwaves-wuwatappo.kurogames-global.com` | `wutheringwaves-wuwatappo.kurogames-global.com` | `latest-global_host.json` |

A native `complete` result means the requested TCP port 443 probes succeeded. Check WebView HTTP results separately. WebSocket access requires WSS, port 443, the exact regional API host and `/socket.io/`. Only local main, panel and login windows may use the bridge. For handshake errors check system time, certificates, DNS and proxy interception. Do not disable certificate checks or point the app at the other region.

Linux relies on frontend health checks and browser online/offline events. There is no Windows-style native network status event. The activity request times out after three seconds. Retry delays progress through 2, 4, 8, 15 and 30 seconds. Check `[NETWORK]` entries if the offline banner persists.

## Running instance and tray

```bash
runtime="${XDG_RUNTIME_DIR:-/tmp}"
suffix=""
[[ -n "${XDG_RUNTIME_DIR:-}" ]] || suffix="-$(id -u)"
fuser -v "$runtime/wuwa-tappo-linux$suffix.lock"
fuser -v "$runtime/wuwa-tappo-linux$suffix.instance.lock"
ldconfig -p | grep -E 'ayatana-appindicator|libappindicator3'
```

Never remove a lock file while an instance is running. The kernel releases the locks on exit. Check [runtime libraries](building.md#runtime-dependencies) and enable an AppIndicator or StatusNotifierItem extension on GNOME. Left-clicking the icon may do nothing. Use the tray menu or F9 to restore the pet. Without a working tray, closing the main window requests exit.

## Upgrades and resets

### No update appears

Open **Settings** and select **Check for Updates**. Compare your Linux version with the [latest stable release](https://github.com/observer130/wuwa-tappo-linux/releases/latest), including the revision after the hyphen. The CN and GLOBAL upstream versions can differ from the Linux version. A Windows maintenance notice does not indicate a Linux update.

Debug builds, source targets, root sessions and system deb installations do not self-update. An ineligible installation may report that it is up to date. Use your package manager for deb installations. For older tarballs without update support, follow the [manual upgrade steps](../README.md#manual-upgrade).

### Check or installation fails

- **Network or verification failure.** Check connectivity to `api.github.com` and `release-assets.githubusercontent.com`. Wait before retrying a rate-limited check. Missing signatures, edited release notes, a mismatched digest or a missing regional archive prevent installation. Never bypass verification.
- **Directory or disk error.** Run the following commands from the extracted folder. The installation, parent and package subdirectories must belong to your user and deny group and other write access. The parent must support creating folders and atomic directory exchange. Keep room for the download in temporary storage and for a second extracted copy beside the installation.

```bash
ls -ld . .. bin docs assets
ls -la
df -h . "${TMPDIR:-/tmp}"
```

Move unrelated files outside the installation. If package files are missing or replaced by links, use a fresh extraction. If the loader reports `GLIBC_2.39 not found`, use a newer distribution or [build locally](building.md).

### Recover after an interrupted update

If the new main window fails to report readiness within 30 seconds, the updater attempts to restore the old folder. If the app still fails to start, keep both copies until you have verified recovery.

1. Quit all instances, including any hidden in the tray. In the installation's parent directory run `ls -la` to find hidden `.wuwa-backup-*` and `.wuwa-update-*` folders.
2. Check the version and region of known, trusted copies. From each folder run `./bin/wuwatappo-linux --build-info` for CN or `./bin/wuwatappo-global-linux --build-info` for GLOBAL. An interrupted staging folder may be incomplete.
3. Move the failed installation aside, restore the known good folder to the original path and run `./run.sh`. Confirm the app starts and your profile is intact. Do not run the backup uninstaller or reset your profile to fix a failed upgrade.

### Reset personal data

A reset through Settings clears cached WebKit data and shortcuts on restart. Interrupted resets resume on launch and pause counter writes until recovery finishes. If recovery fails, check free space, directory ownership and the counter file. It contains the pre-reset archive.

For a fresh profile, quit first and confirm the `profile` path from [Logs](#logs). Back up that one directory by moving it to a new private location. Restarting creates a new profile. The backup contains sign-in data and counters. Keep it private. Uninstalling a menu entry leaves the profile intact.

## Report a problem

[Open an issue](https://github.com/observer130/wuwa-tappo-linux/issues) with the region, Linux release, distribution, desktop, `echo "$XDG_SESSION_TYPE"`, display scales, build source and reproduction steps. Include only short, reviewed log excerpts. Remove tokens, account IDs, callback URLs, cookies and private paths. Never attach your profile or an installer.
