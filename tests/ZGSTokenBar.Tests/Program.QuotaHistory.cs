using System.Net;
using System.Runtime.InteropServices;
using System.Text;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.PluginSdk;

internal partial class Program
{
    static void TestCodexResetHistory()
    {
        TestConcurrentCodexRefills();
        var start = DateTimeOffset.Parse("2026-08-21T03:00:00Z");
        var weekly = start.AddDays(3);
        QuotaSnapshot Observe(QuotaSnapshot? previous, int minutes, double used, DateTimeOffset reset,
            string account = "a", string plan = "pro", ProviderHealthCode health = ProviderHealthCode.Current)
        {
            var at = start.AddMinutes(minutes);
            var card = new QuotaCard("slot", ProviderKind.Codex, "Codex", plan, "#10a37f", true,
                [new("7d", used, reset, TimeSpan.FromDays(7)), new("5h", 45, start.AddHours(3), TimeSpan.FromHours(5))])
            {
                HasAccountIdentity = true, CodexAccountSelector = account, CapturedAt = at,
            };
            return CodexResetTracker.Update(previous, new([card], [new(ProviderKind.Codex, true, "", health)], at), at);
        }
        static CodexResetReading? Reading(QuotaSnapshot snapshot, int window = 0) =>
            snapshot.PreviousReset(snapshot.Cards[0], snapshot.Cards[0].Windows[window]);

        var first = Observe(null, 0, 76, weekly);
        var last = Observe(first, 1, 77, weekly);
        var noise = Observe(last, 2, 76, weekly.AddSeconds(30));
        Check(Reading(first) is null && Reading(noise) is null, "first reading and small corrections are not resets");
        var early = Observe(last, 3, 0, start.AddDays(7));
        var stabilizer = new QuotaSnapshotStabilizer();
        var held = stabilizer.Apply(last, early, start.AddMinutes(3));
        Check(held.ConfirmationRequired && Reading(held.Snapshot) is null, "unconfirmed jumps cannot publish reset history");
        var confirmed = stabilizer.Apply(last, Observe(last, 4, 1, start.AddDays(7)), start.AddMinutes(4)).Snapshot;
        var expected = new CodexResetReading(23, start.AddMinutes(1));
        Equal(expected, Reading(confirmed), "early refill preserves the final pre-reset sample, not the reset time");
        Check(Reading(confirmed, 1) is null, "weekly history does not leak to the short window");
        Check(Reading(Observe(confirmed, 5, 2, start.AddDays(7), account: "b")) is null, "slot reuse isolates accounts");
        Check(Reading(Observe(confirmed, 5, 2, start.AddDays(7), plan: "plus")) is null, "plan change invalidates the old cycle");
        var cached = Observe(confirmed, 6, 98, start.AddDays(7), health: ProviderHealthCode.Cached);
        Equal(expected, Reading(Observe(cached, 7, 2, start.AddDays(7))), "cached quota cannot advance the anchor");
        var empty = Observe(confirmed, 8, 100, start.AddMinutes(9));
        var full = Observe(empty, 10, 0, start.AddDays(7).AddMinutes(10));
        var drift = Observe(full, 16, 0, start.AddDays(7).AddMinutes(16));
        Equal(new CodexResetReading(0, start.AddMinutes(8)), Reading(drift),
            "scheduled reset replaces prior history with a recorded zero and rolling full windows retain it");
        var passed = Observe(Observe(null, 0, 5, start.AddMinutes(1)), 2, 7, start.AddDays(7));
        Equal(95d, Reading(passed)!.RemainingPercent, "deadline rollover also works after immediate use");
        var directory = Directory.CreateTempSubdirectory("zgstokenbar-reset-");
        try
        {
            TestCockpitResetHistory(directory.FullName, start);
            var store = new AppSettingsStore(directory.FullName);
            store.SaveCache(drift);
            var restored = store.LoadCache(start.AddMinutes(17))!;
            Equal(Reading(drift), Reading(restored), "restart retains the actual zero reading");
            var row = CodexAccountsCommands.Execute(directory.FullName, new("quota"), restored).Accounts.Single();
            Equal(Reading(drift), row.Windows![0].PreviousReset, "CLI and hover share the same reading");
            Check(row.Windows[1].PreviousReset is null, "other windows have no fabricated fallback");
        }
        finally { directory.Delete(true); }
    }

    private static void TestConcurrentCodexRefills()
    {
        var start = DateTimeOffset.Parse("2026-08-21T03:00:00Z");
        QuotaCard Card(string id, double remaining, string label = "7d") =>
            new(id, ProviderKind.Codex, "Codex", "pro", "#10a37f", true,
                [new(label, 100 - remaining, start.AddHours(3),
                    label == "5h" ? TimeSpan.FromHours(5) : TimeSpan.FromDays(7))])
                { HasAccountIdentity = true, CodexAccountSelector = id };
        QuotaSnapshot Poll(QuotaSnapshot? prior, int minute, params QuotaCard[] cards)
        {
            var at = start.AddMinutes(minute);
            return CodexResetTracker.Update(prior,
                new(cards, [new(ProviderKind.Codex, true, "", ProviderHealthCode.Current)], at), at);
        }
        static CodexResetReading? Reading(QuotaSnapshot snapshot, string id)
        {
            var card = snapshot.Cards.Single(c => c.Key == id);
            return snapshot.PreviousReset(card, card.Windows[0]);
        }

        var before = Poll(null, 0, Card("a", 98), Card("b", 99), Card("idle", 100));
        var together = Poll(before, 1, Card("b", 100, "1w"), Card("idle", 100), Card("a", 100));
        Equal(new CodexResetReading(98, start), Reading(together, "a"), "98% recovered without deadline drift");
        Equal(new CodexResetReading(99, start), Reading(together, "b"), "99% recovered independently of order");
        Check(Reading(together, "idle") is null, "an already full account has no refill");

        var first = Poll(before, 1, Card("a", 100), Card("idle", 100));
        Check(Reading(first, "a") is null, "one small correction alongside an idle account stays unconfirmed");
        var repeated = Poll(first, 2, Card("a", 100));
        var delayed = Poll(repeated, 5, Card("a", 100), Card("b", 100));
        Equal(new CodexResetReading(98, start), Reading(delayed, "a"), "staggered polling recovers the earlier account");
        Equal(new CodexResetReading(99, start), Reading(delayed, "b"), "staggered polling recovers the later account");
        var resumed = Poll(Poll(first, 2, Card("a", 97)), 5, Card("a", 96), Card("b", 100));
        Equal(new CodexResetReading(98, start), Reading(resumed, "a"), "spending after refill cannot erase the earlier transition");
        var separate = Poll(repeated, 3, Card("a", 100), Card("b", 99));
        var later = Poll(separate, 4, Card("a", 100), Card("b", 100));
        Check(Reading(later, "a") is null && Reading(later, "b") is null, "non-overlapping refills stay independent");
        var old = Poll(before, 10, Card("a", 100), Card("b", 100));
        Check(Reading(old, "a") is null, "stale samples cannot corroborate a minor change");
        var switched = Poll(before, 1, Card("a", 100), Card("b", 100) with { Badge = "plus" });
        Check(Reading(switched, "a") is null, "a plan switch is not corroboration");
        var mixed = Poll(null, 0, Card("a", 98), Card("b", 99, "5h"));
        Check(Reading(Poll(mixed, 1, Card("a", 100), Card("b", 100, "5h")), "a") is null,
            "a short-window refill cannot confirm a weekly reset");

        var big = Poll(null, 0, Card("a", 99), Card("b", 23));
        var candidate = Poll(big, 1, Card("a", 100), Card("b", 100));
        var stabilizer = new QuotaSnapshotStabilizer();
        var held = stabilizer.Apply(big, candidate, start.AddMinutes(1));
        Check(held.ConfirmationRequired && Reading(held.Snapshot, "a") is null, "large jump still needs confirmation");
        var confirmed = stabilizer.Apply(big, Poll(big, 2, Card("a", 100), Card("b", 100)), start.AddMinutes(2));
        Equal(new CodexResetReading(99, start), Reading(confirmed.Snapshot, "a"), "confirmed large refill supports a small one");
        Equal(new CodexResetReading(23, start), Reading(confirmed.Snapshot, "b"), "large account keeps its own percentage");
    }

    private static void TestCockpitResetHistory(string home, DateTimeOffset now)
    {
        var week = new QuotaWindow("7d", 2, now.AddDays(7), TimeSpan.FromDays(7));
        var path = Path.Combine(home, "codex-quota-history-v1.sqlite");
        Check(CockpitResetHistory.Read(home, "first", week, now) is null && !File.Exists(path),
            "optional lookup never creates a database");
        var at = now.ToUnixTimeMilliseconds();
        var sql = $"""
            CREATE TABLE quota_samples(account_id TEXT, identity TEXT, observed_at INTEGER, short_remaining INTEGER, weekly_remaining INTEGER);
            INSERT INTO quota_samples VALUES
                ('first','x',{at - 90000},0,17), ('first','x',{at - 60000},100,100), ('first','x',{at - 30000},97,98),
                ('second','old',{at - 80000},0,22), ('second','new',{at - 20000},100,100),
                ('third','x',{at - 60000},0,15), ('third','x',{at - 30000},100,18);
            """;
        Equal(0, sqlite3_open16(path, out var db), "open disposable Cockpit history fixture");
        try { Equal(0, sqlite3_exec(db, sql, 0, 0, 0), "seed isolated history"); }
        finally { sqlite3_close(db); }
        var before = File.GetLastWriteTimeUtc(path);
        Equal(new CodexResetReading(17, now.AddSeconds(-90)), CockpitResetHistory.Read(home, "first", week, now),
            "first observation recovers the sample before the latest full refill");
        Equal(0d, CockpitResetHistory.Read(home, "first", new("5h", 3, now.AddHours(5), TimeSpan.FromHours(5)), now)!.RemainingPercent,
            "short history keeps an actual zero");
        Check(CockpitResetHistory.Read(home, "first", new("30d", 3, now.AddDays(30), TimeSpan.FromDays(30)), now) is null
            && CockpitResetHistory.Read(home, "second", week, now) is null
            && CockpitResetHistory.Read(home, "third", week, now) is null,
            "no history across monthly windows, reused slots or partial corrections");
        Equal(before, File.GetLastWriteTimeUtc(path), "history lookup leaves the source untouched");
    }

    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl, CharSet = CharSet.Unicode, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_open16(string path, out nint db);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_exec(nint db, [MarshalAs(UnmanagedType.LPUTF8Str)] string sql, nint callback, nint arg, nint error);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_close(nint db);

    static void TestQuotaJumpStabilization()
    {
        var now = DateTimeOffset.Parse("2026-07-19T06:00:00Z");
        var reset = now.AddMinutes(20);
        var previous = SingleWindowSnapshot(80, reset);
        var firstCandidate = SingleWindowSnapshot(10, reset.AddHours(5));
        var stabilizer = new QuotaSnapshotStabilizer();

        var held = stabilizer.Apply(previous, firstCandidate, now);
        Equal(true, held.ConfirmationRequired, "first large premature reset requires confirmation");
        Equal(previous, held.Snapshot, "first large premature reset keeps prior snapshot");

        var confirmedCandidate = SingleWindowSnapshot(11, reset.AddHours(5));
        var confirmed = stabilizer.Apply(previous, confirmedCandidate, now.AddSeconds(3));
        Equal(false, confirmed.ConfirmationRequired, "matching second sample confirms jump");
        Equal(confirmedCandidate, confirmed.Snapshot, "confirmed sample becomes visible");

        var ordinary = stabilizer.Apply(previous, SingleWindowSnapshot(75, reset), now);
        Equal(false, ordinary.ConfirmationRequired, "small change is accepted immediately");
    }

    static void TestQuotaCacheFreshness()
    {
        var now = DateTimeOffset.Parse("2026-07-21T08:00:00Z");
        var cachedAt = now.AddDays(-6);
        var cachedClaude = new QuotaCard(
            "claude.account",
            ProviderKind.Claude,
            "Claude",
            "Pro",
            "#d97757",
            true,
            [
                new QuotaWindow("5h", 42, now.AddHours(-1), TimeSpan.FromHours(5)),
                new QuotaWindow("1w", 18, now.AddDays(1), TimeSpan.FromDays(7)),
            ])
        {
            CapturedAt = cachedAt,
        };
        var previous = new QuotaSnapshot(
            [cachedClaude],
            [new ProviderHealth(ProviderKind.Claude, true, "Claude quota is current.")],
            now);
        var unavailableClaude = new ProviderResult(
            ProviderKind.Claude,
            [new QuotaCard(
                "claude.account",
                ProviderKind.Claude,
                "Claude",
                null,
                "#d97757",
                true,
                [
                    new QuotaWindow("5h", null, null, TimeSpan.FromHours(5)),
                    new QuotaWindow("1w", null, null, TimeSpan.FromDays(7)),
                ])],
            new ProviderHealth(ProviderKind.Claude, false, "Claude quota is unavailable."));
        var liveCodex = new ProviderResult(
            ProviderKind.Codex,
            [new QuotaCard(
                "codex.account",
                ProviderKind.Codex,
                "Codex",
                "Plus",
                "#10a37f",
                true,
                [new QuotaWindow("5h", 17, now.AddHours(3), TimeSpan.FromHours(5))])],
            new ProviderHealth(ProviderKind.Codex, true, "Codex quota is current."));

        var merged = QuotaCoordinator.MergeResults([unavailableClaude, liveCodex], previous, now);
        var mergedClaude = merged.Cards.Single(card => card.Provider == ProviderKind.Claude);
        Equal(now, mergedClaude.CapturedAt, "failed Claude refresh replaces the cached timestamp");
        Equal(true, mergedClaude.Windows.All(window => window.UsedPercent is null), "failed Claude refresh never shows cached percentages");
        Equal(now, merged.Cards.Single(card => card.Provider == ProviderKind.Codex).CapturedAt, "live provider timestamp is current");

        var exhaustedAt = now.AddMinutes(-5);
        var exhaustedClaude = cachedClaude with
        {
            CapturedAt = exhaustedAt,
            Windows =
            [
                new QuotaWindow("5h", 0, null, TimeSpan.FromHours(5)),
                new QuotaWindow("1w", 100, now.AddHours(6), TimeSpan.FromDays(7)),
            ],
        };
        var exhaustedPrevious = previous with { Cards = [exhaustedClaude] };
        var exhaustedFallback = QuotaCoordinator.MergeResults([unavailableClaude], exhaustedPrevious, now);
        var fallbackCard = exhaustedFallback.Cards.Single();
        Equal(exhaustedAt, fallbackCard.CapturedAt, "exhausted Claude keeps its original sample time");
        Equal<double?>(null, fallbackCard.Windows.Single(window => window.Label == "5h").UsedPercent, "non-exhausted stale window is hidden");
        Equal<double?>(100, fallbackCard.Windows.Single(window => window.Label == "1w").UsedPercent, "active exhausted window remains visible");

        var resetFallback = QuotaCoordinator.MergeResults([unavailableClaude], exhaustedPrevious, now.AddHours(7));
        Equal(true, resetFallback.Cards.Single().Windows.All(window => window.UsedPercent is null), "exhausted cache clears after reset");

        var expired = QuotaCoordinator.MergeResults([unavailableClaude], merged, now.AddDays(8));
        Equal(true, expired.Cards.Single().Windows.All(window => window.UsedPercent is null), "expired provider quota is not reused");

        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-cache-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            store.SaveCache(merged with
            {
                Cards = merged.Cards
                    .Select(card => card.Provider == ProviderKind.Claude
                        ? card with { CapturedAt = now.AddDays(-8) }
                        : card)
                    .ToArray(),
            });
            var loaded = store.LoadCache(now);
            Equal(1, loaded?.Cards.Count, "expired provider card is filtered from persisted cache");
            Equal(ProviderKind.Codex, loaded!.Cards.Single().Provider, "fresh provider card remains cached");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestProviderExhaustedRefreshCadence()
    {
        var now = DateTimeOffset.Parse("2026-07-28T04:00:00Z");
        var capturedAt = now.AddMinutes(-5);
        var resetAt = now.AddHours(6);
        var exhausted = new QuotaSnapshot(
            [new QuotaCard(
                "claude.account",
                ProviderKind.Claude,
                "Claude",
                "Max",
                "#d97757",
                true,
                [
                    new QuotaWindow("5h", 0, null, TimeSpan.FromHours(5)),
                    new QuotaWindow("1w", 100, resetAt, TimeSpan.FromDays(7)),
                ])
            {
                CapturedAt = capturedAt,
            }],
            [new ProviderHealth(ProviderKind.Claude, true, "Claude quota is current.")],
            capturedAt);

        Equal(true, QuotaCoordinator.ShouldDeferProviderRefresh(exhausted, ProviderKind.Claude, now), "recent exhausted Claude sample defers polling");
        Equal(false, QuotaCoordinator.ShouldDeferProviderRefresh(exhausted, ProviderKind.Claude, capturedAt.AddMinutes(30)), "exhausted sample refreshes every thirty minutes");
        Equal(true, QuotaCoordinator.ShouldDeferProviderRefresh(exhausted, ProviderKind.Claude, now, now.AddMinutes(-5)), "failed attempt starts a new cooldown");

        var nearReset = exhausted with
        {
            Cards =
            [
                exhausted.Cards.Single() with
                {
                    Windows =
                    [
                        new QuotaWindow("5h", 0, null, TimeSpan.FromHours(5)),
                        new QuotaWindow("1w", 100, now.AddMinutes(2), TimeSpan.FromDays(7)),
                    ],
                },
            ],
        };
        Equal(false, QuotaCoordinator.ShouldDeferProviderRefresh(nearReset, ProviderKind.Claude, now.AddMinutes(2)), "reset bypasses the cooldown");

        var available = exhausted with
        {
            Cards =
            [
                exhausted.Cards.Single() with
                {
                    Windows =
                    [
                        new QuotaWindow("5h", 0, null, TimeSpan.FromHours(5)),
                        new QuotaWindow("1w", 99, resetAt, TimeSpan.FromDays(7)),
                    ],
                },
            ],
        };
        Equal(false, QuotaCoordinator.ShouldDeferProviderRefresh(available, ProviderKind.Claude, now), "remaining quota keeps the configured cadence");

        var exhaustedCodexCard = exhausted.Cards.Single() with
        {
            Key = "codex.account",
            Provider = ProviderKind.Codex,
            Label = "Codex",
        };
        var mixed = exhausted with
        {
            Cards =
            [
                exhausted.Cards.Single(),
                exhaustedCodexCard with
                {
                    Windows =
                    [
                        new QuotaWindow("5h", 20, now.AddHours(4), TimeSpan.FromHours(5)),
                        new QuotaWindow("7d", 30, resetAt, TimeSpan.FromDays(7)),
                    ],
                },
            ],
            Health =
            [
                exhausted.Health.Single(),
                new ProviderHealth(ProviderKind.Codex, true, "Codex quota is current."),
            ],
        };
        Equal(true, QuotaCoordinator.ShouldDeferProviderRefresh(mixed, ProviderKind.Claude, now), "exhausted Claude remains on the slow cadence");
        Equal(false, QuotaCoordinator.ShouldDeferProviderRefresh(mixed, ProviderKind.Codex, now), "available Codex remains on the normal cadence");

        var bothExhausted = mixed with { Cards = [exhausted.Cards.Single(), exhaustedCodexCard] };
        Equal(true, QuotaCoordinator.ShouldDeferProviderRefresh(bothExhausted, ProviderKind.Claude, now), "exhausted Claude defers when both are exhausted");
        Equal(true, QuotaCoordinator.ShouldDeferProviderRefresh(bothExhausted, ProviderKind.Codex, now), "exhausted Codex defers when both are exhausted");
        var withResetCards = bothExhausted with { CodexAccounts = [new CodexAccountQuota("acct", exhaustedCodexCard.Windows) { ResetCreditsAvailable = 2 }] };
        Equal(false, QuotaCoordinator.ShouldDeferProviderRefresh(withResetCards, ProviderKind.Codex, now), "exhausted Codex with reset cards keeps the normal cadence");
        Equal(true, QuotaCoordinator.ShouldDeferProviderRefresh(withResetCards, ProviderKind.Claude, now), "Codex reset cards do not change Claude's cadence");

        var secondCodexAccount = exhaustedCodexCard with
        {
            Key = "codex.second",
            Active = false,
            Windows = [new QuotaWindow("7d", 40, resetAt, TimeSpan.FromDays(7))],
        };
        var oneCodexAccountAvailable = mixed with { Cards = [exhaustedCodexCard, secondCodexAccount] };
        Equal(false, QuotaCoordinator.ShouldDeferProviderRefresh(oneCodexAccountAvailable, ProviderKind.Codex, now), "one available Codex account keeps polling at the normal cadence");
    }

    static void TestQuotaPaceEstimate()
    {
        var baselineAt = DateTimeOffset.Parse("2026-07-31T04:00:00Z");
        var latestAt = baselineAt.AddHours(1);
        var resetAt = baselineAt.AddHours(10);
        var tracker = new QuotaPaceTracker();
        var baseline = PaceSnapshot(
            baselineAt,
            [
                PaceCard("codex.first", "Codex · 1", 20, resetAt, baselineAt),
            ]);

        Equal(true, tracker.Observe(baseline, baselineAt), "first live quota sample is recorded");
        Equal(
            QuotaPaceStatus.Learning,
            tracker.Estimate(baseline.Cards.Single(), baseline.Cards.Single().Windows.Single(), baselineAt, 5).Status,
            "one sample cannot produce a pace");

        var latest = PaceSnapshot(
            latestAt,
            [
                PaceCard("codex.first", "Codex · 1", 30, resetAt, latestAt),
                PaceCard("codex.second", "Codex · 2", 42, resetAt, latestAt, active: false),
            ]);
        Equal(true, tracker.Observe(latest, latestAt), "new account samples are recorded independently");

        var firstCard = latest.Cards[0];
        var estimate = tracker.Estimate(firstCard, firstCard.Windows.Single(), latestAt, 5);
        Equal(QuotaPaceStatus.ProjectedExhaustion, estimate.Status, "positive pace projects exhaustion before reset");
        Equal<double?>(10, estimate.Recent?.PercentPerHour, "pace is percentage-point delta per hour");
        Equal<TimeSpan?>(TimeSpan.FromHours(1), estimate.ObservedSpan, "pace exposes the actual observed span");
        Equal<DateTimeOffset?>(baselineAt.AddHours(8), estimate.Recent?.ProjectedExhaustedAt, "ETA starts from the latest sample");
        Equal(QuotaTrendConfidence.Stable, estimate.Recent?.Confidence, "one-hour trend is stable");

        var secondCard = latest.Cards[1];
        Equal(
            QuotaPaceStatus.Learning,
            tracker.Estimate(secondCard, secondCard.Windows.Single(), latestAt, 5).Status,
            "a second Codex account cannot borrow the first account baseline");

        var slowTracker = new QuotaPaceTracker();
        var slowBaseline = PaceSnapshot(
            baselineAt,
            [PaceCard("codex.slow", "Codex", 20, latestAt.AddHours(2), baselineAt)]);
        var slowLatest = PaceSnapshot(
            latestAt,
            [PaceCard("codex.slow", "Codex", 24, latestAt.AddHours(2), latestAt)]);
        slowTracker.Observe(slowBaseline, baselineAt);
        slowTracker.Observe(slowLatest, latestAt);
        var slowCard = slowLatest.Cards.Single();
        var slowEstimate = slowTracker.Estimate(slowCard, slowCard.Windows.Single(), latestAt, 5);
        Equal(
            QuotaPaceStatus.ResetsBeforeExhaustion,
            slowEstimate.Status,
            "reset-first projection does not claim exhaustion");
        Equal(
            "重置约剩 68%",
            NativeText.For("zh-CN").QuotaPace(slowEstimate, latestAt, slowCard.Windows.Single().ResetsAt).Right,
            "recent observed consumption projects the unused quota at reset");
        var slowCycleEstimate = new QuotaPaceTracker().Estimate(slowCard, slowCard.Windows.Single(), latestAt, 5);
        Equal(
            ("Cycle avg · 8.0%/h", "~60% at reset"),
            NativeText.For("en").QuotaPace(slowCycleEstimate, latestAt, slowCard.Windows.Single().ResetsAt),
            "cycle fallback reports its own rate and remaining quota without borrowing the recent trend");

        var quietTracker = new QuotaPaceTracker();
        quietTracker.Observe(
            PaceSnapshot(baselineAt, [PaceCard("codex.quiet", "Codex", 20, resetAt, baselineAt)]),
            baselineAt);
        var quietLatest = PaceSnapshot(
            latestAt,
            [PaceCard("codex.quiet", "Codex", 20.4, resetAt, latestAt)]);
        quietTracker.Observe(quietLatest, latestAt);
        Equal(
            QuotaPaceStatus.NoMeaningfulConsumption,
            quietTracker.Estimate(quietLatest.Cards.Single(), quietLatest.Cards.Single().Windows.Single(), latestAt, 5).Status,
            "sub-half-point movement is treated as provider rounding noise");

        var aliasCard = PaceCard("codex.alias", "Codex", 10, resetAt, latestAt);
        var weekly = aliasCard.Windows.Single() with { Label = "1w", Duration = TimeSpan.FromDays(7) };
        Equal(
            QuotaPaceTracker.SeriesKey(aliasCard, weekly),
            QuotaPaceTracker.SeriesKey(aliasCard, weekly with { Label = "week" }),
            "weekly aliases share one series");
        Equal(
            false,
            string.Equals(
                QuotaPaceTracker.SeriesKey(aliasCard, weekly),
                QuotaPaceTracker.SeriesKey(aliasCard, weekly with { Label = "Fable" }),
                StringComparison.Ordinal),
            "Fable stays separate from the general weekly window");

        foreach (var (span, expectedStatus) in new[]
                 {
                     (TimeSpan.FromMinutes(44), QuotaPaceStatus.ResetsBeforeExhaustion),
                     (TimeSpan.FromMinutes(45), QuotaPaceStatus.ResetsBeforeExhaustion),
                     (TimeSpan.FromMinutes(75), QuotaPaceStatus.ResetsBeforeExhaustion),
                     (TimeSpan.FromMinutes(76), QuotaPaceStatus.ResetsBeforeExhaustion),
                 })
        {
            var boundaryTracker = new QuotaPaceTracker();
            boundaryTracker.Observe(
                PaceSnapshot(baselineAt, [PaceCard("codex.boundary", "Codex", 10, resetAt, baselineAt)]),
                baselineAt);
            var boundaryLatest = PaceSnapshot(
                baselineAt + span,
                [PaceCard(
                    "codex.boundary",
                    "Codex",
                    10 + span.TotalHours * 6,
                    resetAt,
                    baselineAt + span)]);
            boundaryTracker.Observe(boundaryLatest, baselineAt + span);
            Equal(
                expectedStatus,
                boundaryTracker.Estimate(
                    boundaryLatest.Cards.Single(),
                    boundaryLatest.Cards.Single().Windows.Single(),
                    baselineAt + span,
                    5).Status,
                $"{span.TotalMinutes:0}-minute baseline boundary");
        }
    }

    static void TestQuotaPaceWeightedDailyTrend()
    {
        var now = DateTimeOffset.Parse("2026-08-02T12:00:00Z");
        var resetAt = now.AddDays(5);

        (QuotaPaceEstimate Estimate, QuotaRateHistory History) Estimate(
            string key,
            int hours,
            Func<int, double> usedAtHour)
        {
            var tracker = new QuotaPaceTracker();
            QuotaCard? latestCard = null;
            for (var hour = 0; hour <= hours; hour++)
            {
                var capturedAt = now.AddHours(hour - hours);
                latestCard = PaceCard(key, "Codex", usedAtHour(hour), resetAt, capturedAt) with
                {
                    Windows = [new QuotaWindow("7d", usedAtHour(hour), resetAt, TimeSpan.FromDays(7))],
                };
                tracker.Observe(PaceSnapshot(capturedAt, [latestCard]), capturedAt);
            }

            return (
                tracker.Estimate(latestCard!, latestCard!.Windows.Single(), now, 5),
                tracker.Export(now));
        }

        var stable = Estimate("codex.daily-stable", 24, hour => 20 + hour);
        Equal(TimeSpan.FromHours(24), stable.Estimate.ObservedSpan, "daily trend uses the rolling 24-hour baseline");
        Equal(1d, Math.Round(stable.Estimate.Recent!.PercentPerHour, 3), "matching one-hour and daily rates stay unchanged");

        var accelerating = Estimate(
            "codex.daily-fast",
            24,
            hour => hour < 24 ? 20 + hour : 47);
        Equal(
            2.706d,
            Math.Round(accelerating.Estimate.Recent!.PercentPerHour, 3),
            "recent acceleration receives the larger fifty-five-percent weight");
        Equal(
            now.AddHours(53 / 2.70625d),
            accelerating.Estimate.Recent.ProjectedExhaustedAt,
            "weighted daily rate drives the exhaustion ETA");

        var slowing = Estimate(
            "codex.daily-slow",
            24,
            hour => hour < 24 ? 20 + hour : 43);
        Equal(
            .767d,
            Math.Round(slowing.Estimate.Recent!.PercentPerHour, 3),
            "one quiet hour only receives the smaller twenty-percent weight");

        QuotaPaceEstimate EstimateShortBurst(
            string key,
            params (TimeSpan BeforeLatest, double Used)[] tail)
        {
            var tracker = new QuotaPaceTracker();
            for (var hour = 0; hour <= 22; hour++)
            {
                var capturedAt = now.AddHours(hour - 24);
                var card = PaceCard(key, "Codex", 20 + hour, resetAt, capturedAt) with
                {
                    Windows = [new QuotaWindow("7d", 20 + hour, resetAt, TimeSpan.FromDays(7))],
                };
                tracker.Observe(PaceSnapshot(capturedAt, [card]), capturedAt);
            }

            QuotaCard? latest = null;
            foreach (var sample in tail.OrderByDescending(sample => sample.BeforeLatest))
            {
                var capturedAt = now - sample.BeforeLatest;
                latest = PaceCard(key, "Codex", sample.Used, resetAt, capturedAt) with
                {
                    Windows = [new QuotaWindow("7d", sample.Used, resetAt, TimeSpan.FromDays(7))],
                };
                tracker.Observe(PaceSnapshot(capturedAt, [latest]), capturedAt);
            }

            return tracker.Estimate(latest!, latest!.Windows.Single(), now, 5);
        }

        var thirtyMinuteBurst = EstimateShortBurst(
            "codex.daily-thirty-minute-burst",
            (TimeSpan.FromMinutes(30), 42),
            (TimeSpan.FromMinutes(15), 43),
            (TimeSpan.Zero, 44));
        Equal(
            2.35d,
            Math.Round(thirtyMinuteBurst.Recent!.PercentPerHour, 3),
            "a qualified thirty-minute acceleration adjusts the daily baseline with normal confidence");
        Equal(
            now.AddHours(56 / 2.35d),
            thirtyMinuteBurst.Recent.ProjectedExhaustedAt,
            "the accelerated account-level quota delta tightens the ETA");
        Equal(
            TimeSpan.FromHours(24),
            thirtyMinuteBurst.ObservedSpan,
            "a responsive correction keeps the stable daily anchor as its disclosed evidence span");
        Equal(
            QuotaTrendConfidence.Stable,
            thirtyMinuteBurst.Recent.Confidence,
            "a responsive correction does not replace the stable baseline confidence");

        var fifteenMinuteBurst = EstimateShortBurst(
            "codex.daily-fifteen-minute-burst",
            (TimeSpan.FromMinutes(15), 42),
            (TimeSpan.FromMinutes(7.5), 43),
            (TimeSpan.Zero, 44));
        Equal(
            3.45d,
            Math.Round(fifteenMinuteBurst.Recent!.PercentPerHour, 3),
            "a qualified fifteen-minute acceleration has a smaller provisional influence");

        var bootstrapBurst = EstimateShortBurst(
            "codex.daily-bootstrap-burst",
            (TimeSpan.FromMinutes(6), 42),
            (TimeSpan.Zero, 43));
        Equal(
            4.123d,
            Math.Round(bootstrapBurst.Recent!.PercentPerHour, 3),
            "a five-to-twelve-minute two-point burst fills the gap before the fifteen-minute window matures");

        Equal(
            TimeSpan.FromMinutes(12),
            QuotaPaceTracker.ResponsiveFallbackMaximumSpan,
            "the responsive two-point fallback has an explicit upper boundary");
        var boundaryBurst = EstimateShortBurst(
            "codex.daily-bootstrap-twelve-minute-boundary",
            (TimeSpan.FromMinutes(12), 42),
            (TimeSpan.Zero, 43));
        Equal(
            2.373d,
            Math.Round(boundaryBurst.Recent!.PercentPerHour, 3),
            "a two-point burst at twelve minutes still adjusts the stable baseline");
        var outsideBoundaryBurst = EstimateShortBurst(
            "codex.daily-bootstrap-thirteen-minute-boundary",
            (TimeSpan.FromMinutes(13), 42),
            (TimeSpan.Zero, 43));
        Equal(
            .958d,
            Math.Round(outsideBoundaryBurst.Recent!.PercentPerHour, 3),
            "a two-point sample older than twelve minutes cannot masquerade as current acceleration");

        var thirtyMinuteSlowdown = EstimateShortBurst(
            "codex.daily-thirty-minute-slowdown",
            (TimeSpan.FromMinutes(30), 42),
            (TimeSpan.FromMinutes(15), 42.1),
            (TimeSpan.Zero, 42.2));
        Equal(
            .846d,
            Math.Round(thirtyMinuteSlowdown.Recent!.PercentPerHour, 3),
            "a normal-confidence slowdown releases more cautiously than acceleration attacks");

        var quietHourWithThirtyMinuteBurst = EstimateShortBurst(
            "codex.daily-quiet-hour-fast-thirty",
            (TimeSpan.FromHours(1), 44.4),
            (TimeSpan.FromMinutes(30), 43),
            (TimeSpan.FromMinutes(15), 43.5),
            (TimeSpan.Zero, 44));
        Equal(
            1.45d,
            Math.Round(quietHourWithThirtyMinuteBurst.Recent!.PercentPerHour, 3),
            "a non-meaningful one-hour window cannot mask a qualified thirty-minute acceleration");

        var sixHour = Estimate("codex.six-hour", 6, hour => 30 + hour);
        Equal(TimeSpan.FromHours(6), sixHour.Estimate.ObservedSpan, "six-hour trend is the long-window fallback");
        Equal(1d, Math.Round(sixHour.Estimate.Recent!.PercentPerHour, 3), "six-hour fallback preserves its average rate");

        var highCadenceSamples = Enumerable.Range(0, 1_561)
            .Select(minute => new QuotaRateSample(
                "codex.one-minute-refresh",
                "7d",
                TimeSpan.FromDays(7).Ticks,
                now.AddHours(-26).AddMinutes(minute),
                10 + minute * .01,
                resetAt,
                QuotaRateSampleSource.Live))
            .ToList();
        var highCadenceTracker = new QuotaPaceTracker(
            new QuotaRateHistory { Samples = highCadenceSamples });
        highCadenceTracker.Export(now);
        var highCadenceCard = PaceCard(
            "codex.one-minute-refresh",
            "Codex",
            25.6,
            resetAt,
            now) with
        {
            Windows = [new QuotaWindow("7d", 25.6, resetAt, TimeSpan.FromDays(7))],
        };
        var highCadence = highCadenceTracker.Estimate(
            highCadenceCard,
            highCadenceCard.Windows.Single(),
            now,
            1);
        Equal(
            TimeSpan.FromHours(24),
            highCadence.ObservedSpan,
            "one-minute refresh history retains the full daily baseline");
        Equal(
            .6d,
            Math.Round(highCadence.Recent!.PercentPerHour, 3),
            "one-minute refresh keeps the stable twenty-four-hour rate");

        var claudeHistory = new QuotaRateHistory
        {
            Samples = accelerating.History.Samples
                .Select(sample => sample with { CardKey = "claude.account" })
                .ToList(),
        };
        var restored = new QuotaPaceTracker(claudeHistory);
        var claude = new QuotaCard(
            "claude.account",
            ProviderKind.Claude,
            "Claude",
            "Max",
            "#d97757",
            true,
            [new QuotaWindow("7d", 47, resetAt, TimeSpan.FromDays(7))])
        {
            CapturedAt = now,
        };
        Equal(
            2.706d,
            Math.Round(restored.Estimate(claude, claude.Windows.Single(), now, 5).Recent!.PercentPerHour, 3),
            "persisted live history restores the same Claude trend without a provider-specific importer");
    }

    static void TestQuotaCyclePace()
    {
        var now = DateTimeOffset.Parse("2026-07-31T12:00:00Z");
        var resetAt = now.AddHours(2);
        var card = PaceCard("codex.cycle", "Codex", 70, resetAt, now);
        var tracker = new QuotaPaceTracker();
        var estimate = tracker.Estimate(card, card.Windows.Single(), now, 5);

        Equal(QuotaPaceStatus.ProjectedExhaustion, estimate.Status, "cycle pace is available without history");
        Equal(60d, estimate.Cycle?.ExpectedUsedPercent, "cycle expected usage follows elapsed fraction");
        Equal(10d, estimate.Cycle?.DeltaPercent, "cycle budget delta");
        Equal(23.333d, Math.Round(estimate.Cycle!.PercentPerHour!.Value, 3), "cycle average rate");
        Equal(
            now.AddHours(30d / (70d / 3d)),
            estimate.Cycle.ProjectedExhaustedAt,
            "cycle ETA starts at the current capture");
        Equal(false, estimate.Cycle.ResetsBeforeExhaustion, "cycle projection exhausts before reset");
        Equal(.643d, Math.Round(estimate.Cycle.SafeSpeedMultiplier!.Value, 3), "safe speed multiplier");
        Equal<QuotaRecentTrend?>(null, estimate.Recent, "cycle pace does not pretend to be a recent trend");

        var early = PaceCard("codex.early", "Codex", 1, now.AddHours(4).AddMinutes(55), now);
        var earlyEstimate = tracker.Estimate(early, early.Windows.Single(), now, 5);
        Equal(QuotaPaceStatus.Learning, earlyEstimate.Status, "first three percent of a cycle avoids unstable ETA");
        Equal(true, earlyEstimate.Cycle is not null, "early cycle still exposes budget position");
        Equal<double?>(null, earlyEstimate.Cycle?.PercentPerHour, "early cycle hides unstable average rate");

        var zero = PaceCard("codex.zero", "Codex", 0, resetAt, now);
        Equal<double?>(
            null,
            tracker.Estimate(zero, zero.Windows.Single(), now, 5).Cycle?.PercentPerHour,
            "zero usage has no exhaustion projection");

        var provisionalTracker = new QuotaPaceTracker();
        var provisionalReset = now.AddHours(5);
        foreach (var (minutes, used) in new[] { (0, 20d), (6, 20.8d), (15, 22d) })
        {
            var capturedAt = now.AddMinutes(minutes);
            provisionalTracker.Observe(
                PaceSnapshot(capturedAt, [PaceCard("codex.short", "Codex", used, provisionalReset, capturedAt)]),
                capturedAt);
        }
        var provisionalCard = PaceCard("codex.short", "Codex", 22, provisionalReset, now.AddMinutes(15));
        var provisional = provisionalTracker.Estimate(
            provisionalCard,
            provisionalCard.Windows.Single(),
            now.AddMinutes(15),
            5);
        Equal(QuotaTrendConfidence.Provisional, provisional.Recent?.Confidence, "15-minute trend is provisional");
        Equal(8d, Math.Round(provisional.Recent!.PercentPerHour, 3), "short trend uses regression");

        var normalTracker = new QuotaPaceTracker();
        foreach (var (minutes, used) in new[] { (0, 20d), (15, 21.5d), (30, 23d) })
        {
            var capturedAt = now.AddMinutes(minutes);
            normalTracker.Observe(
                PaceSnapshot(capturedAt, [PaceCard("codex.normal", "Codex", used, provisionalReset, capturedAt)]),
                capturedAt);
        }
        var normalCard = PaceCard("codex.normal", "Codex", 23, provisionalReset, now.AddMinutes(30));
        var normal = normalTracker.Estimate(normalCard, normalCard.Windows.Single(), now.AddMinutes(30), 5);
        Equal(QuotaTrendConfidence.Normal, normal.Recent?.Confidence, "30-minute trend is normal confidence");
        Equal(6d, Math.Round(normal.Recent!.PercentPerHour, 3), "30-minute regression rate");
    }

    static void TestQuotaPaceGuards()
    {
        var baselineAt = DateTimeOffset.Parse("2026-07-31T04:00:00Z");
        var latestAt = baselineAt.AddHours(1);
        var resetAt = baselineAt.AddHours(5);
        var tracker = new QuotaPaceTracker();
        tracker.Observe(
            PaceSnapshot(baselineAt, [PaceCard("codex.reset", "Codex", 70, resetAt, baselineAt)]),
            baselineAt);
        var resetLatest = PaceSnapshot(
            latestAt,
            [PaceCard("codex.reset", "Codex", 5, resetAt.AddHours(5), latestAt)]);
        tracker.Observe(resetLatest, latestAt);
        Equal(
            QuotaPaceStatus.Learning,
            tracker.Estimate(resetLatest.Cards.Single(), resetLatest.Cards.Single().Windows.Single(), latestAt, 5).Status,
            "a reset starts a fresh learning period");
        Equal(1, tracker.Export(latestAt).Samples.Count, "old-cycle samples are removed");
        Equal(false, tracker.Observe(resetLatest, latestAt), "duplicate capturedAt is ignored");

        var futureCapturedAt = latestAt.AddMinutes(2);
        var futureCard = PaceCard(
            "codex.future",
            "Codex",
            40,
            futureCapturedAt.AddHours(4),
            futureCapturedAt);
        var futureEstimate = new QuotaPaceTracker().Estimate(
            futureCard,
            futureCard.Windows.Single(),
            latestAt,
            5);
        Equal(
            QuotaPaceStatus.WaitingForFreshData,
            futureEstimate.Status,
            "a future capture waits for a trustworthy provider timestamp");
        Equal<QuotaCyclePace?>(
            null,
            futureEstimate.Cycle,
            "a future capture cannot leak a cycle-derived ETA");

        var staleTracker = new QuotaPaceTracker();
        var oldWithoutHistory = PaceSnapshot(
            baselineAt,
            [PaceCard("codex.old", "Codex", 10, resetAt, baselineAt)]);
        Equal(
            QuotaPaceStatus.WaitingForFreshData,
            staleTracker.Estimate(
                oldWithoutHistory.Cards.Single(),
                oldWithoutHistory.Cards.Single().Windows.Single(),
                latestAt,
                5).Status,
            "an old card does not claim to be learning");
        staleTracker.Observe(
            PaceSnapshot(baselineAt, [PaceCard("codex.stale", "Codex", 10, resetAt, baselineAt)]),
            baselineAt);
        var staleLatest = PaceSnapshot(
            latestAt,
            [PaceCard("codex.stale", "Codex", 20, resetAt, latestAt)]);
        staleTracker.Observe(staleLatest, latestAt);
        Equal(
            QuotaPaceStatus.ResetsBeforeExhaustion,
            staleTracker.Estimate(
                staleLatest.Cards.Single(),
                staleLatest.Cards.Single().Windows.Single(),
                latestAt.AddMinutes(16),
                5).Status,
            "a recent cached estimate keeps a labeled fallback projection");
        Equal(
            QuotaPaceStatus.WaitingForFreshData,
            staleTracker.Estimate(
                staleLatest.Cards.Single(),
                staleLatest.Cards.Single().Windows.Single(),
                latestAt.AddHours(2).AddMinutes(1),
                5).Status,
            "fallback expires after two hours");

        var claudeTracker = new QuotaPaceTracker();
        var claudeFirstAt = DateTimeOffset.Parse("2026-08-02T18:10:59+08:00");
        var claudeLatestAt = DateTimeOffset.Parse("2026-08-02T18:45:02+08:00");
        var claudeReset = DateTimeOffset.Parse("2026-08-02T22:40:00+08:00");
        var claudeFirst = PaceSnapshot(
            claudeFirstAt,
            [PaceCard("claude.account", "Claude", 1, claudeReset, claudeFirstAt)]);
        var claudeLatest = PaceSnapshot(
            claudeLatestAt,
            [PaceCard("claude.account", "Claude", 1, claudeReset, claudeLatestAt)]);
        claudeTracker.Observe(claudeFirst, claudeFirstAt);
        claudeTracker.Observe(claudeLatest, claudeLatestAt);
        var claudeFallback = claudeTracker.Estimate(
            claudeLatest.Cards.Single(),
            claudeLatest.Cards.Single().Windows.Single(),
            claudeLatestAt.AddMinutes(25),
            5);
        Equal(
            QuotaPaceStatus.ResetsBeforeExhaustion,
            claudeFallback.Status,
            "rounded Claude samples fall back to the current-cycle estimate");
        Equal<double?>(
            .923,
            Math.Round(claudeFallback.Cycle!.PercentPerHour!.Value, 3),
            "Claude fallback uses elapsed cycle consumption");
        Equal<QuotaRecentTrend?>(null, claudeFallback.Recent, "flat rounded samples do not invent a recent trend");

        var cachedTracker = new QuotaPaceTracker();
        var cached = PaceSnapshot(
            latestAt,
            [PaceCard("codex.cached", "Codex", 40, resetAt, baselineAt)],
            ProviderHealthCode.Cached);
        Equal(false, cachedTracker.Observe(cached, latestAt), "cached provider data is not sampled");
        Equal(0, cachedTracker.Export(latestAt).Samples.Count, "cached sample leaves history empty");
        var oldLive = PaceSnapshot(
            latestAt,
            [PaceCard("codex.old-live", "Codex", 40, resetAt, baselineAt)]);
        Equal(false, cachedTracker.Observe(oldLive, latestAt), "old card data is not sampled even with current provider health");

        var claudeBlocked = new QuotaCard(
            "claude.account",
            ProviderKind.Claude,
            "Claude",
            "Max",
            "#d97757",
            true,
            [
                new QuotaWindow("5h", 0, null, TimeSpan.FromHours(5)),
                new QuotaWindow("1w", 100, latestAt.AddHours(4), TimeSpan.FromDays(7)),
            ])
        {
            CapturedAt = latestAt,
        };
        Equal(
            QuotaPaceStatus.WeeklyBlocked,
            cachedTracker.Estimate(claudeBlocked, claudeBlocked.Windows[0], latestAt, 5).Status,
            "weekly-blocked Claude five-hour quota has no pace");
        Equal(
            QuotaPaceStatus.Exhausted,
            cachedTracker.Estimate(claudeBlocked, claudeBlocked.Windows[1], latestAt, 5).Status,
            "fully consumed quota is exhausted instead of projected");
    }

    static void TestQuotaPaceForecastExpiry()
    {
        var now = DateTimeOffset.Parse("2026-10-27T08:00:00Z");
        var tracker = new QuotaPaceTracker();
        var futureFull = PaceCard("future.full", "Codex", 100, now.AddHours(4), now.AddMinutes(2));
        Equal(QuotaPaceStatus.WaitingForFreshData, tracker.Estimate(futureFull, futureFull.Windows.Single(), now, 5).Status,
            "a future timestamp cannot establish exhaustion even at 100 percent");
        var oldFull = PaceCard("old.full", "Codex", 100, now.AddMinutes(-1), now.AddHours(-1));
        Equal(QuotaPaceStatus.WaitingForFreshData, tracker.Estimate(oldFull, oldFull.Windows.Single(), now, 5).Status,
            "an exhausted prior window waits for a fresh sample after reset");
        var almostReset = PaceCard("reset.display", "Codex", 1, now.AddMinutes(1), now);
        var estimate = tracker.Estimate(almostReset, almostReset.Windows.Single(), now, 5);
        Equal(QuotaPaceStatus.ResetsBeforeExhaustion, estimate.Status, "the pre-reset prediction still uses the measured cycle");
        Equal(QuotaPaceStatus.WaitingForFreshData, estimate.ForDisplay(now.AddMinutes(1)).Status,
            "an already-rendered forecast expires at reset without another API response");
        Equal(string.Empty, NativeText.For("zh-CN").QuotaPace(estimate, now.AddMinutes(2)).Right,
            "an expired forecast cannot keep claiming that quota lasts until reset");
        var normal = PaceCard("data.expiry", "Codex", 40, now.AddHours(4), now);
        var normalEstimate = tracker.Estimate(normal, normal.Windows.Single(), now, 5);
        Equal(QuotaPaceStatus.WaitingForFreshData, normalEstimate.ForDisplay(now.AddHours(2).AddSeconds(1)).Status,
            "an old estimate expires when the maximum fallback observation age is exceeded");
        var full = PaceCard("full.waiting", "Codex", 100, now.AddHours(4), now);
        Equal(QuotaPaceStatus.Exhausted, tracker.Estimate(full, full.Windows.Single(), now, 5).ForDisplay(now.AddHours(3)).Status,
            "known full quota remains exhausted until its known reset while refresh is deferred");
    }

    static void TestQuotaPacePersistence()
    {
        var now = DateTimeOffset.Parse("2026-07-31T06:00:00Z");
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-pace-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            Equal(2_048, QuotaPaceTracker.MaximumSamplesPerSeries, "daily history covers one-minute refresh plus rollout headroom");
            Equal(32_768, QuotaPaceTracker.MaximumSamples, "global daily history remains explicitly bounded");
            var samples = Enumerable.Range(0, 2_200)
                .Select(index => new QuotaRateSample(
                    "codex.account",
                    "5h",
                    TimeSpan.FromHours(5).Ticks,
                    now.AddHours(-25).AddSeconds(index * 40),
                    index % 101,
                    now.AddHours(4)))
                .ToList();
            var tracker = new QuotaPaceTracker(new QuotaRateHistory { Samples = samples });
            Equal(2_048, tracker.SampleCount, "constructor immediately enforces the per-series history bound");
            var bounded = tracker.Export(now);
            Equal(2_048, bounded.Samples.Count, "per-series daily history is bounded");

            var globalSamples = Enumerable.Range(0, 20)
                .SelectMany(series => Enumerable.Range(0, 2_048)
                    .Select(index => new QuotaRateSample(
                        $"codex.{series}",
                        "5h",
                        TimeSpan.FromHours(5).Ticks,
                        now.AddHours(-25).AddSeconds(index * 40),
                        index % 101,
                        now.AddHours(4))))
                .ToList();
            var globallyBoundedTracker = new QuotaPaceTracker(
                new QuotaRateHistory { Samples = globalSamples });
            Equal(32_768, globallyBoundedTracker.SampleCount, "constructor immediately enforces the global history bound");
            var globallyBounded = globallyBoundedTracker.Export(now);
            Equal(32_768, globallyBounded.Samples.Count, "total daily history is bounded");

            store.SaveQuotaRateHistory(bounded);
            var loaded = store.LoadQuotaRateHistory(now);
            Equal(2_048, loaded.Samples.Count, "daily pace history round-trips");
            Equal("codex.account", loaded.Samples[0].CardKey, "pace history keeps only the stable card key");
            Equal(QuotaRateHistory.CurrentSchemaVersion, loaded.SchemaVersion, "pace history saves schema v2");

            store.SaveQuotaRateHistory(new QuotaRateHistory
            {
                Samples =
                [
                    new QuotaRateSample(
                        "codex.imported",
                        "7d",
                        TimeSpan.FromDays(7).Ticks,
                        now.AddMinutes(-30),
                        12,
                        now.AddDays(5),
                        QuotaRateSampleSource.CodexRollout),
                ],
            });
            var importedRoundTrip = store.LoadQuotaRateHistory(now);
            Equal(
                QuotaRateSampleSource.CodexRollout,
                importedRoundTrip.Samples.Single().Source,
                "schema v2 preserves sample provenance");

            File.WriteAllText(
                store.QuotaRateHistoryPath,
                $$"""
                {
                  "schemaVersion": 1,
                  "samples": [
                    {
                      "cardKey": "codex.legacy",
                      "windowLabel": "5h",
                      "durationTicks": {{TimeSpan.FromHours(5).Ticks}},
                      "capturedAt": "{{now.AddMinutes(-20):O}}",
                      "usedPercent": 18,
                      "resetsAt": "{{now.AddHours(4):O}}"
                    }
                  ]
                }
                """);
            var migrated = store.LoadQuotaRateHistory(now);
            Equal(QuotaRateHistory.CurrentSchemaVersion, migrated.SchemaVersion, "schema v1 migrates in memory");
            Equal(QuotaRateSampleSource.Live, migrated.Samples.Single().Source, "schema v1 samples default to live");

            File.WriteAllText(store.QuotaRateHistoryPath, "{\"schemaVersion\":99,\"samples\":[]}");
            Equal(0, store.LoadQuotaRateHistory(now).Samples.Count, "unknown history schema safely starts empty");

            File.WriteAllText(store.QuotaRateHistoryPath, "{invalid");
            var recovered = store.LoadQuotaRateHistory(now);
            Equal(0, recovered.Samples.Count, "corrupt pace history starts empty");
            Equal(true, File.Exists(store.QuotaRateHistoryPath + ".corrupt.bak"), "corrupt pace history is preserved");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestPersistentHistoryIoProtection()
    {
        var now = DateTimeOffset.Parse("2026-08-23T08:00:00Z");
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-history-io-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            var pace = new QuotaRateHistory
            {
                Samples =
                [
                    new(
                        "codex.io",
                        "5h",
                        TimeSpan.FromHours(5).Ticks,
                        now,
                        12,
                        now.AddHours(4)),
                ],
            };
            var tokenIndex = new CodexTokenUsageIndex();
            var quotaTokens = new CodexQuotaTokenHistory();

            store.SaveQuotaRateHistory(pace);
            store.SaveCodexTokenUsageIndex(tokenIndex);
            store.SaveCodexQuotaTokenHistory(quotaTokens);

            VerifyHistoryIoProtection(
                store.QuotaRateHistoryPath,
                () => store.LoadQuotaRateHistory(now),
                () => store.SaveQuotaRateHistory(pace),
                "quota pace history");
            VerifyHistoryIoProtection(
                store.CodexTokenUsageIndexPath,
                () => store.LoadCodexTokenUsageIndex(),
                () => store.SaveCodexTokenUsageIndex(tokenIndex),
                "Codex token usage index");
            VerifyHistoryIoProtection(
                store.CodexQuotaTokenHistoryPath,
                () => store.LoadCodexQuotaTokenHistory(),
                () => store.SaveCodexQuotaTokenHistory(quotaTokens),
                "Codex quota token history");

            var seededIndex = new CodexTokenUsageIndex().WithHistoricalBaseline(10_000, now);
            store.SaveCodexTokenUsageIndex(seededIndex);
            var bootStore = new AppSettingsStore(directory);
            using (new FileStream(store.CodexTokenUsageIndexPath, FileMode.Open, FileAccess.ReadWrite, FileShare.None))
            {
                Equal(false, bootStore.TryLoadCodexTokenUsageIndex(out _), "locked startup ledger must not become a usable empty ledger");
                Equal(false, bootStore.TryLoadCodexTokenUsageIndex(out _), "retries while locked still defer raw-token recomputation");
            }
            Equal(true, bootStore.TryLoadCodexTokenUsageIndex(out var restoredIndex), "startup ledger recovers after its lock is released");
            Equal(10_000L, new CodexTokenUsageReader(restoredIndex).Snapshot(now)?.LocalTokens, "recovery restores the fixed baseline, not the local-only total");
            bootStore.SaveCodexTokenUsageIndex(restoredIndex);
            Equal(10_000L, new AppSettingsStore(directory).LoadCodexTokenUsageIndex().HistoricalBaselineTokens, "recovered baseline survives the next save and restart");

            var firstBackup = Encoding.UTF8.GetBytes("first recovery copy");
            File.WriteAllBytes(store.QuotaRateHistoryPath + ".corrupt.bak", firstBackup);
            File.WriteAllText(store.QuotaRateHistoryPath, "{invalid");
            Equal(0, store.LoadQuotaRateHistory(now).Samples.Count, "corrupt history still falls back safely");
            Equal(
                true,
                firstBackup.SequenceEqual(File.ReadAllBytes(store.QuotaRateHistoryPath + ".corrupt.bak")),
                "an existing corrupt backup is never overwritten");
            File.WriteAllText(store.QuotaRateHistoryPath, "[]");
            Equal(
                0,
                store.LoadQuotaRateHistory(now).Samples.Count,
                "valid JSON with the wrong root shape is treated as corrupt history");
            Equal(
                true,
                firstBackup.SequenceEqual(File.ReadAllBytes(store.QuotaRateHistoryPath + ".corrupt.bak")),
                "wrong-shape JSON does not overwrite the first recovery copy");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void VerifyHistoryIoProtection(
        string path,
        Action load,
        Action save,
        string label)
    {
        var original = File.ReadAllBytes(path);
        using (new FileStream(path, FileMode.Open, FileAccess.ReadWrite, FileShare.None))
        {
            load();
            Equal(false, File.Exists(path + ".corrupt.bak"), $"{label} transient I/O does not create a corrupt backup");
            var blocked = false;
            try
            {
                save();
            }
            catch (IOException)
            {
                blocked = true;
            }
            Equal(true, blocked, $"{label} save is blocked after a transient read failure");
        }

        Equal(true, original.SequenceEqual(File.ReadAllBytes(path)), $"{label} remains byte-for-byte intact");
        load();
        save();
    }

    static void TestBoundedHttpBodyReader()
    {
        using (var exact = new HttpResponseMessage(HttpStatusCode.OK)
               {
                   Content = new ByteArrayContent(new byte[BoundedHttpBodyReader.MaximumBytes]),
               })
        {
            Equal(
                BoundedHttpBodyReader.MaximumBytes,
                BoundedHttpBodyReader.ReadAsync(exact, CancellationToken.None).GetAwaiter().GetResult().Length,
                "the exact HTTP body limit is accepted");
        }

        using (var knownOversize = new HttpResponseMessage(HttpStatusCode.OK)
               {
                   Content = new ByteArrayContent(new byte[BoundedHttpBodyReader.MaximumBytes + 1]),
               })
        {
            var rejected = false;
            try
            {
                BoundedHttpBodyReader.ReadAsync(knownOversize, CancellationToken.None).GetAwaiter().GetResult();
            }
            catch (InvalidDataException)
            {
                rejected = true;
            }
            Equal(true, rejected, "known oversized HTTP bodies are rejected");
        }

        using (var chunkedOversize = new HttpResponseMessage(HttpStatusCode.OK)
               {
                   Content = new UnknownLengthContent(new byte[BoundedHttpBodyReader.MaximumBytes + 1]),
               })
        {
            Equal<long?>(null, chunkedOversize.Content.Headers.ContentLength, "chunked fixture has no content length");
            var rejected = false;
            try
            {
                BoundedHttpBodyReader.ReadAsync(chunkedOversize, CancellationToken.None).GetAwaiter().GetResult();
            }
            catch (InvalidDataException)
            {
                rejected = true;
            }
            Equal(true, rejected, "chunked oversized HTTP bodies are rejected while streaming");
        }

        using var cancelledResponse = new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new UnknownLengthContent(new byte[1]),
        };
        using var cancelled = new CancellationTokenSource();
        cancelled.Cancel();
        var cancellationObserved = false;
        try
        {
            BoundedHttpBodyReader.ReadAsync(cancelledResponse, cancelled.Token).GetAwaiter().GetResult();
        }
        catch (OperationCanceledException)
        {
            cancellationObserved = true;
        }
        Equal(true, cancellationObserved, "HTTP body cancellation propagates");
    }

    static void TestQuotaImportedCompaction()
    {
        var now = DateTimeOffset.Parse("2026-07-31T12:00:00Z");
        var resetAt = now.AddDays(4);
        var card = RolloutCard(
            "codex.dense",
            now,
            new QuotaWindow("7d", 40, resetAt, TimeSpan.FromDays(7)));
        var snapshot = RolloutSnapshot(now, card);
        var tracker = new QuotaPaceTracker();
        tracker.Observe(snapshot, now);
        var imported = Enumerable.Range(0, 2001)
            .Select(index =>
            {
                var fraction = index / 2000d;
                return new QuotaRateSample(
                    card.Key,
                    "7d",
                    TimeSpan.FromDays(7).Ticks,
                    now.AddHours(-2).AddSeconds(TimeSpan.FromHours(2).TotalSeconds * fraction),
                    20 + 20 * fraction,
                    resetAt,
                    QuotaRateSampleSource.CodexRollout);
            })
            .ToArray();

        Equal(true, tracker.MergeImported(imported, now), "dense imported history merges behind a live anchor");
        var retained = tracker.Export(now).Samples
            .Where(sample => sample.CardKey == card.Key)
            .OrderBy(sample => sample.CapturedAt)
            .ToArray();
        Equal(true, retained.Length <= 63, "two-minute compaction stays well below the per-series cap");
        Equal(true, retained.Length >= 60, "two-minute compaction retains enough OLS points");
        Equal(
            true,
            retained[^1].CapturedAt - retained[0].CapturedAt >= TimeSpan.FromMinutes(118),
            "dense imported history keeps the two-hour baseline");
        Equal(1, retained.Count(sample => sample.Source == QuotaRateSampleSource.Live), "live anchor is never compacted");
        Equal(
            QuotaRateSampleSource.Live,
            retained[^1].Source,
            "live anchor remains the current authoritative sample");
        Equal(TimeSpan.FromMinutes(2), QuotaPaceTracker.ImportedSampleInterval, "imported bucket interval");

        var estimate = tracker.Estimate(card, card.Windows.Single(), now, 5);
        Equal(QuotaTrendConfidence.Stable, estimate.Recent?.Confidence, "compacted history produces a stable one-hour trend");
        Equal(10d, Math.Round(estimate.Recent!.PercentPerHour, 1), "compacted OLS preserves the underlying rate");

        var resetVariants = new QuotaPaceTracker(new QuotaRateHistory
        {
            Samples =
            [
                new QuotaRateSample(
                    "codex.reset-buckets",
                    "7d",
                    TimeSpan.FromDays(7).Ticks,
                    now.AddMinutes(-10),
                    10,
                    resetAt,
                    QuotaRateSampleSource.CodexRollout),
                new QuotaRateSample(
                    "codex.reset-buckets",
                    "7d",
                    TimeSpan.FromDays(7).Ticks,
                    now.AddMinutes(-9).AddSeconds(30),
                    1,
                    resetAt.AddDays(7),
                    QuotaRateSampleSource.CodexRollout),
            ],
        }).Export(now);
        Equal(2, resetVariants.Samples.Count, "different reset cycles never share one imported bucket");

        var resetClockDrift = new QuotaPaceTracker(new QuotaRateHistory
        {
            Samples =
            [
                new QuotaRateSample(
                    "codex.reset-drift",
                    "7d",
                    TimeSpan.FromDays(7).Ticks,
                    now.AddMinutes(-10),
                    10,
                    resetAt,
                    QuotaRateSampleSource.CodexRollout),
                new QuotaRateSample(
                    "codex.reset-drift",
                    "7d",
                    TimeSpan.FromDays(7).Ticks,
                    now.AddMinutes(-9).AddSeconds(30),
                    10,
                    resetAt.AddSeconds(1),
                    QuotaRateSampleSource.CodexRollout),
            ],
        }).Export(now);
        Equal(1, resetClockDrift.Samples.Count, "same-cycle reset clock drift shares one imported bucket");
    }

    static void TestClockIntervalCadence()
    {
        Equal(2_000, QuotaApplicationContext.ClockIntervalMs(taskbarMode: true, hoverOpen: false), "idle taskbar samples every 2 s");
        Equal(1_000, QuotaApplicationContext.ClockIntervalMs(taskbarMode: true, hoverOpen: true), "an open hover samples every second");
        Equal(30_000, QuotaApplicationContext.ClockIntervalMs(taskbarMode: false, hoverOpen: true), "outside the taskbar the clock stays slow");
    }

    static void TestQuotaPaceSeriesIdentity()
    {
        var start = DateTimeOffset.Parse("2026-11-12T00:00:00Z");
        var reset = start.AddDays(5);
        QuotaCard Card(string label, double used, DateTimeOffset at) => new(
            "usage:agy", ProviderKind.Codex, "Antigravity", "Pro", "#10a37f", true,
            [new QuotaWindow(label, used, reset, TimeSpan.FromDays(7)) { SeriesId = "Argon · 7d" }]) { CapturedAt = at };
        var tracker = new QuotaPaceTracker();
        Equal(true, tracker.Observe(PaceSnapshot(start, [Card("Argon · 7d", 10, start)]), start), "plain label sample is recorded");
        var later = start.AddHours(2);
        var starred = Card("★ Argon · 7d", 20, later);
        tracker.Observe(PaceSnapshot(later, [starred]), later);
        var history = tracker.Export(later);
        Equal(1, history.Samples.Select(sample => sample.WindowLabel).Distinct().Count(), "starred and plain labels share one persisted series");
        Equal("argon · 7d", history.Samples[0].WindowLabel, "persisted series uses the stable provider label");
        var restored = new QuotaPaceTracker(history);
        Equal(true, restored.Estimate(starred, starred.Windows.Single(), later, 5).Status != QuotaPaceStatus.Learning,
            "restored history still projects the starred window after a restart");
    }

    static QuotaCard PaceCard(
        string key,
        string label,
        double used,
        DateTimeOffset? reset,
        DateTimeOffset capturedAt,
        bool active = true) => new(
        key,
        ProviderKind.Codex,
        label,
        "Pro",
        "#10a37f",
        active,
        [new QuotaWindow("5h", used, reset, TimeSpan.FromHours(5))])
    {
        CapturedAt = capturedAt,
    };

    static QuotaSnapshot PaceSnapshot(
        DateTimeOffset capturedAt,
        IReadOnlyList<QuotaCard> cards,
        ProviderHealthCode healthCode = ProviderHealthCode.Current) => new(
        cards,
        [new ProviderHealth(
            ProviderKind.Codex,
            healthCode == ProviderHealthCode.Current,
            healthCode.ToString(),
            healthCode)],
        capturedAt);
}
