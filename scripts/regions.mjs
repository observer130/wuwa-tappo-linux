import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));

export function regionConfig(region = 'cn', projectRoot = root) {
  if (region !== 'cn' && region !== 'global') throw new Error('区域必须是 cn 或 global。');
  const cn = region === 'cn';
  const domain = `${cn ? 'mc' : 'wutheringwaves'}-wuwatappo.kurogames-global.com`;
  const latest = cn ? 'latest' : 'latest-global';
  const work = path.join(projectRoot, '.work', cn ? '' : region);
  const frontend = path.join(cn ? projectRoot : work, 'frontend');
  return {
    region, label: cn ? '国服' : '国际服',
    configUrl: `https://api-${domain}/api/common/activity-config`,
    assetsOrigin: `https://${domain}`,
    pointerUrl: `https://${domain}/app/json-host/${latest}_host.json`,
    manifestPath: `/app/version-json/${latest}.json`,
    environment: `${region}-${region}-prod`,
    lockPath: path.join(projectRoot, `upstream-${region}.json`),
    snapshotPath: path.join(projectRoot, 'tests', cn ? 'contracts.json' : 'contracts-global.json'),
    work, frontend, assetDirectory: path.join(frontend, 'assets'),
  };
}

export function parseRegion(args) {
  const rest = [...args];
  const index = rest.indexOf('--region');
  if (index < 0) return { rest };
  const [, region] = rest.splice(index, 2);
  if (!region || rest.includes('--region')) throw new Error('请用 --region 指定一个区域。');
  regionConfig(region);
  return { region, rest };
}

export function contractArguments(args) {
  const { region = 'cn', rest } = parseRegion(args);
  if (rest.length > 2 || rest.some(arg => arg.startsWith('--'))) {
    throw new Error('用法：[--region cn|global] [官方前端 assets 目录] [契约快照路径]');
  }
  const defaults = regionConfig(region);
  return {
    region,
    assetDirectory: rest[0] ? path.resolve(rest[0]) : defaults.assetDirectory,
    snapshotPath: rest[1] ? path.resolve(rest[1]) : defaults.snapshotPath,
  };
}

export function officialAssetUrl(value, region = 'cn') {
  const config = regionConfig(region);
  const url = new URL(value);
  if (url.protocol !== 'https:' || url.origin !== config.assetsOrigin || url.username || url.password || url.href !== value || value.includes('#')) {
    throw new Error(`资源地址必须来自${config.label}官方 HTTPS 域名。`);
  }
  return url.href;
}

export function validateManifestUrl(value, region) {
  const url = new URL(officialAssetUrl(value, region));
  if (url.pathname !== regionConfig(region).manifestPath || (url.search && !/^\?t=\d+$/.test(url.search))) {
    throw new Error('官方清单路径与区域不符。');
  }
  return url.href;
}

export function parseManifest(manifest, manifestUrl, region = 'cn') {
  validateManifestUrl(manifestUrl, region);
  const version = manifest?.version;
  if (typeof version !== 'string' || !/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error('官方版本号无效。');
  }
  const url = officialAssetUrl(manifest?.platforms?.['windows-x86_64']?.url, region);
  const { pathname, search } = new URL(url);
  if (!/^\/app\/[\w-]+\/[^/]+$/.test(pathname) || search ||
      pathname.split('/').at(-1) !== `WuwaTappo-${region}_${version}_x64-setup.exe`) {
    throw new Error(`官方清单必须提供与版本一致的${regionConfig(region).label}安装包。`);
  }
  const signature = manifest.platforms['windows-x86_64'].signature;
  if (typeof signature !== 'string' || !signature.trim()) throw new Error('官方清单缺少安装包签名。');
  return { schemaVersion: 1, region: region.toUpperCase(), version, manifestUrl, installer: { url, signature } };
}

export function validateLock(lock, region = 'cn') {
  regionConfig(region);
  if (lock?.schemaVersion !== 1 || lock.region !== region.toUpperCase()) throw new Error('资源锁必须是 schemaVersion 1 的对应区域配置。');
  parseManifest({ version: lock.version, platforms: { 'windows-x86_64': lock.installer } }, lock.manifestUrl, region);
  if (!/^[a-f0-9]{64}$/.test(lock.installer.sha256) || !Number.isSafeInteger(lock.installer.size) || lock.installer.size <= 0) {
    throw new Error('资源锁缺少有效的 SHA-256 或文件大小。');
  }
  return lock;
}
