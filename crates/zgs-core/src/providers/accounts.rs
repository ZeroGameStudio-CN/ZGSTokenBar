use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dpapi::{decrypt_cockpit_envelope, dpapi_protect, dpapi_unprotect, read_cockpit_storage_key};
use crate::paths::{
    AppPaths, FileLock, atomic_write_locked, atomic_write_unlocked, codex_account_selector,
    hash_usage_identity, mask_email, provider_account_selector, sha256_hex,
};
use crate::providers::quota_calibration::ACCOUNT_TODAY_SOURCE_LOCAL_JSONL;
use crate::providers::quota_tokens::{CodexQuotaTokenTracker, QuotaTokenEstimate};
use crate::scanner::parse_ts;

pub const IMPORT_CAPACITY: usize = 64;
const PAGE_SIZE: usize = 12;

/// Stored inside `codex-imports.v1.dpapi` — PascalCase JSON matches existing .NET `ImportedCodexLogin`!
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct ImportedCodexLogin {
    pub account_id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub export_fingerprint: Option<String>,
    #[serde(default)]
    pub cockpit_linked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexResetReading {
    pub remaining_percent: f64,
    pub captured_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountWindow {
    pub label: String,
    pub used_percent: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub remaining_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_reset: Option<CodexResetReading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_estimate: Option<QuotaTokenEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_100_percent_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountRow {
    pub id: String,
    pub label: String,
    pub imported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<CodexAccountWindow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_today_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_today_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_today_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_lifetime_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_active_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_will_renew: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountsResult {
    pub accounts: Vec<CodexAccountRow>,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub skipped: usize,
    pub changed: usize,
    pub refresh_requested: bool,
}

#[derive(Debug, Clone)]
pub struct AccountsError {
    pub code: &'static str,
    pub message: String,
}

pub fn read_imported_codex(paths: &AppPaths) -> Result<BTreeMap<String, ImportedCodexLogin>, AccountsError> {
    let vault = paths.codex_imports_path();
    if !vault.exists() {
        return Ok(BTreeMap::new());
    }
    let encrypted = super::read_file_bytes_bounded(&vault, super::MAX_STORE_FILE_BYTES).map_err(|e| AccountsError {
        code: "store_unavailable",
        message: e.to_string(),
    })?;
    let plaintext = dpapi_unprotect(&encrypted).map_err(|e| AccountsError {
        code: "store_unavailable",
        message: e.to_string(),
    })?;
    let rows: Vec<ImportedCodexLogin> = serde_json::from_slice(&plaintext).map_err(|_| AccountsError {
        code: "store_unavailable",
        message: "Corrupted Codex account vault.".into(),
    })?;
    Ok(rows.into_iter().map(|r| (r.account_id.clone(), r)).collect())
}

fn write_imported_codex(
    paths: &AppPaths,
    rows: &BTreeMap<String, ImportedCodexLogin>,
) -> Result<(), AccountsError> {
    let vault = paths.codex_imports_path();
    if rows.is_empty() {
        if vault.exists() {
            fs::remove_file(&vault).map_err(|e| AccountsError {
                code: "store_failed",
                message: e.to_string(),
            })?;
        }
        return Ok(());
    }
    let list: Vec<&ImportedCodexLogin> = rows.values().collect();
    let bytes = crate::dpapi::ZeroizingBytes::new(serde_json::to_vec(&list).map_err(|e| AccountsError {
        code: "store_failed",
        message: e.to_string(),
    })?);
    let encrypted = dpapi_protect(&bytes).map_err(|e| AccountsError {
        code: "store_failed",
        message: e.to_string(),
    })?;
    atomic_write_unlocked(&vault, &encrypted).map_err(|e| AccountsError {
        code: "store_failed",
        message: e.to_string(),
    })
}

fn save_codex_selection(
    paths: &AppPaths,
    removed_ids: &[String],
    added: &[ImportedCodexLogin],
    upgrade_to_cockpit: bool,
) -> Result<(usize, BTreeMap<String, ImportedCodexLogin>), AccountsError> {
    let vault = paths.codex_imports_path();
    let _lock = FileLock::acquire(&vault, std::time::Duration::from_secs(5)).map_err(|e| AccountsError {
        code: "store_busy",
        message: e.to_string(),
    })?;
    let mut rows = read_imported_codex(paths)?;
    let mut changed = 0usize;
    for rem in removed_ids {
        if rows.remove(rem).is_some() {
            changed += 1;
        }
    }
    for login in added {
        if let Some(prev) = rows.get(&login.account_id) {
            if login.cockpit_linked {
                if prev.cockpit_linked {
                    if prev.email == login.email
                        && prev.plan == login.plan
                        && prev.access_token == login.access_token
                        && prev.refresh_token == login.refresh_token
                    {
                        continue;
                    }
                } else if !upgrade_to_cockpit {
                    continue;
                }
            } else if prev.cockpit_linked
                || prev == login
                || (prev.export_fingerprint.is_some()
                    && prev.export_fingerprint == login.export_fingerprint)
            {
                continue;
            }
        }
        rows.insert(login.account_id.clone(), login.clone());
        changed += 1;
    }
    if rows.len() > IMPORT_CAPACITY {
        return Err(AccountsError {
            code: "capacity_exceeded",
            message: "Too many selected accounts.".into(),
        });
    }
    if changed > 0 {
        write_imported_codex(paths, &rows)?;
    }
    Ok((changed, rows))
}

/// Parse Codex account entries from JSON backup files (array or single object).
fn parse_backup_files(files: &[String]) -> Result<(Vec<ImportedCodexLogin>, usize), AccountsError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = 0usize;
    for f in files {
        let raw = super::read_file_to_string_bounded(Path::new(f), super::MAX_STORE_FILE_BYTES)
            .map_err(|_| AccountsError {
                code: "invalid_file",
                message: format!("Cannot read import file: {f}"),
            })?;
        let val: Value = serde_json::from_str(&raw).map_err(|_| AccountsError {
            code: "invalid_file",
            message: format!("Invalid JSON in import file: {f}"),
        })?;
        let items: Vec<&Value> = match &val {
            Value::Array(arr) => arr.iter().collect(),
            Value::Object(obj) => {
                if let Some(arr) = obj.get("accounts").and_then(|v| v.as_array()) {
                    arr.iter().collect()
                } else {
                    vec![&val]
                }
            }
            _ => {
                skipped += 1;
                continue;
            }
        };
        for item in items {
            if let Some(login) = parse_codex_login_obj(item, false) {
                if seen.insert(login.account_id.clone()) {
                    out.push(login);
                }
            } else {
                skipped += 1;
            }
        }
    }
    Ok((out, skipped))
}

fn parse_codex_login_obj(obj: &Value, cockpit_linked: bool) -> Option<ImportedCodexLogin> {
    let tokens = obj.get("tokens").unwrap_or(obj);
    let auth_mode = obj
        .get("auth_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if auth_mode.eq_ignore_ascii_case("apikey") {
        return None;
    }
    let account_id = obj
        .get("account_id")
        .or_else(|| tokens.get("account_id"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    let access_token = tokens
        .get("access_token")
        .or_else(|| obj.get("access_token"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if account_id.is_empty() || access_token.is_empty() {
        return None;
    }
    let refresh_token = tokens
        .get("refresh_token")
        .or_else(|| obj.get("refresh_token"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let email = obj
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let plan = obj
        .get("plan_type")
        .or_else(|| obj.get("plan"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let fp = sha256_hex(format!("{account_id}\0{access_token}\0{refresh_token}").as_bytes());
    Some(ImportedCodexLogin {
        account_id,
        email,
        plan,
        access_token,
        refresh_token,
        client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
        updated_at: Some(Utc::now()),
        export_fingerprint: Some(fp),
        cockpit_linked,
    })
}

#[derive(Debug, Clone)]
pub struct CockpitCodexSnapshot {
    pub account_id: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
    pub raw_quota_data: Option<Value>,
    pub usage_updated_at: Option<DateTime<Utc>>,
    pub reset_credits_available: Option<i32>,
    pub reset_credits_next_expiry: Option<DateTime<Utc>>,
}

/// CAS-guarded OAuth token rotation into `codex-imports.v1.dpapi`.
/// Only writes if the stored account still matches `prev_access` / `prev_refresh` so concurrent
/// rotations by another process are never clobbered.
pub fn save_codex_token_rotation(
    paths: &AppPaths,
    account_id: &str,
    prev_access: &str,
    prev_refresh: &str,
    new_access: &str,
    new_refresh: Option<&str>,
) -> bool {
    if account_id.trim().is_empty() || new_access.trim().is_empty() {
        return false;
    }
    let vault = paths.codex_imports_path();
    let Ok(_lock) = FileLock::acquire(&vault, std::time::Duration::from_secs(3)) else {
        return false;
    };
    let Ok(mut rows) = read_imported_codex(paths) else {
        return false;
    };
    let Some(entry) = rows.get_mut(account_id) else {
        return false;
    };
    if entry.cockpit_linked
        || entry.access_token != prev_access
        || entry.refresh_token != prev_refresh
    {
        return false;
    }
    entry.access_token = new_access.trim().to_string();
    if let Some(nr) = new_refresh.map(str::trim).filter(|s| !s.is_empty()) {
        entry.refresh_token = nr.to_string();
    }
    entry.updated_at = Some(Utc::now());
    entry.export_fingerprint = Some(sha256_hex(
        format!("{}\0{}\0{}", entry.account_id, entry.access_token, entry.refresh_token).as_bytes(),
    ));
    write_imported_codex(paths, &rows).is_ok()
}

/// Read local Cockpit Tools Codex account directory (decrypting AES-256-GCM envelopes)
fn is_safe_cockpit_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && !id.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0'))
}

fn read_cockpit_index_ids(
    cockpit_dir: &Path,
    sqlite_file: &str,
    json_file: &str,
    fallback_dir: Option<&str>,
) -> Vec<String> {
    if let Some(rows) = crate::agy_db::query_readonly_text_rows(
        &cockpit_dir.join(sqlite_file),
        "SELECT account_id FROM summaries WHERE source = 0 ORDER BY position ASC",
        1,
    ) {
        let ids: Vec<String> = rows
            .into_iter()
            .filter_map(|r| r.into_iter().next().flatten())
            .map(|s| s.trim().to_string())
            .filter(|id| is_safe_cockpit_account_id(id))
            .collect();
        if !ids.is_empty() {
            return ids;
        }
    }
    if let Ok(raw) =
        super::read_file_to_string_bounded(&cockpit_dir.join(json_file), super::MAX_SMALL_JSON_BYTES)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(arr) = val.get("accounts").and_then(|v| v.as_array())
    {
        let ids: Vec<String> = arr
            .iter()
            .filter_map(|entry| entry.get("id").and_then(|v| v.as_str()))
            .filter(|id| is_safe_cockpit_account_id(id))
            .map(String::from)
            .collect();
        if !ids.is_empty() {
            return ids;
        }
    }
    let Some(dir_name) = fallback_dir else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    if let Ok(entries) = fs::read_dir(cockpit_dir.join(dir_name)) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && is_safe_cockpit_account_id(stem)
            {
                ids.push(stem.to_string());
            }
        }
    }
    ids.sort();
    ids
}

fn read_cockpit_codex_records(
    paths: &AppPaths,
) -> BTreeMap<String, (ImportedCodexLogin, CockpitCodexSnapshot)> {
    let accounts_dir = paths.cockpit_dir.join("codex_accounts");
    let Some(key_bytes) = read_cockpit_storage_key(&paths.cockpit_dir) else {
        return BTreeMap::new();
    };
    let ids = read_cockpit_index_ids(
        &paths.cockpit_dir,
        "codex_accounts.sqlite",
        "codex_accounts.json",
        None,
    );
    let mut best: BTreeMap<String, (ImportedCodexLogin, CockpitCodexSnapshot)> = BTreeMap::new();
    for id in ids {
        let file = accounts_dir.join(format!("{id}.json"));
        let Ok(enc_raw) = super::read_file_to_string_bounded(&file, super::MAX_SMALL_JSON_BYTES)
        else {
            continue;
        };
        let Ok(env) = serde_json::from_str::<Value>(&enc_raw) else {
            continue;
        };
        let Some(dec) = decrypt_cockpit_envelope(&key_bytes, &env) else {
            continue;
        };
        if dec.get("disabled").and_then(|v| v.as_bool()) == Some(true)
            || dec.get("revoked").and_then(|v| v.as_bool()) == Some(true)
        {
            continue;
        }
        let Some(login) = parse_codex_login_obj(&dec, true) else {
            continue;
        };
        let usage_updated_at = parse_ts(dec.get("usage_updated_at"));
        let quota_obj = dec.get("quota");
        let raw_quota_data = quota_obj
            .and_then(|q| q.get("raw_data"))
            .filter(|v| v.is_object())
            .cloned();
        let reset_credits_available = quota_obj
            .and_then(|q| q.get("reset_credits_available"))
            .and_then(|v| v.as_i64())
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n >= 0);
        let reset_credits_next_expiry =
            parse_ts(quota_obj.and_then(|q| q.get("reset_credits_next_expires_at")));
        let snap = CockpitCodexSnapshot {
            account_id: login.account_id.clone(),
            email: login.email.clone(),
            plan: login.plan.clone(),
            access_token: login.access_token.clone(),
            refresh_token: login.refresh_token.clone(),
            raw_quota_data,
            usage_updated_at,
            reset_credits_available,
            reset_credits_next_expiry,
        };
        let replace = match best.get(&login.account_id) {
            None => true,
            Some((_, prev)) => snap.usage_updated_at > prev.usage_updated_at,
        };
        if replace {
            best.insert(login.account_id.clone(), (login, snap));
        }
    }
    best
}

/// Read local Cockpit Tools Codex account directory (decrypting AES-256-GCM envelopes),
/// including cached `quota.raw_data` snapshots for offline/401 fallback.
pub fn read_cockpit_codex_snapshots(paths: &AppPaths) -> HashMap<String, CockpitCodexSnapshot> {
    read_cockpit_codex_records(paths)
        .into_iter()
        .map(|(id, (_, snap))| (id, snap))
        .collect()
}

/// Read local Cockpit Tools Codex account directory (decrypting AES-256-GCM envelopes),
/// filtering out disabled/revoked logins and preferring the freshest snapshot per account_id.
pub fn read_cockpit_codex_library(paths: &AppPaths) -> Vec<ImportedCodexLogin> {
    read_cockpit_codex_records(paths)
        .into_values()
        .map(|(login, _)| login)
        .collect()
}

fn masked_label(login: &ImportedCodexLogin) -> String {
    login
        .email
        .as_deref()
        .map(mask_email)
        .unwrap_or_else(|| codex_account_selector(&login.account_id))
}

fn paginate<T: Clone>(items: &[T], offset: usize) -> (Vec<T>, usize, Option<usize>) {
    let total = items.len();
    let slice: Vec<T> = items.iter().skip(offset).take(PAGE_SIZE).cloned().collect();
    let next = (offset + slice.len() < total).then_some(offset + slice.len());
    (slice, total, next)
}

fn codex_summary_rows_page<'a>(
    logins: impl Iterator<Item = &'a ImportedCodexLogin>,
    is_imported: impl Fn(&ImportedCodexLogin) -> bool,
    source_override: Option<&str>,
    offset: usize,
) -> (Vec<CodexAccountRow>, usize, Option<usize>) {
    let mut rows: Vec<CodexAccountRow> = logins
        .map(|l| CodexAccountRow {
            id: codex_account_selector(&l.account_id),
            label: masked_label(l),
            imported: is_imported(l),
            active: None,
            plan: crate::providers::quota_tokens::normalize_codex_plan(l.plan.as_deref()),
            status: None,
            captured_at: None,
            windows: None,
            source: Some(
                source_override
                    .unwrap_or(if l.cockpit_linked { "cockpit" } else { "file" })
                    .into(),
            ),
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            subscription_active_until: None,
            subscription_will_renew: None,
        })
        .collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    paginate(&rows, offset)
}

/// Unified Codex accounts operation handler (used by both headless CLI and desktop IPC).
pub fn manage_codex_accounts(
    paths: &AppPaths,
    action: &str,
    files: &[String],
    ids: &[String],
    all: bool,
    offset: usize,
    is_desktop: bool,
) -> Result<CodexAccountsResult, AccountsError> {
    match action {
        "list" => {
            let saved = read_imported_codex(paths)?;
            let (page, total, next_offset) =
                codex_summary_rows_page(saved.values(), |_| true, None, offset);
            Ok(CodexAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped: 0,
                changed: 0,
                refresh_requested: false,
            })
        }
        "preview" => {
            let saved = read_imported_codex(paths).unwrap_or_default();
            let (candidates, skipped, src_tag) = if !files.is_empty() {
                let (c, sk) = parse_backup_files(files)?;
                (c, sk, "file")
            } else {
                (read_cockpit_codex_library(paths), 0, "cockpit")
            };
            let (page, total, next_offset) = codex_summary_rows_page(
                candidates.iter(),
                |l| saved.contains_key(&l.account_id),
                Some(src_tag),
                offset,
            );
            Ok(CodexAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped,
                changed: 0,
                refresh_requested: false,
            })
        }
        "import" | "sync" => {
            if (!all && ids.is_empty()) || (all && !ids.is_empty()) {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: "Specify either --all or one or more --id selectors.".into(),
                });
            }
            let is_sync = action == "sync";
            let (candidates, skipped) = if is_sync {
                if !files.is_empty() {
                    return Err(AccountsError {
                        code: "invalid_arguments",
                        message: "sync reads from local Cockpit library, not --file.".into(),
                    });
                }
                (read_cockpit_codex_library(paths), 0)
            } else {
                if files.is_empty() {
                    return Err(AccountsError {
                        code: "invalid_arguments",
                        message: "import requires at least one --file.".into(),
                    });
                }
                parse_backup_files(files)?
            };
            let by_sel: HashMap<String, ImportedCodexLogin> = candidates
                .into_iter()
                .map(|l| (codex_account_selector(&l.account_id), l))
                .collect();
            let selected: Vec<ImportedCodexLogin> = if all {
                by_sel.into_values().collect()
            } else {
                let mut vec = Vec::new();
                for sel in ids {
                    let Some(found) = by_sel.get(sel) else {
                        return Err(AccountsError {
                            code: "account_not_found",
                            message: format!("Account selector not found: {sel}"),
                        });
                    };
                    vec.push(found.clone());
                }
                vec
            };
            let (changed, saved) = save_codex_selection(paths, &[], &selected, is_sync)?;
            let (page, total, next_offset) =
                codex_summary_rows_page(saved.values(), |_| true, None, offset);
            Ok(CodexAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped,
                changed,
                refresh_requested: is_desktop && changed > 0,
            })
        }
        "remove" => {
            if all || ids.is_empty() {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: "remove requires one or more --id selectors (not --all).".into(),
                });
            }
            let saved_before = read_imported_codex(paths)?;
            let target_ids: Vec<String> = saved_before
                .keys()
                .filter(|aid| {
                    let sel = codex_account_selector(aid);
                    ids.iter().any(|x| x == &sel)
                })
                .cloned()
                .collect();
            let (changed, saved_after) = save_codex_selection(paths, &target_ids, &[], false)?;
            let (page, total, next_offset) =
                codex_summary_rows_page(saved_after.values(), |_| true, None, offset);
            Ok(CodexAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped: 0,
                changed,
                refresh_requested: is_desktop && changed > 0,
            })
        }
        "quota" => {
            let saved = read_imported_codex(paths)?;
            let cache_val =
                super::read_file_to_string_bounded(&paths.quota_cache_path(), super::MAX_STORE_FILE_BYTES)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
            let reset_history = cache_val
                .as_ref()
                .and_then(|v| v.get("codexResetHistory"))
                .and_then(|v| v.as_object());
            let cached_cards = cache_val
                .as_ref()
                .and_then(|v| v.get("cards"))
                .and_then(|v| v.as_array());
            let token_tracker = CodexQuotaTokenTracker::load(paths);
            let today_local = Local::now().format("%Y-%m-%d").to_string();

            let mut rows = Vec::new();
            for login in saved.values() {
                let sel = codex_account_selector(&login.account_id);
                let matched = cached_cards.and_then(|cards| {
                    cards.iter().find(|c| {
                        c.get("codexAccountSelector")
                            .or_else(|| c.get("selector"))
                            .or_else(|| c.get("key"))
                            .and_then(|v| v.as_str())
                            == Some(sel.as_str())
                    })
                });
                if let Some(card) = matched {
                    let active = card.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
                    let cap = parse_ts(card.get("capturedAt"));
                    let card_badge = card
                        .get("badge")
                        .and_then(|v| v.as_str())
                        .or(login.plan.as_deref());
                    let card_key = card
                        .get("key")
                        .and_then(|v| v.as_str())
                        .unwrap_or(sel.as_str());
                    let windows: Vec<CodexAccountWindow> = card
                        .get("windows")
                        .and_then(|w| w.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|w| {
                                    let label = w.get("label")?.as_str()?.to_string();
                                    let used = w.get("usedPercent").and_then(|v| v.as_f64());
                                    let rem = used.map(|u| (100.0 - u).clamp(0.0, 100.0));
                                    let resets_at = parse_ts(w.get("resetsAt"));
                                    let ticks = parse_duration_ticks(
                                        w.get("duration"),
                                        w.get("durationSeconds").and_then(|v| v.as_i64()),
                                        &label,
                                    );
                                    let prev_reset = reset_history
                                        .and_then(|h| {
                                            super::strategy::lookup_codex_previous_reset_checked(
                                                h, &sel, &label, ticks, card_badge, cap,
                                            )
                                        })
                                        .map(|pr| CodexResetReading {
                                            remaining_percent: pr.remaining_percent,
                                            captured_at: pr.captured_at,
                                        });
                                    let token_estimate = token_tracker
                                        .estimate_for(card_key, Some(&sel), &label, ticks / 10_000_000, resets_at)
                                        .or_else(|| {
                                            w.get("tokenEstimate")
                                                .and_then(|v| serde_json::from_value(v.clone()).ok())
                                        });
                                    let estimated_100_percent_usd = token_estimate
                                        .as_ref()
                                        .and_then(|est| est.effective_usd())
                                        .map(|(v, _)| (v * 100.0).round() / 100.0);
                                    Some(CodexAccountWindow {
                                        label,
                                        used_percent: used,
                                        resets_at,
                                        remaining_percent: rem,
                                        previous_reset: prev_reset,
                                        token_estimate,
                                        estimated_100_percent_usd,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let raw_today_date = card
                        .get("accountTodayDate")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let raw_today_source = card
                        .get("accountTodaySource")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let account_today_tokens = card
                        .get("accountTodayTokens")
                        .and_then(|v| v.as_i64())
                        .filter(|&n| {
                            n >= 0
                                && raw_today_source.as_deref() == Some(ACCOUNT_TODAY_SOURCE_LOCAL_JSONL)
                                && raw_today_date.as_deref() == Some(today_local.as_str())
                        });
                    let account_today_date = account_today_tokens.and(raw_today_date);
                    let account_today_source = account_today_tokens.and(raw_today_source);
                    let account_lifetime_tokens = card
                        .get("accountLifetimeTokens")
                        .and_then(|v| v.as_i64())
                        .filter(|&n| n >= 0);
                    let subscription_active_until =
                        parse_ts(card.get("subscriptionActiveUntil"));
                    let subscription_will_renew = card
                        .pointer("/benefits/subscriptionWillRenew")
                        .and_then(|v| v.as_bool());
                    rows.push(CodexAccountRow {
                        id: sel,
                        label: masked_label(login),
                        imported: true,
                        active: Some(active),
                        plan: crate::providers::quota_tokens::normalize_codex_plan(
                            card.get("badge")
                                .and_then(|v| v.as_str())
                                .or(login.plan.as_deref()),
                        ),
                        status: Some("observed".into()),
                        captured_at: cap,
                        windows: Some(windows),
                        source: Some(if login.cockpit_linked { "cockpit" } else { "file" }.into()),
                        account_today_tokens,
                        account_today_date,
                        account_today_source,
                        account_lifetime_tokens,
                        subscription_active_until,
                        subscription_will_renew,
                    });
                } else {
                    rows.push(CodexAccountRow {
                        id: sel,
                        label: masked_label(login),
                        imported: true,
                        active: Some(false),
                        plan: crate::providers::quota_tokens::normalize_codex_plan(
                            login.plan.as_deref(),
                        ),
                        status: Some("not_observed".into()),
                        captured_at: None,
                        windows: Some(Vec::new()),
                        source: Some(if login.cockpit_linked { "cockpit" } else { "file" }.into()),
                        account_today_tokens: None,
                        account_today_date: None,
                        account_today_source: None,
                        account_lifetime_tokens: None,
                        subscription_active_until: None,
                        subscription_will_renew: None,
                    });
                }
            }
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            let (page, total, next_offset) = paginate(&rows, offset);
            Ok(CodexAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped: 0,
                changed: 0,
                refresh_requested: false,
            })
        }
        _ => Err(AccountsError {
            code: "invalid_arguments",
            message: format!("Unknown codex-accounts action: {action}"),
        }),
    }
}

fn parse_duration_ticks(dur: Option<&Value>, duration_seconds: Option<i64>, label: &str) -> i64 {
    if let Some(secs) = duration_seconds.filter(|&s| s > 0 && s <= 366 * 86_400) {
        return secs.saturating_mul(10_000_000);
    }
    if let Some(s) = dur.and_then(|v| v.as_str()) {
        // Parse .NET TimeSpan string like "05:00:00" or "7.00:00:00"
        let (days, rest) = match s.split_once('.') {
            Some((d, r)) => (d.parse::<i64>().unwrap_or(0), r),
            None => (0, s),
        };
        let parts: Vec<i64> = rest.split(':').filter_map(|p| p.parse().ok()).collect();
        if parts.len() == 3 {
            let secs = days
                .saturating_mul(86_400)
                .saturating_add(parts[0].saturating_mul(3600))
                .saturating_add(parts[1].saturating_mul(60))
                .saturating_add(parts[2]);
            if secs > 0 && secs <= 366 * 86_400 {
                return secs.saturating_mul(10_000_000);
            }
        }
    }
    match label {
        "5h" => 5 * 3600 * 10_000_000,
        "7d" | "1w" => 7 * 86_400 * 10_000_000,
        _ => 0,
    }
}

// ═══════════════════════════════════════════════════════════════════════
// COCKPIT ACCOUNTS ROSTER SYNC (compatible with cockpit-accounts.json)
// ═══════════════════════════════════════════════════════════════════════

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CockpitSavedWindow {
    #[serde(default)]
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub used_percent: Option<f64>,
    #[serde(default)]
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub unlimited: bool,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub duration_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CockpitSavedAccount {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub identity_hash: Option<String>,
    #[serde(default)]
    pub name_hash: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_active_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub quota_status: String,
    #[serde(default)]
    pub sampled_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub windows: Vec<CockpitSavedWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CockpitSavedPlatform {
    pub id: String,
    #[serde(default)]
    pub accounts: Vec<CockpitSavedAccount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CockpitSavedAccounts {
    pub synced_at: DateTime<Utc>,
    #[serde(default)]
    pub platforms: Vec<CockpitSavedPlatform>,
}

pub fn load_cockpit_saved(paths: &AppPaths) -> Option<CockpitSavedAccounts> {
    let raw =
        super::read_file_to_string_bounded(&paths.cockpit_accounts_path(), super::MAX_STORE_FILE_BYTES)
            .ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn canon_cockpit_platform(p: &str) -> &str {
    match p {
        "antigravity_ide" => "antigravity",
        "codebuddy_cn_cli" => "codebuddy_cn",
        other => other,
    }
}

/// Returns whether a saved Cockpit account's quota snapshot has valid usable windows at `now`.
/// Matches Codex's 7-day Cockpit snapshot window (with expired short windows resetting to 0% used).
pub(crate) fn has_usable_cockpit_windows(acc: &CockpitSavedAccount, now: DateTime<Utc>) -> bool {
    if acc.windows.is_empty() {
        return false;
    }
    if !matches!(acc.quota_status.as_str(), "available" | "") {
        return false;
    }
    let Some(sampled) = acc.sampled_at else {
        return false;
    };
    let age = now - sampled;
    age <= chrono::Duration::days(7) && age >= chrono::Duration::minutes(-5)
}

pub fn list_cockpit_accounts(
    paths: &AppPaths,
    platform: Option<&str>,
    offset: usize,
) -> Value {
    let saved = load_cockpit_saved(paths);
    let now = Utc::now();
    let mut platforms_out = Vec::new();
    let mut rows = Vec::new();
    if let Some(s) = &saved {
        let mut seen_plats = HashSet::new();
        for g in &s.platforms {
            let canon_id = canon_cockpit_platform(&g.id);
            if !seen_plats.insert(canon_id) {
                continue;
            }
            if let Some(filter) = platform
                && canon_id != canon_cockpit_platform(filter)
            {
                continue;
            }
            let avail = g
                .accounts
                .iter()
                .filter(|a| has_usable_cockpit_windows(a, now))
                .count();
            platforms_out.push(serde_json::json!({
                "platform": canon_id,
                "total": g.accounts.len(),
                "quotaAvailable": avail,
            }));
            for acc in &g.accounts {
                let wins: Vec<Value> = acc
                    .windows
                    .iter()
                    .map(|w| {
                        let expired = w.resets_at.is_some_and(|r| r <= now);
                        let rem = if expired {
                            Some(100.0)
                        } else {
                            w.used_percent.map(|u| (100.0 - u).clamp(0.0, 100.0))
                        };
                        serde_json::json!({
                            "label": w.label,
                            "remainingPercent": rem,
                            "resetsAt": if expired { None } else { w.resets_at },
                            "unlimited": w.unlimited,
                        })
                    })
                    .collect();
                rows.push(serde_json::json!({
                    "platform": canon_id,
                    "id": acc.id,
                    "label": acc.label,
                    "plan": acc.plan,
                    "quotaStatus": acc.quota_status,
                    "sampledAt": acc.sampled_at,
                    "windows": wins,
                }));
            }
        }
    }
    let total = rows.len();
    let page: Vec<Value> = rows.into_iter().skip(offset).take(PAGE_SIZE).collect();
    let next_offset = (offset + page.len() < total).then_some(offset + page.len());
    serde_json::json!({
        "platforms": platforms_out,
        "accounts": page,
        "total": total,
        "syncedAt": saved.as_ref().map(|s| s.synced_at),
        "nextOffset": next_offset,
        "added": 0,
        "removed": 0,
    })
}

// ═══════════════════════════════════════════════════════════════════════
// INDEPENDENT MULTI-PROVIDER DPAPI VAULT (provider-accounts.v1.dpapi)
// ═══════════════════════════════════════════════════════════════════════

/// Supported providers stored in ZGSTokenBar's own DPAPI vault (Codex uses `codex-imports.v1.dpapi`).
pub const VAULT_PROVIDERS: &[&str] = &["antigravity", "copilot", "grok", "cursor"];

pub fn canonical_vault_provider(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "antigravity" | "antigravity_ide" | "agy" => Some("antigravity"),
        "copilot" | "github-copilot" | "github_copilot" => Some("copilot"),
        "grok" => Some("grok"),
        "cursor" => Some("cursor"),
        _ => None,
    }
}

fn cockpit_platform_id_for(provider: &str) -> &str {
    match provider {
        "copilot" => "github-copilot",
        other => other,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportedProviderAccount {
    pub provider: String,
    pub account_id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub plan: Option<String>,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub oauth_client_key: Option<String>,
    #[serde(default)]
    pub token_endpoint: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub subscription_active_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub import_source: String,
    #[serde(default)]
    pub imported_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

fn mask_handle(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains('@') {
        return mask_email(trimmed);
    }
    let chars: Vec<char> = trimmed.chars().collect();
    match chars.len() {
        0 => "***".to_string(),
        1 | 2 => format!("{}***", chars[0]),
        _ => format!("{}***{}", chars[0], chars[chars.len() - 1]),
    }
}

impl ImportedProviderAccount {
    pub fn identity_seed(&self) -> Option<&str> {
        self.email
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.login.as_deref().filter(|s| !s.trim().is_empty()))
    }

    pub fn identity_hash(&self) -> Option<String> {
        hash_usage_identity(self.identity_seed())
    }

    pub fn masked_label(&self) -> String {
        if let Some(em) = self.email.as_deref().filter(|e| e.contains('@')) {
            return mask_email(em);
        }
        if let Some(lg) = self.login.as_deref().filter(|s| !s.trim().is_empty()) {
            return mask_handle(lg);
        }
        if !self.label.trim().is_empty() {
            return mask_handle(&self.label);
        }
        self.account_id.clone()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAccountRow {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub imported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub has_refresh_token: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAccountsResult {
    pub accounts: Vec<ProviderAccountRow>,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub skipped: usize,
    pub changed: usize,
    pub verified: usize,
    pub failed: usize,
    pub refresh_requested: bool,
}

pub fn read_imported_provider_accounts(
    paths: &AppPaths,
) -> Result<BTreeMap<String, ImportedProviderAccount>, AccountsError> {
    let vault = paths.provider_accounts_path();
    if !vault.exists() {
        return Ok(BTreeMap::new());
    }
    let encrypted =
        super::read_file_bytes_bounded(&vault, super::MAX_STORE_FILE_BYTES).map_err(|e| {
            AccountsError {
                code: "store_unavailable",
                message: e.to_string(),
            }
        })?;
    let plaintext = dpapi_unprotect(&encrypted).map_err(|e| AccountsError {
        code: "store_unavailable",
        message: e.to_string(),
    })?;
    let rows: Vec<ImportedProviderAccount> = serde_json::from_slice(&plaintext).map_err(|_| {
        AccountsError {
            code: "store_unavailable",
            message: "Corrupted provider account vault.".into(),
        }
    })?;
    Ok(rows
        .into_iter()
        .map(|r| (r.account_id.clone(), r))
        .collect())
}

fn write_imported_provider_accounts(
    paths: &AppPaths,
    rows: &BTreeMap<String, ImportedProviderAccount>,
) -> Result<(), AccountsError> {
    let vault = paths.provider_accounts_path();
    if rows.is_empty() {
        if vault.exists() {
            fs::remove_file(&vault).map_err(|e| AccountsError {
                code: "store_failed",
                message: e.to_string(),
            })?;
        }
        return Ok(());
    }
    let list: Vec<&ImportedProviderAccount> = rows.values().collect();
    let bytes = crate::dpapi::ZeroizingBytes::new(serde_json::to_vec(&list).map_err(|e| {
        AccountsError {
            code: "store_failed",
            message: e.to_string(),
        }
    })?);
    let encrypted = dpapi_protect(&bytes).map_err(|e| AccountsError {
        code: "store_failed",
        message: e.to_string(),
    })?;
    atomic_write_unlocked(&vault, &encrypted).map_err(|e| AccountsError {
        code: "store_failed",
        message: e.to_string(),
    })
}

pub fn save_provider_account_selection(
    paths: &AppPaths,
    removed_ids: &[String],
    added: &[ImportedProviderAccount],
) -> Result<(usize, BTreeMap<String, ImportedProviderAccount>), AccountsError> {
    let vault = paths.provider_accounts_path();
    let _lock = FileLock::acquire(&vault, std::time::Duration::from_secs(5)).map_err(|e| {
        AccountsError {
            code: "store_busy",
            message: e.to_string(),
        }
    })?;
    let mut rows = read_imported_provider_accounts(paths)?;
    let mut changed = 0usize;
    for rem in removed_ids {
        if rows.remove(rem).is_some() {
            changed += 1;
        }
    }
    for acc in added {
        if let Some(prev) = rows.get(&acc.account_id) {
            let mut merged = acc.clone();
            if merged.verified_at.is_none() {
                merged.verified_at = prev.verified_at;
            }
            if merged.plan.is_none()
                || (acc.import_source == "cockpit"
                    && prev.verified_at.is_some()
                    && prev.plan.is_some())
            {
                merged.plan = prev.plan.clone();
            }
            if merged.subscription_active_until.is_none() {
                merged.subscription_active_until = prev.subscription_active_until;
            }
            if prev.imported_at.is_some() {
                merged.imported_at = prev.imported_at;
            }
            // Do not let an older Cockpit snapshot regress freshly rotated tokens already in the vault
            // (including opaque Google `ya29.*` AGY tokens where Cockpit omits `expires_at`).
            let prev_tokens_fresher = acc.import_source == "cockpit"
                && !prev.access_token.is_empty()
                && (prev
                    .expires_at
                    .zip(acc.expires_at)
                    .is_some_and(|(p_exp, a_exp)| p_exp > a_exp)
                    || (acc.expires_at.is_none()
                        && prev.expires_at.is_some_and(|p_exp| p_exp > Utc::now()))
                    || (acc.expires_at.is_none()
                        && prev.expires_at.is_some()
                        && !prev.refresh_token.is_empty()
                        && (acc.refresh_token.is_empty()
                            || acc.refresh_token == prev.refresh_token))
                    || super::is_token_fresher(&prev.access_token, &acc.access_token));
            if prev_tokens_fresher {
                merged.access_token = prev.access_token.clone();
                merged.refresh_token = prev.refresh_token.clone();
                merged.token_type = prev.token_type.clone();
                merged.expires_at = prev.expires_at;
            }
            let same_material = prev.email == merged.email
                && prev.login == merged.login
                && prev.plan == merged.plan
                && prev.access_token == merged.access_token
                && prev.refresh_token == merged.refresh_token
                && prev.token_type == merged.token_type
                && prev.expires_at == merged.expires_at
                && prev.oauth_client_key == merged.oauth_client_key
                && prev.token_endpoint == merged.token_endpoint
                && prev.client_id == merged.client_id
                && prev.subscription_active_until == merged.subscription_active_until
                && prev.verified_at == merged.verified_at;
            if same_material {
                continue;
            }
            rows.insert(merged.account_id.clone(), merged);
            changed += 1;
            continue;
        }
        rows.insert(acc.account_id.clone(), acc.clone());
        changed += 1;
    }
    if rows.len() > IMPORT_CAPACITY {
        return Err(AccountsError {
            code: "capacity_exceeded",
            message: "Too many imported accounts.".into(),
        });
    }
    if changed > 0 {
        write_imported_provider_accounts(paths, &rows)?;
    }
    Ok((changed, rows))
}

/// CAS-guarded OAuth token rotation into `provider-accounts.v1.dpapi`.
pub fn save_provider_token_rotation(
    paths: &AppPaths,
    account_id: &str,
    prev_access: &str,
    prev_refresh: &str,
    new_access: &str,
    new_refresh: Option<&str>,
    new_expires_at: Option<DateTime<Utc>>,
) -> bool {
    if account_id.trim().is_empty() || new_access.trim().is_empty() {
        return false;
    }
    let vault = paths.provider_accounts_path();
    let Ok(_lock) = FileLock::acquire(&vault, std::time::Duration::from_secs(3)) else {
        return false;
    };
    let Ok(mut rows) = read_imported_provider_accounts(paths) else {
        return false;
    };
    let Some(entry) = rows.get_mut(account_id) else {
        return false;
    };
    if entry.access_token != prev_access || entry.refresh_token != prev_refresh {
        return false;
    }
    entry.access_token = new_access.trim().to_string();
    if let Some(nr) = new_refresh.map(str::trim).filter(|s| !s.is_empty()) {
        entry.refresh_token = nr.to_string();
    }
    if new_expires_at.is_some() {
        entry.expires_at = new_expires_at;
    }
    entry.updated_at = Some(Utc::now());
    write_imported_provider_accounts(paths, &rows).is_ok()
}

/// Record verification timestamp & refreshed plan metadata in `provider-accounts.v1.dpapi`.
pub fn mark_provider_account_verified(
    paths: &AppPaths,
    account_id: &str,
    plan: Option<&str>,
    subscription_active_until: Option<DateTime<Utc>>,
    verified_at: DateTime<Utc>,
) -> bool {
    let vault = paths.provider_accounts_path();
    let Ok(_lock) = FileLock::acquire(&vault, std::time::Duration::from_secs(3)) else {
        return false;
    };
    let Ok(mut rows) = read_imported_provider_accounts(paths) else {
        return false;
    };
    let Some(entry) = rows.get_mut(account_id) else {
        return false;
    };
    entry.verified_at = Some(verified_at);
    entry.updated_at = Some(verified_at);
    if let Some(p) = plan.map(str::trim).filter(|s| !s.is_empty()) {
        entry.plan = Some(p.to_string());
    }
    if subscription_active_until.is_some() {
        entry.subscription_active_until = subscription_active_until;
    }
    write_imported_provider_accounts(paths, &rows).is_ok()
}

fn first_str(obj: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        obj.get(*k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    })
}

fn parse_imported_provider_obj(
    provider: &str,
    obj: &Value,
    import_source: &str,
    now: DateTime<Utc>,
) -> Option<ImportedProviderAccount> {
    if obj.get("disabled").and_then(|v| v.as_bool()) == Some(true)
        || obj.get("revoked").and_then(|v| v.as_bool()) == Some(true)
        || obj.get("active").and_then(|v| v.as_bool()) == Some(false)
    {
        return None;
    }
    let sub_until = super::subscription_until(obj);
    if sub_until.is_some_and(|t| t <= now) {
        return None;
    }
    let canonical = canonical_vault_provider(provider)?;
    let raw_id = first_str(obj, &["id"]);
    let mut acc = ImportedProviderAccount {
        provider: canonical.into(),
        account_id: String::new(),
        email: None,
        login: None,
        label: String::new(),
        plan: None,
        access_token: String::new(),
        refresh_token: String::new(),
        token_type: Some("Bearer".into()),
        expires_at: None,
        oauth_client_key: None,
        token_endpoint: None,
        client_id: None,
        subscription_active_until: sub_until,
        import_source: import_source.into(),
        imported_at: Some(now),
        verified_at: None,
        updated_at: Some(now),
    };
    let seed: String = match canonical {
        "antigravity" => {
            let tok = obj.get("token").unwrap_or(obj);
            acc.access_token = first_str(tok, &["access_token", "accessToken"])?;
            acc.refresh_token = first_str(tok, &["refresh_token", "refreshToken"]).unwrap_or_default();
            acc.email = first_str(obj, &["email"])
                .or_else(|| first_str(tok, &["email"]))
                .or_else(|| first_str(obj, &["id_token_email"]));
            acc.plan = obj
                .get("quota")
                .and_then(|q| first_str(q, &["subscription_tier", "tier_id"]))
                .or_else(|| first_str(obj, &["plan", "subscription_tier"]));
            acc.expires_at = parse_ts(
                tok.get("expiry_timestamp")
                    .or_else(|| tok.get("expiry"))
                    .or_else(|| tok.get("expires_at")),
            );
            acc.oauth_client_key = first_str(tok, &["oauth_client_key"])
                .or_else(|| first_str(obj, &["oauth_client_key"]))
                .or_else(|| {
                    (obj.get("unified").and_then(|v| v.as_bool()) == Some(true))
                        .then(|| "antigravity_unified".to_string())
                });
            acc.token_type = first_str(tok, &["token_type"]).or_else(|| Some("Bearer".into()));
            acc.label = acc
                .email
                .as_deref()
                .filter(|e| e.contains('@'))
                .map(mask_email)
                .or_else(|| first_str(obj, &["name"]))
                .unwrap_or_else(|| "Antigravity".into());
            acc.email.clone().or(raw_id)?
        }
        "copilot" => {
            acc.access_token = first_str(obj, &["github_access_token", "access_token", "oauth_token", "token"])?;
            acc.login = first_str(obj, &["github_login", "login"]);
            acc.email = first_str(obj, &["github_email", "email"]);
            acc.plan = first_str(obj, &["copilot_plan", "plan"]);
            acc.token_type = Some("token".into());
            acc.label = acc
                .login
                .as_deref()
                .map(mask_handle)
                .or_else(|| acc.email.as_deref().map(mask_email))
                .unwrap_or_else(|| "Copilot".into());
            acc.login.clone().or_else(|| acc.email.clone()).or(raw_id)?
        }
        "grok" => {
            let auth_raw = obj.get("auth_raw").unwrap_or(obj);
            acc.access_token = first_str(obj, &["access_token", "accessToken"])
                .or_else(|| first_str(auth_raw, &["key", "access_token"]))?;
            acc.refresh_token = first_str(obj, &["refresh_token", "refreshToken"])
                .or_else(|| first_str(auth_raw, &["refresh_token"]))
                .unwrap_or_default();
            acc.email = first_str(obj, &["email"]).or_else(|| first_str(auth_raw, &["email"]));
            acc.plan = first_str(obj, &["plan", "plan_tier"])
                .or_else(|| obj.get("user_raw").and_then(|u| first_str(u, &["subscriptionTier"])));
            acc.token_endpoint = first_str(obj, &["token_endpoint"])
                .or_else(|| first_str(auth_raw, &["token_endpoint"]));
            acc.client_id = first_str(obj, &["oidc_client_id"])
                .or_else(|| first_str(auth_raw, &["oidc_client_id"]))
                .or_else(|| first_str(obj, &["client_id"]));
            acc.expires_at = parse_ts(
                obj.get("expires_at")
                    .or_else(|| obj.get("expires_at_raw"))
                    .or_else(|| auth_raw.get("expires_at")),
            );
            acc.label = acc
                .email
                .as_deref()
                .filter(|e| e.contains('@'))
                .map(mask_email)
                .unwrap_or_else(|| "Grok".into());
            acc.email.clone().or(raw_id)?
        }
        "cursor" => {
            acc.access_token = first_str(obj, &["access_token", "accessToken", "cursor_auth_token", "token"])?;
            acc.refresh_token = first_str(obj, &["refresh_token", "refreshToken"]).unwrap_or_default();
            acc.email = first_str(obj, &["email"]);
            acc.plan = first_str(obj, &["membershipType", "membership_type", "plan"]);
            acc.expires_at = parse_ts(obj.get("expires_at").or_else(|| obj.get("expiresAt")));
            acc.label = acc
                .email
                .as_deref()
                .filter(|e| e.contains('@'))
                .map(mask_email)
                .unwrap_or_else(|| "Cursor".into());
            acc.email.clone().or(raw_id)?
        }
        _ => return None,
    };
    acc.account_id = provider_account_selector(canonical, &seed);
    Some(acc)
}

/// Read local Cockpit Tools encrypted account envelopes directly from disk (zero Cockpit CLI needed)
/// for Antigravity, Copilot, Grok, and Cursor so credentials can be imported into ZGSTokenBar's own vault.
pub fn read_cockpit_provider_library(
    paths: &AppPaths,
    provider_filter: Option<&str>,
) -> Vec<ImportedProviderAccount> {
    let Some(key_bytes) = read_cockpit_storage_key(&paths.cockpit_dir) else {
        return Vec::new();
    };
    let filter_canon = provider_filter.and_then(canonical_vault_provider);
    let now = Utc::now();
    let specs: &[(&str, &str, &str, &str)] = &[
        ("antigravity", "antigravity_accounts.sqlite", "accounts.json", "accounts"),
        ("copilot", "github_copilot_accounts.sqlite", "github_copilot_accounts.json", "github_copilot_accounts"),
        ("grok", "grok_accounts.sqlite", "grok_accounts.json", "grok_accounts"),
        ("cursor", "cursor_accounts.sqlite", "cursor_accounts.json", "cursor_accounts"),
    ];
    let mut best: BTreeMap<String, (Option<DateTime<Utc>>, ImportedProviderAccount)> =
        BTreeMap::new();
    for &(prov, sqlite_f, json_f, dir_name) in specs {
        if let Some(fc) = filter_canon
            && fc != prov
        {
            continue;
        }
        let ids = read_cockpit_index_ids(&paths.cockpit_dir, sqlite_f, json_f, Some(dir_name));
        let accounts_dir = paths.cockpit_dir.join(dir_name);
        for id in ids {
            let file = accounts_dir.join(format!("{id}.json"));
            let Ok(raw) = super::read_file_to_string_bounded(&file, super::MAX_SMALL_JSON_BYTES)
            else {
                continue;
            };
            let Ok(env) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(dec) = decrypt_cockpit_envelope(&key_bytes, &env) else {
                continue;
            };
            let Some(acc) = parse_imported_provider_obj(prov, &dec, "cockpit", now) else {
                continue;
            };
            let ts = parse_ts(dec.get("usage_updated_at").or_else(|| dec.get("last_used")));
            let replace = match best.get(&acc.account_id) {
                None => true,
                Some((prev_ts, _)) => ts > *prev_ts,
            };
            if replace {
                best.insert(acc.account_id.clone(), (ts, acc));
            }
        }
    }
    best.into_values().map(|(_, a)| a).collect()
}

pub fn parse_provider_backup_files(
    files: &[String],
    default_provider: Option<&str>,
) -> Result<(Vec<ImportedProviderAccount>, usize), AccountsError> {
    let default_canon = default_provider.and_then(canonical_vault_provider);
    let now = Utc::now();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = 0usize;
    for f in files {
        let raw = super::read_file_to_string_bounded(Path::new(f), super::MAX_STORE_FILE_BYTES)
            .map_err(|_| AccountsError {
                code: "invalid_file",
                message: format!("Cannot read import file: {f}"),
            })?;
        let val: Value = serde_json::from_str(&raw).map_err(|_| AccountsError {
            code: "invalid_file",
            message: format!("Invalid JSON in import file: {f}"),
        })?;
        let items: Vec<&Value> = match &val {
            Value::Array(arr) => arr.iter().collect(),
            Value::Object(obj) => {
                if let Some(arr) = obj.get("accounts").and_then(|v| v.as_array()) {
                    arr.iter().collect()
                } else {
                    vec![&val]
                }
            }
            _ => {
                skipped += 1;
                continue;
            }
        };
        for item in items {
            let item_prov = item
                .get("provider")
                .or_else(|| item.get("platform"))
                .and_then(|v| v.as_str())
                .and_then(canonical_vault_provider)
                .or(default_canon);
            let Some(prov) = item_prov else {
                skipped += 1;
                continue;
            };
            if let Some(acc) = parse_imported_provider_obj(prov, item, "file", now) {
                if seen.insert(acc.account_id.clone()) {
                    out.push(acc);
                }
            } else {
                skipped += 1;
            }
        }
    }
    Ok((out, skipped))
}

fn provider_account_row(
    acc: &ImportedProviderAccount,
    imported: bool,
    verify_card: Option<&super::QuotaCard>,
) -> ProviderAccountRow {
    let (verify_status, verify_error, window_count) = match verify_card {
        Some(card) if card.error.is_none() && !card.windows.is_empty() => {
            (Some("verified".into()), None, Some(card.windows.len()))
        }
        Some(card) => (
            Some("failed".into()),
            card.error.clone().or_else(|| Some("no_windows".into())),
            Some(card.windows.len()),
        ),
        None => (None, None, None),
    };
    ProviderAccountRow {
        id: acc.account_id.clone(),
        provider: acc.provider.clone(),
        label: acc.masked_label(),
        imported,
        plan: verify_card
            .and_then(|c| c.badge.clone())
            .or_else(|| acc.plan.clone()),
        source: (!acc.import_source.is_empty()).then(|| acc.import_source.clone()),
        has_refresh_token: !acc.refresh_token.is_empty(),
        verified_at: acc.verified_at,
        verify_status,
        verify_error,
        window_count,
    }
}

fn provider_rows_page(
    mut rows: Vec<ProviderAccountRow>,
    offset: usize,
) -> (Vec<ProviderAccountRow>, usize, Option<usize>) {
    rows.sort_by(|a, b| a.provider.cmp(&b.provider).then(a.id.cmp(&b.id)));
    paginate(&rows, offset)
}

/// Unified handler for ZGSTokenBar's independent multi-provider DPAPI vault (`accounts` CLI & IPC).
#[allow(clippy::too_many_arguments)]
pub async fn manage_provider_accounts(
    paths: &AppPaths,
    action: &str,
    provider: Option<&str>,
    from_cockpit: bool,
    files: &[String],
    ids: &[String],
    all: bool,
    verify: bool,
    offset: usize,
    is_desktop: bool,
) -> Result<ProviderAccountsResult, AccountsError> {
    let prov_filter = match provider {
        Some(raw) if !raw.eq_ignore_ascii_case("all") => {
            let Some(c) = canonical_vault_provider(raw) else {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: format!("Unsupported provider: {raw}. Use antigravity, copilot, grok, cursor, or all."),
                });
            };
            Some(c)
        }
        _ => None,
    };

    match action {
        "list" => {
            let saved = read_imported_provider_accounts(paths)?;
            let rows: Vec<ProviderAccountRow> = saved
                .values()
                .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                .map(|a| provider_account_row(a, true, None))
                .collect();
            let (page, total, next_offset) = provider_rows_page(rows, offset);
            Ok(ProviderAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped: 0,
                changed: 0,
                verified: 0,
                failed: 0,
                refresh_requested: false,
            })
        }
        "preview" => {
            let saved = read_imported_provider_accounts(paths).unwrap_or_default();
            let (candidates, skipped) = if !files.is_empty() {
                parse_provider_backup_files(files, prov_filter)?
            } else {
                (read_cockpit_provider_library(paths, prov_filter), 0)
            };
            let rows: Vec<ProviderAccountRow> = candidates
                .iter()
                .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                .map(|a| provider_account_row(a, saved.contains_key(&a.account_id), None))
                .collect();
            let (page, total, next_offset) = provider_rows_page(rows, offset);
            Ok(ProviderAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped,
                changed: 0,
                verified: 0,
                failed: 0,
                refresh_requested: false,
            })
        }
        "import" => {
            if (!all && ids.is_empty()) || (all && !ids.is_empty()) {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: "Specify either --all or one or more --id selectors.".into(),
                });
            }
            if from_cockpit && !files.is_empty() {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: "Use either --from-cockpit or --file, not both.".into(),
                });
            }
            if !from_cockpit && files.is_empty() {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: "import requires --from-cockpit or at least one --file.".into(),
                });
            }
            let (candidates, skipped) = if from_cockpit {
                (read_cockpit_provider_library(paths, prov_filter), 0)
            } else {
                parse_provider_backup_files(files, prov_filter)?
            };
            let by_id: HashMap<String, ImportedProviderAccount> = candidates
                .into_iter()
                .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                .map(|a| (a.account_id.clone(), a))
                .collect();
            let selected: Vec<ImportedProviderAccount> = if all {
                by_id.into_values().collect()
            } else {
                let mut vec = Vec::new();
                for sel in ids {
                    let Some(found) = by_id.get(sel) else {
                        return Err(AccountsError {
                            code: "account_not_found",
                            message: format!("Account selector not found: {sel}"),
                        });
                    };
                    vec.push(found.clone());
                }
                vec
            };
            let (changed, saved) = save_provider_account_selection(paths, &[], &selected)?;
            let mut verify_map: HashMap<String, super::QuotaCard> = HashMap::new();
            let mut verified = 0usize;
            let mut failed = 0usize;
            let refreshed_saved = if verify && !selected.is_empty() {
                let verify_targets: Vec<ImportedProviderAccount> = selected
                    .iter()
                    .map(|a| saved.get(&a.account_id).cloned().unwrap_or_else(|| a.clone()))
                    .collect();
                let engine = super::QuotaEngine::new(paths.clone());
                for (aid, card) in engine.verify_imported_accounts(&verify_targets).await {
                    if card.error.is_none() && !card.windows.is_empty() {
                        verified += 1;
                    } else {
                        failed += 1;
                    }
                    verify_map.insert(aid, card);
                }
                read_imported_provider_accounts(paths).unwrap_or(saved)
            } else {
                saved
            };
            let rows: Vec<ProviderAccountRow> = refreshed_saved
                .values()
                .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                .map(|a| provider_account_row(a, true, verify_map.get(&a.account_id)))
                .collect();
            let (page, total, next_offset) = provider_rows_page(rows, offset);
            Ok(ProviderAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped,
                changed,
                verified,
                failed,
                refresh_requested: is_desktop && (changed > 0 || verified > 0),
            })
        }
        "verify" => {
            let saved = read_imported_provider_accounts(paths)?;
            let targets: Vec<ImportedProviderAccount> = if !ids.is_empty() {
                let mut vec = Vec::new();
                for sel in ids {
                    let Some(found) = saved
                        .get(sel)
                        .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                    else {
                        return Err(AccountsError {
                            code: "account_not_found",
                            message: format!("Account selector not found: {sel}"),
                        });
                    };
                    vec.push(found.clone());
                }
                vec
            } else {
                saved
                    .values()
                    .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                    .cloned()
                    .collect()
            };
            let mut verify_map: HashMap<String, super::QuotaCard> = HashMap::new();
            let mut verified = 0usize;
            let mut failed = 0usize;
            let refreshed_saved = if !targets.is_empty() {
                let engine = super::QuotaEngine::new(paths.clone());
                for (aid, card) in engine.verify_imported_accounts(&targets).await {
                    if card.error.is_none() && !card.windows.is_empty() {
                        verified += 1;
                    } else {
                        failed += 1;
                    }
                    verify_map.insert(aid, card);
                }
                read_imported_provider_accounts(paths).unwrap_or(saved)
            } else {
                saved
            };
            let rows: Vec<ProviderAccountRow> = targets
                .iter()
                .map(|t| {
                    let cur = refreshed_saved.get(&t.account_id).unwrap_or(t);
                    provider_account_row(cur, true, verify_map.get(&t.account_id))
                })
                .collect();
            let (page, total, next_offset) = provider_rows_page(rows, offset);
            Ok(ProviderAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped: 0,
                changed: 0,
                verified,
                failed,
                refresh_requested: is_desktop && verified > 0,
            })
        }
        "remove" => {
            if all || ids.is_empty() {
                return Err(AccountsError {
                    code: "invalid_arguments",
                    message: "remove requires one or more --id selectors (not --all).".into(),
                });
            }
            let scoped_ids: Vec<String> = if let Some(pf) = prov_filter {
                let saved_before = read_imported_provider_accounts(paths)?;
                ids.iter()
                    .filter(|id| saved_before.get(*id).is_some_and(|a| a.provider == pf))
                    .cloned()
                    .collect()
            } else {
                ids.to_vec()
            };
            let (changed, saved_after) = save_provider_account_selection(paths, &scoped_ids, &[])?;
            let rows: Vec<ProviderAccountRow> = saved_after
                .values()
                .filter(|a| prov_filter.is_none_or(|pf| a.provider == pf))
                .map(|a| provider_account_row(a, true, None))
                .collect();
            let (page, total, next_offset) = provider_rows_page(rows, offset);
            Ok(ProviderAccountsResult {
                accounts: page,
                total,
                next_offset,
                skipped: 0,
                changed,
                verified: 0,
                failed: 0,
                refresh_requested: is_desktop && changed > 0,
            })
        }
        _ => Err(AccountsError {
            code: "invalid_arguments",
            message: format!("Unknown accounts action: {action}"),
        }),
    }
}

/// One-shot import & verification from local Cockpit Tools encrypted envelopes into ZGSTokenBar's
/// own DPAPI vault (`provider-accounts.v1.dpapi`) without spawning `cockpit-cli-bundled.exe`.
/// Also writes a non-secret `cockpit-accounts.json` summary for backward-compatible `cockpit-accounts list`.
pub async fn sync_cockpit_accounts(paths: &AppPaths) -> Result<Value, AccountsError> {
    if read_cockpit_storage_key(&paths.cockpit_dir).is_none() {
        return Err(AccountsError {
            code: "cockpit_unavailable",
            message: "Local Cockpit Tools account storage was not found.".into(),
        });
    }
    let now = Utc::now();
    let prev_saved = load_cockpit_saved(paths);
    let imported_candidates = read_cockpit_provider_library(paths, None);
    let (vault_changed, vault_after) =
        save_provider_account_selection(paths, &[], &imported_candidates)?;
    let merged_candidates: Vec<ImportedProviderAccount> = imported_candidates
        .iter()
        .map(|a| {
            vault_after
                .get(&a.account_id)
                .cloned()
                .unwrap_or_else(|| a.clone())
        })
        .collect();

    let mut verify_map: HashMap<String, super::QuotaCard> = HashMap::new();
    let mut verified_count = 0usize;
    let mut failed_count = 0usize;
    if !paths.isolated_data_root && !merged_candidates.is_empty() {
        let engine = super::QuotaEngine::new(paths.clone());
        for (aid, card) in engine.verify_imported_accounts(&merged_candidates).await {
            if card.error.is_none() && !card.windows.is_empty() {
                verified_count += 1;
            } else {
                failed_count += 1;
            }
            verify_map.insert(aid, card);
        }
    }

    let mut by_plat: BTreeMap<String, Vec<CockpitSavedAccount>> = BTreeMap::new();
    for prov in VAULT_PROVIDERS {
        by_plat.insert(cockpit_platform_id_for(prov).to_string(), Vec::new());
    }
    for acc in &merged_candidates {
        let plat_id = cockpit_platform_id_for(&acc.provider).to_string();
        let card = verify_map.get(&acc.account_id);
        let (quota_status, sampled_at, windows, plan, sub_until) = if let Some(c) = card {
            let ok = c.error.is_none() && !c.windows.is_empty();
            let wins = c
                .windows
                .iter()
                .map(|w| CockpitSavedWindow {
                    id: w.label.clone(),
                    label: w.label.clone(),
                    used_percent: w.used_percent,
                    resets_at: w.resets_at,
                    unlimited: w.unlimited,
                    duration_seconds: w.duration_seconds,
                })
                .collect();
            (
                if ok {
                    "available".to_string()
                } else {
                    c.error.clone().unwrap_or_else(|| "unavailable".into())
                },
                c.captured_at.or(Some(now)),
                wins,
                c.badge.clone().or_else(|| acc.plan.clone()),
                c.subscription_active_until.or(acc.subscription_active_until),
            )
        } else {
            (
                "imported".to_string(),
                acc.verified_at,
                Vec::new(),
                acc.plan.clone(),
                acc.subscription_active_until,
            )
        };
        by_plat.entry(plat_id).or_default().push(CockpitSavedAccount {
            id: acc.account_id.clone(),
            label: acc.masked_label(),
            identity_hash: acc.identity_hash(),
            name_hash: None,
            plan,
            subscription_active_until: sub_until,
            quota_status,
            sampled_at,
            windows,
        });
    }

    let groups: Vec<CockpitSavedPlatform> = by_plat
        .into_iter()
        .map(|(id, accounts)| CockpitSavedPlatform { id, accounts })
        .collect();

    let prev_ids: HashSet<String> = prev_saved
        .map(|s| {
            s.platforms
                .into_iter()
                .flat_map(|p| {
                    let cid = canon_cockpit_platform(&p.id).to_string();
                    p.accounts.into_iter().map(move |a| format!("{cid}:{}", a.id))
                })
                .collect()
        })
        .unwrap_or_default();
    let next_ids: HashSet<String> = groups
        .iter()
        .flat_map(|p| p.accounts.iter().map(move |a| format!("{}:{}", p.id, a.id)))
        .collect();
    let added = next_ids.difference(&prev_ids).count();
    let removed = prev_ids.difference(&next_ids).count();

    let next = CockpitSavedAccounts {
        synced_at: Utc::now(),
        platforms: groups,
    };
    let bytes = serde_json::to_vec(&next).map_err(|e| AccountsError {
        code: "cockpit_store_failed",
        message: e.to_string(),
    })?;
    atomic_write_locked(&paths.cockpit_accounts_path(), &bytes).map_err(|e| AccountsError {
        code: "cockpit_store_failed",
        message: e.to_string(),
    })?;
    let mut out = list_cockpit_accounts(paths, None, 0);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("added".into(), serde_json::json!(added));
        obj.insert("removed".into(), serde_json::json!(removed));
        obj.insert("importedToVault".into(), serde_json::json!(imported_candidates.len()));
        obj.insert("vaultChanged".into(), serde_json::json!(vault_changed));
        obj.insert("verified".into(), serde_json::json!(verified_count));
        obj.insert("failed".into(), serde_json::json!(failed_count));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct SubscriptionTargetInfo {
    pub canonical_key: String,
    pub aliases: Vec<String>,
    pub account_id: Option<String>,
    pub provider: Option<String>,
    pub label: Option<String>,
    pub plan: Option<String>,
}

fn infer_provider_from_sub_key(key: &str) -> Option<String> {
    let low = key.trim().to_ascii_lowercase();
    if let Some((prefix, _)) = low.split_once(":id:") {
        let p = crate::settings::canonical_subscription_provider(prefix);
        return (!p.is_empty()).then_some(p);
    }
    if let Some((prefix, _)) = low.split_once('.') {
        let p = crate::settings::canonical_subscription_provider(prefix);
        if matches!(
            p.as_str(),
            "antigravity" | "codex" | "claude" | "grok" | "copilot" | "cursor"
        ) {
            return Some(p);
        }
    }
    None
}

pub(crate) fn collect_known_subscription_accounts(paths: &AppPaths) -> Vec<SubscriptionTargetInfo> {
    let mut by_key: BTreeMap<String, SubscriptionTargetInfo> = BTreeMap::new();
    let mut upsert = |canonical_key: String,
                      alias_list: Vec<String>,
                      account_id: Option<String>,
                      provider: Option<String>,
                      label: Option<String>,
                      plan: Option<String>| {
        let entry = by_key.entry(canonical_key.clone()).or_insert_with(|| {
            SubscriptionTargetInfo {
                canonical_key: canonical_key.clone(),
                aliases: vec![canonical_key],
                account_id: None,
                provider: None,
                label: None,
                plan: None,
            }
        });
        for a in alias_list {
            let t = a.trim();
            if !t.is_empty() && !entry.aliases.iter().any(|x| x == t) {
                entry.aliases.push(t.to_string());
            }
        }
        if entry.account_id.is_none() {
            entry.account_id = account_id;
        }
        if entry.provider.is_none() {
            entry.provider = provider;
        }
        if entry.label.is_none() {
            entry.label = label;
        }
        if entry.plan.is_none() {
            entry.plan = plan;
        }
    };

    if let Ok(vault) = read_imported_provider_accounts(paths) {
        for acc in vault.into_values() {
            let id_hash = acc.identity_hash();
            let Some(ck) = crate::settings::canonical_subscription_key(
                &acc.provider,
                &acc.account_id,
                Some(&acc.account_id),
                id_hash.as_deref(),
            ) else {
                continue;
            };
            upsert(
                ck,
                vec![acc.account_id.clone()],
                Some(acc.account_id.clone()),
                Some(acc.provider.clone()),
                Some(acc.masked_label()),
                acc.plan.clone(),
            );
        }
    }

    if let Ok(codex) = read_imported_codex(paths) {
        for login in codex.into_values() {
            let sel = codex_account_selector(&login.account_id);
            let id_hash = hash_usage_identity(login.email.as_deref());
            let Some(ck) = crate::settings::canonical_subscription_key(
                "codex",
                &sel,
                Some(&sel),
                id_hash.as_deref(),
            ) else {
                continue;
            };
            upsert(
                ck,
                vec![sel.clone()],
                Some(sel),
                Some("codex".into()),
                Some(masked_label(&login)),
                login.plan.clone(),
            );
        }
    }

    if let Ok(raw) = super::read_file_to_string_bounded(&paths.quota_cache_path(), super::MAX_STORE_FILE_BYTES)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(cards) = val.get("cards").and_then(|v| v.as_array())
    {
        for card in cards {
            let Some(provider) = card.get("provider").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(key) = card.get("key").and_then(|v| v.as_str()) else {
                continue;
            };
            let selector = card.get("selector").and_then(|v| v.as_str());
            let id_hash = card.get("identityHash").and_then(|v| v.as_str());
            let Some(ck) = crate::settings::canonical_subscription_key(
                provider, key, selector, id_hash,
            ) else {
                continue;
            };
            let mut aliases = vec![key.to_string()];
            if let Some(sel) = selector {
                aliases.push(sel.to_string());
            }
            let label = card
                .get("accountHint")
                .and_then(|v| v.as_str())
                .or_else(|| card.get("label").and_then(|v| v.as_str()))
                .map(String::from);
            let plan = card.get("badge").and_then(|v| v.as_str()).map(String::from);
            upsert(
                ck,
                aliases,
                selector.map(String::from).or_else(|| Some(key.to_string())),
                Some(crate::settings::canonical_subscription_provider(provider)),
                label,
                plan,
            );
        }
    }

    by_key.into_values().collect()
}

pub fn resolve_subscription_target(
    paths: &AppPaths,
    raw_id: &str,
) -> Result<SubscriptionTargetInfo, AccountsError> {
    let clean = crate::settings::normalize_subscription_key(raw_id).ok_or_else(|| AccountsError {
        code: "invalid_arguments",
        message: "Account ID must be a non-empty opaque selector/key (no email addresses).".into(),
    })?;
    let known = collect_known_subscription_accounts(paths);
    if let Some(mut matched) = known.into_iter().find(|item| {
        item.canonical_key.eq_ignore_ascii_case(&clean)
            || item.aliases.iter().any(|a| a.eq_ignore_ascii_case(&clean))
    }) {
        if !matched.aliases.iter().any(|a| a == &clean) {
            matched.aliases.push(clean);
        }
        return Ok(matched);
    }
    Ok(SubscriptionTargetInfo {
        canonical_key: clean.clone(),
        aliases: vec![clean.clone()],
        account_id: Some(clean.clone()),
        provider: infer_provider_from_sub_key(&clean),
        label: None,
        plan: None,
    })
}

pub fn list_account_subscriptions_json(
    paths: &AppPaths,
    settings: &crate::settings::AppSettings,
    provider_filter: Option<&str>,
    now: DateTime<Utc>,
) -> Value {
    let known = collect_known_subscription_accounts(paths);
    let filter_prov = provider_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(crate::settings::canonical_subscription_provider);
    let mut rows = Vec::new();
    for (key, entry) in &settings.account_subscriptions {
        let info = known.iter().find(|k| {
            k.canonical_key == *key || k.aliases.iter().any(|a| a == key)
        });
        let provider = info
            .and_then(|i| i.provider.clone())
            .or_else(|| infer_provider_from_sub_key(key));
        if let Some(fp) = filter_prov.as_deref()
            && provider.as_deref() != Some(fp)
        {
            continue;
        }
        let allow_rollover = crate::settings::plan_allows_subscription_rollover(
            info.and_then(|i| i.plan.as_deref()),
        );
        let effective =
            crate::settings::resolve_manual_subscription_until(entry, now, allow_rollover);
        rows.push(serde_json::json!({
            "key": key,
            "accountId": info.and_then(|i| i.account_id.clone()),
            "provider": provider,
            "label": info.and_then(|i| i.label.clone()),
            "plan": info.and_then(|i| i.plan.clone()),
            "activeUntil": entry.active_until,
            "renewCycle": entry.renew_cycle,
            "effectiveUntil": effective,
            "updatedAt": entry.updated_at,
            "source": entry.source.as_deref().unwrap_or(crate::settings::SUBSCRIPTION_SOURCE_MANUAL),
            "emailDate": entry.email_date,
        }));
    }
    serde_json::json!({
        "subscriptions": rows,
        "total": rows.len(),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn apply_account_subscription_settings(
    paths: &AppPaths,
    settings: &mut crate::settings::AppSettings,
    action: &str,
    id: Option<&str>,
    until: Option<&str>,
    cycle: Option<&str>,
    all: bool,
    provider_filter: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(bool, Value), AccountsError> {
    match action {
        "list" => Ok((
            false,
            list_account_subscriptions_json(paths, settings, provider_filter, now),
        )),
        "set" => {
            let raw_id = id.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
                AccountsError {
                    code: "invalid_arguments",
                    message: "Missing --id <account-id>.".into(),
                }
            })?;
            let raw_until = until.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
                AccountsError {
                    code: "invalid_arguments",
                    message: "Missing --until <YYYY-MM-DD|RFC3339>.".into(),
                }
            })?;
            let raw_cycle = cycle.unwrap_or(crate::settings::SUBSCRIPTION_CYCLE_NONE);
            let target = resolve_subscription_target(paths, raw_id)?;
            let alias_refs: Vec<&str> = target.aliases.iter().map(String::as_str).collect();
            let (stored_key, entry) = settings
                .set_manual_subscription(
                    &target.canonical_key,
                    &alias_refs,
                    raw_until,
                    raw_cycle,
                    Some(now.to_rfc3339()),
                )
                .map_err(|msg| AccountsError {
                    code: "invalid_arguments",
                    message: msg.into(),
                })?;
            let allow_rollover =
                crate::settings::plan_allows_subscription_rollover(target.plan.as_deref());
            let effective =
                crate::settings::resolve_manual_subscription_until(&entry, now, allow_rollover);
            Ok((
                true,
                serde_json::json!({
                    "action": "set",
                    "key": stored_key,
                    "requestedId": raw_id,
                    "accountId": target.account_id,
                    "provider": target.provider,
                    "label": target.label,
                    "plan": target.plan,
                    "activeUntil": entry.active_until,
                    "renewCycle": entry.renew_cycle,
                    "effectiveUntil": effective,
                    "total": settings.account_subscriptions.len(),
                }),
            ))
        }
        "clear" => {
            if all {
                let removed = settings.account_subscriptions.len();
                settings.account_subscriptions.clear();
                return Ok((
                    removed > 0,
                    serde_json::json!({
                        "action": "clear",
                        "all": true,
                        "removed": removed,
                        "total": 0,
                    }),
                ));
            }
            let raw_id = id.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
                AccountsError {
                    code: "invalid_arguments",
                    message: "Specify --id <account-id> or --all.".into(),
                }
            })?;
            let target = resolve_subscription_target(paths, raw_id)?;
            let alias_refs: Vec<&str> = target.aliases.iter().map(String::as_str).collect();
            let removed = settings.clear_manual_subscription(&target.canonical_key, &alias_refs);
            Ok((
                removed,
                serde_json::json!({
                    "action": "clear",
                    "key": target.canonical_key,
                    "requestedId": raw_id,
                    "removed": usize::from(removed),
                    "total": settings.account_subscriptions.len(),
                }),
            ))
        }
        _ => Err(AccountsError {
            code: "invalid_arguments",
            message: "Use accounts subscription list|set|clear.".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    use base64::Engine as _;
    use serde_json::json;

    fn encrypt_envelope(key: &[u8; 32], kind: &str, body: &Value) -> Value {
        let cipher = Aes256Gcm::new_from_slice(key).unwrap();
        let nonce_bytes = [7u8; 12];
        let pt = serde_json::to_vec(body).unwrap();
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), pt.as_slice())
            .unwrap();
        json!({
            "version": 1,
            "kind": kind,
            "algorithm": "AES-256-GCM",
            "nonce": base64::engine::general_purpose::STANDARD.encode(nonce_bytes),
            "ciphertext": base64::engine::general_purpose::STANDARD.encode(ct),
        })
    }

    fn write_cockpit_fixture(cockpit: &Path, key: &[u8; 32]) {
        fs::create_dir_all(cockpit.join("accounts")).unwrap();
        fs::create_dir_all(cockpit.join("github_copilot_accounts")).unwrap();
        fs::create_dir_all(cockpit.join("grok_accounts")).unwrap();
        fs::create_dir_all(cockpit.join("cursor_accounts")).unwrap();
        fs::write(
            cockpit.join("secure-account-storage.key"),
            base64::engine::general_purpose::STANDARD.encode(key),
        )
        .unwrap();

        fs::write(
            cockpit.join("accounts.json"),
            serde_json::to_vec(&json!({
                "accounts": [{ "id": "agy_u1" }, { "id": "agy_e1" }]
            }))
            .unwrap(),
        )
        .unwrap();
        let fixture_tok = |tag: &str| format!("tok-{tag}");
        fs::write(
            cockpit.join("accounts/agy_u1.json"),
            serde_json::to_vec(&encrypt_envelope(
                key,
                "antigravity",
                &json!({
                    "id": "agy_u1",
                    "email": "alpha.user@example.test",
                    "token": {
                        "access_token": fixture_tok("agy-u1"),
                        "refresh_token": "ref-agy-u1",
                        "expiry_timestamp": 1_800_000_000_i64,
                        "oauth_client_key": "antigravity_unified"
                    },
                    "quota": { "subscription_tier": "g1-ultra-tier" }
                }),
            ))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            cockpit.join("accounts/agy_e1.json"),
            serde_json::to_vec(&encrypt_envelope(
                key,
                "antigravity",
                &json!({
                    "id": "agy_e1",
                    "email": "beta.user@example.test",
                    "token": {
                        "access_token": fixture_tok("agy-e1"),
                        "refresh_token": "ref-agy-e1",
                        "expiry_timestamp": 1_800_000_000_i64,
                        "oauth_client_key": "antigravity_enterprise"
                    },
                    "quota": { "subscription_tier": "g1-pro-tier" }
                }),
            ))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            cockpit.join("github_copilot_accounts.json"),
            serde_json::to_vec(&json!({ "accounts": [{ "id": "gh_1" }] })).unwrap(),
        )
        .unwrap();
        fs::write(
            cockpit.join("github_copilot_accounts/gh_1.json"),
            serde_json::to_vec(&encrypt_envelope(
                key,
                "github_copilot",
                &json!({
                    "id": "gh_1",
                    "github_login": "octo-dev",
                    "github_access_token": "ghu_synthetic_token",
                    "copilot_plan": "individual"
                }),
            ))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            cockpit.join("grok_accounts.json"),
            serde_json::to_vec(&json!({ "accounts": [{ "id": "grk_1" }] })).unwrap(),
        )
        .unwrap();
        fs::write(
            cockpit.join("grok_accounts/grk_1.json"),
            serde_json::to_vec(&encrypt_envelope(
                key,
                "grok",
                &json!({
                    "id": "grk_1",
                    "email": "grok.user@example.test",
                    "access_token": fixture_tok("grok-1"),
                    "refresh_token": "ref-grok-1",
                    "token_endpoint": "https://auth.x.ai/oauth2/token",
                    "client_id": "grok-cli-test",
                    "plan_tier": "SUPERGROK"
                }),
            ))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            cockpit.join("cursor_accounts.json"),
            serde_json::to_vec(&json!({ "accounts": [{ "id": "cur_1" }] })).unwrap(),
        )
        .unwrap();
        fs::write(
            cockpit.join("cursor_accounts/cur_1.json"),
            serde_json::to_vec(&encrypt_envelope(
                key,
                "cursor",
                &json!({
                    "id": "cur_1",
                    "email": "cursor.user@example.test",
                    "cursor_auth_token": "tok-cursor-1",
                    "membership_type": "pro"
                }),
            ))
            .unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn provider_accounts_vault_imports_cockpit_envelopes_rotates_tokens_and_removes() {
        let root = std::env::temp_dir().join(format!(
            "zgs-provider-vault-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let data_dir = root.join("data");
        let cockpit_dir = root.join("cockpit");
        fs::create_dir_all(&data_dir).unwrap();
        let key = [0x42u8; 32];
        write_cockpit_fixture(&cockpit_dir, &key);

        let mut paths = AppPaths::for_data_dir(data_dir.clone());
        paths.isolated_data_root = true;
        paths.cockpit_dir = cockpit_dir;

        let preview = manage_provider_accounts(&paths, "preview", None, false, &[], &[], false, false, 0, false)
            .await
            .unwrap();
        assert_eq!(preview.total, 5);
        assert!(preview.accounts.iter().all(|a| !a.imported));
        assert!(!paths.provider_accounts_path().exists());

        let imported = manage_provider_accounts(&paths, "import", None, true, &[], &[], true, false, 0, false)
            .await
            .unwrap();
        assert_eq!(imported.changed, 5);
        assert_eq!(imported.total, 5);
        assert!(paths.provider_accounts_path().exists());

        let vault = read_imported_provider_accounts(&paths).unwrap();
        assert_eq!(vault.len(), 5);
        let agy_u1 = vault
            .values()
            .find(|a| a.email.as_deref() == Some("alpha.user@example.test"))
            .unwrap();
        assert_eq!(agy_u1.oauth_client_key.as_deref(), Some("antigravity_unified"));
        assert_eq!(agy_u1.provider, "antigravity");

        // CAS token rotation succeeds on matching prev tokens and rejects stale prev tokens.
        let newer_exp = DateTime::from_timestamp(1_900_000_000, 0).unwrap();
        assert!(save_provider_token_rotation(
            &paths,
            &agy_u1.account_id,
            "tok-agy-u1",
            "ref-agy-u1",
            "tok-agy-u1-rotated",
            Some("ref-agy-u1-rotated"),
            Some(newer_exp),
        ));
        assert!(!save_provider_token_rotation(
            &paths,
            &agy_u1.account_id,
            "tok-agy-u1",
            "ref-agy-u1",
            "tok-stale",
            None,
            None,
        ));
        let after_rot = read_imported_provider_accounts(&paths).unwrap();
        let rotated = after_rot.get(&agy_u1.account_id).unwrap();
        assert_eq!(rotated.access_token, "tok-agy-u1-rotated");
        assert_eq!(rotated.refresh_token, "ref-agy-u1-rotated");

        let ver_at = Utc::now();
        let sub_until = ver_at + chrono::Duration::days(20);
        assert!(mark_provider_account_verified(
            &paths,
            &agy_u1.account_id,
            Some("ULTRA"),
            Some(sub_until),
            ver_at,
        ));
        let after_ver = read_imported_provider_accounts(&paths).unwrap();
        assert_eq!(after_ver.get(&agy_u1.account_id).unwrap().plan.as_deref(), Some("ULTRA"));
        assert_eq!(after_ver.get(&agy_u1.account_id).unwrap().verified_at, Some(ver_at));
        assert_eq!(
            after_ver.get(&agy_u1.account_id).unwrap().subscription_active_until,
            Some(sub_until)
        );

        // Re-importing older Cockpit envelopes must preserve fresher rotated tokens & verified metadata!
        let sync_res = sync_cockpit_accounts(&paths).await.unwrap();
        assert_eq!(sync_res.get("importedToVault").and_then(|v| v.as_u64()), Some(5));
        assert!(paths.cockpit_accounts_path().exists());
        let after_sync = read_imported_provider_accounts(&paths).unwrap();
        let synced_u1 = after_sync.get(&agy_u1.account_id).unwrap();
        assert_eq!(synced_u1.access_token, "tok-agy-u1-rotated", "older Cockpit snapshot must not overwrite newer rotated access token");
        assert_eq!(synced_u1.refresh_token, "ref-agy-u1-rotated");
        assert_eq!(synced_u1.plan.as_deref(), Some("ULTRA"), "older Cockpit snapshot must not downgrade verified plan");
        assert_eq!(synced_u1.verified_at, Some(ver_at));
        assert_eq!(synced_u1.subscription_active_until, Some(sub_until));
        assert_eq!(
            sync_res.get("vaultChanged").and_then(|v| v.as_u64()),
            Some(0),
            "re-importing unchanged/older Cockpit snapshots after rotation & verify must not rewrite vault"
        );

        // `--provider` filter must scope `remove` and `verify` cleanly.
        let wrong_prov_rem = manage_provider_accounts(
            &paths,
            "remove",
            Some("copilot"),
            false,
            &[],
            std::slice::from_ref(&agy_u1.account_id),
            false,
            false,
            0,
            false,
        )
        .await
        .unwrap();
        assert_eq!(wrong_prov_rem.changed, 0, "provider-scoped remove must not delete other providers");
        assert!(
            manage_provider_accounts(
                &paths,
                "verify",
                Some("copilot"),
                false,
                &[],
                std::slice::from_ref(&agy_u1.account_id),
                false,
                false,
                0,
                false,
            )
            .await
            .is_err(),
            "provider-scoped verify must reject IDs from other providers"
        );

        // Remove all accounts deletes the vault file cleanly.
        let all_ids: Vec<String> = after_sync.keys().cloned().collect();
        let rem = manage_provider_accounts(&paths, "remove", None, false, &[], &all_ids, false, false, 0, false)
            .await
            .unwrap();
        assert_eq!(rem.total, 0);
        assert_eq!(rem.changed, 5);
        assert!(!paths.provider_accounts_path().exists());

        let _ = fs::remove_dir_all(&root);
    }
}
