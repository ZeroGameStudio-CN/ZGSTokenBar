use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    COREWEBVIEW2_PROCESS_FAILED_KIND,
    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2_3, ICoreWebView2_19,
    ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Controller4,
    ICoreWebView2Environment, ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, ProcessFailedEventHandler, TrySuspendCompletedHandler,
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
pub const WM_WEBVIEW_RECOVER: u32 = WM_APP + 21;

const UI_HTML_TEMPLATE: &str = include_str!("ui/index.html");
const UI_CSS: &str = include_str!("ui/style.css");
const UI_JS: &str = include_str!("ui/app.js");

pub fn bundled_html() -> String {
    UI_HTML_TEMPLATE
        .replace("/*__INLINE_CSS__*/", UI_CSS)
        .replace("/*__INLINE_JS__*/", UI_JS)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessHeap() -> isize;
    fn HeapCompact(h_heap: isize, dw_flags: u32) -> usize;
    fn SetProcessWorkingSetSize(h_process: isize, min_sz: usize, max_sz: usize) -> i32;
}

/// Compact the process heap and ask Windows to trim unused committed working-set pages cleanly
/// after heavy startup/ledger scans or when WebView2 suspends/reclaims.
pub fn trim_process_memory() {
    unsafe {
        let heap = GetProcessHeap();
        if heap != 0 {
            let _ = HeapCompact(heap, 0);
        }
        let proc = GetCurrentProcess();
        if proc != 0 {
            let _ = SetProcessWorkingSetSize(proc, usize::MAX, usize::MAX);
        }
    }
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

const DWMWA_TRANSITIONS_FORCEDISABLED: u32 = 3;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUND: u32 = 2;

pub fn disable_dwm_transitions(hwnd: HWND) {
    let disable: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd.0 as isize,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disable as *const i32) as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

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
    never_shown: bool,
    suspended: bool,
    suspend_in_flight: bool,
    last_rect: Option<(i32, i32, i32, i32)>,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    lifecycle: Lifecycle,
    generation: u64,
    needs_recover: bool,
    last_recover_at: Option<Instant>,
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
            never_shown: true,
            suspended: false,
            suspend_in_flight: false,
            last_rect: None,
            controller: None,
            webview: None,
            lifecycle: Lifecycle::Cold,
            generation: 1,
            needs_recover: false,
            last_recover_at: None,
            last_full_payload: None,
            user_data_dir,
        }
    }

    fn teardown_controller(&mut self) -> Option<ICoreWebView2Controller> {
        self.generation = self.generation.wrapping_add(1);
        self.lifecycle = Lifecycle::Cold;
        self.suspended = false;
        self.suspend_in_flight = false;
        self.needs_recover = false;
        self.webview = None;
        self.controller.take()
    }
}

pub struct WebViewRecoveryAction {
    pub reset: bool,
    pub reopen: Option<(String, bool)>,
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
        disable_dwm_transitions(panel_hwnd);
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

    pub fn is_light_theme(&self) -> bool {
        self.inner.try_borrow().map(|i| i.light_theme).unwrap_or(false)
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
        self.pending_messages
            .try_borrow_mut()
            .map(|mut m| std::mem::take(&mut *m))
            .unwrap_or_default()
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

    /// Tear down a crashed/unresponsive WebView2 controller outside the COM `ProcessFailed`
    /// callback stack and report whether a currently visible panel should reopen cleanly.
    pub fn handle_process_failed_recovery(&self) -> WebViewRecoveryAction {
        let (stale_ctrl, action) = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return WebViewRecoveryAction {
                    reset: false,
                    reopen: None,
                };
            };
            if !inner.needs_recover {
                return WebViewRecoveryAction {
                    reset: false,
                    reopen: None,
                };
            }
            let ctrl = inner.teardown_controller();
            let can_reopen = inner.visible
                && inner
                    .last_recover_at
                    .is_none_or(|t| t.elapsed().as_secs() >= 2);
            let reopen = if can_reopen {
                inner.last_recover_at = Some(Instant::now());
                Some((inner.active_view.clone(), inner.pinned))
            } else {
                None
            };
            (ctrl, WebViewRecoveryAction { reset: true, reopen })
        };
        if let Some(ctrl) = stale_ctrl {
            unsafe {
                let _ = ctrl.SetIsVisible(false);
                let _ = ctrl.Close();
            }
        }
        action
    }

    #[allow(clippy::too_many_arguments)]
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
        let (x, y, w, h) = compute_panel_rect(view, anchor, dpi);
        let (stale_ctrl, ctrl_opt, wv_opt, was_suspended, ready, was_visible, same_rect) = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            let stale_ctrl = if inner.needs_recover {
                inner.teardown_controller()
            } else {
                None
            };
            let prev_vis = inner.visible;
            let same_r = inner.last_rect == Some((x, y, w, h));
            inner.active_view = view.to_string();
            inner.light_theme = light_theme;
            if pin {
                inner.pinned = true;
            }
            inner.visible = true;
            inner.never_shown = false;
            inner.hidden_since = None;
            inner.last_rect = Some((x, y, w, h));
            let was_susp = inner.suspended || inner.suspend_in_flight;
            inner.suspended = false;
            inner.suspend_in_flight = false;
            inner.last_full_payload = Some(payload_json.clone());
            (
                stale_ctrl,
                inner.controller.clone(),
                inner.webview.clone(),
                was_susp,
                inner.lifecycle == Lifecycle::Ready,
                prev_vis,
                same_r,
            )
        };

        if let Some(ctrl) = stale_ctrl {
            unsafe {
                let _ = ctrl.SetIsVisible(false);
                let _ = ctrl.Close();
            }
        }

        if let Some(wv) = wv_opt.as_ref() {
            if was_suspended {
                resume_webview(wv);
            }
            set_memory_level(wv, false);
        }

        let need_move = !was_visible || !same_rect;
        unsafe {
            if need_move {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    w,
                    h,
                    if activate { Default::default() } else { SWP_NOACTIVATE },
                );
            }
            if !was_visible {
                let _ = ShowWindow(self.hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            }
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        if let Some(ctrl) = ctrl_opt {
            apply_default_bg(&ctrl, light_theme);
            if !was_visible {
                unsafe {
                    let _ = ctrl.SetIsVisible(true);
                }
            }
        }
        if need_move {
            self.resize_controller();
        }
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
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            if inner.last_rect == Some((x, y, w, h)) {
                return;
            }
            inner.last_rect = Some((x, y, w, h));
        }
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
        let (was_visible, ctrl_opt) = self
            .inner
            .try_borrow_mut()
            .map(|mut inner| {
                if !inner.visible {
                    (false, None)
                } else {
                    inner.visible = false;
                    inner.pinned = false;
                    inner.last_rect = None;
                    inner.hidden_since = Some(Instant::now());
                    (true, inner.controller.clone())
                }
            })
            .unwrap_or((false, None));
        let os_visible = crate::taskbar::is_window_actually_visible(self.hwnd);
        if was_visible || os_visible {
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
        let (wv, was_susp) = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            if inner.lifecycle != Lifecycle::Ready {
                return;
            }
            let s = inner.suspended;
            if s {
                inner.suspended = false;
                inner.suspend_in_flight = false;
            }
            (inner.webview.clone(), s)
        };
        if let Some(wv) = wv {
            if was_susp {
                resume_webview(&wv);
            }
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
            if !inner.visible && inner.hidden_since.is_none() {
                // Silent pre-warm completed: start short idle timer to enter LOW + TrySuspend!
                inner.hidden_since = Some(Instant::now());
            }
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

    /// Zero-cold-restart memory management for hidden WebView2 popup:
    /// After 2s (silent pre-warm) or 6s (after close): set `MemoryUsageTargetLevel(LOW)` +
    /// `ICoreWebView2_3::TrySuspend()` (freezes renderer CPU to 0%, trims working set, and
    /// resumes in <25ms on click without ever hitting a 500ms Chromium cold boot again!).
    pub fn maybe_suspend_or_reclaim_idle(&self) {
        let suspend_target = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            if inner.visible {
                None
            } else if let Some(since) = inner.hidden_since {
                let elapsed = since.elapsed().as_secs();
                let suspend_after = if inner.never_shown { 2 } else { 6 };
                if elapsed >= suspend_after
                    && inner.lifecycle == Lifecycle::Ready
                    && !inner.suspended
                    && !inner.suspend_in_flight
                {
                    if let Some(wv) = inner.webview.clone() {
                        inner.suspend_in_flight = true;
                        Some((wv, inner.generation))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((wv, generation)) = suspend_target {
            set_memory_level(&wv, true);
            if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                let inner_rc = self.inner.clone();
                let wv_cb = wv.clone();
                let handler = TrySuspendCompletedHandler::create(Box::new(move |res, ok| {
                    let mut need_resume = false;
                    let mut should_trim = false;
                    if let Ok(mut i) = inner_rc.try_borrow_mut()
                        && i.generation == generation
                    {
                        i.suspend_in_flight = false;
                        if i.visible {
                            need_resume = res.is_ok() && ok;
                        } else {
                            if res.is_ok() && ok {
                                i.suspended = true;
                            }
                            should_trim = true;
                        }
                    }
                    if need_resume {
                        resume_webview(&wv_cb);
                    }
                    if should_trim {
                        trim_process_memory();
                    }
                    Ok(())
                }));
                let call_ok = unsafe { wv3.TrySuspend(&handler).is_ok() };
                if !call_ok {
                    if let Ok(mut i) = self.inner.try_borrow_mut()
                        && i.generation == generation
                    {
                        i.suspend_in_flight = false;
                    }
                    trim_process_memory();
                }
            } else {
                if let Ok(mut i) = self.inner.try_borrow_mut()
                    && i.generation == generation
                {
                    i.suspend_in_flight = false;
                }
                trim_process_memory();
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
                let Some(env) = env_opt.filter(|_| res.is_ok()) else {
                    if let Ok(mut i) = inner_rc.try_borrow_mut()
                        && i.generation == generation
                    {
                        i.lifecycle = Lifecycle::Cold;
                    }
                    return Ok(());
                };
                let inner_rc2 = inner_rc.clone();
                let msgs_rc2 = msgs_rc.clone();
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |res2, ctrl_opt: Option<ICoreWebView2Controller>| {
                        let Some(ctrl) = ctrl_opt.filter(|_| res2.is_ok()) else {
                            if let Ok(mut i) = inner_rc2.try_borrow_mut()
                                && i.generation == generation
                            {
                                i.lifecycle = Lifecycle::Cold;
                            }
                            return Ok(());
                        };
                        let (stale, visible, light) = match inner_rc2.try_borrow() {
                            Ok(i) => (i.generation != generation, i.visible, i.light_theme),
                            Err(_) => (true, false, false),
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
                            if let Ok(ctrl4) = ctrl.cast::<ICoreWebView2Controller4>() {
                                let _ = ctrl4.SetAllowExternalDrop(false);
                            }
                            let _ = ctrl.SetIsVisible(visible);
                            if let Ok(wv) = ctrl.CoreWebView2() {
                                if let Ok(settings) = wv.Settings() {
                                    let _ = settings.SetAreDefaultContextMenusEnabled(false);
                                    let _ = settings.SetIsZoomControlEnabled(false);
                                    let _ = settings.SetIsStatusBarEnabled(false);
                                    let _ = settings.SetAreDevToolsEnabled(false);
                                    let _ = settings.SetAreHostObjectsAllowed(false);
                                }
                                let mut nav_token = 0i64;
                                let nav_handler = NavigationStartingEventHandler::create(Box::new(
                                    move |_sender, args| {
                                        if let Some(a) = args {
                                            let mut uri_raw = windows::core::PWSTR::null();
                                            let allow = a
                                                .Uri(&mut uri_raw)
                                                .ok()
                                                .map(|()| take_pwstr(uri_raw))
                                                .is_some_and(|u| u.eq_ignore_ascii_case("about:blank"));
                                            if !allow {
                                                let _ = a.SetCancel(true);
                                            }
                                        }
                                        Ok(())
                                    },
                                ));
                                let _ = wv.add_NavigationStarting(&nav_handler, &mut nav_token);

                                let mut nw_token = 0i64;
                                let nw_handler = NewWindowRequestedEventHandler::create(Box::new(
                                    move |_sender, args| {
                                        if let Some(a) = args {
                                            let _ = a.SetHandled(true);
                                        }
                                        Ok(())
                                    },
                                ));
                                let _ = wv.add_NewWindowRequested(&nw_handler, &mut nw_token);

                                let msgs_rc3 = msgs_rc2.clone();
                                let mut token = 0i64;
                                let msg_handler = WebMessageReceivedEventHandler::create(Box::new(
                                    move |_sender, args| {
                                        if let Some(a) = args {
                                            let mut src_raw = windows::core::PWSTR::null();
                                            let trusted = a
                                                .Source(&mut src_raw)
                                                .ok()
                                                .map(|()| take_pwstr(src_raw))
                                                .is_some_and(|u| u.eq_ignore_ascii_case("about:blank"));
                                            if !trusted {
                                                return Ok(());
                                            }
                                            let mut raw = windows::core::PWSTR::null();
                                            if a.WebMessageAsJson(&mut raw).is_ok() {
                                                let s = take_pwstr(raw);
                                                if let Ok(mut msgs) = msgs_rc3.try_borrow_mut() {
                                                    msgs.push(s);
                                                    let _ = PostMessageW(
                                                        Some(main_hwnd),
                                                        WM_WEBVIEW_MESSAGE,
                                                        WPARAM(0),
                                                        LPARAM(0),
                                                    );
                                                }
                                            }
                                        }
                                        Ok(())
                                    },
                                ));
                                let inner_pf = inner_rc2.clone();
                                let mut pf_token = 0i64;
                                let pf_handler = ProcessFailedEventHandler::create(Box::new(
                                    move |_sender, args| {
                                        let fatal = match args {
                                            Some(a) => {
                                                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(0);
                                                a.ProcessFailedKind(&mut kind).is_err()
                                                    || matches!(
                                                        kind,
                                                        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                                                            | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                                                            | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
                                                            | COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED
                                                    )
                                            }
                                            None => true,
                                        };
                                        if fatal
                                            && let Ok(mut inner) = inner_pf.try_borrow_mut()
                                            && inner.generation == generation
                                            && !inner.needs_recover
                                        {
                                            inner.needs_recover = true;
                                            let _ = PostMessageW(
                                                Some(main_hwnd),
                                                WM_WEBVIEW_RECOVER,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                        }
                                        Ok(())
                                    },
                                ));
                                let _ = wv.add_ProcessFailed(&pf_handler, &mut pf_token);

                                let _ = wv.add_WebMessageReceived(&msg_handler, &mut token);
                                let html = HSTRING::from(bundled_html());
                                let nav_ok = wv.NavigateToString(&html).is_ok();

                                let mut close_ctrl = !nav_ok;
                                if let Ok(mut inner) = inner_rc2.try_borrow_mut() {
                                    if inner.generation == generation && nav_ok {
                                        inner.controller = Some(ctrl.clone());
                                        inner.webview = Some(wv);
                                        inner.lifecycle = Lifecycle::Navigating;
                                    } else {
                                        if inner.generation == generation {
                                            inner.lifecycle = Lifecycle::Cold;
                                        }
                                        close_ctrl = true;
                                    }
                                } else {
                                    close_ctrl = true;
                                }
                                if close_ctrl {
                                    let _ = ctrl.Close();
                                }
                            } else {
                                let _ = ctrl.Close();
                                if let Ok(mut i) = inner_rc2.try_borrow_mut()
                                    && i.generation == generation
                                {
                                    i.lifecycle = Lifecycle::Cold;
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
                        && let Ok(mut i) = inner_rc.try_borrow_mut()
                        && i.generation == generation
                    {
                        i.lifecycle = Lifecycle::Cold;
                    }
                }
                Ok(())
            },
        ));

        let env_opts = CoreWebView2EnvironmentOptions::default();
        unsafe {
            env_opts.set_additional_browser_arguments(
                "--disable-background-networking --disable-component-update --disable-extensions --disable-sync --disable-default-apps --disable-domain-reliability --disable-gpu-shader-disk-cache --no-first-run --js-flags=--max-old-space-size=48"
                    .to_string(),
            );
        }
        let env_opts_iface: ICoreWebView2EnvironmentOptions = env_opts.into();

        unsafe {
            if CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(user_data_w.as_ptr()),
                &env_opts_iface,
                &env_handler,
            )
            .is_err()
                && let Ok(mut i) = self.inner.try_borrow_mut()
                && i.generation == generation
            {
                i.lifecycle = Lifecycle::Cold;
            }
        }
    }
}

fn set_memory_level(wv: &ICoreWebView2, low: bool) {
    if let Ok(wv19) = wv.cast::<ICoreWebView2_19>() {
        let lvl = if low {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        unsafe {
            let _ = wv19.SetMemoryUsageTargetLevel(lvl);
        }
    }
}

fn resume_webview(wv: &ICoreWebView2) {
    if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
        unsafe {
            let _ = wv3.Resume();
        }
    }
}

impl Drop for WebPanelHost {
    fn drop(&mut self) {
        let ctrl = self
            .inner
            .try_borrow_mut()
            .ok()
            .and_then(|mut inner| inner.teardown_controller());
        if let Some(ctrl) = ctrl {
            unsafe {
                let _ = ctrl.SetIsVisible(false);
                let _ = ctrl.Close();
            }
        }
    }
}

fn apply_default_bg(ctrl: &ICoreWebView2Controller, light: bool) {
    if let Ok(ctrl2) = ctrl.cast::<ICoreWebView2Controller2>() {
        let color = if light {
            COREWEBVIEW2_COLOR {
                A: 255,
                R: 0xF6,
                G: 0xF7,
                B: 0xFA,
            }
        } else {
            COREWEBVIEW2_COLOR {
                A: 255,
                R: 0x0B,
                G: 0x0D,
                B: 0x12,
            }
        };
        unsafe {
            let _ = ctrl2.SetDefaultBackgroundColor(color);
        }
    }
}

pub const PANEL_LOGICAL_WIDTH: i32 = crate::dock::PreviewRenderer::UNIFIED_LOGICAL_WIDTH;
pub const PANEL_LOGICAL_HEIGHT: i32 = crate::dock::PreviewRenderer::UNIFIED_LOGICAL_HEIGHT;

pub fn compute_panel_rect(_view: &str, anchor: UiBounds, dpi: u32) -> (i32, i32, i32, i32) {
    let scale = (dpi as f32 / 96.0).max(1.0);
    let desired_w = (PANEL_LOGICAL_WIDTH as f32 * scale).round() as i32;
    let desired_h = (PANEL_LOGICAL_HEIGHT as f32 * scale).round() as i32;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_rect_is_uniform_across_all_views() {
        let anchor = UiBounds {
            x: 100,
            y: 1000,
            width: 320,
            height: 40,
        };
        let usage = compute_panel_rect("usage", anchor, 96);
        assert_eq!(compute_panel_rect("quota", anchor, 96), usage);
        assert_eq!(compute_panel_rect("router", anchor, 96), usage);
        assert_eq!(compute_panel_rect("settings", anchor, 96), usage);
        assert_eq!(usage.2, PANEL_LOGICAL_WIDTH);
        assert_eq!(usage.3, PANEL_LOGICAL_HEIGHT);
    }
}
