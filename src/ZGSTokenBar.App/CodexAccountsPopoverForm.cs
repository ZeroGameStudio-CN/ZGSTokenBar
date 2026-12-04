using System.Drawing.Drawing2D;
using System.Globalization;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed class CodexAccountsPopoverForm : UiCardPopoverForm
{
    // The width is content-driven between these bounds so short account lists do not leave empty space.
    internal const int LogicalBodyWidth = 360;
    internal const int LogicalMinimumBodyWidth = 260;
    internal const int LogicalRowHeight = 18;
    private const int LogicalTopPadding = 10;
    private const int LogicalHeadingHeight = 16;
    private const int LogicalRowsGap = 4;
    private const int LogicalBottomPadding = 10;
    private const int LogicalContentPadding = 14;
    private const int LogicalMarkerToEmailGap = 18;
    private const int LogicalColumnGap = 16;
    private const int LogicalMinimumEmailWidth = 84;
    private const int LogicalMinimumPlanWidth = 44;
    private const int LogicalMinimumQuotaWidth = 60;

    private readonly Font _headingFont = new("Segoe UI", 10.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _rowFont = new("Segoe UI Semibold", 9.5f, FontStyle.Regular, GraphicsUnit.Pixel);
    private readonly Font _planFont = new("Cascadia Mono", 8.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _quotaFont = new("Cascadia Mono", 8.5f, FontStyle.Bold, GraphicsUnit.Pixel);
    private readonly Font _markerFont = new("Segoe UI", 9f, FontStyle.Regular, GraphicsUnit.Pixel);
    private CodexAccountInfo[] _accounts = [];
    private CodexAccountQuota[] _quotas = [];
    private NativeText _text = NativeText.For("zh-CN");
    private int _logicalBodyWidth = LogicalBodyWidth;
    private int _logicalBodyHeight = BodyHeight(0);
    private int _emailColumnWidth = LogicalMinimumEmailWidth;
    private int _planColumnWidth = LogicalMinimumPlanWidth;
    private int _quotaColumnWidth;

    public CodexAccountsPopoverForm() : base(LogicalBodyWidth / 2f)
    {
        ConfigureCardWindow("Codex accounts");
    }

    internal static int LogicalBodyHeightFor(int accountCount) => BodyHeight(accountCount);

    internal int CurrentLogicalBodyWidth => _logicalBodyWidth;

    public void ShowFor(
        BarForm owner,
        Rectangle anchorScreen,
        IReadOnlyList<CodexAccountInfo> accounts,
        QuotaCard hoveredCard,
        NativeText text,
        float scale,
        bool animateMotion,
        IReadOnlyList<CodexAccountQuota>? quotas = null)
    {
        var wasVisible = BeginShow(animateMotion);
        _accounts = accounts.ToArray();
        _quotas = (quotas ?? []).ToArray();
        _text = text;
        UiScale = Math.Max(1, scale);
        _logicalBodyWidth = CalculateLogicalBodyWidth();
        _logicalBodyHeight = BodyHeight(_accounts.Length);

        ShowAtAnchor(owner, anchorScreen, wasVisible);
    }

    internal Bitmap RenderForTest(
        IReadOnlyList<CodexAccountInfo> accounts,
        QuotaCard hoveredCard,
        NativeText text,
        QuotaBackgroundTheme theme,
        int dpi,
        IReadOnlyList<CodexAccountQuota>? quotas = null)
    {
        _accounts = accounts.ToArray();
        _quotas = (quotas ?? []).ToArray();
        _text = text;
        BackgroundTheme = theme;
        BackColor = UiTokens.CardSurface;
        UiScale = Math.Max(1, dpi / 96f);
        _logicalBodyWidth = CalculateLogicalBodyWidth();
        _logicalBodyHeight = BodyHeight(_accounts.Length);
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

    public void HidePopover()
    {
        HideWithMotion();
    }

    protected override void DrawPopover(Graphics graphics, RectangleF body)
    {
        PaintCardSurface(graphics, body);
        var x = body.X + LogicalContentPadding;
        var y = body.Y + LogicalTopPadding;
        using var headingBrush = new SolidBrush(UiPalette.Slate100);
        using var rowBrush = new SolidBrush(UiPalette.Slate300);
        using var mutedBrush = new SolidBrush(UiPalette.Slate400);
        using var currentBrush = new SolidBrush(UiPalette.Teal300);
        using var separatorPen = new Pen(UiPalette.Slate600.WithAlpha(48), 1);

        DrawUntrimmedText(
            graphics,
            _text.CodexAccountsHeading,
            _headingFont,
            headingBrush,
            new RectangleF(x, y, body.Width - 28, LogicalHeadingHeight),
            StringAlignment.Near);

        var rowY = y + LogicalHeadingHeight + LogicalRowsGap;
        for (var index = 0; index < _accounts.Length; index++)
        {
            var account = _accounts[index];
            var rowBounds = new RectangleF(x, rowY, body.Width - 28, LogicalRowHeight);
            var quotaLeft = rowBounds.Right - _quotaColumnWidth;
            var planRight = _quotaColumnWidth > 0
                ? quotaLeft - LogicalColumnGap
                : rowBounds.Right;
            var planLeft = planRight - _planColumnWidth;
            var emailLeft = rowBounds.X + LogicalMarkerToEmailGap;
            var emailRight = planLeft - LogicalColumnGap;
            DrawUntrimmedText(
                graphics,
                account.Active ? "●" : "○",
                _markerFont,
                account.Active ? currentBrush : mutedBrush,
                new RectangleF(rowBounds.X, rowBounds.Y, 14, rowBounds.Height),
                StringAlignment.Near);
            DrawUntrimmedText(
                graphics,
                AccountIdentity(account),
                _rowFont,
                account.Active ? rowBrush : mutedBrush,
                new RectangleF(emailLeft, rowBounds.Y, Math.Max(1, emailRight - emailLeft), rowBounds.Height),
                StringAlignment.Near);
            DrawPlanBadge(
                graphics,
                account,
                new RectangleF(planLeft, rowBounds.Y, _planColumnWidth, rowBounds.Height),
                account.Active ? currentBrush : mutedBrush);
            var quotaText = QuotaText(account);
            if (quotaText is not null)
            {
                var quota = QuotaFor(account);
                DrawUntrimmedText(
                    graphics,
                    quotaText,
                    _quotaFont,
                    quota?.Windows.Any(window => window.UsedPercent is not null) == true
                        ? currentBrush
                        : mutedBrush,
                    new RectangleF(quotaLeft, rowBounds.Y, _quotaColumnWidth, rowBounds.Height),
                    StringAlignment.Far);
            }
            if (index < _accounts.Length - 1)
            {
                graphics.DrawLine(
                    separatorPen,
                    rowBounds.Left,
                    rowBounds.Bottom + 1,
                    rowBounds.Right,
                    rowBounds.Bottom + 1);
            }
            rowY += LogicalRowHeight;
        }
    }

    private int CalculateLogicalBodyWidth()
    {
        using var bitmap = new Bitmap(1, 1);
        using var measurement = Graphics.FromImage(bitmap);
        measurement.PageUnit = GraphicsUnit.Pixel;

        var headingWidth = MeasureText(measurement, _text.CodexAccountsHeading, _headingFont);
        var emailWidth = _accounts
            .Select(account => MeasureText(
                measurement,
                AccountIdentity(account),
                _rowFont))
            .DefaultIfEmpty(0)
            .Max();
        var planWidth = _accounts
            .Select(account => PlanBadgePresentation.Width(PlanBadgePresentation.Label(account.Plan)))
            .DefaultIfEmpty(0)
            .Max();
        var quotaTexts = _accounts
            .Select(QuotaText)
            .Where(text => text is not null)
            .Select(text => text!)
            .ToArray();
        var quotaWidth = quotaTexts
            .Select(text => MeasureText(measurement, text, _quotaFont))
            .DefaultIfEmpty(0)
            .Max();

        _emailColumnWidth = Math.Max(LogicalMinimumEmailWidth, emailWidth + 4);
        _planColumnWidth = Math.Max(
            LogicalMinimumPlanWidth,
            (int)Math.Ceiling(planWidth) + 4);
        _quotaColumnWidth = quotaTexts.Length == 0
            ? 0
            : Math.Max(LogicalMinimumQuotaWidth, quotaWidth + 4);

        var rowWidth = (LogicalContentPadding * 2)
            + LogicalMarkerToEmailGap
            + _emailColumnWidth
            + LogicalColumnGap
            + _planColumnWidth
            + (_quotaColumnWidth > 0 ? LogicalColumnGap + _quotaColumnWidth : 0);
        var textWidth = headingWidth + LogicalContentPadding * 2;
        var width = Math.Clamp(
            Math.Max(rowWidth, textWidth),
            LogicalMinimumBodyWidth,
            LogicalBodyWidth);

        var fixedWidth = (LogicalContentPadding * 2)
            + LogicalMarkerToEmailGap
            + LogicalColumnGap
            + _planColumnWidth
            + (_quotaColumnWidth > 0 ? LogicalColumnGap + _quotaColumnWidth : 0);
        _emailColumnWidth = Math.Max(1, Math.Min(_emailColumnWidth, width - fixedWidth));
        return width;
    }

    private static int MeasureText(Graphics graphics, string value, Font font) =>
        Math.Max(0, (int)Math.Ceiling(graphics.MeasureString(value, font).Width));

    private void DrawPlanBadge(
        Graphics graphics,
        CodexAccountInfo account,
        RectangleF bounds,
        Brush fallbackBrush)
    {
        var label = PlanBadgePresentation.Label(account.Plan);
        if (!PlanBadgePresentation.TryGetStyle(label, out var style))
        {
            DrawUntrimmedText(
                graphics,
                CodexAccountFormatting.PlanLabel(account.Plan),
                _planFont,
                fallbackBrush,
                bounds,
                StringAlignment.Near);
            return;
        }

        var tagBounds = new RectangleF(
            bounds.X,
            bounds.Y + (bounds.Height - 13) / 2,
            PlanBadgePresentation.Width(label),
            13);
        using var tagFill = new SolidBrush(style.Fill);
        using var tagBorder = new Pen(style.Border, 1);
        using var tagPath = RoundedRectangle(tagBounds, 4);
        graphics.FillPath(tagFill, tagPath);
        graphics.DrawPath(tagBorder, tagPath);
        using var tagTextBrush = new SolidBrush(style.Text);
        DrawUntrimmedText(graphics, label, _planFont, tagTextBrush, tagBounds, StringAlignment.Center);
    }

    private static string AccountIdentity(CodexAccountInfo account) =>
        string.Equals(
            CodexAccountFormatting.PlanLabel(account.Plan),
            "API key",
            StringComparison.OrdinalIgnoreCase)
            ? $"API · {Math.Max(1, account.AccountCount)}"
            : CodexAccountFormatting.MaskEmail(account.Email);

    private static int BodyHeight(int accountCount) =>
        LogicalTopPadding
        + LogicalHeadingHeight
        + LogicalRowsGap
        + Math.Max(1, accountCount) * LogicalRowHeight
        + LogicalBottomPadding;

    private string? QuotaText(CodexAccountInfo account)
    {
        if (string.Equals(
                CodexAccountFormatting.PlanLabel(account.Plan),
                "API key",
                StringComparison.OrdinalIgnoreCase))
        {
            return null;
        }

        var quota = QuotaFor(account);
        var windows = quota?.Windows
            .Where(window => window.UsedPercent is not null)
            .OrderBy(window => window.Duration)
            .Take(2)
            .Select(window =>
                $"{QuotaDisplayFormatting.FormatWindowShort(window)} {FormatRemaining(window.UsedPercent!.Value)}")
            .ToArray() ?? [];
        return windows.Length == 0 ? "—" : string.Join(" · ", windows);
    }

    private CodexAccountQuota? QuotaFor(CodexAccountInfo account) =>
        _quotas.FirstOrDefault(quota =>
            string.Equals(quota.AccountId, account.AccountId, StringComparison.Ordinal));

    private static string FormatRemaining(double usedPercent)
    {
        return PercentFormat.RemainingFromUsed(usedPercent);
    }

    protected override SizeF LogicalBodySize => new(_logicalBodyWidth, _logicalBodyHeight);

    private static GraphicsPath RoundedRectangle(RectangleF bounds, float radius) => UiPaint.RoundedPath(bounds, radius);

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _headingFont.Dispose();
            _rowFont.Dispose();
            _planFont.Dispose();
            _quotaFont.Dispose();
            _markerFont.Dispose();
        }
        base.Dispose(disposing);
    }
}
