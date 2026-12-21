import test from 'node:test';
import assert from 'node:assert/strict';
import { readdir, readFile } from 'node:fs/promises';

const root = new URL('../', import.meta.url);
const contract = JSON.parse(await readFile(new URL('tests/contracts.json', root), 'utf8'));

// Command registration, uniqueness, and the Linux bridge allowlist are covered
// by the Rust contract tests in src-tauri/src/ipc.rs, which read the committed
// tests/contracts.json. The checks below keep that wiring verifiable and focus
// the remaining assertions on native behavior.

test('the Rust IPC contract test reads the committed contract', async () => {
  const ipc = await readFile(new URL('src-tauri/src/ipc.rs', root), 'utf8');
  assert.match(ipc, /include_str!\("\.\.\/\.\.\/tests\/contracts\.json"\)/);
  assert.match(ipc, /fn registry_matches_official_runtime_contract\(\)/);
  assert.match(ipc, /"application-runtime"/);
  assert.match(ipc, /LINUX_BRIDGE_COMMANDS/);
});

test('taskbar skip and maintenance exit stay native without macOS-specific handling', async () => {
  const windows = await readFile(new URL('src-tauri/src/windows.rs', root), 'utf8');
  assert.match(windows, /set_skip_taskbar\(skip\)/);
  assert.match(windows, /pub\(crate\) fn exit_maintenance_app\([\s\S]*?crate::lifecycle::request_exit\(app\)/);
  assert.doesNotMatch(windows, /\[cfg\(target_os = "macos"\)\]/);
});

test('every safe-area field in the contract is present in the native response', async () => {
  const windows = await readFile(new URL('src-tauri/src/windows.rs', root), 'utf8');
  const entry = contract.commands.find(item => item.name === 'get_main_desktop_safe_area');
  const response = windows.match(/#\[derive\(Serialize\)\]\s*#\[serde\(rename_all = "camelCase"\)\]\s*struct DesktopSafeArea \{([\s\S]*?)\n\}/);
  assert.ok(response, 'DesktopSafeArea response struct is missing');
  for (const field of Object.keys(entry.response.properties)) {
    const rustField = field.replace(/[A-Z]/g, letter => `_${letter.toLowerCase()}`);
    assert.match(response[1], new RegExp(`\\b${rustField}\\s*:`), `${field} is missing from the native safe-area response`);
  }
});

test('injected runtime scripts are Linux builds with platform-neutral file names', async () => {
  const windows = await readFile(new URL('src-tauri/src/windows.rs', root), 'utf8');
  assert.match(windows, /scripts\/websocket\.js/);
  assert.match(windows, /scripts\/platform\.js/);
  const platform = await readFile(new URL('scripts/platform.js', root), 'utf8');
  assert.match(platform, /wuwa-input-status/);
  assert.doesNotMatch(platform, /mac-input-status/);
  const sources = await readdir(new URL('src-tauri/src/', root));
  assert.deepEqual(sources.filter(name => name.endsWith('.mac.rs')), []);
});
