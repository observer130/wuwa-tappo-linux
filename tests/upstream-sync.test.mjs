import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { access, mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { assetsOrigin, compareUpstream, configUrl, discoverUpstream, officialAssetUrl, parseManifest, parseOptions, syncUpstream, validateLock, verifyInstaller } from '../scripts/sync-upstream.mjs';

const url = `${assetsOrigin}/app/release/WuwaTappo-cn_1.0.0_x64-setup.exe`;
const manifestUrl = `${assetsOrigin}/app/version-json/latest.json?t=1`;
const signature = 'fixture-public-installer-signature';
const manifest = { version: '1.0.0', platforms: { 'windows-x86_64': { url, signature } } };
const bytes = Buffer.from('fixture installer');
const lock = () => ({ ...parseManifest(manifest, manifestUrl), installer: { url, signature,
  size: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex') } });

test('accepts only exact official HTTPS origin and CN versioned installers', () => {
  assert.equal(officialAssetUrl(url), url);
  assert.equal(parseManifest(manifest, manifestUrl).region, 'CN');
  for (const invalid of [
    url.replace('https:', 'http:'), url.replace('kurogames-global.com', 'example.com'),
    url.replace('https://', 'https://user:password@'), `${url}#secret`,
    url.replace('.com/', '.com:8443/'),
  ]) assert.throws(() => officialAssetUrl(invalid));
  assert.throws(() => parseManifest({ ...manifest, platforms: { 'windows-x86_64': { url: url.replace('-cn_', '-global_') } } }, manifestUrl), /国服/);
  assert.throws(() => parseManifest({ ...manifest, version: '1.1.0' }, manifestUrl), /版本一致/);
  assert.throws(() => parseManifest({ ...manifest, version: '../1.0.0' }, manifestUrl), /版本号/);
  assert.throws(() => parseManifest({ ...manifest, platforms: {} }, manifestUrl));
  assert.throws(() => parseManifest({ ...manifest, platforms: { 'windows-x86_64': { url, signature: '' } } }, manifestUrl), /签名/);
});

test('lock requires CN identity, installer size and content digest', () => {
  assert.equal(validateLock(lock()).version, '1.0.0');
  for (const invalid of [
    { ...lock(), region: 'GLOBAL' }, { ...lock(), schemaVersion: 2 },
    { ...lock(), installer: { ...lock().installer, size: 0 } },
    { ...lock(), installer: { ...lock().installer, size: 1.5 } },
    { ...lock(), installer: { ...lock().installer, sha256: 'invalid' } },
  ]) assert.throws(() => validateLock(invalid));
});

test('installer validation detects truncation and same-size tampering', () => {
  assert.deepEqual(verifyInstaller(bytes, lock()), { size: bytes.length, sha256: lock().installer.sha256 });
  assert.throws(() => verifyInstaller(bytes.subarray(1), lock()), /大小不匹配/);
  assert.throws(() => verifyInstaller(Buffer.alloc(bytes.length), lock()), /SHA-256 不匹配/);
});

test('changed detection covers newer versions and republished installer URLs', () => {
  assert.deepEqual(compareUpstream(lock(), parseManifest(manifest, manifestUrl)), {
    changed: false, currentVersion: '1.0.0', latestVersion: '1.0.0', installerUrl: url,
  });
  const republished = parseManifest({ ...manifest, platforms: { 'windows-x86_64': { url: url.replace('/release/', '/new-release/'), signature } } }, manifestUrl);
  assert.equal(compareUpstream(lock(), republished).changed, true);
  const signedAgain = parseManifest({ ...manifest, platforms: { 'windows-x86_64': { url, signature: 'changed-signature' } } }, manifestUrl);
  assert.equal(compareUpstream(lock(), signedAgain).changed, true);
  const next = parseManifest({ version: '1.1.0', platforms: { 'windows-x86_64': { url: url.replace('1.0.0', '1.1.0'), signature } } }, manifestUrl);
  assert.equal(compareUpstream(lock(), next).latestVersion, '1.1.0');
  assert.equal(compareUpstream(lock(), next).changed, true);
});

test('discovery follows config, pointer, and manifest with redirects disabled', async () => {
  const requests = [];
  const responses = [{ code: 0, data: { assets_host: assetsOrigin } }, { url: manifestUrl }, manifest];
  const fetched = await discoverUpstream(async (input, options) => {
    requests.push(input);
    assert.equal(options.redirect, 'error');
    assert.ok(options.signal instanceof AbortSignal);
    return { ok: true, json: async () => responses.shift() };
  });
  assert.deepEqual(requests, [configUrl, `${assetsOrigin}/app/json-host/latest_host.json`, manifestUrl]);
  assert.equal(fetched.installer.url, url);
});

test('discovery rejects failures and untrusted manifest redirects before fetching them', async () => {
  await assert.rejects(discoverUpstream(async () => ({ ok: false, status: 503 })), /HTTP 503/);
  await assert.rejects(discoverUpstream(async () => ({ ok: true, json: async () => ({ code: 1 }) })), /配置无效/);
  await assert.rejects(discoverUpstream(async () => ({ ok: true, json: async () => ({ code: 0, data: { assets_host: 'https://example.com' } }) })), /官方/);
  const responses = [{ code: 0, data: { assets_host: assetsOrigin } }, { url: 'https://example.com/manifest.json' }];
  let count = 0;
  await assert.rejects(discoverUpstream(async () => { count += 1; return { ok: true, json: async () => responses.shift() }; }), /官方/);
  assert.equal(count, 2);
});

test('CLI keeps read-only check separate from downloads and extracts', () => {
  assert.deepEqual(parseOptions(['--check']), { check: true });
  assert.deepEqual(parseOptions(['--installer', '/tmp/source.exe', '--sevenzip', '/tmp/7zz']), {
    installer: '/tmp/source.exe', sevenzip: '/tmp/7zz',
  });
  assert.deepEqual(parseOptions(['--update-lock']), { updateLock: true });
  for (const args of [['--invalid'], ['--installer'], ['--sevenzip', '--check'], ['--check', '--update-lock'], ['--check', '--installer', '/tmp/source.exe'], ['--update-lock', '--installer', '/tmp/source.exe']]) {
    assert.throws(() => parseOptions(args));
  }
});

test('checked-in resource lock remains a valid pinned CN artifact', async () => {
  const current = JSON.parse(await readFile(new URL('../upstream-cn.json', import.meta.url), 'utf8'));
  assert.equal(validateLock(current).region, 'CN');
});

const baseFiles = { access, mkdir, mkdtemp, readFile, rename, rm, writeFile };
const sevenzip = '/bin/true';

function installerRelease(version, content, { signature: releaseSignature = signature, directory = 'release' } = {}) {
  const releaseUrl = `${assetsOrigin}/app/${directory}/WuwaTappo-cn_${version}_x64-setup.exe`;
  const releaseManifest = { version, platforms: { 'windows-x86_64': { url: releaseUrl, signature: releaseSignature } } };
  const parsed = parseManifest(releaseManifest, manifestUrl);
  const installer = Buffer.from(content);
  return {
    manifest: releaseManifest,
    bytes: installer,
    lock: { ...parsed, installer: { ...parsed.installer, size: installer.length, sha256: createHash('sha256').update(installer).digest('hex') } },
  };
}

function jsonResponse(value) {
  return { ok: true, status: 200, json: async () => structuredClone(value) };
}

function fakeFetch({ manifest: servedManifest, bytes: installerBytes }) {
  const installerUrl = servedManifest.platforms['windows-x86_64'].url;
  const installer = Buffer.from(installerBytes);
  return async (input, options) => {
    assert.equal(options.redirect, 'error');
    if (input === configUrl) return jsonResponse({ code: 0, data: { assets_host: assetsOrigin } });
    if (input === `${assetsOrigin}/app/json-host/latest_host.json`) return jsonResponse({ url: manifestUrl });
    if (input === manifestUrl) return jsonResponse(servedManifest);
    if (input === installerUrl) return {
      ok: true, status: 200,
      arrayBuffer: async () => installer.buffer.slice(installer.byteOffset, installer.byteOffset + installer.byteLength),
    };
    throw new Error(`unexpected fetch: ${input}`);
  };
}

async function makeProject() {
  const directory = await mkdtemp(path.join(tmpdir(), 'wuwa-upstream-sync-'));
  await mkdir(path.join(directory, 'frontend'), { recursive: true });
  await mkdir(path.join(directory, '.work'), { recursive: true });
  await writeFile(path.join(directory, 'frontend', 'index.html'), '<html>old frontend</html>\n');
  await writeFile(path.join(directory, 'upstream-cn.json'), `${JSON.stringify(lock(), null, 2)}\n`);
  await writeFile(path.join(directory, '.work', 'upstream-extraction.json'), '{"old":true}\n');
  return directory;
}

async function readProjectState(project) {
  return {
    frontend: await readFile(path.join(project, 'frontend', 'index.html'), 'utf8'),
    lock: await readFile(path.join(project, 'upstream-cn.json'), 'utf8'),
    report: await readFile(path.join(project, '.work', 'upstream-extraction.json'), 'utf8'),
  };
}

async function stagingDirectories(project) {
  return (await readdir(path.join(project, '.work')))
    .filter(name => name.startsWith('upstream-') && name !== 'upstream-extraction.json');
}

async function temporaryEntries(project) {
  return [
    ...(await readdir(project)).filter(name => name.endsWith('.tmp')),
    ...(await readdir(path.join(project, '.work'))).filter(name => name.endsWith('.tmp')),
  ];
}

function fakeExtractor(files = { 'index.html': '<html>new frontend</html>\n' }) {
  const calls = [];
  const extract = async ({ output }) => {
    calls.push(output);
    await mkdir(output, { recursive: true });
    let count = 0;
    for (const [name, content] of Object.entries(files)) {
      await mkdir(path.dirname(path.join(output, name)), { recursive: true });
      await writeFile(path.join(output, name), content);
      count += 1;
    }
    return JSON.stringify({ output, count, staticReferences: 0, assets: [] });
  };
  return { extract, calls };
}

test('sync update commits frontend, lock and report and cleans staging', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    const extractor = fakeExtractor({ 'index.html': '<html>next frontend</html>\n', 'assets/main.js': 'console.log(1);\n' });
    const renames = [];
    const files = {
      ...baseFiles,
      rename: async (from, to) => {
        renames.push({ from, to });
        return rename(from, to);
      },
    };
    const result = await syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract, files,
    });
    assert.equal(result.version, '1.1.0');
    assert.equal(result.files, 2);
    assert.equal(await readFile(path.join(project, 'frontend', 'index.html'), 'utf8'), '<html>next frontend</html>\n');
    assert.equal(await readFile(path.join(project, 'frontend', 'assets', 'main.js'), 'utf8'), 'console.log(1);\n');
    const updated = JSON.parse(await readFile(path.join(project, 'upstream-cn.json'), 'utf8'));
    assert.equal(updated.version, '1.1.0');
    assert.equal(updated.installer.url, next.lock.installer.url);
    assert.equal(updated.installer.signature, next.lock.installer.signature);
    assert.equal(updated.installer.sha256, next.lock.installer.sha256);
    assert.equal(updated.installer.size, next.bytes.length);
    assert.notEqual(await readFile(path.join(project, 'upstream-cn.json'), 'utf8'), old.lock);
    assert.deepEqual(JSON.parse(await readFile(path.join(project, '.work', 'upstream-extraction.json'), 'utf8')), {
      output: extractor.calls[0], count: 2, staticReferences: 0, assets: [],
    });
    const lockPath = path.join(project, 'upstream-cn.json');
    const lockReplacements = renames.filter(item => item.to === lockPath);
    assert.equal(lockReplacements.length, 1);
    assert.equal(path.dirname(lockReplacements[0].from), project);
    assert.match(path.basename(lockReplacements[0].from), /^\.upstream-cn\.json\..*\.tmp$/);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update allows same-version metadata changes when installer content matches', async () => {
  const project = await makeProject();
  try {
    const next = installerRelease('1.0.0', bytes, { signature: 'republished-signature', directory: 'republished' });
    assert.notEqual(next.lock.installer.url, lock().installer.url);
    assert.equal(next.lock.installer.sha256, lock().installer.sha256);
    const extractor = fakeExtractor();
    const result = await syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract,
    });
    assert.equal(result.version, '1.0.0');
    assert.equal(extractor.calls.length, 1);
    const updated = JSON.parse(await readFile(path.join(project, 'upstream-cn.json'), 'utf8'));
    assert.equal(updated.version, '1.0.0');
    assert.equal(updated.installer.url, next.lock.installer.url);
    assert.equal(updated.installer.signature, 'republished-signature');
    assert.equal(updated.installer.sha256, next.lock.installer.sha256);
    assert.equal(updated.installer.size, bytes.length);
    assert.equal(await readFile(path.join(project, 'frontend', 'index.html'), 'utf8'), '<html>new frontend</html>\n');
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update rejects same-version installer content changes before extracting', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const changed = installerRelease('1.0.0', 'changed content with a different size');
    const extractor = fakeExtractor();
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(changed), extract: extractor.extract,
    }), /同版本 1\.0\.0.*安装包内容.*不一致.*核对官方发布与版本号/);
    assert.equal(extractor.calls.length, 0);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual((await readdir(path.join(project, '.work'))).filter(name => name !== 'upstream-extraction.json'), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update rejects same-version installer content changes behind republished URL and signature', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const tampered = Buffer.alloc(bytes.length, 0x41);
    const changed = installerRelease('1.0.0', tampered, { signature: 'changed-signature', directory: 'new-release' });
    assert.notEqual(changed.lock.installer.url, lock().installer.url);
    assert.notEqual(changed.lock.installer.sha256, lock().installer.sha256);
    assert.equal(changed.bytes.length, bytes.length);
    const extractor = fakeExtractor();
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(changed), extract: extractor.extract,
    }), /同版本 1\.0\.0.*安装包内容.*不一致/);
    assert.equal(extractor.calls.length, 0);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update leaves old frontend, lock and report intact when extraction fails', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    let calls = 0;
    const extract = async () => {
      calls += 1;
      throw new Error('国服资源提取失败：injected');
    };
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract,
    }), /国服资源提取失败：injected/);
    assert.equal(calls, 1);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update restores the old frontend when the frontend switch fails', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    const extractor = fakeExtractor();
    const frontendPath = path.join(project, 'frontend');
    const files = {
      ...baseFiles,
      rename: async (from, to) => {
        if (to === frontendPath && path.basename(from) === 'frontend') throw new Error('injected frontend switch failure');
        return rename(from, to);
      },
    };
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract, files,
    }), /injected frontend switch failure/);
    assert.equal(extractor.calls.length, 1);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await readdir(frontendPath), ['index.html']);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update rolls back the frontend and report when the lock cannot be written', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    const extractor = fakeExtractor();
    const files = {
      ...baseFiles,
      writeFile: async (filename, data, options) => {
        if (path.basename(filename).startsWith('.upstream-cn.json.')) throw new Error('injected lock write failure');
        return writeFile(filename, data, options);
      },
    };
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract, files,
    }), /injected lock write failure/);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await readdir(path.join(project, 'frontend')), ['index.html']);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual((await readdir(project)).filter(name => name.startsWith('.upstream-cn.json.')), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update removes the lock temporary file when replacing the lock fails', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    const extractor = fakeExtractor();
    const lockPath = path.join(project, 'upstream-cn.json');
    const files = {
      ...baseFiles,
      rename: async (from, to) => {
        if (to === lockPath) throw new Error('injected lock rename failure');
        return rename(from, to);
      },
    };
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract, files,
    }), /injected lock rename failure/);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await readdir(path.join(project, 'frontend')), ['index.html']);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual((await readdir(project)).filter(name => name.startsWith('.upstream-cn.json.')), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update rolls back the frontend when the extraction report cannot be written', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    const extractor = fakeExtractor();
    const files = {
      ...baseFiles,
      writeFile: async (filename, data, options) => {
        if (path.basename(filename).startsWith('.upstream-extraction.json.')) throw new Error('injected report write failure');
        return writeFile(filename, data, options);
      },
    };
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract, files,
    }), /injected report write failure/);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await readdir(path.join(project, 'frontend')), ['index.html']);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync update retains recoverable backups when rollback itself fails', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const next = installerRelease('1.1.0', 'next installer bytes');
    const extractor = fakeExtractor();
    const frontendPath = path.join(project, 'frontend');
    const files = {
      ...baseFiles,
      writeFile: async (filename, data, options) => {
        if (path.basename(filename).startsWith('.upstream-extraction.json.')) throw new Error('injected report write failure');
        return writeFile(filename, data, options);
      },
      rename: async (from, to) => {
        if (to === frontendPath && path.basename(from) === 'previous-frontend') throw new Error('injected restore failure');
        return rename(from, to);
      },
    };
    let failure;
    await assert.rejects(syncUpstream({ updateLock: true, sevenzip }, project, {
      fetch: fakeFetch(next), extract: extractor.extract, files,
    }), error => { failure = error; return true; });
    assert.match(failure.message, /injected report write failure/);
    assert.match(failure.message, /回滚未完成/);
    assert.match(failure.message, /请手动恢复/);
    const staging = await stagingDirectories(project);
    assert.equal(staging.length, 1);
    const stagingPath = path.join(project, '.work', staging[0]);
    assert.ok(failure.message.includes(stagingPath));
    assert.equal(await readFile(path.join(stagingPath, 'previous-frontend', 'index.html'), 'utf8'), old.frontend);
    assert.equal(await readFile(path.join(stagingPath, 'previous-lock.json'), 'utf8'), old.lock);
    assert.equal(await readFile(path.join(stagingPath, 'previous-report.json'), 'utf8'), old.report);
    assert.equal(await readFile(path.join(stagingPath, 'failed-frontend', 'index.html'), 'utf8'), '<html>new frontend</html>\n');
    assert.equal(await readFile(path.join(project, 'upstream-cn.json'), 'utf8'), old.lock);
    assert.equal(await readFile(path.join(project, '.work', 'upstream-extraction.json'), 'utf8'), old.report);
    await assert.rejects(access(frontendPath), /ENOENT/);
  } finally { await rm(project, { recursive: true, force: true }); }
});

test('sync with a locked local installer restores the old frontend when the report fails', async () => {
  const project = await makeProject();
  try {
    const old = await readProjectState(project);
    const installer = path.join(project, 'locked-installer.exe');
    await writeFile(installer, bytes);
    const extractor = fakeExtractor();
    const files = {
      ...baseFiles,
      writeFile: async (filename, data, options) => {
        if (path.basename(filename).startsWith('.upstream-extraction.json.')) throw new Error('injected report write failure');
        return writeFile(filename, data, options);
      },
    };
    await assert.rejects(syncUpstream({ installer, sevenzip }, project, {
      extract: extractor.extract, files,
    }), /injected report write failure/);
    assert.equal(extractor.calls.length, 1);
    assert.deepEqual(await readProjectState(project), old);
    assert.deepEqual(await readdir(path.join(project, 'frontend')), ['index.html']);
    assert.deepEqual(await stagingDirectories(project), []);
    assert.deepEqual(await temporaryEntries(project), []);
  } finally { await rm(project, { recursive: true, force: true }); }
});

const globalOrigin = 'https://wutheringwaves-wuwatappo.kurogames-global.com';
const globalConfig = 'https://api-wutheringwaves-wuwatappo.kurogames-global.com/api/common/activity-config';
const globalPointer = globalOrigin + '/app/json-host/latest-global_host.json';
const globalManifestUrl = globalOrigin + '/app/version-json/latest-global.json?t=123';

function globalRelease(version) {
  const installer = { url: `${globalOrigin}/app/release/WuwaTappo-global_${version}_x64-setup.exe`, signature };
  return { version, platforms: { 'windows-x86_64': installer } };
}

test('GLOBAL discovery pins the full chain and rejects foreign sources before requesting them', async () => {
  const release = globalRelease('2.1.0');
  const config = { code: 0, data: { assets_host: globalOrigin } };
  const pointer = { url: globalManifestUrl };
  const discover = (...responses) => discoverUpstream(async (input, options) => {
    assert.equal(options.redirect, 'error');
    assert.ok(responses.length, 'unexpected additional request');
    return jsonResponse(responses.shift());
  }, 'global');
  const latest = await discover(config, pointer, release);
  assert.equal(latest.region, 'GLOBAL');
  assert.equal(latest.version, '2.1.0');
  await assert.rejects(discover({ code: 0, data: { assets_host: assetsOrigin } }), /资源根/);
  await assert.rejects(discover(config, { url: manifestUrl }), /官方/);
  await assert.rejects(discover(config, { url: globalManifestUrl.replace('latest-global', 'latest') }), /清单路径/);
  await assert.rejects(discover(config, pointer, manifest), /官方/);
  const wrongName = globalRelease('2.1.0');
  wrongName.platforms['windows-x86_64'].url = latest.installer.url.replace('-global_', '-cn_');
  await assert.rejects(discover(config, pointer, wrongName), /国际服/);
  await assert.rejects(discoverUpstream(async () => ({ ok: true, redirected: true }), 'global'), /重定向/);
  for (const args of [['--region'], ['--region', 'GLOBAL'], ['--region', '../cn'], ['--region', 'cn', '--region', 'global']]) {
    assert.throws(() => parseOptions(args));
  }
  assert.deepEqual(parseOptions(['--check', '--region', 'global']), { check: true, region: 'global' });
});

test('GLOBAL rejects wrong bytes and rolls back failed updates independently of CN', async t => {
  const project = await makeProject();
  t.after(() => rm(project, { recursive: true, force: true }));
  const cn = await readProjectState(project);
  const globalLock = parseManifest(globalRelease('2.0.0'), globalManifestUrl, 'global');
  Object.assign(globalLock.installer, { size: bytes.length, sha256: lock().installer.sha256 });
  const lockPath = path.join(project, 'upstream-global.json');
  const work = path.join(project, '.work/global');
  const index = path.join(work, 'frontend/index.html');
  const report = path.join(work, 'upstream-extraction.json');
  await mkdir(path.dirname(index), { recursive: true });
  await writeFile(index, 'old global');
  await writeFile(report, '{}');
  await writeFile(lockPath, JSON.stringify(globalLock));
  const options = { region: 'global', sevenzip };
  const extractor = fakeExtractor();
  const installer = path.join(project, 'wrong.exe');
  await writeFile(installer, Buffer.alloc(bytes.length));
  await assert.rejects(syncUpstream({ ...options, installer }, project, { extract: extractor.extract }), /SHA-256/);
  await assert.rejects(syncUpstream(options, project, {
    fetch: async (_, init) => {
      assert.equal(init.redirect, 'error');
      return { ok: true, redirected: true };
    },
  }), /重定向/);
  assert.equal(extractor.calls.length, 0);
  const release = globalRelease('2.1.0');
  const fetch = async (input, init) => {
    assert.equal(init.redirect, 'error');
    if (input === globalConfig) return jsonResponse({ code: 0, data: { assets_host: globalOrigin } });
    if (input === globalPointer) return jsonResponse({ url: globalManifestUrl });
    if (input === globalManifestUrl) return jsonResponse(release);
    assert.equal(input, release.platforms['windows-x86_64'].url);
    return { ok: true, arrayBuffer: async () => bytes };
  };
  const files = { ...baseFiles, async rename(from, to) {
    if (to === lockPath) throw new Error('injected GLOBAL lock failure');
    await rename(from, to);
  } };
  await assert.rejects(syncUpstream({ ...options, updateLock: true }, project, {
    fetch, files, extract: extractor.extract,
  }), /GLOBAL lock failure/);
  assert.equal(await readFile(index, 'utf8'), 'old global');
  assert.equal(await readFile(report, 'utf8'), '{}');
  assert.equal(await readFile(lockPath, 'utf8'), JSON.stringify(globalLock));
  assert.deepEqual(await readProjectState(project), cn);
  const result = await syncUpstream({ ...options, updateLock: true }, project, { fetch, extract: extractor.extract });
  assert.equal(result.version, '2.1.0');
  assert.equal(JSON.parse(await readFile(lockPath, 'utf8')).version, '2.1.0');
  assert.deepEqual(await readProjectState(project), cn);
});
