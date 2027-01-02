use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{
    AppPaths, FileLock, atomic_write_unlocked, read_bytes_bounded, read_to_string_bounded,
};

const MAX_SETTINGS_BYTES: usize = 4 * 1024 * 1024;

pub const CURRENT_SCHEMA_VERSION: i32 = 2;

pub const MODULE_SYSTEM_METRICS: &str = "zgstokenbar.metrics.system";
pub const MODULE_CLAUDE: &str = "zgstokenbar.provider.claude";
pub const MODULE_CODEX: &str = "zgstokenbar.provider.codex";
pub const MODULE_CODEX_LOCAL: &str = "zgstokenbar.usage.codex-local";
pub const MODULE_ANTIGRAVITY: &str = "zgstokenbar.provider.antigravity-local";
pub const MODULE_GROK: &str = "zgstokenbar.provider.grok-local";
pub const MODULE_COPILOT: &str = "zgstokenbar.provider.copilot";
pub const MODULE_CURSOR: &str = "zgstokenbar.provider.cursor";
pub const MODULE_ROUTER: &str = "zgstokenbar.monitor.router";
pub const MODULE_RESET_FORECAST: &str = "zgstokenbar.monitor.reset-forecast";
pub const MODULE_DEEPSEEK: &str = "zgstokenbar.provider.ai-gateway";
pub const MODULE_OPENCODE: &str = "zgstokenbar.provider.opencode";
pub const MODULE_XAI: &str = "zgstokenbar.provider.xai";
pub const MODULE_OPENROUTER: &str = "zgstokenbar.provider.openrouter";

pub const PROVIDER_CODEX: &str = "codex";
pub const PROVIDER_AGY: &str = "agy";
pub const PROVIDER_GROK: &str = "grok";
pub const PROVIDER_CLAUDE: &str = "claude";

pub const ALL_MODULES: &[(&str, &str, bool, bool)] = &[
    (MODULE_SYSTEM_METRICS, "System Metrics", true, false),
    (MODULE_CLAUDE, "Claude", true, false),
    (MODULE_CODEX, "Codex", true, false),
    (MODULE_CODEX_LOCAL, "Codex Local Usage", true, false),
    (MODULE_ANTIGRAVITY, "Antigravity (AGY)", true, false),
    (MODULE_GROK, "Grok", true, false),
    (MODULE_COPILOT, "GitHub Copilot", false, false),
    (MODULE_CURSOR, "Cursor", false, false),
    (MODULE_OPENCODE, "OpenCode", false, false),
    (MODULE_XAI, "xAI", false, false),
    (MODULE_OPENROUTER, "OpenRouter", false, false),
    (MODULE_ROUTER, "Router", false, false),
    (MODULE_RESET_FORECAST, "Reset Forecast", false, false),
    (MODULE_DEEPSEEK, "DeepSeek Harness", false, false),
];

pub const DEFAULT_DOCK_BLOCK_ORDER: &[&str] = &["accounts", "router", "system", "rate"];
pub const CODEX_TIERS: &[&str] = &["free", "plus", "pro", "other"];
pub const AGY_TIERS: &[&str] = &["free", "pro", "ultra", "other"];
pub const SUBSCRIPTION_CYCLE_NONE: &str = "none";
pub const SUBSCRIPTION_CYCLE_MONTHLY: &str = "monthly";
pub const SUBSCRIPTION_CYCLE_YEARLY: &str = "yearly";
pub const SUBSCRIPTION_SOURCE_MANUAL: &str = "manual";
pub const SUBSCRIPTION_SOURCE_MAIL_SYNC: &str = "mail-sync";

fn default_renew_cycle() -> String {
    SUBSCRIPTION_CYCLE_NONE.to_string()
}

/// Optional user-configured or mail-synced subscription expiry/renewal override for accounts
/// whose upstream API does not report a subscription date (e.g., Antigravity / Google One).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualSubscription {
    /// Local calendar date (`YYYY-MM-DD`) or RFC3339 timestamp.
    pub active_until: String,
    /// `"none"` (fixed end date), `"monthly"`, or `"yearly"`.
    #[serde(default = "default_renew_cycle")]
    pub renew_cycle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// `"manual"` (default when omitted) or `"mail-sync"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Timestamp of the billing email that produced this entry (RFC3339), if mail-synced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleStatus {
    pub id: String,
    pub display_name: String,
    pub enabled: bool,
    pub default_enabled: bool,
    pub required: bool,
}

#[derive(Debug, Clone)]
pub enum SettingsError {
    FutureSchema(i32),
    Io(String),
    Invalid(String),
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FutureSchema(v) => write!(f, "Unsupported future settings schema version {v}."),
            Self::Io(m) => write!(f, "Settings I/O error: {m}"),
            Self::Invalid(m) => write!(f, "Invalid settings: {m}"),
        }
    }
}

fn de_null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn default_schema_version() -> i32 {
    CURRENT_SCHEMA_VERSION
}
fn default_enabled_providers() -> Vec<String> {
    vec!["claude".to_string(), "codex".to_string()]
}
fn default_true() -> bool {
    true
}
fn default_refresh_minutes() -> i32 {
    5
}
fn default_max_rings() -> i32 {
    6
}
fn default_breakdown_period() -> String {
    "week".to_string()
}
fn default_activity_grain() -> String {
    "daily".to_string()
}
fn default_router_scope() -> String {
    "today".to_string()
}
fn default_locale() -> String {
    "zh-CN".to_string()
}
fn default_palette() -> String {
    "graphite".to_string()
}
fn default_ring_mode() -> String {
    "smart".to_string()
}
fn default_agy_group() -> String {
    "gemini".to_string()
}
fn default_reset_forecast_mode() -> String {
    "auto".to_string()
}
fn default_reset_forecast_poll_minutes() -> i32 {
    5
}
fn default_mail_sync_poll_minutes() -> i32 {
    60
}

/// Full backwards-compatible representation of `%APPDATA%\ZGSTokenBar\settings.json`.
/// Unknown or legacy fields are preserved verbatim via `#[serde(flatten)]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_schema_version")]
    pub schema_version: i32,
    #[serde(default, deserialize_with = "de_null_default")]
    pub plugin_enabled: BTreeMap<String, bool>,
    #[serde(default = "default_enabled_providers", deserialize_with = "de_null_default")]
    pub enabled_providers: Vec<String>,
    #[serde(default = "default_refresh_minutes")]
    pub refresh_minutes: i32,
    #[serde(default = "default_true", rename = "autoRefreshClaudeOAuth")]
    pub auto_refresh_claude_oauth: bool,
    #[serde(default)]
    pub open_at_login: bool,
    #[serde(default = "default_true")]
    pub enable_alerts: bool,
    #[serde(default = "default_true")]
    pub use_taskbar_rings: bool,
    #[serde(default = "default_max_rings")]
    pub glass_dock_max_rings: i32,
    #[serde(default = "default_true")]
    pub taskbar_docked: bool,
    #[serde(default = "default_true")]
    pub enable_animations: bool,
    #[serde(default = "default_true")]
    pub embed_in_taskbar: bool,
    #[serde(default)]
    pub enable_ai_gateway_balance: bool,
    #[serde(default)]
    pub mini_provider_area_collapsed: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub dock_block_order: Vec<String>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub usage_provider_order: Vec<String>,
    #[serde(default = "default_breakdown_period", deserialize_with = "de_null_default")]
    pub usage_breakdown_period: String,
    #[serde(default = "default_activity_grain", deserialize_with = "de_null_default")]
    pub usage_activity_grain: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub usage_selected_provider: String,
    #[serde(default)]
    pub usage_board_light_theme: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub usage_board_collapsed_ledgers: Vec<String>,
    #[serde(default = "default_router_scope", deserialize_with = "de_null_default")]
    pub router_history_scope: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub hidden_dock_items: Vec<String>,
    #[serde(default)]
    pub codex_dock_visible_tiers: Option<Vec<String>>,
    #[serde(default)]
    pub antigravity_dock_visible_tiers: Option<Vec<String>>,
    #[serde(default)]
    pub glass_dock_expanded: bool,
    #[serde(default = "default_palette", deserialize_with = "de_null_default")]
    pub background_palette: String,
    #[serde(default = "default_agy_group", deserialize_with = "de_null_default")]
    pub antigravity_primary_group: String,
    #[serde(default = "default_ring_mode", deserialize_with = "de_null_default")]
    pub dock_ring_window_mode: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub dock_ring_provider_window_modes: BTreeMap<String, String>,
    #[serde(default = "default_locale", deserialize_with = "de_null_default")]
    pub locale: String,
    #[serde(default)]
    pub window_x: Option<i32>,
    #[serde(default)]
    pub window_y: Option<i32>,
    #[serde(default = "default_reset_forecast_mode", deserialize_with = "de_null_default")]
    pub reset_forecast_mode: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub reset_forecast_feed_url: String,
    #[serde(default = "default_reset_forecast_poll_minutes")]
    pub reset_forecast_poll_minutes: i32,
    #[serde(default = "default_true")]
    pub reset_forecast_alerts: bool,
    #[serde(default)]
    pub mail_sync_enabled: bool,
    #[serde(default = "default_mail_sync_poll_minutes")]
    pub mail_sync_poll_minutes: i32,
    #[serde(default, deserialize_with = "de_null_default")]
    pub account_subscriptions: BTreeMap<String, ManualSubscription>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
    #[serde(skip)]
    base: Option<Value>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            plugin_enabled: BTreeMap::new(),
            enabled_providers: default_enabled_providers(),
            refresh_minutes: 5,
            auto_refresh_claude_oauth: true,
            open_at_login: false,
            enable_alerts: true,
            use_taskbar_rings: true,
            glass_dock_max_rings: 6,
            taskbar_docked: true,
            enable_animations: true,
            embed_in_taskbar: true,
            enable_ai_gateway_balance: false,
            mini_provider_area_collapsed: false,
            dock_block_order: DEFAULT_DOCK_BLOCK_ORDER.iter().map(|s| (*s).to_string()).collect(),
            usage_provider_order: Vec::new(),
            usage_breakdown_period: "week".to_string(),
            usage_activity_grain: "daily".to_string(),
            usage_selected_provider: String::new(),
            usage_board_light_theme: false,
            usage_board_collapsed_ledgers: Vec::new(),
            router_history_scope: "today".to_string(),
            hidden_dock_items: Vec::new(),
            codex_dock_visible_tiers: None,
            antigravity_dock_visible_tiers: None,
            glass_dock_expanded: false,
            background_palette: "graphite".to_string(),
            antigravity_primary_group: "gemini".to_string(),
            dock_ring_window_mode: "smart".to_string(),
            dock_ring_provider_window_modes: BTreeMap::new(),
            locale: "zh-CN".to_string(),
            window_x: None,
            window_y: None,
            reset_forecast_mode: default_reset_forecast_mode(),
            reset_forecast_feed_url: String::new(),
            reset_forecast_poll_minutes: default_reset_forecast_poll_minutes(),
            reset_forecast_alerts: true,
            mail_sync_enabled: false,
            mail_sync_poll_minutes: default_mail_sync_poll_minutes(),
            account_subscriptions: BTreeMap::new(),
            extra: BTreeMap::new(),
            base: None,
        }
    }
}

impl AppSettings {
    pub fn load_checked(paths: &AppPaths) -> Result<Self, SettingsError> {
        let p = paths.settings_path();
        if !p.try_exists().map_err(|e| SettingsError::Io(e.to_string()))? {
            let mut s = Self::default();
            s.base = Some(serde_json::to_value(&s).map_err(|e| SettingsError::Invalid(e.to_string()))?);
            return Ok(s);
        }
        let raw = read_to_string_bounded(&p, MAX_SETTINGS_BYTES).map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidData => SettingsError::Invalid(e.to_string()),
            _ => SettingsError::Io(e.to_string()),
        })?;
        let raw_val: Value =
            serde_json::from_str(&raw).map_err(|e| SettingsError::Invalid(e.to_string()))?;
        if let Some(ver) = raw_val.get("schemaVersion").and_then(|v| v.as_i64()) {
            // Accept transitional schemaVersion 3 (downgraded cleanly to 2 on save with .v3.bak).
            if ver > 3 {
                return Err(SettingsError::FutureSchema(ver as i32));
            }
        }
        let mut s: Self =
            serde_json::from_value(raw_val).map_err(|e| SettingsError::Invalid(e.to_string()))?;
        s.normalize();
        s.base = Some(serde_json::to_value(&s).map_err(|e| SettingsError::Invalid(e.to_string()))?);
        Ok(s)
    }

    /// Load settings with corruption backup & transient-IO write protection:
    /// - Valid file -> `(settings, false)`
    /// - Corrupt JSON -> copies broken file to `settings.json.corrupt.bak` and returns `(default, true)`
    /// - Transient I/O lock or future schema -> returns `(default, true)` so caller NEVER overwrites!
    pub fn load_or_default(paths: &AppPaths) -> (Self, bool) {
        match Self::load_checked(paths) {
            Ok(s) => (s, false),
            Err(SettingsError::Invalid(_)) => {
                let p = paths.settings_path();
                if p.exists() {
                    let bak = p.with_extension("json.corrupt.bak");
                    if !bak.exists() {
                        let _ = fs::copy(&p, &bak);
                    }
                }
                (Self::default(), true)
            }
            Err(_) => (Self::default(), true),
        }
    }

    pub fn committed(&self) -> Self {
        let Some(base) = self.base.as_ref() else { return Self::default() };
        let mut s: Self = serde_json::from_value(base.clone()).unwrap_or_default();
        s.base = Some(base.clone());
        s
    }

    pub fn save(&self, paths: &AppPaths) -> Result<(), SettingsError> {
        self.save_merged(paths).map(drop)
    }

    pub fn save_merged(&self, paths: &AppPaths) -> Result<Self, SettingsError> {
        let p = paths.settings_path();
        let io = |e: std::io::Error| SettingsError::Io(e.to_string());
        let invalid = |e: serde_json::Error| SettingsError::Invalid(e.to_string());
        let _lock = FileLock::acquire(&p, std::time::Duration::from_secs(3)).map_err(io)?;
        let current = Self::load_checked(paths)?;
        if current.schema_version == 3 {
            let bak = p.with_extension("json.v3.bak");
            if !bak.try_exists().map_err(io)? {
                atomic_write_unlocked(&bak, &read_bytes_bounded(&p, MAX_SETTINGS_BYTES).map_err(io)?)
                    .map_err(io)?;
            }
        }
        // Merge only fields modified since this client read the settings. A stale
        // snapshot must not replace unrelated CLI updates, including legacy keys.
        fn merge_added(next: &Value, disk: &mut Value) {
            if let (Some(b), Some(d)) = (next.as_object(), disk.as_object_mut()) {
                for (k, v) in b {
                    if let Some(existing) = d.get_mut(k) {
                        merge_added(v, existing);
                    } else {
                        d.insert(k.clone(), v.clone());
                    }
                }
            } else {
                *disk = next.clone();
            }
        }
        fn apply(base: &Value, next: &Value, disk: &mut Value) {
            if base == next {
                return;
            }
            if let (Some(a), Some(b), Some(d)) = (base.as_object(), next.as_object(), disk.as_object_mut()) {
                for key in a.keys().filter(|k| !b.contains_key(*k)) {
                    d.remove(key);
                }
                for (k, v) in b {
                    if let Some(old) = a.get(k) {
                        if old != v {
                            apply(old, v, d.entry(k).or_insert(Value::Null));
                        }
                    } else if let Some(existing) = d.get_mut(k)
                        && existing.is_object()
                        && v.is_object()
                    {
                        merge_added(v, existing);
                    } else {
                        d.insert(k.clone(), v.clone());
                    }
                }
            } else {
                *disk = next.clone();
            }
        }
        let next = serde_json::to_value(self).map_err(invalid)?;
        let mut merged = serde_json::to_value(&current).map_err(invalid)?;
        if let Some(base) = &self.base {
            apply(base, &next, &mut merged);
        } else {
            merged = next;
        }
        let mut saved: Self = serde_json::from_value(merged).map_err(invalid)?;
        saved.schema_version = CURRENT_SCHEMA_VERSION;
        saved.normalize();
        let bytes = serde_json::to_vec_pretty(&saved).map_err(invalid)?;
        atomic_write_unlocked(&p, &bytes).map_err(io)?;
        saved.base = Some(serde_json::to_value(&saved).map_err(invalid)?);
        Ok(saved)
    }

    pub fn mini_area(&self, id: &str) -> (bool, Option<i32>) {
        let Some(v) = self.extra.get("miniAreaLayouts").and_then(|obj| obj.get(id)) else { return (false, None) };
        (v["collapsed"].as_bool().unwrap_or(false), v["width"].as_i64().map(|n| n.clamp(24, 480) as i32))
    }

    pub fn set_mini_area(&mut self, params: &Value) -> Result<Value, &'static str> {
        let id = params["areaId"].as_str().and_then(normalize_dock_block_id).ok_or("Unknown Mini area")?;
        let (old, mut width) = self.mini_area(id);
        let mut folded = old;
        if let Some(n) = params["width"].as_i64() {
            let min = match id {
                "accounts" => 56,
                "router" => 24,
                _ => 44,
            };
            if !(min..=480).contains(&n) {
                return Err("Width outside supported range");
            }
            width = Some(n as i32);
        } else if params["toggle"] == true {
            folded = !old;
        } else {
            folded = params["collapsed"].as_bool().ok_or("Expected collapsed or width")?;
        }
        let layouts = self.extra.entry("miniAreaLayouts".into()).or_insert_with(|| serde_json::json!({}));
        let areas = layouts.as_object_mut().ok_or("Invalid saved Mini layouts")?;
        let item = areas.entry(id).or_insert_with(|| serde_json::json!({}));
        if !item.is_object() {
            return Err("Invalid saved area");
        }
        item["collapsed"] = Value::from(folded);
        item["width"] = Value::from(width);
        Ok(serde_json::json!({"areaId":id,"collapsed":folded,"width":width}))
    }

    pub fn usage_sources(&self) -> [bool; 4] {
        [
            self.is_module_enabled(MODULE_CODEX_LOCAL, true) && self.is_module_enabled(MODULE_CODEX, true),
            self.is_module_enabled(MODULE_ANTIGRAVITY, true),
            self.is_module_enabled(MODULE_CLAUDE, true),
            self.is_module_enabled(MODULE_GROK, true),
        ]
    }

    pub fn normalize(&mut self) {
        self.extra.remove("autoRefreshClaudeOauth");
        self.refresh_minutes = self.refresh_minutes.clamp(1, 60);
        self.glass_dock_max_rings = self.glass_dock_max_rings.clamp(1, 12);
        self.usage_breakdown_period = normalize_period(&self.usage_breakdown_period)
            .unwrap_or("week")
            .to_string();
        self.usage_activity_grain = normalize_grain(&self.usage_activity_grain)
            .unwrap_or("daily")
            .to_string();
        self.usage_selected_provider = normalize_selected_provider(&self.usage_selected_provider);
        self.usage_provider_order = normalize_provider_list(&self.usage_provider_order);
        self.usage_board_collapsed_ledgers =
            normalize_provider_list(&self.usage_board_collapsed_ledgers);
        self.router_history_scope = normalize_router_scope(&self.router_history_scope)
            .unwrap_or("today")
            .to_string();
        self.dock_block_order = normalize_dock_block_order(&self.dock_block_order);
        let mut norm_modes = BTreeMap::new();
        for (k, v) in &self.dock_ring_provider_window_modes {
            let ck = canonical_ring_provider(k).to_string();
            let cv = normalize_ring_window_mode(v);
            if !cv.is_empty() {
                norm_modes.insert(ck, cv.to_string());
            }
        }
        self.dock_ring_provider_window_modes = norm_modes;
        self.dock_ring_window_mode = {
            let m = normalize_ring_window_mode(&self.dock_ring_window_mode);
            if m.is_empty() { "smart" } else { m }.to_string()
        };
        self.reset_forecast_mode = normalize_reset_forecast_mode(&self.reset_forecast_mode)
            .unwrap_or("auto")
            .to_string();
        self.reset_forecast_poll_minutes = self.reset_forecast_poll_minutes.clamp(1, 60);
        self.mail_sync_poll_minutes = self.mail_sync_poll_minutes.clamp(15, 1440);
        if let Ok(valid) = validate_reset_forecast_url(&self.reset_forecast_feed_url) {
            self.reset_forecast_feed_url = valid;
        } else {
            self.reset_forecast_feed_url.clear();
        }
        let mut norm_subs = BTreeMap::new();
        for (raw_k, entry) in &self.account_subscriptions {
            let Some(k) = normalize_subscription_key(raw_k) else {
                continue;
            };
            let Ok(until) = normalize_subscription_date_input(&entry.active_until) else {
                continue;
            };
            let cycle = normalize_renew_cycle(&entry.renew_cycle)
                .unwrap_or(SUBSCRIPTION_CYCLE_NONE)
                .to_string();
            let source = entry
                .source
                .as_deref()
                .map(str::trim)
                .filter(|s| matches!(*s, SUBSCRIPTION_SOURCE_MANUAL | SUBSCRIPTION_SOURCE_MAIL_SYNC))
                .map(String::from);
            norm_subs.insert(
                k,
                ManualSubscription {
                    active_until: until,
                    renew_cycle: cycle,
                    updated_at: entry.updated_at.clone().filter(|s| !s.trim().is_empty()),
                    source,
                    email_date: entry.email_date.clone().filter(|s| !s.trim().is_empty()),
                },
            );
        }
        self.account_subscriptions = norm_subs;
    }

    pub fn find_manual_subscription(
        &self,
        provider: &str,
        card_key: &str,
        selector: Option<&str>,
        identity_hash: Option<&str>,
    ) -> Option<(&str, &ManualSubscription)> {
        if self.account_subscriptions.is_empty() {
            return None;
        }
        if let Some(id_key) = identity_subscription_key(provider, identity_hash)
            && let Some((k, v)) = self.account_subscriptions.get_key_value(&id_key)
        {
            return Some((k.as_str(), v));
        }
        if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty())
            && let Some((k, v)) = self.account_subscriptions.get_key_value(sel)
        {
            return Some((k.as_str(), v));
        }
        let ck = card_key.trim();
        if !ck.is_empty()
            && let Some((k, v)) = self.account_subscriptions.get_key_value(ck)
        {
            return Some((k.as_str(), v));
        }
        None
    }

    pub fn set_manual_subscription(
        &mut self,
        canonical_key: &str,
        aliases: &[&str],
        active_until: &str,
        renew_cycle: &str,
        updated_at: Option<String>,
    ) -> Result<(String, ManualSubscription), &'static str> {
        let key = normalize_subscription_key(canonical_key)
            .ok_or("Invalid account subscription key (opaque ID required).")?;
        let until = normalize_subscription_date_input(active_until)?;
        let cycle = normalize_renew_cycle(renew_cycle)
            .ok_or("Expected renew cycle: none, monthly, or yearly.")?
            .to_string();
        for alias in aliases {
            let a = alias.trim();
            if !a.is_empty() && a != key {
                self.account_subscriptions.remove(a);
            }
        }
        let entry = ManualSubscription {
            active_until: until,
            renew_cycle: cycle,
            updated_at,
            source: Some(SUBSCRIPTION_SOURCE_MANUAL.to_string()),
            email_date: None,
        };
        self.account_subscriptions.insert(key.clone(), entry.clone());
        Ok((key, entry))
    }

    pub fn set_mail_synced_subscription(
        &mut self,
        canonical_key: &str,
        aliases: &[&str],
        active_until: &str,
        renew_cycle: &str,
        email_date: &str,
        updated_at: Option<String>,
    ) -> Result<(String, ManualSubscription), &'static str> {
        let key = normalize_subscription_key(canonical_key)
            .ok_or("Invalid account subscription key (opaque ID required).")?;
        let until = normalize_subscription_date_input(active_until)?;
        let cycle = normalize_renew_cycle(renew_cycle)
            .ok_or("Expected renew cycle: none, monthly, or yearly.")?
            .to_string();
        for alias in aliases {
            let a = alias.trim();
            if !a.is_empty() && a != key {
                self.account_subscriptions.remove(a);
            }
        }
        let entry = ManualSubscription {
            active_until: until,
            renew_cycle: cycle,
            updated_at,
            source: Some(SUBSCRIPTION_SOURCE_MAIL_SYNC.to_string()),
            email_date: Some(email_date.to_string()),
        };
        self.account_subscriptions.insert(key.clone(), entry.clone());
        Ok((key, entry))
    }

    pub fn clear_manual_subscription(&mut self, key_or_alias: &str, aliases: &[&str]) -> bool {
        let mut removed = false;
        let primary = key_or_alias.trim();
        if !primary.is_empty() {
            removed |= self.account_subscriptions.remove(primary).is_some();
        }
        for alias in aliases {
            let a = alias.trim();
            if !a.is_empty() {
                removed |= self.account_subscriptions.remove(a).is_some();
            }
        }
        removed
    }

    pub fn is_reset_forecast_enabled(&self) -> bool {
        self.is_module_enabled(MODULE_RESET_FORECAST, false)
            && !self.reset_forecast_mode.eq_ignore_ascii_case("off")
    }

    pub fn move_dock_block(
        &mut self,
        block_id: &str,
        before_block_id: Option<&str>,
    ) -> Result<bool, &'static str> {
        let Some(target) = normalize_dock_block_id(block_id) else {
            return Err("invalid_dock_block");
        };
        let before = match before_block_id.filter(|s| !s.trim().is_empty()) {
            Some(raw) => match normalize_dock_block_id(raw) {
                Some(b) => Some(b),
                None => return Err("invalid_before_block"),
            },
            None => None,
        };
        if before == Some(target) {
            return Ok(false);
        }
        let mut order = normalize_dock_block_order(&self.dock_block_order);
        let prev = order.clone();
        order.retain(|x| x != target);
        if let Some(before_id) = before {
            if let Some(pos) = order.iter().position(|x| x == before_id) {
                order.insert(pos, target.to_string());
            } else {
                order.push(target.to_string());
            }
        } else {
            order.push(target.to_string());
        }
        let changed = order != prev;
        self.dock_block_order = order;
        Ok(changed)
    }

    pub fn ring_window_mode_for(&self, provider: &str) -> &str {
        let canon = canonical_ring_provider(provider);
        self.dock_ring_provider_window_modes
            .get(canon)
            .or_else(|| self.dock_ring_provider_window_modes.get(provider))
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.dock_ring_window_mode)
    }

    pub fn set_provider_ring_window_mode(&mut self, provider: &str, mode: Option<&str>) {
        let canon = canonical_ring_provider(provider).to_string();
        self.dock_ring_provider_window_modes.remove(provider);
        self.dock_ring_provider_window_modes.remove(&canon);
        if let Some(raw) = mode {
            let norm = normalize_ring_window_mode(raw);
            if !norm.is_empty() {
                self.dock_ring_provider_window_modes
                    .insert(canon, norm.to_string());
            }
        }
    }

    pub fn is_provider_card_enabled(&self, provider: &str) -> bool {
        match provider {
            "codex" => self.is_module_enabled(MODULE_CODEX, true),
            "claude" => self.is_module_enabled(MODULE_CLAUDE, true),
            "antigravity" => self.is_module_enabled(MODULE_ANTIGRAVITY, true),
            "grok" => self.is_module_enabled(MODULE_GROK, true),
            "copilot" => self.is_module_enabled(MODULE_COPILOT, false),
            "cursor" => self.is_module_enabled(MODULE_CURSOR, false),
            "opencode" => self.is_module_enabled(MODULE_OPENCODE, false),
            "xai" => self.is_module_enabled(MODULE_XAI, false),
            "openrouter" => self.is_module_enabled(MODULE_OPENROUTER, false),
            "deepseek" => self.is_module_enabled(MODULE_DEEPSEEK, false),
            _ => true,
        }
    }

    /// Check if a dock item is explicitly hidden in `hiddenDockItems` (supports both
    /// legacy .NET `zgstokenbar.provider.<p>` / `<p>:account:<sha16>` IDs and raw card keys).
    pub fn is_dock_item_hidden(&self, provider: &str, card_key: &str, dock_id: &str, selector: Option<&str>) -> bool {
        if self.hidden_dock_items.is_empty() {
            return false;
        }
        let mod_id = provider_module_id(provider);
        self.hidden_dock_items.iter().any(|h| {
            h.eq_ignore_ascii_case(mod_id)
                || h.eq_ignore_ascii_case(provider)
                || h.eq_ignore_ascii_case(card_key)
                || h.eq_ignore_ascii_case(dock_id)
                || selector.is_some_and(|sel| h.eq_ignore_ascii_case(sel))
                || h.strip_prefix("zgstokenbar.provider.")
                    .is_some_and(|rest| rest.eq_ignore_ascii_case(provider))
        })
    }

    pub fn set_dock_item_hidden(&mut self, item_id: &str, hidden: bool) {
        self.set_dock_item_hidden_with_aliases(item_id, &[], hidden);
    }

    pub fn set_dock_item_hidden_with_aliases(
        &mut self,
        item_id: &str,
        aliases: &[&str],
        hidden: bool,
    ) {
        self.hidden_dock_items.retain(|h| {
            !h.eq_ignore_ascii_case(item_id)
                && !aliases.iter().any(|a| !a.is_empty() && h.eq_ignore_ascii_case(a))
        });
        if hidden && !item_id.trim().is_empty() {
            self.hidden_dock_items.push(item_id.to_string());
        }
    }

    pub fn is_provider_enabled(&self, name: &str) -> bool {
        if self.enabled_providers.is_empty() {
            return true;
        }
        self.enabled_providers
            .iter()
            .any(|k| k.eq_ignore_ascii_case(name))
    }

    pub fn is_module_enabled(&self, id: &str, default_enabled: bool) -> bool {
        match id {
            MODULE_CLAUDE => {
                self.plugin_enabled_lookup(id, true) && self.is_provider_enabled("claude")
            }
            MODULE_CODEX => {
                self.plugin_enabled_lookup(id, true) && self.is_provider_enabled("codex")
            }
            MODULE_CODEX_LOCAL => {
                self.is_provider_enabled("codex")
                    && self.plugin_enabled_lookup(id, true)
            }
            _ => self.plugin_enabled_lookup(id, default_enabled),
        }
    }

    fn plugin_enabled_lookup(&self, id: &str, default_enabled: bool) -> bool {
        if let Some(v) = self.plugin_enabled.get(id) {
            return *v;
        }
        // Compatibility with legacy "zgs.*" prefix stored in older settings.json.
        if let Some(suffix) = id.strip_prefix("zgstokenbar.") {
            let legacy = format!("zgs.{suffix}");
            if let Some(v) = self.plugin_enabled.get(&legacy) {
                return *v;
            }
        }
        default_enabled
    }

    pub fn set_module_enabled(&mut self, id: &str, enabled: bool) -> bool {
        if !ALL_MODULES.iter().any(|(m, _, _, _)| *m == id) {
            return false;
        }
        let set_prov = |list: &mut Vec<String>, name: &str, on: bool| {
            list.retain(|x| !x.eq_ignore_ascii_case(name));
            if on {
                list.push(name.to_string());
            }
        };
        match id {
            MODULE_CLAUDE => set_prov(&mut self.enabled_providers, "claude", enabled),
            MODULE_CODEX => {
                set_prov(&mut self.enabled_providers, "codex", enabled);
                if !enabled {
                    self.plugin_enabled
                        .insert(MODULE_CODEX_LOCAL.to_string(), false);
                }
            }
            MODULE_DEEPSEEK => {
                self.enable_ai_gateway_balance = enabled;
            }
            _ => {}
        }
        self.plugin_enabled.insert(id.to_string(), enabled);
        true
    }

    pub fn list_modules(&self) -> Vec<ModuleStatus> {
        ALL_MODULES
            .iter()
            .map(|(id, name, def, req)| ModuleStatus {
                id: (*id).to_string(),
                display_name: (*name).to_string(),
                enabled: self.is_module_enabled(id, *def),
                default_enabled: *def,
                required: *req,
            })
            .collect()
    }

    pub fn visible_tiers(&self, provider: &str) -> Vec<String> {
        let (saved, all) = match provider {
            "antigravity" => (&self.antigravity_dock_visible_tiers, AGY_TIERS),
            _ => (&self.codex_dock_visible_tiers, CODEX_TIERS),
        };
        match saved {
            Some(list) => list.clone(),
            None => all.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    pub fn set_visible_tiers(&mut self, provider: &str, tiers: Vec<String>) {
        match provider {
            "antigravity" => self.antigravity_dock_visible_tiers = Some(tiers),
            _ => self.codex_dock_visible_tiers = Some(tiers),
        }
    }

    pub fn prefs_json(&self) -> Value {
        serde_json::json!({
            "usageBreakdownPeriod": self.usage_breakdown_period,
            "usageActivityGrain": self.usage_activity_grain,
            "usageSelectedProvider": self.usage_selected_provider,
            "usageProviderOrder": self.usage_provider_order,
            "usageBoardLightTheme": self.usage_board_light_theme,
            "usageBoardCollapsedLedgers": self.usage_board_collapsed_ledgers,
            "routerHistoryScope": self.router_history_scope,
            "refreshMinutes": self.refresh_minutes,
            "locale": self.locale,
            "backgroundPalette": self.background_palette,
            "dockRingWindowMode": self.dock_ring_window_mode,
            "dockRingProviderWindowModes": self.dock_ring_provider_window_modes,
            "antigravityPrimaryGroup": self.antigravity_primary_group,
            "openAtLogin": self.open_at_login,
            "enableAlerts": self.enable_alerts,
            "enableAnimations": self.enable_animations,
            "embedInTaskbar": self.embed_in_taskbar,
            "taskbarDocked": self.taskbar_docked,
            "useTaskbarRings": self.use_taskbar_rings,
            "autoRefreshClaudeOAuth": self.auto_refresh_claude_oauth,
            "glassDockMaxRings": self.glass_dock_max_rings,
            "hiddenDockItems": self.hidden_dock_items,
            "resetForecastEnabled": self.is_module_enabled(MODULE_RESET_FORECAST, false),
            "resetForecastMode": self.reset_forecast_mode,
            "resetForecastFeedUrl": self.reset_forecast_feed_url,
            "resetForecastPollMinutes": self.reset_forecast_poll_minutes,
            "resetForecastAlerts": self.reset_forecast_alerts,
        })
    }
}

pub fn provider_module_id(provider: &str) -> &'static str {
    match provider {
        "codex" => MODULE_CODEX,
        "claude" => MODULE_CLAUDE,
        "antigravity" => MODULE_ANTIGRAVITY,
        "grok" => MODULE_GROK,
        "copilot" => MODULE_COPILOT,
        "cursor" => MODULE_CURSOR,
        "opencode" => MODULE_OPENCODE,
        "xai" => MODULE_XAI,
        "openrouter" => MODULE_OPENROUTER,
        "deepseek" => MODULE_DEEPSEEK,
        _ => "zgstokenbar.provider.other",
    }
}

pub fn normalize_period(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "today" | "day" => Some("today"),
        "week" | "wk" | "7d" => Some("week"),
        "30d" | "thirtydays" | "month" => Some("30d"),
        "all" | "alltime" | "total" => Some("all"),
        _ => None,
    }
}

pub fn normalize_grain(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "daily" | "day" => Some("daily"),
        "weekly" | "week" => Some("weekly"),
        _ => None,
    }
}

pub fn normalize_router_scope(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "today" => Some("today"),
        "all" => Some("all"),
        _ => None,
    }
}

pub fn normalize_reset_forecast_mode(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "auto" => Some("auto"),
        "custom" => Some("custom"),
        "public" => Some("public"),
        "off" | "disabled" => Some("off"),
        _ => None,
    }
}

/// Validate an optional custom reset-forecast feed URL.
/// Empty string clears the URL. Allows `https://` or loopback `http://` (for local tests).
pub fn validate_reset_forecast_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 512 || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL must be <= 512 chars without whitespace or control characters.");
    }
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("URL must use https:// (or loopback http://127.0.0.1 / http://localhost).");
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("URL authority must be a valid host without embedded credentials.");
    }
    let host = if let Some(bracket) = authority.strip_prefix('[') {
        bracket.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("URL host is empty.");
    }
    if !is_https && !matches!(host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err("Non-loopback reset forecast feed URLs must use https://.");
    }
    Ok(trimmed.to_string())
}

pub fn normalize_provider_token(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "codex" | "openai" => Some(PROVIDER_CODEX),
        "agy" | "antigravity" | "gemini" => Some(PROVIDER_AGY),
        "grok" | "xai" => Some(PROVIDER_GROK),
        "claude" | "anthropic" => Some(PROVIDER_CLAUDE),
        _ => None,
    }
}

pub fn normalize_dock_block_id(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "accounts" | "rings" | "quota" => Some("accounts"),
        "router" | "zgstokenbar.monitor.router" => Some("router"),
        "system" | "metrics" | "zgstokenbar.metrics.system" => Some("system"),
        "rate" | "speed" | "tok" => Some("rate"),
        _ => None,
    }
}

pub fn normalize_dock_block_order(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if let Some(norm) = normalize_dock_block_id(item)
            && !out.iter().any(|x| x == norm)
        {
            out.push(norm.to_string());
        }
    }
    for &def in DEFAULT_DOCK_BLOCK_ORDER {
        if !out.iter().any(|x| x == def) {
            out.push(def.to_string());
        }
    }
    out
}

pub fn canonical_ring_provider(provider: &str) -> &str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" | "zgstokenbar.provider.antigravity-local" => "antigravity",
        "codex" | "zgstokenbar.provider.codex" => "codex",
        "claude" | "zgstokenbar.provider.claude" => "claude",
        "grok" | "zgstokenbar.provider.grok-local" => "grok",
        "copilot" | "zgstokenbar.provider.copilot" => "copilot",
        "cursor" | "zgstokenbar.provider.cursor" => "cursor",
        _ => provider,
    }
}

pub fn normalize_ring_window_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "smart" | "auto" => "smart",
        "5h" | "short" => "5h",
        "7d" | "1w" | "long" => "7d",
        _ => "",
    }
}

pub fn normalize_selected_provider(v: &str) -> String {
    let t = v.trim().to_ascii_lowercase();
    if t.is_empty() || t == "all" || t == "none" {
        return String::new();
    }
    normalize_provider_token(&t).unwrap_or("").to_string()
}

pub fn normalize_provider_list(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if let Some(norm) = normalize_provider_token(item)
            && !out.iter().any(|x| x == norm)
        {
            out.push(norm.to_string());
        }
    }
    out
}

pub fn parse_tiers(provider: &str, raw: &str) -> Result<Vec<String>, String> {
    let allowed = if provider == "antigravity" { AGY_TIERS } else { CODEX_TIERS };
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed == "all" {
        return Ok(allowed.iter().map(|s| (*s).to_string()).collect());
    }
    if trimmed == "none" || trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if !allowed.contains(&p) {
            return Err(format!("Unsupported tier '{p}' for {provider}."));
        }
        if !out.iter().any(|x| x == p) {
            out.push(p.to_string());
        }
    }
    Ok(out)
}

pub fn canonical_subscription_provider(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" | "antigravity-local" => "antigravity".into(),
        "github-copilot" | "copilot" => "copilot".into(),
        "grok-local" | "grok" => "grok".into(),
        other => other.to_string(),
    }
}

pub fn identity_subscription_key(provider: &str, identity_hash: Option<&str>) -> Option<String> {
    let prov = canonical_subscription_provider(provider);
    let h = identity_hash.map(str::trim).filter(|s| !s.is_empty())?;
    if prov.is_empty() || h.contains('@') || h.chars().any(char::is_whitespace) {
        return None;
    }
    Some(format!("{prov}:id:{h}"))
}

pub fn canonical_subscription_key(
    provider: &str,
    card_key: &str,
    selector: Option<&str>,
    identity_hash: Option<&str>,
) -> Option<String> {
    identity_subscription_key(provider, identity_hash)
        .or_else(|| selector.and_then(normalize_subscription_key))
        .or_else(|| normalize_subscription_key(card_key))
}

pub fn normalize_subscription_key(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 160
        || s.contains('@')
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(s.to_string())
}

pub fn normalize_renew_cycle(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "none" | "fixed" | "once" => Some(SUBSCRIPTION_CYCLE_NONE),
        "monthly" | "month" => Some(SUBSCRIPTION_CYCLE_MONTHLY),
        "yearly" | "annual" | "year" => Some(SUBSCRIPTION_CYCLE_YEARLY),
        _ => None,
    }
}

pub fn normalize_subscription_date_input(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Subscription date cannot be empty.");
    }
    let date_cand = s.replace('/', "-");
    if let Ok(d) = NaiveDate::parse_from_str(&date_cand, "%Y-%m-%d") {
        if !(2000..=2100).contains(&d.year()) {
            return Err("Subscription year must be between 2000 and 2100.");
        }
        return Ok(d.format("%Y-%m-%d").to_string());
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        let utc = dt.with_timezone(&Utc);
        if !(2000..=2100).contains(&utc.year()) {
            return Err("Subscription year must be between 2000 and 2100.");
        }
        return Ok(utc.to_rfc3339());
    }
    Err("Expected YYYY-MM-DD date or RFC3339 timestamp.")
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub(crate) fn add_months_clamped(anchor: NaiveDate, months: u32) -> Option<NaiveDate> {
    let total = (anchor.year() as i64) * 12 + (anchor.month0() as i64) + (months as i64);
    let y = total.div_euclid(12) as i32;
    let m = (total.rem_euclid(12) + 1) as u32;
    let d = anchor.day().min(days_in_month(y, m));
    NaiveDate::from_ymd_opt(y, m, d)
}

fn local_end_of_day(date: NaiveDate) -> Option<DateTime<Utc>> {
    let ndt = date.and_hms_opt(23, 59, 59)?;
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .or_else(|| Local.from_local_datetime(&ndt).latest())
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn plan_allows_subscription_rollover(plan: Option<&str>) -> bool {
    !plan.is_some_and(|b| {
        let l = b.trim().to_ascii_lowercase();
        l == "free" || l == "free-tier"
    })
}

/// Resolve a `ManualSubscription` to an effective UTC timestamp at `now`.
/// When `allow_rollover` is true and `renew_cycle` is `"monthly"` or `"yearly"`,
/// dates in the past advance by whole calendar cycles (preserving the anchor day
/// with month-end clamping, e.g. Jan 31 -> Feb 28 -> Mar 31) until `> now`.
pub fn resolve_manual_subscription_until(
    entry: &ManualSubscription,
    now: DateTime<Utc>,
    allow_rollover: bool,
) -> Option<DateTime<Utc>> {
    let step_months: u32 = if !allow_rollover {
        0
    } else {
        match entry.renew_cycle.as_str() {
            SUBSCRIPTION_CYCLE_MONTHLY => 1,
            SUBSCRIPTION_CYCLE_YEARLY => 12,
            _ => 0,
        }
    };
    if let Ok(anchor) = NaiveDate::parse_from_str(entry.active_until.trim(), "%Y-%m-%d") {
        let mut dt = local_end_of_day(anchor)?;
        if step_months == 0 || dt > now {
            return Some(dt);
        }
        let max_steps = if step_months == 1 { 1200 } else { 100 };
        for k in 1..=max_steps {
            let next_date = add_months_clamped(anchor, k * step_months)?;
            dt = local_end_of_day(next_date)?;
            if dt > now {
                return Some(dt);
            }
        }
        return Some(dt);
    }
    let parsed = DateTime::parse_from_rfc3339(entry.active_until.trim())
        .ok()?
        .with_timezone(&Utc);
    if step_months == 0 || parsed > now {
        return Some(parsed);
    }
    let local_anchor = parsed.with_timezone(&Local);
    let anchor_date = local_anchor.date_naive();
    let anchor_time = local_anchor.time();
    let max_steps = if step_months == 1 { 1200 } else { 100 };
    let mut dt = parsed;
    for k in 1..=max_steps {
        let next_date = add_months_clamped(anchor_date, k * step_months)?;
        let ndt = next_date.and_time(anchor_time);
        dt = Local
            .from_local_datetime(&ndt)
            .earliest()
            .or_else(|| Local.from_local_datetime(&ndt).latest())?
            .with_timezone(&Utc);
        if dt > now {
            return Some(dt);
        }
    }
    Some(dt)
}

/// Apply or remove Windows CurrentUser Run registry entry for open-at-login.
/// Uses `RegCreateKeyExW` so missing Run keys are created cleanly and reconciles exe paths on launch.
pub fn apply_startup_registration(enabled: bool, exe_path: &Path) {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegDeleteValueW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0"
        .encode_utf16()
        .collect();
    let name: Vec<u16> = "ZGSTokenBar\0".encode_utf16().collect();
    let mut hkey = HKEY::default();
    unsafe {
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .is_err()
        {
            return;
        }
        if enabled {
            let value = format!("\"{}\"", exe_path.display());
            let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let _ = RegSetValueExW(hkey, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes));
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
        }
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_migration_and_hidden_dock_items() {
        let raw = r#"{
            "schemaVersion": 1,
            "backgroundPalette": "midnight",
            "antigravityPrimaryGroup": "Gemini Models",
            "dockRingWindowMode": "7d",
            "glassDockMaxRings": 8,
            "glassDockExpanded": true,
            "miniProviderAreaCollapsed": false,
            "autoRefreshClaudeOAuth": true,
            "autoRefreshClaudeOauth": false,
            "hiddenDockItems": [
                "zgstokenbar.provider.copilot",
                "zgstokenbar.provider.grok-local:account:1751cf90c6faf7bf"
            ],
            "pluginEnabled": {
                "zgstokenbar.provider.copilot": false,
                "zgstokenbar.monitor.router": true
            }
        }"#;
        let mut s: AppSettings = serde_json::from_str(raw).unwrap();
        s.normalize();
        assert_eq!(s.background_palette, "midnight");
        assert_eq!(s.antigravity_primary_group, "Gemini Models");
        assert_eq!(s.dock_ring_window_mode, "7d");
        assert_eq!(s.glass_dock_max_rings, 8);
        assert!(s.glass_dock_expanded);
        assert!(!s.mini_provider_area_collapsed);
        assert!(s.auto_refresh_claude_oauth);
        assert!(!s.extra.contains_key("autoRefreshClaudeOauth"));
        assert!(!s.is_provider_card_enabled("copilot"));
        assert!(s.is_dock_item_hidden(
            "grok",
            "cockpit:grok:c370b187-aa24-4e6d-9a31-a32992e75d82",
            "zgstokenbar.provider.grok-local:account:1751cf90c6faf7bf",
            None
        ));
        assert!(s.is_dock_item_hidden("copilot", "cockpit:copilot:abc", "x", None));
        assert!(!s.is_dock_item_hidden("codex", "codex.1", "zgstokenbar.provider.codex:account:0000", None));
    }

    #[test]
    fn move_dock_block_and_provider_window_overrides() {
        let mut s = AppSettings::default();
        assert_eq!(s.dock_block_order, vec!["accounts", "router", "system", "rate"]);
        assert_eq!(s.move_dock_block("rate", Some("accounts")), Ok(true));
        assert_eq!(s.dock_block_order, vec!["rate", "accounts", "router", "system"]);
        assert_eq!(s.move_dock_block("rate", None), Ok(true));
        assert_eq!(s.dock_block_order, vec!["accounts", "router", "system", "rate"]);
        assert_eq!(s.move_dock_block("rate", Some("rate")), Ok(false));
        assert!(s.move_dock_block("bogus", None).is_err());

        s.set_provider_ring_window_mode("agy", Some("5h"));
        assert_eq!(s.ring_window_mode_for("antigravity"), "5h");
        assert_eq!(s.ring_window_mode_for("codex"), "smart");
        s.set_provider_ring_window_mode("antigravity", None);
        assert_eq!(s.ring_window_mode_for("antigravity"), "smart");

        s.hidden_dock_items = vec!["zgstokenbar.provider.copilot".into()];
        s.set_dock_item_hidden_with_aliases(
            "zgstokenbar.provider.copilot:account:1234",
            &["zgstokenbar.provider.copilot", "copilot"],
            false,
        );
        assert!(s.hidden_dock_items.is_empty());
    }

    #[test]
    fn manual_subscription_validation_rollover_and_lookup() {
        let mut s = AppSettings::default();
        // Raw emails are rejected to keep settings.json privacy-safe.
        assert!(
            s.set_manual_subscription("user@example.com", &[], "2027-01-15", "monthly", None)
                .is_err()
        );
        assert!(
            s.set_manual_subscription("antigravity:id:abc", &[], "not-a-date", "monthly", None)
                .is_err()
        );
        assert!(
            s.set_manual_subscription("antigravity:id:abc", &[], "2027-01-15", "weekly", None)
                .is_err()
        );

        // Set by legacy alias first, then migrate to canonical identity key with alias cleanup.
        s.set_manual_subscription("antigravity.54cd034398", &[], "2027/01/15", "none", None)
            .unwrap();
        let (key, entry) = s
            .set_manual_subscription(
                "antigravity:id:deadbeef12345678",
                &["antigravity.54cd034398"],
                "2026-12-31",
                "monthly",
                None,
            )
            .unwrap();
        assert_eq!(key, "antigravity:id:deadbeef12345678");
        assert_eq!(entry.active_until, "2026-12-31");
        assert_eq!(entry.renew_cycle, "monthly");
        assert_eq!(s.account_subscriptions.len(), 1);

        // Lookup matches both vault card and antigravity.local via shared identity_hash.
        assert!(
            s.find_manual_subscription(
                "antigravity",
                "antigravity.local",
                None,
                Some("deadbeef12345678")
            )
            .is_some()
        );

        // Month-end clamping preserves anchor day 31 across Feb 28 -> Mar 31.
        let feb_now = DateTime::parse_from_rfc3339("2027-02-05T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let feb_eff = resolve_manual_subscription_until(&entry, feb_now, true).unwrap();
        assert_eq!(feb_eff.with_timezone(&Local).format("%Y-%m-%d").to_string(), "2027-02-28");

        let mar_now = DateTime::parse_from_rfc3339("2027-03-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mar_eff = resolve_manual_subscription_until(&entry, mar_now, true).unwrap();
        assert_eq!(mar_eff.with_timezone(&Local).format("%Y-%m-%d").to_string(), "2027-03-31");

        // Free/downgraded accounts disable auto-rollover so past dates stay expired.
        let no_roll = resolve_manual_subscription_until(&entry, mar_now, false).unwrap();
        assert_eq!(no_roll.with_timezone(&Local).format("%Y-%m-%d").to_string(), "2026-12-31");

        // Yearly leap-day clamping (2024-02-29 -> 2025-02-28 -> 2028-02-29).
        let leap = ManualSubscription {
            active_until: "2024-02-29".into(),
            renew_cycle: "yearly".into(),
            updated_at: None,
            source: None,
            email_date: None,
        };
        let y2025 = DateTime::parse_from_rfc3339("2025-01-10T00:00:00Z").unwrap().with_timezone(&Utc);
        assert_eq!(
            resolve_manual_subscription_until(&leap, y2025, true)
                .unwrap()
                .with_timezone(&Local)
                .format("%Y-%m-%d")
                .to_string(),
            "2025-02-28"
        );
        let y2027 = DateTime::parse_from_rfc3339("2027-06-01T00:00:00Z").unwrap().with_timezone(&Utc);
        assert_eq!(
            resolve_manual_subscription_until(&leap, y2027, true)
                .unwrap()
                .with_timezone(&Local)
                .format("%Y-%m-%d")
                .to_string(),
            "2028-02-29"
        );

        assert!(s.clear_manual_subscription("antigravity:id:deadbeef12345678", &[]));
        assert!(s.account_subscriptions.is_empty());
    }

    #[test]
    fn load_or_default_always_write_protects_on_io_or_schema_errors() {
        let dir = std::env::temp_dir().join(format!("zgs-settings-wp-{}", uuid::Uuid::new_v4().simple()));
        let paths = AppPaths::for_data_dir(dir.clone());
        // Place a directory at settings.json path to trigger SettingsError::Io on read.
        fs::create_dir_all(paths.settings_path()).unwrap();
        let (_, write_protected) = AppSettings::load_or_default(&paths);
        assert!(write_protected, "I/O error must unconditionally set write_protected = true");
        let _ = fs::remove_dir_all(&dir);

        // Missing file is NOT an error and must not set write_protected.
        let dir2 = std::env::temp_dir().join(format!("zgs-settings-new-{}", uuid::Uuid::new_v4().simple()));
        let paths2 = AppPaths::for_data_dir(dir2.clone());
        let (_, wp2) = AppSettings::load_or_default(&paths2);
        assert!(!wp2);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn save_merged_recursively_merges_concurrently_added_extra_objects() {
        let dir = std::env::temp_dir().join(format!("zgs-settings-merge-{}", uuid::Uuid::new_v4().simple()));
        let paths = AppPaths::for_data_dir(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        fs::write(paths.settings_path(), r#"{"schemaVersion":2,"locale":"zh-CN"}"#).unwrap();

        let mut writer_a = AppSettings::load_checked(&paths).unwrap();
        let mut writer_b = AppSettings::load_checked(&paths).unwrap();

        // Both clients start without `miniAreaLayouts` in `base`, then add distinct nested subkeys.
        writer_a
            .set_mini_area(&serde_json::json!({"areaId": "accounts", "collapsed": true}))
            .unwrap();
        writer_a
            .set_mini_area(&serde_json::json!({"areaId": "accounts", "width": 110}))
            .unwrap();
        writer_a.save_merged(&paths).unwrap();

        writer_b
            .set_mini_area(&serde_json::json!({"areaId": "router", "collapsed": false}))
            .unwrap();
        writer_b
            .set_mini_area(&serde_json::json!({"areaId": "router", "width": 88}))
            .unwrap();
        let merged = writer_b.save_merged(&paths).unwrap();

        assert_eq!(merged.mini_area("accounts"), (true, Some(110)));
        assert_eq!(merged.mini_area("router"), (false, Some(88)));

        let reloaded = AppSettings::load_checked(&paths).unwrap();
        assert_eq!(reloaded.mini_area("accounts"), (true, Some(110)));
        assert_eq!(reloaded.mini_area("router"), (false, Some(88)));
        let _ = fs::remove_dir_all(&dir);
    }
}
