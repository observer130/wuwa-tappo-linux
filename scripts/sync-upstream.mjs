import { spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { access, mkdir, mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const fileOps = { access, mkdir, mkdtemp, readFile, rename, rm, writeFile };
export const configUrl = 'https://api-mc-wuwatappo.kurogames-global.com/api/common/activity-config';
export const assetsOrigin = 'https://mc-wuwatappo.kurogames-global.com';

export function officialAssetUrl(value) {
  const url = new URL(value);
  if (url.origin !== assetsOrigin || url.username || url.password || url.hash) {
    throw new Error('资源地址必须来自国服官方 HTTPS 域名。');
  }
  return url.href;
}

export function parseManifest(manifest, manifestUrl) {
  officialAssetUrl(manifestUrl);
  const version = manifest?.version;
  if (typeof version !== 'string' || !/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error('官方版本号无效。');
  }
  const url = officialAssetUrl(manifest?.platforms?.['windows-x86_64']?.url);
  if (new URL(url).pathname.split('/').at(-1) !== `WuwaTappo-cn_${version}_x64-setup.exe`) {
    throw new Error('官方清单必须提供与版本一致的国服安装包。');
  }
  const signature = manifest.platforms['windows-x86_64'].signature;
  if (typeof signature !== 'string' || !signature.trim()) throw new Error('官方清单缺少安装包签名。');
  return { schemaVersion: 1, region: 'CN', version, manifestUrl, installer: { url, signature } };
}

export function validateLock(lock) {
  if (lock?.schemaVersion !== 1 || lock.region !== 'CN') throw new Error('资源锁必须是 schemaVersion 1 的国服配置。');
  parseManifest({ version: lock.version, platforms: { 'windows-x86_64': lock.installer } }, lock.manifestUrl);
  if (!/^[a-f0-9]{64}$/.test(lock.installer.sha256) || !Number.isSafeInteger(lock.installer.size) || lock.installer.size <= 0) {
    throw new Error('资源锁缺少有效的 SHA-256 或文件大小。');
  }
  return lock;
}

export function verifyInstaller(bytes, lock) {
  validateLock(lock);
  if (bytes.length !== lock.installer.size) throw new Error('国服安装包大小不匹配，请重新下载锁定版本。');
  const sha256 = createHash('sha256').update(bytes).digest('hex');
  if (sha256 !== lock.installer.sha256) throw new Error('国服安装包 SHA-256 不匹配，已停止构建。');
  return { sha256, size: bytes.length };
}

export function compareUpstream(current, latest) {
  return {
    changed: current.version !== latest.version || current.installer.url !== latest.installer.url || current.installer.signature !== latest.installer.signature,
    currentVersion: current.version,
    latestVersion: latest.version,
    installerUrl: latest.installer.url,
  };
}

async function fetchJson(url, fetcher) {
  const response = await fetcher(url, { redirect: 'error', signal: AbortSignal.timeout(30_000) });
  if (!response.ok) throw new Error(`读取官方配置失败：HTTP ${response.status}`);
  return response.json();
}

export async function discoverUpstream(fetcher = fetch) {
  const config = await fetchJson(configUrl, fetcher);
  if (config.code !== 0 || typeof config.data?.assets_host !== 'string') throw new Error('国服活动配置无效。');
  const host = officialAssetUrl(config.data.assets_host);
  if (new URL(host).pathname !== '/') throw new Error('国服资源根地址无效。');
  const pointer = await fetchJson(new URL('/app/json-host/latest_host.json', host).href, fetcher);
  const manifestUrl = officialAssetUrl(pointer.url);
  return parseManifest(await fetchJson(manifestUrl, fetcher), manifestUrl);
}

async function exists(filename, files = fileOps) {
  try { await files.access(filename); return true; }
  catch (error) { if (error.code === 'ENOENT') return false; throw error; }
}

async function readReport(filename, files) {
  try { return { exists: true, content: await files.readFile(filename, 'utf8') }; }
  catch (error) { if (error.code === 'ENOENT') return { exists: false, content: null }; throw error; }
}

async function atomicWrite(filename, content, files) {
  const temporary = path.join(path.dirname(filename), `.${path.basename(filename)}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`);
  try {
    await files.writeFile(temporary, content);
    await files.rename(temporary, filename);
  } catch (error) {
    try { await files.rm(temporary, { force: true }); }
    catch (cleanupError) {
      throw new Error(`${error.message}；临时文件 ${temporary} 未能清理，请手动删除。`, { cause: error });
    }
    throw error;
  }
}

export function findSevenZip(explicit, environment = process.env) {
  for (const candidate of [explicit, environment.SEVENZIP, '7zz', '7z'].filter(Boolean)) {
    const probe = spawnSync(candidate, ['i'], { encoding: 'utf8', maxBuffer: 1024 * 1024 });
    if (!probe.error && probe.status === 0) return candidate;
    if (candidate === explicit || candidate === environment.SEVENZIP) throw new Error(`无法运行指定的 7-Zip：${candidate}`);
  }
  throw new Error('未找到 7-Zip。请先安装 7zip，或通过 --sevenzip /路径/7zz 指定。');
}

async function installerBytes(lock, options, work, files, fetcher) {
  if (options.installer) return { filename: path.resolve(options.installer), bytes: await files.readFile(options.installer) };
  const parts = new URL(lock.installer.url).pathname.split('/').filter(Boolean).map(encodeURIComponent);
  const filename = path.join(work, 'installers', ...parts);
  if (!options.updateLock && await exists(filename, files)) return { filename, bytes: await files.readFile(filename) };
  const response = await fetcher(lock.installer.url, { redirect: 'error', signal: AbortSignal.timeout(300_000) });
  if (!response.ok) throw new Error(`下载国服安装包失败：HTTP ${response.status}`);
  const bytes = Buffer.from(await response.arrayBuffer());
  return {
    filename,
    bytes,
    persist: async () => {
      await files.mkdir(path.dirname(filename), { recursive: true });
      await atomicWrite(filename, bytes, files);
    },
  };
}

async function extractInstallerAssets({ projectRoot, installer, sevenzip, output }) {
  const result = spawnSync(process.execPath, [path.join(projectRoot, 'scripts/extract-assets.mjs'),
    '--installer', installer, '--sevenzip', sevenzip, '--output', output], { encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`国服资源提取失败：${result.stderr.trim() || result.stdout.trim()}`);
  return result.stdout;
}

// `internals` exists for tests to replace the network, extractor and fs layer; the CLI never passes it.
export async function syncUpstream(options = {}, projectRoot = root, internals = {}) {
  const files = internals.files ?? fileOps;
  const fetcher = internals.fetch ?? fetch;
  const extract = internals.extract ?? extractInstallerAssets;
  const lockPath = path.join(projectRoot, 'upstream-cn.json');
  const currentText = await files.readFile(lockPath, 'utf8');
  const current = validateLock(JSON.parse(currentText));
  const latest = options.check || options.updateLock ? await discoverUpstream(fetcher) : current;
  const comparison = compareUpstream(current, latest);
  if (options.check) return comparison;
  const target = options.updateLock ? latest : current;
  const sevenzip = findSevenZip(options.sevenzip);
  const work = path.join(projectRoot, '.work');
  const installer = await installerBytes(target, options, work, files, fetcher);
  const { filename, bytes } = installer;
  let nextLock = target;
  if (options.updateLock) {
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    // A same-version download must not silently replace a previously pinned artifact,
    // even when the URL or signature was republished.
    if (target.version === current.version && (bytes.length !== current.installer.size || sha256 !== current.installer.sha256)) {
      throw new Error(`官方同版本 ${current.version} 的安装包内容与当前锁定值不一致：大小或 SHA-256 已变化；请核对官方发布与版本号后再决定是否更新。`);
    }
    nextLock = { ...target, installer: { ...target.installer, sha256, size: bytes.length } };
  }
  verifyInstaller(bytes, nextLock);
  if (installer.persist) await installer.persist();
  await files.mkdir(work, { recursive: true });
  const staging = await files.mkdtemp(path.join(work, 'upstream-'));
  const output = path.join(staging, 'frontend');
  const frontend = path.join(projectRoot, 'frontend');
  const backup = path.join(staging, 'previous-frontend');
  const reportPath = path.join(work, 'upstream-extraction.json');
  const lockText = options.updateLock ? `${JSON.stringify(nextLock, null, 2)}\n` : null;
  let keepStaging = false;
  try {
    const stdout = await extract({ projectRoot, installer: filename, sevenzip, output });
    const extracted = JSON.parse(stdout);
    const result = { ...comparison, version: target.version, region: target.region, files: extracted.count, staticReferences: extracted.staticReferences };
    const hadFrontend = await exists(frontend, files);
    const oldReport = await readReport(reportPath, files);
    // Keep copies of everything the commit replaces so a failed rollback or crash
    // still leaves a recoverable previous state in the staging directory.
    if (lockText !== null) await files.writeFile(path.join(staging, 'previous-lock.json'), currentText);
    if (oldReport.exists) await files.writeFile(path.join(staging, 'previous-report.json'), oldReport.content);
    let frontendMoved = false;
    let frontendSwitched = false;
    let reportReplaced = false;
    try {
      if (hadFrontend) {
        await files.rename(frontend, backup);
        frontendMoved = true;
      }
      await files.rename(output, frontend);
      frontendSwitched = true;
      await atomicWrite(reportPath, stdout, files);
      reportReplaced = true;
      if (lockText !== null) await atomicWrite(lockPath, lockText, files);
    } catch (error) {
      const failures = [];
      if (reportReplaced) {
        try {
          if (oldReport.exists) await atomicWrite(reportPath, oldReport.content, files);
          else await files.rm(reportPath, { force: true });
        } catch (restoreError) { failures.push(`恢复提取报告失败：${restoreError.message}`); }
      }
      try {
        if (frontendSwitched) {
          await files.rename(frontend, path.join(staging, 'failed-frontend'));
          if (hadFrontend) await files.rename(backup, frontend);
        } else if (frontendMoved) {
          await files.rename(backup, frontend);
        }
      } catch (restoreError) { failures.push(`恢复旧 frontend 失败：${restoreError.message}`); }
      if (failures.length) {
        keepStaging = true;
        throw new Error(`${error.message}；回滚未完成：${failures.join('；')}。旧 frontend、upstream-cn.json 与提取报告备份保留在 ${staging}，请手动恢复。`, { cause: error });
      }
      throw error;
    }
    return result;
  } finally {
    if (!keepStaging) await files.rm(staging, { recursive: true, force: true });
  }
}

export function parseOptions(args) {
  const options = {};
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === '--check') options.check = true;
    else if (arg === '--update-lock') options.updateLock = true;
    else if (arg === '--installer' || arg === '--sevenzip') {
      const value = args[++index];
      if (!value || value.startsWith('--')) throw new Error(`${arg} 需要路径。`);
      options[arg.slice(2)] = value;
    } else throw new Error(`未知参数：${arg}`);
  }
  if (options.check && (options.updateLock || options.installer || options.sevenzip)) throw new Error('--check 只检查版本，不能与下载或提取参数同时使用。');
  if (options.updateLock && options.installer) throw new Error('--update-lock 必须从官方地址下载，不能使用本地安装包。');
  return options;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  Promise.resolve().then(() => syncUpstream(parseOptions(process.argv.slice(2))))
    .then(result => console.log(JSON.stringify(result)))
    .catch(error => { console.error(error.message); process.exitCode = 1; });
}
