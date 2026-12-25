#![windows_subsystem = "windows"]

mod dock;
mod isolation;
mod state;
mod taskbar;
mod tray;
mod webview;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_ESCAPE, VK_LBUTTON,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, IDC_SIZEALL, IDC_SIZEWE, KillTimer, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SM_CXDRAG, SM_CYDRAG, SW_HIDE, SW_SHOWNORMAL,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, WM_ACTIVATE, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CREATE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE,
    WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};
use zgs_core::ipc::UiBounds;
use zgs_core::paths::AppPaths;
use zgs_core::providers::accounts::manage_codex_accounts;

use crate::dock::{BlockDropTarget, DockHitZone, DockRenderer, PreviewRenderer};
use crate::state::{
    DomainRevs, ImportPreviewState, SharedAppState, UiCommand, WM_STATE_UPDATED, WM_UI_COMMAND,
    handle_webview_message, notify_state_dirty, save_settings_bg, spawn_background_runtime,
    trigger_quota_refresh, trigger_router_history_fetch,
};
use crate::taskbar::{
    TaskbarHostState, detach_child, display_topology_key, find_taskbar_near_rect,
    get_window_screen_bounds, is_remote_session, is_window_actually_visible, sync_dock_window,
    window_dpi,
};
use crate::tray::{
    CMD_MOVE_BLOCK_LEFT, CMD_MOVE_BLOCK_RIGHT, CMD_OPEN_UPDATE, CMD_QUIT, CMD_QUOTA, CMD_REFRESH,
    CMD_RING_5H, CMD_RING_7D, CMD_RING_CLEAR_OVERRIDES, CMD_RING_SMART, CMD_ROUTER, CMD_SETTINGS,
    CMD_STRATEGY, CMD_TOGGLE_COLLAPSE, CMD_TOGGLE_DOCK, CMD_TOGGLE_OVERFLOW, CMD_USAGE,
    NIN_BALLOONUSERCLICK, TrayIcon, WM_TRAY_CALLBACK, pick_codex_json_files, pick_save_csv_path,
};
use crate::webview::{WM_WEBVIEW_MESSAGE, WebPanelHost, place_popup_near_anchor};

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WM_APP_ACTIVATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 30;
const WM_APP_RECOVER_DOCK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 31;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_APMRESUMESUSPEND: usize = 0x0007;

const DOCK_LOGICAL_HEIGHT: i32 = 40;
const TIMER_WATCHDOG: usize = 1;
const TIMER_HOVER_DWELL: usize = 2;
const TIMER_LEAVE_CHECK: usize = 3;
const TIMER_RESUME_REFRESH: usize = 4;
const TIMER_PREWARM_WEBVIEW: usize = 5;
const TIMER_ANIMATION: usize = 6;
const TIMER_SESSION_SETTLE: usize = 7;
const TIMER_FOREGROUND_SYNC: usize = 8;

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSRegisterSessionNotification(hwnd: isize, dw_flags: u32) -> i32;
    fn WTSUnRegisterSessionNotification(hwnd: isize) -> i32;
}

unsafe extern "system" fn foreground_win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if let Some(ctx) = current_ctx() {
        unsafe {
            // Coalesce rapid Alt-Tab / taskbar clicks and settle right after Shell_TrayWnd raises itself.
            let _ = SetTimer(Some(ctx.broadcast_hwnd), TIMER_FOREGROUND_SYNC, 120, None);
        }
    }
}

const HOVER_DWELL_MS: u32 = 180;
const HOVER_LEAVE_GRACE_MS: u128 = 220;

#[derive(Debug, Clone)]
enum ActiveDrag {
    /// Whole-bar move along taskbar or pull-out to floating desktop (from left grip / frame / gaps).
    Window {
        started: bool,
        press_screen: (i32, i32),
        press_bounds: UiBounds,
    },
    /// Module block reorder drag (from pressing directly on a dock module block).
    Block {
        block_id: String,
        press_client: (f32, f32),
        started: bool,
        drop: Option<BlockDropTarget>,
    },
}

impl ActiveDrag {
    fn is_started(&self) -> bool {
        match self {
            Self::Window { started, .. } | Self::Block { started, .. } => *started,
        }
    }
}

#[derive(Default)]
struct InteractionState {
    hovered_zone: Option<DockHitZone>,
    pressed_zone: Option<DockHitZone>,
    dismissed_zone: Option<DockHitZone>,
    hover_card_key: Option<String>,
    leave_started: Option<Instant>,
    tracking_mouse: bool,
    active_drag: Option<ActiveDrag>,
    preview_visible: bool,
    preview_hidden_since: Option<Instant>,
    preview_rect: Option<(i32, i32, i32, i32)>,
    preview_card_key: Option<String>,
    preview_system: bool,
    preview_router: bool,
    preview_rate: bool,
    preview_anchor: UiBounds,
    anim_width: Option<f32>,
    anim_target: i32,
    sent_revs: DomainRevs,
}

impl InteractionState {
    fn is_dragging(&self) -> bool {
        self.active_drag.as_ref().is_some_and(ActiveDrag::is_started)
    }

    fn is_mouse_down(&self) -> bool {
        self.active_drag.is_some()
    }

    fn drag_render_params(&self) -> (Option<DockHitZone>, Option<DockHitZone>, Option<String>, Option<f32>, bool) {
        let (drag_blk, guide_x, drag_win) = match &self.active_drag {
            Some(ActiveDrag::Block {
                block_id,
                started: true,
                drop,
                ..
            }) => (
                Some(block_id.clone()),
                drop.as_ref().map(|d| d.guide_x),
                false,
            ),
            Some(ActiveDrag::Window { started: true, .. }) => (None, None, true),
            _ => (None, None, false),
        };
        (
            self.hovered_zone,
            self.pressed_zone,
            drag_blk,
            guide_x,
            drag_win,
        )
    }
}

/// UI thread context held via `Rc` (never outer `RefCell`) so re-entrant Win32 `WndProc`
/// dispatches (`ShowWindow` -> `WM_SIZE`/`WM_ACTIVATE`, `TrackPopupMenu`, `SetWindowPos`)
/// NEVER hit a `RefCell` borrow conflict.
struct UiThreadContext {
    state: Arc<RwLock<SharedAppState>>,
    rt_handle: tokio::runtime::Handle,
    /// Persistent hidden top-level window that owns TrayIcon, WTS notifications, timers, and
    /// system broadcast messages (`TaskbarCreated`, `WM_DISPLAYCHANGE`, `WM_POWERBROADCAST`)
    /// so embedding `dock_hwnd` as `WS_CHILD` NEVER loses broadcasts or dies on Explorer restart!
    broadcast_hwnd: HWND,
    dock_hwnd: Cell<HWND>,
    preview_hwnd: HWND,
    explicit_quit: AtomicBool,
    renderer: RefCell<DockRenderer>,
    preview_renderer: RefCell<PreviewRenderer>,
    taskbar: RefCell<TaskbarHostState>,
    interaction: RefCell<InteractionState>,
    panel: WebPanelHost,
    tray: RefCell<TrayIcon>,
    taskbar_created_msg: u32,
}

impl UiThreadContext {
    fn dock(&self) -> HWND {
        self.dock_hwnd.get()
    }
}

fn create_dock_window(hinst: windows::Win32::Foundation::HINSTANCE) -> HWND {
    unsafe {
        CreateWindowExW(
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
            Some(hinst),
            None,
        )
        .expect("create dock window")
    }
}

fn request_clean_quit(ctx: &UiThreadContext) {
    ctx.explicit_quit.store(true, Ordering::Release);
    unsafe {
        PostQuitMessage(0);
    }
}

thread_local! {
    static UI_CTX: RefCell<Option<Rc<UiThreadContext>>> = const { RefCell::new(None) };
}

fn current_ctx() -> Option<Rc<UiThreadContext>> {
    UI_CTX.with(|cell| cell.borrow().clone())
}

fn zone_to_panel_view(zone: DockHitZone) -> Option<&'static str> {
    match zone {
        DockHitZone::Ring(_) => Some("quota"),
        DockHitZone::Router => Some("router"),
        DockHitZone::System | DockHitZone::Rate => Some("usage"),
        DockHitZone::MoveHandle
        | DockHitZone::CollapseToggle
        | DockHitZone::Overflow
        | DockHitZone::Background => None,
    }
}

fn parse_startup_args() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut open_settings = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--settings" => open_settings = true,
            "--data-directory" => {
                if let Some(dir) = args.get(i + 1) {
                    if !dir.trim().is_empty() {
                        // Safety: single-threaded startup before spawning any threads.
                        unsafe { std::env::set_var("ZGSTOKENBAR_DATA_DIRECTORY", dir.trim()) };
                    }
                    i += 1;
                }
            }
            s if s.starts_with("--data-directory=") => {
                let dir = &s["--data-directory=".len()..];
                if !dir.trim().is_empty() {
                    unsafe { std::env::set_var("ZGSTOKENBAR_DATA_DIRECTORY", dir.trim()) };
                }
            }
            _ => {}
        }
        i += 1;
    }
    open_settings
}

fn main() {
    let open_settings_on_start = parse_startup_args();
    let paths = AppPaths::resolve();

    // 1) Escape host terminating Job Objects so app lives independently!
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

    let paths_for_panel = paths.clone();
    let state = Arc::new(RwLock::new(SharedAppState::new(paths)));

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

        let broadcast_cls = WNDCLASSW {
            lpfnWndProc: Some(broadcast_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("ZGSTokenBarBroadcastClass"),
            ..Default::default()
        };
        RegisterClassW(&broadcast_cls);

        let dock_cls = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(dock_wnd_proc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: w!("ZGSTokenBarDockClass"),
            ..Default::default()
        };
        RegisterClassW(&dock_cls);

        let preview_cls = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or(cursor),
            lpszClassName: w!("ZGSTokenBarPreviewClass"),
            ..Default::default()
        };
        RegisterClassW(&preview_cls);

        let panel_cls = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(panel_wnd_proc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: w!("ZGSTokenBarPanelClass"),
            ..Default::default()
        };
        RegisterClassW(&panel_cls);

        let broadcast_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("ZGSTokenBarBroadcastClass"),
            w!("ZGSTokenBar Broadcast"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create broadcast window");

        let dock_hwnd = create_dock_window(hinst.into());

        let preview_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            w!("ZGSTokenBarPreviewClass"),
            w!("ZGSTokenBar Preview"),
            WS_POPUP,
            100,
            100,
            PreviewRenderer::UNIFIED_LOGICAL_WIDTH,
            PreviewRenderer::UNIFIED_LOGICAL_HEIGHT,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create preview window");

        let panel_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("ZGSTokenBarPanelClass"),
            w!("ZGSTokenBar Panel"),
            WS_POPUP,
            100,
            100,
            800,
            580,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create panel window");

        let runtime = spawn_background_runtime(state.clone(), broadcast_hwnd.0 as isize);
        let rt_handle = runtime.handle().clone();
        let renderer = DockRenderer::new().expect("Direct2D init");
        let preview_renderer = PreviewRenderer::new().expect("Preview D2D init");
        let tray = TrayIcon::install(broadcast_hwnd);
        let panel = WebPanelHost::new(panel_hwnd, broadcast_hwnd, &paths_for_panel);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        let ctx = Rc::new(UiThreadContext {
            state: state.clone(),
            rt_handle,
            broadcast_hwnd,
            dock_hwnd: Cell::new(dock_hwnd),
            preview_hwnd,
            explicit_quit: AtomicBool::new(false),
            renderer: RefCell::new(renderer),
            preview_renderer: RefCell::new(preview_renderer),
            taskbar: RefCell::new(TaskbarHostState::default()),
            interaction: RefCell::new(InteractionState::default()),
            panel,
            tray: RefCell::new(tray),
            taskbar_created_msg,
        });
        sync_placement(&ctx, false);

        let isolated_root = ctx.state.read().unwrap().paths.isolated_data_root;
        UI_CTX.with(|cell| *cell.borrow_mut() = Some(ctx.clone()));
        isolation::start_activate_listener(
            broadcast_hwnd.0 as isize,
            WM_APP_ACTIVATE,
            isolated_root,
        );
        let wts_registered =
            WTSRegisterSessionNotification(broadcast_hwnd.0 as isize, NOTIFY_FOR_THIS_SESSION) != 0;
        let fg_hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let _ = SetTimer(Some(broadcast_hwnd), TIMER_WATCHDOG, 2000, None);
        let _ = SetTimer(Some(broadcast_hwnd), TIMER_LEAVE_CHECK, 90, None);
        if !isolated_root {
            // Pre-warm hidden WebView2 1.5s after launch so first click on Router/Usage is <15ms!
            let _ = SetTimer(Some(broadcast_hwnd), TIMER_PREWARM_WEBVIEW, 1500, None);
        }
        if open_settings_on_start {
            open_panel(&ctx, "settings", true, true, None);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !fg_hook.is_invalid() {
            let _ = UnhookWinEvent(fg_hook);
        }
        if wts_registered {
            let _ = WTSUnRegisterSessionNotification(broadcast_hwnd.0 as isize);
        }

        // Clean detach from Shell_TrayWnd before exit
        let ctx = UI_CTX.with(|cell| cell.borrow_mut().take());
        if let Some(ctx) = ctx {
            ctx.explicit_quit.store(true, Ordering::Release);
            let dh = ctx.dock();
            let mut tb = ctx.taskbar.borrow_mut();
            if tb.embedded {
                detach_child(dh, &mut tb);
            }
            drop(tb);
            let _ = DestroyWindow(dh);
            let _ = DestroyWindow(ctx.preview_hwnd);
            let _ = DestroyWindow(ctx.panel.hwnd);
            let _ = DestroyWindow(ctx.broadcast_hwnd);
        }
        drop(runtime);
        CoUninitialize();
    }
}

fn open_trusted_release_url(url: &str) {
    if !url.starts_with("https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/") {
        return;
    }
    let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    let target: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn adapt_taskbar_ring_cap(
    ctx: &UiThreadContext,
    clear_lw: Option<i32>,
    docked: bool,
    expanded: bool,
    is_dragging: bool,
) -> bool {
    let mut s = ctx.state.write().unwrap();
    if !docked || expanded {
        if s.adaptive_ring_cap.is_some() {
            s.adaptive_ring_cap = None;
            return true;
        }
        return false;
    }
    if is_dragging {
        return false;
    }
    let Some(budget) = clear_lw.filter(|&w| w >= 96) else {
        return false;
    };
    let configured_max = s.settings.glass_dock_max_rings.clamp(1, 12) as usize;
    let cur_cap = s.adaptive_ring_cap;
    let cur_eff = cur_cap.unwrap_or(configured_max).min(configured_max);
    let cur_w = DockRenderer::logical_width(&s.dock_model_for_cap(Some(cur_eff)));

    let next_cap = if cur_w > budget && cur_eff > 0 {
        let mut chosen = 0usize;
        for c in (0..cur_eff).rev() {
            if DockRenderer::logical_width(&s.dock_model_for_cap(Some(c))) <= budget {
                chosen = c;
                break;
            }
        }
        Some(chosen)
    } else if cur_cap.is_some() && cur_eff < configured_max {
        // 16 DIP hysteresis prevents oscillation when taskbar items subtly shift width
        let expand_budget = budget - 16;
        let mut best = cur_eff;
        for c in (cur_eff + 1)..=configured_max {
            if DockRenderer::logical_width(&s.dock_model_for_cap(Some(c))) <= expand_budget {
                best = c;
            } else {
                break;
            }
        }
        if best >= configured_max {
            None
        } else {
            Some(best)
        }
    } else {
        cur_cap
    };

    if next_cap != cur_cap {
        s.adaptive_ring_cap = next_cap;
        true
    } else {
        false
    }
}

fn sync_placement(ctx: &UiThreadContext, skip_probe: bool) {
    let dock_hwnd = ctx.dock();
    let (hovered, pressed, drag_blk, guide_x, drag_win, is_dragging) = ctx
        .interaction
        .try_borrow()
        .map(|i| {
            let (h, p, b, g, w) = i.drag_render_params();
            (h, p, b, g, w, i.is_dragging())
        })
        .unwrap_or((None, None, None, None, false, false));

    // Track multi-monitor + session-class topology changes and restore saved profile per topology.
    if !is_dragging {
        let topo = display_topology_key(is_remote_session());
        if !topo.is_empty() {
            if let Ok(mut s) = ctx.state.write() {
                if s.last_topology_key != topo {
                    if !s.last_topology_key.is_empty() {
                        let prev = s.last_topology_key.clone();
                        s.save_topology_placement(&prev);
                    }
                    s.restore_topology_placement(&topo);
                    s.last_topology_key = topo;
                }
            }
        }
    }

    let (mut model, docked, expanded, embed, monitor_key, dock_x, win_x, win_y, enable_anim) = {
        let s = ctx.state.read().unwrap();
        let custom_x = s
            .settings
            .extra
            .get("dockTaskbarX")
            .and_then(|v| v.as_i64())
            .map(|x| x as i32);
        let mon_key = s
            .settings
            .extra
            .get("dockTaskbarMonitor")
            .and_then(|v| v.as_str())
            .map(String::from);
        (
            s.dock_model_with_drag(hovered, pressed, drag_blk.clone(), guide_x, drag_win),
            s.settings.taskbar_docked,
            s.settings.glass_dock_expanded,
            s.settings.embed_in_taskbar,
            mon_key,
            custom_x,
            s.settings.window_x,
            s.settings.window_y,
            s.settings.enable_animations,
        )
    };
    let mut target_lw = DockRenderer::logical_width(&model);
    let mut effective_lw = target_lw;
    if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        if !enable_anim || is_dragging {
            inter.anim_width = Some(target_lw as f32);
            inter.anim_target = target_lw;
            unsafe {
                let _ = KillTimer(Some(ctx.broadcast_hwnd), TIMER_ANIMATION);
            }
        } else if let Some(cur) = inter.anim_width {
            if (target_lw as f32 - cur).abs() < 1.5 {
                inter.anim_width = Some(target_lw as f32);
                inter.anim_target = target_lw;
                unsafe {
                    let _ = KillTimer(Some(ctx.broadcast_hwnd), TIMER_ANIMATION);
                }
            } else {
                inter.anim_target = target_lw;
                effective_lw = cur.round() as i32;
                unsafe {
                    let _ = SetTimer(Some(ctx.broadcast_hwnd), TIMER_ANIMATION, 16, None);
                }
            }
        } else {
            inter.anim_width = Some(target_lw as f32);
            inter.anim_target = target_lw;
        }
    }

    let (mut tb_snap, max_clear_lw) = {
        let Ok(mut tb) = ctx.taskbar.try_borrow_mut() else {
            return;
        };
        sync_dock_window(
            dock_hwnd,
            &mut tb,
            effective_lw,
            DOCK_LOGICAL_HEIGHT,
            docked,
            embed,
            monitor_key.as_deref(),
            if docked { dock_x } else { win_x },
            win_y,
            skip_probe,
            is_dragging,
        );
        (
            (
                tb.dpi,
                tb.embedded,
                tb.status.clone(),
                tb.last_failure.clone(),
                tb.remote_session,
            ),
            tb.max_clear_logical_width,
        )
    };

    // Adapt collapsed ring count to remaining taskbar clear span (with 16 DIP expand hysteresis)
    if adapt_taskbar_ring_cap(ctx, max_clear_lw, docked, expanded, is_dragging) {
        model = ctx
            .state
            .read()
            .unwrap()
            .dock_model_with_drag(hovered, pressed, drag_blk, guide_x, drag_win);
        target_lw = DockRenderer::logical_width(&model);
        if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
            inter.anim_target = target_lw;
            if !enable_anim || is_dragging {
                inter.anim_width = Some(target_lw as f32);
                effective_lw = target_lw;
            } else if let Some(cur) = inter.anim_width {
                if (target_lw as f32 - cur).abs() >= 1.5 {
                    unsafe {
                        let _ = SetTimer(Some(ctx.broadcast_hwnd), TIMER_ANIMATION, 16, None);
                    }
                } else {
                    inter.anim_width = Some(target_lw as f32);
                    effective_lw = target_lw;
                }
            }
        }
        if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
            sync_dock_window(
                dock_hwnd,
                &mut tb,
                effective_lw,
                DOCK_LOGICAL_HEIGHT,
                docked,
                embed,
                monitor_key.as_deref(),
                if docked { dock_x } else { win_x },
                win_y,
                true,
                is_dragging,
            );
            tb_snap = (
                tb.dpi,
                tb.embedded,
                tb.status.clone(),
                tb.last_failure.clone(),
                tb.remote_session,
            );
        }
    }
    let bounds = get_window_screen_bounds(dock_hwnd);
    let actually_visible = is_window_actually_visible(dock_hwnd);

    // Paint frame and publish real block bounds & painted Codex ring count!
    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
        r.invalidate_cache();
        r.paint(dock_hwnd, tb_snap.0, &model);
    }
    let scale = (tb_snap.0.max(96) as f32) / 96.0;
    let block_bounds: Vec<(String, UiBounds)> = ctx
        .renderer
        .try_borrow()
        .map(|r| {
            r.layout
                .blocks
                .iter()
                .map(|blk| {
                    (
                        blk.id.clone(),
                        UiBounds {
                            x: bounds.x + (blk.left * scale).round() as i32,
                            y: bounds.y,
                            width: ((blk.right - blk.left) * scale).round() as i32,
                            height: bounds.height,
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if let Ok(mut s) = ctx.state.write() {
        s.window.hwnd = dock_hwnd.0 as isize;
        s.window.visible = actually_visible;
        s.window.bounds = bounds;
        s.window.dpi = tb_snap.0;
        s.window.embedded = tb_snap.1;
        s.window.embed_status = tb_snap.2;
        s.window.last_embed_failure = tb_snap.3;
        s.window.remote_session = tb_snap.4;
        s.window.panel_visible = ctx.panel.is_visible();
        s.window.panel_view = ctx.panel.active_view();
        s.window.block_bounds = block_bounds;
    }
}

fn push_dock_frame(ctx: &UiThreadContext) {
    let (hovered, pressed, drag_blk, guide_x, drag_win) = ctx
        .interaction
        .try_borrow()
        .map(|i| i.drag_render_params())
        .unwrap_or((None, None, None, None, false));
    let model = ctx
        .state
        .read()
        .unwrap()
        .dock_model_with_drag(hovered, pressed, drag_blk, guide_x, drag_win);
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
        r.paint(ctx.dock(), dpi, &model);
    }
}

/// Show instant native D2D single-account hover preview (< 4ms, zero WebView2 launch!).
fn show_ring_preview(ctx: &UiThreadContext, ring_idx: usize) {
    let (ring_opt, palette, zh) = {
        let s = ctx.state.read().unwrap();
        let m = s.dock_model();
        (
            m.visible_rings.get(ring_idx).cloned(),
            s.settings.background_palette.clone(),
            s.settings.locale.starts_with("zh"),
        )
    };
    let Some(ring) = ring_opt else {
        hide_preview(ctx);
        return;
    };

    // Hide any unpinned WebView2 panel when showing native ring preview
    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
        hide_panel(ctx);
    }

    let dock_bounds = get_window_screen_bounds(ctx.dock());
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    let scale = (dpi.max(96) as f32) / 96.0;

    let (lw, lh) = PreviewRenderer::unified_logical_size();
    let pw = (lw as f32 * scale).round() as i32;
    let ph = (lh as f32 * scale).round() as i32;
    let (x, y, w, h) = place_popup_near_anchor(dock_bounds, pw, ph, (8.0 * scale).round() as i32);

    let (need_move, need_show) = if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        let was_vis = inter.preview_visible;
        let same_rect = inter.preview_rect == Some((x, y, w, h));
        inter.preview_visible = true;
        inter.preview_hidden_since = None;
        inter.preview_rect = Some((x, y, w, h));
        inter.preview_card_key = Some(ring.card_key.clone());
        inter.preview_system = false;
        inter.preview_router = false;
        inter.preview_rate = false;
        inter.preview_anchor = dock_bounds;
        inter.leave_started = None;
        (!was_vis || !same_rect, !was_vis)
    } else {
        (true, true)
    };

    unsafe {
        if need_move {
            let _ = SetWindowPos(
                ctx.preview_hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        if need_show {
            let _ = ShowWindow(ctx.preview_hwnd, SW_SHOWNOACTIVATE);
        }
    }
    if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
        pr.paint(ctx.preview_hwnd, dpi, &ring, &palette, zh);
    }
}

/// Show instant (<4ms) Native D2D System Metrics hover card anchored above C/M/D/G/N bars,
/// distinct from the `tok/s` Usage board!
fn show_system_preview(ctx: &UiThreadContext) {
    let (sys, palette, zh) = {
        let s = ctx.state.read().unwrap();
        s.coords.system_preview_active.store(true, Ordering::Relaxed);
        (
            s.system.clone(),
            s.settings.background_palette.clone(),
            s.settings.locale.to_ascii_lowercase().starts_with("zh"),
        )
    };

    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
        hide_panel(ctx);
    }

    let dock_bounds = get_window_screen_bounds(ctx.dock());
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    let scale = (dpi.max(96) as f32) / 96.0;

    let (lw, lh) = PreviewRenderer::unified_logical_size();
    let pw = (lw as f32 * scale).round() as i32;
    let ph = (lh as f32 * scale).round() as i32;
    let (x, y, w, h) = place_popup_near_anchor(dock_bounds, pw, ph, (8.0 * scale).round() as i32);

    let (need_move, need_show) = if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        let was_vis = inter.preview_visible;
        let same_rect = inter.preview_rect == Some((x, y, w, h));
        inter.preview_visible = true;
        inter.preview_hidden_since = None;
        inter.preview_rect = Some((x, y, w, h));
        inter.preview_card_key = None;
        inter.preview_system = true;
        inter.preview_router = false;
        inter.preview_rate = false;
        inter.preview_anchor = dock_bounds;
        inter.leave_started = None;
        (!was_vis || !same_rect, !was_vis)
    } else {
        (true, true)
    };

    unsafe {
        if need_move {
            let _ = SetWindowPos(
                ctx.preview_hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        if need_show {
            let _ = ShowWindow(ctx.preview_hwnd, SW_SHOWNOACTIVATE);
        }
    }
    if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
        pr.paint_system(ctx.preview_hwnd, dpi, &sys, &palette, zh);
    }
}

/// Show instant (<4ms) Native D2D Router hover preview anchored above the dock,
/// completely eliminating Chromium/WebView2 cold-start stutter on first Router hover!
fn show_router_preview(ctx: &UiThreadContext) {
    let (router, router_scope, palette, zh) = {
        let s = ctx.state.read().unwrap();
        (
            s.router.clone(),
            s.settings.router_history_scope.clone(),
            s.settings.background_palette.clone(),
            s.settings.locale.to_ascii_lowercase().starts_with("zh"),
        )
    };

    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
        hide_panel(ctx);
    }

    let dock_bounds = get_window_screen_bounds(ctx.dock());
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    let scale = (dpi.max(96) as f32) / 96.0;

    let (lw, lh) = PreviewRenderer::unified_logical_size();
    let pw = (lw as f32 * scale).round() as i32;
    let ph = (lh as f32 * scale).round() as i32;
    let (x, y, w, h) = place_popup_near_anchor(dock_bounds, pw, ph, (8.0 * scale).round() as i32);

    let (need_move, need_show) = if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        let was_vis = inter.preview_visible;
        let same_rect = inter.preview_rect == Some((x, y, w, h));
        inter.preview_visible = true;
        inter.preview_hidden_since = None;
        inter.preview_rect = Some((x, y, w, h));
        inter.preview_card_key = None;
        inter.preview_system = false;
        inter.preview_router = true;
        inter.preview_rate = false;
        inter.preview_anchor = dock_bounds;
        inter.leave_started = None;
        (!was_vis || !same_rect, !was_vis)
    } else {
        (true, true)
    };

    unsafe {
        if need_move {
            let _ = SetWindowPos(
                ctx.preview_hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        if need_show {
            let _ = ShowWindow(ctx.preview_hwnd, SW_SHOWNOACTIVATE);
        }
    }
    if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
        pr.paint_router(ctx.preview_hwnd, dpi, &router, &router_scope, &palette, zh);
    }
}

/// Show instant (<4ms) Native D2D Live Throughput (`tok/s`) hover card anchored above the Rate block,
/// completely eliminating Chromium/WebView2 cold-start stutter on first `tok/s` hover!
fn show_rate_preview(ctx: &UiThreadContext) {
    let (rate, tokens, palette, zh, light, isolated) = {
        let s = ctx.state.read().unwrap();
        (
            s.live_rate.clone(),
            s.tokens.clone(),
            s.settings.background_palette.clone(),
            s.settings.locale.to_ascii_lowercase().starts_with("zh"),
            s.settings.usage_board_light_theme,
            s.paths.isolated_data_root,
        )
    };

    if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
        hide_panel(ctx);
    }
    if !isolated && !ctx.panel.is_ready() {
        ctx.panel.prewarm(light);
    }

    let dock_bounds = get_window_screen_bounds(ctx.dock());
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    let scale = (dpi.max(96) as f32) / 96.0;

    let (lw, lh) = PreviewRenderer::unified_logical_size();
    let pw = (lw as f32 * scale).round() as i32;
    let ph = (lh as f32 * scale).round() as i32;
    let (x, y, w, h) = place_popup_near_anchor(dock_bounds, pw, ph, (8.0 * scale).round() as i32);

    let (need_move, need_show) = if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        let was_vis = inter.preview_visible;
        let same_rect = inter.preview_rect == Some((x, y, w, h));
        inter.preview_visible = true;
        inter.preview_hidden_since = None;
        inter.preview_rect = Some((x, y, w, h));
        inter.preview_card_key = None;
        inter.preview_system = false;
        inter.preview_router = false;
        inter.preview_rate = true;
        inter.preview_anchor = dock_bounds;
        inter.leave_started = None;
        (!was_vis || !same_rect, !was_vis)
    } else {
        (true, true)
    };

    unsafe {
        if need_move {
            let _ = SetWindowPos(
                ctx.preview_hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        if need_show {
            let _ = ShowWindow(ctx.preview_hwnd, SW_SHOWNOACTIVATE);
        }
    }
    if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
        pr.paint_rate(ctx.preview_hwnd, dpi, &rate, &tokens, &palette, zh);
    }
}

fn hide_preview(ctx: &UiThreadContext) {
    ctx.state
        .read()
        .unwrap()
        .coords
        .system_preview_active
        .store(false, Ordering::Relaxed);
    let was = ctx
        .interaction
        .try_borrow_mut()
        .map(|mut i| {
            let v = i.preview_visible;
            i.preview_visible = false;
            i.preview_rect = None;
            i.preview_card_key = None;
            i.preview_system = false;
            i.preview_router = false;
            i.preview_rate = false;
            if v {
                i.preview_hidden_since = Some(Instant::now());
            }
            v
        })
        .unwrap_or(false);
    if was {
        if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
            pr.invalidate();
        }
        unsafe {
            let _ = ShowWindow(ctx.preview_hwnd, SW_HIDE);
        }
    }
}

fn open_panel(
    ctx: &UiThreadContext,
    view: &str,
    pin: bool,
    activate: bool,
    focus_card_key: Option<String>,
) {
    hide_preview(ctx);
    // Preserve already-sent domain revisions when WebView2 is warm so switching/opening views
    // only sends changed/missing domains for THIS view instead of re-serializing all 7 domains!
    let mut sent = if ctx.panel.is_ready() {
        ctx.interaction
            .try_borrow()
            .map(|i| i.sent_revs)
            .unwrap_or_default()
    } else {
        DomainRevs::default()
    };
    let (payload, light, need_router_hist) = {
        let mut s = ctx.state.write().unwrap();
        if focus_card_key.is_some() || view != "quota" {
            s.focus_card_key = focus_card_key;
            s.revs.quota += 1;
        }
        let light = s.settings.usage_board_light_theme;
        let need_rh = view == "router"
            && (s.router_history_mode
                || (!s.router_slot_id.is_empty() && s.router_scoped_days.is_empty())
                || (s.router_project_key != "all" && s.router_scoped_days.is_empty()));
        let json = s
            .build_webview_patch(view, pin, &mut sent, true)
            .unwrap_or_else(|| "{}".into());
        if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
            inter.sent_revs = sent;
            inter.leave_started = None;
        }
        (json, light, need_rh)
    };
    if need_router_hist {
        trigger_router_history_fetch(
            ctx.state.clone(),
            ctx.broadcast_hwnd.0 as isize,
            &ctx.rt_handle,
        );
    }
    let anchor = get_window_screen_bounds(ctx.dock());
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    ctx.panel.show(view, anchor, dpi, payload, pin, activate, light);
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

fn push_panel_incremental_patch(ctx: &UiThreadContext) {
    if !ctx.panel.is_visible() || !ctx.panel.is_ready() {
        return;
    }
    let view = ctx.panel.active_view();
    let pinned = ctx.panel.is_pinned();
    let mut sent = ctx
        .interaction
        .try_borrow()
        .map(|i| i.sent_revs)
        .unwrap_or_default();
    let (patch_opt, light) = {
        let s = ctx.state.read().unwrap();
        (
            s.build_webview_patch(&view, pinned, &mut sent, false),
            s.settings.usage_board_light_theme,
        )
    };
    ctx.panel.set_light_theme(light);
    if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        inter.sent_revs = sent;
    }
    if let Some(json) = patch_opt {
        ctx.panel.post_json(json);
    }
}

fn point_in_rect(pt: POINT, r: UiBounds, pad: i32) -> bool {
    pt.x >= r.x - pad
        && pt.x <= r.x + r.width + pad
        && pt.y >= r.y - pad
        && pt.y <= r.y + r.height + pad
}

/// Narrow corridor check between hovered target/dock and active Preview or unpinned Panel.
fn cursor_in_active_corridor(ctx: &UiThreadContext) -> bool {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
    }
    let dock = get_window_screen_bounds(ctx.dock());
    if point_in_rect(pt, dock, 4) {
        return true;
    }
    let (preview_vis, preview_anchor) = ctx
        .interaction
        .try_borrow()
        .map(|i| (i.preview_visible, i.preview_anchor))
        .unwrap_or((false, dock));
    if preview_vis {
        let pr = get_window_screen_bounds(ctx.preview_hwnd);
        if point_in_rect(pt, pr, 6) {
            return true;
        }
        // Narrow vertical bridge between hovered ring anchor and preview card
        let bl = preview_anchor.x.min(pr.x) - 6;
        let br = (preview_anchor.x + preview_anchor.width).max(pr.x + pr.width) + 6;
        let bt = (pr.y + pr.height).min(preview_anchor.y) - 4;
        let bb = (pr.y + pr.height).max(preview_anchor.y) + 4;
        if pt.x >= bl && pt.x <= br && pt.y >= bt && pt.y <= bb {
            return true;
        }
    }
    if let Some(panel) = ctx.panel.screen_bounds() {
        if point_in_rect(pt, panel, 6) {
            return true;
        }
        let bridge_top = (panel.y + panel.height).min(dock.y) - 4;
        let bridge_bot = (panel.y + panel.height).max(dock.y) + 4;
        let bridge_left = dock.x.max(panel.x) - 8;
        let bridge_right = (dock.x + dock.width).min(panel.x + panel.width) + 8;
        if pt.x >= bridge_left && pt.x <= bridge_right && pt.y >= bridge_top && pt.y <= bridge_bot
        {
            return true;
        }
    }
    false
}

fn on_hover_dwell_fired(ctx: &UiThreadContext) {
    unsafe {
        let _ = KillTimer(Some(ctx.dock()), TIMER_HOVER_DWELL);
    }
    let target = {
        let Ok(inter) = ctx.interaction.try_borrow() else {
            return;
        };
        if inter.is_dragging() || inter.is_mouse_down() {
            return;
        }
        let z = inter.hovered_zone;
        if z.is_some() && z == inter.dismissed_zone {
            return;
        }
        z
    };
    let Some(zone) = target else { return };

    match zone {
        DockHitZone::Ring(idx) => {
            if !ctx.panel.is_pinned() {
                show_ring_preview(ctx, idx);
            }
        }
        DockHitZone::System => {
            if !ctx.panel.is_pinned() {
                show_system_preview(ctx);
            }
        }
        DockHitZone::Router => {
            if !ctx.panel.is_pinned() {
                show_router_preview(ctx);
            }
        }
        DockHitZone::Rate => {
            if !ctx.panel.is_pinned() {
                show_rate_preview(ctx);
            }
        }
        _ => {}
    }
}

fn on_leave_check_tick(ctx: &UiThreadContext) {
    let (preview_vis, dragging) = ctx
        .interaction
        .try_borrow()
        .map(|i| (i.preview_visible, i.is_dragging()))
        .unwrap_or((false, false));
    if dragging {
        return;
    }
    let unpinned_panel = ctx.panel.is_visible() && !ctx.panel.is_pinned();
    if !preview_vis && !unpinned_panel {
        return;
    }
    if cursor_in_active_corridor(ctx) {
        if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
            inter.leave_started = None;
        }
    } else {
        let expired = {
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
        if expired {
            if preview_vis {
                hide_preview(ctx);
            }
            if unpinned_panel {
                hide_panel(ctx);
            }
        }
    }
}

fn spawn_codex_import_picker(ctx: &UiThreadContext) {
    let state = ctx.state.clone();
    let main_hwnd_raw = ctx.broadcast_hwnd.0 as isize;
    let owner_raw = ctx.panel.hwnd.0 as isize;
    let zh = state.read().unwrap().settings.locale.starts_with("zh");
    std::thread::spawn(move || {
        let files = pick_codex_json_files(HWND(owner_raw as *mut _), zh);
        if files.is_empty() {
            return;
        }
        let paths = state.read().unwrap().paths.clone();
        match manage_codex_accounts(&paths, "preview", &files, &[], false, 0, true) {
            Ok(res) => {
                if let Ok(mut s) = state.write() {
                    s.import_preview = ImportPreviewState {
                        open: true,
                        files,
                        accounts: res.accounts,
                        skipped: res.skipped,
                        error: None,
                    };
                    s.revs.accounts += 1;
                }
            }
            Err(e) => {
                if let Ok(mut s) = state.write() {
                    s.import_preview = ImportPreviewState {
                        open: true,
                        files,
                        accounts: Vec::new(),
                        skipped: 0,
                        error: Some(e.message),
                    };
                    s.revs.accounts += 1;
                }
            }
        }
        notify_state_dirty(&state, main_hwnd_raw);
    });
}

fn reset_drag_state(ctx: &UiThreadContext) {
    if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        inter.active_drag = None;
        inter.pressed_zone = None;
    }
    push_dock_frame(ctx);
}

fn commit_dock_block_move(ctx: &UiThreadContext, block_id: &str, before_id: Option<&str>) {
    let changed = {
        let mut s = ctx.state.write().unwrap();
        let ch = s.settings.move_dock_block(block_id, before_id).unwrap_or(false);
        if ch {
            s.ui_revision += 1;
            s.revs.settings += 1;
        }
        ch
    };
    if changed {
        save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
        sync_placement(ctx, true);
        push_panel_incremental_patch(ctx);
    } else {
        push_dock_frame(ctx);
    }
}

fn recover_destroyed_dock(ctx: &UiThreadContext) {
    if ctx.explicit_quit.load(Ordering::Acquire) {
        return;
    }
    if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
        tb.embedded = false;
        tb.saved_styles = None;
        tb.invalidate_cache();
    }
    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
        r.reset_render_target();
    }
    let hinst = unsafe { GetModuleHandleW(None).unwrap() };
    let new_dock = create_dock_window(hinst.into());
    ctx.dock_hwnd.set(new_dock);
    sync_placement(ctx, false);
}

fn handle_state_updated(ctx: &UiThreadContext) {
    ctx.state
        .read()
        .unwrap()
        .coords
        .state_dirty
        .store(false, Ordering::Release);
    let (
        (hovered, pressed, drag_blk, guide_x, drag_win),
        preview_vis,
        preview_key,
        preview_sys,
        preview_router,
        preview_rate,
    ) = ctx
        .interaction
        .try_borrow()
        .map(|i| {
            (
                i.drag_render_params(),
                i.preview_visible,
                i.preview_card_key.clone(),
                i.preview_system,
                i.preview_router,
                i.preview_rate,
            )
        })
        .unwrap_or((
            (None, None, None, None, false),
            false,
            None,
            false,
            false,
            false,
        ));
    let model = ctx.state.read().unwrap().dock_model_with_drag(
        hovered, pressed, drag_blk, guide_x, drag_win,
    );
    let target_w = DockRenderer::logical_width(&model);
    let cur_lw = ctx
        .taskbar
        .try_borrow()
        .map(|t| {
            ((t.last_bounds.width as f32) * 96.0 / (t.dpi.max(96) as f32)).round() as i32
        })
        .unwrap_or(0);
    let (dragging, anim_target) = ctx
        .interaction
        .try_borrow()
        .map(|i| (i.is_dragging(), i.anim_target))
        .unwrap_or((false, 0));
    if !dragging && ((target_w - cur_lw).abs() >= 4 || target_w != anim_target) {
        sync_placement(ctx, true);
    } else {
        push_dock_frame(ctx);
    }
    if preview_vis {
        if preview_sys {
            show_system_preview(ctx);
        } else if preview_router {
            show_router_preview(ctx);
        } else if preview_rate {
            show_rate_preview(ctx);
        } else if let Some(key) = preview_key {
            if let Some(idx) = model.visible_rings.iter().position(|r| r.card_key == key) {
                show_ring_preview(ctx, idx);
            }
        }
    }
    push_panel_incremental_patch(ctx);
}

fn handle_ui_commands(ctx: &UiThreadContext) {
    let cmds: Vec<UiCommand> = {
        let mut s = ctx.state.write().unwrap();
        std::mem::take(&mut s.pending_commands)
    };
    for cmd in cmds {
        match cmd {
            UiCommand::OpenPanel {
                view,
                pin,
                focus_card_key,
            } => open_panel(ctx, &view, pin, true, focus_card_key),
            UiCommand::HidePanel => {
                hide_preview(ctx);
                hide_panel(ctx);
            }
            UiCommand::SyncPlacement => sync_placement(ctx, true),
            UiCommand::ShowBalloon(ev) => {
                TrayIcon::show_balloon(ctx.broadcast_hwnd, &ev.title, &ev.body, ev.warning);
            }
            UiCommand::PickCodexImportFiles => spawn_codex_import_picker(ctx),
            UiCommand::ExportRouterCsv(pk) => spawn_router_csv_export(ctx, pk),
            UiCommand::OpenUrl(url) => open_trusted_release_url(&url),
            UiCommand::Quit => request_clean_quit(ctx),
        }
    }
}

fn spawn_router_csv_export(ctx: &UiThreadContext, project_key: String) {
    let state = ctx.state.clone();
    let rt = ctx.rt_handle.clone();
    let main_hwnd_raw = ctx.broadcast_hwnd.0 as isize;
    let owner_raw = ctx.panel.hwnd.0 as isize;
    let (zh, resolved_key) = {
        let s = state.read().unwrap();
        let zh = s.settings.locale.to_ascii_lowercase().starts_with("zh");
        let pk = if project_key.is_empty() || project_key.eq_ignore_ascii_case("all") {
            s.router
                .projects
                .first()
                .and_then(|p| p.get("key").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string()
        } else {
            project_key
        };
        (zh, pk)
    };
    if resolved_key.is_empty() {
        if let Ok(mut s) = state.write() {
            s.set_operation(
                "exportRouterCsv",
                "error",
                if zh { "当前无可用 Router 项目可导出" } else { "No Router project to export" },
            );
        }
        notify_state_dirty(&state, main_hwnd_raw);
        return;
    }
    let default_name = format!(
        "router-history-{}.csv",
        chrono::Local::now().format("%Y%m%d-%H%M")
    );
    std::thread::spawn(move || {
        let Some(path) = pick_save_csv_path(HWND(owner_raw as *mut _), &default_name, zh) else {
            return;
        };
        rt.spawn(async move {
            let client = zgs_core::router::RouterClient::default();
            match client.export_csv(&resolved_key).await {
                Ok(csv) => {
                    let mut out = String::with_capacity(csv.len() + 3);
                    if !csv.starts_with('\u{FEFF}') {
                        out.push('\u{FEFF}');
                    }
                    out.push_str(&csv);
                    let write_res = std::fs::write(&path, out.as_bytes());
                    if let Ok(mut s) = state.write() {
                        match write_res {
                            Ok(_) => s.set_operation(
                                "exportRouterCsv",
                                "success",
                                if zh {
                                    format!("已导出 CSV：{path}")
                                } else {
                                    format!("Exported CSV: {path}")
                                },
                            ),
                            Err(e) => s.set_operation(
                                "exportRouterCsv",
                                "error",
                                if zh {
                                    format!("写入 CSV 失败：{e}")
                                } else {
                                    format!("Failed to write CSV: {e}")
                                },
                            ),
                        }
                    }
                }
                Err(e) => {
                    if let Ok(mut s) = state.write() {
                        s.set_operation(
                            "exportRouterCsv",
                            "error",
                            if zh {
                                format!("导出失败：{e}")
                            } else {
                                format!("Export failed: {e}")
                            },
                        );
                    }
                }
            }
            notify_state_dirty(&state, main_hwnd_raw);
        });
    });
}

fn handle_webview_messages(ctx: &UiThreadContext) {
    let msgs = ctx.panel.take_messages();
    for raw in msgs {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            match v.get("action").and_then(|x| x.as_str()) {
                Some("ready") => {
                    if let Some(initial) = ctx.panel.on_js_ready() {
                        ctx.panel.post_json(initial);
                    }
                }
                Some("navigate") => {
                    if let Some(view) = v.get("view").and_then(|x| x.as_str()) {
                        open_panel(ctx, view, true, true, None);
                    }
                }
                Some("setPinned") => {
                    if let Some(p) = v.get("pinned").and_then(|x| x.as_bool()) {
                        ctx.panel.set_pinned(p);
                        push_panel_incremental_patch(ctx);
                    }
                }
                Some("routerControl") if !ctx.panel.is_pinned() => {
                    let zh = ctx
                        .state
                        .read()
                        .unwrap()
                        .settings
                        .locale
                        .to_ascii_lowercase()
                        .starts_with("zh");
                    if let Ok(mut s) = ctx.state.write() {
                        s.set_operation(
                            "routerControl",
                            "error",
                            if zh {
                                "请先固定面板（点击右上角「固定」）后再执行 Router 控制操作"
                            } else {
                                "Pin the panel before issuing Router control actions"
                            },
                        );
                    }
                    notify_state_dirty(&ctx.state, ctx.broadcast_hwnd.0 as isize);
                }
                _ => {
                    if let Some(cmd) = handle_webview_message(
                        &ctx.state,
                        ctx.broadcast_hwnd.0 as isize,
                        &ctx.rt_handle,
                        &raw,
                    ) {
                        match cmd {
                            UiCommand::HidePanel => {
                                if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
                                    inter.dismissed_zone = inter.hovered_zone;
                                }
                                hide_panel(ctx);
                            }
                            UiCommand::SyncPlacement => sync_placement(ctx, true),
                            UiCommand::PickCodexImportFiles => spawn_codex_import_picker(ctx),
                            UiCommand::ExportRouterCsv(pk) => spawn_router_csv_export(ctx, pk),
                            UiCommand::OpenUrl(url) => open_trusted_release_url(&url),
                            UiCommand::ShowBalloon(ev) => {
                                TrayIcon::show_balloon(
                                    ctx.broadcast_hwnd,
                                    &ev.title,
                                    &ev.body,
                                    ev.warning,
                                );
                            }
                            UiCommand::Quit => request_clean_quit(ctx),
                            UiCommand::OpenPanel {
                                view,
                                pin,
                                focus_card_key,
                            } => open_panel(ctx, &view, pin, true, focus_card_key),
                        }
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn broadcast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_STATE_UPDATED => {
            if let Some(ctx) = current_ctx() {
                handle_state_updated(&ctx);
            }
            LRESULT(0)
        }
        WM_UI_COMMAND => {
            if let Some(ctx) = current_ctx() {
                handle_ui_commands(&ctx);
            }
            LRESULT(0)
        }
        WM_WEBVIEW_MESSAGE => {
            if let Some(ctx) = current_ctx() {
                handle_webview_messages(&ctx);
            }
            LRESULT(0)
        }
        WM_APP_ACTIVATE => {
            if let Some(ctx) = current_ctx() {
                sync_placement(&ctx, false);
                open_panel(&ctx, "settings", true, true, None);
            }
            LRESULT(0)
        }
        WM_APP_RECOVER_DOCK => {
            if let Some(ctx) = current_ctx() {
                recover_destroyed_dock(&ctx);
            }
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK {
                if let Some(ctx) = current_ctx() {
                    sync_placement(&ctx, false);
                    open_panel(&ctx, "settings", true, true, None);
                }
            } else if ev == WM_LBUTTONUP {
                if let Some(ctx) = current_ctx() {
                    sync_placement(&ctx, false);
                    if ctx.panel.is_visible() {
                        hide_panel(&ctx);
                    } else {
                        open_panel(&ctx, "usage", true, true, None);
                    }
                }
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd, None);
            } else if ev == NIN_BALLOONUSERCLICK {
                if let Some(ctx) = current_ctx() {
                    let upd_url = ctx
                        .state
                        .read()
                        .ok()
                        .and_then(|s| s.available_update.as_ref().map(|u| u.page_url.clone()));
                    if let Some(url) = upd_url {
                        open_trusted_release_url(&url);
                    } else {
                        open_panel(&ctx, "quota", true, true, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_LEAVE_CHECK => {
            if let Some(ctx) = current_ctx() {
                on_leave_check_tick(&ctx);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_RESUME_REFRESH => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RESUME_REFRESH);
            }
            if let Some(ctx) = current_ctx() {
                sync_placement(&ctx, false);
                trigger_quota_refresh(ctx.state.clone(), hwnd.0 as isize, &ctx.rt_handle, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_PREWARM_WEBVIEW => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_PREWARM_WEBVIEW);
            }
            if let Some(ctx) = current_ctx() {
                let light = ctx.state.read().unwrap().settings.usage_board_light_theme;
                ctx.panel.prewarm(light);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_ANIMATION => {
            if let Some(ctx) = current_ctx() {
                let settled = if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
                    if let Some(cur) = inter.anim_width {
                        let target = inter.anim_target as f32;
                        let next = cur + (target - cur) * 0.28;
                        if (target - next).abs() < 1.0 {
                            inter.anim_width = Some(target);
                            true
                        } else {
                            inter.anim_width = Some(next);
                            false
                        }
                    } else {
                        true
                    }
                } else {
                    true
                };
                if settled {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIMATION);
                    }
                }
                sync_placement(&ctx, true);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_WATCHDOG => {
            if let Some(ctx) = current_ctx() {
                let (dragging, release_preview_buf) = ctx
                    .interaction
                    .try_borrow_mut()
                    .map(|mut i| {
                        let rel = !i.preview_visible
                            && i.preview_hidden_since
                                .is_some_and(|t| t.elapsed().as_secs() >= 30);
                        if rel {
                            i.preview_hidden_since = None;
                        }
                        (i.is_dragging(), rel)
                    })
                    .unwrap_or((false, false));
                if !dragging {
                    sync_placement(&ctx, false);
                }
                if release_preview_buf {
                    if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
                        pr.release_surface();
                    }
                }
                ctx.panel.maybe_suspend_or_reclaim_idle();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_SESSION_SETTLE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SESSION_SETTLE);
            }
            if let Some(ctx) = current_ctx() {
                let dragging = ctx
                    .interaction
                    .try_borrow()
                    .map(|i| i.is_dragging())
                    .unwrap_or(false);
                if !dragging {
                    if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                        tb.invalidate_cache();
                    }
                    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
                        r.invalidate_cache();
                    }
                    sync_placement(&ctx, false);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_FOREGROUND_SYNC => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_FOREGROUND_SYNC);
            }
            if let Some(ctx) = current_ctx() {
                let dragging = ctx
                    .interaction
                    .try_borrow()
                    .map(|i| i.is_dragging())
                    .unwrap_or(false);
                if !dragging {
                    sync_placement(&ctx, true);
                }
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMRESUMEAUTOMATIC || wparam.0 == PBT_APMRESUMESUSPEND {
                if let Some(ctx) = current_ctx() {
                    ctx.state
                        .read()
                        .unwrap()
                        .coords
                        .reset_sys_baselines
                        .store(true, Ordering::Release);
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_RESUME_REFRESH, 10_000, None);
                    }
                }
            }
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                if ctx.panel.is_visible() && !ctx.panel.is_pinned() {
                    hide_panel(&ctx);
                }
                if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                    tb.invalidate_cache();
                }
                if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
                    r.reset_render_target();
                }
                if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
                    pr.release_surface();
                }
                sync_placement(&ctx, false);
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_SESSION_SETTLE, 700, None);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                    tb.invalidate_cache();
                }
                if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
                    r.reset_render_target();
                }
                sync_placement(&ctx, false);
                let anchor = get_window_screen_bounds(ctx.dock());
                let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                ctx.panel.reposition(anchor, dpi);
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_SESSION_SETTLE, 700, None);
                }
            }
            LRESULT(0)
        }
        _ => {
            if let Some(ctx) = current_ctx() {
                if msg != 0 && msg == ctx.taskbar_created_msg {
                    if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                        tb.embedded = false;
                        tb.invalidate_cache();
                    }
                    if let Ok(mut tray) = ctx.tray.try_borrow_mut() {
                        tray.ensure_installed();
                    }
                    sync_placement(&ctx, false);
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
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
                if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
                    r.invalidate_cache();
                }
                push_dock_frame(&ctx);
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Some(ctx) = current_ctx() {
                let cursor_id = ctx
                    .interaction
                    .try_borrow()
                    .ok()
                    .map(|i| match &i.active_drag {
                        Some(ActiveDrag::Block { started: true, .. }) => IDC_SIZEWE,
                        Some(ActiveDrag::Window { started: true, .. }) => IDC_SIZEALL,
                        _ => match i.hovered_zone {
                            Some(z) if z.is_interactive() => IDC_HAND,
                            _ => IDC_SIZEALL,
                        },
                    })
                    .unwrap_or(IDC_ARROW);
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(cur));
                        return LRESULT(1);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_STATE_UPDATED => {
            if let Some(ctx) = current_ctx() {
                handle_state_updated(&ctx);
            }
            LRESULT(0)
        }
        WM_UI_COMMAND => {
            if let Some(ctx) = current_ctx() {
                handle_ui_commands(&ctx);
            }
            LRESULT(0)
        }
        WM_WEBVIEW_MESSAGE => {
            if let Some(ctx) = current_ctx() {
                handle_webview_messages(&ctx);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Some(ctx) = current_ctx() {
                let drag_snapshot = ctx.interaction.borrow().active_drag.clone();
                if let Some(drag) = drag_snapshot {
                    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                    let scale = (dpi.max(96) as f32) / 96.0;
                    let drag_x = unsafe { GetSystemMetrics(SM_CXDRAG).max(6) };
                    let drag_y = unsafe { GetSystemMetrics(SM_CYDRAG).max(6) };

                    match drag {
                        ActiveDrag::Block {
                            block_id,
                            press_client,
                            started,
                            drop: prev_drop,
                        } => {
                            let dx = (x - press_client.0).abs();
                            let dy = (y - press_client.1).abs();
                            let thresh_x = (drag_x as f32).max(6.0 * scale);
                            let thresh_y = (drag_y as f32).max(6.0 * scale);
                            if !started && dx < thresh_x && dy < thresh_y {
                                return LRESULT(0);
                            }
                            if !started {
                                unsafe {
                                    let _ = KillTimer(Some(hwnd), TIMER_HOVER_DWELL);
                                    if let Ok(cur) = LoadCursorW(None, IDC_SIZEWE) {
                                        SetCursor(Some(cur));
                                    }
                                }
                                hide_preview(&ctx);
                                hide_panel(&ctx);
                            }
                            let drop = ctx
                                .renderer
                                .try_borrow()
                                .ok()
                                .and_then(|r| {
                                    r.layout.find_block_drop(
                                        &block_id,
                                        x / scale,
                                        y / scale,
                                        DOCK_LOGICAL_HEIGHT as f32,
                                    )
                                });
                            let changed = !started || drop != prev_drop;
                            {
                                let mut inter = ctx.interaction.borrow_mut();
                                inter.pressed_zone = None;
                                inter.hovered_zone = None;
                                inter.active_drag = Some(ActiveDrag::Block {
                                    block_id,
                                    press_client,
                                    started: true,
                                    drop,
                                });
                            }
                            if changed {
                                push_dock_frame(&ctx);
                            }
                            return LRESULT(0);
                        }
                        ActiveDrag::Window {
                            started,
                            press_screen,
                            press_bounds,
                        } => {
                            let mut pt = POINT::default();
                            unsafe {
                                let _ = GetCursorPos(&mut pt);
                            }
                            let dx = pt.x - press_screen.0;
                            let dy = pt.y - press_screen.1;
                            if !started && dx.abs() < drag_x && dy.abs() < drag_y {
                                return LRESULT(0);
                            }
                            if !started {
                                {
                                    let mut inter = ctx.interaction.borrow_mut();
                                    inter.pressed_zone = None;
                                    inter.active_drag = Some(ActiveDrag::Window {
                                        started: true,
                                        press_screen,
                                        press_bounds,
                                    });
                                }
                                unsafe {
                                    let _ = KillTimer(Some(hwnd), TIMER_HOVER_DWELL);
                                    if let Ok(cur) = LoadCursorW(None, IDC_SIZEALL) {
                                        SetCursor(Some(cur));
                                    }
                                }
                                hide_preview(&ctx);
                                hide_panel(&ctx);
                            }
                            let new_x = press_bounds.x + dx;
                            let new_y = press_bounds.y + dy;
                            let snap_dist = ((44.0 * dpi.max(96) as f32) / 96.0).round() as i32;
                            let near_tb = find_taskbar_near_rect(
                                new_x,
                                new_y,
                                press_bounds.width,
                                press_bounds.height,
                                snap_dist,
                            );
                            {
                                let mut s = ctx.state.write().unwrap();
                                if let Some(tb) = near_tb {
                                    s.settings.taskbar_docked = true;
                                    s.settings
                                        .extra
                                        .insert("dockTaskbarX".into(), serde_json::json!(new_x));
                                    s.settings.extra.insert(
                                        "dockTaskbarMonitor".into(),
                                        serde_json::json!(tb.monitor_key),
                                    );
                                } else {
                                    s.settings.taskbar_docked = false;
                                    s.settings.window_x = Some(new_x);
                                    s.settings.window_y = Some(new_y);
                                }
                                s.revs.settings += 1;
                            }
                            // Skip synchronous 120ms Explorer probe during active drag!
                            sync_placement(&ctx, true);
                            return LRESULT(0);
                        }
                    }
                }

                // Hover zone tracking (with per-ring precision!)
                let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                let scale = (dpi.max(96) as f32) / 96.0;
                let zone = ctx
                    .renderer
                    .try_borrow()
                    .map(|r| r.hit_test(x / scale, y / scale))
                    .unwrap_or(DockHitZone::Background);
                let opt_zone = (zone != DockHitZone::Background).then_some(zone);

                let (zone_changed, need_track, preview_vis, dismissed) = {
                    let mut inter = ctx.interaction.borrow_mut();
                    let changed = inter.hovered_zone != opt_zone;
                    if changed {
                        inter.hovered_zone = opt_zone;
                        if inter.dismissed_zone != opt_zone {
                            inter.dismissed_zone = None;
                        }
                        inter.hover_card_key = None;
                    }
                    inter.leave_started = None;
                    let nt = !inter.tracking_mouse;
                    inter.tracking_mouse = true;
                    (changed, nt, inter.preview_visible, inter.dismissed_zone)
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
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_HOVER_DWELL);
                    }
                    if let Some(z) = opt_zone {
                        if Some(z) != dismissed {
                            match z {
                                DockHitZone::Ring(idx) => {
                                    if (preview_vis || ctx.panel.is_visible())
                                        && !ctx.panel.is_pinned()
                                    {
                                        // Instant in-place swap across rings / from unpinned panels (< 4ms)!
                                        show_ring_preview(&ctx, idx);
                                    } else if !ctx.panel.is_pinned() {
                                        unsafe {
                                            let _ = SetTimer(
                                                Some(hwnd),
                                                TIMER_HOVER_DWELL,
                                                HOVER_DWELL_MS,
                                                None,
                                            );
                                        }
                                    }
                                }
                                DockHitZone::System => {
                                    // Dedicated instant Native D2D System Metrics card — NEVER shares tok/s hover!
                                    if (preview_vis || ctx.panel.is_visible())
                                        && !ctx.panel.is_pinned()
                                    {
                                        show_system_preview(&ctx);
                                    } else if !ctx.panel.is_pinned() {
                                        unsafe {
                                            let _ = SetTimer(
                                                Some(hwnd),
                                                TIMER_HOVER_DWELL,
                                                HOVER_DWELL_MS,
                                                None,
                                            );
                                        }
                                    }
                                }
                                DockHitZone::Router => {
                                    // Dedicated instant (<4ms) Native D2D Router hover card!
                                    if (preview_vis || ctx.panel.is_visible())
                                        && !ctx.panel.is_pinned()
                                    {
                                        show_router_preview(&ctx);
                                    } else if !ctx.panel.is_pinned() {
                                        unsafe {
                                            let _ = SetTimer(
                                                Some(hwnd),
                                                TIMER_HOVER_DWELL,
                                                HOVER_DWELL_MS,
                                                None,
                                            );
                                        }
                                    }
                                }
                                DockHitZone::Rate => {
                                    // Dedicated instant (<4ms) Native D2D tok/s hover card — zero WebView2 startup lag!
                                    if (preview_vis || ctx.panel.is_visible())
                                        && !ctx.panel.is_pinned()
                                    {
                                        show_rate_preview(&ctx);
                                    } else if !ctx.panel.is_pinned() {
                                        unsafe {
                                            let _ = SetTimer(
                                                Some(hwnd),
                                                TIMER_HOVER_DWELL,
                                                HOVER_DWELL_MS,
                                                None,
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_HOVER_DWELL);
            }
            if let Some(ctx) = current_ctx() {
                {
                    let mut inter = ctx.interaction.borrow_mut();
                    inter.tracking_mouse = false;
                    inter.hovered_zone = None;
                    inter.dismissed_zone = None;
                    if inter.preview_visible || (ctx.panel.is_visible() && !ctx.panel.is_pinned()) {
                        inter.leave_started = Some(Instant::now());
                    }
                }
                push_dock_frame(&ctx);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_HOVER_DWELL);
            }
            if let Some(ctx) = current_ctx() {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    SetCapture(hwnd);
                }
                let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                let scale = (dpi.max(96) as f32) / 96.0;
                let lx = x / scale;
                let ly = y / scale;
                let (pressed, block_id, block_count) = ctx
                    .renderer
                    .try_borrow()
                    .map(|r| {
                        let z = r.hit_test(lx, ly);
                        let bid = r.layout.block_at(lx, ly).map(String::from);
                        let cnt = r.layout.blocks.iter().filter(|b| b.right > b.left).count();
                        (z, bid, cnt)
                    })
                    .unwrap_or((DockHitZone::Background, None, 0));
                let bounds = get_window_screen_bounds(hwnd);

                // Separate module block reordering from whole-bar dragging:
                // - Pressing on the left grip handle, blank margins, dividers, or when <2 blocks -> move whole bar.
                // - Pressing directly on a dock module block (accounts/router/system/rate) -> reorder that module block.
                let drag = match block_id {
                    Some(bid)
                        if block_count >= 2
                            && !matches!(
                                pressed,
                                DockHitZone::MoveHandle
                                    | DockHitZone::CollapseToggle
                                    | DockHitZone::Background
                            ) =>
                    {
                        ActiveDrag::Block {
                            block_id: bid,
                            press_client: (x, y),
                            started: false,
                            drop: None,
                        }
                    }
                    _ => ActiveDrag::Window {
                        started: false,
                        press_screen: (pt.x, pt.y),
                        press_bounds: bounds,
                    },
                };

                {
                    let mut inter = ctx.interaction.borrow_mut();
                    inter.active_drag = Some(drag);
                    inter.pressed_zone = pressed.is_interactive().then_some(pressed);
                }
                push_dock_frame(&ctx);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            // CRITICAL: Extract (active_drag, pressed_zone) BEFORE calling ReleaseCapture(),
            // because Win32 ReleaseCapture() synchronously dispatches WM_CAPTURECHANGED which resets drag state!
            let state_opt = current_ctx().map(|ctx| {
                let (active_drag, pressed_zone) = {
                    let mut inter = ctx.interaction.borrow_mut();
                    let d = inter.active_drag.take();
                    let pz = inter.pressed_zone.take();
                    (d, pz)
                };
                (ctx, active_drag, pressed_zone)
            });
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some((ctx, active_drag, pressed_zone)) = state_opt {
                let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
                let scale = (dpi.max(96) as f32) / 96.0;

                if let Some(drag) = active_drag {
                    match drag {
                        ActiveDrag::Block {
                            block_id,
                            started: true,
                            ..
                        } => {
                            let final_drop = ctx.renderer.try_borrow().ok().and_then(|r| {
                                r.layout.find_block_drop(
                                    &block_id,
                                    x / scale,
                                    y / scale,
                                    DOCK_LOGICAL_HEIGHT as f32,
                                )
                            });
                            if let Some(drop) = final_drop {
                                commit_dock_block_move(&ctx, &block_id, drop.before_id.as_deref());
                            } else {
                                push_dock_frame(&ctx);
                            }
                            return LRESULT(0);
                        }
                        ActiveDrag::Window { started: true, .. } => {
                            push_dock_frame(&ctx);
                            {
                                let topo = display_topology_key(is_remote_session());
                                if let Ok(mut s) = ctx.state.write() {
                                    s.last_topology_key = topo.clone();
                                    s.save_topology_placement(&topo);
                                }
                            }
                            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                push_dock_frame(&ctx);

                let release_zone = ctx
                    .renderer
                    .try_borrow()
                    .map(|r| r.hit_test(x / scale, y / scale))
                    .unwrap_or(DockHitZone::Background);

                // Match press & release target (if cursor stayed inside the same interactive zone)
                let Some(target) = pressed_zone.filter(|&p| p == release_zone) else {
                    return LRESULT(0);
                };

                match target {
                    DockHitZone::CollapseToggle => {
                        hide_preview(&ctx);
                        {
                            let mut s = ctx.state.write().unwrap();
                            s.settings.mini_provider_area_collapsed =
                                !s.settings.mini_provider_area_collapsed;
                            s.revs.settings += 1;
                        }
                        save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
                        sync_placement(&ctx, true);
                    }
                    DockHitZone::Overflow => {
                        hide_preview(&ctx);
                        {
                            let mut s = ctx.state.write().unwrap();
                            s.settings.glass_dock_expanded = !s.settings.glass_dock_expanded;
                            s.revs.settings += 1;
                        }
                        save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
                        sync_placement(&ctx, true);
                    }
                    DockHitZone::Ring(idx) => {
                        let card_key = ctx
                            .state
                            .read()
                            .unwrap()
                            .dock_model()
                            .visible_rings
                            .get(idx)
                            .map(|r| r.card_key.clone());
                        if ctx.panel.is_visible()
                            && ctx.panel.is_pinned()
                            && ctx.panel.active_view() == "quota"
                            && ctx.state.read().unwrap().focus_card_key == card_key
                        {
                            if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
                                inter.dismissed_zone = Some(target);
                            }
                            hide_panel(&ctx);
                        } else {
                            open_panel(&ctx, "quota", true, true, card_key);
                        }
                    }
                    other => {
                        if let Some(view) = zone_to_panel_view(other) {
                            if ctx.panel.is_visible()
                                && ctx.panel.is_pinned()
                                && ctx.panel.active_view() == view
                            {
                                if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
                                    inter.dismissed_zone = Some(target);
                                }
                                hide_panel(&ctx);
                            } else {
                                open_panel(&ctx, view, true, true, None);
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                if let Some(ctx) = current_ctx() {
                    if ctx.interaction.borrow().active_drag.is_some() {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        reset_drag_state(&ctx);
                        return LRESULT(0);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CAPTURECHANGED => {
            if let Some(ctx) = current_ctx() {
                // During taskbar detach/reparent while dragging, Windows briefly drops capture even
                // though the left mouse button is still held — re-acquire capture instead of aborting!
                let lbtn_down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
                let dragging_win = ctx
                    .interaction
                    .try_borrow()
                    .ok()
                    .is_some_and(|i| matches!(i.active_drag, Some(ActiveDrag::Window { started: true, .. })));
                if dragging_win && lbtn_down {
                    unsafe {
                        SetCapture(hwnd);
                    }
                } else {
                    reset_drag_state(&ctx);
                }
            }
            LRESULT(0)
        }
        WM_CANCELMODE => {
            if let Some(ctx) = current_ctx() {
                reset_drag_state(&ctx);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                open_panel(&ctx, "settings", true, true, None);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            show_tray_menu(hwnd, Some((x, y)));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_HOVER_DWELL => {
            if let Some(ctx) = current_ctx() {
                on_hover_dwell_fired(&ctx);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                    tb.invalidate_cache();
                }
                if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
                    r.reset_render_target();
                }
                sync_placement(&ctx, false);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    let _ = SetTimer(Some(ctx.broadcast_hwnd), TIMER_SESSION_SETTLE, 700, None);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(ctx) = current_ctx() {
                if !ctx.explicit_quit.load(Ordering::Acquire) {
                    // Explorer restarted while dock_hwnd was embedded as WS_CHILD:
                    // NEVER quit the app — schedule recreating top-level dock_hwnd via broadcast_hwnd!
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(ctx.broadcast_hwnd),
                            WM_APP_RECOVER_DOCK,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    return LRESULT(0);
                }
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONUP => {
            if let Some(ctx) = current_ctx() {
                let (card_key, is_sys, is_router, is_rate) = ctx
                    .interaction
                    .try_borrow()
                    .map(|i| {
                        (
                            i.preview_card_key.clone(),
                            i.preview_system,
                            i.preview_router,
                            i.preview_rate,
                        )
                    })
                    .unwrap_or((None, false, false, false));
                if is_router {
                    open_panel(&ctx, "router", true, true, None);
                } else if is_sys || is_rate {
                    open_panel(&ctx, "usage", true, true, None);
                } else {
                    open_panel(&ctx, "quota", true, true, card_key);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                open_panel(&ctx, "settings", true, true, None);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                show_tray_menu(ctx.broadcast_hwnd, None);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_tray_menu(hwnd: HWND, client_pt: Option<(f32, f32)>) {
    let Some(ctx) = current_ctx() else { return };
    hide_preview(&ctx);
    let (zh, collapsed, docked, overflow_expanded, ring_mode, has_overrides, update_tag, update_url) = {
        let s = ctx.state.read().unwrap();
        (
            s.settings.locale.to_ascii_lowercase().starts_with("zh"),
            s.settings.mini_provider_area_collapsed,
            s.settings.taskbar_docked,
            s.settings.glass_dock_expanded,
            s.settings.dock_ring_window_mode.clone(),
            !s.settings.dock_ring_provider_window_modes.is_empty(),
            s.available_update.as_ref().map(|u| u.tag_name.clone()),
            s.available_update.as_ref().map(|u| u.page_url.clone()),
        )
    };
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    let scale = (dpi.max(96) as f32) / 96.0;
    let block_move_ctx: Option<(String, Option<String>, Option<Option<String>>)> =
        client_pt.and_then(|(cx, cy)| {
            let r = ctx.renderer.try_borrow().ok()?;
            let id = r.layout.block_at(cx / scale, cy / scale)?.to_string();
            let blocks: Vec<&str> = r
                .layout
                .blocks
                .iter()
                .filter(|b| b.right > b.left)
                .map(|b| b.id.as_str())
                .collect();
            if blocks.len() < 2 {
                return None;
            }
            let idx = blocks.iter().position(|&b| b == id)?;
            let left_before = (idx > 0).then(|| blocks[idx - 1].to_string());
            let right_before = (idx + 1 < blocks.len())
                .then(|| blocks.get(idx + 2).map(|s| (*s).to_string()));
            Some((id, left_before, right_before))
        });

    let can_left = block_move_ctx
        .as_ref()
        .is_some_and(|(_, left, _)| left.is_some());
    let can_right = block_move_ctx
        .as_ref()
        .is_some_and(|(_, _, right)| right.is_some());

    let cmd = TrayIcon::show_context_menu(
        hwnd,
        zh,
        collapsed,
        docked,
        overflow_expanded,
        can_left,
        can_right,
        &ring_mode,
        has_overrides,
        update_tag.as_deref(),
    );
    match cmd {
        CMD_OPEN_UPDATE => {
            if let Some(url) = update_url {
                open_trusted_release_url(&url);
            }
        }
        CMD_RING_SMART | CMD_RING_5H | CMD_RING_7D => {
            let mode = match cmd {
                CMD_RING_5H => "5h",
                CMD_RING_7D => "7d",
                _ => "smart",
            };
            {
                let mut s = ctx.state.write().unwrap();
                s.settings.dock_ring_window_mode = mode.into();
                s.revs.settings += 1;
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
            push_panel_incremental_patch(&ctx);
        }
        CMD_RING_CLEAR_OVERRIDES => {
            {
                let mut s = ctx.state.write().unwrap();
                s.settings.dock_ring_provider_window_modes.clear();
                s.revs.settings += 1;
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
            push_panel_incremental_patch(&ctx);
        }
        CMD_MOVE_BLOCK_LEFT => {
            if let Some((id, Some(before), _)) = block_move_ctx {
                commit_dock_block_move(&ctx, &id, Some(&before));
            }
        }
        CMD_MOVE_BLOCK_RIGHT => {
            if let Some((id, _, Some(before_opt))) = block_move_ctx {
                commit_dock_block_move(&ctx, &id, before_opt.as_deref());
            }
        }
        CMD_USAGE => open_panel(&ctx, "usage", true, true, None),
        CMD_QUOTA => open_panel(&ctx, "quota", true, true, None),
        CMD_STRATEGY => open_panel(&ctx, "quota", true, true, Some("__strategy__".into())),
        CMD_ROUTER => open_panel(&ctx, "router", true, true, None),
        CMD_SETTINGS => open_panel(&ctx, "settings", true, true, None),
        CMD_REFRESH => {
            trigger_quota_refresh(ctx.state.clone(), ctx.broadcast_hwnd.0 as isize, &ctx.rt_handle, true);
        }
        CMD_TOGGLE_OVERFLOW => {
            {
                let mut s = ctx.state.write().unwrap();
                s.settings.glass_dock_expanded = !s.settings.glass_dock_expanded;
                s.revs.settings += 1;
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
            push_panel_incremental_patch(&ctx);
        }
        CMD_TOGGLE_COLLAPSE => {
            {
                let mut s = ctx.state.write().unwrap();
                s.settings.mini_provider_area_collapsed = !s.settings.mini_provider_area_collapsed;
                s.revs.settings += 1;
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
        }
        CMD_TOGGLE_DOCK => {
            {
                let mut s = ctx.state.write().unwrap();
                s.settings.taskbar_docked = !s.settings.taskbar_docked;
                s.revs.settings += 1;
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, false);
        }
        CMD_QUIT => request_clean_quit(&ctx),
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
        WM_DPICHANGED => {
            if let Some(ctx) = current_ctx() {
                let anchor = get_window_screen_bounds(ctx.dock());
                let dpi = window_dpi(hwnd);
                ctx.panel.reposition(anchor, dpi);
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
                        && !cursor_in_active_corridor(&ctx)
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
