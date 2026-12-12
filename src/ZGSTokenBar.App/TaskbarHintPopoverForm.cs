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
    private readonly Font _detailFont = new("Segoe UI", UiTokens.FontCaption, FontStyle.Regular, GraphicsUnit.Pixel);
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
        Form owner,
        Rectangle anchorScreen,
        string title,
        string detail,
        float scale,
        bool animateMotion,
        bool expanded = false)
    {
        var wasVisible = BeginShow(animateMotion);
        PrepareContent(title, detail, scale, expanded, Screen.FromRectangle(anchorScreen).WorkingArea.Size);
        ShowAtAnchor(owner, anchorScreen, wasVisible);
    }

    internal Bitmap RenderForTest(
        string title,
        string detail,
        QuotaBackgroundTheme theme,
        int dpi,
        bool expanded = false)
    {
        BackgroundTheme = theme;
        BackColor = UiTokens.CardSurface;
        PrepareContent(title, detail, dpi / 96f, expanded, new Size(1920, 1080));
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

    private void PrepareContent(string title, string detail, float scale, bool expanded, Size available)
    {
        UiScale = Math.Max(1, scale);
        _title = title;
        if (!expanded) _detailLines = Lines(detail);
        var maxWidth = expanded ? Math.Clamp((int)(available.Width / UiScale) - 32, LogicalMinimumBodyWidth, 440) : LogicalBodyWidth;

        using var bitmap = new Bitmap(1, 1);
        using var measurement = Graphics.FromImage(bitmap);
        measurement.PageUnit = GraphicsUnit.Pixel;
        if (expanded)
        {
            // Use the same card for short commands and multi-line diagnostic text.
            var width = maxWidth - 28;
            var capacity = Math.Max(1, ((int)(available.Height / UiScale) - 74) / LogicalLineHeight);
            var lines = new List<string>();
            using var format = new StringFormat { FormatFlags = StringFormatFlags.NoWrap, Trimming = StringTrimming.Character };
            foreach (var line in (title + "\n" + detail).Split(['\n', '\r'], StringSplitOptions.RemoveEmptyEntries))
            {
                var rest = line;
                while (rest.Length > 0 && lines.Count <= capacity)
                {
                    var font = lines.Count == 0 ? _titleFont : _detailFont;
                    measurement.MeasureString(rest, font, new SizeF(width, LogicalTitleHeight * 2), format, out var count, out _);
                    count = Math.Clamp(count, 1, rest.Length);
                    lines.Add(rest[..count]);
                    rest = rest[count..];
                }
                if (lines.Count > capacity) break;
            }
            _title = lines.FirstOrDefault() ?? "";
            _detailLines = lines.Skip(1).ToArray();
        }

        var widest = MeasureText(measurement, _title, _titleFont);
        foreach (var line in _detailLines)
        {
            widest = Math.Max(widest, MeasureText(measurement, line, _detailFont));
        }

        _logicalBodyWidth = Math.Clamp(widest + 28, expanded ? 64 : LogicalMinimumBodyWidth, maxWidth);
        _logicalBodyHeight = LogicalTopPadding + LogicalTitleHeight + LogicalBottomPadding
            + (_detailLines.Length == 0 ? 0 : LogicalDetailGap + _detailLines.Length * LogicalLineHeight);
    }

    private static int MeasureText(Graphics graphics, string value, Font font) =>
        Math.Max(0, (int)Math.Ceiling(graphics.MeasureString(value, font).Width));

    protected override SizeF LogicalBodySize => new(_logicalBodyWidth, _logicalBodyHeight);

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

/// <summary>One lazy taskbar hint per surface, shared by controls and table cells.</summary>
internal sealed class UiHints(Func<float> scale) : IDisposable
{
    private readonly Dictionary<Control, string> _text = [];
    private readonly System.Windows.Forms.Timer _delay = new() { Interval = 280 };
    private TaskbarHintPopoverForm? _card;
    private Control? _target;
    private bool _disposed;

    internal void Set(Control source, string? text)
    {
        if (_disposed) return;
        text ??= "";
        if (!_text.TryGetValue(source, out var previous))
        {
            if (_text.Count == 0) _delay.Tick += Show;
            source.MouseMove += Track;
            source.MouseLeave += Leave;
            source.MouseDown += Leave;
            source.VisibleChanged += Leave;
            if (source is Label label)
            {
                label.AutoEllipsis = false;
                label.UseMnemonic = false;
            }
        }
        if (previous == text) return;
        _text[source] = text;
        if (source is Label) source.Cursor = text.Length > 0 ? Cursors.Help : Cursors.Default;
        if (_target == source)
        {
            if (text.Length == 0) Hide();
            else if (_card?.Visible == true) Show(null, EventArgs.Empty);
        }
    }

    internal void Bind(DataGridView grid)
    {
        grid.ShowCellToolTips = false;
        Set(grid, "");
        grid.CellMouseEnter += CellEntered;
        grid.CellMouseLeave += Leave;
    }

    private void CellEntered(object? sender, DataGridViewCellEventArgs e)
    {
        if (sender is DataGridView grid)
            Set(grid, e.RowIndex >= 0 && e.ColumnIndex >= 0 ? grid[e.ColumnIndex, e.RowIndex].ToolTipText : "");
    }

    private void Track(object? sender, MouseEventArgs args)
    {
        if (sender is not Control source || _target == source || args.Button != MouseButtons.None) return;
        Hide();
        _target = source;
        _delay.Start();
    }

    private void Show(object? sender, EventArgs args)
    {
        _delay.Stop();
        var point = Cursor.Position;
        if (_target is not { Visible: true } source || source.FindForm() is not { Visible: true } owner
            || !source.ClientRectangle.Contains(source.PointToClient(point)) || _text[source].Length == 0)
        {
            Hide();
            return;
        }
        var content = _text[source].Split('\n', 2);
        _card ??= new TaskbarHintPopoverForm();
        _card.ShowFor(owner, new Rectangle(point.X - 2, point.Y - 6, 4, 24),
            content[0].TrimEnd(), content.Length > 1 ? content[1] : "", scale(), animateMotion: false, expanded: true);
    }

    private void Leave(object? sender, EventArgs args)
    {
        if (_target == sender) Hide();
    }

    internal void Hide()
    {
        _delay.Stop();
        _target = null;
        if (_card?.Visible == true) _card.HideImmediately();
    }

    public void Dispose()
    {
        _disposed = true;
        _delay.Dispose();
        _card?.Dispose();
        foreach (var source in _text.Keys)
        {
            source.MouseMove -= Track;
            source.MouseLeave -= Leave;
            source.MouseDown -= Leave;
            source.VisibleChanged -= Leave;
            if (source is DataGridView grid)
            {
                grid.CellMouseEnter -= CellEntered;
                grid.CellMouseLeave -= Leave;
            }
        }
        _text.Clear();
    }
}
