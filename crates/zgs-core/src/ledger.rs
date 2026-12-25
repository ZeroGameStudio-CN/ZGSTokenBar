use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{
    AppPaths, FileLock, atomic_write_unlocked, sha256_hex, system_time_to_dotnet_ticks,
};
use crate::rate::{provider_display_name, provider_order};
use crate::scanner::{collect_recent_jsonl, json_i64, parse_ts};
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

pub const CODEX_INDEX_SCHEMA: i32 = 9;
pub const CODEX_ACCOUNTING_VERSION: i32 = 2;
pub const EXTERNAL_LEDGER_SCHEMA: i32 = 2;

// ═══════════════════════════════════════════════════════════════════════
// CODEX LEDGER SCHEMA (100% compatible with codex-token-usage-index.json)
// ═══════════════════════════════════════════════════════════════════════

fn de_null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDailyModelUsage {
    pub local_date: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub pricing_tier: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub is_long_context: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub input_tokens: i64,
    #[serde(default, deserialize_with = "de_null_default")]
    pub cached_input_tokens: i64,
    #[serde(default, deserialize_with = "de_null_default")]
    pub output_tokens: i64,
    #[serde(default, deserialize_with = "de_null_default")]
    pub unattributed_tokens: i64,
    #[serde(default, deserialize_with = "de_null_default")]
    pub cache_write_input_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexFileIndex {
    pub key: String,
    #[serde(default)]
    pub length: i64,
    #[serde(default)]
    pub last_write_time_utc_ticks: i64,
    #[serde(default)]
    pub has_token_data: bool,
    #[serde(default)]
    pub total_tokens: i64,
    #[serde(default)]
    pub last_total_tokens: i64,
    #[serde(default)]
    pub latest_local_date: Option<String>,
    #[serde(default)]
    pub latest_day_tokens: i64,
    #[serde(default)]
    pub input_tokens: Option<i64>,
    #[serde(default)]
    pub cached_input_tokens: Option<i64>,
    #[serde(default)]
    pub last_input_tokens: Option<i64>,
    #[serde(default)]
    pub last_cached_input_tokens: Option<i64>,
    #[serde(default)]
    pub latest_day_input_tokens: Option<i64>,
    #[serde(default)]
    pub latest_day_cached_input_tokens: Option<i64>,
    #[serde(default)]
    pub accounting_version: i32,
    #[serde(default)]
    pub legacy_lifetime_only: Option<bool>,
    #[serde(default)]
    pub daily_model_usage: Option<Vec<CodexDailyModelUsage>>,
    #[serde(default)]
    pub baseline_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_accounting_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_current_service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_last_cache_write_input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_last_cached_input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_last_input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_last_output_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_last_total_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_scanned_length: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexTokenUsageIndex {
    pub schema_version: i32,
    #[serde(default, deserialize_with = "de_null_default")]
    pub files: Vec<CodexFileIndex>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub conversation_history: Vec<Value>,
    #[serde(default)]
    pub historical_baseline_tokens: Option<i64>,
    #[serde(default)]
    pub historical_baseline_at: Option<DateTime<Utc>>,
}

impl Default for CodexTokenUsageIndex {
    fn default() -> Self {
        Self {
            schema_version: CODEX_INDEX_SCHEMA,
            files: Vec::new(),
            conversation_history: Vec::new(),
            historical_baseline_tokens: None,
            historical_baseline_at: None,
        }
    }
}

/// Lean, zero-`flatten` read-only projection of `codex-token-usage-index.json` used when
/// computing summaries without writing back: skips `conversationHistory` and all spend/cursor
/// fields, cutting 13 MB JSON peak heap usage by >10x!
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexSummaryFile {
    #[serde(default)]
    has_token_data: bool,
    #[serde(default)]
    total_tokens: i64,
    #[serde(default)]
    latest_local_date: Option<String>,
    #[serde(default)]
    latest_day_tokens: i64,
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    cached_input_tokens: Option<i64>,
    #[serde(default)]
    accounting_version: i32,
    #[serde(default)]
    legacy_lifetime_only: Option<bool>,
    #[serde(default)]
    daily_model_usage: Option<Vec<CodexDailyModelUsage>>,
    #[serde(default)]
    baseline_tokens: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexSummaryIndex {
    schema_version: i32,
    #[serde(default, deserialize_with = "de_null_default")]
    files: Vec<CodexSummaryFile>,
    #[serde(default)]
    historical_baseline_tokens: Option<i64>,
}

// ═══════════════════════════════════════════════════════════════════════
// EXTERNAL LEDGER SCHEMA (100% compatible with provider-token-ledger-v1.json)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ExternalDayCache {
    #[serde(rename = "i")]
    pub input: i64,
    #[serde(rename = "r")]
    pub cached_read: i64,
    #[serde(rename = "w", default)]
    pub cache_write: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalFileEntry {
    pub provider: String,
    pub length: i64,
    pub last_write_utc_ticks: i64,
    #[serde(default, deserialize_with = "de_null_default")]
    pub by_day: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_day_cache: Option<BTreeMap<String, ExternalDayCache>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalProviderLedgerState {
    pub schema_version: i32,
    pub updated_at: DateTime<Utc>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub files: BTreeMap<String, ExternalFileEntry>,
}

impl Default for ExternalProviderLedgerState {
    fn default() -> Self {
        Self {
            schema_version: EXTERNAL_LEDGER_SCHEMA,
            updated_at: Utc::now(),
            files: BTreeMap::new(),
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// AGGREGATED VIEW FOR UI & INSPECT
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTokenShare {
    pub provider_id: String,
    pub display_name: String,
    pub tokens: i64,
    pub share_percent: f64,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_hit_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeatmapDay {
    pub date: String,
    pub total: i64,
    pub by_provider: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedTokenSummary {
    pub updated_at: DateTime<Utc>,
    /// Combined all-time total across Codex (including historical baseline) + AGY + Grok + Claude.
    pub all_time_total: i64,
    pub codex_total: i64,
    pub today_total: i64,
    pub day_average_84d: i64,
    pub week_average_12w: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today_usd_estimate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yesterday_usd_estimate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_30d_usd_estimate: Option<f64>,
    /// Breakdowns keyed by "today", "week", "30d", "all".
    pub periods: BTreeMap<String, Vec<ProviderTokenShare>>,
    /// 84-day (12-week) calendar series ending today.
    pub heatmap_84d: Vec<HeatmapDay>,
}

pub struct UnifiedTokenLedger {
    paths: AppPaths,
    codex_write_protected: bool,
    ext_write_protected: bool,
    cached_summary: UnifiedTokenSummary,
    last_summary_day: Option<NaiveDate>,
    last_codex_sig: Option<(u64, i64)>,
    last_ext_sig: Option<(u64, i64)>,
}

impl UnifiedTokenLedger {
    pub fn new(paths: AppPaths) -> Self {
        let mut ledger = Self {
            paths,
            codex_write_protected: false,
            ext_write_protected: false,
            cached_summary: UnifiedTokenSummary::default(),
            last_summary_day: None,
            last_codex_sig: None,
            last_ext_sig: None,
        };
        ledger.load_snapshot();
        ledger
    }

    pub fn summary(&self) -> &UnifiedTokenSummary {
        &self.cached_summary
    }

    /// Read existing on-disk ledgers without modifying anything via streaming lean structs,
    /// then drop immediately so large ledger JSON files NEVER bloat resident RAM.
    pub fn load_snapshot(&mut self) -> UnifiedTokenSummary {
        let codex = self.read_codex_summary();
        let ext = self.read_ext_state();
        self.cached_summary = build_summary_from(codex.as_ref(), ext.as_ref());
        self.last_summary_day = Some(Local::now().date_naive());
        self.cached_summary.clone()
    }

    /// Incrementally refresh both Codex and External (AGY/Claude/Grok) ledgers under cross-process locks,
    /// skipping full index deserialization when no recent session file has changed (unless local date rolled over).
    pub fn refresh(&mut self, now: DateTime<Utc>) -> UnifiedTokenSummary {
        let codex_updated = self.refresh_codex(now);
        let ext_updated = self.refresh_external(now);
        let today = Local::now().date_naive();
        let day_changed = self.last_summary_day != Some(today);
        if codex_updated || ext_updated || day_changed || self.cached_summary.all_time_total == 0 {
            let codex = self.read_codex_summary();
            let ext = self.read_ext_state();
            self.cached_summary = build_summary_from(codex.as_ref(), ext.as_ref());
            self.last_summary_day = Some(today);
        }
        self.cached_summary.clone()
    }

    fn read_codex_summary(&mut self) -> Option<CodexSummaryIndex> {
        if self.codex_write_protected {
            return None;
        }
        let p = self.paths.codex_ledger_path();
        if !p.exists() {
            return Some(CodexSummaryIndex {
                schema_version: CODEX_INDEX_SCHEMA,
                ..Default::default()
            });
        }
        match File::open(&p)
            .ok()
            .and_then(|f| serde_json::from_reader::<_, CodexSummaryIndex>(BufReader::with_capacity(64 * 1024, f)).ok())
        {
            Some(idx) if idx.schema_version >= 1 && idx.schema_version <= CODEX_INDEX_SCHEMA => {
                Some(idx)
            }
            _ => {
                self.codex_write_protected = true;
                None
            }
        }
    }

    fn read_codex_index(&mut self) -> Option<CodexTokenUsageIndex> {
        if self.codex_write_protected {
            return None;
        }
        let p = self.paths.codex_ledger_path();
        if !p.exists() {
            return Some(CodexTokenUsageIndex::default());
        }
        match File::open(&p)
            .ok()
            .and_then(|f| serde_json::from_reader::<_, CodexTokenUsageIndex>(BufReader::with_capacity(64 * 1024, f)).ok())
        {
            Some(idx) if idx.schema_version >= 1 && idx.schema_version <= CODEX_INDEX_SCHEMA => {
                Some(idx)
            }
            _ => {
                self.codex_write_protected = true;
                None
            }
        }
    }

    fn read_ext_state(&mut self) -> Option<ExternalProviderLedgerState> {
        if self.ext_write_protected {
            return None;
        }
        let p = self.paths.external_ledger_path();
        if !p.exists() {
            return Some(ExternalProviderLedgerState::default());
        }
        match File::open(&p)
            .ok()
            .and_then(|f| serde_json::from_reader::<_, ExternalProviderLedgerState>(BufReader::with_capacity(64 * 1024, f)).ok())
        {
            Some(st) if st.schema_version == EXTERNAL_LEDGER_SCHEMA => Some(st),
            _ => {
                self.ext_write_protected = true;
                None
            }
        }
    }

    fn refresh_codex(&mut self, now: DateTime<Utc>) -> bool {
        if self.codex_write_protected {
            return false;
        }
        // Scan recent Codex sessions & archived_sessions using exact original-case filename SHA-256
        // (100% compatible with legacy .NET `CodexTokenUsageReader.SessionFileKey`).
        let homes = self.paths.discover_codex_homes();
        let cutoff = now - Duration::days(15);
        let mut discovered: HashMap<String, (String, PathBuf, std::time::SystemTime, u64)> =
            HashMap::new();
        let mut total_len = 0u64;
        let mut max_ticks = 0i64;
        for home in homes {
            for folder in ["sessions", "archived_sessions"] {
                collect_recent_jsonl(&home.join(folder), cutoff, 4, &mut |p, mt, len| {
                    if let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) {
                        let key = sha256_hex(name.as_bytes());
                        match discovered.get(&key) {
                            Some(prev) if prev.3 >= len => {}
                            _ => {
                                discovered.insert(key, (name, p, mt, len));
                            }
                        }
                    }
                });
            }
        }
        for (_, _, mt, len) in discovered.values() {
            total_len = total_len.saturating_add(*len);
            max_ticks = max_ticks.max(system_time_to_dotnet_ticks(*mt));
        }
        let sig = (total_len, max_ticks);
        if self.last_codex_sig == Some(sig) {
            return false;
        }

        let ledger_path = self.paths.codex_ledger_path();
        let Ok(_lock) = FileLock::acquire(&ledger_path, std::time::Duration::from_secs(3)) else {
            return false;
        };
        let mut index = match self.read_codex_index() {
            Some(i) => i,
            None => return false,
        };

        let mut by_key: HashMap<String, CodexFileIndex> = index
            .files
            .drain(..)
            .map(|f| (f.key.clone(), f))
            .collect();

        let mut changed = false;
        let baseline_cutoff = index.historical_baseline_at;
        for (key, (name, path, mtime, len)) in discovered {
            // Reconcile any accidental lowercase-hashed duplicate from earlier build.
            let lower_key = sha256_hex(name.to_ascii_lowercase().as_bytes());
            if lower_key != key {
                if let Some(dup) = by_key.get(&lower_key) {
                    let is_rust_dup = dup.spend_accounting_version.is_none();
                    if is_rust_dup {
                        let removed = by_key.remove(&lower_key).unwrap();
                        if !by_key.contains_key(&key) {
                            let mut rekeyed = removed;
                            rekeyed.key = key.clone();
                            by_key.insert(key.clone(), rekeyed);
                        }
                        changed = true;
                    }
                }
            }

            let ticks = system_time_to_dotnet_ticks(mtime);
            if let Some(prev) = by_key.get(&key) {
                if prev.accounting_version == CODEX_ACCOUNTING_VERSION
                    && prev.has_token_data
                    && prev.length == len as i64
                    && (baseline_cutoff.is_none() || prev.baseline_tokens.is_some())
                {
                    continue;
                }
            }
            if let Some(updated) = scan_codex_file_totals(
                &key,
                &path,
                len as i64,
                ticks,
                by_key.get(&key),
                baseline_cutoff,
            ) {
                by_key.insert(key, updated);
                changed = true;
            }
        }

        let mut files: Vec<CodexFileIndex> = by_key.into_values().collect();
        files.sort_by(|a, b| a.key.cmp(&b.key));
        index.files = files;

        let mut save_ok = true;
        if changed {
            if let Ok(bytes) = serde_json::to_vec(&index) {
                save_ok = atomic_write_unlocked(&ledger_path, &bytes).is_ok();
            } else {
                save_ok = false;
            }
        }
        if save_ok {
            self.last_codex_sig = Some(sig);
        }
        changed && save_ok
    }

    fn refresh_external(&mut self, now: DateTime<Utc>) -> bool {
        if self.ext_write_protected {
            return false;
        }
        let cutoff = now - Duration::days(90);
        let mut agy_files = Vec::new();
        let mut claude_files = Vec::new();
        let mut grok_files = Vec::new();
        let mut total_len = 0u64;
        let mut max_ticks = 0i64;

        if let Ok(entries) = fs::read_dir(self.paths.agy_dir.join("brain")) {
            for entry in entries.flatten() {
                let p = entry
                    .path()
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if let Ok(meta) = fs::metadata(&p) {
                    if meta.len() == 0 {
                        continue;
                    }
                    let Ok(mt) = meta.modified() else { continue };
                    let dt: DateTime<Utc> = mt.into();
                    if dt < cutoff {
                        continue;
                    }
                    let ticks = system_time_to_dotnet_ticks(mt);
                    total_len = total_len.saturating_add(meta.len());
                    max_ticks = max_ticks.max(ticks);
                    agy_files.push((p, meta.len() as i64, ticks));
                }
            }
        }
        collect_recent_jsonl(&self.paths.claude_dir.join("projects"), cutoff, 2, &mut |p, mt, len| {
            let ticks = system_time_to_dotnet_ticks(mt);
            total_len = total_len.saturating_add(len);
            max_ticks = max_ticks.max(ticks);
            claude_files.push((p, len as i64, ticks));
        });
        if let Ok(entries) = fs::read_dir(self.paths.grok_dir.join("sessions")) {
            for entry in entries.flatten() {
                let p = entry.path().join("usage.json");
                if let Ok(meta) = fs::metadata(&p) {
                    if meta.len() == 0 {
                        continue;
                    }
                    let Ok(mt) = meta.modified() else { continue };
                    let dt: DateTime<Utc> = mt.into();
                    if dt < cutoff {
                        continue;
                    }
                    let ticks = system_time_to_dotnet_ticks(mt);
                    total_len = total_len.saturating_add(meta.len());
                    max_ticks = max_ticks.max(ticks);
                    grok_files.push((p, meta.len() as i64, ticks, dt));
                }
            }
        }
        let sig = (total_len, max_ticks);
        if self.last_ext_sig == Some(sig) {
            return false;
        }

        let ledger_path = self.paths.external_ledger_path();
        let Ok(_lock) = FileLock::acquire(&ledger_path, std::time::Duration::from_secs(3)) else {
            return false;
        };
        let mut state = match self.read_ext_state() {
            Some(s) => s,
            None => return false,
        };
        let mut changed = false;

        for (p, len, ticks) in agy_files {
            let key = p.to_string_lossy().to_string();
            if state
                .files
                .get(&key)
                .is_some_and(|e| e.length == len && e.last_write_utc_ticks == ticks)
            {
                continue;
            }
            if let Some((by_day, by_cache)) = parse_agy_file_ledger(&p) {
                state.files.insert(
                    key,
                    ExternalFileEntry {
                        provider: PROVIDER_AGY.into(),
                        length: len,
                        last_write_utc_ticks: ticks,
                        by_day,
                        by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                    },
                );
                changed = true;
            }
        }
        for (p, len, ticks) in claude_files {
            let key = p.to_string_lossy().to_string();
            if state
                .files
                .get(&key)
                .is_some_and(|e| e.length == len && e.last_write_utc_ticks == ticks)
            {
                continue;
            }
            if let Some((by_day, by_cache)) = parse_claude_file_ledger(&p) {
                state.files.insert(
                    key,
                    ExternalFileEntry {
                        provider: PROVIDER_CLAUDE.into(),
                        length: len,
                        last_write_utc_ticks: ticks,
                        by_day,
                        by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                    },
                );
                changed = true;
            }
        }
        for (p, len, ticks, dt) in grok_files {
            let key = p.to_string_lossy().to_string();
            if state
                .files
                .get(&key)
                .is_some_and(|e| e.length == len && e.last_write_utc_ticks == ticks)
            {
                continue;
            }
            if let Some((by_day, by_cache)) = parse_grok_usage_ledger(&p, dt) {
                state.files.insert(
                    key,
                    ExternalFileEntry {
                        provider: PROVIDER_GROK.into(),
                        length: len,
                        last_write_utc_ticks: ticks,
                        by_day,
                        by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                    },
                );
                changed = true;
            }
        }

        let mut save_ok = true;
        if changed {
            state.updated_at = now;
            if let Ok(bytes) = serde_json::to_vec(&state) {
                save_ok = atomic_write_unlocked(&ledger_path, &bytes).is_ok();
            } else {
                save_ok = false;
            }
        }
        if save_ok {
            self.last_ext_sig = Some(sig);
        }
        changed && save_ok
    }
}

fn build_summary_from(
    codex_index: Option<&CodexSummaryIndex>,
    ext_state: Option<&ExternalProviderLedgerState>,
) -> UnifiedTokenSummary {
        let today = Local::now().date_naive();
        let yesterday = today - Duration::days(1);
        let today_str = today.format("%Y-%m-%d").to_string();
        let week_start = today - Duration::days(6);
        let month_start = today - Duration::days(29);
        let heat_start = today - Duration::days(83);
        let mut usd_today = 0.0f64;
        let mut usd_yesterday = 0.0f64;
        let mut usd_30d = 0.0f64;
        let mut any_priced_today = false;
        let mut any_priced_yesterday = false;
        let mut any_priced_30d = false;

        // Per-provider daily totals & cache counters
        let mut by_prov_day: HashMap<String, BTreeMap<NaiveDate, i64>> = HashMap::new();
        let mut by_prov_day_cache: HashMap<String, BTreeMap<NaiveDate, ExternalDayCache>> = HashMap::new();
        let mut by_prov_all: HashMap<String, i64> = HashMap::new();
        let mut by_prov_all_cache: HashMap<String, ExternalDayCache> = HashMap::new();

        // 1) Codex total (100% matching CodexTokenUsageReader.BuildSummary!)
        let mut codex_total = 0i64;
        if let Some(idx) = codex_index {
            let mut sum_files = 0i64;
            let mut sum_baseline_delta = 0i64;
            let mut codex_in = 0i64;
            let mut codex_cached = 0i64;
            for f in &idx.files {
                if !f.has_token_data {
                    continue;
                }
                if let Some(base) = f.baseline_tokens {
                    sum_baseline_delta =
                        sum_baseline_delta.saturating_add((f.total_tokens - base).max(0));
                }
                if f.accounting_version != CODEX_ACCOUNTING_VERSION {
                    if f.legacy_lifetime_only == Some(true) {
                        sum_files = sum_files.saturating_add(f.total_tokens);
                    }
                    continue;
                }
                sum_files = sum_files.saturating_add(f.total_tokens);
                if let (Some(inp), Some(cac)) = (f.input_tokens, f.cached_input_tokens) {
                    codex_in = codex_in.saturating_add(inp);
                    codex_cached = codex_cached.saturating_add(cac);
                }
                if let Some(daily) = &f.daily_model_usage {
                    for d in daily {
                        if let Ok(nd) = NaiveDate::parse_from_str(&d.local_date, "%Y-%m-%d") {
                            let tok = d
                                .input_tokens
                                .saturating_add(d.output_tokens)
                                .saturating_add(d.unattributed_tokens);
                            if tok > 0 {
                                *by_prov_day
                                    .entry(PROVIDER_CODEX.into())
                                    .or_default()
                                    .entry(nd)
                                    .or_default() += tok;
                            }
                            if d.input_tokens > 0 {
                                let c = by_prov_day_cache
                                    .entry(PROVIDER_CODEX.into())
                                    .or_default()
                                    .entry(nd)
                                    .or_default();
                                c.input = c.input.saturating_add(d.input_tokens);
                                c.cached_read = c.cached_read.saturating_add(d.cached_input_tokens);
                                c.cache_write = c.cache_write.saturating_add(d.cache_write_input_tokens);
                            }
                            if let Some(cost) = estimate_model_usd(d) {
                                if nd == today {
                                    usd_today += cost;
                                    any_priced_today = true;
                                } else if nd == yesterday {
                                    usd_yesterday += cost;
                                    any_priced_yesterday = true;
                                }
                                if nd >= month_start && nd <= today {
                                    usd_30d += cost;
                                    any_priced_30d = true;
                                }
                            }
                        }
                    }
                } else if f.latest_local_date.as_deref() == Some(today_str.as_str())
                    && f.latest_day_tokens > 0
                {
                    *by_prov_day
                        .entry(PROVIDER_CODEX.into())
                        .or_default()
                        .entry(today)
                        .or_default() += f.latest_day_tokens;
                }
            }
            codex_total = match idx.historical_baseline_tokens {
                Some(base) => base.saturating_add(sum_baseline_delta),
                None => sum_files,
            };
            if codex_total > 0 {
                by_prov_all.insert(PROVIDER_CODEX.into(), codex_total);
                by_prov_all_cache.insert(
                    PROVIDER_CODEX.into(),
                    ExternalDayCache {
                        input: codex_in,
                        cached_read: codex_cached,
                        cache_write: 0,
                    },
                );
            }
        }

        // 2) External providers (AGY, Grok, Claude)
        if let Some(ext) = ext_state {
            for entry in ext.files.values() {
                for (day_str, &tok) in &entry.by_day {
                    if tok <= 0 {
                        continue;
                    }
                    *by_prov_all.entry(entry.provider.clone()).or_default() += tok;
                    if let Ok(nd) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") {
                        *by_prov_day
                            .entry(entry.provider.clone())
                            .or_default()
                            .entry(nd)
                            .or_default() += tok;
                    }
                }
                if let Some(caches) = &entry.by_day_cache {
                    for (day_str, c) in caches {
                        let ac = by_prov_all_cache.entry(entry.provider.clone()).or_default();
                        ac.input = ac.input.saturating_add(c.input);
                        ac.cached_read = ac.cached_read.saturating_add(c.cached_read);
                        ac.cache_write = ac.cache_write.saturating_add(c.cache_write);
                        if let Ok(nd) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") {
                            let dc = by_prov_day_cache
                                .entry(entry.provider.clone())
                                .or_default()
                                .entry(nd)
                                .or_default();
                            dc.input = dc.input.saturating_add(c.input);
                            dc.cached_read = dc.cached_read.saturating_add(c.cached_read);
                            dc.cache_write = dc.cache_write.saturating_add(c.cache_write);
                        }
                    }
                }
            }
        }

        let all_time_total: i64 = by_prov_all.values().copied().fold(0i64, i64::saturating_add);
        let build_period = |start_opt: Option<NaiveDate>| -> Vec<ProviderTokenShare> {
            let mut rows = Vec::new();
            let mut sum = 0i64;
            let provs: Vec<String> = by_prov_all.keys().cloned().collect();
            let mut raw_rows = Vec::new();
            for pid in provs {
                let (tok, cache) = match start_opt {
                    None => (
                        by_prov_all.get(&pid).copied().unwrap_or(0),
                        by_prov_all_cache.get(&pid).copied().unwrap_or_default(),
                    ),
                    Some(since) => {
                        let t: i64 = by_prov_day
                            .get(&pid)
                            .map(|m| {
                                m.range(since..=today)
                                    .map(|(_, &v)| v)
                                    .fold(0i64, i64::saturating_add)
                            })
                            .unwrap_or(0);
                        let mut c = ExternalDayCache::default();
                        if let Some(cm) = by_prov_day_cache.get(&pid) {
                            for (_, v) in cm.range(since..=today) {
                                c.input = c.input.saturating_add(v.input);
                                c.cached_read = c.cached_read.saturating_add(v.cached_read);
                                c.cache_write = c.cache_write.saturating_add(v.cache_write);
                            }
                        }
                        (t, c)
                    }
                };
                if tok > 0 {
                    sum = sum.saturating_add(tok);
                    raw_rows.push((pid, tok, cache));
                }
            }
            for (pid, tok, cache) in raw_rows {
                let share = if sum > 0 {
                    (tok as f64 / sum as f64 * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let hit = if cache.input > 0 && cache.cached_read <= cache.input {
                    Some((cache.cached_read as f64 / cache.input as f64) * 100.0)
                } else {
                    None
                };
                rows.push(ProviderTokenShare {
                    display_name: provider_display_name(&pid).to_string(),
                    tokens: tok,
                    share_percent: share,
                    input_tokens: cache.input,
                    cache_read_tokens: cache.cached_read,
                    cache_write_tokens: cache.cache_write,
                    cache_hit_percent: hit,
                    provider_id: pid,
                });
            }
            rows.sort_by(|a, b| {
                b.tokens
                    .cmp(&a.tokens)
                    .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
            });
            rows
        };

        let mut periods = BTreeMap::new();
        let today_rows = build_period(Some(today));
        let today_total: i64 = today_rows.iter().map(|r| r.tokens).sum();
        periods.insert("today".into(), today_rows);
        periods.insert("week".into(), build_period(Some(week_start)));
        periods.insert("30d".into(), build_period(Some(month_start)));
        periods.insert("all".into(), build_period(None));

        // 84-day heatmap
        let mut heatmap = Vec::with_capacity(84);
        let mut heat_sum = 0i64;
        for i in 0..84 {
            let d = heat_start + Duration::days(i);
            let mut by_p = BTreeMap::new();
            let mut day_tot = 0i64;
            for (pid, map) in &by_prov_day {
                if let Some(&v) = map.get(&d) {
                    if v > 0 {
                        by_p.insert(pid.clone(), v);
                        day_tot = day_tot.saturating_add(v);
                    }
                }
            }
            heat_sum = heat_sum.saturating_add(day_tot);
            heatmap.push(HeatmapDay {
                date: d.format("%Y-%m-%d").to_string(),
                total: day_tot,
                by_provider: by_p,
            });
        }

        // Suppress unused Datelike warning while keeping date utilities handy.
        let _ = today.weekday();

        UnifiedTokenSummary {
            updated_at: Utc::now(),
            all_time_total,
            codex_total,
            today_total,
            day_average_84d: heat_sum / 84,
            week_average_12w: heat_sum / 12,
            today_usd_estimate: any_priced_today.then_some(usd_today),
            yesterday_usd_estimate: any_priced_yesterday.then_some(usd_yesterday),
            last_30d_usd_estimate: any_priced_30d.then_some(usd_30d),
            periods,
            heatmap_84d: heatmap,
        }
}

/// API-equivalent USD estimate from dated official per-MTok prices (input, cached_input, output).
fn estimate_model_usd(d: &CodexDailyModelUsage) -> Option<f64> {
    let m = d.model.as_deref()?.to_ascii_lowercase();
    let (in_p, cache_p, out_p): (f64, f64, f64) = if m.contains("astra") || m.contains("gpt-6") {
        if m.contains("luna") || m.contains("mini") {
            (0.40, 0.04, 1.60)
        } else if m.contains("sol") {
            (1.50, 0.15, 10.0)
        } else {
            (2.50, 0.25, 15.0)
        }
    } else if m.contains("gpt-5") || m.contains("codex") {
        if m.contains("mini") || m.contains("nano") {
            (0.25, 0.025, 2.00)
        } else {
            (1.25, 0.125, 10.0)
        }
    } else if m.contains("o3") || m.contains("o4") {
        (2.00, 0.50, 8.00)
    } else {
        return None;
    };
    let mult = match d.pricing_tier.to_ascii_lowercase().as_str() {
        "fast" | "priority" => 2.0,
        "flex" | "batch" => 0.5,
        _ => 1.0,
    };
    let uncached = d.input_tokens.saturating_sub(d.cached_input_tokens).max(0) as f64;
    let cached = d.cached_input_tokens.max(0) as f64;
    let out = d.output_tokens.max(0) as f64;
    Some(((uncached * in_p + cached * cache_p + out * out_p) / 1_000_000.0) * mult)
}

fn scan_codex_file_totals(
    key: &str,
    path: &Path,
    length: i64,
    ticks: i64,
    previous: Option<&CodexFileIndex>,
    historical_baseline_at: Option<DateTime<Utc>>,
) -> Option<CodexFileIndex> {
    // Fast incremental path: when a previously accounted file grew, add only the positive
    // counter delta since `previous.last_total_tokens` (preserving fork-deduped totals & metadata).
    if let Some(prev) = previous {
        if prev.accounting_version == CODEX_ACCOUNTING_VERSION
            && prev.has_token_data
            && length >= prev.length
            && (historical_baseline_at.is_none() || prev.baseline_tokens.is_some())
        {
            if let Some((latest_total, latest_in, latest_cached, latest_day)) =
                read_latest_codex_counters(path)
            {
                let d_all = if latest_total >= prev.last_total_tokens {
                    latest_total - prev.last_total_tokens
                } else {
                    latest_total
                };
                let d_in = prev
                    .last_input_tokens
                    .map(|pi| if latest_in >= pi { latest_in - pi } else { latest_in })
                    .unwrap_or(0);
                let d_cached = prev
                    .last_cached_input_tokens
                    .map(|pc| if latest_cached >= pc { latest_cached - pc } else { latest_cached })
                    .unwrap_or(0);
                let d_out = d_all.saturating_sub(d_in).max(0);
                let mut updated = prev.clone();
                updated.length = length;
                updated.last_write_time_utc_ticks = ticks;
                updated.total_tokens = updated.total_tokens.saturating_add(d_all);
                updated.last_total_tokens = latest_total;
                if let Some(i) = updated.input_tokens {
                    updated.input_tokens = Some(i.saturating_add(d_in));
                }
                if let Some(c) = updated.cached_input_tokens {
                    updated.cached_input_tokens = Some(c.saturating_add(d_cached));
                }
                updated.last_input_tokens = Some(latest_in);
                updated.last_cached_input_tokens = Some(latest_cached);
                if let Some(day) = latest_day {
                    if updated.latest_local_date.as_deref() == Some(day.as_str()) {
                        updated.latest_day_tokens = updated.latest_day_tokens.saturating_add(d_all);
                    } else {
                        updated.latest_local_date = Some(day.clone());
                        updated.latest_day_tokens = d_all;
                    }
                    if d_all > 0 {
                        let list = updated.daily_model_usage.get_or_insert_with(Vec::new);
                        if let Some(row) = list.iter_mut().rev().find(|r| r.local_date == day) {
                            row.input_tokens = row.input_tokens.saturating_add(d_in);
                            row.cached_input_tokens = row.cached_input_tokens.saturating_add(d_cached);
                            row.output_tokens = row.output_tokens.saturating_add(d_out);
                        } else {
                            list.push(CodexDailyModelUsage {
                                local_date: day,
                                model: None,
                                pricing_tier: "standard".into(),
                                is_long_context: false,
                                input_tokens: d_in,
                                cached_input_tokens: d_cached,
                                output_tokens: d_out,
                                unattributed_tokens: 0,
                                cache_write_input_tokens: 0,
                            });
                        }
                    }
                }
                return Some(updated);
            }
        }
    }

    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);

    let mut total_tokens = 0i64;
    let mut tokens_before_cutoff = 0i64;
    let mut last_total = 0i64;
    let mut input_tokens = 0i64;
    let mut cached_tokens = 0i64;
    let mut last_input = 0i64;
    let mut last_cached = 0i64;
    let mut current_model: Option<String> = None;
    let mut by_day: BTreeMap<String, (i64, i64, i64, i64)> = BTreeMap::new(); // (in, cached, out, unattr)
    let mut has_data = false;

    for line in reader.lines().flatten() {
        if !line.contains("\"token_count\"") && !line.contains("\"turn_context\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let payload = v.get("payload").unwrap_or(&v);
        if rtype == "turn_context" {
            if let Some(m) = payload.get("model").and_then(|x| x.as_str()) {
                current_model = Some(m.to_string());
            }
            continue;
        }
        if rtype != "event_msg" || payload.get("type").and_then(|x| x.as_str()) != Some("token_count") {
            continue;
        }
        let Some(info) = payload.get("info") else { continue };
        let Some(tot) = info.get("total_token_usage") else { continue };
        let Some(t_all) = json_i64(tot, "total_tokens") else { continue };
        let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
        let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
        let t_out = json_i64(tot, "output_tokens").unwrap_or(0);
        let last = info.get("last_token_usage");

        let delta_all = if has_data && t_all >= last_total {
            t_all - last_total
        } else {
            last.and_then(|l| json_i64(l, "total_tokens")).unwrap_or(t_all)
        };
        let delta_in = if has_data && t_in >= last_input {
            t_in - last_input
        } else {
            last.and_then(|l| json_i64(l, "input_tokens")).unwrap_or(t_in)
        };
        let delta_cached = if has_data && t_cached >= last_cached {
            t_cached - last_cached
        } else {
            last.and_then(|l| json_i64(l, "cached_input_tokens")).unwrap_or(t_cached)
        };
        let delta_out = delta_all.saturating_sub(delta_in).max(0);
        let _ = t_out;

        if delta_all > 0 {
            total_tokens = total_tokens.saturating_add(delta_all);
            input_tokens = input_tokens.saturating_add(delta_in);
            cached_tokens = cached_tokens.saturating_add(delta_cached);
            if let Some(ts) = parse_ts(v.get("timestamp")) {
                if let Some(cutoff) = historical_baseline_at {
                    if ts <= cutoff {
                        tokens_before_cutoff = tokens_before_cutoff.saturating_add(delta_all);
                    }
                }
                let day = ts.with_timezone(&Local).format("%Y-%m-%d").to_string();
                let entry = by_day.entry(day).or_default();
                entry.0 = entry.0.saturating_add(delta_in);
                entry.1 = entry.1.saturating_add(delta_cached);
                entry.2 = entry.2.saturating_add(delta_out);
            }
        }
        has_data = true;
        last_total = t_all;
        last_input = t_in;
        last_cached = t_cached;
    }

    let latest_local_date = by_day.keys().next_back().cloned();
    let latest_day = latest_local_date
        .as_ref()
        .and_then(|k| by_day.get(k))
        .copied()
        .unwrap_or_default();

    let daily_model_usage: Vec<CodexDailyModelUsage> = by_day
        .into_iter()
        .map(|(day, (i, c, o, u))| CodexDailyModelUsage {
            local_date: day,
            model: current_model.clone(),
            pricing_tier: "standard".into(),
            is_long_context: false,
            input_tokens: i,
            cached_input_tokens: c,
            output_tokens: o,
            unattributed_tokens: u,
            cache_write_input_tokens: 0,
        })
        .collect();

    // Preserve baselineTokens from previous index entry; for newly discovered files after a
    // historical baseline cutoff, record only pre-cutoff tokens as the file baseline.
    let baseline_tokens = previous
        .and_then(|p| p.baseline_tokens)
        .or_else(|| historical_baseline_at.map(|_| tokens_before_cutoff));

    Some(CodexFileIndex {
        key: key.to_string(),
        length,
        last_write_time_utc_ticks: ticks,
        has_token_data: has_data,
        total_tokens,
        last_total_tokens: last_total,
        latest_local_date,
        latest_day_tokens: latest_day.0.saturating_add(latest_day.2),
        input_tokens: has_data.then_some(input_tokens),
        cached_input_tokens: has_data.then_some(cached_tokens),
        last_input_tokens: has_data.then_some(last_input),
        last_cached_input_tokens: has_data.then_some(last_cached),
        latest_day_input_tokens: has_data.then_some(latest_day.0),
        latest_day_cached_input_tokens: has_data.then_some(latest_day.1),
        accounting_version: CODEX_ACCOUNTING_VERSION,
        legacy_lifetime_only: None,
        daily_model_usage: Some(daily_model_usage),
        baseline_tokens,
        spend_accounting_version: previous.and_then(|p| p.spend_accounting_version),
        spend_current_model: previous.and_then(|p| p.spend_current_model.clone()),
        spend_current_service_tier: previous.and_then(|p| p.spend_current_service_tier.clone()),
        spend_last_cache_write_input_tokens: previous.and_then(|p| p.spend_last_cache_write_input_tokens),
        spend_last_cached_input_tokens: previous.and_then(|p| p.spend_last_cached_input_tokens),
        spend_last_input_tokens: previous.and_then(|p| p.spend_last_input_tokens),
        spend_last_output_tokens: previous.and_then(|p| p.spend_last_output_tokens),
        spend_last_total_tokens: previous.and_then(|p| p.spend_last_total_tokens),
        spend_scanned_length: previous.and_then(|p| p.spend_scanned_length),
    })
}

fn read_latest_codex_counters(path: &Path) -> Option<(i64, i64, i64, Option<String>)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let tail = len.min(512 * 1024);
    let _ = f.seek(SeekFrom::Start(len - tail));
    let mut buf = Vec::with_capacity(tail as usize);
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        if !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = v.get("payload").unwrap_or(&v);
        if v.get("type").and_then(|x| x.as_str()) != Some("event_msg")
            || payload.get("type").and_then(|x| x.as_str()) != Some("token_count")
        {
            continue;
        }
        let Some(tot) = payload.get("info").and_then(|i| i.get("total_token_usage")) else {
            continue;
        };
        let Some(t_all) = json_i64(tot, "total_tokens") else {
            continue;
        };
        let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
        let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
        let day = parse_ts(v.get("timestamp"))
            .map(|ts| ts.with_timezone(&Local).format("%Y-%m-%d").to_string());
        return Some((t_all, t_in, t_cached, day));
    }
    None
}

fn parse_agy_file_ledger(
    path: &Path,
) -> Option<(BTreeMap<String, i64>, BTreeMap<String, ExternalDayCache>)> {
    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();

    for line in reader.lines().flatten() {
        if !line.contains("\"PLANNER_RESPONSE\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v.get("type").and_then(|x| x.as_str()) != Some("PLANNER_RESPONSE") {
            continue;
        }
        let raw_in = json_i64(&v, "input_tokens").unwrap_or(0);
        let cr = json_i64(&v, "cache_read_tokens").unwrap_or(0);
        let cc = json_i64(&v, "cache_creation_tokens").unwrap_or(0);
        let out = json_i64(&v, "output_tokens").unwrap_or(0);
        let tot_in = raw_in.saturating_add(cr).saturating_add(cc);
        let tot = tot_in.saturating_add(out);
        if tot <= 0 {
            continue;
        }
        let day = parse_ts(v.get("created_at"))
            .unwrap_or_else(Utc::now)
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string();
        *by_day.entry(day.clone()).or_default() += tot;
        if tot_in > 0 {
            let c = by_cache.entry(day).or_default();
            c.input = c.input.saturating_add(tot_in);
            c.cached_read = c.cached_read.saturating_add(cr);
            c.cache_write = c.cache_write.saturating_add(cc);
        }
    }
    Some((by_day, by_cache))
}

fn parse_claude_file_ledger(
    path: &Path,
) -> Option<(BTreeMap<String, i64>, BTreeMap<String, ExternalDayCache>)> {
    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let mut by_key: HashMap<String, (String, i64, i64, i64, i64)> = HashMap::new();
    let mut unkeyed_idx = 0usize;

    for line in reader.lines().flatten() {
        if !line.contains("\"assistant\"") || !line.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v.get("type").and_then(|x| x.as_str()) != Some("assistant") {
            continue;
        }
        let Some(msg) = v.get("message") else { continue };
        let Some(u) = msg.get("usage") else { continue };
        let raw_in = json_i64(u, "input_tokens").unwrap_or(0);
        let cc = json_i64(u, "cache_creation_input_tokens").unwrap_or(0);
        let cr = json_i64(u, "cache_read_input_tokens").unwrap_or(0);
        let out = json_i64(u, "output_tokens").unwrap_or(0);
        let tot = raw_in + cc + cr + out;
        if tot <= 0 {
            continue;
        }
        let day = parse_ts(v.get("timestamp"))
            .unwrap_or_else(Utc::now)
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string();
        let key = msg
            .get("id")
            .or_else(|| v.get("requestId"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                unkeyed_idx += 1;
                format!("u-{unkeyed_idx}")
            });
        let entry = by_key.entry(key).or_insert((day.clone(), 0, 0, 0, 0));
        if tot >= entry.1 + entry.2 + entry.3 + entry.4 {
            *entry = (day, raw_in, cc, cr, out);
        }
    }

    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();
    for (day, raw_in, cc, cr, out) in by_key.into_values() {
        let tot_in = raw_in.saturating_add(cc).saturating_add(cr);
        let tot = tot_in.saturating_add(out);
        *by_day.entry(day.clone()).or_default() += tot;
        if tot_in > 0 {
            let c = by_cache.entry(day).or_default();
            c.input = c.input.saturating_add(tot_in);
            c.cached_read = c.cached_read.saturating_add(cr);
            c.cache_write = c.cache_write.saturating_add(cc);
        }
    }
    Some((by_day, by_cache))
}

fn parse_grok_usage_ledger(
    path: &Path,
    fallback_dt: DateTime<Utc>,
) -> Option<(BTreeMap<String, i64>, BTreeMap<String, ExternalDayCache>)> {
    let raw = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();

    let mut add_node = |node: &Value| {
        let inp = json_i64(node, "inputTokens").unwrap_or(0);
        let cr = json_i64(node, "cachedReadTokens").unwrap_or(0);
        let cc = json_i64(node, "cacheCreationTokens").unwrap_or(0);
        let out = json_i64(node, "outputTokens").unwrap_or(0);
        let tot = inp.saturating_add(out);
        if tot <= 0 {
            return;
        }
        let day = parse_ts(node.get("endedAt"))
            .or_else(|| parse_ts(node.get("startedAt")))
            .unwrap_or(fallback_dt)
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string();
        *by_day.entry(day.clone()).or_default() += tot;
        if inp > 0 {
            let c = by_cache.entry(day).or_default();
            c.input = c.input.saturating_add(inp);
            c.cached_read = c.cached_read.saturating_add(cr);
            c.cache_write = c.cache_write.saturating_add(cc);
        }
    };

    if let Some(turns) = v.get("turns").and_then(|t| t.as_array()) {
        for t in turns {
            add_node(t);
        }
    } else if let Some(sess) = v.get("session") {
        add_node(sess);
    }
    Some((by_day, by_cache))
}
