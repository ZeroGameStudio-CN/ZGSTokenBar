using System.Drawing;

namespace ZGSTokenBar.Core;

public sealed record GlassDockRing(
    string ProviderId,
    string Title,
    string AccountLabel,
    int AccountNumber,
    double? RemainingPercent,
    DateTimeOffset? ResetsAt,
    string? BalanceText,
    string Accent)
{
    /// <summary>The provider flagged another quota group than the shown one as nearly exhausted
    /// (Antigravity). Kept in the model; the ring itself does not draw it.</summary>
    public bool Warn { get; init; }

    /// <summary>A known unused account stays reachable through +N without taking a collapsed slot.</summary>
    public bool OverflowOnly { get; init; }

    /// <summary>An observed active account takes precedence over passive quota readings.</summary>
    public bool InUse { get; init; }

    public int ProviderOrder { get; init; }
    public int AccountOrder { get; init; }
    public string StableId { get; init; } = "";

    /// <summary>
    /// Where remaining would be under even use of the ring's window (100 − elapsed share), drawn
    /// as a thin pace tick on the ring; null without a reset time and duration, or after the reset.
    /// </summary>
    public double? ExpectedRemaining { get; init; }

    /// <summary>Complementary quota window remaining % (e.g. 7d when outer ring shows 5h) drawn as a concentric inner arc.</summary>
    public double? SecondaryRemainingPercent { get; init; }

    /// <summary>Short label of the primary ring window ("5h" / "7d") when classified.</summary>
    public string? PrimaryWindowLabel { get; init; }

    /// <summary>Short label of the secondary inner ring window ("5h" / "7d") when present.</summary>
    public string? SecondaryWindowLabel { get; init; }

    /// <summary>True when viewing 5h while the complementary 7d window is exhausted.</summary>
    public bool WeeklyBlocked { get; init; }
}

/// <summary>A dock slot: a ring or the +N/collapse chip.</summary>
public readonly record struct GlassDockSlot(Rectangle Bounds, bool Chip);

public static class GlassDockBlockIds
{
    public const string Accounts = "accounts";
    public const string Router = "router";
    public const string Intake = "intake";
    public const string System = "system";
    public const string Rate = "rate";

    public static IReadOnlyList<string> DefaultOrder { get; } =
        Array.AsReadOnly(new[] { Accounts, Router, Intake, System, Rate });

    public static string[] Normalize(IEnumerable<string>? order) => (order ?? [])
        .Where(DefaultOrder.Contains)
        .Concat(DefaultOrder)
        .Distinct(StringComparer.Ordinal)
        .ToArray();
}

public readonly record struct GlassDockBlock(string Id, Rectangle Bounds, bool FollowsAccounts)
{
    public RectangleF AtWidth(float widthDelta) =>
        new(Bounds.X + (FollowsAccounts ? widthDelta : 0), Bounds.Y,
            Id == GlassDockBlockIds.Accounts ? Math.Max(0, Bounds.Width + widthDelta) : Bounds.Width,
            Bounds.Height);
}

public sealed record GlassDockPlan(
    IReadOnlyList<GlassDockRing> Visible,
    int OverflowCount,
    bool OverflowUrgent,
    int Width,
    int Height,
    IReadOnlyList<GlassDockSlot> Slots)
{
    public Rectangle RouterBounds { get; init; }
    public Rectangle IntakeBounds { get; init; }
    public bool UltraCompact { get; init; }
    public IReadOnlyList<GlassDockBlock> Blocks { get; init; } = [];
    public float? DividerX { get; init; }
    public bool DividerFollowsAccounts { get; init; }

    public RectangleF BlockBounds(string id, float widthDelta = 0)
    {
        foreach (var block in Blocks)
        {
            if (block.Id == id) return block.AtWidth(widthDelta);
        }
        return RectangleF.Empty;
    }
}

public sealed record GlassDockAccountLine(
    string Label,
    double? RemainingPercent,
    string Detail,
    string? BalanceText);

public sealed record GlassDockProviderGroup(
    string ProviderId,
    string Title,
    string Accent,
    IReadOnlyList<GlassDockAccountLine> Accounts);

/// <summary>
/// Bounded taskbar pill. The collapsed width shrinks to the rings that report usage and is
/// capped at <see cref="Width"/>; only an explicit +N expansion widens it temporarily.
/// </summary>
public static class GlassDockLayout
{
    public const int Height = 44;
    public const int Corner = 18;
    public const int MaxVisibleRings = 8;
    internal const int LegacyDefaultMaxVisibleRings = 4;
    public const int RingSize = 32;
    public const int ItemWidth = 32;
    // Room for the corner % chip of a neighbour showing 100% plus its index badge.
    public const int RingGap = 4;
    public const int PadLeft = 5;
    public const int PadRight = 7;
    public const int ChipWidth = 22;
    public const int ChipGap = 3;
    public const int DividerGap = 9;
    public const int MonitorSize = 22;
    public const int ModuleGap = 4;
    public const int MetricCount = 5;
    public const int MetricsWidth = MetricCount * 7;
    /// <summary>Narrow column: the widest rate ("88.8K") with "tok/s" under it.</summary>
    public const int RateWidth = 32;
    private const int MetricsClusterWidth = MetricsWidth + ModuleGap + RateWidth;
    public const int SystemWidth = MonitorSize + ModuleGap + MetricsClusterWidth;
    public const int FlyoutWidth = 316;
    public const int Width = PadLeft + MaxVisibleRings * ItemWidth + (MaxVisibleRings - 1) * RingGap
        + ChipGap + ChipWidth + DividerGap + SystemWidth + PadRight;

    /// <summary>Width of a pill that shows <paramref name="items"/> rings plus the +N/collapse chip.</summary>
    public static int WidthFor(int items, bool chip) =>
        PadLeft + Math.Max(0, items) * ItemWidth + Math.Max(0, items - 1) * RingGap
        + (chip ? ChipGap + ChipWidth : 0) + DividerGap + SystemWidth + PadRight;

    public static int SystemLeftFor(int width, bool showIntake = false, bool showRouter = true) =>
        width - PadRight - MetricsClusterWidth - MonitorSpace(showIntake) - MonitorSpace(showRouter);

    public static int SystemLeft => SystemLeftFor(Width);

    public static Rectangle RouterBounds => MonitorBounds(SystemLeft);

    private static Rectangle MonitorBounds(int left) => new(left, (Height - MonitorSize) / 2, MonitorSize, MonitorSize);
    private static int MonitorSpace(bool visible) => visible ? MonitorSize + ModuleGap : 0;

    /// <summary>CPU, RAM, disk, GPU and network columns.</summary>
    public static Rectangle BarsBoundsFor(int width) => new(
        width - PadRight - MetricsClusterWidth,
        (Height - 32) / 2,
        MetricsWidth,
        32);

    public static Rectangle BarsBounds => BarsBoundsFor(Width);

    /// <summary>The tok/s readout occupies the same vertical span as the system columns, to their right.</summary>
    public static Rectangle RateBoundsFor(int width)
    {
        var bars = BarsBoundsFor(width);
        return new(width - PadRight - RateWidth, bars.Y, RateWidth, bars.Height);
    }

    public static Rectangle RateBounds => RateBoundsFor(Width);

    /// <summary>Minimum sweep so a small non-zero remaining value stays visible on the ring.</summary>
    public static float RingSweep(double? remaining) => remaining switch
    {
        null => 0f,
        <= 0 => 0f,
        { } value => Math.Max(22f, (float)(360d * Math.Clamp(value, 0, 100) / 100d)),
    };

    /// <summary>
    /// GDI start angle for the remaining stroke. Consumption grows clockwise from 12 o'clock
    /// (−90°), so the remaining arc begins after the used share and sweeps back to 12.
    /// </summary>
    public static float RingStart(double? remaining) => remaining switch
    {
        null or <= 0 or >= 100 => -90f,
        { } value => -90f + (float)(360d * (1d - Math.Clamp(value, 0, 100) / 100d)),
    };

    /// <summary>The ring chip: whole-number floor of the shared percent rule.</summary>
    public static string PercentText(double? remaining) => PercentFormat.RemainingWhole(remaining);

    public static string Band(double? remaining) => remaining switch
    {
        null => "unknown",
        < 20 => "red",
        <= 50 => "amber",
        _ => "green",
    };

    public static (int R, int G, int B) BandColor(double? remaining) => Band(remaining) switch
    {
        "red" => (255, 90, 90),
        "amber" => (245, 193, 74),
        "green" => (70, 229, 154),
        _ => (210, 214, 224),
    };

    public static int VisibleCapacity(int maxVisible)
    {
        maxVisible = ClampMax(maxVisible);
        var available = SystemLeft - DividerGap - PadLeft - ChipWidth - ChipGap;
        var count = 0;
        var used = 0;
        while (count < maxVisible)
        {
            var next = used + (count == 0 ? 0 : RingGap) + ItemWidth;
            if (next > available) break;
            used = next;
            count++;
        }

        return Math.Max(1, count);
    }

    public static GlassDockPlan Plan(IReadOnlyList<GlassDockRing> rings, int maxVisible = MaxVisibleRings,
        bool showIntake = false, bool showRouter = true, IReadOnlyList<string>? blockOrder = null)
    {
        var limit = VisibleCapacity(maxVisible);
        var (visible, hidden) = SelectPrimaryAndOverflow(Order(rings), limit);
        var urgent = hidden.Any(ring => ring.Warn || ring.RemainingPercent is < 20);
        return PlaceBlocks(new GlassDockPlan(
            visible,
            hidden.Length,
            urgent,
            WidthFor(visible.Length, hidden.Length > 0),
            Height,
            Slots(visible.Length, hidden.Length > 0)), showIntake, showRouter, blockOrder);
    }

    /// <summary>
    /// Plans the dock capped at <paramref name="ringCap"/> visible rings; when <c>0</c>, every ring
    /// folds into the overflow chip while keeping attention indicators and right-side monitors.
    /// </summary>
    public static GlassDockPlan PlanWithRingCap(IReadOnlyList<GlassDockRing> rings, int ringCap,
        bool showIntake = false, bool showRouter = true, IReadOnlyList<string>? blockOrder = null)
    {
        if (ringCap > 0) return Plan(rings, ringCap, showIntake, showRouter, blockOrder);
        var ordered = Order(rings);
        var urgent = ordered.Any(ring => ring.Warn || ring.RemainingPercent is < 20);
        var overflow = ordered.Length > 0;
        return PlaceBlocks(new GlassDockPlan(
            [],
            ordered.Length,
            urgent,
            WidthFor(0, overflow),
            Height,
            Slots(0, overflow)), showIntake, showRouter, blockOrder);
    }

    /// <summary>
    /// Finds a reduced visible-ring cap (down to 0) when the unconstrained plan exceeds
    /// <paramref name="maxLogicalWidth"/>. Returns null if no cap is needed, or -1 if even 0 rings
    /// cannot fit.
    /// </summary>
    public static int? FitRingCap(IReadOnlyList<GlassDockRing> rings, int maxVisible, int maxLogicalWidth,
        bool showIntake = false, bool showRouter = true)
    {
        var unconstrained = Plan(rings, maxVisible, showIntake, showRouter);
        if (unconstrained.Width <= maxLogicalWidth) return null;
        var start = Math.Min(unconstrained.Visible.Count, VisibleCapacity(maxVisible)) - 1;
        for (var cap = start; cap >= 0; cap--)
        {
            if (PlanWithRingCap(rings, cap, showIntake, showRouter).Width <= maxLogicalWidth)
                return cap;
        }
        return -1;
    }

    /// <summary>Width of the ultra-compact dock when accounts exist (+N overflow chip + tok/s rate).</summary>
    public const int UltraCompactWidth = PadLeft + ChipGap + ChipWidth + DividerGap + RateWidth + PadRight;

    /// <summary>
    /// Minimal dock tier showing only the +N overflow chip (when accounts exist) and live tok/s rate.
    /// </summary>
    public static GlassDockPlan PlanUltraCompact(IReadOnlyList<GlassDockRing> rings, IReadOnlyList<string>? blockOrder = null)
    {
        var ordered = Order(rings);
        var overflow = ordered.Length > 0;
        var urgent = ordered.Any(ring => ring.Warn || ring.RemainingPercent is < 20);
        var width = overflow ? UltraCompactWidth : PadLeft + RateWidth + PadRight;
        return PlaceBlocks(new GlassDockPlan(
            [],
            ordered.Length,
            urgent,
            width,
            Height,
            Slots(0, overflow))
        {
            UltraCompact = true,
        }, showIntake: false, showRouter: false, blockOrder);
    }

    /// <summary>
    /// Plan that shows every ring while the overflow is expanded: the collapsed rings keep their
    /// positions, the overflow rings follow, and the collapse chip sits at the far right end.
    /// </summary>
    public static GlassDockPlan PlanExpanded(IReadOnlyList<GlassDockRing> rings, int maxVisible = MaxVisibleRings,
        bool showIntake = false, bool showRouter = true, IReadOnlyList<string>? blockOrder = null)
    {
        var limit = VisibleCapacity(maxVisible);
        var (visible, hidden) = SelectPrimaryAndOverflow(Order(rings), limit);
        var ordered = visible.Concat(hidden).ToArray();
        var slots = ExpandedSlots(ordered.Length, out var width);
        return PlaceBlocks(new GlassDockPlan(ordered, 0, false, width, Height, slots), showIntake, showRouter, blockOrder);
    }

    private static (GlassDockRing[] Visible, GlassDockRing[] Hidden) SelectPrimaryAndOverflow(GlassDockRing[] ordered, int limit)
    {
        var active = ordered.Where(ring => !ring.OverflowOnly).ToArray();
        var inactive = ordered.Where(ring => ring.OverflowOnly).ToArray();
        if (active.Length <= limit)
        {
            return (active, inactive);
        }

        var selected = new bool[active.Length];
        var picked = 0;
        for (var i = 0; i < active.Length && picked < limit; i++)
        {
            if (active[i].RemainingPercent is null or > 0)
            {
                selected[i] = true;
                picked++;
            }
        }

        for (var i = 0; i < active.Length && picked < limit; i++)
        {
            if (!selected[i])
            {
                selected[i] = true;
                picked++;
            }
        }

        var visible = new List<GlassDockRing>(picked);
        var overflowActive = new List<GlassDockRing>(active.Length - picked + inactive.Length);
        for (var i = 0; i < active.Length; i++)
        {
            if (selected[i]) visible.Add(active[i]);
            else overflowActive.Add(active[i]);
        }

        overflowActive.AddRange(inactive);
        return (visible.ToArray(), overflowActive.ToArray());
    }

    private static GlassDockPlan PlaceBlocks(
        GlassDockPlan plan, bool showIntake, bool showRouter, IReadOnlyList<string>? blockOrder)
    {
        const int readoutHeight = 32;
        var order = blockOrder is { Count: > 0 } ? GlassDockBlockIds.Normalize(blockOrder) : GlassDockBlockIds.DefaultOrder;
        var blocks = new List<GlassDockBlock>(order.Count);
        var accountsWidth = plan.Slots.Count > 0 ? plan.Slots[^1].Bounds.Right - PadLeft : 0;
        var x = PadLeft;
        var accountsLeft = PadLeft;
        var accountsPlaced = false;
        var router = Rectangle.Empty;
        var intake = Rectangle.Empty;
        float? divider = null;
        var dividerFollowsAccounts = false;
        foreach (var id in order)
        {
            var size = id switch
            {
                GlassDockBlockIds.Accounts => new Size(accountsWidth, Height),
                GlassDockBlockIds.Router when showRouter => new Size(MonitorSize, MonitorSize),
                GlassDockBlockIds.Intake when showIntake => new Size(MonitorSize, MonitorSize),
                GlassDockBlockIds.System when !plan.UltraCompact => new Size(MetricsWidth, readoutHeight),
                GlassDockBlockIds.Rate => new Size(RateWidth, readoutHeight),
                _ => Size.Empty,
            };
            if (size.Height == 0) continue;

            var isAccounts = id == GlassDockBlockIds.Accounts;
            if (blocks.Count > 0)
            {
                if (isAccounts || blocks.Count == 1 && accountsPlaced)
                {
                    if (!plan.UltraCompact || accountsWidth > 0)
                    {
                        divider = x + DividerGap / 2f;
                        dividerFollowsAccounts = accountsPlaced;
                        x += DividerGap;
                    }
                }
                else
                {
                    x += ModuleGap;
                }
            }

            var bounds = new Rectangle(x, (Height - size.Height) / 2, size.Width, size.Height);
            blocks.Add(new GlassDockBlock(id, bounds, accountsPlaced));
            if (isAccounts)
            {
                accountsLeft = x;
                accountsPlaced = true;
            }
            else if (id == GlassDockBlockIds.Router) router = bounds;
            else if (id == GlassDockBlockIds.Intake) intake = bounds;
            x += size.Width;
        }

        var slotOffset = accountsLeft - PadLeft;
        return plan with
        {
            Width = x + PadRight,
            Slots = slotOffset == 0 ? plan.Slots : plan.Slots.Select(slot =>
                slot with { Bounds = new Rectangle(slot.Bounds.X + slotOffset, slot.Bounds.Y, slot.Bounds.Width, slot.Bounds.Height) }).ToArray(),
            RouterBounds = router,
            IntakeBounds = intake,
            Blocks = blocks,
            DividerX = divider,
            DividerFollowsAccounts = dividerFollowsAccounts,
        };
    }

    /// <summary>Width of the expanded pill for <paramref name="items"/> rings (collapse chip included).</summary>
    public static int ExpandedWidthFor(int items, int maxVisible = MaxVisibleRings)
    {
        _ = ExpandedSlots(items, out var width);
        return width;
    }

    private static List<GlassDockSlot> ExpandedSlots(int count, out int width)
    {
        var slots = new List<GlassDockSlot>(count + 1);
        var x = PadLeft;
        for (var index = 0; index < count; index++)
        {
            slots.Add(new GlassDockSlot(new Rectangle(x, (Height - RingSize) / 2 - 1, ItemWidth, RingSize + 2), false));
            x += ItemWidth + RingGap;
        }

        x += ChipGap - (count > 0 ? RingGap : 0);
        slots.Add(new GlassDockSlot(new Rectangle(x, (Height - 22) / 2, ChipWidth, 22), true));
        x += ChipWidth;
        width = x + DividerGap + SystemWidth + PadRight;
        return slots;
    }

    private static GlassDockRing[] Order(IReadOnlyList<GlassDockRing> rings) => rings
        .OrderBy(ring => ring.OverflowOnly)
        .ThenByDescending(ring => ring.InUse)
        .ThenBy(ring => ring.ProviderOrder)
        .ThenBy(ring => ring.AccountOrder)
        .ThenBy(ring => ring.StableId, StringComparer.Ordinal)
        .ThenBy(ring => ring.Title, StringComparer.Ordinal)
        .ThenBy(ring => ring.AccountNumber)
        .ThenBy(ring => ring.AccountLabel, StringComparer.Ordinal)
        .ToArray();

    /// <summary>Item slots: each ring carries its percentage inside, so a slot is only the ring footprint.</summary>
    public static IReadOnlyList<GlassDockSlot> Slots(int visibleCount, bool overflow)
    {
        var slots = new List<GlassDockSlot>(visibleCount + 1);
        var x = PadLeft;
        for (var index = 0; index < visibleCount; index++)
        {
            slots.Add(new GlassDockSlot(new Rectangle(x, (Height - RingSize) / 2 - 1, ItemWidth, RingSize + 2), false));
            x += ItemWidth + RingGap;
        }

        if (overflow)
        {
            x += ChipGap - (visibleCount > 0 ? RingGap : 0);
            slots.Add(new GlassDockSlot(new Rectangle(x, (Height - 22) / 2, ChipWidth, 22), true));
        }

        return slots;
    }

    private static int ClampMax(int maxVisible) =>
        Math.Clamp(maxVisible <= 0 ? MaxVisibleRings : maxVisible, 1, 8);
}

public static class GlassDockComposer
{
    public static IReadOnlyList<GlassDockRing> FromBoard(UsageBoard board)
    {
        var rings = new List<GlassDockRing>();
        foreach (var provider in board.Providers.OrderBy(item => item.Order).ThenBy(item => item.DisplayName, StringComparer.Ordinal))
        {
            var multi = provider.Accounts.Count > 1;
            for (var index = 0; index < provider.Accounts.Count; index++)
            {
                var account = provider.Accounts[index];
                var window = Tightest(account.Windows);
                var remaining = UsageFormatting.Remaining(window);
                string? balance = remaining is null && account.Credits?.PrepaidBalance is { } money
                    ? UsageFormatting.Money(account.Credits.Currency, money)
                    : null;
                rings.Add(new GlassDockRing(
                    provider.ProviderId,
                    provider.DisplayName,
                    string.IsNullOrWhiteSpace(account.Label) ? provider.DisplayName : account.Label,
                    multi ? index + 1 : 0,
                    remaining,
                    window?.ResetsAt,
                    balance,
                    provider.Accent) { ProviderOrder = provider.Order, StableId = provider.ProviderId + ":" + account.AccountId });
            }
        }

        return rings;
    }

    public static IReadOnlyList<GlassDockRing> FromQuota(
        IReadOnlyList<QuotaCard> cards,
        IReadOnlyList<CodexAccountQuota> codexAccounts)
    {
        var rings = new List<GlassDockRing>();
        if (codexAccounts.Count > 0)
        {
            for (var index = 0; index < codexAccounts.Count; index++)
            {
                var account = codexAccounts[index];
                var window = TightestQuota(account.Windows);
                rings.Add(new GlassDockRing(
                    UsageProviderIds.Codex,
                    "Codex",
                    string.IsNullOrWhiteSpace(account.AccountId) ? "Codex" : account.AccountId,
                    codexAccounts.Count > 1 ? index + 1 : 0,
                    RemainingUsed(window?.UsedPercent),
                    window?.ResetsAt,
                    null,
                    "#10a37f"));
            }
        }

        foreach (var card in cards)
        {
            if (card.Provider == ProviderKind.Codex && codexAccounts.Count > 0) continue;
            var window = TightestQuota(card.Windows);
            var accent = string.IsNullOrWhiteSpace(card.Accent) ? "#10a37f" : card.Accent;
            var balanceText = card.Balance is { TotalBalance: { } amount } balance
                ? UsageFormatting.Money(balance.Currency, amount)
                : null;
            rings.Add(new GlassDockRing(
                card.Provider switch
                {
                    ProviderKind.Claude => UsageProviderIds.Claude,
                    ProviderKind.Codex => UsageProviderIds.Codex,
                    _ => card.Key,
                },
                card.DisplayLabel,
                card.DisplayLabel,
                0,
                RemainingUsed(window?.UsedPercent),
                window?.ResetsAt,
                balanceText,
                accent));
        }

        return rings;
    }

    public static IReadOnlyList<GlassDockProviderGroup> Groups(
        IReadOnlyList<GlassDockRing> rings,
        DateTimeOffset now,
        bool chinese)
    {
        return rings
            .GroupBy(ring => ring.ProviderId, StringComparer.Ordinal)
            .Select(group =>
            {
                var first = group.First();
                return new GlassDockProviderGroup(
                    group.Key,
                    first.Title,
                    first.Accent,
                    group.Select(ring => new GlassDockAccountLine(
                        ring.AccountNumber > 0
                            ? chinese ? $"账号{ring.AccountNumber}" : $"Account {ring.AccountNumber}"
                            : ring.AccountLabel,
                        ring.RemainingPercent,
                        UsageFormatting.Reset(ring.ResetsAt, now, chinese),
                        ring.BalanceText)).ToArray());
            })
            .ToArray();
    }

    public static UsageLedger? FirstLedger(UsageBoard board) =>
        board.Providers.SelectMany(provider => provider.Accounts).Select(account => account.Ledger).FirstOrDefault(ledger => ledger is not null);

    private static UsageWindow? Tightest(IReadOnlyList<UsageWindow> windows) =>
        windows.Where(window => window.UsedPercent is not null)
            .OrderByDescending(window => window.UsedPercent)
            .FirstOrDefault()
        ?? windows.FirstOrDefault();

    private static QuotaWindow? TightestQuota(IReadOnlyList<QuotaWindow> windows) =>
        windows.Where(window => window.UsedPercent is not null)
            .OrderByDescending(window => window.UsedPercent)
            .FirstOrDefault()
        ?? windows.FirstOrDefault();

    private static double? RemainingUsed(double? usedPercent) =>
        usedPercent is { } used ? Math.Clamp(100 - used, 0, 100) : null;
}
