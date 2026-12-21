import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { assetSha256, inventoryAssets } from '../scripts/inventory-contract.mjs';
import { verifyContract } from '../scripts/verify-contract.mjs';

const verifyScript = fileURLToPath(new URL('../scripts/verify-contract.mjs', import.meta.url));
const FIXTURE_FILES = {
  'core.js': `
    function invoke(command, args) { return window.__TAURI_INTERNALS__.invoke(command, args); }
    function listen(name, handler) { return invoke('plugin:event|listen', { event: name, handler }); }
    const INPUT_EVENT = 'mouse-move';
    export { invoke as aX, listen as b9, INPUT_EVENT as M };
  `,
  'app.js': `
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
      { path: '/installer', name: 'installer', component: () => import('./installer.js') }
    ] });
    k('load_key_press_count', { environment: CLICK_CACHE_ENVIRONMENT });
    l(eventName, event => { console.log(event.payload.x, event.payload.memberId); });
  `,
  'installer.js': `
    import { aX as native } from './core.js';
    native('start_silent_nsis_install', { payload: {} });
  `,
};

function createAssetsDirectory(t, entries = Object.entries(FIXTURE_FILES)) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'wuwa-contract-verify-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const assetDirectory = path.join(root, 'assets');
  fs.mkdirSync(assetDirectory);
  for (const [relative, contents] of entries) {
    const file = path.join(assetDirectory, ...relative.split('/'));
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, contents);
  }
  return { root, assetDirectory, snapshotPath: path.join(root, 'contracts.json') };
}

function writeSnapshot(snapshotPath, inventory) {
  fs.writeFileSync(snapshotPath, JSON.stringify(inventory, null, 2) + '\n');
}

function createWorkspace(t) {
  const workspace = createAssetsDirectory(t);
  writeSnapshot(workspace.snapshotPath, inventoryAssets(workspace.assetDirectory));
  return workspace;
}

function mutateSnapshot(snapshotPath, mutate) {
  const snapshot = JSON.parse(fs.readFileSync(snapshotPath, 'utf8'));
  mutate(snapshot);
  writeSnapshot(snapshotPath, snapshot);
}

function runVerifyCli(assetDirectory, snapshotPath) {
  return spawnSync(process.execPath, [verifyScript, assetDirectory, snapshotPath], { encoding: 'utf8' });
}

test('contract verification passes for a matching snapshot and reports version, counts, and fingerprint', t => {
  const { assetDirectory, snapshotPath } = createWorkspace(t);
  const inventory = inventoryAssets(assetDirectory);
  assert.equal(inventory.sourceApplication.region, 'CN');
  assert.deepEqual(inventory.commands.find(item => item.name === 'load_key_press_count').scopes, ['application-runtime']);
  assert.deepEqual(inventory.commands.find(item => item.name === 'start_silent_nsis_install').scopes, ['windows-installer']);
  assert.deepEqual(inventory.events.find(item => item.name === 'mouse-move').operations, ['listen']);

  const result = verifyContract({ assetDirectory, snapshotPath });
  assert.equal(result.ok, true);
  assert.deepEqual(result.differences, []);
  assert.equal(result.report, '');
  assert.equal(result.summary.version, inventory.sourceApplication.version);
  assert.equal(result.summary.region, 'CN');
  assert.equal(result.summary.runtimeCommands, 1);
  assert.equal(result.summary.installerCommands, 1);
  assert.equal(result.summary.pluginCommands, 1);
  assert.equal(result.summary.events, 1);
  assert.equal(result.summary.assetSha256, inventory.sourceApplication.assetSha256);
  assert.match(result.summary.assetSha256, /^[0-9a-f]{64}$/);

  const cli = runVerifyCli(assetDirectory, snapshotPath);
  assert.equal(cli.status, 0, cli.stderr);
  assert.match(cli.stdout, /契约检查通过/);
  assert.match(cli.stdout, new RegExp(`版本 ${inventory.sourceApplication.version.replaceAll('.', '\\.')}`));
  assert.match(cli.stdout, /运行时应用命令 1/);
  assert.match(cli.stdout, /安装器命令 1/);
  assert.match(cli.stdout, /事件 1/);
  assert.ok(cli.stdout.includes(inventory.sourceApplication.assetSha256));
});

test('contract verification reports command request/response and event payload schema drift', t => {
  const { assetDirectory, snapshotPath } = createWorkspace(t);
  const original = fs.readFileSync(snapshotPath, 'utf8');
  function assertSchemaDrift(mutate, expectedPath, expectedKind) {
    fs.writeFileSync(snapshotPath, original);
    mutateSnapshot(snapshotPath, mutate);
    const result = verifyContract({ assetDirectory, snapshotPath });
    assert.equal(result.ok, false);
    const difference = result.differences.find(item => item.category === 'schema' && item.path === expectedPath);
    assert.ok(difference, `missing schema difference for ${expectedPath}: ${result.report}`);
    assert.equal(difference.kind, expectedKind);
    assert.match(result.report, /\[schema\]/);
  }

  assertSchemaDrift(snapshot => {
    const command = snapshot.commands.find(item => item.name === 'load_key_press_count');
    command.request.properties.environment.type = 'number';
  }, 'commands.load_key_press_count.request.properties.environment.type', 'changed');

  assertSchemaDrift(snapshot => {
    const command = snapshot.commands.find(item => item.name === 'load_key_press_count');
    delete command.request.properties.environment;
  }, 'commands.load_key_press_count.request.properties.environment', 'added');

  assertSchemaDrift(snapshot => {
    const command = snapshot.commands.find(item => item.name === 'load_key_press_count');
    delete command.response.maximum;
  }, 'commands.load_key_press_count.response.maximum', 'added');

  assertSchemaDrift(snapshot => {
    const command = snapshot.commands.find(item => item.name === 'load_key_press_count');
    command.response.type = 'string';
  }, 'commands.load_key_press_count.response.type', 'changed');

  assertSchemaDrift(snapshot => {
    const event = snapshot.events.find(item => item.name === 'mouse-move');
    event.payload.properties.x.type = 'string';
  }, 'events.mouse-move.payload.properties.x.type', 'changed');

  assertSchemaDrift(snapshot => {
    const event = snapshot.events.find(item => item.name === 'mouse-move');
    event.payload.properties.extra = { type: 'boolean' };
  }, 'events.mouse-move.payload.properties.extra', 'removed');

  assertSchemaDrift(snapshot => {
    const event = snapshot.events.find(item => item.name === 'mouse-move');
    event.payload.required = ['x'];
  }, 'events.mouse-move.payload.required', 'removed');

  assertSchemaDrift(snapshot => {
    const command = snapshot.commands.find(item => item.name === 'load_key_press_count');
    command.request.properties.environment.enum = ['cn-cn-prod'];
  }, 'commands.load_key_press_count.request.properties.environment.enum', 'removed');
});

test('contract verification reports added and removed commands and events', t => {
  const { assetDirectory, snapshotPath } = createWorkspace(t);
  const appPath = path.join(assetDirectory, 'app.js');
  const appSource = fs.readFileSync(appPath, 'utf8');
  fs.writeFileSync(appPath, appSource.replace(
    "l(eventName, event => { console.log(event.payload.x, event.payload.memberId); });\n",
    "k('get_main_taskbar_insets', {});\nl('cat-settings-locale', event => { console.log(event.payload.locale); });\n",
  ));
  fs.writeFileSync(path.join(assetDirectory, 'installer.js'), "import { aX as native } from './core.js';\n");

  const result = verifyContract({ assetDirectory, snapshotPath });
  assert.equal(result.ok, false);
  assert.ok(result.differences.some(item => (
    item.category === 'commands' && item.path === 'commands.get_main_taskbar_insets' && item.kind === 'added'
  )), result.report);
  assert.ok(result.differences.some(item => (
    item.category === 'commands' && item.path === 'commands.start_silent_nsis_install' && item.kind === 'removed'
  )), result.report);
  assert.ok(result.differences.some(item => (
    item.category === 'events' && item.path === 'events.mouse-move' && item.kind === 'removed'
  )), result.report);
  assert.ok(result.differences.some(item => (
    item.category === 'events' && item.path === 'events.cat-settings-locale' && item.kind === 'added'
  )), result.report);
  assert.match(result.report, /\[commands\]/);
  assert.match(result.report, /\[events\]/);
});

test('contract verification reports evidence drift when call sites move', t => {
  const { assetDirectory, snapshotPath } = createWorkspace(t);
  const appPath = path.join(assetDirectory, 'app.js');
  fs.writeFileSync(appPath, `// shifted call sites\n${fs.readFileSync(appPath, 'utf8')}`);
  const result = verifyContract({ assetDirectory, snapshotPath });
  assert.equal(result.ok, false);
  assert.ok(result.differences.some(item => (
    item.category === 'evidence' && item.path === 'commands.load_key_press_count.callSites'
  )), result.report);
  assert.ok(result.differences.some(item => (
    item.category === 'evidence' && item.path === 'events.mouse-move.callSites'
  )), result.report);
  assert.match(result.report, /\[evidence\]/);
});

test('contract verification reports scope, version, and asset fingerprint drift', t => {
  const workspace = createWorkspace(t);
  const original = fs.readFileSync(workspace.snapshotPath, 'utf8');

  mutateSnapshot(workspace.snapshotPath, snapshot => {
    snapshot.commands.find(item => item.name === 'load_key_press_count').scopes = ['windows-installer'];
  });
  let result = verifyContract(workspace);
  assert.equal(result.ok, false);
  const scopeDifference = result.differences.find(item => (
    item.category === 'commands' && item.path.startsWith('commands.load_key_press_count.scopes')
  ));
  assert.ok(scopeDifference, result.report);
  assert.equal(scopeDifference.kind, 'changed');
  assert.match(result.report, /\[commands\]/);

  fs.writeFileSync(workspace.snapshotPath, original);
  mutateSnapshot(workspace.snapshotPath, snapshot => { snapshot.sourceApplication.version = '0.0.0-test'; });
  result = verifyContract(workspace);
  assert.equal(result.ok, false);
  assert.ok(result.differences.some(item => (
    item.category === 'version/fingerprint' && item.path === 'sourceApplication.version'
  )), result.report);
  assert.match(result.report, /\[version\/fingerprint\]/);

  fs.writeFileSync(workspace.snapshotPath, original);
  fs.writeFileSync(path.join(workspace.assetDirectory, 'theme.css'), 'body {}');
  result = verifyContract(workspace);
  assert.equal(result.ok, false);
  assert.deepEqual(result.differences.map(item => [item.category, item.path, item.kind]), [
    ['version/fingerprint', 'sourceApplication.assetSha256', 'changed'],
  ]);
  assert.match(result.report, /\[version\/fingerprint\]/);
});

test('asset fingerprint is deterministic and covers regular files by relative path', t => {
  const first = createAssetsDirectory(t);
  const baseHash = inventoryAssets(first.assetDirectory).sourceApplication.assetSha256;
  const expected = createHash('sha256');
  for (const name of Object.keys(FIXTURE_FILES).sort()) {
    const contentDigest = createHash('sha256').update(FIXTURE_FILES[name]).digest('hex');
    expected.update(`${name}\0${contentDigest}\n`, 'utf8');
  }
  assert.equal(baseHash, expected.digest('hex'));
  assert.match(baseHash, /^[0-9a-f]{64}$/);

  const second = createAssetsDirectory(t, Object.entries(FIXTURE_FILES).reverse());
  assert.equal(assetSha256(second.assetDirectory), baseHash);
  assert.equal(inventoryAssets(second.assetDirectory).sourceApplication.assetSha256, baseHash);

  const themePath = path.join(first.assetDirectory, 'theme.css');
  fs.writeFileSync(themePath, 'body {}');
  const withTheme = assetSha256(first.assetDirectory);
  assert.notEqual(withTheme, baseHash);

  fs.writeFileSync(themePath, 'body { color: red; }');
  const changedTheme = assetSha256(first.assetDirectory);
  assert.notEqual(changedTheme, withTheme);

  fs.renameSync(themePath, path.join(first.assetDirectory, 'styles.css'));
  const renamed = assetSha256(first.assetDirectory);
  assert.notEqual(renamed, changedTheme);

  fs.symlinkSync('styles.css', path.join(first.assetDirectory, 'styles-link.css'));
  assert.equal(assetSha256(first.assetDirectory), renamed);

  const beforeTouch = assetSha256(first.assetDirectory);
  fs.utimesSync(path.join(first.assetDirectory, 'app.js'), new Date(0), new Date(0));
  assert.equal(assetSha256(first.assetDirectory), beforeTouch);

  fs.mkdirSync(path.join(first.assetDirectory, 'nested'));
  fs.writeFileSync(path.join(first.assetDirectory, 'nested', 'extra.txt'), 'nested');
  assert.notEqual(assetSha256(first.assetDirectory), renamed);
});

test('contract verification fails loudly when official assets or the snapshot are missing or corrupt', t => {
  const { root, assetDirectory, snapshotPath } = createWorkspace(t);

  const missingAssets = path.join(root, 'missing-assets');
  assert.throws(() => verifyContract({ assetDirectory: missingAssets, snapshotPath }), /未找到官方前端资源目录/);
  const missingAssetsCli = runVerifyCli(missingAssets, snapshotPath);
  assert.notEqual(missingAssetsCli.status, 0);
  assert.match(missingAssetsCli.stderr, /未找到官方前端资源目录/);

  const emptyAssets = path.join(root, 'empty-assets');
  fs.mkdirSync(emptyAssets);
  assert.throws(() => verifyContract({ assetDirectory: emptyAssets, snapshotPath }), /无法从官方前端资源生成契约盘点/);
  const emptyAssetsCli = runVerifyCli(emptyAssets, snapshotPath);
  assert.notEqual(emptyAssetsCli.status, 0);
  assert.match(emptyAssetsCli.stderr, /无法从官方前端资源生成契约盘点/);

  const corruptSnapshot = path.join(root, 'corrupt-snapshot.json');
  fs.writeFileSync(corruptSnapshot, '{ "commands": [');
  assert.throws(() => verifyContract({ assetDirectory, snapshotPath: corruptSnapshot }), /契约快照不是合法的 JSON/);
  const corruptCli = runVerifyCli(assetDirectory, corruptSnapshot);
  assert.notEqual(corruptCli.status, 0);
  assert.match(corruptCli.stderr, /契约快照不是合法的 JSON/);

  const absentSnapshot = path.join(root, 'absent-snapshot.json');
  assert.throws(() => verifyContract({ assetDirectory, snapshotPath: absentSnapshot }), /未找到契约快照/);
  const absentCli = runVerifyCli(assetDirectory, absentSnapshot);
  assert.notEqual(absentCli.status, 0);
  assert.match(absentCli.stderr, /未找到契约快照/);

  const arraySnapshot = path.join(root, 'array-snapshot.json');
  fs.writeFileSync(arraySnapshot, '[]\n');
  assert.throws(() => verifyContract({ assetDirectory, snapshotPath: arraySnapshot }), /顶层必须是 JSON 对象/);
});

test('contract verification CLI exits non-zero and groups drift categories', t => {
  const { assetDirectory, snapshotPath } = createWorkspace(t);
  mutateSnapshot(snapshotPath, snapshot => {
    const command = snapshot.commands.find(item => item.name === 'load_key_press_count');
    command.request.properties.environment.type = 'number';
  });
  const result = runVerifyCli(assetDirectory, snapshotPath);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /契约检查失败/);
  assert.match(result.stderr, /\[schema\]/);
  assert.match(result.stderr, /commands\.load_key_press_count\.request\.properties\.environment\.type/);
});

test('GLOBAL reads its own version and rejects wrong environments, stale resources and absent snapshots', t => {
  const { root, assetDirectory, snapshotPath } = createAssetsDirectory(t);
  const app = path.join(assetDirectory, 'app.js');
  const global = FIXTURE_FILES['app.js'].replace("'CN'", "'GLOBAL'").replace("'cn-prod'", "'global-prod'");
  fs.writeFileSync(app, global);
  const workspace = { assetDirectory, snapshotPath, region: 'global' };
  assert.throws(() => verifyContract(workspace), /未找到契约快照/);
  const inventory = inventoryAssets(assetDirectory, 'global');
  writeSnapshot(snapshotPath, inventory);
  assert.equal(verifyContract(workspace).ok, true);
  const lock = JSON.parse(fs.readFileSync(new URL('../upstream-global.json', import.meta.url)));
  lock.installer.url = lock.installer.url.replace(lock.version, '8.7.6');
  lock.version = '8.7.6';
  fs.writeFileSync(path.join(root, 'upstream-global.json'), JSON.stringify(lock));
  assert.equal(inventoryAssets(assetDirectory, 'global', root).sourceApplication.version, '8.7.6');
  fs.writeFileSync(path.join(assetDirectory, 'theme.css'), 'body{}');
  assert.equal(verifyContract(workspace).differences[0].path, 'sourceApplication.assetSha256');
  fs.writeFileSync(app, global.replace('global-prod', 'cn-prod'));
  assert.throws(() => verifyContract(workspace), /计数环境/);
  fs.writeFileSync(app, FIXTURE_FILES['app.js']);
  assert.throws(() => verifyContract(workspace), /入口区域/);
});

test('installer reachability follows lazy imports and re-exports but excludes shared dependencies', t => {
  const { assetDirectory } = createAssetsDirectory(t);
  const write = (file, text) => fs.writeFileSync(path.join(assetDirectory, file), text);
  write('installer.js', "export * from './reexport.js';");
  write('reexport.js', "import('./helper.js');");
  write('helper.js', FIXTURE_FILES['installer.js'] + "import './shared.js';");
  write('shared.js', FIXTURE_FILES['installer.js'].replace('start_silent_nsis_install', 'shared_command'));
  write('app.js', FIXTURE_FILES['app.js'] + "import './shared.js';");
  const commands = inventoryAssets(assetDirectory).commands;
  assert.deepEqual(commands.find(item => item.name === 'start_silent_nsis_install').scopes, ['windows-installer']);
  assert.deepEqual(commands.find(item => item.name === 'shared_command').scopes, ['application-runtime']);
});
