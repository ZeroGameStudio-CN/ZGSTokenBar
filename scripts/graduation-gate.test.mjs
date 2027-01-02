import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';

import {
  acquireCacheLock,
  exportVerifiedRelease,
  parseChecksumManifestText,
  parseGateOptions,
  resolveCompilerCacheEnv,
  resolveReuseCacheDir,
  terminateProcessTree,
  validateExportReleaseDir,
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

test('parseGateOptions enforces strict flag parsing and rejects unknown, dead, or duplicate flags', () => {
  const defaultOpts = parseGateOptions([], {});
  assert.equal(defaultOpts.ok, true);
  assert.equal(defaultOpts.mode, 'all');
  assert.equal(defaultOpts.runTests, true);
  assert.equal(defaultOpts.runPackage, true);
  assert.equal(defaultOpts.reuseCache, false);

  const testsReuse = parseGateOptions(['--mode=tests', '--reuse-cache'], {});
  assert.equal(testsReuse.ok, true);
  assert.equal(testsReuse.runTests, true);
  assert.equal(testsReuse.runPackage, false);
  assert.equal(testsReuse.reuseCache, true);

  const signedRelease = parseGateOptions([], { ZTB_REQUIRE_SIGNATURE: '1' });
  assert.equal(signedRelease.ok, true);
  assert.equal(signedRelease.requireSignature, true);

  const invalidMode = parseGateOptions(['--mode=unknown'], {});
  assert.equal(invalidMode.ok, false);
  assert.equal(invalidMode.exitCode, 1);

  for (const badArgs of [
    ['--smoke'],
    ['--full-captures'],
    ['--bogus'],
    ['positional-junk'],
    ['--mode=tests', '--mode=package'],
    ['--reuse-cache', '--reuse-cache'],
    ['--export-release', '--reuse-cache'],
  ]) {
    const res = parseGateOptions(badArgs, {});
    assert.equal(res.ok, false, `Expected failure for ${badArgs.join(' ')}`);
    assert.equal(res.exitCode, 2, `Expected exitCode 2 for ${badArgs.join(' ')}`);
  }
});

test('the workspace stays consolidated to 3 Rust crates', () => {
  const rootCargo = fs.readFileSync('Cargo.toml', 'utf8');
  assert.match(rootCargo, /"crates\/zgs-core"/);
  assert.match(rootCargo, /"crates\/zgs-cli"/);
  assert.match(rootCargo, /"crates\/zgs-app"/);
  assert.equal(fs.existsSync('Directory.Build.props'), false);
  assert.equal(fs.existsSync('src'), false);
});

test('graduation-gate CLI fails closed with exit code 2 on unknown or duplicate flags', () => {
  const unknown = runGateCli(['--bogus']);
  assert.equal(unknown.status, 2);
  assert.match(unknown.stderr, /Unknown graduation gate option/i);

  const legacySmoke = runGateCli(['--smoke']);
  assert.equal(legacySmoke.status, 2);
  assert.match(legacySmoke.stderr, /Unknown graduation gate option/i);

  const dupMode = runGateCli(['--mode=tests', '--mode=package']);
  assert.equal(dupMode.status, 2);
  assert.match(dupMode.stderr, /--mode may only be specified once/i);

  const dupReuse = runGateCli(['--reuse-cache', '--reuse-cache']);
  assert.equal(dupReuse.status, 2);
  assert.match(dupReuse.stderr, /--reuse-cache may only be specified once/i);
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

    const second = acquireCacheLock(cacheDir, { repoRoot: tempRoot });
    second.release();
    assert.equal(fs.existsSync(second.lockPath), false);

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
          if (code !== 0 && !fs.existsSync(releaseFlag)) {
            fs.writeFileSync(releaseFlag, `contender-${workerId}-exited-${code}`, 'utf8');
          }
          resolveChild({ workerId, code, stdout: stdout.trim(), stderr: stderr.trim() });
        });
      });
      const results = await Promise.all([runChild('A'), runChild('B')]);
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

    await new Promise((resolveChild, rejectChild) => {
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
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-cli-lock-test-'));
  const cacheDir = path.join(tempRoot, 'cache');
  let ownedLock = null;
  try {
    ownedLock = acquireCacheLock(cacheDir, { repoRoot });
    const result = runGateCli(['--mode=tests', '--reuse-cache'], { ZTB_REUSE_CACHE_DIR: cacheDir });
    assert.equal(result.status, 2);
    assert.match(result.stderr, /already locked by active PID/i);
  } finally {
    ownedLock?.release();
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
});

test('parseGateOptions and CLI enforce --export-release contracts', () => {
  const eqForm = parseGateOptions(['--mode=all', '--export-release=tmp/out'], {});
  assert.equal(eqForm.ok, true);
  assert.equal(eqForm.exportRelease, 'tmp/out');

  const splitForm = parseGateOptions(['--mode=package', '--export-release', 'tmp/out2'], {});
  assert.equal(splitForm.ok, true);
  assert.equal(splitForm.exportRelease, 'tmp/out2');

  assert.equal(parseGateOptions(['--mode=tests', '--export-release=tmp/out'], {}).ok, false);
  assert.equal(parseGateOptions(['--export-release'], {}).ok, false);
  assert.equal(parseGateOptions(['--export-release='], {}).ok, false);
  assert.equal(parseGateOptions(['--export-release=a', '--export-release=b'], {}).ok, false);

  const cliReject = runGateCli(['--mode=tests', '--export-release', path.join(os.tmpdir(), 'unused-export')]);
  assert.equal(cliReject.status, 2);
  assert.match(cliReject.stderr, /--export-release requires --mode=all or --mode=package/i);
});

test('resolveCompilerCacheEnv respects opt-out, preset wrapper, and auto-detection', () => {
  const disabled = resolveCompilerCacheEnv({ ZTB_NO_SCCACHE: '1' }, { detectSccache: () => 'sccache' });
  assert.equal(disabled.enabled, false);
  assert.equal(disabled.reason, 'disabled');
  assert.deepEqual(disabled.envOverrides, {});

  const preset = resolveCompilerCacheEnv({ RUSTC_WRAPPER: 'custom-cache' }, { detectSccache: () => 'sccache' });
  assert.equal(preset.enabled, false);
  assert.equal(preset.reason, 'preset');
  assert.deepEqual(preset.envOverrides, {});

  const detected = resolveCompilerCacheEnv({}, { detectSccache: () => 'sccache' });
  assert.equal(detected.enabled, true);
  assert.deepEqual(detected.envOverrides, { RUSTC_WRAPPER: 'sccache', CARGO_INCREMENTAL: '0' });

  const missing = resolveCompilerCacheEnv({}, { detectSccache: () => null });
  assert.equal(missing.enabled, false);
  assert.equal(missing.reason, 'not_found');
});

test('validateExportReleaseDir and exportVerifiedRelease fail closed and emit verified-export.json', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-export-test-'));
  try {
    const repoRoot = process.cwd();
    const fakePortable = path.join(root, 'portable');
    const version = '3.0.0';
    const appDir = path.join(fakePortable, `ZGSTokenBar-v${version}`);
    fs.mkdirSync(appDir, { recursive: true });
    const appBytes = Buffer.from('app-payload');
    const cliBytes = Buffer.from('cli-payload');
    const zipBytes = Buffer.from('zip-payload');
    fs.writeFileSync(path.join(appDir, 'ZGSTokenBar.exe'), appBytes);
    fs.writeFileSync(path.join(appDir, 'ZGSTokenBar.Cli.exe'), cliBytes);
    fs.writeFileSync(path.join(appDir, 'LICENSE'), 'MIT');
    fs.writeFileSync(path.join(appDir, 'THIRD_PARTY_NOTICES.md'), '# Notices');
    const zipName = `ZGSTokenBar-Portable-v${version}.zip`;
    fs.writeFileSync(path.join(fakePortable, zipName), zipBytes);

    const hashOf = buf => spawnSync(
      process.execPath,
      ['-e', `import('node:crypto').then(c=>process.stdout.write(c.createHash('sha256').update(Buffer.from(${JSON.stringify(buf.toString())})).digest('hex')))`],
      { encoding: 'utf8' },
    ).stdout.trim();
    const appHash = hashOf(appBytes);
    const cliHash = hashOf(cliBytes);
    const zipHash = hashOf(zipBytes);
    fs.writeFileSync(
      path.join(fakePortable, `ZGSTokenBar-v${version}-SHA256.txt`),
      `${appHash.toUpperCase()} *ZGSTokenBar.exe\n${cliHash.toUpperCase()} *ZGSTokenBar.Cli.exe\n${zipHash.toUpperCase()} *${zipName}\n`,
      'utf8',
    );

    const exportDir = path.join(root, 'exported');
    const result = exportVerifiedRelease({
      portableOutput: fakePortable,
      exportDir,
      productVersion: version,
      repoRoot,
      mode: 'package',
    });
    assert.equal(result.metadata.version, version);
    assert.equal(result.metadata.appSha256, appHash);
    assert.equal(result.metadata.cliSha256, cliHash);
    assert.equal(result.metadata.zipSha256, zipHash);
    assert.equal(fs.existsSync(path.join(exportDir, 'verified-export.json')), true);

    // Non-empty directory must fail closed
    assert.throws(
      () => validateExportReleaseDir(exportDir, repoRoot, fakePortable),
      /must be empty/i,
    );
    // Repo root itself must fail closed
    assert.throws(
      () => validateExportReleaseDir(repoRoot, repoRoot, fakePortable),
      /cannot target repository root/i,
    );

    // Swapped filename/hash mapping must fail exact `hash *filename` verification
    const swappedManifest = `${cliHash.toUpperCase()} *ZGSTokenBar.exe\n${appHash.toUpperCase()} *ZGSTokenBar.Cli.exe\n${zipHash.toUpperCase()} *${zipName}\n`;
    fs.writeFileSync(path.join(fakePortable, `ZGSTokenBar-v${version}-SHA256.txt`), swappedManifest, 'utf8');
    assert.throws(
      () => exportVerifiedRelease({
        portableOutput: fakePortable,
        exportDir: path.join(root, 'exported-swapped'),
        productVersion: version,
        repoRoot,
        mode: 'package',
      }),
      /SHA-256 mismatch/i,
    );

    // Malformed checksum line (missing `*` marker) must fail closed
    assert.throws(
      () => parseChecksumManifestText(`${appHash} ZGSTokenBar.exe\n`),
      /Malformed checksum line/i,
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('terminateProcessTree uses taskkill /T /F on win32 and falls back to child.kill', () => {
  const calls = [];
  let killed = false;
  terminateProcessTree(
    { pid: 12345, kill: () => { killed = true; } },
    {
      platform: 'win32',
      runSync: (cmd, args) => {
        calls.push([cmd, args]);
        return { status: 0 };
      },
    },
  );
  assert.deepEqual(calls, [['taskkill', ['/PID', '12345', '/T', '/F']]]);
  assert.equal(killed, false);

  terminateProcessTree(
    { pid: 12345, kill: () => { killed = true; } },
    {
      platform: 'win32',
      runSync: () => ({ status: 1, error: new Error('fail') }),
    },
  );
  assert.equal(killed, true);
});

test('resolveReuseCacheDir supports explicit ZTB_REUSE_CACHE_DIR override when passed env', () => {
  const overridePath = path.join(os.tmpdir(), 'custom-ztb-cache');
  const resolved = resolveReuseCacheDir(process.cwd(), os.tmpdir(), {
    env: { ZTB_REUSE_CACHE_DIR: overridePath },
  });
  assert.equal(resolved, path.resolve(overridePath));
});
