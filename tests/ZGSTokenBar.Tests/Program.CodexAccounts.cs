using System.Drawing;
using System.Drawing.Imaging;
using System.Globalization;
using System.Net;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal partial class Program
{
    static void TestCodexParser()
    {
        const string json = """
            {
              "rate_limit_status": {
                "plan_type": "plus",
                "rate_limit": {
                  "primary_window": { "used_percent": 34, "window_minutes": 300, "reset_at": 1784116800 },
                  "secondary_window": { "remaining_percent": 72, "limit_window_seconds": 604800, "reset_at": 1784505600000 }
                }
              }
            }
            """;
        var usage = CodexUsageParser.Parse(json);
        Equal(34, usage.Windows.Single(window => window.Label == "5h").UsedPercent, "primary used percent");
        Equal(28, usage.Windows.Single(window => window.Label == "7d").UsedPercent, "secondary remaining conversion");
        Equal("plus", usage.Plan, "plan");

        var extreme = CodexUsageParser.Parse("""
            {
              "rate_limit": {
                "primary": {
                  "used_percent": 12,
                  "limit_window_seconds": 1e999,
                  "reset_after_seconds": 1e999
                }
              }
            }
            """).Windows.Single();
        Equal(TimeSpan.Zero, extreme.Duration, "non-finite duration is ignored");
        Equal<DateTimeOffset?>(null, extreme.ResetsAt, "non-finite reset offset is ignored");
    }

    static void TestCodexUtilization()
    {
        const string json = """
            {
              "rate_limit": {
                "primary": { "utilization": 0.25, "window_minutes": 300 },
                "secondary": { "used_percentage": 6.5, "window_minutes": 10080 }
              }
            }
            """;
        var usage = CodexUsageParser.Parse(json);
        Equal(25, usage.Windows.Single(window => window.Label == "5h").UsedPercent, "fractional utilization");
        Equal(6.5, usage.Windows.Single(window => window.Label == "7d").UsedPercent, "used percentage");
    }

    static void TestCodexDynamicWindows()
    {
        const string json = """
            {
              "rate_limit": {
                "primary": { "used_percent": 12, "limit_window_seconds": 18000 },
                "secondary": { "used_percent": 23, "limit_window_seconds": 2592000 }
              }
            }
            """;
        var usage = CodexUsageParser.Parse(json);
        Equal(2, usage.Windows.Count, "window count");
        Equal("5h", usage.Windows[0].Label, "five-hour label");
        Equal("30d", usage.Windows[1].Label, "thirty-day label");
        Equal(false, usage.Windows.Any(window => window.Label == "7d"), "thirty-day is not mislabeled weekly");
    }

    static void TestCodexAccountLabels()
    {
        Equal("Codex", CodexDisplayFormatting.AccountLabel(1, 0), "single account label");
        Equal("Codex · 1", CodexDisplayFormatting.AccountLabel(2, 0), "first multi-account label");
        Equal("Codex · 2", CodexDisplayFormatting.AccountLabel(2, 1), "second multi-account label");
    }

    static void TestProviderProcessActivity()
    {
        var active = ProviderProcessActivity.DetectFromProcessNames(["ChatGPT", "claude-code"]);
        Equal(true, active.Contains(ProviderKind.Codex), "ChatGPT process activates Codex");
        Equal(true, active.Contains(ProviderKind.Claude), "Claude CLI process activates Claude");

        var inactive = ProviderProcessActivity.DetectFromProcessNames(["ZGSTokenBar"]);
        Equal(false, inactive.Contains(ProviderKind.Codex), "unrelated process does not activate Codex");
        Equal(false, inactive.Contains(ProviderKind.Claude), "unrelated process does not activate Claude");
    }

    static void TestCockpitCodexInstanceActivity()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-cockpit-instances-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var managedData = Path.Combine(directory, "instances", "codex", "managed");
            Directory.CreateDirectory(managedData);
            File.WriteAllText(
                Path.Combine(directory, "codex_instances.json"),
                JsonSerializer.Serialize(new
                {
                    instances = new object[]
                    {
                        new { bindAccountId = "managed-plus", lastPid = 101, userDataDir = managedData },
                        new { bindAccountId = "stopped-account", lastPid = 303, userDataDir = (string?)null },
                    },
                    defaultSettings = new { bindAccountId = "default-plus", lastPid = 202 },
                }));

            var active = CockpitCodexInstanceActivity.ReadActiveAccountIds(
                directory,
                processId => processId is 101 or 202);
            Equal(2, active?.Count, "running managed and default instances are active");
            Equal(true, active?.Contains("managed-plus"), "managed instance account is active");
            Equal(true, active?.Contains("default-plus"), "default instance account is active");
            Equal(false, active?.Contains("stopped-account"), "stopped instance account is inactive");

            var recoveredDefault = CockpitCodexInstanceActivity.ReadActiveAccountIds(
                directory,
                processId => processId == 101,
                () =>
                [
                    new CockpitCodexInstanceActivity.ProcessEntry(101, 900, "ChatGPT"),
                    new CockpitCodexInstanceActivity.ProcessEntry(102, 101, "ChatGPT"),
                    new CockpitCodexInstanceActivity.ProcessEntry(404, 800, "ChatGPT"),
                ]);
            Equal(2, recoveredDefault?.Count, "unmatched Codex root recovers the default account");
            Equal(true, recoveredDefault?.Contains("managed-plus"), "managed binding remains active");
            Equal(true, recoveredDefault?.Contains("default-plus"), "stale default PID follows the unmatched root");

            var apiDefault = CockpitCodexInstanceActivity.SelectActiveAccountIds(
                [
                    ("managed-plus", (int?)101, false),
                    ("codex_apikey_service", (int?)202, true),
                ],
                processId => processId == 101,
                () =>
                [
                    new CockpitCodexInstanceActivity.ProcessEntry(101, 900, "ChatGPT"),
                    new CockpitCodexInstanceActivity.ProcessEntry(404, 800, "ChatGPT"),
                ]);
            Equal(1, apiDefault.Count, "API-key default is not inferred from an unmatched desktop root");
            Equal(true, apiDefault.Contains("managed-plus"), "managed account remains active when API default is present");

            var rolloutSources = CockpitCodexInstanceActivity.ReadRolloutSources(directory);
            Equal(1, rolloutSources.Count, "managed Cockpit rollout directory is discovered");
            Equal(
                CodexQuotaService.StableCardKey("cockpit:managed-plus"),
                rolloutSources[0].CardKey,
                "instance account maps to the same stable quota card key");
            Equal("managed-plus", rolloutSources[0].AccountId, "rollout source keeps its Cockpit account binding");
            Equal(Path.GetFullPath(managedData), rolloutSources[0].CodexHome, "rollout source keeps the account-scoped directory");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexMultiInstanceTokenUsage()
    {
        var root = Path.Combine(Path.GetTempPath(), $"token-multi-instance-{Guid.NewGuid():N}");
        var defaultHome = Path.Combine(root, "default");
        var cockpitHome = Path.Combine(root, "cockpit");
        var firstHome = Path.Combine(cockpitHome, "instances", "codex", "first");
        var secondHome = Path.Combine(cockpitHome, "instances", "codex", "stopped");
        var unboundHome = Path.Combine(cockpitHome, "instances", "codex", "unbound");
        var now = new DateTimeOffset(2026, 9, 6, 12, 0, 0, TimeSpan.Zero);
        foreach (var home in new[] { defaultHome, firstHome, secondHome, unboundHome })
            Directory.CreateDirectory(Path.Combine(home, "sessions"));
        try
        {
            var registry = Path.Combine(cockpitHome, "codex_instances.json");
            File.WriteAllText(registry, JsonSerializer.Serialize(new
            {
                instances = new[]
                {
                    new { bindAccountId = "same-account", lastPid = 1, userDataDir = firstHome },
                    new { bindAccountId = "same-account", lastPid = 0, userDataDir = secondHome },
                    new { bindAccountId = "", lastPid = 0, userDataDir = unboundHome },
                    new { bindAccountId = "duplicate", lastPid = 1, userDataDir = firstHome },
                    new { bindAccountId = "outside", lastPid = 1, userDataDir = defaultHome },
                    new { bindAccountId = "invalid", lastPid = 1, userDataDir = "\0" },
                },
            }));
            var discovered = CockpitCodexInstanceActivity.ReadTokenUsageHomes(cockpitHome);
            Equal(3, discovered.Count, "all distinct registered homes including same-account, stopped and unbound instances");
            Equal(false, discovered.Contains(defaultHome), "registry cannot escape managed roots");
            Equal(2, CockpitCodexInstanceActivity.ReadRolloutSources(cockpitHome).Count, "quota source grouping still follows account identity");
            void WriteSession(string home, string name, long tokens) => File.WriteAllText(
                Path.Combine(home, "sessions", name),
                TokenSessionMetaJsonLine(now.AddHours(-1)) + "\n" + TokenUsageJsonLine(now, tokens, tokens, tokens / 2) + "\n");
            WriteSession(defaultHome, "shared.jsonl", 100);
            WriteSession(firstHome, "shared.jsonl", 100);
            WriteSession(firstHome, "first-only.jsonl", 200);
            WriteSession(secondHome, "stopped-only.jsonl", 300);
            WriteSession(unboundHome, "unbound-only.jsonl", 400);
            var reader = new CodexTokenUsageReader();
            var single = reader.Refresh(defaultHome, now);
            Equal(100L, single.Summary?.LocalTokens, "single-root overload remains isolated");
            var homes = new[] { defaultHome }.Concat(discovered).ToArray();
            var all = reader.Refresh(homes, now);
            Equal(1_000L, all.Summary?.LocalTokens, "unique sessions from every instance contribute once");
            Equal(4, all.Summary?.SessionCount, "shared rollout is deduplicated across roots");
            Equal(1_000L, reader.Refresh(homes.Reverse().ToArray(), now).Summary?.LocalTokens, "root order and repeated refresh cannot inflate total");
            Equal(1_000L, new CodexTokenUsageReader(all.Index).Refresh(defaultHome, now).Summary?.LocalTokens, "restart and temporarily missing roots preserve previously indexed history");

            var incrementalHome = Path.Combine(root, "incremental");
            Directory.CreateDirectory(Path.Combine(incrementalHome, "sessions"));
            var incrementalPath = Path.Combine(incrementalHome, "sessions", "ledger.jsonl");
            WriteSession(incrementalHome, "ledger.jsonl", 100);
            var ledgerReader = new CodexTokenUsageReader();
            ledgerReader.Refresh(incrementalHome, now);
            var originalContent = File.ReadAllText(incrementalPath);
            File.AppendAllText(incrementalPath, TokenUsageJsonLine(now, 150, 150, 75) + "\n"
                + TokenUsageJsonLine(now, 20, 20, 10) + "\n" + TokenUsageJsonLine(now, 50, 50, 25) + "\n");
            var ledger = ledgerReader.Refresh(incrementalHome, now);
            Equal(200L, ledger.Summary?.LocalTokens, "incremental ledger reads all counter epochs, not just the final tail");
            Equal(200L, ledger.Summary?.TodayTokens, "today includes all appended counter epochs");
            File.WriteAllText(incrementalPath, originalContent);
            Equal(200L, new CodexTokenUsageReader(ledger.Index).Refresh(incrementalHome, now).Summary?.LocalTokens,
                "restoring an older shorter copy cannot erase accounted usage");
            File.Delete(incrementalPath);
            Equal(200L, new CodexTokenUsageReader(ledger.Index).Refresh(incrementalHome, now).Summary?.LocalTokens,
                "archiving a source does not remove its ledger contribution");
            var seeded = ledger.Index.WithHistoricalBaseline(10_000, now);
            var seededReader = new CodexTokenUsageReader(seeded);
            Equal(10_000L, seededReader.Snapshot(now)?.LocalTokens, "historical baseline replaces, rather than adds to, existing totals");
            WriteSession(incrementalHome, "old-import.jsonl", 500);
            var oldImported = seededReader.Refresh(incrementalHome, now.AddMinutes(1));
            Equal(10_000L, oldImported.Summary?.LocalTokens, "newly discovered old archive cannot inflate the fixed baseline");
            var oldPath = Path.Combine(incrementalHome, "sessions", "old-import.jsonl");
            File.AppendAllText(oldPath, TokenUsageJsonLine(now.AddMinutes(2), 550, 550, 275) + "\n");
            File.WriteAllText(Path.Combine(incrementalHome, "sessions", "new-session.jsonl"),
                TokenSessionMetaJsonLine(now.AddMinutes(1)) + "\n" + TokenUsageJsonLine(now.AddMinutes(2), 70, 70, 35) + "\n");
            var seededAdvanced = new CodexTokenUsageReader(oldImported.Index).Refresh(incrementalHome, now.AddMinutes(3));
            Equal(10_120L, seededAdvanced.Summary?.LocalTokens, "post-cutover increments from old and new sessions are added once");
            var baselineStore = new AppSettingsStore(Path.Combine(root, "baseline-store"));
            baselineStore.SaveCodexTokenUsageIndex(seededAdvanced.Index);
            var resumedBaseline = new CodexTokenUsageReader(baselineStore.LoadCodexTokenUsageIndex());
            Equal(10_120L, resumedBaseline.Refresh(incrementalHome, now.AddMinutes(3)).Summary?.LocalTokens, "restart preserves baseline, watermarks and increment without double counting");
            var rejectedReseed = false;
            try { seeded.WithHistoricalBaseline(20_000, now); }
            catch (InvalidOperationException) { rejectedReseed = true; }
            Equal(true, rejectedReseed, "accidental reseeding is rejected");

            const string parentId = "11111111-1111-1111-1111-111111111111";
            const string childId = "22222222-2222-2222-2222-222222222222";
            var forkedAt = now.AddMinutes(-30);
            File.WriteAllText(Path.Combine(defaultHome, "sessions", $"rollout-{parentId}.jsonl"),
                TokenSessionMetaJsonLine(now.AddHours(-1)) + "\n" + TokenUsageJsonLine(forkedAt.AddMinutes(-1), 1_000, 800, 600) + "\n");
            File.WriteAllText(Path.Combine(secondHome, "sessions", $"rollout-{childId}.jsonl"),
                TokenForkSessionMetaJsonLine(forkedAt, childId, parentId) + "\n" + TokenUsageJsonLine(now, 1_200, 960, 720) + "\n");
            var withFork = reader.Refresh(homes, now);
            Equal(2_200L, withFork.Summary?.LocalTokens, "cross-instance fork excludes inherited parent tokens");
            Equal(2_200L, withFork.Summary?.TodayTokens, "today uses the same de-duplicated multi-instance scope");
            File.WriteAllText(registry, "{broken");
            Equal(0, CockpitCodexInstanceActivity.ReadTokenUsageHomes(cockpitHome).Count, "invalid registry fails closed without filesystem fallback");
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }

    static void TestCockpitCodexAccountDirectory()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-cockpit-directory-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                """
                {
                  "current_account_id": "account-current",
                  "accounts": [
                    {"id":"account-old","email":"old@example.test","plan_type":"plus","last_used":"2026-07-03T00:00:00Z"},
                    {"id":"account-current","email":"current@example.test","plan_type":"ChatGPT Pro","last_used":"2026-07-02T00:00:00Z"},
                    {"id":"account-free","email":"free@example.test","plan_type":"free","last_used":"2026-07-01T00:00:00Z"},
                    {"id":"account-key","email":"key@example.test","plan_type":"api_key","last_used":"2026-07-04T00:00:00Z"},
                    {"id":"account-key-second","email":"key-second@example.test","plan_type":"API_KEY","last_used":"2026-07-03T00:00:00Z"}
                  ]
                }
                """);

            var accounts = CockpitCodexAccountDirectory.Read(directory);
            Equal(3, accounts.Count, "inactive API key accounts are hidden from the directory");
            Equal("account-current", accounts[0].AccountId, "current account is listed first");
            Equal(true, accounts[0].Active, "current account is marked active");
            Equal("pro", CodexAccountFormatting.PlanLabel(accounts[0].Plan), "ChatGPT Pro plan label is normalized");
            Equal("plus", accounts[1].Plan, "non-Pro account remains visible");
            Equal("f***e@example.test", CodexAccountFormatting.MaskEmail(accounts[2].Email), "email is masked");
            Equal("plus", CodexAccountFormatting.PlanLabel("CHATGPT-PLUS"), "ChatGPT Plus separators are normalized");
            Equal("free", CodexAccountFormatting.PlanLabel("chatgpt_free"), "ChatGPT Free separators are normalized");
            Equal("future-plan", CodexAccountFormatting.PlanLabel("future-plan"), "unknown plans remain explicit");
            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                File.ReadAllText(Path.Combine(directory, "codex_accounts.json"))
                    .Replace("account-current", "account-key", StringComparison.Ordinal));
            var activeApiAccounts = CockpitCodexAccountDirectory.Read(directory);
            var activeApi = activeApiAccounts.Single(account => account.AccountId == "cockpit:api-services");
            Equal(1, activeApi.AccountCount, "only the active API service is counted");
            Equal(true, activeApi.Active, "active API service directory row is marked active");
            Equal("API key", CodexAccountFormatting.PlanLabel("API_KEY"), "API key plan label");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexActiveAuthRegistryReconciliation()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-codex-active-{Guid.NewGuid():N}");
        var accountsDirectory = Path.Combine(directory, "accounts");
        Directory.CreateDirectory(accountsDirectory);
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousRefresh = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        try
        {
            const string currentEmail = "current@example.test";
            var accessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = DateTimeOffset.UtcNow.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = currentEmail,
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-current",
                },
            });
            File.WriteAllText(
                Path.Combine(directory, "auth.json"),
                JsonSerializer.Serialize(new { tokens = new { access_token = accessToken } }));

            const string matchingEmailKey = "current::old-workspace";
            const string staleActiveKey = "stale::active";
            File.WriteAllText(
                Path.Combine(accountsDirectory, "registry.json"),
                JsonSerializer.Serialize(new
                {
                    active_account_key = staleActiveKey,
                    accounts = new[]
                    {
                        new
                        {
                            account_key = matchingEmailKey,
                            email = currentEmail,
                            plan = "plus",
                            chatgpt_account_id = "acct-old-workspace",
                        },
                        new
                        {
                            account_key = staleActiveKey,
                            email = "stale@example.test",
                            plan = "plus",
                            chatgpt_account_id = "acct-stale",
                        },
                    },
                }));
            File.WriteAllText(
                Path.Combine(accountsDirectory, $"{Base64Url(staleActiveKey)}.auth.json"),
                """{"tokens":{"access_token":"stale-token","account_id":"acct-stale"}}""");

            Environment.SetEnvironmentVariable("CODEX_HOME", directory);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");
            using var handler = new CodexUsageHandler(accessToken, 12);
            using var client = new HttpClient(handler);
            var service = new CodexQuotaService(client, Path.Combine(directory, "no-cockpit"));
            var result = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();

            Equal(true, result.Health.Connected, "current root auth remains connected");
            Equal(ProviderHealthCode.Current, result.Health.Code, "current root auth health");
            Equal(1, result.Cards.Count, "stale registry account stays hidden");
            Equal(true, result.Cards[0].Active, "root auth overrides stale registry active key");
            Equal("plus", result.Cards[0].Badge, "registry plan is retained for the active account");
            Equal(12d, result.Cards[0].Windows.Single().UsedPercent, "root auth supplies live quota");
            Equal(1, handler.ExpectedCalls, "matching-email registry entry uses root auth");
        }
        finally
        {
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousRefresh);
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexProfileLifetimeCounter()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-codex-profile-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousRefresh = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        try
        {
            const string accountId = "acct-profile";
            const long lifetimeTokens = 123_456;
            var accessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = DateTimeOffset.UtcNow.AddHours(1).ToUnixTimeSeconds(),
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = accountId,
                },
            });
            File.WriteAllText(
                Path.Combine(directory, "auth.json"),
                JsonSerializer.Serialize(new { tokens = new { access_token = accessToken } }));
            Environment.SetEnvironmentVariable("CODEX_HOME", directory);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");

            using var handler = new CodexProfileUsageHandler(lifetimeTokens);
            using var client = new HttpClient(handler);
            var service = new CodexQuotaService(client, Path.Combine(directory, "no-cockpit"));
            var today = DateOnly.FromDateTime(DateTime.UtcNow);
            var dailyBuckets = new List<(DateOnly Date, long Tokens)>();
            for (var index = 0; index < 28; index++)
            {
                if (index != 5)
                {
                    dailyBuckets.Add((
                        today.AddDays(-27 + index),
                        100_000_000L + index + 1));
                }
            }
            dailyBuckets.Add((today.AddDays(-35), 999_999_999L));
            dailyBuckets.Add((today.AddDays(1), 888_888_888L));
            dailyBuckets.Add((today.AddDays(2), 777_777_777L));
            handler.ProfileBody = ProfileBodyWithDailyUsage(lifetimeTokens, dailyBuckets);
            var result = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();

            Equal(true, result.Health.Connected, "profile counter keeps quota connected");
            Equal(1, result.CodexQuotaTokenCounters.Count, "successful profile emits one counter");
            var counter = result.CodexQuotaTokenCounters.Single();
            Equal(result.Cards.Single().Key, counter.CardKey, "counter uses the visible stable card key");
            Equal(lifetimeTokens, counter.LifetimeTokens, "profile lifetime token parses as Int64");
            Equal(
                675_000_100L,
                counter.RecentWeeklyAverageTokens,
                "sparse stats daily buckets use UTC today, missing days as zero, and ignore older/future days");
            var serializedCounter = JsonSerializer.Serialize(counter);
            Equal(
                false,
                serializedCounter.Contains(nameof(CodexQuotaTokenCounter.RecentWeeklyAverageTokens), StringComparison.Ordinal),
                "recent weekly average is not serialized into the counter JSON");
            Equal(
                "/backend-api/wham/usage,/backend-api/wham/profiles/me",
                string.Join(',', handler.Requests.Select(request => request.Path)),
                "profile request uses the same backend base URL");
            Equal(true, handler.Requests.All(request => request.Method == HttpMethod.Get), "quota and profile are GET requests");
            Equal(true, handler.Requests.All(request => request.Authorization == accessToken), "quota and profile reuse OAuth");
            Equal(true, handler.Requests.All(request => request.AccountId == accountId), "quota and profile reuse account header");
            Equal(true, handler.Requests.All(request => request.NoCache), "quota and profile bypass HTTP caches");
            Equal(true, handler.Requests.All(request => request.UserAgent == "codex-cli"), "quota and profile reuse user agent");

            var merged = QuotaCoordinator.MergeResults([result], null, DateTimeOffset.UtcNow);
            Equal(counter, merged.CodexQuotaTokenCounters.Single(), "coordinator propagates profile counter");
            var observations = QuotaApplicationContext.CodexQuotaTokenObservations(
                merged,
                DateTimeOffset.UtcNow);
            Equal(1, observations.Count, "fresh profile counter pairs with the live quota window");
            Equal(CodexQuotaTokenTracker.ProfileLifetimeSourceKey, observations[0].SourceKey, "profile observation uses the anonymous source key");
            Equal(lifetimeTokens, observations[0].TotalTokens, "profile observation retains only the cumulative token counter");

            void AssertRecentDailyUsageRejected(string profileBody, string reason)
            {
                handler.ProfileBody = profileBody;
                var rejected = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
                Equal(true, rejected.Health.Connected, $"{reason} does not fail quota");
                Equal(1, rejected.CodexQuotaTokenCounters.Count, $"{reason} preserves the lifetime counter");
                Equal(lifetimeTokens, rejected.CodexQuotaTokenCounters.Single().LifetimeTokens, $"{reason} preserves lifetime tokens");
                Equal(null, rejected.CodexQuotaTokenCounters.Single().RecentWeeklyAverageTokens, $"{reason} hides only recent usage");
            }

            string ProfileBodyWithRawBuckets(params object[] buckets) =>
                JsonSerializer.Serialize(new
                {
                    stats = new
                    {
                        lifetime_tokens = lifetimeTokens,
                        daily_usage_buckets = buckets,
                    },
                });

            AssertRecentDailyUsageRejected(
                ProfileBodyWithDailyUsage(lifetimeTokens, [(today, 1), (today, 2)]),
                "duplicate daily date");
            AssertRecentDailyUsageRejected(
                ProfileBodyWithRawBuckets(new { start_date = "2026-02-30", tokens = 1 }),
                "invalid daily date");
            AssertRecentDailyUsageRejected(
                ProfileBodyWithRawBuckets(new { start_date = today.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture), tokens = -1 }),
                "negative daily token");
            AssertRecentDailyUsageRejected(
                ProfileBodyWithRawBuckets(new { start_date = today.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture), tokens = 1.5 }),
                "non-integer daily token");
            AssertRecentDailyUsageRejected(
                ProfileBodyWithDailyUsage(
                    lifetimeTokens,
                    [(today, long.MaxValue), (today.AddDays(-1), long.MaxValue)]),
                "daily token sum overflow");

            handler.ProfileStatus = HttpStatusCode.BadGateway;
            var profileFailure = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(true, profileFailure.Health.Connected, "profile HTTP failure does not fail quota");
            Equal(0, profileFailure.CodexQuotaTokenCounters.Count, "profile HTTP failure omits counter");
            var mergedFailure = QuotaCoordinator.MergeResults(
                [profileFailure],
                merged,
                DateTimeOffset.UtcNow);
            Equal(0, mergedFailure.CodexQuotaTokenCounters.Count, "profile failure never reuses a previous counter");
            Equal(
                0,
                QuotaApplicationContext.CodexQuotaTokenObservations(mergedFailure, DateTimeOffset.UtcNow).Count,
                "profile failure produces no capacity observation");

            handler.ProfileStatus = HttpStatusCode.OK;
            handler.ProfileBody = "{\"stats\":{\"lifetime_tokens\":-1}}";
            var invalidProfile = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(true, invalidProfile.Health.Connected, "invalid profile schema does not fail quota");
            Equal(0, invalidProfile.CodexQuotaTokenCounters.Count, "negative lifetime token is rejected");
        }
        finally
        {
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousRefresh);
            Directory.Delete(directory, true);
        }
    }

    static void TestCockpitProCodexAccountMerge()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-cockpit-codex-{Guid.NewGuid():N}");
        var codexHome = Path.Combine(directory, "codex-home");
        var accountDirectory = Path.Combine(directory, "codex_accounts");
        Directory.CreateDirectory(codexHome);
        Directory.CreateDirectory(accountDirectory);
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousRefresh = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        var key = RandomNumberGenerator.GetBytes(32);
        try
        {
            const string currentId = "current-pro";
            const string secondProId = "second-pro";
            const string validPlusId = "valid-plus";
            const string inactiveProId = "inactive-pro";
            const string secondProEmail = "plus@example.test";
            var now = DateTimeOffset.UtcNow;
            var activeUntil = now.AddDays(30);
            var expiredAt = now.AddHours(-1);
            var currentAccessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = "current@example.test",
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-current-pro",
                },
            });
            var staleNativeCurrentAccessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = "current@example.test",
                ["jti"] = "native-current-stale-plan",
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-current-pro",
                },
            });
            var accessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = secondProEmail,
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-second-pro",
                },
            });
            var plusAccessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = "plus@example.test",
                ["jti"] = "cockpit-plus",
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-valid-plus",
                },
            });
            var nativePlusAccessToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = "plus@example.test",
                ["jti"] = "native-plus",
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-valid-plus",
                },
            });
            var staleSnapshotAt = now.AddHours(-2);
            File.WriteAllText(
                Path.Combine(directory, "secure-account-storage.key"),
                Convert.ToBase64String(key));
            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                JsonSerializer.Serialize(new
                {
                    current_account_id = currentId,
                    accounts = new[]
                    {
                        new { id = currentId, plan_type = "ChatGPT-Pro", subscription_active_until = activeUntil },
                        new { id = secondProId, plan_type = "pro", subscription_active_until = activeUntil },
                        new { id = validPlusId, plan_type = "PLUS", subscription_active_until = activeUntil },
                        new { id = "free-account", plan_type = "free", subscription_active_until = activeUntil },
                        new { id = "api-account", plan_type = "api_key", subscription_active_until = activeUntil },
                        new { id = "unknown-account", plan_type = "unknown", subscription_active_until = activeUntil },
                        new { id = inactiveProId, plan_type = "pro", subscription_active_until = expiredAt },
                    },
                }));
            WriteCockpitCodexAccount(
                Path.Combine(accountDirectory, "current.json"),
                key,
                currentId,
                "current@example.test",
                "chatgpt_pro",
                0,
                staleSnapshotAt,
                currentAccessToken,
                resetCreditsAvailable: 3,
                applicableResetCredits: 1,
                resetCredits:
                [
                    new { id = "credit-one", status = "available", reset_type = "full", expires_at = now.AddHours(2).ToUnixTimeSeconds() },
                    new { id = "credit-two", status = "available", reset_type = "full", expires_at = now.AddHours(2).ToUnixTimeSeconds() },
                    new { id = "credit-three", status = "available", reset_type = "full", expires_at = now.AddHours(8).ToUnixTimeSeconds() },
                ]);
            WriteCockpitCodexAccount(
                Path.Combine(accountDirectory, "second.json"),
                key,
                secondProId,
                secondProEmail,
                "pro",
                94,
                staleSnapshotAt,
                accessToken,
                resetCreditsAvailable: 2);
            WriteCockpitCodexAccount(
                Path.Combine(accountDirectory, "plus.json"),
                key,
                validPlusId,
                "plus@example.test",
                "PLUS",
                50,
                staleSnapshotAt,
                plusAccessToken,
                subscriptionActiveUntil: activeUntil);
            WriteCockpitApiService(
                Path.Combine(accountDirectory, "api.json"),
                key,
                "api-account",
                "Test API provider");

            var selected = CockpitCodexQuotaReader.Read(directory, now);
            Equal(4, selected.Count, "valid Cockpit subscription and API accounts are selected");
            Equal(1, selected.Count(account => account.Active), "Cockpit current account remains primary");
            Equal(2, selected.Count(account => account.Plan == "pro"), "both valid Pro accounts are selected");
            Equal(1, selected.Count(account => account.Plan == "plus"), "valid Plus account is selected case-insensitively");
            Equal(1, selected.Count(account => account.IsApiService), "API service account is selected without OAuth");
            Equal(1, selected.Single(account => account.Key == $"cockpit:{currentId}").ApplicableResetCredits,
                "cached usage retains the distinction between total and applicable credits");
            Equal(
                true,
                selected.Where(account => !account.IsApiService)
                    .All(account => !string.IsNullOrWhiteSpace(account.AccessToken)),
                "Cockpit OAuth access tokens remain available only in memory");
            File.WriteAllText(
                Path.Combine(codexHome, "auth.json"),
                JsonSerializer.Serialize(new { tokens = new { access_token = nativePlusAccessToken } }));
            Environment.SetEnvironmentVariable("CODEX_HOME", codexHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");
            using var handler = new CodexUsageMapHandler(new Dictionary<string, double>
            {
                [accessToken] = 6,
                [currentAccessToken] = 11,
                [plusAccessToken] = 99,
                [nativePlusAccessToken] = 17,
                [staleNativeCurrentAccessToken] = 23,
            }, new Dictionary<string, string>
            {
                [accessToken] = "pro",
                [currentAccessToken] = "ChatGPT Pro",
                [plusAccessToken] = "plus",
                [nativePlusAccessToken] = "plus",
                [staleNativeCurrentAccessToken] = "plus",
            }, new Dictionary<string, (int Total, int Applicable)>
            {
                [currentAccessToken] = (3, 0),
                [accessToken] = (0, 0),
            }, new Dictionary<string, string>
            {
                [currentAccessToken] = JsonSerializer.Serialize(new
                {
                    available_count = 3,
                    credits = new[]
                    {
                        new { id = "live-one", status = "available", reset_type = "codex_rate_limits", expires_at = now.AddHours(12).ToString("O") },
                        new { id = "live-two", status = "available", reset_type = "codex_rate_limits", expires_at = now.AddHours(12).ToString("O") },
                        new { id = "live-three", status = "available", reset_type = "codex_rate_limits", expires_at = now.AddHours(30).ToString("O") },
                    },
                }),
            });
            using var client = new HttpClient(handler);
            var service = new CodexQuotaService(client, directory);
            var result = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();

            Equal(true, result.Health.Connected, "Cockpit accounts merge with live Codex");
            Equal(ProviderHealthCode.Current, result.Health.Code, "live duplicate keeps current health");
            Equal(3, result.Cards.Count, "two bound accounts and the valid signed-in idle account remain available");
            Equal(2, result.Cards.Count(card => card.Active), "keeping the idle account does not promote its binding");
            Equal("Codex · 1", result.Cards[0].Label, "current native account uses ordinal label");
            Equal("Codex · 2", result.Cards[1].Label, "current Cockpit account uses ordinal label");
            Equal(0, result.Cards.Count(card => card.IsService), "inactive API service cards are hidden");
            Equal(1, result.Cards.Count(card => card.Badge == "pro" && card.Active), "the bound Cockpit account retains Pro badge");
            Equal(2, result.Cards.Count(card => card.Badge == "pro"), "the valid idle Pro account is retained separately");
            Equal(1, result.Cards.Count(card => card.Badge == "plus"), "current native account retains Plus badge");
            Equal(3, result.CodexAccounts.Count, "all valid Cockpit accounts expose quota summaries");
            Equal("2,1", string.Join(',', result.CodexAccounts.Single(account => account.AccountId == currentId)
                .ResetCreditBatches.Select(batch => batch.Count)),
                "encrypted Cockpit reset-credit batches reach the normal account snapshot");
            Equal(0, result.CodexAccounts.Single(account => account.AccountId == currentId).ApplicableResetCredits,
                "live ineligibility replaces the older cached applicable balance");
            Equal(0, result.CodexAccounts.Single(account => account.AccountId == secondProId).ResetCreditsAvailable,
                "a live zero balance replaces cached credit inventory");
            var liveCredits = result.CodexAccounts.Single(account => account.AccountId == currentId);
            Equal(now.AddHours(12), liveCredits.NextResetCreditExpiry, "live credit detail supersedes cached expiry");
            Equal(true, liveCredits.ResetCreditBatches.All(batch => batch.CoversMainQuota),
                "the upstream codex_rate_limits scope is recognized as a full reset");
            Equal(1, handler.CreditCalls, "only a positive live balance requests read-only credit details");
            Equal(true, handler.CreditHasAccountHeader, "credit queries retain the same account-bound authentication");
            Equal(
                "6,11,17",
                string.Join(",", result.CodexAccounts
                    .SelectMany(account => account.Windows)
                    .Select(window => window.UsedPercent)
                    .Order()),
                "all valid Cockpit account quotas refresh live");
            Equal(
                "11,17",
                string.Join(',', result.Cards.Where(card => card.Active)
                    .SelectMany(card => card.Windows)
                    .Select(window => window.UsedPercent)
                    .Where(value => value is not null)
                    .Order()),
                "current native and Cockpit accounts refresh live");
            Equal(3, handler.ExpectedCalls, "native and all distinct Cockpit accounts are fetched once each");
            Equal(3, handler.ProfileCalls, "each distinct account receives at most one profile request");
            Equal(
                true,
                handler.RequestedTokens.ContainsKey(accessToken),
                "same email with a different account id remains a distinct account");

            foreach (var detail in new string?[] { null, "{invalid", new string('x', 33 * 1024), "{\"available_count\":0,\"credits\":[]}" })
            {
                using var fallbackHandler = new CodexUsageMapHandler(
                    new Dictionary<string, double> { [currentAccessToken] = 11, [accessToken] = 6, [nativePlusAccessToken] = 17 },
                    creditsByToken: new Dictionary<string, (int, int)> { [currentAccessToken] = (3, 0) },
                    creditDetailsByToken: detail is null ? null : new Dictionary<string, string> { [currentAccessToken] = detail });
                using var fallbackClient = new HttpClient(fallbackHandler);
                var fallback = new CodexQuotaService(fallbackClient, directory).FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
                var fallbackQuota = fallback.CodexAccounts.Single(account => account.AccountId == currentId);
                Equal(11d, fallbackQuota.Windows.Single().UsedPercent, "unavailable or malformed credit detail cannot discard valid usage");
                Equal(detail?.Contains("available_count") == true ? 0 : 3, fallbackQuota.ResetCreditsAvailable,
                    "an authoritative empty credit list clears inventory; failed details retain the known balance");
                if (fallbackQuota.ResetCreditsAvailable == 0)
                    Equal(true, fallbackQuota.ResetCreditBatches.Count == 0 && fallbackQuota.NextResetCreditExpiry is null,
                        "an authoritative empty credit list clears cached card expiries");
            }

            var nativeAccountDirectory = Path.Combine(codexHome, "accounts");
            Directory.CreateDirectory(nativeAccountDirectory);
            const string nativeCurrentKey = "current::stale-plan";
            File.WriteAllText(
                Path.Combine(codexHome, "auth.json"),
                JsonSerializer.Serialize(new
                {
                    tokens = new
                    {
                        access_token = staleNativeCurrentAccessToken,
                        refresh_token = "native-refresh-token",
                    },
                }));
            File.WriteAllText(
                Path.Combine(nativeAccountDirectory, "registry.json"),
                JsonSerializer.Serialize(new
                {
                    active_account_key = nativeCurrentKey,
                    accounts = new[]
                    {
                        new
                        {
                            account_key = nativeCurrentKey,
                            email = "current@example.test",
                            plan = "plus",
                            chatgpt_account_id = "acct-current-pro",
                        },
                    },
                }));

            var staleNativePlan = service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            var boundPlanCards = staleNativePlan.Cards.Where(card => card.Active).ToArray();
            Equal(1, boundPlanCards.Length, "duplicate active account still produces one bound card");
            Equal(3, staleNativePlan.Cards.Count, "other signed-in idle accounts remain reachable");
            Equal(
                CodexQuotaService.StableCardKey(nativeCurrentKey),
                boundPlanCards.Single().Key,
                "plan correction retains the native stable card key");
            Equal(
                23d,
                boundPlanCards.Single().Windows.Single().UsedPercent,
                "plan correction retains the native access token");
            Equal(
                "pro",
                boundPlanCards.Single().Badge,
                "active Cockpit Pro plan overrides a stale native Plus registry value");

            var boundPlusHome = Path.Combine(directory, "bound-plus");
            var boundSecondHome = Path.Combine(directory, "bound-second");
            Directory.CreateDirectory(boundPlusHome); Directory.CreateDirectory(boundSecondHome);
            File.WriteAllText(Path.Combine(boundPlusHome, "auth.json"), JsonSerializer.Serialize(new
                { tokens = new { access_token = nativePlusAccessToken, account_id = "acct-valid-plus" } }));
            File.WriteAllText(Path.Combine(boundSecondHome, "auth.json"), JsonSerializer.Serialize(new
                { tokens = new { access_token = accessToken, account_id = "acct-" + secondProId } }));
            var interactivePath = Path.Combine(directory, "interactive-bindings.json");
            File.WriteAllText(interactivePath, JsonSerializer.Serialize(new { instances = new[] {
                new { codexHome = boundPlusHome }, new { codexHome = boundSecondHome } } }));
            var boundOnly = new CodexQuotaService(client, directory, interactivePath).FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(3, boundOnly.Cards.Count, "the valid launcher account remains reachable when not bound to an interactive instance");
            Equal(2, boundOnly.Cards.Count(card => card.Active), "only currently registered interactive accounts are in use");
            Equal(false, boundOnly.Cards.Single(card => card.Key == CodexQuotaService.StableCardKey("cockpit:" + currentId)).Active,
                "a launcher's historical current selection cannot promote an unbound idle account");
        }
        finally
        {
            CryptographicOperations.ZeroMemory(key);
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousRefresh);
            Directory.Delete(directory, true);
        }
    }

    static void TestFailedActiveCodexAccountRemainsVisible()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-active-codex-failure-{Guid.NewGuid():N}");
        var codexHome = Path.Combine(directory, "codex-home");
        var cockpitAccountDirectory = Path.Combine(directory, "codex_accounts");
        var nativeAccountDirectory = Path.Combine(codexHome, "accounts");
        Directory.CreateDirectory(cockpitAccountDirectory);
        Directory.CreateDirectory(nativeAccountDirectory);
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousRefresh = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        var key = RandomNumberGenerator.GetBytes(32);
        try
        {
            const string currentId = "current-pro";
            const string currentEmail = "current@example.test";
            const string failedEmail = "failed@example.test";
            var now = DateTimeOffset.UtcNow;
            var activeUntil = now.AddDays(30);
            var currentToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = currentEmail,
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-current-pro",
                },
            });
            var failedToken = TestJwt(new Dictionary<string, object?>
            {
                ["exp"] = now.AddHours(1).ToUnixTimeSeconds(),
                ["email"] = failedEmail,
                ["https://api.openai.com/auth"] = new Dictionary<string, object?>
                {
                    ["chatgpt_account_id"] = "acct-failed-pro",
                },
            });

            File.WriteAllText(
                Path.Combine(directory, "secure-account-storage.key"),
                Convert.ToBase64String(key));
            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                JsonSerializer.Serialize(new
                {
                    current_account_id = currentId,
                    accounts = new[]
                    {
                        new { id = currentId, plan_type = "ChatGPT Pro", subscription_active_until = activeUntil },
                    },
                }));
            WriteCockpitCodexAccount(
                Path.Combine(cockpitAccountDirectory, "current.json"),
                key,
                currentId,
                currentEmail,
                "CHATGPT_PRO",
                82,
                now.AddMinutes(-2),
                currentToken);

            File.WriteAllText(
                Path.Combine(codexHome, "auth.json"),
                JsonSerializer.Serialize(new { tokens = new { access_token = failedToken } }));
            File.WriteAllText(
                Path.Combine(nativeAccountDirectory, "registry.json"),
                JsonSerializer.Serialize(new
                {
                    active_account_key = "failed-pro",
                    accounts = new[]
                    {
                        new
                        {
                            account_key = "failed-pro",
                            email = failedEmail,
                            plan = "pro",
                            chatgpt_account_id = "acct-failed-pro",
                        },
                    },
                }));

            Environment.SetEnvironmentVariable("CODEX_HOME", codexHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");
            using var handler = new CodexUsageMapHandler(
                new Dictionary<string, double> { [currentToken] = 18 },
                new Dictionary<string, string> { [currentToken] = "chatgpt-pro" });
            using var client = new HttpClient(handler);
            var result = new CodexQuotaService(client, directory)
                .FetchAsync(CancellationToken.None)
                .GetAwaiter()
                .GetResult();

            Equal(true, result.Health.Connected, "one successful Pro keeps provider health connected");
            Equal(ProviderHealthCode.Current, result.Health.Code, "one successful Pro keeps provider health current");
            Equal(2, result.Cards.Count, "both active Pro accounts remain visible when one quota request fails");
            Equal(true, result.Cards.All(card => card.Badge == "pro"), "failed active account retains its Pro plan");
            Equal(1, result.Cards.Count(card => card.Windows.Any(window => window.UsedPercent is not null)), "successful Pro keeps its quota value");
            Equal(1, result.Cards.Count(card => card.Windows.All(window => window.UsedPercent is null)), "failed Pro uses an explicit placeholder");
            Equal(2, handler.Calls, "both active Pro accounts are requested once");

            var merged = QuotaCoordinator.MergeResults([result], null, now);
            Equal(2, merged.Cards.Count, "snapshot merge retains the failed active Pro beside the live Pro");
            Equal(true, merged.Cards.All(card => !card.IsService && card.Badge == "pro"), "both Pro rows remain ordinary accounts");
        }
        finally
        {
            CryptographicOperations.ZeroMemory(key);
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousRefresh);
            Directory.Delete(directory, true);
        }
    }

    static void TestCockpitApiServiceCard()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-cockpit-api-{Guid.NewGuid():N}");
        var codexHome = Path.Combine(directory, "codex-home");
        var accountDirectory = Path.Combine(directory, "codex_accounts");
        Directory.CreateDirectory(codexHome);
        Directory.CreateDirectory(accountDirectory);
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousRefresh = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        var key = RandomNumberGenerator.GetBytes(32);
        try
        {
            File.WriteAllText(
                Path.Combine(directory, "secure-account-storage.key"),
                Convert.ToBase64String(key));
            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                """
                {
                  "current_account_id":"api-service",
                  "accounts": [
                    {"id":"api-service","plan_type":"API_KEY"},
                    {"id":"api-service-two","plan_type":"api_key"}
                  ]
                }
                """);
            WriteCockpitApiService(
                Path.Combine(accountDirectory, "api.json"),
                key,
                "api-service",
                "Test API provider");
            WriteCockpitApiService(
                Path.Combine(accountDirectory, "api-two.json"),
                key,
                "api-service-two",
                "Another API provider");

            Environment.SetEnvironmentVariable("CODEX_HOME", codexHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");
            using var handler = new CodexUsageMapHandler(new Dictionary<string, double>());
            using var client = new HttpClient(handler);
            var result = new CodexQuotaService(client, directory)
                .FetchAsync(CancellationToken.None)
                .GetAwaiter()
                .GetResult();

            var card = result.Cards.Single();
            Equal(1, result.Cards.Count, "API-only Cockpit configuration returns one aggregate card");
            Equal(true, card.IsService, "API-only card is informational");
            Equal("API · 1", card.Label, "API-only card shows the active service total");
            Equal("Test API provider", card.ServiceDisplayName, "API-only card retains the Cockpit provider name");
            Equal("Test API provider", card.DisplayLabel, "API-only card prefers the Cockpit provider name on surfaces");
            Equal("API key", card.Badge, "API-only card retains its plan badge");
            Equal(1, card.ServiceCount, "API-only card counts active services only");
            Equal<double?>(null, card.Windows.Single().UsedPercent, "API service has no fake percentage");
            Equal<DateTimeOffset?>(null, card.Windows.Single().ResetsAt, "API service has no fake reset");
            Equal(false, result.Health.Connected, "API-only configuration is not quota-connected");
            Equal(ProviderHealthCode.Unavailable, result.Health.Code, "API-only health remains unavailable for quota");
            Equal(0, result.CodexAccounts.Count, "API service does not enter quota summaries");
            Equal(0, handler.Calls, "API-only configuration performs no provider request");
            Equal("API 服务已配置", NativeText.For("zh-CN").ApiServiceConfigured, "Chinese service status is explicit");
            Equal("API service configured", NativeText.For("en").ApiServiceConfigured, "English service status is explicit");

            using var mini = new BarForm(
                new AppSettings
                {
                    Locale = "zh-CN",
                    EnableAnimations = false,
                },
                new QuotaSnapshot([card], [result.Health], DateTimeOffset.UtcNow),
                renderOnly: true,
                renderDpi: 96,
                activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
            mini.CreateControl();
            using var miniBitmap = new Bitmap(
                mini.ClientSize.Width,
                mini.ClientSize.Height,
                PixelFormat.Format32bppPArgb);
            mini.DrawToBitmap(miniBitmap, new Rectangle(Point.Empty, miniBitmap.Size));
            var miniArea = mini.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Codex);
            Equal(card.DisplayLabel, miniArea.Title, "API Mini retains the Cockpit provider name");
            Equal(TaskbarMiniLayoutMath.ServiceCardWidth, miniArea.Width, "API Mini keeps the service label lane at compact width");

            var merged = QuotaCoordinator.MergeResults([result], null, DateTimeOffset.UtcNow);
            Equal(1, merged.Cards.Count, "coordinator preserves API service cards without quota cards");
            Equal(true, merged.Cards[0].IsService, "coordinator retains informational card semantics");

            using var popover = new QuotaPopoverForm();
            using var providerLogo = new Bitmap(24, 24);
            using var resetClock = new Bitmap(10, 10);
            using var bitmap = popover.RenderForTest(
                new QuotaPopoverContent(card, card.Windows.Single(), null, DateTimeOffset.UtcNow, null, false),
                NativeText.For("zh-CN"),
                providerLogo,
                resetClock,
                96,
                DateTimeOffset.UtcNow);
            Equal(
                new Size(QuotaPopoverForm.LogicalBodyWidth, QuotaPopoverForm.LogicalBodyHeight + 8),
                bitmap.Size,
                "API service popover uses the existing deterministic size");
            Equal(
                true,
                Enumerable.Range(0, bitmap.Width)
                    .Any(x => Enumerable.Range(0, bitmap.Height).Any(y => bitmap.GetPixel(x, y).A > 0)),
                "API service popover renders visible pixels");

            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                """
                {
                  "accounts": [
                    {"id":"api-service","plan_type":"API_KEY"},
                    {"id":"api-service-two","plan_type":"api_key"}
                  ]
                }
                """);
            var inactiveResult = new CodexQuotaService(client, directory)
                .FetchAsync(CancellationToken.None)
                .GetAwaiter()
                .GetResult();
            Equal(0, inactiveResult.Cards.Count(card => card.IsService), "inactive API-only configuration is hidden");
            Equal(0, handler.Calls, "inactive API-only configuration performs no provider request");
        }
        finally
        {
            CryptographicOperations.ZeroMemory(key);
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousRefresh);
            Directory.Delete(directory, true);
        }
    }

    static void TestInactiveCodexAccountsDoNotRestoreCachedCards()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-inactive-codex-{Guid.NewGuid():N}");
        var codexHome = Path.Combine(directory, "codex-home");
        var accountDirectory = Path.Combine(directory, "codex_accounts");
        Directory.CreateDirectory(codexHome);
        Directory.CreateDirectory(accountDirectory);
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousRefresh = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        var key = RandomNumberGenerator.GetBytes(32);
        try
        {
            const string accountId = "inactive-account";
            var now = DateTimeOffset.UtcNow;
            File.WriteAllText(
                Path.Combine(directory, "secure-account-storage.key"),
                Convert.ToBase64String(key));
            File.WriteAllText(
                Path.Combine(directory, "codex_accounts.json"),
                JsonSerializer.Serialize(new
                {
                    current_account_id = accountId,
                    accounts = new[]
                    {
                        new
                        {
                            id = accountId,
                            plan_type = "plus",
                            subscription_active_until = now.AddDays(30),
                        },
                    },
                }));
            File.WriteAllText(
                Path.Combine(directory, "codex_instances.json"),
                JsonSerializer.Serialize(new
                {
                    instances = new[]
                    {
                        new { bindAccountId = accountId, lastPid = (int?)null },
                    },
                }));
            WriteCockpitCodexAccount(
                Path.Combine(accountDirectory, "inactive.json"),
                key,
                accountId,
                "inactive@example.test",
                "plus",
                0,
                now.AddMinutes(-2));

            Environment.SetEnvironmentVariable("CODEX_HOME", codexHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");
            var usageByToken = new Dictionary<string, double>();
            using var handler = new CodexUsageMapHandler(usageByToken);
            using var client = new HttpClient(handler);
            var result = new CodexQuotaService(client, directory)
                .FetchAsync(CancellationToken.None)
                .GetAwaiter()
                .GetResult();

            Equal(0, result.Cards.Count, "a rejected inactive credential cannot create a signed-in ring");
            Equal(1, result.CodexAccounts.Count, "inactive account remains available to account summaries");
            Equal(true, result.ReplaceCachedCards, "inactive account refresh explicitly replaces cached cards");

            WriteCockpitCodexAccount(Path.Combine(accountDirectory, "inactive.json"), key, accountId,
                "inactive@example.test", "plus", 50, now, accessToken: "idle-valid");
            usageByToken["idle-valid"] = 25;
            result = new CodexQuotaService(client, directory).FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(1, result.Cards.Count, "a signed-in idle credential remains reachable in overflow");
            Equal(false, result.Cards[0].Active, "keeping the credential does not invent an active binding");

            var previousCard = new QuotaCard(
                "codex.inactive",
                ProviderKind.Codex,
                "Codex",
                "plus",
                "#10a37f",
                false,
                [new QuotaWindow("7d", 100, now.AddDays(1), TimeSpan.FromDays(7))])
            {
                CapturedAt = now.AddMinutes(-1),
            };
            var merged = QuotaCoordinator.MergeResults(
                [result],
                new QuotaSnapshot([previousCard], [result.Health], now.AddMinutes(-1)),
                now);
            Equal(1, merged.Cards.Count, "only the current signed-in idle account is retained");
            Equal(false, merged.Cards.Any(card => card.Key == "codex.inactive"), "the previous stale card is not restored");
            File.Delete(Path.Combine(accountDirectory, "inactive.json"));
            var signedOut = new CodexQuotaService(client, directory).FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(true, signedOut.Cards.All(card => !card.HasAccountIdentity && card.Windows.All(window => window.UsedPercent is null)),
                "missing credentials produce only an unbound placeholder, never a signed-in ring");
            var afterLogout = QuotaCoordinator.MergeResults([signedOut], merged, now);
            Equal(true, afterLogout.Cards.All(card => !card.HasAccountIdentity && card.Windows.All(window => window.UsedPercent is null)),
                "missing credentials clear the known account instead of restoring its previous quota");
        }
        finally
        {
            CryptographicOperations.ZeroMemory(key);
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousRefresh);
            Directory.Delete(directory, true);
        }
    }

    static void TestCockpitAccountSync()
    {
        var directory = Directory.CreateTempSubdirectory("zgstokenbar-cockpit-sync-fixture-").FullName;
        var cockpit = Path.Combine(directory, "cockpit");
        var details = Path.Combine(cockpit, "codex_accounts");
        var data = Path.Combine(directory, "tokenbar");
        var native = Path.Combine(directory, "codex");
        var previousCockpit = Environment.GetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR");
        var previousCodex = Environment.GetEnvironmentVariable("CODEX_HOME");
        var key = RandomNumberGenerator.GetBytes(32);
        try
        {
            Directory.CreateDirectory(details);
            Directory.CreateDirectory(native);
            Environment.SetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR", cockpit);
            Environment.SetEnvironmentVariable("CODEX_HOME", native);
            var now = DateTimeOffset.UtcNow;
            var pastSubscription = now.AddDays(-2);
            File.WriteAllText(Path.Combine(cockpit, "secure-account-storage.key"), Convert.ToBase64String(key));
            File.WriteAllText(Path.Combine(cockpit, "codex_accounts.json"), JsonSerializer.Serialize(new
            {
                accounts = new[]
                {
                    new { id = "idle", plan_type = "plus", subscription_active_until = pastSubscription, disabled = false },
                    new { id = "other", plan_type = "plus", subscription_active_until = pastSubscription, disabled = false },
                    new { id = "disabled", plan_type = "plus", subscription_active_until = pastSubscription, disabled = true },
                },
            }));
            File.WriteAllText(Path.Combine(native, "auth.json"),
                """{"tokens":{"account_id":"acct-current","access_token":"fixture-current"}}""");
            var idle = Path.Combine(details, "idle.json");
            WriteCockpitCodexAccount(idle, key, "idle", "idle@example.test",
                "plus", 10, now, accessToken: "fixture-first", subscriptionActiveUntil: pastSubscription);
            WriteCockpitCodexAccount(Path.Combine(details, "other.json"), key, "other", "other@example.test",
                "plus", 10, now, accessToken: "fixture-other", subscriptionActiveUntil: pastSubscription);
            WriteCockpitCodexAccount(Path.Combine(details, "disabled.json"), key, "disabled", "disabled@example.test",
                "plus", 10, now, accessToken: "fixture-disabled", subscriptionActiveUntil: pastSubscription);

            var identifier = CodexQuotaService.AccountSelector("acct-idle");
            Equal(0, CockpitCodexQuotaReader.Read(cockpit, now).Count, "legacy subscription filter is unchanged");
            var preview = CodexAccountsCommands.Execute(data, new("preview"));
            Equal(2, preview.Total, "local preview includes recoverable metadata and skips disabled rows");
            Equal(true, preview.Accounts.All(row => row.Source == "cockpit" && !row.Imported), "preview describes local choices");
            Equal(false, Directory.Exists(data), "preview has no storage side effects");
            Equal(1, CodexAccountsCommands.Execute(data, new("sync", Ids: [identifier])).Changed, "one account linked from the local store");
            Equal(0, CodexAccountsCommands.Execute(data, new("sync", Ids: [identifier])).Changed, "linking the same account again is idempotent");
            var store = new ImportedCodexStore(data);
            var link = store.Read().Values.Single();
            Equal(true, link.CockpitLinked && link.AccessToken.Length == 0 && link.RefreshToken.Length == 0,
                "only the account association is kept in TokenBar's vault");

            var usage = new Dictionary<string, double> { ["fixture-first"] = 32, ["fixture-current"] = 12 };
            using var handler = new CodexUsageMapHandler(usage);
            using var client = new HttpClient(handler);
            var service = new CodexQuotaService(client, cockpit, imports: store);
            ProviderResult Read() => service.FetchAsync(default).GetAwaiter().GetResult();
            var sourceBytes = File.ReadAllBytes(idle);
            var first = Read();
            var idleCard = first.Cards.Single(card => card.CodexAccountSelector == identifier);
            Equal(false, idleCard.Active, "a linked unused account belongs in overflow");
            Equal("pro", idleCard.Badge, "the live provider plan takes precedence over stale Cockpit metadata");
            Equal<double?>(32, idleCard.Windows.Single().UsedPercent, "quota comes from the current Cockpit login");
            Equal(false, handler.RequestedTokens.ContainsKey("fixture-other"), "the other expired-index account was not selected");
            Equal(true, sourceBytes.SequenceEqual(File.ReadAllBytes(idle)), "quota reads preserve the Cockpit data");
            var snapshot = QuotaCoordinator.MergeResults([first], null, now);
            using var bar = new BarForm(new AppSettings { EnableAnimations = false }, snapshot, renderOnly: true,
                renderDpi: 96, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
            Equal(1, bar.ConfigureGlassOverflow(null).Hidden, "only the idle linked account is folded");
            Equal("expanded", bar.ConfigureGlassOverflow(true).Mode, "+N opens the idle account");

            usage.Remove("fixture-first");
            var rejected = Read().Cards.Single(card => card.CodexAccountSelector == identifier);
            Equal<CodexImportState?>(CodexImportState.CockpitSignInRequired, rejected.CodexImport, "expired source reports a Cockpit sign-in requirement");
            Equal(true, rejected.Windows.All(window => window.UsedPercent is null), "rejected login does not show an older quota");
            WriteCockpitCodexAccount(idle, key, "idle", "idle@example.test",
                "plus", 90, now, accessToken: "fixture-renewed", subscriptionActiveUntil: pastSubscription);
            usage["fixture-renewed"] = 9;
            var renewed = Read().Cards.Single(card => card.CodexAccountSelector == identifier);
            Equal(idleCard.Key, renewed.Key, "Cockpit renewal preserves the quota ring identity");
            Equal<double?>(9, renewed.Windows.Single().UsedPercent, "the next refresh uses the renewed login without another selection");

            File.Delete(idle);
            var missing = Read().Cards.Single(card => card.CodexAccountSelector == identifier);
            Equal<CodexImportState?>(CodexImportState.CockpitSignInRequired, missing.CodexImport, "a missing source retains the choice and needs renewal");
            Equal(1, CodexAccountsCommands.Execute(data, new("remove", Ids: [identifier])).Changed, "CLI can stop following a selected account");
            Equal(0, Read().Cards.Count(card => card.CodexAccountSelector == identifier), "removing the link drops its placeholder");
        }
        finally
        {
            Environment.SetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR", previousCockpit);
            Environment.SetEnvironmentVariable("CODEX_HOME", previousCodex);
            CryptographicOperations.ZeroMemory(key);
            Directory.Delete(directory, recursive: true);
        }
    }

    static void WriteCockpitApiService(
        string path,
        byte[] key,
        string id,
        string providerName)
    {
        var plaintext = JsonSerializer.SerializeToUtf8Bytes(new
        {
            id,
            plan_type = "API_KEY",
            account_id = $"acct-{id}",
            api_provider_name = providerName,
            api_base_url = "https://api.example.test/v1",
            openai_api_key = "test-api-key",
            tokens = new
            {
                id_token = "not-used",
                access_token = (string?)null,
            },
        });
        var nonce = RandomNumberGenerator.GetBytes(12);
        var ciphertext = new byte[plaintext.Length];
        var tag = new byte[16];
        var combined = new byte[ciphertext.Length + tag.Length];
        try
        {
            using (var aes = new AesGcm(key, tag.Length))
            {
                aes.Encrypt(nonce, plaintext, ciphertext, tag);
            }
            Buffer.BlockCopy(ciphertext, 0, combined, 0, ciphertext.Length);
            Buffer.BlockCopy(tag, 0, combined, ciphertext.Length, tag.Length);
            File.WriteAllText(
                path,
                JsonSerializer.Serialize(new
                {
                    version = 1,
                    kind = "codex",
                    algorithm = "AES-256-GCM",
                    key_id = "test",
                    nonce = Convert.ToBase64String(nonce),
                    ciphertext = Convert.ToBase64String(combined),
                }));
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plaintext);
            CryptographicOperations.ZeroMemory(nonce);
            CryptographicOperations.ZeroMemory(ciphertext);
            CryptographicOperations.ZeroMemory(tag);
            CryptographicOperations.ZeroMemory(combined);
        }
    }

    static void WriteCockpitCodexAccount(
        string path,
        byte[] key,
        string id,
        string email,
        string plan,
        double remainingPercent,
        DateTimeOffset capturedAt,
        string? accessToken = null,
        string? idToken = null,
        string? refreshToken = null,
        DateTimeOffset? subscriptionActiveUntil = null,
        int? resetCreditsAvailable = null,
        int? applicableResetCredits = null,
        object[]? resetCredits = null)
    {
        var effectiveSubscription = subscriptionActiveUntil ?? capturedAt.AddDays(30);
        var effectiveAccessToken = accessToken ?? TestJwt(new Dictionary<string, object?>
        {
            ["exp"] = effectiveSubscription.AddHours(-1).ToUnixTimeSeconds(),
        });
        var effectiveIdToken = idToken ?? TestJwt(new Dictionary<string, object?>
        {
            ["exp"] = effectiveSubscription.AddHours(-1).ToUnixTimeSeconds(),
        });
        var effectiveRefreshToken = refreshToken ?? "refresh-token";
        var plaintext = JsonSerializer.SerializeToUtf8Bytes(new
        {
            id,
            email,
            plan_type = plan,
            account_id = $"acct-{id}",
            subscription_active_until = effectiveSubscription,
            tokens = new
            {
                access_token = effectiveAccessToken,
                id_token = effectiveIdToken,
                refresh_token = effectiveRefreshToken,
            },
            usage_updated_at = capturedAt.ToUnixTimeSeconds(),
            quota = new
            {
                reset_credits_available = resetCreditsAvailable,
                reset_credits = resetCredits,
                raw_data = new
                {
                    account_id = $"acct-{id}",
                    email,
                    plan_type = plan,
                    rate_limit_reset_credits = resetCreditsAvailable is null ? null : new
                    {
                        available_count = resetCreditsAvailable,
                        applicable_available_count = applicableResetCredits,
                    },
                    rate_limit = new
                    {
                        primary_window = new
                        {
                            remaining_percent = remainingPercent,
                            limit_window_seconds = 604_800,
                            reset_at = capturedAt.AddDays(7).ToUnixTimeSeconds(),
                        },
                    },
                },
            },
        });
        var nonce = RandomNumberGenerator.GetBytes(12);
        var ciphertext = new byte[plaintext.Length];
        var tag = new byte[16];
        var combined = new byte[ciphertext.Length + tag.Length];
        try
        {
            using (var aes = new AesGcm(key, tag.Length))
            {
                aes.Encrypt(nonce, plaintext, ciphertext, tag);
            }
            Buffer.BlockCopy(ciphertext, 0, combined, 0, ciphertext.Length);
            Buffer.BlockCopy(tag, 0, combined, ciphertext.Length, tag.Length);
            File.WriteAllText(
                path,
                JsonSerializer.Serialize(new
                {
                    version = 1,
                    kind = "codex",
                    algorithm = "AES-256-GCM",
                    key_id = "test",
                    nonce = Convert.ToBase64String(nonce),
                    ciphertext = Convert.ToBase64String(combined),
                }));
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plaintext);
            CryptographicOperations.ZeroMemory(nonce);
            CryptographicOperations.ZeroMemory(ciphertext);
            CryptographicOperations.ZeroMemory(tag);
            CryptographicOperations.ZeroMemory(combined);
        }
    }

    static string TestJwt(IReadOnlyDictionary<string, object?> payload) =>
        $"{Base64Url("""{"alg":"none","typ":"JWT"}""")}.{Base64Url(JsonSerializer.Serialize(payload))}.test";

    static string Base64Url(string value) => Convert.ToBase64String(Encoding.UTF8.GetBytes(value))
        .TrimEnd('=')
        .Replace('+', '-')
        .Replace('/', '_');
}
