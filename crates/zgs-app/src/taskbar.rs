use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GA_PARENT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, HWND_TOP, HWND_TOPMOST, IsHungAppWindow, IsWindow,
    IsWindowVisible, SM_REMOTESESSION, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageTimeoutW, SetParent,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_NULL, WS_CHILD, WS_EX_LAYERED,
    WS_EX_NOPARENTNOTIFY, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;
use zgs_core::ipc::UiBounds;

#[derive(Debug, Clone)]
pub struct TaskbarHostState {
    pub embedded: bool,
    pub status: String,
    pub last_failure: Option<String>,
    pub remote_session: bool,
    pub dpi: u32,
    pub saved_styles: Option<(isize, isize)>,
    pub taskbar_hwnd: HWND,
    pub last_bounds: UiBounds,
}

impl Default for TaskbarHostState {
    fn default() -> Self {
        Self {
            embedded: false,
            status: "floating".into(),
            last_failure: None,
            remote_session: false,
            dpi: 96,
            saved_styles: None,
            taskbar_hwnd: HWND::default(),
            last_bounds: UiBounds::default(),
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn find_primary_taskbar() -> Option<HWND> {
    let cls = wide("Shell_TrayWnd");
    unsafe {
        let hwnd = FindWindowW(PCWSTR(cls.as_ptr()), None).ok()?;
        if !hwnd.0.is_null() && IsWindowVisible(hwnd).as_bool() {
            Some(hwnd)
        } else {
            None
        }
    }
}

pub fn is_taskbar_responsive(tray: HWND) -> bool {
    unsafe {
        if tray.0.is_null() || !IsWindow(Some(tray)).as_bool() || IsHungAppWindow(tray).as_bool() {
            return false;
        }
        let mut res = 0usize;
        SendMessageTimeoutW(
            tray,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            250,
            Some(&mut res),
        ) != LRESULT(0)
    }
}

pub fn is_remote_session() -> bool {
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

pub fn window_dpi(hwnd: HWND) -> u32 {
    unsafe {
        let d = GetDpiForWindow(hwnd);
        if d >= 96 { d } else { 96 }
    }
}

/// Compute ideal clear slot inside the primary taskbar (left of the centered Win11 app icons
/// or left of the system tray `TrayNotifyWnd`), returning physical screen bounds + taskbar DPI.
pub fn compute_dock_placement(
    logical_width: i32,
    logical_height: i32,
    want_embed: bool,
) -> Option<(HWND, UiBounds, u32, bool)> {
    let tray = find_primary_taskbar()?;
    let dpi = window_dpi(tray);
    let scale = dpi as f32 / 96.0;
    let phys_w = ((logical_width as f32) * scale).round() as i32;
    let mut tb_rect = RECT::default();
    unsafe {
        GetWindowRect(tray, &mut tb_rect).ok()?;
    }
    let tb_w = tb_rect.right - tb_rect.left;
    let tb_h = tb_rect.bottom - tb_rect.top;
    if tb_w <= 100 || tb_h <= 24 {
        return None;
    }
    let phys_h = (((logical_height as f32) * scale).round() as i32).min(tb_h - 4).max(24);
    let y = tb_rect.top + (tb_h - phys_h) / 2;

    // Locate TrayNotifyWnd (right system tray) and ReBarWindow32 / MSTaskSwWClass if present.
    let tray_notify_cls = wide("TrayNotifyWnd");
    let notify_rect = unsafe {
        FindWindowExW(Some(tray), None, PCWSTR(tray_notify_cls.as_ptr()), None)
            .ok()
            .and_then(|h| {
                let mut r = RECT::default();
                GetWindowRect(h, &mut r).ok().map(|_| r)
            })
    };

    // Place cleanly at the left edge of the primary taskbar (Windows 11 centered taskbar clear zone)
    // when wide enough, otherwise snug left of TrayNotifyWnd.
    let margin = (6.0 * scale).round() as i32;
    let max_right = notify_rect
        .map(|r| r.left - margin)
        .unwrap_or(tb_rect.right - margin);
    let x = if tb_w >= phys_w * 3 {
        tb_rect.left + margin
    } else {
        (max_right - phys_w).max(tb_rect.left + margin)
    };

    let bounds = UiBounds {
        x,
        y,
        width: phys_w.min((max_right - tb_rect.left - margin).max(120)),
        height: phys_h,
    };
    let can_embed = want_embed && !is_remote_session() && is_taskbar_responsive(tray);
    Some((tray, bounds, dpi, can_embed))
}

/// Synchronize dock window parenting & bounds into `Shell_TrayWnd` (or top-level overlay on RDP/fallback).
pub fn sync_dock_window(
    dock_hwnd: HWND,
    state: &mut TaskbarHostState,
    logical_width: i32,
    logical_height: i32,
    want_embed: bool,
) {
    state.remote_session = is_remote_session();
    let Some((tray, bounds, dpi, can_embed)) =
        compute_dock_placement(logical_width, logical_height, want_embed)
    else {
        state.status = "taskbar-unavailable".into();
        return;
    };
    state.dpi = dpi;
    state.taskbar_hwnd = tray;

    if can_embed {
        let already_parent = unsafe { GetAncestor(dock_hwnd, GA_PARENT) == tray };
        if !already_parent {
            if let Err(reason) = attach_child(dock_hwnd, tray, state) {
                state.embedded = false;
                state.status = "overlay:embed-unavailable".into();
                state.last_failure = Some(reason);
                place_topmost(dock_hwnd, bounds);
                state.last_bounds = bounds;
                return;
            }
        }
        state.embedded = true;
        state.status = "embedded".into();
        state.last_failure = None;
        if !already_parent
            || state.last_bounds.x != bounds.x
            || state.last_bounds.y != bounds.y
            || state.last_bounds.width != bounds.width
            || state.last_bounds.height != bounds.height
        {
            place_child(dock_hwnd, tray, bounds);
        }
    } else {
        if state.embedded {
            detach_child(dock_hwnd, state);
        }
        state.embedded = false;
        state.status = if !want_embed {
            "overlay:disabled".into()
        } else if state.remote_session {
            "overlay:remote-session".into()
        } else {
            "overlay:unresponsive".into()
        };
        if state.last_bounds.x != bounds.x
            || state.last_bounds.y != bounds.y
            || state.last_bounds.width != bounds.width
            || state.last_bounds.height != bounds.height
        {
            place_topmost(dock_hwnd, bounds);
        }
    }
    state.last_bounds = bounds;
}

fn attach_child(child: HWND, parent: HWND, state: &mut TaskbarHostState) -> Result<(), String> {
    unsafe {
        let style = GetWindowLongPtrW(child, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(child, GWL_EXSTYLE);
        if state.saved_styles.is_none() {
            state.saved_styles = Some((style, ex_style));
        }
        let had_layered = (ex_style & (WS_EX_LAYERED.0 as isize)) != 0;
        let child_style = (style | WS_CHILD.0 as isize) & !(WS_POPUP.0 as isize);
        let child_ex_base = (ex_style & !(WS_EX_TOPMOST.0 as isize)) | WS_EX_NOPARENTNOTIFY.0 as isize;
        // Strip WS_EX_LAYERED before SetParent so Windows 11 does not reject reparenting with ERROR_INVALID_PARAMETER,
        // then restore WS_EX_LAYERED afterward so UpdateLayeredWindow composites cleanly above Shell_TrayWnd XAML Island!
        if had_layered {
            SetWindowLongPtrW(child, GWL_EXSTYLE, ex_style & !(WS_EX_LAYERED.0 as isize));
        }
        SetWindowLongPtrW(child, GWL_STYLE, child_style);
        SetWindowLongPtrW(child, GWL_EXSTYLE, child_ex_base & !(WS_EX_LAYERED.0 as isize));
        let _ = SetParent(child, Some(parent));
        if GetAncestor(child, GA_PARENT) != parent {
            let _ = SetParent(child, None);
            SetWindowLongPtrW(child, GWL_STYLE, style);
            SetWindowLongPtrW(child, GWL_EXSTYLE, ex_style);
            return Err("setparent-failed".into());
        }
        if had_layered {
            SetWindowLongPtrW(child, GWL_EXSTYLE, child_ex_base | WS_EX_LAYERED.0 as isize);
        }
        Ok(())
    }
}

pub fn detach_child(child: HWND, state: &mut TaskbarHostState) {
    unsafe {
        let _ = SetParent(child, None);
        if let Some((style, ex_style)) = state.saved_styles.take() {
            SetWindowLongPtrW(child, GWL_STYLE, style);
            SetWindowLongPtrW(child, GWL_EXSTYLE, ex_style);
        }
        state.embedded = false;
    }
}

fn place_child(child: HWND, parent: HWND, bounds: UiBounds) {
    unsafe {
        let mut pt = POINT { x: bounds.x, y: bounds.y };
        if ScreenToClient(parent, &mut pt).as_bool() {
            let _ = SetWindowPos(
                child,
                Some(HWND_TOP),
                pt.x,
                pt.y,
                bounds.width,
                bounds.height,
                SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = ShowWindow(child, SW_SHOWNOACTIVATE);
        }
    }
}

fn place_topmost(hwnd: HWND, bounds: UiBounds) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOZORDER,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

pub fn get_window_screen_bounds(hwnd: HWND) -> UiBounds {
    let mut r = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_ok() {
            return UiBounds {
                x: r.left,
                y: r.top,
                width: r.right - r.left,
                height: r.bottom - r.top,
            };
        }
    }
    UiBounds::default()
}
