import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtemp, mkdir, readFile, rm, writeFile, copyFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { buildConfig } from '../scripts/build-identity.mjs';
import { RELAUNCH_SOURCES, patchRelaunch, patchMainTitle } from '../scripts/frontend-patches.mjs';

test('production defaults preserve CN while GLOBAL selects its own Tauri and installation identity', async () => {
  const cn = buildConfig();
  const global = buildConfig('global');
  const base = JSON.parse(await readFile('src-tauri/tauri.conf.json'));
  assert.equal(cn.identifier, base.identifier);
  assert.equal(cn.productName, base.productName);
  assert.equal(cn.overlay.build.frontendDist, base.build.frontendDist);
  assert.deepEqual(cn.overlay.bundle.icon, base.bundle.icon);
  assert.equal(global.identifier, 'dev.w33d.wuwatappo.global.linux');
  assert.equal(global.overlay.mainBinaryName, 'wuwatappo-global-linux');
  for (const key of ['identifier', 'binary', 'productName', 'frontend', 'target', 'output', 'icons', 'stamp']) {
    assert.notEqual(cn[key], global[key]);
  }
  assert.equal(global.overlay.build.frontendDist, '../build/global/frontend');
  assert.ok(global.overlay.bundle.icon.every(file => file.startsWith('../build/global/icons/')));
  assert.throws(() => buildConfig('GLOBAL'), /区域/);
});

test('GLOBAL relaunch uses the upstream alias, rejecting missing, CN and duplicate anchors', () => {
  const anchor = RELAUNCH_SOURCES.global;
  assert.equal(patchRelaunch(anchor, 'global'), 'async function relaunch(){await invoke$1("restart_app")}');
  for (const source of ['', RELAUNCH_SOURCES.cn, anchor + anchor]) {
    assert.throws(() => patchRelaunch(source, 'global'));
  }
});

test('mismatched build selectors fail before staging or Cargo embedding', () => {
  const run = (script, args, env) => spawnSync(process.execPath, [script, ...args], {
    encoding: 'utf8', env: { ...process.env, ...env },
  });
  const cn = buildConfig('cn');
  const global = buildConfig('global');
  for (const [config, other] of [[cn, global], [global, cn]]) {
    const env = { WUWA_REGION: config.region, OUT_DIR: path.join(other.target, 'release/build/test/out') };
    const cargo = run('scripts/build-identity.mjs', [], env);
    assert.notEqual(cargo.status, 0);
    assert.match(cargo.stderr, /Cargo target/);
    const overlay = run('scripts/build-identity.mjs', [], { ...env, TAURI_CONFIG: JSON.stringify(other.overlay) });
    assert.notEqual(overlay.status, 0);
    assert.match(overlay.stderr, /TAURI_CONFIG conflicts/);
    const build = run('scripts/build.mjs', ['build', '--region', other.region], env);
    assert.notEqual(build.status, 0);
    assert.match(build.stderr, /构建选区/);
  }
});

test('side-by-side menu install, launch and uninstall keep desktop files and user data separate', async t => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'wuwa-install-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const tools = path.join(home, 'tools');
  await mkdir(tools);
  for (const [name, body] of Object.entries({
    getent: 'if [ "$1" = passwd ]; then echo "fixture:x:1000:1000::${HOME}:/bin/sh"; else echo "input:x:99:fixture"; fi',
    'xdg-mime': 'echo "${HANDLER:-wuwa-tappo-global-auth.desktop}"',
    id: 'echo "fixture input"', 'update-desktop-database': 'exit 0', sudo: 'exit 93',
  })) await writeFile(path.join(tools, name), '#!/bin/sh\n' + body, { mode: 0o755 });
  const env = { ...process.env, PATH: tools + ':' + process.env.PATH, HOME: home, USER: 'fixture',
    SUDO_USER: '', XDG_DATA_HOME: path.join(home, '.local/share'), XDG_RUNTIME_DIR: home };
  for (const script of ['run.sh', 'install.sh']) await copyFile(script, path.join(home, script));
  const run = (...args) => {
    const result = spawnSync('bash', args, { cwd: home, env, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    return result.stdout;
  };
  const desktop = region => path.join(home, '.local/share/applications',
    region === 'cn' ? 'wuwa-tappo-linux.desktop' : 'wuwa-tappo-global-linux.desktop');
  const icon = region => path.join(home, '.local/share/icons/hicolor/256x256/apps',
    path.basename(desktop(region), '.desktop') + '.png');
  for (const region of ['cn', 'global']) await writeFile(path.join(home, `upstream-${region}.json`), '{}');
  for (const region of ['cn', 'global']) {
    const config = buildConfig(region);
    const dir = path.join(home, path.relative(process.cwd(), config.target), 'release');
    const icons = path.join(home, path.relative(process.cwd(), config.icons));
    await mkdir(dir, { recursive: true });
    await mkdir(icons, { recursive: true });
    await writeFile(path.join(icons, '128x128.png'), region);
    await writeFile(path.join(dir, config.binary), '#!/bin/sh\necho ' + region, { mode: 0o755 });
    run('install.sh', '--region', region);
    const entry = await readFile(desktop(region), 'utf8');
    assert.ok(entry.includes('StartupWMClass=' + config.binary));
    assert.ok(entry.includes('Name=' + config.productName));
    assert.ok(entry.includes(`Exec="${home}/run.sh" --region ${region}`));
    assert.equal(await readFile(icon(region), 'utf8'), region);
    assert.equal(run('run.sh', '--region', region).trim(), region);
  }
  const auth = path.join(home, '.local/share/applications/wuwa-tappo-global-auth.desktop');
  const registration = await readFile(auth, 'utf8');
  assert.ok(registration.includes('wuwatappo-global-linux" --auth-callback %u'));
  assert.ok(!registration.includes('run.sh'));
  const launchGlobal = () => {
    const result = spawnSync('bash', ['run.sh', '--region', 'global'], { cwd: home, env, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout.trim(), 'global');
    return result.stderr;
  };
  assert.doesNotMatch(launchGlobal(), /--register-callback/);
  await writeFile(auth, registration.replace(home, home + '/old'));
  assert.match(launchGlobal(), /--register-callback/);
  run('install.sh', '--region', 'global', '--register-callback');
  assert.doesNotMatch(launchGlobal(), /--register-callback/);
  run('install.sh', '--region', 'global', '--unregister-callback');
  await assert.rejects(readFile(auth), /ENOENT/);
  env.HANDLER = 'someone-else.desktop';
  const conflict = spawnSync('bash', ['install.sh', '--region', 'global', '--register-callback'], { cwd: home, env });
  assert.equal(conflict.status, 1);
  await assert.rejects(readFile(auth), /ENOENT/);
  delete env.HANDLER;
  run('install.sh', '--region', 'global', '--register-callback');
  assert.equal(await readFile(auth, 'utf8'), registration);
  const cn = await readFile(desktop('cn'), 'utf8');
  run('install.sh', '--region', 'global', '--uninstall');
  assert.equal(await readFile(desktop('cn'), 'utf8'), cn);
  assert.equal(await readFile(icon('cn'), 'utf8'), 'cn');
  await assert.rejects(readFile(auth), /ENOENT/);
  await assert.rejects(readFile(desktop('global')), /ENOENT/);
  await assert.rejects(readFile(icon('global')), /ENOENT/);
});

test('official locale refresh keeps the selected main window title', () => {
  const source = 'const t=i18n.global.t("native_window_title"),n=APP_DISPLAY_NAME.trim()||(typeof t=="string"?t.trim():"");if(n)try{await e.setTitle(n)}';
  for (const region of ['cn', 'global']) {
    const { productName } = buildConfig(region);
    assert.ok(patchMainTitle(source, productName).includes(`e.setTitle("${productName}")`));
    for (const invalid of ['', source + source]) assert.throws(() => patchMainTitle(invalid, productName));
  }
});
