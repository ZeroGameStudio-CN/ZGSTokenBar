import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const cliManifest = fs.readFileSync('crates/zgs-cli/Cargo.toml', 'utf8');
const packaging = fs.readFileSync('scripts/build-native-portable.ps1', 'utf8');
const graduationGate = fs.readFileSync('scripts/graduation-gate.mjs', 'utf8');
const packageConfig = JSON.parse(fs.readFileSync('package.json', 'utf8'));

test('CLI is a native Rust executable and part of the portable contract', () => {
  assert.match(cliManifest, /name\s*=\s*"zgs-cli"/);
  assert.match(packaging, /'ZGSTokenBar\.Cli\.exe'/);
  assert.match(packaging, /Sign-And-Verify \$cliExecutable/);
  assert.equal(packageConfig.scripts.cli, 'cargo run --release -p zgs-cli --');
});

test('graduation verifies removed CLI routes stay unavailable', () => {
  assert.match(graduationGate, /'scripts\/retired-commands-acceptance\.mjs', join\(cliOutput, 'ZGSTokenBar\.Cli\.exe'\), retiredCommandsOutput/);
  assert.match(graduationGate, /const retiredCommandsOutput = join\(artifactsPath, 'retired-commands'\)/);
});
