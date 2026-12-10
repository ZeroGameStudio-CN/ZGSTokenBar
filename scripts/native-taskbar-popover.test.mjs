import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import { readPartialType } from './source-files.mjs';

const cardWindow = fs.readFileSync('src/ZGSTokenBar.App/UiCardPopoverForm.cs', 'utf8');
const barForm = readPartialType('src/ZGSTokenBar.App/BarForm.cs');
const popover = readPartialType('src/ZGSTokenBar.App/QuotaPopoverForm.cs');
const nativeText = fs.readFileSync('src/ZGSTokenBar.App/NativeText.cs', 'utf8');
const productReadme = fs.readFileSync('README.md', 'utf8');

test('pinned popovers dismiss without global Win32 keyboard or mouse hooks', () => {
  assert.doesNotMatch(barForm + popover + cardWindow, /RegisterHotKey|SetWindowsHookEx/);
  assert.doesNotMatch(barForm, /new\(\) \{ InitialDelay = 350/);
  assert.match(productReadme, /Hover a real Mini quota capsule/);
  assert.match(productReadme, /Click outside or press Escape/);
});

test('Codex quota token hover avoids retired heuristic capacity labels', () => {
  const start = nativeText.indexOf('public (string Label, string Value, string Detail)? CodexQuotaTokenUsage');
  const end = nativeText.indexOf('internal static string FormatTokenCount', start);
  assert.ok(start >= 0 && end > start);
  assert.doesNotMatch(nativeText.slice(start, end), /EstimateUsedTokens|AverageCapacityTokens|MaxCapacityTokens/);
});

test('Sub2API popover resolves shared presentation state once per height and paint pass', () => {
  const heightStart = popover.indexOf('private int ContentBodyHeight');
  const heightEnd = popover.indexOf('internal static int AccountAvailabilityBodyHeight', heightStart);
  assert.ok(heightStart >= 0 && heightEnd > heightStart);
  assert.equal(
    (popover.slice(heightStart, heightEnd).match(/Sub2ApiServicePresentation\.Resolve\(/g) ?? []).length,
    1);

  const drawStart = popover.indexOf('private void DrawServiceContent(');
  const drawEnd = popover.indexOf('private void DrawBalanceServiceContent(', drawStart);
  assert.ok(drawStart >= 0 && drawEnd > drawStart);
  assert.equal(
    (popover.slice(drawStart, drawEnd).match(/Sub2ApiServicePresentation\.Resolve\(/g) ?? []).length,
    1);
});
