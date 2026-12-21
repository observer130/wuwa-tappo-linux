import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { patchNetworkDiagnostics, verifySocketTarget } from '../scripts/frontend-patches.mjs';
import { regionConfig } from '../scripts/regions.mjs';

for (const region of ['cn', 'global']) {
  const config = regionConfig(region);
  const other = regionConfig(region === 'cn' ? 'global' : 'cn');
  const entry = path.join(config.assetDirectory, JSON.parse(fs.readFileSync(config.snapshotPath)).sourceApplication.entryModule);
  const local = { skip: !fs.existsSync(entry) && `requires local ${region} assets` };

  test(`${region} waits for each asynchronous exit acknowledgement in order`, local, async () => {
    const source = fs.readFileSync(entry, 'utf8');
    const start = source.indexOf('function listenPersistClicksBeforeExit(');
    const end = source.indexOf('function applyAppLocaleLocally(', start);
    assert.ok(start >= 0 && end > start);
    const listeners = new Map();
    const listen = async (name, handler) => {
      listeners.set(name, handler);
      return () => listeners.delete(name);
    };
    const calls = [];
    const context = {
      listen, listen$1: listen, setTimeout, clearTimeout,
      emit: async name => { calls.push(name); listeners.get(name)(); },
      PERSIST_CLICKS_BEFORE_EXIT_EVENT: 'persist',
      PERSIST_CLICKS_DONE_EVENT: 'persisted',
      DISCONNECT_SOCKET_BEFORE_EXIT_EVENT: 'disconnect',
      DISCONNECT_SOCKET_DONE_EVENT: 'disconnected',
    };
    vm.runInNewContext(source.slice(start, end), context);
    let save, close;
    await context.listenPersistClicksBeforeExit(() => new Promise(resolve => { save = resolve; }));
    await context.listenDisconnectSocketBeforeExit(() => new Promise(resolve => { close = resolve; }));
    const exit = (async () => {
      await context.requestPersistClicksBeforeExit();
      await context.requestDisconnectSocketBeforeExit();
      calls.push('exit');
    })();
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(calls, ['persist']);
    save();
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(calls, ['persist', 'persisted', 'disconnect']);
    close();
    await exit;
    assert.deepEqual(calls, ['persist', 'persisted', 'disconnect', 'disconnected', 'exit']);
  });

  test(`${region} rejects missing, ambiguous and cross-region network anchors`, local, () => {
    const source = fs.readFileSync(entry, 'utf8');
    const modules = fs.readdirSync(config.assetDirectory).filter(file => file.endsWith('.js'))
      .map(file => fs.readFileSync(path.join(config.assetDirectory, file), 'utf8'));
    verifySocketTarget(modules, config);
    assert.throws(() => verifySocketTarget(modules, other));
    assert.throws(() => verifySocketTarget([], config));
    assert.throws(() => verifySocketTarget([...modules, ...modules], config));
    assert.throws(() => patchNetworkDiagnostics(source, other));
    for (const fragment of ['new URL(t.data.assets_host.trim())', 'const g=await fetch(n,{signal:r.signal', config.pointerUrl]) {
      assert.throws(() => patchNetworkDiagnostics(source.replace(fragment, ''), config));
    }
    assert.throws(() => patchNetworkDiagnostics(source + source, config));
  });

  test(`${region} official diagnostics use only local origins even on native failure`, local, async () => {
    const source = patchNetworkDiagnostics(fs.readFileSync(entry, 'utf8'), config);
    const start = source.indexOf('function fallbackResourceUrl()');
    const end = source.indexOf('function requestNetworkDiagnostics(', start);
    assert.ok(start >= 0 && end > start);
    const { assetsOrigin, configUrl, pointerUrl } = config;
    for (const candidate of [
      assetsOrigin, assetsOrigin + '/', assetsOrigin + ':443/', other.assetsOrigin,
      new URL(configUrl).origin, assetsOrigin + '.example', assetsOrigin + ':444',
      assetsOrigin.replace('https:', 'http:'), assetsOrigin.replace('//', '//user@'),
      assetsOrigin + '/path', assetsOrigin + '?token=synthetic', assetsOrigin + '#fragment',
    ]) {
      const requests = [], commands = [], logs = [];
      const invoke = async (name, args) => {
        commands.push({ name, args });
        throw new Error('offline');
      };
      const context = {
        URL, AbortController, TextDecoder, performance, setTimeout, clearTimeout, crypto,
        APP_REGION: region.toUpperCase(), ApiHost: new URL(configUrl).origin,
        PRE_RELEASE_ENABLED: false, TIMEOUT_MS: 1000, PREVIEW_LIMIT: 1024, BODY_LIMIT: 4096,
        navigator: { onLine: true }, invoke, invoke$1: invoke, diagnosticErrorCode: () => 'network_error',
        logDiagnostic: (...args) => logs.push(args),
        fetch: async (url, options) => {
          requests.push({ url, options });
          return Response.json({ code: 0, data: { assets_host: candidate } });
        },
      };
      vm.runInNewContext(source.slice(start, end), context);
      await context.collect('test');
      assert.deepEqual(requests.map(r => r.url), [configUrl, pointerUrl]);
      for (const { options } of requests) {
        assert.equal(options.redirect, 'error');
        assert.equal(options.credentials, 'omit');
        assert.equal(options.headers, undefined);
      }
      assert.equal(commands.length, 1);
      assert.equal(commands[0].name, 'run_network_diagnostics');
      const { args } = commands[0];
      assert.equal(args.region, region.toUpperCase());
      assert.equal(args.apiBase, new URL(configUrl).origin);
      assert.equal(args.assetsHost, [assetsOrigin, assetsOrigin + '/', assetsOrigin + ':443/'].includes(candidate) ? assetsOrigin : null);
      assert.ok(!JSON.stringify(logs).includes('synthetic'));
    }
  });
}

test('native setup leaves both exit acknowledgements to the official main window', () => {
  const setup = fs.readFileSync('src-tauri/src/lib.rs', 'utf8');
  assert.doesNotMatch(setup, /cat-(?:persist-clicks|disconnect-socket)-done/);
  const windows = fs.readFileSync('src-tauri/src/windows.rs', 'utf8');
  assert.match(windows, /hide_main_to_tray\(&app\)[\s\S]*?close_without_tray\(&app\)/);
});
