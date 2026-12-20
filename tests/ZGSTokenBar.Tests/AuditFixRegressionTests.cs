using System.Buffers.Binary;
using System.Drawing;
using System.Net;
using System.Net.Http;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.AiGatewayObserver;
using ZGSTokenBar.Plugin.Router;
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
        TestGrokRefresherPerEntryRejectionAndUnixExpiry();
        TestRouterPluginTruncationAndOfflineQueue();
        TestPipeProtocolAndDesktopRpcServer();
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
        using var plugin = new RouterPlugin(client);
        var reading = plugin.RefreshAsync(CancellationToken.None).AsTask().GetAwaiter().GetResult();
        var taskText = reading.Card!.Summary.Single(item => item.LabelKey == "router.task").Value.Text!;
        Check(taskText.EnumerateRunes().Count() <= ZgsHostApi.MaximumDisplayCodePoints,
            "RouterPlugin truncates >512-char task text within display code-point cap.");
        var queued = reading.Card.Summary.Single(item => item.LabelKey == "router.queued").Value.Integer;
        Check(queued == 0 && !reading.Connected, "Stale/offline Router snapshot does not leak stale queuedCount.");

        var ioHandler = new StubHttpHandler(_ => throw new IOException("connection reset"));
        using var ioClient = new RouterMonitorClient(ioHandler);
        using var ioPlugin = new RouterPlugin(ioClient);
        var ioReading = ioPlugin.RefreshAsync(CancellationToken.None).AsTask().GetAwaiter().GetResult();
        Check(!ioReading.Connected, "RouterPlugin handles IOException gracefully.");
    }

    private static void TestPipeProtocolAndDesktopRpcServer()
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

        // Missing pipe returns app_not_running quickly.
        var missingPipe = new ZgsNamedPipeClient($"ZGSTokenBar.MissingTest.{Guid.NewGuid():N}");
        var missing = missingPipe.InvokeAsync(new ApiRequestEnvelope(1, "req-miss-1", "host.describe", null), TimeSpan.FromMilliseconds(250))
            .AsTask().GetAwaiter().GetResult();
        Check(!missing.Ok && missing.Error?.Code == "app_not_running", "Missing pipe returns app_not_running.");

        // Real NamedPipeServer + DesktopRpcDispatcher roundtrip.
        var desktop = new FakeDesktopControl();
        var dispatcher = new DesktopRpcDispatcher(desktop, "3.0.0-test");
        var pipeName = $"ZGSTokenBar.RpcTest.{Guid.NewGuid():N}";
        using var serverGuard = new AsyncDisposeGuard<ZgsNamedPipeServer>(new ZgsNamedPipeServer(dispatcher, pipeName));
        serverGuard.Value.Start();
        var pipeClient = new ZgsNamedPipeClient(pipeName);

        var described = pipeClient.InvokeAsync(new ApiRequestEnvelope(1, "req-desc", "host.describe", null), TimeSpan.FromSeconds(5))
            .AsTask().GetAwaiter().GetResult();
        Check(described.Ok && described.Result?.Deserialize(ApiJsonContext.Default.HostDescription)?.ProductVersion == "3.0.0-test",
            "host.describe succeeds over named pipe.");

        var listed = pipeClient.InvokeAsync(new ApiRequestEnvelope(1, "req-list", "plugin.list", null), TimeSpan.FromSeconds(5))
            .AsTask().GetAwaiter().GetResult();
        Check(listed.Ok && (listed.Result?.Deserialize(ApiJsonContext.Default.ModuleStatusArray)?.Length ?? 0) == ModuleCatalog.All.Length,
            "plugin.list returns built-in modules.");

        var toggled = pipeClient.InvokeAsync(new ApiRequestEnvelope(1, "req-en", "plugin.setEnabled",
            JsonDocument.Parse("""{"pluginId":"zgstokenbar.monitor.router","enabled":true}""").RootElement.Clone()), TimeSpan.FromSeconds(5))
            .AsTask().GetAwaiter().GetResult();
        Check(toggled.Ok && toggled.Result?.Deserialize(ApiJsonContext.Default.ModuleStatus)?.Enabled == true,
            "plugin.setEnabled updates module state and increments revisions.");

        var conflict = pipeClient.InvokeAsync(new ApiRequestEnvelope(1, "req-mini-bad", "ui.mini.setCollapsed",
            JsonDocument.Parse("""{"collapsed":true,"expectedUiRevision":99}""").RootElement.Clone()), TimeSpan.FromSeconds(5))
            .AsTask().GetAwaiter().GetResult();
        Check(!conflict.Ok && conflict.Error?.Code == "state_conflict", "ui.mini.setCollapsed enforces expectedUiRevision.");

        var miniOk = pipeClient.InvokeAsync(new ApiRequestEnvelope(1, "req-mini-ok", "ui.mini.setCollapsed",
            JsonDocument.Parse("""{"collapsed":true,"expectedUiRevision":0}""").RootElement.Clone()), TimeSpan.FromSeconds(5))
            .AsTask().GetAwaiter().GetResult();
        Check(miniOk.Ok && miniOk.Result?.Deserialize(ApiJsonContext.Default.MiniMutationResult)?.UiRevision == 1,
            "ui.mini.setCollapsed succeeds with matching UiRevision.");

        var unknown = pipeClient.InvokeAsync(new ApiRequestEnvelope(1, "req-unk", "no.such.method", null), TimeSpan.FromSeconds(5))
            .AsTask().GetAwaiter().GetResult();
        Check(!unknown.Ok && unknown.Error?.Code == "unknown_method", "Unknown RPC method fails closed.");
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

    private sealed class FakeDesktopControl : IDesktopControl
    {
        private readonly AppSettings _settings = new();
        private long _uiRevision;

        public ValueTask<IReadOnlyList<ModuleStatus>> ListModulesAsync(CancellationToken cancellationToken) =>
            ValueTask.FromResult<IReadOnlyList<ModuleStatus>>(ModuleCatalog.ListFor(_settings));
        public ValueTask<ModuleStatus> SetModuleEnabledAsync(string moduleId, bool enabled, CancellationToken cancellationToken)
        {
            if (!ModuleCatalog.TryFind(moduleId, out var entry))
                throw new HostCommandException("plugin_not_found", "Module was not found.");
            _settings.SetPluginEnabled(moduleId, enabled);
            return ValueTask.FromResult(new ModuleStatus(entry.Id, entry.DisplayName, enabled, entry.DefaultEnabled, entry.Required));
        }
        public ValueTask<MiniState> GetMiniStateAsync(CancellationToken cancellationToken) =>
            ValueTask.FromResult(new MiniState(true, false, new(0, 0, 100, 40), "docked", _uiRevision, []));
        public ValueTask<MiniMutationResult> SetMiniCollapsedAsync(bool collapsed, long expectedUiRevision, CancellationToken cancellationToken)
        {
            if (expectedUiRevision != _uiRevision) throw HostCommandException.Conflict("ui", _uiRevision);
            _uiRevision++;
            return ValueTask.FromResult(new MiniMutationResult(_uiRevision, _uiRevision, collapsed, new(0, 0, 100, 40), new(0, 0, 100, 40), true, true, null, null, []));
        }
        public ValueTask<MiniMutationResult> SetMiniAreaAsync(string areaId, bool? collapsed, int? width, long expectedUiRevision, CancellationToken cancellationToken) =>
            throw new NotSupportedException();
        public ValueTask<MiniMutationResult> MoveMiniAreaAsync(string areaId, string? beforeAreaId, long expectedUiRevision, CancellationToken cancellationToken) =>
            throw new NotSupportedException();
        public ValueTask<WindowInspection> InspectWindowAsync(CancellationToken cancellationToken) =>
            ValueTask.FromResult(new WindowInspection(true, Environment.ProcessId, null, true, new(0, 0, 100, 40), true, 96));
        public ValueTask RequestRefreshAsync(bool reloadSettings, CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask OpenSettingsAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;
        public ValueTask RequestExitAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;
    }

    private sealed class AsyncDisposeGuard<T>(T value) : IDisposable where T : IAsyncDisposable
    {
        public T Value { get; } = value;
        public void Dispose() => Value.DisposeAsync().AsTask().GetAwaiter().GetResult();
    }
}
