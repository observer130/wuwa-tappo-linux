import assert from 'node:assert/strict';
import test from 'node:test';
import { patchUpdater, UPDATE_SOURCE, UPDATE_INSTALL } from '../scripts/frontend-patches.mjs';

test('Linux updater keeps exit persistence and disconnect with a single native restart', () => {
  const source = UPDATE_SOURCE + UPDATE_INSTALL;
  const patched = patchUpdater(source);
  assert.ok(patched.includes('https://api.github.com/repos/observer130/wuwa-tappo-linux/releases/latest'));
  assert.ok(patched.endsWith('await requestPersistClicksBeforeExit(),await requestDisconnectSocketBeforeExit(),await s.install()'));
  assert.doesNotMatch(patched, /relaunch|resolveUpdaterLatestJsonUrl/);
  for (const anchor of [UPDATE_SOURCE, UPDATE_INSTALL]) {
    assert.throws(() => patchUpdater(anchor), /update flow changed/);
    assert.throws(() => patchUpdater(source + anchor), /update flow changed/);
  }
});
