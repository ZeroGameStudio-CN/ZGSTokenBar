use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Environment,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    WebMessageReceivedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, HWND_TOPMOST, PostMessageW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SetForegroundWindow, SetWindowPos, ShowWindow, WM_APP,
};
use windows::core::{HSTRING, PCWSTR};
use zgs_core::ipc::UiBounds;
use zgs_core::paths::appdata_local;

pub const WM_WEBVIEW_MESSAGE: u32 = WM_APP + 20;

const UI_HTML_TEMPLATE: &str = include_str!("ui/index.html");
const UI_CSS: &str = include_str!("ui/style.css");
const UI_JS: &str = include_str!("ui/app.js");

pub fn bundled_html() -> String {
    UI_HTML_TEMPLATE
        .replace("/*__INLINE_CSS__*/", UI_CSS)
        .replace("/*__INLINE_JS__*/", UI_JS)
}

struct InnerWebView {
    visible: bool,
    pinned: bool,
    active_view: String,
    hidden_since: Option<Instant>,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    initializing: bool,
    ready: bool,
    last_payload: Option<String>,
}

impl Default for InnerWebView {
    fn default() -> Self {
        Self {
            visible: false,
            pinned: false,
            active_view: "usage".into(),
            hidden_since: None,
            controller: None,
            webview: None,
            initializing: false,
            ready: false,
            last_payload: None,
        }
    }
}

/// Shared lazy-initialized WebView2 floating panel with 60-second idle reclamation.
/// Every method drops its `RefCell` borrow BEFORE calling Win32 APIs (`SetWindowPos`,
/// `ShowWindow`, `SetForegroundWindow`, `CreateCoreWebView2EnvironmentWithOptions`)
/// so synchronous Win32 `WndProc` re-entrancy (`WM_SIZE`, `WM_ACTIVATE`) can NEVER panic.
pub struct WebPanelHost {
    pub hwnd: HWND,
    pub main_hwnd: HWND,
    inner: Rc<RefCell<InnerWebView>>,
    pending_messages: Rc<RefCell<Vec<String>>>,
}

impl WebPanelHost {
    pub fn new(panel_hwnd: HWND, main_hwnd: HWND) -> Self {
        Self {
            hwnd: panel_hwnd,
            main_hwnd,
            inner: Rc::new(RefCell::new(InnerWebView::default())),
            pending_messages: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.inner.try_borrow().map(|i| i.visible).unwrap_or(false)
    }

    pub fn is_pinned(&self) -> bool {
        self.inner.try_borrow().map(|i| i.pinned).unwrap_or(false)
    }

    pub fn set_pinned(&self, pinned: bool) {
        if let Ok(mut i) = self.inner.try_borrow_mut() {
            i.pinned = pinned;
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
    ) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.active_view = view.to_string();
            if pin {
                inner.pinned = true;
            }
            inner.visible = true;
            inner.hidden_since = None;
            inner.last_payload = Some(payload_json.clone());
        } // <-- borrow dropped BEFORE Win32 calls!

        let (logical_w, logical_h) = match view {
            "router" => (780, 560),
            "settings" => (640, 560),
            "quota" => (680, 520),
            _ => (780, 580),
        };
        let scale = (dpi as f32 / 96.0).max(1.0);
        let desired_w = (logical_w as f32 * scale).round() as i32;
        let desired_h = (logical_h as f32 * scale).round() as i32;
        let (x, y, w, h) = place_above_anchor(anchor, desired_w, desired_h);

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
        self.resize_controller();
        self.ensure_initialized();
        self.push_payload(payload_json);
    }

    pub fn hide(&self) {
        let was_visible = {
            let mut inner = self.inner.borrow_mut();
            if !inner.visible {
                false
            } else {
                inner.visible = false;
                inner.pinned = false;
                inner.hidden_since = Some(Instant::now());
                true
            }
        }; // <-- borrow dropped BEFORE ShowWindow!
        if was_visible {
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

    pub fn push_payload(&self, payload_json: String) {
        let wv = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            inner.last_payload = Some(payload_json.clone());
            if !inner.ready {
                return;
            }
            inner.webview.clone()
        }; // <-- borrow dropped BEFORE ExecuteScript!
        if let Some(wv) = wv {
            let script = HSTRING::from(format!(
                "window.__ZGS_UPDATE__&&window.__ZGS_UPDATE__({payload_json});"
            ));
            unsafe {
                let _ = wv.ExecuteScript(&script, None);
            }
        }
    }

    pub fn on_js_ready(&self) {
        let latest = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            inner.ready = true;
            inner.last_payload.clone()
        };
        if let Some(json) = latest {
            self.push_payload(json);
        }
    }

    /// Reclaim WebView2 renderer child process after 60s of hidden idle time -> minimal RAM!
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
            if since.elapsed().as_secs() < 60 {
                return;
            }
            inner.webview = None;
            inner.initializing = false;
            inner.ready = false;
            inner.hidden_since = None;
            inner.controller.take()
        };
        if let Some(ctrl) = ctrl {
            unsafe {
                let _ = ctrl.Close();
            }
        }
    }

    fn ensure_initialized(&self) {
        {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            if inner.webview.is_some() || inner.initializing {
                return;
            }
            inner.initializing = true;
        }

        let user_data = appdata_local().join("ZGSTokenBar").join("webview2");
        let _ = std::fs::create_dir_all(&user_data);
        let user_data_w = HSTRING::from(user_data.to_string_lossy().as_ref());
        let panel_hwnd = self.hwnd;
        let main_hwnd = self.main_hwnd;
        let inner_rc = self.inner.clone();
        let msgs_rc = self.pending_messages.clone();

        let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |res, env_opt: Option<ICoreWebView2Environment>| {
                if res.is_err() {
                    if let Ok(mut i) = inner_rc.try_borrow_mut() {
                        i.initializing = false;
                    }
                    return Ok(());
                }
                let Some(env) = env_opt else {
                    if let Ok(mut i) = inner_rc.try_borrow_mut() {
                        i.initializing = false;
                    }
                    return Ok(());
                };
                let inner_rc2 = inner_rc.clone();
                let msgs_rc2 = msgs_rc.clone();
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |res2, ctrl_opt: Option<ICoreWebView2Controller>| {
                        if res2.is_err() {
                            if let Ok(mut i) = inner_rc2.try_borrow_mut() {
                                i.initializing = false;
                            }
                            return Ok(());
                        }
                        let Some(ctrl) = ctrl_opt else {
                            if let Ok(mut i) = inner_rc2.try_borrow_mut() {
                                i.initializing = false;
                            }
                            return Ok(());
                        };
                        unsafe {
                            let mut rc = RECT::default();
                            if GetClientRect(panel_hwnd, &mut rc).is_ok() {
                                let _ = ctrl.SetBounds(rc);
                            }
                            let _ = ctrl.SetIsVisible(true);
                            if let Ok(wv) = ctrl.CoreWebView2() {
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
                                let _ = wv.NavigateToString(&html);

                                if let Ok(mut inner) = inner_rc2.try_borrow_mut() {
                                    inner.controller = Some(ctrl);
                                    inner.webview = Some(wv);
                                    inner.initializing = false;
                                }
                            }
                        }
                        Ok(())
                    },
                ));
                unsafe {
                    let _ = env.CreateCoreWebView2Controller(panel_hwnd, &ctrl_handler);
                }
                Ok(())
            },
        ));

        unsafe {
            let _ = CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(user_data_w.as_ptr()),
                None,
                &env_handler,
            );
        }
    }
}

fn place_above_anchor(anchor: UiBounds, desired_w: i32, desired_h: i32) -> (i32, i32, i32, i32) {
    let pt = windows::Win32::Foundation::POINT {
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
    let w = desired_w.min(work_w - 24);
    let h = desired_h.min(work_h - 24);
    let gap = 8;
    let x = (anchor.x + anchor.width / 2 - w / 2)
        .clamp(work.left + 8, (work.right - w - 8).max(work.left + 8));
    let above_y = anchor.y - h - gap;
    let y = if above_y >= work.top + 8 {
        above_y
    } else {
        (work.bottom - h - 8).max(work.top + 8)
    };
    (x, y, w, h)
}
