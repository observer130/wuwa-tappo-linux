import assert from 'node:assert/strict';
import test from 'node:test';
import vm from 'node:vm';
import {
  patchAbout,
  patchChestTimers,
  patchCookieStorage,
  patchDomesticSdkUrls,
  patchFilterClipping,
  patchIndexLanguage,
  patchLoginReady,
  patchPetCursor,
  patchRelaunch,
  patchSessionRestore,
  PET_CURSOR_ANCHORS,
  PET_CURSOR_MARKER,
  RELAUNCH_SOURCE,
  SESSION_RESTORE_SOURCE,
  FILTER_CLIPPING_ANCHORS,
  FILTER_CLIPPING_MARKER,
  FILTER_MARGIN,
  assertFilterClipping,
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

const CHEST_SOURCE = "function Jn(){if(!A.isLoggedIn){Kt.value=0,Xt.value=0,Dr.value=0,Fr.value=0;return}if(!Kn.value)return;const e=ii(),t=performance.now();Kt.value=cr===null?Kr(A.userInfo?.left_treasure_chest,e):Math.max(0,cr-t),Xt.value=ur===null?Kr(A.userInfo?.right_treasure_chest,e):Math.max(0,ur-t),xa(\"left\",Kt.value),xa(\"right\",Xt.value)}function Fa(e){return Ts.value?e||ve.value?!0:ue.value:!1}const La=pe(()=>Da.value===\"right\"?!1:Da.value===\"left\"?Fa(!0):Fa(_r.value)),Ba=pe(()=>Da.value===\"left\"?!1:(Da.value===\"right\",Fa(kr.value)));";

test('chest timers are not blocked by activity config readiness', () => {
  const patched = patchChestTimers(CHEST_SOURCE);
  assert.ok(patched.includes('Kn.value=!0;'));
  assert.ok(!patched.includes('if(!Kn.value)return;'));
  assert.ok(patched.includes('!!((A.isLoggedIn&&ve.value)||Ts.value&&(e||ue.value))'));
  assert.ok(patched.includes('const La=pe(()=>A.isLoggedIn&&ve.value?!0:'));
  assert.throws(() => patchChestTimers('function Jn(){if(!Kn.value)return;}'), /Chest timer or visibility/);

  const ref = value => ({ value });
  const timerState = {
    A: { isLoggedIn: true, userInfo: { left_treasure_chest: 111, right_treasure_chest: 222 } },
    Kn: ref(false),
    Kt: ref(0),
    Xt: ref(0),
    Dr: ref(0),
    Fr: ref(0),
    cr: null,
    ur: null,
    ii: () => 1000,
    performance: { now: () => 500 },
    Kr: value => value,
    xa: () => {},
  };
  const timerSnippet = patched.slice(patched.indexOf('function Jn('), patched.indexOf('function Fa('));
  vm.runInNewContext(`${timerSnippet};globalThis.runTimer=Jn;`, timerState);
  timerState.runTimer();
  assert.equal(timerState.Kn.value, true, 'readiness is marked on first computation');
  assert.equal(timerState.Kt.value, 111, 'left timer falls back to local computation');
  assert.equal(timerState.Xt.value, 222, 'right timer falls back to local computation');

  timerState.A.isLoggedIn = false;
  timerState.Kt.value = 9;
  timerState.Xt.value = 9;
  timerState.runTimer();
  assert.equal(timerState.Kt.value, 0);
  assert.equal(timerState.Xt.value, 0);
});

test('chest panes follow official visibility rules with port always-show', () => {
  const patched = patchChestTimers(CHEST_SOURCE);
  const snippet = patched.slice(patched.indexOf('function Fa(e)'));
  const ref = value => ({ value });
  const state = {
    A: { isLoggedIn: true },
    Ts: ref(true),
    ve: ref(false),
    ue: ref(false),
    _r: ref(false),
    kr: ref(false),
    Da: ref(null),
    pe: compute => ({ get value() { return compute(); } }),
  };
  vm.runInNewContext(`${snippet};globalThis.panes=()=>[La.value,Ba.value];`, state);
  const panesWith = overrides => {
    const values = {
      isLoggedIn: true, Ts: true, ve: false, ue: false, _r: false, kr: false, Da: null,
      ...overrides,
    };
    state.A.isLoggedIn = values.isLoggedIn;
    state.Ts.value = values.Ts;
    state.ve.value = values.ve;
    state.ue.value = values.ue;
    state._r.value = values._r;
    state.kr.value = values.kr;
    state.Da.value = values.Da;
    return [...state.panes()];
  };

  // Official: hovering the pet reveals the countdown panes.
  assert.deepEqual(panesWith({ ue: true }), [true, true]);
  assert.deepEqual(panesWith({}), [false, false]);
  // A ready chest stays visible without hover, on either side.
  assert.deepEqual(panesWith({ _r: true }), [true, false]);
  assert.deepEqual(panesWith({ kr: true }), [false, true]);
  assert.deepEqual(panesWith({ _r: true, kr: true }), [true, true]);
  // The balance gate hides panes even when hovering or a chest is ready.
  assert.deepEqual(panesWith({ Ts: false, ue: true }), [false, false]);
  assert.deepEqual(panesWith({ Ts: false, _r: true, kr: true }), [false, false]);
  // "Always show chest" bypasses the balance gate when logged in.
  assert.deepEqual(panesWith({ ve: true, Ts: false }), [true, true]);
  // Below 2000 clicks the official view shows only the affordable side.
  assert.deepEqual(panesWith({ Da: 'right', _r: false, kr: true }), [false, true]);
  assert.deepEqual(panesWith({ Da: 'left', _r: true, kr: false }), [true, false]);
  // Logged-out sessions keep the official two-button login prompt.
  assert.deepEqual(panesWith({ isLoggedIn: false, _r: true, kr: true }), [true, true]);
  assert.deepEqual(panesWith({ isLoggedIn: false, ve: true, _r: true, kr: true }), [true, true]);
});

test('relaunch goes through the native restart command', () => {
  const patched = patchRelaunch(RELAUNCH_SOURCE);
  assert.ok(patched.includes('invoke("restart_app")'));
  assert.ok(!patched.includes('plugin:process|restart'));
  assert.throws(() => patchRelaunch('async function relaunch(){}'), /relaunch changed/);
});

test('login readiness is reported after the Vue listener is installed', () => {
  const source = 'function listenLoginModalOpen(e){return listen(LOGIN_MODAL_OPEN_EVENT,t=>{e(t.payload??{})})}';
  const result = patchLoginReady(source);
  assert.ok(result.indexOf('await listen(LOGIN_MODAL_OPEN_EVENT') < result.indexOf('invoke("login_window_ready")'));
  assert.ok(result.includes('return unlisten'));
  const global = patchLoginReady(source.replace('listen(LOGIN', 'listen$1(LOGIN'));
  assert.ok(global.includes('await listen$1(LOGIN_MODAL_OPEN_EVENT'));
  assert.throws(() => patchLoginReady(''), /listener bridge changed/);
  assert.throws(() => patchLoginReady(`${source}${source}`), /listener bridge changed/);
});

const SESSION_RESTORE_TEMPLATE = 'function gn(e={}){return ee(),h("infoToken")?L||(L=(async()=>{try{const n=h("infoToken");' + SESSION_RESTORE_SOURCE + '!ce&&n&&h("infoToken")===n&&(ce=!0,await fe(!0)),e.emitLoginSuccess!==!1&&window.dispatchEvent(new CustomEvent("cat-auth-login-success")),!0}catch(n){return e.probeDeviceOnStartup&&Y(n)===12002||(console.error("根据 infoToken 恢复登录态失败:",n),l("auth:session_restore_failed"),a("AUTH","operation_failed",{stage:"session_restore",reason_code:S(n)},"warn")),!1}finally{L=null}})(),L):Promise.resolve(!1)}';

test('session restore retries transport failures but not auth rejections', async () => {
  const patched = patchSessionRestore(SESSION_RESTORE_TEMPLATE);
  assert.ok(patched.includes('for(let s=0;s<3;s+=1)'));
  assert.ok(patched.includes('r==="network_error"||r==="timeout"'));
  assert.throws(() => patchSessionRestore('function gn(e={}){}'), /session restore flow changed/);

  async function run(failures, { probeDeviceOnStartup = false } = {}) {
    const attempts = [];
    const context = {
      L: null,
      ce: false,
      ee: () => {},
      h: () => 'token',
      Ie: async options => {
        attempts.push(options?.probeDeviceOnStartup);
        const failure = failures[attempts.length - 1];
        if (failure) throw { reason: failure };
      },
      S: error => error.reason,
      Y: () => 0,
      fe: async () => {},
      window: { dispatchEvent: () => {} },
      CustomEvent: class {},
      console: { error: () => {} },
      l: () => {},
      a: () => {},
      setTimeout: callback => callback(),
      Promise,
      Error,
    };
    vm.runInNewContext(`${patched};globalThis.bootstrap=gn;`, context);
    const restored = await context.bootstrap({ emitLoginSuccess: false, probeDeviceOnStartup });
    return { restored, attempts: attempts.length, probes: attempts };
  }

  const retried = await run(['network_error', 'network_error'], { probeDeviceOnStartup: true });
  assert.equal(retried.restored, true);
  assert.equal(retried.attempts, 3);
  assert.deepEqual(retried.probes, [true, true, true]);
  const timed = await run(['timeout', 'network_error']);
  assert.equal(timed.restored, true);
  assert.equal(timed.attempts, 3);
  const invalid = await run(['invalid_data']);
  assert.equal(invalid.restored, false);
  assert.equal(invalid.attempts, 1);
  const exhausted = await run(['network_error', 'network_error', 'network_error']);
  assert.equal(exhausted.restored, false);
  assert.equal(exhausted.attempts, 3);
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

test('fractional-scale filter margins cover non-none CSS filters', () => {
  const source = '.a{color:red;filter:brightness(1.06)}.b{filter:none}.c{filter:drop-shadow(0px 2px 0px #E7B77C) grayscale(100%);--x:1}.d{background:url(data:image/png;base64,AAAA)}';
  const result = patchFilterClipping(source);
  assert.deepEqual([...result.counts], [
    ['brightness(1.06)', 1],
    ['drop-shadow(0px 2px 0px #E7B77C) grayscale(100%)', 1],
  ]);
  assert.ok(result.source.includes(`.a{color:red;filter:brightness(1.06) ${FILTER_MARGIN}}`));
  assert.ok(result.source.includes('.b{filter:none}'));
  assert.ok(result.source.includes(`filter:drop-shadow(0px 2px 0px #E7B77C) grayscale(100%) ${FILTER_MARGIN};--x:1`));
  assert.ok(result.source.includes('background:url(data:image/png;base64,AAAA)'));
  assert.ok(!result.source.includes(`filter:none ${FILTER_MARGIN}`));
  assert.throws(() => patchFilterClipping('.a{filter:contrast(1.2)}'), /Unexpected official CSS filter/);
  assert.throws(() => patchFilterClipping(`.a{filter:brightness(1.06) ${FILTER_MARGIN}}`), /already has a Linux filter margin/);
  assert.throws(() => patchFilterClipping(`${FILTER_CLIPPING_MARKER}.a{}`), /already has a Linux filter margin/);
});

test('all official filter declarations are frozen with exact counts', () => {
  const fixture = [...FILTER_CLIPPING_ANCHORS]
    .flatMap(([filter, count]) => Array.from({ length: count }, () => `.x{filter:${filter}}`))
    .join('');
  const result = patchFilterClipping(fixture);
  const total = [...FILTER_CLIPPING_ANCHORS.values()].reduce((sum, count) => sum + count, 0);
  assert.equal(total, 47);
  assert.equal(result.source.split(FILTER_MARGIN).length - 1, total);
  assert.doesNotThrow(() => assertFilterClipping(result.counts));
  assert.throws(() => assertFilterClipping(new Map(result.counts).set('brightness(1.06)', 1)), /Expected 6 official CSS filter declarations/);
  assert.throws(() => assertFilterClipping(new Map([...result.counts].slice(1))), /Expected 28 distinct official CSS filters/);
});
