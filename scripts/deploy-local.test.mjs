import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { describe, test } from 'node:test';

function sha256(bufOrStr) {
  return createHash('sha256').update(bufOrStr).digest('hex');
}

function readWorkspaceVersion() {
  const cargoToml = fs.readFileSync('Cargo.toml', 'utf8');
  const match = cargoToml.match(/\[workspace\.package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m);
  assert.ok(match?.[1], 'Cargo.toml must define workspace version');
  return match[1].trim();
}

function createFakePackage(rootDir, version, label, { writeMetaCommit = null } = {}) {
  const appDir = path.join(rootDir, `ZGSTokenBar-v${version}`);
  fs.mkdirSync(appDir, { recursive: true });
  const appBytes = Buffer.from(`fake-app-binary-${label}`);
  const cliBytes = Buffer.from(`fake-cli-binary-${label}`);
  const zipBytes = Buffer.from(`fake-zip-archive-${label}`);
  fs.writeFileSync(path.join(appDir, 'ZGSTokenBar.exe'), appBytes);
  fs.writeFileSync(path.join(appDir, 'ZGSTokenBar.Cli.exe'), cliBytes);
  fs.writeFileSync(path.join(appDir, 'LICENSE'), 'MIT');
  fs.writeFileSync(path.join(appDir, 'THIRD_PARTY_NOTICES.md'), '# Notices');
  const zipName = `ZGSTokenBar-Portable-v${version}.zip`;
  fs.writeFileSync(path.join(rootDir, zipName), zipBytes);

  const appHash = sha256(appBytes);
  const cliHash = sha256(cliBytes);
  const zipHash = sha256(zipBytes);
  fs.writeFileSync(
    path.join(rootDir, `ZGSTokenBar-v${version}-SHA256.txt`),
    `${appHash.toUpperCase()} *ZGSTokenBar.exe\n${cliHash.toUpperCase()} *ZGSTokenBar.Cli.exe\n${zipHash.toUpperCase()} *${zipName}\n`,
    'utf8',
  );
  if (writeMetaCommit) {
    fs.writeFileSync(
      path.join(rootDir, 'verified-export.json'),
      JSON.stringify({ version, commit: writeMetaCommit, appSha256: appHash, cliSha256: cliHash, zipSha256: zipHash }),
      'utf8',
    );
  }
  return { appHash, cliHash, zipHash };
}

function runDeploy(args) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      'pwsh',
      ['-NoProfile', '-NonInteractive', '-File', 'scripts/deploy-local.ps1', ...args, '-Json'],
      { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    let stdout = '';
    let stderr = '';
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      try { child.kill(); } catch {}
    }, 30_000);
    child.stdout.on('data', chunk => { stdout += chunk.toString('utf8'); });
    child.stderr.on('data', chunk => { stderr += chunk.toString('utf8'); });
    child.on('error', err => {
      clearTimeout(timer);
      rejectPromise(err);
    });
    child.on('close', status => {
      clearTimeout(timer);
      if (timedOut) {
        rejectPromise(new Error('deploy-local timed out'));
        return;
      }
      let parsed = null;
      try {
        parsed = JSON.parse(stdout.trim());
      } catch {}
      resolvePromise({ status, stdout, stderr, json: parsed });
    });
  });
}

describe('deploy-local', { concurrency: true }, () => {
test('deploy-local supports dry-run, backup, atomic swap, SHA-256 verification, and opt-in backup rotation in isolation', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-deploy-test-'));
  try {
    const releaseRoot = path.join(root, 'release');
    const stageV1 = path.join(root, 'stage-v1');
    const stageV2 = path.join(root, 'stage-v2');
    const fakeData = path.join(root, 'data');
    fs.mkdirSync(fakeData, { recursive: true });
    fs.writeFileSync(path.join(fakeData, 'settings.json'), '{"keep":true}', 'utf8');

    const v1 = createFakePackage(stageV1, version, 'v1');
    const v2 = createFakePackage(stageV2, version, 'v2');

    // Initial deploy into empty isolated releaseRoot
    const first = await runDeploy([
      '-StageDir', stageV1,
      '-ReleaseRoot', releaseRoot,
      '-DataDirectory', fakeData,
      '-SkipGitCheck',
      '-SkipLaunch',
    ]);
    assert.equal(first.status, 0, first.stderr || first.stdout);
    assert.equal(first.json.ok, true);
    assert.equal(first.json.deployed.appSha256, v1.appHash);
    assert.equal(first.json.backupDir, null);

    // Dry-run of v2 must not modify v1
    const dry = await runDeploy([
      '-StageDir', stageV2,
      '-ReleaseRoot', releaseRoot,
      '-DataDirectory', fakeData,
      '-SkipGitCheck',
      '-SkipLaunch',
      '-DryRun',
    ]);
    assert.equal(dry.status, 0, dry.stderr || dry.stdout);
    assert.equal(dry.json.ok, true);
    assert.equal(dry.json.dryRun, true);
    assert.equal(sha256(fs.readFileSync(path.join(releaseRoot, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))), v1.appHash);

    // Deploy v2 over v1: backs up v1 and swaps v2 cleanly without touching data dir
    const second = await runDeploy([
      '-StageDir', stageV2,
      '-ReleaseRoot', releaseRoot,
      '-DataDirectory', fakeData,
      '-SkipGitCheck',
      '-SkipLaunch',
    ]);
    assert.equal(second.status, 0, second.stderr || second.stdout);
    assert.equal(second.json.ok, true);
    assert.ok(second.json.backupDir && fs.existsSync(second.json.backupDir));
    assert.equal(
      sha256(fs.readFileSync(path.join(second.json.backupDir, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))),
      v1.appHash,
    );
    assert.equal(
      sha256(fs.readFileSync(path.join(releaseRoot, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))),
      v2.appHash,
    );
    assert.equal(fs.readFileSync(path.join(fakeData, 'settings.json'), 'utf8'), '{"keep":true}');

    // Third deploy with -KeepBackups 1 retains only newest backup
    const third = await runDeploy([
      '-StageDir', stageV1,
      '-ReleaseRoot', releaseRoot,
      '-DataDirectory', fakeData,
      '-SkipGitCheck',
      '-SkipLaunch',
      '-KeepBackups', '1',
    ]);
    assert.equal(third.status, 0, third.stderr || third.stdout);
    assert.equal(third.json.prunedBackups.length, 1);
    const remainingBackups = fs.readdirSync(path.join(releaseRoot, 'backups'));
    assert.equal(remainingBackups.length, 1);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('deploy-local fails closed on tampered checksum or mismatched verified-export metadata', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-deploy-fail-'));
  try {
    const releaseRoot = path.join(root, 'release');
    const stageBad = path.join(root, 'stage-bad');
    createFakePackage(stageBad, version, 'tampered');
    fs.appendFileSync(path.join(stageBad, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'), 'corrupt');

    const res = await runDeploy([
      '-StageDir', stageBad,
      '-ReleaseRoot', releaseRoot,
      '-SkipGitCheck',
      '-SkipLaunch',
    ]);
    assert.notEqual(res.status, 0);
    assert.equal(res.json.ok, false);
    assert.match(res.json.error, /SHA-256 mismatch/i);
    assert.equal(fs.existsSync(path.join(releaseRoot, `ZGSTokenBar-v${version}`)), false);

    // Mismatched cliSha256 or zipSha256 in verified-export.json must also fail closed
    await Promise.all(['cliSha256', 'zipSha256'].map(async (field) => {
      const stageMetaBad = path.join(root, `stage-meta-bad-${field}`);
      createFakePackage(stageMetaBad, version, `meta-${field}`, { writeMetaCommit: '0'.repeat(40) });
      const metaPath = path.join(stageMetaBad, 'verified-export.json');
      const meta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
      meta[field] = 'f'.repeat(64);
      fs.writeFileSync(metaPath, JSON.stringify(meta), 'utf8');
      const metaRes = await runDeploy([
        '-StageDir', stageMetaBad,
        '-ReleaseRoot', releaseRoot,
        '-SkipGitCheck',
        '-SkipLaunch',
      ]);
      assert.notEqual(metaRes.status, 0);
      assert.equal(metaRes.json.ok, false);
      assert.match(metaRes.json.error, new RegExp(`verified-export\\.json ${field} mismatch`, 'i'));
    }));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
});
