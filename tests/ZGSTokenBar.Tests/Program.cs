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
using ZGSTokenBar.Builtins;
using ZGSTokenBar.Host;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Plugin.AiGatewayObserver;

if (HostJobLifetimeFixture.TryRun(args, out var hostJobExitCode)) return hostJobExitCode;

if (args is ["--hardening-contracts"])
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    HardeningRegressionTests.Run();
    ContractBehaviorTests.Run();
    Console.WriteLine("PASS hardening and contract behavior suites");
    return 0;
}

if (args is ["--runtime-health"])
{
    RuntimeHealthCheckTests.Run();
    Console.WriteLine("PASS read-only health check debounce, silent recovery and single incident notification");
    return 0;
}

if (args is ["--multi-provider-tokens"])
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    MultiProviderTokenLedgerTests.Run();
    Console.WriteLine("PASS multi-provider local token ledger, aggregator and breakdown UI");
    return 0;
}

if (args is ["--quota-pipe-fixture"]) return AntigravityLocalQuotaTests.RunPipeFixture(null);
if (args is ["--quota-pipe-fixture", var quotaMarker]) return AntigravityLocalQuotaTests.RunPipeFixture(quotaMarker);
if (args is ["--agy-quota"])
{
    AntigravityLocalQuotaTests.Run();
    Console.WriteLine("PASS AGY quota version guard, disconnected recovery and detached I/O");
    return 0;
}

if (args.Length == 1 && args[0] == "--dock-quota-order")
{
    DockQuotaOrderTests.Run();
    Console.WriteLine("PASS provider grouping, quota ranking, settled changes and interaction stability");
    return 0;
}

if (args.Length == 1 && args[0] == "--taskbar-fullscreen-regressions")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    TaskbarFullscreenTests.Run();
    Console.WriteLine("PASS fullscreen suspension, native-parent retention and direct in-row restoration");
    return 0;
}

if (args.Length == 1 && args[0] == "--taskbar-seat-read-race")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    TaskbarFreshSeatTests.Run();
    Console.WriteLine("PASS fresh taskbar-seat readings, stale revisions and real-overlap protection");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--codex-strategy")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    CodexUsageStrategyTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS Codex strategy ordering, live countdowns and recommendations");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--codex-tier-filter")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    CodexTierFilterTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS Codex display tiers, settings persistence and unfiltered data projection");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--dock-policy")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    DockPolicyTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS unified signed-in activity, stable selection and overflow policy");
    return 0;
}

if (args.Length == 1 && args[0] == "--checkpoint-p2")
{
    ConversationCheckpointTests.RunP2();
    Console.WriteLine("PASS running-file replacement and corrupt-header recovery");
    return 0;
}

if (args.Length == 5 && args[0] == "--conversation-checkpoint-worker")
{
    ConversationCheckpointTests.Worker(args[1], args[2], args[3], args[4]);
    return 0;
}

if (args.Length == 1 && args[0] == "--conversation-checkpoints")
{
    ConversationCheckpointTests.Run();
    Console.WriteLine("PASS durable conversation checkpoints, restart, append, corruption and ledger isolation");
    return 0;
}

if (args.Length == 2 && args[0] == "--grok-plan-hover")
{
    // Offscreen render of the unified Grok hover card: the plan pill comes from the Grok CLI's
    // settings cache; a legacy sign-in type ("OIDC") badge must render without a pill.
    Directory.CreateDirectory(args[1]);
    var grokHome = Environment.GetEnvironmentVariable("GROK_HOME") is { Length: > 0 } custom
        ? custom
        : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".grok");
    var plan = UsageAccountDirectory.ReadGrokPlan(Path.Combine(grokHome, "settings_cache.json"));
    var captured = DateTimeOffset.UtcNow;
    var window = new QuotaWindow("Weekly", 34, captured.AddDays(3).AddHours(5), TimeSpan.FromDays(7));
    using var resetClock = new System.Drawing.Bitmap(11, 11);
    foreach (var (name, badge) in new[] { ("hover-grok", plan), ("hover-grok-legacy-oidc", "OIDC") })
    {
        var card = new QuotaCard("usage:" + UsageProviderIds.Grok + ":grok", ProviderKind.Claude, "Grok", badge, "#111113", true, [window])
        {
            CapturedAt = captured,
            AccountHint = CodexAccountFormatting.MaskEmail("grok.user@example.com"),
        };
        using var popover = new QuotaPopoverForm();
        using var bitmap = popover.RenderForTest(
            new QuotaPopoverContent(card, window, null, captured, null, false),
            NativeText.For("zh-CN"),
            ProviderIcons.For(UsageProviderIds.Grok)!,
            resetClock,
            192,
            captured);
        bitmap.Save(Path.Combine(args[1], name + ".png"), System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{name}: badge={badge ?? "<none>"} pill={QuotaPopoverForm.CardPlanLabel(card) ?? "<hidden>"}");
    }
    return 0;
}

if (args.Length > 0 && args[0] == "--codex-usage-strategy")
{
    TestCockpitProCodexAccountMerge();
    return 0;
}

if (args.Length > 0 && args[0] == "--usage-clarity-review")
{
    LiveMetricTests.Run();
    ConversationQueryTests.Run();
    TestQuotaPacePopoverPresentation();
    if (args.Length == 2)
    {
        RenderTaskbarMiniCaptures(args[1]);
        ConversationPresentationCacheTests.Benchmark(Path.Combine(args[1], "conversation-cache-benchmark.json"));
    }
    Console.WriteLine("PASS model-isolated rates, cached projections and scoped native presentation");
    return 0;
}

if (args.Length > 0 && args[0] == "--live-metrics")
{
    LiveMetricTests.Run();
    if (args.Length > 1) LiveMetricTests.Render(args[1]);
    Console.WriteLine("PASS observed output and network delta sampling");
    return 0;
}

if (args.Length > 0 && args[0] == "--conversation-history-panel")
{
    ConversationQueryTests.Run();
    Console.WriteLine("PASS retained history filters, summaries, sorting and CSV");
    return 0;
}

if (args.Length == 3 && args[0] == "--history-refresh-memory-probe")
{
    ConversationHistoryRefreshTests.Probe(args[1], args[2]);
    return 0;
}

if (args.Length == 4 && args[0] == "--ledger-memory-probe")
{
    LedgerMemoryTests.Probe(args[1], args[2], args[3]);
    return 0;
}

if (args.Length == 2 && args[0] == "--router-history-benchmark")
{
    RouterModuleTests.Benchmark(args[1]);
    return 0;
}

if (args.Length == 2 && args[0] == "--panel-captures")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    PanelCaptures.Run(args[1]);
    return 0;
}

if (args.Length == 2 && args[0] == "--router-capture")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    RouterModuleTests.Capture(args[1]);
    return 0;
}

if (args.Length > 0 && args[0] == "--router-module")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    RouterModuleTests.Run(args.Length == 2 ? args[1] : null);
    if (args.Length == 2) RouterModuleTests.Capture(args[1], includeSharedChecks: false);
    Console.WriteLine("PASS native Router transport, controls, freshness and presentation");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--dock-overflow")
{
    GlassDockOverflowTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS zero-usage account overflow, expansion, attention and native hit layout");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--monitor-hover-motion")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    MonitorPanelMotionTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS full monitor hover entrance, reversible exit, pointer bridge and pin lifecycle");
    return 0;
}

if (args.Length == 1 && args[0] == "--cross-hover")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    CrossPopoverHandoffTests.Run();
    Console.WriteLine("PASS native Codex/monitor cross-type hover handoff and pinned ownership");
    return 0;
}

if (args.Length == 1 && args[0] == "--cockpit-import")
{
    CockpitImportTests.Run();
    TestCockpitAccountSync();
    CockpitRosterTests.Run();
    Console.WriteLine("PASS Cockpit sync, JSON imports, sign-in renewal and dock overflow");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--interactive-quota")
{
    InteractiveQuotaTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS registered interactive accounts, identity deduplication and live quota");
    return 0;
}

if (args.Length == 1 && args[0] == "--quota-pace-review")
{
    TestQuotaPaceEstimate();
    TestQuotaPaceWeightedDailyTrend();
    TestQuotaCyclePace();
    TestQuotaPaceGuards();
    TestQuotaPaceForecastExpiry();
    TestQuotaPacePersistence();
    TestQuotaImportedCompaction();
    TestQuotaPacePopoverPresentation();
    Console.WriteLine("PASS quota pace calculation, reset, expiry and presentation");
    return 0;
}

if (args.Length > 0 && args[0] == "--system-usage-regressions")
{
    TestSystemUsageSamplingMath();
    TestSystemUsageBackgroundSerialization();
    TestSystemUsageSamplingAllocation();
    TestSystemUsagePopoverPresentation();
    if (args.Length == 2) RenderSystemUsagePolishCaptures(args[1]);
    Console.WriteLine("PASS system usage sampling and presentation");
    return 0;
}

if (args.Length == 1 && args[0] == "--persistence-regressions")
{
    PersistenceRegressionTests.SettingsTransientRead();
    LedgerMemoryTests.Run();
    PersistenceRegressionTests.LedgerTransactions();
    PersistenceRegressionTests.LedgerSaveRetry();
    PersistenceRegressionTests.ConversationHistoryPersistence();
    ConversationHistoryRefreshTests.Run();
    PersistenceRegressionTests.BuiltinDataRootIsolation();
    PluginLifecycleRegressionTests.Run();
    Console.WriteLine("PASS persistence and plugin lifecycle regressions");
    return 0;
}

if (args.Length == 2
    && string.Equals(args[0], "--host-job-lifetime-probe", StringComparison.OrdinalIgnoreCase))
{
    if (HostJobLifetimeIsolation.TryRelaunchOutsideTerminatingJob(
            hasIsolatedDataRoot: false,
            arguments: args))
    {
        return 0;
    }

    var querySucceeded = HostJobLifetimeIsolation.TryReadCurrentJob(
        out var isInJob,
        out var limitFlags);
    File.WriteAllText(
        args[1],
        string.Join('|', querySucceeded, isInJob, limitFlags));
    return 0;
}

if (args.Length > 0
    && string.Equals(args[0], "quota-import-fixture", StringComparison.OrdinalIgnoreCase))
{
    if (args.Length != 2)
    {
        Console.Error.WriteLine("quota-import-fixture: expected <fixture-directory>");
        return 1;
    }
    return RunQuotaImportFixture(args[1], Console.Out, Console.Error);
}

if (args.Length > 0 && args[0] == "--settings-layout-regressions")
{
    typeof(SettingsForm).Assembly.GetTypes().Single(type => type.Name == "ApplicationConfiguration")
        .GetMethod("Initialize", System.Reflection.BindingFlags.Static | System.Reflection.BindingFlags.Public | System.Reflection.BindingFlags.NonPublic)!
        .Invoke(null, null);
    TestNativeSettingsPanelContract();
    if (args.Length == 2) RenderSettingsCaptures(args[1]);
    Console.WriteLine("PASS settings layout after native DPI initialization");
    return 0;
}

var settingsDockCaptureIndex = Array.FindIndex(
    args,
    value => string.Equals(value, "--settings-dock-capture", StringComparison.OrdinalIgnoreCase));
if (settingsDockCaptureIndex >= 0)
{
    RenderSettingsDockCapture(settingsDockCaptureIndex + 1 < args.Length
        ? args[settingsDockCaptureIndex + 1]
        : Path.Combine("artifacts", "native-settings-panel"));
    return 0;
}

var antigravitySettingsIndex = Array.FindIndex(
    args,
    value => string.Equals(value, "--settings-antigravity-capture", StringComparison.OrdinalIgnoreCase));
if (antigravitySettingsIndex >= 0)
{
    RenderSettingsAntigravityCapture(antigravitySettingsIndex + 1 < args.Length
        ? args[antigravitySettingsIndex + 1]
        : Path.Combine("artifacts", "native-settings-panel"));
    return 0;
}

var settingsCaptureIndex = Array.FindIndex(
    args,
    value => string.Equals(value, "--settings-captures", StringComparison.OrdinalIgnoreCase));
if (settingsCaptureIndex >= 0)
{
    var outputDirectory = settingsCaptureIndex + 1 < args.Length
        ? args[settingsCaptureIndex + 1]
        : Path.Combine("artifacts", "native-settings-panel");
    RenderSettingsCaptures(outputDirectory);
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--cockpit-api-service", StringComparison.OrdinalIgnoreCase))
{
    TestCockpitCodexAccountDirectory();
    TestCockpitApiServiceCard();
    Console.WriteLine("PASS Cockpit API service aggregate");
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--ai-gateway-balance", StringComparison.OrdinalIgnoreCase))
{
    TestAiGatewayObserverPlugin();
    TestAiGatewayBalance();
    Console.WriteLine("PASS AI Gateway read-only balance");
    return 0;
}

if (args.Length == 3
    && string.Equals(args[0], "--ai-gateway-plugin-package", StringComparison.OrdinalIgnoreCase))
{
    TestAiGatewayPluginPackage(args[1], args[2]);
    Console.WriteLine("PASS AI Gateway verified package host protocol");
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--audit-regressions", StringComparison.OrdinalIgnoreCase))
{
    AuditFixRegressionTests.Run();
    Console.WriteLine("PASS Audit persistence, ledger, transport and host regressions");
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--sub2api-pool", StringComparison.OrdinalIgnoreCase))
{
    TestSub2ApiPool();
    Console.WriteLine("PASS Sub2API aggregate proxy usage and pool");
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--sub2api-account-availability", StringComparison.OrdinalIgnoreCase))
{
    TestSub2ApiAccountAvailabilityContract();
    Console.WriteLine("PASS Sub2API anonymous account availability contract");
    return 0;
}

var quotaTokenCaptureIndex = Array.FindIndex(
    args,
    value => string.Equals(value, "--quota-token-captures", StringComparison.OrdinalIgnoreCase));
if (quotaTokenCaptureIndex >= 0)
{
    var outputDirectory = quotaTokenCaptureIndex + 1 < args.Length
        ? args[quotaTokenCaptureIndex + 1]
        : Path.Combine("artifacts", "quota-token-current-used");
    RenderQuotaTokenEstimateCaptures(outputDirectory);
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--native-window-lifecycle", StringComparison.OrdinalIgnoreCase))
{
    try
    {
        TestNativeWindowLifecycle();
        Console.WriteLine("PASS native HWND lifecycle acceptance");
        return 0;
    }
    catch (Exception exception)
    {
        Console.Error.WriteLine($"FAIL native HWND lifecycle acceptance: {exception}");
        return 1;
    }
}

if (args.Length == 1 && args[0] == "--taskbar-window-regressions")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    TestDisplayTopologyIdentity();
    TestTaskbarFullWidthPlacement();
    TestTaskbarRowStability();
    TaskbarDpiReconnectTests.Run();
    TaskbarInlineDragTests.Run();
    TestTaskbarEmbeddingWithFakeTaskbar();
    TestNativeWindowLifecycle();
    Console.WriteLine("PASS taskbar detach, drag z-order and session reconnect regressions");
    return 0;
}

if (args.Length is 1 or 2 && args[0] == "--taskbar-dpi-reconnect")
{
    System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
    TaskbarDpiReconnectTests.Run(args.Length == 2 ? args[1] : null);
    Console.WriteLine("PASS proportional taskbar DPI changes without restart or DPI notification");
    return 0;
}

if (args.Length == 1
    && string.Equals(args[0], "--codex-startup-cache", StringComparison.OrdinalIgnoreCase))
{
    TestCodexSpendHistoryProjection();
    TestCodexStartupCacheActivation();
    Console.WriteLine("PASS Codex startup cache freshness and delayed activation");
    return 0;
}

if (args.Length == 4 && args[0] == "--token-ledger-baseline")
{
    var source = Path.GetFullPath(args[1]);
    var store = new AppSettingsStore(Path.GetFullPath(args[3]));
    if (string.Equals(source, store.CodexTokenUsageIndexPath, StringComparison.OrdinalIgnoreCase))
        throw new ArgumentException("Baseline must be staged separately.");
    var index = JsonSerializer.Deserialize<CodexTokenUsageIndex>(File.ReadAllText(source),
        new JsonSerializerOptions { PropertyNameCaseInsensitive = true }) ?? throw new InvalidDataException();
    var refreshed = new CodexTokenUsageReader(index).Refresh(DateTimeOffset.UtcNow);
    var baseline = refreshed.Index.WithHistoricalBaseline(long.Parse(args[2], CultureInfo.InvariantCulture), DateTimeOffset.UtcNow);
    store.SaveCodexTokenUsageIndex(baseline);
    Console.WriteLine(JsonSerializer.Serialize(new { baseline.HistoricalBaselineTokens, baseline.HistoricalBaselineAt, Output = store.CodexTokenUsageIndexPath }));
    return 0;
}

if (args.Length == 4 && args[0] == "--token-ledger-import")
{
    var source = Path.GetFullPath(args[1]);
    var store = new AppSettingsStore(Path.GetFullPath(args[3]));
    if (string.Equals(source, store.CodexTokenUsageIndexPath, StringComparison.OrdinalIgnoreCase))
        throw new ArgumentException("Import must write to a separate staging ledger.");
    var options = new JsonSerializerOptions { PropertyNameCaseInsensitive = true };
    var index = JsonSerializer.Deserialize<CodexTokenUsageIndex>(File.ReadAllText(source), options)
        ?? throw new InvalidDataException("Missing input index.");
    var reader = new CodexTokenUsageReader(index);
    var homes = new[] { CodexQuotaService.CodexHome(), Path.GetFullPath(args[2]) }
        .Concat(CockpitCodexInstanceActivity.ReadTokenUsageHomes()).ToArray();
    var result = reader.Refresh(homes, DateTimeOffset.UtcNow);
    store.SaveCodexTokenUsageIndex(result.Index);
    Console.WriteLine(JsonSerializer.Serialize(new
    {
        result.Summary?.LocalTokens, result.Summary?.TodayTokens, result.Summary?.SessionCount,
        Unresolved = result.Index.Files.Count(file => file.AccountingVersion != CodexTokenUsageIndex.CurrentAccountingVersion),
        Output = store.CodexTokenUsageIndexPath,
    }));
    return 0;
}

if (args.Length == 1 && args[0] == "--token-usage-recount")
{
    var store = new AppSettingsStore();
    var options = new JsonSerializerOptions { PropertyNameCaseInsensitive = true };
    var index = File.Exists(store.CodexTokenUsageIndexPath)
        ? JsonSerializer.Deserialize<CodexTokenUsageIndex>(File.ReadAllText(store.CodexTokenUsageIndexPath), options)
        : null;
    var history = File.Exists(store.CodexQuotaTokenHistoryPath)
        ? JsonSerializer.Deserialize<CodexQuotaTokenHistory>(File.ReadAllText(store.CodexQuotaTokenHistoryPath), options)
        : null;
    var now = DateTimeOffset.UtcNow;
    var reader = new CodexTokenUsageReader(index);
    var before = reader.Snapshot(now);
    var homes = new[] { CodexQuotaService.CodexHome() }.Concat(CockpitCodexInstanceActivity.ReadTokenUsageHomes())
        .Distinct(StringComparer.OrdinalIgnoreCase).ToArray();
    Console.Error.WriteLine($"Recounting {homes.Length} registered local homes without saving state.");
    var result = reader.Refresh(homes, now);
    var floor = new CodexQuotaTokenTracker(history).GetProfileLifetimeTotal();
    var display = result.Summary;
    var previousFiles = (index?.Files ?? []).ToDictionary(file => file.Key, StringComparer.Ordinal);
    long Contribution(CodexTokenUsageFileIndex file) => file.HasTokenData
        && (file.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion || file.LegacyLifetimeOnly == true)
            ? file.TotalTokens : 0;
    var changes = result.Index.Files.Select(file => new
    {
        category = !previousFiles.TryGetValue(file.Key, out var old) ? "new-session"
            : old.AccountingVersion != file.AccountingVersion ? "legacy-reaccounting" : "existing-session",
        delta = Contribution(file) - (old is null ? 0 : Contribution(old)),
    }).Where(change => change.delta != 0).GroupBy(change => change.category)
        .Select(group => new { category = group.Key, files = group.Count(), tokens = group.Sum(change => change.delta) }).ToArray();
    Console.WriteLine(JsonSerializer.Serialize(new
    {
        homes,
        previousLocalTokens = before?.LocalTokens,
        localTokens = result.Summary?.LocalTokens,
        todayTokens = result.Summary?.TodayTokens,
        sessionCount = result.Summary?.SessionCount,
        profileHistoryTokens = floor,
        displayTokens = display?.LocalTokens,
        changes,
    }));
    return 0;
}

var taskbarMiniCaptureIndex = Array.FindIndex(
    args,
    value => string.Equals(value, "--taskbar-mini-captures", StringComparison.OrdinalIgnoreCase));
if (taskbarMiniCaptureIndex >= 0)
{
    var smoke = args.Contains("--smoke", StringComparer.OrdinalIgnoreCase);
    var nextArg = taskbarMiniCaptureIndex + 1 < args.Length ? args[taskbarMiniCaptureIndex + 1] : null;
    var outputDirectory = !string.IsNullOrWhiteSpace(nextArg) && !nextArg.StartsWith("--", StringComparison.Ordinal)
        ? nextArg
        : Path.Combine("artifacts", "taskbar-mini");
    RenderTaskbarMiniCaptures(outputDirectory, smoke);
    return 0;
}

var localizationCaptureIndex = Array.FindIndex(
    args,
    value => string.Equals(value, "--localization-captures", StringComparison.OrdinalIgnoreCase));
if (localizationCaptureIndex >= 0)
{
    var outputDirectory = localizationCaptureIndex + 1 < args.Length
        ? args[localizationCaptureIndex + 1]
        : Path.Combine("artifacts", "native-localization");
    RenderLocalizationCaptures(outputDirectory);
    return 0;
}

if (args.Contains("--live", StringComparer.OrdinalIgnoreCase))
{
    var store = new AppSettingsStore();
    var settings = store.Load();
    using var coordinator = new QuotaCoordinator();
    var snapshot = await coordinator.RefreshAsync(settings, store.LoadCache(DateTimeOffset.UtcNow));
    foreach (var health in snapshot.Health)
    {
        Console.WriteLine($"{health.Provider}: connected={health.Connected}");
    }
    foreach (var card in snapshot.Cards)
    {
        Console.WriteLine($"card={card.Label}; provider={card.Provider}; windows={string.Join(',', card.Windows.Select(window => window.Label))}");
    }
    Console.WriteLine($"cards={snapshot.Cards.Count}; windows={snapshot.Cards.Sum(card => card.Windows.Count(window => window.UsedPercent is not null))}");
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
    ("Built-in plugin host data-root isolation", PersistenceRegressionTests.BuiltinDataRootIsolation),
    ("Plugin refresh and disable lifecycle", PluginLifecycleRegressionTests.Run),
    ("Claude usage parser", TestClaudeParser),
    ("Unified usage providers", () => UsageProviderFixtureTests.Run()),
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
    ("Codex rollout quota ownership", TestCodexRolloutQuotaOwnership),
    ("Codex JSONL byte, EOF and resume boundaries", TestCodexJsonlBoundaries),
    ("Codex rollout bounded scanner", TestCodexRolloutBoundedScanner),
    ("Codex quota token tracker", TestCodexQuotaTokenTracker),
    ("Codex local token aggregation", TestCodexTokenUsageAggregation),
    ("Codex multi-instance token aggregation", TestCodexMultiInstanceTokenUsage),
    ("Codex API-equivalent pricing", TestCodexApiEquivalentPricing),
    ("Codex spend history projection", TestCodexSpendHistoryProjection),
    ("Codex startup cache activation", TestCodexStartupCacheActivation),
    ("Codex rollout fixture CLI", TestCodexRolloutFixtureCli),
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
    ("Settings v2 plugin migration", TestSettingsV2PluginMigration),
    ("Native Router module", RouterModuleTests.Run),
    ("Provider local credential auto-discovery", TestProviderLocalCredentialAutoDiscovery),
    ("Bundled plugin extraction closes package file", TestBundledPluginExtraction),
    ("Plugin profile state redaction", TestPluginProfileStateRedaction),
    ("Plugin package malformed manifest rejection", TestPluginMalformedManifestRejection),
    ("Plugin filesystem fault isolation", TestPluginFilesystemFaultIsolation),
    ("Optional plugin catalog isolation", TestOptionalPluginCatalogIsolation),
    ("Optional plugin runtime catalog isolation", TestOptionalPluginRuntimeCatalogIsolation),
    ("Plugin host catalog and revisions", TestPluginHostCatalog),
    ("Plugin request ID validation", TestPluginRequestIdValidation),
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
    ("Taskbar compact AI Gateway balance", TestTaskbarCompactAiGatewayBalance),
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
    ("Build identity payload fixtures", TestBuildIdentityPayloadFixtures),
    ("Sub2API aggregate proxy usage and pool", TestSub2ApiPool),
    ("Sub2API anonymous account availability contract", TestSub2ApiAccountAvailabilityContract),
    ("Process plugin frame wire format", TestProcessFrameWireFormat),
    ("AI Gateway observer process plugin", TestAiGatewayObserverPlugin),
    ("Observer credential v1 compatibility", TestObserverCredentialFormat),
    ("AI Gateway read-only balance", TestAiGatewayBalance),
    ("AI Gateway read-only usage", TestAiGatewayUsage),
    ("Audit persistence, ledger, transport and host regressions", AuditFixRegressionTests.Run),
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
