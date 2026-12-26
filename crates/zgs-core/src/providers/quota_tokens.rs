use std::collections::{BTreeMap, HashMap};
use std::fs;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::paths::{AppPaths, atomic_write_locked};
use crate::providers::QuotaCard;
use crate::providers::strategy::window_duration_ticks;

pub const CODEX_QUOTA_TOKEN_HISTORY_SCHEMA: i32 = 1;
pub const PROFILE_LIFETIME_SOURCE_KEY: &str = "profile-lifetime";
pub const ROLLOUT_FALLBACK_MODE_KEY: &str = "rollout-fallback";
pub const ROLLOUT_FALLBACK_PREFIX: &str = "rollout-fallback:";
pub const MINIMUM_CURRENT_SPAN_PERCENT: f64 = 1.0;
pub const MINIMUM_COMPLETED_SPAN_PERCENT: f64 = 5.0;
const RESET_TOLERANCE_SECS: i64 = 120;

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
    pub average_capacity_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_capacity_tokens: Option<i64>,
    pub completed_cycles: i32,
    pub source: String,
}

impl QuotaTokenEstimate {
    /// Returns `(capacity_tokens, is_current_cycle)` preferring current-cycle observation over history.
    pub fn effective_capacity(&self) -> Option<(i64, bool)> {
        if let Some(cur) = self.current_capacity_tokens.filter(|&v| v > 0) {
            return Some((cur, true));
        }
        self.average_capacity_tokens
            .filter(|&v| v > 0)
            .map(|avg| (avg, false))
    }

    pub fn estimated_usd(&self, usd_per_token: Option<f64>) -> Option<f64> {
        let rate = usd_per_token.filter(|v| v.is_finite() && *v > 0.0)?;
        let (cap, _) = self.effective_capacity()?;
        let usd = cap as f64 * rate;
        (usd.is_finite() && usd > 0.0).then_some(usd)
    }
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
    #[serde(default)]
    pub completed_cycle_count: i32,
    #[serde(default)]
    pub capacity_token_sum: i64,
    #[serde(default)]
    pub max_capacity_tokens: Option<i64>,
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
    completed_cycle_count: i32,
    capacity_token_sum: i64,
    max_capacity_tokens: Option<i64>,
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
            completed_cycle_count: 0,
            capacity_token_sum: 0,
            max_capacity_tokens: None,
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
        let min_pct = src.current_min_used_percent.filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let max_pct = src.current_max_used_percent.filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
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
            completed_cycle_count: src.completed_cycle_count,
            capacity_token_sum: src.capacity_token_sum,
            max_capacity_tokens: src.max_capacity_tokens,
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
            completed_cycle_count: self.completed_cycle_count,
            capacity_token_sum: self.capacity_token_sum,
            max_capacity_tokens: self.max_capacity_tokens,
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

    fn observe_profile(&mut self, captured_at: DateTime<Utc>, used_percent: f64, resets_at: DateTime<Utc>, lifetime_tokens: i64) -> bool {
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
            }
        } else {
            self.current_resets_at = Some(resets_at);
            self.current_cycle_started_at = Some(captured_at);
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
                self.update_current_range(used_percent);
                self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
                return true;
            };
            if captured_at < prev_at || (captured_at == prev_at && lifetime_tokens <= prev_tok) {
                return false;
            }
            if lifetime_tokens <= prev_tok {
                self.current_sources
                    .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, prev_tok));
                if lifetime_tokens < prev_tok {
                    self.current_profile_regressed = true;
                }
                return true;
            }
            if self.current_profile_regressed {
                return false;
            }
            let official_delta = lifetime_tokens - prev_tok;
            let completed_segments = (self.current_observed_tokens - self.current_active_observed_tokens).max(0);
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
            self.update_current_range(used_percent);
            self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
            return true;
        };

        if captured_at < prev_at || (captured_at == prev_at && lifetime_tokens <= prev_tok) {
            return false;
        }

        if lifetime_tokens < prev_tok {
            self.current_sources
                .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, prev_tok));
            self.current_profile_regressed = true;
            self.update_source_range(used_percent);
            self.update_current_range(used_percent);
            self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
            return true;
        }

        let delta = lifetime_tokens - prev_tok;
        self.current_observed_tokens = self.current_observed_tokens.saturating_add(delta);
        self.current_active_observed_tokens = self.current_active_observed_tokens.saturating_add(delta);
        self.current_sources
            .insert(PROFILE_LIFETIME_SOURCE_KEY.into(), (captured_at, lifetime_tokens));
        if delta > 0 {
            self.current_source_started_at = Some(captured_at);
            self.current_source_min_used_percent = Some(used_percent);
            self.current_source_max_used_percent = Some(used_percent);
            self.current_profile_regressed = false;
        } else {
            self.update_source_range(used_percent);
        }
        self.update_current_range(used_percent);
        self.current_last_observed_at = max_ts(self.current_last_observed_at, captured_at);
        true
    }

    fn to_estimate(&self, window_resets_at: Option<DateTime<Utc>>) -> Option<QuotaTokenEstimate> {
        let same = match (self.current_resets_at, window_resets_at) {
            (Some(a), Some(b)) => same_cycle(a, b),
            (Some(_), None) => true,
            _ => false,
        };
        let (observed_tokens, observed_span_percent, covers_cycle_start, current_capacity_tokens) =
            if same && self.current_min_used_percent.is_some() {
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

        let avg = if self.completed_cycle_count > 0 && self.capacity_token_sum > 0 {
            Some((self.capacity_token_sum as f64 / self.completed_cycle_count as f64).round() as i64)
        } else {
            None
        };
        let has_current = same && self.current_min_used_percent.is_some();
        if !has_current && avg.is_none() {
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
            average_capacity_tokens: avg,
            max_capacity_tokens: self.max_capacity_tokens.filter(|&v| v > 0),
            completed_cycles: self.completed_cycle_count,
            source: source.into(),
        })
    }
}

#[derive(Debug, Default)]
pub struct CodexQuotaTokenTracker {
    states: HashMap<SeriesKey, SeriesState>,
    write_protected: bool,
}

impl CodexQuotaTokenTracker {
    pub fn load(paths: &AppPaths) -> Self {
        let p = paths.codex_quota_token_history_path();
        if !p.exists() {
            return Self::default();
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            return Self {
                states: HashMap::new(),
                write_protected: true,
            };
        };
        let Ok(hist) = serde_json::from_str::<CodexQuotaTokenHistory>(&raw) else {
            return Self {
                states: HashMap::new(),
                write_protected: true,
            };
        };
        if hist.schema_version != CODEX_QUOTA_TOKEN_HISTORY_SCHEMA {
            return Self {
                states: HashMap::new(),
                write_protected: true,
            };
        }
        let mut states = HashMap::new();
        for item in hist.series {
            if let Some(st) = SeriesState::from_history(item) {
                states.entry(st.key.clone()).or_insert(st);
            }
        }
        Self {
            states,
            write_protected: false,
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
            if captured_at > now + Duration::minutes(1) || (now - captured_at) > Duration::hours(6) {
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
                let Some(used) = w.used_percent.filter(|v| v.is_finite() && (0.0..=100.0).contains(v)) else {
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
                if let Some(est) = st.to_estimate(resets_at) {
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

pub fn calculate_capacity(observed_tokens: i64, span_percent: f64, minimum_percent: f64) -> Option<i64> {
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
    use crate::providers::QuotaWindow;

    fn sample_card(key: &str, used: f64, reset: DateTime<Utc>, captured: DateTime<Utc>, lifetime: i64) -> QuotaCard {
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
            account_lifetime_tokens: Some(lifetime),
            captured_at: Some(captured),
            attempted_at: Some(captured),
            error: None,
        }
    }

    #[test]
    fn loads_v2_schema_and_computes_current_and_completed_cycle_estimates() {
        let root = std::env::temp_dir().join(format!("zgs-qtok-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let paths = AppPaths::for_data_dir(root.clone());

        let v2_json = r#"{
          "schemaVersion": 1,
          "series": [
            {
              "cardKey": "codex.aaaaaaaaaa",
              "windowLabel": "7d",
              "durationTicks": 6048000000000,
              "currentResetsAt": "2026-12-27T14:00:00+00:00",
              "currentMinUsedPercent": 1,
              "currentMaxUsedPercent": 100,
              "currentObservedTokens": 14850000000,
              "currentLastObservedAt": "2026-12-25T06:00:00+00:00",
              "currentSources": [
                {
                  "sourceKey": "profile-lifetime",
                  "lastCapturedAt": "2026-12-25T06:00:00+00:00",
                  "lastTotalTokens": 200000000000
                }
              ],
              "currentActiveSource": "profile-lifetime",
              "currentActiveObservedTokens": 14850000000,
              "currentSourceStartedAt": "2026-12-22T02:00:00+00:00",
              "currentSourceMinUsedPercent": 100,
              "currentSourceMaxUsedPercent": 100,
              "currentProfileRegressed": false,
              "completedCycleCount": 2,
              "capacityTokenSum": 20000000000,
              "maxCapacityTokens": 12000000000
            }
          ]
        }"#;
        fs::write(paths.codex_quota_token_history_path(), v2_json).unwrap();

        let mut tracker = CodexQuotaTokenTracker::load(&paths);
        let old_reset = DateTime::parse_from_rfc3339("2026-12-27T14:00:00Z").unwrap().with_timezone(&Utc);
        let est_old = tracker
            .estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(old_reset))
            .expect("estimate on same cycle");
        assert_eq!(est_old.observed_tokens, 14_850_000_000);
        assert_eq!(est_old.observed_span_percent, 99.0);
        assert_eq!(est_old.current_capacity_tokens, Some(15_000_000_000));
        assert_eq!(est_old.average_capacity_tokens, Some(10_000_000_000));
        assert_eq!(est_old.completed_cycles, 2);

        // Moving to a new reset rolls the completed 99% cycle (15B) into history (3 cycles, sum 35B).
        let new_reset = DateTime::parse_from_rfc3339("2027-01-03T14:00:00Z").unwrap().with_timezone(&Utc);
        let t1 = DateTime::parse_from_rfc3339("2026-12-28T01:00:00Z").unwrap().with_timezone(&Utc);
        let c1 = sample_card("codex.aaaaaaaaaa", 10.0, new_reset, t1, 205_000_000_000);
        assert!(tracker.observe_cards(&[c1], t1));

        // Before >= 1% span in the new cycle, current_capacity_tokens is None, while historical avg is available.
        let est_new_0 = tracker
            .estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(new_reset))
            .unwrap();
        assert_eq!(est_new_0.current_capacity_tokens, None);
        assert_eq!(est_new_0.completed_cycles, 3);
        assert_eq!(est_new_0.average_capacity_tokens, Some(11_666_666_667));
        assert_eq!(est_new_0.max_capacity_tokens, Some(15_000_000_000));
        assert_eq!(est_new_0.effective_capacity(), Some((11_666_666_667, false)));

        // After 5% more used and +600M tokens -> current 100% capacity = 12B.
        let t2 = t1 + Duration::minutes(10);
        let c2 = sample_card("codex.aaaaaaaaaa", 15.0, new_reset, t2, 205_600_000_000);
        assert!(tracker.observe_cards(&[c2], t2));
        let est_new_1 = tracker
            .estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(new_reset))
            .unwrap();
        assert_eq!(est_new_1.observed_tokens, 600_000_000);
        assert_eq!(est_new_1.observed_span_percent, 5.0);
        assert_eq!(est_new_1.current_capacity_tokens, Some(12_000_000_000));
        assert_eq!(est_new_1.effective_capacity(), Some((12_000_000_000, true)));
        assert!((est_new_1.estimated_usd(Some(0.000001)).unwrap() - 12_000.0).abs() < 0.01);

        // Save and reload cleanly preserving all fields.
        tracker.save(&paths);
        let reloaded = CodexQuotaTokenTracker::load(&paths);
        assert_eq!(
            reloaded.estimate_for("codex.aaaaaaaaaa", None, "7d", 604_800, Some(new_reset)),
            Some(est_new_1)
        );
        let _ = fs::remove_dir_all(root);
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
        tracker.save(&paths);
        assert_eq!(fs::read_to_string(paths.codex_quota_token_history_path()).unwrap(), future);
        let _ = fs::remove_dir_all(root);
    }
}
