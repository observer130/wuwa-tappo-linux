import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { buildConfig, checkedIdentity, marker } from './build-identity.mjs';
import { parseRegion } from './regions.mjs';

const { region = 'cn', rest } = parseRegion(process.argv.slice(2));
if (rest.length || (process.env.WUWA_REGION && process.env.WUWA_REGION !== region)) {
  throw new Error('打包选区冲突');
}
const config = buildConfig(region);
const { target, binary, lockPath, icons, output } = config;
const bin = path.join(target, 'release', binary);
try {
  fs.accessSync(bin, fs.constants.X_OK);
} catch {
  console.error(`没有可打包的 release 二进制：${bin}。请先执行 npm run build -- --region ${region}。`);
  if (fs.existsSync(`bin/${binary}`)) console.error(`拒绝回退到历史副本 bin/${binary}`);
  process.exit(1);
}
if (!fs.existsSync(path.join(output, 'index.html')) || !fs.existsSync(config.stamp)) {
  throw new Error('官方前端尚未准备，请先执行 npm run prepare:frontend。');
}
const info = checkedIdentity(config);
const name = `wuwa-tappo-linux-${region === 'cn' ? '' : 'global-'}${info.version}-${process.arch === 'x64' ? 'x86_64' : process.arch}`;
fs.mkdirSync('dist', { recursive: true });
const temp = fs.mkdtempSync('dist/.package-');
const out = path.join(temp, name);
try {
  fs.mkdirSync(path.join(out, 'bin'), { recursive: true });
  fs.mkdirSync(path.join(out, 'assets'));
  const packaged = path.join(out, 'bin', binary);
  fs.copyFileSync(bin, packaged);
  // Inspect the staged bytes without executing a potentially stale application.
  const bytes = fs.readFileSync(packaged);
  const start = bytes.indexOf('WUWA_BUILD_V1[');
  if (start < 0 || bytes.indexOf(marker(info)) !== start || bytes.indexOf('WUWA_BUILD_V1[', start + 1) >= 0) {
    throw new Error('二进制身份与所选区域、版本或前端指纹不匹配。');
  }
  fs.chmodSync(packaged, 0o755);
  for (const file of ['LICENSE', 'README.md', lockPath]) {
    fs.copyFileSync(file, path.join(out, path.basename(file)));
  }
  for (const script of ['run.sh', 'install.sh']) {
    const source = fs.readFileSync(script, 'utf8');
    if (source.split('\nREGION=source\n').length !== 2) throw new Error(`Missing region in ${script}`);
    fs.writeFileSync(path.join(out, script), source.replace('\nREGION=source\n', `\nREGION=${region}\n`), { mode: 0o755 });
  }
  fs.cpSync('docs', path.join(out, 'docs'), {
    recursive: true, filter: file => path.basename(file) !== 'GLOBAL_PORT.md',
  });
  fs.copyFileSync(path.join(icons, '128x128.png'), path.join(out, 'assets/icon.png'));
  const archive = name + '.tar.gz';
  execFileSync('tar', ['--sort=name', '--owner=0', '--group=0', '--numeric-owner',
    '-czf', path.join(temp, archive), '-C', temp, name]);
  const checksum = execFileSync('sha256sum', [archive], { cwd: temp, encoding: 'utf8' });
  fs.writeFileSync(path.join(temp, archive + '.sha256'), checksum);
  for (const file of [archive, archive + '.sha256']) fs.renameSync(path.join(temp, file), path.join('dist', file));
  console.log(`已生成 dist/${archive}\n校验和：${checksum.trim()}`);
} finally {
  fs.rmSync(temp, { recursive: true, force: true });
}
