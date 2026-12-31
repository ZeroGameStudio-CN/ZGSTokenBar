//! Synchronous local Codex JSONL telemetry for:
//! 1. Closed-bucket 100% quota capacity calibration (Tokens & exact API-equivalent USD independently)
//!    with 2-half (`5 <= d < 15`) and 3-segment (`d >= 15`) consistency checks, credits-overflow
//!    (`used_percent == 100`) exclusion, cross-device gap exclusion, and quantization bounds.
//! 2. Local-midnight per-account daily token attribution (`local-jsonl`) using unambiguous
//!    `(window_secs, resets_at ± 120s, plan)` matching and mixed-home guards.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::activity::jwt_openai_account_id;
use crate::ledger::{
    estimate_usage_usd, normalize_service_tier, read_codex_fork_meta, read_parent_baseline_at,
    session_id_from_filename,
};
use crate::paths::{
    AppPaths, FileLock, atomic_write_unlocked, codex_account_selector, normalize_cmp, sha256_hex,
    system_time_to_dotnet_ticks,
};
use crate::providers::QuotaCard;
use crate::providers::quota_tokens::{
    CodexQuotaTokenTracker, CurrentClosedBucketSnapshot, ModelCapacitySample,
    normalize_codex_plan, normalize_window_label,
};
use crate::providers::strategy::window_duration_ticks;
use crate::scanner::{collect_recent_jsonl, json_i64, parse_ts};

pub const CALIBRATION_CACHE_SCHEMA: i32 = 6;
pub const ACCOUNT_TODAY_SOURCE_LOCAL_JSONL: &str = "local-jsonl";
const CALIBRATION_WINDOW_DAYS: i64 = 21;
const FORK_PARENT_FALLBACK_WINDOW_DAYS: i64 = 90;
const COMPLETE_CYCLE_MARGIN_SECS: i64 = 86_400;
const RESET_TOLERANCE_SECS: i64 = 120;
/// Locked (`used_percent > 0`) OpenAI `resets_at` jitter is <= 3s in ~99% of events.
const TIGHT_RESET_TOLERANCE_SECS: i64 = 5;
/// Maximum positive header-latency drift (`resets_at = T_emit + stale reset_after_seconds`)
/// observed on slow turns / reconnects inside the same active cycle (empirically <= 15m).
const FORWARD_DRIFT_MAX_SECS: i64 = 1_200;
/// Maximum wall-clock gap between an opening/tail forward-drifted blip and its parent cycle.
const DRIFT_ADJACENT_GAP_SECS: i64 = 3_600;
/// Minimum separation from the runner-up card required to disambiguate a tight (`<= 5s`) reset
/// match purely by timestamp even across switched or mixed homes.
const DISAMBIGUATION_GAP_SECS: i64 = 30;
const PRELIMINARY_MIN_BUCKETS: usize = 5;
const PRELIMINARY_MIN_EFFECTIVE_SPAN: usize = 4;
const FORMAL_MIN_BUCKETS: usize = 15;
const FORMAL_MIN_EFFECTIVE_SPAN: usize = 10;
const MULTI_DEVICE_CHECK_MIN_BUCKETS: usize = 10;
const MULTI_DEVICE_COVERAGE_THRESHOLD: f64 = 0.80;
const CACHE_FLUSH_THROTTLE_SECS: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CalibrationCacheDoc {
    schema_version: i32,
    #[serde(default)]
    files: BTreeMap<String, CalibrationFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct DailyAnchor {
    #[serde(rename = "w")]
    window_secs: i64,
    #[serde(rename = "r")]
    resets_at_epoch: i64,
    #[serde(rename = "p", default, skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
}

impl DailyAnchor {
    fn matches(&self, other: &Self) -> bool {
        self.window_secs == other.window_secs
            && (self.resets_at_epoch - other.resets_at_epoch).abs() <= TIGHT_RESET_TOLERANCE_SECS
            && plans_compatible(self.plan.as_deref(), other.plan.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyAttributedRow {
    #[serde(rename = "d")]
    local_date: String,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    anchor: Option<DailyAnchor>,
    #[serde(rename = "t")]
    tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PctBucket {
    #[serde(rename = "p")]
    pub pct: u8,
    #[serde(rename = "t")]
    pub tokens: i64,
    #[serde(rename = "u", default, skip_serializing_if = "is_zero_f64")]
    pub priced_usd: f64,
    #[serde(rename = "n", default, skip_serializing_if = "is_zero_i64")]
    pub unpriced_tokens: i64,
    /// Normalized `model` (or `model@tier` for non-standard tier) iff every positive-token event
    /// in this 1% bucket used that single model+tier; `None` if unknown or mixed (`mixed_models`).
    #[serde(rename = "m", default, skip_serializing_if = "Option::is_none")]
    pub model_key: Option<String>,
    /// `true` once two distinct `(model, tier)` pairs or an unknown model contributed to this bucket.
    #[serde(rename = "mx", default, skip_serializing_if = "is_false")]
    pub mixed_models: bool,
}

impl PctBucket {
    fn merge_model(&mut self, prior_tokens: i64, incoming_model: Option<&str>, incoming_mixed: bool) {
        if self.mixed_models || incoming_mixed {
            self.mixed_models = true;
            self.model_key = None;
            return;
        }
        match (self.model_key.as_deref(), incoming_model) {
            (None, Some(m)) if prior_tokens == 0 => {
                self.model_key = Some(m.to_string());
            }
            (Some(a), Some(b)) if a == b => {}
            _ => {
                self.mixed_models = true;
                self.model_key = None;
            }
        }
    }

    fn merge_bucket(&mut self, other: &PctBucket) {
        let prior = self.tokens;
        self.tokens = self.tokens.saturating_add(other.tokens);
        self.priced_usd += other.priced_usd;
        self.unpriced_tokens = self.unpriced_tokens.saturating_add(other.unpriced_tokens);
        self.merge_model(prior, other.model_key.as_deref(), other.mixed_models);
    }
}

pub fn normalize_bucket_model_key(model: Option<&str>, tier: &str) -> Option<String> {
    let raw = model?.trim();
    if raw.is_empty() {
        return None;
    }
    let stripped = raw.rsplit('/').next().unwrap_or(raw).trim();
    if stripped.is_empty() {
        return None;
    }
    let m = stripped.to_ascii_lowercase();
    let t = tier.trim().to_ascii_lowercase();
    if !t.is_empty() && t != "standard" {
        Some(format!("{m}@{t}"))
    } else {
        Some(m)
    }
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileWindowCycle {
    #[serde(rename = "w")]
    window_secs: i64,
    #[serde(rename = "r")]
    resets_at_epoch: i64,
    #[serde(rename = "p", default, skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    #[serde(rename = "ml", default)]
    seen_mask_lo: u64,
    #[serde(rename = "mh", default)]
    seen_mask_hi: u64,
    #[serde(rename = "mx", default)]
    max_seen_pct: u8,
    #[serde(rename = "ft", default)]
    first_ts: i64,
    #[serde(rename = "lt", default)]
    last_ts: i64,
    #[serde(rename = "b", default, skip_serializing_if = "Vec::is_empty")]
    buckets: Vec<PctBucket>,
}

impl FileWindowCycle {
    fn seen_mask(&self) -> u128 {
        (self.seen_mask_lo as u128) | ((self.seen_mask_hi as u128) << 64)
    }

    fn min_seen_pct(&self) -> Option<u8> {
        let m = self.seen_mask();
        (m != 0).then(|| m.trailing_zeros() as u8)
    }

    fn seen_pct_count(&self) -> u32 {
        self.seen_mask().count_ones()
    }

    fn effective_max_seen_pct(&self) -> u8 {
        if self.max_seen_pct > 0 {
            return self.max_seen_pct;
        }
        let m = self.seen_mask();
        if m == 0 {
            0
        } else {
            (127 - m.leading_zeros()) as u8
        }
    }

    fn record_ts(&mut self, ts_epoch: i64) {
        if ts_epoch <= 0 {
            return;
        }
        if self.first_ts <= 0 || ts_epoch < self.first_ts {
            self.first_ts = ts_epoch;
        }
        if ts_epoch > self.last_ts {
            self.last_ts = ts_epoch;
        }
    }

    fn merge_from(&mut self, other: &FileWindowCycle) {
        self.seen_mask_lo |= other.seen_mask_lo;
        self.seen_mask_hi |= other.seen_mask_hi;
        self.max_seen_pct = self
            .effective_max_seen_pct()
            .max(other.effective_max_seen_pct());
        if self.plan.is_none() && other.plan.is_some() {
            self.plan = other.plan.clone();
        }
        self.record_ts(other.first_ts);
        self.record_ts(other.last_ts);
        for b in &other.buckets {
            if b.tokens <= 0 || b.pct > 100 {
                continue;
            }
            match self.buckets.iter_mut().find(|x| x.pct == b.pct) {
                Some(existing) => existing.merge_bucket(b),
                None => self.buckets.push(b.clone()),
            }
        }
    }

    fn mark_seen(&mut self, pct: u8) {
        if pct < 64 {
            self.seen_mask_lo |= 1u64 << pct;
        } else if pct <= 100 {
            self.seen_mask_hi |= 1u64 << (pct - 64);
        }
        if pct <= 100 {
            self.max_seen_pct = self.effective_max_seen_pct().max(pct);
        }
    }

    fn add_delta(&mut self, pct: u8, tokens: i64, priced_usd: Option<f64>, model_key: Option<&str>) {
        if tokens <= 0 || pct > 100 {
            return;
        }
        let idx = match self.buckets.iter().position(|b| b.pct == pct) {
            Some(i) => i,
            None => {
                self.buckets.push(PctBucket {
                    pct,
                    tokens: 0,
                    priced_usd: 0.0,
                    unpriced_tokens: 0,
                    model_key: None,
                    mixed_models: false,
                });
                self.buckets.len() - 1
            }
        };
        let slot = &mut self.buckets[idx];
        let prior_tokens = slot.tokens;
        slot.tokens = slot.tokens.saturating_add(tokens);
        match priced_usd.filter(|v| v.is_finite() && *v >= 0.0) {
            Some(usd) => slot.priced_usd += usd,
            None => slot.unpriced_tokens = slot.unpriced_tokens.saturating_add(tokens),
        }
        slot.merge_model(prior_tokens, model_key, model_key.is_none());
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CalibrationFileEntry {
    #[serde(rename = "len")]
    length: i64,
    #[serde(rename = "wt")]
    last_write_utc_ticks: i64,
    #[serde(rename = "hh")]
    home_hash: String,
    #[serde(rename = "sl")]
    scanned_length: i64,
    #[serde(rename = "fk", default)]
    is_fork: bool,
    #[serde(rename = "fc", default)]
    fork_replay_cleared: bool,
    #[serde(rename = "ic", default, skip_serializing_if = "is_false")]
    inter_agent_cleared: bool,
    #[serde(rename = "hd", default)]
    has_data: bool,
    #[serde(rename = "st", default)]
    saw_token_event: bool,
    #[serde(rename = "lt", default)]
    last_total: i64,
    #[serde(rename = "li", default)]
    last_input: i64,
    #[serde(rename = "lc", default)]
    last_cached: i64,
    #[serde(rename = "lw", default)]
    last_cw: i64,
    #[serde(rename = "cm", default, skip_serializing_if = "Option::is_none")]
    current_model: Option<String>,
    #[serde(rename = "ct", default, skip_serializing_if = "String::is_empty")]
    current_tier: String,
    #[serde(rename = "la", default, skip_serializing_if = "Option::is_none")]
    last_main_anchor: Option<DailyAnchor>,
    #[serde(rename = "dr", default, skip_serializing_if = "Vec::is_empty")]
    daily_rows: Vec<DailyAttributedRow>,
    #[serde(rename = "wc", default, skip_serializing_if = "Vec::is_empty")]
    window_cycles: Vec<FileWindowCycle>,
}

/// Pure single-model closed-bucket evaluation output within a cycle.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelBucketEval {
    pub model: String,
    pub closed_span_percent: i32,
    pub current_capacity_tokens: Option<i64>,
    pub current_capacity_usd: Option<f64>,
    pub preliminary: bool,
    pub archivable: bool,
}

/// Pure evaluation output from closed interior buckets (`1..=99`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedBucketEval {
    pub closed_span_percent: i32,
    pub closed_runs: i32,
    pub closed_tokens: i64,
    pub observed_tokens: i64,
    pub covers_cycle_start: bool,
    pub current_capacity_tokens: Option<i64>,
    pub current_capacity_usd: Option<f64>,
    pub capacity_tokens_min: Option<i64>,
    pub capacity_tokens_max: Option<i64>,
    pub capacity_usd_min: Option<f64>,
    pub capacity_usd_max: Option<f64>,
    pub preliminary: bool,
    pub archivable: bool,
    pub by_model: Vec<ModelBucketEval>,
}

struct SubsetEval {
    runs: usize,
    sum_tokens: i64,
    capacity_tokens: Option<i64>,
    capacity_tokens_min: Option<i64>,
    capacity_tokens_max: Option<i64>,
    capacity_usd: Option<f64>,
    capacity_usd_min: Option<f64>,
    capacity_usd_max: Option<f64>,
    preliminary: bool,
    archivable: bool,
}

fn evaluate_bucket_subset(closed: &[u8], by_pct: &[Option<&PctBucket>; 101]) -> SubsetEval {
    let mut runs = 0usize;
    let mut prev_k: Option<u8> = None;
    for &k in closed {
        if prev_k.is_none_or(|p| k != p + 1) {
            runs += 1;
        }
        prev_k = Some(k);
    }

    let d = closed.len();
    let eff = d.saturating_sub(runs);
    let mut sum_tokens = 0i64;
    let mut sum_usd = 0.0f64;
    let mut sum_unpriced = 0i64;
    for &k in closed {
        if let Some(b) = by_pct[k as usize] {
            sum_tokens = sum_tokens.saturating_add(b.tokens);
            sum_usd += b.priced_usd;
            sum_unpriced = sum_unpriced.saturating_add(b.unpriced_tokens);
        }
    }

    let (tok_ok, usd_ok, preliminary, archivable) =
        if d >= FORMAL_MIN_BUCKETS && eff >= FORMAL_MIN_EFFECTIVE_SPAN {
            let cut1 = d / 3;
            let cut2 = (2 * d) / 3;
            let s1 = &closed[..cut1];
            let s2 = &closed[cut1..cut2];
            let s3 = &closed[cut2..];
            let t_ok = sum_tokens > 0
                && passes_three_segment(s1, s2, s3, |k| {
                    by_pct[k as usize].map_or(0.0, |b| b.tokens as f64)
                });
            let u_ok = sum_unpriced == 0
                && sum_usd.is_finite()
                && sum_usd > 0.0
                && passes_three_segment(s1, s2, s3, |k| {
                    by_pct[k as usize].map_or(0.0, |b| b.priced_usd)
                });
            (t_ok, u_ok, false, t_ok || u_ok)
        } else if d >= PRELIMINARY_MIN_BUCKETS && eff >= PRELIMINARY_MIN_EFFECTIVE_SPAN {
            let mid = d / 2;
            let h1 = &closed[..mid];
            let h2 = &closed[mid..];
            let t_ok = sum_tokens > 0
                && passes_two_half(h1, h2, |k| {
                    by_pct[k as usize].map_or(0.0, |b| b.tokens as f64)
                });
            let u_ok = sum_unpriced == 0
                && sum_usd.is_finite()
                && sum_usd > 0.0
                && passes_two_half(h1, h2, |k| {
                    by_pct[k as usize].map_or(0.0, |b| b.priced_usd)
                });
            (t_ok, u_ok, true, false)
        } else {
            (false, false, false, false)
        };

    let (capacity_tokens, capacity_tokens_min, capacity_tokens_max) = if tok_ok {
        let df = d as f64;
        let lo_den = (d + runs) as f64;
        let hi_den = (d - runs) as f64;
        let est = ((sum_tokens as f64) * 100.0 / df).round() as i64;
        let min_v = ((sum_tokens as f64) * 100.0 / lo_den).round() as i64;
        let max_v = ((sum_tokens as f64) * 100.0 / hi_den).round() as i64;
        (Some(est), Some(min_v), Some(max_v))
    } else {
        (None, None, None)
    };

    let (capacity_usd, capacity_usd_min, capacity_usd_max) = if usd_ok {
        let df = d as f64;
        let lo_den = (d + runs) as f64;
        let hi_den = (d - runs) as f64;
        (
            Some(round2(sum_usd * 100.0 / df)),
            Some(round2(sum_usd * 100.0 / lo_den)),
            Some(round2(sum_usd * 100.0 / hi_den)),
        )
    } else {
        (None, None, None)
    };

    SubsetEval {
        runs,
        sum_tokens,
        capacity_tokens,
        capacity_tokens_min,
        capacity_tokens_max,
        capacity_usd,
        capacity_usd_min,
        capacity_usd_max,
        preliminary: preliminary && (tok_ok || usd_ok),
        archivable,
    }
}

/// Evaluate a cycle's observed integer `used_percent` bitmask and per-bucket deltas.
///
/// Closed-bucket theorem:
/// - Interior bucket `k in 1..=99` is closed iff both `k-1` and `k+1` were observed AND `buckets[k].tokens > 0`.
/// - Bucket `100` (where credits overflow accumulates) is NEVER included.
/// - Cross-device gaps where intermediate buckets have 0 local events are automatically excluded.
/// - For `R` maximal contiguous runs totaling `d` closed buckets, true continuous span lies in `(d - R, d + R)`.
/// - `5 <= d < 15` (`d - R >= 4`): 2-half consistency check (`max <= 2.5 * min`), preliminary (not archived).
/// - `d >= 15` (`d - R >= 10`): 3-segment consistency check (`q_i in [0.5 * m, 2.0 * m]`), formal + archivable.
/// - Tokens and exact API-equivalent USD are evaluated independently; USD requires zero unpriced tokens in the closed span.
/// - Per-model estimates (`by_model`) evaluate ONLY pure single-model closed buckets (`!mixed_models`).
pub fn evaluate_closed_buckets(seen_mask: u128, buckets: &[PctBucket]) -> ClosedBucketEval {
    let mut by_pct: [Option<&PctBucket>; 101] = [None; 101];
    let mut non_overflow_tokens = 0i64;
    for b in buckets {
        if (b.pct as usize) <= 100 {
            by_pct[b.pct as usize] = Some(b);
            if b.pct <= 99 && b.tokens > 0 {
                non_overflow_tokens = non_overflow_tokens.saturating_add(b.tokens);
            }
        }
    }

    let covers_cycle_start = (seen_mask & 1u128) != 0;
    let mut closed: Vec<u8> = Vec::with_capacity(99);
    for k in 1u8..=99u8 {
        let prev_seen = (seen_mask & (1u128 << (k - 1))) != 0;
        let next_seen = (seen_mask & (1u128 << (k + 1))) != 0;
        if prev_seen && next_seen && by_pct[k as usize].is_some_and(|b| b.tokens > 0) {
            closed.push(k);
        }
    }

    let whole = evaluate_bucket_subset(&closed, &by_pct);

    let mut pure_by_model: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    for &k in &closed {
        if let Some(b) = by_pct[k as usize]
            && !b.mixed_models
            && let Some(mk) = b.model_key.as_deref()
        {
            pure_by_model.entry(mk).or_default().push(k);
        }
    }
    let mut by_model: Vec<ModelBucketEval> = pure_by_model
        .into_iter()
        .filter_map(|(mk, sub_closed)| {
            let sub = evaluate_bucket_subset(&sub_closed, &by_pct);
            if sub.capacity_tokens.is_none() && sub.capacity_usd.is_none() {
                return None;
            }
            Some(ModelBucketEval {
                model: mk.to_string(),
                closed_span_percent: sub_closed.len() as i32,
                current_capacity_tokens: sub.capacity_tokens,
                current_capacity_usd: sub.capacity_usd,
                preliminary: sub.preliminary,
                archivable: sub.archivable,
            })
        })
        .collect();
    by_model.sort_by(|a, b| {
        b.closed_span_percent
            .cmp(&a.closed_span_percent)
            .then_with(|| a.model.cmp(&b.model))
    });

    let observed_tokens = if whole.capacity_tokens.is_some() || whole.capacity_usd.is_some() {
        whole.sum_tokens
    } else {
        non_overflow_tokens
    };

    ClosedBucketEval {
        closed_span_percent: closed.len() as i32,
        closed_runs: whole.runs as i32,
        closed_tokens: whole.sum_tokens,
        observed_tokens,
        covers_cycle_start,
        current_capacity_tokens: whole.capacity_tokens,
        current_capacity_usd: whole.capacity_usd,
        capacity_tokens_min: whole.capacity_tokens_min,
        capacity_tokens_max: whole.capacity_tokens_max,
        capacity_usd_min: whole.capacity_usd_min,
        capacity_usd_max: whole.capacity_usd_max,
        preliminary: whole.preliminary,
        archivable: whole.archivable || by_model.iter().any(|m| m.archivable),
        by_model,
    }
}

fn passes_three_segment<F: Fn(u8) -> f64>(s1: &[u8], s2: &[u8], s3: &[u8], val: F) -> bool {
    if s1.is_empty() || s2.is_empty() || s3.is_empty() {
        return false;
    }
    let avg = |sl: &[u8]| sl.iter().map(|&k| val(k)).sum::<f64>() / (sl.len() as f64);
    let mut rates = [avg(s1), avg(s2), avg(s3)];
    if rates.iter().any(|r| !r.is_finite() || *r <= 0.0) {
        return false;
    }
    rates.sort_by(f64::total_cmp);
    let m = rates[1];
    rates[0] >= 0.5 * m && rates[2] <= 2.0 * m
}

fn passes_two_half<F: Fn(u8) -> f64>(h1: &[u8], h2: &[u8], val: F) -> bool {
    if h1.is_empty() || h2.is_empty() {
        return false;
    }
    let q1 = h1.iter().map(|&k| val(k)).sum::<f64>() / (h1.len() as f64);
    let q2 = h2.iter().map(|&k| val(k)).sum::<f64>() / (h2.len() as f64);
    if !q1.is_finite() || !q2.is_finite() || q1 <= 0.0 || q2 <= 0.0 {
        return false;
    }
    let lo = q1.min(q2);
    let hi = q1.max(q2);
    hi <= 2.5 * lo
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn plans_compatible(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        _ => true,
    }
}

fn normalize_plan(raw: Option<&str>) -> Option<String> {
    normalize_codex_plan(raw)
}

fn home_hash(home: &Path) -> String {
    let norm = normalize_cmp(home);
    let h = sha256_hex(norm.as_bytes());
    h[..16].to_string()
}

fn read_codex_home_selector(home: &Path) -> Option<String> {
    let raw = super::read_file_to_string_bounded(&home.join("auth.json"), super::MAX_SMALL_JSON_BYTES).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tokens = v.get("tokens").unwrap_or(&v);
    let access = tokens
        .get("access_token")
        .or_else(|| tokens.get("accessToken"))
        .and_then(|x| x.as_str());
    let id_token = tokens
        .get("id_token")
        .or_else(|| v.get("id_token"))
        .and_then(|x| x.as_str());
    let account_id = tokens
        .get("account_id")
        .or_else(|| v.get("account_id"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| jwt_openai_account_id(id_token))
        .or_else(|| jwt_openai_account_id(access))?;
    Some(codex_account_selector(&account_id))
}

#[derive(Debug, Clone)]
struct MergedCluster {
    window_secs: i64,
    resets_at_epoch: i64,
    anchor_locked: bool,
    anchor_weight: i64,
    plan: Option<String>,
    seen_mask: u128,
    buckets: Vec<PctBucket>,
    home_hashes: HashSet<String>,
}

impl MergedCluster {
    fn absorb_anchor(&mut self, resets_at_epoch: i64, locked: bool, weight: i64) {
        if (locked, weight) > (self.anchor_locked, self.anchor_weight) {
            self.resets_at_epoch = resets_at_epoch;
            self.anchor_locked = locked;
            self.anchor_weight = weight;
        }
    }
}

fn cycle_non_overflow_tokens(buckets: &[PctBucket]) -> i64 {
    buckets
        .iter()
        .filter(|b| b.pct <= 99 && b.tokens > 0)
        .map(|b| b.tokens)
        .fold(0i64, i64::saturating_add)
}

fn cycle_total_tokens(buckets: &[PctBucket]) -> i64 {
    buckets
        .iter()
        .filter(|b| b.pct <= 100 && b.tokens > 0)
        .map(|b| b.tokens)
        .fold(0i64, i64::saturating_add)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MatchResolution {
    None,
    Unique(usize),
    Ambiguous(Vec<usize>),
}

/// Disambiguate candidate card matches `(card_idx, min_abs_reset_diff_secs)` within `±120s`.
///
/// 1. Clear timestamp winner: unique best match within `<= 5s` while every other candidate is
///    `> 30s` away (handles accounts started ~1 min apart even after switching homes).
/// 2. Active-window owned-home tie-break (`allow_home_owner_tiebreak = true`, Pass 1 only):
///    if every observing home agrees on one `home_owner` card whose own current `resets_at`
///    matches within `<= 5s`, and every competing candidate is either `> 5s` away or owns a
///    distinct active home, attribute to that owner (handles simultaneous multi-instance launches
///    while keeping single-home identical-second switches safely ambiguous).
fn disambiguate_card_matches(
    matches: &[(usize, i64)],
    homes: &[&str],
    card_metas: &[CardMeta],
    home_owner: &HashMap<String, String>,
    allow_home_owner_tiebreak: bool,
) -> MatchResolution {
    match matches.len() {
        0 => return MatchResolution::None,
        1 => return MatchResolution::Unique(matches[0].0),
        _ => {}
    }
    let mut ranked: Vec<(usize, i64)> = matches.to_vec();
    ranked.sort_by_key(|&(mi, diff)| (diff, mi));
    let (best_mi, best_diff) = ranked[0];
    let second_diff = ranked[1].1;
    if best_diff <= TIGHT_RESET_TOLERANCE_SECS && second_diff > DISAMBIGUATION_GAP_SECS {
        return MatchResolution::Unique(best_mi);
    }
    if allow_home_owner_tiebreak && !homes.is_empty() {
        if let Some(owner_sel) = home_owner.get(homes[0]).map(String::as_str)
            && homes
                .iter()
                .all(|h| home_owner.get(*h).map(String::as_str) == Some(owner_sel))
            && let Some(&(owner_mi, owner_diff)) = ranked
                .iter()
                .find(|&&(mi, _)| card_metas[mi].canonical_id == owner_sel)
            && owner_diff <= TIGHT_RESET_TOLERANCE_SECS
        {
            let others_separated = ranked.iter().all(|&(other_mi, other_diff)| {
                if other_mi == owner_mi || other_diff > TIGHT_RESET_TOLERANCE_SECS {
                    return true;
                }
                let other_sel = card_metas[other_mi].canonical_id.as_str();
                home_owner
                    .iter()
                    .any(|(hh, sel)| sel == other_sel && !homes.contains(&hh.as_str()))
            });
            if others_separated {
                return MatchResolution::Unique(owner_mi);
            }
        }
    }
    MatchResolution::Ambiguous(matches.iter().map(|&(mi, _)| mi).collect())
}

fn match_cards_for_window(
    card_metas: &[CardMeta],
    window_secs: i64,
    resets_at_epoch: i64,
    plan: Option<&str>,
    use_current: bool,
    homes: &[&str],
    home_owner: &HashMap<String, String>,
) -> MatchResolution {
    let mut matches: Vec<(usize, i64)> = Vec::new();
    for (mi, cm) in card_metas.iter().enumerate() {
        if !plans_compatible(cm.plan.as_deref(), plan) {
            continue;
        }
        let best_diff = if use_current {
            cm.current_windows
                .iter()
                .filter_map(|&(wsec, ra, _, _)| {
                    (wsec == window_secs)
                        .then(|| (ra - resets_at_epoch).abs())
                        .filter(|&d| d <= RESET_TOLERANCE_SECS)
                })
                .min()
        } else {
            cm.known_historical_resets
                .iter()
                .filter_map(|&(wsec, ra)| {
                    (wsec == window_secs)
                        .then(|| (ra - resets_at_epoch).abs())
                        .filter(|&d| d <= RESET_TOLERANCE_SECS)
                })
                .min()
        };
        if let Some(d) = best_diff {
            matches.push((mi, d));
        }
    }
    // Forward-drift guard (Pass 1 / current windows): when NO card matches tightly (`<= 5s`)
    // and every observing home agrees on a single owner card `O` whose current window lies
    // `[6s ..= 20m]` BEHIND `resets_at_epoch`, prevent a foreign card from hijacking `O`'s
    // delayed-header blip (e.g. `O` drifted +145s, landing +71s from another account `X`).
    if use_current
        && !homes.is_empty()
        && matches.iter().all(|&(_, d)| d > TIGHT_RESET_TOLERANCE_SECS)
        && let Some(owner_sel) = home_owner.get(homes[0]).map(String::as_str)
        && homes
            .iter()
            .all(|h| home_owner.get(*h).map(String::as_str) == Some(owner_sel))
        && let Some(owner_mi) = card_metas.iter().position(|cm| {
            cm.canonical_id == owner_sel
                && plans_compatible(cm.plan.as_deref(), plan)
                && cm.current_windows.iter().any(|&(wsec, ra, _, _)| {
                    wsec == window_secs
                        && resets_at_epoch > ra + TIGHT_RESET_TOLERANCE_SECS
                        && resets_at_epoch - ra <= FORWARD_DRIFT_MAX_SECS
                })
        })
    {
        let competing_without_separate_home: Vec<usize> = matches
            .iter()
            .map(|&(mi, _)| mi)
            .filter(|&mi| {
                if mi == owner_mi {
                    return false;
                }
                let sel = card_metas[mi].canonical_id.as_str();
                !home_owner
                    .iter()
                    .any(|(hh, s)| s == sel && !homes.contains(&hh.as_str()))
            })
            .collect();
        if competing_without_separate_home.is_empty() {
            return MatchResolution::Unique(owner_mi);
        }
        let mut amb = vec![owner_mi];
        amb.extend(competing_without_separate_home);
        return MatchResolution::Ambiguous(amb);
    }
    disambiguate_card_matches(&matches, homes, card_metas, home_owner, use_current)
}

#[derive(Debug, Clone)]
struct CardMeta {
    card_idx: usize,
    canonical_id: String, // selector or card.key
    plan: Option<String>,
    current_windows: Vec<(i64, i64, String, i64)>, // (window_secs, resets_at_epoch, norm_label, ticks)
    known_historical_resets: Vec<(i64, i64)>,      // (window_secs, resets_at_epoch)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Attribution {
    Card(usize),
    Ambiguous(Vec<usize>),
    Unresolved,
    HomeConflict(Vec<usize>),
    /// Foreign-home loose (`>5s`) cluster rejected from a card that already owns a tight
    /// own-home cluster; must neither contaminate buckets nor poison the victim's daily total.
    RejectedForeign,
}

#[derive(Debug, Clone)]
struct FileTelemetry {
    home_hash: String,
    window_cycles: Vec<FileWindowCycle>,
    today_rows: Vec<(Option<DailyAnchor>, i64)>,
}

struct InMemoryCalibrationState {
    cache_path_key: String,
    doc: CalibrationCacheDoc,
    generation: u64,
    saved_generation: u64,
    force_flush: bool,
    last_saved_at: Option<Instant>,
}

fn prod_calibration_cache() -> &'static Mutex<Option<InMemoryCalibrationState>> {
    static CACHE: OnceLock<Mutex<Option<InMemoryCalibrationState>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Pre-scanned local Codex JSONL telemetry snapshot prepared outside the `quota-cache.json` lock.
pub struct CalibrationSnapshot {
    home_owner: HashMap<String, String>,
    files: Vec<FileTelemetry>,
    #[cfg(test)]
    clusters: Vec<MergedCluster>,
    today_local: String,
    cutoff_epoch: i64,
}

/// Incrementally scan local 21-day Codex JSONL logs and pre-cluster cycles / today's rows.
/// Safe to execute outside `quota-cache.json`'s `FileLock`; keeps production state in memory and
/// throttles derived-cache flushes to avoid SSD write amplification.
pub fn collect_calibration_snapshot(paths: &AppPaths, now: DateTime<Utc>) -> CalibrationSnapshot {
    let homes = paths.discover_codex_homes();
    let mut home_owner: HashMap<String, String> = HashMap::new();
    for h in &homes {
        if let Some(sel) = read_codex_home_selector(h) {
            home_owner.insert(home_hash(h), sel);
        }
    }

    let cutoff = now - Duration::days(CALIBRATION_WINDOW_DAYS);
    let mut discovered: HashMap<String, (String, PathBuf, std::time::SystemTime, u64, String)> =
        HashMap::new();
    for home in &homes {
        let hh = home_hash(home);
        for folder in ["sessions", "archived_sessions"] {
            collect_recent_jsonl(&home.join(folder), cutoff, None, 4, &mut |p, mt, len| {
                if let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) {
                    let key = sha256_hex(name.as_bytes());
                    match discovered.get(&key) {
                        Some(prev) if prev.3 >= len => {}
                        _ => {
                            discovered.insert(key, (name, p, mt, len, hh.clone()));
                        }
                    }
                }
            });
        }
    }

    let cache_path = paths.codex_quota_calibration_cache_path();
    let cutoff_local_date = cutoff.with_timezone(&Local).format("%Y-%m-%d").to_string();
    let cutoff_epoch = cutoff.timestamp();
    let today_local = now.with_timezone(&Local).format("%Y-%m-%d").to_string();

    let update_doc = |cache_doc: &mut CalibrationCacheDoc| -> bool {
        let mut cache_dirty = false;
        let before_len = cache_doc.files.len();
        cache_doc.files.retain(|k, _| discovered.contains_key(k));
        if cache_doc.files.len() != before_len {
            cache_dirty = true;
        }
        for entry in cache_doc.files.values_mut() {
            let d0 = entry.daily_rows.len();
            entry.daily_rows.retain(|r| r.local_date >= cutoff_local_date);
            let c0 = entry.window_cycles.len();
            entry
                .window_cycles
                .retain(|c| c.resets_at_epoch >= cutoff_epoch);
            if entry.daily_rows.len() != d0 || entry.window_cycles.len() != c0 {
                cache_dirty = true;
            }
        }

        // Fast check: only build session_paths & scan if at least one file changed or is new.
        let mut changed_keys: Vec<&String> = Vec::new();
        for (key, (_name, _path, mtime, len, hh)) in &discovered {
            let ticks = system_time_to_dotnet_ticks(*mtime);
            let unchanged = cache_doc.files.get(key).is_some_and(|p| {
                p.length == *len as i64 && p.last_write_utc_ticks == ticks && p.home_hash == *hh
            });
            if !unchanged {
                changed_keys.push(key);
            }
        }
        if !changed_keys.is_empty() {
            let mut session_paths: HashMap<String, (&Path, u64)> = HashMap::new();
            for (name, path, _, len, _) in discovered.values() {
                if let Some(sid) = session_id_from_filename(name) {
                    let sid_l = sid.to_ascii_lowercase();
                    if session_paths.get(&sid_l).is_none_or(|(_, pl)| *len > *pl) {
                        session_paths.insert(sid_l, (path, *len));
                    }
                }
            }
            let mut extended_sessions: Option<HashMap<String, (PathBuf, u64)>> = None;
            for key in changed_keys {
                let Some((_name, path, mtime, len, hh)) = discovered.get(key) else {
                    continue;
                };
                let ticks = system_time_to_dotnet_ticks(*mtime);
                let prev = cache_doc.files.get(key);
                if let Some(updated) = scan_codex_calibration_file(
                    path,
                    *len as i64,
                    ticks,
                    hh.clone(),
                    prev,
                    &session_paths,
                    &mut extended_sessions,
                    &homes,
                    now,
                    cutoff,
                ) {
                    cache_doc.files.insert(key.clone(), updated);
                    cache_dirty = true;
                }
            }
        }
        cache_dirty
    };

    let files = if paths.isolated_data_root {
        let (mut cache_doc, force_flush) = load_calibration_cache(&cache_path);
        let cache_dirty = update_doc(&mut cache_doc);
        if cache_dirty || force_flush {
            let _ = save_calibration_cache(&cache_path, &cache_doc);
        }
        collect_file_telemetry(&cache_doc, &today_local)
    } else {
        let path_key = normalize_cmp(&cache_path);
        let mut guard = prod_calibration_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let needs_reload = guard.as_ref().is_none_or(|st| {
            st.cache_path_key != path_key || (!cache_path.exists() && !st.doc.files.is_empty())
        });
        if needs_reload {
            *guard = None;
        }
        let st = guard.get_or_insert_with(|| {
            let (doc, force_flush) = load_calibration_cache(&cache_path);
            let throttle = std::time::Duration::from_secs(CACHE_FLUSH_THROTTLE_SECS);
            let last_saved_at = if force_flush {
                None
            } else {
                fs::metadata(&cache_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|mtime| std::time::SystemTime::now().duration_since(mtime).ok())
                    .and_then(|age| {
                        if age >= throttle {
                            None
                        } else {
                            Instant::now().checked_sub(age)
                        }
                    })
            };
            InMemoryCalibrationState {
                cache_path_key: path_key.clone(),
                doc,
                generation: 0,
                saved_generation: 0,
                force_flush,
                last_saved_at,
            }
        });
        let dirty_now = update_doc(&mut st.doc);
        if dirty_now {
            st.generation = st.generation.saturating_add(1);
        }
        let throttle = std::time::Duration::from_secs(CACHE_FLUSH_THROTTLE_SECS);
        let is_dirty = st.generation != st.saved_generation;
        let should_flush = st.force_flush
            || (is_dirty
                && (!cache_path.exists()
                    || st.last_saved_at.is_none_or(|t| t.elapsed() >= throttle)));
        let flush_job = if should_flush {
            Some((st.generation, st.doc.clone()))
        } else {
            None
        };
        let ft = collect_file_telemetry(&st.doc, &today_local);
        drop(guard);
        if let Some((snap_gen, doc_to_write)) = flush_job {
            if save_calibration_cache(&cache_path, &doc_to_write) {
                let mut guard2 = prod_calibration_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(st2) = guard2.as_mut().filter(|s| s.cache_path_key == path_key) {
                    if snap_gen >= st2.saved_generation {
                        st2.saved_generation = snap_gen;
                        st2.force_flush = false;
                        st2.last_saved_at = Some(Instant::now());
                    }
                }
            }
        }
        ft
    };

    #[cfg(test)]
    let clusters = cluster_window_cycles(&files, &home_owner);

    CalibrationSnapshot {
        home_owner,
        files,
        #[cfg(test)]
        clusters,
        today_local,
        cutoff_epoch,
    }
}

fn collect_file_telemetry(cache_doc: &CalibrationCacheDoc, today_local: &str) -> Vec<FileTelemetry> {
    let mut out = Vec::new();
    for entry in cache_doc.files.values() {
        let today_rows: Vec<(Option<DailyAnchor>, i64)> = entry
            .daily_rows
            .iter()
            .filter(|r| r.local_date == today_local && r.tokens > 0)
            .map(|r| (r.anchor.clone(), r.tokens))
            .collect();
        if entry.window_cycles.is_empty() && today_rows.is_empty() {
            continue;
        }
        out.push(FileTelemetry {
            home_hash: entry.home_hash.clone(),
            window_cycles: entry.window_cycles.clone(),
            today_rows,
        });
    }
    out
}

fn tight_card_matches(
    card_metas: &[CardMeta],
    window_secs: i64,
    resets_at_epoch: i64,
    plan: Option<&str>,
) -> Vec<usize> {
    let mut out = Vec::new();
    for (mi, cm) in card_metas.iter().enumerate() {
        if !plans_compatible(cm.plan.as_deref(), plan) {
            continue;
        }
        let hit_cur = cm.current_windows.iter().any(|&(wsec, ra, _, _)| {
            wsec == window_secs && (ra - resets_at_epoch).abs() <= TIGHT_RESET_TOLERANCE_SECS
        });
        let hit_hist = !hit_cur
            && cm.known_historical_resets.iter().any(|&(wsec, ra)| {
                wsec == window_secs && (ra - resets_at_epoch).abs() <= TIGHT_RESET_TOLERANCE_SECS
            });
        if hit_cur || hit_hist {
            out.push(mi);
        }
    }
    out
}

/// Fold Codex CLI forward-drifted header blips (`resets_at = T_emit + stale reset_after_seconds`,
/// shifted `+6s..+20m` ahead of the file's dominant locked cycle at continuous `used_percent`)
/// back into their parent cycle BEFORE cross-file clustering and daily attribution.
fn fold_file_forward_drifts(
    files: &mut [FileTelemetry],
    card_metas: &[CardMeta],
    home_owner: &HashMap<String, String>,
) {
    for f in files.iter_mut() {
        let n = f.window_cycles.len();
        if n < 2 {
            continue;
        }
        let tokens: Vec<i64> = f
            .window_cycles
            .iter()
            .map(|c| cycle_total_tokens(&c.buckets))
            .collect();
        let pct_cnts: Vec<u32> = f.window_cycles.iter().map(|c| c.seen_pct_count()).collect();
        let min_pcts: Vec<Option<u8>> = f.window_cycles.iter().map(|c| c.min_seen_pct()).collect();
        let max_pcts: Vec<u8> = f
            .window_cycles
            .iter()
            .map(|c| c.effective_max_seen_pct())
            .collect();
        let tight_cards: Vec<Vec<usize>> = f
            .window_cycles
            .iter()
            .map(|c| tight_card_matches(card_metas, c.window_secs, c.resets_at_epoch, c.plan.as_deref()))
            .collect();
        let file_owner = home_owner.get(&f.home_hash).map(String::as_str);

        let mut parent_of: Vec<Option<usize>> = vec![None; n];
        for b in 0..n {
            let pct_cnt_b = pct_cnts[b];
            let Some(min_p_b) = min_pcts[b] else {
                continue;
            };
            if pct_cnt_b == 0 || pct_cnt_b > 5 {
                continue;
            }
            let max_p_b = max_pcts[b];
            let cyc_b = &f.window_cycles[b];
            let mut candidates: Vec<(usize, bool, bool)> = Vec::new();
            for a in 0..n {
                if a == b {
                    continue;
                }
                let cyc_a = &f.window_cycles[a];
                if cyc_a.window_secs != cyc_b.window_secs
                    || !plans_compatible(cyc_a.plan.as_deref(), cyc_b.plan.as_deref())
                {
                    continue;
                }
                let delta = cyc_b.resets_at_epoch - cyc_a.resets_at_epoch;
                if delta <= TIGHT_RESET_TOLERANCE_SECS || delta > FORWARD_DRIFT_MAX_SECS {
                    continue;
                }
                let Some(min_p_a) = min_pcts[a] else {
                    continue;
                };
                let max_p_a = max_pcts[a];
                let foreign_tight_b: Vec<usize> = tight_cards[b]
                    .iter()
                    .copied()
                    .filter(|mi| !tight_cards[a].contains(mi))
                    .collect();
                let strong_card_anchor = !tight_cards[a].is_empty() && foreign_tight_b.is_empty();
                if max_p_a == 0 || (tokens[a] <= tokens[b] && !(strong_card_anchor && pct_cnt_b <= 2)) {
                    continue;
                }
                let a_dominant =
                    pct_cnts[a] >= pct_cnt_b.saturating_mul(2) || strong_card_anchor;
                if !a_dominant {
                    continue;
                }

                let sandwiched = cyc_a.first_ts > 0
                    && cyc_b.first_ts > 0
                    && cyc_a.first_ts <= cyc_b.first_ts
                    && cyc_b.last_ts <= cyc_a.last_ts
                    && (min_p_b > 0
                        || max_p_a <= 2
                        || (min_p_a == 0 && max_p_b <= 1 && foreign_tight_b.is_empty()))
                    && min_p_b >= min_p_a.saturating_sub(2)
                    && max_p_b <= max_p_a.saturating_add(2);
                let opening_drift = cyc_a.first_ts > 0
                    && cyc_b.last_ts > 0
                    && cyc_b.last_ts <= cyc_a.first_ts
                    && (cyc_a.first_ts - cyc_b.last_ts) <= DRIFT_ADJACENT_GAP_SECS
                    && min_p_b >= min_p_a.saturating_sub(2)
                    && max_p_b <= min_p_a.saturating_add(2);
                let tail_drift = cyc_a.last_ts > 0
                    && cyc_b.first_ts > 0
                    && cyc_b.first_ts >= cyc_a.last_ts
                    && (cyc_b.first_ts - cyc_a.last_ts) <= DRIFT_ADJACENT_GAP_SECS
                    && min_p_b >= max_p_a.saturating_sub(1)
                    && max_p_b <= max_p_a.saturating_add(2);
                if !(sandwiched || opening_drift || tail_drift) {
                    continue;
                }

                let a_owns_home = file_owner.is_some_and(|o| {
                    tight_cards[a]
                        .iter()
                        .any(|&mi| card_metas[mi].canonical_id == o)
                });
                if !foreign_tight_b.is_empty() {
                    // Only fold a blip that coincidentally hit ANOTHER card's `resets_at ± 5s`
                    // if it is a tiny sandwiched fluke inside `A`'s owned home while every
                    // competing card in `foreign_tight_b` owns a distinct home.
                    let all_foreign_have_own_home = foreign_tight_b.iter().all(|&mi| {
                        let sel = card_metas[mi].canonical_id.as_str();
                        Some(sel) != file_owner
                            && home_owner
                                .iter()
                                .any(|(hh, s)| s == sel && hh != &f.home_hash)
                    });
                    if !(sandwiched
                        && file_owner.is_some()
                        && all_foreign_have_own_home
                        && pct_cnt_b <= 2
                        && tokens[b].saturating_mul(20) < tokens[a])
                    {
                        continue;
                    }
                }
                candidates.push((a, !tight_cards[a].is_empty(), a_owns_home));
            }
            if candidates.len() == 1 {
                parent_of[b] = Some(candidates[0].0);
            } else if candidates.len() > 1 {
                let tight_only: Vec<_> = candidates.iter().filter(|c| c.1).copied().collect();
                if tight_only.len() == 1 {
                    parent_of[b] = Some(tight_only[0].0);
                } else if tight_only.len() > 1
                    && tight_cards[tight_only[0].0].len() == 1
                    && tight_only
                        .iter()
                        .all(|c| tight_cards[c.0] == tight_cards[tight_only[0].0])
                {
                    // Multiple nested drift candidates (e.g. parent R and +6s blip matching own +1s
                    // known reset) all belong to the exact same card -> fold into the dominant cycle.
                    parent_of[b] = tight_only
                        .iter()
                        .max_by_key(|c| (pct_cnts[c.0], tokens[c.0]))
                        .map(|c| c.0);
                } else {
                    let owner_only: Vec<_> = candidates.iter().filter(|c| c.2).copied().collect();
                    if owner_only.len() == 1 {
                        parent_of[b] = Some(owner_only[0].0);
                    }
                }
            }
        }

        if parent_of.iter().all(Option::is_none) {
            continue;
        }
        // Resolve chains (DAG since `R_b > R_a`).
        let mut root_of: Vec<Option<usize>> = vec![None; n];
        for i in 0..n {
            let mut cur = parent_of[i];
            let mut steps = 0usize;
            while let Some(p) = cur {
                if steps >= n {
                    cur = None;
                    break;
                }
                if let Some(next) = parent_of[p] {
                    cur = Some(next);
                    steps += 1;
                } else {
                    break;
                }
            }
            root_of[i] = cur;
        }

        // Rewrite `today_rows` anchors and merge folded cycles into their parent.
        let orig_cycles = f.window_cycles.clone();
        for b in 0..n {
            let Some(root) = root_of[b] else {
                continue;
            };
            let src = &orig_cycles[b];
            let dst_reset = orig_cycles[root].resets_at_epoch;
            let dst_plan = orig_cycles[root].plan.clone();
            f.window_cycles[root].merge_from(src);
            for (anc_opt, _) in &mut f.today_rows {
                if let Some(anc) = anc_opt.as_mut()
                    && anc.window_secs == src.window_secs
                    && (anc.resets_at_epoch - src.resets_at_epoch).abs() <= TIGHT_RESET_TOLERANCE_SECS
                    && plans_compatible(anc.plan.as_deref(), src.plan.as_deref())
                {
                    anc.resets_at_epoch = dst_reset;
                    if anc.plan.is_none() && dst_plan.is_some() {
                        anc.plan = dst_plan.clone();
                    }
                }
            }
        }
        let mut idx = 0usize;
        f.window_cycles.retain(|_| {
            let keep = root_of[idx].is_none();
            idx += 1;
            keep
        });
    }
}

/// Incrementally refresh local 21-day Codex JSONL telemetry, compute closed-bucket 100% capacity
/// estimates (bootstrapping historical cycles into `tracker`), and populate local-midnight
/// `account_today_tokens` / `account_today_date` / `account_today_source` on Codex `cards`.
///
/// Returns `true` if `tracker` was modified and should be persisted.
pub fn refresh_and_apply(
    paths: &AppPaths,
    cards: &mut [QuotaCard],
    tracker: &mut CodexQuotaTokenTracker,
    reset_hist: &Map<String, Value>,
    now: DateTime<Utc>,
) -> bool {
    if !cards.iter().any(|c| c.provider == "codex") {
        return false;
    }
    let snap = collect_calibration_snapshot(paths, now);
    apply_calibration_snapshot(&snap, cards, tracker, reset_hist, now)
}

/// Apply a pre-scanned `CalibrationSnapshot` to `cards` and `tracker` purely in memory.
pub fn apply_calibration_snapshot(
    snap: &CalibrationSnapshot,
    cards: &mut [QuotaCard],
    tracker: &mut CodexQuotaTokenTracker,
    reset_hist: &Map<String, Value>,
    now: DateTime<Utc>,
) -> bool {
    let has_codex = cards.iter().any(|c| c.provider == "codex");
    if !has_codex {
        return false;
    }

    let mut tracker_changed = tracker.record_known_resets_from_cards(cards);

    // Build Codex card metadata & authoritative known historical resets (no synthetic R - duration).
    let mut card_metas: Vec<CardMeta> = Vec::new();
    for (idx, card) in cards.iter().enumerate() {
        if card.provider != "codex" {
            continue;
        }
        let cid = card
            .selector
            .as_deref()
            .unwrap_or(&card.key)
            .trim()
            .to_string();
        if cid.is_empty() {
            continue;
        }
        let plan = normalize_plan(card.badge.as_deref());
        let mut current_windows = Vec::new();
        let mut known_hist = tracker.known_resets_for(&cid, &card.key);
        for w in &card.windows {
            if w.unlimited || w.duration_seconds <= 0 {
                continue;
            }
            let ticks = window_duration_ticks(&w.label, w.duration_seconds);
            if ticks <= 0 {
                continue;
            }
            let norm_label = normalize_window_label(&w.label, ticks);
            let rh_key = crate::providers::strategy::reset_history_key(&cid, &w.label, ticks);
            if let Some(prev_ra) = reset_hist
                .get(&rh_key)
                .and_then(|v| parse_ts(v.get("resetsAt")))
            {
                known_hist.push((w.duration_seconds, prev_ra.timestamp()));
            }
            if let Some(ra) = w.resets_at {
                let ra_s = ra.timestamp();
                current_windows.push((w.duration_seconds, ra_s, norm_label, ticks));
            }
        }
        card_metas.push(CardMeta {
            card_idx: idx,
            canonical_id: cid,
            plan,
            current_windows,
            known_historical_resets: known_hist,
        });
    }
    if card_metas.is_empty() {
        return tracker_changed;
    }

    let home_owner = &snap.home_owner;
    let mut files = snap.files.clone();
    fold_file_forward_drifts(&mut files, &card_metas, home_owner);
    let clusters = cluster_window_cycles(&files, home_owner);
    let today_rows: Vec<(String, Option<DailyAnchor>, i64)> = files
        .iter()
        .flat_map(|f| {
            f.today_rows
                .iter()
                .map(|(a, t)| (f.home_hash.clone(), a.clone(), *t))
        })
        .collect();

    // Pass 1: Priority-1 attribution (unique current-window match).
    let mut cluster_attr: Vec<(Attribution, bool)> =
        vec![(Attribution::Unresolved, false); clusters.len()];
    let mut home_seen_selectors: HashMap<String, HashSet<String>> = HashMap::new();
    let mut home_seen_plans: HashMap<String, HashSet<String>> = HashMap::new();
    let mut ambiguous_cards_any: HashSet<String> = HashSet::new();

    for (ci, cl) in clusters.iter().enumerate() {
        if let Some(p) = &cl.plan {
            for hh in &cl.home_hashes {
                home_seen_plans.entry(hh.clone()).or_default().insert(p.clone());
            }
        }
        let home_refs: Vec<&str> = cl.home_hashes.iter().map(String::as_str).collect();
        match match_cards_for_window(
            &card_metas,
            cl.window_secs,
            cl.resets_at_epoch,
            cl.plan.as_deref(),
            true,
            &home_refs,
            home_owner,
        ) {
            MatchResolution::Unique(mi) => {
                cluster_attr[ci] = (Attribution::Card(mi), true);
            }
            MatchResolution::Ambiguous(mis) => {
                for &mi in &mis {
                    ambiguous_cards_any.insert(card_metas[mi].canonical_id.clone());
                }
                cluster_attr[ci] = (Attribution::Ambiguous(mis), true);
            }
            MatchResolution::None => {}
        }
    }

    // Disambiguate Pass-1 coincidental launches within ±120s across distinct homes:
    // if a card matched both an own-home cluster and a foreign-owner cluster whose `resets_at_epoch`
    // differs by >5s (distinct cycle start), reject the foreign cluster before populating
    // `home_seen_selectors` so it neither contaminates the card's buckets nor marks the foreign home mixed.
    let mut pass1_by_card_win: HashMap<(usize, i64), Vec<usize>> = HashMap::new();
    for (ci, cl) in clusters.iter().enumerate() {
        if let (Attribution::Card(mi), true) = &cluster_attr[ci] {
            pass1_by_card_win
                .entry((*mi, cl.window_secs))
                .or_default()
                .push(ci);
        }
    }
    let mut pass1_own_resets: HashMap<(usize, i64), Vec<i64>> = HashMap::new();
    for ((mi, wsec), group) in pass1_by_card_win {
        let cid = card_metas[mi].canonical_id.as_str();
        let own_resets: Vec<i64> = group
            .iter()
            .filter(|&&ci| {
                let cl = &clusters[ci];
                cl.home_hashes
                    .iter()
                    .any(|hh| home_owner.get(hh).is_some_and(|o| o == cid))
                    && card_metas[mi].current_windows.iter().any(|&(cw, cra, _, _)| {
                        cw == wsec && (cra - cl.resets_at_epoch).abs() <= RESET_TOLERANCE_SECS
                    })
            })
            .map(|&ci| clusters[ci].resets_at_epoch)
            .collect();
        if own_resets.is_empty() {
            continue;
        }
        pass1_own_resets.insert((mi, wsec), own_resets.clone());
        if group.len() < 2 {
            continue;
        }
        for &ci in &group {
            let foreign_only = !clusters[ci].home_hashes.is_empty()
                && clusters[ci]
                    .home_hashes
                    .iter()
                    .all(|hh| home_owner.get(hh).is_some_and(|o| o != cid));
            if foreign_only
                && own_resets
                    .iter()
                    .all(|&own_ra| (own_ra - clusters[ci].resets_at_epoch).abs() > TIGHT_RESET_TOLERANCE_SECS)
            {
                cluster_attr[ci] = (Attribution::RejectedForeign, false);
            }
        }
    }

    for (ci, cl) in clusters.iter().enumerate() {
        if let (Attribution::Card(mi), true) = &cluster_attr[ci] {
            let sel = &card_metas[*mi].canonical_id;
            for hh in &cl.home_hashes {
                home_seen_selectors
                    .entry(hh.clone())
                    .or_default()
                    .insert(sel.clone());
            }
        }
    }

    // Pass 2a: Priority-2 (authoritative known historical resets) BEFORE building `mixed_homes`,
    // so switched-account homes are properly flagged as mixed even after rollover.
    for (ci, cl) in clusters.iter().enumerate() {
        if cluster_attr[ci].0 != Attribution::Unresolved {
            continue;
        }
        let home_refs: Vec<&str> = cl.home_hashes.iter().map(String::as_str).collect();
        match match_cards_for_window(
            &card_metas,
            cl.window_secs,
            cl.resets_at_epoch,
            cl.plan.as_deref(),
            false,
            &home_refs,
            home_owner,
        ) {
            MatchResolution::Unique(mi) => {
                cluster_attr[ci] = (Attribution::Card(mi), false);
                let sel = &card_metas[mi].canonical_id;
                for hh in &cl.home_hashes {
                    home_seen_selectors
                        .entry(hh.clone())
                        .or_default()
                        .insert(sel.clone());
                }
            }
            MatchResolution::Ambiguous(mis) => {
                for &mi in &mis {
                    ambiguous_cards_any.insert(card_metas[mi].canonical_id.clone());
                }
                cluster_attr[ci] = (Attribution::Ambiguous(mis), false);
            }
            MatchResolution::None => {}
        }
    }

    let mut mixed_homes: HashSet<String> = HashSet::new();
    for (hh, seen) in &home_seen_selectors {
        if seen.len() >= 2 {
            mixed_homes.insert(hh.clone());
        } else if let (Some(owner), Some(only)) = (home_owner.get(hh), seen.iter().next()) {
            if owner != only {
                mixed_homes.insert(hh.clone());
            }
        }
    }
    for (hh, plans) in &home_seen_plans {
        if plans.len() >= 2 {
            mixed_homes.insert(hh.clone());
        }
    }

    // Pass 2b: Priority-3 (consistent non-mixed home ownership).
    // Evaluate each unresolved cluster together with any sibling clusters sharing the same
    // `(window_secs, resets_at ± 30s, compatible plan)` so unrecorded collisions across homes
    // (including non-mixed + mixed home conflicts) are never attributed to one owner.
    let unresolved_indices: Vec<usize> = (0..clusters.len())
        .filter(|&ci| cluster_attr[ci].0 == Attribution::Unresolved)
        .collect();
    let pass2b_candidates: HashSet<usize> = unresolved_indices.iter().copied().collect();
    for ci in unresolved_indices {
        let cl = &clusters[ci];
        let mut combined_homes: HashSet<&str> = HashSet::new();
        for (other_i, other) in clusters.iter().enumerate() {
            if other_i == ci
                || (other.window_secs == cl.window_secs
                    && (other.resets_at_epoch - cl.resets_at_epoch).abs() <= DISAMBIGUATION_GAP_SECS
                    && plans_compatible(other.plan.as_deref(), cl.plan.as_deref())
                    && (pass2b_candidates.contains(&other_i)
                        || matches!(cluster_attr[other_i].0, Attribution::HomeConflict(_))))
            {
                for h in &other.home_hashes {
                    combined_homes.insert(h.as_str());
                }
            }
        }
        if !combined_homes.is_empty() {
            let mut non_mixed_owners: HashSet<&str> = HashSet::new();
            let mut any_non_mixed = false;
            let mut non_mixed_missing_owner = false;
            let mut mixed_list: Vec<&str> = Vec::new();
            for h in &combined_homes {
                if mixed_homes.contains(*h) {
                    mixed_list.push(*h);
                } else {
                    any_non_mixed = true;
                    match home_owner.get(*h) {
                        Some(sel) => {
                            non_mixed_owners.insert(sel.as_str());
                        }
                        None => {
                            non_mixed_missing_owner = true;
                        }
                    }
                }
            }
            let matching_owner_cards = |owners: &HashSet<&str>| -> Vec<usize> {
                card_metas
                    .iter()
                    .enumerate()
                    .filter(|(_, cm)| {
                        owners.contains(cm.canonical_id.as_str())
                            && plans_compatible(cm.plan.as_deref(), cl.plan.as_deref())
                    })
                    .map(|(mi, _)| mi)
                    .collect()
            };
            if non_mixed_owners.len() >= 2 {
                let conflict_cards = matching_owner_cards(&non_mixed_owners);
                for &mi in &conflict_cards {
                    ambiguous_cards_any.insert(card_metas[mi].canonical_id.clone());
                }
                cluster_attr[ci] = (Attribution::HomeConflict(conflict_cards), false);
            } else if any_non_mixed
                && !non_mixed_missing_owner
                && non_mixed_owners.len() == 1
                && let Some(&owner_sel) = non_mixed_owners.iter().next()
            {
                let mixed_consistent = mixed_list.iter().all(|mh| {
                    home_owner.get(*mh).is_some_and(|s| s == owner_sel)
                        || home_seen_selectors
                            .get(*mh)
                            .is_some_and(|seen| seen.contains(owner_sel))
                });
                let mut owner_cards = matching_owner_cards(&non_mixed_owners);
                if mixed_consistent
                    && owner_cards.len() == 1
                    && let Some(card_mi) = owner_cards.pop()
                {
                    cluster_attr[ci] = (Attribution::Card(card_mi), false);
                } else if !mixed_consistent || owner_cards.len() >= 2 {
                    for &mi in &owner_cards {
                        ambiguous_cards_any.insert(card_metas[mi].canonical_id.clone());
                    }
                    cluster_attr[ci] = (Attribution::HomeConflict(owner_cards), false);
                }
            } else if any_non_mixed && non_mixed_missing_owner {
                let conflict_cards = matching_owner_cards(&non_mixed_owners);
                for &mi in &conflict_cards {
                    ambiguous_cards_any.insert(card_metas[mi].canonical_id.clone());
                }
                cluster_attr[ci] = (Attribution::HomeConflict(conflict_cards), false);
            }
        }
    }

    // Merge attributed clusters that belong to the same `(card, window_secs, resets_at ± 120s)`
    // (e.g., an account running across both its own home and a verified mixed home) so closed-bucket
    // evaluation reconciles 100% of that account's local logs without losing multi-home splits.
    let mut merged_attributed: Vec<(usize, bool, MergedCluster)> = Vec::new();
    for (ci, cl) in clusters.iter().enumerate() {
        let (Attribution::Card(mi), is_current) = &cluster_attr[ci] else {
            continue;
        };
        if let Some((_, cur_flag, existing)) = merged_attributed.iter_mut().find(|(emi, cur, ecl)| {
            *emi == *mi
                && ecl.window_secs == cl.window_secs
                && ((*cur && *is_current)
                    || (ecl.resets_at_epoch - cl.resets_at_epoch).abs() <= RESET_TOLERANCE_SECS)
        }) {
            *cur_flag |= *is_current;
            existing.absorb_anchor(cl.resets_at_epoch, cl.anchor_locked, cl.anchor_weight);
            if existing.plan.is_none() && cl.plan.is_some() {
                existing.plan = cl.plan.clone();
            }
            existing.seen_mask |= cl.seen_mask;
            for h in &cl.home_hashes {
                existing.home_hashes.insert(h.clone());
            }
            for b in &cl.buckets {
                if b.tokens <= 0 || b.pct > 100 {
                    continue;
                }
                match existing.buckets.iter_mut().find(|x| x.pct == b.pct) {
                    Some(eb) => eb.merge_bucket(b),
                    None => existing.buckets.push(b.clone()),
                }
            }
        } else {
            merged_attributed.push((*mi, *is_current, cl.clone()));
        }
    }
    for (mi, is_current, cl) in &mut merged_attributed {
        if !*is_current {
            continue;
        }
        if let Some(&(_, card_ra, _, _)) = card_metas[*mi]
            .current_windows
            .iter()
            .find(|&&(wsec, _, _, _)| wsec == cl.window_secs)
        {
            let delta = cl.resets_at_epoch - card_ra;
            if delta > RESET_TOLERANCE_SECS && delta <= FORWARD_DRIFT_MAX_SECS {
                cl.resets_at_epoch = card_ra;
            }
        }
    }

    // Apply closed-bucket evaluations to `tracker` (both complete-cycle historical bootstrapping & current windows).
    let mut cards_with_local_logs: HashSet<String> = HashSet::new();
    let complete_cycle_min_start = snap.cutoff_epoch + COMPLETE_CYCLE_MARGIN_SECS;

    for (mi, is_current, cl) in &merged_attributed {
        let mi = *mi;
        let is_current = *is_current;
        let cm = &card_metas[mi];
        cards_with_local_logs.insert(cm.canonical_id.clone());
        let eval = evaluate_closed_buckets(cl.seen_mask, &cl.buckets);
        let Some(resets_dt) = DateTime::from_timestamp(cl.resets_at_epoch, 0) else {
            continue;
        };
        let ticks = cl.window_secs.saturating_mul(10_000_000);
        if ticks <= 0 {
            continue;
        }
        let label = window_label_from_secs(cl.window_secs);
        let plan_ref = cm.plan.as_deref().or(cl.plan.as_deref());

        // Cross-check local closed-bucket burn rate (strictly closed_tokens / closed_span_percent)
        // against cross-device `/wham/profiles/me` lifetime_tokens (<95% used, >=15% post-2% span).
        // Persist rejected multi-device resets so rollover never archives a previously rejected cycle,
        // and purge any premature sample archived before `/profiles/me` caught up.
        let mut multi_device_partial =
            tracker.is_multi_device_cycle(&cm.canonical_id, &label, ticks, resets_dt);
        let mut local_coverage_percent = None;
        if is_current
            && eval.closed_span_percent as usize >= MULTI_DEVICE_CHECK_MIN_BUCKETS
            && eval.closed_tokens > 0
        {
            if let Some(profile_rate) =
                tracker.profile_rate_for(&cm.canonical_id, &label, ticks, resets_dt)
            {
                let local_rate = eval.closed_tokens as f64 / (eval.closed_span_percent as f64);
                let ratio = (local_rate / profile_rate).clamp(0.0, 1.0);
                if ratio < MULTI_DEVICE_COVERAGE_THRESHOLD {
                    multi_device_partial = true;
                    local_coverage_percent = Some((ratio * 100.0).round().clamp(1.0, 99.0) as i32);
                    if tracker.mark_multi_device_cycle(
                        &cm.canonical_id,
                        &label,
                        ticks,
                        plan_ref,
                        resets_dt,
                    ) {
                        tracker_changed = true;
                    }
                } else if multi_device_partial {
                    local_coverage_percent = Some((ratio * 100.0).round().clamp(1.0, 99.0) as i32);
                }
            }
        }
        if multi_device_partial && local_coverage_percent.is_none() {
            // Preserve the last measured local share when >=95% used or profile_rate_for is unavailable.
            local_coverage_percent =
                tracker.current_local_coverage_percent(&cm.canonical_id, &label, ticks, resets_dt);
        }

        // Complete-cycle boundary guard: only archive historical cycles that started well inside the
        // 21-day discovery window (eliminating edge-truncated cycles whose early sessions fell outside cutoff).
        let cycle_start = cl.resets_at_epoch.saturating_sub(cl.window_secs);
        let cycle_fully_in_window = is_current || cycle_start >= complete_cycle_min_start;

        let archived_models: Vec<ModelCapacitySample> = eval
            .by_model
            .iter()
            .filter(|m| m.archivable)
            .map(|m| ModelCapacitySample {
                model: m.model.clone(),
                span_percent: m.closed_span_percent,
                capacity_tokens: m.current_capacity_tokens,
                capacity_usd: m.current_capacity_usd,
            })
            .collect();

        if eval.archivable && cycle_fully_in_window && !multi_device_partial {
            if tracker.record_calibrated_cycle_with_models(
                &cm.canonical_id,
                &label,
                ticks,
                plan_ref,
                resets_dt,
                eval.closed_span_percent,
                eval.current_capacity_tokens,
                eval.current_capacity_usd,
                archived_models,
                now,
            ) {
                tracker_changed = true;
            }
        }
        if is_current {
            let current_models: Vec<ModelCapacitySample> = eval
                .by_model
                .iter()
                .map(|m| ModelCapacitySample {
                    model: m.model.clone(),
                    span_percent: m.closed_span_percent,
                    capacity_tokens: m.current_capacity_tokens,
                    capacity_usd: m.current_capacity_usd,
                })
                .collect();
            let snap_cur = CurrentClosedBucketSnapshot {
                resets_at: resets_dt,
                closed_span_percent: eval.closed_span_percent,
                closed_runs: eval.closed_runs,
                observed_tokens: eval.observed_tokens,
                covers_cycle_start: eval.covers_cycle_start,
                current_capacity_tokens: eval.current_capacity_tokens,
                current_capacity_usd: eval.current_capacity_usd,
                capacity_tokens_min: eval.capacity_tokens_min,
                capacity_tokens_max: eval.capacity_tokens_max,
                capacity_usd_min: eval.capacity_usd_min,
                capacity_usd_max: eval.capacity_usd_max,
                preliminary: eval.preliminary,
                multi_device_partial,
                local_coverage_percent,
                models: current_models,
                updated_at: now,
            };
            if tracker.update_current_closed_snapshot(
                &cm.canonical_id,
                &label,
                ticks,
                plan_ref,
                snap_cur,
            ) {
                tracker_changed = true;
            }
        }
    }

    // Attribute per-account local-midnight today tokens (`本账号今日`).
    let today_local = &snap.today_local;
    let mut today_tokens: HashMap<String, i64> = HashMap::new();
    let mut ambiguous_today: HashSet<String> = HashSet::new();

    for (entry_hh, anc_opt, tokens) in &today_rows {
        let resolved = resolve_daily_anchor(
            anc_opt.as_ref(),
            entry_hh,
            &card_metas,
            &clusters,
            &cluster_attr,
            &pass1_own_resets,
            home_owner,
            &mixed_homes,
        );
        match resolved {
            DailyResolve::Card(mi) => {
                let cid = &card_metas[mi].canonical_id;
                *today_tokens.entry(cid.clone()).or_default() =
                    today_tokens.get(cid).copied().unwrap_or(0).saturating_add(*tokens);
                cards_with_local_logs.insert(cid.clone());
            }
            DailyResolve::Ambiguous(mis) => {
                for mi in mis {
                    ambiguous_today.insert(card_metas[mi].canonical_id.clone());
                }
            }
            DailyResolve::Unresolved => {}
        }
    }

    // Write local-midnight per-account today fields onto each Codex QuotaCard.
    for cm in &card_metas {
        let card = &mut cards[cm.card_idx];
        let cid = &cm.canonical_id;
        if ambiguous_today.contains(cid) {
            card.account_today_tokens = None;
            card.account_today_date = None;
            card.account_today_source = None;
        } else if let Some(&tok) = today_tokens.get(cid) {
            card.account_today_tokens = Some(tok);
            card.account_today_date = Some(today_local.clone());
            card.account_today_source = Some(ACCOUNT_TODAY_SOURCE_LOCAL_JSONL.into());
        } else {
            let owns_non_mixed_home = home_owner
                .iter()
                .any(|(hh, sel)| sel == cid && !mixed_homes.contains(hh));
            let has_unambiguous_local_presence =
                (owns_non_mixed_home || cards_with_local_logs.contains(cid))
                    && !ambiguous_cards_any.contains(cid);
            if has_unambiguous_local_presence {
                card.account_today_tokens = Some(0);
                card.account_today_date = Some(today_local.clone());
                card.account_today_source = Some(ACCOUNT_TODAY_SOURCE_LOCAL_JSONL.into());
            } else {
                card.account_today_tokens = None;
                card.account_today_date = None;
                card.account_today_source = None;
            }
        }
    }

    tracker_changed
}

enum DailyResolve {
    Card(usize),
    Ambiguous(Vec<usize>),
    Unresolved,
}

#[allow(clippy::too_many_arguments)]
fn resolve_daily_anchor(
    anchor: Option<&DailyAnchor>,
    entry_home_hash: &str,
    card_metas: &[CardMeta],
    clusters: &[MergedCluster],
    cluster_attr: &[(Attribution, bool)],
    pass1_own_resets: &HashMap<(usize, i64), Vec<i64>>,
    home_owner: &HashMap<String, String>,
    mixed_homes: &HashSet<String>,
) -> DailyResolve {
    if let Some(anc) = anchor {
        let homes = [entry_home_hash];
        let is_foreign_loose = |mi: usize| -> bool {
            let cid = card_metas[mi].canonical_id.as_str();
            home_owner
                .get(entry_home_hash)
                .is_some_and(|o| o != cid)
                && pass1_own_resets
                    .get(&(mi, anc.window_secs))
                    .is_some_and(|own| {
                        own.iter().any(|&own_ra| {
                            let d = (own_ra - anc.resets_at_epoch).abs();
                            d > TIGHT_RESET_TOLERANCE_SECS && d <= RESET_TOLERANCE_SECS
                        }) && own.iter().all(|&own_ra| {
                            (own_ra - anc.resets_at_epoch).abs() > TIGHT_RESET_TOLERANCE_SECS
                        })
                    })
        };
        // Check Priority 1 directly against current card windows first so collisions are caught immediately,
        // applying the exact same foreign-home loose-drift rejection as Pass 1.
        match match_cards_for_window(
            card_metas,
            anc.window_secs,
            anc.resets_at_epoch,
            anc.plan.as_deref(),
            true,
            &homes,
            home_owner,
        ) {
            MatchResolution::Unique(mi) => {
                if !is_foreign_loose(mi) {
                    return DailyResolve::Card(mi);
                }
            }
            MatchResolution::Ambiguous(mis) => return DailyResolve::Ambiguous(mis),
            MatchResolution::None => {}
        }

        // Next check already-resolved clusters matching this anchor (preserving colliding indices & home conflicts).
        let mut card_hits: HashMap<usize, i64> = HashMap::new();
        let mut ambig_cards: Vec<usize> = Vec::new();
        let mut near_ambig = false;
        let mut any_ambig = false;
        for (ci, cl) in clusters.iter().enumerate() {
            if cl.window_secs != anc.window_secs
                || !plans_compatible(cl.plan.as_deref(), anc.plan.as_deref())
            {
                continue;
            }
            let diff = (cl.resets_at_epoch - anc.resets_at_epoch).abs();
            if diff > RESET_TOLERANCE_SECS {
                continue;
            }
            match &cluster_attr[ci].0 {
                Attribution::Card(mi) => {
                    if !is_foreign_loose(*mi) {
                        card_hits
                            .entry(*mi)
                            .and_modify(|prev| *prev = (*prev).min(diff))
                            .or_insert(diff);
                    }
                }
                Attribution::Ambiguous(mis) | Attribution::HomeConflict(mis) => {
                    any_ambig = true;
                    if diff <= DISAMBIGUATION_GAP_SECS {
                        near_ambig = true;
                    }
                    for &mi in mis {
                        if !ambig_cards.contains(&mi) {
                            ambig_cards.push(mi);
                        }
                    }
                }
                Attribution::Unresolved | Attribution::RejectedForeign => {}
            }
        }
        let card_hit_vec: Vec<(usize, i64)> = card_hits.into_iter().collect();
        let has_tight_card = card_hit_vec
            .iter()
            .any(|&(_, d)| d <= TIGHT_RESET_TOLERANCE_SECS);
        if near_ambig || (any_ambig && !has_tight_card) {
            for (mi, _) in card_hit_vec {
                if !ambig_cards.contains(&mi) {
                    ambig_cards.push(mi);
                }
            }
            if !ambig_cards.is_empty() {
                return DailyResolve::Ambiguous(ambig_cards);
            }
            return DailyResolve::Unresolved;
        }
        match disambiguate_card_matches(&card_hit_vec, &homes, card_metas, home_owner, false) {
            MatchResolution::Unique(mi) => return DailyResolve::Card(mi),
            MatchResolution::Ambiguous(mis) => return DailyResolve::Ambiguous(mis),
            MatchResolution::None => {}
        }

        // Priority 2 fallback against known historical resets (also enforcing foreign-loose guard).
        match match_cards_for_window(
            card_metas,
            anc.window_secs,
            anc.resets_at_epoch,
            anc.plan.as_deref(),
            false,
            &homes,
            home_owner,
        ) {
            MatchResolution::Unique(mi) => {
                if !is_foreign_loose(mi) {
                    return DailyResolve::Card(mi);
                }
            }
            MatchResolution::Ambiguous(mis) => return DailyResolve::Ambiguous(mis),
            MatchResolution::None => {}
        }
    }

    // Priority 3: non-mixed single-owner home fallback.
    if !mixed_homes.contains(entry_home_hash) {
        if let Some(owner_sel) = home_owner.get(entry_home_hash) {
            let plan = anchor.and_then(|a| a.plan.as_deref());
            let matches: Vec<usize> = card_metas
                .iter()
                .enumerate()
                .filter(|(_, cm)| {
                    cm.canonical_id == *owner_sel && plans_compatible(cm.plan.as_deref(), plan)
                })
                .map(|(mi, _)| mi)
                .collect();
            if matches.len() == 1 {
                return DailyResolve::Card(matches[0]);
            }
        }
    }
    DailyResolve::Unresolved
}

fn cluster_window_cycles(
    files: &[FileTelemetry],
    home_owner: &HashMap<String, String>,
) -> Vec<MergedCluster> {
    let mut raw: Vec<(&FileWindowCycle, &str)> = Vec::new();
    for entry in files {
        for cyc in &entry.window_cycles {
            if cyc.window_secs > 0 && cyc.resets_at_epoch > 0 {
                raw.push((cyc, entry.home_hash.as_str()));
            }
        }
    }
    raw.sort_by(|a, b| {
        a.0.window_secs
            .cmp(&b.0.window_secs)
            .then_with(|| a.0.resets_at_epoch.cmp(&b.0.resets_at_epoch))
    });

    let mut clusters: Vec<MergedCluster> = Vec::new();
    for (cyc, hh) in raw {
        let cyc_owner = home_owner.get(hh).map(String::as_str);
        let cyc_locked = cyc.effective_max_seen_pct() > 0;
        let cyc_weight = cycle_non_overflow_tokens(&cyc.buckets);
        // Pre-cluster only within tight (`±5s`) locked-reset jitter so distinct accounts started
        // 10-120s apart in the same or switched home are never merged before attribution; same-card
        // clusters with wider pre-lock/blip spread are merged in `merged_attributed` after Pass 1/2.
        let target = clusters.iter_mut().rev().find(|cl| {
            cl.window_secs == cyc.window_secs
                && (cl.resets_at_epoch - cyc.resets_at_epoch).abs() <= TIGHT_RESET_TOLERANCE_SECS
                && plans_compatible(cl.plan.as_deref(), cyc.plan.as_deref())
                && !cl.home_hashes.iter().any(|existing_hh| {
                    match (home_owner.get(existing_hh).map(String::as_str), cyc_owner) {
                        (Some(o1), Some(o2)) => o1 != o2,
                        _ => false,
                    }
                })
        });
        if let Some(cl) = target {
            cl.absorb_anchor(cyc.resets_at_epoch, cyc_locked, cyc_weight);
            if cl.plan.is_none() && cyc.plan.is_some() {
                cl.plan = cyc.plan.clone();
            }
            cl.seen_mask |= cyc.seen_mask();
            cl.home_hashes.insert(hh.to_string());
            for b in &cyc.buckets {
                if b.tokens <= 0 || b.pct > 100 {
                    continue;
                }
                match cl.buckets.iter_mut().find(|x| x.pct == b.pct) {
                    Some(existing) => existing.merge_bucket(b),
                    None => cl.buckets.push(b.clone()),
                }
            }
        } else {
            let mut hset = HashSet::new();
            hset.insert(hh.to_string());
            clusters.push(MergedCluster {
                window_secs: cyc.window_secs,
                resets_at_epoch: cyc.resets_at_epoch,
                anchor_locked: cyc_locked,
                anchor_weight: cyc_weight,
                plan: cyc.plan.clone(),
                seen_mask: cyc.seen_mask(),
                buckets: cyc.buckets.clone(),
                home_hashes: hset,
            });
        }
    }
    clusters
}

fn window_label_from_secs(secs: i64) -> String {
    match secs {
        18_000 => "5h".into(),
        604_800 => "7d".into(),
        2_592_000 => "30d".into(),
        s if s > 0 && s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s > 0 && s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s > 0 && s % 60 == 0 => format!("{}m", s / 60),
        _ => "other".into(),
    }
}

fn load_calibration_cache(path: &Path) -> (CalibrationCacheDoc, bool) {
    const MAX_CAL_CACHE_BYTES: u64 = 64 * 1024 * 1024;
    let empty = || CalibrationCacheDoc {
        schema_version: CALIBRATION_CACHE_SCHEMA,
        files: BTreeMap::new(),
    };
    let Ok(file) = File::open(path) else {
        return (empty(), true);
    };
    if file
        .metadata()
        .is_ok_and(|m| m.len() > MAX_CAL_CACHE_BYTES)
    {
        return (empty(), true);
    }
    let reader = BufReader::with_capacity(64 * 1024, file.take(MAX_CAL_CACHE_BYTES));
    match serde_json::from_reader::<_, CalibrationCacheDoc>(reader) {
        Ok(doc) if doc.schema_version == CALIBRATION_CACHE_SCHEMA => (doc, false),
        _ => (empty(), true),
    }
}

fn save_calibration_cache(path: &Path, doc: &CalibrationCacheDoc) -> bool {
    let Ok(_lock) = FileLock::acquire(path, std::time::Duration::from_secs(3)) else {
        return false;
    };
    let Ok(bytes) = serde_json::to_vec(doc) else {
        return false;
    };
    atomic_write_unlocked(path, &bytes).is_ok()
}

fn parse_rl_window(node: Option<&Value>) -> Option<(i64, i64, u8)> {
    let obj = node?.as_object()?;
    let secs_f = obj
        .get("limit_window_seconds")
        .and_then(|v| v.as_f64())
        .or_else(|| {
            obj.get("window_minutes")
                .and_then(|v| v.as_f64())
                .map(|m| m * 60.0)
        })
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= (366.0 * 86_400.0))?;
    let secs = secs_f.round() as i64;
    if secs <= 0 {
        return None;
    }
    let resets_at = parse_ts(obj.get("resets_at").or_else(|| obj.get("reset_at")))
        .map(|dt| dt.timestamp())?;
    if resets_at <= 0 {
        return None;
    }
    let used = obj
        .get("used_percent")
        .or_else(|| obj.get("used_percentage"))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))?;
    let pct = used.round().clamp(0.0, 100.0) as u8;
    Some((secs, resets_at, pct))
}

#[allow(clippy::too_many_arguments)]
fn scan_codex_calibration_file(
    path: &Path,
    length: i64,
    ticks: i64,
    home_hash: String,
    previous: Option<&CalibrationFileEntry>,
    session_paths: &HashMap<String, (&Path, u64)>,
    extended_sessions: &mut Option<HashMap<String, (PathBuf, u64)>>,
    homes: &[PathBuf],
    now: DateTime<Utc>,
    event_cutoff: DateTime<Utc>,
) -> Option<CalibrationFileEntry> {
    if length < 0 {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let prior = previous.filter(|p| {
        p.home_hash == home_hash
            && p.length > 0
            && length > p.length
            && p.scanned_length == p.length
            && (!p.is_fork || p.fork_replay_cleared)
            && p.has_data
            && p.saw_token_event
            && p.last_total > 0
    });

    let mut start = 0i64;
    if let Some(p) = prior {
        if file.seek(SeekFrom::Start((p.length - 1) as u64)).is_ok() {
            let mut last = [0u8];
            if file.read_exact(&mut last).is_ok() && last[0] == b'\n' {
                start = p.length;
            }
        }
    }
    let prior = prior.filter(|_| start != 0);
    file.seek(SeekFrom::Start(start as u64)).ok()?;
    let budget = length.saturating_sub(start).max(0) as u64;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(budget));

    let fork_meta = if prior.is_none() {
        read_codex_fork_meta(path)
    } else {
        None
    };
    let parent_inherited = fork_meta.as_ref().and_then(|(parent_id, forked_at)| {
        let pid_l = parent_id.to_ascii_lowercase();
        let ts = (*forked_at)?;
        if let Some(&(parent_path, _)) = session_paths.get(&pid_l) {
            return read_parent_baseline_at(parent_path, ts);
        }
        // Lazy 90-day fallback parent lookup matching `ledger.rs` so forks of >21d parents never drop.
        let ext = extended_sessions.get_or_insert_with(|| {
            let mut map: HashMap<String, (PathBuf, u64)> = HashMap::new();
            let ext_cut = now - Duration::days(FORK_PARENT_FALLBACK_WINDOW_DAYS);
            for home in homes {
                for folder in ["sessions", "archived_sessions"] {
                    collect_recent_jsonl(&home.join(folder), ext_cut, None, 4, &mut |p, _, len| {
                        if let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) {
                            if let Some(sid) = session_id_from_filename(&name) {
                                let sid_l = sid.to_ascii_lowercase();
                                if map.get(&sid_l).is_none_or(|(_, pl)| len > *pl) {
                                    map.insert(sid_l, (p, len));
                                }
                            }
                        }
                    });
                }
            }
            map
        });
        let (parent_path, _) = ext.get(&pid_l)?;
        read_parent_baseline_at(parent_path, ts)
    });

    let is_fork = prior.map_or(fork_meta.is_some(), |p| p.is_fork);
    let mut fork_replay_cleared = prior.map_or(!is_fork, |p| p.fork_replay_cleared);
    let mut inter_agent_cleared = prior.map_or(!is_fork, |p| p.inter_agent_cleared);
    let mut has_data = prior.map_or(parent_inherited.is_some(), |p| p.has_data);
    let mut saw_token_event = prior.map_or(false, |p| p.saw_token_event);
    let mut last_total = prior.map_or(parent_inherited.map(|x| x.0).unwrap_or(0), |p| p.last_total);
    let mut last_input = prior.map_or(parent_inherited.map(|x| x.1).unwrap_or(0), |p| p.last_input);
    let mut last_cached = prior.map_or(parent_inherited.map(|x| x.2).unwrap_or(0), |p| p.last_cached);
    let mut last_cw = prior.map_or(parent_inherited.map(|x| x.3).unwrap_or(0), |p| p.last_cw);
    let mut current_model = prior.and_then(|p| p.current_model.clone());
    let mut current_tier = prior
        .map(|p| p.current_tier.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "standard".into());
    let mut last_main_anchor = prior.and_then(|p| p.last_main_anchor.clone());
    let mut daily_rows = prior.map(|p| p.daily_rows.clone()).unwrap_or_default();
    let mut window_cycles = prior.map(|p| p.window_cycles.clone()).unwrap_or_default();
    let mut replay: Option<(i64, i64, i64, i64)> = None;
    let mut fallback_records: HashMap<String, (DateTime<Utc>, i64)> = HashMap::new();

    const MAX_CAL_LINE_BYTES: usize = 4 * 1024 * 1024;
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut idx = 0usize;
    loop {
        raw_buf.clear();
        if raw_buf.capacity() > 64 * 1024 {
            raw_buf.shrink_to(4096);
        }
        let mut discarding = false;
        let mut total_read = 0usize;
        loop {
            let chunk = match reader.fill_buf() {
                Ok(b) if b.is_empty() => break,
                Ok(b) => b,
                Err(_) => {
                    total_read = 0;
                    break;
                }
            };
            let nl = chunk.iter().position(|&b| b == b'\n');
            let take = nl.map_or(chunk.len(), |i| i + 1);
            total_read += take;
            if !discarding {
                if raw_buf.len().saturating_add(take) > MAX_CAL_LINE_BYTES
                    || raw_buf.try_reserve(take).is_err()
                {
                    raw_buf.clear();
                    raw_buf.shrink_to(4096);
                    discarding = true;
                } else {
                    raw_buf.extend_from_slice(&chunk[..take]);
                }
            }
            reader.consume(take);
            if nl.is_some() {
                break;
            }
        }
        if total_read == 0 {
            break;
        }
        let line_idx = idx;
        idx += 1;
        if discarding {
            continue;
        }
        let line = String::from_utf8_lossy(&raw_buf);
        if !line.contains("\"token_count\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"token_usage_record\"")
            && !line.contains("\"inter_agent_communication_metadata\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if rtype == "inter_agent_communication_metadata" {
            fallback_records.clear();
            if is_fork && !inter_agent_cleared {
                if let Some((all, input, cached, cw)) = replay {
                    last_total = all;
                    last_input = input;
                    last_cached = cached;
                    last_cw = cw;
                    has_data = true;
                }
                daily_rows.clear();
                window_cycles.clear();
                inter_agent_cleared = true;
                fork_replay_cleared = true;
            }
            continue;
        }
        let payload = v.get("payload").unwrap_or(&v);
        if rtype == "token_usage_record" && !saw_token_event {
            if let (Some(ts), Some(usage)) = (parse_ts(v.get("timestamp")), payload.get("usage")) {
                let id = payload
                    .get("response_id")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("r:{s}"))
                    .unwrap_or_else(|| format!("line:{line_idx}"));
                let inp = json_i64(usage, "input_tokens").unwrap_or(0).max(0);
                let out = json_i64(usage, "output_tokens").unwrap_or(0).max(0);
                let tot = inp.saturating_add(out);
                if tot > 0 {
                    fallback_records.insert(id, (ts, tot));
                }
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

        let Some(info) = payload.get("info") else {
            continue;
        };
        let Some(tot) = info.get("total_token_usage") else {
            continue;
        };
        let Some(t_all) = json_i64(tot, "total_tokens") else {
            continue;
        };
        let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
        let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
        let t_cw = json_i64(tot, "cache_write_input_tokens")
            .or_else(|| json_i64(tot, "cache_creation_input_tokens"))
            .unwrap_or(0);
        let last = info.get("last_token_usage");
        let last_turn_in = last.and_then(|l| json_i64(l, "input_tokens")).unwrap_or(0);

        if !inter_agent_cleared {
            replay = Some((t_all, t_in, t_cached, t_cw));
        }
        if let Some((p_all, _, _, _)) = parent_inherited.filter(|_| !fork_replay_cleared) {
            if t_all <= p_all {
                saw_token_event = true;
                last_total = last_total.max(t_all);
                last_input = last_input.max(t_in);
                last_cached = last_cached.max(t_cached);
                last_cw = last_cw.max(t_cw);
                continue;
            }
            // Past parent baseline: ordinary user fork can safely resume incrementally on future appends,
            // while subagent forks still retain `inter_agent_cleared == false` until their handoff marker.
            fork_replay_cleared = true;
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

        has_data = true;
        saw_token_event = true;
        last_total = t_all;
        last_input = t_in;
        last_cached = t_cached;
        last_cw = t_cw;

        let event_ts = parse_ts(v.get("timestamp"));
        let in_window = event_ts.is_some_and(|ts| ts >= event_cutoff);

        let event_usd = if in_window && delta_all > 0 {
            estimate_usage_usd(
                current_model.as_deref(),
                &current_tier,
                is_lc,
                delta_in,
                delta_cached,
                delta_cw,
                delta_out,
                None,
            )
        } else {
            None
        };

        let mut event_anchor: Option<DailyAnchor> = None;
        if let Some(rl) = payload.get("rate_limits").filter(|x| x.is_object()) {
            let is_main_codex = rl
                .get("limit_id")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("codex"));
            if is_main_codex {
                let plan = normalize_plan(rl.get("plan_type").and_then(|x| x.as_str()));
                let mut parsed_wins: Vec<(i64, i64, u8)> = Vec::with_capacity(2);
                for key in ["primary", "secondary"] {
                    if let Some(w) = parse_rl_window(rl.get(key)) {
                        if !parsed_wins.iter().any(|x| x.0 == w.0) {
                            parsed_wins.push(w);
                        }
                    }
                }
                let mut canonical_wins: Vec<(i64, i64)> = Vec::with_capacity(parsed_wins.len());
                if in_window {
                    let event_ts_epoch = event_ts.map(|t| t.timestamp()).unwrap_or(0);
                    for &(wsec, resets_at_epoch, pct) in &parsed_wins {
                        if resets_at_epoch < event_cutoff.timestamp() {
                            continue;
                        }
                        // Match strictly by closest tight (`<= 5s`) reset first so distinct accounts
                        // or mid-cycle forward-drifted headers never cross-merge at scan time;
                        // only snap a pre-lock `0%` cycle within `<= 120s` (closest) so `-8s/-15s`
                        // pre-lock ticks converge onto the locked cycle anchor.
                        let find_closest = |tol: i64, require_zero: bool| -> Option<usize> {
                            window_cycles
                                .iter()
                                .enumerate()
                                .filter(|(_, c)| {
                                    c.window_secs == wsec
                                        && (!require_zero || c.effective_max_seen_pct() == 0)
                                        && (c.resets_at_epoch - resets_at_epoch).abs() <= tol
                                        && plans_compatible(c.plan.as_deref(), plan.as_deref())
                                })
                                .min_by_key(|(idx, c)| {
                                    (
                                        (c.resets_at_epoch - resets_at_epoch).abs(),
                                        std::cmp::Reverse(*idx),
                                    )
                                })
                                .map(|(idx, _)| idx)
                        };
                        let existing_idx = find_closest(TIGHT_RESET_TOLERANCE_SECS, false)
                            .or_else(|| find_closest(RESET_TOLERANCE_SECS, true));
                        let cyc = match existing_idx {
                            Some(pos)
                                if pct.saturating_add(5)
                                    < window_cycles[pos].effective_max_seen_pct() =>
                            {
                                // Early refill on the same tight `resets_at`: discard pre-refill
                                // buckets so the post-refill segment starts cleanly without doubling.
                                window_cycles[pos] = FileWindowCycle {
                                    window_secs: wsec,
                                    resets_at_epoch,
                                    plan: plan.clone().or_else(|| window_cycles[pos].plan.clone()),
                                    seen_mask_lo: 0,
                                    seen_mask_hi: 0,
                                    max_seen_pct: 0,
                                    first_ts: 0,
                                    last_ts: 0,
                                    buckets: Vec::new(),
                                };
                                &mut window_cycles[pos]
                            }
                            Some(pos) => {
                                let prev_max = window_cycles[pos].effective_max_seen_pct();
                                let old_reset = window_cycles[pos].resets_at_epoch;
                                // Snap pre-lock `0%` rolling timestamp (e.g. 8-15s early) to the
                                // real locked `resets_at` once `pct > 0` or a newer `0%` tick arrives.
                                if prev_max == 0
                                    && (pct > 0 || resets_at_epoch > old_reset)
                                    && old_reset != resets_at_epoch
                                {
                                    window_cycles[pos].resets_at_epoch = resets_at_epoch;
                                    for row in &mut daily_rows {
                                        if let Some(a) = row.anchor.as_mut()
                                            && a.window_secs == wsec
                                            && a.resets_at_epoch == old_reset
                                            && plans_compatible(a.plan.as_deref(), plan.as_deref())
                                        {
                                            a.resets_at_epoch = resets_at_epoch;
                                        }
                                    }
                                }
                                if window_cycles[pos].plan.is_none() && plan.is_some() {
                                    window_cycles[pos].plan = plan.clone();
                                }
                                &mut window_cycles[pos]
                            }
                            None => {
                                let pos = window_cycles.len();
                                window_cycles.push(FileWindowCycle {
                                    window_secs: wsec,
                                    resets_at_epoch,
                                    plan: plan.clone(),
                                    seen_mask_lo: 0,
                                    seen_mask_hi: 0,
                                    max_seen_pct: 0,
                                    first_ts: 0,
                                    last_ts: 0,
                                    buckets: Vec::new(),
                                });
                                &mut window_cycles[pos]
                            }
                        };
                        cyc.mark_seen(pct);
                        cyc.record_ts(event_ts_epoch);
                        if delta_all > 0 {
                            let bucket_model =
                                normalize_bucket_model_key(current_model.as_deref(), &current_tier);
                            cyc.add_delta(pct, delta_all, event_usd, bucket_model.as_deref());
                        }
                        canonical_wins.push((wsec, cyc.resets_at_epoch));
                    }
                }
                // Pick widest window (7d preferred over 5h) using the cycle's canonical locked
                // `resets_at_epoch` so stale-header blips do not fragment daily attribution.
                let widest = canonical_wins
                    .iter()
                    .copied()
                    .max_by_key(|x| x.0)
                    .or_else(|| parsed_wins.iter().max_by_key(|x| x.0).map(|&(w, r, _)| (w, r)));
                if let Some((wsec, resets_at_epoch)) = widest {
                    let anc = DailyAnchor {
                        window_secs: wsec,
                        resets_at_epoch,
                        plan,
                    };
                    last_main_anchor = Some(anc.clone());
                    event_anchor = Some(anc);
                }
            }
        }

        if in_window && delta_all > 0 {
            if let Some(ts) = event_ts {
                let day = ts.with_timezone(&Local).format("%Y-%m-%d").to_string();
                let anc = event_anchor.or_else(|| last_main_anchor.clone());
                add_daily_row(&mut daily_rows, day, anc, delta_all);
            }
        }
    }

    if is_fork && !fork_replay_cleared && parent_inherited.is_none() {
        // Cache sentinel `(length, ticks)` with zero rows so unresolvable orphan forks are not
        // re-scanned from byte 0 on every 30s tick while unchanged (`has_data = false` rescans on append).
        return Some(CalibrationFileEntry {
            length,
            last_write_utc_ticks: ticks,
            home_hash,
            scanned_length: length,
            is_fork: true,
            fork_replay_cleared: false,
            inter_agent_cleared: false,
            has_data: false,
            saw_token_event: false,
            last_total: 0,
            last_input: 0,
            last_cached: 0,
            last_cw: 0,
            current_model: None,
            current_tier: String::new(),
            last_main_anchor: None,
            daily_rows: Vec::new(),
            window_cycles: Vec::new(),
        });
    }

    if !saw_token_event && !is_fork {
        for (ts, tok) in fallback_records.into_values() {
            if ts < event_cutoff {
                continue;
            }
            let day = ts.with_timezone(&Local).format("%Y-%m-%d").to_string();
            add_daily_row(&mut daily_rows, day, None, tok);
        }
    }

    Some(CalibrationFileEntry {
        length,
        last_write_utc_ticks: ticks,
        home_hash,
        scanned_length: length,
        is_fork,
        fork_replay_cleared,
        inter_agent_cleared,
        has_data,
        saw_token_event,
        last_total,
        last_input,
        last_cached,
        last_cw,
        current_model,
        current_tier,
        last_main_anchor,
        daily_rows,
        window_cycles,
    })
}

fn add_daily_row(
    rows: &mut Vec<DailyAttributedRow>,
    local_date: String,
    anchor: Option<DailyAnchor>,
    tokens: i64,
) {
    if tokens <= 0 {
        return;
    }
    if let Some(existing) = rows.iter_mut().find(|r| {
        r.local_date == local_date
            && match (&r.anchor, &anchor) {
                (Some(a), Some(b)) => a.matches(b),
                (None, None) => true,
                _ => false,
            }
    }) {
        existing.tokens = existing.tokens.saturating_add(tokens);
    } else {
        rows.push(DailyAttributedRow {
            local_date,
            anchor,
            tokens,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::QuotaWindow;

    fn mk_bucket(pct: u8, tokens: i64, usd: f64, unpriced: i64) -> PctBucket {
        PctBucket {
            pct,
            tokens,
            priced_usd: usd,
            unpriced_tokens: unpriced,
            model_key: None,
            mixed_models: false,
        }
    }

    fn mask_from(pcts: &[u8]) -> u128 {
        let mut m = 0u128;
        for &p in pcts {
            m |= 1u128 << p;
        }
        m
    }

    #[test]
    fn zero_to_one_lag_spike_produces_no_capacity_estimate() {
        let mask = mask_from(&[0, 1]);
        let buckets = vec![mk_bucket(1, 368_500_000, 709.82, 0)];
        let eval = evaluate_closed_buckets(mask, &buckets);
        assert_eq!(eval.closed_span_percent, 0);
        assert_eq!(eval.current_capacity_tokens, None);
        assert_eq!(eval.current_capacity_usd, None);
        assert!(!eval.archivable);
    }

    #[test]
    fn credits_overflow_at_100_percent_is_never_included_or_archived() {
        // 93..=100 observed, huge 3.04B tokens dumped at 100% (credits overflow).
        let mask = mask_from(&[93, 94, 95, 96, 97, 98, 99, 100]);
        let buckets = vec![
            mk_bucket(94, 40_000_000, 75.0, 0),
            mk_bucket(95, 40_000_000, 75.0, 0),
            mk_bucket(96, 40_000_000, 75.0, 0),
            mk_bucket(97, 40_000_000, 75.0, 0),
            mk_bucket(98, 40_000_000, 75.0, 0),
            mk_bucket(99, 40_000_000, 75.0, 0),
            mk_bucket(100, 3_040_000_000, 6_000.0, 0),
        ];
        let eval = evaluate_closed_buckets(mask, &buckets);
        // Only interior closed buckets 94..=99 (d = 6) count; bucket 100 is strictly excluded!
        assert_eq!(eval.closed_span_percent, 6);
        assert_eq!(eval.current_capacity_tokens, Some(4_000_000_000));
        assert_eq!(eval.current_capacity_usd, Some(7_500.0));
        assert!(eval.preliminary);
        assert!(!eval.archivable);
        // Even if only 93 and 100 were observed (no closed buckets), nothing is produced.
        let sparse = evaluate_closed_buckets(
            mask_from(&[93, 100]),
            &[mk_bucket(100, 3_040_000_000, 6_000.0, 0)],
        );
        assert_eq!(sparse.closed_span_percent, 0);
        assert_eq!(sparse.current_capacity_tokens, None);
        assert!(!sparse.archivable);
    }

    #[test]
    fn five_percent_clean_buckets_give_preliminary_estimate_and_bounds_without_archiving() {
        let mask = mask_from(&[0, 1, 2, 3, 4, 5, 6]);
        let buckets: Vec<PctBucket> = (1..=5)
            .map(|k| mk_bucket(k, 57_000_000, 110.0, 0))
            .collect();
        let eval = evaluate_closed_buckets(mask, &buckets);
        assert_eq!(eval.closed_span_percent, 5);
        assert_eq!(eval.closed_runs, 1);
        assert!(eval.preliminary);
        assert!(!eval.archivable);
        assert_eq!(eval.current_capacity_tokens, Some(5_700_000_000));
        assert_eq!(eval.capacity_tokens_min, Some(4_750_000_000)); // 285M * 100 / 6
        assert_eq!(eval.capacity_tokens_max, Some(7_125_000_000)); // 285M * 100 / 4
        assert_eq!(eval.current_capacity_usd, Some(11_000.0));
        assert_eq!(eval.capacity_usd_min, Some(9_166.67));
        assert_eq!(eval.capacity_usd_max, Some(13_750.0));
    }

    #[test]
    fn fifteen_percent_clean_buckets_give_formal_archivable_tokens_and_usd() {
        let pcts: Vec<u8> = (0..=16).collect();
        let mask = mask_from(&pcts);
        let buckets: Vec<PctBucket> = (1..=15)
            .map(|k| mk_bucket(k, 57_000_000, 110.0, 0))
            .collect();
        let eval = evaluate_closed_buckets(mask, &buckets);
        assert_eq!(eval.closed_span_percent, 15);
        assert!(!eval.preliminary);
        assert!(eval.archivable);
        assert_eq!(eval.current_capacity_tokens, Some(5_700_000_000));
        assert_eq!(eval.current_capacity_usd, Some(11_000.0));
        assert_eq!(eval.capacity_tokens_min, Some(5_343_750_000)); // 855M * 100 / 16
        assert_eq!(eval.capacity_tokens_max, Some(6_107_142_857)); // 855M * 100 / 14
    }

    #[test]
    fn three_segment_outlier_is_rejected() {
        let pcts: Vec<u8> = (0..=16).collect();
        let mask = mask_from(&pcts);
        let mut buckets = Vec::new();
        for k in 1..=5 {
            buckets.push(mk_bucket(k, 57_000_000, 110.0, 0));
        }
        for k in 6..=10 {
            buckets.push(mk_bucket(k, 608_000_000, 1_200.0, 0)); // 10x spike in middle segment
        }
        for k in 11..=15 {
            buckets.push(mk_bucket(k, 57_000_000, 110.0, 0));
        }
        let eval = evaluate_closed_buckets(mask, &buckets);
        assert_eq!(eval.closed_span_percent, 15);
        assert_eq!(eval.current_capacity_tokens, None);
        assert_eq!(eval.current_capacity_usd, None);
        assert!(!eval.archivable);
    }

    #[test]
    fn unpriced_model_reports_tokens_without_fabricating_usd() {
        let pcts: Vec<u8> = (0..=16).collect();
        let mask = mask_from(&pcts);
        let buckets: Vec<PctBucket> = (1..=15)
            .map(|k| mk_bucket(k, 57_000_000, 0.0, 57_000_000))
            .collect();
        let eval = evaluate_closed_buckets(mask, &buckets);
        assert_eq!(eval.current_capacity_tokens, Some(5_700_000_000));
        assert_eq!(eval.current_capacity_usd, None);
        assert!(eval.archivable);
    }

    fn test_paths(root: &Path, codex_home: PathBuf) -> AppPaths {
        AppPaths {
            data_dir: root.join("data"),
            isolated_data_root: true,
            cockpit_dir: root.join("cockpit"),
            codex_home,
            agy_dir: root.join("agy"),
            cockpit_agy_root: root.join("cockpit-agy"),
            claude_dir: root.join("claude"),
            grok_dir: root.join("grok"),
            bridge_registry: root.join("bridge").join("instances.json"),
        }
    }

    fn mk_card(selector: &str, reset: DateTime<Utc>, plan: &str) -> QuotaCard {
        QuotaCard {
            key: selector.into(),
            provider: "codex".into(),
            label: "Codex".into(),
            badge: Some(plan.into()),
            accent: "#45bfa3".into(),
            active: true,
            account_hint: None,
            selector: Some(selector.into()),
            identity_hash: None,
            source: "local".into(),
            windows: vec![QuotaWindow {
                label: "7d".into(),
                used_percent: Some(20.0),
                resets_at: Some(reset),
                duration_seconds: 604_800,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            }],
            balance_text: None,
            credits_balance: None,
            subscription_active_until: None,
            benefits: Default::default(),
            reset_cards: None,
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            captured_at: Some(Utc::now()),
            attempted_at: Some(Utc::now()),
            error: None,
        }
    }

    #[test]
    fn ambiguous_identical_reset_is_never_attributed_and_local_midnight_separates_days() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-{}", uuid::Uuid::new_v4().simple()));
        let home = root.join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let paths = test_paths(&root, home.clone());
        fs::create_dir_all(&paths.data_dir).unwrap();

        let now = Utc::now();
        let local_today_noon = now
            .with_timezone(&Local)
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let local_yesterday_late = local_today_noon - Duration::hours(14);
        let reset_same = now + Duration::days(5);
        let reset_unique = now + Duration::days(6);

        // Write auth.json for account A.
        fs::write(
            home.join("auth.json"),
            r#"{"tokens":{"access_token":"tok","account_id":"acct-unique"}}"#,
        )
        .unwrap();
        let sel_unique = codex_account_selector("acct-unique");

        // Rollout 1: unique reset -> 16 closed ticks today + 1 yesterday tick (must only count today in accountTodayTokens!).
        let mut lines = Vec::new();
        lines.push(serde_json::json!({
            "timestamp": local_yesterday_late.to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-5.4", "service_tier": "standard" }
        })
        .to_string());
        let mut cum_in = 0i64;
        let mut cum_cached = 0i64;
        let mut cum_all = 0i64;
        // Yesterday turn at used=0 (10M tokens).
        cum_in += 9_000_000;
        cum_cached += 8_000_000;
        cum_all += 10_000_000;
        lines.push(serde_json::json!({
            "timestamp": local_yesterday_late.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "total_tokens": cum_all,
                        "input_tokens": cum_in,
                        "cached_input_tokens": cum_cached
                    },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 0.0, "window_minutes": 10080, "resets_at": reset_unique.timestamp() }
                }
            }
        })
        .to_string());
        // Today turns from used=1..=16 (each 50M tokens -> 16 * 50M = 800M today; closed buckets 1..=15 -> 15 * 50M = 750M -> 5.00B 100% cap).
        for pct in 1..=16 {
            cum_in += 45_000_000;
            cum_cached += 40_000_000;
            cum_all += 50_000_000;
            lines.push(serde_json::json!({
                "timestamp": (local_today_noon + Duration::seconds(pct as i64)).to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "total_tokens": cum_all,
                            "input_tokens": cum_in,
                            "cached_input_tokens": cum_cached
                        },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": pct as f64, "window_minutes": 10080, "resets_at": reset_unique.timestamp() + (pct % 2) as i64 }
                    }
                }
            })
            .to_string());
        }
        fs::write(sessions.join("rollout-unique.jsonl"), lines.join("\n") + "\n").unwrap();

        // Rollout 2: ambiguous reset shared by two cards -> MUST remain unattributed!
        let ambig_line = serde_json::json!({
            "timestamp": local_today_noon.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 99_000_000, "input_tokens": 90_000_000, "cached_input_tokens": 80_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 5.0, "window_minutes": 10080, "resets_at": reset_same.timestamp() }
                }
            }
        })
        .to_string();
        fs::write(sessions.join("rollout-ambig.jsonl"), ambig_line + "\n").unwrap();

        let mut cards = vec![
            mk_card(&sel_unique, reset_unique, "pro"),
            mk_card("codex.ambig1", reset_same, "pro"),
            mk_card("codex.ambig2", reset_same + Duration::seconds(30), "pro"),
        ];
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let changed = refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now);
        assert!(changed);

        // Unique card: today's 800M ONLY (yesterday's 10M excluded!), source == local-jsonl.
        assert_eq!(cards[0].account_today_tokens, Some(800_000_000));
        assert_eq!(cards[0].account_today_source.as_deref(), Some("local-jsonl"));
        assert_eq!(cards[0].account_today_tokens_for(now), Some(800_000_000));

        // Ambiguous cards: NEVER misattributed!
        assert_eq!(cards[1].account_today_tokens, None);
        assert_eq!(cards[2].account_today_tokens, None);

        // Closed-bucket estimate on unique card: 15 closed buckets (1..=15) * 50M = 750M -> 5.00B capacity, archived in calibration!
        let est = tracker
            .estimate_for(&sel_unique, Some(&sel_unique), "7d", 604_800, Some(reset_unique))
            .expect("closed-bucket estimate");
        assert_eq!(est.source, "jsonl-closed-bucket");
        assert_eq!(est.observed_span_percent, 15.0);
        assert_eq!(est.current_capacity_tokens, Some(5_000_000_000));
        assert_eq!(est.median_capacity_tokens, Some(5_000_000_000));
        assert_eq!(est.calibrated_cycles, 1);
        assert!(!est.preliminary);
        assert!(est.current_capacity_usd.is_some_and(|u| u > 0.0));
        assert_eq!(est.median_capacity_usd, est.current_capacity_usd);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn boundary_truncated_cycle_is_not_archived_and_multi_home_reset_reconciles_100_percent() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-reconcile-{}", uuid::Uuid::new_v4().simple()));
        let home_a = root.join("home-a");
        let home_b = root.join("home-b");
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        fs::create_dir_all(home_b.join("sessions")).unwrap();
        let bridge_dir = root.join("bridge");
        fs::create_dir_all(&bridge_dir).unwrap();
        let bridge_file = bridge_dir.join("instances.json");
        fs::write(
            &bridge_file,
            serde_json::json!({
                "instances": [{ "codexHome": home_b.to_string_lossy() }]
            })
            .to_string(),
        )
        .unwrap();
        let paths = AppPaths {
            data_dir: root.join("data"),
            isolated_data_root: true,
            cockpit_dir: root.join("cockpit"),
            codex_home: home_a.clone(),
            agy_dir: root.join("agy"),
            cockpit_agy_root: root.join("cockpit-agy"),
            claude_dir: root.join("claude"),
            grok_dir: root.join("grok"),
            bridge_registry: bridge_file,
        };
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(
            home_a.join("auth.json"),
            r#"{"tokens":{"access_token":"t1","account_id":"acct-a"}}"#,
        )
        .unwrap();
        fs::write(
            home_b.join("auth.json"),
            r#"{"tokens":{"access_token":"t2","account_id":"acct-b"}}"#,
        )
        .unwrap();
        let sel_a = codex_account_selector("acct-a");
        let sel_b = codex_account_selector("acct-b");

        let now = Utc::now();
        let today_noon = now
            .with_timezone(&Local)
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let reset_a_cur = now + Duration::days(6);
        let reset_a_prev = now + Duration::days(5) - Duration::hours(18); // rolled via reset card earlier today
        let reset_b_cur = now + Duration::days(6) + Duration::hours(4);
        // Boundary-truncated cycle started 22 days ago (outside 21d cutoff!) -> MUST NOT archive!
        let reset_a_edge = now - Duration::days(15); // cycle_start = now - 22d < now - 20d
        // Complete recent historical cycle started 12 days ago -> MUST archive!
        let reset_a_complete = now - Duration::days(5); // cycle_start = now - 12d >= now - 20d

        let mk_tc = |ts: DateTime<Utc>, cum_all: i64, cum_in: i64, cum_c: i64, pct: f64, reset: DateTime<Utc>| {
            serde_json::json!({
                "timestamp": ts.to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "total_tokens": cum_all,
                            "input_tokens": cum_in,
                            "cached_input_tokens": cum_c
                        },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": pct, "window_minutes": 10080, "resets_at": reset.timestamp() }
                    }
                }
            })
            .to_string()
        };

        // Home A rollout: contains (1) an ancient 40-day-old event (must advance cumulative counter ONLY, never enter window_cycles!),
        // (2) boundary-truncated 15d-ago cycle (16 ticks * 5M -> tiny 500M cap, must NOT archive!),
        // (3) complete 5d-ago cycle (16 ticks * 40M -> 4.00B cap, MUST archive!),
        // (4) today's pre-reset-card usage (150M) + post-reset-card usage (250M).
        let mut a_lines = vec![serde_json::json!({
            "timestamp": (now - Duration::days(40)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-5.4", "service_tier": "standard" }
        })
        .to_string()];
        let mut cum = 1_000_000_000_i64;
        let mut cum_in = 900_000_000_i64;
        let mut cum_c = 800_000_000_i64;
        a_lines.push(mk_tc(now - Duration::days(40), cum, cum_in, cum_c, 50.0, now - Duration::days(35)));
        for pct in 0..=16 {
            cum += 5_000_000;
            cum_in += 4_500_000;
            cum_c += 4_000_000;
            a_lines.push(mk_tc(now - Duration::days(16) + Duration::minutes(pct as i64), cum, cum_in, cum_c, pct as f64, reset_a_edge));
        }
        for pct in 0..=16 {
            cum += 40_000_000;
            cum_in += 36_000_000;
            cum_c += 32_000_000;
            a_lines.push(mk_tc(now - Duration::days(6) + Duration::minutes(pct as i64), cum, cum_in, cum_c, pct as f64, reset_a_complete));
        }
        cum += 150_000_000;
        cum_in += 135_000_000;
        cum_c += 120_000_000;
        a_lines.push(mk_tc(today_noon - Duration::hours(2), cum, cum_in, cum_c, 98.0, reset_a_prev));
        cum += 250_000_000;
        cum_in += 225_000_000;
        cum_c += 200_000_000;
        a_lines.push(mk_tc(today_noon, cum, cum_in, cum_c, 2.0, reset_a_cur));
        fs::write(home_a.join("sessions").join("rollout-a.jsonl"), a_lines.join("\n") + "\n").unwrap();

        // Home B rollout (MIXED HOME: ran acct-a's prev reset 200M + acct-a's cur reset 30M + acct-b's cur reset 300M today!)
        let b_lines = vec![
            serde_json::json!({
                "timestamp": today_noon.to_rfc3339(),
                "type": "turn_context",
                "payload": { "model": "gpt-5.4", "service_tier": "standard" }
            })
            .to_string(),
            mk_tc(today_noon - Duration::hours(3), 200_000_000, 180_000_000, 160_000_000, 99.0, reset_a_prev),
            mk_tc(today_noon - Duration::hours(1), 230_000_000, 207_000_000, 184_000_000, 3.0, reset_a_cur),
            mk_tc(today_noon, 530_000_000, 477_000_000, 424_000_000, 4.0, reset_b_cur),
        ];
        fs::write(home_b.join("sessions").join("rollout-b.jsonl"), b_lines.join("\n") + "\n").unwrap();

        let mut cards = vec![
            mk_card(&sel_a, reset_a_cur, "pro"),
            mk_card(&sel_b, reset_b_cur, "pro"),
        ];
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        assert!(refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now));

        // 100% reconciliation of today's tokens across BOTH homes:
        // acct-a = 150M (home_a prev) + 250M (home_a cur) + 200M (home_b prev) + 30M (home_b cur) = 630M!
        // acct-b = 300M (home_b cur)!
        // Total = 630M + 300M = 930M (ZERO dropped!).
        assert_eq!(cards[0].account_today_tokens, Some(630_000_000));
        assert_eq!(cards[1].account_today_tokens, Some(300_000_000));

        // Only the complete 5d-ago cycle (4.00B) archived; boundary-truncated 15d-ago (500M) & 40d-old cycles excluded!
        let est_a = tracker
            .estimate_for(&sel_a, Some(&sel_a), "7d", 604_800, Some(reset_a_cur))
            .expect("calibrated history for acct-a");
        assert_eq!(est_a.calibrated_cycles, 1);
        assert_eq!(est_a.median_capacity_tokens, Some(4_000_000_000));

        // Known resets persisted for future rollover attribution!
        let known_a = tracker.known_resets_for(&sel_a, &sel_a);
        assert!(known_a.iter().any(|&(_, ts)| (ts - reset_a_cur.timestamp()).abs() <= 120));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn multi_device_coverage_check_flags_partial_local_and_blocks_archiving() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-multi-{}", uuid::Uuid::new_v4().simple()));
        let home = root.join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let paths = test_paths(&root, home.clone());
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(
            home.join("auth.json"),
            r#"{"tokens":{"access_token":"tok","account_id":"acct-multi"}}"#,
        )
        .unwrap();
        let sel = codex_account_selector("acct-multi");
        let now = Utc::now();
        let reset = now + Duration::days(5);

        // Local JSONL sees 16 closed ticks at 20M/1% (local cap = 2.0B), while official `/profiles/me`
        // saw 50M/1% (20% span = 1.0B -> 50M/1%, so local only covers 40%!).
        let mut lines = vec![serde_json::json!({
            "timestamp": (now - Duration::hours(2)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-5.4", "service_tier": "standard" }
        })
        .to_string()];
        let mut cum = 0i64;
        for pct in 0..=16 {
            cum += 20_000_000;
            lines.push(serde_json::json!({
                "timestamp": (now - Duration::minutes(30) + Duration::seconds(pct as i64)).to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "total_tokens": cum,
                            "input_tokens": cum * 9 / 10,
                            "cached_input_tokens": cum * 8 / 10
                        },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": pct as f64, "window_minutes": 10080, "resets_at": reset.timestamp() }
                    }
                }
            })
            .to_string());
        }
        fs::write(sessions.join("rollout-multi.jsonl"), lines.join("\n") + "\n").unwrap();

        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        // Feed official cross-device profile observations: 10% -> 30% (+1.0B = 50M/1%).
        let mut p0 = mk_card(&sel, reset, "pro");
        p0.windows[0].used_percent = Some(10.0);
        p0.account_lifetime_tokens = Some(100_000_000_000);
        p0.captured_at = Some(now - Duration::minutes(40));
        let mut p1 = mk_card(&sel, reset, "pro");
        p1.windows[0].used_percent = Some(30.0);
        p1.account_lifetime_tokens = Some(101_000_000_000);
        p1.captured_at = Some(now);
        assert!(tracker.observe_cards(&[p0], now));
        assert!(tracker.observe_cards(&[p1.clone()], now));

        let mut cards = vec![p1];
        assert!(refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now));

        let est = tracker
            .estimate_for(&sel, Some(&sel), "7d", 604_800, Some(reset))
            .expect("multi-device flagged estimate");
        assert!(est.multi_device_partial);
        assert_eq!(est.local_coverage_percent, Some(40));
        // MUST NOT archive partial multi-device cycle into calibrated history!
        assert_eq!(est.calibrated_cycles, 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn late_multi_device_purges_archived_sample_and_blocks_post_rollover_archiving() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-md-roll-{}", uuid::Uuid::new_v4().simple()));
        let home = root.join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let paths = test_paths(&root, home.clone());
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(
            home.join("auth.json"),
            r#"{"tokens":{"access_token":"tok","account_id":"acct-md-roll"}}"#,
        )
        .unwrap();
        let sel = codex_account_selector("acct-md-roll");
        let now = Utc::now();
        let reset = now + Duration::days(5);

        // Local JSONL has 16 closed ticks at 20M/1% (undercounted multi-device local log).
        let mut lines = vec![serde_json::json!({
            "timestamp": (now - Duration::hours(2)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-5.4", "service_tier": "standard" }
        })
        .to_string()];
        let mut cum = 0i64;
        for pct in 0..=16 {
            cum += 20_000_000;
            lines.push(serde_json::json!({
                "timestamp": (now - Duration::minutes(30) + Duration::seconds(pct as i64)).to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "total_tokens": cum,
                            "input_tokens": cum * 9 / 10,
                            "cached_input_tokens": cum * 8 / 10
                        },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": pct as f64, "window_minutes": 10080, "resets_at": reset.timestamp() }
                    }
                }
            })
            .to_string());
        }
        fs::write(sessions.join("rollout-md-roll.jsonl"), lines.join("\n") + "\n").unwrap();

        // Phase 1: `/profiles/me` hasn't accumulated 15% span yet -> cycle gets prematurely archived.
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let mut cards = vec![mk_card(&sel, reset, "pro")];
        assert!(refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now));
        let est1 = tracker
            .estimate_for(&sel, Some(&sel), "7d", 604_800, Some(reset))
            .unwrap();
        assert_eq!(est1.calibrated_cycles, 1);

        // Phase 2: `/profiles/me` catches up (10% -> 30%, +1.0B = 50M/1% vs local 20M/1% = 40% local).
        // MUST flag `multi_device_partial` AND purge the prematurely archived sample!
        let mut p0 = mk_card(&sel, reset, "pro");
        p0.windows[0].used_percent = Some(10.0);
        p0.account_lifetime_tokens = Some(100_000_000_000);
        p0.captured_at = Some(now - Duration::minutes(20));
        let mut p1 = mk_card(&sel, reset, "pro");
        p1.windows[0].used_percent = Some(30.0);
        p1.account_lifetime_tokens = Some(101_000_000_000);
        p1.captured_at = Some(now);
        assert!(tracker.observe_cards(&[p0], now));
        assert!(tracker.observe_cards(&[p1.clone()], now));
        let mut cards2 = vec![p1];
        assert!(refresh_and_apply(&paths, &mut cards2, &mut tracker, &Map::new(), now));
        let est2 = tracker
            .estimate_for(&sel, Some(&sel), "7d", 604_800, Some(reset))
            .unwrap();
        assert!(est2.multi_device_partial);
        assert_eq!(est2.local_coverage_percent, Some(40));
        assert_eq!(est2.calibrated_cycles, 0);

        // Phase 2b: Same blacklisted cycle reaches 96% used (`profile_rate_for` returns `None`).
        // `local_coverage_percent` MUST stay `Some(40)` rather than dropping to `None`!
        let mut p2 = mk_card(&sel, reset, "pro");
        p2.windows[0].used_percent = Some(96.0);
        p2.account_lifetime_tokens = Some(104_300_000_000);
        p2.captured_at = Some(now + Duration::minutes(2));
        assert!(tracker.observe_cards(&[p2.clone()], now + Duration::minutes(2)));
        let mut cards2b = vec![p2];
        let _ = refresh_and_apply(&paths, &mut cards2b, &mut tracker, &Map::new(), now + Duration::minutes(2));
        let est2b = tracker
            .estimate_for(&sel, Some(&sel), "7d", 604_800, Some(reset))
            .unwrap();
        assert!(est2b.multi_device_partial);
        assert_eq!(est2b.local_coverage_percent, Some(40));
        assert_eq!(est2b.calibrated_cycles, 0);

        // Phase 3: Cycle resets (`is_current == false` for old cycle!). Old rejected cycle MUST NOT
        // sneak back into `samples` from the 21-day cache after rollover!
        let next_reset = reset + Duration::days(7);
        let mut cards3 = vec![mk_card(&sel, next_reset, "pro")];
        let _ = refresh_and_apply(&paths, &mut cards3, &mut tracker, &Map::new(), now + Duration::minutes(5));
        assert!(
            tracker
                .estimate_for(&sel, Some(&sel), "7d", 604_800, Some(next_reset))
                .is_none()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pass2_ambiguity_switched_home_and_ordinary_fork_past_21d_parent() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-edge-{}", uuid::Uuid::new_v4().simple()));
        let home_a = root.join("home-a");
        let home_b = root.join("home-b");
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        fs::create_dir_all(home_b.join("sessions")).unwrap();
        let bridge_dir = root.join("bridge");
        fs::create_dir_all(&bridge_dir).unwrap();
        let bridge_file = bridge_dir.join("instances.json");
        fs::write(
            &bridge_file,
            serde_json::json!({ "instances": [{ "codexHome": home_b.to_string_lossy() }] }).to_string(),
        )
        .unwrap();
        let paths = AppPaths {
            data_dir: root.join("data"),
            isolated_data_root: true,
            cockpit_dir: root.join("cockpit"),
            codex_home: home_a.clone(),
            agy_dir: root.join("agy"),
            cockpit_agy_root: root.join("cockpit-agy"),
            claude_dir: root.join("claude"),
            grok_dir: root.join("grok"),
            bridge_registry: bridge_file,
        };
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(home_a.join("auth.json"), r#"{"tokens":{"access_token":"t1","account_id":"acct-p2a"}}"#).unwrap();
        fs::write(home_b.join("auth.json"), r#"{"tokens":{"access_token":"t2","account_id":"acct-p2b"}}"#).unwrap();
        let sel_a = codex_account_selector("acct-p2a");
        let sel_b = codex_account_selector("acct-p2b");

        let now = Utc::now();
        let today_noon = now
            .with_timezone(&Local)
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let shared_hist_reset = now + Duration::days(3);
        let reset_a_cur = now + Duration::days(6);
        let reset_b_cur = now + Duration::days(6) + Duration::hours(5);

        // Both accounts share `shared_hist_reset` in their known historical resets (Pass-2 collision!).
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let _ = tracker.record_known_resets_from_cards(&[
            mk_card(&sel_a, shared_hist_reset, "pro"),
            mk_card(&sel_b, shared_hist_reset + Duration::seconds(20), "pro"),
        ]);

        // Rollout in home_a emits today's tokens under the ambiguous Pass-2 reset (using ms epoch!).
        let ambig_line = serde_json::json!({
            "timestamp": today_noon.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 300_000_000, "input_tokens": 270_000_000, "cached_input_tokens": 200_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 10.0, "window_minutes": 10080, "resets_at": shared_hist_reset.timestamp_millis() }
                }
            }
        })
        .to_string();
        fs::write(home_a.join("sessions").join("rollout-ambig-p2.jsonl"), ambig_line + "\n").unwrap();

        let mut cards = vec![
            mk_card(&sel_a, reset_a_cur, "pro"),
            mk_card(&sel_b, reset_b_cur, "pro"),
        ];
        assert!(refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now));
        // BOTH colliding accounts MUST get `None` (NOT false `Some(0)` or misattributed tokens!).
        assert_eq!(cards[0].account_today_tokens, None);
        assert_eq!(cards[1].account_today_tokens, None);

        // Ordinary user fork whose parent is 25 days old (>21d calibration window, <90d fallback)
        // AND contains an invalid UTF-8 line in the child rollout.
        let parent_uuid = "11111111-2222-4333-8444-555555555555";
        let parent_path = home_b
            .join("archived_sessions")
            .join(format!("rollout-2026-12-01T00-00-00-{parent_uuid}.jsonl"));
        fs::create_dir_all(parent_path.parent().unwrap()).unwrap();
        let parent_ts = now - Duration::days(25);
        let parent_line = serde_json::json!({
            "timestamp": parent_ts.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 1_000_000_000, "input_tokens": 900_000_000, "cached_input_tokens": 800_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                }
            }
        })
        .to_string();
        fs::write(&parent_path, parent_line + "\n").unwrap();
        let old_mtime = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 86_400);
        let _ = fs::OpenOptions::new()
            .write(true)
            .open(&parent_path)
            .unwrap()
            .set_modified(old_mtime);

        // Clean home_a so we isolate fork test on home_b cleanly.
        let _ = fs::remove_file(home_a.join("sessions").join("rollout-ambig-p2.jsonl"));
        let child_path = home_b.join("sessions").join("rollout-fork-child.jsonl");
        let meta_line = serde_json::json!({
            "timestamp": (today_noon - Duration::minutes(10)).to_rfc3339(),
            "type": "session_meta",
            "payload": { "forked_from_id": parent_uuid }
        })
        .to_string();
        let post_fork_line = serde_json::json!({
            "timestamp": today_noon.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 1_250_000_000, "input_tokens": 1_100_000_000, "cached_input_tokens": 950_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 8.0, "window_minutes": 10080, "resets_at": reset_b_cur.timestamp() }
                }
            }
        })
        .to_string();
        let mut child_bytes = Vec::new();
        child_bytes.extend_from_slice(meta_line.as_bytes());
        child_bytes.push(b'\n');
        child_bytes.extend_from_slice(b"{\"garbage\": \"\xff\xfe\"}\n"); // invalid UTF-8 line!
        child_bytes.extend_from_slice(post_fork_line.as_bytes());
        child_bytes.push(b'\n');
        fs::write(&child_path, &child_bytes).unwrap();

        let mut cards_fork = vec![
            mk_card(&sel_a, reset_a_cur, "pro"),
            mk_card(&sel_b, reset_b_cur, "pro"),
        ];
        let _ = refresh_and_apply(&paths, &mut cards_fork, &mut tracker, &Map::new(), now);
        // Delta above 1.0B parent baseline = 250M today on account B (survived 25d parent + invalid UTF-8!).
        assert_eq!(cards_fork[1].account_today_tokens, Some(250_000_000));

        // Subsequent append resumes incrementally even without `inter_agent_communication_metadata`!
        let append_line = serde_json::json!({
            "timestamp": (today_noon + Duration::minutes(1)).to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 1_300_000_000, "input_tokens": 1_140_000_000, "cached_input_tokens": 980_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 9.0, "window_minutes": 10080, "resets_at": reset_b_cur.timestamp() }
                }
            }
        })
        .to_string();
        child_bytes.extend_from_slice(append_line.as_bytes());
        child_bytes.push(b'\n');
        fs::write(&child_path, &child_bytes).unwrap();
        let _ = refresh_and_apply(&paths, &mut cards_fork, &mut tracker, &Map::new(), now);
        assert_eq!(cards_fork[1].account_today_tokens, Some(300_000_000));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prod_v2_to_v3_flushes_immediately_home_conflict_and_subagent_inter_agent_clear() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-r1-{}", uuid::Uuid::new_v4().simple()));
        let home_a = root.join("home-a");
        let home_b = root.join("home-b");
        let home_m = root.join("home-m");
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        fs::create_dir_all(home_b.join("sessions")).unwrap();
        fs::create_dir_all(home_m.join("sessions")).unwrap();
        let bridge_dir = root.join("bridge");
        fs::create_dir_all(&bridge_dir).unwrap();
        let bridge_file = bridge_dir.join("instances.json");
        fs::write(
            &bridge_file,
            serde_json::json!({
                "instances": [
                    { "codexHome": home_b.to_string_lossy() },
                    { "codexHome": home_m.to_string_lossy() }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let mut paths = test_paths(&root, home_a.clone());
        paths.bridge_registry = bridge_file;
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(home_a.join("auth.json"), r#"{"tokens":{"access_token":"t","account_id":"acct-hc-a"}}"#).unwrap();
        fs::write(home_b.join("auth.json"), r#"{"tokens":{"access_token":"t","account_id":"acct-hc-b"}}"#).unwrap();
        fs::write(home_m.join("auth.json"), r#"{"tokens":{"access_token":"t","account_id":"acct-hc-c"}}"#).unwrap();
        let sel_a = codex_account_selector("acct-hc-a");
        let sel_b = codex_account_selector("acct-hc-b");
        let sel_c = codex_account_selector("acct-hc-c");

        let now = Utc::now();
        let today_noon = Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .unwrap()
            .with_timezone(&Utc);
        let reset_shared = now - Duration::days(2);
        let reset_a_cur = now + Duration::days(4);
        let reset_b_cur = now + Duration::days(5);
        let reset_c_cur = now + Duration::days(6);

        let write_rollout = |dir: &Path, name: &str, reset_ts: i64, tok: i64| {
            let line = serde_json::json!({
                "timestamp": today_noon.to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "total_tokens": tok, "input_tokens": tok * 9 / 10, "cached_input_tokens": tok * 8 / 10 },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": 5.0, "window_minutes": 10080, "resets_at": reset_ts }
                    }
                }
            })
            .to_string();
            fs::write(dir.join("sessions").join(name), line + "\n").unwrap();
        };

        // Case A (R1-I5): Two non-mixed homes (H_A, H_B) share an unrecorded colliding reset `reset_shared`.
        // MUST emit `account_today_tokens == None` for BOTH accounts (NEVER false `Some(0)`!).
        write_rollout(&home_a, "rollout-shared-a.jsonl", reset_shared.timestamp(), 200_000_000);
        write_rollout(&home_b, "rollout-shared-b.jsonl", reset_shared.timestamp(), 150_000_000);

        // R1-I4: Production mode (`isolated_data_root = false`) with existing schema v2 cache on disk
        // MUST immediately flush schema v3 on the very first `collect_calibration_snapshot`!
        let cache_path = paths.codex_quota_calibration_cache_path();
        fs::write(&cache_path, r#"{"schemaVersion":2,"files":{}}"#).unwrap();
        paths.isolated_data_root = false;
        let snap = collect_calibration_snapshot(&paths, now);
        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cache_path).unwrap()).unwrap();
        assert_eq!(written["schemaVersion"], CALIBRATION_CACHE_SCHEMA);
        assert_eq!(written["files"].as_object().unwrap().len(), 2);

        // Second tick within 300s after adding a file stays throttled in memory (no immediate disk rewrite).
        let written_before = fs::read_to_string(&cache_path).unwrap();
        write_rollout(&home_m, "rollout-mixed-c.jsonl", reset_c_cur.timestamp(), 50_000_000);
        let _ = collect_calibration_snapshot(&paths, now + Duration::seconds(30));
        assert_eq!(fs::read_to_string(&cache_path).unwrap(), written_before);
        paths.isolated_data_root = true;

        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let mut cards = vec![
            mk_card(&sel_a, reset_a_cur, "pro"),
            mk_card(&sel_b, reset_b_cur, "pro"),
            mk_card(&sel_c, reset_c_cur, "pro"),
        ];
        let _ = apply_calibration_snapshot(&snap, &mut cards, &mut tracker, &Map::new(), now);
        assert_eq!(cards[0].account_today_tokens, None, "HomeConflict A must not stamp Some(0)");
        assert_eq!(cards[1].account_today_tokens, None, "HomeConflict B must not stamp Some(0)");

        // Case B (R1-I5): Cluster `reset_mixed_conflict` appears in non-mixed `home_a` AND mixed `home_m`
        // (which saw B and C, never A). Pass 2b rejects it and `resolve_daily_anchor` MUST NOT fall through to P3!
        let _ = fs::remove_file(home_a.join("sessions").join("rollout-shared-a.jsonl"));
        let _ = fs::remove_file(home_b.join("sessions").join("rollout-shared-b.jsonl"));
        let reset_mixed_conflict = now - Duration::days(3);
        write_rollout(&home_m, "rollout-m-b.jsonl", reset_b_cur.timestamp(), 10_000_000);
        write_rollout(&home_m, "rollout-m-c.jsonl", reset_c_cur.timestamp(), 10_000_000);
        write_rollout(&home_m, "rollout-m-conf.jsonl", reset_mixed_conflict.timestamp(), 30_000_000);
        write_rollout(&home_a, "rollout-a-conf.jsonl", reset_mixed_conflict.timestamp(), 90_000_000);
        let mut cards_b = vec![
            mk_card(&sel_a, reset_a_cur, "pro"),
            mk_card(&sel_b, reset_b_cur, "pro"),
            mk_card(&sel_c, reset_c_cur, "pro"),
        ];
        let _ = refresh_and_apply(&paths, &mut cards_b, &mut tracker, &Map::new(), now);
        assert_eq!(cards_b[0].account_today_tokens, None, "mixed-home conflict must not bypass via P3");

        // Case C (R1-M1): Subagent fork where a pre-marker replayed parent event has `t_all > p_all`
        // MUST still clear pre-marker rows on `inter_agent_communication_metadata`!
        let _ = fs::remove_file(home_a.join("sessions").join("rollout-a-conf.jsonl"));
        let parent_uuid = "22222222-3333-4444-8888-555555555555";
        let parent_ts = today_noon - Duration::hours(1);
        let parent_path = home_a
            .join("sessions")
            .join(format!("rollout-2026-12-27T11-00-00-{parent_uuid}.jsonl"));
        let parent_line = serde_json::json!({
            "timestamp": parent_ts.to_rfc3339(),
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 80_000_000, "input_tokens": 70_000_000, "cached_input_tokens": 60_000_000 },
                    "last_token_usage": { "input_tokens": 100_000 }
                },
                "rate_limits": {
                    "limit_id": "codex",
                    "plan_type": "pro",
                    "primary": { "used_percent": 4.0, "window_minutes": 10080, "resets_at": reset_a_cur.timestamp() }
                }
            }
        })
        .to_string();
        fs::write(&parent_path, parent_line + "\n").unwrap();

        let child_lines = [
            serde_json::json!({
                "timestamp": (parent_ts + Duration::seconds(5)).to_rfc3339(),
                "type": "session_meta",
                "payload": { "forked_from_id": parent_uuid }
            })
            .to_string(),
            // Replayed parent event above `p_all` (80M -> 100M) BEFORE inter-agent handoff marker!
            serde_json::json!({
                "timestamp": (today_noon - Duration::minutes(2)).to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "total_tokens": 100_000_000, "input_tokens": 88_000_000, "cached_input_tokens": 76_000_000 },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": 5.0, "window_minutes": 10080, "resets_at": reset_a_cur.timestamp() }
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": (today_noon - Duration::minutes(1)).to_rfc3339(),
                "type": "inter_agent_communication_metadata",
                "payload": {}
            })
            .to_string(),
            // Actual child turn (+10M only!)
            serde_json::json!({
                "timestamp": today_noon.to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "total_tokens": 110_000_000, "input_tokens": 96_000_000, "cached_input_tokens": 84_000_000 },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": 6.0, "window_minutes": 10080, "resets_at": reset_a_cur.timestamp() }
                    }
                }
            })
            .to_string(),
        ];
        fs::write(
            home_a.join("sessions").join("rollout-subagent-child.jsonl"),
            child_lines.join("\n") + "\n",
        )
        .unwrap();

        let mut cards_c = vec![mk_card(&sel_a, reset_a_cur, "pro")];
        let _ = refresh_and_apply(&paths, &mut cards_c, &mut tracker, &Map::new(), now);
        // Parent (80M) + child post-marker turn (10M) = 90M (pre-marker 20M replay was cleared!).
        assert_eq!(cards_c[0].account_today_tokens, Some(90_000_000));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn early_refill_on_same_resets_at_resets_buckets_instead_of_doubling() {
        let root = std::env::temp_dir().join(format!("zgs-cal-refill-{}", uuid::Uuid::new_v4()));
        let home_a = root.join("home_a");
        let paths = test_paths(&root, home_a.clone());
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        let now = Utc::now();
        let reset = now + Duration::hours(4);
        let sel_a = codex_account_selector("acct-refill");
        fs::write(
            home_a.join("auth.json"),
            serde_json::json!({ "tokens": { "account_id": "acct-refill", "access_token": "tok" } })
                .to_string(),
        )
        .unwrap();

        let mut lines = Vec::new();
        let mut total = 0i64;
        // First pass: 0% -> 20% (10M per 1%)
        for pct in 0..=20u8 {
            total += 10_000_000;
            lines.push(
                serde_json::json!({
                    "timestamp": (now - Duration::minutes(60 - pct as i64)).to_rfc3339(),
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "info": { "total_token_usage": { "total_tokens": total, "input_tokens": total, "cached_input_tokens": 0 } },
                        "rate_limits": {
                            "limit_id": "codex",
                            "plan_type": "pro",
                            "primary": { "used_percent": pct as f64, "window_minutes": 300, "resets_at": reset.timestamp() }
                        }
                    }
                })
                .to_string(),
            );
        }
        // Early refill on SAME resets_at: pct drops back to 0% -> 20% (still 10M per 1%)
        for pct in 0..=20u8 {
            total += 10_000_000;
            lines.push(
                serde_json::json!({
                    "timestamp": (now - Duration::minutes(25 - pct as i64)).to_rfc3339(),
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "info": { "total_token_usage": { "total_tokens": total, "input_tokens": total, "cached_input_tokens": 0 } },
                        "rate_limits": {
                            "limit_id": "codex",
                            "plan_type": "pro",
                            "primary": { "used_percent": pct as f64, "window_minutes": 300, "resets_at": reset.timestamp() }
                        }
                    }
                })
                .to_string(),
            );
        }
        fs::write(home_a.join("sessions").join("rollout-refill.jsonl"), lines.join("\n") + "\n").unwrap();

        let snap = collect_calibration_snapshot(&paths, now);
        assert_eq!(snap.clusters.len(), 1);
        let eval = evaluate_closed_buckets(snap.clusters[0].seen_mask, &snap.clusters[0].buckets);
        // Should reflect ~1.0B (10M * 100), NOT doubled ~2.0B!
        let cap = eval.current_capacity_tokens.expect("expected calibrated capacity");
        assert!(
            (950_000_000..=1_050_000_000).contains(&cap),
            "early refill must not double bucket capacity, got {cap} (sel={sel_a})"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn close_resets_within_120s_disambiguate_across_homes_post_switch_and_simultaneous_launch() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-disambig-{}", uuid::Uuid::new_v4().simple()));
        let home_a = root.join("home-a");
        let home_b = root.join("home-b");
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        fs::create_dir_all(home_b.join("sessions")).unwrap();
        let bridge_dir = root.join("bridge");
        fs::create_dir_all(&bridge_dir).unwrap();
        let bridge_file = bridge_dir.join("instances.json");
        fs::write(
            &bridge_file,
            serde_json::json!({
                "instances": [{ "codexHome": home_b.to_string_lossy() }]
            })
            .to_string(),
        )
        .unwrap();
        let mut paths = test_paths(&root, home_a.clone());
        paths.bridge_registry = bridge_file;
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(home_a.join("auth.json"), r#"{"tokens":{"access_token":"t1","account_id":"acct-d1"}}"#).unwrap();
        fs::write(home_b.join("auth.json"), r#"{"tokens":{"access_token":"t2","account_id":"acct-d2"}}"#).unwrap();
        let sel_1 = codex_account_selector("acct-d1");
        let sel_2 = codex_account_selector("acct-d2");
        let sel_3 = codex_account_selector("acct-d3");
        let sel_4 = codex_account_selector("acct-d4");

        let now = Utc::now();
        let today_noon = now
            .with_timezone(&Local)
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .with_timezone(&Utc);

        let mk_tc = |ts: DateTime<Utc>, cum_all: i64, pct: f64, reset_epoch: i64| {
            serde_json::json!({
                "timestamp": ts.to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "total_tokens": cum_all,
                            "input_tokens": cum_all * 9 / 10,
                            "cached_input_tokens": cum_all * 8 / 10
                        },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": pct, "window_minutes": 10080, "resets_at": reset_epoch }
                    }
                }
            })
            .to_string()
        };

        // 1) Active pair (sel_1 & sel_2): 74s apart across distinct owned homes; sel_2 has +1s jitter.
        // 2) Post-switch pair (sel_3 & sel_4): 69s apart in those SAME homes (neither owns a home anymore!),
        //    AND both start with a pre-lock 0% tick (-8s / -15s early) before locking at reset_3 / reset_4!
        let reset_1 = now + Duration::days(6);
        let reset_2 = reset_1 + Duration::seconds(74);
        let reset_3 = now + Duration::days(5);
        let reset_4 = reset_3 + Duration::seconds(69);

        let mut lines_a = vec![serde_json::json!({
            "timestamp": (today_noon - Duration::hours(4)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-5.4", "service_tier": "standard" }
        })
        .to_string()];
        let mut cum_a = 0i64;
        // sel_3 (40M/1% -> 4.0B) with -8s pre-lock 0% tick
        cum_a += 5_000_000;
        lines_a.push(mk_tc(today_noon - Duration::hours(3), cum_a, 0.0, reset_3.timestamp() - 8));
        for pct in 1..=16 {
            cum_a += 40_000_000;
            lines_a.push(mk_tc(
                today_noon - Duration::hours(3) + Duration::seconds(pct as i64),
                cum_a,
                pct as f64,
                reset_3.timestamp(),
            ));
        }
        // sel_1 (45M/1% -> 4.5B) today in same rollout file
        cum_a += 5_000_000;
        lines_a.push(mk_tc(today_noon - Duration::minutes(30), cum_a, 0.0, reset_1.timestamp()));
        for pct in 1..=16 {
            cum_a += 45_000_000;
            lines_a.push(mk_tc(
                today_noon - Duration::minutes(29) + Duration::seconds(pct as i64),
                cum_a,
                pct as f64,
                reset_1.timestamp(),
            ));
        }
        fs::write(home_a.join("sessions").join("rollout-a.jsonl"), lines_a.join("\n") + "\n").unwrap();

        let mut lines_b = vec![serde_json::json!({
            "timestamp": (today_noon - Duration::hours(4)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-5.4", "service_tier": "standard" }
        })
        .to_string()];
        let mut cum_b = 0i64;
        // sel_4 (50M/1% -> 5.0B) with -15s pre-lock 0% tick
        cum_b += 5_000_000;
        lines_b.push(mk_tc(today_noon - Duration::hours(3), cum_b, 0.0, reset_4.timestamp() - 15));
        for pct in 1..=16 {
            cum_b += 50_000_000;
            lines_b.push(mk_tc(
                today_noon - Duration::hours(3) + Duration::seconds(pct as i64),
                cum_b,
                pct as f64,
                reset_4.timestamp(),
            ));
        }
        // sel_2 (55M/1% -> 5.5B) with +1s jitter
        cum_b += 5_000_000;
        lines_b.push(mk_tc(today_noon - Duration::minutes(30), cum_b, 0.0, reset_2.timestamp() + 1));
        for pct in 1..=16 {
            cum_b += 55_000_000;
            lines_b.push(mk_tc(
                today_noon - Duration::minutes(29) + Duration::seconds(pct as i64),
                cum_b,
                pct as f64,
                reset_2.timestamp() + (pct % 2) as i64,
            ));
        }
        fs::write(home_b.join("sessions").join("rollout-b.jsonl"), lines_b.join("\n") + "\n").unwrap();

        let mut cards = vec![
            mk_card(&sel_1, reset_1, "pro"),
            mk_card(&sel_2, reset_2, "pro"),
            mk_card(&sel_3, reset_3, "pro"),
            mk_card(&sel_4, reset_4, "pro"),
        ];
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        assert!(refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now));

        let e1 = tracker.estimate_for(&sel_1, Some(&sel_1), "7d", 604_800, Some(reset_1)).expect("sel_1 est");
        let e2 = tracker.estimate_for(&sel_2, Some(&sel_2), "7d", 604_800, Some(reset_2)).expect("sel_2 est");
        let e3 = tracker.estimate_for(&sel_3, Some(&sel_3), "7d", 604_800, Some(reset_3)).expect("sel_3 est");
        let e4 = tracker.estimate_for(&sel_4, Some(&sel_4), "7d", 604_800, Some(reset_4)).expect("sel_4 est");
        assert_eq!(e1.current_capacity_tokens, Some(4_500_000_000));
        assert_eq!(e2.current_capacity_tokens, Some(5_500_000_000));
        assert_eq!(e3.current_capacity_tokens, Some(4_000_000_000));
        assert_eq!(e4.current_capacity_tokens, Some(5_000_000_000));
        assert_eq!(e1.calibrated_cycles, 1);
        assert_eq!(e2.calibrated_cycles, 1);
        assert_eq!(e3.calibrated_cycles, 1);
        assert_eq!(e4.calibrated_cycles, 1);
        assert_eq!(cards[0].account_today_tokens, Some(5_000_000 + 16 * 45_000_000));
        assert_eq!(cards[1].account_today_tokens, Some(5_000_000 + 16 * 55_000_000));
        assert_eq!(cards[2].account_today_tokens, Some(5_000_000 + 16 * 40_000_000));
        assert_eq!(cards[3].account_today_tokens, Some(5_000_000 + 16 * 50_000_000));

        // 3) Simultaneous 0-second launch across two distinct owned homes (`home_a` -> sel_1, `home_b` -> sel_2)
        //    MUST still cleanly disambiguate both accounts without cross-contamination!
        let _ = fs::remove_file(home_a.join("sessions").join("rollout-a.jsonl"));
        let _ = fs::remove_file(home_b.join("sessions").join("rollout-b.jsonl"));
        let reset_simul = now + Duration::days(7);
        let mut s_a = Vec::new();
        let mut s_b = Vec::new();
        let mut ca = 0i64;
        let mut cb = 0i64;
        for pct in 0..=16 {
            ca += 30_000_000;
            cb += 60_000_000;
            s_a.push(mk_tc(today_noon + Duration::seconds(pct as i64), ca, pct as f64, reset_simul.timestamp()));
            s_b.push(mk_tc(today_noon + Duration::seconds(pct as i64), cb, pct as f64, reset_simul.timestamp()));
        }
        fs::write(home_a.join("sessions").join("rollout-simul-a.jsonl"), s_a.join("\n") + "\n").unwrap();
        fs::write(home_b.join("sessions").join("rollout-simul-b.jsonl"), s_b.join("\n") + "\n").unwrap();

        let mut cards_simul = vec![
            mk_card(&sel_1, reset_simul, "pro"),
            mk_card(&sel_2, reset_simul, "pro"),
        ];
        let mut tracker_simul = CodexQuotaTokenTracker::default();
        assert!(refresh_and_apply(&paths, &mut cards_simul, &mut tracker_simul, &Map::new(), now));
        let es1 = tracker_simul.estimate_for(&sel_1, Some(&sel_1), "7d", 604_800, Some(reset_simul)).expect("simul 1");
        let es2 = tracker_simul.estimate_for(&sel_2, Some(&sel_2), "7d", 604_800, Some(reset_simul)).expect("simul 2");
        assert_eq!(es1.current_capacity_tokens, Some(3_000_000_000));
        assert_eq!(es2.current_capacity_tokens, Some(6_000_000_000));
        assert_eq!(cards_simul[0].account_today_tokens, Some(17 * 30_000_000));
        assert_eq!(cards_simul[1].account_today_tokens, Some(17 * 60_000_000));

        // 4) Safety guard: single home with two cards sharing `reset_simul ± 1s` (sel_3 has NO separate home)
        //    MUST stay Ambiguous and never misattribute!
        let _ = fs::remove_file(home_b.join("sessions").join("rollout-simul-b.jsonl"));
        let mut cards_unsafe = vec![
            mk_card(&sel_1, reset_simul, "pro"),
            mk_card(&sel_3, reset_simul + Duration::seconds(1), "pro"),
        ];
        let mut tracker_unsafe = CodexQuotaTokenTracker::default();
        let _ = refresh_and_apply(&paths, &mut cards_unsafe, &mut tracker_unsafe, &Map::new(), now);
        assert_eq!(cards_unsafe[0].account_today_tokens, None);
        assert_eq!(cards_unsafe[1].account_today_tokens, None);
        assert!(tracker_unsafe.estimate_for(&sel_1, Some(&sel_1), "7d", 604_800, Some(reset_simul)).is_none());

        // 5) Same-file account switch 74s apart with `%` drop preserves BOTH accounts' buckets!
        let _ = fs::remove_file(home_a.join("sessions").join("rollout-simul-a.jsonl"));
        let reset_sw1 = now + Duration::days(6) + Duration::hours(2);
        let reset_sw2 = reset_sw1 + Duration::seconds(74);
        let mut sw_lines = Vec::new();
        let mut csw = 0i64;
        for pct in 0..=16 {
            csw += 35_000_000;
            sw_lines.push(mk_tc(today_noon + Duration::seconds(pct as i64), csw, pct as f64, reset_sw1.timestamp()));
        }
        for pct in 0..=16 {
            csw += 48_000_000;
            sw_lines.push(mk_tc(today_noon + Duration::minutes(5) + Duration::seconds(pct as i64), csw, pct as f64, reset_sw2.timestamp()));
        }
        fs::write(home_a.join("sessions").join("rollout-switch-74s.jsonl"), sw_lines.join("\n") + "\n").unwrap();

        let mut cards_sw = vec![
            mk_card(&sel_1, reset_sw1, "pro"),
            mk_card(&sel_2, reset_sw2, "pro"),
        ];
        let mut tracker_sw = CodexQuotaTokenTracker::default();
        assert!(refresh_and_apply(&paths, &mut cards_sw, &mut tracker_sw, &Map::new(), now));
        let ew1 = tracker_sw.estimate_for(&sel_1, Some(&sel_1), "7d", 604_800, Some(reset_sw1)).expect("sw 1");
        let ew2 = tracker_sw.estimate_for(&sel_2, Some(&sel_2), "7d", 604_800, Some(reset_sw2)).expect("sw 2");
        assert_eq!(ew1.current_capacity_tokens, Some(3_500_000_000));
        assert_eq!(ew2.current_capacity_tokens, Some(4_800_000_000));
        assert_eq!(cards_sw[0].account_today_tokens, Some(17 * 35_000_000));
        assert_eq!(cards_sw[1].account_today_tokens, Some(17 * 48_000_000));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pure_model_buckets_isolate_mixed_buckets_and_compute_per_model_and_plan_averages() {
        // Buckets 0..=40 observed:
        // - 1..=16: pure `gpt-6.3-astra` at 48M tok / $96 per 1% -> 4.80B tok / $9,600
        // - 17..=22: MIXED (`gpt-6.3-astra` + `gpt-5.4-mini`) at 80M tok / $96 per 1% -> excluded from per-model Token avg!
        // - 23..=39: pure `gpt-5.4-mini` at 120M tok / $96 per 1% -> 12.00B tok / $9,600
        let pcts: Vec<u8> = (0..=40).collect();
        let mask = mask_from(&pcts);
        let mut buckets: Vec<PctBucket> = Vec::new();
        for k in 1..=16 {
            buckets.push(PctBucket {
                pct: k,
                tokens: 48_000_000,
                priced_usd: 96.0,
                unpriced_tokens: 0,
                model_key: Some("gpt-6.3-astra".into()),
                mixed_models: false,
            });
        }
        for k in 17..=22 {
            let mut b = PctBucket {
                pct: k,
                tokens: 30_000_000,
                priced_usd: 60.0,
                unpriced_tokens: 0,
                model_key: Some("gpt-6.3-astra".into()),
                mixed_models: false,
            };
            b.merge_bucket(&PctBucket {
                pct: k,
                tokens: 50_000_000,
                priced_usd: 36.0,
                unpriced_tokens: 0,
                model_key: Some("gpt-5.4-mini".into()),
                mixed_models: false,
            });
            assert!(b.mixed_models);
            assert_eq!(b.model_key, None);
            buckets.push(b);
        }
        for k in 23..=39 {
            buckets.push(PctBucket {
                pct: k,
                tokens: 120_000_000,
                priced_usd: 96.0,
                unpriced_tokens: 0,
                model_key: Some("gpt-5.4-mini".into()),
                mixed_models: false,
            });
        }

        let eval = evaluate_closed_buckets(mask, &buckets);
        // Cross-model USD stays steady at $9,600 across ALL 39 closed buckets!
        assert_eq!(eval.current_capacity_usd, Some(9_600.0));
        assert!(eval.archivable);
        assert_eq!(eval.by_model.len(), 2);
        let astra = eval.by_model.iter().find(|m| m.model == "gpt-6.3-astra").unwrap();
        let mini = eval.by_model.iter().find(|m| m.model == "gpt-5.4-mini").unwrap();
        assert_eq!(astra.closed_span_percent, 16);
        assert_eq!(astra.current_capacity_tokens, Some(4_800_000_000));
        assert_eq!(astra.current_capacity_usd, Some(9_600.0));
        assert!(astra.archivable);
        assert_eq!(mini.closed_span_percent, 17);
        assert_eq!(mini.current_capacity_tokens, Some(12_000_000_000));
        assert_eq!(mini.current_capacity_usd, Some(9_600.0));
        assert!(mini.archivable);

        // Non-standard tier produces distinct bucket key (`@priority` != standard).
        assert_eq!(
            normalize_bucket_model_key(Some("openai/GPT-6.3-Astra"), "standard").as_deref(),
            Some("gpt-6.3-astra")
        );
        assert_eq!(
            normalize_bucket_model_key(Some("gpt-6.3-astra"), "priority").as_deref(),
            Some("gpt-6.3-astra@priority")
        );

        // Cross-account same-plan baseline isolates `pro` from `plus` and aggregates pure-model averages.
        let now = Utc::now();
        let ticks = 604_800 * 10_000_000;
        let mut tr = CodexQuotaTokenTracker::default();
        assert!(tr.record_calibrated_cycle_with_models(
            "codex.pro1",
            "7d",
            ticks,
            Some("pro"),
            now - Duration::days(7),
            50,
            Some(4_800_000_000),
            Some(9_600.0),
            vec![ModelCapacitySample {
                model: "gpt-6.3-astra".into(),
                span_percent: 50,
                capacity_tokens: Some(4_800_000_000),
                capacity_usd: Some(9_600.0),
            }],
            now,
        ));
        assert!(tr.record_calibrated_cycle_with_models(
            "codex.pro1",
            "7d",
            ticks,
            Some("pro"),
            now,
            40,
            Some(5_000_000_000),
            Some(10_000.0),
            vec![ModelCapacitySample {
                model: "gpt-6.3-astra".into(),
                span_percent: 40,
                capacity_tokens: Some(5_000_000_000),
                capacity_usd: Some(10_000.0),
            }],
            now,
        ));
        assert!(tr.record_calibrated_cycle_with_models(
            "codex.pro2",
            "7d",
            ticks,
            Some("pro"),
            now,
            35,
            None,
            Some(9_800.0),
            vec![
                ModelCapacitySample {
                    model: "gpt-6.3-astra".into(),
                    span_percent: 20,
                    capacity_tokens: Some(4_600_000_000),
                    capacity_usd: Some(9_800.0),
                },
                ModelCapacitySample {
                    model: "gpt-5.4-mini".into(),
                    span_percent: 15,
                    capacity_tokens: Some(12_000_000_000),
                    capacity_usd: Some(9_800.0),
                },
            ],
            now,
        ));
        // Plus account MUST NOT leak into Pro plan baseline!
        assert!(tr.record_calibrated_cycle_with_models(
            "codex.plus1",
            "7d",
            ticks,
            Some("plus"),
            now,
            50,
            Some(500_000_000),
            Some(1_000.0),
            vec![ModelCapacitySample {
                model: "gpt-6.3-astra".into(),
                span_percent: 50,
                capacity_tokens: Some(500_000_000),
                capacity_usd: Some(1_000.0),
            }],
            now,
        ));

        let est = tr
            .estimate_for("codex.pro1", None, "7d", 604_800, Some(now + Duration::days(7)))
            .expect("pro1 estimate");
        // Account-level calibrated USD avg = mean(9600, 10000) = 9800.
        assert_eq!(est.calibrated_average_usd, Some(9_800.0));
        assert_eq!(est.model_estimates.len(), 1);
        assert_eq!(est.model_estimates[0].model, "gpt-6.3-astra");
        assert_eq!(est.model_estimates[0].average_capacity_tokens, Some(4_900_000_000));
        assert_eq!(est.model_estimates[0].calibrated_cycles, 2);

        // Plan-level baseline across Pro accounts: 3 cycles, 2 accounts, USD avg = 9800, Astra avg = 4.80B, Mini avg = 12.00B.
        let pb = est.plan_baseline.expect("pro plan baseline");
        assert_eq!(pb.plan, "pro");
        assert_eq!(pb.cycles, 3);
        assert_eq!(pb.accounts, 2);
        assert_eq!(pb.average_capacity_usd, Some(9_800.0));
        assert_eq!(pb.median_capacity_usd, Some(9_800.0));
        assert_eq!(pb.models.len(), 2);
        assert_eq!(pb.models[0].model, "gpt-6.3-astra");
        assert_eq!(pb.models[0].cycles, 3);
        assert_eq!(pb.models[0].accounts, 2);
        assert_eq!(pb.models[0].average_capacity_tokens, Some(4_800_000_000));
        assert_eq!(pb.models[1].model, "gpt-5.4-mini");
        assert_eq!(pb.models[1].cycles, 1);
        assert_eq!(pb.models[1].average_capacity_tokens, Some(12_000_000_000));
    }

    #[test]
    fn forward_drifted_headers_fold_cleanly_without_hijacking_or_wiping_close_account() {
        let root = std::env::temp_dir().join(format!("zgs-qcal-drift-{}", uuid::Uuid::new_v4().simple()));
        let home_a = root.join("home-a");
        let home_b = root.join("home-b");
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        fs::create_dir_all(home_b.join("sessions")).unwrap();
        let bridge_dir = root.join("bridge");
        fs::create_dir_all(&bridge_dir).unwrap();
        let bridge_file = bridge_dir.join("instances.json");
        fs::write(
            &bridge_file,
            serde_json::json!({ "instances": [{ "codexHome": home_b.to_string_lossy() }] }).to_string(),
        )
        .unwrap();
        let mut paths = test_paths(&root, home_a.clone());
        paths.bridge_registry = bridge_file;
        fs::create_dir_all(&paths.data_dir).unwrap();

        fs::write(home_a.join("auth.json"), r#"{"tokens":{"access_token":"t1","account_id":"acct-q"}}"#).unwrap();
        fs::write(home_b.join("auth.json"), r#"{"tokens":{"access_token":"t2","account_id":"acct-l"}}"#).unwrap();
        let sel_a = codex_account_selector("acct-q");
        let sel_b = codex_account_selector("acct-l");

        let now = Utc::now();
        let today_noon = now
            .with_timezone(&Local)
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .with_timezone(&Utc);

        // Two active accounts 74s apart — exact production geometry (`04:52:33Z` vs `04:53:47Z`).
        let reset_a = now + Duration::days(6);
        let reset_b = reset_a + Duration::seconds(74);

        let mk_tc = |ts: DateTime<Utc>, cum_all: i64, pct: f64, reset_epoch: i64| {
            serde_json::json!({
                "timestamp": ts.to_rfc3339(),
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "total_tokens": cum_all,
                            "input_tokens": cum_all * 9 / 10,
                            "cached_input_tokens": cum_all * 8 / 10
                        },
                        "last_token_usage": { "input_tokens": 100_000 }
                    },
                    "rate_limits": {
                        "limit_id": "codex",
                        "plan_type": "pro",
                        "primary": { "used_percent": pct, "window_minutes": 10080, "resets_at": reset_epoch }
                    }
                }
            })
            .to_string()
        };

        // Home A main rollout:
        // - Opening forward drift (+386s) at pct=0 before real locked cycle starts!
        // - Core 0..=16 ticks at `reset_a` (48M each)
        // - Mid-cycle forward drifts: +145s (+71s from sel_b!), +183s, +192s (+118s from sel_b!),
        //   +211s (+137s from sel_b, previously triggered near_ambig wipe of sel_b!), +336s, +33s, +61s,
        //   AND a 1-event coincidental fluke at exact +74s (`reset_b`, 0s from sel_b!) sandwiched mid-cycle!
        // - Tail forward drift (+226s) at pct=16 right after the last locked tick!
        let mut la = vec![serde_json::json!({
            "timestamp": (today_noon - Duration::minutes(15)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-6.3-astra", "service_tier": "standard" }
        })
        .to_string()];
        let mut ca = 0i64;
        // Opening drift (+386s)
        ca += 500_000;
        la.push(mk_tc(today_noon - Duration::minutes(10), ca, 0.0, reset_a.timestamp() + 386));
        for pct in 0..=16 {
            ca += 48_000_000;
            la.push(mk_tc(
                today_noon + Duration::seconds(pct as i64 * 10),
                ca,
                pct as f64,
                reset_a.timestamp(),
            ));
            if pct == 5 {
                for (off, drift) in [(1, 145), (2, 183), (3, 192), (4, 211), (5, 336)] {
                    ca += 200_000;
                    la.push(mk_tc(
                        today_noon + Duration::seconds(pct as i64 * 10 + off),
                        ca,
                        pct as f64,
                        reset_a.timestamp() + drift,
                    ));
                }
            }
            if pct == 10 {
                for (off, drift) in [(1, 33), (2, 61), (3, 74)] {
                    ca += 200_000;
                    la.push(mk_tc(
                        today_noon + Duration::seconds(pct as i64 * 10 + off),
                        ca,
                        pct as f64,
                        reset_a.timestamp() + drift,
                    ));
                }
            }
        }
        // Tail drift (+226s) right after pct=16
        ca += 500_000;
        la.push(mk_tc(today_noon + Duration::seconds(170), ca, 16.0, reset_a.timestamp() + 226));
        fs::write(home_a.join("sessions").join("rollout-a-drift.jsonl"), la.join("\n") + "\n").unwrap();

        // Standalone 1-event file in Home A with +145s drift (lands +71s from sel_b, outside sel_a's 120s!)
        let standalone_a = 1_000_000_i64;
        fs::write(
            home_a.join("sessions").join("rollout-a-solo-drift.jsonl"),
            mk_tc(today_noon + Duration::minutes(5), standalone_a, 16.0, reset_a.timestamp() + 145) + "\n",
        )
        .unwrap();

        // Home B rollout: 0..=16 ticks at `reset_b + 1s` (47M each) plus +427s & +783s mid-cycle drifts.
        let mut lb = vec![serde_json::json!({
            "timestamp": (today_noon - Duration::minutes(15)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-6.3-astra", "service_tier": "standard" }
        })
        .to_string()];
        let mut cb = 0i64;
        for pct in 0..=16 {
            cb += 47_000_000;
            lb.push(mk_tc(
                today_noon + Duration::seconds(pct as i64 * 10),
                cb,
                pct as f64,
                reset_b.timestamp() + 1,
            ));
            if pct == 8 {
                for (off, drift) in [(1, 427), (2, 783)] {
                    cb += 300_000;
                    lb.push(mk_tc(
                        today_noon + Duration::seconds(pct as i64 * 10 + off),
                        cb,
                        pct as f64,
                        reset_b.timestamp() + drift,
                    ));
                }
            }
        }
        fs::write(home_b.join("sessions").join("rollout-b-drift.jsonl"), lb.join("\n") + "\n").unwrap();

        let mut cards = vec![
            mk_card(&sel_a, reset_a, "pro"),
            mk_card(&sel_b, reset_b, "pro"),
        ];
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        assert!(refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now));

        // 100% exact reconciliation on BOTH accounts — ZERO lost tokens, ZERO hijack, ZERO wipeout!
        assert_eq!(cards[0].account_today_tokens, Some(ca + standalone_a));
        assert_eq!(cards[1].account_today_tokens, Some(cb));
        assert_eq!(cards[0].account_today_source.as_deref(), Some("local-jsonl"));
        assert_eq!(cards[1].account_today_source.as_deref(), Some("local-jsonl"));

        let ea = tracker
            .estimate_for(&sel_a, Some(&sel_a), "7d", 604_800, Some(reset_a))
            .expect("sel_a calibrated");
        let eb = tracker
            .estimate_for(&sel_b, Some(&sel_b), "7d", 604_800, Some(reset_b))
            .expect("sel_b calibrated");
        assert!((4_750_000_000..=4_900_000_000).contains(&ea.current_capacity_tokens.unwrap()));
        assert!((4_650_000_000..=4_800_000_000).contains(&eb.current_capacity_tokens.unwrap()));

        // Switched-out depleted pair 69s apart (`z***s` vs `z***n`) running earlier in the same
        // now-reassigned homes: a +6s forward drift on `sel_c` that coincidentally falls <=5s from
        // `sel_c`'s OWN `known_historical_resets` (+1s jitter) MUST still fold cleanly into `sel_c`
        // without causing `sel_c`/`sel_d` ambiguity or wiping their `account_today_tokens`!
        let sel_c = codex_account_selector("acct-zs");
        let sel_d = codex_account_selector("acct-zn");
        let reset_c = now + Duration::days(5);
        let reset_d = reset_c + Duration::seconds(69);
        let mut lc = vec![serde_json::json!({
            "timestamp": (today_noon - Duration::hours(3)).to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-6.3-astra", "service_tier": "standard" }
        })
        .to_string()];
        let mut cc = 0i64;
        for (idx, pct) in [94.0, 95.0, 96.0].into_iter().enumerate() {
            cc += 48_000_000;
            lc.push(mk_tc(
                today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60),
                cc,
                pct,
                reset_c.timestamp(),
            ));
            if pct == 95.0 {
                // Nested +6s (two events bracketing +12s) and +12s forward drifts: reproduces
                // exact production `17b567cb` where +6s falls <=5s from known_reset (reset_c + 1s).
                cc += 500_000;
                lc.push(mk_tc(
                    today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60 + 5),
                    cc,
                    95.0,
                    reset_c.timestamp() + 6,
                ));
                cc += 300_000;
                lc.push(mk_tc(
                    today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60 + 10),
                    cc,
                    95.0,
                    reset_c.timestamp() + 12,
                ));
                cc += 400_000;
                lc.push(mk_tc(
                    today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60 + 15),
                    cc,
                    95.0,
                    reset_c.timestamp() + 6,
                ));
            }
        }
        fs::write(home_a.join("sessions").join("rollout-c-earlier.jsonl"), lc.join("\n") + "\n").unwrap();
        let cd = 60_000_000_i64;
        fs::write(
            home_b.join("sessions").join("rollout-d-earlier.jsonl"),
            mk_tc(today_noon - Duration::hours(2), cd, 98.0, reset_d.timestamp()) + "\n",
        )
        .unwrap();

        let mut cards2 = vec![
            mk_card(&sel_a, reset_a, "pro"),
            mk_card(&sel_b, reset_b, "pro"),
            mk_card(&sel_c, reset_c, "pro"),
            mk_card(&sel_d, reset_d, "pro"),
        ];
        // Pre-seed `sel_c`'s known_resets with `reset_c + 1s` (exact production +1s server jitter).
        let mut card_c_jitter = mk_card(&sel_c, reset_c + Duration::seconds(1), "pro");
        card_c_jitter.windows[0].used_percent = Some(95.0);
        tracker.record_known_resets_from_cards(&[card_c_jitter]);
        assert!(refresh_and_apply(&paths, &mut cards2, &mut tracker, &Map::new(), now));
        assert_eq!(cards2[0].account_today_tokens, Some(ca + standalone_a));
        assert_eq!(cards2[1].account_today_tokens, Some(cb));
        assert_eq!(cards2[2].account_today_tokens, Some(cc));
        assert_eq!(cards2[3].account_today_tokens, Some(cd));

        // JWT/Cockpit `"chatgptpro"` badge during transient network timeout MUST still match `"pro"`
        // logs (never collapse to 0 or bleed into neighbor `sel_b`), AND even if `sel_a` is absent
        // from `cards` altogether, `sel_b` (with its own tight own-home cluster 74s away) MUST NOT
        // steal `home_a`'s foreign-home tokens via cluster-scan or Priority-2 fallback!
        let mut cards_jwt_plan = vec![
            mk_card(&sel_a, reset_a, "chatgptpro"),
            mk_card(&sel_b, reset_b, "pro"),
            mk_card(&sel_c, reset_c, "ChatGPT_Pro"),
            mk_card(&sel_d, reset_d, "chatgpt-pro"),
        ];
        refresh_and_apply(&paths, &mut cards_jwt_plan, &mut tracker, &Map::new(), now);
        assert_eq!(cards_jwt_plan[0].account_today_tokens, Some(ca + standalone_a));
        assert_eq!(cards_jwt_plan[1].account_today_tokens, Some(cb));
        assert_eq!(cards_jwt_plan[2].account_today_tokens, Some(cc));
        assert_eq!(cards_jwt_plan[3].account_today_tokens, Some(cd));

        let mut cards_without_a = vec![
            mk_card(&sel_b, reset_b, "pro"),
            mk_card(&sel_c, reset_c, "pro"),
            mk_card(&sel_d, reset_d, "pro"),
        ];
        refresh_and_apply(&paths, &mut cards_without_a, &mut tracker, &Map::new(), now);
        assert_eq!(
            cards_without_a[0].account_today_tokens,
            Some(cb),
            "neighbor sel_b must never steal unimported foreign-home tokens 74s away"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
