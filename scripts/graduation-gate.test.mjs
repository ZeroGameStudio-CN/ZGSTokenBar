import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';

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

test('resolveReuseCacheDir isolates cache directories per worktree path and respects platform case sensitivity', () => {
  const fakeTmp = path.join(os.tmpdir(), 'ztb-cache-unit');
  const dirA = resolveReuseCacheDir(path.join(fakeTmp, 'wt-alpha'), fakeTmp, { platform: 'win32' });
  const dirB = resolveReuseCacheDir(path.join(fakeTmp, 'wt-beta'), fakeTmp, { platform: 'win32' });
  const dirAUpperWin = resolveReuseCacheDir(path.join(fakeTmp, 'WT-ALPHA') + path.sep, fakeTmp, { platform: 'win32' });
  const dirLinuxLower = resolveReuseCacheDir(path.join(fakeTmp, 'repo'), fakeTmp, { platform: 'linux' });
  const dirLinuxUpper = resolveReuseCacheDir(path.join(fakeTmp, 'Repo'), fakeTmp, { platform: 'linux' });

  assert.notEqual(dirA, dirB);
  assert.equal(dirA, dirAUpperWin);
  assert.notEqual(dirLinuxLower, dirLinuxUpper);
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

    // Corrupt / empty lock fails closed (never auto-unlinked even after arbitrary delay).
    fs.writeFileSync(staleLockPath, '', 'utf8');
    assert.throws(
      () => acquireCacheLock(cacheDir, { repoRoot: tempRoot, now: () => Date.now() + 60_000 }),
      error => error?.code === 'ECACHELOCKED' && /unreadable or corrupt/i.test(error.message),
    );
    assert.equal(fs.existsSync(staleLockPath), true);
    fs.unlinkSync(staleLockPath);

    // release() never deletes an unparseable or replaced lock file it does not own.
    const guarded = acquireCacheLock(cacheDir, { repoRoot: tempRoot });
    fs.writeFileSync(guarded.lockPath, '{corrupt', 'utf8');
    guarded.release();
    assert.equal(fs.existsSync(guarded.lockPath), true);
    fs.unlinkSync(guarded.lockPath);
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test('two concurrent processes reclaiming the same stale lock allow at most one holder', async () => {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-lock-race-'));
  try {
    const cacheDir = path.join(tempRoot, 'cache');
    fs.mkdirSync(cacheDir, { recursive: true });
    const lockPath = path.join(cacheDir, 'cache.lock');
    const gateModuleUrl = pathToFileURL(path.resolve('scripts/graduation-gate.mjs')).href;
    const workerScript = `
      import { acquireCacheLock } from ${JSON.stringify(gateModuleUrl)};
      const cacheDir = process.argv[1];
      const repoRoot = process.argv[2];
      const startAt = Number(process.argv[3]);
      while (Date.now() < startAt) {}
      try {
        const handle = acquireCacheLock(cacheDir, { repoRoot });
        await new Promise(r => setTimeout(r, 250));
        handle.release();
        process.stdout.write('ACQUIRED\\n');
        process.exit(0);
      } catch (err) {
        process.stdout.write('REJECTED:' + (err?.code || err?.message) + '\\n');
        process.exit(2);
      }
    `;

    const runOneRound = async (round) => {
      fs.writeFileSync(lockPath, JSON.stringify({
        pid: 99999999,
        token: `dead-stale-token-${round}`,
        repoRoot: tempRoot,
        createdAt: '2026-01-01T00:00:00.000Z',
      }), 'utf8');
      const startAt = Date.now() + 120;
      const runChild = () => new Promise((resolveChild, rejectChild) => {
        const child = spawn(
          process.execPath,
          ['--input-type=module', '-e', workerScript, cacheDir, tempRoot, String(startAt)],
          { stdio: ['ignore', 'pipe', 'pipe'] },
        );
        let stdout = '';
        let stderr = '';
        child.stdout.on('data', chunk => { stdout += chunk.toString(); });
        child.stderr.on('data', chunk => { stderr += chunk.toString(); });
        child.on('error', rejectChild);
        child.on('close', code => resolveChild({ code, stdout: stdout.trim(), stderr: stderr.trim() }));
      });
      const results = await Promise.all([runChild(), runChild()]);
      const winners = results.filter(r => r.code === 0 && r.stdout === 'ACQUIRED');
      const losers = results.filter(r => r.code === 2 && r.stdout.includes('ECACHELOCKED'));
      assert.equal(winners.length, 1, `round ${round}: expected exactly 1 winner, got ${JSON.stringify(results)}`);
      assert.equal(losers.length, 1, `round ${round}: expected exactly 1 rejected contender, got ${JSON.stringify(results)}`);
      assert.equal(fs.existsSync(lockPath), false, `round ${round}: lock file should be cleanly released`);
    };

    for (let round = 0; round < 4; round++) {
      await runOneRound(round);
    }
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
