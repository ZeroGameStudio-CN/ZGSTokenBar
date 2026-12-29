use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dpapi::{decrypt_cockpit_envelope, dpapi_protect, dpapi_unprotect, read_cockpit_storage_key};
use crate::paths::{
    AppPaths, FileLock, atomic_write_locked, atomic_write_unlocked, codex_account_selector,
    hash_usage_identity, mask_email, sha256_hex,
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
    let encrypted = fs::read(&vault).map_err(|e| AccountsError {
        code: "store_unavailable",
        message: e.to_string(),
    })?;
    let plaintext = dpapi_unprotect(&encrypted).map_err(|e| AccountsError {
        code: "store_unavailable",
        message: e.to_string(),
    })?;
    let rows: Vec<ImportedCodexLogin> = serde_json::from_slice(&plaintext).map_err(|e| AccountsError {
        code: "store_unavailable",
        message: e.to_string(),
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
        let raw = fs::read_to_string(f).map_err(|_| AccountsError {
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

fn read_cockpit_codex_index_ids(cockpit_dir: &Path) -> Vec<String> {
    if let Some(rows) = crate::agy_db::query_readonly_text_rows(
        &cockpit_dir.join("codex_accounts.sqlite"),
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
    let index_path = cockpit_dir.join("codex_accounts.json");
    let Ok(raw) = fs::read_to_string(&index_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(arr) = val.get("accounts").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|entry| entry.get("id").and_then(|v| v.as_str()))
        .filter(|id| is_safe_cockpit_account_id(id))
        .map(String::from)
        .collect()
}

/// Read local Cockpit Tools Codex account directory (decrypting AES-256-GCM envelopes),
/// including cached `quota.raw_data` snapshots for offline/401 fallback.
pub fn read_cockpit_codex_snapshots(paths: &AppPaths) -> HashMap<String, CockpitCodexSnapshot> {
    let accounts_dir = paths.cockpit_dir.join("codex_accounts");
    let Some(key_bytes) = read_cockpit_storage_key(&paths.cockpit_dir) else {
        return HashMap::new();
    };
    let ids = read_cockpit_codex_index_ids(&paths.cockpit_dir);
    let mut out: HashMap<String, CockpitCodexSnapshot> = HashMap::new();
    for id in ids {
        let file = accounts_dir.join(format!("{id}.json"));
        let Ok(enc_raw) = fs::read_to_string(&file) else {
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
            email: login.email,
            plan: login.plan,
            access_token: login.access_token,
            refresh_token: login.refresh_token,
            raw_quota_data,
            usage_updated_at,
            reset_credits_available,
            reset_credits_next_expiry,
        };
        let replace = match out.get(&login.account_id) {
            None => true,
            Some(prev) => snap.usage_updated_at > prev.usage_updated_at,
        };
        if replace {
            out.insert(login.account_id, snap);
        }
    }
    out
}

/// Read local Cockpit Tools Codex account directory (decrypting AES-256-GCM envelopes),
/// filtering out disabled/revoked logins and preferring the freshest snapshot per account_id.
pub fn read_cockpit_codex_library(paths: &AppPaths) -> Vec<ImportedCodexLogin> {
    let mut best: BTreeMap<String, (Option<DateTime<Utc>>, ImportedCodexLogin)> = BTreeMap::new();
    let accounts_dir = paths.cockpit_dir.join("codex_accounts");
    let Some(key_bytes) = read_cockpit_storage_key(&paths.cockpit_dir) else {
        return Vec::new();
    };
    let ids = read_cockpit_codex_index_ids(&paths.cockpit_dir);
    for id in ids {
        let file = accounts_dir.join(format!("{id}.json"));
        let Ok(enc_raw) = fs::read_to_string(&file) else {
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
        let updated_at = parse_ts(dec.get("usage_updated_at"));
        let replace = match best.get(&login.account_id) {
            None => true,
            Some((prev_ts, _)) => updated_at > *prev_ts,
        };
        if replace {
            best.insert(login.account_id.clone(), (updated_at, login));
        }
    }
    best.into_values().map(|(_, login)| login).collect()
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
            let mut rows: Vec<CodexAccountRow> = saved
                .values()
                .map(|l| CodexAccountRow {
                    id: codex_account_selector(&l.account_id),
                    label: masked_label(l),
                    imported: true,
                    active: None,
                    plan: l.plan.clone(),
                    status: None,
                    captured_at: None,
                    windows: None,
                    source: Some(if l.cockpit_linked { "cockpit" } else { "file" }.into()),
                    account_today_tokens: None,
                    account_today_date: None,
                    account_today_source: None,
                    account_lifetime_tokens: None,
                })
                .collect();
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
        "preview" => {
            let saved = read_imported_codex(paths).unwrap_or_default();
            let (candidates, skipped, src_tag) = if !files.is_empty() {
                let (c, sk) = parse_backup_files(files)?;
                (c, sk, "file")
            } else {
                (read_cockpit_codex_library(paths), 0, "cockpit")
            };
            let mut rows: Vec<CodexAccountRow> = candidates
                .iter()
                .map(|l| CodexAccountRow {
                    id: codex_account_selector(&l.account_id),
                    label: masked_label(l),
                    imported: saved.contains_key(&l.account_id),
                    active: None,
                    plan: l.plan.clone(),
                    status: None,
                    captured_at: None,
                    windows: None,
                    source: Some(src_tag.into()),
                    account_today_tokens: None,
                    account_today_date: None,
                    account_today_source: None,
                    account_lifetime_tokens: None,
                })
                .collect();
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            let (page, total, next_offset) = paginate(&rows, offset);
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
            let mut rows: Vec<CodexAccountRow> = saved
                .values()
                .map(|l| CodexAccountRow {
                    id: codex_account_selector(&l.account_id),
                    label: masked_label(l),
                    imported: true,
                    active: None,
                    plan: l.plan.clone(),
                    status: None,
                    captured_at: None,
                    windows: None,
                    source: Some(if l.cockpit_linked { "cockpit" } else { "file" }.into()),
                    account_today_tokens: None,
                    account_today_date: None,
                    account_today_source: None,
                    account_lifetime_tokens: None,
                })
                .collect();
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            let (page, total, next_offset) = paginate(&rows, offset);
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
            let mut rows: Vec<CodexAccountRow> = saved_after
                .values()
                .map(|l| CodexAccountRow {
                    id: codex_account_selector(&l.account_id),
                    label: masked_label(l),
                    imported: true,
                    active: None,
                    plan: l.plan.clone(),
                    status: None,
                    captured_at: None,
                    windows: None,
                    source: Some(if l.cockpit_linked { "cockpit" } else { "file" }.into()),
                    account_today_tokens: None,
                    account_today_date: None,
                    account_today_source: None,
                    account_lifetime_tokens: None,
                })
                .collect();
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            let (page, total, next_offset) = paginate(&rows, offset);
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
            let cache_val = fs::read_to_string(paths.quota_cache_path())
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
                                        .and_then(|h| super::strategy::lookup_previous_reset(h, &sel, &label, ticks))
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
                    rows.push(CodexAccountRow {
                        id: sel,
                        label: masked_label(login),
                        imported: true,
                        active: Some(active),
                        plan: card
                            .get("badge")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .or_else(|| login.plan.clone()),
                        status: Some("observed".into()),
                        captured_at: cap,
                        windows: Some(windows),
                        source: Some(if login.cockpit_linked { "cockpit" } else { "file" }.into()),
                        account_today_tokens,
                        account_today_date,
                        account_today_source,
                        account_lifetime_tokens,
                    });
                } else {
                    rows.push(CodexAccountRow {
                        id: sel,
                        label: masked_label(login),
                        imported: true,
                        active: Some(false),
                        plan: login.plan.clone(),
                        status: Some("not_observed".into()),
                        captured_at: None,
                        windows: Some(Vec::new()),
                        source: Some(if login.cockpit_linked { "cockpit" } else { "file" }.into()),
                        account_today_tokens: None,
                        account_today_date: None,
                        account_today_source: None,
                        account_lifetime_tokens: None,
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
    let raw = fs::read_to_string(paths.cockpit_accounts_path()).ok()?;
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

fn deduplicate_cockpit_platforms(raw_ids: Vec<String>) -> Vec<(String, String)> {
    let raw_set: HashSet<&str> = raw_ids.iter().map(String::as_str).collect();
    let mut seen_canon = HashSet::new();
    let mut out = Vec::new();
    for raw in &raw_ids {
        let canon = canon_cockpit_platform(raw.as_str());
        if raw != canon && raw_set.contains(canon) {
            continue;
        }
        if seen_canon.insert(canon.to_string()) {
            out.push((raw.clone(), canon.to_string()));
        }
    }
    out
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
            if let Some(filter) = platform {
                if canon_id != canon_cockpit_platform(filter) {
                    continue;
                }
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

fn apply_cockpit_quota_json(canon_pid: &str, saved_acc: &mut CockpitSavedAccount, q: &Value) {
    if let Some(quota) = q.get("quota") {
        saved_acc.quota_status = quota
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("unavailable")
            .to_string();
        saved_acc.sampled_at = parse_ts(quota.get("updatedAt"));
        if let Some(data) = quota.get("data") {
            saved_acc.windows = parse_cockpit_quota_windows(canon_pid, data);
            saved_acc.subscription_active_until = saved_acc
                .subscription_active_until
                .or_else(|| super::subscription_until(data));
        }
    }
}

pub async fn sync_cockpit_accounts(paths: &AppPaths) -> Result<Value, AccountsError> {
    const COCKPIT_QUOTA_REFRESH_MAX_AGE_SECS: i64 = 25 * 60;
    const COCKPIT_REFRESH_CONCURRENCY: usize = 3;

    let exe = find_cockpit_cli().ok_or_else(|| AccountsError {
        code: "cockpit_cli_unavailable",
        message: "Cockpit's account CLI is unavailable.".into(),
    })?;
    let plats_val = run_cockpit_json(&exe, &["account", "platforms", "--json"])
        .await
        .ok_or_else(|| AccountsError {
            code: "cockpit_cli_unavailable",
            message: "Cockpit's account CLI failed.".into(),
        })?;
    let raw_plat_ids: Vec<String> = plats_val
        .as_array()
        .ok_or_else(|| AccountsError {
            code: "cockpit_invalid_response",
            message: "Invalid platforms response.".into(),
        })?
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    let plat_pairs = deduplicate_cockpit_platforms(raw_plat_ids);

    let prev_saved = load_cockpit_saved(paths);
    let mut prev_by_plat: HashMap<String, CockpitSavedPlatform> = HashMap::new();
    if let Some(s) = &prev_saved {
        for p in &s.platforms {
            let cid = canon_cockpit_platform(&p.id).to_string();
            prev_by_plat.entry(cid.clone()).or_insert_with(|| CockpitSavedPlatform {
                id: cid,
                accounts: p.accounts.clone(),
            });
        }
    }
    let now = Utc::now();

    let mut groups = Vec::new();
    for (cli_pid, canon_pid) in plat_pairs {
        let Some(list_val) = run_cockpit_json(&exe, &["account", "list", &cli_pid, "--json"]).await
        else {
            // Preserve previously saved accounts for this platform on transient CLI failure/timeout.
            if let Some(prev_group) = prev_by_plat.get(&canon_pid) {
                groups.push(prev_group.clone());
            }
            continue;
        };
        let prev_accs: HashMap<&str, &CockpitSavedAccount> = prev_by_plat
            .get(&canon_pid)
            .map(|p| p.accounts.iter().map(|a| (a.id.as_str(), a)).collect())
            .unwrap_or_default();
        let mut accs = Vec::new();
        let mut refresh_indices: Vec<usize> = Vec::new();
        let supports_quota_refresh =
            matches!(canon_pid.as_str(), "antigravity" | "github-copilot" | "grok" | "cursor");

        if let Some(arr) = list_val.as_array() {
            for item in arr {
                let Some(id) = item.get("id").and_then(|v| v.as_str()) else { continue };
                if item.get("disabled").and_then(|v| v.as_bool()) == Some(true)
                    || item.get("revoked").and_then(|v| v.as_bool()) == Some(true)
                    || item.get("active").and_then(|v| v.as_bool()) == Some(false)
                {
                    continue;
                }
                if let Some(sub_end) = parse_ts(
                    item.get("subscription_active_until")
                        .or_else(|| item.get("subscriptionActiveUntil")),
                ) {
                    if sub_end <= now {
                        continue;
                    }
                }
                let email = item.get("email").and_then(|v| v.as_str());
                let name = item.get("name").and_then(|v| v.as_str());
                let label = email
                    .filter(|e| e.contains('@'))
                    .map(mask_email)
                    .or_else(|| name.map(|s| s.to_string()))
                    .unwrap_or_else(|| canon_pid.clone());
                let mut saved_acc = CockpitSavedAccount {
                    id: id.to_string(),
                    label,
                    identity_hash: hash_usage_identity(email),
                    name_hash: hash_usage_identity(name),
                    plan: item.get("plan").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    subscription_active_until: super::subscription_until(item),
                    quota_status: "unavailable".into(),
                    sampled_at: None,
                    windows: Vec::new(),
                };
                if let Some(q) =
                    run_cockpit_json(&exe, &["account", "quota", &cli_pid, id, "--json"]).await
                {
                    apply_cockpit_quota_json(&canon_pid, &mut saved_acc, &q);
                } else if let Some(prev) = prev_accs.get(id) {
                    if has_usable_cockpit_windows(prev, now) {
                        saved_acc.quota_status = prev.quota_status.clone();
                        saved_acc.sampled_at = prev.sampled_at;
                        saved_acc.windows = prev.windows.clone();
                        saved_acc.subscription_active_until = saved_acc
                            .subscription_active_until
                            .or(prev.subscription_active_until);
                    }
                }
                let needs_live_refresh = supports_quota_refresh
                    && (saved_acc.quota_status != "available"
                        || saved_acc.windows.is_empty()
                        || saved_acc.sampled_at.is_none_or(|t| {
                            (now - t).num_seconds() > COCKPIT_QUOTA_REFRESH_MAX_AGE_SECS
                        }));
                let idx = accs.len();
                accs.push(saved_acc);
                if needs_live_refresh {
                    refresh_indices.push(idx);
                }
            }
        }

        for chunk in refresh_indices.chunks(COCKPIT_REFRESH_CONCURRENCY) {
            let mut join_set = tokio::task::JoinSet::new();
            for &idx in chunk {
                let exe_c = exe.clone();
                let cli_pid_c = cli_pid.clone();
                let acc_id = accs[idx].id.clone();
                join_set.spawn(async move {
                    let res = run_cockpit_json_timeout(
                        &exe_c,
                        &["account", "quota", &cli_pid_c, &acc_id, "--refresh", "--json"],
                        15,
                    )
                    .await;
                    (idx, res)
                });
            }
            while let Some(Ok((idx, Some(q)))) = join_set.join_next().await {
                let mut candidate = accs[idx].clone();
                apply_cockpit_quota_json(&canon_pid, &mut candidate, &q);
                if !candidate.windows.is_empty() || accs[idx].windows.is_empty() {
                    accs[idx] = candidate;
                }
            }
        }

        groups.push(CockpitSavedPlatform {
            id: canon_pid,
            accounts: accs,
        });
    }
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
    }
    Ok(out)
}

fn find_cockpit_cli() -> Option<PathBuf> {
    let local = crate::paths::appdata_local();
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let mut roots = vec![local.clone(), local.join("Programs")];
    if let Some(p) = pf {
        roots.push(p);
    }
    for root in roots {
        let p = root.join("Cockpit Tools").join("cockpit-cli-bundled.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

async fn run_cockpit_json(exe: &Path, args: &[&str]) -> Option<Value> {
    run_cockpit_json_timeout(exe, args, 8).await
}

async fn run_cockpit_json_timeout(exe: &Path, args: &[&str], timeout_secs: u64) -> Option<Value> {
    let mut cmd = tokio::process::Command::new(exe);
    crate::env_hygiene::configure_agy_cli_command(&mut cmd);
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .creation_flags(0x0800_0000)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn parse_cockpit_quota_windows(platform: &str, data: &Value) -> Vec<CockpitSavedWindow> {
    let mut out = Vec::new();
    match platform {
        "antigravity" | "antigravity_ide" => {
            if let Some(models) = data.get("models").and_then(|v| v.as_array()) {
                // Prioritize the 4 canonical pool summary buckets so accounts that also list
                // 20+ per-model 5h mirrors ahead of them never lose their 7d/5h summary windows
                // to the 8-window truncation limit.
                let mut canonical: [Option<CockpitSavedWindow>; 4] = [None, None, None, None];
                let mut fallback = Vec::new();
                for m in models {
                    let Some(name) = m.get("name").and_then(|v| v.as_str()) else { continue };
                    let Some(rem) = m.get("percentage").and_then(|v| v.as_f64()) else { continue };
                    let used_percent = Some((100.0 - rem).clamp(0.0, 100.0));
                    let resets_at = parse_ts(m.get("reset_time"));
                    let canonical_slot = match name {
                        "gemini-weekly" => Some((0, "Gemini · 7d", 7 * 86_400)),
                        "gemini-5h" => Some((1, "Gemini · 5h", 5 * 3600)),
                        "3p-weekly" => Some((2, "Claude/GPT · 7d", 7 * 86_400)),
                        "3p-5h" => Some((3, "Claude/GPT · 5h", 5 * 3600)),
                        _ => None,
                    };
                    if let Some((idx, label, dur)) = canonical_slot {
                        canonical[idx] = Some(CockpitSavedWindow {
                            id: label.to_string(),
                            label: label.to_string(),
                            used_percent,
                            resets_at,
                            unlimited: false,
                            duration_seconds: dur,
                        });
                    } else {
                        let label = m
                            .get("display_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or(name)
                            .to_string();
                        fallback.push(CockpitSavedWindow {
                            id: label.clone(),
                            label,
                            used_percent,
                            resets_at,
                            unlimited: false,
                            duration_seconds: 0,
                        });
                    }
                }
                let canonical_list: Vec<CockpitSavedWindow> =
                    canonical.into_iter().flatten().collect();
                if !canonical_list.is_empty() {
                    out = canonical_list;
                } else {
                    out = fallback;
                }
            }
        }
        "github-copilot" => {
            if let Some(wins) = data.get("windows").and_then(|v| v.as_object()) {
                let reset = parse_ts(data.get("resetDate"))
                    .or_else(|| parse_ts(data.get("limitedResetAt")));
                for key in ["premium_interactions", "chat", "completions"] {
                    if let Some(q) = wins.get(key) {
                        let unlimited = q.get("unlimited").and_then(|v| v.as_bool()).unwrap_or(false);
                        if !unlimited && q.get("hasQuota").and_then(|v| v.as_bool()) == Some(false) {
                            continue;
                        }
                        let rem = q.get("remainingPercent").and_then(|v| v.as_f64());
                        out.push(CockpitSavedWindow {
                            id: key.into(),
                            label: key.into(),
                            used_percent: if unlimited { None } else { rem.map(|r| (100.0 - r).clamp(0.0, 100.0)) },
                            resets_at: reset,
                            unlimited,
                            duration_seconds: 30 * 86_400,
                        });
                    }
                }
            }
        }
        "grok" => {
            if let Some(used) = data.get("weeklyLimitPercent").and_then(|v| v.as_f64()) {
                out.push(CockpitSavedWindow {
                    id: "credits".into(),
                    label: "7d".into(),
                    used_percent: Some(used.clamp(0.0, 100.0)),
                    resets_at: parse_ts(data.get("periodEnd")),
                    unlimited: false,
                    duration_seconds: 7 * 86_400,
                });
            }
        }
        "cursor" => {
            if let Some(used) = data
                .get("plan")
                .and_then(|p| p.get("usedPercent"))
                .and_then(|v| v.as_f64())
            {
                out.push(CockpitSavedWindow {
                    id: "plan".into(),
                    label: "Plan".into(),
                    used_percent: Some(used.clamp(0.0, 100.0)),
                    resets_at: parse_ts(data.get("plan").and_then(|p| p.get("resetDate"))),
                    unlimited: false,
                    duration_seconds: 30 * 86_400,
                });
            }
        }
        _ => {}
    }
    out.truncate(8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cockpit_antigravity_preserves_canonical_windows_ahead_of_per_model_entries() {
        let mut models = Vec::new();
        for i in 0..15 {
            models.push(json!({
                "display_name": format!("Gemini Model {i}"),
                "name": format!("gemini-model-{i}"),
                "percentage": 6,
                "reset_time": "2026-12-27T12:08:53Z"
            }));
        }
        models.push(json!({
            "display_name": "Weekly Limit Remaining",
            "name": "gemini-weekly",
            "percentage": 75,
            "reset_time": "2026-12-30T11:11:46Z"
        }));
        models.push(json!({
            "display_name": "Five Hour Limit Remaining",
            "name": "gemini-5h",
            "percentage": 6,
            "reset_time": "2026-12-27T12:08:53Z"
        }));
        models.push(json!({
            "display_name": "Weekly Limit Remaining",
            "name": "3p-weekly",
            "percentage": 18,
            "reset_time": "2026-12-30T14:22:11Z"
        }));
        models.push(json!({
            "display_name": "Five Hour Limit Remaining",
            "name": "3p-5h",
            "percentage": 100,
            "reset_time": ""
        }));

        let wins = parse_cockpit_quota_windows("antigravity", &json!({ "models": models }));
        let labels: Vec<&str> = wins.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, vec!["Gemini · 7d", "Gemini · 5h", "Claude/GPT · 7d", "Claude/GPT · 5h"]);
        assert_eq!(wins[0].duration_seconds, 604_800);
        assert_eq!(wins[0].used_percent, Some(25.0));
        assert_eq!(wins[1].duration_seconds, 18_000);
        assert_eq!(wins[1].used_percent, Some(94.0));
        assert_eq!(wins[2].duration_seconds, 604_800);
        assert_eq!(wins[2].used_percent, Some(82.0));
        assert_eq!(wins[3].duration_seconds, 18_000);
        assert_eq!(wins[3].resets_at, None);
    }

    #[test]
    fn cockpit_copilot_parses_date_only_reset_skips_unentitled_and_sets_monthly_duration() {
        let data = json!({
            "limitedResetAt": 1_799_020_800_i64,
            "resetDate": "2027-01-01",
            "windows": {
                "chat": { "entitlement": 200.0, "hasQuota": true, "remaining": 150.0, "remainingPercent": 75.0, "unlimited": false },
                "completions": { "entitlement": 2000.0, "hasQuota": true, "remaining": 2000.0, "remainingPercent": 100.0, "unlimited": false },
                "premium_interactions": { "entitlement": 0.0, "hasQuota": false, "remaining": 0.0, "remainingPercent": 0.0, "unlimited": false }
            }
        });
        let wins = parse_cockpit_quota_windows("github-copilot", &data);
        let labels: Vec<&str> = wins.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, vec!["chat", "completions"]);
        assert_eq!(wins[0].duration_seconds, 30 * 86_400);
        assert_eq!(wins[0].used_percent, Some(25.0));
        assert_eq!(
            wins[0].resets_at.map(|t| t.format("%Y-%m-%d").to_string()),
            Some("2027-01-01".into())
        );

        let cursor = parse_cockpit_quota_windows(
            "cursor",
            &json!({ "plan": { "usedPercent": 42.0, "resetDate": "2027-01-15" } }),
        );
        assert_eq!(cursor.len(), 1);
        assert_eq!(cursor[0].duration_seconds, 30 * 86_400);
        assert_eq!(
            cursor[0].resets_at.map(|t| t.format("%Y-%m-%d").to_string()),
            Some("2027-01-15".into())
        );
    }
}
