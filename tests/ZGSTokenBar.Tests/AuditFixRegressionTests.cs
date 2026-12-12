using System.Buffers.Binary;
using System.Drawing;
using System.Net;
using System.Net.Http;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Host;
using ZGSTokenBar.Plugin.AiGatewayObserver;
using ZGSTokenBar.Plugin.Router;
using ZGSTokenBar.PluginAdapters;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Transport.NamedPipe;

internal static class AuditFixRegressionTests
{
    internal static void Run()
    {
        TestUsagePreferencesRoundTripAndMerge();
        TestPopoverAndBoardMemory();
        TestSettingsStorePatchAndFutureSchemaProtection();
        TestCredentialLockBusyContract();
        TestCodexSpendUnterminatedLineAndForkBaseline();
        TestCodexLedgerBaselineChangeClearsPending();
        TestExternalLedgerFallbackAndCorruptionProtection();
        TestUsageLedgerMultilineJsonl();
        TestObserverEndpointSchemes();
        TestGrokRefresherPerEntryRejectionAndUnixExpiry();
        TestPluginValidationAndProjections();
        TestRouterPluginTruncationAndOfflineQueue();
        TestPipeProtocolEofAndWatchTimeout();
        TestHostRevisionSanitizationAndTrustPreservation();
        TestAiGatewayYamlSectionTermination();
        TestRouterCatalogRejectsAllKey();
    }

    private static void TestUsagePreferencesRoundTripAndMerge()
    {
        var root = CreateTempDirectory("prefs");
        try
        {
            var store = new AppSettingsStore(root);
            var settings = new AppSettings
            {
                UsageBreakdownPeriod = "today",
                UsageActivityGrain = "weekly",
                UsageSelectedProvider = "Codex",
                UsageBoardLightTheme = true,
                UsageBoardCollapsedLedgers = ["grok", "codex", "grok", " "],
                RouterHistoryScope = "all",
                RefreshMinutes = 17,
            };
            store.Save(settings);
            var reloaded = store.Load();
            Check(reloaded.UsageBreakdownPeriod == "today", "Breakdown period persists across save/load.");
            Check(reloaded.UsageActivityGrain == "weekly", "Activity grain persists across save/load.");
            Check(reloaded.UsageSelectedProvider == "codex", "Selected provider normalizes and persists.");
            Check(reloaded.UsageBoardLightTheme, "UsageBoard light theme persists.");
            Check(reloaded.UsageBoardCollapsedLedgers.SequenceEqual(["codex", "grok"], StringComparer.Ordinal),
                "UsageBoard collapsed ledgers normalize, deduplicate, and persist.");
            Check(reloaded.RouterHistoryScope == "all", "Router history scope persists.");
            Check(reloaded.RefreshMinutes == 17, "Non-preset refresh minutes persist.");

            // Invalid values normalize cleanly to defaults.
            var bad = new AppSettings
            {
                UsageBreakdownPeriod = "century",
                UsageActivityGrain = "monthly",
                UsageSelectedProvider = "all",
                RouterHistoryScope = "year",
            };
            bad.Normalize();
            Check(bad.UsageBreakdownPeriod == UsagePopoverPreferences.DefaultBreakdownPeriod
                && bad.UsageActivityGrain == UsagePopoverPreferences.DefaultActivityGrain
                && bad.UsageSelectedProvider == string.Empty
                && bad.RouterHistoryScope == UsagePopoverPreferences.DefaultRouterHistoryScope,
                "Invalid UI preference strings normalize to safe defaults.");

            // MergeLiveNonDialogSettings preserves live UI preferences and unedited CLI plugin toggles.
            var live = new AppSettings
            {
                UsageBreakdownPeriod = "today",
                UsageActivityGrain = "weekly",
                UsageSelectedProvider = "grok",
                UsageBoardLightTheme = true,
                UsageBoardCollapsedLedgers = ["codex"],
                RouterHistoryScope = "all",
            };
            live.SetPluginEnabled("zgstokenbar.monitor.router", true);
            live.SetPluginEnabled("zgstokenbar.provider.claude", false);

            var dialog = new AppSettings();
            dialog.SetPluginEnabled("zgstokenbar.monitor.router", false);
            dialog.SetPluginEnabled("zgstokenbar.provider.claude", true);

            QuotaApplicationContext.MergeLiveNonDialogSettings(
                dialog,
                live,
                preserveDockRingWindowMode: true,
                editedPluginIds: new HashSet<string>(StringComparer.Ordinal) { "zgstokenbar.provider.claude" });

            Check(dialog.UsageBreakdownPeriod == "today"
                && dialog.UsageActivityGrain == "weekly"
                && dialog.UsageSelectedProvider == "grok"
                && dialog.UsageBoardLightTheme
                && dialog.UsageBoardCollapsedLedgers.SequenceEqual(["codex"], StringComparer.Ordinal)
                && dialog.RouterHistoryScope == "all",
                "Saving Settings dialog preserves all live non-dialog UI memory preferences.");
            Check(dialog.IsPluginEnabled("zgstokenbar.monitor.router", false),
                "Unedited plugin toggled via CLI while Settings was open is preserved.");
            Check(dialog.IsPluginEnabled("zgstokenbar.provider.claude", false),
                "Explicitly edited plugin inside Settings still applies.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestPopoverAndBoardMemory()
    {
        var now = DateTimeOffset.UtcNow;
        var today = DateOnly.FromDateTime(now.ToLocalTime().DateTime);
        var codex = new CodexTokenUsageSummary(1_000, 10_000, 2, now)
        {
            ActivityDays = [new(today.ToString("yyyy-MM-dd"), CodexSpendPeriod.Empty with { InputTokens = 800, OutputTokens = 200 })],
        };
        var external = new ExternalProviderTokenSummary(
            new Dictionary<string, IReadOnlyDictionary<DateOnly, long>>(StringComparer.Ordinal)
            {
                [ExternalProviderTokenLedger.GrokProviderId] = new Dictionary<DateOnly, long> { [today] = 500 },
            },
            new Dictionary<string, long>(StringComparer.Ordinal)
            {
                [ExternalProviderTokenLedger.GrokProviderId] = 500,
            },
            now);
        var aggBoth = MultiProviderTokenAggregator.Build(codex, external, today)!;
        var aggGrokOnly = MultiProviderTokenAggregator.Build(null, external, today)!;
        var sysSnapshot = new SystemUsageSnapshot(12, 40, 2, 10, 1, null, 1, 8, now);
        var liveContentBoth = new SystemUsagePopoverContent(sysSnapshot, false, LiveRates: true)
        {
            Activity = aggBoth.Activity,
            ProviderBreakdown = aggBoth.Breakdown,
            Aggregated = aggBoth,
        };
        var liveContentGrokOnly = new SystemUsagePopoverContent(sysSnapshot, false, LiveRates: true)
        {
            Activity = aggGrokOnly.Activity,
            ProviderBreakdown = aggGrokOnly.Breakdown,
            Aggregated = aggGrokOnly,
        };
        var sysContent = new SystemUsagePopoverContent(sysSnapshot, false, LiveRates: false);
        var text = NativeText.For("zh-CN");

        using var popover = new SystemUsagePopoverForm();
        TokenBreakdownPeriod? reportedPeriod = null;
        TokenActivityGrain? reportedGrain = null;
        string? reportedProvider = "unset";
        popover.BreakdownPeriodChanged += (_, p) => reportedPeriod = p;
        popover.ActivityGrainChanged += (_, g) => reportedGrain = g;
        popover.SelectedProviderChanged += (_, id) => reportedProvider = id;

        popover.SetBreakdownPeriod(TokenBreakdownPeriod.Today);
        popover.SetActivityGrain(TokenActivityGrain.Weekly);
        popover.SetSelectedProvider("codex");
        popover.UpdateContent(liveContentBoth, text);
        Check(popover.SelectedBreakdownPeriodForAcceptance == TokenBreakdownPeriod.Today, "Initial saved Today period is honored.");
        Check(popover.EffectiveActivityGrain == TokenActivityGrain.Weekly, "Initial saved Weekly grain is honored.");
        Check(popover.SelectedProviderScopeForAcceptance == "codex", "Initial saved provider scope is honored.");

        // Hovering CPU/RAM (LiveRates=false) must NOT wipe preferred provider, period, or grain.
        popover.UpdateContent(sysContent, text);
        popover.UpdateContent(liveContentBoth, text);
        Check(popover.SelectedBreakdownPeriodForAcceptance == TokenBreakdownPeriod.Today
            && popover.EffectiveActivityGrain == TokenActivityGrain.Weekly
            && popover.SelectedProviderScopeForAcceptance == "codex",
            "Switching shared popover to system usage and back preserves period, grain, and provider tab.");

        // Temporarily removing Codex falls back to All for display, then restores when Codex returns.
        popover.UpdateContent(liveContentGrokOnly, text);
        Check(popover.SelectedProviderScopeForAcceptance is null, "Absent provider falls back to All for rendering.");
        popover.UpdateContent(liveContentBoth, text);
        Check(popover.SelectedProviderScopeForAcceptance == "codex", "Returning provider restores preferred tab.");
        Check(reportedPeriod is null && reportedGrain is null && reportedProvider == "unset",
            "Programmatic setters and fallback rendering do not emit spurious user-change events.");

        // UsageBoardForm retains initial preferences and supports ApplyPreferences.
        using var board = new UsageBoardForm(1f, true, true, null, null, ["grok", "codex"]);
        Check(board.Light && board.CollapsedLedgers.SequenceEqual(["codex", "grok"], StringComparer.Ordinal),
            "UsageBoardForm initializes light theme and collapsed ledgers.");
        board.ApplyPreferences(false, ["claude"]);
        Check(!board.Light && board.CollapsedLedgers.SequenceEqual(["claude"], StringComparer.Ordinal),
            "UsageBoardForm ApplyPreferences updates state cleanly.");

        // SettingsForm preserves non-preset RefreshMinutes (e.g. 17) instead of silently resetting to 5.
        var customRefresh = new AppSettings { RefreshMinutes = 17, Locale = "zh-CN" };
        using var settingsForm = new SettingsForm(customRefresh, 96, renderOnly: true);
        settingsForm.SaveForProbe();
        Check(settingsForm.ResultSettings?.RefreshMinutes == 17,
            "SettingsForm preserves custom RefreshMinutes without clobbering to 5.");
    }

    private static void TestSettingsStorePatchAndFutureSchemaProtection()
    {
        var root = CreateTempDirectory("store-patch");
        try
        {
            var store = new AppSettingsStore(root);
            store.SetAiGatewayBalanceEnabled(true);
            var loaded = store.Load();
            Check(loaded.Locale == "zh-CN" && loaded.EnableAiGatewayBalance,
                "Partial AI Gateway toggle on absent settings file keeps zh-CN default and avoids legacy flip.");

            var subRoot = Path.Combine(root, "sub2api");
            var subStore = new AppSettingsStore(subRoot);
            subStore.SetSub2ApiPoolEnabled(true);
            var subRaw = File.ReadAllText(subStore.SettingsPath);
            Check(subRaw.Contains("\"locale\": \"zh-CN\"", StringComparison.Ordinal),
                "Partial Sub2API toggle on absent settings file writes full normalized defaults.");

            // Future schema version is write-protected.
            var futureRoot = Path.Combine(root, "future");
            Directory.CreateDirectory(futureRoot);
            var futureStore = new AppSettingsStore(futureRoot);
            const string futureJson = "{\"schemaVersion\":999,\"locale\":\"zh-CN\"}";
            File.WriteAllText(futureStore.SettingsPath, futureJson);
            Check(!futureStore.TryLoad(out _), "Future settings schema marks store write-protected.");
            var blocked = false;
            try { futureStore.Save(new AppSettings()); }
            catch (IOException) { blocked = true; }
            Check(blocked && File.ReadAllText(futureStore.SettingsPath) == futureJson,
                "Future settings schema cannot be overwritten with defaults.");

            // Second corrupt settings file preserves original .corrupt.bak AND writes a secondary backup.
            var corruptRoot = Path.Combine(root, "corrupt");
            Directory.CreateDirectory(corruptRoot);
            var corruptStore = new AppSettingsStore(corruptRoot);
            File.WriteAllText(corruptStore.SettingsPath, "{first-corrupt");
            _ = corruptStore.Load();
            Check(File.ReadAllText(corruptStore.SettingsPath + ".corrupt.bak") == "{first-corrupt",
                "First corrupt backup recorded.");
            File.WriteAllText(corruptStore.SettingsPath, "{second-corrupt");
            _ = corruptStore.Load();
            Check(File.ReadAllText(corruptStore.SettingsPath + ".corrupt.bak") == "{first-corrupt",
                "Original .corrupt.bak is never overwritten.");
            Check(Directory.GetFiles(corruptRoot, "settings.json.corrupt.*.bak")
                .Any(path => File.ReadAllText(path) == "{second-corrupt"),
                "Second distinct corrupt file is preserved in a timestamped backup.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestCredentialLockBusyContract()
    {
        var root = CreateTempDirectory("lock-busy");
        try
        {
            var target = Path.Combine(root, "sample.json");
            var lockPath = Path.Combine(root, ".sample.json.wmt.lock");
            using var held = new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
            var wrote = CredentialSupport.AtomicWrite(target, "{\"ok\":true}");
            Check(!wrote, "AtomicWrite returns false instead of throwing IOException when lock stays busy.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestCodexSpendUnterminatedLineAndForkBaseline()
    {
        var root = CreateTempDirectory("codex-spend");
        try
        {
            var home = Path.Combine(root, "home");
            var sessions = Path.Combine(home, "sessions");
            Directory.CreateDirectory(sessions);
            var now = new DateTimeOffset(2026, 11, 15, 10, 0, 0, TimeSpan.Zero);

            // 1. Unterminated final token_count line on incremental refresh must not be lost once '\n' arrives.
            var sessionPath = Path.Combine(sessions, "unterminated.jsonl");
            var line1 = TokenCountLine(now.AddMinutes(-3), 100, 100);
            var line2 = TokenCountLine(now.AddMinutes(-2), 250, 150);
            File.WriteAllText(sessionPath, line1 + "\n");
            File.SetLastWriteTimeUtc(sessionPath, now.AddMinutes(-3).UtcDateTime);
            var reader = new CodexTokenUsageReader(new CodexTokenUsageIndex());
            var r1 = reader.Refresh([home], now);
            Check(r1.Summary?.LocalTokens == 100, "Initial complete line counts 100 tokens.");

            // Append line2 WITHOUT trailing newline.
            File.AppendAllText(sessionPath, line2);
            File.SetLastWriteTimeUtc(sessionPath, now.AddMinutes(-2).UtcDateTime);
            var r2 = new CodexTokenUsageReader(r1.Index).Refresh([home], now);
            Check(r2.Summary?.LocalTokens == 100, "Incremental spend scan waits for newline on line2.");

            // Complete line2 with '\n'.
            File.AppendAllText(sessionPath, "\n");
            File.SetLastWriteTimeUtc(sessionPath, now.AddMinutes(-1).UtcDateTime);
            var r3 = new CodexTokenUsageReader(r2.Index).Refresh([home], now);
            Check(r3.Summary?.LocalTokens == 250, "Completing unterminated line2 adds all 150 tokens with zero loss.");

            // 2. Session seen after session_meta\n before first token_count attributes spend properly on refresh #2.
            var metaFirst = Path.Combine(sessions, "meta-first.jsonl");
            var metaLine = JsonSerializer.Serialize(new
            {
                timestamp = now.AddMinutes(-2).ToString("O"),
                type = "session_meta",
                payload = new { id = "meta-first", model = "gpt-5.4" },
            });
            File.WriteAllText(metaFirst, metaLine + "\n");
            File.SetLastWriteTimeUtc(metaFirst, now.AddMinutes(-2).UtcDateTime);
            var m1 = new CodexTokenUsageReader(new CodexTokenUsageIndex()).Refresh([home], now);
            File.AppendAllText(metaFirst, TokenCountLine(now.AddMinutes(-1), 400, 400) + "\n");
            File.SetLastWriteTimeUtc(metaFirst, now.AddMinutes(-1).UtcDateTime);
            var m2 = new CodexTokenUsageReader(m1.Index).Refresh([home], now);
            var metaEntry = m2.Index.Files.Single(f => f.Key.EndsWith("meta-first.jsonl", StringComparison.Ordinal) || f.DailyModelUsage?.Any(d => d.InputTokens == 320) == true);
            Check(metaEntry.DailyModelUsage is { Count: > 0 } && metaEntry.DailyModelUsage.All(d => d.UnattributedTokens == 0),
                "First token_count after prior session_meta scan attributes input/cache/output instead of UnattributedTokens.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestCodexLedgerBaselineChangeClearsPending()
    {
        var root = CreateTempDirectory("ledger-baseline");
        try
        {
            var data = Path.Combine(root, "data");
            var home = Path.Combine(root, "home");
            var sessions = Path.Combine(home, "sessions");
            Directory.CreateDirectory(sessions);
            var now = new DateTimeOffset(2026, 11, 15, 10, 0, 0, TimeSpan.Zero);
            File.WriteAllText(Path.Combine(sessions, "s1.jsonl"), TokenCountLine(now.AddMinutes(-2), 500, 500) + "\n");
            var store = new AppSettingsStore(data);
            store.SaveCodexTokenUsageIndex(new CodexTokenUsageIndex());
            var ledger = new CodexTokenUsageLedger(store, () => [home]);

            // Hold index write lock during first refresh so _pending stays populated.
            var lockPath = Path.Combine(data, ".codex-token-usage-index.json.wmt.lock");
            using (new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None))
            {
                _ = ledger.Refresh(now);
            }

            // Install a new historical baseline on disk from another writer.
            var otherStore = new AppSettingsStore(data);
            otherStore.SaveCodexTokenUsageIndex(new CodexTokenUsageIndex().WithHistoricalBaseline(50_000, now.AddMinutes(-5)));

            // Next refresh must recover onto the new baseline instead of livelocking.
            var recovered = ledger.Refresh(now);
            Check(recovered is not null && recovered.LocalTokens >= 50_000,
                "Ledger discards stale _pending when on-disk HistoricalBaselineTokens changes instead of livelocking.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestExternalLedgerFallbackAndCorruptionProtection()
    {
        var root = CreateTempDirectory("ext-ledger");
        try
        {
            var data = Path.Combine(root, "data");
            var sessionDir = Path.Combine(root, ".grok", "sessions", "proj-a", "sess-a");
            Directory.CreateDirectory(sessionDir);
            var now = new DateTimeOffset(2026, 11, 15, 10, 0, 0, TimeSpan.Zero);
            var iso = now.ToString("O");
            var unix = now.ToUnixTimeSeconds();
            var usageJson = Path.Combine(sessionDir, "usage.json");
            var updatesJsonl = Path.Combine(sessionDir, "updates.jsonl");

            var usageBody = $$"""
            {
              "updatedAt": "{{iso}}",
              "session": { "totalTokens": 1000, "inputTokens": 800, "outputTokens": 200 },
              "turns": [
                { "startedAt": "{{iso}}", "endedAt": "{{iso}}", "totalTokens": 1000, "inputTokens": 800, "outputTokens": 200 }
              ]
            }
            """;
            var updateLine = $"{{\"method\":\"_x.ai/session/update\",\"timestamp\":{unix},\"params\":{{\"update\":{{\"sessionUpdate\":\"turn_completed\",\"usage\":{{\"totalTokens\":1000,\"inputTokens\":800,\"outputTokens\":200}}}}}}}}\n";
            File.WriteAllText(usageJson, usageBody);
            File.WriteAllText(updatesJsonl, updateLine);

            var paths = new UsagePaths(root, root, data);
            var ledger = new ExternalProviderTokenLedger(data, paths, ProcessUsageEnvironment.Instance);
            var s1 = ledger.Refresh(now);
            Check(s1?.ByProviderTotal.GetValueOrDefault(ExternalProviderTokenLedger.GrokProviderId) == 1000,
                "Initial Grok read counts usage.json once.");

            // Simulate usage.json temporarily empty -> fallback to updates.jsonl must remove old usage.json entry (no 2x double-count).
            File.WriteAllText(usageJson, string.Empty);
            var s2 = ledger.Refresh(now.AddSeconds(5));
            Check(s2?.ByProviderTotal.GetValueOrDefault(ExternalProviderTokenLedger.GrokProviderId) == 1000,
                "Grok fallback to updates.jsonl replaces old usage.json entry without double-counting.");

            // Corrupt ledger state file is preserved and write-protected instead of wiped.
            var corruptData = Path.Combine(root, "corrupt-data");
            Directory.CreateDirectory(corruptData);
            var ledgerFile = Path.Combine(corruptData, ExternalProviderTokenLedger.FileName);
            File.WriteAllText(ledgerFile, "{corrupt-external-ledger");
            var corruptLedger = new ExternalProviderTokenLedger(corruptData, paths, ProcessUsageEnvironment.Instance);
            _ = corruptLedger.Refresh(now);
            Check(File.ReadAllText(ledgerFile) == "{corrupt-external-ledger"
                && File.Exists(ledgerFile + ".corrupt.bak"),
                "Corrupt external token ledger is backed up and write-protected rather than overwritten.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestUsageLedgerMultilineJsonl()
    {
        var jsonl = "{\"timestamp\":\"2026-11-15T10:00:00Z\",\"totalTokens\":120}\n{\"timestamp\":\"2026-11-15T10:01:00Z\",\"totalTokens\":230}\n";
        var events = UsageLedgerReader.Parse(jsonl);
        Check(events.Count == 2 && events.Sum(e => e.Tokens) == 350,
            "UsageLedgerReader.Parse parses multi-line JSONL starting with '{'.");
    }

    private static void TestObserverEndpointSchemes()
    {
        Check(!ObserverEndpoint.TryNormalize("file://localhost", out _), "file://localhost is rejected.");
        Check(!ObserverEndpoint.TryNormalize("ftp://127.0.0.1:21", out _), "ftp://127.0.0.1 is rejected.");
        Check(ObserverEndpoint.TryNormalize("http://127.0.0.1:8080", out _), "http loopback is accepted.");
        Check(ObserverEndpoint.TryNormalize("https://observer.example.com", out _), "https remote is accepted.");
    }

    private static void TestGrokRefresherPerEntryRejectionAndUnixExpiry()
    {
        var root = CreateTempDirectory("grok-refresher");
        try
        {
            var authPath = Path.Combine(root, "auth.json");
            var now = new DateTimeOffset(2026, 11, 15, 10, 0, 0, TimeSpan.Zero);
            var expiredUnix = now.AddMinutes(-10).ToUnixTimeSeconds();
            File.WriteAllText(authPath, $$"""
            {
              "acctA": {
                "key": "old-a",
                "access_token": "old-a",
                "refresh_token": "bad-refresh-a",
                "oidc_client_id": "cli-id",
                "oidc_issuer": "{{GrokTokenRefresher.Issuer}}",
                "expiresAt": {{expiredUnix}}
              },
              "acctB": {
                "key": "old-b",
                "access_token": "old-b",
                "refresh_token": "good-refresh-b",
                "oidc_client_id": "cli-id",
                "oidc_issuer": "{{GrokTokenRefresher.Issuer}}",
                "expiresAt": {{expiredUnix}}
              }
            }
            """);

            var transport = new DelegateTransport(req =>
            {
                if (req.Body?.Contains("bad-refresh-a", StringComparison.Ordinal) == true)
                    return new UsageHttpResult(401, "{}", null);
                return new UsageHttpResult(200, """{"access_token":"new-b","refresh_token":"rot-b","expires_in":3600}""", null);
            });

            var tokenA = GrokTokenRefresher.RefreshAsync(authPath, "acctA", transport, now, CancellationToken.None).GetAwaiter().GetResult();
            Check(tokenA is null, "Rejected account A returns null.");
            var tokenB = GrokTokenRefresher.RefreshAsync(authPath, "acctB", transport, now, CancellationToken.None).GetAwaiter().GetResult();
            Check(tokenB == "new-b", "Rejected account A does not block sibling account B in multi-account auth.json.");
            using var doc = JsonDocument.Parse(File.ReadAllText(authPath));
            Check(doc.RootElement.GetProperty("acctB").GetProperty("access_token").GetString() == "new-b",
                "Grok refresh updates access_token alongside key.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestPluginValidationAndProjections()
    {
        var manifest = new PluginManifest(1, "test.validation", "1.0.0", 1, 0, PluginRuntime.Builtin,
            false, "testval", ["quota"], false, 10, []);
        var nullHealthSnapshot = new PluginDataSnapshot("test.validation", DateTimeOffset.UtcNow, null!, [], []);
        var errors = PluginValidation.ValidateSnapshot(manifest, nullHealthSnapshot);
        Check(errors.Contains("missing_health"), "ValidateSnapshot catches null Health instead of accepting it.");

        var nullCardsSnapshot = new PluginDataSnapshot("test.validation", DateTimeOffset.UtcNow,
            new(PluginHealthCode.Current, true, false, DateTimeOffset.UtcNow, "ok"), [null!], [null!]);
        var nullErrors = PluginValidation.ValidateSnapshot(manifest, nullCardsSnapshot);
        Check(nullErrors.Contains("null_mini_card") && nullErrors.Contains("null_detail"),
            "ValidateSnapshot catches null elements without throwing NullReferenceException.");

        // CorePluginProjection truncates 4096-char titles and caps >8 windows with balance.
        var now = DateTimeOffset.UtcNow;
        var longTitle = new string('A', 2000);
        var turn = new CodexConversationTurn("sess-1", "turn-1", "gpt-5.4", "high",
            now.AddMinutes(-1), now, 100, 10, true, true)
        {
            ProjectName = "proj",
            Title = longTitle,
        };
        var codexSummary = new CodexTokenUsageSummary(100, 1000, 1, now) { RecentTurns = [turn] };
        var codexManifest = new PluginManifest(1, "zgstokenbar.usage.codex-local", "1.0.0", 1, 0, PluginRuntime.Builtin,
            false, "codex-local", ["usage"], false, 10, []);
        var codexSnapshot = CorePluginProjection.CodexUsage(codexManifest.Id, codexSummary, now);
        Check(PluginValidation.ValidateSnapshot(codexManifest, codexSnapshot).Count == 0,
            "CorePluginProjection truncates long turn titles within 512 code points.");

        var windows = Enumerable.Range(0, 10).Select(i => new QuotaWindow($"w{i}", i * 5, now.AddHours(i + 1), TimeSpan.FromHours(5))).ToArray();
        var bigCard = new QuotaCard("card1", ProviderKind.Codex, "Codex", "pro", "#fff", true, windows)
        {
            Balance = new AiGatewayBalance(AiGatewayBalanceStatus.Available, "USD", 12m, 10m, 2m, now),
        };
        var providerResult = new ProviderResult(ProviderKind.Codex, [bigCard], new(ProviderKind.Codex, true, "ok", ProviderHealthCode.Current));
        var projected = CorePluginProjection.Provider(manifest.Id, "codex", "icon", "accent", providerResult);
        Check(PluginValidation.ValidateSnapshot(manifest, projected).Count == 0
            && projected.MiniCards[0].Summary.Count <= 8,
            "CorePluginProjection keeps balance + window summary within 8 items.");
    }

    private static void TestRouterPluginTruncationAndOfflineQueue()
    {
        var staleObserved = DateTimeOffset.UtcNow.AddMinutes(-5).ToUnixTimeSeconds();
        var longTask = new string('X', 1200);
        var handler = new StubHttpHandler(req =>
        {
            var path = req.RequestUri!.AbsolutePath;
            if (path == "/health") return JsonResponse("""{"apiVersion":1,"instanceId":"0123456789abcdef0123456789abcdef"}""");
            if (path == "/api/projects") return JsonResponse("""[{"key":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","name":"Proj","pending":3}]""");
            if (path == "/api/view")
                return JsonResponse($$"""{"projectKey":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","headline":"运行中","task":"{{longTask}}","queuedCount":7,"observedAt":{{staleObserved}}}""");
            return new HttpResponseMessage(HttpStatusCode.NotFound);
        });
        using var client = new RouterMonitorClient(handler);
        var plugin = new RouterPlugin(client);
        var snap = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), CancellationToken.None).AsTask().GetAwaiter().GetResult();
        Check(PluginValidation.ValidateSnapshot(plugin.Manifest, snap).Count == 0,
            "RouterPlugin truncates >512-char task text so ValidateSnapshot succeeds.");
        var queued = snap.MiniCards[0].Summary.Single(item => item.LabelKey == "router.queued").Value.Integer;
        Check(queued == 0, "Stale/offline Router snapshot does not leak stale queuedCount.");

        var ioHandler = new StubHttpHandler(_ => throw new IOException("connection reset"));
        using var ioClient = new RouterMonitorClient(ioHandler);
        var ioPlugin = new RouterPlugin(ioClient);
        var ioSnap = ioPlugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), CancellationToken.None).AsTask().GetAwaiter().GetResult();
        Check(ioSnap.Health.Code == PluginHealthCode.Unavailable, "RouterPlugin handles IOException gracefully.");
    }

    private static void TestPipeProtocolEofAndWatchTimeout()
    {
        // Clean 0-byte EOF returns default (null) rather than throwing InvalidDataException.
        using (var empty = new MemoryStream())
        {
            var eof = PipeProtocol.ReadAsync(empty, ApiJsonContext.Default.ApiResponseEnvelope, CancellationToken.None).AsTask().GetAwaiter().GetResult();
            Check(eof is null, "PipeProtocol returns null on clean 0-byte EOF.");
        }

        // Truncated 2-byte header throws EndOfStreamException rather than clean EOF.
        using (var truncatedHeader = new MemoryStream([1, 2]))
        {
            var threwEof = false;
            try
            {
                _ = PipeProtocol.ReadAsync(truncatedHeader, ApiJsonContext.Default.ApiResponseEnvelope, CancellationToken.None).AsTask().GetAwaiter().GetResult();
            }
            catch (EndOfStreamException) { threwEof = true; }
            Check(threwEof, "PipeProtocol throws EndOfStreamException on truncated header.");
        }

        // Clean EOF after 4-byte length header throws EndOfStreamException rather than JsonException on NULs.
        var headerOnly = new byte[4];
        BinaryPrimitives.WriteInt32LittleEndian(headerOnly, 16);
        using (var missingPayload = new MemoryStream(headerOnly))
        {
            var threwEof = false;
            try
            {
                _ = PipeProtocol.ReadAsync(missingPayload, ApiJsonContext.Default.ApiResponseEnvelope, CancellationToken.None).AsTask().GetAwaiter().GetResult();
            }
            catch (EndOfStreamException) { threwEof = true; }
            Check(threwEof, "PipeProtocol throws EndOfStreamException when payload is missing after header.");
        }

        // WatchAsync returns app_not_running quickly when pipe does not exist.
        var missingPipe = new ZgsNamedPipeClient($"ZGSTokenBar.MissingTest.{Guid.NewGuid():N}");
        var watchRequest = new ApiRequestEnvelope(1, "req-watch-1", "events.watch", null);
        var sw = System.Diagnostics.Stopwatch.StartNew();
        object? first = null;
        var watchTask = Task.Run(async () =>
        {
            await foreach (var item in missingPipe.WatchAsync(watchRequest, CancellationToken.None, TimeSpan.FromMilliseconds(250)))
            {
                first = item;
                break;
            }
        });
        Check(watchTask.Wait(TimeSpan.FromSeconds(5)) && sw.Elapsed < TimeSpan.FromSeconds(4),
            "WatchAsync honors connectTimeout instead of hanging indefinitely on missing Windows pipe.");
        Check(first is ApiResponseEnvelope { Ok: false, Error.Code: "app_not_running" },
            "WatchAsync yields app_not_running when host pipe is absent.");
    }

    private static void TestHostRevisionSanitizationAndTrustPreservation()
    {
        var root = CreateTempDirectory("host-audit");
        try
        {
            var badPlugin = new InvalidSnapshotPlugin();
            var trustFailPlugin = new TrustFailStartPlugin();
            var profile = new EffectiveProfile(
                1,
                "desktop",
                [],
                [
                    new(badPlugin.Manifest.Id, badPlugin.Manifest.Version, true, 10, new Dictionary<string, JsonElement>()),
                    new(trustFailPlugin.Manifest.Id, trustFailPlugin.Manifest.Version, true, 11, new Dictionary<string, JsonElement>()),
                ]);
            var desktop = new OutOfOrderMiniDesktop();
            using var hostWrapper = new AsyncDisposeGuard<ZgsTokenBarHost>(
                new ZgsTokenBarHost([badPlugin, trustFailPlugin], profile, "1.0.0", root, desktop, persistProfileState: false));
            var host = hostWrapper.Value;
            host.StartAsync().AsTask().GetAwaiter().GetResult();

            // 1. RefreshPluginAsync returns sanitized InvalidContribution snapshot instead of raw invalid snapshot.
            var refreshed = host.RefreshPluginAsync(badPlugin.Manifest.Id, "test", CancellationToken.None).AsTask().GetAwaiter().GetResult();
            Check(refreshed.Health.Code == PluginHealthCode.InvalidContribution && refreshed.MiniCards.Count == 0,
                "RefreshPluginAsync returns sanitized InvalidContribution snapshot.");

            // 2. Startup TrustFailed is preserved across RefreshPluginAsync instead of overwritten with Unavailable.
            var threwTrust = false;
            try
            {
                _ = host.RefreshPluginAsync(trustFailPlugin.Manifest.Id, "test", CancellationToken.None).AsTask().GetAwaiter().GetResult();
            }
            catch (HostCommandException ex) when (ex.Code == "trust_failed") { threwTrust = true; }
            Check(threwTrust && host.DescribePlugin(trustFailPlugin.Manifest.Id)?.Health.Code == PluginHealthCode.TrustFailed,
                "Startup TrustFailed remains TrustFailed after refresh.");

            // 3. RecordMiniMutation never regresses _uiRevision backwards.
            desktop.NextUiRevision = 5;
            var r5 = host.DispatchAsync(new ApiRequestEnvelope(1, "req-mini-1", "ui.mini.setCollapsed",
                JsonDocument.Parse("""{"collapsed":true,"expectedUiRevision":0}""").RootElement.Clone()), CancellationToken.None).AsTask().GetAwaiter().GetResult();
            Check(r5.Ok && host.Describe().Revisions.UiRevision == 5, "UI revision advances to 5.");

            desktop.NextUiRevision = 3;
            var r3 = host.DispatchAsync(new ApiRequestEnvelope(1, "req-mini-2", "ui.mini.setCollapsed",
                JsonDocument.Parse("""{"collapsed":false,"expectedUiRevision":5}""").RootElement.Clone()), CancellationToken.None).AsTask().GetAwaiter().GetResult();
            Check(r3.Ok && host.Describe().Revisions.UiRevision == 5, "Lower returned UiRevision does not regress host _uiRevision.");
        }
        finally { DeleteDir(root); }
    }

    private static void TestAiGatewayYamlSectionTermination()
    {
        const string yaml = """
        llm-deepseek:
          apiKeyEnv: DEEPSEEK_KEY
        provider.openai:
          apiKeyEnv: OTHER_KEY
        ---
        extra:
          apiKeyEnv: DOC2_KEY
        """;
        var reference = AiGatewayObserverClient.ParseSettingsCredentialReference(Encoding.UTF8.GetBytes(yaml));
        Check(reference == "DEEPSEEK_KEY",
            "YAML parser stops llm-deepseek section at dotted top-level keys and document markers.");
    }

    private static void TestRouterCatalogRejectsAllKey()
    {
        var handler = new StubHttpHandler(req =>
        {
            if (req.RequestUri!.AbsolutePath == "/api/projects")
                return JsonResponse("""[{"key":"all","name":"Loop","pending":1}]""");
            return new HttpResponseMessage(HttpStatusCode.NotFound);
        });
        using var client = new RouterMonitorClient(handler);
        var rejected = false;
        try
        {
            _ = client.QueueAsync(RouterMonitorClient.AllProjects, 0, CancellationToken.None).GetAwaiter().GetResult();
        }
        catch (InvalidDataException) { rejected = true; }
        Check(rejected, "RouterMonitorClient rejects non-hex 'all' key in catalog instead of recursing.");
    }

    private static string TokenCountLine(DateTimeOffset at, long total, long last) =>
        JsonSerializer.Serialize(new
        {
            timestamp = at.ToString("O"),
            type = "event_msg",
            payload = new
            {
                type = "token_count",
                info = new
                {
                    total_token_usage = new
                    {
                        total_tokens = total,
                        input_tokens = total * 4 / 5,
                        cached_input_tokens = total / 5,
                        cache_write_input_tokens = 0L,
                        output_tokens = total / 5,
                    },
                    last_token_usage = new
                    {
                        total_tokens = last,
                        input_tokens = last * 4 / 5,
                        cached_input_tokens = last / 5,
                        cache_write_input_tokens = 0L,
                        output_tokens = last / 5,
                    },
                },
            },
        });

    private static HttpResponseMessage JsonResponse(string json) =>
        new(HttpStatusCode.OK) { Content = new StringContent(json, Encoding.UTF8, "application/json") };

    private static string CreateTempDirectory(string name)
    {
        var path = Path.Combine(Path.GetTempPath(), $"zgstokenbar-audit-{name}-{Guid.NewGuid():N}");
        Directory.CreateDirectory(path);
        return path;
    }

    private static void DeleteDir(string path)
    {
        try { if (Directory.Exists(path)) Directory.Delete(path, recursive: true); }
        catch { }
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }

    private sealed class DelegateTransport(Func<UsageHttpRequest, UsageHttpResult> handler) : IUsageTransport
    {
        public Task<UsageHttpResult> SendAsync(UsageHttpRequest request, CancellationToken cancellationToken) =>
            Task.FromResult(handler(request));
    }

    private sealed class StubHttpHandler(Func<HttpRequestMessage, HttpResponseMessage> handler) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken) =>
            Task.FromResult(handler(request));
    }

    private sealed class InvalidSnapshotPlugin : BuiltinPluginBase, IDataSource
    {
        public override PluginManifest Manifest { get; } = new(1, "test.audit.invalid", "1.0.0", 1, 0,
            PluginRuntime.Builtin, false, "auditinvalid", ["quota"], false, 10, []);

        public ValueTask<PluginDataSnapshot> RefreshAsync(PluginRefreshContext context, CancellationToken cancellationToken)
        {
            var tooLong = new string('Z', 600);
            var card = new MiniCardContribution("card.bad", Manifest.Id, "grp", ContributionKind.Metric, 0,
                "title", "icon", "accent", [new("lbl", new("text", Text: tooLong))]);
            return ValueTask.FromResult(new PluginDataSnapshot(
                Manifest.Id, context.Now, new(PluginHealthCode.Current, true, false, context.Now, "ok"), [card], []));
        }
    }

    private sealed class TrustFailStartPlugin : BuiltinPluginBase, IDataSource
    {
        public override PluginManifest Manifest { get; } = new(1, "test.audit.trustfail", "1.0.0", 1, 0,
            PluginRuntime.Builtin, false, "audittrust", ["quota"], false, 11, []);

        public override ValueTask StartAsync(PluginStartContext context, CancellationToken cancellationToken) =>
            throw new HostCommandException("trust_failed", "Simulated trust failure.");

        public ValueTask<PluginDataSnapshot> RefreshAsync(PluginRefreshContext context, CancellationToken cancellationToken) =>
            throw new HostCommandException("plugin_disabled", "Not started.");
    }

    private sealed class OutOfOrderMiniDesktop : IDesktopControl
    {
        public long NextUiRevision { get; set; }
        public ValueTask<MiniState> GetMiniStateAsync(CancellationToken cancellationToken) =>
            ValueTask.FromResult(new MiniState(true, false, new(0, 0, 100, 40), "docked", NextUiRevision, []));
        public ValueTask<MiniMutationResult> SetMiniCollapsedAsync(bool collapsed, long expectedUiRevision, CancellationToken cancellationToken) =>
            ValueTask.FromResult(new MiniMutationResult(NextUiRevision, NextUiRevision, collapsed, new(0, 0, 100, 40), new(0, 0, 100, 40), true, true, null, null, []));
        public ValueTask<MiniMutationResult> SetMiniAreaAsync(string areaId, bool? collapsed, int? width, long expectedUiRevision, CancellationToken cancellationToken) =>
            throw new NotSupportedException();
        public ValueTask<MiniMutationResult> MoveMiniAreaAsync(string areaId, string? beforeAreaId, long expectedUiRevision, CancellationToken cancellationToken) =>
            throw new NotSupportedException();
        public ValueTask<WindowInspection> InspectWindowAsync(CancellationToken cancellationToken) =>
            throw new NotSupportedException();
        public ValueTask RequestRefreshAsync(bool reloadSettings, CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask OpenSettingsAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask RequestExitAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask PersistPluginEnabledAsync(string pluginId, bool enabled, CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask SetRouterVisibleAsync(bool visible, CancellationToken cancellationToken, bool history = false, string? projectKey = null, bool details = false) => ValueTask.CompletedTask;
        public ValueTask<CodexHistoryExportChunk> ReadCodexHistoryAsync(CodexHistoryExportRequest request, CancellationToken cancellationToken) =>
            throw new NotSupportedException();
        public ValueTask OpenCodexImportsAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask<DockAccountDisplay> ConfigureAccountDisplayAsync(DockAccountDisplayRequest request, CancellationToken cancellationToken) =>
            throw new NotSupportedException();
    }

    private sealed class AsyncDisposeGuard<T>(T value) : IDisposable where T : IAsyncDisposable
    {
        public T Value { get; } = value;
        public void Dispose() => Value.DisposeAsync().AsTask().GetAwaiter().GetResult();
    }
}
