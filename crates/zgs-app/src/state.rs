use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use zgs_core::PRODUCT_VERSION;
use zgs_core::ipc::{
    ApiRequestEnvelope, ApiResponseEnvelope, UiBounds, WindowInspection,
    current_session_pipe_name, spawn_pipe_server,
};
use zgs_core::ledger::{UnifiedTokenLedger, UnifiedTokenSummary};
use zgs_core::paths::{AppPaths, sha256_hex};
use zgs_core::providers::accounts::{
    list_cockpit_accounts, manage_codex_accounts, sync_cockpit_accounts,
};
use zgs_core::providers::{QuotaEngine, QuotaSnapshot, dock_account_counts};
use zgs_core::rate::LiveOutputRate;
use zgs_core::router::{RouterClient, RouterOverview};
use zgs_core::scanner::{ConversationTurn, UnifiedConversationScanner};
use zgs_core::settings::{
    AppSettings, MODULE_ROUTER, MODULE_SYSTEM_METRICS, apply_startup_registration,
};
use zgs_core::sysmetrics::{SystemMetricsSampler, SystemMetricsSnapshot};

use crate::dock::DockHitZone;

pub const WM_STATE_UPDATED: u32 = WM_APP + 1;
pub const WM_UI_COMMAND: u32 = WM_APP + 2;

#[derive(Debug, Clone)]
pub enum UiCommand {
    OpenPanel { view: String, pin: bool },
    HidePanel,
    SyncPlacement,
    Quit,
}

#[derive(Debug, Clone)]
pub struct DockRingItem {
    pub provider: String,
    pub accent: String,
    pub remaining_percent: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct DockRenderModel {
    pub collapsed: bool,
    pub show_collapse_overflow: bool,
    pub palette: String,
    pub hovered_zone: Option<DockHitZone>,
    pub visible_rings: Vec<DockRingItem>,
    pub hidden_ring_count: usize,
    pub router_enabled: bool,
    pub router_state: String,
    pub router_queued: i64,
    pub show_system: bool,
    pub cpu_pct: Option<f64>,
    pub mem_pct: Option<f64>,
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
    pub remote_session: bool,
    pub panel_visible: bool,
    pub panel_view: String,
}

pub struct SharedAppState {
    pub paths: AppPaths,
    pub build_id: Option<String>,
    pub settings: AppSettings,
    pub quota: QuotaSnapshot,
    pub tokens: UnifiedTokenSummary,
    pub live_rate: LiveOutputRate,
    pub turns: Vec<ConversationTurn>,
    pub scanned_bytes: u64,
    pub system: SystemMetricsSnapshot,
    pub router: RouterOverview,
    pub window: WindowRuntimeSnapshot,
    pub router_project_key: String,
    pub ui_revision: i64,
    pub config_revision: i64,
    pub pending_commands: Vec<UiCommand>,
}

impl SharedAppState {
    pub fn new(paths: AppPaths) -> Self {
        let (settings, _) = AppSettings::load_or_default(&paths);
        let build_id = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| sha256_hex(&b));
        let engine = QuotaEngine::new(paths.clone());
        let quota = engine.load_cached();
        Self {
            paths,
            build_id,
            settings,
            quota,
            tokens: UnifiedTokenSummary::default(),
            live_rate: LiveOutputRate::default(),
            turns: Vec::new(),
            scanned_bytes: 0,
            system: SystemMetricsSnapshot::default(),
            router: RouterOverview::default(),
            window: WindowRuntimeSnapshot { dpi: 96, ..Default::default() },
            router_project_key: "all".into(),
            ui_revision: 1,
            config_revision: 1,
            pending_commands: Vec::new(),
        }
    }

    pub fn dock_model(&self) -> DockRenderModel {
        self.dock_model_with_hover(None)
    }

    pub fn dock_model_with_hover(&self, hovered_zone: Option<DockHitZone>) -> DockRenderModel {
        let max_rings = self.settings.glass_dock_max_rings.clamp(1, 12) as usize;
        let collapsed_cap = max_rings.min(4);
        let codex_tiers = self.settings.visible_tiers("codex");
        let agy_tiers = self.settings.visible_tiers("antigravity");

        let mut eligible = Vec::new();
        for card in &self.quota.cards {
            if !self.settings.is_provider_card_enabled(&card.provider) {
                continue;
            }
            let dock_id = card.dock_item_id();
            if self.settings.is_dock_item_hidden(
                &card.provider,
                &card.key,
                &dock_id,
                card.selector.as_deref(),
            ) {
                continue;
            }
            if let Some(badge) = &card.badge {
                let tier = normalize_tier_name(badge);
                if card.provider == "codex" && !codex_tiers.iter().any(|t| t == tier) {
                    continue;
                }
                if card.provider == "antigravity" && !agy_tiers.iter().any(|t| t == tier) {
                    continue;
                }
            }
            let mode = self
                .settings
                .dock_ring_provider_window_modes
                .get(&card.provider)
                .map(|s| s.as_str())
                .unwrap_or(&self.settings.dock_ring_window_mode);
            let rem = card.primary_remaining_for(mode, &self.settings.antigravity_primary_group);
            if rem.is_some() || card.active {
                let has_usage_or_alert = rem.is_some_and(|r| r < 99.5) || card.error.is_some();
                eligible.push((
                    DockRingItem {
                        provider: card.provider.clone(),
                        accent: card.accent.clone(),
                        remaining_percent: rem,
                    },
                    has_usage_or_alert,
                ));
            }
        }

        let total_eligible = eligible.len();
        let (visible_rings, hidden_ring_count, show_collapse_overflow) =
            if !self.settings.use_taskbar_rings {
                (Vec::new(), 0, false)
            } else if self.settings.glass_dock_expanded {
                let mut vis: Vec<DockRingItem> = eligible.into_iter().map(|(item, _)| item).collect();
                let hidden = vis.len().saturating_sub(max_rings);
                vis.truncate(max_rings);
                let show_collapse = hidden == 0 && total_eligible > 1;
                (vis, hidden, show_collapse)
            } else {
                // Collapsed smart row: keep accounts with active usage/warning up to min(4, max_rings);
                // collapse healthy 100%-idle or extra accounts into the +N chip!
                let mut primary = Vec::new();
                let mut overflow = Vec::new();
                for (item, important) in eligible {
                    if important && primary.len() < collapsed_cap {
                        primary.push(item);
                    } else {
                        overflow.push(item);
                    }
                }
                if primary.is_empty() && !overflow.is_empty() {
                    primary.push(overflow.remove(0));
                }
                (primary, overflow.len(), false)
            };

        DockRenderModel {
            collapsed: self.settings.mini_provider_area_collapsed,
            show_collapse_overflow,
            palette: self.settings.background_palette.clone(),
            hovered_zone,
            visible_rings,
            hidden_ring_count,
            router_enabled: self.settings.is_module_enabled(MODULE_ROUTER, false),
            router_state: if self.router.available {
                self.router.state.clone()
            } else {
                "unavailable".into()
            },
            router_queued: self.router.queued_count,
            show_system: self.settings.is_module_enabled(MODULE_SYSTEM_METRICS, true),
            cpu_pct: self.system.cpu_percent,
            mem_pct: self.system.memory_percent,
            net_pct: self.system.net_util_percent,
            tok_per_sec: self.live_rate.total_tok_s,
        }
    }

    pub fn webview_payload(&self, view: &str, pinned: bool) -> String {
        // Compute Model x Effort speed summary from completed recent turns.
        let mut model_groups: BTreeMap<(String, String), (usize, f64, f64, f64, usize)> = BTreeMap::new();
        for t in &self.turns {
            if !t.completed || t.output_tokens <= 0 {
                continue;
            }
            let Some(m) = t.model.as_deref().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let eff = t.effort.clone().unwrap_or_default();
            let entry = model_groups
                .entry((m.to_string(), eff))
                .or_insert((0, 0.0, 0.0, 0.0, 0));
            if let Some(llm) = t.last_response_tok_s.filter(|v| v.is_finite() && *v > 0.0) {
                entry.0 += 1;
                entry.1 += llm;
                if llm > entry.2 {
                    entry.2 = llm;
                }
            }
            if let Some(avg) = t.turn_avg_tok_s.filter(|v| v.is_finite() && *v > 0.0) {
                entry.3 += avg;
                entry.4 += 1;
            }
        }
        let mut model_speeds: Vec<Value> = model_groups
            .into_iter()
            .filter(|(_, (cnt, _, _, _, tcnt))| *cnt > 0 || *tcnt > 0)
            .map(|((model, effort), (cnt, sum_llm, max_llm, sum_turn, tcnt))| {
                json!({
                    "model": model,
                    "effort": effort,
                    "samples": cnt.max(tcnt),
                    "avgLlmTokS": if cnt > 0 { Some(sum_llm / cnt as f64) } else { None },
                    "maxLlmTokS": if cnt > 0 { Some(max_llm) } else { None },
                    "avgTurnTokS": if tcnt > 0 { Some(sum_turn / tcnt as f64) } else { None },
                })
            })
            .collect();
        model_speeds.sort_by(|a, b| {
            b["samples"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["samples"].as_u64().unwrap_or(0))
        });
        model_speeds.truncate(12);

        // Per-card dock IDs & hidden status so Quota/Settings UI can toggle any account ring.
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
                (c.key.clone(), json!({ "dockId": did, "hidden": hidden }))
            })
            .collect();

        // Codex imported/Cockpit roster for Settings -> Modules & Accounts.
        let codex_roster = manage_codex_accounts(&self.paths, "list", &[], &[], false, 0, false)
            .ok()
            .map(|r| json!(r.accounts))
            .unwrap_or_else(|| json!([]));

        let val = json!({
            "version": PRODUCT_VERSION,
            "dataDirectory": self.paths.data_dir,
            "view": view,
            "pinned": pinned,
            "settings": self.settings,
            "codexVisibleTiers": self.settings.visible_tiers("codex"),
            "agyVisibleTiers": self.settings.visible_tiers("antigravity"),
            "modules": self.settings.list_modules(),
            "cardMeta": card_meta,
            "codexAccounts": codex_roster,
            "modelSpeeds": model_speeds,
            "liveRate": self.live_rate,
            "tokens": self.tokens,
            "turns": self.turns,
            "quota": self.quota,
            "system": self.system,
            "router": self.router,
            "routerProjectKey": self.router_project_key,
        });
        serde_json::to_string(&val).unwrap_or_else(|_| "{}".into())
    }

    pub fn window_inspection(&self) -> WindowInspection {
        let exe = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().to_string());
        let visible_codex = self
            .quota
            .cards
            .iter()
            .filter(|c| c.provider == "codex")
            .count();
        WindowInspection {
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
            output_rate_window_seconds: self.live_rate.window_seconds,
            generating_session_count: self.live_rate.generating_count,
            tools_session_count: self.live_rate.tools_count,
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

pub fn push_ui_command(state: &Arc<RwLock<SharedAppState>>, main_hwnd_raw: isize, cmd: UiCommand) {
    if let Ok(mut s) = state.write() {
        s.pending_commands.push(cmd);
    }
    notify_main(main_hwnd_raw, WM_UI_COMMAND);
}

pub fn notify_main(main_hwnd_raw: isize, msg: u32) {
    if main_hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(main_hwnd_raw as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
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

    // 2) Fast loop: live tok/s scanner + Win32 CPU/RAM/Network (1s when panel open, 2s idle)
    let fast_state = state.clone();
    rt.spawn(async move {
        let paths = fast_state.read().unwrap().paths.clone();
        let mut scanner = UnifiedConversationScanner::new();
        let mut sys = SystemMetricsSampler::new(&paths);
        loop {
            let snap = scanner.refresh(&paths, Utc::now());
            let metrics = sys.sample();
            let panel_open = {
                let mut s = fast_state.write().unwrap();
                s.live_rate = snap.live_rate;
                s.turns = snap.turns;
                s.scanned_bytes = snap.scanned_bytes;
                s.system = metrics;
                s.window.panel_visible
            };
            notify_main(main_hwnd_raw, WM_STATE_UPDATED);
            tokio::time::sleep(Duration::from_millis(if panel_open { 1000 } else { 2000 })).await;
        }
    });

    // 3) Router monitor loop (every 2s when enabled)
    let router_state = state.clone();
    rt.spawn(async move {
        let client = RouterClient::default();
        loop {
            let enabled = router_state
                .read()
                .unwrap()
                .settings
                .is_module_enabled(MODULE_ROUTER, false);
            if enabled {
                let ov = client.poll_overview().await;
                if let Ok(mut s) = router_state.write() {
                    s.router = ov;
                }
                notify_main(main_hwnd_raw, WM_STATE_UPDATED);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    // 4) Token ledger incremental refresh loop (every 30s, delayed 5s after startup to avoid double-parse)
    let ledger_state = state.clone();
    rt.spawn(async move {
        let paths = ledger_state.read().unwrap().paths.clone();
        let mut ledger = UnifiedTokenLedger::new(paths);
        if let Ok(mut s) = ledger_state.write() {
            s.tokens = ledger.summary().clone();
        }
        notify_main(main_hwnd_raw, WM_STATE_UPDATED);
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            let summary = ledger.refresh(Utc::now());
            if let Ok(mut s) = ledger_state.write() {
                s.tokens = summary;
            }
            notify_main(main_hwnd_raw, WM_STATE_UPDATED);
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    // 5) Quota providers refresh loop (startup + every refreshMinutes)
    let quota_state = state.clone();
    rt.spawn(async move {
        let paths = quota_state.read().unwrap().paths.clone();
        let engine = QuotaEngine::new(paths);
        loop {
            let settings = quota_state.read().unwrap().settings.clone();
            let snap = engine.refresh_all(&settings).await;
            let mins = {
                let mut s = quota_state.write().unwrap();
                s.quota = snap;
                s.settings.refresh_minutes.clamp(1, 60) as u64
            };
            notify_main(main_hwnd_raw, WM_STATE_UPDATED);
            tokio::time::sleep(Duration::from_secs(mins * 60)).await;
        }
    });

    rt
}

async fn handle_ipc_request(
    state: Arc<RwLock<SharedAppState>>,
    main_hwnd: isize,
    rt: tokio::runtime::Handle,
    req: ApiRequestEnvelope,
) -> ApiResponseEnvelope {
    let rid = req.request_id.clone();
    let params = req.params.unwrap_or_else(|| json!({}));

    match req.method.as_str() {
        "host.describe" => {
            let s = state.read().unwrap();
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
            let insp = state.read().unwrap().window_inspection();
            ApiResponseEnvelope::ok(rid, json!(insp))
        }
        "plugin.list" => {
            let mods = state.read().unwrap().settings.list_modules();
            ApiResponseEnvelope::ok(rid, json!(mods))
        }
        "plugin.setEnabled" => {
            let Some(id) = params.get("pluginId").and_then(|v| v.as_str()) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "pluginId required.", false);
            };
            let Some(enabled) = params.get("enabled").and_then(|v| v.as_bool()) else {
                return ApiResponseEnvelope::err(rid, "invalid_request", "enabled required.", false);
            };
            let res = {
                let mut s = state.write().unwrap();
                if !s.settings.set_module_enabled(id, enabled) {
                    return ApiResponseEnvelope::err(rid, "plugin_not_found", "Module not found.", false);
                }
                let _ = s.settings.save(&s.paths);
                s.config_revision += 1;
                s.settings.list_modules().into_iter().find(|m| m.id == id)
            };
            notify_main(main_hwnd, WM_STATE_UPDATED);
            ApiResponseEnvelope::ok(rid, json!(res))
        }
        "ui.mini.get" => {
            let s = state.read().unwrap();
            ApiResponseEnvelope::ok(
                rid,
                json!({
                    "collapsed": s.settings.mini_provider_area_collapsed,
                    "taskbarDocked": s.settings.taskbar_docked,
                    "bounds": s.window.bounds,
                    "anchor": "left",
                    "uiRevision": s.ui_revision,
                    "areas": [],
                    "dockBlocks": s.settings.dock_block_order.iter().map(|b| json!({"blockId": b, "bounds": s.window.bounds})).collect::<Vec<_>>(),
                }),
            )
        }
        "ui.mini.setCollapsed" => {
            let toggle = params.get("toggle").and_then(|v| v.as_bool()).unwrap_or(false);
            let collapsed = {
                let mut s = state.write().unwrap();
                let next = if toggle {
                    !s.settings.mini_provider_area_collapsed
                } else {
                    params.get("collapsed").and_then(|v| v.as_bool()).unwrap_or(false)
                };
                s.settings.mini_provider_area_collapsed = next;
                let _ = s.settings.save(&s.paths);
                s.ui_revision += 1;
                next
            };
            push_ui_command(&state, main_hwnd, UiCommand::SyncPlacement);
            ApiResponseEnvelope::ok(rid, json!({ "collapsed": collapsed }))
        }
        "ui.dock.accountDisplay" => {
            let provider = params.get("provider").and_then(|v| v.as_str()).unwrap_or("codex");
            let mut s = state.write().unwrap();
            if let Some(arr) = params.get("visibleTiers").and_then(|v| v.as_array()) {
                let tiers: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect();
                s.settings.set_visible_tiers(provider, tiers);
                let _ = s.settings.save(&s.paths);
            }
            if let Some(open) = params.get("openOverflow").and_then(|v| v.as_bool()) {
                s.settings.glass_dock_expanded = open;
                let _ = s.settings.save(&s.paths);
                s.pending_commands.push(UiCommand::SyncPlacement);
                notify_main(main_hwnd, WM_UI_COMMAND);
            }
            let model = s.dock_model();
            let resp = json!({
                "provider": provider,
                "visibleTiers": s.settings.visible_tiers(provider),
                "overflowMode": if s.settings.glass_dock_expanded { "inline-expanded" } else { "collapsed" },
                "hiddenWhenCollapsed": model.hidden_ring_count,
            });
            drop(s);
            notify_main(main_hwnd, WM_STATE_UPDATED);
            ApiResponseEnvelope::ok(rid, resp)
        }
        "ui.router.setVisible" => {
            let visible = params.get("visible").and_then(|v| v.as_bool()).unwrap_or(true);
            if let Some(pk) = params.get("projectKey").and_then(|v| v.as_str()) {
                if let Ok(mut s) = state.write() {
                    s.router_project_key = if pk.trim().is_empty() { "all".into() } else { pk.to_string() };
                }
            }
            if visible {
                push_ui_command(&state, main_hwnd, UiCommand::OpenPanel { view: "router".into(), pin: true });
            } else {
                push_ui_command(&state, main_hwnd, UiCommand::HidePanel);
            }
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "app.openSettings" => {
            push_ui_command(&state, main_hwnd, UiCommand::OpenPanel { view: "settings".into(), pin: true });
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "ui.codex.import.open" => {
            push_ui_command(&state, main_hwnd, UiCommand::OpenPanel { view: "settings".into(), pin: true });
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "app.requestRefresh" => {
            let reload = params.get("reloadSettings").and_then(|v| v.as_bool()).unwrap_or(false);
            let (paths, settings) = {
                let mut s = state.write().unwrap();
                if reload {
                    if let Ok(loaded) = AppSettings::load_checked(&s.paths) {
                        s.settings = loaded;
                    }
                }
                (s.paths.clone(), s.settings.clone())
            };
            let st2 = state.clone();
            rt.spawn(async move {
                let engine = QuotaEngine::new(paths);
                let snap = engine.refresh_all(&settings).await;
                if let Ok(mut s) = st2.write() {
                    s.quota = snap;
                }
                notify_main(main_hwnd, WM_STATE_UPDATED);
            });
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        "codex.accounts.manage" => {
            let paths = state.read().unwrap().paths.clone();
            let action = params.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            let files: Vec<String> = params.get("files").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let ids: Vec<String> = params.get("ids").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let all = params.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            match manage_codex_accounts(&paths, action, &files, &ids, all, offset, true) {
                Ok(res) => ApiResponseEnvelope::ok(rid, json!(res)),
                Err(e) => ApiResponseEnvelope::err(rid, e.code, e.message, false),
            }
        }
        "cockpit.accounts.manage" => {
            let paths = state.read().unwrap().paths.clone();
            let action = params.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            if action == "sync" {
                match sync_cockpit_accounts(&paths).await {
                    Ok(v) => ApiResponseEnvelope::ok(rid, v),
                    Err(e) => ApiResponseEnvelope::err(rid, e.code, e.message, false),
                }
            } else {
                let platform = params.get("platform").and_then(|v| v.as_str());
                let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                ApiResponseEnvelope::ok(rid, list_cockpit_accounts(&paths, platform, offset))
            }
        }
        "app.requestExit" => {
            push_ui_command(&state, main_hwnd, UiCommand::Quit);
            ApiResponseEnvelope::ok(rid, json!({}))
        }
        _ => ApiResponseEnvelope::err(rid, "unknown_method", "API method is not supported.", false),
    }
}

/// Apply a message arriving from the embedded WebView2 UI.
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
        "refreshQuota" => {
            let (paths, settings) = {
                let s = state.read().unwrap();
                (s.paths.clone(), s.settings.clone())
            };
            let st2 = state.clone();
            rt.spawn(async move {
                let engine = QuotaEngine::new(paths);
                let snap = engine.refresh_all(&settings).await;
                if let Ok(mut s) = st2.write() {
                    s.quota = snap;
                }
                notify_main(main_hwnd, WM_STATE_UPDATED);
            });
        }
        "syncCockpit" => {
            let paths = state.read().unwrap().paths.clone();
            let st2 = state.clone();
            rt.spawn(async move {
                let _ = sync_cockpit_accounts(&paths).await;
                let _ = manage_codex_accounts(&paths, "sync", &[], &[], true, 0, true);
                let settings = st2.read().unwrap().settings.clone();
                let engine = QuotaEngine::new(paths);
                let snap = engine.refresh_all(&settings).await;
                if let Ok(mut s) = st2.write() {
                    s.quota = snap;
                }
                notify_main(main_hwnd, WM_STATE_UPDATED);
            });
        }
        "removeCodexAccount" => {
            if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                let paths = state.read().unwrap().paths.clone();
                let _ = manage_codex_accounts(&paths, "remove", &[], &[id.to_string()], false, 0, true);
                let settings = state.read().unwrap().settings.clone();
                let st2 = state.clone();
                rt.spawn(async move {
                    let engine = QuotaEngine::new(paths);
                    let snap = engine.refresh_all(&settings).await;
                    if let Ok(mut s) = st2.write() {
                        s.quota = snap;
                    }
                    notify_main(main_hwnd, WM_STATE_UPDATED);
                });
            }
        }
        "toggleHideCard" => {
            if let (Some(dock_id), Some(hidden)) = (
                v.get("dockId").and_then(|x| x.as_str()),
                v.get("hidden").and_then(|x| x.as_bool()),
            ) {
                let mut s = state.write().unwrap();
                s.settings.set_dock_item_hidden(dock_id, hidden);
                let _ = s.settings.save(&s.paths);
                notify_main(main_hwnd, WM_STATE_UPDATED);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "clearHiddenItems" => {
            let mut s = state.write().unwrap();
            s.settings.hidden_dock_items.clear();
            let _ = s.settings.save(&s.paths);
            notify_main(main_hwnd, WM_STATE_UPDATED);
            return Some(UiCommand::SyncPlacement);
        }
        "setTiers" => {
            if let (Some(prov), Some(arr)) = (
                v.get("provider").and_then(|x| x.as_str()),
                v.get("tiers").and_then(|x| x.as_array()),
            ) {
                let tiers: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                let mut s = state.write().unwrap();
                s.settings.set_visible_tiers(prov, tiers);
                let _ = s.settings.save(&s.paths);
                notify_main(main_hwnd, WM_STATE_UPDATED);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setModule" => {
            if let (Some(id), Some(en)) = (
                v.get("id").and_then(|x| x.as_str()),
                v.get("enabled").and_then(|x| x.as_bool()),
            ) {
                let mut s = state.write().unwrap();
                s.settings.set_module_enabled(id, en);
                let _ = s.settings.save(&s.paths);
                notify_main(main_hwnd, WM_STATE_UPDATED);
                return Some(UiCommand::SyncPlacement);
            }
        }
        "setPref" | "setSetting" => {
            let key = v.get("key").and_then(|x| x.as_str()).unwrap_or("");
            let val = v.get("value")?;
            let mut s = state.write().unwrap();
            let mut placement_changed = false;
            match key {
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
                "usageBoardLightTheme" => {
                    if let Some(b) = val.as_bool() {
                        s.settings.usage_board_light_theme = b;
                    }
                }
                "routerHistoryScope" => {
                    if let Some(x) = val.as_str() {
                        s.settings.router_history_scope = x.to_string();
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
                        if !s.paths.isolated_data_root {
                            if let Ok(exe) = std::env::current_exe() {
                                apply_startup_registration(b, &exe);
                            }
                        }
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
            let _ = s.settings.save(&s.paths);
            notify_main(main_hwnd, WM_STATE_UPDATED);
            if placement_changed {
                return Some(UiCommand::SyncPlacement);
            }
        }
        _ => {}
    }
    None
}
