import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { buildConfig } from '../scripts/build-identity.mjs';
import { GLOBAL_BIND, GLOBAL_RESTORE, GLOBAL_PORT_LABELS, patchAbout, patchGlobalAuth } from '../scripts/frontend-patches.mjs';

const config = buildConfig('global');
const entry = path.join(config.assetDirectory, JSON.parse(fs.readFileSync(config.snapshotPath)).sourceApplication.entryModule);
const official = fs.existsSync(entry) ? fs.readFileSync(entry, 'utf8') : null;
const withAssets = { skip: official === null && 'requires local GLOBAL assets' };

test('GLOBAL get_current is restricted to main and absent from CN', () => {
  assert.equal(buildConfig().overlay.app, undefined);
  assert.deepEqual(config.overlay.app.security.capabilities, ['desktop', {
    identifier: 'global-auth', windows: ['main'], permissions: ['deep-link:allow-get-current'],
  }]);
  const desktop = fs.readFileSync('src-tauri/wuwa-tappo-global-auth.desktop', 'utf8');
  assert.match(desktop, /^Exec=\/usr\/bin\/wuwatappo-global-linux --auth-callback %u$/m);
  assert.match(desktop, /^MimeType=x-scheme-handler\/wuwa-buddy;$/m);
});

test('GLOBAL auth and About anchors reject missing or duplicate matches', () => {
  const about = ['s=f(()=>String(C.value))', 't=f(()=>k("about_content")?String(v("about_content")).trim():"")', '<h2 data-v-123>系统配置</h2>'];
  for (const [anchors, patch] of [[[GLOBAL_BIND, GLOBAL_RESTORE], patchGlobalAuth], [about, s => patchAbout(s, 'global')]]) {
    const source = anchors.join(';');
    assert.doesNotThrow(() => patch(source));
    for (const anchor of anchors) {
      assert.throws(() => patch(source.replace(anchor, '')));
      assert.throws(() => patch(source + anchor));
    }
  }
  const code = patchAbout(about.join(';'), 'global').split(';<h3')[0];
  for (const [locale, label] of Object.entries(GLOBAL_PORT_LABELS)) {
    const html = vm.runInNewContext(code + ';t.value', { C: { value: locale }, f: fn => ({ value: fn() }), k: () => true, v: () => '系统配置' });
    assert.ok(html.includes(label) && html.includes('Windows') && !html.includes('系统配置'));
  }
});

test('GLOBAL hydration retries transport failures only and stops after logout or token change', async () => {
  const fixture = GLOBAL_BIND + ';function restore(e={}){return (async()=>{try{' + GLOBAL_RESTORE + '!startupRenewAttempted&&t&&getCookie("infoToken")===t&&(startupRenewAttempted=!0,await renewTokenIfNeeded(!0)),e.emitLoginSuccess!==!1&&window.dispatchEvent(new CustomEvent("cat-auth-login-success")),!0}catch(error){return e.probeDeviceOnStartup&&parseApiErrorCode(error)===12002||(console.error("err",error)),!1}finally{}})()}';
  const snippet = patchGlobalAuth(fixture).split(';function restore(')[1];
  for (const [failure, expected] of [['network_error', 3], ['timeout', 3], [10002, 1], [10003, 1], ['invalid_data', 1], ['logout', 1], ['changed', 1]]) {
    let attempts = 0, token = 'fixture';
    const delays = [];
    const restore = vm.runInNewContext('(function restore(' + snippet + ')', {
      startupRenewAttempted: false, getCookie: () => token,
      hydrateAuthStoreFromCookies: async () => { if (++attempts < 3) throw failure; },
      parseApiErrorCode: e => typeof e === 'number' ? e : null,
      diagnosticErrorCode: e => e === 'invalid_data' ? e : 'network_error',
      renewTokenIfNeeded: async () => {},
      window: { dispatchEvent: () => {} }, CustomEvent: class {}, console: { error: () => {} },
      setTimeout(resolve, delay) {
        delays.push(delay);
        if (failure === 'logout') token = '';
        if (failure === 'changed') token = 'other';
        resolve();
      },
    });
    assert.equal(await restore(), expected === 3);
    assert.equal(attempts, expected);
    if (expected === 3) assert.deepEqual(delays, [1000, 2000]);
  }
});

// Exercise the actual locked locale and callback helpers without importing
// frontend assets into git, making a network request or saving user data.
function browser() {
  const source = patchGlobalAuth(official);
  const section = (start, end) => {
    const from = source.indexOf(start), to = source.indexOf(end, from);
    assert.ok(from >= 0 && to > from);
    return source.slice(from, to);
  };
  const values = new Map();
  const context = {
    URL, crypto: globalThis.crypto, navigator: { languages: [], language: 'zh-CN' },
    localStorage: { getItem: k => values.get(k), setItem: (k,v) => values.set(k,v), removeItem: k => values.delete(k) },
    getCookie: k => values.get(k), setCookie: (k,v) => values.set(k,v),
    openUrl: url => { context.opened = new URL(url); },
    invoke$1: async () => {},
  };
  vm.runInNewContext('const ' + section('APP_LOCALE_STORAGE_KEY=', 'const login_devices_title$9=') +
    section('async function getCurrent(){return await invoke("plugin:deep-link|get_current")', 'const KR_SDK_SCRIPT_LOAD_TIMEOUT_MS'), context);
  return context;
}

test('GLOBAL locale precedence, persistence, dictionary and browser login languages', withAssets, async () => {
  const b = browser();
  assert.equal(b.getInitialAppLocale(), 'en');
  const sdk = { en:'en', tw:'zh-Hant', jp:'ja', kr:'ko', fr:'fr', de:'de', es:'es', pt:'pt-BR', th:'th' };
  assert.deepEqual(Object.keys(GLOBAL_PORT_LABELS), Object.keys(sdk));
  for (const [locale, lang] of Object.entries(sdk)) {
    b.localStorage.removeItem('wuwatappo-locale');
    b.localStorage.removeItem('lang');
    b.navigator.languages = [lang];
    assert.equal(b.getInitialAppLocale(), locale);
    b.setCookie('lang', 'zh-tw');
    assert.equal(b.getInitialAppLocale(), 'tw');
    b.persistAppLocale(locale);
    b.setCookie('lang', 'pt-br');
    assert.equal(b.getInitialAppLocale(), locale);
    assert.equal(b.getDictHostLangKeyForLocale(locale), locale === 'pt' ? 'pt_br' : locale);
    await b.startOverseasBrowserLogin({ lang: locale });
    assert.equal(b.opened.origin + b.opened.pathname, 'https://login-wutheringwaves-wuwatappo.kurogames-global.com/login/');
    assert.equal(b.opened.searchParams.get('lang'), lang);
    assert.equal(b.opened.searchParams.get('scheme'), 'wuwa-buddy');
  }
});

test('official GLOBAL handler drains the registration gap, ignores event payloads, replay, cancellation and expiry', withAssets, async () => {
  const b = browser();
  const url = state => 'wuwa-buddy://auth/callback?state=' + state + '&access_token=x%2By&cuid=fixture';
  const queue = [], received = [];
  let wake;
  b.invoke = async command => {
    assert.equal(command, 'plugin:deep-link|get_current');
    return queue.splice(0);
  };
  b.listen = async (event, cb) => {
    assert.equal(event, 'deep-link://new-url');
    queue.push(url('wrong'), url('gap'), url('gap'));
    wake = cb;
  };
  b.rememberPendingState('gap');
  await b.bindOverseasAuthDeepLink({ onSuccess: value => received.push(value) });
  assert.equal(received[0].accessToken, 'x+y');
  b.rememberPendingState('warm');
  wake({ payload: [url('warm')] });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(received.length, 1);
  queue.push(url('warm'));
  wake({ payload: [] });
  await new Promise(resolve => setImmediate(resolve));
  b.rememberPendingState('cancel');
  b.clearPendingState();
  await b.handleRawUrls([url('cancel')]);
  b.rememberPendingState('expired');
  b.localStorage.setItem('overseas-oauth-pending-at', String(Date.now() - 901000));
  await b.handleRawUrls([url('expired')]);
  assert.deepEqual(received.map(v => v.state), ['gap', 'warm']);
});
