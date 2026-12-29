use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{
    AppPaths, BoundedLine, FileLock, atomic_write_with, read_bounded_line, read_to_string_bounded,
    sha256_hex, system_time_to_dotnet_ticks,
};
use crate::rate::{provider_display_name, provider_order};
use crate::scanner::{collect_recent_jsonl, json_i64, parse_ts};
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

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
            if priced > 0 {
                if let Some(usd) = row.usd_estimate.filter(|v| v.is_finite() && *v > 0.0) {
                    return Some(usd / priced as f64);
                }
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

#[derive(Debug, Clone, Default)]
struct ExtRollup {
    by_prov_day: HashMap<String, BTreeMap<NaiveDate, i64>>,
    by_prov_day_cache: HashMap<String, BTreeMap<NaiveDate, ExternalDayCache>>,
    by_prov_day_cost: HashMap<String, BTreeMap<NaiveDate, CostAccum>>,
    by_prov_all: HashMap<String, i64>,
    by_prov_all_cache: HashMap<String, ExternalDayCache>,
    by_prov_all_cost: HashMap<String, CostAccum>,
}

impl ExtRollup {
    fn from_state(ext: &ExternalProviderLedgerState) -> Self {
        let mut out = Self::default();
        for entry in ext.files.values() {
            out.record_entry(entry);
        }
        out
    }

    fn record_entry(&mut self, entry: &ExternalFileEntry) {
        let mut has_model_rows = false;
        if let Some(models) = &entry.by_day_model {
            if !models.is_empty() {
                has_model_rows = true;
                for m in models {
                    let tok = m.input_tokens.saturating_add(m.output_tokens);
                    if tok <= 0 {
                        continue;
                    }
                    let cost = estimate_external_model_usd(&entry.provider, m);
                    let ac = self.by_prov_all_cost.entry(entry.provider.clone()).or_default();
                    match cost {
                        Some(usd) => ac.add_priced(usd, tok),
                        None => ac.add_unpriced(tok),
                    }
                    if let Ok(nd) = NaiveDate::parse_from_str(&m.local_date, "%Y-%m-%d") {
                        let dc = self
                            .by_prov_day_cost
                            .entry(entry.provider.clone())
                            .or_default()
                            .entry(nd)
                            .or_default();
                        match cost {
                            Some(usd) => dc.add_priced(usd, tok),
                            None => dc.add_unpriced(tok),
                        }
                    }
                }
            }
        }
        for (day_str, &tok) in &entry.by_day {
            if tok <= 0 {
                continue;
            }
            *self.by_prov_all.entry(entry.provider.clone()).or_default() += tok;
            if !has_model_rows {
                self.by_prov_all_cost
                    .entry(entry.provider.clone())
                    .or_default()
                    .add_unpriced(tok);
            }
            if let Ok(nd) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") {
                *self
                    .by_prov_day
                    .entry(entry.provider.clone())
                    .or_default()
                    .entry(nd)
                    .or_default() += tok;
                if !has_model_rows {
                    self.by_prov_day_cost
                        .entry(entry.provider.clone())
                        .or_default()
                        .entry(nd)
                        .or_default()
                        .add_unpriced(tok);
                }
            }
        }
        if let Some(caches) = &entry.by_day_cache {
            for (day_str, c) in caches {
                let ac = self.by_prov_all_cache.entry(entry.provider.clone()).or_default();
                ac.input = ac.input.saturating_add(c.input);
                ac.cached_read = ac.cached_read.saturating_add(c.cached_read);
                ac.cache_write = ac.cache_write.saturating_add(c.cache_write);
                if let Ok(nd) = NaiveDate::parse_from_str(day_str, "%Y-%m-%d") {
                    let dc = self
                        .by_prov_day_cache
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

pub struct UnifiedTokenLedger {
    paths: AppPaths,
    codex_write_protected: bool,
    ext_write_protected: bool,
    cached_summary: UnifiedTokenSummary,
    last_summary_day: Option<NaiveDate>,
    last_codex_sig: Option<(u64, i64)>,
    last_ext_sig: Option<(u64, i64)>,
    cached_codex_summary: Option<(CodexSummaryIndex, Option<(u64, i64)>, NaiveDate)>,
    cached_ext_rollup: Option<(ExtRollup, Option<(u64, i64)>)>,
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
                if let Some(&pos) = by_key.get(&lower_key) {
                    if files[pos].spend_accounting_version.is_none() {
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
        recent_keys.sort_by(|a, b| b.0.cmp(&a.0));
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
                    rest.sort_by(|a, b| b.0.cmp(&a.0));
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
            hot_candidates.sort_by(|a, b| b.0.cmp(&a.0));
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
                    rest.sort_by(|a, b| b.0.cmp(&a.0));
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

#[derive(Debug, Clone, Copy, Default)]
struct CostAccum {
    usd: f64,
    priced_tokens: i64,
    unpriced_tokens: i64,
}

impl CostAccum {
    fn add_priced(&mut self, usd: f64, tokens: i64) {
        if usd.is_finite() && usd >= 0.0 {
            self.usd += usd;
        }
        self.priced_tokens = self.priced_tokens.saturating_add(tokens.max(0));
    }

    fn add_unpriced(&mut self, tokens: i64) {
        self.unpriced_tokens = self.unpriced_tokens.saturating_add(tokens.max(0));
    }

    fn merge(&mut self, other: CostAccum) {
        self.usd += other.usd;
        self.priced_tokens = self.priced_tokens.saturating_add(other.priced_tokens);
        self.unpriced_tokens = self.unpriced_tokens.saturating_add(other.unpriced_tokens);
    }
}

/// Summarize rows as they are decoded. A second full session vector would live
/// alongside the external ledger even when the UI needs only daily totals.
#[derive(Debug, Clone, Default)]
struct CodexRollup {
    all: i64,
    since_baseline: i64,
    dated: i64,
    cache: ExternalDayCache,
    cost: CostAccum,
    days: BTreeMap<NaiveDate, i64>,
    day_cache: BTreeMap<NaiveDate, ExternalDayCache>,
    day_cost: BTreeMap<NaiveDate, CostAccum>,
}

impl CodexRollup {
    fn record_index(&mut self, f: &CodexFileIndex, today: NaiveDate) {
        self.record_parts(
            f.has_token_data,
            f.total_tokens,
            f.latest_local_date.as_deref(),
            f.latest_day_tokens,
            f.input_tokens,
            f.cached_input_tokens,
            f.accounting_version,
            f.legacy_lifetime_only,
            f.daily_model_usage.as_deref(),
            f.baseline_tokens,
            today,
        );
    }

    fn record(&mut self, f: CodexSummaryFile, today: NaiveDate) {
        self.record_parts(
            f.has_token_data,
            f.total_tokens,
            f.latest_local_date.as_deref(),
            f.latest_day_tokens,
            f.input_tokens,
            f.cached_input_tokens,
            f.accounting_version,
            f.legacy_lifetime_only,
            f.daily_model_usage.as_deref(),
            f.baseline_tokens,
            today,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn record_parts(
        &mut self,
        has_token_data: bool,
        total_tokens: i64,
        latest_local_date: Option<&str>,
        latest_day_tokens: i64,
        input_tokens: Option<i64>,
        cached_input_tokens: Option<i64>,
        accounting_version: i32,
        legacy_lifetime_only: Option<bool>,
        daily_model_usage: Option<&[CodexDailyModelUsage]>,
        baseline_tokens: Option<i64>,
        today: NaiveDate,
    ) {
        if !has_token_data {
            return;
        }
        if let Some(base) = baseline_tokens {
            self.since_baseline = self.since_baseline.saturating_add(total_tokens.saturating_sub(base).max(0));
        }
        if accounting_version != CODEX_ACCOUNTING_VERSION {
            if legacy_lifetime_only == Some(true) {
                self.all = self.all.saturating_add(total_tokens);
            }
            return;
        }
        self.all = self.all.saturating_add(total_tokens);
        if let (Some(input), Some(read)) = (input_tokens, cached_input_tokens) {
            self.cache.input = self.cache.input.saturating_add(input);
            self.cache.cached_read = self.cache.cached_read.saturating_add(read);
        }
        if let Some(daily) = daily_model_usage {
            for row in daily {
                self.cache.cache_write = self.cache.cache_write.saturating_add(row.cache_write_input_tokens);
                let Ok(day) = NaiveDate::parse_from_str(&row.local_date, "%Y-%m-%d") else { continue };
                if row.input_tokens > 0 {
                    let cache = self.day_cache.entry(day).or_default();
                    cache.input = cache.input.saturating_add(row.input_tokens);
                    cache.cached_read = cache.cached_read.saturating_add(row.cached_input_tokens);
                    cache.cache_write = cache.cache_write.saturating_add(row.cache_write_input_tokens);
                }
                let tokens = row.input_tokens.saturating_add(row.output_tokens).saturating_add(row.unattributed_tokens);
                if tokens > 0 {
                    self.record_day(day, tokens, estimate_codex_model_usd(row));
                }
            }
        } else if latest_day_tokens > 0
            && latest_local_date.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) == Some(today)
        {
            self.record_day(today, latest_day_tokens, None);
        }
    }

    fn record_day(&mut self, day: NaiveDate, tokens: i64, price: Option<f64>) {
        self.dated = self.dated.saturating_add(tokens);
        let total = self.days.entry(day).or_default();
        *total = total.saturating_add(tokens);
        for cost in [&mut self.cost, self.day_cost.entry(day).or_default()] {
            match price {
                Some(usd) => cost.add_priced(usd, tokens),
                None => cost.add_unpriced(tokens),
            }
        }
    }
}

impl<'de> Deserialize<'de> for CodexRollup {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Rows;
        impl<'de> serde::de::Visitor<'de> for Rows {
            type Value = CodexRollup;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Codex file entries")
            }
            fn visit_seq<S: serde::de::SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let today = Local::now().date_naive();
                let mut totals = CodexRollup::default();
                while let Some(row) = seq.next_element::<CodexSummaryFile>()? {
                    totals.record(row, today);
                }
                Ok(totals)
            }
        }
        deserializer.deserialize_seq(Rows)
    }
}

#[cfg(test)]
fn build_summary_from(
    codex_index: Option<CodexSummaryIndex>,
    ext_state: Option<&ExternalProviderLedgerState>,
) -> UnifiedTokenSummary {
    let ext_rollup = ext_state.map(ExtRollup::from_state);
    build_summary_from_rollups(codex_index, ext_rollup.as_ref())
}

fn build_summary_from_rollups(
    codex_index: Option<CodexSummaryIndex>,
    ext_rollup: Option<&ExtRollup>,
) -> UnifiedTokenSummary {
    let today = Local::now().date_naive();
    let yesterday = today - Duration::days(1);
    let week_start = today - Duration::days(6);
    let month_start = today - Duration::days(29);
    let heat_start = today - Duration::days(83);

    // Per-provider daily totals, cache counters & API-equivalent USD accumulators
    let mut by_prov_day: HashMap<String, BTreeMap<NaiveDate, i64>> =
        ext_rollup.map(|e| e.by_prov_day.clone()).unwrap_or_default();
    let mut by_prov_day_cache: HashMap<String, BTreeMap<NaiveDate, ExternalDayCache>> =
        ext_rollup.map(|e| e.by_prov_day_cache.clone()).unwrap_or_default();
    let mut by_prov_day_cost: HashMap<String, BTreeMap<NaiveDate, CostAccum>> =
        ext_rollup.map(|e| e.by_prov_day_cost.clone()).unwrap_or_default();
    let mut by_prov_all: HashMap<String, i64> =
        ext_rollup.map(|e| e.by_prov_all.clone()).unwrap_or_default();
    let mut by_prov_all_cache: HashMap<String, ExternalDayCache> =
        ext_rollup.map(|e| e.by_prov_all_cache.clone()).unwrap_or_default();
    let mut by_prov_all_cost: HashMap<String, CostAccum> =
        ext_rollup.map(|e| e.by_prov_all_cost.clone()).unwrap_or_default();

    let mut codex_total = 0;
    if let Some(idx) = codex_index {
        let totals = idx.files;
        codex_total = match idx.historical_baseline_tokens {
            Some(base) => base.saturating_add(totals.since_baseline),
            None => totals.all,
        };
        if !totals.days.is_empty() {
            by_prov_day.insert(PROVIDER_CODEX.into(), totals.days);
        }
        if !totals.day_cache.is_empty() {
            by_prov_day_cache.insert(PROVIDER_CODEX.into(), totals.day_cache);
        }
        if !totals.day_cost.is_empty() {
            by_prov_day_cost.insert(PROVIDER_CODEX.into(), totals.day_cost);
        }
        if codex_total > 0 {
            by_prov_all.insert(PROVIDER_CODEX.into(), codex_total);
            by_prov_all_cache.insert(PROVIDER_CODEX.into(), totals.cache);
            let mut cost = totals.cost;
            cost.add_unpriced(codex_total.saturating_sub(totals.dated));
            by_prov_all_cost.insert(PROVIDER_CODEX.into(), cost);
        }
    }

    let all_time_total: i64 = by_prov_all.values().copied().fold(0i64, i64::saturating_add);
    let build_period =
        |range_opt: Option<(NaiveDate, NaiveDate)>| -> (Vec<ProviderTokenShare>, PeriodGrandTotal) {
            let mut rows = Vec::new();
            let mut sum = 0i64;
            let mut grand_cache = ExternalDayCache::default();
            let mut grand_cost = CostAccum::default();
            let provs: Vec<String> = by_prov_all.keys().cloned().collect();
            let mut raw_rows = Vec::new();
            for pid in provs {
                let (tok, cache, cost) = match range_opt {
                    None => (
                        by_prov_all.get(&pid).copied().unwrap_or(0),
                        by_prov_all_cache.get(&pid).copied().unwrap_or_default(),
                        by_prov_all_cost.get(&pid).copied().unwrap_or_default(),
                    ),
                    Some((since, until)) => {
                        let t: i64 = by_prov_day
                            .get(&pid)
                            .map(|m| {
                                m.range(since..=until)
                                    .map(|(_, &v)| v)
                                    .fold(0i64, i64::saturating_add)
                            })
                            .unwrap_or(0);
                        let mut c = ExternalDayCache::default();
                        if let Some(cm) = by_prov_day_cache.get(&pid) {
                            for (_, v) in cm.range(since..=until) {
                                c.input = c.input.saturating_add(v.input);
                                c.cached_read = c.cached_read.saturating_add(v.cached_read);
                                c.cache_write = c.cache_write.saturating_add(v.cache_write);
                            }
                        }
                        let mut ca = CostAccum::default();
                        if let Some(km) = by_prov_day_cost.get(&pid) {
                            for (_, v) in km.range(since..=until) {
                                ca.merge(*v);
                            }
                        }
                        (t, c, ca)
                    }
                };
                if tok > 0 {
                    sum = sum.saturating_add(tok);
                    grand_cache.input = grand_cache.input.saturating_add(cache.input);
                    grand_cache.cached_read =
                        grand_cache.cached_read.saturating_add(cache.cached_read);
                    grand_cache.cache_write =
                        grand_cache.cache_write.saturating_add(cache.cache_write);
                    grand_cost.merge(cost);
                    raw_rows.push((pid, tok, cache, cost));
                }
            }
            for (pid, tok, cache, cost) in raw_rows {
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
                    usd_estimate: (cost.priced_tokens > 0 && cost.usd > 0.0).then_some(cost.usd),
                    cost_partial: cost.unpriced_tokens > 0,
                    unpriced_tokens: cost.unpriced_tokens,
                    provider_id: pid,
                });
            }
            rows.sort_by(|a, b| {
                b.tokens
                    .cmp(&a.tokens)
                    .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
            });
            let grand_hit =
                if grand_cache.input > 0 && grand_cache.cached_read <= grand_cache.input {
                    Some((grand_cache.cached_read as f64 / grand_cache.input as f64) * 100.0)
                } else {
                    None
                };
            let grand = PeriodGrandTotal {
                tokens: sum,
                input_tokens: grand_cache.input,
                cache_read_tokens: grand_cache.cached_read,
                cache_write_tokens: grand_cache.cache_write,
                cache_hit_percent: grand_hit,
                usd_estimate: (grand_cost.priced_tokens > 0 && grand_cost.usd > 0.0)
                    .then_some(grand_cost.usd),
                cost_partial: grand_cost.unpriced_tokens > 0,
                priced_tokens: grand_cost.priced_tokens,
                unpriced_tokens: grand_cost.unpriced_tokens,
            };
            (rows, grand)
        };

    let mut periods = BTreeMap::new();
    let mut period_totals = BTreeMap::new();
    let (today_rows, today_grand) = build_period(Some((today, today)));
    let (yest_rows, yest_grand) = build_period(Some((yesterday, yesterday)));
    let (week_rows, week_grand) = build_period(Some((week_start, today)));
    let (month_rows, month_grand) = build_period(Some((month_start, today)));
    let (all_rows, all_grand) = build_period(None);

    let today_total = today_grand.tokens;
    periods.insert("today".into(), today_rows);
    periods.insert("yesterday".into(), yest_rows);
    periods.insert("week".into(), week_rows);
    periods.insert("30d".into(), month_rows);
    periods.insert("all".into(), all_rows);

    period_totals.insert("today".into(), today_grand.clone());
    period_totals.insert("yesterday".into(), yest_grand.clone());
    period_totals.insert("week".into(), week_grand.clone());
    period_totals.insert("30d".into(), month_grand.clone());
    period_totals.insert("all".into(), all_grand);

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

    UnifiedTokenSummary {
        updated_at: Utc::now(),
        all_time_total,
        codex_total,
        today_total,
        day_average_84d: heat_sum / 84,
        week_average_12w: heat_sum / 12,
        today_usd_estimate: today_grand.usd_estimate,
        today_cost_partial: today_grand.cost_partial,
        yesterday_usd_estimate: yest_grand.usd_estimate,
        yesterday_cost_partial: yest_grand.cost_partial,
        last_7d_usd_estimate: week_grand.usd_estimate,
        last_7d_cost_partial: week_grand.cost_partial,
        last_30d_usd_estimate: month_grand.usd_estimate,
        last_30d_cost_partial: month_grand.cost_partial,
        periods,
        period_totals,
        heatmap_84d: heatmap,
    }
}

#[derive(Debug, Clone, Copy)]
struct ModelRate {
    input: f64,
    cached_read: f64,
    cache_write: Option<f64>,
    output: f64,
    supports_long_context: bool,
    lc_in_mult: f64,
    lc_out_mult: f64,
}

fn lookup_model_rate(model_raw: &str) -> Option<ModelRate> {
    let m = model_raw.trim().to_ascii_lowercase();
    if m.is_empty() || m.contains("synthetic") {
        return None;
    }
    // Strip common provider prefixes (e.g. "openai/", "anthropic/", "google/", "xai/")
    let m = m.rsplit('/').next().unwrap_or(&m);

    // Explicit unpriced preview/internal models (honestly reported as partial '+' rather than $0)
    if m.contains("gpt-5.3-codex-spark") || m.contains("claude-fable") {
        return None;
    }

    let rate = |input, cached_read, cache_write, output, lc| ModelRate {
        input,
        cached_read,
        cache_write,
        output,
        supports_long_context: lc,
        lc_in_mult: if lc { 2.0 } else { 1.0 },
        lc_out_mult: if lc { 1.5 } else { 1.0 },
    };

    // ── OpenAI / Codex official pricing catalog (matches legacy CodexPricingCatalog.cs) ──
    if m.starts_with("gpt-6") {
        if m.contains("astra") {
            return Some(rate(10.0, 1.00, Some(12.50), 50.0, true));
        }
        if m.starts_with("gpt-6.1-sol") || m.starts_with("gpt-6.2-sol") || m.contains("-6.1-sol") || m.contains("-6.2-sol") {
            return Some(rate(2.0, 0.10, Some(2.50), 10.0, true));
        }
        if m.contains("sol") {
            return Some(rate(2.0, 0.20, Some(2.50), 10.0, true));
        }
        if m.contains("luna") {
            return Some(rate(0.10, 0.01, Some(0.125), 0.50, true));
        }
        return None;
    }
    if m.starts_with("gpt-5.6") {
        if m.contains("terra") {
            return Some(rate(2.0, 0.20, Some(2.50), 12.0, true));
        }
        if m.contains("luna") {
            return Some(rate(0.20, 0.02, Some(0.25), 1.20, true));
        }
        return Some(rate(4.0, 0.40, Some(5.00), 20.0, true));
    }
    if m.starts_with("gpt-5.5") {
        return Some(rate(5.0, 0.50, None, 30.0, true));
    }
    if m.starts_with("gpt-5.4") {
        if m.contains("mini") {
            return Some(rate(0.75, 0.075, None, 4.50, false));
        }
        if m.contains("nano") {
            return Some(rate(0.20, 0.02, None, 1.25, false));
        }
        return Some(rate(2.50, 0.25, None, 15.0, true));
    }
    if m.starts_with("gpt-5.3") || m.starts_with("gpt-5.2") {
        return Some(rate(1.75, 0.175, None, 14.0, false));
    }
    if m.starts_with("gpt-5") || m.starts_with("codex-mini") {
        if m.contains("nano") {
            return Some(rate(0.05, 0.005, None, 0.40, false));
        }
        if m.contains("mini") {
            return Some(rate(0.25, 0.025, None, 2.00, false));
        }
        return Some(rate(1.25, 0.125, None, 10.0, false));
    }
    if m.starts_with("o4-mini") || m.starts_with("o3-mini") {
        return Some(rate(1.10, 0.275, None, 4.40, false));
    }
    if m.starts_with("o3-pro") {
        return Some(rate(20.0, 5.00, None, 80.0, false));
    }
    if m == "o3" || m.starts_with("o3-") {
        return Some(rate(2.0, 0.50, None, 8.0, false));
    }
    if m == "o1" || m.starts_with("o1-") {
        return Some(rate(15.0, 7.50, None, 60.0, false));
    }
    if m.starts_with("gpt-4.1") {
        if m.contains("nano") {
            return Some(rate(0.10, 0.025, None, 0.40, false));
        }
        if m.contains("mini") {
            return Some(rate(0.40, 0.10, None, 1.60, false));
        }
        return Some(rate(2.0, 0.50, None, 8.0, false));
    }
    if m.starts_with("gpt-4o") {
        if m.contains("mini") {
            return Some(rate(0.15, 0.075, None, 0.60, false));
        }
        return Some(rate(2.50, 1.25, None, 10.0, false));
    }

    // ── Anthropic / Claude official API rates ──
    if m.contains("claude") {
        if m.contains("opus") {
            if m.contains("4-0") || m.contains("4-1") || m.contains("4.0") || m.contains("4.1") || m.contains("3-opus") {
                return Some(rate(15.0, 1.50, Some(18.75), 75.0, false));
            }
            return Some(rate(5.0, 0.50, Some(6.25), 25.0, true));
        }
        if m.contains("sonnet") {
            return Some(rate(3.0, 0.30, Some(3.75), 15.0, true));
        }
        if m.contains("haiku") {
            if m.contains("4-5") || m.contains("4.5") || m.contains("haiku-4") || m.contains("haiku-5") {
                return Some(rate(1.0, 0.10, Some(1.25), 5.0, false));
            }
            return Some(rate(0.80, 0.08, Some(1.00), 4.0, false));
        }
        return None;
    }

    // ── Google Gemini / Antigravity API-equivalent rates ──
    if m.contains("gemini") {
        if m.contains("neon") || m.contains("3.1-pro") || m.contains("3-pro") || m.contains("4-pro") {
            return Some(rate(2.00, 0.20, None, 12.0, true));
        }
        if m.contains("carbon") || m.contains("2.5-pro") {
            return Some(rate(1.25, 0.125, None, 10.0, true));
        }
        if m.contains("hydrogen") || m.contains("helium") || m.contains("3-flash") || m.contains("3.1-flash") {
            return Some(rate(0.50, 0.05, None, 3.00, false));
        }
        if m.contains("flash-lite") {
            return Some(rate(0.10, 0.01, None, 0.40, false));
        }
        if m.contains("2.5-flash") {
            return Some(rate(0.30, 0.03, None, 2.50, false));
        }
        if m.contains("flash") {
            return Some(rate(0.10, 0.025, None, 0.40, false));
        }
        if m.contains("pro") {
            return Some(rate(1.25, 0.125, None, 10.0, true));
        }
        return None;
    }

    // ── xAI / Grok fallback rates (used when costUsdTicks is absent) ──
    if m.starts_with("grok") {
        if m.contains("code-fast") {
            return Some(rate(0.20, 0.02, None, 1.50, false));
        }
        if m.contains("mini") || m.contains("fast") {
            return Some(rate(0.30, 0.075, None, 0.50, false));
        }
        return Some(rate(3.00, 0.75, None, 15.0, false));
    }

    None
}

/// Compute official API-equivalent USD estimate with service tier, long-context (>272K / >200K),
/// cached-input, and cache-write multipliers. Returns `None` for unpriced models or tiers so callers
/// mark the aggregate partial (`+`) rather than silently counting `$0`.
#[allow(clippy::too_many_arguments)]
pub fn estimate_usage_usd(
    model: Option<&str>,
    pricing_tier: &str,
    is_long_context: bool,
    input_tokens: i64,
    cached_input_tokens: i64,
    cache_write_input_tokens: i64,
    output_tokens: i64,
    direct_usd: Option<f64>,
) -> Option<f64> {
    if let Some(d) = direct_usd.filter(|v| v.is_finite() && *v > 0.0) {
        return Some(d);
    }
    let rate = lookup_model_rate(model?)?;
    let tier_mult = match pricing_tier.trim().to_ascii_lowercase().as_str() {
        "" | "standard" | "default" | "auto" => 1.0,
        "ultrafast" => 6.0,
        "fast" | "priority" => 2.0,
        "flex" | "batch" => 0.5,
        _ => return None,
    };
    let cw_tokens = cache_write_input_tokens.max(0);
    if cw_tokens > 0 && rate.cache_write.is_none() {
        return None;
    }
    let in_mult = if is_long_context && rate.supports_long_context {
        rate.lc_in_mult
    } else {
        1.0
    };
    let out_mult = if is_long_context && rate.supports_long_context {
        rate.lc_out_mult
    } else {
        1.0
    };

    let cached = cached_input_tokens.clamp(0, input_tokens.max(0));
    let cw = cw_tokens.min(input_tokens.saturating_sub(cached).max(0));
    let uncached = input_tokens
        .saturating_sub(cached)
        .saturating_sub(cw)
        .max(0) as f64;
    let cached_f = cached as f64;
    let cw_f = cw as f64;
    let out_f = output_tokens.max(0) as f64;
    let cw_rate = rate.cache_write.unwrap_or(0.0);

    let cost = ((uncached * rate.input * in_mult
        + cached_f * rate.cached_read * in_mult
        + cw_f * cw_rate * in_mult
        + out_f * rate.output * out_mult)
        / 1_000_000.0)
        * tier_mult;
    cost.is_finite().then_some(cost)
}

fn estimate_codex_model_usd(d: &CodexDailyModelUsage) -> Option<f64> {
    if d.unattributed_tokens > 0 {
        return None;
    }
    estimate_usage_usd(
        d.model.as_deref(),
        &d.pricing_tier,
        d.is_long_context,
        d.input_tokens,
        d.cached_input_tokens,
        d.cache_write_input_tokens,
        d.output_tokens,
        None,
    )
}

fn estimate_external_model_usd(_provider: &str, d: &ExternalDailyModelUsage) -> Option<f64> {
    estimate_usage_usd(
        d.model.as_deref(),
        "standard",
        d.is_long_context,
        d.input_tokens,
        d.cached_input_tokens,
        d.cache_write_input_tokens,
        d.output_tokens,
        d.direct_usd,
    )
}

pub(crate) fn session_id_from_filename(file_name: &str) -> Option<&str> {
    let stem = Path::new(file_name).file_stem()?.to_str()?;
    if stem.len() < 36 {
        return None;
    }
    let cand = stem.get(stem.len() - 36..)?;
    uuid::Uuid::parse_str(cand).ok().map(|_| cand)
}

pub(crate) fn read_codex_fork_meta(path: &Path) -> Option<(String, Option<DateTime<Utc>>)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let mut raw_buf = Vec::new();
    match read_bounded_line(&mut reader, &mut raw_buf, 256 * 1024, 0).ok()? {
        BoundedLine::Line { .. } => {}
        BoundedLine::Eof | BoundedLine::Skipped { .. } => return None,
    }
    let line = std::str::from_utf8(&raw_buf).ok()?;
    let v: Value = serde_json::from_str(line.trim_start_matches('\u{feff}')).ok()?;
    if v.get("type").and_then(|x| x.as_str()) != Some("session_meta") {
        return None;
    }
    let payload = v.get("payload")?;
    let parent_id = payload
        .get("parent_thread_id")
        .or_else(|| payload.get("forked_from_id"))
        .or_else(|| {
            payload
                .get("source")
                .and_then(|s| s.get("subagent"))
                .and_then(|s| s.get("thread_spawn"))
                .and_then(|s| s.get("parent_thread_id"))
        })
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let forked_at = parse_ts(payload.get("timestamp").or_else(|| v.get("timestamp")));
    Some((parent_id, forked_at))
}

pub(crate) fn read_parent_baseline_at(path: &Path, forked_at: DateTime<Utc>) -> Option<(i64, i64, i64, i64)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut best: Option<(i64, i64, i64, i64)> = None;
    loop {
        match read_bounded_line(&mut reader, &mut raw_buf, 512 * 1024, IDLE_LEDGER_LINE_CAP) {
            Ok(BoundedLine::Eof) | Err(_) => break,
            Ok(BoundedLine::Skipped { .. }) => continue,
            Ok(BoundedLine::Line { .. }) => {}
        }
        let Ok(line) = std::str::from_utf8(&raw_buf) else {
            continue;
        };
        if !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let payload = v.get("payload").unwrap_or(&v);
        if v.get("type").and_then(|x| x.as_str()) != Some("event_msg")
            || payload.get("type").and_then(|x| x.as_str()) != Some("token_count")
        {
            continue;
        }
        let Some(ts) = parse_ts(v.get("timestamp")) else {
            continue;
        };
        if ts > forked_at {
            break;
        }
        let Some(tot) = payload.get("info").and_then(|i| i.get("total_token_usage")) else {
            continue;
        };
        if let Some(t_all) = json_i64(tot, "total_tokens") {
            let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
            let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
            let t_cw = json_i64(tot, "cache_write_input_tokens")
                .or_else(|| json_i64(tot, "cache_creation_input_tokens"))
                .unwrap_or(0);
            best = Some((t_all, t_in, t_cached, t_cw));
        }
    }
    best
}

pub(crate) fn normalize_service_tier(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("").to_ascii_lowercase().as_str() {
        "" | "default" | "auto" | "standard" => "standard".into(),
        other => other.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_codex_file_totals(
    key: &str,
    path: &Path,
    length: i64,
    ticks: i64,
    previous: Option<&CodexFileIndex>,
    historical_baseline_at: Option<DateTime<Utc>>,
    has_historical_baseline: bool,
    session_paths: &HashMap<String, (&Path, u64)>,
) -> Option<CodexFileIndex> {
    // One accounting path for cold reads and every appended event. Resume only at
    // a complete line with an authoritative cumulative counter, never in a replay.
    let mut file = File::open(path).ok()?;
    let prior = previous.filter(|p| {
        p.accounting_version == CODEX_ACCOUNTING_VERSION
            && p.has_token_data
            && p.last_total_tokens > 0
            && p.length > 0
            && length > p.length
            && p.spend_scanned_length == Some(p.length)
            && p.daily_model_usage.is_some()
            && (historical_baseline_at.is_none() || p.baseline_tokens.is_some())
    });
    let mut start = 0;
    if let Some(p) = prior {
        file.seek(SeekFrom::Start(p.length as u64 - 1)).ok()?;
        let mut last = [0];
        file.read_exact(&mut last).ok()?;
        if last[0] == b'\n' {
            start = p.length;
        }
    }
    let prior = prior.filter(|_| start != 0);
    file.seek(SeekFrom::Start(start as u64)).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take((length - start) as u64));
    // Check fork/subagent metadata to prevent double-counting inherited parent tokens!
    let fork_meta = if prior.is_none() { read_codex_fork_meta(path) } else { None };
    let parent_inherited = fork_meta.as_ref().and_then(|(parent_id, forked_at)| {
        let (parent_path, _) = session_paths.get(&parent_id.to_ascii_lowercase())?;
        forked_at.and_then(|ts| read_parent_baseline_at(parent_path, ts))
    });

    let mut total_tokens = 0i64;
    let mut tokens_before_cutoff = 0i64;
    let mut last_total = parent_inherited.map(|x| x.0).unwrap_or(0);
    let mut input_tokens = 0i64;
    let mut cached_tokens = 0i64;
    let mut last_input = parent_inherited.map(|x| x.1).unwrap_or(0);
    let mut last_cached = parent_inherited.map(|x| x.2).unwrap_or(0);
    let mut last_cw = parent_inherited.map(|x| x.3).unwrap_or(0);
    let mut current_model: Option<String> = None;
    let mut current_tier = "standard".to_string();
    // Keyed by (day, model, pricing_tier, is_long_context) -> (in, cached, cw, out, unattr)
    let mut by_bucket: BTreeMap<(String, Option<String>, String, bool), (i64, i64, i64, i64, i64)> =
        BTreeMap::new();
    let mut by_day_totals: BTreeMap<String, (i64, i64, i64)> = BTreeMap::new(); // (tot, in, cached)
    let mut has_data = parent_inherited.is_some();
    let mut saw_any_token_event = false;
    let is_fork = fork_meta.is_some();
    let mut fork_replay_cleared = !is_fork;
    let mut replay = None;

    if let Some(p) = prior {
        has_data = true;
        saw_any_token_event = true;
        total_tokens = p.total_tokens;
        input_tokens = p.input_tokens.unwrap_or(0);
        cached_tokens = p.cached_input_tokens.unwrap_or(0);
        last_total = p.last_total_tokens;
        last_input = p.last_input_tokens.unwrap_or_default();
        last_cached = p.last_cached_input_tokens.unwrap_or_default();
        last_cw = p.spend_last_cache_write_input_tokens.unwrap_or_default();
        current_model = p.spend_current_model.clone();
        current_tier = p.spend_current_service_tier.clone().unwrap_or(current_tier);
        for b in p.daily_model_usage.iter().flatten() {
            let key = (b.local_date.clone(), b.model.clone(), b.pricing_tier.clone(), b.is_long_context);
            let row = by_bucket.entry(key).or_default();
            row.0 += b.input_tokens;
            row.1 += b.cached_input_tokens;
            row.2 += b.cache_write_input_tokens;
            row.3 += b.output_tokens;
            row.4 += b.unattributed_tokens;
            let dt = by_day_totals.entry(b.local_date.clone()).or_default();
            dt.0 += b.input_tokens + b.output_tokens + b.unattributed_tokens;
            dt.1 += b.input_tokens;
            dt.2 += b.cached_input_tokens;
        }
    }
    let mut records = HashMap::new();
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut scanned_end = start;
    let mut idx = 0usize;
    loop {
        let (n, ended_nl) = match read_bounded_line(
            &mut reader,
            &mut raw_buf,
            MAX_LEDGER_LINE_BYTES,
            IDLE_LEDGER_LINE_CAP,
        )
        .ok()?
        {
            BoundedLine::Eof => break,
            BoundedLine::Skipped { bytes_read, ended_nl } => {
                idx += 1;
                if ended_nl {
                    scanned_end += bytes_read as i64;
                    continue;
                }
                break;
            }
            BoundedLine::Line { bytes_read, ended_nl } => (bytes_read, ended_nl),
        };
        idx += 1;
        if ended_nl {
            scanned_end += n as i64;
        }
        let Ok(line) = std::str::from_utf8(&raw_buf) else {
            // Skip malformed UTF-8 or mid-character trailing partial line without aborting the file.
            continue;
        };
        if !ended_nl {
            if serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')).is_ok() {
                scanned_end += n as i64;
            } else {
                continue;
            }
        }
        if !line.contains("\"token_usage_record\"")
            && !line.contains("\"token_count\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"inter_agent_communication_metadata\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if rtype == "inter_agent_communication_metadata" {
            // Everything before this marker in a forked/subagent rollout is replayed parent history.
            records.clear();
            if is_fork && !fork_replay_cleared {
                if let Some((all, input, cached, cw)) = replay {
                    last_total = all;
                    last_input = input;
                    last_cached = cached;
                    last_cw = cw;
                    has_data = true;
                }
                total_tokens = 0;
                tokens_before_cutoff = 0;
                input_tokens = 0;
                cached_tokens = 0;
                by_bucket.clear();
                by_day_totals.clear();
                fork_replay_cleared = true;
            }
            continue;
        }
        let payload = v.get("payload").unwrap_or(&v);
        if rtype == "token_usage_record" && !saw_any_token_event {
            if let (Some(ts), Some(usage)) = (parse_ts(v.get("timestamp")), payload.get("usage")) {
                let id = payload["response_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("r:{s}"))
                    .unwrap_or_else(|| format!("line:{idx}"));
                let model = payload["model"].as_str().map(String::from).or_else(|| current_model.clone());
                let numbers = ["input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens"]
                    .map(|k| json_i64(usage, k).unwrap_or_default().max(0));
                records.insert(id, (ts, model, current_tier.clone(), numbers));
            }
            continue;
        }
        if rtype == "turn_context" {
            if let Some(m) = payload.get("model").and_then(|x| x.as_str()) {
                current_model = Some(m.to_string());
            }
            if let Some(tier) = payload
                .get("service_tier")
                .or_else(|| payload.get("serviceTier"))
                .and_then(|x| x.as_str())
            {
                current_tier = normalize_service_tier(Some(tier));
            }
            continue;
        }
        if rtype != "event_msg"
            || payload.get("type").and_then(|x| x.as_str()) != Some("token_count")
        {
            continue;
        }
        let Some(info) = payload.get("info") else { continue };
        let Some(tot) = info.get("total_token_usage") else { continue };
        let Some(t_all) = json_i64(tot, "total_tokens") else { continue };
        let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
        let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
        let t_cw = json_i64(tot, "cache_write_input_tokens")
            .or_else(|| json_i64(tot, "cache_creation_input_tokens"))
            .unwrap_or(0);
        let last = info.get("last_token_usage");
        let last_turn_in = last
            .and_then(|l| json_i64(l, "input_tokens"))
            .unwrap_or(0);

        // If forked against a known parent baseline, skip replayed events at/below parent total.
        if !fork_replay_cleared {
            replay = Some((t_all, t_in, t_cached, t_cw));
        }
        if let Some((p_all, _, _, _)) = parent_inherited.filter(|_| !fork_replay_cleared) {
            if t_all <= p_all {
                saw_any_token_event = true;
                last_total = last_total.max(t_all);
                last_input = last_input.max(t_in);
                last_cached = last_cached.max(t_cached);
                last_cw = last_cw.max(t_cw);
                continue;
            }
        }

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
            last.and_then(|l| json_i64(l, "cached_input_tokens"))
                .unwrap_or(t_cached)
        };
        let delta_cw = if has_data && t_cw >= last_cw {
            t_cw - last_cw
        } else {
            last.and_then(|l| {
                json_i64(l, "cache_write_input_tokens")
                    .or_else(|| json_i64(l, "cache_creation_input_tokens"))
            })
            .unwrap_or(t_cw)
        };
        let delta_out = delta_all.saturating_sub(delta_in).max(0);
        let is_lc = last_turn_in > 272_000;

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
                let dt = by_day_totals.entry(day.clone()).or_default();
                dt.0 = dt.0.saturating_add(delta_all);
                dt.1 = dt.1.saturating_add(delta_in);
                dt.2 = dt.2.saturating_add(delta_cached);

                let b = by_bucket
                    .entry((day, current_model.clone(), current_tier.clone(), is_lc))
                    .or_default();
                b.0 = b.0.saturating_add(delta_in);
                b.1 = b.1.saturating_add(delta_cached);
                b.2 = b.2.saturating_add(delta_cw);
                b.3 = b.3.saturating_add(delta_out);
            }
        }
        has_data = true;
        saw_any_token_event = true;
        last_total = t_all;
        last_input = t_in;
        last_cached = t_cached;
        last_cw = t_cw;
    }

    if is_fork && !fork_replay_cleared && parent_inherited.is_none() {
        return None;
    }
    // Records are a fallback for rollouts without cumulative counts. A later
    // counter replaces the fallback by replaying that file from the beginning.
    if !saw_any_token_event && !is_fork {
        for (ts, model, tier, [input, cache, write, output]) in records.into_values() {
            let total = input.saturating_add(output);
            if total == 0 {
                continue;
            }
            saw_any_token_event = true;
            total_tokens = total_tokens.saturating_add(total);
            input_tokens = input_tokens.saturating_add(input);
            cached_tokens = cached_tokens.saturating_add(cache);
            if historical_baseline_at.is_some_and(|cut| ts <= cut) {
                tokens_before_cutoff += total;
            }
            let day = ts.with_timezone(&Local).date_naive().to_string();
            let dt = by_day_totals.entry(day.clone()).or_default();
            dt.0 += total;
            dt.1 += input;
            dt.2 += cache;
            let row = by_bucket.entry((day, model, tier, input > 272_000)).or_default();
            row.0 += input;
            row.1 += cache;
            row.2 += write;
            row.3 += output;
        }
    }
    if !saw_any_token_event && previous.is_some_and(|p| p.has_token_data) {
        return None;
    }
    let latest_local_date = by_day_totals.keys().next_back().cloned();
    let latest_day = latest_local_date
        .as_ref()
        .and_then(|k| by_day_totals.get(k))
        .copied()
        .unwrap_or_default();

    let daily_model_usage: Vec<CodexDailyModelUsage> = by_bucket
        .into_iter()
        .map(|((day, model, tier, is_lc), (i, c, cw, o, u))| CodexDailyModelUsage {
            local_date: day,
            model,
            pricing_tier: tier,
            is_long_context: is_lc,
            input_tokens: i,
            cached_input_tokens: c,
            output_tokens: o,
            unattributed_tokens: u,
            cache_write_input_tokens: cw,
        })
        .collect();

    // Preserve baselineTokens from previous index entry; recompute on accounting-version
    // upgrade full rescans so v1->v2 fork deduplication does not swallow new post-cutoff tokens.
    // When a historical baseline total exists without a cutoff timestamp, new files start at 0.
    let upgrading_from_old_version =
        prior.is_none() && previous.is_some_and(|p| p.accounting_version != CODEX_ACCOUNTING_VERSION);
    let baseline_tokens = if upgrading_from_old_version && historical_baseline_at.is_some() {
        Some(tokens_before_cutoff)
    } else {
        previous
            .and_then(|p| p.baseline_tokens)
            .or_else(|| historical_baseline_at.map(|_| tokens_before_cutoff))
            .or_else(|| (has_historical_baseline && previous.is_none()).then_some(0))
    };

    Some(CodexFileIndex {
        key: key.to_string(),
        length: scanned_end,
        last_write_time_utc_ticks: ticks,
        has_token_data: saw_any_token_event,
        total_tokens,
        last_total_tokens: last_total,
        latest_local_date,
        latest_day_tokens: latest_day.0,
        input_tokens: saw_any_token_event.then_some(input_tokens),
        cached_input_tokens: saw_any_token_event.then_some(cached_tokens),
        last_input_tokens: saw_any_token_event.then_some(last_input),
        last_cached_input_tokens: saw_any_token_event.then_some(last_cached),
        latest_day_input_tokens: saw_any_token_event.then_some(latest_day.1),
        latest_day_cached_input_tokens: saw_any_token_event.then_some(latest_day.2),
        accounting_version: CODEX_ACCOUNTING_VERSION,
        legacy_lifetime_only: None,
        daily_model_usage: Some(daily_model_usage),
        baseline_tokens,
        spend_accounting_version: previous.and_then(|p| p.spend_accounting_version).or(Some(2)),
        spend_current_model: current_model.or_else(|| previous.and_then(|p| p.spend_current_model.clone())),
        spend_current_service_tier: Some(current_tier),
        spend_last_cache_write_input_tokens: Some(last_cw),
        spend_last_cached_input_tokens: saw_any_token_event.then_some(last_cached),
        spend_last_input_tokens: saw_any_token_event.then_some(last_input),
        spend_last_output_tokens: previous.and_then(|p| p.spend_last_output_tokens),
        spend_last_total_tokens: saw_any_token_event.then_some(last_total),
        spend_scanned_length: Some(scanned_end),
    })
}

type ExternalParsedLedger =
    (BTreeMap<String, i64>, BTreeMap<String, ExternalDayCache>, Vec<ExternalDailyModelUsage>);

#[derive(Default)]
struct UsageJournal {
    length: u64,
    aliases: HashMap<String, String>,
    entries: HashMap<String, (String, Option<String>, [i64; 4])>,
}
impl UsageJournal {
    fn read(&mut self, path: &Path, agy: bool, length: u64) -> Option<ExternalParsedLedger> {
        let mut file = File::open(path).ok()?;
        if self.length > 0 {
            let can_append = if length > self.length {
                file.seek(SeekFrom::Start(self.length - 1)).ok()?;
                let mut b = [0];
                file.read_exact(&mut b).ok()?;
                b[0] == b'\n'
            } else {
                false
            };
            if !can_append {
                *self = Self::default();
                file.rewind().ok()?;
            }
        }
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(length - self.length));
        let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut saw_partial_trailing = false;
        loop {
            let pos = self.length;
            let (size, ended_nl) = match read_bounded_line(
                &mut reader,
                &mut raw_buf,
                MAX_LEDGER_LINE_BYTES,
                IDLE_LEDGER_LINE_CAP,
            )
            .ok()?
            {
                BoundedLine::Eof => break,
                BoundedLine::Skipped { bytes_read, ended_nl } => {
                    if ended_nl {
                        self.length += bytes_read as u64;
                        continue;
                    }
                    saw_partial_trailing = true;
                    break;
                }
                BoundedLine::Line { bytes_read, ended_nl } => (bytes_read, ended_nl),
            };
            if !ended_nl {
                let Ok(line) = std::str::from_utf8(&raw_buf) else {
                    saw_partial_trailing = true;
                    break;
                };
                if serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')).is_err() {
                    saw_partial_trailing = true;
                    break;
                }
            }
            self.length += size as u64;
            let Ok(line) = std::str::from_utf8(&raw_buf) else {
                continue;
            };
            if !line.contains(if agy { "PLANNER_RESPONSE" } else { "\"usage\"" }) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else { continue };
            let anon = || format!("line:{pos}");
            let (key, msg, ts, values) = if agy {
                if v["type"] != "PLANNER_RESPONSE" {
                    continue;
                }
                (
                    json_i64(&v, "step_index").map(|id| format!("step:{id}")).unwrap_or_else(anon),
                    &v,
                    v.get("created_at"),
                    ["input_tokens", "cache_creation_tokens", "cache_read_tokens", "output_tokens"]
                        .map(|k| json_i64(&v, k).unwrap_or_default()),
                )
            } else {
                if v["type"] != "assistant" {
                    continue;
                }
                let msg = &v["message"];
                let Some(usage) = msg.get("usage") else { continue };
                let mid = crate::scanner::non_empty_str(msg, "id");
                let rid = crate::scanner::non_empty_str(&v, "requestId");
                let prior = rid.and_then(|r| self.aliases.get(r)).cloned();
                let key = mid.or(prior.as_deref()).or(rid).map(String::from).unwrap_or_else(anon);
                if let Some(r) = rid {
                    self.aliases.insert(r.into(), key.clone());
                }
                if let Some(old) = prior.filter(|p| p != &key) {
                    if let Some(row) = self.entries.remove(&old) {
                        let to = self.entries.entry(key.clone()).or_insert_with(|| row.clone());
                        merge_counters(&mut to.2, row.2);
                    }
                }
                (key, msg, v.get("timestamp"), crate::scanner::claude_usage(usage))
            };
            let model = crate::scanner::non_empty_str(msg, "model");
            if model.is_some_and(|s| s.eq_ignore_ascii_case("<synthetic>")) || values.iter().all(|x| *x <= 0) {
                continue;
            }
            let entry = self.entries.entry(key).or_insert_with(|| {
                (parse_ts(ts).unwrap_or_else(Utc::now).with_timezone(&Local).date_naive().to_string(), None, [0; 4])
            });
            if let Some(m) = model {
                entry.1 = Some(m.into());
            }
            if agy {
                entry.2 = values.map(|n| n.max(0));
            } else {
                merge_counters(&mut entry.2, values);
            }
        }
        if self.length != length && !saw_partial_trailing {
            return None;
        }
        Some(self.totals())
    }
    fn totals(&self) -> ExternalParsedLedger {
        let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
        let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();
        let mut by_bucket: BTreeMap<(String, Option<String>, bool), (i64, i64, i64, i64)> = BTreeMap::new();
        for (day, model, [raw_in, cc, cr, out]) in self.entries.values().cloned() {
            let tot_in = raw_in.saturating_add(cc).saturating_add(cr);
            let tot = tot_in.saturating_add(out);
            let is_lc = tot_in > 200_000;
            *by_day.entry(day.clone()).or_default() += tot;
            if tot_in > 0 {
                let c = by_cache.entry(day.clone()).or_default();
                c.input = c.input.saturating_add(tot_in);
                c.cached_read = c.cached_read.saturating_add(cr);
                c.cache_write = c.cache_write.saturating_add(cc);
            }
            let b = by_bucket.entry((day, model, is_lc)).or_default();
            b.0 = b.0.saturating_add(tot_in);
            b.1 = b.1.saturating_add(cr);
            b.2 = b.2.saturating_add(cc);
            b.3 = b.3.saturating_add(out);
        }
        let by_model = by_bucket
            .into_iter()
            .map(|((local_date, model, is_long_context), (i, cr, cc, o))| ExternalDailyModelUsage {
                local_date,
                model,
                is_long_context,
                input_tokens: i,
                cached_input_tokens: cr,
                cache_write_input_tokens: cc,
                output_tokens: o,
                direct_usd: None,
            })
            .collect();
        (by_day, by_cache, by_model)
    }
}
fn merge_counters(prev: &mut [i64; 4], next: [i64; 4]) {
    for (p, n) in prev.iter_mut().zip(next) {
        *p = (*p).max(n);
    }
}

fn parse_grok_usage_ledger(path: &Path, fallback_dt: DateTime<Utc>) -> Option<ExternalParsedLedger> {
    let raw = read_to_string_bounded(path, 16 * 1024 * 1024).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    if let Some(turns) = v.get("turns").and_then(Value::as_array) {
        return grok_totals(turns.iter().map(|v| (v, None)), fallback_dt);
    }
    grok_totals(std::iter::once((v.get("session").unwrap_or(&v), None)), fallback_dt)
}

fn grok_totals<'a>(
    records: impl Iterator<Item = (&'a Value, Option<DateTime<Utc>>)>,
    fallback_dt: DateTime<Utc>,
) -> Option<ExternalParsedLedger> {
    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();
    // (day, model) -> (in, cr, cc, out, direct_usd_sum, has_direct_usd)
    let mut by_bucket: BTreeMap<(String, Option<String>), (i64, i64, i64, i64, f64, bool)> =
        BTreeMap::new();

    let mut add_node = |node: &Value, stamp: Option<DateTime<Utc>>| {
        let inp = json_i64(node, "inputTokens").unwrap_or(0);
        let cr = json_i64(node, "cachedReadTokens").unwrap_or(0);
        let cc = json_i64(node, "cacheCreationTokens").unwrap_or(0);
        let out = json_i64(node, "outputTokens").unwrap_or(0);
        let tot = json_i64(node, "totalTokens")
            .unwrap_or_else(|| inp.saturating_add(out))
            .max(inp.saturating_add(out));
        if tot <= 0 {
            return;
        }
        let eff_out = tot.saturating_sub(inp).max(out);
        let model = node
            .get("primaryModelId")
            .or_else(|| node.get("model"))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                node.get("modelUsage")
                    .and_then(|m| m.as_object())
                    .and_then(|o| o.keys().next().cloned())
            });
        let ticks_usd = json_i64(node, "costUsdTicks")
            .filter(|&t| t > 0)
            .map(|t| (t as f64) / 10_000_000_000.0);
        let day = parse_ts(node.get("endedAt"))
            .or_else(|| parse_ts(node.get("startedAt")))
            .or(stamp)
            .unwrap_or(fallback_dt)
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string();
        *by_day.entry(day.clone()).or_default() += tot;
        if inp > 0 {
            let c = by_cache.entry(day.clone()).or_default();
            c.input = c.input.saturating_add(inp);
            c.cached_read = c.cached_read.saturating_add(cr);
            c.cache_write = c.cache_write.saturating_add(cc);
        }
        let b = by_bucket.entry((day, model)).or_default();
        b.0 = b.0.saturating_add(inp);
        b.1 = b.1.saturating_add(cr);
        b.2 = b.2.saturating_add(cc);
        b.3 = b.3.saturating_add(eff_out);
        if let Some(u) = ticks_usd {
            b.4 += u;
            b.5 = true;
        }
    };

    for (node, stamp) in records {
        add_node(node, stamp);
    }
    let by_model = by_bucket
        .into_iter()
        .map(|((local_date, model), (i, cr, cc, o, usd, has_usd))| ExternalDailyModelUsage {
            local_date,
            model,
            is_long_context: false,
            input_tokens: i,
            cached_input_tokens: cr,
            cache_write_input_tokens: cc,
            output_tokens: o,
            direct_usd: has_usd.then_some(usd),
        })
        .collect();
    Some((by_day, by_cache, by_model))
}

fn parse_grok_updates_ledger(
    path: &Path,
    fallback_dt: DateTime<Utc>,
) -> Option<ExternalParsedLedger> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut records = HashMap::new();
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut idx = 0usize;
    loop {
        match read_bounded_line(
            &mut reader,
            &mut raw_buf,
            MAX_LEDGER_LINE_BYTES,
            IDLE_LEDGER_LINE_CAP,
        )
        .ok()?
        {
            BoundedLine::Eof => break,
            BoundedLine::Skipped { .. } => {
                idx += 1;
                continue;
            }
            BoundedLine::Line { .. } => {}
        }
        let line_idx = idx;
        idx += 1;
        let Ok(line) = std::str::from_utf8(&raw_buf) else { continue };
        if !line.contains("Tokens") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else { continue };
        let update = v.pointer("/params/update").unwrap_or(&v);
        let node = update.get("usage").unwrap_or(update);
        if node.get("totalTokens").is_none()
            && node.get("outputTokens").is_none()
            && node.get("inputTokens").is_none()
        {
            continue;
        }
        let key = crate::scanner::non_empty_str(update, "responseId")
            .map(|x| format!("r:{x}"))
            .or_else(|| json_i64(update, "turnNumber").map(|x| format!("t:{x}")))
            .unwrap_or_else(|| format!("line:{line_idx}"));
        records.insert(key, (node.clone(), parse_ts(v.get("timestamp"))));
    }
    grok_totals(records.values().map(|(v, ts)| (v, *ts)), fallback_dt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_official_pricing_supports_long_context_cache_write_tiers_and_unpriced_spark() {
        // gpt-6.3-astra standard: $10 in / $1 cached / $12.50 cw / $50 out
        let std_cost = estimate_usage_usd(
            Some("gpt-6.3-astra"),
            "standard",
            false,
            2_000_000,
            1_000_000,
            200_000,
            100_000,
            None,
        )
        .unwrap();
        // uncached=800k ($8) + cached=1M ($1) + cw=200k ($2.50) + out=100k ($5) = $16.50
        assert!((std_cost - 16.50).abs() < 1e-6, "got {std_cost}");

        // gpt-6.3-astra long-context (>272K): 2x input/cached/cw, 1.5x output
        let lc_cost = estimate_usage_usd(
            Some("gpt-6.3-astra"),
            "standard",
            true,
            2_000_000,
            1_000_000,
            200_000,
            100_000,
            None,
        )
        .unwrap();
        // uncached=800k ($16) + cached=1M ($2) + cw=200k ($5) + out=100k ($7.50) = $30.50
        assert!((lc_cost - 30.50).abs() < 1e-6, "got {lc_cost}");

        // ultrafast tier = 6x
        let ultra_cost = estimate_usage_usd(
            Some("gpt-6.2-sol"),
            "ultrafast",
            false,
            1_000_000,
            0,
            0,
            0,
            None,
        )
        .unwrap();
        assert!((ultra_cost - 12.0).abs() < 1e-6, "got {ultra_cost}");

        // spark is explicitly unpriced
        assert!(estimate_usage_usd(
            Some("gpt-5.3-codex-spark"),
            "standard",
            false,
            1_000_000,
            0,
            0,
            100_000,
            None
        )
        .is_none());

        // Grok direct_usd (costUsdTicks / 1e10) takes precedence over fallback model catalog
        let grok = estimate_usage_usd(
            Some("grok-4.7-build"),
            "standard",
            false,
            22_341,
            1_664,
            0,
            32_028,
            Some(0.234354),
        )
        .unwrap();
        assert!((grok - 0.234354).abs() < 1e-9);
    }

    #[test]
    fn build_summary_aggregates_per_agent_and_all_agent_grand_totals() {
        let today_str = Local::now().date_naive().format("%Y-%m-%d").to_string();
        let codex = CodexSummaryIndex {
            schema_version: CODEX_INDEX_SCHEMA,
            historical_baseline_tokens: None,
            files: {
                let mut files = CodexRollup::default();
                files.record(CodexSummaryFile {
                    has_token_data: true,
                    total_tokens: 1_100_000,
                    latest_local_date: Some(today_str.clone()),
                    latest_day_tokens: 1_100_000,
                    input_tokens: Some(1_000_000),
                    cached_input_tokens: Some(500_000),
                    accounting_version: CODEX_ACCOUNTING_VERSION,
                    legacy_lifetime_only: None,
                    baseline_tokens: None,
                    daily_model_usage: Some(vec![CodexDailyModelUsage {
                        local_date: today_str.clone(),
                        model: Some("gpt-6.3-astra".into()),
                        pricing_tier: "standard".into(),
                        is_long_context: false,
                        input_tokens: 1_000_000,
                        cached_input_tokens: 500_000,
                        output_tokens: 100_000,
                        unattributed_tokens: 0,
                        cache_write_input_tokens: 0,
                    }]),
                }, Local::now().date_naive());
                files
            },
        };
        let mut ext = ExternalProviderLedgerState::default();
        ext.files.insert(
            "agy-1".into(),
            ExternalFileEntry {
                provider: PROVIDER_AGY.into(),
                length: 100,
                last_write_utc_ticks: 1,
                by_day: [(today_str.clone(), 1_100_000)].into_iter().collect(),
                by_day_cache: Some(
                    [(
                        today_str.clone(),
                        ExternalDayCache {
                            input: 1_000_000,
                            cached_read: 500_000,
                            cache_write: 0,
                        },
                    )]
                    .into_iter()
                    .collect(),
                ),
                by_day_model: Some(vec![ExternalDailyModelUsage {
                    local_date: today_str.clone(),
                    model: Some("gemini-4-neon-xhigh".into()),
                    is_long_context: false,
                    input_tokens: 1_000_000,
                    cached_input_tokens: 500_000,
                    cache_write_input_tokens: 0,
                    output_tokens: 100_000,
                    direct_usd: None,
                }]),
            },
        );
        ext.files.insert(
            "claude-1".into(),
            ExternalFileEntry {
                provider: PROVIDER_CLAUDE.into(),
                length: 100,
                last_write_utc_ticks: 1,
                by_day: [(today_str.clone(), 500_000)].into_iter().collect(),
                by_day_cache: None,
                by_day_model: Some(vec![ExternalDailyModelUsage {
                    local_date: today_str.clone(),
                    model: Some("claude-fable-5".into()),
                    is_long_context: false,
                    input_tokens: 400_000,
                    cached_input_tokens: 0,
                    cache_write_input_tokens: 0,
                    output_tokens: 100_000,
                    direct_usd: None,
                }]),
            },
        );

        let sum = build_summary_from(Some(codex), Some(&ext));
        let grand = sum.period_totals.get("today").unwrap();
        let rows = sum.periods.get("today").unwrap();
        assert_eq!(grand.tokens, 2_700_000);
        // Codex: 500k*10 + 500k*1 + 100k*50 = $10.50; AGY: 500k*2 + 500k*0.2 + 100k*12 = $2.30; Total = $12.80
        let codex_row = rows.iter().find(|r| r.provider_id == PROVIDER_CODEX).unwrap();
        let agy_row = rows.iter().find(|r| r.provider_id == PROVIDER_AGY).unwrap();
        let claude_row = rows.iter().find(|r| r.provider_id == PROVIDER_CLAUDE).unwrap();
        assert!((codex_row.usd_estimate.unwrap() - 10.50).abs() < 1e-6);
        assert!(!codex_row.cost_partial);
        assert!((agy_row.usd_estimate.unwrap() - 2.30).abs() < 1e-6);
        assert!(claude_row.usd_estimate.is_none());
        assert!(claude_row.cost_partial);
        assert!((grand.usd_estimate.unwrap() - 12.80).abs() < 1e-6);
        assert!(grand.cost_partial, "unpriced claude-fable-5 should mark all-agent total partial");
        assert!((sum.today_usd_estimate.unwrap() - 12.80).abs() < 1e-6);
        assert!(sum.today_cost_partial);
    }

    #[test]
    fn claude_subagents_and_partial_utf8_trailing_lines_are_counted_cleanly() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-fix-{}", uuid::Uuid::new_v4()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("bridge").join("instances.json");

        let sub = paths
            .claude_dir
            .join("projects")
            .join("proj")
            .join("sess-1")
            .join("subagents")
            .join("agent-a.jsonl");
        fs::create_dir_all(sub.parent().unwrap()).unwrap();
        let now = Utc::now();
        let valid_line = serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "assistant",
            "message": {
                "id": "msg_sub_1",
                "model": "claude-sonnet-4",
                "usage": { "input_tokens": 1000, "output_tokens": 250 }
            }
        })
        .to_string();
        // Append a trailing line cut mid-UTF-8 (first 2 bytes of a 3-byte Chinese char)
        let mut bytes = format!("{valid_line}\n{{\"text\":\"").into_bytes();
        bytes.extend_from_slice(&"中文".as_bytes()[..2]);
        fs::write(&sub, &bytes).unwrap();

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        let sum = ledger.refresh(now);
        assert_eq!(sum.all_time_total, 1250);

        // Complete the trailing UTF-8 line and append a second message
        let valid_line2 = serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "assistant",
            "message": {
                "id": "msg_sub_2",
                "model": "claude-sonnet-4",
                "usage": { "input_tokens": 500, "output_tokens": 100 }
            }
        })
        .to_string();
        let bytes2 = format!("{valid_line}\n{{\"text\":\"中文\"}}\n{valid_line2}\n").into_bytes();
        fs::write(&sub, &bytes2).unwrap();
        let sum2 = ledger.refresh(now + Duration::seconds(2));
        assert_eq!(sum2.all_time_total, 1850);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn historical_baseline_without_timestamp_counts_new_codex_files() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-base-{}", uuid::Uuid::new_v4()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("bridge").join("instances.json");
        fs::create_dir_all(&paths.data_dir).unwrap();
        fs::write(
            paths.codex_ledger_path(),
            serde_json::json!({
                "schemaVersion": CODEX_INDEX_SCHEMA,
                "historicalBaselineTokens": 10000,
                "files": []
            })
            .to_string(),
        )
        .unwrap();
        let sess = paths.codex_home.join("sessions").join("rollout-new.jsonl");
        fs::create_dir_all(sess.parent().unwrap()).unwrap();
        let now = Utc::now();
        let line = serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": { "total_token_usage": { "total_tokens": 2500, "input_tokens": 2000, "output_tokens": 500 } }
            }
        })
        .to_string();
        fs::write(&sess, format!("{line}\n")).unwrap();

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        let sum = ledger.refresh(now);
        assert_eq!(sum.codex_total, 12500);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ledger_parsers_skip_overlong_lines_preserving_offsets_and_totals() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-overlong-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("missing.json");

        let now = Utc::now();
        let huge = "X".repeat(MAX_LEDGER_LINE_BYTES + 4096);

        // 1) Codex rollout with >4 MiB tool-output line between two token_count events
        let codex_file = paths.codex_home.join("sessions").join("rollout-overlong.jsonl");
        fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        let tc1 = serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": 1000, "input_tokens": 800, "output_tokens": 200 } } }
        });
        let tc2 = serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": 1700, "input_tokens": 1400, "output_tokens": 300 } } }
        });
        fs::write(&codex_file, format!("{tc1}\n{{\"output\":\"{huge}\"}}\n{tc2}\n")).unwrap();

        // 2) Fork meta > 256 KiB returns None safely without unbounded read
        let big_meta = root.join("big-meta.jsonl");
        fs::write(&big_meta, format!("{{\"type\":\"session_meta\",\"pad\":\"{}\"}}\n", "M".repeat(300 * 1024))).unwrap();
        assert!(read_codex_fork_meta(&big_meta).is_none());

        // 3) Parent baseline skips > 512 KiB line and still finds token_count after it
        let big_parent = root.join("big-parent.jsonl");
        fs::write(&big_parent, format!("{{\"pad\":\"{}\"}}\n{tc1}\n", "P".repeat(600 * 1024))).unwrap();
        assert_eq!(read_parent_baseline_at(&big_parent, now + Duration::seconds(1)), Some((1000, 800, 0, 0)));

        // 4) AGY transcript with > 4 MiB line between two steps
        let agy_file = paths
            .agy_dir
            .join("brain")
            .join("ov-1")
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(agy_file.parent().unwrap()).unwrap();
        let agy1 = serde_json::json!({"created_at": now.to_rfc3339(), "type": "PLANNER_RESPONSE", "step_index": 1, "input_tokens": 400, "output_tokens": 100});
        fs::write(&agy_file, format!("{{\"blob\":\"{huge}\"}}\n{agy1}\n")).unwrap();

        // 5) Grok updates.jsonl with > 4 MiB line before valid usage update
        let grok_file = paths.grok_dir.join("sessions").join("g-ov").join("updates.jsonl");
        fs::create_dir_all(grok_file.parent().unwrap()).unwrap();
        let g1 = serde_json::json!({"timestamp": now.to_rfc3339(), "params": {"update": {"responseId": "gr1", "usage": {"inputTokens": 200, "outputTokens": 100, "totalTokens": 300}}}});
        fs::write(&grok_file, format!("{{\"blob\":\"{huge}\"}}\n{g1}\n")).unwrap();

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        let sum = ledger.refresh(now);
        assert_eq!(sum.codex_total, 1700);
        assert_eq!(sum.all_time_total, 1700 + 500 + 300);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ledger_coalesces_active_disk_flushes_keeps_live_summary_and_flushes_on_drop() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-throttle-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("missing.json");

        let now = Utc::now();
        let codex_file = paths.codex_home.join("sessions").join("rollout-throttle.jsonl");
        fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        let mk_tc = |n: i64| {
            serde_json::json!({
                "timestamp": now.to_rfc3339(),
                "type": "event_msg",
                "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 100, "output_tokens": 100 } } }
            })
            .to_string()
        };

        {
            let mut ledger = UnifiedTokenLedger::new(paths.clone());
            // Tick 1 (cold): flushes immediately to disk
            let line1 = format!("{}\n", mk_tc(1000));
            fs::write(&codex_file, &line1).unwrap();
            let s1 = ledger.refresh(now);
            assert_eq!(s1.codex_total, 1000);
            let disk_after_1 = fs::read(&paths.codex_ledger_path()).unwrap();

            // Tick 2 (+30s, inside 5m throttle): live summary updates immediately WITHOUT rewriting disk JSON!
            let line2 = format!("{line1}{}\n", mk_tc(1800));
            fs::write(&codex_file, &line2).unwrap();
            let s2 = ledger.refresh(now + Duration::seconds(30));
            assert_eq!(s2.codex_total, 1800);
            let disk_after_2 = fs::read(&paths.codex_ledger_path()).unwrap();
            assert_eq!(disk_after_1, disk_after_2, "active update within 5m must coalesce disk writes");
            // Drop triggers automatic flush of pending 1800 total!
        }

        // Fresh cold ledger must observe persisted 1800 from Drop flush!
        let reloaded = UnifiedTokenLedger::new(paths.clone());
        assert_eq!(reloaded.summary().codex_total, 1800);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ledger_midnight_rollover_preserves_and_flushes_dirty_tokens_even_when_file_sig_unchanged() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-midnight-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("missing.json");

        let now = Utc::now();
        let codex_file = paths.codex_home.join("sessions").join("rollout-midnight.jsonl");
        fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        let mk_tc = |n: i64| {
            serde_json::json!({
                "timestamp": now.to_rfc3339(),
                "type": "event_msg",
                "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 100, "output_tokens": 100 } } }
            })
            .to_string()
        };

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        let line1 = format!("{}\n", mk_tc(1000));
        fs::write(&codex_file, &line1).unwrap();
        assert_eq!(ledger.refresh(now).codex_total, 1000);

        // Second write within 30s -> buffered in memory (`dirty_keys` non-empty, disk still 1000)
        let line2 = format!("{line1}{}\n", mk_tc(2200));
        fs::write(&codex_file, &line2).unwrap();
        assert_eq!(ledger.refresh(now + Duration::seconds(10)).codex_total, 2200);

        // Simulate midnight rollover with NO new file change and <60s since last_dirty_at:
        // overlay + summary_day reflect yesterday while Local::now() is today.
        let yesterday = Local::now().date_naive() - Duration::days(1);
        ledger.last_summary_day = Some(yesterday);
        if let Some(ov) = ledger.codex_overlay.as_mut() {
            ov.summary_day = yesterday;
        }
        // Hold a transient lock first to verify current_codex_summary never drops dirty tokens on failed flush
        {
            let _busy = FileLock::acquire(&paths.codex_ledger_path(), std::time::Duration::from_secs(1)).unwrap();
            let during_lock = ledger.current_codex_summary(Local::now().date_naive());
            let LedgerRead::Ok(idx) = during_lock else {
                panic!("dirty overlay must stay readable during transient lock");
            };
            assert_eq!(idx.files.all, 2200);
        }
        // Now refresh with unchanged file signature -> must flush dirty 2200 to disk AND preserve 2200 in summary!
        let after_midnight = ledger.refresh(now + Duration::seconds(20));
        assert_eq!(after_midnight.codex_total, 2200);
        assert!(
            ledger.codex_overlay.as_ref().is_some_and(|ov| ov.dirty_keys.is_empty()),
            "midnight rollover must flush dirty Codex overlay"
        );
        let cold = UnifiedTokenLedger::new(paths.clone());
        assert_eq!(cold.summary().codex_total, 2200);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unchanged_no_token_cold_codex_file_does_not_bypass_coalescing_and_rescans_on_append() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-notok-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("missing.json");

        let now = Utc::now();
        let sessions = paths.codex_home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();

        let mk_tc = |n: i64| {
            serde_json::json!({
                "timestamp": now.to_rfc3339(),
                "type": "event_msg",
                "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 50, "output_tokens": 50 } } }
            })
            .to_string()
        };

        // 1) A no-token Codex rollout (`has_token_data == false`) plus an active rollout.
        let empty_rollout = sessions.join("rollout-2026-12-25T00-00-00-notok.jsonl");
        let empty_line = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n";
        fs::write(&empty_rollout, empty_line).unwrap();
        let active_rollout = sessions.join("rollout-2026-12-29T00-00-00-active.jsonl");
        let active_1 = format!("{}\n", mk_tc(1000));
        fs::write(&active_rollout, &active_1).unwrap();

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        assert_eq!(ledger.refresh(now).codex_total, 1000);

        // Move the no-token entry into `cold_meta` (simulating >32 newer active sessions).
        let empty_key = sha256_hex(b"rollout-2026-12-25T00-00-00-notok.jsonl");
        if let Some(ov) = ledger.codex_overlay.as_mut()
            && let Some(row) = ov.hot_files.remove(&empty_key)
        {
            assert!(!row.has_token_data);
            ov.cold_meta.insert(
                empty_key.clone(),
                CodexColdMeta {
                    length: row.length,
                    ticks: row.last_write_time_utc_ticks,
                    schema_current: true,
                    has_token_data: false,
                },
            );
        }

        // 2) Active session grows within 5m: unchanged cold `has_token_data == false` file MUST NOT
        //    bust `can_fast_update` or trigger a disk rewrite!
        let disk_before = fs::read(&paths.codex_ledger_path()).unwrap();
        let active_2 = format!("{active_1}{}\n", mk_tc(1750));
        fs::write(&active_rollout, &active_2).unwrap();
        assert_eq!(ledger.refresh(now + Duration::seconds(30)).codex_total, 1750);
        let disk_after = fs::read(&paths.codex_ledger_path()).unwrap();
        assert_eq!(
            disk_before, disk_after,
            "unchanged cold has_token_data=false file must not bypass 5m disk write coalescing"
        );

        // 3) When the cold no-token file later appends a real token_count event, it MUST wake up,
        //    rescan from byte 0, and count its tokens accurately.
        let populated = format!("{empty_line}{}\n", mk_tc(600));
        fs::write(&empty_rollout, &populated).unwrap();
        assert_eq!(ledger.refresh(now + Duration::seconds(60)).codex_total, 2350);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn external_ledger_coalesces_with_cold_grok_shadowed_and_empty_entries() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-ext-grok-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("missing.json");

        let now = Utc::now();
        // 1) Grok dir with BOTH authoritative usage.json and shadowed updates.jsonl
        let grok_both_dir = paths.grok_dir.join("sessions").join("both");
        fs::create_dir_all(&grok_both_dir).unwrap();
        let usage_p = grok_both_dir.join("usage.json");
        let updates_shadowed_p = grok_both_dir.join("updates.jsonl");
        fs::write(
            &usage_p,
            serde_json::json!({
                "totalTokens": 500,
                "promptTokens": 400,
                "completionTokens": 100
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            &updates_shadowed_p,
            format!(
                "{}\n",
                serde_json::json!({
                    "timestamp": now.to_rfc3339(),
                    "params": {"update": {"responseId": "r1", "usage": {"inputTokens": 400, "outputTokens": 100, "totalTokens": 500}}}
                })
            ),
        )
        .unwrap();

        // 2) Grok dir with an empty updates.jsonl (pre-existing empty ledger entry with has_by_day=false)
        let grok_empty_dir = paths.grok_dir.join("sessions").join("empty");
        fs::create_dir_all(&grok_empty_dir).unwrap();
        let empty_updates_p = grok_empty_dir.join("updates.jsonl");
        fs::write(&empty_updates_p, "{\"event\":\"noop\"}\n").unwrap();
        let empty_meta = fs::metadata(&empty_updates_p).unwrap();
        let empty_ticks = system_time_to_dotnet_ticks(empty_meta.modified().unwrap());

        // 3) Active AGY transcript
        let agy_p = paths
            .agy_dir
            .join("brain")
            .join("conv-1")
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(agy_p.parent().unwrap()).unwrap();
        let agy1 = serde_json::json!({
            "created_at": now.to_rfc3339(),
            "type": "PLANNER_RESPONSE",
            "step_index": 1,
            "input_tokens": 200,
            "output_tokens": 50
        })
        .to_string();
        fs::write(&agy_p, format!("{agy1}\n")).unwrap();

        // Seed external ledger with the empty updates.jsonl entry (mimicking legacy empty rows)
        fs::create_dir_all(paths.external_ledger_path().parent().unwrap()).unwrap();
        let mut seed = ExternalProviderLedgerState::default();
        seed.files.insert(
            empty_updates_p.to_string_lossy().to_string(),
            ExternalFileEntry {
                provider: PROVIDER_GROK.into(),
                length: empty_meta.len() as i64,
                last_write_utc_ticks: empty_ticks,
                by_day: BTreeMap::new(),
                by_day_cache: None,
                by_day_model: Some(Vec::new()),
            },
        );
        write_ledger(&paths.external_ledger_path(), &seed).unwrap();

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        let s1 = ledger.refresh(now);
        assert_eq!(s1.all_time_total, 500 + 250);

        // Move both Grok entries into `cold_meta` (simulating >HOT_LEDGER_SEED_LIMIT newer files).
        let usage_key = usage_p.to_string_lossy().to_string();
        let empty_key = empty_updates_p.to_string_lossy().to_string();
        if let Some(ov) = ledger.ext_overlay.as_mut() {
            for k in [&usage_key, &empty_key] {
                if let Some(entry) = ov.hot_files.remove(k) {
                    ov.cold_meta.insert(
                        k.clone(),
                        ExtColdMeta {
                            length: entry.length,
                            ticks: entry.last_write_utc_ticks,
                            has_by_day: !entry.by_day.is_empty(),
                            has_by_day_model: entry.by_day_model.is_some(),
                        },
                    );
                    ov.cold_rollup.record_entry(&entry);
                }
            }
        }

        // Tick 2 (+30s): AGY grows -> must update live summary WITHOUT rewriting external ledger JSON!
        let disk_before = fs::read(&paths.external_ledger_path()).unwrap();
        let agy2 = serde_json::json!({
            "created_at": now.to_rfc3339(),
            "type": "PLANNER_RESPONSE",
            "step_index": 2,
            "input_tokens": 300,
            "output_tokens": 100
        })
        .to_string();
        fs::write(&agy_p, format!("{agy1}\n{agy2}\n")).unwrap();
        let s2 = ledger.refresh(now + Duration::seconds(30));
        assert_eq!(s2.all_time_total, 500 + 250 + 400);
        let disk_after = fs::read(&paths.external_ledger_path()).unwrap();
        assert_eq!(
            disk_before, disk_after,
            "cold shadowed Grok updates.jsonl and unchanged empty Grok rows must not bust 5m coalescing"
        );

        // Tick 3 (+60s): when the cold empty Grok updates.jsonl later gets real tokens, it wakes up!
        fs::write(
            &empty_updates_p,
            format!(
                "{{\"event\":\"noop\"}}\n{}\n",
                serde_json::json!({
                    "timestamp": now.to_rfc3339(),
                    "params": {"update": {"responseId": "g2", "usage": {"inputTokens": 70, "outputTokens": 30, "totalTokens": 100}}}
                })
            ),
        )
        .unwrap();
        let s3 = ledger.refresh(now + Duration::seconds(60));
        assert_eq!(s3.all_time_total, 500 + 250 + 400 + 100);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn frozen_mtime_active_codex_file_stays_pinned_hot_after_promotion() {
        let root = std::env::temp_dir().join(format!("zgs-ledger-frozen-mt-{}", uuid::Uuid::new_v4().simple()));
        let mut paths = AppPaths::for_data_dir(root.join("data"));
        paths.cockpit_dir = root.join("cockpit");
        paths.codex_home = root.join("codex");
        paths.agy_dir = root.join("agy");
        paths.claude_dir = root.join("claude");
        paths.grok_dir = root.join("grok");
        paths.bridge_registry = root.join("missing.json");

        let now = Utc::now();
        let sessions = paths.codex_home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let mk_tc = |n: i64| {
            serde_json::json!({
                "timestamp": now.to_rfc3339(),
                "type": "event_msg",
                "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 50, "output_tokens": 50 } } }
            })
            .to_string()
        };

        // Create HOT_LEDGER_SEED_LIMIT + 8 idle files with current mtime, plus 1 older active file
        // whose mtime stays frozen in the past (simulating NTFS open-handle mtime freeze).
        let frozen_path = sessions.join("rollout-frozen-old.jsonl");
        let frozen_1 = format!("{}\n", mk_tc(1000));
        fs::write(&frozen_path, &frozen_1).unwrap();
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86400);
        File::options().write(true).open(&frozen_path).unwrap().set_modified(old_time).unwrap();

        for i in 0..(HOT_LEDGER_SEED_LIMIT + 8) {
            let p = sessions.join(format!("rollout-idle-{i:03}.jsonl"));
            fs::write(&p, format!("{}\n", mk_tc(100))).unwrap();
        }
        let idle_total = (HOT_LEDGER_SEED_LIMIT as i64 + 8) * 100;

        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        // Initial scan: all files updated -> seed picks newest; move frozen into cold_meta
        assert_eq!(ledger.refresh(now).codex_total, idle_total + 1000);
        let frozen_key = sha256_hex(b"rollout-frozen-old.jsonl");
        if let Some(ov) = ledger.codex_overlay.as_mut()
            && let Some(row) = ov.hot_files.remove(&frozen_key)
        {
            ov.cold_meta.insert(
                frozen_key.clone(),
                CodexColdMeta {
                    length: row.length,
                    ticks: row.last_write_time_utc_ticks,
                    schema_current: true,
                    has_token_data: row.has_token_data,
                },
            );
            ov.cold_rollup.record_index(&row, Local::now().date_naive());
        }

        // Tick 2 (+30s): frozen-mtime file grows while keeping its old mtime -> wakes up once
        // and MUST be pinned into hot_files!
        let frozen_2 = format!("{frozen_1}{}\n", mk_tc(1600));
        fs::write(&frozen_path, &frozen_2).unwrap();
        File::options().write(true).open(&frozen_path).unwrap().set_modified(old_time).unwrap();
        assert_eq!(ledger.refresh(now + Duration::seconds(30)).codex_total, idle_total + 1600);
        assert!(
            ledger.codex_overlay.as_ref().is_some_and(|ov| ov.hot_files.contains_key(&frozen_key)),
            "promoted frozen-mtime active file must stay pinned in hot_files"
        );

        // Tick 3 (+60s): frozen-mtime file grows again with frozen mtime -> MUST coalesce in RAM
        // with ZERO disk rewrite!
        let disk_before = fs::read(&paths.codex_ledger_path()).unwrap();
        let frozen_3 = format!("{frozen_2}{}\n", mk_tc(2400));
        fs::write(&frozen_path, &frozen_3).unwrap();
        File::options().write(true).open(&frozen_path).unwrap().set_modified(old_time).unwrap();
        assert_eq!(ledger.refresh(now + Duration::seconds(60)).codex_total, idle_total + 2400);
        let disk_after = fs::read(&paths.codex_ledger_path()).unwrap();
        assert_eq!(
            disk_before, disk_after,
            "subsequent writes to promoted frozen-mtime Codex file must coalesce in RAM"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
