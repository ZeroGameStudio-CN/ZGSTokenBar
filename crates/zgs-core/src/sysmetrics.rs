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

pub struct SystemMetricsSampler {
    prev_cpu: Option<(u64, u64, u64)>,
    prev_net: Option<(Instant, u64, u64, u64)>, // (instant, rx, tx, max_link_bps)
    net_history: NetworkHistoryState,
    net_history_path: PathBuf,
    writer_id: String,
    last_net_save: Instant,
}

impl SystemMetricsSampler {
    pub fn new(paths: &AppPaths) -> Self {
        let hist_path = paths.network_history_path();
        let writer_id = uuid::Uuid::new_v4().simple().to_string();
        let now = Utc::now();
        let net_history = fs::read_to_string(&hist_path)
            .ok()
            .and_then(|s| serde_json::from_str::<NetworkHistoryState>(&s).ok())
            .unwrap_or_else(|| NetworkHistoryState {
                schema_version: 1,
                since: now,
                received_bytes: 0,
                sent_bytes: 0,
                saved_at: now,
                writer: writer_id.clone(),
                writer_received_bytes: 0,
                writer_sent_bytes: 0,
            });
        Self {
            prev_cpu: read_cpu_times(),
            prev_net: read_network_totals().map(|(rx, tx, _, link)| (Instant::now(), rx, tx, link)),
            net_history,
            net_history_path: hist_path,
            writer_id,
            last_net_save: Instant::now(),
        }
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
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);

        let mut net_rx_bps = None;
        let mut net_tx_bps = None;
        let mut net_util = None;
        let mut net_interfaces = 0;

        if let Some((rx, tx, count, link_bps)) = read_network_totals() {
            net_interfaces = count;
            let t_now = Instant::now();
            if let Some((t_prev, prev_rx, prev_tx, _)) = self.prev_net {
                let dt = t_now.duration_since(t_prev).as_secs_f64();
                if dt >= 0.25 && rx >= prev_rx && tx >= prev_tx {
                    let drx = rx - prev_rx;
                    let dtx = tx - prev_tx;
                    let rx_rate = drx as f64 / dt;
                    let tx_rate = dtx as f64 / dt;
                    net_rx_bps = Some(rx_rate);
                    net_tx_bps = Some(tx_rate);
                    if link_bps > 0 {
                        let bits_s = (rx_rate + tx_rate) * 8.0;
                        net_util = Some((bits_s / link_bps as f64 * 100.0).clamp(0.0, 100.0));
                    }
                    self.net_history.received_bytes = self
                        .net_history
                        .received_bytes
                        .saturating_add(drx as i64);
                    self.net_history.sent_bytes =
                        self.net_history.sent_bytes.saturating_add(dtx as i64);
                    self.net_history.writer_received_bytes = self
                        .net_history
                        .writer_received_bytes
                        .saturating_add(drx as i64);
                    self.net_history.writer_sent_bytes = self
                        .net_history
                        .writer_sent_bytes
                        .saturating_add(dtx as i64);
                    self.net_history.saved_at = now;
                    self.net_history.writer = self.writer_id.clone();

                    if self.last_net_save.elapsed().as_secs() >= 30 {
                        self.flush();
                    }
                }
            }
            self.prev_net = Some((t_now, rx, tx, link_bps));
        }

        SystemMetricsSnapshot {
            captured_at: now,
            cpu_percent,
            memory_percent: mem_pct,
            memory_used_bytes: mem_used,
            memory_total_bytes: mem_total,
            disk_percent: None,
            gpu_percent: None,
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

fn read_network_totals() -> Option<(u64, u64, usize, u64)> {
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;

    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
            return None;
        }
        let num = (*table_ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num);
        let mut rx = 0u64;
        let mut tx = 0u64;
        let mut count = 0usize;
        let mut max_link = 0u64;
        for row in rows {
            // Physical active non-loopback interfaces (Ethernet=6, Wi-Fi=71)
            if row.OperStatus == IfOperStatusUp
                && matches!(row.Type, 6 | 71)
                && row.InterfaceAndOperStatusFlags._bitfield & 0x01 != 0 // HardwareInterface
            {
                rx = rx.saturating_add(row.InOctets);
                tx = tx.saturating_add(row.OutOctets);
                max_link = max_link.max(row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed));
                count += 1;
            }
        }
        FreeMibTable(table_ptr as *const _);
        Some((rx, tx, count, max_link))
    }
}
