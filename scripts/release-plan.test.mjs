import { test } from 'node:test';
import assert from 'node:assert/strict';
import { nextBetaVersion, latestBeta, stableFromBeta, workspaceVersion } from './release-plan.mjs';

test('workspace discovery ignores other version fields', () => {
  assert.equal(workspaceVersion('[workspace]\nmembers = []\n[workspace.package]\nversion = "0.2.0"\n[workspace.dependencies]\nversion = "9.0.0"\n'), '0.2.0');
});
test('beta numbering handles stable patch advancement and reserved numbers', () => {
  assert.equal(nextBetaVersion({ packageVersion: '0.1.0', tags: [] }), '0.1.0-beta.1');
  assert.equal(nextBetaVersion({ packageVersion: '0.1.0', tags: ['v0.2.0', 'v0.2.1-beta.2', 'v0.2.1-beta.10'] }), '0.2.1-beta.11');
  assert.equal(nextBetaVersion({ packageVersion: '1.0.0-beta.2', tags: ['v0.9.9', 'v1.0.0-beta.7'] }), '1.0.0-beta.8');
  assert.throws(() => nextBetaVersion({ packageVersion: 'oops', tags: [] }));
});
test('latest beta uses numeric ordering and excludes drafts and stable releases', () => {
  const release = (tagName, isDraft = false, isPrerelease = true) => ({ tagName, isDraft, isPrerelease });
  assert.equal(latestBeta([release('v0.1.0-beta.9'), release('v0.1.0-beta.10'), release('v0.2.0-beta.1', true), release('v0.2.0', false, false)]), 'v0.1.0-beta.10');
  assert.equal(latestBeta([]), undefined);
});
test('stable promotion accepts only a beta tag', () => {
  assert.equal(stableFromBeta('v1.2.3-beta.12'), '1.2.3');
  for (const tag of ['v1.2.3', '1.2.3-beta.1', 'v1.2.3-rc.1', '--help']) assert.throws(() => stableFromBeta(tag));
});

test('stamping synchronizes manifests and lockfile, and verification rejects a mismatch', async () => {
  const { mkdtempSync, cpSync, mkdirSync, readFileSync, writeFileSync, rmSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const { resolve } = await import('node:path');
  const { execFileSync } = await import('node:child_process');
  const root = resolve(import.meta.dirname, '..');
  const temporary = mkdtempSync(resolve(tmpdir(), 'marco-release-'));
  try {
    mkdirSync(resolve(temporary, 'scripts'));
    for (const script of ['release-plan.mjs', 'release-version.mjs']) cpSync(resolve(root, 'scripts', script), resolve(temporary, 'scripts', script));
    for (const path of ['Cargo.toml', 'Cargo.lock']) cpSync(resolve(root, path), resolve(temporary, path));
    for (const name of ['marco-app', 'marco-cli', 'marco-engine', 'marco-graph']) {
      mkdirSync(resolve(temporary, 'crates', name), { recursive: true });
      cpSync(resolve(root, 'crates', name, 'Cargo.toml'), resolve(temporary, 'crates', name, 'Cargo.toml'));
    }
    const config = resolve(temporary, 'crates/marco-app/tauri.conf.json');
    cpSync(resolve(root, 'crates/marco-app/tauri.conf.json'), config);
    const run = (...args) => execFileSync(process.execPath, [resolve(temporary, 'scripts/release-version.mjs'), ...args], { stdio: 'pipe' });
    for (const tag of ['v0.2.1-beta.12', 'v0.2.1']) {
      run('stamp', tag);
      run('verify', tag);
      assert.equal(JSON.parse(readFileSync(config)).version, tag.slice(1));
    }
    writeFileSync(config, JSON.stringify({ version: '9.0.0' }));
    assert.throws(() => run('verify', 'v0.2.1'));
    assert.throws(() => run('stamp', 'v0.2.1;echo BAD'));
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
});
