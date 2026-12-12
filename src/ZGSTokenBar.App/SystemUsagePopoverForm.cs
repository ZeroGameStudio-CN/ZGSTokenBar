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

internal sealed partial class SystemUsagePopoverForm : UiCardPopoverForm
{
    internal const int LogicalBodyWidth = 300;
    internal const int LiveRateBodyWidth = 640;
    internal const int LogicalBodyHeight = 352;
    private const int LiveRateBodyHeight = 258;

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
    private static readonly Color GraphiteSecondaryText = Color.FromArgb(162, 172, 190);
    private static readonly Color GraphiteMutedText = Color.FromArgb(130, 140, 160);
    private static readonly Color TopSpeedAccent = Color.FromArgb(124, 232, 192);
    private static readonly Color RecordedAccent = Color.FromArgb(91, 212, 170);
    private static readonly Color EstimateAccent = Color.FromArgb(232, 185, 92);
    private static readonly Color ReceiveAccent = Color.FromArgb(103, 184, 247);
    private static readonly Color SendAccent = Color.FromArgb(167, 150, 248);
    private static readonly Image OpenAiLogo = BarForm.LoadEmbeddedImage("ZGSTokenBar.App.Assets.openai-official-ios-icon.png");
    private readonly AlignedStringFormats _textFormats = new();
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
    private readonly record struct ModelHoverTarget(RectangleF Bounds, ConversationModelBucket? Bucket, Color Accent);
    private PointF? _modelHoverPoint;
    private ModelHoverTarget? _modelHover;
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
    private string? _preferredProviderId;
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
    internal event EventHandler<TokenBreakdownPeriod>? BreakdownPeriodChanged;
    internal event EventHandler<TokenActivityGrain>? ActivityGrainChanged;
    internal event EventHandler<string?>? SelectedProviderChanged;
    private const int MaximumSessionRows = 10;
    private const int MaximumRecentSessionRows = 30;
    private const int WheelDeltaPerSessionRow = 40;
    private const int SessionRowHeight = 37;
    private const int SessionHeaderHeight = 30;
    private const int SessionHeaderWithModelStripHeight = 51;
    private NativeText _text = NativeText.For("zh-CN");

    public SystemUsagePopoverForm() : base(LogicalBodyWidth / 2f)
    {
        ConfigureCardWindow(_text.SystemUsageTitle);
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
        if (content.LiveRates)
        {
            var resolvedScope = _preferredProviderId is not null
                && AvailableScopeProviders().Any(p => string.Equals(p.ProviderId, _preferredProviderId, StringComparison.Ordinal))
                    ? _preferredProviderId
                    : null;
            if (!string.Equals(_selectedProviderId, resolvedScope, StringComparison.Ordinal))
            {
                _selectedProviderId = resolvedScope;
                _hasModelFilter = false;
                _selectedModelFilter = null;
                _sessionScrollIndex = 0;
                _sessionWheelRemainder = 0;
            }
            if (snapshot.CurrentOutputRate is not > 0 || snapshot.CurrentLiveRate?.ProviderRates is not { Count: > 0 })
            {
                _rateBreakdownHitTargets.Clear();
                _hoverRateBreakdownLabel = null;
                _hoverRateBreakdownTargetBounds = RectangleF.Empty;
            }
        }
        else
        {
            // Keep _preferredProviderId, _breakdownPeriod, and _grainOverride intact when the
            // shared popover temporarily displays CPU/RAM/Disk/GPU metrics.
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

    internal void SetBreakdownPeriod(TokenBreakdownPeriod period)
    {
        if (_breakdownPeriod == period) return;
        _breakdownPeriod = period;
        if (_content?.LiveRates == true)
        {
            SyncDynamicPopoverSize();
            RebuildBreakdownHitTargets();
            Invalidate();
        }
    }

    internal void SetActivityGrain(TokenActivityGrain grain)
    {
        if (_grainOverride == grain) return;
        _grainOverride = grain;
        if (_content?.LiveRates == true) Invalidate();
    }

    internal void SetSelectedProvider(string? providerId)
    {
        var normalized = UsagePopoverPreferences.NormalizeSelectedProvider(providerId);
        var nextPreferred = normalized.Length == 0 ? null : normalized;
        if (string.Equals(_preferredProviderId, nextPreferred, StringComparison.Ordinal)) return;
        _preferredProviderId = nextPreferred;
        if (_content?.LiveRates == true)
        {
            var resolved = _preferredProviderId is not null
                && AvailableScopeProviders().Any(p => string.Equals(p.ProviderId, _preferredProviderId, StringComparison.Ordinal))
                    ? _preferredProviderId
                    : null;
            if (!string.Equals(_selectedProviderId, resolved, StringComparison.Ordinal))
            {
                _selectedProviderId = resolved;
                _hasModelFilter = false;
                _selectedModelFilter = null;
                _sessionScrollIndex = 0;
                _sessionWheelRemainder = 0;
                ClearModelHover();
                SyncDynamicPopoverSize();
                RebuildSessions();
                RebuildBreakdownHitTargets();
                RebuildRateBreakdownBarHitTargets();
            }
            Invalidate();
        }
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

    internal bool HoverModelSummaryVisibleForAcceptance => _modelHover is not null;

    internal bool HoverModelOverviewVisibleForAcceptance => _modelHover is { Bucket: null };

    internal string? HoverModelDetailKeyForAcceptance =>
        _modelHover?.Bucket is { } bucket ? bucket.Model ?? string.Empty : null;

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
        var wasVisible = BeginShow(animateEntrance);
        if (!wasVisible) ResetSessionInteractionState();
        UpdateContent(content, text);
        UiScale = Math.Max(1, scale);

        ShowAtAnchor(owner, anchorScreen, wasVisible);
    }

    internal Bitmap RenderForTest(
        SystemUsagePopoverContent content,
        NativeText text,
        QuotaBackgroundTheme theme,
        int dpi)
    {
        UpdateContent(content, text);
        BackgroundTheme = theme;
        BackColor = content.LiveRates ? GraphitePopoverSurface : UiTokens.CardSurface;
        UiScale = Math.Max(1, dpi / 96f);
        TailSide = PopoverTailSide.Bottom;
        TailOffset = _logicalBodyWidth / 2f;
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

    private void ClearModelHover()
    {
        _modelHoverPoint = null;
        _modelHover = null;
    }

    private ModelHoverTarget? ResolveModelHover(PointF? logicalPoint)
    {
        if (logicalPoint is not { } point || !_sessionsVisible || _modelSummary.TotalSessions == 0
            || _dragActive || _scrollbarDragging) return null;
        var accent = _selectedProviderId is { } scopeId ? ProviderAccent(scopeId) : RecordedAccent;
        if (_modelSummaryBadgeBounds.Contains(point))
            return new(_modelSummaryBadgeBounds, null, accent);
        foreach (var chip in _modelChipTargets)
        {
            if (!chip.Bounds.Contains(point)) continue;
            if (chip.Bucket?.Model is { } model) accent = ModelIdentityColors.Model(model);
            return new(chip.Bounds, chip.Bucket, accent);
        }
        return null;
    }

    public void HidePopover()
    {
        CancelScrollbarDrag();
        ClearModelHover();
        HideWithMotion();
    }

    protected override void DrawPopover(Graphics graphics, RectangleF body)
    {
        var liveRates = _content?.LiveRates == true;
        PaintCardSurface(graphics, body, liveRates ? GraphitePopoverSurface : UiTokens.CardSurface,
            liveRates ? GraphitePopoverBorder : UiTokens.Hairline);
        if (liveRates)
        {
            using var topSheen = new Pen(GraphiteTopSpecular, 1f);
            graphics.DrawLine(topSheen, body.X + UiTokens.RadiusPanel, body.Y + 0.6f, body.Right - UiTokens.RadiusPanel, body.Y + 0.6f);
        }
        DrawContent(graphics, body);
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
            UiPaint.Text(graphics, Text, _titleFont, heroBrush,
                new RectangleF(body.X + 24, body.Y + 9, titleW, 17), StringAlignment.Near);
            var pinLabel = _text.SystemUsagePopoverSubtitle(content.Pinned);
            var pinTextW = Math.Min(104f, (float)Math.Ceiling(graphics.MeasureString(pinLabel, _subtitleFont).Width) + 2f);
            var pinTextX = body.Right - 14f - pinTextW;
            DrawScopePills(graphics, body, body.X + 24f + titleW + 8f, pinTextX - 18f, heroBrush, muted, dimBrush);
            UiIcons.Pin(graphics, new RectangleF(pinTextX - 12f, body.Y + 13f, 9f, 9f),
                content.Pinned ? GraphitePrimaryText : GraphiteMutedText);
            UiPaint.Text(graphics, pinLabel, _subtitleFont, content.Pinned ? primary : dimBrush,
                new RectangleF(pinTextX, body.Y + 11f, pinTextW, 13f), StringAlignment.Far);
            graphics.DrawLine(divider, body.X + 12f, body.Y + 33f, body.Right - 12f, body.Y + 33f);

            DrawLiveRates(graphics, body, content.Snapshot, primary, muted);
            return;
        }
        else
        {
            _scopePillTargets.Clear();
            UiPaint.Text(graphics, Text, _titleFont, primary,
                new RectangleF(body.X + 16, body.Y + 12, 120, 18), StringAlignment.Near);
        }
        UiPaint.Text(graphics, _text.SystemUsagePopoverSubtitle(content.Pinned), _subtitleFont, muted,
            new RectangleF(body.Right - 96, body.Y + 15, 80, 14), StringAlignment.Far);

        for (var index = 0; index < _metrics.Length; index++)
        {
            DrawMetricRow(graphics,
                new RectangleF(body.X + 16, body.Y + 40 + index * 40, body.Width - 32, 36),
                _metrics[index], primary, muted);
        }

        graphics.DrawLine(divider, body.X + 16, body.Y + 204, body.Right - 16, body.Y + 204);
        UiPaint.Text(graphics, _text.SystemUsageTopProcesses, _subtitleFont, muted,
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
            UiPaint.Text(graphics, _text.SystemUsageTopProcessesUnavailable, _detailFont, muted,
                emptyBounds, StringAlignment.Center);
        }
        else
        {
            for (var index = 0; index < _processes.Length; index++)
            {
                var rowY = body.Y + 236 + index * 18;
                if (index > 0) graphics.DrawLine(divider, body.X + 16, rowY - 1, body.Right - 16, rowY - 1);
                DrawProcessRow(graphics, body, rowY, _processes[index], primary, muted);
            }
        }

        UiPaint.Text(graphics, _capturedAt, _subtitleFont, muted,
            new RectangleF(body.X + 16, body.Bottom - 18, body.Width - 32, 12), StringAlignment.Near);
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
        UiPaint.Text(graphics, metric.Label, _metricLabelFont, primary,
            new RectangleF(bounds.X, bounds.Y, 44, 14), StringAlignment.Near);
        UiPaint.Text(graphics, metric.Value, _metricValueFont, valueBrush,
            new RectangleF(bounds.Right - 44, bounds.Y - 1, 44, 16), StringAlignment.Far);

        UiPaint.ProgressBar(graphics, new RectangleF(bounds.X + 44, bounds.Y + 6, bounds.Width - 96, 3),
            metric.Percent / 100, color, UiPalette.Slate500.WithAlpha(48));
        UiPaint.Text(graphics, metric.Detail, _subtitleFont, muted,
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
        UiPaint.Text(graphics, process.Name, _detailFont, primary,
            new RectangleF(body.X + 16, y, nameWidth, 15), StringAlignment.Near);
        if (countWidth > 0)
        {
            var nameEnd = Math.Min(nameWidth, graphics.MeasureString(process.Name, _detailFont).Width);
            UiPaint.Text(graphics, process.Count, _subtitleFont, muted,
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
        UiPaint.Text(graphics, cpu, font, brush,
            new RectangleF(body.X + 146, y, 34, 15), StringAlignment.Far);
        UiPaint.Text(graphics, memory, font, brush,
            new RectangleF(body.X + 184, y, 62, 15), StringAlignment.Far);
        UiPaint.Text(graphics, gpu, font, brush,
            new RectangleF(body.X + 250, y, 34, 15), StringAlignment.Far);
    }

    protected override SizeF LogicalBodySize => new(_logicalBodyWidth, _logicalBodyHeight);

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

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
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
