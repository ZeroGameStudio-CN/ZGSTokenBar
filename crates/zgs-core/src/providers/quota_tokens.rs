use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::paths::{AppPaths, atomic_write_locked};
use crate::providers::QuotaCard;
use crate::providers::strategy::window_duration_ticks;

pub const CODEX_QUOTA_TOKEN_HISTORY_SCHEMA: i32 = 1;
pub const CALIBRATION_VERSION: i32 = 2;
pub const JSONL_CLOSED_BUCKET_SOURCE_KEY: &str = "jsonl-closed-bucket";
pub const PROFILE_LIFETIME_SOURCE_KEY: &str = "profile-lifetime";
pub const ROLLOUT_FALLBACK_MODE_KEY: &str = "rollout-fallback";
pub const ROLLOUT_FALLBACK_PREFIX: &str = "rollout-fallback:";
pub const MINIMUM_CURRENT_SPAN_PERCENT: f64 = 5.0;
pub const MINIMUM_COMPLETED_SPAN_PERCENT: f64 = 15.0;
const PROFILE_ANCHOR_MIN_USED_PERCENT: f64 = 2.0;
const MAX_CALIBRATION_SAMPLES: usize = 3;
const MAX_KNOWN_RESETS: usize = 16;
const RESET_TOLERANCE_SECS: i64 = 120;

/// Verified per-model pure closed-bucket 100% capacity sample persisted inside a cycle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapacitySample {
    pub model: String,
    pub span_percent: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_usd: Option<f64>,
}

/// Per-model pure closed-bucket capacity estimate (current + calibrated multi-cycle mean/median).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelQuotaEstimate {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_capacity_usd: Option<f64>,
    #[serde(default)]
    pub current_span_percent: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_usd: Option<f64>,
    #[serde(default)]
    pub calibrated_cycles: i32,
}

/// Same-plan & same-window per-model pure-bucket calibrated baseline aggregated across accounts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanModelBaseline {
    pub model: String,
    pub cycles: i32,
    pub accounts: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_usd: Option<f64>,
}

/// Same-plan & same-window cross-cycle calibrated baseline (cross-model USD + per-model Tokens).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanQuotaBaseline {
    pub plan: String,
    pub cycles: i32,
    pub accounts: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<PlanModelBaseline>,
}

/// Read-only per-window token & 100% capacity estimate attached to `QuotaWindow` and CLI output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaTokenEstimate {
    pub observed_tokens: i64,
    pub observed_span_percent: f64,
    pub covers_cycle_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_average_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_capacity_tokens: Option<i64>,
    pub completed_cycles: i32,
    #[serde(default)]
    pub calibrated_cycles: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_tokens_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_tokens_max: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_usd_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_usd_max: Option<f64>,
    #[serde(default)]
    pub preliminary: bool,
    #[serde(default)]
    pub multi_device_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_coverage_percent: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_estimates: Vec<ModelQuotaEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_baseline: Option<PlanQuotaBaseline>,
    pub source: String,
}

impl QuotaTokenEstimate {
    /// Returns `(capacity_tokens, is_current_cycle)` preferring verified non-partial current-cycle
    /// observation over calibrated historical median. Legacy `average_capacity_tokens` is never
    /// promoted as primary, and `multi_device_partial` current readings never override a clean median.
    pub fn effective_capacity(&self) -> Option<(i64, bool)> {
        if !self.multi_device_partial {
            if let Some(cur) = self.current_capacity_tokens.filter(|&v| v > 0) {
                return Some((cur, true));
            }
        }
        self.median_capacity_tokens
            .filter(|&v| v > 0)
            .map(|med| (med, false))
    }

    /// Returns `(capacity_usd, is_current_cycle)` derived strictly from exact per-event model pricing
    /// inside closed buckets (never multiplied by platform-wide USD/token averages, and never promoting
    /// `multi_device_partial` current readings over a clean median).
    pub fn effective_usd(&self) -> Option<(f64, bool)> {
        if !self.multi_device_partial {
            if let Some(cur) = self
                .current_capacity_usd
                .filter(|v| v.is_finite() && *v > 0.0)
            {
                return Some((cur, true));
            }
        }
        self.median_capacity_usd
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|med| (med, false))
    }
}

/// Verified >=15% closed-bucket cycle sample persisted inside `codex-quota-token-history.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodexCalibrationSample {
    pub resets_at: DateTime<Utc>,
    pub span_percent: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelCapacitySample>,
    pub updated_at: DateTime<Utc>,
}

/// Persisted snapshot of the active cycle's closed-bucket telemetry so CLI/cold-start reads
/// return identical estimates without rescanning local JSONL logs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CurrentClosedBucketSnapshot {
    pub resets_at: DateTime<Utc>,
    pub closed_span_percent: i32,
    pub closed_runs: i32,
    pub observed_tokens: i64,
    pub covers_cycle_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_capacity_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_tokens_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_tokens_max: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_usd_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_usd_max: Option<f64>,
    #[serde(default)]
    pub preliminary: bool,
    #[serde(default)]
    pub multi_device_partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_coverage_percent: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelCapacitySample>,
    pub updated_at: DateTime<Utc>,
}

impl CurrentClosedBucketSnapshot {
    fn same_metrics(&self, other: &Self) -> bool {
        same_cycle(self.resets_at, other.resets_at)
            && self.closed_span_percent == other.closed_span_percent
            && self.closed_runs == other.closed_runs
            && self.observed_tokens == other.observed_tokens
            && self.covers_cycle_start == other.covers_cycle_start
            && self.current_capacity_tokens == other.current_capacity_tokens
            && self.current_capacity_usd == other.current_capacity_usd
            && self.capacity_tokens_min == other.capacity_tokens_min
            && self.capacity_tokens_max == other.capacity_tokens_max
            && self.capacity_usd_min == other.capacity_usd_min
            && self.capacity_usd_max == other.capacity_usd_max
            && self.preliminary == other.preliminary
            && self.multi_device_partial == other.multi_device_partial
            && self.local_coverage_percent == other.local_coverage_percent
            && self.models == other.models
    }
}

/// Optional outlier-immune calibration state inside schema v1 `CodexQuotaTokenSeriesHistory`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodexCalibrationHistory {
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<CurrentClosedBucketSnapshot>,
    #[serde(default)]
    pub samples: Vec<CodexCalibrationSample>,
    #[serde(default)]
    pub known_resets: Vec<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected_multi_device_resets: Vec<DateTime<Utc>>,
}

/// Canonicalize Codex plan names across OpenAI `/wham/usage` (`"pro"`, `"plus"`, `"free"`),
/// local JSONL logs (`"pro"`), and JWT / Cockpit metadata (`"chatgptpro"`, `"chatgpt_plus"`, ...),
/// so transient timeouts or Cockpit fallbacks never create false `"chatgptpro" != "pro"` mismatches.
pub fn normalize_codex_plan(raw: Option<&str>) -> Option<String> {
    let low = raw?.trim().to_ascii_lowercase();
    if low.is_empty() {
        return None;
    }
    let stripped = low
        .strip_prefix("chatgpt")
        .map(|rest| rest.trim_start_matches(['_', '-', ' ']))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(&low);
    Some(stripped.to_string())
}

impl CodexCalibrationHistory {
    fn new(plan: Option<&str>) -> Self {
        Self {
            version: CALIBRATION_VERSION,
            plan: normalize_codex_plan(plan),
            current: None,
            samples: Vec::new(),
            known_resets: Vec::new(),
            rejected_multi_device_resets: Vec::new(),
        }
    }

    fn record_known_reset(&mut self, resets_at: DateTime<Utc>, duration_secs: i64) -> bool {
        let changed = self.prune_idle_known_reset_flood(duration_secs);
        if let Some(pos) = self
            .known_resets
            .iter()
            .position(|&r| same_cycle(r, resets_at))
        {
            // Repair pre-lock idle drift (e.g. a 0% poll 110s before cycle lock) once an active
            // `>0%` timestamp arrives, without churning disk writes on normal ±3s server jitter.
            if (resets_at - self.known_resets[pos]).num_seconds().abs() > 3 {
                self.known_resets[pos] = resets_at;
                self.known_resets.sort();
                self.prune_idle_known_reset_flood(duration_secs);
                return true;
            }
            return changed;
        }
        if self.known_resets.len() >= MAX_KNOWN_RESETS
            && self.known_resets.first().is_some_and(|&oldest| resets_at <= oldest)
        {
            return changed;
        }
        self.known_resets.push(resets_at);
        self.known_resets.sort();
        self.prune_idle_known_reset_flood(duration_secs);
        if self.known_resets.len() > MAX_KNOWN_RESETS {
            let excess = self.known_resets.len() - MAX_KNOWN_RESETS;
            self.known_resets.drain(0..excess);
        }
        true
    }

    /// Collapse legacy idle-0% rolling poll floods (monotonically ascending timestamps spaced
    /// `<= min(15m, duration/10)` apart leading up to the cycle's locked reset) while keeping
    /// every sample-backed reset and distinct real cycle untouched.
    fn prune_idle_known_reset_flood(&mut self, duration_secs: i64) -> bool {
        if self.known_resets.len() < 2 {
            return false;
        }
        let step_max_secs = (duration_secs / 10).clamp(60, 15 * 60);
        let orig = self.known_resets.clone();
        self.known_resets.sort();
        self.known_resets.dedup();
        let len = self.known_resets.len();
        let mut kept = Vec::with_capacity(len);
        for i in 0..len {
            let curr = self.known_resets[i];
            if i + 1 < len {
                let next = self.known_resets[i + 1];
                let gap = (next - curr).num_seconds();
                let sample_backed = self
                    .samples
                    .iter()
                    .any(|s| same_cycle(s.resets_at, curr));
                if gap <= step_max_secs && !sample_backed {
                    continue;
                }
            }
            kept.push(curr);
        }
        if kept != orig {
            self.known_resets = kept;
            true
        } else {
            false
        }
    }

    /// Evict historical samples that belong to an obsolete quota regime (e.g., before an official
    /// 2x/4x limit increase or confirmed multi-cycle cut) so mixed-regime averages never skew baselines.
    fn prune_regime_outliers(&mut self) -> bool {
        if self.samples.len() < 2 {
            return false;
        }
        self.samples.sort_by_key(|s| s.resets_at);
        let keep: Vec<bool> = (0..self.samples.len())
            .map(|i| !sample_superseded_by_newer(&self.samples[i], &self.samples[i + 1..]))
            .collect();
        if keep.iter().all(|&k| k) {
            return false;
        }
        let mut idx = 0usize;
        self.samples.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
        true
    }

    fn record_rejected_multi_device(&mut self, resets_at: DateTime<Utc>) -> bool {
        if self
            .rejected_multi_device_resets
            .iter()
            .any(|&r| same_cycle(r, resets_at))
        {
            return false;
        }
        if self.rejected_multi_device_resets.len() >= MAX_KNOWN_RESETS
            && self
                .rejected_multi_device_resets
                .first()
                .is_some_and(|&oldest| resets_at <= oldest)
        {
            return false;
        }
        self.rejected_multi_device_resets.push(resets_at);
        self.rejected_multi_device_resets.sort();
        if self.rejected_multi_device_resets.len() > MAX_KNOWN_RESETS {
            let excess = self.rejected_multi_device_resets.len() - MAX_KNOWN_RESETS;
            self.rejected_multi_device_resets.drain(0..excess);
        }
        true
    }

    fn is_rejected_multi_device(&self, resets_at: DateTime<Utc>) -> bool {
        self.rejected_multi_device_resets
            .iter()
            .any(|&r| same_cycle(r, resets_at))
    }

    fn remove_sample(&mut self, resets_at: DateTime<Utc>) -> bool {
        let before = self.samples.len();
        self.samples.retain(|s| !same_cycle(s.resets_at, resets_at));
        self.samples.len() != before
    }

    fn sync_plan(&mut self, plan: Option<&str>) -> bool {
        let Some(next) = normalize_codex_plan(plan) else {
            return false;
        };
        if let Some(prev) = &self.plan {
            let prev_norm = normalize_codex_plan(Some(prev.as_str()));
            if prev_norm.as_deref() != Some(next.as_str()) {
                self.plan = Some(next);
                self.samples.clear();
                self.current = None;
                self.known_resets.clear();
                self.rejected_multi_device_resets.clear();
                return true;
            }
            if *prev != next {
                self.plan = Some(next);
                return true;
            }
            return false;
        }
        self.plan = Some(next);
        true
    }

    fn median_tokens(&self) -> Option<i64> {
        let mut vals: Vec<i64> = self
            .samples
            .iter()
            .filter_map(|s| s.capacity_tokens.filter(|&v| v > 0))
            .collect();
        median_i64(&mut vals)
    }

    fn median_usd(&self) -> Option<f64> {
        let mut vals: Vec<f64> = self
            .samples
            .iter()
            .filter_map(|s| s.capacity_usd.filter(|v| v.is_finite() && *v > 0.0))
            .collect();
        median_usd(&mut vals)
    }

    fn average_usd(&self) -> Option<f64> {
        let vals: Vec<f64> = self
            .samples
            .iter()
            .filter_map(|s| s.capacity_usd.filter(|v| v.is_finite() && *v > 0.0))
            .collect();
        mean_usd(&vals)
    }

    fn model_estimates(&self, current_models: &[ModelCapacitySample]) -> Vec<ModelQuotaEstimate> {
        struct Acc {
            cur_tok: Option<i64>,
            cur_usd: Option<f64>,
            cur_span: i32,
            tok_vals: Vec<i64>,
            usd_vals: Vec<f64>,
            cycles: i32,
        }
        let mut by_model: BTreeMap<String, Acc> = BTreeMap::new();
        for cm in current_models {
            let key = cm.model.trim();
            if key.is_empty() {
                continue;
            }
            let e = by_model.entry(key.to_string()).or_insert_with(|| Acc {
                cur_tok: None,
                cur_usd: None,
                cur_span: 0,
                tok_vals: Vec::new(),
                usd_vals: Vec::new(),
                cycles: 0,
            });
            e.cur_tok = cm.capacity_tokens.filter(|&v| v > 0);
            e.cur_usd = cm.capacity_usd.filter(|v| v.is_finite() && *v > 0.0);
            e.cur_span = cm.span_percent.max(0);
        }
        for s in &self.samples {
            for ms in &s.models {
                let key = ms.model.trim();
                if key.is_empty() {
                    continue;
                }
                let tok = ms.capacity_tokens.filter(|&v| v > 0);
                let usd = ms.capacity_usd.filter(|v| v.is_finite() && *v > 0.0);
                if tok.is_none() && usd.is_none() {
                    continue;
                }
                let e = by_model.entry(key.to_string()).or_insert_with(|| Acc {
                    cur_tok: None,
                    cur_usd: None,
                    cur_span: 0,
                    tok_vals: Vec::new(),
                    usd_vals: Vec::new(),
                    cycles: 0,
                });
                e.cycles += 1;
                if let Some(t) = tok {
                    e.tok_vals.push(t);
                }
                if let Some(u) = usd {
                    e.usd_vals.push(u);
                }
            }
        }
        let mut out: Vec<ModelQuotaEstimate> = by_model
            .into_iter()
            .filter_map(|(model, mut acc)| {
                let avg_tok = mean_i64(&acc.tok_vals);
                let med_tok = median_i64(&mut acc.tok_vals);
                let avg_usd = mean_usd(&acc.usd_vals);
                let med_usd = median_usd(&mut acc.usd_vals);
                if acc.cur_tok.is_none()
                    && acc.cur_usd.is_none()
                    && avg_tok.is_none()
                    && avg_usd.is_none()
                {
                    return None;
                }
                Some(ModelQuotaEstimate {
                    model,
                    current_capacity_tokens: acc.cur_tok,
                    current_capacity_usd: acc.cur_usd,
                    current_span_percent: acc.cur_span,
                    average_capacity_tokens: avg_tok,
                    median_capacity_tokens: med_tok,
                    average_capacity_usd: avg_usd,
                    median_capacity_usd: med_usd,
                    calibrated_cycles: acc.cycles,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            b.calibrated_cycles
                .cmp(&a.calibrated_cycles)
                .then_with(|| b.current_span_percent.cmp(&a.current_span_percent))
                .then_with(|| a.model.cmp(&b.model))
        });
        out
    }
}

fn mean_i64(vals: &[i64]) -> Option<i64> {
    if vals.is_empty() {
        return None;
    }
    let avg = vals.iter().map(|&v| v as f64).sum::<f64>() / (vals.len() as f64);
    (avg.is_finite() && avg > 0.0).then_some(avg.round() as i64)
}

/// Compare a newer calibrated cycle against an older one to detect >=2x quota-regime shifts.
/// Prefers cross-model USD (immune to model mix changes); falls back to Tokens only when both
/// lack USD and share compatible model identity.
fn sample_regime_ratio(
    newer: &CodexCalibrationSample,
    older: &CodexCalibrationSample,
) -> Option<f64> {
    if let (Some(nu), Some(ou)) = (
        newer.capacity_usd.filter(|v| v.is_finite() && *v > 0.0),
        older.capacity_usd.filter(|v| v.is_finite() && *v > 0.0),
    ) {
        return Some(nu / ou);
    }
    let same_model = match (newer.models.as_slice(), older.models.as_slice()) {
        ([], []) => true,
        ([a], [b]) => a.model.eq_ignore_ascii_case(&b.model),
        _ => false,
    };
    if same_model
        && let (Some(nt), Some(ot)) = (
            newer.capacity_tokens.filter(|&v| v > 0),
            older.capacity_tokens.filter(|&v| v > 0),
        )
    {
        return Some(nt as f64 / ot as f64);
    }
    None
}

/// True iff `candidate` is obsolete compared to strictly newer cycles in `newer`:
/// - Any single verified newer cycle >= 2.0x higher (impossible via multi-device partiality,
///   proving `candidate` came from an older lower-quota regime or undetected historical partial).
/// - Or >= 2 verified newer cycles both <= 0.5x lower (confirming a real downward quota cut
///   without evicting on a single-cycle undetected multi-device dip).
fn sample_superseded_by_newer(
    candidate: &CodexCalibrationSample,
    newer: &[CodexCalibrationSample],
) -> bool {
    let mut lower_confirmed = 0usize;
    for n in newer {
        if n.resets_at <= candidate.resets_at + Duration::seconds(RESET_TOLERANCE_SECS) {
            continue;
        }
        let Some(ratio) = sample_regime_ratio(n, candidate) else {
            continue;
        };
        if ratio >= 2.0 {
            return true;
        }
        if ratio <= 0.5 {
            lower_confirmed += 1;
            if lower_confirmed >= 2 {
                return true;
            }
        }
    }
    false
}

fn filter_inliers_f64<'a, T>(items: &'a [(T, f64)]) -> Vec<&'a (T, f64)> {
    if items.len() < 3 {
        return items.iter().collect();
    }
    let mut sorted: Vec<f64> = items.iter().map(|(_, v)| *v).collect();
    let Some(med) = median_usd(&mut sorted) else {
        return items.iter().collect();
    };
    let lo = 0.5 * med;
    let hi = 2.0 * med;
    let kept: Vec<&'a (T, f64)> = items.iter().filter(|(_, v)| *v >= lo && *v <= hi).collect();
    if kept.is_empty() {
        items.iter().collect()
    } else {
        kept
    }
}

fn filter_inliers_i64<'a, T>(items: &'a [(T, i64)]) -> Vec<&'a (T, i64)> {
    if items.len() < 3 {
        return items.iter().collect();
    }
    let mut sorted: Vec<i64> = items.iter().map(|(_, v)| *v).collect();
    let Some(med) = median_i64(&mut sorted) else {
        return items.iter().collect();
    };
    let lo = (med as f64 * 0.5).floor() as i64;
    let hi = (med as f64 * 2.0).ceil() as i64;
    let kept: Vec<&'a (T, i64)> = items.iter().filter(|(_, v)| *v >= lo && *v <= hi).collect();
    if kept.is_empty() {
        items.iter().collect()
    } else {
        kept
    }
}

fn median_i64(vals: &mut [i64]) -> Option<i64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    let n = vals.len();
    if n % 2 == 1 {
        Some(vals[n / 2])
    } else {
        Some(((vals[n / 2 - 1] as f64 + vals[n / 2] as f64) / 2.0).round() as i64)
    }
}

fn mean_usd(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let avg = vals.iter().copied().sum::<f64>() / (vals.len() as f64);
    (avg.is_finite() && avg > 0.0).then_some((avg * 100.0).round() / 100.0)
}

fn median_usd(vals: &mut [f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f64::total_cmp);
    let n = vals.len();
    let raw = if n % 2 == 1 {
        vals[n / 2]
    } else {
        (vals[n / 2 - 1] + vals[n / 2]) / 2.0
    };
    (raw.is_finite() && raw > 0.0).then_some((raw * 100.0).round() / 100.0)
}

/// On-disk schema v1 compatible with existing `codex-quota-token-history.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexQuotaTokenHistory {
    pub schema_version: i32,
    #[serde(default)]
    pub series: Vec<CodexQuotaTokenSeriesHistory>,
}

impl Default for CodexQuotaTokenHistory {
    fn default() -> Self {
        Self {
            schema_version: CODEX_QUOTA_TOKEN_HISTORY_SCHEMA,
            series: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexQuotaTokenSourceCursor {
    pub source_key: String,
    pub last_captured_at: DateTime<Utc>,
    pub last_total_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexQuotaTokenSeriesHistory {
    pub card_key: String,
    pub window_label: String,
    pub duration_ticks: i64,
    #[serde(default)]
    pub current_resets_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub current_min_used_percent: Option<f64>,
    #[serde(default)]
    pub current_max_used_percent: Option<f64>,
    #[serde(default)]
    pub current_observed_tokens: i64,
    #[serde(default)]
    pub current_last_observed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub current_sources: Vec<CodexQuotaTokenSourceCursor>,
    #[serde(default)]
    pub current_active_source: Option<String>,
    #[serde(default)]
    pub current_active_observed_tokens: i64,
    #[serde(default)]
    pub current_source_started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub current_source_min_used_percent: Option<f64>,
    #[serde(default)]
    pub current_source_max_used_percent: Option<f64>,
    #[serde(default)]
    pub current_profile_regressed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_profile_anchor_used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_profile_anchor_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_profile_safe_used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_profile_safe_tokens: Option<i64>,
    #[serde(default)]
    pub completed_cycle_count: i32,
    #[serde(default)]
    pub capacity_token_sum: i64,
    #[serde(default)]
    pub max_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration: Option<CodexCalibrationHistory>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct SeriesKey {
    card_key: String,
    window_label: String,
    duration_ticks: i64,
}

#[derive(Debug, Clone)]
struct SeriesState {
    key: SeriesKey,
    current_resets_at: Option<DateTime<Utc>>,
    current_cycle_started_at: Option<DateTime<Utc>>,
    current_min_used_percent: Option<f64>,
    current_max_used_percent: Option<f64>,
    current_observed_tokens: i64,
    current_last_observed_at: Option<DateTime<Utc>>,
    current_sources: BTreeMap<String, (DateTime<Utc>, i64)>,
    current_active_source: Option<String>,
    current_active_observed_tokens: i64,
    current_source_started_at: Option<DateTime<Utc>>,
    current_source_min_used_percent: Option<f64>,
    current_source_max_used_percent: Option<f64>,
    current_profile_regressed: bool,
    current_profile_anchor_used_percent: Option<f64>,
    current_profile_anchor_tokens: Option<i64>,
    current_profile_safe_used_percent: Option<f64>,
    current_profile_safe_tokens: Option<i64>,
    completed_cycle_count: i32,
    capacity_token_sum: i64,
    max_capacity_tokens: Option<i64>,
    calibration: Option<CodexCalibrationHistory>,
}

impl SeriesState {
    fn new(key: SeriesKey) -> Self {
        Self {
            key,
            current_resets_at: None,
            current_cycle_started_at: None,
            current_min_used_percent: None,
            current_max_used_percent: None,
            current_observed_tokens: 0,
            current_last_observed_at: None,
            current_sources: BTreeMap::new(),
            current_active_source: None,
            current_active_observed_tokens: 0,
            current_source_started_at: None,
            current_source_min_used_percent: None,
            current_source_max_used_percent: None,
            current_profile_regressed: false,
            current_profile_anchor_used_percent: None,
            current_profile_anchor_tokens: None,
            current_profile_safe_used_percent: None,
            current_profile_safe_tokens: None,
            completed_cycle_count: 0,
            capacity_token_sum: 0,
            max_capacity_tokens: None,
            calibration: None,
        }
    }

    fn from_history(src: CodexQuotaTokenSeriesHistory) -> Option<Self> {
        let card_key = src.card_key.trim().to_string();
        if card_key.is_empty() || src.duration_ticks <= 0 {
            return None;
        }
        let window_label = normalize_window_label(&src.window_label, src.duration_ticks);
        if window_label.is_empty()
            || src.current_observed_tokens < 0
            || src.current_active_observed_tokens < 0
            || src.completed_cycle_count < 0
            || src.capacity_token_sum < 0
            || src.max_capacity_tokens.is_some_and(|v| v < 0)
        {
            return None;
        }
        let min_pct = src
            .current_min_used_percent
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let max_pct = src
            .current_max_used_percent
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        if min_pct.is_some() != max_pct.is_some() {
            return None;
        }
        let mut sources = BTreeMap::new();
        for c in src.current_sources {
            let k = c.source_key.trim();
            if k.is_empty() || c.last_total_tokens < 0 {
                return None;
            }
            sources.insert(k.to_string(), (c.last_captured_at, c.last_total_tokens));
        }
        let had_active_source = src.current_active_source.is_some();
        let active_source = src
            .current_active_source
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if sources.contains_key(PROFILE_LIFETIME_SOURCE_KEY) {
                    Some(PROFILE_LIFETIME_SOURCE_KEY.to_string())
                } else if sources.keys().any(|k| k.starts_with(ROLLOUT_FALLBACK_PREFIX)) {
                    Some(ROLLOUT_FALLBACK_MODE_KEY.to_string())
                } else {
                    None
                }
            });
        let active_obs = if !had_active_source && active_source.is_some() {
            src.current_observed_tokens
        } else {
            src.current_active_observed_tokens
        };
        let calibration = src.calibration.and_then(|mut c| {
            if c.version == CALIBRATION_VERSION {
                Some(c)
            } else if c.version == 1 {
                // Upgrade v1 -> v2: keep known resets, discard boundary-truncated v1 samples so v2
                // cleanly re-bootstraps complete cycles inside the 21-day window.
                let mut known = std::mem::take(&mut c.known_resets);
                if let Some(cur) = &c.current {
                    if !known.iter().any(|&r| same_cycle(r, cur.resets_at)) {
                        known.push(cur.resets_at);
                    }
                }
                known.sort();
                Some(CodexCalibrationHistory {
                    version: CALIBRATION_VERSION,
                    plan: c.plan,
                    current: None,
                    samples: Vec::new(),
                    known_resets: known,
                    rejected_multi_device_resets: Vec::new(),
                })
            } else {
                None
            }
        });
        let anchor_pct = src
            .current_profile_anchor_used_percent
            .filter(|v| v.is_finite() && (PROFILE_ANCHOR_MIN_USED_PERCENT..95.0).contains(v));
        let anchor_tok = src.current_profile_anchor_tokens.filter(|&v| v >= 0);
        let (anchor_pct, anchor_tok) = match (anchor_pct, anchor_tok) {
            (Some(p), Some(t)) => (Some(p), Some(t)),
            _ => (None, None),
        };
        let safe_pct = src
            .current_profile_safe_used_percent
            .filter(|v| v.is_finite() && (PROFILE_ANCHOR_MIN_USED_PERCENT..95.0).contains(v));
        let safe_tok = src.current_profile_safe_tokens.filter(|&v| v >= 0);
        let (safe_pct, safe_tok) = match (safe_pct, safe_tok) {
            (Some(p), Some(t)) => (Some(p), Some(t)),
            _ => (None, None),
        };
        let key = SeriesKey {
            card_key,
            window_label,
            duration_ticks: src.duration_ticks,
        };
        Some(Self {
            key,
            current_resets_at: src.current_resets_at,
            current_cycle_started_at: src.current_last_observed_at,
            current_min_used_percent: min_pct,
            current_max_used_percent: max_pct,
            current_observed_tokens: src.current_observed_tokens,
            current_last_observed_at: src.current_last_observed_at,
            current_sources: sources,
            current_active_source: active_source,
            current_active_observed_tokens: active_obs,
            current_source_started_at: src.current_source_started_at.or(src.current_last_observed_at),
            current_source_min_used_percent: src.current_source_min_used_percent.or(max_pct),
            current_source_max_used_percent: src.current_source_max_used_percent.or(max_pct),
            current_profile_regressed: src.current_profile_regressed,
            current_profile_anchor_used_percent: anchor_pct,
            current_profile_anchor_tokens: anchor_tok,
            current_profile_safe_used_percent: safe_pct,
            current_profile_safe_tokens: safe_tok,
            completed_cycle_count: src.completed_cycle_count,
            capacity_token_sum: src.capacity_token_sum,
            max_capacity_tokens: src.max_capacity_tokens,
            calibration,
        })
    }

    fn to_history(&self) -> CodexQuotaTokenSeriesHistory {
        CodexQuotaTokenSeriesHistory {
            card_key: self.key.card_key.clone(),
            window_label: self.key.window_label.clone(),
            duration_ticks: self.key.duration_ticks,
            current_resets_at: self.current_resets_at,
            current_min_used_percent: self.current_min_used_percent,
            current_max_used_percent: self.current_max_used_percent,
            current_observed_tokens: self.current_observed_tokens,
            current_last_observed_at: self.current_last_observed_at,
            current_sources: self
                .current_sources
                .iter()
                .map(|(k, (ts, tok))| CodexQuotaTokenSourceCursor {
                    source_key: k.clone(),
                    last_captured_at: *ts,
                    last_total_tokens: *tok,
                })
                .collect(),
            current_active_source: self.current_active_source.clone(),
            current_active_observed_tokens: self.current_active_observed_tokens,
            current_source_started_at: self.current_source_started_at,
            current_source_min_used_percent: self.current_source_min_used_percent,
            current_source_max_used_percent: self.current_source_max_used_percent,
            current_profile_regressed: self.current_profile_regressed,
            current_profile_anchor_used_percent: self.current_profile_anchor_used_percent,
            current_profile_anchor_tokens: self.current_profile_anchor_tokens,
            current_profile_safe_used_percent: self.current_profile_safe_used_percent,
            current_profile_safe_tokens: self.current_profile_safe_tokens,
            completed_cycle_count: self.completed_cycle_count,
            capacity_token_sum: self.capacity_token_sum,
            max_capacity_tokens: self.max_capacity_tokens,
            calibration: self.calibration.clone(),
        }
    }

    fn current_span(&self) -> f64 {
        match (self.current_min_used_percent, self.current_max_used_percent) {
            (Some(min), Some(max)) => (max - min).clamp(0.0, 100.0),
            _ => 0.0,
        }
    }

    fn is_fallback_mode(&self) -> bool {
        self.current_active_source.as_deref() == Some(ROLLOUT_FALLBACK_MODE_KEY)
            || (self.current_active_source.is_none()
                && self
                    .current_sources
                    .keys()
                    .any(|k| k.starts_with(ROLLOUT_FALLBACK_PREFIX)))
    }

    fn complete_cycle(&mut self) {
        if self.current_max_used_percent.is_some_and(|m| m >= 99.5) {
            return;
        }
        let span = self.current_span();
        if let Some(cap) = calculate_capacity(
            self.current_observed_tokens,
            span,
            MINIMUM_COMPLETED_SPAN_PERCENT,
        ) {
            self.completed_cycle_count = self.completed_cycle_count.saturating_add(1);
            self.capacity_token_sum = self.capacity_token_sum.saturating_add(cap);
            self.max_capacity_tokens = Some(self.max_capacity_tokens.map_or(cap, |m| m.max(cap)));
        }
    }

    fn reset_active_source(&mut self) {
        self.current_active_source = None;
        self.current_active_observed_tokens = 0;
        self.current_source_started_at = None;
        self.current_source_min_used_percent = None;
        self.current_source_max_used_percent = None;
        self.current_profile_regressed = false;
        self.current_profile_anchor_used_percent = None;
        self.current_profile_anchor_tokens = None;
        self.current_profile_safe_used_percent = None;
        self.current_profile_safe_tokens = None;
    }

    fn maybe_set_profile_anchor(&mut self, used_percent: f64, lifetime_tokens: i64) {
        if self.current_profile_regressed {
            return;
        }
        if (PROFILE_ANCHOR_MIN_USED_PERCENT..95.0).contains(&used_percent) && lifetime_tokens >= 0 {
            if self.current_profile_anchor_used_percent.is_none() {
                self.current_profile_anchor_used_percent = Some(used_percent);
                self.current_profile_anchor_tokens = Some(lifetime_tokens);
            }
            // Record paired `<95%` checkpoint at the exact same observation so upward spikes
            // or later `>=95%` saturation never blind or skew multi-device rate cross-checks.
            if self
                .current_profile_safe_tokens
                .is_none_or(|prev| lifetime_tokens >= prev)
                && self
                    .current_profile_safe_used_percent
                    .is_none_or(|prev| used_percent >= prev)
            {
                self.current_profile_safe_used_percent = Some(used_percent);
                self.current_profile_safe_tokens = Some(lifetime_tokens);
            }
        }
    }

    fn update_current_range(&mut self, used: f64) {
        self.current_min_used_percent = Some(
            self.current_min_used_percent
                .map_or(used, |m| m.min(used)),
        );
        self.current_max_used_percent = Some(
            self.current_max_used_percent
                .map_or(used, |m| m.max(used)),
        );
    }

    fn update_source_range(&mut self, used: f64) {
        self.current_source_min_used_percent = Some(
            self.current_source_min_used_percent
                .map_or(used, |m| m.min(used)),
        );
        self.current_source_max_used_percent = Some(
            self.current_source_max_used_percent
                .map_or(used, |m| m.max(used)),
        );
    }

    fn observe_profile(
        &mut self,
        captured_at: DateTime<Utc>,
        used_percent: f64,
        resets_at: DateTime<Utc>,
        lifetime_tokens: i64,
    ) -> bool {
        let mut rolled = false;
        if let Some(cur_reset) = self.current_resets_at {
            if !same_cycle(cur_reset, resets_at) {
                if resets_at < cur_reset - Duration::seconds(RESET_TOLERANCE_SECS)
                    || self
                        .current_cycle_started_at
                        .is_some_and(|start| captured_at < start)
                {
                    return false;
                }
                self.complete_cycle();
                self.current_resets_at = Some(resets_at);
                self.current_cycle_started_at = Some(captured_at);
                self.current_min_used_percent = None;
                self.current_max_used_percent = None;
                self.current_observed_tokens = 0;
                self.current_last_observed_at = None;
                self.current_sources.clear();
                self.reset_active_source();
                rolled = true;
            } else if used_percent > 0.0
                && self.current_max_used_percent.is_none_or(|m| m <= 0.0)
                && (resets_at - cur_reset).num_seconds().abs() > 3
            {
                self.current_resets_at = Some(resets_at);
                rolled = true;
            }
        } else {
            self.current_resets_at = Some(resets_at);
            self.current_cycle_started_at = Some(captured_at);
            rolled = true;
        }

        // Never accumulate async `lifetime_tokens` deltas while pinned at 100% (credits overflow),
        // but preserve `rolled` so a cycle rollover onto a 100%-used window is still persisted.
        if used_percent >= 99.5 {
            return rolled;
        }

        // Transitioning from rollout fallback to profile-lifetime inside the same cycle.
        if self.is_fallback_mode() {
            let Some(&(prev_at, prev_tok)) = self.current_sources.get(PROFILE_LIFETIME_SOURCE_KEY) else {
                self.current_sources.clear();
                self.current_sources
                    .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, lifetime_tokens));
                self.current_active_source = Some(PROFILE_LIFETIME_SOURCE_KEY.into());
                self.current_active_observed_tokens = 0;
                self.current_source_started_at = Some(captured_at);
                self.current_source_min_used_percent = Some(used_percent);
                self.current_source_max_used_percent = Some(used_percent);
                self.current_profile_regressed = false;
                self.current_profile_anchor_used_percent = None;
                self.current_profile_anchor_tokens = None;
                self.maybe_set_profile_anchor(used_percent, lifetime_tokens);
                self.update_current_range(used_percent);
                self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
                return true;
            };
            if captured_at < prev_at || (captured_at == prev_at && lifetime_tokens <= prev_tok) {
                return rolled;
            }
            if lifetime_tokens <= prev_tok {
                self.current_sources
                    .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, prev_tok));
                if lifetime_tokens < prev_tok {
                    self.current_profile_regressed = true;
                    self.current_profile_anchor_used_percent = None;
                    self.current_profile_anchor_tokens = None;
                }
                return true;
            }
            if self.current_profile_regressed {
                return rolled;
            }
            let official_delta = lifetime_tokens - prev_tok;
            let completed_segments =
                (self.current_observed_tokens - self.current_active_observed_tokens).max(0);
            self.current_observed_tokens = completed_segments.saturating_add(official_delta);
            self.current_active_observed_tokens = official_delta;
            self.current_sources.clear();
            self.current_sources
                .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, lifetime_tokens));
            self.current_active_source = Some(PROFILE_LIFETIME_SOURCE_KEY.into());
            self.current_source_started_at = Some(captured_at);
            self.current_source_min_used_percent = Some(used_percent);
            self.current_source_max_used_percent = Some(used_percent);
            self.current_profile_regressed = false;
            self.maybe_set_profile_anchor(used_percent, lifetime_tokens);
            self.update_current_range(used_percent);
            self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
            return true;
        }

        // Legacy non-fallback non-profile source migration inside the same cycle.
        if !self.current_sources.contains_key(PROFILE_LIFETIME_SOURCE_KEY)
            && !self.current_sources.is_empty()
        {
            self.current_resets_at = Some(resets_at);
            self.current_cycle_started_at = Some(captured_at);
            self.current_min_used_percent = None;
            self.current_max_used_percent = None;
            self.current_observed_tokens = 0;
            self.current_last_observed_at = None;
            self.current_sources.clear();
            self.reset_active_source();
            rolled = true;
        }

        let Some(&(prev_at, prev_tok)) = self.current_sources.get(PROFILE_LIFETIME_SOURCE_KEY) else {
            self.current_sources
                .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, lifetime_tokens));
            self.current_active_source = Some(PROFILE_LIFETIME_SOURCE_KEY.into());
            self.current_active_observed_tokens = 0;
            self.current_source_started_at = Some(captured_at);
            self.current_source_min_used_percent = Some(used_percent);
            self.current_source_max_used_percent = Some(used_percent);
            self.current_profile_regressed = false;
            self.maybe_set_profile_anchor(used_percent, lifetime_tokens);
            self.update_current_range(used_percent);
            self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
            return true;
        };

        if captured_at < prev_at || (captured_at == prev_at && lifetime_tokens <= prev_tok) {
            return rolled;
        }

        if lifetime_tokens < prev_tok {
            self.current_sources
                .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, prev_tok));
            self.current_profile_regressed = true;
            self.current_profile_anchor_used_percent = None;
            self.current_profile_anchor_tokens = None;
            self.current_profile_safe_used_percent = None;
            self.current_profile_safe_tokens = None;
            self.update_source_range(used_percent);
            self.update_current_range(used_percent);
            self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
            return true;
        }

        if self.current_profile_regressed {
            // Keep regression latch active for the remainder of the current cycle.
            self.current_sources
                .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, lifetime_tokens));
            self.update_source_range(used_percent);
            self.update_current_range(used_percent);
            self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
            return true;
        }

        let delta = lifetime_tokens - prev_tok;
        self.current_observed_tokens = self.current_observed_tokens.saturating_add(delta);
        self.current_active_observed_tokens =
            self.current_active_observed_tokens.saturating_add(delta);
        self.current_sources
            .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, lifetime_tokens));
        if delta > 0 {
            self.current_source_started_at = Some(captured_at);
            self.current_source_min_used_percent = Some(used_percent);
            self.current_source_max_used_percent = Some(used_percent);
        } else {
            self.update_source_range(used_percent);
        }
        self.maybe_set_profile_anchor(used_percent, lifetime_tokens);
        self.update_current_range(used_percent);
        self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
        true
    }

    fn to_estimate(&self, window_resets_at: Option<DateTime<Utc>>) -> Option<QuotaTokenEstimate> {
        let legacy_avg = if self.completed_cycle_count > 0 && self.capacity_token_sum > 0 {
            Some((self.capacity_token_sum as f64 / self.completed_cycle_count as f64).round() as i64)
        } else {
            None
        };

        if let Some(cal) = &self.calibration {
            let median_tok = cal.median_tokens();
            let median_usd = cal.median_usd();
            let cal_avg_usd = cal.average_usd();
            let cal_cycles = cal.samples.len() as i32;
            let cur_match = cal.current.as_ref().filter(|cur| match window_resets_at {
                Some(ra) => same_cycle(cur.resets_at, ra),
                None => false,
            });
            if let Some(cur) = cur_match {
                let model_estimates = cal.model_estimates(&cur.models);
                return Some(QuotaTokenEstimate {
                    observed_tokens: cur.observed_tokens,
                    observed_span_percent: cur.closed_span_percent as f64,
                    covers_cycle_start: cur.covers_cycle_start,
                    current_capacity_tokens: cur.current_capacity_tokens,
                    current_capacity_usd: cur.current_capacity_usd,
                    average_capacity_tokens: legacy_avg,
                    calibrated_average_usd: cal_avg_usd,
                    median_capacity_tokens: median_tok,
                    median_capacity_usd: median_usd,
                    max_capacity_tokens: self.max_capacity_tokens.filter(|&v| v > 0),
                    completed_cycles: self.completed_cycle_count,
                    calibrated_cycles: cal_cycles,
                    capacity_tokens_min: cur.capacity_tokens_min,
                    capacity_tokens_max: cur.capacity_tokens_max,
                    capacity_usd_min: cur.capacity_usd_min,
                    capacity_usd_max: cur.capacity_usd_max,
                    preliminary: cur.preliminary,
                    multi_device_partial: cur.multi_device_partial,
                    local_coverage_percent: cur.local_coverage_percent,
                    model_estimates,
                    plan_baseline: None,
                    source: JSONL_CLOSED_BUCKET_SOURCE_KEY.into(),
                });
            }
            if cal_cycles > 0 {
                let model_estimates = cal.model_estimates(&[]);
                return Some(QuotaTokenEstimate {
                    observed_tokens: 0,
                    observed_span_percent: 0.0,
                    covers_cycle_start: false,
                    current_capacity_tokens: None,
                    current_capacity_usd: None,
                    average_capacity_tokens: legacy_avg,
                    calibrated_average_usd: cal_avg_usd,
                    median_capacity_tokens: median_tok,
                    median_capacity_usd: median_usd,
                    max_capacity_tokens: self.max_capacity_tokens.filter(|&v| v > 0),
                    completed_cycles: self.completed_cycle_count,
                    calibrated_cycles: cal_cycles,
                    capacity_tokens_min: None,
                    capacity_tokens_max: None,
                    capacity_usd_min: None,
                    capacity_usd_max: None,
                    preliminary: false,
                    multi_device_partial: false,
                    local_coverage_percent: None,
                    model_estimates,
                    plan_baseline: None,
                    source: JSONL_CLOSED_BUCKET_SOURCE_KEY.into(),
                });
            }
            // Empty calibration shell (e.g. only `known_resets` for a remote account with no local logs):
            // fall through to `profile-lifetime` observation below instead of returning `None`.
        }

        // Uncalibrated legacy / remote series: only surface current estimate if span >= 5% and not pinned at 100%;
        // never promote uncalibrated legacy `average_capacity_tokens` into `median_capacity_tokens`.
        let same = match (self.current_resets_at, window_resets_at) {
            (Some(a), Some(b)) => same_cycle(a, b),
            _ => false,
        };
        let safe_legacy_range = self.current_max_used_percent.is_some_and(|m| m < 99.5);
        let (observed_tokens, observed_span_percent, covers_cycle_start, current_capacity_tokens) =
            if same && self.current_min_used_percent.is_some() && safe_legacy_range {
                let span = self.current_span();
                (
                    self.current_observed_tokens,
                    span,
                    self.current_min_used_percent.is_some_and(|m| m <= 0.0),
                    calculate_capacity(
                        self.current_observed_tokens,
                        span,
                        MINIMUM_CURRENT_SPAN_PERCENT,
                    ),
                )
            } else {
                (0, 0.0, false, None)
            };

        if current_capacity_tokens.is_none() && observed_tokens <= 0 {
            return None;
        }
        let source = if self.is_fallback_mode() {
            ROLLOUT_FALLBACK_MODE_KEY
        } else {
            PROFILE_LIFETIME_SOURCE_KEY
        };
        Some(QuotaTokenEstimate {
            observed_tokens,
            observed_span_percent,
            covers_cycle_start,
            current_capacity_tokens,
            current_capacity_usd: None,
            average_capacity_tokens: legacy_avg,
            calibrated_average_usd: None,
            median_capacity_tokens: None,
            median_capacity_usd: None,
            max_capacity_tokens: self.max_capacity_tokens.filter(|&v| v > 0),
            completed_cycles: self.completed_cycle_count,
            calibrated_cycles: 0,
            capacity_tokens_min: None,
            capacity_tokens_max: None,
            capacity_usd_min: None,
            capacity_usd_max: None,
            preliminary: current_capacity_tokens.is_some() && observed_span_percent < MINIMUM_COMPLETED_SPAN_PERCENT,
            multi_device_partial: false,
            local_coverage_percent: None,
            model_estimates: Vec::new(),
            plan_baseline: None,
            source: source.into(),
        })
    }
}

#[derive(Debug, Default)]
pub struct CodexQuotaTokenTracker {
    states: HashMap<SeriesKey, SeriesState>,
    write_protected: bool,
    dirty_on_load: bool,
}

impl CodexQuotaTokenTracker {
    pub fn load(paths: &AppPaths) -> Self {
        let p = paths.codex_quota_token_history_path();
        if !p.exists() {
            return Self::default();
        }
        let Ok(raw) = super::read_file_to_string_bounded(&p, super::MAX_STORE_FILE_BYTES) else {
            return Self {
                states: HashMap::new(),
                write_protected: true,
                dirty_on_load: false,
            };
        };
        let Ok(hist) = serde_json::from_str::<CodexQuotaTokenHistory>(&raw) else {
            return Self {
                states: HashMap::new(),
                write_protected: true,
                dirty_on_load: false,
            };
        };
        if hist.schema_version != CODEX_QUOTA_TOKEN_HISTORY_SCHEMA {
            return Self {
                states: HashMap::new(),
                write_protected: true,
                dirty_on_load: false,
            };
        }
        let has_future_calibration = hist.series.iter().any(|s| {
            s.calibration
                .as_ref()
                .is_some_and(|c| c.version > CALIBRATION_VERSION)
        });
        let mut states = HashMap::new();
        let mut dirty_on_load = false;
        for item in hist.series {
            if let Some(mut st) = SeriesState::from_history(item) {
                let dur_secs = st.key.duration_ticks / 10_000_000;
                if let Some(cal) = st.calibration.as_mut() {
                    if let Some(norm) = normalize_codex_plan(cal.plan.as_deref())
                        && cal.plan.as_deref() != Some(norm.as_str())
                    {
                        cal.plan = Some(norm);
                        dirty_on_load = true;
                    }
                    dirty_on_load |= cal.prune_idle_known_reset_flood(dur_secs);
                    dirty_on_load |= cal.prune_regime_outliers();
                }
                states.entry(st.key.clone()).or_insert(st);
            }
        }
        Self {
            states,
            write_protected: has_future_calibration,
            dirty_on_load: dirty_on_load && !has_future_calibration,
        }
    }

    pub fn save(&self, paths: &AppPaths) {
        if self.write_protected {
            return;
        }
        let mut series: Vec<CodexQuotaTokenSeriesHistory> =
            self.states.values().map(SeriesState::to_history).collect();
        series.sort_by(|a, b| {
            a.card_key
                .cmp(&b.card_key)
                .then_with(|| a.window_label.cmp(&b.window_label))
                .then_with(|| a.duration_ticks.cmp(&b.duration_ticks))
        });
        let doc = CodexQuotaTokenHistory {
            schema_version: CODEX_QUOTA_TOKEN_HISTORY_SCHEMA,
            series,
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&doc) {
            let _ = atomic_write_locked(&paths.codex_quota_token_history_path(), &bytes);
        }
    }

    pub fn known_resets_for(&self, selector: &str, card_key: &str) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        for st in self.states.values() {
            if st.key.card_key != selector && st.key.card_key != card_key {
                continue;
            }
            let secs = st.key.duration_ticks / 10_000_000;
            if secs <= 0 {
                continue;
            }
            if let Some(ra) = st.current_resets_at {
                out.push((secs, ra.timestamp()));
            }
            if let Some(cal) = &st.calibration {
                if let Some(cur) = &cal.current {
                    out.push((secs, cur.resets_at.timestamp()));
                }
                for s in &cal.samples {
                    out.push((secs, s.resets_at.timestamp()));
                }
                for &ra in &cal.known_resets {
                    out.push((secs, ra.timestamp()));
                }
            }
        }
        out
    }

    /// Persist authoritative `(card_key, window) -> resets_at` observations returned directly by
    /// `/wham/usage` so reset-card rollovers and multi-instance account switches never lose daily attribution.
    pub fn record_known_resets_from_cards(&mut self, cards: &[QuotaCard]) -> bool {
        if self.write_protected {
            return false;
        }
        let mut changed = std::mem::take(&mut self.dirty_on_load);
        for card in cards {
            if card.provider != "codex" || card.error.is_some() {
                continue;
            }
            let ck = card.selector.as_deref().unwrap_or(&card.key).trim();
            if ck.is_empty() {
                continue;
            }
            let plan = card.badge.as_deref();
            // Cross-window plan sync: when an account changes tier (e.g. Pro `7d` -> Free `30d`/`1d`),
            // invalidate stale calibration samples/current on ALL of that account's series so orphaned
            // prior-tier windows never leak into `plan_baseline` or survive a later re-subscription.
            if let Some(norm_plan) = normalize_codex_plan(plan) {
                for st in self.states.values_mut() {
                    if st.key.card_key != ck {
                        continue;
                    }
                    if let Some(cal) = st.calibration.as_mut()
                        && cal.plan.is_some()
                        && cal.sync_plan(Some(&norm_plan))
                    {
                        changed = true;
                    }
                }
            }
            for w in &card.windows {
                if w.unlimited {
                    continue;
                }
                let Some(ra) = w.resets_at else {
                    continue;
                };
                let ticks = window_duration_ticks(&w.label, w.duration_seconds);
                if ticks <= 0 {
                    continue;
                }
                let dur_secs = ticks / 10_000_000;
                let key = SeriesKey {
                    card_key: ck.to_string(),
                    window_label: normalize_window_label(&w.label, ticks),
                    duration_ticks: ticks,
                };
                // Idle `0%` windows report a rolling `resets_at = now + duration` on every poll;
                // recording them floods `known_resets` and evicts real historical cycles. Still
                // run `sync_plan` on any existing calibration so plan changes at `0%` clear immediately.
                let active_cycle = w.used_percent.is_some_and(|u| u > 0.0);
                if !active_cycle {
                    if let Some(cal) = self
                        .states
                        .get_mut(&key)
                        .and_then(|s| s.calibration.as_mut())
                    {
                        changed |= cal.sync_plan(plan);
                        changed |= cal.prune_idle_known_reset_flood(dur_secs);
                    }
                    continue;
                }
                let state = self
                    .states
                    .entry(key.clone())
                    .or_insert_with(|| SeriesState::new(key));
                let cal = state
                    .calibration
                    .get_or_insert_with(|| CodexCalibrationHistory::new(plan));
                if cal.sync_plan(plan) {
                    changed = true;
                }
                if cal.record_known_reset(ra, dur_secs) {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Returns official cross-device `tokens_per_1_percent` from `/wham/profiles/me` for the given cycle
    /// ONLY when cleanly observed from `profile-lifetime` (never `rollout-fallback`), without regression,
    /// safely below 100% credits overflow (`< 95%`), anchored at `used >= 2%` (excluding prior-cycle
    /// reset-boundary lag spikes), and spanning at least 15%.
    pub fn profile_rate_for(
        &self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        resets_at: DateTime<Utc>,
    ) -> Option<f64> {
        let key = SeriesKey {
            card_key: card_key.trim().to_string(),
            window_label: normalize_window_label(window_label, duration_ticks),
            duration_ticks,
        };
        let st = self.states.get(&key)?;
        if st.current_profile_regressed
            || st.is_fallback_mode()
            || st.current_active_source.as_deref() != Some(PROFILE_LIFETIME_SOURCE_KEY)
        {
            return None;
        }
        if !st.current_resets_at.is_some_and(|r| same_cycle(r, resets_at)) {
            return None;
        }
        // Prefer paired `<95%` checkpoint so both numerator and denominator come from the same
        // pre-saturation observation (remaining valid even after the cycle crosses 95%..100%).
        if let (Some(anchor_pct), Some(anchor_tok), Some(safe_pct), Some(safe_tok)) = (
            st.current_profile_anchor_used_percent,
            st.current_profile_anchor_tokens,
            st.current_profile_safe_used_percent,
            st.current_profile_safe_tokens,
        ) {
            let span = (safe_pct - anchor_pct).clamp(0.0, 100.0);
            let delta = safe_tok.saturating_sub(anchor_tok);
            if span >= MINIMUM_COMPLETED_SPAN_PERCENT && delta > 0 {
                let rate = delta as f64 / span;
                return (rate.is_finite() && rate > 0.0).then_some(rate);
            }
        }
        let max_pct = st.current_max_used_percent.filter(|&m| m < 95.0)?;
        if let (Some(anchor_pct), Some(anchor_tok), Some(&(_, latest_tok))) = (
            st.current_profile_anchor_used_percent,
            st.current_profile_anchor_tokens,
            st.current_sources.get(PROFILE_LIFETIME_SOURCE_KEY),
        ) {
            let span = (max_pct - anchor_pct).clamp(0.0, 100.0);
            let delta = latest_tok.saturating_sub(anchor_tok);
            if span < MINIMUM_COMPLETED_SPAN_PERCENT || delta <= 0 {
                return None;
            }
            let rate = delta as f64 / span;
            return (rate.is_finite() && rate > 0.0).then_some(rate);
        }
        // Pre-anchor compatibility fallback only if minimum observed percent was already >= 2%
        // (guarantees no 0% -> 1% prior-cycle lag contamination).
        if st
            .current_min_used_percent
            .is_some_and(|m| m >= PROFILE_ANCHOR_MIN_USED_PERCENT)
            && st.current_observed_tokens > 0
        {
            let span = st.current_span();
            if span >= MINIMUM_COMPLETED_SPAN_PERCENT {
                let rate = st.current_observed_tokens as f64 / span;
                return (rate.is_finite() && rate > 0.0).then_some(rate);
            }
        }
        None
    }

    pub fn is_multi_device_cycle(
        &self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        resets_at: DateTime<Utc>,
    ) -> bool {
        let key = SeriesKey {
            card_key: card_key.trim().to_string(),
            window_label: normalize_window_label(window_label, duration_ticks),
            duration_ticks,
        };
        self.states
            .get(&key)
            .and_then(|st| st.calibration.as_ref())
            .is_some_and(|cal| cal.is_rejected_multi_device(resets_at))
    }

    /// Persist a cycle as multi-device partial so it can never be archived after cycle rollover,
    /// and immediately evict any previously archived sample for that same cycle.
    pub fn mark_multi_device_cycle(
        &mut self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        plan: Option<&str>,
        resets_at: DateTime<Utc>,
    ) -> bool {
        if self.write_protected || duration_ticks <= 0 {
            return false;
        }
        let ck = card_key.trim();
        if ck.is_empty() {
            return false;
        }
        let key = SeriesKey {
            card_key: ck.to_string(),
            window_label: normalize_window_label(window_label, duration_ticks),
            duration_ticks,
        };
        let state = self
            .states
            .entry(key.clone())
            .or_insert_with(|| SeriesState::new(key));
        let cal = state
            .calibration
            .get_or_insert_with(|| CodexCalibrationHistory::new(plan));
        let mut changed = cal.sync_plan(plan);
        changed |= cal.record_rejected_multi_device(resets_at);
        changed |= cal.remove_sample(resets_at);
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_calibrated_cycle(
        &mut self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        plan: Option<&str>,
        resets_at: DateTime<Utc>,
        span_percent: i32,
        capacity_tokens: Option<i64>,
        capacity_usd: Option<f64>,
        now: DateTime<Utc>,
    ) -> bool {
        self.record_calibrated_cycle_with_models(
            card_key,
            window_label,
            duration_ticks,
            plan,
            resets_at,
            span_percent,
            capacity_tokens,
            capacity_usd,
            Vec::new(),
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_calibrated_cycle_with_models(
        &mut self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        plan: Option<&str>,
        resets_at: DateTime<Utc>,
        span_percent: i32,
        capacity_tokens: Option<i64>,
        capacity_usd: Option<f64>,
        models: Vec<ModelCapacitySample>,
        now: DateTime<Utc>,
    ) -> bool {
        if self.write_protected || duration_ticks <= 0 || span_percent < 15 {
            return false;
        }
        if capacity_tokens.is_none() && capacity_usd.is_none() && models.is_empty() {
            return false;
        }
        let ck = card_key.trim();
        if ck.is_empty() {
            return false;
        }
        let key = SeriesKey {
            card_key: ck.to_string(),
            window_label: normalize_window_label(window_label, duration_ticks),
            duration_ticks,
        };
        let state = self
            .states
            .entry(key.clone())
            .or_insert_with(|| SeriesState::new(key));
        let cal = state
            .calibration
            .get_or_insert_with(|| CodexCalibrationHistory::new(plan));
        let mut changed = cal.sync_plan(plan);
        if cal.is_rejected_multi_device(resets_at) {
            return changed;
        }

        let candidate = CodexCalibrationSample {
            resets_at,
            span_percent,
            capacity_tokens,
            capacity_usd,
            models: models.clone(),
            updated_at: now,
        };
        if sample_superseded_by_newer(&candidate, &cal.samples) {
            // Never re-insert an obsolete pre-regime historical sample during 21-day rescans.
            changed |= cal.prune_regime_outliers();
            return changed;
        }

        if let Some(existing) = cal
            .samples
            .iter_mut()
            .find(|s| same_cycle(s.resets_at, resets_at))
        {
            if span_percent >= existing.span_percent
                && (existing.span_percent != span_percent
                    || existing.capacity_tokens != capacity_tokens
                    || existing.capacity_usd != capacity_usd
                    || existing.models != models)
            {
                existing.span_percent = span_percent;
                existing.capacity_tokens = capacity_tokens;
                existing.capacity_usd = capacity_usd;
                existing.models = models;
                existing.updated_at = now;
                changed = true;
            }
        } else {
            // Avoid infinite push+drain write storms when re-evaluating older cycles beyond the 3-cycle ring buffer.
            if cal.samples.len() >= MAX_CALIBRATION_SAMPLES
                && cal
                    .samples
                    .first()
                    .is_some_and(|oldest| resets_at <= oldest.resets_at)
            {
                changed |= cal.prune_regime_outliers();
                return changed;
            }
            cal.samples.push(candidate);
            cal.samples.sort_by_key(|s| s.resets_at);
            if cal.samples.len() > MAX_CALIBRATION_SAMPLES {
                let excess = cal.samples.len() - MAX_CALIBRATION_SAMPLES;
                cal.samples.drain(0..excess);
            }
            changed = true;
        }
        changed |= cal.prune_regime_outliers();
        changed
    }

    pub fn current_local_coverage_percent(
        &self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        resets_at: DateTime<Utc>,
    ) -> Option<i32> {
        if duration_ticks <= 0 {
            return None;
        }
        let ck = card_key.trim();
        if ck.is_empty() {
            return None;
        }
        let key = SeriesKey {
            card_key: ck.to_string(),
            window_label: normalize_window_label(window_label, duration_ticks),
            duration_ticks,
        };
        let cal = self.states.get(&key)?.calibration.as_ref()?;
        let cur = cal.current.as_ref()?;
        if same_cycle(cur.resets_at, resets_at) {
            cur.local_coverage_percent
        } else {
            None
        }
    }

    pub fn update_current_closed_snapshot(
        &mut self,
        card_key: &str,
        window_label: &str,
        duration_ticks: i64,
        plan: Option<&str>,
        snapshot: CurrentClosedBucketSnapshot,
    ) -> bool {
        if self.write_protected || duration_ticks <= 0 {
            return false;
        }
        let ck = card_key.trim();
        if ck.is_empty() {
            return false;
        }
        let key = SeriesKey {
            card_key: ck.to_string(),
            window_label: normalize_window_label(window_label, duration_ticks),
            duration_ticks,
        };
        let state = self
            .states
            .entry(key.clone())
            .or_insert_with(|| SeriesState::new(key));
        let cal = state
            .calibration
            .get_or_insert_with(|| CodexCalibrationHistory::new(plan));
        let mut changed = cal.sync_plan(plan);
        if let Some(prev) = cal.current.as_ref() {
            if same_cycle(prev.resets_at, snapshot.resets_at) {
                // Never clear multi-device flagging on the same cycle, and never let an older
                // lock-free scan regress a newer snapshot unless promoting false -> true multi-device.
                if prev.multi_device_partial && !snapshot.multi_device_partial {
                    return changed;
                }
                if snapshot.updated_at < prev.updated_at
                    && !(!prev.multi_device_partial && snapshot.multi_device_partial)
                {
                    return changed;
                }
            }
        }
        if cal
            .current
            .as_ref()
            .is_none_or(|prev| !prev.same_metrics(&snapshot))
        {
            cal.current = Some(snapshot);
            changed = true;
        }
        changed
    }

    pub fn observe_cards(&mut self, cards: &[QuotaCard], now: DateTime<Utc>) -> bool {
        if self.write_protected {
            return false;
        }
        let mut changed = false;
        for card in cards {
            if card.provider != "codex" || card.error.is_some() {
                continue;
            }
            let Some(lifetime_tokens) = card.account_lifetime_tokens.filter(|&v| v >= 0) else {
                continue;
            };
            let Some(captured_at) = card.captured_at else {
                continue;
            };
            if captured_at > now + Duration::minutes(1) || (now - captured_at) > Duration::hours(6)
            {
                continue;
            }
            let card_key = card.selector.as_deref().unwrap_or(&card.key).trim();
            if card_key.is_empty() {
                continue;
            }
            for w in &card.windows {
                if w.unlimited {
                    continue;
                }
                let Some(used) = w
                    .used_percent
                    .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
                else {
                    continue;
                };
                let Some(resets_at) = w.resets_at else {
                    continue;
                };
                let ticks = window_duration_ticks(&w.label, w.duration_seconds);
                if ticks <= 0 {
                    continue;
                }
                let key = SeriesKey {
                    card_key: card_key.to_string(),
                    window_label: normalize_window_label(&w.label, ticks),
                    duration_ticks: ticks,
                };
                let state = self
                    .states
                    .entry(key.clone())
                    .or_insert_with(|| SeriesState::new(key));
                if state.observe_profile(captured_at, used, resets_at, lifetime_tokens) {
                    changed = true;
                }
            }
        }
        changed
    }

    fn plan_baseline_for(
        &self,
        plan: &str,
        norm_label: &str,
        duration_ticks: i64,
    ) -> Option<PlanQuotaBaseline> {
        let Some(plan_norm) = normalize_codex_plan(Some(plan)) else {
            return None;
        };
        if duration_ticks <= 0 {
            return None;
        }
        let mut usd_entries: Vec<(&str, f64)> = Vec::new();
        let mut all_accounts: HashSet<&str> = HashSet::new();
        let mut total_raw_cycles = 0i32;
        struct ModelPool<'a> {
            tok_entries: Vec<(&'a str, i64)>,
            usd_entries: Vec<(&'a str, f64)>,
        }
        let mut by_model: BTreeMap<String, ModelPool<'_>> = BTreeMap::new();

        for st in self.states.values() {
            if st.key.window_label != norm_label || st.key.duration_ticks != duration_ticks {
                continue;
            }
            let Some(cal) = st.calibration.as_ref() else {
                continue;
            };
            if !cal
                .plan
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&plan_norm))
                || cal.samples.is_empty()
            {
                continue;
            }
            let ck = st.key.card_key.as_str();
            all_accounts.insert(ck);
            for s in &cal.samples {
                total_raw_cycles += 1;
                if let Some(u) = s.capacity_usd.filter(|v| v.is_finite() && *v > 0.0) {
                    usd_entries.push((ck, u));
                }
                for ms in &s.models {
                    let m = ms.model.trim();
                    if m.is_empty() {
                        continue;
                    }
                    let tok = ms.capacity_tokens.filter(|&v| v > 0);
                    let usd = ms.capacity_usd.filter(|v| v.is_finite() && *v > 0.0);
                    if tok.is_none() && usd.is_none() {
                        continue;
                    }
                    let entry = by_model.entry(m.to_string()).or_insert_with(|| ModelPool {
                        tok_entries: Vec::new(),
                        usd_entries: Vec::new(),
                    });
                    if let Some(t) = tok {
                        entry.tok_entries.push((ck, t));
                    }
                    if let Some(u) = usd {
                        entry.usd_entries.push((ck, u));
                    }
                }
            }
        }
        if total_raw_cycles == 0 {
            return None;
        }
        // Exclude extreme cross-regime / undetected-partial outliers outside `[0.5 * med, 2.0 * med]`
        // when `>= 3` samples exist so a single stale outlier never skews the plan-wide mean.
        let inlier_usd = filter_inliers_f64(&usd_entries);
        let mut usd_vals: Vec<f64> = inlier_usd.iter().map(|(_, u)| *u).collect();
        let average_capacity_usd = mean_usd(&usd_vals);
        let median_capacity_usd = median_usd(&mut usd_vals);

        let mut models: Vec<PlanModelBaseline> = by_model
            .into_iter()
            .filter_map(|(model, pool)| {
                let tok_in = filter_inliers_i64(&pool.tok_entries);
                let usd_in = filter_inliers_f64(&pool.usd_entries);
                let mut tok_vals: Vec<i64> = tok_in.iter().map(|(_, v)| *v).collect();
                let mut m_usd_vals: Vec<f64> = usd_in.iter().map(|(_, v)| *v).collect();
                let avg_tok = mean_i64(&tok_vals);
                let med_tok = median_i64(&mut tok_vals);
                let avg_usd = mean_usd(&m_usd_vals);
                let med_usd = median_usd(&mut m_usd_vals);
                if avg_tok.is_none() && avg_usd.is_none() {
                    return None;
                }
                let (m_cycles, m_accounts) = if !tok_in.is_empty() {
                    let accts: HashSet<&str> = tok_in.iter().map(|(a, _)| *a).collect();
                    (tok_in.len() as i32, accts.len() as i32)
                } else {
                    let accts: HashSet<&str> = usd_in.iter().map(|(a, _)| *a).collect();
                    (usd_in.len() as i32, accts.len() as i32)
                };
                Some(PlanModelBaseline {
                    model,
                    cycles: m_cycles,
                    accounts: m_accounts,
                    average_capacity_tokens: avg_tok,
                    median_capacity_tokens: med_tok,
                    average_capacity_usd: avg_usd,
                    median_capacity_usd: med_usd,
                })
            })
            .collect();
        models.sort_by(|a, b| {
            b.cycles
                .cmp(&a.cycles)
                .then_with(|| b.accounts.cmp(&a.accounts))
                .then_with(|| a.model.cmp(&b.model))
        });
        if average_capacity_usd.is_none() && models.is_empty() {
            return None;
        }
        let (cycles, accounts) = if !inlier_usd.is_empty() {
            let accts: HashSet<&str> = inlier_usd.iter().map(|(a, _)| *a).collect();
            (inlier_usd.len() as i32, accts.len() as i32)
        } else {
            (total_raw_cycles, all_accounts.len() as i32)
        };
        Some(PlanQuotaBaseline {
            plan: plan_norm,
            cycles,
            accounts,
            average_capacity_usd,
            median_capacity_usd,
            models,
        })
    }

    pub fn estimate_for(
        &self,
        card_key: &str,
        selector: Option<&str>,
        label: &str,
        duration_seconds: i64,
        resets_at: Option<DateTime<Utc>>,
    ) -> Option<QuotaTokenEstimate> {
        let ticks = window_duration_ticks(label, duration_seconds);
        if ticks <= 0 {
            return None;
        }
        let norm_label = normalize_window_label(label, ticks);
        for candidate in selector.into_iter().chain(std::iter::once(card_key)) {
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = SeriesKey {
                card_key: trimmed.to_string(),
                window_label: norm_label.clone(),
                duration_ticks: ticks,
            };
            if let Some(st) = self.states.get(&key) {
                if let Some(mut est) = st.to_estimate(resets_at) {
                    if est.source == JSONL_CLOSED_BUCKET_SOURCE_KEY
                        && let Some(plan) = st.calibration.as_ref().and_then(|c| c.plan.as_deref())
                    {
                        est.plan_baseline = self.plan_baseline_for(plan, &norm_label, ticks);
                    }
                    return Some(est);
                }
            }
        }
        None
    }
}

pub fn normalize_window_label(label: &str, duration_ticks: i64) -> String {
    let lower = label.trim().to_ascii_lowercase();
    if duration_ticks == 5 * 3600 * 10_000_000 && matches!(lower.as_str(), "primary" | "5h") {
        return "5h".into();
    }
    if matches!(lower.as_str(), "1w" | "week" | "7d") {
        return "7d".into();
    }
    lower
}

fn same_cycle(left: DateTime<Utc>, right: DateTime<Utc>) -> bool {
    (left - right).num_seconds().abs() <= RESET_TOLERANCE_SECS
}

fn max_ts(left: Option<DateTime<Utc>>, right: DateTime<Utc>) -> Option<DateTime<Utc>> {
    Some(match left {
        Some(prev) if prev >= right => prev,
        _ => right,
    })
}

pub fn calculate_capacity(
    observed_tokens: i64,
    span_percent: f64,
    minimum_percent: f64,
) -> Option<i64> {
    if observed_tokens <= 0
        || !span_percent.is_finite()
        || span_percent < minimum_percent
        || span_percent > 100.0
    {
        return None;
    }
    let cap = (observed_tokens as f64) * 100.0 / span_percent;
    if !cap.is_finite() || cap <= 0.0 {
        return None;
    }
    if cap >= i64::MAX as f64 {
        return Some(i64::MAX);
    }
    Some(cap.round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use crate::providers::QuotaWindow;

    fn sample_card(
        key: &str,
        used: f64,
        reset: DateTime<Utc>,
        captured: DateTime<Utc>,
        lifetime: i64,
    ) -> QuotaCard {
        QuotaCard {
            key: key.into(),
            provider: "codex".into(),
            label: "Codex".into(),
            badge: Some("pro".into()),
            accent: "#45bfa3".into(),
            active: true,
            account_hint: None,
            selector: Some(key.into()),
            identity_hash: None,
            source: "local".into(),
            windows: vec![QuotaWindow {
                label: "7d".into(),
                used_percent: Some(used),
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
            account_lifetime_tokens: Some(lifetime),
            captured_at: Some(captured),
            attempted_at: Some(captured),
            error: None,
        }
    }

    #[test]
    fn contaminated_legacy_43b_file_loads_safely_without_polluting_calibrated_median() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());

        let legacy_json = r#"{
          "schemaVersion": 1,
          "series": [
            {
              "cardKey": "codex.aaaaaaaaaa",
              "windowLabel": "7d",
              "durationTicks": 6048000000000,
              "currentResetsAt": "2026-12-27T14:00:00+00:00",
              "currentMinUsedPercent": 93,
              "currentMaxUsedPercent": 100,
              "currentObservedTokens": 3042900000,
              "currentLastObservedAt": "2026-12-27T06:00:00+00:00",
              "currentSources": [
                {
                  "sourceKey": "profile-lifetime",
                  "lastCapturedAt": "2026-12-27T06:00:00+00:00",
                  "lastTotalTokens": 200000000000
                }
              ],
              "currentActiveSource": "profile-lifetime",
              "currentActiveObservedTokens": 3042900000,
              "completedCycleCount": 1,
              "capacityTokenSum": 43470000000,
              "maxCapacityTokens": 43470000000
            }
          ]
        }"#;
        fs::write(paths.codex_quota_token_history_path(), legacy_json).unwrap();

        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let old_reset = DateTime::parse_from_rfc3339("2026-12-27T14:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        // Contaminated 93->100 overflow cycle must NOT emit a 43.47B estimate!
        assert!(
            tracker
                .estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(old_reset))
                .is_none()
        );

        // Recording 3 calibrated cycles computes outlier-proof median (ignores 43.47B legacy sum).
        let now = Utc::now();
        let r1 = old_reset - Duration::days(14);
        let r2 = old_reset - Duration::days(7);
        let r3 = old_reset;
        assert!(tracker.record_calibrated_cycle(
            "codex.aaaaaaaaaa",
            "7d",
            604_800 * 10_000_000,
            Some("pro"),
            r1,
            99,
            Some(3_640_000_000),
            Some(6_879.0),
            now,
        ));
        assert!(tracker.record_calibrated_cycle(
            "codex.aaaaaaaaaa",
            "7d",
            604_800 * 10_000_000,
            Some("pro"),
            r2,
            95,
            Some(3_840_000_000),
            Some(7_596.0),
            now,
        ));
        assert!(tracker.record_calibrated_cycle(
            "codex.aaaaaaaaaa",
            "7d",
            604_800 * 10_000_000,
            Some("pro"),
            r3,
            80,
            Some(4_120_000_000),
            Some(8_533.0),
            now,
        ));

        let new_reset = old_reset + Duration::days(7);
        let est = tracker
            .estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(new_reset))
            .expect("calibrated median estimate");
        assert_eq!(est.source, JSONL_CLOSED_BUCKET_SOURCE_KEY);
        assert_eq!(est.current_capacity_tokens, None);
        assert_eq!(est.median_capacity_tokens, Some(3_840_000_000));
        assert_eq!(est.median_capacity_usd, Some(7_596.0));
        assert_eq!(est.calibrated_cycles, 3);
        assert_eq!(est.effective_capacity(), Some((3_840_000_000, false)));
        assert_eq!(est.effective_usd(), Some((7_596.0, false)));

        // Save preserves schemaVersion == 1 AND legacy fields untouched!
        tracker.save(&paths);
        let saved: CodexQuotaTokenHistory = serde_json::from_str(
            &fs::read_to_string(paths.codex_quota_token_history_path()).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.schema_version, 1);
        assert_eq!(saved.series[0].max_capacity_tokens, Some(43_470_000_000));
        assert_eq!(saved.series[0].calibration.as_ref().unwrap().samples.len(), 3);

        // Reload matches identically.
        let reloaded = CodexQuotaTokenTracker::load(&paths);
        assert_eq!(
            reloaded.estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(new_reset)),
            Some(est)
        );

        // Plan change clears old plan's calibration samples cleanly.
        let mut tracker2 = reloaded;
        let r4 = new_reset;
        assert!(tracker2.record_calibrated_cycle(
            "codex.aaaaaaaaaa",
            "7d",
            604_800 * 10_000_000,
            Some("plus"),
            r4,
            20,
            Some(500_000_000),
            Some(900.0),
            now,
        ));
        let est_plus = tracker2
            .estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(r4 + Duration::days(7)))
            .unwrap();
        assert_eq!(est_plus.calibrated_cycles, 1);
        assert_eq!(est_plus.median_capacity_tokens, Some(500_000_000));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn observe_profile_ignores_100_percent_credits_overflow_and_1_percent_spikes() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-ovf-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let now = Utc::now();
        let reset = now + Duration::days(7);

        let c0 = sample_card("codex.ovf", 0.0, reset, now, 100_000_000_000);
        let c1 = sample_card("codex.ovf", 1.0, reset, now + Duration::minutes(5), 100_368_500_000);
        assert!(tracker.observe_cards(&[c0], now));
        assert!(tracker.observe_cards(&[c1], now + Duration::minutes(5)));
        // 1% span must NOT produce a 36.85B current capacity estimate!
        let est1 = tracker
            .estimate_for("codex.ovf", None, "7d", 604_800, Some(reset))
            .unwrap();
        assert_eq!(est1.current_capacity_tokens, None);

        // Pinned at 100% (credits overflow) is ignored completely.
        let c100 = sample_card("codex.ovf", 100.0, reset, now + Duration::minutes(10), 103_400_000_000);
        assert!(!tracker.observe_cards(&[c100], now + Duration::minutes(10)));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_or_future_schema_file_is_write_protected() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-wp-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());
        let future = r#"{"schemaVersion":99,"series":[]}"#;
        fs::write(paths.codex_quota_token_history_path(), future).unwrap();
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let now = Utc::now();
        let card = sample_card("codex.1", 10.0, now + Duration::days(7), now, 1000);
        assert!(!tracker.observe_cards(&[card], now));
        assert!(!tracker.record_calibrated_cycle(
            "codex.1",
            "7d",
            604_800 * 10_000_000,
            Some("pro"),
            now + Duration::days(7),
            20,
            Some(4_000_000_000),
            Some(7_000.0),
            now,
        ));
        tracker.save(&paths);
        assert_eq!(
            fs::read_to_string(paths.codex_quota_token_history_path()).unwrap(),
            future
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recent_three_cycle_ring_buffer_v1_upgrade_and_profile_rate_cross_check() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-v2-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());

        // Legacy calibration v1 with truncated 434M sample upgrades cleanly to v2 (drops v1 samples, keeps current reset in knownResets).
        let v1_json = r#"{
          "schemaVersion": 1,
          "series": [{
            "cardKey": "codex.upgrade",
            "windowLabel": "7d",
            "durationTicks": 6048000000000,
            "calibration": {
              "version": 1,
              "plan": "pro",
              "current": {
                "resetsAt": "2027-01-02T22:34:32Z",
                "closedSpanPercent": 5,
                "closedRuns": 1,
                "observedTokens": 212000000,
                "coversCycleStart": true,
                "preliminary": true,
                "updatedAt": "2026-12-27T03:00:00Z"
              },
              "samples": [
                { "resetsAt": "2026-12-19T12:03:11Z", "spanPercent": 97, "capacityTokens": 434000000, "capacityUsd": 815.0, "updatedAt": "2026-12-27T03:00:00Z" }
              ]
            }
          }]
        }"#;
        fs::write(paths.codex_quota_token_history_path(), v1_json).unwrap();

        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let known = tracker.known_resets_for("codex.upgrade", "codex.upgrade");
        assert_eq!(known.len(), 1);
        // Truncated v1 sample was dropped on upgrade!
        assert!(
            tracker
                .estimate_for("codex.upgrade", None, "7d", 604_800, None)
                .is_none()
        );

        // Ring buffer retains strictly the 3 most recent cycles (4th drops the oldest 1.0B sample).
        let now = Utc::now();
        let ticks = 604_800 * 10_000_000;
        for (i, tok) in [1_000_000_000_i64, 4_200_000_000, 4_600_000_000, 4_800_000_000]
            .into_iter()
            .enumerate()
        {
            assert!(tracker.record_calibrated_cycle(
                "codex.upgrade",
                "7d",
                ticks,
                Some("pro"),
                now - Duration::days((4 - i as i64) * 7),
                50,
                Some(tok),
                Some(tok as f64 * 0.000002),
                now,
            ));
        }
        let est = tracker
            .estimate_for("codex.upgrade", None, "7d", 604_800, Some(now + Duration::days(7)))
            .unwrap();
        assert_eq!(est.calibrated_cycles, 3);
        assert_eq!(est.median_capacity_tokens, Some(4_600_000_000)); // median of [4.2B, 4.6B, 4.8B]

        // profile_rate_for returns rate only when >=15% span and <95% max used.
        let reset = now + Duration::days(6);
        let c0 = sample_card("codex.cov", 10.0, reset, now - Duration::minutes(30), 10_000_000_000);
        let c1 = sample_card("codex.cov", 30.0, reset, now, 11_000_000_000); // +1.0B over 20% = 50M/1%
        assert!(tracker.observe_cards(&[c0], now));
        assert!(tracker.observe_cards(&[c1], now));
        let rate = tracker
            .profile_rate_for("codex.cov", "7d", ticks, reset)
            .expect("valid profile rate");
        assert!((rate - 50_000_000.0).abs() < 1.0);

        // At 96% (>= 95%), credits overflow must NOT corrupt the rate: `profile_rate_for` preserves
        // the clean paired `<95%` checkpoint (50M/1%) rather than mixing in 96% overflow tokens.
        let c96 = sample_card("codex.cov", 96.0, reset, now + Duration::minutes(10), 25_000_000_000);
        assert!(tracker.observe_cards(&[c96], now + Duration::minutes(10)));
        let rate_after_96 = tracker
            .profile_rate_for("codex.cov", "7d", ticks, reset)
            .expect("paired <95% checkpoint stays valid after 96%");
        assert!((rate_after_96 - 50_000_000.0).abs() < 1.0);

        // A series that jumps directly from 10% to 96% (never achieving >=15% span below 95%)
        // MUST refuse to emit a rate.
        let d0 = sample_card("codex.cov96", 10.0, reset, now - Duration::minutes(30), 10_000_000_000);
        let d96 = sample_card("codex.cov96", 96.0, reset, now, 14_300_000_000);
        assert!(tracker.observe_cards(&[d0], now - Duration::minutes(30)));
        assert!(tracker.observe_cards(&[d96], now));
        assert!(tracker.profile_rate_for("codex.cov96", "7d", ticks, reset).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remote_fallback_plan_sync_idempotent_ring_buffer_lag_guard_and_future_cal_protection() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-hard-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());
        let now = Utc::now();
        let ticks = 604_800 * 10_000_000;
        let reset = now + Duration::days(6);

        // 1) Remote account with `observe_cards` + `record_known_resets_from_cards` (no local JSONL!)
        // MUST still fall through to `profile-lifetime` estimate (I2).
        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let r0 = sample_card("codex.remote", 10.0, reset, now - Duration::minutes(30), 50_000_000_000);
        let r1 = sample_card("codex.remote", 25.0, reset, now, 50_750_000_000); // +750M / 15% = 5.0B
        assert!(tracker.observe_cards(&[r0], now));
        assert!(tracker.observe_cards(&[r1.clone()], now));
        assert!(tracker.record_known_resets_from_cards(&[r1]));
        let remote_est = tracker
            .estimate_for("codex.remote", Some("codex.remote"), "7d", 604_800, Some(reset))
            .expect("remote profile-lifetime fallback");
        assert_eq!(remote_est.source, PROFILE_LIFETIME_SOURCE_KEY);
        assert_eq!(remote_est.current_capacity_tokens, Some(5_000_000_000));
        // Passing `None` resets_at must NOT return a stale current snapshot (M3).
        assert!(
            tracker
                .estimate_for("codex.remote", Some("codex.remote"), "7d", 604_800, None)
                .is_none()
        );

        // 2) Plan change via `record_known_resets_from_cards` clears old-plan samples immediately (I2).
        assert!(tracker.record_calibrated_cycle(
            "codex.switch",
            "7d",
            ticks,
            Some("pro"),
            reset - Duration::days(7),
            50,
            Some(5_000_000_000),
            Some(9_500.0),
            now,
        ));
        let mut downgraded = sample_card("codex.switch", 2.0, reset, now, 1_000_000);
        downgraded.badge = Some("free".into());
        assert!(tracker.record_known_resets_from_cards(&[downgraded]));
        assert!(
            tracker
                .estimate_for("codex.switch", None, "7d", 604_800, Some(reset))
                .is_none()
        );

        // 3) Re-inserting an older cycle beyond the 3-cycle ring buffer returns `false` (no 30s write storm, I4).
        for i in 1..=3 {
            assert!(tracker.record_calibrated_cycle(
                "codex.ring",
                "5h",
                18_000 * 10_000_000,
                Some("pro"),
                now - Duration::hours((4 - i) * 5),
                30,
                Some(400_000_000),
                Some(800.0),
                now,
            ));
        }
        assert!(!tracker.record_calibrated_cycle(
            "codex.ring",
            "5h",
            18_000 * 10_000_000,
            Some("pro"),
            now - Duration::hours(25),
            40,
            Some(410_000_000),
            Some(820.0),
            now,
        ));

        // 4) Reset-boundary 0% -> 1% prior-cycle lag spike (+368.5M) must NOT inflate `profile_rate_for` (I9).
        let lag0 = sample_card("codex.lag", 0.0, reset, now - Duration::minutes(40), 100_000_000_000);
        let lag1 = sample_card("codex.lag", 1.0, reset, now - Duration::minutes(35), 100_368_500_000);
        let lag3 = sample_card("codex.lag", 3.0, reset, now - Duration::minutes(30), 100_458_500_000); // anchor set here!
        let lag18 = sample_card("codex.lag", 18.0, reset, now, 101_133_500_000); // +675M over 15% = 45M/1%
        assert!(tracker.observe_cards(&[lag0], now));
        assert!(tracker.observe_cards(&[lag1], now));
        assert!(tracker.observe_cards(&[lag3], now));
        assert!(tracker.observe_cards(&[lag18], now));
        let clean_rate = tracker
            .profile_rate_for("codex.lag", "7d", ticks, reset)
            .expect("post-2% anchored rate");
        assert!((clean_rate - 45_000_000.0).abs() < 1.0);

        // 5) Rollover directly onto 100% used must return `true` so rollover persists (M2).
        let roll_full = sample_card(
            "codex.lag",
            100.0,
            reset + Duration::days(7),
            now + Duration::minutes(1),
            105_000_000_000,
        );
        assert!(tracker.observe_cards(&[roll_full], now + Duration::minutes(1)));

        // 6) `effective_capacity` / `effective_usd` must NOT promote `multi_device_partial` over clean median (I1).
        let multi_est = QuotaTokenEstimate {
            observed_tokens: 300_000_000,
            observed_span_percent: 15.0,
            covers_cycle_start: true,
            current_capacity_tokens: Some(2_000_000_000),
            current_capacity_usd: Some(3_800.0),
            average_capacity_tokens: None,
            calibrated_average_usd: None,
            median_capacity_tokens: Some(4_800_000_000),
            median_capacity_usd: Some(9_100.0),
            max_capacity_tokens: None,
            completed_cycles: 1,
            calibrated_cycles: 1,
            capacity_tokens_min: None,
            capacity_tokens_max: None,
            capacity_usd_min: None,
            capacity_usd_max: None,
            preliminary: false,
            multi_device_partial: true,
            local_coverage_percent: Some(40),
            model_estimates: Vec::new(),
            plan_baseline: None,
            source: JSONL_CLOSED_BUCKET_SOURCE_KEY.into(),
        };
        assert_eq!(multi_est.effective_capacity(), Some((4_800_000_000, false)));
        assert_eq!(multi_est.effective_usd(), Some((9_100.0, false)));

        // 7) Future `calibration.version = 3` inside `schemaVersion = 1` triggers write-protection (M4).
        let future_cal = r#"{"schemaVersion":1,"series":[{"cardKey":"codex.v3","windowLabel":"7d","durationTicks":6048000000000,"calibration":{"version":3,"plan":"pro","samples":[]}}]}"#;
        fs::write(paths.codex_quota_token_history_path(), future_cal).unwrap();
        let mut wp = CodexQuotaTokenTracker::load(&paths);
        assert!(!wp.record_known_resets_from_cards(&[sample_card("codex.v3", 10.0, reset, now, 1000)]));
        wp.save(&paths);
        assert_eq!(
            fs::read_to_string(paths.codex_quota_token_history_path()).unwrap(),
            future_cal
        );

        // 8) Same-cycle `update_current_closed_snapshot` rejects older-timestamp regression &
        //    multi-device clearing, while `sync_plan` clears old `known_resets` on plan change.
        let mut mono = CodexQuotaTokenTracker::default();
        let snap_new = CurrentClosedBucketSnapshot {
            resets_at: reset,
            closed_span_percent: 18,
            closed_runs: 1,
            observed_tokens: 900_000_000,
            covers_cycle_start: true,
            current_capacity_tokens: Some(2_000_000_000),
            current_capacity_usd: Some(3_800.0),
            capacity_tokens_min: None,
            capacity_tokens_max: None,
            capacity_usd_min: None,
            capacity_usd_max: None,
            preliminary: false,
            multi_device_partial: true,
            local_coverage_percent: Some(40),
            models: Vec::new(),
            updated_at: now,
        };
        assert!(mono.update_current_closed_snapshot("codex.m", "7d", ticks, Some("pro"), snap_new.clone()));
        assert_eq!(mono.current_local_coverage_percent("codex.m", "7d", ticks, reset), Some(40));
        let mut snap_older = snap_new.clone();
        snap_older.closed_span_percent = 12;
        snap_older.updated_at = now - Duration::seconds(30);
        assert!(!mono.update_current_closed_snapshot("codex.m", "7d", ticks, Some("pro"), snap_older));
        let mut snap_clear_md = snap_new.clone();
        snap_clear_md.multi_device_partial = false;
        snap_clear_md.updated_at = now + Duration::seconds(30);
        assert!(!mono.update_current_closed_snapshot("codex.m", "7d", ticks, Some("pro"), snap_clear_md));
        let est_mono = mono.estimate_for("codex.m", None, "7d", 604_800, Some(reset)).unwrap();
        assert!(est_mono.multi_device_partial);
        assert_eq!(est_mono.observed_span_percent, 18.0);

        let mut plus_old = sample_card("codex.plan_kr", 15.0, reset, now, 100_000);
        plus_old.badge = Some("plus".into());
        assert!(mono.record_known_resets_from_cards(&[plus_old]));
        assert_eq!(mono.known_resets_for("codex.plan_kr", "codex.plan_kr").len(), 1);
        let mut pro_new = sample_card("codex.plan_kr", 15.0, reset + Duration::days(7), now, 100_000);
        pro_new.badge = Some("pro".into());
        assert!(mono.record_known_resets_from_cards(&[pro_new]));
        let kr_after = mono.known_resets_for("codex.plan_kr", "codex.plan_kr");
        assert_eq!(kr_after.len(), 1);
        assert_eq!(kr_after[0].1, (reset + Duration::days(7)).timestamp());

        // 9) Paired `<95%` profile checkpoint keeps `profile_rate_for` valid after crossing 95%..99%.
        let mut safe_tr = CodexQuotaTokenTracker::default();
        assert!(safe_tr.observe_cards(&[sample_card("codex.s95", 10.0, reset, now, 1_000_000)], now));
        assert!(safe_tr.observe_cards(
            &[sample_card("codex.s95", 40.0, reset, now + Duration::minutes(10), 4_000_000)],
            now + Duration::minutes(10),
        ));
        assert!(safe_tr.observe_cards(
            &[sample_card("codex.s95", 97.0, reset, now + Duration::minutes(20), 9_700_000)],
            now + Duration::minutes(20),
        ));
        let rate = safe_tr
            .profile_rate_for("codex.s95", "7d", ticks, reset)
            .expect("profile_rate_for must stay available via paired <95% checkpoint");
        assert!((rate - 100_000.0).abs() < 1.0, "got {rate}");

        // 10) Idle `0%` rolling `resets_at = now + 7d` polls must NOT flood `known_resets` or evict
        //     real historical cycles, while a plan change at `0%` still clears stale samples immediately,
        //     and an active `>0%` poll repairs pre-lock idle drift (`-110s`) in place without ±3s churn.
        let mut kr_tr = CodexQuotaTokenTracker::default();
        let hist_reset = now - Duration::days(1);
        assert!(kr_tr.record_calibrated_cycle(
            "codex.idle_kr",
            "7d",
            ticks,
            Some("pro"),
            hist_reset,
            50,
            Some(4_800_000_000),
            Some(9_500.0),
            now,
        ));
        assert!(kr_tr.record_known_resets_from_cards(&[sample_card(
            "codex.idle_kr",
            10.0,
            hist_reset,
            now,
            1_000_000,
        )]));
        for step in 1..=20 {
            let rolling = now + Duration::days(7) + Duration::minutes(step * 5);
            assert!(!kr_tr.record_known_resets_from_cards(&[sample_card(
                "codex.idle_kr",
                0.0,
                rolling,
                now + Duration::minutes(step * 5),
                1_000_000,
            )]));
        }
        let kept = kr_tr.known_resets_for("codex.idle_kr", "codex.idle_kr");
        assert!(kept.iter().any(|&(_, ts)| ts == hist_reset.timestamp()));
        assert!(kept.iter().all(|&(_, ts)| ts == hist_reset.timestamp()));

        // Plan downgrade at `0%` still clears old-plan samples immediately.
        let mut zero_free = sample_card("codex.idle_kr", 0.0, now + Duration::days(1), now, 1_000_000);
        zero_free.badge = Some("free".into());
        assert!(kr_tr.record_known_resets_from_cards(&[zero_free]));
        assert!(
            kr_tr
                .estimate_for("codex.idle_kr", None, "7d", 604_800, Some(now + Duration::days(1)))
                .is_none()
        );

        // Pre-lock idle drift (`-110s`) repaired in place once active `>0%` locks; `+1s` jitter is a no-op.
        let locked_reset = now + Duration::days(6);
        let prelock_reset = locked_reset - Duration::seconds(110);
        assert!(kr_tr.observe_cards(
            &[sample_card("codex.repair", 0.0, prelock_reset, now - Duration::seconds(110), 1_000_000)],
            now,
        ));
        assert!(kr_tr.record_known_resets_from_cards(&[sample_card(
            "codex.repair",
            1.0,
            prelock_reset,
            now - Duration::seconds(110),
            1_000_000,
        )]));
        assert!(kr_tr.observe_cards(
            &[sample_card("codex.repair", 5.0, locked_reset, now, 1_200_000)],
            now,
        ));
        assert!(kr_tr.record_known_resets_from_cards(&[sample_card(
            "codex.repair",
            5.0,
            locked_reset,
            now,
            1_200_000,
        )]));
        assert!(!kr_tr.record_known_resets_from_cards(&[sample_card(
            "codex.repair",
            6.0,
            locked_reset + Duration::seconds(1),
            now + Duration::seconds(10),
            1_300_000,
        )]));
        let repaired = kr_tr.known_resets_for("codex.repair", "codex.repair");
        assert!(repaired.iter().all(|&(_, ts)| ts == locked_reset.timestamp()));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prunes_idle_known_reset_flood_cross_window_plan_changes_and_regime_outliers() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-prune-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());
        let now = Utc::now();
        let ticks_7d = 604_800 * 10_000_000_i64;
        let locked = now + Duration::days(6);

        // 1) Legacy 5-minute idle-0% `knownResets` flood + 3.6x stale pre-regime sample on disk
        //    are pruned in-memory on `load()` and mark `dirty_on_load` so the next cycle persists them.
        let mut flood_known = Vec::new();
        for step in (1..=15).rev() {
            flood_known.push((locked - Duration::minutes(step * 5)).to_rfc3339());
        }
        flood_known.push(locked.to_rfc3339());
        let old_regime_reset = now - Duration::days(9);
        let raw_json = serde_json::json!({
            "schemaVersion": 1,
            "series": [
                {
                    "cardKey": "codex.q",
                    "windowLabel": "7d",
                    "durationTicks": ticks_7d,
                    "calibration": {
                        "version": 2,
                        "plan": "pro",
                        "samples": [
                            {
                                "resetsAt": old_regime_reset.to_rfc3339(),
                                "spanPercent": 80,
                                "capacityTokens": 1_362_700_000_i64,
                                "capacityUsd": 2_728.6,
                                "models": [{
                                    "model": "gpt-6.3-astra",
                                    "spanPercent": 80,
                                    "capacityTokens": 1_362_700_000_i64,
                                    "capacityUsd": 2_728.6
                                }],
                                "updatedAt": old_regime_reset.to_rfc3339()
                            },
                            {
                                "resetsAt": locked.to_rfc3339(),
                                "spanPercent": 50,
                                "capacityTokens": 4_891_900_000_i64,
                                "capacityUsd": 9_720.5,
                                "models": [{
                                    "model": "gpt-6.3-astra",
                                    "spanPercent": 50,
                                    "capacityTokens": 4_891_900_000_i64,
                                    "capacityUsd": 9_720.5
                                }],
                                "updatedAt": now.to_rfc3339()
                            }
                        ],
                        "knownResets": flood_known
                    }
                }
            ]
        });
        fs::write(
            paths.codex_quota_token_history_path(),
            serde_json::to_string_pretty(&raw_json).unwrap(),
        )
        .unwrap();

        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        // Idle flood collapsed to just the final locked timestamp (16 -> 1).
        let kr = tracker.known_resets_for("codex.q", "codex.q");
        assert!(!kr.is_empty());
        assert!(kr.iter().all(|&(_, ts)| ts == locked.timestamp()));
        let cal_kr_len = tracker
            .states
            .values()
            .next()
            .and_then(|s| s.calibration.as_ref())
            .map(|c| c.known_resets.len());
        assert_eq!(cal_kr_len, Some(1));

        // Stale 1.36B / $2728.6 pre-regime sample was evicted on load, leaving only 4.89B / $9720.5.
        let est = tracker
            .estimate_for("codex.q", None, "7d", 604_800, Some(locked))
            .expect("clean pro estimate");
        assert_eq!(est.calibrated_cycles, 1);
        assert_eq!(est.median_capacity_tokens, Some(4_891_900_000));
        assert!((est.calibrated_average_usd.unwrap() - 9_720.5).abs() < 0.1);

        // Re-inserting the superseded older pre-regime sample during a 21d rescan is rejected (no write storm).
        assert!(!tracker.record_calibrated_cycle_with_models(
            "codex.q",
            "7d",
            ticks_7d,
            Some("pro"),
            old_regime_reset,
            80,
            Some(1_362_700_000),
            Some(2_728.6),
            vec![ModelCapacitySample {
                model: "gpt-6.3-astra".into(),
                span_percent: 80,
                capacity_tokens: Some(1_362_700_000),
                capacity_usd: Some(2_728.6),
            }],
            now,
        ));

        // `dirty_on_load` propagates through `record_known_resets_from_cards` even for an unchanged card.
        let same_card = sample_card("codex.q", 50.0, locked, now, 1_000_000);
        assert!(tracker.record_known_resets_from_cards(&[same_card.clone()]));
        // Subsequent identical call is clean (no write storm).
        assert!(!tracker.record_known_resets_from_cards(&[same_card.clone()]));
        // JWT/Cockpit `"chatgptpro"` alias MUST normalize to `"pro"` and NEVER wipe calibrated samples.
        let mut jwt_pro = same_card;
        jwt_pro.badge = Some("chatgptpro".into());
        assert!(!tracker.record_known_resets_from_cards(&[jwt_pro]));
        assert_eq!(
            tracker
                .estimate_for("codex.q", None, "7d", 604_800, Some(locked))
                .expect("chatgptpro alias preserves pro estimate")
                .calibrated_cycles,
            1
        );

        // 2) Cross-window plan sync: account switches from `pro` (with `7d` sample) to `free`
        //    (which only reports `1d` / `30d`, never `7d`) -> MUST wipe the stale `7d` pro calibration!
        let mut free_card = sample_card("codex.q", 0.0, now + Duration::days(1), now, 1_000_000);
        free_card.badge = Some("free".into());
        free_card.windows[0].label = "1d".into();
        free_card.windows[0].duration_seconds = 86_400;
        assert!(tracker.record_known_resets_from_cards(&[free_card]));
        assert!(
            tracker
                .estimate_for("codex.q", None, "7d", 604_800, Some(locked))
                .is_none(),
            "cross-window plan switch must clear stale 7d pro samples"
        );
        assert!(tracker.known_resets_for("codex.q", "codex.q").is_empty());

        // 3) `plan_baseline_for` filters out `[<0.5*median, >2.0*median]` cross-account outliers.
        let mut pb_tr = CodexQuotaTokenTracker::default();
        for (i, (acct, tok, usd)) in [
            ("codex.p1", 4_820_000_000_i64, 9_680.0_f64),
            ("codex.p2", 4_860_000_000, 9_720.0),
            ("codex.p3", 4_900_000_000, 9_750.0),
            ("codex.p_old", 1_360_000_000, 2_720.0), // lone stale account that never got a newer cycle
        ]
        .into_iter()
        .enumerate()
        {
            assert!(pb_tr.record_calibrated_cycle_with_models(
                acct,
                "7d",
                ticks_7d,
                Some("pro"),
                now - Duration::days(i as i64 + 1),
                50,
                Some(tok),
                Some(usd),
                vec![ModelCapacitySample {
                    model: "gpt-6.3-astra".into(),
                    span_percent: 50,
                    capacity_tokens: Some(tok),
                    capacity_usd: Some(usd),
                }],
                now,
            ));
        }
        let pb = pb_tr
            .plan_baseline_for("pro", "7d", ticks_7d)
            .expect("pro plan baseline");
        assert!(
            pb.average_capacity_usd.unwrap() > 9_650.0,
            "outlier $2720 must be excluded from plan average: {:?}",
            pb.average_capacity_usd
        );
        assert!(
            pb.models[0].average_capacity_tokens.unwrap() > 4_800_000_000,
            "outlier 1.36B must be excluded from plan model average: {:?}",
            pb.models[0].average_capacity_tokens
        );

        // 4) Downward regime cut (<= 0.5x): a single low cycle is NOT enough to evict older history,
        //    but 2 consecutive confirmed low cycles DO supersede the obsolete higher regime.
        let mut cut_tr = CodexQuotaTokenTracker::default();
        assert!(cut_tr.record_calibrated_cycle(
            "codex.cut",
            "7d",
            ticks_7d,
            Some("pro"),
            now - Duration::days(21),
            60,
            Some(5_000_000_000),
            Some(10_000.0),
            now,
        ));
        assert!(cut_tr.record_calibrated_cycle(
            "codex.cut",
            "7d",
            ticks_7d,
            Some("pro"),
            now - Duration::days(14),
            60,
            Some(2_000_000_000),
            Some(4_000.0),
            now,
        ));
        assert_eq!(
            cut_tr
                .estimate_for("codex.cut", None, "7d", 604_800, Some(now + Duration::days(6)))
                .unwrap()
                .calibrated_cycles,
            2,
            "single low cycle should not prematurely drop prior cycle"
        );
        assert!(cut_tr.record_calibrated_cycle(
            "codex.cut",
            "7d",
            ticks_7d,
            Some("pro"),
            now - Duration::days(7),
            60,
            Some(2_100_000_000),
            Some(4_200.0),
            now,
        ));
        let est_cut = cut_tr
            .estimate_for("codex.cut", None, "7d", 604_800, Some(now + Duration::days(6)))
            .unwrap();
        assert_eq!(est_cut.calibrated_cycles, 2, "two low cycles supersede obsolete 10k sample");
        assert!(est_cut.calibrated_average_usd.unwrap() < 4_200.0);

        let _ = fs::remove_dir_all(&root);
    }
}
