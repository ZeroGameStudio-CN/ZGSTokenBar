use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::JobObjects::IsProcessInJob;
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateMutexW, CreateProcessW,
    DeleteProcThreadAttributeList, EVENT_MODIFY_STATE, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetCurrentProcessId, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenEventW, OpenProcess, PROCESS_CREATE_PROCESS,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTUPINFOEXW, STARTUPINFOW,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, UpdateProcThreadAttribute, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, PostMessageW,
};
use windows::core::{PCWSTR, PWSTR};

const RELAUNCH_ENV: &str = "ZGSTOKENBAR_JOB_BREAKAWAY_ATTEMPTED";
const HANDSHAKE_PREFIX: &str = r"Local\ZGSTokenBar.Isolation.";
pub const ACTIVATE_EVENT_NAME: &str = r"Local\ZGSTokenBar.App.Activate";
pub const INSTANCE_MUTEX_NAME: &str = r"Local\ZGSTokenBar.App.SingleInstance";

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn is_in_any_job() -> bool {
    let mut in_job = windows::core::BOOL(0);
    unsafe {
        if IsProcessInJob(GetCurrentProcess(), None, &mut in_job).is_ok() {
            return in_job.as_bool();
        }
    }
    false
}

/// Relaunch outside a terminating host Job Object (e.g. terminal/agent supervisor) by parenting
/// a hidden `cmd.exe` broker to Windows Explorer (`explorer.exe`) with an explicit Unicode
/// environment block so the replacement process receives the handshake token and inherits
/// Explorer's jobless lifetime. Falls back to `CREATE_BREAKAWAY_FROM_JOB`.
/// Returns `true` if the current process should exit because an escaped replacement took over.
pub fn try_relaunch_outside_job(isolated_data_root: bool) -> bool {
    if isolated_data_root {
        return false;
    }
    let attempt = std::env::var(RELAUNCH_ENV).ok();
    // Safety: single-threaded startup before tokio/worker threads spawn.
    unsafe { std::env::remove_var(RELAUNCH_ENV) };

    if let Some(token) =
        attempt.filter(|t| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        let escaped = !is_in_any_job();
        if escaped && confirm_replacement(&token) {
            return false; // We ARE the escaped replacement; continue normal startup!
        }
        return true; // Still stuck in job or handshake timed out -> exit replacement.
    }

    if !is_in_any_job() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_str = exe.to_string_lossy().to_string();
    // Forward only the documented desktop startup flag (`--settings`), dropping arbitrary args.
    let args: Vec<String> = if std::env::args_os()
        .skip(1)
        .any(|a| a == OsStr::new("--settings"))
    {
        vec!["--settings".to_string()]
    } else {
        Vec::new()
    };
    let app_cmdline = build_cmdline(&exe_str, &args);
    let cwd = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string());

    // 1) Try direct Explorer-parented launch (inherits Explorer's jobless lifetime without cmd.exe shell parsing).
    if run_handshake(|token| {
        spawn_with_explorer_parent(&exe_str, &app_cmdline, cwd.as_deref(), token)
    }) {
        return true;
    }
    // 2) Fallback: direct CREATE_BREAKAWAY_FROM_JOB.
    if run_handshake(|token| spawn_breakaway(&exe_str, &app_cmdline, cwd.as_deref(), token)) {
        return true;
    }
    false
}

fn run_handshake<F: FnOnce(&str) -> Option<HANDLE>>(spawn_fn: F) -> bool {
    let token = uuid::Uuid::new_v4().simple().to_string();
    let ready_w = wide(&format!("{HANDSHAKE_PREFIX}{token}"));
    let acc_w = wide(&format!("{HANDSHAKE_PREFIX}{token}.accepted"));
    unsafe {
        let Ok(ready) = CreateEventW(None, false, false, PCWSTR(ready_w.as_ptr())) else {
            return false;
        };
        let Ok(accepted) = CreateEventW(None, false, false, PCWSTR(acc_w.as_ptr())) else {
            let _ = CloseHandle(ready);
            return false;
        };
        let ok = if let Some(child_proc) = spawn_fn(&token) {
            let handles = [ready, child_proc];
            // Wait on both the readiness event and child process handle so an early child exit
            // fails fast instead of blocking startup for 5 seconds.
            let wait = WaitForMultipleObjects(&handles, false, 5_000);
            let _ = CloseHandle(child_proc);
            wait == WAIT_OBJECT_0
        } else {
            false
        };
        if ok {
            let _ = SetEvent(accepted);
        }
        let _ = CloseHandle(accepted);
        let _ = CloseHandle(ready);
        ok
    }
}

fn confirm_replacement(token: &str) -> bool {
    let ready_w = wide(&format!("{HANDSHAKE_PREFIX}{token}"));
    let acc_w = wide(&format!("{HANDSHAKE_PREFIX}{token}.accepted"));
    unsafe {
        let Ok(ready) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ready_w.as_ptr())) else {
            return false;
        };
        let Ok(accepted) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(acc_w.as_ptr()))
        else {
            let _ = CloseHandle(ready);
            return false;
        };
        let _ = SetEvent(ready);
        let ok = WaitForSingleObject(accepted, 5_000) == WAIT_OBJECT_0;
        let _ = CloseHandle(accepted);
        let _ = CloseHandle(ready);
        ok
    }
}

fn build_unicode_env_block(token: &str) -> Vec<u16> {
    // Windows requires a sorted UTF-16LE environment block ending in double NUL.
    // Must be passed explicitly when using PROC_THREAD_ATTRIBUTE_PARENT_PROCESS; otherwise
    // Windows copies Explorer's environment block and drops our handshake token!
    // Use `vars_os()` so arbitrary non-UTF-16 Windows env entries never panic.
    let mut vars: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut non_utf8: BTreeMap<String, (std::ffi::OsString, std::ffi::OsString)> = BTreeMap::new();
    for (k_os, v_os) in std::env::vars_os() {
        match (k_os.into_string(), v_os.into_string()) {
            (Ok(k), Ok(v)) => {
                vars.insert(k.to_ascii_uppercase(), (k, v));
            }
            (k_res, v_res) => {
                let k = k_res.map_or_else(|o| o, std::ffi::OsString::from);
                let v = v_res.map_or_else(|o| o, std::ffi::OsString::from);
                non_utf8.insert(k.to_string_lossy().to_ascii_uppercase(), (k, v));
            }
        }
    }
    zgs_core::env_hygiene::sanitize_detached_app_env(&mut vars);
    vars.insert(
        RELAUNCH_ENV.to_ascii_uppercase(),
        (RELAUNCH_ENV.to_string(), token.to_string()),
    );
    non_utf8.retain(|upper, _| {
        upper == "ANTIGRAVITY_DATA_DIR"
            || !(upper.starts_with("ANTIGRAVITY_")
                || upper.starts_with("AGY_")
                || upper.starts_with("JETSKI_"))
    });
    for (upper, (k, v)) in vars {
        non_utf8.insert(
            upper,
            (std::ffi::OsString::from(k), std::ffi::OsString::from(v)),
        );
    }
    let mut block = Vec::new();
    for (_, (k, v)) in non_utf8 {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

fn find_explorer_pids_in_session() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let mut my_sid = 0u32;
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut my_sid);

        // First check Shell_TrayWnd owner (primary desktop shell).
        let class_w = wide("Shell_TrayWnd");
        if let Ok(tray) = FindWindowW(PCWSTR(class_w.as_ptr()), None) {
            let mut tray_pid = 0u32;
            GetWindowThreadProcessId(tray, Some(&mut tray_pid));
            if tray_pid != 0 {
                pids.push(tray_pid);
            }
        }

        // Also include any other explorer.exe in the same session as fallback.
        if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    if name.eq_ignore_ascii_case("explorer.exe") {
                        let mut sid = u32::MAX;
                        if ProcessIdToSessionId(entry.th32ProcessID, &mut sid) != 0
                            && sid == my_sid
                            && !pids.contains(&entry.th32ProcessID)
                        {
                            pids.push(entry.th32ProcessID);
                        }
                    }
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
    }
    pids
}

fn spawn_with_explorer_parent(
    app_path: &str,
    cmdline: &str,
    cwd: Option<&str>,
    token: &str,
) -> Option<HANDLE> {
    let app_w = wide(app_path);
    let cwd_w = cwd.map(wide);
    let env_block = build_unicode_env_block(token);

    for pid in find_explorer_pids_in_session() {
        unsafe {
            let Ok(parent) = OpenProcess(PROCESS_CREATE_PROCESS, false, pid) else {
                continue;
            };
            let mut size = 0usize;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            if size == 0 {
                let _ = CloseHandle(parent);
                continue;
            }
            let mut attr_buf = vec![0u8; size];
            let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut _);
            if InitializeProcThreadAttributeList(Some(attr_list), 1, None, &mut size).is_err() {
                let _ = CloseHandle(parent);
                continue;
            }
            let mut parent_val = parent;
            let upd_ok = UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                Some(&mut parent_val as *mut HANDLE as *const _),
                std::mem::size_of::<HANDLE>(),
                None,
                None,
            )
            .is_ok();

            let mut child_proc = None;
            if upd_ok {
                let mut si = STARTUPINFOEXW::default();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.lpAttributeList = attr_list;
                let mut pi = PROCESS_INFORMATION::default();
                let mut cmd_w = wide(cmdline);
                if CreateProcessW(
                    PCWSTR(app_w.as_ptr()),
                    Some(PWSTR(cmd_w.as_mut_ptr())),
                    None,
                    None,
                    false,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                    Some(env_block.as_ptr() as *const _),
                    cwd_w.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null()),
                    &si.StartupInfo,
                    &mut pi,
                )
                .is_ok()
                {
                    let _ = CloseHandle(pi.hThread);
                    child_proc = Some(pi.hProcess);
                }
            }
            DeleteProcThreadAttributeList(attr_list);
            let _ = CloseHandle(parent);
            if child_proc.is_some() {
                return child_proc;
            }
        }
    }
    None
}

fn spawn_breakaway(app_path: &str, cmdline: &str, cwd: Option<&str>, token: &str) -> Option<HANDLE> {
    let app_w = wide(app_path);
    let cwd_w = cwd.map(wide);
    let env_block = build_unicode_env_block(token);
    unsafe {
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let mut cmd_w = wide(cmdline);
        let ok = CreateProcessW(
            PCWSTR(app_w.as_ptr()),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_BREAKAWAY_FROM_JOB
                | CREATE_NEW_PROCESS_GROUP
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW,
            Some(env_block.as_ptr() as *const _),
            cwd_w.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
        .is_ok();
        if ok {
            let _ = CloseHandle(pi.hThread);
            Some(pi.hProcess)
        } else {
            None
        }
    }
}

fn quote_arg(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
            continue;
        }
        for _ in 0..backslashes {
            out.push('\\');
        }
        backslashes = 0;
        out.push(ch);
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn build_cmdline(exe: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(quote_arg(exe));
    for a in args {
        parts.push(quote_arg(a));
    }
    parts.join(" ")
}

pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE(ptr::null_mut());
        }
    }
}

/// Acquire single-instance mutex; if another instance exists, signal its activation event and return None.
pub fn acquire_single_instance(isolated_data_root: bool) -> Option<SingleInstanceGuard> {
    if isolated_data_root {
        return Some(SingleInstanceGuard(HANDLE(ptr::null_mut())));
    }
    let name = wide(INSTANCE_MUTEX_NAME);
    unsafe {
        let Ok(mutex) = CreateMutexW(None, true, PCWSTR(name.as_ptr())) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(mutex);
            let ev_name = wide(ACTIVATE_EVENT_NAME);
            if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ev_name.as_ptr())) {
                let _ = SetEvent(ev);
                let _ = CloseHandle(ev);
            }
            return None;
        }
        Some(SingleInstanceGuard(mutex))
    }
}

/// Listen on `Local\ZGSTokenBar.App.Activate` so a second launch wakes the running instance
/// and opens Settings instead of silently exiting.
pub fn start_activate_listener(target_hwnd_raw: isize, activate_msg: u32, isolated_data_root: bool) {
    if isolated_data_root || target_hwnd_raw == 0 {
        return;
    }
    std::thread::Builder::new()
        .name("zgs-activate-listener".into())
        .spawn(move || {
            let name = wide(ACTIVATE_EVENT_NAME);
            unsafe {
                let Ok(ev) = CreateEventW(None, false, false, PCWSTR(name.as_ptr())) else {
                    return;
                };
                loop {
                    if WaitForSingleObject(ev, INFINITE) != WAIT_OBJECT_0 {
                        break;
                    }
                    let hwnd = windows::Win32::Foundation::HWND(target_hwnd_raw as *mut _);
                    if PostMessageW(Some(hwnd), activate_msg, WPARAM(0), LPARAM(0)).is_err() {
                        break;
                    }
                }
                let _ = CloseHandle(ev);
            }
        })
        .ok();
}
