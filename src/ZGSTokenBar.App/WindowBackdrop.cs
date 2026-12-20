using System.Runtime.InteropServices;

namespace ZGSTokenBar.App;

internal static class WindowBackdrop
{
    private const int DwmwaWindowCornerPreference = 33;
    private const int DwmwaBorderColor = 34;
    private const int DwmwcpDoNotRound = 1;
    private const int DwmwaColorNone = unchecked((int)0xFFFFFFFE);

    /// <summary>
    /// Prepares a per-pixel-alpha (layered) window that paints its own opaque card: DWM rounding
    /// and border are turned off and no blur is requested.
    /// </summary>
    public static bool TryPrepareLayered(IntPtr handle)
    {
        if (handle == IntPtr.Zero || !OperatingSystem.IsWindows()) return false;
        try
        {
            var corner = DwmwcpDoNotRound;
            _ = DwmSetWindowAttribute(handle, DwmwaWindowCornerPreference, ref corner, sizeof(int));
            var border = DwmwaColorNone;
            return DwmSetWindowAttribute(handle, DwmwaBorderColor, ref border, sizeof(int)) == 0;
        }
        catch (Exception error) when (error is DllNotFoundException or EntryPointNotFoundException)
        {
            return false;
        }
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr window, int attribute, ref int value, int valueSize);
}

/// <summary>Pushes a 32bpp ARGB bitmap to a WS_EX_LAYERED window with per-pixel alpha.</summary>
internal static class LayeredWindow
{
    public const int ExStyle = 0x00080000;
    private const int GwlExStyle = -20;
    private const int UlwAlpha = 2;
    private const byte AcSrcOver = 0;
    private const byte AcSrcAlpha = 1;

    public static bool Update(IntPtr handle, Bitmap bitmap, bool resetStyle = false)
    {
        if (handle == IntPtr.Zero || !OperatingSystem.IsWindows()) return false;
        if (resetStyle)
        {
            var exStyle = GetWindowLongPtr(handle, GwlExStyle).ToInt64();
            SetWindowLongPtr(handle, GwlExStyle, new IntPtr(exStyle & ~ExStyle));
            SetWindowLongPtr(handle, GwlExStyle, new IntPtr(exStyle | ExStyle));
        }
        var screen = GetDC(IntPtr.Zero);
        var memory = CreateCompatibleDC(screen);
        var hbitmap = IntPtr.Zero;
        var previous = IntPtr.Zero;
        try
        {
            hbitmap = bitmap.GetHbitmap(Color.FromArgb(0));
            previous = SelectObject(memory, hbitmap);
            var size = new NativeSize { Width = bitmap.Width, Height = bitmap.Height };
            var source = new NativePoint();
            var blend = new BlendFunction
            {
                BlendOp = AcSrcOver,
                BlendFlags = 0,
                SourceConstantAlpha = 255,
                AlphaFormat = AcSrcAlpha,
            };
            return UpdateLayeredWindow(handle, screen, IntPtr.Zero, ref size, memory, ref source, 0, ref blend, UlwAlpha);
        }
        finally
        {
            if (previous != IntPtr.Zero) SelectObject(memory, previous);
            if (hbitmap != IntPtr.Zero) DeleteObject(hbitmap);
            DeleteDC(memory);
            ReleaseDC(IntPtr.Zero, screen);
        }
    }

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool UpdateLayeredWindow(
        IntPtr window,
        IntPtr destination,
        IntPtr destinationPoint,
        ref NativeSize size,
        IntPtr source,
        ref NativePoint sourcePoint,
        int colorKey,
        ref BlendFunction blend,
        int flags);

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    private static extern IntPtr GetWindowLongPtr(IntPtr window, int index);

    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")]
    private static extern IntPtr SetWindowLongPtr(IntPtr window, int index, IntPtr value);

    [DllImport("user32.dll")]
    private static extern IntPtr GetDC(IntPtr window);

    [DllImport("user32.dll")]
    private static extern int ReleaseDC(IntPtr window, IntPtr dc);

    [DllImport("gdi32.dll")]
    private static extern IntPtr CreateCompatibleDC(IntPtr dc);

    [DllImport("gdi32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DeleteDC(IntPtr dc);

    [DllImport("gdi32.dll")]
    private static extern IntPtr SelectObject(IntPtr dc, IntPtr value);

    [DllImport("gdi32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DeleteObject(IntPtr value);

    [StructLayout(LayoutKind.Sequential)]
    private struct NativeSize
    {
        public int Width;
        public int Height;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct NativePoint
    {
        public int X;
        public int Y;
    }

    [StructLayout(LayoutKind.Sequential, Pack = 1)]
    private struct BlendFunction
    {
        public byte BlendOp;
        public byte BlendFlags;
        public byte SourceConstantAlpha;
        public byte AlphaFormat;
    }
}
