use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{
    AppPaths, FileLock, atomic_write_with, sha256_hex, system_time_to_dotnet_ticks,
};
use crate::scanner::collect_recent_jsonl;
#[cfg(test)]
use crate::settings::PROVIDER_CODEX;
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_GROK};

mod parsers;
mod pricing;
mod rollup;

pub use pricing::estimate_usage_usd;

pub(crate) use parsers::{
    normalize_service_tier, read_codex_fork_meta, read_parent_baseline_at,
    session_id_from_filename,
};
use parsers::{
    UsageJournal, parse_grok_updates_ledger, parse_grok_usage_ledger, scan_codex_file_totals,
};
#[cfg(test)]
use rollup::build_summary_from;
use rollup::{CodexRollup, ExtRollup, build_summary_from_rollups};

pub const CODEX_INDEX_SCHEMA: i32 = 9;
pub const CODEX_ACCOUNTING_VERSION: i32 = 2;
pub const EXTERNAL_LEDGER_SCHEMA: i32 = 2;

const MAX_LEDGER_LINE_BYTES: usize = 4 * 1024 * 1024;
const IDLE_LEDGER_LINE_CAP: usize = 8 * 1024;
const LEDGER_ACTIVE_FLUSH_INTERVAL_SECS: i64 = 300;
const LEDGER_IDLE_FLUSH_DELAY_SECS: i64 = 60;
const MAX_HOT_LEDGER_FILES: usize = 128;
const HOT_LEDGER_SEED_LIMIT: usize = 96;
const MAX_CACHED_JOURNALS: usize = 64;

// Most files have one model row. Boxed slices discard the spare capacity
// from incremental JSON decoding before thousands of these lists accumulate.
fn compact_rows<'de, D, T>(d: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Box<[T]>>::deserialize(d)?.map(Vec::from))
}

fn write_ledger(path: &Path, data: &impl Serialize) -> std::io::Result<()> {
    atomic_write_with(path, |file| {
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        serde_json::to_writer(&mut writer, data).map_err(std::io::Error::other)?;
        writer.flush()
    })
}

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
    #[serde(default, deserialize_with = "compact_rows")]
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
#[serde(rename_all = "camelCase", bound(deserialize = "T: Deserialize<'de>"))]
pub struct CodexIndex<T> {
    pub schema_version: i32,
    #[serde(default, deserialize_with = "de_null_default")]
    pub files: Vec<CodexFileIndex>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub conversation_history: Vec<T>,
    #[serde(default)]
    pub historical_baseline_tokens: Option<i64>,
    #[serde(default)]
    pub historical_baseline_at: Option<DateTime<Utc>>,
}

// Preserve the public, editable representation. A ledger refresh never edits
// legacy conversation history, so its private copy needs no JSON object tree.
pub type CodexTokenUsageIndex = CodexIndex<Value>;
type DiskIndex = CodexIndex<Box<serde_json::value::RawValue>>;

impl<T> Default for CodexIndex<T> {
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

/// A cold start needs only the fields that affect summaries.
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexSummaryIndex {
    schema_version: i32,
    #[serde(default, deserialize_with = "de_null_default")]
    files: CodexRollup,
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
pub struct ExternalDailyModelUsage {
    pub local_date: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub is_long_context: bool,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub cached_input_tokens: i64,
    #[serde(default)]
    pub cache_write_input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_usd: Option<f64>,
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
    #[serde(default, deserialize_with = "compact_rows", skip_serializing_if = "Option::is_none")]
    pub by_day_model: Option<Vec<ExternalDailyModelUsage>>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_estimate: Option<f64>,
    #[serde(default)]
    pub cost_partial: bool,
    #[serde(default)]
    pub unpriced_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PeriodGrandTotal {
    pub tokens: i64,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_hit_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_estimate: Option<f64>,
    #[serde(default)]
    pub cost_partial: bool,
    #[serde(default)]
    pub priced_tokens: i64,
    #[serde(default)]
    pub unpriced_tokens: i64,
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
    #[serde(default)]
    pub today_cost_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yesterday_usd_estimate: Option<f64>,
    #[serde(default)]
    pub yesterday_cost_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_7d_usd_estimate: Option<f64>,
    #[serde(default)]
    pub last_7d_cost_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_30d_usd_estimate: Option<f64>,
    #[serde(default)]
    pub last_30d_cost_partial: bool,
    /// Per-provider breakdowns keyed by "today", "yesterday", "week", "30d", "all".
    pub periods: BTreeMap<String, Vec<ProviderTokenShare>>,
    /// Combined all-Agent grand totals (Tokens + USD + Cache) keyed by "today", "yesterday", "week", "30d", "all".
    #[serde(default)]
    pub period_totals: BTreeMap<String, PeriodGrandTotal>,
    /// 84-day (12-week) calendar series ending today.
    pub heatmap_84d: Vec<HeatmapDay>,
}

impl UnifiedTokenSummary {
    /// Average API-equivalent USD per priced token for a given provider (preferring 7d -> 30d -> today -> all).
    pub fn provider_usd_per_token(&self, provider_id: &str) -> Option<f64> {
        let id = if provider_id == "antigravity" { "agy" } else { provider_id };
        for period in ["week", "30d", "today", "all"] {
            let Some(rows) = self.periods.get(period) else {
                continue;
            };
            let Some(row) = rows
                .iter()
                .find(|r| r.provider_id == id || r.provider_id == provider_id)
            else {
                continue;
            };
            let priced = row.tokens.saturating_sub(row.unpriced_tokens);
            if priced > 0
                && let Some(usd) = row.usd_estimate.filter(|v| v.is_finite() && *v > 0.0)
            {
                return Some(usd / priced as f64);
            }
        }
        None
    }
}

fn file_disk_stamp(path: &Path) -> Option<(u64, i64)> {
    let meta = fs::metadata(path).ok()?;
    let mt = meta.modified().ok()?;
    Some((meta.len(), system_time_to_dotnet_ticks(mt)))
}

#[derive(Debug, Clone, Copy)]
struct CodexColdMeta {
    length: i64,
    ticks: i64,
    schema_current: bool,
    has_token_data: bool,
}

fn codex_entry_is_current(
    schema_current: bool,
    has_token_data: bool,
    recorded_len: i64,
    recorded_ticks: i64,
    file_len: i64,
    file_ticks: i64,
) -> bool {
    if !schema_current {
        return false;
    }
    // Unchanged bytes on disk with current accounting version need no rescan even when
    // `has_token_data == false` (empty/no-token or pre-token fork sessions); once the file
    // grows or its mtime changes, `has_token_data == false` triggers a full rescan from byte 0.
    // A shorter restored copy never overwrites an established `has_token_data == true` entry.
    (recorded_len == file_len && recorded_ticks == file_ticks)
        || (has_token_data && recorded_len > file_len)
}

struct CodexLedgerOverlay {
    schema_version: i32,
    historical_baseline_tokens: Option<i64>,
    historical_baseline_at: Option<DateTime<Utc>>,
    summary_day: NaiveDate,
    disk_stamp: Option<(u64, i64)>,
    cold_rollup: CodexRollup,
    cold_meta: HashMap<String, CodexColdMeta>,
    hot_files: HashMap<String, CodexFileIndex>,
    dirty_keys: HashSet<String>,
    last_flush_at: Option<DateTime<Utc>>,
    last_dirty_at: Option<DateTime<Utc>>,
}

impl CodexLedgerOverlay {
    fn from_disk(
        index: DiskIndex,
        today: NaiveDate,
        disk_stamp: Option<(u64, i64)>,
        hot_candidate_keys: &HashSet<String>,
        flushed_at: Option<DateTime<Utc>>,
    ) -> Self {
        let baseline_cutoff = index.historical_baseline_at;
        let mut cold_rollup = CodexRollup::default();
        let mut cold_meta = HashMap::new();
        let mut hot_files = HashMap::new();
        drop(index.conversation_history);
        for row in index.files {
            if hot_candidate_keys.contains(&row.key) && hot_files.len() < MAX_HOT_LEDGER_FILES {
                hot_files.insert(row.key.clone(), row);
            } else {
                let schema_current = row.accounting_version == CODEX_ACCOUNTING_VERSION
                    && (baseline_cutoff.is_none() || row.baseline_tokens.is_some());
                cold_meta.insert(
                    row.key.clone(),
                    CodexColdMeta {
                        length: row.length,
                        ticks: row.last_write_time_utc_ticks,
                        schema_current,
                        has_token_data: row.has_token_data,
                    },
                );
                cold_rollup.record_index(&row, today);
            }
        }
        Self {
            schema_version: index.schema_version,
            historical_baseline_tokens: index.historical_baseline_tokens,
            historical_baseline_at: index.historical_baseline_at,
            summary_day: today,
            disk_stamp,
            cold_rollup,
            cold_meta,
            hot_files,
            dirty_keys: HashSet::new(),
            last_flush_at: flushed_at,
            last_dirty_at: None,
        }
    }

    fn to_summary(&self, today: NaiveDate) -> CodexSummaryIndex {
        let mut rollup = self.cold_rollup.clone();
        for row in self.hot_files.values() {
            rollup.record_index(row, today);
        }
        CodexSummaryIndex {
            schema_version: self.schema_version,
            historical_baseline_tokens: self.historical_baseline_tokens,
            files: rollup,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ExtColdMeta {
    length: i64,
    ticks: i64,
    has_by_day: bool,
    has_by_day_model: bool,
}

struct ExtLedgerOverlay {
    disk_stamp: Option<(u64, i64)>,
    cold_rollup: ExtRollup,
    cold_meta: HashMap<String, ExtColdMeta>,
    hot_files: BTreeMap<String, ExternalFileEntry>,
    dirty_keys: HashSet<String>,
    pending_removals: HashSet<String>,
    last_flush_at: Option<DateTime<Utc>>,
    last_dirty_at: Option<DateTime<Utc>>,
}

impl ExtLedgerOverlay {
    fn from_state(
        state: ExternalProviderLedgerState,
        disk_stamp: Option<(u64, i64)>,
        hot_candidate_keys: &HashSet<String>,
        flushed_at: Option<DateTime<Utc>>,
    ) -> Self {
        let mut cold_rollup = ExtRollup::default();
        let mut cold_meta = HashMap::new();
        let mut hot_files = BTreeMap::new();
        for (key, entry) in state.files {
            if hot_candidate_keys.contains(&key) && hot_files.len() < MAX_HOT_LEDGER_FILES {
                hot_files.insert(key, entry);
            } else {
                cold_meta.insert(
                    key,
                    ExtColdMeta {
                        length: entry.length,
                        ticks: entry.last_write_utc_ticks,
                        has_by_day: !entry.by_day.is_empty(),
                        has_by_day_model: entry.by_day_model.is_some(),
                    },
                );
                cold_rollup.record_entry(&entry);
            }
        }
        Self {
            disk_stamp,
            cold_rollup,
            cold_meta,
            hot_files,
            dirty_keys: HashSet::new(),
            pending_removals: HashSet::new(),
            last_flush_at: flushed_at,
            last_dirty_at: None,
        }
    }

    fn to_rollup(&self) -> ExtRollup {
        let mut out = self.cold_rollup.clone();
        for entry in self.hot_files.values() {
            out.record_entry(entry);
        }
        out
    }
}

type DiskFileStamp = (u64, i64);
type CachedCodexSummary = (CodexSummaryIndex, Option<DiskFileStamp>, NaiveDate);

pub struct UnifiedTokenLedger {
    paths: AppPaths,
    codex_write_protected: bool,
    ext_write_protected: bool,
    cached_summary: UnifiedTokenSummary,
    last_summary_day: Option<NaiveDate>,
    last_codex_sig: Option<DiskFileStamp>,
    last_ext_sig: Option<DiskFileStamp>,
    cached_codex_summary: Option<CachedCodexSummary>,
    cached_ext_rollup: Option<(ExtRollup, Option<DiskFileStamp>)>,
    codex_overlay: Option<CodexLedgerOverlay>,
    ext_overlay: Option<ExtLedgerOverlay>,
    journals: HashMap<PathBuf, UsageJournal>,
}

enum LedgerRead<T> {
    Ok(T),
    TransientIo,
    WriteProtected,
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
            cached_codex_summary: None,
            cached_ext_rollup: None,
            codex_overlay: None,
            ext_overlay: None,
            journals: HashMap::new(),
        };
        ledger.reload_summary();
        ledger
    }

    pub fn summary(&self) -> &UnifiedTokenSummary {
        &self.cached_summary
    }

    /// Flush any deferred dirty in-memory ledger updates to disk under cross-process locks.
    pub fn flush(&mut self) {
        let now = Utc::now();
        let today = Local::now().date_naive();
        let _ = self.flush_codex_dirty(now, today);
        self.flush_ext_dirty(now);
    }

    /// Read existing ledgers without modifying them. Fold Codex file entries
    /// into daily sums while decoding, skipping legacy conversation history.
    pub fn load_snapshot(&mut self) -> UnifiedTokenSummary {
        self.reload_summary();
        self.cached_summary.clone()
    }

    fn reload_summary(&mut self) {
        let today = Local::now().date_naive();
        let codex_res = self.read_codex_summary_locked();
        let ext_res = self.read_ext_state_locked();
        if matches!(codex_res, LedgerRead::TransientIo) || matches!(ext_res, LedgerRead::TransientIo) {
            return;
        }
        let codex = match codex_res {
            LedgerRead::Ok(v) => {
                let stamp = file_disk_stamp(&self.paths.codex_ledger_path());
                self.cached_codex_summary = Some((v.clone(), stamp, today));
                Some(v)
            }
            _ => None,
        };
        let ext = match ext_res {
            LedgerRead::Ok(v) => {
                let rollup = ExtRollup::from_state(&v);
                let stamp = file_disk_stamp(&self.paths.external_ledger_path());
                self.cached_ext_rollup = Some((rollup.clone(), stamp));
                Some(rollup)
            }
            _ => None,
        };
        self.cached_summary = build_summary_from_rollups(codex, ext.as_ref());
        self.last_summary_day = Some(today);
    }

    fn current_codex_summary(&mut self, today: NaiveDate) -> LedgerRead<CodexSummaryIndex> {
        let disk_stamp = file_disk_stamp(&self.paths.codex_ledger_path());
        if let Some(ov) = &self.codex_overlay {
            // Never fall back to stale disk and drop unflushed dirty tokens (even across
            // midnight if a flush transiently failed — keep serving hot totals until flushed).
            if !ov.dirty_keys.is_empty() || (ov.summary_day == today && ov.disk_stamp == disk_stamp) {
                return LedgerRead::Ok(ov.to_summary(today));
            }
        }
        if let Some((cached, stamp, day)) = &self.cached_codex_summary
            && *day == today
            && *stamp == disk_stamp
        {
            return LedgerRead::Ok(cached.clone());
        }
        let res = self.read_codex_summary_locked();
        if let LedgerRead::Ok(ref v) = res {
            self.cached_codex_summary = Some((v.clone(), disk_stamp, today));
        }
        res
    }

    fn current_ext_rollup(&mut self) -> LedgerRead<ExtRollup> {
        let disk_stamp = file_disk_stamp(&self.paths.external_ledger_path());
        if let Some(ov) = &self.ext_overlay
            && (ov.disk_stamp == disk_stamp || !ov.dirty_keys.is_empty() || !ov.pending_removals.is_empty())
        {
            return LedgerRead::Ok(ov.to_rollup());
        }
        if let Some((cached, stamp)) = &self.cached_ext_rollup
            && *stamp == disk_stamp
        {
            return LedgerRead::Ok(cached.clone());
        }
        match self.read_ext_state_locked() {
            LedgerRead::Ok(st) => {
                let rollup = ExtRollup::from_state(&st);
                self.cached_ext_rollup = Some((rollup.clone(), disk_stamp));
                LedgerRead::Ok(rollup)
            }
            LedgerRead::TransientIo => LedgerRead::TransientIo,
            LedgerRead::WriteProtected => LedgerRead::WriteProtected,
        }
    }

    /// Incrementally refresh both Codex and External (AGY/Claude/Grok) ledgers under cross-process locks,
    /// skipping full index deserialization when no recent session file has changed (unless local date rolled over),
    /// and coalescing frequent active-session disk flushes while keeping in-memory summaries immediately fresh.
    pub fn refresh(&mut self, now: DateTime<Utc>) -> UnifiedTokenSummary {
        self.refresh_enabled(now, [true; 4])
    }
    pub fn refresh_enabled(&mut self, now: DateTime<Utc>, enabled: [bool; 4]) -> UnifiedTokenSummary {
        let today = Local::now().date_naive();
        let codex_updated = if enabled[0] { self.refresh_codex(now, today) } else { None };
        let ext_updated = if enabled[1..].contains(&true) { self.refresh_external(now, enabled) } else { None };
        let day_changed = self.last_summary_day != Some(today);
        if codex_updated.is_some() || ext_updated.is_some() || day_changed || self.cached_summary.all_time_total == 0 {
            let codex_res = match codex_updated {
                Some(idx) => LedgerRead::Ok(idx),
                None => self.current_codex_summary(today),
            };
            let ext_res = match ext_updated {
                Some(rollup) => LedgerRead::Ok(rollup),
                None => self.current_ext_rollup(),
            };
            // On transient OS sharing/lock failure, preserve the last known good summary
            // instead of flashing zeroed totals on the dock; retry on the next tick.
            if matches!(codex_res, LedgerRead::TransientIo) || matches!(ext_res, LedgerRead::TransientIo) {
                return self.cached_summary.clone();
            }
            let codex = match codex_res {
                LedgerRead::Ok(v) => Some(v),
                _ => None,
            };
            let ext = match ext_res {
                LedgerRead::Ok(v) => Some(v),
                _ => None,
            };
            self.cached_summary = build_summary_from_rollups(codex, ext.as_ref());
            self.last_summary_day = Some(today);
        }
        self.cached_summary.clone()
    }

    fn open_with_sharing_retry(path: &Path) -> Result<File, std::io::Error> {
        let mut last_err = None;
        for attempt in 0..5 {
            match File::open(path) {
                Ok(f) => return Ok(f),
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && attempt < 4 => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(20 * (attempt + 1)));
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| std::io::Error::other("open failed")))
    }

    fn read_codex_summary_locked(&mut self) -> LedgerRead<CodexSummaryIndex> {
        if self.codex_write_protected {
            return LedgerRead::WriteProtected;
        }
        let p = self.paths.codex_ledger_path();
        let Ok(_lock) = FileLock::acquire(&p, std::time::Duration::from_secs(2)) else {
            return LedgerRead::TransientIo;
        };
        if !p.exists() {
            return LedgerRead::Ok(CodexSummaryIndex {
                schema_version: CODEX_INDEX_SCHEMA,
                ..Default::default()
            });
        }
        let file = match Self::open_with_sharing_retry(&p) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return LedgerRead::Ok(CodexSummaryIndex {
                    schema_version: CODEX_INDEX_SCHEMA,
                    ..Default::default()
                });
            }
            Err(_) => return LedgerRead::TransientIo,
        };
        match serde_json::from_reader::<_, CodexSummaryIndex>(BufReader::with_capacity(64 * 1024, file)) {
            Ok(idx) if idx.schema_version >= 1 && idx.schema_version <= CODEX_INDEX_SCHEMA => {
                LedgerRead::Ok(idx)
            }
            Err(e) if e.is_io() => LedgerRead::TransientIo,
            _ => {
                self.codex_write_protected = true;
                LedgerRead::WriteProtected
            }
        }
    }

    fn read_codex_index(&mut self) -> Option<DiskIndex> {
        if self.codex_write_protected {
            return None;
        }
        let p = self.paths.codex_ledger_path();
        if !p.exists() {
            return Some(DiskIndex::default());
        }
        let file = match Self::open_with_sharing_retry(&p) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(DiskIndex::default()),
            Err(_) => return None,
        };
        match serde_json::from_reader::<_, DiskIndex>(BufReader::with_capacity(64 * 1024, file)) {
            Ok(idx) if idx.schema_version >= 1 && idx.schema_version <= CODEX_INDEX_SCHEMA => {
                Some(idx)
            }
            Err(e) if e.is_io() => None,
            _ => {
                self.codex_write_protected = true;
                None
            }
        }
    }

    fn read_ext_state_locked(&mut self) -> LedgerRead<ExternalProviderLedgerState> {
        if self.ext_write_protected {
            return LedgerRead::WriteProtected;
        }
        let p = self.paths.external_ledger_path();
        let Ok(_lock) = FileLock::acquire(&p, std::time::Duration::from_secs(2)) else {
            return LedgerRead::TransientIo;
        };
        if !p.exists() {
            return LedgerRead::Ok(ExternalProviderLedgerState::default());
        }
        let file = match Self::open_with_sharing_retry(&p) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return LedgerRead::Ok(ExternalProviderLedgerState::default());
            }
            Err(_) => return LedgerRead::TransientIo,
        };
        match serde_json::from_reader::<_, ExternalProviderLedgerState>(BufReader::with_capacity(64 * 1024, file)) {
            Ok(st) if st.schema_version == EXTERNAL_LEDGER_SCHEMA => LedgerRead::Ok(st),
            Err(e) if e.is_io() => LedgerRead::TransientIo,
            _ => {
                self.ext_write_protected = true;
                LedgerRead::WriteProtected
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
        let file = match Self::open_with_sharing_retry(&p) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Some(ExternalProviderLedgerState::default());
            }
            Err(_) => return None,
        };
        match serde_json::from_reader::<_, ExternalProviderLedgerState>(BufReader::with_capacity(64 * 1024, file)) {
            Ok(st) if st.schema_version == EXTERNAL_LEDGER_SCHEMA => Some(st),
            Err(e) if e.is_io() => None,
            _ => {
                self.ext_write_protected = true;
                None
            }
        }
    }

    fn refresh_codex(&mut self, now: DateTime<Utc>, today: NaiveDate) -> Option<CodexSummaryIndex> {
        if self.codex_write_protected {
            return None;
        }
        // Scan Codex sessions & archived_sessions (90d active window; unchanged files skip in O(1))
        // using exact original-case filename SHA-256 (100% compatible with legacy .NET `SessionFileKey`).
        let homes = self.paths.discover_codex_homes();
        let cutoff = now - Duration::days(90);
        let mut discovered: HashMap<String, (String, PathBuf, std::time::SystemTime, u64)> =
            HashMap::new();
        let mut total_len = 0u64;
        let mut stamp = 0i64;
        for home in homes {
            for folder in ["sessions", "archived_sessions"] {
                collect_recent_jsonl(&home.join(folder), cutoff, None, 4, &mut |p, mt, len| {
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
        for (_, path, mt, len) in discovered.values() {
            total_len = total_len.saturating_add(*len);
            stamp ^= file_stamp(path, *len, system_time_to_dotnet_ticks(*mt));
        }
        let sig = (total_len, stamp);
        let ledger_path = self.paths.codex_ledger_path();
        let disk_stamp = file_disk_stamp(&ledger_path);

        if self.last_codex_sig == Some(sig) {
            let (flush_due, day_rolled) = self.codex_overlay.as_ref().map_or((false, false), |ov| {
                if ov.dirty_keys.is_empty() {
                    return (false, false);
                }
                let rolled = ov.summary_day != today;
                let due = rolled
                    || ov.last_flush_at.is_none_or(|t| {
                        now < t || (now - t).num_seconds() >= LEDGER_ACTIVE_FLUSH_INTERVAL_SECS
                    })
                    || ov.last_dirty_at.is_some_and(|t| {
                        now < t || (now - t).num_seconds() >= LEDGER_IDLE_FLUSH_DELAY_SECS
                    });
                (due, rolled)
            });
            if flush_due {
                let flushed = self.flush_codex_dirty(now, today);
                if day_rolled {
                    return flushed;
                }
            }
            return None;
        }

        // Map session UUID -> largest file path for fork-deduplication parent lookups.
        let mut session_paths: HashMap<String, (&Path, u64)> = HashMap::new();
        for (name, path, _, len) in discovered.values() {
            if let Some(sid) = session_id_from_filename(name) {
                let sid_l = sid.to_ascii_lowercase();
                if session_paths.get(&sid_l).is_none_or(|(_, pl)| *len > *pl) {
                    session_paths.insert(sid_l, (path, *len));
                }
            }
        }

        // Fast in-memory incremental path: after the first persisted flush, coalesce active-session
        // updates in RAM for up to LEDGER_ACTIVE_FLUSH_INTERVAL_SECS (5m) while keeping summaries
        // 100% live and avoiding 12+ MiB disk re-reads and rewrites every 30s.
        let can_fast_update = self.codex_overlay.as_ref().is_some_and(|ov| {
            ov.last_flush_at.is_some_and(|t| {
                now >= t && (now - t).num_seconds() < LEDGER_ACTIVE_FLUSH_INTERVAL_SECS
            }) && ov.summary_day == today
                && ov.disk_stamp == disk_stamp
                && ov.hot_files.len() < MAX_HOT_LEDGER_FILES
                && discovered.iter().all(|(key, (name, _, mtime, len))| {
                    if name.bytes().any(|b| b.is_ascii_uppercase()) {
                        let lower_key = sha256_hex(name.to_ascii_lowercase().as_bytes());
                        if ov.cold_meta.contains_key(&lower_key) || ov.hot_files.contains_key(&lower_key) {
                            return false;
                        }
                    }
                    if let Some(meta) = ov.cold_meta.get(key) {
                        let ticks = system_time_to_dotnet_ticks(*mtime);
                        codex_entry_is_current(
                            meta.schema_current,
                            meta.has_token_data,
                            meta.length,
                            meta.ticks,
                            *len as i64,
                            ticks,
                        )
                    } else {
                        true
                    }
                })
        });

        if can_fast_update && let Some(ov) = self.codex_overlay.as_mut() {
            let baseline_cutoff = ov.historical_baseline_at;
            let has_historical_baseline = ov.historical_baseline_tokens.is_some();
            let mut changed = false;
            for (key, (_, path, mtime, len)) in &discovered {
                if ov.cold_meta.contains_key(key) {
                    continue;
                }
                let ticks = system_time_to_dotnet_ticks(*mtime);
                let previous = ov.hot_files.get(key);
                if let Some(prev) = previous {
                    let schema_current = prev.accounting_version == CODEX_ACCOUNTING_VERSION
                        && (baseline_cutoff.is_none() || prev.baseline_tokens.is_some());
                    if codex_entry_is_current(
                        schema_current,
                        prev.has_token_data,
                        prev.length,
                        prev.last_write_time_utc_ticks,
                        *len as i64,
                        ticks,
                    ) {
                        continue;
                    }
                }
                if let Some(updated) = scan_codex_file_totals(
                    key,
                    path,
                    *len as i64,
                    ticks,
                    previous,
                    baseline_cutoff,
                    has_historical_baseline,
                    &session_paths,
                ) {
                    ov.hot_files.insert(key.clone(), updated);
                    ov.dirty_keys.insert(key.clone());
                    changed = true;
                }
            }
            self.last_codex_sig = Some(sig);
            if changed {
                ov.last_dirty_at = Some(now);
                return Some(ov.to_summary(today));
            }
            return None;
        }

        // Full locked merge + disk flush (first change, periodic 5m flush, midnight rollover,
        // cold session wake-up, or external disk update).
        let Ok(_lock) = FileLock::acquire(&ledger_path, std::time::Duration::from_secs(3)) else {
            return None;
        };
        let mut index = self.read_codex_index()?;

        // Keep each file record in its original vector. Index only the slot
        // number instead of copying large records through another hash table.
        let files = &mut index.files;
        let mut by_key = HashMap::with_capacity(files.len());
        for pos in (0..files.len()).rev() {
            let key = files[pos].key.clone();
            if by_key.contains_key(&key) {
                // Legacy duplicate keys use their last entry, as before.
                files.swap_remove(pos);
                if let Some(moved) = files.get(pos) {
                    by_key.insert(moved.key.clone(), pos);
                }
            } else {
                by_key.insert(key, pos);
            }
        }

        let mut changed = false;
        let mut active_keys: Vec<String> = Vec::new();
        let baseline_cutoff = index.historical_baseline_at;
        let has_historical_baseline = index.historical_baseline_tokens.is_some();

        // Merge any previously deferred in-memory dirty entries whose files are still valid
        // (and were not overtaken by a concurrent external writer).
        if let Some(ov) = self.codex_overlay.as_ref()
            && !ov.dirty_keys.is_empty()
            && ov.historical_baseline_at == baseline_cutoff
        {
            for dirty_key in &ov.dirty_keys {
                let Some(dirty_entry) = ov.hot_files.get(dirty_key) else {
                    continue;
                };
                if discovered.contains_key(dirty_key) {
                    active_keys.push(dirty_key.clone());
                }
                if let Some(&pos) = by_key.get(dirty_key) {
                    if should_replace_codex_entry(&files[pos], dirty_entry) {
                        files[pos] = dirty_entry.clone();
                        changed = true;
                    }
                } else {
                    by_key.insert(dirty_key.clone(), files.len());
                    files.push(dirty_entry.clone());
                    changed = true;
                }
            }
        }

        for (key, (name, path, mtime, len)) in &discovered {
            // Reconcile any accidental lowercase-hashed duplicate from earlier build.
            if name.bytes().any(|b| b.is_ascii_uppercase()) {
                let lower_key = sha256_hex(name.to_ascii_lowercase().as_bytes());
                if let Some(&pos) = by_key.get(&lower_key)
                    && files[pos].spend_accounting_version.is_none()
                {
                    by_key.remove(&lower_key);
                    if by_key.contains_key(key) {
                        files.swap_remove(pos);
                        if let Some(moved) = files.get(pos) {
                            by_key.insert(moved.key.clone(), pos);
                        }
                    } else {
                        files[pos].key.clone_from(key);
                        by_key.insert(key.clone(), pos);
                    }
                    changed = true;
                }
            }

            let ticks = system_time_to_dotnet_ticks(*mtime);
            let slot = by_key.get(key).copied();
            let previous = slot.map(|i| &files[i]);
            if let Some(prev) = previous {
                let schema_current = prev.accounting_version == CODEX_ACCOUNTING_VERSION
                    && (baseline_cutoff.is_none() || prev.baseline_tokens.is_some());
                if codex_entry_is_current(
                    schema_current,
                    prev.has_token_data,
                    prev.length,
                    prev.last_write_time_utc_ticks,
                    *len as i64,
                    ticks,
                ) {
                    continue;
                }
            }
            if let Some(updated) = scan_codex_file_totals(
                key,
                path,
                *len as i64,
                ticks,
                previous,
                baseline_cutoff,
                has_historical_baseline,
                &session_paths,
            ) {
                if let Some(i) = slot {
                    files[i] = updated;
                } else {
                    by_key.insert(key.clone(), files.len());
                    files.push(updated);
                }
                active_keys.push(key.clone());
                changed = true;
            }
        }

        // Pin actively growing/dirty files hot first (handles long-lived sessions whose Windows
        // NTFS directory mtime stays frozen while bytes keep appending), then fill remaining seed
        // slots by newest mtime while reserving headroom up to MAX_HOT_LEDGER_FILES.
        let mut hot_keys: HashSet<String> = HashSet::with_capacity(HOT_LEDGER_SEED_LIMIT);
        for k in active_keys {
            if hot_keys.len() >= HOT_LEDGER_SEED_LIMIT {
                break;
            }
            hot_keys.insert(k);
        }
        let mut recent_keys: Vec<(std::time::SystemTime, &String)> = discovered
            .iter()
            .filter(|(k, _)| !hot_keys.contains(*k))
            .map(|(k, (_, _, mt, _))| (*mt, k))
            .collect();
        recent_keys.sort_by_key(|item| std::cmp::Reverse(item.0));
        for (_, k) in recent_keys {
            if hot_keys.len() >= HOT_LEDGER_SEED_LIMIT {
                break;
            }
            hot_keys.insert(k.clone());
        }

        drop(by_key);
        drop(session_paths);
        drop(discovered);
        if changed {
            files.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        }
        let save_ok = !changed || write_ledger(&ledger_path, &index).is_ok();
        let new_stamp = file_disk_stamp(&ledger_path);
        drop(_lock);
        if save_ok {
            self.last_codex_sig = Some(sig);
            let prev_flushed = self.codex_overlay.as_ref().and_then(|ov| ov.last_flush_at);
            let flushed_at = if changed { Some(now) } else { prev_flushed.or(Some(now)) };
            let overlay = CodexLedgerOverlay::from_disk(index, today, new_stamp, &hot_keys, flushed_at);
            let summary = overlay.to_summary(today);
            self.cached_codex_summary = Some((summary.clone(), new_stamp, today));
            self.codex_overlay = Some(overlay);
            return changed.then_some(summary);
        }
        None
    }

    fn flush_codex_dirty(&mut self, now: DateTime<Utc>, today: NaiveDate) -> Option<CodexSummaryIndex> {
        if self.codex_write_protected {
            return None;
        }
        let ov = self.codex_overlay.as_ref()?;
        if ov.dirty_keys.is_empty() {
            return None;
        }
        let ledger_path = self.paths.codex_ledger_path();
        let Ok(_lock) = FileLock::acquire(&ledger_path, std::time::Duration::from_secs(3)) else {
            return None;
        };
        let mut index = self.read_codex_index()?;
        let ov = self.codex_overlay.as_ref()?;
        if index.historical_baseline_at != ov.historical_baseline_at {
            return None;
        }
        let mut by_key: HashMap<String, usize> = HashMap::with_capacity(index.files.len());
        for (pos, row) in index.files.iter().enumerate() {
            by_key.insert(row.key.clone(), pos);
        }
        let mut changed = false;
        for dirty_key in &ov.dirty_keys {
            let Some(dirty_entry) = ov.hot_files.get(dirty_key) else {
                continue;
            };
            if let Some(&pos) = by_key.get(dirty_key) {
                if should_replace_codex_entry(&index.files[pos], dirty_entry) {
                    index.files[pos] = dirty_entry.clone();
                    changed = true;
                }
            } else {
                by_key.insert(dirty_key.clone(), index.files.len());
                index.files.push(dirty_entry.clone());
                changed = true;
            }
        }
        if changed {
            index.files.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        }
        let save_ok = !changed || write_ledger(&ledger_path, &index).is_ok();
        let new_stamp = file_disk_stamp(&ledger_path);
        drop(_lock);
        if save_ok {
            let hot_keys: HashSet<String> = self
                .codex_overlay
                .as_ref()
                .map(|o| {
                    let mut keys = HashSet::with_capacity(HOT_LEDGER_SEED_LIMIT);
                    for k in &o.dirty_keys {
                        if keys.len() >= HOT_LEDGER_SEED_LIMIT {
                            break;
                        }
                        keys.insert(k.clone());
                    }
                    let mut rest: Vec<(i64, &String)> = o
                        .hot_files
                        .iter()
                        .filter(|(k, _)| !keys.contains(*k))
                        .map(|(k, v)| (v.last_write_time_utc_ticks, k))
                        .collect();
                    rest.sort_by_key(|item| std::cmp::Reverse(item.0));
                    for (_, k) in rest {
                        if keys.len() >= HOT_LEDGER_SEED_LIMIT {
                            break;
                        }
                        keys.insert(k.clone());
                    }
                    keys
                })
                .unwrap_or_default();
            let overlay = CodexLedgerOverlay::from_disk(index, today, new_stamp, &hot_keys, Some(now));
            let summary = overlay.to_summary(today);
            self.cached_codex_summary = Some((summary.clone(), new_stamp, today));
            self.codex_overlay = Some(overlay);
            return Some(summary);
        }
        None
    }

    fn refresh_external(&mut self, now: DateTime<Utc>, enabled: [bool; 4]) -> Option<ExtRollup> {
        if self.ext_write_protected {
            return None;
        }
        let cutoff = now - Duration::days(90);
        let mut agy_files = Vec::new();
        let mut claude_files = Vec::new();
        let mut grok_files: Vec<(PathBuf, i64, i64, DateTime<Utc>, bool)> = Vec::new();
        let mut total_len = 0u64;
        let mut stamp = 0i64;

        if enabled[1] {
            let mut by_conv: HashMap<String, (PathBuf, u64, i64)> = HashMap::new();
            for agy_root in self.paths.discover_agy_dirs() {
                let Ok(entries) = fs::read_dir(agy_root.join("brain")) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() || !ft.is_dir() {
                        continue;
                    }
                    let conv_id = entry.file_name().to_string_lossy().into_owned();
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
                        let replace = by_conv
                            .get(&conv_id)
                            .is_none_or(|(_, prev_len, prev_ticks)| {
                                (meta.len(), ticks) > (*prev_len, *prev_ticks)
                            });
                        if replace {
                            by_conv.insert(conv_id, (p, meta.len(), ticks));
                        }
                    }
                }
            }
            let mut deduped: Vec<(PathBuf, u64, i64)> = by_conv.into_values().collect();
            deduped.sort_by(|a, b| a.0.cmp(&b.0));
            for (p, len, ticks) in deduped {
                total_len = total_len.saturating_add(len);
                stamp ^= file_stamp(&p, len, ticks);
                agy_files.push((p, len as i64, ticks));
            }
        }
        if enabled[2] {
            // Depth 3 includes `<projects>/<project-slug>/<session-uuid>/subagents/agent-*.jsonl`.
            collect_recent_jsonl(&self.paths.claude_dir.join("projects"), cutoff, None, 3, &mut |p, mt, len| {
                let ticks = system_time_to_dotnet_ticks(mt);
                total_len = total_len.saturating_add(len);
                stamp ^= file_stamp(&p, len, ticks);
                claude_files.push((p, len as i64, ticks));
            });
        }
        if enabled[3] {
            collect_grok_session_files(
                &self.paths.grok_dir.join("sessions"),
                cutoff,
                3,
                &mut grok_files,
                &mut total_len,
                &mut stamp,
            );
        }
        let sig = (total_len, stamp);
        let ledger_path = self.paths.external_ledger_path();
        let disk_stamp = file_disk_stamp(&ledger_path);

        if self.last_ext_sig == Some(sig) {
            let flush_due = self.ext_overlay.as_ref().is_some_and(|ov| {
                (!ov.dirty_keys.is_empty() || !ov.pending_removals.is_empty())
                    && (ov.last_flush_at.is_none_or(|t| {
                        now < t || (now - t).num_seconds() >= LEDGER_ACTIVE_FLUSH_INTERVAL_SECS
                    }) || ov.last_dirty_at.is_some_and(|t| {
                        now < t || (now - t).num_seconds() >= LEDGER_IDLE_FLUSH_DELAY_SECS
                    }))
            });
            if flush_due {
                self.flush_ext_dirty(now);
            }
            return None;
        }

        // Fast in-memory incremental path: coalesce active AGY/Claude/Grok ledger writes in RAM
        // for up to 5 minutes after the initial persisted flush.
        let grok_usage_dirs: HashSet<&Path> = grok_files
            .iter()
            .filter(|(_, _, _, _, is_updates)| !*is_updates)
            .map(|(p, _, _, _, _)| p.parent().unwrap_or(p.as_path()))
            .collect();
        let can_fast_update = self.ext_overlay.as_ref().is_some_and(|ov| {
            ov.last_flush_at.is_some_and(|t| {
                now >= t && (now - t).num_seconds() < LEDGER_ACTIVE_FLUSH_INTERVAL_SECS
            }) && ov.disk_stamp == disk_stamp
                && ov.hot_files.len() < MAX_HOT_LEDGER_FILES
                && agy_files.iter().chain(claude_files.iter()).all(|(p, len, ticks)| {
                    let key = p.to_string_lossy();
                    match ov.cold_meta.get(key.as_ref()) {
                        Some(m) => {
                            m.length > *len || (m.length == *len && m.ticks == *ticks && m.has_by_day_model)
                        }
                        None => true,
                    }
                })
                && grok_files.iter().all(|(p, len, ticks, _, is_updates)| {
                    let key = p.to_string_lossy();
                    let dir = p.parent().unwrap_or(p);
                    if !*is_updates {
                        let updates_key = dir.join("updates.jsonl").to_string_lossy().into_owned();
                        let self_empty_unchanged = ov.cold_meta.get(key.as_ref()).is_some_and(|m| {
                            m.length == *len && m.ticks == *ticks && m.has_by_day_model && !m.has_by_day
                        });
                        if !self_empty_unchanged && ov.cold_meta.contains_key(&updates_key) {
                            return false;
                        }
                        match ov.cold_meta.get(key.as_ref()) {
                            Some(m) => m.length == *len && m.ticks == *ticks && m.has_by_day_model,
                            None => true,
                        }
                    } else {
                        let usage_key = dir.join("usage.json").to_string_lossy().into_owned();
                        let usage_present = grok_usage_dirs.contains(dir);
                        let usage_cold_auth = ov.cold_meta.get(&usage_key).is_some_and(|u| u.has_by_day);
                        let usage_hot_auth = ov.hot_files.get(&usage_key).is_some_and(|u| !u.by_day.is_empty());
                        if usage_present && (usage_cold_auth || usage_hot_auth) {
                            // Authoritative usage.json shadows updates.jsonl; only take the slow
                            // path if a stale updates.jsonl entry still sits in cold_meta.
                            return !ov.cold_meta.contains_key(key.as_ref());
                        }
                        if !usage_present && ov.cold_meta.contains_key(&usage_key) {
                            return false;
                        }
                        match ov.cold_meta.get(key.as_ref()) {
                            Some(m) => m.length == *len && m.ticks == *ticks && m.has_by_day_model,
                            None => true,
                        }
                    }
                })
        });
        drop(grok_usage_dirs);

        if can_fast_update && let Some(mut ov) = self.ext_overlay.take() {
            let mut changed = false;
            for (provider, (p, len, ticks)) in agy_files
                .into_iter()
                .map(|f| (PROVIDER_AGY, f))
                .chain(claude_files.into_iter().map(|f| (PROVIDER_CLAUDE, f)))
            {
                let key = p.to_string_lossy().to_string();
                if ov.cold_meta.contains_key(&key) {
                    continue;
                }
                if ov.hot_files.get(&key).is_some_and(|e| {
                    e.length > len
                        || (e.length == len && e.last_write_utc_ticks == ticks && e.by_day_model.is_some())
                }) {
                    continue;
                }
                let mut journal = self.journals.remove(&p).unwrap_or_default();
                if let Some((by_day, by_cache, by_model)) =
                    journal.read(&p, provider == PROVIDER_AGY, len as u64)
                {
                    let scanned_len = journal.length as i64;
                    if self.journals.len() < MAX_CACHED_JOURNALS
                        && journal.entries.len() <= 4096
                        && journal.aliases.len() <= 4096
                    {
                        self.journals.insert(p, journal);
                    }
                    if by_day.is_empty()
                        && ov.hot_files.get(&key).is_some_and(|e| !e.by_day.is_empty())
                    {
                        continue;
                    }
                    ov.pending_removals.remove(&key);
                    ov.hot_files.insert(
                        key.clone(),
                        ExternalFileEntry {
                            provider: provider.into(),
                            length: scanned_len,
                            last_write_utc_ticks: ticks,
                            by_day,
                            by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                            by_day_model: Some(by_model),
                        },
                    );
                    ov.dirty_keys.insert(key);
                    changed = true;
                } else if journal.length > 0 && self.journals.len() < MAX_CACHED_JOURNALS {
                    self.journals.insert(p, journal);
                }
            }
            let mut authoritative = HashSet::new();
            for (p, len, ticks, dt, is_updates) in grok_files {
                let key = p.to_string_lossy().to_string();
                if let Some(m) = ov.cold_meta.get(&key) {
                    if !is_updates && m.has_by_day {
                        authoritative.insert(p.parent().unwrap_or(&p).to_path_buf());
                    }
                    continue;
                }
                let dir = p.parent().unwrap_or(&p);
                if is_updates && authoritative.contains(dir) {
                    continue;
                }
                let alternate = dir
                    .join(if is_updates { "usage.json" } else { "updates.jsonl" })
                    .to_string_lossy()
                    .into_owned();
                if let Some(e) = ov.hot_files.get(&key)
                    && e.length == len
                    && e.last_write_utc_ticks == ticks
                    && e.by_day_model.is_some()
                {
                    let has_days = !e.by_day.is_empty();
                    if has_days {
                        if !is_updates {
                            authoritative.insert(dir.to_path_buf());
                        }
                        if ov.hot_files.remove(&alternate).is_some() {
                            ov.dirty_keys.remove(&alternate);
                            ov.pending_removals.insert(alternate);
                            changed = true;
                        }
                    }
                    continue;
                }
                let parsed = if is_updates {
                    parse_grok_updates_ledger(&p, dt)
                } else {
                    parse_grok_usage_ledger(&p, dt)
                };
                if parsed.as_ref().is_none_or(|a| a.0.is_empty()) {
                    continue;
                }
                if !is_updates {
                    authoritative.insert(dir.to_path_buf());
                }
                if ov.hot_files.remove(&alternate).is_some() {
                    ov.dirty_keys.remove(&alternate);
                }
                ov.pending_removals.insert(alternate);
                ov.pending_removals.remove(&key);
                if let Some((by_day, by_cache, by_model)) = parsed {
                    ov.hot_files.insert(
                        key.clone(),
                        ExternalFileEntry {
                            provider: PROVIDER_GROK.into(),
                            length: len,
                            last_write_utc_ticks: ticks,
                            by_day,
                            by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                            by_day_model: Some(by_model),
                        },
                    );
                    ov.dirty_keys.insert(key);
                    changed = true;
                }
            }
            self.last_ext_sig = Some(sig);
            let out = if changed {
                ov.last_dirty_at = Some(now);
                Some(ov.to_rollup())
            } else {
                None
            };
            self.ext_overlay = Some(ov);
            return out;
        }

        let Ok(_lock) = FileLock::acquire(&ledger_path, std::time::Duration::from_secs(3)) else {
            return None;
        };
        let mut state = self.read_ext_state()?;
        let mut changed = false;
        let mut active_keys: Vec<String> = Vec::new();

        // Merge any deferred in-memory external updates before scanning fresh disk changes.
        if let Some(ov) = self.ext_overlay.as_ref() {
            for dirty_key in &ov.dirty_keys {
                active_keys.push(dirty_key.clone());
                if let Some(dirty_entry) = ov.hot_files.get(dirty_key)
                    && state
                        .files
                        .get(dirty_key)
                        .is_none_or(|disk| should_replace_ext_entry(disk, dirty_entry))
                {
                    state.files.insert(dirty_key.clone(), dirty_entry.clone());
                    changed = true;
                }
            }
            for rem in &ov.pending_removals {
                if state.files.remove(rem).is_some() {
                    changed = true;
                }
            }
        }

        let mut hot_candidates: Vec<(i64, String)> = Vec::new();
        for (provider, (p, len, ticks)) in agy_files
            .into_iter()
            .map(|f| (PROVIDER_AGY, f))
            .chain(claude_files.into_iter().map(|f| (PROVIDER_CLAUDE, f)))
        {
            let key = p.to_string_lossy().to_string();
            hot_candidates.push((ticks, key.clone()));
            if state.files.get(&key).is_some_and(|e| {
                e.length > len || (e.length == len && e.last_write_utc_ticks == ticks && e.by_day_model.is_some())
            }) {
                continue;
            }
            let mut journal = self.journals.remove(&p).unwrap_or_default();
            if let Some((by_day, by_cache, by_model)) = journal.read(&p, provider == PROVIDER_AGY, len as u64) {
                let scanned_len = journal.length as i64;
                // Only cache recently written, bounded journals; cold files need no resident map.
                if self.journals.len() < MAX_CACHED_JOURNALS
                    && journal.entries.len() <= 4096
                    && journal.aliases.len() <= 4096
                {
                    self.journals.insert(p, journal);
                }
                if by_day.is_empty()
                    && state.files.get(&key).is_some_and(|e| !e.by_day.is_empty())
                {
                    continue;
                }
                active_keys.push(key.clone());
                state.files.insert(
                    key,
                    ExternalFileEntry {
                        provider: provider.into(),
                        length: scanned_len,
                        last_write_utc_ticks: ticks,
                        by_day,
                        by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                        by_day_model: Some(by_model),
                    },
                );
                changed = true;
            } else if journal.length > 0 && self.journals.len() < MAX_CACHED_JOURNALS {
                self.journals.insert(p, journal);
            }
        }
        let mut authoritative = HashSet::new();
        for (p, len, ticks, dt, is_updates) in grok_files {
            let key = p.to_string_lossy().to_string();
            hot_candidates.push((ticks, key.clone()));
            let dir = p.parent().unwrap_or(&p);
            if is_updates && authoritative.contains(dir) {
                continue;
            }
            let alternate =
                dir.join(if is_updates { "usage.json" } else { "updates.jsonl" }).to_string_lossy().into_owned();
            if let Some(e) = state.files.get(&key)
                && e.length == len
                && e.last_write_utc_ticks == ticks
                && e.by_day_model.is_some()
            {
                if !e.by_day.is_empty() {
                    if !is_updates {
                        authoritative.insert(dir.to_path_buf());
                    }
                    changed |= state.files.remove(&alternate).is_some();
                }
                continue;
            }
            let parsed =
                if is_updates { parse_grok_updates_ledger(&p, dt) } else { parse_grok_usage_ledger(&p, dt) };
            if parsed.as_ref().is_none_or(|a| a.0.is_empty()) {
                continue;
            }
            if !is_updates {
                authoritative.insert(dir.to_path_buf());
            }
            state.files.remove(&alternate);
            if let Some((by_day, by_cache, by_model)) = parsed {
                active_keys.push(key.clone());
                state.files.insert(
                    key,
                    ExternalFileEntry {
                        provider: PROVIDER_GROK.into(),
                        length: len,
                        last_write_utc_ticks: ticks,
                        by_day,
                        by_day_cache: (!by_cache.is_empty()).then_some(by_cache),
                        by_day_model: Some(by_model),
                    },
                );
                changed = true;
            }
        }

        let mut save_ok = true;
        if changed {
            state.updated_at = now;
            save_ok = write_ledger(&ledger_path, &state).is_ok();
        }
        let new_stamp = file_disk_stamp(&ledger_path);
        drop(_lock);
        if save_ok {
            self.last_ext_sig = Some(sig);
            let mut hot_keys: HashSet<String> = HashSet::with_capacity(HOT_LEDGER_SEED_LIMIT);
            for k in active_keys {
                if hot_keys.len() >= HOT_LEDGER_SEED_LIMIT {
                    break;
                }
                if state.files.contains_key(&k) {
                    hot_keys.insert(k);
                }
            }
            hot_candidates.sort_by_key(|item| std::cmp::Reverse(item.0));
            for (_, k) in hot_candidates {
                if hot_keys.len() >= HOT_LEDGER_SEED_LIMIT {
                    break;
                }
                hot_keys.insert(k);
            }
            let prev_flushed = self.ext_overlay.as_ref().and_then(|ov| ov.last_flush_at);
            let flushed_at = if changed { Some(now) } else { prev_flushed.or(Some(now)) };
            let overlay = ExtLedgerOverlay::from_state(state, new_stamp, &hot_keys, flushed_at);
            let rollup = overlay.to_rollup();
            self.cached_ext_rollup = Some((rollup.clone(), new_stamp));
            self.ext_overlay = Some(overlay);
            return changed.then_some(rollup);
        }
        None
    }

    fn flush_ext_dirty(&mut self, now: DateTime<Utc>) {
        if self.ext_write_protected {
            return;
        }
        let Some(ov) = self.ext_overlay.as_ref() else {
            return;
        };
        if ov.dirty_keys.is_empty() && ov.pending_removals.is_empty() {
            return;
        }
        let ledger_path = self.paths.external_ledger_path();
        let Ok(_lock) = FileLock::acquire(&ledger_path, std::time::Duration::from_secs(3)) else {
            return;
        };
        let Some(mut state) = self.read_ext_state() else {
            return;
        };
        let Some(ov) = self.ext_overlay.as_ref() else {
            return;
        };
        let mut changed = false;
        for dirty_key in &ov.dirty_keys {
            if let Some(dirty_entry) = ov.hot_files.get(dirty_key)
                && state
                    .files
                    .get(dirty_key)
                    .is_none_or(|disk| should_replace_ext_entry(disk, dirty_entry))
            {
                state.files.insert(dirty_key.clone(), dirty_entry.clone());
                changed = true;
            }
        }
        for rem in &ov.pending_removals {
            if state.files.remove(rem).is_some() {
                changed = true;
            }
        }
        let save_ok = if changed {
            state.updated_at = now;
            write_ledger(&ledger_path, &state).is_ok()
        } else {
            true
        };
        let new_stamp = file_disk_stamp(&ledger_path);
        drop(_lock);
        if save_ok {
            let hot_keys: HashSet<String> = self
                .ext_overlay
                .as_ref()
                .map(|o| {
                    let mut keys = HashSet::with_capacity(HOT_LEDGER_SEED_LIMIT);
                    for k in &o.dirty_keys {
                        if keys.len() >= HOT_LEDGER_SEED_LIMIT {
                            break;
                        }
                        keys.insert(k.clone());
                    }
                    let mut rest: Vec<(i64, &String)> = o
                        .hot_files
                        .iter()
                        .filter(|(k, _)| !keys.contains(*k))
                        .map(|(k, v)| (v.last_write_utc_ticks, k))
                        .collect();
                    rest.sort_by_key(|item| std::cmp::Reverse(item.0));
                    for (_, k) in rest {
                        if keys.len() >= HOT_LEDGER_SEED_LIMIT {
                            break;
                        }
                        keys.insert(k.clone());
                    }
                    keys
                })
                .unwrap_or_default();
            let overlay = ExtLedgerOverlay::from_state(state, new_stamp, &hot_keys, Some(now));
            self.cached_ext_rollup = Some((overlay.to_rollup(), new_stamp));
            self.ext_overlay = Some(overlay);
        }
    }
}

impl Drop for UnifiedTokenLedger {
    fn drop(&mut self) {
        self.flush();
    }
}

fn should_replace_codex_entry(disk: &CodexFileIndex, candidate: &CodexFileIndex) -> bool {
    disk.accounting_version != CODEX_ACCOUNTING_VERSION
        || (!disk.has_token_data && candidate.has_token_data)
        || candidate.length > disk.length
        || candidate.total_tokens > disk.total_tokens
        || (candidate.length == disk.length
            && candidate.last_write_time_utc_ticks > disk.last_write_time_utc_ticks)
}

fn should_replace_ext_entry(disk: &ExternalFileEntry, candidate: &ExternalFileEntry) -> bool {
    disk.by_day_model.is_none()
        || candidate.length > disk.length
        || (candidate.length == disk.length
            && candidate.last_write_utc_ticks >= disk.last_write_utc_ticks)
}

fn file_stamp(path: &Path, length: u64, ticks: i64) -> i64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (path, length, ticks).hash(&mut hasher);
    hasher.finish() as i64
}

fn collect_grok_session_files(
    dir: &Path,
    cutoff: DateTime<Utc>,
    depth: usize,
    out: &mut Vec<(PathBuf, i64, i64, DateTime<Utc>, bool)>,
    total_len: &mut u64,
    stamp: &mut i64,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for (name, is_updates) in [("usage.json", false), ("updates.jsonl", true)] {
        let p = dir.join(name);
        let Ok(meta) = fs::metadata(&p) else { continue };
        let Ok(mt) = meta.modified() else { continue };
        let dt: DateTime<Utc> = mt.into();
        if meta.is_file() && meta.len() > 0 && dt >= cutoff {
            let ticks = system_time_to_dotnet_ticks(mt);
            *total_len = total_len.saturating_add(meta.len());
            *stamp ^= file_stamp(&p, meta.len(), ticks);
            out.push((p, meta.len() as i64, ticks, dt, is_updates));
        }
    }
    if depth == 0 {
        return;
    }
    for entry in entries.flatten() {
        if entry
            .file_type()
            .is_ok_and(|ft| !ft.is_symlink() && ft.is_dir())
        {
            collect_grok_session_files(&entry.path(), cutoff, depth - 1, out, total_len, stamp);
        }
    }
}

#[cfg(test)]
mod tests;
