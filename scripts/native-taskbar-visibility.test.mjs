import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import { readPartialType } from './source-files.mjs';

const barForm = readPartialType('src/ZGSTokenBar.App/BarForm.cs');
const placement = fs.readFileSync('src/ZGSTokenBar.App/TaskbarPlacement.cs', 'utf8');

test('fullscreen suppression precedes taskbar row placement and ShowAt never forces activation', () => {
  const syncStart = barForm.indexOf('    public void SyncTaskbarPlacement()');
  const syncEnd = barForm.indexOf('    public void ClampToVisibleScreen()', syncStart);
  assert.ok(syncStart >= 0 && syncEnd > syncStart);
  const syncBody = barForm.slice(syncStart, syncEnd);
  assert.ok(syncBody.indexOf('SuspendForFullscreen(') < syncBody.indexOf('TryGetSafeRowLocation('));

  const showStart = placement.indexOf('    public static bool ShowAt(');
  const showEnd = placement.indexOf('    public static bool ShouldHideForFullscreen', showStart);
  assert.ok(showStart >= 0 && showEnd > showStart);
  assert.doesNotMatch(placement.slice(showStart, showEnd), /SetWindowPositionShowWindow/);
  assert.doesNotMatch(placement, /if \(IsZoomed\(foreground\)\) return false|LiftedLocationAt/);
});

test('BarForm avoids global hooks, legacy lifted state, and direct SetParent calls', () => {
  assert.match(barForm, /UnhookWinEvent\(_foregroundChangedHook\)/);
  assert.doesNotMatch(barForm, /SetWindowsHookEx|GWLP_HWNDPARENT|SetParent\(/);
  assert.doesNotMatch(barForm, /taskbarSuppressedForShell|taskbarLifted|TryGetLiftedTarget/);
});
