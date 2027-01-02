mod imap;
mod parser;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dpapi::{ZeroizingBytes, dpapi_protect, dpapi_unprotect};
use crate::paths::{
    AppPaths, FileLock, atomic_write_locked, atomic_write_unlocked, mask_email, sha256_hex,
};
use crate::providers::accounts::collect_known_subscription_accounts;
use crate::providers::{MAX_STORE_FILE_BYTES, read_file_bytes_bounded, read_file_to_string_bounded};
use crate::settings::{AppSettings, SUBSCRIPTION_SOURCE_MANUAL, SUBSCRIPTION_SOURCE_MAIL_SYNC};

use self::imap::{ImapFetchRequest, fetch_billing_messages_readonly};
use self::parser::{ParsedSubscriptionEvent, parse_google_billing_email};

pub const MAIL_SYNC_MAX_ACCOUNTS: usize = 16;
pub const DEFAULT_LOOKBACK_DAYS: i64 = 120;

#[derive(Debug, Clone)]
pub struct MailSyncError {
    pub code: &'static str,
    pub message: String,
}

impl MailSyncError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Encrypted inside `%APPDATA%\ZGSTokenBar\mail-sync.v1.dpapi` (Win32 CurrentUser DPAPI).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncAccount {
    pub id: String,
    pub email: String,
    pub password: String,
    pub host: String,
    pub port: u16,
    pub mailbox: String,
    pub proxy: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl MailSyncAccount {
    pub fn summary(&self) -> MailSyncAccountSummary {
        MailSyncAccountSummary {
            id: self.id.clone(),
            label: mask_email(&self.email),
            host: self.host.clone(),
            port: self.port,
            mailbox: self.mailbox.clone(),
            proxy: redact_proxy_userinfo(&self.proxy),
            enabled: self.enabled,
            has_password: !self.password.is_empty(),
            updated_at: self.updated_at.clone(),
        }
    }
}

pub(crate) fn redact_proxy_userinfo(proxy: &str) -> String {
    let trimmed = proxy.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("auto")
        || trimmed.eq_ignore_ascii_case("direct")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return trimmed.to_string();
    }
    let (scheme_prefix, rest) = if let Some(idx) = trimmed.find("://") {
        (&trimmed[..idx + 3], &trimmed[idx + 3..])
    } else {
        ("", trimmed)
    };
    let (authority, tail) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let Some((_, hostport)) = authority.rsplit_once('@') else {
        return trimmed.to_string();
    };
    format!("{scheme_prefix}***@{hostport}{tail}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncAccountSummary {
    pub id: String,
    pub label: String,
    pub host: String,
    pub port: u16,
    pub mailbox: String,
    pub proxy: String,
    pub enabled: bool,
    pub has_password: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncWatermark {
    pub mailbox: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uidvalidity: Option<u32>,
    #[serde(default)]
    pub last_uid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncEventSummary {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub active_until: String,
    pub renew_cycle: String,
    pub event_kind: String,
    pub email_date: String,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_reason: Option<String>,
}

/// Non-secret persisted state (`%APPDATA%\ZGSTokenBar\mail-sync-state.json`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_checked_messages: usize,
    #[serde(default)]
    pub last_matched_events: usize,
    #[serde(default)]
    pub last_updated_accounts: usize,
    #[serde(default)]
    pub watermarks: BTreeMap<String, MailSyncWatermark>,
    #[serde(default)]
    pub recent_events: Vec<MailSyncEventSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncRunReport {
    pub dry_run: bool,
    pub force: bool,
    pub accounts_polled: usize,
    pub checked_messages: usize,
    pub matched_events: usize,
    pub updated_accounts: usize,
    pub errors: Vec<String>,
    pub events: Vec<MailSyncEventSummary>,
    pub synced_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct MailSyncConfigureInput {
    pub id: Option<String>,
    pub email: Option<String>,
    pub password: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub mailbox: Option<String>,
    pub proxy: Option<String>,
    pub account_enabled: Option<bool>,
}

pub fn mail_sync_account_id(email: &str) -> String {
    let norm = email.trim().to_ascii_lowercase();
    let h = sha256_hex(norm.as_bytes());
    format!("imap.{}", &h[..10])
}

pub fn infer_imap_host(email: &str) -> Option<&'static str> {
    let domain = email.trim().rsplit_once('@')?.1.to_ascii_lowercase();
    match domain.as_str() {
        "gmail.com" | "googlemail.com" => Some("imap.gmail.com"),
        "qq.com" | "foxmail.com" => Some("imap.qq.com"),
        "163.com" => Some("imap.163.com"),
        "126.com" => Some("imap.126.com"),
        "yeah.net" => Some("imap.yeah.net"),
        "outlook.com" | "hotmail.com" | "live.com" | "msn.com" => Some("outlook.office365.com"),
        "icloud.com" | "me.com" | "mac.com" => Some("imap.mail.me.com"),
        "fastmail.com" | "fastmail.fm" => Some("imap.fastmail.com"),
        _ => None,
    }
}

pub fn normalize_proxy_setting(raw: &str) -> Result<String, &'static str> {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("auto") {
        return Ok("auto".to_string());
    }
    if t.eq_ignore_ascii_case("direct") || t.eq_ignore_ascii_case("none") {
        return Ok("direct".to_string());
    }
    let normalized = if t.contains("://") {
        t.to_string()
    } else {
        format!("http://{t}")
    };
    imap::parse_proxy_endpoint(&normalized)
        .map_err(|_| "Expected proxy auto, direct, or http(s)://host:port.")?;
    Ok(normalized)
}

pub fn read_mail_sync_accounts(paths: &AppPaths) -> Result<Vec<MailSyncAccount>, MailSyncError> {
    let vault = paths.mail_sync_vault_path();
    if !vault.exists() {
        return Ok(Vec::new());
    }
    let encrypted = read_file_bytes_bounded(&vault, MAX_STORE_FILE_BYTES)
        .map_err(|e| MailSyncError::new("store_unavailable", e.to_string()))?;
    let plaintext = dpapi_unprotect(&encrypted)
        .map_err(|e| MailSyncError::new("store_unavailable", e.to_string()))?;
    serde_json::from_slice(&plaintext)
        .map_err(|_| MailSyncError::new("store_unavailable", "Corrupted mail-sync vault."))
}

fn write_mail_sync_accounts_unlocked(
    paths: &AppPaths,
    accounts: &[MailSyncAccount],
) -> Result<(), MailSyncError> {
    let vault = paths.mail_sync_vault_path();
    if accounts.is_empty() {
        if vault.exists() {
            fs::remove_file(&vault)
                .map_err(|e| MailSyncError::new("store_failed", e.to_string()))?;
        }
        return Ok(());
    }
    let bytes = ZeroizingBytes::new(
        serde_json::to_vec(accounts)
            .map_err(|e| MailSyncError::new("store_failed", e.to_string()))?,
    );
    let encrypted = dpapi_protect(&bytes)
        .map_err(|e| MailSyncError::new("store_failed", e.to_string()))?;
    atomic_write_unlocked(&vault, &encrypted)
        .map_err(|e| MailSyncError::new("store_failed", e.to_string()))
}

pub fn load_mail_sync_state(paths: &AppPaths) -> MailSyncState {
    read_file_to_string_bounded(&paths.mail_sync_state_path(), MAX_STORE_FILE_BYTES)
        .ok()
        .and_then(|raw| serde_json::from_str::<MailSyncState>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_mail_sync_state(paths: &AppPaths, state: &MailSyncState) {
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let _ = atomic_write_locked(&paths.mail_sync_state_path(), &bytes);
    }
}

pub fn has_enabled_mail_sync_accounts(paths: &AppPaths) -> bool {
    read_mail_sync_accounts(paths)
        .map(|list| list.iter().any(|a| a.enabled && !a.password.is_empty()))
        .unwrap_or(false)
}

pub fn configure_mail_sync_account(
    paths: &AppPaths,
    input: MailSyncConfigureInput,
    now: DateTime<Utc>,
) -> Result<MailSyncAccountSummary, MailSyncError> {
    let vault = paths.mail_sync_vault_path();
    let _lock = FileLock::acquire(&vault, Duration::from_secs(5))
        .map_err(|e| MailSyncError::new("store_busy", e.to_string()))?;
    let mut accounts = read_mail_sync_accounts(paths)?;

    let email_clean = input
        .email
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let existing_idx = if let Some(ref id) = input.id {
        accounts.iter().position(|a| a.id.eq_ignore_ascii_case(id.trim()))
    } else if let Some(ref em) = email_clean {
        let target_id = mail_sync_account_id(em);
        accounts
            .iter()
            .position(|a| a.id == target_id || a.email.eq_ignore_ascii_case(em))
    } else {
        None
    };

    let mut acc = if let Some(idx) = existing_idx {
        accounts[idx].clone()
    } else {
        let Some(em) = email_clean.clone() else {
            return Err(MailSyncError::new(
                "invalid_arguments",
                "Mailbox email (--email) is required when adding a new IMAP account.",
            ));
        };
        if !em.contains('@') || em.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(MailSyncError::new(
                "invalid_arguments",
                "Invalid email address.",
            ));
        }
        let host = match input.host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(h) => h.to_string(),
            None => infer_imap_host(&em)
                .ok_or_else(|| {
                    MailSyncError::new(
                        "invalid_arguments",
                        "Could not infer IMAP host for this domain; pass --host <imap.example.com>.",
                    )
                })?
                .to_string(),
        };
        MailSyncAccount {
            id: mail_sync_account_id(&em),
            email: em,
            password: String::new(),
            host,
            port: 993,
            mailbox: "auto".to_string(),
            proxy: "auto".to_string(),
            enabled: true,
            updated_at: None,
        }
    };

    if let Some(em) = email_clean {
        if !em.contains('@') || em.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(MailSyncError::new("invalid_arguments", "Invalid email address."));
        }
        acc.email = em.clone();
        acc.id = mail_sync_account_id(&em);
    }
    if let Some(pw) = input.password {
        let cleaned = pw.trim_end_matches(&['\r', '\n'][..]).to_string();
        if cleaned.is_empty() {
            return Err(MailSyncError::new(
                "invalid_arguments",
                "IMAP password / App Password cannot be empty.",
            ));
        }
        acc.password = cleaned;
    }
    if acc.password.is_empty() {
        return Err(MailSyncError::new(
            "invalid_arguments",
            "IMAP password / App Password is required for new mailboxes.",
        ));
    }
    if let Some(h) = input.host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if h.len() > 253
            || h.chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | ':' | '@'))
        {
            return Err(MailSyncError::new("invalid_arguments", "Invalid IMAP host."));
        }
        acc.host = h.to_string();
    }
    if let Some(p) = input.port {
        if p == 0 {
            return Err(MailSyncError::new("invalid_arguments", "Port must be 1..=65535."));
        }
        acc.port = p;
    }
    if let Some(mb) = input.mailbox.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if mb.chars().any(char::is_control) {
            return Err(MailSyncError::new("invalid_arguments", "Invalid mailbox name."));
        }
        acc.mailbox = mb.to_string();
    }
    if let Some(px) = input.proxy.as_deref() {
        acc.proxy = normalize_proxy_setting(px)
            .map_err(|m| MailSyncError::new("invalid_arguments", m))?;
    }
    if let Some(en) = input.account_enabled {
        acc.enabled = en;
    }
    acc.updated_at = Some(now.to_rfc3339());

    let summary = acc.summary();
    if let Some(idx) = existing_idx {
        let collides = accounts.iter().enumerate().any(|(i, other)| {
            i != idx
                && (other.id.eq_ignore_ascii_case(&acc.id)
                    || other.email.eq_ignore_ascii_case(&acc.email))
        });
        if collides {
            return Err(MailSyncError::new(
                "duplicate_account",
                "Another mail-sync account with this email already exists.",
            ));
        }
        accounts[idx] = acc;
    } else {
        if accounts.len() >= MAIL_SYNC_MAX_ACCOUNTS {
            return Err(MailSyncError::new(
                "capacity_exceeded",
                "Too many configured mail-sync accounts.",
            ));
        }
        accounts.push(acc);
    }
    write_mail_sync_accounts_unlocked(paths, &accounts)?;
    Ok(summary)
}

pub fn remove_mail_sync_accounts(
    paths: &AppPaths,
    id: Option<&str>,
    all: bool,
) -> Result<(usize, usize), MailSyncError> {
    let vault = paths.mail_sync_vault_path();
    let _lock = FileLock::acquire(&vault, Duration::from_secs(5))
        .map_err(|e| MailSyncError::new("store_busy", e.to_string()))?;
    let mut accounts = read_mail_sync_accounts(paths)?;
    let before = accounts.len();
    let mut removed_ids = Vec::new();
    if all {
        removed_ids.extend(accounts.iter().map(|a| a.id.clone()));
        accounts.clear();
    } else if let Some(target) = id.map(str::trim).filter(|s| !s.is_empty()) {
        accounts.retain(|a| {
            let keep = !a.id.eq_ignore_ascii_case(target);
            if !keep {
                removed_ids.push(a.id.clone());
            }
            keep
        });
    } else {
        return Err(MailSyncError::new(
            "invalid_arguments",
            "Specify --id <imap-id> or --all.",
        ));
    }
    let removed = before.saturating_sub(accounts.len());
    if removed > 0 {
        write_mail_sync_accounts_unlocked(paths, &accounts)?;
        let mut st = load_mail_sync_state(paths);
        for rid in &removed_ids {
            st.watermarks.remove(rid);
        }
        if accounts.is_empty() {
            st.last_error = None;
        }
        save_mail_sync_state(paths, &st);
    }
    Ok((removed, accounts.len()))
}

pub fn mail_sync_status_json(paths: &AppPaths, settings: &AppSettings) -> Value {
    let summaries: Vec<MailSyncAccountSummary> = read_mail_sync_accounts(paths)
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.summary())
        .collect();
    let state = load_mail_sync_state(paths);
    let configured = summaries.iter().any(|a| a.enabled && a.has_password);
    json!({
        "enabled": settings.mail_sync_enabled,
        "active": settings.mail_sync_enabled && configured,
        "configured": configured,
        "pollMinutes": settings.mail_sync_poll_minutes,
        "accounts": summaries,
        "state": state,
    })
}

pub async fn run_mail_sync(
    paths: &AppPaths,
    settings: &mut AppSettings,
    dry_run: bool,
    force: bool,
    lookback_days: i64,
    now: DateTime<Utc>,
) -> Result<(bool, MailSyncRunReport), MailSyncError> {
    let accounts: Vec<MailSyncAccount> = read_mail_sync_accounts(paths)?
        .into_iter()
        .filter(|a| a.enabled && !a.password.is_empty())
        .collect();
    if accounts.is_empty() {
        return Err(MailSyncError::new(
            "not_configured",
            "No enabled IMAP mail-sync account configured.",
        ));
    }

    let known = collect_known_subscription_accounts(paths);
    let mut state = load_mail_sync_state(paths);
    let since_date = (now - ChronoDuration::days(lookback_days.clamp(1, 365)))
        .with_timezone(&Local)
        .date_naive();

    let mut parsed_events: Vec<ParsedSubscriptionEvent> = Vec::new();
    let mut checked_messages = 0usize;
    let mut errors = Vec::new();
    let mut polled = 0usize;

    for acc in &accounts {
        polled += 1;
        let prev_wm = state.watermarks.get(&acc.id).cloned();
        let prev_uv = prev_wm.as_ref().and_then(|w| w.uidvalidity);
        let prev_uid = prev_wm.as_ref().map_or(0, |w| w.last_uid);

        match fetch_billing_messages_readonly(ImapFetchRequest {
            host: &acc.host,
            port: acc.port,
            proxy_mode: &acc.proxy,
            email: &acc.email,
            password: &acc.password,
            mailbox: &acc.mailbox,
            since: since_date,
            prev_uidvalidity: prev_uv,
            prev_last_uid: prev_uid,
            force_full_window: force,
        })
        .await
        {
            Ok(outcome) => {
                checked_messages += outcome.messages.len();
                for msg in &outcome.messages {
                    if let Some(ev) = parse_google_billing_email(
                        &msg.raw_headers,
                        &msg.raw_body,
                        msg.internal_date.as_deref(),
                        msg.uid,
                        Some(&acc.email),
                        &known,
                    ) {
                        parsed_events.push(ev);
                    }
                }
                if !dry_run {
                    state.watermarks.insert(
                        acc.id.clone(),
                        MailSyncWatermark {
                            mailbox: outcome.mailbox,
                            uidvalidity: outcome.uidvalidity,
                            last_uid: outcome.highest_uid,
                        },
                    );
                }
            }
            Err(err) => {
                errors.push(format!("{} ({}): {err}", mask_email(&acc.email), acc.host));
            }
        }
    }

    let (mutated, summaries) = apply_mail_sync_events(settings, parsed_events, dry_run, force, now);
    let updated_accounts = summaries.iter().filter(|e| e.applied).count();
    let report = MailSyncRunReport {
        dry_run,
        force,
        accounts_polled: polled,
        checked_messages,
        matched_events: summaries.len(),
        updated_accounts,
        errors: errors.clone(),
        events: summaries.clone(),
        synced_at: now.to_rfc3339(),
    };

    if !dry_run {
        state.last_sync_at = Some(now.to_rfc3339());
        state.last_error = if errors.is_empty() {
            None
        } else {
            Some(errors.join("; "))
        };
        state.last_checked_messages = checked_messages;
        state.last_matched_events = summaries.len();
        state.last_updated_accounts = updated_accounts;
        if !summaries.is_empty() {
            state.recent_events = summaries;
        }
        save_mail_sync_state(paths, &state);
    }

    Ok((mutated, report))
}

/// Deterministic offline sync from a directory of `.eml` files (for isolated CLI E2E acceptance).
pub fn run_mail_sync_from_fixture(
    paths: &AppPaths,
    settings: &mut AppSettings,
    fixture_dir: &Path,
    mailbox_email: Option<&str>,
    dry_run: bool,
    force: bool,
    now: DateTime<Utc>,
) -> Result<(bool, MailSyncRunReport), MailSyncError> {
    let entries = fs::read_dir(fixture_dir)
        .map_err(|e| MailSyncError::new("invalid_file", format!("Cannot read fixture dir: {e}")))?;
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("eml") || e.eq_ignore_ascii_case("txt"))
        })
        .collect();
    files.sort();

    let known = collect_known_subscription_accounts(paths);
    let mut parsed_events = Vec::new();
    let mut checked = 0usize;
    for (idx, path) in files.iter().enumerate() {
        let Ok(raw) = read_file_bytes_bounded(path, 512 * 1024) else {
            continue;
        };
        checked += 1;
        let (hdr, body) = split_raw_rfc822(&raw);
        if let Some(ev) = parse_google_billing_email(
            hdr,
            body,
            None,
            (idx + 1) as u32,
            mailbox_email,
            &known,
        ) {
            parsed_events.push(ev);
        }
    }

    let (mutated, summaries) = apply_mail_sync_events(settings, parsed_events, dry_run, force, now);
    let updated_accounts = summaries.iter().filter(|e| e.applied).count();
    let report = MailSyncRunReport {
        dry_run,
        force,
        accounts_polled: 1,
        checked_messages: checked,
        matched_events: summaries.len(),
        updated_accounts,
        errors: Vec::new(),
        events: summaries.clone(),
        synced_at: now.to_rfc3339(),
    };

    if !dry_run {
        let mut state = load_mail_sync_state(paths);
        state.last_sync_at = Some(now.to_rfc3339());
        state.last_error = None;
        state.last_checked_messages = checked;
        state.last_matched_events = summaries.len();
        state.last_updated_accounts = updated_accounts;
        if !summaries.is_empty() {
            state.recent_events = summaries;
        }
        save_mail_sync_state(paths, &state);
    }

    Ok((mutated, report))
}

fn split_raw_rfc822(raw: &[u8]) -> (&[u8], &[u8]) {
    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        return (&raw[..pos], &raw[pos + 4..]);
    }
    if let Some(pos) = raw.windows(2).position(|w| w == b"\n\n") {
        return (&raw[..pos], &raw[pos + 2..]);
    }
    (raw, &[])
}

pub(crate) fn apply_mail_sync_events(
    settings: &mut AppSettings,
    events: Vec<ParsedSubscriptionEvent>,
    dry_run: bool,
    force: bool,
    now: DateTime<Utc>,
) -> (bool, Vec<MailSyncEventSummary>) {
    // Keep strictly the latest event per canonical account key.
    let mut latest_by_key: BTreeMap<String, ParsedSubscriptionEvent> = BTreeMap::new();
    for ev in events {
        match latest_by_key.get(&ev.canonical_key) {
            Some(prev) if prev.email_date > ev.email_date => {}
            Some(prev) if prev.email_date == ev.email_date && prev.uid >= ev.uid => {}
            _ => {
                latest_by_key.insert(ev.canonical_key.clone(), ev);
            }
        }
    }

    let mut mutated = false;
    let mut out = Vec::new();
    for ev in latest_by_key.into_values() {
        let date_str = ev.active_until.format("%Y-%m-%d").to_string();
        let email_ts = ev.email_date.to_rfc3339();
        let existing = settings.account_subscriptions.get(&ev.canonical_key).or_else(|| {
            ev.aliases
                .iter()
                .find_map(|a| settings.account_subscriptions.get(a))
        });

        let mut skipped_reason: Option<String> = None;
        if let Some(prev) = existing
            && !force
        {
            let prev_source = prev
                .source
                .as_deref()
                .unwrap_or(SUBSCRIPTION_SOURCE_MANUAL);
            let prev_ref_ts = if prev_source == SUBSCRIPTION_SOURCE_MAIL_SYNC {
                prev.email_date
                    .as_deref()
                    .or(prev.updated_at.as_deref())
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc))
            } else {
                prev.updated_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc))
            };
            if prev.active_until == date_str && prev.renew_cycle == ev.renew_cycle {
                skipped_reason = Some("unchanged".into());
            } else if prev_ref_ts.is_some_and(|t| t >= ev.email_date) {
                skipped_reason = Some(if prev_source == SUBSCRIPTION_SOURCE_MAIL_SYNC {
                    "older_than_synced_email".into()
                } else {
                    "newer_manual_override".into()
                });
            }
        }

        let applied = if skipped_reason.is_some() {
            false
        } else if dry_run {
            true
        } else {
            let alias_refs: Vec<&str> = ev.aliases.iter().map(String::as_str).collect();
            match settings.set_mail_synced_subscription(
                &ev.canonical_key,
                &alias_refs,
                &date_str,
                &ev.renew_cycle,
                &email_ts,
                Some(now.to_rfc3339()),
            ) {
                Ok(_) => {
                    mutated = true;
                    true
                }
                Err(msg) => {
                    skipped_reason = Some(msg.to_string());
                    false
                }
            }
        };

        out.push(MailSyncEventSummary {
            key: ev.canonical_key,
            account_id: ev.account_id,
            label: ev.label,
            active_until: date_str,
            renew_cycle: ev.renew_cycle,
            event_kind: ev.event_kind,
            email_date: email_ts,
            applied,
            skipped_reason,
        });
    }

    (mutated, out)
}
