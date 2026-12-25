#![windows_subsystem = "windows"]

mod dock;
mod isolation;
mod state;
mod taskbar;
mod tray;
mod webview;

use std::cell::RefCell;
use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, IDC_ARROW, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetTimer, TranslateMessage, WM_ACTIVATE, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_LBUTTONUP, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;
use zgs_core::paths::AppPaths;

use crate::dock::{DockHitZone, DockRenderer};
use crate::state::{
    SharedAppState, UiCommand, WM_STATE_UPDATED, WM_UI_COMMAND, handle_webview_message,
    spawn_background_runtime,
};
use crate::taskbar::{TaskbarHostState, detach_child, get_window_screen_bounds, sync_dock_window};
use crate::tray::{
    CMD_QUIT, CMD_QUOTA, CMD_REFRESH, CMD_ROUTER, CMD_SETTINGS, CMD_USAGE, TrayIcon,
    WM_TRAY_CALLBACK,
};
use crate::webview::{WM_WEBVIEW_MESSAGE, WM_WEBVIEW_READY, WebPanelHost};

const DOCK_LOGICAL_HEIGHT: i32 = 40;
const TIMER_WATCHDOG: usize = 1;

struct UiThreadContext {
    state: Arc<RwLock<SharedAppState>>,
    rt_handle: tokio::runtime::Handle,
    dock_hwnd: HWND,
    renderer: DockRenderer,
    taskbar: TaskbarHostState,
    panel: WebPanelHost,
    _tray: TrayIcon,
    taskbar_created_msg: u32,
}

thread_local! {
    static UI_CTX: RefCell<Option<UiThreadContext>> = const { RefCell::new(None) };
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
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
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
            680,
            540,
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

        let mut ctx = UiThreadContext {
            state: state.clone(),
            rt_handle,
            dock_hwnd,
            renderer,
            taskbar: TaskbarHostState::default(),
            panel,
            _tray: tray,
            taskbar_created_msg,
        };
        sync_placement(&mut ctx);

        UI_CTX.with(|cell| *cell.borrow_mut() = Some(ctx));
        let _ = SetTimer(Some(dock_hwnd), TIMER_WATCHDOG, 2000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean detach from Shell_TrayWnd before exit
        UI_CTX.with(|cell| {
            if let Some(mut ctx) = cell.borrow_mut().take() {
                if ctx.taskbar.embedded {
                    detach_child(ctx.dock_hwnd, &mut ctx.taskbar);
                }
                let _ = DestroyWindow(ctx.panel.hwnd);
            }
        });
        drop(runtime);
        CoUninitialize();
    }
}

fn sync_placement(ctx: &mut UiThreadContext) {
    let (model, embed) = {
        let s = ctx.state.read().unwrap();
        (s.dock_model(), s.settings.embed_in_taskbar)
    };
    let lw = DockRenderer::logical_width(&model);
    sync_dock_window(ctx.dock_hwnd, &mut ctx.taskbar, lw, DOCK_LOGICAL_HEIGHT, embed);
    let bounds = get_window_screen_bounds(ctx.dock_hwnd);
    if let Ok(mut s) = ctx.state.write() {
        s.window.hwnd = ctx.dock_hwnd.0 as isize;
        s.window.visible = true;
        s.window.bounds = bounds;
        s.window.dpi = ctx.taskbar.dpi;
        s.window.embedded = ctx.taskbar.embedded;
        s.window.embed_status = ctx.taskbar.status.clone();
        s.window.last_embed_failure = ctx.taskbar.last_failure.clone();
        s.window.remote_session = ctx.taskbar.remote_session;
        s.window.panel_visible = ctx.panel.visible;
        s.window.panel_view = ctx.panel.active_view.clone();
    }
}

fn open_panel(ctx: &mut UiThreadContext, view: &str, pin: bool) {
    let payload = ctx.state.read().unwrap().webview_payload(view, pin);
    let anchor = get_window_screen_bounds(ctx.dock_hwnd);
    ctx.panel.show(view, anchor, ctx.taskbar.dpi, payload, pin);
    if let Ok(mut s) = ctx.state.write() {
        s.window.panel_visible = ctx.panel.visible;
        s.window.panel_view = ctx.panel.active_view.clone();
    }
}

fn hide_panel(ctx: &mut UiThreadContext) {
    ctx.panel.hide();
    if let Ok(mut s) = ctx.state.write() {
        s.window.panel_visible = false;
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
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let model = ctx.state.read().unwrap().dock_model();
                    ctx.renderer.paint(hwnd, ctx.taskbar.dpi, &model);
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_STATE_UPDATED => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let model = ctx.state.read().unwrap().dock_model();
                    let target_w = DockRenderer::logical_width(&model);
                    let cur_lw = ((ctx.taskbar.last_bounds.width as f32) * 96.0
                        / (ctx.taskbar.dpi.max(96) as f32))
                        .round() as i32;
                    if (target_w - cur_lw).abs() >= 4 {
                        sync_placement(ctx);
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    if ctx.panel.visible {
                        let payload = ctx
                            .state
                            .read()
                            .unwrap()
                            .webview_payload(&ctx.panel.active_view, ctx.panel.pinned);
                        ctx.panel.push_payload(payload);
                    }
                }
            });
            LRESULT(0)
        }
        WM_UI_COMMAND => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let cmds: Vec<UiCommand> = {
                        let mut s = ctx.state.write().unwrap();
                        std::mem::take(&mut s.pending_commands)
                    };
                    for cmd in cmds {
                        match cmd {
                            UiCommand::OpenPanel { view, pin } => open_panel(ctx, &view, pin),
                            UiCommand::HidePanel => hide_panel(ctx),
                            UiCommand::SyncPlacement => sync_placement(ctx),
                            UiCommand::Quit => unsafe { PostQuitMessage(0) },
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_WEBVIEW_READY => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    ctx.panel.on_js_ready();
                }
            });
            LRESULT(0)
        }
        WM_WEBVIEW_MESSAGE => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let msgs = ctx.panel.take_messages();
                    for raw in msgs {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                            match v.get("action").and_then(|x| x.as_str()) {
                                Some("ready") => ctx.panel.on_js_ready(),
                                Some("navigate") => {
                                    if let Some(view) = v.get("view").and_then(|x| x.as_str()) {
                                        open_panel(ctx, view, ctx.panel.pinned);
                                    }
                                }
                                Some("setPinned") => {
                                    if let Some(p) = v.get("pinned").and_then(|x| x.as_bool()) {
                                        ctx.panel.pinned = p;
                                    }
                                }
                                _ => {
                                    if let Some(cmd) =
                                        handle_webview_message(&ctx.state, hwnd.0 as isize, &ctx.rt_handle, &raw)
                                    {
                                        match cmd {
                                            UiCommand::HidePanel => hide_panel(ctx),
                                            UiCommand::SyncPlacement => sync_placement(ctx),
                                            UiCommand::Quit => unsafe { PostQuitMessage(0) },
                                            UiCommand::OpenPanel { view, pin } => {
                                                open_panel(ctx, &view, pin)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let scale = (ctx.taskbar.dpi as f32 / 96.0).max(1.0);
                    let zone = ctx.renderer.hit_test(x / scale, y / scale).unwrap_or(DockHitZone::Rate);
                    let view = match zone {
                        DockHitZone::Accounts | DockHitZone::Overflow => "quota",
                        DockHitZone::Router => "router",
                        DockHitZone::System | DockHitZone::Rate => "usage",
                    };
                    if ctx.panel.visible && ctx.panel.active_view == view {
                        hide_panel(ctx);
                    } else {
                        open_panel(ctx, view, true);
                    }
                }
            });
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_tray_menu(hwnd);
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                UI_CTX.with(|cell| {
                    if let Some(ctx) = cell.borrow_mut().as_mut() {
                        open_panel(ctx, "usage", true);
                    }
                });
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_WATCHDOG => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    sync_placement(ctx);
                    ctx.panel.maybe_reclaim_idle();
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    sync_placement(ctx);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            let mut is_tb_created = false;
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    if msg != 0 && msg == ctx.taskbar_created_msg {
                        is_tb_created = true;
                        ctx.taskbar.embedded = false;
                        sync_placement(ctx);
                    }
                }
            });
            if is_tb_created {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}

fn show_tray_menu(hwnd: HWND) {
    let zh = UI_CTX.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|c| c.state.read().unwrap().settings.locale.starts_with("zh"))
            .unwrap_or(true)
    });
    let cmd = TrayIcon::show_context_menu(hwnd, zh);
    UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow_mut().as_mut() {
            match cmd {
                CMD_USAGE => open_panel(ctx, "usage", true),
                CMD_QUOTA => open_panel(ctx, "quota", true),
                CMD_ROUTER => open_panel(ctx, "router", true),
                CMD_SETTINGS => open_panel(ctx, "settings", true),
                CMD_REFRESH => {
                    let _ = handle_webview_message(&ctx.state, hwnd.0 as isize, &ctx.rt_handle, r#"{"action":"refreshQuota"}"#);
                }
                CMD_QUIT => unsafe { PostQuitMessage(0) },
                _ => {}
            }
        }
    });
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow().as_ref() {
                    ctx.panel.resize_controller();
                }
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Auto-hide unpinned floating panel on outside click!
            if (wparam.0 & 0xFFFF) == 0 {
                UI_CTX.with(|cell| {
                    if let Some(ctx) = cell.borrow_mut().as_mut() {
                        if ctx.panel.visible && !ctx.panel.pinned {
                            hide_panel(ctx);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
