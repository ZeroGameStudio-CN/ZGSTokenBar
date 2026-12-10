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
        }
        finally { directory.Delete(recursive: true); }
    }

    private static void Check(bool condition, string expected)
    {
        if (!condition) throw new InvalidOperationException(expected);
    }
}
