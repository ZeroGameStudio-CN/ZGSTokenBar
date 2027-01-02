#![windows_subsystem = "windows"]

mod dismiss;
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
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HDC, InvalidateRect,
    PAINTSTRUCT,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IDC_SIZEALL, IDC_SIZEWE, IsWindow, KillTimer, LoadCursorW, MSG,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXDRAG, SM_CYDRAG, SM_SWAPBUTTON,
    SW_HIDE, SW_SHOWNORMAL, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW,
    SWP_NOSIZE, SetCursor, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_ACTIVATE,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CREATE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_INPUT, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};
use zgs_core::ipc::UiBounds;
use zgs_core::paths::{AppPaths, appdata_local};
use zgs_core::providers::accounts::manage_codex_accounts;

use crate::dock::{BlockDropTarget, DockHitZone, DockRenderer, PreviewRenderer, PreviewState, PreviewTarget};
use crate::state::{
    DomainRevs, ImportPreviewState, SharedAppState, UiCommand, WM_STATE_UPDATED, WM_UI_COMMAND,
    handle_webview_message, notify_state_dirty, read_state, save_settings_bg,
    shutdown_background_runtime, spawn_background_runtime, trigger_quota_refresh,
    trigger_router_history_fetch, write_state,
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
use crate::webview::{
    WM_WEBVIEW_MESSAGE, WM_WEBVIEW_RECOVER, WebPanelHost, disable_dwm_transitions,
    place_popup_near_anchor,
};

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
const TIMER_PREWARM_PREVIEW: usize = 5;
const TIMER_ANIMATION: usize = 6;
const TIMER_SESSION_SETTLE: usize = 7;
const TIMER_FOREGROUND_SYNC: usize = 8;
const TIMER_PREVIEW_FRAME: usize = 9;
const TIMER_RECOVER_DOCK: usize = 10;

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

const HOVER_DWELL_MS: u32 = 85;
const HOVER_LEAVE_GRACE_MS: u128 = 170;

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
    leave_started: Option<Instant>,
    tracking_mouse: bool,
    active_drag: Option<ActiveDrag>,
    preview_visible: bool,
    preview_hidden_since: Option<Instant>,
    preview_rect: Option<(i32, i32, i32, i32)>,
    preview_tracking: bool,
    preview_listener: Option<dismiss::PressListener>,
    preview_painted_at: Option<Instant>,
    preview_pending: bool,
    fallback_pressed: bool,
    preview_press: Option<bool>,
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

    fn reset_for_dock_recovery(&mut self) {
        self.hovered_zone = None;
        self.pressed_zone = None;
        self.dismissed_zone = None;
        self.leave_started = None;
        self.tracking_mouse = false;
        self.active_drag = None;
        self.anim_width = None;
        self.anim_target = 0;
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
    import_picker_in_flight: Arc<AtomicBool>,
    csv_export_in_flight: Arc<AtomicBool>,
    renderer: RefCell<DockRenderer>,
    preview_renderer: RefCell<PreviewRenderer>,
    taskbar: RefCell<TaskbarHostState>,
    interaction: RefCell<InteractionState>,
    panel: WebPanelHost,
    tray: RefCell<Option<TrayIcon>>,
    taskbar_created_msg: u32,
}

impl UiThreadContext {
    fn dock(&self) -> HWND {
        self.dock_hwnd.get()
    }
}

fn try_create_dock_window(
    hinst: windows::Win32::Foundation::HINSTANCE,
) -> windows::core::Result<HWND> {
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

fn panic_log_path(paths: &AppPaths) -> std::path::PathBuf {
    if paths.isolated_data_root {
        paths.data_dir.join("diagnostics").join("last-panic.log")
    } else {
        appdata_local()
            .join("ZGSTokenBar")
            .join("diagnostics")
            .join("last-panic.log")
    }
}

fn sanitize_panic_payload(raw: &str) -> String {
    let mut out = Vec::new();
    let mut redact_next = false;
    for tok in raw.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        let clean = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '(' | '{' | '}' | '[' | ']'));
        let clean_lower = clean.to_ascii_lowercase();
        if redact_next {
            redact_next = false;
            out.push("[REDACTED]".to_string());
            continue;
        }
        if matches!(clean_lower.as_str(), "bearer" | "authorization:" | "authorization") {
            out.push(tok.to_string());
            redact_next = true;
            continue;
        }
        if clean.starts_with("sk-")
            || clean.starts_with("eyJ")
            || clean.starts_with("ya29.")
            || clean.starts_with("ghp_")
            || clean.starts_with("gho_")
            || clean.contains('@')
        {
            out.push("[REDACTED]".to_string());
            continue;
        }
        if let Some((k, _)) = tok.split_once('=').or_else(|| tok.split_once(':')) {
            let kl = k.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').to_ascii_lowercase();
            if ["token", "secret", "password", "passwd", "api_key", "apikey", "cookie", "authorization", "credential"]
                .iter()
                .any(|s| kl.contains(s))
            {
                out.push(format!("{k}=[REDACTED]"));
                continue;
            }
        }
        if lower.len() > 64 && clean.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=')) {
            out.push("[REDACTED]".to_string());
            continue;
        }
        out.push(tok.to_string());
    }
    let joined = out.join(" ");
    const MAX_CHARS: usize = 512;
    if joined.chars().count() <= MAX_CHARS {
        joined
    } else {
        let mut s: String = joined.chars().take(MAX_CHARS).collect();
        s.push_str("...");
        s
    }
}

fn write_panic_report(path: &std::path::Path, location: &str, payload: &str) {
    let ts = chrono::Utc::now().to_rfc3339();
    let thread = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string();
    let sanitized = sanitize_panic_payload(payload);
    let body = format!(
        "timestamp={ts}\nversion={}\npid={}\nthread={thread}\nlocation={location}\npayload={sanitized}\n",
        zgs_core::PRODUCT_VERSION,
        std::process::id(),
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, body.as_bytes());
}

fn install_panic_hook(paths: &AppPaths) {
    let log_path = panic_log_path(paths);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown".into());
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                *s
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.as_str()
            } else {
                "non-string panic payload"
            };
            write_panic_report(&log_path, &loc, payload);
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            prev(info);
        }));
    }));
}

fn main() {
    let open_settings_on_start = parse_startup_args();
    let paths = AppPaths::resolve();
    install_panic_hook(&paths);

    // Short-lived packaged acceptance host: same scanner, IPC handler and
    // inspection payload, no tray, taskbar, network or ledger workers.
    if std::env::args().any(|a| a == "--isolated-monitor") {
        if !paths.isolated_data_root {
            return;
        }
        let state = Arc::new(RwLock::new(SharedAppState::new(paths)));
        let runtime = spawn_background_runtime(state.clone(), 0);
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if read_state(&state)
                .pending_commands
                .iter()
                .any(|c| matches!(c, UiCommand::Quit))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        shutdown_background_runtime(&state, runtime);
        return;
    }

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
        let Ok(hinst) = GetModuleHandleW(None) else {
            CoUninitialize();
            return;
        };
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
            WS_EX_TOOLWINDOW,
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

        let dock_hwnd = try_create_dock_window(hinst.into()).expect("create dock window");

        let preview_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            w!("ZGSTokenBarPreviewClass"),
            w!("ZGSTokenBar Preview"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create preview window");
        disable_dwm_transitions(preview_hwnd);

        let panel_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("ZGSTokenBarPanelClass"),
            w!("ZGSTokenBar Panel"),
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
        .expect("create panel window");

        let runtime = spawn_background_runtime(state.clone(), broadcast_hwnd.0 as isize);
        let rt_handle = runtime.handle().clone();
        let renderer = DockRenderer::new().expect("Direct2D init");
        let preview_renderer = PreviewRenderer::new().expect("Preview D2D init");
        let isolated_root = read_state(&state).paths.isolated_data_root;
        let tray = (!isolated_root).then(|| TrayIcon::install(broadcast_hwnd));
        let panel = WebPanelHost::new(panel_hwnd, broadcast_hwnd, &paths_for_panel);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        let ctx = Rc::new(UiThreadContext {
            state: state.clone(),
            rt_handle,
            broadcast_hwnd,
            dock_hwnd: Cell::new(dock_hwnd),
            preview_hwnd,
            explicit_quit: AtomicBool::new(false),
            import_picker_in_flight: Arc::new(AtomicBool::new(false)),
            csv_export_in_flight: Arc::new(AtomicBool::new(false)),
            renderer: RefCell::new(renderer),
            preview_renderer: RefCell::new(preview_renderer),
            taskbar: RefCell::new(TaskbarHostState::default()),
            interaction: RefCell::new(InteractionState::default()),
            panel,
            tray: RefCell::new(tray),
            taskbar_created_msg,
        });
        sync_placement(&ctx, false);

        if open_settings_on_start {
            open_panel(&ctx, "settings", true, true, None);
        }
        // Move the single owning `Rc` into `UI_CTX` so teardown drops it to strong count 0
        // BEFORE `DestroyWindow` and `CoUninitialize()`.
        UI_CTX.with(|cell| *cell.borrow_mut() = Some(ctx));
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
        let _ = SetTimer(Some(broadcast_hwnd), TIMER_LEAVE_CHECK, 50, None);
        if !isolated_root {
            // Warm only the native preview. Management views initialize on explicit demand.
            let _ = SetTimer(Some(broadcast_hwnd), TIMER_PREWARM_PREVIEW, 1500, None);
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

        // Strict COM & HWND teardown order:
        // 1) Detach dock from Shell_TrayWnd and capture HWNDs.
        // 2) Drop `ctx` completely (Rc strong count -> 0) BEFORE DestroyWindow & CoUninitialize:
        //    - TrayIcon::drop calls NIM_DELETE while broadcast_hwnd is still valid
        //    - WebPanelHost::drop closes WebView2 controller while panel_hwnd is valid & COM active
        //    - PressListener::drop unregisters Raw Input while preview_hwnd is valid
        //    - DockRenderer / PreviewRenderer release D2D & DWrite COM before CoUninitialize
        //    - TaskbarHostState::drop stops persistent MTA UIA worker cleanly
        // 3) Shut down background runtime before destroying HWNDs so no late PostMessage hits a recycled HWND.
        // 4) Destroy HWNDs, then CoUninitialize().
        let teardown_hwnds = if let Some(ctx) = UI_CTX.with(|cell| cell.borrow_mut().take()) {
            ctx.explicit_quit.store(true, Ordering::Release);
            let dh = ctx.dock();
            if !dh.0.is_null()
                && let Ok(mut tb) = ctx.taskbar.try_borrow_mut()
                && tb.embedded
            {
                detach_child(dh, &mut tb);
            }
            let hwnds = (dh, ctx.preview_hwnd, ctx.panel.hwnd, ctx.broadcast_hwnd);
            debug_assert_eq!(
                Rc::strong_count(&ctx),
                1,
                "UI_CTX leaked Rc reference before teardown"
            );
            drop(ctx);
            Some(hwnds)
        } else {
            None
        };
        shutdown_background_runtime(&state, runtime);
        if let Some((dh, preview_h, panel_h, broadcast_h)) = teardown_hwnds {
            if !dh.0.is_null() {
                let _ = DestroyWindow(dh);
            }
            let _ = DestroyWindow(preview_h);
            let _ = DestroyWindow(panel_h);
            let _ = DestroyWindow(broadcast_h);
        }
        CoUninitialize();
    }
}

fn open_trusted_release_url(url: &str) {
    let allowed = url.starts_with("https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/")
        || zgs_core::reset_forecast::is_trusted_notice_url(url);
    if !allowed {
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
    let mut s = write_state(&ctx.state);
    state::apply_adaptive_taskbar_ring_cap(&mut s, clear_lw, docked, expanded, is_dragging, |st, c| {
        DockRenderer::logical_width(&st.dock_model_for_cap(Some(c)))
    })
}

fn update_width_animation(
    ctx: &UiThreadContext,
    target_lw: i32,
    enable_anim: bool,
    is_dragging: bool,
) -> i32 {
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
    effective_lw
}

fn sync_placement(ctx: &UiThreadContext, skip_probe: bool) {
    let dock_hwnd = ctx.dock();
    if dock_hwnd.0.is_null() || !unsafe { IsWindow(Some(dock_hwnd)).as_bool() } {
        return;
    }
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
            let mut s = write_state(&ctx.state);
            if s.last_topology_key != topo {
                if !s.last_topology_key.is_empty() {
                    let prev = s.last_topology_key.clone();
                    s.save_topology_placement(&prev);
                }
                if !s.restore_topology_placement(&topo) {
                    let dpi = s.window.dpi.max(96) as i32;
                    let w = DockRenderer::logical_width(&s.dock_model()) * dpi / 96;
                    taskbar::legacy::restore(
                        &mut s.settings,
                        is_remote_session(),
                        w,
                        DOCK_LOGICAL_HEIGHT * dpi / 96,
                    );
                    s.app_settings_rev += 1;
                }
                s.last_topology_key = topo;
            }
        }
    }

    let (mut model, docked, expanded, embed, monitor_key, dock_x, win_x, win_y, enable_anim) = {
        let s = read_state(&ctx.state);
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
    let target_lw = DockRenderer::logical_width(&model);
    let mut effective_lw = update_width_animation(ctx, target_lw, enable_anim, is_dragging);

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
        model = read_state(&ctx.state)
            .dock_model_with_drag(hovered, pressed, drag_blk, guide_x, drag_win);
        let adapted_lw = DockRenderer::logical_width(&model);
        effective_lw = update_width_animation(ctx, adapted_lw, enable_anim, is_dragging);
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
    {
        let mut s = write_state(&ctx.state);
        s.window.hwnd = dock_hwnd.0 as isize;
        s.window.visible = actually_visible;
        s.window.bounds = bounds;
        s.window.dpi = tb_snap.0;
        if s.window.embedded && !tb_snap.1 {
            s.window.last_detach_at = Some(chrono::Utc::now());
            s.window.last_detach_reason = Some(tb_snap.2.clone());
        }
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
    let dock_hwnd = ctx.dock();
    if dock_hwnd.0.is_null() || !unsafe { IsWindow(Some(dock_hwnd)).as_bool() } {
        return;
    }
    let (hovered, pressed, drag_blk, guide_x, drag_win) = ctx
        .interaction
        .try_borrow()
        .map(|i| i.drag_render_params())
        .unwrap_or((None, None, None, None, false));
    let model = read_state(&ctx.state)
        .dock_model_with_drag(hovered, pressed, drag_blk, guide_x, drag_win);
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
        r.paint(dock_hwnd, dpi, &model);
    }
}

fn is_preview_zone(zone: DockHitZone) -> bool {
    matches!(zone, DockHitZone::Rate | DockHitZone::Router | DockHitZone::System | DockHitZone::Ring(_))
}

fn select_preview(ctx: &UiThreadContext, zone: DockHitZone, click: bool) {
    if !is_preview_zone(zone) || (!click && ctx.panel.is_pinned()) { return; }
    {
        let mut state = write_state(&ctx.state);
        let Some(target) = state.preview_target(zone) else { return };
        if !state.preview.select(target, click) { return; }
    }
    refresh_preview(ctx);
}

// No state lock is held while changing HWND visibility or drawing.
fn refresh_preview(ctx: &UiThreadContext) {
    let (frame, palette) = {
        let state = read_state(&ctx.state);
        let Some(frame) = state.preview_frame() else {
            drop(state);
            hide_preview(ctx);
            return;
        };
        let fast = matches!(state.preview.target, Some(PreviewTarget::Rate | PreviewTarget::System));
        state.coords.system_preview_active.store(fast, Ordering::Relaxed);
        (frame, state.settings.background_palette.clone())
    };
    if ctx.panel.is_visible() { hide_panel(ctx); }
    let anchor = get_window_screen_bounds(ctx.dock());
    let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
    let scale = dpi.max(96) as f32 / 96.0;
    let (lw, lh) = PreviewRenderer::unified_logical_size();
    let (pw, ph) = ((lw as f32 * scale).round() as i32, (lh as f32 * scale).round() as i32);
    let gap = (8.0 * scale).round() as i32;
    let (mut x, mut y, mut w, mut h) = place_popup_near_anchor(anchor, pw, ph, gap);
    if w < pw || h < ph {
        let fit = (w as f32 / lw as f32).min(h as f32 / lh as f32);
        (x, y, w, h) = place_popup_near_anchor(anchor, (lw as f32 * fit) as i32, (lh as f32 * fit) as i32, gap);
    }

    // Atomically render & commit position + size + alpha bitmap BEFORE showing the layered window.
    // If D2D/GDI surface creation, EndDraw, or UpdateLayeredWindow fails, cleanly hide instead of
    // revealing an empty/black layered box.
    let presented = ctx
        .preview_renderer
        .try_borrow_mut()
        .is_ok_and(|mut pr| pr.present_at(ctx.preview_hwnd, (x, y, w, h), dpi, &palette, &frame));
    if !presented {
        hide_preview(ctx);
        return;
    }

    let (need_zorder, need_show) = {
        let Ok(mut inter) = ctx.interaction.try_borrow_mut() else {
            hide_preview(ctx);
            return;
        };
        let was_vis = inter.preview_visible;
        let same_rect = inter.preview_rect == Some((x, y, w, h));
        inter.preview_visible = true;
        inter.preview_hidden_since = None;
        inter.preview_rect = Some((x, y, w, h));
        inter.preview_anchor = anchor;
        if !was_vis {
            inter.leave_started = None;
            inter.preview_listener = dismiss::PressListener::attach(ctx.preview_hwnd);
            inter.fallback_pressed = false;
        }
        inter.preview_painted_at = Some(Instant::now());
        (!was_vis || !same_rect, !was_vis)
    };
    if need_zorder {
        unsafe {
            let _ = SetWindowPos(
                ctx.preview_hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
            );
        }
    }
    if need_show || !is_window_actually_visible(ctx.preview_hwnd) {
        unsafe { let _ = ShowWindow(ctx.preview_hwnd, SW_SHOWNOACTIVATE); }
    }
    let visible = is_window_actually_visible(ctx.preview_hwnd);
    write_state(&ctx.state).window.preview_visible = visible;
}

// Coalesce pointer motion, not clicks. A single trailing frame uses the most
// recent logical position. The popup doesn't need a new monitor lookup on move.
fn paint_pointer_frame(ctx: &UiThreadContext, immediate: bool) {
    let rect = {
        let Ok(mut i) = ctx.interaction.try_borrow_mut() else { return };
        if !i.preview_visible { return; }
        let Some(rect) = i.preview_rect else { return };
        if !immediate && i.preview_painted_at.is_some_and(|at| at.elapsed() < Duration::from_millis(10)) {
            if !i.preview_pending {
                i.preview_pending = unsafe { SetTimer(Some(ctx.preview_hwnd), TIMER_PREVIEW_FRAME, 10, None) } != 0;
            }
            if i.preview_pending { return; }
        }
        if i.preview_pending {
            unsafe { let _ = KillTimer(Some(ctx.preview_hwnd), TIMER_PREVIEW_FRAME); }
            i.preview_pending = false;
        }
        i.preview_painted_at = Some(Instant::now());
        rect
    };
    let (frame, palette) = {
        let state = read_state(&ctx.state);
        (state.preview_frame(), state.settings.background_palette.clone())
    };
    if let Some(frame) = frame {
        let dpi = ctx.taskbar.try_borrow().map(|t| t.dpi).unwrap_or(96);
        let ok = ctx
            .preview_renderer
            .try_borrow_mut()
            .is_ok_and(|mut painter| painter.present_at(ctx.preview_hwnd, rect, dpi, &palette, &frame));
        if !ok {
            hide_preview(ctx);
        }
    } else {
        hide_preview(ctx);
    }
}

fn dismiss_on_press(ctx: &UiThreadContext, point: POINT) {
    let close = ctx.interaction.try_borrow().is_ok_and(|i| {
        i.preview_visible && !i.is_mouse_down() && i.preview_rect.is_some_and(|(x, y, width, height)| {
            dismiss::outside(point, UiBounds { x, y, width, height }, i.preview_anchor)
        })
    });
    if close { hide_preview(ctx); }
}

fn hide_preview(ctx: &UiThreadContext) {
    {
        let mut s = write_state(&ctx.state);
        s.preview = PreviewState::default();
        s.window.preview_visible = false;
        s.coords.system_preview_active.store(false, Ordering::Relaxed);
    }
    let was = ctx
        .interaction
        .try_borrow_mut()
        .map(|mut i| {
            let v = i.preview_visible;
            i.preview_visible = false;
            i.preview_rect = None;
            i.preview_tracking = false;
            i.preview_listener = None;
            i.preview_painted_at = None;
            i.preview_pending = false;
            i.preview_press = None;
            if v {
                i.preview_hidden_since = Some(Instant::now());
            }
            v
        })
        .unwrap_or(false);
    let os_visible = is_window_actually_visible(ctx.preview_hwnd);
    if was || os_visible {
        if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
            pr.invalidate();
        }
        unsafe {
            let _ = KillTimer(Some(ctx.preview_hwnd), TIMER_PREVIEW_FRAME);
            let _ = ShowWindow(ctx.preview_hwnd, SW_HIDE);
        }
        if !was
            && let Ok(mut i) = ctx.interaction.try_borrow_mut()
        {
            i.preview_hidden_since = Some(Instant::now());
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
        let mut s = write_state(&ctx.state);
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
    {
        let mut s = write_state(&ctx.state);
        s.window.panel_visible = ctx.panel.is_visible();
        s.window.panel_view = ctx.panel.active_view();
    }
}

fn hide_panel(ctx: &UiThreadContext) {
    ctx.panel.hide();
    write_state(&ctx.state).window.panel_visible = false;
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
        let s = read_state(&ctx.state);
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

    select_preview(ctx, zone, false);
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
    if preview_vis {
        // No replacement of another component's raw mouse registration. A
        // simple down-edge check also covers desktops without raw input.
        let press = ctx.interaction.try_borrow_mut().is_ok_and(|mut i| {
            if i.preview_listener.is_some() { return false; }
            let down = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter()
                .any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
            let edge=down && !i.fallback_pressed;
            i.fallback_pressed=down;
            edge
        });
        if press {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() { dismiss_on_press(ctx, pt); }
        }
        if read_state(&ctx.state).preview.pinned { return; }
    }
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

struct AtomicFlagReset(Arc<AtomicBool>);
impl Drop for AtomicFlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn spawn_codex_import_picker(ctx: &UiThreadContext) {
    if ctx.import_picker_in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    // Pin panel so WM_ACTIVATE(WA_INACTIVE) from the native modal dialog never hides the owner.
    ctx.panel.set_pinned(true);
    let flag = ctx.import_picker_in_flight.clone();
    let state = ctx.state.clone();
    let main_hwnd_raw = ctx.broadcast_hwnd.0 as isize;
    let anchor_rect = ctx
        .panel
        .screen_bounds()
        .map(|b| (b.x, b.y, b.width, b.height));
    let zh = read_state(&state).is_zh();
    std::thread::spawn(move || {
        let _guard = AtomicFlagReset(flag);
        let files = pick_codex_json_files(anchor_rect, zh);
        if files.is_empty() {
            return;
        }
        let paths = read_state(&state).paths.clone();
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
        let mut s = write_state(&ctx.state);
        let ch = s.settings.move_dock_block(block_id, before_id).unwrap_or(false);
        if ch {
            s.ui_revision += 1;
            s.mark_settings_edited();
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
    hide_preview(ctx);
    if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
        inter.reset_for_dock_recovery();
    }
    if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
        tb.embedded = false;
        tb.saved_styles = None;
        tb.invalidate_cache();
    }
    if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
        r.reset_render_target();
    }
    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    match try_create_dock_window(hinst.into()) {
        Ok(new_dock) => {
            unsafe {
                let _ = KillTimer(Some(ctx.broadcast_hwnd), TIMER_RECOVER_DOCK);
            }
            ctx.dock_hwnd.set(new_dock);
            sync_placement(ctx, false);
        }
        Err(_) => {
            ctx.dock_hwnd.set(HWND::default());
            unsafe {
                let _ = SetTimer(Some(ctx.broadcast_hwnd), TIMER_RECOVER_DOCK, 500, None);
            }
        }
    }
}

fn handle_state_updated(ctx: &UiThreadContext) {
    read_state(&ctx.state)
        .coords
        .state_dirty
        .store(false, Ordering::Release);
    let ((hovered, pressed, drag_blk, guide_x, drag_win), preview_vis) = ctx
        .interaction
        .try_borrow()
        .map(|i| (i.drag_render_params(), i.preview_visible))
        .unwrap_or(((None, None, None, None, false), false));
    let (model, has_preview_target) = {
        let s = read_state(&ctx.state);
        (
            s.dock_model_with_drag(hovered, pressed, drag_blk, guide_x, drag_win),
            s.preview.target.is_some(),
        )
    };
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
    if preview_vis || has_preview_target {
        refresh_preview(ctx);
    }
    push_panel_incremental_patch(ctx);
}

fn dispatch_ui_command(ctx: &UiThreadContext, cmd: UiCommand, from_webview: bool) {
    match cmd {
        UiCommand::OpenPanel {
            view,
            pin,
            focus_card_key,
        } => open_panel(ctx, &view, pin, true, focus_card_key),
        UiCommand::HidePanel => {
            if from_webview {
                if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
                    inter.dismissed_zone = inter.hovered_zone;
                }
            } else {
                hide_preview(ctx);
            }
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

fn handle_ui_commands(ctx: &UiThreadContext) {
    let cmds: Vec<UiCommand> = {
        let mut s = write_state(&ctx.state);
        std::mem::take(&mut s.pending_commands)
    };
    for cmd in cmds {
        dispatch_ui_command(ctx, cmd, false);
    }
}

fn spawn_router_csv_export(ctx: &UiThreadContext, project_key: String) {
    if ctx.csv_export_in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    ctx.panel.set_pinned(true);
    let flag = ctx.csv_export_in_flight.clone();
    let state = ctx.state.clone();
    let rt = ctx.rt_handle.clone();
    let main_hwnd_raw = ctx.broadcast_hwnd.0 as isize;
    let anchor_rect = ctx
        .panel
        .screen_bounds()
        .map(|b| (b.x, b.y, b.width, b.height));
    let (zh, resolved_key) = {
        let s = read_state(&state);
        let zh = s.is_zh();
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
        flag.store(false, Ordering::Release);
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
        let guard = AtomicFlagReset(flag);
        let Some(path) = pick_save_csv_path(anchor_rect, &default_name, zh) else {
            return;
        };
        rt.spawn(async move {
            let _guard = guard;
            let client = zgs_core::router::RouterClient::default();
            match client.export_csv(&resolved_key).await {
                Ok(csv) => {
                    let mut out = String::with_capacity(csv.len() + 3);
                    if !csv.starts_with('\u{FEFF}') {
                        out.push('\u{FEFF}');
                    }
                    out.push_str(&csv);
                    let path_w = path.clone();
                    let write_res = tokio::task::spawn_blocking(move || {
                        std::fs::write(&path_w, out.as_bytes())
                    })
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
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
                    push_panel_incremental_patch(ctx);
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
                    let zh = read_state(&ctx.state).is_zh();
                    write_state(&ctx.state).set_operation(
                        "routerControl",
                        "error",
                        if zh {
                            "请先固定面板（点击右上角「固定」）后再执行 Router 控制操作"
                        } else {
                            "Pin the panel before issuing Router control actions"
                        },
                    );
                    notify_state_dirty(&ctx.state, ctx.broadcast_hwnd.0 as isize);
                }
                _ => {
                    if let Some(cmd) = handle_webview_message(
                        &ctx.state,
                        ctx.broadcast_hwnd.0 as isize,
                        &ctx.rt_handle,
                        &raw,
                    ) {
                        dispatch_ui_command(ctx, cmd, true);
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
        WM_WEBVIEW_RECOVER => {
            if let Some(ctx) = current_ctx() {
                let action = ctx.panel.handle_process_failed_recovery();
                if action.reset
                    && let Ok(mut inter) = ctx.interaction.try_borrow_mut()
                {
                    inter.sent_revs = DomainRevs::default();
                }
                if let Some((view, pinned)) = action.reopen {
                    let focus = if view == "quota" {
                        read_state(&ctx.state).focus_card_key.clone()
                    } else {
                        None
                    };
                    open_panel(&ctx, &view, pinned, false, focus);
                }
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
                        select_preview(&ctx, DockHitZone::Rate, true);
                    }
                }
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd, None);
            } else if ev == NIN_BALLOONUSERCLICK
                && let Some(ctx) = current_ctx()
            {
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
        WM_TIMER if wparam.0 == TIMER_PREWARM_PREVIEW => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_PREWARM_PREVIEW);
            }
            if let Some(ctx) = current_ctx()
                && let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut()
            {
                pr.warm(ctx.preview_hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_RECOVER_DOCK => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RECOVER_DOCK);
            }
            if let Some(ctx) = current_ctx()
                && (ctx.dock().0.is_null() || !unsafe { IsWindow(Some(ctx.dock())).as_bool() })
            {
                recover_destroyed_dock(&ctx);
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
                let (isolated_root, preview_target_none) = {
                    let s = read_state(&ctx.state);
                    (s.paths.isolated_data_root, s.preview.target.is_none())
                };
                if !isolated_root
                    && let Ok(mut tray_opt) = ctx.tray.try_borrow_mut()
                    && let Some(tray) = tray_opt.as_mut()
                    && !tray.is_added()
                {
                    tray.ensure_installed();
                }
                if ctx.dock().0.is_null() || !unsafe { IsWindow(Some(ctx.dock())).as_bool() } {
                    recover_destroyed_dock(&ctx);
                }
                // Watchdog safety net: never allow a stranded visible preview window when no target is active.
                if is_window_actually_visible(ctx.preview_hwnd)
                    && (preview_target_none
                        || ctx.interaction.try_borrow().is_ok_and(|i| !i.preview_visible))
                {
                    hide_preview(&ctx);
                }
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
                if release_preview_buf
                    && let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut()
                {
                    pr.release_surface();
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
            if (wparam.0 == PBT_APMRESUMEAUTOMATIC || wparam.0 == PBT_APMRESUMESUSPEND)
                && let Some(ctx) = current_ctx()
            {
                read_state(&ctx.state)
                    .coords
                    .reset_sys_baselines
                    .store(true, Ordering::Release);
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_RESUME_REFRESH, 10_000, None);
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
                    pr.reset_render_target();
                }
                sync_placement(&ctx, false);
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_SESSION_SETTLE, 700, None);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            if let Some(ctx) = current_ctx() {
                hide_preview(&ctx);
                if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                    tb.invalidate_cache();
                }
                if let Ok(mut r) = ctx.renderer.try_borrow_mut() {
                    r.reset_render_target();
                }
                if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
                    pr.reset_render_target();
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
        WM_SETTINGCHANGE => {
            // Filter WM_SETTINGCHANGE so unrelated system broadcasts (Environment, Policy, intl, etc.)
            // never thrash D2D resources or dismiss the user's preview/panel.
            let is_dpi_override = wparam.0 == 0x009F; // SPI_SETLOGICALDPIOVERRIDE
            let relevant_spi = matches!(wparam.0, 0x002A | 0x002F | 0x009F); // NONCLIENTMETRICS | WORKAREA | LOGICALDPIOVERRIDE
            let area = if lparam.0 != 0 {
                unsafe {
                    let ptr = lparam.0 as *const u16;
                    let mut len = 0usize;
                    while len < 64 && *ptr.add(len) != 0 {
                        len += 1;
                    }
                    Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
                }
            } else {
                None
            };
            let is_theme = area
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("ImmersiveColorSet"));
            let relevant_area = is_theme
                || area.as_deref().is_some_and(|s| {
                    s.eq_ignore_ascii_case("TraySettings")
                        || s.eq_ignore_ascii_case("WindowMetrics")
                        || s.eq_ignore_ascii_case("UserPreferencesMask")
                });
            if (relevant_spi || relevant_area)
                && let Some(ctx) = current_ctx()
            {
                if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                    tb.invalidate_cache();
                }
                if is_theme
                    && let Ok(mut r) = ctx.renderer.try_borrow_mut()
                {
                    r.invalidate_cache();
                }
                sync_placement(&ctx, false);
                if is_dpi_override {
                    let preview_vis = ctx
                        .interaction
                        .try_borrow()
                        .is_ok_and(|i| i.preview_visible);
                    if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
                        pr.reset_render_target();
                    }
                    if preview_vis {
                        refresh_preview(&ctx);
                    }
                }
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
            if let Some(ctx) = current_ctx()
                && msg != 0
                && msg == ctx.taskbar_created_msg
            {
                if let Ok(mut tb) = ctx.taskbar.try_borrow_mut() {
                    tb.embedded = false;
                    tb.invalidate_cache();
                }
                if let Ok(mut tray_opt) = ctx.tray.try_borrow_mut()
                    && let Some(tray) = tray_opt.as_mut()
                {
                    tray.reinstall();
                }
                if ctx.dock().0.is_null() || !unsafe { IsWindow(Some(ctx.dock())).as_bool() } {
                    recover_destroyed_dock(&ctx);
                } else {
                    sync_placement(&ctx, false);
                }
                return LRESULT(0);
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
        WM_ERASEBKGND => LRESULT(1),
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
        WM_WEBVIEW_RECOVER => {
            if let Some(ctx) = current_ctx() {
                let action = ctx.panel.handle_process_failed_recovery();
                if action.reset
                    && let Ok(mut inter) = ctx.interaction.try_borrow_mut()
                {
                    inter.sent_revs = DomainRevs::default();
                }
                if let Some((view, pinned)) = action.reopen {
                    let focus = if view == "quota" {
                        read_state(&ctx.state).focus_card_key.clone()
                    } else {
                        None
                    };
                    open_panel(&ctx, &view, pinned, false, focus);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(ctx) = current_ctx() {
                let hovered = ctx.interaction.try_borrow().ok().and_then(|i| i.hovered_zone);
                if matches!(hovered, Some(DockHitZone::Ring(_) | DockHitZone::Overflow)) {
                    let delta = (wparam.0 >> 16) as i16 as i32;
                    let moved = {
                        let mut s = write_state(&ctx.state);
                        if delta * s.ring_wheel < 0 {
                            s.ring_wheel = 0;
                        }
                        s.ring_wheel += delta;
                        let rows = -(s.ring_wheel / 120) as isize;
                        s.ring_wheel %= 120;
                        s.scroll_accounts(rows)
                    };
                    if moved {
                        push_dock_frame(&ctx);
                        if let Some(zone) = hovered {
                            select_preview(&ctx, zone, false);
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
                let drag_snapshot = ctx
                    .interaction
                    .try_borrow()
                    .ok()
                    .and_then(|i| i.active_drag.clone());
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
                            if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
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
                                if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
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
                                let mut s = write_state(&ctx.state);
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
                                s.mark_settings_edited();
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

                let Some((zone_changed, need_track, preview_vis, dismissed)) = ctx
                    .interaction
                    .try_borrow_mut()
                    .ok()
                    .map(|mut inter| {
                        let changed = inter.hovered_zone != opt_zone;
                        if changed {
                            inter.hovered_zone = opt_zone;
                            if inter.dismissed_zone != opt_zone {
                                inter.dismissed_zone = None;
                            }
                        }
                        inter.leave_started = None;
                        let nt = !inter.tracking_mouse;
                        inter.tracking_mouse = true;
                        (changed, nt, inter.preview_visible, inter.dismissed_zone)
                    })
                else {
                    return LRESULT(0);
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
                    if let Some(z) = opt_zone.filter(|&z| is_preview_zone(z) && Some(z) != dismissed)
                        && !ctx.panel.is_pinned()
                        && !read_state(&ctx.state).preview.pinned
                    {
                        if preview_vis || ctx.panel.is_visible() {
                            select_preview(&ctx, z, false);
                        } else {
                            unsafe { let _ = SetTimer(Some(hwnd), TIMER_HOVER_DWELL, HOVER_DWELL_MS, None); }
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
                if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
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
                if !is_preview_zone(pressed) { hide_preview(&ctx); }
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

                if let Ok(mut inter) = ctx.interaction.try_borrow_mut() {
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
                let (active_drag, pressed_zone) = ctx
                    .interaction
                    .try_borrow_mut()
                    .map(|mut inter| (inter.active_drag.take(), inter.pressed_zone.take()))
                    .unwrap_or((None, None));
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
                                let mut s = write_state(&ctx.state);
                                s.last_topology_key = topo.clone();
                                s.save_topology_placement(&topo);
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
                            let mut s = write_state(&ctx.state);
                            s.settings.mini_provider_area_collapsed =
                                !s.settings.mini_provider_area_collapsed;
                            s.mark_settings_edited();
                        }
                        save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
                        sync_placement(&ctx, true);
                    }
                    DockHitZone::Overflow => {
                        hide_preview(&ctx);
                        {
                            let mut s = write_state(&ctx.state);
                            s.settings.glass_dock_expanded = !s.settings.glass_dock_expanded;
                            s.ring_offset = 0;
                            s.mark_settings_edited();
                        }
                        save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
                        sync_placement(&ctx, true);
                    }
                    other => select_preview(&ctx, other, true),
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0
                && let Some(ctx) = current_ctx()
            {
                if ctx
                    .interaction
                    .try_borrow()
                    .is_ok_and(|i| i.active_drag.is_some())
                {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    reset_drag_state(&ctx);
                    return LRESULT(0);
                }
                hide_preview(&ctx);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CAPTURECHANGED => {
            if let Some(ctx) = current_ctx() {
                // During taskbar detach/reparent while dragging, Windows briefly drops capture even
                // though the primary mouse button is still held — re-acquire capture instead of aborting!
                // Honor left-handed mouse button swap (`SM_SWAPBUTTON`).
                let primary_vk = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 } {
                    VK_RBUTTON
                } else {
                    VK_LBUTTON
                };
                let lbtn_down = unsafe { (GetAsyncKeyState(primary_vk.0 as i32) as u16 & 0x8000) != 0 };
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
                let zone = ctx.interaction.try_borrow().ok().and_then(|i| i.hovered_zone);
                if !zone.is_some_and(is_preview_zone) {
                    open_panel(&ctx, "settings", true, true, None);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            // Use top-level `broadcast_hwnd` as popup owner because `dock_hwnd` may be embedded
            // as WS_CHILD inside Shell_TrayWnd (where SetForegroundWindow(child) fails).
            let owner = current_ctx().map(|c| c.broadcast_hwnd).unwrap_or(hwnd);
            show_tray_menu(owner, Some((x, y)));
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
                if let Ok(mut pr) = ctx.preview_renderer.try_borrow_mut() {
                    pr.reset_render_target();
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
            if let Some(ctx) = current_ctx()
                && !ctx.explicit_quit.load(Ordering::Acquire)
            {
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
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn preview_wheel(ctx: &UiThreadContext, screen: POINT, delta: i16) {
    let Some((x, y, w, h)) =
        ctx.interaction.try_borrow().ok().filter(|i| i.preview_visible).and_then(|i| i.preview_rect)
    else {
        return;
    };
    let Some(point) = PreviewState::logical_point(screen.x - x, screen.y - y, w, h) else { return };
    let redraw = {
        let mut s = write_state(&ctx.state);
        let changed = s.point_preview(Some(point));
        let rows = s.preview.wheel(delta);
        s.scroll_preview(rows) || changed
    };
    if redraw {
        paint_pointer_frame(ctx, false);
    }
}

unsafe extern "system" fn preview_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_INPUT => {
            if let Some(input) = dismiss::preview_input(lparam)
                && let Some(ctx) = current_ctx()
            {
                match input {
                    dismiss::PreviewInput::Press(point) => dismiss_on_press(&ctx, point),
                    dismiss::PreviewInput::Wheel(point, delta) => preview_wheel(&ctx, point, delta),
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam.0 == TIMER_PREVIEW_FRAME => {
            unsafe { let _ = KillTimer(Some(hwnd), TIMER_PREVIEW_FRAME); }
            if let Some(ctx) = current_ctx()
                && ctx.interaction.try_borrow().is_ok_and(|i| i.preview_pending)
            {
                paint_pointer_frame(&ctx, true);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE => {
            if let Some(ctx) = current_ctx() {
                let leaving = msg == WM_MOUSELEAVE;
                let click = msg == WM_LBUTTONUP;
                let (rect, track) = {
                    let Ok(mut i) = ctx.interaction.try_borrow_mut() else { return LRESULT(0) };
                    if !i.preview_visible { return LRESULT(0); }
                    let track = !leaving && !i.preview_tracking;
                    i.preview_tracking = !leaving;
                    (i.preview_rect, track)
                };
                if track {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
                    };
                    unsafe { let _ = TrackMouseEvent(&mut tme); }
                }
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let point =
                    rect.filter(|_| !leaving).and_then(|(_, _, w, h)| PreviewState::logical_point(x, y, w, h));
                let (redraw, drag) = {
                    let mut s = write_state(&ctx.state);
                    let changed = s.point_preview(point);
                    let dragging = s.drag_preview(point, msg == WM_LBUTTONDOWN, click);
                    // Require both halves of the click in the same region. The
                    // trailing button-up of a double-click must not unpin again.
                    let activate = ctx.interaction.try_borrow_mut().is_ok_and(|mut i| {
                        if leaving || dragging {
                            i.preview_press = None;
                        } else if msg == WM_LBUTTONDOWN {
                            i.preview_press = point.map(|_| s.preview.over_close());
                        }
                        click && i.preview_press.take() == Some(s.preview.over_close()) && point.is_some()
                    });
                    if activate {
                        s.preview.click_card();
                    }
                    (changed || activate || dragging, dragging)
                };
                if drag && msg == WM_LBUTTONDOWN {
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                }
                if drag && click {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                if redraw {
                    paint_pointer_frame(&ctx, msg != WM_MOUSEMOVE);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            if let Some(ctx) = current_ctx() {
                write_state(&ctx.state).preview.drag = None;
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(ctx) = current_ctx() {
                let screen = POINT { x: lparam.0 as i16 as i32, y: (lparam.0 >> 16) as i16 as i32 };
                preview_wheel(&ctx, screen, (wparam.0 >> 16) as i16);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => LRESULT(0),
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
        let s = read_state(&ctx.state);
        (
            s.is_zh(),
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
                let mut s = write_state(&ctx.state);
                s.settings.dock_ring_window_mode = mode.into();
                s.mark_settings_edited();
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
            push_panel_incremental_patch(&ctx);
        }
        CMD_RING_CLEAR_OVERRIDES => {
            {
                let mut s = write_state(&ctx.state);
                s.settings.dock_ring_provider_window_modes.clear();
                s.mark_settings_edited();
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
                let mut s = write_state(&ctx.state);
                s.settings.glass_dock_expanded = !s.settings.glass_dock_expanded;
                s.ring_offset = 0;
                s.mark_settings_edited();
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
            push_panel_incremental_patch(&ctx);
        }
        CMD_TOGGLE_COLLAPSE => {
            {
                let mut s = write_state(&ctx.state);
                s.settings.mini_provider_area_collapsed = !s.settings.mini_provider_area_collapsed;
                s.mark_settings_edited();
            }
            save_settings_bg(&ctx.state, &ctx.rt_handle, ctx.broadcast_hwnd.0 as isize);
            sync_placement(&ctx, true);
        }
        CMD_TOGGLE_DOCK => {
            {
                let mut s = write_state(&ctx.state);
                s.settings.taskbar_docked = !s.settings.taskbar_docked;
                s.mark_settings_edited();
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
        WM_ERASEBKGND => {
            let light = current_ctx().is_some_and(|ctx| ctx.panel.is_light_theme());
            let hdc = HDC(wparam.0 as *mut _);
            let mut rc = RECT::default();
            unsafe {
                if !hdc.is_invalid() && GetClientRect(hwnd, &mut rc).is_ok() {
                    // COLORREF is 0x00BBGGRR matching style.css `--bg` (#0b0d12 dark / #f6f7fa light).
                    let bg = if light { COLORREF(0x00FA_F7F6) } else { COLORREF(0x0012_0D0B) };
                    let brush = CreateSolidBrush(bg);
                    if !brush.is_invalid() {
                        let _ = FillRect(hdc, &rc, brush);
                        let _ = DeleteObject(brush.into());
                    }
                }
            }
            LRESULT(1)
        }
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
            if (wparam.0 & 0xFFFF) == 0
                && let Some(ctx) = current_ctx()
                && ctx.panel.is_visible()
                && !ctx.panel.is_pinned()
                && !cursor_in_active_corridor(&ctx)
            {
                hide_panel(&ctx);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod panic_diag_tests {
    use super::*;

    #[test]
    fn panic_diagnostics_redacts_secrets_and_writes_under_isolated_root() {
        let tmp = std::env::temp_dir().join(format!("zgs-panic-test-{}", uuid::Uuid::new_v4().simple()));
        let paths = AppPaths::for_data_dir(tmp.clone());
        let log_path = panic_log_path(&paths);
        assert!(log_path.starts_with(&tmp), "isolated mode must log inside isolated data dir");

        let raw = "auth failed for alice@example.com Bearer eyJhbGciOiJIUzI1NiJ9.abc.def \
                   refresh_token=secret123 sk-proj-1234567890 api_key:topsecret";
        write_panic_report(&log_path, "src/main.rs:42:5", raw);
        let text = std::fs::read_to_string(&log_path).expect("panic log written");
        assert!(text.contains("location=src/main.rs:42:5"));
        assert!(!text.contains("alice@example.com"));
        assert!(!text.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!text.contains("secret123"));
        assert!(!text.contains("sk-proj-1234567890"));
        assert!(!text.contains("topsecret"));
        assert!(text.contains("[REDACTED]"));

        // Long payloads are bounded and valid UTF-8.
        let long = "中文测试".repeat(300);
        let sanitized = sanitize_panic_payload(&long);
        assert!(sanitized.ends_with("..."));
        assert!(sanitized.chars().count() <= 515);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
