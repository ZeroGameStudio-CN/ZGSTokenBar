using ZGSTokenBar.Core;

namespace ZGSTokenBar.Tests;

internal static class CockpitRosterTests
{
    public static void Run() => RunAsync().GetAwaiter().GetResult();

    private static async Task RunAsync()
    {
        var directory = Directory.CreateTempSubdirectory("zgstokenbar-cockpit-roster-");
        try
        {
            var now = DateTimeOffset.UtcNow;
            var failed = false;
            var calls = new List<string>();
            var day = now.ToUnixTimeSeconds();
            var app = new CockpitAccountSync(directory.FullName, (arguments, _) =>
            {
                var command = string.Join(" ", arguments);
                calls.Add(command);
                return Task.FromResult(command switch
                {
                    "account platforms --json" => """["antigravity_ide","antigravity","codex","codebuddy_cn_cli","codebuddy_cn","grok"]""",
                    "account list antigravity --json" => """
                        [
                          {"id":"active","email":"alice@example.test","plan":"g1-pro-tier","token":"must-not-persist"},
                          {"id":"idle","email":"bob@example.test","plan":"g1-ultra-tier"},
                          {"id":"older","email":"old@example.test"}
                        ]
                        """,
                    "account list codex --json" => """[{"id":"codex-api","name":"Test API","plan":"API_KEY"}]""",
                    "account list codebuddy_cn --json" => "[]",
                    "account list grok --json" => failed ? null : """[{"id":"grok","name":"Fixture Grok"}]""",
                    "account quota antigravity active --json" => Agy("active", "available", 60, now.AddDays(2)),
                    "account quota antigravity idle --json" => Agy("idle", "available", 35, now.AddDays(2)),
                    "account quota antigravity older --json" => Agy("older", "stale", 25, now.AddHours(-1)),
                    "account quota codex codex-api --json" => $$"""
                        {"platform":"codex","accountId":"codex-api","quota":{"updatedAt":{{day}},"status":"available","data":{"token":"must-not-persist"} } }
                        """,
                    "account quota grok grok --json" => $$"""
                        {"platform":"grok","accountId":"grok","quota":{"updatedAt":{{now.ToUnixTimeMilliseconds()}},"status":"available",
                          "data":{"weeklyLimitPercent":19} } }
                        """,
                    _ => throw new InvalidOperationException("Unexpected Cockpit command: " + command),
                });
            });

            string Agy(string id, string status, int remaining, DateTimeOffset reset) => $$"""
                {"platform":"antigravity","accountId":"{{id}}","quota":{"updatedAt":{{day}},"status":"{{status}}",
                  "data":{"models":[{"name":"gemini-weekly","display_name":"Weekly Limit Remaining","percentage":{{remaining}},"reset_time":"{{reset:O}}"},
                    {"name":"gemini-5h","display_name":"Five Hour Limit Remaining","percentage":89,"reset_time":"{{now.AddHours(-1):O}}"}]} } }
                """;

            Check(app.List(null, 0).Total == 0, "An isolated profile starts unsynced.");
            var synced = await app.SyncAsync(default);
            Check(synced is { Total: 5, Added: 5, Removed: 0 } && synced.Platforms.Length == 4,
                "All platform libraries are synced, and launch aliases are deduplicated.");
            Check(!calls.Any(call => call.Contains(" --refresh", StringComparison.Ordinal)
                || call.StartsWith("account switch", StringComparison.Ordinal)), "Sync only reads Cockpit.");
            var agy = app.List("antigravity_ide", 0);
            var idle = agy.Accounts.Single(account => account.Id == "idle");
            Check(agy.Total == 3 && idle is { QuotaStatus: "available", Windows: [{ RemainingPercent: 35 }] }
                && agy.Accounts.Single(account => account.Id == "older") is { QuotaStatus: "stale", Windows.Length: 0 },
                "An alias shows the same AGY roster, with expired and stale quota excluded.");
            Check(app.List("grok", 0).Accounts.Single().Windows.Single().RemainingPercent == 81,
                "Grok usage and millisecond timestamps are mapped to remaining quota.");
            var cache = File.ReadAllText(Path.Combine(directory.FullName, CockpitAccountSync.FileName));
            Check(!cache.Contains("must-not-persist", StringComparison.Ordinal) && !cache.Contains("alice@", StringComparison.Ordinal),
                "The account snapshot stores masked labels and projected quotas.");
            var reloaded = new CockpitAccountSync(directory.FullName);
            Check(reloaded.List(null, 0).Total == 5, "The saved account directory survives restart.");
            var definition = ProviderCatalog.Find(UsageProviderIds.Antigravity)!;
            var live = new UsageAccountSnapshot("local", "alice@example.test", null, "agy-cli",
                [new("local", "Local", 25, now.AddHours(2), TimeSpan.FromHours(5))],
                null, null, [], UsageFreshness.Current, now, null);
            var board = reloaded.MergeUsage(new([UsageProviderEngine.Snapshot(definition, [live])]), _ => true, now);
            var displayed = board.Providers.Single(provider => provider.ProviderId == definition.Id).Accounts;
            Check(displayed.Count == 3 && displayed.Contains(live with { Plan = "g1-pro-tier" })
                && displayed.Any(account => account is { AccountId: "cockpit:idle", Plan: "g1-ultra-tier" }
                    && account.Windows.Single().UsedPercent == 65)
                && displayed.Any(account => account.AccountId == "cockpit:older" && account.Freshness == UsageFreshness.Stale),
                "The active AGY account inherits its own tier while keeping its native reading.");
            var unmatched = live with { Label = "unmatched@example.test" };
            var unmatchedBoard = reloaded.MergeUsage(new([UsageProviderEngine.Snapshot(definition, [unmatched])]), _ => true, now);
            Check(unmatchedBoard.Providers.Single(provider => provider.ProviderId == definition.Id).Accounts.Contains(unmatched),
                "A live account with no matching roster identity keeps its unknown tier.");
            Check(reloaded.MergeUsage(UsageBoard.Empty, _ => false, now).Providers.Count == 0,
                "Disabled providers stay disabled after syncing their roster.");

            Check((await app.SyncAsync(default)).Added == 0, "Repeating sync is idempotent.");
            failed = true;
            var prior = app.List(null, 0).SyncedAt;
            try
            {
                await app.SyncAsync(default);
                throw new InvalidOperationException("A failed platform list should stop the sync.");
            }
            catch (CockpitAccountsException error)
            {
                Check(error.Code == "cockpit_list_failed" && app.List(null, 0).SyncedAt == prior,
                    "A partial directory read leaves the previous snapshot intact.");
            }

            // Verify mixed per-model + canonical summary AGY payloads keep canonical pool summaries
            // (and never let 100% individual model entries truncate weekly/5h limits), and that
            // background refresh picks up newly added accounts, tier upgrades, and removals while
            // gracefully preserving cached state when Cockpit CLI is temporarily unavailable.
            var refreshDir = Directory.CreateTempSubdirectory("zgstokenbar-cockpit-refresh-");
            try
            {
                var unsyncedCalls = 0;
                var unsynced = new CockpitAccountSync(refreshDir.FullName, (_, _) =>
                {
                    unsyncedCalls++;
                    return Task.FromResult<string?>("[]");
                });
                Check(!await unsynced.RefreshCachedQuotasAsync(_ => true, now.AddMinutes(10), default) && unsyncedCalls == 0,
                    "Unsynced profiles never poll Cockpit automatically.");

                var rosterStage = 0;
                var cockpitOffline = false;
                var liveSync = new CockpitAccountSync(refreshDir.FullName, (arguments, _) =>
                {
                    if (cockpitOffline) return Task.FromResult<string?>(null);
                    var command = string.Join(" ", arguments);
                    return Task.FromResult(command switch
                    {
                        "account platforms --json" => """["antigravity"]""",
                        "account list antigravity --json" when rosterStage == 0 => """
                            [
                              {"id":"a1","email":"first@example.test","plan":"g1-pro-tier"},
                              {"id":"a2","email":"second@example.test","plan":"g1-ultra-tier"}
                            ]
                            """,
                        "account list antigravity --json" => """
                            [
                              {"id":"a1","email":"first@example.test","plan":"g1-ultra-tier"},
                              {"id":"a3","email":"third@example.test","plan":"g1-ultra-tier"}
                            ]
                            """,
                        "account quota antigravity a1 --json" => Agy("a1", "available", 60, now.AddDays(2)),
                        "account quota antigravity a2 --json" => Agy("a2", "available", 40, now.AddDays(2)),
                        "account quota antigravity a3 --json" => $$"""
                            {"platform":"antigravity","accountId":"a3","quota":{"updatedAt":{{day}},"status":"available",
                              "data":{"models":[
                                {"name":"claude-opus-high","display_name":"Claude Opus (High)","percentage":100,"reset_time":"{{now.AddHours(4):O}}"},
                                {"name":"claude-opus-med","display_name":"Claude Opus (Medium)","percentage":100,"reset_time":"{{now.AddHours(4):O}}"},
                                {"name":"claude-opus-low","display_name":"Claude Opus (Low)","percentage":100,"reset_time":"{{now.AddHours(4):O}}"},
                                {"name":"claude-sonnet-high","display_name":"Claude Sonnet (High)","percentage":100,"reset_time":"{{now.AddHours(4):O}}"},
                                {"name":"claude-sonnet-med","display_name":"Claude Sonnet (Medium)","percentage":100,"reset_time":"{{now.AddHours(4):O}}"},
                                {"name":"claude-sonnet-low","display_name":"Claude Sonnet (Low)","percentage":100,"reset_time":"{{now.AddHours(4):O}}"},
                                {"name":"gemini-neon-high","display_name":"Gemini 4 Neon (High)","percentage":82,"reset_time":"{{now.AddHours(3):O}}"},
                                {"name":"gemini-neon-med","display_name":"Gemini 4 Neon (Medium)","percentage":82,"reset_time":"{{now.AddHours(3):O}}"},
                                {"name":"gemini-neon-low","display_name":"Gemini 4 Neon (Low)","percentage":82,"reset_time":"{{now.AddHours(3):O}}"},
                                {"name":"gemini-weekly","display_name":"Weekly Limit Remaining","percentage":78,"reset_time":"{{now.AddDays(5):O}}"},
                                {"name":"gemini-5h","display_name":"Five Hour Limit Remaining","percentage":82,"reset_time":"{{now.AddHours(3):O}}"},
                                {"name":"3p-weekly","display_name":"Weekly Limit Remaining","percentage":72,"reset_time":"{{now.AddDays(5):O}}"},
                                {"name":"3p-5h","display_name":"Five Hour Limit Remaining","percentage":100,"reset_time":""}
                              ]} } }
                            """,
                        _ => null,
                    });
                });

                Check((await liveSync.SyncAsync(default)).Total == 2, "Initial sync records two AGY accounts.");
                rosterStage = 1;
                Check(await liveSync.RefreshCachedQuotasAsync(id => id == UsageProviderIds.Antigravity, now.AddMinutes(10), default),
                    "Background refresh detects roster additions, removals, and tier upgrades.");
                var afterRefresh = liveSync.List("antigravity", 0).Accounts;
                Check(afterRefresh.Length == 2
                    && afterRefresh.Any(account => account is { Id: "a1", Plan: "g1-ultra-tier" })
                    && afterRefresh.All(account => account.Id != "a2"),
                    "Background refresh upgrades plan tier and drops removed accounts.");
                var added = afterRefresh.Single(account => account.Id == "a3");
                Check(added.Plan == "g1-ultra-tier" && added.Windows.Length == 4
                    && added.Windows[0].Label == "Gemini · 7d" && added.Windows[0].RemainingPercent == 78
                    && added.Windows.Any(window => window.Label == "Claude/GPT · 7d" && window.RemainingPercent == 72),
                    "Mixed AGY per-model + summary payload preserves canonical summary buckets without truncation.");

                cockpitOffline = true;
                Check(!await liveSync.RefreshCachedQuotasAsync(id => id == UsageProviderIds.Antigravity, now.AddMinutes(20), default),
                    "Offline Cockpit refresh makes no destructive change.");
                Check(liveSync.List("antigravity", 0).Total == 2,
                    "Offline Cockpit refresh preserves previously cached accounts and quotas.");

                // summaryStale: true with status=available must report stale rather than empty available,
                // and mid-refresh cancellation persists already-fetched progress and advances on the 30s retry.
                var partialCalls = new List<string>();
                using var cancelAfterFirst = new CancellationTokenSource();
                var partialDir = Directory.CreateTempSubdirectory("zgstokenbar-cockpit-partial-");
                try
                {
                    var secondPhase = false;
                    var partialSync = new CockpitAccountSync(partialDir.FullName, (arguments, ct) =>
                    {
                        var command = string.Join(" ", arguments);
                        partialCalls.Add(command);
                        ct.ThrowIfCancellationRequested();
                        if (command == "account platforms --json") return Task.FromResult<string?>("""["antigravity"]""");
                        if (command == "account list antigravity --json")
                            return Task.FromResult<string?>("""[{"id":"p1","email":"p1@example.test"},{"id":"p2","email":"p2@example.test"}]""");
                        if (command == "account quota antigravity p1 --json")
                        {
                            if (secondPhase) cancelAfterFirst.Cancel();
                            return Task.FromResult<string?>($$"""
                                {"platform":"antigravity","accountId":"p1","quota":{"updatedAt":{{day}},"status":"available",
                                  "data":{"summaryStale":{{(secondPhase ? "false" : "true")}},"models":[{"name":"gemini-weekly","percentage":55,"reset_time":"{{now.AddDays(2):O}}"}]} } }
                                """);
                        }
                        if (command == "account quota antigravity p2 --json")
                            return Task.FromResult<string?>(Agy("p2", "available", secondPhase ? 44 : 80, now.AddDays(2)));
                        return Task.FromResult<string?>(null);
                    });
                    await partialSync.SyncAsync(default);
                    var p1Initial = partialSync.List("antigravity", 0).Accounts.Single(a => a.Id == "p1");
                    Check(p1Initial.QuotaStatus == "stale" && p1Initial.Windows.Length == 0,
                        "AGY summaryStale=true normalizes quota status to stale instead of empty available.");
                    secondPhase = true;
                    partialCalls.Clear();
                    var canceled = false;
                    try { await partialSync.RefreshCachedQuotasAsync(_ => true, now.AddMinutes(6), cancelAfterFirst.Token); }
                    catch (OperationCanceledException) { canceled = true; }
                    Check(canceled && partialSync.List("antigravity", 0).Accounts.Single(a => a.Id == "p1").QuotaStatus == "available",
                        "Mid-refresh cancellation saves already-updated accounts.");
                    partialCalls.Clear();
                    Check(await partialSync.RefreshCachedQuotasAsync(_ => true, now.AddMinutes(6).AddSeconds(31), default),
                        "Timed-out background refresh retries after the short partial-retry interval.");
                    Check(!partialCalls.Contains("account quota antigravity p1 --json")
                        && partialCalls.Contains("account quota antigravity p2 --json")
                        && partialSync.List("antigravity", 0).Accounts.Single(a => a.Id == "p2").Windows.Single().RemainingPercent == 44,
                        "Retry advances to unchecked accounts instead of re-reading recently refreshed accounts.");
                }
                finally { partialDir.Delete(recursive: true); }
            }
            finally { refreshDir.Delete(recursive: true); }
        }
        finally { directory.Delete(recursive: true); }
    }

    private static void Check(bool condition, string expected)
    {
        if (!condition) throw new InvalidOperationException(expected);
    }
}
