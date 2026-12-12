using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal abstract class UiCardPopoverForm : Form
{
    protected const int LogicalTailSize = 8;
    private const int EntranceDurationMs = 130;
    private const int ExitDurationMs = 90;
    private const int ToolWindowStyle = 0x80;
    private const int NoActivateStyle = 0x08000000;
    private const int WmMouseActivate = 0x0021;
    private const int MouseActivateNoActivate = 3;
    private readonly System.Windows.Forms.Timer _entranceTimer = new() { Interval = 16 };
    private System.Windows.Forms.Timer? _exitTimer;
    private DateTime _entranceStarted;
    private Point _entranceLocation, _exitStartLocation, _exitLocation;
    private double _exitStartOpacity;
    private bool _animateMotion;
    private bool _reassertEntrance;

    protected UiCardPopoverForm(float initialTailOffset)
    {
        TailOffset = initialTailOffset;
        AutoScaleMode = AutoScaleMode.None;
        FormBorderStyle = FormBorderStyle.None;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        TopMost = true;
        DoubleBuffered = true;
        _entranceTimer.Tick += (_, _) => AdvanceEntrance();
    }

    protected void ConfigureCardWindow(string title)
    {
        BackColor = UiTokens.CardSurface;
        MaximizeBox = false;
        MinimizeBox = false;
        ShowIcon = false;
        Text = title;
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint
            | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
    }

    protected PopoverTailSide TailSide { get; set; } = PopoverTailSide.Bottom;
    protected float TailOffset { get; set; }
    protected float UiScale { get; set; } = 1;
    protected Point RestingLocation { get; set; }
    protected bool IsEntering => _entranceTimer.Enabled;
    internal DateTime ExitStarted { get; private set; }
    internal bool IsClosing => _exitTimer?.Enabled == true;
    protected QuotaBackgroundTheme BackgroundTheme { get; set; } = QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette);
    protected virtual Color ThemeSurface => UiTokens.CardSurface;

    internal void ApplyTheme(QuotaBackgroundTheme theme)
    {
        BackgroundTheme = theme;
        BackColor = ThemeSurface;
        Invalidate();
    }

    protected static void DrawUntrimmedText(Graphics graphics, string text, Font font, Brush brush, RectangleF bounds,
        StringAlignment alignment) => UiPaint.Text(graphics, text, font, brush, bounds, alignment, ellipsis: false);

    protected abstract SizeF LogicalBodySize { get; }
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

    protected override void WndProc(ref Message message)
    {
        if (message.Msg == WmMouseActivate)
        {
            message.Result = MouseActivateNoActivate;
            return;
        }
        base.WndProc(ref message);
    }

    protected bool BeginShow(bool animate)
    {
        var wasVisible = Visible;
        _exitTimer?.Stop();
        _animateMotion = animate;
        return wasVisible;
    }

    protected void ShowAtAnchor(Form owner, Rectangle anchor, bool wasVisible)
    {
        var body = LogicalBodySize;
        var placement = TaskbarMiniPopoverMath.Place(anchor, new Size(Scale(body.Width), Scale(body.Height)),
            Scale(LogicalTailSize), Scale(3), Screen.FromRectangle(anchor).WorkingArea);
        TailSide = placement.TailSide;
        TailOffset = placement.TailOffset / UiScale;
        ClientSize = placement.WindowSize;
        RestingLocation = placement.Location;
        UpdateWindowRegion();
        Invalidate();

        StopEntrance();
        if (!wasVisible && _animateMotion)
        {
            ShowEntrance(owner, placement.WindowSize, reassertPosition: true);
            return;
        }
        Opacity = 1;
        if (!wasVisible)
        {
            Location = RestingLocation;
            this.ShowPopover(BarForm.PopoverOwnerFor(owner));
        }
        MoveTo(RestingLocation, placement.WindowSize);
    }

    protected void ShowEntrance(Form owner, Size size, bool reassertPosition)
    {
        _reassertEntrance = reassertPosition;
        _entranceLocation = TaskbarPopoverMath.OffsetFromAnchor(RestingLocation, TailSide, Scale(3));
        _entranceStarted = DateTime.UtcNow;
        Opacity = .01;
        Location = _entranceLocation;
        this.ShowPopover(BarForm.PopoverOwnerFor(owner));
        if (!TaskbarPlacement.ShowAt(Handle, _entranceLocation, size) && reassertPosition) Location = _entranceLocation;
        _entranceTimer.Start();
    }

    protected void StopEntrance() => _entranceTimer.Stop();

    protected void StopMotion()
    {
        _entranceTimer.Stop();
        _exitTimer?.Stop();
    }

    protected void HideWithMotion()
    {
        StopEntrance();
        if (!Visible || IsClosing) return;
        if (!_animateMotion)
        {
            Opacity = 1;
            Hide();
            return;
        }
        _exitStartLocation = Location;
        _exitLocation = TaskbarPopoverMath.OffsetFromAnchor(Location, TailSide, Scale(2));
        _exitStartOpacity = Opacity;
        ExitStarted = DateTime.UtcNow;
        if (_exitTimer is null)
        {
            _exitTimer = new System.Windows.Forms.Timer { Interval = 16 };
            _exitTimer.Tick += (_, _) => AdvanceExit();
        }
        _exitTimer.Start();
    }

    private void AdvanceEntrance()
    {
        var progress = Math.Clamp((DateTime.UtcNow - _entranceStarted).TotalMilliseconds / EntranceDurationMs, 0, 1);
        var eased = TaskbarPopoverMath.EntranceEase(progress);
        Opacity = TaskbarPopoverMath.FadeIn(.01, eased);
        MoveTo(TaskbarPopoverMath.Interpolate(_entranceLocation, RestingLocation, eased), ClientSize);
        if (progress < 1) return;
        StopEntrance();
        Opacity = 1;
        if (_reassertEntrance) MoveTo(RestingLocation, ClientSize);
    }

    private void AdvanceExit()
    {
        var progress = Math.Clamp((DateTime.UtcNow - ExitStarted).TotalMilliseconds / ExitDurationMs, 0, 1);
        var eased = TaskbarPopoverMath.ExitEase(progress);
        Opacity = TaskbarPopoverMath.FadeOut(_exitStartOpacity, eased);
        MoveTo(TaskbarPopoverMath.Interpolate(_exitStartLocation, _exitLocation, eased), ClientSize);
        if (progress < 1) return;
        _exitTimer!.Stop();
        Opacity = 1;
        Hide();
    }

    private void MoveTo(Point location, Size size)
    {
        if (!TaskbarPlacement.ShowAt(Handle, location, size)) Location = location;
    }

    protected RectangleF BodyBounds()
    {
        var size = LogicalBodySize;
        return TaskbarPopoverMath.BodyBounds(TailSide, size.Width, size.Height, LogicalTailSize);
    }

    protected PointF[] TailPoints(RectangleF body) => TaskbarPopoverMath.TailPoints(TailSide, body, TailOffset, LogicalTailSize);
    protected new int Scale(float value) => Math.Max(1, (int)Math.Round(value * UiScale));

    protected void PaintCardSurface(Graphics graphics, RectangleF body, Color? surface = null, Color? border = null)
    {
        UiPaint.PrepareQuality(graphics);
        graphics.ScaleTransform(UiScale, UiScale);
        UiPaint.TailedSurface(graphics, body, TailPoints(body), surface ?? UiTokens.CardSurface,
            border ?? UiTokens.Hairline, UiTokens.RadiusPanel);
    }

    protected abstract void DrawPopover(Graphics graphics, RectangleF body);

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        DrawPopover(e.Graphics, BodyBounds());
    }

    protected virtual void UpdateBodyLayout() { }

    protected override void OnResize(EventArgs e)
    {
        base.OnResize(e);
        UpdateBodyLayout();
        UpdateWindowRegion();
    }

    protected void UpdateWindowRegion()
    {
        if (ClientSize.Width <= 0 || ClientSize.Height <= 0) return;
        var body = BodyBounds();
        using var bodyPath = UiPaint.RoundedPath(body, UiTokens.RadiusPanel);
        using var tailPath = new GraphicsPath();
        tailPath.AddPolygon(TailPoints(body));
        using var matrix = new Matrix();
        matrix.Scale(UiScale, UiScale);
        bodyPath.Transform(matrix);
        tailPath.Transform(matrix);
        var next = new Region(bodyPath);
        next.Union(tailPath);
        Region?.Dispose();
        Region = next;
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _entranceTimer.Dispose();
            _exitTimer?.Dispose();
        }
        base.Dispose(disposing);
    }
}
