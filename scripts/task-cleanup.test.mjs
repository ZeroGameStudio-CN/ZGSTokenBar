import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { after, before, describe, test } from 'node:test';

const scriptSource = path.resolve('scripts/cleanup-task.ps1');
const fixtureBranch = 'codex/cleanup-fixture';
let templateRoot = null;
let templateRepo = null;
let templateCommit = null;

function execAsync(command, args, { cwd, env, timeout = 30000 } = {}) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(command, args, {
      cwd,
      env,
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      try { child.kill(); } catch {}
    }, timeout);
    child.stdout.on('data', chunk => { stdout += chunk.toString('utf8'); });
    child.stderr.on('data', chunk => { stderr += chunk.toString('utf8'); });
    child.on('error', err => {
      clearTimeout(timer);
      rejectPromise(err);
    });
    child.on('close', (status, signal) => {
      clearTimeout(timer);
      if (timedOut) {
        rejectPromise(new Error(`${command} timed out after ${timeout}ms`));
      } else {
        resolvePromise({ status, signal, stdout, stderr, error: null });
      }
    });
  });
}

async function run(command, args, cwd, env) {
  const result = await execAsync(command, args, { cwd, env, timeout: 30000 });
  assert.ifError(result.error);
  assert.equal(result.status, 0, `${command}: ${result.stderr || result.stdout}`);
  return result.stdout.trim();
}

async function fixture(t) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'zgstokenbar-cleanup-test-'));
  const taskId = `cleanup-test-${randomUUID().replaceAll('-', '')}`;
  const output = path.join(os.tmpdir(), `zgstokenbar-${taskId}-${randomUUID().replaceAll('-', '')}`);
  const repo = path.join(base, 'repo');
  fs.cpSync(templateRepo, repo, { recursive: true });
  fs.mkdirSync(path.join(output, 'nested'), { recursive: true });
  fs.writeFileSync(path.join(output, 'nested', 'artifact.txt'), 'task-owned data');
  fs.writeFileSync(path.join(output, 'literal [1].txt'), 'literal filename');
  const script = path.join(repo, 'scripts', 'cleanup-task.ps1');
  const env = { ...process.env, GIT_CONFIG_GLOBAL: path.join(base, 'gitconfig'), GIT_CONFIG_NOSYSTEM: '1', GIT_TERMINAL_PROMPT: '0' };
  const git = (...args) => run('git', args, repo, env);
  const commit = templateCommit;
  const branch = fixtureBranch;
  const manifest = path.join(repo, 'release', 'task-cleanup', taskId, 'manifest.json');
  const scope = { schemaVersion: 1, taskId, temporaryRoots: [output], localBranches: [{ name: branch, commit }] };
  const save = () => {
    fs.mkdirSync(path.dirname(manifest), { recursive: true });
    fs.writeFileSync(manifest, JSON.stringify(scope));
  };
  save();
  const invoke = async (...args) => {
    const result = await execAsync('pwsh', ['-NoProfile', '-NonInteractive', '-File', script, '-Manifest', manifest, ...args],
      { cwd: repo, env, timeout: 30000 });
    assert.ifError(result.error);
    assert.ok(result.stdout.trim().startsWith('{'), result.stderr || result.stdout);
    return { ...result, receipt: JSON.parse(result.stdout) };
  };
  t.after(() => {
    // These are exclusively synthetic test fixtures, never a user cleanup manifest.
    fs.rmSync(output, { recursive: true, force: true });
    fs.rmSync(base, { recursive: true, force: true });
  });
  return { base, repo, output, script, manifest, scope, save, invoke, git, branch, commit, env };
}

async function rejected(result, f) {
  assert.notEqual(result.status, 0);
  assert.equal(result.receipt.ok, false);
  assert.ok(result.receipt.errors.length > 0);
  assert.ok(fs.existsSync(path.join(f.output, 'nested', 'artifact.txt')));
  assert.equal(await f.git('rev-parse', `refs/heads/${f.branch}`), f.scope.localBranches[0].commit);
}

describe('task-cleanup', { concurrency: 4 }, () => {
  before(async () => {
    templateRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'zgstokenbar-cleanup-tpl-'));
    templateRepo = path.join(templateRoot, 'repo');
    fs.mkdirSync(path.join(templateRepo, 'scripts'), { recursive: true });
    fs.copyFileSync(scriptSource, path.join(templateRepo, 'scripts', 'cleanup-task.ps1'));
    const env = {
      ...process.env,
      GIT_CONFIG_GLOBAL: path.join(templateRoot, 'gitconfig'),
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_TERMINAL_PROMPT: '0',
    };
    const git = (...args) => run('git', args, templateRepo, env);
    await git('init', '-b', 'main');
    await git('config', 'user.name', 'Cleanup fixture');
    await git('config', 'user.email', 'cleanup@example.test');
    await git('add', 'scripts/cleanup-task.ps1');
    await git('commit', '-m', 'fixture');
    templateCommit = await git('rev-parse', 'HEAD');
    await git('update-ref', 'refs/remotes/origin/main', templateCommit);
    await git('branch', fixtureBranch);
  });

  after(() => {
    if (templateRoot) {
      fs.rmSync(templateRoot, { recursive: true, force: true });
    }
  });
  test('cleanup previews exact scope, applies with closed stdin, and is idempotent', async t => {
    const f = await fixture(t);
    const preview = await f.invoke();
    assert.equal(preview.status, 0, JSON.stringify(preview.receipt));
    assert.equal(preview.receipt.mode, 'preview');
    assert.match(preview.receipt.planHash, /^[0-9a-f]{64}$/);
    assert.equal(preview.receipt.temporaryRoots[0].files, 2);
    assert.equal(preview.receipt.temporaryRoots[0].bytes, Buffer.byteLength('task-owned data') + Buffer.byteLength('literal filename'));
    assert.ok(fs.existsSync(f.output));
    assert.equal(await f.git('rev-parse', `refs/heads/${f.branch}`), f.commit);
    const applied = await f.invoke('-Apply', '-ExpectedPlanHash', preview.receipt.planHash);
    assert.equal(applied.status, 0, JSON.stringify(applied.receipt));
    assert.equal(applied.receipt.ok, true);
    assert.equal(applied.receipt.temporaryRoots[0].status, 'removed');
    assert.equal(applied.receipt.localBranches[0].status, 'removed');
    assert.equal(fs.existsSync(f.output), false);
    assert.equal(await f.git('branch', '--list', f.branch), '');
    const repeated = await f.invoke('-Apply', '-ExpectedPlanHash', preview.receipt.planHash);
    assert.equal(repeated.status, 0, JSON.stringify(repeated.receipt));
    assert.equal(repeated.receipt.temporaryRoots[0].status, 'absent');
    assert.equal(repeated.receipt.localBranches[0].status, 'absent');
    assert.equal(JSON.parse(fs.readFileSync(path.join(path.dirname(f.manifest), 'result.json'))).ok, true);
  });

  test('cleanup refuses changed plans and missing plan hashes before any deletion', async t => {
    const f = await fixture(t);
    const preview = await f.invoke();
    await rejected(await f.invoke('-Apply'), f);
    fs.writeFileSync(path.join(f.output, 'new-file.txt'), 'created after preview');
    await rejected(await f.invoke('-Apply', '-ExpectedPlanHash', preview.receipt.planHash), f);
    assert.ok(fs.existsSync(path.join(f.output, 'new-file.txt')));
  });

  test('cleanup refuses workspace paths, other task names and unregistered manifest fields', async t => {
    const f = await fixture(t);
    f.scope.temporaryRoots = [f.repo];
    f.save();
    await rejected(await f.invoke(), f);
    f.scope.temporaryRoots = [f.output];
    f.scope.taskId = 'someone-else';
    f.save();
    await rejected(await f.invoke(), f);
    f.scope.taskId = path.basename(path.dirname(f.manifest));
    f.scope.allowOutsideTemp = true;
    f.save();
    await rejected(await f.invoke(), f);
  });

  test('cleanup refuses a nested junction without following or deleting its target', async t => {
    const f = await fixture(t);
    const protectedDirectory = path.join(f.base, 'protected');
    fs.mkdirSync(protectedDirectory);
    fs.writeFileSync(path.join(protectedDirectory, 'keep.txt'), 'must survive');
    fs.symlinkSync(protectedDirectory, path.join(f.output, 'linked'), process.platform === 'win32' ? 'junction' : 'dir');
    await rejected(await f.invoke(), f);
    assert.equal(fs.readFileSync(path.join(protectedDirectory, 'keep.txt'), 'utf8'), 'must survive');
  });

  test('cleanup refuses a redirected output root and protects branches used by another worktree', async t => {
    const f = await fixture(t);
    const moved = path.join(f.base, 'moved-output');
    fs.renameSync(f.output, moved);
    fs.symlinkSync(moved, f.output, process.platform === 'win32' ? 'junction' : 'dir');
    await rejected(await f.invoke(), f);
    fs.unlinkSync(f.output);
    fs.renameSync(moved, f.output);
    await f.git('worktree', 'add', path.join(f.base, 'other-worktree'), f.branch);
    await rejected(await f.invoke(), f);
  });

  test('cleanup binds preview to the entry script and file contents', async t => {
    const f = await fixture(t);
    const preview = await f.invoke();
    fs.appendFileSync(f.script, '\n# changed after preview\n');
    await rejected(await f.invoke('-Apply', '-ExpectedPlanHash', preview.receipt.planHash), f);
    const next = await f.invoke();
    fs.writeFileSync(path.join(f.output, 'nested', 'artifact.txt'), 'edited task data');
    await rejected(await f.invoke('-Apply', '-ExpectedPlanHash', next.receipt.planHash), f);
  });

  test('cleanup refuses checked-out, unmerged and changed branch tips', async t => {
    const f = await fixture(t);
    await f.git('switch', f.branch);
    await rejected(await f.invoke(), f);
    fs.writeFileSync(path.join(f.repo, 'unmerged.txt'), 'unmerged');
    await f.git('add', 'unmerged.txt');
    await f.git('commit', '-m', 'unmerged task work');
    await f.git('switch', 'main');
    const changed = await f.invoke();
    assert.notEqual(changed.status, 0);
    assert.ok(fs.existsSync(path.join(f.output, 'nested', 'artifact.txt')));
    f.scope.localBranches[0].commit = await f.git('rev-parse', `refs/heads/${f.branch}`);
    f.save();
    await rejected(await f.invoke(), f);
  });

  test('cleanup requires the task commit in both local and remote main', async t => {
    const f = await fixture(t);
    await f.git('switch', f.branch);
    fs.writeFileSync(path.join(f.repo, 'task.txt'), 'task');
    await f.git('add', 'task.txt');
    await f.git('commit', '-m', 'task');
    f.scope.localBranches[0].commit = await f.git('rev-parse', 'HEAD');
    await f.git('switch', 'main');
    await f.git('merge', '--ff-only', f.branch);
    f.save();
    await rejected(await f.invoke(), f);
  });

  test('cleanup detects an in-use file and exits instead of waiting for input', async t => {
    const f = await fixture(t);
    const preview = await f.invoke();
    assert.equal(preview.status, 0, JSON.stringify(preview.receipt));
    const wrapper = path.join(f.base, 'hold-file.ps1');
    fs.writeFileSync(wrapper, `#Requires -Version 7.0
param([string] $File, [string] $Script, [string] $Manifest, [string] $Hash)
$held = [IO.File]::Open($File, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
try { & pwsh -NoProfile -NonInteractive -File $Script -Manifest $Manifest -Apply -ExpectedPlanHash $Hash; $code = $LASTEXITCODE }
finally { $held.Dispose() }
exit $code
`);
    const result = await execAsync('pwsh', ['-NoProfile', '-NonInteractive', '-File', wrapper,
      '-File', path.join(f.output, 'nested', 'artifact.txt'), '-Script', f.script, '-Manifest', f.manifest,
      '-Hash', preview.receipt.planHash], { cwd: f.repo, env: f.env, timeout: 30000 });
    assert.ifError(result.error);
    await rejected({ ...result, receipt: JSON.parse(result.stdout) }, f);
  });

  test('cleanup fails closed when an ancestor cannot be inspected', async t => {
    const f = await fixture(t);
    const wrapper = path.join(f.base, 'deny-metadata.ps1');
    fs.writeFileSync(wrapper, `#Requires -Version 7.0
param([string] $Script, [string] $Manifest)
function Get-Item {
  [CmdletBinding()]
  param([string] $LiteralPath, [switch] $Force)
  if ($LiteralPath.TrimEnd('\\', '/') -eq [IO.Path]::GetTempPath().TrimEnd('\\', '/')) {
    Write-Error 'Synthetic metadata access denied' -Category PermissionDenied
    return
  }
  Microsoft.PowerShell.Management\\Get-Item @PSBoundParameters
}
& $Script -Manifest $Manifest
exit $LASTEXITCODE
`);
    const result = await execAsync('pwsh', ['-NoProfile', '-NonInteractive', '-File', wrapper,
      '-Script', f.script, '-Manifest', f.manifest], { cwd: f.repo, env: f.env, timeout: 30000 });
    assert.ifError(result.error);
    await rejected({ ...result, receipt: JSON.parse(result.stdout) }, f);
  });

  test('cleanup removes Hidden and ReadOnly task-owned temp files and directories cleanly', async t => {
    const f = await fixture(t);
    const hiddenFile = path.join(f.output, 'hidden-readonly.txt');
    const roDir = path.join(f.output, 'ro-sub');
    fs.mkdirSync(roDir, { recursive: true });
    const roNested = path.join(roDir, 'nested-ro.txt');
    fs.writeFileSync(hiddenFile, 'secret temp');
    fs.writeFileSync(roNested, 'readonly temp');
    const markResult = await execAsync('pwsh', ['-NoProfile', '-NonInteractive', '-Command', `
      [IO.File]::SetAttributes('${hiddenFile.replaceAll("'", "''")}', [IO.FileAttributes]::Hidden -bor [IO.FileAttributes]::ReadOnly)
      [IO.File]::SetAttributes('${roNested.replaceAll("'", "''")}', [IO.FileAttributes]::ReadOnly)
      [IO.File]::SetAttributes('${roDir.replaceAll("'", "''")}', [IO.FileAttributes]::ReadOnly)
    `], { cwd: f.repo, env: f.env, timeout: 15000 });
    assert.equal(markResult.status, 0, markResult.stderr || markResult.stdout);

    const preview = await f.invoke();
    assert.equal(preview.status, 0, JSON.stringify(preview.receipt));
    assert.equal(preview.receipt.temporaryRoots[0].files, 4);

    const applied = await f.invoke('-Apply', '-ExpectedPlanHash', preview.receipt.planHash);
    assert.equal(applied.status, 0, JSON.stringify(applied.receipt));
    assert.equal(applied.receipt.ok, true);
    assert.equal(applied.receipt.temporaryRoots[0].status, 'removed');
    assert.equal(applied.receipt.temporaryRoots[0].filesRemoved, 4);
    assert.equal(fs.existsSync(f.output), false);
  });

  test('cleanup deletes merged branch cleanly even when HEAD is checked out on another unrelated branch', async t => {
    const f = await fixture(t);
    // Create an unrelated branch with a diverged commit and switch HEAD to it
    await f.git('switch', '-c', 'feature/unrelated-head');
    fs.writeFileSync(path.join(f.repo, 'other-head.txt'), 'diverged');
    await f.git('add', 'other-head.txt');
    await f.git('commit', '-m', 'diverged head commit');
    // Ensure main + origin/main contain a commit ahead of unrelated-head? Actually codex/cleanup-fixture
    // is already an ancestor of main & origin/main, let's also advance codex/cleanup-fixture + main + origin/main
    // so codex/cleanup-fixture is NOT an ancestor of HEAD (feature/unrelated-head)!
    await f.git('switch', 'main');
    fs.writeFileSync(path.join(f.repo, 'main-only.txt'), 'merged on main');
    await f.git('add', 'main-only.txt');
    await f.git('commit', '-m', 'main advance');
    const newMainCommit = await f.git('rev-parse', 'HEAD');
    await f.git('update-ref', 'refs/remotes/origin/main', newMainCommit);
    await f.git('branch', '-f', f.branch, newMainCommit);
    await f.git('switch', 'feature/unrelated-head');
    f.scope.localBranches[0].commit = newMainCommit;
    f.save();

    const preview = await f.invoke();
    assert.equal(preview.status, 0, JSON.stringify(preview.receipt));
    const applied = await f.invoke('-Apply', '-ExpectedPlanHash', preview.receipt.planHash);
    assert.equal(applied.status, 0, JSON.stringify(applied.receipt));
    assert.equal(applied.receipt.ok, true);
    assert.equal(applied.receipt.localBranches[0].status, 'removed');
    assert.equal(await f.git('branch', '--list', f.branch), '');
    assert.equal(await f.git('rev-parse', '--abbrev-ref', 'HEAD'), 'feature/unrelated-head');
  });

  test('cleanup rejects duplicate entries and >16 entry limit before deleting anything', async t => {
    const f = await fixture(t);

    // Duplicate temporaryRoots
    f.scope.temporaryRoots = [f.output, f.output];
    f.save();
    await rejected(await f.invoke(), f);

    // Duplicate localBranches
    f.scope.temporaryRoots = [f.output];
    f.scope.localBranches = [{ name: f.branch, commit: f.commit }, { name: f.branch, commit: f.commit }];
    f.save();
    await rejected(await f.invoke(), f);

    // >16 temporaryRoots
    f.scope.localBranches = [{ name: f.branch, commit: f.commit }];
    f.scope.temporaryRoots = Array.from({ length: 17 }, (_, i) =>
      path.join(os.tmpdir(), `zgstokenbar-${f.scope.taskId}-${String(i).padStart(32, '0')}`),
    );
    f.save();
    await rejected(await f.invoke(), f);

    // >16 localBranches
    f.scope.temporaryRoots = [f.output];
    f.scope.localBranches = Array.from({ length: 17 }, (_, i) => ({
      name: `codex/extra-${i}`,
      commit: f.commit,
    }));
    f.save();
    await rejected(await f.invoke(), f);
  });
});
