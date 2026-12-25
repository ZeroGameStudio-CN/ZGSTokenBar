pub mod accounts;
pub mod strategy;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::activity::{jwt_claim_string, jwt_openai_account_id};
use crate::paths::{
    AppPaths, FileLock, atomic_write_unlocked, codex_account_selector, hash_usage_identity,
    mask_email, sha256_hex, stable_card_key,
};
use crate::providers::strategy::{
    CodexResetCards, PaceInfo, compute_pace_info, lookup_previous_reset, update_codex_reset_history,
    window_duration_ticks,
};
use crate::scanner::parse_ts;
use crate::settings::{
    AppSettings, MODULE_ANTIGRAVITY, MODULE_CLAUDE, MODULE_CODEX, MODULE_DEEPSEEK, MODULE_GROK,
    provider_module_id,
};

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
}

impl QuotaWindow {
    pub fn remaining_percent(&self) -> Option<f64> {
        if self.unlimited {
            return Some(100.0);
        }
        self.used_percent.map(|u| (100.0 - u).clamp(0.0, 100.0))
    }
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
    pub reset_cards: Option<CodexResetCards>,
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

impl QuotaCard {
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
    /// (e.g. `"Gemini Models"` returns ONLY Gemini 7d/5h windows, excluding Claude/GPT).
    pub fn windows_for_group(&self, agy_primary_group: &str) -> Vec<&QuotaWindow> {
        if self.provider != "antigravity" || agy_primary_group.trim().is_empty() {
            return self.windows.iter().collect();
        }
        let g = agy_primary_group.to_ascii_lowercase();
        let group_token = if g.contains("gemini") || g.contains("argon") {
            Some("gemini")
        } else if g.contains("claude") || g.contains("gpt") {
            Some("claude")
        } else {
            None
        };
        match group_token {
            Some(tok) => {
                let matched: Vec<&QuotaWindow> = self
                    .windows
                    .iter()
                    .filter(|w| w.label.to_ascii_lowercase().contains(tok))
                    .collect();
                if matched.is_empty() {
                    self.windows.iter().collect()
                } else {
                    matched
                }
            }
            None => self.windows.iter().collect(),
        }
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
                .find(|w| w.label.contains("5h"))
                .or_else(|| pool.first().copied()),
            "7d" | "1w" | "long" => pool
                .iter()
                .copied()
                .find(|w| w.label.contains("7d") || w.label.contains("1w"))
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
        let client = Client::builder()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(5))
            .user_agent("ZGSTokenBar/3.0")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client, paths }
    }

    pub fn load_cached(&self) -> QuotaSnapshot {
        let mut cards = Vec::new();
        // Load quota-cache.json (compatible with both old .NET format and new Rust format).
        if let Ok(raw) = fs::read_to_string(self.paths.quota_cache_path()) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(arr) = v.get("cards").and_then(|c| c.as_array()) {
                    for item in arr {
                        if let Some(card) = parse_cached_card(item) {
                            cards.push(card);
                        }
                    }
                }
            }
        }
        // Merge Cockpit cached accounts (AGY, Grok, Copilot, Cursor).
        let now = Utc::now();
        // Hydrate missing identity_hash on legacy cached Codex cards from local auth/vault
        // so live in-use filtering works immediately on cold start before HTTP refresh!
        let codex_hashes: HashMap<String, String> = collect_codex_credentials(&self.paths)
            .into_iter()
            .filter_map(|c| {
                let h = hash_usage_identity(c.email.as_deref())?;
                Some((c.selector, h))
            })
            .collect();
        for c in &mut cards {
            if c.provider == "codex" && c.identity_hash.is_none() {
                if let Some(sel) = c.selector.as_deref() {
                    if let Some(h) = codex_hashes.get(sel) {
                        c.identity_hash = Some(h.clone());
                    }
                }
            }
        }
        let cockpit = accounts::load_cockpit_saved(&self.paths);
        merge_cockpit_cards(&mut cards, cockpit.as_ref(), now);
        enrich_cards_with_history_and_pace(&self.paths, &mut cards, now);
        QuotaSnapshot {
            cards,
            captured_at: now,
            deepseek_balance: None,
        }
    }

    pub async fn refresh_all(&self, settings: &AppSettings) -> QuotaSnapshot {
        let now = Utc::now();
        let mut cards = Vec::new();

        let prev_cards: HashMap<String, QuotaCard> = self
            .load_cached()
            .cards
            .into_iter()
            .map(|c| (c.key.clone(), c))
            .collect();

        let (codex_cards, claude_cards, agy_card, grok_card, deepseek_bal) = tokio::join!(
            async {
                if settings.is_module_enabled(MODULE_CODEX, true) {
                    self.fetch_codex(now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_CLAUDE, true) {
                    self.fetch_claude(now).await
                } else {
                    Vec::new()
                }
            },
            async {
                if settings.is_module_enabled(MODULE_ANTIGRAVITY, true) {
                    self.fetch_antigravity_local(now).await
                } else {
                    None
                }
            },
            async {
                if settings.is_module_enabled(MODULE_GROK, true) {
                    self.fetch_grok(now).await
                } else {
                    None
                }
            },
            async {
                if settings.is_module_enabled(MODULE_DEEPSEEK, false) || settings.enable_ai_gateway_balance {
                    self.fetch_deepseek_balance().await
                } else {
                    None
                }
            }
        );

        cards.extend(codex_cards);
        cards.extend(claude_cards);
        if let Some(c) = agy_card {
            cards.push(c);
        }
        if let Some(c) = grok_card {
            cards.push(c);
        }

        // Preserve last valid windows/captured_at when a transient fetch fails, while recording attempted_at + error.
        for card in &mut cards {
            if card.error.is_some() && card.windows.is_empty() {
                if let Some(prev) = prev_cards.get(&card.key) {
                    if !prev.windows.is_empty() {
                        card.windows = prev.windows.clone();
                        card.captured_at = prev.captured_at;
                        if card.reset_cards.is_none() {
                            card.reset_cards = prev.reset_cards.clone();
                        }
                    }
                }
            }
        }

        // Merge Cockpit saved roster accounts (AGY, Copilot, Grok, Cursor) without duplicating local readings.
        let cockpit = accounts::load_cockpit_saved(&self.paths);
        merge_cockpit_cards(&mut cards, cockpit.as_ref(), now);

        if let Some(bal) = &deepseek_bal {
            cards.push(QuotaCard {
                key: "deepseek.balance".into(),
                provider: "deepseek".into(),
                label: "DeepSeek".into(),
                badge: Some("API".into()),
                accent: "#60a5fa".into(),
                active: true,
                account_hint: None,
                selector: None,
                identity_hash: None,
                source: "api".into(),
                windows: Vec::new(),
                balance_text: Some(bal.clone()),
                reset_cards: None,
                captured_at: Some(now),
                attempted_at: Some(now),
                error: None,
            });
        }

        // Update reset history atomically under file lock, then enrich cards with previousReset + structured pace!
        self.save_and_enrich_quota_cache(&mut cards, now);

        QuotaSnapshot {
            cards,
            captured_at: now,
            deepseek_balance: deepseek_bal,
        }
    }

    fn save_and_enrich_quota_cache(&self, cards: &mut [QuotaCard], now: DateTime<Utc>) {
        let path = self.paths.quota_cache_path();
        let _lock = FileLock::acquire(&path, Duration::from_secs(3)).ok();
        let mut reset_hist: Map<String, Value> = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.get("codexResetHistory").and_then(|h| h.as_object()).cloned())
            .unwrap_or_default();

        update_codex_reset_history(&mut reset_hist, cards, now);
        enrich_cards_with_map(cards, &reset_hist, now);

        let root = serde_json::json!({
            "cards": cards,
            "capturedAt": now,
            "codexResetHistory": reset_hist,
        });
        if let Ok(bytes) = serde_json::to_vec(&root) {
            let _ = atomic_write_unlocked(&path, &bytes);
        }
    }

    // ─────────────────────────── CODEX (bounded 3x parallel) ───────────────────────────

    async fn fetch_codex(&self, now: DateTime<Utc>) -> Vec<QuotaCard> {
        let creds = collect_codex_credentials(&self.paths);
        if creds.is_empty() {
            return Vec::new();
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(3));
        let mut set = tokio::task::JoinSet::new();
        for (idx, cred) in creds.into_iter().enumerate() {
            let client = self.client.clone();
            let permit_sem = sem.clone();
            set.spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok();
                (idx, fetch_single_codex(&client, cred, now).await)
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

    async fn fetch_claude(&self, now: DateTime<Utc>) -> Vec<QuotaCard> {
        let cred_path = self.paths.claude_dir.join(".credentials.json");
        let Ok(raw) = fs::read_to_string(&cred_path) else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            return Vec::new();
        };
        let Some(oauth) = val.get("claudeAiOauth") else {
            return Vec::new();
        };
        let Some(token) = oauth.get("accessToken").and_then(|v| v.as_str()) else {
            return Vec::new();
        };
        if token.trim().is_empty() {
            return Vec::new();
        }
        let raw_email = oauth.get("email").and_then(|v| v.as_str());
        let email = raw_email.map(mask_email);
        let id_hash = hash_usage_identity(raw_email);
        let plan = oauth
            .get("subscriptionType")
            .or_else(|| oauth.get("rateLimitTier"))
            .and_then(|v| v.as_str())
            .map(clean_claude_plan);

        let resp = self
            .client
            .get("https://api.anthropic.com/api/oauth/usage")
            .header("Authorization", format!("Bearer {token}"))
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", "claude-code/1.0")
            .send()
            .await;

        let Ok(resp) = resp else { return Vec::new() };
        if !resp.status().is_success() {
            return vec![QuotaCard {
                key: "claude.account".into(),
                provider: "claude".into(),
                label: "Claude".into(),
                badge: plan,
                accent: "#e29578".into(),
                active: true,
                account_hint: email,
                selector: None,
                identity_hash: id_hash,
                source: "oauth".into(),
                windows: Vec::new(),
                balance_text: None,
                reset_cards: None,
                captured_at: None,
                attempted_at: Some(now),
                error: Some(format!("HTTP {}", resp.status().as_u16())),
            }];
        }
        let Ok(body) = resp.json::<Value>().await else {
            return Vec::new();
        };
        let mut windows = Vec::new();
        if let Some(fh) = body.get("five_hour") {
            windows.push(QuotaWindow {
                label: "5h".into(),
                used_percent: fh.get("utilization").and_then(|v| v.as_f64()).map(|x| x.clamp(0.0, 100.0)),
                resets_at: parse_ts(fh.get("resets_at")),
                duration_seconds: 5 * 3600,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
            });
        }
        if let Some(sd) = body.get("seven_day") {
            windows.push(QuotaWindow {
                label: "1w".into(),
                used_percent: sd.get("utilization").and_then(|v| v.as_f64()).map(|x| x.clamp(0.0, 100.0)),
                resets_at: parse_ts(sd.get("resets_at")),
                duration_seconds: 7 * 86400,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
            });
        }
        vec![QuotaCard {
            key: "claude.account".into(),
            provider: "claude".into(),
            label: "Claude".into(),
            badge: plan,
            accent: "#e29578".into(),
            active: true,
            account_hint: email,
            selector: None,
            identity_hash: id_hash,
            source: "oauth".into(),
            windows,
            balance_text: None,
            reset_cards: None,
            captured_at: Some(now),
            attempted_at: Some(now),
            error: None,
        }]
    }

    // ─────────────────────────── ANTIGRAVITY LOCAL CLI ───────────────────────────

    async fn fetch_antigravity_local(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let exe = find_executable("agy.exe")?;
        let output = tokio::time::timeout(
            Duration::from_secs(25),
            tokio::process::Command::new(exe)
                .args(["-p", "/usage", "--output-format", "json", "--print-timeout", "18s"])
                .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        if !output.status.success() {
            return None;
        }
        let val: Value = serde_json::from_slice(&output.stdout).ok()?;
        let windows = parse_agy_usage_windows(&val);
        if windows.is_empty() {
            return None;
        }
        let raw_email = val.get("email").and_then(|v| v.as_str());
        Some(QuotaCard {
            key: "antigravity.local".into(),
            provider: "antigravity".into(),
            label: "Antigravity".into(),
            badge: val.get("tier").and_then(|v| v.as_str()).map(|s| s.to_string()),
            accent: "#739df5".into(),
            active: true,
            account_hint: raw_email.map(mask_email),
            selector: None,
            identity_hash: hash_usage_identity(raw_email),
            source: "agy-cli".into(),
            windows,
            balance_text: None,
            reset_cards: None,
            captured_at: Some(now),
            attempted_at: Some(now),
            error: None,
        })
    }

    // ─────────────────────────── GROK ───────────────────────────

    async fn fetch_grok(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let auth_path = self.paths.grok_dir.join("auth.json");
        let raw = fs::read_to_string(auth_path).ok()?;
        let val: Value = serde_json::from_str(&raw).ok()?;
        let token = find_string_recursive(&val, &["access_token", "accessToken", "token"])?;
        let local_selector = find_string_recursive(&val, &["email"]).or_else(|| {
            val.as_object()
                .and_then(|m| m.keys().next())
                .cloned()
        });
        let resp = self
            .client
            .get("https://cli-chat-proxy.grok.com/v1/billing?format=credits")
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .header("x-xai-token-auth", "xai-grok-cli")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = resp.json().await.ok()?;
        let used = body
            .get("weeklyLimitPercent")
            .or_else(|| body.get("usedPercent"))
            .and_then(|v| v.as_f64())
            .map(|x| x.clamp(0.0, 100.0));
        let resets_at = parse_ts(body.get("periodEnd").or_else(|| body.get("resetsAt")));
        Some(QuotaCard {
            key: "grok.local".into(),
            provider: "grok".into(),
            label: "Grok".into(),
            badge: None,
            accent: "#94c5ff".into(),
            active: true,
            account_hint: local_selector.clone(),
            selector: local_selector.clone(),
            identity_hash: hash_usage_identity(local_selector.as_deref()),
            source: "api".into(),
            windows: vec![QuotaWindow {
                label: "7d".into(),
                used_percent: used,
                resets_at,
                duration_seconds: 7 * 86400,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
            }],
            balance_text: None,
            reset_cards: None,
            captured_at: Some(now),
            attempted_at: Some(now),
            error: None,
        })
    }

    // ─────────────────────────── DEEPSEEK (60 lines vs 1,060 lines!) ───────────────────────────

    async fn fetch_deepseek_balance(&self) -> Option<String> {
        let key = std::env::var("DEEPSEEK_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())?;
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
        let body: Value = resp.json().await.ok()?;
        let info = body.get("balance_infos")?.as_array()?.first()?;
        let currency = info.get("currency").and_then(|v| v.as_str()).unwrap_or("CNY");
        let total = info.get("total_balance").and_then(|v| v.as_str()).unwrap_or("0");
        let sym = if currency == "USD" { "$" } else { "¥" };
        Some(format!("{sym}{total}"))
    }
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
    active: bool,
    source: String,
}

fn collect_codex_credentials(paths: &AppPaths) -> Vec<CodexCred> {
    let mut out = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    // 1) Interactive bridge homes + default ~/.codex
    for home in paths.discover_codex_homes() {
        let auth_path = home.join("auth.json");
        if let Some(c) = read_codex_auth_file(&auth_path, true) {
            let dedup = c.account_id.clone().unwrap_or_else(|| c.key.clone());
            if seen_ids.insert(dedup) {
                out.push(c);
            }
        }
    }

    // 2) DPAPI-stored imported/followed Codex accounts
    if let Ok(saved) = accounts::read_imported_codex(paths) {
        for login in saved.into_values() {
            if seen_ids.insert(login.account_id.clone()) {
                let sel = codex_account_selector(&login.account_id);
                out.push(CodexCred {
                    key: stable_card_key(&format!("interactive:{}", login.account_id)),
                    selector: sel,
                    account_id: Some(login.account_id),
                    email: login.email,
                    plan: login.plan,
                    access_token: login.access_token,
                    active: false,
                    source: if login.cockpit_linked { "cockpit" } else { "imported" }.into(),
                });
            }
        }
    }
    out
}

fn read_codex_auth_file(path: &PathBuf, active: bool) -> Option<CodexCred> {
    let raw = fs::read_to_string(path).ok()?;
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
        active,
        source: "local".into(),
    })
}

async fn fetch_single_codex(client: &Client, cred: CodexCred, now: DateTime<Utc>) -> Option<QuotaCard> {
    let mut req = client
        .get("https://chatgpt.com/backend-api/wham/usage")
        .header("Authorization", format!("Bearer {}", cred.access_token))
        .header("Accept", "application/json")
        .header("User-Agent", "codex-cli");
    if let Some(aid) = &cred.account_id {
        req = req.header("ChatGPT-Account-Id", aid);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return Some(QuotaCard {
                key: cred.key,
                provider: "codex".into(),
                label: "Codex".into(),
                badge: cred.plan,
                accent: "#45bfa3".into(),
                active: cred.active,
                account_hint: cred.email.as_deref().map(mask_email),
                selector: Some(cred.selector),
                identity_hash: hash_usage_identity(cred.email.as_deref()),
                source: cred.source,
                windows: Vec::new(),
                balance_text: None,
                reset_cards: None,
                captured_at: None,
                attempted_at: Some(now),
                error: Some(e.to_string()),
            });
        }
    };
    if !resp.status().is_success() {
        return Some(QuotaCard {
            key: cred.key,
            provider: "codex".into(),
            label: "Codex".into(),
            badge: cred.plan,
            accent: "#45bfa3".into(),
            active: cred.active,
            account_hint: cred.email.as_deref().map(mask_email),
            selector: Some(cred.selector),
            identity_hash: hash_usage_identity(cred.email.as_deref()),
            source: cred.source,
            windows: Vec::new(),
            balance_text: None,
            reset_cards: None,
            captured_at: None,
            attempted_at: Some(now),
            error: Some(format!("HTTP {}", resp.status().as_u16())),
        });
    }
    let body: Value = resp.json().await.ok()?;
    let source = body.get("rate_limit_status").unwrap_or(&body);
    let rl = source.get("rate_limit").unwrap_or(source);
    let plan = source
        .get("plan_type")
        .or_else(|| body.get("plan_type"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| cred.plan.clone());

    let mut reset_cards = parse_reset_cards_from_usage(source).or_else(|| parse_reset_cards_from_usage(&body));
    if reset_cards.as_ref().is_some_and(|rc| rc.available_count > 0 && rc.next_expiry.is_none()) {
        if let Some(detail) = fetch_codex_reset_credits_detail(client, &cred).await {
            reset_cards = Some(detail);
        }
    }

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

    Some(QuotaCard {
        key: cred.key,
        provider: "codex".into(),
        label: "Codex".into(),
        badge: plan,
        accent: "#45bfa3".into(),
        active: cred.active,
        account_hint: cred.email.as_deref().map(mask_email),
        selector: Some(cred.selector),
        identity_hash: hash_usage_identity(cred.email.as_deref()),
        source: cred.source,
        windows,
        balance_text: None,
        reset_cards,
        captured_at: Some(now),
        attempted_at: Some(now),
        error: None,
    })
}

fn parse_reset_cards_from_usage(root: &Value) -> Option<CodexResetCards> {
    let rc = root.get("rate_limit_reset_credits")?;
    let avail = rc
        .get("available_count")
        .or_else(|| rc.get("availableCount"))
        .and_then(|v| v.as_i64())? as i32;
    let next_expiry = parse_ts(
        rc.get("next_expiry")
            .or_else(|| rc.get("nextExpiry"))
            .or_else(|| rc.get("expires_at")),
    );
    Some(CodexResetCards {
        available_count: avail.max(0),
        applicable_count: rc.get("applicable_count").and_then(|v| v.as_i64()).map(|n| n as i32),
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
    let bytes = resp.bytes().await.ok()?;
    if bytes.len() > 32 * 1024 {
        return None;
    }
    let body: Value = serde_json::from_slice(&bytes).ok()?;
    let avail = body
        .get("available_count")
        .or_else(|| body.get("availableCount"))
        .and_then(|v| v.as_i64())
        .map(|n| n as i32)?;
    let mut next_expiry: Option<DateTime<Utc>> = None;
    let mut applicable = 0i32;
    if let Some(batches) = body
        .get("batches")
        .or_else(|| body.get("credits"))
        .and_then(|v| v.as_array())
    {
        for b in batches {
            let rem = b
                .get("remaining_count")
                .or_else(|| b.get("available_count"))
                .or_else(|| b.get("count"))
                .and_then(|v| v.as_i64())
                .unwrap_or(1) as i32;
            if rem <= 0 {
                continue;
            }
            if let Some(exp) = parse_ts(b.get("expires_at").or_else(|| b.get("expiresAt"))) {
                next_expiry = Some(next_expiry.map_or(exp, |cur| cur.min(exp)));
            }
            let covers_main = b
                .get("applicable")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if covers_main {
                applicable += rem;
            }
        }
    }
    Some(CodexResetCards {
        available_count: avail.max(0),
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
    Some(QuotaWindow {
        label,
        used_percent: used,
        resets_at,
        duration_seconds: secs,
        unlimited: false,
        previous_reset: None,
        pace_hint: None,
        pace: None,
    })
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
                        previous_reset: None,
                        pace_hint: None,
                        pace: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let reset_cards = item
        .get("resetCards")
        .and_then(|v| serde_json::from_value::<CodexResetCards>(v.clone()).ok());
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
        reset_cards,
        captured_at: parse_ts(item.get("capturedAt")),
        attempted_at: parse_ts(item.get("attemptedAt")),
        error: None,
    })
}

fn merge_cockpit_cards(
    cards: &mut Vec<QuotaCard>,
    saved: Option<&accounts::CockpitSavedAccounts>,
    now: DateTime<Utc>,
) {
    let Some(saved) = saved else { return };
    for group in &saved.platforms {
        let (provider, accent) = match group.id.as_str() {
            "antigravity" | "antigravity_ide" => ("antigravity", "#739df5"),
            "github-copilot" => ("copilot", "#a78bfa"),
            "grok" => ("grok", "#94c5ff"),
            "cursor" => ("cursor", "#5eead4"),
            _ => continue,
        };
        for acc in &group.accounts {
            let key = format!("cockpit:{provider}:{}", acc.id);
            if cards.iter().any(|c| c.key == key) {
                continue;
            }
            let fresh = acc.quota_status == "available"
                && acc
                    .sampled_at
                    .is_some_and(|s| (now - s).num_hours() <= 24);
            let windows: Vec<QuotaWindow> = if fresh {
                acc.windows
                    .iter()
                    .map(|w| {
                        let expired = w.resets_at.is_some_and(|r| r <= now);
                        QuotaWindow {
                            label: w.label.clone(),
                            // If a short window (e.g. Gemini · 5h) already passed its reset timestamp,
                            // preserve the window at 100% remaining (0% used) instead of dropping it
                            // so dual concentric rings (7d outer + 5h inner) stay intact!
                            used_percent: if expired { Some(0.0) } else { w.used_percent },
                            resets_at: if expired { None } else { w.resets_at },
                            duration_seconds: infer_window_duration_secs(&w.label),
                            unlimited: w.unlimited,
                            previous_reset: None,
                            pace_hint: None,
                            pace: None,
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            cards.push(QuotaCard {
                key,
                provider: provider.into(),
                label: acc.label.clone(),
                badge: acc.plan.clone(),
                accent: accent.into(),
                active: false,
                account_hint: Some(acc.label.clone()),
                selector: None,
                identity_hash: acc.identity_hash.clone(),
                source: "cockpit-cache".into(),
                windows,
                balance_text: None,
                reset_cards: None,
                captured_at: acc.sampled_at,
                attempted_at: acc.sampled_at,
                error: if fresh { None } else { Some(acc.quota_status.clone()) },
            });
        }
    }
}

fn parse_agy_usage_windows(val: &Value) -> Vec<QuotaWindow> {
    let mut out = Vec::new();
    let arr = val
        .get("models")
        .or_else(|| val.get("quotas"))
        .or_else(|| val.get("windows"))
        .and_then(|v| v.as_array());
    if let Some(items) = arr {
        for m in items {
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
                .and_then(|v| v.as_f64());
            let used = rem
                .map(|r| (100.0 - r).clamp(0.0, 100.0))
                .or_else(|| m.get("usedPercent").and_then(|v| v.as_f64()));
            if used.is_some() {
                out.push(QuotaWindow {
                    label: name.to_string(),
                    used_percent: used,
                    resets_at: parse_ts(m.get("resetTime").or_else(|| m.get("reset_time")).or_else(|| m.get("resetsAt"))),
                    duration_seconds: infer_window_duration_secs(name),
                    unlimited: false,
                    previous_reset: None,
                    pace_hint: None,
                    pace: None,
                });
            }
        }
    }
    out.truncate(8);
    out
}

fn clean_claude_plan(raw: &str) -> String {
    let l = raw.to_ascii_lowercase();
    if l.contains("max") {
        "Max".into()
    } else if l.contains("pro") {
        "Pro".into()
    } else if l.contains("team") {
        "Team".into()
    } else {
        raw.to_string()
    }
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
    let reset_history: Map<String, Value> = fs::read_to_string(paths.quota_cache_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("codexResetHistory").and_then(|h| h.as_object()).cloned())
        .unwrap_or_default();
    enrich_cards_with_map(cards, &reset_history, now);
}

fn enrich_cards_with_map(
    cards: &mut [QuotaCard],
    reset_history: &Map<String, Value>,
    now: DateTime<Utc>,
) {
    for card in cards.iter_mut() {
        let sel = card.selector.as_deref().unwrap_or(&card.key);
        for w in &mut card.windows {
            if w.duration_seconds <= 0 {
                w.duration_seconds = infer_window_duration_secs(&w.label);
            }
            if card.provider == "codex" && w.previous_reset.is_none() {
                let ticks = window_duration_ticks(&w.label, w.duration_seconds);
                w.previous_reset = lookup_previous_reset(reset_history, sel, &w.label, ticks);
            }
            let pace = compute_pace_info(w, now);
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
    if l.contains("5h") {
        18_000
    } else if l.contains("7d") || l.contains("1w") {
        604_800
    } else if l.contains("30d") {
        2_592_000
    } else if l.contains("1d") || l.contains("24h") {
        86_400
    } else {
        0
    }
}

#[cfg(test)]
fn compute_pace_hint(w: &QuotaWindow, now: DateTime<Utc>) -> Option<String> {
    compute_pace_info(w, now).map(|p| p.label_zh)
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
            reset_cards: None,
            captured_at: None,
            attempted_at: None,
            error: None,
        };
        assert_eq!(
            card.dock_item_id(),
            "zgstokenbar.provider.grok-local:account:1751cf90c6faf7bf"
        );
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
                },
            ],
            balance_text: None,
            reset_cards: None,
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
                    quota_status: "available".into(),
                    sampled_at: Some(now - ChronoDuration::hours(2)),
                    windows: vec![
                        accounts::CockpitSavedWindow {
                            id: "Gemini · 7d".into(),
                            label: "Gemini · 7d".into(),
                            used_percent: Some(8.0),
                            resets_at: Some(now + ChronoDuration::days(3)),
                            unlimited: false,
                        },
                        accounts::CockpitSavedWindow {
                            id: "Gemini · 5h".into(),
                            label: "Gemini · 5h".into(),
                            used_percent: Some(31.0),
                            resets_at: Some(now - ChronoDuration::minutes(30)),
                            unlimited: false,
                        },
                    ],
                }],
            }],
        };
        let mut cards = Vec::new();
        merge_cockpit_cards(&mut cards, Some(&saved), now);
        assert_eq!(cards.len(), 1);
        let (p, s) = cards[0].select_primary_and_secondary("7d", "Gemini Models");
        assert_eq!(p.unwrap().label, "Gemini · 7d");
        assert_eq!(p.unwrap().remaining_percent(), Some(92.0));
        assert_eq!(s.unwrap().label, "Gemini · 5h");
        assert_eq!(s.unwrap().remaining_percent(), Some(100.0));
    }
}
