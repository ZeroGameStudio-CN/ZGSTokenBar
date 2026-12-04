using System.Drawing;
using System.Drawing.Imaging;
using System.Diagnostics;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal partial class Program
{
    static void TestSystemUsageSamplingMath()
    {
        var previousName = new string("Unity".ToCharArray());
        Equal(true, ReferenceEquals(previousName, SystemUsageMath.ProcessName("Unity.EXE", previousName)),
            "unchanged process names reuse the previous string after removing the extension");
        Equal("Code", SystemUsageMath.ProcessName("Code.exe", previousName),
            "a reused process ID with a different image does not keep its old name");
        Equal("Memory Compression", SystemUsageMath.ProcessName("Memory Compression", null),
            "system process names without extensions remain intact");
        Equal("unity", SystemUsageMath.ProcessName("unity.exe", previousName),
            "a casing change preserves the current image spelling");
        _ = SystemUsageMath.ProcessName("Unity.exe", previousName);
        var nameAllocationStart = GC.GetAllocatedBytesForCurrentThread();
        for (var index = 0; index < 1_000; index++) _ = SystemUsageMath.ProcessName("Unity.exe", previousName);
        Equal(0L, GC.GetAllocatedBytesForCurrentThread() - nameAllocationStart,
            "unchanged process names allocate no managed memory");
        var cpu = SystemUsageMath.CpuPercent(
            new CpuUsageTimes(100, 200, 100),
            new CpuUsageTimes(140, 280, 140));
        Equal(true, Math.Abs(66.6667 - cpu!.Value) < .001, "CPU usage subtracts idle time from total system time");
        Equal(true, Math.Abs(75 - SystemUsageMath.Percent(48, 64)!.Value) < .001, "memory usage is normalized to physical total");

        var gpu = SystemUsageMath.AggregateGpu(
        [
            new GpuCounterSample("pid_100_luid_0x00000000_0x00000001_phys_0_eng_0_engtype_3D", 35),
            new GpuCounterSample("pid_200_luid_0x00000000_0x00000001_phys_0_eng_0_engtype_3D#1", 25),
            new GpuCounterSample("pid_300_luid_0x00000000_0x00000001_phys_0_eng_1_engtype_Copy", 78),
            new GpuCounterSample("pid_400_luid_0x00000000_0x00000001_phys_0_eng_2_engtype_Compute", 0),
            new GpuCounterSample("malformed", 100),
        ]);
        Equal<double?>(78, gpu.Percent, "GPU uses the busiest physical engine instead of summing unlike engines");
        Equal("Copy", gpu.Engine, "GPU detail names the busiest engine");
        Equal(3, gpu.ProcessCount, "GPU detail counts active processes without counting idle instances");
        Equal<double>(
            78,
            gpu.ProcessEngines![new ProcessGpuEngineKey(300, new GpuEngineKey(0, 1, 0, 1))],
            "GPU process usage retains its physical engine identity");

        var processes = SystemUsageMath.AggregateProcesses(
        [
            new ProcessCounterSample(1, "build", TimeSpan.FromSeconds(2).Ticks, 100),
            new ProcessCounterSample(2, "browser", 0, 60),
            new ProcessCounterSample(3, "browser", 0, 40),
            new ProcessCounterSample(4, "editor", 0, 400),
        ],
        new Dictionary<int, ProcessCpuBaseline>
        {
            [1] = new("build", 0),
            [2] = new("browser", 0),
            [3] = new("browser", 0),
            [4] = new("editor", 0),
        },
        TimeSpan.FromSeconds(1),
        4,
        1_000,
        new Dictionary<ProcessGpuEngineKey, double>
        {
            [new(2, new GpuEngineKey(0, 1, 0, 0))] = 60,
            [new(3, new GpuEngineKey(0, 1, 0, 0))] = 15,
            [new(3, new GpuEngineKey(0, 1, 0, 1))] = 50,
        });
        Equal("browser", processes[0].Name, "process groups sort by their strongest whole-machine pressure");
        Equal(2, processes[0].ProcessCount, "same-name process instances are grouped");
        Equal<double?>(75, processes[0].GpuPercent, "same-name GPU totals sum only matching physical engines");
        Equal("build", processes[1].Name, "machine-normalized CPU pressure participates in sorting");
        Equal("editor", processes[2].Name, "working-set share participates in sorting");
        Equal<double?>(null, SystemUsageMath.AggregateProcesses(
            [new ProcessCounterSample(5, "new", 1, 1)],
            new Dictionary<int, ProcessCpuBaseline>(),
            TimeSpan.FromSeconds(1),
            4,
            1_000,
            null)[0].CpuPercent,
            "the first process sample has no invented CPU value");

        using var sampler = new SystemUsageSampler();
        var snapshot = sampler.Sample();
        Equal(true, snapshot.MemoryTotalBytes > 0, "Windows physical memory sampling is available");
        Equal(
            true,
            snapshot.DiskActivePercent is null || snapshot.DiskActivePercent is >= 0 and <= 100,
            "disk active time is normalized when the counter is available");
        Equal(
            true,
            snapshot.DiskReadBytesPerSecond is null || snapshot.DiskReadBytesPerSecond >= 0,
            "disk read rate is non-negative when the counter is available");
        Equal(
            true,
            snapshot.DiskWriteBytesPerSecond is null || snapshot.DiskWriteBytesPerSecond >= 0,
            "disk write rate is non-negative when the counter is available");
        Equal(Environment.ProcessorCount, snapshot.LogicalProcessorCount, "logical processor detail comes from the runtime");
        Equal(0, snapshot.TopProcesses.Count, "hidden system usage does not enumerate process details");
        var detailedSnapshot = sampler.Sample(includeProcesses: true);
        Equal(true, detailedSnapshot.TopProcesses.Count is > 0 and <= 5, "interactive sampling returns at most five process groups");
        Equal(true, detailedSnapshot.TopProcesses.All(process => process.ProcessCount > 0), "native process groups retain instance counts");
        Equal(
            true,
            detailedSnapshot.TopProcesses.Any(process => process.PrivateWorkingSetBytes > 0),
            "native process snapshot exposes private working-set memory");
    }

    static void TestNativeWindowLifecycle()
    {
        Exception? failure = null;
        using var finished = new ManualResetEventSlim();
        var thread = new Thread(() =>
        {
            try
            {
                var uiThread = Environment.CurrentManagedThreadId;
                var primary = System.Windows.Forms.Screen.PrimaryScreen;
                var bounds = primary?.Bounds ?? new Rectangle(0, 0, 1920, 1080);
                var workingArea = primary?.WorkingArea ?? new Rectangle(0, 0, 1920, 1040);
                var deviceName = primary?.DeviceName ?? @"\\.\DISPLAY1";
                var topology = DisplayTopology.CreateSnapshot(
                    "console",
                    [new(deviceName, "path:lifecycle-monitor", true, bounds, workingArea)]);
                var settings = new AppSettings
                {
                    TaskbarDocked = false,
                    EnableAnimations = false,
                    PlacementProfiles = new Dictionary<string, WindowPlacementProfile>(StringComparer.Ordinal)
                    {
                        [topology.Key] = new()
                        {
                            IsDocked = false,
                            DockedMonitorKey = topology.Primary.MonitorKey,
                            TaskbarPositions = new(StringComparer.Ordinal)
                            {
                                [topology.Primary.MonitorKey] = .5,
                            },
                            FloatingMonitorKey = topology.Primary.MonitorKey,
                            FloatingX = .5,
                            FloatingY = .25,
                        },
                    },
                };
                var snapshot = new QuotaSnapshot([], [], DateTimeOffset.UtcNow);
                var captureSync = new object();
                var captureThreads = new HashSet<int>();
                var activeCaptures = 0;
                var maximumActiveCaptures = 0;
                var captureCount = 0;
                DisplayTopologySnapshot Capture()
                {
                    lock (captureSync)
                    {
                        activeCaptures++;
                        maximumActiveCaptures = Math.Max(maximumActiveCaptures, activeCaptures);
                        captureThreads.Add(Environment.CurrentManagedThreadId);
                        captureCount++;
                    }
                    Thread.Sleep(20);
                    lock (captureSync) activeCaptures--;
                    return topology;
                }

                using (var form = new BarForm(settings, snapshot, topologyCapture: Capture))
                {
                    form.Opacity = 0;
                    var handle = form.Handle;
                    Equal(true, handle != 0 && NativeWindowMethods.IsWindow(handle), "real production HWND is created");
                    for (var index = 0; index < 4; index++)
                    {
                        _ = NativeWindowMethods.SendMessage(handle, 0x007E, 0, 0);
                    }
                    Equal(
                        true,
                        PumpWindowMessagesUntil(
                            () => form.ActiveTopologyForAcceptance is not null
                                && !form.TopologyCaptureRunningForAcceptance,
                            TimeSpan.FromSeconds(5)),
                        "WndProc display refresh settles a background topology");
                    lock (captureSync)
                    {
                        Equal(true, captureCount >= 2, "topology stability requires two matching captures");
                        Equal(1, maximumActiveCaptures, "topology capture remains single-flight");
                        Equal(false, captureThreads.Contains(uiThread), "topology probes never execute on the UI thread");
                    }
                    Equal(true, form.DeviceDpi > 0, "real HWND resolves a positive DPI");
                    Equal(true, form.Region is not null, "DPI-aware window region is applied");
                    form.Show();
                    System.Windows.Forms.Application.DoEvents();
                    Equal(true, form.Visible, "production form show path succeeds");
                    form.Hide();
                    System.Windows.Forms.Application.DoEvents();
                    Equal(false, form.Visible, "production form hide path succeeds");
                    form.HideToTray();

                    var remoteTopology = DisplayTopology.CreateSnapshot(
                        "rdp", [new(deviceName, "path:lifecycle-monitor", true, bounds, workingArea)]);
                    topology = remoteTopology;
                    _ = NativeWindowMethods.SendMessage(handle, 0x02B1, 3, 0);
                    Equal(true, PumpWindowMessagesUntil(
                        () => form.ActiveTopologyForAcceptance?.SessionClass == "rdp"
                            && !form.TopologyCaptureRunningForAcceptance,
                        TimeSpan.FromSeconds(5)), "a session reconnect refreshes placement without a display-change message");
                    Equal(false, form.Visible, "session refresh preserves a hidden window");
                    Equal(true, form.ScreenBounds.Width > 0, "inspection resolves native screen bounds");
                }

                using var delayedCaptureEntered = new ManualResetEventSlim();
                using var releaseDelayedCapture = new ManualResetEventSlim();
                DisplayTopologySnapshot DelayedCapture()
                {
                    delayedCaptureEntered.Set();
                    releaseDelayedCapture.Wait(TimeSpan.FromSeconds(5));
                    return topology;
                }
                var delayedForm = new BarForm(settings, snapshot, topologyCapture: DelayedCapture);
                var delayedHandle = delayedForm.Handle;
                Equal(true, delayedCaptureEntered.Wait(TimeSpan.FromSeconds(5)), "delayed topology capture starts");
                delayedForm.Dispose();
                releaseDelayedCapture.Set();
                Equal(
                    true,
                    PumpWindowMessagesUntil(
                        () => !delayedForm.TopologyCaptureRunningForAcceptance,
                        TimeSpan.FromSeconds(5)),
                    "disposed form drains its delayed capture without a UI commit");
                Equal<DisplayTopologySnapshot?>(
                    null,
                    delayedForm.ActiveTopologyForAcceptance,
                    "disposed form discards delayed topology results");
                Equal(false, NativeWindowMethods.IsWindow(delayedHandle), "dispose destroys the real HWND");
            }
            catch (Exception exception)
            {
                failure = exception;
            }
            finally
            {
                finished.Set();
            }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.IsBackground = true;
        thread.Start();
        if (!finished.Wait(TimeSpan.FromSeconds(20)) || !thread.Join(TimeSpan.FromSeconds(2)))
        {
            throw new TimeoutException("Native HWND lifecycle acceptance did not finish.");
        }
        if (failure is not null) throw new InvalidOperationException("Native HWND lifecycle acceptance failed.", failure);
    }

    static bool PumpWindowMessagesUntil(Func<bool> condition, TimeSpan timeout)
    {
        var started = Stopwatch.GetTimestamp();
        while (!condition())
        {
            if (Stopwatch.GetElapsedTime(started) >= timeout) return false;
            System.Windows.Forms.Application.DoEvents();
            Thread.Sleep(10);
        }
        System.Windows.Forms.Application.DoEvents();
        return true;
    }

    static void TestTaskbarPopoverMotionGeometry()
    {
        var anchor = new Point(100, 200);
        Equal(new Point(100, 197), TaskbarPopoverMath.OffsetFromAnchor(anchor, PopoverTailSide.Top, 3), "top entrance offset");
        Equal(new Point(103, 200), TaskbarPopoverMath.OffsetFromAnchor(anchor, PopoverTailSide.Right, 3), "right entrance offset");
        Equal(new Point(97, 200), TaskbarPopoverMath.OffsetFromAnchor(anchor, PopoverTailSide.Left, 3), "left entrance offset");
        Equal(new Point(100, 203), TaskbarPopoverMath.OffsetFromAnchor(anchor, PopoverTailSide.Bottom, 3), "bottom entrance offset");
        Equal(new Point(13, 23), TaskbarPopoverMath.Interpolate(new(10, 20), new(20, 30), .3), "motion interpolation keeps existing rounding");
        Equal(0d, TaskbarPopoverMath.EntranceEase(0), "entrance easing starts at zero");
        Equal(1d, TaskbarPopoverMath.EntranceEase(1), "entrance easing ends at one");
        Equal(0d, TaskbarPopoverMath.ExitEase(0), "exit easing starts at zero");
        Equal(1d, TaskbarPopoverMath.ExitEase(1), "exit easing ends at one");

        var topBody = TaskbarPopoverMath.BodyBounds(PopoverTailSide.Top, 300, 120, 8);
        Equal(new RectangleF(0, 8, 300, 120), topBody, "top tail reserves vertical body space");
        var leftBody = TaskbarPopoverMath.BodyBounds(PopoverTailSide.Left, 300, 120, 8);
        Equal(new RectangleF(8, 0, 300, 120), leftBody, "left tail reserves horizontal body space");
        var bottomTail = TaskbarPopoverMath.TailPoints(PopoverTailSide.Bottom, new(0, 0, 300, 120), 90, 8);
        Equal(new PointF(90, 127.5f), bottomTail[1], "bottom tail tip remains pixel-aligned");
        var rightTail = TaskbarPopoverMath.TailPoints(PopoverTailSide.Right, new(0, 0, 300, 120), 60, 8);
        Equal(new PointF(307.5f, 60), rightTail[1], "right tail tip remains pixel-aligned");
    }

    static void TestSystemUsageBackgroundSerialization()
    {
        using var gate = new SemaphoreSlim(1, 1);
        using var entered = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        var callerThread = Environment.CurrentManagedThreadId;
        var sampleThread = callerThread;
        var sampleCount = 0;
        var publishCount = 0;
        var includeProcessesObserved = false;
        var snapshot = new SystemUsageSnapshot(
            72, null, null, null, null, null, 0, 1, DateTimeOffset.Parse("2026-08-23T08:00:00Z"));
        SystemUsageSnapshot Sample(bool includeProcesses)
        {
            sampleThread = Environment.CurrentManagedThreadId;
            includeProcessesObserved = includeProcesses;
            Interlocked.Increment(ref sampleCount);
            entered.Set();
            release.Wait(TimeSpan.FromSeconds(5));
            return snapshot;
        }

        void Publish(SystemUsageSnapshot actual)
        {
            Equal(0, gate.CurrentCount, "the sampling slot stays occupied until publication");
            Equal(snapshot, actual, "publication receives the completed background sample");
            Interlocked.Increment(ref publishCount);
        }

        var context = SynchronizationContext.Current;
        Task first;
        try
        {
            SynchronizationContext.SetSynchronizationContext(null);
            first = SystemUsageSampling.TrySampleAsync(gate, Sample, Publish, includeProcesses: true, CancellationToken.None);
        }
        finally
        {
            SynchronizationContext.SetSynchronizationContext(context);
        }

        try
        {
            Equal(true, entered.Wait(TimeSpan.FromSeconds(5)), "background system sampling starts");
            for (var tick = 0; tick < 3; tick++)
            {
                SystemUsageSampling.TrySampleAsync(gate, Sample, Publish, includeProcesses: false, CancellationToken.None)
                    .GetAwaiter()
                    .GetResult();
            }
            Equal(0, publishCount, "skipped ticks do not publish while the active sample is pending");
        }
        finally
        {
            release.Set();
        }

        first.GetAwaiter().GetResult();
        Equal(1, sampleCount, "overview and detail sampling share one serialization gate");
        Equal(1, publishCount, "a slow accepted sample is published despite overlapping refresh ticks");
        Equal(1, gate.CurrentCount, "publication releases the sampling slot");
        Equal(false, callerThread == sampleThread, "system sampling does not execute on the caller UI thread");
        Equal(true, includeProcessesObserved, "detail sampling intent reaches the sampler");
    }

    static void TestSystemUsagePopoverPresentation()
    {
        var snapshot = SystemUsagePresentationFixture();
        var chinese = NativeText.For("zh-CN");
        Equal("32 个逻辑处理器", chinese.SystemUsageCpuDetail(32), "Chinese CPU detail is explicit");
        Equal(
            "42.0 / 64.0 GB · 可用 22.0 GB",
            chinese.SystemUsageMemoryDetail(
                snapshot.MemoryUsedBytes,
                snapshot.MemoryTotalBytes,
                snapshot.MemoryAvailableBytes),
            "Chinese memory detail includes used, total, and available values");
        Equal(
            "最忙 3D · 6 个活动进程",
            chinese.SystemUsageGpuDetail(snapshot.GpuPercent, snapshot.GpuEngine, snapshot.GpuProcessCount),
            "Chinese GPU detail includes the busiest engine and process count");
        Equal(
            "读 125 MB/s · 写 12.0 MB/s",
            chinese.SystemUsageDiskDetail(
                snapshot.DiskActivePercent,
                snapshot.DiskReadBytesPerSecond,
                snapshot.DiskWriteBytesPerSecond),
            "disk detail gives rates beside the separately rendered activity percentage");
        Equal("同名进程合计", chinese.SystemUsageTopProcesses, "Chinese process table states the grouped-total scope");
        Equal("Grouped totals", NativeText.For("en").SystemUsageTopProcesses, "English process table states the grouped-total scope");
        Equal("chrome ×12", chinese.SystemUsageProcessName("chrome", 12), "grouped process count is explicit");
        Equal("5 GB", SystemUsagePopoverForm.FormatProcessMemory(5UL * 1_073_741_824), "process memory uses GB");
        Equal("700 MB", SystemUsagePopoverForm.FormatProcessMemory(734_003_200), "process memory uses MB");
        Equal("<1 MB", SystemUsagePopoverForm.FormatProcessMemory(1), "small process memory remains explicit");

        using var popover = new SystemUsagePopoverForm();
        using var bitmap = popover.RenderForTest(
            new SystemUsagePopoverContent(snapshot, false),
            chinese,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
            96);
        Equal(
            new Size(SystemUsagePopoverForm.LogicalBodyWidth, SystemUsagePopoverForm.LogicalBodyHeight + 8),
            bitmap.Size,
            "system usage popover renders at the deterministic logical size");
        Equal(
            true,
            Enumerable.Range(0, bitmap.Width)
                .Any(x => Enumerable.Range(0, bitmap.Height).Any(y => bitmap.GetPixel(x, y).A > 0)),
            "system usage popover produces visible pixels");
    }

    static SystemUsageSnapshot SystemUsagePresentationFixture() => new(
            78,
            42UL * 1_073_741_824,
            22UL * 1_073_741_824,
            64UL * 1_073_741_824,
            41,
            "3D",
            6,
            32,
            DateTimeOffset.Parse("2026-08-03T14:02:03+08:00"))
        {
            DiskActivePercent = 68,
            DiskReadBytesPerSecond = 125 * 1_048_576d,
            DiskWriteBytesPerSecond = 12 * 1_048_576d,
            TopProcesses =
            [
                new SystemProcessUsage("Unity", 3, 31, 5UL * 1_073_741_824, 38),
                new SystemProcessUsage("chrome", 12, 18, 3_382_312_960, 24),
                new SystemProcessUsage("Code", 7, 12, 1_932_735_283, 3),
                new SystemProcessUsage("MsMpEng", 1, 8, 734_003_200, 0),
                new SystemProcessUsage("SearchHost", 2, null, 398_458_880, 0),
            ],
        };

    static void RenderSystemUsagePolishCaptures(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        var populated = SystemUsagePresentationFixture() with
        {
            CapturedAt = DateTimeOffset.UtcNow,
            NetworkReceiveBytesPerSecond = 12.5 * 1024 * 1024,
            NetworkSendBytesPerSecond = 128 * 1024,
            NetworkInterfaces = 1,
            ObservedOutputTokensPerSecond = 53.2,
            OutputRateCapturedAt = DateTimeOffset.UtcNow,
            TopProcesses =
            [
                new("Memory Compression", 1, 0, 15_800_000_000, 0),
                new("Unity", 10, 3, 15_100_000_000, 0),
                new("dotnet", 13, 0, 4_800_000_000, 0),
                new("ChatGPT", 27, 0, 3_300_000_000, .5),
                new("dwm", 1, .5, 64 * 1_048_576, 3),
            ],
        };
        var unavailable = new SystemUsageSnapshot(null, null, null, null, null, null, 0, 32, populated.CapturedAt);
        var longNames = populated with
        {
            GpuEngine = "Video Processing",
            TopProcesses = [new("VeryLongProcessNameThatMustBeTruncated", 1234, 100, 999_999_999_999, 100)],
        };
        foreach (var locale in new[] { "zh-CN", "en" })
        foreach (var dpi in new[] { 96, 144, 192 })
        foreach (var (name, snapshot) in new[] { ("populated", populated), ("unavailable", unavailable), ("long-names", longNames) })
        {
            using var form = new SystemUsagePopoverForm();
            using var bitmap = form.RenderForTest(new(snapshot, name == "long-names"), NativeText.For(locale),
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), dpi);
            var path = Path.GetFullPath(Path.Combine(outputDirectory, $"system-usage-{locale}-{dpi}dpi-{name}.png"));
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine(path);
        }
    }

    static void TestSystemUsageSamplingAllocation()
    {
        using var sampler = new SystemUsageSampler();
        for (var index = 0; index < 5; index++) _ = sampler.Sample();

        GC.Collect();
        GC.WaitForPendingFinalizers();
        GC.Collect();
        const int overviewSamples = 30;
        var overviewLatencies = new double[overviewSamples];
        var overviewAllocationStart = GC.GetAllocatedBytesForCurrentThread();
        for (var index = 0; index < overviewSamples; index++)
        {
            var started = Stopwatch.GetTimestamp();
            _ = sampler.Sample();
            overviewLatencies[index] = Stopwatch.GetElapsedTime(started).TotalMilliseconds;
        }
        var overviewAllocated = GC.GetAllocatedBytesForCurrentThread() - overviewAllocationStart;
        var overviewAverageAllocation = overviewAllocated / (double)overviewSamples;
        Array.Sort(overviewLatencies);
        var overviewP95 = overviewLatencies[(int)Math.Ceiling(overviewSamples * .95) - 1];
        Equal(
            true,
            overviewAverageAllocation < 64 * 1024,
            $"overview sampling stays below 64 KB/call after warmup; actual {overviewAverageAllocation:0} bytes");

        var coldDetailAllocationStart = GC.GetAllocatedBytesForCurrentThread();
        var coldDetailStarted = Stopwatch.GetTimestamp();
        _ = sampler.Sample(includeProcesses: true);
        var coldDetailLatency = Stopwatch.GetElapsedTime(coldDetailStarted).TotalMilliseconds;
        var coldDetailAllocated = GC.GetAllocatedBytesForCurrentThread() - coldDetailAllocationStart;

        const int detailSamples = 10;
        var detailLatencies = new double[detailSamples];
        var detailAllocationStart = GC.GetAllocatedBytesForCurrentThread();
        for (var index = 0; index < detailSamples; index++)
        {
            var started = Stopwatch.GetTimestamp();
            _ = sampler.Sample(includeProcesses: true);
            detailLatencies[index] = Stopwatch.GetElapsedTime(started).TotalMilliseconds;
        }
        var detailAllocated = GC.GetAllocatedBytesForCurrentThread() - detailAllocationStart;
        Array.Sort(detailLatencies);
        Console.WriteLine(
            $"METRIC system usage overview={overviewAverageAllocation / 1024:0.00}KB/call p95={overviewP95:0.000}ms; "
            + $"detail-cold={coldDetailAllocated / 1024d:0.00}KB/{coldDetailLatency:0.000}ms; "
            + $"detail-warm={detailAllocated / (double)detailSamples / 1024:0.00}KB/call "
            + $"p95={detailLatencies[^1]:0.000}ms");
    }
}
