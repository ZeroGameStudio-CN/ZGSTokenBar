import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const workflow = fs.readFileSync('.github/workflows/ci.yml', 'utf8');
const releaseWorkflow = fs.readFileSync('.github/workflows/release.yml', 'utf8');

test('public CI runs the complete Rust graduation gate on hosted Windows', () => {
  assert.match(workflow, /runs-on:\s+windows-latest/);
  assert.match(workflow, /actions\/checkout@[0-9a-f]{40}/);
  assert.match(workflow, /actions\/cache@[0-9a-f]{40}/);
  assert.match(workflow, /actions\/setup-node@[0-9a-f]{40}/);
  assert.match(workflow, /Cargo\.lock/);
  assert.match(workflow, /mode: \[tests, package\]/);
  assert.ok(workflow.includes('npm run verify -- --mode=${{ matrix.mode }}'));
  assert.doesNotMatch(workflow + releaseWorkflow, /cache: npm/);
  assert.doesNotMatch(workflow, /self-hosted|zgs-build-executor|tail\.zerogamestudio/i);
  const beforeSteps = workflow.split(/^\s*steps:\s*$/m)[0] ?? '';
  assert.doesNotMatch(beforeSteps, /\$\{\{\s*runner\./, 'job-level env must not reference runner.* context');
});

test('tag releases fail closed unless signed portable assets pass the gate', () => {
  assert.match(releaseWorkflow, /tags:\s*\['v\*'\]/);
  assert.match(releaseWorkflow, /contents:\s*write/);
  assert.match(releaseWorkflow, /npm run verify/);
  assert.match(releaseWorkflow, /WINDOWS_SIGNING_CERTIFICATE_BASE64/);
  assert.match(releaseWorkflow, /WINDOWS_SIGNING_CERTIFICATE_PASSWORD/);
  assert.match(releaseWorkflow, /ZTB_REQUIRE_SIGNATURE=1/);
  assert.match(releaseWorkflow, /gh release create/);
  assert.match(releaseWorkflow, /ZGSTokenBar-Portable-v\$version\.zip/);
  assert.match(releaseWorkflow, /ZGSTokenBar-v\$version-SHA256\.txt/);
});
