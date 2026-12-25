#![windows_subsystem = "windows"]

mod dock;
mod isolation;
mod state;
mod taskbar;
mod tray;
mod webview;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, IDC_ARROW, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetTimer, TranslateMessage, WM_ACTIVATE, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;
use zgs_core::ipc::UiBounds;
use zgs_core::paths::AppPaths;

use crate::dock::{DockHitZone, DockRenderer};
use crate::state::{
    SharedAppState, UiCommand, WM_STATE_UPDATED, WM_UI_COMMAND, handle_webview_message,
    spawn_background_runtime,
};
use crate::taskbar::{
    TaskbarHostState, detach_child, get_window_screen_bounds, sync_dock_window, taskbar_screen_rect,
};
use crate::tray::{
    CMD_QUIT, CMD_QUOTA, CMD_REFRESH, CMD_ROUTER, CMD_SETTINGS, CMD_USAGE, TrayIcon,
    WM_TRAY_CALLBACK,
};
use crate::webview::{WM_WEBVIEW_MESSAGE, WebPanelHost};

const WM_MOUSELEAVE: u32 = 0x02A3;
const DOCK_LOGICAL_HEIGHT: i32 = 40;
const TIMER_WATCHDOG: usize = 1;
const TIMER_HOVER: usize = 2;
const HOVER_DWELL_MS: u128 = 200;
const HOVER_LEAVE_GRACE_MS: u128 = 250;
const DRAG_THRESHOLD_PX: i32 = 6;

#[derive(Default)]
struct InteractionState {
    hovered_zone: Option<DockHitZone>,
    hover_started: Option<Instant>,
    leave_started: Option<Instant>,
    tracking_mouse: bool,
    mouse_down: bool,
    dragging: bool,
    press_screen: (i32, i32),
    press_bounds: UiBounds,
}

/// UI thread context held via `Rc` (never outer `RefCell`) so re-entrant Win32 `WndProc`
/// dispatches (`ShowWindow` -> `WM_SIZE`/`WM_ACTIVATE`, `TrackPopupMenu`, `SetWindowPos`)
/// NEVER hit a `RefCell` borrow conflict.
struct UiThreadContext {
    state: Arc<RwLock<SharedAppState>>,
    rt_handle: tokio::runtime::Handle,
    dock_hwnd: HWND,
    renderer: RefCell<DockRenderer>,
    taskbar: RefCell<TaskbarHostState>,
    interaction: RefCell<InteractionState>,
    panel: WebPanelHost,
    _tray: TrayIcon,
    taskbar_created_msg: u32,
}

thread_local! {
    static UI_CTX: RefCell<Option<Rc<UiThreadContext>>> = const { RefCell::new(None) };
}

fn current_ctx() -> Option<Rc<UiThreadContext>> {
    UI_CTX.with(|cell| cell.borrow().clone())
}

fn zone_to_view(zone: DockHitZone) -> Option<&'static str> {
    match zone {
        DockHitZone::Accounts => Some("quota"),
        DockHitZone::Router => Some("router"),
        DockHitZone::System | DockHitZone::Rate => Some("usage"),
        DockHitZone::CollapseToggle | DockHitZone::Overflow => None,
    }
}

fn main() {
    let paths = AppPaths::resolve();

    // 1) Escape host terminating Job Objects (e.g. agent/shell supervisor) so app lives independently!
    if isolation::try_relaunch_outside_job(paths.isolated_data_root) {
        return;
    }

    // 2) Single-instance guard
    let _mutex = match isolation::acquire_single_instance(paths.isolated_data_root) {
        Some(h) => h,
        None => return,
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let state = Arc::new(RwLock::new(SharedAppState::new(paths)));

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

        let dock_cls = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(dock_wnd_proc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: w!("ZGSTokenBarDockClass"),
            ..Default::default()
        };
        RegisterClassW(&dock_cls);

        let panel_cls = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(panel_wnd_proc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: w!("ZGSTokenBarPanelClass"),
            ..Default::default()
        };
        RegisterClassW(&panel_cls);

        let dock_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            w!("ZGSTokenBarDockClass"),
            w!("ZGSTokenBar"),
            WS_POPUP | WS_VISIBLE,
            10,
            10,
            320,
            40,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create dock window");

        let panel_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("ZGSTokenBarPanelClass"),
            w!("ZGSTokenBar Panel"),
            WS_POPUP,
            100,
            100,
            760,
            560,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create panel window");

        let runtime = spawn_background_runtime(state.clone(), dock_hwnd.0 as isize);
        let rt_handle = runtime.handle().clone();
        let renderer = DockRenderer::new().expect("Direct2D init");
        let tray = TrayIcon::install(dock_hwnd);
        let panel = WebPanelHost::new(panel_hwnd, dock_hwnd);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        let ctx = Rc::new(UiThreadContext {
            state: state.clone(),
            rt_handle,
            dock_hwnd,
            renderer: RefCell::new(renderer),
            taskbar: RefCell::new(TaskbarHostState::default()),
            interaction: RefCell::new(InteractionState::default()),
            panel,
            _tray: tray,
            taskbar_created_msg,
        });
        sync_placement(&ctx);

        UI_CTX.with(|cell| *cell.borrow_mut() = Some(ctx));
        let _ = SetTimer(Some(dock_hwnd), TIMER_WATCHDOG, 2000, None);
        let _ = SetTimer(Some(dock_hwnd), TIMER_HOVER, 80, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean detach from Shell_TrayWnd before exit
        let ctx = UI_CTX.with(|cell| cell.borrow_mut().take());
        if let Some(ctx) = ctx {
            let mut tb = ctx.taskbar.borrow_mut();
            if tb.embedded {
                detach_child(ctx.dock_hwnd, &mut tb);
            }
            drop(tb);
            let _ = DestroyWindow(ctx.panel.hwnd);
        }
        drop(runtime);
        CoUninitialize();
    }
}

fn sync_placement(ctx: &UiThreadContext) {
    let hovered = ctx.interaction.try_borrow().ok().and_then(|i| i.hovered_zone);
    let (model, docked, embed, dock_x, win_x, win_y) = {
        let s = ctx.state.read().unwrap();
        let custom_x = s
            .settings
            .extra
            .get("dockTaskbarX")
            .and_then(|v| v.as_i64())
            .map(|x| x as i32);
        (
            s.dock_model_with_hover(hovered),
            s.settings.taskbar_docked,
            s.settings.embed_in_taskbar,
            custom_x,
            s.settings.window_x,
            s.settings.window_y,
        )
    };
    let lw = DockRenderer::logical_width(&model);
    let tb_snap = {
        let Ok(mut tb) = ctx.taskbar.try_borrow_mut() else {
            return;
        };
        sync_dock_window(
            ctx.dock_hwnd,
            &mut tb,
            lw,
            DOCK_LOGICAL_HEIGHT,
            docked,
            embed,
            if docked { dock_x } else { win_x },
            win_y,
        );
        (
            tb.dpi,
            tb.embedded,
            tb.status.clone(),
            tb.last_failure.clone(),
            tb.remote_session,
        )
    };
    let bounds = get_window_screen_bounds(ctx.dock_hwnd);
    if let Ok(mut s) = ctx.state.write() {
        s.window.hwnd = ctx.dock_hwnd.0 as isize;
        s.window.visible = true;
        s.window.bounds = bounds;
        s.window.dpi = tb_snap.0;
        s.window.embedded = tb_snap.1;
        s.window.embed_status = tb_snap.2;
        s.window.last_embed_failure = tb_snap.3;
        s.window.remote_session = tb_snap.4;
        s.window.panel_visible = ctx.panel.is_visible();
        s.window.panel_view = ctx.panel.active_view();
    }
    push_dock_frame(ctx);
}

fn push_dock_frame(ctx: &UiThreadContext) {
    let hovered = ctx.interaction.try_borrow().ok().and_then(|i| i.hovered_zone);
    let model = ctx.state.read().unwrap().dock_model_with_hover(hovered);
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
        r.paint(ctx.dock_hwnd, dpi, &model);
    }
}

fn open_panel(ctx: &UiThreadContext, view: &str, pin: bool, activate: bool) {
    let payload = ctx.state.read().unwrap().webview_payload(view, pin);
    let anchor = get_window_screen_bounds(ctx.dock_hwnd);
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    ctx.panel.show(view, anchor, dpi, payload, pin, activate);
    if let Ok(mut s) = ctx.state.write() {
        s.window.panel_visible = ctx.panel.is_visible();
        s.window.panel_view = ctx.panel.active_view();
    }
}

fn hide_panel(ctx: &UiThreadContext) {
    ctx.panel.hide();
    if let Ok(mut s) = ctx.state.write() {
        s.window.panel_visible = false;
    }
}

fn point_in_rect(pt: POINT, r: UiBounds, pad: i32) -> bool {
    pt.x >= r.x - pad
        && pt.x <= r.x + r.width + pad
        && pt.y >= r.y - pad
        && pt.y <= r.y + r.height + pad
}

fn cursor_in_dock_or_panel_corridor(ctx: &UiThreadContext) -> bool {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
    }
    let dock = get_window_screen_bounds(ctx.dock_hwnd);
    if point_in_rect(pt, dock, 4) {
        return true;
    }
    if let Some(panel) = ctx.panel.screen_bounds() {
        if point_in_rect(pt, panel, 6) {
            return true;
        }
        // Safe bridge corridor between dock top and panel bottom so cursor never triggers close crossing the 8px gap.
        let bridge_top = (panel.y + panel.height).min(dock.y) - 4;
        let bridge_bot = (panel.y + panel.height).max(dock.y) + 4;
        let bridge_left = dock.x.min(panel.x) - 4;
        let bridge_right = (dock.x + dock.width).max(panel.x + panel.width) + 4;
        if pt.x >= bridge_left && pt.x <= bridge_right && pt.y >= bridge_top && pt.y <= bridge_bot {
            return true;
        }
    }
    false
}

fn handle_hover_tick(ctx: &UiThreadContext) {
    let is_dragging = ctx.interaction.try_borrow().map(|i| i.dragging).unwrap_or(false);
    if is_dragging {
        return;
    }

    // 1) Check 200ms hover dwell to open or switch panel (non-activating!)
    let dwell_target: Option<&'static str> = {
        let Ok(inter) = ctx.interaction.try_borrow() else {
            return;
        };
        if let (Some(zone), Some(since)) = (inter.hovered_zone, inter.hover_started) {
            if since.elapsed().as_millis() >= HOVER_DWELL_MS {
                zone_to_view(zone)
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(view) = dwell_target {
        let should_open = !ctx.panel.is_visible()
            || (!ctx.panel.is_pinned() && ctx.panel.active_view() != view);
        if should_open {
            open_panel(ctx, view, false, false);
        }
        if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
            inter.leave_started = None;
        }
        return;
    }

    // 2) If panel is open & unpinned, close gracefully 250ms after cursor leaves dock + panel corridor!
    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
        if cursor_in_dock_or_panel_corridor(ctx) {
            if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
                inter.leave_started = None;
            }
        } else {
            let should_hide = {
                let Ok(mut inter) = ctx.interaction.try_borrow_mut() else {
                    return;
                };
                let started = *inter.leave_started.get_or_insert_with(Instant::now);
                if started.elapsed().as_millis() >= HOVER_LEAVE_GRACE_MS {
                    inter.leave_started = None;
                    true
                } else {
                    false
                }
            };
            if should_hide {
                hide_panel(ctx);
            }
        }
    }
}

unsafe extern "system" fn dock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => LRESULT(0),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            if let Some(ctx) = current_ctx() {
                push_dock_frame(&ctx);
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_STATE_UPDATED => {
            if let Some(ctx) = current_ctx() {
                let hovered = ctx.interaction.try_borrow().ok().and_then(|i| i.hovered_zone);
                let model = ctx.state.read().unwrap().dock_model_with_hover(hovered);
                let target_w = DockRenderer::logical_width(&model);
                let cur_lw = ctx
                    .taskbar
                    .try_borrow()
                    .map(|t| {
                        ((t.last_bounds.width as f32) * 96.0 / (t.dpi.max(96) as f32)).round()
                            as i32
                    })
                    .unwrap_or(0);
                if (target_w - cur_lw).abs() >= 4 {
                    sync_placement(&ctx);
                } else {
                    push_dock_frame(&ctx);
                }
                if ctx.panel.is_visible() {
                    let payload = ctx
                        .state
                        .read()
                        .unwrap()
                        .webview_payload(&ctx.panel.active_view(), ctx.panel.is_pinned());
                    ctx.panel.push_payload(payload);
                }
            }
            LRESULT(0)
        }
        WM_UI_COMMAND => {
            if let Some(ctx) = current_ctx() {
                let cmds: Vec<UiCommand> = {
                    let mut s = ctx.state.write().unwrap();
                    std::mem::take(&mut s.pending_commands)
                };
                for cmd in cmds {
                    match cmd {
                        UiCommand::OpenPanel { view, pin } => open_panel(&ctx, &view, pin, true),
                        UiCommand::HidePanel => hide_panel(&ctx),
                        UiCommand::SyncPlacement => sync_placement(&ctx),
                        UiCommand::Quit => unsafe { PostQuitMessage(0) },
                    }
                }
            }
            LRESULT(0)
        }
        WM_WEBVIEW_MESSAGE => {
            if let Some(ctx) = current_ctx() {
                let msgs = ctx.panel.take_messages();
                for raw in msgs {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                        match v.get("action").and_then(|x| x.as_str()) {
                            Some("ready") => ctx.panel.on_js_ready(),
                            Some("navigate") => {
                                if let Some(view) = v.get("view").and_then(|x| x.as_str()) {
                                    // User explicitly clicked a navigation tab inside the panel: pin it so it doesn't vanish mid-interaction.
                                    open_panel(&ctx, view, true, true);
                                }
                            }
                            Some("setPinned") => {
                                if let Some(p) = v.get("pinned").and_then(|x| x.as_bool()) {
                                    ctx.panel.set_pinned(p);
                                }
                            }
                            _ => {
                                if let Some(cmd) = handle_webview_message(
                                    &ctx.state,
                                    hwnd.0 as isize,
                                    &ctx.rt_handle,
                                    &raw,
                                ) {
                                    match cmd {
                                        UiCommand::HidePanel => hide_panel(&ctx),
                                        UiCommand::SyncPlacement => sync_placement(&ctx),
                                        UiCommand::Quit => unsafe { PostQuitMessage(0) },
                                        UiCommand::OpenPanel { view, pin } => {
                                            open_panel(&ctx, &view, pin, true)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Some(ctx) = current_ctx() {
                let (is_down, was_dragging, press_screen, press_bounds) = {
                    let inter = ctx.interaction.borrow();
                    (inter.mouse_down, inter.dragging, inter.press_screen, inter.press_bounds)
                };
                if is_down {
                    let mut pt = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut pt);
                    }
                    let dx = pt.x - press_screen.0;
                    let dy = pt.y - press_screen.1;
                    let now_dragging =
                        was_dragging || dx.abs() >= DRAG_THRESHOLD_PX || dy.abs() >= DRAG_THRESHOLD_PX;
                    if now_dragging {
                        if !was_dragging {
                            ctx.interaction.borrow_mut().dragging = true;
                            hide_panel(&ctx);
                        }
                        let new_x = press_bounds.x + dx;
                        let new_y = press_bounds.y + dy;
                        let tb_rect = taskbar_screen_rect();
                        let near_taskbar = tb_rect.is_some_and(|tb| {
                            let dist_y = if new_y + press_bounds.height < tb.y {
                                tb.y - (new_y + press_bounds.height)
                            } else if new_y > tb.y + tb.height {
                                new_y - (tb.y + tb.height)
                            } else {
                                0
                            };
                            dist_y <= 44
                        });
                        {
                            let mut s = ctx.state.write().unwrap();
                            if near_taskbar {
                                s.settings.taskbar_docked = true;
                                s.settings
                                    .extra
                                    .insert("dockTaskbarX".into(), serde_json::json!(new_x));
                            } else {
                                s.settings.taskbar_docked = false;
                                s.settings.window_x = Some(new_x);
                                s.settings.window_y = Some(new_y);
                            }
                        }
                        sync_placement(&ctx);
                        return LRESULT(0);
                    }
                }

                // Hover zone tracking
                let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                let scale = (dpi as f32 / 96.0).max(1.0);
                let zone = ctx
                    .renderer
                    .try_borrow()
                    .ok()
                    .and_then(|r| r.hit_test(x / scale, y / scale));
                let (zone_changed, need_track) = {
                    let mut inter = ctx.interaction.borrow_mut();
                    let changed = inter.hovered_zone != zone;
                    if changed {
                        inter.hovered_zone = zone;
                        inter.hover_started = zone.map(|_| Instant::now());
                    }
                    inter.leave_started = None;
                    let nt = !inter.tracking_mouse;
                    inter.tracking_mouse = true;
                    (changed, nt)
                };
                if need_track {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
                if zone_changed {
                    push_dock_frame(&ctx);
                    // If already hover-open (unpinned), switch panel view immediately on moving across zones!
                    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
                        if let Some(view) = zone.and_then(zone_to_view) {
                            if ctx.panel.active_view() != view {
                                open_panel(&ctx, view, false, false);
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(ctx) = current_ctx() {
                {
                    let mut inter = ctx.interaction.borrow_mut();
                    inter.tracking_mouse = false;
                    inter.hovered_zone = None;
                    inter.hover_started = None;
                    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
                        inter.leave_started = Some(Instant::now());
                    }
                }
                push_dock_frame(&ctx);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(ctx) = current_ctx() {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    SetCapture(hwnd);
                }
                let bounds = get_window_screen_bounds(hwnd);
                let mut inter = ctx.interaction.borrow_mut();
                inter.mouse_down = true;
                inter.dragging = false;
                inter.press_screen = (pt.x, pt.y);
                inter.press_bounds = bounds;
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(ctx) = current_ctx() {
                let was_dragging = {
                    let mut inter = ctx.interaction.borrow_mut();
                    inter.mouse_down = false;
                    let d = inter.dragging;
                    inter.dragging = false;
                    d
                };
                if was_dragging {
                    // Persist new taskbar/floating position cleanly.
                    let s = ctx.state.read().unwrap();
                    let _ = s.settings.save(&s.paths);
                    return LRESULT(0);
                }

                let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                let scale = (dpi as f32 / 96.0).max(1.0);
                let zone = ctx
                    .renderer
                    .try_borrow()
                    .ok()
                    .and_then(|r| r.hit_test(x / scale, y / scale))
                    .unwrap_or(DockHitZone::Rate);

                match zone {
                    DockHitZone::CollapseToggle => {
                        {
                            let mut s = ctx.state.write().unwrap();
                            s.settings.mini_provider_area_collapsed =
                                !s.settings.mini_provider_area_collapsed;
                            let _ = s.settings.save(&s.paths);
                        }
                        sync_placement(&ctx);
                    }
                    DockHitZone::Overflow => {
                        {
                            let mut s = ctx.state.write().unwrap();
                            s.settings.glass_dock_expanded = !s.settings.glass_dock_expanded;
                            let _ = s.settings.save(&s.paths);
                        }
                        sync_placement(&ctx);
                    }
                    other => {
                        let view = zone_to_view(other).unwrap_or("usage");
                        if ctx.panel.is_visible()
                            && ctx.panel.is_pinned()
                            && ctx.panel.active_view() == view
                        {
                            hide_panel(&ctx);
                        } else {
                            // Clicking pins & activates the panel!
                            open_panel(&ctx, view, true, true);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_tray_menu(hwnd);
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                if let Some(ctx) = current_ctx() {
                    if ctx.panel.is_visible() {
                        hide_panel(&ctx);
                    } else {
                        open_panel(&ctx, "usage", true, true);
                    }
                }
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_HOVER => {
            if let Some(ctx) = current_ctx() {
                handle_hover_tick(&ctx);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_WATCHDOG => {
            if let Some(ctx) = current_ctx() {
                let dragging = ctx.interaction.try_borrow().map(|i| i.dragging).unwrap_or(false);
                if !dragging {
                    sync_placement(&ctx);
                }
                ctx.panel.maybe_reclaim_idle();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(ctx) = current_ctx() {
                sync_placement(&ctx);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            if let Some(ctx) = current_ctx() {
                if msg != 0 && msg == ctx.taskbar_created_msg {
                    if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                        tb.embedded = false;
                    }
                    sync_placement(&ctx);
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn show_tray_menu(hwnd: HWND) {
    let Some(ctx) = current_ctx() else { return };
    let zh = ctx.state.read().unwrap().settings.locale.starts_with("zh");
    let cmd = TrayIcon::show_context_menu(hwnd, zh);
    match cmd {
        CMD_USAGE => open_panel(&ctx, "usage", true, true),
        CMD_QUOTA => open_panel(&ctx, "quota", true, true),
        CMD_ROUTER => open_panel(&ctx, "router", true, true),
        CMD_SETTINGS => open_panel(&ctx, "settings", true, true),
        CMD_REFRESH => {
            let _ = handle_webview_message(
                &ctx.state,
                hwnd.0 as isize,
                &ctx.rt_handle,
                r#"{"action":"refreshQuota"}"#,
            );
        }
        CMD_QUIT => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            if let Some(ctx) = current_ctx() {
                ctx.panel.resize_controller();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                if let Some(ctx) = current_ctx() {
                    hide_panel(&ctx);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                if let Some(ctx) = current_ctx() {
                    if ctx.panel.is_visible()
                        && !ctx.panel.is_pinned()
                        && !cursor_in_dock_or_panel_corridor(&ctx)
                    {
                        hide_panel(&ctx);
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
