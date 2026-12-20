import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const cliProject = fs.readFileSync('tools/ZGSTokenBar.Cli/ZGSTokenBar.Cli.csproj', 'utf8');
const packaging = fs.readFileSync('scripts/build-native-portable.ps1', 'utf8');
const graduationGate = fs.readFileSync('scripts/graduation-gate.mjs', 'utf8');
const packageConfig = JSON.parse(fs.readFileSync('package.json', 'utf8'));

test('CLI is a small native executable and part of the portable contract', () => {
  assert.match(cliProject, /<PublishAot>true<\/PublishAot>/);
  assert.match(cliProject, /<AssemblyName>ZGSTokenBar\.Cli<\/AssemblyName>/);
  assert.match(packaging, /'ZGSTokenBar\.Cli\.exe'/);
  assert.match(packaging, /Sign-And-Verify \$cliExecutable/);
  assert.equal(packageConfig.scripts.cli, 'dotnet run --project tools/ZGSTokenBar.Cli/ZGSTokenBar.Cli.csproj -c Release --');
});

test('graduation verifies removed CLI routes stay unavailable', () => {
  assert.match(graduationGate, /'scripts\/retired-commands-acceptance\.mjs', join\(cliOutput, 'ZGSTokenBar\.Cli\.exe'\), retiredCommandsOutput/);
  assert.match(graduationGate, /const retiredCommandsOutput = join\(artifactsPath, 'retired-commands'\)/);
});

test('portable UI rebuilds can reuse the verified bundled provider bytes', () => {
  assert.match(packaging, /BundledPluginPackagePath/);
  assert.match(packaging, /Test-Path -LiteralPath \$resolvedBundledPluginPackage -PathType Leaf/);
  assert.match(packaging, /Copy-Item -LiteralPath \$resolvedBundledPluginPackage -Destination \$bundledPluginPackage/);
});
