import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildConfig } from './build-identity.mjs';
import { parseRegion } from './regions.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const { region = 'cn', rest } = parseRegion(process.argv.slice(2));
const [action] = rest;
const config = buildConfig(region);
if (rest.length !== 1 || !['icons', 'build', 'dev', 'prepare'].includes(action)) throw new Error('Invalid build arguments');
if ((process.env.WUWA_REGION && process.env.WUWA_REGION !== region) || process.env.TAURI_CONFIG ||
    (process.env.CARGO_TARGET_DIR && path.resolve(process.env.CARGO_TARGET_DIR) !== config.target)) {
  throw new Error('构建选区与环境变量冲突。');
}
const env = { ...process.env, WUWA_REGION: region, CARGO_TARGET_DIR: config.target };
function run(...args) {
  const child = spawnSync(process.execPath, args, { env, cwd: root, stdio: 'inherit' });
  if (child.error) throw child.error;
  if (child.status !== 0) process.exit(child.status ?? 1);
}
const tauri = 'node_modules/@tauri-apps/cli/tauri.js';
run(tauri, 'icon', path.join(config.frontend, 'app-icon.png'), '--output', config.icons);
if (action !== 'icons') run('scripts/prepare-frontend.mjs', '--region', region);
if (action === 'dev' || action === 'build') {
  run(tauri, action, '--config', JSON.stringify(config.overlay),
    ...(action === 'build' ? ['--bundles', 'deb', '--', '--locked'] : []));
}
