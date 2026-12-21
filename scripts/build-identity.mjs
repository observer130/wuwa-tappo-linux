import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { regionConfig, validateLock } from './regions.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const json = file => JSON.parse(fs.readFileSync(file, 'utf8'));
const iconNames = ['32x32.png', '128x128.png', '128x128@2x.png'];
const digest = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

export function buildConfig(region = 'cn') {
  const source = regionConfig(region);
  const global = region === 'global';
  const productName = `Wuwa Tappo ${region.toUpperCase()} Linux`;
  const identifier = `dev.w33d.wuwatappo.${region}.linux`;
  const binary = global ? 'wuwatappo-global-linux' : 'wuwatappo-linux';
  const stage = path.join(root, global ? 'build/global' : 'build');
  const target = path.join(root, 'src-tauri/target', global ? 'global' : '');
  const icons = path.join(root, global ? 'build/global/icons' : 'src-tauri/icons');
  const output = path.join(stage, 'frontend');
  const relative = file => path.relative(path.join(root, 'src-tauri'), file);
  const overlay = {
    identifier, productName, mainBinaryName: binary,
    build: { frontendDist: relative(output) },
    bundle: {
      icon: iconNames.map(name => relative(path.join(icons, name))),
      shortDescription: `${productName} desktop pet`,
      longDescription: `Community port of the ${productName} desktop pet with embedded official frontend.`,
    },
  };
  if (global) {
    overlay.app = { security: { capabilities: ['desktop', {
      identifier: 'global-auth', windows: ['main'], permissions: ['deep-link:allow-get-current'],
    }] } };
    overlay.bundle.linux = { deb: { files: {
      '/usr/share/applications/wuwa-tappo-global-auth.desktop': 'wuwa-tappo-global-auth.desktop',
    } } };
  }
  return { ...source, productName, identifier, binary, overlay, target, icons, output,
    stamp: path.join(stage, 'identity.json') };
}

// Bind the prepared files to both the upstream contract and the Linux release.
// Staging rejects links even though the upstream asset fingerprint ignores them.
function treeDigest(directory) {
  const hash = createHash('sha256');
  function walk(relative) {
    for (const name of fs.readdirSync(path.join(directory, relative)).sort()) {
      const key = path.join(relative, name);
      const file = path.join(directory, key);
      const stat = fs.lstatSync(file);
      if (stat.isDirectory()) walk(key);
      else if (stat.isFile()) hash.update(`${key}\0${digest(file)}\n`);
      else throw new Error(`Invalid staging entry: ${key}`);
    }
  }
  walk('');
  return hash.digest('hex');
}

export function identity(config) {
  const { region, identifier, binary, output, icons, lockPath, snapshotPath } = config;
  const lock = validateLock(json(lockPath), region);
  const { sourceApplication, runtimeConstants } = json(snapshotPath);
  const index = fs.readFileSync(path.join(output, 'index.html'), 'utf8');
  const entries = [...index.matchAll(/src="\.\/assets\/([^"/]+\.js)"/g)];
  if (sourceApplication.region !== lock.region || sourceApplication.version !== lock.version ||
      runtimeConstants.clickCacheEnvironment !== config.environment ||
      !/^[a-f0-9]{64}$/.test(sourceApplication.assetSha256) ||
      entries.length !== 1 || entries[0][1] !== sourceApplication.entryModule ||
      !fs.readFileSync(path.join(output, 'assets', sourceApplication.entryModule), 'utf8')
        .includes(`const APP_REGION="${lock.region}"`)) {
    throw new Error('官方前端尚未准备或区域、版本、入口不匹配。');
  }
  return {
    region, identifier, binary, version: json(path.join(root, 'package.json')).version,
    upstream: lock.version, assetSha256: sourceApplication.assetSha256,
    lockSha256: digest(lockPath), frontendSha256: treeDigest(output),
    iconsSha256: iconNames.map(name => digest(path.join(icons, name))),
  };
}

export function checkedIdentity(config) {
  const current = identity(config);
  if (!isDeepStrictEqual(current, json(config.stamp))) throw new Error('构建身份或资源已变化，请重新准备本区前端。');
  return current;
}

export function marker(info) {
  return `WUWA_BUILD_V1[${JSON.stringify(info)}]END_WUWA_BUILD`;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const config = buildConfig(process.env.WUWA_REGION);
  const { overlay, target, output, icons, stamp, region, lockPath, snapshotPath } = config;
  const supplied = JSON.parse(process.env.TAURI_CONFIG || '{}');
  if (!isDeepStrictEqual(supplied, {}) && !isDeepStrictEqual(supplied, overlay)) {
    throw new Error('TAURI_CONFIG conflicts with the selected region');
  }
  const out = process.env.OUT_DIR;
  if (!out.startsWith(target + '/') || (region === 'cn' && out.startsWith(buildConfig('global').target + '/'))) {
    throw new Error(`区域与 Cargo target 不匹配，预期 ${target}`);
  }
  const scaffold = !fs.existsSync(stamp) && region === 'cn' && process.env.PROFILE === 'debug'
    && fs.readFileSync(path.join(output, 'index.html'), 'utf8').includes('Official frontend assets are not extracted.');
  const info = scaffold ? { scaffold: true } : checkedIdentity(config);
  if (!scaffold && (info.version !== process.env.CARGO_PKG_VERSION ||
      info.version !== json(path.join(root, 'src-tauri/tauri.conf.json')).version)) {
    throw new Error('Linux version mismatch');
  }
  for (const file of [output, icons, stamp, lockPath, snapshotPath, path.join(root, 'package.json')]) {
    console.log(`cargo:rerun-if-changed=${file}`);
  }
  console.log(`cargo:rustc-env=WUWA_MARKER=${marker(info)}`);
  console.log(`cargo:rustc-env=WUWA_IDENTIFIER=${config.identifier}`);
  console.log(`cargo:rustc-env=WUWA_TITLE=${config.productName}`);
  console.log(`cargo:rustc-env=WUWA_REGION_NAME=${region.toUpperCase()}`);
  console.log(`cargo:rustc-env=WUWA_API_HOST=${new URL(config.configUrl).hostname}`);
  console.log(`cargo:rustc-env=WUWA_ASSET_HOST=${new URL(config.assetsOrigin).hostname}`);
  console.log(`cargo:rustc-env=WUWA_RESOURCE_URL=${config.pointerUrl}`);
  console.log(`cargo:rustc-env=WUWA_BINARY=${config.binary}`);
  console.log(`cargo:rustc-env=WUWA_TRAY_ICON=${icons}/128x128.png`);
  console.log(`cargo:rustc-env=TAURI_CONFIG=${JSON.stringify(overlay)}`);
}
