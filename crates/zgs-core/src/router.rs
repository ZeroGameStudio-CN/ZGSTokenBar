use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ROUTER_BASE_URL: &str = "http://127.0.0.1:18761";
pub const VERIFY_V6_BASE_URL: &str = "http://127.0.0.1:18762";

/// Direct Core (`18761`) + v6 Verify Pool (`18762`) + optional local Godot admission SHM client.
#[derive(Clone)]
pub struct RouterClient {
    http: Client,
    base_url: String,
    verify_base_url: Option<String>,
    include_local_godot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GodotLeaseEntry {
    pub lease_id: String,
    pub pid: u32,
    pub gpu: bool,
    pub exclusive: bool,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default)]
    pub fair_level: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_unix: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GodotAdmissionOverview {
    pub available: bool,
    pub scope: String,
    pub active_count: usize,
    pub active_gpu_count: usize,
    pub active_exclusive_count: usize,
    pub active_cpu_count: usize,
    pub queued_count: usize,
    pub queued_gpu_count: usize,
    pub queued_exclusive_count: usize,
    pub legacy_waiter_count: usize,
    #[serde(default)]
    pub active: Vec<GodotLeaseEntry>,
    #[serde(default)]
    pub queued: Vec<GodotLeaseEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GodotReadOutcome {
    Snapshot(GodotAdmissionOverview),
    Absent,
    Contended,
}

pub const GODOT_ADMISSION_STATE_BYTES: usize = 65536;
const GODOT_SCOPE_MAX_LEN: usize = 48;
const WIN_FILETIME_UNIX_DIFF_SECS: f64 = 11_644_473_600.0;

fn parse_godot_fair_level(v: Option<&Value>) -> u8 {
    match v {
        Some(Value::Bool(true)) => 1,
        Some(Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                u.min(255) as u8
            } else if let Some(f) = n.as_f64()
                && f.is_finite()
                && f >= 0.0
                && f.fract() == 0.0
            {
                (f.min(255.0)) as u8
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn godot_entry_since_unix(obj: &serde_json::Map<String, Value>) -> Option<f64> {
    if let Some(ts) = obj.get("ts").and_then(Value::as_f64)
        && ts.is_finite()
        && (1_500_000_000.0..=4_102_444_800.0).contains(&ts)
    {
        return Some(ts);
    }
    let ct = obj.get("ct").and_then(Value::as_u64)?;
    if ct == 0 {
        return None;
    }
    let secs = (ct as f64 / 10_000_000.0) - WIN_FILETIME_UNIX_DIFF_SECS;
    (1_500_000_000.0..=4_102_444_800.0).contains(&secs).then_some(secs)
}

fn parse_godot_lease_entry<F>(
    lease_id: &str,
    val: &Value,
    include_seq: bool,
    is_alive: &mut F,
) -> Option<GodotLeaseEntry>
where
    F: FnMut(u32, u64) -> bool,
{
    let obj = val.as_object()?;
    let pid = obj.get("pid").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
    let ct = obj.get("ct").and_then(Value::as_u64).unwrap_or(0);
    if pid == 0 || !is_alive(pid, ct) {
        return None;
    }
    let gpu = obj.get("gpu").and_then(Value::as_bool).unwrap_or(false);
    let exclusive = obj.get("ex").and_then(Value::as_bool).unwrap_or(false) && gpu;
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| if gpu { "play".into() } else { "test".into() });
    let project = obj
        .get("proj")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let host = obj
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    Some(GodotLeaseEntry {
        lease_id: lease_id.to_string(),
        pid,
        gpu,
        exclusive,
        mode,
        project,
        host,
        seq: include_seq.then(|| obj.get("seq").and_then(Value::as_u64)).flatten(),
        fair_level: parse_godot_fair_level(obj.get("fair")),
        since_unix: godot_entry_since_unix(obj),
    })
}

fn sort_godot_active(active: &mut [GodotLeaseEntry]) {
    active.sort_by(|a, b| {
        b.exclusive
            .cmp(&a.exclusive)
            .then_with(|| b.gpu.cmp(&a.gpu))
            .then_with(|| {
                a.since_unix
                    .unwrap_or(f64::MAX)
                    .total_cmp(&b.since_unix.unwrap_or(f64::MAX))
            })
            .then_with(|| a.pid.cmp(&b.pid))
            .then_with(|| a.lease_id.cmp(&b.lease_id))
    });
}

/// Pure parser for the 4-byte big-endian length-prefixed JSON payload in
/// `Local\ZeroGodotReviewState_<scope>`. Filters out dead processes via `is_alive(pid, ct)`.
pub fn parse_godot_admission_bytes<F>(
    raw: &[u8],
    scope: &str,
    mut is_alive: F,
) -> Option<GodotAdmissionOverview>
where
    F: FnMut(u32, u64) -> bool,
{
    if raw.len() < 4 {
        return None;
    }
    let payload_len = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if payload_len == 0 || payload_len > raw.len().saturating_sub(4) || payload_len > GODOT_ADMISSION_STATE_BYTES - 4 {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&raw[4..4 + payload_len]).ok()?;
    let root = parsed.as_object()?;
    let mut active: Vec<GodotLeaseEntry> = root
        .get("active")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, val)| parse_godot_lease_entry(id, val, false, &mut is_alive))
        .collect();
    sort_godot_active(&mut active);

    let mut queued: Vec<GodotLeaseEntry> = root
        .get("waiters")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, val)| parse_godot_lease_entry(id, val, true, &mut is_alive))
        .collect();
    queued.sort_by(|a, b| {
        a.seq
            .unwrap_or(u64::MAX)
            .cmp(&b.seq.unwrap_or(u64::MAX))
            .then_with(|| a.lease_id.cmp(&b.lease_id))
    });

    let active_gpu_count = active.iter().filter(|e| e.gpu).count();
    let active_exclusive_count = active.iter().filter(|e| e.exclusive).count();
    let active_cpu_count = active.len().saturating_sub(active_gpu_count);
    let queued_gpu_count = queued.iter().filter(|e| e.gpu).count();
    let queued_exclusive_count = queued.iter().filter(|e| e.exclusive).count();
    let legacy_waiter_count = queued.iter().filter(|e| e.gpu && e.fair_level == 0).count();

    Some(GodotAdmissionOverview {
        available: true,
        scope: scope.to_string(),
        active_count: active.len(),
        active_gpu_count,
        active_exclusive_count,
        active_cpu_count,
        queued_count: queued.len(),
        queued_gpu_count,
        queued_exclusive_count,
        legacy_waiter_count,
        active,
        queued,
    })
}

pub fn sanitize_godot_scope(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > GODOT_SCOPE_MAX_LEN
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return None;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        .then(|| trimmed.to_string())
}

pub fn resolved_godot_admission_scope() -> Option<String> {
    match std::env::var("ZGS_GODOT_ADMISSION_SCOPE") {
        Ok(raw) => sanitize_godot_scope(&raw),
        Err(_) => Some("v1".into()),
    }
}

#[cfg(windows)]
struct WinHandleGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for WinHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
struct MapViewGuard(windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS);

#[cfg(windows)]
impl Drop for MapViewGuard {
    fn drop(&mut self) {
        if !self.0.Value.is_null() {
            unsafe {
                let _ = windows::Win32::System::Memory::UnmapViewOfFile(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn is_win_process_alive(pid: u32, expected_ct: u64) -> bool {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, FILETIME, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(raw_handle) => {
                let handle = WinHandleGuard(raw_handle);
                let mut exit_code = 0u32;
                let ok_exit = GetExitCodeProcess(handle.0, &mut exit_code).is_ok();
                if !ok_exit || exit_code != STILL_ACTIVE.0 as u32 {
                    return false;
                }
                if expected_ct == 0 {
                    return true;
                }
                let mut created = FILETIME::default();
                let mut exited = FILETIME::default();
                let mut kernel = FILETIME::default();
                let mut user = FILETIME::default();
                if GetProcessTimes(handle.0, &mut created, &mut exited, &mut kernel, &mut user).is_err() {
                    return false;
                }
                let actual = ((created.dwHighDateTime as u64) << 32) | (created.dwLowDateTime as u64);
                actual == expected_ct
            }
            Err(err) => err.code() == ERROR_ACCESS_DENIED.to_hresult(),
        }
    }
}

#[cfg(windows)]
fn read_godot_shm_raw(shm_suffix: &str, display_scope: &str) -> GodotReadOutcome {
    use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Memory::{FILE_MAP_READ, MapViewOfFile, OpenFileMappingW};
    use windows::Win32::System::Threading::{
        OpenMutexW, ReleaseMutex, SYNCHRONIZATION_ACCESS_RIGHTS, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    let shm_wide: Vec<u16> = format!("Local\\ZeroGodotReviewState_{shm_suffix}\0")
        .encode_utf16()
        .collect();
    let mtx_wide: Vec<u16> = format!("Local\\ZeroGodotReviewCoord_{shm_suffix}\0")
        .encode_utf16()
        .collect();

    let buf = unsafe {
        let Ok(raw_map) = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(shm_wide.as_ptr())) else {
            return GodotReadOutcome::Absent;
        };
        let map_handle = WinHandleGuard(raw_map);
        let raw_view = MapViewOfFile(map_handle.0, FILE_MAP_READ, 0, 0, GODOT_ADMISSION_STATE_BYTES);
        if raw_view.Value.is_null() {
            return GodotReadOutcome::Contended;
        }
        let view = MapViewGuard(raw_view);

        // Require the coordinator mutex before reading shared memory (no lockless torn reads).
        let Ok(raw_mtx) =
            OpenMutexW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, PCWSTR(mtx_wide.as_ptr()))
        else {
            return GodotReadOutcome::Contended;
        };
        let mtx_handle = WinHandleGuard(raw_mtx);
        let rc = WaitForSingleObject(mtx_handle.0, 150);
        if rc != WAIT_OBJECT_0 && rc != WAIT_ABANDONED {
            return GodotReadOutcome::Contended;
        }

        // Win32 transfers mutex ownership on both WAIT_OBJECT_0 and WAIT_ABANDONED, so ReleaseMutex
        // is mandatory to avoid leaking ownership. godot_review's admission.py accepts both and
        // prunes dead entries via PID+ct on every lock acquisition.
        let base = view.0.Value as *const u8;
        let header = std::slice::from_raw_parts(base, 4);
        let payload_len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let copied = if payload_len > 0 && payload_len <= GODOT_ADMISSION_STATE_BYTES - 4 {
            Some(std::slice::from_raw_parts(base, 4 + payload_len).to_vec())
        } else {
            None
        };
        let _ = ReleaseMutex(mtx_handle.0);
        match copied {
            Some(bytes) => bytes,
            None => return GodotReadOutcome::Contended,
        }
    };

    match parse_godot_admission_bytes(&buf, display_scope, is_win_process_alive) {
        Some(ov) => GodotReadOutcome::Snapshot(ov),
        None => GodotReadOutcome::Contended,
    }
}

/// Strictly read-only snapshot of the local `godot_review` Win32 shared-memory coordinator.
/// Never creates or modifies the shared mapping, never performs unsynchronized reads, and
/// distinguishes absent coordinator from transient mutex contention.
#[cfg(windows)]
pub fn read_local_godot_admission_outcome(scope: &str) -> GodotReadOutcome {
    let Some(safe_scope) = sanitize_godot_scope(scope) else {
        return GodotReadOutcome::Absent;
    };
    read_godot_shm_raw(&safe_scope, &safe_scope)
}

#[cfg(not(windows))]
fn read_godot_shm_raw(_shm_suffix: &str, _display_scope: &str) -> GodotReadOutcome {
    GodotReadOutcome::Absent
}

#[cfg(not(windows))]
pub fn read_local_godot_admission_outcome(_scope: &str) -> GodotReadOutcome {
    GodotReadOutcome::Absent
}

pub fn merge_godot_admission_remote(
    primary: GodotReadOutcome,
    remote: GodotReadOutcome,
    scope: &str,
) -> GodotReadOutcome {
    match (primary, remote) {
        (GodotReadOutcome::Snapshot(mut main_ov), GodotReadOutcome::Snapshot(rem_ov)) => {
            for mut e in rem_ov.active {
                if e.host.is_none() {
                    e.host = Some("M5".into());
                }
                main_ov.active.push(e);
            }
            sort_godot_active(&mut main_ov.active);
            main_ov.active_count = main_ov.active.len();
            main_ov.active_gpu_count = main_ov.active.iter().filter(|e| e.gpu).count();
            main_ov.active_exclusive_count = main_ov.active.iter().filter(|e| e.exclusive).count();
            main_ov.active_cpu_count = main_ov.active_count.saturating_sub(main_ov.active_gpu_count);
            GodotReadOutcome::Snapshot(main_ov)
        }
        (GodotReadOutcome::Snapshot(main_ov), _) => GodotReadOutcome::Snapshot(main_ov),
        (GodotReadOutcome::Absent, GodotReadOutcome::Snapshot(mut rem_ov)) => {
            rem_ov.scope = scope.to_string();
            for e in &mut rem_ov.active {
                if e.host.is_none() {
                    e.host = Some("M5".into());
                }
            }
            GodotReadOutcome::Snapshot(rem_ov)
        }
        (GodotReadOutcome::Contended, _) | (_, GodotReadOutcome::Contended) => GodotReadOutcome::Contended,
        (GodotReadOutcome::Absent, GodotReadOutcome::Absent) => GodotReadOutcome::Absent,
    }
}

fn read_combined_godot_outcome(scope: &str) -> GodotReadOutcome {
    let Some(safe_scope) = sanitize_godot_scope(scope) else {
        return GodotReadOutcome::Absent;
    };
    let primary = read_godot_shm_raw(&safe_scope, &safe_scope);
    let remote = read_godot_shm_raw(&format!("{safe_scope}_remote"), &safe_scope);
    merge_godot_admission_remote(primary, remote, &safe_scope)
}

pub fn read_local_godot_admission_scope(scope: &str) -> Option<GodotAdmissionOverview> {
    match read_combined_godot_outcome(scope) {
        GodotReadOutcome::Snapshot(ov) => Some(ov),
        GodotReadOutcome::Absent | GodotReadOutcome::Contended => None,
    }
}

pub fn read_local_godot_admission_default_outcome() -> GodotReadOutcome {
    let Some(scope) = resolved_godot_admission_scope() else {
        return GodotReadOutcome::Absent;
    };
    read_combined_godot_outcome(&scope)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GodotDailySummary {
    pub day: String,
    pub runs: i64,
    pub passed: i64,
    pub failed: i64,
    pub m5_runs: i64,
    pub local_runs: i64,
    pub occupied_seconds: f64,
    pub avg_exec_seconds: f64,
    pub median_exec_seconds: f64,
    pub avg_wait_seconds: f64,
    #[serde(default)]
    pub verify_runs: i64,
    #[serde(default)]
    pub verify_median_exec_seconds: Option<f64>,
    #[serde(default)]
    pub m5_verify_runs: i64,
    #[serde(default)]
    pub m5_verify_median_seconds: Option<f64>,
    #[serde(default)]
    pub record_runs: i64,
}

const GODOT_HISTORY_MAX_READ_BYTES: u64 = 5 * 1024 * 1024;
const GODOT_HISTORY_MAX_DURATION_SECS: f64 = 86_400.0 * 7.0;

fn round_two_decimals(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = (v * 100.0).round() / 100.0;
    if r.is_finite() { r } else { 0.0 }
}

pub fn parse_godot_today_jsonl_window(
    content: &str,
    day_start_unix: f64,
    day_end_unix: f64,
    day: &str,
) -> Option<GodotDailySummary> {
    let mut execs: Vec<f64> = Vec::new();
    let mut verify_execs: Vec<f64> = Vec::new();
    let mut m5_verify_execs: Vec<f64> = Vec::new();
    let mut waits: Vec<f64> = Vec::new();
    let mut passed = 0i64;
    let mut m5_runs = 0i64;
    let mut record_runs = 0i64;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else { continue };
        let Some(ts) = v.get("ts").and_then(Value::as_f64).filter(|f| f.is_finite()) else { continue };
        if ts < day_start_unix || ts >= day_end_unix {
            continue;
        }
        let exec = v
            .get("exec_seconds")
            .and_then(Value::as_f64)
            .filter(|f| f.is_finite() && *f >= 0.0 && *f <= GODOT_HISTORY_MAX_DURATION_SECS)
            .unwrap_or(0.0);
        let wait = v
            .get("wait_seconds")
            .and_then(Value::as_f64)
            .filter(|f| f.is_finite() && *f >= 0.0 && *f <= GODOT_HISTORY_MAX_DURATION_SECS)
            .unwrap_or(0.0);
        let is_m5 = v.get("host").and_then(Value::as_str).is_some_and(|h| format_host_label(h) == "M5");
        let mode = v.get("mode").and_then(Value::as_str).unwrap_or("");
        execs.push(exec);
        waits.push(wait);
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            passed += 1;
        }
        if is_m5 {
            m5_runs += 1;
        }
        if mode.trim().eq_ignore_ascii_case("record") {
            record_runs += 1;
        } else {
            verify_execs.push(exec);
            if is_m5 {
                m5_verify_execs.push(exec);
            }
        }
    }
    if execs.is_empty() {
        return None;
    }
    let median_of = |vals: &mut Vec<f64>| -> Option<f64> {
        if vals.is_empty() {
            return None;
        }
        vals.sort_by(f64::total_cmp);
        let mid = vals.len() / 2;
        let m = if vals.len() % 2 == 1 { vals[mid] } else { (vals[mid - 1] + vals[mid]) * 0.5 };
        Some(round_two_decimals(m))
    };
    let median = median_of(&mut execs).unwrap_or(0.0);
    let verify_median = median_of(&mut verify_execs);
    let m5_verify_median = median_of(&mut m5_verify_execs);
    let runs = execs.len() as i64;
    let occupied: f64 = execs.iter().sum();
    let wait_sum: f64 = waits.iter().sum();
    Some(GodotDailySummary {
        day: day.to_string(),
        runs,
        passed,
        failed: runs - passed,
        m5_runs,
        local_runs: runs - m5_runs,
        occupied_seconds: round_two_decimals(occupied),
        avg_exec_seconds: round_two_decimals(occupied / runs as f64),
        median_exec_seconds: median,
        avg_wait_seconds: round_two_decimals(wait_sum / runs as f64),
        verify_runs: verify_execs.len() as i64,
        verify_median_exec_seconds: verify_median,
        m5_verify_runs: m5_verify_execs.len() as i64,
        m5_verify_median_seconds: m5_verify_median,
        record_runs,
    })
}

pub fn parse_godot_today_jsonl(content: &str, day_start_unix: f64, day: &str) -> Option<GodotDailySummary> {
    parse_godot_today_jsonl_window(content, day_start_unix, day_start_unix + 86_400.0, day)
}

pub fn read_godot_today_summary_from_path(
    path: &std::path::Path,
    now_local: chrono::DateTime<chrono::Local>,
) -> Option<GodotDailySummary> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let seeked = meta.len() > GODOT_HISTORY_MAX_READ_BYTES;
    if seeked {
        file.seek(SeekFrom::End(-(GODOT_HISTORY_MAX_READ_BYTES as i64))).ok()?;
    }
    let mut buf = Vec::new();
    file.take(GODOT_HISTORY_MAX_READ_BYTES).read_to_end(&mut buf).ok()?;
    let slice = if seeked {
        let nl = buf.iter().position(|&b| b == b'\n')?;
        &buf[nl + 1..]
    } else {
        &buf[..]
    };
    let content = String::from_utf8_lossy(slice);
    let day = now_local.format("%Y-%m-%d").to_string();
    let midnight = now_local.date_naive().and_hms_opt(0, 0, 0)?;
    let day_start = midnight
        .and_local_timezone(chrono::Local)
        .earliest()
        .map(|dt| dt.timestamp() as f64)?;
    let day_end = now_local
        .date_naive()
        .succ_opt()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|dt| dt.and_local_timezone(chrono::Local).earliest())
        .map(|dt| dt.timestamp() as f64)
        .filter(|&end| end > day_start)
        .unwrap_or(day_start + 86_400.0);
    parse_godot_today_jsonl_window(&content, day_start, day_end, &day)
}

pub fn read_godot_today_summary() -> Option<GodotDailySummary> {
    let path = if let Ok(raw) = std::env::var("ZGS_GODOT_HISTORY_PATH") {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else if matches!(trimmed.to_ascii_lowercase().as_str(), "off" | "none" | "0") {
            return None;
        } else {
            Some(std::path::PathBuf::from(trimmed))
        }
    } else {
        None
    }
    .or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .map(|p| p.join("ZeroGodotReview").join("history.jsonl"))
    })?;
    read_godot_today_summary_from_path(&path, chrono::Local::now())
}

pub fn read_local_godot_admission() -> Option<GodotAdmissionOverview> {
    match read_local_godot_admission_default_outcome() {
        GodotReadOutcome::Snapshot(ov) => Some(ov),
        GodotReadOutcome::Absent | GodotReadOutcome::Contended => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouterDayBucket {
    pub date: String,
    pub total: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub dispatched_count: i64,
    pub measured_count: i64,
    pub occupied_seconds: f64,
    pub execution_seconds: f64,
    pub cleanup_seconds: f64,
    pub editor_active_seconds: f64,
    pub router_overhead_seconds: f64,
    pub non_editor_script_seconds: f64,
    pub unmeasured_seconds: f64,
    pub zero_editor_script_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouterDurationSummary {
    pub scope: String, // "today" | "all"
    pub date: Option<String>,
    pub active_days: usize,
    pub total: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub dispatched_count: i64,
    pub measured_count: i64,
    pub occupied_seconds: f64,
    pub avg_occupied_seconds: Option<f64>,
    pub editor_active_seconds: f64,
    pub cleanup_seconds: f64,
    pub other_seconds: f64,
    pub unmeasured_seconds: f64,
    pub zero_editor_script_count: i64,
}

impl RouterDurationSummary {
    pub fn from_days(days: &[RouterDayBucket], scope: &str, today_date: &str) -> Self {
        let is_today = scope.eq_ignore_ascii_case("today");
        let mut acc = RouterDayBucket::default();
        let mut active_days = 0usize;
        for d in days {
            if is_today && d.date != today_date {
                continue;
            }
            if d.total > 0 || d.occupied_seconds > 0.0 {
                active_days += 1;
            }
            acc.merge_from(d);
        }
        let occupied = acc.occupied_seconds.max(0.0);
        let overhead = acc.router_overhead_seconds.max(0.0);
        let cleanup = acc.cleanup_seconds.clamp(0.0, overhead);
        let other = (overhead - cleanup).max(0.0) + acc.non_editor_script_seconds.max(0.0);
        let editor = acc.editor_active_seconds.max(0.0);
        let known = editor + cleanup + other;
        let unmeasured = acc
            .unmeasured_seconds
            .max(0.0)
            .max((occupied - known).max(0.0));
        let avg = if acc.dispatched_count > 0 && occupied > 0.0 {
            Some(occupied / acc.dispatched_count as f64)
        } else {
            None
        };
        Self {
            scope: if is_today { "today".into() } else { "all".into() },
            date: is_today.then(|| today_date.to_string()),
            active_days,
            total: acc.total,
            completed: acc.completed,
            failed: acc.failed,
            cancelled: acc.cancelled,
            dispatched_count: acc.dispatched_count,
            measured_count: acc.measured_count,
            occupied_seconds: occupied,
            avg_occupied_seconds: avg,
            editor_active_seconds: editor,
            cleanup_seconds: cleanup,
            other_seconds: other,
            unmeasured_seconds: unmeasured,
            zero_editor_script_count: acc.zero_editor_script_count,
        }
    }
}

impl RouterDayBucket {
    pub fn to_api_json(&self) -> Value {
        serde_json::json!({
            "date": self.date,
            "total": self.total,
            "counts": {
                "completed": self.completed,
                "failed": self.failed,
                "cancelled": self.cancelled,
                "pending": 0
            },
            "durations": {
                "dispatchedCount": self.dispatched_count,
                "measuredCount": self.measured_count,
                "occupiedSeconds": self.occupied_seconds,
                "executionSeconds": self.execution_seconds,
                "cleanupSeconds": self.cleanup_seconds,
                "editorActiveSeconds": self.editor_active_seconds,
                "routerOverheadSeconds": self.router_overhead_seconds,
                "nonEditorScriptSeconds": self.non_editor_script_seconds,
                "unmeasuredSeconds": self.unmeasured_seconds,
                "zeroEditorScriptCount": self.zero_editor_script_count
            }
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let date = v.get("date").and_then(|x| x.as_str())?.trim();
        if date.is_empty() {
            return None;
        }
        let counts = v.get("counts").filter(|x| x.is_object()).or(Some(v));
        let dur = v.get("durations").filter(|x| x.is_object()).or(Some(v));
        let num = |obj: Option<&Value>, k: &str| -> f64 {
            obj.and_then(|o| o.get(k))
                .and_then(|x| x.as_f64())
                .filter(|f| f.is_finite() && *f >= 0.0)
                .unwrap_or(0.0)
        };
        let int = |obj: Option<&Value>, k: &str| -> i64 {
            obj.and_then(|o| o.get(k))
                .and_then(|x| x.as_i64())
                .unwrap_or(0)
                .max(0)
        };
        Some(Self {
            date: date.to_string(),
            total: v.get("total").and_then(|x| x.as_i64()).unwrap_or(0).max(0),
            completed: int(counts, "completed"),
            failed: int(counts, "failed"),
            cancelled: int(counts, "cancelled"),
            dispatched_count: int(dur, "dispatchedCount"),
            measured_count: int(dur, "measuredCount"),
            occupied_seconds: num(dur, "occupiedSeconds"),
            execution_seconds: num(dur, "executionSeconds"),
            cleanup_seconds: num(dur, "cleanupSeconds"),
            editor_active_seconds: num(dur, "editorActiveSeconds"),
            router_overhead_seconds: num(dur, "routerOverheadSeconds"),
            non_editor_script_seconds: num(dur, "nonEditorScriptSeconds"),
            unmeasured_seconds: num(dur, "unmeasuredSeconds"),
            zero_editor_script_count: int(dur, "zeroEditorScriptCount"),
        })
    }

    pub fn merge_from(&mut self, other: &Self) {
        self.total += other.total;
        self.completed += other.completed;
        self.failed += other.failed;
        self.cancelled += other.cancelled;
        self.dispatched_count += other.dispatched_count;
        self.measured_count += other.measured_count;
        self.occupied_seconds += other.occupied_seconds;
        self.execution_seconds += other.execution_seconds;
        self.cleanup_seconds += other.cleanup_seconds;
        self.editor_active_seconds += other.editor_active_seconds;
        self.router_overhead_seconds += other.router_overhead_seconds;
        self.non_editor_script_seconds += other.non_editor_script_seconds;
        self.unmeasured_seconds += other.unmeasured_seconds;
        self.zero_editor_script_count += other.zero_editor_script_count;
    }
}

/// Extract `days` duration buckets from a `/api/verify/history` or `/api/history` response.
pub fn parse_history_days(payload: &Value) -> Vec<RouterDayBucket> {
    payload
        .get("days")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(RouterDayBucket::from_json).collect())
        .unwrap_or_default()
}

/// Merge disjoint per-day duration buckets (e.g., Verify Pool + Direct Core projects),
/// sorted newest date first.
pub fn merge_history_days(sources: &[Vec<RouterDayBucket>]) -> Vec<RouterDayBucket> {
    let mut by_date: BTreeMap<String, RouterDayBucket> = BTreeMap::new();
    for src in sources {
        for d in src {
            let entry = by_date.entry(d.date.clone()).or_insert_with(|| RouterDayBucket {
                date: d.date.clone(),
                ..Default::default()
            });
            entry.merge_from(d);
        }
    }
    by_date.into_values().rev().collect()
}

/// Extract the repository prefix from a `repoBranchKey` (e.g. `"ZGSProject_5:/main/foo"` -> `"ZGSProject_5"`).
pub fn repo_prefix_from_branch_key(repo_branch_key: &str) -> Option<&str> {
    let trimmed = repo_branch_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let prefix = match trimmed.find(':') {
        Some(0) => return None,
        Some(idx) => trimmed[..idx].trim(),
        None => trimmed,
    };
    (!prefix.is_empty()).then_some(prefix)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ComputeNodeQuota {
    pub host_id: String,
    pub host_label: String,
    pub limit: i64,
    pub capacity: i64,
    pub busy: i64,
    pub clean: i64,
    pub checkin_slots: i64,
    pub total_slots: i64,
    pub reason_code: String,
    pub reason_zh: String,
    pub reason_en: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ComputeAdmissionSummary {
    pub source: String,
    pub engine: String,
    pub mode: String,
    pub fresh: bool,
    pub warm_only: bool,
    pub draining: bool,
    pub rollout_paused: bool,
    pub in_flight: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_limit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(default)]
    pub nodes: Vec<ComputeNodeQuota>,
    #[serde(default)]
    pub summary_zh: String,
    #[serde(default)]
    pub summary_en: String,
}

impl ComputeAdmissionSummary {
    pub fn summary(&self, zh: bool) -> &str {
        if zh { &self.summary_zh } else { &self.summary_en }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BlockedSubmissionsSummary {
    pub count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_at: Option<f64>,
    #[serde(default)]
    pub by_reason: BTreeMap<String, i64>,
    #[serde(default)]
    pub slot_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouterOverview {
    pub available: bool,
    #[serde(default)]
    pub stale: bool,
    pub instance_id: String,
    pub observed_at: Option<DateTime<Utc>>,
    pub state: String, // "running" | "queued" | "cleanup" | "idle" | "unavailable"
    #[serde(default)]
    pub attention: bool,
    pub queued_count: i64,
    pub verify_queued_count: i64,
    pub running_count: i64,
    #[serde(default)]
    pub verify_blocked_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_admission: Option<ComputeAdmissionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub godot_admission: Option<GodotAdmissionOverview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub godot_today: Option<GodotDailySummary>,
    #[serde(skip)]
    pub godot_contended: bool,
    pub projects: Vec<Value>,
    pub active_views: Vec<Value>,
    #[serde(default)]
    pub direct_queued: Vec<Value>,
    pub verify_overview: Option<Value>,
    #[serde(default)]
    pub history_days: Vec<RouterDayBucket>,
    pub error: Option<String>,
}

/// Extract active direct-core request metadata from an `api/view?project=<key>` payload.
/// Live Direct Core places active job fields (`requestId`, `task`, `headline`, `startedAt`, `editorWindow`)
/// at the top level of the view object, while older versions nested them under `current`.
pub fn direct_view_active_request(view: &Value) -> Option<&Value> {
    if let Some(cur) = view.get("current").filter(|c| c.is_object()) {
        return Some(cur);
    }
    let has_req = view
        .get("requestId")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    let has_busy_state = view
        .get("state")
        .and_then(|v| v.as_str())
        .is_some_and(|s| matches!(s, "running" | "busy" | "cleanup" | "stopping"));
    if has_req || has_busy_state {
        Some(view)
    } else {
        None
    }
}

/// Format a v6 `hostId` into a compact, unambiguous operator label.
pub fn format_host_label(host_id: &str) -> String {
    let trimmed = host_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let low = trimmed.to_ascii_lowercase();
    if low == "local" || low == "localhost" {
        return "9950".into();
    }
    if low == "zgs-dev-macos-01" || low.contains("macos") || low.contains("m5") {
        return "M5".into();
    }
    let no_domain = trimmed.split('.').next().unwrap_or(trimmed);
    let stripped = no_domain
        .strip_prefix("zgs-dev-")
        .or_else(|| no_domain.strip_prefix("zgs-"))
        .filter(|s| !s.is_empty())
        .unwrap_or(no_domain);
    let chars: Vec<char> = stripped.chars().collect();
    if chars.len() <= 14 {
        stripped.to_string()
    } else {
        chars[..14].iter().collect()
    }
}

/// Infer a short host label from a slot ID when a history row omits `hostId`.
pub fn infer_host_label_from_slot(slot_id: &str) -> Option<String> {
    let trimmed = slot_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("_m5_")
        || low.contains("-m5-")
        || low.ends_with("_m5")
        || low.ends_with("-m5")
        || low.starts_with("m5_")
        || low.starts_with("m5-")
    {
        return Some("M5".into());
    }
    if low.starts_with("pob_gui")
        || low.starts_with("pob_headless")
        || low.starts_with("p5_headless")
        || low.starts_with("p5_gui")
        || low.starts_with("p5_")
        || low.starts_with("ze_host")
        || low.starts_with("local_")
    {
        return Some("9950".into());
    }
    None
}

/// Whether a slot's `capabilities` array includes `"checkin"`.
pub fn slot_has_checkin(slot: &Value) -> Option<bool> {
    slot.get("capabilities")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().any(|c| c.as_str() == Some("checkin")))
}

/// Compact revision label (`cs21188` from `loadedChangeset`, or short `loadedRev` SHA/cs).
pub fn format_slot_revision(slot: &Value) -> Option<String> {
    if let Some(cs) = slot.get("loadedChangeset").and_then(Value::as_i64).filter(|&n| n > 0) {
        return Some(format!("cs{cs}"));
    }
    let raw = slot.get("loadedRev").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
    if let Some(rest) = raw.strip_prefix("cs:").or_else(|| raw.strip_prefix("CS:")) {
        let rest = rest.trim();
        if !rest.is_empty() {
            return Some(format!("cs{rest}"));
        }
    }
    if raw.len() >= 10 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(raw[..7].to_string());
    }
    Some(raw.chars().take(12).collect())
}

/// Detect generic slot labels (e.g. `"POB 无头"`) that obscure concrete slot IDs like `POB_M5_Verify_03`.
pub fn is_generic_slot_label(label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "pob 无头" | "pob headless" | "无头" | "headless" | "验证槽位" | "verify slot"
    )
}

/// Prefer concrete `slotId` whenever `displayLabel` is absent, generic, or duplicated across slots.
pub fn resolve_slot_display_name(slot: &Value, all_slots: &[Value]) -> String {
    let slot_id = slot.get("slotId").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let display = slot
        .get("displayLabel")
        .or_else(|| slot.get("slotLabel"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if display.is_empty() {
        return slot_id.to_string();
    }
    if !slot_id.is_empty() {
        if is_generic_slot_label(display) {
            return slot_id.to_string();
        }
        let dup_count = all_slots
            .iter()
            .filter(|s| {
                s.get("displayLabel")
                    .or_else(|| s.get("slotLabel"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    == Some(display)
            })
            .count();
        if dup_count > 1 {
            return slot_id.to_string();
        }
    }
    display.to_string()
}

pub fn is_blocked_submission(row: &Value) -> bool {
    row.is_object() && row["phase"].as_str() == Some("blocked_needs_operator")
}

pub fn is_live_submission(row: &Value) -> bool {
    row.is_object()
        && row["finishedAt"].is_null()
        && row["outcome"].is_null()
        && !matches!(
            row["phase"].as_str(),
            Some(
                "queued"
                    | "blocked_needs_operator"
                    | "completed"
                    | "failed_reclaimed"
                    | "failed"
                    | "cancelled"
                    | "superseded"
            )
        )
}

pub fn summarize_blocked_submissions(active: &[Value]) -> BlockedSubmissionsSummary {
    let mut summary = BlockedSubmissionsSummary::default();
    let mut seen_slots = std::collections::BTreeSet::new();
    for row in active.iter().filter(|r| is_blocked_submission(r)) {
        summary.count += 1;
        let ts = timestamp(&row["updatedAt"])
            .or_else(|| timestamp(&row["startedAt"]))
            .or_else(|| timestamp(&row["createdAt"]));
        if let Some(t) = ts {
            summary.oldest_at = Some(summary.oldest_at.map_or(t, |cur| cur.min(t)));
            summary.newest_at = Some(summary.newest_at.map_or(t, |cur| cur.max(t)));
        }
        let reason = row
            .get("reasonCode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("needs_operator");
        *summary.by_reason.entry(reason.to_string()).or_insert(0) += 1;
        if let Some(sid) = row
            .get("slotId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            seen_slots.insert(sid.to_string());
        }
    }
    summary.slot_ids = seen_slots.into_iter().collect();
    summary
}

pub fn verify_blocked_count(v: &Value) -> i64 {
    if let Some(arr) = v.get("active").and_then(Value::as_array) {
        return arr.iter().filter(|r| is_blocked_submission(r)).count() as i64;
    }
    v.get("blockedSummary")
        .and_then(|b| b.get("count"))
        .and_then(Value::as_i64)
        .or_else(|| v.get("counts").and_then(|c| c.get("blocked")).and_then(Value::as_i64))
        .unwrap_or(0)
}

fn translate_admission_reason(raw: &str) -> (String, String, String) {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low.contains("mem") || low.contains("ram") || low.contains("commit") || low.contains("oom") {
        ("memory_limited".into(), "内存受限".into(), "mem limited".into())
    } else if low.contains("cpu") {
        ("cpu_limited".into(), "CPU 受限".into(), "CPU limited".into())
    } else if low.contains("warm") {
        ("warm_only".into(), "仅热槽".into(), "warm only".into())
    } else if low.contains("drain") {
        ("draining".into(), "排空中".into(), "draining".into())
    } else if low.contains("pause") || low.contains("rollout") {
        ("rollout_paused".into(), "发布暂停".into(), "paused".into())
    } else if low.contains("stale") || low.contains("expir") {
        ("plan_stale".into(), "计划过期".into(), "plan stale".into())
    } else if low.contains("offline") || low.contains("disconnect") || low.contains("unreach") {
        ("offline".into(), "离线".into(), "offline".into())
    } else if matches!(low.as_str(), "" | "ok" | "ready" | "normal" | "dispatchable" | "available") {
        ("dispatchable".into(), "可派单".into(), "ready".into())
    } else if low.contains("throttl") || low.contains("zero") || low.contains("limit") || low.contains("block") {
        ("quota_zero".into(), "暂停派单".into(), "throttled".into())
    } else {
        (trimmed.to_string(), trimmed.to_string(), trimmed.to_string())
    }
}

/// Build a structured v6 Compute Admission & per-host node quota summary from `/api/health` and `/api/verify/overview`.
pub fn build_compute_admission(
    health: Option<&Value>,
    overview: &Value,
    source: &str,
) -> Option<ComputeAdmissionSummary> {
    let compute = health.and_then(|h| h.get("compute")).filter(|v| v.is_object());
    let adm = health
        .and_then(|h| h.get("admission"))
        .or_else(|| overview.get("admission"))
        .filter(|v| v.is_object());
    let slots = overview
        .get("slots")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has_slot_hosts = slots
        .iter()
        .any(|s| s.get("hostId").and_then(Value::as_str).is_some_and(|h| !h.trim().is_empty()));
    if health.is_none() && compute.is_none() && adm.is_none() && !has_slot_hosts {
        return None;
    }

    let engine = health
        .and_then(|h| h.get("engine"))
        .or_else(|| overview.get("engine"))
        .and_then(Value::as_str)
        .unwrap_or(if source == "v6-direct" { "v6-rust" } else { "direct-core" })
        .to_string();
    let mode = compute
        .and_then(|c| c.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("standalone")
        .to_string();
    let fresh = compute
        .and_then(|c| c.get("fresh"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| mode == "standalone" || health.is_none());
    let warm_only = compute
        .and_then(|c| c.get("warmOnly"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let draining = health
        .and_then(|h| h.get("draining"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rollout_paused = health
        .and_then(|h| h.get("rolloutPaused"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let in_flight = health
        .and_then(|h| h.get("inFlight"))
        .and_then(Value::as_i64)
        .unwrap_or_else(|| verify_running_count(overview));
    let revision = compute
        .and_then(|c| c.get("revision"))
        .or_else(|| compute.and_then(|c| c.get("target")).and_then(|t| t.get("commit")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let target_seq = compute
        .and_then(|c| {
            c.get("targetSeq")
                .or_else(|| c.get("target").and_then(|t| t.get("release_seq")))
                .or_else(|| c.get("target").and_then(|t| t.get("releaseSeq")))
        })
        .and_then(Value::as_i64);
    let local_limit = adm.and_then(|a| a.get("limit")).and_then(Value::as_i64);
    let pressure = adm
        .and_then(|a| a.get("pressure"))
        .and_then(Value::as_str)
        .map(String::from);
    let available_mb = adm
        .and_then(|a| a.get("availableMb"))
        .or_else(|| health.and_then(|h| h.get("telemetry")).and_then(|t| t.get("availableRamMb")))
        .and_then(Value::as_f64);
    let commit_headroom_mb = adm
        .and_then(|a| a.get("commitHeadroomMb"))
        .or_else(|| health.and_then(|h| h.get("telemetry")).and_then(|t| t.get("commitHeadroomMb")))
        .and_then(Value::as_f64);
    let start_budget_mb = adm.and_then(|a| a.get("startBudgetMb")).and_then(Value::as_f64);
    let cpu_percent = adm.and_then(|a| a.get("cpuPercent")).and_then(Value::as_f64);

    #[derive(Default)]
    struct SlotAgg {
        total: i64,
        online: i64,
        busy: i64,
        clean: i64,
        checkin: i64,
    }
    let mut by_host: BTreeMap<String, SlotAgg> = BTreeMap::new();
    for s in slots {
        let Some(hid) = s
            .get("hostId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|x| !x.is_empty())
        else {
            continue;
        };
        let agg = by_host.entry(hid.to_string()).or_default();
        agg.total += 1;
        let st = s.get("state").and_then(Value::as_str).unwrap_or("");
        if st != "offline" {
            agg.online += 1;
        }
        if s.get("currentLease").is_some_and(Value::is_object)
            || matches!(st, "leased" | "running" | "verifying" | "busy")
        {
            agg.busy += 1;
        } else if matches!(st, "clean" | "idle") {
            agg.clean += 1;
        }
        if slot_has_checkin(s) == Some(true) {
            agg.checkin += 1;
        }
    }

    #[derive(Default)]
    struct ExplicitNode {
        limit: Option<i64>,
        capacity: Option<i64>,
        reason: Option<String>,
    }
    let mut explicit_nodes: BTreeMap<String, ExplicitNode> = BTreeMap::new();
    if let Some(limits) = compute.and_then(|c| c.get("limits")).and_then(Value::as_object) {
        for (host, val) in limits {
            if let Some(lim) = val.as_i64() {
                explicit_nodes.entry(host.clone()).or_default().limit = Some(lim.max(0));
            }
        }
    }
    let parse_node_obj = |obj: &serde_json::Map<String, Value>| -> ExplicitNode {
        let limit = obj
            .get("limit")
            .or_else(|| obj.get("admitted"))
            .or_else(|| obj.get("quota"))
            .and_then(Value::as_i64)
            .map(|n| n.max(0));
        let capacity = obj
            .get("capacity")
            .or_else(|| obj.get("maxLimit"))
            .or_else(|| obj.get("max"))
            .or_else(|| obj.get("slotCap"))
            .or_else(|| obj.get("slots"))
            .and_then(Value::as_i64)
            .map(|n| n.max(0));
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                obj.get("reasons")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.iter().find_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty())))
                    .map(String::from)
            });
        ExplicitNode { limit, capacity, reason }
    };
    if let Some(nodes_val) = compute
        .and_then(|c| c.get("nodes"))
        .or_else(|| health.and_then(|h| h.get("nodes")))
    {
        if let Some(map) = nodes_val.as_object() {
            for (host, v) in map {
                if let Some(obj) = v.as_object() {
                    let parsed = parse_node_obj(obj);
                    let entry = explicit_nodes.entry(host.clone()).or_default();
                    if parsed.limit.is_some() {
                        entry.limit = parsed.limit;
                    }
                    if parsed.capacity.is_some() {
                        entry.capacity = parsed.capacity;
                    }
                    if parsed.reason.is_some() {
                        entry.reason = parsed.reason;
                    }
                }
            }
        } else if let Some(arr) = nodes_val.as_array() {
            for item in arr {
                let Some(obj) = item.as_object() else { continue };
                let Some(host) = obj
                    .get("hostId")
                    .or_else(|| obj.get("host"))
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let parsed = parse_node_obj(obj);
                let entry = explicit_nodes.entry(host.to_string()).or_default();
                if parsed.limit.is_some() {
                    entry.limit = parsed.limit;
                }
                if parsed.capacity.is_some() {
                    entry.capacity = parsed.capacity;
                }
                if parsed.reason.is_some() {
                    entry.reason = parsed.reason;
                }
            }
        }
    }

    let mut host_ids: Vec<String> = by_host
        .keys()
        .chain(explicit_nodes.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    host_ids.sort_by(|a, b| {
        let rank = |h: &str| {
            let low = h.to_ascii_lowercase();
            if low == "local" || low == "localhost" {
                0u8
            } else if low == "zgs-dev-macos-01" || low.contains("macos") || low.contains("m5") {
                1u8
            } else {
                2u8
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
    });

    let mut nodes = Vec::with_capacity(host_ids.len());
    for host_id in host_ids {
        let agg = by_host.get(&host_id);
        let exp = explicit_nodes.get(&host_id);
        let is_local = host_id.eq_ignore_ascii_case("local") || host_id.eq_ignore_ascii_case("localhost");
        let total_slots = agg.map_or(0, |a| a.total);
        let online_slots = agg.map_or(0, |a| a.online);
        let limit = exp
            .and_then(|e| e.limit)
            .or(if is_local { local_limit } else { None })
            .unwrap_or(online_slots)
            .max(0);
        let capacity = exp
            .and_then(|e| e.capacity)
            .unwrap_or_else(|| {
                let slot_cap = if online_slots > 0 { online_slots } else { total_slots };
                slot_cap.max(limit)
            })
            .max(limit);
        let (reason_code, reason_zh, reason_en) = if let Some(raw) = exp.and_then(|e| e.reason.as_deref()) {
            translate_admission_reason(raw)
        } else if draining {
            ("draining".into(), "排空中".into(), "draining".into())
        } else if rollout_paused {
            ("rollout_paused".into(), "发布暂停".into(), "paused".into())
        } else if mode == "managed" && !fresh {
            ("plan_stale".into(), "计划过期".into(), "plan stale".into())
        } else if limit == 0 {
            if total_slots > 0 && online_slots == 0 {
                ("offline".into(), "离线".into(), "offline".into())
            } else if is_local {
                let mem_pressure = pressure
                    .as_deref()
                    .is_some_and(|p| {
                        let pl = p.to_ascii_lowercase();
                        pl != "normal" && (pl.contains("mem") || pl.contains("ram") || pl.contains("high") || pl.contains("crit"))
                    })
                    || available_mb.is_some_and(|m| m < 16384.0)
                    || commit_headroom_mb.is_some_and(|m| m < 20480.0)
                    || start_budget_mb.is_some_and(|m| m <= 8192.0);
                if mem_pressure {
                    ("memory_limited".into(), "内存受限".into(), "mem limited".into())
                } else if cpu_percent.is_some_and(|c| c >= 85.0) {
                    ("cpu_limited".into(), "CPU 受限".into(), "CPU limited".into())
                } else if warm_only {
                    ("warm_only".into(), "仅热槽".into(), "warm only".into())
                } else {
                    ("quota_zero".into(), "暂停派单".into(), "throttled".into())
                }
            } else {
                ("quota_zero".into(), "暂停派单".into(), "throttled".into())
            }
        } else if is_local && warm_only {
            ("warm_only".into(), "仅热槽".into(), "warm only".into())
        } else {
            ("dispatchable".into(), "可派单".into(), "ready".into())
        };
        nodes.push(ComputeNodeQuota {
            host_label: format_host_label(&host_id),
            host_id,
            limit,
            capacity,
            busy: agg.map_or(0, |a| a.busy),
            clean: agg.map_or(0, |a| a.clean),
            checkin_slots: agg.map_or(0, |a| a.checkin),
            total_slots,
            reason_code,
            reason_zh,
            reason_en,
        });
    }

    let summary_zh = nodes
        .iter()
        .map(|n| format!("{} {}/{} {}", n.host_label, n.limit, n.capacity, n.reason_zh))
        .collect::<Vec<_>>()
        .join(" · ");
    let summary_en = nodes
        .iter()
        .map(|n| format!("{} {}/{} {}", n.host_label, n.limit, n.capacity, n.reason_en))
        .collect::<Vec<_>>()
        .join(" · ");

    Some(ComputeAdmissionSummary {
        source: source.to_string(),
        engine,
        mode,
        fresh,
        warm_only,
        draining,
        rollout_paused,
        in_flight,
        revision,
        target_seq,
        local_limit,
        pressure,
        available_mb,
        cpu_percent,
        nodes,
        summary_zh,
        summary_en,
    })
}

/// Derive compact per-day occupation buckets from verify history items when an endpoint omits `days`.
pub fn derive_history_days_from_items(items: &[Value]) -> Vec<RouterDayBucket> {
    let mut by_date: BTreeMap<String, RouterDayBucket> = BTreeMap::new();
    for item in items {
        let date = item
            .get("createdLocal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| {
                s.is_char_boundary(10)
                    && s.as_bytes().get(4) == Some(&b'-')
                    && s.as_bytes().get(7) == Some(&b'-')
            })
            .map(|s| s[..10].to_string())
            .or_else(|| {
                timestamp(&item["createdAt"])
                    .or_else(|| timestamp(&item["finishedAt"]))
                    .and_then(|sec| DateTime::from_timestamp(sec as i64, 0))
                    .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
            });
        let Some(date) = date else { continue };
        let entry = by_date.entry(date.clone()).or_insert_with(|| RouterDayBucket {
            date,
            ..Default::default()
        });
        entry.total += 1;
        let outcome = item
            .get("outcome")
            .or_else(|| item.get("phase"))
            .or_else(|| item.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match outcome {
            "completed" | "success" => entry.completed += 1,
            "failed" | "failed_reclaimed" | "error" => entry.failed += 1,
            "cancelled" | "canceled" | "superseded" => entry.cancelled += 1,
            _ => {}
        }
        let num = |k: &str| {
            item.get(k)
                .and_then(Value::as_f64)
                .filter(|f| f.is_finite() && *f >= 0.0)
                .unwrap_or(0.0)
        };
        let exec = num("executionSeconds");
        let occ = num("occupiedSeconds").max(exec);
        if occ > 0.0 {
            entry.dispatched_count += 1;
            entry.occupied_seconds += occ;
            entry.execution_seconds += exec.max(occ);
            entry.unmeasured_seconds += occ;
        }
    }
    by_date.into_values().rev().collect()
}

/// Verify snapshots contain both live submissions and older cases awaiting review.
/// Project clocks once for the native preview, management panel and read-only CLI.
/// Keep the raw records (including unresolved cases) available for diagnostics.
pub fn stamp_verify_clocks(overview: &mut Value, now: f64) {
    let Some(obj) = overview.as_object_mut() else { return };
    let mut slot_host_map: BTreeMap<String, String> = BTreeMap::new();
    if let Some(mut slots) = obj.remove("slots") {
        let active = obj
            .get("active")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let slots_snapshot = slots.as_array().cloned().unwrap_or_default();
        for slot in slots.as_array_mut().into_iter().flatten().filter(|s| s.is_object()) {
            slot["currentLease"] = current_lease(slot, active, now).unwrap_or(Value::Null);
            let sid = slot["slotId"].as_str().map(str::trim).unwrap_or("").to_string();
            let host_label = slot["hostId"]
                .as_str()
                .map(format_host_label)
                .filter(|s| !s.is_empty())
                .or_else(|| infer_host_label_from_slot(&sid));
            if let Some(hl) = host_label {
                if !sid.is_empty() {
                    slot_host_map.insert(sid.clone(), hl.clone());
                }
                slot["hostLabel"] = Value::String(hl);
            }
            if let Some(can_checkin) = slot_has_checkin(slot) {
                slot["canCheckin"] = Value::Bool(can_checkin);
            }
            if let Some(rev) = format_slot_revision(slot) {
                slot["revisionLabel"] = Value::String(rev);
            }
            if !sid.is_empty() {
                let resolved = resolve_slot_display_name(slot, &slots_snapshot);
                if !resolved.is_empty() {
                    slot["slotDisplayName"] = Value::String(resolved);
                }
            }
        }
        obj.insert("slots".into(), slots);
    }
    if let Some(active) = obj.get("active").and_then(Value::as_array) {
        let live_active: Vec<Value> = active
            .iter()
            .enumerate()
            .filter(|(_, a)| is_live_submission(a))
            .map(|(idx, a)| {
                let mut item = a.clone();
                if let Some(m) = item.as_object_mut() {
                    m.insert("activeIndex".into(), Value::from(idx));
                    if let Some(sid) = m.get("slotId").and_then(Value::as_str)
                        && let Some(hl) = slot_host_map
                            .get(sid)
                            .cloned()
                            .or_else(|| infer_host_label_from_slot(sid))
                    {
                        m.entry("hostLabel").or_insert_with(|| Value::String(hl));
                    }
                }
                item
            })
            .collect();
        let blocked = summarize_blocked_submissions(active);
        obj.insert("liveActive".into(), Value::Array(live_active));
        if let Ok(bs) = serde_json::to_value(blocked) {
            obj.insert("blockedSummary".into(), bs);
        }
    }
    if let Some(queue) = obj.get_mut("queued").and_then(Value::as_array_mut) {
        for row in queue.iter_mut().filter(|row| row.is_object()) {
            let from = queue_since(row);
            row["queueSince"] = serde_json::json!(from);
            row["queueSeconds"] = serde_json::json!(from.map(|t| (now - t).max(0.)));
        }
    }
}

/// Stamp clocks + slot/host/checkin identity + separated active/blocked summary + v6 Compute Admission.
pub fn enrich_verify_overview(
    overview: &mut Value,
    health: Option<&Value>,
    source: &str,
    now: f64,
) -> Option<ComputeAdmissionSummary> {
    stamp_verify_clocks(overview, now);
    let compute_admission = build_compute_admission(health, overview, source);
    if let Some(obj) = overview.as_object_mut() {
        obj.insert("verifySource".into(), Value::String(source.to_string()));
        if let Some(h) = health {
            obj.insert("health".into(), h.clone());
        }
        if let Some(ref ca) = compute_admission
            && let Ok(val) = serde_json::to_value(ca)
        {
            obj.insert("computeAdmission".into(), val);
        }
    }
    compute_admission
}

fn timestamp(v: &Value) -> Option<f64> {
    let seconds = match v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()) {
        Some(n) if n > 1e12 => n / 1000.,
        Some(n) => n,
        None => DateTime::parse_from_rfc3339(v.as_str()?.trim()).ok()?.timestamp_millis() as f64 / 1000.,
    };
    (seconds.is_finite() && seconds > 0.).then_some(seconds)
}

pub fn direct_started_at(row: &Value) -> Option<f64> {
    timestamp(&row["startedAt"]).or_else(|| timestamp(&row["leasedAt"]))
}

pub fn queue_since(row: &Value) -> Option<f64> {
    ["queuedAt", "createdAt", "submittedAt"].iter().find_map(|key| timestamp(&row[*key]))
}

fn current_lease(slot: &Value, active: &[Value], now: f64) -> Option<Value> {
    if !matches!(slot["state"].as_str(), Some("leased" | "running" | "verifying" | "busy")) {
        return None;
    }
    let sid = slot["slotId"].as_str().filter(|s| !s.trim().is_empty())?;
    let id = slot["leaseSubmissionId"].as_str().filter(|s| !s.trim().is_empty())?;
    // An active row is optional during claim/release. Never guess by slot name
    // or use an old attempt's start, the last heartbeat, or package affinity.
    let index = active.iter().position(|a| a["id"] == id && a["slotId"] == sid && is_live_submission(a));
    let job = index.map(|i| &active[i]);
    let since = timestamp(&slot["leasedAt"]).or_else(|| job.and_then(|a| timestamp(&a["startedAt"])));
    let waited = since.zip(job.and_then(queue_since)).and_then(|(start, queued)| (start >= queued).then_some(start - queued));
    Some(serde_json::json!({
        "submissionId": id, "activeIndex": index,
        "occupiedSince": since, "occupiedSeconds": since.map(|t| (now - t).max(0.)),
        "queueSeconds": waited,
    }))
}

pub fn verify_running_count(v: &Value) -> i64 {
    match v["slots"].as_array() {
        Some(slots) => slots.iter().filter(|s| s["currentLease"].is_object()).count() as i64,
        None => v["active"].as_array().into_iter().flatten().filter(|a| is_live_submission(a)).count() as i64,
    }
}

impl Default for RouterClient {
    fn default() -> Self {
        Self::with_urls(ROUTER_BASE_URL, VERIFY_V6_BASE_URL).with_local_godot(true)
    }
}

impl RouterClient {
    fn build_http() -> Client {
        Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new())
    }

    /// Single-endpoint client (Direct Core only, isolated for single-server tests).
    pub fn new(base_url: &str) -> Self {
        Self {
            http: Self::build_http(),
            base_url: base_url.trim_end_matches('/').to_string(),
            verify_base_url: None,
            include_local_godot: false,
        }
    }

    /// Dual-source client preferring `verify_v6_base_url` (`18762`) for Verify Pool with
    /// transparent fallback to `base_url` (`18761`) while keeping Direct Core projects intact.
    pub fn with_urls(base_url: &str, verify_v6_base_url: &str) -> Self {
        let base = base_url.trim_end_matches('/').to_string();
        let verify = verify_v6_base_url.trim_end_matches('/').to_string();
        Self {
            http: Self::build_http(),
            verify_base_url: (!verify.is_empty() && verify != base).then_some(verify),
            base_url: base,
            include_local_godot: false,
        }
    }

    pub fn with_local_godot(mut self, enabled: bool) -> Self {
        self.include_local_godot = enabled;
        self
    }

    async fn read_body_bounded(
        mut resp: reqwest::Response,
        max_bytes: usize,
        too_large_msg: &str,
    ) -> Result<Vec<u8>, String> {
        if let Some(len) = resp.content_length()
            && len > max_bytes as u64
        {
            return Err(too_large_msg.to_string());
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Router read failed: {e}"))?
        {
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(too_large_msg.to_string());
            }
            if out.try_reserve(chunk.len()).is_err() {
                return Err("Router allocation failed".into());
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    async fn get_json_from(&self, base: &str, route: &str) -> Result<Value, String> {
        let url = format!("{}/{}", base, route.trim_start_matches('/'));
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Router unavailable: {e}"))?;
        let status = resp.status();
        let bytes = Self::read_body_bounded(resp, 4 * 1024 * 1024, "Router response too large").await?;
        if !status.is_success() {
            let msg = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v.get("error").or_else(|| v.get("detail")).and_then(|x| x.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(msg);
        }
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Router JSON: {e}"))
    }

    pub async fn get_json(&self, route: &str) -> Result<Value, String> {
        self.get_json_from(&self.base_url, route).await
    }

    pub async fn read_projects(&self) -> Result<Vec<Value>, String> {
        let val = self.get_json("api/projects").await?;
        val.as_array()
            .cloned()
            .ok_or_else(|| "Invalid project catalog".into())
    }

    async fn read_v6_verify_snapshot(&self) -> Option<(Value, Option<Value>)> {
        let v6 = self.verify_base_url.as_deref()?;
        let (ov_res, health_res) = tokio::join!(
            self.get_json_from(v6, "api/verify/overview"),
            self.get_json_from(v6, "api/health"),
        );
        let ov = ov_res.ok()?;
        Some((ov, health_res.ok()))
    }

    pub async fn read_verify_overview(&self) -> Result<Value, String> {
        let now = Utc::now().timestamp_millis() as f64 / 1000.;
        if let Some((mut overview, health)) = self.read_v6_verify_snapshot().await {
            enrich_verify_overview(&mut overview, health.as_ref(), "v6-direct", now);
            return Ok(overview);
        }
        let mut overview = self.get_json("api/verify/overview").await?;
        let source = if self.verify_base_url.is_some() {
            "direct-core-fallback"
        } else {
            "direct-core"
        };
        enrich_verify_overview(&mut overview, None, source, now);
        Ok(overview)
    }

    /// Fetch compact per-day Unity Verify occupation summary (detailed history lives in Zero OS Compute Center).
    pub async fn fetch_history_days(&self, supports_verify: bool) -> Vec<RouterDayBucket> {
        if !supports_verify {
            return Vec::new();
        }
        let route = "api/verify/history?scope=all&day=all&category=all&outcome=all&query=&offset=0&limit=1";
        if let Ok(dc) = self.get_json(route).await {
            let days = parse_history_days(&dc);
            if !days.is_empty() {
                return days;
            }
        }
        if let Some(v6) = self.verify_base_url.as_deref()
            && let Ok(wide) = self.get_json_from(v6, "api/verify/history?offset=0&limit=100").await
        {
            let days = parse_history_days(&wide);
            if !days.is_empty() {
                return days;
            }
            let items = wide
                .get("items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            return derive_history_days_from_items(items);
        }
        Vec::new()
    }

    /// Poll a lightweight global Router overview (used every 2s for the taskbar badge and panel).
    /// Prefers v6 Verify Pool (`18762`) for Verify overview + health/compute admission, falls back
    /// transparently to Direct Core (`18761`), and observes local + M5 Godot admission SHM.
    pub async fn poll_overview(&self) -> RouterOverview {
        let now = Utc::now().timestamp_millis() as f64 / 1000.;
        let include_godot = self.include_local_godot;
        let (dc_health_res, v6_snap, godot_outcome) = tokio::join!(
            self.get_json("health"),
            async {
                if self.verify_base_url.is_some() {
                    self.read_v6_verify_snapshot().await
                } else {
                    None
                }
            },
            async move {
                if include_godot {
                    tokio::task::spawn_blocking(read_local_godot_admission_default_outcome)
                        .await
                        .unwrap_or(GodotReadOutcome::Contended)
                } else {
                    GodotReadOutcome::Absent
                }
            }
        );

        let dc_ok = dc_health_res.is_ok();
        let dc_err = dc_health_res.as_ref().err().cloned();
        let supports_verify_dc = dc_health_res
            .as_ref()
            .ok()
            .and_then(|h| h.get("capabilities"))
            .and_then(|c| c.as_array())
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("verify-overview")));

        let (projects_res, fallback_verify_res) = tokio::join!(
            async {
                if dc_ok {
                    self.read_projects().await
                } else {
                    Err(dc_err.clone().unwrap_or_else(|| "Direct Core unavailable".into()))
                }
            },
            async {
                if v6_snap.is_none() && dc_ok && supports_verify_dc {
                    self.get_json("api/verify/overview").await.ok()
                } else {
                    None
                }
            }
        );

        let mut verify_source: Option<String> = None;
        let mut compute_admission: Option<ComputeAdmissionSummary> = None;
        let verify_res: Option<Value> = if let Some((mut ov, health)) = v6_snap {
            compute_admission = enrich_verify_overview(&mut ov, health.as_ref(), "v6-direct", now);
            verify_source = Some("v6-direct".into());
            Some(ov)
        } else if let Some(mut ov) = fallback_verify_res {
            let src = if self.verify_base_url.is_some() {
                "direct-core-fallback"
            } else {
                "direct-core"
            };
            compute_admission = enrich_verify_overview(&mut ov, None, src, now);
            verify_source = Some(src.into());
            Some(ov)
        } else {
            None
        };

        let (godot_admission, godot_contended) = match godot_outcome {
            GodotReadOutcome::Snapshot(ov) => (Some(ov), false),
            GodotReadOutcome::Absent => {
                let idle = if include_godot {
                    resolved_godot_admission_scope().map(|scope| GodotAdmissionOverview {
                        available: false,
                        scope,
                        ..Default::default()
                    })
                } else {
                    None
                };
                (idle, false)
            }
            GodotReadOutcome::Contended => (None, true),
        };
        let godot_running = godot_admission.as_ref().map_or(0, |g| g.active_count as i64);
        let godot_queued = godot_admission.as_ref().map_or(0, |g| g.queued_count as i64);

        let (projects, dc_available) = match projects_res {
            Ok(p) => (p, true),
            Err(e) => {
                if verify_res.is_none() {
                    if godot_running > 0 || godot_queued > 0 {
                        let g_state = if godot_running > 0 { "running" } else { "queued" };
                        return RouterOverview {
                            available: true,
                            stale: false,
                            instance_id: format!(
                                "godot:{}",
                                godot_admission.as_ref().map_or("v1", |g| g.scope.as_str())
                            ),
                            observed_at: Some(Utc::now()),
                            state: g_state.into(),
                            queued_count: godot_queued,
                            running_count: godot_running,
                            godot_admission,
                            godot_contended: false,
                            ..Default::default()
                        };
                    }
                    return RouterOverview {
                        available: false,
                        instance_id: dc_health_res
                            .as_ref()
                            .ok()
                            .and_then(|h| h.get("instanceId"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        state: "unavailable".into(),
                        godot_admission,
                        godot_contended,
                        error: Some(e),
                        ..Default::default()
                    };
                }
                (Vec::new(), false)
            }
        };

        let instance_id = dc_health_res
            .as_ref()
            .ok()
            .and_then(|h| h.get("instanceId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                verify_res
                    .as_ref()
                    .and_then(|v| {
                        v.get("health")
                            .and_then(|h| h.get("portableStateKey"))
                            .and_then(Value::as_str)
                            .map(|k| format!("v6:{}", k.chars().take(12).collect::<String>()))
                            .or_else(|| v.get("daemonPid").and_then(Value::as_i64).map(|p| format!("v6:{p}")))
                    })
                    .unwrap_or_default()
            });

        let partial = dc_available && supports_verify_dc && verify_res.is_none();
        let verify_queued = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("queued"))
            .and_then(|q| q.as_i64())
            .unwrap_or_else(|| {
                verify_res
                    .as_ref()
                    .and_then(|v| v.get("queued"))
                    .and_then(Value::as_array)
                    .map_or(0, |a| a.len() as i64)
            });
        let verify_running = verify_res.as_ref().map_or(0, verify_running_count);
        let verify_blocked = verify_res.as_ref().map_or(0, verify_blocked_count);
        let mut verify_cleanup_slots = 0;
        let mut verify_attention_slots = 0;
        if let Some(slots) = verify_res.as_ref().and_then(|v| v["slots"].as_array()) {
            for slot in slots {
                match slot["state"].as_str() {
                    Some("cleanup" | "reclaiming" | "recovering") => verify_cleanup_slots += 1,
                    Some("dirty_blocked" | "offline") => verify_attention_slots += 1,
                    _ => {}
                }
            }
        }
        let blocked_cnt = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("blockedSlots"))
            .and_then(|q| q.as_i64())
            .unwrap_or(0);
        let primary_alerts = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("primaryAlerts"))
            .and_then(|q| q.as_i64())
            .unwrap_or(0);
        let compute_attention = compute_admission.as_ref().is_some_and(|ca| {
            ca.draining || ca.rollout_paused || (ca.mode == "managed" && !ca.fresh)
        });
        let attention = verify_attention_slots > 0
            || blocked_cnt > 0
            || primary_alerts > 0
            || compute_attention;

        let total_queued = verify_queued + godot_queued;
        let total_running = verify_running + godot_running;
        let state = if total_running > 0 {
            "running"
        } else if verify_cleanup_slots > 0 {
            "cleanup"
        } else if total_queued > 0 {
            "queued"
        } else {
            "idle"
        };

        RouterOverview {
            available: true,
            stale: partial,
            instance_id,
            observed_at: Some(Utc::now()),
            state: if partial { "unknown".into() } else { state.into() },
            attention: attention || partial,
            queued_count: total_queued,
            verify_queued_count: verify_queued,
            running_count: total_running,
            verify_blocked_count: verify_blocked,
            verify_source,
            compute_admission,
            godot_admission,
            godot_today: None,
            godot_contended,
            projects,
            active_views: Vec::new(),
            direct_queued: Vec::new(),
            verify_overview: verify_res,
            history_days: Vec::new(),
            error: partial.then(|| "Incomplete Router snapshot".to_string()),
        }
    }
}

pub fn is_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verify_clocks_bind_only_the_current_attempt_and_separate_queue_wait() {
        let mut v = json!({
            "slots":[
                {"slotId":"v1","state":"leased","leaseSubmissionId":"b","leasedAt":1700000000000i64},
                {"slotId":"v2","state":"clean","leasedAt":1,"updatedAt":50,"pkgAffinity":{"taskId":"old"}},
                {"slotId":"v3","state":"reclaiming","leaseSubmissionId":"maint:1","leasedAt":1},
                {"slotId":"v4","state":"leased","leaseSubmissionId":"new","leasedAt":1699999999},
                {"slotId":"v5","state":"dirty_blocked","leaseSubmissionId":"held","leasedAt":100},
                {"slotId":"v6","state":"offline","updatedAt":200}],
            "active":[
                {"slotId":"v1","id":"old","phase":"blocked_needs_operator","startedAt":100},
                {"slotId":"v2","id":"b","phase":"verifying","startedAt":10},
                {"slotId":"v1","id":"b","phase":"verifying","createdAt":1699999400,"startedAt":1699998800},
                {"slotId":"v1","id":"prev","phase":"blocked_needs_operator","startedAt":200},
                {"slotId":"v4","id":"new","phase":"blocked_needs_operator","startedAt":123}],
            "queued":[{"createdAt":1699999990,"startedAt":1,"updatedAt":2},
                      {"queuedAt":"2023-11-14T22:13:20Z","createdAt":1},{"updatedAt":123}]
        });
        stamp_verify_clocks(&mut v, 1700000012.);
        assert_eq!(verify_running_count(&v), 2);
        let a=&v["slots"][0]["currentLease"];
        assert_eq!(a["activeIndex"],2);
        assert_eq!(a["occupiedSeconds"],12.);
        assert_eq!(a["queueSeconds"],600.);
        assert_eq!(v["active"].as_array().unwrap().len(),5);
        for i in [1,2,4,5] { assert!(v["slots"][i]["currentLease"].is_null()); }
        let orphan=&v["slots"][3]["currentLease"];
        assert!(orphan["activeIndex"].is_null() && orphan["queueSeconds"].is_null());
        assert_eq!(orphan["occupiedSeconds"],13.);
        assert_eq!(v["queued"][0]["queueSeconds"],22.);
        assert_eq!(v["queued"][1]["queueSeconds"],12.);
        assert!(v["queued"][2]["queueSeconds"].is_null());
        v["slots"][0]["state"]=json!("clean");
        stamp_verify_clocks(&mut v,1700000022.);
        assert_eq!(verify_running_count(&v),1);
        assert!(v["slots"][0]["currentLease"].is_null());
        assert_eq!(v["queued"][0]["queueSeconds"],32.);
    }

    #[test]
    fn missing_lease_clock_never_falls_back_to_heartbeat_or_submission_creation() {
        let mut v=json!({"slots":[{"slotId":"v","state":"leased","leaseSubmissionId":"b","leasedAt":0,"updatedAt":1}],
                         "active":[{"id":"b","slotId":"v","createdAt":10,"startedAt":90,"phase":"verifying"}]});
        stamp_verify_clocks(&mut v,100.);
        assert_eq!(v["slots"][0]["currentLease"]["occupiedSeconds"],10.);
        assert_eq!(v["slots"][0]["currentLease"]["queueSeconds"],80.);
        v["active"][0]["finishedAt"]=json!(98);
        stamp_verify_clocks(&mut v,101.);
        assert!(v["slots"][0]["currentLease"]["occupiedSeconds"].is_null());
        v["slots"][0]["leaseSubmissionId"]=Value::Null;
        stamp_verify_clocks(&mut v,102.);
        assert_eq!(verify_running_count(&v),0);
        assert_eq!(verify_running_count(&json!({"active":[{"phase":"blocked_needs_operator"}]})),0);
    }

    #[test]
    fn merge_history_days_combines_verify_and_direct_durations() {
        let verify_payload = json!({
            "days": [
                {
                    "date": "2026-12-25",
                    "total": 100,
                    "counts": { "completed": 60, "failed": 30, "cancelled": 10 },
                    "durations": {
                        "dispatchedCount": 90,
                        "measuredCount": 80,
                        "occupiedSeconds": 36000.0,
                        "executionSeconds": 36000.0,
                        "cleanupSeconds": 0.0,
                        "editorActiveSeconds": 20000.0,
                        "routerOverheadSeconds": 12000.0,
                        "nonEditorScriptSeconds": 0.0,
                        "unmeasuredSeconds": 4000.0,
                        "zeroEditorScriptCount": 0
                    }
                }
            ]
        });
        let direct_payload = json!({
            "days": [
                {
                    "date": "2026-12-25",
                    "total": 20,
                    "counts": { "completed": 15, "failed": 5, "cancelled": 0 },
                    "durations": {
                        "dispatchedCount": 10,
                        "measuredCount": 10,
                        "occupiedSeconds": 4000.0,
                        "executionSeconds": 3200.0,
                        "cleanupSeconds": 800.0,
                        "editorActiveSeconds": 2000.0,
                        "routerOverheadSeconds": 1500.0,
                        "nonEditorScriptSeconds": 100.0,
                        "unmeasuredSeconds": 400.0,
                        "zeroEditorScriptCount": 1
                    }
                },
                {
                    "date": "2026-12-24",
                    "total": 50,
                    "counts": { "completed": 40, "failed": 10, "cancelled": 0 },
                    "durations": {
                        "dispatchedCount": 50,
                        "measuredCount": 50,
                        "occupiedSeconds": 10000.0,
                        "executionSeconds": 10000.0,
                        "cleanupSeconds": 0.0,
                        "editorActiveSeconds": 6000.0,
                        "routerOverheadSeconds": 4000.0,
                        "nonEditorScriptSeconds": 0.0,
                        "unmeasuredSeconds": 0.0,
                        "zeroEditorScriptCount": 0
                    }
                }
            ]
        });

        let merged = merge_history_days(&[
            parse_history_days(&verify_payload),
            parse_history_days(&direct_payload),
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].date, "2026-12-25");
        assert_eq!(merged[1].date, "2026-12-24");

        let today = RouterDurationSummary::from_days(&merged, "today", "2026-12-25");
        assert_eq!(today.total, 120);
        assert_eq!(today.dispatched_count, 100);
        assert!((today.occupied_seconds - 40000.0).abs() < 0.01);
        assert!((today.avg_occupied_seconds.unwrap() - 400.0).abs() < 0.01);
        assert!((today.editor_active_seconds - 22000.0).abs() < 0.01);
        assert!((today.cleanup_seconds - 800.0).abs() < 0.01);
        // other = (13500 - 800) + 100 = 12800
        assert!((today.other_seconds - 12800.0).abs() < 0.01);
        assert!((today.unmeasured_seconds - 4400.0).abs() < 0.01);

        let all = RouterDurationSummary::from_days(&merged, "all", "2026-12-25");
        assert_eq!(all.active_days, 2);
        assert_eq!(all.total, 170);
        assert!((all.occupied_seconds - 50000.0).abs() < 0.01);
    }

    #[test]
    fn direct_view_active_request_supports_top_level_and_nested_current() {
        let top = json!({
            "requestId": "req-top-1",
            "toolName": "refresh_assets",
            "projectKey": "pob"
        });
        assert_eq!(
            direct_view_active_request(&top)
                .and_then(|v| v.get("requestId"))
                .and_then(|v| v.as_str()),
            Some("req-top-1")
        );

        let nested = json!({
            "current": {
                "requestId": "req-nested-2",
                "toolName": "run_tests"
            }
        });
        assert_eq!(
            direct_view_active_request(&nested)
                .and_then(|v| v.get("requestId"))
                .and_then(|v| v.as_str()),
            Some("req-nested-2")
        );

        let idle = json!({ "queuedCount": 0, "current": null });
        assert!(direct_view_active_request(&idle).is_none());
    }

    #[test]
    fn host_checkin_revision_and_generic_slot_label_helpers_expose_m5_and_9950() {
        assert_eq!(format_host_label("local"), "9950");
        assert_eq!(format_host_label("zgs-dev-macos-01"), "M5");
        assert_eq!(format_host_label("zgs-dev-linux-02.local"), "linux-02");
        assert_eq!(infer_host_label_from_slot("POB_M5_Verify_03").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("POB_Headless_02").as_deref(), Some("9950"));

        let slots = vec![
            json!({
                "slotId": "POB_M5_Verify_03",
                "displayLabel": "POB 无头",
                "hostId": "zgs-dev-macos-01",
                "capabilities": ["checkin", "compile", "editmode", "headless"],
                "loadedChangeset": 21188,
                "loadedRev": null,
                "state": "clean"
            }),
            json!({
                "slotId": "ZE_M5_Verify_01",
                "hostId": "zgs-dev-macos-01",
                "capabilities": ["compile", "editmode", "headless"],
                "loadedChangeset": null,
                "loadedRev": "73e83d5ae0d10fced122db573b4fd65734a681b1",
                "state": "recovering"
            }),
            json!({
                "slotId": "POB_Headless",
                "displayLabel": "POB 无头",
                "hostId": "local",
                "capabilities": ["checkin", "headless"],
                "loadedChangeset": 21187,
                "loadedRev": "cs:20855",
                "state": "leased"
            }),
        ];
        assert_eq!(resolve_slot_display_name(&slots[0], &slots), "POB_M5_Verify_03");
        assert_eq!(resolve_slot_display_name(&slots[2], &slots), "POB_Headless");
        assert_eq!(slot_has_checkin(&slots[0]), Some(true));
        assert_eq!(slot_has_checkin(&slots[1]), Some(false));
        assert_eq!(format_slot_revision(&slots[0]).as_deref(), Some("cs21188"));
        assert_eq!(format_slot_revision(&slots[1]).as_deref(), Some("73e83d5"));
        assert_eq!(format_slot_revision(&slots[2]).as_deref(), Some("cs21187"));
    }

    #[test]
    fn blocked_needs_operator_separation_and_compute_admission_formatting() {
        let mut active: Vec<Value> = (0..40)
            .map(|i| {
                json!({
                    "id": format!("blk-{i}"),
                    "slotId": "POB_Headless_03",
                    "phase": "blocked_needs_operator",
                    "outcome": "unknown",
                    "reasonCode": "editor_operation_unconfirmed",
                    "createdAt": 1700000000 + i,
                    "updatedAt": 1700000100 + i
                })
            })
            .collect();
        active.push(json!({
            "id": "live-40",
            "slotId": "POB_M5_Verify_03",
            "displayName": "land:pob-m5-live",
            "phase": "staging_candidate",
            "outcome": null,
            "finishedAt": null,
            "createdAt": 1700009000,
            "startedAt": 1700009010
        }));

        let mut ov = json!({
            "slots": [
                {"slotId": "POB_GUI", "hostId": "local", "state": "clean", "capabilities": ["checkin", "gui"], "loadedChangeset": 21188},
                {"slotId": "POB_Headless", "hostId": "local", "state": "clean", "capabilities": ["checkin", "headless"], "loadedChangeset": 21188},
                {"slotId": "POB_Headless_02", "hostId": "local", "state": "clean", "capabilities": ["checkin", "headless"], "loadedChangeset": 21188},
                {"slotId": "POB_Headless_03", "hostId": "local", "state": "recovering", "capabilities": ["checkin", "headless"], "loadedChangeset": 21187},
                {"slotId": "POB_M5_Verify_01", "hostId": "zgs-dev-macos-01", "state": "clean", "capabilities": ["checkin", "headless"], "loadedChangeset": 21188},
                {"slotId": "POB_M5_Verify_02", "hostId": "zgs-dev-macos-01", "state": "clean", "capabilities": ["checkin", "headless"], "loadedChangeset": 21189},
                {"slotId": "POB_M5_Verify_03", "hostId": "zgs-dev-macos-01", "displayLabel": "POB 无头", "state": "leased", "leaseSubmissionId": "live-40", "leasedAt": 1700009010, "capabilities": ["checkin", "headless"], "loadedChangeset": 21188}
            ],
            "active": active,
            "queued": []
        });
        let health = json!({
            "ok": true,
            "engine": "v6-rust",
            "draining": false,
            "rolloutPaused": false,
            "inFlight": 1,
            "admission": {
                "availableMb": 11500.0,
                "commitHeadroomMb": 18000.0,
                "cpuPercent": 72.0,
                "limit": 3,
                "pressure": "normal",
                "startBudgetMb": 5200
            },
            "compute": {
                "fresh": true,
                "mode": "managed",
                "warmOnly": false,
                "revision": "f962c1661470edae81c88aae37029ec75611535d",
                "target": { "release_seq": 1441 },
                "limits": {
                    "local": 0,
                    "zgs-dev-macos-01": 3
                }
            }
        });

        let ca = enrich_verify_overview(&mut ov, Some(&health), "v6-direct", 1700009060.).unwrap();
        assert_eq!(verify_running_count(&ov), 1);
        assert_eq!(verify_blocked_count(&ov), 40);
        assert_eq!(ov["active"].as_array().unwrap().len(), 41);
        assert_eq!(ov["liveActive"].as_array().unwrap().len(), 1);
        assert_eq!(ov["liveActive"][0]["activeIndex"], 40);
        assert_eq!(ov["liveActive"][0]["hostLabel"], "M5");
        assert_eq!(ov["blockedSummary"]["count"], 40);
        assert_eq!(ov["slots"][6]["currentLease"]["activeIndex"], 40);
        assert_eq!(ov["slots"][6]["hostLabel"], "M5");
        assert_eq!(ov["slots"][6]["canCheckin"], true);
        assert_eq!(ov["slots"][6]["revisionLabel"], "cs21188");
        assert_eq!(ov["slots"][6]["slotDisplayName"], "POB_M5_Verify_03");
        assert_eq!(ca.target_seq, Some(1441));
        assert_eq!(ca.summary_zh, "9950 0/4 内存受限 · M5 3/3 可派单");
        assert_eq!(ca.summary_en, "9950 0/4 mem limited · M5 3/3 ready");

        // Also verify explicit compute.nodes limits + reasons take precedence cleanly.
        let health_nodes = json!({
            "engine": "v6-rust",
            "compute": {
                "mode": "managed",
                "fresh": true,
                "revision": "abcdef1234567890",
                "targetSeq": 1500,
                "nodes": {
                    "local": { "limit": 0, "capacity": 4, "reason": "memory_constrained" },
                    "zgs-dev-macos-01": { "limit": 3, "capacity": 3, "reasons": ["ready"] }
                }
            }
        });
        let ca2 = build_compute_admission(Some(&health_nodes), &ov, "v6-direct").unwrap();
        assert_eq!(ca2.target_seq, Some(1500));
        assert_eq!(ca2.summary_zh, "9950 0/4 内存受限 · M5 3/3 可派单");
        assert_eq!(ca2.summary_en, "9950 0/4 mem limited · M5 3/3 ready");
    }

    #[test]
    fn derive_history_days_from_items_aggregates_without_dropping_to_zero() {
        let items = vec![
            json!({
                "createdLocal": "2026-12-30T02:15:49+08:00",
                "outcome": "completed",
                "occupiedSeconds": 75.5,
                "executionSeconds": 75.5
            }),
            json!({
                "createdLocal": "2026-12-30T02:10:00+08:00",
                "outcome": "failed",
                "occupiedSeconds": 44.5,
                "executionSeconds": 44.5
            }),
        ];
        let days = derive_history_days_from_items(&items);
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].date, "2026-12-30");
        assert_eq!(days[0].total, 2);
        assert_eq!(days[0].completed, 1);
        assert_eq!(days[0].failed, 1);
        assert!((days[0].occupied_seconds - 120.0).abs() < 0.01);
        // Wire round-trip via to_api_json -> from_json preserves every field.
        let rt = RouterDayBucket::from_json(&days[0].to_api_json()).unwrap();
        assert_eq!(rt, days[0]);
    }

    #[test]
    fn p5_slot_host_inference_and_repo_prefix_work_accurately() {
        assert_eq!(infer_host_label_from_slot("P5_Headless_01").as_deref(), Some("9950"));
        assert_eq!(infer_host_label_from_slot("P5_M5_Verify_01").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("ZE_M5_Verify_01").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("unknown_slot"), None);
        assert_eq!(
            repo_prefix_from_branch_key("ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912"),
            Some("ZGSProject_5")
        );
        assert_eq!(repo_prefix_from_branch_key("POB:/main"), Some("POB"));
        assert_eq!(repo_prefix_from_branch_key(":/main"), None);
    }

    #[test]
    fn parse_godot_today_jsonl_aggregates_today_m5_share_and_median() {
        let day_start = 1_798_800_000.0;
        let content = [
            "not-valid-json".to_string(),
            json!({"ts": day_start - 10.0, "host": "M5", "ok": true, "exec_seconds": 5.0, "wait_seconds": 0.0}).to_string(),
            json!({"ts": day_start, "mode": "test", "host": "zgs-dev-macos-01", "ok": true, "exec_seconds": 10.0, "wait_seconds": -5.0}).to_string(),
            json!({"ts": day_start + 200.0, "mode": "play", "host": " m5 ", "ok": true, "exec_seconds": 30.0, "wait_seconds": 1.0}).to_string(),
            json!({"ts": day_start + 300.0, "mode": "record", "host": "9950", "ok": false, "exec_seconds": 50.0, "wait_seconds": 5.0}).to_string(),
            json!({"ts": day_start + 400.0, "mode": "test", "host": "9950", "ok": true, "exec_seconds": 1e307, "wait_seconds": 2.0}).to_string(),
            json!({"ts": day_start + 86_400.0, "mode": "test", "host": "M5", "ok": true, "exec_seconds": 99.0, "wait_seconds": 0.0}).to_string(),
        ]
        .join("\n");
        let summary = parse_godot_today_jsonl(&content, day_start, "2027-01-02").unwrap();
        // 4 valid today lines: execs = [0.0 (1e307 rejected), 10.0, 30.0, 50.0] -> even median = (10+30)/2 = 20.0
        // verify (non-record) = [0.0, 10.0, 30.0] -> median 10.0; M5 verify = [10.0, 30.0] -> median 20.0
        assert_eq!(summary.runs, 4);
        assert_eq!(summary.verify_runs, 3);
        assert_eq!(summary.record_runs, 1);
        assert_eq!(summary.m5_verify_runs, 2);
        assert!((summary.verify_median_exec_seconds.unwrap() - 10.0).abs() < 0.01);
        assert!((summary.m5_verify_median_seconds.unwrap() - 20.0).abs() < 0.01);
        assert_eq!(summary.passed, 3);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.m5_runs, 2);
        assert_eq!(summary.local_runs, 2);
        assert!((summary.occupied_seconds - 90.0).abs() < 0.01);
        assert!((summary.avg_exec_seconds - 22.5).abs() < 0.01);
        assert!((summary.median_exec_seconds - 20.0).abs() < 0.01);
        assert!((summary.avg_wait_seconds - 2.0).abs() < 0.01);
        assert!(parse_godot_today_jsonl("", day_start, "2027-01-02").is_none());
        assert!(
            parse_godot_today_jsonl(
                &json!({"ts": day_start - 1.0, "host": "M5", "ok": true, "exec_seconds": 5.0}).to_string(),
                day_start,
                "2027-01-02"
            )
            .is_none()
        );
    }

    #[test]
    fn read_godot_today_summary_from_path_reads_tail_past_5mb_and_tolerates_invalid_utf8() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("zgs-godot-hist-tail-{}.jsonl", uuid::Uuid::new_v4().simple()));
        let now = chrono::Local::now();
        let now_ts = now.timestamp() as f64;
        {
            let mut f = std::fs::File::create(&tmp).unwrap();
            // Write >5 MiB of old lines + invalid UTF-8 bytes in historical prefix
            let old_line = b"{\"ts\":1000,\"host\":\"9950\",\"ok\":true,\"exec_seconds\":1.0}\xFF\n";
            let repeats = (GODOT_HISTORY_MAX_READ_BYTES as usize / old_line.len()) + 64;
            for _ in 0..repeats {
                f.write_all(old_line).unwrap();
            }
            writeln!(
                f,
                "{}",
                json!({"ts": now_ts, "host": "zgs-dev-macos-01", "ok": true, "exec_seconds": 12.5, "wait_seconds": 0.5})
            )
            .unwrap();
        }
        let summary = read_godot_today_summary_from_path(&tmp, now).expect("must read tail beyond 5 MiB");
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(summary.runs, 1);
        assert_eq!(summary.m5_runs, 1);
        assert!((summary.median_exec_seconds - 12.5).abs() < 0.01);
    }

    #[test]
    fn parse_godot_admission_filters_dead_pids_classifies_fair_and_derives_filetime_clock() {
        // 2027-01-01T12:00:00Z in Win32 FILETIME (100ns ticks since 1601-01-01)
        let unix_2027 = 1_798_804_800u64;
        let ct_2027 = (unix_2027 + 11_644_473_600) * 10_000_000;
        let payload = serde_json::to_vec(&json!({
            "active": {
                "dead_a": {"pid": 9999, "ct": ct_2027, "gpu": true, "ex": true, "mode": "play"},
                "cpu_1":  {"pid": 100, "ct": ct_2027, "gpu": false, "ex": false, "mode": "test", "proj": "zeroengine-godot", "ts": 1798804810.0},
                "gpu_ex": {"pid": 200, "ct": ct_2027, "gpu": true, "ex": true, "mode": "play", "proj": "zgs-project-5", "fair": 2, "ts": 1798804805.0}
            },
            "waiters": {
                "dead_w": {"pid": 8888, "ct": ct_2027, "gpu": true, "ex": false, "seq": 1},
                "fair2_w": {"pid": 302, "ct": ct_2027, "gpu": true, "ex": false, "seq": 20, "fair": 2, "mode": "record", "proj": "zgs-project-5", "ts": 1798804820.0},
                "legacy_w": {"pid": 301, "ct": ct_2027, "gpu": true, "ex": false, "seq": 10},
                "fair1_ex": {"pid": 303, "ct": ct_2027, "gpu": true, "ex": true, "seq": 15, "fair": true}
            },
            "next_seq": 21
        }))
        .unwrap();
        let mut raw = (payload.len() as u32).to_be_bytes().to_vec();
        raw.extend_from_slice(&payload);

        let ov = parse_godot_admission_bytes(&raw, "v1", |pid, _| pid < 1000).expect("valid snapshot");
        assert!(ov.available);
        assert_eq!(ov.scope, "v1");
        assert_eq!(ov.active_count, 2);
        assert_eq!(ov.active_gpu_count, 1);
        assert_eq!(ov.active_exclusive_count, 1);
        assert_eq!(ov.active_cpu_count, 1);
        assert_eq!(ov.queued_count, 3);
        assert_eq!(ov.queued_gpu_count, 3);
        assert_eq!(ov.queued_exclusive_count, 1);
        assert_eq!(ov.legacy_waiter_count, 1);

        // Active sorted: exclusive GPU first, then CPU.
        assert_eq!(ov.active[0].lease_id, "gpu_ex");
        assert_eq!(ov.active[0].fair_level, 2);
        assert_eq!(ov.active[0].project.as_deref(), Some("zgs-project-5"));
        assert_eq!(ov.active[1].lease_id, "cpu_1");

        // Queued sorted strictly by seq (10 < 15 < 20).
        assert_eq!(ov.queued.iter().map(|q| q.seq).collect::<Vec<_>>(), vec![Some(10), Some(15), Some(20)]);
        assert_eq!(ov.queued[0].fair_level, 0);
        assert!((ov.queued[0].since_unix.unwrap() - unix_2027 as f64).abs() < 1.0);
        assert_eq!(ov.queued[1].fair_level, 1);
        assert!(ov.queued[1].exclusive);
        assert_eq!(ov.queued[2].fair_level, 2);
        assert_eq!(ov.queued[2].mode, "record");

        // Corrupt / empty / oversized / invalid UTF-8 buffers return None safely.
        assert!(parse_godot_admission_bytes(&[], "v1", |_, _| true).is_none());
        assert!(parse_godot_admission_bytes(&[0, 0, 0, 0], "v1", |_, _| true).is_none());
        assert!(parse_godot_admission_bytes(&[0, 1, 0, 0, b'{', b'}'], "v1", |_, _| true).is_none());
        let bad_utf8 = [0, 0, 0, 2, 0xFF, 0xFE];
        assert!(parse_godot_admission_bytes(&bad_utf8, "v1", |_, _| true).is_none());
        let bad_json = [0, 0, 0, 3, b'{', b'x', b'!'];
        assert!(parse_godot_admission_bytes(&bad_json, "v1", |_, _| true).is_none());

        // Edge cases: pid==0, pid>u32::MAX, ct==0, out-of-range ts, fair float/bool/overflow, ex without gpu.
        let edge_payload = serde_json::to_vec(&json!({
            "active": {
                "zero_pid": {"pid": 0, "ct": ct_2027, "gpu": true, "ex": true},
                "huge_pid": {"pid": 5_000_000_000u64, "ct": ct_2027, "gpu": true, "ex": true},
                "cpu_ex":   {"pid": 42, "ct": 0, "gpu": false, "ex": true, "ts": 999.0, "fair": 2.0}
            },
            "waiters": {
                "f_false": {"pid": 43, "ct": 0, "gpu": true, "ex": false, "seq": 1, "fair": false, "ts": 9e12},
                "f_float": {"pid": 44, "ct": 0, "gpu": true, "ex": false, "seq": 2, "fair": 2.0},
                "f_clamp": {"pid": 45, "ct": 0, "gpu": true, "ex": false, "seq": 3, "fair": 300}
            }
        }))
        .unwrap();
        let mut edge_raw = (edge_payload.len() as u32).to_be_bytes().to_vec();
        edge_raw.extend_from_slice(&edge_payload);
        let edge_ov = parse_godot_admission_bytes(&edge_raw, "v1", |_, _| true).expect("edge snapshot");
        assert_eq!(edge_ov.active_count, 1);
        assert!(!edge_ov.active[0].exclusive);
        assert_eq!(edge_ov.active[0].fair_level, 2);
        assert_eq!(edge_ov.active[0].since_unix, None);
        assert_eq!(edge_ov.queued.iter().map(|q| q.fair_level).collect::<Vec<_>>(), vec![0, 2, 255]);
        assert_eq!(edge_ov.queued[0].since_unix, None);

        // Strict scope sanitization rejects path traversal, special chars, and overlong names.
        assert_eq!(sanitize_godot_scope("v1"), Some("v1".into()));
        assert_eq!(sanitize_godot_scope("custom_scope-2"), Some("custom_scope-2".into()));
        assert_eq!(sanitize_godot_scope("off"), None);
        assert_eq!(sanitize_godot_scope("NONE"), None);
        assert_eq!(sanitize_godot_scope("../foo"), None);
        assert_eq!(sanitize_godot_scope("$$$"), None);
        assert_eq!(sanitize_godot_scope(&"a".repeat(49)), None);

        // Remote M5 SHM merges cleanly into local overview with host badge.
        let rem_payload = serde_json::to_vec(&json!({
            "active": {
                "m5_job": {"pid": 500, "ct": ct_2027, "gpu": true, "ex": false, "mode": "play", "host": "M5", "proj": "zgs-project-5", "ts": 1798804815.0}
            },
            "waiters": {}
        }))
        .unwrap();
        let mut rem_raw = (rem_payload.len() as u32).to_be_bytes().to_vec();
        rem_raw.extend_from_slice(&rem_payload);
        let rem_ov = parse_godot_admission_bytes(&rem_raw, "v1_remote", |_, _| true).unwrap();
        assert_eq!(rem_ov.active[0].host.as_deref(), Some("M5"));
        let merged = merge_godot_admission_remote(
            GodotReadOutcome::Snapshot(ov),
            GodotReadOutcome::Snapshot(rem_ov),
            "v1",
        );
        let GodotReadOutcome::Snapshot(m_ov) = merged else { panic!("expected merged snapshot") };
        assert_eq!(m_ov.active_count, 3);
        assert_eq!(m_ov.active_gpu_count, 2);
        assert!(m_ov.active.iter().any(|e| e.host.as_deref() == Some("M5")));
    }
}
