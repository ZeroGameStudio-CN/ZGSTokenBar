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

function runDeploy(args, { env = process.env, scriptPath = 'scripts/deploy-local.ps1' } = {}) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      'pwsh',
      ['-NoProfile', '-NonInteractive', '-File', scriptPath, ...args, '-Json'],
      { env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] },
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

function runPwsh(scriptContent) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      'pwsh',
      ['-NoProfile', '-NonInteractive', '-Command', scriptContent],
      { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', chunk => { stdout += chunk.toString('utf8'); });
    child.stderr.on('data', chunk => { stderr += chunk.toString('utf8'); });
    child.on('error', rejectPromise);
    child.on('close', status => resolvePromise({ status, stdout, stderr }));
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
    // Empty or missing required fields in verified-export.json must fail closed
    await Promise.all(['version', 'commit', 'appSha256', 'cliSha256', 'zipSha256'].map(async (field) => {
      const stageEmpty = path.join(root, `stage-meta-empty-${field}`);
      createFakePackage(stageEmpty, version, `empty-${field}`, { writeMetaCommit: '0'.repeat(40) });
      const metaPath = path.join(stageEmpty, 'verified-export.json');
      const meta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
      meta[field] = '';
      fs.writeFileSync(metaPath, JSON.stringify(meta), 'utf8');
      const emptyRes = await runDeploy([
        '-StageDir', stageEmpty,
        '-ReleaseRoot', releaseRoot,
        '-SkipGitCheck',
        '-SkipLaunch',
      ]);
      assert.notEqual(emptyRes.status, 0);
      assert.equal(emptyRes.json.ok, false);
      assert.match(emptyRes.json.error, new RegExp(`missing or empty required field: ${field}`, 'i'));
    }));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('deploy-local rejects reparse points (ancestors, nested) and extra directories in portable layout', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-deploy-reparse-'));
  try {
    const stageOk = path.join(root, 'stage-ok');
    createFakePackage(stageOk, version, 'ok');

    // 1) Ancestor junction above ReleaseRoot must fail closed
    const realParent = path.join(root, 'real-parent');
    fs.mkdirSync(realParent, { recursive: true });
    const linkParent = path.join(root, 'link-parent');
    fs.symlinkSync(realParent, linkParent, process.platform === 'win32' ? 'junction' : 'dir');
    const ancestorRes = await runDeploy([
      '-StageDir', stageOk,
      '-ReleaseRoot', path.join(linkParent, 'release'),
      '-SkipGitCheck',
      '-SkipLaunch',
    ]);
    assert.notEqual(ancestorRes.status, 0);
    assert.equal(ancestorRes.json.ok, false);
    assert.match(ancestorRes.json.error, /reparse point|junction/i);

    // 2) Nested junction inside staged app directory must fail closed
    const stageNestedLink = path.join(root, 'stage-nested-link');
    createFakePackage(stageNestedLink, version, 'nested');
    const targetDir = path.join(root, 'outside');
    fs.mkdirSync(targetDir, { recursive: true });
    fs.symlinkSync(
      targetDir,
      path.join(stageNestedLink, `ZGSTokenBar-v${version}`, 'linked'),
      process.platform === 'win32' ? 'junction' : 'dir',
    );
    const nestedRes = await runDeploy([
      '-StageDir', stageNestedLink,
      '-ReleaseRoot', path.join(root, 'release-nested'),
      '-SkipGitCheck',
      '-SkipLaunch',
    ]);
    assert.notEqual(nestedRes.status, 0);
    assert.equal(nestedRes.json.ok, false);
    assert.match(nestedRes.json.error, /reparse point|junction/i);

    // 3) Extra subdirectory inside staged app directory must fail exact 4-file layout check
    const stageExtraDir = path.join(root, 'stage-extra-dir');
    createFakePackage(stageExtraDir, version, 'extra');
    fs.mkdirSync(path.join(stageExtraDir, `ZGSTokenBar-v${version}`, 'extra-subdir'));
    const extraRes = await runDeploy([
      '-StageDir', stageExtraDir,
      '-ReleaseRoot', path.join(root, 'release-extra'),
      '-SkipGitCheck',
      '-SkipLaunch',
    ]);
    assert.notEqual(extraRes.status, 0);
    assert.equal(extraRes.json.ok, false);
    assert.match(extraRes.json.error, /layout mismatch/i);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('deploy-local -KeepBackups failure never rolls back a verified healthy swap', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-deploy-prune-'));
  try {
    const releaseRoot = path.join(root, 'release');
    const fakeData = path.join(root, 'data');
    fs.mkdirSync(fakeData, { recursive: true });
    const stageV1 = path.join(root, 'stage-v1');
    const stageV2 = path.join(root, 'stage-v2');
    const stageV3 = path.join(root, 'stage-v3');
    createFakePackage(stageV1, version, 'v1');
    createFakePackage(stageV2, version, 'v2');
    const v3 = createFakePackage(stageV3, version, 'v3');

    const d1 = await runDeploy(['-StageDir', stageV1, '-ReleaseRoot', releaseRoot, '-DataDirectory', fakeData, '-SkipGitCheck', '-SkipLaunch']);
    assert.equal(d1.status, 0, d1.stderr || d1.stdout);
    const d2 = await runDeploy(['-StageDir', stageV2, '-ReleaseRoot', releaseRoot, '-DataDirectory', fakeData, '-SkipGitCheck', '-SkipLaunch']);
    assert.equal(d2.status, 0, d2.stderr || d2.stdout);
    assert.ok(d2.json.backupDir && fs.existsSync(d2.json.backupDir));

    // Poison the oldest backup with a nested junction so -KeepBackups 1 pruning fails.
    const decoy = path.join(root, 'decoy');
    fs.mkdirSync(decoy, { recursive: true });
    fs.symlinkSync(
      decoy,
      path.join(d2.json.backupDir, 'nested-junction'),
      process.platform === 'win32' ? 'junction' : 'dir',
    );

    const d3 = await runDeploy([
      '-StageDir', stageV3,
      '-ReleaseRoot', releaseRoot,
      '-DataDirectory', fakeData,
      '-SkipGitCheck',
      '-SkipLaunch',
      '-KeepBackups', '1',
    ]);
    assert.equal(d3.status, 0, d3.stderr || d3.stdout);
    assert.equal(d3.json.ok, true);
    assert.equal(d3.json.rollback, null, 'Post-deploy prune failure must never trigger rollback');
    assert.match(d3.json.pruneError, /reparse point|junction/i);
    assert.ok(d3.json.warnings.length >= 1);
    assert.equal(
      sha256(fs.readFileSync(path.join(releaseRoot, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))),
      v3.appHash,
      'Newly deployed v3 binary must remain active on disk',
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('deploy-local ignores inherited ZGSTOKENBAR_DATA_DIRECTORY when -DataDirectory is omitted', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-deploy-env-'));
  try {
    const releaseRoot = path.join(root, 'release');
    const stageV1 = path.join(root, 'stage-v1');
    const inheritedDir = path.join(root, 'inherited-sandbox-data');
    fs.mkdirSync(inheritedDir, { recursive: true });
    createFakePackage(stageV1, version, 'env-test');

    const res = await runDeploy(
      ['-StageDir', stageV1, '-ReleaseRoot', releaseRoot, '-SkipGitCheck', '-SkipLaunch', '-DryRun'],
      { env: { ...process.env, ZGSTOKENBAR_DATA_DIRECTORY: inheritedDir } },
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    assert.equal(res.json.ok, true);
    const expectedProdData = path.resolve(process.env.APPDATA, 'ZGSTokenBar').toLowerCase();
    assert.equal(path.resolve(res.json.paths.dataDirectory.path).toLowerCase(), expectedProdData);
    assert.notEqual(path.resolve(res.json.paths.dataDirectory.path).toLowerCase(), path.resolve(inheritedDir).toLowerCase());
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('deploy-local guards executable mismatch and inaccessible PIDs in pre-deploy and rollback paths', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-deploy-guards-'));
  try {
    const releaseRoot = path.join(root, 'release');
    const fakeData = path.join(root, 'data');
    fs.mkdirSync(fakeData, { recursive: true });
    const stageV1 = path.join(root, 'stage-v1');
    const stageV2 = path.join(root, 'stage-v2');
    const v1 = createFakePackage(stageV1, version, 'v1');
    const v2 = createFakePackage(stageV2, version, 'v2');

    // Seed v1 into isolated releaseRoot
    const init = await runDeploy(['-StageDir', stageV1, '-ReleaseRoot', releaseRoot, '-DataDirectory', fakeData, '-SkipGitCheck', '-SkipLaunch']);
    assert.equal(init.status, 0, init.stderr || init.stdout);

    const deploySrc = fs.readFileSync('scripts/deploy-local.ps1', 'utf8');
    const repoRootEsc = path.resolve('.').replaceAll("'", "''");
    const makeHarness = (name, overrides) => {
      const patched = deploySrc
        .replace(
          "$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))",
          `$repoRoot = '${repoRootEsc}'`,
        )
        .replace(
          '# 1) Repository identity & git sync check',
          `${overrides}\n  # 1) Repository identity & git sync check`,
        );
      const p = path.join(root, `${name}.ps1`);
      fs.writeFileSync(p, patched, 'utf8');
      return p;
    };

    // Case 1: Pre-deploy window inspect returns a DIFFERENT executable path -> must fail before quitting/swapping
    const hPreMismatch = makeHarness('pre-mismatch', `
      function Invoke-ZtbCli([string] $CliPath, [string[]] $Arguments, [string] $DataDirOverride) {
        return [ordered]@{
          exitCode = 0; stdout = ''; stderr = ''
          json = @{ ok = $true; result = @{ processId = 99999; buildId = '${v1.appHash}'; executable = 'C:\\OtherPlace\\ZGSTokenBar.exe'; displayedTokenTotal = 100 } }
        }
      }
    `);
    const rPre = await runDeploy(
      ['-StageDir', stageV2, '-ReleaseRoot', releaseRoot, '-DataDirectory', fakeData, '-SkipGitCheck'],
      { scriptPath: hPreMismatch },
    );
    assert.notEqual(rPre.status, 0);
    assert.equal(rPre.json.ok, false);
    assert.match(rPre.json.error, /does not match target/i);
    assert.equal(sha256(fs.readFileSync(path.join(releaseRoot, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))), v1.appHash);

    // Case 2: Pre-swap Get-RunningAppPidsForExe reports inaccessible PID -> must fail closed, never swap
    const hPreInacc = makeHarness('pre-inaccessible', `
      function Invoke-ZtbCli([string] $CliPath, [string[]] $Arguments, [string] $DataDirOverride) {
        return [ordered]@{ exitCode = 3; stdout = ''; stderr = ''; json = @{ ok = $false; error = @{ code = 'app_not_running' } } }
      }
      function Get-RunningAppPidsForExe([string] $ExePath) {
        return [ordered]@{ pids = @(); inaccessiblePids = @(42424); enumerationError = $null }
      }
    `);
    const rInacc = await runDeploy(
      ['-StageDir', stageV2, '-ReleaseRoot', releaseRoot, '-DataDirectory', fakeData, '-SkipGitCheck'],
      { scriptPath: hPreInacc },
    );
    assert.notEqual(rInacc.status, 0);
    assert.equal(rInacc.json.ok, false);
    assert.match(rInacc.json.error, /Inaccessible ZGSTokenBar process/i);
    assert.equal(sha256(fs.readFileSync(path.join(releaseRoot, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))), v1.appHash);

    // Case 3: Post-swap launch throws, rollback window inspect reports matching buildId but DIFFERENT executable -> refuses rollback
    const releaseRb1 = path.join(root, 'release-rb1');
    const initRb1 = await runDeploy(['-StageDir', stageV1, '-ReleaseRoot', releaseRb1, '-DataDirectory', fakeData, '-SkipGitCheck', '-SkipLaunch']);
    assert.equal(initRb1.status, 0);
    const hRbExeMismatch = makeHarness('rb-exe-mismatch', `
      $script:cliCalls = 0
      function Invoke-ZtbCli([string] $CliPath, [string[]] $Arguments, [string] $DataDirOverride) {
        $script:cliCalls++
        if ($script:cliCalls -eq 1) {
          return [ordered]@{ exitCode = 3; stdout = ''; stderr = ''; json = @{ ok = $false; error = @{ code = 'app_not_running' } } }
        }
        return [ordered]@{
          exitCode = 0; stdout = ''; stderr = ''
          json = @{ ok = $true; result = @{ processId = 77777; buildId = '${v2.appHash}'; executable = 'C:\\Elsewhere\\ZGSTokenBar.exe' } }
        }
      }
      function Get-RunningAppPidsForExe([string] $ExePath) {
        return [ordered]@{ pids = @(); inaccessiblePids = @(); enumerationError = $null }
      }
      function Start-TargetApp([string] $ExePath, [string] $WorkDir, [string] $DataDirOverride) {
        throw 'Synthetic launch failure'
      }
    `);
    const rRbExe = await runDeploy(
      ['-StageDir', stageV2, '-ReleaseRoot', releaseRb1, '-DataDirectory', fakeData, '-SkipGitCheck'],
      { scriptPath: hRbExeMismatch },
    );
    assert.notEqual(rRbExe.status, 0);
    assert.equal(rRbExe.json.rollback.status, 'skipped_indeterminate');
    assert.match(rRbExe.json.rollback.reason, /executable.*does not match target/i);
    assert.equal(sha256(fs.readFileSync(path.join(releaseRb1, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))), v2.appHash);

    // Case 4: Post-swap launch throws, rollback sees inaccessible PID -> refuses rollback (does not assume absent)
    const releaseRb2 = path.join(root, 'release-rb2');
    const initRb2 = await runDeploy(['-StageDir', stageV1, '-ReleaseRoot', releaseRb2, '-DataDirectory', fakeData, '-SkipGitCheck', '-SkipLaunch']);
    assert.equal(initRb2.status, 0);
    const hRbInacc = makeHarness('rb-inacc', `
      $script:scanCalls = 0
      function Invoke-ZtbCli([string] $CliPath, [string[]] $Arguments, [string] $DataDirOverride) {
        return [ordered]@{ exitCode = 3; stdout = ''; stderr = ''; json = @{ ok = $false; error = @{ code = 'app_not_running' } } }
      }
      function Get-RunningAppPidsForExe([string] $ExePath) {
        $script:scanCalls++
        if ($script:scanCalls -eq 1) {
          return [ordered]@{ pids = @(); inaccessiblePids = @(); enumerationError = $null }
        }
        return [ordered]@{ pids = @(); inaccessiblePids = @(51515); enumerationError = $null }
      }
      function Start-TargetApp([string] $ExePath, [string] $WorkDir, [string] $DataDirOverride) {
        throw 'Synthetic launch failure'
      }
    `);
    const rRbInacc = await runDeploy(
      ['-StageDir', stageV2, '-ReleaseRoot', releaseRb2, '-DataDirectory', fakeData, '-SkipGitCheck'],
      { scriptPath: hRbInacc },
    );
    assert.notEqual(rRbInacc.status, 0);
    assert.equal(rRbInacc.json.rollback.status, 'skipped_indeterminate');
    assert.match(rRbInacc.json.rollback.reason, /inaccessible PID\(s\)/i);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('build-native-portable Recover-StaleBackups never rolls back an already-committed release', async () => {
  const version = readWorkspaceVersion();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-portable-recover-'));
  try {
    const buildSrc = fs.readFileSync('scripts/build-native-portable.ps1', 'utf8');
    const getFn = (name) => {
      const m = buildSrc.match(new RegExp(`function ${name}[\\s\\S]*?\\r?\\n\\}`, 'm'));
      assert.ok(m, `Could not extract ${name} from build-native-portable.ps1`);
      return m[0];
    };
    const helperBlock = [
      getFn('Get-Sha256'),
      getFn('Test-ExactPortableLayout'),
      getFn('Test-CommittedReleaseValid'),
      getFn('Recover-StaleBackups'),
    ].join('\n\n');

    // Scenario A: post-commit crash (valid v2 on disk + stale v1 backup with NO .committed marker yet)
    const relA = path.join(root, 'rel-a');
    const v2 = createFakePackage(relA, version, 'v2-committed');
    const staleA = path.join(relA, `.backup-zgstokenbar-v${version}-aaa`);
    const v1Stage = path.join(root, 'v1-stage');
    const v1 = createFakePackage(v1Stage, version, 'v1-old');
    fs.mkdirSync(staleA, { recursive: true });
    fs.cpSync(path.join(v1Stage, `ZGSTokenBar-v${version}`), path.join(staleA, 'output'), { recursive: true });
    fs.cpSync(path.join(v1Stage, `ZGSTokenBar-Portable-v${version}.zip`), path.join(staleA, 'zip'));
    fs.cpSync(path.join(v1Stage, `ZGSTokenBar-v${version}-SHA256.txt`), path.join(staleA, 'checksums'));

    const resA = await runPwsh(`
      $ErrorActionPreference = 'Stop'
      $version = '${version}'
      $release = '${relA.replaceAll("'", "''")}'
      $output = Join-Path $release "ZGSTokenBar-v$version"
      $zip = Join-Path $release "ZGSTokenBar-Portable-v$version.zip"
      $checksums = Join-Path $release "ZGSTokenBar-v$version-SHA256.txt"
      ${helperBlock}
      Recover-StaleBackups
    `);
    assert.equal(resA.status, 0, resA.stderr || resA.stdout);
    assert.equal(fs.existsSync(staleA), false, 'stale post-commit backup must be removed');
    assert.equal(
      sha256(fs.readFileSync(path.join(relA, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))),
      v2.appHash,
      'already-committed v2 release must NOT be rolled back to v1',
    );

    // Scenario B: genuine mid-commit crash (incomplete final release, no .committed marker) -> restores v1
    const relB = path.join(root, 'rel-b');
    fs.mkdirSync(relB, { recursive: true });
    const staleB = path.join(relB, `.backup-zgstokenbar-v${version}-bbb`);
    fs.mkdirSync(staleB, { recursive: true });
    fs.cpSync(path.join(v1Stage, `ZGSTokenBar-v${version}`), path.join(staleB, 'output'), { recursive: true });
    fs.cpSync(path.join(v1Stage, `ZGSTokenBar-Portable-v${version}.zip`), path.join(staleB, 'zip'));
    fs.cpSync(path.join(v1Stage, `ZGSTokenBar-v${version}-SHA256.txt`), path.join(staleB, 'checksums'));

    const resB = await runPwsh(`
      $ErrorActionPreference = 'Stop'
      $version = '${version}'
      $release = '${relB.replaceAll("'", "''")}'
      $output = Join-Path $release "ZGSTokenBar-v$version"
      $zip = Join-Path $release "ZGSTokenBar-Portable-v$version.zip"
      $checksums = Join-Path $release "ZGSTokenBar-v$version-SHA256.txt"
      ${helperBlock}
      Recover-StaleBackups
    `);
    assert.equal(resB.status, 0, resB.stderr || resB.stdout);
    assert.equal(fs.existsSync(staleB), false);
    assert.equal(
      sha256(fs.readFileSync(path.join(relB, `ZGSTokenBar-v${version}`, 'ZGSTokenBar.exe'))),
      v1.appHash,
      'interrupted pre-commit backup must be restored cleanly',
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
});
