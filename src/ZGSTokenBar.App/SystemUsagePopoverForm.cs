using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed record SystemUsagePopoverContent(SystemUsageSnapshot Snapshot, bool Pinned, bool LiveRates = false)
{
    /// <summary>
    /// Per-conversation rows for the rate surface (the former Codex usage card's speed table):
    /// null hides the section, an empty list shows that no conversation is active.
    /// </summary>
    public IReadOnlyList<CodexConversationTurn>? Conversations { get; init; }
    /// <summary>Codex tokens counted today (local day), from the token ledger.</summary>
    public long? TodayTokens { get; init; }
    /// <summary>Tokens per hour for the last 24 hours (oldest first, current hour last).</summary>
    public IReadOnlyList<long>? HourlyTokens { get; init; }
    /// <summary>Prompt-cache figures: today's read/write tokens and hit rates (today, all retained).</summary>
    public TokenCacheStats? Cache { get; init; }
    /// <summary>Compact 12-week token activity (Codex-style grid) plus week / average / total stats.</summary>
    public TokenActivityView? Activity { get; init; }
    /// <summary>Per-tool usage share across Today / Week / 30d / All-time.</summary>
    public ProviderTokenBreakdown? ProviderBreakdown { get; init; }
    /// <summary>Full multi-provider aggregation (per-agent activity, cache stats, and daily splits).</summary>
    public AggregatedTokenUsage? Aggregated { get; init; }
}

internal sealed record TokenCacheStats(long? TodayRead, long? TodayWrite, double? TodayHitPercent, double? TotalHitPercent);

internal sealed class SystemUsagePopoverForm : Form
{
    internal const int LogicalBodyWidth = 300;
    internal const int LiveRateBodyWidth = 640;
    internal const int LogicalBodyHeight = 352;
    private const int LiveRateBodyHeight = 282;
    private const int LogicalTailSize = 8;
    private const int LogicalGap = 3;
    private const int ToolWindowStyle = 0x00000080;
    private const int NoActivateStyle = 0x08000000;
    private const int WmMouseActivate = 0x0021;
    private const int MouseActivateNoActivate = 3;
    private const int ExitDurationMs = 90;

    private readonly Font _titleFont = new("Segoe UI", 12f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _subtitleFont = new("Segoe UI", 8.5f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _metricLabelFont = new("Segoe UI Semibold", 9.5f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _detailFont = new("Segoe UI", 9.5f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _metricValueFont = new("Segoe UI", 11.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _liveValueFont = new("Segoe UI", 25f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _tableValueFont = new("Segoe UI", 10f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _totalValueFont = new("Segoe UI", 15f, FontStyle.Bold, GraphicsUnit.Pixel);
    private static readonly Color RecordedAccent = Color.FromArgb(110, 231, 183);
    private static readonly Color EstimateAccent = UiPalette.Amber400;
    private static readonly Color ReceiveAccent = Color.FromArgb(125, 211, 252);
    private static readonly Color SendAccent = Color.FromArgb(196, 181, 253);
    private static readonly Image OpenAiLogo = BarForm.LoadEmbeddedImage("ZGSTokenBar.App.Assets.openai-official-ios-icon.png");
    private readonly AlignedStringFormats _textFormats = new();
    private readonly System.Windows.Forms.Timer _entranceTimer = new() { Interval = 16 };
    private readonly System.Windows.Forms.Timer _exitTimer = new() { Interval = 16 };
    private SystemUsagePopoverContent? _content;
    private MetricRow[] _metrics = [];
    private ProcessRow[] _processes = [];
    private string _capturedAt = string.Empty;
    private int _logicalBodyWidth = LogicalBodyWidth;
    private int _logicalBodyHeight = LogicalBodyHeight;
    private CodexConversationTurn[] _sessions = [];
    private int _activeSessionCount;
    private bool _sessionsVisible;
    private bool _sessionsRecent;
    private TokenActivityGrain? _grainOverride;
    private RectangleF _grainToggleBounds;
    private RectangleF _heatmapBounds;
    private PointF? _hoverLogicalPoint;
    private string? _hoverHeatmapLabel;
    private RectangleF _hoverHeatmapTargetBounds;
    private TokenBreakdownPeriod _breakdownPeriod = TokenBreakdownPeriod.Week;
    private RectangleF _breakdownPeriodBounds;
    private RectangleF _breakdownBarBounds;
    private readonly List<(RectangleF Bounds, string Label, Color Accent, string ProviderId)> _breakdownHitTargets = [];
    private string? _hoverBreakdownLabel;
    private RectangleF _hoverBreakdownTargetBounds;
    private Color _hoverBreakdownAccent = RecordedAccent;
    private RectangleF _rateBarBounds;
    private readonly List<(RectangleF Bounds, string Label, Color Accent)> _rateBreakdownHitTargets = [];
    private string? _hoverRateBreakdownLabel;
    private RectangleF _hoverRateBreakdownTargetBounds;
    private Color _hoverRateBreakdownAccent = RecordedAccent;
    private string? _selectedProviderId;
    private readonly List<(RectangleF Bounds, string? ProviderId, string DisplayName)> _scopePillTargets = [];
    private RectangleF _cacheTileBounds;
    private string? _hoverCacheLabel;
    private Color _hoverCacheAccent = RecordedAccent;
    private const int MaximumSessionRows = 10;
    private const int SessionRowHeight = 34;
    private const int SessionHeaderHeight = 30;
    private NativeText _text = NativeText.For("zh-CN");
    private PopoverTailSide _tailSide = PopoverTailSide.Bottom;
    private float _tailOffset = LogicalBodyWidth / 2f;
    private float _scale = 1;
    private DateTime _entranceStarted;
    private Point _entranceLocation;
    private Point _restingLocation;
    private DateTime _exitStarted;
    private Point _exitStartLocation;
    private Point _exitLocation;
    private double _exitStartOpacity = 1;
    private bool _animateMotion;
    private QuotaBackgroundTheme _backgroundTheme = QuotaBackgroundPalette.Resolve(
        AppSettings.DefaultBackgroundPalette);

    public SystemUsagePopoverForm()
    {
        _entranceTimer.Tick += (_, _) => AdvanceEntrance();
        _exitTimer.Tick += (_, _) => AdvanceExit();
        AutoScaleMode = AutoScaleMode.None;
        BackColor = UiTokens.CardSurface;
        FormBorderStyle = FormBorderStyle.None;
        MaximizeBox = false;
        MinimizeBox = false;
        ShowIcon = false;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        Text = _text.SystemUsageTitle;
        TopMost = true;
        DoubleBuffered = true;
        SetStyle(ControlStyles.AllPaintingInWmPaint
            | ControlStyles.UserPaint
            | ControlStyles.OptimizedDoubleBuffer
            | ControlStyles.ResizeRedraw, true);
    }

    protected override bool ShowWithoutActivation => true;

    protected override CreateParams CreateParams
    {
        get
        {
            var parameters = base.CreateParams;
            parameters.ExStyle |= ToolWindowStyle | NoActivateStyle;
            return parameters;
        }
    }

    internal void ApplyTheme(QuotaBackgroundTheme theme)
    {
        _backgroundTheme = theme;
        BackColor = UiTokens.CardSurface;
        Invalidate();
    }

    public void UpdateContent(SystemUsagePopoverContent content, NativeText text)
    {
        if (_content == content && ReferenceEquals(_text, text)) return;
        _content = content;
        _text = text;
        Text = content.LiveRates ? _text.ConversationUsageTitle : _text.SystemUsageTitle;
        var snapshot = content.Snapshot;
        if (content.LiveRates)
        {
            var live = snapshot.CurrentLiveRate;
            var zh = _text.IsChinese;
            _metrics =
            [
                new(zh ? "响应均速合计" : "Response averages", null, snapshot.CurrentOutputRate is { } rate ? $"{rate:0.0} tok/s" : "—"),
                new(zh ? "最近响应" : "Latest response", null, live?.RecordedAt?.ToLocalTime().ToString("HH:mm:ss") ?? "—"),
                new(zh ? "生成中估算" : "In-flight estimate", null, live is null || live.Generating > 0 && live.Estimated == 0 ? "—" : $"≈{live.Estimated:0.#} tok/s"),
                new(zh ? "本机接收" : "Device receive", null, NetworkUsageSampler.Compact(snapshot.CurrentNetworkReceive) + "/s"),
                new(zh ? "本机发送" : "Device send", null, NetworkUsageSampler.Compact(snapshot.CurrentNetworkSend) + "/s")
            ];
            _processes = [];
        }
        else
        {
            _metrics =
            [
                Metric(_text.SystemUsageCpu, snapshot.CpuPercent,
                    _text.SystemUsageCpuDetail(snapshot.LogicalProcessorCount)),
                Metric(_text.SystemUsageMemory, snapshot.MemoryPercent,
                    _text.SystemUsageMemoryDetail(snapshot.MemoryUsedBytes, snapshot.MemoryTotalBytes, snapshot.MemoryAvailableBytes)),
                Metric(_text.SystemUsageDisk, snapshot.DiskActivePercent,
                    _text.SystemUsageDiskDetail(snapshot.DiskActivePercent, snapshot.DiskReadBytesPerSecond, snapshot.DiskWriteBytesPerSecond)),
                Metric(_text.SystemUsageGpu, snapshot.GpuPercent,
                    _text.SystemUsageGpuDetail(snapshot.GpuPercent, snapshot.GpuEngine, snapshot.GpuProcessCount)),
            ];
            _processes = snapshot.TopProcesses.Take(5).Select(process => new ProcessRow(
                process.Name,
                process.ProcessCount > 1 ? $"×{process.ProcessCount}" : string.Empty,
                FormatUsage(process.CpuPercent),
                FormatProcessMemory(process.PrivateWorkingSetBytes),
                FormatUsage(process.GpuPercent))).ToArray();
        }
        _sessionsVisible = content.LiveRates && content.Conversations is not null;
        if (_selectedProviderId is not null
            && !AvailableScopeProviders().Any(p => string.Equals(p.ProviderId, _selectedProviderId, StringComparison.Ordinal)))
        {
            _selectedProviderId = null;
        }
        RebuildSessions();
        if (!content.LiveRates)
        {
            _selectedProviderId = null;
            _scopePillTargets.Clear();
            _cacheTileBounds = RectangleF.Empty;
            _hoverCacheLabel = null;
            _grainToggleBounds = RectangleF.Empty;
            _heatmapBounds = RectangleF.Empty;
            _hoverHeatmapLabel = null;
            _hoverHeatmapTargetBounds = RectangleF.Empty;
            _breakdownPeriodBounds = RectangleF.Empty;
            _breakdownBarBounds = RectangleF.Empty;
            _breakdownHitTargets.Clear();
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
            _rateBarBounds = RectangleF.Empty;
            _rateBreakdownHitTargets.Clear();
            _hoverRateBreakdownLabel = null;
            _hoverRateBreakdownTargetBounds = RectangleF.Empty;
        }
        else if (snapshot.CurrentOutputRate is not > 0 || snapshot.CurrentLiveRate?.ProviderRates is not { Count: > 0 })
        {
            _rateBreakdownHitTargets.Clear();
            _hoverRateBreakdownLabel = null;
            _hoverRateBreakdownTargetBounds = RectangleF.Empty;
        }
        _logicalBodyWidth = content.LiveRates ? LiveRateBodyWidth : LogicalBodyWidth;
        _logicalBodyHeight = content.LiveRates
            ? LiveRateBodyHeight + EffectiveTokenSectionHeight
            : Math.Clamp(282 + Math.Max(0, _processes.Length - 1) * 18, 282, LogicalBodyHeight);
        _capturedAt = _text.SystemUsageCapturedAt(snapshot.CapturedAt);
        if (_breakdownBarBounds.Width > 0) RebuildBreakdownHitTargets();
        if (content.LiveRates && _rateBarBounds.Width > 0) RebuildRateBreakdownBarHitTargets();
        Invalidate();
    }

    private void RebuildSessions()
    {
        var all = _content?.Conversations ?? [];
        var scoped = _selectedProviderId is { } selectedId
            ? all.Where(turn => string.Equals(ObservedOutputRate.NormalizeProviderId(turn.ProviderId), selectedId, StringComparison.Ordinal)).ToArray()
            : all;
        var rows = CodexConversationDisplay.ActivityRows(scoped, MaximumSessionRows);
        var activeCount = scoped.Count(turn => turn.LiveRate is { Total: > 0 } || turn.State == "running");
        _activeSessionCount = activeCount;
        _sessionsRecent = activeCount == 0;
        _sessions = _sessionsVisible ? rows.ToArray() : [];
    }

    private IReadOnlyList<(string ProviderId, string DisplayName)> AvailableScopeProviders()
    {
        if (_content?.LiveRates != true) return [];
        var list = new List<(string ProviderId, string DisplayName)>(4);
        var seen = new HashSet<string>(StringComparer.Ordinal);
        void Add(string? id, string? displayName = null)
        {
            if (string.IsNullOrWhiteSpace(id)) return;
            var normalized = ObservedOutputRate.NormalizeProviderId(id);
            if (!seen.Add(normalized)) return;
            list.Add((normalized, string.IsNullOrWhiteSpace(displayName) ? ProviderDisplayName(normalized) : displayName));
        }

        if (_content.Aggregated?.ActiveProviders is { Count: > 0 } active)
        {
            foreach (var (id, name) in active) Add(id, name);
        }
        if (_content.ProviderBreakdown is { HasAnyTokens: true } breakdown)
        {
            foreach (var period in new[] { TokenBreakdownPeriod.AllTime, TokenBreakdownPeriod.ThirtyDays, TokenBreakdownPeriod.Week, TokenBreakdownPeriod.Today })
            {
                foreach (var share in breakdown.For(period)) Add(share.ProviderId, share.DisplayName);
            }
        }
        if (_content.Snapshot.CurrentLiveRate?.ProviderRates is { Count: > 0 } liveRates)
        {
            foreach (var share in liveRates) Add(share.ProviderId, share.DisplayName);
        }
        if (_content.Conversations is { Count: > 0 } turns)
        {
            foreach (var turn in turns) Add(ObservedOutputRate.NormalizeProviderId(turn.ProviderId));
        }
        return list;
    }

    private static string ProviderDisplayName(string providerId) => providerId switch
    {
        ExternalProviderTokenLedger.CodexProviderId => "Codex",
        ExternalProviderTokenLedger.AntigravityProviderId => "AGY",
        ExternalProviderTokenLedger.GrokProviderId => "Grok",
        ExternalProviderTokenLedger.ClaudeProviderId => "Claude",
        _ => providerId,
    };

    private TokenActivityView? EffectiveActivityView()
    {
        if (_selectedProviderId is { } id
            && _content?.Aggregated?.ByProvider.TryGetValue(id, out var provider) == true)
        {
            return provider.Activity;
        }
        return _content?.Activity;
    }

    private TokenCacheStats? EffectiveCacheStats()
    {
        if (_selectedProviderId is { } id)
        {
            if (_content?.Aggregated?.ByProvider.TryGetValue(id, out var provider) == true
                && provider.Cache is { } provCache)
            {
                return new TokenCacheStats(provCache.TodayRead, provCache.TodayWrite, provCache.TodayHitPercent, provCache.TotalHitPercent);
            }
            return null;
        }
        if (_content?.Aggregated?.AllCache is { } allCache)
        {
            return new TokenCacheStats(allCache.TodayRead, allCache.TodayWrite, allCache.TodayHitPercent, allCache.TotalHitPercent);
        }
        return _content?.Cache;
    }

    private ProviderLiveStatus? SelectedProviderLiveStatus(LiveOutputRate? live)
    {
        if (_selectedProviderId is not { } id || live is null) return null;
        if (live.ProviderStatuses.TryGetValue(id, out var status)) return status;
        var share = live.ProviderRates.FirstOrDefault(r => string.Equals(r.ProviderId, id, StringComparison.Ordinal));
        if (share is not null)
        {
            return new ProviderLiveStatus(id, share.DisplayName, share.Measured, share.Estimated, 0, 0, live.RecordedAt);
        }
        return new ProviderLiveStatus(id, ProviderDisplayName(id), 0, 0, 0, 0, null);
    }

    internal bool LiveRatesContentForAcceptance => _content?.LiveRates == true;

    internal int SessionRowCountForAcceptance => _sessions.Length;

    internal int ActiveSessionCountForAcceptance => _activeSessionCount;

    internal TokenActivityGrain EffectiveActivityGrain =>
        _grainOverride ?? _content?.Activity?.Grain ?? TokenActivityGrain.Daily;

    internal string? HoverHeatmapLabelForAcceptance => _hoverHeatmapLabel;

    internal RectangleF HoverHeatmapBoundsForAcceptance => _hoverHeatmapTargetBounds;

    internal TokenBreakdownPeriod SelectedBreakdownPeriodForAcceptance => _breakdownPeriod;

    internal RectangleF BreakdownPeriodBoundsForAcceptance => _breakdownPeriodBounds;

    internal string? HoverBreakdownLabelForAcceptance => _hoverBreakdownLabel;

    internal RectangleF RateBreakdownBarBoundsForAcceptance => _rateBarBounds;

    internal string? HoverRateBreakdownLabelForAcceptance => _hoverRateBreakdownLabel;

    internal string? SelectedProviderScopeForAcceptance => _selectedProviderId;

    internal IReadOnlyList<(RectangleF Bounds, string? ProviderId)> ScopePillBoundsForAcceptance =>
        _scopePillTargets.Select(t => (t.Bounds, t.ProviderId)).ToArray();

    internal RectangleF CacheTileBoundsForAcceptance => _cacheTileBounds;

    internal string? HoverCacheLabelForAcceptance => _hoverCacheLabel;

    private const int TokenSectionHeight = 162;

    private bool HasProviderBreakdown => _content?.LiveRates == true && _content.ProviderBreakdown is { HasAnyTokens: true };

    private int BreakdownMaxRowCount => !HasProviderBreakdown
        ? 0
        : Math.Clamp(_content!.ProviderBreakdown!.Periods.Values.Select(shares => shares.Count).DefaultIfEmpty(1).Max(), 1, 4);

    private int BreakdownSectionHeight => HasProviderBreakdown ? 43 + BreakdownMaxRowCount * 13 : 0;

    private int EffectiveTokenSectionHeight => TokenSectionHeight + BreakdownSectionHeight;

    private int SessionSectionHeight => !_sessionsVisible ? 0
        : SessionHeaderHeight + Math.Max(1, _sessions.Length) * SessionRowHeight + 8;

    internal int CurrentLogicalBodyWidth => _logicalBodyWidth;

    internal int CurrentLogicalBodyHeight => _logicalBodyHeight;

    internal IReadOnlyList<string> MetricLabelsForAcceptance =>
        _metrics.Select(metric => metric.Label).ToArray();

    internal int ProcessRowCountForAcceptance => _processes.Length;

    private static MetricRow Metric(string label, double? value, string detail) =>
        new(label, value, FormatUsage(value), detail);

    private sealed record MetricRow(string Label, double? Percent, string Value, string Detail = "");
    private sealed record ProcessRow(string Name, string Count, string Cpu, string Memory, string Gpu);

    public void ShowFor(
        BarForm owner,
        Rectangle anchorScreen,
        SystemUsagePopoverContent content,
        NativeText text,
        float scale,
        bool animateEntrance)
    {
        var wasVisible = Visible;
        _exitTimer.Stop();
        _animateMotion = animateEntrance;
        UpdateContent(content, text);
        _scale = Math.Max(1, scale);

        var bodySize = new Size(Scale(_logicalBodyWidth), Scale(_logicalBodyHeight));
        var placement = TaskbarMiniPopoverMath.Place(
            anchorScreen,
            bodySize,
            Scale(LogicalTailSize),
            Scale(LogicalGap),
            Screen.FromRectangle(anchorScreen).WorkingArea);
        _tailSide = placement.TailSide;
        _tailOffset = placement.TailOffset / _scale;
        ClientSize = placement.WindowSize;
        _restingLocation = placement.Location;
        UpdateWindowRegion();
        Invalidate();

        _entranceTimer.Stop();
        if (!wasVisible && animateEntrance)
        {
            _entranceLocation = TaskbarPopoverMath.OffsetFromAnchor(
                _restingLocation,
                _tailSide,
                Math.Max(1, Scale(3)));
            _entranceStarted = DateTime.UtcNow;
            Opacity = .01;
            Location = _entranceLocation;
            this.ShowPopover(BarForm.PopoverOwnerFor(owner));
            if (!TaskbarPlacement.ShowAt(Handle, _entranceLocation, placement.WindowSize)) Location = _entranceLocation;
            _entranceTimer.Start();
            return;
        }

        Opacity = 1;
        if (!wasVisible) this.ShowPopover(BarForm.PopoverOwnerFor(owner));
        if (!TaskbarPlacement.ShowAt(Handle, _restingLocation, placement.WindowSize)) Location = _restingLocation;
    }

    internal Bitmap RenderForTest(
        SystemUsagePopoverContent content,
        NativeText text,
        QuotaBackgroundTheme theme,
        int dpi)
    {
        UpdateContent(content, text);
        _backgroundTheme = theme;
        BackColor = UiTokens.CardSurface;
        _scale = Math.Max(1, dpi / 96f);
        _tailSide = PopoverTailSide.Bottom;
        _tailOffset = _logicalBodyWidth / 2f;
        var size = new Size(Scale(_logicalBodyWidth), Scale(_logicalBodyHeight + LogicalTailSize));
        ClientSize = size;
        CreateControl();
        UpdateWindowRegion();

        var bitmap = new Bitmap(
            size.Width,
            size.Height,
            System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
        using (var graphics = Graphics.FromImage(bitmap))
        {
            graphics.Clear(BackColor);
            OnPaint(new PaintEventArgs(graphics, new Rectangle(Point.Empty, size)));
        }
        return bitmap;
    }

    internal bool IsClosing => _exitTimer.Enabled;

    public void HidePopover()
    {
        _entranceTimer.Stop();
        if (!Visible || IsClosing) return;
        if (!_animateMotion)
        {
            Opacity = 1;
            Hide();
            return;
        }

        _exitStartLocation = Location;
        _exitLocation = TaskbarPopoverMath.OffsetFromAnchor(
            Location,
            _tailSide,
            Math.Max(1, Scale(2)));
        _exitStartOpacity = Opacity;
        _exitStarted = DateTime.UtcNow;
        _exitTimer.Start();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        var graphics = e.Graphics;
        UiPaint.PrepareQuality(graphics);
        graphics.ScaleTransform(_scale, _scale);

        var body = BodyBounds();
        // The shared hover-card surface: graphite card, white hairline, pointer tail.
        UiPaint.TailedSurface(graphics, body, TailPoints(body), UiTokens.CardSurface, UiTokens.Hairline, UiTokens.RadiusPanel);
        DrawContent(graphics, body);
    }

    protected override void OnResize(EventArgs e)
    {
        base.OnResize(e);
        UpdateWindowRegion();
    }

    protected override void WndProc(ref Message message)
    {
        if (message.Msg == WmMouseActivate)
        {
            message.Result = MouseActivateNoActivate;
            return;
        }
        base.WndProc(ref message);
    }

    internal bool SelectActivityGrainAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true || !_grainToggleBounds.Contains(logicalPoint)) return false;
        var next = logicalPoint.X < _grainToggleBounds.Left + _grainToggleBounds.Width / 2f
            ? TokenActivityGrain.Daily
            : TokenActivityGrain.Weekly;
        if (EffectiveActivityGrain == next && _grainOverride == next) return true;
        _grainOverride = next;
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
        return true;
    }

    internal bool SelectBreakdownPeriodAtLogicalPoint(PointF logicalPoint)
    {
        if (!HasProviderBreakdown || !_breakdownPeriodBounds.Contains(logicalPoint)) return false;
        var slot = Math.Clamp((int)((logicalPoint.X - _breakdownPeriodBounds.Left) / (_breakdownPeriodBounds.Width / 4f)), 0, 3);
        var next = (TokenBreakdownPeriod)slot;
        if (_breakdownPeriod == next) return true;
        _breakdownPeriod = next;
        RebuildBreakdownHitTargets();
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
        return true;
    }

    internal bool SelectProviderScopeAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true) return false;
        foreach (var pill in _scopePillTargets)
        {
            if (!pill.Bounds.Contains(logicalPoint)) continue;
            var next = pill.ProviderId is not null && string.Equals(_selectedProviderId, pill.ProviderId, StringComparison.Ordinal)
                ? null
                : pill.ProviderId;
            ApplyProviderScope(next, logicalPoint);
            return true;
        }
        if (HasProviderBreakdown)
        {
            foreach (var target in _breakdownHitTargets)
            {
                if (!target.Bounds.Contains(logicalPoint)) continue;
                var next = string.Equals(_selectedProviderId, target.ProviderId, StringComparison.Ordinal)
                    ? null
                    : target.ProviderId;
                ApplyProviderScope(next, logicalPoint);
                return true;
            }
        }
        return false;
    }

    private void ApplyProviderScope(string? nextProviderId, PointF? pointer)
    {
        if (string.Equals(_selectedProviderId, nextProviderId, StringComparison.Ordinal)) return;
        _selectedProviderId = nextProviderId;
        RebuildSessions();
        RebuildBreakdownHitTargets();
        RebuildRateBreakdownBarHitTargets();
        UpdateHoverAtLogicalPoint(pointer);
        Invalidate();
    }

    internal void UpdateHoverAtLogicalPoint(PointF? logicalPoint)
    {
        _hoverLogicalPoint = logicalPoint;
        var overInteractive = logicalPoint is { } pt
            && (_grainToggleBounds.Contains(pt)
                || (HasProviderBreakdown && _breakdownPeriodBounds.Contains(pt))
                || _scopePillTargets.Any(pill => pill.Bounds.Contains(pt))
                || (HasProviderBreakdown && _breakdownHitTargets.Any(target => target.Bounds.Contains(pt))));
        var cursor = overInteractive ? Cursors.Hand : Cursors.Default;
        if (Cursor != cursor) Cursor = cursor;

        string? nextLabel = null;
        var nextBounds = RectangleF.Empty;
        string? nextCacheLabel = null;
        var nextCacheAccent = RecordedAccent;
        string? nextBreakdownLabel = null;
        var nextBreakdownBounds = RectangleF.Empty;
        var nextBreakdownAccent = RecordedAccent;
        string? nextRateBreakdownLabel = null;
        var nextRateBreakdownBounds = RectangleF.Empty;
        var nextRateBreakdownAccent = RecordedAccent;
        if (_content?.LiveRates == true && logicalPoint is { } point)
        {
            if (EffectiveActivityView() is { } activity)
            {
                var effective = activity with { Grain = EffectiveActivityGrain };
                if (_heatmapBounds.Width > 0
                    && UiPaint.TryHitActivityHeatmap(_heatmapBounds, effective, point, _text.IsChinese, out var label, out var hitWeek, out var hitDay, out var hitBounds))
                {
                    nextLabel = EnrichHeatmapTooltip(label, hitWeek, hitDay, effective);
                    nextBounds = hitBounds;
                }
            }

            if (nextLabel is null && _cacheTileBounds.Width > 0 && _cacheTileBounds.Contains(point))
            {
                nextCacheLabel = FormatCacheHoverLabel();
                nextCacheAccent = _selectedProviderId is { } scopeId ? ProviderAccent(scopeId) : RecordedAccent;
            }

            if (nextLabel is null && nextCacheLabel is null && HasProviderBreakdown)
            {
                foreach (var target in _breakdownHitTargets)
                {
                    if (!target.Bounds.Contains(point)) continue;
                    nextBreakdownLabel = target.Label;
                    nextBreakdownBounds = target.Bounds;
                    nextBreakdownAccent = target.Accent;
                    break;
                }
            }

            if (nextLabel is null && nextCacheLabel is null && nextBreakdownLabel is null)
            {
                foreach (var target in _rateBreakdownHitTargets)
                {
                    if (!target.Bounds.Contains(point)) continue;
                    nextRateBreakdownLabel = target.Label;
                    nextRateBreakdownBounds = target.Bounds;
                    nextRateBreakdownAccent = target.Accent;
                    break;
                }
            }
        }
        if (!string.Equals(_hoverHeatmapLabel, nextLabel, StringComparison.Ordinal)
            || _hoverHeatmapTargetBounds != nextBounds
            || !string.Equals(_hoverCacheLabel, nextCacheLabel, StringComparison.Ordinal)
            || _hoverCacheAccent != nextCacheAccent
            || !string.Equals(_hoverBreakdownLabel, nextBreakdownLabel, StringComparison.Ordinal)
            || _hoverBreakdownTargetBounds != nextBreakdownBounds
            || _hoverBreakdownAccent != nextBreakdownAccent
            || !string.Equals(_hoverRateBreakdownLabel, nextRateBreakdownLabel, StringComparison.Ordinal)
            || _hoverRateBreakdownTargetBounds != nextRateBreakdownBounds
            || _hoverRateBreakdownAccent != nextRateBreakdownAccent)
        {
            _hoverHeatmapLabel = nextLabel;
            _hoverHeatmapTargetBounds = nextBounds;
            _hoverCacheLabel = nextCacheLabel;
            _hoverCacheAccent = nextCacheAccent;
            _hoverBreakdownLabel = nextBreakdownLabel;
            _hoverBreakdownTargetBounds = nextBreakdownBounds;
            _hoverBreakdownAccent = nextBreakdownAccent;
            _hoverRateBreakdownLabel = nextRateBreakdownLabel;
            _hoverRateBreakdownTargetBounds = nextRateBreakdownBounds;
            _hoverRateBreakdownAccent = nextRateBreakdownAccent;
            Invalidate();
        }
    }

    private string EnrichHeatmapTooltip(string baseLabel, int hitWeek, int hitDay, TokenActivityView effective)
    {
        if (_selectedProviderId is { } id)
            return $"{ProviderDisplayName(id)} · {baseLabel}";
        if (effective.Grain == TokenActivityGrain.Daily
            && hitWeek >= 0 && hitDay >= 0
            && _content?.Aggregated?.DailyProviderShares is { Count: > 0 } dailyShares)
        {
            var date = effective.StartMonday.AddDays(hitWeek * 7 + hitDay);
            if (dailyShares.TryGetValue(date, out var shares) && shares.Count >= 2)
            {
                var split = string.Join(" · ", shares.Take(3).Select(s => $"{s.DisplayName} {NativeText.FormatTokenCount(s.Tokens)}"));
                return $"{baseLabel} ({split})";
            }
        }
        return baseLabel;
    }

    private string? FormatCacheHoverLabel()
    {
        var zh = _text.IsChinese;
        var cache = EffectiveCacheStats();
        var hit = cache?.TodayHitPercent ?? cache?.TotalHitPercent;
        if (hit is null) return null;
        var isToday = cache?.TodayHitPercent is not null;
        var hitText = NativeText.FormatCacheHitPercent(hit);

        if (_selectedProviderId is { } id)
        {
            var head = zh
                ? $"{ProviderDisplayName(id)} {(isToday ? "今日缓存" : "总计缓存")}"
                : $"{ProviderDisplayName(id)} {(isToday ? "today cache" : "all-time cache")}";
            var rw = FormatCacheReadWrite(cache, zh);
            return rw is null ? $"{head} · {hitText}" : $"{head} · {hitText} ({rw})";
        }

        var breakdown = _content?.ProviderBreakdown;
        var shares = breakdown?.For(isToday ? TokenBreakdownPeriod.Today : TokenBreakdownPeriod.AllTime);
        if (shares is not { Count: > 0 } || shares.All(s => s.CacheHitPercent is null))
            shares = breakdown?.For(TokenBreakdownPeriod.AllTime);
        var parts = shares?
            .Where(s => s.CacheHitPercent is not null)
            .Take(3)
            .Select(s => $"{s.DisplayName} {NativeText.FormatCacheHitPercent(s.CacheHitPercent)}")
            .ToArray() ?? [];
        var label = zh ? (isToday ? "今日缓存" : "总计缓存") : (isToday ? "Today cache" : "All-time cache");
        if (parts.Length >= 2)
            return $"{label} · {hitText} ({string.Join(" · ", parts)})";
        var readWrite = FormatCacheReadWrite(cache, zh);
        return readWrite is null ? $"{label} · {hitText}" : $"{label} · {hitText} ({readWrite})";
    }

    private static string? FormatCacheReadWrite(TokenCacheStats? cache, bool zh)
    {
        if (cache?.TodayRead is not > 0 && cache?.TodayWrite is not > 0) return null;
        var readPart = cache.TodayRead is > 0 ? $"{(zh ? "读" : "R")} {NativeText.FormatTokenCount(cache.TodayRead.Value)}" : null;
        var writePart = cache.TodayWrite is > 0 ? $"{(zh ? "写" : "W")} {NativeText.FormatTokenCount(cache.TodayWrite.Value)}" : null;
        return readPart is not null && writePart is not null ? $"{readPart} / {writePart}" : readPart ?? writePart;
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        if (e.Button != MouseButtons.Left) return;
        var point = new PointF(e.X / _scale, e.Y / _scale);
        if (!SelectActivityGrainAtLogicalPoint(point)
            && !SelectBreakdownPeriodAtLogicalPoint(point))
        {
            SelectProviderScopeAtLogicalPoint(point);
        }
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        UpdateHoverAtLogicalPoint(new PointF(e.X / _scale, e.Y / _scale));
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        UpdateHoverAtLogicalPoint(null);
    }

    private void DrawContent(Graphics graphics, RectangleF body)
    {
        if (_content is not { } content) return;
        using var primary = new SolidBrush(UiPalette.Slate100);
        using var muted = new SolidBrush(UiPalette.Slate400);
        using var divider = new Pen(UiPalette.Slate500.WithAlpha(36), 1);

        if (content.LiveRates)
        {
            using var stateBrush = new SolidBrush(content.Snapshot.CurrentOutputRate is null ? muted.Color
                : (_selectedProviderId is { } scopeId ? ProviderAccent(scopeId) : RecordedAccent));
            graphics.FillEllipse(stateBrush, body.X + 16, body.Y + 18, 5, 5);
            DrawString(graphics, Text, _titleFont, primary,
                new RectangleF(body.X + 26, body.Y + 12, 92, 18), StringAlignment.Near);
            DrawScopePills(graphics, body, primary, muted);
        }
        else
        {
            _scopePillTargets.Clear();
            DrawString(graphics, Text, _titleFont, primary,
                new RectangleF(body.X + 16, body.Y + 12, 120, 18), StringAlignment.Near);
        }
        DrawString(graphics, _text.SystemUsagePopoverSubtitle(content.Pinned), _subtitleFont, muted,
            new RectangleF(body.Right - 96, body.Y + 15, 80, 14), StringAlignment.Far);

        if (content.LiveRates)
        {
            DrawLiveRates(graphics, body, content.Snapshot, primary, muted);
            return;
        }

        for (var index = 0; index < _metrics.Length; index++)
        {
            DrawMetricRow(graphics,
                new RectangleF(body.X + 16, body.Y + 40 + index * 40, body.Width - 32, 36),
                _metrics[index], primary, muted);
        }

        graphics.DrawLine(divider, body.X + 16, body.Y + 204, body.Right - 16, body.Y + 204);
        DrawString(graphics, _text.SystemUsageTopProcesses, _subtitleFont, muted,
            new RectangleF(body.X + 16, body.Y + 216, 124, 14), StringAlignment.Near);
        DrawProcessValues(graphics, body, body.Y + 216, _subtitleFont, muted,
            _text.SystemUsageCpu, _text.SystemUsageMemory, _text.SystemUsageGpu);

        if (_processes.Length == 0)
        {
            var emptyBounds = new RectangleF(
                body.X + 16,
                body.Y + 236,
                body.Width - 32,
                Math.Max(28, body.Bottom - body.Y - 274));
            using var emptyPath = RoundedRectangle(emptyBounds, 7);
            using var emptyFill = new SolidBrush(UiPalette.Slate500.WithAlpha(18));
            using var emptyBorder = new Pen(UiPalette.Slate500.WithAlpha(28), 1);
            graphics.FillPath(emptyFill, emptyPath);
            graphics.DrawPath(emptyBorder, emptyPath);
            DrawString(graphics, _text.SystemUsageTopProcessesUnavailable, _detailFont, muted,
                emptyBounds, StringAlignment.Center);
        }
        else
        {
            for (var index = 0; index < _processes.Length; index++)
            {
                DrawProcessRow(graphics, body, body.Y + 236 + index * 18, _processes[index], primary, muted);
            }
        }

        DrawString(graphics, _capturedAt, _subtitleFont, muted,
            new RectangleF(body.X + 16, body.Bottom - 18, body.Width - 32, 12), StringAlignment.Near);
    }

    private void DrawLiveRates(
        Graphics graphics,
        RectangleF body,
        SystemUsageSnapshot snapshot,
        Brush primary,
        Brush muted)
    {
        var zh = _text.IsChinese;
        var live = snapshot.CurrentLiveRate;
        using var recorded = new SolidBrush(RecordedAccent);
        using var estimated = new SolidBrush(EstimateAccent);
        using var receive = new SolidBrush(ReceiveAccent);
        using var send = new SolidBrush(SendAccent);
        using var divider = new Pen(UiPalette.Slate500.WithAlpha(42), 1);
        var dy = 0f;
        RectangleF At(float x, float y, float width, float height) => new(body.X + x, body.Y + y + dy, width, height);
        void TextAt(string value, Font font, Brush brush, float x, float y, float width, float height,
            StringAlignment align = StringAlignment.Near) => DrawString(graphics, value, font, brush, At(x, y, width, height), align);
        const float leftWidth = 300f;
        const float rightX = 320f;
        var rightWidth = Math.Max(120f, body.Width - rightX - 12f);
        void Panel(float y, float height)
        {
            using var path = RoundedRectangle(At(12, y, leftWidth - 24, height), 8);
            using var fill = new SolidBrush(_backgroundTheme.ProviderGroup);
            graphics.FillPath(fill, path);
            graphics.DrawPath(divider, path);
        }

        var scopedStatus = SelectedProviderLiveStatus(live);
        var rateTitle = _selectedProviderId is { } scopedId
            ? (zh ? $"{ProviderDisplayName(scopedId)} 响应均速" : $"{ProviderDisplayName(scopedId)} avg rate")
            : _metrics[0].Label;
        var rateHero = _selectedProviderId is not null
            ? (scopedStatus is { Measured: > 0 } ? $"{scopedStatus.Measured:0.0} tok/s"
                : scopedStatus?.RecordedAt is not null ? "0.0 tok/s" : "—")
            : _metrics[0].Value;
        var latestValue = _selectedProviderId is not null
            ? (scopedStatus?.RecordedAt?.ToLocalTime().ToString("HH:mm:ss") ?? "—")
            : _metrics[1].Value;
        var estValue = _selectedProviderId is not null
            ? (scopedStatus is { Estimated: > 0 } ? $"≈{scopedStatus.Estimated:0.#} tok/s" : "—")
            : _metrics[2].Value;
        var genText = _selectedProviderId is not null
            ? (live is null ? "—" : (scopedStatus?.Generating ?? 0).ToString())
            : (live?.Generating.ToString() ?? "—");
        var toolsText = _selectedProviderId is not null
            ? (live is null ? "—" : (scopedStatus?.Tools ?? 0).ToString())
            : (live?.Tools.ToString() ?? "—");

        Panel(38, 112);
        TextAt(rateTitle, _metricLabelFont, muted, 24, 46, 144, 13);
        TextAt(zh ? "近1分钟 · 最近响应" : "Latest · 1 min", _subtitleFont, muted, 176, 46, 100, 13, StringAlignment.Far);
        TextAt(rateHero, _liveValueFont, primary, 24, 58, 252, 27);
        _rateBarBounds = At(24, 90, 252, 5);
        using (var railBrush = new SolidBrush(UiPalette.Slate500.WithAlpha(48)))
            graphics.FillRoundedRectangle(railBrush, _rateBarBounds, 2.5f);
        DrawRateBreakdown(graphics, body, snapshot, primary);
        TextAt(_metrics[1].Label, _subtitleFont, muted, 24, 117, 118, 12);
        TextAt(zh ? "生成中估算" : "In-flight estimate",
            _subtitleFont, muted, 158, 117, 118, 12);
        TextAt(latestValue, _metricValueFont, latestValue == "—" ? muted : recorded, 24, 131, 118, 14);
        TextAt(estValue, _metricValueFont, estValue == "—" ? muted : estimated, 158, 131, 118, 14);

        Panel(158, 40);
        graphics.FillEllipse(recorded, body.X + 24, body.Y + 174, 5, 5);
        graphics.FillEllipse(send, body.X + 158, body.Y + 174, 5, 5);
        TextAt(zh ? "生成中" : "Generating", _detailFont, primary, 35, 170, 80, 14);
        TextAt(zh ? "工具中" : "Tools", _detailFont, primary, 169, 170, 76, 14);
        TextAt(genText, _metricValueFont, primary, 114, 170, 28, 14, StringAlignment.Far);
        TextAt(toolsText, _metricValueFont, primary, 248, 170, 28, 14, StringAlignment.Far);

        // Compact 12-week activity grid (Daily / Weekly) plus 3x2 grouped metrics (本周/周均 · 本日/日均 · 总量/缓存)
        // and optional single-row per-tool breakdown with period-synced cache hit rates.
        var tokenSectionHeight = EffectiveTokenSectionHeight;
        Panel(206, tokenSectionHeight - 8);
        var activity = EffectiveActivityView();
        var grain = _grainOverride ?? activity?.Grain ?? TokenActivityGrain.Daily;
        var effectiveActivity = activity is null ? null : activity with { Grain = grain };
        var scopeAccent = _selectedProviderId is { } activeScopeId ? ProviderAccent(activeScopeId) : (Color?)null;
        _grainToggleBounds = At(168, 212, 108, 18);
        _heatmapBounds = effectiveActivity is null ? RectangleF.Empty : At(16, 232, 268, 82);
        TextAt(zh ? "用量活动" : "Token activity", _metricLabelFont, muted, 24, 215, 72, 13);
        if (_selectedProviderId is { } badgeId)
        {
            var badgeText = ProviderDisplayName(badgeId);
            var badgeW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(badgeText, _subtitleFont).Width) + 10f, 28f, 64f);
            var badgeRect = At(82, 214, badgeW, 14);
            var accent = ProviderAccent(badgeId);
            using var badgePath = RoundedRectangle(badgeRect, 7f);
            using var badgeFill = new SolidBrush(Color.FromArgb(40, accent));
            using var badgeTextBrush = new SolidBrush(accent);
            graphics.FillPath(badgeFill, badgePath);
            DrawString(graphics, badgeText, _subtitleFont, badgeTextBrush, badgeRect, StringAlignment.Center);
        }
        UiPaint.Segmented(graphics, _grainToggleBounds,
            zh ? new[] { "每日", "每周" } : new[] { "Daily", "Weekly" },
            grain == TokenActivityGrain.Weekly ? 1 : 0, _subtitleFont);

        string? hoverTip = null;
        var hoverTarget = RectangleF.Empty;
        var hoverAccent = scopeAccent ?? RecordedAccent;
        _cacheTileBounds = RectangleF.Empty;
        if (effectiveActivity is not null)
        {
            if (_hoverLogicalPoint is { } hoverPt
                && UiPaint.TryHitActivityHeatmap(_heatmapBounds, effectiveActivity, hoverPt, zh, out var computedLabel, out var hitWeek, out var hitDay, out var computedBounds))
            {
                var enriched = EnrichHeatmapTooltip(computedLabel, hitWeek, hitDay, effectiveActivity);
                hoverTip = enriched;
                hoverTarget = computedBounds;
                _hoverHeatmapLabel = enriched;
                _hoverHeatmapTargetBounds = computedBounds;
            }
            else
            {
                _hoverHeatmapLabel = null;
                _hoverHeatmapTargetBounds = RectangleF.Empty;
            }

            UiPaint.ActivityHeatmap(graphics, _heatmapBounds, effectiveActivity, _subtitleFont, zh, _hoverLogicalPoint, scopeAccent);
            using var tileFill = new SolidBrush(UiPalette.Slate500.WithAlpha(22));
            using var tileBorder = new Pen(UiPalette.Slate500.WithAlpha(36), 1);
            using var tileHoverBorder = new Pen(UiPalette.Slate300.WithAlpha(110), 1);
            using var avgBrush = new SolidBrush(UiPalette.Slate300);
            RectangleF StatCard(float x, string topLabel, string topValue, string bottomLabel, string bottomValue, Font bottomFont, Brush bottomBrush, bool highlightBorder = false)
            {
                var box = At(x, 318, 82, 36);
                using var tilePath = RoundedRectangle(box, 5);
                graphics.FillPath(tileFill, tilePath);
                graphics.DrawPath(highlightBorder ? tileHoverBorder : tileBorder, tilePath);
                TextAt(topLabel, _subtitleFont, muted, x + 6, 321, 34, 14);
                TextAt(topValue, _tableValueFont, primary, x + 32, 321, 44, 14, StringAlignment.Far);
                TextAt(bottomLabel, _subtitleFont, muted, x + 6, 337, 34, 13);
                TextAt(bottomValue, bottomFont, bottomBrush, x + 32, 337, 44, 13, StringAlignment.Far);
                return box;
            }

            var cache = EffectiveCacheStats();
            var cacheHit = cache?.TodayHitPercent ?? cache?.TotalHitPercent;
            var cacheText = cacheHit is { } hit ? NativeText.FormatCacheHitPercent(hit) : "—";
            using var cacheValueBrush = new SolidBrush(cacheHit is not null ? (scopeAccent ?? RecordedAccent) : UiPalette.Slate400);
            StatCard(
                20,
                zh ? "本周" : "Week",
                NativeText.FormatTokenCount(effectiveActivity.ThisWeekTokens),
                zh ? "周均" : "Wk avg",
                NativeText.FormatTokenCount(effectiveActivity.WeekAverage),
                _subtitleFont,
                avgBrush);
            StatCard(
                109,
                zh ? "本日" : "Today",
                NativeText.FormatTokenCount(effectiveActivity.TodayTokens),
                zh ? "日均" : "Day avg",
                NativeText.FormatTokenCount(effectiveActivity.DayAverage),
                _subtitleFont,
                avgBrush);
            _cacheTileBounds = StatCard(
                198,
                zh ? "总量" : "Total",
                NativeText.FormatTokenCount(effectiveActivity.AllTimeTotal),
                zh ? "缓存" : "Cache",
                cacheText,
                cacheHit is not null ? _tableValueFont : _subtitleFont,
                cacheValueBrush,
                highlightBorder: _hoverCacheLabel is { Length: > 0 });
            if (hoverTip is null && _hoverCacheLabel is { Length: > 0 } && _cacheTileBounds.Width > 0)
            {
                hoverTip = _hoverCacheLabel;
                hoverTarget = _cacheTileBounds;
                hoverAccent = _hoverCacheAccent;
            }
        }
        else
        {
            _hoverHeatmapLabel = null;
            _hoverHeatmapTargetBounds = RectangleF.Empty;
            TextAt(zh ? "暂无按日用量" : "No daily totals yet", _detailFont, muted, 24, 270, 252, 14);
        }

        if (HasProviderBreakdown && _content?.ProviderBreakdown is { } breakdown)
        {
            _breakdownPeriodBounds = At(112, 365, 168, 18);
            _breakdownBarBounds = At(20, 388, 260, 5);
            graphics.DrawLine(divider, body.X + 20, body.Y + 360, body.X + 280, body.Y + 360);
            TextAt(zh ? "各家明细" : "By tool", _subtitleFont, muted, 20, 367, 86, 14);
            UiPaint.Segmented(graphics, _breakdownPeriodBounds,
                zh ? new[] { "本日", "本周", "30天", "总量" } : new[] { "Day", "Wk", "30d", "All" },
                (int)_breakdownPeriod, _subtitleFont);

            DrawProviderBreakdown(graphics, breakdown, primary, muted);
            if (hoverTip is null && _hoverBreakdownLabel is { Length: > 0 } && _hoverBreakdownTargetBounds.Width > 0)
            {
                hoverTip = _hoverBreakdownLabel;
                hoverTarget = _hoverBreakdownTargetBounds;
                hoverAccent = _hoverBreakdownAccent;
            }
        }
        else
        {
            _breakdownPeriodBounds = RectangleF.Empty;
            _breakdownBarBounds = RectangleF.Empty;
            _breakdownHitTargets.Clear();
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
        }
        dy = tokenSectionHeight;

        // Live rates plus cumulative traffic (token totals + cache now live on the activity card).
        Panel(206, 68);
        var history = snapshot.NetworkHistory;
        var netTitle = _selectedProviderId is not null
            ? (zh ? "本机网络 · 全局" : "System network · All")
            : (zh ? "本机网络" : "System network");
        TextAt(netTitle, _metricLabelFont, muted, 24, 212, 140, 13);
        TextAt(zh ? $"{snapshot.NetworkInterfaces} 个接口" : $"{snapshot.NetworkInterfaces} NIC",
            _subtitleFont, muted, 168, 212, 108, 13, StringAlignment.Far);
        UiIcons.ArrowDown(graphics, At(24, 231, 9, 11), ReceiveAccent);
        TextAt(_metrics[3].Value, _metricValueFont, receive, 37, 229, 100, 15);
        UiIcons.ArrowUp(graphics, At(158, 231, 9, 11), SendAccent);
        TextAt(_metrics[4].Value, _metricValueFont, send, 171, 229, 105, 15);
        if (history is null)
        {
            TextAt(snapshot.NetworkHistorySaveFailed
                    ? (zh ? "流量记录待保存" : "Traffic checkpoint pending")
                    : (zh ? "等待流量计数" : "Waiting for traffic"),
                _subtitleFont, muted, 24, 251, 252, 13);
        }
        else
        {
            UiIcons.Traffic(graphics, At(24, 252, 10, 10), UiTokens.Muted);
            TextAt(NetworkUsageSampler.Total(history.TotalBytes), _subtitleFont, muted, 36, 251, 52, 13);
            UiIcons.ArrowDown(graphics, At(92, 253, 8, 9), ReceiveAccent);
            TextAt(NetworkUsageSampler.Total(history.ReceivedBytes), _subtitleFont, muted, 102, 251, 52, 13);
            UiIcons.ArrowUp(graphics, At(158, 253, 8, 9), SendAccent);
            TextAt(NetworkUsageSampler.Total(history.SentBytes), _subtitleFont, muted, 168, 251, 52, 13);
            TextAt(TotalsSince(history.Since, snapshot.CapturedAt), _subtitleFont, muted, 210, 251, 66, 13, StringAlignment.Far);
        }

        if (_sessionsVisible)
        {
            var sessionTop = 38f;
            var sessionHeight = (LiveRateBodyHeight + tokenSectionHeight) - sessionTop - 12;
            using (var path = RoundedRectangle(new RectangleF(body.X + rightX, body.Y + sessionTop, rightWidth, sessionHeight), 8))
            using (var fill = new SolidBrush(_backgroundTheme.ProviderGroup))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(divider, path);
            }
            DrawSessions(graphics, new RectangleF(body.X + rightX, body.Y + sessionTop, rightWidth, sessionHeight), primary, muted);
        }

        if (hoverTip is null && _hoverRateBreakdownLabel is { Length: > 0 } && _hoverRateBreakdownTargetBounds.Width > 0)
        {
            hoverTip = _hoverRateBreakdownLabel;
            hoverTarget = _hoverRateBreakdownTargetBounds;
            hoverAccent = _hoverRateBreakdownAccent;
        }
        if (hoverTip is { Length: > 0 } && hoverTarget.Width > 0)
            DrawHeatmapHoverOverlay(graphics, body, hoverTip, hoverTarget, hoverAccent);
    }

    private void DrawScopePills(Graphics graphics, RectangleF body, Brush primary, Brush muted)
    {
        _scopePillTargets.Clear();
        var providers = AvailableScopeProviders();
        if (providers.Count < 2) return;

        var zh = _text.IsChinese;
        var items = new List<(string? Id, string Label, Color Accent)>(providers.Count + 1)
        {
            (null, zh ? "全部" : "All", UiTokens.Accent),
        };
        foreach (var (id, name) in providers)
            items.Add((id, name, ProviderAccent(id)));

        var x = body.X + 122f;
        var y = body.Y + 12f;
        const float h = 16f;
        var maxX = body.Right - 84f;
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        foreach (var item in items)
        {
            var textW = (float)Math.Ceiling(graphics.MeasureString(item.Label, _subtitleFont).Width);
            var pillW = 6f + 4.5f + 4f + textW + 6f;
            if (x + pillW > maxX) break;

            var bounds = new RectangleF(x, y, pillW, h);
            var active = string.Equals(_selectedProviderId, item.Id, StringComparison.Ordinal);
            var hovered = _hoverLogicalPoint is { } pt && bounds.Contains(pt);

            using (var path = RoundedRectangle(bounds, h / 2f))
            using (var fill = new SolidBrush(active
                ? Color.FromArgb(46, item.Accent)
                : hovered ? UiPalette.Slate500.WithAlpha(36) : UiPalette.Slate500.WithAlpha(20)))
            using (var border = new Pen(active
                ? Color.FromArgb(145, item.Accent)
                : hovered ? UiPalette.Slate400.WithAlpha(90) : UiPalette.Slate500.WithAlpha(42), 1f))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }

            using (var dotBrush = new SolidBrush(item.Accent))
                graphics.FillEllipse(dotBrush, bounds.X + 6f, bounds.Y + (h - 4.5f) / 2f, 4.5f, 4.5f);
            DrawString(graphics, item.Label, _subtitleFont, active || hovered ? primary : muted,
                new RectangleF(bounds.X + 13.5f, bounds.Y, textW + 2f, h), StringAlignment.Near);

            _scopePillTargets.Add((bounds, item.Id, item.Label));
            x += pillW + 4f;
        }
        graphics.SmoothingMode = smoothing;
    }

    private void DrawRateBreakdown(
        Graphics graphics,
        RectangleF body,
        SystemUsageSnapshot snapshot,
        Brush primary)
    {
        _rateBreakdownHitTargets.Clear();
        var live = snapshot.CurrentLiveRate;
        IReadOnlyList<ProviderOutputRateShare>? shares;
        if (_selectedProviderId is { } scopedId)
        {
            var status = SelectedProviderLiveStatus(live);
            if (status is not { Measured: > 0 }) return;
            shares = [new ProviderOutputRateShare(scopedId, status.DisplayName, status.Measured, status.Estimated, 100.0)];
        }
        else
        {
            if (snapshot.CurrentOutputRate is not > 0 || live?.ProviderRates is not { Count: > 0 } allShares)
                return;
            shares = allShares;
        }

        var segments = LayoutRateBreakdownBar(_rateBarBounds, shares);
        var state = graphics.Save();
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var clipPath = RoundedRectangle(_rateBarBounds, 2.5f))
            graphics.SetClip(clipPath);
        foreach (var (share, rect) in segments)
        {
            using var segBrush = new SolidBrush(ProviderAccent(share.ProviderId));
            graphics.FillRectangle(segBrush, rect);
        }
        graphics.SmoothingMode = smoothing;
        graphics.Restore(state);

        RebuildRateBreakdownBarHitTargets(segments, shares.Count);

        var x = body.X + 24f;
        var y = body.Y + 98f;
        var maxX = body.X + 276f;
        var displayed = Math.Min(4, shares.Count);
        for (var i = 0; i < displayed; i++)
        {
            var share = shares[i];
            var rateValue = FormatCompactRate(share.Measured);
            var text = shares.Count == 1
                ? $"{share.DisplayName} {rateValue} tok/s"
                : $"{share.DisplayName} {rateValue}";
            var textWidth = (float)Math.Ceiling(graphics.MeasureString(text, _subtitleFont).Width) + 1f;
            var dotWidth = 4.5f;
            var dotGap = 1.5f;
            var itemWidth = dotWidth + dotGap + textWidth;
            if (x + itemWidth > maxX && i > 0) break;

            var accent = ProviderAccent(share.ProviderId);
            var itemSmoothing = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var dotBrush = new SolidBrush(accent))
                graphics.FillEllipse(dotBrush, x, y + 4f, dotWidth, dotWidth);
            graphics.SmoothingMode = itemSmoothing;

            var availableTextWidth = Math.Max(1f, Math.Min(textWidth, maxX - (x + dotWidth + dotGap)));
            DrawString(graphics, text, _subtitleFont, primary,
                new RectangleF(x + dotWidth + dotGap, y, availableTextWidth, 13f), StringAlignment.Near);
            _rateBreakdownHitTargets.Add((
                new RectangleF(x, y, dotWidth + dotGap + availableTextWidth, 13f),
                FormatRateBreakdownTooltip(share, shares.Count),
                accent));

            x += itemWidth + 3f;
        }
    }

    private void RebuildRateBreakdownBarHitTargets()
    {
        _rateBreakdownHitTargets.Clear();
        var snapshot = _content?.Snapshot;
        var live = snapshot?.CurrentLiveRate;
        if (_rateBarBounds.Width <= 0) return;
        IReadOnlyList<ProviderOutputRateShare>? shares;
        if (_selectedProviderId is { } scopedId)
        {
            var status = SelectedProviderLiveStatus(live);
            if (status is not { Measured: > 0 }) return;
            shares = [new ProviderOutputRateShare(scopedId, status.DisplayName, status.Measured, status.Estimated, 100.0)];
        }
        else
        {
            if (snapshot?.CurrentOutputRate is not > 0 || live?.ProviderRates is not { Count: > 0 } allShares)
                return;
            shares = allShares;
        }
        var segments = LayoutRateBreakdownBar(_rateBarBounds, shares);
        RebuildRateBreakdownBarHitTargets(segments, shares.Count);
    }

    private void RebuildRateBreakdownBarHitTargets(
        IReadOnlyList<(ProviderOutputRateShare Share, RectangleF Rect)> segments,
        int providerCount)
    {
        foreach (var (share, rect) in segments)
        {
            var hitRect = new RectangleF(rect.X, rect.Y - 3f, rect.Width, rect.Height + 6f);
            _rateBreakdownHitTargets.Add((hitRect, FormatRateBreakdownTooltip(share, providerCount), ProviderAccent(share.ProviderId)));
        }
    }

    private static string FormatRateBreakdownTooltip(ProviderOutputRateShare share, int providerCount) =>
        $"{share.DisplayName} · {FormatSharePercent(share.SharePercent, providerCount)} · {share.Measured.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";

    private static string FormatCompactRate(double rate) =>
        rate >= 100
            ? rate.ToString("0", System.Globalization.CultureInfo.InvariantCulture)
            : rate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture);

    internal static IReadOnlyList<(ProviderOutputRateShare Share, RectangleF Rect)> LayoutRateBreakdownBar(
        RectangleF barBounds,
        IReadOnlyList<ProviderOutputRateShare> shares)
    {
        var count = Math.Min(4, shares.Count);
        if (count == 0 || barBounds.Width <= 0 || barBounds.Height <= 0) return [];

        double total = 0;
        for (var i = 0; i < count; i++)
            total += Math.Max(0d, shares[i].Measured);
        if (total <= 0) return [];

        var gap = count > 1 ? 1.5f : 0f;
        var usable = Math.Max(1f, barBounds.Width - (count - 1) * gap);
        var minWidth = count > 1 ? Math.Min(5f, usable / count) : usable;

        var widths = new float[count];
        var deficit = 0f;
        var spareCapacity = 0f;
        for (var i = 0; i < count; i++)
        {
            var raw = (float)(usable * (Math.Max(0d, shares[i].Measured) / total));
            if (raw < minWidth)
            {
                deficit += minWidth - raw;
                widths[i] = minWidth;
            }
            else
            {
                spareCapacity += raw - minWidth;
                widths[i] = raw;
            }
        }

        if (deficit > 0 && spareCapacity > 0)
        {
            for (var i = 0; i < count; i++)
            {
                if (widths[i] <= minWidth) continue;
                var spare = widths[i] - minWidth;
                widths[i] -= deficit * (spare / spareCapacity);
            }
        }

        var result = new (ProviderOutputRateShare, RectangleF)[count];
        var x = barBounds.X;
        for (var i = 0; i < count; i++)
        {
            var width = i == count - 1
                ? Math.Max(1f, barBounds.Right - x)
                : Math.Max(1f, widths[i]);
            result[i] = (shares[i], new RectangleF(x, barBounds.Y, width, barBounds.Height));
            x += width + gap;
        }
        return result;
    }

    private void DrawProviderBreakdown(Graphics graphics, ProviderTokenBreakdown breakdown, Brush primary, Brush muted)
    {
        using var trackBrush = new SolidBrush(UiPalette.Slate500.WithAlpha(34));
        graphics.FillRoundedRectangle(trackBrush, _breakdownBarBounds, 2.5f);

        var shares = breakdown.For(_breakdownPeriod);
        RebuildBreakdownHitTargets();
        if (shares.Count == 0)
        {
            DrawString(graphics, _text.IsChinese ? "该周期暂无用量" : "No usage in this period",
                _subtitleFont, muted, new RectangleF(_breakdownBarBounds.X, _breakdownBarBounds.Bottom + 10f, _breakdownBarBounds.Width, 16f), StringAlignment.Center);
            return;
        }

        var segments = LayoutBreakdownBar(_breakdownBarBounds, shares);
        var state = graphics.Save();
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var clipPath = RoundedRectangle(_breakdownBarBounds, 2.5f))
            graphics.SetClip(clipPath);
        foreach (var (share, rect) in segments)
        {
            var dimmed = _selectedProviderId is not null && !string.Equals(_selectedProviderId, share.ProviderId, StringComparison.Ordinal);
            var segColor = ProviderAccent(share.ProviderId);
            using var segBrush = new SolidBrush(dimmed ? Color.FromArgb(90, segColor) : segColor);
            graphics.FillRectangle(segBrush, rect);
        }
        graphics.SmoothingMode = smoothing;
        graphics.Restore(state);

        var legendX = _breakdownBarBounds.X;
        var legendY = _breakdownBarBounds.Bottom + 4f;
        var displayed = Math.Min(4, shares.Count);
        using var dimPrimary = new SolidBrush(UiPalette.Slate400);
        for (var i = 0; i < displayed; i++)
        {
            var share = shares[i];
            var rowY = legendY + i * 13f;
            var rowRect = new RectangleF(legendX - 2f, rowY, _breakdownBarBounds.Width + 4f, 13f);
            var selected = string.Equals(_selectedProviderId, share.ProviderId, StringComparison.Ordinal);
            var dimmed = _selectedProviderId is not null && !selected;
            var hovered = _hoverLogicalPoint is { } pt && rowRect.Contains(pt);
            var accent = ProviderAccent(share.ProviderId);

            if (selected || hovered)
            {
                using var rowPath = RoundedRectangle(rowRect, 3.5f);
                using var rowFill = new SolidBrush(selected ? Color.FromArgb(32, accent) : UiPalette.Slate500.WithAlpha(24));
                graphics.FillPath(rowFill, rowPath);
                if (selected)
                {
                    using var rowBorder = new Pen(Color.FromArgb(95, accent), 1f);
                    graphics.DrawPath(rowBorder, rowPath);
                }
            }

            using (var dotBrush = new SolidBrush(dimmed ? Color.FromArgb(130, accent) : accent))
                graphics.FillEllipse(dotBrush, legendX + 1f, rowY + 4f, 5f, 5f);
            DrawString(graphics, share.DisplayName, _subtitleFont, dimmed ? dimPrimary : primary,
                new RectangleF(legendX + 9f, rowY, 44f, 13f), StringAlignment.Near);
            DrawString(graphics, FormatSharePercent(share.SharePercent, shares.Count), _subtitleFont, muted,
                new RectangleF(legendX + 54f, rowY, 44f, 13f), StringAlignment.Far);
            DrawString(graphics, NativeText.FormatTokenCount(share.Tokens), _subtitleFont, dimmed ? muted : primary,
                new RectangleF(legendX + 102f, rowY, 54f, 13f), StringAlignment.Far);

            var cacheText = share.CacheHitPercent is { } hit ? NativeText.FormatCacheHitPercent(hit) : "—";
            var cacheColor = share.CacheHitPercent is { } ch
                ? (ch >= 95 ? RecordedAccent : ch >= 88 ? ReceiveAccent : EstimateAccent)
                : UiPalette.Slate500;
            if (dimmed) cacheColor = Color.FromArgb(150, cacheColor);
            if (share.CacheHitPercent is not null)
                UiIcons.Cache(graphics, new RectangleF(legendX + 194f, rowY + 2f, 9f, 9f), cacheColor);
            using var cacheBrush = new SolidBrush(cacheColor);
            DrawString(graphics, cacheText, _subtitleFont, cacheBrush,
                new RectangleF(legendX + 205f, rowY, 53f, 13f), StringAlignment.Far);
        }
    }

    private string FormatBreakdownTooltip(ProviderTokenShare share, int providerCount)
    {
        var baseText = $"{share.DisplayName} · {FormatSharePercent(share.SharePercent, providerCount)} · {NativeText.FormatTokenCount(share.Tokens)}";
        if (share.CacheHitPercent is not { } hit) return baseText;
        var zh = _text.IsChinese;
        var cachePart = $"{(zh ? "缓存" : "Cache")} {NativeText.FormatCacheHitPercent(hit)}";
        if (share.CacheReadTokens is > 0)
        {
            var rw = share.CacheWriteTokens is > 0
                ? $"{(zh ? "读" : "R")} {NativeText.FormatTokenCount(share.CacheReadTokens.Value)} / {(zh ? "写" : "W")} {NativeText.FormatTokenCount(share.CacheWriteTokens.Value)}"
                : $"{(zh ? "读" : "R")} {NativeText.FormatTokenCount(share.CacheReadTokens.Value)}";
            return $"{baseText} · {cachePart} ({rw})";
        }
        return $"{baseText} · {cachePart}";
    }

    private void RebuildBreakdownHitTargets()
    {
        _breakdownHitTargets.Clear();
        if (!HasProviderBreakdown || _content?.ProviderBreakdown is not { } breakdown || _breakdownBarBounds.Width <= 0)
        {
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
            return;
        }

        var shares = breakdown.For(_breakdownPeriod);
        if (shares.Count == 0)
        {
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
            return;
        }

        foreach (var (share, rect) in LayoutBreakdownBar(_breakdownBarBounds, shares))
        {
            var label = FormatBreakdownTooltip(share, shares.Count);
            var hitRect = new RectangleF(rect.X, rect.Y - 3f, rect.Width, rect.Height + 6f);
            _breakdownHitTargets.Add((hitRect, label, ProviderAccent(share.ProviderId), share.ProviderId));
        }

        var legendX = _breakdownBarBounds.X;
        var legendY = _breakdownBarBounds.Bottom + 4f;
        var displayed = Math.Min(4, shares.Count);
        for (var i = 0; i < displayed; i++)
        {
            var share = shares[i];
            var rowY = legendY + i * 13f;
            var label = FormatBreakdownTooltip(share, shares.Count);
            _breakdownHitTargets.Add((new RectangleF(legendX - 2f, rowY, _breakdownBarBounds.Width + 4f, 13f), label, ProviderAccent(share.ProviderId), share.ProviderId));
        }
    }

    internal static IReadOnlyList<(ProviderTokenShare Share, RectangleF Rect)> LayoutBreakdownBar(
        RectangleF barBounds,
        IReadOnlyList<ProviderTokenShare> shares)
    {
        var count = Math.Min(4, shares.Count);
        if (count == 0 || barBounds.Width <= 0 || barBounds.Height <= 0) return [];

        double total = 0;
        for (var i = 0; i < count; i++)
            total += Math.Max(0d, shares[i].Tokens);
        if (total <= 0) return [];

        var gap = count > 1 ? 1.5f : 0f;
        var usable = Math.Max(1f, barBounds.Width - (count - 1) * gap);
        var minWidth = count > 1 ? Math.Min(5f, usable / count) : usable;

        var widths = new float[count];
        var deficit = 0f;
        var spareCapacity = 0f;
        for (var i = 0; i < count; i++)
        {
            var raw = (float)(usable * (Math.Max(0d, shares[i].Tokens) / total));
            if (raw < minWidth)
            {
                deficit += minWidth - raw;
                widths[i] = minWidth;
            }
            else
            {
                spareCapacity += raw - minWidth;
                widths[i] = raw;
            }
        }

        if (deficit > 0 && spareCapacity > 0)
        {
            for (var i = 0; i < count; i++)
            {
                if (widths[i] <= minWidth) continue;
                var spare = widths[i] - minWidth;
                widths[i] -= deficit * (spare / spareCapacity);
            }
        }

        var result = new (ProviderTokenShare, RectangleF)[count];
        var x = barBounds.X;
        for (var i = 0; i < count; i++)
        {
            var width = i == count - 1
                ? Math.Max(1f, barBounds.Right - x)
                : Math.Max(1f, widths[i]);
            result[i] = (shares[i], new RectangleF(x, barBounds.Y, width, barBounds.Height));
            x += width + gap;
        }
        return result;
    }

    internal static string FormatSharePercent(double sharePercent, int providerCount)
    {
        if (sharePercent <= 0) return "0%";
        if (sharePercent < 0.1) return "<0.1%";
        if (sharePercent >= 99.95 && providerCount > 1) return ">99.9%";
        if (sharePercent >= 99.95) return "100%";
        return $"{sharePercent.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)}%";
    }

    private static Color ProviderAccent(string providerId) => providerId switch
    {
        ExternalProviderTokenLedger.CodexProviderId => Color.FromArgb(70, 229, 154),
        ExternalProviderTokenLedger.AntigravityProviderId => Color.FromArgb(66, 133, 244),
        ExternalProviderTokenLedger.GrokProviderId => Color.FromArgb(56, 189, 248),
        ExternalProviderTokenLedger.ClaudeProviderId => Color.FromArgb(245, 158, 11),
        _ => UiTokens.Accent,
    };

    private void DrawHeatmapHoverOverlay(Graphics graphics, RectangleF body, string tip, RectangleF target, Color? accent = null)
    {
        var split = tip.IndexOf(" · ", StringComparison.Ordinal);
        var dateText = split >= 0 ? tip[..split] : tip;
        var valueText = split >= 0 ? tip[(split + 3)..] : string.Empty;

        var dateWidth = graphics.MeasureString(dateText, _detailFont).Width;
        var valueWidth = valueText.Length > 0 ? graphics.MeasureString(valueText, _tableValueFont).Width : 0f;
        const float height = 22f;
        var width = 8f + 4f + 4f + dateWidth + (valueWidth > 0 ? 4f + valueWidth : 0f) + 6f;

        var centerX = target.X + target.Width / 2f;
        var minX = body.X + 14f;
        var maxX = body.Right - 14f - width;
        var x = Math.Clamp(centerX - width / 2f, minX, Math.Max(minX, maxX));

        const float gap = 5f;
        var placeAbove = target.Y >= body.Y + 206f && target.Y - height - gap >= body.Y + 206f;
        var y = placeAbove ? target.Y - height - gap : target.Bottom + gap;
        var pill = new RectangleF(x, y, width, height);

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(pill.X, pill.Y + 2f, pill.Width, pill.Height), 6f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(95, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        using var bgBrush = new SolidBrush(Color.FromArgb(246, 15, 20, 30));
        using var borderPen = new Pen(Color.FromArgb(190, 129, 140, 248), 1f);
        using (var pillPath = RoundedRectangle(pill, 6f))
        {
            graphics.FillPath(bgBrush, pillPath);
            graphics.DrawPath(borderPen, pillPath);
        }

        var tipX = Math.Clamp(centerX, pill.X + 7f, pill.Right - 7f);
        if (placeAbove)
        {
            PointF[] fillTri = [new(tipX - 4f, pill.Bottom - 0.6f), new(tipX + 4f, pill.Bottom - 0.6f), new(tipX, pill.Bottom + 3.6f)];
            graphics.FillPolygon(bgBrush, fillTri);
            graphics.DrawLine(borderPen, tipX - 4f, pill.Bottom, tipX, pill.Bottom + 3.6f);
            graphics.DrawLine(borderPen, tipX, pill.Bottom + 3.6f, tipX + 4f, pill.Bottom);
        }
        else
        {
            PointF[] fillTri = [new(tipX - 4f, pill.Top + 0.6f), new(tipX + 4f, pill.Top + 0.6f), new(tipX, pill.Top - 3.6f)];
            graphics.FillPolygon(bgBrush, fillTri);
            graphics.DrawLine(borderPen, tipX - 4f, pill.Top, tipX, pill.Top - 3.6f);
            graphics.DrawLine(borderPen, tipX, pill.Top - 3.6f, tipX + 4f, pill.Top);
        }

        using var dotBrush = new SolidBrush(accent ?? RecordedAccent);
        graphics.FillEllipse(dotBrush, pill.X + 8f, pill.Y + (pill.Height - 4f) / 2f, 4f, 4f);
        using var dateBrush = new SolidBrush(UiPalette.Slate200);
        UiPaint.Text(graphics, dateText, _detailFont, dateBrush,
            new RectangleF(pill.X + 16f, pill.Y + 3.5f, dateWidth + 2f, 15f), StringAlignment.Near, ellipsis: false);
        if (valueText.Length > 0)
        {
            UiPaint.Text(graphics, valueText, _tableValueFont, dotBrush,
                new RectangleF(pill.X + 16f + dateWidth + 4f, pill.Y + 3.5f, valueWidth + 2f, 15f), StringAlignment.Near, ellipsis: false);
        }
        graphics.SmoothingMode = smoothing;
    }

    /// <summary>"Since" stamp of the totals: month/day and time, with the year only when it differs.</summary>
    internal static string TotalsSince(DateTimeOffset since, DateTimeOffset now)
    {
        var local = since.ToLocalTime();
        return local.ToString(local.Year == now.ToLocalTime().Year ? "M/d HH:mm" : "yyyy/M/d HH:mm", System.Globalization.CultureInfo.InvariantCulture);
    }

    /// <summary>Area curve of hourly tokens: shared accent, faint baseline, the current hour marked.</summary>
    internal static void DrawHourlyCurve(Graphics graphics, RectangleF bounds, IReadOnlyList<long>? hourly)
    {
        using (var baseline = new Pen(UiPalette.Slate500.WithAlpha(60), 1))
            graphics.DrawLine(baseline, bounds.Left, bounds.Bottom - .5f, bounds.Right, bounds.Bottom - .5f);
        if (hourly is not { Count: > 1 }) return;
        var peak = Math.Max(1, hourly.Max());
        var step = bounds.Width / (hourly.Count - 1);
        var points = hourly.Select((value, index) => new PointF(
            bounds.Left + index * step,
            bounds.Bottom - 1 - (float)(value / (double)peak) * (bounds.Height - 3))).ToArray();
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
        using (var area = new System.Drawing.Drawing2D.GraphicsPath())
        {
            area.AddLine(bounds.Left, bounds.Bottom, points[0].X, points[0].Y);
            area.AddCurve(points, .35f);
            area.AddLine(points[^1].X, points[^1].Y, bounds.Right, bounds.Bottom);
            area.CloseFigure();
            using var fill = new System.Drawing.Drawing2D.LinearGradientBrush(bounds, UiTokens.Accent.WithAlpha(90), UiTokens.Accent.WithAlpha(8),
                System.Drawing.Drawing2D.LinearGradientMode.Vertical);
            graphics.FillPath(fill, area);
        }
        using (var line = new Pen(UiTokens.Accent, 1.5f) { LineJoin = System.Drawing.Drawing2D.LineJoin.Round })
            graphics.DrawCurve(line, points, .35f);
        using (var dot = new SolidBrush(UiTokens.TextStrong))
            graphics.FillEllipse(dot, points[^1].X - 2.5f, points[^1].Y - 2.5f, 5, 5);
        graphics.SmoothingMode = smoothing;
    }

    /// <summary>
    /// Active Codex conversations with their own live tok/s, model, state, output and average
    /// speed: the per-conversation view that used to live on the Codex usage card.
    /// </summary>
    private void DrawSessions(Graphics graphics, RectangleF panel, Brush primary, Brush muted)
    {
        var zh = _text.IsChinese;
        string title;
        if (_selectedProviderId is { } scopeId)
        {
            var name = ProviderDisplayName(scopeId);
            title = _sessionsRecent
                ? (zh ? $"{name} 最近会话 · {_sessions.Length}" : $"{name} recent · {_sessions.Length}")
                : (zh ? $"{name} 活跃会话 · {_activeSessionCount}" : $"{name} active · {_activeSessionCount}");
        }
        else
        {
            title = _sessionsRecent
                ? (zh ? $"最近会话 · {_sessions.Length}" : $"Recent chats · {_sessions.Length}")
                : (zh ? $"活跃会话 · {_activeSessionCount}" : $"Active chats · {_activeSessionCount}");
        }
        const float pad = 12f;
        var hasNumberedInstance = _sessions.Any(s => s.InstanceNumber > 0 || (s.InstanceLabel is { Length: > 5 }));
        var chipWidth = hasNumberedInstance ? 62f : 50f;
        const float speedWidth = 56f;
        const float totalWidth = 46f;
        const float cacheWidth = 48f;
        const float firstWidth = 38f;
        var speedLeft = panel.Right - pad - speedWidth;
        var totalLeft = speedLeft - totalWidth;
        var cacheLeft = totalLeft - cacheWidth;
        var firstLeft = cacheLeft - firstWidth;
        var modelLeft = panel.X + pad;
        var modelWidth = Math.Max(48f, firstLeft - 4 - modelLeft);
        var chipLeft = panel.X + pad;
        var titleLeft = chipLeft + chipWidth + 6;
        var titleWidth = Math.Max(48f, panel.Right - pad - titleLeft);

        DrawString(graphics, title, _metricLabelFont, muted,
            new RectangleF(panel.X + pad, panel.Y + 9, panel.Width - pad * 2, 13), StringAlignment.Near);
        if (_sessions.Length == 0)
        {
            DrawString(graphics, zh ? "暂无会话读数" : "No chat data yet", _detailFont, muted,
                new RectangleF(panel.X + pad, panel.Y + SessionHeaderHeight + 6, panel.Width - 24, 15), StringAlignment.Near);
            return;
        }

        using var recorded = new SolidBrush(RecordedAccent);
        using var estimated = new SolidBrush(EstimateAccent);
        using var toolBrush = new SolidBrush(SendAccent);
        using var idle = new SolidBrush(UiPalette.Slate500);
        using var rowDivider = new Pen(UiPalette.Slate400.WithAlpha(28), 1);
        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };
        using var chipLabel = new StringFormat(StringFormatFlags.NoWrap)
        {
            Alignment = StringAlignment.Center,
            LineAlignment = StringAlignment.Center,
            Trimming = StringTrimming.EllipsisCharacter,
        };
        for (var index = 0; index < _sessions.Length; index++)
        {
            var turn = _sessions[index];
            var top = panel.Y + SessionHeaderHeight + index * SessionRowHeight;
            if (index > 0) graphics.DrawLine(rowDivider, panel.X + pad, top - 1, panel.Right - pad, top - 1);
            var live = turn.LiveRate is { Total: > 0 } rate ? rate : null;
            var accent = live is null ? (turn.State == "running" ? recorded : idle)
                : live.Estimated > 0 ? estimated : recorded;

            // Line 1: taskbar-ring-linked provider/instance chip · full-width title.
            var instanceLabel = string.IsNullOrWhiteSpace(turn.InstanceLabel)
                ? (turn.InstanceNumber > 0 ? $"Codex · {turn.InstanceNumber}" : "Codex")
                : turn.InstanceLabel;
            var ringColor = turn.InstanceRemainingPercent is not null
                ? InstanceRingColor(turn.InstanceRemainingPercent)
                : ProviderSessionAccent(turn.ProviderId);
            var chip = new RectangleF(chipLeft, top + 2, chipWidth, 15);
            using (var path = RoundedRectangle(chip, 7.5f))
            using (var chipFill = new SolidBrush(Color.FromArgb(36, ringColor)))
            using (var chipBorder = new Pen(Color.FromArgb(88, ringColor), 1f))
            {
                graphics.FillPath(chipFill, path);
                graphics.DrawPath(chipBorder, path);
            }
            DrawInstanceRing(graphics, new RectangleF(chip.X + 2.5f, chip.Y + 1.5f, 12f, 12f), turn.InstanceRemainingPercent, ringColor, turn.ProviderId);
            using (var chipText = new SolidBrush(ringColor))
            {
                graphics.DrawString(instanceLabel, _subtitleFont, chipText,
                    new RectangleF(chip.X + 15.5f, chip.Y, chip.Width - 17.5f, chip.Height), chipLabel);
            }

            graphics.DrawString(_text.CodexTurnName(turn), _detailFont, primary,
                new RectangleF(titleLeft, top + 2, titleWidth, 15), trimmed);

            // Line 2: model · effort, first-token latency, cache hit rate, this-turn tokens, and live tok/s.
            var metricsTop = top + 17;
            void Metric(float x, float width, Action<Graphics, RectangleF, Color> icon, string value)
            {
                icon(graphics, new RectangleF(x, metricsTop + 1.5f, 10, 10), UiTokens.Muted);
                DrawString(graphics, value, _subtitleFont, muted,
                    new RectangleF(x + 12, metricsTop, width - 13, 13), StringAlignment.Near);
            }
            var modelEffort = string.IsNullOrWhiteSpace(turn.Model) && string.IsNullOrWhiteSpace(turn.Effort)
                ? "—"
                : string.IsNullOrWhiteSpace(turn.Effort) ? turn.Model ?? "—"
                : string.IsNullOrWhiteSpace(turn.Model) ? turn.Effort
                : $"{turn.Model} · {turn.Effort}";
            graphics.DrawString(modelEffort, _subtitleFont, muted,
                new RectangleF(modelLeft, metricsTop, modelWidth, 13), trimmed);
            var first = turn.FirstTokenSeconds is { } seconds && double.IsFinite(seconds) && seconds >= 0
                ? (seconds < 10
                    ? seconds.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)
                    : seconds.ToString("0", System.Globalization.CultureInfo.InvariantCulture)) + "s"
                : "—";
            var total = Math.Max(0, turn.OutputTokens) + Math.Max(0, turn.InputTokens ?? 0);
            var totalText = turn.InputTokens is null && turn.OutputTokens <= 0
                ? "—"
                : NativeText.FormatTokenCount(total);
            Metric(firstLeft, firstWidth, UiIcons.Clock, first);
            Metric(cacheLeft, cacheWidth, UiIcons.Cache, NativeText.FormatCacheHitPercent(turn.CacheHitPercent));
            Metric(totalLeft, totalWidth, UiIcons.Tokens, totalText);
            string speed;
            Brush speedBrush;
            var speedFont = _tableValueFont;
            if (live is { HasRecordedResponse: true })
            {
                speed = $"{live.Measured.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
                speedBrush = accent;
            }
            else if (live is not null || turn.State == "running")
            {
                if (IsExternalProvider(turn.ProviderId) && turn.State == "running")
                {
                    speed = zh ? "运行中" : "Running";
                    speedBrush = recorded;
                }
                else
                {
                    speed = zh ? "待记录" : "No sample";
                    speedBrush = muted;
                }
                speedFont = _subtitleFont;
            }
            else if (turn.OutputTokensPerSecond is { } avg && double.IsFinite(avg) && avg > 0)
            {
                speed = $"{avg.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
                speedBrush = muted;
                speedFont = _subtitleFont;
            }
            else
            {
                speed = "—";
                speedBrush = muted;
            }
            DrawString(graphics, speed, speedFont,
                speedBrush, new RectangleF(speedLeft, metricsTop - .5f, speedWidth, 14), StringAlignment.Far);
        }
    }

    private static bool IsExternalProvider(string? providerId) =>
        providerId is { Length: > 0 }
        && !string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal);

    private static Color ProviderSessionAccent(string? providerId) =>
        IsExternalProvider(providerId) ? ProviderAccent(providerId!) : RecordedAccent;

    private static Image SessionLogo(string? providerId) => providerId switch
    {
        ExternalProviderTokenLedger.AntigravityProviderId => ProviderIcons.For(UsageProviderIds.Antigravity) ?? OpenAiLogo,
        ExternalProviderTokenLedger.GrokProviderId => ProviderIcons.For(UsageProviderIds.Grok) ?? OpenAiLogo,
        ExternalProviderTokenLedger.ClaudeProviderId => ProviderIcons.For(UsageProviderIds.Claude) ?? OpenAiLogo,
        _ => OpenAiLogo,
    };

    private static Color InstanceRingColor(double? remaining) => GlassDockLayout.Band(remaining) switch
    {
        "red" => Color.FromArgb(255, 99, 99),
        "amber" => Color.FromArgb(252, 196, 64),
        "green" => Color.FromArgb(52, 220, 150),
        _ => RecordedAccent,
    };

    private void DrawInstanceRing(Graphics graphics, RectangleF bounds, double? remaining, Color ringColor, string? providerId)
    {
        const float stroke = 1.4f;
        var core = RectangleF.Inflate(bounds, -stroke - .2f, -stroke - .2f);
        var pixels = Math.Max(8, (int)MathF.Round(core.Width * _scale));
        var baked = GlassDockPainter.BakedIcon(SessionLogo(providerId), pixels, .3f * _scale, .92f);
        var interpolation = graphics.InterpolationMode;
        graphics.InterpolationMode = InterpolationMode.HighQualityBilinear;
        graphics.DrawImage(baked, core);
        graphics.InterpolationMode = interpolation;

        var ellipse = RectangleF.Inflate(bounds, -stroke / 2, -stroke / 2);
        using (var track = new Pen(Color.FromArgb(52, 255, 255, 255), stroke))
            graphics.DrawEllipse(track, ellipse);
        var sweep = remaining is null ? 360f : GlassDockLayout.RingSweep(remaining);
        if (sweep > 0)
        {
            using var arc = new Pen(ringColor, stroke) { StartCap = LineCap.Round, EndCap = LineCap.Round };
            if (sweep >= 360f) graphics.DrawEllipse(arc, ellipse);
            else graphics.DrawArc(arc, ellipse, GlassDockLayout.RingStart(remaining), sweep);
        }
    }

    private void DrawMetricRow(
        Graphics graphics,
        RectangleF bounds,
        MetricRow metric,
        Brush primary,
        Brush muted)
    {
        var color = metric.Percent is { } percent ? UsageColor(percent) : UiPalette.Slate500;
        using var valueBrush = new SolidBrush(color);
        DrawString(graphics, metric.Label, _metricLabelFont, primary,
            new RectangleF(bounds.X, bounds.Y, 44, 14), StringAlignment.Near);
        DrawString(graphics, metric.Value, _metricValueFont, valueBrush,
            new RectangleF(bounds.Right - 44, bounds.Y - 1, 44, 16), StringAlignment.Far);

        UiPaint.ProgressBar(graphics, new RectangleF(bounds.X + 44, bounds.Y + 6, bounds.Width - 96, 3),
            metric.Percent / 100, color, UiPalette.Slate500.WithAlpha(48));
        DrawString(graphics, metric.Detail, _subtitleFont, muted,
            new RectangleF(bounds.X + 44, bounds.Y + 18, bounds.Width - 44, 14), StringAlignment.Near);
    }

    private void DrawProcessRow(
        Graphics graphics,
        RectangleF body,
        float y,
        ProcessRow process,
        Brush primary,
        Brush muted)
    {
        var countWidth = process.Count.Length == 0 ? 0 : graphics.MeasureString(process.Count, _subtitleFont).Width;
        var nameWidth = 124 - (countWidth > 0 ? countWidth + 4 : 0);
        DrawString(graphics, process.Name, _detailFont, primary,
            new RectangleF(body.X + 16, y, nameWidth, 15), StringAlignment.Near);
        if (countWidth > 0)
        {
            var nameEnd = Math.Min(nameWidth, graphics.MeasureString(process.Name, _detailFont).Width);
            DrawString(graphics, process.Count, _subtitleFont, muted,
                new RectangleF(body.X + 16 + nameEnd + 4, y + 1, countWidth, 14), StringAlignment.Near);
        }
        DrawProcessValues(graphics, body, y, _tableValueFont, primary, process.Cpu, process.Memory, process.Gpu);
    }

    private void DrawProcessValues(
        Graphics graphics,
        RectangleF body,
        float y,
        Font font,
        Brush brush,
        string cpu,
        string memory,
        string gpu)
    {
        DrawString(graphics, cpu, font, brush,
            new RectangleF(body.X + 146, y, 34, 15), StringAlignment.Far);
        DrawString(graphics, memory, font, brush,
            new RectangleF(body.X + 184, y, 62, 15), StringAlignment.Far);
        DrawString(graphics, gpu, font, brush,
            new RectangleF(body.X + 250, y, 34, 15), StringAlignment.Far);
    }

    private void AdvanceEntrance()
    {
        var progress = Math.Clamp((DateTime.UtcNow - _entranceStarted).TotalMilliseconds / 130, 0, 1);
        var eased = TaskbarPopoverMath.EntranceEase(progress);
        var location = TaskbarPopoverMath.Interpolate(_entranceLocation, _restingLocation, eased);
        Opacity = TaskbarPopoverMath.FadeIn(.01, eased);
        if (!TaskbarPlacement.ShowAt(Handle, location, ClientSize)) Location = location;
        if (progress < 1) return;
        _entranceTimer.Stop();
        Opacity = 1;
        if (!TaskbarPlacement.ShowAt(Handle, _restingLocation, ClientSize)) Location = _restingLocation;
    }

    private void AdvanceExit()
    {
        var progress = Math.Clamp((DateTime.UtcNow - _exitStarted).TotalMilliseconds / ExitDurationMs, 0, 1);
        var eased = TaskbarPopoverMath.ExitEase(progress);
        var location = TaskbarPopoverMath.Interpolate(_exitStartLocation, _exitLocation, eased);
        Opacity = TaskbarPopoverMath.FadeOut(_exitStartOpacity, eased);
        if (!TaskbarPlacement.ShowAt(Handle, location, ClientSize)) Location = location;
        if (progress < 1) return;
        _exitTimer.Stop();
        Opacity = 1;
        Hide();
    }

    private RectangleF BodyBounds() => TaskbarPopoverMath.BodyBounds(
        _tailSide,
        _logicalBodyWidth,
        _logicalBodyHeight,
        LogicalTailSize);

    private PointF[] TailPoints(RectangleF body) => TaskbarPopoverMath.TailPoints(
        _tailSide,
        body,
        _tailOffset,
        LogicalTailSize);

    private void UpdateWindowRegion()
    {
        if (ClientSize.Width <= 0 || ClientSize.Height <= 0) return;
        var body = BodyBounds();
        using var bodyPath = RoundedRectangle(body, 10);
        using var tailPath = new GraphicsPath();
        tailPath.AddPolygon(TailPoints(body));
        using var matrix = new Matrix();
        matrix.Scale(_scale, _scale);
        bodyPath.Transform(matrix);
        tailPath.Transform(matrix);
        var next = new Region(bodyPath);
        next.Union(tailPath);
        Region?.Dispose();
        Region = next;
    }

    private int Scale(int value) => Math.Max(1, (int)Math.Round(value * _scale));

    private static string FormatUsage(double? value)
    {
        if (value is null) return "—";
        if (value <= 0) return "0%";
        if (value < 1) return "<1%";
        return $"{Math.Round(value.Value):0}%";
    }

    internal static string FormatProcessMemory(ulong bytes)
    {
        const double bytesPerMegabyte = 1024d * 1024;
        const double bytesPerGigabyte = 1024d * 1024 * 1024;
        if (bytes >= bytesPerGigabyte) return $"{bytes / bytesPerGigabyte:0.#} GB";
        var megabytes = bytes / bytesPerMegabyte;
        if (megabytes < 1) return "<1 MB";
        return $"{Math.Round(megabytes):0} MB";
    }

    private static Color UsageColor(double usage) => usage switch
    {
        >= 90 => UiPalette.Rose400,
        >= 70 => UiPalette.Amber400,
        _ => UiPalette.Emerald400,
    };

    private static GraphicsPath RoundedRectangle(RectangleF bounds, float radius) => UiPaint.RoundedPath(bounds, radius);

    private void DrawString(
        Graphics graphics,
        string text,
        Font font,
        Brush brush,
        RectangleF bounds,
        StringAlignment alignment) =>
        UiPaint.Text(graphics, text, font, brush, bounds, alignment);

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _entranceTimer.Stop();
            _entranceTimer.Dispose();
            _exitTimer.Stop();
            _exitTimer.Dispose();
            _titleFont.Dispose();
            _subtitleFont.Dispose();
            _metricLabelFont.Dispose();
            _detailFont.Dispose();
            _metricValueFont.Dispose();
            _liveValueFont.Dispose();
            _tableValueFont.Dispose();
            _totalValueFont.Dispose();
            _textFormats.Dispose();
        }
        base.Dispose(disposing);
    }
}
