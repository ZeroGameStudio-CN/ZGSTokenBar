import { createHash, randomUUID } from 'node:crypto';
import {
  cpSync,
  existsSync,
  linkSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { spawn, spawnSync } from 'node:child_process';
import { availableParallelism, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export function parseGateOptions(argv = process.argv.slice(2), env = process.env) {
  const modeArg = argv.find(arg => arg.startsWith('--mode='));
  const mode = modeArg ? modeArg.slice('--mode='.length) : 'all';
  if (!['all', 'tests', 'package'].includes(mode)) {
    return {
      ok: false,
      exitCode: 1,
      error: `Unsupported graduation gate mode: ${mode}. Expected all, tests, or package.`,
    };
  }
  const runTests = mode === 'all' || mode === 'tests';
  const runPackage = mode === 'all' || mode === 'package';
  const hasSmoke = argv.includes('--smoke');
  const hasFullCaptures = argv.includes('--full-captures');
  const requireSignature = env.ZTB_REQUIRE_SIGNATURE === '1';

  let exportRelease = null;
  let exportCount = 0;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--export-release') {
      exportCount += 1;
      const next = argv[i + 1];
      if (!next || next.startsWith('--')) {
        return {
          ok: false,
          exitCode: 2,
          error: '--export-release requires a destination directory path.',
        };
      }
      exportRelease = next.trim();
      i += 1;
    } else if (arg.startsWith('--export-release=')) {
      exportCount += 1;
      const value = arg.slice('--export-release='.length).trim();
      if (!value) {
        return {
          ok: false,
          exitCode: 2,
          error: '--export-release requires a destination directory path.',
        };
      }
      exportRelease = value;
    }
  }
  if (exportCount > 1) {
    return {
      ok: false,
      exitCode: 2,
      error: '--export-release may only be specified once.',
    };
  }
  if (exportRelease && !runPackage) {
    return {
      ok: false,
      exitCode: 2,
      error: '--export-release requires --mode=all or --mode=package.',
    };
  }

  if (hasSmoke && hasFullCaptures) {
    return {
      ok: false,
      exitCode: 2,
      error: 'Conflicting capture flags: --smoke cannot be combined with --full-captures.',
    };
  }
  if (hasSmoke && requireSignature) {
    return {
      ok: false,
      exitCode: 2,
      error: 'Conflicting capture flags: --smoke cannot be used when ZTB_REQUIRE_SIGNATURE=1 requires full captures.',
    };
  }
  if (hasFullCaptures && !runTests) {
    return {
      ok: false,
      exitCode: 2,
      error: '--full-captures requires --mode=all or --mode=tests.',
    };
  }

  const smokeCaptures = !hasFullCaptures && !requireSignature;
  const reuseCache = argv.includes('--reuse-cache');
  return {
    ok: true,
    mode,
    runTests,
    runPackage,
    hasSmoke,
    hasFullCaptures,
    requireSignature,
    smokeCaptures,
    reuseCache,
    exportRelease,
  };
}

function defaultDetectSccache() {
  const probe = spawnSync('sccache', ['--version'], {
    encoding: 'utf8',
    windowsHide: true,
    timeout: 3000,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  return !probe.error && probe.status === 0 ? 'sccache' : null;
}

export function resolveCompilerCacheEnv(
  env = process.env,
  { detectSccache = defaultDetectSccache } = {},
) {
  if (env.ZTB_NO_SCCACHE === '1') {
    return { enabled: false, reason: 'disabled', wrapper: null, envOverrides: {} };
  }
  if (typeof env.RUSTC_WRAPPER === 'string' && env.RUSTC_WRAPPER.trim().length > 0) {
    return { enabled: false, reason: 'preset', wrapper: env.RUSTC_WRAPPER.trim(), envOverrides: {} };
  }
  const wrapper = detectSccache();
  if (!wrapper) {
    return { enabled: false, reason: 'not_found', wrapper: null, envOverrides: {} };
  }
  return {
    enabled: true,
    reason: 'detected',
    wrapper,
    envOverrides: {
      RUSTC_WRAPPER: wrapper,
      CARGO_INCREMENTAL: '0',
    },
  };
}

export function validateExportReleaseDir(targetPath, repoRoot, artifactsPath = null) {
  const resolved = resolve(targetPath);
  const norm = p => (process.platform === 'win32' ? resolve(p).toLowerCase() : resolve(p));
  const normTarget = norm(resolved);
  const normRepo = norm(repoRoot);
  if (normTarget === normRepo || normTarget.startsWith(join(normRepo, '.git'))) {
    throw new Error(`--export-release cannot target repository root or .git: ${resolved}`);
  }
  if (artifactsPath) {
    const normArt = norm(artifactsPath);
    if (normTarget === normArt || normTarget.startsWith(normArt + (process.platform === 'win32' ? '\\' : '/'))) {
      throw new Error(`--export-release cannot be inside temporary gate artifacts: ${resolved}`);
    }
  }
  if (existsSync(resolved)) {
    const stat = lstatSync(resolved);
    if (stat.isSymbolicLink()) {
      throw new Error(`--export-release target must not be a symlink: ${resolved}`);
    }
    if (!stat.isDirectory()) {
      throw new Error(`--export-release target already exists and is not a directory: ${resolved}`);
    }
    if (readdirSync(resolved).length > 0) {
      throw new Error(`--export-release target directory must be empty: ${resolved}`);
    }
  }
  return resolved;
}

function sha256File(filePath) {
  return createHash('sha256').update(readFileSync(filePath)).digest('hex');
}

export function exportVerifiedRelease({
  portableOutput,
  exportDir,
  productVersion,
  repoRoot,
  mode,
}) {
  const validatedDir = validateExportReleaseDir(exportDir, repoRoot, portableOutput);
  mkdirSync(validatedDir, { recursive: true });
  const appDirName = `ZGSTokenBar-v${productVersion}`;
  const zipName = `ZGSTokenBar-Portable-v${productVersion}.zip`;
  const checksumName = `ZGSTokenBar-v${productVersion}-SHA256.txt`;

  cpSync(join(portableOutput, appDirName), join(validatedDir, appDirName), { recursive: true });
  cpSync(join(portableOutput, zipName), join(validatedDir, zipName));
  cpSync(join(portableOutput, checksumName), join(validatedDir, checksumName));

  const appSha256 = sha256File(join(validatedDir, appDirName, 'ZGSTokenBar.exe'));
  const cliSha256 = sha256File(join(validatedDir, appDirName, 'ZGSTokenBar.Cli.exe'));
  const zipSha256 = sha256File(join(validatedDir, zipName));

  const manifestText = readFileSync(join(validatedDir, checksumName), 'utf8').toLowerCase();
  for (const [label, expectedHash] of [
    ['ZGSTokenBar.exe', appSha256],
    ['ZGSTokenBar.Cli.exe', cliSha256],
    [zipName, zipSha256],
  ]) {
    if (!manifestText.includes(expectedHash)) {
      throw new Error(`Exported ${label} SHA-256 (${expectedHash}) missing from ${checksumName}`);
    }
  }

  let commit = '';
  const gitHead = spawnSync('git', ['rev-parse', 'HEAD'], {
    cwd: repoRoot,
    encoding: 'utf8',
    windowsHide: true,
    timeout: 5000,
  });
  if (!gitHead.error && gitHead.status === 0) {
    commit = gitHead.stdout.trim();
  }

  const metadata = {
    schemaVersion: 1,
    version: productVersion,
    commit,
    mode,
    exportedAt: new Date().toISOString(),
    appSha256,
    cliSha256,
    zipSha256,
  };
  writeFileSync(join(validatedDir, 'verified-export.json'), `${JSON.stringify(metadata, null, 2)}\n`, 'utf8');
  return { exportDir: validatedDir, metadata };
}

export function resolveReuseCacheDir(
  repoRoot = process.cwd(),
  baseTmpDir = tmpdir(),
  { platform = process.platform, env = {} } = {},
) {
  if (typeof env?.ZTB_REUSE_CACHE_DIR === 'string' && env.ZTB_REUSE_CACHE_DIR.trim().length > 0) {
    return resolve(env.ZTB_REUSE_CACHE_DIR.trim());
  }
  const resolvedRoot = resolve(repoRoot);
  const normalizedRoot = platform === 'win32' ? resolvedRoot.toLowerCase() : resolvedRoot;
  const hash12 = createHash('sha256').update(normalizedRoot).digest('hex').slice(0, 12);
  return join(baseTmpDir, `zgstokenbar-verify-cache-${hash12}`);
}

export function isProcessAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error?.code === 'EPERM';
  }
}

function readLockMetadata(lockPath) {
  try {
    const raw = readFileSync(lockPath, 'utf8').trim();
    if (!raw) return { missing: false, parsed: null };
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      return { missing: false, parsed: null };
    }
    return { missing: false, parsed };
  } catch (error) {
    if (error?.code === 'ENOENT') return { missing: true, parsed: null };
    return { missing: false, parsed: null };
  }
}

const MAX_RECLAIM_DEPTH = 4;

function isValidLockMetadata(parsed) {
  return Boolean(
    parsed
    && typeof parsed === 'object'
    && !Array.isArray(parsed)
    && Number.isInteger(parsed.pid)
    && parsed.pid > 0
    && typeof parsed.token === 'string'
    && parsed.token.length > 0,
  );
}

function makeCacheLockError(message) {
  const lockError = new Error(message);
  lockError.code = 'ECACHELOCKED';
  return lockError;
}

function acquireAtomicLockFile(cacheDir, lockPath, {
  repoRoot = process.cwd(),
  pid = process.pid,
  isAlive = isProcessAlive,
  now = Date.now,
  depth = 0,
  onBeforeReclaim = null,
  onAfterReclaimGuard = null,
  staleTargetToken = null,
} = {}) {
  mkdirSync(cacheDir, { recursive: true });
  const token = randomUUID();
  const payload = JSON.stringify({
    pid,
    token,
    repoRoot: resolve(repoRoot),
    ...(staleTargetToken ? { staleToken: staleTargetToken } : {}),
    createdAt: new Date(now()).toISOString(),
  });
  const tmpPath = join(cacheDir, `.cache.lock.${pid}.${token}.tmp`);

  writeFileSync(tmpPath, payload, { encoding: 'utf8', flag: 'wx' });

  const buildHandle = () => {
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      process.off('exit', release);
      try {
        const current = readLockMetadata(lockPath);
        if (!current.missing && isValidLockMetadata(current.parsed)
          && current.parsed.token === token && current.parsed.pid === pid) {
          unlinkSync(lockPath);
        }
      } catch (error) {
        if (error?.code !== 'ENOENT') {
          console.warn(`Could not remove cache lock ${lockPath}: ${error.message}`);
        }
      }
    };
    process.once('exit', release);
    return { lockPath, token, release };
  };

  const tryLinkLock = () => {
    try {
      linkSync(tmpPath, lockPath);
      return true;
    } catch (error) {
      if (error?.code === 'EEXIST') return false;
      throw error;
    }
  };

  try {
    for (let attempt = 0; attempt < 3; attempt++) {
      if (tryLinkLock()) {
        return buildHandle();
      }

      const existing = readLockMetadata(lockPath);
      if (existing.missing) continue;

      if (!isValidLockMetadata(existing.parsed)) {
        throw makeCacheLockError(
          `Reuse cache lock is unreadable or corrupt (${lockPath}). Inspect and remove it manually, or omit --reuse-cache.`,
        );
      }

      const holderPid = existing.parsed.pid;
      const staleToken = existing.parsed.token;
      if (isAlive(holderPid)) {
        throw makeCacheLockError(
          `Reuse cache is already locked by active PID ${holderPid} (${lockPath}). Wait for the other run to finish or omit --reuse-cache.`,
        );
      }

      if (depth >= MAX_RECLAIM_DEPTH) {
        throw makeCacheLockError(
          `Reuse cache stale lock reclaim depth exceeded (${lockPath}). Inspect and remove stale lock files manually, or omit --reuse-cache.`,
        );
      }

      if (depth === 0 && typeof onBeforeReclaim === 'function') {
        onBeforeReclaim({ lockPath, staleToken, holderPid });
      }

      const staleHash = createHash('sha256').update(staleToken).digest('hex').slice(0, 16);
      const reclaimPath = join(cacheDir, `.cache.lock.reclaim.${staleHash}`);
      const guard = acquireAtomicLockFile(cacheDir, reclaimPath, {
        repoRoot,
        pid,
        isAlive,
        now,
        depth: depth + 1,
        staleTargetToken: staleToken,
      });

      try {
        if (depth === 0 && typeof onAfterReclaimGuard === 'function') {
          onAfterReclaimGuard({ lockPath, reclaimPath, staleToken });
        }
        const current = readLockMetadata(lockPath);
        if (current.missing) continue;
        if (!isValidLockMetadata(current.parsed)) {
          throw makeCacheLockError(
            `Reuse cache lock is unreadable or corrupt (${lockPath}). Inspect and remove it manually, or omit --reuse-cache.`,
          );
        }
        if (current.parsed.token !== staleToken || isAlive(current.parsed.pid)) {
          continue;
        }
        try {
          unlinkSync(lockPath);
        } catch (unlinkError) {
          if (unlinkError?.code !== 'ENOENT') throw unlinkError;
        }
        if (tryLinkLock()) {
          return buildHandle();
        }
      } finally {
        guard.release();
      }
    }

    throw makeCacheLockError(
      `Reuse cache lock could not be acquired due to concurrent contention (${lockPath}).`,
    );
  } finally {
    try {
      unlinkSync(tmpPath);
    } catch {}
  }
}

export function acquireCacheLock(cacheDir, {
  repoRoot = process.cwd(),
  pid = process.pid,
  isAlive = isProcessAlive,
  now = Date.now,
  onBeforeReclaim = null,
  onAfterReclaimGuard = null,
} = {}) {
  const lockPath = join(cacheDir, 'cache.lock');
  return acquireAtomicLockFile(cacheDir, lockPath, {
    repoRoot,
    pid,
    isAlive,
    now,
    depth: 0,
    onBeforeReclaim,
    onAfterReclaimGuard,
  });
}

function readWorkspaceVersion(repoRoot) {
  const cargoToml = readFileSync(join(repoRoot, 'Cargo.toml'), 'utf8');
  const match = cargoToml.match(/\[workspace\.package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m);
  return match?.[1]?.trim() ?? '';
}

async function runGate() {
  const options = parseGateOptions(process.argv.slice(2), process.env);
  if (!options.ok) {
    console.error(options.error);
    process.exit(options.exitCode);
  }
  const { mode, runTests, runPackage, reuseCache, exportRelease } = options;

  const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
  const productVersion = readWorkspaceVersion(repoRoot);
  if (!productVersion) {
    console.error('Cargo.toml does not define [workspace.package] version.');
    process.exit(1);
  }

  let validatedExportDir = null;
  if (exportRelease) {
    try {
      validatedExportDir = validateExportReleaseDir(exportRelease, repoRoot);
    } catch (error) {
      console.error(error.message);
      process.exit(2);
    }
  }

  const compilerCache = resolveCompilerCacheEnv(process.env);
  const childEnv = { ...process.env, ...compilerCache.envOverrides };
  if (compilerCache.enabled) {
    console.log(`[cache] sccache enabled (${compilerCache.wrapper}, CARGO_INCREMENTAL=0)`);
  }

  const testFiles = readdirSync(join(repoRoot, 'scripts'))
    .filter(file => file.endsWith('.test.mjs'))
    .sort()
    .map(file => `scripts/${file}`);
  const cleanupTestFiles = testFiles.filter(file => file.includes('cleanup'));
  const fastTestFiles = testFiles.filter(file => !file.includes('cleanup'));

  const artifactsPath = mkdtempSync(join(tmpdir(), 'zgstokenbar-verify-'));
  if (validatedExportDir) {
    try {
      validateExportReleaseDir(validatedExportDir, repoRoot, artifactsPath);
    } catch (error) {
      rmSync(artifactsPath, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
      console.error(error.message);
      process.exit(2);
    }
  }
  const buildArtifactsPath = reuseCache
    ? resolveReuseCacheDir(repoRoot, tmpdir(), { env: process.env })
    : join(artifactsPath, 'cargo-target');
  let cacheLock = null;
  if (reuseCache) {
    try {
      cacheLock = acquireCacheLock(buildArtifactsPath, { repoRoot });
    } catch (error) {
      rmSync(artifactsPath, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
      console.error(error.message);
      process.exit(2);
    }
  }
  const portableOutput = join(artifactsPath, 'portable-release');
  const cliOutput = join(portableOutput, `ZGSTokenBar-v${productVersion}`);
  const retiredCommandsOutput = join(artifactsPath, 'retired-commands');
  let artifactsRemoved = false;
  const activeChildren = new Set();

  function removeArtifacts() {
    if (artifactsRemoved) return;
    artifactsRemoved = true;
    try {
      rmSync(artifactsPath, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    } catch (error) {
      console.warn(`Could not remove temporary build artifacts: ${error.message}`);
    }
  }

  let terminating = false;
  function handleSignal(signal) {
    if (terminating) return;
    terminating = true;
    for (const child of activeChildren) {
      try { child.kill(); } catch {}
    }
    cacheLock?.release();
    removeArtifacts();
    process.exit(signal === 'SIGINT' ? 130 : 143);
  }
  process.once('SIGINT', () => handleSignal('SIGINT'));
  process.once('SIGTERM', () => handleSignal('SIGTERM'));

  function formatDuration(ms) {
    const seconds = ms / 1000;
    if (seconds < 60) return `${seconds.toFixed(1)}s`;
    const minutes = Math.floor(seconds / 60);
    const remainder = (seconds % 60).toFixed(1);
    return `${minutes}m ${remainder}s`;
  }

  function runCommand(command, args, { buffered = false, envOverride = null } = {}) {
    const startedAt = Date.now();
    const label = `${command} ${args.join(' ')}`;
    if (!buffered) {
      console.log(`\n> ${label}`);
    }
    const effectiveEnv = envOverride ? { ...childEnv, ...envOverride } : childEnv;
    if (envOverride) {
      for (const [k, v] of Object.entries(envOverride)) {
        if (v === undefined) delete effectiveEnv[k];
      }
    }

    return new Promise((resolvePromise) => {
      const child = spawn(command, args, {
        cwd: repoRoot,
        env: effectiveEnv,
        windowsHide: true,
        stdio: buffered ? ['ignore', 'pipe', 'pipe'] : 'inherit',
      });
      activeChildren.add(child);
      const chunks = [];
      if (buffered) {
        child.stdout.on('data', chunk => chunks.push({ stream: 'stdout', chunk }));
        child.stderr.on('data', chunk => chunks.push({ stream: 'stderr', chunk }));
      }

      let settled = false;
      const finish = (code, errorMessage = null) => {
        if (settled) return;
        settled = true;
        activeChildren.delete(child);
        const elapsed = formatDuration(Date.now() - startedAt);
        if (buffered) {
          console.log(`\n> ${label} (${elapsed})`);
          for (const entry of chunks) {
            (entry.stream === 'stderr' ? process.stderr : process.stdout).write(entry.chunk);
          }
        } else {
          console.log(`  [${elapsed}]`);
        }
        if (errorMessage) {
          console.error(errorMessage);
        }
        resolvePromise(code);
      };

      child.on('error', error => finish(1, error.message));
      child.on('close', (code, signal) => {
        if (signal) {
          finish(1, `Command terminated by signal ${signal}: ${label}`);
        } else {
          finish(code ?? 1);
        }
      });
    });
  }

  async function runChain(steps, optionsArg) {
    for (const [command, args] of steps) {
      const code = await runCommand(command, args, optionsArg);
      if (code !== 0) return code;
    }
    return 0;
  }

  async function runParallel(tasks) {
    const codes = await Promise.all(tasks.map(task => task()));
    return codes.find(code => code !== 0) ?? 0;
  }

  const gateStartedAt = Date.now();
  let failureCode = 0;
  try {
    // Phase 0: instant (~0.2s) fail-fast on static checks; fast Node tests overlap with Rust builds.
    failureCode = await runCommand('node', ['scripts/graduation-static-checks.mjs'], { buffered: true });

    const cleanupConcurrency = String(Math.max(2, Math.min(4, availableParallelism())));
    const runFastTests = () => runCommand('node', ['--test', ...fastTestFiles], { buffered: true });
    const runCleanupTests = () => runCommand(
      'node',
      ['--test', `--test-concurrency=${cleanupConcurrency}`, ...cleanupTestFiles],
      { buffered: true },
    );
    const warmLocalTestEnv = (targetDir) => (
      reuseCache && !process.env.CI && existsSync(join(targetDir, 'debug', 'deps'))
        ? { CARGO_INCREMENTAL: '1', RUSTC_WRAPPER: undefined }
        : null
    );
    const canParallelTestAndPackage = mode === 'all' && availableParallelism() >= 8;

    if (failureCode === 0 && canParallelTestAndPackage) {
      // Phase 1-3 (parallel on >=8-core runs, including locked --reuse-cache): separate Cargo
      // target subdirs saturate CPU cores without contending on the same Cargo artifact directory.
      const testTargetDir = reuseCache
        ? join(buildArtifactsPath, 'tests')
        : join(artifactsPath, 'cargo-target-tests');
      const releaseTargetDir = reuseCache
        ? join(buildArtifactsPath, 'release')
        : join(artifactsPath, 'cargo-target-release');
      const parallelTasks = [
        () => runCommand('cargo', [
          'test',
          '--workspace',
          '--locked',
          '--target-dir', testTargetDir,
        ], { buffered: true, envOverride: warmLocalTestEnv(testTargetDir) }),
        () => runCommand('pwsh', [
          '-NoProfile',
          '-File', 'scripts/build-native-portable.ps1',
          '-ReleaseDirectory', portableOutput,
          '-TargetDirectory', releaseTargetDir,
        ], { buffered: true }),
      ];
      if (fastTestFiles.length > 0) parallelTasks.push(runFastTests);
      if (cleanupTestFiles.length > 0) parallelTasks.push(runCleanupTests);
      failureCode = await runParallel(parallelTasks);
    } else {
      // Phase 1-2: Rust workspace unit + integration tests (isolated cargo target dir or locked reuse cache).
      if (failureCode === 0 && runTests) {
        const tasks = [
          () => runCommand('cargo', [
            'test',
            '--workspace',
            '--locked',
            '--target-dir', buildArtifactsPath,
          ], { buffered: mode === 'tests', envOverride: warmLocalTestEnv(buildArtifactsPath) }),
        ];
        if (fastTestFiles.length > 0) tasks.push(runFastTests);
        if (mode === 'tests' && cleanupTestFiles.length > 0) tasks.push(runCleanupTests);
        failureCode = await runParallel(tasks);
      }

      // Phase 3: Build portable Rust release package (+ cleanup tests when mode=all; fast tests when mode=package).
      if (failureCode === 0 && runPackage) {
        const phase3Tasks = [
          () => runCommand('pwsh', [
            '-NoProfile',
            '-File', 'scripts/build-native-portable.ps1',
            '-ReleaseDirectory', portableOutput,
            '-TargetDirectory', buildArtifactsPath,
          ], { buffered: true }),
        ];
        if (mode === 'package' && fastTestFiles.length > 0) phase3Tasks.push(runFastTests);
        if (mode === 'all' && cleanupTestFiles.length > 0) phase3Tasks.push(runCleanupTests);
        failureCode = await runParallel(phase3Tasks);
      }
    }

    // Verify exact 4-file portable layout before CLI acceptance.
    if (failureCode === 0 && runPackage) {
      const expectedPortableFiles = ['LICENSE', 'THIRD_PARTY_NOTICES.md', 'ZGSTokenBar.Cli.exe', 'ZGSTokenBar.exe'];
      const actualPortableFiles = existsSync(cliOutput) ? readdirSync(cliOutput).sort() : [];
      const expectedZip = join(portableOutput, `ZGSTokenBar-Portable-v${productVersion}.zip`);
      const expectedChecksums = join(portableOutput, `ZGSTokenBar-v${productVersion}-SHA256.txt`);
      if (actualPortableFiles.length !== expectedPortableFiles.length
          || expectedPortableFiles.some((file, index) => actualPortableFiles[index] !== file)) {
        console.error(`Portable package layout mismatch: ${actualPortableFiles.join(', ')}`);
        failureCode = 1;
      } else if (!existsSync(expectedZip) || !existsSync(expectedChecksums)) {
        console.error(`Missing portable archive or checksum file in ${portableOutput}`);
        failureCode = 1;
      }
    }

    // Phase 4: run acceptance against the shipped portable CLI.
    if (failureCode === 0 && runPackage) {
      const phase4Tasks = [
        () => runCommand('node', [
          'scripts/throughput-acceptance.mjs', join(cliOutput, 'ZGSTokenBar.Cli.exe'), join(artifactsPath, 'throughput-cli'),
        ], { buffered: true }),
        () => runCommand('node', [
          'scripts/retired-commands-acceptance.mjs', join(cliOutput, 'ZGSTokenBar.Cli.exe'), retiredCommandsOutput,
        ], { buffered: true }),
        () => runCommand('node', [
          'scripts/codex-accounts-acceptance.mjs', join(cliOutput, 'ZGSTokenBar.Cli.exe'), join(artifactsPath, 'codex-account-cli'),
        ], { buffered: true }),
        () => runCommand('node', [
          'scripts/config-prefs-acceptance.mjs', join(cliOutput, 'ZGSTokenBar.Cli.exe'), join(artifactsPath, 'config-prefs-cli'),
        ], { buffered: true }),
        () => runCommand('node', [
          'scripts/reset-forecast-acceptance.mjs', join(cliOutput, 'ZGSTokenBar.Cli.exe'), join(artifactsPath, 'reset-forecast-cli'),
        ], { buffered: true }),
        () => runCommand('node', [
          'scripts/mail-sync-acceptance.mjs', join(cliOutput, 'ZGSTokenBar.Cli.exe'), join(artifactsPath, 'mail-sync-cli'),
        ], { buffered: true }),
      ];
      failureCode = await runParallel(phase4Tasks);
    }

    // Phase 5: verify working tree and index whitespace hygiene after all checks finish.
    if (failureCode === 0) {
      failureCode = await runChain([
        ['git', ['diff', '--check']],
        ['git', ['diff', '--cached', '--check']],
      ]);
    }

    // Export the exact verified portable release ONLY after all phases succeed.
    if (failureCode === 0 && validatedExportDir) {
      const exported = exportVerifiedRelease({
        portableOutput,
        exportDir: validatedExportDir,
        productVersion,
        repoRoot,
        mode,
      });
      console.log(
        `\n[export] Verified portable release exported to ${exported.exportDir} (appSha256=${exported.metadata.appSha256})`,
      );
    }
  } finally {
    cacheLock?.release();
    removeArtifacts();
  }

  if (failureCode !== 0) process.exit(failureCode);
  console.log(`\nZGSTokenBar graduation gate (${mode}) passed (${formatDuration(Date.now() - gateStartedAt)})`);
}

const isMainModule = process.argv[1]
  && resolve(fileURLToPath(import.meta.url)).toLowerCase() === resolve(process.argv[1]).toLowerCase();
if (isMainModule) {
  await runGate();
}
