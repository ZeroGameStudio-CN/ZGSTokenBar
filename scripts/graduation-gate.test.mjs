import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import {
  acquireCacheLock,
  parseGateOptions,
  resolveReuseCacheDir,
} from './graduation-gate.mjs';

function runGateCli(args, extraEnv = {}) {
  const env = { ...process.env, ...extraEnv };
  if (!('ZTB_REQUIRE_SIGNATURE' in extraEnv)) {
    delete env.ZTB_REQUIRE_SIGNATURE;
  }
  return spawnSync(process.execPath, ['scripts/graduation-gate.mjs', ...args], {
    encoding: 'utf8',
    env,
  });
}

test('parseGateOptions enforces strict capture flag precedence and valid mode combinations', () => {
  const defaultOpts = parseGateOptions([], {});
  assert.equal(defaultOpts.ok, true);
  assert.equal(defaultOpts.mode, 'all');
  assert.equal(defaultOpts.smokeCaptures, true);

  const explicitSmoke = parseGateOptions(['--smoke'], {});
  assert.equal(explicitSmoke.ok, true);
  assert.equal(explicitSmoke.smokeCaptures, true);

  const fullCaptures = parseGateOptions(['--full-captures'], {});
  assert.equal(fullCaptures.ok, true);
  assert.equal(fullCaptures.smokeCaptures, false);

  const signedRelease = parseGateOptions([], { ZTB_REQUIRE_SIGNATURE: '1' });
  assert.equal(signedRelease.ok, true);
  assert.equal(signedRelease.smokeCaptures, false);

  const testsFull = parseGateOptions(['--mode=tests', '--full-captures'], {});
  assert.equal(testsFull.ok, true);
  assert.equal(testsFull.runTests, true);
  assert.equal(testsFull.runPackage, false);
  assert.equal(testsFull.smokeCaptures, false);

  const invalidMode = parseGateOptions(['--mode=unknown'], {});
  assert.equal(invalidMode.ok, false);
  assert.equal(invalidMode.exitCode, 1);

  const smokeAndFull = parseGateOptions(['--full-captures', '--smoke'], {});
  assert.equal(smokeAndFull.ok, false);
  assert.equal(smokeAndFull.exitCode, 2);

  const smokeAndSigned = parseGateOptions(['--smoke'], { ZTB_REQUIRE_SIGNATURE: '1' });
  assert.equal(smokeAndSigned.ok, false);
  assert.equal(smokeAndSigned.exitCode, 2);

  const packageAndFull = parseGateOptions(['--mode=package', '--full-captures'], {});
  assert.equal(packageAndFull.ok, false);
  assert.equal(packageAndFull.exitCode, 2);
});

test('graduation-gate CLI fails closed with exit code 2 on conflicting capture flags', () => {
  const smokeFull = runGateCli(['--full-captures', '--smoke']);
  assert.equal(smokeFull.status, 2);
  assert.match(smokeFull.stderr, /--smoke.*--full-captures/i);

  const smokeSigned = runGateCli(['--smoke'], { ZTB_REQUIRE_SIGNATURE: '1' });
  assert.equal(smokeSigned.status, 2);
  assert.match(smokeSigned.stderr, /ZTB_REQUIRE_SIGNATURE=1/i);

  const packageFull = runGateCli(['--mode=package', '--full-captures']);
  assert.equal(packageFull.status, 2);
  assert.match(packageFull.stderr, /--full-captures requires --mode=all or --mode=tests/i);
});

test('resolveReuseCacheDir isolates cache directories per worktree path', () => {
  const fakeTmp = path.join(os.tmpdir(), 'ztb-cache-unit');
  const dirA = resolveReuseCacheDir(path.join(fakeTmp, 'wt-alpha'), fakeTmp);
  const dirB = resolveReuseCacheDir(path.join(fakeTmp, 'wt-beta'), fakeTmp);
  const dirAUpper = resolveReuseCacheDir(path.join(fakeTmp, 'WT-ALPHA') + path.sep, fakeTmp);

  assert.notEqual(dirA, dirB);
  assert.equal(dirA, dirAUpper);
  assert.match(path.basename(dirA), /^zgstokenbar-verify-cache-[0-9a-f]{12}$/);
  assert.match(path.basename(dirB), /^zgstokenbar-verify-cache-[0-9a-f]{12}$/);
});

test('acquireCacheLock rejects concurrent active locks and recovers stale locks', () => {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-lock-test-'));
  try {
    const cacheDir = path.join(tempRoot, 'cache');
    const first = acquireCacheLock(cacheDir, { repoRoot: tempRoot });
    try {
      assert.equal(fs.existsSync(first.lockPath), true);
      assert.throws(
        () => acquireCacheLock(cacheDir, { repoRoot: tempRoot }),
        error => error?.code === 'ECACHELOCKED' && /active PID/i.test(error.message),
      );
    } finally {
      first.release();
    }
    assert.equal(fs.existsSync(first.lockPath), false);

    // Re-acquisition succeeds cleanly after release.
    const second = acquireCacheLock(cacheDir, { repoRoot: tempRoot });
    second.release();
    assert.equal(fs.existsSync(second.lockPath), false);

    // A stale lock left by a dead PID is reclaimed automatically.
    const staleLockPath = path.join(cacheDir, 'cache.lock');
    fs.writeFileSync(staleLockPath, JSON.stringify({
      pid: 99999999,
      token: 'stale-token',
      repoRoot: tempRoot,
      createdAt: '2026-01-01T00:00:00.000Z',
    }), 'utf8');
    const recovered = acquireCacheLock(cacheDir, {
      repoRoot: tempRoot,
      isAlive: pid => pid === process.pid,
    });
    try {
      assert.equal(fs.existsSync(recovered.lockPath), true);
      const metadata = JSON.parse(fs.readFileSync(recovered.lockPath, 'utf8'));
      assert.equal(metadata.pid, process.pid);
    } finally {
      recovered.release();
    }
    assert.equal(fs.existsSync(staleLockPath), false);
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test('graduation-gate CLI fails closed with exit code 2 when --reuse-cache lock is held', () => {
  const repoRoot = process.cwd();
  const cacheDir = resolveReuseCacheDir(repoRoot);
  const existedBefore = fs.existsSync(cacheDir);
  let ownedLock = null;
  try {
    ownedLock = acquireCacheLock(cacheDir, { repoRoot });
  } catch (error) {
    if (error?.code !== 'ECACHELOCKED') throw error;
  }
  try {
    const result = runGateCli(['--mode=tests', '--reuse-cache']);
    assert.equal(result.status, 2);
    assert.match(result.stderr, /already locked by active PID/i);
  } finally {
    ownedLock?.release();
    if (!existedBefore && ownedLock) {
      fs.rmSync(cacheDir, { recursive: true, force: true });
    }
  }
});
