import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import { readPartialType } from './source-files.mjs';

const cardWindow = fs.readFileSync('src/ZGSTokenBar.App/UiCardPopoverForm.cs', 'utf8');
const barForm = readPartialType('src/ZGSTokenBar.App/BarForm.cs');
const applicationContext = readPartialType('src/ZGSTokenBar.App/QuotaApplicationContext.cs', ['SettingsWindowPlacement.cs', 'SettingsChangeDetector.cs']);
const popoverForm = readPartialType('src/ZGSTokenBar.App/QuotaPopoverForm.cs');
const nativeProject = fs.readFileSync('src/ZGSTokenBar.App/ZGSTokenBar.App.csproj', 'utf8');
const settingsForm = readPartialType('src/ZGSTokenBar.App/SettingsForm.cs');
const nativeText = fs.readFileSync('src/ZGSTokenBar.App/NativeText.cs', 'utf8');
const appSettings = readPartialType('src/ZGSTokenBar.Core/AppSettings.cs');
const cockpitAccounts = fs.readFileSync('src/ZGSTokenBar.Core/CockpitCodexAccountDirectory.cs', 'utf8');
const cockpitQuotaReader = fs.readFileSync('src/ZGSTokenBar.Core/CockpitCodexQuotaReader.cs', 'utf8');
const codexQuotaService = fs.readFileSync('src/ZGSTokenBar.Core/CodexQuotaService.cs', 'utf8');
const quotaCoordinator = fs.readFileSync('src/ZGSTokenBar.Core/QuotaCoordinator.cs', 'utf8');
const sub2ApiObserver = fs.readFileSync('src/ZGSTokenBar.Core/Sub2ApiObserverClient.cs', 'utf8');
const sub2ApiPool = fs.readFileSync('src/ZGSTokenBar.Core/Sub2ApiPoolService.cs', 'utf8');
const sub2ApiUsage = fs.readFileSync('src/ZGSTokenBar.Core/Sub2ApiUsageService.cs', 'utf8');
const sub2ApiQuota = fs.readFileSync('src/ZGSTokenBar.Core/Sub2ApiQuotaService.cs', 'utf8');
const sub2ApiAccountAvailability = fs.readFileSync('src/ZGSTokenBar.Core/Sub2ApiAccountAvailabilityService.cs', 'utf8');

test('native surfaces stay zero-dependency and avoid DWM blur or legacy drawing', () => {
  assert.doesNotMatch(nativeProject, /PackageReference/);
  // The glass dock is a per-pixel-alpha layered window painting its own opaque card; no DWM blur/acrylic.
  assert.doesNotMatch(`${barForm}\n${popoverForm}\n${cardWindow}`, /Acrylic|_glassBackdropEnabled|WindowBackdrop\.(?!TryPrepareLayered\b)/);
  assert.doesNotMatch(barForm, /BudgetMarkerRemaining|DrawBudgetMarkerPointer|budgetMarkerRemaining/);
  assert.doesNotMatch(barForm, /fallbackLabel|DrawQuotaRing|FetchAiGateway|HttpClient/);
  assert.doesNotMatch(popoverForm, /DrawCyclePaceIcon|DrawBudgetMarker|QuotaCurrentGoal|QuotaCycle/);
});

test('read-only Sub2API and Cockpit observers never touch secrets or write endpoints', () => {
  assert.doesNotMatch(quotaCoordinator, /EnsureSub2ApiServiceCard/);
  for (const service of [sub2ApiPool, sub2ApiUsage, sub2ApiQuota, sub2ApiAccountAvailability, sub2ApiObserver]) {
    assert.doesNotMatch(service, /ReadAsStreamAsync/);
    assert.doesNotMatch(service, /HttpMethod\.Post|auth\/login/i);
  }
  assert.doesNotMatch(sub2ApiPool, /account_name/i);
  assert.doesNotMatch(sub2ApiUsage, /account_name|api_key|total_cost/i);
  assert.doesNotMatch(sub2ApiQuota, /account_id|account_name|api_key|used_percent|total_cost/i);
  assert.doesNotMatch(sub2ApiAccountAvailability, /account_id|account_name|api_key|total_cost/i);
  assert.doesNotMatch(cockpitAccounts, /access_token|refresh_token|id_token/);
  assert.doesNotMatch(cockpitQuotaReader, /openai_api_key|api_base_url/i);
  assert.doesNotMatch(codexQuotaService, /openai_api_key|api_base_url/i);
});

test('retired Mini modes, legacy tooltips, and Point-unit settings fonts stay absent', () => {
  assert.doesNotMatch(appSettings, /CodexMiniDisplayMode/);
  assert.doesNotMatch(settingsForm, /_codexDisplayMode|CodexMiniDisplayMode|_text\.CompactTaskbar|_taskbarRings|CompactTaskbarTitle|dual rings/i);
  assert.doesNotMatch(settingsForm, /GraphicsUnit\.Point|MinimumSize\s*=|SettingsCard|BadgeLabel|NATIVE BAR/);
  assert.doesNotMatch(nativeText, /CodexDisplayMode|Compact quota capsules|Switch to Mini|Expand floating bar|CodexAccountsTooltip|CodexAccountMapping/);
  assert.doesNotMatch(barForm, /_codexMiniDisplayMode|TaskbarMiniGrouping|ModeToggle|SwitchToMini|ExpandFloatingBar|HoverTarget\.Mode|taskbar rings/i);
  assert.doesNotMatch(barForm, /MiniAccountTarget|DrawCodexAccountsIcon|_taskbarAccountBounds|CodexAccountsTooltip|ToolTip|TooltipFor|_lastToolTip/);
  assert.doesNotMatch(barForm, /DrawModeIcon|DrawExpandIcon|RefreshIconGlyph|ExpandIconGlyph|DockBottomIconGlyph|DockBottom|MiniCollapseTarget/);
});

test('embedded provider logos, Fluent clock asset, and non-modal Settings stay wired', () => {
  assert.match(nativeProject, /EmbeddedResource Include="Assets\\claude-icon-rounded\.png"/);
  assert.match(nativeProject, /EmbeddedResource Include="Assets\\openai-official-ios-icon\.png"/);
  assert.match(nativeProject, /EmbeddedResource Include="Assets\\deepseek-whale-icon\.png"/);
  assert.match(nativeProject, /EmbeddedResource Include="Assets\\fluent-clock-20-regular\.png"/);
  assert.doesNotMatch(barForm, /private static void DrawClaudeMark|private static void DrawCodexMark/);

  const openSettingsStart = applicationContext.indexOf('    private void OpenSettings()');
  const openSettingsEnd = applicationContext.indexOf('    private void SettingsDialogClosed(', openSettingsStart);
  assert.ok(openSettingsStart >= 0 && openSettingsEnd > openSettingsStart);
  assert.doesNotMatch(applicationContext.slice(openSettingsStart, openSettingsEnd), /dialog\.ShowDialog/);

  const equalityStart = settingsForm.indexOf('    private static bool EditableEquals(');
  const equalityEnd = settingsForm.indexOf('    private static AppSettings Copy(', equalityStart);
  assert.ok(equalityStart >= 0 && equalityEnd > equalityStart);
  assert.doesNotMatch(settingsForm.slice(equalityStart, equalityEnd), /WindowX|WindowY|TaskbarPosition/);
});
