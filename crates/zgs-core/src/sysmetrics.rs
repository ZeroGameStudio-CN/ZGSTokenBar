use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::paths::{AppPaths, FileLock, atomic_write_unlocked, read_to_string_bounded};

const MAX_NET_HISTORY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessGroupMetric {
    pub name: String,
    pub count: usize,
    pub cpu_percent: f64,
    pub memory_bytes: u64,
    pub gpu_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkHistoryState {
    pub schema_version: i32,
    pub since: DateTime<Utc>,
    pub received_bytes: i64,
    pub sent_bytes: i64,
    pub saved_at: DateTime<Utc>,
    pub writer: String,
    pub writer_received_bytes: i64,
    pub writer_sent_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SystemMetricsSnapshot {
    pub captured_at: DateTime<Utc>,
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub disk_percent: Option<f64>,
    pub disk_read_bps: Option<f64>,
    pub disk_write_bps: Option<f64>,
    pub gpu_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_top_engine: Option<String>,
    #[serde(default)]
    pub gpu_active_processes: usize,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
    pub net_util_percent: Option<f64>,
    pub net_interfaces: usize,
    pub net_total_rx_bytes: i64,
    pub net_total_tx_bytes: i64,
    pub net_since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub net_saved_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub net_save_failed: bool,
    pub logical_cpus: usize,
    #[serde(default)]
    pub top_processes: Vec<ProcessGroupMetric>,
}

struct NicReading {
    luid: u64,
    rx: u64,
    tx: u64,
    link_bps: u64,
}

pub struct SystemMetricsSampler {
    prev_cpu: Option<(u64, u64, u64)>,
    prev_proc_times: Option<(Instant, HashMap<u32, u64>)>,
    proc_info_buf: Vec<u64>,
    logical_cpus: usize,
    prev_net: Option<(Instant, HashMap<u64, (u64, u64, u64)>)>,
    net_history: NetworkHistoryState,
    net_history_path: PathBuf,
    net_history_write_protected: bool,
    net_dirty: bool,
    last_saved: Option<DateTime<Utc>>,
    net_save_failed: bool,
    writer_id: String,
    last_net_save: Instant,
    pdh_disk: Option<PdhDiskSampler>,
    pdh_gpu: Option<PdhGpuSampler>,
}

impl SystemMetricsSampler {
    pub fn new(paths: &AppPaths) -> Self {
        let hist_path = paths.network_history_path();
        let writer_id = uuid::Uuid::new_v4().simple().to_string();
        let now = Utc::now();
        let (net_history, write_protected) = if hist_path.exists() {
            match read_to_string_bounded(&hist_path, MAX_NET_HISTORY_BYTES)
                .ok()
                .and_then(|s| serde_json::from_str::<NetworkHistoryState>(&s).ok())
            {
                Some(h) if h.schema_version == 1 && h.received_bytes >= 0 && h.sent_bytes >= 0 => (h, false),
                // Protect unreadable/corrupt existing history file rather than overwriting with zeros!
                _ => (
                    NetworkHistoryState {
                        schema_version: 1,
                        since: now,
                        received_bytes: 0,
                        sent_bytes: 0,
                        saved_at: now,
                        writer: writer_id.clone(),
                        writer_received_bytes: 0,
                        writer_sent_bytes: 0,
                    },
                    true,
                ),
            }
        } else {
            (
                NetworkHistoryState {
                    schema_version: 1,
                    since: now,
                    received_bytes: 0,
                    sent_bytes: 0,
                    saved_at: now,
                    writer: writer_id.clone(),
                    writer_received_bytes: 0,
                    writer_sent_bytes: 0,
                },
                false,
            )
        };
        let prev_net = read_nic_readings().map(|list| {
            let map = list
                .into_iter()
                .map(|r| (r.luid, (r.rx, r.tx, r.link_bps)))
                .collect();
            (Instant::now(), map)
        });
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            prev_cpu: read_cpu_times(),
            prev_proc_times: None,
            proc_info_buf: Vec::new(),
            logical_cpus,
            prev_net,
            last_saved: (!write_protected && hist_path.is_file()).then_some(net_history.saved_at),
            net_save_failed: write_protected,
            net_dirty: false,
            net_history,
            net_history_path: hist_path,
            net_history_write_protected: write_protected,
            writer_id,
            last_net_save: Instant::now(),
            pdh_disk: PdhDiskSampler::new(),
            pdh_gpu: PdhGpuSampler::new(),
        }
    }

    /// Clear delta baselines after system sleep/resume so post-wake samples never spike.
    pub fn reset_baselines(&mut self) {
        self.prev_cpu = read_cpu_times();
        self.prev_proc_times = None;
        self.prev_net = read_nic_readings().map(|list| {
            let map = list
                .into_iter()
                .map(|r| (r.luid, (r.rx, r.tx, r.link_bps)))
                .collect();
            (Instant::now(), map)
        });
    }

    pub fn sample(&mut self) -> SystemMetricsSnapshot {
        let now = Utc::now();
        let cpu_percent = read_cpu_times().and_then(|cur| {
            let prev = self.prev_cpu.replace(cur)?;
            let d_idle = cur.0.saturating_sub(prev.0);
            let d_kern = cur.1.saturating_sub(prev.1);
            let d_user = cur.2.saturating_sub(prev.2);
            let total = d_kern.saturating_add(d_user);
            if total == 0 {
                return None;
            }
            let busy = total.saturating_sub(d_idle);
            Some((busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0))
        });

        let (mem_used, mem_total, mem_pct) = read_memory_status();
        let (disk_percent, disk_read_bps, disk_write_bps) = self
            .pdh_disk
            .as_mut()
            .map(|d| d.sample())
            .unwrap_or((None, None, None));
        let gpu_sample = self.pdh_gpu.as_mut().and_then(|g| g.sample());
        let (gpu_percent, gpu_top_engine, gpu_active_processes, gpu_by_pid) = match gpu_sample {
            Some(gs) => (Some(gs.total_percent), gs.top_engine, gs.active_pids, gs.by_pid),
            None => (None, None, 0, HashMap::new()),
        };
        let logical_cpus = self.logical_cpus;
        let top_processes = sample_top_grouped_processes(
            &mut self.proc_info_buf,
            &mut self.prev_proc_times,
            logical_cpus,
            &gpu_by_pid,
        );

        let mut net_rx_bps = None;
        let mut net_tx_bps = None;
        let mut net_util = None;
        let mut net_interfaces = 0;

        if let Some(readings) = read_nic_readings() {
            net_interfaces = readings.len();
            let t_now = Instant::now();
            let cur_map: HashMap<u64, (u64, u64, u64)> = readings
                .iter()
                .map(|r| (r.luid, (r.rx, r.tx, r.link_bps)))
                .collect();
            if let Some((t_prev, prev_map)) = &self.prev_net {
                let dt = t_now.duration_since(*t_prev).as_secs_f64();
                // Reject sleep/hibernate gaps (>10s) so deltas never produce bogus throughput spikes.
                if (0.25..=10.0).contains(&dt) {
                    let mut total_drx = 0u64;
                    let mut total_dtx = 0u64;
                    let mut max_iface_util: Option<f64> = None;
                    for (&luid, &(rx, tx, link_bps)) in &cur_map {
                        if let Some(&(prx, ptx, _)) = prev_map.get(&luid) {
                            if rx >= prx && tx >= ptx {
                                let drx = rx - prx;
                                let dtx = tx - ptx;
                                total_drx = total_drx.saturating_add(drx);
                                total_dtx = total_dtx.saturating_add(dtx);
                                if link_bps > 0 {
                                    // Legacy spec: busiest direction per adapter.
                                    let peak_bits_s = (drx.max(dtx) as f64 / dt) * 8.0;
                                    let u = (peak_bits_s / link_bps as f64 * 100.0).clamp(0.0, 100.0);
                                    max_iface_util = Some(max_iface_util.map_or(u, |m| m.max(u)));
                                }
                            }
                        }
                    }
                    net_rx_bps = Some(total_drx as f64 / dt);
                    net_tx_bps = Some(total_dtx as f64 / dt);
                    net_util = max_iface_util;

                    if !self.net_history_write_protected {
                        if total_drx > 0 || total_dtx > 0 {
                            self.net_history.received_bytes = self
                                .net_history
                                .received_bytes
                                .saturating_add(total_drx as i64);
                            self.net_history.sent_bytes =
                                self.net_history.sent_bytes.saturating_add(total_dtx as i64);
                            self.net_history.writer_received_bytes = self
                                .net_history
                                .writer_received_bytes
                                .saturating_add(total_drx as i64);
                            self.net_history.writer_sent_bytes = self
                                .net_history
                                .writer_sent_bytes
                                .saturating_add(total_dtx as i64);
                            self.net_history.saved_at = now;
                            self.net_history.writer = self.writer_id.clone();
                            self.net_dirty = true;
                        }

                        if (self.net_dirty || self.last_saved.is_none())
                            && self.last_net_save.elapsed().as_secs() >= 30
                        {
                            self.flush();
                        }
                    }
                }
            }
            self.prev_net = Some((t_now, cur_map));
        }

        SystemMetricsSnapshot {
            captured_at: now,
            cpu_percent,
            memory_percent: mem_pct,
            memory_used_bytes: mem_used,
            memory_total_bytes: mem_total,
            disk_percent,
            disk_read_bps,
            disk_write_bps,
            gpu_percent,
            gpu_top_engine,
            gpu_active_processes,
            net_rx_bps,
            net_tx_bps,
            net_util_percent: net_util,
            net_interfaces,
            net_total_rx_bytes: self.net_history.received_bytes,
            net_total_tx_bytes: self.net_history.sent_bytes,
            net_since: Some(self.net_history.since),
            net_saved_at: self.last_saved,
            net_save_failed: self.net_save_failed,
            logical_cpus,
            top_processes,
        }
    }

    /// Lock-protected read-modify-write flush preventing concurrent regression of cumulative totals.
    pub fn flush(&mut self) {
        if self.net_history_write_protected || (!self.net_dirty && self.last_saved.is_some()) {
            return;
        }
        self.last_net_save = Instant::now();
        self.net_save_failed = true;
        let Ok(_lock) = FileLock::acquire(&self.net_history_path, Duration::from_secs(2)) else { return };
        match read_to_string_bounded(&self.net_history_path, MAX_NET_HISTORY_BYTES) {
            Ok(raw) => {
                let Ok(disk) = serde_json::from_str::<NetworkHistoryState>(&raw) else { return };
                if disk.schema_version != 1 || disk.received_bytes < 0 || disk.sent_bytes < 0 {
                    return;
                }
                // A second writer observes the same system-wide NIC counters.
                // Refuse to replace a newer writer rather than adding the same traffic twice.
                if disk.writer != self.writer_id && self.last_saved.is_none_or(|ts| disk.saved_at > ts) {
                    return;
                }
                self.net_history.since = self.net_history.since.min(disk.since);
                self.net_history.received_bytes = self.net_history.received_bytes.max(disk.received_bytes);
                self.net_history.sent_bytes = self.net_history.sent_bytes.max(disk.sent_bytes);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.last_saved.is_none() => {}
            Err(_) => return,
        }
        self.net_history.writer = self.writer_id.clone();
        self.net_history.saved_at = Utc::now();
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.net_history) {
            if atomic_write_unlocked(&self.net_history_path, &bytes).is_ok() {
                self.last_saved = Some(self.net_history.saved_at);
                self.net_save_failed = false;
                self.net_dirty = false;
            }
        }
    }
}

impl Drop for SystemMetricsSampler {
    fn drop(&mut self) {
        self.flush();
    }
}

fn read_cpu_times() -> Option<(u64, u64, u64)> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;

    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    unsafe {
        GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()?;
    }
    Some((to_u64(idle), to_u64(kernel), to_u64(user)))
}

fn read_memory_status() -> (u64, u64, Option<f64>) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut status).is_ok() && status.ullTotalPhys > 0 {
            let used = status.ullTotalPhys.saturating_sub(status.ullAvailPhys);
            let pct = (used as f64 / status.ullTotalPhys as f64 * 100.0).clamp(0.0, 100.0);
            return (used, status.ullTotalPhys, Some(pct));
        }
    }
    (0, 0, None)
}

fn read_nic_readings() -> Option<Vec<NicReading>> {
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, GetIpForwardTable2, MIB_IF_TABLE2, MIB_IPFORWARD_TABLE2,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::AF_UNSPEC;

    unsafe {
        // Prefer interfaces with an active default route (prefix length == 0) so unrouted virtual NICs don't pollute totals
        let mut routed_luids: HashSet<u64> = HashSet::new();
        let mut route_ptr: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        if GetIpForwardTable2(AF_UNSPEC, &mut route_ptr).is_ok() && !route_ptr.is_null() {
            let rnum = (*route_ptr).NumEntries as usize;
            let rrows = std::slice::from_raw_parts((*route_ptr).Table.as_ptr(), rnum);
            for rr in rrows {
                if rr.DestinationPrefix.PrefixLength == 0 {
                    routed_luids.insert(rr.InterfaceLuid.Value);
                }
            }
            FreeMibTable(route_ptr as *const _);
        }

        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
            return None;
        }
        let num = (*table_ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num);
        let mut out = Vec::new();
        let mut fallback = Vec::new();
        for row in rows {
            // Physical active non-loopback interfaces (Ethernet=6, Wi-Fi=71)
            if row.OperStatus == IfOperStatusUp
                && matches!(row.Type, 6 | 71)
                && row.InterfaceAndOperStatusFlags._bitfield & 0x01 != 0
            {
                let item = NicReading {
                    luid: row.InterfaceLuid.Value,
                    rx: row.InOctets,
                    tx: row.OutOctets,
                    link_bps: row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed),
                };
                if routed_luids.contains(&item.luid) {
                    out.push(item);
                } else {
                    fallback.push(item);
                }
            }
        }
        FreeMibTable(table_ptr as *const _);
        Some(if out.is_empty() { fallback } else { out })
    }
}

// ─────────────────────────── Top 5 Grouped Processes (NtQuerySystemInformation) ───────────────────────────

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut std::ffi::c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

const SYSTEM_PROCESS_INFORMATION: u32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: i32 = -1073741820; // 0xC0000004

fn grow_u64_buffer(buf: &mut Vec<u64>, target_words: usize) -> bool {
    if buf.len() >= target_words {
        return true;
    }
    let additional = target_words - buf.len();
    if buf.try_reserve(additional).is_err() {
        return false;
    }
    buf.resize(target_words, 0);
    true
}

fn sample_top_grouped_processes(
    buf: &mut Vec<u64>,
    prev_times: &mut Option<(Instant, HashMap<u32, u64>)>,
    logical_cpus: usize,
    gpu_by_pid: &HashMap<u32, f64>,
) -> Vec<ProcessGroupMetric> {
    const INITIAL_CAP_BYTES: usize = 512 * 1024;
    const MAX_CAP_BYTES: usize = 32 * 1024 * 1024;

    if buf.is_empty() && !grow_u64_buffer(buf, INITIAL_CAP_BYTES.div_ceil(8)) {
        return Vec::new();
    }
    let mut ret_len = 0u32;
    let mut status = -1i32;
    for attempt in 0..3 {
        status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut ret_len,
            )
        };
        if status != STATUS_INFO_LENGTH_MISMATCH || attempt == 2 {
            break;
        }
        let needed = (ret_len as usize).saturating_add(64 * 1024);
        if ret_len == 0 || needed > MAX_CAP_BYTES {
            return Vec::new();
        }
        if !grow_u64_buffer(buf, needed.div_ceil(8)) {
            return Vec::new();
        }
    }
    if status < 0 {
        return Vec::new();
    }

    let t_now = Instant::now();
    let mut cur_times: HashMap<u32, u64> = HashMap::new();
    // 64-bit Windows SYSTEM_PROCESS_INFORMATION offsets (documented/stable across Win10/11 x64):
    // 0x00 NextEntryOffset: u32
    // 0x04 NumberOfThreads: u32
    // 0x08 WorkingSetPrivateSize: i64
    // 0x10 HardFaultCount: u32, 0x14 NumberOfThreadsHighWatermark: u32, 0x18 CycleTime: u64
    // 0x20 CreateTime: i64, 0x28 UserTime: i64, 0x30 KernelTime: i64
    // 0x38 ImageName: UNICODE_STRING (16 bytes: len u16, max u16, pad u32, ptr u64)
    // 0x48 BasePriority: i32, pad u32
    // 0x50 UniqueProcessId: usize (u64)
    let mut raw_procs: Vec<(u32, String, u64, u64)> = Vec::new();
    let mut offset = 0usize;
    let buf_bytes = buf.len() * 8;
    let total_len = if ret_len > 0 {
        (ret_len as usize).min(buf_bytes)
    } else {
        buf_bytes
    };
    let buf_start = buf.as_ptr() as usize;
    let buf_end = buf_start + total_len;
    for _ in 0..8192 {
        if offset + 0x60 > total_len {
            break;
        }
        let base = unsafe { (buf.as_ptr() as *const u8).add(offset) };
        let next_off = unsafe { std::ptr::read_unaligned(base as *const u32) } as usize;
        let ws_priv = unsafe { std::ptr::read_unaligned(base.add(0x08) as *const i64) }.max(0) as u64;
        let user_t = unsafe { std::ptr::read_unaligned(base.add(0x28) as *const i64) }.max(0) as u64;
        let kern_t = unsafe { std::ptr::read_unaligned(base.add(0x30) as *const i64) }.max(0) as u64;
        let img = unsafe { std::ptr::read_unaligned(base.add(0x38) as *const UnicodeString) };
        let pid = unsafe { std::ptr::read_unaligned(base.add(0x50) as *const usize) } as u32;
        if pid != 0 && !img.buffer.is_null() && img.length > 0 && img.length <= 512 {
            let p_addr = img.buffer as usize;
            let byte_len = (img.length as usize) & !1;
            if p_addr >= buf_start
                && p_addr.is_multiple_of(2)
                && p_addr.checked_add(byte_len).is_some_and(|e| e <= buf_end)
            {
                let slice = unsafe { std::slice::from_raw_parts(img.buffer, byte_len / 2) };
                let name = String::from_utf16_lossy(slice);
                let cpu_t = user_t.saturating_add(kern_t);
                cur_times.insert(pid, cpu_t);
                raw_procs.push((pid, name, cpu_t, ws_priv));
            }
        }
        if next_off == 0 || !next_off.is_multiple_of(8) || offset.saturating_add(next_off) <= offset {
            break;
        }
        offset = offset.saturating_add(next_off);
    }

    let dt_100ns = prev_times
        .as_ref()
        .map(|(tp, _)| t_now.duration_since(*tp).as_secs_f64() * 10_000_000.0)
        .filter(|&dt| dt >= 2_500_000.0 && dt <= 100_000_000.0);
    let denom = dt_100ns.map(|dt| dt * (logical_cpus.max(1) as f64));
    let prev_map = prev_times.as_ref().map(|(_, m)| m);

    let mut grouped: HashMap<String, ProcessGroupMetric> = HashMap::new();
    for (pid, raw_name, cpu_t, mem) in raw_procs {
        let display = raw_name
            .strip_suffix(".exe")
            .or_else(|| raw_name.strip_suffix(".EXE"))
            .unwrap_or(&raw_name)
            .to_string();
        let key = display.to_ascii_lowercase();
        let cpu_pct = match (denom, prev_map.and_then(|m| m.get(&pid))) {
            (Some(d), Some(&pt)) if cpu_t >= pt => ((cpu_t - pt) as f64 / d * 100.0).clamp(0.0, 100.0),
            _ => 0.0,
        };
        let gpu_pct = gpu_by_pid.get(&pid).copied().unwrap_or(0.0);
        let entry = grouped.entry(key).or_insert_with(|| ProcessGroupMetric {
            name: display,
            count: 0,
            cpu_percent: 0.0,
            memory_bytes: 0,
            gpu_percent: 0.0,
        });
        entry.count += 1;
        entry.cpu_percent = (entry.cpu_percent + cpu_pct).clamp(0.0, 100.0);
        entry.memory_bytes = entry.memory_bytes.saturating_add(mem);
        entry.gpu_percent = (entry.gpu_percent + gpu_pct).clamp(0.0, 100.0);
    }

    *prev_times = Some((t_now, cur_times));

    let mut rows: Vec<ProcessGroupMetric> = grouped.into_values().collect();
    rows.sort_by(|a, b| {
        let sa = a.cpu_percent * 2.0 + a.gpu_percent * 1.5 + (a.memory_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) * 4.0;
        let sb = b.cpu_percent * 2.0 + b.gpu_percent * 1.5 + (b.memory_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) * 4.0;
        sb.total_cmp(&sa)
    });
    // Preserve all sampled groups for scrolling and metric-specific ordering.
    rows
}

// ─────────────────────────── Lightweight PDH Disk Activity ───────────────────────────

#[repr(C)]
struct PdhFmtCounterValue {
    c_status: u32,
    double_value: f64,
}

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(data_source: *const u16, user_data: usize, query: *mut isize) -> u32;
    fn PdhAddEnglishCounterW(
        query: isize,
        full_counter_path: *const u16,
        user_data: usize,
        counter: *mut isize,
    ) -> u32;
    fn PdhCollectQueryData(query: isize) -> u32;
    fn PdhGetFormattedCounterValue(
        counter: isize,
        format: u32,
        counter_type: *mut u32,
        value: *mut PdhFmtCounterValue,
    ) -> u32;
    fn PdhGetFormattedCounterArrayW(
        counter: isize,
        format: u32,
        buffer_size: *mut u32,
        item_count: *mut u32,
        item_buffer: *mut PdhFmtCounterValueItemW,
    ) -> u32;
    fn PdhCloseQuery(query: isize) -> u32;
}

#[repr(C)]
struct PdhFmtCounterValueItemW {
    sz_name: *mut u16,
    fmt_value: PdhFmtCounterValue,
}

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_MORE_DATA: u32 = 0x8000_07D2;

struct PdhDiskSampler {
    query: isize,
    pct_counter: isize,
    read_counter: isize,
    write_counter: isize,
    primed: bool,
}

unsafe impl Send for PdhDiskSampler {}

impl PdhDiskSampler {
    fn new() -> Option<Self> {
        let p_pct: Vec<u16> = "\\PhysicalDisk(_Total)\\% Disk Time\0"
            .encode_utf16()
            .collect();
        let p_read: Vec<u16> = "\\PhysicalDisk(_Total)\\Disk Read Bytes/sec\0"
            .encode_utf16()
            .collect();
        let p_write: Vec<u16> = "\\PhysicalDisk(_Total)\\Disk Write Bytes/sec\0"
            .encode_utf16()
            .collect();
        let mut query = 0isize;
        let mut pct_counter = 0isize;
        let mut read_counter = 0isize;
        let mut write_counter = 0isize;
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 || query == 0 {
                return None;
            }
            if PdhAddEnglishCounterW(query, p_pct.as_ptr(), 0, &mut pct_counter) != 0
                || pct_counter == 0
            {
                let _ = PdhCloseQuery(query);
                return None;
            }
            let _ = PdhAddEnglishCounterW(query, p_read.as_ptr(), 0, &mut read_counter);
            let _ = PdhAddEnglishCounterW(query, p_write.as_ptr(), 0, &mut write_counter);
            let _ = PdhCollectQueryData(query);
        }
        Some(Self {
            query,
            pct_counter,
            read_counter,
            write_counter,
            primed: true,
        })
    }

    fn read_counter(c: isize) -> Option<f64> {
        if c == 0 {
            return None;
        }
        let mut val = PdhFmtCounterValue {
            c_status: 1,
            double_value: 0.0,
        };
        unsafe {
            if PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut val) == 0
                && val.c_status == 0
                && val.double_value.is_finite()
            {
                return Some(val.double_value.max(0.0));
            }
        }
        None
    }

    fn sample(&mut self) -> (Option<f64>, Option<f64>, Option<f64>) {
        if !self.primed || self.query == 0 {
            return (None, None, None);
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (None, None, None);
            }
        }
        let pct = Self::read_counter(self.pct_counter).map(|v| v.clamp(0.0, 100.0));
        let r_bps = Self::read_counter(self.read_counter);
        let w_bps = Self::read_counter(self.write_counter);
        (pct, r_bps, w_bps)
    }
}

impl Drop for PdhDiskSampler {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }
}

struct GpuSampleResult {
    total_percent: f64,
    top_engine: Option<String>,
    active_pids: usize,
    by_pid: HashMap<u32, f64>,
}

/// All-Engine Windows PDH GPU utilization sampler: aggregates across 3D, Compute/CUDA, Video Decode/Encode,
/// and Copy grouped by `(LUID, phys, eng)` so busy non-3D workloads are never missed!
struct PdhGpuSampler {
    query: isize,
    counter: isize,
    buf: Vec<u64>,
}

unsafe impl Send for PdhGpuSampler {}

impl PdhGpuSampler {
    fn new() -> Option<Self> {
        let path: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage\0"
            .encode_utf16()
            .collect();
        let mut query = 0isize;
        let mut counter = 0isize;
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 || query == 0 {
                return None;
            }
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 || counter == 0 {
                let _ = PdhCloseQuery(query);
                return None;
            }
            let _ = PdhCollectQueryData(query);
        }
        Some(Self {
            query,
            counter,
            buf: Vec::new(),
        })
    }

    fn sample(&mut self) -> Option<GpuSampleResult> {
        if self.query == 0 || self.counter == 0 {
            return None;
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut buf_size = (self.buf.len() * 8) as u32;
            let mut count = 0u32;
            let mut status = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut count,
                if self.buf.is_empty() {
                    std::ptr::null_mut()
                } else {
                    self.buf.as_mut_ptr() as *mut PdhFmtCounterValueItemW
                },
            );
            if status == PDH_MORE_DATA && buf_size > 0 && buf_size <= 4 * 1024 * 1024 {
                if !grow_u64_buffer(&mut self.buf, (buf_size as usize).div_ceil(8)) {
                    return None;
                }
                buf_size = (self.buf.len() * 8) as u32;
                status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut count,
                    self.buf.as_mut_ptr() as *mut PdhFmtCounterValueItemW,
                );
            }
            let buf_bytes = self.buf.len() * 8;
            let max_items = buf_bytes / std::mem::size_of::<PdhFmtCounterValueItemW>();
            let item_count = (count as usize).min(max_items);
            if status != 0 || item_count == 0 {
                return None;
            }
            let buf_start = self.buf.as_ptr() as usize;
            let buf_end = buf_start + buf_bytes;
            let items = std::slice::from_raw_parts(
                self.buf.as_ptr() as *const PdhFmtCounterValueItemW,
                item_count,
            );
            let mut by_engine: HashMap<String, (f64, String)> = HashMap::new();
            let mut by_pid: HashMap<u32, f64> = HashMap::new();
            let mut any_valid = false;
            for it in items {
                if it.fmt_value.c_status != 0 || !it.fmt_value.double_value.is_finite() {
                    continue;
                }
                let val = it.fmt_value.double_value.max(0.0);
                any_valid = true;
                if val <= 0.01 {
                    continue;
                }
                let inst = read_wide_ptr_bounded(it.sz_name, buf_start, buf_end);
                let (pid, eng_key, eng_type) = parse_gpu_instance(&inst);
                let e = by_engine.entry(eng_key).or_insert((0.0, eng_type));
                e.0 = (e.0 + val).min(100.0);
                if let Some(p) = pid {
                    let pv = by_pid.entry(p).or_insert(0.0);
                    *pv = (*pv).max(val.min(100.0));
                }
            }
            if !any_valid {
                return None;
            }
            let mut max_pct = 0.0f64;
            let mut top_engine: Option<String> = None;
            for (_, (pct, etype)) in by_engine {
                if pct > max_pct {
                    max_pct = pct;
                    top_engine = (!etype.is_empty()).then_some(etype);
                }
            }
            let active_pids = by_pid.values().filter(|&&v| v >= 0.5).count();
            Some(GpuSampleResult {
                total_percent: max_pct.clamp(0.0, 100.0),
                top_engine,
                active_pids,
                by_pid,
            })
        }
    }
}

unsafe fn read_wide_ptr_bounded(ptr: *const u16, buf_start: usize, buf_end: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let addr = ptr as usize;
    if addr < buf_start || addr >= buf_end || !addr.is_multiple_of(2) {
        return String::new();
    }
    let max_u16 = ((buf_end - addr) / 2).min(512);
    let mut len = 0usize;
    unsafe {
        while len < max_u16 && *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

fn parse_gpu_instance(inst: &str) -> (Option<u32>, String, String) {
    // Example: "pid_1234_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D"
    let pid = inst
        .strip_prefix("pid_")
        .and_then(|s| s.split('_').next())
        .and_then(|n| n.parse::<u32>().ok());
    let eng_key = inst
        .find("_luid_")
        .map(|idx| inst[idx + 1..].to_string())
        .unwrap_or_else(|| inst.to_string());
    let eng_type = inst
        .rsplit_once("engtype_")
        .map(|(_, t)| t.to_string())
        .unwrap_or_default();
    (pid, eng_key, eng_type)
}

impl Drop for PdhGpuSampler {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_gpu_instance_extracts_pid_engine_key_and_type() {
        let (pid, key, etype) =
            parse_gpu_instance("pid_4242_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D");
        assert_eq!(pid, Some(4242));
        assert_eq!(key, "luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D");
        assert_eq!(etype, "3D");

        let (pid2, key2, etype2) =
            parse_gpu_instance("pid_100_luid_0x0_0x9_phys_0_eng_2_engtype_VideoDecode");
        assert_eq!(pid2, Some(100));
        assert_eq!(key2, "luid_0x0_0x9_phys_0_eng_2_engtype_VideoDecode");
        assert_eq!(etype2, "VideoDecode");
    }

    #[test]
    fn sample_top_grouped_processes_reuses_persistent_buffer() {
        let mut buf = Vec::new();
        let mut prev = None;
        let gpu = HashMap::new();
        let rows1 = sample_top_grouped_processes(&mut buf, &mut prev, 4, &gpu);
        assert!(!rows1.is_empty(), "live Windows host should report running process groups");
        let cap_after_first = buf.capacity();
        assert!(cap_after_first >= (512 * 1024usize).div_ceil(8));
        let ptr_after_first = buf.as_ptr();

        let rows2 = sample_top_grouped_processes(&mut buf, &mut prev, 4, &gpu);
        assert!(!rows2.is_empty());
        if buf.capacity() == cap_after_first {
            assert_eq!(buf.as_ptr(), ptr_after_first, "steady-state sampling must reuse buffer without reallocating");
        }
    }
}
