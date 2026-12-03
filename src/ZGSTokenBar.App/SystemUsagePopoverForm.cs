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
    private const int LiveRateBodyHeight = 258;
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
    private readonly Font _liveValueFont = new("Segoe UI", 23f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _tableValueFont = new("Segoe UI", 10f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _totalValueFont = new("Segoe UI", 15f, FontStyle.Bold, GraphicsUnit.Pixel);
    // Palette B: Graphite Platinum (Linear / Vercel) calibrated surfaces & jewel-tone accents.
    private static readonly Color GraphitePopoverSurface = Color.FromArgb(11, 12, 15);
    private static readonly Color GraphitePopoverBorder = Color.FromArgb(26, 255, 255, 255);
    private static readonly Color GraphiteTopSpecular = Color.FromArgb(32, 255, 255, 255);
    private static readonly Color GraphiteCardSurface = Color.FromArgb(19, 21, 27);
    private static readonly Color GraphiteCardBorder = Color.FromArgb(19, 255, 255, 255);
    private static readonly Color GraphiteTileSurface = Color.FromArgb(14, 16, 21);
    private static readonly Color GraphiteTileBorder = Color.FromArgb(16, 255, 255, 255);
    private static readonly Color GraphiteTraySurface = Color.FromArgb(12, 14, 19);
    private static readonly Color GraphiteActivePillSurface = Color.FromArgb(30, 33, 43);
    private static readonly Color GraphiteActivePillBorder = Color.FromArgb(44, 255, 255, 255);
    private static readonly Color GraphiteDivider = Color.FromArgb(18, 255, 255, 255);
    private static readonly Color GraphiteRail = Color.FromArgb(19, 255, 255, 255);
    private static readonly Color GraphiteHeroText = Color.FromArgb(247, 248, 250);
    private static readonly Color GraphitePrimaryText = Color.FromArgb(230, 233, 239);
    private static readonly Color GraphiteSecondaryText = Color.FromArgb(140, 147, 163);
    private static readonly Color GraphiteMutedText = Color.FromArgb(98, 105, 120);
    private static readonly Color TopSpeedAccent = Color.FromArgb(124, 232, 192);
    private static readonly Color RecordedAccent = Color.FromArgb(91, 212, 170);
    private static readonly Color EstimateAccent = Color.FromArgb(232, 185, 92);
    private static readonly Color ReceiveAccent = Color.FromArgb(103, 184, 247);
    private static readonly Color SendAccent = Color.FromArgb(167, 150, 248);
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
    private CodexConversationTurn[] _displayedSessions = [];
    private ConversationModelSummary _modelSummary = ConversationModelSummary.Empty;
    private int _activeSessionCount;
    private bool _sessionsVisible;
    private bool _sessionsRecent;
    private bool _hasModelFilter;
    private string? _selectedModelFilter;
    private int _sessionScrollIndex;
    private int _sessionWheelRemainder;
    private int _sessionVisibleCapacity = MaximumSessionRows;
    private int _sessionVisibleCount;
    private int _sessionMaxScroll;
    private RectangleF _sessionsPanelBounds;
    private RectangleF _modelSummaryBadgeBounds;
    private RectangleF _modelSummaryStripBounds;
    private readonly List<(RectangleF Bounds, string? ModelKey, ConversationModelBucket? Bucket, bool IsOverflow)> _modelChipTargets = [];
    private bool _hoverModelSummary;
    private bool _hoverModelIsSingle;
    private string? _hoverModelKey;
    private RectangleF _hoverModelSummaryTargetBounds;
    private Color _hoverModelSummaryAccent = RecordedAccent;
    private RectangleF _lastModelSummaryTooltipBounds;
    private RectangleF _scrollbarTrackBounds;
    private RectangleF _scrollbarThumbBounds;
    private RectangleF _scrollbarHitBounds;
    private bool _scrollbarHover;
    private bool _scrollbarDragging;
    private float _scrollbarDragOffsetY;
    private TokenActivityGrain? _grainOverride;
    private RectangleF _grainToggleBounds;
    private RectangleF _heatmapBounds;
    private PointF? _hoverLogicalPoint;
    private string? _hoverHeatmapLabel;
    private RectangleF _hoverHeatmapTargetBounds;
    private TokenBreakdownPeriod _breakdownPeriod = TokenBreakdownPeriod.Week;
    private RectangleF _breakdownPeriodBounds;
    private RectangleF _breakdownBarBounds;
    private RectangleF _backToAllBounds;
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
    private string[] _providerOrder = [];
    private string? _dragCandidateProviderId;
    private float _dragOriginX;
    private bool _dragActive;
    private string[]? _dragOriginalOrder;
    private const float ScopePillDragThreshold = 4f;
    private RectangleF _baselineStripBounds;
    private RectangleF _breakdownSummaryBounds;
    private string? _breakdownSummaryTotalForAcceptance;
    private double? _breakdownSummaryCacheHitForAcceptance;
    private RectangleF _lastHoverTooltipBounds;
    private int _allScopeBarSegmentCount;
    internal event EventHandler<string[]>? ProviderOrderChanged;
    private const int MaximumSessionRows = 10;
    private const int MaximumRecentSessionRows = 30;
    private const int WheelDeltaPerSessionRow = 40;
    private const int SessionRowHeight = 37;
    private const int SessionHeaderHeight = 30;
    private const int SessionHeaderWithModelStripHeight = 51;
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
            _hasModelFilter = false;
            _selectedModelFilter = null;
            _sessionScrollIndex = 0;
            _sessionWheelRemainder = 0;
        }
        if (!content.LiveRates)
        {
            _selectedProviderId = null;
            _scopePillTargets.Clear();
            _baselineStripBounds = RectangleF.Empty;
            _breakdownSummaryBounds = RectangleF.Empty;
            _breakdownSummaryTotalForAcceptance = null;
            _breakdownSummaryCacheHitForAcceptance = null;
            _lastHoverTooltipBounds = RectangleF.Empty;
            _allScopeBarSegmentCount = 0;
            _grainToggleBounds = RectangleF.Empty;
            _heatmapBounds = RectangleF.Empty;
            _hoverHeatmapLabel = null;
            _hoverHeatmapTargetBounds = RectangleF.Empty;
            _breakdownPeriodBounds = RectangleF.Empty;
            _breakdownBarBounds = RectangleF.Empty;
            _backToAllBounds = RectangleF.Empty;
            _breakdownHitTargets.Clear();
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
            _rateBarBounds = RectangleF.Empty;
            _rateBreakdownHitTargets.Clear();
            _hoverRateBreakdownLabel = null;
            _hoverRateBreakdownTargetBounds = RectangleF.Empty;
            ResetSessionInteractionState();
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
        RebuildSessions();
        BackColor = content.LiveRates ? GraphitePopoverSurface : UiTokens.CardSurface;
        _capturedAt = _text.SystemUsageCapturedAt(snapshot.CapturedAt);
        if (_breakdownBarBounds.Width > 0) RebuildBreakdownHitTargets();
        if (content.LiveRates && _rateBarBounds.Width > 0)
        {
            RebuildRateBreakdownBarHitTargets();
            if (_hoverLogicalPoint is { } hoverPt && _hoverRateBreakdownLabel is not null)
                UpdateHoverAtLogicalPoint(hoverPt);
        }
        Invalidate();
    }

    private void ResetSessionInteractionState()
    {
        _hasModelFilter = false;
        _selectedModelFilter = null;
        _sessionScrollIndex = 0;
        _sessionWheelRemainder = 0;
        _sessionMaxScroll = 0;
        _sessionVisibleCount = 0;
        _sessionsPanelBounds = RectangleF.Empty;
        _modelSummaryBadgeBounds = RectangleF.Empty;
        _modelSummaryStripBounds = RectangleF.Empty;
        _modelChipTargets.Clear();
        ClearModelHover();
        _lastModelSummaryTooltipBounds = RectangleF.Empty;
        _scrollbarTrackBounds = RectangleF.Empty;
        _scrollbarThumbBounds = RectangleF.Empty;
        _scrollbarHitBounds = RectangleF.Empty;
        _scrollbarHover = false;
        CancelScrollbarDrag();
    }

    private void RebuildSessions()
    {
        var all = _content?.Conversations ?? [];
        var scoped = _selectedProviderId is { } selectedId
            ? all.Where(turn => string.Equals(ObservedOutputRate.NormalizeProviderId(turn.ProviderId), selectedId, StringComparison.Ordinal)).ToArray()
            : all;
        var active = scoped.Where(CodexConversationDisplay.IsActive).ToArray();
        var rows = CodexConversationDisplay.ScrollableActivityRows(scoped, MaximumSessionRows, MaximumRecentSessionRows);
        _activeSessionCount = active.Length;
        _sessionsRecent = active.Length == 0;
        _sessions = _sessionsVisible ? rows.ToArray() : [];
        var summarySource = !_sessionsVisible
            ? Array.Empty<CodexConversationTurn>()
            : active.Length > 0
                ? active
                : _sessions;
        _modelSummary = CodexConversationDisplay.SummarizeModels(summarySource);
        if (_hasModelFilter && !_modelSummary.Models.Any(bucket => MatchesModelKey(bucket.Model, _selectedModelFilter)))
        {
            _hasModelFilter = false;
            _selectedModelFilter = null;
            _sessionScrollIndex = 0;
            _sessionWheelRemainder = 0;
        }
        RebuildDisplayedSessions();
    }

    private void RebuildDisplayedSessions()
    {
        if (!_sessionsVisible || _sessions.Length == 0)
        {
            _displayedSessions = [];
            _sessionScrollIndex = 0;
            _sessionWheelRemainder = 0;
            _sessionMaxScroll = 0;
            _sessionVisibleCount = 0;
            return;
        }

        if (_hasModelFilter)
        {
            var source = _activeSessionCount > 0
                ? _sessions.Where(CodexConversationDisplay.IsActive)
                : _sessions;
            _displayedSessions = source
                .Where(turn => CodexConversationDisplay.MatchesModel(turn, _selectedModelFilter))
                .ToArray();
        }
        else
        {
            _displayedSessions = _sessions;
        }

        ClampSessionScroll();
    }

    private int ComputeSessionVisibleCapacity()
    {
        if (!_sessionsVisible) return MaximumSessionRows;
        const float sessionTop = 40f;
        const float footerHeight = 20f;
        var sessionHeight = Math.Max(80f, _logicalBodyHeight - sessionTop - 10f);
        var headerHeight = _modelSummary.Models.Count > 0 ? SessionHeaderWithModelStripHeight : SessionHeaderHeight;
        var listHeight = Math.Max(SessionRowHeight, sessionHeight - headerHeight - footerHeight - 4f);
        return Math.Max(1, (int)Math.Floor(listHeight / SessionRowHeight));
    }

    private void ClampSessionScroll()
    {
        _sessionVisibleCapacity = ComputeSessionVisibleCapacity();
        _sessionMaxScroll = Math.Max(0, _displayedSessions.Length - _sessionVisibleCapacity);
        _sessionScrollIndex = Math.Clamp(_sessionScrollIndex, 0, _sessionMaxScroll);
        _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
    }

    private static bool MatchesModelKey(string? left, string? right) =>
        left is null && right is null
        || (left is not null && right is not null && string.Equals(left, right, StringComparison.OrdinalIgnoreCase));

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
        if (_providerOrder.Length == 0 || list.Count <= 1) return list;
        var rank = new Dictionary<string, int>(StringComparer.Ordinal);
        for (var i = 0; i < _providerOrder.Length; i++)
            rank.TryAdd(_providerOrder[i], i);
        return list
            .Select((item, idx) => (item, order: rank.TryGetValue(item.ProviderId, out var r) ? r : int.MaxValue, idx))
            .OrderBy(entry => entry.order)
            .ThenBy(entry => entry.idx)
            .Select(entry => entry.item)
            .ToList();
    }

    internal void SetProviderOrder(IEnumerable<string>? order)
    {
        var normalized = AppSettings.CopyUsageProviderOrder(order);
        if (_providerOrder.SequenceEqual(normalized, StringComparer.Ordinal)) return;
        _providerOrder = normalized;
        if (_content?.LiveRates == true) Invalidate();
    }

    internal bool IsDraggingScopePill => _dragActive;

    internal bool IsDraggingInteraction => _dragActive || _scrollbarDragging;

    internal IReadOnlyList<string> CurrentProviderOrderForAcceptance =>
        AvailableScopeProviders().Select(p => p.ProviderId).ToArray();

    internal void CancelActiveDrag()
    {
        CancelScopePillDrag();
        CancelScrollbarDrag();
    }

    internal void CancelScopePillDrag()
    {
        if (_dragCandidateProviderId is null && !_dragActive) return;
        if (_dragOriginalOrder is not null)
            _providerOrder = _dragOriginalOrder;
        _dragCandidateProviderId = null;
        _dragActive = false;
        _dragOriginalOrder = null;
        if (Capture) Capture = false;
        if (Cursor == Cursors.SizeWE) Cursor = Cursors.Default;
        Invalidate();
    }

    internal void CancelScrollbarDrag()
    {
        if (!_scrollbarDragging) return;
        _scrollbarDragging = false;
        if (Capture) Capture = false;
        Invalidate();
    }

    private void MoveProviderInOrder(string providerId, int targetProviderIndex)
    {
        var visible = AvailableScopeProviders().Select(p => p.ProviderId).ToList();
        var currentIndex = visible.FindIndex(id => string.Equals(id, providerId, StringComparison.Ordinal));
        if (currentIndex < 0 || visible.Count <= 1) return;
        var clamped = Math.Clamp(targetProviderIndex, 0, visible.Count - 1);
        if (clamped == currentIndex) return;
        visible.RemoveAt(currentIndex);
        visible.Insert(clamped, providerId);
        // Preserve saved order for any providers temporarily not in the active set.
        foreach (var saved in _providerOrder)
        {
            if (!visible.Contains(saved, StringComparer.Ordinal))
                visible.Add(saved);
        }
        var next = AppSettings.CopyUsageProviderOrder(visible);
        if (_providerOrder.SequenceEqual(next, StringComparer.Ordinal)) return;
        _providerOrder = next;
        Invalidate();
    }

    private int ComputeDragTargetProviderIndex(string dragId, float logicalX)
    {
        var providerPills = _scopePillTargets.Where(t => t.ProviderId is not null).ToList();
        if (providerPills.Count <= 1) return 0;
        var currentIdx = providerPills.FindIndex(p => string.Equals(p.ProviderId, dragId, StringComparison.Ordinal));
        if (currentIdx >= 0
            && logicalX >= providerPills[currentIdx].Bounds.Left
            && logicalX <= providerPills[currentIdx].Bounds.Right)
        {
            return currentIdx;
        }
        var target = 0;
        for (var i = 0; i < providerPills.Count; i++)
        {
            if (i == currentIdx) continue;
            var pill = providerPills[i];
            if (logicalX > pill.Bounds.X + pill.Bounds.Width / 2f)
                target++;
        }
        return Math.Clamp(target, 0, providerPills.Count - 1);
    }

    internal bool SimulateScopePillDragForAcceptance(PointF down, PointF move, PointF up)
    {
        if (!BeginScopePillInteraction(down)) return false;
        if (_dragCandidateProviderId is null) return true;
        UpdateScopePillDrag(move, leftButtonDown: true);
        CompleteScopePillInteraction(up);
        return true;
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
        if (_selectedProviderId is { } id)
        {
            return _content?.Aggregated?.ByProvider.TryGetValue(id, out var provider) == true
                ? provider.Activity
                : null;
        }
        return _content?.Activity;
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

    internal int SessionRowCountForAcceptance => _displayedSessions.Length;

    internal int VisibleSessionRowCountForAcceptance => _sessionVisibleCount;

    internal int SessionScrollIndexForAcceptance => _sessionScrollIndex;

    internal int MaxSessionScrollIndexForAcceptance => _sessionMaxScroll;

    internal RectangleF SessionsPanelBoundsForAcceptance => _sessionsPanelBounds;

    internal RectangleF ScrollbarThumbBoundsForAcceptance => _scrollbarThumbBounds;

    internal ConversationModelSummary ModelSummaryForAcceptance => _modelSummary;

    internal RectangleF ModelSummaryBadgeBoundsForAcceptance => _modelSummaryBadgeBounds;

    internal IReadOnlyList<(RectangleF Bounds, string? ModelKey, bool IsOverflow)> ModelChipBoundsForAcceptance =>
        _modelChipTargets.Select(t => (t.Bounds, t.ModelKey, t.IsOverflow)).ToArray();

    internal bool HoverModelSummaryVisibleForAcceptance => _hoverModelSummary;

    internal bool HoverModelOverviewVisibleForAcceptance => _hoverModelSummary && !_hoverModelIsSingle;

    internal string? HoverModelDetailKeyForAcceptance =>
        _hoverModelSummary && _hoverModelIsSingle ? (_hoverModelKey ?? string.Empty) : null;

    internal RectangleF LastModelSummaryTooltipBoundsForAcceptance => _lastModelSummaryTooltipBounds;

    internal string? SelectedModelFilterForAcceptance => _hasModelFilter ? _selectedModelFilter ?? string.Empty : null;

    internal IReadOnlyList<string> VisibleSessionIdsForAcceptance =>
        _displayedSessions.Skip(_sessionScrollIndex).Take(_sessionVisibleCount).Select(t => t.SessionId).ToArray();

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

    internal RectangleF BaselineStripBoundsForAcceptance => _baselineStripBounds;

    internal RectangleF BreakdownSummaryBoundsForAcceptance => _breakdownSummaryBounds;

    internal string? BreakdownSummaryTotalForAcceptance => _breakdownSummaryTotalForAcceptance;

    internal double? BreakdownSummaryCacheHitForAcceptance => _breakdownSummaryCacheHitForAcceptance;

    internal RectangleF LastHoverTooltipBoundsForAcceptance => _lastHoverTooltipBounds;

    internal int AllScopeBarSegmentCountForAcceptance => _allScopeBarSegmentCount;

    internal RectangleF ActivityGrainToggleBoundsForAcceptance => _grainToggleBounds;

    internal RectangleF BackToAllBoundsForAcceptance => _backToAllBounds;

    internal bool SingleAgentCacheDetailVisibleForAcceptance => HasProviderBreakdown && _selectedProviderId is not null;

    internal RectangleF BreakdownBarBoundsForAcceptance => _breakdownBarBounds;

    internal IReadOnlyList<(RectangleF Bounds, string ProviderId)> BreakdownRowBoundsForAcceptance =>
        _breakdownHitTargets.Select(t => (t.Bounds, t.ProviderId)).ToArray();

    private const int TokenSectionHeight = 134;

    private bool HasProviderBreakdown => _content?.LiveRates == true && _content.ProviderBreakdown is { HasAnyTokens: true };

    // Fixed height across All and every single-agent scope (and all 4 periods) so switching never resizes/jumps the popover.
    private int BreakdownSectionHeight => HasProviderBreakdown ? 105 : 0;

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
        if (!wasVisible) ResetSessionInteractionState();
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
        BackColor = content.LiveRates ? GraphitePopoverSurface : UiTokens.CardSurface;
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

    private void ClearModelHover()
    {
        _hoverModelSummary = false;
        _hoverModelIsSingle = false;
        _hoverModelKey = null;
        _hoverModelSummaryTargetBounds = RectangleF.Empty;
    }

    public void HidePopover()
    {
        CancelScrollbarDrag();
        ClearModelHover();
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
        var liveRates = _content?.LiveRates == true;
        UiPaint.TailedSurface(
            graphics,
            body,
            TailPoints(body),
            liveRates ? GraphitePopoverSurface : UiTokens.CardSurface,
            liveRates ? GraphitePopoverBorder : UiTokens.Hairline,
            UiTokens.RadiusPanel);
        if (liveRates)
        {
            using var topSheen = new Pen(GraphiteTopSpecular, 1f);
            graphics.DrawLine(topSheen, body.X + UiTokens.RadiusPanel, body.Y + 0.6f, body.Right - UiTokens.RadiusPanel, body.Y + 0.6f);
        }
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
        SyncDynamicPopoverSize();
        RebuildBreakdownHitTargets();
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
        return true;
    }

    internal bool SelectProviderScopeAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true) return false;
        if (_selectedProviderId is not null && _backToAllBounds.Width > 0 && _backToAllBounds.Contains(logicalPoint))
        {
            ApplyProviderScope(null, logicalPoint);
            return true;
        }
        foreach (var pill in _scopePillTargets)
        {
            if (!pill.Bounds.Contains(logicalPoint)) continue;
            var next = pill.ProviderId is not null && string.Equals(_selectedProviderId, pill.ProviderId, StringComparison.Ordinal)
                ? null
                : pill.ProviderId;
            ApplyProviderScope(next, logicalPoint);
            return true;
        }
        return false;
    }

    private bool BeginScopePillInteraction(PointF logicalPoint)
    {
        if (_content?.LiveRates != true) return false;
        if (_selectedProviderId is not null && _backToAllBounds.Width > 0 && _backToAllBounds.Contains(logicalPoint))
        {
            ApplyProviderScope(null, logicalPoint);
            return true;
        }
        foreach (var pill in _scopePillTargets)
        {
            if (!pill.Bounds.Contains(logicalPoint)) continue;
            // "All" stays permanently pinned first; clicking it selects immediately without drag.
            if (pill.ProviderId is null || _scopePillTargets.Count < 3)
            {
                SelectProviderScopeAtLogicalPoint(logicalPoint);
                return true;
            }
            _dragCandidateProviderId = pill.ProviderId;
            _dragOriginX = logicalPoint.X;
            _dragActive = false;
            _dragOriginalOrder = [.. _providerOrder];
            return true;
        }
        return false;
    }

    private bool UpdateScopePillDrag(PointF logicalPoint, bool leftButtonDown)
    {
        if (_dragCandidateProviderId is not { } dragId) return false;
        if (!leftButtonDown)
        {
            CompleteScopePillInteraction(logicalPoint);
            return true;
        }
        if (!_dragActive && Math.Abs(logicalPoint.X - _dragOriginX) >= ScopePillDragThreshold)
        {
            _dragActive = true;
            if (IsHandleCreated) Capture = true;
            if (Cursor != Cursors.SizeWE) Cursor = Cursors.SizeWE;
            _hoverHeatmapLabel = null;
            _hoverBreakdownLabel = null;
            _hoverRateBreakdownLabel = null;
            ClearModelHover();
        }
        if (_dragActive)
        {
            _hoverLogicalPoint = logicalPoint;
            var targetIdx = ComputeDragTargetProviderIndex(dragId, logicalPoint.X);
            MoveProviderInOrder(dragId, targetIdx);
            Invalidate();
        }
        return true;
    }

    private void CompleteScopePillInteraction(PointF logicalPoint)
    {
        if (_dragCandidateProviderId is null) return;
        var wasDragging = _dragActive;
        var original = _dragOriginalOrder;
        _dragCandidateProviderId = null;
        _dragActive = false;
        _dragOriginalOrder = null;
        if (Capture) Capture = false;
        if (wasDragging)
        {
            if (original is null || !original.SequenceEqual(_providerOrder, StringComparer.Ordinal))
                ProviderOrderChanged?.Invoke(this, [.. _providerOrder]);
            UpdateHoverAtLogicalPoint(logicalPoint);
            Invalidate();
            return;
        }
        SelectProviderScopeAtLogicalPoint(logicalPoint);
    }

    private void ApplyProviderScope(string? nextProviderId, PointF? pointer)
    {
        if (string.Equals(_selectedProviderId, nextProviderId, StringComparison.Ordinal)) return;
        _selectedProviderId = nextProviderId;
        _hasModelFilter = false;
        _selectedModelFilter = null;
        _sessionScrollIndex = 0;
        _sessionWheelRemainder = 0;
        ClearModelHover();
        SyncDynamicPopoverSize();
        RebuildSessions();
        RebuildBreakdownHitTargets();
        RebuildRateBreakdownBarHitTargets();
        UpdateHoverAtLogicalPoint(pointer);
        Invalidate();
    }

    internal bool SelectModelFilterAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _modelChipTargets.Count == 0) return false;
        foreach (var chip in _modelChipTargets)
        {
            if (!chip.Bounds.Contains(logicalPoint)) continue;
            if (chip.IsOverflow)
            {
                if (!_hasModelFilter) return false;
                _hasModelFilter = false;
                _selectedModelFilter = null;
            }
            else if (_hasModelFilter && MatchesModelKey(_selectedModelFilter, chip.ModelKey))
            {
                _hasModelFilter = false;
                _selectedModelFilter = null;
            }
            else
            {
                _hasModelFilter = true;
                _selectedModelFilter = chip.ModelKey;
            }
            _sessionScrollIndex = 0;
            _sessionWheelRemainder = 0;
            RebuildDisplayedSessions();
            UpdateHoverAtLogicalPoint(logicalPoint);
            Invalidate();
            return true;
        }
        return false;
    }

    internal bool ScrollSessionsByWheelDelta(int wheelDelta, PointF? logicalPoint = null)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _sessionMaxScroll <= 0 || wheelDelta == 0)
            return false;
        if (logicalPoint is { } pt && _sessionsPanelBounds.Width > 0 && !_sessionsPanelBounds.Contains(pt))
            return false;

        if ((_sessionWheelRemainder > 0 && wheelDelta < 0) || (_sessionWheelRemainder < 0 && wheelDelta > 0))
            _sessionWheelRemainder = 0;

        _sessionWheelRemainder += wheelDelta;
        var stepRows = _sessionWheelRemainder / WheelDeltaPerSessionRow;
        if (stepRows == 0) return true;
        _sessionWheelRemainder -= stepRows * WheelDeltaPerSessionRow;

        var next = Math.Clamp(_sessionScrollIndex - stepRows, 0, _sessionMaxScroll);
        if (next == _sessionScrollIndex)
        {
            _sessionWheelRemainder = 0;
            return false;
        }

        _sessionScrollIndex = next;
        _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
        ClearModelHover();
        Invalidate();
        return true;
    }

    internal bool SetSessionScrollIndexForAcceptance(int index)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _sessionMaxScroll <= 0) return false;
        var next = Math.Clamp(index, 0, _sessionMaxScroll);
        if (next == _sessionScrollIndex) return false;
        _sessionScrollIndex = next;
        _sessionWheelRemainder = 0;
        _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
        Invalidate();
        return true;
    }

    private bool BeginScrollbarInteraction(PointF logicalPoint)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _sessionMaxScroll <= 0
            || _scrollbarHitBounds.Width <= 0 || !_scrollbarHitBounds.Contains(logicalPoint))
        {
            return false;
        }

        if (logicalPoint.Y >= _scrollbarThumbBounds.Top - 2f && logicalPoint.Y <= _scrollbarThumbBounds.Bottom + 2f)
        {
            _scrollbarDragging = true;
            _scrollbarDragOffsetY = logicalPoint.Y - _scrollbarThumbBounds.Top;
            if (IsHandleCreated) Capture = true;
            _hoverHeatmapLabel = null;
            _hoverBreakdownLabel = null;
            _hoverRateBreakdownLabel = null;
            ClearModelHover();
            Invalidate();
            return true;
        }

        var pageStep = Math.Max(1, _sessionVisibleCapacity - 1);
        var next = logicalPoint.Y < _scrollbarThumbBounds.Top
            ? Math.Max(0, _sessionScrollIndex - pageStep)
            : Math.Min(_sessionMaxScroll, _sessionScrollIndex + pageStep);
        if (next != _sessionScrollIndex)
        {
            _sessionScrollIndex = next;
            _sessionWheelRemainder = 0;
            _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
            Invalidate();
        }
        return true;
    }

    private bool UpdateScrollbarDrag(PointF logicalPoint, bool leftButtonDown)
    {
        if (!_scrollbarDragging) return false;
        if (!leftButtonDown)
        {
            CompleteScrollbarInteraction(logicalPoint);
            return true;
        }

        var travel = Math.Max(1f, _scrollbarTrackBounds.Height - _scrollbarThumbBounds.Height);
        var fraction = Math.Clamp((logicalPoint.Y - _scrollbarDragOffsetY - _scrollbarTrackBounds.Top) / travel, 0f, 1f);
        var next = Math.Clamp((int)Math.Round(fraction * _sessionMaxScroll), 0, _sessionMaxScroll);
        if (next != _sessionScrollIndex)
        {
            _sessionScrollIndex = next;
            _sessionWheelRemainder = 0;
            _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
            Invalidate();
        }
        return true;
    }

    private void CompleteScrollbarInteraction(PointF logicalPoint)
    {
        if (!_scrollbarDragging) return;
        _scrollbarDragging = false;
        if (Capture) Capture = false;
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
    }

    internal bool SimulateScrollbarDragForAcceptance(PointF down, PointF move, PointF up)
    {
        if (!BeginScrollbarInteraction(down)) return false;
        if (!_scrollbarDragging) return true;
        UpdateScrollbarDrag(move, leftButtonDown: true);
        CompleteScrollbarInteraction(up);
        return true;
    }

    private void SyncDynamicPopoverSize()
    {
        if (_content?.LiveRates != true) return;
        var nextHeight = LiveRateBodyHeight + EffectiveTokenSectionHeight;
        if (nextHeight == _logicalBodyHeight) return;
        _logicalBodyHeight = nextHeight;
        ClampSessionScroll();
        if (!IsHandleCreated) return;
        var nextWindowHeight = Scale(_logicalBodyHeight + LogicalTailSize);
        var deltaY = nextWindowHeight - ClientSize.Height;
        var nextSize = new Size(Scale(_logicalBodyWidth), nextWindowHeight);
        ClientSize = nextSize;
        if (_tailSide == PopoverTailSide.Bottom)
        {
            _restingLocation = new Point(_restingLocation.X, _restingLocation.Y - deltaY);
            if (Visible && !_entranceTimer.Enabled && !_exitTimer.Enabled)
            {
                if (!TaskbarPlacement.ShowAt(Handle, _restingLocation, nextSize))
                    Location = _restingLocation;
            }
        }
        else if (Visible && !_entranceTimer.Enabled && !_exitTimer.Enabled)
        {
            if (!TaskbarPlacement.ShowAt(Handle, _restingLocation, nextSize))
                Location = _restingLocation;
        }
        UpdateWindowRegion();
    }

    internal void UpdateHoverAtLogicalPoint(PointF? logicalPoint)
    {
        _hoverLogicalPoint = logicalPoint;
        var nextScrollbarHover = _content?.LiveRates == true
            && _sessionMaxScroll > 0
            && logicalPoint is { } scrollPt
            && _scrollbarHitBounds.Width > 0
            && _scrollbarHitBounds.Contains(scrollPt);
        var overInteractive = logicalPoint is { } pt
            && (_grainToggleBounds.Contains(pt)
                || (HasProviderBreakdown && _breakdownPeriodBounds.Contains(pt))
                || _scopePillTargets.Any(pill => pill.Bounds.Contains(pt))
                || (_selectedProviderId is not null && _backToAllBounds.Width > 0 && _backToAllBounds.Contains(pt))
                || _modelChipTargets.Any(chip => (!chip.IsOverflow || _hasModelFilter) && chip.Bounds.Contains(pt))
                || nextScrollbarHover);
        var cursor = _dragActive ? Cursors.SizeWE : (overInteractive ? Cursors.Hand : Cursors.Default);
        if (Cursor != cursor) Cursor = cursor;

        string? nextLabel = null;
        var nextBounds = RectangleF.Empty;
        string? nextBreakdownLabel = null;
        var nextBreakdownBounds = RectangleF.Empty;
        var nextBreakdownAccent = RecordedAccent;
        string? nextRateBreakdownLabel = null;
        var nextRateBreakdownBounds = RectangleF.Empty;
        var nextRateBreakdownAccent = RecordedAccent;
        var nextModelHover = false;
        var nextModelIsSingle = false;
        string? nextModelKey = null;
        var nextModelBounds = RectangleF.Empty;
        var nextModelAccent = RecordedAccent;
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

            if (nextLabel is null && HasProviderBreakdown)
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

            if (nextLabel is null && nextBreakdownLabel is null)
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

            if (nextLabel is null && nextBreakdownLabel is null && nextRateBreakdownLabel is null
                && _sessionsVisible && _modelSummary.TotalSessions > 0)
            {
                if (_modelSummaryBadgeBounds.Width > 0 && _modelSummaryBadgeBounds.Contains(point))
                {
                    nextModelHover = true;
                    nextModelIsSingle = false;
                    nextModelKey = null;
                    nextModelBounds = _modelSummaryBadgeBounds;
                    nextModelAccent = _selectedProviderId is { } scopeId ? ProviderAccent(scopeId) : RecordedAccent;
                }
                else
                {
                    foreach (var chip in _modelChipTargets)
                    {
                        if (!chip.Bounds.Contains(point)) continue;
                        nextModelHover = true;
                        nextModelIsSingle = !chip.IsOverflow;
                        nextModelKey = chip.IsOverflow ? null : chip.ModelKey;
                        nextModelBounds = chip.Bounds;
                        nextModelAccent = !chip.IsOverflow && chip.ModelKey is { Length: > 0 } model
                            ? ModelIdentityColors.Model(model)
                            : (_selectedProviderId is { } scopeId ? ProviderAccent(scopeId) : RecordedAccent);
                        break;
                    }
                }
            }
        }
        if (!string.Equals(_hoverHeatmapLabel, nextLabel, StringComparison.Ordinal)
            || _hoverHeatmapTargetBounds != nextBounds
            || !string.Equals(_hoverBreakdownLabel, nextBreakdownLabel, StringComparison.Ordinal)
            || _hoverBreakdownTargetBounds != nextBreakdownBounds
            || _hoverBreakdownAccent != nextBreakdownAccent
            || !string.Equals(_hoverRateBreakdownLabel, nextRateBreakdownLabel, StringComparison.Ordinal)
            || _hoverRateBreakdownTargetBounds != nextRateBreakdownBounds
            || _hoverRateBreakdownAccent != nextRateBreakdownAccent
            || _hoverModelSummary != nextModelHover
            || _hoverModelIsSingle != nextModelIsSingle
            || !MatchesModelKey(_hoverModelKey, nextModelKey)
            || _hoverModelSummaryTargetBounds != nextModelBounds
            || _hoverModelSummaryAccent != nextModelAccent
            || _scrollbarHover != nextScrollbarHover)
        {
            _hoverHeatmapLabel = nextLabel;
            _hoverHeatmapTargetBounds = nextBounds;
            _hoverBreakdownLabel = nextBreakdownLabel;
            _hoverBreakdownTargetBounds = nextBreakdownBounds;
            _hoverBreakdownAccent = nextBreakdownAccent;
            _hoverRateBreakdownLabel = nextRateBreakdownLabel;
            _hoverRateBreakdownTargetBounds = nextRateBreakdownBounds;
            _hoverRateBreakdownAccent = nextRateBreakdownAccent;
            _hoverModelSummary = nextModelHover;
            _hoverModelIsSingle = nextModelIsSingle;
            _hoverModelKey = nextModelKey;
            _hoverModelSummaryTargetBounds = nextModelBounds;
            _hoverModelSummaryAccent = nextModelAccent;
            _scrollbarHover = nextScrollbarHover;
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

    protected override void OnMouseWheel(MouseEventArgs e)
    {
        base.OnMouseWheel(e);
        if (e.Delta == 0) return;
        ScrollSessionsByWheelDelta(e.Delta, new PointF(e.X / _scale, e.Y / _scale));
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        if (e.Button != MouseButtons.Left) return;
        var point = new PointF(e.X / _scale, e.Y / _scale);
        if (!SelectActivityGrainAtLogicalPoint(point)
            && !SelectBreakdownPeriodAtLogicalPoint(point)
            && !SelectModelFilterAtLogicalPoint(point)
            && !BeginScrollbarInteraction(point))
        {
            BeginScopePillInteraction(point);
        }
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var point = new PointF(e.X / _scale, e.Y / _scale);
        if (UpdateScrollbarDrag(point, (e.Button & MouseButtons.Left) != 0)) return;
        if (UpdateScopePillDrag(point, (e.Button & MouseButtons.Left) != 0)) return;
        UpdateHoverAtLogicalPoint(point);
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        if (e.Button != MouseButtons.Left) return;
        var point = new PointF(e.X / _scale, e.Y / _scale);
        if (_scrollbarDragging)
        {
            CompleteScrollbarInteraction(point);
            return;
        }
        if (_dragCandidateProviderId is null) return;
        CompleteScopePillInteraction(point);
    }

    protected override void OnMouseCaptureChanged(EventArgs e)
    {
        base.OnMouseCaptureChanged(e);
        if (_dragActive && !Capture) CancelScopePillDrag();
        if (_scrollbarDragging && !Capture) CancelScrollbarDrag();
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (_dragActive || _scrollbarDragging) return;
        UpdateHoverAtLogicalPoint(null);
    }

    private void DrawContent(Graphics graphics, RectangleF body)
    {
        if (_content is not { } content) return;
        using var primary = new SolidBrush(content.LiveRates ? GraphitePrimaryText : UiPalette.Slate100);
        using var muted = new SolidBrush(content.LiveRates ? GraphiteSecondaryText : UiPalette.Slate400);
        using var divider = new Pen(content.LiveRates ? GraphiteDivider : UiPalette.Slate500.WithAlpha(36), 1);

        if (content.LiveRates)
        {
            using var heroBrush = new SolidBrush(GraphiteHeroText);
            using var dimBrush = new SolidBrush(GraphiteMutedText);
            var statusColor = content.Snapshot.CurrentOutputRate is null
                ? GraphiteMutedText
                : (_selectedProviderId is { } scopeId ? ProviderAccent(scopeId) : ProviderAccent(ExternalProviderTokenLedger.CodexProviderId));
            using (var glowBrush = new SolidBrush(Color.FromArgb(60, statusColor)))
                graphics.FillEllipse(glowBrush, body.X + 12.5f, body.Y + 13.5f, 8f, 8f);
            using (var stateBrush = new SolidBrush(statusColor))
                graphics.FillEllipse(stateBrush, body.X + 14f, body.Y + 15f, 5f, 5f);
            var titleW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(Text, _titleFont).Width) + 2f, 64f, 128f);
            DrawString(graphics, Text, _titleFont, heroBrush,
                new RectangleF(body.X + 24, body.Y + 9, titleW, 17), StringAlignment.Near);
            var pinLabel = _text.SystemUsagePopoverSubtitle(content.Pinned);
            var pinTextW = Math.Min(104f, (float)Math.Ceiling(graphics.MeasureString(pinLabel, _subtitleFont).Width) + 2f);
            var pinTextX = body.Right - 14f - pinTextW;
            DrawScopePills(graphics, body, body.X + 24f + titleW + 8f, pinTextX - 18f, heroBrush, muted, dimBrush);
            UiIcons.Pin(graphics, new RectangleF(pinTextX - 12f, body.Y + 13f, 9f, 9f),
                content.Pinned ? GraphitePrimaryText : GraphiteMutedText);
            DrawString(graphics, pinLabel, _subtitleFont, content.Pinned ? primary : dimBrush,
                new RectangleF(pinTextX, body.Y + 11f, pinTextW, 13f), StringAlignment.Far);
            graphics.DrawLine(divider, body.X + 12f, body.Y + 33f, body.Right - 12f, body.Y + 33f);

            DrawLiveRates(graphics, body, content.Snapshot, primary, muted);
            return;
        }
        else
        {
            _scopePillTargets.Clear();
            DrawString(graphics, Text, _titleFont, primary,
                new RectangleF(body.X + 16, body.Y + 12, 120, 18), StringAlignment.Near);
        }
        DrawString(graphics, _text.SystemUsagePopoverSubtitle(content.Pinned), _subtitleFont, muted,
            new RectangleF(body.Right - 96, body.Y + 15, 80, 14), StringAlignment.Far);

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
        using var hero = new SolidBrush(GraphiteHeroText);
        using var dim = new SolidBrush(GraphiteMutedText);
        using var recorded = new SolidBrush(RecordedAccent);
        using var estimated = new SolidBrush(EstimateAccent);
        using var receive = new SolidBrush(ReceiveAccent);
        using var send = new SolidBrush(SendAccent);
        using var cardBorder = new Pen(GraphiteCardBorder, 1f);
        using var innerDivider = new Pen(GraphiteDivider, 1f);
        var dy = 0f;
        RectangleF At(float x, float y, float width, float height) => new(body.X + x, body.Y + y + dy, width, height);
        void TextAt(string value, Font font, Brush brush, float x, float y, float width, float height,
            StringAlignment align = StringAlignment.Near) => DrawString(graphics, value, font, brush, At(x, y, width, height), align);
        const float leftWidth = 300f;
        const float rightX = 300f;
        var rightWidth = Math.Max(120f, body.Width - rightX - 12f);
        void Panel(float y, float height)
        {
            var rect = At(12, y, leftWidth - 24, height);
            using var path = RoundedRectangle(rect, 8.5f);
            using var fill = new SolidBrush(GraphiteCardSurface);
            graphics.FillPath(fill, path);
            graphics.DrawPath(cardBorder, path);
        }

        var scopedStatus = SelectedProviderLiveStatus(live);
        var rateTitle = _selectedProviderId is { } scopedId
            ? (zh ? $"{ProviderDisplayName(scopedId)} 响应均速" : $"{ProviderDisplayName(scopedId)} avg rate")
            : _metrics[0].Label;
        var rateNumber = _selectedProviderId is not null
            ? (scopedStatus is { Measured: > 0 } ? $"{scopedStatus.Measured:0.0}"
                : scopedStatus?.RecordedAt is not null ? "0.0" : "—")
            : (snapshot.CurrentOutputRate is { } totalRate ? $"{totalRate:0.0}" : "—");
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

        // Card 1: Response average rate (compact 98px height, crisp ivory hero + share pill in single-agent view).
        Panel(40, 98);
        TextAt(rateTitle, _metricLabelFont, muted, 22, 47, 148, 13);
        TextAt(zh ? "近1分钟 · 最近响应" : "Latest · 1 min", _subtitleFont, dim, 174, 47, 104, 13, StringAlignment.Far);
        TextAt(rateNumber, _liveValueFont, hero, 22, 58, 160, 26);
        if (rateNumber != "—")
        {
            var numW = (float)Math.Ceiling(graphics.MeasureString(rateNumber, _liveValueFont).Width);
            TextAt("tok/s", _detailFont, muted, Math.Min(166f, 22f + numW - 2f), 68, 42, 14);
        }
        if (_selectedProviderId is { } shareScopeId)
        {
            var totalMeasured = snapshot.CurrentOutputRate ?? 0d;
            var scopedMeasured = scopedStatus?.Measured ?? 0d;
            var scopeAccentColor = ProviderAccent(shareScopeId);
            string shareChipText;
            if (scopedMeasured > 0 && totalMeasured > 0)
            {
                var sharePct = Math.Clamp(scopedMeasured * 100d / totalMeasured, 0d, 100d);
                var pctText = FormatSharePercent(sharePct, live?.ProviderRates.Count ?? 1);
                shareChipText = zh ? $"占全局 {pctText}" : $"{pctText} of all";
            }
            else
            {
                shareChipText = zh ? "当前空闲" : "Idle";
            }
            var chipW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(shareChipText, _subtitleFont).Width) + 12f, 44f, 88f);
            var chipRect = At(278f - chipW, 63f, chipW, 16f);
            using var chipPath = RoundedRectangle(chipRect, 4.5f);
            using var chipFill = new SolidBrush(scopedMeasured > 0
                ? UiTokens.Mix(GraphiteTileSurface, scopeAccentColor, 0.14f)
                : GraphiteTileSurface);
            using var chipBorder = new Pen(scopedMeasured > 0
                ? Color.FromArgb(95, scopeAccentColor)
                : GraphiteTileBorder, 1f);
            using var chipTextBrush = new SolidBrush(scopedMeasured > 0 ? scopeAccentColor : GraphiteMutedText);
            graphics.FillPath(chipFill, chipPath);
            graphics.DrawPath(chipBorder, chipPath);
            DrawString(graphics, shareChipText, _subtitleFont, chipTextBrush, chipRect, StringAlignment.Center);
        }

        _rateBarBounds = At(22, _selectedProviderId is not null ? 94f : 88f, 256, 4.5f);
        using (var railBrush = new SolidBrush(GraphiteRail))
            graphics.FillRoundedRectangle(railBrush, _rateBarBounds, 2.25f);
        DrawRateBreakdown(graphics, body, snapshot, primary, muted);
        graphics.DrawLine(innerDivider, body.X + 22f, body.Y + 112f, body.X + 278f, body.Y + 112f);
        TextAt(zh ? "最近响应" : "Latest", _subtitleFont, dim, 22, 117, 46, 14);
        TextAt(latestValue, _tableValueFont, latestValue == "—" ? dim : primary, 68, 117, 66, 14, StringAlignment.Near);
        TextAt(zh ? "生成中估算" : "Est.", _subtitleFont, dim, 142, 117, 56, 14, StringAlignment.Far);
        TextAt(estValue, _tableValueFont, estValue == "—" ? dim : estimated, 200, 117, 78, 14, StringAlignment.Far);

        // Card 2: Concurrency strip (compact 30px height with crisp center hairline).
        Panel(144, 30);
        using (var genDot = new SolidBrush(ProviderAccent(ExternalProviderTokenLedger.CodexProviderId)))
            graphics.FillEllipse(genDot, body.X + 23f, body.Y + 156.5f, 5f, 5f);
        graphics.FillEllipse(send, body.X + 161f, body.Y + 156.5f, 5f, 5f);
        graphics.DrawLine(innerDivider, body.X + 150f, body.Y + 150f, body.X + 150f, body.Y + 168f);
        TextAt(zh ? "生成中" : "Generating", _detailFont, primary, 33, 152, 74, 14);
        TextAt(genText, _metricValueFont, hero, 110, 152, 30, 14, StringAlignment.Far);
        TextAt(zh ? "工具中" : "Tools", _detailFont, primary, 171, 152, 70, 14);
        TextAt(toolsText, _metricValueFont, hero, 246, 152, 32, 14, StringAlignment.Far);

        // Card 3: Token activity heatmap + compact baseline strip + unified-period breakdown.
        var tokenSectionHeight = EffectiveTokenSectionHeight;
        Panel(180, tokenSectionHeight - 6);
        var activity = EffectiveActivityView();
        var grain = _grainOverride ?? activity?.Grain ?? TokenActivityGrain.Daily;
        var effectiveActivity = activity is null ? null : activity with { Grain = grain };
        var scopeAccent = _selectedProviderId is { } activeScopeId ? ProviderAccent(activeScopeId) : (Color?)null;
        _grainToggleBounds = At(182, 185, 96, 18);
        _heatmapBounds = effectiveActivity is null ? RectangleF.Empty : At(18, 206, 264, 72);
        var activityHeading = zh ? "用量活动" : "Token activity";
        var activityHeadingW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(activityHeading, _metricLabelFont).Width) + 2f, 44f, 96f);
        TextAt(activityHeading, _metricLabelFont, primary, 22, 188, activityHeadingW, 13);
        if (_selectedProviderId is { } badgeId)
        {
            var badgeText = ProviderDisplayName(badgeId);
            var badgeW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(badgeText, _subtitleFont).Width) + 10f, 28f, 58f);
            var badgeX = Math.Min(182f - badgeW - 6f, 22f + activityHeadingW + 5f);
            var badgeRect = At(badgeX, 187, badgeW, 14);
            var accent = ProviderAccent(badgeId);
            using var badgePath = RoundedRectangle(badgeRect, 4.5f);
            using var badgeFill = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, accent, 0.16f));
            using var badgeBorder = new Pen(Color.FromArgb(90, accent), 1f);
            using var badgeTextBrush = new SolidBrush(accent);
            graphics.FillPath(badgeFill, badgePath);
            graphics.DrawPath(badgeBorder, badgePath);
            DrawString(graphics, badgeText, _subtitleFont, badgeTextBrush, badgeRect, StringAlignment.Center);
        }
        UiPaint.Segmented(graphics, _grainToggleBounds,
            zh ? new[] { "每日", "每周" } : new[] { "Daily", "Weekly" },
            grain == TokenActivityGrain.Weekly ? 1 : 0, _subtitleFont, graphite: true);

        string? hoverTip = null;
        var hoverTarget = RectangleF.Empty;
        var hoverAccent = scopeAccent ?? ProviderAccent(string.Empty);
        _baselineStripBounds = RectangleF.Empty;
        _breakdownSummaryBounds = RectangleF.Empty;
        _breakdownSummaryTotalForAcceptance = null;
        _breakdownSummaryCacheHitForAcceptance = null;
        _lastHoverTooltipBounds = RectangleF.Empty;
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

            // Compact historical baseline strip belonging directly to the 12-week heatmap (Day avg / Week avg).
            _baselineStripBounds = At(20, 281, 260, 19);
            using (var stripPath = RoundedRectangle(_baselineStripBounds, 5.5f))
            using (var stripFill = new SolidBrush(GraphiteTileSurface))
            using (var stripBorder = new Pen(GraphiteTileBorder, 1f))
            {
                graphics.FillPath(stripFill, stripPath);
                graphics.DrawPath(stripBorder, stripPath);
            }
            var midX = _baselineStripBounds.X + _baselineStripBounds.Width / 2f;
            graphics.DrawLine(innerDivider, midX, _baselineStripBounds.Y + 4f, midX, _baselineStripBounds.Bottom - 4f);
            var dayAvgBrush = grain == TokenActivityGrain.Daily ? hero : primary;
            var weekAvgBrush = grain == TokenActivityGrain.Weekly ? hero : primary;
            DrawString(graphics, zh ? "日均" : "Day avg", _subtitleFont, dim,
                new RectangleF(_baselineStripBounds.X + 8f, _baselineStripBounds.Y, 46f, _baselineStripBounds.Height), StringAlignment.Near);
            DrawString(graphics, NativeText.FormatTokenCount(effectiveActivity.DayAverage), _tableValueFont, dayAvgBrush,
                new RectangleF(_baselineStripBounds.X + 54f, _baselineStripBounds.Y, 68f, _baselineStripBounds.Height), StringAlignment.Far);
            DrawString(graphics, zh ? "周均" : "Wk avg", _subtitleFont, dim,
                new RectangleF(midX + 8f, _baselineStripBounds.Y, 46f, _baselineStripBounds.Height), StringAlignment.Near);
            DrawString(graphics, NativeText.FormatTokenCount(effectiveActivity.WeekAverage), _tableValueFont, weekAvgBrush,
                new RectangleF(midX + 54f, _baselineStripBounds.Y, 68f, _baselineStripBounds.Height), StringAlignment.Far);
        }
        else
        {
            _hoverHeatmapLabel = null;
            _hoverHeatmapTargetBounds = RectangleF.Empty;
            TextAt(zh ? "暂无按日用量" : "No daily totals yet", _detailFont, dim, 24, 240, 252, 14);
        }

        if (HasProviderBreakdown && _content?.ProviderBreakdown is { } breakdown)
        {
            _breakdownPeriodBounds = At(114, 313, 166, 18);
            _breakdownSummaryBounds = At(20, 335, 260, 19);
            _breakdownBarBounds = At(20, 358, 260, 5);
            graphics.DrawLine(innerDivider, body.X + 20, body.Y + 307, body.X + 280, body.Y + 307);
            var subTitle = _selectedProviderId is { } subScopeId
                ? (zh ? $"{ProviderDisplayName(subScopeId)} 汇总" : $"{ProviderDisplayName(subScopeId)} summary")
                : (zh ? "用量汇总" : "Summary");
            TextAt(subTitle, _metricLabelFont, primary, 20, 315, 92, 14);
            UiPaint.Segmented(graphics, _breakdownPeriodBounds,
                zh ? new[] { "本日", "本周", "30天", "总量" } : new[] { "Day", "Wk", "30d", "All" },
                (int)_breakdownPeriod, _subtitleFont, graphite: true);

            DrawBreakdownSummaryRow(graphics, breakdown, hero, primary, muted, dim);
            DrawPeriodCacheDetail(graphics, breakdown, _selectedProviderId, hero, primary, muted, dim);
        }
        else
        {
            _allScopeBarSegmentCount = 0;
            _breakdownPeriodBounds = RectangleF.Empty;
            _breakdownSummaryBounds = RectangleF.Empty;
            _breakdownBarBounds = RectangleF.Empty;
            _backToAllBounds = RectangleF.Empty;
            _breakdownHitTargets.Clear();
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
        }
        dy = tokenSectionHeight;

        // Card 4: System network (explicit global tag when scoped to a single agent).
        Panel(180, 68);
        var history = snapshot.NetworkHistory;
        var netTitle = _selectedProviderId is not null
            ? (zh ? "本机网络 · 全局" : "System network · All")
            : (zh ? "本机网络" : "System network");
        TextAt(netTitle, _metricLabelFont, primary, 22, 186, 140, 13);
        TextAt(zh ? $"{snapshot.NetworkInterfaces} 个接口" : $"{snapshot.NetworkInterfaces} NIC",
            _subtitleFont, dim, 168, 186, 110, 13, StringAlignment.Far);
        UiIcons.ArrowDown(graphics, At(22, 205, 9, 11), ReceiveAccent);
        TextAt(_metrics[3].Value, _metricValueFont, receive, 35, 203, 102, 15);
        UiIcons.ArrowUp(graphics, At(158, 205, 9, 11), SendAccent);
        TextAt(_metrics[4].Value, _metricValueFont, send, 171, 203, 107, 15);
        graphics.DrawLine(innerDivider, body.X + 22f, body.Y + 222f + dy, body.X + 278f, body.Y + 222f + dy);
        if (history is null)
        {
            TextAt(snapshot.NetworkHistorySaveFailed
                    ? (zh ? "流量记录待保存" : "Traffic checkpoint pending")
                    : (zh ? "等待流量计数" : "Waiting for traffic"),
                _subtitleFont, dim, 22, 227, 256, 13);
        }
        else
        {
            UiIcons.Traffic(graphics, At(22, 228, 10, 10), GraphiteMutedText);
            TextAt(NetworkUsageSampler.Total(history.TotalBytes), _subtitleFont, muted, 34, 227, 52, 13);
            UiIcons.ArrowDown(graphics, At(90, 229, 8, 9), ReceiveAccent);
            TextAt(NetworkUsageSampler.Total(history.ReceivedBytes), _subtitleFont, muted, 100, 227, 52, 13);
            UiIcons.ArrowUp(graphics, At(156, 229, 8, 9), SendAccent);
            TextAt(NetworkUsageSampler.Total(history.SentBytes), _subtitleFont, muted, 166, 227, 52, 13);
            TextAt(TotalsSince(history.Since, snapshot.CapturedAt), _subtitleFont, dim, 212, 227, 66, 13, StringAlignment.Far);
        }

        _lastModelSummaryTooltipBounds = RectangleF.Empty;
        if (_sessionsVisible)
        {
            var sessionTop = 40f;
            var sessionHeight = (LiveRateBodyHeight + tokenSectionHeight) - sessionTop - 10f;
            var sessRect = new RectangleF(body.X + rightX, body.Y + sessionTop, rightWidth, sessionHeight);
            _sessionsPanelBounds = sessRect;
            using (var path = RoundedRectangle(sessRect, 8.5f))
            using (var fill = new SolidBrush(GraphiteCardSurface))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(cardBorder, path);
            }
            DrawSessions(graphics, sessRect, hero, primary, muted, dim);
        }
        else
        {
            _sessionsPanelBounds = RectangleF.Empty;
            _modelSummaryBadgeBounds = RectangleF.Empty;
            _modelSummaryStripBounds = RectangleF.Empty;
            _modelChipTargets.Clear();
            _scrollbarTrackBounds = RectangleF.Empty;
            _scrollbarThumbBounds = RectangleF.Empty;
            _scrollbarHitBounds = RectangleF.Empty;
        }

        if (hoverTip is null && _hoverRateBreakdownLabel is { Length: > 0 } && _hoverRateBreakdownTargetBounds.Width > 0)
        {
            hoverTip = _hoverRateBreakdownLabel;
            hoverTarget = _hoverRateBreakdownTargetBounds;
            hoverAccent = _hoverRateBreakdownAccent;
        }
        if (hoverTip is { Length: > 0 } && hoverTarget.Width > 0)
        {
            DrawHeatmapHoverOverlay(graphics, body, hoverTip, hoverTarget, hoverAccent);
        }
        else if (_hoverModelSummary && _sessionsVisible && _modelSummary.TotalSessions > 0 && _hoverModelSummaryTargetBounds.Width > 0)
        {
            DrawModelSummaryHoverOverlay(graphics, _sessionsPanelBounds, _hoverModelSummaryTargetBounds, _hoverModelSummaryAccent);
        }
    }

    private bool IsProviderActiveToday(string providerId)
    {
        if (_content?.ProviderBreakdown?.For(TokenBreakdownPeriod.Today)
                .Any(s => string.Equals(s.ProviderId, providerId, StringComparison.Ordinal) && s.Tokens > 0) == true)
            return true;
        var live = _content?.Snapshot.CurrentLiveRate;
        if (live?.ProviderRates.Any(r => string.Equals(r.ProviderId, providerId, StringComparison.Ordinal)
                && (r.Measured > 0 || r.Estimated > 0)) == true)
            return true;
        if (live?.ProviderStatuses.TryGetValue(providerId, out var status) == true
            && (status.Measured > 0 || status.Estimated > 0 || status.Generating > 0 || status.Tools > 0))
            return true;
        return false;
    }

    private void DrawScopePills(Graphics graphics, RectangleF body, float minLeft, float maxRight, Brush hero, Brush muted, Brush dim)
    {
        _scopePillTargets.Clear();
        var providers = AvailableScopeProviders();
        if (providers.Count < 2) return;

        var zh = _text.IsChinese;
        var items = new List<(string? Id, string Label, Color Accent, bool ShowDot, bool ActiveToday)>(providers.Count + 1)
        {
            (null, zh ? "全部" : "All", ProviderAccent(string.Empty), false, true),
        };
        foreach (var (id, name) in providers)
            items.Add((id, name, ProviderAccent(id), true, IsProviderActiveToday(id)));

        const float pillH = 16f;
        const float padX = 2f;
        const float gap = 2f;
        var maxTrayW = Math.Max(80f, maxRight - minLeft);
        var widths = new List<(string? Id, string Label, Color Accent, bool ShowDot, bool ActiveToday, float Width)>(items.Count);
        var contentW = 0f;
        foreach (var item in items)
        {
            var textW = (float)Math.Ceiling(graphics.MeasureString(item.Label, _subtitleFont).Width);
            var pillW = item.ShowDot ? (6f + 4.5f + 3.5f + textW + 6f) : (7f + textW + 7f);
            var nextW = contentW + (widths.Count > 0 ? gap : 0f) + pillW;
            if (nextW + padX * 2 > maxTrayW) break;
            widths.Add((item.Id, item.Label, item.Accent, item.ShowDot, item.ActiveToday, pillW));
            contentW = nextW;
        }
        if (widths.Count < 2) return;

        var trayW = contentW + padX * 2f;
        var trayLeft = Math.Max(minLeft, body.X + (body.Width - trayW) / 2f - 8f);
        if (trayLeft + trayW > maxRight) trayLeft = Math.Max(minLeft, maxRight - trayW);
        var trayRect = new RectangleF(trayLeft, body.Y + 8.5f, trayW, pillH + 4f);

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var trayPath = RoundedRectangle(trayRect, trayRect.Height / 2f))
        using (var trayFill = new SolidBrush(GraphiteTraySurface))
        using (var trayBorder = new Pen(GraphiteCardBorder, 1f))
        {
            graphics.FillPath(trayFill, trayPath);
            graphics.DrawPath(trayBorder, trayPath);
        }

        var x = trayRect.X + padX;
        var y = trayRect.Y + 2f;
        foreach (var item in widths)
        {
            var bounds = new RectangleF(x, y, item.Width, pillH);
            var active = string.Equals(_selectedProviderId, item.Id, StringComparison.Ordinal);
            var dragging = _dragActive && item.Id is not null && string.Equals(_dragCandidateProviderId, item.Id, StringComparison.Ordinal);
            var hovered = !_dragActive && _hoverLogicalPoint is { } pt && bounds.Contains(pt);

            if (dragging || active || hovered)
            {
                using var path = RoundedRectangle(bounds, pillH / 2f);
                var fillCol = dragging
                    ? UiTokens.Mix(GraphiteTraySurface, item.Accent, 0.30f)
                    : active
                        ? (item.Id is null ? GraphiteActivePillSurface : UiTokens.Mix(GraphiteTraySurface, item.Accent, 0.17f))
                        : Color.FromArgb(22, 255, 255, 255);
                var borderCol = dragging
                    ? Color.FromArgb(215, item.Accent)
                    : active
                        ? (item.Id is null ? GraphiteActivePillBorder : Color.FromArgb(115, item.Accent))
                        : Color.FromArgb(30, 255, 255, 255);
                using var fill = new SolidBrush(fillCol);
                using var border = new Pen(borderCol, dragging ? 1.35f : 1f);
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }

            var textBrush = dragging || active || hovered ? hero : (item.ActiveToday ? muted : dim);
            if (item.ShowDot)
            {
                var dotAlpha = dragging || active || hovered || item.ActiveToday ? 255 : 120;
                using var dotBrush = new SolidBrush(Color.FromArgb(dotAlpha, item.Accent));
                graphics.FillEllipse(dotBrush, bounds.X + 6f, bounds.Y + (pillH - 4.5f) / 2f, 4.5f, 4.5f);
                DrawString(graphics, item.Label, _subtitleFont, textBrush,
                    new RectangleF(bounds.X + 13.5f, bounds.Y, bounds.Width - 18f, pillH), StringAlignment.Near);
            }
            else
            {
                DrawString(graphics, item.Label, _subtitleFont, textBrush, bounds, StringAlignment.Center);
            }

            _scopePillTargets.Add((bounds, item.Id, item.Label));
            x += item.Width + gap;
        }
        graphics.SmoothingMode = smoothing;
    }

    private void DrawRateBreakdown(
        Graphics graphics,
        RectangleF body,
        SystemUsageSnapshot snapshot,
        Brush primary,
        Brush muted)
    {
        _rateBreakdownHitTargets.Clear();
        var live = snapshot.CurrentLiveRate;
        if (_selectedProviderId is { } scopedId)
        {
            var status = SelectedProviderLiveStatus(live);
            if (status is not { Measured: > 0 }) return;
            var totalMeasured = Math.Max(status.Measured, snapshot.CurrentOutputRate ?? status.Measured);
            var fraction = Math.Clamp(status.Measured / totalMeasured, 0.04d, 1d);
            var fillW = Math.Max(6f, (float)(_rateBarBounds.Width * fraction));
            var fillRect = new RectangleF(_rateBarBounds.X, _rateBarBounds.Y, fillW, _rateBarBounds.Height);
            var accent = ProviderAccent(scopedId);
            var state = graphics.Save();
            var smoothing = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var clipPath = RoundedRectangle(_rateBarBounds, 2.25f))
                graphics.SetClip(clipPath);
            using (var segBrush = new SolidBrush(accent))
                graphics.FillRoundedRectangle(segBrush, fillRect, 2.25f);
            graphics.SmoothingMode = smoothing;
            graphics.Restore(state);

            var sharePct = Math.Clamp(status.Measured * 100d / totalMeasured, 0d, 100d);
            var share = new ProviderOutputRateShare(scopedId, status.DisplayName, status.Measured, status.Estimated, sharePct);
            var hitRect = new RectangleF(fillRect.X, fillRect.Y - 3f, fillRect.Width, fillRect.Height + 6f);
            _rateBreakdownHitTargets.Add((hitRect, FormatRateBreakdownTooltip(share, live?.ProviderRates.Count ?? 1), accent));
            return;
        }

        if (snapshot.CurrentOutputRate is not > 0 || live?.ProviderRates is not { Count: > 0 } allShares)
            return;

        var segments = LayoutRateBreakdownBar(_rateBarBounds, allShares);
        var allState = graphics.Save();
        var allSmoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var clipPath = RoundedRectangle(_rateBarBounds, 2.25f))
            graphics.SetClip(clipPath);
        foreach (var (share, rect) in segments)
        {
            using var segBrush = new SolidBrush(ProviderAccent(share.ProviderId));
            graphics.FillRectangle(segBrush, rect);
        }
        graphics.SmoothingMode = allSmoothing;
        graphics.Restore(allState);

        RebuildRateBreakdownBarHitTargets(segments, allShares.Count);

        var x = body.X + 22f;
        var y = body.Y + 95f;
        var maxX = body.X + 278f;
        var displayed = Math.Min(4, allShares.Count);
        var showSharePct = displayed <= 2;
        for (var i = 0; i < displayed; i++)
        {
            var share = allShares[i];
            var rateValue = share.Measured.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture);
            var text = showSharePct
                ? $"{share.DisplayName} {rateValue} ({FormatSharePercent(share.SharePercent, allShares.Count)})"
                : $"{share.DisplayName} {rateValue}";
            var textWidth = (float)Math.Ceiling(graphics.MeasureString(text, _subtitleFont).Width) + 1f;
            var dotWidth = 4.5f;
            var dotGap = 3f;
            var itemWidth = dotWidth + dotGap + textWidth;
            var itemX = (displayed == 2 && i == 1) ? Math.Max(x, maxX - itemWidth) : x;
            if (itemX + itemWidth > maxX && i > 0) break;

            var accent = ProviderAccent(share.ProviderId);
            var itemSmoothing = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var dotBrush = new SolidBrush(accent))
                graphics.FillEllipse(dotBrush, itemX, y + 4f, dotWidth, dotWidth);
            graphics.SmoothingMode = itemSmoothing;

            var availableTextWidth = Math.Max(1f, Math.Min(textWidth, maxX - (itemX + dotWidth + dotGap)));
            DrawString(graphics, text, _subtitleFont, muted,
                new RectangleF(itemX + dotWidth + dotGap, y, availableTextWidth, 13f), StringAlignment.Near);
            _rateBreakdownHitTargets.Add((
                new RectangleF(itemX, y, dotWidth + dotGap + availableTextWidth, 13f),
                FormatRateBreakdownTooltip(share, allShares.Count),
                accent));

            x = itemX + itemWidth + 6f;
        }
    }

    private void RebuildRateBreakdownBarHitTargets()
    {
        _rateBreakdownHitTargets.Clear();
        var snapshot = _content?.Snapshot;
        var live = snapshot?.CurrentLiveRate;
        if (_rateBarBounds.Width <= 0) return;
        if (_selectedProviderId is { } scopedId)
        {
            var status = SelectedProviderLiveStatus(live);
            if (status is not { Measured: > 0 }) return;
            var totalMeasured = Math.Max(status.Measured, snapshot?.CurrentOutputRate ?? status.Measured);
            var fraction = Math.Clamp(status.Measured / totalMeasured, 0.04d, 1d);
            var fillW = Math.Max(6f, (float)(_rateBarBounds.Width * fraction));
            var sharePct = Math.Clamp(status.Measured * 100d / totalMeasured, 0d, 100d);
            var share = new ProviderOutputRateShare(scopedId, status.DisplayName, status.Measured, status.Estimated, sharePct);
            _rateBreakdownHitTargets.Add((
                new RectangleF(_rateBarBounds.X, _rateBarBounds.Y - 3f, fillW, _rateBarBounds.Height + 6f),
                FormatRateBreakdownTooltip(share, live?.ProviderRates.Count ?? 1),
                ProviderAccent(scopedId)));
            return;
        }
        if (snapshot?.CurrentOutputRate is not > 0 || live?.ProviderRates is not { Count: > 0 } allShares)
            return;
        var segments = LayoutRateBreakdownBar(_rateBarBounds, allShares);
        RebuildRateBreakdownBarHitTargets(segments, allShares.Count);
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
        $"{share.DisplayName} · {FormatSharePercent(share.SharePercent, providerCount)} · {share.Measured.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)} tok/s";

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

    internal static (long TotalTokens, double? CompositeCacheHitPercent) ComputePeriodSummary(
        IReadOnlyList<ProviderTokenShare> shares,
        string? selectedProviderId)
    {
        if (selectedProviderId is not null)
        {
            var single = shares.FirstOrDefault(s => string.Equals(s.ProviderId, selectedProviderId, StringComparison.Ordinal));
            return (Math.Max(0L, single?.Tokens ?? 0L), single?.CacheHitPercent);
        }

        long totalTokens = 0;
        long totalInput = 0;
        long totalCacheRead = 0;
        double weightedHitSum = 0;
        double weightedTokenSum = 0;
        foreach (var share in shares)
        {
            var tokens = Math.Max(0L, share.Tokens);
            totalTokens = long.MaxValue - totalTokens < tokens ? long.MaxValue : totalTokens + tokens;
            if (share.InputTokens is > 0 and var input
                && share.CacheReadTokens is >= 0 and var read
                && read <= input)
            {
                totalInput = long.MaxValue - totalInput < input ? long.MaxValue : totalInput + input;
                totalCacheRead = long.MaxValue - totalCacheRead < read ? long.MaxValue : totalCacheRead + read;
            }
            if (share.CacheHitPercent is { } hit && tokens > 0)
            {
                weightedHitSum += hit * tokens;
                weightedTokenSum += tokens;
            }
        }

        double? compositeHit = totalInput > 0
            ? Math.Clamp(totalCacheRead * 100d / totalInput, 0d, 100d)
            : weightedTokenSum > 0
                ? Math.Clamp(weightedHitSum / weightedTokenSum, 0d, 100d)
                : null;
        return (totalTokens, compositeHit);
    }

    private void DrawBreakdownSummaryRow(
        Graphics graphics,
        ProviderTokenBreakdown breakdown,
        Brush hero,
        Brush primary,
        Brush muted,
        Brush dim)
    {
        var zh = _text.IsChinese;
        var shares = breakdown.For(_breakdownPeriod);
        var (totalTokens, compositeHit) = ComputePeriodSummary(shares, _selectedProviderId);
        var totalText = totalTokens > 0 ? NativeText.FormatTokenCount(totalTokens) : "—";
        _breakdownSummaryTotalForAcceptance = totalText;
        _breakdownSummaryCacheHitForAcceptance = compositeHit;

        var periodCaption = _selectedProviderId is not null
            ? _breakdownPeriod switch
            {
                TokenBreakdownPeriod.Today => zh ? "本日" : "Today",
                TokenBreakdownPeriod.Week => zh ? "本周" : "Week",
                TokenBreakdownPeriod.ThirtyDays => zh ? "30天" : "30d",
                _ => zh ? "总量" : "All-time",
            }
            : _breakdownPeriod switch
            {
                TokenBreakdownPeriod.Today => zh ? "本日合计" : "Today",
                TokenBreakdownPeriod.Week => zh ? "本周合计" : "Week",
                TokenBreakdownPeriod.ThirtyDays => zh ? "30天合计" : "30d",
                _ => zh ? "总量合计" : "All-time",
            };

        var row = _breakdownSummaryBounds;
        var captionW = (float)Math.Ceiling(graphics.MeasureString(periodCaption, _subtitleFont).Width) + 2f;
        DrawString(graphics, periodCaption, _subtitleFont, muted,
            new RectangleF(row.X, row.Y, captionW, row.Height), StringAlignment.Near);
        DrawString(graphics, totalText, _metricValueFont, totalTokens > 0 ? hero : dim,
            new RectangleF(row.X + captionW + 5f, row.Y - 0.5f, Math.Max(32f, 132f - captionW), row.Height), StringAlignment.Near);

        var cacheCaption = _selectedProviderId is not null
            ? (zh ? "缓存" : "Cache")
            : (zh ? "综合缓存" : "Cache");
        var pillW = 64f;
        var pillRect = new RectangleF(row.Right - pillW, row.Y + (row.Height - 15f) / 2f, pillW, 15f);
        var cacheCaptionW = (float)Math.Ceiling(graphics.MeasureString(cacheCaption, _subtitleFont).Width) + 2f;
        DrawString(graphics, cacheCaption, _subtitleFont, dim,
            new RectangleF(pillRect.X - 5f - cacheCaptionW, row.Y, cacheCaptionW, row.Height), StringAlignment.Far);

        if (compositeHit is { } hit)
        {
            var cacheText = NativeText.FormatCacheHitPercent(hit);
            var cacheColor = CacheHitColor(hit);
            var sm = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var cachePath = RoundedRectangle(pillRect, 4.5f))
            using (var cacheFill = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, cacheColor, 0.15f)))
            using (var cacheBorder = new Pen(Color.FromArgb(78, cacheColor), 1f))
            {
                graphics.FillPath(cacheFill, cachePath);
                graphics.DrawPath(cacheBorder, cachePath);
            }
            UiIcons.Cache(graphics, new RectangleF(pillRect.X + 5f, pillRect.Y + 3f, 9f, 9f), cacheColor);
            using (var cacheBrush = new SolidBrush(cacheColor))
            {
                DrawString(graphics, cacheText, _tableValueFont, cacheBrush,
                    new RectangleF(pillRect.X + 15f, pillRect.Y, pillRect.Width - 19f, pillRect.Height), StringAlignment.Far);
            }
            graphics.SmoothingMode = sm;
        }
        else
        {
            DrawString(graphics, "—", _subtitleFont, dim, pillRect, StringAlignment.Center);
        }
    }

    private static (long Tokens, long Input, long CacheRead, long CacheWrite, double? HitPercent) AggregatePeriodCache(
        IReadOnlyList<ProviderTokenShare> shares,
        string? providerId)
    {
        if (providerId is not null)
        {
            var single = shares.FirstOrDefault(s => string.Equals(s.ProviderId, providerId, StringComparison.Ordinal));
            return (
                Math.Max(0L, single?.Tokens ?? 0L),
                Math.Max(0L, single?.InputTokens ?? 0L),
                Math.Max(0L, single?.CacheReadTokens ?? 0L),
                Math.Max(0L, single?.CacheWriteTokens ?? 0L),
                single?.CacheHitPercent);
        }

        var (totalTokens, compositeHit) = ComputePeriodSummary(shares, null);
        long input = 0, read = 0, write = 0;
        foreach (var item in shares)
        {
            if (item.InputTokens is > 0 and var inp)
            {
                input = long.MaxValue - input < inp ? long.MaxValue : input + inp;
                var r = Math.Min(inp, Math.Max(0L, item.CacheReadTokens ?? 0L));
                var w = Math.Min(Math.Max(0L, item.CacheWriteTokens ?? 0L), Math.Max(0L, inp - r));
                read = long.MaxValue - read < r ? long.MaxValue : read + r;
                write = long.MaxValue - write < w ? long.MaxValue : write + w;
            }
        }
        return (totalTokens, input, read, write, compositeHit);
    }

    private void DrawPeriodCacheDetail(
        Graphics graphics,
        ProviderTokenBreakdown breakdown,
        string? providerId,
        Brush hero,
        Brush primary,
        Brush muted,
        Brush dim)
    {
        var zh = _text.IsChinese;
        var shares = breakdown.For(_breakdownPeriod);
        var single = providerId is not null
            ? shares.FirstOrDefault(s => string.Equals(s.ProviderId, providerId, StringComparison.Ordinal))
            : null;
        var accent = providerId is not null ? ProviderAccent(providerId) : RecordedAccent;
        var periodTotal = 0L;
        foreach (var item in shares)
        {
            var add = Math.Max(0L, item.Tokens);
            periodTotal = long.MaxValue - periodTotal < add ? long.MaxValue : periodTotal + add;
        }

        using var trackBrush = new SolidBrush(GraphiteRail);
        graphics.FillRoundedRectangle(trackBrush, _breakdownBarBounds, 2.5f);
        RebuildBreakdownHitTargets();

        var (tokens, input, read, write, hitPercent) = AggregatePeriodCache(shares, providerId);
        var uncached = input > 0 ? Math.Max(0L, input - read - write) : 0L;
        var writeColor = ReceiveAccent;
        var missColor = Color.FromArgb(88, 96, 112);

        var row1Y = _breakdownBarBounds.Bottom + 7f;
        var row2Y = _breakdownBarBounds.Bottom + 27f;
        var x = _breakdownBarBounds.X;
        var w = _breakdownBarBounds.Width;

        // Bar: All-scope segments by provider share (mirroring the top speed bar); single-agent segments by cache composition.
        if (providerId is null)
        {
            var providerSegs = LayoutBreakdownBar(_breakdownBarBounds, shares);
            _allScopeBarSegmentCount = providerSegs.Count;
            if (providerSegs.Count > 0)
            {
                var state = graphics.Save();
                var smoothing = graphics.SmoothingMode;
                graphics.SmoothingMode = SmoothingMode.AntiAlias;
                using (var clipPath = RoundedRectangle(_breakdownBarBounds, 2.5f))
                    graphics.SetClip(clipPath);
                foreach (var (share, rect) in providerSegs)
                {
                    using var segBrush = new SolidBrush(ProviderAccent(share.ProviderId));
                    graphics.FillRectangle(segBrush, rect);
                }
                graphics.SmoothingMode = smoothing;
                graphics.Restore(state);
            }
        }
        else
        {
            _allScopeBarSegmentCount = 0;
            if (input > 0)
            {
                var segs = new List<(long Value, Color Color)>(3);
                if (read > 0) segs.Add((read, accent));
                if (write > 0) segs.Add((write, writeColor));
                if (uncached > 0) segs.Add((uncached, missColor));

                var laidOut = LayoutProportionalBar(_breakdownBarBounds, segs);
                if (laidOut.Count > 0)
                {
                    var state = graphics.Save();
                    var smoothing = graphics.SmoothingMode;
                    graphics.SmoothingMode = SmoothingMode.AntiAlias;
                    using (var clipPath = RoundedRectangle(_breakdownBarBounds, 2.5f))
                        graphics.SetClip(clipPath);
                    foreach (var (segColor, segRect) in laidOut)
                    {
                        using var segBrush = new SolidBrush(segColor);
                        graphics.FillRectangle(segBrush, segRect);
                    }
                    graphics.SmoothingMode = smoothing;
                    graphics.Restore(state);
                }
            }
        }

        // Row 1: Cache read / write / uncached figures. Omit colored dots in All-scope so they never clash with provider colors on the bar.
        if (input > 0)
        {
            var showCacheDots = providerId is not null;
            void DrawCacheMetric(float mx, float mw, Color dotColor, string label, string value, StringAlignment align = StringAlignment.Near)
            {
                var labelW = (float)Math.Ceiling(graphics.MeasureString(label, _subtitleFont).Width);
                var valW = (float)Math.Ceiling(graphics.MeasureString(value, _tableValueFont).Width);
                var dotLead = showCacheDots ? 7.5f : 0f;
                var totalW = dotLead + labelW + 4f + valW;
                var drawX = align == StringAlignment.Far
                    ? Math.Max(mx, mx + mw - totalW)
                    : align == StringAlignment.Center
                        ? mx + Math.Max(0f, (mw - totalW) / 2f)
                        : mx;
                if (showCacheDots)
                {
                    var sm = graphics.SmoothingMode;
                    graphics.SmoothingMode = SmoothingMode.AntiAlias;
                    using (var dotBrush = new SolidBrush(dotColor))
                        graphics.FillEllipse(dotBrush, drawX, row1Y + 5f, 4.5f, 4.5f);
                    graphics.SmoothingMode = sm;
                }
                DrawString(graphics, label, _subtitleFont, muted,
                    new RectangleF(drawX + dotLead, row1Y, labelW + 2f, 15f), StringAlignment.Near);
                DrawString(graphics, value, _tableValueFont, hero,
                    new RectangleF(drawX + dotLead + labelW + 3f, row1Y, valW + 4f, 15f), StringAlignment.Near);
            }

            if (write > 0)
            {
                DrawCacheMetric(x, 90f, accent, zh ? "缓存读" : "Read", NativeText.FormatTokenCount(read), StringAlignment.Near);
                DrawCacheMetric(x + 92f, 84f, writeColor, zh ? "缓存写" : "Write", NativeText.FormatTokenCount(write), StringAlignment.Center);
                DrawCacheMetric(x + 176f, 84f, missColor, zh ? "未命中" : "Miss", NativeText.FormatTokenCount(uncached), StringAlignment.Far);
            }
            else
            {
                var hitText = hitPercent is { } h ? $" ({NativeText.FormatCacheHitPercent(h)})" : string.Empty;
                var missPct = Math.Clamp(uncached * 100d / input, 0d, 100d);
                DrawCacheMetric(x, 146f, accent, zh ? "缓存读" : "Cache read", NativeText.FormatTokenCount(read) + hitText, StringAlignment.Near);
                DrawCacheMetric(x + 148f, 112f, missColor, zh ? "未命中" : "Uncached",
                    $"{NativeText.FormatTokenCount(uncached)} ({missPct.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)}%)", StringAlignment.Far);
            }
        }
        else if (tokens > 0)
        {
            var summary = zh
                ? $"本周期共 {NativeText.FormatTokenCount(tokens)} · 暂无缓存细分记录"
                : $"{NativeText.FormatTokenCount(tokens)} in period · no cache split";
            DrawString(graphics, summary, _subtitleFont, dim, new RectangleF(x, row1Y, w, 15f), StringAlignment.Near);
        }
        else
        {
            var empty = providerId is not null
                ? (zh ? $"本周期暂无 {ProviderDisplayName(providerId)} 用量" : $"No {ProviderDisplayName(providerId)} usage in this period")
                : (zh ? "该周期暂无用量" : "No usage in this period");
            DrawString(graphics, empty, _subtitleFont, dim, new RectangleF(x, row1Y, w, 15f), StringAlignment.Near);
        }

        // Row 2: Unified footer line (single-agent share + Back-to-All, or All-scope colored provider legend matching the segmented bar).
        if (providerId is not null)
        {
            var backLabel = zh ? "切回全部 ›" : "All tools ›";
            var backW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(backLabel, _subtitleFont).Width) + 8f, 46f, 70f);
            _backToAllBounds = new RectangleF(_breakdownBarBounds.Right - backW, row2Y, backW, 15f);
            var backHover = _hoverLogicalPoint is { } bpt && _backToAllBounds.Contains(bpt);

            string contextText;
            if (single is { Tokens: > 0 } && periodTotal > 0)
            {
                var periodLabel = _breakdownPeriod switch
                {
                    TokenBreakdownPeriod.Today => zh ? "本日" : "today",
                    TokenBreakdownPeriod.Week => zh ? "本周" : "week",
                    TokenBreakdownPeriod.ThirtyDays => zh ? "30天" : "30d",
                    _ => zh ? "总计" : "all-time",
                };
                var pct = FormatSharePercent(single.SharePercent, shares.Count);
                contextText = zh
                    ? $"占全部{periodLabel} {pct} ({NativeText.FormatTokenCount(single.Tokens)}/{NativeText.FormatTokenCount(periodTotal)})"
                    : $"{pct} of {periodLabel} ({NativeText.FormatTokenCount(single.Tokens)}/{NativeText.FormatTokenCount(periodTotal)})";
            }
            else
            {
                contextText = zh ? "仅展示当前 Agent 统计" : "Scoped strictly to selected agent";
            }
            DrawString(graphics, contextText, _subtitleFont, dim,
                new RectangleF(x, row2Y, Math.Max(40f, w - backW - 6f), 15f), StringAlignment.Near);
            using var backBrush = new SolidBrush(backHover ? GraphiteHeroText : accent);
            DrawString(graphics, backLabel, _subtitleFont, backBrush, _backToAllBounds, StringAlignment.Far);
            return;
        }

        _backToAllBounds = RectangleF.Empty;
        var activeShares = shares.Where(s => s.Tokens > 0).Take(4).ToArray();
        if (activeShares.Length == 0)
        {
            DrawString(graphics, zh ? "全部 Agent 汇总" : "All agents combined", _subtitleFont, dim,
                new RectangleF(x, row2Y, w, 15f), StringAlignment.Near);
            return;
        }

        var compactPct = activeShares.Length >= 3;
        var legendX = x;
        var maxLegendRight = _breakdownBarBounds.Right;
        var smLegend = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        for (var i = 0; i < activeShares.Length; i++)
        {
            var share = activeShares[i];
            var pctLabel = compactPct
                ? FormatCompactSharePercent(share.SharePercent, activeShares.Length)
                : FormatSharePercent(share.SharePercent, activeShares.Length);
            var itemText = $"{share.DisplayName} {pctLabel}";
            var textW = (float)Math.Ceiling(graphics.MeasureString(itemText, _subtitleFont).Width) + 1f;
            const float dotSize = 4.5f;
            const float dotGap = 3f;
            var itemW = dotSize + dotGap + textW;
            if (i > 0 && legendX + itemW > maxLegendRight) break;
            var availTextW = Math.Max(12f, Math.Min(textW, maxLegendRight - (legendX + dotSize + dotGap)));
            using (var dotBrush = new SolidBrush(ProviderAccent(share.ProviderId)))
                graphics.FillEllipse(dotBrush, legendX, row2Y + 5f, dotSize, dotSize);
            DrawString(graphics, itemText, _subtitleFont, muted,
                new RectangleF(legendX + dotSize + dotGap, row2Y, availTextW, 15f), StringAlignment.Near);
            legendX += dotSize + dotGap + availTextW + (compactPct ? 6f : 9f);
        }
        graphics.SmoothingMode = smLegend;

        if (_scopePillTargets.Count >= 3)
        {
            var dragHint = zh ? "顶部可拖动排序" : "Drag tabs";
            var hintW = (float)Math.Ceiling(graphics.MeasureString(dragHint, _subtitleFont).Width) + 2f;
            if (legendX + 4f + hintW <= _breakdownBarBounds.Right)
            {
                DrawString(graphics, dragHint, _subtitleFont, dim,
                    new RectangleF(_breakdownBarBounds.Right - hintW, row2Y, hintW, 15f), StringAlignment.Far);
            }
        }
    }

    internal static IReadOnlyList<(Color Color, RectangleF Rect)> LayoutProportionalBar(
        RectangleF barBounds,
        IReadOnlyList<(long Value, Color Color)> segments)
    {
        if (segments.Count == 0 || barBounds.Width <= 0 || barBounds.Height <= 0) return [];
        double total = 0;
        for (var i = 0; i < segments.Count; i++)
            total += Math.Max(0d, segments[i].Value);
        if (total <= 0) return [];

        var count = segments.Count;
        var gap = count > 1 ? 1.5f : 0f;
        var usable = Math.Max(1f, barBounds.Width - (count - 1) * gap);
        var minWidth = count > 1 ? Math.Min(3f, usable / count) : usable;

        var widths = new float[count];
        var deficit = 0f;
        var spareCapacity = 0f;
        for (var i = 0; i < count; i++)
        {
            var raw = (float)(usable * (Math.Max(0d, segments[i].Value) / total));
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

        var result = new (Color, RectangleF)[count];
        var x = barBounds.X;
        for (var i = 0; i < count; i++)
        {
            var width = i == count - 1
                ? Math.Max(1f, barBounds.Right - x)
                : Math.Max(1f, widths[i]);
            result[i] = (segments[i].Color, new RectangleF(x, barBounds.Y, width, barBounds.Height));
            x += width + gap;
        }
        return result;
    }

    internal static string FormatCompactSharePercent(double sharePercent, int providerCount)
    {
        if (sharePercent <= 0) return "0%";
        if (sharePercent < 0.5) return "<1%";
        if (sharePercent >= 99.5 && providerCount > 1) return ">99%";
        if (sharePercent >= 99.5) return "100%";
        return $"{Math.Round(sharePercent, MidpointRounding.AwayFromZero).ToString("0", System.Globalization.CultureInfo.InvariantCulture)}%";
    }

    private static Color CacheHitColor(double hitPercent) => hitPercent switch
    {
        >= 95 => RecordedAccent,
        >= 88 => ReceiveAccent,
        _ => EstimateAccent,
    };

    private void RebuildBreakdownHitTargets()
    {
        // Summary total, cache hit %, and read/write/uncached figures are already shown inline around the bar;
        // omit hover tooltips here so nothing pops up to cover the summary row.
        _breakdownHitTargets.Clear();
        _hoverBreakdownLabel = null;
        _hoverBreakdownTargetBounds = RectangleF.Empty;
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
        ExternalProviderTokenLedger.CodexProviderId => Color.FromArgb(56, 201, 150),
        ExternalProviderTokenLedger.AntigravityProviderId => Color.FromArgb(91, 156, 246),
        ExternalProviderTokenLedger.GrokProviderId => Color.FromArgb(76, 201, 224),
        ExternalProviderTokenLedger.ClaudeProviderId => Color.FromArgb(229, 162, 60),
        _ => Color.FromArgb(142, 159, 245),
    };

    private void DrawHeatmapHoverOverlay(Graphics graphics, RectangleF body, string tip, RectangleF target, Color? accent = null)
    {
        var split = tip.IndexOf(" · ", StringComparison.Ordinal);
        var dateText = split >= 0 ? tip[..split] : tip;
        var valueText = split >= 0 ? tip[(split + 3)..] : string.Empty;

        var dateWidth = (float)Math.Ceiling(graphics.MeasureString(dateText, _detailFont).Width);
        var valueWidth = valueText.Length > 0 ? (float)Math.Ceiling(graphics.MeasureString(valueText, _tableValueFont).Width) : 0f;
        const float height = 22f;
        var dateSlot = dateWidth + 2f;
        var valueSlot = valueWidth > 0 ? valueWidth + 4f : 0f;
        var desiredWidth = 16f + dateSlot + (valueSlot > 0 ? 4f + valueSlot : 0f) + 7f;

        var inLeftColumn = target.X < body.X + 300f;
        var minX = inLeftColumn ? body.X + 14f : body.X + 304f;
        var maxRight = inLeftColumn ? Math.Min(body.Right - 14f, body.X + 286f) : body.Right - 14f;
        var maxPillWidth = Math.Max(80f, maxRight - minX);
        var clipped = desiredWidth > maxPillWidth;
        var width = clipped ? maxPillWidth : desiredWidth;

        var centerX = target.X + target.Width / 2f;
        var maxX = Math.Max(minX, maxRight - width);
        var x = Math.Clamp(centerX - width / 2f, minX, maxX);

        const float gap = 5f;
        var placeAbove = target.Y >= body.Y + 180f && target.Y - height - gap >= body.Y + 180f;
        var y = placeAbove ? target.Y - height - gap : target.Bottom + gap;
        var pill = new RectangleF(x, y, width, height);
        _lastHoverTooltipBounds = pill;

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(pill.X, pill.Y + 2f, pill.Width, pill.Height), 6f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(110, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        var tipAccent = accent ?? RecordedAccent;
        using var bgBrush = new SolidBrush(Color.FromArgb(248, 16, 18, 24));
        using var borderPen = new Pen(Color.FromArgb(145, tipAccent), 1f);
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

        using var dotBrush = new SolidBrush(tipAccent);
        graphics.FillEllipse(dotBrush, pill.X + 8f, pill.Y + (pill.Height - 4f) / 2f, 4f, 4f);
        using var dateBrush = new SolidBrush(GraphitePrimaryText);
        var innerWidth = Math.Max(20f, pill.Width - 23f);
        if (valueText.Length == 0)
        {
            UiPaint.Text(graphics, dateText, _detailFont, dateBrush,
                new RectangleF(pill.X + 16f, pill.Y + 3.5f, innerWidth, 15f), StringAlignment.Near, ellipsis: clipped);
        }
        else
        {
            var dateBoxW = clipped ? Math.Min(dateSlot, Math.Max(36f, innerWidth * 0.45f)) : dateSlot;
            var valueBoxW = clipped ? Math.Max(16f, innerWidth - dateBoxW - 4f) : valueSlot;
            UiPaint.Text(graphics, dateText, _detailFont, dateBrush,
                new RectangleF(pill.X + 16f, pill.Y + 3.5f, dateBoxW, 15f), StringAlignment.Near, ellipsis: clipped);
            UiPaint.Text(graphics, valueText, _tableValueFont, dotBrush,
                new RectangleF(pill.X + 16f + dateBoxW + 4f, pill.Y + 3.5f, valueBoxW, 15f), StringAlignment.Near, ellipsis: clipped);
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
    /// Active conversations with their own live tok/s on line 1 and model + cache + tokens on line 2.
    /// First-token latency is drawn only when recorded (never as an empty placeholder dash).
    /// </summary>
    private void DrawSessions(Graphics graphics, RectangleF panel, Brush hero, Brush primary, Brush muted, Brush dim)
    {
        _modelSummaryBadgeBounds = RectangleF.Empty;
        _modelSummaryStripBounds = RectangleF.Empty;
        _modelChipTargets.Clear();
        _scrollbarTrackBounds = RectangleF.Empty;
        _scrollbarThumbBounds = RectangleF.Empty;
        _scrollbarHitBounds = RectangleF.Empty;

        var zh = _text.IsChinese;
        string heading;
        int badgeCount;
        if (_selectedProviderId is { } scopeId)
        {
            var name = ProviderDisplayName(scopeId);
            heading = _sessionsRecent
                ? (zh ? $"{name} 最近会话" : $"{name} recent")
                : (zh ? $"{name} 活跃会话" : $"{name} active");
            badgeCount = _sessionsRecent ? _sessions.Length : _activeSessionCount;
        }
        else
        {
            heading = _sessionsRecent
                ? (zh ? "最近会话" : "Recent chats")
                : (zh ? "活跃会话" : "Active chats");
            badgeCount = _sessionsRecent ? _sessions.Length : _activeSessionCount;
        }
        const float pad = 11f;
        const float speedWidth = 58f;
        const float footerHeight = 20f;
        var sortHint = _sessionsRecent
            ? (zh ? "按最近" : "Recent")
            : (zh ? "按速率 ↓" : "By rate ↓");
        var sortW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(sortHint, _subtitleFont).Width) + 2f, 36f, 62f);
        var sortLeft = panel.Right - pad - sortW;

        var headingW = Math.Min(panel.Width - pad * 2 - sortW - 60f, (float)Math.Ceiling(graphics.MeasureString(heading, _metricLabelFont).Width) + 2f);
        DrawString(graphics, heading, _metricLabelFont, hero,
            new RectangleF(panel.X + pad, panel.Y + 8f, headingW, 15f), StringAlignment.Near);
        var countText = badgeCount.ToString(System.Globalization.CultureInfo.InvariantCulture);
        var countW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(countText, _subtitleFont).Width) + 10f, 20f, 38f);
        var countRect = new RectangleF(panel.X + pad + headingW + 5f, panel.Y + 8.5f, countW, 14f);
        using (var countPath = RoundedRectangle(countRect, 7f))
        using (var countFill = new SolidBrush(GraphiteTileSurface))
        using (var countBorder = new Pen(GraphiteTileBorder, 1f))
        {
            graphics.FillPath(countFill, countPath);
            graphics.DrawPath(countBorder, countPath);
        }
        DrawString(graphics, countText, _subtitleFont, primary, countRect, StringAlignment.Center);

        if (_modelSummary.KnownModelCount > 0)
        {
            var modelBadgeText = zh
                ? $"{_modelSummary.KnownModelCount} 模型"
                : (_modelSummary.KnownModelCount == 1 ? "1 model" : $"{_modelSummary.KnownModelCount} models");
            var modelBadgeW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(modelBadgeText, _subtitleFont).Width) + 10f, 32f, 72f);
            var modelBadgeX = countRect.Right + 4f;
            if (modelBadgeX + modelBadgeW <= sortLeft - 6f)
            {
                _modelSummaryBadgeBounds = new RectangleF(modelBadgeX, panel.Y + 8.5f, modelBadgeW, 14f);
                var badgeHovered = _hoverLogicalPoint is { } bpt && _modelSummaryBadgeBounds.Contains(bpt);
                var badgeAccent = _selectedProviderId is { } badgeScope ? ProviderAccent(badgeScope) : RecordedAccent;
                using var mPath = RoundedRectangle(_modelSummaryBadgeBounds, 7f);
                using var mFill = new SolidBrush(badgeHovered
                    ? UiTokens.Mix(GraphiteTileSurface, badgeAccent, 0.16f)
                    : GraphiteTileSurface);
                using var mBorder = new Pen(badgeHovered ? Color.FromArgb(110, badgeAccent) : GraphiteTileBorder, 1f);
                graphics.FillPath(mFill, mPath);
                graphics.DrawPath(mBorder, mPath);
                DrawString(graphics, modelBadgeText, _subtitleFont, badgeHovered ? hero : muted, _modelSummaryBadgeBounds, StringAlignment.Center);
            }
        }

        DrawString(graphics, sortHint, _subtitleFont, dim,
            new RectangleF(sortLeft, panel.Y + 9f, sortW, 13f), StringAlignment.Far);

        using var rowDivider = new Pen(GraphiteDivider, 1f);
        if (_sessions.Length == 0)
        {
            _sessionVisibleCount = 0;
            _sessionMaxScroll = 0;
            var emptyText = _selectedProviderId is { } emptyScope
                ? (zh ? $"当前无活跃 {ProviderDisplayName(emptyScope)} 会话" : $"No active {ProviderDisplayName(emptyScope)} chats")
                : (zh ? "暂无会话读数" : "No chat data yet");
            DrawString(graphics, emptyText, _detailFont, dim,
                new RectangleF(panel.X + pad, panel.Y + SessionHeaderHeight + 16f, panel.Width - pad * 2, 18f), StringAlignment.Center);
            return;
        }

        var hasModelStrip = _modelSummary.Models.Count > 0;
        if (hasModelStrip)
        {
            DrawModelSummaryStrip(graphics, panel, pad, hero, primary, muted, dim);
            graphics.DrawLine(rowDivider, panel.X + pad, panel.Y + 48.5f, panel.Right - pad, panel.Y + 48.5f);
        }

        var listTop = panel.Y + (hasModelStrip ? SessionHeaderWithModelStripHeight : SessionHeaderHeight);
        var listBottom = panel.Bottom - footerHeight - 4f;
        var listHeight = Math.Max(SessionRowHeight, listBottom - listTop);
        var fitCount = Math.Max(1, (int)Math.Floor(listHeight / SessionRowHeight));
        _sessionVisibleCapacity = fitCount;
        _sessionMaxScroll = Math.Max(0, _displayedSessions.Length - fitCount);
        _sessionScrollIndex = Math.Clamp(_sessionScrollIndex, 0, _sessionMaxScroll);
        var visibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), fitCount);
        _sessionVisibleCount = visibleCount;
        var isScrollable = _sessionMaxScroll > 0;
        var rowPitch = isScrollable
            ? listHeight / fitCount
            : (visibleCount > 0 ? Math.Clamp(listHeight / visibleCount, 34f, 41f) : SessionRowHeight);

        var contentRight = panel.Right - pad - (isScrollable ? 8f : 0f);
        var hasNumberedInstance = _displayedSessions.Any(s => s.InstanceNumber > 0 || (s.InstanceLabel is { Length: > 5 }));
        var chipWidth = hasNumberedInstance ? 62f : 50f;
        var chipLeft = panel.X + pad;
        var speedLeft = contentRight - speedWidth;
        var titleLeft = chipLeft + chipWidth + 6f;
        var titleWidth = Math.Max(48f, speedLeft - 6f - titleLeft);

        using var topSpeedBrush = new SolidBrush(TopSpeedAccent);
        using var midSpeedBrush = new SolidBrush(GraphiteHeroText);
        using var lowSpeedBrush = new SolidBrush(Color.FromArgb(166, 174, 191));
        using var recorded = new SolidBrush(RecordedAccent);
        using var estimated = new SolidBrush(EstimateAccent);
        using var cacheHiBrush = new SolidBrush(RecordedAccent);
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

        for (var index = 0; index < visibleCount; index++)
        {
            var absIndex = _sessionScrollIndex + index;
            var turn = _displayedSessions[absIndex];
            var top = listTop + index * rowPitch;
            if (index > 0) graphics.DrawLine(rowDivider, panel.X + pad, top - 1f, contentRight, top - 1f);
            var live = turn.LiveRate is { Total: > 0 } rate ? rate : null;

            // Line 1: mini quota-ring chip · trimmed title · right-aligned live speed.
            var instanceLabel = string.IsNullOrWhiteSpace(turn.InstanceLabel)
                ? (turn.InstanceNumber > 0 ? $"Codex · {turn.InstanceNumber}" : "Codex")
                : turn.InstanceLabel;
            var ringColor = turn.InstanceRemainingPercent is not null
                ? InstanceRingColor(turn.InstanceRemainingPercent)
                : ProviderSessionAccent(turn.ProviderId);
            var chip = new RectangleF(chipLeft, top + 2.5f, chipWidth, 15f);
            using (var path = RoundedRectangle(chip, 4.5f))
            using (var chipFill = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, ringColor, 0.14f)))
            using (var chipBorder = new Pen(Color.FromArgb(72, ringColor), 1f))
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
                new RectangleF(titleLeft, top + 2.5f, titleWidth, 15f), trimmed);

            string speed;
            Brush speedBrush;
            var speedFont = _tableValueFont;
            if (live is { HasRecordedResponse: true })
            {
                speed = $"{live.Measured.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
                speedBrush = live.Estimated > 0
                    ? estimated
                    : absIndex == 0 ? topSpeedBrush : absIndex <= 4 ? midSpeedBrush : lowSpeedBrush;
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
                    speedBrush = dim;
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
                speedBrush = dim;
                speedFont = _subtitleFont;
            }
            DrawString(graphics, speed, speedFont, speedBrush,
                new RectangleF(speedLeft, top + 2f, speedWidth, 16f), StringAlignment.Far);

            // Line 2: model · effort on left; only present metadata on right (omit absent first-token latency).
            var metricsTop = top + 19f;
            var cursorRight = contentRight;
            var total = Math.Max(0, turn.OutputTokens) + Math.Max(0, turn.InputTokens ?? 0);
            var totalText = turn.InputTokens is null && turn.OutputTokens <= 0
                ? null
                : NativeText.FormatTokenCount(total);
            if (totalText is not null)
            {
                var tw = (float)Math.Ceiling(graphics.MeasureString(totalText, _subtitleFont).Width) + 2f;
                var segW = 12f + tw;
                var segX = cursorRight - segW;
                UiIcons.Tokens(graphics, new RectangleF(segX, metricsTop + 2f, 9.5f, 9.5f), GraphiteMutedText);
                DrawString(graphics, totalText, _subtitleFont, muted,
                    new RectangleF(segX + 11.5f, metricsTop, tw, 13f), StringAlignment.Near);
                cursorRight = segX - 8f;
            }

            if (turn.CacheHitPercent is { } cacheHit)
            {
                var cacheText = NativeText.FormatCacheHitPercent(cacheHit);
                var cw = (float)Math.Ceiling(graphics.MeasureString(cacheText, _subtitleFont).Width) + 2f;
                var segW = 12f + cw;
                var segX = cursorRight - segW;
                var cacheCol = cacheHit >= 95 ? RecordedAccent : GraphiteSecondaryText;
                UiIcons.Cache(graphics, new RectangleF(segX, metricsTop + 2f, 9.5f, 9.5f), cacheCol);
                DrawString(graphics, cacheText, _subtitleFont, cacheHit >= 95 ? cacheHiBrush : muted,
                    new RectangleF(segX + 11.5f, metricsTop, cw, 13f), StringAlignment.Near);
                cursorRight = segX - 8f;
            }

            if (turn.FirstTokenSeconds is { } seconds && double.IsFinite(seconds) && seconds >= 0)
            {
                var firstText = (seconds < 10
                    ? seconds.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)
                    : seconds.ToString("0", System.Globalization.CultureInfo.InvariantCulture)) + "s";
                var fw = (float)Math.Ceiling(graphics.MeasureString(firstText, _subtitleFont).Width) + 2f;
                var segW = 12f + fw;
                var segX = cursorRight - segW;
                UiIcons.Clock(graphics, new RectangleF(segX, metricsTop + 2f, 9.5f, 9.5f), GraphiteMutedText);
                DrawString(graphics, firstText, _subtitleFont, muted,
                    new RectangleF(segX + 11.5f, metricsTop, fw, 13f), StringAlignment.Near);
                cursorRight = segX - 8f;
            }

            var modelEffort = string.IsNullOrWhiteSpace(turn.Model) && string.IsNullOrWhiteSpace(turn.Effort)
                ? "—"
                : string.IsNullOrWhiteSpace(turn.Effort) ? turn.Model ?? "—"
                : string.IsNullOrWhiteSpace(turn.Model) ? turn.Effort
                : $"{turn.Model} · {turn.Effort}";
            var modelLeft = panel.X + pad;
            var modelWidth = Math.Max(48f, cursorRight - modelLeft);
            graphics.DrawString(modelEffort, _subtitleFont, dim,
                new RectangleF(modelLeft, metricsTop, modelWidth, 13f), trimmed);
        }

        if (isScrollable)
            DrawSessionScrollbar(graphics, panel, listTop, listBottom);

        // Subtle footer strip aligning bottom rhythm cleanly with Card 4 on the left.
        var footY = panel.Bottom - footerHeight;
        graphics.DrawLine(rowDivider, panel.X + pad, footY - 1f, panel.Right - pad, footY - 1f);
        var liveLabel = zh ? "实时刷新 1s" : "Live 1s";
        var liveW = (float)Math.Ceiling(graphics.MeasureString(liveLabel, _subtitleFont).Width) + 2f;
        var liveX = panel.Right - pad - liveW;

        var totalScopeCount = Math.Max(_sessions.Length, badgeCount);
        var startNum = visibleCount > 0 ? _sessionScrollIndex + 1 : 0;
        var endNum = _sessionScrollIndex + visibleCount;
        string shownLabel;
        if (_hasModelFilter)
        {
            shownLabel = isScrollable
                ? (zh ? $"筛选 {startNum}–{endNum} / {_displayedSessions.Length} (共 {totalScopeCount})"
                      : $"Filtered {startNum}–{endNum} / {_displayedSessions.Length} of {totalScopeCount}")
                : (zh ? $"已筛选 {visibleCount} / {totalScopeCount} 会话"
                      : $"Filtered {visibleCount} / {totalScopeCount}");
        }
        else if (isScrollable)
        {
            shownLabel = zh
                ? $"显示 {startNum}–{endNum} / {_displayedSessions.Length} 会话 · 滚轮"
                : $"Showing {startNum}–{endNum} / {_displayedSessions.Length} · Scroll";
        }
        else
        {
            shownLabel = zh
                ? $"显示 {visibleCount}/{totalScopeCount} 会话"
                : $"Showing {visibleCount}/{totalScopeCount}";
        }
        var shownWidth = Math.Max(80f, liveX - 14f - (panel.X + pad));
        DrawString(graphics, shownLabel, _subtitleFont, dim,
            new RectangleF(panel.X + pad, footY + 2f, shownWidth, 15f), StringAlignment.Near);
        using (var liveDotBrush = new SolidBrush(ProviderAccent(ExternalProviderTokenLedger.CodexProviderId)))
            graphics.FillEllipse(liveDotBrush, liveX - 8f, footY + 7.5f, 4.5f, 4.5f);
        DrawString(graphics, liveLabel, _subtitleFont, dim,
            new RectangleF(liveX, footY + 2f, liveW, 15f), StringAlignment.Far);
    }

    private void DrawModelSummaryStrip(
        Graphics graphics,
        RectangleF panel,
        float pad,
        Brush hero,
        Brush primary,
        Brush muted,
        Brush dim)
    {
        var buckets = _modelSummary.Models;
        if (buckets.Count == 0) return;

        var zh = _text.IsChinese;
        const float chipH = 16f;
        const float gap = 4f;
        var stripY = panel.Y + 28f;
        var stripX = panel.X + pad;
        var availW = Math.Max(60f, panel.Width - pad * 2);
        _modelSummaryStripBounds = new RectangleF(stripX, stripY, availW, chipH);

        // Keep natural count-descending order, promoting an active model filter only if it would otherwise overflow.
        var ordered = new List<ConversationModelBucket>(buckets);
        var measured = new List<(ConversationModelBucket Bucket, string Name, string CountText, float CountW, float ChromeW, float NaturalW)>(ordered.Count);
        float totalNatural = 0f;
        foreach (var bucket in ordered)
        {
            var name = bucket.Model ?? (zh ? "未知模型" : "Unknown");
            var countText = bucket.SessionCount.ToString(System.Globalization.CultureInfo.InvariantCulture);
            var nameW = (float)Math.Ceiling(graphics.MeasureString(name, _subtitleFont).Width) + 1f;
            var countW = (float)Math.Ceiling(graphics.MeasureString(countText, _subtitleFont).Width) + 1f;
            var chromeW = 6f + 4.5f + 3.5f + 5f + countW + 6f;
            var naturalW = chromeW + nameW;
            measured.Add((bucket, name, countText, countW, chromeW, naturalW));
            totalNatural += naturalW;
        }
        totalNatural += Math.Max(0, measured.Count - 1) * gap;

        var layout = new List<(ConversationModelBucket Bucket, string Name, string CountText, float CountW, float Width)>(measured.Count);
        var overflowCount = 0;
        if (totalNatural <= availW)
        {
            foreach (var item in measured)
                layout.Add((item.Bucket, item.Name, item.CountText, item.CountW, item.NaturalW));
        }
        else if (measured.Count == 1)
        {
            var only = measured[0];
            layout.Add((only.Bucket, only.Name, only.CountText, only.CountW, Math.Min(availW, only.NaturalW)));
        }
        else if (measured.Count == 2)
        {
            var first = measured[0];
            var second = measured[1];
            var pairBudget = availW - gap;
            var half = pairBudget / 2f;
            float w0, w1;
            if (first.NaturalW <= half)
            {
                w0 = first.NaturalW;
                w1 = Math.Max(48f, Math.Min(second.NaturalW, pairBudget - w0));
            }
            else if (second.NaturalW <= half)
            {
                w1 = second.NaturalW;
                w0 = Math.Max(48f, Math.Min(first.NaturalW, pairBudget - w1));
            }
            else
            {
                w0 = half;
                w1 = pairBudget - half;
            }
            layout.Add((first.Bucket, first.Name, first.CountText, first.CountW, w0));
            layout.Add((second.Bucket, second.Name, second.CountText, second.CountW, w1));
        }
        else
        {
            const float overflowPillW = 28f;
            var usedW = 0f;
            for (var i = 0; i < measured.Count; i++)
            {
                var item = measured[i];
                var remainingAfter = measured.Count - i - 1;
                var reserve = remainingAfter > 0 ? (gap + overflowPillW) : 0f;
                var leadGap = layout.Count > 0 ? gap : 0f;
                var maxHere = availW - usedW - leadGap - reserve;
                var capW = Math.Min(item.NaturalW, 132f);
                var minChipW = Math.Max(item.ChromeW + 24f, 56f);
                if (layout.Count > 0 && maxHere < minChipW)
                {
                    overflowCount = measured.Count - i;
                    break;
                }
                var width = Math.Clamp(capW, Math.Min(minChipW, Math.Max(40f, maxHere)), Math.Max(40f, maxHere));
                layout.Add((item.Bucket, item.Name, item.CountText, item.CountW, width));
                usedW += leadGap + width;
            }

            if (overflowCount > 0 && _hasModelFilter
                && !layout.Any(entry => MatchesModelKey(entry.Bucket.Model, _selectedModelFilter)))
            {
                var selectedIdx = measured.FindIndex(item => MatchesModelKey(item.Bucket.Model, _selectedModelFilter));
                if (selectedIdx >= 0 && layout.Count > 0)
                {
                    var selectedItem = measured[selectedIdx];
                    var lastWidth = layout[^1].Width;
                    layout[^1] = (selectedItem.Bucket, selectedItem.Name, selectedItem.CountText, selectedItem.CountW, lastWidth);
                }
            }
        }

        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        var x = stripX;
        foreach (var item in layout)
        {
            var rect = new RectangleF(x, stripY, item.Width, chipH);
            var accent = item.Bucket.Model is { Length: > 0 } modelName
                ? ModelIdentityColors.Model(modelName)
                : GraphiteSecondaryText;
            var selected = _hasModelFilter && MatchesModelKey(item.Bucket.Model, _selectedModelFilter);
            var hovered = !_dragActive && !_scrollbarDragging && _hoverLogicalPoint is { } pt && rect.Contains(pt);

            using (var path = RoundedRectangle(rect, 4.5f))
            using (var fill = new SolidBrush(selected
                ? UiTokens.Mix(GraphiteTraySurface, accent, 0.22f)
                : hovered
                    ? Color.FromArgb(24, 255, 255, 255)
                    : GraphiteTileSurface))
            using (var border = new Pen(selected
                ? Color.FromArgb(145, accent)
                : hovered
                    ? Color.FromArgb(80, accent)
                    : GraphiteTileBorder, 1f))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }

            using (var dotBrush = new SolidBrush(accent))
                graphics.FillEllipse(dotBrush, rect.X + 6f, rect.Y + (chipH - 4.5f) / 2f, 4.5f, 4.5f);

            var countX = rect.Right - 6f - item.CountW;
            var nameX = rect.X + 14f;
            var nameW = Math.Max(12f, countX - 4f - nameX);
            graphics.DrawString(item.Name, _subtitleFont, selected || hovered ? primary : muted,
                new RectangleF(nameX, rect.Y, nameW, chipH), trimmed);
            DrawString(graphics, item.CountText, _subtitleFont, selected ? hero : primary,
                new RectangleF(countX, rect.Y, item.CountW, chipH), StringAlignment.Far);

            _modelChipTargets.Add((rect, item.Bucket.Model, item.Bucket, false));
            x += item.Width + gap;
        }

        if (overflowCount > 0)
        {
            var overflowText = $"+{overflowCount}";
            var overflowW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(overflowText, _subtitleFont).Width) + 10f, 24f, Math.Max(24f, stripX + availW - x));
            var rect = new RectangleF(x, stripY, overflowW, chipH);
            var hovered = !_dragActive && !_scrollbarDragging && _hoverLogicalPoint is { } pt && rect.Contains(pt);
            using (var path = RoundedRectangle(rect, 4.5f))
            using (var fill = new SolidBrush(hovered ? Color.FromArgb(26, 255, 255, 255) : GraphiteTileSurface))
            using (var border = new Pen(hovered ? GraphiteActivePillBorder : GraphiteTileBorder, 1f))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }
            DrawString(graphics, overflowText, _subtitleFont, hovered ? hero : muted, rect, StringAlignment.Center);
            _modelChipTargets.Add((rect, null, null, true));
        }

        graphics.SmoothingMode = smoothing;
    }

    private void DrawSessionScrollbar(Graphics graphics, RectangleF panel, float listTop, float listBottom)
    {
        if (_sessionMaxScroll <= 0 || _displayedSessions.Length <= _sessionVisibleCapacity) return;

        const float trackW = 3.5f;
        var trackX = panel.Right - 7.5f;
        var trackTop = listTop + 2f;
        var trackH = Math.Max(24f, listBottom - listTop - 4f);
        _scrollbarTrackBounds = new RectangleF(trackX, trackTop, trackW, trackH);
        _scrollbarHitBounds = new RectangleF(panel.Right - 13f, trackTop - 2f, 12f, trackH + 4f);

        var thumbRatio = Math.Clamp(_sessionVisibleCapacity / (float)_displayedSessions.Length, 0.14f, 1f);
        var thumbH = Math.Clamp(trackH * thumbRatio, 22f, trackH);
        var scrollFrac = _sessionMaxScroll > 0 ? _sessionScrollIndex / (float)_sessionMaxScroll : 0f;
        var thumbY = trackTop + (trackH - thumbH) * scrollFrac;
        _scrollbarThumbBounds = new RectangleF(trackX, thumbY, trackW, thumbH);

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var trackBrush = new SolidBrush(Color.FromArgb(14, 255, 255, 255)))
            graphics.FillRoundedRectangle(trackBrush, _scrollbarTrackBounds, trackW / 2f);
        var thumbColor = _scrollbarDragging
            ? Color.FromArgb(165, 214, 222, 236)
            : _scrollbarHover
                ? Color.FromArgb(120, 192, 202, 220)
                : Color.FromArgb(66, 166, 174, 191);
        using (var thumbBrush = new SolidBrush(thumbColor))
            graphics.FillRoundedRectangle(thumbBrush, _scrollbarThumbBounds, trackW / 2f);
        graphics.SmoothingMode = smoothing;
    }

    private void DrawModelSummaryHoverOverlay(Graphics graphics, RectangleF panel, RectangleF target, Color accent)
    {
        if (_modelSummary.Models.Count == 0 || panel.Width <= 0) return;

        if (_hoverModelIsSingle)
        {
            var bucket = _modelSummary.Models.FirstOrDefault(item => MatchesModelKey(item.Model, _hoverModelKey));
            if (bucket is not null)
            {
                DrawSingleModelHoverOverlay(graphics, panel, target, accent, bucket);
                return;
            }
        }

        var zh = _text.IsChinese;
        var headerText = _modelSummary.KnownModelCount > 0
            ? (zh ? $"模型汇总 · {_modelSummary.TotalSessions} 会话 · {_modelSummary.KnownModelCount} 模型"
                  : $"Models · {_modelSummary.TotalSessions} {(_modelSummary.TotalSessions == 1 ? "chat" : "chats")} · {_modelSummary.KnownModelCount} {(_modelSummary.KnownModelCount == 1 ? "model" : "models")}")
            : (zh ? $"会话汇总 · {_modelSummary.TotalSessions} 会话"
                  : $"Chats · {_modelSummary.TotalSessions}");

        var showFooterHint = _modelSummary.Models.Count >= 2 || _hasModelFilter;
        var footerHint = _hasModelFilter
            ? (zh ? "再次点击已选标签取消筛选" : "Click active chip again to clear")
            : (zh ? "点击模型标签可按单个模型筛选" : "Click a model chip to filter");

        var cardY = target.Bottom + 5f;
        const float topPad = 7f;
        const float headerH = 16f;
        const float dividerGap = 6f;
        const float rowH = 17f;
        const float bottomPad = 6f;
        var footerH = showFooterHint ? 15f : 0f;
        var availHeight = Math.Max(60f, panel.Bottom - 6f - cardY);
        var maxRows = Math.Clamp((int)Math.Floor((availHeight - topPad - headerH - dividerGap - footerH - bottomPad) / rowH), 1, 10);

        var rows = new List<(string? ModelKey, string Name, string Stats, Color DotColor, bool Selected)>(Math.Min(_modelSummary.Models.Count, maxRows));
        static string FormatBucketStats(ConversationModelBucket bucket, bool isChinese)
        {
            var countPart = isChinese
                ? $"{bucket.SessionCount} 会话"
                : (bucket.SessionCount == 1 ? "1 chat" : $"{bucket.SessionCount} chats");
            if (bucket.LiveMeasuredRate > 0)
                return $"{countPart} · {bucket.LiveMeasuredRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
            if (bucket.LiveEstimatedRate > 0)
                return $"{countPart} · ≈{bucket.LiveEstimatedRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
            return countPart;
        }

        if (_modelSummary.Models.Count <= maxRows)
        {
            foreach (var bucket in _modelSummary.Models)
            {
                var name = bucket.Model ?? (zh ? "未知模型" : "Unknown");
                var color = bucket.Model is { Length: > 0 } m ? ModelIdentityColors.Model(m) : GraphiteSecondaryText;
                var selected = _hasModelFilter && MatchesModelKey(bucket.Model, _selectedModelFilter);
                rows.Add((bucket.Model, name, FormatBucketStats(bucket, zh), color, selected));
            }
        }
        else
        {
            var keep = Math.Max(1, maxRows - 1);
            for (var i = 0; i < keep; i++)
            {
                var bucket = _modelSummary.Models[i];
                var name = bucket.Model ?? (zh ? "未知模型" : "Unknown");
                var color = bucket.Model is { Length: > 0 } m ? ModelIdentityColors.Model(m) : GraphiteSecondaryText;
                var selected = _hasModelFilter && MatchesModelKey(bucket.Model, _selectedModelFilter);
                rows.Add((bucket.Model, name, FormatBucketStats(bucket, zh), color, selected));
            }
            var rest = _modelSummary.Models.Skip(keep).ToArray();
            var restSessions = rest.Sum(b => b.SessionCount);
            var restMeasured = rest.Sum(b => b.LiveMeasuredRate);
            var restEstimated = rest.Sum(b => b.LiveEstimatedRate);
            var restBucket = new ConversationModelBucket(null, restSessions, restMeasured, restEstimated);
            var restName = zh ? $"其余 {rest.Length} 个模型" : $"+{rest.Length} more models";
            rows.Add((null, restName, FormatBucketStats(restBucket, zh), GraphiteMutedText, false));
        }

        var maxCardW = Math.Max(160f, panel.Width - 16f);
        var desiredW = (float)Math.Ceiling(graphics.MeasureString(headerText, _metricLabelFont).Width) + 22f;
        if (showFooterHint)
            desiredW = Math.Max(desiredW, (float)Math.Ceiling(graphics.MeasureString(footerHint, _subtitleFont).Width) + 22f);
        foreach (var row in rows)
        {
            var nw = (float)Math.Ceiling(graphics.MeasureString(row.Name, _detailFont).Width);
            var sw = (float)Math.Ceiling(graphics.MeasureString(row.Stats, _subtitleFont).Width);
            desiredW = Math.Max(desiredW, 20f + 12f + nw + 12f + sw);
        }
        var cardW = Math.Clamp(desiredW, Math.Min(210f, maxCardW), maxCardW);
        var cardH = topPad + headerH + dividerGap + rows.Count * rowH + footerH + bottomPad;

        var targetCenterX = target.X + target.Width / 2f;
        var cardX = Math.Clamp(targetCenterX - cardW / 2f, panel.X + 8f, panel.Right - 8f - cardW);
        var card = new RectangleF(cardX, cardY, cardW, cardH);
        _lastModelSummaryTooltipBounds = card;

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(card.X, card.Y + 2f, card.Width, card.Height), 7f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(130, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        using var bgBrush = new SolidBrush(Color.FromArgb(255, 16, 18, 24));
        using var borderPen = new Pen(Color.FromArgb(130, accent), 1f);
        using (var cardPath = RoundedRectangle(card, 7f))
        {
            graphics.FillPath(bgBrush, cardPath);
            graphics.DrawPath(borderPen, cardPath);
        }

        var tipX = Math.Clamp(targetCenterX, card.X + 9f, card.Right - 9f);
        PointF[] fillTri = [new(tipX - 4f, card.Top + 0.6f), new(tipX + 4f, card.Top + 0.6f), new(tipX, card.Top - 3.6f)];
        graphics.FillPolygon(bgBrush, fillTri);
        graphics.DrawLine(borderPen, tipX - 4f, card.Top, tipX, card.Top - 3.6f);
        graphics.DrawLine(borderPen, tipX, card.Top - 3.6f, tipX + 4f, card.Top);

        using var heroBrush = new SolidBrush(GraphiteHeroText);
        using var primaryBrush = new SolidBrush(GraphitePrimaryText);
        using var mutedBrush = new SolidBrush(GraphiteSecondaryText);
        using var dimBrush = new SolidBrush(GraphiteMutedText);
        using var dividerPen = new Pen(GraphiteDivider, 1f);
        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };

        var innerX = card.X + 10f;
        var innerW = card.Width - 20f;
        DrawString(graphics, headerText, _metricLabelFont, heroBrush,
            new RectangleF(innerX, card.Y + topPad, innerW, headerH), StringAlignment.Near);
        var divY = card.Y + topPad + headerH + 2.5f;
        graphics.DrawLine(dividerPen, innerX, divY, card.Right - 10f, divY);

        var y = card.Y + topPad + headerH + dividerGap;
        foreach (var row in rows)
        {
            if (row.Selected)
            {
                using var selBrush = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, row.DotColor, 0.16f));
                graphics.FillRoundedRectangle(selBrush, new RectangleF(card.X + 6f, y + 0.5f, card.Width - 12f, rowH - 1f), 4f);
            }
            using (var dotBrush = new SolidBrush(row.DotColor))
                graphics.FillEllipse(dotBrush, innerX, y + (rowH - 4.5f) / 2f, 4.5f, 4.5f);

            var statW = Math.Min(innerW * 0.52f, (float)Math.Ceiling(graphics.MeasureString(row.Stats, _subtitleFont).Width) + 2f);
            var nameW = Math.Max(36f, innerW - 10f - statW - 6f);
            graphics.DrawString(row.Name, _detailFont, row.Selected ? heroBrush : primaryBrush,
                new RectangleF(innerX + 9f, y, nameW, rowH), trimmed);
            DrawString(graphics, row.Stats, _subtitleFont, mutedBrush,
                new RectangleF(card.Right - 10f - statW, y, statW, rowH), StringAlignment.Far);
            y += rowH;
        }

        if (showFooterHint)
        {
            DrawString(graphics, footerHint, _subtitleFont, dimBrush,
                new RectangleF(innerX, y + 1f, innerW, footerH), StringAlignment.Near);
        }
        graphics.SmoothingMode = smoothing;
    }

    private void DrawSingleModelHoverOverlay(
        Graphics graphics,
        RectangleF panel,
        RectangleF target,
        Color accent,
        ConversationModelBucket bucket)
    {
        var zh = _text.IsChinese;
        var modelName = bucket.Model ?? (zh ? "未知模型" : "Unknown");
        var totalSessions = Math.Max(bucket.SessionCount, _modelSummary.TotalSessions);
        var sharePct = totalSessions > 0 ? bucket.SessionCount * 100d / totalSessions : 0d;
        var countShareText = _modelSummary.Models.Count > 1
            ? (zh
                ? $"{bucket.SessionCount}/{totalSessions} 会话 ({FormatCompactSharePercent(sharePct, _modelSummary.Models.Count)})"
                : $"{bucket.SessionCount}/{totalSessions} ({FormatCompactSharePercent(sharePct, _modelSummary.Models.Count)})")
            : (zh
                ? $"{bucket.SessionCount} 会话"
                : (bucket.SessionCount == 1 ? "1 chat" : $"{bucket.SessionCount} chats"));

        var details = new List<(string Label, string Value, Color? ValueAccent)>(4);
        var totalMeasuredRate = _modelSummary.Models.Sum(m => m.LiveMeasuredRate);
        if (bucket.LiveMeasuredRate > 0)
        {
            var rateText = $"{bucket.LiveMeasuredRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
            if (totalMeasuredRate > 0 && _modelSummary.Models.Count > 1)
            {
                var ratePct = Math.Clamp(bucket.LiveMeasuredRate * 100d / totalMeasuredRate, 0d, 100d);
                var pctStr = FormatSharePercent(ratePct, _modelSummary.Models.Count);
                rateText += zh ? $" · 占 {pctStr}" : $" · {pctStr}";
            }
            if (bucket.LiveEstimatedRate > 0)
                rateText += $" (+≈{bucket.LiveEstimatedRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)})";
            details.Add((zh ? "实时速率" : "Live rate", rateText, RecordedAccent));
        }
        else if (bucket.LiveEstimatedRate > 0)
        {
            details.Add((zh ? "生成估算" : "Est. rate",
                $"≈{bucket.LiveEstimatedRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s",
                EstimateAccent));
        }
        else if (bucket.RunningCount > 0)
        {
            details.Add((zh ? "当前状态" : "Status",
                zh ? $"运行中 ({bucket.RunningCount} 会话待记录)" : $"Running ({bucket.RunningCount} pending)",
                null));
        }

        if (bucket.Efforts.Count > 0)
        {
            var effortSummary = string.Join(" · ", bucket.Efforts.Take(3).Select(e =>
                bucket.Efforts.Count == 1 && bucket.SessionCount == 1
                    ? e.Label
                    : $"{e.Label} ×{e.Count}"));
            if (bucket.Efforts.Count > 3) effortSummary += $" +{bucket.Efforts.Count - 3}";
            details.Add((zh ? "强度分布" : "Effort", effortSummary, null));
        }

        if (bucket.Providers.Count > 0)
        {
            var providerSummary = string.Join(" · ", bucket.Providers.Take(3).Select(p =>
                bucket.Providers.Count == 1
                    ? ProviderDisplayName(p.ProviderId)
                    : $"{ProviderDisplayName(p.ProviderId)} ×{p.Count}"));
            details.Add((zh ? "所属工具" : "Tools", providerSummary, null));
        }

        if (bucket.TotalTokens > 0 || bucket.CacheHitPercent is not null)
        {
            string usageText;
            if (bucket.TotalTokens > 0 && bucket.CacheHitPercent is { } hit)
            {
                usageText = zh
                    ? $"{NativeText.FormatTokenCount(bucket.TotalTokens)} · 缓存 {NativeText.FormatCacheHitPercent(hit)}"
                    : $"{NativeText.FormatTokenCount(bucket.TotalTokens)} · cache {NativeText.FormatCacheHitPercent(hit)}";
            }
            else if (bucket.TotalTokens > 0)
            {
                usageText = NativeText.FormatTokenCount(bucket.TotalTokens);
            }
            else
            {
                usageText = zh
                    ? $"缓存 {NativeText.FormatCacheHitPercent(bucket.CacheHitPercent!.Value)}"
                    : $"Cache {NativeText.FormatCacheHitPercent(bucket.CacheHitPercent!.Value)}";
            }
            details.Add((zh ? "会话用量" : "Tokens", usageText, null));
        }

        var isSelected = _hasModelFilter && MatchesModelKey(bucket.Model, _selectedModelFilter);
        var footerHint = isSelected
            ? (zh ? "当前已筛选 · 再次点击取消筛选" : "Filtered · click again to clear")
            : (zh ? "点击按此模型筛选会话列表" : "Click to filter chats by this model");

        const float topPad = 7f;
        const float headerH = 16f;
        const float dividerGap = 6f;
        const float rowH = 17f;
        const float footerH = 15f;
        const float bottomPad = 6f;

        var maxCardW = Math.Max(160f, panel.Width - 16f);
        var headerW = 20f + 10f
            + (float)Math.Ceiling(graphics.MeasureString(modelName, _metricLabelFont).Width)
            + 10f
            + (float)Math.Ceiling(graphics.MeasureString(countShareText, _subtitleFont).Width);
        var desiredW = Math.Max(headerW, (float)Math.Ceiling(graphics.MeasureString(footerHint, _subtitleFont).Width) + 22f);
        foreach (var row in details)
        {
            var lw = (float)Math.Ceiling(graphics.MeasureString(row.Label, _subtitleFont).Width);
            var vw = (float)Math.Ceiling(graphics.MeasureString(row.Value, _subtitleFont).Width);
            desiredW = Math.Max(desiredW, 20f + lw + 12f + vw);
        }
        var cardW = Math.Clamp(desiredW, Math.Min(210f, maxCardW), maxCardW);
        var cardH = topPad + headerH + dividerGap + details.Count * rowH + footerH + bottomPad;

        var targetCenterX = target.X + target.Width / 2f;
        var cardX = Math.Clamp(targetCenterX - cardW / 2f, panel.X + 8f, panel.Right - 8f - cardW);
        var cardY = target.Bottom + 5f;
        var card = new RectangleF(cardX, cardY, cardW, cardH);
        _lastModelSummaryTooltipBounds = card;

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(card.X, card.Y + 2f, card.Width, card.Height), 7f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(130, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        using var bgBrush = new SolidBrush(Color.FromArgb(255, 16, 18, 24));
        using var borderPen = new Pen(Color.FromArgb(145, accent), 1f);
        using (var cardPath = RoundedRectangle(card, 7f))
        {
            graphics.FillPath(bgBrush, cardPath);
            graphics.DrawPath(borderPen, cardPath);
        }

        var tipX = Math.Clamp(targetCenterX, card.X + 9f, card.Right - 9f);
        PointF[] fillTri = [new(tipX - 4f, card.Top + 0.6f), new(tipX + 4f, card.Top + 0.6f), new(tipX, card.Top - 3.6f)];
        graphics.FillPolygon(bgBrush, fillTri);
        graphics.DrawLine(borderPen, tipX - 4f, card.Top, tipX, card.Top - 3.6f);
        graphics.DrawLine(borderPen, tipX, card.Top - 3.6f, tipX + 4f, card.Top);

        using var heroBrush = new SolidBrush(GraphiteHeroText);
        using var primaryBrush = new SolidBrush(GraphitePrimaryText);
        using var mutedBrush = new SolidBrush(GraphiteSecondaryText);
        using var dimBrush = new SolidBrush(GraphiteMutedText);
        using var accentBrush = new SolidBrush(accent);
        using var dividerPen = new Pen(GraphiteDivider, 1f);
        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };

        var innerX = card.X + 10f;
        var innerW = card.Width - 20f;
        graphics.FillEllipse(accentBrush, innerX, card.Y + topPad + (headerH - 5f) / 2f, 5f, 5f);
        var countShareW = Math.Min(innerW * 0.48f, (float)Math.Ceiling(graphics.MeasureString(countShareText, _subtitleFont).Width) + 2f);
        var titleW = Math.Max(40f, innerW - 10f - countShareW - 6f);
        graphics.DrawString(modelName, _metricLabelFont, heroBrush,
            new RectangleF(innerX + 9f, card.Y + topPad, titleW, headerH), trimmed);
        DrawString(graphics, countShareText, _subtitleFont, accentBrush,
            new RectangleF(card.Right - 10f - countShareW, card.Y + topPad, countShareW, headerH), StringAlignment.Far);

        var divY = card.Y + topPad + headerH + 2.5f;
        graphics.DrawLine(dividerPen, innerX, divY, card.Right - 10f, divY);

        var y = card.Y + topPad + headerH + dividerGap;
        foreach (var row in details)
        {
            var labelW = Math.Min(innerW * 0.36f, (float)Math.Ceiling(graphics.MeasureString(row.Label, _subtitleFont).Width) + 4f);
            var valW = Math.Max(40f, innerW - labelW - 6f);
            DrawString(graphics, row.Label, _subtitleFont, mutedBrush,
                new RectangleF(innerX, y, labelW, rowH), StringAlignment.Near);
            if (row.ValueAccent is { } valColor)
            {
                using var valBrush = new SolidBrush(valColor);
                DrawString(graphics, row.Value, _subtitleFont, valBrush,
                    new RectangleF(card.Right - 10f - valW, y, valW, rowH), StringAlignment.Far);
            }
            else
            {
                DrawString(graphics, row.Value, _subtitleFont, primaryBrush,
                    new RectangleF(card.Right - 10f - valW, y, valW, rowH), StringAlignment.Far);
            }
            y += rowH;
        }

        DrawString(graphics, footerHint, _subtitleFont, dimBrush,
            new RectangleF(innerX, y + 1f, innerW, footerH), StringAlignment.Near);
        graphics.SmoothingMode = smoothing;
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
        "red" => Color.FromArgb(224, 122, 140),
        "amber" => Color.FromArgb(229, 162, 60),
        "green" => Color.FromArgb(61, 198, 150),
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
