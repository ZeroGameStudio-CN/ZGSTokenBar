using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.PluginSdk;

internal partial class Program
{
    static void TestCodexRolloutQuotaOwnership()
    {
        var now = DateTimeOffset.Parse("2026-07-31T12:00:00Z");
        var firstFiveReset = now.AddHours(3);
        var firstWeekReset = now.AddDays(4);
        var secondFiveReset = now.AddHours(4);
        var secondWeekReset = now.AddDays(5);
        var first = RolloutCard(
            "codex.first",
            now,
            new QuotaWindow("5h", 30, firstFiveReset, TimeSpan.FromHours(5)),
            new QuotaWindow("7d", 40, firstWeekReset, TimeSpan.FromDays(7)));
        var second = RolloutCard(
            "codex.second",
            now,
            new QuotaWindow("5h", 50, secondFiveReset, TimeSpan.FromHours(5)),
            new QuotaWindow("7d", 60, secondWeekReset, TimeSpan.FromDays(7)));
        var snapshot = RolloutSnapshot(now, first, second);
        var events = new[]
        {
            RolloutEvent(now.AddHours(-1), 25, firstFiveReset, 38, firstWeekReset),
            RolloutEvent(now.AddHours(-1), 45, secondFiveReset, 58, secondWeekReset),
            RolloutEvent(now, 30, firstFiveReset, 40, firstWeekReset),
            RolloutEvent(now, 50, secondFiveReset, 60, secondWeekReset),
        };

        var matched = CodexRolloutQuotaImporter.Match(events, snapshot, now);
        Equal(2, matched.AcceptedChains, "two uniquely anchored accounts are imported");
        Equal(8, matched.Samples.Count, "each chain contributes both windows without cross-account mixing");
        Equal(
            4,
            matched.Samples.Count(sample => sample.CardKey == "codex.first"),
            "first account owns only its chain");
        Equal(
            4,
            matched.Samples.Count(sample => sample.CardKey == "codex.second"),
            "second account owns only its chain");

        var unanchoredTracker = new QuotaPaceTracker();
        Equal(false, unanchoredTracker.MergeImported(matched.Samples, now), "imported samples require live anchors");
        Equal(0, unanchoredTracker.Export(now).Samples.Count, "unanchored import persists nothing");

        var tracker = new QuotaPaceTracker();
        tracker.Observe(snapshot, now);
        Equal(true, tracker.MergeImported(matched.Samples, now), "older matched rollout samples merge");
        var merged = tracker.Export(now).Samples;
        Equal(8, merged.Count, "live anchors win timestamp collisions");
        Equal(
            4,
            merged.Count(sample => sample.Source == QuotaRateSampleSource.Live),
            "all current anchors remain live-owned");

        var identicalA = RolloutCard(
            "codex.same-a",
            now,
            new QuotaWindow("5h", 30, firstFiveReset, TimeSpan.FromHours(5)),
            new QuotaWindow("7d", 40, firstWeekReset, TimeSpan.FromDays(7)));
        var identicalB = identicalA with { Key = "codex.same-b", Active = false };
        var ambiguous = CodexRolloutQuotaImporter.Match(
            [events[0], events[2]],
            RolloutSnapshot(now, identicalA, identicalB),
            now);
        Equal(0, ambiguous.Samples.Count, "ambiguous account ownership imports nothing");
        Equal(1, ambiguous.AmbiguousChains, "ambiguous chain is audited");

        var weeklyOnly = RolloutCard(
            "codex.weekly",
            now,
            new QuotaWindow("7d", 11, firstWeekReset, TimeSpan.FromDays(7)));
        var weeklyMatched = CodexRolloutQuotaImporter.Match(
            [
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-30),
                    null,
                    new CodexRolloutRateLimitWindow(10, 10080, firstWeekReset)),
                new CodexRolloutRateLimitEvent(
                    now,
                    null,
                    new CodexRolloutRateLimitWindow(11, 10080, firstWeekReset)),
            ],
            RolloutSnapshot(now, weeklyOnly),
            now);
        Equal(2, weeklyMatched.Samples.Count, "7d-only live cards can own secondary-only chains");

        var weeklyPrimaryMatched = CodexRolloutQuotaImporter.Match(
            [
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-30),
                    new CodexRolloutRateLimitWindow(10, 10080, firstWeekReset),
                    null),
                new CodexRolloutRateLimitEvent(
                    now,
                    new CodexRolloutRateLimitWindow(11, 10080, firstWeekReset),
                    null),
            ],
            RolloutSnapshot(now, weeklyOnly),
            now);
        Equal(2, weeklyPrimaryMatched.Samples.Count, "7d-only chains may occupy the primary rollout lane");

        var swappedLanes = CodexRolloutQuotaImporter.Match(
            [
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-30),
                    new CodexRolloutRateLimitWindow(39, 10080, firstWeekReset),
                    new CodexRolloutRateLimitWindow(29, 300, firstFiveReset)),
                new CodexRolloutRateLimitEvent(
                    now,
                    new CodexRolloutRateLimitWindow(40, 10080, firstWeekReset),
                    new CodexRolloutRateLimitWindow(30, 300, firstFiveReset)),
            ],
            RolloutSnapshot(now, first),
            now);
        Equal(4, swappedLanes.Samples.Count, "rollout lanes are identified by duration and reset, not field position");

        var replayed = CodexRolloutQuotaImporter.Match(
            [
                RolloutEvent(now.AddMinutes(-30), 29, firstFiveReset.AddMinutes(10), 39, firstWeekReset),
                RolloutEvent(now, 30, firstFiveReset.AddMinutes(10), 40, firstWeekReset),
            ],
            RolloutSnapshot(now, first),
            now);
        Equal(0, replayed.Samples.Count, "mismatched reset cycles are rejected");

        var windowJump = CodexRolloutQuotaImporter.Match(
            [
                RolloutEvent(now.AddMinutes(-30), 29, firstFiveReset, 39, firstWeekReset),
                new CodexRolloutRateLimitEvent(
                    now,
                    new CodexRolloutRateLimitWindow(30, 600, firstFiveReset),
                    new CodexRolloutRateLimitWindow(40, 10080, firstWeekReset)),
            ],
            RolloutSnapshot(now, first),
            now);
        Equal(0, windowJump.Samples.Count, "window-duration jumps cannot form an import chain");

        var noReset = RolloutCard(
            "codex.no-reset",
            now,
            new QuotaWindow("5h", 30, null, TimeSpan.FromHours(5)));
        Equal(
            0,
            CodexRolloutQuotaImporter.Match([events[0], events[2]], RolloutSnapshot(now, noReset), now).Samples.Count,
            "missing live reset cannot anchor imported history");

        Equal(true, CodexRolloutQuotaImporter.TryParseLine(RolloutJsonLine(events[0]), out _), "strict rollout line parses");
        Equal(false, CodexRolloutQuotaImporter.TryParseLine("{invalid", out _), "malformed rollout line is ignored");
        Equal(
            false,
            CodexRolloutQuotaImporter.TryParseLine(
                RolloutJsonLine(new CodexRolloutRateLimitEvent(
                    now,
                    new CodexRolloutRateLimitWindow(101, 300, firstFiveReset),
                    null)),
                out _),
            "out-of-range usage is ignored");
        Equal(
            false,
            CodexRolloutQuotaImporter.TryParseLine(
                JsonSerializer.Serialize(new
                {
                    timestamp = now,
                    type = "event_msg",
                    payload = new { type = "token_count", rate_limits = (object?)null },
                }),
                out _),
            "null rate_limits is ignored");
    }

    static void TestCodexJsonlBoundaries()
    {
        var path = Path.GetTempFileName();
        try
        {
            var limit = CodexJsonlReader.MaximumLineBytes;
            var data = "skip\n" + new string('x', limit - 1) + "\r\n" + new string('y', limit + 1) + "\n\n尾";
            File.WriteAllText(path, data, new UTF8Encoding(false));
            var end = new FileInfo(path).Length;
            foreach (var includeFinal in new[] { false, true })
            {
                var lengths = new List<int>();
                var scan = CodexJsonlReader.ReadRange(path, 1, end, discardFirst: true, includeFinal, line =>
                {
                    lengths.Add(line.Length);
                    return true;
                }, CancellationToken.None);
                Check(lengths.SequenceEqual(includeFinal ? new[] { limit - 1, 3 } : [limit - 1]),
                    "A line exactly at the byte limit survives CRLF and block boundaries.");
                Equal(1, scan.OversizedLines, "An oversized line counts once");
                Equal(end - 3, scan.LastCompleteOffset, "The resume offset excludes the unterminated UTF-8 tail");
                Equal(end - 1, scan.BytesRead, "Range accounting starts at the requested byte");
            }
        }
        finally { File.Delete(path); }
    }

    static void TestCodexRolloutBoundedScanner()
    {
        var now = DateTimeOffset.Parse("2026-07-31T12:00:00Z");
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-rollout-scan-{Guid.NewGuid():N}");
        var sessions = Path.Combine(directory, "sessions", "2026", "07", "31");
        Directory.CreateDirectory(sessions);
        try
        {
            var resetAt = now.AddDays(4);
            var weeklyOnly = RolloutCard(
                "codex.weekly",
                now,
                new QuotaWindow("7d", 11, resetAt, TimeSpan.FromDays(7)));
            var firstPath = Path.Combine(sessions, "000.jsonl");
            File.WriteAllLines(
                firstPath,
                [
                    "{invalid",
                    new string('x', CodexRolloutQuotaImporter.MaximumLineBytes + 1),
                    RolloutJsonLine(new CodexRolloutRateLimitEvent(
                        now.AddMinutes(-30),
                        null,
                        new CodexRolloutRateLimitWindow(10, 10080, resetAt))),
                    RolloutJsonLine(new CodexRolloutRateLimitEvent(
                        now,
                        null,
                        new CodexRolloutRateLimitWindow(11, 10080, resetAt))),
                    RolloutJsonLine(new CodexRolloutRateLimitEvent(
                        now,
                        null,
                        new CodexRolloutRateLimitWindow(11, 10080, resetAt))),
                    RolloutJsonLine(new CodexRolloutRateLimitEvent(
                        now.AddMinutes(5),
                        null,
                        new CodexRolloutRateLimitWindow(12, 10080, resetAt))),
                ]);
            for (var index = 1; index < 65; index++)
            {
                File.WriteAllText(Path.Combine(sessions, $"{index:000}.jsonl"), "{invalid}\n");
            }
            foreach (var path in Directory.EnumerateFiles(sessions, "*.jsonl"))
            {
                File.SetLastWriteTimeUtc(path, now.UtcDateTime);
            }

            var result = CodexRolloutQuotaImporter.Import(
                directory,
                RolloutSnapshot(now, weeklyOnly),
                now);
            Equal(64, result.CandidateFiles, "scanner caps candidate files");
            Equal(64, result.ScannedFiles, "scanner opens at most 64 files");
            Equal(2, result.AcceptedEvents, "scanner accepts only strict recent rate-limit events");
            Equal(true, result.ParsedLines >= 5, "duplicate and future lines are parsed before filtering");
            Equal(1, result.AcceptedChains, "bounded scan still finds the unique chain");
            Equal(2, result.Samples.Count, "bounded scan emits the matched weekly samples");
            Equal(1, result.OversizedLines, "oversized JSONL line is skipped");
            Equal(8L * 1024 * 1024, CodexRolloutQuotaImporter.MaximumBytesPerFile, "per-file byte cap");
            Equal(64L * 1024 * 1024, CodexRolloutQuotaImporter.MaximumTotalBytes, "total byte cap");

            var scopedHome = Path.Combine(directory, "cockpit-scoped");
            var scopedSessions = Path.Combine(scopedHome, "sessions");
            Directory.CreateDirectory(scopedSessions);
            var scopedCard = RolloutCard(
                "codex.scoped",
                now,
                new QuotaWindow("7d", 11, resetAt, TimeSpan.FromDays(7)));
            var scopedPath = Path.Combine(scopedSessions, "scoped.jsonl");
            File.WriteAllLines(
                scopedPath,
                [
                    RolloutTokenJsonLine(
                        new CodexRolloutRateLimitEvent(
                            now.AddMinutes(-20),
                            null,
                            new CodexRolloutRateLimitWindow(10, 10080, resetAt)),
                        100),
                    RolloutTokenJsonLine(
                        new CodexRolloutRateLimitEvent(
                            now.AddMinutes(-10),
                            null,
                            new CodexRolloutRateLimitWindow(11, 10080, resetAt)),
                        140),
                ]);
            File.SetLastWriteTimeUtc(scopedPath, now.UtcDateTime);
            var adaptive = CodexRolloutQuotaImporter.Import(
                Path.Combine(directory, "empty-default"),
                [new CockpitCodexRolloutSource("scoped-account", scopedCard.Key, scopedHome)],
                RolloutSnapshot(now, scopedCard),
                now);
            Equal(2, adaptive.Observations.Count, "account-scoped Cockpit sessions feed token fallback");
            Equal(
                true,
                adaptive.Observations.All(observation => observation.CardKey == scopedCard.Key),
                "account-scoped session data cannot attach to another card");

            var nativeCard = scopedCard with { Key = "codex.native" };
            var nativeSnapshot = RolloutSnapshot(now, nativeCard) with
            {
                CodexAccounts =
                [
                    new CodexAccountQuota("scoped-account", nativeCard.Windows, now),
                ],
            };
            var nativeMapped = CodexRolloutQuotaImporter.Import(
                Path.Combine(directory, "empty-default"),
                [new CockpitCodexRolloutSource(
                    "scoped-account",
                    CodexQuotaService.StableCardKey("cockpit:scoped-account"),
                    scopedHome)],
                nativeSnapshot,
                now);
            Equal(2, nativeMapped.Observations.Count, "Cockpit account quota uniquely maps scoped sessions to a native card");
            Equal(
                true,
                nativeMapped.Observations.All(observation => observation.CardKey == nativeCard.Key),
                "native card identity wins after unique account quota matching");

            var ambiguousSnapshot = RolloutSnapshot(
                now,
                nativeCard,
                nativeCard with { Key = "codex.native-duplicate" }) with
            {
                CodexAccounts = nativeSnapshot.CodexAccounts,
            };
            var ambiguous = CodexRolloutQuotaImporter.Import(
                Path.Combine(directory, "empty-default"),
                [new CockpitCodexRolloutSource(
                    "scoped-account",
                    CodexQuotaService.StableCardKey("cockpit:scoped-account"),
                    scopedHome)],
                ambiguousSnapshot,
                now);
            Equal(0, ambiguous.Observations.Count, "ambiguous native card mapping fails closed");

            var staleAccount = nativeSnapshot with
            {
                CodexAccounts =
                [
                    new CodexAccountQuota(
                        "scoped-account",
                        nativeCard.Windows,
                        now.AddMinutes(-5)),
                ],
            };
            var staleMapped = CodexRolloutQuotaImporter.Import(
                Path.Combine(directory, "empty-default"),
                [new CockpitCodexRolloutSource(
                    "scoped-account",
                    CodexQuotaService.StableCardKey("cockpit:scoped-account"),
                    scopedHome)],
                staleAccount,
                now);
            Equal(0, staleMapped.Observations.Count, "stale Cockpit account quota cannot remap scoped sessions");

            var failedAccount = nativeSnapshot with
            {
                CodexAccounts =
                [
                    new CodexAccountQuota("scoped-account", nativeCard.Windows, now, "cached failure"),
                ],
            };
            var failedMapped = CodexRolloutQuotaImporter.Import(
                Path.Combine(directory, "empty-default"),
                [new CockpitCodexRolloutSource(
                    "scoped-account",
                    CodexQuotaService.StableCardKey("cockpit:scoped-account"),
                    scopedHome)],
                failedAccount,
                now);
            Equal(0, failedMapped.Observations.Count, "failed Cockpit account quota cannot remap scoped sessions");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexQuotaTokenTracker()
    {
        var now = DateTimeOffset.Parse("2026-08-21T12:00:00Z");
        var reset = now.AddHours(3);
        var lifetimeTracker = new CodexQuotaTokenTracker();
        lifetimeTracker.Merge(
            [
                TokenObservation("codex.account-a", "5h", TimeSpan.FromHours(5), now.AddMinutes(-10), 10, reset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 1_000),
                TokenObservation("codex.account-a", "7d", TimeSpan.FromDays(7), now.AddMinutes(-9), 20, now.AddDays(6), CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 1_200),
                TokenObservation("codex.account-b", "7d", TimeSpan.FromDays(7), now.AddMinutes(-8), 30, now.AddDays(6), CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 700),
                TokenObservation("codex.account-c", "7d", TimeSpan.FromDays(7), now.AddMinutes(-7), 40, now.AddDays(6), "rollout", 9_999),
            ],
            now);
        Equal(1_900L, lifetimeTracker.GetProfileLifetimeTotal(), "profile lifetime total deduplicates windows and sums accounts");
        Equal<long?>(null, new CodexQuotaTokenTracker().GetProfileLifetimeTotal(), "missing profile lifetime remains unknown");

        var tracker = new CodexQuotaTokenTracker();
        var observations = new[]
        {
            TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-50), 10, reset, "source-a", 100),
            TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-40), 16, reset, "source-a", 160),
            TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-40), 30, reset, "source-a", 160),
            TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-30), 12, reset, "source-a", 20),
            TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-20), 14, reset, "source-a", 40),
        };
        Equal(true, tracker.Merge(observations, now), "token observations merge");
        var current = tracker.GetSummary("codex.token", "7d", TimeSpan.FromDays(7).Ticks);
        Equal(1333L, current!.CurrentCapacityTokens, "current capacity uses positive deltas and observed span");
        Equal(80L, current.CurrentObservedTokens, "current summary exposes source-deduplicated observed tokens");
        Equal(6d, current.CurrentObservedSpanPercent, "current summary exposes the observed percentage span");
        Equal(false, current.CoversCycleStart, "a mid-cycle baseline is not presented as full current-cycle usage");
        Equal<long?>(null, current.CurrentCycleTokens, "mid-cycle observations do not fabricate tokens before the baseline");
        Equal(0, current.CompletedCycleCount, "current cycle does not pollute history");
        Equal(
            false,
            tracker.Observe(
                TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-45), 30, reset, "source-a", 200),
                now),
            "older source observations are ignored");

        var cycleStartTracker = new CodexQuotaTokenTracker();
        cycleStartTracker.Merge(
            [
                TokenObservation(
                    "codex.cycle-start",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-20),
                    0,
                    reset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    1_000_000),
                TokenObservation(
                    "codex.cycle-start",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-10),
                    16,
                    reset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    500_200_000),
            ],
            now);
        var cycleStart = cycleStartTracker.GetSummary(
            "codex.cycle-start",
            "7d",
            TimeSpan.FromDays(7).Ticks)!;
        Equal(499_200_000L, cycleStart.CurrentObservedTokens, "zero-to-sixteen span reports the directly observed token delta");
        Equal(499_200_000L, cycleStart.CurrentCycleTokens, "cycle-start coverage makes the observed delta available as current used tokens");
        Equal(16d, cycleStart.CurrentObservedSpanPercent, "zero-to-sixteen span retains its quota coverage");
        Equal(true, cycleStart.CoversCycleStart, "zero-percent baseline proves current-cycle coverage");
        Equal(3_120_000_000L, cycleStart.CurrentCapacityTokens, "the same sixteen-percent delta normalizes to one hundred percent");

        var migrated = new CodexQuotaTokenTracker();
        migrated.Merge(
            [
                TokenObservation("codex.migration", "7d", TimeSpan.FromDays(7), now.AddMinutes(-20), 10, reset, "rollout", 100),
                TokenObservation("codex.migration", "7d", TimeSpan.FromDays(7), now.AddMinutes(-10), 16, reset, "rollout", 160),
            ],
            now);
        migrated.Merge(
            [
                TokenObservation(
                    "codex.migration",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-5),
                    18,
                    reset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    1_000),
            ],
            now);
        var migratedSummary = migrated.GetSummary("codex.migration", "7d", TimeSpan.FromDays(7).Ticks);
        Equal<long?>(null, migratedSummary!.CurrentCapacityTokens, "profile source migration starts a clean baseline");
        Equal(0, migratedSummary.CompletedCycleCount, "profile source migration preserves only completed history");
        migrated.Merge(
            [
                TokenObservation(
                    "codex.migration",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-1),
                    20,
                    reset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    1_100),
            ],
            now);
        Equal(
            5_000L,
            migrated.GetSummary("codex.migration", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "profile source advances from the migrated baseline");

        var profilePositive = new CodexQuotaTokenTracker();
        var priorityReset = reset.AddDays(1);
        profilePositive.Merge(
            [
                TokenObservation(
                    "codex.priority",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-30),
                    10,
                    priorityReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    100),
                TokenObservation(
                    "codex.priority",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-20),
                    11,
                    priorityReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    110),
            ],
            now);
        var rolloutCandidate = TokenObservation(
            "codex.priority",
            "7d",
            TimeSpan.FromDays(7),
            now.AddMinutes(-10),
            11.5,
            priorityReset,
            "anonymous-priority",
            500);
        Equal(false, profilePositive.IsRolloutFallbackEligible(rolloutCandidate, now), "fresh profile increment keeps priority below the stall span");
        var stalledRolloutCandidate = rolloutCandidate with
        {
            CapturedAt = now.AddMinutes(-9),
            UsedPercent = 12,
        };
        Equal(true, profilePositive.IsRolloutFallbackEligible(stalledRolloutCandidate, now), "profile switches after a full point without progress");
        Equal(
            true,
            profilePositive.Merge(
                [
                    stalledRolloutCandidate with
                    {
                        SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(stalledRolloutCandidate.SourceKey),
                    },
                    stalledRolloutCandidate with
                    {
                        CapturedAt = now.AddMinutes(-8),
                        UsedPercent = 13,
                        TotalTokens = 550,
                        SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(stalledRolloutCandidate.SourceKey),
                    },
                ],
                now),
            "stalled profile switches to local fallback");
        Equal(
            2_000L,
            profilePositive.GetSummary("codex.priority", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "fallback preserves completed official segments");
        Equal(
            true,
            profilePositive.GetSummary("codex.priority", "7d", TimeSpan.FromDays(7).Ticks)!.IsCurrentLocalFallback,
            "summary exposes the active local fallback quality");
        Equal(
            true,
            profilePositive.Merge(
                [TokenObservation(
                    "codex.priority",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-7),
                    14,
                    priorityReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    140)],
                now),
            "advancing official counter resumes within the same cycle");
        Equal(
            1_000L,
            profilePositive.GetSummary("codex.priority", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "official recovery replaces the overlapping fallback segment");
        Equal(
            false,
            profilePositive.GetSummary("codex.priority", "7d", TimeSpan.FromDays(7).Ticks)!.IsCurrentLocalFallback,
            "summary clears local fallback quality after Profile recovery");

        var zeroProfile = new CodexQuotaTokenTracker();
        var zeroReset = reset.AddDays(2);
        zeroProfile.Merge(
            [TokenObservation(
                "codex.zero-profile",
                "7d",
                TimeSpan.FromDays(7),
                now.AddMinutes(-30),
                8,
                zeroReset,
                CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                0)],
            now);
        var zeroFallbackFirst = TokenObservation(
            "codex.zero-profile",
            "7d",
            TimeSpan.FromDays(7),
            now.AddMinutes(-20),
            10,
            zeroReset,
            "anonymous-zero",
            200);
        var zeroFallbackSecond = zeroFallbackFirst with
        {
            CapturedAt = now.AddMinutes(-10),
            UsedPercent = 12,
            TotalTokens = 260,
        };
        Equal(true, zeroProfile.IsRolloutFallbackEligible(zeroFallbackFirst, now), "zero profile baseline allows fallback");
        var preBaselineFallback = zeroFallbackFirst with
        {
            CapturedAt = now.AddMinutes(-35),
            UsedPercent = 6,
        };
        Equal(false, zeroProfile.IsRolloutFallbackEligible(preBaselineFallback, now), "fallback cannot start before the profile source segment");
        Equal(false, zeroProfile.IsRolloutFallbackReplayObservation(preBaselineFallback, now), "profile baseline prevents replaying older local events");
        Equal(
            true,
            zeroProfile.Merge(
                [
                    zeroFallbackFirst with
                    {
                        SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(zeroFallbackFirst.SourceKey),
                    },
                    zeroFallbackSecond with
                    {
                        SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(zeroFallbackSecond.SourceKey),
                    },
                ],
                now),
            "fallback source establishes a zero-profile cycle");
        Equal(
            3_000L,
            zeroProfile.GetSummary("codex.zero-profile", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "fallback capacity uses its own cumulative cursor");
        Equal(
            true,
            zeroProfile.Merge(
                [TokenObservation(
                    "codex.zero-profile",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-5),
                    14,
                    zeroReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    100)],
                now),
            "official counter can recover after a zero-profile fallback");
        Equal(
            2_500L,
            zeroProfile.GetSummary("codex.zero-profile", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "recovered official delta replaces the local fallback estimate");

        var noProfile = new CodexQuotaTokenTracker();
        var noProfileCandidate = TokenObservation(
            "codex.no-profile",
            "5h",
            TimeSpan.FromHours(5),
            now.AddMinutes(-10),
            5,
            reset,
            "anonymous-no-profile",
            50);
        Equal(true, noProfile.IsRolloutFallbackEligible(noProfileCandidate, now), "missing profile source allows fallback");
        Equal(
            true,
            noProfile.Merge(
                [noProfileCandidate with
                {
                    SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(noProfileCandidate.SourceKey),
                }],
                now),
            "fallback without a profile baseline is accepted");
        noProfile.Merge(
            [noProfileCandidate with
            {
                CapturedAt = now.AddMinutes(-8),
                UsedPercent = 6,
                TotalTokens = 70,
                SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(noProfileCandidate.SourceKey),
            }],
            now);
        Equal(
            true,
            noProfile.Merge(
                [TokenObservation(
                    "codex.no-profile",
                    "5h",
                    TimeSpan.FromHours(5),
                    now.AddMinutes(-7),
                    7,
                    reset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    1_000)],
                now),
            "first official value freezes completed fallback tokens and establishes a baseline");
        Equal(
            false,
            noProfile.IsRolloutFallbackReplayObservation(
                noProfileCandidate with { CapturedAt = now.AddMinutes(-8) },
                now),
            "a later fallback cannot replay across a frozen local segment");
        noProfile.Merge(
            [TokenObservation(
                "codex.no-profile",
                "5h",
                TimeSpan.FromHours(5),
                now.AddMinutes(-6),
                8,
                reset,
                CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                1_010)],
            now);
        Equal(
            1_000L,
            noProfile.GetSummary("codex.no-profile", "5h", TimeSpan.FromHours(5).Ticks)!.CurrentCapacityTokens,
            "official continuation adds only post-baseline tokens after a missing-profile fallback");

        var zeroIncrement = new CodexQuotaTokenTracker();
        var zeroIncrementReset = reset.AddDays(3);
        zeroIncrement.Merge(
            [
                TokenObservation(
                    "codex.zero-increment",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-30),
                    10,
                    zeroIncrementReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    100),
                TokenObservation(
                    "codex.zero-increment",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-20),
                    11.5,
                    zeroIncrementReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    100),
            ],
            now);
        var zeroIncrementCandidate = TokenObservation(
            "codex.zero-increment",
            "7d",
            TimeSpan.FromDays(7),
            now.AddMinutes(-10),
            12,
            zeroIncrementReset,
            "anonymous-zero-increment",
            300);
        Equal(true, zeroIncrement.IsRolloutFallbackEligible(zeroIncrementCandidate, now), "one-point profile span with zero delta allows fallback");
        Equal(
            true,
            zeroIncrement.Merge(
                [zeroIncrementCandidate with
                {
                    SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(zeroIncrementCandidate.SourceKey),
                }],
                now),
            "one-point zero-delta profile switches to fallback once");
        Equal(
            true,
            zeroIncrement.Merge(
                [TokenObservation(
                    "codex.zero-increment",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-5),
                    13,
                    zeroIncrementReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    120)],
                now),
            "one-point fallback returns to an advancing official counter");
        Equal(
            2_000L,
            zeroIncrement.GetSummary("codex.zero-increment", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "official recovery is not added on top of fallback tokens");

        var regressedProfile = new CodexQuotaTokenTracker();
        var regressedReset = reset.AddDays(5);
        regressedProfile.Merge(
            [
                TokenObservation("codex.regressed", "7d", TimeSpan.FromDays(7), now.AddMinutes(-30), 10, regressedReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 100),
                TokenObservation("codex.regressed", "7d", TimeSpan.FromDays(7), now.AddMinutes(-25), 11, regressedReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 120),
                TokenObservation("codex.regressed", "7d", TimeSpan.FromDays(7), now.AddMinutes(-20), 12, regressedReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 0),
            ],
            now);
        var regressedFallback = TokenObservation(
            "codex.regressed",
            "7d",
            TimeSpan.FromDays(7),
            now.AddMinutes(-15),
            13,
            regressedReset,
            "anonymous-regressed",
            500);
        Equal(true, regressedProfile.IsRolloutFallbackEligible(regressedFallback, now), "regressed official counter can fall back safely");
        regressedProfile.Merge(
            [
                regressedFallback with { SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(regressedFallback.SourceKey) },
                regressedFallback with
                {
                    CapturedAt = now.AddMinutes(-10),
                    UsedPercent = 14,
                    TotalTokens = 550,
                    SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(regressedFallback.SourceKey),
                },
            ],
            now);
        Equal(
            false,
            regressedProfile.Merge(
                [TokenObservation("codex.regressed", "7d", TimeSpan.FromDays(7), now.AddMinutes(-5), 15, regressedReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 130)],
                now),
            "regressed official counter cannot overwrite fallback in the same cycle");
        Equal(
            1_750L,
            regressedProfile.GetSummary("codex.regressed", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "regressed official counter does not duplicate or erase fallback tokens");

        var belowThreshold = new CodexQuotaTokenTracker();
        var belowReset = reset.AddDays(4);
        belowThreshold.Merge(
            [
                TokenObservation(
                    "codex.below-threshold",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-30),
                    10,
                    belowReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    100),
                TokenObservation(
                    "codex.below-threshold",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-20),
                    10.5,
                    belowReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    100),
            ],
            now);
        var belowCandidate = TokenObservation(
            "codex.below-threshold",
            "7d",
            TimeSpan.FromDays(7),
            now.AddMinutes(-10),
            10.75,
            belowReset,
            "anonymous-below-threshold",
            300);
        Equal(false, belowThreshold.IsRolloutFallbackEligible(belowCandidate, now), "sub-threshold profile baseline does not switch on a miss");
        Equal(
            false,
            belowThreshold.Merge(
                [belowCandidate with
                {
                    SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(belowCandidate.SourceKey),
                }],
                now),
            "sub-threshold profile baseline rejects fallback merge");

        var restoredReset = zeroReset.AddDays(7);
        Equal(
            true,
            zeroProfile.Merge(
                [TokenObservation(
                    "codex.zero-profile",
                    "7d",
                    TimeSpan.FromDays(7),
                    now.AddMinutes(-2),
                    2,
                    restoredReset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    0)],
                now),
            "new reset clears fallback and restores profile priority");
        zeroProfile.Merge(
            [TokenObservation(
                "codex.zero-profile",
                "7d",
                TimeSpan.FromDays(7),
                now.AddMinutes(-1),
                4,
                restoredReset,
                CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                100)],
            now);
        Equal(
            5_000L,
            zeroProfile.GetSummary("codex.zero-profile", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens,
            "profile source resumes after a new reset");
        Equal(
            false,
            zeroProfile.Merge(
                [zeroFallbackSecond with
                {
                    CapturedAt = now,
                    ResetsAt = zeroReset,
                    SourceKey = CodexQuotaTokenTracker.ToRolloutFallbackSourceKey(zeroFallbackSecond.SourceKey),
                }],
                now),
            "old fallback reset cannot displace restored profile cycle");

        var isolatedFallback = new CodexQuotaTokenTracker();
        isolatedFallback.Merge(
            [
                TokenObservation("codex.account-a", "5h", TimeSpan.FromHours(5), now.AddMinutes(-20), 10, reset, "rollout-fallback:a5", 0),
                TokenObservation("codex.account-a", "5h", TimeSpan.FromHours(5), now.AddMinutes(-10), 12, reset, "rollout-fallback:a5", 20),
                TokenObservation("codex.account-a", "7d", TimeSpan.FromDays(7), now.AddMinutes(-20), 10, reset, "rollout-fallback:a7", 0),
                TokenObservation("codex.account-a", "7d", TimeSpan.FromDays(7), now.AddMinutes(-10), 12, reset, "rollout-fallback:a7", 20),
                TokenObservation("codex.account-b", "5h", TimeSpan.FromHours(5), now.AddMinutes(-20), 20, reset, "rollout-fallback:b5", 0),
                TokenObservation("codex.account-b", "5h", TimeSpan.FromHours(5), now.AddMinutes(-10), 22, reset, "rollout-fallback:b5", 20),
            ],
            now);
        Equal(1_000L, isolatedFallback.GetSummary("codex.account-a", "5h", TimeSpan.FromHours(5).Ticks)!.CurrentCapacityTokens, "fallback keeps account 5h series isolated");
        Equal(1_000L, isolatedFallback.GetSummary("codex.account-a", "7d", TimeSpan.FromDays(7).Ticks)!.CurrentCapacityTokens, "fallback keeps account 7d series isolated");
        Equal(1_000L, isolatedFallback.GetSummary("codex.account-b", "5h", TimeSpan.FromHours(5).Ticks)!.CurrentCapacityTokens, "fallback keeps second account isolated");
        Equal(null, isolatedFallback.GetSummary("codex.account-b", "7d", TimeSpan.FromDays(7).Ticks), "unobserved account window stays empty");

        var secondReset = reset.AddDays(7);
        tracker.Merge(
            [
                TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-10), 2, secondReset, "source-a", 0),
                TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-9), 3, secondReset, "source-a", 10),
                TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-8), 4, secondReset, "source-a", 20),
            ],
            now);
        current = tracker.GetSummary("codex.token", "7d", TimeSpan.FromDays(7).Ticks);
        Equal(1000L, current!.CurrentCapacityTokens, "new reset starts a fresh current cycle");
        Equal(1, current.CompletedCycleCount, "qualified reset enters history");
        Equal(1333L, current.MaxCapacityTokens, "history keeps the highest completed capacity");
        Equal(1333d, current.AverageCapacityTokens, "average uses completed cycles only");

        var thirdReset = secondReset.AddDays(7);
        tracker.Merge(
            [
                TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-3), 1, thirdReset, "source-a", 0),
                TokenObservation("codex.token", "7d", TimeSpan.FromDays(7), now.AddMinutes(-2), 2, thirdReset, "source-a", 1),
            ],
            now);
        current = tracker.GetSummary("codex.token", "7d", TimeSpan.FromDays(7).Ticks);
        Equal(1, current!.CompletedCycleCount, "short reset cycle is excluded from history");
        Equal(100L, current.CurrentCapacityTokens, "one-point current estimate is available");

        var otherSeries = new CodexQuotaTokenTracker();
        otherSeries.Merge(
            [
                TokenObservation("codex.other", "5h", TimeSpan.FromHours(5), now.AddMinutes(-2), 1, reset, "source-b", 0),
                TokenObservation("codex.other", "5h", TimeSpan.FromHours(5), now.AddMinutes(-1), 2, reset, "source-b", 10),
            ],
            now);
        Equal(null, otherSeries.GetSummary("codex.token", "7d", TimeSpan.FromDays(7).Ticks), "series keys stay isolated");

        var sharedReset = now.AddDays(4);
        var multiSource = CodexRolloutQuotaImporter.Match(
            [
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-30),
                    null,
                    new CodexRolloutRateLimitWindow(10, 10080, sharedReset),
                    100,
                    "source-a"),
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-25),
                    null,
                    new CodexRolloutRateLimitWindow(10.5, 10080, sharedReset),
                    200,
                    "source-b"),
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-10),
                    null,
                    new CodexRolloutRateLimitWindow(11, 10080, sharedReset),
                    130,
                    "source-a"),
                new CodexRolloutRateLimitEvent(
                    now.AddMinutes(-5),
                    null,
                    new CodexRolloutRateLimitWindow(11, 10080, sharedReset),
                    240,
                    "source-b"),
            ],
            RolloutSnapshot(
                now,
                RolloutCard(
                    "codex.multi-source",
                    now,
                    new QuotaWindow("7d", 11, sharedReset, TimeSpan.FromDays(7)))),
            now);
        Equal(1, multiSource.AcceptedChains, "parallel sessions share one logical quota ownership chain");
        Equal(4, multiSource.Observations.Count, "parallel session token cursors survive quota-chain normalization");
        Equal(2, multiSource.Observations.Select(item => item.SourceKey).Distinct().Count(), "parallel source keys remain isolated");

        var dataDirectory = Path.Combine(Path.GetTempPath(), $"wmt-codex-token-history-{Guid.NewGuid():N}");
        try
        {
            var store = new AppSettingsStore(dataDirectory);
            store.SaveCodexQuotaTokenHistory(tracker.Export());
            var loaded = store.LoadCodexQuotaTokenHistory();
            var resumed = new CodexQuotaTokenTracker(loaded)
                .GetSummary("codex.token", "7d", TimeSpan.FromDays(7).Ticks);
            Equal(100L, resumed!.CurrentCapacityTokens, "history load preserves current source cursor");
            Equal(1, resumed.CompletedCycleCount, "history load preserves completed aggregates");
            Equal(true, File.Exists(store.CodexQuotaTokenHistoryPath), "token history uses an independent file");

            store.SaveCodexQuotaTokenHistory(profilePositive.Export());
            var resumedAdaptive = new CodexQuotaTokenTracker(store.LoadCodexQuotaTokenHistory())
                .GetSummary("codex.priority", "7d", TimeSpan.FromDays(7).Ticks);
            Equal(1_000L, resumedAdaptive!.CurrentCapacityTokens, "adaptive source state survives history reload");

            File.WriteAllText(store.CodexQuotaTokenHistoryPath, "{\"schemaVersion\":99}");
            Equal(0, store.LoadCodexQuotaTokenHistory().Series.Count, "unknown token history schema fails closed");
            Equal(true, File.Exists(store.CodexQuotaTokenHistoryPath + ".corrupt.bak"), "invalid token history is preserved");
        }
        finally
        {
            if (Directory.Exists(dataDirectory)) Directory.Delete(dataDirectory, true);
        }

        var fixtureDirectory = Path.Combine(Path.GetTempPath(), $"wmt-codex-token-import-{Guid.NewGuid():N}");
        var sessions = Path.Combine(fixtureDirectory, "sessions");
        Directory.CreateDirectory(sessions);
        try
        {
            var fixtureReset = now.AddDays(4);
            var path = Path.Combine(sessions, "anonymous-source.jsonl");
            File.WriteAllLines(
                path,
                [
                    RolloutTokenJsonLine(
                        new CodexRolloutRateLimitEvent(
                            now.AddMinutes(-30),
                            null,
                            new CodexRolloutRateLimitWindow(10, 10080, fixtureReset)),
                        100),
                    RolloutTokenJsonLine(
                        new CodexRolloutRateLimitEvent(
                            now,
                            null,
                            new CodexRolloutRateLimitWindow(11, 10080, fixtureReset)),
                        130),
                    RolloutTokenJsonLine(
                        new CodexRolloutRateLimitEvent(
                            now,
                            null,
                            new CodexRolloutRateLimitWindow(11, 10080, fixtureReset)),
                        140),
                ]);
            File.SetLastWriteTimeUtc(path, now.UtcDateTime);
            var result = CodexRolloutQuotaImporter.Import(
                fixtureDirectory,
                RolloutSnapshot(
                    now,
                    RolloutCard(
                        "codex.token-fixture",
                        now,
                        new QuotaWindow("7d", 11, fixtureReset, TimeSpan.FromDays(7)))),
                now);
            Equal(2, result.Observations.Count, "unique ownership emits token observations");
            Equal(140L, result.Observations[^1].TotalTokens, "same timestamp keeps the larger cumulative token event");
            var expectedSource = Convert.ToHexString(
                    SHA256.HashData(Encoding.UTF8.GetBytes(Path.GetFileName(path))))
                .ToLowerInvariant();
            Equal(expectedSource, result.Observations[0].SourceKey, "source key hashes only the rollout filename");
        }
        finally
        {
            if (Directory.Exists(fixtureDirectory)) Directory.Delete(fixtureDirectory, true);
        }
    }

    static void TestCodexTokenUsageAggregation()
    {
        var floorTime = DateTimeOffset.Parse("2026-08-24T12:00:00Z");
        var localSummary = new CodexTokenUsageSummary(100, 500, 2, floorTime, 400, 300, 80, 60);
        var flooredSummary = CodexTokenUsageSummary.ApplyCumulativeFloor(localSummary, 1_000, floorTime)!;
        Equal(1_000L, flooredSummary.LocalTokens, "account lifetime raises the cumulative local floor");
        Equal(100L, flooredSummary.TodayTokens, "account lifetime does not change today's local tokens");
        Equal(75d, flooredSummary.TotalCacheHitPercent, "account lifetime does not change local cache rates");
        Equal(500L, CodexTokenUsageSummary.ApplyCumulativeFloor(localSummary, 400, floorTime)!.LocalTokens, "local total wins above a lower account lifetime");
        var lifetimeOnlySummary = CodexTokenUsageSummary.ApplyCumulativeFloor(null, 1_000, floorTime)!;
        Equal(1_000L, lifetimeOnlySummary.LocalTokens, "account lifetime remains visible without local logs");
        Equal(0L, lifetimeOnlySummary.TodayTokens, "account-only cumulative starts with zero local today tokens");
        Equal<CodexTokenUsageSummary?>(null, CodexTokenUsageSummary.ApplyCumulativeFloor(null, null, floorTime), "missing lifetime and logs remain unavailable");

        var directory = Path.Combine(Path.GetTempPath(), $"zgstokenbar-token-usage-{Guid.NewGuid():N}");
        var sessions = Path.Combine(directory, "sessions", "2026", "08", "02");
        var archived = Path.Combine(directory, "archived_sessions");
        Directory.CreateDirectory(sessions);
        Directory.CreateDirectory(archived);
        try
        {
            var localClock = DateTime.SpecifyKind(new DateTime(2026, 8, 2, 12, 0, 0), DateTimeKind.Unspecified);
            var now = new DateTimeOffset(localClock, TimeZoneInfo.Local.GetUtcOffset(localClock));
            var todayPath = Path.Combine(sessions, "today.jsonl");
            File.WriteAllText(
                todayPath,
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(now.AddHours(-4)),
                    new string('x', CodexTokenUsageReader.MaximumLineBytes + 1),
                    "{invalid",
                    TokenUsageJsonLine(now.AddHours(-3), 100, 80, 60),
                    TokenUsageJsonLine(now.AddHours(-2), 150, 120, 90),
                ]) + "\n");

            var overnightPath = Path.Combine(sessions, "overnight.jsonl");
            File.WriteAllText(
                overnightPath,
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(now.AddHours(-16)),
                    TokenUsageJsonLine(now.AddHours(-13), 200, 150, 100),
                    TokenUsageJsonLine(now.AddHours(-11), 260, 200, 150),
                    TokenUsageJsonLine(now.AddHours(-10), 300, 240, 180),
                ]) + "\n");

            var oldPath = Path.Combine(archived, "old.jsonl");
            var oldContents = string.Join('\n',
            [
                TokenSessionMetaJsonLine(now.AddDays(-2)),
                TokenUsageJsonLine(now.AddDays(-2).AddHours(1), 500, 400, 300),
            ]) + "\n";
            File.WriteAllText(oldPath, oldContents);
            File.WriteAllText(Path.Combine(sessions, "old.jsonl"), oldContents);

            Equal(true, CodexTokenUsageReader.TryParseLine(TokenUsageJsonLine(now, 42, 40, 30), out var parsed), "token event parses");
            Equal(42L, parsed!.TotalTokens, "token event total");
            Equal(40L, parsed.InputTokens, "token event input total");
            Equal(30L, parsed.CachedInputTokens, "token event cached input total");
            Equal(
                true,
                CodexTokenUsageReader.TryParseLine(
                    TokenUsageJsonLine(now, 1_042, 940, 830, 42, 40, 30),
                    out var inherited),
                "token event parses the last request usage");
            Equal(42L, inherited!.LastTotalTokens, "token event last request total");
            Equal(40L, inherited.LastInputTokens, "token event last request input");
            Equal(30L, inherited.LastCachedInputTokens, "token event last request cached input");
            Equal(true, CodexTokenUsageReader.TryParseLine(TokenUsageJsonLine(now, 42, 20, 21), out var invalidCache), "invalid cache totals do not discard token event");
            Equal<long?>(null, invalidCache!.InputTokens, "invalid cache totals degrade cache stats");
            Equal(false, CodexTokenUsageReader.TryParseLine("{invalid", out _), "malformed token event is ignored");
            Equal(false, CodexTokenUsageReader.TryParseLine(TokenUsageJsonLine(now, -1), out _), "negative token event is ignored");

            var reader = new CodexTokenUsageReader();
            var initial = reader.Refresh(directory, now);
            Equal(true, initial.Changed, "first token index changes");
            Equal(3, initial.Summary!.SessionCount, "active/archive duplicate is counted once");
            Equal(950L, initial.Summary.LocalTokens, "retained local session totals");
            Equal(250L, initial.Summary.TodayTokens, "local-day total includes only post-midnight delta");
            Equal(760L, initial.Summary.InputTokens, "input tokens aggregate across sessions");
            Equal(570L, initial.Summary.CachedInputTokens, "cached input tokens aggregate across sessions");
            Equal(210L, initial.Summary.TodayInputTokens, "today input tokens use the local-day baseline");
            Equal(170L, initial.Summary.TodayCachedInputTokens, "today cached input tokens use the local-day baseline");
            Equal(170d * 100 / 210, initial.Summary.TodayCacheHitPercent, "today cache hit rate uses daily cached over input tokens");
            Equal(75d, initial.Summary.TotalCacheHitPercent, "total cache hit rate uses cached over input tokens");

            File.AppendAllText(overnightPath, TokenUsageJsonLine(now.AddMinutes(-10), 350, 280, 220) + "\n");
            var appended = reader.Refresh(directory, now);
            Equal(1_000L, appended.Summary!.LocalTokens, "append advances local total once");
            Equal(300L, appended.Summary.TodayTokens, "append advances today's total once");
            Equal(800L, appended.Summary.InputTokens, "append advances input tokens once");
            Equal(610L, appended.Summary.CachedInputTokens, "append advances cached input tokens once");
            Equal(250L, appended.Summary.TodayInputTokens, "append advances today input tokens once");
            Equal(210L, appended.Summary.TodayCachedInputTokens, "append advances today cached input tokens once");
            Equal(84d, appended.Summary.TodayCacheHitPercent, "append updates today cache hit rate");
            Equal(76.25d, appended.Summary.TotalCacheHitPercent, "append updates total cache hit rate");

            var forkHome = Path.Combine(directory, "fork-home");
            var forkSessions = Path.Combine(forkHome, "sessions");
            Directory.CreateDirectory(forkSessions);
            var forkPath = Path.Combine(forkSessions, "fork.jsonl");
            File.WriteAllText(
                forkPath,
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(now.AddHours(-2)),
                    new string('x', CodexTokenUsageReader.MaximumLineBytes + 1),
                    TokenUsageJsonLine(now.AddHours(-1), 1_000_100, 900_080, 850_060, 100, 80, 60),
                    TokenUsageJsonLine(now.AddMinutes(-30), 1_000_300, 900_240, 850_180, 200, 160, 120),
                ]) + "\n");
            var forkReader = new CodexTokenUsageReader();
            var forkInitial = forkReader.Refresh(forkHome, now);
            Equal(300L, forkInitial.Summary!.LocalTokens, "fork initial import removes the inherited total baseline");
            Equal(300L, forkInitial.Summary.TodayTokens, "fork initial import removes today's inherited baseline");
            Equal(240L, forkInitial.Summary.InputTokens, "fork initial import removes inherited input");
            Equal(180L, forkInitial.Summary.CachedInputTokens, "fork initial import removes inherited cached input");
            Equal(
                CodexTokenUsageIndex.CurrentAccountingVersion,
                forkInitial.Index.Files.Single().AccountingVersion,
                "fork initial import records the current accounting version");
            File.AppendAllText(
                forkPath,
                TokenUsageJsonLine(now.AddMinutes(-10), 1_000_450, 900_360, 850_270, 150, 120, 90) + "\n");
            var forkAppended = forkReader.Refresh(forkHome, now);
            Equal(450L, forkAppended.Summary!.LocalTokens, "fork append advances the corrected total once");
            Equal(450L, forkAppended.Summary.TodayTokens, "fork append advances the corrected daily total once");
            Equal(360L, forkAppended.Summary.InputTokens, "fork append advances corrected input once");
            Equal(270L, forkAppended.Summary.CachedInputTokens, "fork append advances corrected cache input once");

            var replayHome = Path.Combine(directory, "fork-replay-home");
            var replaySessions = Path.Combine(replayHome, "sessions");
            Directory.CreateDirectory(replaySessions);
            var parentId = "11111111-1111-1111-1111-111111111111";
            var firstChildId = "22222222-2222-2222-2222-222222222222";
            var secondChildId = "33333333-3333-3333-3333-333333333333";
            var nestedChildId = "44444444-4444-4444-4444-444444444444";
            var forkedAt = now.AddHours(-2);
            var parentPath = Path.Combine(
                replaySessions,
                $"rollout-2026-08-02T08-00-00-{parentId}.jsonl");
            File.WriteAllText(
                parentPath,
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(now.AddHours(-4)),
                    TokenUsageJsonLine(now.AddHours(-3), 1_000, 800, 600, 100, 80, 60),
                    TokenUsageJsonLine(forkedAt.AddMinutes(-1), 1_500, 1_200, 900, 500, 400, 300),
                    TokenUsageJsonLine(forkedAt.AddMinutes(20), 1_700, 1_350, 1_000, 200, 150, 100),
                ]) + "\n");
            var firstChildPath = Path.Combine(
                replaySessions,
                $"rollout-2026-08-02T10-00-00-{firstChildId}.jsonl");
            File.WriteAllText(
                firstChildPath,
                string.Join('\n',
                [
                    TokenForkSessionMetaJsonLine(forkedAt, firstChildId, parentId),
                    TokenUsageJsonLine(forkedAt, 1_000, 800, 600, 100, 80, 60),
                    TokenUsageJsonLine(forkedAt.AddMilliseconds(1), 1_500, 1_200, 900, 500, 400, 300),
                    TokenInterAgentMetadataJsonLine(forkedAt.AddMilliseconds(2)),
                    new string('y', CodexTokenUsageReader.InitialTailBytes + 1),
                    TokenUsageJsonLine(forkedAt.AddMinutes(10), 1_600, 1_300, 980, 100, 100, 80),
                    TokenUsageJsonLine(forkedAt.AddMinutes(30), 1_750, 1_400, 1_050, 150, 100, 70),
                ]) + "\n");
            var secondForkAt = forkedAt.AddMinutes(25);
            File.WriteAllText(
                Path.Combine(
                    replaySessions,
                    $"rollout-2026-08-02T10-25-00-{secondChildId}.jsonl"),
                string.Join('\n',
                [
                    TokenForkSessionMetaJsonLine(secondForkAt, secondChildId, parentId),
                    TokenUsageJsonLine(secondForkAt, 1_700, 1_350, 1_000, 200, 150, 100),
                    TokenUsageJsonLine(secondForkAt.AddMinutes(10), 1_800, 1_430, 1_060, 100, 80, 60),
                ]) + "\n");
            var nestedForkAt = forkedAt.AddMinutes(15);
            File.WriteAllText(
                Path.Combine(
                    replaySessions,
                    $"rollout-2026-08-02T10-15-00-{nestedChildId}.jsonl"),
                string.Join('\n',
                [
                    TokenForkSessionMetaJsonLine(nestedForkAt, nestedChildId, firstChildId),
                    TokenUsageJsonLine(nestedForkAt, 1_600, 1_300, 980, 100, 100, 80),
                    TokenUsageJsonLine(nestedForkAt.AddMinutes(5), 1_680, 1_360, 1_020, 80, 60, 40),
                ]) + "\n");
            var replayReader = new CodexTokenUsageReader();
            var replay = replayReader.Refresh(replayHome, now);
            Equal(4, replay.Summary!.SessionCount, "parent and replay forks are counted as four producing sessions");
            Equal(1_230L, replay.Summary.LocalTokens, "copied parent histories are removed from sibling and nested forks");
            Equal(1_230L, replay.Summary.TodayTokens, "copied parent histories do not inflate today's total");
            Equal(970L, replay.Summary.InputTokens, "fork baselines correct copied input history");
            Equal(710L, replay.Summary.CachedInputTokens, "fork baselines correct copied cache history");
            Equal(
                true,
                replay.Index.Files.All(file =>
                    file.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion),
                "resolved replay forks use the current accounting version");
            File.AppendAllText(
                firstChildPath,
                TokenUsageJsonLine(
                    forkedAt.AddMinutes(40),
                    1_800,
                    1_440,
                    1_080,
                    50,
                    40,
                    30) + "\n");
            var replayAppended = replayReader.Refresh(replayHome, now);
            Equal(1_280L, replayAppended.Summary!.LocalTokens, "resolved fork append advances once without replaying parent history");
            Equal(1_010L, replayAppended.Summary.InputTokens, "resolved fork append advances corrected input once");
            Equal(740L, replayAppended.Summary.CachedInputTokens, "resolved fork append advances corrected cache once");

            var missingParentHome = Path.Combine(directory, "missing-fork-parent-home");
            var missingParentSessions = Path.Combine(missingParentHome, "sessions");
            Directory.CreateDirectory(missingParentSessions);
            var missingParentId = "55555555-5555-5555-5555-555555555555";
            var orphanId = "66666666-6666-6666-6666-666666666666";
            File.WriteAllText(
                Path.Combine(
                    missingParentSessions,
                    $"rollout-2026-08-02T10-00-00-{orphanId}.jsonl"),
                string.Join('\n',
                [
                    TokenForkSessionMetaJsonLine(forkedAt, orphanId, missingParentId),
                    TokenUsageJsonLine(forkedAt, 10_000, 9_000, 8_000, 100, 80, 60),
                    TokenUsageJsonLine(forkedAt.AddMinutes(10), 10_200, 9_160, 8_120, 200, 160, 120),
                ]) + "\n");
            var unresolvedReader = new CodexTokenUsageReader();
            var unresolved = unresolvedReader.Refresh(missingParentHome, now);
            Equal<CodexTokenUsageSummary?>(null, unresolved.Summary, "fork with a missing parent is excluded");
            Equal(0, unresolved.Index.Files.Single().AccountingVersion, "missing-parent fork remains uncorrected");
            Equal(false, unresolved.Index.Files.Single().LegacyLifetimeOnly, "unresolved live fork cannot become legacy lifetime history");
            File.WriteAllText(
                Path.Combine(
                    missingParentSessions,
                    $"rollout-2026-08-02T08-00-00-{missingParentId}.jsonl"),
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(now.AddHours(-4)),
                    TokenUsageJsonLine(forkedAt.AddMinutes(-1), 10_000, 9_000, 8_000, 100, 80, 60),
                ]) + "\n");
            var recoveredFork = unresolvedReader.Refresh(missingParentHome, now);
            Equal(300L, recoveredFork.Summary!.LocalTokens, "missing-parent fork recovers when its parent appears");
            Equal(240L, recoveredFork.Summary.InputTokens, "recovered fork uses the parent input baseline");
            Equal(180L, recoveredFork.Summary.CachedInputTokens, "recovered fork uses the parent cache baseline");

            var rolloverHome = Path.Combine(directory, "rollover-home");
            var rolloverSessions = Path.Combine(rolloverHome, "sessions");
            Directory.CreateDirectory(rolloverSessions);
            var beforeMidnightClock = DateTime.SpecifyKind(
                new DateTime(2026, 8, 2, 23, 55, 0),
                DateTimeKind.Unspecified);
            var afterMidnightClock = DateTime.SpecifyKind(
                new DateTime(2026, 8, 3, 0, 15, 0),
                DateTimeKind.Unspecified);
            var beforeMidnight = new DateTimeOffset(
                beforeMidnightClock,
                TimeZoneInfo.Local.GetUtcOffset(beforeMidnightClock));
            var afterMidnight = new DateTimeOffset(
                afterMidnightClock,
                TimeZoneInfo.Local.GetUtcOffset(afterMidnightClock));
            var rolloverPath = Path.Combine(rolloverSessions, "rollover.jsonl");
            File.WriteAllText(
                rolloverPath,
                TokenUsageJsonLine(beforeMidnight, 1_000_100, 900_080, 850_060, 100, 80, 60) + "\n");
            var rolloverReader = new CodexTokenUsageReader();
            rolloverReader.Refresh(rolloverHome, beforeMidnight);
            File.AppendAllText(
                rolloverPath,
                TokenUsageJsonLine(beforeMidnight.AddMinutes(4), 1_000_150, 900_120, 850_090, 50, 40, 30) + "\n"
                + TokenUsageJsonLine(afterMidnight.AddMinutes(-5), 1_000_200, 900_160, 850_130, 50, 40, 40) + "\n");
            var rollover = rolloverReader.Refresh(rolloverHome, afterMidnight);
            Equal(200L, rollover.Summary!.LocalTokens, "cross-midnight append preserves local total");
            Equal(50L, rollover.Summary.TodayTokens, "cross-midnight append starts a new local day");
            Equal(40L, rollover.Summary.TodayInputTokens, "cross-midnight append resets today input baseline");
            Equal(40L, rollover.Summary.TodayCachedInputTokens, "cross-midnight append resets today cached baseline");
            Equal(100d, rollover.Summary.TodayCacheHitPercent, "cross-midnight today cache hit rate uses only the new day");
            Equal(81.25d, rollover.Summary.TotalCacheHitPercent, "cross-midnight total cache hit rate remains cumulative");

            var replayRolloverHome = Path.Combine(directory, "fork-replay-rollover-home");
            var replayRolloverSessions = Path.Combine(replayRolloverHome, "sessions");
            Directory.CreateDirectory(replayRolloverSessions);
            var rolloverParentId = "77777777-7777-7777-7777-777777777777";
            var rolloverChildId = "88888888-8888-8888-8888-888888888888";
            var rolloverForkAt = beforeMidnight.AddMinutes(-15);
            File.WriteAllText(
                Path.Combine(replayRolloverSessions, $"rollout-parent-{rolloverParentId}.jsonl"),
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(rolloverForkAt.AddMinutes(-5)),
                    TokenUsageJsonLine(rolloverForkAt.AddMinutes(-1), 1_000, 800, 600, 100, 80, 60),
                ]) + "\n");
            File.WriteAllText(
                Path.Combine(replayRolloverSessions, $"rollout-child-{rolloverChildId}.jsonl"),
                string.Join('\n',
                [
                    TokenForkSessionMetaJsonLine(rolloverForkAt, rolloverChildId, rolloverParentId),
                    TokenUsageJsonLine(rolloverForkAt, 1_000, 800, 600, 100, 80, 60),
                    TokenInterAgentMetadataJsonLine(rolloverForkAt.AddMilliseconds(1)),
                    TokenUsageJsonLine(beforeMidnight, 1_100, 880, 660, 100, 80, 60),
                    TokenUsageJsonLine(afterMidnight.AddMinutes(-5), 1_150, 920, 700, 50, 40, 40),
                ]) + "\n");
            var replayRollover = new CodexTokenUsageReader().Refresh(replayRolloverHome, afterMidnight);
            Equal(250L, replayRollover.Summary!.LocalTokens, "fork replay rollover keeps root and child production only");
            Equal(50L, replayRollover.Summary.TodayTokens, "fork replay rollover excludes copied and prior-day tokens");
            Equal(40L, replayRollover.Summary.TodayInputTokens, "fork replay rollover uses the child's prior-day input baseline");
            Equal(40L, replayRollover.Summary.TodayCachedInputTokens, "fork replay rollover uses the child's prior-day cache baseline");

            var missingCacheHome = Path.Combine(directory, "missing-cache-home");
            var missingCacheSessions = Path.Combine(missingCacheHome, "sessions");
            Directory.CreateDirectory(missingCacheSessions);
            File.WriteAllText(
                Path.Combine(missingCacheSessions, "missing.jsonl"),
                TokenUsageJsonLine(now, 10) + "\n");
            var missingCache = new CodexTokenUsageReader().Refresh(missingCacheHome, now);
            Equal<double?>(null, missingCache.Summary!.TodayCacheHitPercent, "missing cache fields hide the today rate");
            Equal<double?>(null, missingCache.Summary.TotalCacheHitPercent, "missing cache fields hide the total rate");

            var partialCacheHome = Path.Combine(directory, "partial-cache-home");
            var partialCacheSessions = Path.Combine(partialCacheHome, "sessions");
            Directory.CreateDirectory(partialCacheSessions);
            File.WriteAllText(
                Path.Combine(partialCacheSessions, "legacy.jsonl"),
                TokenUsageJsonLine(now.AddDays(-1), 10) + "\n");
            File.WriteAllText(
                Path.Combine(partialCacheSessions, "current.jsonl"),
                TokenUsageJsonLine(now, 100, 80, 72) + "\n");
            var partialCache = new CodexTokenUsageReader().Refresh(partialCacheHome, now);
            Equal(90d, partialCache.Summary!.TodayCacheHitPercent, "complete current-day cache counters remain visible beside an older unknown source");
            Equal(90d, partialCache.Summary.TotalCacheHitPercent, "cumulative cache rate uses all cache-capable current sources without one legacy source blanking the result");

            var dataDirectory = Path.Combine(directory, "app-data");
            var store = new AppSettingsStore(dataDirectory);
            store.SaveCodexTokenUsageIndex(appended.Index);
            var indexJson = File.ReadAllText(store.CodexTokenUsageIndexPath);
            Equal(false, indexJson.Contains("today.jsonl", StringComparison.Ordinal), "token index omits source file names");
            Equal(false, indexJson.Contains("overnight", StringComparison.Ordinal), "token index omits session identity");
            var legacyFiles = appended.Index.Files.Select(file => new
            {
                file.Key,
                file.Length,
                file.LastWriteTimeUtcTicks,
                file.HasTokenData,
                file.TotalTokens,
                file.LastTotalTokens,
                file.LatestLocalDate,
                file.LatestDayTokens,
            });
            File.WriteAllText(
                store.CodexTokenUsageIndexPath,
                JsonSerializer.Serialize(
                    new { SchemaVersion = 1, Files = legacyFiles },
                    new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.CamelCase }));
            var migrated = store.LoadCodexTokenUsageIndex();
            Equal(CodexTokenUsageIndex.CurrentSchemaVersion, migrated.SchemaVersion, "v1 token index migrates in memory");
            Equal(true, migrated.Files.All(file => file.InputTokens is null), "v1 cache stats start unknown");
            Equal(true, migrated.Files.All(file => file.AccountingVersion == 0), "v1 token entries require accounting migration");
            var resumed = new CodexTokenUsageReader(migrated).Refresh(directory, now);
            Equal(1_000L, resumed.Summary!.LocalTokens, "persisted index resumes without duplication");
            Equal(300L, resumed.Summary.TodayTokens, "persisted index keeps local-day total");
            Equal(84d, resumed.Summary.TodayCacheHitPercent, "v1 index backfills today cache totals from source logs");
            Equal(76.25d, resumed.Summary.TotalCacheHitPercent, "v1 index backfills total cache values from source logs");
            Equal(
                true,
                resumed.Index.Files.All(file =>
                    file.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion),
                "v1 live entries migrate to corrected accounting");

            File.WriteAllText(
                store.CodexTokenUsageIndexPath,
                JsonSerializer.Serialize(
                    new { SchemaVersion = 2, Files = legacyFiles },
                    new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.CamelCase }));
            var migratedV2 = store.LoadCodexTokenUsageIndex();
            Equal(CodexTokenUsageIndex.CurrentSchemaVersion, migratedV2.SchemaVersion, "v2 token index migrates in memory");
            Equal(true, migratedV2.Files.All(file => file.AccountingVersion == 0), "v2 token entries require accounting migration");
            var resumedV2 = new CodexTokenUsageReader(migratedV2).Refresh(directory, now);
            Equal(1_000L, resumedV2.Summary!.LocalTokens, "v2 live entries rebuild without inherited baselines");
            Equal(
                true,
                resumedV2.Index.Files.All(file =>
                    file.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion),
                "v2 live entries migrate to corrected accounting");

            File.WriteAllText(
                store.CodexTokenUsageIndexPath,
                JsonSerializer.Serialize(
                    new
                    {
                        SchemaVersion = 3,
                        Files = appended.Index.Files.Select(file => file with { AccountingVersion = 1 }),
                    },
                    new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.CamelCase }));
            var migratedV3 = store.LoadCodexTokenUsageIndex();
            Equal(CodexTokenUsageIndex.CurrentSchemaVersion, migratedV3.SchemaVersion, "v3 token index migrates in memory");
            Equal(true, migratedV3.Files.All(file => file.AccountingVersion == 1), "v3 entries retain their stale accounting marker");
            var resumedV3 = new CodexTokenUsageReader(migratedV3).Refresh(directory, now);
            Equal(1_000L, resumedV3.Summary!.LocalTokens, "v3 live entries rebuild with fork-history accounting");
            Equal(
                true,
                resumedV3.Index.Files.All(file =>
                    file.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion),
                "v3 live entries migrate to fork-history accounting");

            File.WriteAllText(
                store.CodexTokenUsageIndexPath,
                JsonSerializer.Serialize(
                    new { SchemaVersion = 4, appended.Index.Files },
                    new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.CamelCase }));
            var migratedV4 = store.LoadCodexTokenUsageIndex();
            Equal(CodexTokenUsageIndex.CurrentSchemaVersion, migratedV4.SchemaVersion, "v4 token index migrates in memory");
            Equal(true, migratedV4.Files.All(file => file.LegacyLifetimeOnly is null), "v4 entries await lifetime classification");

            File.Delete(todayPath);
            var deleted = reader.Refresh(directory, now);
            Equal(1_000L, deleted.Summary!.LocalTokens, "deleted local logs preserve the observed total");
            Equal(300L, deleted.Summary.TodayTokens, "deleted local logs preserve today's observed total");
            Equal(120d * 100 / 130, deleted.Summary.TodayCacheHitPercent, "deleted logs leave the today rate scoped to current sources");
            Equal(520d * 100 / 680, deleted.Summary.TotalCacheHitPercent, "deleted logs leave the total rate scoped to current sources");
            var resumedAfterDelete = new CodexTokenUsageReader(deleted.Index).Refresh(directory, now);
            Equal(1_000L, resumedAfterDelete.Summary!.LocalTokens, "persisted index preserves deleted session totals");
            Equal(300L, resumedAfterDelete.Summary.TodayTokens, "persisted index preserves deleted daily totals");
            Equal(120d * 100 / 130, resumedAfterDelete.Summary.TodayCacheHitPercent, "persisted index keeps the today rate scoped to current sources");
            Equal(520d * 100 / 680, resumedAfterDelete.Summary.TotalCacheHitPercent, "persisted index keeps the total rate scoped to current sources");

            var legacyDeletedEntry = new CodexTokenUsageIndex
            {
                Files = deleted.Index.Files.Select(file => file.TotalTokens == 150
                    ? file with
                    {
                        InputTokens = null,
                        CachedInputTokens = null,
                        LastInputTokens = null,
                        LastCachedInputTokens = null,
                        LatestDayInputTokens = null,
                        LatestDayCachedInputTokens = null,
                        AccountingVersion = 0,
                    }
                    : file).ToList(),
            };
            var resumedWithUnknownDeletedStats = new CodexTokenUsageReader(legacyDeletedEntry)
                .Refresh(directory, now);
            Equal(1_000L, resumedWithUnknownDeletedStats.Summary!.LocalTokens, "unrecoverable legacy deleted total remains in lifetime history");
            Equal(150L, resumedWithUnknownDeletedStats.Summary.TodayTokens, "unrecoverable legacy deleted daily total is excluded");
            Equal(3, resumedWithUnknownDeletedStats.Summary.SessionCount, "unrecoverable legacy deleted session remains in lifetime history");
            Equal(
                0,
                resumedWithUnknownDeletedStats.Index.Files.Single(file => file.TotalTokens == 150).AccountingVersion,
                "unrecoverable legacy deleted entry remains marked uncorrected");
            Equal(
                true,
                resumedWithUnknownDeletedStats.Index.Files.Single(file => file.TotalTokens == 150).LegacyLifetimeOnly,
                "unrecoverable legacy deleted entry is marked lifetime-only");
            store.SaveCodexTokenUsageIndex(resumedWithUnknownDeletedStats.Index);
            var reloadedLegacyLifetime = store.LoadCodexTokenUsageIndex();
            Equal(
                true,
                reloadedLegacyLifetime.Files.Single(file => file.TotalTokens == 150).LegacyLifetimeOnly,
                "lifetime-only classification persists across reload");
            Equal(
                1_000L,
                new CodexTokenUsageReader(reloadedLegacyLifetime).Refresh(directory, now).Summary!.LocalTokens,
                "persisted lifetime-only history remains in the cumulative total");
            Equal(
                120d * 100 / 130,
                resumedWithUnknownDeletedStats.Summary.TodayCacheHitPercent,
                "unrecoverable deleted history does not hide the today cache rate");
            Equal(
                520d * 100 / 680,
                resumedWithUnknownDeletedStats.Summary.TotalCacheHitPercent,
                "unrecoverable deleted history does not hide the total cache rate");

            File.WriteAllText(store.CodexTokenUsageIndexPath, "{invalid");
            Equal(0, store.LoadCodexTokenUsageIndex().Files.Count, "corrupt token index rebuilds empty");
            Equal(true, File.Exists(store.CodexTokenUsageIndexPath + ".corrupt.bak"), "corrupt token index is preserved");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexApiEquivalentPricing()
    {
        var standard = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.6-sol",
            1_000_000,
            500_000,
            100_000,
            ReasoningOutputTokens: 75_000));
        Equal(4.2m, standard.ApiEquivalentUsd, "standard API estimate separates cached input and output");
        var withCacheWrite = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.6-sol",
            1_000_000,
            400_000,
            100_000,
            CacheWriteInputTokens: 100_000));
        Equal(4.66m, withCacheWrite.ApiEquivalentUsd, "GPT-5.6 cache writes use the documented write rate");
        var noReasoningDoubleCharge = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.6-sol",
            1_000_000,
            500_000,
            100_000,
            ReasoningOutputTokens: 0));
        Equal(standard.ApiEquivalentUsd, noReasoningDoubleCharge.ApiEquivalentUsd, "reasoning remains an output subset and is not charged twice");
        var longContext = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.6-sol",
            300_000,
            100_000,
            50_000,
            IsLongContext: true));
        Equal(3.18m, longContext.ApiEquivalentUsd, "GPT-5.6 long-context multipliers are applied per request");
        var gpt55LongContext = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.5",
            300_000,
            100_000,
            50_000,
            IsLongContext: true));
        Equal(4.35m, gpt55LongContext.ApiEquivalentUsd, "GPT-5.5 long-context multipliers are applied per request");
        var gpt54LongContext = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.4",
            300_000,
            100_000,
            50_000,
            IsLongContext: true));
        Equal(2.175m, gpt54LongContext.ApiEquivalentUsd, "GPT-5.4 long-context multipliers are applied per request");
        var gpt54MiniLongInput = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "gpt-5.4-mini",
            300_000,
            100_000,
            50_000,
            IsLongContext: true));
        Equal(0.3825m, gpt54MiniLongInput.ApiEquivalentUsd, "GPT-5.4 Mini does not inherit the flagship long-context surcharge");
        var unknown = CodexPricingCatalog.Estimate(new CodexModelTokenUsage(
            "future-unpriced-model",
            100,
            50,
            25));
        Equal<decimal?>(null, unknown.ApiEquivalentUsd, "unknown models are explicitly unpriced");
        var partial = CodexPricingCatalog.SummarizePeriod(
        [
            new CodexModelTokenUsage("gpt-5.6-luna", 200_000, 120_000, 50_000, UnattributedTokens: 7),
            new CodexModelTokenUsage("future-unpriced-model", 10, 0, 5),
        ]);
        Equal(true, partial.IsPartiallyPriced, "mixed model periods stay visibly partial");
        Equal(22L, partial.UnpricedTokens, "unknown and unattributed tokens remain unpriced instead of becoming zero-cost");

        var easternTime = TimeZoneInfo.FindSystemTimeZoneById(
            OperatingSystem.IsWindows() ? "Eastern Standard Time" : "America/New_York");
        var dstBoundary = DateTimeOffset.Parse(
            "2026-03-09T04:30:00Z",
            CultureInfo.InvariantCulture);
        var dstWindow = CodexTokenUsageReader.SpendWindowDates(dstBoundary, easternTime);
        Equal("2026-03-09", dstWindow.Today, "spend windows start from the local calendar date");
        Equal("2026-03-08", dstWindow.Yesterday, "DST yesterday subtracts a local calendar day instead of 24 UTC hours");
        Equal("2026-02-08", dstWindow.Last30DaysCutoff, "30d cutoff uses local DateOnly arithmetic across DST");
        Equal(
            false,
            CodexTokenUsageReader.ShouldPruneHistoricalSpend(
                "2026-01-15",
                DateTimeOffset.Parse("2026-01-16T12:00:00Z", CultureInfo.InvariantCulture),
                dstBoundary,
                easternTime),
            "12-week activity retention keeps closed sessions within the 90-day window");
        Equal(
            true,
            CodexTokenUsageReader.ShouldPruneHistoricalSpend(
                "2025-11-15",
                DateTimeOffset.Parse("2025-11-16T12:00:00Z", CultureInfo.InvariantCulture),
                dstBoundary,
                easternTime),
            "clearly expired closed sessions are eligible for spend-scan pruning");
        Equal(
            false,
            CodexTokenUsageReader.ShouldPruneHistoricalSpend(
                "2025-11-15",
                dstBoundary,
                dstBoundary,
                easternTime),
            "recently-written sessions are never pruned solely from an old token date");

        var directory = Path.Combine(Path.GetTempPath(), $"zgstokenbar-codex-cost-{Guid.NewGuid():N}");
        var sessions = Path.Combine(directory, "sessions");
        Directory.CreateDirectory(sessions);
        try
        {
            var localClock = DateTime.SpecifyKind(new DateTime(2026, 8, 30, 12, 0, 0), DateTimeKind.Unspecified);
            var now = new DateTimeOffset(localClock, TimeZoneInfo.Local.GetUtcOffset(localClock));
            var path = Path.Combine(sessions, "priced.jsonl");
            File.WriteAllText(
                path,
                string.Join('\n',
                [
                    TokenSessionMetaJsonLine(now.AddDays(-1).AddHours(-1), "gpt-5.6-luna"),
                    TokenUsageJsonLine(
                        now.AddDays(-1),
                        250_000,
                        200_000,
                        120_000,
                        250_000,
                        200_000,
                        120_000,
                        50_000,
                        50_000,
                        0,
                        0),
                    TokenUsageJsonLine(
                        now.AddHours(-2),
                        500_000,
                        400_000,
                        240_000,
                        250_000,
                        200_000,
                        120_000,
                        100_000,
                        50_000,
                        0,
                        0),
                    TokenTurnContextJsonLine(now.AddHours(-1), "gpt-5.6-sol"),
                    TokenUsageJsonLine(
                        now.AddMinutes(-50),
                        750_000,
                        600_000,
                        360_000,
                        250_000,
                        200_000,
                        120_000,
                        150_000,
                        50_000,
                        0,
                        0),
                ]) + "\n");

            var reader = new CodexTokenUsageReader();
            var initial = reader.Refresh(directory, now);
            Equal(50_000L, CodexTokenUsageReader.TryParseLine(
                TokenUsageJsonLine(now, 250_000, 200_000, 120_000, 250_000, 200_000, 120_000, 50_000, 50_000),
                out var parsed) ? parsed!.OutputTokens : null,
                "token events expose cumulative output without double-counting reasoning");
            Equal(1.4464m, initial.Summary!.TodaySpend!.ApiEquivalentUsd, "today estimate follows model changes in the JSONL stream");
            Equal(0.0784m, initial.Summary.YesterdaySpend!.ApiEquivalentUsd, "yesterday uses the previous local calendar day");
            Equal(1.5248m, initial.Summary.Last30DaysSpend!.ApiEquivalentUsd, "30d includes today and yesterday local-day buckets");
            Equal(true, initial.Summary.TodaySpend.IsFullyPriced, "known standard-tier model usage is fully priced");
            Equal(
                CodexTokenUsageIndex.CurrentSpendAccountingVersion,
                initial.Index.Files.Single().SpendAccountingVersion,
                "spend scanner persists its accounting version");

            File.AppendAllText(
                path,
                TokenTurnContextJsonLine(now.AddMinutes(-40), "gpt-5.4") + "\n"
                + TokenUsageJsonLine(
                    now.AddMinutes(-30),
                    1_000_000,
                    800_000,
                    480_000,
                    250_000,
                    200_000,
                    120_000,
                    200_000,
                    50_000,
                    0,
                    0) + "\n");
            var appended = reader.Refresh(directory, now);
            Equal(2.4264m, appended.Summary!.TodaySpend!.ApiEquivalentUsd, "incremental scan prices only appended requests and preserves model context");
            var resumed = new CodexTokenUsageReader(appended.Index).Refresh(directory, now);
            Equal(2.4264m, resumed.Summary!.TodaySpend!.ApiEquivalentUsd, "persisted daily model buckets resume without duplication");
            Equal(false, resumed.Changed, "unchanged priced usage index does not churn");

            File.AppendAllText(
                path,
                TokenTurnContextJsonLine(now.AddMinutes(-20), "future-unpriced-model") + "\n"
                + TokenUsageJsonLine(
                    now.AddMinutes(-10),
                    1_250_000,
                    1_000_000,
                    600_000,
                    250_000,
                    200_000,
                    120_000,
                    250_000,
                    50_000,
                    0,
                    0) + "\n");
            var mixed = reader.Refresh(directory, now);
            Equal(2.4264m, mixed.Summary!.TodaySpend!.ApiEquivalentUsd, "unknown model usage does not change the known estimated amount");
            Equal(250_000L, mixed.Summary.TodaySpend.UnpricedTokens, "unknown model tokens remain visible as unpriced coverage");
            Equal(true, mixed.Summary.TodaySpend.IsPartiallyPriced, "mixed known and unknown model usage displays as a lower-bound estimate");

            var partialTailHome = Path.Combine(directory, "partial-tail-home");
            var partialTailSessions = Path.Combine(partialTailHome, "sessions");
            Directory.CreateDirectory(partialTailSessions);
            var partialTailPath = Path.Combine(partialTailSessions, "partial-tail.jsonl");
            File.WriteAllText(
                partialTailPath,
                TokenSessionMetaJsonLine(now.AddHours(-1), "gpt-5.6-sol") + "\n"
                + TokenUsageJsonLine(
                    now.AddMinutes(-50),
                    1_000,
                    800,
                    100,
                    1_000,
                    800,
                    100,
                    200,
                    200,
                    0,
                    0) + "\n");
            var partialTailReader = new CodexTokenUsageReader();
            var partialTailInitial = partialTailReader.Refresh(partialTailHome, now);
            Equal(0.00684m, partialTailInitial.Summary!.TodaySpend!.ApiEquivalentUsd, "complete JSONL lines are priced before an append");
            var completeCursor = partialTailInitial.Index.Files.Single().SpendScannedLength;
            Equal(new FileInfo(partialTailPath).Length, completeCursor, "spend cursor records the last complete newline");
            var appendedLine = TokenUsageJsonLine(
                now.AddMinutes(-40),
                2_000,
                1_600,
                200,
                1_000,
                800,
                100,
                400,
                200,
                0,
                0);
            var split = appendedLine.Length / 2;
            File.AppendAllText(partialTailPath, appendedLine[..split]);
            var partialTailPending = partialTailReader.Refresh(partialTailHome, now);
            Equal(0.00684m, partialTailPending.Summary!.TodaySpend!.ApiEquivalentUsd, "unterminated JSONL tails are not consumed");
            Equal(completeCursor, partialTailPending.Index.Files.Single().SpendScannedLength, "unterminated tails leave the spend cursor at the prior newline");
            File.AppendAllText(partialTailPath, appendedLine[split..] + "\n");
            var partialTailCompleted = partialTailReader.Refresh(partialTailHome, now);
            Equal(0.01368m, partialTailCompleted.Summary!.TodaySpend!.ApiEquivalentUsd, "a completed JSONL tail is priced exactly once");
            var partialTailStore = new AppSettingsStore(Path.Combine(directory, "partial-tail-state"));
            partialTailStore.SaveCodexTokenUsageIndex(partialTailCompleted.Index);
            var partialTailResumed = new CodexTokenUsageReader(
                    partialTailStore.LoadCodexTokenUsageIndex())
                .Refresh(partialTailHome, now);
            Equal(0.01368m, partialTailResumed.Summary!.TodaySpend!.ApiEquivalentUsd, "persisted spend cursors resume without duplicating a completed tail");

            var unknownCacheWriteHome = Path.Combine(directory, "unknown-cache-write-home");
            var unknownCacheWriteSessions = Path.Combine(unknownCacheWriteHome, "sessions");
            Directory.CreateDirectory(unknownCacheWriteSessions);
            var unknownCacheWritePath = Path.Combine(
                unknownCacheWriteSessions,
                "unknown-cache-write.jsonl");
            File.WriteAllText(
                unknownCacheWritePath,
                TokenSessionMetaJsonLine(now.AddHours(-1), "gpt-5.6-sol") + "\n"
                + TokenUsageJsonLine(
                    now.AddMinutes(-50),
                    1_000,
                    800,
                    100,
                    1_000,
                    800,
                    100,
                    200,
                    200) + "\n");
            var unknownCacheWriteReader = new CodexTokenUsageReader();
            var unknownCacheWriteInitial = unknownCacheWriteReader.Refresh(unknownCacheWriteHome, now);
            Equal<decimal?>(null, unknownCacheWriteInitial.Summary!.TodaySpend!.ApiEquivalentUsd, "missing cache-write counters are not fabricated as zero");
            Equal(1_000L, unknownCacheWriteInitial.Summary.TodaySpend.UnpricedTokens, "requests with unknown cache writes remain visibly unpriced");
            File.AppendAllText(
                unknownCacheWritePath,
                TokenUsageJsonLine(
                    now.AddMinutes(-40),
                    2_000,
                    1_600,
                    200,
                    1_000,
                    800,
                    100,
                    400,
                    200,
                    0,
                    0) + "\n");
            var knownnessTransition = unknownCacheWriteReader.Refresh(unknownCacheWriteHome, now);
            Equal<decimal?>(null, knownnessTransition.Summary!.TodaySpend!.ApiEquivalentUsd, "an unknown-to-known cache-write transition does not fabricate its first delta");
            Equal(2_000L, knownnessTransition.Summary.TodaySpend.UnpricedTokens, "the transition request remains unpriced");
            File.AppendAllText(
                unknownCacheWritePath,
                TokenUsageJsonLine(
                    now.AddMinutes(-30),
                    3_000,
                    2_400,
                    300,
                    1_000,
                    800,
                    100,
                    600,
                    200,
                    0,
                    0) + "\n");
            var knownCacheWrite = unknownCacheWriteReader.Refresh(unknownCacheWriteHome, now);
            Equal(0.00684m, knownCacheWrite.Summary!.TodaySpend!.ApiEquivalentUsd, "later explicit-zero cache-write deltas recover normal pricing");
            Equal(2_000L, knownCacheWrite.Summary.TodaySpend.UnpricedTokens, "unknown historical requests remain marked as a lower-bound gap");
            Equal(true, knownCacheWrite.Summary.TodaySpend.IsPartiallyPriced, "known and unknown cache-write coverage displays as partial");
            var knownCacheWriteResumed = new CodexTokenUsageReader(knownCacheWrite.Index)
                .Refresh(unknownCacheWriteHome, now);
            Equal(0.00684m, knownCacheWriteResumed.Summary!.TodaySpend!.ApiEquivalentUsd, "cache-write knownness resumes without duplicate pricing");

            var historicalHome = Path.Combine(directory, "historical-home");
            var historicalSessions = Path.Combine(historicalHome, "sessions");
            Directory.CreateDirectory(historicalSessions);
            var historicalPath = Path.Combine(historicalSessions, "historical.jsonl");
            var historicalAt = now.AddDays(-120);
            File.WriteAllText(
                historicalPath,
                TokenSessionMetaJsonLine(historicalAt.AddMinutes(-5), "gpt-5.6-sol") + "\n"
                + TokenUsageJsonLine(
                    historicalAt,
                    1_000,
                    800,
                    100,
                    1_000,
                    800,
                    100,
                    200,
                    200,
                    0,
                    0) + "\n");
            File.SetLastWriteTimeUtc(historicalPath, historicalAt.UtcDateTime);
            var historical = new CodexTokenUsageReader().Refresh(historicalHome, now);
            var historicalFile = historical.Index.Files.Single();
            Equal(0, historicalFile.DailyModelUsage!.Count, "expired closed sessions produce no retained spend buckets");
            Equal<long?>(null, historicalFile.SpendLastTotalTokens, "expired closed sessions skip the full spend-state replay");
            Equal(new FileInfo(historicalPath).Length, historicalFile.SpendScannedLength, "pruned sessions retain an append-safe newline cursor");

            var cacheWriteHome = Path.Combine(directory, "cache-write-home");
            var cacheWriteSessions = Path.Combine(cacheWriteHome, "sessions");
            Directory.CreateDirectory(cacheWriteSessions);
            File.WriteAllText(
                Path.Combine(cacheWriteSessions, "cache-write.jsonl"),
                TokenSessionMetaJsonLine(now.AddHours(-1), "gpt-5.6-sol") + "\n"
                + TokenUsageJsonLine(
                    now,
                    1_100_000,
                    1_000_000,
                    400_000,
                    1_100_000,
                    1_000_000,
                    400_000,
                    100_000,
                    100_000,
                    100_000,
                    100_000) + "\n");
            var cacheWriteSummary = new CodexTokenUsageReader().Refresh(cacheWriteHome, now).Summary!;
            Equal(100_000L, cacheWriteSummary.TodaySpend!.CacheWriteInputTokens, "spend scanner retains cache-write input tokens");
            Equal(8.32m, cacheWriteSummary.TodaySpend.ApiEquivalentUsd, "spend scanner prices cache-write input and long context separately");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexSpendHistoryProjection()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-codex-spend-history-{Guid.NewGuid():N}");
        var sessions = Path.Combine(directory, "sessions");
        Directory.CreateDirectory(sessions);
        try
        {
            var localClock = DateTime.SpecifyKind(
                new DateTime(2026, 8, 30, 12, 0, 0),
                DateTimeKind.Unspecified);
            var now = new DateTimeOffset(localClock, TimeZoneInfo.Local.GetUtcOffset(localClock));

            void WriteSpendSession(
                string fileName,
                DateTimeOffset capturedAt,
                string model,
                long inputTokens,
                long cachedInputTokens,
                long outputTokens,
                string? serviceTier = null)
            {
                var totalTokens = checked(inputTokens + outputTokens);
                var lines = new List<string>
                {
                    TokenSessionMetaJsonLine(capturedAt.AddMinutes(-5), model),
                };
                if (serviceTier is not null)
                {
                    lines.Add(TokenTurnContextJsonLine(
                        capturedAt.AddMinutes(-2),
                        model,
                        serviceTier));
                }
                lines.Add(TokenUsageJsonLine(
                    capturedAt,
                    totalTokens,
                    inputTokens,
                    cachedInputTokens,
                    totalTokens,
                    inputTokens,
                    cachedInputTokens,
                    outputTokens,
                    outputTokens,
                    0,
                    0));
                var path = Path.Combine(sessions, fileName);
                File.WriteAllText(path, string.Join('\n', lines) + "\n");
                File.SetLastWriteTimeUtc(path, capturedAt.UtcDateTime);
            }

            WriteSpendSession(
                "oldest-alias.jsonl",
                now.AddDays(-29),
                "gpt-5.6",
                1_000,
                200,
                200);
            WriteSpendSession(
                "recent-canonical.jsonl",
                now.AddDays(-6),
                "gpt-5.6-sol",
                2_000,
                400,
                400);
            const string sensitiveModel = @"C:\Users\person\private\model.json";
            WriteSpendSession(
                "unknown-path.jsonl",
                now.AddDays(-1),
                sensitiveModel,
                100,
                20,
                20);
            WriteSpendSession(
                "today-priced.jsonl",
                now,
                "gpt-5.4",
                3_000,
                600,
                600);
            WriteSpendSession(
                "today-nonstandard-tier.jsonl",
                now.AddMinutes(1),
                "gpt-5.4",
                500,
                100,
                100,
                "priority");

            var initial = new CodexTokenUsageReader().Refresh(directory, now.AddMinutes(2));
            var history = initial.Summary!.SpendHistory!;
            Equal(30, history.Days.Count, "spend history always projects exactly 30 local calendar days");
            Equal("2026-08-01", history.Days[0].LocalDate, "spend history begins 29 local days before today");
            Equal("2026-08-30", history.Days[^1].LocalDate, "spend history ends on the current local day");
            for (var index = 1; index < history.Days.Count; index++)
            {
                var previous = DateOnly.ParseExact(
                    history.Days[index - 1].LocalDate,
                    "yyyy-MM-dd",
                    CultureInfo.InvariantCulture);
                var current = DateOnly.ParseExact(
                    history.Days[index].LocalDate,
                    "yyyy-MM-dd",
                    CultureInfo.InvariantCulture);
                Equal(previous.AddDays(1), current, $"spend history day {index} follows its predecessor");
            }
            Equal(26, history.Days.Count(day => !day.Spend.HasUsage), "missing local days remain explicit empty buckets");
            Equal(
                false,
                history.Days.Single(day => day.LocalDate == "2026-08-02").Spend.HasUsage,
                "an interior missing day is not collapsed out of the chart");

            Equal(6_720L, history.Last7DaysSpend.TotalTokens, "7d spend includes today and the six prior local days");
            Equal(6_000L, history.Last7DaysSpend.PricedTokens, "7d spend retains priced coverage");
            Equal(720L, history.Last7DaysSpend.UnpricedTokens, "7d spend retains unknown-model and nonstandard-tier coverage");
            Equal(true, history.Last7DaysSpend.IsPartiallyPriced, "mixed 7d coverage is visibly partial");

            var yesterday = history.Days.Single(day => day.LocalDate == "2026-08-29").Spend;
            Equal(false, yesterday.HasPricedUsage, "unknown-only days never look like zero-dollar priced usage");
            Equal(true, yesterday.HasUnpricedUsage, "unknown-only days preserve unpriced coverage");
            Equal<decimal?>(null, yesterday.ApiEquivalentUsd, "unknown-only days expose no dollar estimate");
            var today = history.Days[^1].Spend;
            Equal(true, today.IsPartiallyPriced, "standard and nonstandard tier usage on one day remains partial");
            Equal(3_600L, today.PricedTokens, "today's standard-tier tokens remain priced");
            Equal(600L, today.UnpricedTokens, "today's nonstandard-tier tokens remain unpriced");

            var canonical = history.Models.Single(model => model.Model == "gpt-5.6-sol");
            Equal(3_600L, canonical.Spend.TotalTokens, "model aliases merge into one canonical history row");
            Equal(1, history.Models.Count(model => model.Model == "gpt-5.6-sol"), "canonical model history has no alias duplicate");
            var sanitized = history.Models.Single(model => model.Model == "unknown");
            Equal(120L, sanitized.Spend.TotalTokens, "sanitized model rows retain aggregate usage");
            Equal(false, history.Models.Any(model => model.Model.Contains("person", StringComparison.OrdinalIgnoreCase)), "model history never exposes path components");
            Equal(false, history.Models.Any(model => model.Model.Contains('\\')), "model history never exposes a filesystem path");

            var resumed = new CodexTokenUsageReader(initial.Index).Refresh(directory, now.AddMinutes(2));
            Equal(false, resumed.Changed, "unchanged spend history index does not churn");
            Equal(30, resumed.Summary!.SpendHistory!.Days.Count, "persisted history resumes with the fixed 30-day shape");
            Equal(
                3_600L,
                resumed.Summary.SpendHistory.Models.Single(model => model.Model == "gpt-5.6-sol").Spend.TotalTokens,
                "persisted canonical history resumes without duplicate usage");

            var cached = new CodexTokenUsageReader(initial.Index).Snapshot(now.AddMinutes(3));
            var cachedHistory = cached!.SpendHistory!;
            var latestIndexedWriteAt = new DateTimeOffset(
                initial.Index.Files.Max(file => file.LastWriteTimeUtcTicks),
                TimeSpan.Zero);
            Equal(
                latestIndexedWriteAt,
                cached.CapturedAt,
                "startup snapshot retains the latest indexed file timestamp");
            Equal(
                true,
                cached.CapturedAt < now.AddMinutes(3),
                "startup snapshot does not claim it was sampled at process start");
            Equal(
                now.AddMinutes(2),
                initial.Summary.CapturedAt,
                "successful background refresh is marked current at its observation time");
            Equal(30, cachedHistory.Days.Count, "persisted history is available before a rollout rescan");
            Equal(
                initial.Summary.TodaySpend!.ApiEquivalentUsd,
                cached.TodaySpend!.ApiEquivalentUsd,
                "startup snapshot restores the latest priced day immediately");
            Equal(
                history.Last7DaysSpend.TotalTokens,
                cachedHistory.Last7DaysSpend.TotalTokens,
                "startup snapshot restores the seven-day history immediately");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestCodexStartupCacheActivation()
    {
        var now = DateTimeOffset.Parse("2026-08-30T08:00:00Z", CultureInfo.InvariantCulture);
        var cached = new CodexTokenUsageSummary(
            12,
            34,
            1,
            now.AddMinutes(-20));
        var calls = new List<string>();
        PluginDataSnapshot? published = null;

        var refreshRequested = QuotaApplicationContext.ApplyCodexUsageActivityTransition(
            wasActive: false,
            isActive: true,
            cached,
            requestRefresh: true,
            summary => calls.Add(summary is null ? "clear" : "set"),
            (summary, isCached) =>
            {
                calls.Add("publish");
                published = ZGSTokenBar.PluginAdapters.CorePluginProjection.CodexUsage(
                    "zgstokenbar.usage.codex-local",
                    summary,
                    now,
                    isCached);
            },
            () => calls.Add("refresh"));

        Equal(true, refreshRequested, "delayed Codex activation schedules its background refresh");
        Equal(
            "set,publish,refresh",
            string.Join(',', calls),
            "delayed Codex activation restores UI and publishes cache before background refresh");
        Equal(
            PluginHealthCode.Cached,
            published!.Health.Code,
            "delayed activation publishes persisted usage with cached health");
        Equal(
            cached.CapturedAt,
            published.Health.SampledAt,
            "cached plugin health retains the persisted observation time");

        calls.Clear();
        refreshRequested = QuotaApplicationContext.ApplyCodexUsageActivityTransition(
            wasActive: true,
            isActive: true,
            cached,
            requestRefresh: true,
            summary => calls.Add(summary is null ? "clear" : "set"),
            (_, _) => calls.Add("publish"),
            () => calls.Add("refresh"));
        Equal(false, refreshRequested, "unchanged active state does not schedule duplicate refresh work");
        Equal(0, calls.Count, "unchanged active state does not republish the startup cache");

        calls.Clear();
        refreshRequested = QuotaApplicationContext.ApplyCodexUsageActivityTransition(
            wasActive: true,
            isActive: false,
            cached,
            requestRefresh: true,
            summary => calls.Add(summary is null ? "clear" : "set"),
            (_, _) => calls.Add("publish"),
            () => calls.Add("refresh"));
        Equal(true, refreshRequested, "deactivation keeps the provider refresh request");
        Equal(
            "clear,refresh",
            string.Join(',', calls),
            "deactivation clears visible usage without republishing cached data");

        var current = cached with { CapturedAt = now };
        var refreshed = ZGSTokenBar.PluginAdapters.CorePluginProjection.CodexUsage(
            "zgstokenbar.usage.codex-local",
            current,
            now);
        Equal(
            PluginHealthCode.Current,
            refreshed.Health.Code,
            "successful background refresh replaces cached health with current health");
    }

    static void TestCodexRolloutFixtureCli()
    {
        var now = DateTimeOffset.Parse("2026-07-31T12:00:00Z");
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-rollout-cli-{Guid.NewGuid():N}");
        var sessions = Path.Combine(directory, "sessions");
        Directory.CreateDirectory(sessions);
        try
        {
            var resetAt = now.AddDays(4);
            var card = RolloutCard(
                "codex.fixture",
                now,
                new QuotaWindow("7d", 11, resetAt, TimeSpan.FromDays(7)));
            var snapshot = RolloutSnapshot(now, card);
            File.WriteAllText(
                Path.Combine(directory, "live-snapshot.json"),
                JsonSerializer.Serialize(snapshot, new JsonSerializerOptions
                {
                    PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
                }));
            var rolloutPath = Path.Combine(sessions, "fixture.jsonl");
            File.WriteAllLines(
                rolloutPath,
                [
                    RolloutJsonLine(new CodexRolloutRateLimitEvent(
                        now.AddMinutes(-30),
                        null,
                        new CodexRolloutRateLimitWindow(10, 10080, resetAt))),
                    RolloutJsonLine(new CodexRolloutRateLimitEvent(
                        now,
                        null,
                        new CodexRolloutRateLimitWindow(11, 10080, resetAt))),
                ]);
            File.SetLastWriteTimeUtc(rolloutPath, now.UtcDateTime);

            using var output = new StringWriter();
            using var error = new StringWriter();
            Equal(0, RunQuotaImportFixture(directory, output, error), "fixture CLI succeeds");
            Equal(string.Empty, error.ToString(), "fixture CLI keeps stderr empty");
            using var document = JsonDocument.Parse(output.ToString());
            Equal(1, document.RootElement.GetProperty("schemaVersion").GetInt32(), "fixture CLI schema");
            Equal(2, document.RootElement.GetProperty("sampleCount").GetInt32(), "fixture CLI sample count");
            Equal(1, document.RootElement.GetProperty("acceptedChains").GetInt32(), "fixture CLI matched chain count");
            Equal(1, document.RootElement.GetProperty("cards").GetArrayLength(), "fixture CLI anonymizes each card");
            Equal(
                false,
                output.ToString().Contains("codex.fixture", StringComparison.Ordinal),
                "fixture CLI does not print card keys");

            using var missingOutput = new StringWriter();
            using var missingError = new StringWriter();
            Equal(
                1,
                RunQuotaImportFixture(Path.Combine(directory, "missing"), missingOutput, missingError),
                "fixture CLI rejects missing directory");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static int RunQuotaImportFixture(string fixtureDirectory, TextWriter output, TextWriter error)
    {
        try
        {
            var directory = Path.GetFullPath(fixtureDirectory);
            var snapshotPath = Path.Combine(directory, "live-snapshot.json");
            if (!Directory.Exists(directory) || !File.Exists(snapshotPath))
            {
                error.WriteLine("quota-import-fixture: invalid_fixture");
                return 1;
            }

            var snapshot = JsonSerializer.Deserialize<QuotaSnapshot>(
                File.ReadAllText(snapshotPath),
                new JsonSerializerOptions { PropertyNameCaseInsensitive = true });
            if (snapshot is null)
            {
                error.WriteLine("quota-import-fixture: invalid_fixture");
                return 1;
            }

            var result = CodexRolloutQuotaImporter.Import(directory, snapshot, snapshot.CapturedAt);
            output.WriteLine(JsonSerializer.Serialize(new
            {
                schemaVersion = 1,
                result.CandidateFiles,
                result.ScannedFiles,
                result.ParsedLines,
                result.AcceptedEvents,
                result.AcceptedChains,
                result.AmbiguousChains,
                result.OversizedLines,
                sampleCount = result.Samples.Count,
                cards = result.Samples
                    .GroupBy(sample => sample.CardKey, StringComparer.Ordinal)
                    .OrderBy(group => group.Key, StringComparer.Ordinal)
                    .Select((group, index) => new
                    {
                        fixtureCard = index + 1,
                        sampleCount = group.Count(),
                    }),
            }, new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.CamelCase }));
            return 0;
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or JsonException)
        {
            error.WriteLine("quota-import-fixture: invalid_fixture");
            return 1;
        }
    }

    static QuotaCard RolloutCard(
        string key,
        DateTimeOffset capturedAt,
        params QuotaWindow[] windows) => new(
        key,
        ProviderKind.Codex,
        key,
        "Pro",
        "#10a37f",
        true,
        windows)
    {
        CapturedAt = capturedAt,
    };

    static QuotaSnapshot RolloutSnapshot(DateTimeOffset capturedAt, params QuotaCard[] cards) => new(
        cards,
        [new ProviderHealth(ProviderKind.Codex, true, "Current", ProviderHealthCode.Current)],
        capturedAt);

    static CodexRolloutRateLimitEvent RolloutEvent(
        DateTimeOffset capturedAt,
        double primaryUsed,
        DateTimeOffset primaryReset,
        double secondaryUsed,
        DateTimeOffset secondaryReset) => new(
        capturedAt,
        new CodexRolloutRateLimitWindow(primaryUsed, 300, primaryReset),
        new CodexRolloutRateLimitWindow(secondaryUsed, 10080, secondaryReset));

    static string RolloutJsonLine(CodexRolloutRateLimitEvent item) => JsonSerializer.Serialize(new
    {
        timestamp = item.CapturedAt,
        type = "event_msg",
        payload = new
        {
            type = "token_count",
            rate_limits = new
            {
                primary = RolloutWindowPayload(item.Primary),
                secondary = RolloutWindowPayload(item.Secondary),
            },
        },
    });

    static string RolloutTokenJsonLine(CodexRolloutRateLimitEvent item, long totalTokens) => JsonSerializer.Serialize(new
    {
        timestamp = item.CapturedAt,
        type = "event_msg",
        payload = new
        {
            type = "token_count",
            info = new
            {
                total_token_usage = new { total_tokens = totalTokens },
            },
            rate_limits = new
            {
                primary = RolloutWindowPayload(item.Primary),
                secondary = RolloutWindowPayload(item.Secondary),
            },
        },
    });

    static CodexQuotaTokenObservation TokenObservation(
        string cardKey,
        string windowLabel,
        TimeSpan duration,
        DateTimeOffset capturedAt,
        double usedPercent,
        DateTimeOffset reset,
        string sourceKey,
        long totalTokens) => new(
            cardKey,
            windowLabel,
            duration.Ticks,
            capturedAt,
            usedPercent,
            reset,
            sourceKey,
            totalTokens);

    static string TokenSessionMetaJsonLine(DateTimeOffset timestamp, string? model = null) => JsonSerializer.Serialize(new
    {
        timestamp = timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture),
        type = "session_meta",
        payload = new { type = "session_meta", model },
    });

    static string TokenTurnContextJsonLine(
        DateTimeOffset timestamp,
        string model,
        string? serviceTier = null) => JsonSerializer.Serialize(new
    {
        timestamp = timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture),
        type = "turn_context",
        payload = new { type = "turn_context", model, service_tier = serviceTier },
    });

    static string TokenForkSessionMetaJsonLine(
        DateTimeOffset timestamp,
        string sessionId,
        string parentThreadId) => JsonSerializer.Serialize(new
    {
        timestamp = timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture),
        type = "session_meta",
        payload = new
        {
            id = sessionId,
            forked_from_id = parentThreadId,
            parent_thread_id = parentThreadId,
            timestamp = timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture),
            source = new
            {
                subagent = new
                {
                    thread_spawn = new { parent_thread_id = parentThreadId },
                },
            },
        },
    });

    static string TokenInterAgentMetadataJsonLine(DateTimeOffset timestamp) => JsonSerializer.Serialize(new
    {
        timestamp = timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture),
        type = "inter_agent_communication_metadata",
        payload = new { trigger_turn = true },
    });

    static string TokenUsageJsonLine(
        DateTimeOffset timestamp,
        long totalTokens,
        long? inputTokens = null,
        long? cachedInputTokens = null,
        long? lastTotalTokens = null,
        long? lastInputTokens = null,
        long? lastCachedInputTokens = null,
        long? outputTokens = null,
        long? lastOutputTokens = null,
        long? cacheWriteInputTokens = null,
        long? lastCacheWriteInputTokens = null) => JsonSerializer.Serialize(new
    {
        timestamp = timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture),
        type = "event_msg",
        payload = new
        {
            type = "token_count",
            info = new
            {
                total_token_usage = new
                {
                    total_tokens = totalTokens,
                    input_tokens = inputTokens,
                    cached_input_tokens = cachedInputTokens,
                    cache_write_input_tokens = cacheWriteInputTokens,
                    output_tokens = outputTokens,
                },
                last_token_usage = lastTotalTokens is null
                    ? null
                    : new
                    {
                        total_tokens = lastTotalTokens,
                        input_tokens = lastInputTokens,
                        cached_input_tokens = lastCachedInputTokens,
                        cache_write_input_tokens = lastCacheWriteInputTokens,
                        output_tokens = lastOutputTokens,
                    },
            },
        },
    });

    static object? RolloutWindowPayload(CodexRolloutRateLimitWindow? window) => window is null
        ? null
        : new
        {
            used_percent = window.UsedPercent,
            window_minutes = window.WindowMinutes,
            resets_at = window.ResetsAt?.ToUnixTimeSeconds(),
        };
}
