using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed record QuotaPopoverContent(
    QuotaCard Card,
    QuotaWindow Window,
    DateTimeOffset? WeeklyBlockResetAt,
    DateTimeOffset CapturedAt,
    QuotaPaceEstimate? Pace,
    bool Pinned,
    AiGatewayUsageSummary? AiGatewayUsage = null,
    CodexQuotaTokenSummary? CodexQuotaTokens = null,
    CodexResetCards? ResetCards = null,
    bool CanOpenCodexStrategy = false,
    string? RingProviderId = null,
    string? EffectiveRingWindowMode = null,
    bool HasProviderRingOverride = false,
    ZGSTokenBar.PluginSdk.CodexResetReading? PreviousReset = null);

/// <summary>
/// Codex reset cards (重置卡) of one account: the count from the usage response's
/// <c>rate_limit_reset_credits.available_count</c> (or Cockpit's <c>reset_credits_available</c>)
/// and the earliest known card expiry.
/// </summary>
internal sealed record CodexResetCards(int Count, int? Applicable, DateTimeOffset? NextExpiry);

internal sealed partial class QuotaPopoverForm : UiCardPopoverForm
{
    internal const int LogicalBodyWidth = 240;
    internal const int LogicalBodyHeight = 144;
    internal const int LogicalQuotaBodyHeight = 124;
    internal const int LogicalCodexTokenBodyHeight = 156;
    /// <summary>One card layout for every provider's quota ring (Codex, Claude, Grok, …).</summary>
    internal const int LogicalUnifiedQuotaBodyHeight = 184;
    internal const int LogicalSub2ApiQuotaBodyHeight = 164;
    internal const int LogicalSub2ApiAccountAvailabilityBodyHeight = 164;
    private const int AccountAvailabilityFirstRowY = 76;
    private const int AccountAvailabilityRowHeight = 18;

    private readonly Font _titleFont = new("Segoe UI", 10.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _subtitleFont = new("Segoe UI", 8f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _statusFont = new("Segoe UI", 7f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _valueFont = new("Segoe UI", 16.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _metricFont = new("Segoe UI", 9.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _detailFont = new("Segoe UI Semibold", 10f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _cardTitleFont = new("Segoe UI", 12.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _cardChipFont = new("Segoe UI", 8.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _cardHeroFont = new("Segoe UI", 25f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _cardRowFont = new("Segoe UI", 10.5f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _cardRowStrongFont = new("Segoe UI Semibold", 10.5f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _cardSmallFont = new("Segoe UI", 9f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly AlignedStringFormats _textFormats = new();
    private readonly System.Windows.Forms.Timer _clockTimer = new() { Interval = 30_000 };
    private QuotaPopoverContent? _content;
    private NativeText _text = NativeText.For("zh-CN");
    private Image? _providerLogo;
    private Image? _resetClockIcon;
    private DateTimeOffset? _renderNow;
    private RectangleF _strategyButtonBounds;
    private bool _strategyButtonHovered;
    private RectangleF _windowChipBounds;
    private bool _windowChipHovered;
    private readonly List<(RectangleF Bounds, string WindowKind)> _windowRowTargets = [];
    private int _hoveredWindowRowIndex = -1;
    public event EventHandler? CodexStrategyRequested;
    public event EventHandler<(string ProviderId, string? Mode)>? RingWindowSelected;

    internal RectangleF WindowChipBoundsForAcceptance => _windowChipBounds;
    internal IReadOnlyList<(RectangleF Bounds, string WindowKind)> WindowRowTargetsForAcceptance => _windowRowTargets;

    private (string Label, string Value, string Detail)? QuotaTokenUsage =>
        _content is { Card: { Provider: ProviderKind.Codex, IsService: false } } content
            ? _text.CodexQuotaTokenUsage(content.CodexQuotaTokens)
            : null;

    private int ContentBodyHeight
    {
        get
        {
            if (_content is not { } content) return LogicalQuotaBodyHeight;
            if (!content.Card.IsService) return UnifiedBodyHeight(content);
            if (Sub2ApiServicePresentation.IsSub2ApiService(content.Card))
            {
                var presentation = Sub2ApiServicePresentation.Resolve(
                    content.Card,
                    _renderNow ?? content.CapturedAt);
                return presentation.Kind switch
                {
                    Sub2ApiServicePresentationKind.CompleteAvailability
                        when presentation.Availability is { Accounts: { } accounts } =>
                        AccountAvailabilityBodyHeight(accounts.Count, includeProgressRail: true),
                    Sub2ApiServicePresentationKind.PartialAvailability
                        or Sub2ApiServicePresentationKind.KnownNoneAvailability
                        when presentation.Availability is { Accounts: { } accounts } =>
                        AccountAvailabilityBodyHeight(accounts.Count),
                    Sub2ApiServicePresentationKind.LegacyAggregateQuota => LogicalSub2ApiQuotaBodyHeight,
                    _ => LogicalBodyHeight,
                };
            }

            return content.Card.Sub2ApiAccountAvailability is { } availability
                && Sub2ApiAccountAvailabilityFormatting.IsRenderable(availability)
                    ? AccountAvailabilityBodyHeight(availability.Accounts!.Count)
                    : content.Card.Sub2ApiQuota is { } quota
                    && Sub2ApiQuotaFormatting.PreferredWindow(quota) is not null
                        ? LogicalSub2ApiQuotaBodyHeight
                        : LogicalBodyHeight;
        }
    }

    private const int DetailRowHeight = 18;
    private const int ResetHistoryHeight = 18;
    internal const int MetricRowHeight = 20;
    private const int DetailSectionPadding = 6;
    private const int StrategyActionRowHeight = 24;

    /// <summary>Shared quota card height: the fixed core plus one row per detail (windows, credits, subscription).</summary>
    internal static int UnifiedBodyHeight(QuotaPopoverContent content)
    {
        var rows = DetailRowCount(content);
        return LogicalUnifiedQuotaBodyHeight
            - MissingMetricHeight(content)
            + (content.PreviousReset is null ? 0 : ResetHistoryHeight)
            + (rows == 0 ? 0 : rows * DetailRowHeight + DetailSectionPadding)
            + (content.CanOpenCodexStrategy ? StrategyActionRowHeight : 0);
    }

    /// <summary>Height of the note under the token row; every provider without one closes the gap the same way.</summary>
    internal const int TokenNoteHeight = 17;

    /// <summary>The token row carries a note only with a recorded Codex token observation.</summary>
    internal static bool HasTokenNote(QuotaPopoverContent content) =>
        content.Card is { Provider: ProviderKind.Codex, IsService: false }
        && content.CodexQuotaTokens is { HasCurrentObservation: true, CurrentObservedTokens: >= 0 };

    private static int MissingMetricHeight(QuotaPopoverContent content) =>
        (content.Pace is null ? MetricRowHeight : 0) + (HasTokenNote(content) ? 0 : MetricRowHeight + TokenNoteHeight);

    /// <summary>Windows listed under the hero: every window when there is more than one (each with its reset).</summary>
    internal static IReadOnlyList<QuotaWindow> DetailWindows(QuotaCard card) =>
        card.Windows.Count >= 2 ? card.Windows.Take(6).ToArray() : [];

    private static int DetailRowCount(QuotaPopoverContent content) =>
        DetailWindows(content.Card).Count
        + (content.Card.Provider == ProviderKind.Codex && content.Card.Credits is not null ? 1 : 0)
        + (content.Card.Provider == ProviderKind.Codex && content.ResetCards is not null ? 1 : 0)
        + (content.Card.Subscription?.End is null ? 0 : 1);

    internal static int AccountAvailabilityBodyHeight(
        int accountCount,
        bool includeProgressRail = false)
    {
        var count = Math.Clamp(accountCount, 1, 64);
        var columns = AccountAvailabilityColumnCount(count);
        var rows = (count + columns - 1) / columns;
        var progressRailHeight = includeProgressRail ? 14 : 0;
        return Math.Max(
            LogicalSub2ApiAccountAvailabilityBodyHeight,
            128 + rows * AccountAvailabilityRowHeight + progressRailHeight);
    }

    internal static int AccountAvailabilityColumnCount(int accountCount) => accountCount switch
    {
        <= 2 => 1,
        <= 8 => 2,
        <= 18 => 3,
        _ => 4,
    };

    public QuotaPopoverForm() : base(LogicalBodyWidth / 2f)
    {
        _clockTimer.Tick += (_, _) => Invalidate();
        ConfigureCardWindow(_text.QuotaDetailsTitle);
    }

    public void ShowFor(
        BarForm owner,
        Rectangle anchorScreen,
        QuotaPopoverContent content,
        NativeText text,
        Image providerLogo,
        Image resetClockIcon,
        float scale,
        bool animateEntrance)
    {
        var wasVisible = BeginShow(animateEntrance);
        _content = content;
        _text = text;
        Text = _text.QuotaDetailsTitle;
        _providerLogo = providerLogo;
        _resetClockIcon = resetClockIcon;
        UiScale = Math.Max(1, scale);
        _strategyButtonHovered = false;
        _windowChipHovered = false;
        _hoveredWindowRowIndex = -1;
        Cursor = Cursors.Default;

        ShowAtAnchor(owner, anchorScreen, wasVisible);
        _clockTimer.Start();
    }

    internal Bitmap RenderForTest(
        QuotaPopoverContent content,
        NativeText text,
        Image providerLogo,
        Image resetClockIcon,
        int dpi,
        DateTimeOffset now)
    {
        _content = content;
        _text = text;
        _providerLogo = providerLogo;
        _resetClockIcon = resetClockIcon;
        UiScale = Math.Max(1, dpi / 96f);
        TailSide = PopoverTailSide.Bottom;
        TailOffset = LogicalBodyWidth / 2f;
        _renderNow = now;
        ClientSize = new Size(
            Scale(LogicalBodyWidth),
            Scale(ContentBodyHeight + LogicalTailSize));
        CreateControl();
        UpdateWindowRegion();

        var bitmap = new Bitmap(
            ClientSize.Width,
            ClientSize.Height,
            System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
        DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        return bitmap;
    }

    public void HidePopover()
    {
        _clockTimer.Stop();
        HideWithMotion();
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var logical = new PointF(e.X / Math.Max(1f, UiScale), e.Y / Math.Max(1f, UiScale));
        var strategyHovered = !_strategyButtonBounds.IsEmpty && _strategyButtonBounds.Contains(logical);
        var chipHovered = !strategyHovered && !_windowChipBounds.IsEmpty && _windowChipBounds.Contains(logical);
        var rowIndex = -1;
        if (!strategyHovered && !chipHovered)
        {
            for (var i = 0; i < _windowRowTargets.Count; i++)
            {
                if (_windowRowTargets[i].Bounds.Contains(logical))
                {
                    rowIndex = i;
                    break;
                }
            }
        }
        if (strategyHovered != _strategyButtonHovered
            || chipHovered != _windowChipHovered
            || rowIndex != _hoveredWindowRowIndex)
        {
            _strategyButtonHovered = strategyHovered;
            _windowChipHovered = chipHovered;
            _hoveredWindowRowIndex = rowIndex;
            Cursor = strategyHovered || chipHovered || rowIndex >= 0 ? Cursors.Hand : Cursors.Default;
            Invalidate();
        }
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (_strategyButtonHovered || _windowChipHovered || _hoveredWindowRowIndex >= 0)
        {
            _strategyButtonHovered = false;
            _windowChipHovered = false;
            _hoveredWindowRowIndex = -1;
            Cursor = Cursors.Default;
            Invalidate();
        }
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        if (e.Button != MouseButtons.Left) return;
        ActivateAtLogicalPoint(new PointF(e.X / Math.Max(1f, UiScale), e.Y / Math.Max(1f, UiScale)));
    }

    internal bool ActivateAtLogicalPoint(PointF logical)
    {
        if (!_strategyButtonBounds.IsEmpty && _strategyButtonBounds.Contains(logical))
        {
            CodexStrategyRequested?.Invoke(this, EventArgs.Empty);
            return true;
        }
        if (_content is { RingProviderId: { Length: > 0 } providerId } content)
        {
            if (!_windowChipBounds.IsEmpty && _windowChipBounds.Contains(logical))
            {
                var next = DockRingWindowPolicy.NextModeForDisplayed(
                    content.EffectiveRingWindowMode,
                    DockRingWindowPolicy.Classify(content.Window));
                RingWindowSelected?.Invoke(this, (providerId, next));
                return true;
            }
            for (var i = 0; i < _windowRowTargets.Count; i++)
            {
                var target = _windowRowTargets[i];
                if (!target.Bounds.Contains(logical)) continue;
                var next = content.HasProviderRingOverride
                    && string.Equals(content.EffectiveRingWindowMode, target.WindowKind, StringComparison.Ordinal)
                        ? null
                        : target.WindowKind;
                RingWindowSelected?.Invoke(this, (providerId, next));
                return true;
            }
        }
        return false;
    }

    protected override void DrawPopover(Graphics graphics, RectangleF body)
    {
        PaintCardSurface(graphics, body);
        if (_content is not { } content || _providerLogo is null || _resetClockIcon is null)
        {
            _strategyButtonBounds = RectangleF.Empty;
            _windowChipBounds = RectangleF.Empty;
            _windowRowTargets.Clear();
            return;
        }

        if (content.Card.IsService)
        {
            _strategyButtonBounds = RectangleF.Empty;
            _windowChipBounds = RectangleF.Empty;
            _windowRowTargets.Clear();
            DrawServiceContent(graphics, body, content);
            return;
        }

        DrawQuotaCard(graphics, body, content);
    }

    internal static Color CardSurface => UiTokens.CardSurface;
    private static readonly Color CardTitle = Color.FromArgb(243, 245, 249);
    private static readonly Color CardValue = UiPalette.Slate200;
    private static readonly Color CardMuted = Color.FromArgb(148, 157, 176);
    private static readonly Color CardDim = Color.FromArgb(100, 110, 130);
    private static readonly Color CardTeal = UiPalette.Teal300;
    private static readonly Color CardHairline = Color.FromArgb(22, 255, 255, 255);

    internal static string AccountSubtitle(QuotaCard card, NativeText text)
    {
        var badge = string.IsNullOrWhiteSpace(card.Badge) ? text.LiveQuota : card.Badge!;
        var accountHint = card.AccountHint;
        return !HasAccountHint(card)
            ? badge
            : $"{badge} · {accountHint}";
    }

    internal static string? PlanBadgeLabel(QuotaCard card) =>
        card.Provider == ProviderKind.Codex && !string.IsNullOrWhiteSpace(card.Badge)
            ? PlanBadgePresentation.Label(card.Badge)
            : null;

    private static bool HasAccountHint(QuotaCard card) =>
        !string.IsNullOrWhiteSpace(card.AccountHint)
        && !string.Equals(card.AccountHint, "Codex account", StringComparison.OrdinalIgnoreCase);

    /// <summary>Official icon clipped to a circle, as on the dock rings.</summary>
    private static void DrawLogo(Graphics graphics, Image logo, RectangleF bounds)
    {
        var state = graphics.Save();
        using var clip = new GraphicsPath();
        clip.AddEllipse(bounds);
        graphics.SetClip(clip, CombineMode.Intersect);
        graphics.DrawImage(logo, bounds);
        graphics.Restore(state);
    }

    protected override SizeF LogicalBodySize => new(LogicalBodyWidth, ContentBodyHeight);

    private static string FormatPercent(double remaining) => PercentFormat.Remaining(remaining);

    private static GraphicsPath RoundedRectangle(RectangleF bounds, float radius) => UiPaint.RoundedPath(bounds, radius);

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _clockTimer.Stop();
            _clockTimer.Dispose();
            _titleFont.Dispose();
            _subtitleFont.Dispose();
            _statusFont.Dispose();
            _valueFont.Dispose();
            _metricFont.Dispose();
            _detailFont.Dispose();
            _cardTitleFont.Dispose();
            _cardChipFont.Dispose();
            _cardHeroFont.Dispose();
            _cardRowFont.Dispose();
            _cardRowStrongFont.Dispose();
            _cardSmallFont.Dispose();
            _textFormats.Dispose();
        }
        base.Dispose(disposing);
    }
}
