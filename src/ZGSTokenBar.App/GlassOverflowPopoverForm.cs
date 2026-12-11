using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed record GlassOverflowEntry(string Id, GlassDockRing Ring, Image? Icon, string Name);

/// <summary>
/// Multi-row ring grid used only when the expanded single-row glass dock cannot fit inside the
/// taskbar row itself (for example, wider than the full monitor width or on a vertical/secondary row).
/// </summary>
internal sealed class GlassOverflowPopoverForm : UiCardPopoverForm
{
    private const int DefaultMaxColumns = 10;
    private const int PadX = 10;
    private const int PadTop = 8;
    private const int PadBottom = 8;
    private const int HeaderHeight = 16;
    private const int HeaderGap = 4;
    private const int ColGap = 6;
    private const int RowGap = 4;
    private const int MinLogicalWidth = 176;
    private static readonly Color SurfaceColor = Color.FromArgb(24, 27, 34);
    private static readonly Color BorderColor = Color.FromArgb(44, 255, 255, 255);

    private readonly Font _headerFont = new("Segoe UI Semibold", 10f, FontStyle.Regular, GraphicsUnit.Pixel);
    private GlassOverflowEntry[] _entries = [];
    private int _columns;
    private int _rows;
    private int _hoveredIndex = -1;
    private int _pressedIndex = -1;
    private bool _chinese;
    private float _logicalBodyWidth = MinLogicalWidth;
    private float _logicalBodyHeight = PadTop + HeaderHeight + PadBottom;

    public GlassOverflowPopoverForm() : base(MinLogicalWidth / 2f)
    {
        ConfigureCardWindow("Hidden accounts");
    }

    internal event Action<string>? ItemSelected;

    internal int ItemCount => _entries.Length;
    internal int ColumnCount => _columns;
    internal int RowCount => _rows;

    protected override Color ThemeSurface => SurfaceColor;
    protected override SizeF LogicalBodySize => new(_logicalBodyWidth, _logicalBodyHeight);

    internal static (int Columns, int Rows, float Width, float Height) ComputeGrid(
        int count,
        int maxLogicalWidth,
        int maxLogicalHeight)
    {
        if (count <= 0) return (0, 0, MinLogicalWidth, PadTop + HeaderHeight + PadBottom);
        var stepX = GlassDockLayout.ItemWidth + ColGap;
        var maxColumns = Math.Max(1, (maxLogicalWidth - PadX * 2 + ColGap) / stepX);
        var columns = Math.Min(count, Math.Min(DefaultMaxColumns, maxColumns));
        var rows = (count + columns - 1) / columns;
        while (columns < maxColumns && columns < count && BodyHeightForRows(rows) > maxLogicalHeight)
        {
            columns++;
            rows = (count + columns - 1) / columns;
        }
        var gridWidth = columns * GlassDockLayout.ItemWidth + (columns - 1) * ColGap;
        var width = Math.Max(MinLogicalWidth, PadX * 2 + gridWidth);
        return (columns, rows, width, BodyHeightForRows(rows));
    }

    private static float BodyHeightForRows(int rows) =>
        rows <= 0
            ? PadTop + HeaderHeight + PadBottom
            : PadTop + HeaderHeight + HeaderGap + rows * GlassDockLayout.Height + (rows - 1) * RowGap + PadBottom;

    public void ShowFor(
        BarForm owner,
        Rectangle anchorScreen,
        IReadOnlyList<GlassOverflowEntry> entries,
        bool chinese,
        float scale,
        bool animateEntrance,
        bool renderOnly = false)
    {
        _entries = entries.ToArray();
        _chinese = chinese;
        _hoveredIndex = -1;
        _pressedIndex = -1;
        UiScale = Math.Max(1f, scale);
        AccessibleName = chinese ? "隐藏的账号" : "Hidden accounts";
        var area = Screen.FromRectangle(anchorScreen).WorkingArea;
        var maxLogicalWidth = Math.Max(MinLogicalWidth, (int)Math.Floor(area.Width / UiScale) - 16);
        var maxLogicalHeight = Math.Max(120, (int)Math.Floor(area.Height / UiScale) - 24);
        (_columns, _rows, _logicalBodyWidth, _logicalBodyHeight) = ComputeGrid(_entries.Length, maxLogicalWidth, maxLogicalHeight);
        if (_entries.Length == 0 || renderOnly) return;
        var wasVisible = BeginShow(animateEntrance);
        ShowAtAnchor(owner, anchorScreen, wasVisible);
    }

    public void HidePopover(bool immediate = false)
    {
        _hoveredIndex = -1;
        _pressedIndex = -1;
        Cursor = Cursors.Default;
        if (immediate)
        {
            StopMotion();
            Opacity = 1;
            if (Visible) Hide();
            return;
        }
        HideWithMotion();
    }

    protected override void DrawPopover(Graphics graphics, RectangleF body)
    {
        PaintCardSurface(graphics, body, SurfaceColor, BorderColor);
        var headerText = _hoveredIndex >= 0 && _hoveredIndex < _entries.Length
            ? FormatEntryLabel(_entries[_hoveredIndex])
            : (_chinese ? $"其余 {_entries.Length} 个账号" : $"{_entries.Length} more accounts");
        using var headerBrush = new SolidBrush(_hoveredIndex >= 0 ? UiPalette.Slate100 : UiPalette.Slate300);
        UiPaint.Text(
            graphics,
            headerText,
            _headerFont,
            headerBrush,
            new RectangleF(body.X + PadX, body.Y + PadTop, body.Width - PadX * 2, HeaderHeight),
            StringAlignment.Near,
            ellipsis: true);

        for (var i = 0; i < _entries.Length; i++)
        {
            var entry = _entries[i];
            var cell = CellBounds(body, i);
            var visual = new GlassDockItemVisual(
                entry.Ring,
                entry.Icon,
                entry.Name,
                i == _hoveredIndex,
                HoverAmount: i == _hoveredIndex ? 1f : 0f);
            var state = graphics.Save();
            graphics.TranslateTransform(0f, cell.Y);
            GlassDockPainter.DrawItem(
                graphics,
                new RectangleF(cell.X, 0f, cell.Width, GlassDockLayout.Height),
                visual,
                light: false,
                GlassRingStyle.IconPercentBelow,
                GlassDockPainter.DefaultIconRingSize,
                GlassDockPainter.DefaultLabelSize,
                GlassPercentPosition.BottomLeft);
            graphics.Restore(state);
        }
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var hit = HitTest(e.Location);
        if (hit == _hoveredIndex) return;
        _hoveredIndex = hit;
        Cursor = hit >= 0 ? Cursors.Hand : Cursors.Default;
        Invalidate();
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        if (IsClosing || e.Button != MouseButtons.Left)
        {
            _pressedIndex = -1;
            return;
        }
        _pressedIndex = HitTest(e.Location);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        _pressedIndex = -1;
        if (_hoveredIndex < 0) return;
        _hoveredIndex = -1;
        Cursor = Cursors.Default;
        Invalidate();
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        var pressed = _pressedIndex;
        _pressedIndex = -1;
        if (IsClosing || e.Button != MouseButtons.Left || pressed < 0) return;
        var hit = HitTest(e.Location);
        if (hit != pressed || hit >= _entries.Length) return;
        ItemSelected?.Invoke(_entries[hit].Id);
    }

    private int HitTest(Point pixelPoint)
    {
        if (_columns <= 0 || _entries.Length == 0) return -1;
        var logical = new PointF(pixelPoint.X / UiScale, pixelPoint.Y / UiScale);
        var body = BodyBounds();
        for (var i = 0; i < _entries.Length; i++)
        {
            if (RectangleF.Inflate(CellBounds(body, i), 2f, 2f).Contains(logical)) return i;
        }
        return -1;
    }

    private RectangleF CellBounds(RectangleF body, int index)
    {
        var row = index / _columns;
        var col = index % _columns;
        var x = body.X + PadX + col * (GlassDockLayout.ItemWidth + ColGap);
        var y = body.Y + PadTop + HeaderHeight + HeaderGap + row * (GlassDockLayout.Height + RowGap);
        return new RectangleF(x, y, GlassDockLayout.ItemWidth, GlassDockLayout.Height);
    }

    private static string FormatEntryLabel(GlassOverflowEntry entry)
    {
        var ring = entry.Ring;
        var value = ring.RemainingPercent is null && ring.BalanceText is { } balance
            ? balance
            : GlassDockLayout.PercentText(ring.RemainingPercent);
        var account = ring.AccountLabel;
        var label = string.IsNullOrWhiteSpace(account) || account == entry.Name
            ? entry.Name
            : $"{entry.Name} · {account}";
        return $"{label}  {value}";
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) _headerFont.Dispose();
        base.Dispose(disposing);
    }
}
