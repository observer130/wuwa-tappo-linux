# Building Wuwa Tappo for Linux

Use an x86_64 Linux host. The CN and GLOBAL builds share a Rust crate and Linux version. Each embeds its own frontend, icon, product identity and network configuration.

## Runtime dependencies

Use an X11 session or enable XWayland. Install GTK 3, WebKitGTK 4.1, libsoup 3, xkbcommon and an AppIndicator implementation. GLOBAL browser registration also uses `xdg-utils` and `desktop-file-utils`. The launcher needs Bash and `flock`.

```bash
# Ubuntu 24.04 / Debian 13
sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0 libsoup-3.0-0 libxkbcommon0 libayatana-appindicator3-1 xdg-utils desktop-file-utils

# Arch Linux
sudo pacman -S --needed webkit2gtk-4.1 gtk3 libsoup3 libxkbcommon libappindicator-gtk3 xdg-utils desktop-file-utils

# Fedora
sudo dnf install webkit2gtk4.1 gtk3 libsoup3 libxkbcommon libappindicator-gtk3 xdg-utils desktop-file-utils
```

Release builds made on Ubuntu 24.04 require glibc 2.39 or newer. On older distributions, build locally against the installed libraries. See [input permissions](troubleshooting.md#input-and-shortcuts) before running the installer.

## Updating an installation

For a regional release tarball, follow the [in-app update instructions](../README.md#in-app-updates). For a source build, update the checkout and repeat [the build steps](#build-one-region) for the same region. For an installed deb, install the rebuilt package through your package manager. The upstream lock commands below maintain the embedded Windows assets and do not upgrade an installed Linux app.

## Build dependencies

Use Node.js 20 or newer with npm, Rust 1.97.1 as pinned in `rust-toolchain.toml`, Cargo, Clippy, rustfmt, 7-Zip (`7zz` or `7z`), GNU tar and `sha256sum`. Check the installed Node and Rust versions even when using distribution packages.

```bash
# Ubuntu 24.04 / Debian 13
sudo apt install build-essential pkg-config libssl-dev nodejs npm 7zip patchelf \
  libwebkit2gtk-4.1-dev libgtk-3-dev libxkbcommon-dev libayatana-appindicator3-dev librsvg2-dev

# Arch Linux
sudo pacman -S --needed base-devel nodejs npm 7zip patchelf webkit2gtk-4.1 gtk3 libxkbcommon libappindicator-gtk3

# Fedora
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config openssl-devel nodejs npm 7zip patchelf \
  webkit2gtk4.1-devel gtk3-devel libxkbcommon-devel libappindicator-gtk3-devel librsvg2-devel
```

With rustup, run `rustup component add clippy rustfmt` in the checkout. Run all commands below from the repository root.

## Build one region

```bash
npm ci
region=cn                         # or global
npm run assets:sync -- --region "$region"
npm run contract:check -- --region "$region"
npm run build -- --region "$region"
./run.sh --region "$region"
```

`assets:sync` verifies the installer size and SHA-256 against the selected lock. It statically extracts the embedded PE resources without executing Windows software. `build` generates icons, checks the contract, applies the Linux patches and invokes Tauri with a locked Cargo dependency graph. Use `npm run dev -- --region "$region"` for development.

| File or directory | CN | GLOBAL |
| --- | --- | --- |
| Source lock | `upstream-cn.json` | `upstream-global.json` |
| Raw frontend | `frontend/` | `.work/global/frontend/` |
| Download and extraction work | `.work/` | `.work/global/` |
| Contract | `tests/contracts.json` | `tests/contracts-global.json` |
| Embedded tree | `build/frontend/` | `build/global/frontend/` |
| Cargo target | `src-tauri/target/` | `src-tauri/target/global/` |
| Tauri release executable | `wuwatappo-linux` | `wuwatappo-global-linux` |

Look in the target's `release/` for the executable and `release/bundle/deb/` for the deb. Run the executable with `--build-info` to inspect the embedded identity offline. The deb installs a system handler for GLOBAL browser callbacks. Neither deb changes input group membership. For the GLOBAL release built from source, `./install.sh --region global --register-callback` registers this checkout's executable for the desktop user.

### Local installers and upstream changes

Use these commands with already downloaded, pinned installers. Each region can be prepared independently.

```bash
npm run assets:sync -- --region cn --installer /path/to/cn-setup.exe
npm run assets:sync -- --region global --installer /path/to/global-setup.exe
npm run contract:check:all
```

Start at the official [CN download page](https://download-mc-wuwatappo.kurogames-global.com/download/) or [GLOBAL download page](https://download-wutheringwaves-wuwatappo.kurogames-global.com/download/en/). The page configuration and download script lead to a regional activity configuration, resource pointer and manifest. Use `platforms.windows-x86_64`. The two versions can change independently.

| Source | CN | GLOBAL |
| --- | --- | --- |
| Activity configuration | [CN API](https://api-mc-wuwatappo.kurogames-global.com/api/common/activity-config) | [GLOBAL API](https://api-wutheringwaves-wuwatappo.kurogames-global.com/api/common/activity-config) |
| Asset origin | `https://mc-wuwatappo.kurogames-global.com` | `https://wutheringwaves-wuwatappo.kurogames-global.com` |
| Version pointer | [latest_host.json](https://mc-wuwatappo.kurogames-global.com/app/json-host/latest_host.json) | [latest-global_host.json](https://wutheringwaves-wuwatappo.kurogames-global.com/app/json-host/latest-global_host.json) |
| Manifest under `/app/version-json/` | `latest.json` | `latest-global.json` |

For a deliberate upstream update, first run `npm run upstream:check -- --region global`. Review the activity configuration, asset origin, version pointer and manifest for that region. Then run `npm run upstream:update -- --region global`. Substitute `cn` for a CN update. Discovery rejects redirects and foreign sources. It records the Tauri signature field without independently verifying the signature. A changed size or digest at the same version stops the update. An unchanged installer may acquire refreshed metadata.

Extraction checks static references, entry region and counter environment before switching the frontend and extraction report. A failed update rolls back that region. If rollback fails, retain the backup named in the error. For a manual inspection, use a separate working directory after verifying the installer.

```bash
node scripts/extract-assets.mjs --installer /path/to/verified-setup.exe \
  --sevenzip "$(command -v 7z)" --output .work/inspection/frontend
```

### Review contract changes

`contract:check` runs offline. A missing tree, invalid snapshot or unexplained difference fails the check. Review the source version, asset fingerprint, boot contract, aliases, commands, events, schemas, evidence and dynamic calls. Check the actual call sites before changing native permissions. Installer-only imports do not imply desktop permissions.

Check the GLOBAL installer dialog imports separately from the desktop entry. Only the local GLOBAL main window needs deep-link access. Compare the environment constants in `load_key_press_count`, `save_key_press_count`, `load_cumulative_click_count`, `save_cumulative_click_count`, `load_reset_click_archive` and `reset_local_data` against the [build identity](architecture.md#build-identity). Preserve account keys when comparing schemas and verify manually documented payloads against their callers.

Check the Socket.IO defaults and caller overrides for `wsUrl` and `socketPath`. Verify the transport, Engine.IO version and handshake before changing an endpoint. Test rejection of cross-region hosts, lookalikes, insecure schemes, credentials, unexpected ports, fragments and path aliases at the native bridge boundary. Run the [live tests](#prepare-and-test-with-cargo) to check reconnects.

After reviewing the upstream changes, run `npm run inventory -- --region "$region"` to regenerate just that snapshot. Review the diff for private data, update implementation and tests, then rerun the checks. The asset digest hashes regular files in UTF-16 path order using relative POSIX paths, a NUL separator, the file's hex SHA-256 and a newline per record. Symlinks are excluded from the source fingerprint and rejected in staging.

### Prepare and test with Cargo

`prepare:frontend` runs the same frontend checks as a build. It validates the official Socket.IO transport, diagnostic origins, session storage, login readiness, title, About view, chest timers, cursor, CSS filter margins and restart paths. CN adjusts domestic SDK URLs and the page language. GLOBAL keeps the official locale selector and uses a private callback inbox. A missing or ambiguous patch anchor requires reviewing the upstream change.

```bash
npm run prepare:frontend -- --region cn
npm run prepare:frontend -- --region global
npm test
cargo fmt --check --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml
(
  export WUWA_REGION=global CARGO_TARGET_DIR="$PWD/src-tauri/target/global"
  cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml
  cargo test --locked --manifest-path src-tauri/Cargo.toml
)
```

The default is CN. Direct Cargo builds use the crate filename in both targets. Use `npm run build` for a correctly named distribution. In an X11 session, `cargo run --locked --manifest-path src-tauri/Cargo.toml --example identity_probe` uses a temporary home to check paths and autostart. Use the same region and target environment as the tests.

The following opt-in tests connect to the selected official API and asset hosts on port 443 and open two Engine.IO 3 connections. They send no login packet or room command.

```bash
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib live_regional_ -- --ignored
WUWA_REGION=global CARGO_TARGET_DIR="$PWD/src-tauri/target/global" \
  cargo test --locked --manifest-path src-tauri/Cargo.toml --lib live_regional_ -- --ignored
```

Without official assets, `npm run scaffold` supplies placeholder CN resources for local compilation. Some frontend checks require real assets. A scaffold cannot be used for release.

### Optional dependency mirrors

Cargo uses crates.io by default. If needed, put this local override in the ignored `src-tauri/.cargo/config.toml`.

```toml
[source.crates-io]
replace-with = "rsproxy-sparse"

[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"

[net]
retry = 5
```

For npm, set `npm_config_registry=https://registry.npmmirror.com` or use `npm ci --cache /tmp/npm-cache`.

## Package and verify

For a single-region build, run `npm run package -- --region "$region"`. This writes a tarball and checksum directly under `dist/` and replaces files of the same name. Both the archive and its top-level directory include the lowercase region. Download scripts should match the exact region and Linux version.

```bash
version=$(node -p "require('./package.json').version")
cn="wuwa-tappo-linux-cn-$version-x86_64.tar.gz"
global="wuwa-tappo-linux-global-$version-x86_64.tar.gz"
# Run the check for the archive you built.
(cd dist && sha256sum -c "$cn.sha256")
(cd dist && sha256sum -c "$global.sha256")
```

### Prepare a paired release

Start with both verified frontend trees and a clean build environment. Unset `WUWA_REGION`, `CARGO_TARGET_DIR` and `TAURI_CONFIG`. Run `npm run release:prepare`. It checks both contracts, runs Node tests and rustfmt, then builds, lints and tests each region. It finishes with `npm run package -- --both`. The packaging command alone reuses the existing release binaries.

The packager compares the Linux version in both npm files, both Cargo files and Tauri configuration. It checks each compiled identity against the lock, snapshot, staged frontend and icons. It verifies each checksum before exposing a new `dist/v<version>-<suffix>/` directory. A failed second package cannot combine a new archive with an older one. Keep checksums local.

Set `pair` to the printed directory and use the filenames above. Extract into a clean location before launching.

```bash
(cd "$pair" && sha256sum -c "$cn.sha256" "$global.sha256")
stage=$(mktemp -d)
tar -xzf "$pair/$cn" -C "$stage"
tar -xzf "$pair/$global" -C "$stage"
"$stage/${cn%.tar.gz}/bin/wuwatappo-linux" --build-info
"$stage/${global%.tar.gz}/bin/wuwatappo-global-linux" --build-info
```

Check each extracted folder for its own binary, lock, scripts, icon, license, both READMEs and English guides. In an isolated desktop profile, run each `./run.sh` in turn. Check the title, tray, restart, close without a tray, mutual exclusion, language and callback registration. Verify the [service limitations](troubleshooting.md#global-verification) against the claims in the release notes.

### Desktop regression checks

- Test GLOBAL callbacks on cold start, with a hidden main window and during listener registration. Check cancellation, stale state, duplicate delivery, restart and malformed input. Verify log redaction without recording callback contents.
- Open the login device list from the sign-in limit flow and Settings. Check that only the `login-devices` window can read or close its snapshot, that a refresh updates an already-open window through `login-devices-changed`, and that closing it clears the snapshot.
- Enter a sleeping device session if test accounts allow it. Verify that pointer and mouse input still activate the pet while key and controller counting is paused, that entering sleep hides open settings, About, OSS notice and login windows, that the device list refuses to open while sleeping, and that the state resets after activation.
- Confirm that GLOBAL browser login refreshes the user callback entry without replacing another application's handler. Check that the settings page updates the latest version from `cat-latest-app-version` and `get_latest_app_version`.
- Check [language selection](architecture.md#global-language-selection) across restarts, reused windows and tray submenus. Check long translations and font coverage.
- Verify that an existing CN profile retains shortcuts and per-account counters after an upgrade. Use an isolated copy for write tests.
- Check positioning and XShape click-through at fractional scales and across displays. Test F7, F8 and F9 without focus, then verify keyboard, mouse and controller counts.
- Test sign-in, session renewal, room creation, joining and reconnection separately from transport checks. Record only redacted results.

### Publish

Keep the Linux version synchronized in one release commit. The upstream versions may differ. Prepare `dist/RELEASE_NOTES-v<version>.md` with Chinese and English sections, the two upstream versions, exact download names, and region labels only on CN- or GLOBAL-specific items (unlabelled items apply to both). Stop if either package fails validation. After review and the release merges, use one annotated tag on the main release commit. Only the two tarballs go to GitHub.

Sign the final release notes after verifying the pair, before tagging or publishing. Run the command from the checkout containing the matching Linux version. The signer verifies both local checksums, then appends two hidden Ed25519 signatures to the notes. Each binds the exact filename, byte length, SHA-256 and normalized bilingual notes. Do not change the notes, tag or archives afterwards. To correct notes before publication, remove both signature comments, review and sign again.

```bash
node scripts/sign-update.mjs sign "$pair"
```

The signing host needs the matching owner-only PKCS#8 key at `$XDG_CONFIG_HOME/wuwa-tappo-linux/release-ed25519.pem` (default `~/.config/wuwa-tappo-linux/release-ed25519.pem`). Keep an encrypted offline backup. Builds embed only the raw Base64 public key from `src-tauri/update.pub`. The `generate` subcommand is for initial provisioning only and refuses to overwrite existing keys. A replacement key cannot authorize updates on installations that trust the old key. Stop publication if verification or signing fails.

```bash
gh release create "v$version" "$pair/$cn" "$pair/$global" --verify-tag \
  --title "v$version" --notes-file "dist/RELEASE_NOTES-v$version.md"
```

Use `--prerelease` when appropriate. The local preparation command never tags, pushes or uploads files.
