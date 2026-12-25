import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const config = path.join(process.env.XDG_CONFIG_HOME || path.join(os.homedir(), '.config'), 'wuwa-tappo-linux');
const secret = path.join(config, 'release-ed25519.pem');
const pinned = fileURLToPath(new URL('../src-tauri/update.pub', import.meta.url));

function publicKey(key) {
  const jwk = createPublicKey(key).export({ format: 'jwk' });
  if (jwk.crv !== 'Ed25519') throw new Error('Expected Ed25519');
  return Buffer.from(jwk.x, 'base64url').toString('base64');
}

function generate() {
  if (fs.existsSync(pinned)) throw new Error('A release public key already exists');
  fs.mkdirSync(config, { recursive: true, mode: 0o700 });
  const { privateKey } = generateKeyPairSync('ed25519');
  fs.writeFileSync(secret, privateKey.export({ type: 'pkcs8', format: 'pem' }), { flag: 'wx', mode: 0o600 });
  fs.writeFileSync(pinned, publicKey(privateKey) + '\n', { flag: 'wx' });
  console.log('Back up the release key securely:', secret);
}

function signPair(pair) {
  const stat = fs.lstatSync(secret);
  if (!stat.isFile() || stat.uid !== process.getuid() || (stat.mode & 0o077)) throw new Error('Insecure release key');
  const key = createPrivateKey(fs.readFileSync(secret));
  if (publicKey(key) !== fs.readFileSync(pinned, 'utf8').trim()) throw new Error('Release key mismatch');
  const version = JSON.parse(fs.readFileSync('package.json')).version;
  if (!/^\d+\.\d+\.\d+-\d+$/.test(version)) throw new Error('Invalid Linux version');
  const file = 'dist/RELEASE_NOTES-v' + version + '.md';
  const notes = fs.readFileSync(file, 'utf8').replaceAll('\r\n', '\n').trim();
  if (!notes || notes.includes('<!-- wuwa-')) throw new Error('Expected unsigned release notes');
  const signatures = ['cn', 'global'].map(region => {
    const name = 'wuwa-tappo-linux-' + region + '-' + version + '-x86_64.tar.gz';
    const archive = path.join(pair, name);
    const bytes = fs.readFileSync(archive);
    const digest = createHash('sha256').update(bytes).digest('hex');
    if (fs.readFileSync(archive + '.sha256', 'utf8').trim() !== digest + '  ' + name) throw new Error('Checksum mismatch');
    const message = [name, bytes.length, digest, notes].join('\n');
    return '<!-- wuwa-' + region + ' ' + sign(null, Buffer.from(message), key).toString('base64') + ' -->';
  });
  fs.writeFileSync(file, [notes, '', ...signatures, ''].join('\n'));
}

const [action, pair, ...extra] = process.argv.slice(2);
if (action === 'generate' && !pair) generate();
else if (action === 'sign' && pair && !extra.length) signPair(pair);
else throw new Error('Usage: node scripts/sign-update.mjs generate | sign <pair-directory>');
