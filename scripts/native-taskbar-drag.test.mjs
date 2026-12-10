import assert from 'node:assert/strict';
import test from 'node:test';
import { readPartialType } from './source-files.mjs';

const appSettings = readPartialType('src/ZGSTokenBar.Core/AppSettings.cs');
const barForm = readPartialType('src/ZGSTokenBar.App/BarForm.cs');

test('topology-scoped placement state keeps single commit event and corrupt backup recovery', () => {
  assert.match(appSettings, /TryLoadSettingsFile\(SettingsPath \+ "\.corrupt\.bak", out _\)/);
  assert.match(barForm, /public event EventHandler<WindowPlacementCommit>\? PlacementCommitted/);
  assert.doesNotMatch(barForm, /PositionCommitted|TaskbarPositionCommitted/);
});

test('taskbar drag tries inline row before detaching and defers topology swaps off the UI thread', () => {
  const inlineMove = barForm.indexOf('&& TryMoveDragInRow(inlineTrack, requested, allowEntry: true)) return;');
  const detachDrag = barForm.indexOf('if (_embedParent != 0) DetachFromTaskbar("dragging");');
  assert.ok(inlineMove > 0 && detachDrag > inlineMove);

  const activationStart = barForm.indexOf('    private void ActivateTopology');
  const activationEnd = barForm.indexOf('    private void RestoreActiveFloatingPosition', activationStart);
  assert.ok(activationStart >= 0 && activationEnd > activationStart);
  const activationBody = barForm.slice(activationStart, activationEnd);
  assert.ok(
    activationBody.indexOf('if (_taskbarDragging)') < activationBody.indexOf('_placementCoordinator.Activate(topology, Size)'),
    'topology activation is deferred before it can replace the active drag profile');

  assert.match(barForm, /Task\.Run\(CaptureTopologyLoop\)/);
  assert.doesNotMatch(barForm, /var captured = DisplayTopology\.Capture\(\)/);
});
