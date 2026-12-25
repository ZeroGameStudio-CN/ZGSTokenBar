use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::IsProcessInJob;
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CreateEventW, CreateMutexW,
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenEventW, OpenProcess, PROCESS_CREATE_PROCESS, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTUPINFOEXW, SetEvent, UpdateProcThreadAttribute,
    WaitForSingleObject, EVENT_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

const RELAUNCH_ENV: &str = "ZGSTOKENBAR_JOB_BREAKAWAY_ATTEMPTED";
const HANDSHAKE_PREFIX: &str = r"Local\ZGSTokenBar.Isolation.";
pub const ACTIVATE_EVENT_NAME: &str = r"Local\ZGSTokenBar.App.Activate";
pub const INSTANCE_MUTEX_NAME: &str = r"Local\ZGSTokenBar.App.SingleInstance";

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
/// the replacement process to Windows Explorer (`Shell_TrayWnd`), or falling back to breakaway.
/// Returns `true` if the current process should exit because an escaped replacement took over.
pub fn try_relaunch_outside_job(isolated_data_root: bool) -> bool {
    if isolated_data_root {
        return false;
    }
    let attempt = std::env::var(RELAUNCH_ENV).ok();
    // Safety: single-threaded startup before tokio/worker threads spawn.
    unsafe { std::env::remove_var(RELAUNCH_ENV) };

    if let Some(token) = attempt.filter(|t| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit())) {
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmdline = build_cmdline(&exe.to_string_lossy(), &args);

    // 1) Try Explorer-parented spawn (escapes non-breakaway nested jobs on Windows!).
    if run_handshake(|token| spawn_with_explorer_parent(&cmdline, token)) {
        return true;
    }
    // 2) Fallback: direct CREATE_BREAKAWAY_FROM_JOB.
    if run_handshake(|token| spawn_breakaway(&cmdline, token)) {
        return true;
    }
    false
}

fn run_handshake<F: FnOnce(&str) -> bool>(spawn_fn: F) -> bool {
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
        let ok = spawn_fn(&token) && WaitForSingleObject(ready, 5_000) == WAIT_OBJECT_0;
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
        let Ok(accepted) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(acc_w.as_ptr())) else {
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

fn spawn_with_explorer_parent(cmdline: &str, token: &str) -> bool {
    let class_w = wide("Shell_TrayWnd");
    unsafe {
        let Ok(tray) = FindWindowW(PCWSTR(class_w.as_ptr()), None) else {
            return false;
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(parent) = OpenProcess(PROCESS_CREATE_PROCESS, false, pid) else {
            return false;
        };

        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        if size == 0 {
            let _ = CloseHandle(parent);
            return false;
        }
        let mut attr_buf = vec![0u8; size];
        let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut _);
        if InitializeProcThreadAttributeList(Some(attr_list), 1, None, &mut size).is_err() {
            let _ = CloseHandle(parent);
            return false;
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

        let mut spawned = false;
        if upd_ok {
            std::env::set_var(RELAUNCH_ENV, token);
            let mut si = STARTUPINFOEXW::default();
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.lpAttributeList = attr_list;
            let mut pi = PROCESS_INFORMATION::default();
            let mut cmd_w = wide(cmdline);
            if CreateProcessW(
                None,
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NEW_PROCESS_GROUP,
                None,
                None,
                &si.StartupInfo,
                &mut pi,
            )
            .is_ok()
            {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
                spawned = true;
            }
            std::env::remove_var(RELAUNCH_ENV);
        }
        DeleteProcThreadAttributeList(attr_list);
        let _ = CloseHandle(parent);
        spawned
    }
}

fn spawn_breakaway(cmdline: &str, token: &str) -> bool {
    unsafe {
        std::env::set_var(RELAUNCH_ENV, token);
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = std::mem::size_of::<windows::Win32::System::Threading::STARTUPINFOW>() as u32;
        let mut pi = PROCESS_INFORMATION::default();
        let mut cmd_w = wide(cmdline);
        let ok = CreateProcessW(
            None,
            Some(PWSTR(cmd_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP,
            None,
            None,
            &si.StartupInfo,
            &mut pi,
        )
        .is_ok();
        if ok {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        std::env::remove_var(RELAUNCH_ENV);
        ok
    }
}

fn build_cmdline(exe: &str, args: &[String]) -> String {
    let mut out = format!("\"{exe}\"");
    for a in args {
        out.push(' ');
        if a.contains(' ') || a.contains('"') {
            out.push('"');
            out.push_str(&a.replace('"', "\\\""));
            out.push('"');
        } else {
            out.push_str(a);
        }
    }
    out
}

/// Acquire single-instance mutex; if another instance exists, signal its activation event and return None.
pub fn acquire_single_instance(isolated_data_root: bool) -> Option<HANDLE> {
    if isolated_data_root {
        return Some(HANDLE(ptr::null_mut()));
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
        Some(mutex)
    }
}
