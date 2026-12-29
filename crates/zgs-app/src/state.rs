use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

pub(crate) fn read_state(lock: &RwLock<SharedAppState>) -> RwLockReadGuard<'_, SharedAppState> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn write_state(lock: &RwLock<SharedAppState>) -> RwLockWriteGuard<'_, SharedAppState> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

use chrono::{DateTime, Local, Utc};
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use zgs_core::PRODUCT_VERSION;
use zgs_core::activity::{UsageActivitySnapshot, detect_usage_activity};
use zgs_core::ipc::{
    ApiRequestEnvelope, ApiResponseEnvelope, UiBounds, WindowInspection,
    current_session_pipe_name, spawn_pipe_server,
};
use zgs_core::ledger::{UnifiedTokenLedger, UnifiedTokenSummary};
use zgs_core::paths::{AppPaths, sha256_hex};
use zgs_core::providers::accounts::{
    CodexAccountRow, list_cockpit_accounts, manage_codex_accounts, manage_provider_accounts,
    sync_cockpit_accounts,
};
use zgs_core::providers::strategy::{
    CodexAccountAdvice, QuotaAlertEvent, QuotaMilestoneTracker,
    QuotaSnapshotStabilizer, recommend_codex_accounts,
};
use zgs_core::providers::{QuotaEngine, QuotaSnapshot, dock_account_counts};
#[cfg(test)]
use zgs_core::providers::QuotaWindow;
use zgs_core::rate::LiveOutputRate;
use zgs_core::router::{RouterClient, RouterDayBucket, RouterHistoryMeta, RouterOverview};
use zgs_core::scanner::{ConversationTurn, UnifiedConversationScanner};
use zgs_core::settings::{
    AppSettings, MODULE_ROUTER, MODULE_SYSTEM_METRICS, apply_startup_registration,
    provider_module_id,
};
use zgs_core::sysmetrics::{SystemMetricsSampler, SystemMetricsSnapshot};
use zgs_core::updates::{ReleaseUpdateInfo, check_latest_release};

use crate::dock::{DockHitZone, DockLayout, PreviewCard, PreviewRenderer, PreviewState, PreviewTarget};

pub const WM_STATE_UPDATED: u32 = WM_APP + 1;
pub const WM_UI_COMMAND: u32 = WM_APP + 2;

#[derive(Debug, Clone)]
pub enum UiCommand {
    OpenPanel {
        view: String,
        pin: bool,
        focus_card_key: Option<String>,
    },
    HidePanel,
    SyncPlacement,
    ShowBalloon(QuotaAlertEvent),
    PickCodexImportFiles,
    ExportRouterCsv(String),
    OpenUrl(String),
    Quit,
}

#[derive(Debug, Clone)]
pub struct DockRingItem {
    pub card_key: String,
    pub provider: String,
    pub accent: String,
    pub remaining_percent: Option<f64>,
    pub secondary_remaining_percent: Option<f64>,
    pub expected_remaining_percent: Option<f64>,
    pub account_index: Option<usize>,
    pub pace_warning: bool,
    pub weekly_blocked: bool,
    pub has_error: bool,
    pub in_use: bool,
    pub balance_text: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DockRenderModel {
    pub collapsed: bool,
    pub show_collapse_overflow: bool,
    pub palette: String,
    pub block_order: Vec<String>,
    pub area_layouts: BTreeMap<String, (bool, Option<i32>)>,
    pub hovered_zone: Option<DockHitZone>,
    pub pressed_zone: Option<DockHitZone>,
    pub visible_rings: Vec<DockRingItem>,
    pub hidden_ring_count: usize,
    pub overflow_urgent: bool,
    pub dragging_block_id: Option<String>,
    pub block_drop_guide_x: Option<f32>,
    pub dragging_window: bool,
    pub router_enabled: bool,
    pub router_state: String,
    pub router_attention: bool,
    pub router_queued: i64,
    pub show_system: bool,
    pub cpu_pct: Option<f64>,
    pub mem_pct: Option<f64>,
    pub disk_pct: Option<f64>,
    pub gpu_pct: Option<f64>,
    pub net_pct: Option<f64>,
    pub tok_per_sec: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct WindowRuntimeSnapshot {
    pub hwnd: isize,
    pub visible: bool,
    pub bounds: UiBounds,
    pub dpi: u32,
    pub embedded: bool,
    pub embed_status: String,
    pub last_embed_failure: Option<String>,
    pub last_detach_at: Option<chrono::DateTime<Utc>>,
    pub last_detach_reason: Option<String>,
    pub remote_session: bool,
    pub panel_visible: bool,
    pub preview_visible: bool,
    pub panel_view: String,
    pub block_bounds: Vec<(String, UiBounds)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DomainRevs {
    pub live: u64,
    pub ledger: u64,
    pub quota: u64,
    pub router: u64,
    pub settings: u64,
    pub accounts: u64,
    pub operation: u64,
}

#[derive(Debug, Clone, Default)]
pub struct OperationStatus {
    pub id: u64,
    pub kind: String,
    pub status: String, // "idle" | "pending" | "success" | "error"
    pub message: String,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub struct ImportPreviewState {
    pub open: bool,
    pub files: Vec<String>,
    pub accounts: Vec<CodexAccountRow>,
    pub skipped: usize,
    pub error: Option<String>,
}

/// Shared single-flight coordinator flags & coalescing state (lock-free atomics).
pub struct RuntimeCoords {
    pub state_dirty: AtomicBool,
    pub system_preview_active: AtomicBool,
    pub reset_sys_baselines: AtomicBool,
    pub activity_refresh_needed: AtomicBool,
    pub shutdown: AtomicBool,
    pub shutdown_notify: tokio::sync::Notify,
    pub ledger_active: AtomicBool,
    pub ledger_done: Arc<(Mutex<bool>, Condvar)>,
    pub quota_in_flight: AtomicBool,
    pub quota_pending_rerun: AtomicBool,
    pub quota_user_initiated: AtomicBool,
    pub quota_force_refresh: AtomicBool,
    pub sync_in_flight: AtomicBool,
    pub router_hist_seq: AtomicU64,
    pub op_seq: AtomicU64,
    pub quota_wake: tokio::sync::Notify,
    pub milestone_tracker: Mutex<QuotaMilestoneTracker>,
    pub milestone_primed: AtomicBool,
    pub stabilizer: Arc<Mutex<QuotaSnapshotStabilizer>>,
}

impl Default for RuntimeCoords {
    fn default() -> Self {
        Self {
            state_dirty: AtomicBool::new(false),
            system_preview_active: AtomicBool::new(false),
            reset_sys_baselines: AtomicBool::new(false),
            activity_refresh_needed: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            shutdown_notify: tokio::sync::Notify::new(),
            ledger_active: AtomicBool::new(false),
            ledger_done: Arc::new((Mutex::new(false), Condvar::new())),
            quota_in_flight: AtomicBool::new(false),
            quota_pending_rerun: AtomicBool::new(false),
            quota_user_initiated: AtomicBool::new(false),
            quota_force_refresh: AtomicBool::new(false),
            sync_in_flight: AtomicBool::new(false),
            router_hist_seq: AtomicU64::new(0),
            op_seq: AtomicU64::new(0),
            quota_wake: tokio::sync::Notify::new(),
            milestone_tracker: Mutex::new(QuotaMilestoneTracker::default()),
            milestone_primed: AtomicBool::new(false),
            stabilizer: Arc::new(Mutex::new(QuotaSnapshotStabilizer::default())),
        }
    }
}

/// Session-only, observed usage. Never persist home names or attribute an
/// entire platform's ledger to one subscription.
#[derive(Default, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowSample {
    #[serde(skip)]
    cycle: String,
    #[serde(skip)]
    initial: f64,
    #[serde(skip)]
    last: f64,
    pub observed: i64,
    pub capacity: Option<i64>,
}

impl WindowSample {
    fn record(&mut self, cycle: String, used: f64, delta: i64) {
        if self.cycle != cycle || used < self.last {
            *self = Self { cycle, initial: used, last: used, ..Default::default() };
            return;
        }
        self.observed = self.observed.saturating_add(delta);
        if used > self.last && used - self.initial >= 2.0 && self.observed > 0 {
            self.capacity = Some((self.observed as f64 * 100. / (used - self.initial)).round() as i64);
        }
        self.last = used;
    }
}

pub struct SharedAppState {
    pub paths: AppPaths,
    pub build_id: Option<String>,
    pub settings: AppSettings,
    pub settings_write_protected: bool,
    pub last_topology_key: String,
    pub activity: UsageActivitySnapshot,
    samples: BTreeMap<String, BTreeMap<String, WindowSample>>,
    pub quota: QuotaSnapshot,
    pub codex_advice: Vec<CodexAccountAdvice>,
    pub codex_accounts_cache: Vec<CodexAccountRow>,
    pub codex_accounts_total: usize,
    pub tokens: UnifiedTokenSummary,
    pub live_rate: LiveOutputRate,
    pub turns: Vec<ConversationTurn>,
    pub model_speeds: Vec<Value>,
    pub scanned_bytes: u64,
    pub system: SystemMetricsSnapshot,
    pub router: RouterOverview,
    pub router_project_key: String,
    pub router_slot_id: String,
    pub router_scoped_days: Vec<RouterDayBucket>,
    pub router_history_mode: bool,
    pub router_details_mode: bool,
    pub router_history_category: String,
    pub router_history_outcome: String,
    pub router_history_query: String,
    pub router_history_offset: usize,
    pub router_history_items: Vec<Value>,
    pub router_history_total: usize,
    pub router_history_meta: RouterHistoryMeta,
    pub router_history_loading: bool,
    pub focus_card_key: Option<String>,
    pub import_preview: ImportPreviewState,
    pub operation: OperationStatus,
    pub available_update: Option<ReleaseUpdateInfo>,
    pub adaptive_ring_cap: Option<usize>,
    pub ring_offset: usize,
    pub ring_wheel: i32,
    pub window: WindowRuntimeSnapshot,
    pub preview: PreviewState,
    pub revs: DomainRevs,
    pub ui_revision: i64,
    pub config_revision: i64,
    pub pending_commands: Vec<UiCommand>,
    pub coords: Arc<RuntimeCoords>,
}

static SETTINGS_WRITER: Mutex<()> = Mutex::new(());

/// Recompute `SharedAppState::adaptive_ring_cap` for taskbar docking:
/// - Clears `adaptive_ring_cap` when undocked, when inline-expanded (`glass_dock_expanded`), or
///   when no valid `>= 96 DIP` taskbar gap reading exists so stale `Some(0)` caps never linger.
/// - In collapsed mode, floors the adaptive cap at `min(in_use_count, configured_max)` so active
///   in-use accounts are never crushed to 0 rings on narrow / RDP taskbars.
pub fn apply_adaptive_taskbar_ring_cap<F>(
    s: &mut SharedAppState,
    clear_lw: Option<i32>,
    docked: bool,
    expanded: bool,
    is_dragging: bool,
    measure_width_for_cap: F,
) -> bool
where
    F: Fn(&SharedAppState, usize) -> i32,
{
    if !docked || expanded {
        if s.adaptive_ring_cap.is_some() {
            s.adaptive_ring_cap = None;
            return true;
        }
        return false;
    }
    if is_dragging {
        return false;
    }
    let Some(budget) = clear_lw.filter(|&w| w >= 96) else {
        if s.adaptive_ring_cap.is_some() {
            s.adaptive_ring_cap = None;
            return true;
        }
        return false;
    };
    let configured_max = s.settings.glass_dock_max_rings.clamp(1, 12) as usize;
    let min_in_use = s.eligible_in_use_ring_count().min(configured_max);
    let cur_cap = s.adaptive_ring_cap;
    let cur_eff = cur_cap
        .unwrap_or(configured_max)
        .clamp(min_in_use, configured_max);
    let cur_w = measure_width_for_cap(s, cur_eff);

    let next_cap = if cur_w > budget && cur_eff > min_in_use {
        let mut chosen = min_in_use;
        for c in (min_in_use..cur_eff).rev() {
            if measure_width_for_cap(s, c) <= budget {
                chosen = c;
                break;
            }
        }
        if chosen >= configured_max {
            None
        } else {
            Some(chosen)
        }
    } else if cur_cap.is_some() && cur_eff < configured_max {
        // 16 DIP hysteresis prevents oscillation when taskbar items subtly shift width
        let expand_budget = budget - 16;
        let mut best = cur_eff;
        for c in (cur_eff + 1)..=configured_max {
            if measure_width_for_cap(s, c) <= expand_budget {
                best = c;
            } else {
                break;
            }
        }
        if best >= configured_max {
            None
        } else {
            Some(best)
        }
    } else if cur_cap.is_some_and(|c| c < min_in_use) {
        if min_in_use >= configured_max {
            None
        } else {
            Some(min_in_use)
        }
    } else {
        cur_cap
    };

    if next_cap != cur_cap {
        s.adaptive_ring_cap = next_cap;
        true
    } else {
        false
    }
}

impl SharedAppState {
    pub fn new(paths: AppPaths) -> Self {
        let (settings, settings_write_protected) = AppSettings::load_or_default(&paths);
        if !settings_write_protected && settings.open_at_login && !paths.isolated_data_root {
            if let Ok(exe) = std::env::current_exe() {
                apply_startup_registration(true, &exe);
            }
        }
        let build_id = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| sha256_hex(&b));
        let engine = QuotaEngine::new(paths.clone());
        let quota = engine.load_cached();
        let codex_advice = recommend_codex_accounts(&quota.cards, Utc::now());
        let activity = if paths.isolated_data_root {
            UsageActivitySnapshot::default()
        } else {
            detect_usage_activity(&paths)
        };
        let initial_op = if settings_write_protected {
            let zh = settings.locale.to_ascii_lowercase().starts_with("zh");
            OperationStatus {
                id: 1,
                kind: "settingsProtection".into(),
                status: "error".into(),
                message: if zh {
                    "settings.json 损坏或版本过高，已自动备份并进入只读保护模式".into()
                } else {
                    "settings.json unreadable or newer schema; backed up and entered write-protected mode".into()
                },
                updated_at: Some(Utc::now()),
            }
        } else {
            OperationStatus::default()
        };
        Self {
            paths,
            build_id,
            settings,
            settings_write_protected,
            last_topology_key: String::new(),
            activity,
            samples: Default::default(),
            quota,
            codex_advice,
            codex_accounts_cache: Vec::new(),
            codex_accounts_total: 0,
            tokens: UnifiedTokenSummary::default(),
            live_rate: LiveOutputRate::default(),
            turns: Vec::new(),
            model_speeds: Vec::new(),
            scanned_bytes: 0,
            system: SystemMetricsSnapshot::default(),
            router: RouterOverview::default(),
            router_project_key: "all".into(),
            router_slot_id: String::new(),
            router_scoped_days: Vec::new(),
            router_history_mode: false,
            router_details_mode: false,
            router_history_category: "all".into(),
            router_history_outcome: "all".into(),
            router_history_query: String::new(),
            router_history_offset: 0,
            router_history_items: Vec::new(),
            router_history_total: 0,
            router_history_meta: RouterHistoryMeta::default(),
            router_history_loading: false,
            focus_card_key: None,
            import_preview: ImportPreviewState::default(),
            operation: initial_op,
            available_update: None,
            adaptive_ring_cap: None,
            ring_offset: 0,
            ring_wheel: 0,
            preview: PreviewState::default(),
            window: WindowRuntimeSnapshot {
                dpi: 96,
                ..Default::default()
            },
            revs: DomainRevs {
                live: 1,
                ledger: 1,
                quota: 1,
                router: 1,
                settings: 1,
                accounts: 1,
                operation: 1,
            },
            ui_revision: 1,
            config_revision: 1,
            pending_commands: Vec::new(),
            coords: Arc::new(RuntimeCoords::default()),
        }
    }

    /// Detect distinct Antigravity quota window group labels from live/cached AGY cards.
    pub fn detect_agy_groups(&self) -> Vec<String> {
        let mut groups = Vec::new();
        let mut push_uniq = |s: &str| {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !groups.iter().any(|g: &String| g.eq_ignore_ascii_case(trimmed)) {
                groups.push(trimmed.to_string());
            }
        };
        for c in &self.quota.cards {
            if c.provider != "antigravity" {
                continue;
            }
            for w in &c.windows {
                let lbl = w.label.trim();
                let low = lbl.to_ascii_lowercase();
                if low.contains("argon") {
                    push_uniq("Argon");
                } else if low.contains("gemini") {
                    push_uniq("Gemini Models");
                } else if low.contains("claude") || low.contains("gpt") {
                    push_uniq("Claude/GPT");
                } else if !lbl.is_empty() && lbl != "5h" && lbl != "7d" {
                    let base = lbl.split('(').next().unwrap_or(lbl).trim();
                    push_uniq(base);
                }
            }
        }
        groups
    }

    pub fn save_topology_placement(&mut self, topology_key: &str) {
        if topology_key.trim().is_empty() || self.settings_write_protected {
            return;
        }
        let mut map = self
            .settings
            .extra
            .get("placementProfiles")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let profile = json!({
            "taskbarDocked": self.settings.taskbar_docked,
            "dockTaskbarX": self.settings.extra.get("dockTaskbarX").and_then(|v| v.as_i64()),
            "dockTaskbarMonitor": self.settings.extra.get("dockTaskbarMonitor").and_then(|v| v.as_str()),
            "windowX": self.settings.window_x,
            "windowY": self.settings.window_y,
            "updatedAt": Utc::now().timestamp(),
        });
        map.insert(topology_key.to_string(), profile);
        while map.len() > 32 {
            let oldest = map
                .iter()
                .filter(|(k, v)| !k.starts_with("topology-v1:") && v.get("updatedAt").is_some())
                .min_by_key(|(_, v)| v.get("updatedAt").and_then(|x| x.as_i64()).unwrap_or(0))
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) if k != topology_key => {
                    map.remove(&k);
                }
                _ => break,
            }
        }
        self.settings
            .extra
            .insert("placementProfiles".into(), Value::Object(map));
    }

    pub fn restore_topology_placement(&mut self, topology_key: &str) -> bool {
        let Some(prof) = self
            .settings
            .extra
            .get("placementProfiles")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(topology_key))
            .cloned()
        else {
            return false;
        };
        if let Some(docked) = prof.get("taskbarDocked").and_then(|v| v.as_bool()) {
            self.settings.taskbar_docked = docked;
        }
        match prof.get("dockTaskbarX").and_then(|v| v.as_i64()) {
            Some(x) => {
                self.settings.extra.insert("dockTaskbarX".into(), json!(x));
            }
            None => {
                self.settings.extra.remove("dockTaskbarX");
            }
        }
        match prof.get("dockTaskbarMonitor").and_then(|v| v.as_str()) {
            Some(m) if !m.is_empty() => {
                self.settings
                    .extra
                    .insert("dockTaskbarMonitor".into(), json!(m));
            }
            _ => {
                self.settings.extra.remove("dockTaskbarMonitor");
            }
        }
        self.settings.window_x = prof.get("windowX").and_then(|v| v.as_i64()).map(|x| x as i32);
        self.settings.window_y = prof.get("windowY").and_then(|v| v.as_i64()).map(|y| y as i32);
        true
    }

    pub fn set_operation(&mut self, kind: &str, status: &str, message: impl Into<String>) {
        let id = self.coords.op_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.operation = OperationStatus {
            id,
            kind: kind.to_string(),
            status: status.to_string(),
            message: message.into(),
            updated_at: Some(Utc::now()),
        };
        self.revs.operation += 1;
    }

    pub fn is_zh(&self) -> bool {
        self.settings
            .locale
            .get(..2)
            .is_some_and(|p| p.eq_ignore_ascii_case("zh"))
    }

    pub fn dock_model(&self) -> DockRenderModel {
        self.dock_model_with_drag(None, None, None, None, false)
    }

    pub fn dock_model_for_cap(&self, cap_override: Option<usize>) -> DockRenderModel {
        self.build_dock_model(None, None, None, None, false, cap_override)
    }

    pub fn dock_model_with_drag(
        &self,
        hovered_zone: Option<DockHitZone>,
        pressed_zone: Option<DockHitZone>,
        dragging_block_id: Option<String>,
        block_drop_guide_x: Option<f32>,
        dragging_window: bool,
    ) -> DockRenderModel {
        self.build_dock_model(
            hovered_zone,
            pressed_zone,
            dragging_block_id,
            block_drop_guide_x,
            dragging_window,
            self.adaptive_ring_cap,
        )
    }

    fn effective_collapsed_ring_cap(&self, cap_override: Option<usize>) -> usize {
        let mut max_rings = self.settings.glass_dock_max_rings.clamp(1, 12) as usize;
        if self.settings.taskbar_docked && !self.settings.glass_dock_expanded {
            if let Some(cap) = cap_override {
                max_rings = max_rings.min(cap);
            }
        }
        if let Some(cap) = self
            .settings
            .mini_area("accounts")
            .1
            .map(|w| ((w - 24) / 32).max(1) as usize)
        {
            max_rings = max_rings.min(cap);
        }
        max_rings
    }

    fn build_dock_model(
        &self,
        hovered_zone: Option<DockHitZone>,
        pressed_zone: Option<DockHitZone>,
        dragging_block_id: Option<String>,
        block_drop_guide_x: Option<f32>,
        dragging_window: bool,
        cap_override: Option<usize>,
    ) -> DockRenderModel {
        let areas: BTreeMap<_, _> = zgs_core::settings::DEFAULT_DOCK_BLOCK_ORDER
            .iter()
            .map(|&id| (id.to_owned(), self.settings.mini_area(id)))
            .collect();
        let limit = areas["accounts"].1.map(|w| ((w - 24) / 32).max(1) as usize);
        let max_rings = self.effective_collapsed_ring_cap(cap_override);
        let (in_use_rings, unused_rings) = self.partition_eligible_dock_rings();
        let (collapsed_visible, collapsed_hidden) =
            select_collapsed_rings(&in_use_rings, &unused_rings, max_rings);
        let collapsed_hidden_count = collapsed_hidden.len();

        let (visible_rings, hidden_ring_count, overflow_urgent, show_collapse_overflow) = if !self
            .settings
            .use_taskbar_rings
            || areas["accounts"].0
        {
            (Vec::new(), 0, false, false)
        } else if self.settings.glass_dock_expanded {
            let mut all_vis: Vec<DockRingItem> = Vec::with_capacity(in_use_rings.len() + unused_rings.len());
            all_vis.extend(in_use_rings.into_iter().map(|(item, _)| item));
            all_vis.extend(unused_rings.into_iter().map(|(item, _)| item));
            // Expanded mode is an explicit user override to view rings inline; only honor the
            // user's explicit `mini width accounts` limit (up to 12), never crushing to 1 via
            // `adaptive_ring_cap`.
            let cap = limit.unwrap_or(12).clamp(1, 12);
            let total_rings = all_vis.len();
            let start = self.ring_offset.min(total_rings.saturating_sub(cap));
            let visible: Vec<DockRingItem> = all_vis.into_iter().skip(start).take(cap).collect();
            let offscreen_count = total_rings.saturating_sub(visible.len());
            (visible, offscreen_count, false, true)
        } else {
            let urgent = collapsed_hidden.iter().any(|(_, u)| *u);
            (collapsed_visible, collapsed_hidden_count, urgent, false)
        };

        DockRenderModel {
            collapsed: self.settings.mini_provider_area_collapsed,
            show_collapse_overflow,
            palette: self.settings.background_palette.clone(),
            block_order: self.settings.dock_block_order.clone(),
            area_layouts: areas,
            hovered_zone,
            pressed_zone,
            visible_rings,
            hidden_ring_count,
            overflow_urgent,
            dragging_block_id,
            block_drop_guide_x,
            dragging_window,
            router_enabled: self.settings.is_module_enabled(MODULE_ROUTER, false),
            router_state: if self.router.available {
                self.router.state.clone()
            } else if self.router.stale {
                "unknown".into()
            } else {
                "unavailable".into()
            },
            router_attention: self.router.attention || self.router.stale,
            router_queued: self.router.queued_count,
            show_system: self.settings.is_module_enabled(MODULE_SYSTEM_METRICS, true),
            cpu_pct: self.system.cpu_percent,
            mem_pct: self.system.memory_percent,
            disk_pct: self.system.disk_percent,
            gpu_pct: self.system.gpu_percent,
            net_pct: self.system.net_util_percent,
            tok_per_sec: self.live_rate.total_tok_s,
        }
    }

    fn card_passes_dock_filters(
        &self,
        card: &zgs_core::providers::QuotaCard,
        codex_tiers: &[String],
        agy_tiers: &[String],
    ) -> bool {
        if !self.settings.is_provider_card_enabled(&card.provider) {
            return false;
        }
        let dock_id = card.dock_item_id();
        if self.settings.is_dock_item_hidden(
            &card.provider,
            &card.key,
            &dock_id,
            card.selector.as_deref(),
        ) {
            return false;
        }
        let tier = card
            .badge
            .as_deref()
            .map(normalize_tier_name)
            .unwrap_or("other");
        if card.provider == "codex" && !codex_tiers.iter().any(|t| t == tier) {
            return false;
        }
        if card.provider == "antigravity" && !agy_tiers.iter().any(|t| t == tier) {
            return false;
        }
        true
    }

    fn partition_eligible_dock_rings(&self) -> (Vec<(DockRingItem, bool)>, Vec<(DockRingItem, bool)>) {
        let codex_tiers = self.settings.visible_tiers("codex");
        let agy_tiers = self.settings.visible_tiers("antigravity");
        let now = Utc::now();

        let mut eligible: Vec<(DockRingItem, bool, bool)> = Vec::new();
        let mut provider_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for card in &self.quota.cards {
            if !self.card_passes_dock_filters(card, &codex_tiers, &agy_tiers) {
                continue;
            }
            let mode = self.settings.ring_window_mode_for(&card.provider);
            let (primary_w, secondary_w) =
                card.select_primary_and_secondary(mode, &self.settings.antigravity_primary_group);
            let rem = primary_w.and_then(|w| w.remaining_percent());
            let sec_rem = secondary_w.and_then(|w| w.remaining_percent());
            let expected_remaining_percent = primary_w.and_then(|w| {
                if rem.is_none_or(|r| r <= 0.0) || w.duration_seconds <= 0 {
                    return None;
                }
                let resets = w.resets_at?;
                let secs_left = (resets - now).num_seconds();
                if secs_left <= 0 {
                    return None;
                }
                Some(((secs_left as f64) / (w.duration_seconds as f64) * 100.0).clamp(0.0, 100.0))
            });
            let pace_warning = primary_w
                .and_then(|w| w.pace.as_ref())
                .is_some_and(|p| p.status != "safe");
            let weekly_blocked = card.windows_for_group(&self.settings.antigravity_primary_group).iter().any(|w| {
                w.pace
                    .as_ref()
                    .is_some_and(|p| p.status == "weekly_blocked")
            });
            let in_use = self.activity.is_card_in_use(card);
            if rem.is_some() || card.balance_text.is_some() || card.active || in_use {
                let urgent = rem.is_some_and(|r| r < 20.0) || card.error.is_some();
                *provider_counts.entry(card.provider.as_str()).or_default() += 1;
                let item = DockRingItem {
                    card_key: card.key.clone(),
                    provider: card.provider.clone(),
                    accent: card.accent.clone(),
                    remaining_percent: rem,
                    secondary_remaining_percent: sec_rem,
                    expected_remaining_percent,
                    account_index: None,
                    pace_warning,
                    weekly_blocked,
                    has_error: card.error.is_some(),
                    in_use,
                    balance_text: card.balance_text.clone(),
                };
                eligible.push((item, urgent, in_use));
            }
        }

        let mut seen_by_provider: BTreeMap<String, usize> = BTreeMap::new();
        let mut in_use_rings = Vec::new();
        let mut unused_rings = Vec::new();
        for (mut item, urgent, in_use) in eligible {
            if provider_counts.get(item.provider.as_str()).copied().unwrap_or(0) > 1 {
                let idx = seen_by_provider.entry(item.provider.clone()).or_default();
                *idx += 1;
                item.account_index = Some(*idx);
            }
            if in_use {
                in_use_rings.push((item, urgent));
            } else {
                unused_rings.push((item, urgent));
            }
        }
        (in_use_rings, unused_rings)
    }

    pub fn scroll_accounts(&mut self, rows: isize) -> bool {
        if !self.settings.glass_dock_expanded || !self.settings.use_taskbar_rings {
            return false;
        }
        let (folded, width) = self.settings.mini_area("accounts");
        if folded {
            return false;
        }
        let cap = width
            .map(|w| ((w - 24) / 32).max(1) as usize)
            .unwrap_or(12)
            .clamp(1, 12);
        let (used, idle) = self.partition_eligible_dock_rings();
        let total = used.len() + idle.len();
        let max = total.saturating_sub(cap.min(total));
        let old = self.ring_offset.min(max);
        self.ring_offset = old.saturating_add_signed(rows).min(max);
        self.ring_offset != old
    }

    pub fn eligible_in_use_ring_count(&self) -> usize {
        let codex_tiers = self.settings.visible_tiers("codex");
        let agy_tiers = self.settings.visible_tiers("antigravity");
        self.quota
            .cards
            .iter()
            .filter(|card| {
                self.card_passes_dock_filters(card, &codex_tiers, &agy_tiers)
                    && self.activity.is_card_in_use(card)
            })
            .count()
    }

    pub fn collapsed_overflow_stats(&self) -> (usize, usize) {
        let max_rings = self.effective_collapsed_ring_cap(self.adaptive_ring_cap);
        let (in_use_rings, unused_rings) = self.partition_eligible_dock_rings();
        let in_use_count = in_use_rings.len();
        let (_, collapsed_hidden) = select_collapsed_rings(&in_use_rings, &unused_rings, max_rings);
        (in_use_count, collapsed_hidden.len())
    }

    /// Build a view-scoped versioned JSON patch containing ONLY the active view's changed domains
    /// (plus lightweight `settings`/`operation`). Opening Router never serializes 48 usage turns,
    /// 84-day heatmaps, or 15 quota cards on the UI thread!
    pub fn build_webview_patch(
        &self,
        view: &str,
        pinned: bool,
        sent: &mut DomainRevs,
        force_send: bool,
    ) -> Option<String> {
        let mut parts = serde_json::Map::new();
        let need_live = view == "usage";
        let need_ledger = view == "usage";
        let need_quota = view == "quota";
        let need_router = view == "router";
        let need_accounts = view == "settings";

        if need_live && self.revs.live != sent.live {
            sent.live = self.revs.live;
            parts.insert(
                "live".into(),
                json!({
                    "rev": self.revs.live,
                    "value": {
                        "liveRate": self.live_rate,
                        "turns": self.turns,
                        "modelSpeeds": self.model_speeds,
                        "system": self.system,
                    }
                }),
            );
        }
        if need_ledger && self.revs.ledger != sent.ledger {
            sent.ledger = self.revs.ledger;
            parts.insert(
                "ledger".into(),
                json!({
                    "rev": self.revs.ledger,
                    "value": self.tokens,
                }),
            );
        }
        if need_quota && (self.revs.quota != sent.quota || self.revs.settings != sent.settings) {
            let model = self.dock_model();
            let visible_keys: std::collections::HashSet<&str> = model
                .visible_rings
                .iter()
                .map(|r| r.card_key.as_str())
                .collect();
            let codex_tiers = self.settings.visible_tiers("codex");
            let agy_tiers = self.settings.visible_tiers("antigravity");
            let card_meta: BTreeMap<String, Value> = self
                .quota
                .cards
                .iter()
                .map(|c| {
                    let did = c.dock_item_id();
                    let hidden = self.settings.is_dock_item_hidden(
                        &c.provider,
                        &c.key,
                        &did,
                        c.selector.as_deref(),
                    );
                    let enabled = self.settings.is_provider_card_enabled(&c.provider);
                    let tier_ok = {
                        let t = c
                            .badge
                            .as_deref()
                            .map(normalize_tier_name)
                            .unwrap_or("other");
                        match c.provider.as_str() {
                            "codex" => codex_tiers.iter().any(|x| x == t),
                            "antigravity" => agy_tiers.iter().any(|x| x == t),
                            _ => true,
                        }
                    };
                    let dock_status = if hidden {
                        "hidden"
                    } else if !enabled {
                        "disabled"
                    } else if !tier_ok {
                        "tier_filtered"
                    } else if visible_keys.contains(c.key.as_str()) {
                        "visible"
                    } else {
                        "overflow"
                    };
                    (
                        c.key.clone(),
                        json!({
                            "dockId": did,
                            "hidden": hidden,
                            "dockStatus": dock_status,
                            "inUse": self.activity.is_card_in_use(c),
                            "windowSamples": self.samples.get(&c.key),
                        }),
                    )
                })
                .collect();
            sent.quota = self.revs.quota;
            let mut provider_usd_per_token = BTreeMap::new();
            for prov in ["codex", "antigravity", "claude", "grok"] {
                if let Some(rate) = self.tokens.provider_usd_per_token(prov) {
                    provider_usd_per_token.insert(prov.to_string(), rate);
                }
            }
            let today_local = Local::now().format("%Y-%m-%d").to_string();
            parts.insert(
                "quota".into(),
                json!({
                    "rev": self.revs.quota.saturating_add(self.revs.settings),
                    "value": {
                        "quota": self.quota,
                        "cardMeta": card_meta,
                        "codexAdvice": self.codex_advice,
                        "focusCardKey": self.focus_card_key,
                        "providerUsdPerToken": provider_usd_per_token,
                        "todayLocalDate": today_local,
                    }
                }),
            );
        }
        if need_router && self.revs.router != sent.router {
            sent.router = self.revs.router;
            let today_date = Local::now().format("%Y-%m-%d").to_string();
            parts.insert(
                "router".into(),
                json!({
                    "rev": self.revs.router,
                    "value": {
                        "router": self.router,
                        "todayDate": today_date,
                        "projectKey": self.router_project_key,
                        "slotId": self.router_slot_id,
                        "scopedDays": self.router_scoped_days,
                        "historyMode": self.router_history_mode,
                        "detailsMode": self.router_details_mode,
                        "historyCategory": self.router_history_category,
                        "historyOutcome": self.router_history_outcome,
                        "historyQuery": self.router_history_query,
                        "historyOffset": self.router_history_offset,
                        "historyItems": self.router_history_items,
                        "historyTotal": self.router_history_total,
                        "historyMeta": self.router_history_meta,
                        "historyLoading": self.router_history_loading,
                    }
                }),
            );
        }
        if self.revs.settings != sent.settings {
            sent.settings = self.revs.settings;
            parts.insert(
                "settings".into(),
                json!({
                    "rev": self.revs.settings,
                    "value": {
                        "settings": self.settings,
                        "settingsWriteProtected": self.settings_write_protected,
                        "agyDetectedGroups": self.detect_agy_groups(),
                        "codexVisibleTiers": self.settings.visible_tiers("codex"),
                        "agyVisibleTiers": self.settings.visible_tiers("antigravity"),
                        "modules": self.settings.list_modules(),
                        "availableUpdate": self.available_update,
                    }
                }),
            );
        }
        if need_accounts && self.revs.accounts != sent.accounts {
            sent.accounts = self.revs.accounts;
            parts.insert(
                "accounts".into(),
                json!({
                    "rev": self.revs.accounts,
                    "value": {
                        "codexAccounts": self.codex_accounts_cache,
                        "codexAccountsTotal": self.codex_accounts_total,
                        "importPreview": {
                            "open": self.import_preview.open,
                            "fileCount": self.import_preview.files.len(),
                            "accounts": self.import_preview.accounts,
                            "skipped": self.import_preview.skipped,
                            "error": self.import_preview.error,
                        }
                    }
                }),
            );
        }
        if self.revs.operation != sent.operation {
            sent.operation = self.revs.operation;
            parts.insert(
                "operation".into(),
                json!({
                    "rev": self.revs.operation,
                    "value": {
                        "id": self.operation.id,
                        "kind": self.operation.kind,
                        "status": self.operation.status,
                        "message": self.operation.message,
                        "updatedAt": self.operation.updated_at,
                        "quotaBusy": self.coords.quota_in_flight.load(Ordering::Relaxed),
                        "syncBusy": self.coords.sync_in_flight.load(Ordering::Relaxed),
                    }
                }),
            );
        }

        if !force_send && parts.is_empty() {
            return None;
        }
        let msg = json!({
            "type": if force_send { "snapshot" } else { "patch" },
            "version": PRODUCT_VERSION,
            "dataDirectory": self.paths.data_dir,
            "view": view,
            "pinned": pinned,
            "focusCardKey": self.focus_card_key,
            "parts": parts,
        });
        serde_json::to_string(&msg).ok()
    }

    fn reset_history_page(&mut self) {
        self.coords.router_hist_seq.fetch_add(1, Ordering::AcqRel);
        self.router_history_offset = 0;
        self.router_history_total = 0;
        self.router_history_items.clear();
        self.router_scoped_days.clear();
        self.router_history_loading = false;
        self.router_history_meta = Default::default();
    }

    pub fn preview_target(&self, zone: DockHitZone) -> Option<PreviewTarget> {
        match zone {
            DockHitZone::Rate => Some(PreviewTarget::Rate),
            DockHitZone::System => Some(PreviewTarget::System),
            DockHitZone::Router => Some(PreviewTarget::Router),
            DockHitZone::Ring(i) => self.dock_model().visible_rings.get(i)
                .map(|r| PreviewTarget::Quota(r.card_key.clone())),
            _ => None,
        }
    }

    pub fn preview_frame(&self) -> Option<PreviewCard> {
        let ui = &self.preview;
        let zh = self.is_zh();
        Some(match ui.target.as_ref()? {
            PreviewTarget::Rate => PreviewCard::rate(&self.live_rate, &self.tokens, &self.turns, ui, &self.system, zh),
            PreviewTarget::Router => PreviewCard::router(&self.router, &self.settings.router_history_scope, ui, zh),
            PreviewTarget::System => PreviewCard::system(&self.system, ui, zh),
            PreviewTarget::Quota(key) => {
                let card = self.quota.cards.iter().find(|c| c.key == *key)?;
                if !self.settings.is_provider_card_enabled(&card.provider)
                    || self.settings.is_dock_item_hidden(&card.provider, key, &card.dock_item_id(), card.selector.as_deref())
                {
                    return None;
                }
                let mode = self.settings.ring_window_mode_for(&card.provider);
                let primary = card.select_primary_and_secondary(mode, &self.settings.antigravity_primary_group).0;
                let advice = self.codex_advice.iter().find(|a| a.key == *key);
                PreviewCard::quota(
                    card,
                    primary,
                    self.activity.is_card_in_use(card),
                    &self.tokens,
                    advice,
                    self.samples.get(key),
                    ui,
                    zh,
                )
            }
        })
    }

    pub fn point_preview(&mut self, point: Option<(i32, i32)>) -> bool {
        let ui = &mut self.preview;
        if !ui.point(point) {
            return false;
        }
        if ui.drag.is_some() {
            return true;
        }
        match ui.target {
            Some(PreviewTarget::Rate) => {
                // The corridor to the list keeps the hovered scope alive.
                if point.is_none_or(|(x, y)| x < 285 || y < 56 || y >= 390) {
                    let id = self
                        .live_rate
                        .providers
                        .iter()
                        .filter(|p| p.window_tok_s > 0. || p.generating + p.tools > 0)
                        .take(4)
                        .enumerate()
                        .find(|(i, _)| ui.hit(14, 257 + *i as i32 * 30, 273, 30))
                        .map(|(_, p)| p.provider_id.clone());
                    ui.scope(id);
                }
            }
            Some(PreviewTarget::System) => {
                let sort = [0, 1, 3].iter().enumerate().position(|(i, row)| {
                    ui.hit(432 + i as i32 * 62, 69, 62, 26) || ui.hit(14, 66 + row * 64, 272, 61)
                });
                if sort.is_some() || point.is_none_or(|(x, y)| x < 285 || y < 56 || y >= 285) {
                    if sort != ui.sort {
                        ui.offset = 0;
                        ui.sort = sort;
                    }
                }
            }
            _ => {}
        }
        true
    }

    pub fn drag_preview(&mut self, point: Option<(i32, i32)>, down: bool, up: bool) -> bool {
        if !down && self.preview.drag.is_none() {
            return false;
        }
        let Some(v) = self.preview_frame().map(|c| c.viewport()) else {
            self.preview.drag = None;
            return false;
        };
        if down {
            if v.max() == 0 || !self.preview.hit(618, v.y, 19, v.h) {
                return false;
            }
            let Some((_, y)) = point else {
                return false;
            };
            self.preview.drag = Some(if (v.top..v.top + v.thumb).contains(&y) { y - v.top } else { v.thumb / 2 });
        }
        if let (Some(dy), Some((_, y))) = (self.preview.drag, point) {
            self.preview.offset = v.at(y - dy);
        }
        if up {
            self.preview.drag = None;
        }
        true
    }

    pub fn scroll_preview(&mut self, steps: isize) -> bool {
        if steps == 0 {
            return false;
        }
        let Some(v) = self.preview_frame().map(|c| c.viewport()) else { return false };
        self.preview.scroll(steps, v.total, v.capacity)
    }

    fn refresh_turns(&mut self, mut turns: Vec<ConversationTurn>, activity: Option<&UsageActivitySnapshot>) {
        let mut increments = BTreeMap::<String, i64>::new();
        let local_usage = self.settings.usage_sources()[0];
        let active_selectors = activity
            .map(|snap| &snap.home_selectors)
            .unwrap_or(&self.activity.home_selectors);
        if !active_selectors.is_empty() {
            for t in &mut turns {
                let Some(home) = &t.codex_home else { continue };
                let Some(sel) = active_selectors.get(home) else { continue };
                let Some(card) = self
                    .quota
                    .cards
                    .iter()
                    .find(|c| c.provider == "codex" && c.selector.as_ref() == Some(sel) && c.error.is_none())
                else {
                    continue;
                };
                t.instance_remaining_percent = card.primary_remaining(self.settings.ring_window_mode_for("codex"));
                if self.activity.home_selectors.get(home) != Some(sel) {
                    continue;
                }
                let Some(prev) = self.turns.iter().find(|p| {
                    p.session_id == t.session_id && p.turn_id == t.turn_id && p.codex_home == t.codex_home
                }) else {
                    continue;
                };
                let delta = t.output_tokens.saturating_sub(prev.output_tokens).saturating_add(
                    t.input_tokens.unwrap_or_default().saturating_sub(prev.input_tokens.unwrap_or_default()),
                );
                let n = increments.entry(card.key.clone()).or_default();
                *n = n.saturating_add(delta.max(0));
            }
        }
        self.samples.retain(|key, _| self.quota.cards.iter().any(|c| &c.key == key));
        if !local_usage {
            self.samples.clear();
        }
        for c in &self.quota.cards {
            if c.provider != "codex" || c.error.is_some() || !local_usage {
                continue;
            }
            let by_window = self.samples.entry(c.key.clone()).or_default();
            by_window.retain(|label, _| c.windows.iter().any(|w| &w.label == label));
            for w in &c.windows {
                let (Some(reset), Some(used)) = (w.resets_at, w.used_percent) else { continue };
                let cycle = format!("{:?}-{}-{reset}", c.badge, w.duration_seconds);
                let delta = increments.get(&c.key).copied().unwrap_or_default();
                by_window.entry(w.label.clone()).or_default().record(cycle, used, delta);
            }
        }
        let ui = &mut self.preview;
        if ui.target == Some(PreviewTarget::Rate) && ui.offset > 0 {
            let keep =
                |t: &&zgs_core::scanner::ConversationTurn| ui.provider.as_ref().is_none_or(|p| *p == t.provider_id);
            if let Some(first) = self.turns.iter().filter(keep).nth(ui.offset) {
                if let Some(idx) = turns
                    .iter()
                    .filter(keep)
                    .position(|t| t.provider_id == first.provider_id && t.session_id == first.session_id)
                {
                    ui.offset = idx;
                }
            }
            ui.offset = ui.offset.min(turns.iter().filter(keep).count().saturating_sub(4));
        }
        self.turns = turns;
    }

    fn preview_status(&self) -> Value {
        let (width, height) = PreviewRenderer::unified_logical_size();
        // Report availability and window count, never account identities.
        let frame = self.preview_frame();
        let v = frame.as_ref().map(|f| f.viewport()).unwrap_or_default();
        let quota = if let Some(PreviewTarget::Quota(key)) = &self.preview.target {
            let now = Utc::now();
            self.quota.cards.iter().find(|c| &c.key == key).map(|c| {
                let mode = self.settings.ring_window_mode_for(&c.provider);
                let primary = c
                    .select_primary_and_secondary(mode, &self.settings.antigravity_primary_group)
                    .0
                    .or_else(|| c.windows.first());
                let acct_today = c.account_today_tokens_for(now);
                let primary_est = primary.and_then(|w| w.token_estimate.as_ref());
                let (est_tokens, est_usd) = if c.provider == "codex" {
                    (
                        primary_est.and_then(|e| e.effective_capacity().map(|(cap, _)| cap)),
                        primary_est.and_then(|e| {
                            e.effective_usd()
                                .map(|(usd, _)| (usd * 100.0).round() / 100.0)
                        }),
                    )
                } else {
                    let usd_rate = self.tokens.provider_usd_per_token(&c.provider);
                    let toks = primary.and_then(|w| {
                        self.samples
                            .get(key)
                            .and_then(|m| m.get(&w.label))
                            .and_then(|s| s.capacity)
                    });
                    let usd = toks
                        .zip(usd_rate)
                        .map(|(cap, rate)| ((cap as f64 * rate) * 100.0).round() / 100.0);
                    (toks, usd)
                };
                json!({
                    "windows": c.windows.len(),
                    "windowSamples": self.samples.get(key),
                    "hasAccountTodayTokens": acct_today.is_some(),
                    "accountTodayTokens": acct_today,
                    "hasTokenEstimate": primary_est.is_some() || est_tokens.is_some(),
                    "estimated100PercentTokens": est_tokens,
                    "estimated100PercentUsd": est_usd,
                    "preliminary": primary_est.is_some_and(|e| e.preliminary),
                    "multiDevicePartial": primary_est.is_some_and(|e| e.multi_device_partial),
                    "localCoveragePercent": primary_est.and_then(|e| e.local_coverage_percent),
                    "tokenEstimateSource": primary_est.map(|e| e.source.as_str()),
                    "hasExpiry": c.subscription_active_until.is_some(),
                    "hasBillingPeriod": c.benefits.billing_end.is_some(),
                    "hasCreditsInfo": c.credits_balance.is_some() || c.benefits.credits_unlimited || c.benefits.has_credits.is_some(),
                    "hasResetCardsInfo": c.reset_cards.is_some(),
                })
            })
        } else { None };
        json!({
            "quota": quota,
            "view": self.preview.target.as_ref().map(PreviewTarget::name),
            "pinned": self.preview.pinned,
            "visible": self.window.preview_visible,
            "detail": frame.map(|card| card.detail()),
            "offset": v.first, "totalRows":v.total,"visibleEnd":v.end(),"canScrollUp":v.first>0,
            "canScrollDown":v.first<v.max(),"provider":self.preview.provider, "sort":self.preview.sort,
            "width": width, "height": height,
        })
    }

    fn preview_command(&mut self, params: &Value) -> Result<Value, &'static str> {
        match params["action"].as_str() {
            Some("status") => {}
            Some("hide") => self.preview = PreviewState::default(),
            Some("pin") => {
                let target = match params["view"].as_str() {
                    Some("rate") => PreviewTarget::Rate,
                    Some("system") => PreviewTarget::System,
                    Some("router") => PreviewTarget::Router,
                    Some("quota") => {
                        let n = params["account"].as_u64().unwrap_or(1);
                        let i = n.checked_sub(1).ok_or("Account indices start at 1.")?;
                        self.preview_target(DockHitZone::Ring(i as usize)).ok_or("Account is not visible.")?
                    }
                    _ => return Err("Expected rate, system, router or quota."),
                };
                if self.preview.target.as_ref() != Some(&target) {
                    self.preview.select(target, true);
                }
                self.preview.pinned = true;
            }
            Some("unpin") => self.preview.pinned = false,
            Some("clear") => {
                self.point_preview(None);
            }
            Some("scroll") => {
                let rows=params["rows"].as_i64().and_then(|n|i32::try_from(n).ok()).ok_or("Expected an integer row count.")?;
                self.scroll_preview(rows as isize);
            }
            Some("hover" | "click") => {
                if self.preview.target.is_none() { return Err("Pin a preview first."); }
                let (width, height) = PreviewRenderer::unified_logical_size();
                let coord = |k:&str| params[k].as_i64().and_then(|n|i32::try_from(n).ok()).ok_or("Invalid coordinates.");
                let point = PreviewState::logical_point(coord("x")?,coord("y")?,width,height);
                if params["action"] == "click" {
                    // Logical input only. No desktop mouse injection.
                    if point.is_none() {
                        self.preview=PreviewState::default();
                    } else {
                        self.point_preview(point);
                        self.preview.click_card();
                    }
                } else {
                    self.point_preview(Some(point.ok_or("Point outside preview.")?));
                }
            }
            _ => return Err("Invalid preview action."),
        }
        Ok(self.preview_status())
    }

    pub fn window_inspection(&self) -> WindowInspection {
        let exe = std::env::current_exe().ok().map(|p| p.to_string_lossy().to_string());
        let visible_codex = self.dock_model().visible_rings.iter().filter(|r| r.provider == "codex").count();
        let now = Utc::now();
        let mut health = Vec::new();
        if self.settings_write_protected {
            health.push("settings_read_only");
        }
        if self.system.net_save_failed {
            health.push("network_history_save_failed");
        }
        if self.router.stale {
            health.push("router_stale");
        }
        if self.router_history_meta.incomplete {
            health.push("router_history_incomplete");
        }
        if self.settings.taskbar_docked
            && self.settings.embed_in_taskbar
            && !self.window.embedded
            && !self.window.remote_session
            && !self.paths.isolated_data_root
        {
            health.push("taskbar_detached");
        }
        // Report only provider and failure class. No account identifiers or error text cross IPC.
        let mut quota_failures = BTreeMap::new();
        for card in &self.quota.cards {
            if !self.settings.is_provider_card_enabled(&card.provider) { continue; }
            if let Some(reason) = card.error.as_deref().filter(|s| !s.trim().is_empty()) {
                let lower = reason.to_ascii_lowercase();
                let kind = if ["401","403","auth","sign in","login","登录","授权","凭证"].iter().any(|p|lower.contains(p)) {
                    "auth"
                } else if lower.contains("429") || lower.contains("rate limit") {
                    "rate_limited"
                } else if lower.contains("timeout") || lower.contains("timed out") || lower.contains("超时") {
                    "timeout"
                } else if lower.contains("unavailable") || lower.contains("未提供") || lower.contains("不支持") {
                    "unsupported"
                } else { "unavailable" };
                *quota_failures.entry(&card.provider).or_insert_with(BTreeMap::new).entry(kind).or_insert(0usize) += 1;
            }
        }
        if !quota_failures.is_empty() { health.push("quota_unavailable"); }
        if (now - self.live_rate.captured_at).num_seconds() > 30 {
            health.push("usage_stale");
        }
        let diagnostics = json!({
            "lastHealthCheckAt":now,"healthIssues":health,"quotaFailures":quota_failures,
            "taskbarFitRingCap":self.adaptive_ring_cap,
            "taskbarLastDetachAt":self.window.last_detach_at,"taskbarLastDetachReason":self.window.last_detach_reason,
            "networkUtilizationPercent":self.system.net_util_percent,"networkCapturedAt":self.system.captured_at,
            "networkHistorySince":self.system.net_since,"networkHistorySavedAt":self.system.net_saved_at,
            "networkHistorySaveFailed":self.system.net_save_failed,
            "estimatedOutputRateWindowSeconds":self.live_rate.window_seconds,
            "routerObservedAt":self.router.observed_at,"routerSelectedSlot":self.router_slot_id,
            "routerVerifyQueuedCount":self.router.verify_queued_count,"routerRecentCount":self.router_history_total,
            "routerRunningCount":self.router.running_count,
            "routerDetailsVisible":self.window.panel_visible && self.window.panel_view=="router" && self.router_details_mode,
            "routerPage":if self.router_history_mode {"history"} else {"live"},
            "routerHistoryOffset":self.router_history_offset,"routerHistoryIncomplete":self.router_history_meta.incomplete,
            "routerAvailable":self.router.available,"routerStale":self.router.stale,"codexImportVisible":self.import_preview.open,
            "pendingConversationCount":self.turns.iter().filter(|t| !t.completed && !t.interrupted && !t.stale).count()
        });
        WindowInspection {
            diagnostics: serde_json::from_value(diagnostics).unwrap_or_default(),
            running: true,
            process_id: std::process::id(),
            executable: exe,
            responsive: true,
            bounds: self.window.bounds,
            topmost: !self.window.embedded,
            dpi: self.window.dpi,
            build_id: self.build_id.clone(),
            runtime: "rust-win32-d2d-webview2".into(),
            data_directory: self.paths.data_dir.to_string_lossy().to_string(),
            taskbar_docked: self.settings.taskbar_docked,
            visible: self.window.visible,
            native_window_handle: Some(self.window.hwnd),
            native_visible: Some(self.window.visible),
            embedded_in_taskbar: self.window.embedded,
            taskbar_embed_status: self.window.embed_status.clone(),
            taskbar_last_embed_failure: self.window.last_embed_failure.clone(),
            remote_session: self.window.remote_session,
            observed_output_tokens_per_second: self.live_rate.total_tok_s,
            output_rate_captured_at: Some(self.live_rate.captured_at),
            recorded_response_at: self.live_rate.latest_response_at,
            measured_output_tokens_per_second: self.live_rate.measured_tok_s,
            estimated_output_tokens_per_second: self.live_rate.estimated_tok_s,
            output_rate_window_seconds: self.live_rate.window_seconds,
            generating_session_count: self.live_rate.generating_count,
            tools_session_count: self.live_rate.tools_count,
            active_models: self.live_rate.active_models.clone(),
            network_receive_bytes_per_second: self.system.net_rx_bps,
            network_send_bytes_per_second: self.system.net_tx_bps,
            network_interface_count: self.system.net_interfaces,
            network_received_total_bytes: Some(self.system.net_total_rx_bytes),
            network_sent_total_bytes: Some(self.system.net_total_tx_bytes),
            network_total_bytes: Some(
                self.system
                    .net_total_rx_bytes
                    .saturating_add(self.system.net_total_tx_bytes),
            ),
            displayed_token_total: self.tokens.all_time_total,
            preview: self.preview_status(),
            settings_visible: self.window.panel_visible && self.window.panel_view == "settings",
            router_visible: self.window.panel_visible && self.window.panel_view == "router",
            router_project_key: self.router_project_key.clone(),
            displayed_router_queued_count: self.router.available.then_some(self.router.queued_count),
            displayed_router_state: Some(self.router.state.clone()),
            visible_codex_account_count: visible_codex,
            dock_account_counts: dock_account_counts(&self.quota.cards),
            recent_conversation_count: self.turns.len(),
            conversation_scanned_bytes: self.scanned_bytes,
            latest_turn_output_tokens_per_second: self
                .turns
                .first()
                .and_then(|t| t.last_response_tok_s.or(t.turn_avg_tok_s)),
            conversation_live_rate_total: self.live_rate.total_tok_s,
            conversation_live_rate_count: self.live_rate.active_session_count,
            usage_breakdown_period: self.settings.usage_breakdown_period.clone(),
            usage_activity_grain: self.settings.usage_activity_grain.clone(),
            usage_selected_provider: self.settings.usage_selected_provider.clone(),
            usage_board_light_theme: self.settings.usage_board_light_theme,
            router_history_scope: self.settings.router_history_scope.clone(),
        }
    }
}

/// Precompute weighted Model × Effort pure-LLM speed comparisons in the background.
/// Aggregates strictly from per-turn deduplicated `turn_model_buckets` (total output / total LLM sec)
/// so mid-turn model switches, >64-call turns, and missing-duration turns never contaminate speeds.
fn compute_model_speeds(turns: &[ConversationTurn]) -> Vec<Value> {
    let mut groups: BTreeMap<(String, String, String), (usize, f64, f64, f64, f64, f64)> =
        BTreeMap::new();
    for t in turns {
        if !t.completed || t.output_tokens <= 0 {
            continue;
        }
        if !t.turn_model_buckets.is_empty() {
            for b in &t.turn_model_buckets {
                let m = b.model.trim();
                if m.is_empty() || b.output_tokens <= 0 || b.duration_secs < 0.5 {
                    continue;
                }
                let eff = b.effort.clone().unwrap_or_default();
                let entry = groups
                    .entry((t.provider_id.clone(), m.to_string(), eff))
                    .or_insert((0, 0.0, 0.0, 0.0, 0.0, 0.0));
                entry.0 += 1;
                let out = b.output_tokens as f64;
                let secs = b.duration_secs;
                let bucket_spd = out / secs;
                let bucket_peak = b.max_call_tok_s.max(bucket_spd);
                entry.1 += out;
                entry.2 += secs;
                if bucket_peak > entry.3 {
                    entry.3 = bucket_peak;
                }
                if t.turn_model_buckets.len() == 1 && t.elapsed_seconds > 0.05 {
                    entry.4 += t.output_tokens as f64;
                    entry.5 += t.elapsed_seconds;
                }
            }
        } else if t.turn_llm_output_tokens > 0 && t.turn_llm_duration_secs >= 0.5 {
            let Some(m) = t.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let eff = t.effort.clone().unwrap_or_default();
            let entry = groups
                .entry((t.provider_id.clone(), m.to_string(), eff))
                .or_insert((0, 0.0, 0.0, 0.0, 0.0, 0.0));
            entry.0 += 1;
            let out = t.turn_llm_output_tokens as f64;
            let secs = t.turn_llm_duration_secs;
            let turn_llm_spd = out / secs;
            entry.1 += out;
            entry.2 += secs;
            if turn_llm_spd > entry.3 {
                entry.3 = turn_llm_spd;
            }
            if t.elapsed_seconds > 0.05 {
                entry.4 += t.output_tokens as f64;
                entry.5 += t.elapsed_seconds;
            }
        }
    }
    let mut rows: Vec<Value> = groups
        .into_iter()
        .filter(|(_, (cnt, _, llm_s, _, _, _))| *cnt > 0 && *llm_s > 0.0)
        .map(|((provider_id, model, effort), (cnt, out_llm, sec_llm, max_llm, out_turn, sec_turn))| {
            json!({
                "providerId": provider_id,
                "model": model,
                "effort": effort,
                "samples": cnt,
                "avgLlmTokS": out_llm / sec_llm,
                "maxLlmTokS": (max_llm > 0.0).then_some(max_llm),
                "avgTurnTokS": (sec_turn > 0.0).then_some(out_turn / sec_turn),
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b["samples"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["samples"].as_u64().unwrap_or(0))
            .then_with(|| {
                b["avgLlmTokS"]
                    .as_f64()
                    .unwrap_or(0.0)
                    .total_cmp(&a["avgLlmTokS"].as_f64().unwrap_or(0.0))
            })
    });
    // Keep top 12 globally PLUS at least top 6 per provider so single-provider UI filtering
    // never loses a provider whose models rank beyond global #12.
    let mut kept = Vec::new();
    let mut per_provider: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, row) in rows.into_iter().enumerate() {
        let pid = row["providerId"].as_str().unwrap_or("").to_string();
        let cnt = per_provider.entry(pid).or_insert(0);
        if idx < 12 || *cnt < 6 {
            *cnt += 1;
            kept.push(row);
        }
    }
    kept
}

fn normalize_tier_name(badge: &str) -> &'static str {
    let b = badge.trim().to_ascii_lowercase();
    if b.contains("ultra") {
        "ultra"
    } else if b.contains("pro") {
        "pro"
    } else if b.contains("plus") {
        "plus"
    } else if b.contains("free") {
        "free"
    } else {
        "other"
    }
}

fn select_collapsed_rings(
    in_use: &[(DockRingItem, bool)],
    unused: &[(DockRingItem, bool)],
    max_rings: usize,
) -> (Vec<DockRingItem>, Vec<(DockRingItem, bool)>) {
    if in_use.len() <= max_rings {
        let vis = in_use.iter().map(|(item, _)| item.clone()).collect();
        let hidden = unused.to_vec();
        return (vis, hidden);
    }
    let mut selected = vec![false; in_use.len()];
    let mut picked = 0usize;
    for (i, (item, _)) in in_use.iter().enumerate() {
        if picked >= max_rings {
            break;
        }
        if item.remaining_percent.is_none_or(|r| r > 0.0) {
            selected[i] = true;
            picked += 1;
        }
    }
    for (i, _) in in_use.iter().enumerate() {
        if picked >= max_rings {
            break;
        }
        if !selected[i] {
            selected[i] = true;
            picked += 1;
        }
    }
    let mut vis = Vec::with_capacity(picked);
    let mut hidden = Vec::with_capacity(in_use.len() - picked + unused.len());
    for (i, entry) in in_use.iter().enumerate() {
        if selected[i] {
            vis.push(entry.0.clone());
        } else {
            hidden.push(entry.clone());
        }
    }
    hidden.extend(unused.iter().cloned());
    (vis, hidden)
}

pub fn push_ui_command(state: &Arc<RwLock<SharedAppState>>, main_hwnd_raw: isize, cmd: UiCommand) {
    if let Ok(mut s) = state.write() {
        s.pending_commands.push(cmd);
    }
    notify_main_raw(main_hwnd_raw, WM_UI_COMMAND);
}

/// Coalesced state notification: multiple background threads firing within the same frame post at most 1 WM_STATE_UPDATED!
pub fn notify_state_dirty(state: &Arc<RwLock<SharedAppState>>, main_hwnd_raw: isize) {
    let coords = match state.read() {
        Ok(s) => s.coords.clone(),
        Err(_) => return,
    };
    if !coords.state_dirty.swap(true, Ordering::AcqRel) {
        notify_main_raw(main_hwnd_raw, WM_STATE_UPDATED);
    }
}

pub fn notify_main_raw(main_hwnd_raw: isize, msg: u32) {
    if main_hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(main_hwnd_raw as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Reload masked Codex accounts cache in background (NEVER on UI thread!).
pub fn refresh_codex_accounts_cache(state: &Arc<RwLock<SharedAppState>>, main_hwnd: isize) {
    let paths = read_state(state).paths.clone();
    let mut all_rows = Vec::new();
    let mut offset = 0usize;
    let mut total = 0usize;
    while let Ok(res) = manage_codex_accounts(&paths, "list", &[], &[], false, offset, false) {
        total = res.total;
        all_rows.extend(res.accounts);
        match res.next_offset {
            Some(next) if next > offset => offset = next,
            _ => break,
        }
    }
    {
        let mut s = write_state(state);
        s.codex_accounts_cache = all_rows;
        s.codex_accounts_total = total;
        s.revs.accounts += 1;
    }
    notify_state_dirty(state, main_hwnd);
}

/// Single-flight quota refresh coordinator: deduplicates concurrent triggers, updates milestone alerts,
/// and reports crisp pending/success/error feedback to the panel.
pub fn trigger_quota_refresh(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    user_initiated: bool,
) {
    trigger_quota_refresh_with_options(state, main_hwnd, rt, user_initiated, user_initiated);
}

pub fn trigger_quota_refresh_with_options(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    user_initiated: bool,
    force: bool,
) {
    let coords = read_state(&state).coords.clone();
    if user_initiated {
        coords.quota_user_initiated.store(true, Ordering::Release);
    }
    if force {
        coords.quota_force_refresh.store(true, Ordering::Release);
    }
    if user_initiated || force {
        coords.activity_refresh_needed.store(true, Ordering::Release);
    }
    if coords.quota_in_flight.swap(true, Ordering::AcqRel) {
        coords.quota_pending_rerun.store(true, Ordering::Release);
        return;
    }
    if user_initiated {
        let zh = read_state(&state).is_zh();
        {
            let mut s = write_state(&state);
            s.set_operation(
                "refreshQuota",
                "pending",
                if zh { "正在刷新账号额度..." } else { "Refreshing account quotas..." },
            );
        }
        notify_state_dirty(&state, main_hwnd);
    }

    rt.spawn(async move {
        // Prime persistent milestone baseline & stabilizer once from cached cards.
        let mut first_run = false;
        if !coords.milestone_primed.swap(true, Ordering::AcqRel) {
            first_run = true;
            let (cached_cards, zh) = {
                let s = read_state(&state);
                (s.quota.cards.clone(), s.is_zh())
            };
            if let Ok(mut tr) = coords.milestone_tracker.lock() {
                let _ = tr.evaluate(&cached_cards, false, zh);
            }
            if let Ok(mut st) = coords.stabilizer.lock() {
                let mut prime = cached_cards;
                st.stabilize(&mut prime, Utc::now());
            }
        }

        let mut notify_user = user_initiated;
        loop {
            coords.quota_pending_rerun.store(false, Ordering::Release);
            notify_user |= coords.quota_user_initiated.swap(false, Ordering::AcqRel);
            let force_now =
                notify_user || first_run || coords.quota_force_refresh.swap(false, Ordering::AcqRel);
            first_run = false;
            let (paths, settings, zh) = {
                let s = read_state(&state);
                (s.paths.clone(), s.settings.clone(), s.is_zh())
            };
            let engine = QuotaEngine::new(paths);
            let mut snap = engine
                .refresh_all_with_options(&settings, Some(coords.stabilizer.clone()), force_now)
                .await;
            let now = Utc::now();
            let advice = recommend_codex_accounts(&snap.cards, now);
            let alert = coords
                .milestone_tracker
                .lock()
                .ok()
                .and_then(|mut tr| tr.evaluate(&snap.cards, settings.enable_alerts, zh));
            let card_cnt = snap.cards.len();
            let err_cnt = snap.cards.iter().filter(|c| c.error.is_some()).count();

            {
                let mut s = write_state(&state);
                if s.preview.target.is_some() || s.window.panel_visible {
                    let rank: BTreeMap<_, _> = s.quota.cards.iter().enumerate().map(|(i, c)| (&c.key, i)).collect();
                    snap.cards.sort_by_key(|c| rank.get(&c.key).copied().unwrap_or(usize::MAX));
                }
                s.quota = snap;
                s.codex_advice = advice;
                s.revs.quota += 1;
            }
            if let Some(ev) = alert {
                push_ui_command(&state, main_hwnd, UiCommand::ShowBalloon(ev));
            }

            if coords.quota_pending_rerun.swap(false, Ordering::AcqRel) {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            // Clear `quota_in_flight` BEFORE updating `operation` / `revs.operation` so the
            // WebView2 patch always observes `"quotaBusy": false` with a strictly newer rev.
            coords.quota_in_flight.store(false, Ordering::Release);
            if coords.quota_pending_rerun.swap(false, Ordering::AcqRel)
                && !coords.quota_in_flight.swap(true, Ordering::AcqRel)
            {
                notify_state_dirty(&state, main_hwnd);
                continue;
            }
            notify_user |= coords.quota_user_initiated.swap(false, Ordering::AcqRel);
            {
                let mut s = write_state(&state);
                if notify_user {
                    let msg = if err_cnt == 0 {
                        if zh {
                            format!("已刷新 {card_cnt} 个账号额度")
                        } else {
                            format!("Refreshed {card_cnt} account quotas")
                        }
                    } else if zh {
                        format!("已刷新 {card_cnt} 个账号（{err_cnt} 项部分失败）")
                    } else {
                        format!("Refreshed {card_cnt} accounts ({err_cnt} partial errors)")
                    };
                    s.set_operation("refreshQuota", "success", msg);
                } else {
                    s.revs.operation += 1;
                }
            }
            notify_state_dirty(&state, main_hwnd);
            break;
        }
    });
}

fn merge_codex_local_telemetry_into_quota(
    quota: &mut QuotaSnapshot,
    quota_rev: &mut u64,
    quota_rev_before: u64,
    updated_cards: Vec<zgs_core::providers::QuotaCard>,
) -> bool {
    // If a concurrent `refresh_all` already committed a fresher QuotaSnapshot (which runs
    // `save_and_enrich_quota_cache`), skip merging our older Loop 4 snapshot so we never regress
    // `windows[].token_estimate` or resurrect an intentionally cleared `account_today_tokens: None`.
    if *quota_rev != quota_rev_before {
        return false;
    }
    let mut quota_touched = false;
    for upd in updated_cards {
        if upd.provider != "codex" {
            continue;
        }
        let Some(cur) = quota
            .cards
            .iter_mut()
            .find(|c| c.provider == "codex" && c.key == upd.key && c.selector == upd.selector)
        else {
            continue;
        };
        if cur.account_today_tokens != upd.account_today_tokens
            || cur.account_today_date != upd.account_today_date
            || cur.account_today_source != upd.account_today_source
        {
            cur.account_today_tokens = upd.account_today_tokens;
            cur.account_today_date = upd.account_today_date;
            cur.account_today_source = upd.account_today_source;
            quota_touched = true;
        }
        for uw in &upd.windows {
            if let Some(cw) = cur.windows.iter_mut().find(|w| w.label == uw.label) {
                let same_cycle = match (cw.resets_at, uw.resets_at) {
                    (Some(a), Some(b)) => (a - b).num_seconds().abs() <= 120,
                    (None, None) => true,
                    _ => false,
                };
                if same_cycle && cw.token_estimate != uw.token_estimate {
                    cw.token_estimate = uw.token_estimate.clone();
                    quota_touched = true;
                }
            }
        }
    }
    if quota_touched {
        *quota_rev += 1;
    }
    quota_touched
}

fn apply_router_poll(current: &mut RouterOverview, mut next: RouterOverview) {
    let same_instance = next.instance_id.is_empty() || current.instance_id == next.instance_id;
    if !next.available && same_instance && current.observed_at.is_some() {
        current.available = false;
        current.stale = true;
        current.error = next.error;
        return;
    }
    if next.stale && same_instance {
        next.observed_at = current.observed_at;
        if next.verify_overview.is_none() {
            next.verify_overview = current.verify_overview.take();
            next.verify_queued_count = current.verify_queued_count;
            next.queued_count += next.verify_queued_count;
            next.running_count += next.verify_overview.as_ref().map_or(0, zgs_core::router::verify_running_count);
        }
        next.history_days = std::mem::take(&mut current.history_days);
    }
    // Always publish a successful poll, including after a cached or partial response.
    *current = next;
}

/// On-demand async Router history & scoped occupation fetch with sequence cancellation
/// (never stalls 2s overview loop!).
pub fn trigger_router_history_fetch(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
) {
    let (coords, seq, scope, project_key, slot_id, projects, supports_verify, category, outcome, query, offset) = {
        let mut s = write_state(&state);
        s.router_history_loading = true;
        s.revs.router += 1;
        (
            s.coords.clone(),
            s.coords.router_hist_seq.fetch_add(1, Ordering::AcqRel) + 1,
            s.settings.router_history_scope.clone(),
            s.router_project_key.clone(),
            s.router_slot_id.clone(),
            s.router.projects.clone(),
            s.router.verify_overview.is_some(),
            s.router_history_category.clone(),
            s.router_history_outcome.clone(),
            s.router_history_query.clone(),
            s.router_history_offset,
        )
    };
    notify_state_dirty(&state, main_hwnd);

    rt.spawn(async move {
        let client = RouterClient::default();
        let day = if scope == "today" {
            Local::now().format("%Y-%m-%d").to_string()
        } else {
            "all".to_string()
        };
        let slot_opt = (!slot_id.trim().is_empty()).then_some(slot_id.as_str());
        let (items, total, merged_days, meta) = client
            .fetch_scoped_history_filtered(
                &projects,
                supports_verify,
                &project_key,
                slot_opt,
                &day,
                &category,
                &outcome,
                &query,
                offset,
                50,
            )
            .await;
        if coords.router_hist_seq.load(Ordering::Acquire) != seq {
            return; // superseded by newer query!
        }
        if let Ok(mut s) = state.write() {
            if coords.router_hist_seq.load(Ordering::Acquire) != seq {
                return;
            }
            s.router_history_loading = false;
            s.router_history_items = items;
            s.router_history_total = total;
            s.router_history_meta = meta;
            let is_filtered =
                !s.router_slot_id.trim().is_empty() || s.router_project_key != "all";
            if is_filtered {
                s.router_scoped_days = merged_days;
            } else {
                s.router_scoped_days.clear();
                if !merged_days.is_empty() {
                    s.router.history_days = merged_days;
                }
            }
            s.revs.router += 1;
        }
        notify_state_dirty(&state, main_hwnd);
    });
}

const ACTIVITY_PROBE_INTERVAL: Duration = Duration::from_secs(7);

struct LedgerDoneGuard(Arc<(Mutex<bool>, Condvar)>);

impl Drop for LedgerDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        cvar.notify_all();
    }
}

/// Race-free sleep that returns `true` when shutdown has been signaled.
/// Registers the `Notify` waiter via `enable()` *before* checking `coords.shutdown`
/// so a concurrent `shutdown.store(true) + notify_waiters()` can never be lost.
async fn sleep_or_shutdown(coords: &RuntimeCoords, dur: Duration) -> bool {
    let notified = coords.shutdown_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if coords.shutdown.load(Ordering::Acquire) {
        return true;
    }
    tokio::select! {
        biased;
        _ = notified => true,
        _ = tokio::time::sleep(dur) => coords.shutdown.load(Ordering::Acquire),
    }
}

/// Race-free sleep that also wakes early on `wake` (e.g. `quota_wake`), returning
/// `true` if shutdown was signaled either before entry or during the wait.
async fn sleep_or_wake_or_shutdown(
    coords: &RuntimeCoords,
    wake: &tokio::sync::Notify,
    dur: Duration,
) -> bool {
    let notified = coords.shutdown_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if coords.shutdown.load(Ordering::Acquire) {
        return true;
    }
    tokio::select! {
        biased;
        _ = notified => true,
        _ = wake.notified() => coords.shutdown.load(Ordering::Acquire),
        _ = tokio::time::sleep(dur) => coords.shutdown.load(Ordering::Acquire),
    }
}

/// Signal background loops to stop, let the ledger task drop/flush `UnifiedTokenLedger`
/// cleanly on the blocking pool, and shut down the Tokio runtime with a bounded timeout.
pub fn shutdown_background_runtime(
    state: &Arc<RwLock<SharedAppState>>,
    runtime: tokio::runtime::Runtime,
) {
    let coords = read_state(state).coords.clone();
    coords.shutdown.store(true, Ordering::Release);
    coords.shutdown_notify.notify_waiters();
    if coords.ledger_active.load(Ordering::Acquire) {
        let (lock, cvar) = &*coords.ledger_done;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_millis(2500);
        while !*done {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = cvar
                .wait_timeout(done, rem)
                .unwrap_or_else(|e| e.into_inner());
            done = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// Start background Tokio runtime driving live tok/s scanning, system metrics, ledger, quota, Router & NamedPipe IPC.
pub fn spawn_background_runtime(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd_raw: isize,
) -> tokio::runtime::Runtime {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let inspect_only = main_hwnd_raw == 0 && read_state(&state).paths.isolated_data_root;
    if !inspect_only {
        let acc_state = state.clone();
        rt.spawn_blocking(move || refresh_codex_accounts_cache(&acc_state, main_hwnd_raw));
    }

    // 1) NamedPipe IPC server
    let ipc_state = state.clone();
    let rt_handle = rt.handle().clone();
    rt.spawn(async move {
        spawn_pipe_server(current_session_pipe_name(), move |req| {
            let st = ipc_state.clone();
            let h = rt_handle.clone();
            async move { handle_ipc_request(st, main_hwnd_raw, h, req).await }
        });
    });

    // 2) Fast loop: live tok/s scanner + Win32 CPU/RAM/Disk/GPU/Network offloaded to blocking pool
    //    so Tokio's 2 async worker threads (IPC + Router + Quota HTTP) are NEVER starved by disk I/O!
    let fast_state = state.clone();
    let rt_fast = rt.handle().clone();
    rt.spawn(async move {
        let (paths, coords) = {
            let s = read_state(&fast_state);
            (s.paths.clone(), s.coords.clone())
        };
        let mut worker = Some((
            UnifiedConversationScanner::new(),
            SystemMetricsSampler::new(&paths),
        ));
        let mut first_pass = true;
        let mut last_activity_at: Option<Instant> = None;
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            let Some((mut scanner, mut sys)) = worker.take() else {
                break;
            };
            let p = paths.clone();
            let reset_sys = coords.reset_sys_baselines.swap(false, Ordering::AcqRel);
            let force_activity = coords.activity_refresh_needed.swap(false, Ordering::AcqRel);
            let probe_activity = !p.isolated_data_root
                && (first_pass
                    || force_activity
                    || last_activity_at.is_none_or(|t| t.elapsed() >= ACTIVITY_PROBE_INTERVAL));
            let (sys_enabled, sources) = {
                let s = read_state(&fast_state);
                (
                    !inspect_only && s.settings.is_module_enabled(MODULE_SYSTEM_METRICS, true),
                    s.settings.usage_sources(),
                )
            };
            let res = rt_fast
                .spawn_blocking(move || {
                    if reset_sys {
                        sys.reset_baselines();
                    }
                    let snap = scanner.refresh_enabled(&p, Utc::now(), sources);
                    let speeds = compute_model_speeds(&snap.turns);
                    let metrics = if sys_enabled {
                        Some(sys.sample())
                    } else {
                        None
                    };
                    let activity = if probe_activity {
                        Some(detect_usage_activity(&p))
                    } else {
                        None
                    };
                    (scanner, sys, snap, speeds, metrics, activity)
                })
                .await;
            let Ok((scanner, sys, snap, speeds, metrics_opt, activity_opt)) = res else {
                break;
            };
            worker = Some((scanner, sys));
            if probe_activity {
                last_activity_at = Some(Instant::now());
            }
            let fast_tick = {
                let mut s = write_state(&fast_state);
                s.live_rate = snap.live_rate;
                s.refresh_turns(snap.turns, activity_opt.as_ref());
                s.model_speeds = speeds;
                s.scanned_bytes = snap.scanned_bytes;
                if let Some(metrics) = metrics_opt {
                    s.system = metrics;
                }
                if let Some(act) = activity_opt {
                    if s.activity != act {
                        s.activity = act;
                        s.revs.quota += 1;
                        // Trigger immediate quota refresh when active provider/account switches!
                        s.coords.quota_wake.notify_one();
                    }
                }
                s.revs.live += 1;
                (s.window.panel_visible && s.window.panel_view == "usage")
                    || s.coords.system_preview_active.load(Ordering::Relaxed)
            };
            notify_state_dirty(&fast_state, main_hwnd_raw);
            if first_pass {
                first_pass = false;
                crate::webview::trim_process_memory();
            }
            let wait_ms = if inspect_only {
                100
            } else if fast_tick {
                1000
            } else {
                2000
            };
            if sleep_or_shutdown(&coords, Duration::from_millis(wait_ms)).await {
                break;
            }
        }
    });

    if inspect_only {
        return rt;
    }

    // 3) Router monitor loop (every 2s when enabled; caches daily occupied-time buckets by revision)
    let router_state = state.clone();
    let rt_router = rt.handle().clone();
    rt.spawn(async move {
        let coords = read_state(&router_state).coords.clone();
        let client = RouterClient::default();
        let mut was_enabled = false;
        let mut cached_days: Vec<RouterDayBucket> = Vec::new();
        let mut last_hist_sig = String::new();
        let mut last_days_at: Option<Instant> = None;
        let mut days_task: Option<tokio::task::JoinHandle<(String, Vec<RouterDayBucket>)>> = None;
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                if let Some(job) = days_task.take() {
                    job.abort();
                }
                break;
            }
            let enabled = read_state(&router_state)
                .settings
                .is_module_enabled(MODULE_ROUTER, false);
            if enabled {
                was_enabled = true;
                let mut ov = client.poll_overview().await;
                if coords.shutdown.load(Ordering::Acquire) {
                    if let Some(job) = days_task.take() {
                        job.abort();
                    }
                    break;
                }
                if !read_state(&router_state)
                    .settings
                    .is_module_enabled(MODULE_ROUTER, false)
                {
                    continue;
                }
                let mut hist_changed = false;
                if ov.available && !ov.stale {
                    if let Some(job) = days_task.take_if(|j| j.is_finished()) {
                        if let Ok((instance, days)) = job.await {
                            if instance == ov.instance_id {
                                cached_days = days;
                            }
                        }
                    }
                    let verify_rev = ov
                        .verify_overview
                        .as_ref()
                        .and_then(|v| v.get("historyRevision"))
                        .map(|x| x.to_string())
                        .unwrap_or_default();
                    let recorded_sum: i64 = ov
                        .projects
                        .iter()
                        .filter_map(|p| p.get("recorded").and_then(|v| v.as_i64()))
                        .sum();
                    let today = Local::now().format("%Y-%m-%d").to_string();
                    let sig = format!("{verify_rev}|{recorded_sum}|{today}");
                    let stale_days = last_days_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(30));
                    if (sig != last_hist_sig || stale_days) && days_task.is_none() {
                        let c = client.clone();
                        let instance = ov.instance_id.clone();
                        let projects = ov.projects.clone();
                        let verify = ov.verify_overview.is_some();
                        days_task = Some(tokio::spawn(async move {
                            (instance, c.fetch_all_history_days(&projects, verify).await)
                        }));
                        hist_changed = sig != last_hist_sig;
                        last_hist_sig = sig;
                        last_days_at = Some(Instant::now());
                    }
                    ov.history_days = cached_days.clone();
                } else {
                    cached_days.clear();
                    last_hist_sig.clear();
                    last_days_at = None;
                }
                let need_scoped_refresh = {
                    let mut s = write_state(&router_state);
                    apply_router_poll(&mut s.router, ov);
                    s.revs.router += 1;
                    hist_changed
                        && s.window.panel_visible
                        && s.window.panel_view == "router"
                        && (s.router_history_mode
                            || !s.router_slot_id.is_empty()
                            || s.router_project_key != "all")
                };
                if need_scoped_refresh {
                    trigger_router_history_fetch(router_state.clone(), main_hwnd_raw, &rt_router);
                }
                notify_state_dirty(&router_state, main_hwnd_raw);
            } else if was_enabled {
                was_enabled = false;
                if let Some(job) = days_task.take() {
                    job.abort();
                }
                cached_days.clear();
                last_hist_sig.clear();
                last_days_at = None;
                {
                    let mut s = write_state(&router_state);
                    s.router = RouterOverview::default();
                    s.router_slot_id.clear();
                    s.router_scoped_days.clear();
                    s.router_history_items.clear();
                    s.router_history_total = 0;
                    s.revs.router += 1;
                }
                notify_state_dirty(&router_state, main_hwnd_raw);
            }
            if sleep_or_shutdown(&coords, Duration::from_secs(2)).await {
                if let Some(job) = days_task.take() {
                    job.abort();
                }
                break;
            }
        }
    });

    // 4) Token ledger incremental refresh loop offloaded to blocking pool + immediate working-set trim
    //    and guaranteed blocking-pool Drop on shutdown so any dirty ledger state flushes cleanly.
    let ledger_state = state.clone();
    let rt_ledger = rt.handle().clone();
    let ledger_coords = read_state(&ledger_state).coords.clone();
    ledger_coords.ledger_active.store(true, Ordering::Release);
    rt.spawn(async move {
        let _done_guard = LedgerDoneGuard(ledger_coords.ledger_done.clone());
        let paths = read_state(&ledger_state).paths.clone();
        let init = rt_ledger
            .spawn_blocking(move || {
                let ledger = UnifiedTokenLedger::new(paths);
                let summary = ledger.summary().clone();
                (ledger, summary)
            })
            .await;
        let Ok((ledger, init_summary)) = init else {
            return;
        };
        {
            let mut s = write_state(&ledger_state);
            s.tokens = init_summary;
            s.revs.ledger += 1;
            s.revs.quota += 1;
        }
        notify_state_dirty(&ledger_state, main_hwnd_raw);
        crate::webview::trim_process_memory();

        let mut ledger_opt = Some(ledger);
        if !sleep_or_shutdown(&ledger_coords, Duration::from_secs(5)).await {
            while !ledger_coords.shutdown.load(Ordering::Acquire) {
                let Some(mut ledger) = ledger_opt.take() else {
                    break;
                };
                let (sources, paths_clone, codex_cards_snap, quota_rev_before) = {
                    let s = read_state(&ledger_state);
                    let src = s.settings.usage_sources();
                    let cards_snap = if src[0] {
                        s.quota.cards.clone()
                    } else {
                        Vec::new()
                    };
                    (src, s.paths.clone(), cards_snap, s.revs.quota)
                };
                let res = rt_ledger
                    .spawn_blocking(move || {
                        let now = Utc::now();
                        let summary = ledger.refresh_enabled(now, sources);
                        let mut updated_cards = codex_cards_snap;
                        let local_cal_changed = if sources[0] && !updated_cards.is_empty() {
                            zgs_core::providers::refresh_codex_local_telemetry(
                                &paths_clone,
                                &mut updated_cards,
                                now,
                            )
                        } else {
                            false
                        };
                        (ledger, summary, local_cal_changed.then_some(updated_cards))
                    })
                    .await;
                let Ok((ledger, summary, updated_cards_opt)) = res else {
                    break;
                };
                ledger_opt = Some(ledger);
                {
                    let mut s = write_state(&ledger_state);
                    s.tokens = summary;
                    s.revs.ledger += 1;
                    if let Some(updated_cards) = updated_cards_opt {
                        let s = &mut *s;
                        merge_codex_local_telemetry_into_quota(
                            &mut s.quota,
                            &mut s.revs.quota,
                            quota_rev_before,
                            updated_cards,
                        );
                    }
                }
                notify_state_dirty(&ledger_state, main_hwnd_raw);
                if sleep_or_shutdown(&ledger_coords, Duration::from_secs(30)).await {
                    break;
                }
            }
        }
        if let Some(ledger) = ledger_opt.take() {
            let _ = rt_ledger.spawn_blocking(move || drop(ledger)).await;
        }
    });

    // 5) Scheduled direct Quota auto-refresh loop (respects refreshMinutes, 1m interactive Codex refresh while generating;
    // never polls Cockpit Tools in background — Cockpit is strictly an optional one-shot import source!)
    let quota_state = state.clone();
    let rt_q = rt.handle().clone();
    rt.spawn(async move {
        let coords = read_state(&quota_state).coords.clone();
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            let (mins, codex_generating) = {
                let s = read_state(&quota_state);
                let is_gen = s
                    .live_rate
                    .providers
                    .iter()
                    .any(|p| p.provider_id == "codex" && p.generating > 0);
                (s.settings.refresh_minutes.clamp(1, 60) as u64, is_gen)
            };
            trigger_quota_refresh(quota_state.clone(), main_hwnd_raw, &rt_q, false);
            let wait_secs = if codex_generating {
                60.min(mins * 60)
            } else {
                mins * 60
            };
            if sleep_or_wake_or_shutdown(
                &coords,
                &coords.quota_wake,
                Duration::from_secs(wait_secs),
            )
            .await
            {
                break;
            }
        }
    });

    // 6) Non-blocking GitHub Release update checker (15s after start, then every 12h; skipped in isolated tests)
    let upd_state = state.clone();
    rt.spawn(async move {
        let (isolated, coords) = {
            let s = read_state(&upd_state);
            (s.paths.isolated_data_root, s.coords.clone())
        };
        if isolated {
            return;
        }
        if sleep_or_shutdown(&coords, Duration::from_secs(15)).await {
            return;
        }
        let mut notified_tag: Option<String> = None;
        loop {
            if coords.shutdown.load(Ordering::Acquire) {
                break;
            }
            if let Some(info) = check_latest_release().await {
                let should_notify = notified_tag.as_deref() != Some(info.tag_name.as_str());
                let (enable_alerts, zh) = {
                    let mut s = write_state(&upd_state);
                    let changed = s.available_update.as_ref() != Some(&info);
                    s.available_update = Some(info.clone());
                    if changed {
                        s.revs.settings += 1;
                    }
                    (s.settings.enable_alerts, s.is_zh())
                };
                notify_state_dirty(&upd_state, main_hwnd_raw);
                if should_notify {
                    notified_tag = Some(info.tag_name.clone());
                    if enable_alerts {
                        let ev = QuotaAlertEvent {
                            title: if zh {
                                format!("ZGSTokenBar 发现新版本 {}", info.tag_name)
                            } else {
                                format!("ZGSTokenBar {} available", info.tag_name)
                            },
                            body: if zh {
                                format!("当前 v{PRODUCT_VERSION}，可在「设置 → 关于」查看更新。")
                            } else {
                                format!("Current v{PRODUCT_VERSION}. Open Settings → About to view release.")
                            },
                            warning: false,
                        };
                        push_ui_command(&upd_state, main_hwnd_raw, UiCommand::ShowBalloon(ev));
                    }
                }
            }
            if sleep_or_shutdown(&coords, Duration::from_secs(12 * 3600)).await {
                break;
            }
        }
    });

    rt
}

/// Save settings asynchronously on blocking pool so UI thread never blocks on the 5s file lock.
pub fn save_settings_bg(state: &Arc<RwLock<SharedAppState>>, rt: &tokio::runtime::Handle, main_hwnd: isize) {
    let (zh, write_protected) = {
        let s = read_state(state);
        (s.is_zh(), s.settings_write_protected)
    };
    if write_protected {
        {
            let mut s = write_state(state);
            s.settings = s.settings.committed();
            s.revs.settings += 1;
            s.set_operation(
                "saveSettings",
                "error",
                if zh {
                    "设置处于只读保护状态，已阻止覆盖原 settings.json"
                } else {
                    "Settings are write-protected; refused to overwrite settings.json"
                },
            );
        }
        notify_state_dirty(state, main_hwnd);
        return;
    }
    let st2 = state.clone();
    rt.spawn_blocking(move || {
        // Strict lock order: SETTINGS_WRITER -> brief state lock (never held across disk I/O).
        let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let (paths, snapshot, rev) = {
            let s = read_state(&st2);
            if s.settings_write_protected {
                return;
            }
            (s.paths.clone(), s.settings.clone(), s.revs.settings)
        };
        let saved = snapshot.save_merged(&paths);
        if !paths.isolated_data_root
            && let Ok(merged) = &saved
            && merged.open_at_login != snapshot.committed().open_at_login
            && let Ok(exe) = std::env::current_exe()
        {
            apply_startup_registration(merged.open_at_login, &exe);
        }
        if let Ok(merged) = saved {
            {
                let mut s = write_state(&st2);
                if s.revs.settings == rev {
                    s.settings = merged;
                    s.revs.settings += 1;
                }
            }
            notify_state_dirty(&st2, main_hwnd);
        } else if let Err(e) = saved {
            {
                let mut s = write_state(&st2);
                if s.revs.settings == rev {
                    s.settings = s.settings.committed();
                    s.revs.settings += 1;
                }
                s.set_operation(
                    "saveSettings",
                    "error",
                    if zh {
                        format!("设置保存失败：{e}")
                    } else {
                        format!("Failed to save settings: {e}")
                    },
                );
            }
            notify_state_dirty(&st2, main_hwnd);
        }
    });
}

/// Persist settings for IPC handlers on the blocking pool with strict lock order
/// (`SETTINGS_WRITER` -> brief `state` lock, never holding `state.write()` across disk I/O).
async fn persist_settings_ipc<F, R>(
    state: &Arc<RwLock<SharedAppState>>,
    rt: &tokio::runtime::Handle,
    bump_config: bool,
    bump_ui: bool,
    mutate: F,
) -> Result<(R, bool), (&'static str, String, bool)>
where
    F: FnOnce(&SharedAppState, &mut AppSettings) -> Result<(bool, R), (&'static str, String, bool)>
        + Send
        + 'static,
    R: Send + 'static,
{
    let st = state.clone();
    rt.spawn_blocking(move || {
        let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let (paths, should_write, draft, out) = {
            let s = read_state(&st);
            if s.settings_write_protected {
                return Err(("settings_unavailable", "Settings are write-protected.".into(), false));
            }
            let mut draft = s.settings.clone();
            let (should_write, out) = mutate(&s, &mut draft)?;
            (s.paths.clone(), should_write, draft, out)
        };
        if !should_write {
            return Ok((out, false));
        }
        let merged = draft
            .save_merged(&paths)
            .map_err(|e| ("settings_unavailable", e.to_string(), false))?;
        let mut s = write_state(&st);
        s.settings = merged;
        s.revs.settings += 1;
        if bump_config {
            s.config_revision += 1;
        }
        if bump_ui {
            s.ui_revision += 1;
        }
        Ok((out, true))
    })
    .await
    .map_err(|e| ("internal_error", format!("Settings task failed: {e}"), true))?
}

async fn handle_ipc_request(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: tokio::runtime::Handle,
    req: ApiRequestEnvelope,
) -> ApiResponseEnvelope {
    let rid = req.request_id.clone();
    if main_hwnd == 0 && !matches!(req.method.as_str(), "window.inspect" | "app.requestExit" | "ui.mini.preview") {
        return ApiResponseEnvelope::err(rid, "command_requires_desktop", "Inspection only.", false);
    }
    let params = req.params.unwrap_or_else(|| json!({}));

    match req.method.as_str() {
        "host.describe" => {
            let s = read_state(&state);
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "apiMajor": 1,
                    "apiMinor": 0,
                    "productVersion": PRODUCT_VERSION,
                    "processId": std::process::id(),
                    "profile": "desktop",
                    "runtime": "rust",
                    "capabilities": ["named-pipe", "modules", "mini", "window-inspect", "router"],
                    "revisions": {
                        "revision": s.config_revision + s.ui_revision,
                        "configRevision": s.config_revision,
                        "uiRevision": s.ui_revision,
                    }
                }),
            )
        }
        "window.inspect" => {
            let insp = read_state(&state).window_inspection();
            ApiResponseEnvelope::ok(rid, json!(insp))
        }
        "plugin.list" => {
            let mods = read_state(&state).settings.list_modules();
            ApiResponseEnvelope::ok(rid, json!(mods))
        }
        "plugin.setEnabled" => {
            let Some(id) = params.get("pluginId").and_then(|v| v.as_str()).map(String::from) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "pluginId required.", false);
            };
            let Some(enabled) = params.get("enabled").and_then(|v| v.as_bool()) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "enabled required.", false);
            };
            let id_q = id.clone();
            match persist_settings_ipc(&state, &rt, true, false, move |_s, draft| {
                if !draft.set_module_enabled(&id_q, enabled) {
                    return Err(("plugin_not_found", "Module not found.".into(), false));
                }
                Ok((true, ()))
            })
            .await
            {
                Ok(_) => {
                    let res = read_state(&state)
                        .settings
                        .list_modules()
                        .into_iter()
                        .find(|m| m.id == id);
                    push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                    notify_state_dirty(&state, main_hwnd);
                    ApiResponseEnvelope::ok(rid, json!(res))
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.mini.preview" => {
            let outcome = write_state(&state).preview_command(&params);
            match outcome {
                Ok(data) => {
                    if params["action"] != "status" && main_hwnd != 0 {
                        notify_state_dirty(&state, main_hwnd);
                    }
                    ApiResponseEnvelope::ok(rid, data)
                }
                Err(message) => ApiResponseEnvelope::err(rid, "invalid_arguments", message, false),
            }
        }
        "ui.codex.history.export" => {
            let (rows, at) = {
                let s = read_state(&state);
                if !s.settings.usage_sources()[0] {
                    return ApiResponseEnvelope::err(rid, "data_unavailable", "Local usage disabled.", false);
                }
                (s.turns.clone(), s.live_rate.captured_at)
            };
            match zgs_core::history::retained_chunk(&params, rows, at) {
                Ok(chunk) => ApiResponseEnvelope::ok(rid, chunk),
                Err(code) => {
                    ApiResponseEnvelope::err(rid, code, "Invalid or stale export request.", code == "data_changed")
                }
            }
        }
        "ui.mini.get" => {
            let s = read_state(&state);
            let dock_blocks: Vec<Value> = if !s.window.block_bounds.is_empty() {
                s.window
                    .block_bounds
                    .iter()
                    .map(|(id, b)| json!({"blockId": id, "bounds": b}))
                    .collect()
            } else {
                let layout = DockLayout::compute(&s.dock_model(), 40.0);
                let scale = (s.window.dpi.max(96) as f32) / 96.0;
                layout
                    .blocks
                    .iter()
                    .map(|blk| {
                        let b = UiBounds {
                            x: s.window.bounds.x + (blk.left * scale).round() as i32,
                            y: s.window.bounds.y,
                            width: ((blk.right - blk.left) * scale).round() as i32,
                            height: s.window.bounds.height,
                        };
                        json!({"blockId": blk.id, "bounds": b})
                    })
                    .collect()
            };
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "collapsed": s.settings.mini_provider_area_collapsed,
                    "taskbarDocked": s.settings.taskbar_docked,
                    "bounds": s.window.bounds,
                    "anchor": "left",
                    "uiRevision": s.ui_revision,
                    "dockBlockOrder": s.settings.dock_block_order,
                    "areas": zgs_core::settings::DEFAULT_DOCK_BLOCK_ORDER.iter().map(|&id|{
                        let (collapsed,width)=s.settings.mini_area(id);
                        let bounds=dock_blocks.iter().find(|v|v["blockId"]==id).map(|v|&v["bounds"]);
                        json!({"areaId":id,"blockId":id,"collapsed":collapsed,"width":width,"bounds":bounds})
                    }).collect::<Vec<_>>(),
                    "accountOffset":s.ring_offset,
                    "dockBlocks": dock_blocks,
                }),
            )
        }
        "ui.mini.setArea" => {
            let params_bg = params.clone();
            match persist_settings_ipc(&state, &rt, false, true, move |s, draft| {
                if params_bg["expectedUiRevision"]
                    .as_i64()
                    .is_some_and(|n| n > 0 && n != s.ui_revision)
                {
                    return Err(("state_conflict", "UI revision changed.".into(), true));
                }
                let resp = draft
                    .set_mini_area(&params_bg)
                    .map_err(|e| ("invalid_arguments", e.to_string(), false))?;
                Ok((true, resp))
            })
            .await
            {
                Ok((mut resp, _)) => {
                    resp["uiRevision"] = Value::from(read_state(&state).ui_revision);
                    push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                    notify_state_dirty(&state, main_hwnd);
                    ApiResponseEnvelope::ok(rid, resp)
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.mini.setCollapsed" => {
            let toggle = params.get("toggle").and_then(|v| v.as_bool()).unwrap_or(false);
            let collapsed_arg = params.get("collapsed").and_then(|v| v.as_bool()).unwrap_or(false);
            match persist_settings_ipc(&state, &rt, false, true, move |s, draft| {
                let next = if toggle {
                    !s.settings.mini_provider_area_collapsed
                } else {
                    collapsed_arg
                };
                draft.mini_provider_area_collapsed = next;
                Ok((true, next))
            })
            .await
            {
                Ok((collapsed, _)) => {
                    push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                    notify_state_dirty(&state, main_hwnd);
                    ApiResponseEnvelope::ok(rid, json!({ "collapsed": collapsed }))
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.mini.moveArea" => {
            let Some(area_id) = params.get("areaId").and_then(|v| v.as_str()).map(String::from) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "areaId required.", false);
            };
            let before_id = params.get("beforeAreaId").and_then(|v| v.as_str()).map(String::from);
            let expected_rev = params
                .get("expectedUiRevision")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            match persist_settings_ipc(&state, &rt, false, true, move |s, draft| {
                if expected_rev > 0 && expected_rev != s.ui_revision {
                    return Err(("state_conflict", "UI revision changed; retry move.".into(), true));
                }
                let ch = draft.move_dock_block(&area_id, before_id.as_deref()).map_err(|code| {
                    ("invalid_request", format!("Invalid dock block ({code})."), false)
                })?;
                Ok((ch, ch))
            })
            .await
            {
                Ok((changed, _)) => {
                    let (order, rev) = {
                        let s = read_state(&state);
                        (s.settings.dock_block_order.clone(), s.ui_revision)
                    };
                    if changed {
                        push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
                        notify_state_dirty(&state, main_hwnd);
                    }
                    ApiResponseEnvelope::ok(
                        rid,
                        json!({ "changed": changed, "dockBlockOrder": order, "uiRevision": rev }),
                    )
                }
                Err((code, msg, retryable)) => ApiResponseEnvelope::err(rid, code, &msg, retryable),
            }
        }
        "ui.dock.accountDisplay" => {
            let provider = params
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or("codex")
                .to_string();
            let tiers_opt: Option<Vec<String>> = params
                .get("visibleTiers")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect());
            let open_opt = params.get("openOverflow").and_then(|v| v.as_bool());
            let scroll_rows = params["scrollRows"].as_i64();
            let prov_bg = provider.clone();
            let changed = if tiers_opt.is_some() || open_opt.is_some() {
                match persist_settings_ipc(&state, &rt, false, true, move |_s, draft| {
                    if let Some(tiers) = tiers_opt {
                        draft.set_visible_tiers(&prov_bg, tiers);
                    }
                    if let Some(open) = open_opt {
                        draft.glass_dock_expanded = open;
                    }
                    Ok((true, ()))
                })
                .await
                {
                    Ok((_, ch)) => ch,
                    Err((code, msg, retryable)) => {
                        return ApiResponseEnvelope::err(rid, code, &msg, retryable);
                    }
                }
            } else {
                false
            };
            let resp = {
                let mut s = write_state(&state);
                if open_opt == Some(false) {
                    s.ring_offset = 0;
                }
                let mut sync_needed = changed;
                if let Some(n) = scroll_rows {
                    if s.scroll_accounts(n as isize) {
                        sync_needed = true;
                    }
                }
                if sync_needed {
                    s.pending_commands.push(UiCommand::SyncPlacement);
                    notify_main_raw(main_hwnd, WM_UI_COMMAND);
                }
                let (in_use_count, hidden_when_collapsed) = s.collapsed_overflow_stats();
                let vis_summary: Vec<Value> = s
                    .dock_model()
                    .visible_rings
                    .iter()
                    .map(|r| json!({ "provider": r.provider, "key": r.card_key, "inUse": r.in_use }))
                    .collect();
                json!({
                    "provider": provider,
                    "visibleTiers": s.settings.visible_tiers(&provider),
                    "overflowMode": if s.settings.glass_dock_expanded { "inline-expanded" } else { "collapsed" },
                    "inUseCount": in_use_count,
                    "accountOffset": s.ring_offset,
                    "hiddenWhenCollapsed": hidden_when_collapsed,
                    "visibleRings": vis_summary,
                })
            };
            if changed {
                notify_state_dirty(&state, main_hwnd);
            }
            ApiResponseEnvelope::ok(rid, resp)
        }
        "ui.router.setVisible" => {
            let visible = params.get("visible").and_then(|v| v.as_bool()).unwrap_or(true);
            let hist_req = params.get("history").and_then(|v| v.as_bool()).unwrap_or(false);
            let details_req = params.get("details").and_then(|v| v.as_bool()).unwrap_or(false);
            {
                let mut s = write_state(&state);
                if let Some(pk) = params.get("projectKey").and_then(|v| v.as_str()) {
                    s.router_slot_id.clear();
                    s.reset_history_page();
                    s.router_project_key = if pk.trim().is_empty() { "all".into() } else { pk.to_string() };
                }
                if visible {
                    if params.get("projectKey").is_none() {
                        s.router_history_mode = hist_req;
                        s.router_details_mode = details_req;
                    }
                }
                s.revs.router += 1;
            }
            if visible {
                trigger_router_history_fetch(state.clone(), main_hwnd, &rt);
                push_ui_command(
                    &state,
                    main_hwnd,
                    UiCommand::OpenPanel {
                        view: "router".into(),
                        pin: true,
                        focus_card_key: None,
                    },
                );
            } else {
                push_ui_command(&state, main_hwnd, UiCommand::HidePanel);
            }
            notify_state_dirty(&state, main_hwnd);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "app.openSettings" => {
            push_ui_command(
                &state,
                main_hwnd,
                UiCommand::OpenPanel {
                    view: "settings".into(),
                    pin: true,
                    focus_card_key: None,
                },
            );
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "ui.codex.import.open" => {
            push_ui_command(
                &state,
                main_hwnd,
                UiCommand::OpenPanel {
                    view: "settings".into(),
                    pin: true,
                    focus_card_key: None,
                },
            );
            push_ui_command(&state, main_hwnd, UiCommand::PickCodexImportFiles);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "app.requestRefresh" => {
            let reload = params.get("reloadSettings").and_then(|v| v.as_bool()).unwrap_or(false);
            if reload {
                let st_bg = state.clone();
                let loaded = rt
                    .spawn_blocking(move || {
                        let _serial = SETTINGS_WRITER.lock().unwrap_or_else(|e| e.into_inner());
                        let paths = read_state(&st_bg).paths.clone();
                        AppSettings::load_checked(&paths)
                    })
                    .await;
                let mut s = write_state(&state);
                match loaded {
                    Ok(Ok(next)) => {
                        s.settings = next;
                        s.settings_write_protected = false;
                        s.revs.settings += 1;
                        s.revs.quota += 1;
                    }
                    _ => {
                        s.settings_write_protected = true;
                        return ApiResponseEnvelope::err(
                            rid,
                            "settings_unavailable",
                            "Reload failed. Last good settings retained.",
                            true,
                        );
                    }
                }
            }
            read_state(&state)
                .coords
                .activity_refresh_needed
                .store(true, Ordering::Release);
            trigger_quota_refresh_with_options(state.clone(), main_hwnd, &rt, false, true);
            push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
            notify_state_dirty(&state, main_hwnd);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "accounts.manage" => {
            let paths = read_state(&state).paths.clone();
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_string();
            let provider = params
                .get("provider")
                .and_then(|v| v.as_str())
                .map(String::from);
            let from_cockpit = params
                .get("fromCockpit")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let files: Vec<String> = params
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let ids: Vec<String> = params
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let verify = params
                .get("verify")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            match manage_provider_accounts(
                &paths,
                &action,
                provider.as_deref(),
                from_cockpit,
                &files,
                &ids,
                all,
                verify,
                offset,
                true,
            )
            .await
            {
                Ok(res) => {
                    if res.refresh_requested {
                        trigger_quota_refresh_with_options(
                            state.clone(),
                            main_hwnd,
                            &rt,
                            false,
                            true,
                        );
                    }
                    ApiResponseEnvelope::ok(rid, json!(res))
                }
                Err(e) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
            }
        }
        "codex.accounts.manage" => {
            let paths = read_state(&state).paths.clone();
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_string();
            let files: Vec<String> = params.get("files").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let ids: Vec<String> = params.get("ids").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let res = rt
                .spawn_blocking(move || {
                    manage_codex_accounts(&paths, &action, &files, &ids, all, offset, true)
                })
                .await;
            match res {
                Ok(Ok(res)) => {
                    if res.refresh_requested {
                        let st_c = state.clone();
                        rt.spawn_blocking(move || refresh_codex_accounts_cache(&st_c, main_hwnd));
                        trigger_quota_refresh(state.clone(), main_hwnd, &rt, false);
                    }
                    ApiResponseEnvelope::ok(rid, json!(res))
                }
                Ok(Err(e)) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
                Err(e) => ApiResponseEnvelope::err(rid, "internal_error", &e.to_string(), true),
            }
        }
        "cockpit.accounts.manage" => {
            let paths = read_state(&state).paths.clone();
            let action = params.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            if action == "sync" {
                match sync_cockpit_accounts(&paths).await {
                    Ok(v) => {
                        trigger_quota_refresh_with_options(state.clone(), main_hwnd, &rt, false, true);
                        ApiResponseEnvelope::ok(rid, v)
                    }
                    Err(e) => ApiResponseEnvelope::err(rid, e.code, &e.message, false),
                }
            } else {
                let platform = params.get("platform").and_then(|v| v.as_str()).map(String::from);
                let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                match rt
                    .spawn_blocking(move || {
                        list_cockpit_accounts(&paths, platform.as_deref(), offset)
                    })
                    .await
                {
                    Ok(v) => ApiResponseEnvelope::ok(rid, v),
                    Err(e) => ApiResponseEnvelope::err(rid, "internal_error", &e.to_string(), true),
                }
            }
        }
        "app.requestExit" => {
            // Delay Quit by 60ms so the NamedPipe JSON reply always flushes to the caller before process exit!
            let st_q = state.clone();
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                push_ui_command(&st_q, main_hwnd, UiCommand::Quit);
            });
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        _ => ApiResponseEnvelope::err(rid, "unknown_method", "API method is not supported.", false),
    }
}

/// Apply a message arriving from the embedded WebView2 UI (non-blocking, with explicit operation feedback!).
pub fn handle_webview_message(
    state: &Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: &tokio::runtime::Handle,
    raw_json: &str,
) -> Option<UiCommand> {
    let v: Value = serde_json::from_str(raw_json).ok()?;
    let action = v.get("action")?.as_str()?;
    match action {
        "hide" => return Some(UiCommand::HidePanel),
        "quitApp" => return Some(UiCommand::Quit),
        "openUpdateUrl" => {
            let url = state
                .read()
                .ok()
                .and_then(|s| s.available_update.as_ref().map(|u| u.page_url.clone()))
                .filter(|u| {
                    u.starts_with("https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/")
                });
            if let Some(u) = url {
                return Some(UiCommand::OpenUrl(u));
            }
        }
        "refreshQuota" => {
            trigger_quota_refresh(state.clone(), main_hwnd, rt, true);
        }
        "syncCockpit" => {
            let coords = read_state(state).coords.clone();
            if coords.sync_in_flight.swap(true, Ordering::AcqRel) {
                return None;
            }
            let (paths, zh) = {
                let mut s = write_state(state);
                let zh = s.is_zh();
                s.set_operation(
                    "syncCockpit",
                    "pending",
                    if zh {
                        "正在从 Cockpit 导入并直连验证账号..."
                    } else {
                        "Importing & verifying accounts from Cockpit..."
                    },
                );
                (s.paths.clone(), zh)
            };
            notify_state_dirty(state, main_hwnd);
            let st2 = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let cockpit_res = sync_cockpit_accounts(&paths).await;
                let paths_bg = paths.clone();
                let st_bg = st2.clone();
                let codex_res = rt2
                    .spawn_blocking(move || {
                        let res = manage_codex_accounts(&paths_bg, "sync", &[], &[], true, 0, true);
                        refresh_codex_accounts_cache(&st_bg, main_hwnd);
                        res
                    })
                    .await
                    .unwrap_or_else(|e| {
                        Err(zgs_core::providers::accounts::AccountsError {
                            code: "internal_error",
                            message: format!("Codex import task failed: {e}"),
                        })
                    });
                coords.sync_in_flight.store(false, Ordering::Release);

                let (status, msg) = match (&cockpit_res, &codex_res) {
                    (Ok(cv), Ok(cx)) => {
                        let tot = cv.get("importedToVault").and_then(|x| x.as_u64())
                            .or_else(|| cv.get("total").and_then(|x| x.as_u64()))
                            .unwrap_or(0);
                        let ver = cv.get("verified").and_then(|x| x.as_u64()).unwrap_or(0);
                        let fail = cv.get("failed").and_then(|x| x.as_u64()).unwrap_or(0);
                        let m = if zh {
                            if fail > 0 {
                                format!("导入验证完成：{ver}/{tot} 验证通过（{fail} 异常）· Codex 更新 {}", cx.changed)
                            } else {
                                format!("导入验证完成：{ver}/{tot} 验证通过 · Codex 更新 {}", cx.changed)
                            }
                        } else if fail > 0 {
                            format!("Imported & verified {ver}/{tot} ({fail} failed) · {} Codex updated", cx.changed)
                        } else {
                            format!("Imported & verified {ver}/{tot} · {} Codex updated", cx.changed)
                        };
                        ("success", m)
                    }
                    (Err(e), Ok(cx)) => {
                        let m = if zh {
                            format!("Codex 已导入（{} 变更）；未找到本机 Cockpit 凭证库（{}）", cx.changed, e.message)
                        } else {
                            format!("Codex imported ({} changed); Cockpit store unavailable ({})", cx.changed, e.message)
                        };
                        ("error", m)
                    }
                    (Ok(cv), Err(e)) => {
                        let ver = cv.get("verified").and_then(|x| x.as_u64()).unwrap_or(0);
                        let tot = cv.get("importedToVault").and_then(|x| x.as_u64())
                            .or_else(|| cv.get("total").and_then(|x| x.as_u64()))
                            .unwrap_or(0);
                        let m = if zh {
                            format!("已导入验证 {ver}/{tot} 个账号；Codex 导入失败（{}）", e.message)
                        } else {
                            format!("Imported & verified {ver}/{tot}; Codex import error ({})", e.message)
                        };
                        ("error", m)
                    }
                    (Err(e), Err(_)) => (
                        "error",
                        if zh {
                            format!("导入验证失败：{}", e.message)
                        } else {
                            format!("Import & verify failed: {}", e.message)
                        },
                    ),
                };
                if let Ok(mut s) = st2.write() {
                    s.set_operation("syncCockpit", status, msg);
                }
                notify_state_dirty(&st2, main_hwnd);
                trigger_quota_refresh_with_options(st2, main_hwnd, &rt2, false, true);
            });
        }
        "pickCodexImportFiles" => {
            return Some(UiCommand::PickCodexImportFiles);
        }
        "cancelCodexImport" => {
            if let Ok(mut s) = state.write() {
                s.import_preview = ImportPreviewState::default();
                s.revs.accounts += 1;
            }
            notify_state_dirty(state, main_hwnd);
        }
        "confirmCodexImport" => {
            let ids: Vec<String> = v
                .get("ids")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|e| e.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let all = v.get("all").and_then(|x| x.as_bool()).unwrap_or(false);
            let (paths, files, zh) = {
                let mut s = write_state(state);
                let zh = s.is_zh();
                let files = s.import_preview.files.clone();
                s.set_operation(
                    "importCodex",
                    "pending",
                    if zh { "正在加密导入 Codex 账号..." } else { "Importing Codex accounts..." },
                );
                (s.paths.clone(), files, zh)
            };
            notify_state_dirty(state, main_hwnd);
            let st2 = state.clone();
            let rt2 = rt.clone();
            rt.spawn_blocking(move || {
                match manage_codex_accounts(&paths, "import", &files, &ids, all, 0, true) {
                    Ok(res) => {
                        if let Ok(mut s) = st2.write() {
                            s.import_preview = ImportPreviewState::default();
                            s.set_operation(
                                "importCodex",
                                "success",
                                if zh {
                                    format!("已导入 {} 个 Codex 账号（共 {} 个）", res.changed, res.total)
                                } else {
                                    format!("Imported {} Codex account(s) ({} total)", res.changed, res.total)
                                },
                            );
                        }
                        refresh_codex_accounts_cache(&st2, main_hwnd);
                        trigger_quota_refresh(st2, main_hwnd, &rt2, false);
                    }
                    Err(e) => {
                        if let Ok(mut s) = st2.write() {
                            s.set_operation("importCodex", "error", e.message);
                        }
                        notify_state_dirty(&st2, main_hwnd);
                    }
                }
            });
        }
        "removeCodexAccount" => {
            if let Some(id) = v.get("id").and_then(|x| x.as_str()).map(String::from) {
                let (paths, zh) = {
                    let mut s = write_state(state);
                    let zh = s.is_zh();
                    s.set_operation(
                        "removeCodex",
                        "pending",
                        if zh { "正在移除 Codex 账号..." } else { "Removing Codex account..." },
                    );
                    (s.paths.clone(), zh)
                };
                notify_state_dirty(state, main_hwnd);
                let st2 = state.clone();
                let rt2 = rt.clone();
                rt.spawn_blocking(move || {
                    match manage_codex_accounts(&paths, "remove", &[], &[id], false, 0, true) {
                        Ok(res) => {
                            if let Ok(mut s) = st2.write() {
                                s.set_operation(
                                    "removeCodex",
                                    "success",
                                    if zh {
                                        format!("已移除账号（剩余 {} 个）", res.total)
                                    } else {
                                        format!("Removed account ({} remaining)", res.total)
                                    },
                                );
                            }
                            refresh_codex_accounts_cache(&st2, main_hwnd);
                            trigger_quota_refresh(st2, main_hwnd, &rt2, false);
                        }
                        Err(e) => {
                            if let Ok(mut s) = st2.write() {
                                s.set_operation("removeCodex", "error", e.message);
                            }
                            notify_state_dirty(&st2, main_hwnd);
                        }
                    }
                });
            }
        }
        "toggleHideCard" => {
            if let (Some(dock_id), Some(hidden)) = (
                v.get("dockId").and_then(|x| x.as_str()),
                v.get("hidden").and_then(|x| x.as_bool()),
            ) {
                let card_key = v.get("cardKey").and_then(|x| x.as_str()).unwrap_or("");
                let provider = v.get("provider").and_then(|x| x.as_str()).unwrap_or("");
                let mod_id = provider_module_id(provider);
                {
                    let mut s = write_state(state);
                    let zh = s.is_zh();
                    s.settings
                        .set_dock_item_hidden_with_aliases(dock_id, &[card_key, provider, mod_id], hidden);
                    s.revs.settings += 1;
                    s.revs.quota += 1;
                    s.set_operation(
                        "toggleHideCard",
                        "success",
                        if hidden {
                            if zh { "已从任务栏隐藏该账号" } else { "Hidden from taskbar" }
                        } else if zh {
                            "已恢复显示到任务栏"
                        } else {
                            "Restored to taskbar"
                        },
                    );
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "clearHiddenItems" => {
            {
                let mut s = write_state(state);
                let zh = s.is_zh();
                s.settings.hidden_dock_items.clear();
                s.revs.settings += 1;
                s.revs.quota += 1;
                s.set_operation(
                    "clearHiddenItems",
                    "success",
                    if zh { "已恢复全部隐藏的任务栏项" } else { "Restored all hidden dock items" },
                );
            }
            save_settings_bg(state, rt, main_hwnd);
            notify_state_dirty(state, main_hwnd);
            return Some(UiCommand::SyncPlacement);
        }
        "setTiers" => {
            if let (Some(prov), Some(arr)) = (
                v.get("provider").and_then(|x| x.as_str()),
                v.get("tiers").and_then(|x| x.as_array()),
            ) {
                let tiers: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                {
                    let mut s = write_state(state);
                    s.settings.set_visible_tiers(prov, tiers);
                    s.revs.settings += 1;
                    s.revs.quota += 1;
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setProviderRingWindow" => {
            if let Some(prov) = v.get("provider").and_then(|x| x.as_str()) {
                let mode = v
                    .get("mode")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty() && *s != "default");
                {
                    let mut s = write_state(state);
                    s.settings.set_provider_ring_window_mode(prov, mode);
                    s.revs.settings += 1;
                    s.revs.quota += 1;
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "moveBlock" => {
            if let Some(block_id) = v.get("blockId").and_then(|x| x.as_str()) {
                let before = v.get("beforeBlockId").and_then(|x| x.as_str());
                let changed = {
                    let mut s = write_state(state);
                    let ok = s.settings.move_dock_block(block_id, before).unwrap_or(false);
                    if ok {
                        s.ui_revision += 1;
                        s.revs.settings += 1;
                    }
                    ok
                };
                if changed {
                    save_settings_bg(state, rt, main_hwnd);
                    notify_state_dirty(state, main_hwnd);
                    return Some(UiCommand::SyncPlacement);
                }
            }
        }
        "selectRouterProject" => {
            if let Some(pk) = v.get("projectKey").and_then(|x| x.as_str()) {
                let is_all = pk.trim().is_empty() || pk.eq_ignore_ascii_case("all");
                let need_fetch = {
                    let mut s = write_state(state);
                    s.reset_history_page();
                    s.router_slot_id.clear();
                    s.router_project_key = if is_all { "all".into() } else { pk.to_string() };
                    if is_all && s.router_slot_id.is_empty() {
                        s.router_scoped_days.clear();
                    }
                    s.revs.router += 1;
                    !is_all || !s.router_slot_id.is_empty() || s.router_history_mode
                };
                if need_fetch {
                    trigger_router_history_fetch(state.clone(), main_hwnd, rt);
                }
                notify_state_dirty(state, main_hwnd);
            }
        }
        "selectRouterSlot" => {
            let sid = v
                .get("slotId")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .unwrap_or("");
            let need_fetch = {
                let mut s = write_state(state);
                s.reset_history_page();
                s.router_slot_id = sid.to_string();
                if sid.is_empty() && s.router_project_key == "all" {
                    s.router_scoped_days.clear();
                }
                s.revs.router += 1;
                !sid.is_empty() || s.router_project_key != "all" || s.router_history_mode
            };
            if need_fetch {
                trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            }
            notify_state_dirty(state, main_hwnd);
        }
        "setRouterViewMode" => {
            {
                let mut s = write_state(state);
                if let Some(h) = v.get("historyMode").and_then(|x| x.as_bool()) {
                    s.router_history_mode = h;
                }
                if let Some(d) = v.get("detailsMode").and_then(|x| x.as_bool()) {
                    s.router_details_mode = d;
                }
                s.revs.router += 1;
            }
            trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            notify_state_dirty(state, main_hwnd);
        }
        "setRouterFilters" => {
            {
                let mut s = write_state(state);
                if let Some(cat) = v.get("category").and_then(|x| x.as_str()) {
                    s.router_history_category = cat.to_string();
                }
                if let Some(out) = v.get("outcome").and_then(|x| x.as_str()) {
                    s.router_history_outcome = out.to_string();
                }
                if let Some(q) = v.get("query").and_then(|x| x.as_str()) {
                    s.router_history_query = q.to_string();
                }
                if let Some(off) = v.get("offset").and_then(|x| x.as_u64()) {
                    let offset = off as usize;
                    s.reset_history_page();
                    s.router_history_offset = offset;
                }
                s.revs.router += 1;
            }
            trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            notify_state_dirty(state, main_hwnd);
        }
        "exportRouterCsv" => {
            let pk = v
                .get("projectKey")
                .and_then(|x| x.as_str())
                .map(String::from)
                .unwrap_or_else(|| read_state(state).router_project_key.clone());
            return Some(UiCommand::ExportRouterCsv(pk));
        }
        "routerControl" => {
            let project_key = v
                .get("projectKey")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let request_id = v
                .get("requestId")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let ctrl_action = v
                .get("controlAction")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let queue_version = v
                .get("queueVersion")
                .and_then(|x| x.as_str())
                .map(String::from);
            let position = v.get("position").and_then(|x| x.as_i64());
            let queued_only = v.get("queuedOnly").and_then(|x| x.as_bool()).unwrap_or(false);
            let (instance_id, stale, zh, action, native_stop) = {
                let s = read_state(state);
                let router = &s.router;
                let mut action = ctrl_action.clone();
                let mut stop = None;
                let valid = if queued_only || ctrl_action == "move" {
                    s.router_project_key == project_key
                        && queue_version.as_ref().is_some_and(|v| !v.is_empty())
                        && router.direct_queued.iter().any(|item| {
                            item["projectKey"] == project_key
                                && item["requestId"].as_str().or_else(|| item["id"].as_str())
                                    == Some(request_id.as_str())
                                && item["version"].as_str().or_else(|| item["queueVersion"].as_str())
                                    == queue_version.as_deref()
                                && match ctrl_action.as_str() {
                                    "cancel" => queued_only && position.is_none(),
                                    "move" => {
                                        !queued_only
                                            && position.is_some_and(|n| {
                                                n > 0
                                                    && (n == 1
                                                        || item["rank"]
                                                            .as_i64()
                                                            .is_some_and(|rank| rank.abs_diff(n) == 1))
                                            })
                                    }
                                    _ => false,
                                }
                        })
                } else {
                    position.is_none()
                        && queue_version.is_none()
                        && router.active_views.iter().any(|view| {
                            if view["projectKey"] != project_key
                                || !zgs_core::router::direct_view_active_request(view)
                                    .is_some_and(|a| a["requestId"] == request_id)
                            {
                                return false;
                            }
                            match ctrl_action.as_str() {
                                "cancel" | "release" => true,
                                "stop" => {
                                    let primary = &view["resourceRecovery"]["primary"];
                                    let Some(qualified) = primary["action"].as_str().filter(|x| !x.is_empty())
                                    else {
                                        return false;
                                    };
                                    action = qualified.into();
                                    stop =
                                        primary["nativeStop"].as_str().filter(|n| !n.is_empty()).map(String::from);
                                    stop.is_some()
                                }
                                _ => false,
                            }
                        })
                };
                let fresh =
                    router.observed_at.is_some_and(|ts| (0..=10).contains(&(Utc::now() - ts).num_seconds()));
                (
                    router.instance_id.clone(),
                    !router.available || router.stale || !valid || !fresh || v["instanceId"] != router.instance_id,
                    s.settings.locale.to_ascii_lowercase().starts_with("zh"),
                    action,
                    stop,
                )
            };
            if stale || instance_id.is_empty() || project_key.is_empty() || request_id.is_empty() || ctrl_action.is_empty() {
                if let Ok(mut s) = state.write() {
                    s.set_operation(
                        "routerControl",
                        "error",
                        if zh {
                            "Router 离线或目标状态已过期，无法执行控制操作"
                        } else {
                            "Router offline or stale; control rejected"
                        },
                    );
                }
                notify_state_dirty(state, main_hwnd);
                return None;
            }
            let st2 = state.clone();
            rt.spawn(async move {
                let client = RouterClient::default();
                let res = client
                    .send_qualified_control(
                        &instance_id,
                        &project_key,
                        &request_id,
                        &action,
                        queue_version.as_deref(),
                        position,
                        queued_only,
                        native_stop.as_deref(),
                    )
                    .await;
                if let Ok(mut s) = st2.write() {
                    match res {
                        Ok(_) => s.set_operation(
                            "routerControl",
                            "success",
                            if zh {
                                format!("Router 控制指令已提交：{ctrl_action}")
                            } else {
                                format!("Router control sent: {ctrl_action}")
                            },
                        ),
                        Err(e) => s.set_operation(
                            "routerControl",
                            "error",
                            if zh {
                                format!("Router 控制失败：{e}")
                            } else {
                                format!("Router control failed: {e}")
                            },
                        ),
                    }
                }
                notify_state_dirty(&st2, main_hwnd);
            });
        }
        "clearFocusCard" => {
            if let Ok(mut s) = state.write() {
                s.focus_card_key = None;
                s.revs.quota += 1;
            }
            notify_state_dirty(state, main_hwnd);
        }
        "setModule" => {
            if let (Some(id), Some(en)) = (
                v.get("id").and_then(|x| x.as_str()),
                v.get("enabled").and_then(|x| x.as_bool()),
            ) {
                {
                    let mut s = write_state(state);
                    s.settings.set_module_enabled(id, en);
                    s.revs.settings += 1;
                }
                save_settings_bg(state, rt, main_hwnd);
                notify_state_dirty(state, main_hwnd);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setPref" | "setSetting" => {
            let key = v.get("key").and_then(|x| x.as_str()).unwrap_or("");
            let val = v.get("value")?;
            let mut placement_changed = false;
            let mut wake_quota = false;
            let mut reload_router_hist = false;
            {
                let mut s = write_state(state);
                match key {
                    "usageBoardCollapsedLedgers" | "usageProviderOrder" => {
                        let values = val
                            .as_array()?
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect::<Vec<_>>();
                        let values = zgs_core::settings::normalize_provider_list(&values);
                        if key == "usageProviderOrder" {
                            s.settings.usage_provider_order = values;
                        } else {
                            s.settings.usage_board_collapsed_ledgers = values;
                        }
                    }
                    "usageSelectedProvider" => {
                        if let Some(x) = val.as_str() {
                            s.settings.usage_selected_provider = x.to_string();
                        }
                    }
                    "usageBreakdownPeriod" => {
                        if let Some(x) = val.as_str() {
                            s.settings.usage_breakdown_period = x.to_string();
                        }
                    }
                    "usageActivityGrain" => {
                        if let Some(x) = val.as_str() {
                            s.settings.usage_activity_grain = x.to_string();
                        }
                    }
                    "usageBoardLightTheme" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.usage_board_light_theme = b;
                        }
                    }
                    "routerHistoryScope" => {
                        if let Some(x) = val.as_str() {
                            s.reset_history_page();
                            s.settings.router_history_scope = x.to_string();
                            reload_router_hist = true;
                        }
                    }
                    "locale" => {
                        if let Some(x) = val.as_str() {
                            s.settings.locale = x.to_string();
                        }
                    }
                    "refreshMinutes" => {
                        if let Some(n) = val.as_i64() {
                            s.settings.refresh_minutes = (n as i32).clamp(1, 60);
                            wake_quota = true;
                        }
                    }
                    "glassDockMaxRings" => {
                        if let Some(n) = val.as_i64() {
                            s.settings.glass_dock_max_rings = (n as i32).clamp(1, 12);
                            placement_changed = true;
                        }
                    }
                    "glassDockExpanded" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.glass_dock_expanded = b;
                            placement_changed = true;
                        }
                    }
                    "miniProviderAreaCollapsed" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.mini_provider_area_collapsed = b;
                            placement_changed = true;
                        }
                    }
                    "useTaskbarRings" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.use_taskbar_rings = b;
                            placement_changed = true;
                        }
                    }
                    "enableAlerts" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.enable_alerts = b;
                        }
                    }
                    "autoRefreshClaudeOAuth" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.auto_refresh_claude_oauth = b;
                        }
                    }
                    "enableAnimations" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.enable_animations = b;
                        }
                    }
                    "backgroundPalette" => {
                        if let Some(x) = val.as_str() {
                            s.settings.background_palette = x.to_string();
                            placement_changed = true;
                        }
                    }
                    "antigravityPrimaryGroup" => {
                        if let Some(x) = val.as_str() {
                            s.settings.antigravity_primary_group = x.to_string();
                            placement_changed = true;
                        }
                    }
                    "taskbarDocked" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.taskbar_docked = b;
                            placement_changed = true;
                        }
                    }
                    "embedInTaskbar" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.embed_in_taskbar = b;
                            placement_changed = true;
                        }
                    }
                    "openAtLogin" => {
                        if let Some(b) = val.as_bool() {
                            s.settings.open_at_login = b;
                        }
                    }
                    "dockRingWindowMode" => {
                        if let Some(x) = val.as_str() {
                            s.settings.dock_ring_window_mode = x.to_string();
                            placement_changed = true;
                        }
                    }
                    _ => {}
                }
                s.revs.settings += 1;
            }
            if wake_quota {
                read_state(state).coords.quota_wake.notify_one();
            }
            if reload_router_hist {
                trigger_router_history_fetch(state.clone(), main_hwnd, rt);
            }
            save_settings_bg(state, rt, main_hwnd);
            notify_state_dirty(state, main_hwnd);
            if placement_changed {
                return Some(UiCommand::SyncPlacement);
            }
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use zgs_core::providers::QuotaCard;

    fn test_card(key: &str, provider: &str, used: f64, source: &str, id_hash: Option<&str>) -> QuotaCard {
        QuotaCard {
            key: key.into(),
            provider: provider.into(),
            label: key.into(),
            badge: Some("Pro".into()),
            accent: "#739df5".into(),
            active: source != "cockpit-cache",
            account_hint: None,
            selector: Some(key.into()),
            identity_hash: id_hash.map(String::from),
            source: source.into(),
            windows: vec![QuotaWindow {
                label: "7d".into(),
                used_percent: Some(used),
                resets_at: None,
                duration_seconds: 604_800,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            }],
            balance_text: None,
            credits_balance: None,
            subscription_active_until: None,
            benefits: Default::default(),
            reset_cards: None,
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            captured_at: None,
            attempted_at: None,
            error: None,
        }
    }

    #[test]
    fn fresh_router_polls_replace_running_state_and_recover_after_loss() {
        let now = Utc::now();
        let sample = |n: i64| RouterOverview {
            available: true,
            instance_id: "A".into(),
            observed_at: Some(now + chrono::Duration::seconds(n)),
            queued_count: n + 1,
            verify_queued_count: n,
            state: "running".into(),
            running_count: 1,
            verify_overview: Some(json!({"active":[{"slotId":"v1"}]})),
            ..Default::default()
        };
        let mut state = RouterOverview::default();
        for n in [1, 2, 3] {
            apply_router_poll(&mut state, sample(n));
            assert!(state.available && !state.stale);
            assert_eq!(state.queued_count, n + 1);
            assert_eq!(state.observed_at, sample(n).observed_at);
        }
        let partial = || RouterOverview {
            available: true, stale: true, instance_id: "A".into(), queued_count: 2, ..Default::default()
        };
        for _ in 0..2 {
            apply_router_poll(&mut state, partial());
            assert!(state.stale);
            assert_eq!((state.queued_count, state.running_count), (5, 1));
            assert_eq!(state.observed_at, sample(3).observed_at);
        }
        apply_router_poll(&mut state, RouterOverview::default());
        assert!(!state.available && state.stale);
        apply_router_poll(&mut state, sample(6));
        assert!(state.available && !state.stale);
        assert_eq!(state.queued_count, 7);
        apply_router_poll(&mut state, RouterOverview { instance_id: "B".into(), ..partial() });
        assert!(state.verify_overview.is_none());
        assert_eq!(state.queued_count, 2);
    }

    #[test]
    fn observed_capacity_updates_only_with_usage_and_resets_with_window() {
        let mut sample = WindowSample::default();
        sample.record("a".into(), 25., 0);
        sample.record("a".into(), 25., 900);
        assert_eq!(sample.capacity, None);
        sample.record("a".into(), 30., 100);
        assert_eq!(sample.capacity, Some(20000));
        sample.record("a".into(), 30., 1000);
        assert_eq!(sample.capacity, Some(20000));
        sample.record("b".into(), 0., 0);
        assert_eq!((sample.observed, sample.capacity), (0, None));
    }

    #[test]
    fn collapsed_dock_shows_only_in_use_accounts_and_folds_unused_into_overflow() {
        let tmp = std::env::temp_dir().join(format!("zgs-state-test-{}", uuid::Uuid::new_v4().simple()));
        let paths = AppPaths::for_data_dir(tmp.clone());
        let mut s = SharedAppState::new(paths);
        s.settings.glass_dock_expanded = false;
        s.settings.glass_dock_max_rings = 6;
        s.quota.cards = vec![
            test_card("codex.active", "codex", 10.0, "local", Some("h_codex_1")),
            test_card("codex.idle", "codex", 65.0, "cockpit", Some("h_codex_2")),
            test_card(
                "cockpit:antigravity:a1",
                "antigravity",
                0.0,
                "cockpit-cache",
                Some("4BE83DEA76C4144C492F438E6B39D2CE3A78F70D465D809BFE3CE6EE64BE7987"),
            ),
            test_card(
                "cockpit:antigravity:a2",
                "antigravity",
                85.0,
                "cockpit-cache",
                Some("FDA1E9EF2718EFE81928F9C28C9CC9ED2144E38D33BFAA948923BEEE4D19EE60"),
            ),
            test_card("grok.local", "grok", 50.0, "api", Some("h_grok")),
        ];
        s.activity = UsageActivitySnapshot {
            home_selectors: Default::default(),
            provider_active: [
                ("codex".into(), Some(true)),
                ("antigravity".into(), Some(true)),
                ("grok".into(), Some(false)),
            ]
            .into_iter()
            .collect(),
            active_antigravity_identities: Some(["4be83dea76c4144c".into()].into_iter().collect()),
            active_codex_selectors: Some(["codex.active".into()].into_iter().collect()),
            active_codex_identities: HashSet::new(),
            active_grok_identities: HashSet::new(),
        };

        // Collapsed: ONLY codex.active (90% rem) & agy a1 (100% rem!) stay visible;
        // unused accounts with partial usage (codex.idle 35%, agy a2 15%, grok 50%) collapse into +3!
        let m = s.dock_model();
        let vis_keys: Vec<&str> = m.visible_rings.iter().map(|r| r.card_key.as_str()).collect();
        assert_eq!(vis_keys, vec!["codex.active", "cockpit:antigravity:a1"]);
        assert_eq!(m.hidden_ring_count, 3);
        assert!(m.overflow_urgent, "agy a2 has 15% remaining so +3 chip should flag urgent");
        assert!(!m.show_collapse_overflow);

        // When ZERO accounts are in use, collapsed dock shows 0 rings and +5 (never forces an unused ring!)
        s.activity.provider_active.insert("codex".into(), Some(false));
        s.activity.provider_active.insert("antigravity".into(), Some(false));
        let m_none = s.dock_model();
        assert!(m_none.visible_rings.is_empty());
        assert_eq!(m_none.hidden_ring_count, 5);

        // Expanded: shows all 5 accounts inline and exposes `<` collapse chip!
        s.settings.glass_dock_expanded = true;
        let m_exp = s.dock_model();
        assert_eq!(m_exp.visible_rings.len(), 5);
        assert_eq!(m_exp.hidden_ring_count, 0);
        assert!(m_exp.show_collapse_overflow);

        // Multi-account index badges: Codex (2 eligible) -> Some(1), Some(2); AGY (2 eligible) -> Some(1), Some(2); Grok (1 eligible) -> None!
        let codex_indices: Vec<Option<usize>> = m_exp
            .visible_rings
            .iter()
            .filter(|r| r.provider == "codex")
            .map(|r| r.account_index)
            .collect();
        assert_eq!(codex_indices, vec![Some(1), Some(2)]);
        let grok_idx = m_exp
            .visible_rings
            .iter()
            .find(|r| r.provider == "grok")
            .unwrap()
            .account_index;
        assert_eq!(grok_idx, None);

        // Adaptive ring cap clamps collapsed taskbar rings while preserving overflow count
        s.settings.glass_dock_expanded = false;
        s.settings.taskbar_docked = true;
        s.activity.provider_active.insert("codex".into(), Some(true));
        s.activity.provider_active.insert("antigravity".into(), Some(true));
        s.adaptive_ring_cap = Some(1);
        let m_capped = s.dock_model();
        assert_eq!(m_capped.visible_rings.len(), 1);
        assert_eq!(m_capped.hidden_ring_count, 4);

        // Expected remaining pace tick: 50% time remaining on 7d window -> ~50.0%
        s.quota.cards[0].windows[0].resets_at = Some(Utc::now() + chrono::Duration::seconds(302_400));
        let m_pace = s.dock_model();
        let exp = m_pace.visible_rings[0].expected_remaining_percent.unwrap();
        assert!((exp - 50.0).abs() < 1.0, "expected ~50%, got {exp}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compute_model_speeds_splits_mid_turn_model_switch_and_never_borrows_last_response() {
        let now = Utc::now();
        let base_turn = |provider_id: &str, turn_id: &str, model: &str| ConversationTurn {
            provider_id: provider_id.into(),
            instance_label: "Codex".into(),
            session_id: "s1".into(),
            turn_id: turn_id.into(),
            model: Some(model.into()),
            effort: Some("high".into()),
            service_tier: None,
            project_name: None,
            title: None,
            codex_home: None,
            instance_remaining_percent: None,
            started_at: now - chrono::Duration::seconds(30),
            observed_at: now,
            input_tokens: Some(1000),
            cached_input_tokens: None,
            cache_write_tokens: None,
            output_tokens: 1000,
            elapsed_seconds: 30.0,
            completed: true,
            interrupted: false,
            stale: false,
            first_token_seconds: None,
            turn_avg_tok_s: Some(33.3),
            last_response_tok_s: Some(999.0),
            window_tok_s: 0.0,
            confirmed_tok_s: 0.0,
            estimated_tok_s: 0.0,
            turn_llm_output_tokens: 0,
            turn_llm_duration_secs: 0.0,
            turn_model_buckets: Vec::new(),
            phase: "completed".into(),
            cache_hit_percent: None,
        };

        // Turn 1: switched mid-turn from model-a (400 tok / 10s = 40 tok/s, max call 60) to model-b (600 tok / 5s = 120 tok/s, max call 150)
        let mut t_switch = base_turn("codex", "t1", "model-b");
        t_switch.turn_llm_output_tokens = 1000;
        t_switch.turn_llm_duration_secs = 15.0;
        t_switch.turn_model_buckets = vec![
            zgs_core::scanner::TurnModelLlmBucket {
                model: "model-a".into(),
                effort: Some("low".into()),
                output_tokens: 400,
                duration_secs: 10.0,
                sample_count: 2,
                max_call_tok_s: 60.0,
            },
            zgs_core::scanner::TurnModelLlmBucket {
                model: "model-b".into(),
                effort: Some("high".into()),
                output_tokens: 600,
                duration_secs: 5.0,
                sample_count: 2,
                max_call_tok_s: 150.0,
            },
        ];

        // Turn 2: completed turn with NO pure-LLM duration (only last_response_tok_s = 999.0) -> MUST be excluded!
        let t_no_llm = base_turn("codex", "t2", "model-c");

        // Turn 3: different provider with same model name -> stays separated by providerId!
        let mut t_other_prov = base_turn("agy", "t3", "model-b");
        t_other_prov.turn_llm_output_tokens = 500;
        t_other_prov.turn_llm_duration_secs = 10.0;
        t_other_prov.turn_model_buckets = vec![zgs_core::scanner::TurnModelLlmBucket {
            model: "model-b".into(),
            effort: Some("high".into()),
            output_tokens: 500,
            duration_secs: 10.0,
            sample_count: 1,
            max_call_tok_s: 50.0,
        }];

        let rows = compute_model_speeds(&[t_switch, t_no_llm, t_other_prov]);
        assert_eq!(rows.len(), 3, "model-c without pure-LLM duration must be omitted");
        assert!(rows.iter().all(|r| r["model"].as_str() != Some("model-c")));

        let codex_a = rows
            .iter()
            .find(|r| r["providerId"] == "codex" && r["model"] == "model-a")
            .unwrap();
        assert!((codex_a["avgLlmTokS"].as_f64().unwrap() - 40.0).abs() < 0.01);
        assert!((codex_a["maxLlmTokS"].as_f64().unwrap() - 60.0).abs() < 0.01);
        assert!(codex_a["avgTurnTokS"].is_null(), "multi-model turn must not assign whole-turn wall speed to one bucket");

        let codex_b = rows
            .iter()
            .find(|r| r["providerId"] == "codex" && r["model"] == "model-b")
            .unwrap();
        assert!((codex_b["avgLlmTokS"].as_f64().unwrap() - 120.0).abs() < 0.01);
        assert!((codex_b["maxLlmTokS"].as_f64().unwrap() - 150.0).abs() < 0.01);

        let agy_b = rows
            .iter()
            .find(|r| r["providerId"] == "agy" && r["model"] == "model-b")
            .unwrap();
        assert!((agy_b["avgLlmTokS"].as_f64().unwrap() - 50.0).abs() < 0.01);

        // Over 12 global model combinations: a provider ranked #13+ MUST still be retained so single-provider filter works!
        let mut many_turns = Vec::new();
        for i in 0..13usize {
            let mut t = base_turn("codex", &format!("tc{i}"), &format!("codex-m{i}"));
            t.turn_llm_output_tokens = 2000;
            t.turn_llm_duration_secs = 10.0;
            t.turn_model_buckets = vec![zgs_core::scanner::TurnModelLlmBucket {
                model: format!("codex-m{i}"),
                effort: None,
                output_tokens: 2000,
                duration_secs: 10.0,
                sample_count: 1,
                max_call_tok_s: 200.0,
            }];
            many_turns.push(t.clone());
            many_turns.push(t); // 2 samples each so all 13 codex rows rank above grok (1 sample)
        }
        let mut t_grok = base_turn("grok", "tg1", "grok-4");
        t_grok.turn_llm_output_tokens = 500;
        t_grok.turn_llm_duration_secs = 10.0;
        t_grok.turn_model_buckets = vec![zgs_core::scanner::TurnModelLlmBucket {
            model: "grok-4".into(),
            effort: None,
            output_tokens: 500,
            duration_secs: 10.0,
            sample_count: 1,
            max_call_tok_s: 50.0,
        }];
        many_turns.push(t_grok);
        let many_rows = compute_model_speeds(&many_turns);
        assert!(
            many_rows.iter().any(|r| r["providerId"] == "grok" && r["model"] == "grok-4"),
            "provider ranked past global #12 must still be retained for single-provider view"
        );
    }

    #[test]
    fn merge_codex_local_telemetry_blocks_stale_resurrection_and_estimate_regression() {
        use zgs_core::providers::{QuotaCard, QuotaTokenEstimate};
        let reset = Utc::now() + chrono::Duration::days(5);
        let mk_est = |cap: i64, multi: bool| QuotaTokenEstimate {
            observed_tokens: 300_000_000,
            observed_span_percent: 15.0,
            covers_cycle_start: true,
            current_capacity_tokens: Some(cap),
            current_capacity_usd: None,
            average_capacity_tokens: None,
            median_capacity_tokens: Some(4_800_000_000),
            median_capacity_usd: None,
            max_capacity_tokens: None,
            completed_cycles: 1,
            calibrated_cycles: 1,
            capacity_tokens_min: None,
            capacity_tokens_max: None,
            capacity_usd_min: None,
            capacity_usd_max: None,
            preliminary: false,
            multi_device_partial: multi,
            local_coverage_percent: multi.then_some(45),
            source: "jsonl-closed-bucket".into(),
        };
        let fresh_card: QuotaCard = serde_json::from_value(serde_json::json!({
            "key": "codex.a",
            "provider": "codex",
            "label": "Codex",
            "badge": "pro",
            "accent": "#45bfa3",
            "active": true,
            "source": "local",
            "selector": "sel-a",
            "capturedAt": Utc::now(),
            "windows": [{
                "label": "7d",
                "usedPercent": 20.0,
                "resetsAt": reset,
                "durationSeconds": 604800,
                "unlimited": false,
                "tokenEstimate": mk_est(2_000_000_000, true),
            }]
        }))
        .unwrap();
        let mut stale_card = fresh_card.clone();
        stale_card.account_today_tokens = Some(200_000_000);
        stale_card.account_today_date = Some("2026-12-27".into());
        stale_card.account_today_source = Some("local-jsonl".into());
        stale_card.windows[0].token_estimate = Some(mk_est(4_000_000_000, false));

        // 1) Concurrent `refresh_all` incremented `revs.quota` from 10 -> 11: Loop 4 MUST skip merge!
        let mut quota = QuotaSnapshot {
            cards: vec![fresh_card.clone()],
            ..Default::default()
        };
        let mut rev = 11u64;
        assert!(!merge_codex_local_telemetry_into_quota(
            &mut quota,
            &mut rev,
            10,
            vec![stale_card.clone()],
        ));
        assert_eq!(rev, 11);
        assert_eq!(quota.cards[0].account_today_tokens, None);
        assert!(quota.cards[0].windows[0].token_estimate.as_ref().unwrap().multi_device_partial);

        // 2) Account selector switched even with matching rev: MUST NOT copy onto wrong account!
        let mut wrong_sel = stale_card.clone();
        wrong_sel.selector = Some("sel-other".into());
        assert!(!merge_codex_local_telemetry_into_quota(
            &mut quota,
            &mut rev,
            11,
            vec![wrong_sel],
        ));
        assert_eq!(rev, 11);
        assert_eq!(quota.cards[0].account_today_tokens, None);

        // 3) Matching rev & selector applies cleanly and increments rev.
        assert!(merge_codex_local_telemetry_into_quota(
            &mut quota,
            &mut rev,
            11,
            vec![stale_card],
        ));
        assert_eq!(rev, 12);
        assert_eq!(quota.cards[0].account_today_tokens, Some(200_000_000));
    }

    #[test]
    fn quota_patch_rev_advances_on_settings_change_and_operation_reports_not_busy() {
        let tmp = std::env::temp_dir().join(format!("zgs-patch-rev-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(tmp.clone());
        paths.cockpit_dir = tmp.join("cockpit");
        paths.bridge_registry = tmp.join("bridge").join("instances.json");
        let mut s = SharedAppState::new(paths);
        s.quota.cards = vec![test_card("codex.a", "codex", 20.0, "local", Some("h1"))];
        s.revs.quota = 5;
        s.revs.settings = 2;
        s.revs.operation = 1;

        let mut sent = DomainRevs::default();
        let snap1: Value = serde_json::from_str(
            &s.build_webview_patch("quota", true, &mut sent, true).unwrap(),
        )
        .unwrap();
        let rev1 = snap1["parts"]["quota"]["rev"].as_u64().unwrap();
        assert_eq!(rev1, 7);
        assert_eq!(snap1["parts"]["quota"]["value"]["cardMeta"]["codex.a"]["hidden"], false);

        // Simulate hiding a card via settings change ONLY (even without bumping revs.quota):
        // quota part rev MUST still strictly increase so app.js never drops the update.
        let did = s.quota.cards[0].dock_item_id();
        s.settings.set_dock_item_hidden_with_aliases(&did, &["codex.a", "codex"], true);
        s.revs.settings += 1;
        let patch2: Value = serde_json::from_str(
            &s.build_webview_patch("quota", true, &mut sent, false).unwrap(),
        )
        .unwrap();
        let rev2 = patch2["parts"]["quota"]["rev"].as_u64().unwrap();
        assert!(rev2 > rev1, "quota rev must advance from {rev1}, got {rev2}");
        assert_eq!(patch2["parts"]["quota"]["value"]["cardMeta"]["codex.a"]["hidden"], true);

        // Clearing quota_in_flight before bumping revs.operation delivers quotaBusy=false.
        s.coords.quota_in_flight.store(false, Ordering::Release);
        s.revs.operation += 1;
        let patch3: Value = serde_json::from_str(
            &s.build_webview_patch("quota", true, &mut sent, false).unwrap(),
        )
        .unwrap();
        assert_eq!(patch3["parts"]["operation"]["value"]["quotaBusy"], false);
        assert_eq!(patch3["parts"]["operation"]["rev"], 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn adaptive_ring_cap_preserves_in_use_floor_and_never_clamps_expanded_mode() {
        let tmp = std::env::temp_dir().join(format!("zgs-ring-cap-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(tmp.clone());
        paths.cockpit_dir = tmp.join("cockpit");
        paths.bridge_registry = tmp.join("bridge").join("instances.json");
        let mut s = SharedAppState::new(paths);
        s.settings.taskbar_docked = true;
        s.settings.glass_dock_max_rings = 6;
        s.quota.cards = vec![
            test_card("codex.1", "codex", 10.0, "local", Some("h1")),
            test_card("codex.2", "codex", 20.0, "cockpit", Some("h2")),
            test_card(
                "cockpit:antigravity:u1",
                "antigravity",
                15.0,
                "cockpit-cache",
                Some("4BE83DEA76C4144C492F438E6B39D2CE3A78F70D465D809BFE3CE6EE64BE7987"),
            ),
            test_card(
                "cockpit:antigravity:u2",
                "antigravity",
                25.0,
                "cockpit-cache",
                Some("FDA1E9EF2718EFE81928F9C28C9CC9ED2144E38D33BFAA948923BEEE4D19EE60"),
            ),
            test_card("codex.idle", "codex", 50.0, "cockpit", Some("h_idle")),
        ];
        // Note: `test_card` uses badge "Pro"; include "pro" in antigravity visible tiers for test cards.
        s.settings.antigravity_dock_visible_tiers = Some(vec!["pro".into(), "ultra".into()]);
        s.activity = UsageActivitySnapshot {
            home_selectors: Default::default(),
            provider_active: [
                ("codex".into(), Some(true)),
                ("antigravity".into(), Some(true)),
            ]
            .into_iter()
            .collect(),
            active_antigravity_identities: Some(
                ["4be83dea76c4144c".into(), "fda1e9ef2718efe8".into()]
                    .into_iter()
                    .collect(),
            ),
            active_codex_selectors: Some(["codex.1".into(), "codex.2".into()].into_iter().collect()),
            active_codex_identities: HashSet::new(),
            active_grok_identities: HashSet::new(),
        };

        let synthetic_width = |_st: &SharedAppState, c: usize| 186 + (c as i32) * 32;

        // 1) Narrow 127 DIP RDP taskbar in collapsed mode: floors adaptive cap at 4 in-use rings (never 0!)
        s.settings.glass_dock_expanded = false;
        assert!(apply_adaptive_taskbar_ring_cap(
            &mut s,
            Some(127),
            true,
            false,
            false,
            synthetic_width
        ));
        assert_eq!(s.adaptive_ring_cap, Some(4));
        let m_col = s.dock_model();
        assert_eq!(m_col.visible_rings.len(), 4);
        assert_eq!(m_col.hidden_ring_count, 1);
        assert_eq!(s.collapsed_overflow_stats(), (4, 1));

        // 2) Even if a stale `Some(0)` existed before expanding, expanded mode clears it and renders all 5 rings!
        s.adaptive_ring_cap = Some(0);
        s.settings.glass_dock_expanded = true;
        let m_before_clear = s.dock_model();
        assert_eq!(m_before_clear.visible_rings.len(), 5);
        assert!(apply_adaptive_taskbar_ring_cap(
            &mut s,
            Some(127),
            true,
            true,
            false,
            synthetic_width
        ));
        assert_eq!(s.adaptive_ring_cap, None);

        // 3) Missing `clear_lw` (`None`) clears stale adaptive cap instead of leaving `Some(0)` stuck.
        s.adaptive_ring_cap = Some(0);
        s.settings.glass_dock_expanded = false;
        assert!(apply_adaptive_taskbar_ring_cap(
            &mut s,
            None,
            true,
            false,
            false,
            synthetic_width
        ));
        assert_eq!(s.adaptive_ring_cap, None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refresh_turns_preserves_cached_activity_on_throttled_ticks_and_drag_handles_none_point() {
        let tmp = std::env::temp_dir().join(format!("zgs-throttle-test-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(tmp.clone());
        paths.cockpit_dir = tmp.join("cockpit");
        paths.bridge_registry = tmp.join("bridge").join("instances.json");
        let mut s = SharedAppState::new(paths);
        let now = Utc::now();
        let mut card = test_card("codex.main", "codex", 35.0, "local", Some("h1"));
        card.windows[0].resets_at = Some(now + chrono::Duration::days(4));
        s.quota.cards = vec![card];
        s.activity.home_selectors.insert("home-a".into(), "codex.main".into());

        let mk_turn = |out_tok: i64| ConversationTurn {
            provider_id: "codex".into(),
            instance_label: "Codex".into(),
            session_id: "s1".into(),
            turn_id: "t1".into(),
            model: Some("gpt-5".into()),
            effort: None,
            service_tier: None,
            project_name: None,
            title: Some("Task".into()),
            codex_home: Some("home-a".into()),
            instance_remaining_percent: None,
            started_at: now - chrono::Duration::seconds(10),
            observed_at: now,
            input_tokens: Some(1000),
            cached_input_tokens: None,
            cache_write_tokens: None,
            output_tokens: out_tok,
            elapsed_seconds: 10.0,
            completed: false,
            interrupted: false,
            stale: false,
            first_token_seconds: None,
            turn_avg_tok_s: None,
            last_response_tok_s: None,
            window_tok_s: 10.0,
            confirmed_tok_s: 10.0,
            estimated_tok_s: 0.0,
            turn_llm_output_tokens: 0,
            turn_llm_duration_secs: 0.0,
            turn_model_buckets: Vec::new(),
            phase: "generating".into(),
            cache_hit_percent: None,
        };

        // Pass 1 with explicit activity snapshot, Pass 2 throttled (activity = None):
        // ring remaining % and observed token delta MUST stay populated without flickering!
        let snap = s.activity.clone();
        s.refresh_turns(vec![mk_turn(200)], Some(&snap));
        assert_eq!(s.turns[0].instance_remaining_percent, Some(65.0));

        s.refresh_turns(vec![mk_turn(500)], None);
        assert_eq!(s.turns[0].instance_remaining_percent, Some(65.0));
        assert_eq!(s.samples["codex.main"]["7d"].observed, 300);

        // Scrollbar drag start with point=None must return false without panicking even when pointer was over bar.
        s.preview.select(PreviewTarget::Rate, true);
        s.turns = (0..8).map(|i| {
            let mut t = mk_turn(100 + i);
            t.session_id = format!("s{i}");
            t
        }).collect();
        s.preview.pointer = Some((622, 120));
        assert!(!s.drag_preview(None, true, false));

        // eligible_in_use_ring_count must match partition_eligible_dock_rings().0.len()
        s.activity.provider_active.insert("codex".into(), Some(true));
        s.activity.active_codex_selectors = Some(["codex.main".into()].into_iter().collect());
        assert_eq!(s.eligible_in_use_ring_count(), s.partition_eligible_dock_rings().0.len());
        assert_eq!(s.eligible_in_use_ring_count(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sleep_or_shutdown_has_no_lost_wakeup_race() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // 1) Pre-signaled shutdown (notify_waiters already fired before sleep_or_shutdown):
            //    must return immediately instead of waiting 30s.
            let coords = Arc::new(RuntimeCoords::default());
            coords.shutdown.store(true, Ordering::Release);
            coords.shutdown_notify.notify_waiters();
            let t0 = Instant::now();
            assert!(sleep_or_shutdown(&coords, Duration::from_secs(30)).await);
            assert!(
                sleep_or_wake_or_shutdown(&coords, &coords.quota_wake, Duration::from_secs(30))
                    .await
            );
            assert!(
                t0.elapsed() < Duration::from_millis(500),
                "pre-signaled shutdown should wake immediately, took {:?}",
                t0.elapsed()
            );

            // 2) Concurrent shutdown while parked in sleep_or_shutdown + sleep_or_wake_or_shutdown.
            let coords2 = Arc::new(RuntimeCoords::default());
            let c_a = coords2.clone();
            let c_b = coords2.clone();
            let waiter_a = tokio::spawn(async move {
                sleep_or_shutdown(&c_a, Duration::from_secs(30)).await
            });
            let waiter_b = tokio::spawn(async move {
                sleep_or_wake_or_shutdown(&c_b, &c_b.quota_wake, Duration::from_secs(30)).await
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            let t1 = Instant::now();
            coords2.shutdown.store(true, Ordering::Release);
            coords2.shutdown_notify.notify_waiters();
            assert!(waiter_a.await.unwrap());
            assert!(waiter_b.await.unwrap());
            assert!(
                t1.elapsed() < Duration::from_secs(1),
                "concurrent shutdown should wake promptly, took {:?}",
                t1.elapsed()
            );

            // 3) Normal quota_wake and timeout return false while shutdown is unset.
            let coords3 = Arc::new(RuntimeCoords::default());
            coords3.quota_wake.notify_one();
            assert!(
                !sleep_or_wake_or_shutdown(&coords3, &coords3.quota_wake, Duration::from_secs(30))
                    .await
            );
            assert!(!sleep_or_shutdown(&coords3, Duration::from_millis(5)).await);
        });
    }
}
