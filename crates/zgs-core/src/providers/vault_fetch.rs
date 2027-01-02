use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::{Map, Value};

use crate::paths::{
    AppPaths, FileLock, appdata_local, appdata_roaming, atomic_write_unlocked,
    hash_usage_identity, mask_email, normalize_cmp, sha256_hex, user_home,
};
use crate::providers::quota_tokens::CodexQuotaTokenTracker;
use crate::providers::strategy::{
    CodexResetCards, QuotaRateHistory, backfill_agy_previous_reset_from_rate_history,
    compute_pace_info_observed, lookup_codex_previous_reset_checked,
    lookup_provider_previous_reset, window_duration_ticks,
};
use crate::scanner::parse_ts;

use super::http::{
    MAX_PROVIDER_JSON_BYTES, MAX_SMALL_JSON_BYTES, MAX_STORE_FILE_BYTES, TempDirGuard,
    oauth_refresh_disabled, oauth_refresh_lock, read_file_to_string_bounded, read_json_bounded,
    run_command_output_bounded, scrub_and_remove_file,
};
use super::{
    QuotaBenefits, QuotaCard, QuotaWindow, accounts, credit_amount, subscription_until,
};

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

pub(super) fn reconcile_cached_cards_with_vault(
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

pub(super) fn merge_or_strip_cockpit_cards(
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
pub(super) async fn fetch_antigravity_accounts_with<FLocal, FutLocal, FVault, FutVault>(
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
        // Never serve cached usage past a consumed window's reset boundary: force an immediate
        // live refresh once `resets_at <= now` so cleared quotas do not linger as exhausted.
        if prev.windows.iter().any(|w| {
            !w.unlimited
                && w.used_percent.is_some_and(|u| u >= 1.0)
                && w.resets_at.is_some_and(|r| r <= now)
        }) {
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

pub(super) async fn fetch_local_and_vault_accounts<F, Fut>(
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

pub(super) fn parse_agy_cli_json(stdout_str: &str) -> Option<Value> {
    serde_json::from_str(stdout_str).ok().or_else(|| {
        // Handle leading/trailing CLI status lines around JSON payload safely (guard `start <= end`).
        let start = stdout_str.find('{')?;
        let end = stdout_str.rfind('}')?;
        (start <= end)
            .then(|| serde_json::from_str(&stdout_str[start..=end]).ok())
            .flatten()
    })
}

pub(super) async fn refresh_claude_oauth(
    client: &Client,
    cred_path: &Path,
    prev_access: &str,
    prev_refresh: &str,
) -> Option<(String, Option<String>)> {
    if oauth_refresh_disabled() {
        return None;
    }
    let async_key = format!("claude-auth:{}", normalize_cmp(cred_path));
    let _async_guard = oauth_refresh_lock(&async_key).lock_owned().await;

    let path_bg = cred_path.to_path_buf();
    let prev_acc_bg = prev_access.to_string();
    let prev_ref_bg = prev_refresh.to_string();
    let (_lock, adopted) = tokio::task::spawn_blocking(move || {
        let Ok(lock) = FileLock::acquire(&path_bg, Duration::from_secs(5)) else {
            return None;
        };
        let mut adopted = None;
        if let Ok(raw) = read_file_to_string_bounded(&path_bg, MAX_SMALL_JSON_BYTES)
            && let Ok(root) = serde_json::from_str::<Value>(&raw)
        {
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

    let path_save = cred_path.to_path_buf();
    let prev_acc_s = prev_access.to_string();
    let prev_ref_s = prev_refresh.to_string();
    let new_acc_s = new_access.clone();
    let new_ref_s = new_refresh.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(raw) = read_file_to_string_bounded(&path_save, MAX_SMALL_JSON_BYTES)
            && let Ok(mut root) = serde_json::from_str::<Value>(&raw)
        {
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
    })
    .await;
    Some((new_access, new_refresh))
}

pub(super) fn parse_cached_card(item: &Value) -> Option<QuotaCard> {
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
    let raw_badge = item.get("badge").and_then(|v| v.as_str()).map(|s| s.to_string());
    let badge = if provider == "codex" {
        crate::providers::quota_tokens::normalize_codex_plan(raw_badge.as_deref())
    } else {
        raw_badge
    };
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
                        .unwrap_or(match lbl.as_str() {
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
    let source = item
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("cache")
        .to_string();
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
        source,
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

pub(super) fn error_vault_card(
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

pub(super) fn build_agy_isolated_token_files(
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

pub(super) async fn fetch_single_imported_antigravity(
    paths: &AppPaths,
    acc: &accounts::ImportedProviderAccount,
    now: DateTime<Utc>,
) -> QuotaCard {
    let Some(exe) = find_agy_executable() else {
        return error_vault_card(acc, "agy_cli_unavailable", now);
    };
    let allow_refresh = !paths.isolated_data_root && !oauth_refresh_disabled();
    let _async_guard = oauth_refresh_lock(&format!("vault-agy:{}", acc.account_id))
        .lock_owned()
        .await;

    // Acquire per-account cross-process FileLock before reloading stored credentials and hold it
    // through `agy.exe` + rotated-token persistence so App & CLI never race on single-use grants.
    let lock_hash = &sha256_hex(acc.account_id.as_bytes())[..16];
    let lock_target = paths.data_dir.join(format!("vault-agy-oauth-{lock_hash}.lock"));
    let paths_reload = paths.clone();
    let aid_reload = acc.account_id.clone();
    let (_refresh_lock, live_acc) = if allow_refresh {
        let Some((lock, reloaded)) = tokio::task::spawn_blocking(move || {
            let Ok(lock) = FileLock::acquire(&lock_target, Duration::from_secs(5)) else {
                return None;
            };
            let reloaded = accounts::read_imported_provider_accounts(&paths_reload)
                .ok()
                .and_then(|mut m| m.remove(&aid_reload));
            Some((lock, reloaded))
        })
        .await
        .ok()
        .flatten()
        else {
            return error_vault_card(acc, "refresh_busy", now);
        };
        (Some(lock), reloaded.unwrap_or_else(|| acc.clone()))
    } else {
        let reloaded = tokio::task::spawn_blocking(move || {
            accounts::read_imported_provider_accounts(&paths_reload)
                .ok()
                .and_then(|mut m| m.remove(&aid_reload))
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| acc.clone());
        (None, reloaded)
    };

    let tmp_dir = std::env::temp_dir()
        .join(format!("ztb-agy-quota-{}", uuid::Uuid::new_v4().simple()));
    let _guard = TempDirGuard(tmp_dir.clone());
    let tmp_stage = tmp_dir.clone();
    let mut acc_stage = live_acc.clone();
    if !allow_refresh {
        // Prevent `agy.exe` from consuming or rotating a live refresh_token in isolated mode.
        acc_stage.refresh_token.clear();
    }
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

    // Persist any access/refresh token rotated by `agy.exe` back into our own DPAPI vault
    // while still holding `_refresh_lock`, and immediately scrub the staged plaintext token file.
    let tok_after = token_path.clone();
    let paths_rot = paths.clone();
    let aid_rot = live_acc.account_id.clone();
    let prev_at = live_acc.access_token.clone();
    let prev_rt = live_acc.refresh_token.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if allow_refresh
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
        } else if stderr_l.contains("eligibility") || stderr_l.contains("ineligible") {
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
pub(super) async fn fetch_copilot_with_token(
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
    c.subscription_active_until = subscription_until(&body);
    c.benefits = QuotaBenefits::from_usage(&body);
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    Ok(c)
}

pub(super) async fn fetch_single_imported_copilot(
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

pub(super) fn is_allowed_grok_token_endpoint(raw: &str) -> bool {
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

pub(super) async fn fetch_single_imported_grok(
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
        // Acquire cross-process per-account FileLock before checking for already-rotated tokens
        // and hold it across token exchange + vault commit so App & CLI never double-consume grants.
        let lock_hash = &sha256_hex(acc.account_id.as_bytes())[..16];
        let lock_target = paths.data_dir.join(format!("vault-grok-oauth-{lock_hash}.lock"));
        let paths_chk = paths.clone();
        let aid_chk = acc.account_id.clone();
        let prev_at = acc.access_token.clone();
        let prev_rt = acc.refresh_token.clone();
        let pre_res = tokio::task::spawn_blocking(move || {
            let Ok(lock) = FileLock::acquire(&lock_target, Duration::from_secs(5)) else {
                return None;
            };
            let adopted = accounts::read_imported_provider_accounts(&paths_chk)
                .ok()
                .and_then(|mut m| m.remove(&aid_chk))
                .and_then(|disk| {
                    if !disk.access_token.is_empty()
                        && (disk.access_token != prev_at || disk.refresh_token != prev_rt)
                    {
                        Some(disk.access_token)
                    } else {
                        None
                    }
                });
            Some((lock, adopted))
        })
        .await
        .ok()
        .flatten();
        if let Some((_refresh_lock, adopted)) = pre_res {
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
pub(super) async fn fetch_cursor_with_token(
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

pub(super) async fn fetch_single_imported_cursor(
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

pub(super) fn merge_cockpit_cards(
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
pub(super) fn parse_agy_usage_windows(val: &Value) -> Vec<QuotaWindow> {
    parse_agy_usage_windows_at(val, Utc::now())
}

pub(super) fn parse_agy_usage_windows_at(val: &Value, now: DateTime<Utc>) -> Vec<QuotaWindow> {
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

pub(super) fn parse_agy_usage_text_fallback(text: &str) -> Vec<QuotaWindow> {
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

pub(super) fn clean_claude_plan(raw: &str) -> String {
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

pub(super) fn read_claude_config_email() -> Option<String> {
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

pub(super) fn find_agy_executable() -> Option<PathBuf> {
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

pub(super) fn find_grok_executable(grok_dir: &Path) -> Option<PathBuf> {
    let direct = grok_dir.join("bin").join("grok.exe");
    if direct.is_file() {
        return Some(direct);
    }
    find_executable("grok.exe")
}

pub(super) fn read_grok_cached_plan(grok_dir: &Path) -> Option<String> {
    for name in ["settings_cache.json", "settings.json"] {
        if let Ok(raw) = read_file_to_string_bounded(&grok_dir.join(name), MAX_SMALL_JSON_BYTES)
            && let Ok(v) = serde_json::from_str::<Value>(&raw)
            && let Some(p) = find_string_recursive(&v, &["plan", "planName", "tier", "subscriptionTier"])
        {
            return Some(p);
        }
    }
    None
}

pub(super) fn read_grok_auth_token(auth_path: &Path) -> (Option<String>, Option<String>, Option<String>) {
    if let Ok(raw) = read_file_to_string_bounded(auth_path, MAX_SMALL_JSON_BYTES)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
    {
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
    let env_tok = std::env::var("GROK_OAUTH_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (env_tok, None, None)
}

pub(super) async fn refresh_grok_token(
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
        if let Ok(raw) = read_file_to_string_bounded(&path_save, MAX_SMALL_JSON_BYTES)
            && let Ok(mut root) = serde_json::from_str::<Value>(&raw)
        {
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
            if patch_obj(&mut root, &prev_tok_s, &new_tok_s, new_rt.as_deref())
                && let Ok(bytes) = serde_json::to_vec_pretty(&root)
            {
                let _ = atomic_write_unlocked(&path_save, &bytes);
            }
        }
    })
    .await;
    Some(new_tok)
}

pub(super) fn parse_grok_billing_card(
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

pub(super) fn read_copilot_oauth_token() -> Option<String> {
    let candidates = [
        appdata_roaming().join("GitHub Copilot").join("hosts.json"),
        appdata_local().join("github-copilot").join("hosts.json"),
        user_home().join(".config").join("github-copilot").join("hosts.json"),
        user_home().join(".config").join("github-copilot").join("apps.json"),
    ];
    for p in candidates {
        if let Ok(raw) = read_file_to_string_bounded(&p, MAX_SMALL_JSON_BYTES)
            && let Ok(v) = serde_json::from_str::<Value>(&raw)
            && let Some(tok) = find_string_recursive(&v, &["oauth_token", "token"])
        {
            return Some(tok);
        }
    }
    None
}

pub(super) fn read_provider_api_key(paths: &AppPaths, provider: &str, env_var: &str) -> Option<String> {
    if let Ok(v) = std::env::var(env_var)
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
    }
    let acc_p = paths
        .data_dir
        .join("providers")
        .join(provider)
        .join("accounts.json");
    if let Ok(raw) = read_file_to_string_bounded(&acc_p, MAX_SMALL_JSON_BYTES)
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
        && let Some(k) = find_string_recursive(&v, &["apiKey", "api_key", "key", "token"])
    {
        return Some(k);
    }
    if provider == "opencode" {
        let oc_p = user_home()
            .join(".local")
            .join("share")
            .join("opencode")
            .join("auth.json");
        if let Ok(raw) = read_file_to_string_bounded(&oc_p, MAX_SMALL_JSON_BYTES)
            && let Ok(v) = serde_json::from_str::<Value>(&raw)
            && let Some(k) = find_string_recursive(&v, &["key", "apiKey", "access_token"])
        {
            return Some(k);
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

pub(super) fn read_xai_credentials(paths: &AppPaths) -> Option<(String, String)> {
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

pub(super) fn resolve_deepseek_api_key(paths: &AppPaths) -> Option<String> {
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
    if let Ok(v) = std::env::var(&env_name)
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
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

pub(super) fn find_string_recursive(val: &Value, keys: &[&str]) -> Option<String> {
    match val {
        Value::Object(map) => {
            for &k in keys {
                if let Some(s) = map.get(k).and_then(|v| v.as_str())
                    && !s.trim().is_empty()
                {
                    return Some(s.trim().to_string());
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
pub(super) fn enrich_cards_with_history_and_pace(paths: &AppPaths, cards: &mut [QuotaCard], now: DateTime<Utc>) {
    let parsed_cache = read_file_to_string_bounded(&paths.quota_cache_path(), MAX_STORE_FILE_BYTES)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let codex_reset_history: Map<String, Value> = parsed_cache
        .as_ref()
        .and_then(|v| v.get("codexResetHistory").and_then(|h| h.as_object()).cloned())
        .unwrap_or_default();
    let provider_reset_history: Map<String, Value> = parsed_cache
        .as_ref()
        .and_then(|v| v.get("resetHistory").and_then(|h| h.as_object()).cloned())
        .unwrap_or_default();
    let rate_hist = QuotaRateHistory::load(paths);
    let token_tracker = CodexQuotaTokenTracker::load(paths);
    enrich_cards_with_map(
        cards,
        &codex_reset_history,
        Some(&provider_reset_history),
        Some(&rate_hist),
        Some(&token_tracker),
        now,
    );
}

pub(super) fn enrich_cards_with_map(
    cards: &mut [QuotaCard],
    codex_reset_history: &Map<String, Value>,
    provider_reset_history: Option<&Map<String, Value>>,
    rate_history: Option<&QuotaRateHistory>,
    token_tracker: Option<&CodexQuotaTokenTracker>,
    now: DateTime<Utc>,
) {
    for card in cards.iter_mut() {
        let sel = card.selector.as_deref().unwrap_or(&card.key).to_string();
        let cap_ref = card.captured_at.unwrap_or(now);
        for w in &mut card.windows {
            if w.duration_seconds <= 0 {
                w.duration_seconds =
                    infer_window_duration_for(&card.provider, &w.label, w.resets_at, cap_ref);
            }
        }
        let siblings = card.windows.clone();
        // Prepare a read-only card snapshot for AGY `QuotaRateHistory` backfill without borrow conflict.
        let card_for_backfill = (card.provider == "antigravity"
            && rate_history.is_some()
            && card.windows.iter().any(|w| w.previous_reset.is_none()))
        .then(|| card.clone());

        for w in &mut card.windows {
            if w.previous_reset.is_none() {
                let ticks = window_duration_ticks(&w.label, w.duration_seconds);
                if card.provider == "codex" {
                    w.previous_reset = lookup_codex_previous_reset_checked(
                        codex_reset_history,
                        &sel,
                        &w.label,
                        ticks,
                        card.badge.as_deref(),
                        card.captured_at,
                    );
                } else {
                    w.previous_reset = provider_reset_history
                        .and_then(|prh| {
                            lookup_provider_previous_reset(
                                prh,
                                &card.provider,
                                &sel,
                                &w.label,
                                ticks,
                                card.captured_at,
                            )
                        })
                        .or_else(|| {
                            card_for_backfill.as_ref().and_then(|snap_card| {
                                rate_history.and_then(|rh| {
                                    backfill_agy_previous_reset_from_rate_history(rh, snap_card, w)
                                })
                            })
                        });
                }
            }
            if card.provider == "codex"
                && let Some(tracker) = token_tracker
            {
                w.token_estimate = tracker.estimate_for(
                    &card.key,
                    card.selector.as_deref(),
                    &w.label,
                    w.duration_seconds,
                    w.resets_at,
                );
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

pub(super) fn infer_window_duration_secs(label: &str) -> i64 {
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

pub(super) fn infer_window_duration_for(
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
pub(super) fn compute_pace_hint(w: &QuotaWindow, now: DateTime<Utc>) -> Option<String> {
    compute_pace_info_observed(w, &[], &[], None, now).map(|p| p.label_zh)
}
