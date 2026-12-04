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

    static void Equal<T>(T expected, T actual, string label)
    {
        if (!EqualityComparer<T>.Default.Equals(expected, actual))
        {
            throw new InvalidOperationException($"{label}: expected {expected}, got {actual}");
        }
    }

    static void Check(bool condition, string label)
    {
        if (!condition) throw new InvalidOperationException(label);
    }

    static void Throws<TException>(Action action, string label)
        where TException : Exception
    {
        try
        {
            action();
        }
        catch (TException)
        {
            return;
        }
        throw new InvalidOperationException($"{label}: expected {typeof(TException).Name}");
    }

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
