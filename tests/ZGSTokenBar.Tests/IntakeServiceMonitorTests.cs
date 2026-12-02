using System.Drawing;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Intake;
using ZGSTokenBar.Plugin.Router;

internal static class IntakeServiceMonitorTests
{
    internal static void Run(string? captures = null)
    {
        var context = SynchronizationContext.Current;
        try
        {
            CheckSshMonitorRemoved();
            CheckGatewaySummaryProjection();
            CheckEvidenceNotices();
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                CaptureCount(dpi, captures);
            }
        }
        finally { SynchronizationContext.SetSynchronizationContext(context); }
    }

    private static void CheckSshMonitorRemoved()
    {
        var appAssembly = typeof(IntakeObserverClient).Assembly;
        Check(appAssembly.GetManifestResourceStream("ZGSTokenBar.App.IntakeServiceRead.py") is null,
            "Legacy SSH SQLite collector script must no longer be embedded.");
        Check(appAssembly.GetType("ZGSTokenBar.App.IntakeServiceMonitorClient") is null,
            "Legacy SSH IntakeServiceMonitorClient must be removed.");
        Check(appAssembly.GetType("ZGSTokenBar.App.IntakeServiceMonitorForm") is null,
            "Duplicate IntakeServiceMonitorForm must be removed in favor of Zero OS + IntakeObserverForm.");
    }

    private static void CheckGatewaySummaryProjection()
    {
        var client = new IntakeObserverClient((args, _) =>
        {
            Check(args is ["counts"], "Summary badge reads the Gateway counts projection through zgs-ops CLI.");
            return Task.FromResult(Json("""
                {"pending_triage":1,"queued_execution":2,"running_execution":3,
                 "resource_waiting_execution":1,"reconciling_execution":0,
                 "blocked":4,"pending_acceptance":9}
                """));
        });
        var summary = client.LegacySummaryAsync(CancellationToken.None).GetAwaiter().GetResult();
        Check(summary.ProcessingCount == 7 && summary.PendingTriage == 1 && summary.QueuedExecution == 2
            && summary.RunningExecution == 3 && summary.Blocked == 4 && summary.PendingAcceptance == 9,
            "Gateway counts project active processing, blocked, and acceptance totals without SSH.");

        var invalidClient = new IntakeObserverClient((_, _) => Task.FromResult(Json("""{"pending_triage":-1}""")));
        Throws(() => invalidClient.LegacySummaryAsync(CancellationToken.None).GetAwaiter().GetResult());

        var emptyObjectClient = new IntakeObserverClient((_, _) => Task.FromResult(Json("""{}""")));
        Throws(() => emptyObjectClient.LegacySummaryAsync(CancellationToken.None).GetAwaiter().GetResult());
        Throws(() => emptyObjectClient.OverviewAsync(null, default).GetAwaiter().GetResult());
    }

    private static void CheckEvidenceNotices()
    {
        var folder = Directory.CreateTempSubdirectory("tokenbar-intake-review-");
        try
        {
            var item = new IntakeEvidenceRequest(Guid.NewGuid().ToString("D"), "LAB-1", "Which room showed the issue?");
            Check(new IntakeEvidenceNotices(folder.FullName).TakeNext([item]) == item, "A new question is reported.");
            var afterRestart = new IntakeEvidenceNotices(folder.FullName);
            Check(afterRestart.TakeNext([item]) is null, "The same question is suppressed after app restart.");
            var changed = item with { Question = "Which build was affected?" };
            Check(afterRestart.TakeNext([item, changed]) == changed, "A different evidence request can be reported.");

            var nested = Path.Combine(folder.FullName, "missing-sub");
            var capped = new IntakeEvidenceNotices(nested);
            for (var index = 0; index < IntakeEvidenceNotices.MaximumEntries + 15; index++)
            {
                var next = item with { Question = $"Question #{index}" };
                Check(capped.TakeNext([next]) == next, "Each unique question is accepted once.");
            }
            var lines = File.ReadAllLines(Path.Combine(nested, "intake-evidence-notices.v1"));
            Check(lines.Length == IntakeEvidenceNotices.MaximumEntries, "Notice dedup file stays bounded.");
            Check(new IntakeEvidenceNotices(nested).TakeNext([item with { Question = "Question #0" }]) is { },
                "Evicted oldest entry can be re-emitted once capacity rolls over.");
            Check(new IntakeEvidenceNotices(nested).TakeNext([item with { Question = $"Question #{IntakeEvidenceNotices.MaximumEntries + 14}" }]) is null,
                "Most recent entry remains suppressed.");
        }
        finally
        {
            if (Directory.Exists(folder.FullName)) folder.Delete(true);
        }
    }

    private static void CaptureCount(int dpi, string? captures)
    {
        using var bar = new BarForm(new AppSettings { EnableAnimations = false },
            QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: dpi);
        bar.SetPluginMiniCards([
            new(RouterPlugin.Id, "Router", RouterModuleTests.Card("running", 7), new Dictionary<string, string>()),
            new(IntakeObserverPlugin.Id, "自动分拣", IntakeObserverPlugin.Launcher, new Dictionary<string, string>())]);
        var bounds = bar.ClientSize;
        byte[] Render(int? count, bool save = false)
        {
            bar.SetIntakeProcessingCount(count);
            using var image = new Bitmap(bar.Width, bar.Height);
            bar.DrawToBitmap(image, new Rectangle(Point.Empty, image.Size));
            Check(bar.ClientSize == bounds, "A count update cannot change the taskbar footprint.");
            using var stream = new MemoryStream();
            image.Save(stream, System.Drawing.Imaging.ImageFormat.Png);
            if (save && captures is not null)
            {
                Directory.CreateDirectory(captures);
                var label = count?.ToString(System.Globalization.CultureInfo.InvariantCulture) ?? "unconfirmed";
                File.WriteAllBytes(Path.Combine(captures, $"intake-count-{label}-{dpi}.png"), stream.ToArray());
            }
            return stream.ToArray();
        }
        var launcher = Render(null);
        bar.SetIntakeServiceConfigured(true);
        var idle = Render(0, save: true);
        Check(launcher.SequenceEqual(idle), "An unconfigured launcher has the neutral icon rather than a failure state.");
        Check(!Render(null, save: true).SequenceEqual(idle), "An unconfirmed service visibly dims the icon.");
        Check(!idle.SequenceEqual(Render(12, save: true)), "A positive active count highlights the icon and paints the badge.");
        Check(Render(100, save: true).SequenceEqual(Render(101)), "Large counts are capped at 99+.");
    }

    private static JsonElement Json(string raw)
    {
        using var doc = JsonDocument.Parse(raw);
        return doc.RootElement.Clone();
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException("Check failed: " + message);
    }

    private static void Throws(Action action)
    {
        try { action(); }
        catch (Exception) { return; }
        throw new InvalidOperationException("Expected exception was not thrown.");
    }
}
