import { createHash, randomUUID } from 'node:crypto';
import {
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { spawn } from 'node:child_process';
import { tmpdir } from 'node:os';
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
  };
}

export function resolveReuseCacheDir(
  repoRoot = process.cwd(),
  baseTmpDir = tmpdir(),
  { platform = process.platform } = {},
) {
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

  // Publish the full JSON payload atomically via linkSync so lock files are never observable empty/partial.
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

      // Mutually exclusive stale-lock reclamation keyed to the observed dead lock's unique token.
      // Because the reclaim guard uses the exact same atomic linkSync + dead-PID takeover protocol,
      // a reclaimer killed mid-reclaim (SIGKILL) is safely taken over without concurrent-write races.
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

async function runGate() {
  const options = parseGateOptions(process.argv.slice(2), process.env);
  if (!options.ok) {
    console.error(options.error);
    process.exit(options.exitCode);
  }
  const { mode, runTests, runPackage, smokeCaptures, reuseCache } = options;

  const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
  const buildProps = readFileSync('Directory.Build.props', 'utf8');
  const productVersion = buildProps.match(/<ZGSTokenBarVersion>([^<]+)<\/ZGSTokenBarVersion>/)?.[1]?.trim();
  if (!productVersion) {
    console.error('Directory.Build.props does not define ZGSTokenBarVersion.');
    process.exit(1);
  }

  const testFiles = readdirSync('scripts')
    .filter(file => file.endsWith('.test.mjs'))
    .sort()
    .map(file => `scripts/${file}`);
  const cleanupTestFiles = testFiles.filter(file => file.includes('cleanup'));
  const fastTestFiles = testFiles.filter(file => !file.includes('cleanup'));

  const artifactsPath = mkdtempSync(join(tmpdir(), 'zgstokenbar-verify-'));
  const buildArtifactsPath = reuseCache
    ? resolveReuseCacheDir(repoRoot)
    : artifactsPath;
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
  const providerArtifactsPath = join(buildArtifactsPath, 'provider-tests');
  const portableOutput = join(artifactsPath, 'portable-release');
  const cliOutput = join(portableOutput, `ZGSTokenBar-v${productVersion}`);
  const acceptanceOutput = join(artifactsPath, 'plugin-acceptance');
  const retiredCommandsOutput = join(artifactsPath, 'retired-commands');
  const captureOutput = join(artifactsPath, 'mini-captures');
  const pluginPackage = join(artifactsPath, 'ZGSTokenBar.Plugin.AiGatewayObserver.zgsplugin');
  let artifactsRemoved = false;

  function removeArtifacts() {
    if (artifactsRemoved) return;
    artifactsRemoved = true;
    try {
      rmSync(artifactsPath, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    } catch (error) {
      console.warn(`Could not remove temporary build artifacts: ${error.message}`);
    }
  }

  function formatDuration(ms) {
    const seconds = ms / 1000;
    if (seconds < 60) return `${seconds.toFixed(1)}s`;
    const minutes = Math.floor(seconds / 60);
    const remainder = (seconds % 60).toFixed(1);
    return `${minutes}m ${remainder}s`;
  }

  function runCommand(command, args, { buffered = false } = {}) {
    const startedAt = Date.now();
    const label = `${command} ${args.join(' ')}`;
    if (!buffered) {
      console.log(`\n> ${label}`);
    }

    return new Promise((resolvePromise) => {
      const child = spawn(command, args, { stdio: buffered ? ['ignore', 'pipe', 'pipe'] : 'inherit' });
      const chunks = [];
      if (buffered) {
        child.stdout.on('data', chunk => chunks.push({ stream: 'stdout', chunk }));
        child.stderr.on('data', chunk => chunks.push({ stream: 'stderr', chunk }));
      }

      let settled = false;
      const finish = (code, errorMessage = null) => {
        if (settled) return;
        settled = true;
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

  const testsRunPrefix = [
    'run',
    '--no-build',
    '--project', 'tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj',
    '-c', 'Release',
    '--artifacts-path', buildArtifactsPath,
    '--disable-build-servers',
  ];

  const gateStartedAt = Date.now();
  let failureCode = 0;
  try {
    // Phase 0: instant fail-fast on static checks, plugin registry, and fast Node contract tests.
    failureCode = await runParallel([
      () => runCommand('node', ['scripts/graduation-static-checks.mjs'], { buffered: true }),
      () => runCommand('node', ['scripts/generate-builtin-plugin-registry.mjs', '--check'], { buffered: true }),
      () => runCommand('node', ['--test', ...fastTestFiles], { buffered: true }),
    ]);

    // Phase 1: build main test suite once; run ProviderTests (tests/all) and build process plugin package (package/all) in parallel.
    if (failureCode === 0) {
      const phase1Tasks = [
        () => runCommand('dotnet', [
          'build',
          'tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj',
          '-c', 'Release',
          '--artifacts-path', buildArtifactsPath,
          '--disable-build-servers',
        ], { buffered: true }),
      ];
      if (runTests) {
        phase1Tasks.push(() => runCommand('dotnet', [
          'run',
          '--project', 'tests/ZGSTokenBar.ProviderTests/ZGSTokenBar.ProviderTests.csproj',
          '-c', 'Release',
          '--artifacts-path', providerArtifactsPath,
          '--disable-build-servers',
        ], { buffered: true }));
      }
      if (runPackage) {
        phase1Tasks.push(() => runCommand('pwsh', [
          '-NoProfile',
          '-File', 'scripts/build-ai-gateway-observer-plugin.ps1',
          '-OutputPath', pluginPackage,
        ], { buffered: true }));
      }
      failureCode = await runParallel(phase1Tasks);
    }

    // Phase 2: run the default .NET suite solo so allocation and timing assertions see minimal background load.
    if (failureCode === 0 && runTests) {
      failureCode = await runCommand('dotnet', testsRunPrefix);
    }

    // Phase 3: run portable packaging (package/all) and secondary .NET suites with --no-build.
    if (failureCode === 0) {
      const phase3Tasks = [];
      if (runPackage) {
        const pluginSha256 = createHash('sha256').update(readFileSync(pluginPackage)).digest('hex');
        phase3Tasks.push(() => runCommand('pwsh', [
          '-NoProfile',
          '-File', 'scripts/build-native-portable.ps1',
          '-BundledPluginPackagePath', pluginPackage,
          '-ReleaseDirectory', portableOutput,
        ], { buffered: true }));
        if (!runTests) {
          phase3Tasks.push(() => runCommand('dotnet', [...testsRunPrefix, '--', '--ai-gateway-plugin-package', pluginPackage, pluginSha256], { buffered: true }));
        }
      }
      if (runTests) {
        const secondarySuites = [
          ['dotnet', [...testsRunPrefix, '--', '--settings-layout-regressions']],
          ['dotnet', [...testsRunPrefix, '--', '--native-window-lifecycle']],
          ['dotnet', [...testsRunPrefix, '--', '--taskbar-mini-captures', captureOutput, ...(smokeCaptures ? ['--smoke'] : [])]],
        ];
        if (runPackage) {
          const pluginSha256 = createHash('sha256').update(readFileSync(pluginPackage)).digest('hex');
          secondarySuites.splice(2, 0, ['dotnet', [...testsRunPrefix, '--', '--ai-gateway-plugin-package', pluginPackage, pluginSha256]]);
        }
        phase3Tasks.push(() => runChain(secondarySuites, { buffered: true }));
        if (!runPackage && cleanupTestFiles.length > 0) {
          // Run the two isolated cleanup test files concurrently alongside secondary UI/capture suites.
          phase3Tasks.push(() => runCommand('node', ['--test', '--test-concurrency=2', ...cleanupTestFiles], { buffered: true }));
        }
      }
      failureCode = await runParallel(phase3Tasks);
    }

    // Verify the single-file portable package produced by build-native-portable.ps1 before running CLI acceptance against it.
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

    // Phase 4: run shipped CLI acceptance suites (and serialized cleanup fixtures in combined 'all' mode).
    if (failureCode === 0 && runPackage) {
      const phase4Tasks = [
        () => runCommand(join(cliOutput, 'ZGSTokenBar.Cli.exe'), [
          '--json', 'acceptance', 'run', '--isolated', '--artifacts', acceptanceOutput,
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
      ];
      if (runTests && cleanupTestFiles.length > 0) {
        // Run the two isolated cleanup test files concurrently in combined mode.
        phase4Tasks.push(() => runCommand('node', ['--test', '--test-concurrency=2', ...cleanupTestFiles], { buffered: true }));
      }
      failureCode = await runParallel(phase4Tasks);
    }

    // Phase 5: verify working tree and index whitespace hygiene after all checks finish.
    if (failureCode === 0) {
      failureCode = await runChain([
        ['git', ['diff', '--check']],
        ['git', ['diff', '--cached', '--check']],
      ]);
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
