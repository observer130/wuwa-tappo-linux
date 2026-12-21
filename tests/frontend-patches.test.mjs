import assert from 'node:assert/strict';
import test from 'node:test';
import vm from 'node:vm';
import {
  patchAbout,
  patchChestTimers,
  patchCookieStorage,
  patchDomesticSdkUrls,
  patchIndexLanguage,
  patchLoginReady,
  patchPetCursor,
  patchRelaunch,
  patchSessionRestore,
  PET_CURSOR_ANCHORS,
  PET_CURSOR_MARKER,
  RELAUNCH_SOURCE,
  SESSION_RESTORE_SOURCE,
} from '../scripts/frontend-patches.mjs';

test('CN SDK script and stylesheet use HTTPS from the local Tauri origin', () => {
  const source = 'const APP_REGION="CN";const isdkSrc="//pro-cdn-sdk.kurogame.com/pro/web-sdk/1.x/kr-sdk.js",isdkCss="//pro-cdn-sdk.kurogame.com/pro/web-sdk/1.x/style.css";';
  const result = patchDomesticSdkUrls(source);
  assert.ok(result.includes('isdkSrc="https://pro-cdn-sdk.kurogame.com/pro/web-sdk/1.x/kr-sdk.js"'));
  assert.ok(result.includes('isdkCss="https://pro-cdn-sdk.kurogame.com/pro/web-sdk/1.x/style.css"'));
  assert.throws(() => patchDomesticSdkUrls(source.replace('"CN"', '"GLOBAL"')), /official CN frontend/);
  assert.throws(() => patchDomesticSdkUrls('const APP_REGION="CN";'), /Expected 2 CN SDK URLs/);
});

const COOKIE_HELPERS = "getCookie=e=>{const t=`kuro_${e}=`,n=document.cookie.split(\";\");for(let s=0;s<n.length;s+=1){let o=n[s];for(;o.charAt(0)===\" \";)o=o.substring(1,o.length);if(o.indexOf(t)===0)return o.substring(t.length,o.length)}return null},setCookie=(e,t,n)=>{const s=(n instanceof Date?n:new Date(Date.now()+n*24*60*60*1e3)).toUTCString();document.cookie=`kuro_${e}=${t}; expires=${s}; path=/; SameSite=None; Secure`}";

test('login tokens survive when WebKitGTK rejects tauri:// cookies', () => {
  const store = new Map();
  const context = {
    document: {
      get cookie() { throw new Error('tauri:// cookies are unavailable'); },
      set cookie(_value) { throw new Error('tauri:// cookies are unavailable'); },
    },
    localStorage: {
      getItem: key => store.get(key) ?? null,
      setItem: (key, value) => store.set(key, String(value)),
      removeItem: key => store.delete(key),
    },
    Date, JSON, Number, String,
  };
  vm.runInNewContext(
    `${patchCookieStorage(COOKIE_HELPERS)};globalThis.readCookie=getCookie;globalThis.writeCookie=setCookie;`,
    context,
  );
  const second = { document: context.document, localStorage: context.localStorage, Date };
  vm.runInNewContext(`${patchCookieStorage(COOKIE_HELPERS)};globalThis.readCookie=getCookie;`, second);
  context.writeCookie('lang', 'zh-tw', 365);
  assert.equal(second.readCookie('lang'), 'zh-tw');
  context.writeCookie('lang', 'pt', 365);
  assert.equal(second.readCookie('lang'), 'pt');
  context.writeCookie('lang', '', -1);
  assert.equal(second.readCookie('lang'), null);
  context.writeCookie('infoToken', 'token-value', 7);
  assert.equal(context.readCookie('infoToken'), 'token-value');
  assert.ok(store.has('wuwatappo-cookie-infoToken'));

  const renewedExpiry = new Date(Date.now() + 60_000);
  context.writeCookie('infoToken', 'renewed-token', renewedExpiry);
  assert.equal(context.readCookie('infoToken'), 'renewed-token');
  assert.equal(second.readCookie('infoToken'), 'renewed-token');
  assert.equal(JSON.parse(store.get('wuwatappo-cookie-infoToken')).expires, renewedExpiry.getTime());

  context.writeCookie('infoToken', 'stale-token', new Date(Date.now() - 1));
  assert.equal(context.readCookie('infoToken'), null);
  assert.equal(store.has('wuwatappo-cookie-infoToken'), false);

  store.set('wuwatappo-cookie-infoToken', JSON.stringify({ value: 'expired', expires: Date.now() - 1 }));
  assert.equal(context.readCookie('infoToken'), null);
  assert.equal(store.has('wuwatappo-cookie-infoToken'), false);

  context.writeCookie('infoToken', 'renewed-token', renewedExpiry);
  context.writeCookie('infoToken', '', -1);
  assert.equal(second.readCookie('infoToken'), null);
  assert.equal(context.readCookie('infoToken'), null);
  assert.equal(store.has('wuwatappo-cookie-infoToken'), false);
  assert.throws(() => patchCookieStorage('getCookie=e=>{}'), /cookie helpers changed/);
});

const CHEST_SOURCE = "function lo(){if(!S.isLoggedIn){Qt.value=0,Zt.value=0,or.value=0,rr.value=0;return}if(!Bn.value)return;const e=Us(),t=performance.now();Qt.value=Wr===null?Fo(S.userInfo?.left_treasure_chest,e):Math.max(0,Wr-t),Zt.value=Yr===null?Fo(S.userInfo?.right_treasure_chest,e):Math.max(0,Yr-t),va(\"left\",Qt.value),va(\"right\",Zt.value)}function wa(e){return is.value?e||Ur.value?!0:D.value:!1}const ba=pe(()=>ya.value===\"right\"?!1:ya.value===\"left\"?wa(!0):wa(co.value)),_a=pe(()=>ya.value===\"left\"?!1:(ya.value===\"right\",wa(uo.value)));";

test('chest timers are not blocked by activity config readiness', () => {
  const patched = patchChestTimers(CHEST_SOURCE);
  assert.ok(patched.includes('Bn.value=!0;'));
  assert.ok(!patched.includes('if(!Bn.value)return;'));
  assert.ok(patched.includes('!!((S.isLoggedIn&&Ur.value)||is.value&&(e||D.value))'));
  assert.ok(patched.includes('const ba=pe(()=>S.isLoggedIn&&Ur.value?!0:'));
  assert.throws(() => patchChestTimers('function lo(){if(!Bn.value)return;}'), /Chest timer or visibility/);

  const ref = value => ({ value });
  const timerState = {
    S: { isLoggedIn: true, userInfo: { left_treasure_chest: 111, right_treasure_chest: 222 } },
    Bn: ref(false),
    Qt: ref(0),
    Zt: ref(0),
    or: ref(0),
    rr: ref(0),
    Wr: null,
    Yr: null,
    Us: () => 1000,
    performance: { now: () => 500 },
    Fo: value => value,
    va: () => {},
  };
  const timerSnippet = patched.slice(patched.indexOf('function lo('), patched.indexOf('function wa('));
  vm.runInNewContext(`${timerSnippet};globalThis.runTimer=lo;`, timerState);
  timerState.runTimer();
  assert.equal(timerState.Bn.value, true, 'readiness is marked on first computation');
  assert.equal(timerState.Qt.value, 111, 'left timer falls back to local computation');
  assert.equal(timerState.Zt.value, 222, 'right timer falls back to local computation');

  timerState.S.isLoggedIn = false;
  timerState.Qt.value = 9;
  timerState.Zt.value = 9;
  timerState.runTimer();
  assert.equal(timerState.Qt.value, 0);
  assert.equal(timerState.Zt.value, 0);
});

test('chest panes follow official visibility rules with port always-show', () => {
  const patched = patchChestTimers(CHEST_SOURCE);
  const snippet = patched.slice(patched.indexOf('function wa(e)'));
  const ref = value => ({ value });
  const state = {
    S: { isLoggedIn: true },
    is: ref(true),
    Ur: ref(false),
    D: ref(false),
    co: ref(false),
    uo: ref(false),
    ya: ref(null),
    pe: compute => ({ get value() { return compute(); } }),
  };
  vm.runInNewContext(`${snippet};globalThis.panes=()=>[ba.value,_a.value];`, state);
  const panesWith = overrides => {
    const values = {
      isLoggedIn: true, is: true, Ur: false, D: false, co: false, uo: false, ya: null,
      ...overrides,
    };
    state.S.isLoggedIn = values.isLoggedIn;
    state.is.value = values.is;
    state.Ur.value = values.Ur;
    state.D.value = values.D;
    state.co.value = values.co;
    state.uo.value = values.uo;
    state.ya.value = values.ya;
    return [...state.panes()];
  };

  // Official: hovering the pet reveals the countdown panes.
  assert.deepEqual(panesWith({ D: true }), [true, true]);
  assert.deepEqual(panesWith({}), [false, false]);
  // A ready chest stays visible without hover, on either side.
  assert.deepEqual(panesWith({ co: true }), [true, false]);
  assert.deepEqual(panesWith({ uo: true }), [false, true]);
  assert.deepEqual(panesWith({ co: true, uo: true }), [true, true]);
  // The balance gate hides panes even when hovering or a chest is ready.
  assert.deepEqual(panesWith({ is: false, D: true }), [false, false]);
  assert.deepEqual(panesWith({ is: false, co: true, uo: true }), [false, false]);
  // "Always show chest" bypasses the balance gate when logged in.
  assert.deepEqual(panesWith({ Ur: true, is: false }), [true, true]);
  // Below 2000 clicks the official view shows only the affordable side.
  assert.deepEqual(panesWith({ ya: 'right', co: false, uo: true }), [false, true]);
  assert.deepEqual(panesWith({ ya: 'left', co: true, uo: false }), [true, false]);
  // Logged-out sessions keep the official two-button login prompt.
  assert.deepEqual(panesWith({ isLoggedIn: false, co: true, uo: true }), [true, true]);
  assert.deepEqual(panesWith({ isLoggedIn: false, Ur: true, co: true, uo: true }), [true, true]);
});

test('relaunch goes through the native restart command', () => {
  const patched = patchRelaunch(RELAUNCH_SOURCE);
  assert.ok(patched.includes('invoke("restart_app")'));
  assert.ok(!patched.includes('plugin:process|restart'));
  assert.throws(() => patchRelaunch('async function relaunch(){}'), /relaunch changed/);
});

test('login readiness is reported after the Vue listener is installed', () => {
  const result = patchLoginReady('function N(n){return o(u,t=>{n(t.payload??{})})}');
  assert.ok(result.indexOf('await o(u,') < result.indexOf('invoke("login_window_ready")'));
  assert.ok(result.includes('return unlisten'));
  assert.throws(() => patchLoginReady(''), /listener bridge changed/);
});

test('session restore retries transport failures but not auth rejections', async () => {
  const patched = patchSessionRestore(SESSION_RESTORE_SOURCE);
  assert.ok(patched.includes('for(let s=0;s<3;s+=1)'));
  assert.ok(patched.includes('r==="network_error"||r==="timeout"'));
  assert.throws(() => patchSessionRestore('function cn(e={}){}'), /session restore flow changed/);

  async function run(failures) {
    const attempts = [];
    const context = {
      I: null,
      Z: () => {},
      P: () => 'token',
      le: false,
      Ie: async () => {
        attempts.push(1);
        const failure = failures[attempts.length - 1];
        if (failure) throw { reason: failure };
      },
      de: async () => {},
      window: { dispatchEvent: () => {} },
      CustomEvent: class {},
      console: { error: () => {} },
      l: () => {},
      o: () => {},
      S: error => error.reason,
      setTimeout: callback => callback(),
      Promise,
      Error,
    };
    vm.runInNewContext(`${patched};globalThis.bootstrap=cn;`, context);
    const restored = await context.bootstrap({ emitLoginSuccess: false });
    return { restored, attempts: attempts.length };
  }

  assert.deepEqual(await run(['network_error', 'network_error']), { restored: true, attempts: 3 });
  assert.deepEqual(await run(['timeout', 'network_error']), { restored: true, attempts: 3 });
  assert.deepEqual(await run(['invalid_data']), { restored: false, attempts: 1 });
  assert.deepEqual(await run(['network_error', 'network_error', 'network_error']), { restored: false, attempts: 3 });
});

test('About identifies the Linux port and relabels the original Windows requirements', () => {
  const source = '<h2 data-v-1234abcd>系统配置</h2>t=f(()=>k("about_content")?String(v("about_content")).trim():"")';
  const patched = patchAbout(source);
  assert.ok(patched.includes('Linux 社区移植版'));
  assert.ok(patched.includes('Windows 原版系统配置'));
  assert.ok(patched.includes('html.replace("系统配置","Windows 原版系统配置")'));
  assert.throws(() => patchAbout('<h2>系统配置</h2>'), /About system section changed/);
});

test('the document language is set to Simplified Chinese once', () => {
  assert.equal(patchIndexLanguage('<html lang="en">'), '<html lang="zh-CN">');
  assert.equal(patchIndexLanguage('<html lang="zh-CN">'), '<html lang="zh-CN">');
  assert.throws(() => patchIndexLanguage('<html>'), /index language/);
});

test('dock pet cursor follows the frontend-commanded kind', () => {
  const source = `.pet-dock{position:absolute;inset:0 auto auto 0}${PET_CURSOR_ANCHORS[0]}${PET_CURSOR_ANCHORS[1]}.reward-btn{cursor:pointer}`;
  const result = patchPetCursor(source);
  assert.ok(result.startsWith(source));
  assert.ok(result.includes(PET_CURSOR_MARKER));
  // The whole dock subtree resolves to the kind the frontend commands through
  // `set_native_input_cursor`; WebKitGTK then recomputes the same kind instead
  // of an arrow, so the two cursor writers no longer alternate.
  assert.ok(result.includes('html{--wuwa-pet-cursor:auto}'));
  assert.ok(result.includes('.pet-dock,.pet-dock *{cursor:var(--wuwa-pet-cursor,auto)}'));
  // The command hook writes into that property, so the stylesheet must not
  // hard-code a kind of its own.
  assert.ok(!result.slice(source.length).includes('cursor:grab}'));
  assert.throws(() => patchPetCursor(source.replace(PET_CURSOR_ANCHORS[0], '.cat-wrap{width:1px}')), /dock pet stylesheet rule changed/);
  assert.throws(() => patchPetCursor(`${source}${PET_CURSOR_MARKER}`), /already patched/);
  assert.throws(() => patchPetCursor(`${PET_CURSOR_ANCHORS[0]}${PET_CURSOR_ANCHORS[1]}/* trailing */`), /does not end with a rule/);
});
