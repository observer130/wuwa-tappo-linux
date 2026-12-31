# Wuwa Tappo for Linux

English | [简体中文](README.zh-CN.md)

Run Wuwa Tappo, the *Wuthering Waves* desktop pet, on Linux. This unofficial community port uses Rust, Tauri 2 and WebKitGTK to run the embedded official interface. It supports **X11 and XWayland on x86_64 Linux** without a Windows virtual machine or Wine.

[Download releases](https://github.com/observer130/wuwa-tappo-linux/releases) · [Build guide](docs/building.md) · [Troubleshooting](docs/troubleshooting.md)

## Install and run

First, install the [runtime dependencies](docs/building.md#runtime-dependencies), including WebKitGTK 4.1 and GTK 3. Then choose the archive that matches **your game account’s server**.

| Account | Release archive | App menu |
| --- | --- | --- |
| China (CN) | `wuwa-tappo-linux-cn-<version>-x86_64.tar.gz` | Wuwa Tappo CN Linux |
| International (GLOBAL) | `wuwa-tappo-linux-global-<version>-x86_64.tar.gz` | Wuwa Tappo GLOBAL Linux |

Extract the archive where you want to keep the app. Open a terminal in the extracted folder and run these commands in order as your regular user.

```bash
./install.sh
./run.sh
```

The installer adds an entry to your application menu and uses `sudo` if needed to add you to the `input` group. Membership grants read access to input devices, including keystrokes in other apps. After joining the group for the first time, sign out of Linux and back in so the new permissions apply however you launch the app. You can then start it from the application menu or run `./run.sh`.

*CN and GLOBAL cannot run at the same time. Quit the running app before switching regions.*

### Sign-in and languages

- **CN** — Open Settings and sign in with your Kuro account or game UID.
- **GLOBAL** — Choose browser sign-in in the app, then follow the browser prompt to open Wuwa Tappo. The app refreshes the `wuwa-buddy` handler before opening the browser. If the browser still doesn't open the app, run `./install.sh --register-callback` in the extracted folder, or check the [callback settings](docs/troubleshooting.md#the-browser-does-not-return-to-global).

If another device signs in, the pet can enter a sleeping session until you click **Activate** on it. Sign-in prompts and Settings can open the login device list to view or sign out devices; see [device handling](docs/troubleshooting.md#login-device-list-and-sleeping-session).

GLOBAL supports English, Traditional Chinese, Japanese, Korean, French, German, Spanish, Portuguese and Thai.

Before using browser sign-in or multiplayer on GLOBAL, read [what's been verified and the known limitations](docs/troubleshooting.md#global-verification).

### Desktop controls

| Default shortcut | Action |
| --- | --- |
| F7 | Toggle game mode to pause or resume interaction with the pet |
| F8 | Switch displays |
| F9 | Hide or show the pet, including bringing it back from the tray |

Right-click the pet or tray icon to open Settings or adjust the pet's size and opacity. When a tray is available, closing the main window only hides the pet. Choose **Exit** from the tray menu to quit. Without a tray, closing the main window quits the app.

### Upgrade and uninstall

#### In-app updates

**You can upgrade without uninstalling the old version.** The new version automatically reuses the sign-in state, settings and click counts stored in your user data directory for the same region.

1. Wait for the automatic update prompt while online, or open **Settings** and click **Check for Updates**.
2. Review the version and release notes, then confirm. The app downloads the latest stable GitHub release for your region, verifies its signature and SHA-256, extracts it and restarts in place. You can leave autostart enabled and skip rerunning `install.sh`.
3. Check your settings and click counts after restart. You can then delete the hidden `.wuwa-backup-*` folder beside the installation. See [update errors and recovery](docs/troubleshooting.md#upgrades-and-resets) if startup fails.

#### Uninstall

**To uninstall**, disable startup at login and quit the app. Run `./install.sh --uninstall` in the current installation folder, then delete the extracted folder.

The uninstaller removes the application menu entry, icon and any GLOBAL sign-in callback pointing to that folder. It keeps your personal data and leaves your `input` group membership unchanged.

## Build from source

Install the [build dependencies](docs/building.md#build-dependencies), then run these commands from the repository root. Set `region` to `cn` or `global`.

```bash
region=global
npm ci
npm run assets:sync -- --region "$region"
npm run build -- --region "$region"
./run.sh --region "$region"
```

The build verifies the pinned Windows installer and statically extracts and embeds its resources without running the installer. See the [architecture guide](docs/architecture.md) for details about the native bridge. Before reporting a problem, read the [issue reporting guide](docs/troubleshooting.md#report-a-problem).

## Privacy and license

Sign-in and online features use the official services. The port stores redacted logs only on your device and adds no telemetry. Never share your user data directory, sign-in callback URLs or tokens.

The project's original code is available under the [MIT license](LICENSE). Official names, artwork, audio, fonts and other assets belong to KURO GAMES, Irox Games and their respective owners. These assets remain subject to their own terms and fall outside the project's MIT license. Do not redistribute official assets commercially.

Official downloads · [CN](https://download-mc-wuwatappo.kurogames-global.com/download/) · [GLOBAL](https://download-wutheringwaves-wuwatappo.kurogames-global.com/download/en/)
