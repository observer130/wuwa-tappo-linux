import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { inventoryAssets } from '../scripts/inventory-contract.mjs';

const contract = JSON.parse(fs.readFileSync(new URL('./contracts.json', import.meta.url), 'utf8'));
const runtimeCommands = contract.commands.filter(item => item.kind === 'application' && item.scopes.includes('application-runtime'));

test('CN runtime and Windows installer have separate exhaustive inventories', () => {
  assert.equal(runtimeCommands.length, 68);
  assert.equal(contract.commands.filter(item => item.kind === 'application' && item.scopes.includes('windows-installer')).length, 9);
  assert.equal(contract.commands.filter(item => item.kind === 'plugin').length, 116);
  assert.equal(contract.events.length, 73);
  assert.equal(contract.sourceApplication.region, 'CN');
  assert.equal(contract.sourceApplication.entryModule, 'index-BgjmWemv.js');
  const lock = JSON.parse(fs.readFileSync(new URL('../upstream-cn.json', import.meta.url), 'utf8'));
  assert.equal(contract.sourceApplication.version, lock.version);
  assert.match(contract.sourceApplication.assetSha256, /^[0-9a-f]{64}$/);
  assert.ok(!Object.hasOwn(contract.runtimeConstants, 'authCallbackScheme'));
  assert.ok(!contract.commands.some(item => item.name === 'plugin:deep-link|get_current'));
  assert.ok(!contract.events.some(item => item.name === 'deep-link://new-url'));
  assert.equal(new Set(contract.commands.map(item => item.name)).size, contract.commands.length);
  for (const item of runtimeCommands) {
    assert.ok(item.response, `${item.name} requires a consumer response contract`);
    assert.ok(item.callSites.length > 0);
    assert.deepEqual(item.scopes, ['application-runtime']);
  }
  assert.ok(contract.commands.find(item => item.name === 'start_silent_nsis_install').scopes.every(scope => scope === 'windows-installer'));
});

test('commands reached through a wrapped invoke alias are still inventoried', () => {
  const exit = contract.commands.find(item => item.name === 'exit_maintenance_app');
  assert.ok(exit, 'exit_maintenance_app is missing from the CN inventory');
  assert.ok(exit.callSites.some(site => site.wrapped === true && site.role === 'invoke'));
  assert.ok(exit.callSites.some(site => /^[$\w]+\([$\w]+\)\("exit_maintenance_app"\)$/.test(site.source)));
});

test('safe area response schema documents every field the native side returns', () => {
  const entry = contract.commands.find(item => item.name === 'get_main_desktop_safe_area');
  for (const field of ['insets', 'autoHideEdge', 'foregroundFullscreen', 'foregroundApplicationFullscreen']) {
    assert.ok(Object.hasOwn(entry.response.properties, field), `${field} is missing from the response contract`);
  }
});

test('all command and event evidence preserves JavaScript and UTF-8 byte ranges', () => {
  for (const entry of [...contract.commands, ...contract.events]) for (const site of entry.callSites) {
    assert.equal(site.charRange[1] - site.charRange[0], site.source.length, `${entry.name}: char range`);
    assert.equal(site.byteRange[1] - site.byteRange[0], Buffer.byteLength(site.source), `${entry.name}: byte range`);
    assert.ok(site.file.endsWith('.js'));
    assert.ok(site.context.includes(site.source));
  }
  assert.ok(contract.commands.find(item => item.name === 'get_boot_diagnostics').callSites.some(site => site.callee === 'Tt'));
  assert.ok(contract.commands.find(item => item.name === 'open_panel_window').callSites.some(site => site.callee === 'u'));
});

test('remaining dynamic invoke sites are framework plugin factories rather than missing application commands', () => {
  const dynamicInvocations = contract.dynamicCalls.filter(site => site.role === 'invoke');
  assert.equal(dynamicInvocations.length, 5);
  for (const site of dynamicInvocations) {
    assert.equal(site.category, 'framework-plugin-factory');
    assert.match(site.source, /plugin:\$\{/);
  }
});

test('application shortcuts are matched in the native layer', () => {
  for (const name of ['get_app_shortcuts', 'set_app_shortcuts', 'set_shortcut_capture']) {
    const command = contract.commands.find(item => item.name === name);
    assert.equal(command.kind, 'application', `${name} is not an application command`);
    assert.deepEqual(command.scopes, ['application-runtime']);
    assert.ok(command.callSites.length > 0, `${name} has no call site`);
  }
  for (const name of ['app-shortcut', 'app-shortcuts-changed', 'tray-toggle-game-mode']) {
    const event = contract.events.find(item => item.name === name);
    assert.deepEqual(event.operations, ['listen'], `${name} is no longer a native event`);
  }
  assert.ok(!contract.commands.some(item => item.name.startsWith('plugin:dialog|')));
});

test('keyboard and mouse payloads cannot accidentally share a count stream', () => {
  const find = name => contract.events.find(item => item.name === name);
  assert.equal(find('key-press').payload.type, 'string');
  assert.equal(find('key-release').payload.type, 'string');
  assert.equal(find('mouse-move').payload.properties.x.type, 'number');
  assert.equal(find('mouse-move').payload.properties.y.type, 'number');
  assert.deepEqual(find('mouse-button').payload.properties.button.enum, ['left', 'right', 'middle']);
  assert.deepEqual(find('mouse-button').payload.properties.action.enum, ['press', 'release']);
  assert.equal(find('mouse-button').payload.properties.memberId.type, 'number');
  assert.match(find('mouse-button').notes, /Do not also emit key-press/);
  assert.ok(find('mouse-button').callSites[0].payloadReads.includes('memberId'));
  assert.equal(find('gamepad-button-press').payload.type, 'undefined');
  assert.match(find('gamepad-button-press').notes, /never release/);
});

test('storage retains account/environment identity and intentional zero counts', () => {
  const find = name => contract.commands.find(item => item.name === name);
  assert.equal(contract.runtimeConstants.clickCacheEnvironment, 'cn-cn-prod');
  assert.equal(find('load_key_press_count').response.maximum, Number.MAX_SAFE_INTEGER);
  assert.equal(find('save_key_press_count').request.properties.count.minimum, 0);
  assert.deepEqual(Object.keys(find('load_cumulative_click_count').response.properties).sort(), ['count', 'cuid', 'environment']);
  assert.equal(find('save_cumulative_click_count').request.properties.environment.value, 'cn-cn-prod');
});

test('settings and monitor events preserve their object payload envelopes', () => {
  const find = name => contract.events.find(item => item.name === name).payload;
  assert.equal(find('cat-settings-passthrough').properties.enabled.type, 'boolean');
  assert.equal(find('cat-settings-pet-scale-drag').properties.active.type, 'boolean');
  assert.equal(find('cat-settings-opacity').properties.opacityPercent.type, 'number');
  assert.equal(find('cat-settings-pet-scale').properties.petScale.type, 'number');
  assert.equal(find('cat-settings-random-emote-probability').properties.percent.type, 'number');
  assert.equal(find('cat-main-monitor-switch-layout-request').properties.targetWidth.type, 'number');
  assert.equal(contract.bootContract.routes.toast, '/toast');
});

test('hit region and random outfit contracts expose typed fields', () => {
  const request = contract.commands.find(item => item.name === 'set_main_hit_region').request.properties.payload.properties;
  assert.equal(request.chestOnlyInput.type, 'boolean');
  const randomOutfit = contract.events.find(item => item.name === 'cat-settings-random-outfit').payload;
  assert.equal(randomOutfit.type, 'object');
  assert.equal(randomOutfit.properties.randomCharacter.type, 'boolean');
  assert.equal(randomOutfit.properties.randomAccessory.type, 'boolean');
});

test('login device, sleeping and latest-version contracts stay typed', () => {
  assert.equal(contract.bootContract.routes.loginDevices, '/login-devices');
  const command = name => contract.commands.find(item => item.name === name);
  assert.deepEqual(Object.keys(command('get_login_device').response.properties).sort(), ['device_id', 'device_name', 'platform']);
  assert.equal(command('get_login_device').response.properties.platform.type, 'string');
  assert.equal(command('get_login_devices_snapshot').response.anyOf[1].type, 'object');
  assert.equal(command('open_login_devices_window').request.properties.payload.type, 'object');
  assert.equal(command('set_main_pet_sleeping').request.properties.sleeping.type, 'boolean');
  assert.equal(command('should_close_panel_on_toggle').response.type, 'boolean');
  assert.deepEqual(command('set_latest_app_version').request.properties.version.anyOf.map(item => item.type), ['null', 'string']);
  assert.deepEqual(command('get_latest_app_version').response.anyOf.map(item => item.type), ['null', 'string']);
  assert.equal(contract.events.find(item => item.name === 'cat-latest-app-version').payload.anyOf[1].type, 'string');
  assert.equal(contract.events.find(item => item.name === 'login-devices-changed').payload.type, 'undefined');
});

test('AST inventory resolves short imports and dynamic destructuring without following shadowed names', () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'wuwa-contract-test-'));
  try {
    fs.writeFileSync(path.join(directory, 'core.js'), `
      function invoke(command, args) { return window.__TAURI_INTERNALS__.invoke(command, args); }
      function listen(name, handler) { return invoke('plugin:event|listen', { event: name, handler }); }
      const INPUT_EVENT = 'mouse-move';
      export { invoke as aX, listen as b9, INPUT_EVENT as M };
    `);
    const application = `
      import { aX as k, b9 as l, M as eventName } from './core.js';
      const APP_REGION = 'CN';
      const APP_DISPLAY_NAME = 'Wuwa Tappo';
      function normalizeClickCacheEnvironmentPart(value, fallback) {
        return String(value).trim().toLowerCase().replace(/[^a-z0-9_-]+/g, '-') || fallback;
      }
      const CLICK_CACHE_ENVIRONMENT = \`\${APP_REGION.toLowerCase()}-\${normalizeClickCacheEnvironmentPart('cn-prod', 'unknown')}\`;
      const DEFAULT_DESKTOP_CAT_SETTINGS = { position: 'bottomRight' };
      const router = createRouter({ routes: [
        { path: '/', name: 'main', component: () => import('./core.js') },
        { path: '/installer', name: 'installer', component: () => import('./installer-renamed.js') }
      ] });
      const note = '中文';
      k('load_key_press_count', { environment: CLICK_CACHE_ENVIRONMENT });
      l(eventName, event => { console.log(event.payload.x, event.payload.memberId); });
      function unrelated(k) { k('not_a_native_command'); }
      async function lazilyImported() {
        const { invoke: short } = await import('./core.js');
        await short('get_boot_diagnostics');
      }
    `;
    fs.writeFileSync(path.join(directory, 'app.js'), application);
    fs.writeFileSync(path.join(directory, 'installer-renamed.js'), `
      import { aX as native } from './core.js';
      native('start_silent_nsis_install', { payload: {} });
    `);
    const inventory = inventoryAssets(directory);
    assert.equal(inventory.sourceApplication.region, 'CN');
    assert.equal(inventory.sourceApplication.entryModule, 'app.js');
    assert.equal(inventory.runtimeConstants.clickCacheEnvironment, 'cn-cn-prod');
    assert.deepEqual(inventory.commands.find(item => item.name === 'start_silent_nsis_install').scopes, ['windows-installer']);
    assert.ok(inventory.commands.some(item => item.name === 'load_key_press_count'));
    assert.ok(inventory.commands.some(item => item.name === 'get_boot_diagnostics'));
    assert.ok(!inventory.commands.some(item => item.name === 'not_a_native_command'));
    const event = inventory.events.find(item => item.name === 'mouse-move');
    assert.deepEqual(event.callSites[0].payloadReads, ['', 'memberId', 'x']);
    const site = inventory.commands.find(item => item.name === 'load_key_press_count').callSites[0];
    assert.equal(application.slice(...site.charRange), site.source);
    assert.equal(Buffer.from(application).subarray(...site.byteRange).toString(), site.source);
    assert.notEqual(site.byteRange[0], site.charRange[0]);
    const globalApplication = application.replace("APP_REGION = 'CN'", "APP_REGION = 'GLOBAL'").replace("'cn-prod'", "'global-prod'");
    fs.writeFileSync(path.join(directory, 'app.js'), globalApplication);
    assert.throws(() => inventoryAssets(directory), /入口区域/);
    const globalInventory = inventoryAssets(directory, 'global');
    assert.equal(globalInventory.runtimeConstants.clickCacheEnvironment, 'global-global-prod');
    assert.equal(globalInventory.commands.find(item => item.name === 'load_key_press_count').request.properties.environment.value, 'global-global-prod');
    assert.equal(inventory.commands.find(item => item.name === 'load_key_press_count').request.properties.environment.value, 'cn-cn-prod');
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test('GLOBAL application, installer, deep-link and dialog scopes match the reviewed call sites', () => {
  const global = JSON.parse(fs.readFileSync(new URL('./contracts-global.json', import.meta.url)));
  const lock = JSON.parse(fs.readFileSync(new URL('../upstream-global.json', import.meta.url)));
  assert.equal(global.sourceApplication.region, 'GLOBAL');
  assert.equal(global.sourceApplication.version, lock.version);
  assert.equal(global.sourceApplication.entryModule, 'index-BGymtiA_.js');
  assert.equal(global.sourceApplication.assetSha256, '9608eba2e9eaa8058b5961e56a878b51e87fbb773bece52be8a77c6a47fb9a19');
  assert.equal(global.runtimeConstants.clickCacheEnvironment, 'global-global-prod');
  assert.equal(global.runtimeConstants.authCallbackScheme, 'wuwa-buddy');
  const runtime = global.commands.filter(item => item.kind === 'application' && item.scopes.includes('application-runtime'));
  assert.deepEqual(runtime.map(item => item.name), runtimeCommands.map(item => item.name));
  assert.equal(runtime.filter(item => item.request?.properties.environment?.value === 'global-global-prod').length, 6);
  assert.equal(global.commands.filter(item => item.kind === 'application' && item.scopes.includes('windows-installer')).length, 11);
  assert.equal(global.commands.filter(item => item.kind === 'plugin').length, 120);
  assert.equal(global.events.length, 74);
  assert.equal(global.dynamicCalls.length, 19);
  const command = name => global.commands.find(item => item.name === name);
  for (const name of ['get_preferred_system_ui_languages', 'get_installed_app_locale',
    'plugin:dialog|open', 'plugin:dialog|save', 'plugin:dialog|message']) {
    assert.deepEqual(command(name).scopes, ['windows-installer']);
  }
  assert.deepEqual(command('plugin:deep-link|get_current').scopes, ['application-runtime']);
  assert.deepEqual(global.events.find(item => item.name === 'deep-link://new-url').payload,
    { type: 'array', items: { type: 'string' } });
  for (const entry of [...global.commands, ...global.events]) for (const site of entry.callSites) {
    assert.equal(site.charRange[1] - site.charRange[0], site.source.length);
    assert.equal(site.byteRange[1] - site.byteRange[0], Buffer.byteLength(site.source));
    assert.ok(site.context.includes(site.source));
  }
});
