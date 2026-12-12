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
  secondarySuites,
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

test('combined and split gates cover the same secondary suites once, with full captures for signing', () => {
  const fixture = 'package.json';
  const jobs = mode => secondarySuites(parseGateOptions(['--mode=' + mode], {}), 'captures', fixture);
  const combined = jobs('all');
  assert.deepEqual(combined.map(([flag]) => flag), [
    '--settings-layout-regressions', '--native-window-lifecycle', '--ai-gateway-plugin-package', '--taskbar-mini-captures',
  ]);
  assert.deepEqual(jobs('tests'), combined.filter(([flag]) => flag !== '--ai-gateway-plugin-package'));
  assert.deepEqual(jobs('package'), [combined[2]]);
  assert.match(combined[2][2], /^[a-f0-9]{64}$/);
  assert.deepEqual(combined.at(-1).slice(1), ['captures', '--smoke']);
  const signed = parseGateOptions([], { ZTB_REQUIRE_SIGNATURE: '1' });
  assert.deepEqual(secondarySuites(signed, 'captures', fixture).at(-1), ['--taskbar-mini-captures', 'captures']);
});

test('the portable provider fixtures belong to one required test runner', () => {
  const read = file => fs.readFileSync(file, 'utf8');
  const scripts = JSON.parse(read('package.json')).scripts;
  const project = 'tests/ZGSTokenBar.ProviderTests/ZGSTokenBar.ProviderTests.csproj';
  for (const command of [scripts.test, scripts['test:fast'], read('scripts/graduation-gate.mjs')]) {
    assert.equal(command.split(project).length - 1, 1);
  }
  assert.match(read('tests/ZGSTokenBar.ProviderTests/Program.cs'), /UsageProviderFixtureTests\.Run\(/);
  assert.doesNotMatch(read('tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj'), /UsageProviderFixtureTests|ReviewFixTests/);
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

    // Corrupt / empty / invalid-PID (0 or negative) locks fail closed without auto-deletion.
    for (const badPayload of [
      '',
      JSON.stringify({ pid: 0, token: 'zero-pid', repoRoot: tempRoot }),
      JSON.stringify({ pid: -42, token: 'neg-pid', repoRoot: tempRoot }),
    ]) {
      fs.writeFileSync(staleLockPath, badPayload, 'utf8');
      assert.throws(
        () => acquireCacheLock(cacheDir, { repoRoot: tempRoot, now: () => Date.now() + 60_000 }),
        error => error?.code === 'ECACHELOCKED' && /unreadable or corrupt/i.test(error.message),
      );
      assert.equal(fs.existsSync(staleLockPath), true);
      fs.unlinkSync(staleLockPath);
    }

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

test('two concurrent processes synchronized after reading the same stale token allow at most one holder', async () => {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-lock-race-'));
  try {
    const cacheDir = path.join(tempRoot, 'cache');
    fs.mkdirSync(cacheDir, { recursive: true });
    const lockPath = path.join(cacheDir, 'cache.lock');
    const gateModuleUrl = pathToFileURL(path.resolve('scripts/graduation-gate.mjs')).href;
    const workerScript = `
      import fs from 'node:fs';
      import path from 'node:path';
      import { acquireCacheLock } from ${JSON.stringify(gateModuleUrl)};
      const [cacheDir, repoRoot, barrierDir, workerId] = process.argv.slice(1);
      try {
        const handle = acquireCacheLock(cacheDir, {
          repoRoot,
          onBeforeReclaim: ({ staleToken }) => {
            fs.writeFileSync(path.join(barrierDir, 'seen-' + workerId), staleToken, 'utf8');
            const deadline = Date.now() + 5000;
            let bothSeen = false;
            while (Date.now() < deadline) {
              if (fs.existsSync(path.join(barrierDir, 'seen-A')) && fs.existsSync(path.join(barrierDir, 'seen-B'))) {
                bothSeen = true;
                break;
              }
            }
            if (!bothSeen) {
              throw new Error('BARRIER_TIMEOUT');
            }
          },
        });
        fs.writeFileSync(path.join(barrierDir, 'acquired-' + workerId), String(process.pid), 'utf8');
        process.stdout.write('ACQUIRED\\n');
        const releaseFlag = path.join(barrierDir, 'release-go');
        const releaseDeadline = Date.now() + 10_000;
        try {
          while (!fs.existsSync(releaseFlag)) {
            if (Date.now() >= releaseDeadline) {
              throw new Error('RELEASE_WAIT_TIMEOUT');
            }
            await new Promise(r => setTimeout(r, 15));
          }
        } finally {
          handle.release();
        }
        process.exit(0);
      } catch (err) {
        const label = err?.code || err?.message || 'UNKNOWN';
        process.stdout.write('REJECTED:' + label + '\\n');
        process.exit(err?.code === 'ECACHELOCKED' ? 2 : 3);
      }
    `;

    const runOneRound = async (round) => {
      const barrierDir = path.join(tempRoot, `barrier-${round}`);
      fs.mkdirSync(barrierDir, { recursive: true });
      const releaseFlag = path.join(barrierDir, 'release-go');
      const staleToken = `dead-stale-token-${round}`;
      fs.writeFileSync(lockPath, JSON.stringify({
        pid: 99999999,
        token: staleToken,
        repoRoot: tempRoot,
        createdAt: '2026-01-01T00:00:00.000Z',
      }), 'utf8');
      const runChild = (workerId) => new Promise((resolveChild, rejectChild) => {
        const child = spawn(
          process.execPath,
          ['--input-type=module', '-e', workerScript, cacheDir, tempRoot, barrierDir, workerId],
          { stdio: ['ignore', 'pipe', 'pipe'] },
        );
        let stdout = '';
        let stderr = '';
        child.stdout.on('data', chunk => {
          stdout += chunk.toString();
          if (fs.existsSync(path.join(barrierDir, 'acquired-A')) && fs.existsSync(path.join(barrierDir, 'acquired-B'))) {
            fs.writeFileSync(releaseFlag, 'both-acquired-abort', 'utf8');
          }
        });
        child.stderr.on('data', chunk => { stderr += chunk.toString(); });
        child.on('error', rejectChild);
        child.on('close', code => {
          // Once the losing contender exits (or either side fails), allow the winner to release its lock.
          if (code !== 0 && !fs.existsSync(releaseFlag)) {
            fs.writeFileSync(releaseFlag, `contender-${workerId}-exited-${code}`, 'utf8');
          }
          resolveChild({ workerId, code, stdout: stdout.trim(), stderr: stderr.trim() });
        });
      });
      const results = await Promise.all([runChild('A'), runChild('B')]);
      // Confirm BOTH processes genuinely read the same stale token before entering reclaim!
      assert.equal(fs.readFileSync(path.join(barrierDir, 'seen-A'), 'utf8'), staleToken);
      assert.equal(fs.readFileSync(path.join(barrierDir, 'seen-B'), 'utf8'), staleToken);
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

test('next process safely takes over when a previous reclaimer is SIGKILLed while holding the reclaim guard', async () => {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-lock-kill-'));
  try {
    const cacheDir = path.join(tempRoot, 'cache');
    fs.mkdirSync(cacheDir, { recursive: true });
    const lockPath = path.join(cacheDir, 'cache.lock');
    const staleToken = 'stale-token-killed-reclaimer';
    fs.writeFileSync(lockPath, JSON.stringify({
      pid: 99999999,
      token: staleToken,
      repoRoot: tempRoot,
      createdAt: '2026-01-01T00:00:00.000Z',
    }), 'utf8');

    const gateModuleUrl = pathToFileURL(path.resolve('scripts/graduation-gate.mjs')).href;
    const recordPath = path.join(tempRoot, 'reclaim-path.txt');
    const crashScript = `
      import fs from 'node:fs';
      import { acquireCacheLock } from ${JSON.stringify(gateModuleUrl)};
      const [cacheDir, repoRoot, recordPath] = process.argv.slice(1);
      acquireCacheLock(cacheDir, {
        repoRoot,
        onAfterReclaimGuard: ({ reclaimPath }) => {
          fs.writeFileSync(recordPath, reclaimPath, 'utf8');
          process.kill(process.pid, 'SIGKILL');
        },
      });
    `;

    const crashed = await new Promise((resolveChild, rejectChild) => {
      const child = spawn(
        process.execPath,
        ['--input-type=module', '-e', crashScript, cacheDir, tempRoot, recordPath],
        { stdio: ['ignore', 'pipe', 'pipe'] },
      );
      child.on('error', rejectChild);
      child.on('close', (code, signal) => resolveChild({ code, signal }));
    });
    const recordedReclaimPath = fs.readFileSync(recordPath, 'utf8').trim();
    assert.ok(recordedReclaimPath.length > 0, 'killed reclaimer should have created the reclaim guard before dying');
    assert.equal(fs.existsSync(lockPath), true, 'stale cache.lock must remain after reclaimer SIGKILL');
    assert.equal(fs.existsSync(recordedReclaimPath), true, 'orphaned reclaim guard must remain after reclaimer SIGKILL');

    // The very next process must safely take over the dead reclaim guard and acquire cache.lock cleanly.
    const nextHandle = acquireCacheLock(cacheDir, { repoRoot: tempRoot });
    try {
      const meta = JSON.parse(fs.readFileSync(nextHandle.lockPath, 'utf8'));
      assert.equal(meta.pid, process.pid);
      assert.equal(meta.token, nextHandle.token);
      assert.equal(fs.existsSync(recordedReclaimPath), false, 'reclaim guard should be cleaned after takeover');
    } finally {
      nextHandle.release();
    }
    assert.equal(fs.existsSync(lockPath), false);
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
