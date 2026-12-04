using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed class TaskbarHintPopoverForm : UiCardPopoverForm
{
    // Keep long refresh diagnostics readable while sizing short hints to their content.
    internal const int LogicalBodyWidth = 300;
    internal const int LogicalMinimumBodyWidth = 140;
    private const int LogicalTopPadding = 10;
    private const int LogicalTitleHeight = 16;
    private const int LogicalDetailGap = 3;
    private const int LogicalLineHeight = 15;
    private const int LogicalBottomPadding = 10;
    private const int WmNcHitTest = 0x0084;
    private const int HitTransparent = -1;

    private readonly Font _titleFont = new("Segoe UI", 10.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _detailFont = new("Segoe UI", 9f, FontStyle.Regular, GraphicsUnit.Pixel);
    private string _title = string.Empty;
    private string[] _detailLines = [];
    private int _logicalBodyWidth = LogicalBodyWidth;
    private int _logicalBodyHeight = BodyHeight("");

    public TaskbarHintPopoverForm() : base(LogicalBodyWidth / 2f)
    {
        ConfigureCardWindow("Taskbar hint");
    }

    internal int CurrentLogicalBodyWidth => _logicalBodyWidth;

    internal void ShowFor(
        BarForm owner,
        Rectangle anchorScreen,
        string title,
        string detail,
        float scale,
        bool animateMotion)
    {
        var wasVisible = BeginShow(animateMotion);
        _title = title;
        _detailLines = Lines(detail);
        UiScale = Math.Max(1, scale);
        _logicalBodyWidth = CalculateLogicalBodyWidth();
        _logicalBodyHeight = BodyHeight(detail);

        ShowAtAnchor(owner, anchorScreen, wasVisible);
    }

    internal Bitmap RenderForTest(
        string title,
        string detail,
        QuotaBackgroundTheme theme,
        int dpi)
    {
        _title = title;
        _detailLines = Lines(detail);
        BackgroundTheme = theme;
        BackColor = UiTokens.CardSurface;
        UiScale = Math.Max(1, dpi / 96f);
        _logicalBodyWidth = CalculateLogicalBodyWidth();
        _logicalBodyHeight = BodyHeight(detail);
        TailSide = PopoverTailSide.Bottom;
        TailOffset = _logicalBodyWidth / 2f;
        ClientSize = new Size(Scale(_logicalBodyWidth), Scale(_logicalBodyHeight + LogicalTailSize));
        CreateControl();
        UpdateWindowRegion();

        var bitmap = new Bitmap(
            ClientSize.Width,
            ClientSize.Height,
            System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
        DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        return bitmap;
    }

    internal void UpdateContent(string title, string detail)
    {
        var lines = Lines(detail);
        if (_title == title && _detailLines.SequenceEqual(lines)) return;
        _title = title;
        _detailLines = lines;
        // A data refresh must not move the window, cancel its entrance, or
        // restart the pointer leave grace. Text remains bounded by the card.
        Invalidate();
    }

    internal static int LogicalBodyHeightFor(string detail) => BodyHeight(detail);

    public void HideImmediately()
    {
        StopEntrance();
        Hide();
        Opacity = 1;
    }

    protected override void WndProc(ref Message message)
    {
        if (message.Msg == WmNcHitTest)
        {
            message.Result = HitTransparent;
            return;
        }
        base.WndProc(ref message);
    }

    protected override void DrawPopover(Graphics graphics, RectangleF body)
    {
        PaintCardSurface(graphics, body);
        var x = body.X + 14;
        var y = body.Y + LogicalTopPadding;
        using var titleBrush = new SolidBrush(UiPalette.Slate100);
        using var detailBrush = new SolidBrush(UiPalette.Slate300);
        DrawUntrimmedText(
            graphics,
            _title,
            _titleFont,
            titleBrush,
            new RectangleF(x, y, body.Width - 28, LogicalTitleHeight),
            StringAlignment.Near);

        var detailY = y + LogicalTitleHeight + LogicalDetailGap;
        for (var index = 0; index < _detailLines.Length; index++)
        {
            DrawUntrimmedText(
                graphics,
                _detailLines[index],
                _detailFont,
                detailBrush,
                new RectangleF(x, detailY + index * LogicalLineHeight, body.Width - 28, LogicalLineHeight),
                StringAlignment.Near);
        }
    }

    private static int BodyHeight(string detail) =>
        LogicalTopPadding
        + LogicalTitleHeight
        + LogicalDetailGap
        + Math.Max(1, Lines(detail).Length) * LogicalLineHeight
        + LogicalBottomPadding;

    private static string[] Lines(string detail) =>
        detail.Split(["\r\n", "\n", "\r"], StringSplitOptions.None)
            .Where(line => line.Length > 0)
            .Take(4)
            .DefaultIfEmpty("—")
            .ToArray();

    private int CalculateLogicalBodyWidth()
    {
        using var bitmap = new Bitmap(1, 1);
        using var measurement = Graphics.FromImage(bitmap);
        measurement.PageUnit = GraphicsUnit.Pixel;
        var widest = MeasureText(measurement, _title, _titleFont);
        foreach (var line in _detailLines)
        {
            widest = Math.Max(widest, MeasureText(measurement, line, _detailFont));
        }

        return Math.Clamp(widest + 28, LogicalMinimumBodyWidth, LogicalBodyWidth);
    }

    private static int MeasureText(Graphics graphics, string value, Font font) =>
        Math.Max(0, (int)Math.Ceiling(graphics.MeasureString(value, font).Width));

    protected override SizeF LogicalBodySize => new(_logicalBodyWidth, _logicalBodyHeight);

    private static GraphicsPath RoundedRectangle(RectangleF bounds, float radius) => UiPaint.RoundedPath(bounds, radius);

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _titleFont.Dispose();
            _detailFont.Dispose();
        }
        base.Dispose(disposing);
    }
}
