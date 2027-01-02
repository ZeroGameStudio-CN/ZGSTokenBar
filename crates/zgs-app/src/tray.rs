use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow, GetCursorPos,
    IMAGE_ICON, LoadImageW, LR_DEFAULTSIZE, LR_SHARED, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    TrackPopupMenu, WM_APP, WM_NULL, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCSTR, PCWSTR, w};

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 10;
pub const NIN_BALLOONUSERCLICK: u32 = 0x0405;

pub const CMD_USAGE: u32 = 1001;
pub const CMD_QUOTA: u32 = 1002;
pub const CMD_STRATEGY: u32 = 1003;
pub const CMD_ROUTER: u32 = 1004;
pub const CMD_REFRESH: u32 = 1005;
pub const CMD_TOGGLE_COLLAPSE: u32 = 1006;
pub const CMD_TOGGLE_DOCK: u32 = 1007;
pub const CMD_SETTINGS: u32 = 1008;
pub const CMD_QUIT: u32 = 1009;
pub const CMD_MOVE_BLOCK_LEFT: u32 = 1010;
pub const CMD_MOVE_BLOCK_RIGHT: u32 = 1011;
pub const CMD_TOGGLE_OVERFLOW: u32 = 1012;
pub const CMD_RING_SMART: u32 = 1013;
pub const CMD_RING_5H: u32 = 1014;
pub const CMD_RING_7D: u32 = 1015;
pub const CMD_RING_CLEAR_OVERRIDES: u32 = 1016;
pub const CMD_OPEN_UPDATE: u32 = 1017;

/// Enable Win11 native dark context menus (`uxtheme.dll` ordinal 135 `SetPreferredAppMode(AllowDark)`).
pub fn enable_dark_popup_menus() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        if let Ok(hmod) = LoadLibraryW(w!("uxtheme.dll")) {
            if let Some(p) = GetProcAddress(hmod, PCSTR(135usize as *const u8)) {
                let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(p);
                let _ = set_mode(1); // AllowDark
            }
            if let Some(p) = GetProcAddress(hmod, PCSTR(136usize as *const u8)) {
                let flush: unsafe extern "system" fn() = std::mem::transmute(p);
                flush();
            }
        }
    });
}

pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
}

impl TrayIcon {
    pub fn install(hwnd: HWND) -> Self {
        let mut s = Self { hwnd, added: false };
        s.ensure_installed();
        s
    }

    pub fn is_added(&self) -> bool {
        self.added
    }

    /// Reset installed state (e.g. after Explorer `TaskbarCreated`) and re-register the icon.
    pub fn reinstall(&mut self) {
        self.added = false;
        self.ensure_installed();
    }

    pub fn ensure_installed(&mut self) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            ..Default::default()
        };
        unsafe {
            if let Ok(hmod) = GetModuleHandleW(None)
                && let Ok(icon) = LoadImageW(
                    Some(hmod.into()),
                    PCWSTR(std::ptr::without_provenance::<u16>(1)),
                    IMAGE_ICON,
                    16,
                    16,
                    LR_DEFAULTSIZE | LR_SHARED,
                )
            {
                nid.hIcon = windows::Win32::UI::WindowsAndMessaging::HICON(icon.0);
            }
            let tip: Vec<u16> = "ZGSTokenBar · AI Token & Quota Bar".encode_utf16().collect();
            let copy_len = tip.len().min(nid.szTip.len() - 1);
            nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
            self.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool() || self.added;
        }
    }

    pub fn show_balloon(hwnd: HWND, title: &str, body: &str, warning: bool) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: if warning { NIIF_WARNING } else { NIIF_INFO },
            ..Default::default()
        };
        let t_u16: Vec<u16> = title.encode_utf16().collect();
        let t_len = t_u16.len().min(nid.szInfoTitle.len().saturating_sub(1));
        nid.szInfoTitle[..t_len].copy_from_slice(&t_u16[..t_len]);
        let b_u16: Vec<u16> = body.encode_utf16().collect();
        let b_len = b_u16.len().min(nid.szInfo.len().saturating_sub(1));
        nid.szInfo[..b_len].copy_from_slice(&b_u16[..b_len]);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show_context_menu(
        hwnd: HWND,
        zh: bool,
        collapsed: bool,
        docked: bool,
        overflow_expanded: bool,
        can_move_left: bool,
        can_move_right: bool,
        ring_mode: &str,
        has_provider_overrides: bool,
        update_tag: Option<&str>,
    ) -> u32 {
        enable_dark_popup_menus();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return 0 };
            let add = |id: u32, label: &str| {
                let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
                let _ = AppendMenuW(menu, MF_STRING, id as usize, PCWSTR(w.as_ptr()));
            };
            if let Some(tag) = update_tag {
                let lbl = if zh {
                    format!("更新到 {tag}...")
                } else {
                    format!("Update to {tag}...")
                };
                add(CMD_OPEN_UPDATE, &lbl);
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            if can_move_left || can_move_right {
                if can_move_left {
                    add(
                        CMD_MOVE_BLOCK_LEFT,
                        if zh { "区块左移" } else { "Move block left" },
                    );
                }
                if can_move_right {
                    add(
                        CMD_MOVE_BLOCK_RIGHT,
                        if zh { "区块右移" } else { "Move block right" },
                    );
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            add(CMD_USAGE, if zh { "实时吞吐与用量" } else { "Live Throughput & Usage" });
            add(CMD_QUOTA, if zh { "账号额度总览" } else { "Account Quotas" });
            add(CMD_STRATEGY, if zh { "Codex 使用建议" } else { "Codex Usage Strategy" });
            add(CMD_ROUTER, "Router Monitor");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            add(CMD_REFRESH, if zh { "立即刷新额度" } else { "Refresh Quotas" });

            // Ring Window Submenu (Smart / 5h / 7d + Clear per-provider overrides)
            if let Ok(sub) = CreatePopupMenu() {
                let add_sub = |id: u32, label: &str, checked: bool| {
                    let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
                    let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                    let _ = AppendMenuW(sub, flags, id as usize, PCWSTR(w.as_ptr()));
                };
                let rm = ring_mode.to_ascii_lowercase();
                add_sub(CMD_RING_SMART, if zh { "自动 (Smart)" } else { "Auto (Smart)" }, rm == "smart" || rm == "auto" || rm.is_empty());
                add_sub(CMD_RING_5H, "5h", rm == "5h" || rm == "short");
                add_sub(CMD_RING_7D, "7d", rm == "7d" || rm == "1w" || rm == "long");
                if has_provider_overrides {
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
                    add_sub(
                        CMD_RING_CLEAR_OVERRIDES,
                        if zh { "清除各平台独立覆盖" } else { "Clear per-provider overrides" },
                        false,
                    );
                }
                let sub_lbl: Vec<u16> = (if zh { "额度环窗口" } else { "Ring Window" })
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
                if AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(sub_lbl.as_ptr())).is_err() {
                    let _ = DestroyMenu(sub);
                }
            }

            add(
                CMD_TOGGLE_OVERFLOW,
                if overflow_expanded {
                    if zh {
                        "收缩闲置账号（仅显示在用）"
                    } else {
                        "Collapse idle accounts (active only)"
                    }
                } else if zh {
                    "展开全部账号"
                } else {
                    "Expand all accounts"
                },
            );
            add(
                CMD_TOGGLE_COLLAPSE,
                if collapsed {
                    if zh { "退出精简模式" } else { "Exit Compact Mode" }
                } else if zh {
                    "精简模式（仅保留速率）"
                } else {
                    "Compact Mode (Rate Only)"
                },
            );
            add(
                CMD_TOGGLE_DOCK,
                if docked {
                    if zh { "切换为桌面悬浮" } else { "Switch to Floating" }
                } else if zh {
                    "停靠回任务栏"
                } else {
                    "Dock to Taskbar"
                },
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            add(CMD_SETTINGS, if zh { "设置与模块管理..." } else { "Settings & Modules..." });
            add(CMD_QUIT, if zh { "退出 ZGSTokenBar" } else { "Quit ZGSTokenBar" });

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            );
            // KB135788: force a task switch after TrackPopupMenu so subsequent popups dismiss cleanly.
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            cmd.0 as u32
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
    }
}

/// RAII STA COM guard for background threads invoking Explorer shell file dialogs (`OFN_EXPLORER`).
struct StaComGuard {
    initialized: bool,
}

impl StaComGuard {
    fn init() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for StaComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Hidden topmost owner window created on the dialog worker thread itself so Explorer file
/// dialogs appear above the topmost panel without cross-thread HWND ownership or exit races.
struct SameThreadDialogOwner(Option<HWND>);

impl SameThreadDialogOwner {
    fn new(anchor: Option<(i32, i32, i32, i32)>) -> Self {
        let (x, y) = anchor
            .map(|(ax, ay, aw, ah)| (ax + aw / 2, ay + ah / 2))
            .unwrap_or((240, 200));
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                x,
                y,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .ok()
        };
        Self(hwnd)
    }

    fn raw(&self) -> isize {
        self.0.map(|h| h.0 as isize).unwrap_or(0)
    }
}

impl Drop for SameThreadDialogOwner {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

// ──────────────────── Native Multi-Select JSON File Picker (comdlg32) ────────────────────

#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: isize,
    h_instance: isize,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *mut u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *mut u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: isize,
    lpfn_hook: isize,
    lp_template_name: *const u16,
    pv_reserved: *mut std::ffi::c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

#[link(name = "comdlg32")]
unsafe extern "system" {
    fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
}

const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
const OFN_EXPLORER: u32 = 0x0008_0000;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;

/// Native Save-As dialog for Router CSV exports (call on a background worker thread).
pub fn pick_save_csv_path(
    anchor_rect: Option<(i32, i32, i32, i32)>,
    default_name: &str,
    zh: bool,
) -> Option<String> {
    let _com = StaComGuard::init();
    let owner = SameThreadDialogOwner::new(anchor_rect);
    let filter: Vec<u16> = if zh {
        "CSV 表格 (*.csv)\0*.csv\0所有文件 (*.*)\0*.*\0\0"
    } else {
        "CSV Files (*.csv)\0*.csv\0All Files (*.*)\0*.*\0\0"
    }
    .encode_utf16()
    .collect();
    let title: Vec<u16> = if zh {
        "导出 Router 历史记录 CSV\0"
    } else {
        "Export Router History CSV\0"
    }
    .encode_utf16()
    .collect();
    let def_ext: Vec<u16> = "csv\0".encode_utf16().collect();
    let mut buf: Vec<u16> = vec![0u16; 4096];
    let def_u16: Vec<u16> = default_name.encode_utf16().collect();
    let n = def_u16.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&def_u16[..n]);
    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: owner.raw(),
        h_instance: 0,
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: std::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: buf.as_mut_ptr(),
        n_max_file: buf.len() as u32,
        lpstr_file_title: std::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title.as_ptr(),
        flags: OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: def_ext.as_ptr(),
        l_cust_data: 0,
        lpfn_hook: 0,
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };
    if unsafe { GetSaveFileNameW(&mut ofn) != 0 } {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
        if end > 0 {
            return Some(String::from_utf16_lossy(&buf[..end]));
        }
    }
    None
}

/// Opens a native Windows multi-select dialog for Codex JSON backup files.
/// Call on a dedicated worker thread so the Win32 Dock message loop never blocks.
pub fn pick_codex_json_files(
    anchor_rect: Option<(i32, i32, i32, i32)>,
    zh: bool,
) -> Vec<String> {
    let _com = StaComGuard::init();
    let owner = SameThreadDialogOwner::new(anchor_rect);
    let filter: Vec<u16> = if zh {
        "JSON 账号备份 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0\0"
    } else {
        "JSON Account Backups (*.json)\0*.json\0All Files (*.*)\0*.*\0\0"
    }
    .encode_utf16()
    .collect();
    let title: Vec<u16> = if zh {
        "选择要导入的 Codex 账号 JSON 文件\0"
    } else {
        "Select Codex Account JSON Files\0"
    }
    .encode_utf16()
    .collect();
    let mut buf: Vec<u16> = vec![0u16; 32_768];
    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: owner.raw(),
        h_instance: 0,
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: std::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: buf.as_mut_ptr(),
        n_max_file: buf.len() as u32,
        lpstr_file_title: std::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title.as_ptr(),
        flags: OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: std::ptr::null(),
        l_cust_data: 0,
        lpfn_hook: 0,
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) != 0 };
    if !ok {
        return Vec::new();
    }
    // Parse double-null-terminated multi-select buffer: either single full path or [dir, file1, file2, ...]
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let end = buf[start..].iter().position(|&c| c == 0).unwrap_or(0);
        if end == 0 {
            break;
        }
        parts.push(String::from_utf16_lossy(&buf[start..start + end]));
        start += end + 1;
    }
    if parts.len() <= 1 {
        parts
    } else {
        let dir = std::path::Path::new(&parts[0]);
        parts[1..]
            .iter()
            .map(|name| dir.join(name).to_string_lossy().to_string())
            .collect()
    }
}
