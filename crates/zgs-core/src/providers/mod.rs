pub mod accounts;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{
    AppPaths, atomic_write_locked, codex_account_selector, mask_email, stable_card_key,
};
use crate::scanner::parse_ts;
use crate::settings::{AppSettings, MODULE_CLAUDE, MODULE_CODEX, MODULE_DEEPSEEK};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub label: String,
    pub used_percent: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub duration_seconds: i64,
    #[serde(default)]
    pub unlimited: bool,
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
    pub source: String,
    pub windows: Vec<QuotaWindow>,
    pub balance_text: Option<String>,
    pub captured_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

impl QuotaCard {
    pub fn primary_remaining(&self, window_mode: &str) -> Option<f64> {
        if self.windows.is_empty() {
            return None;
        }
        let pick = match window_mode {
            "5h" | "short" => self
                .windows
                .iter()
                .find(|w| w.label.contains("5h"))
                .or_else(|| self.windows.first()),
            "7d" | "1w" | "long" => self
                .windows
                .iter()
                .find(|w| w.label.contains("7d") || w.label.contains("1w"))
                .or_else(|| self.windows.last()),
            _ => {
                // "smart": pick the lowest remaining window so tightest bottleneck is visible on dock!
                self.windows
                    .iter()
                    .filter(|w| w.remaining_percent().is_some())
                    .min_by(|a, b| {
                        a.remaining_percent()
                            .unwrap_or(100.0)
                            .total_cmp(&b.remaining_percent().unwrap_or(100.0))
                    })
                    .or_else(|| self.windows.first())
            }
        };
        pick.and_then(|w| w.remaining_percent())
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
        let cockpit = accounts::load_cockpit_saved(&self.paths);
        merge_cockpit_cards(&mut cards, cockpit.as_ref(), Utc::now());
        QuotaSnapshot {
            cards,
            captured_at: Utc::now(),
            deepseek_balance: None,
        }
    }

    pub async fn refresh_all(&self, settings: &AppSettings) -> QuotaSnapshot {
        let now = Utc::now();
        let mut cards = Vec::new();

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
            self.fetch_antigravity_local(now),
            self.fetch_grok(now),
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

        // Merge Cockpit saved roster accounts (AGY, Copilot, Grok, Cursor) without duplicating local readings.
        let cockpit = accounts::load_cockpit_saved(&self.paths);
        merge_cockpit_cards(&mut cards, cockpit.as_ref(), now);

        if let Some(bal) = &deepseek_bal {
            cards.push(QuotaCard {
                key: "deepseek.balance".into(),
                provider: "deepseek".into(),
                label: "DeepSeek".into(),
                badge: Some("API".into()),
                accent: "#4f8cff".into(),
                active: true,
                account_hint: None,
                selector: None,
                source: "api".into(),
                windows: Vec::new(),
                balance_text: Some(bal.clone()),
                captured_at: Some(now),
                error: None,
            });
        }

        // Persist updated quota cache while preserving existing `codexResetHistory` if present!
        self.save_quota_cache(&cards, now);

        QuotaSnapshot {
            cards,
            captured_at: now,
            deepseek_balance: deepseek_bal,
        }
    }

    fn save_quota_cache(&self, cards: &[QuotaCard], now: DateTime<Utc>) {
        let path = self.paths.quota_cache_path();
        let existing_reset_history = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.get("codexResetHistory").cloned());
        let mut root = serde_json::json!({
            "cards": cards,
            "capturedAt": now,
        });
        if let Some(hist) = existing_reset_history {
            root["codexResetHistory"] = hist;
        }
        if let Ok(bytes) = serde_json::to_vec(&root) {
            let _ = atomic_write_locked(&path, &bytes);
        }
    }

    // ─────────────────────────── CODEX ───────────────────────────

    async fn fetch_codex(&self, now: DateTime<Utc>) -> Vec<QuotaCard> {
        let creds = collect_codex_credentials(&self.paths);
        if creds.is_empty() {
            return Vec::new();
        }
        let mut futs = Vec::new();
        for cred in creds {
            let client = self.client.clone();
            futs.push(async move { fetch_single_codex(&client, cred, now).await });
        }
        let mut out = Vec::new();
        for (idx, fut) in futs.into_iter().enumerate() {
            if let Some(mut card) = fut.await {
                if out.len() > 0 || idx > 0 {
                    card.label = format!("Codex · {}", idx + 1);
                }
                out.push(card);
            }
        }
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
        let email = oauth.get("email").and_then(|v| v.as_str()).map(mask_email);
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
                accent: "#d97757".into(),
                active: true,
                account_hint: email,
                selector: None,
                source: "oauth".into(),
                windows: Vec::new(),
                balance_text: None,
                captured_at: Some(now),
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
            });
        }
        if let Some(sd) = body.get("seven_day") {
            windows.push(QuotaWindow {
                label: "1w".into(),
                used_percent: sd.get("utilization").and_then(|v| v.as_f64()).map(|x| x.clamp(0.0, 100.0)),
                resets_at: parse_ts(sd.get("resets_at")),
                duration_seconds: 7 * 86400,
                unlimited: false,
            });
        }
        vec![QuotaCard {
            key: "claude.account".into(),
            provider: "claude".into(),
            label: "Claude".into(),
            badge: plan,
            accent: "#d97757".into(),
            active: true,
            account_hint: email,
            selector: None,
            source: "oauth".into(),
            windows,
            balance_text: None,
            captured_at: Some(now),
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
        Some(QuotaCard {
            key: "antigravity.local".into(),
            provider: "antigravity".into(),
            label: "Antigravity".into(),
            badge: val.get("tier").and_then(|v| v.as_str()).map(|s| s.to_string()),
            accent: "#60a5fa".into(),
            active: true,
            account_hint: val.get("email").and_then(|v| v.as_str()).map(mask_email),
            selector: None,
            source: "agy-cli".into(),
            windows,
            balance_text: None,
            captured_at: Some(now),
            error: None,
        })
    }

    // ─────────────────────────── GROK ───────────────────────────

    async fn fetch_grok(&self, now: DateTime<Utc>) -> Option<QuotaCard> {
        let auth_path = self.paths.grok_dir.join("auth.json");
        let raw = fs::read_to_string(auth_path).ok()?;
        let val: Value = serde_json::from_str(&raw).ok()?;
        let token = find_string_recursive(&val, &["access_token", "accessToken", "token"])?;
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
            accent: "#38bdf8".into(),
            active: true,
            account_hint: None,
            selector: None,
            source: "api".into(),
            windows: vec![QuotaWindow {
                label: "7d".into(),
                used_percent: used,
                resets_at,
                duration_seconds: 7 * 86400,
                unlimited: false,
            }],
            balance_text: None,
            captured_at: Some(now),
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
    let account_id = tokens
        .get("account_id")
        .or_else(|| v.get("account_id"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let email = tokens
        .get("email")
        .or_else(|| v.get("email"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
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
                accent: "#10a37f".into(),
                active: cred.active,
                account_hint: cred.email.as_deref().map(mask_email),
                selector: Some(cred.selector),
                source: cred.source,
                windows: Vec::new(),
                balance_text: None,
                captured_at: Some(now),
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
            accent: "#10a37f".into(),
            active: cred.active,
            account_hint: cred.email.as_deref().map(mask_email),
            selector: Some(cred.selector),
            source: cred.source,
            windows: Vec::new(),
            balance_text: None,
            captured_at: Some(now),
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
        .or(cred.plan);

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
        accent: "#10a37f".into(),
        active: cred.active,
        account_hint: cred.email.as_deref().map(mask_email),
        selector: Some(cred.selector),
        source: cred.source,
        windows,
        balance_text: None,
        captured_at: Some(now),
        error: None,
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
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(QuotaCard {
        key,
        provider,
        label,
        badge,
        accent,
        active,
        account_hint: item.get("accountHint").and_then(|v| v.as_str()).map(|s| s.to_string()),
        selector,
        source: "cache".into(),
        windows,
        balance_text: item.get("balanceText").and_then(|v| v.as_str()).map(|s| s.to_string()),
        captured_at: parse_ts(item.get("capturedAt")),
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
            "antigravity" | "antigravity_ide" => ("antigravity", "#60a5fa"),
            "github-copilot" => ("copilot", "#a78bfa"),
            "grok" => ("grok", "#38bdf8"),
            "cursor" => ("cursor", "#34d399"),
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
                    .filter(|w| w.resets_at.is_none_or(|r| r > now))
                    .map(|w| QuotaWindow {
                        label: w.label.clone(),
                        used_percent: w.used_percent,
                        resets_at: w.resets_at,
                        duration_seconds: 0,
                        unlimited: w.unlimited,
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
                active: !windows.is_empty(),
                account_hint: Some(acc.label.clone()),
                selector: None,
                source: "cockpit-cache".into(),
                windows,
                balance_text: None,
                captured_at: acc.sampled_at,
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
                    duration_seconds: 0,
                    unlimited: false,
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
