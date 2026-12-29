pub mod accounts;
pub mod quota_calibration;
pub mod quota_tokens;
pub mod strategy;

pub use quota_tokens::QuotaTokenEstimate;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::activity::{jwt_claim_string, jwt_openai_account_id};
use crate::paths::{
    AppPaths, FileLock, appdata_local, appdata_roaming, atomic_write_locked, atomic_write_unlocked,
    codex_account_selector, hash_usage_identity, mask_email, normalize_cmp, sha256_hex,
    stable_card_key, user_home,
};
use crate::providers::quota_tokens::CodexQuotaTokenTracker;
use crate::providers::strategy::{
    CodexResetCards, PaceInfo, QuotaRateHistory, QuotaSnapshotStabilizer,
    compute_pace_info_observed, lookup_previous_reset, update_codex_reset_history,
    window_duration_ticks,
};
use crate::scanner::parse_ts;
use crate::settings::{
    AppSettings, MODULE_ANTIGRAVITY, MODULE_CLAUDE, MODULE_CODEX, MODULE_COPILOT, MODULE_CURSOR,
    MODULE_DEEPSEEK, MODULE_GROK, MODULE_OPENCODE, MODULE_OPENROUTER, MODULE_XAI,
    provider_module_id,
};

fn oauth_refresh_disabled() -> bool {
    std::env::var("ZTB_DISABLE_REFRESH")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn agy_local_miss_at() -> &'static Mutex<Option<DateTime<Utc>>> {
    static MISS: OnceLock<Mutex<Option<DateTime<Utc>>>> = OnceLock::new();
    MISS.get_or_init(|| Mutex::new(None))
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(trimmed.to_string());
        }
        return None;
    }
    if trimmed.contains(char::is_whitespace) || trimmed.contains(';') {
        return None;
    }
    Some(format!("http://{trimmed}"))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedProxyConfig {
    all: Option<String>,
    http: Option<String>,
    https: Option<String>,
}

fn parse_windows_proxy_server(raw: &str) -> ParsedProxyConfig {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedProxyConfig::default();
    }
    if !trimmed.contains('=') {
        return ParsedProxyConfig {
            all: normalize_proxy_url(trimmed),
            ..Default::default()
        };
    }
    let mut cfg = ParsedProxyConfig::default();
    for part in trimmed.split(';') {
        let Some((scheme, addr)) = part.trim().split_once('=') else {
            continue;
        };
        let Some(url) = normalize_proxy_url(addr) else {
            continue;
        };
        match scheme.trim().to_ascii_lowercase().as_str() {
            "http" => cfg.http = Some(url),
            "https" => cfg.https = Some(url),
            _ => {}
        }
    }
    cfg
}

fn merge_no_proxy_csv(extra: &[Option<String>]) -> String {
    let mut entries: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    for raw in extra.iter().flatten() {
        for part in raw.split(|c| c == ',' || c == ';') {
            let t = part.trim();
            if t.is_empty() || t.eq_ignore_ascii_case("<local>") {
                continue;
            }
            if !entries.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                entries.push(t.to_string());
            }
        }
    }
    entries.join(",")
}

fn read_windows_system_proxy() -> (ParsedProxyConfig, Option<String>) {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::PCWSTR;

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\0"
        .encode_utf16()
        .collect();
    let enable_name: Vec<u16> = "ProxyEnable\0".encode_utf16().collect();
    let mut enabled: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(enable_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut enabled as *mut u32).cast()),
            Some(&mut len),
        )
        .is_ok()
    };
    if !ok || enabled == 0 {
        return (ParsedProxyConfig::default(), None);
    }

    let read_sz = |name: &str| -> Option<String> {
        let wide_name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut bytes: u32 = 0;
        let query_ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(wide_name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut bytes),
            )
            .is_ok()
        };
        if !query_ok || bytes < 2 || bytes > 16_384 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let read_ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(wide_name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .is_ok()
        };
        if !read_ok {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
        (!s.is_empty()).then_some(s)
    };

    let server = read_sz("ProxyServer")
        .map(|s| parse_windows_proxy_server(&s))
        .unwrap_or_default();
    let override_list = read_sz("ProxyOverride");
    (server, override_list)
}

fn resolve_env_proxy() -> (ParsedProxyConfig, Option<String>) {
    let get = |k1: &str, k2: &str| {
        std::env::var(k1)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var(k2).ok().filter(|s| !s.trim().is_empty()))
    };
    let all = get("ALL_PROXY", "all_proxy").and_then(|v| normalize_proxy_url(&v));
    let http = get("HTTP_PROXY", "http_proxy").and_then(|v| normalize_proxy_url(&v));
    let https = get("HTTPS_PROXY", "https_proxy").and_then(|v| normalize_proxy_url(&v));
    let no_proxy = get("NO_PROXY", "no_proxy");
    (ParsedProxyConfig { all, http, https }, no_proxy)
}

const MAX_PROVIDER_JSON_BYTES: usize = 512 * 1024;
pub(crate) const MAX_SMALL_JSON_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_STORE_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn read_file_bytes_bounded(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path)?;
    if let Ok(meta) = file.metadata()
        && meta.len() > max_bytes
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(buf)
}

pub(crate) fn read_file_to_string_bounded(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let bytes = read_file_bytes_bounded(path, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub(crate) fn build_http_client_with_timeout(timeout: Duration) -> Client {
    let mut builder = Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("ZGSTokenBar/3.0")
        .no_proxy();

    let disabled = std::env::var("ZTB_DISABLE_PROXY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !disabled {
        let (env_cfg, env_no) = resolve_env_proxy();
        let (cfg, win_no) = if env_cfg.all.is_some() || env_cfg.http.is_some() || env_cfg.https.is_some() {
            (env_cfg, None)
        } else {
            read_windows_system_proxy()
        };
        let no_proxy_csv = merge_no_proxy_csv(&[env_no, win_no]);
        let attach_no_proxy = |p: reqwest::Proxy| {
            p.no_proxy(reqwest::NoProxy::from_string(&no_proxy_csv))
        };
        if let Some(url) = cfg.http {
            if let Ok(p) = reqwest::Proxy::http(&url) {
                builder = builder.proxy(attach_no_proxy(p));
            }
        }
        if let Some(url) = cfg.https {
            if let Ok(p) = reqwest::Proxy::https(&url) {
                builder = builder.proxy(attach_no_proxy(p));
            }
        }
        if let Some(url) = cfg.all {
            if let Ok(p) = reqwest::Proxy::all(&url) {
                builder = builder.proxy(attach_no_proxy(p));
            }
        }
    }

    builder.build().unwrap_or_else(|_| Client::new())
}

fn build_http_client() -> Client {
    build_http_client_with_timeout(Duration::from_secs(12))
}

pub(crate) async fn read_bytes_bounded(mut resp: reqwest::Response, max_bytes: usize) -> Option<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}

async fn read_json_bounded(resp: reqwest::Response, max_bytes: usize) -> Option<Value> {
    let bytes = read_bytes_bounded(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).ok()
}

fn oauth_refresh_lock(key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn sanitize_network_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "network timeout".into()
    } else if err.is_connect() {
        "connection error".into()
    } else if err.is_decode() {
        "decode error".into()
    } else {
        "request error".into()
    }
}

fn claude_backoff_map() -> &'static Mutex<HashMap<String, DateTime<Utc>>> {
    static MAP: OnceLock<Mutex<HashMap<String, DateTime<Utc>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_auth_error_text(err: &str) -> bool {
    let l = err.to_ascii_lowercase();
    l.contains("401")
        || l.contains("403")
        || l.contains("unauthorized")
        || l.contains("forbidden")
        || l.contains("revoked")
        || l.contains("invalid_grant")
        || l.contains("expired")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousResetInfo {
    pub remaining_percent: f64,
    pub captured_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub label: String,
    pub used_percent: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub duration_seconds: i64,
    #[serde(default)]
    pub unlimited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_reset: Option<PreviousResetInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace: Option<PaceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_estimate: Option<QuotaTokenEstimate>,
}

impl QuotaWindow {
    fn new(
        label: impl Into<String>,
        used_percent: Option<f64>,
        resets_at: Option<DateTime<Utc>>,
        duration_seconds: i64,
    ) -> Self {
        Self {
            label: label.into(),
            used_percent,
            resets_at,
            duration_seconds,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        }
    }

    pub fn remaining_percent(&self) -> Option<f64> {
        if self.unlimited {
            return Some(100.0);
        }
        self.used_percent.map(|u| (100.0 - u).clamp(0.0, 100.0))
    }
}

/// Optional provider-reported benefits. A billing window, quota reset and
/// subscription expiry have different meanings and are never substituted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QuotaBenefits {
    pub billing_start: Option<DateTime<Utc>>,
    pub billing_end: Option<DateTime<Utc>>,
    pub credits_unlimited: bool,
    pub has_credits: Option<bool>,
}

impl QuotaBenefits {
    fn is_empty(&self) -> bool { self == &Self::default() }

    fn from_usage(payload: &Value) -> Self {
        let root = payload.get("rate_limit_status").unwrap_or(payload);
        let credits = root.get("credits").filter(|v|v.is_object()).or_else(||payload.get("credits"));
        let mut details = Self {
            credits_unlimited: credits.and_then(|v|v["unlimited"].as_bool()).unwrap_or(false),
            has_credits: credits.and_then(|v|v["has_credits"].as_bool().or_else(||v["hasCredits"].as_bool())),
            ..Default::default()
        };
        let period = root.get("currentPeriod")
            .or_else(|| root.pointer("/config/currentPeriod"))
            .or_else(|| root.get("billingCycle"))
            .or_else(|| root.get("subscription").filter(|s|s["kind"]=="billing"));
        let time = |fields:&[&str]| {
            fields.iter().find_map(|field|parse_ts(period.and_then(|p|p.get(*field))))
        };
        details.billing_start = time(&["start","periodStart","billingPeriodStart"])
            .or_else(||parse_ts(root.get("billingCycleStart"))).or_else(||parse_ts(root.get("billingPeriodStart")));
        details.billing_end = time(&["end","periodEnd","billingPeriodEnd"])
            .or_else(||parse_ts(root.get("billingCycleEnd"))).or_else(||parse_ts(root.get("billingPeriodEnd")));
        if details.billing_start.zip(details.billing_end).is_some_and(|(s,e)|s>=e) {
            details.billing_start=None;
        }
        details
    }
}

fn credit_amount(v: &Value) -> Option<f64> {
    v.as_f64().or_else(||v.as_str()?.trim().parse().ok()).filter(|n|n.is_finite() && *n >= 0.)
}

fn subscription_until(payload:&Value) -> Option<DateTime<Utc>> {
    let primary=payload.get("rate_limit_status").unwrap_or(payload);
    [primary, payload].into_iter().find_map(|p| {
        parse_ts(p.get("subscription_active_until"))
            .or_else(||parse_ts(p.get("subscriptionActiveUntil")))
            .or_else(||p.get("subscription").filter(|s|s["kind"]=="active-until")
                .and_then(|s|parse_ts(s.get("end"))))
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCard {
    pub key: String,
    /// "codex" | "claude" | "antigravity" | "grok" | "copilot" | "cursor" | "deepseek"
    pub provider: String,
    pub label: String,
    pub badge: Option<String>,
    pub accent: String,
    pub active: bool,
    pub account_hint: Option<String>,
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_hash: Option<String>,
    pub source: String,
    pub windows: Vec<QuotaWindow>,
    pub balance_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_balance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_active_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "QuotaBenefits::is_empty")]
    pub benefits: QuotaBenefits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_cards: Option<CodexResetCards>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_today_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_today_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_today_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_lifetime_tokens: Option<i64>,
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

impl QuotaCard {
    fn new_base(
        key: impl Into<String>,
        provider: impl Into<String>,
        label: impl Into<String>,
        accent: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            provider: provider.into(),
            label: label.into(),
            badge: None,
            accent: accent.into(),
            active: false,
            account_hint: None,
            selector: None,
            identity_hash: None,
            source: source.into(),
            windows: Vec::new(),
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

    /// Returns per-account today tokens for the current LOCAL calendar date
    /// when sourced from local JSONL attribution (`local-jsonl`).
    pub fn account_today_tokens_for(&self, now: DateTime<Utc>) -> Option<i64> {
        let tokens = self.account_today_tokens.filter(|&v| v >= 0)?;
        if self.account_today_source.as_deref()
            != Some(quota_calibration::ACCOUNT_TODAY_SOURCE_LOCAL_JSONL)
        {
            return None;
        }
        let today_local = now.with_timezone(&Local).format("%Y-%m-%d").to_string();
        match self.account_today_date.as_deref() {
            Some(d) if d == today_local => Some(tokens),
            _ => None,
        }
    }
    /// Canonical Dock item ID matching legacy .NET `hiddenDockItems` (`{module}:account:{sha16}`).
    pub fn dock_item_id(&self) -> String {
        let mod_id = provider_module_id(&self.provider);
        let cockpit_prefix = format!("cockpit:{}:", self.provider);
        let raw_id: std::borrow::Cow<'_, str> = if let Some(rest) = self.key.strip_prefix(&cockpit_prefix) {
            std::borrow::Cow::Owned(format!("cockpit:{rest}"))
        } else if self.key == "grok.local" {
            std::borrow::Cow::Borrowed("grok")
        } else if self.key == "antigravity.local" {
            std::borrow::Cow::Borrowed("antigravity")
        } else {
            std::borrow::Cow::Borrowed(self.selector.as_deref().unwrap_or(&self.key))
        };
        let h = sha256_hex(raw_id.as_bytes());
        format!("{mod_id}:account:{}", &h[..16])
    }

    pub fn primary_remaining(&self, window_mode: &str) -> Option<f64> {
        self.primary_remaining_for(window_mode, "")
    }

    pub fn primary_remaining_for(&self, window_mode: &str, agy_primary_group: &str) -> Option<f64> {
        self.select_primary_and_secondary(window_mode, agy_primary_group)
            .0
            .and_then(|w| w.remaining_percent())
    }

    /// Return windows filtered by `antigravityPrimaryGroup` for Antigravity cards
    /// (supports `"auto"`, `"argon"`, `"Gemini Models"`, `"Claude/GPT"`, `"All"`, and dynamic group names).
    pub fn windows_for_group(&self, agy_primary_group: &str) -> Vec<&QuotaWindow> {
        if self.provider != "antigravity" {
            return self.windows.iter().collect();
        }
        let g = agy_primary_group.trim().to_ascii_lowercase();
        if g.is_empty() || g == "all" {
            return self.windows.iter().collect();
        }
        if g == "auto" {
            let argon: Vec<&QuotaWindow> = self
                .windows
                .iter()
                .filter(|w| w.label.to_ascii_lowercase().contains("argon"))
                .collect();
            if !argon.is_empty() {
                return argon;
            }
            let gemini: Vec<&QuotaWindow> = self
                .windows
                .iter()
                .filter(|w| w.label.to_ascii_lowercase().contains("gemini"))
                .collect();
            if !gemini.is_empty() {
                return gemini;
            }
            return self.windows.iter().collect();
        }
        let tokens: Vec<&str> = if g.contains("argon") {
            vec!["argon", "gemini"]
        } else if g.contains("gemini") {
            vec!["gemini"]
        } else if g.contains("claude") || g.contains("gpt") {
            vec!["claude", "gpt"]
        } else {
            vec![g.as_str()]
        };
        for tok in tokens {
            let matched: Vec<&QuotaWindow> = self
                .windows
                .iter()
                .filter(|w| w.label.to_ascii_lowercase().contains(tok))
                .collect();
            if !matched.is_empty() {
                return matched;
            }
        }
        self.windows.iter().collect()
    }

    pub fn select_primary_and_secondary<'a>(
        &'a self,
        window_mode: &str,
        agy_primary_group: &str,
    ) -> (Option<&'a QuotaWindow>, Option<&'a QuotaWindow>) {
        if self.windows.is_empty() {
            return (None, None);
        }
        let pool = self.windows_for_group(agy_primary_group);
        let primary = match window_mode {
            "5h" | "short" => pool
                .iter()
                .copied()
                .find(|w| w.label.contains("5h") || w.duration_seconds == 18_000)
                .or_else(|| pool.first().copied()),
            "7d" | "1w" | "long" => pool
                .iter()
                .copied()
                .find(|w| {
                    w.label.contains("7d")
                        || w.label.contains("1w")
                        || w.duration_seconds == 604_800
                })
                .or_else(|| pool.last().copied()),
            _ => pool
                .iter()
                .copied()
                .filter(|w| w.remaining_percent().is_some())
                .min_by(|a, b| {
                    a.remaining_percent()
                        .unwrap_or(100.0)
                        .total_cmp(&b.remaining_percent().unwrap_or(100.0))
                })
                .or_else(|| pool.first().copied()),
        };
        // Secondary MUST ALSO come strictly from `pool` (e.g. Gemini 5h paired with Gemini 7d — NEVER Claude/GPT!)
        let secondary = primary.and_then(|p| {
            pool.iter()
                .copied()
                .filter(|w| w.label != p.label && w.remaining_percent().is_some())
                .min_by(|a, b| {
                    a.remaining_percent()
                        .unwrap_or(100.0)
                        .total_cmp(&b.remaining_percent().unwrap_or(100.0))
                })
        });
        (primary, secondary)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSnapshot {
    pub cards: Vec<QuotaCard>,
    pub captured_at: DateTime<Utc>,
    pub deepseek_balance: Option<String>,
}

pub struct QuotaEngine {
    client: Client,
    paths: AppPaths,
}

impl QuotaEngine {
    pub fn new(paths: AppPaths) -> Self {
        let client = build_http_client();
        Self { client, paths }
    }

    pub fn load_cached(&self) -> QuotaSnapshot {
        let now = Utc::now();
        let creds = collect_codex_credentials(&self.paths);
        let (mut cards, reset_history) = load_cached_cards_with_creds(&self.paths, &creds, now);
        let vault_accounts: Vec<accounts::ImportedProviderAccount> =
            accounts::read_imported_provider_accounts(&self.paths)
                .map(|m| m.into_values().collect())
                .unwrap_or_default();
        reconcile_cached_cards_with_vault(&mut cards, &vault_accounts, now);
        let vault_providers: HashSet<String> =
            vault_accounts.iter().map(|a| a.provider.clone()).collect();
        merge_or_strip_cockpit_cards(&self.paths, &mut cards, &vault_providers, now);
        let rate_hist = QuotaRateHistory::load(&self.paths);
        let token_tracker = CodexQuotaTokenTracker::load(&self.paths);
        enrich_cards_with_map(
            &mut cards,
            &reset_history,
            Some(&rate_hist),
            Some(&token_tracker),
            now,
        );
        QuotaSnapshot {
            cards,
            captured_at: now,
            deepseek_balance: None,
        }
    }

    pub async fn refresh_all(&self, settings: &AppSettings) -> QuotaSnapshot {
        self.refresh_all_with_options(settings, None, true).await
    }

    pub async fn refresh_all_with_stabilizer(
        &self,
        settings: &AppSettings,
        stabilizer: Option<Arc<Mutex<QuotaSnapshotStabilizer>>>,
    ) -> QuotaSnapshot {
        self.refresh_all_with_options(settings, stabilizer, true).await
    }

    pub async fn refresh_all_with_options(
        &self,
        settings: &AppSettings,
        stabilizer: Option<Arc<Mutex<QuotaSnapshotStabilizer>>>,
        force: bool,
    ) -> QuotaSnapshot {
        let now = Utc::now();
        let mut cards = Vec::new();

        let paths_pre = self.paths.clone();
        let need_codex = settings.is_module_enabled(MODULE_CODEX, true);
        let (prev_cards, codex_creds, vault_accounts, active_agy_ids): (
            HashMap<String, QuotaCard>,
            Vec<CodexCred>,
            Vec<accounts::ImportedProviderAccount>,
            HashSet<String>,
        ) = tokio::task::spawn_blocking(move || {
            let creds = collect_codex_credentials(&paths_pre);
            let vault_accounts: Vec<accounts::ImportedProviderAccount> =
                accounts::read_imported_provider_accounts(&paths_pre)
                    .map(|m| m.into_values().collect())
                    .unwrap_or_default();
            let vault_provs: HashSet<String> =
                vault_accounts.iter().map(|a| a.provider.clone()).collect();
            let (mut cached_cards, _) = load_cached_cards_with_creds(&paths_pre, &creds, now);
            reconcile_cached_cards_with_vault(&mut cached_cards, &vault_accounts, now);
            merge_or_strip_cockpit_cards(&paths_pre, &mut cached_cards, &vault_provs, now);
            let prev = cached_cards
                .into_iter()
                .map(|c| (c.key.clone(), c))
                .collect();
            let active_agy = if paths_pre.isolated_data_root {
                HashSet::new()
            } else {
                crate::activity::detect_usage_activity(&paths_pre)
                    .active_antigravity_identities
                    .unwrap_or_default()
            };
            (
                prev,
                if need_codex { creds } else { Vec::new() },
                vault_accounts,
                active_agy,
            )
        })
        .await
        .unwrap_or_default();

        let agy_vault: Vec<accounts::ImportedProviderAccount> = vault_accounts
            .iter()
            .filter(|a| a.provider == "antigravity")
            .cloned()
            .collect();
        let grok_vault: Vec<accounts::ImportedProviderAccount> = vault_accounts
            .iter()
            .filter(|a| a.provider == "grok")
            .cloned()
            .collect();
        let copilot_vault: Vec<accounts::ImportedProviderAccount> = vault_accounts
            .iter()
            .filter(|a| a.provider == "copilot")
            .cloned()
            .collect();
        let cursor_vault: Vec<accounts::ImportedProviderAccount> = vault_accounts
            .iter()
            .filter(|a| a.provider == "cursor")
            .cloned()
            .collect();
        let vault_providers: HashSet<String> = vault_accounts
            .iter()
            .map(|a| a.provider.clone())
            .collect();

        let (
            codex_cards,
            claude_cards,
            agy_cards,
            grok_cards,
            copilot_cards,
            cursor_cards,
            opencode_card,
            xai_card,
            openrouter_card,
            deepseek_card,
        ) = tokio::join!(
            async {
                if need_codex {
                    self.fetch_codex_with_creds(codex_creds, now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_CLAUDE, true) {
                    self.fetch_claude(settings, now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_ANTIGRAVITY, true) {
                    self.fetch_antigravity_accounts(&agy_vault, &prev_cards, &active_agy_ids, force, now)
                        .await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_GROK, true) {
                    self.fetch_grok_accounts(&grok_vault, now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_COPILOT, false) {
                    self.fetch_copilot_accounts(&copilot_vault, now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_CURSOR, false) {
                    self.fetch_cursor_accounts(&cursor_vault, now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_OPENCODE, false) {
                    self.fetch_opencode(now).await
                } else {
                    None
                }
            },
            async {
                if settings.is_module_enabled(MODULE_XAI, false) {
                    self.fetch_xai_balance(now).await
                } else {
                    None
                }
            },
            async {
                if settings.is_module_enabled(MODULE_OPENROUTER, false) {
                    self.fetch_openrouter_credits(now).await
                } else {
                    None
                }
            },
            async {
                if settings.is_module_enabled(MODULE_DEEPSEEK, false)
                    || settings.enable_ai_gateway_balance
                {
                    self.fetch_deepseek_card(now).await
                } else {
                    None
                }
            }
        );

        cards.extend(codex_cards);
        cards.extend(claude_cards);
        cards.extend(agy_cards);
        cards.extend(grok_cards);
        cards.extend(copilot_cards);
        cards.extend(cursor_cards);
        for opt in [opencode_card, xai_card, openrouter_card] {
            if let Some(c) = opt {
                cards.push(c);
            }
        }
        let deepseek_bal = deepseek_card.as_ref().and_then(|c| c.balance_text.clone());
        if let Some(dc) = deepseek_card {
            cards.push(dc);
        }

        // Preserve last valid windows/captured_at ONLY when a transient (non-auth) fetch fails.
        // Never carry forward stale `account_lifetime_tokens` onto a fresh `QuotaCard` when `/profiles/me` failed!
        let today_local = now.with_timezone(&Local).format("%Y-%m-%d").to_string();
        let is_fresh_local_today = |prev: &QuotaCard| {
            prev.account_today_source.as_deref()
                == Some(quota_calibration::ACCOUNT_TODAY_SOURCE_LOCAL_JSONL)
                && prev.account_today_date.as_deref() == Some(today_local.as_str())
        };
        for card in &mut cards {
            if let Some(prev) = prev_cards.get(&card.key) {
                let same_acct = card.selector == prev.selector && card.identity_hash == prev.identity_hash;
                if same_acct && card.error.is_none() && card.account_today_tokens.is_none() && is_fresh_local_today(prev) {
                    card.account_today_tokens = prev.account_today_tokens;
                    card.account_today_date = prev.account_today_date.clone();
                    card.account_today_source = prev.account_today_source.clone();
                }
            }
            if let Some(err) = card.error.as_deref() {
                if card.windows.is_empty() && !is_auth_error_text(err) {
                    if let Some(prev) = prev_cards.get(&card.key) {
                        if !prev.windows.is_empty() {
                            card.windows = prev.windows.clone();
                            card.captured_at = prev.captured_at;
                            if card.selector == prev.selector && card.identity_hash == prev.identity_hash {
                                card.subscription_active_until = card.subscription_active_until.or(prev.subscription_active_until);
                                card.credits_balance = card.credits_balance.or(prev.credits_balance);
                                if card.benefits.is_empty() {card.benefits.clone_from(&prev.benefits);}
                                if card.account_today_tokens.is_none() && is_fresh_local_today(prev) {
                                    card.account_today_tokens = prev.account_today_tokens;
                                    card.account_today_date = prev.account_today_date.clone();
                                    card.account_today_source = prev.account_today_source.clone();
                                }
                                if card.account_lifetime_tokens.is_none() {
                                    card.account_lifetime_tokens = prev.account_lifetime_tokens;
                                }
                            }
                            if card.reset_cards.is_none() {
                                card.reset_cards = prev.reset_cards.clone();
                            }
                        }
                    }
                }
            }
        }

        // Offload Cockpit cache merge, 21-day local JSONL scan, FileLock, and atomic quota-cache writes
        // to the blocking pool so Tokio's 2 async worker threads are never starved by disk I/O.
        let paths_bg = self.paths.clone();
        let codex_local_usage = settings.usage_sources()[0];
        let cards = tokio::task::spawn_blocking(move || {
            merge_or_strip_cockpit_cards(&paths_bg, &mut cards, &vault_providers, now);
            // Stabilize transient >=10% upward glitches BEFORE recording rate history,
            // computing pace forecasts, or persisting quota-cache.json so glitches never
            // contradict UI pace or poison multi-day history.
            if let Some(stab) = stabilizer {
                if let Ok(mut st) = stab.lock() {
                    st.stabilize(&mut cards, now);
                }
            }
            save_and_enrich_quota_cache(&paths_bg, &mut cards, codex_local_usage, now);
            cards
        })
        .await
        .unwrap_or_default();

        QuotaSnapshot {
            cards,
            captured_at: now,
            deepseek_balance: deepseek_bal,
        }
    }

    // ─────────────────────────── CODEX (bounded 3x parallel) ───────────────────────────

    async fn fetch_codex_with_creds(&self, creds: Vec<CodexCred>, now: DateTime<Utc>) -> Vec<QuotaCard> {
        if creds.is_empty() {
            return Vec::new();
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(3));
        let mut set = tokio::task::JoinSet::new();
        for (idx, cred) in creds.into_iter().enumerate() {
            let client = self.client.clone();
            let paths = self.paths.clone();
            let permit_sem = sem.clone();
            set.spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok();
                (idx, fetch_single_codex(&client, &paths, cred, now).await)
            });
        }
        let mut indexed = Vec::new();
        while let Some(res) = set.join_next().await {
            if let Ok((idx, Some(card))) = res {
                indexed.push((idx, card));
            }
        }
        indexed.sort_by_key(|(idx, _)| *idx);
        let mut out: Vec<QuotaCard> = indexed.into_iter().map(|(_, c)| c).collect();
        if out.len() > 1 {
            for (i, c) in out.iter_mut().enumerate() {
                c.label = format!("Codex · {}", i + 1);
            }
        }
        out
    }

    // ─────────────────────────── CLAUDE ───────────────────────────

    async fn fetch_claude(&self, settings: &AppSettings, now: DateTime<Utc>) -> Vec<QuotaCard> {
        let mut sources: Vec<(String, PathBuf, bool)> = Vec::new();
        let primary_path = self.paths.claude_dir.join(".credentials.json");
        if primary_path.is_file() {
            sources.push(("claude.account".into(), primary_path, true));
        }
        if let Ok(entries) = fs::read_dir(self.paths.claude_dir.join("accounts")) {
            let mut extra_paths: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                })
                .collect();
            extra_paths.sort();
            for p in extra_paths {
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("extra");
                sources.push((format!("claude.account.{stem}"), p, false));
            }
        }
        if sources.is_empty() {
            return Vec::new();
        }
        let fallback_email = read_claude_config_email();
        let mut out = Vec::new();
        let mut seen_hashes = HashSet::new();
        for (idx, (key, cred_path, is_primary)) in sources.into_iter().enumerate() {
            let Some(card) = self
                .fetch_single_claude_account(
                    &key,
                    &cred_path,
                    is_primary,
                    if is_primary { fallback_email.as_deref() } else { None },
                    settings,
                    now,
                )
                .await
            else {
                continue;
            };
            if let Some(h) = card.identity_hash.as_deref() {
                if !seen_hashes.insert(h.to_string()) {
                    continue;
                }
            }
            let mut c = card;
            if idx > 0 && c.label == "Claude" {
                c.label = format!("Claude · {}", idx + 1);
            }
            out.push(c);
        }
        out
    }

    async fn fetch_single_claude_account(
        &self,
        card_key: &str,
        cred_path: &PathBuf,
        is_primary: bool,
        fallback_email: Option<&str>,
        settings: &AppSettings,
        now: DateTime<Utc>,
    ) -> Option<QuotaCard> {
        let raw = read_file_to_string_bounded(cred_path, MAX_SMALL_JSON_BYTES).ok()?;
        let val: Value = serde_json::from_str(&raw).ok()?;
        let oauth = val.get("claudeAiOauth").unwrap_or(&val);
        let mut token = oauth
            .get("accessToken")
            .or_else(|| oauth.get("access_token"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        let mut refresh_tok = oauth
            .get("refreshToken")
            .or_else(|| oauth.get("refresh_token"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let expires_at = parse_ts(oauth.get("expiresAt").or_else(|| oauth.get("expires_at")));
        let raw_email = oauth
            .get("email")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or(fallback_email);
        let email = raw_email.map(mask_email);
        let id_hash = hash_usage_identity(raw_email);
        let plan = oauth
            .get("rateLimitTier")
            .or_else(|| oauth.get("subscriptionType"))
            .and_then(|v| v.as_str())
            .map(clean_claude_plan);

        let make_claude_card = |plan: Option<String>, email: Option<String>, id_hash: Option<String>| {
            let mut c = QuotaCard::new_base(card_key, "claude", "Claude", "#e29578", "oauth");
            c.badge = plan;
            c.active = is_primary;
            c.account_hint = email;
            c.identity_hash = id_hash;
            c.attempted_at = Some(now);
            c
        };

        // Respect 429 Retry-After backoff window per account
        {
            let map = claude_backoff_map()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(&until) = map.get(card_key)
                && until > now
            {
                let mut c = make_claude_card(plan, email, id_hash);
                c.error = Some(format!(
                    "HTTP 429 (backoff {}s)",
                    (until - now).num_seconds().max(1)
                ));
                return Some(c);
            }
        }

        let refresh_allowed = settings.auto_refresh_claude_oauth
            && !self.paths.isolated_data_root
            && !oauth_refresh_disabled()
            && refresh_tok.is_some();
        let mut tried_refresh = false;
        if refresh_allowed
            && expires_at.is_some_and(|exp| exp <= now + chrono::Duration::seconds(60))
        {
            tried_refresh = true;
            if let Some(rt) = refresh_tok.as_deref() {
                if let Some((new_acc, new_rt)) =
                    refresh_claude_oauth(&self.client, cred_path, &token, rt).await
                {
                    token = new_acc;
                    if new_rt.is_some() {
                        refresh_tok = new_rt;
                    }
                }
            }
        }

        let send_usage = |tok: &str| {
            self.client
                .get("https://api.anthropic.com/api/oauth/usage")
                .header("Authorization", format!("Bearer {tok}"))
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", "oauth-2025-04-20")
                .header("User-Agent", "claude-code/1.0")
                .send()
        };

        let mut resp = send_usage(&token).await.ok()?;
        if resp.status().as_u16() == 401 && refresh_allowed && !tried_refresh {
            if let Some(rt) = refresh_tok.as_deref() {
                if let Some((new_acc, _)) =
                    refresh_claude_oauth(&self.client, cred_path, &token, rt).await
                {
                    token = new_acc;
                    if let Ok(r2) = send_usage(&token).await {
                        resp = r2;
                    }
                }
            }
        }
        if resp.status().as_u16() == 429 {
            let retry_secs = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<i64>().ok())
                .unwrap_or(120)
                .clamp(30, 900);
            let mut map = claude_backoff_map()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.insert(
                card_key.into(),
                now + chrono::Duration::seconds(retry_secs),
            );
        }
        if !resp.status().is_success() {
            let mut c = make_claude_card(plan, email, id_hash);
            c.error = Some(format!("HTTP {}", resp.status().as_u16()));
            return Some(c);
        }
        let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
        let mut windows = Vec::new();
        let push_win = |wins: &mut Vec<QuotaWindow>, node: Option<&Value>, label: &str, dur: i64| {
            if let Some(obj) = node.filter(|v| v.is_object()) {
                let used = obj
                    .get("utilization")
                    .and_then(|v| v.as_f64())
                    .map(|x| x.clamp(0.0, 100.0));
                if used.is_some() {
                    wins.push(QuotaWindow::new(label, used, parse_ts(obj.get("resets_at")), dur));
                }
            }
        };
        push_win(&mut windows, body.get("five_hour"), "5h", 5 * 3600);
        push_win(&mut windows, body.get("seven_day"), "1w", 7 * 86400);
        push_win(&mut windows, body.get("seven_day_sonnet"), "Sonnet · 1w", 7 * 86400);
        push_win(&mut windows, body.get("seven_day_opus"), "Opus · 1w", 7 * 86400);
        push_win(
            &mut windows,
            body.get("seven_day_fable").or_else(|| body.get("fable_weekly")),
            "Fable · 1w",
            7 * 86400,
        );

        let mut c = make_claude_card(plan, email, id_hash);
        c.windows = windows;
        c.subscription_active_until = subscription_until(&body);
        c.benefits = QuotaBenefits::from_usage(&body);
        c.captured_at = Some(now);
        Some(c)
    }

    // ─────────────────────────── ANTIGRAVITY (LOCAL + VAULT) ───────────────────────────

    async fn fetch_antigravity_accounts(
        &self,
        vault_accounts: &[accounts::ImportedProviderAccount],
        prev_cards: &HashMap<String, QuotaCard>,
        active_agy_ids: &HashSet<String>,
        force: bool,
        now: DateTime<Utc>,
    ) -> Vec<QuotaCard> {
        let local_email = if self.paths.isolated_data_root {
            None
        } else {
            crate::activity::antigravity_signed_in_account(&self.paths)
        };
        let miss_at = if self.paths.isolated_data_root {
            None
        } else {
            *agy_local_miss_at().lock().unwrap_or_else(|e| e.into_inner())
        };
        let paths_for_vault = self.paths.clone();
        let (cards, next_miss) = fetch_antigravity_accounts_with(
            vault_accounts,
            prev_cards,
            active_agy_ids,
            local_email.as_deref(),
            miss_at,
            self.paths.isolated_data_root,
            force,
            now,
            || self.fetch_antigravity_local(now),
            move |acc| {
                let paths_c = paths_for_vault.clone();
                async move { fetch_single_imported_antigravity(&paths_c, &acc, now).await }
            },
        )
        .await;
        if !self.paths.isolated_data_root
            && let Some(updated_miss) = next_miss
        {
            *agy_local_miss_at().lock().unwrap_or_else(|e| e.into_inner()) = updated_miss;
        }
        cards
    }

    async fn fetch_antigravity_local(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let exe = find_agy_executable()?;
        let mut cmd = tokio::process::Command::new(exe);
        crate::env_hygiene::configure_agy_cli_command(&mut cmd);
        cmd.args(["usage", "--json"])
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        let output = run_command_output_bounded(&mut cmd, Duration::from_secs(20)).await?;
        if !output.status.success() {
            return None;
        }
        let stdout_str = String::from_utf8_lossy(&output.stdout);
        let val_opt = parse_agy_cli_json(&stdout_str);
        let (windows, mut raw_email, badge) = match &val_opt {
            Some(val) => {
                let wins = parse_agy_usage_windows_at(val, now);
                let em = find_string_recursive(val, &["email", "userEmail", "account_email"]);
                let tier = find_string_recursive(val, &["tier", "plan", "planName", "subscription_tier"]);
                (wins, em, tier)
            }
            None => (parse_agy_usage_text_fallback(&stdout_str), None, None),
        };
        if windows.is_empty() {
            return None;
        }
        if raw_email.as_deref().is_none_or(|e| !e.contains('@')) && !self.paths.isolated_data_root {
            raw_email = crate::activity::antigravity_signed_in_account(&self.paths);
        }
        let mut c = QuotaCard::new_base(
            "antigravity.local",
            "antigravity",
            "Antigravity",
            "#739df5",
            "agy-cli",
        );
        c.badge = badge;
        c.active = true;
        c.account_hint = raw_email.as_deref().map(mask_email);
        c.identity_hash = hash_usage_identity(raw_email.as_deref());
        c.windows = windows;
        c.subscription_active_until = val_opt.as_ref().and_then(|v| {
            subscription_until(v)
                .or_else(|| v.pointer("/command/data").and_then(subscription_until))
        });
        c.benefits = val_opt
            .as_ref()
            .map(|v| QuotaBenefits::from_usage(v.pointer("/command/data").unwrap_or(v)))
            .unwrap_or_default();
        c.captured_at = Some(now);
        c.attempted_at = Some(now);
        Some(c)
    }

    // ─────────────────────────── GROK (LOCAL + VAULT) ───────────────────────────

    async fn fetch_grok_accounts(
        &self,
        vault_accounts: &[accounts::ImportedProviderAccount],
        now: DateTime<Utc>,
    ) -> Vec<QuotaCard> {
        let local = self.fetch_grok(now).await;
        let client_c = self.client.clone();
        let paths_c = self.paths.clone();
        fetch_local_and_vault_accounts(local, vault_accounts, now, move |acc| {
            let client = client_c.clone();
            let paths = paths_c.clone();
            async move { fetch_single_imported_grok(&client, &paths, &acc, now).await }
        })
        .await
    }

    async fn fetch_grok(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let auth_path = self.paths.grok_dir.join("auth.json");
        let plan_badge = read_grok_cached_plan(&self.paths.grok_dir);

        let (mut token, refresh_tok, local_selector) = read_grok_auth_token(&auth_path);
        let refresh_allowed = !self.paths.isolated_data_root
            && !oauth_refresh_disabled()
            && refresh_tok.is_some();

        if let Some(tok) = token.as_deref() {
            let send_billing = |bearer: &str| {
                self.client
                    .get("https://cli-chat-proxy.grok.com/v1/billing?format=credits")
                    .header("Authorization", format!("Bearer {bearer}"))
                    .header("Accept", "application/json")
                    .header("x-xai-token-auth", "xai-grok-cli")
                    .send()
            };
            let mut resp_res = send_billing(tok).await;
            if let Ok(r) = &resp_res {
                if r.status().as_u16() == 401 && refresh_allowed {
                    if let Some(rt) = refresh_tok.as_deref() {
                        if let Some(new_tok) =
                            refresh_grok_token(&self.client, &auth_path, tok, rt).await
                        {
                            token = Some(new_tok);
                            if let Some(nt) = token.as_deref() {
                                resp_res = send_billing(nt).await;
                            }
                        }
                    }
                }
            }
            if let Ok(resp) = resp_res {
                if resp.status().is_success() {
                    if let Some(body) = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await {
                        if let Some(card) = parse_grok_billing_card(
                            &body,
                            local_selector.clone(),
                            plan_badge.clone(),
                            now,
                        ) {
                            return Some(card);
                        }
                    }
                }
            }
        }

        // CLI fallback: `~/.grok/bin/grok.exe usage --json` or `grok.exe` on PATH
        if let Some(exe) = find_grok_executable(&self.paths.grok_dir) {
            let mut cmd = tokio::process::Command::new(exe);
            cmd.args(["usage", "--json"]);
            if let Some(output) = run_command_output_bounded(&mut cmd, Duration::from_secs(15)).await
                && output.status.success()
                && let Ok(body) = serde_json::from_slice::<Value>(&output.stdout)
                && let Some(mut card) = parse_grok_billing_card(
                    &body,
                    local_selector.clone(),
                    plan_badge.clone(),
                    now,
                )
            {
                card.source = "grok-cli".into();
                return Some(card);
            }
        }
        None
    }

    // ─────────────────────────── COPILOT (LOCAL + VAULT) ───────────────────────────

    async fn fetch_copilot_accounts(
        &self,
        vault_accounts: &[accounts::ImportedProviderAccount],
        now: DateTime<Utc>,
    ) -> Vec<QuotaCard> {
        let local = self.fetch_copilot_local(now).await;
        let client_c = self.client.clone();
        fetch_local_and_vault_accounts(local, vault_accounts, now, move |acc| {
            let client = client_c.clone();
            async move { fetch_single_imported_copilot(&client, &acc, now).await }
        })
        .await
    }

    async fn fetch_copilot_local(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let token = read_copilot_oauth_token()?;
        fetch_copilot_with_token(&self.client, "copilot.local", &token, None, None, "api", true, now)
            .await
            .ok()
    }

    // ─────────────────────────── CURSOR (LOCAL + VAULT) ───────────────────────────

    async fn fetch_cursor_accounts(
        &self,
        vault_accounts: &[accounts::ImportedProviderAccount],
        now: DateTime<Utc>,
    ) -> Vec<QuotaCard> {
        let local = self.fetch_cursor_local(now).await;
        let client_c = self.client.clone();
        fetch_local_and_vault_accounts(local, vault_accounts, now, move |acc| {
            let client = client_c.clone();
            async move { fetch_single_imported_cursor(&client, &acc, now).await }
        })
        .await
    }

    async fn fetch_cursor_local(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let auth_p = user_home().join(".cursor").join("auth.json");
        let raw = read_file_to_string_bounded(&auth_p, MAX_SMALL_JSON_BYTES).ok()?;
        let val: Value = serde_json::from_str(&raw).ok()?;
        let token = find_string_recursive(&val, &["accessToken", "access_token", "token"])?;
        let email = find_string_recursive(&val, &["email"]);
        fetch_cursor_with_token(&self.client, "cursor.local", &token, email.as_deref(), None, "api", true, now)
            .await
            .ok()
    }

    /// Directly verify one or more accounts from `provider-accounts.v1.dpapi` against their native
    /// provider endpoints (zero Cockpit CLI dependency) and record `verified_at` & refreshed plan.
    pub async fn verify_imported_accounts(
        &self,
        accounts_list: &[accounts::ImportedProviderAccount],
    ) -> Vec<(String, QuotaCard)> {
        let now = Utc::now();
        let sem = Arc::new(tokio::sync::Semaphore::new(3));
        let mut set = tokio::task::JoinSet::new();
        for (idx, acc) in accounts_list.iter().cloned().enumerate() {
            let sem_c = sem.clone();
            let client_c = self.client.clone();
            let paths_c = self.paths.clone();
            set.spawn(async move {
                let _permit = sem_c.acquire().await.ok();
                let card = match acc.provider.as_str() {
                    "antigravity" => fetch_single_imported_antigravity(&paths_c, &acc, now).await,
                    "copilot" => fetch_single_imported_copilot(&client_c, &acc, now).await,
                    "grok" => fetch_single_imported_grok(&client_c, &paths_c, &acc, now).await,
                    "cursor" => fetch_single_imported_cursor(&client_c, &acc, now).await,
                    _ => error_vault_card(&acc, "unsupported_provider", now),
                };
                if card.error.is_none() && !card.windows.is_empty() {
                    let paths_mark = paths_c.clone();
                    let aid = acc.account_id.clone();
                    let badge = card.badge.clone();
                    let sub_u = card.subscription_active_until;
                    let _ = tokio::task::spawn_blocking(move || {
                        accounts::mark_provider_account_verified(
                            &paths_mark,
                            &aid,
                            badge.as_deref(),
                            sub_u,
                            now,
                        );
                    })
                    .await;
                }
                (idx, acc.account_id, card)
            });
        }
        let mut results = Vec::new();
        while let Some(Ok((idx, aid, card))) = set.join_next().await {
            results.push((idx, aid, card));
        }
        results.sort_by_key(|(idx, _, _)| *idx);
        results.into_iter().map(|(_, aid, card)| (aid, card)).collect()
    }

    // ─────────────────────────── OPENCODE ───────────────────────────

    async fn fetch_opencode(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let key = read_provider_api_key(&self.paths, "opencode", "OPENCODE_API_KEY")?;
        let resp = self
            .client
            .get("https://opencode.ai/zen/go/v1/usage")
            .header("Authorization", format!("Bearer {key}"))
            .header("Accept", "application/json")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
        let mut windows = Vec::new();
        for (k, lbl, dur) in [
            ("rolling5h", "5h", 5 * 3600),
            ("weekly", "7d", 7 * 86_400),
            ("monthly", "30d", 30 * 86_400),
        ] {
            if let Some(w) = body.get(k) {
                let used = w
                    .get("usedPercent")
                    .or_else(|| w.get("utilization"))
                    .and_then(|v| v.as_f64())
                    .map(|x| x.clamp(0.0, 100.0));
                if used.is_some() {
                    windows.push(QuotaWindow::new(
                        lbl,
                        used,
                        parse_ts(w.get("resetsAt").or_else(|| w.get("resetAt"))),
                        dur,
                    ));
                }
            }
        }
        let bal = body
            .get("balance")
            .and_then(|v| v.as_f64())
            .map(|b| format!("${b:.2}"));
        if windows.is_empty() && bal.is_none() {
            return None;
        }
        let mut c = QuotaCard::new_base("opencode.account", "opencode", "OpenCode", "#818cf8", "api");
        c.badge = Some("Zen".into());
        c.active = true;
        c.windows = windows;
        c.balance_text = bal;
        c.captured_at = Some(now);
        c.attempted_at = Some(now);
        Some(c)
    }

    // ─────────────────────────── XAI PREPAID BALANCE ───────────────────────────

    async fn fetch_xai_balance(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let (key, team_id) = read_xai_credentials(&self.paths)?;
        let url = format!("https://management-api.x.ai/v1/billing/teams/{team_id}/prepaid/balance");
        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("Bearer {key}"))
            .header("Accept", "application/json")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
        let cents = body
            .get("total")
            .and_then(|t| t.get("val"))
            .or_else(|| body.get("balance"))
            .and_then(|v| v.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| v.as_f64()))?;
        let usd = if body.get("total").and_then(|t| t.get("val")).is_some() {
            cents.abs() / 100.0
        } else {
            cents.max(0.0)
        };
        let mut c = QuotaCard::new_base("xai.balance", "xai", "xAI", "#cbd5e1", "api");
        c.badge = Some("API".into());
        c.active = true;
        c.account_hint = Some(format!("Team {}", team_id.chars().take(8).collect::<String>()));
        c.balance_text = Some(format!("${usd:.2}"));
        c.credits_balance = Some(usd);
        c.captured_at = Some(now);
        c.attempted_at = Some(now);
        Some(c)
    }

    // ─────────────────────────── OPENROUTER CREDITS ───────────────────────────

    async fn fetch_openrouter_credits(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let key = read_provider_api_key(&self.paths, "openrouter", "OPENROUTER_API_KEY")?;
        let resp = self
            .client
            .get("https://openrouter.ai/api/v1/credits")
            .header("Authorization", format!("Bearer {key}"))
            .header("Accept", "application/json")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
        let data = body.get("data").unwrap_or(&body);
        let total = data.get("total_credits").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let used = data.get("total_usage").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let rem = (total - used).max(0.0);
        let mut c = QuotaCard::new_base("openrouter.balance", "openrouter", "OpenRouter", "#c084fc", "api");
        c.badge = Some("Credits".into());
        c.active = true;
        c.account_hint = Some(format!("Used ${used:.2} / ${total:.2}"));
        c.balance_text = Some(format!("${rem:.2}"));
        c.credits_balance = Some(rem);
        c.captured_at = Some(now);
        c.attempted_at = Some(now);
        Some(c)
    }

    // ─────────────────────────── DEEPSEEK (~/.dsh Harness + CNY priority + Cache) ───────────────────────────

    async fn fetch_deepseek_card(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let key = resolve_deepseek_api_key(&self.paths)?;
        let fp = sha256_hex(key.as_bytes());
        let cache_path = self.paths.data_dir.join("deepseek-harness-balance.v2.json");

        let fetched = async {
            let resp = self
                .client
                .get("https://api.deepseek.com/user/balance")
                .header("Authorization", format!("Bearer {}", key.trim()))
                .header("Accept", "application/json")
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
            let is_avail = body
                .get("is_available")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let infos = body.get("balance_infos")?.as_array()?;
            // Prefer CNY over USD when both exist
            let info = infos
                .iter()
                .find(|i| {
                    i.get("currency")
                        .and_then(|v| v.as_str())
                        .is_some_and(|c| c.eq_ignore_ascii_case("CNY"))
                })
                .or_else(|| infos.first())?;
            let currency = info.get("currency").and_then(|v| v.as_str()).unwrap_or("CNY");
            let total = info
                .get("total_balance")
                .and_then(|v| v.as_str())
                .unwrap_or("0");
            let topped = info.get("topped_up_balance").and_then(|v| v.as_str());
            let granted = info.get("granted_balance").and_then(|v| v.as_str());
            let sym = if currency.eq_ignore_ascii_case("USD") { "$" } else { "¥" };
            let bal_txt = format!("{sym}{total}");
            let mut hint_parts = Vec::new();
            if let Some(t) = topped {
                hint_parts.push(format!("充值 {sym}{t}"));
            }
            if let Some(g) = granted.filter(|s| *s != "0" && *s != "0.00") {
                hint_parts.push(format!("赠金 {sym}{g}"));
            }
            if !is_avail {
                hint_parts.push("余额不可用".into());
            }
            let hint = (!hint_parts.is_empty()).then(|| hint_parts.join(" · "));
            let cache_doc = serde_json::json!({
                "fingerprint": fp,
                "balanceText": bal_txt,
                "hint": hint,
                "capturedAt": now,
            });
            if let Ok(bytes) = serde_json::to_vec(&cache_doc) {
                let _ = atomic_write_locked(&cache_path, &bytes);
            }
            Some((bal_txt, hint, now, None))
        }
        .await;

        let (bal_txt, hint, cap_at, err) = match fetched {
            Some(ok) => ok,
            None => {
                // Credential-fingerprinted fallback cache on transient offline failure
                let cached = read_file_to_string_bounded(&cache_path, MAX_SMALL_JSON_BYTES)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .filter(|v| v.get("fingerprint").and_then(|x| x.as_str()) == Some(fp.as_str()))?;
                let bt = cached.get("balanceText")?.as_str()?.to_string();
                let h = cached.get("hint").and_then(|x| x.as_str()).map(String::from);
                let ca = parse_ts(cached.get("capturedAt")).unwrap_or(now);
                (bt, h, ca, Some("cached".into()))
            }
        };

        let mut c = QuotaCard::new_base(
            "deepseek.balance",
            "deepseek",
            "DeepSeek",
            "#60a5fa",
            if err.is_some() { "cache" } else { "api" },
        );
        c.badge = Some("API".into());
        c.active = true;
        c.account_hint = hint;
        c.balance_text = Some(bal_txt);
        c.captured_at = Some(cap_at);
        c.attempted_at = Some(now);
        c.error = err;
        Some(c)
    }
}

fn reconcile_local_card_with_vault(
    card: &mut QuotaCard,
    vault_accounts: &[accounts::ImportedProviderAccount],
    now: DateTime<Utc>,
) -> Option<String> {
    let norm_h = card
        .identity_hash
        .as_deref()
        .and_then(crate::paths::normalize_identity_hash)?;
    if let Some(vault_match) = vault_accounts.iter().find(|a| {
        a.provider == card.provider
            && a.identity_hash()
                .as_deref()
                .and_then(crate::paths::normalize_identity_hash)
                .as_deref()
                == Some(norm_h.as_str())
    }) {
        // Keep card key & selector pinned to the deterministic vault `account_id`
        // (`<provider>.<hash>`) so transient local CLI/auth failures never flip card keys
        // between `<provider>.local` and `<provider>.<hash>`.
        card.key = vault_match.account_id.clone();
        card.selector = Some(vault_match.account_id.clone());
        if card.badge.is_none() && vault_match.plan.is_some() {
            card.badge = vault_match.plan.clone();
        }
        if card.account_hint.is_none() {
            card.account_hint = Some(vault_match.masked_label());
        }
        if card.subscription_active_until.is_none()
            && vault_match
                .subscription_active_until
                .is_some_and(|t| t > now)
        {
            card.subscription_active_until = vault_match.subscription_active_until;
        }
    }
    Some(norm_h)
}

fn reconcile_cached_cards_with_vault(
    cards: &mut Vec<QuotaCard>,
    vault_accounts: &[accounts::ImportedProviderAccount],
    now: DateTime<Utc>,
) {
    if vault_accounts.is_empty() {
        return;
    }
    let mut out: Vec<QuotaCard> = Vec::with_capacity(cards.len());
    for mut card in std::mem::take(cards) {
        if card.key.ends_with(".local") {
            let _ = reconcile_local_card_with_vault(&mut card, vault_accounts, now);
        }
        if let Some(existing) = out.iter_mut().find(|c| c.key == card.key) {
            let replace = (existing.windows.is_empty() && !card.windows.is_empty())
                || (card.captured_at > existing.captured_at
                    && (!card.windows.is_empty() || existing.windows.is_empty()));
            if replace {
                *existing = card;
            }
        } else {
            out.push(card);
        }
    }
    *cards = out;
}

fn merge_or_strip_cockpit_cards(
    paths: &AppPaths,
    cards: &mut Vec<QuotaCard>,
    vault_providers: &HashSet<String>,
    now: DateTime<Utc>,
) {
    let all_vault_managed = accounts::VAULT_PROVIDERS
        .iter()
        .all(|p| vault_providers.contains(*p));
    if all_vault_managed {
        cards.retain(|c| c.source != "cockpit-cache");
        return;
    }
    let cockpit = accounts::load_cockpit_saved(paths);
    merge_cockpit_cards(cards, cockpit.as_ref(), vault_providers, now);
}

#[allow(clippy::too_many_arguments)]
async fn fetch_antigravity_accounts_with<FLocal, FutLocal, FVault, FutVault>(
    vault_accounts: &[accounts::ImportedProviderAccount],
    prev_cards: &HashMap<String, QuotaCard>,
    active_agy_ids: &HashSet<String>,
    local_email: Option<&str>,
    local_miss_at: Option<DateTime<Utc>>,
    isolated_data_root: bool,
    force: bool,
    now: DateTime<Utc>,
    fetch_local: FLocal,
    fetch_vault: FVault,
) -> (Vec<QuotaCard>, Option<Option<DateTime<Utc>>>)
where
    FLocal: FnOnce() -> FutLocal,
    FutLocal: std::future::Future<Output = Option<QuotaCard>>,
    FVault: Fn(accounts::ImportedProviderAccount) -> FutVault + Send + Sync + 'static,
    FutVault: std::future::Future<Output = QuotaCard> + Send + 'static,
{
    const ACTIVE_COOLDOWN_SECS: i64 = 5 * 60;
    const IDLE_COOLDOWN_SECS: i64 = 15 * 60;

    let can_reuse = |key: &str, expected_hash: Option<&str>| -> Option<QuotaCard> {
        if force {
            return None;
        }
        let prev = prev_cards.get(key)?;
        if prev.error.is_some() || prev.windows.is_empty() {
            return None;
        }
        if let (Some(exp_h), Some(prev_h)) = (
            expected_hash.and_then(crate::paths::normalize_identity_hash),
            prev.identity_hash
                .as_deref()
                .and_then(crate::paths::normalize_identity_hash),
        ) && exp_h != prev_h
        {
            return None;
        }
        let cap = prev.captured_at?;
        let is_active = expected_hash
            .or(prev.identity_hash.as_deref())
            .and_then(crate::paths::normalize_identity_hash)
            .is_some_and(|h| active_agy_ids.contains(&h));
        let ttl = if is_active {
            ACTIVE_COOLDOWN_SECS
        } else {
            IDLE_COOLDOWN_SECS
        };
        ((now - cap).num_seconds() < ttl).then(|| prev.clone())
    };

    let mut out = Vec::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut next_miss: Option<Option<DateTime<Utc>>> = None;

    let local_hash_full = hash_usage_identity(local_email);
    let local_norm_h = local_hash_full
        .as_deref()
        .and_then(crate::paths::normalize_identity_hash);
    let local_vault_key = local_norm_h.as_deref().and_then(|lh| {
        vault_accounts
            .iter()
            .find(|a| {
                a.provider == "antigravity"
                    && a.identity_hash()
                        .as_deref()
                        .and_then(crate::paths::normalize_identity_hash)
                        .as_deref()
                        == Some(lh)
            })
            .map(|a| a.account_id.as_str())
    });
    let recent_local_miss = !force
        && !isolated_data_root
        && local_miss_at.is_some_and(|t| (now - t).num_seconds() < IDLE_COOLDOWN_SECS);
    let reused_local = local_vault_key
        .and_then(|vk| can_reuse(vk, local_hash_full.as_deref()))
        .or_else(|| can_reuse("antigravity.local", local_hash_full.as_deref()))
        .or_else(|| {
            if local_vault_key.is_none() && local_hash_full.is_none() {
                prev_cards
                    .values()
                    .find(|c| c.provider == "antigravity" && c.source == "agy-cli")
                    .and_then(|c| can_reuse(&c.key, c.identity_hash.as_deref()))
            } else {
                None
            }
        });

    let local_card = if let Some(reused) = reused_local {
        Some(reused)
    } else if recent_local_miss {
        None
    } else {
        let fetched = fetch_local().await;
        if !isolated_data_root {
            next_miss = Some(if fetched.is_none() { Some(now) } else { None });
        }
        fetched
    };
    if let Some(mut card) = local_card {
        if let Some(norm_h) = reconcile_local_card_with_vault(&mut card, vault_accounts, now) {
            seen_hashes.insert(norm_h);
        }
        out.push(card);
    }

    if vault_accounts.is_empty() {
        return (out, next_miss);
    }

    let mut to_fetch = Vec::new();
    for acc in vault_accounts {
        let norm_h = acc
            .identity_hash()
            .as_deref()
            .and_then(crate::paths::normalize_identity_hash);
        if let Some(ref h) = norm_h
            && !seen_hashes.insert(h.clone())
        {
            continue;
        }
        if let Some(reused) = can_reuse(&acc.account_id, acc.identity_hash().as_deref()) {
            out.push(reused);
        } else {
            to_fetch.push(acc.clone());
        }
    }

    let sem = Arc::new(tokio::sync::Semaphore::new(3));
    let fetch_vault = Arc::new(fetch_vault);
    let mut set = tokio::task::JoinSet::new();
    for (idx, acc) in to_fetch.into_iter().enumerate() {
        let sem_c = sem.clone();
        let fv = fetch_vault.clone();
        set.spawn(async move {
            let _permit = sem_c.acquire().await.ok();
            let card = fv(acc).await;
            (idx, card)
        });
    }
    let mut fetched: Vec<(usize, QuotaCard)> = Vec::new();
    while let Some(Ok((idx, card))) = set.join_next().await {
        fetched.push((idx, card));
    }
    fetched.sort_by_key(|(idx, _)| *idx);
    for (_, card) in fetched {
        out.push(card);
    }
    (out, next_miss)
}

async fn fetch_local_and_vault_accounts<F, Fut>(
    local_card: Option<QuotaCard>,
    vault_accounts: &[accounts::ImportedProviderAccount],
    now: DateTime<Utc>,
    fetch_vault: F,
) -> Vec<QuotaCard>
where
    F: Fn(accounts::ImportedProviderAccount) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = QuotaCard> + Send + 'static,
{
    let mut out = Vec::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();
    if let Some(mut card) = local_card {
        if let Some(h) = reconcile_local_card_with_vault(&mut card, vault_accounts, now) {
            seen_hashes.insert(h);
        }
        out.push(card);
    }
    if vault_accounts.is_empty() {
        return out;
    }
    let sem = Arc::new(tokio::sync::Semaphore::new(3));
    let fetch_vault = Arc::new(fetch_vault);
    let mut set = tokio::task::JoinSet::new();
    for (idx, acc) in vault_accounts.iter().cloned().enumerate() {
        if let Some(h) = acc
            .identity_hash()
            .as_deref()
            .and_then(crate::paths::normalize_identity_hash)
            && !seen_hashes.insert(h)
        {
            continue;
        }
        let sem_c = sem.clone();
        let fv = fetch_vault.clone();
        set.spawn(async move {
            let _permit = sem_c.acquire().await.ok();
            let card = fv(acc).await;
            (idx, card)
        });
    }
    let mut fetched = Vec::new();
    while let Some(Ok((idx, card))) = set.join_next().await {
        fetched.push((idx, card));
    }
    fetched.sort_by_key(|(idx, _)| *idx);
    out.extend(fetched.into_iter().map(|(_, c)| c));
    out
}

fn parse_agy_cli_json(stdout_str: &str) -> Option<Value> {
    serde_json::from_str(stdout_str).ok().or_else(|| {
        // Handle leading/trailing CLI status lines around JSON payload safely (guard `start <= end`).
        let start = stdout_str.find('{')?;
        let end = stdout_str.rfind('}')?;
        (start <= end)
            .then(|| serde_json::from_str(&stdout_str[start..=end]).ok())
            .flatten()
    })
}

fn save_and_enrich_quota_cache(
    paths: &AppPaths,
    cards: &mut [QuotaCard],
    codex_local_usage: bool,
    now: DateTime<Utc>,
) {
    // Perform 21-day local JSONL discovery & incremental scanning OUTSIDE the `quota-cache.json` lock
    // so lock hold time stays sub-10ms and concurrent telemetry ticks never time out.
    let cal_snap = if codex_local_usage && cards.iter().any(|c| c.provider == "codex") {
        Some(quota_calibration::collect_calibration_snapshot(paths, now))
    } else {
        None
    };

    let path = paths.quota_cache_path();
    let Ok(_lock) = FileLock::acquire(&path, Duration::from_secs(3)) else {
        enrich_cards_with_history_and_pace(paths, cards, now);
        return;
    };
    let (mut reset_hist, cache_write_protected): (Map<String, Value>, bool) = if !path.exists() {
        (Map::new(), false)
    } else {
        match read_file_to_string_bounded(&path, MAX_STORE_FILE_BYTES)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        {
            Some(v) => (
                v.get("codexResetHistory")
                    .and_then(|h| h.as_object())
                    .cloned()
                    .unwrap_or_default(),
                false,
            ),
            None => (Map::new(), true),
        }
    };

    let rate_hist = QuotaRateHistory::record_and_save(paths, cards, now);

    let mut token_tracker = CodexQuotaTokenTracker::load(paths);
    let mut tracker_dirty = token_tracker.observe_cards(cards, now);
    tracker_dirty |= token_tracker.record_known_resets_from_cards(cards);
    if let Some(snap) = &cal_snap {
        tracker_dirty |= quota_calibration::apply_calibration_snapshot(
            snap,
            cards,
            &mut token_tracker,
            &reset_hist,
            now,
        );
    }
    if tracker_dirty {
        token_tracker.save(paths);
    }

    update_codex_reset_history(&mut reset_hist, cards, now);
    enrich_cards_with_map(cards, &reset_hist, Some(&rate_hist), Some(&token_tracker), now);

    if !cache_write_protected {
        let root = serde_json::json!({
            "cards": cards,
            "capturedAt": now,
            "codexResetHistory": reset_hist,
        });
        if let Ok(bytes) = serde_json::to_vec(&root) {
            let _ = atomic_write_unlocked(&path, &bytes);
        }
    }
}

fn same_window_cycle(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => (x - y).num_seconds().abs() <= 120,
        (None, None) => true,
        _ => false,
    }
}

fn patch_json_opt_field(obj: &mut Map<String, Value>, key: &str, next: Option<Value>) -> bool {
    match next {
        Some(v) => {
            if obj.get(key) == Some(&v) {
                false
            } else {
                obj.insert(key.into(), v);
                true
            }
        }
        None => obj.remove(key).is_some(),
    }
}

/// Incrementally refresh local JSONL Codex per-account today totals & closed-bucket 100% estimates
/// between HTTP quota refreshes without constructing an HTTP client or clobbering fresher on-disk
/// `quota-cache.json` readings written by a concurrent `refresh_all`.
pub fn refresh_codex_local_telemetry(
    paths: &AppPaths,
    cards: &mut [QuotaCard],
    now: DateTime<Utc>,
) -> bool {
    if !cards.iter().any(|c| c.provider == "codex") {
        return false;
    }

    // Scan local JSONL files outside the `quota-cache.json` lock.
    let cal_snap = quota_calibration::collect_calibration_snapshot(paths, now);

    let path = paths.quota_cache_path();
    let Ok(_lock) = FileLock::acquire(&path, Duration::from_secs(2)) else {
        return false;
    };
    let mut cached_root = read_file_to_string_bounded(&path, MAX_STORE_FILE_BYTES)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let reset_hist: Map<String, Value> = cached_root
        .as_ref()
        .and_then(|v| v.get("codexResetHistory").and_then(|h| h.as_object()).cloned())
        .unwrap_or_default();

    let mut token_tracker = CodexQuotaTokenTracker::load(paths);

    // When `quota-cache.json` exists on disk, always calibrate against its authoritative on-disk
    // `"cards"` array and patch ONLY Codex `accountToday*` and matching `windows[].tokenEstimate`
    // in-place — never overwriting fresher HTTP readings across any provider.
    if let Some(root_val) = cached_root.as_mut() {
        if let Some(arr) = root_val.get("cards").and_then(|c| c.as_array()) {
            let mut disk_cards: Vec<QuotaCard> = arr
                .iter()
                .filter_map(|item| {
                    let mut c = parse_cached_card(item)?;
                    c.error = item
                        .get("error")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    Some(c)
                })
                .collect();
            if disk_cards.iter().any(|c| c.provider == "codex") {
                let tracker_dirty = quota_calibration::apply_calibration_snapshot(
                    &cal_snap,
                    &mut disk_cards,
                    &mut token_tracker,
                    &reset_hist,
                    now,
                );
                if tracker_dirty {
                    token_tracker.save(paths);
                }
                for dc in &mut disk_cards {
                    if dc.provider != "codex" {
                        continue;
                    }
                    for w in &mut dc.windows {
                        if w.duration_seconds <= 0 {
                            w.duration_seconds = infer_window_duration_secs(&w.label);
                        }
                        w.token_estimate = token_tracker.estimate_for(
                            &dc.key,
                            dc.selector.as_deref(),
                            &w.label,
                            w.duration_seconds,
                            w.resets_at,
                        );
                    }
                }

                let mut disk_patched = false;
                if let Some(raw_arr) = root_val.get_mut("cards").and_then(|c| c.as_array_mut()) {
                    for item in raw_arr.iter_mut() {
                        let Some(obj) = item.as_object_mut() else {
                            continue;
                        };
                        let Some(key) = obj.get("key").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let Some(dc) = disk_cards
                            .iter()
                            .find(|c| c.provider == "codex" && c.key == key)
                        else {
                            continue;
                        };
                        disk_patched |= patch_json_opt_field(
                            obj,
                            "accountTodayTokens",
                            dc.account_today_tokens.map(Value::from),
                        );
                        disk_patched |= patch_json_opt_field(
                            obj,
                            "accountTodayDate",
                            dc.account_today_date.clone().map(Value::from),
                        );
                        disk_patched |= patch_json_opt_field(
                            obj,
                            "accountTodaySource",
                            dc.account_today_source.clone().map(Value::from),
                        );
                        if let Some(raw_wins) = obj.get_mut("windows").and_then(|w| w.as_array_mut())
                        {
                            for w_val in raw_wins.iter_mut() {
                                let Some(w_obj) = w_val.as_object_mut() else {
                                    continue;
                                };
                                let Some(lbl) = w_obj.get("label").and_then(|v| v.as_str()) else {
                                    continue;
                                };
                                let w_resets = parse_ts(w_obj.get("resetsAt"));
                                if let Some(dw) = dc.windows.iter().find(|w| {
                                    w.label == lbl && same_window_cycle(w.resets_at, w_resets)
                                }) {
                                    let est_val = dw
                                        .token_estimate
                                        .as_ref()
                                        .and_then(|e| serde_json::to_value(e).ok());
                                    disk_patched |=
                                        patch_json_opt_field(w_obj, "tokenEstimate", est_val);
                                }
                            }
                        }
                    }
                }
                if disk_patched {
                    if let Ok(bytes) = serde_json::to_vec(root_val) {
                        let _ = atomic_write_unlocked(&path, &bytes);
                    }
                }

                // Propagate updated Codex telemetry onto the caller's in-memory cards slice.
                let mut caller_changed = false;
                for card in cards.iter_mut() {
                    if card.provider != "codex" {
                        continue;
                    }
                    let Some(dc) = disk_cards
                        .iter()
                        .find(|c| c.provider == "codex" && c.key == card.key)
                    else {
                        continue;
                    };
                    if card.selector != dc.selector {
                        continue;
                    }
                    if card.account_today_tokens != dc.account_today_tokens
                        || card.account_today_date != dc.account_today_date
                        || card.account_today_source != dc.account_today_source
                    {
                        card.account_today_tokens = dc.account_today_tokens;
                        card.account_today_date = dc.account_today_date.clone();
                        card.account_today_source = dc.account_today_source.clone();
                        caller_changed = true;
                    }
                    for w in &mut card.windows {
                        if let Some(dw) = dc.windows.iter().find(|dw| {
                            dw.label == w.label && same_window_cycle(dw.resets_at, w.resets_at)
                        }) {
                            if w.token_estimate != dw.token_estimate {
                                w.token_estimate = dw.token_estimate.clone();
                                caller_changed = true;
                            }
                        }
                    }
                }
                return caller_changed;
            }
        }
    }

    // Fallback when `quota-cache.json` does not yet exist on disk: update caller cards & tracker only.
    let before: Vec<(Option<i64>, Option<String>, Option<String>, Vec<Option<QuotaTokenEstimate>>)> =
        cards
            .iter()
            .map(|c| {
                (
                    c.account_today_tokens,
                    c.account_today_date.clone(),
                    c.account_today_source.clone(),
                    c.windows.iter().map(|w| w.token_estimate.clone()).collect(),
                )
            })
            .collect();
    let tracker_dirty = quota_calibration::apply_calibration_snapshot(
        &cal_snap,
        cards,
        &mut token_tracker,
        &reset_hist,
        now,
    );
    if tracker_dirty {
        token_tracker.save(paths);
    }
    for card in cards.iter_mut() {
        if card.provider != "codex" {
            continue;
        }
        for w in &mut card.windows {
            if w.duration_seconds <= 0 {
                w.duration_seconds = infer_window_duration_secs(&w.label);
            }
            w.token_estimate = token_tracker.estimate_for(
                &card.key,
                card.selector.as_deref(),
                &w.label,
                w.duration_seconds,
                w.resets_at,
            );
        }
    }
    before.iter().zip(cards.iter()).any(|((t0, d0, s0, e0), c)| {
        *t0 != c.account_today_tokens
            || *d0 != c.account_today_date
            || *s0 != c.account_today_source
            || e0.len() != c.windows.len()
            || e0.iter().zip(c.windows.iter()).any(|(a, w)| *a != w.token_estimate)
    })
}

// ═══════════════════════════════════════════════════════════════════════
// CODEX CREDENTIALS & PARSING
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
struct CodexCred {
    key: String,
    selector: String,
    account_id: Option<String>,
    email: Option<String>,
    plan: Option<String>,
    access_token: String,
    refresh_token: Option<String>,
    client_id: String,
    auth_file: Option<PathBuf>,
    imported: bool,
    cockpit_linked: bool,
    cockpit_snapshot: Option<accounts::CockpitCodexSnapshot>,
    active: bool,
    source: String,
}

fn collect_codex_credentials(paths: &AppPaths) -> Vec<CodexCred> {
    let mut out = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut cockpit_snaps = accounts::read_cockpit_codex_snapshots(paths);

    // 1) Interactive bridge homes + default ~/.codex
    for home in paths.discover_codex_homes() {
        let auth_path = home.join("auth.json");
        if let Some(mut c) = read_codex_auth_file(&auth_path, true) {
            let dedup = c.account_id.clone().unwrap_or_else(|| c.key.clone());
            if seen_ids.insert(dedup) {
                if let Some(aid) = c.account_id.as_deref() {
                    if let Some(snap) = cockpit_snaps.remove(aid) {
                        if c.plan.is_none() {
                            c.plan = snap.plan.clone();
                        }
                        if c.email.is_none() {
                            c.email = snap.email.clone();
                        }
                        if is_token_fresher(&snap.access_token, &c.access_token) {
                            c.access_token = snap.access_token.clone();
                        }
                        c.cockpit_snapshot = Some(snap);
                    }
                }
                out.push(c);
            }
        }
    }

    // 2) DPAPI-stored imported/followed Codex accounts
    if let Ok(saved) = accounts::read_imported_codex(paths) {
        for login in saved.into_values() {
            if seen_ids.insert(login.account_id.clone()) {
                let sel = codex_account_selector(&login.account_id);
                let snap = cockpit_snaps.remove(&login.account_id);
                let mut access_token = login.access_token;
                let mut plan = login.plan;
                let mut email = login.email;
                if let Some(s) = snap.as_ref() {
                    if plan.is_none() {
                        plan = s.plan.clone();
                    }
                    if email.is_none() {
                        email = s.email.clone();
                    }
                    if is_token_fresher(&s.access_token, &access_token) {
                        access_token = s.access_token.clone();
                    }
                }
                let refresh_token = if login.cockpit_linked {
                    // Cockpit owns token rotation for cockpit-linked accounts; read fresh tokens from Cockpit snapshots.
                    None
                } else {
                    Some(login.refresh_token).filter(|s| !s.trim().is_empty())
                };
                out.push(CodexCred {
                    key: stable_card_key(&format!("interactive:{}", login.account_id)),
                    selector: sel,
                    account_id: Some(login.account_id),
                    email,
                    plan,
                    access_token,
                    refresh_token,
                    client_id: if login.client_id.trim().is_empty() {
                        "app_EMoamEEZ73f0CkXaXp7hrann".into()
                    } else {
                        login.client_id
                    },
                    auth_file: None,
                    imported: !login.cockpit_linked,
                    cockpit_linked: login.cockpit_linked,
                    cockpit_snapshot: snap,
                    active: false,
                    source: if login.cockpit_linked { "cockpit" } else { "imported" }.into(),
                });
            }
        }
    }
    out
}

fn read_codex_auth_file(path: &PathBuf, active: bool) -> Option<CodexCred> {
    let raw = read_file_to_string_bounded(path, MAX_SMALL_JSON_BYTES).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tokens = v.get("tokens").unwrap_or(&v);
    let access = tokens
        .get("access_token")
        .or_else(|| tokens.get("accessToken"))
        .and_then(|x| x.as_str())?
        .trim()
        .to_string();
    if access.is_empty() {
        return None;
    }
    let refresh = tokens
        .get("refresh_token")
        .or_else(|| tokens.get("refreshToken"))
        .or_else(|| v.get("refresh_token"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let id_token = tokens
        .get("id_token")
        .or_else(|| v.get("id_token"))
        .and_then(|x| x.as_str());
    let account_id = tokens
        .get("account_id")
        .or_else(|| v.get("account_id"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .or_else(|| jwt_openai_account_id(id_token))
        .or_else(|| jwt_openai_account_id(Some(&access)));
    let email = tokens
        .get("email")
        .or_else(|| v.get("email"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .or_else(|| jwt_claim_string(id_token, "email"))
        .or_else(|| jwt_claim_string(Some(&access), "email"));
    let seed = account_id
        .as_deref()
        .map(|id| format!("interactive:{id}"))
        .unwrap_or_else(|| "active".to_string());
    let selector = account_id
        .as_deref()
        .map(codex_account_selector)
        .unwrap_or_else(|| stable_card_key(&seed));
    Some(CodexCred {
        key: stable_card_key(&seed),
        selector,
        account_id,
        email,
        plan: None,
        access_token: access,
        refresh_token: refresh,
        client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
        auth_file: Some(path.clone()),
        imported: false,
        cockpit_linked: false,
        cockpit_snapshot: None,
        active,
        source: "local".into(),
    })
}

fn load_cached_cards_with_creds(
    paths: &AppPaths,
    creds: &[CodexCred],
    _now: DateTime<Utc>,
) -> (Vec<QuotaCard>, Map<String, Value>) {
    let mut cards = Vec::new();
    let mut reset_history = Map::new();
    if let Ok(raw) = read_file_to_string_bounded(&paths.quota_cache_path(), MAX_STORE_FILE_BYTES) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(arr) = v.get("cards").and_then(|c| c.as_array()) {
                for item in arr {
                    if let Some(card) = parse_cached_card(item) {
                        cards.push(card);
                    }
                }
            }
            if let Some(rh) = v.get("codexResetHistory").and_then(|h| h.as_object()) {
                reset_history = rh.clone();
            }
        }
    }
    let codex_hashes: HashMap<&str, String> = creds
        .iter()
        .filter_map(|c| {
            let h = hash_usage_identity(c.email.as_deref())?;
            Some((c.selector.as_str(), h))
        })
        .collect();
    for c in &mut cards {
        if c.error.as_deref() == Some("available") {
            c.error = None;
        }
        if c.key == "antigravity.local"
            && c.identity_hash.is_none()
            && !paths.isolated_data_root
            && let Some(email) = crate::activity::antigravity_signed_in_account(paths)
        {
            if c.account_hint.is_none() {
                c.account_hint = Some(mask_email(&email));
            }
            c.identity_hash = hash_usage_identity(Some(&email));
        }
        if c.provider == "codex" && c.identity_hash.is_none() {
            if let Some(sel) = c.selector.as_deref() {
                if let Some(h) = codex_hashes.get(sel) {
                    c.identity_hash = Some(h.clone());
                }
            }
        }
    }
    (cards, reset_history)
}

async fn fetch_single_codex(
    client: &Client,
    paths: &AppPaths,
    mut cred: CodexCred,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let can_refresh = !paths.isolated_data_root
        && !oauth_refresh_disabled()
        && !cred.cockpit_linked
        && cred.refresh_token.as_deref().is_some_and(|s| !s.is_empty());
    let mut tried_refresh = false;
    if can_refresh && jwt_expiry(&cred.access_token).is_some_and(|exp| exp <= now + chrono::Duration::seconds(60)) {
        let (_, attempted) = refresh_codex_cred(client, paths, &mut cred).await;
        tried_refresh = attempted;
    }

    let send_usage = |c: &CodexCred| {
        let mut req = client
            .get("https://chatgpt.com/backend-api/wham/usage")
            .header("Authorization", format!("Bearer {}", c.access_token))
            .header("Accept", "application/json")
            .header("User-Agent", "codex-cli");
        if let Some(aid) = &c.account_id {
            req = req.header("ChatGPT-Account-Id", aid);
        }
        req.send()
    };

    let mut resp_res = send_usage(&cred).await;
    if let Ok(r) = &resp_res {
        if r.status().as_u16() == 401 && can_refresh && !tried_refresh {
            let (updated, _) = refresh_codex_cred(client, paths, &mut cred).await;
            if updated {
                resp_res = send_usage(&cred).await;
            }
        }
    }

    let resp = match resp_res {
        Ok(r) if r.status().is_success() => r,
        other => {
            let err_msg = match other {
                Ok(r) => format!("HTTP {}", r.status().as_u16()),
                Err(e) => sanitize_network_error(&e),
            };
            // Fallback to fresh local Cockpit decrypted Codex quota snapshot (within 7 days)
            // so Cockpit-managed / expired-token accounts still show accurate quota windows!
            if let Some(card) = build_codex_card_from_cockpit_snapshot(&cred, now) {
                return Some(card);
            }
            let mut c = QuotaCard::new_base(cred.key, "codex", "Codex", "#45bfa3", cred.source);
            c.badge = cred.plan;
            c.active = cred.active;
            c.account_hint = cred.email.as_deref().map(mask_email);
            c.selector = Some(cred.selector);
            c.identity_hash = hash_usage_identity(cred.email.as_deref());
            c.attempted_at = Some(now);
            c.error = Some(err_msg);
            return Some(c);
        }
    };
    let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
    let (plan, mut reset_cards, windows, credits_balance, sub_until) =
        parse_codex_usage_payload(&body, cred.plan.clone());
    if reset_cards.as_ref().is_some_and(|rc| rc.available_count > 0 && rc.next_expiry.is_none()) {
        if let Some(detail) = fetch_codex_reset_credits_detail(client, &cred).await {
            reset_cards = Some(detail);
        }
    }
    let profile_stats = fetch_codex_profile_stats(client, &cred).await;

    let mut c = QuotaCard::new_base(cred.key, "codex", "Codex", "#45bfa3", cred.source);
    c.badge = plan;
    c.active = cred.active;
    c.account_hint = cred.email.as_deref().map(mask_email);
    c.selector = Some(cred.selector);
    c.identity_hash = hash_usage_identity(cred.email.as_deref());
    c.windows = windows;
    c.credits_balance = credits_balance;
    c.subscription_active_until = sub_until;
    c.benefits = QuotaBenefits::from_usage(&body);
    c.reset_cards = reset_cards;
    c.account_lifetime_tokens = profile_stats.as_ref().map(|s| s.lifetime_tokens);
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    Some(c)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexProfileStats {
    lifetime_tokens: i64,
}

async fn fetch_codex_profile_stats(
    client: &Client,
    cred: &CodexCred,
) -> Option<CodexProfileStats> {
    let mut req = client
        .get("https://chatgpt.com/backend-api/wham/profiles/me")
        .timeout(Duration::from_secs(6))
        .header("Authorization", format!("Bearer {}", cred.access_token))
        .header("Accept", "application/json")
        .header("Cache-Control", "no-cache")
        .header("User-Agent", "codex-cli");
    if let Some(aid) = &cred.account_id {
        req = req.header("ChatGPT-Account-Id", aid);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
    parse_codex_profile_stats(&body)
}

fn parse_codex_profile_stats(body: &Value) -> Option<CodexProfileStats> {
    let stats = body.get("stats")?.as_object()?;
    let lifetime_tokens = stats
        .get("lifetime_tokens")
        .and_then(|v| v.as_i64())
        .filter(|&v| v >= 0)?;
    Some(CodexProfileStats { lifetime_tokens })
}

fn parse_codex_usage_payload(
    body: &Value,
    fallback_plan: Option<String>,
) -> (
    Option<String>,
    Option<CodexResetCards>,
    Vec<QuotaWindow>,
    Option<f64>,
    Option<DateTime<Utc>>,
) {
    let source = body.get("rate_limit_status").unwrap_or(body);
    let rl = source.get("rate_limit").unwrap_or(source);
    let plan = source
        .get("plan_type")
        .or_else(|| body.get("plan_type"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or(fallback_plan);
    let reset_cards =
        parse_reset_cards_from_usage(source).or_else(|| parse_reset_cards_from_usage(body));
    let credits_balance = source.pointer("/credits/balance").and_then(credit_amount)
        .or_else(|| body.pointer("/credits/balance").and_then(credit_amount));
    let sub_until = subscription_until(body);
    let mut windows = Vec::new();
    for key in ["primary_window", "primary", "secondary_window", "secondary"] {
        if let Some(w) = rl.get(key) {
            if let Some(parsed) = parse_codex_window(w) {
                if !windows.iter().any(|x: &QuotaWindow| x.label == parsed.label) {
                    windows.push(parsed);
                }
            }
        }
    }
    windows.sort_by_key(|w| w.duration_seconds);
    (plan, reset_cards, windows, credits_balance, sub_until)
}

fn build_codex_card_from_cockpit_snapshot(
    cred: &CodexCred,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let snap = cred.cockpit_snapshot.as_ref()?;
    let captured_at = snap.usage_updated_at?;
    let age = now - captured_at;
    if age > chrono::Duration::days(7) || age < chrono::Duration::minutes(-5) {
        return None;
    }
    let raw = snap.raw_quota_data.as_ref()?;
    if let Some(raw_aid) = raw.get("account_id").and_then(|v| v.as_str()) {
        if raw_aid != snap.account_id {
            return None;
        }
    }
    let (plan, mut reset_cards, mut windows, credits_balance, sub_until) =
        parse_codex_usage_payload(raw, cred.plan.clone().or_else(|| snap.plan.clone()));
    if windows.is_empty() {
        return None;
    }
    // Reset expired windows cleanly to 0% used so stale 5h windows don't look permanently depleted.
    for w in &mut windows {
        if w.resets_at.is_some_and(|r| r <= now) {
            w.used_percent = Some(0.0);
            w.resets_at = None;
        }
    }
    if reset_cards.is_none() {
        if let Some(avail) = snap.reset_credits_available {
            reset_cards = Some(CodexResetCards {
                available_count: avail,
                applicable_count: None,
                next_expiry: snap
                    .reset_credits_next_expiry
                    .filter(|&e| e > now && avail > 0),
            });
        }
    }
    let mut c = QuotaCard::new_base(cred.key.clone(), "codex", "Codex", "#45bfa3", "cockpit-snapshot");
    c.badge = plan;
    c.active = cred.active;
    c.account_hint = cred.email.as_deref().map(mask_email);
    c.selector = Some(cred.selector.clone());
    c.identity_hash = hash_usage_identity(cred.email.as_deref());
    c.windows = windows;
    c.credits_balance = credits_balance;
    c.subscription_active_until = sub_until;
    c.benefits = QuotaBenefits::from_usage(raw);
    c.reset_cards = reset_cards;
    c.captured_at = Some(captured_at);
    c.attempted_at = Some(now);
    Some(c)
}

fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    use base64::Engine as _;
    let payload_b64 = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = val.get("exp").and_then(|v| v.as_i64())?;
    DateTime::from_timestamp(exp, 0)
}

fn is_token_fresher(candidate: &str, current: &str) -> bool {
    if candidate.trim().is_empty() || candidate == current {
        return false;
    }
    match (jwt_expiry(candidate), jwt_expiry(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

/// Returns `(updated, attempted_http)`.
/// Uses per-account async mutex + `spawn_blocking` cross-process `FileLock` so Tokio worker
/// threads never block on file lock acquisition, different imported accounts never contend on
/// one lock, and single-use `refresh_token` rotation is persisted BEFORE releasing the lock.
async fn refresh_codex_cred(client: &Client, paths: &AppPaths, cred: &mut CodexCred) -> (bool, bool) {
    if oauth_refresh_disabled() {
        return (false, false);
    }
    let Some(prev_refresh) = cred.refresh_token.clone().filter(|s| !s.is_empty()) else {
        return (false, false);
    };
    let prev_access = cred.access_token.clone();

    let (async_key, lock_target) = if cred.imported {
        let id_seed = cred.account_id.as_deref().unwrap_or(&cred.key);
        let h = &sha256_hex(id_seed.as_bytes())[..16];
        (
            format!("codex-import:{id_seed}"),
            paths.data_dir.join(format!("codex-oauth-{h}.lock")),
        )
    } else if let Some(ap) = &cred.auth_file {
        (format!("codex-auth:{}", normalize_cmp(ap)), ap.clone())
    } else {
        (
            "codex-default".to_string(),
            paths.data_dir.join("codex-oauth.lock"),
        )
    };

    let _async_guard = oauth_refresh_lock(&async_key).lock_owned().await;

    let paths_bg = paths.clone();
    let auth_file_bg = cred.auth_file.clone();
    let imported = cred.imported;
    let active = cred.active;
    let account_id_bg = cred.account_id.clone();
    let prev_acc_bg = prev_access.clone();
    let prev_ref_bg = prev_refresh.clone();
    let pre_res = tokio::task::spawn_blocking(move || {
        let Ok(lock) = FileLock::acquire(&lock_target, Duration::from_secs(5)) else {
            return None;
        };
        let mut adopted: Option<(String, Option<String>)> = None;
        if let Some(ap) = &auth_file_bg {
            if let Some(disk_cred) = read_codex_auth_file(ap, active) {
                let refresh_rotated = disk_cred
                    .refresh_token
                    .as_deref()
                    .is_some_and(|rt| !rt.is_empty() && rt != prev_ref_bg);
                if refresh_rotated
                    || (disk_cred.access_token != prev_acc_bg
                        && is_token_fresher(&disk_cred.access_token, &prev_acc_bg))
                {
                    adopted = Some((disk_cred.access_token, disk_cred.refresh_token));
                }
            }
        } else if imported {
            if let (Some(aid), Ok(rows)) = (account_id_bg.as_deref(), accounts::read_imported_codex(&paths_bg)) {
                if let Some(disk) = rows.get(aid) {
                    let refresh_rotated =
                        !disk.refresh_token.is_empty() && disk.refresh_token != prev_ref_bg;
                    if refresh_rotated
                        || (disk.access_token != prev_acc_bg
                            && is_token_fresher(&disk.access_token, &prev_acc_bg))
                    {
                        adopted = Some((
                            disk.access_token.clone(),
                            (!disk.refresh_token.is_empty()).then(|| disk.refresh_token.clone()),
                        ));
                    }
                }
            }
        }
        Some((lock, adopted))
    })
    .await
    .ok()
    .flatten();

    let Some((_refresh_lock, adopted)) = pre_res else {
        return (false, false);
    };
    if let Some((new_acc, new_rt)) = adopted {
        cred.access_token = new_acc;
        if new_rt.is_some() {
            cred.refresh_token = new_rt;
        }
        return (true, false);
    }

    let resp = match client
        .post("https://auth.openai.com/oauth/token")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", prev_refresh.as_str()),
            ("client_id", cred.client_id.as_str()),
        ])
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return (false, true),
    };
    let Some(body) = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await else {
        return (false, true);
    };
    let Some(new_access) = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
    else {
        return (false, true);
    };
    let new_refresh = body
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let new_id = body
        .get("id_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    // Persist while STILL holding `_refresh_lock` (and `_async_guard`) so no peer process or task
    // can read the stale pre-rotation refresh_token in between refresh and disk commit.
    let paths_save = paths.clone();
    let auth_path_save = cred.auth_file.clone();
    let aid_save = cred.account_id.clone();
    let new_acc_save = new_access.clone();
    let new_ref_save = new_refresh.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if imported {
            if let Some(aid) = aid_save.as_deref() {
                let _ = accounts::save_codex_token_rotation(
                    &paths_save,
                    aid,
                    &prev_access,
                    &prev_refresh,
                    &new_acc_save,
                    new_ref_save.as_deref(),
                );
            }
        } else if let Some(auth_path) = auth_path_save.as_ref() {
            let _ = persist_local_codex_auth_rotation_unlocked(
                auth_path,
                &prev_access,
                &prev_refresh,
                &new_acc_save,
                new_ref_save.as_deref(),
                new_id.as_deref(),
            );
        }
    })
    .await;

    cred.access_token = new_access;
    if let Some(nr) = new_refresh {
        cred.refresh_token = Some(nr);
    }
    (true, true)
}

#[cfg(test)]
fn persist_local_codex_auth_rotation(
    auth_path: &PathBuf,
    prev_access: &str,
    prev_refresh: &str,
    new_access: &str,
    new_refresh: Option<&str>,
    new_id: Option<&str>,
) -> bool {
    let Ok(_lock) = FileLock::acquire(auth_path, Duration::from_secs(3)) else {
        return false;
    };
    persist_local_codex_auth_rotation_unlocked(
        auth_path,
        prev_access,
        prev_refresh,
        new_access,
        new_refresh,
        new_id,
    )
}

fn persist_local_codex_auth_rotation_unlocked(
    auth_path: &PathBuf,
    prev_access: &str,
    prev_refresh: &str,
    new_access: &str,
    new_refresh: Option<&str>,
    new_id: Option<&str>,
) -> bool {
    let Ok(raw) = read_file_to_string_bounded(auth_path, MAX_SMALL_JSON_BYTES) else {
        return false;
    };
    let Ok(mut root) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let has_tokens_obj = root.get("tokens").is_some_and(|v| v.is_object());
    let root_refresh_only = has_tokens_obj
        && root
            .get("tokens")
            .and_then(|t| t.get("refresh_token").or_else(|| t.get("refreshToken")))
            .is_none()
        && root.get("refresh_token").and_then(|v| v.as_str()).is_some();

    let (acc_key, ref_key) = {
        let target = if has_tokens_obj {
            root.get("tokens").and_then(|v| v.as_object())
        } else {
            root.as_object()
        };
        let Some(obj) = target else {
            return false;
        };
        let ak = if obj.contains_key("accessToken") && !obj.contains_key("access_token") {
            "accessToken"
        } else {
            "access_token"
        };
        let rk = if obj.contains_key("refreshToken") && !obj.contains_key("refresh_token") {
            "refreshToken"
        } else {
            "refresh_token"
        };
        let cur_acc = obj.get(ak).and_then(|v| v.as_str()).unwrap_or("");
        let cur_ref = if root_refresh_only {
            root.get("refresh_token").and_then(|v| v.as_str()).unwrap_or("")
        } else {
            obj.get(rk).and_then(|v| v.as_str()).unwrap_or("")
        };
        if cur_acc != prev_access || cur_ref != prev_refresh {
            return false;
        }
        (ak, rk)
    };

    if let Some(obj) = if has_tokens_obj {
        root.get_mut("tokens").and_then(|v| v.as_object_mut())
    } else {
        root.as_object_mut()
    } {
        obj.insert(acc_key.into(), Value::String(new_access.to_string()));
        if !root_refresh_only {
            if let Some(nr) = new_refresh {
                obj.insert(ref_key.into(), Value::String(nr.to_string()));
            }
        }
        if let Some(id) = new_id {
            obj.insert("id_token".into(), Value::String(id.to_string()));
        }
    }
    if root_refresh_only {
        if let (Some(nr), Some(root_obj)) = (new_refresh, root.as_object_mut()) {
            root_obj.insert("refresh_token".into(), Value::String(nr.to_string()));
        }
    }
    if let Some(root_obj) = root.as_object_mut() {
        root_obj.insert("last_refresh".into(), Value::String(Utc::now().to_rfc3339()));
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&root) else {
        return false;
    };
    atomic_write_unlocked(auth_path, &bytes).is_ok()
}

async fn refresh_claude_oauth(
    client: &Client,
    cred_path: &PathBuf,
    prev_access: &str,
    prev_refresh: &str,
) -> Option<(String, Option<String>)> {
    if oauth_refresh_disabled() {
        return None;
    }
    let async_key = format!("claude-auth:{}", normalize_cmp(cred_path));
    let _async_guard = oauth_refresh_lock(&async_key).lock_owned().await;

    let path_bg = cred_path.clone();
    let prev_acc_bg = prev_access.to_string();
    let prev_ref_bg = prev_refresh.to_string();
    let (_lock, adopted) = tokio::task::spawn_blocking(move || {
        let Ok(lock) = FileLock::acquire(&path_bg, Duration::from_secs(5)) else {
            return None;
        };
        let mut adopted = None;
        if let Ok(raw) = read_file_to_string_bounded(&path_bg, MAX_SMALL_JSON_BYTES) {
            if let Ok(root) = serde_json::from_str::<Value>(&raw) {
                let oauth = root.get("claudeAiOauth").unwrap_or(&root);
                let cur_acc = oauth
                    .get("accessToken")
                    .or_else(|| oauth.get("access_token"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let cur_ref = oauth
                    .get("refreshToken")
                    .or_else(|| oauth.get("refresh_token"))
                    .and_then(|v| v.as_str());
                let refresh_rotated = cur_ref.is_some_and(|r| !r.is_empty() && r != prev_ref_bg);
                if (!cur_acc.is_empty() && cur_acc != prev_acc_bg) || refresh_rotated {
                    adopted = Some((cur_acc.to_string(), cur_ref.map(String::from)));
                }
            }
        }
        Some((lock, adopted))
    })
    .await
    .ok()
    .flatten()?;

    if let Some(found) = adopted {
        return Some(found);
    }

    let resp = client
        .post("https://platform.claude.com/v1/oauth/token")
        .header("User-Agent", "claude-code/1.0")
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", prev_refresh),
            ("client_id", "9d1c250a-e61b-44d9-88ed-5944d1962f5e"),
        ])
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
    let new_access = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let new_refresh = body
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let expires_in = body.get("expires_in").and_then(|v| v.as_i64());

    let path_save = cred_path.clone();
    let prev_acc_s = prev_access.to_string();
    let prev_ref_s = prev_refresh.to_string();
    let new_acc_s = new_access.clone();
    let new_ref_s = new_refresh.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(raw) = read_file_to_string_bounded(&path_save, MAX_SMALL_JSON_BYTES) {
            if let Ok(mut root) = serde_json::from_str::<Value>(&raw) {
                let target = if root.get("claudeAiOauth").is_some_and(|v| v.is_object()) {
                    root.get_mut("claudeAiOauth").and_then(|v| v.as_object_mut())
                } else {
                    root.as_object_mut()
                };
                if let Some(oauth) = target {
                    let ak = if oauth.contains_key("access_token") && !oauth.contains_key("accessToken") {
                        "access_token"
                    } else {
                        "accessToken"
                    };
                    let rk = if oauth.contains_key("refresh_token") && !oauth.contains_key("refreshToken") {
                        "refresh_token"
                    } else {
                        "refreshToken"
                    };
                    let ek = if oauth.contains_key("expires_at") && !oauth.contains_key("expiresAt") {
                        "expires_at"
                    } else {
                        "expiresAt"
                    };
                    let cur_acc = oauth.get(ak).and_then(|v| v.as_str()).unwrap_or("");
                    let cur_ref = oauth.get(rk).and_then(|v| v.as_str()).unwrap_or("");
                    if cur_acc == prev_acc_s && cur_ref == prev_ref_s {
                        oauth.insert(ak.into(), Value::String(new_acc_s));
                        if let Some(nr) = new_ref_s {
                            oauth.insert(rk.into(), Value::String(nr));
                        }
                        if let Some(secs) = expires_in.filter(|&s| s > 0) {
                            let exp_ms =
                                (Utc::now() + chrono::Duration::seconds(secs)).timestamp_millis();
                            oauth.insert(ek.into(), Value::Number(exp_ms.into()));
                        }
                        if let Ok(bytes) = serde_json::to_vec_pretty(&root) {
                            let _ = atomic_write_unlocked(&path_save, &bytes);
                        }
                    }
                }
            }
        }
    })
    .await;
    Some((new_access, new_refresh))
}

fn parse_reset_cards_from_usage(root: &Value) -> Option<CodexResetCards> {
    let rc = root.get("rate_limit_reset_credits")?;
    let avail = rc
        .get("available_count")
        .or_else(|| rc.get("availableCount"))
        .and_then(|v| v.as_i64())?
        .clamp(0, i32::MAX as i64) as i32;
    let next_expiry = parse_ts(
        rc.get("next_expiry")
            .or_else(|| rc.get("nextExpiry"))
            .or_else(|| rc.get("expires_at")),
    );
    Some(CodexResetCards {
        available_count: avail,
        applicable_count: rc
            .get("applicable_count")
            .and_then(|v| v.as_i64())
            .map(|n| n.clamp(0, i32::MAX as i64) as i32),
        next_expiry,
    })
}

/// Optional bounded lookup of Codex reset credit batches (5s timeout, 32 KiB max body).
async fn fetch_codex_reset_credits_detail(client: &Client, cred: &CodexCred) -> Option<CodexResetCards> {
    let mut req = client
        .get("https://chatgpt.com/backend-api/wham/rate-limit-reset-credits")
        .timeout(Duration::from_secs(5))
        .header("Authorization", format!("Bearer {}", cred.access_token))
        .header("Accept", "application/json")
        .header("User-Agent", "codex-cli");
    if let Some(aid) = &cred.account_id {
        req = req.header("ChatGPT-Account-Id", aid);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_bytes_bounded(resp, 32 * 1024).await?;
    let body: Value = serde_json::from_slice(&bytes).ok()?;
    let avail = body
        .get("available_count")
        .or_else(|| body.get("availableCount"))
        .and_then(|v| v.as_i64())
        .map(|n| n.clamp(0, i32::MAX as i64) as i32)?;
    let mut next_expiry: Option<DateTime<Utc>> = None;
    let mut applicable = 0i32;
    if let Some(batches) = body
        .get("batches")
        .or_else(|| body.get("credits"))
        .and_then(|v| v.as_array())
    {
        for b in batches {
            if b.get("redeemed_at").is_some_and(|v| !v.is_null()) {
                continue;
            }
            if let Some(st) = b.get("status").and_then(|v| v.as_str()) {
                if !st.eq_ignore_ascii_case("available") && !st.eq_ignore_ascii_case("active") {
                    continue;
                }
            }
            let rem = b
                .get("remaining_count")
                .or_else(|| b.get("available_count"))
                .or_else(|| b.get("count"))
                .and_then(|v| v.as_i64())
                .unwrap_or(1)
                .clamp(0, i32::MAX as i64) as i32;
            if rem <= 0 {
                continue;
            }
            if let Some(exp) = parse_ts(b.get("expires_at").or_else(|| b.get("expiresAt"))) {
                next_expiry = Some(next_expiry.map_or(exp, |cur| cur.min(exp)));
            }
            let reset_type = b
                .get("reset_type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let covers_main = b
                .get("applicable")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    reset_type.is_empty()
                        || reset_type == "full"
                        || reset_type.contains("codex_rate_limits")
                });
            if covers_main {
                applicable = applicable.saturating_add(rem);
            }
        }
    }
    Some(CodexResetCards {
        available_count: avail,
        applicable_count: (applicable > 0).then_some(applicable),
        next_expiry,
    })
}

fn parse_codex_window(w: &Value) -> Option<QuotaWindow> {
    let secs = w
        .get("limit_window_seconds")
        .and_then(|v| v.as_f64())
        .or_else(|| w.get("window_minutes").and_then(|v| v.as_f64()).map(|m| m * 60.0))
        .unwrap_or(0.0)
        .round() as i64;
    let used = w
        .get("remaining_percent")
        .or_else(|| w.get("remaining_percentage"))
        .and_then(|v| v.as_f64())
        .map(|r| (100.0 - r).clamp(0.0, 100.0))
        .or_else(|| {
            w.get("used_percent")
                .or_else(|| w.get("used_percentage"))
                .and_then(|v| v.as_f64())
                .map(|u| u.clamp(0.0, 100.0))
        })
        .or_else(|| {
            w.get("utilization")
                .and_then(|v| v.as_f64())
                .map(|u| (if u <= 1.0 { u * 100.0 } else { u }).clamp(0.0, 100.0))
        });
    let resets_at = parse_ts(w.get("reset_at").or_else(|| w.get("resets_at")));
    if secs <= 0 && used.is_none() && resets_at.is_none() {
        return None;
    }
    let label = match secs {
        18_000 => "5h".into(),
        604_800 => "7d".into(),
        2_592_000 => "30d".into(),
        s if s > 0 && s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s > 0 && s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s > 0 && s % 60 == 0 => format!("{}m", s / 60),
        _ => "other".into(),
    };
    Some(QuotaWindow::new(label, used, resets_at, secs))
}

fn parse_cached_card(item: &Value) -> Option<QuotaCard> {
    let key = item.get("key")?.as_str()?.to_string();
    let provider = match item.get("provider") {
        Some(Value::String(s)) => s.to_ascii_lowercase(),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(0) => "claude".into(),
            Some(1) => "codex".into(),
            _ => "other".into(),
        },
        _ => "codex".into(),
    };
    let label = item
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("Account")
        .to_string();
    let badge = item.get("badge").and_then(|v| v.as_str()).map(|s| s.to_string());
    let accent = item
        .get("accent")
        .and_then(|v| v.as_str())
        .unwrap_or("#10a37f")
        .to_string();
    let active = item.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
    let selector = item
        .get("selector")
        .or_else(|| item.get("codexAccountSelector"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let windows: Vec<QuotaWindow> = item
        .get("windows")
        .and_then(|w| w.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|w| {
                    let lbl = w.get("label")?.as_str()?.to_string();
                    let used = w.get("usedPercent").and_then(|v| v.as_f64());
                    let resets = parse_ts(w.get("resetsAt"));
                    let dur = w
                        .get("durationSeconds")
                        .and_then(|v| v.as_i64())
                        .unwrap_or_else(|| match lbl.as_str() {
                            "5h" => 18_000,
                            "7d" | "1w" => 604_800,
                            _ => 0,
                        });
                    Some(QuotaWindow {
                        label: lbl,
                        used_percent: used,
                        resets_at: resets,
                        duration_seconds: dur,
                        unlimited: w.get("unlimited").and_then(|v| v.as_bool()).unwrap_or(false),
                        previous_reset: w.get("previousReset").and_then(|v|serde_json::from_value(v.clone()).ok()),
                        pace_hint: None,
                        pace: None,
                        token_estimate: w.get("tokenEstimate").and_then(|v| serde_json::from_value(v.clone()).ok()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let reset_cards = item.get("resetCards").and_then(|v| {
        serde_json::from_value::<CodexResetCards>(v.clone()).ok().or_else(|| {
            let count = i32::try_from(crate::scanner::json_i64(v, "count")?).ok()?;
            Some(CodexResetCards {
                available_count: count,
                applicable_count: crate::scanner::json_i64(v,"applicableCount").and_then(|n|i32::try_from(n).ok()),
                next_expiry: parse_ts(v.get("nextExpiry")),
            })
        })
    });
    Some(QuotaCard {
        key,
        provider,
        label,
        badge,
        accent,
        active,
        account_hint: item.get("accountHint").and_then(|v| v.as_str()).map(|s| s.to_string()),
        selector,
        identity_hash: item
            .get("identityHash")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        source: "cache".into(),
        windows,
        balance_text: item.get("balanceText").and_then(|v| v.as_str()).map(|s| s.to_string()),
        credits_balance: item.get("creditsBalance").and_then(credit_amount)
            .or_else(||item.pointer("/credits/balance").and_then(credit_amount)),
        subscription_active_until: subscription_until(item),
        benefits: item.get("benefits").and_then(|v|serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(||QuotaBenefits::from_usage(item)),
        reset_cards,
        account_today_tokens: item.get("accountTodayTokens").and_then(|v| v.as_i64()).filter(|&n| n >= 0),
        account_today_date: item.get("accountTodayDate").and_then(|v| v.as_str()).map(String::from),
        account_today_source: item.get("accountTodaySource").and_then(|v| v.as_str()).map(String::from),
        account_lifetime_tokens: item.get("accountLifetimeTokens").and_then(|v| v.as_i64()).filter(|&n| n >= 0),
        captured_at: parse_ts(item.get("capturedAt")),
        attempted_at: parse_ts(item.get("attemptedAt")),
        error: None,
    })
}

fn build_cockpit_cache_card(
    key: String,
    provider: &str,
    accent: &str,
    acc: &accounts::CockpitSavedAccount,
    now: DateTime<Utc>,
) -> QuotaCard {
    let usable = accounts::has_usable_cockpit_windows(acc, now);
    let windows: Vec<QuotaWindow> = if usable {
        let sample_ref = acc.sampled_at.unwrap_or(now);
        acc.windows
            .iter()
            .map(|w| {
                let expired = w.resets_at.is_some_and(|r| r <= now);
                let duration_seconds = if w.duration_seconds > 0 {
                    w.duration_seconds
                } else {
                    infer_window_duration_for(provider, &w.label, w.resets_at, sample_ref)
                };
                let mut qw = QuotaWindow::new(
                    w.label.clone(),
                    if expired { Some(0.0) } else { w.used_percent },
                    if expired { None } else { w.resets_at },
                    duration_seconds,
                );
                qw.unlimited = w.unlimited;
                qw
            })
            .collect()
    } else {
        Vec::new()
    };
    let error = if usable {
        None
    } else {
        match acc.quota_status.as_str() {
            "" | "available" => {
                if acc
                    .sampled_at
                    .is_some_and(|s| (now - s) > chrono::Duration::days(7))
                {
                    Some("stale".into())
                } else {
                    Some("unavailable".into())
                }
            }
            other => Some(other.to_string()),
        }
    };
    let mut c = QuotaCard::new_base(key, provider, acc.label.clone(), accent, "cockpit-cache");
    c.badge = acc.plan.clone();
    c.account_hint = Some(acc.label.clone());
    c.identity_hash = acc.identity_hash.clone();
    c.windows = windows;
    c.subscription_active_until = acc.subscription_active_until;
    c.captured_at = acc.sampled_at;
    c.attempted_at = acc.sampled_at;
    c.error = error;
    c
}

fn provider_accent(provider: &str) -> &'static str {
    match provider {
        "antigravity" => "#739df5",
        "copilot" => "#a78bfa",
        "grok" => "#94c5ff",
        "cursor" => "#5eead4",
        _ => "#739df5",
    }
}

fn error_vault_card(
    acc: &accounts::ImportedProviderAccount,
    err: &str,
    now: DateTime<Utc>,
) -> QuotaCard {
    let label = acc.masked_label();
    let mut c = QuotaCard::new_base(
        acc.account_id.clone(),
        acc.provider.clone(),
        label.clone(),
        provider_accent(&acc.provider),
        if acc.provider == "antigravity" {
            "agy-vault"
        } else {
            "vault"
        },
    );
    c.badge = acc.plan.clone();
    c.account_hint = Some(label);
    c.selector = Some(acc.account_id.clone());
    c.identity_hash = acc.identity_hash();
    c.subscription_active_until = acc.subscription_active_until;
    c.attempted_at = Some(now);
    c.error = Some(err.to_string());
    c
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for attempt in 0..4 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(25 * (attempt + 1)));
            }
        }
    }
}

fn scrub_and_remove_file(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let len = (meta.len() as usize).min(64 * 1024);
        if len > 0 {
            let _ = fs::write(path, vec![0u8; len]);
        }
    }
    let _ = fs::remove_file(path);
}

fn build_agy_isolated_token_files(
    root: &Path,
    acc: &accounts::ImportedProviderAccount,
) -> std::io::Result<PathBuf> {
    let cli_dir = root.join(".gemini").join("antigravity-cli");
    fs::create_dir_all(&cli_dir)?;
    fs::create_dir_all(root.join("AppData").join("Roaming"))?;
    fs::create_dir_all(root.join("AppData").join("Local"))?;
    let is_unified = acc
        .oauth_client_key
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case("antigravity_unified") || k.eq_ignore_ascii_case("unified"));
    let exp_iso = acc
        .expires_at
        .map(|t| t.to_rfc3339())
        .unwrap_or_default();
    let mut tok_obj = serde_json::json!({
        "token": {
            "access_token": acc.access_token,
            "token_type": acc.token_type.as_deref().unwrap_or("Bearer"),
            "refresh_token": acc.refresh_token,
            "expiry": exp_iso,
            "expires_in": 3599,
        },
        "auth_method": "consumer",
        "id_token_email": acc.email.as_deref().unwrap_or(""),
    });
    let token_path = if is_unified {
        if let Some(map) = tok_obj.as_object_mut() {
            map.insert("unified".into(), Value::Bool(true));
        }
        fs::write(cli_dir.join("antigravity-oauth-token-unified-session"), "1")?;
        cli_dir.join("antigravity-oauth-token-unified")
    } else {
        cli_dir.join("antigravity-oauth-token")
    };
    let bytes = crate::dpapi::ZeroizingBytes::new(
        serde_json::to_vec(&tok_obj).map_err(std::io::Error::other)?,
    );
    fs::write(&token_path, &*bytes)?;
    Ok(token_path)
}

async fn run_command_output_bounded(
    cmd: &mut tokio::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    use tokio::io::AsyncReadExt;
    const MAX_CLI_PIPE_BYTES: u64 = 2 * 1024 * 1024;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000)
        .spawn()
        .ok()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let read_capped = |pipe: Option<tokio::process::ChildStdout>| async move {
        let mut buf = Vec::new();
        if let Some(s) = pipe {
            let _ = s.take(MAX_CLI_PIPE_BYTES).read_to_end(&mut buf).await;
        }
        buf
    };
    let read_err_capped = |pipe: Option<tokio::process::ChildStderr>| async move {
        let mut buf = Vec::new();
        if let Some(s) = pipe {
            let _ = s.take(MAX_CLI_PIPE_BYTES).read_to_end(&mut buf).await;
        }
        buf
    };
    match tokio::time::timeout(timeout, async {
        let (status, stdout, stderr) =
            tokio::join!(child.wait(), read_capped(stdout_pipe), read_err_capped(stderr_pipe));
        status.ok().map(|s| std::process::Output {
            status: s,
            stdout,
            stderr,
        })
    })
    .await
    {
        Ok(res) => res,
        Err(_) => {
            // Explicitly kill and await termination so Windows releases `current_dir` handles
            // before temporary credential directories are cleaned up.
            let _ = child.kill().await;
            None
        }
    }
}

async fn fetch_single_imported_antigravity(
    paths: &AppPaths,
    acc: &accounts::ImportedProviderAccount,
    now: DateTime<Utc>,
) -> QuotaCard {
    let Some(exe) = find_agy_executable() else {
        return error_vault_card(acc, "agy_cli_unavailable", now);
    };
    let _async_guard = oauth_refresh_lock(&format!("vault-agy:{}", acc.account_id))
        .lock_owned()
        .await;

    // Reload freshest stored token inside the per-account lock so concurrent refreshes never
    // re-stage a stale pre-rotation refresh token.
    let paths_reload = paths.clone();
    let aid_reload = acc.account_id.clone();
    let live_acc = tokio::task::spawn_blocking(move || {
        accounts::read_imported_provider_accounts(&paths_reload)
            .ok()
            .and_then(|mut m| m.remove(&aid_reload))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| acc.clone());

    let tmp_dir = std::env::temp_dir()
        .join(format!("ztb-agy-quota-{}", uuid::Uuid::new_v4().simple()));
    let _guard = TempDirGuard(tmp_dir.clone());
    let tmp_stage = tmp_dir.clone();
    let acc_stage = live_acc.clone();
    let Ok(Ok(token_path)) =
        tokio::task::spawn_blocking(move || build_agy_isolated_token_files(&tmp_stage, &acc_stage))
            .await
    else {
        return error_vault_card(&live_acc, "token_stage_failed", now);
    };

    let mut cmd = tokio::process::Command::new(exe);
    crate::env_hygiene::configure_agy_cli_command(&mut cmd);
    for (k, _) in std::env::vars() {
        if k.to_ascii_uppercase().starts_with("GEMINI_") {
            cmd.env_remove(&k);
        }
    }
    cmd.args(["usage", "--json"])
        .current_dir(&tmp_dir)
        .env("USERPROFILE", &tmp_dir)
        .env("HOME", &tmp_dir)
        .env("APPDATA", tmp_dir.join("AppData").join("Roaming"))
        .env("LOCALAPPDATA", tmp_dir.join("AppData").join("Local"))
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");

    let output = run_command_output_bounded(&mut cmd, Duration::from_secs(20)).await;

    // Persist any access/refresh token rotated by `agy.exe` back into our own DPAPI vault,
    // and immediately scrub the staged plaintext token file from `%TEMP%`.
    let tok_after = token_path.clone();
    let paths_rot = paths.clone();
    let aid_rot = live_acc.account_id.clone();
    let prev_at = live_acc.access_token.clone();
    let prev_rt = live_acc.refresh_token.clone();
    let allow_persist = !oauth_refresh_disabled();
    let _ = tokio::task::spawn_blocking(move || {
        if allow_persist
            && let Ok(raw_after) = read_file_to_string_bounded(&tok_after, MAX_SMALL_JSON_BYTES)
            && let Ok(val_after) = serde_json::from_str::<Value>(&raw_after)
        {
            let inner = val_after.get("token").unwrap_or(&val_after);
            let next_at = inner
                .get("access_token")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let next_rt = inner
                .get("refresh_token")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let next_exp = parse_ts(inner.get("expiry"));
            if let Some(nat) = next_at
                && (nat != prev_at || next_rt.is_some_and(|r| r != prev_rt))
            {
                accounts::save_provider_token_rotation(
                    &paths_rot,
                    &aid_rot,
                    &prev_at,
                    &prev_rt,
                    nat,
                    next_rt,
                    next_exp,
                );
            }
        }
        scrub_and_remove_file(&tok_after);
    })
    .await;

    let Some(out) = output else {
        return error_vault_card(&live_acc, "timeout", now);
    };
    if !out.status.success() {
        let stderr_l = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
        let err_tag = if stderr_l.contains("sign in") || stderr_l.contains("not logged") {
            "auth_required"
        } else if stderr_l.contains("eligibility") {
            "ineligible"
        } else {
            "unavailable"
        };
        return error_vault_card(&live_acc, err_tag, now);
    }
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let val_opt = parse_agy_cli_json(&stdout_str);
    let windows = match &val_opt {
        Some(v) => parse_agy_usage_windows_at(v, now),
        None => parse_agy_usage_text_fallback(&stdout_str),
    };
    if windows.is_empty() {
        return error_vault_card(&live_acc, "unavailable", now);
    }
    let badge = live_acc.plan.clone().or_else(|| {
        val_opt.as_ref().and_then(|v| {
            find_string_recursive(v, &["tier", "plan", "planName", "subscription_tier"])
        })
    });
    let label = live_acc.masked_label();
    let mut c = QuotaCard::new_base(
        live_acc.account_id.clone(),
        "antigravity",
        label.clone(),
        "#739df5",
        "agy-vault",
    );
    c.badge = badge;
    c.account_hint = Some(label);
    c.selector = Some(live_acc.account_id.clone());
    c.identity_hash = live_acc.identity_hash();
    c.windows = windows;
    c.subscription_active_until = live_acc.subscription_active_until.or_else(|| {
        val_opt.as_ref().and_then(|v| {
            subscription_until(v)
                .or_else(|| v.pointer("/command/data").and_then(subscription_until))
        })
    });
    c.benefits = val_opt
        .as_ref()
        .map(|v| QuotaBenefits::from_usage(v.pointer("/command/data").unwrap_or(v)))
        .unwrap_or_default();
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    c
}

#[allow(clippy::too_many_arguments)]
async fn fetch_copilot_with_token(
    client: &Client,
    card_key: &str,
    token: &str,
    fallback_login: Option<&str>,
    fallback_plan: Option<&str>,
    source: &str,
    active: bool,
    now: DateTime<Utc>,
) -> Result<QuotaCard, String> {
    let resp = client
        .get("https://api.github.com/copilot_internal/user")
        .header("Authorization", format!("token {token}"))
        .header("Accept", "application/json")
        .header("Editor-Version", "vscode/1.99.0")
        .header("User-Agent", "GithubCopilot/1.250.0")
        .send()
        .await
        .map_err(|_| "network_error".to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES)
        .await
        .ok_or_else(|| "invalid_response".to_string())?;
    let plan = body
        .get("copilot_plan")
        .or_else(|| body.get("access_type_sku"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| fallback_plan.map(String::from));
    let reset = parse_ts(
        body.get("quota_reset_date_utc")
            .or_else(|| body.get("quota_reset_date"))
            .or_else(|| body.get("limited_user_reset_date")),
    );
    let mut windows = Vec::new();
    if let Some(snaps) = body.get("quota_snapshots").and_then(|v| v.as_object()) {
        for (k, lbl) in [
            ("premium_interactions", "Premium"),
            ("chat", "Chat"),
            ("completions", "Completions"),
        ] {
            if let Some(q) = snaps.get(k) {
                let unlimited = q.get("unlimited").and_then(|v| v.as_bool()).unwrap_or(false);
                if !unlimited && q.get("entitlement").and_then(|v| v.as_f64()) == Some(0.0) {
                    continue;
                }
                let rem = q
                    .get("percent_remaining")
                    .or_else(|| q.get("remainingPercent"))
                    .and_then(|v| v.as_f64());
                let mut qw = QuotaWindow::new(
                    lbl,
                    if unlimited {
                        None
                    } else {
                        rem.map(|r| (100.0 - r).clamp(0.0, 100.0))
                    },
                    reset,
                    30 * 86_400,
                );
                qw.unlimited = unlimited;
                windows.push(qw);
            }
        }
    }
    if windows.is_empty() {
        return Err("unavailable".into());
    }
    let login = body
        .get("login")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| fallback_login.map(String::from));
    let display_hint = login.as_deref().map(|s| {
        if s.contains('@') {
            mask_email(s)
        } else {
            s.to_string()
        }
    });
    let mut c = QuotaCard::new_base(
        card_key,
        "copilot",
        display_hint.clone().unwrap_or_else(|| "Copilot".into()),
        "#a78bfa",
        source,
    );
    c.badge = plan;
    c.active = active;
    c.account_hint = display_hint;
    c.selector = Some(card_key.into());
    c.identity_hash = hash_usage_identity(login.as_deref());
    c.windows = windows;
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    Ok(c)
}

async fn fetch_single_imported_copilot(
    client: &Client,
    acc: &accounts::ImportedProviderAccount,
    now: DateTime<Utc>,
) -> QuotaCard {
    match fetch_copilot_with_token(
        client,
        &acc.account_id,
        &acc.access_token,
        acc.login.as_deref().or(acc.email.as_deref()),
        acc.plan.as_deref(),
        "vault",
        false,
        now,
    )
    .await
    {
        Ok(mut c) => {
            if c.identity_hash.is_none() {
                c.identity_hash = acc.identity_hash();
            }
            c
        }
        Err(e) => error_vault_card(acc, &e, now),
    }
}

fn is_allowed_grok_token_endpoint(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    host == "x.ai"
        || host.ends_with(".x.ai")
        || host == "grok.com"
        || host.ends_with(".grok.com")
}

async fn fetch_single_imported_grok(
    client: &Client,
    paths: &AppPaths,
    acc: &accounts::ImportedProviderAccount,
    now: DateTime<Utc>,
) -> QuotaCard {
    let mut token = acc.access_token.clone();
    let send_billing = |bearer: &str| {
        client
            .get("https://cli-chat-proxy.grok.com/v1/billing?format=credits")
            .header("Authorization", format!("Bearer {bearer}"))
            .header("Accept", "application/json")
            .header("x-xai-token-auth", "xai-grok-cli")
            .send()
    };
    let mut resp_res = send_billing(&token).await;
    if let Ok(r) = &resp_res
        && r.status().as_u16() == 401
        && !acc.refresh_token.is_empty()
        && !paths.isolated_data_root
        && !oauth_refresh_disabled()
    {
        let _async_guard = oauth_refresh_lock(&format!("vault-grok:{}", acc.account_id))
            .lock_owned()
            .await;
        // Adopt already-rotated token from disk if a peer task/process refreshed first.
        let paths_chk = paths.clone();
        let aid_chk = acc.account_id.clone();
        let prev_at = acc.access_token.clone();
        let prev_rt = acc.refresh_token.clone();
        let adopted = tokio::task::spawn_blocking(move || {
            let disk = accounts::read_imported_provider_accounts(&paths_chk)
                .ok()?
                .remove(&aid_chk)?;
            if !disk.access_token.is_empty()
                && (disk.access_token != prev_at || disk.refresh_token != prev_rt)
            {
                Some(disk.access_token)
            } else {
                None
            }
        })
        .await
        .ok()
        .flatten();
        if let Some(new_at) = adopted {
            token = new_at;
            resp_res = send_billing(&token).await;
        } else {
            let endpoint = acc
                .token_endpoint
                .as_deref()
                .filter(|s| is_allowed_grok_token_endpoint(s))
                .unwrap_or("https://auth.x.ai/oauth2/token");
            let mut form: Vec<(&str, &str)> = vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", acc.refresh_token.as_str()),
            ];
            if let Some(cid) = acc.client_id.as_deref().filter(|s| !s.is_empty()) {
                form.push(("client_id", cid));
            }
            if let Ok(rr) = client
                .post(endpoint)
                .header("Accept", "application/json")
                .form(&form)
                .send()
                .await
                && rr.status().is_success()
                && let Some(body) = read_json_bounded(rr, MAX_PROVIDER_JSON_BYTES).await
                && let Some(new_at) = body
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let new_rt = body
                    .get("refresh_token")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let new_exp = body
                    .get("expires_in")
                    .and_then(|v| v.as_i64())
                    .filter(|&s| s > 0)
                    .map(|s| now + chrono::Duration::seconds(s));
                let paths_c = paths.clone();
                let aid = acc.account_id.clone();
                let prev_at = acc.access_token.clone();
                let prev_rt = acc.refresh_token.clone();
                let nat_s = new_at.to_string();
                let nrt_s = new_rt.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    accounts::save_provider_token_rotation(
                        &paths_c,
                        &aid,
                        &prev_at,
                        &prev_rt,
                        &nat_s,
                        nrt_s.as_deref(),
                        new_exp,
                    );
                })
                .await;
                token = new_at.to_string();
                resp_res = send_billing(&token).await;
            }
        }
    }
    match resp_res {
        Ok(resp) if resp.status().is_success() => {
            if let Some(body) = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await
                && let Some(mut card) = parse_grok_billing_card(
                    &body,
                    acc.email.clone(),
                    acc.plan.clone(),
                    now,
                )
            {
                card.key = acc.account_id.clone();
                card.label = acc.masked_label();
                card.active = false;
                card.account_hint = Some(acc.masked_label());
                card.selector = Some(acc.account_id.clone());
                card.identity_hash = acc.identity_hash();
                card.source = "vault".into();
                if card.subscription_active_until.is_none() {
                    card.subscription_active_until = acc.subscription_active_until;
                }
                return card;
            }
            error_vault_card(acc, "unavailable", now)
        }
        Ok(resp) => error_vault_card(acc, &format!("HTTP {}", resp.status().as_u16()), now),
        Err(_) => error_vault_card(acc, "network_error", now),
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_cursor_with_token(
    client: &Client,
    card_key: &str,
    token: &str,
    email: Option<&str>,
    fallback_plan: Option<&str>,
    source: &str,
    active: bool,
    now: DateTime<Utc>,
) -> Result<QuotaCard, String> {
    let resp = client
        .get("https://cursor.com/api/usage-summary")
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| "network_error".to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES)
        .await
        .ok_or_else(|| "invalid_response".to_string())?;
    let used_pct = body
        .get("individualUsage")
        .and_then(|u| u.get("plan"))
        .and_then(|p| p.get("totalPercentUsed"))
        .or_else(|| body.get("plan").and_then(|p| p.get("usedPercent")))
        .and_then(|v| v.as_f64())
        .map(|x| x.clamp(0.0, 100.0));
    let reset = parse_ts(
        body.get("billingCycleEnd")
            .or_else(|| body.get("plan").and_then(|p| p.get("resetDate"))),
    );
    let plan = body
        .get("membershipType")
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| fallback_plan.map(String::from));
    let hint = email.map(mask_email);
    let mut c = QuotaCard::new_base(
        card_key,
        "cursor",
        hint.clone().unwrap_or_else(|| "Cursor".into()),
        "#5eead4",
        source,
    );
    c.badge = plan;
    c.active = active;
    c.account_hint = hint;
    c.selector = Some(card_key.into());
    c.identity_hash = hash_usage_identity(email);
    c.windows = vec![QuotaWindow::new("Plan", used_pct, reset, 30 * 86_400)];
    c.subscription_active_until = subscription_until(&body);
    c.benefits = QuotaBenefits::from_usage(&body);
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    Ok(c)
}

async fn fetch_single_imported_cursor(
    client: &Client,
    acc: &accounts::ImportedProviderAccount,
    now: DateTime<Utc>,
) -> QuotaCard {
    match fetch_cursor_with_token(
        client,
        &acc.account_id,
        &acc.access_token,
        acc.email.as_deref(),
        acc.plan.as_deref(),
        "vault",
        false,
        now,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => error_vault_card(acc, &e, now),
    }
}

fn merge_cockpit_cards(
    cards: &mut Vec<QuotaCard>,
    saved: Option<&accounts::CockpitSavedAccounts>,
    vault_providers: &HashSet<String>,
    now: DateTime<Utc>,
) {
    let Some(saved) = saved else { return };
    // `cockpit-accounts.json` is authoritative only for legacy fallback when a provider has not
    // yet been imported into ZGSTokenBar's own `provider-accounts.v1.dpapi` vault.
    cards.retain(|c| c.source != "cockpit-cache");

    for group in &saved.platforms {
        let (provider, accent) = match group.id.as_str() {
            "antigravity" | "antigravity_ide" => ("antigravity", "#739df5"),
            "github-copilot" => ("copilot", "#a78bfa"),
            "grok" => ("grok", "#94c5ff"),
            "cursor" => ("cursor", "#5eead4"),
            _ => continue,
        };
        if vault_providers.contains(provider) {
            continue;
        }
        for acc in &group.accounts {
            let key = format!("cockpit:{provider}:{}", acc.id);
            let acc_norm_id = acc
                .identity_hash
                .as_deref()
                .and_then(crate::paths::normalize_identity_hash);
            if let Some(card) = cards.iter_mut().find(|c| {
                c.key == key
                    || (c.provider == provider
                        && acc_norm_id.is_some()
                        && c.identity_hash
                            .as_deref()
                            .and_then(crate::paths::normalize_identity_hash)
                            == acc_norm_id)
            }) {
                if card.source == "cockpit-cache" {
                    let next_card =
                        build_cockpit_cache_card(key, provider, accent, acc, now);
                    let replace = (card.windows.is_empty() && !next_card.windows.is_empty())
                        || (next_card.captured_at > card.captured_at
                            && (!next_card.windows.is_empty() || card.windows.is_empty()));
                    if replace {
                        *card = next_card;
                    }
                    continue;
                }
                // Preserve live local readings (`antigravity.local`, `grok`, `copilot`) while
                // supplementing missing plan badge, masked email hint, and subscription end.
                if card.badge.is_none() && acc.plan.is_some() {
                    card.badge = acc.plan.clone();
                }
                if card.account_hint.is_none() && !acc.label.is_empty() {
                    card.account_hint = Some(acc.label.clone());
                }
                if card.subscription_active_until.is_none()
                    && acc.subscription_active_until.is_some_and(|t| t > now)
                {
                    card.subscription_active_until = acc.subscription_active_until;
                }
                continue;
            }
            cards.push(build_cockpit_cache_card(key, provider, accent, acc, now));
        }
    }
}

#[cfg(test)]
fn parse_agy_usage_windows(val: &Value) -> Vec<QuotaWindow> {
    parse_agy_usage_windows_at(val, Utc::now())
}

fn parse_agy_usage_windows_at(val: &Value, now: DateTime<Utc>) -> Vec<QuotaWindow> {
    let mut out = Vec::new();
    // 1) Official agy CLI v2 format: `command.data.groups[].buckets[]` (`window`, `remaining_fraction`, `reset_time`)
    let groups = val
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .or_else(|| val.get("data").and_then(|d| d.get("groups")))
        .or_else(|| val.get("groups"))
        .and_then(|v| v.as_array());
    if let Some(grp_arr) = groups {
        for grp in grp_arr {
            let gname = grp
                .get("displayName")
                .or_else(|| grp.get("display_name"))
                .or_else(|| grp.get("label"))
                .or_else(|| grp.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("Group");
            if let Some(buckets) = grp.get("buckets").and_then(|b| b.as_array()) {
                for b in buckets {
                    let wname = b
                        .get("window")
                        .or_else(|| b.get("label"))
                        .or_else(|| b.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let rem_pct = b
                        .get("remaining_fraction")
                        .or_else(|| b.get("remainingFraction"))
                        .and_then(|v| v.as_f64())
                        .map(|f| if f <= 1.0 { f * 100.0 } else { f })
                        .or_else(|| {
                            b.get("remaining_percent")
                                .or_else(|| b.get("remainingPercent"))
                                .or_else(|| b.get("percentage"))
                                .and_then(|v| v.as_f64())
                        });
                    let used = rem_pct
                        .map(|r| (100.0 - r).clamp(0.0, 100.0))
                        .or_else(|| {
                            b.get("used_percent")
                                .or_else(|| b.get("usedPercent"))
                                .and_then(|v| v.as_f64())
                                .map(|u| u.clamp(0.0, 100.0))
                        });
                    if used.is_some() {
                        let wlow = wname.to_ascii_lowercase();
                        let short_w = match wlow.as_str() {
                            s if s.contains("5h") || s.contains("5_hour") || s.contains("five") => "5h",
                            s if s.contains("7d") || s.contains("week") || s.contains("1w") => "7d",
                            s if s.contains("30d") || s.contains("month") => "30d",
                            s if s.contains("24h") || s.contains("day") => "1d",
                            other => other,
                        };
                        let label = if short_w.is_empty() {
                            gname.to_string()
                        } else {
                            format!("{gname} · {short_w}")
                        };
                        let resets_at = parse_ts(
                            b.get("reset_time")
                                .or_else(|| b.get("resetTime"))
                                .or_else(|| b.get("resets_at"))
                                .or_else(|| b.get("resetsAt")),
                        );
                        let explicit_dur = b
                            .get("duration_seconds")
                            .or_else(|| b.get("durationSeconds"))
                            .or_else(|| b.get("window_seconds"))
                            .or_else(|| b.get("windowSeconds"))
                            .and_then(|v| v.as_i64())
                            .filter(|&d| d > 0 && d <= 366 * 86_400);
                        let duration_seconds = explicit_dur.unwrap_or_else(|| {
                            infer_window_duration_for("antigravity", &label, resets_at, now)
                        });
                        out.push(QuotaWindow::new(label, used, resets_at, duration_seconds));
                    }
                }
            }
        }
    }
    if !out.is_empty() {
        out.truncate(12);
        return out;
    }

    // 2) Legacy flat `models` / `quotas` / `windows` array
    let arr = val
        .get("models")
        .or_else(|| val.get("quotas"))
        .or_else(|| val.get("windows"))
        .and_then(|v| v.as_array());
    if let Some(items) = arr {
        let mut canonical: [Option<QuotaWindow>; 4] = [None, None, None, None];
        let mut fallback = Vec::new();
        for m in items {
            let raw_name = m.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let name = m
                .get("displayName")
                .or_else(|| m.get("display_name"))
                .or_else(|| m.get("name"))
                .or_else(|| m.get("label"))
                .and_then(|v| v.as_str())
                .unwrap_or("Model");
            let rem = m
                .get("remainingPercent")
                .or_else(|| m.get("percentage"))
                .or_else(|| m.get("remaining"))
                .and_then(|v| v.as_f64())
                .or_else(|| {
                    m.get("remaining_fraction")
                        .and_then(|v| v.as_f64())
                        .map(|f| if f <= 1.0 { f * 100.0 } else { f })
                });
            let used = rem
                .map(|r| (100.0 - r).clamp(0.0, 100.0))
                .or_else(|| m.get("usedPercent").and_then(|v| v.as_f64()));
            if used.is_some() {
                let resets_at = parse_ts(
                    m.get("resetTime")
                        .or_else(|| m.get("reset_time"))
                        .or_else(|| m.get("resetsAt")),
                );
                let canonical_slot = match raw_name {
                    "gemini-weekly" => Some((0, "Gemini · 7d", 7 * 86_400)),
                    "gemini-5h" => Some((1, "Gemini · 5h", 5 * 3600)),
                    "3p-weekly" => Some((2, "Claude/GPT · 7d", 7 * 86_400)),
                    "3p-5h" => Some((3, "Claude/GPT · 5h", 5 * 3600)),
                    _ => None,
                };
                if let Some((idx, label, dur)) = canonical_slot {
                    canonical[idx] = Some(QuotaWindow::new(label, used, resets_at, dur));
                } else {
                    fallback.push(QuotaWindow::new(
                        name,
                        used,
                        resets_at,
                        infer_window_duration_for("antigravity", name, resets_at, now),
                    ));
                }
            }
        }
        let canonical_list: Vec<QuotaWindow> = canonical.into_iter().flatten().collect();
        out = if !canonical_list.is_empty() {
            canonical_list
        } else {
            fallback
        };
    }
    out.truncate(12);
    out
}

fn parse_agy_usage_text_fallback(text: &str) -> Vec<QuotaWindow> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.contains('%') {
            continue;
        }
        if let Some(pct_idx) = trimmed.find('%') {
            let prefix = &trimmed[..pct_idx];
            let num_str: String = prefix
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Ok(pct) = num_str.parse::<f64>() {
                let is_used = trimmed.to_ascii_lowercase().contains("used");
                let used = if is_used {
                    pct.clamp(0.0, 100.0)
                } else {
                    (100.0 - pct).clamp(0.0, 100.0)
                };
                let label = prefix
                    .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ':' || c == ' ')
                    .trim();
                if !label.is_empty() && label.len() <= 48 {
                    out.push(QuotaWindow::new(label, Some(used), None, infer_window_duration_secs(label)));
                }
            }
        }
    }
    out.truncate(8);
    out
}

fn clean_claude_plan(raw: &str) -> String {
    let l = raw.to_ascii_lowercase();
    if l.contains("max_20x") || l.contains("max 20x") || l.contains("20x") {
        "Max 20x".into()
    } else if l.contains("max_5x") || l.contains("max 5x") || l.contains("5x") {
        "Max 5x".into()
    } else if l.contains("max") {
        "Max".into()
    } else if l.contains("pro") {
        "Pro".into()
    } else if l.contains("team") {
        "Team".into()
    } else {
        raw.to_string()
    }
}

fn read_claude_config_email() -> Option<String> {
    let p = user_home().join(".claude.json");
    let raw = read_file_to_string_bounded(&p, MAX_SMALL_JSON_BYTES).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v.get("oauthAccount")
        .and_then(|a| a.get("emailAddress").or_else(|| a.get("email")))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn find_agy_executable() -> Option<PathBuf> {
    let direct = appdata_local().join("agy").join("bin").join("agy.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let home_bin = user_home().join(".agy").join("bin").join("agy.exe");
    if home_bin.is_file() {
        return Some(home_bin);
    }
    find_executable("agy.exe")
}

fn find_grok_executable(grok_dir: &Path) -> Option<PathBuf> {
    let direct = grok_dir.join("bin").join("grok.exe");
    if direct.is_file() {
        return Some(direct);
    }
    find_executable("grok.exe")
}

fn read_grok_cached_plan(grok_dir: &Path) -> Option<String> {
    for name in ["settings_cache.json", "settings.json"] {
        if let Ok(raw) = read_file_to_string_bounded(&grok_dir.join(name), MAX_SMALL_JSON_BYTES) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(p) = find_string_recursive(&v, &["plan", "planName", "tier", "subscriptionTier"]) {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn read_grok_auth_token(auth_path: &Path) -> (Option<String>, Option<String>, Option<String>) {
    if let Ok(raw) = read_file_to_string_bounded(auth_path, MAX_SMALL_JSON_BYTES) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let tok = find_string_recursive(&val, &["key", "access_token", "accessToken", "token"]);
            let rt = find_string_recursive(&val, &["refresh_token", "refreshToken"]);
            let sel = find_string_recursive(&val, &["email", "account", "user"]).or_else(|| {
                val.as_object().and_then(|m| {
                    m.keys()
                        .find(|k| {
                            !matches!(
                                k.as_str(),
                                "key"
                                    | "access_token"
                                    | "accessToken"
                                    | "refresh_token"
                                    | "refreshToken"
                                    | "token"
                                    | "id_token"
                                    | "idToken"
                                    | "expires_at"
                                    | "expiresAt"
                                    | "expires_in"
                                    | "expiresIn"
                                    | "token_type"
                                    | "tokenType"
                                    | "scope"
                                    | "created_at"
                                    | "createdAt"
                                    | "updated_at"
                                    | "updatedAt"
                            )
                        })
                        .cloned()
                })
            });
            if tok.is_some() {
                return (tok, rt, sel);
            }
        }
    }
    let env_tok = std::env::var("GROK_OAUTH_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (env_tok, None, None)
}

async fn refresh_grok_token(
    client: &Client,
    auth_path: &Path,
    prev_tok: &str,
    prev_refresh: &str,
) -> Option<String> {
    let async_key = format!("grok-auth:{}", normalize_cmp(auth_path));
    let _async_guard = oauth_refresh_lock(&async_key).lock_owned().await;

    let path_bg = auth_path.to_path_buf();
    let prev_tok_bg = prev_tok.to_string();
    let prev_ref_bg = prev_refresh.to_string();
    let (_lock, adopted) = tokio::task::spawn_blocking(move || {
        let Ok(lock) = FileLock::acquire(&path_bg, Duration::from_secs(5)) else {
            return None;
        };
        let (disk_tok, disk_rt, _) = read_grok_auth_token(&path_bg);
        let adopted = if let Some(dt) = disk_tok {
            let rt_changed = disk_rt.as_deref().is_some_and(|r| !r.is_empty() && r != prev_ref_bg);
            if dt != prev_tok_bg || rt_changed {
                Some(dt)
            } else {
                None
            }
        } else {
            None
        };
        Some((lock, adopted))
    })
    .await
    .ok()
    .flatten()?;
    if let Some(dt) = adopted {
        return Some(dt);
    }
    let resp = client
        .post("https://auth.x.ai/oauth2/token")
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", prev_refresh),
        ])
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await?;
    let new_tok = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let new_rt = body
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let path_save = auth_path.to_path_buf();
    let prev_tok_s = prev_tok.to_string();
    let new_tok_s = new_tok.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(raw) = read_file_to_string_bounded(&path_save, MAX_SMALL_JSON_BYTES) {
            if let Ok(mut root) = serde_json::from_str::<Value>(&raw) {
                fn patch_obj(v: &mut Value, prev: &str, next: &str, next_rt: Option<&str>) -> bool {
                    if let Some(map) = v.as_object_mut() {
                        for k in ["key", "access_token", "accessToken", "token"] {
                            if map.get(k).and_then(|x| x.as_str()) == Some(prev) {
                                map.insert(k.into(), Value::String(next.to_string()));
                                if let Some(rt) = next_rt {
                                    let rk = if map.contains_key("refreshToken") {
                                        "refreshToken"
                                    } else {
                                        "refresh_token"
                                    };
                                    map.insert(rk.into(), Value::String(rt.to_string()));
                                }
                                return true;
                            }
                        }
                        for val in map.values_mut() {
                            if patch_obj(val, prev, next, next_rt) {
                                return true;
                            }
                        }
                    }
                    false
                }
                if patch_obj(&mut root, &prev_tok_s, &new_tok_s, new_rt.as_deref()) {
                    if let Ok(bytes) = serde_json::to_vec_pretty(&root) {
                        let _ = atomic_write_unlocked(&path_save, &bytes);
                    }
                }
            }
        }
    })
    .await;
    Some(new_tok)
}

fn parse_grok_billing_card(
    body: &Value,
    local_selector: Option<String>,
    fallback_plan: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let root = body
        .get("result")
        .or_else(|| body.get("data"))
        .unwrap_or(body);
    let cfg = root.get("config").unwrap_or(root);
    let period = root.get("currentPeriod").or_else(|| cfg.get("currentPeriod"));

    let used_pct = root
        .get("creditUsagePercent")
        .or_else(|| root.get("weeklyLimitPercent"))
        .or_else(|| root.get("usedPercent"))
        .or_else(|| cfg.get("creditUsagePercent"))
        .or_else(|| period.and_then(|p| p.get("creditUsagePercent")))
        .and_then(|v| v.as_f64())
        .map(|x| x.clamp(0.0, 100.0))
        .or_else(|| {
            // Compute from onDemandUsed / onDemandCap or productUsage if percentage absent
            let used = root.get("onDemandUsed").or_else(|| period.and_then(|p| p.get("onDemandUsed"))).and_then(|v| v.as_f64())?;
            let cap = root.get("onDemandCap").or_else(|| period.and_then(|p| p.get("onDemandCap"))).and_then(|v| v.as_f64()).filter(|&c| c > 0.0)?;
            Some((used / cap * 100.0).clamp(0.0, 100.0))
        });

    let resets_at = parse_ts(
        period
            .and_then(|p| p.get("end").or_else(|| p.get("periodEnd")))
            .or_else(|| cfg.get("billingPeriodEnd"))
            .or_else(|| root.get("billingPeriodEnd"))
            .or_else(|| root.get("periodEnd"))
            .or_else(|| root.get("resetsAt")),
    );
    let prepaid = root
        .get("prepaidBalance")
        .or_else(|| cfg.get("prepaidBalance"))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0);
    let plan = root
        .get("plan")
        .or_else(|| root.get("planName"))
        .or_else(|| cfg.get("plan"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .or(fallback_plan);

    if used_pct.is_none() && prepaid.is_none() {
        return None;
    }
    let mut windows = Vec::new();
    if used_pct.is_some() {
        windows.push(QuotaWindow::new("7d", used_pct, resets_at, 7 * 86_400));
    }
    let mut c = QuotaCard::new_base("grok.local", "grok", "Grok", "#94c5ff", "api");
    c.badge = plan;
    c.active = true;
    c.account_hint = local_selector.as_deref().map(mask_email).or(local_selector.clone());
    c.selector = local_selector
        .as_deref()
        .map(|s| format!("grok.{}", &sha256_hex(s.to_ascii_lowercase().as_bytes())[..10]));
    c.identity_hash = hash_usage_identity(local_selector.as_deref());
    c.windows = windows;
    c.balance_text = prepaid.map(|p| format!("${p:.2}"));
    c.credits_balance = prepaid;
    c.subscription_active_until = subscription_until(root);
    c.benefits = QuotaBenefits::from_usage(root);
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    Some(c)
}

fn read_copilot_oauth_token() -> Option<String> {
    let candidates = [
        appdata_roaming().join("GitHub Copilot").join("hosts.json"),
        appdata_local().join("github-copilot").join("hosts.json"),
        user_home().join(".config").join("github-copilot").join("hosts.json"),
        user_home().join(".config").join("github-copilot").join("apps.json"),
    ];
    for p in candidates {
        if let Ok(raw) = read_file_to_string_bounded(&p, MAX_SMALL_JSON_BYTES) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(tok) = find_string_recursive(&v, &["oauth_token", "token"]) {
                    return Some(tok);
                }
            }
        }
    }
    None
}

fn read_provider_api_key(paths: &AppPaths, provider: &str, env_var: &str) -> Option<String> {
    if let Ok(v) = std::env::var(env_var) {
        if !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    let acc_p = paths
        .data_dir
        .join("providers")
        .join(provider)
        .join("accounts.json");
    if let Ok(raw) = read_file_to_string_bounded(&acc_p, MAX_SMALL_JSON_BYTES) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(k) = find_string_recursive(&v, &["apiKey", "api_key", "key", "token"]) {
                return Some(k);
            }
        }
    }
    if provider == "opencode" {
        let oc_p = user_home()
            .join(".local")
            .join("share")
            .join("opencode")
            .join("auth.json");
        if let Ok(raw) = read_file_to_string_bounded(&oc_p, MAX_SMALL_JSON_BYTES) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(k) = find_string_recursive(&v, &["key", "apiKey", "access_token"]) {
                    return Some(k);
                }
            }
        }
    }
    None
}

fn is_valid_xai_team_id(team_id: &str) -> bool {
    !team_id.is_empty()
        && team_id.len() <= 128
        && team_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn read_xai_credentials(paths: &AppPaths) -> Option<(String, String)> {
    let env_k = std::env::var("XAI_MANAGEMENT_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_t = std::env::var("XAI_TEAM_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_valid_xai_team_id(s));
    if let (Some(k), Some(t)) = (env_k, env_t) {
        return Some((k, t));
    }
    let acc_p = paths.data_dir.join("providers").join("xai").join("accounts.json");
    let raw = read_file_to_string_bounded(&acc_p, MAX_SMALL_JSON_BYTES).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let k = find_string_recursive(&v, &["managementApiKey", "apiKey", "api_key", "key"])?;
    let t = find_string_recursive(&v, &["teamId", "team_id"])
        .filter(|s| is_valid_xai_team_id(s))?;
    Some((k, t))
}

fn resolve_deepseek_api_key(paths: &AppPaths) -> Option<String> {
    // 1) Resolve via $DSH_HOME / ~/.dsh (settings.yaml -> apiKeyEnv -> .credentials.yaml -> .env)
    let dsh_home = std::env::var("DSH_HOME")
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| user_home().join(".dsh"));
    let mut env_name = "DEEPSEEK_API_KEY".to_string();
    if let Ok(settings_yaml) =
        read_file_to_string_bounded(&dsh_home.join("settings.yaml"), MAX_SMALL_JSON_BYTES)
    {
        for line in settings_yaml.lines() {
            if let Some(rest) = line.trim().strip_prefix("apiKeyEnv:") {
                let no_comment = rest.split('#').next().unwrap_or(rest);
                let candidate = no_comment.trim().trim_matches(|c| c == '"' || c == '\'');
                let valid_env = !candidate.is_empty()
                    && candidate
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && candidate
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_');
                if valid_env {
                    env_name = candidate.to_string();
                    break;
                }
            }
        }
    }
    if let Ok(v) = std::env::var(&env_name) {
        if !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    for fname in [".credentials.yaml", ".env"] {
        if let Ok(raw) = read_file_to_string_bounded(&dsh_home.join(fname), MAX_SMALL_JSON_BYTES) {
            for line in raw.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                let sep = if fname.ends_with(".yaml") { ':' } else { '=' };
                if let Some((k, val)) = t.split_once(sep) {
                    let kt = k.trim();
                    if kt == env_name || kt == "DEEPSEEK_API_KEY" || kt == "apiKey" {
                        let cleaned = val.trim().trim_matches(|c| c == '"' || c == '\'');
                        if !cleaned.is_empty() {
                            return Some(cleaned.to_string());
                        }
                    }
                }
            }
        }
    }
    // 2) Fallback to standard env var or ~/.zgstokenbar/providers/deepseek/accounts.json
    read_provider_api_key(paths, "deepseek", "DEEPSEEK_API_KEY")
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn find_string_recursive(val: &Value, keys: &[&str]) -> Option<String> {
    match val {
        Value::Object(map) => {
            for &k in keys {
                if let Some(s) = map.get(k).and_then(|v| v.as_str()) {
                    if !s.trim().is_empty() {
                        return Some(s.trim().to_string());
                    }
                }
            }
            for v in map.values() {
                if let Some(found) = find_string_recursive(v, keys) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Enrich quota windows with recorded `previousReset` from `quota-cache.json` and structured pace forecasts,
/// and sort Codex accounts Pro -> Plus -> Free -> remaining descending.
fn enrich_cards_with_history_and_pace(paths: &AppPaths, cards: &mut [QuotaCard], now: DateTime<Utc>) {
    let reset_history: Map<String, Value> =
        read_file_to_string_bounded(&paths.quota_cache_path(), MAX_STORE_FILE_BYTES)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.get("codexResetHistory").and_then(|h| h.as_object()).cloned())
            .unwrap_or_default();
    let rate_hist = QuotaRateHistory::load(paths);
    let token_tracker = CodexQuotaTokenTracker::load(paths);
    enrich_cards_with_map(cards, &reset_history, Some(&rate_hist), Some(&token_tracker), now);
}

fn enrich_cards_with_map(
    cards: &mut [QuotaCard],
    reset_history: &Map<String, Value>,
    rate_history: Option<&QuotaRateHistory>,
    token_tracker: Option<&CodexQuotaTokenTracker>,
    now: DateTime<Utc>,
) {
    for card in cards.iter_mut() {
        let sel = card.selector.as_deref().unwrap_or(&card.key);
        let cap_ref = card.captured_at.unwrap_or(now);
        for w in &mut card.windows {
            if w.duration_seconds <= 0 {
                w.duration_seconds =
                    infer_window_duration_for(&card.provider, &w.label, w.resets_at, cap_ref);
            }
        }
        let siblings = card.windows.clone();
        for w in &mut card.windows {
            if card.provider == "codex" && w.previous_reset.is_none() {
                let ticks = window_duration_ticks(&w.label, w.duration_seconds);
                let key = strategy::reset_history_key(sel, &w.label, ticks);
                if reset_history
                    .get(&key)
                    .and_then(|v| v["plan"].as_str())
                    .is_none_or(|plan| plan.eq_ignore_ascii_case(card.badge.as_deref().unwrap_or("")))
                {
                    w.previous_reset = lookup_previous_reset(reset_history, sel, &w.label, ticks)
                        .filter(|pr| card.captured_at.is_none_or(|ts| pr.captured_at < ts));
                }
            }
            if card.provider == "codex" {
                if let Some(tracker) = token_tracker {
                    w.token_estimate = tracker.estimate_for(
                        &card.key,
                        card.selector.as_deref(),
                        &w.label,
                        w.duration_seconds,
                        w.resets_at,
                    );
                }
            }
            let samples = rate_history
                .map(|rh| rh.samples_for(&card.key, &w.label))
                .unwrap_or(&[]);
            let pace = compute_pace_info_observed(w, samples, &siblings, card.captured_at, now);
            w.pace_hint = pace.as_ref().map(|p| p.label_zh.clone());
            w.pace = pace;
        }
    }

    // Group Codex Pro -> Plus -> Other -> Free, then highest remaining quota first.
    cards.sort_by(|a, b| {
        let prov_ord = |p: &str| match p {
            "codex" => 0,
            "claude" => 1,
            "antigravity" => 2,
            "grok" => 3,
            "cursor" => 4,
            "copilot" => 5,
            _ => 6,
        };
        let tier_ord = |badge: Option<&str>| match badge.unwrap_or("").to_ascii_lowercase().as_str() {
            s if s.contains("ultra") => 0,
            s if s.contains("pro") || s.contains("max") => 1,
            s if s.contains("plus") => 2,
            s if s.contains("free") => 4,
            _ => 3,
        };
        prov_ord(&a.provider)
            .cmp(&prov_ord(&b.provider))
            .then_with(|| tier_ord(a.badge.as_deref()).cmp(&tier_ord(b.badge.as_deref())))
            .then_with(|| {
                b.primary_remaining("smart")
                    .unwrap_or(-1.0)
                    .total_cmp(&a.primary_remaining("smart").unwrap_or(-1.0))
            })
            .then_with(|| a.key.cmp(&b.key))
    });
}

fn infer_window_duration_secs(label: &str) -> i64 {
    let l = label.to_ascii_lowercase();
    if l.contains("5h") || l.contains("5_hour") || l.contains("five hour") {
        18_000
    } else if l.contains("7d") || l.contains("1w") || l.contains("weekly") {
        604_800
    } else if l.contains("30d") || l.contains("monthly") {
        2_592_000
    } else if l.contains("1d") || l.contains("24h") || l.contains("daily") {
        86_400
    } else {
        0
    }
}

fn infer_window_duration_for(
    provider: &str,
    label: &str,
    resets_at: Option<DateTime<Utc>>,
    reference_time: DateTime<Utc>,
) -> i64 {
    let from_label = infer_window_duration_secs(label);
    if from_label > 0 {
        return from_label;
    }
    match provider {
        "copilot" | "cursor" => 30 * 86_400,
        "antigravity" => {
            let Some(reset) = resets_at else {
                return 0;
            };
            let rem = (reset - reference_time).num_seconds();
            if rem > 0 && rem <= 5 * 3600 + 15 * 60 {
                5 * 3600
            } else if rem > 5 * 3600 + 15 * 60 && rem <= 7 * 86_400 + 3600 {
                7 * 86_400
            } else {
                0
            }
        }
        _ => 0,
    }
}

#[cfg(test)]
fn compute_pace_hint(w: &QuotaWindow, now: DateTime<Utc>) -> Option<String> {
    compute_pace_info_observed(w, &[], &[], None, now).map(|p| p.label_zh)
}

/// Build per-provider account count summary matching `window inspect --json` `dockAccountCounts`.
pub fn dock_account_counts(cards: &[QuotaCard]) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for card in cards {
        let key = match card.provider.as_str() {
            "codex" => "zgstokenbar.provider.codex",
            "claude" => "zgstokenbar.provider.claude",
            "antigravity" => "zgstokenbar.provider.antigravity-local",
            "grok" => "zgstokenbar.provider.grok-local",
            "copilot" => "zgstokenbar.provider.copilot-local",
            "cursor" => "zgstokenbar.provider.cursor-local",
            "opencode" => "zgstokenbar.provider.opencode",
            "xai" => "zgstokenbar.provider.xai",
            "openrouter" => "zgstokenbar.provider.openrouter",
            "deepseek" => "zgstokenbar.provider.deepseek",
            other => other,
        };
        *counts.entry(key.to_string()).or_default() += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    #[test]
    fn subscription_metadata_retains_zero_and_never_treats_a_reset_as_expiry() {
        let until="2027-02-16T07:00:00Z";
        let usage=serde_json::json!({"rate_limit_status":{"credits":{"balance":"0","has_credits":false}},
            "subscriptionActiveUntil":until});
        let (_,_,_,credits,expires)=parse_codex_usage_payload(&usage,None);
        assert_eq!(credits, Some(0.));
        assert_eq!(expires,parse_ts(usage.get("subscriptionActiveUntil")));
        let mut old=serde_json::json!({"key":"c","provider":1,"label":"Codex",
            "credits":{"balance":0,"unlimited":true},"subscription":{"end":until,"kind":"active-until"}});
        old["resetCards"]=serde_json::json!({"count":0,"applicableCount":0});
        let card=parse_cached_card(&old).unwrap();
        assert_eq!(card.reset_cards.as_ref().unwrap().available_count,0);
        assert!(card.benefits.credits_unlimited);
        assert_eq!(card.credits_balance,Some(0.));
        assert_eq!(card.subscription_active_until,expires);
        let stored = serde_json::to_value(&card).unwrap();
        assert_eq!(parse_cached_card(&stored).unwrap().benefits,card.benefits);
        old["subscription"]["kind"]=serde_json::json!("billing");
        let period=parse_cached_card(&old).unwrap();
        assert_eq!(period.subscription_active_until,None);
        assert_eq!(period.benefits.billing_end,expires);
        old["subscription"]["kind"]=serde_json::json!("quota-reset");
        let reset=parse_cached_card(&old).unwrap();
        assert_eq!(reset.subscription_active_until,None);
        assert_eq!(reset.benefits.billing_end,None);
        assert_eq!(subscription_until(&serde_json::json!({"expiresAt":until,"resetsAt":until})),None);
    }

    #[test]
    fn dock_item_id_matches_legacy_cockpit_grok_hash() {
        let card = QuotaCard {
            key: "cockpit:grok:c370b187-aa24-4e6d-9a31-a32992e75d82".into(),
            provider: "grok".into(),
            label: "Grok".into(),
            badge: None,
            accent: "#94c5ff".into(),
            active: true,
            account_hint: None,
            selector: None,
            identity_hash: None,
            source: "cockpit-cache".into(),
            windows: Vec::new(),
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
        };
        assert_eq!(
            card.dock_item_id(),
            "zgstokenbar.provider.grok-local:account:1751cf90c6faf7bf"
        );

        // Verify AGY groups[].buckets[] parser & Grok credits parser
        let agy_json = serde_json::json!({
            "command": {
                "data": {
                    "groups": [{
                        "displayName": "Argon",
                        "buckets": [
                            { "window": "5h", "remaining_fraction": 0.72 },
                            { "window": "7d", "remaining_fraction": 0.88 }
                        ]
                    }]
                }
            }
        });
        let agy_wins = parse_agy_usage_windows(&agy_json);
        assert_eq!(agy_wins.len(), 2);
        assert_eq!(agy_wins[0].label, "Argon · 5h");
        assert!((agy_wins[0].remaining_percent().unwrap() - 72.0).abs() < 0.01);

        let grok_json = serde_json::json!({
            "result": {
                "creditUsagePercent": 38.5,
                "prepaidBalance": 24.5,
                "currentPeriod": { "end": "2026-12-31T00:00:00Z" }
            }
        });
        let grok_card =
            parse_grok_billing_card(&grok_json, Some("u@example.com".into()), Some("SuperGrok".into()), Utc::now())
                .unwrap();
        assert_eq!(grok_card.badge.as_deref(), Some("SuperGrok"));
        assert!((grok_card.windows[0].used_percent.unwrap() - 38.5).abs() < 0.01);
        assert_eq!(grok_card.balance_text.as_deref(), Some("$24.50"));
    }

    #[test]
    fn antigravity_primary_group_and_pace_hint() {
        let now = Utc::now();
        let card = QuotaCard {
            key: "cockpit:antigravity:a1".into(),
            provider: "antigravity".into(),
            label: "AGY".into(),
            badge: Some("Google AI Ultra".into()),
            accent: "#739df5".into(),
            active: true,
            account_hint: None,
            selector: None,
            identity_hash: None,
            source: "cockpit-cache".into(),
            windows: vec![
                QuotaWindow {
                    label: "Gemini Pro".into(),
                    used_percent: Some(20.0),
                    resets_at: Some(now + ChronoDuration::hours(3)),
                    duration_seconds: 18_000,
                    unlimited: false,
                    previous_reset: None,
                    pace_hint: None,
                    pace: None,
                    token_estimate: None,
                },
                QuotaWindow {
                    label: "Claude / GPT".into(),
                    used_percent: Some(70.0),
                    resets_at: Some(now + ChronoDuration::hours(3)),
                    duration_seconds: 18_000,
                    unlimited: false,
                    previous_reset: None,
                    pace_hint: None,
                    pace: None,
                    token_estimate: None,
                },
            ],
            balance_text: None,
            credits_balance: None,
            subscription_active_until: None,
            benefits: Default::default(),
            reset_cards: None,
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            captured_at: Some(now),
            attempted_at: Some(now),
            error: None,
        };
        assert_eq!(card.primary_remaining_for("smart", "Gemini Models"), Some(80.0));
        assert_eq!(card.primary_remaining_for("smart", "Claude/GPT"), Some(30.0));
        // Secondary for Gemini Models must NEVER leak Claude/GPT windows!
        let (p, s) = card.select_primary_and_secondary("7d", "Gemini Models");
        assert_eq!(p.unwrap().label, "Gemini Pro");
        assert!(s.is_none(), "Claude/GPT leaked as secondary: {:?}", s);
        let hint_ok = compute_pace_hint(&card.windows[0], now).unwrap();
        assert!(hint_ok.contains("重置时余"), "unexpected hint: {hint_ok}");
        let hint_deplete = compute_pace_hint(&card.windows[1], now).unwrap();
        assert!(hint_deplete.contains("耗尽"), "unexpected hint: {hint_deplete}");
    }

    #[test]
    fn cockpit_expired_5h_window_resets_to_100_instead_of_vanishing() {
        let now = Utc::now();
        let saved = accounts::CockpitSavedAccounts {
            synced_at: now,
            platforms: vec![accounts::CockpitSavedPlatform {
                id: "antigravity".into(),
                accounts: vec![accounts::CockpitSavedAccount {
                    id: "agy-test-1".into(),
                    label: "u***r@gmail.com".into(),
                    identity_hash: None,
                    name_hash: None,
                    plan: Some("Google AI Ultra".into()),
                    subscription_active_until: Some(now+ChronoDuration::days(16)),
                    quota_status: "available".into(),
                    sampled_at: Some(now - ChronoDuration::hours(2)),
                    windows: vec![
                        accounts::CockpitSavedWindow {
                            id: "Gemini · 7d".into(),
                            label: "Gemini · 7d".into(),
                            used_percent: Some(8.0),
                            resets_at: Some(now + ChronoDuration::days(3)),
                            unlimited: false,
                            duration_seconds: 0,
                        },
                        accounts::CockpitSavedWindow {
                            id: "Gemini · 5h".into(),
                            label: "Gemini · 5h".into(),
                            used_percent: Some(31.0),
                            resets_at: Some(now - ChronoDuration::minutes(30)),
                            unlimited: false,
                            duration_seconds: 0,
                        },
                    ],
                }],
            }],
        };
        let mut cards = Vec::new();
        merge_cockpit_cards(&mut cards, Some(&saved), &HashSet::new(), now);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].subscription_active_until,Some(now+ChronoDuration::days(16)));
        let (p, s) = cards[0].select_primary_and_secondary("7d", "Gemini Models");
        assert_eq!(p.unwrap().label, "Gemini · 7d");
        assert_eq!(p.unwrap().remaining_percent(), Some(92.0));
        assert_eq!(s.unwrap().label, "Gemini · 5h");
        assert_eq!(s.unwrap().remaining_percent(), Some(100.0));
    }

    #[test]
    fn cockpit_legacy_per_model_agy_and_copilot_infer_durations_and_pace() {
        let now = Utc::now();
        let saved = accounts::CockpitSavedAccounts {
            synced_at: now,
            platforms: vec![
                accounts::CockpitSavedPlatform {
                    id: "antigravity".into(),
                    accounts: vec![accounts::CockpitSavedAccount {
                        id: "agy-model-only".into(),
                        label: "u***@example.com".into(),
                        identity_hash: None,
                        name_hash: None,
                        plan: Some("g1-ultra-tier".into()),
                        subscription_active_until: None,
                        quota_status: "available".into(),
                        sampled_at: Some(now - ChronoDuration::minutes(2)),
                        windows: vec![accounts::CockpitSavedWindow {
                            id: "Gemini Neon (XHigh)".into(),
                            label: "Gemini Neon (XHigh)".into(),
                            used_percent: Some(90.0),
                            resets_at: Some(now + ChronoDuration::hours(2)),
                            unlimited: false,
                            duration_seconds: 0,
                        }],
                    }],
                },
                accounts::CockpitSavedPlatform {
                    id: "github-copilot".into(),
                    accounts: vec![accounts::CockpitSavedAccount {
                        id: "gh-1".into(),
                        label: "dev".into(),
                        identity_hash: None,
                        name_hash: None,
                        plan: Some("pro".into()),
                        subscription_active_until: None,
                        quota_status: "available".into(),
                        sampled_at: Some(now - ChronoDuration::minutes(2)),
                        windows: vec![accounts::CockpitSavedWindow {
                            id: "chat".into(),
                            label: "chat".into(),
                            used_percent: Some(60.0),
                            resets_at: Some(now + ChronoDuration::days(20)),
                            unlimited: false,
                            duration_seconds: 0,
                        }],
                    }],
                },
            ],
        };
        let mut cards = Vec::new();
        merge_cockpit_cards(&mut cards, Some(&saved), &HashSet::new(), now);
        enrich_cards_with_map(&mut cards, &Map::new(), None, None, now);

        let agy = cards.iter().find(|c| c.provider == "antigravity").unwrap();
        assert_eq!(agy.windows[0].duration_seconds, 18_000);
        let agy_pace = agy.windows[0].pace.as_ref().expect("AGY pace computed");
        assert_eq!(agy_pace.status, "warning");
        assert!(agy_pace.label_zh.contains("耗尽"));

        let copilot = cards.iter().find(|c| c.provider == "copilot").unwrap();
        assert_eq!(copilot.windows[0].duration_seconds, 30 * 86_400);
        let cp_pace = copilot.windows[0].pace.as_ref().expect("Copilot pace computed");
        assert_eq!(cp_pace.status, "warning");
        assert!(cp_pace.label_zh.contains("耗尽"));
    }

    #[test]
    fn jwt_expiry_and_cockpit_codex_snapshot_fallback() {
        use base64::Engine as _;
        let mk_jwt = |exp: i64| {
            let hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
            let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(format!(r#"{{"exp":{exp}}}"#));
            format!("{hdr}.{pay}.sig")
        };
        let old_tok = mk_jwt(1_700_000_000);
        let new_tok = mk_jwt(1_800_000_000);
        assert_eq!(jwt_expiry(&old_tok).unwrap().timestamp(), 1_700_000_000);
        assert!(is_token_fresher(&new_tok, &old_tok));
        assert!(!is_token_fresher(&old_tok, &new_tok));

        let now = Utc::now();
        let cred = CodexCred {
            key: "codex:acc-1".into(),
            selector: "acc-1".into(),
            source: "cockpit".into(),
            active: false,
            imported: true,
            cockpit_linked: true,
            auth_file: None,
            access_token: old_tok,
            refresh_token: Some("rt-old".into()),
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
            account_id: Some("acc-1".into()),
            email: Some("dev@example.com".into()),
            plan: Some("pro".into()),
            cockpit_snapshot: Some(accounts::CockpitCodexSnapshot {
                account_id: "acc-1".into(),
                email: Some("dev@example.com".into()),
                plan: Some("pro".into()),
                access_token: String::new(),
                refresh_token: String::new(),
                usage_updated_at: Some(now - ChronoDuration::hours(2)),
                raw_quota_data: Some(serde_json::json!({
                    "account_id": "acc-1",
                    "plan_type": "pro",
                    "rate_limit": {
                        "primary_window": {
                            "limit_window_seconds": 18000,
                            "used_percent": 45.0,
                            "reset_at": (now - ChronoDuration::minutes(10)).timestamp()
                        },
                        "secondary_window": {
                            "limit_window_seconds": 604800,
                            "used_percent": 22.0,
                            "reset_at": (now + ChronoDuration::days(4)).timestamp()
                        }
                    }
                })),
                reset_credits_available: Some(2),
                reset_credits_next_expiry: Some(now + ChronoDuration::days(10)),
            }),
        };
        let card = build_codex_card_from_cockpit_snapshot(&cred, now)
            .expect("valid Cockpit snapshot builds card");
        assert_eq!(card.source, "cockpit-snapshot");
        assert_eq!(card.windows.len(), 2);
        // Expired 5h window resets cleanly to 0% used (100% remaining); active 7d stays 22% used
        assert_eq!(card.windows[0].label, "5h");
        assert_eq!(card.windows[0].used_percent, Some(0.0));
        assert_eq!(card.windows[1].label, "7d");
        assert_eq!(card.windows[1].used_percent, Some(22.0));
        assert_eq!(card.reset_cards.as_ref().unwrap().available_count, 2);

        // CAS guard on local auth.json rotation refuses stale overwrite
        let tmp = std::env::temp_dir().join(format!("zgs-cas-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let auth_p = tmp.join("auth.json");
        std::fs::write(
            &auth_p,
            r#"{"tokens":{"access_token":"cur-acc","refresh_token":"cur-ref"}}"#,
        )
        .unwrap();
        assert!(!persist_local_codex_auth_rotation(
            &auth_p,
            "stale-acc",
            "cur-ref",
            "next-acc",
            Some("next-ref"),
            None
        ));
        assert!(persist_local_codex_auth_rotation(
            &auth_p,
            "cur-acc",
            "cur-ref",
            "next-acc",
            Some("next-ref"),
            None
        ));
        let updated: Value =
            serde_json::from_str(&std::fs::read_to_string(&auth_p).unwrap()).unwrap();
        assert_eq!(updated["tokens"]["access_token"], "next-acc");
        assert_eq!(updated["tokens"]["refresh_token"], "next-ref");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn proxy_normalization_and_codex_profile_stats_parsing() {
        assert_eq!(normalize_proxy_url("127.0.0.1:7897").as_deref(), Some("http://127.0.0.1:7897"));
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(normalize_proxy_url("socks5://127.0.0.1:7897"), None);
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7897"),
            ParsedProxyConfig {
                all: Some("http://127.0.0.1:7897".into()),
                http: None,
                https: None,
            }
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7897;https=127.0.0.1:7898;socks=127.0.0.1:7899"),
            ParsedProxyConfig {
                all: None,
                http: Some("http://127.0.0.1:7897".into()),
                https: Some("http://127.0.0.1:7898".into()),
            }
        );
        let merged = merge_no_proxy_csv(&[Some("<local>;10.*".into()), Some("localhost,192.168.*".into())]);
        assert!(merged.contains("127.0.0.1"));
        assert!(merged.contains("10.*"));
        assert!(merged.contains("192.168.*"));
        assert!(!merged.contains("<local>"));

        let payload = serde_json::json!({
            "stats": {
                "lifetime_tokens": 240_877_318_724_i64,
                "daily_usage_buckets": [
                    { "start_date": "2026-12-25", "tokens": 108_395_186_i64 },
                    { "start_date": "2026-12-26", "tokens": 831_150_053_i64 }
                ]
            }
        });
        let parsed = parse_codex_profile_stats(&payload).unwrap();
        assert_eq!(parsed.lifetime_tokens, 240_877_318_724);

        // Negative lifetime_tokens rejected.
        let invalid = serde_json::json!({"stats": {"lifetime_tokens": -1}});
        assert!(parse_codex_profile_stats(&invalid).is_none());

        // Legacy PT/UTC cached `accountTodayTokens` without `local-jsonl` source is ignored.
        let now = Utc::now();
        let today_local = now.with_timezone(&Local).format("%Y-%m-%d").to_string();
        let mut legacy_card = parse_cached_card(&serde_json::json!({
            "key": "codex.legacy",
            "provider": "codex",
            "label": "Codex",
            "accountTodayTokens": 831_150_053_i64,
            "accountTodayDate": today_local,
            "windows": []
        }))
        .unwrap();
        assert_eq!(legacy_card.account_today_tokens_for(now), None);
        legacy_card.account_today_source = Some(quota_calibration::ACCOUNT_TODAY_SOURCE_LOCAL_JSONL.into());
        assert_eq!(legacy_card.account_today_tokens_for(now), Some(831_150_053));
    }

    #[test]
    fn refresh_codex_local_telemetry_preserves_fresher_disk_quota_cache() {
        let root = std::env::temp_dir().join(format!("zgs-local-race-{}", uuid::Uuid::new_v4().simple()));
        let home = root.join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let paths = AppPaths {
            data_dir: data_dir.clone(),
            isolated_data_root: true,
            cockpit_dir: root.join("cockpit"),
            codex_home: home.clone(),
            agy_dir: root.join("agy"),
            cockpit_agy_root: root.join("cockpit-agy"),
            claude_dir: root.join("claude"),
            grok_dir: root.join("grok"),
            bridge_registry: root.join("bridge").join("instances.json"),
        };

        fs::write(
            home.join("auth.json"),
            r#"{"tokens":{"access_token":"tok","account_id":"acct-race"}}"#,
        )
        .unwrap();
        let sel = codex_account_selector("acct-race");
        let now = Utc::now();
        let today_noon = now
            .with_timezone(&Local)
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let reset_old = now + ChronoDuration::days(4);
        let reset_fresh = now + ChronoDuration::days(6);

        // Local JSONL has today's tokens under the FRESH reset (R2).
        let line = serde_json::json!({
            "timestamp": today_noon.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 120_000_000, "input_tokens": 100_000_000, "cached_input_tokens": 80_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 18.0, "window_minutes": 10080, "resets_at": reset_fresh.timestamp() }
                }
            }
        })
        .to_string();
        fs::write(sessions.join("rollout-race.jsonl"), line + "\n").unwrap();

        // Disk `quota-cache.json` was JUST updated by a concurrent `refresh_all` with fresher Codex (18%, R2)
        // AND fresher Claude (12% used).
        let fresh_disk = serde_json::json!({
            "cards": [
                {
                    "key": sel,
                    "provider": "codex",
                    "label": "Codex",
                    "badge": "pro",
                    "accent": "#45bfa3",
                    "active": true,
                    "selector": sel,
                    "source": "local",
                    "windows": [{ "label": "7d", "usedPercent": 18.0, "resetsAt": reset_fresh, "durationSeconds": 604800 }],
                    "capturedAt": now
                },
                {
                    "key": "claude.account",
                    "provider": "claude",
                    "label": "Claude",
                    "badge": "Max",
                    "accent": "#e29578",
                    "active": true,
                    "source": "oauth",
                    "windows": [{ "label": "5h", "usedPercent": 12.0, "resetsAt": reset_fresh, "durationSeconds": 18000 }],
                    "capturedAt": now
                }
            ],
            "capturedAt": now,
            "codexResetHistory": {}
        });
        fs::write(paths.quota_cache_path(), serde_json::to_vec(&fresh_disk).unwrap()).unwrap();

        // Caller passes a STALE pre-`refresh_all` snapshot (Codex 10% R1, Claude 5%).
        let mut stale_cards = vec![
            QuotaCard {
                key: sel.clone(),
                provider: "codex".into(),
                label: "Codex".into(),
                badge: Some("pro".into()),
                accent: "#45bfa3".into(),
                active: true,
                account_hint: None,
                selector: Some(sel.clone()),
                identity_hash: None,
                source: "local".into(),
                windows: vec![QuotaWindow {
                    label: "7d".into(),
                    used_percent: Some(10.0),
                    resets_at: Some(reset_old),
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
                captured_at: Some(now - ChronoDuration::seconds(60)),
                attempted_at: None,
                error: None,
            },
            QuotaCard {
                key: "claude.account".into(),
                provider: "claude".into(),
                label: "Claude".into(),
                badge: Some("Max".into()),
                accent: "#e29578".into(),
                active: true,
                account_hint: None,
                selector: None,
                identity_hash: None,
                source: "oauth".into(),
                windows: vec![QuotaWindow {
                    label: "5h".into(),
                    used_percent: Some(5.0),
                    resets_at: Some(reset_old),
                    duration_seconds: 18_000,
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
                captured_at: Some(now - ChronoDuration::seconds(60)),
                attempted_at: None,
                error: None,
            },
        ];

        assert!(refresh_codex_local_telemetry(&paths, &mut stale_cards, now));

        // On-disk `quota-cache.json` MUST preserve fresher HTTP readings across ALL providers
        // while cleanly patching Codex `accountTodayTokens`!
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(paths.quota_cache_path()).unwrap()).unwrap();
        let saved_cards = saved["cards"].as_array().unwrap();
        assert_eq!(saved_cards.len(), 2);
        assert_eq!(saved_cards[0]["windows"][0]["usedPercent"].as_f64(), Some(18.0));
        assert_eq!(saved_cards[0]["accountTodayTokens"].as_i64(), Some(120_000_000));
        assert_eq!(saved_cards[0]["accountTodaySource"].as_str(), Some("local-jsonl"));
        assert_eq!(saved_cards[1]["windows"][0]["usedPercent"].as_f64(), Some(12.0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_cockpit_cards_retains_7d_windows_clears_available_error_and_merges_agy_local() {
        let now = Utc::now();
        let sampled_40h_ago = now - ChronoDuration::hours(40);
        let sampled_10d_ago = now - ChronoDuration::days(10);
        let future_7d_reset = now + ChronoDuration::days(3);
        let expired_5h_reset = now - ChronoDuration::hours(35);

        let local_hash = hash_usage_identity(Some("ultra1@example.com")).unwrap();
        let second_hash = hash_usage_identity(Some("ultra2@example.com")).unwrap();
        let stale_hash = hash_usage_identity(Some("stale@example.com")).unwrap();
        let sub_until = now + ChronoDuration::days(20);

        // Start with:
        // 1) `antigravity.local` from `agy -p /usage` (has live windows + email hash, missing badge/sub_until)
        // 2) A previously persisted broken `source: "cockpit-cache"` ghost from old `quota-cache.json` (`err = "available"`, 0 windows)
        let mut cards = vec![
            QuotaCard {
                key: "antigravity.local".into(),
                provider: "antigravity".into(),
                label: "Antigravity".into(),
                badge: None,
                accent: "#739df5".into(),
                active: true,
                account_hint: None,
                selector: None,
                identity_hash: Some(local_hash.clone()),
                source: "agy-cli".into(),
                windows: vec![QuotaWindow {
                    label: "Gemini · 7d".into(),
                    used_percent: Some(12.0),
                    resets_at: Some(future_7d_reset),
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
                captured_at: Some(now),
                attempted_at: Some(now),
                error: None,
            },
            QuotaCard {
                key: "cockpit:antigravity:u2".into(),
                provider: "antigravity".into(),
                label: "u***2@example.com".into(),
                badge: Some("g1-ultra-tier".into()),
                accent: "#739df5".into(),
                active: false,
                account_hint: Some("u***2@example.com".into()),
                selector: None,
                identity_hash: Some(second_hash.clone()),
                source: "cockpit-cache".into(),
                windows: Vec::new(),
                balance_text: None,
                credits_balance: None,
                subscription_active_until: None,
                benefits: Default::default(),
                reset_cards: None,
                account_today_tokens: None,
                account_today_date: None,
                account_today_source: None,
                account_lifetime_tokens: None,
                captured_at: Some(sampled_40h_ago),
                attempted_at: Some(sampled_40h_ago),
                error: Some("available".into()),
            },
        ];

        let mk_saved_acc = |id: &str, lbl: &str, hash: &str, sampled: DateTime<Utc>| {
            accounts::CockpitSavedAccount {
                id: id.into(),
                label: lbl.into(),
                identity_hash: Some(hash.into()),
                name_hash: None,
                plan: Some("g1-ultra-tier".into()),
                subscription_active_until: Some(sub_until),
                quota_status: "available".into(),
                sampled_at: Some(sampled),
                windows: vec![
                    accounts::CockpitSavedWindow {
                        id: "Gemini · 7d".into(),
                        label: "Gemini · 7d".into(),
                        used_percent: Some(25.0),
                        resets_at: Some(future_7d_reset),
                        unlimited: false,
                        duration_seconds: 604_800,
                    },
                    accounts::CockpitSavedWindow {
                        id: "Gemini · 5h".into(),
                        label: "Gemini · 5h".into(),
                        used_percent: Some(94.0),
                        resets_at: Some(expired_5h_reset),
                        unlimited: false,
                        duration_seconds: 18_000,
                    },
                ],
            }
        };

        // Include duplicate `antigravity` + `antigravity_ide` platforms to verify deduplication.
        let saved = accounts::CockpitSavedAccounts {
            synced_at: sampled_40h_ago,
            platforms: vec![
                accounts::CockpitSavedPlatform {
                    id: "antigravity".into(),
                    accounts: vec![
                        mk_saved_acc("u1", "u***1@example.com", &local_hash, sampled_40h_ago),
                        mk_saved_acc("u2", "u***2@example.com", &second_hash, sampled_40h_ago),
                        mk_saved_acc("u3", "s***e@example.com", &stale_hash, sampled_10d_ago),
                    ],
                },
                accounts::CockpitSavedPlatform {
                    id: "antigravity_ide".into(),
                    accounts: vec![
                        mk_saved_acc("u1_alias", "u***1@example.com", &local_hash, sampled_40h_ago),
                        mk_saved_acc("u2_alias", "u***2@example.com", &second_hash, sampled_40h_ago),
                    ],
                },
            ],
        };

        merge_cockpit_cards(&mut cards, Some(&saved), &HashSet::new(), now);

        // Exactly 3 cards: `antigravity.local` (merged with u1), `u2` (40h old -> valid!), `u3` (10d old -> stale).
        assert_eq!(cards.len(), 3);

        let local = cards.iter().find(|c| c.key == "antigravity.local").unwrap();
        assert_eq!(local.badge.as_deref(), Some("g1-ultra-tier"));
        assert_eq!(local.account_hint.as_deref(), Some("u***1@example.com"));
        assert_eq!(local.subscription_active_until, Some(sub_until));
        assert_eq!(local.windows[0].used_percent, Some(12.0), "live agy-cli reading stays authoritative");

        let u2 = cards.iter().find(|c| c.key == "cockpit:antigravity:u2").unwrap();
        assert_eq!(u2.error, None, "40h snapshot within 7d must clear error and never report 'available'");
        assert_eq!(u2.windows.len(), 2);
        assert_eq!(u2.windows[0].used_percent, Some(25.0));
        assert_eq!(u2.windows[0].resets_at, Some(future_7d_reset));
        assert_eq!(u2.windows[1].used_percent, Some(0.0), "expired 5h window auto-resets to 0% used");
        assert_eq!(u2.windows[1].resets_at, None);

        let u3 = cards.iter().find(|c| c.key == "cockpit:antigravity:u3").unwrap();
        assert!(u3.windows.is_empty());
        assert_eq!(u3.error.as_deref(), Some("stale"), ">7d snapshot reports 'stale', never 'available'");

        // When a provider is managed directly by ZGSTokenBar's own vault (`vault_providers`),
        // `merge_cockpit_cards` must NOT inject legacy `cockpit-cache` entries for that provider.
        let mut vault_cards = Vec::new();
        let mut vault_provs = HashSet::new();
        vault_provs.insert("antigravity".to_string());
        merge_cockpit_cards(&mut vault_cards, Some(&saved), &vault_provs, now);
        assert!(vault_cards.is_empty(), "vault-managed provider must skip legacy cockpit-cache injection");
    }

    #[test]
    fn agy_isolated_token_files_handle_unified_and_enterprise_and_cleanup_temp_dir() {
        let now = Utc::now();
        let mk_acc = |oauth_key: Option<&str>| accounts::ImportedProviderAccount {
            account_id: "antigravity.0123456789".into(),
            provider: "antigravity".into(),
            label: "a***@e***.test".into(),
            email: Some("alice@example.test".into()),
            login: None,
            plan: Some("ULTRA".into()),
            access_token: "ya29.test-access".into(),
            refresh_token: "1//test-refresh".into(),
            token_type: Some("Bearer".into()),
            expires_at: Some(now + chrono::Duration::hours(1)),
            oauth_client_key: oauth_key.map(String::from),
            token_endpoint: None,
            client_id: None,
            subscription_active_until: None,
            import_source: "cockpit".into(),
            imported_at: Some(now),
            verified_at: None,
            updated_at: Some(now),
        };

        let unified_dir = std::env::temp_dir().join(format!(
            "zgs-agy-tok-u-{}",
            uuid::Uuid::new_v4().simple()
        ));
        {
            let guard = TempDirGuard(unified_dir.clone());
            let tok_path = build_agy_isolated_token_files(&guard.0, &mk_acc(Some("antigravity_unified"))).unwrap();
            assert_eq!(
                tok_path.file_name().and_then(|n| n.to_str()),
                Some("antigravity-oauth-token-unified")
            );
            assert!(
                guard.0.join(".gemini/antigravity-cli/antigravity-oauth-token-unified-session").is_file(),
                "unified account must write unified session flag file"
            );
            let parsed: Value = serde_json::from_str(&fs::read_to_string(&tok_path).unwrap()).unwrap();
            assert_eq!(parsed.get("unified").and_then(|v| v.as_bool()), Some(true));
            assert_eq!(parsed.get("id_token_email").and_then(|v| v.as_str()), Some("alice@example.test"));
            assert_eq!(parsed.pointer("/token/access_token").and_then(|v| v.as_str()), Some("ya29.test-access"));
        }
        assert!(!unified_dir.exists(), "TempDirGuard must clean up isolated dir on drop");

        let ent_dir = std::env::temp_dir().join(format!(
            "zgs-agy-tok-e-{}",
            uuid::Uuid::new_v4().simple()
        ));
        {
            let guard = TempDirGuard(ent_dir.clone());
            let tok_path = build_agy_isolated_token_files(&guard.0, &mk_acc(Some("antigravity_enterprise"))).unwrap();
            assert_eq!(
                tok_path.file_name().and_then(|n| n.to_str()),
                Some("antigravity-oauth-token")
            );
            assert!(
                !guard.0.join(".gemini/antigravity-cli/antigravity-oauth-token-unified-session").exists(),
                "enterprise/legacy account must NOT write unified session flag file"
            );
            let parsed: Value = serde_json::from_str(&fs::read_to_string(&tok_path).unwrap()).unwrap();
            assert!(parsed.get("unified").is_none());
            assert_eq!(parsed.pointer("/token/refresh_token").and_then(|v| v.as_str()), Some("1//test-refresh"));
        }
        assert!(!ent_dir.exists(), "TempDirGuard must clean up enterprise temp dir on drop");
    }

    #[tokio::test]
    async fn agy_accounts_keep_stable_vault_key_across_transient_local_failure_and_recovery() {
        let now = Utc::now();
        let email1 = "ultra1@example.test";
        let email2 = "ultra2@example.test";
        let id1 = crate::paths::provider_account_selector("antigravity", email1);
        let id2 = crate::paths::provider_account_selector("antigravity", email2);
        let sub_until = now + ChronoDuration::days(15);

        let mk_vault = |id: &str, email: &str, plan: &str| accounts::ImportedProviderAccount {
            account_id: id.into(),
            provider: "antigravity".into(),
            label: mask_email(email),
            email: Some(email.into()),
            login: None,
            plan: Some(plan.into()),
            access_token: "ya29.test".into(),
            refresh_token: "1//test".into(),
            token_type: Some("Bearer".into()),
            expires_at: Some(now + ChronoDuration::hours(1)),
            oauth_client_key: Some("antigravity_unified".into()),
            token_endpoint: None,
            client_id: None,
            subscription_active_until: Some(sub_until),
            import_source: "cockpit".into(),
            imported_at: Some(now),
            verified_at: None,
            updated_at: Some(now),
        };
        let vault_accounts = vec![
            mk_vault(&id1, email1, "g1-ultra-tier"),
            mk_vault(&id2, email2, "g1-pro-tier"),
        ];
        let mk_win = move |used: f64| {
            vec![QuotaWindow {
                label: "Gemini · 7d".into(),
                used_percent: Some(used),
                resets_at: Some(now + ChronoDuration::days(3)),
                duration_seconds: 604_800,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            }]
        };
        let mk_vault_card = move |acc: accounts::ImportedProviderAccount, used: f64, at: DateTime<Utc>| {
            let mut c = QuotaCard::new_base(
                acc.account_id.clone(),
                "antigravity",
                acc.masked_label(),
                "#739df5",
                "agy-vault",
            );
            c.badge = acc.plan.clone();
            c.account_hint = Some(acc.masked_label());
            c.selector = Some(acc.account_id.clone());
            c.identity_hash = acc.identity_hash();
            c.windows = mk_win(used);
            c.captured_at = Some(at);
            c.attempted_at = Some(at);
            c
        };

        // Tick 1: `fetch_antigravity_local` fails transiently -> vault emits `id1` and `id2`.
        let (cards_t1, miss_t1) = fetch_antigravity_accounts_with(
            &vault_accounts,
            &HashMap::new(),
            &HashSet::new(),
            Some(email1),
            None,
            false,
            false,
            now,
            || async { None },
            move |acc| async move { mk_vault_card(acc, 18.0, now) },
        )
        .await;
        assert_eq!(miss_t1, Some(Some(now)));
        assert_eq!(cards_t1.len(), 2);
        assert!(cards_t1.iter().any(|c| c.key == id1 && c.source == "agy-vault"));
        assert!(cards_t1.iter().any(|c| c.key == id2 && c.source == "agy-vault"));

        // Tick 2 (16m later): `fetch_antigravity_local` recovers for `email1`.
        // The SAME account MUST keep key `id1` (never flip to `"antigravity.local"`),
        // retain `source = "agy-cli"` & `active = true`, supplement missing vault metadata,
        // and not emit a duplicate card for `email1`.
        let t2 = now + ChronoDuration::minutes(16);
        let prev_t2: HashMap<String, QuotaCard> =
            cards_t1.into_iter().map(|c| (c.key.clone(), c)).collect();
        let (cards_t2, miss_t2) = fetch_antigravity_accounts_with(
            &vault_accounts,
            &prev_t2,
            &HashSet::new(),
            Some(email1),
            miss_t1.flatten(),
            false,
            false,
            t2,
            || async move {
                let mut c = QuotaCard::new_base(
                    "antigravity.local",
                    "antigravity",
                    "Antigravity",
                    "#739df5",
                    "agy-cli",
                );
                c.active = true;
                c.identity_hash = hash_usage_identity(Some(email1));
                c.windows = mk_win(24.0);
                c.captured_at = Some(t2);
                c.attempted_at = Some(t2);
                Some(c)
            },
            move |acc| async move { mk_vault_card(acc, 31.0, t2) },
        )
        .await;
        assert_eq!(miss_t2, Some(None), "local recovery clears miss cooldown");
        assert_eq!(cards_t2.len(), 2, "must not duplicate local+vault account");
        let recovered = cards_t2.iter().find(|c| c.key == id1).expect("key stays id1");
        assert_eq!(recovered.selector.as_deref(), Some(id1.as_str()));
        assert_eq!(recovered.source, "agy-cli");
        assert!(recovered.active);
        assert_eq!(recovered.badge.as_deref(), Some("g1-ultra-tier"));
        assert_eq!(recovered.subscription_active_until, Some(sub_until));
        assert_eq!(recovered.windows[0].used_percent, Some(24.0));
        assert!(
            cards_t2.iter().all(|c| c.key != "antigravity.local"),
            "vault-matched local account must never flip to antigravity.local"
        );

        // Tick 3 (2m later, non-forced): cooldown reuse finds `id1` directly without re-running local CLI!
        let t3 = t2 + ChronoDuration::minutes(2);
        let prev_t3: HashMap<String, QuotaCard> =
            cards_t2.into_iter().map(|c| (c.key.clone(), c)).collect();
        let local_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let local_called_c = local_called.clone();
        let (cards_t3, _) = fetch_antigravity_accounts_with(
            &vault_accounts,
            &prev_t3,
            &HashSet::new(),
            Some(email1),
            None,
            false,
            false,
            t3,
            move || async move {
                local_called_c.store(true, std::sync::atomic::Ordering::SeqCst);
                None
            },
            move |acc| async move { mk_vault_card(acc, 99.0, t3) },
        )
        .await;
        assert!(!local_called.load(std::sync::atomic::Ordering::SeqCst), "cooldown should reuse cached id1");
        assert_eq!(cards_t3.len(), 2);
        assert_eq!(cards_t3.iter().find(|c| c.key == id1).unwrap().windows[0].used_percent, Some(24.0));

        // Standalone non-vault local account keeps `"antigravity.local"` for 100% compatibility.
        let (solo_cards, _) = fetch_antigravity_accounts_with(
            &[],
            &HashMap::new(),
            &HashSet::new(),
            Some(email1),
            None,
            false,
            false,
            t3,
            || async move {
                let mut c = QuotaCard::new_base(
                    "antigravity.local",
                    "antigravity",
                    "Antigravity",
                    "#739df5",
                    "agy-cli",
                );
                c.active = true;
                c.identity_hash = hash_usage_identity(Some(email1));
                c.windows = mk_win(10.0);
                c.captured_at = Some(t3);
                Some(c)
            },
            move |acc| async move { mk_vault_card(acc, 0.0, t3) },
        )
        .await;
        assert_eq!(solo_cards.len(), 1);
        assert_eq!(solo_cards[0].key, "antigravity.local");
    }

    #[test]
    fn parse_agy_cli_json_and_grok_token_endpoint_guards_reject_malformed_inputs() {
        // Inverted braces must never panic!
        assert!(parse_agy_cli_json("} noisy output {").is_none());
        assert_eq!(
            parse_agy_cli_json("warning line\n{\"ok\":true}\ntrailer")
                .and_then(|v| v.get("ok").and_then(|x| x.as_bool())),
            Some(true)
        );

        assert!(is_allowed_grok_token_endpoint("https://auth.x.ai/oauth2/token"));
        assert!(is_allowed_grok_token_endpoint("https://x.ai/oauth2/token"));
        assert!(is_allowed_grok_token_endpoint("https://accounts.grok.com/oauth2/token"));
        assert!(!is_allowed_grok_token_endpoint("http://auth.x.ai/oauth2/token"));
        assert!(!is_allowed_grok_token_endpoint("https://evil.example/oauth2/token"));
        assert!(!is_allowed_grok_token_endpoint("https://notx.ai/oauth2/token"));
        assert!(!is_allowed_grok_token_endpoint("https://user:pass@auth.x.ai/oauth2/token"));
    }
}
