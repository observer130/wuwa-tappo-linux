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

test('official locale refresh keeps the selected main window title', () => {
  const source = 'const t=i18n.global.t("native_window_title"),n=APP_DISPLAY_NAME.trim()||(typeof t=="string"?t.trim():"");if(n)try{await e.setTitle(n)}';
  for (const region of ['cn', 'global']) {
    const { productName } = buildConfig(region);
    assert.ok(patchMainTitle(source, productName).includes(`e.setTitle("${productName}")`));
    for (const invalid of ['', source + source]) assert.throws(() => patchMainTitle(invalid, productName));
  }
});
