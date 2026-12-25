import { cp, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { parseRegion } from './regions.mjs';
import { buildConfig, identity } from './build-identity.mjs';
import { verifyContract } from './verify-contract.mjs';
import path from 'node:path';
import {
  patchAbout,
  patchNetworkDiagnostics,
  verifySocketTarget,
  patchGlobalAuth,
  patchChestTimers,
  patchCookieStorage,
  patchDomesticSdkUrls,
  patchIndexLanguage,
  patchLoginReady,
  patchMainTitle,
  patchPetCursor,
  patchRelaunch,
  patchUpdater,
  patchSessionRestore,
  PET_CURSOR_ANCHORS,
  RELAUNCH_SOURCES,
} from './frontend-patches.mjs';

const { region = 'cn', rest } = parseRegion(process.argv.slice(2));
if (rest.length || (process.env.WUWA_REGION && process.env.WUWA_REGION !== region)) throw new Error('构建选区冲突');
const config = buildConfig(region);
const { frontend: source, output } = config;
const global = region === 'global';
const contract = verifyContract({ region });
if (!contract.ok) throw new Error(contract.report);

const index = await readFile(path.join(source, 'index.html'), 'utf8');
const entry = index.match(/src="\.\/([^"]+\.js)"/)?.[1];
if (!entry) throw new Error('Original frontend entry module not found.');

const assets = await readdir(path.join(source, 'assets'));
const files = new Map(await Promise.all(
  assets.filter(name => name.endsWith('.js')).map(async name => [
    `assets/${name}`,
    await readFile(path.join(source, 'assets', name), 'utf8'),
  ]),
));
const styles = new Map(await Promise.all(
  assets.filter(name => name.endsWith('.css')).map(async name => [
    `assets/${name}`,
    await readFile(path.join(source, 'assets', name), 'utf8'),
  ]),
));
const petCursorTargets = [...styles].filter(([, content]) => PET_CURSOR_ANCHORS.every(anchor => content.includes(anchor)));
if (petCursorTargets.length !== 1) {
  throw new Error(`Expected one original dock pet stylesheet, found ${petCursorTargets.length}. Reconcile the Linux pet cursor fix before building.`);
}
const [[petCursorName, petCursorSource]] = petCursorTargets;
styles.set(petCursorName, patchPetCursor(petCursorSource));

const original = files.get(entry);
if (!original) throw new Error(`Frontend entry module ${entry} is missing.`);
verifySocketTarget(files.values(), config);
const withTitle = patchMainTitle(patchNetworkDiagnostics(patchUpdater(original), config), config.productName);
files.set(entry, patchCookieStorage(global ? withTitle : patchDomesticSdkUrls(withTitle)));

function patchOne(description, matches, patch) {
  const selected = [...files].filter(([name, content]) => matches(name, content));
  if (selected.length !== 1) {
    throw new Error(`Expected one original ${description}, found ${selected.length}. Reconcile the upstream version before building.`);
  }
  const [name, content] = selected[0];
  files.set(name, patch(content));
}

patchOne('modal event bridge', name => /\/modalBridge-[^/]+\.js$/.test(name), patchLoginReady);
patchOne('About view', (_, content) => content.includes('about_content') && content.includes('系统配置'), text => patchAbout(text, region));
patchOne('chest timer view', (_, content) => content.includes('function lo(){if(!S.isLoggedIn){Qt.value=0'), patchChestTimers);
if (global) patchOne('GLOBAL login', (_, content) => content.includes('function bindOverseasAuthDeepLink('), patchGlobalAuth);
else patchOne('login session restore', (_, content) => content.includes('function cn(e={}){return Z(),P("infoToken")?') && content.includes('根据 infoToken 恢复登录态失败'), patchSessionRestore);
patchOne('plugin process relaunch', (_, content) => content.includes(RELAUNCH_SOURCES[region]), text => patchRelaunch(text, region));

await rm(output, { recursive: true, force: true });
await mkdir(output, { recursive: true });
await cp(source, output, { recursive: true });
await writeFile(path.join(output, 'index.html'), global ? index : patchIndexLanguage(index));
for (const [name, content] of files) await writeFile(path.join(output, name), content);
for (const [name, content] of styles) await writeFile(path.join(output, name), content);
await writeFile(config.stamp, JSON.stringify(identity(config), null, 2) + '\n');
console.log(`Prepared official ${region} frontend at ${output}`);
