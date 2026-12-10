using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>Glass dock: ring items, layered-window rendering, overflow chip and its flyout.</summary>
internal sealed partial class BarForm
{
    private UsageBoard _usageBoard = UsageBoard.Empty;
    private readonly Dictionary<string, bool?> _usageProviderActivity = new(StringComparer.Ordinal);
    private HashSet<string>? _activeAntigravityIdentities;
    private HashSet<string> _codexDockVisibleTiers = CodexDockTierFilter.All.ToHashSet(StringComparer.Ordinal);
    private HashSet<string> _antigravityDockVisibleTiers;
    private readonly GlassDockAccountOrder _glassAccountOrder = new();
    private readonly GlassDockMotion _glassMotion = new();
    private string[] _dockBlockOrder;
    private GlassDockPlan? _paintedDockPlan;
    private float _paintedDockWidthDelta;
    internal event Action<string, string?>? DockBlockMoveRequested;
    private readonly Dictionary<string, GlassItem> _glassMotionItems = new(StringComparer.Ordinal);
    private bool _pendingCollapseLayout;
    private HashSet<ProviderKind> _enabledQuotaProviders = Enum.GetValues<ProviderKind>().ToHashSet();
    private readonly bool _explicitQuotaEnablement;
    private int _glassMaxRings = GlassDockLayout.MaxVisibleRings;
    private int? _taskbarFitRingCap;
    private bool _taskbarUltraCompact;
    private ContextMenuStrip? _glassMenu;
    private GlassOverflowPopoverForm? _overflowPopover;
    private string? _overflowQuotaItem;
    private bool _glassExpanded;
    internal int? TaskbarFitRingCap => _taskbarFitRingCap;
    internal bool TaskbarUltraCompact => _taskbarUltraCompact;
    private bool _glassChipHovered;
    private bool _glassRenderQueued;
    private bool _resetLayeredStyle;
    private byte[] _glassFrame = [];
    private byte[] _glassFrameScratch = [];
    private Size _glassFrameSize;
    private Bitmap? _glassBitmap;
    private RectangleF _glassChipBounds;
    /// <summary>When the hover timer (not a click) opened the overflow; a click right after keeps it open.</summary>
    private HashSet<string> _hiddenDockItems = new(StringComparer.Ordinal);
    private string _dockRingWindowMode = DockRingWindowPolicy.Default;
    private Dictionary<string, string> _dockRingProviderWindowModes = new(StringComparer.OrdinalIgnoreCase);
    /// <summary>Raised when the user expands or collapses the overflow, so the state is saved.</summary>
    public event EventHandler<bool>? GlassExpandedChanged;
    /// <summary>Raised when the user changes the global (providerId=null), single-provider, or reset-all ("*") ring window mode.</summary>
    public event EventHandler<(string? ProviderId, string? WindowMode)>? DockRingWindowModeChanged;

    internal string DockRingWindowMode => _dockRingWindowMode;
    internal IReadOnlyDictionary<string, string> DockRingProviderWindowModes => _dockRingProviderWindowModes;

    internal (string EffectiveMode, bool IsOverride) ResolveDockRingMode(string? providerId) =>
        DockRingWindowPolicy.Resolve(_dockRingWindowMode, _dockRingProviderWindowModes, providerId);

    internal void ApplyDockRingWindowSelection(string? providerId, string? mode, bool notify = true)
    {
        if (providerId is null)
        {
            var normalized = DockRingWindowPolicy.NormalizeMode(mode);
            if (string.Equals(_dockRingWindowMode, normalized, StringComparison.Ordinal)) return;
            _dockRingWindowMode = normalized;
        }
        else if (string.Equals(providerId, "*", StringComparison.Ordinal) && mode is null)
        {
            if (_dockRingProviderWindowModes.Count == 0) return;
            _dockRingProviderWindowModes.Clear();
        }
        else
        {
            var key = DockRingWindowPolicy.NormalizeProviderId(providerId);
            if (key.Length == 0) return;
            if (mode is null)
            {
                if (!_dockRingProviderWindowModes.Remove(key)) return;
            }
            else
            {
                var normalized = DockRingWindowPolicy.NormalizeMode(mode);
                if (_dockRingProviderWindowModes.TryGetValue(key, out var existing)
                    && string.Equals(existing, normalized, StringComparison.Ordinal))
                {
                    return;
                }
                _dockRingProviderWindowModes[key] = normalized;
            }
        }

        if (_systemUsagePopover?.Visible == true && _systemAnchorIsLive)
            _systemUsagePopover.UpdateContent(SystemPopoverContent(_systemUsage, _popoverPinned), _text);
        Invalidate();
        if (notify) DockRingWindowModeChanged?.Invoke(this, (providerId, mode));
    }
    private readonly Dictionary<string, Image?> _glassIcons = new(StringComparer.Ordinal);
    private bool GlassLayered => !_renderOnly;

    /// <summary>Raised after every usage-board update so the pace tracker can sample its windows.</summary>
    internal event EventHandler<UsageBoard>? UsageBoardChanged;

    internal void SetUsageBoard(UsageBoard board)
    {
        var previousWidth = CurrentGlassPlan().Width;
        _usageBoard = board ?? UsageBoard.Empty;
        UsageBoardChanged?.Invoke(this, _usageBoard);
        if (CurrentGlassPlan().Width != previousWidth) ApplySnapshotLayout();
        Invalidate();
    }

    internal void SetUsageProviderActivity(string providerId, bool? active) =>
        SetUsageProviderActivities(new Dictionary<string, bool?> { [providerId] = active });

    internal void SetActiveAntigravityIdentities(IReadOnlySet<string>? identities)
    {
        if (identities is null)
        {
            if (_activeAntigravityIdentities is null) return;
            _activeAntigravityIdentities = null;
        }
        else if (_activeAntigravityIdentities is not null && _activeAntigravityIdentities.SetEquals(identities))
        {
            return;
        }
        else
        {
            _activeAntigravityIdentities = new HashSet<string>(identities, StringComparer.Ordinal);
        }
        ApplySnapshotLayout();
        Invalidate();
    }

    internal void SetUsageProviderActivities(
        IReadOnlyDictionary<string, bool?> activities,
        IReadOnlySet<string>? activeAntigravityIdentities = null)
    {
        var changed = false;
        foreach (var (providerId, active) in activities)
        {
            if (_usageProviderActivity.TryGetValue(providerId, out var previous) && (active is null || previous == active)) continue;
            _usageProviderActivity[providerId] = active;
            changed = true;
        }
        if (activeAntigravityIdentities is not null
            && (_activeAntigravityIdentities is null || !_activeAntigravityIdentities.SetEquals(activeAntigravityIdentities)))
        {
            _activeAntigravityIdentities = new HashSet<string>(activeAntigravityIdentities, StringComparer.Ordinal);
            changed = true;
        }
        if (!changed) return;
        ApplySnapshotLayout();
        Invalidate();
    }

    private static int NormalizeGlassMax(int value) =>
        value <= 0 ? GlassDockLayout.MaxVisibleRings : Math.Clamp(value, 1, 8);

    private sealed record GlassItem(
        string Id,
        GlassDockRing Ring,
        string Name,
        Image? Icon,
        QuotaCard? Card,
        QuotaWindow? Window,
        PluginMiniCardView? Plugin,
        Image? Logo = null);

    /// <summary>
    /// Builds one ring per reporting account. A known active Codex account keeps an unknown
    /// ring during a failed quota read; signed-out placeholders do not become phantom accounts.
    /// </summary>
    private IReadOnlyList<GlassItem> BuildGlassItems()
    {
        var items = new List<GlassItem>();
        var cards = _snapshot.Cards.Where(card => _enabledQuotaProviders.Contains(card.Provider)).ToArray();
        var codexCount = cards.Count(card => card.Provider == ProviderKind.Codex && !card.IsService);
        foreach (var card in cards)
        {
            var providerId = card.Provider switch
            {
                ProviderKind.Claude => UsageProviderIds.Claude,
                ProviderKind.Codex => UsageProviderIds.Codex,
                ProviderKind.AiGateway => "zgstokenbar.provider.ai-gateway",
                _ => card.Key,
            };
            var (ringMode, _) = ResolveDockRingMode(providerId);
            var selection = DockRingWindowPolicy.Select(card.Windows, ringMode);
            var window = selection.Primary;
            double? remaining = DockRingWindowPolicy.RemainingOf(window);
            double? secondaryRemaining = DockRingWindowPolicy.RemainingOf(selection.Secondary);
            var balance = card.Balance is { TotalBalance: { } amount } money
                ? UsageFormatting.Money(money.Currency, amount)
                : null;
            var knownAccount = card.HasAccountIdentity || remaining is not null || balance is not null || card.IsService && card.ServiceCount > 0;
            if (!knownAccount) continue;
            window ??= card.Windows.FirstOrDefault() ?? UnknownDockWindow();
            var multi = card.Provider == ProviderKind.Codex && !card.IsService && codexCount > 1;
            var ordinal = multi && int.TryParse(CodexAccountOrdinal(card), out var number) ? number : 0;
            var title = card.Provider == ProviderKind.Codex ? "Codex" : card.DisplayLabel;
            var activityId = card.Provider == ProviderKind.AiGateway ? UsageProviderIds.DeepSeek : providerId;
            var inUse = DockAccountInUse(activityId, card.Active,
                card.Provider != ProviderKind.AiGateway && _activeProviders.Contains(card.Provider));
            var needsAttention = remaining is < 20 || remaining is null && balance is null
                || selection.WeeklyBlocked
                || card.Balance?.TotalBalance is <= 0
                || _snapshot.Health.Any(health => health.Provider == card.Provider && !health.Connected);
            var ring = new GlassDockRing(
                providerId,
                title,
                card.AccountHint ?? card.DisplayLabel,
                ordinal,
                remaining,
                window?.ResetsAt,
                remaining is null ? balance : null,
                string.IsNullOrWhiteSpace(card.Accent) ? "#10a37f" : card.Accent)
            {
                ExpectedRemaining = RingPace(remaining, window),
                SecondaryRemainingPercent = secondaryRemaining,
                PrimaryWindowLabel = window is null ? null : DockRingWindowPolicy.Classify(window),
                SecondaryWindowLabel = selection.Secondary is null ? null : DockRingWindowPolicy.Classify(selection.Secondary),
                WeeklyBlocked = selection.WeeklyBlocked,
                Warn = needsAttention,
                InUse = inUse,
                OverflowOnly = !inUse,
                ProviderOrder = ProviderCatalog.Find(activityId)?.Order ?? int.MaxValue,
                StableId = "card:" + card.Key,
            };
            var name = multi ? GlassAccountName(card, ordinal) : card.DisplayLabel;
            items.Add(new GlassItem("card:" + card.Key, ring, name, ProviderLogo(card.Provider),
                card.Windows.Count == 0 ? card with { Windows = [window ?? UnknownDockWindow()] } : card, window, null));
        }

        AddUsageDockAccounts(items);

        return items;
    }

    /// <summary>Pace tick position for a ring: only with a live remaining figure above zero (not exhausted/locked).</summary>
    private static double? RingPace(double? remaining, QuotaWindow? window) =>
        remaining is > 0 && window is not null ? QuotaDisplayFormatting.ExpectedRemaining(window, DateTimeOffset.UtcNow) : null;

    /// <summary>True when the provider layer flagged any of this provider's accounts (<see cref="UsageAccountSnapshot.Warning"/>).</summary>
    private bool ProviderWarning(string providerId) =>
        _usageBoard.Providers
            .Where(item => string.Equals(item.ProviderId, providerId, StringComparison.Ordinal))
            .SelectMany(item => item.Accounts)
            .Any(account => account.Warning);

    /// <summary>
    /// Projects a usage-board provider (Grok, Cursor, …) onto the same quota card/window shape the
    /// Codex and Claude rings use, so hovering its ring opens the shared per-ring quota popover
    /// scoped to that provider's own account instead of the combined usage board.
    /// </summary>
    /// <summary>
    /// One usage-board account as a quota card. Its key is stable per provider/account, so the pace
    /// tracker (QuotaApplicationContext.ObserveUsagePace) samples the same series the hover reads.
    /// </summary>
    internal static (QuotaCard Card, QuotaWindow Window)? UsageQuotaCard(
        UsageProviderSnapshot provider,
        UsageAccountSnapshot account,
        string title,
        string ringWindowMode = DockRingWindowPolicy.Auto)
    {
        var resolved = UsageQuotaCardWithSelection(provider, account, title, ringWindowMode);
        return resolved is { } r ? (r.Card, r.Window) : null;
    }

    internal static (QuotaCard Card, QuotaWindow Window, UsageWindow? Secondary, bool WeeklyBlocked)? UsageQuotaCardWithSelection(
        UsageProviderSnapshot provider,
        UsageAccountSnapshot account,
        string title,
        string ringWindowMode = DockRingWindowPolicy.Auto)
    {
        var selection = DockRingWindowPolicy.SelectUsage(
            account.Windows,
            ringWindowMode,
            scopeToHighlightedGroup: provider.ProviderId == UsageProviderIds.Antigravity);
        var window = selection.Primary is { UsedPercent: not null, Unlimited: false } chosen
            ? chosen
            : null;
        if (window is null) return null;
        // Every window is listed; ones the provider highlighted (the ring's group) are starred.
        // The pace series is keyed by the provider's own label, never by the star marker.
        QuotaWindow Project(UsageWindow item) => new(
            item.Highlighted ? "★ " + item.Label : item.Label,
            item.UsedPercent, item.ResetsAt, item.Duration ?? TimeSpan.Zero)
        {
            SeriesId = item.Label,
            WindowKind = DockRingWindowPolicy.Classify(item),
        };
        var quotaWindow = Project(window);
        var windows = new List<QuotaWindow> { quotaWindow };
        windows.AddRange(account.Windows.Where(item => !ReferenceEquals(item, window) && !item.Unlimited && item.UsedPercent is not null).Select(Project));
        var card = new QuotaCard(
            "usage:" + provider.ProviderId + ":" + account.AccountId,
            ProviderKind.Claude,
            title,
            account.Plan,
            string.IsNullOrWhiteSpace(provider.Accent) ? "#8b5cf6" : provider.Accent,
            true,
            windows)
        {
            CapturedAt = account.SampledAt,
            Subscription = account.Period,
            // Same masked "a***b@domain" form the Codex rings show.
            AccountHint = string.Equals(account.Label, title, StringComparison.OrdinalIgnoreCase)
                ? null
                : account.Label?.Contains('@') == true ? CodexAccountFormatting.MaskEmail(account.Label) : account.Label,
        };
        return (card, quotaWindow, selection.Secondary, selection.WeeklyBlocked);
    }

    private static string? CodexAccountOrdinal(QuotaCard card)
    {
        if (card.Provider != ProviderKind.Codex) return null;
        var separator = card.Label.IndexOf('·');
        if (separator < 0) return null;
        return card.Label.AsSpan(separator + 1).Trim().ToString();
    }

    private static string GlassAccountName(QuotaCard card, int ordinal)
    {
        var hint = card.AccountHint;
        if (!string.IsNullOrWhiteSpace(hint)
            && !string.Equals(hint, "Codex account", StringComparison.OrdinalIgnoreCase))
        {
            var at = hint.IndexOf('@');
            return at > 0 ? hint[..at] : hint;
        }

        return ordinal > 0 ? "#" + ordinal.ToString(System.Globalization.CultureInfo.InvariantCulture) : card.DisplayLabel;
    }

    private Image? GlassPluginIcon(PluginMiniCardView view)
    {
        if (_pluginIcons.TryGetValue(view.PluginId, out var pluginIcon)) return pluginIcon;
        if (_glassIcons.TryGetValue(view.PluginId, out var cached)) return cached;
        var resource = ProviderIcons.Resource(view.PluginId);
        Image? image = null;
        if (resource is not null)
        {
            try
            {
                image = LoadEmbeddedImage("ZGSTokenBar.App.Assets." + resource);
            }
            catch (Exception error) when (error is InvalidOperationException or ArgumentException or IOException)
            {
                image = null;
            }
        }
        _glassIcons[view.PluginId] = image;
        return image;
    }

    private GlassItem[] CurrentGlassItemsOrdered(out GlassDockRing[] rings)
    {
        var items = BuildGlassItems().Where(IsDockItemVisible).ToArray();
        var interacting = !_renderOnly && (_popoverPinned || _taskbarDragging || _dockBlockDrag is not null
            || _quotaPopover is { Visible: true } || _pluginPopover is { Visible: true }
            || _systemUsagePopover is { Visible: true } || _codexAccountsPopover is { Visible: true }
            || _overflowPopover is { Visible: true, IsClosing: false } || _glassMenu is { Visible: true }
            || IsHandleCreated && ClientRectangle.Contains(PointToClient(Cursor.Position)));
        var order = _glassAccountOrder.Update(items.Select(item => item.Ring).ToArray(), Environment.TickCount64, interacting);
        items = items.Select(item => item with { Ring = item.Ring with { AccountOrder = order[item.Ring.StableId] } }).ToArray();
        rings = items.Select(item => item.Ring).ToArray();
        return items;
    }

    private (GlassDockPlan Plan, IReadOnlyList<GlassItem> Items) CurrentGlassLayout()
    {
        var items = CurrentGlassItemsOrdered(out var rings);
        var showRouter = RouterCard is not null;
        var plan = CollapsedGlassPlan(rings, showRouter);
        if (_glassExpanded)
        {
            plan = plan.OverflowCount > 0
                ? GlassDockLayout.PlanExpanded(rings, _glassMaxRings, HasIntakeCard, showRouter, _dockBlockOrder)
                : GlassDockLayout.Plan(rings, _glassMaxRings, HasIntakeCard, showRouter, _dockBlockOrder);
        }
        var byRing = new Dictionary<GlassDockRing, GlassItem>(ReferenceEqualityComparer.Instance);
        foreach (var item in items) byRing[item.Ring] = item;
        var visible = plan.Visible.Select(ring => byRing[ring]).ToArray();
        return (plan, visible);
    }

    private GlassDockPlan CollapsedGlassPlan(GlassDockRing[] rings, bool showRouter)
    {
        if (_taskbarDocked && _taskbarUltraCompact) return GlassDockLayout.PlanUltraCompact(rings, _dockBlockOrder);
        if (_taskbarDocked && _taskbarFitRingCap is { } cap)
            return GlassDockLayout.PlanWithRingCap(rings, Math.Min(_glassMaxRings, cap), HasIntakeCard, showRouter, _dockBlockOrder);
        return GlassDockLayout.Plan(rings, _glassMaxRings, HasIntakeCard, showRouter, _dockBlockOrder);
    }

    internal bool TryAdaptTaskbarRingCap(int? maxLogicalWidth, int expandHysteresisLogical = 16)
    {
        if (!_taskbarDocked || _glassExpanded || _taskbarDragging) return false;
        int? nextCap = _taskbarFitRingCap;
        var nextUltraCompact = _taskbarUltraCompact;
        if (maxLogicalWidth is null)
        {
            if (_taskbarFitRingCap is null && !_taskbarUltraCompact) return false;
            nextCap = null;
            nextUltraCompact = false;
        }
        else
        {
            _ = CurrentGlassItemsOrdered(out var rings);
            var showRouter = RouterCard is not null;
            var desiredPlan = GlassDockLayout.Plan(rings, _glassMaxRings, HasIntakeCard, showRouter);
            var currentPlan = _taskbarUltraCompact
                ? GlassDockLayout.PlanUltraCompact(rings)
                : _taskbarFitRingCap is { } activeCap
                    ? GlassDockLayout.PlanWithRingCap(rings, Math.Min(_glassMaxRings, activeCap), HasIntakeCard, showRouter)
                    : desiredPlan;
            if (currentPlan.Width > maxLogicalWidth.Value)
            {
                var fitted = GlassDockLayout.FitRingCap(rings, _glassMaxRings, maxLogicalWidth.Value, HasIntakeCard, showRouter);
                if (fitted is >= 0)
                {
                    nextCap = fitted.Value;
                    nextUltraCompact = false;
                }
                else
                {
                    nextCap = 0;
                    nextUltraCompact = true;
                }
            }
            else if (_taskbarUltraCompact || _taskbarFitRingCap is not null)
            {
                var expandBudget = maxLogicalWidth.Value - expandHysteresisLogical;
                if (desiredPlan.Width <= expandBudget)
                {
                    nextCap = null;
                    nextUltraCompact = false;
                }
                else
                {
                    var currentCap = _taskbarUltraCompact ? -1 : _taskbarFitRingCap ?? _glassMaxRings;
                    var ceiling = Math.Min(_glassMaxRings, desiredPlan.Visible.Count) - 1;
                    for (var cap = ceiling; cap > currentCap; cap--)
                    {
                        if (GlassDockLayout.PlanWithRingCap(rings, cap, HasIntakeCard, showRouter).Width <= expandBudget)
                        {
                            nextCap = cap;
                            nextUltraCompact = false;
                            break;
                        }
                    }
                }
            }
            if (nextCap == _taskbarFitRingCap && nextUltraCompact == _taskbarUltraCompact) return false;
        }

        _taskbarFitRingCap = nextCap;
        _taskbarUltraCompact = nextUltraCompact;
        _glassMotion.Reset();
        _pendingCollapseLayout = false;
        var savedOverlayFor = _taskbarRowOverlayFor;
        ApplySnapshotLayout(updatePlacement: false);
        if (_placingTaskbar && _taskbarRowOverlayFor == 0 && savedOverlayFor != 0)
        {
            _taskbarRowOverlayFor = savedOverlayFor;
        }
        return true;
    }

    private GlassDockPlan CurrentGlassPlan() => CurrentGlassLayout().Plan;

    private int GlassCanvasLogicalWidth(int targetWidth)
    {
        if (_renderOnly || !_animationsEnabled || !_glassMotion.HasSnapshot) return targetWidth;
        if (targetWidth < _glassMotion.CurrentWidth - 0.5f)
        {
            _pendingCollapseLayout = true;
            EnsureAnimationTimer();
            return Math.Max(targetWidth, (int)Math.Ceiling(_glassMotion.CurrentWidth));
        }

        return _glassMotion.IsAnimating
            ? Math.Max(targetWidth, (int)Math.Ceiling(_glassMotion.CurrentWidth))
            : targetWidth;
    }

    private void DrawGlassDock(Graphics graphics)
    {
        // The dock is a solid dark card in every theme so rings and labels keep full contrast.
        var light = false;
        var (plan, items) = CurrentGlassLayout();
        var animateDock = !_renderOnly && _animationsEnabled;
        var router = _pluginMiniCards.FirstOrDefault(card => card.PluginId == MiniAreaIds.Router);
        var intake = _pluginMiniCards.FirstOrDefault(card => card.PluginId == MiniAreaIds.Intake);
        var routerHovered = router is not null && _hoverPluginTarget?.Card.PluginId == MiniAreaIds.Router;
        var intakeHovered = intake is not null && _hoverPluginTarget?.Card.PluginId == MiniAreaIds.Intake;
        var systemHovered = _hoverSystemUsage && !_systemAnchorIsLive;
        var rateHovered = _hoverSystemUsage && _systemAnchorIsLive;

        string? hoveredRingKey = null;
        var activeByKey = new Dictionary<string, GlassItem>(items.Count, StringComparer.Ordinal);
        foreach (var item in items)
        {
            var key = GlassDockMotion.KeyOf(item.Ring);
            activeByKey[key] = item;
            _glassMotionItems[key] = item;
            if (hoveredRingKey is null)
            {
                if (item.Card is { } hc && item.Window is { } hw
                    && string.Equals(_hoverQuotaTarget?.Id, WindowKey(hc.Key, hw.Label), StringComparison.Ordinal))
                {
                    hoveredRingKey = key;
                }
                else if (item.Plugin is { } hp
                    && string.Equals(_hoverPluginTarget?.Card.PluginId, hp.PluginId, StringComparison.Ordinal))
                {
                    hoveredRingKey = key;
                }
            }
        }

        var nowTick = Environment.TickCount64;
        var interaction = new GlassDockInteraction(
            hoveredRingKey,
            _glassChipHovered,
            routerHovered,
            intakeHovered,
            systemHovered,
            rateHovered,
            _systemUsage.CpuPercent,
            _systemUsage.MemoryPercent,
            _systemUsage.DiskActivePercent,
            _systemUsage.GpuPercent)
        {
            Network = _systemUsage.CurrentNetworkUtilizationPercent,
        };
        var motion = _glassMotion.Update(plan, nowTick, animateDock, interaction);
        _cardBounds.Clear();
        _taskbarWindowBounds.Clear();
        _taskbarPluginBounds.Clear();
        _taskbarCodexAccountBounds.Clear();
        _glassChipBounds = RectangleF.Empty;
        var width = plan.Width;
        var deltaX = motion.Width - width;
        _paintedDockPlan = plan;
        _paintedDockWidthDelta = deltaX;

        var motionKeys = new HashSet<string>(motion.Rings.Count, StringComparer.Ordinal);
        var visuals = new List<GlassDockItemVisual>(items.Count);
        List<GlassDockItemVisual>? exitingVisuals = null;
        foreach (var motionRing in motion.Rings)
        {
            var key = GlassDockMotion.KeyOf(motionRing.Ring);
            motionKeys.Add(key);
            var bounds = new RectangleF(motionRing.X, motionRing.Y, motionRing.Width, motionRing.Height);
            if (motionRing.Exiting)
            {
                _glassMotionItems.TryGetValue(key, out var cachedItem);
                exitingVisuals ??= new List<GlassDockItemVisual>();
                exitingVisuals.Add(new GlassDockItemVisual(
                    motionRing.Ring,
                    cachedItem?.Icon,
                    cachedItem?.Name ?? motionRing.Ring.AccountLabel,
                    false,
                    bounds,
                    motionRing.Alpha,
                    true,
                    motionRing.HoverAmount,
                    motionRing.DisplayedRemaining));
                continue;
            }

            if (!activeByKey.TryGetValue(key, out var item)) continue;
            var hovered = false;
            if (item.Card is { } card && item.Window is { } window)
            {
                var target = new MiniQuotaTarget(bounds, card, window, null, item.Logo);
                _taskbarWindowBounds.Add(target);
                _cardBounds.Add((bounds, card));
                hovered = string.Equals(_hoverQuotaTarget?.Id, target.Id, StringComparison.Ordinal);
            }
            else if (item.Plugin is { } plugin)
            {
                _taskbarPluginBounds.Add((bounds, plugin));
                hovered = string.Equals(_hoverPluginTarget?.Card.PluginId, plugin.PluginId, StringComparison.Ordinal);
            }
            visuals.Add(new GlassDockItemVisual(
                motionRing.Ring,
                item.Icon,
                item.Name,
                hovered,
                animateDock ? bounds : null,
                motionRing.Alpha,
                false,
                animateDock ? motionRing.HoverAmount : null,
                animateDock ? motionRing.DisplayedRemaining : null));
        }

        if (_glassMotionItems.Count > motionKeys.Count)
        {
            foreach (var staleKey in _glassMotionItems.Keys.Where(key => !motionKeys.Contains(key)).ToArray())
            {
                _glassMotionItems.Remove(staleKey);
            }
        }

        if (motion.ChipBounds is { } chipBounds)
        {
            _glassChipBounds = RectangleF.Inflate(chipBounds, 2, 6);
        }

        if (router is not null && !plan.RouterBounds.IsEmpty) _taskbarPluginBounds.Add((plan.BlockBounds(GlassDockBlockIds.Router, deltaX), router));
        if (intake is not null && !plan.IntakeBounds.IsEmpty) _taskbarPluginBounds.Add((plan.BlockBounds(GlassDockBlockIds.Intake, deltaX), intake));
        var bars = plan.BlockBounds(GlassDockBlockIds.System, deltaX);
        _systemUsageBounds = _showSystemMetrics && !plan.UltraCompact ? RectangleF.Inflate(bars, 4, 3) : RectangleF.Empty;
        var rate = plan.BlockBounds(GlassDockBlockIds.Rate, deltaX);
        _liveMetricsBounds = RectangleF.Inflate(rate, 3, 3);
        var scene = new GlassDockScene(
            light,
            width,
            1f / Math.Max(1f, _scale),
            plan,
            visuals,
            _glassExpanded,
            _glassChipHovered,
            router?.Card,
            routerHovered,
            motion.Cpu,
            motion.Memory,
            motion.Disk,
            motion.Gpu,
            systemHovered,
            _systemUsage.CurrentOutputRate,
            false, // Main tok/s is recorded output; the estimate has its own field in the activity panel.
            rateHovered)
        {
            ItemPainted = GlassItemPainted,
            Network = motion.Network,
            IntakeHovered = intakeHovered,
            IntakeProcessingCount = DisplayedIntakeProcessingCount,
            IntakeServiceConfigured = _intakeServiceConfigured,
            AnimatedWidth = animateDock ? motion.Width : null,
            AnimatedChipBounds = animateDock ? motion.ChipBounds : null,
            ChipAlpha = animateDock ? motion.ChipAlpha : 1f,
            ExitingItems = exitingVisuals,
            ChipHover = animateDock ? motion.ChipHover : null,
            RouterHover = animateDock ? motion.RouterHover : null,
            IntakeHover = animateDock ? motion.IntakeHover : null,
            SystemHover = animateDock ? motion.SystemHover : null,
            RateHover = animateDock ? motion.RateHover : null,
            BlockDropGuideX = _dockBlockDrag?.Drop?.GuideX,
        };
        _glassFailedThisPaint.Clear();
        GlassDockPainter.Draw(graphics, scene, _badgeFont);
        // A ring that painted cleanly this time rejoins (its earlier fault is forgotten).
        _taskbarRenderFailureAreaIds.RemoveWhere(id => id != "bar" && !_glassFailedThisPaint.Contains(id));
        if (animateDock && motion.Animating) EnsureAnimationTimer();
        QueueHoverRecovery();
    }

    /// <summary>One ring's paint result: faults are isolated (traced, ring left blank) and clear on the next good paint.</summary>
    private readonly HashSet<string> _glassFailedThisPaint = new(StringComparer.Ordinal);

    private bool GlassItemPainted(string providerId, Exception? error)
    {
        if (error is null)
        {
            if (_renderFaultForAcceptance?.Invoke(providerId) is { } fault) throw fault;
            return true;
        }

        if (!IsRecoverableRenderException(error)) return false;
        _glassFailedThisPaint.Add(providerId);
        TraceTaskbarRenderFailure(providerId, error);
        return true;
    }

    /// <summary>Expands or collapses the overflow. Only a click changes it; the state persists.</summary>
    private void SetGlassExpanded(bool expanded, bool notify = false)
    {
        if (_glassExpanded == expanded) return;
        _glassExpanded = expanded;
        using var total = PerfTrace.Measure(expanded ? "glass.expand" : "glass.collapse");
        using (PerfTrace.Measure("glass.expand.hide-popovers")) HidePopovers();
        var targetWidth = CurrentGlassPlan().Width;
        var keepsOriginInRow = _overflowReturnSeat is null
            || (_overflowReturnSeat.Value.Location == ScreenBounds.Location && _lastPlacedRow is not null);
        if (keepsOriginInRow && !_renderOnly && _animationsEnabled && _glassMotion.HasSnapshot
            && targetWidth < _glassMotion.CurrentWidth - 0.5f)
        {
            _pendingCollapseLayout = true;
            Invalidate();
            EnsureAnimationTimer();
        }
        else
        {
            _pendingCollapseLayout = false;
            using (PerfTrace.Measure("glass.expand.layout")) ApplySnapshotLayout();
            Invalidate();
            if (!_renderOnly && _animationsEnabled) EnsureAnimationTimer();
        }
        if (notify) GlassExpandedChanged?.Invoke(this, expanded);
        if (PerfTrace.Enabled) BeginInvoke(() => PerfTrace.Note("glass.expand.first-frame-posted"));
    }

    private void QueueGlassRender()
    {
        if (_glassRenderQueued || !IsHandleCreated || IsDisposed) return;
        _glassRenderQueued = true;
        BeginInvoke(RenderGlassLayered);
    }

    /// <summary>
    /// Renders the pill into a per-pixel-alpha bitmap and hands it to UpdateLayeredWindow, so the
    /// rounded edge is anti-aliased against the real backdrop instead of a clipped region colour.
    /// </summary>
    private void RenderGlassLayered()
    {
        _glassRenderQueued = false;
        var size = ClientSize;
        if (!IsHandleCreated || IsDisposed || size.Width <= 0 || size.Height <= 0
            || !float.IsFinite(_scale) || _scale <= 0)
        {
            return;
        }
        using var trace = PerfTrace.Measure("glass.render");
        if (_glassBitmap is null || _glassBitmap.Size != size)
        {
            _glassBitmap?.Dispose();
            _glassBitmap = new Bitmap(size.Width, size.Height, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
        }
        var bitmap = _glassBitmap;
        try
        {
            using (var graphics = Graphics.FromImage(bitmap))
            {
                graphics.Clear(Color.Transparent);
                graphics.ScaleTransform(_scale, _scale);
                DrawGlassDock(graphics);
                _taskbarRenderFailureAreaIds.Remove("bar");
            }
            // Most ticks repaint identical pixels; skipping the HBITMAP/UpdateLayeredWindow round trip
            // for unchanged frames removes the bulk of the bar's idle kernel time.
            if (!CaptureGlassFrame(bitmap)) return;
        }
        catch (Exception exception) when (IsRecoverableRenderException(exception))
        {
            _glassFrameSize = Size.Empty;
            TraceTaskbarRenderFailure("bar", exception);
            return;
        }
        using (PerfTrace.Measure("glass.render.update-layered"))
            if (LayeredWindow.Update(Handle, bitmap, _resetLayeredStyle)) _resetLayeredStyle = false;
            else _glassFrameSize = Size.Empty;
        if (PerfTrace.Enabled)
            PerfTrace.Note($"glass.bounds chip={Rectangle.Round(ScaleRect(_glassChipBounds))} router={Rectangle.Round(ScaleRect(CurrentGlassPlan().RouterBounds))} client={ClientSize}");
    }

    private RectangleF ScaleRect(RectangleF logical) =>
        new(logical.X * _scale, logical.Y * _scale, logical.Width * _scale, logical.Height * _scale);

    /// <summary>Returns true when the rendered frame differs from the last one handed to the window.</summary>
    private bool CaptureGlassFrame(Bitmap bitmap)
    {
        var rectangle = new Rectangle(Point.Empty, bitmap.Size);
        var data = bitmap.LockBits(rectangle, System.Drawing.Imaging.ImageLockMode.ReadOnly,
            System.Drawing.Imaging.PixelFormat.Format32bppArgb);
        try
        {
            var length = Math.Abs(data.Stride) * data.Height;
            if (_glassFrameScratch.Length != length) _glassFrameScratch = new byte[length];
            System.Runtime.InteropServices.Marshal.Copy(data.Scan0, _glassFrameScratch, 0, length);
        }
        finally
        {
            bitmap.UnlockBits(data);
        }
        if (_glassFrameSize == bitmap.Size && _glassFrame.AsSpan().SequenceEqual(_glassFrameScratch)) return false;
        (_glassFrame, _glassFrameScratch) = (_glassFrameScratch, _glassFrame);
        _glassFrameSize = bitmap.Size;
        return true;
    }

    private void ShowGlassMenu(Point location)
    {
        _glassMenu ??= new ContextMenuStrip();
        _glassMenu.Items.Clear();
        AddDockBlockMoveItems(_glassMenu, ToLogical(location));
        _glassMenu.Items.Add(_text.IsChinese ? "刷新" : "Refresh", null, (_, _) => RefreshRequested?.Invoke(this, EventArgs.Empty));
        var strategyItem = new ToolStripMenuItem(
            CodexStrategyPopoverForm.TitleFor(_text),
            null,
            (_, _) => ShowCodexStrategyPopover(pinned: true))
        {
            Enabled = HasCodexStrategy,
        };
        _glassMenu.Items.Add(strategyItem);
        var ringMenu = new ToolStripMenuItem(_text.IsChinese ? "配额环窗口" : "Ring window");
        foreach (var (mode, label) in new[]
        {
            (DockRingWindowPolicy.SevenDay, _text.IsChinese ? "7 天（7d）" : "7-day (7d)"),
            (DockRingWindowPolicy.Auto, _text.IsChinese ? "自动（最紧）" : "Auto (tightest)"),
            (DockRingWindowPolicy.FiveHour, _text.IsChinese ? "5 小时（5h）" : "5-hour (5h)"),
        })
        {
            var chosenMode = mode;
            ringMenu.DropDownItems.Add(new ToolStripMenuItem(label, null, (_, _) => ApplyDockRingWindowSelection(null, chosenMode))
            {
                Checked = string.Equals(_dockRingWindowMode, mode, StringComparison.Ordinal),
            });
        }
        if (_dockRingProviderWindowModes.Count > 0)
        {
            ringMenu.DropDownItems.Add(new ToolStripSeparator());
            ringMenu.DropDownItems.Add(new ToolStripMenuItem(
                _text.IsChinese
                    ? $"清除单工具覆盖（{_dockRingProviderWindowModes.Count}）"
                    : $"Clear per-tool overrides ({_dockRingProviderWindowModes.Count})",
                null,
                (_, _) => ApplyDockRingWindowSelection("*", null)));
        }
        _glassMenu.Items.Add(ringMenu);
        _glassMenu.Items.Add(_text.IsChinese ? "设置" : "Settings", null, (_, _) => SettingsRequested?.Invoke(this, EventArgs.Empty));
        _glassMenu.Items.Add(_text.IsChinese ? "用量面板" : "Usage panel", null, (_, _) => OverviewRequested?.Invoke(this, EventArgs.Empty));
        _glassMenu.Items.Add(_text.IsChinese ? "显示/隐藏项目（设置）…" : "Show/hide items (Settings)…", null, (_, _) => SettingsRequested?.Invoke(this, EventArgs.Empty));
        _glassMenu.Show(this, location);
    }
}
