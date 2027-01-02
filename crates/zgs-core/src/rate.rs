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
/// Exponential recency half-life (seconds) for reference-speed weighting.
const REF_DECAY_HALF_LIFE_SECS: f64 = 180.0;
/// Winsorization ceiling relative to the pool median speed (active when >=3 samples exist).
const REF_OUTLIER_MEDIAN_MULTIPLIER: f64 = 3.0;
/// Empirical Bayes virtual duration (seconds) for shrinking thin-session estimates toward
/// the same `(provider, model)` peer baseline.
const REF_SESSION_PRIOR_SECS: f64 = 25.0;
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

pub const PENDING_MODEL_LABEL: &str = "Pending";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveModelCount {
    /// Compact human-readable model label (e.g. "Neon", "Carbon", "Astra", "Opus"),
    /// or `PENDING_MODEL_LABEL` ("Pending") when `pending` is true.
    pub label: String,
    /// Primary provider ID for color tinting / attribution ("codex", "agy", "claude", "grok").
    pub provider_id: String,
    /// Total in-progress sessions (`generating + tools`).
    pub count: usize,
    pub generating: usize,
    pub tools: usize,
    /// True when the sessions in this bucket do not yet have a resolved model ID
    /// (e.g., first turn awaiting the first planner/assistant response).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRateView {
    pub provider_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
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
    /// In-progress (`generating + tools`) sessions grouped by short model family label.
    #[serde(default)]
    pub active_models: Vec<ActiveModelCount>,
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
    /// Global in-progress (`generating + tools`) sessions grouped by short model family label.
    #[serde(default)]
    pub active_models: Vec<ActiveModelCount>,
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

fn capitalize_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(word.len());
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

fn is_date_like_token(tok: &str) -> bool {
    (tok.len() == 8 || tok.len() == 4) && tok.bytes().all(|b| b.is_ascii_digit())
}

fn is_version_token(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() || is_date_like_token(tok) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_digit() || *b == b'.' || (*b == b'o' && bytes.len() == 2))
}

fn is_noise_suffix(tok: &str) -> bool {
    is_date_like_token(tok)
        || matches!(
            tok,
            "xhigh"
                | "high"
                | "medium"
                | "med"
                | "low"
                | "max"
                | "minimal"
                | "tiered"
                | "preview"
                | "latest"
                | "exp"
                | "experimental"
                | "thinking"
                | "build"
                | "standard"
                | "priority"
                | "flex"
                | "fast"
        )
}

/// Normalize a raw provider/API model ID (e.g. `gemini-4-neon-xhigh`,
/// `gemini-4-carbon-high`, `gpt-6.3-astra`, `claude-opus-4-6`, `grok-4.7-build`)
/// into a compact, human-readable family label (`Neon`, `Carbon`, `Astra`, `Opus`, `Grok-4.7`).
/// Returns `None` when no model ID is known yet.
pub fn short_model_label_opt(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let tail = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
    if tail.is_empty() {
        return None;
    }
    let low = tail.to_ascii_lowercase();
    let tokens: Vec<&str> = low
        .split(['-', '_', ' ', '(', ')', ':', '/'])
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let has = |needle: &str| tokens.contains(&needle);

    // 1. Google Gemini / Antigravity named families
    let is_orch = has("orchestrator");
    if has("neon") {
        return Some(if is_orch { "Orch-Neon".into() } else { "Neon".into() });
    }
    if has("carbon") {
        return Some(if is_orch { "Orch-Carbon".into() } else { "Carbon".into() });
    }
    if has("helium") {
        return Some("Helium".into());
    }
    if has("hydrogen") {
        return Some("Hydrogen".into());
    }
    if is_orch {
        return Some("Orchestrator".into());
    }

    // 2. OpenAI / Codex named families
    if has("astra") {
        return Some("Astra".into());
    }
    if has("sol") {
        return Some("Sol".into());
    }
    if has("luna") {
        return Some("Luna".into());
    }
    if has("terra") {
        return Some("Terra".into());
    }
    if has("spark") {
        return Some("Spark".into());
    }

    // 3. Anthropic / Claude families
    if has("opus") {
        return Some("Opus".into());
    }
    if has("sonnet") {
        return Some("Sonnet".into());
    }
    if has("haiku") {
        return Some("Haiku".into());
    }
    if has("fable") {
        return Some("Fable".into());
    }

    // 4. xAI / Grok families
    if tokens[0] == "grok" {
        if has("code") {
            return Some("Grok-Code".into());
        }
        if let Some(ver) = tokens.iter().skip(1).copied().find(|t| is_version_token(t)) {
            if has("mini") {
                return Some(format!("Grok-{ver}-Mini"));
            }
            if has("fast") {
                return Some(format!("Grok-{ver}-Fast"));
            }
            return Some(format!("Grok-{ver}"));
        }
        return Some("Grok".into());
    }

    // 5. OpenAI numbered GPT / o-series (plus future gpt-<ver>-<codename> auto-detection)
    if tokens[0] == "gpt" {
        if let Some(ver_idx) = tokens.iter().skip(1).position(|t| is_version_token(t)).map(|i| i + 1) {
            let ver = tokens[ver_idx];
            if let Some(&cand) = tokens.get(ver_idx + 1)
                && cand.bytes().all(|b| b.is_ascii_alphabetic())
                && !is_noise_suffix(cand)
                && !matches!(cand, "codex" | "chat" | "turbo" | "mini" | "nano" | "pro")
            {
                return Some(capitalize_word(cand));
            }
            if has("mini") {
                return Some(format!("{ver}-Mini"));
            }
            if has("nano") {
                return Some(format!("{ver}-Nano"));
            }
            return Some(format!("GPT-{ver}"));
        }
        return Some("GPT".into());
    }
    if tokens[0] == "codex" && has("mini") {
        return Some("Codex-Mini".into());
    }
    if matches!(tokens[0], "o1" | "o3" | "o4") {
        if has("pro") {
            return Some(format!("{}-Pro", tokens[0]));
        }
        if has("mini") {
            return Some(format!("{}-Mini", tokens[0]));
        }
        return Some(tokens[0].to_string());
    }

    // 6. Numbered Gemini / future gemini-<ver>-<codename> auto-detection
    if tokens[0] == "gemini" {
        if let Some(ver_idx) = tokens.iter().skip(1).position(|t| is_version_token(t)).map(|i| i + 1) {
            let ver = tokens[ver_idx];
            if let Some(&cand) = tokens.get(ver_idx + 1)
                && cand.bytes().all(|b| b.is_ascii_alphabetic())
                && !is_noise_suffix(cand)
                && !matches!(cand, "pro" | "flash" | "lite" | "ultra" | "nano")
            {
                return Some(capitalize_word(cand));
            }
            if has("flash") && has("lite") {
                return Some(format!("G{ver}-Lite"));
            }
            if has("flash") {
                return Some(format!("G{ver}-Flash"));
            }
            if has("pro") {
                return Some(format!("G{ver}-Pro"));
            }
            return Some(format!("Gemini-{ver}"));
        }
        if has("flash") && has("lite") {
            return Some("Flash-Lite".into());
        }
        if has("flash") {
            return Some("Flash".into());
        }
        if has("pro") {
            return Some("Gemini-Pro".into());
        }
        return Some("Gemini".into());
    }

    // 7. Generic fallback: strip trailing noise/effort/date segments while preserving identity
    let mut raw_parts: Vec<&str> = tail
        .split('-')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    while raw_parts.len() > 1
        && raw_parts
            .last()
            .is_some_and(|p| is_noise_suffix(&p.to_ascii_lowercase()))
    {
        raw_parts.pop();
    }
    let cleaned = raw_parts.join("-");
    if cleaned.is_empty() { None } else { Some(cleaned) }
}

/// Normalize a raw provider/API model ID into a compact label, falling back to
/// `provider_display_name(provider_id)` when no model is known yet.
pub fn short_model_label(raw: Option<&str>, provider_id: &str) -> String {
    short_model_label_opt(raw).unwrap_or_else(|| provider_display_name(provider_id).to_string())
}

fn sort_active_models(models: &mut [ActiveModelCount]) {
    models.sort_by(|a, b| {
        a.pending
            .cmp(&b.pending)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| b.generating.cmp(&a.generating))
            .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
            .then_with(|| a.label.cmp(&b.label))
    });
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SampleDedupKey<'a> {
    Keyed(&'a str, &'a str, &'a str),
    ByEnd(&'a str, &'a str, i64),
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
    fn prune_before(&mut self, cutoff: i64) {
        let mut carry = 0.0;
        let mut popped = false;
        while self.changes.first_key_value().is_some_and(|(&t, _)| t < cutoff) {
            if let Some((_, delta)) = self.changes.pop_first() {
                carry += delta;
                popped = true;
            }
        }
        if !popped {
            return;
        }
        if self.changes.is_empty() {
            return;
        }
        // Derive active rate from conservation of future deltas so repeated f64
        // folding cannot accumulate residual drift.
        let conserved = -self.changes.values().sum::<f64>();
        let effective = if carry.abs() < 1e-12 || conserved.abs() < 1e-12 {
            0.0
        } else {
            conserved.max(0.0)
        };
        if effective != 0.0 {
            *self.changes.entry(cutoff).or_default() += effective;
        }
    }

    pub fn add(&mut self, sample: &ResponseSample, now: DateTime<Utc>) {
        let cutoff = now.timestamp_millis() - SAMPLE_HORIZON_SECS * 1000;
        let end = sample.end.timestamp_millis();
        if end <= cutoff {
            return;
        }
        self.prune_before(cutoff);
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
        self.prune_before(origin - 1000);
        if self.changes.is_empty() {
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
    let oldest = now - Duration::minutes(SAMPLE_RETAIN_MINUTES);
    let samples = raw_samples.iter().filter(|s| s.end >= oldest).cloned().collect();
    compute_rate_with_history(samples, raw_sessions, &[], now)
}

pub(crate) fn compute_rate_with_history(
    mut samples: Vec<ResponseSample>,
    raw_sessions: &[LiveSessionState],
    folded: &[FoldedContribution],
    now: DateTime<Utc>,
) -> LiveOutputRate {
    let window_secs = RATE_WINDOW_SECONDS as f64;
    let window_start = now - Duration::seconds(RATE_WINDOW_SECONDS);
    let spark_cutoff = now - Duration::seconds(SAMPLE_HORIZON_SECS);
    let retain_cutoff = now - Duration::minutes(SAMPLE_RETAIN_MINUTES);

    // The scanner hands over its scratch vector. Normalize in place and keep
    // only indices in the dedup table, preserving the input order on ties.
    samples.retain_mut(|s| {
        if s.end < retain_cutoff {
            return false;
        }
        let Some((start, end)) = normalize_sample_window(s.start, s.end, s.output_tokens, now) else {
            return false;
        };
        s.start = start;
        s.end = end;
        true
    });
    let mut keep = vec![true; samples.len()];
    let mut winners = BTreeMap::<SampleDedupKey<'_>, usize>::new();
    for (i, s) in samples.iter().enumerate() {
        let key = match s.sample_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => SampleDedupKey::Keyed(&s.provider_id, &s.session_id, k),
            None => SampleDedupKey::ByEnd(&s.provider_id, &s.session_id, s.end.timestamp_millis()),
        };
        let index = winners.entry(key).or_insert(i);
        if *index != i {
            let prior = &samples[*index];
            if (s.end, s.output_tokens) >= (prior.end, prior.output_tokens) {
                keep[*index] = false;
                *index = i;
            } else {
                keep[i] = false;
            }
        }
    }
    drop(winners);
    let mut flags = keep.into_iter();
    samples.retain(|_| flags.next().unwrap_or(false));
    // Only confirmed pure-LLM duration samples feed reference speed estimation.
    let mut samples_desc: Vec<&ResponseSample> =
        samples.iter().filter(|s| s.output_tokens > 0 && s.is_pure_llm_duration).collect();
    samples_desc.sort_by_key(|s| std::cmp::Reverse(s.end));

    // Deduplicate sessions by (provider, session_id), keeping freshest activity.
    let mut sess_map: HashMap<(&str, &str), &LiveSessionState> = HashMap::new();
    for s in raw_sessions {
        let key = (s.provider_id.as_str(), s.session_id.as_str());
        match sess_map.get(&key) {
            Some(prev) if prev.last_activity >= s.last_activity => {}
            _ => {
                sess_map.insert(key, s);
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
    struct SessionAcc<'a> {
        confirmed_tok_s: f64,
        latest_sample: Option<&'a ResponseSample>,
        latest_end: Option<DateTime<Utc>>,
    }
    let mut per_session: HashMap<(&str, &str), SessionAcc<'_>> = HashMap::new();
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

        let key = (sample.provider_id.as_str(), sample.session_id.as_str());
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
            acc.latest_sample = Some(sample);
        }
    }

    for old in folded {
        if let Some(acc) = per_session.get_mut(&(old.provider.as_str(), old.session.as_str())) {
            acc.confirmed_tok_s += old.points[SPARKLINE_SECONDS - 1];
        }
    }

    // Build session views for every session with window activity, recent response, or active phase.
    let mut all_keys: Vec<_> = per_session.keys().chain(sess_map.keys()).copied().collect();
    all_keys.sort();
    all_keys.dedup();

    let mut sessions_out = Vec::new();
    let mut provider_confirmed: HashMap<String, f64> = HashMap::new();
    let mut provider_estimated: HashMap<String, f64> = HashMap::new();
    let mut provider_latest_at: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut provider_latest_speed: HashMap<String, (DateTime<Utc>, f64)> = HashMap::new();
    let mut in_flight_intervals: Vec<InFlightInterval> = Vec::new();
    type ModelBucketKey = (bool, String);
    type GlobalModelCounts = BTreeMap<ModelBucketKey, (usize, usize, BTreeMap<String, usize>)>;
    type ProviderModelCounts = HashMap<String, BTreeMap<ModelBucketKey, (usize, usize)>>;

    // Active (generating + tools) session counts grouped by `(pending, short_label)` globally and per provider.
    let mut global_model_counts: GlobalModelCounts = BTreeMap::new();
    let mut provider_model_counts: ProviderModelCounts = HashMap::new();

    for key in all_keys {
        let acc = per_session.get(&key);
        let live = sess_map.get(&key);
        let confirmed_tok_s = acc.map(|a| a.confirmed_tok_s).unwrap_or(0.0);
        let latest = acc.and_then(|a| a.latest_sample);
        let active_live =
            live.filter(|s| s.last_activity >= phase_cutoff && s.last_activity <= now + Duration::seconds(5));
        let phase = active_live.map(|s| s.phase.clone()).unwrap_or_else(|| "idle".to_string());
        let resolved_model = live
            .and_then(|s| s.model.as_deref())
            .or_else(|| latest.and_then(|ls| ls.model.as_deref()))
            .map(str::trim)
            .filter(|m| !m.is_empty());

        if let Some(s) = active_live {
            let is_gen = s.phase == "generating";
            let is_tools = s.phase == "tools";
            if is_gen || is_tools {
                let bucket_key = match short_model_label_opt(resolved_model) {
                    Some(label) => (false, label),
                    None => (true, PENDING_MODEL_LABEL.to_string()),
                };
                let g = global_model_counts.entry(bucket_key.clone()).or_default();
                if is_gen {
                    g.0 += 1;
                } else {
                    g.1 += 1;
                }
                *g.2.entry(key.0.to_owned()).or_default() += 1;

                let p = provider_model_counts
                    .entry(key.0.to_owned())
                    .or_default()
                    .entry(bucket_key)
                    .or_default();
                if is_gen {
                    p.0 += 1;
                } else {
                    p.1 += 1;
                }
            }
        }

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
                if let Some(ref_spd) = estimate_reference_speed(key.0, key.1, model, &samples_desc, now) {
                    let silence = (now - s.last_activity).num_milliseconds() as f64 / 1000.0;
                    let confidence = in_flight_confidence(silence);
                    if confidence > 0.0 {
                        let ov = overlap_secs(window_start, now, est_start, now);
                        if ov > 0.0 {
                            estimated_tok_s = ref_spd * confidence * (ov / window_secs);
                        }
                    }
                    in_flight_intervals.push(InFlightInterval {
                        provider_id: key.0.to_owned(),
                        start: est_start,
                        last_activity: s.last_activity,
                        ref_speed: ref_spd,
                    });
                }
            }
        }

        let window_tok_s = confirmed_tok_s + estimated_tok_s;

        if confirmed_tok_s > 0.0 {
            *provider_confirmed.entry(key.0.to_owned()).or_default() += confirmed_tok_s;
        }
        if estimated_tok_s > 0.0 {
            *provider_estimated.entry(key.0.to_owned()).or_default() += estimated_tok_s;
        }
        if let Some(ls) = latest {
            if ls.end >= window_start {
                provider_latest_at
                    .entry(key.0.to_owned())
                    .and_modify(|t| {
                        if ls.end > *t {
                            *t = ls.end;
                        }
                    })
                    .or_insert(ls.end);
            }
            let spd = ls.avg_tok_per_sec();
            provider_latest_speed
                .entry(key.0.to_owned())
                .and_modify(|cur| {
                    if ls.end > cur.0 {
                        *cur = (ls.end, spd);
                    }
                })
                .or_insert((ls.end, spd));
        }

        if window_tok_s > 0.0 || phase != "idle" || latest.is_some() {
            sessions_out.push(SessionRateView {
                provider_id: key.0.to_owned(),
                session_id: key.1.to_owned(),
                turn_id: live
                    .and_then(|s| s.turn_id.clone())
                    .or_else(|| latest.and_then(|s| s.turn_id.clone())),
                model: resolved_model.map(str::to_owned),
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
            let mut prov_models: Vec<ActiveModelCount> = provider_model_counts
                .remove(&pid)
                .unwrap_or_default()
                .into_iter()
                .map(|((pending, label), (generating, tools))| ActiveModelCount {
                    label,
                    provider_id: pid.clone(),
                    count: generating + tools,
                    generating,
                    tools,
                    pending,
                })
                .collect();
            sort_active_models(&mut prov_models);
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
                active_models: prov_models,
                provider_id: pid,
            }
        })
        .collect();
    providers.sort_by(|a, b| {
        b.window_tok_s
            .total_cmp(&a.window_tok_s)
            .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
    });

    let mut active_models: Vec<ActiveModelCount> = global_model_counts
        .into_iter()
        .map(|((pending, label), (generating, tools, by_prov))| {
            let primary_provider = by_prov
                .into_iter()
                .max_by(|(p1, c1), (p2, c2)| {
                    c1.cmp(c2).then_with(|| provider_order(p2).cmp(&provider_order(p1)))
                })
                .map(|(p, _)| p)
                .unwrap_or_default();
            ActiveModelCount {
                label,
                provider_id: primary_provider,
                count: generating + tools,
                generating,
                tools,
                pending,
            }
        })
        .collect();
    sort_active_models(&mut active_models);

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
        active_models,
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

/// Compute the weighted median of `(value, weight)` pairs with exact midpoint interpolation
/// when cumulative weight lands exactly on `0.5 * total_weight`.
fn weighted_median(mut pairs: Vec<(f64, f64)>) -> f64 {
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w: f64 = pairs.iter().map(|(_, w)| *w).sum();
    if !total_w.is_finite() || total_w <= 0.0 {
        return pairs[pairs.len() / 2].0;
    }
    let half = 0.5 * total_w;
    let mut cum = 0.0;
    for i in 0..pairs.len() {
        cum += pairs[i].1;
        if cum > half + 1e-12 {
            return pairs[i].0;
        }
        if (cum - half).abs() <= 1e-12 {
            return if i + 1 < pairs.len() {
                0.5 * (pairs[i].0 + pairs[i + 1].0)
            } else {
                pairs[i].0
            };
        }
    }
    pairs.last().map(|(v, _)| *v).unwrap_or(0.0)
}

/// Robust, recency-weighted reference speed (tok/s) for a generating session, using:
/// - Exponential time-decay weights (`half_life = 180s`) so fresher calls adapt smoothly.
/// - Decayed-duration-weighted median Winsorization (`<= 3x weighted_median` when `>= 3` samples
///   exist) so short TTFT-bound tool steps never crush legitimate long code-gen calls, while
///   single distorted fallback spikes cannot hijack in-flight estimation up to `500 tok/s`.
/// - Empirical Bayes shrinkage toward the same `(provider, model)` peer baseline (scaled by peer
///   recency so stale peer calls never outweigh a fresh session call) when the session has `< 25s`
///   of recent LLM duration, preferring:
///   1) Same session + same model (last 15 min, up to 8 samples; blended with peer prior if thin)
///   2) Same provider + same model across sessions (last 30 min, up to 16 samples)
///   3) Same session (any model, last 15 min, up to 8 samples)
///   4) Same provider across sessions (last 30 min, up to 16 samples)
fn estimate_reference_speed(
    provider_id: &str,
    session_id: &str,
    model: Option<&str>,
    samples_desc: &[&ResponseSample],
    now: DateTime<Utc>,
) -> Option<f64> {
    let model_norm = model.map(str::trim).filter(|m| !m.is_empty());
    let sess_cutoff = now - Duration::minutes(15);

    // Returns `(weighted_output, weighted_duration, max_decay)` in decayed seconds for the pool.
    let pool_stats = |pred: &dyn Fn(&ResponseSample) -> bool, max_n: usize| -> Option<(f64, f64, f64)> {
        for strict in [true, false] {
            let mut picked: Vec<(&ResponseSample, f64, f64, f64)> = Vec::new();
            for &s in samples_desc {
                if !pred(s) {
                    continue;
                }
                let dur = s.duration_secs();
                if strict && (s.output_tokens < PREFERRED_REF_MIN_TOKENS || dur < PREFERRED_REF_MIN_SECS) {
                    continue;
                }
                let age_secs = ((now - s.end).num_milliseconds() as f64 / 1000.0).max(0.0);
                let decay = 0.5_f64.powf(age_secs / REF_DECAY_HALF_LIFE_SECS);
                picked.push((s, dur, s.output_tokens as f64 / dur, decay));
                if picked.len() >= max_n {
                    break;
                }
            }
            if picked.is_empty() {
                continue;
            }
            let winsor_cap = if picked.len() >= 3 {
                let wmed = weighted_median(
                    picked.iter().map(|(_, dur, spd, decay)| (*spd, *dur * *decay)).collect(),
                );
                (wmed * REF_OUTLIER_MEDIAN_MULTIPLIER).clamp(10.0, MAX_REFERENCE_SPEED_TOK_S)
            } else {
                MAX_REFERENCE_SPEED_TOK_S
            };
            let mut out_sum = 0.0f64;
            let mut dur_sum = 0.0f64;
            let mut max_decay = 0.0f64;
            for (s, dur, _, decay) in picked {
                let eff_out = (s.output_tokens as f64).min(winsor_cap * dur);
                out_sum += eff_out * decay;
                dur_sum += dur * decay;
                if decay > max_decay {
                    max_decay = decay;
                }
            }
            if dur_sum > 0.0 && out_sum > 0.0 {
                return Some((out_sum, dur_sum, max_decay));
            }
        }
        None
    };

    let to_speed = |(out_sum, dur_sum, _): (f64, f64, f64)| -> Option<f64> {
        let spd = (out_sum / dur_sum).clamp(0.0, MAX_REFERENCE_SPEED_TOK_S);
        (spd.is_finite() && spd > 0.0).then_some(spd)
    };

    if let Some(m) = model_norm {
        if let Some((so, sd, _)) = pool_stats(
            &|s| {
                s.provider_id == provider_id
                    && s.session_id == session_id
                    && s.end >= sess_cutoff
                    && s.model.as_deref().is_some_and(|sm| sm.eq_ignore_ascii_case(m))
            },
            8,
        ) {
            // Shrink thin/stale session estimates toward the same `(provider, model)` peer baseline
            // scaled by peer recency (`pd * peer_max_decay`) so stale peer calls never outweigh
            // a fresh active-session call.
            if sd < REF_SESSION_PRIOR_SECS
                && let Some((po, pd, peer_max_decay)) = pool_stats(
                    &|s| {
                        s.provider_id == provider_id
                            && s.session_id != session_id
                            && s.model.as_deref().is_some_and(|sm| sm.eq_ignore_ascii_case(m))
                    },
                    16,
                )
            {
                let prior_spd = (po / pd).clamp(0.0, MAX_REFERENCE_SPEED_TOK_S);
                let eff_peer_dur = pd * peer_max_decay;
                let prior_w = (REF_SESSION_PRIOR_SECS - sd).min(eff_peer_dur).max(0.0);
                let blended = ((so + prior_spd * prior_w) / (sd + prior_w))
                    .clamp(0.0, MAX_REFERENCE_SPEED_TOK_S);
                if blended.is_finite() && blended > 0.0 {
                    return Some(blended);
                }
            }
            return to_speed((so, sd, 1.0));
        }
        if let Some(stats) = pool_stats(
            &|s| {
                s.provider_id == provider_id && s.model.as_deref().is_some_and(|sm| sm.eq_ignore_ascii_case(m))
            },
            16,
        ) {
            return to_speed(stats);
        }
    }
    if let Some(stats) =
        pool_stats(&|s| s.provider_id == provider_id && s.session_id == session_id && s.end >= sess_cutoff, 8)
    {
        return to_speed(stats);
    }
    pool_stats(&|s| s.provider_id == provider_id, 16).and_then(to_speed)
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

    #[test]
    fn short_model_label_maps_codenames_families_and_fallbacks_cleanly() {
        for (raw, prov, expected) in [
            (Some("gemini-4-neon-xhigh"), PROVIDER_AGY, "Neon"),
            (Some("gemini-4-neon-high"), PROVIDER_AGY, "Neon"),
            (Some("Gemini Neon (XHigh)"), PROVIDER_AGY, "Neon"),
            (Some("gemini-4-carbon-medium"), PROVIDER_AGY, "Carbon"),
            (Some("gemini-4-helium-high"), PROVIDER_AGY, "Helium"),
            (Some("gemini-4-hydrogen-tiered-high"), PROVIDER_AGY, "Hydrogen"),
            (Some("Orchestrator (Neon)"), PROVIDER_AGY, "Orch-Neon"),
            (Some("gemini-3.1-pro-preview"), PROVIDER_AGY, "G3.1-Pro"),
            (Some("gemini-2.5-flash"), PROVIDER_AGY, "G2.5-Flash"),
            (Some("gemini-5-argon-xhigh"), PROVIDER_AGY, "Argon"),
            (Some("gpt-6.3-astra"), PROVIDER_CODEX, "Astra"),
            (Some("openai/gpt-6.3-astra-max"), PROVIDER_CODEX, "Astra"),
            (Some("gpt-6.2-sol"), PROVIDER_CODEX, "Sol"),
            (Some("gpt-6-luna"), PROVIDER_CODEX, "Luna"),
            (Some("gpt-5.6-terra"), PROVIDER_CODEX, "Terra"),
            (Some("gpt-5.3-codex-spark"), PROVIDER_CODEX, "Spark"),
            (Some("gpt-5.4"), PROVIDER_CODEX, "GPT-5.4"),
            (Some("gpt-5.4-mini"), PROVIDER_CODEX, "5.4-Mini"),
            (Some("gpt-5.3-codex"), PROVIDER_CODEX, "GPT-5.3"),
            (Some("gpt-7.0-nova"), PROVIDER_CODEX, "Nova"),
            (Some("o3-pro"), PROVIDER_CODEX, "o3-Pro"),
            (Some("o4-mini"), PROVIDER_CODEX, "o4-Mini"),
            (Some("claude-opus-4-6"), PROVIDER_CLAUDE, "Opus"),
            (Some("claude-sonnet-4-6"), PROVIDER_CLAUDE, "Sonnet"),
            (Some("claude-haiku-4-5-20251001"), PROVIDER_CLAUDE, "Haiku"),
            (Some("opus"), PROVIDER_CLAUDE, "Opus"),
            (Some("grok-4"), PROVIDER_GROK, "Grok-4"),
            (Some("grok-4.7-build"), PROVIDER_GROK, "Grok-4.7"),
            (Some("grok-code-fast-1"), PROVIDER_GROK, "Grok-Code"),
            (Some("example"), PROVIDER_CODEX, "example"),
            (None, PROVIDER_CODEX, "Codex"),
            (Some("  "), PROVIDER_AGY, "AGY"),
        ] {
            assert_eq!(short_model_label(raw, prov), expected, "raw={raw:?} prov={prov}");
        }
    }

    #[test]
    fn active_models_aggregate_generating_and_tools_globally_and_per_provider() {
        let now = Utc::now();
        let mk_live = |prov: &str, sid: &str, model: Option<&str>, phase: &str, age_s: i64| LiveSessionState {
            provider_id: prov.into(),
            session_id: sid.into(),
            turn_id: Some("t1".into()),
            model: model.map(str::to_owned),
            phase: phase.into(),
            phase_started_at: Some(now - Duration::seconds(age_s + 5)),
            last_activity: now - Duration::seconds(age_s),
        };
        let sessions = vec![
            mk_live(PROVIDER_CODEX, "c1", Some("gpt-6.3-astra"), "generating", 2),
            mk_live(PROVIDER_CODEX, "c2", Some("gpt-6.3-astra"), "generating", 4),
            mk_live(PROVIDER_CODEX, "c3", Some("gpt-6.3-astra"), "tools", 5),
            mk_live(PROVIDER_AGY, "a1", Some("gemini-4-neon-xhigh"), "generating", 3),
            mk_live(PROVIDER_AGY, "a2", Some("gemini-4-neon-high"), "generating", 6),
            mk_live(PROVIDER_AGY, "a3", Some("gemini-4-carbon-high"), "tools", 7),
            // Stale (>180s) and idle sessions MUST NOT be counted as in-progress!
            mk_live(PROVIDER_AGY, "a_stale", Some("gemini-4-helium-high"), "generating", 190),
            mk_live(PROVIDER_CLAUDE, "cl_idle", Some("claude-opus-4-6"), "idle", 1),
        ];
        let rate = compute_live_rate(&[], &sessions, now);
        assert_eq!(rate.generating_count, 4);
        assert_eq!(rate.tools_count, 2);
        assert_eq!(
            rate.active_models,
            vec![
                ActiveModelCount {
                    label: "Astra".into(),
                    provider_id: PROVIDER_CODEX.into(),
                    count: 3,
                    generating: 2,
                    tools: 1,
                    pending: false,
                },
                ActiveModelCount {
                    label: "Neon".into(),
                    provider_id: PROVIDER_AGY.into(),
                    count: 2,
                    generating: 2,
                    tools: 0,
                    pending: false,
                },
                ActiveModelCount {
                    label: "Carbon".into(),
                    provider_id: PROVIDER_AGY.into(),
                    count: 1,
                    generating: 0,
                    tools: 1,
                    pending: false,
                },
            ]
        );
        let agy = rate.providers.iter().find(|p| p.provider_id == PROVIDER_AGY).unwrap();
        assert_eq!(agy.active_models.len(), 2);
        assert_eq!(agy.active_models[0].label, "Neon");
        assert_eq!(agy.active_models[0].count, 2);
        assert_eq!(agy.active_models[1].label, "Carbon");
        assert_eq!(agy.active_models[1].count, 1);
        let codex = rate.providers.iter().find(|p| p.provider_id == PROVIDER_CODEX).unwrap();
        assert_eq!(codex.active_models.len(), 1);
        assert_eq!(codex.active_models[0].label, "Astra");
        assert_eq!(codex.active_models[0].count, 3);
        // Sum invariant across global and per-provider lists
        assert_eq!(
            rate.active_models.iter().map(|m| m.count).sum::<usize>(),
            rate.generating_count + rate.tools_count
        );
        for p in &rate.providers {
            assert_eq!(p.active_models.iter().map(|m| m.count).sum::<usize>(), p.generating + p.tools);
        }
    }

    #[test]
    fn active_models_group_unknown_sessions_as_pending_sorted_last_with_compat_json() {
        let now = Utc::now();
        let mk_live = |prov: &str, sid: &str, model: Option<&str>, phase: &str| LiveSessionState {
            provider_id: prov.into(),
            session_id: sid.into(),
            turn_id: Some("t1".into()),
            model: model.map(str::to_owned),
            phase: phase.into(),
            phase_started_at: Some(now - Duration::seconds(5)),
            last_activity: now - Duration::seconds(1),
        };
        let sessions = vec![
            mk_live(PROVIDER_AGY, "a-known", Some("gemini-4-neon-xhigh"), "generating"),
            // More pending sessions than known sessions: pending MUST still sort last!
            mk_live(PROVIDER_AGY, "a-p1", None, "generating"),
            mk_live(PROVIDER_AGY, "a-p2", Some("   "), "generating"),
            mk_live(PROVIDER_CLAUDE, "cl-p1", None, "tools"),
        ];
        let rate = compute_live_rate(&[], &sessions, now);
        assert_eq!(rate.generating_count, 3);
        assert_eq!(rate.tools_count, 1);
        assert_eq!(
            rate.active_models,
            vec![
                ActiveModelCount {
                    label: "Neon".into(),
                    provider_id: PROVIDER_AGY.into(),
                    count: 1,
                    generating: 1,
                    tools: 0,
                    pending: false,
                },
                ActiveModelCount {
                    label: PENDING_MODEL_LABEL.into(),
                    provider_id: PROVIDER_AGY.into(),
                    count: 3,
                    generating: 2,
                    tools: 1,
                    pending: true,
                },
            ]
        );
        // Known model JSON omits `pending` for backwards compatibility; pending bucket sets `pending: true`.
        let known_json = serde_json::to_value(&rate.active_models[0]).unwrap();
        assert!(known_json.get("pending").is_none());
        let pending_json = serde_json::to_value(&rate.active_models[1]).unwrap();
        assert_eq!(pending_json.get("pending").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(pending_json.get("label").and_then(|v| v.as_str()), Some("Pending"));

        // Per-provider pending attribution stays exact so UI can display "(AGY 2/Claude 1)".
        let agy = rate.providers.iter().find(|p| p.provider_id == PROVIDER_AGY).unwrap();
        assert_eq!(agy.active_models.len(), 2);
        assert!(!agy.active_models[0].pending);
        assert!(agy.active_models[1].pending);
        assert_eq!(agy.active_models[1].count, 2);
        let claude = rate.providers.iter().find(|p| p.provider_id == PROVIDER_CLAUDE).unwrap();
        assert_eq!(claude.active_models.len(), 1);
        assert!(claude.active_models[0].pending);
        assert_eq!(claude.active_models[0].count, 1);
        assert_eq!(
            rate.active_models.iter().map(|m| m.count).sum::<usize>(),
            rate.generating_count + rate.tools_count
        );
    }

    #[test]
    fn reference_speed_winsorizes_extreme_outlier_and_shrinks_thin_session_to_model_prior() {
        let now = Utc::now();
        // 1) Winsorization: 3 normal 100 tok/s calls + 1 bogus 2000 tok/s spike (20,000 tok in 10s).
        // Without Winsorization: 23,000 / 40s = 575 -> clamped to 500 tok/s.
        // With 3x-median Winsorization (median=100, cap=300): spike capped to 3,000 tok -> ~150 tok/s!
        let samples = vec![
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(80), now - Duration::seconds(70), 1000),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(65), now - Duration::seconds(55), 1000),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(50), now - Duration::seconds(40), 1000),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(35), now - Duration::seconds(25), 20_000),
        ];
        let live = vec![LiveSessionState {
            provider_id: PROVIDER_AGY.into(),
            session_id: "s1".into(),
            turn_id: Some("t1".into()),
            model: Some("gemini-4-neon-xhigh".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(25)),
            last_activity: now - Duration::seconds(1),
        }];
        let rate = compute_live_rate(&samples, &live, now);
        // Estimate covers 25s of the 30s window -> ref_spd = estimated_tok_s * 30 / 25
        let implied_ref = rate.estimated_tok_s * 30.0 / 25.0;
        assert!(
            implied_ref > 120.0 && implied_ref < 200.0,
            "Winsorized ref speed should stay near ~150 tok/s instead of hitting 500 (got {implied_ref:.1})"
        );

        // 2) Empirical Bayes shrinkage: thin session `s_thin` has 1 short 100-tok/10s (10 tok/s) call,
        // while peer session `s_peer` has 30s of 100 tok/s calls on the same model.
        let eb_samples = vec![
            mk_sample(PROVIDER_AGY, "s_peer", "gemini-4-neon-xhigh", now - Duration::seconds(90), now - Duration::seconds(60), 3000),
            mk_sample(PROVIDER_AGY, "s_thin", "gemini-4-neon-xhigh", now - Duration::seconds(50), now - Duration::seconds(40), 100),
        ];
        let eb_live = vec![LiveSessionState {
            provider_id: PROVIDER_AGY.into(),
            session_id: "s_thin".into(),
            turn_id: Some("t2".into()),
            model: Some("gemini-4-neon-xhigh".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(30)),
            last_activity: now - Duration::seconds(1),
        }];
        let eb_rate = compute_live_rate(&eb_samples, &eb_live, now);
        assert!(
            eb_rate.estimated_tok_s > 50.0 && eb_rate.estimated_tok_s < 85.0,
            "thin session should shrink smoothly toward 100 tok/s model prior (got {:.1})",
            eb_rate.estimated_tok_s
        );
    }

    #[test]
    fn weighted_median_preserves_long_codegen_calls_and_stale_peers_do_not_overpower_fresh_session() {
        let now = Utc::now();
        // P0-1a: 3 short tool calls (~12 tok/s, 3s each) + 2 long codegen calls (171 tok/s, 35s each).
        // Duration-weighted median is 171 tok/s (NOT unweighted 14 tok/s!), so real codegen calls are never crushed!
        let mix_samples = vec![
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(115), now - Duration::seconds(80), 6000),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(78), now - Duration::seconds(43), 6000),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(42), now - Duration::seconds(39), 36),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(38), now - Duration::seconds(35), 36),
            mk_sample(PROVIDER_AGY, "s1", "gemini-4-neon-xhigh", now - Duration::seconds(34), now - Duration::seconds(31), 42),
        ];
        let mix_live = vec![LiveSessionState {
            provider_id: PROVIDER_AGY.into(),
            session_id: "s1".into(),
            turn_id: Some("t1".into()),
            model: Some("gemini-4-neon-xhigh".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(30)),
            last_activity: now - Duration::seconds(1),
        }];
        let mix_rate = compute_live_rate(&mix_samples, &mix_live, now);
        assert!(
            mix_rate.estimated_tok_s > 130.0,
            "duration-weighted median must not let short tool steps crush long codegen speed (got {:.1})",
            mix_rate.estimated_tok_s
        );

        // P0-1b: exact midpoint interpolation on even-weight split [50, 55, 600, 800] -> 327.5 (not 600)
        assert!((weighted_median(vec![(50.0, 10.0), (55.0, 10.0), (600.0, 10.0), (800.0, 10.0)]) - 327.5).abs() < 1e-6);

        // P2-2: 16 stale 15-minute-old peer calls at 200 tok/s must NOT overpower a fresh 10s call at 40 tok/s!
        let mut stale_peer_samples = Vec::new();
        for i in 0..16 {
            let end = now - Duration::seconds(900 + i * 2);
            stale_peer_samples.push(mk_sample(
                PROVIDER_AGY,
                &format!("peer-{i}"),
                "gemini-4-neon-xhigh",
                end - Duration::seconds(60),
                end,
                12_000, // 200 tok/s
            ));
        }
        stale_peer_samples.push(mk_sample(
            PROVIDER_AGY,
            "fresh-s",
            "gemini-4-neon-xhigh",
            now - Duration::seconds(45),
            now - Duration::seconds(35),
            400, // 40 tok/s, fresh
        ));
        let fresh_live = vec![LiveSessionState {
            provider_id: PROVIDER_AGY.into(),
            session_id: "fresh-s".into(),
            turn_id: Some("t2".into()),
            model: Some("gemini-4-neon-xhigh".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(30)),
            last_activity: now - Duration::seconds(1),
        }];
        let fresh_rate = compute_live_rate(&stale_peer_samples, &fresh_live, now);
        assert!(
            fresh_rate.estimated_tok_s < 65.0,
            "15-minute-old peer calls must not outweigh a fresh 40 tok/s session call (got {:.1})",
            fresh_rate.estimated_tok_s
        );
    }
}
