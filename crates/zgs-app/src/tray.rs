use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, IMAGE_ICON, LoadImageW,
    LR_DEFAULTSIZE, LR_SHARED, MF_SEPARATOR, MF_STRING, SetForegroundWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, WM_APP,
};
use windows::core::PCWSTR;

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 10;

pub const CMD_USAGE: u32 = 1001;
pub const CMD_QUOTA: u32 = 1002;
pub const CMD_ROUTER: u32 = 1003;
pub const CMD_REFRESH: u32 = 1004;
pub const CMD_SETTINGS: u32 = 1005;
pub const CMD_QUIT: u32 = 1006;

pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
}

impl TrayIcon {
    pub fn install(hwnd: HWND) -> Self {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            ..Default::default()
        };
        unsafe {
            if let Ok(hmod) = GetModuleHandleW(None) {
                if let Ok(icon) = LoadImageW(
                    Some(hmod.into()),
                    PCWSTR(1 as *const u16),
                    IMAGE_ICON,
                    16,
                    16,
                    LR_DEFAULTSIZE | LR_SHARED,
                ) {
                    nid.hIcon = windows::Win32::UI::WindowsAndMessaging::HICON(icon.0);
                }
            }
            let tip: Vec<u16> = "ZGSTokenBar · AI Token & Quota Bar".encode_utf16().collect();
            let copy_len = tip.len().min(nid.szTip.len() - 1);
            nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
            let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
            Self { hwnd, added }
        }
    }

    pub fn show_context_menu(hwnd: HWND, zh: bool) -> u32 {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return 0 };
            let add = |id: u32, label: &str| {
                let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
                let _ = AppendMenuW(menu, MF_STRING, id as usize, PCWSTR(w.as_ptr()));
            };
            add(CMD_USAGE, if zh { "实时吞吐与用量" } else { "Live Throughput & Usage" });
            add(CMD_QUOTA, if zh { "账号额度总览" } else { "Account Quotas" });
            add(CMD_ROUTER, "Router Monitor");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            add(CMD_REFRESH, if zh { "立即刷新" } else { "Refresh Now" });
            add(CMD_SETTINGS, if zh { "设置..." } else { "Settings..." });
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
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
        }
    }
}
