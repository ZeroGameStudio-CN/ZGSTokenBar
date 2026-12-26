use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

/// Global sliding-window duration for throughput accounting (seconds).
pub const RATE_WINDOW_SECONDS: i64 = 30;
/// History length for real-time sparkline curve (seconds).
pub const SPARKLINE_SECONDS: usize = 60;
/// Active phase grace period for modern reasoning models (seconds), aligned with scanner stale threshold.
pub const ACTIVE_PHASE_GRACE_SECONDS: i64 = 180;
/// History retention period for recent active sessions so the 60s sparkline preserves
/// historical in-flight buckets across the 180s grace boundary without cliff-dropping.
pub const LIVE_HISTORY_RETENTION_SECONDS: i64 = ACTIVE_PHASE_GRACE_SECONDS + SPARKLINE_SECONDS as i64;
/// Maximum allowed forward clock skew on sample endpoints (seconds).
pub const FUTURE_CLOCK_SKEW_SECS: i64 = 5;
/// Silence duration during which an in-flight generating session receives full-confidence estimation.
const IN_FLIGHT_FULL_CONFIDENCE_SECS: f64 = 120.0;
/// Maximum reference speed (tok/s) used for bounded in-flight estimation.
const MAX_REFERENCE_SPEED_TOK_S: f64 = 500.0;
/// Minimum output tokens preferred when computing a session/model reference speed.
const PREFERRED_REF_MIN_TOKENS: i64 = 20;
/// Minimum duration (seconds) preferred when computing a session/model reference speed.
const PREFERRED_REF_MIN_SECS: f64 = 1.0;
/// Retention window (minutes) for historical samples used as reference speed.
const SAMPLE_RETAIN_MINUTES: i64 = 30;
/// Minimum clamped duration for a single LLM response sample.
const MIN_RESPONSE_SECS: f64 = 0.5;
/// Maximum plausible duration for a single LLM response sample.
const MAX_RESPONSE_SECS: f64 = 900.0;

fn default_true() -> bool {
    true
}

/// Validates and normalizes raw sample timestamps BEFORE any minimum-duration expansion.
/// Shared single source of truth across all scanners (`TurnLlmTracker` / `last_response_tok_s`)
/// and `compute_live_rate`:
/// - Rejects non-positive output, inverted/unbounded intervals (`> 900s`), fully-future samples
///   (`start >= now`), and future-skewed endpoints beyond `FUTURE_CLOCK_SKEW_SECS` (5s).
/// - Clamps allowed slight forward skew (`end.min(now)`) and applies the `MIN_RESPONSE_SECS` (0.5s)
///   floor consistently so live throughput, `last_response_tok_s`, and `TurnLlmTracker` never diverge!
pub fn normalize_sample_window(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    output_tokens: i64,
    now: DateTime<Utc>,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    if output_tokens <= 0 || end < start {
        return None;
    }
    if start >= now || end > now + Duration::seconds(FUTURE_CLOCK_SKEW_SECS) {
        return None;
    }
    let eff_end = end.min(now);
    if eff_end < start {
        return None;
    }
    let raw_dur = (eff_end - start).num_milliseconds() as f64 / 1000.0;
    if !raw_dur.is_finite() || raw_dur > MAX_RESPONSE_SECS {
        return None;
    }
    let eff_start = if raw_dur < MIN_RESPONSE_SECS {
        eff_end - Duration::milliseconds((MIN_RESPONSE_SECS * 1000.0) as i64)
    } else {
        start
    };
    Some((eff_start, eff_end))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseSample {
    pub provider_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub model: Option<String>,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub output_tokens: i64,
    /// Optional stable identity for this response (e.g., Claude `msg_id`, AGY `step-N`, Codex `response_id`)
    /// so multi-block or incrementally resolved updates deduplicate cleanly instead of double-counting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_key: Option<String>,
    /// True when the sample duration reflects pure LLM inference time (excluding tool execution);
    /// false for wall-clock fallbacks (e.g. Grok `elapsed_ms` without `apiDurationMs`), which still
    /// count toward confirmed 30s token output throughput without polluting pure-LLM speed metrics.
    #[serde(default = "default_true")]
    pub is_pure_llm_duration: bool,
}

impl ResponseSample {
    pub fn duration_secs(&self) -> f64 {
        let raw = (self.end - self.start).num_milliseconds() as f64 / 1000.0;
        raw.clamp(MIN_RESPONSE_SECS, MAX_RESPONSE_SECS)
    }

    pub fn avg_tok_per_sec(&self) -> f64 {
        if self.output_tokens <= 0 {
            return 0.0;
        }
        self.output_tokens as f64 / self.duration_secs()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSessionState {
    pub provider_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub model: Option<String>,
    /// "generating" | "tools" | "idle"
    pub phase: String,
    pub phase_started_at: Option<DateTime<Utc>>,
    pub last_activity: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRateView {
    pub provider_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    /// Effective contribution to the global 30s sliding window (`confirmed_tok_s + estimated_tok_s`).
    /// Sum across all sessions equals `LiveOutputRate.total_tok_s` within floating-point tolerance.
    pub window_tok_s: f64,
    /// Confirmed (recorded-log) contribution to the 30s sliding window.
    #[serde(default)]
    pub confirmed_tok_s: f64,
    /// Bounded disjoint in-flight estimate contribution while `phase == "generating"`.
    #[serde(default)]
    pub estimated_tok_s: f64,
    /// Pure LLM speed of this session's most recent response (tool execution excluded).
    pub last_response_tok_s: Option<f64>,
    pub last_response_at: Option<DateTime<Utc>>,
    /// Turn ID that actually produced `last_response_tok_s` (strictly decoupled from the current
    /// active `turn_id` so a brand-new turn never borrows the previous turn's response speed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_response_turn_id: Option<String>,
    pub last_response_tokens: i64,
    pub phase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRateShare {
    pub provider_id: String,
    pub display_name: String,
    /// Effective 30s throughput (`confirmed_tok_s + estimated_tok_s`).
    pub window_tok_s: f64,
    #[serde(default)]
    pub confirmed_tok_s: f64,
    #[serde(default)]
    pub estimated_tok_s: f64,
    pub last_response_tok_s: Option<f64>,
    pub share_percent: f64,
    pub generating: usize,
    pub tools: usize,
    pub latest_at: Option<DateTime<Utc>>,
    /// 60-second 1s-resolution 30s sliding-window throughput curve scoped strictly to this provider.
    #[serde(default)]
    pub sparkline_60s: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveOutputRate {
    pub captured_at: DateTime<Utc>,
    /// Global live 30s sliding-window throughput (`measured_tok_s + estimated_tok_s`).
    /// None when no response or active in-flight generation overlaps the 30s window.
    pub total_tok_s: Option<f64>,
    /// Confirmed-only (recorded log) 30s sliding-window throughput (`measuredOutputTokensPerSecond`).
    pub measured_tok_s: f64,
    /// Disjoint bounded in-flight estimated throughput across actively generating sessions.
    #[serde(default)]
    pub estimated_tok_s: f64,
    pub window_seconds: i64,
    pub latest_response_at: Option<DateTime<Utc>>,
    pub generating_count: usize,
    pub tools_count: usize,
    pub active_session_count: usize,
    /// 60 points (oldest -> newest, 1s step) of the exact same 30s sliding-window live throughput.
    /// The rightmost point (`last()`) matches `round_1dp(total_tok_s)` identically.
    pub sparkline_60s: Vec<f64>,
    pub providers: Vec<ProviderRateShare>,
    pub sessions: Vec<SessionRateView>,
}

pub fn provider_display_name(id: &str) -> &'static str {
    match id {
        PROVIDER_CODEX => "Codex",
        PROVIDER_AGY => "AGY",
        PROVIDER_GROK => "Grok",
        PROVIDER_CLAUDE => "Claude",
        _ => "Other",
    }
}

pub fn provider_order(id: &str) -> u8 {
    match id {
        PROVIDER_CODEX => 0,
        PROVIDER_AGY => 1,
        PROVIDER_GROK => 2,
        PROVIDER_CLAUDE => 3,
        _ => 99,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SampleDedupKey {
    Keyed(String, String, String),
    ByEnd(String, String, i64),
}

struct InFlightInterval {
    provider_id: String,
    start: DateTime<Utc>,
    last_activity: DateTime<Utc>,
    ref_speed: f64,
}

pub(crate) const SAMPLE_HORIZON_SECS: i64 = RATE_WINDOW_SECONDS + SPARKLINE_SECONDS as i64;

pub(crate) struct FoldedContribution {
    pub provider: String,
    pub session: String,
    pub points: [f64; SPARKLINE_SECONDS],
}

/// Only used beyond the per-session correction budget. Integrate retired
/// intervals as rate changes on the same millisecond clock as overlap_secs.
/// There are at most 90,001 distinct boundaries, independent of event count.
#[derive(Default)]
pub(crate) struct FoldedWindow {
    changes: BTreeMap<i64, f64>,
    last_end: i64,
}

impl FoldedWindow {
    pub fn add(&mut self, sample: &ResponseSample, now: DateTime<Utc>) {
        let cutoff = now.timestamp_millis() - SAMPLE_HORIZON_SECS * 1000;
        let end = sample.end.timestamp_millis();
        if end <= cutoff {
            return;
        }
        let mut carry = 0.0;
        while self.changes.first_key_value().is_some_and(|(&t, _)| t < cutoff) {
            carry += self.changes.pop_first().unwrap().1;
        }
        if carry != 0.0 {
            *self.changes.entry(cutoff).or_default() += carry;
        }
        let start = sample.start.timestamp_millis();
        let per_ms = sample.output_tokens as f64 / (end - start).max(1) as f64;
        *self.changes.entry(start.max(cutoff)).or_default() += per_ms;
        *self.changes.entry(end).or_default() -= per_ms;
        self.last_end = self.last_end.max(end);
    }

    pub fn evaluate(&mut self, now: DateTime<Utc>) -> Option<[f64; SPARKLINE_SECONDS]> {
        let origin = now.timestamp_millis() - (SAMPLE_HORIZON_SECS - 1) * 1000;
        if self.changes.is_empty() || self.last_end <= origin {
            self.changes.clear();
            return None;
        }
        let mut changes = self.changes.iter().peekable();
        let mut integral = [0.0; SAMPLE_HORIZON_SECS as usize];
        let mut speed = 0.0;
        let mut count = 0.0;
        let mut prev = *self.changes.first_key_value()?.0;
        for (i, sum) in integral.iter_mut().enumerate() {
            let t = origin + i as i64 * 1000;
            while let Some((&at, &delta)) = changes.next_if(|&(&at, _)| at <= t) {
                count += speed * (at - prev) as f64;
                speed += delta;
                prev = at;
            }
            *sum = count + speed * (t - prev) as f64;
        }
        Some(std::array::from_fn(|i| {
            let tokens = integral[i + RATE_WINDOW_SECONDS as usize] - integral[i];
            if origin + i as i64 * 1000 >= self.last_end {
                0.0
            } else {
                tokens.max(0.0) / RATE_WINDOW_SECONDS as f64
            }
        }))
    }
}

/// Compute exact sliding-window throughput (confirmed + disjoint bounded in-flight estimate),
/// per-provider shares and scoped sparklines, per-session last-LLM speed, concurrency counts,
/// and a unified 60-second 1s-resolution sparkline using the identical 30-second sliding-window
/// definition evaluated at each historical timestamp's own silence confidence.
pub fn compute_live_rate(
    raw_samples: &[ResponseSample],
    raw_sessions: &[LiveSessionState],
    now: DateTime<Utc>,
) -> LiveOutputRate {
    compute_rate_with_history(raw_samples, raw_sessions, &[], now)
}

pub(crate) fn compute_rate_with_history(
    raw_samples: &[ResponseSample],
    raw_sessions: &[LiveSessionState],
    folded: &[FoldedContribution],
    now: DateTime<Utc>,
) -> LiveOutputRate {
    let window_secs = RATE_WINDOW_SECONDS as f64;
    let window_start = now - Duration::seconds(RATE_WINDOW_SECONDS);
    let spark_cutoff = now - Duration::seconds(SAMPLE_HORIZON_SECS);
    let retain_cutoff = now - Duration::minutes(SAMPLE_RETAIN_MINUTES);

    // Deduplicate valid samples by stable `sample_key` when provided, otherwise by (provider, session, end_ms).
    // Preserve input sequence index so same-ms tie-breaking is deterministic (later sample wins).
    let mut dedup: BTreeMap<SampleDedupKey, (usize, ResponseSample)> = BTreeMap::new();
    for (seq, s) in raw_samples.iter().enumerate() {
        if s.end < retain_cutoff {
            continue;
        }
        let Some((eff_start, end)) = normalize_sample_window(s.start, s.end, s.output_tokens, now) else {
            continue;
        };
        let mut norm = s.clone();
        norm.start = eff_start;
        norm.end = end;
        let dkey = match norm.sample_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => SampleDedupKey::Keyed(norm.provider_id.clone(), norm.session_id.clone(), k.to_string()),
            None => {
                SampleDedupKey::ByEnd(norm.provider_id.clone(), norm.session_id.clone(), end.timestamp_millis())
            }
        };
        match dedup.get_mut(&dkey) {
            Some((prev_seq, prev)) => {
                // Keep the freshest/richest update for a keyed sample (e.g., Claude multi-block or AGY resolution).
                let better =
                    norm.end > prev.end || (norm.end == prev.end && norm.output_tokens >= prev.output_tokens);
                if better {
                    *prev_seq = seq;
                    *prev = norm;
                }
            }
            None => {
                dedup.insert(dkey, (seq, norm));
            }
        }
    }
    let mut seq_samples: Vec<(usize, ResponseSample)> = dedup.into_values().collect();
    seq_samples.sort_by_key(|(seq, _)| *seq);
    let samples: Vec<ResponseSample> = seq_samples.into_iter().map(|(_, s)| s).collect();
    // Only confirmed pure-LLM duration samples feed reference speed estimation.
    let mut samples_desc: Vec<&ResponseSample> =
        samples.iter().filter(|s| s.output_tokens > 0 && s.is_pure_llm_duration).collect();
    samples_desc.sort_by(|a, b| b.end.cmp(&a.end));

    // Deduplicate sessions by (provider, session_id), keeping freshest activity.
    let mut sess_map: HashMap<(String, String), LiveSessionState> = HashMap::new();
    for s in raw_sessions {
        let key = (s.provider_id.clone(), s.session_id.clone());
        match sess_map.get(&key) {
            Some(prev) if prev.last_activity >= s.last_activity => {}
            _ => {
                sess_map.insert(key, s.clone());
            }
        }
    }

    let phase_cutoff = now - Duration::seconds(ACTIVE_PHASE_GRACE_SECONDS);
    let spark_in_flight_cutoff = now - Duration::seconds(ACTIVE_PHASE_GRACE_SECONDS + SPARKLINE_SECONDS as i64);
    let mut generating_count = 0usize;
    let mut tools_count = 0usize;
    let mut provider_gen: HashMap<String, usize> = HashMap::new();
    let mut provider_tools: HashMap<String, usize> = HashMap::new();

    for s in sess_map.values() {
        if s.last_activity >= phase_cutoff && s.last_activity <= now + Duration::seconds(5) {
            match s.phase.as_str() {
                "generating" => {
                    generating_count += 1;
                    *provider_gen.entry(s.provider_id.clone()).or_default() += 1;
                }
                "tools" => {
                    tools_count += 1;
                    *provider_tools.entry(s.provider_id.clone()).or_default() += 1;
                }
                _ => {}
            }
        }
    }

    // Per-session confirmed sliding-window contribution & latest pure-LLM response speed.
    struct SessionAcc {
        confirmed_tok_s: f64,
        latest_sample: Option<ResponseSample>,
        latest_end: Option<DateTime<Utc>>,
    }
    let mut per_session: HashMap<(String, String), SessionAcc> = HashMap::new();
    let mut latest_response_at: Option<DateTime<Utc>> = None;

    for sample in &samples {
        let ov = overlap_secs(window_start, now, sample.start, sample.end);
        let contrib = if ov > 0.0 && sample.output_tokens > 0 {
            let dur = sample.duration_secs();
            let frac = (ov / dur).clamp(0.0, 1.0);
            (sample.output_tokens as f64) * frac / window_secs
        } else {
            0.0
        };

        let key = (sample.provider_id.clone(), sample.session_id.clone());
        let acc = per_session.entry(key).or_insert_with(|| SessionAcc {
            confirmed_tok_s: 0.0,
            latest_sample: None,
            latest_end: None,
        });
        acc.confirmed_tok_s += contrib;
        if acc.latest_end.is_none_or(|prev| sample.end > prev) {
            acc.latest_end = Some(sample.end);
        }
        if ov > 0.0 && latest_response_at.is_none_or(|prev| sample.end > prev) {
            latest_response_at = Some(sample.end);
        }
        if sample.output_tokens > 0
            && sample.is_pure_llm_duration
            && acc.latest_sample.as_ref().is_none_or(|prev| sample.end >= prev.end)
        {
            acc.latest_sample = Some(sample.clone());
        }
    }

    for old in folded {
        if let Some(acc) = per_session.get_mut(&(old.provider.clone(), old.session.clone())) {
            acc.confirmed_tok_s += old.points[SPARKLINE_SECONDS - 1];
        }
    }

    // Build session views for every session with window activity, recent response, or active phase.
    let mut all_keys: Vec<(String, String)> = per_session.keys().chain(sess_map.keys()).cloned().collect();
    all_keys.sort();
    all_keys.dedup();

    let mut sessions_out = Vec::new();
    let mut provider_confirmed: HashMap<String, f64> = HashMap::new();
    let mut provider_estimated: HashMap<String, f64> = HashMap::new();
    let mut provider_latest_at: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut provider_latest_speed: HashMap<String, (DateTime<Utc>, f64)> = HashMap::new();
    let mut in_flight_intervals: Vec<InFlightInterval> = Vec::new();

    for key in all_keys {
        let acc = per_session.get(&key);
        let live = sess_map.get(&key);
        let confirmed_tok_s = acc.map(|a| a.confirmed_tok_s).unwrap_or(0.0);
        let latest = acc.and_then(|a| a.latest_sample.as_ref());
        let active_live =
            live.filter(|s| s.last_activity >= phase_cutoff && s.last_activity <= now + Duration::seconds(5));
        let phase = active_live.map(|s| s.phase.clone()).unwrap_or_else(|| "idle".to_string());

        // Compute disjoint bounded in-flight estimate for actively generating sessions,
        // and preserve recent generating intervals (within 60s of grace expiry) for accurate sparkline history.
        let mut estimated_tok_s = 0.0;
        if let Some(s) = live.filter(|s| {
            s.phase == "generating"
                && s.last_activity >= spark_in_flight_cutoff
                && s.last_activity <= now + Duration::seconds(5)
        }) {
            let raw_start = s.phase_started_at.unwrap_or(s.last_activity).min(now);
            // Strictly disjoint from all recorded samples of this session: est_start >= latest_end.
            let est_start = match acc.and_then(|a| a.latest_end) {
                Some(le) => raw_start.max(le),
                None => raw_start,
            };
            if est_start < now {
                let model = s.model.as_deref().or_else(|| latest.and_then(|ls| ls.model.as_deref()));
                if let Some(ref_spd) = estimate_reference_speed(&key.0, &key.1, model, &samples_desc, now) {
                    let silence = (now - s.last_activity).num_milliseconds() as f64 / 1000.0;
                    let confidence = in_flight_confidence(silence);
                    if confidence > 0.0 {
                        let ov = overlap_secs(window_start, now, est_start, now);
                        if ov > 0.0 {
                            estimated_tok_s = ref_spd * confidence * (ov / window_secs);
                        }
                    }
                    in_flight_intervals.push(InFlightInterval {
                        provider_id: key.0.clone(),
                        start: est_start,
                        last_activity: s.last_activity,
                        ref_speed: ref_spd,
                    });
                }
            }
        }

        let window_tok_s = confirmed_tok_s + estimated_tok_s;

        if confirmed_tok_s > 0.0 {
            *provider_confirmed.entry(key.0.clone()).or_default() += confirmed_tok_s;
        }
        if estimated_tok_s > 0.0 {
            *provider_estimated.entry(key.0.clone()).or_default() += estimated_tok_s;
        }
        if let Some(ls) = latest {
            if ls.end >= window_start {
                provider_latest_at
                    .entry(key.0.clone())
                    .and_modify(|t| {
                        if ls.end > *t {
                            *t = ls.end;
                        }
                    })
                    .or_insert(ls.end);
            }
            let spd = ls.avg_tok_per_sec();
            provider_latest_speed
                .entry(key.0.clone())
                .and_modify(|cur| {
                    if ls.end > cur.0 {
                        *cur = (ls.end, spd);
                    }
                })
                .or_insert((ls.end, spd));
        }

        if window_tok_s > 0.0 || phase != "idle" || latest.is_some() {
            sessions_out.push(SessionRateView {
                provider_id: key.0,
                session_id: key.1,
                turn_id: live
                    .and_then(|s| s.turn_id.clone())
                    .or_else(|| latest.and_then(|s| s.turn_id.clone())),
                window_tok_s,
                confirmed_tok_s,
                estimated_tok_s,
                last_response_tok_s: latest.map(|s| s.avg_tok_per_sec()),
                last_response_at: latest.map(|s| s.end),
                last_response_turn_id: latest.and_then(|s| s.turn_id.clone()),
                last_response_tokens: latest.map(|s| s.output_tokens).unwrap_or(0),
                phase,
            });
        }
    }

    sessions_out.sort_by(|a, b| {
        b.window_tok_s.total_cmp(&a.window_tok_s).then_with(|| b.last_response_at.cmp(&a.last_response_at))
    });

    // Start with positive zero so idle JSON values are identical in Rust and JS.
    let (total_confirmed, total_estimated) =
        sessions_out.iter().fold((0.0, 0.0), |(c, e), s| (c + s.confirmed_tok_s, e + s.estimated_tok_s));
    let total_effective = total_confirmed + total_estimated;
    let has_any_window_activity = latest_response_at.is_some() || total_effective > 0.0;

    // Accumulate each interval only in its own provider series. Sum unrounded
    // points for the global chart, then anchor the last point to the live value.
    let mut curves: BTreeMap<&str, [f64; SPARKLINE_SECONDS]> = BTreeMap::new();
    for old in folded {
        let curve = curves.entry(&old.provider).or_insert([0.0; SPARKLINE_SECONDS]);
        for (point, contribution) in curve.iter_mut().zip(old.points) {
            *point += contribution;
        }
    }
    let ends: [DateTime<Utc>; SPARKLINE_SECONDS] =
        std::array::from_fn(|i| now - Duration::seconds((SPARKLINE_SECONDS - 1 - i) as i64));
    for s in samples.iter().filter(|s| s.end >= spark_cutoff) {
        let curve = curves.entry(&s.provider_id).or_insert([0.0; SPARKLINE_SECONDS]);
        let dur = s.duration_secs();
        for (&end, point) in ends.iter().zip(curve.iter_mut()) {
            let ov = overlap_secs(end - Duration::seconds(RATE_WINDOW_SECONDS), end, s.start, s.end);
            if ov > 0.0 {
                *point += s.output_tokens as f64 * (ov / dur).clamp(0.0, 1.0) / window_secs;
            }
        }
    }
    for inf in &in_flight_intervals {
        let curve = curves.entry(&inf.provider_id).or_insert([0.0; SPARKLINE_SECONDS]);
        for (&end, point) in ends.iter().zip(curve.iter_mut()) {
            if inf.start < end {
                let silence = ((end - inf.last_activity).num_milliseconds() as f64 / 1000.0).max(0.0);
                let ov = overlap_secs(end - Duration::seconds(RATE_WINDOW_SECONDS), end, inf.start, end);
                *point += inf.ref_speed * in_flight_confidence(silence) * (ov / window_secs);
            }
        }
    }
    let mut global = [0.0; SPARKLINE_SECONDS];

    // Build per-provider breakdown (sums to total_effective) + provider-scoped 60s sparklines.
    let mut provider_ids: Vec<String> = provider_confirmed
        .keys()
        .chain(provider_estimated.keys())
        .chain(provider_gen.keys())
        .chain(provider_tools.keys())
        .cloned()
        .chain(curves.keys().map(|id| id.to_string()))
        .collect();
    provider_ids.sort();
    provider_ids.dedup();

    let mut providers: Vec<ProviderRateShare> = provider_ids
        .into_iter()
        .map(|pid| {
            let c = provider_confirmed.get(&pid).copied().unwrap_or(0.0);
            let e = provider_estimated.get(&pid).copied().unwrap_or(0.0);
            let w = c + e;
            let share =
                if total_effective > 0.0 { (w / total_effective * 100.0).clamp(0.0, 100.0) } else { 0.0 };
            let mut points = curves.remove(pid.as_str()).unwrap_or([0.0; SPARKLINE_SECONDS]);
            points[SPARKLINE_SECONDS - 1] = w;
            for (sum, v) in global.iter_mut().zip(points) {
                *sum += v;
            }
            let prov_spark = points.into_iter().map(round_1dp).collect();
            ProviderRateShare {
                display_name: provider_display_name(&pid).to_string(),
                window_tok_s: w,
                confirmed_tok_s: c,
                estimated_tok_s: e,
                last_response_tok_s: provider_latest_speed.get(&pid).map(|(_, spd)| *spd),
                share_percent: share,
                generating: provider_gen.get(&pid).copied().unwrap_or(0),
                tools: provider_tools.get(&pid).copied().unwrap_or(0),
                latest_at: provider_latest_at.get(&pid).copied(),
                sparkline_60s: prov_spark,
                provider_id: pid,
            }
        })
        .collect();
    providers.sort_by(|a, b| {
        b.window_tok_s
            .total_cmp(&a.window_tok_s)
            .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
    });

    global[SPARKLINE_SECONDS - 1] = total_effective;
    let sparkline = global.into_iter().map(round_1dp).collect();

    let active_session_count =
        sessions_out.iter().filter(|s| s.window_tok_s > 0.0 || s.phase != "idle").count();

    LiveOutputRate {
        captured_at: now,
        total_tok_s: if has_any_window_activity { Some(total_effective) } else { None },
        measured_tok_s: total_confirmed,
        estimated_tok_s: total_estimated,
        window_seconds: RATE_WINDOW_SECONDS,
        latest_response_at,
        generating_count,
        tools_count,
        active_session_count,
        sparkline_60s: sparkline,
        providers,
        sessions: sessions_out,
    }
}

pub fn round_1dp(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 { 0.0 } else { (v * 10.0).round() / 10.0 }
}

fn in_flight_confidence(silence_secs: f64) -> f64 {
    let max_silence = ACTIVE_PHASE_GRACE_SECONDS as f64;
    if silence_secs < -5.0 || silence_secs >= max_silence {
        0.0
    } else if silence_secs <= IN_FLIGHT_FULL_CONFIDENCE_SECS {
        1.0
    } else {
        ((max_silence - silence_secs) / (max_silence - IN_FLIGHT_FULL_CONFIDENCE_SECS)).clamp(0.0, 1.0)
    }
}

/// Output-weighted reference speed (tok/s) for a generating session, preferring:
/// 1) Same session + same model (last 15 min, up to 5 samples)
/// 2) Same session (any model, last 15 min, up to 5 samples)
/// 3) Same provider + same model across sessions (last 30 min, up to 10 samples)
/// 4) Same provider across sessions (last 30 min, up to 10 samples)
fn estimate_reference_speed(
    provider_id: &str,
    session_id: &str,
    model: Option<&str>,
    samples_desc: &[&ResponseSample],
    now: DateTime<Utc>,
) -> Option<f64> {
    let model_norm = model.map(str::trim).filter(|m| !m.is_empty());
    let sess_cutoff = now - Duration::minutes(15);

    let weighted = |pred: &dyn Fn(&ResponseSample) -> bool, max_n: usize| -> Option<f64> {
        for strict in [true, false] {
            let mut out_sum = 0.0f64;
            let mut dur_sum = 0.0f64;
            let mut count = 0usize;
            for s in samples_desc {
                if !pred(s) {
                    continue;
                }
                let dur = s.duration_secs();
                if strict && (s.output_tokens < PREFERRED_REF_MIN_TOKENS || dur < PREFERRED_REF_MIN_SECS) {
                    continue;
                }
                out_sum += s.output_tokens as f64;
                dur_sum += dur;
                count += 1;
                if count >= max_n {
                    break;
                }
            }
            if count > 0 && dur_sum > 0.0 && out_sum > 0.0 {
                let spd = (out_sum / dur_sum).clamp(0.0, MAX_REFERENCE_SPEED_TOK_S);
                if spd.is_finite() && spd > 0.0 {
                    return Some(spd);
                }
            }
        }
        None
    };

    if let Some(m) = model_norm {
        if let Some(spd) = weighted(
            &|s| {
                s.provider_id == provider_id
                    && s.session_id == session_id
                    && s.end >= sess_cutoff
                    && s.model.as_deref().is_some_and(|sm| sm.eq_ignore_ascii_case(m))
            },
            5,
        ) {
            return Some(spd);
        }
    }
    if let Some(spd) =
        weighted(&|s| s.provider_id == provider_id && s.session_id == session_id && s.end >= sess_cutoff, 5)
    {
        return Some(spd);
    }
    if let Some(m) = model_norm {
        if let Some(spd) = weighted(
            &|s| {
                s.provider_id == provider_id && s.model.as_deref().is_some_and(|sm| sm.eq_ignore_ascii_case(m))
            },
            10,
        ) {
            return Some(spd);
        }
    }
    weighted(&|s| s.provider_id == provider_id, 10)
}

fn overlap_secs(a: DateTime<Utc>, b: DateTime<Utc>, start: DateTime<Utc>, end: DateTime<Utc>) -> f64 {
    let lo = a.max(start);
    let hi = b.min(end);
    if hi <= lo { 0.0 } else { (hi - lo).num_milliseconds() as f64 / 1000.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_sample(
        provider: &str,
        session: &str,
        model: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        out: i64,
    ) -> ResponseSample {
        ResponseSample {
            provider_id: provider.into(),
            session_id: session.into(),
            turn_id: Some("t1".into()),
            model: Some(model.into()),
            start,
            end,
            output_tokens: out,
            sample_key: None,
            is_pure_llm_duration: true,
        }
    }

    #[test]
    fn non_overlapping_sessions_do_not_inflate_total_rate() {
        let now = Utc::now();
        let mut samples = Vec::new();
        for i in 0..5 {
            let end = now - Duration::seconds(i * 5 + 1);
            let start = end - Duration::seconds(2);
            samples.push(mk_sample(PROVIDER_CODEX, &format!("s{i}"), "gpt-6.3-astra", start, end, 200));
        }
        let rate = compute_live_rate(&samples, &[], now);
        let total = rate.total_tok_s.unwrap();
        assert!((total - 1000.0 / 30.0).abs() < 0.05, "got {total}");
        assert!((rate.measured_tok_s - total).abs() < 1e-6);
        assert_eq!(rate.estimated_tok_s, 0.0);
        let p_sum: f64 = rate.providers.iter().map(|p| p.window_tok_s).sum();
        assert!((p_sum - total).abs() < 1e-6);
        assert_eq!(*rate.sparkline_60s.last().unwrap(), round_1dp(total));
        for s in &rate.sessions {
            assert!((s.last_response_tok_s.unwrap() - 100.0).abs() < 0.1);
            assert!((s.window_tok_s - 200.0 / 30.0).abs() < 0.05);
        }
    }

    #[test]
    fn small_tool_call_does_not_erase_recent_large_response() {
        let now = Utc::now();
        let samples = vec![
            mk_sample(
                PROVIDER_CODEX,
                "s1",
                "gpt-6.3-astra",
                now - Duration::seconds(25),
                now - Duration::seconds(5),
                2000,
            ),
            mk_sample(
                PROVIDER_CODEX,
                "s1",
                "gpt-6.3-astra",
                now - Duration::seconds(4),
                now - Duration::seconds(1),
                45,
            ),
        ];
        let rate = compute_live_rate(&samples, &[], now);
        let total = rate.total_tok_s.unwrap();
        assert!((total - 2045.0 / 30.0).abs() < 0.1, "got {total}");
        assert!((rate.sessions[0].last_response_tok_s.unwrap() - 15.0).abs() < 0.1);
    }

    #[test]
    fn reasoning_model_generating_phase_survives_silence_and_estimates_disjointly() {
        let now = Utc::now();
        let samples = vec![mk_sample(
            PROVIDER_CODEX,
            "s1",
            "gpt-6.3-astra",
            now - Duration::seconds(40),
            now - Duration::seconds(20),
            1000,
        )];
        let sessions = vec![LiveSessionState {
            provider_id: PROVIDER_CODEX.into(),
            session_id: "s1".into(),
            turn_id: Some("t1".into()),
            model: Some("gpt-6.3-astra".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(20)),
            last_activity: now - Duration::seconds(20),
        }];
        let rate = compute_live_rate(&samples, &sessions, now);
        assert_eq!(rate.generating_count, 1);
        assert_eq!(rate.tools_count, 0);
        assert!((rate.measured_tok_s - 500.0 / 30.0).abs() < 0.1);
        assert!((rate.estimated_tok_s - 1000.0 / 30.0).abs() < 0.1);
        let total = rate.total_tok_s.unwrap();
        assert!((total - 50.0).abs() < 0.1);
        assert_eq!(*rate.sparkline_60s.last().unwrap(), round_1dp(total));
    }

    #[test]
    fn concurrent_generating_sessions_sum_without_dropping_to_zero() {
        let now = Utc::now();
        let mut samples = Vec::new();
        let mut sessions = Vec::new();
        for i in 0..3 {
            let sid = format!("c{i}");
            samples.push(mk_sample(
                PROVIDER_CODEX,
                &sid,
                "gpt-6.3-astra",
                now - Duration::seconds(65),
                now - Duration::seconds(45),
                800,
            ));
            sessions.push(LiveSessionState {
                provider_id: PROVIDER_CODEX.into(),
                session_id: sid,
                turn_id: Some("t1".into()),
                model: Some("gpt-6.3-astra".into()),
                phase: "generating".into(),
                phase_started_at: Some(now - Duration::seconds(45)),
                last_activity: now - Duration::seconds(10),
            });
        }
        let rate = compute_live_rate(&samples, &sessions, now);
        assert_eq!(rate.measured_tok_s, 0.0);
        assert!((rate.estimated_tok_s - 120.0).abs() < 0.2);
        assert!((rate.total_tok_s.unwrap() - 120.0).abs() < 0.2);
        assert_eq!(*rate.sparkline_60s.last().unwrap(), 120.0);
    }

    #[test]
    fn keyed_samples_deduplicate_across_different_end_timestamps() {
        let now = Utc::now();
        let mut s1 = mk_sample(
            PROVIDER_CLAUDE,
            "s1",
            "claude-opus",
            now - Duration::seconds(20),
            now - Duration::seconds(12),
            1024,
        );
        s1.sample_key = Some("msg_011C".into());
        let mut s2 = mk_sample(
            PROVIDER_CLAUDE,
            "s1",
            "claude-opus",
            now - Duration::seconds(20),
            now - Duration::seconds(6),
            1024,
        );
        s2.sample_key = Some("msg_011C".into());
        let rate = compute_live_rate(&[s1, s2], &[], now);
        assert!((rate.total_tok_s.unwrap() - 1024.0 / 30.0).abs() < 0.1);
    }

    #[test]
    fn sparkline_evaluates_historical_silence_confidence_per_bucket() {
        let now = Utc::now();
        let samples = vec![mk_sample(
            PROVIDER_CODEX,
            "s1",
            "gpt-6.3-astra",
            now - Duration::seconds(260),
            now - Duration::seconds(240),
            1000, // 50 tok/s reference
        )];
        // At now: 150s silence -> 50% confidence (25 tok/s).
        // 30s earlier (index 29): 120s silence -> 100% confidence (50 tok/s)!
        let mid_sessions = vec![LiveSessionState {
            provider_id: PROVIDER_CODEX.into(),
            session_id: "s1".into(),
            turn_id: Some("t1".into()),
            model: Some("gpt-6.3-astra".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(200)),
            last_activity: now - Duration::seconds(150),
        }];
        let mid_rate = compute_live_rate(&samples, &mid_sessions, now);
        assert!((mid_rate.estimated_tok_s - 25.0).abs() < 0.5);
        assert_eq!(*mid_rate.sparkline_60s.last().unwrap(), 25.0);
        // 30s ago is index 59 - 30 = 29: silence was 120s -> full 50.0 tok/s!
        assert!((mid_rate.sparkline_60s[29] - 50.0).abs() < 0.5, "got {}", mid_rate.sparkline_60s[29]);

        // At 185s silence: current estimate is 0.0, but 35s ago (index 24, silence 150s) was 25.0!
        let stale_sessions =
            vec![LiveSessionState { last_activity: now - Duration::seconds(185), ..mid_sessions[0].clone() }];
        let stale_rate = compute_live_rate(&samples, &stale_sessions, now);
        assert_eq!(stale_rate.estimated_tok_s, 0.0);
        assert!(stale_rate.total_tok_s.is_none());
        assert_eq!(*stale_rate.sparkline_60s.last().unwrap(), 0.0);
        assert!((stale_rate.sparkline_60s[24] - 25.0).abs() < 0.5, "got {}", stale_rate.sparkline_60s[24]);
    }

    #[test]
    fn provider_sparklines_are_strictly_scoped_and_sum_to_global() {
        let now = Utc::now();
        let samples = vec![
            mk_sample(
                PROVIDER_CODEX,
                "c1",
                "gpt-6.3",
                now - Duration::seconds(20),
                now - Duration::seconds(10),
                1200, // 40 tok/s
            ),
            mk_sample(
                PROVIDER_AGY,
                "a1",
                "gemini-4",
                now - Duration::seconds(20),
                now - Duration::seconds(10),
                1800, // 60 tok/s
            ),
        ];
        let rate = compute_live_rate(&samples, &[], now);
        let codex = rate.providers.iter().find(|p| p.provider_id == PROVIDER_CODEX).unwrap();
        let agy = rate.providers.iter().find(|p| p.provider_id == PROVIDER_AGY).unwrap();
        assert_eq!(codex.sparkline_60s.len(), 60);
        assert_eq!(agy.sparkline_60s.len(), 60);
        assert_eq!(*codex.sparkline_60s.last().unwrap(), 40.0);
        assert_eq!(*agy.sparkline_60s.last().unwrap(), 60.0);
        assert_eq!(*rate.sparkline_60s.last().unwrap(), 100.0);
    }

    #[test]
    fn future_samples_do_not_fabricate_confirmed_throughput() {
        let now = Utc::now();
        // Fully future within 5s tolerance -> must be skipped, NOT clamped to 0.5s!
        let fully_future = mk_sample(
            PROVIDER_CODEX,
            "s1",
            "gpt-6.3",
            now + Duration::seconds(1),
            now + Duration::seconds(4),
            1500,
        );
        let r1 = compute_live_rate(&[fully_future], &[], now);
        assert!(r1.total_tok_s.is_none());
        assert_eq!(r1.measured_tok_s, 0.0);

        // Over 5s future -> skipped
        let far_future = mk_sample(
            PROVIDER_CODEX,
            "s1",
            "gpt-6.3",
            now - Duration::seconds(5),
            now + Duration::seconds(10),
            1000,
        );
        let r2 = compute_live_rate(&[far_future], &[], now);
        assert!(r2.total_tok_s.is_none());

        // Partially future (started 5s ago, ends 2s in future) -> clamped cleanly to [now-5, now]
        let partial_future = mk_sample(
            PROVIDER_CODEX,
            "s1",
            "gpt-6.3",
            now - Duration::seconds(5),
            now + Duration::seconds(2),
            300,
        );
        let r3 = compute_live_rate(&[partial_future], &[], now);
        assert!((r3.measured_tok_s - 10.0).abs() < 0.1);
        assert!((r3.sessions[0].last_response_tok_s.unwrap() - 60.0).abs() < 0.5);
    }

    #[test]
    fn sparkline_last_point_matches_total_at_rounding_boundary() {
        let now = Utc::now();
        // Exact boundary case: 100 + 150 + 0.5 * 751 = 625.5 / 30 = 20.85
        let samples = vec![
            mk_sample(
                PROVIDER_AGY,
                "a1",
                "gemini-4",
                now - Duration::seconds(20),
                now - Duration::seconds(10),
                100,
            ),
            mk_sample(
                PROVIDER_AGY,
                "a2",
                "gemini-4",
                now - Duration::seconds(20),
                now - Duration::seconds(10),
                150,
            ),
            mk_sample(
                PROVIDER_CODEX,
                "c1",
                "gpt-6.3",
                now - Duration::seconds(40),
                now - Duration::seconds(20),
                751,
            ),
        ];
        let rate = compute_live_rate(&samples, &[], now);
        let total = rate.total_tok_s.unwrap();
        assert_eq!(*rate.sparkline_60s.last().unwrap(), round_1dp(total));
        // Also verify half-value boundary 2.55 (153 tokens half-overlapping 30s window) -> 2.6
        let half_sample = mk_sample(
            PROVIDER_CODEX,
            "c_half",
            "gpt-6.3",
            now - Duration::seconds(40),
            now - Duration::seconds(20),
            153,
        );
        let r_half = compute_live_rate(&[half_sample], &[], now);
        assert_eq!(*r_half.sparkline_60s.last().unwrap(), 2.6);
    }

    #[test]
    fn wall_clock_fallback_sample_counts_confirmed_tokens_but_not_pure_llm_reference() {
        let now = Utc::now();
        let mut wall = mk_sample(
            PROVIDER_GROK,
            "g1",
            "grok-4",
            now - Duration::seconds(20),
            now - Duration::seconds(10),
            600,
        );
        wall.is_pure_llm_duration = false;
        let live = LiveSessionState {
            provider_id: PROVIDER_GROK.into(),
            session_id: "g1".into(),
            turn_id: Some("t2".into()),
            model: Some("grok-4".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(5)),
            last_activity: now,
        };
        let rate = compute_live_rate(&[wall], &[live], now);
        assert!((rate.measured_tok_s - 20.0).abs() < 0.05, "confirmed 30s tokens still count");
        assert_eq!(
            rate.estimated_tok_s, 0.0,
            "wall-clock fallback must not fabricate pure-LLM reference speed"
        );
        assert!(rate.sessions[0].last_response_tok_s.is_none());
    }

    #[test]
    fn short_sub_500ms_sample_conserves_tokens_across_full_and_left_boundary_overlap() {
        let now = Utc::now();
        // 100ms call with 100 tokens ending at now - 1s: normalized to [now-1.5s, now-1.0s] -> full 100/30 = 3.333 tok/s
        let full = mk_sample(
            PROVIDER_CODEX,
            "s1",
            "gpt-6.3",
            now - Duration::milliseconds(1100),
            now - Duration::milliseconds(1000),
            100,
        );
        let r_full = compute_live_rate(&[full], &[], now);
        assert!((r_full.measured_tok_s - (100.0 / 30.0)).abs() < 0.02);

        // Same 100ms call straddling the left boundary (ends at now - 29.75s): normalized [now-30.25s, now-29.75s]
        // overlaps [now-30s, now] by 0.25s (half of 0.5s) -> 50/30 = 1.667 tok/s!
        let left = mk_sample(
            PROVIDER_CODEX,
            "s2",
            "gpt-6.3",
            now - Duration::milliseconds(29_850),
            now - Duration::milliseconds(29_750),
            100,
        );
        let r_left = compute_live_rate(&[left], &[], now);
        assert!((r_left.measured_tok_s - (50.0 / 30.0)).abs() < 0.02);
    }
}
