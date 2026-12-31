// Patches applied to the official static frontend before it is embedded into
// the Tauri binary. Every patch fails loudly when its anchor disappears, so a
// new official release cannot silently produce a half-patched build.

export function patchDomesticSdkUrls(source) {
  if (!source.includes('const APP_REGION="CN"')) {
    throw new Error('Expected the official CN frontend. Extract the CN installer before building.');
  }
  let changes = 0;
  const patched = source.replace(
    /(isdk(?:Src|Css)=")(\/\/pro-cdn-sdk\.kurogame\.com\/pro\/web-sdk\/1\.x\/(?:kr-sdk\.js|style\.css)")/g,
    (_, prefix, url) => {
      changes += 1;
      return `${prefix}https:${url}`;
    },
  );
  if (changes !== 2) {
    throw new Error(`Expected 2 CN SDK URLs, found ${changes}. Reconcile the app version before building.`);
  }
  return patched;
}

const COOKIE_HELPERS = 'getCookie=e=>{const t=`kuro_${e}=`,n=document.cookie.split(";");for(let s=0;s<n.length;s+=1){let o=n[s];for(;o.charAt(0)===" ";)o=o.substring(1,o.length);if(o.indexOf(t)===0)return o.substring(t.length,o.length)}return null},setCookie=(e,t,n)=>{const s=(n instanceof Date?n:new Date(Date.now()+n*24*60*60*1e3)).toUTCString();document.cookie=`kuro_${e}=${t}; expires=${s}; path=/; SameSite=None; Secure`}';

const COOKIE_STORAGE_PATCH = 'getCookie=e=>{try{const t=`kuro_${e}=`,n=document.cookie.split(";");for(let s=0;s<n.length;s+=1){let o=n[s];for(;o.charAt(0)===" ";)o=o.substring(1,o.length);if(o.indexOf(t)===0)return o.substring(t.length,o.length)}}catch{}try{const s=localStorage.getItem(`wuwatappo-cookie-${e}`);if(!s)return null;const o=JSON.parse(s);if(!o||typeof o.value!=="string")return null;if(!(Number(o.expires)>Date.now())){localStorage.removeItem(`wuwatappo-cookie-${e}`);return null}return o.value}catch{return null}},setCookie=(e,t,n)=>{const s=(n instanceof Date?n:new Date(Date.now()+n*24*60*60*1e3)).toUTCString();try{document.cookie=`kuro_${e}=${t}; expires=${s}; path=/; SameSite=None; Secure`}catch{}try{const o=`wuwatappo-cookie-${e}`,i=n instanceof Date?n.getTime():Date.now()+n*24*60*60*1e3;!Number.isFinite(i)||i<=Date.now()?localStorage.removeItem(o):localStorage.setItem(o,JSON.stringify({value:String(t),expires:i}))}catch{}}';

// WebKitGTK does not expose cookies written by JavaScript on the tauri://
// origin, so the CN login token would disappear immediately after login and
// after every restart. Mirror every cookie helper value into localStorage,
// which WebKitGTK does persist for this origin, and fall back to it on reads.
export function patchCookieStorage(source) {
  if (source.split(COOKIE_HELPERS).length !== 2) {
    throw new Error('Original cookie helpers changed; reconcile auth storage before building.');
  }
  return source.replace(COOKIE_HELPERS, COOKIE_STORAGE_PATCH);
}

// The official main view only computes chest timers after the activity
// config's server time has been applied. On Linux the auth watcher can observe
// an already-hydrated session, leaving that flag false and both chest buttons
// permanently disabled. The timers themselves already fall back to Date.now(),
// so mark readiness when the view first computes them.
//
// The visibility rewrite keeps the official visibility rules (ready chests and
// the hover flag reveal their panes; logged-out sessions render both chest
// buttons and clicking them starts the official login flow) plus the port's
// always-show behaviour (the setting bypasses the click-balance gate and shows
// both panes when logged in). `P` is the official hover flag fed by
// `mouse-move`; when the native layer reports the pointer leaving the pet it
// sends an out-of-region position, so the panes hide again just like on
// Windows.
export function patchChestTimers(source) {
  const timer = 'function Jn(){if(!A.isLoggedIn){Kt.value=0,Xt.value=0,Dr.value=0,Fr.value=0;return}if(!Kn.value)return;';
  const visibility = 'function Fa(e){return Ts.value?e||ve.value?!0:ue.value:!1}';
  const panes = 'const La=pe(()=>Da.value==="right"?!1:Da.value==="left"?Fa(!0):Fa(_r.value)),Ba=pe(()=>Da.value==="left"?!1:(Da.value==="right",Fa(kr.value)));';
  if (source.split(timer).length !== 2 || source.split(visibility).length !== 2 || source.split(panes).length !== 2) {
    throw new Error('Chest timer or visibility code changed; reconcile the frontend before building.');
  }
  return source
    .replace(timer, 'function Jn(){if(!A.isLoggedIn){Kt.value=0,Xt.value=0,Dr.value=0,Fr.value=0;return}Kn.value=!0;')
    .replace(visibility, 'function Fa(e){return !!((A.isLoggedIn&&ve.value)||Ts.value&&(e||ue.value))}')
    .replace(panes, 'const La=pe(()=>A.isLoggedIn&&ve.value?!0:Da.value==="right"?!1:Da.value==="left"?Fa(!0):Fa(_r.value)),Ba=pe(()=>A.isLoggedIn&&ve.value?!0:Da.value==="left"?!1:(Da.value==="right",Fa(kr.value)));');
}

export function patchLoginReady(source) {
  const variants = [
    ['listen', 'function listenLoginModalOpen(e){return listen(LOGIN_MODAL_OPEN_EVENT,t=>{e(t.payload??{})})}'],
    ['listen$1', 'function listenLoginModalOpen(e){return listen$1(LOGIN_MODAL_OPEN_EVENT,t=>{e(t.payload??{})})}'],
  ].filter(([, anchor]) => source.split(anchor).length === 2);
  if (variants.length !== 1) {
    throw new Error('Original login listener bridge changed; reconcile login readiness before building.');
  }
  const [listen, anchor] = variants[0];
  const replacement = `async function listenLoginModalOpen(e){const unlisten=await ${listen}(LOGIN_MODAL_OPEN_EVENT,t=>{e(t.payload??{})});await window.__TAURI_INTERNALS__.invoke("login_window_ready");return unlisten}`;
  return source.replace(anchor, replacement);
}

export const RELAUNCH_SOURCE = 'async function relaunch(){await invoke("plugin:process|restart")}';

// The process plugin restarts from the Tauri main thread, which tears down
// WebKitGTK synchronously and freezes the app. Route the relaunch through a
// native command that spawns the next process before this one exits.
export const RELAUNCH_SOURCES = {
  cn: RELAUNCH_SOURCE,
  global: 'async function relaunch(){await invoke$1("plugin:process|restart")}',
};

export function patchRelaunch(source, region = 'cn') {
  const anchor = RELAUNCH_SOURCES[region];
  if (source.split(anchor).length !== 2) {
    throw new Error('Original plugin process relaunch changed; reconcile the restart path before building.');
  }
  return source.replace(anchor, () => anchor.replace('plugin:process|restart', 'restart_app'));
}

export const SESSION_RESTORE_SOURCE = 'return await Ie({probeDeviceOnStartup:e.probeDeviceOnStartup}),';

// A cold start can race the network coming up. The official code treats every
// `user/me` failure as "no saved login", so a transient DNS/connect error hides
// a perfectly valid token and makes the app look logged out. Retry only the
// transport failures; auth rejections (10002/10003) must still log out at once.
export function patchSessionRestore(source) {
  if (source.split(SESSION_RESTORE_SOURCE).length !== 2) {
    throw new Error('Original session restore flow changed; reconcile auth retry before building.');
  }
  const replacement = 'for(let s=0;s<3;s+=1){try{await Ie({probeDeviceOnStartup:e.probeDeviceOnStartup});break}catch(i){const r=S(i);if(s<2&&(r==="network_error"||r==="timeout")){await new Promise(o=>setTimeout(o,1e3*(s+1)));continue}throw i}}return ';
  return source.replace(SESSION_RESTORE_SOURCE, replacement);
}

export const GLOBAL_PORT_LABELS = {
  en: 'Unofficial community port', tw: '非官方社群移植版', jp: '非公式コミュニティ移植版',
  kr: '비공식 커뮤니티 이식판', fr: 'Portage communautaire non officiel',
  de: 'Inoffizielle Portierung der Community', es: 'Adaptación no oficial de la comunidad',
  pt: 'Adaptação não oficial da comunidade', th: 'เวอร์ชันดัดแปลงโดยชุมชนอย่างไม่เป็นทางการ',
};

export function patchAbout(source, region = 'cn') {
  const headings = [...source.matchAll(/<h2 (data-v-[a-f0-9]+)>系统配置<\/h2>/g)];
  if (headings.length !== 1) {
    throw new Error('Original About system section changed; reconcile the Linux build information before building.');
  }
  const [heading, scope] = headings[0];
  const remotes = [...source.matchAll(/t=([$\w]+)\(\(\)=>k\("about_content"\)\?String\(v\("about_content"\)\)\.trim\(\):""\)/g)];
  if (remotes.length !== 1) {
    throw new Error('Original remote About content changed; reconcile the Linux build information before building.');
  }
  const [remote, computed] = remotes[0];
  if (region === 'global') {
    const locales = [...source.matchAll(/\b([$\w]+)=[$\w]+\(\(\)=>String\(C\.value\)\)/g)];
    if (locales.length !== 1) throw new Error('GLOBAL About locale changed');
    const [locale] = locales[0].slice(1);
    const banner = `<section class="about-section" ${scope}><h2 ${scope}>Wuwa Tappo GLOBAL Linux</h2><p ${scope}>`;
    return source.replace(heading, `<h3 ${scope}>Windows</h3>`)
      .replace(remote, `t=${computed}(()=>{
        const labels=${JSON.stringify(GLOBAL_PORT_LABELS)};
        const html=k("about_content")?String(v("about_content")).trim():"";
        return ${JSON.stringify(banner)}+(labels[${locale}.value]||labels.en)+"</p></section>"+html.replace("系统配置","Windows")
      })`);
  }
  const info = `<h2 ${scope}>Linux 社区移植版</h2><p ${scope}>Wuwa Tappo CN Linux · 非官方移植 ·</p>`;
  const banner = `<section class="about-section" ${scope}>${info}</section>`;
  return source
    .replace(heading, `${info}<h3 ${scope}>Windows 原版系统配置</h3>`)
    .replace(remote, `t=${computed}(()=>{const html=k("about_content")?String(v("about_content")).trim():"";return html?${JSON.stringify(banner)}+html.replace("系统配置","Windows 原版系统配置"):""})`);
}

export function patchIndexLanguage(index) {
  if (index.includes('<html lang="zh-CN">')) return index;
  if (!index.includes('<html lang="en">')) {
    throw new Error('Original index language attribute changed; reconcile the frontend before building.');
  }
  return index.replace('<html lang="en">', '<html lang="zh-CN">');
}

// WebKitGTK resolves the DOM cursor for the element under the pointer and
// applies it to the WebKit child window whenever the pointer moves. The dock
// pet has no cursor rule of its own, so WebKit keeps stamping the default arrow
// over the cursor the official frontend commands with
// `set_native_input_cursor` (on Windows that is a process-wide SetCursor, so
// nothing overwrites it there). WebKitGTK instead re-derives the cursor from
// CSS for whichever element sits under the pointer, so the two writers used to
// disagree once the frontend's latched kind stopped matching the hit element:
// the pet flickered between an arrow and a hand. The official frontend already
// decides the right kind for every position (hand while dragging is enabled,
// arrow once dragging is disabled, pointer over the chest), and it announces
// each change through that command. Mirroring the command into a custom
// property makes WebKitGTK compute exactly the same kind, so both writers agree
// and nothing alternates.
export const PET_CURSOR_MARKER = '/* wuwatappo-linux: dock pet cursor follows the frontend command */';
export const PET_CURSOR_ANCHORS = [
  '.cat-wrap{position:relative;width:var(--pet-base-size, 200px);height:var(--pet-base-size, 200px)}',
  '.pet-info-container{position:relative;width:180px;height:32px;margin-top:-21px;z-index:1;display:flex;flex-direction:row;align-items:center;justify-content:flex-end;align-self:flex-end;filter:drop-shadow(0px 2px 2px rgba(0,0,0,.2))}',
];

export function patchPetCursor(source) {
  for (const anchor of PET_CURSOR_ANCHORS) {
    if (source.split(anchor).length !== 2) {
      throw new Error(`Original dock pet stylesheet rule changed (${anchor.slice(0, 24)}); reconcile the Linux pet cursor fix before building.`);
    }
  }
  if (source.includes(PET_CURSOR_MARKER)) {
    throw new Error('Dock pet stylesheet is already patched; build from the pristine official frontend.');
  }
  const trimmed = source.trimEnd();
  if (!trimmed.endsWith('}')) {
    throw new Error('Original dock pet stylesheet does not end with a rule; reconcile the Linux pet cursor fix before building.');
  }
  // The rule spans the whole dock pet subtree because the native input region
  // covers the dock padding as well; every element in it resolves to the kind
  // the frontend last commanded, and `auto` until the first command arrives.
  return `${trimmed}\n${PET_CURSOR_MARKER}\nhtml{--wuwa-pet-cursor:auto}\n.pet-dock,.pet-dock *{cursor:var(--wuwa-pet-cursor,auto)}\n`;
}

// WebKitGTK snaps a CSS filter's output layer to device pixels. At a fractional
// device scale (the X11 backend derives 1.5 from Xft.dpi on many desktops) the
// snap can cut the rightmost device pixel off a rounded control's border or
// antialiasing. Chrome, and therefore WebView2 on Windows, does not need this
// extra margin. Appending a fully transparent blurred drop-shadow expands the
// filter region on every side without changing the painted result. The exact
// value counts below freeze the pinned official stylesheets so that an upstream
// filter change stops preparation instead of silently escaping the workaround.
export const FILTER_MARGIN = 'drop-shadow(0px 0px 1px transparent)';
export const FILTER_CLIPPING_MARKER = '/* wuwatappo-linux: transparent filter margin for fractional scaling */';
export const FILTER_CLIPPING_ANCHORS = new Map(Object.entries({
  'grayscale(40%)': 2,
  'brightness(1.06)': 6,
  'brightness(.94)': 4,
  'drop-shadow(0 2px 0 var(--common-btn-border, #e7b77c)) brightness(1.05)': 1,
  'drop-shadow(0 4px 0 var(--button-border))': 1,
  'drop-shadow(0 4px 0 var(--button-border)) brightness(1.06)': 1,
  'grayscale(100%)': 1,
  'drop-shadow(0px 4px 2px rgba(221,199,172,.5))': 1,
  'drop-shadow(0 0 10px rgba(254,246,221,.5))': 1,
  'drop-shadow(0px 2px 2px rgba(0,0,0,.2))': 4,
  'drop-shadow(0px 2px 2px rgba(0,0,0,.2)) grayscale(1)': 1,
  'drop-shadow(0 0 1px #fed291) drop-shadow(0 0 1px rgba(254,210,145,.85))': 1,
  'grayscale(1)': 1,
  'drop-shadow(0px 7px 2px rgba(0,0,0,0))': 1,
  'drop-shadow(0px 7px 2px rgba(0,0,0,.1))': 1,
  'drop-shadow(0px 2px 0px #ddc7ac) drop-shadow(0px 0px 6px rgba(255,228,176,.9))': 1,
  'drop-shadow(0px 2px 0px #ddc7ac)': 3,
  'drop-shadow(0 -4px 0 #FFE179) drop-shadow(4px 0 0 #FFE179) drop-shadow(0 6px 0 #FFE179) drop-shadow(-4px 0 0 #FFE179) drop-shadow(0 0 6px #FFD166)': 2,
  'drop-shadow(0 2px 0 #DDC7AC)': 2,
  'drop-shadow(0 4px 0 #ddc7ac)': 1,
  'drop-shadow(0 2px 0 #DDC7AC) drop-shadow(0px 2px 2px rgba(0,0,0,.2))': 1,
  'drop-shadow(0px 2px 0px var(--common-btn-border, #E7B77C))': 1,
  'drop-shadow(0px 1px 0px var(--common-btn-border, #E7B77C))': 1,
  'drop-shadow(0px 2px 0px #E7B77C) grayscale(100%)': 2,
  'drop-shadow(0px 2px 0px #995E3F)': 2,
  'drop-shadow(0px 2px 0px #995E3F) grayscale(100%)': 1,
  'drop-shadow(0px 2px 0px #E7B77C)': 2,
  'drop-shadow(0px 1px 0px #E7B77C)': 1,
}));

export function patchFilterClipping(source) {
  if (source.includes(FILTER_MARGIN) || source.includes(FILTER_CLIPPING_MARKER)) {
    throw new Error('Stylesheet already has a Linux filter margin; build from the pristine official frontend.');
  }
  const counts = new Map();
  const patched = source.replace(/([;{])filter:([^;{}]+)(?=[;}])/g, (match, lead, value) => {
    const filter = value.trim();
    if (filter === 'none') return match;
    if (!FILTER_CLIPPING_ANCHORS.has(filter)) {
      throw new Error(`Unexpected official CSS filter "${filter}"; reconcile the Linux fractional-scale fix before building.`);
    }
    counts.set(filter, (counts.get(filter) ?? 0) + 1);
    return `${match} ${FILTER_MARGIN}`;
  });
  return { source: patched, counts };
}

export function assertFilterClipping(counts) {
  if (counts.size !== FILTER_CLIPPING_ANCHORS.size) {
    throw new Error(`Expected ${FILTER_CLIPPING_ANCHORS.size} distinct official CSS filters, found ${counts.size}; reconcile the Linux fractional-scale fix before building.`);
  }
  for (const [filter, expected] of FILTER_CLIPPING_ANCHORS) {
    const actual = counts.get(filter) ?? 0;
    if (actual !== expected) {
      throw new Error(`Expected ${expected} official CSS filter declarations "${filter}", found ${actual}; reconcile the Linux fractional-scale fix before building.`);
    }
  }
}

// The router resets the native main title on startup and on locale changes.
export function patchMainTitle(source, productName) {
  const anchor = 'const t=i18n.global.t("native_window_title"),n=APP_DISPLAY_NAME.trim()||(typeof t=="string"?t.trim():"");if(n)try{await e.setTitle(n)}';
  if (source.split(anchor).length !== 2) throw new Error('Expected one main window title sync.');
  return source.replace(anchor, () => anchor.replace('e.setTitle(n)', `e.setTitle(${JSON.stringify(productName)})`));
}

export const GLOBAL_BIND = 'bound=!0;try{const t=await getCurrent();t?.length&&handleRawUrls(t)}catch(t){console.warn("[overseas-auth] getCurrent failed:",t)}try{unlisten=await onOpenUrl(t=>{handleRawUrls(t)})}';
export const GLOBAL_RESTORE = 'const t=getCookie("infoToken");return await hydrateAuthStoreFromCookies({probeDeviceOnStartup:e.probeDeviceOnStartup}),';

export function patchGlobalAuth(source) {
  for (const anchor of [GLOBAL_BIND, GLOBAL_RESTORE]) {
    if (source.split(anchor).length !== 2) throw new Error('GLOBAL auth anchor changed or duplicated');
  }
  // Treat the public event only as a wakeup. Drain twice to close the
  // get_current/listen race, keeping state validation in the official handler.
  return source.replace(GLOBAL_BIND, `bound=!0;
    const drain=async()=>{
      try {const urls=await getCurrent();if(urls?.length)await handleRawUrls(urls)}
      catch {console.warn("[overseas-auth] callback unavailable")}
    };
    await drain();
    try {unlisten=await onOpenUrl(drain);await drain()}`)
    .replace(GLOBAL_RESTORE, `const t=getCookie("infoToken");
      for(let attempt=0;;attempt++){
        if(!t||getCookie("infoToken")!==t)return false;
        try {
          await hydrateAuthStoreFromCookies({probeDeviceOnStartup:e.probeDeviceOnStartup});
          if(getCookie("infoToken")!==t)return false;
          break;
        } catch(error){
          if(attempt>=2||parseApiErrorCode(error)!=null||!["network_error","timeout"].includes(diagnosticErrorCode(error)))throw error;
          await new Promise(resolve=>setTimeout(resolve,1000*(attempt+1)));
        }
      }
      return `);
}

// The official diagnostics also fetch resources after a native rejection.
// Keep that fallback on the verified region's pointer and refuse redirects.
export function patchNetworkDiagnostics(source, config) {
  const api = new URL(config.configUrl).origin;
  const host = 'const n=new URL(t.data.assets_host.trim());return n.protocol!=="https:"||n.username||n.password||n.port&&n.port!=="443"?void 0:safeUrl(n.href)';
  const fetch = 'const g=await fetch(n,{signal:i.signal,cache:"no-store",credentials:"omit",headers:t==="api"&&PRE_RELEASE_ENABLED?';
  for (const anchor of [host, fetch, `ApiHost="${api}"`, `function fallbackResourceUrl(){return"${config.pointerUrl}"}`]) {
    if (source.split(anchor).length !== 2) throw new Error('Regional diagnostic anchor changed or duplicated');
  }
  return source.replace(host, `const origin="${config.assetsOrigin}";
    return [origin,origin+"/",origin+":443",origin+":443/"].includes(t.data.assets_host)?origin:void 0`)
    .replace(fetch, fetch.replace('signal:i.signal', 'redirect:"error",signal:i.signal'));
}

export function verifySocketTarget(modules, config) {
  const origin = new URL(config.configUrl).origin;
  const anchors = [
    `function i0(r){if(r)return r;const a="${origin}".trim();return a||""}`,
    'const B=i0(r.wsUrl),j=We("infoToken"),re=r.socketPath??"/socket.io"',
    'Yw(B,{path:re,transports:["websocket"],upgrade:!1,query:ve,forceNew:!0,timeout:1e4,reconnection:!1})',
  ];
  const matches = [...modules].filter(source => source.includes(anchors[1]));
  if (matches.length !== 1 || anchors.some(anchor => matches[0].split(anchor).length !== 2)) {
    throw new Error('Regional Socket.IO endpoint or transport changed');
  }
}

// The official Windows host pointer must never choose the Linux update source.
// The native install waits for startup confirmation and owns the lock handoff.
export const UPDATE_SOURCE = 'const i=await resolveUpdaterLatestJsonUrl();if(!i)return cachedUpdate=null,logDiagnostic("UPDATE","check_skipped",{reason_code:"missing_assets_host",interactive:t,network_status:networkSnapshot.value.status},t?"warn":"info"),e?.interactive?{kind:"error",message:i18n.global.t("update_source_not_ready")}:{kind:"none",currentVersion:o};s="native_manifest_check";';
export const UPDATE_INSTALL = 'await requestPersistClicksBeforeExit(),await requestDisconnectSocketBeforeExit(),await s.install(),await relaunch()';
export function patchUpdater(source) {
  for (const anchor of [UPDATE_SOURCE, UPDATE_INSTALL]) {
    if (source.split(anchor).length !== 2) throw new Error('Official update flow changed');
  }
  return source.replace(UPDATE_SOURCE, 'const i="https://api.github.com/repos/observer130/wuwa-tappo-linux/releases/latest";s="native_manifest_check";')
    .replace(UPDATE_INSTALL, UPDATE_INSTALL.replace(',await relaunch()', ''));
}
