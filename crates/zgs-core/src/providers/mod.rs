pub mod accounts;
mod codex;
mod http;
pub mod quota_calibration;
pub mod quota_tokens;
pub mod strategy;
mod vault_fetch;

#[cfg(test)]
mod tests;

pub use self::codex::refresh_codex_local_telemetry;
#[cfg(test)]
pub(crate) use self::http::host_matches_no_proxy;
pub(crate) use self::http::{
    MAX_SMALL_JSON_BYTES, MAX_STORE_FILE_BYTES, build_http_client_with_timeout,
    read_bytes_bounded, read_file_bytes_bounded, read_file_to_string_bounded,
    resolve_system_http_proxy_for_host,
};
pub use quota_tokens::QuotaTokenEstimate;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{
    AppPaths, atomic_write_locked, hash_usage_identity, mask_email, sha256_hex, user_home,
};
use crate::providers::quota_tokens::CodexQuotaTokenTracker;
use crate::providers::strategy::{
    CodexResetCards, PaceInfo, QuotaRateHistory, QuotaSnapshotStabilizer,
};
use crate::scanner::parse_ts;
use crate::settings::{
    AppSettings, MODULE_ANTIGRAVITY, MODULE_CLAUDE, MODULE_CODEX, MODULE_COPILOT, MODULE_CURSOR,
    MODULE_DEEPSEEK, MODULE_GROK, MODULE_OPENCODE, MODULE_OPENROUTER, MODULE_XAI,
    provider_module_id,
};

use self::codex::*;
use self::http::*;
use self::vault_fetch::*;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_will_renew: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_renew_cycle: Option<String>,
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

    /// Project a card with user-configured local subscription fallback from `AppSettings`.
    /// Provider-reported live dates always take precedence and are never overwritten.
    pub fn with_manual_subscription(&self, settings: &AppSettings, now: DateTime<Utc>) -> Self {
        let mut card = self.clone();
        if card.subscription_active_until.is_some()
            && !matches!(
                card.benefits.subscription_source.as_deref(),
                Some(
                    crate::settings::SUBSCRIPTION_SOURCE_MANUAL
                        | crate::settings::SUBSCRIPTION_SOURCE_MAIL_SYNC
                )
            )
        {
            if card.benefits.subscription_source.is_none() {
                card.benefits.subscription_source = Some("provider".into());
            }
            return card;
        }
        if let Some((_, entry)) = settings.find_manual_subscription(
            &card.provider,
            &card.key,
            card.selector.as_deref(),
            card.identity_hash.as_deref(),
        ) {
            let allow_rollover =
                crate::settings::plan_allows_subscription_rollover(card.badge.as_deref());
            if let Some(until) =
                crate::settings::resolve_manual_subscription_until(entry, now, allow_rollover)
            {
                let src = match entry.source.as_deref() {
                    Some(crate::settings::SUBSCRIPTION_SOURCE_MAIL_SYNC) => {
                        crate::settings::SUBSCRIPTION_SOURCE_MAIL_SYNC
                    }
                    _ => crate::settings::SUBSCRIPTION_SOURCE_MANUAL,
                };
                card.subscription_active_until = Some(until);
                card.benefits.subscription_source = Some(src.into());
                card.benefits.subscription_renew_cycle = Some(entry.renew_cycle.clone());
                card.benefits.subscription_will_renew =
                    Some(entry.renew_cycle != crate::settings::SUBSCRIPTION_CYCLE_NONE);
            }
        }
        card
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
                    self.fetch_codex_with_creds(codex_creds, &prev_cards, now).await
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
                                if prev.badge.is_some() {
                                    card.badge = prev.badge.clone();
                                }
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
            // Stabilize transient >=10% upward spikes, same-cycle downward stale-replica drops,
            // and backward resets_at regressions on EVERY refresh path (App UI loop AND one-shot
            // CLI refreshes) BEFORE recording rate history, computing pace, or saving quota-cache.json.
            if let Some(stab) = stabilizer {
                if let Ok(mut st) = stab.lock() {
                    st.seed_from_cached(&prev_cards, now);
                    st.stabilize(&mut cards, now);
                }
            } else {
                let mut transient = QuotaSnapshotStabilizer::default();
                transient.seed_from_cached(&prev_cards, now);
                transient.stabilize(&mut cards, now);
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

    async fn fetch_codex_with_creds(
        &self,
        creds: Vec<CodexCred>,
        prev_cards: &HashMap<String, QuotaCard>,
        now: DateTime<Utc>,
    ) -> Vec<QuotaCard> {
        if creds.is_empty() {
            return Vec::new();
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(3));
        let mut set = tokio::task::JoinSet::new();
        for (idx, cred) in creds.into_iter().enumerate() {
            let client = self.client.clone();
            let paths = self.paths.clone();
            let prev_card = prev_cards.get(&cred.key).cloned();
            let permit_sem = sem.clone();
            set.spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok();
                (idx, fetch_single_codex(&client, &paths, cred, prev_card.as_ref(), now).await)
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
