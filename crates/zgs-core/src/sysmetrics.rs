use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::paths::{AppPaths, atomic_write_locked};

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
    pub gpu_percent: Option<f64>,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
    pub net_util_percent: Option<f64>,
    pub net_interfaces: usize,
    pub net_total_rx_bytes: i64,
    pub net_total_tx_bytes: i64,
    pub net_since: Option<DateTime<Utc>>,
    pub logical_cpus: usize,
}

struct NicReading {
    luid: u64,
    rx: u64,
    tx: u64,
    link_bps: u64,
}

pub struct SystemMetricsSampler {
    prev_cpu: Option<(u64, u64, u64)>,
    prev_net: Option<(Instant, HashMap<u64, (u64, u64, u64)>)>,
    net_history: NetworkHistoryState,
    net_history_path: PathBuf,
    net_history_write_protected: bool,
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
            match fs::read_to_string(&hist_path)
                .ok()
                .and_then(|s| serde_json::from_str::<NetworkHistoryState>(&s).ok())
            {
                Some(h) => (h, false),
                // Protect unreadable/corrupt existing history file rather than overwriting with zeros!
                None => (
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
        Self {
            prev_cpu: read_cpu_times(),
            prev_net,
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
        let disk_percent = self.pdh_disk.as_mut().and_then(|d| d.sample());
        let gpu_percent = self.pdh_gpu.as_mut().and_then(|g| g.sample());
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);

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

                        if self.last_net_save.elapsed().as_secs() >= 30 {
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
            gpu_percent,
            net_rx_bps,
            net_tx_bps,
            net_util_percent: net_util,
            net_interfaces,
            net_total_rx_bytes: self.net_history.received_bytes,
            net_total_tx_bytes: self.net_history.sent_bytes,
            net_since: Some(self.net_history.since),
            logical_cpus,
        }
    }

    pub fn flush(&mut self) {
        if self.net_history_write_protected {
            return;
        }
        self.last_net_save = Instant::now();
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.net_history) {
            let _ = atomic_write_locked(&self.net_history_path, &bytes);
        }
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
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;

    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
            return None;
        }
        let num = (*table_ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num);
        let mut out = Vec::new();
        for row in rows {
            // Physical active non-loopback interfaces (Ethernet=6, Wi-Fi=71)
            if row.OperStatus == IfOperStatusUp
                && matches!(row.Type, 6 | 71)
                && row.InterfaceAndOperStatusFlags._bitfield & 0x01 != 0
            {
                out.push(NicReading {
                    luid: row.InterfaceLuid.Value,
                    rx: row.InOctets,
                    tx: row.OutOctets,
                    link_bps: row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed),
                });
            }
        }
        FreeMibTable(table_ptr as *const _);
        Some(out)
    }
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
    counter: isize,
    primed: bool,
}

unsafe impl Send for PdhDiskSampler {}

impl PdhDiskSampler {
    fn new() -> Option<Self> {
        let path: Vec<u16> = "\\PhysicalDisk(_Total)\\% Disk Time\0"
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
            primed: true,
        })
    }

    fn sample(&mut self) -> Option<f64> {
        if !self.primed || self.query == 0 || self.counter == 0 {
            return None;
        }
        let mut val = PdhFmtCounterValue {
            c_status: 1,
            double_value: 0.0,
        };
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            if PdhGetFormattedCounterValue(
                self.counter,
                PDH_FMT_DOUBLE,
                std::ptr::null_mut(),
                &mut val,
            ) != 0
                || val.c_status != 0
                || !val.double_value.is_finite()
            {
                return None;
            }
        }
        Some(val.double_value.clamp(0.0, 100.0))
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

/// Lightweight Windows PDH GPU Engine 3D utilization sampler (fail-open `None`, zero extra deps).
struct PdhGpuSampler {
    query: isize,
    counter: isize,
    buf: Vec<u8>,
}

unsafe impl Send for PdhGpuSampler {}

impl PdhGpuSampler {
    fn new() -> Option<Self> {
        let path: Vec<u16> = "\\GPU Engine(*engtype_3D)\\Utilization Percentage\0"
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

    fn sample(&mut self) -> Option<f64> {
        if self.query == 0 || self.counter == 0 {
            return None;
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut buf_size = self.buf.len() as u32;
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
            if status == PDH_MORE_DATA && buf_size > 0 && buf_size <= 2 * 1024 * 1024 {
                self.buf.resize(buf_size as usize, 0);
                status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut count,
                    self.buf.as_mut_ptr() as *mut PdhFmtCounterValueItemW,
                );
            }
            if status != 0 || count == 0 {
                return None;
            }
            let items = std::slice::from_raw_parts(
                self.buf.as_ptr() as *const PdhFmtCounterValueItemW,
                count as usize,
            );
            let mut sum = 0.0f64;
            let mut any_valid = false;
            for it in items {
                if it.fmt_value.c_status == 0 && it.fmt_value.double_value.is_finite() {
                    sum += it.fmt_value.double_value.max(0.0);
                    any_valid = true;
                }
            }
            any_valid.then(|| sum.clamp(0.0, 100.0))
        }
    }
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
