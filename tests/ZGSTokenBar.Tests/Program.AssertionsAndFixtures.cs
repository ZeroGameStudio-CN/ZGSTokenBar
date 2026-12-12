using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;

internal partial class Program
{
    static QuotaSnapshot Snapshot(
        double fiveHourUsed,
        double weekUsed,
        DateTimeOffset fiveHourReset,
        DateTimeOffset weekReset) => new(
        [
            new QuotaCard(
                "codex.account",
                ProviderKind.Codex,
                "Codex",
                "Pro",
                "#10a37f",
                true,
                [
                    new QuotaWindow("5h", fiveHourUsed, fiveHourReset, TimeSpan.FromHours(5)),
                    new QuotaWindow("1w", weekUsed, weekReset, TimeSpan.FromDays(7)),
                ]),
        ],
        [new ProviderHealth(ProviderKind.Codex, true, "Codex quota is current.")],
        DateTimeOffset.UtcNow);

    static QuotaSnapshot SingleWindowSnapshot(double used, DateTimeOffset reset) => new(
        [
            new QuotaCard(
                "codex.account",
                ProviderKind.Codex,
                "Codex",
                "Pro",
                "#10a37f",
                true,
                [new QuotaWindow("5h", used, reset, TimeSpan.FromHours(5))]),
        ],
        [new ProviderHealth(ProviderKind.Codex, true, "Codex quota is current.")],
        DateTimeOffset.UtcNow);

    static string ProfileBodyWithDailyUsage(
        long lifetimeTokens,
        IEnumerable<(DateOnly Date, long Tokens)> buckets) =>
        JsonSerializer.Serialize(new
        {
            stats = new
            {
                lifetime_tokens = lifetimeTokens,
                daily_usage_buckets = buckets.Select(bucket => new
                {
                    start_date = bucket.Date.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture),
                    tokens = bucket.Tokens,
                    compatible_extra_field = true,
                }),
            },
        });
}
