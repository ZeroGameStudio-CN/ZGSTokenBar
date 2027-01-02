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

/// Match a candidate field (`repoBranchKey`, `projectName`, etc.) against a project/repo name:
/// case-insensitive exact match OR `<project>:` prefix match.
pub fn matches_project_token(value: &str, project: &str) -> bool {
    let v = value.trim();
    let p = project.trim();
    if v.is_empty() || p.is_empty() {
        return false;
    }
    if v.eq_ignore_ascii_case(p) {
        return true;
    }
    repo_prefix_from_branch_key(v).is_some_and(|prefix| prefix.eq_ignore_ascii_case(p))
}

/// Resolve the Verify Router `/api/verify/history?scope=...` query value for a selected project/slot.
pub fn resolve_verify_history_scope(
    projects: &[Value],
    project_key: &str,
    slot_id: Option<&str>,
) -> String {
    if let Some(sid) = slot_id.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("slot:{sid}");
    }
    if project_key.is_empty() || project_key.eq_ignore_ascii_case("all") {
        return "all".into();
    }
    if let Some(proj) = projects
        .iter()
        .find(|p| p.get("key").and_then(|v| v.as_str()) == Some(project_key))
    {
        if let Some(slot) = proj
            .get("verifySlotId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("slot:{slot}");
        }
        if let Some(path) = proj
            .get("projectPath")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("primary:{}", path.replace('\\', "/"));
        }
        if let Some(name) = proj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("project:{name}");
        }
    }
    let trimmed = project_key.trim();
    let repo = trimmed
        .strip_prefix("project:")
        .or_else(|| trimmed.strip_prefix("repo:"))
        .or_else(|| trimmed.strip_prefix("v6:"))
        .unwrap_or(trimmed)
        .trim();
    if !repo.is_empty() && !is_hex(repo, 64) {
        return format!("project:{repo}");
    }
    "all".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouterHistoryMeta {
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub overlap_saved_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_ready_to_dispatch_seconds: Option<f64>,
    #[serde(default)]
    pub groups: Vec<Value>,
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

/// Derive per-day occupation buckets directly from verify history items when an endpoint (like v6 `18762`) omits `days`.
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
        let clean = num("cleanupSeconds");
        let editor = num("editorActiveSeconds");
        let overhead = num("routerOverheadSeconds");
        let non_ed = num("nonEditorScriptSeconds");
        if occ > 0.0 {
            entry.dispatched_count += 1;
            entry.occupied_seconds += occ;
            entry.execution_seconds += exec.max(occ);
        }
        if editor > 0.0 || overhead > 0.0 || clean > 0.0 || non_ed > 0.0 {
            entry.measured_count += 1;
            entry.editor_active_seconds += editor;
            entry.cleanup_seconds += clean;
            entry.router_overhead_seconds += overhead;
            entry.non_editor_script_seconds += non_ed;
            let known = editor + overhead.max(clean) + non_ed;
            if occ > known {
                entry.unmeasured_seconds += occ - known;
            }
        } else if occ > 0.0 {
            entry.unmeasured_seconds += occ;
        }
    }
    by_date.into_values().rev().collect()
}

/// Normalize verify history rows so generic `slotLabel` (e.g. `"POB 无头"`) never hides `slotId`
/// and every row carries a crisp `hostLabel` + `isCheckin` indicator.
pub fn normalize_verify_history_items(items: &mut [Value]) {
    for row in items.iter_mut() {
        let Some(obj) = row.as_object_mut() else { continue };
        let slot_id = obj
            .get("slotId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let slot_label = obj
            .get("slotLabel")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if !slot_id.is_empty() && (slot_label.is_empty() || is_generic_slot_label(&slot_label)) {
            obj.insert("slotLabel".into(), Value::String(slot_id.clone()));
        }
        let host_label = obj
            .get("hostId")
            .and_then(Value::as_str)
            .map(format_host_label)
            .filter(|s| !s.is_empty())
            .or_else(|| infer_host_label_from_slot(&slot_id));
        if let Some(hl) = host_label {
            obj.entry("hostLabel").or_insert_with(|| Value::String(hl));
        }
        let has_landed = obj.get("landedChangeset").and_then(Value::as_i64).is_some();
        let verify_only = obj.get("verifyOnly").and_then(Value::as_bool);
        if verify_only.is_some() || has_landed {
            let is_checkin = has_landed || verify_only == Some(false);
            obj.entry("isCheckin").or_insert(Value::Bool(is_checkin));
        }
        if let Some(task) = obj.get("task").and_then(Value::as_str).map(String::from)
            && let Some((prefix, rest)) = task.split_once(" · ")
            && is_generic_slot_label(prefix)
        {
            obj.insert("task".into(), Value::String(rest.trim().to_string()));
        }
    }
}

fn filter_verify_history_items(
    items: &[Value],
    scope: &str,
    day: &str,
    category: &str,
    outcome: &str,
    query: &str,
) -> Vec<Value> {
    let q = query.trim().to_ascii_lowercase();
    items
        .iter()
        .filter(|it| {
            if !scope.eq_ignore_ascii_case("all") && !scope.is_empty() {
                if let Some(sid) = scope.strip_prefix("slot:") {
                    if it.get("slotId").and_then(Value::as_str) != Some(sid) {
                        return false;
                    }
                } else if let Some(primary) = scope.strip_prefix("primary:") {
                    let norm_p = primary.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
                    let p = it
                        .get("primaryProjectPath")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .replace('\\', "/")
                        .trim_end_matches('/')
                        .to_ascii_lowercase();
                    if !p.is_empty() {
                        if p != norm_p {
                            return false;
                        }
                    } else {
                        let repo = norm_p.rsplit('/').next().unwrap_or("");
                        let matched = !repo.is_empty()
                            && [
                                it.get("repoBranchKey").and_then(Value::as_str),
                                it.get("projectName").and_then(Value::as_str),
                                it.get("project").and_then(Value::as_str),
                            ]
                            .into_iter()
                            .flatten()
                            .any(|v| matches_project_token(v, repo));
                        if !matched {
                            return false;
                        }
                    }
                } else if let Some(proj) = scope.strip_prefix("project:") {
                    let repo = proj.trim();
                    let path_base = it
                        .get("primaryProjectPath")
                        .and_then(Value::as_str)
                        .map(|s| s.replace('\\', "/"))
                        .and_then(|s| s.trim_end_matches('/').rsplit('/').next().map(str::to_string));
                    let direct_match = [
                        it.get("repoBranchKey").and_then(Value::as_str),
                        it.get("projectName").and_then(Value::as_str),
                        it.get("project").and_then(Value::as_str),
                        path_base.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|v| matches_project_token(v, repo));
                    let slot_fallback = !direct_match
                        && it.get("repoBranchKey").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
                        && it.get("projectName").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
                        && it.get("slotId").and_then(Value::as_str).is_some_and(|sid| {
                            let s = sid.trim().to_ascii_lowercase();
                            let r = repo.to_ascii_lowercase();
                            !r.is_empty() && (s == r || s.starts_with(&format!("{r}_")) || s.starts_with(&format!("{r}-")))
                        });
                    if !direct_match && !slot_fallback {
                        return false;
                    }
                }
            }
            if !day.eq_ignore_ascii_case("all") && !day.is_empty() {
                let d = it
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
                        timestamp(&it["createdAt"])
                            .and_then(|sec| DateTime::from_timestamp(sec as i64, 0))
                            .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
                    });
                if d.as_deref() != Some(day) {
                    return false;
                }
            }
            if !category.eq_ignore_ascii_case("all") && !category.is_empty() {
                let cl = category.to_ascii_lowercase();
                let k = it["kind"].as_str().unwrap_or("").to_ascii_lowercase();
                let vk = it["verifyKind"].as_str().unwrap_or("").to_ascii_lowercase();
                if k != cl && vk != cl {
                    return false;
                }
            }
            if !outcome.eq_ignore_ascii_case("all") && !outcome.is_empty() {
                let ol = outcome.to_ascii_lowercase();
                let out = it["outcome"]
                    .as_str()
                    .or_else(|| it["phase"].as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if out != ol {
                    return false;
                }
            }
            if !q.is_empty() {
                let hay = format!(
                    "{} {} {} {} {} {}",
                    it["displayName"].as_str().unwrap_or(""),
                    it["task"].as_str().unwrap_or(""),
                    it["sourceTaskId"].as_str().unwrap_or(""),
                    it["slotId"].as_str().unwrap_or(""),
                    it["hostLabel"].as_str().unwrap_or(""),
                    it["repoBranchKey"].as_str().unwrap_or("")
                )
                .to_ascii_lowercase();
                if !hay.contains(&q) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect()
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

    pub async fn read_verify_history(
        &self,
        scope: &str,
        day: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        self.read_verify_history_filtered(scope, day, "all", "all", query, offset, limit)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn read_verify_history_filtered(
        &self,
        scope: &str,
        day: &str,
        category: &str,
        outcome: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let norm_scope = if scope.trim().is_empty() { "all" } else { scope.trim() };
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let norm_cat = if category.trim().is_empty() { "all" } else { category.trim() };
        let norm_out = if outcome.trim().is_empty() { "all" } else { outcome.trim() };
        let lim = limit.clamp(1, 100);
        let route = format!(
            "api/verify/history?scope={}&day={}&category={}&outcome={}&query={}&offset={offset}&limit={lim}",
            url_encode(norm_scope),
            url_encode(norm_day),
            url_encode(norm_cat),
            url_encode(norm_out),
            url_encode(query),
        );
        let has_filters = !norm_scope.eq_ignore_ascii_case("all")
            || !norm_day.eq_ignore_ascii_case("all")
            || !norm_cat.eq_ignore_ascii_case("all")
            || !norm_out.eq_ignore_ascii_case("all")
            || !query.trim().is_empty();

        if let Some(v6) = self.verify_base_url.as_deref()
            && let Ok(mut v6_payload) = self.get_json_from(v6, &route).await
        {
                let v6_has_days = !parse_history_days(&v6_payload).is_empty();
                // Current v6 daemon only parses limit/offset/branch and omits `days`.
                // When filters are active and v6 omitted `days`, prefer Direct Core's indexed
                // filter+days query and fall back to client-side filtering on v6 if Direct Core is down.
                if has_filters && !v6_has_days {
                    if let Ok(mut dc_payload) = self.get_json(&route).await {
                        if let Some(arr) = dc_payload.get_mut("items").and_then(Value::as_array_mut) {
                            normalize_verify_history_items(arr);
                        }
                        return Ok(dc_payload);
                    }
                    // Direct Core unavailable: pull a wider v6 page and filter locally + derive days.
                    let wide_route = format!("api/verify/history?offset=0&limit={}", lim.max(100));
                    if let Ok(mut wide) = self.get_json_from(v6, &wide_route).await {
                        if let Some(arr) = wide.get_mut("items").and_then(Value::as_array_mut) {
                            normalize_verify_history_items(arr);
                        }
                        let raw_items = wide
                            .get("items")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let matched = filter_verify_history_items(
                            raw_items,
                            norm_scope,
                            norm_day,
                            norm_cat,
                            norm_out,
                            query,
                        );
                        let days = derive_history_days_from_items(&matched);
                        let total = matched.len();
                        let paged: Vec<Value> = matched.into_iter().skip(offset).take(lim).collect();
                        if let Some(obj) = wide.as_object_mut() {
                            obj.insert("items".into(), Value::Array(paged));
                            obj.insert("total".into(), Value::from(total));
                            obj.insert("offset".into(), Value::from(offset));
                            obj.insert("limit".into(), Value::from(lim));
                            obj.insert(
                                "days".into(),
                                Value::Array(days.iter().map(RouterDayBucket::to_api_json).collect()),
                            );
                        }
                        return Ok(wide);
                    }
                }

                if let Some(arr) = v6_payload.get_mut("items").and_then(Value::as_array_mut) {
                    normalize_verify_history_items(arr);
                }
                if !v6_has_days {
                    // Merge exact pre-aggregated `days` (including editorActiveSeconds & routerOverheadSeconds)
                    // from Direct Core (`limit=1` is tiny), or derive from v6 items if Direct Core is down.
                    let days_route = "api/verify/history?scope=all&day=all&category=all&outcome=all&query=&offset=0&limit=1";
                    if let Ok(dc_days_payload) = self.get_json(days_route).await
                        && let Some(days_val) = dc_days_payload
                            .get("days")
                            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                        && let Some(obj) = v6_payload.as_object_mut()
                    {
                        obj.insert("days".into(), days_val.clone());
                        if !obj.contains_key("counts")
                            && let Some(counts) = dc_days_payload.get("counts")
                        {
                            obj.insert("counts".into(), counts.clone());
                        }
                    }
                    if parse_history_days(&v6_payload).is_empty() {
                        let items_slice = v6_payload
                            .get("items")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let derived = derive_history_days_from_items(items_slice);
                        if !derived.is_empty()
                            && let Some(obj) = v6_payload.as_object_mut()
                        {
                            obj.insert(
                                "days".into(),
                                Value::Array(derived.iter().map(RouterDayBucket::to_api_json).collect()),
                            );
                            obj.insert("daysDerived".into(), Value::Bool(true));
                        }
                    }
                }
                return Ok(v6_payload);
        }

        let mut payload = self.get_json(&route).await?;
        if let Some(arr) = payload.get_mut("items").and_then(Value::as_array_mut) {
            normalize_verify_history_items(arr);
        }
        Ok(payload)
    }

    pub async fn read_project_queue(
        &self,
        project_key: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let route = format!(
            "api/queue?project={}&offset={offset}&limit={}",
            url_encode(project_key),
            limit.clamp(1, 100)
        );
        self.get_json(&route).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn read_project_history_filtered(
        &self,
        project_key: &str,
        day: &str,
        category: &str,
        outcome: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let norm_cat = if category.trim().is_empty() { "all" } else { category.trim() };
        let norm_out = if outcome.trim().is_empty() { "all" } else { outcome.trim() };
        let route = format!(
            "api/history?project={}&category={}&outcome={}&day={}&query={}&offset={offset}&limit={}&slot_details=true",
            url_encode(project_key),
            url_encode(norm_cat),
            url_encode(norm_out),
            url_encode(norm_day),
            url_encode(query),
            limit.clamp(1, 100)
        );
        self.get_json(&route).await
    }

    /// Fetch and merge all per-day slot occupation buckets from Verify Pool (`18762` with `18761`
    /// `days` merge/fallback) and Direct Core projects with recorded history.
    pub async fn fetch_all_history_days(
        &self,
        projects: &[Value],
        supports_verify: bool,
    ) -> Vec<RouterDayBucket> {
        let mut sources: Vec<Vec<RouterDayBucket>> = Vec::new();
        if supports_verify
            && let Ok(v) = self.read_verify_history("all", "all", "", 0, 1).await
        {
            let derived_only = v.get("daysDerived").and_then(Value::as_bool) == Some(true);
            let days = if derived_only {
                // Direct Core was down so v6 `limit=1` only saw 1 row; widen to 100 items
                // so today's occupation totals stay accurate instead of dropping to a single run.
                if let Some(v6) = self.verify_base_url.as_deref()
                    && let Ok(wide) = self.get_json_from(v6, "api/verify/history?offset=0&limit=100").await
                {
                    let items = wide
                        .get("items")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    let d = derive_history_days_from_items(items);
                    if !d.is_empty() { d } else { parse_history_days(&v) }
                } else {
                    parse_history_days(&v)
                }
            } else {
                parse_history_days(&v)
            };
            if !days.is_empty() {
                sources.push(days);
            }
        }
        let recorded_keys: Vec<String> = projects
            .iter()
            .filter(|p| p.get("recorded").and_then(|v| v.as_i64()).unwrap_or(0) > 0)
            .filter_map(|p| p.get("key").and_then(|v| v.as_str()).map(String::from))
            .collect();
        for key in recorded_keys {
            let route = format!(
                "api/history?project={}&category=all&outcome=all&day=all&query=&offset=0&limit=1&slot_details=false",
                url_encode(&key)
            );
            if let Ok(v) = self.get_json(&route).await {
                let days = parse_history_days(&v);
                if !days.is_empty() {
                    sources.push(days);
                }
            }
        }
        merge_history_days(&sources)
    }

    /// Fetch scoped history items + merged per-day duration buckets + parallel-overlap/group metadata.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_scoped_history_filtered(
        &self,
        projects: &[Value],
        supports_verify: bool,
        project_key: &str,
        slot_id: Option<&str>,
        day: &str,
        category: &str,
        outcome: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> (Vec<Value>, usize, Vec<RouterDayBucket>, RouterHistoryMeta) {
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let has_slot = slot_id.is_some_and(|s| !s.trim().is_empty());
        let is_all_proj = project_key.is_empty() || project_key.eq_ignore_ascii_case("all");
        let verify_scope = resolve_verify_history_scope(projects, project_key, slot_id);

        // Cursor per server. Only consume a row when it wins the merge.
        // Applying the global offset to each server independently drops rows.
        #[derive(Default)]
        struct Cursor<'a> {
            project: Option<(&'a str, &'a str)>,
            read: usize,
            total: Option<usize>,
            rows: std::collections::VecDeque<Value>,
        }
        let mut cursors = Vec::new();
        if supports_verify {
            cursors.push(Cursor::default());
        }
        if !has_slot {
            if is_all_proj {
                let mut seen = std::collections::HashSet::new();
                for p in projects {
                    if p["recorded"].as_u64() == Some(0) {
                        continue;
                    }
                    let Some(key) = p["key"].as_str().filter(|k| !k.is_empty()) else { continue };
                    if seen.insert(key) {
                        cursors.push(Cursor {
                            project: Some((key, p["name"].as_str().unwrap_or(key))),
                            ..Default::default()
                        });
                    }
                }
            } else {
                let in_direct_projects = projects
                    .iter()
                    .any(|p| p.get("key").and_then(Value::as_str) == Some(project_key));
                if in_direct_projects || !supports_verify {
                    cursors.push(Cursor { project: Some((project_key, project_key)), ..Default::default() });
                }
            }
        }
        let mut sources: Vec<Vec<RouterDayBucket>> = Vec::new();
        let mut items: Vec<Value> = Vec::new();
        let mut total = 0usize;
        let mut meta = RouterHistoryMeta::default();

        let mut collect_meta = |v: &Value| {
            let sum = v.get("summary").unwrap_or(v);
            if let Some(ov) = sum
                .get("parallelSavedSeconds")
                .or_else(|| sum.get("overlapSavedSeconds"))
                .or_else(|| sum.get("savedSeconds"))
                .and_then(|x| x.as_f64())
                .filter(|f| f.is_finite() && *f > 0.0)
            {
                meta.overlap_saved_seconds += ov;
            }
            if meta.avg_ready_to_dispatch_seconds.is_none() {
                meta.avg_ready_to_dispatch_seconds = sum
                    .get("avgReadyToDispatchSeconds")
                    .or_else(|| sum.get("readyToDispatchAvgSeconds"))
                    .and_then(|x| x.as_f64())
                    .filter(|f| f.is_finite() && *f >= 0.0);
            }
            if meta.groups.is_empty()
                && let Some(arr) = v.get("groups").and_then(|g| g.as_array())
            {
                meta.groups = arr.clone();
            }
        };

        let timestamp = |v: &Value| {
            ["finishedAt", "createdAt", "updatedAt"]
                .into_iter()
                .find_map(|key| {
                    let raw = &v[key];
                    raw.as_f64().map(|x| if x > 1e12 { x / 1000. } else { x }).or_else(|| {
                        raw.as_str()
                            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                            .map(|d| d.timestamp_millis() as f64 / 1000.)
                    })
                })
                .unwrap_or_default()
        };
        let mut emitted = 0usize;
        let mut seen = std::collections::HashSet::new();
        let mut incomplete = false;
        let size = limit.clamp(1, 100);
        while items.len() < size {
            for source in &mut cursors {
                if !source.rows.is_empty() || source.total.is_some_and(|n| source.read >= n) {
                    continue;
                }
                let response = match source.project {
                    Some((key, _)) => {
                        self.read_project_history_filtered(
                            key,
                            norm_day,
                            category,
                            outcome,
                            query,
                            source.read,
                            size,
                        )
                        .await
                    }
                    None => {
                        self.read_verify_history_filtered(
                            &verify_scope,
                            norm_day,
                            category,
                            outcome,
                            query,
                            source.read,
                            size,
                        )
                        .await
                    }
                };
                let Ok(page) = response else {
                    source.total = Some(source.read);
                    incomplete = true;
                    continue;
                };
                let rows = page
                    .get("items")
                    .or_else(|| page.get("records"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let count = page["total"].as_u64().map(|x| x as usize).unwrap_or(source.read + rows.len());
                if source.read == 0 {
                    collect_meta(&page);
                    sources.push(parse_history_days(&page));
                    total = total.saturating_add(count.max(rows.len()));
                }
                if rows.is_empty() && source.read < count {
                    incomplete = true;
                }
                source.total = Some(if rows.is_empty() { source.read } else { count });
                source.read += rows.len();
                for mut row in rows.iter().cloned() {
                    if let (Some((key, name)), Some(obj)) = (source.project, row.as_object_mut()) {
                        obj.entry("projectKey").or_insert_with(|| Value::from(key));
                        obj.entry("projectName").or_insert_with(|| Value::from(name));
                    }
                    source.rows.push_back(row);
                }
            }
            let Some((idx, _)) = cursors
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.rows.front().map(|v| (i, timestamp(v))))
                .max_by(|(i, a), (j, b)| a.total_cmp(b).then_with(|| j.cmp(i)))
            else {
                break;
            };
            let Some(row) = cursors[idx].rows.pop_front() else {
                break;
            };
            if let Some(id) = row["id"].as_str().or_else(|| row["requestId"].as_str()).filter(|x| !x.is_empty())
                && !seen.insert((idx, id.to_owned()))
            {
                total = total.saturating_sub(1);
                continue;
            }
            if emitted >= offset {
                items.push(row);
            }
            emitted += 1;
        }
        meta.incomplete = incomplete;
        let merged_days = merge_history_days(&sources);
        let final_total = total.max(items.len());
        (items, final_total, merged_days, meta)
    }

    pub async fn export_csv(&self, project_key: &str) -> Result<String, String> {
        let url = format!("{}/api/export?project={}", self.base_url, url_encode(project_key));
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Router export failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Export returned HTTP {}", resp.status().as_u16()));
        }
        let bytes = Self::read_body_bounded(resp, 16 * 1024 * 1024, "Router export too large").await?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_qualified_control(
        &self,
        instance_id: &str,
        project_key: &str,
        request_id: &str,
        action: &str,
        queue_version: Option<&str>,
        position: Option<i64>,
        queued_only: bool,
        native_stop: Option<&str>,
    ) -> Result<Value, String> {
        let body = serde_json::json!({
            "instanceId": instance_id,
            "project": project_key,
            "requestId": request_id,
            "action": action,
            "queueVersion": queue_version,
            "position": position,
            "queuedOnly": queued_only,
            "nativeStop":native_stop,
            "intentId": uuid::Uuid::new_v4().simple().to_string(),
            "issuedAt": Utc::now().timestamp_millis() as f64 / 1000.0,
        });
        let resp = self
            .http
            .post(format!("{}/api/control", self.base_url))
            .header("X-Router-Control", "1")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Control failed: {e}"))?;
        let status = resp.status();
        let bytes =
            Self::read_body_bounded(resp, 4 * 1024 * 1024, "Router control response too large")
                .await?;
        if !status.is_success() {
            let msg = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .or_else(|| v.get("detail"))
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| format!("Control returned HTTP {}", status.as_u16()));
            return Err(msg);
        }
        let val: Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Router control JSON: {e}"))?;
        if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Control rejected")
                .to_string());
        }
        Ok(val)
    }

    /// Poll a lightweight global Router overview (used every 2s for the taskbar badge and panel).
    /// Prefers v6 Verify Pool (`18762`) for Verify overview + health/compute admission, falls back
    /// transparently to Direct Core (`18761`), and keeps Direct Core unmanaged project polling intact.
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

        // Only fetch per-project views for projects that have pending/running activity (skip confirmed idle direct queues).
        let active_keys: Vec<String> = if dc_available {
            projects
                .iter()
                .filter(|p| {
                    p.get("running").and_then(|v| v.as_bool()).unwrap_or(false)
                        || p.get("pending").and_then(|v| v.as_i64()).unwrap_or(0) > 0
                })
                .filter_map(|p| p.get("key").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        } else {
            Vec::new()
        };

        let mut partial = dc_available && supports_verify_dc && verify_res.is_none();
        let mut active_views = Vec::new();
        let mut direct_queued = Vec::new();
        let mut editor_queued = 0i64;
        let mut running_count = 0i64;
        for key in active_keys {
            if let Ok(mut view) = self.get_json(&format!("api/view?project={}", url_encode(&key))).await {
                if let Some(obj) = view.as_object_mut() {
                    obj.entry("projectKey")
                        .or_insert_with(|| Value::String(key.clone()));
                    if !obj.contains_key("projectName")
                        && let Some(pname) = projects
                            .iter()
                            .find(|p| p.get("key").and_then(|v| v.as_str()) == Some(key.as_str()))
                            .and_then(|p| p.get("name").and_then(|v| v.as_str()))
                    {
                        obj.insert("projectName".into(), Value::String(pname.to_string()));
                    }
                }
                let qcnt = view.get("queuedCount").and_then(|v| v.as_i64()).unwrap_or(0);
                if direct_view_active_request(&view).is_some() {
                    running_count += 1;
                }
                if qcnt > 0 {
                    let mut offset = 0usize;
                    let mut target_total = qcnt as usize;
                    let mut version = None;
                    while offset < target_total {
                        let Ok(qres) = self.read_project_queue(&key, offset, 100).await else {
                            partial = true;
                            break;
                        };
                        let qver = qres.get("queueVersion").and_then(|v| v.as_str()).map(String::from);
                        if let Some(live_total) = qres.get("total").and_then(|v| v.as_u64()) {
                            let live = live_total as usize;
                            if offset == 0 || version == qver {
                                target_total = live;
                            }
                        }
                        let pname = view.get("projectName").and_then(|v| v.as_str()).unwrap_or(&key).to_string();
                        if let Some(arr) =
                            qres.get("items").or_else(|| qres.get("queue")).and_then(|v| v.as_array())
                        {
                            if offset > 0 && version != qver {
                                partial = true;
                                break;
                            }
                            if arr.is_empty() {
                                if offset < target_total {
                                    partial = true;
                                }
                                break;
                            }
                            offset += arr.len();
                            version = qver.clone();
                            for it in arr {
                                let mut row = it.clone();
                                if let Some(m) = row.as_object_mut() {
                                    m.insert("directQueue".into(), Value::Bool(true));
                                    m.entry("projectKey")
                                        .or_insert_with(|| Value::String(key.clone()));
                                    m.entry("projectName")
                                        .or_insert_with(|| Value::String(pname.clone()));
                                    if let Some(qv) = &qver {
                                        m.entry("queueVersion")
                                            .or_insert_with(|| Value::String(qv.clone()));
                                    }
                                }
                                direct_queued.push(row);
                            }
                        } else {
                            partial = true;
                            break;
                        }
                    }
                    editor_queued += target_total as i64;
                } else {
                    editor_queued += qcnt;
                }
                active_views.push(view);
            } else {
                partial = true;
            }
        }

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

        let total_queued = editor_queued + verify_queued + godot_queued;
        let total_running = running_count + verify_running + godot_running;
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
            godot_contended,
            projects,
            active_views,
            direct_queued,
            verify_overview: verify_res,
            history_days: Vec::new(),
            error: partial.then(|| "Incomplete Router snapshot".to_string()),
        }
    }
}

pub fn is_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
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
    fn resolve_verify_history_scope_prefers_slot_then_primary_path() {
        let projects = vec![
            json!({
                "key": "k_primary",
                "name": "POB",
                "projectPath": "D:\\unity\\projects\\POB",
                "verifySlotId": null
            }),
            json!({
                "key": "k_slot",
                "name": "POB_Headless",
                "projectPath": "D:\\unity\\projects\\_workspaces\\POB_Headless",
                "verifySlotId": "POB_Headless"
            }),
        ];
        assert_eq!(resolve_verify_history_scope(&projects, "all", None), "all");
        assert_eq!(
            resolve_verify_history_scope(&projects, "all", Some("POB_M5_Verify_01")),
            "slot:POB_M5_Verify_01"
        );
        assert_eq!(
            resolve_verify_history_scope(&projects, "k_slot", None),
            "slot:POB_Headless"
        );
        assert_eq!(
            resolve_verify_history_scope(&projects, "k_primary", None),
            "primary:D:/unity/projects/POB"
        );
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

        let mut hist = vec![
            json!({
                "slotId": "POB_M5_Verify_03",
                "slotLabel": "POB 无头",
                "task": "POB 无头 · land:pob-mp-p1",
                "displayName": "land:pob-mp-p1",
                "verifyOnly": false,
                "landedChangeset": 21189
            }),
            json!({
                "slotId": "ZE_M5_Verify_01",
                "slotLabel": "POB 无头",
                "verifyOnly": true
            }),
        ];
        normalize_verify_history_items(&mut hist);
        assert_eq!(hist[0]["slotLabel"], "POB_M5_Verify_03");
        assert_eq!(hist[0]["hostLabel"], "M5");
        assert_eq!(hist[0]["isCheckin"], true);
        assert_eq!(hist[0]["task"], "land:pob-mp-p1");
        assert_eq!(hist[1]["slotLabel"], "ZE_M5_Verify_01");
        assert_eq!(hist[1]["isCheckin"], false);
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
    fn p5_slot_host_inference_prefers_m5_before_local_prefixes() {
        assert_eq!(infer_host_label_from_slot("P5_Headless_01").as_deref(), Some("9950"));
        assert_eq!(infer_host_label_from_slot("P5_GUI").as_deref(), Some("9950"));
        assert_eq!(infer_host_label_from_slot("p5_verify_local").as_deref(), Some("9950"));
        assert_eq!(infer_host_label_from_slot("P5_M5_Verify_01").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("p5-m5-verify-02").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("P5_M5").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("ZE_Host_01").as_deref(), Some("9950"));
        assert_eq!(infer_host_label_from_slot("ZE_M5_Verify_01").as_deref(), Some("M5"));
        assert_eq!(infer_host_label_from_slot("unknown_slot"), None);

        let mut hist = vec![
            json!({"slotId": "P5_Headless_01", "repoBranchKey": "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912"}),
            json!({"slotId": "P5_M5_Verify_01", "repoBranchKey": "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912"}),
        ];
        normalize_verify_history_items(&mut hist);
        assert_eq!(hist[0]["hostLabel"], "9950");
        assert_eq!(hist[1]["hostLabel"], "M5");
    }

    #[test]
    fn repo_prefix_matching_and_v6_history_scope_filter_accurately() {
        assert_eq!(
            repo_prefix_from_branch_key("ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912"),
            Some("ZGSProject_5")
        );
        assert_eq!(repo_prefix_from_branch_key("POB:/main"), Some("POB"));
        assert_eq!(repo_prefix_from_branch_key("zeroengine:/main"), Some("zeroengine"));
        assert_eq!(repo_prefix_from_branch_key(":/main"), None);

        assert!(matches_project_token(
            "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912",
            "ZGSProject_5"
        ));
        assert!(matches_project_token(
            "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912",
            "zgsproject_5"
        ));
        assert!(!matches_project_token("ZGSProject_5:/main", "ZGSProject"));
        assert!(!matches_project_token("POB_Tools:/main", "POB"));

        // Synthetic v6-only project keys resolve to project:<repo> instead of falling open to "all".
        assert_eq!(resolve_verify_history_scope(&[], "ZGSProject_5", None), "project:ZGSProject_5");
        assert_eq!(resolve_verify_history_scope(&[], "zeroengine", None), "project:zeroengine");

        let rows = vec![
            json!({
                "id": "p5-1",
                "slotId": "P5_Headless_01",
                "repoBranchKey": "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912",
                "outcome": "completed"
            }),
            json!({
                "id": "p5-2",
                "slotId": "P5_M5_Verify_01",
                "repoBranchKey": "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912",
                "outcome": "completed"
            }),
            json!({
                "id": "pob-1",
                "slotId": "POB_M5_Verify_01",
                "repoBranchKey": "POB:/main",
                "outcome": "completed"
            }),
            json!({
                "id": "ze-1",
                "slotId": "ZE_Host_01",
                "repoBranchKey": "zeroengine:/main/fix-pob-collision",
                "outcome": "completed"
            }),
            json!({
                "id": "legacy-primary",
                "slotId": "POB_Headless",
                "primaryProjectPath": "D:\\unity\\projects\\POB",
                "outcome": "completed"
            }),
        ];

        // `primary:` filters v6 rows (which lack primaryProjectPath) by repo prefix instead of failing open.
        let p5_primary = filter_verify_history_items(
            &rows,
            "primary:D:/unity/projects/ZGSProject_5",
            "all",
            "all",
            "all",
            "",
        );
        let p5_ids: Vec<&str> = p5_primary.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(p5_ids, vec!["p5-1", "p5-2"]);

        let pob_primary = filter_verify_history_items(
            &rows,
            "primary:D:/unity/projects/POB",
            "all",
            "all",
            "all",
            "",
        );
        let pob_ids: Vec<&str> = pob_primary.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(pob_ids, vec!["pob-1", "legacy-primary"]);

        // `project:` matches repo prefix case-insensitively without false positives from branch names.
        let pob_proj = filter_verify_history_items(&rows, "project:pob", "all", "all", "all", "");
        let pob_proj_ids: Vec<&str> = pob_proj.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(pob_proj_ids, vec!["pob-1", "legacy-primary"]);

        let ze_proj = filter_verify_history_items(&rows, "project:zeroengine", "all", "all", "all", "");
        let ze_ids: Vec<&str> = ze_proj.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(ze_ids, vec!["ze-1"]);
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

    #[tokio::test]
    async fn send_qualified_control_checks_http_status_and_bounds_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (status, body) in [
                ("500 Internal Server Error", r#"{"ok":true,"error":"backend down"}"#),
                ("200 OK", r#"{"ok":true,"accepted":true}"#),
            ] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 4096];
                let _ = sock.read(&mut req_buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = RouterClient::new(&format!("http://{addr}"));
        let err = client
            .send_qualified_control("inst", "proj", "req1", "cancel", None, None, false, None)
            .await
            .expect_err("HTTP 500 must fail even if body has ok=true");
        assert!(err.contains("backend down"), "unexpected error: {err}");

        let ok = client
            .send_qualified_control("inst", "proj", "req2", "cancel", None, None, false, None)
            .await
            .expect("HTTP 200 ok=true must succeed");
        assert_eq!(ok["accepted"], true);
        server.await.unwrap();
    }
}
