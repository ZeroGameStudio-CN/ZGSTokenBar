use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
pub(crate) mod legacy;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow, ScreenToClient,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomationElement,
    TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId,
    UIA_ProcessIdPropertyId,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GA_PARENT, GW_HWNDNEXT, GW_HWNDPREV, GWL_EXSTYLE, GWL_STYLE,
    GetAncestor, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_TOP, HWND_TOPMOST,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, SM_REMOTESESSION, SMTO_ABORTIFHUNG,
    SMTO_ERRORONEXIT, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW, SetParent, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WM_NULL, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOPARENTNOTIFY, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;
use zgs_core::ipc::UiBounds;

#[derive(Debug, Clone)]
pub struct TaskbarCandidate {
    pub hwnd: HWND,
    pub rect: RECT,
    pub monitor_rect: RECT,
    pub monitor_key: String,
    pub dpi: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone)]
struct OccupancyCache {
    tray_hwnd: isize,
    tb_rect: (i32, i32, i32, i32),
    captured_at: Instant,
    occupied: Vec<(i32, i32)>,
}

struct UiaProbeRequest {
    tray_hwnd: isize,
    tb_rect: RECT,
    rect_key: (i32, i32, i32, i32),
}

/// Persistent single-flight lazy MTA UIA worker thread.
/// Reuses one MTA COM apartment + `CUIAutomation8` instance across ticks and caps in-flight
/// requests at 1 so a hung Explorer taskbar can never pile up OS threads.
#[derive(Debug)]
struct UiaOccupancyWorker {
    req_tx: mpsc::SyncSender<UiaProbeRequest>,
    latest: Arc<Mutex<Option<OccupancyCache>>>,
    in_flight: Arc<AtomicBool>,
}

impl UiaOccupancyWorker {
    fn spawn() -> Option<Self> {
        let (req_tx, req_rx) = mpsc::sync_channel::<UiaProbeRequest>(1);
        let latest = Arc::new(Mutex::new(None));
        let in_flight = Arc::new(AtomicBool::new(false));
        let latest_bg = latest.clone();
        let in_flight_bg = in_flight.clone();
        std::thread::Builder::new()
            .name("tray-occupancy-uia".into())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return;
                }
                let mut uia: Option<IUIAutomation> = None;
                while let Ok(req) = req_rx.recv() {
                    let occupied = probe_taskbar_occupied_with(
                        &mut uia,
                        HWND(req.tray_hwnd as *mut _),
                        req.tb_rect,
                    );
                    let snap = OccupancyCache {
                        tray_hwnd: req.tray_hwnd,
                        tb_rect: req.rect_key,
                        occupied,
                        captured_at: Instant::now(),
                    };
                    *latest_bg.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap);
                    in_flight_bg.store(false, Ordering::Release);
                }
                // Release COM interface before uninitializing the MTA apartment.
                drop(uia);
                unsafe {
                    CoUninitialize();
                }
            })
            .ok()?;
        Some(Self {
            req_tx,
            latest,
            in_flight,
        })
    }

    fn take_latest(&self) -> Option<OccupancyCache> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn clear_latest(&self) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn try_request(&self, req: UiaProbeRequest) -> Result<bool, ()> {
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return Ok(false);
        }
        match self.req_tx.try_send(req) {
            Ok(()) => Ok(true),
            Err(mpsc::TrySendError::Full(_)) => {
                self.in_flight.store(false, Ordering::Release);
                Ok(false)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.in_flight.store(false, Ordering::Release);
                Err(())
            }
        }
    }
}

#[derive(Debug)]
pub struct TaskbarHostState {
    pub embedded: bool,
    pub fullscreen_hidden: bool,
    pub status: String,
    pub last_failure: Option<String>,
    pub remote_session: bool,
    pub dpi: u32,
    pub saved_styles: Option<(isize, isize)>,
    pub taskbar_hwnd: HWND,
    pub monitor_key: Option<String>,
    pub max_clear_logical_width: Option<i32>,
    pub last_bounds: UiBounds,
    pub hung_ticks: u8,
    occupancy_cache: Option<OccupancyCache>,
    uia_worker: Option<UiaOccupancyWorker>,
}

impl Default for TaskbarHostState {
    fn default() -> Self {
        Self {
            embedded: false,
            fullscreen_hidden: false,
            status: "floating".into(),
            last_failure: None,
            remote_session: false,
            dpi: 96,
            saved_styles: None,
            taskbar_hwnd: HWND::default(),
            monitor_key: None,
            max_clear_logical_width: None,
            last_bounds: UiBounds::default(),
            hung_ticks: 0,
            occupancy_cache: None,
            uia_worker: None,
        }
    }
}

impl TaskbarHostState {
    pub fn invalidate_cache(&mut self) {
        self.occupancy_cache = None;
        if let Some(worker) = &self.uia_worker {
            worker.clear_latest();
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn monitor_rect_for_window(hwnd: HWND) -> RECT {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT::default()
        }
    }
}

fn monitor_rect_for_point(x: i32, y: i32) -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT::default()
        }
    }
}

fn make_monitor_key(r: RECT) -> String {
    format!("{},{},{}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top)
}

/// Stable multi-monitor topology key combining sorted physical monitor bounds and session class (`console` / `rdp`).
pub fn display_topology_key(remote_session: bool) -> String {
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> windows::core::BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<String>) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
            let r = mi.rcMonitor;
            list.push(format!("{},{},{}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top));
        }
        windows::core::BOOL(1)
    }

    let mut rects: Vec<String> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut rects as *mut Vec<String> as isize),
        );
    }
    rects.sort();
    let cls = if remote_session { "rdp" } else { "console" };
    format!("{cls}:{}", rects.join("|"))
}

/// Clamp floating dock coordinates into the nearest visible monitor work area so unplugging
/// a secondary monitor or switching resolutions never strands the dock off-screen.
pub fn clamp_floating_bounds(x: i32, y: i32, width: i32, height: i32) -> (i32, i32) {
    unsafe {
        let cx = x + width / 2;
        let cy = y + height / 2;
        let hmon = MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let wa = mi.rcWork;
            let max_x = (wa.right - width).max(wa.left);
            let max_y = (wa.bottom - height).max(wa.top);
            return (x.clamp(wa.left, max_x), y.clamp(wa.top, max_y));
        }
    }
    (x, y)
}

/// Discover primary `Shell_TrayWnd` and all visible secondary monitor taskbars (`Shell_SecondaryTrayWnd`).
pub fn find_all_taskbars() -> Vec<TaskbarCandidate> {
    let mut out = Vec::new();
    let push_if_valid = |out: &mut Vec<TaskbarCandidate>, hwnd: HWND, is_primary: bool| {
        if hwnd.0.is_null() || !unsafe { IsWindowVisible(hwnd).as_bool() } {
            return;
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect).is_err() } {
            return;
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 100 || h <= 24 {
            return;
        }
        let mon = monitor_rect_for_window(hwnd);
        let dpi = window_dpi(hwnd);
        out.push(TaskbarCandidate {
            hwnd,
            rect,
            monitor_rect: mon,
            monitor_key: make_monitor_key(mon),
            dpi,
            is_primary,
        });
    };

    let pri_cls = wide("Shell_TrayWnd");
    if let Ok(h) = unsafe { FindWindowW(PCWSTR(pri_cls.as_ptr()), None) } {
        push_if_valid(&mut out, h, true);
    }

    let sec_cls = wide("Shell_SecondaryTrayWnd");
    let mut prev: Option<HWND> = None;
    for _ in 0..16 {
        let next = unsafe { FindWindowExW(None, prev, PCWSTR(sec_cls.as_ptr()), None).ok() };
        let Some(h) = next.filter(|h| !h.0.is_null()) else {
            break;
        };
        push_if_valid(&mut out, h, false);
        prev = Some(h);
    }
    out
}

/// Find the taskbar (primary or secondary) whose horizontal band is within `snap_dist` px of the dragged rect.
pub fn find_taskbar_near_rect(x: i32, y: i32, width: i32, height: i32, snap_dist: i32) -> Option<TaskbarCandidate> {
    let cx = x + width / 2;
    let mut best: Option<(i32, TaskbarCandidate)> = None;
    for tb in find_all_taskbars() {
        if cx < tb.rect.left - snap_dist || cx > tb.rect.right + snap_dist {
            continue;
        }
        let dist_y = if y + height < tb.rect.top {
            tb.rect.top - (y + height)
        } else if y > tb.rect.bottom {
            y - tb.rect.bottom
        } else {
            0
        };
        if dist_y <= snap_dist && best.as_ref().is_none_or(|(d, _)| dist_y < *d) {
            best = Some((dist_y, tb));
        }
    }
    best.map(|(_, tb)| tb)
}

pub fn select_taskbar(preferred_monitor_key: Option<&str>) -> Option<TaskbarCandidate> {
    let all = find_all_taskbars();
    if let Some(key) = preferred_monitor_key.filter(|k| !k.trim().is_empty())
        && let Some(found) = all.iter().find(|t| t.monitor_key == key)
    {
        return Some(found.clone());
    }
    all.into_iter().next()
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
            120,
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

/// Detect whether a fullscreen application/video/game occupies `monitor_rect`.
pub fn is_monitor_fullscreen(own_hwnd: HWND, monitor_rect: RECT) -> bool {
    if monitor_rect.right <= monitor_rect.left || monitor_rect.bottom <= monitor_rect.top {
        return false;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null()
            || fg == own_hwnd
            || !IsWindowVisible(fg).as_bool()
            || IsIconic(fg).as_bool()
        {
            return false;
        }
        let mut fg_pid = 0u32;
        let _ = GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        if fg_pid == std::process::id() {
            return false;
        }
        let mut cls_buf = [0u16; 64];
        let len = GetClassNameW(fg, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..len]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
                | "XamlExplorerHostIslandWindow"
                | "MultitaskingViewFrame"
                | "NotifyIconOverflowWindow"
                | "TaskListThumbnailWnd"
                | "Shell_InputSwitchTopLevelWindow"
        ) {
            return false;
        }
        let fg_mon = monitor_rect_for_window(fg);
        if fg_mon.left != monitor_rect.left
            || fg_mon.top != monitor_rect.top
            || fg_mon.right != monitor_rect.right
            || fg_mon.bottom != monitor_rect.bottom
        {
            return false;
        }
        let mut fg_rc = RECT::default();
        if GetWindowRect(fg, &mut fg_rc).is_err() {
            return false;
        }
        fg_rc.left <= monitor_rect.left
            && fg_rc.top <= monitor_rect.top
            && fg_rc.right >= monitor_rect.right
            && fg_rc.bottom >= monitor_rect.bottom
    }
}

/// Fast Win32-only child-window taskbar occupancy probe (zero COM/UIA; safe on STA UI thread).
fn probe_taskbar_win32_fast(tray: HWND, tb_rect: RECT) -> Vec<(i32, i32)> {
    let mut occupied = Vec::new();
    let tray_notify_cls = wide("TrayNotifyWnd");
    unsafe {
        if let Ok(h) = FindWindowExW(Some(tray), None, PCWSTR(tray_notify_cls.as_ptr()), None) {
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_ok() && r.right > r.left {
                occupied.push((r.left.max(tb_rect.left), r.right.min(tb_rect.right)));
            }
        }
    }
    for cls_name in ["Start", "TrayButton", "MSTaskSwWClass"] {
        let w = wide(cls_name);
        unsafe {
            if let Ok(h) = FindWindowExW(Some(tray), None, PCWSTR(w.as_ptr()), None) {
                let mut r = RECT::default();
                if IsWindowVisible(h).as_bool() && GetWindowRect(h, &mut r).is_ok() {
                    let l = r.left.max(tb_rect.left);
                    let ri = r.right.min(tb_rect.right);
                    // Ignore full-width container wrappers (>85% of taskbar width)
                    if ri > l && (ri - l) < ((tb_rect.right - tb_rect.left) * 85 / 100) {
                        occupied.push((l, ri));
                    }
                }
            }
        }
    }
    merge_intervals(occupied)
}

/// Probe horizontal occupied bands `(left, right)` on a taskbar using a reused Win11
/// UIAutomation instance (with fast Win32 child-window fallback) so the dock never overlaps Start,
/// pinned app icons, or TrayNotifyWnd. Always invoke from the persistent MTA worker thread.
fn probe_taskbar_occupied_with(
    uia_slot: &mut Option<IUIAutomation>,
    tray: HWND,
    tb_rect: RECT,
) -> Vec<(i32, i32)> {
    let mut occupied = Vec::new();
    let tray_notify_cls = wide("TrayNotifyWnd");
    unsafe {
        if let Ok(h) = FindWindowExW(Some(tray), None, PCWSTR(tray_notify_cls.as_ptr()), None) {
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_ok() && r.right > r.left {
                occupied.push((r.left.max(tb_rect.left), r.right.min(tb_rect.right)));
            }
        }
    }

    if let Some(uia_bands) = probe_taskbar_uia_occupied_with(uia_slot, tray, tb_rect) {
        occupied.extend(uia_bands);
        merge_intervals(occupied)
    } else {
        probe_taskbar_win32_fast(tray, tb_rect)
    }
}

fn probe_taskbar_uia_occupied_with(
    uia_slot: &mut Option<IUIAutomation>,
    tray: HWND,
    tb_rect: RECT,
) -> Option<Vec<(i32, i32)>> {
    let mut shell_pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(tray, Some(&mut shell_pid));
    }
    if shell_pid == 0 {
        return None;
    }
    unsafe {
        if uia_slot.is_none() {
            *uia_slot = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok();
        }
        let uia = uia_slot.as_ref()?;
        let res = (|| -> Option<Vec<(i32, i32)>> {
            let req = uia.CreateCacheRequest().ok()?;
            let raw_cond = uia.RawViewCondition().ok()?;
            req.SetTreeFilter(&raw_cond).ok()?;
            req.SetTreeScope(TreeScope_Subtree).ok()?;
            req.SetAutomationElementMode(AutomationElementMode_None).ok()?;
            for prop in [
                UIA_ProcessIdPropertyId,
                UIA_AutomationIdPropertyId,
                UIA_ControlTypePropertyId,
                UIA_IsKeyboardFocusablePropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_BoundingRectanglePropertyId,
            ] {
                req.AddProperty(prop).ok()?;
            }
            let root = uia.ElementFromHandleBuildCache(tray, &req).ok()?;
            let mut remaining = 512usize;
            let mut start_seen = false;
            let mut bands = Vec::new();
            walk_uia_taskbar(
                &root,
                shell_pid as i32,
                tb_rect,
                0,
                &mut remaining,
                &mut start_seen,
                &mut bands,
            );
            (start_seen || !bands.is_empty()).then_some(bands)
        })();
        if res.is_none() {
            // Drop potentially stale COM proxy after Explorer restart so next tick recreates it.
            *uia_slot = None;
        }
        res
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_uia_taskbar(
    elem: &IUIAutomationElement,
    shell_pid: i32,
    tb_rect: RECT,
    depth: usize,
    remaining: &mut usize,
    start_seen: &mut bool,
    bands: &mut Vec<(i32, i32)>,
) {
    if depth > 12 || *remaining == 0 {
        return;
    }
    *remaining -= 1;
    unsafe {
        let Ok(pid) = elem.CachedProcessId() else {
            return;
        };
        if pid != shell_pid {
            return;
        }
        let offscreen = elem.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
        let auto_id = elem
            .CachedAutomationId()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let ctrl_type = elem.CachedControlType().map(|c| c.0).unwrap_or(0);
        let focusable = elem
            .CachedIsKeyboardFocusable()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let is_target = focusable
            || matches!(
                ctrl_type,
                50000 | 50002 | 50003 | 50004 | 50005 | 50011 | 50013 | 50019 | 50031
            );
        // Do NOT treat `TaskbarFrameRepeater` itself as a single occupied span: on Win11 XAML
        // taskbars it spans from Start all the way to the right edge of the monitor (~90% width),
        // swallowing the entire clear gap between centered app buttons and `TrayNotifyWnd`.
        // Its actual interactive children (`StartButton`, app buttons, search, tray icons) are
        // individually collected below with the `< 85%` width guard.
        if !offscreen
            && (is_target || auto_id == "StartButton")
            && let Ok(r) = elem.CachedBoundingRectangle()
        {
            let l = r.left.max(tb_rect.left);
            let ri = r.right.min(tb_rect.right);
            let t = r.top.max(tb_rect.top);
            let b = r.bottom.min(tb_rect.bottom);
            if ri > l && b > t {
                if auto_id == "StartButton" {
                    *start_seen = true;
                    bands.push((l, ri));
                } else if (ri - l) < ((tb_rect.right - tb_rect.left) * 85 / 100) {
                    bands.push((l, ri));
                }
            }
        }
        let Ok(children) = elem.GetCachedChildren() else {
            return;
        };
        let Ok(len) = children.Length() else { return };
        for i in 0..len {
            if *remaining == 0 {
                break;
            }
            if let Ok(child) = children.GetElement(i) {
                walk_uia_taskbar(
                    &child,
                    shell_pid,
                    tb_rect,
                    depth + 1,
                    remaining,
                    start_seen,
                    bands,
                );
            }
        }
    }
}

fn merge_intervals(mut intervals: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    intervals.retain(|(l, r)| r > l);
    intervals.sort_by_key(|&(l, _)| l);
    let mut merged: Vec<(i32, i32)> = Vec::new();
    for (l, r) in intervals {
        if let Some(last) = merged.last_mut()
            && l <= last.1 + 4
        {
            last.1 = last.1.max(r);
            continue;
        }
        merged.push((l, r));
    }
    merged
}

/// Pure horizontal gap solver: avoids occupied taskbar spans (`Start`, app buttons, `TrayNotifyWnd`)
/// and returns `(chosen_x, max_clear_gap_px)`.
pub fn pick_clear_x(
    tb_left: i32,
    tb_right: i32,
    occupied: &[(i32, i32)],
    margin: i32,
    phys_w: i32,
    custom_x: Option<i32>,
) -> (i32, i32) {
    let mut gaps: Vec<(i32, i32)> = Vec::new();
    let mut cursor = tb_left + margin;
    let right_limit = (tb_right - margin).max(cursor);

    for &(ol, or) in occupied {
        let gap_r = (ol - margin).min(right_limit);
        if gap_r > cursor {
            gaps.push((cursor, gap_r));
        }
        cursor = cursor.max(or + margin);
    }
    if right_limit > cursor {
        gaps.push((cursor, right_limit));
    }

    let max_gap = gaps.iter().map(|(l, r)| r - l).max().unwrap_or(0);
    if gaps.is_empty() {
        let fallback_x = custom_x
            .unwrap_or(tb_left + margin)
            .clamp(tb_left + margin, (tb_right - margin - phys_w).max(tb_left + margin));
        return (fallback_x, 0);
    }

    let fitting: Vec<(i32, i32)> = gaps.iter().copied().filter(|(l, r)| r - l >= phys_w).collect();
    let pool = if !fitting.is_empty() { &fitting } else { &gaps };

    let chosen_gap = match custom_x {
        Some(cx) => pool
            .iter()
            .copied()
            .min_by_key(|&(l, r)| {
                let max_start = (r - phys_w).max(l);
                let clamped = cx.clamp(l, max_start);
                (clamped - cx).abs()
            })
            .unwrap_or(gaps[0]),
        None => {
            // Default to the widest clear gap (usually left of centered icons on Win11!).
            pool.iter()
                .copied()
                .max_by_key(|&(l, r)| r - l)
                .unwrap_or(gaps[0])
        }
    };

    let (gl, gr) = chosen_gap;
    let max_start = (gr - phys_w).max(gl);
    let x = match custom_x {
        Some(cx) => cx.clamp(gl, max_start),
        None => gl,
    };
    (x, max_gap)
}

/// Synchronize dock window parenting, multi-monitor taskbar placement, occupancy avoidance,
/// and fullscreen auto-hide.
#[allow(clippy::too_many_arguments)]
pub fn sync_dock_window(
    dock_hwnd: HWND,
    state: &mut TaskbarHostState,
    logical_width: i32,
    logical_height: i32,
    taskbar_docked: bool,
    want_embed: bool,
    preferred_monitor_key: Option<&str>,
    window_x: Option<i32>,
    window_y: Option<i32>,
    skip_responsive_probe: bool,
    is_dragging: bool,
) {
    let prev_remote = state.remote_session;
    state.remote_session = is_remote_session();
    let remote_changed = prev_remote != state.remote_session;
    if remote_changed {
        state.invalidate_cache();
    }

    if !taskbar_docked {
        let raw_x = window_x.unwrap_or(120);
        let raw_y = window_y.unwrap_or(120);
        let dpi = window_dpi(dock_hwnd);
        state.dpi = dpi;
        state.max_clear_logical_width = None;
        let scale = dpi as f32 / 96.0;
        let phys_w = ((logical_width as f32) * scale).round() as i32;
        let phys_h = ((logical_height as f32) * scale).round() as i32;
        let (x, y) = if is_dragging {
            (raw_x, raw_y)
        } else {
            clamp_floating_bounds(raw_x, raw_y, phys_w, phys_h)
        };
        let mon = monitor_rect_for_point(x, y);
        let bounds = UiBounds {
            x,
            y,
            width: phys_w,
            height: phys_h,
        };
        let was_embedded = state.embedded;
        if state.embedded {
            detach_child(dock_hwnd, state);
        }
        state.embedded = false;
        state.status = "floating".into();

        if !is_dragging && is_monitor_fullscreen(dock_hwnd, mon) {
            if !state.fullscreen_hidden {
                unsafe {
                    let _ = ShowWindow(dock_hwnd, SW_HIDE);
                }
                state.fullscreen_hidden = true;
            }
            return;
        }
        let was_hidden = state.fullscreen_hidden;
        state.fullscreen_hidden = false;
        if was_hidden
            || was_embedded
            || remote_changed
            || bounds_changed(state.last_bounds, bounds)
            || !is_window_actually_visible(dock_hwnd)
            || !has_topmost_style(dock_hwnd)
        {
            place_topmost(dock_hwnd, bounds);
        }
        state.last_bounds = bounds;
        return;
    }

    let Some(tb) = select_taskbar(preferred_monitor_key) else {
        state.status = "taskbar-unavailable".into();
        return;
    };
    let tray = tb.hwnd;
    let dpi = tb.dpi;
    let scale = dpi as f32 / 96.0;
    let tb_rect = tb.rect;
    let tb_h = tb_rect.bottom - tb_rect.top;
    let phys_w = ((logical_width as f32) * scale).round() as i32;
    let phys_h = (((logical_height as f32) * scale).round() as i32)
        .min(tb_h - 4)
        .max(24);
    let y = tb_rect.top + (tb_h - phys_h) / 2;
    let margin = (6.0 * scale).round() as i32;

    // Never run cross-process UI Automation synchronously on the STA UI thread:
    // on a cache miss, seed immediately with fast Win32 child bounds and kick off the
    // MTA `tray-occupancy` probe so Win11 XAML icon widths refine asynchronously.
    let rect_key = (tb_rect.left, tb_rect.top, tb_rect.right, tb_rect.bottom);
    let tray_hwnd = tray.0 as isize;
    let matches_tray = |c: &OccupancyCache| c.tray_hwnd == tray_hwnd && c.tb_rect == rect_key;
    let mut needs_immediate_uia = false;
    if !state.occupancy_cache.as_ref().is_some_and(matches_tray) {
        state.invalidate_cache();
        state.occupancy_cache = Some(OccupancyCache {
            tray_hwnd,
            tb_rect: rect_key,
            occupied: probe_taskbar_win32_fast(tray, tb_rect),
            captured_at: Instant::now(),
        });
        needs_immediate_uia = true;
    } else if !is_dragging
        && let Some(worker) = &state.uia_worker
        && let Some(next) = worker.take_latest()
        && matches_tray(&next)
    {
        state.occupancy_cache = Some(next);
    }
    if !is_dragging
        && !skip_responsive_probe
        && (needs_immediate_uia
            || state
                .occupancy_cache
                .as_ref()
                .is_some_and(|c| c.captured_at.elapsed().as_secs() >= 3))
    {
        if state.uia_worker.is_none() {
            state.uia_worker = UiaOccupancyWorker::spawn();
        }
        if let Some(worker) = &state.uia_worker
            && worker
                .try_request(UiaProbeRequest {
                    tray_hwnd,
                    tb_rect,
                    rect_key,
                })
                .is_err()
        {
            state.uia_worker = None;
        }
    }
    let occupied = state
        .occupancy_cache
        .as_ref()
        .map(|c| c.occupied.as_slice())
        .unwrap_or(&[]);
    let (x, max_clear_px) = pick_clear_x(
        tb_rect.left,
        tb_rect.right,
        occupied,
        margin,
        phys_w,
        window_x,
    );
    let clamped_w = phys_w.min((tb_rect.right - tb_rect.left - margin * 2).max(96));
    state.max_clear_logical_width = (max_clear_px >= 96)
        .then_some(((max_clear_px as f32) / scale).floor() as i32);

    let bounds = UiBounds {
        x,
        y,
        width: clamped_w,
        height: phys_h,
    };

    let already_embedded =
        state.embedded && unsafe { GetAncestor(dock_hwnd, GA_PARENT) == tray };
    if already_embedded && !skip_responsive_probe {
        if unsafe { IsHungAppWindow(tray).as_bool() } {
            state.hung_ticks = state.hung_ticks.saturating_add(1);
        } else {
            state.hung_ticks = 0;
        }
    } else if !already_embedded {
        state.hung_ticks = 0;
    }
    let hung_detach = already_embedded && state.hung_ticks >= 2;
    let probe = !skip_responsive_probe && !already_embedded;
    let can_embed = want_embed
        && !state.remote_session
        && !hung_detach
        && (!probe || is_taskbar_responsive(tray));

    state.dpi = dpi;
    state.taskbar_hwnd = tray;
    state.monitor_key = Some(tb.monitor_key);

    if can_embed {
        if state.embedded && !already_embedded {
            detach_child(dock_hwnd, state);
        }
        let already_parent = unsafe { GetAncestor(dock_hwnd, GA_PARENT) == tray };
        if !already_parent
            && let Err(reason) = attach_child(dock_hwnd, tray, state)
        {
            state.embedded = false;
            state.status = "overlay:embed-unavailable".into();
            state.last_failure = Some(reason);
            if !is_dragging && is_monitor_fullscreen(dock_hwnd, tb.monitor_rect) {
                if !state.fullscreen_hidden {
                    unsafe {
                        let _ = ShowWindow(dock_hwnd, SW_HIDE);
                    }
                    state.fullscreen_hidden = true;
                }
                return;
            }
            state.fullscreen_hidden = false;
            place_topmost(dock_hwnd, bounds);
            state.last_bounds = bounds;
            return;
        }
        state.embedded = true;
        state.fullscreen_hidden = false;
        state.status = if tb.is_primary {
            "embedded".into()
        } else {
            "embedded:secondary".into()
        };
        state.last_failure = None;
        if !already_parent
            || bounds_changed(state.last_bounds, bounds)
            || !is_window_actually_visible(dock_hwnd)
            || !is_top_child_sibling(dock_hwnd)
        {
            place_child(dock_hwnd, tray, bounds);
        }
    } else {
        let was_embedded = state.embedded;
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
        if !is_dragging && is_monitor_fullscreen(dock_hwnd, tb.monitor_rect) {
            if !state.fullscreen_hidden {
                unsafe {
                    let _ = ShowWindow(dock_hwnd, SW_HIDE);
                }
                state.fullscreen_hidden = true;
            }
            return;
        }
        let was_hidden = state.fullscreen_hidden;
        state.fullscreen_hidden = false;
        if was_hidden
            || was_embedded
            || remote_changed
            || bounds_changed(state.last_bounds, bounds)
            || !is_window_actually_visible(dock_hwnd)
            || !has_topmost_style(dock_hwnd)
            || !is_window_above(dock_hwnd, tray)
        {
            place_topmost(dock_hwnd, bounds);
        }
    }
    state.last_bounds = bounds;
}

fn bounds_changed(a: UiBounds, b: UiBounds) -> bool {
    a.x != b.x || a.y != b.y || a.width != b.width || a.height != b.height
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
        let child_ex_base =
            (ex_style & !(WS_EX_TOPMOST.0 as isize)) | WS_EX_NOPARENTNOTIFY.0 as isize;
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
        // Strip WS_EX_LAYERED across SetParent(None) so Win32/DWM cleanly rebuilds a top-level
        // layered surface instead of leaving a blank child-layered handle after RDP takeover.
        let cur_ex = GetWindowLongPtrW(child, GWL_EXSTYLE);
        if (cur_ex & (WS_EX_LAYERED.0 as isize)) != 0 {
            SetWindowLongPtrW(child, GWL_EXSTYLE, cur_ex & !(WS_EX_LAYERED.0 as isize));
        }
        let _ = SetParent(child, None);
        if let Some((style, ex_style)) = state.saved_styles.take() {
            let popup_style = (style | WS_POPUP.0 as isize) & !(WS_CHILD.0 as isize);
            let top_ex = (ex_style & !(WS_EX_NOPARENTNOTIFY.0 as isize))
                | WS_EX_LAYERED.0 as isize
                | WS_EX_TOPMOST.0 as isize
                | WS_EX_TOOLWINDOW.0 as isize
                | WS_EX_NOACTIVATE.0 as isize;
            SetWindowLongPtrW(child, GWL_STYLE, popup_style);
            SetWindowLongPtrW(child, GWL_EXSTYLE, top_ex);
        } else {
            let cur_style = GetWindowLongPtrW(child, GWL_STYLE);
            let popup_style = (cur_style | WS_POPUP.0 as isize) & !(WS_CHILD.0 as isize);
            let top_ex = (cur_ex & !(WS_EX_NOPARENTNOTIFY.0 as isize))
                | WS_EX_LAYERED.0 as isize
                | WS_EX_TOPMOST.0 as isize
                | WS_EX_TOOLWINDOW.0 as isize
                | WS_EX_NOACTIVATE.0 as isize;
            SetWindowLongPtrW(child, GWL_STYLE, popup_style);
            SetWindowLongPtrW(child, GWL_EXSTYLE, top_ex);
        }
        let _ = SetWindowPos(
            child,
            None,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        state.embedded = false;
    }
}

pub fn has_topmost_style(hwnd: HWND) -> bool {
    unsafe { (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & (WS_EX_TOPMOST.0 as isize)) != 0 }
}

/// Returns true if `first` is strictly above `second` in Win32 Z-order (`GW_HWNDNEXT` walks downward).
pub fn is_window_above(first: HWND, second: HWND) -> bool {
    if first.0.is_null() || second.0.is_null() || first == second {
        return false;
    }
    unsafe {
        let mut cur = first;
        for _ in 0..2048 {
            let Ok(next) = GetWindow(cur, GW_HWNDNEXT) else {
                break;
            };
            if next.0.is_null() {
                break;
            }
            if next == second {
                return true;
            }
            cur = next;
        }
        false
    }
}

fn is_top_child_sibling(child: HWND) -> bool {
    unsafe {
        match GetWindow(child, GW_HWNDPREV) {
            Ok(prev) => prev.0.is_null(),
            Err(_) => true,
        }
    }
}

fn place_child(child: HWND, parent: HWND, bounds: UiBounds) {
    unsafe {
        let mut pt = POINT {
            x: bounds.x,
            y: bounds.y,
        };
        if ScreenToClient(parent, &mut pt).as_bool() {
            let _ = SetWindowPos(
                child,
                Some(HWND_TOP),
                pt.x,
                pt.y,
                bounds.width,
                bounds.height,
                SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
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
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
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

pub fn is_window_actually_visible(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_clear_x_avoids_centered_app_icons_and_tray() {
        // 1920px Win11 centered taskbar: app icons at [720..1200], tray at [1680..1920]
        let occupied = [(720, 1200), (1680, 1920)];
        let (x_default, max_gap) = pick_clear_x(0, 1920, &occupied, 6, 300, None);
        assert_eq!(max_gap, 708);
        assert!(x_default >= 6 && x_default + 300 <= 714, "x={x_default} must stay left of app icons");

        // Dragging right into the occupied app icon band clamps cleanly into the nearest clear gap
        let (x_clamped, _) = pick_clear_x(0, 1920, &occupied, 6, 300, Some(900));
        assert!(
            (x_clamped + 300 <= 714) || (x_clamped >= 1206 && x_clamped + 300 <= 1674),
            "clamped x={x_clamped} overlapped app icons or tray"
        );

        // Dragging into the right gap [1206..1674] stays right between apps and tray
        let (x_right, _) = pick_clear_x(0, 1920, &occupied, 6, 300, Some(1300));
        assert_eq!(x_right, 1300);
    }
}
