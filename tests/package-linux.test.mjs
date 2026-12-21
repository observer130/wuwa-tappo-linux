import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { access, mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

const root = fileURLToPath(new URL('../', import.meta.url));
const script = path.join(root, 'scripts', 'package-linux.sh');
const version = '0.0.0-1';
const arch = spawnSync('uname', ['-m'], { encoding: 'utf8' }).stdout.trim();
const name = `wuwa-tappo-linux-cn-${version}-${arch}`;
const globalName = `wuwa-tappo-linux-global-${version}-${arch}`;

async function makeFixture({ release, bin, frontend = 'ready', region = 'cn', base } = {}) {
  const directory = base ?? await mkdtemp(path.join(os.tmpdir(), 'wuwa-package-'));
  const write = async (relative, content, mode) => {
    const file = path.join(directory, relative);
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, content, mode ? { mode } : undefined);
    return file;
  };

  await write('scripts/package-linux.sh', await readFile(script, 'utf8'), 0o755);
  for (const file of ['scripts/package-linux.mjs', 'scripts/regions.mjs', 'scripts/build-identity.mjs',
    'run.sh', 'install.sh', `upstream-${region}.json`]) {
    await write(file, await readFile(path.join(root, file), 'utf8'), file.endsWith('.sh') ? 0o755 : 0o644);
  }
  const { buildConfig, identity, marker } = await import(path.join(directory, 'scripts/build-identity.mjs'));
  const config = buildConfig(region);
  const local = file => path.relative(directory, file);
  const output = local(config.output);
  const lock = JSON.parse(await readFile(config.lockPath, 'utf8'));
  await write('package.json', JSON.stringify({ version }));
  await write(local(config.snapshotPath), JSON.stringify({
    sourceApplication: { region: lock.region, version: lock.version, assetSha256: 'a'.repeat(64), entryModule: 'index-fixture.js' },
    runtimeConstants: { clickCacheEnvironment: config.environment },
  }));
  for (const file of ['LICENSE', 'README.md', 'README.zh-CN.md', 'docs/architecture.md', 'docs/troubleshooting.md', 'docs/building.md']) await write(file, 'fixture docs');
  for (const icon of config.overlay.bundle.icon) await write(path.join('src-tauri', icon), 'fixture icon\n');
  if (frontend === 'ready' || frontend === 'missing-entry') {
    await write(output + '/index.html', '<script type="module" src="./assets/index-fixture.js"></script>');
    if (frontend === 'ready') {
      await write(output + '/assets/index-fixture.js', `const APP_REGION="${lock.region}";`);
      const info = identity(config);
      await write(local(config.stamp), JSON.stringify(info));
      if (release !== undefined) release += marker(info);
    }
  } else if (frontend === 'placeholder') {
    await write(output + '/index.html', '<p>Official frontend assets are not extracted.</p>');
  } else if (frontend !== 'missing') throw new Error('Unknown fixture');
  if (release !== undefined) await write(local(config.target) + '/release/' + config.binary, release, 0o755);
  if (bin !== undefined) await write('bin/wuwatappo-linux', bin, 0o755);
  return directory;
}

function pack(directory, ...args) {
  return spawnSync('bash', [path.join(directory, 'scripts', 'package-linux.sh'), ...args], {
    cwd: directory,
    encoding: 'utf8',
  });
}

test('packages the fresh Cargo release binary instead of a stale bin copy', async () => {
  const fixture = await makeFixture({
    release: '#!/bin/sh\necho fresh-release-build\n',
    bin: '#!/bin/sh\necho stale-historical-bin\n',
  });
  try {
    const result = pack(fixture);
    assert.equal(result.status, 0, result.stderr);

    const dist = path.join(fixture, 'dist');
    const tarball = path.join(dist, `${name}.tar.gz`);
    assert.deepEqual((await readdir(dist)).sort(), [`${name}.tar.gz`, `${name}.tar.gz.sha256`]);
    const digest = createHash('sha256').update(await readFile(tarball)).digest('hex');
    assert.equal(await readFile(`${tarball}.sha256`, 'utf8'), `${digest}  ${name}.tar.gz\n`);
    assert.match(result.stdout, new RegExp(`已生成 dist/${name}\\.tar\\.gz`));
    assert.ok(result.stdout.includes(digest));

    const extracted = path.join(fixture, 'extracted');
    await mkdir(extracted);
    const untar = spawnSync('tar', ['-xzf', tarball, '-C', extracted], { encoding: 'utf8' });
    assert.equal(untar.status, 0, untar.stderr);

    const packageRoot = path.join(extracted, name);
    assert.deepEqual((await readdir(packageRoot)).sort(), [
      'LICENSE', 'README.md', 'README.zh-CN.md', 'assets', 'bin', 'docs', 'install.sh', 'run.sh', 'upstream-cn.json',
    ]);
    const packaged = await readFile(path.join(packageRoot, 'bin/wuwatappo-linux'), 'utf8');
    assert.match(packaged, /fresh-release-build/);
    assert.doesNotMatch(packaged, /stale-historical-bin/);
    assert.equal((await stat(path.join(packageRoot, 'bin/wuwatappo-linux'))).mode & 0o777, 0o755);
    assert.equal(await readFile(path.join(packageRoot, 'assets/icon.png'), 'utf8'), 'fixture icon\n');
    for (const file of ['run.sh', 'install.sh', 'LICENSE', 'README.md', 'upstream-cn.json', 'docs/building.md']) {
      await access(path.join(packageRoot, file));
    }
    await assert.rejects(access(path.join(dist, name)), /ENOENT/);
  } finally {
    await rm(fixture, { recursive: true, force: true });
  }
});

test('rejects a historical bin when the fresh release build is missing', async () => {
  const fixture = await makeFixture({ bin: '#!/bin/sh\necho stale-historical-bin\n' });
  try {
    const result = pack(fixture);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /没有可打包的 release 二进制/);
    assert.match(result.stderr, /拒绝回退到历史副本 bin\/wuwatappo-linux/);
    await assert.rejects(access(path.join(fixture, 'dist')), /ENOENT/);
  } finally {
    await rm(fixture, { recursive: true, force: true });
  }
});

test('reports a missing release binary when no bin copy exists either', async () => {
  const fixture = await makeFixture();
  try {
    const result = pack(fixture);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /没有可打包的 release 二进制/);
    assert.doesNotMatch(result.stderr, /拒绝回退到历史副本/);
    await assert.rejects(access(path.join(fixture, 'dist')), /ENOENT/);
  } finally {
    await rm(fixture, { recursive: true, force: true });
  }
});

test('refuses to package when the official frontend is not prepared', async () => {
  for (const state of ['placeholder', 'missing-entry', 'missing']) {
    const fixture = await makeFixture({ release: 'fresh-release-build\n', frontend: state });
    try {
      const result = pack(fixture);
      assert.notEqual(result.status, 0, state);
      assert.match(result.stderr, /官方前端尚未准备/, state);
      await assert.rejects(access(path.join(fixture, 'dist')), /ENOENT/, state);
    } finally {
      await rm(fixture, { recursive: true, force: true });
    }
  }
});

test('package entry rejects unsupported regions instead of silently packaging CN', async t => {
  const fixture = await makeFixture({ release: 'fixture release' });
  t.after(() => rm(fixture, { recursive: true, force: true }));
  for (const region of ['global', 'unknown']) {
    const result = pack(fixture, '--region', region);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /没有可打包的 release 二进制|区域必须是/);
  }
  await assert.rejects(access(path.join(fixture, 'dist')), /ENOENT/);
  assert.equal(pack(fixture, '--region', 'cn').status, 0);
});

test('GLOBAL package carries only its own lock, executable and pinned launchers', async t => {
  const fixture = await makeFixture({ release: 'global build', region: 'global' });
  t.after(() => rm(fixture, { recursive: true, force: true }));
  const result = pack(fixture, '--region', 'global');
  assert.equal(result.status, 0, result.stderr);
  const unpack = spawnSync('tar', ['-xzf', `dist/${globalName}.tar.gz`], { cwd: fixture });
  assert.equal(unpack.status, 0);
  const dir = path.join(fixture, globalName);
  await access(path.join(dir, 'bin/wuwatappo-global-linux'));
  await access(path.join(dir, 'upstream-global.json'));
  await assert.rejects(access(path.join(dir, 'upstream-cn.json')), /ENOENT/);
  for (const script of ['run.sh', 'install.sh']) {
    assert.match(await readFile(path.join(dir, script), 'utf8'), /^REGION=global$/m);
  }
});

test('packaging rejects swapped binaries and modified staging', async t => {
  const cn = await makeFixture({ release: 'cn' });
  const global = await makeFixture({ release: 'global', region: 'global' });
  for (const dir of [cn, global]) t.after(() => rm(dir, { recursive: true, force: true }));
  const bin = path.join(cn, 'src-tauri/target/release/wuwatappo-linux');
  await writeFile(bin, await readFile(path.join(global, 'src-tauri/target/global/release/wuwatappo-global-linux')));
  assert.match(pack(cn).stderr, /二进制身份/);
  await writeFile(path.join(global, 'build/global/frontend/assets/extra.css'), 'body{}');
  assert.match(pack(global, '--region', 'global').stderr, /构建身份/);
});

test('paired packaging isolates attempts and rejects stale versions or a failed second package', async t => {
  const dir = await makeFixture({ release: 'cn' });
  t.after(() => rm(dir, { recursive: true, force: true }));
  await makeFixture({ base: dir, release: 'global', region: 'global' });
  const write = (file, data) => writeFile(path.join(dir, file), data);
  await write('package-lock.json', JSON.stringify({ version, packages: { '': { version } } }));
  await write('src-tauri/tauri.conf.json', JSON.stringify({ version }));
  const manifest = `name = "wuwatappo-linux"\nversion = "${version}"\n`;
  await write('src-tauri/Cargo.toml', '[package]\n' + manifest);
  await write('src-tauri/Cargo.lock', '[[package]]\n' + manifest);
  await write('docs/private.txt', 'must stay local');
  await write('docs/maintainer-only.md', 'maintainer notes');
  const dist = path.join(dir, 'dist');
  await mkdir(dist);
  await write(`dist/${name}.tar.gz`, 'previous release');
  const result = pack(dir, '--both');
  assert.equal(result.status, 0, result.stderr);
  const pair = (await readdir(dist)).find(file => file.startsWith('v' + version + '-'));
  const output = path.join(dist, pair);
  const archives = [name, globalName].map(n => n + '.tar.gz');
  assert.deepEqual((await readdir(output)).sort(), archives.flatMap(a => [a, a + '.sha256']).sort());
  for (const archive of archives) {
    assert.equal(spawnSync('sha256sum', ['-c', archive + '.sha256'], { cwd: output }).status, 0);
    const listing = spawnSync('tar', ['-tzf', archive], { cwd: output, encoding: 'utf8' });
    assert.equal(listing.status, 0);
    assert.match(listing.stdout, /README\.zh-CN\.md/);
    assert.doesNotMatch(listing.stdout, /private\.txt|maintainer-only/);
  }
  const before = await readdir(dist);
  await write('src-tauri/tauri.conf.json', JSON.stringify({ version: '0.0.0-2' }));
  assert.match(pack(dir, '--both').stderr, /same Linux version/);
  await write('src-tauri/tauri.conf.json', JSON.stringify({ version }));
  await write('src-tauri/target/global/release/wuwatappo-global-linux', 'stale');
  assert.match(pack(dir, '--both').stderr, /二进制身份/);
  assert.deepEqual(await readdir(dist), before);
  assert.equal(await readFile(path.join(dist, name + '.tar.gz'), 'utf8'), 'previous release');
});
