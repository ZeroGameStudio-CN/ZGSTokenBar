import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const workflow = fs.readFileSync('.github/workflows/ci.yml', 'utf8');
const releaseWorkflow = fs.readFileSync('.github/workflows/release.yml', 'utf8');
const graduationGate = fs.readFileSync('scripts/graduation-gate.mjs', 'utf8');
const packageJson = JSON.parse(fs.readFileSync('package.json', 'utf8'));

test('public CI runs the complete Rust graduation gate with clippy on hosted Windows', () => {
  assert.match(workflow, /runs-on:\s+windows-latest/);
  assert.match(workflow, /actions\/checkout@[0-9a-f]{40}/);
  assert.match(workflow, /actions\/cache@[0-9a-f]{40}/);
  assert.match(workflow, /actions\/setup-node@[0-9a-f]{40}/);
  assert.match(workflow, /Cargo\.lock/);
  assert.match(workflow, /mode: \[tests, package\]/);
  assert.match(workflow, /rustup component add clippy/);
  assert.match(workflow, /cargo clippy --version/);
  assert.ok(workflow.includes('npm run verify -- --mode=${{ matrix.mode }}'));
  assert.doesNotMatch(workflow + releaseWorkflow, /cache: npm/);
  assert.doesNotMatch(workflow, /self-hosted|zgs-build-executor|tail\.zerogamestudio/i);
  const beforeSteps = workflow.split(/^\s*steps:\s*$/m)[0] ?? '';
  assert.doesNotMatch(beforeSteps, /\$\{\{\s*runner\./, 'job-level env must not reference runner.* context');
  assert.match(packageJson.scripts.test, /cargo test --workspace --locked/);
});

test('graduation-gate enforces workspace clippy with -D warnings in tests and all modes', () => {
  assert.match(graduationGate, /'clippy'[\s\S]*?'--workspace'[\s\S]*?'--all-targets'[\s\S]*?'--locked'[\s\S]*?'--', '-D', 'warnings'/);
  assert.match(graduationGate, /runRustChecks\(testTargetDir/);
  assert.match(graduationGate, /runRustChecks\(buildArtifactsPath/);
});

test('tag releases fail closed unless signed portable assets pass the gate and 100% parity CLI acceptance suites', () => {
  assert.match(releaseWorkflow, /tags:\s*\['v\*'\]/);
  assert.match(releaseWorkflow, /contents:\s*write/);
  assert.match(releaseWorkflow, /rustup component add clippy/);
  assert.match(releaseWorkflow, /cargo clippy --version/);
  assert.match(releaseWorkflow, /npm run verify -- --mode=tests/);
  assert.match(releaseWorkflow, /WINDOWS_SIGNING_CERTIFICATE_BASE64/);
  assert.match(releaseWorkflow, /WINDOWS_SIGNING_CERTIFICATE_PASSWORD/);
  assert.match(releaseWorkflow, /ZTB_REQUIRE_SIGNATURE=1/);
  assert.match(releaseWorkflow, /gh release create/);
  assert.match(releaseWorkflow, /ZGSTokenBar-Portable-v\$version\.zip/);
  assert.match(releaseWorkflow, /ZGSTokenBar-v\$version-SHA256\.txt/);

  // Enforce 100% parity between graduation-gate.mjs Phase 4 acceptance suites and release.yml signed verification.
  const gateSuites = [...graduationGate.matchAll(/'scripts\/([a-z0-9-]+-acceptance\.mjs)'/g)]
    .map(m => m[1])
    .sort();
  const releaseBlockMatch = releaseWorkflow.match(/foreach \(\$script in @\(([^)]+)\)\)/);
  assert.ok(releaseBlockMatch, 'release.yml must list signed acceptance scripts');
  const releaseSuites = [...releaseBlockMatch[1].matchAll(/'([a-z0-9-]+-acceptance\.mjs)'/g)]
    .map(m => m[1])
    .sort();
  assert.equal(gateSuites.length, 6, `Expected 6 acceptance suites in graduation-gate.mjs, found: ${gateSuites.join(', ')}`);
  assert.deepEqual(releaseSuites, gateSuites, 'release.yml and graduation-gate.mjs must run the exact same CLI acceptance suites');
  for (const required of ['reset-forecast-acceptance.mjs', 'mail-sync-acceptance.mjs']) {
    assert.ok(releaseSuites.includes(required), `release.yml missing ${required}`);
  }
});
