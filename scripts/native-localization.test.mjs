import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import { readPartialType } from './source-files.mjs';

const settingsForm = readPartialType('src/ZGSTokenBar.App/SettingsForm.cs');
const bar = readPartialType('src/ZGSTokenBar.App/BarForm.cs');
const quota = readPartialType('src/ZGSTokenBar.App/QuotaPopoverForm.cs');
const systemUsage = readPartialType('src/ZGSTokenBar.App/SystemUsagePopoverForm.cs');
const application = readPartialType('src/ZGSTokenBar.App/QuotaApplicationContext.cs');

test('native UI routes user-facing copy through the typed bilingual catalog', () => {
  assert.match(settingsForm, /NativeText\.For\(settings\.Locale\)/);
  assert.match(bar, /NativeText\.For\(settings\.Locale\)/);
  assert.match(quota, /NativeText text/);
  assert.match(systemUsage, /NativeText text/);
  assert.match(application, /_text = NativeText\.For\(_settings\.Locale\)/);
});

test('Native settings version comes only from assembly metadata', () => {
  const start = settingsForm.indexOf('    internal static string? ReadSemanticVersion()');
  const end = settingsForm.indexOf('    private static string? FormatNumericVersion', start);
  assert.notEqual(start, -1);
  assert.notEqual(end, -1);
  const body = settingsForm.slice(start, end);
  assert.match(body, /typeof\(SettingsForm\)\.Assembly/);
  assert.doesNotMatch(body, /FileVersionInfo|Assembly\.Location|AppContext\.BaseDirectory|Application\.ExecutablePath/);
});
