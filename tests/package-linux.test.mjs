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
const version = '0.0.0-fixture';
const arch = spawnSync('uname', ['-m'], { encoding: 'utf8' }).stdout.trim();
const name = `wuwa-tappo-linux-${version}-${arch}`;

async function makeFixture({ release, bin, frontend = 'ready' } = {}) {
  const directory = await mkdtemp(path.join(os.tmpdir(), 'wuwa-package-'));
  const write = async (relative, content, mode) => {
    const file = path.join(directory, relative);
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, content, mode ? { mode } : undefined);
    return file;
  };

  await write('scripts/package-linux.sh', await readFile(script, 'utf8'), 0o755);
  await write('package.json', JSON.stringify({ version }));
  for (const file of ['run.sh', 'install.sh', 'LICENSE', 'README.md', 'upstream-cn.json']) {
    await write(file, `fixture ${file}\n`, file.endsWith('.sh') ? 0o755 : undefined);
  }
  await write('docs/building.md', '# fixture docs\n');
  await write('src-tauri/icons/128x128.png', 'fixture icon\n');

  if (frontend === 'ready') {
    await write('build/frontend/index.html', '<!doctype html>\n<script type="module" src="./assets/index-fixture.js"></script>\n');
    await write('build/frontend/assets/index-fixture.js', 'console.log("fixture frontend");\n');
  } else if (frontend === 'placeholder') {
    await write('build/frontend/index.html', '<!doctype html>\n<html lang="zh-CN"><head><meta charset="utf-8"><title>Wuwa Tappo CN Linux</title></head><body><p>Official frontend assets are not extracted.</p></body></html>\n');
  } else if (frontend === 'missing-entry') {
    await write('build/frontend/index.html', '<!doctype html>\n<script type="module" src="./assets/index-fixture.js"></script>\n');
  } else if (frontend !== 'missing') {
    throw new Error(`Unknown frontend fixture state: ${frontend}`);
  }

  if (release !== undefined) await write('src-tauri/target/release/wuwatappo-linux', release, 0o755);
  if (bin !== undefined) await write('bin/wuwatappo-linux', bin, 0o755);
  return directory;
}

function pack(directory) {
  return spawnSync('bash', [path.join(directory, 'scripts', 'package-linux.sh')], {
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
      'LICENSE', 'README.md', 'assets', 'bin', 'docs', 'install.sh', 'run.sh', 'upstream-cn.json',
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
