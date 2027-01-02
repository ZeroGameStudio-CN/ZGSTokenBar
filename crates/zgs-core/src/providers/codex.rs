use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::{Map, Value};

use crate::activity::{jwt_claim_string, jwt_openai_account_id};
use crate::paths::{
    AppPaths, FileLock, atomic_write_unlocked, codex_account_selector, hash_usage_identity,
    mask_email, normalize_cmp, sha256_hex, stable_card_key,
};
use crate::providers::quota_tokens::{
    CodexQuotaTokenTracker, QuotaTokenEstimate, normalize_codex_plan,
};
use crate::providers::strategy::{
    CodexResetCards, QuotaRateHistory, update_codex_reset_history, update_provider_reset_history,
};
use crate::scanner::parse_ts;

use super::http::{
    MAX_PROVIDER_JSON_BYTES, MAX_SMALL_JSON_BYTES, MAX_STORE_FILE_BYTES, oauth_refresh_disabled,
    oauth_refresh_lock, read_bytes_bounded, read_file_to_string_bounded, read_json_bounded,
    sanitize_network_error,
};
use super::vault_fetch::{
    enrich_cards_with_history_and_pace, enrich_cards_with_map, infer_window_duration_secs,
    parse_cached_card,
};
use super::{
    QuotaBenefits, QuotaCard, QuotaWindow, accounts, credit_amount, quota_calibration,
    subscription_until,
};

pub(super) fn save_and_enrich_quota_cache(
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
    let (mut codex_reset_hist, mut provider_reset_hist, cache_write_protected): (
        Map<String, Value>,
        Map<String, Value>,
        bool,
    ) = if !path.exists() {
        (Map::new(), Map::new(), false)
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
                v.get("resetHistory")
                    .and_then(|h| h.as_object())
                    .cloned()
                    .unwrap_or_default(),
                false,
            ),
            None => (Map::new(), Map::new(), true),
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
            &codex_reset_hist,
            now,
        );
    }
    if tracker_dirty {
        token_tracker.save(paths);
    }

    update_codex_reset_history(&mut codex_reset_hist, cards, now);
    update_provider_reset_history(&mut provider_reset_hist, cards, Some(&rate_hist), now);
    enrich_cards_with_map(
        cards,
        &codex_reset_hist,
        Some(&provider_reset_hist),
        Some(&rate_hist),
        Some(&token_tracker),
        now,
    );

    if !cache_write_protected {
        let root = serde_json::json!({
            "cards": cards,
            "capturedAt": now,
            "codexResetHistory": codex_reset_hist,
            "resetHistory": provider_reset_hist,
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
    if let Some(root_val) = cached_root.as_mut()
        && let Some(arr) = root_val.get("cards").and_then(|c| c.as_array())
    {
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
                if disk_patched
                    && let Ok(bytes) = serde_json::to_vec(root_val)
                {
                    let _ = atomic_write_unlocked(&path, &bytes);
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
                        }) && w.token_estimate != dw.token_estimate
                        {
                            w.token_estimate = dw.token_estimate.clone();
                            caller_changed = true;
                        }
                    }
                }
                return caller_changed;
            }
    }

    // Fallback when `quota-cache.json` does not yet exist on disk: update caller cards & tracker only.
    type CardTelemetryState = (
        Option<i64>,
        Option<String>,
        Option<String>,
        Vec<Option<QuotaTokenEstimate>>,
    );
    let before: Vec<CardTelemetryState> = cards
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
pub(super) struct CodexCred {
    pub(super) key: String,
    pub(super) selector: String,
    pub(super) account_id: Option<String>,
    pub(super) email: Option<String>,
    pub(super) plan: Option<String>,
    pub(super) access_token: String,
    pub(super) refresh_token: Option<String>,
    pub(super) client_id: String,
    pub(super) auth_file: Option<PathBuf>,
    pub(super) imported: bool,
    pub(super) cockpit_linked: bool,
    pub(super) cockpit_snapshot: Option<accounts::CockpitCodexSnapshot>,
    pub(super) active: bool,
    pub(super) source: String,
}

pub(super) fn collect_codex_credentials(paths: &AppPaths) -> Vec<CodexCred> {
    let mut out = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut cockpit_snaps = accounts::read_cockpit_codex_snapshots(paths);

    // 1) Interactive bridge homes + default ~/.codex
    for home in paths.discover_codex_homes() {
        let auth_path = home.join("auth.json");
        if let Some(mut c) = read_codex_auth_file(&auth_path, true) {
            let dedup = c.account_id.clone().unwrap_or_else(|| c.key.clone());
            if seen_ids.insert(dedup) {
                if let Some(aid) = c.account_id.as_deref()
                    && let Some(snap) = cockpit_snaps.remove(aid)
                {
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
                c.plan = normalize_codex_plan(c.plan.as_deref());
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
                    plan: normalize_codex_plan(plan.as_deref()),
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

fn read_codex_auth_file(path: &Path, active: bool) -> Option<CodexCred> {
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
        auth_file: Some(path.to_path_buf()),
        imported: false,
        cockpit_linked: false,
        cockpit_snapshot: None,
        active,
        source: "local".into(),
    })
}

pub(super) fn load_cached_cards_with_creds(
    paths: &AppPaths,
    creds: &[CodexCred],
    _now: DateTime<Utc>,
) -> (Vec<QuotaCard>, Map<String, Value>, Map<String, Value>) {
    let mut cards = Vec::new();
    let mut codex_reset_history = Map::new();
    let mut provider_reset_history = Map::new();
    if let Ok(raw) = read_file_to_string_bounded(&paths.quota_cache_path(), MAX_STORE_FILE_BYTES)
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(arr) = v.get("cards").and_then(|c| c.as_array()) {
            for item in arr {
                if let Some(card) = parse_cached_card(item) {
                    cards.push(card);
                }
            }
        }
        if let Some(rh) = v.get("codexResetHistory").and_then(|h| h.as_object()) {
            codex_reset_history = rh.clone();
        }
        if let Some(rh) = v.get("resetHistory").and_then(|h| h.as_object()) {
            provider_reset_history = rh.clone();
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
        if c.provider == "codex"
            && c.identity_hash.is_none()
            && let Some(sel) = c.selector.as_deref()
            && let Some(h) = codex_hashes.get(sel)
        {
            c.identity_hash = Some(h.clone());
        }
    }
    (cards, codex_reset_history, provider_reset_history)
}

pub(super) async fn fetch_single_codex(
    client: &Client,
    paths: &AppPaths,
    mut cred: CodexCred,
    prev_card: Option<&QuotaCard>,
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
            .header("Cache-Control", "no-cache")
            .header("Pragma", "no-cache")
            .header("User-Agent", "codex-cli");
        if let Some(aid) = &c.account_id {
            req = req.header("ChatGPT-Account-Id", aid);
        }
        req.send()
    };

    let mut resp_res = send_usage(&cred).await;
    if let Ok(r) = &resp_res
        && r.status().as_u16() == 401
        && can_refresh
        && !tried_refresh
    {
        let (updated, _) = refresh_codex_cred(client, paths, &mut cred).await;
        if updated {
            resp_res = send_usage(&cred).await;
        }
    }

    let make_fallback_or_error = |cred: CodexCred, err_msg: String| -> QuotaCard {
        // Fallback to fresh local Cockpit decrypted Codex quota snapshot (within 7 days)
        // so Cockpit-managed / expired-token accounts still show accurate quota windows —
        // unless this is a transient non-auth error and `prev_card` is already fresher than
        // Cockpit's snapshot (preventing hours-old Cockpit snapshots from overwriting live data).
        if let Some(card) = build_codex_card_from_cockpit_snapshot(&cred, now) {
            let prev_is_fresher = !super::http::is_auth_error_text(&err_msg)
                && prev_card.is_some_and(|prev| {
                    !prev.windows.is_empty()
                        && prev.selector.as_deref() == Some(cred.selector.as_str())
                        && prev
                            .captured_at
                            .is_some_and(|pt| card.captured_at.is_none_or(|ct| pt >= ct))
                });
            if !prev_is_fresher {
                return card;
            }
        }
        let mut c = QuotaCard::new_base(cred.key, "codex", "Codex", "#45bfa3", cred.source);
        c.badge = normalize_codex_plan(cred.plan.as_deref());
        c.active = cred.active;
        c.account_hint = cred.email.as_deref().map(mask_email);
        c.selector = Some(cred.selector);
        c.identity_hash = hash_usage_identity(cred.email.as_deref());
        c.attempted_at = Some(now);
        c.error = Some(err_msg);
        c
    };

    let resp = match resp_res {
        Ok(r) if r.status().is_success() => r,
        other => {
            let err_msg = match other {
                Ok(r) => format!("HTTP {}", r.status().as_u16()),
                Err(e) => sanitize_network_error(&e),
            };
            return Some(make_fallback_or_error(cred, err_msg));
        }
    };
    let Some(body) = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await else {
        return Some(make_fallback_or_error(cred, "decode error".to_string()));
    };
    let (plan, mut reset_cards, windows, credits_balance, sub_until) =
        parse_codex_usage_payload(&body, cred.plan.clone());
    if reset_cards
        .as_ref()
        .is_some_and(|rc| rc.available_count > 0 && rc.next_expiry.is_none())
        && let Some(detail) = fetch_codex_reset_credits_detail(client, &cred).await
    {
        reset_cards = Some(detail);
    }
    let (profile_stats, sub_fetch) = tokio::join!(
        fetch_codex_profile_stats(client, &cred),
        fetch_codex_subscription(client, &cred),
    );

    let mut benefits = QuotaBenefits::from_usage(&body);
    let mut final_sub_until = sub_until;
    if final_sub_until.is_some() {
        benefits.subscription_source = Some("provider".into());
    }
    match sub_fetch {
        CodexSubscriptionFetch::Active(info) => {
            final_sub_until = info.active_until.or(final_sub_until);
            benefits.subscription_will_renew = info.will_renew;
            benefits.subscription_renew_cycle = info.billing_period;
            benefits.subscription_source = Some("provider".into());
        }
        CodexSubscriptionFetch::Inactive => {
            // Authoritative inactive response clears any stale paid end date.
            final_sub_until = None;
            benefits.subscription_will_renew = None;
            benefits.subscription_renew_cycle = None;
            benefits.subscription_source = None;
        }
        CodexSubscriptionFetch::Failed => {
            if final_sub_until.is_none()
                && plan.as_deref().is_none_or(|p| !p.eq_ignore_ascii_case("free"))
                && let Some(prev) = prev_card
            {
                let id_hash = hash_usage_identity(cred.email.as_deref());
                let same_acct = prev.selector.as_deref() == Some(cred.selector.as_str())
                    && prev.identity_hash == id_hash;
                if same_acct
                    && prev.subscription_active_until.is_some()
                    && prev.benefits.subscription_source.as_deref() != Some("manual")
                {
                    final_sub_until = prev.subscription_active_until;
                    benefits.subscription_will_renew = prev.benefits.subscription_will_renew;
                    benefits.subscription_renew_cycle = prev.benefits.subscription_renew_cycle.clone();
                    benefits.subscription_source = prev
                        .benefits
                        .subscription_source
                        .clone()
                        .or_else(|| Some("provider".into()));
                }
            }
        }
    }

    let mut c = QuotaCard::new_base(cred.key, "codex", "Codex", "#45bfa3", cred.source);
    c.badge = normalize_codex_plan(plan.as_deref());
    c.active = cred.active;
    c.account_hint = cred.email.as_deref().map(mask_email);
    c.selector = Some(cred.selector);
    c.identity_hash = hash_usage_identity(cred.email.as_deref());
    c.windows = windows;
    c.credits_balance = credits_balance;
    c.subscription_active_until = final_sub_until;
    c.benefits = benefits;
    c.reset_cards = reset_cards;
    c.account_lifetime_tokens = profile_stats.as_ref().map(|s| s.lifetime_tokens);
    c.captured_at = Some(now);
    c.attempted_at = Some(now);
    Some(c)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CodexSubscriptionInfo {
    pub(super) active_until: Option<DateTime<Utc>>,
    pub(super) will_renew: Option<bool>,
    pub(super) billing_period: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CodexSubscriptionFetch {
    Active(CodexSubscriptionInfo),
    Inactive,
    Failed,
}

async fn fetch_codex_subscription(client: &Client, cred: &CodexCred) -> CodexSubscriptionFetch {
    let mut req = client
        .get("https://chatgpt.com/backend-api/subscriptions")
        .timeout(Duration::from_secs(6))
        .header("Authorization", format!("Bearer {}", cred.access_token))
        .header("Accept", "application/json")
        .header("Cache-Control", "no-cache")
        .header("User-Agent", "codex-cli");
    if let Some(aid) = &cred.account_id {
        req = req
            .query(&[("account_id", aid.as_str())])
            .header("ChatGPT-Account-Id", aid);
    }
    let Ok(resp) = req.send().await else {
        return CodexSubscriptionFetch::Failed;
    };
    if !resp.status().is_success() {
        return CodexSubscriptionFetch::Failed;
    }
    let Some(body) = read_json_bounded(resp, MAX_PROVIDER_JSON_BYTES).await else {
        return CodexSubscriptionFetch::Failed;
    };
    parse_codex_subscription(&body)
}

pub(super) fn parse_codex_subscription(body: &Value) -> CodexSubscriptionFetch {
    let is_active = body.get("is_active").and_then(Value::as_bool);
    let ent_active = body
        .pointer("/entitlement/has_active_subscription")
        .and_then(Value::as_bool);
    if is_active == Some(false) || (is_active.is_none() && ent_active == Some(false)) {
        return CodexSubscriptionFetch::Inactive;
    }
    let active_until = parse_ts(body.get("active_until"))
        .or_else(|| parse_ts(body.pointer("/entitlement/renews_at")))
        .or_else(|| parse_ts(body.pointer("/entitlement/cancels_at")))
        .or_else(|| parse_ts(body.pointer("/entitlement/expires_at")));
    let Some(until) = active_until else {
        return if is_active == Some(true) || ent_active == Some(true) {
            CodexSubscriptionFetch::Failed
        } else {
            CodexSubscriptionFetch::Inactive
        };
    };
    let will_renew = body
        .get("will_renew")
        .and_then(Value::as_bool)
        .or_else(|| body.pointer("/last_active_subscription/will_renew").and_then(Value::as_bool));
    let billing_period = body
        .get("billing_period")
        .or_else(|| body.pointer("/entitlement/billing_period"))
        .and_then(Value::as_str)
        .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
            "monthly" | "month" => Some("monthly".to_string()),
            "yearly" | "annual" | "year" => Some("yearly".to_string()),
            _ => None,
        });
    CodexSubscriptionFetch::Active(CodexSubscriptionInfo {
        active_until: Some(until),
        will_renew,
        billing_period,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CodexProfileStats {
    pub(super) lifetime_tokens: i64,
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

pub(super) fn parse_codex_profile_stats(body: &Value) -> Option<CodexProfileStats> {
    let stats = body.get("stats")?.as_object()?;
    let lifetime_tokens = stats
        .get("lifetime_tokens")
        .and_then(|v| v.as_i64())
        .filter(|&v| v >= 0)?;
    Some(CodexProfileStats { lifetime_tokens })
}

pub(super) type ParsedCodexUsagePayload = (
    Option<String>,
    Option<CodexResetCards>,
    Vec<QuotaWindow>,
    Option<f64>,
    Option<DateTime<Utc>>,
);

pub(super) fn parse_codex_usage_payload(
    body: &Value,
    fallback_plan: Option<String>,
) -> ParsedCodexUsagePayload {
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
        if let Some(w) = rl.get(key)
            && let Some(parsed) = parse_codex_window(w)
            && !windows.iter().any(|x: &QuotaWindow| x.label == parsed.label)
        {
            windows.push(parsed);
        }
    }
    windows.sort_by_key(|w| w.duration_seconds);
    (plan, reset_cards, windows, credits_balance, sub_until)
}

pub(super) fn build_codex_card_from_cockpit_snapshot(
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
    if let Some(raw_aid) = raw.get("account_id").and_then(|v| v.as_str())
        && raw_aid != snap.account_id
    {
        return None;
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
    if reset_cards.is_none()
        && let Some(avail) = snap.reset_credits_available
    {
        reset_cards = Some(CodexResetCards {
            available_count: avail,
            applicable_count: None,
            next_expiry: snap
                .reset_credits_next_expiry
                .filter(|&e| e > now && avail > 0),
        });
    }
    let mut c = QuotaCard::new_base(cred.key.clone(), "codex", "Codex", "#45bfa3", "cockpit-snapshot");
    c.badge = normalize_codex_plan(plan.as_deref());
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

pub(super) fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    use base64::Engine as _;
    let payload_b64 = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = val.get("exp").and_then(|v| v.as_i64())?;
    DateTime::from_timestamp(exp, 0)
}

pub(super) fn is_token_fresher(candidate: &str, current: &str) -> bool {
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
        } else if imported
            && let (Some(aid), Ok(rows)) = (account_id_bg.as_deref(), accounts::read_imported_codex(&paths_bg))
            && let Some(disk) = rows.get(aid)
        {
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
pub(super) fn persist_local_codex_auth_rotation(
    auth_path: &Path,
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
    auth_path: &Path,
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
        if !root_refresh_only
            && let Some(nr) = new_refresh
        {
            obj.insert(ref_key.into(), Value::String(nr.to_string()));
        }
        if let Some(id) = new_id {
            obj.insert("id_token".into(), Value::String(id.to_string()));
        }
    }
    if root_refresh_only
        && let (Some(nr), Some(root_obj)) = (new_refresh, root.as_object_mut())
    {
        root_obj.insert("refresh_token".into(), Value::String(nr.to_string()));
    }
    if let Some(root_obj) = root.as_object_mut() {
        root_obj.insert("last_refresh".into(), Value::String(Utc::now().to_rfc3339()));
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&root) else {
        return false;
    };
    atomic_write_unlocked(auth_path, &bytes).is_ok()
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
            if let Some(st) = b.get("status").and_then(|v| v.as_str())
                && !st.eq_ignore_ascii_case("available")
                && !st.eq_ignore_ascii_case("active")
            {
                continue;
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
