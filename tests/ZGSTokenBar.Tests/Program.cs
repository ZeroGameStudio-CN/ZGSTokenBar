using System.Drawing;
using System.Drawing.Imaging;
using System.Diagnostics;
using System.Globalization;
using System.Net;
using System.Net.Http.Headers;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using ZGSTokenBar.Core;
using ZGSTokenBar.Tests;
using ZGSTokenBar.App;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Plugin.AiGatewayObserver;

if (HostJobLifetimeFixture.TryRun(args, out var hostJobExitCode)) return hostJobExitCode;
if (args is ["--quota-pipe-fixture"]) return AntigravityLocalQuotaTests.RunPipeFixture(null);
if (args is ["--quota-pipe-fixture", var quotaMarker]) return AntigravityLocalQuotaTests.RunPipeFixture(quotaMarker);
if (args.Length == 5 && args[0] == "--conversation-checkpoint-worker") { ConversationCheckpointTests.Worker(args[1], args[2], args[3], args[4]); return 0; }
if (args.Length == 3 && args[0] == "--history-refresh-memory-probe") { ConversationHistoryRefreshTests.Probe(args[1], args[2]); return 0; }
if (args.Length == 4 && args[0] == "--ledger-memory-probe") { LedgerMemoryTests.Probe(args[1], args[2], args[3]); return 0; }
if (args.Length > 0 && args[0] == "--router-module") {
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    RouterModuleTests.Run(args.Length == 2 ? args[1] : null);
    if (args.Length == 2) RouterModuleTests.Capture(args[1], includeSharedChecks: false);
    Console.WriteLine("PASS native Router transport, controls, freshness and presentation");
    return 0;
}
if (args.Length == 2 && string.Equals(args[0], "--host-job-lifetime-probe", StringComparison.OrdinalIgnoreCase)) {
    if (HostJobLifetimeIsolation.TryRelaunchOutsideTerminatingJob(hasIsolatedDataRoot: false, arguments: args)) return 0;
    var querySucceeded = HostJobLifetimeIsolation.TryReadCurrentJob(out var isInJob, out var limitFlags);
    File.WriteAllText(args[1], string.Join("|", querySucceeded, isInJob, limitFlags));
    return 0;
}
if (args.Length > 0 && args[0] == "--settings-layout-regressions") {
    typeof(SettingsForm).Assembly.GetTypes().Single(type => type.Name == "ApplicationConfiguration")
        .GetMethod("Initialize", System.Reflection.BindingFlags.Static | System.Reflection.BindingFlags.Public | System.Reflection.BindingFlags.NonPublic)!
        .Invoke(null, null);
    TestNativeSettingsPanelContract();
    if (args.Length == 2) RenderSettingsCaptures(args[1]);
    Console.WriteLine("PASS settings layout after native DPI initialization");
    return 0;
}
var settingsCaptureIndex = Array.FindIndex(args, value => string.Equals(value, "--settings-captures", StringComparison.OrdinalIgnoreCase));
if (settingsCaptureIndex >= 0) {
    RenderSettingsCaptures(settingsCaptureIndex + 1 < args.Length ? args[settingsCaptureIndex + 1] : Path.Combine("artifacts", "native-settings-panel"));
    return 0;
}
if (args.Length == 1 && string.Equals(args[0], "--native-window-lifecycle", StringComparison.OrdinalIgnoreCase)) {
    try { TestNativeWindowLifecycle(); Console.WriteLine("PASS native HWND lifecycle acceptance"); return 0; }
    catch (Exception exception) { Console.Error.WriteLine($"FAIL native HWND lifecycle acceptance: {exception}"); return 1; }
}
var taskbarMiniCaptureIndex = Array.FindIndex(args, value => string.Equals(value, "--taskbar-mini-captures", StringComparison.OrdinalIgnoreCase));
if (taskbarMiniCaptureIndex >= 0) {
    var smoke = args.Contains("--smoke", StringComparer.OrdinalIgnoreCase);
    var nextArg = taskbarMiniCaptureIndex + 1 < args.Length ? args[taskbarMiniCaptureIndex + 1] : null;
    var outputDirectory = !string.IsNullOrWhiteSpace(nextArg) && !nextArg.StartsWith("--", StringComparison.Ordinal) ? nextArg : Path.Combine("artifacts", "taskbar-mini");
    RenderTaskbarMiniCaptures(outputDirectory, smoke);
    return 0;
}
if (args.Contains("--live", StringComparer.OrdinalIgnoreCase)) {
    var store = new AppSettingsStore();
    var settings = store.Load();
    using var coordinator = new QuotaCoordinator();
    var snapshot = await coordinator.RefreshAsync(settings, store.LoadCache(DateTimeOffset.UtcNow));
    foreach (var health in snapshot.Health) Console.WriteLine($"{health.Provider}: connected={health.Connected}");
    foreach (var card in snapshot.Cards) Console.WriteLine($"card={card.Label}; provider={card.Provider}; windows={string.Join(",", card.Windows.Select(w => w.Label))}");
    return snapshot.Cards.Any(card => card.Windows.Any(window => window.UsedPercent is not null)) ? 0 : 1;
}

var fastLogicOnly = args.Length == 1 && string.Equals(args[0], "--fast-logic", StringComparison.OrdinalIgnoreCase);
if (!fastLogicOnly && args.Length > 0)
{
    Console.Error.WriteLine("invalid_arguments; use --help");
    return 1;
}

var tests = new (string Name, Action Run)[]
{
    ("Settings transient read recovery", PersistenceRegressionTests.SettingsTransientRead),
    ("Token index single-pass schema compatibility", LedgerMemoryTests.Run),
    ("Token ledger serialized writers", PersistenceRegressionTests.LedgerTransactions),
    ("Token ledger failed-save retry", PersistenceRegressionTests.LedgerSaveRetry),
    ("Conversation history persistence", PersistenceRegressionTests.ConversationHistoryPersistence),
    ("Observed live output and network rates", LiveMetricTests.Run),
    ("Multi-provider local token ledger and breakdown", MultiProviderTokenLedgerTests.Run),
    ("Conversation byte checkpoints survive restart without duplicate accounting", ConversationCheckpointTests.Run),
    ("Retained conversation query and export", ConversationQueryTests.Run),
    ("Unchanged conversation refresh allocation and persistence", ConversationHistoryRefreshTests.Run),
    ("Usage provider fixtures and review regressions", () =>
    {
        if (UsageProviderFixtureTests.Run([]) != 0) throw new InvalidOperationException("UsageProviderFixtureTests failed.");
    }),
    ("Claude usage parser", TestClaudeParser),
    ("AGY quota uses the existing headless session and recovers after unavailability", AntigravityLocalQuotaTests.Run),
    ("Claude Retry-After backoff", TestClaudeRetryAfterBackoff),
    ("Claude explicit OAuth refresh", TestClaudeExplicitOAuthRefresh),
    ("Codex primary/secondary parser", TestCodexParser),
    ("Codex utilization normalization", TestCodexUtilization),
    ("Codex dynamic window classification", TestCodexDynamicWindows),
    ("Codex privacy-safe account labels", TestCodexAccountLabels),
    ("Provider process activity detection", TestProviderProcessActivity),
    ("Cockpit Codex active instance mapping", TestCockpitCodexInstanceActivity),
    ("Cockpit Codex account directory", TestCockpitCodexAccountDirectory),
    ("Codex active auth registry reconciliation", TestCodexActiveAuthRegistryReconciliation),
    ("Registered interactive Codex homes", () => InteractiveQuotaTests.Run()),
    ("Codex profile lifetime counter", TestCodexProfileLifetimeCounter),
    ("Current Codex and Cockpit account merge", TestCockpitProCodexAccountMerge),
    ("Failed active Codex account remains visible", TestFailedActiveCodexAccountRemainsVisible),
    ("Inactive Codex accounts do not restore cached cards", TestInactiveCodexAccountsDoNotRestoreCachedCards),
    ("One-time Cockpit account import and idle quota", CockpitImportTests.Run),
    ("Cockpit account directory and cached provider quotas", CockpitRosterTests.Run),
    ("Automatic sync for selected Cockpit accounts", TestCockpitAccountSync),
    ("Quota jump stabilization", TestQuotaJumpStabilization),
    ("Codex pre-reset readings and cache", TestCodexResetHistory),
    ("Claude failed-refresh cache accuracy", TestQuotaCacheFreshness),
    ("Provider exhausted refresh cadence", TestProviderExhaustedRefreshCadence),
    ("Quota pace adaptive trend estimate", TestQuotaPaceEstimate),
    ("Pace series survive presentation label markers", TestQuotaPaceSeriesIdentity),
    ("Live clock samples 2 s idle, 1 s with a hover open", TestClockIntervalCadence),
    ("Quota pace weighted daily trend", TestQuotaPaceWeightedDailyTrend),
    ("Quota pace immediate cycle budget", TestQuotaCyclePace),
    ("Quota pace reset and freshness guards", TestQuotaPaceGuards),
    ("Quota pace live forecast expiry", TestQuotaPaceForecastExpiry),
    ("Quota pace history persistence", TestQuotaPacePersistence),
    ("Persistent history transient I/O protection", TestPersistentHistoryIoProtection),
    ("Bounded HTTP body reader", TestBoundedHttpBodyReader),
    ("Quota pace imported history compaction", TestQuotaImportedCompaction),
    ("Codex JSONL byte, EOF and resume boundaries", TestCodexJsonlBoundaries),
    ("Codex quota token tracker", TestCodexQuotaTokenTracker),
    ("Codex local token aggregation", TestCodexTokenUsageAggregation),
    ("Codex multi-instance token aggregation", TestCodexMultiInstanceTokenUsage),
    ("Codex API-equivalent pricing", TestCodexApiEquivalentPricing),
    ("Codex spend history projection", TestCodexSpendHistoryProjection),
    ("Codex startup cache activation", TestCodexStartupCacheActivation),
    ("Native localization catalog", TestNativeLocalization),
    ("Quota pace popover presentation", TestQuotaPacePopoverPresentation),
    ("Codex account popover presentation", TestCodexAccountPopoverPresentation),
    ("Taskbar hint popover presentation", TestTaskbarHintPopoverPresentation),
    ("Taskbar popover motion geometry", TestTaskbarPopoverMotionGeometry),
    ("Settings normalization", TestSettingsNormalization),
    ("Legacy Codex display mode key is ignored", TestLegacyCodexDisplayModeKeyIgnored),
    ("Refresh scheduler intervals and backoff", TestRefreshScheduler),
    ("Settings data directory override", TestSettingsDataDirectoryOverride),
    ("Windows startup registration policy", TestWindowsStartupRegistrationPolicy),
    ("Host job lifetime isolation policy", TestHostJobLifetimeIsolationPolicy),
    ("Host job exit survival and diagnostics", HostJobLifetimeFixture.Test),
    ("Release update discovery", TestReleaseUpdateDiscovery),
    ("Native Router module", RouterModuleTests.Run),
    ("Window and taskbar position persistence", TestPositionPersistence),
    ("Display topology identity", TestDisplayTopologyIdentity),
    ("Topology-aware placement isolation", TestTopologyPlacementIsolation),
    ("Topology placement migration", TestTopologyPlacementMigration),
    ("Floating placement normalization", TestFloatingPlacementNormalization),
    ("Settings locale migration", TestSettingsLocaleMigration),
    ("Settings taskbar layout migration", TestSettingsTaskbarLayoutMigration),
    ("Atomic credential writes", TestAtomicCredentialWrites),
    ("Settings corruption recovery", TestSettingsCorruptionRecovery),
    ("Adaptive bar sizing", TestAdaptiveSizing),
    ("System usage sampling math", TestSystemUsageSamplingMath),
    ("System usage background serialization", TestSystemUsageBackgroundSerialization),
    ("System usage sampling allocation", TestSystemUsageSamplingAllocation),
    ("System usage popover presentation", TestSystemUsagePopoverPresentation),
    ("Taskbar visible quota windows", TestTaskbarVisibleQuotaWindows),
    ("Taskbar Codex area isolation", TestTaskbarCodexAreaIsolation),
    ("Taskbar Mini render fault isolation", TestTaskbarMiniRenderFaultIsolation),
    ("Retired delegation integration stays absent", TestRetiredDelegationIntegration),
    ("Taskbar monitor selection", TestTaskbarMonitorSelection),
    ("Taskbar full-width placement avoids shell controls", TestTaskbarFullWidthPlacement),
    ("Taskbar DPI rescale without a restart", () => TaskbarDpiReconnectTests.Run()),
    ("Taskbar horizontal drag keeps the native parent", TaskbarInlineDragTests.Run),
    ("Taskbar keeps a clear seat and waits for a stable gap", TestTaskbarRowStability),
    ("Fresh taskbar reads retain an existing safe seat during layout races", TaskbarFreshSeatTests.Run),
    ("External OAuth refreshes serialize and merge rotated tokens safely", HardeningRegressionTests.Run),
    ("Core layout, palette, localization, popover and placement contracts", ContractBehaviorTests.Run),
    ("Fullscreen video suspends and restores the embedded taskbar child", TaskbarFullscreenTests.Run),
    ("Dock quota order settles changes within fixed provider groups", DockQuotaOrderTests.Run),
    ("Taskbar Mini collapse anchor", TestTaskbarMiniCollapseAnchor),
    ("Taskbar Mini popover placement", TestTaskbarMiniPopoverPlacement),
    ("Taskbar embed attach, detach and parent loss", TestTaskbarEmbeddingWithFakeTaskbar),
    ("Glass dock rate and router slots are layout-stable", TestGlassDockStableSlots),
    ("Glass dock preserves unused accounts in overflow", () => GlassDockOverflowTests.Run()),
    ("Unified account activity and stable dock selection", () => DockPolicyTests.Run()),
    ("Codex dock tier filtering leaves usage data unchanged", () => CodexTierFilterTests.Run()),
    ("Codex usage strategy recommendations", () => CodexUsageStrategyTests.Run()),
    ("Full monitor hover transitions preserve native lifecycle", () => MonitorPanelMotionTests.Run()),
    ("Read-only health checks coalesce persistent failures and recover silently", RuntimeHealthCheckTests.Run),
    ("Cross-type hover handoffs preserve one active owner", CrossPopoverHandoffTests.Run),
    ("Grok plan comes from the settings cache, never the sign-in type", TestGrokPlanFromSettingsCache),
    ("Expired Grok CLI session is renewed with its refresh token", TestGrokExpiredSessionIsRenewed),
    ("Popovers never get a cyclic or self owner", TestPopoverOwnerNeverCyclic),
    ("Shared UI kit geometry and tokens are consistent", TestSharedUiKitGeometry),
    ("Local provider sources are auto-detected", TestLocalProviderSourcesAutoDetected),
    ("Quota remaining color gradient", TestQuotaRemainingColorGradient),
    ("Native background palette contract", TestNativeBackgroundPaletteContract),
    ("Native settings panel contract", TestNativeSettingsPanelContract),
    ("Compact reset labels", TestCompactResetLabels),
    ("Quota milestone alerts", TestQuotaMilestoneAlerts),
    ("Cockpit API service card", TestCockpitApiServiceCard),
    ("AI Gateway observer client", TestAiGatewayObserverPlugin),
    ("Audit persistence, ledger, transport and IPC regressions", AuditFixRegressionTests.Run),
};

var slowWinFormsTests = new HashSet<string>(StringComparer.Ordinal)
{
    "Quota pace popover presentation",
    "Codex account popover presentation",
    "Taskbar hint popover presentation",
    "Native Router module",
    "Adaptive bar sizing",
    "System usage popover presentation",
    "Taskbar visible quota windows",
    "Taskbar Codex area isolation",
    "Taskbar Mini render fault isolation",
    "Taskbar compact AI Gateway balance",
    "Taskbar DPI rescale without a restart",
    "Taskbar horizontal drag keeps the native parent",
    "Fresh taskbar reads retain an existing safe seat during layout races",
    "External OAuth refreshes serialize and merge rotated tokens safely",
    "Core layout, palette, localization, popover and placement contracts",
    "Fullscreen video suspends and restores the embedded taskbar child",
    "Taskbar Mini collapse anchor",
    "Taskbar Mini popover placement",
    "Taskbar embed attach, detach and parent loss",
    "Glass dock rate and router slots are layout-stable",
    "Glass dock preserves unused accounts in overflow",
    "Unified account activity and stable dock selection",
    "Codex dock tier filtering leaves usage data unchanged",
    "Codex usage strategy recommendations",
    "Full monitor hover transitions preserve native lifecycle",
    "Cross-type hover handoffs preserve one active owner",
    "Popovers never get a cyclic or self owner",
    "Native settings panel contract",
};

var selectedTests = fastLogicOnly
    ? tests.Where(test => !slowWinFormsTests.Contains(test.Name)).ToArray()
    : tests;

var failures = 0;
foreach (var test in selectedTests)
{
    try
    {
        test.Run();
        Console.WriteLine($"PASS {test.Name}");
    }
    catch (Exception exception)
    {
        failures++;
        Console.Error.WriteLine($"FAIL {test.Name}: {exception}");
    }
}

Console.WriteLine($"{selectedTests.Length - failures}/{selectedTests.Length} tests passed");
return failures == 0 ? 0 : 1;
