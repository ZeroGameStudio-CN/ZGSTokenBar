use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2,
    ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Environment,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    WebMessageReceivedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, HWND_TOPMOST, PostMessageW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SetForegroundWindow, SetWindowPos, ShowWindow, WM_APP,
};
use windows::core::{HSTRING, Interface, PCWSTR};
use zgs_core::ipc::UiBounds;
use zgs_core::paths::{AppPaths, appdata_local};

pub const WM_WEBVIEW_MESSAGE: u32 = WM_APP + 20;

const UI_HTML_TEMPLATE: &str = include_str!("ui/index.html");
const UI_CSS: &str = include_str!("ui/style.css");
const UI_JS: &str = include_str!("ui/app.js");

pub fn bundled_html() -> String {
    UI_HTML_TEMPLATE
        .replace("/*__INLINE_CSS__*/", UI_CSS)
        .replace("/*__INLINE_JS__*/", UI_JS)
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        dw_attribute: u32,
        pv_attribute: *const std::ffi::c_void,
        cb_attribute: u32,
    ) -> i32;
}

const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUND: u32 = 2;

pub fn apply_rounded_corners(hwnd: HWND) {
    let pref: u32 = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd.0 as isize,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const u32) as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    Cold,
    Creating,
    Navigating,
    Ready,
}

struct InnerWebView {
    visible: bool,
    pinned: bool,
    light_theme: bool,
    active_view: String,
    hidden_since: Option<Instant>,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    lifecycle: Lifecycle,
    generation: u64,
    last_full_payload: Option<String>,
    user_data_dir: PathBuf,
}

impl InnerWebView {
    fn new(user_data_dir: PathBuf) -> Self {
        Self {
            visible: false,
            pinned: false,
            light_theme: false,
            active_view: "usage".into(),
            hidden_since: None,
            controller: None,
            webview: None,
            lifecycle: Lifecycle::Cold,
            generation: 1,
            last_full_payload: None,
            user_data_dir,
        }
    }
}

/// Shared lazy-initialized WebView2 floating panel with explicit lifecycle, generation guards,
/// zero-flash themed default background, PostWebMessageAsJson transport, and 90s idle reclamation.
pub struct WebPanelHost {
    pub hwnd: HWND,
    pub main_hwnd: HWND,
    inner: Rc<RefCell<InnerWebView>>,
    pending_messages: Rc<RefCell<Vec<String>>>,
}

impl WebPanelHost {
    pub fn new(panel_hwnd: HWND, main_hwnd: HWND, paths: &AppPaths) -> Self {
        apply_rounded_corners(panel_hwnd);
        let user_data = if paths.isolated_data_root {
            paths.data_dir.join("webview2")
        } else {
            appdata_local().join("ZGSTokenBar").join("webview2")
        };
        Self {
            hwnd: panel_hwnd,
            main_hwnd,
            inner: Rc::new(RefCell::new(InnerWebView::new(user_data))),
            pending_messages: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.inner.try_borrow().map(|i| i.visible).unwrap_or(false)
    }

    pub fn is_pinned(&self) -> bool {
        self.inner.try_borrow().map(|i| i.pinned).unwrap_or(false)
    }

    /// Silently pre-warm WebView2 in the background while keeping the popup window hidden,
    /// so the very first click/hover on Router or tok/s opens in <15ms with zero Chromium cold-start stall!
    pub fn prewarm(&self, light_theme: bool) {
        if let Ok(mut i) = self.inner.try_borrow_mut() {
            if i.lifecycle != Lifecycle::Cold {
                return;
            }
            i.light_theme = light_theme;
        }
        self.ensure_initialized();
    }

    pub fn is_ready(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|i| i.lifecycle == Lifecycle::Ready)
            .unwrap_or(false)
    }

    pub fn set_pinned(&self, pinned: bool) {
        if let Ok(mut i) = self.inner.try_borrow_mut() {
            i.pinned = pinned;
        }
    }

    pub fn set_light_theme(&self, light: bool) {
        let ctrl = {
            let Ok(mut i) = self.inner.try_borrow_mut() else { return };
            if i.light_theme == light {
                return;
            }
            i.light_theme = light;
            i.controller.clone()
        };
        if let Some(c) = ctrl {
            apply_default_bg(&c, light);
        }
    }

    pub fn active_view(&self) -> String {
        self.inner
            .try_borrow()
            .map(|i| i.active_view.clone())
            .unwrap_or_else(|_| "usage".into())
    }

    pub fn take_messages(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending_messages.borrow_mut())
    }

    pub fn screen_bounds(&self) -> Option<UiBounds> {
        if !self.is_visible() {
            return None;
        }
        let mut r = RECT::default();
        unsafe {
            if GetWindowRect(self.hwnd, &mut r).is_ok() {
                return Some(UiBounds {
                    x: r.left,
                    y: r.top,
                    width: r.right - r.left,
                    height: r.bottom - r.top,
                });
            }
        }
        None
    }

    pub fn show(
        &self,
        view: &str,
        anchor: UiBounds,
        dpi: u32,
        payload_json: String,
        pin: bool,
        activate: bool,
        light_theme: bool,
    ) {
        let (ctrl_opt, ready) = {
            let mut inner = self.inner.borrow_mut();
            inner.active_view = view.to_string();
            inner.light_theme = light_theme;
            if pin {
                inner.pinned = true;
            }
            inner.visible = true;
            inner.hidden_since = None;
            inner.last_full_payload = Some(payload_json.clone());
            (inner.controller.clone(), inner.lifecycle == Lifecycle::Ready)
        };

        let (x, y, w, h) = compute_panel_rect(view, anchor, dpi);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                if activate { Default::default() } else { SWP_NOACTIVATE },
            );
            let _ = ShowWindow(self.hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        if let Some(ctrl) = ctrl_opt {
            apply_default_bg(&ctrl, light_theme);
            unsafe {
                let _ = ctrl.SetIsVisible(true);
            }
        }
        self.resize_controller();
        self.ensure_initialized();
        if ready {
            self.post_json(payload_json);
        }
    }

    pub fn reposition(&self, anchor: UiBounds, dpi: u32) {
        if !self.is_visible() {
            return;
        }
        let view = self.active_view();
        let (x, y, w, h) = compute_panel_rect(&view, anchor, dpi);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        self.resize_controller();
    }

    pub fn hide(&self) {
        let (was_visible, ctrl_opt) = {
            let mut inner = self.inner.borrow_mut();
            if !inner.visible {
                (false, None)
            } else {
                inner.visible = false;
                inner.pinned = false;
                inner.hidden_since = Some(Instant::now());
                (true, inner.controller.clone())
            }
        };
        if was_visible {
            if let Some(ctrl) = ctrl_opt {
                unsafe {
                    let _ = ctrl.SetIsVisible(false);
                }
            }
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn resize_controller(&self) {
        let ctrl = self
            .inner
            .try_borrow()
            .ok()
            .and_then(|i| i.controller.clone());
        if let Some(ctrl) = ctrl {
            let mut rc = RECT::default();
            unsafe {
                if GetClientRect(self.hwnd, &mut rc).is_ok() {
                    let _ = ctrl.SetBounds(rc);
                }
            }
        }
    }

    /// Push JSON message via WebView2 native `PostWebMessageAsJson` (zero script concatenation!).
    pub fn post_json(&self, payload_json: String) {
        let wv = {
            let Ok(inner) = self.inner.try_borrow() else {
                return;
            };
            if inner.lifecycle != Lifecycle::Ready {
                return;
            }
            inner.webview.clone()
        };
        if let Some(wv) = wv {
            let msg = HSTRING::from(payload_json);
            unsafe {
                let _ = wv.PostWebMessageAsJson(&msg);
            }
        }
    }

    pub fn on_js_ready(&self) -> Option<String> {
        let (latest, vis, ctrl) = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return None;
            };
            inner.lifecycle = Lifecycle::Ready;
            (
                inner.last_full_payload.clone(),
                inner.visible,
                inner.controller.clone(),
            )
        };
        if let Some(c) = ctrl {
            unsafe {
                let _ = c.SetIsVisible(vis);
            }
        }
        latest
    }

    /// Reclaim WebView2 renderer child process after 15 minutes of hidden idle time
    /// (avoiding repeated 90s cold-start freezes when hovering/clicking Router!).
    pub fn maybe_reclaim_idle(&self) {
        let ctrl = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            if inner.visible {
                return;
            }
            let Some(since) = inner.hidden_since else {
                return;
            };
            if since.elapsed().as_secs() < 900 {
                return;
            }
            inner.generation = inner.generation.wrapping_add(1);
            inner.webview = None;
            inner.lifecycle = Lifecycle::Cold;
            inner.hidden_since = None;
            inner.controller.take()
        };
        if let Some(ctrl) = ctrl {
            unsafe {
                let _ = ctrl.SetIsVisible(false);
                let _ = ctrl.Close();
            }
        }
    }

    fn ensure_initialized(&self) {
        let (user_data, generation) = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            if inner.lifecycle != Lifecycle::Cold {
                return;
            }
            inner.lifecycle = Lifecycle::Creating;
            (inner.user_data_dir.clone(), inner.generation)
        };

        let _ = std::fs::create_dir_all(&user_data);
        let user_data_w = HSTRING::from(user_data.to_string_lossy().as_ref());
        let panel_hwnd = self.hwnd;
        let main_hwnd = self.main_hwnd;
        let inner_rc = self.inner.clone();
        let msgs_rc = self.pending_messages.clone();

        let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |res, env_opt: Option<ICoreWebView2Environment>| {
                if res.is_err() || env_opt.is_none() {
                    if let Ok(mut i) = inner_rc.try_borrow_mut() {
                        if i.generation == generation {
                            i.lifecycle = Lifecycle::Cold;
                        }
                    }
                    return Ok(());
                }
                let env = env_opt.unwrap();
                let inner_rc2 = inner_rc.clone();
                let msgs_rc2 = msgs_rc.clone();
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |res2, ctrl_opt: Option<ICoreWebView2Controller>| {
                        if res2.is_err() || ctrl_opt.is_none() {
                            if let Ok(mut i) = inner_rc2.try_borrow_mut() {
                                if i.generation == generation {
                                    i.lifecycle = Lifecycle::Cold;
                                }
                            }
                            return Ok(());
                        }
                        let ctrl = ctrl_opt.unwrap();
                        let (stale, visible, light) = {
                            let Ok(i) = inner_rc2.try_borrow() else {
                                return Ok(());
                            };
                            (i.generation != generation, i.visible, i.light_theme)
                        };
                        if stale {
                            unsafe {
                                let _ = ctrl.Close();
                            }
                            return Ok(());
                        }
                        apply_default_bg(&ctrl, light);
                        unsafe {
                            let mut rc = RECT::default();
                            if GetClientRect(panel_hwnd, &mut rc).is_ok() {
                                let _ = ctrl.SetBounds(rc);
                            }
                            let _ = ctrl.SetIsVisible(visible);
                            if let Ok(wv) = ctrl.CoreWebView2() {
                                if let Ok(settings) = wv.Settings() {
                                    let _ = settings.SetAreDefaultContextMenusEnabled(false);
                                    let _ = settings.SetIsZoomControlEnabled(false);
                                    let _ = settings.SetIsStatusBarEnabled(false);
                                    let _ = settings.SetAreDevToolsEnabled(false);
                                }
                                let msgs_rc3 = msgs_rc2.clone();
                                let mut token = 0i64;
                                let msg_handler = WebMessageReceivedEventHandler::create(Box::new(
                                    move |_sender, args| {
                                        if let Some(a) = args {
                                            let mut raw = windows::core::PWSTR::null();
                                            if a.WebMessageAsJson(&mut raw).is_ok() {
                                                let s = take_pwstr(raw);
                                                msgs_rc3.borrow_mut().push(s);
                                                let _ = PostMessageW(
                                                    Some(main_hwnd),
                                                    WM_WEBVIEW_MESSAGE,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                        }
                                        Ok(())
                                    },
                                ));
                                let _ = wv.add_WebMessageReceived(&msg_handler, &mut token);
                                let html = HSTRING::from(bundled_html());
                                let nav_ok = wv.NavigateToString(&html).is_ok();

                                if let Ok(mut inner) = inner_rc2.try_borrow_mut() {
                                    if inner.generation == generation {
                                        if nav_ok {
                                            inner.controller = Some(ctrl);
                                            inner.webview = Some(wv);
                                            inner.lifecycle = Lifecycle::Navigating;
                                        } else {
                                            inner.lifecycle = Lifecycle::Cold;
                                        }
                                    } else {
                                        let _ = ctrl.Close();
                                    }
                                }
                            } else {
                                let _ = ctrl.Close();
                                if let Ok(mut i) = inner_rc2.try_borrow_mut() {
                                    if i.generation == generation {
                                        i.lifecycle = Lifecycle::Cold;
                                    }
                                }
                            }
                        }
                        Ok(())
                    },
                ));
                unsafe {
                    if env
                        .CreateCoreWebView2Controller(panel_hwnd, &ctrl_handler)
                        .is_err()
                    {
                        if let Ok(mut i) = inner_rc.try_borrow_mut() {
                            if i.generation == generation {
                                i.lifecycle = Lifecycle::Cold;
                            }
                        }
                    }
                }
                Ok(())
            },
        ));

        unsafe {
            if CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(user_data_w.as_ptr()),
                None,
                &env_handler,
            )
            .is_err()
            {
                if let Ok(mut i) = self.inner.try_borrow_mut() {
                    if i.generation == generation {
                        i.lifecycle = Lifecycle::Cold;
                    }
                }
            }
        }
    }
}

fn apply_default_bg(ctrl: &ICoreWebView2Controller, light: bool) {
    if let Ok(ctrl2) = ctrl.cast::<ICoreWebView2Controller2>() {
        let color = if light {
            COREWEBVIEW2_COLOR {
                A: 255,
                R: 0xF5,
                G: 0xF6,
                B: 0xF8,
            }
        } else {
            COREWEBVIEW2_COLOR {
                A: 255,
                R: 0x0B,
                G: 0x0C,
                B: 0x0F,
            }
        };
        unsafe {
            let _ = ctrl2.SetDefaultBackgroundColor(color);
        }
    }
}

pub fn compute_panel_rect(view: &str, anchor: UiBounds, dpi: u32) -> (i32, i32, i32, i32) {
    let (logical_w, logical_h) = match view {
        "router" => (800, 560),
        "settings" => (660, 560),
        "quota" => (700, 540),
        _ => (800, 580),
    };
    let scale = (dpi as f32 / 96.0).max(1.0);
    let desired_w = (logical_w as f32 * scale).round() as i32;
    let desired_h = (logical_h as f32 * scale).round() as i32;
    place_popup_near_anchor(anchor, desired_w, desired_h, (8.0 * scale).round() as i32)
}

pub fn place_popup_near_anchor(
    anchor: UiBounds,
    desired_w: i32,
    desired_h: i32,
    gap: i32,
) -> (i32, i32, i32, i32) {
    let pt = POINT {
        x: anchor.x + anchor.width / 2,
        y: anchor.y + anchor.height / 2,
    };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        }
    };
    let work_w = (work.right - work.left).max(400);
    let work_h = (work.bottom - work.top).max(320);
    let margin = 10;
    let w = desired_w.min(work_w - margin * 2);
    let h = desired_h.min(work_h - margin * 2);
    let x = (anchor.x + anchor.width / 2 - w / 2)
        .clamp(work.left + margin, (work.right - w - margin).max(work.left + margin));
    let above_y = anchor.y - h - gap;
    let below_y = anchor.y + anchor.height + gap;
    let y = if above_y >= work.top + margin {
        above_y
    } else if below_y + h <= work.bottom - margin {
        below_y
    } else {
        (work.bottom - h - margin).max(work.top + margin)
    };
    (x, y, w, h)
}
