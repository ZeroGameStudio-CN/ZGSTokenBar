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
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, HWND_TOPMOST, PostMessageW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SetForegroundWindow,
    SetWindowPos, ShowWindow, WM_APP,
};
use windows::core::{HSTRING, PCWSTR};
use zgs_core::ipc::UiBounds;
use zgs_core::paths::appdata_local;

pub const WM_WEBVIEW_MESSAGE: u32 = WM_APP + 20;
pub const WM_WEBVIEW_READY: u32 = WM_APP + 21;

const UI_HTML_TEMPLATE: &str = include_str!("ui/index.html");
const UI_CSS: &str = include_str!("ui/style.css");
const UI_JS: &str = include_str!("ui/app.js");

pub fn bundled_html() -> String {
    UI_HTML_TEMPLATE
        .replace("/*__INLINE_CSS__*/", UI_CSS)
        .replace("/*__INLINE_JS__*/", UI_JS)
}

#[derive(Default)]
struct InnerWebView {
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    initializing: bool,
    ready: bool,
    last_payload: Option<String>,
}

/// Shared lazy-initialized WebView2 floating panel with 60-second idle reclamation.
/// Keeps idle RAM at ~10 MB when closed while rendering a crisp SPA when opened!
pub struct WebPanelHost {
    pub hwnd: HWND,
    pub main_hwnd: HWND,
    pub visible: bool,
    pub pinned: bool,
    pub active_view: String,
    hidden_since: Option<Instant>,
    inner: Rc<RefCell<InnerWebView>>,
    pending_messages: Rc<RefCell<Vec<String>>>,
}

impl WebPanelHost {
    pub fn new(panel_hwnd: HWND, main_hwnd: HWND) -> Self {
        Self {
            hwnd: panel_hwnd,
            main_hwnd,
            visible: false,
            pinned: false,
            active_view: "usage".into(),
            hidden_since: None,
            inner: Rc::new(RefCell::new(InnerWebView::default())),
            pending_messages: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn take_messages(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending_messages.borrow_mut())
    }

    pub fn show(&mut self, view: &str, anchor: UiBounds, dpi: u32, payload_json: String, pin: bool) {
        self.active_view = view.to_string();
        if pin {
            self.pinned = true;
        }
        self.visible = true;
        self.hidden_since = None;

        let (logical_w, logical_h) = match view {
            "router" => (720, 560),
            "settings" => (580, 520),
            "quota" => (620, 480),
            _ => (690, 540), // usage
        };
        let scale = (dpi as f32 / 96.0).max(1.0);
        let w = (logical_w as f32 * scale).round() as i32;
        let h = (logical_h as f32 * scale).round() as i32;
        let (x, y) = place_above_anchor(anchor, w, h);

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                if pin { Default::default() } else { SWP_NOACTIVATE },
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            if pin {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        self.resize_controller();
        self.ensure_initialized();
        self.push_payload(payload_json);
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.pinned = false;
        self.hidden_since = Some(Instant::now());
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn resize_controller(&self) {
        let inner = self.inner.borrow();
        if let Some(ctrl) = &inner.controller {
            let mut rc = RECT::default();
            unsafe {
                if GetClientRect(self.hwnd, &mut rc).is_ok() {
                    let _ = ctrl.SetBounds(rc);
                }
            }
        }
    }

    pub fn push_payload(&self, payload_json: String) {
        let mut inner = self.inner.borrow_mut();
        inner.last_payload = Some(payload_json.clone());
        if !inner.ready {
            return;
        }
        if let Some(wv) = &inner.webview {
            let script = HSTRING::from(format!("window.__ZGS_UPDATE__&&window.__ZGS_UPDATE__({payload_json});"));
            unsafe {
                let _ = wv.ExecuteScript(&script, None);
            }
        }
    }

    pub fn on_js_ready(&self) {
        let latest = {
            let mut inner = self.inner.borrow_mut();
            inner.ready = true;
            inner.last_payload.clone()
        };
        if let Some(json) = latest {
            self.push_payload(json);
        }
    }

    /// Reclaim WebView2 renderer child process after 60s of hidden idle time -> RAM returns to ~10 MB!
    pub fn maybe_reclaim_idle(&mut self) {
        if self.visible {
            return;
        }
        let Some(since) = self.hidden_since else { return };
        if since.elapsed().as_secs() < 60 {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        if let Some(ctrl) = inner.controller.take() {
            unsafe {
                let _ = ctrl.Close();
            }
        }
        inner.webview = None;
        inner.initializing = false;
        inner.ready = false;
        self.hidden_since = None;
    }

    fn ensure_initialized(&self) {
        {
            let mut inner = self.inner.borrow_mut();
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
                    inner_rc.borrow_mut().initializing = false;
                    return Ok(());
                }
                let Some(env) = env_opt else {
                    inner_rc.borrow_mut().initializing = false;
                    return Ok(());
                };
                let inner_rc2 = inner_rc.clone();
                let msgs_rc2 = msgs_rc.clone();
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |res2, ctrl_opt: Option<ICoreWebView2Controller>| {
                        if res2.is_err() {
                            inner_rc2.borrow_mut().initializing = false;
                            return Ok(());
                        }
                        let Some(ctrl) = ctrl_opt else {
                            inner_rc2.borrow_mut().initializing = false;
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

                                let mut inner = inner_rc2.borrow_mut();
                                inner.controller = Some(ctrl);
                                inner.webview = Some(wv);
                                inner.initializing = false;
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

fn place_above_anchor(anchor: UiBounds, w: i32, h: i32) -> (i32, i32) {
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
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 }
        }
    };
    let gap = 8;
    let x = (anchor.x + anchor.width / 2 - w / 2).clamp(work.left + 8, (work.right - w - 8).max(work.left + 8));
    let above_y = anchor.y - h - gap;
    let y = if above_y >= work.top + 8 {
        above_y
    } else {
        (work.bottom - h - 8).max(work.top + 8)
    };
    (x, y)
}
