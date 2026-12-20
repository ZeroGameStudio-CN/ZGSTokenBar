using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

/// <summary>Service sections: API-service cards without quota windows.</summary>
internal sealed partial class QuotaPopoverForm
{
    private void DrawServiceContent(
        Graphics graphics,
        RectangleF body,
        QuotaPopoverContent content)
    {
        var x = body.X;
        var y = body.Y;
        graphics.DrawImage(_providerLogo!, new RectangleF(x + 12, y + 10, 24, 24));
        using var titleBrush = new SolidBrush(UiPalette.Slate100);
        using var mutedBrush = new SolidBrush(UiPalette.Slate400);
        using var valueBrush = new SolidBrush(UiPalette.Teal300);
        UiPaint.Text(
            graphics,
            content.Card.DisplayLabel,
            _titleFont,
            titleBrush,
            new RectangleF(x + 44, y + 8, body.Width - 118, 14),
            StringAlignment.Near);
        UiPaint.Text(
            graphics,
            _text.ApiServiceConfigured,
            _subtitleFont,
            mutedBrush,
            new RectangleF(x + 44, y + 22, body.Width - 118, 13),
            StringAlignment.Near);

        var statusBounds = new RectangleF(body.Right - 62, y + 9, 50, 16);
        using var statusFill = new SolidBrush(BackgroundTheme.QuotaGroup);
        using var statusBorder = new Pen(UiPalette.Slate600, 1);
        using var statusPath = UiPaint.RoundedPath(statusBounds, 5);
        graphics.FillPath(statusFill, statusPath);
        graphics.DrawPath(statusBorder, statusPath);
        UiPaint.Text(
            graphics,
            content.Pinned ? _text.Pinned : _text.Preview,
            _statusFont,
            mutedBrush,
            statusBounds,
            StringAlignment.Center);

        UiPaint.Text(
            graphics,
            _text.ApiServiceConfigured,
            _valueFont,
            valueBrush,
            new RectangleF(x + 12, y + 42, body.Width - 24, 23),
            StringAlignment.Near);
        UiPaint.Text(
            graphics,
            _text.ApiServiceNoQuota,
            _detailFont,
            mutedBrush,
            new RectangleF(x + 12, y + 78, body.Width - 24, 18),
            StringAlignment.Near);
        UiPaint.Text(
            graphics,
            content.Pinned ? _text.ClosePinnedHint : _text.PinHint,
            _subtitleFont,
            mutedBrush,
            new RectangleF(body.Right - 112, y + 132, 100, 10),
            StringAlignment.Far);
    }
}
