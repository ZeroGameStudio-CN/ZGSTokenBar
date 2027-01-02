use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::paths::{AppPaths, atomic_write_locked};
use crate::providers::{PreviousResetInfo, QuotaCard, QuotaWindow};
use crate::scanner::parse_ts;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PaceInfo {
    /// "safe" | "warning" | "exhausted" | "weekly_blocked"
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_remaining_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours_to_empty: Option<f64>,
    pub label_zh: String,
    pub label_en: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaRateSample {
    pub captured_at: DateTime<Utc>,
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
}

pub const QUOTA_RATE_HISTORY_VERSION: u8 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaRateHistory {
    #[serde(default)]
    pub version: u8,
    #[serde(default)]
    pub series: HashMap<String, Vec<QuotaRateSample>>,
    #[serde(skip)]
    write_protected: bool,
}

impl Default for QuotaRateHistory {
    fn default() -> Self {
        Self {
            version: QUOTA_RATE_HISTORY_VERSION,
            series: HashMap::new(),
            write_protected: false,
        }
    }
}

fn is_rate_cycle_edge(a: &QuotaRateSample, b: &QuotaRateSample) -> bool {
    // Idle 0% -> 0% rolling timestamps (e.g. AGY 5h rolling `resets_at = now + 5h`) are NOT
    // real consumption cycle boundaries and must not defeat multi-resolution compaction.
    if a.used_percent < 1.0 && b.used_percent < 1.0 {
        return false;
    }
    match (a.resets_at, b.resets_at) {
        (Some(ar), Some(br)) => {
            (br - ar).num_minutes().abs() >= 20 || b.used_percent + 5.0 < a.used_percent
        }
        (None, Some(_)) | (Some(_), None) => true,
        (None, None) => b.used_percent + 5.0 < a.used_percent,
    }
}

fn compact_rate_pass(
    vec: &[QuotaRateSample],
    now: DateTime<Utc>,
    recent_min_dt: i64,
    allow_jump_substep: bool,
) -> Vec<QuotaRateSample> {
    if vec.len() <= 2 {
        return vec.to_vec();
    }
    let mut kept = Vec::with_capacity(vec.len().min(420));
    kept.push(vec[0].clone());
    for i in 1..vec.len() - 1 {
        let s = &vec[i];
        let Some(prev) = kept.last() else {
            continue;
        };
        let next = &vec[i + 1];
        if s.captured_at <= prev.captured_at {
            continue;
        }
        let edge = is_rate_cycle_edge(prev, s) || is_rate_cycle_edge(s, next);
        let dt = (s.captured_at - prev.captured_at).num_seconds();
        let age = (now - s.captured_at).num_seconds().max(0);
        let keep = if edge {
            true
        } else if age <= 6 * 3600 {
            dt >= recent_min_dt
                || (allow_jump_substep
                    && dt >= 30
                    && (s.used_percent - prev.used_percent).abs() >= 0.5)
        } else if age <= 48 * 3600 {
            dt >= 1800
        } else {
            dt >= 7200
        };
        if keep {
            kept.push(s.clone());
        }
    }
    if let Some(last) = vec.last() {
        if kept.last().is_none_or(|p| last.captured_at > p.captured_at) {
            kept.push(last.clone());
        } else if let Some(tail) = kept.last_mut() {
            *tail = last.clone();
        }
    }
    kept
}

fn same_rate_cycle_reset(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> bool {
    match (a, b) {
        (Some(ar), Some(br)) => (br - ar).num_minutes().abs() < 20,
        _ => false,
    }
}

/// Strip transient same-cycle glitches from persisted rate history:
/// 1) Stale-replica downward snap-back dips (`1..=4` samples dropping `>= 5%` and snapping back
///    to `>= prev - 5%` via a `>= 5%` upward jump within `<= 45m`).
/// 2) Transient upward snap-back spikes (`1..=2` samples jumping `> prev + 5%` and snapping back
///    to `<= prev + 5%` within `<= 15m`).
///
/// Preserves genuine mid-cycle refills that stay low and climb gradually.
fn strip_same_cycle_glitches_samples(vec: &mut Vec<QuotaRateSample>) {
    if vec.len() < 3 {
        return;
    }
    let orig_len = vec.len();
    // Pass 1: strip downward snap-back dips.
    let mut no_dips: Vec<QuotaRateSample> = Vec::with_capacity(orig_len);
    let mut i = 0usize;
    while i < vec.len() {
        if let Some(prev) = no_dips.last()
            && same_rate_cycle_reset(prev.resets_at, vec[i].resets_at)
            && vec[i].used_percent + 5.0 < prev.used_percent
        {
            let mut snap_j: Option<usize> = None;
            let limit = (i + 5).min(vec.len());
            for j in (i + 1)..limit {
                if !same_rate_cycle_reset(prev.resets_at, vec[j].resets_at)
                    || (vec[j].captured_at - prev.captured_at).num_seconds() > 45 * 60
                {
                    break;
                }
                if vec[j].used_percent >= prev.used_percent - 5.0 {
                    if vec[j].used_percent - vec[j - 1].used_percent >= 5.0 {
                        snap_j = Some(j);
                    }
                    break;
                }
            }
            if let Some(j) = snap_j {
                i = j;
                continue;
            }
        }
        no_dips.push(vec[i].clone());
        i += 1;
    }
    // Pass 2: strip 1..=2-sample upward snap-back spikes.
    let mut out: Vec<QuotaRateSample> = Vec::with_capacity(no_dips.len());
    if let Some(first) = no_dips.first() {
        out.push(first.clone());
    }
    let mut k = 1usize;
    while k + 1 < no_dips.len() {
        if let Some(prev) = out.last()
            && same_rate_cycle_reset(prev.resets_at, no_dips[k].resets_at)
            && no_dips[k].used_percent > prev.used_percent + 5.0
        {
            if same_rate_cycle_reset(prev.resets_at, no_dips[k + 1].resets_at)
                && no_dips[k + 1].used_percent <= prev.used_percent + 5.0
                && (no_dips[k + 1].captured_at - prev.captured_at).num_seconds() <= 15 * 60
            {
                k += 1;
                continue;
            }
            if k + 2 < no_dips.len()
                && same_rate_cycle_reset(prev.resets_at, no_dips[k + 1].resets_at)
                && same_rate_cycle_reset(prev.resets_at, no_dips[k + 2].resets_at)
                && no_dips[k + 1].used_percent > prev.used_percent + 5.0
                && no_dips[k + 2].used_percent <= prev.used_percent + 5.0
                && (no_dips[k + 2].captured_at - prev.captured_at).num_seconds() <= 15 * 60
            {
                k += 2;
                continue;
            }
        }
        out.push(no_dips[k].clone());
        k += 1;
    }
    if no_dips.len() >= 2
        && let Some(last) = no_dips.last()
    {
        out.push(last.clone());
    }
    if out.len() != orig_len {
        *vec = out;
    }
}

/// Multi-resolution time-stratified compaction so high-frequency polling never crushes
/// long-horizon circadian history:
/// - Last 6h: 2-minute resolution (or 30s on >=0.5% jumps), thinned first if over cap so
///   older 6h..192h tiers are never evicted by short-term polling bursts or jitter.
/// - 6h..48h: 30-minute buckets for full circadian day/night cycles.
/// - 48h..192h (8d): 2-hour buckets covering a complete 7d cycle.
fn compact_rate_series(vec: &mut Vec<QuotaRateSample>, now: DateTime<Utc>) {
    let cutoff = now - Duration::hours(192);
    vec.retain(|s| s.captured_at >= cutoff);
    strip_same_cycle_glitches_samples(vec);
    if vec.len() <= 2 {
        return;
    }
    let mut kept = compact_rate_pass(vec, now, 120, true);
    if kept.len() > 420 {
        kept = compact_rate_pass(&kept, now, 120, false);
    }
    if kept.len() > 420 {
        kept = compact_rate_pass(&kept, now, 300, false);
    }
    if kept.len() > 420 {
        let excess = kept.len() - 420;
        kept.drain(0..excess);
    }
    *vec = kept;
}

impl QuotaRateHistory {
    pub fn load(paths: &AppPaths) -> Self {
        let p = paths.quota_rate_history_path();
        if !p.exists() {
            return Self::default();
        }
        match super::read_file_to_string_bounded(&p, super::MAX_STORE_FILE_BYTES)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
        {
            Some(mut h) if h.version == QUOTA_RATE_HISTORY_VERSION => {
                for v in h.series.values_mut() {
                    strip_same_cycle_glitches_samples(v);
                }
                h
            }
            // Legacy v0/v1 history stamped poll-time `now` on stale cached cards; reset cleanly to v2
            // so stale plateaus cannot fabricate burn cliffs when cached cards later refresh.
            Some(h) if h.version < QUOTA_RATE_HISTORY_VERSION => Self::default(),
            _ => Self {
                version: QUOTA_RATE_HISTORY_VERSION,
                series: HashMap::new(),
                write_protected: true,
            },
        }
    }

    pub fn save(&self, paths: &AppPaths) {
        if self.write_protected {
            return;
        }
        let p = paths.quota_rate_history_path();
        if let Ok(bytes) = serde_json::to_vec(self) {
            let _ = atomic_write_locked(&p, &bytes);
        }
    }

    /// Locked read-modify-write so concurrent readers/writers never overwrite or wipe history
    /// on transient sharing failures.
    pub fn record_and_save(paths: &AppPaths, cards: &[QuotaCard], now: DateTime<Utc>) -> Self {
        let p = paths.quota_rate_history_path();
        let Ok(_lock) = crate::paths::FileLock::acquire(&p, std::time::Duration::from_secs(3))
        else {
            let mut h = Self::load(paths);
            h.record(cards, now);
            return h;
        };
        let mut h = Self::load(paths);
        h.record(cards, now);
        if !h.write_protected
            && let Ok(bytes) = serde_json::to_vec(&h)
        {
            let _ = crate::paths::atomic_write_unlocked(&p, &bytes);
        }
        h
    }

    pub fn record(&mut self, cards: &[QuotaCard], now: DateTime<Utc>) {
        let cutoff = now - Duration::hours(192);
        for v in self.series.values_mut() {
            v.retain(|s| s.captured_at >= cutoff);
        }
        for card in cards {
            if card.error.is_some() {
                continue;
            }
            let sample_ts = card.captured_at.unwrap_or(now).min(now);
            if sample_ts < cutoff {
                continue;
            }
            for w in &card.windows {
                if w.unlimited {
                    continue;
                }
                let Some(used) = w.used_percent else {
                    continue;
                };
                let key = format!("{}\0{}", card.key, w.label);
                let vec = self.series.entry(key).or_default();
                let candidate = QuotaRateSample {
                    captured_at: sample_ts,
                    used_percent: used,
                    resets_at: w.resets_at,
                };
                let should_push = match vec.last() {
                    None => true,
                    Some(last) => {
                        let dt = (sample_ts - last.captured_at).num_seconds();
                        dt > 0
                            && (is_rate_cycle_edge(last, &candidate)
                                || dt >= 120
                                || (dt >= 30 && (last.used_percent - used).abs() >= 0.5))
                    }
                };
                if should_push {
                    vec.push(candidate);
                }
                compact_rate_series(vec, now);
            }
        }
        self.series.retain(|_, v| !v.is_empty());
    }

    pub fn samples_for(&self, card_key: &str, label: &str) -> &[QuotaRateSample] {
        let key = format!("{card_key}\0{label}");
        self.series.get(&key).map(|v| v.as_slice()).unwrap_or(&[])
    }
}

#[derive(Debug, Clone)]
struct StabilizerEntry {
    prev_used: f64,
    prev_reset: Option<DateTime<Utc>>,
    pending_up: Option<f64>,
    pending_down: Option<(f64, u8)>,
    pending_back_reset: Option<(DateTime<Utc>, u8)>,
}

/// Stabilizes transient `>=10%` upward spikes (requires 2 consecutive samples), same-cycle
/// `>=10%` downward stale-replica regressions (requires 3 consecutive samples, e.g. OpenAI
/// `/wham/usage` intermittently returning an hours-old cached `8%`/`0%` response on the same
/// `resets_at`), AND backward `resets_at` stale-replica jumps (requires 3 consecutive samples
/// while `prev_reset` is still in the future), while letting genuine forward cycle rollovers
/// (`resets_at` moved forward `>=20m` or `prev_reset` near expiry) pass through immediately.
#[derive(Debug, Default)]
pub struct QuotaSnapshotStabilizer {
    state: HashMap<String, StabilizerEntry>,
}

impl QuotaSnapshotStabilizer {
    /// Seed missing entries from fresh (`<=6h`) cached cards on startup/restart so the very first
    /// live poll cannot immediately regress onto a stale read-replica reading.
    pub fn seed_from_cached(&mut self, prev_cards: &HashMap<String, QuotaCard>, now: DateTime<Utc>) {
        for card in prev_cards.values() {
            if card.error.is_some()
                || card
                    .captured_at
                    .is_none_or(|c| now - c > Duration::hours(6) || c > now + Duration::minutes(5))
            {
                continue;
            }
            for w in &card.windows {
                if w.unlimited {
                    continue;
                }
                let Some(used) = w.used_percent else {
                    continue;
                };
                let key = format!(
                    "{}\0{}",
                    card.key,
                    canonical_reset_window_label(&card.provider, &w.label)
                );
                self.state.entry(key).or_insert(StabilizerEntry {
                    prev_used: used,
                    prev_reset: w.resets_at,
                    pending_up: None,
                    pending_down: None,
                    pending_back_reset: None,
                });
            }
        }
    }

    pub fn stabilize(&mut self, cards: &mut [QuotaCard], now: DateTime<Utc>) {
        for card in cards.iter_mut() {
            if card.error.is_some() {
                continue;
            }
            for w in &mut card.windows {
                if w.unlimited {
                    continue;
                }
                let Some(new_used) = w.used_percent else {
                    continue;
                };
                let key = format!(
                    "{}\0{}",
                    card.key,
                    canonical_reset_window_label(&card.provider, &w.label)
                );
                let far_from_reset = w
                    .resets_at
                    .is_none_or(|r| r > now + Duration::minutes(2));
                match self.state.get_mut(&key) {
                    None => {
                        self.state.insert(
                            key,
                            StabilizerEntry {
                                prev_used: new_used,
                                prev_reset: w.resets_at,
                                pending_up: None,
                                pending_down: None,
                                pending_back_reset: None,
                            },
                        );
                    }
                    Some(entry) => {
                        // Antigravity official mid-cycle resets genuinely drop usage to ~0% (<1%)
                        // on the exact same `resets_at` (or clear `resets_at` to None). Pass these
                        // through immediately so AGY's 5m/15m polling cooldown never delays or
                        // reverts a real official reset for 15-45m.
                        if card.provider == "antigravity"
                            && entry.prev_used >= 10.0
                            && new_used < 1.0
                        {
                            entry.prev_used = new_used;
                            entry.prev_reset = w.resets_at;
                            entry.pending_up = None;
                            entry.pending_down = None;
                            entry.pending_back_reset = None;
                            continue;
                        }
                        if let (Some(pr), Some(nr)) = (entry.prev_reset, w.resets_at) {
                            let diff_min = (nr - pr).num_minutes();
                            if diff_min >= 20 || (diff_min <= -20 && pr <= now + Duration::minutes(2)) {
                                // Genuine forward cycle rollover (or prior cycle already expired).
                                entry.prev_used = new_used;
                                entry.prev_reset = w.resets_at;
                                entry.pending_up = None;
                                entry.pending_down = None;
                                entry.pending_back_reset = None;
                                continue;
                            }
                            if diff_min <= -20 && pr > now + Duration::minutes(2) {
                                // Backward resets_at jump while current cycle is still active:
                                // classic stale read-replica returning an older cycle. Require 3
                                // consecutive confirmations before adopting.
                                entry.pending_up = None;
                                entry.pending_down = None;
                                if let Some((pend_r, count)) = entry.pending_back_reset
                                    && (nr - pend_r).num_minutes().abs() < 20
                                {
                                    let next_count = count.saturating_add(1);
                                    if next_count >= 3 {
                                        entry.prev_used = new_used;
                                        entry.prev_reset = w.resets_at;
                                        entry.pending_back_reset = None;
                                    } else {
                                        entry.pending_back_reset = Some((nr, next_count));
                                        w.used_percent = Some(entry.prev_used);
                                        w.resets_at = entry.prev_reset;
                                    }
                                } else {
                                    entry.pending_back_reset = Some((nr, 1));
                                    w.used_percent = Some(entry.prev_used);
                                    w.resets_at = entry.prev_reset;
                                }
                                continue;
                            }
                        }
                        entry.pending_back_reset = None;
                        let same_cycle = same_rate_cycle_reset(entry.prev_reset, w.resets_at);
                        let jump = new_used - entry.prev_used;
                        if jump >= 10.0 && far_from_reset {
                            entry.pending_down = None;
                            if let Some(pend) = entry.pending_up {
                                if (new_used - pend).abs() <= 5.0 || new_used >= pend {
                                    // Confirmed on second consecutive sample.
                                    entry.prev_used = new_used;
                                    entry.prev_reset = w.resets_at;
                                    entry.pending_up = None;
                                } else {
                                    entry.pending_up = Some(new_used);
                                    w.used_percent = Some(entry.prev_used);
                                }
                            } else {
                                // First suspicious >=10% spike: hold previous stable value until confirmed.
                                entry.pending_up = Some(new_used);
                                w.used_percent = Some(entry.prev_used);
                            }
                        } else if -jump >= 10.0 && same_cycle && far_from_reset {
                            // Same-cycle >=10% downward regression (stale read replica): require 3
                            // consecutive confirming samples before adopting a mid-cycle refill.
                            entry.pending_up = None;
                            if let Some((pend, count)) = entry.pending_down {
                                if (new_used - pend).abs() <= 5.0 || new_used <= pend {
                                    let next_count = count.saturating_add(1);
                                    if next_count >= 3 {
                                        entry.prev_used = new_used;
                                        entry.prev_reset = w.resets_at;
                                        entry.pending_down = None;
                                    } else {
                                        entry.pending_down = Some((new_used, next_count));
                                        w.used_percent = Some(entry.prev_used);
                                    }
                                } else {
                                    entry.pending_down = Some((new_used, 1));
                                    w.used_percent = Some(entry.prev_used);
                                }
                            } else {
                                entry.pending_down = Some((new_used, 1));
                                w.used_percent = Some(entry.prev_used);
                            }
                        } else {
                            entry.prev_used = new_used;
                            entry.prev_reset = w.resets_at;
                            entry.pending_up = None;
                            entry.pending_down = None;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexResetCards {
    pub available_count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applicable_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_expiry: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountAdvice {
    pub key: String,
    pub selector: Option<String>,
    pub label: String,
    pub account_hint: Option<String>,
    pub badge: Option<String>,
    /// "ready" | "waiting" | "refresh" | "expired"
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<usize>,
    pub active: bool,
    pub rem_5h: Option<f64>,
    pub rem_7d: Option<f64>,
    pub next_deadline: Option<DateTime<Utc>>,
    pub deadline_kind: Option<String>,
    pub reset_cards: Option<CodexResetCards>,
    pub reason_zh: String,
    pub reason_en: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaAlertEvent {
    pub title: String,
    pub body: String,
    pub warning: bool,
}

/// Extract the normalized model/pool prefix for grouped windows (e.g. `"Gemini · 5h"` -> `Some("gemini")`,
/// `"Claude/GPT · 7d"` -> `Some("claude/gpt")`, `"Opus · 1w"` -> `Some("opus")`), returning `None`
/// for account-wide bare duration windows (`"5h"`, `"7d"`, `"1w"`, `"1d"`, `"24h"`, `"30d"`).
pub fn window_group_key(label: &str) -> Option<String> {
    let trimmed = label.trim();
    if let Some((prefix, suffix)) = trimmed.split_once('·') {
        let p = prefix.trim();
        if !p.is_empty() && !suffix.trim().is_empty() {
            return Some(p.to_ascii_lowercase());
        }
    }
    let low = trimmed.to_ascii_lowercase();
    if low.is_empty() || matches!(low.as_str(), "5h" | "7d" | "1w" | "1d" | "24h" | "30d") {
        None
    } else {
        Some(low)
    }
}

/// Whether a sibling weekly window applies to the given short window.
/// Grouped short windows (`Gemini · 5h`) are blocked only by their own group's weekly window
/// (`Gemini · 7d`) or an account-wide weekly window (`None`), never by another group (`Claude/GPT · 7d`).
/// Account-wide short windows (`5h`) are blocked only by account-wide weekly windows (`7d`/`1w`),
/// never by model-specific caps (`Opus · 1w`).
pub fn same_weekly_group(short_label: &str, weekly_label: &str) -> bool {
    match (window_group_key(short_label), window_group_key(weekly_label)) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some(_), None) => true,
        (Some(sg), Some(wg)) => sg == wg,
    }
}

fn is_weekly_window(w: &QuotaWindow) -> bool {
    let low = w.label.to_ascii_lowercase();
    w.duration_seconds >= 5 * 86_400 || low.contains("7d") || low.contains("1w")
}

/// Return the latest future reset time among exhausted weekly windows that actually block `target`.
pub fn weekly_release_for(
    windows: &[QuotaWindow],
    target: Option<&QuotaWindow>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let target = target?;
    windows
        .iter()
        .filter(|w| {
            w.label != target.label
                && !w.unlimited
                && is_weekly_window(w)
                && same_weekly_group(&target.label, &w.label)
                && w.used_percent.is_some_and(|u| u >= 99.5)
        })
        .filter_map(|w| w.resets_at)
        .filter(|at| *at > now)
        .max()
}

/// Return a window's cached `PaceInfo` only while it has not aged past its reset boundary.
/// Clears stale `exhausted` / `warning` after `w.resets_at <= now`, and clears stale
/// `weekly_blocked` once no matching exhausted weekly sibling remains unexpired.
pub fn active_pace<'a>(
    w: &'a QuotaWindow,
    sibling_windows: &[QuotaWindow],
    now: DateTime<Utc>,
) -> Option<&'a PaceInfo> {
    let pace = w.pace.as_ref()?;
    if pace.status == "weekly_blocked" {
        let still_blocked = sibling_windows.iter().any(|sw| {
            sw.label != w.label
                && !sw.unlimited
                && is_weekly_window(sw)
                && same_weekly_group(&w.label, &sw.label)
                && sw.used_percent.is_some_and(|u| u >= 99.5)
                && sw.resets_at.is_none_or(|r| r > now)
        });
        return still_blocked.then_some(pace);
    }
    if w.resets_at.is_some_and(|r| r <= now) {
        return None;
    }
    Some(pace)
}

fn format_depletion_labels(secs_to_empty: f64) -> (String, String, f64) {
    let hrs = secs_to_empty / 3600.0;
    let (zh, en) = if hrs < 1.0 {
        let m = (secs_to_empty / 60.0).max(1.0);
        (format!("按当前节奏约 {:.0}m 耗尽", m), format!("~{:.0}m to empty", m))
    } else if hrs < 48.0 {
        (format!("按当前节奏约 {:.1}h 耗尽", hrs), format!("~{:.1}h to empty", hrs))
    } else {
        let d = hrs / 24.0;
        (format!("按当前节奏约 {:.1}d 耗尽", d), format!("~{:.1}d to empty", d))
    };
    (zh, en, hrs)
}

/// Exact shifted exponential moments J_k(d) = ∫_0^d y^k exp(-y) dy for k = 0, 1, 2.
/// Switches to a 6-term Taylor series for d < 1e-2 to prevent catastrophic cancellation.
fn exp_segment_moments(d: f64) -> (f64, f64, f64) {
    if d < 1e-2 {
        let j0 = d
            * (1.0
                - d * (0.5
                    - d * (1.0 / 6.0
                        - d * (1.0 / 24.0 - d * (1.0 / 120.0 - d / 720.0)))));
        let j1 = d
            * d
            * (0.5
                - d * (1.0 / 3.0
                    - d * (0.125 - d * (1.0 / 30.0 - d * (1.0 / 144.0 - d / 840.0)))));
        let j2 = d
            * d
            * d
            * (1.0 / 3.0
                - d * (0.25 - d * (0.1 - d * (1.0 / 36.0 - d * (1.0 / 168.0 - d / 960.0)))));
        (j0, j1, j2)
    } else {
        let ed = (-d).exp();
        let j0 = -(-d).exp_m1();
        let j1 = j0 - d * ed;
        let j2 = 2.0 * j1 - d * d * ed;
        (j0, j1, j2)
    }
}

/// Two-pass centered Continuous-Time Exponentially Weighted Least Squares (CT-EWLS) slope
/// over piecewise-linear observations `(unix_secs, used_percent)`, returning burn rate in `%/sec`.
///
/// Properties:
/// - Exactly invariant to sampling density and multi-resolution downsampling.
/// - Cancels zero-mean measurement jitter (e.g. AGY ±0.5%) and smooths integer staircases (Codex 1%).
/// - Exact recovery on linear trajectories with zero catastrophic cancellation.
fn ct_ewls_rate(pts: &[(f64, f64)], tau_secs: f64) -> Option<f64> {
    if pts.len() < 2 || !tau_secs.is_finite() || tau_secs <= 0.0 {
        return None;
    }
    let t_ref = pts.last()?.0;

    // Pass 1: weighted means s_bar and u_bar over age s = t_ref - t.
    let (mut total_w, mut total_ms, mut total_mu) = (0.0_f64, 0.0_f64, 0.0_f64);
    for pair in pts.windows(2) {
        let (t0, u0) = pair[0];
        let (t1, u1) = pair[1];
        let dt = t1 - t0;
        if dt <= 0.5 {
            continue;
        }
        let sa = (t_ref - t1).max(0.0);
        let xa = sa / tau_secs;
        if xa > 60.0 {
            continue;
        }
        let d = dt / tau_secs;
        let ea = (-xa).exp();
        let (j0, j1, _) = exp_segment_moments(d);
        let scale = tau_secs * ea;
        let c1 = (u0 - u1) / dt;
        total_w += scale * j0;
        total_ms += scale * (sa * j0 + tau_secs * j1);
        total_mu += scale * (u1 * j0 + c1 * tau_secs * j1);
    }
    if total_w <= 1e-12 {
        return None;
    }
    let s_bar = total_ms / total_w;
    let u_bar = total_mu / total_w;

    // Pass 2: centered variance Var(s) and covariance Cov(s, u).
    let (mut var_s, mut cov_su) = (0.0_f64, 0.0_f64);
    for pair in pts.windows(2) {
        let (t0, u0) = pair[0];
        let (t1, u1) = pair[1];
        let dt = t1 - t0;
        if dt <= 0.5 {
            continue;
        }
        let sa = (t_ref - t1).max(0.0);
        let xa = sa / tau_secs;
        if xa > 60.0 {
            continue;
        }
        let d = dt / tau_secs;
        let ea = (-xa).exp();
        let (j0, j1, j2) = exp_segment_moments(d);
        let scale = tau_secs * ea;
        let c1 = (u0 - u1) / dt;
        let a_c = sa - s_bar;
        let u_c = u1 - u_bar;
        var_s += scale * (a_c * a_c * j0 + 2.0 * a_c * tau_secs * j1 + tau_secs * tau_secs * j2);
        cov_su +=
            scale * (a_c * u_c * j0 + tau_secs * (u_c + c1 * a_c) * j1 + c1 * tau_secs * tau_secs * j2);
    }
    if var_s <= 1e-12 {
        return None;
    }
    let rate = -cov_su / var_s;
    rate.is_finite().then_some(rate.max(0.0))
}

/// Compute structured bilingual pace forecast using horizon-matched multi-scale CT-EWLS,
/// plus detect `weekly_blocked` (short window active while matching sibling 7d/1w window is depleted).
pub fn compute_pace_info(w: &QuotaWindow, now: DateTime<Utc>) -> Option<PaceInfo> {
    compute_pace_info_observed(w, &[], &[], None, now)
}

pub fn compute_pace_info_with_context(
    w: &QuotaWindow,
    samples: &[QuotaRateSample],
    sibling_windows: &[QuotaWindow],
    now: DateTime<Utc>,
) -> Option<PaceInfo> {
    compute_pace_info_observed(w, samples, sibling_windows, None, now)
}

pub fn compute_pace_info_observed(
    w: &QuotaWindow,
    samples: &[QuotaRateSample],
    sibling_windows: &[QuotaWindow],
    captured_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<PaceInfo> {
    if w.unlimited {
        return None;
    }
    let used = w.used_percent?;
    // Detect WeeklyBlocked: short window (<= 24h, e.g. 5h) still has remaining quota,
    // but a matching-group (or account-wide) sibling weekly (7d/1w) window is exhausted!
    if used < 99.5 && w.duration_seconds > 0 && w.duration_seconds <= 86_400 {
        let weekly_exhausted = sibling_windows.iter().any(|sw| {
            sw.label != w.label
                && !sw.unlimited
                && is_weekly_window(sw)
                && same_weekly_group(&w.label, &sw.label)
                && sw.resets_at.is_none_or(|r| r > now)
                && sw.used_percent.is_some_and(|u| u >= 99.5)
        });
        if weekly_exhausted {
            return Some(PaceInfo {
                status: "weekly_blocked".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(0.0),
                label_zh: "周限额已耗尽 · 短窗受阻".into(),
                label_en: "Weekly limit full · 5h blocked".into(),
            });
        }
    }
    if w.resets_at.is_some_and(|r| r <= now) {
        return None;
    }
    if used >= 99.5 {
        return Some(PaceInfo {
            status: "exhausted".into(),
            projected_remaining_percent: Some(0.0),
            hours_to_empty: Some(0.0),
            label_zh: "已耗尽 · 等待重置".into(),
            label_en: "Depleted · Waiting for reset".into(),
        });
    }
    if used < 1.0 {
        return None;
    }

    // Do not fabricate live pace forecasts from stale cached snapshots.
    let obs_at = captured_at.map(|c| c.min(now)).unwrap_or(now);
    if captured_at.is_some() {
        let stale_limit = if w.duration_seconds > 86_400 {
            Duration::hours(12)
        } else {
            Duration::hours(2)
        };
        if (now - obs_at) > stale_limit {
            return None;
        }
    }

    // Collect same-cycle samples up to the observation timestamp.
    let valid: Vec<&QuotaRateSample> = match w.resets_at {
        Some(resets_at) => samples
            .iter()
            .filter(|s| {
                s.captured_at <= obs_at + Duration::minutes(2)
                    && s.resets_at
                        .is_some_and(|sr| (sr - resets_at).num_minutes().abs() < 20)
            })
            .collect(),
        None => samples
            .iter()
            .filter(|s| {
                s.captured_at <= obs_at + Duration::minutes(2)
                    && (obs_at - s.captured_at) <= Duration::hours(6)
            })
            .collect(),
    };
    if w.resets_at.is_none()
        && valid
            .last()
            .is_none_or(|last| (obs_at - last.captured_at) > Duration::hours(2))
    {
        return None;
    }

    let to_secs = |t: DateTime<Utc>| t.timestamp_millis() as f64 / 1000.0;
    let obs_secs = to_secs(obs_at);
    let mut pts: Vec<(f64, f64)> = Vec::with_capacity(valid.len() + 2);
    for s in &valid {
        let ts = to_secs(s.captured_at).min(obs_secs);
        if let Some(last) = pts.last_mut()
            && ts <= last.0 + 0.5
        {
            last.1 = s.used_percent;
            continue;
        }
        pts.push((ts, s.used_percent));
    }
    if let Some(last) = pts.last_mut() {
        if obs_secs > last.0 + 1.0 {
            pts.push((obs_secs, used));
        } else {
            last.1 = used;
        }
    } else if w.resets_at.is_some() && w.duration_seconds > 0 {
        pts.push((obs_secs, used));
    }

    // Strip transient same-cycle glitches BEFORE mid-cycle refill detection so neither
    // upward spikes (`30% -> 95% -> 30%`) nor stale-replica downward dips (`39% -> 0% -> 0% -> 40%`
    // or `48% -> 8% -> 49%`) amputate circadian history or fabricate vertical burn cliffs.
    if w.resets_at.is_some() && pts.len() >= 3 {
        let max_dip_secs = if w.duration_seconds > 86_400 {
            45.0 * 60.0
        } else {
            15.0 * 60.0
        };
        let mut no_dips = Vec::with_capacity(pts.len());
        let mut i = 0usize;
        while i < pts.len() {
            if let Some(&(prev_t, prev_u)) = no_dips.last()
                && pts[i].1 + 5.0 < prev_u
            {
                let mut snap_j: Option<usize> = None;
                let limit = (i + 5).min(pts.len());
                for j in (i + 1)..limit {
                    if pts[j].0 - prev_t > max_dip_secs {
                        break;
                    }
                    if pts[j].1 >= prev_u - 5.0 {
                        if pts[j].1 - pts[j - 1].1 >= 5.0 {
                            snap_j = Some(j);
                        }
                        break;
                    }
                }
                if let Some(j) = snap_j {
                    i = j;
                    continue;
                }
            }
            no_dips.push(pts[i]);
            i += 1;
        }
        pts = no_dips;

        if pts.len() >= 3 {
            let mut cleaned = Vec::with_capacity(pts.len());
            cleaned.push(pts[0]);
            let mut k = 1usize;
            while k < pts.len() - 1 {
                let Some(&(prev_t, prev_u)) = cleaned.last() else {
                    break;
                };
                if pts[k].1 > prev_u + 5.0 {
                    if pts[k + 1].1 <= prev_u + 5.0 {
                        k += 1;
                        continue;
                    }
                    if k + 2 < pts.len()
                        && pts[k + 1].1 > prev_u + 5.0
                        && pts[k + 2].1 <= prev_u + 5.0
                        && pts[k + 2].0 - prev_t <= 15.0 * 60.0
                    {
                        k += 2;
                        continue;
                    }
                }
                cleaned.push(pts[k]);
                k += 1;
            }
            if let Some(&tail) = pts.last() {
                cleaned.push(tail);
            }
            pts = cleaned;
        }
    }

    let mut had_mid_cycle_drop = false;
    if pts.len() >= 2
        && let Some(pos) = pts.windows(2).rposition(|pair| pair[1].1 + 5.0 < pair[0].1)
    {
        pts.drain(0..=pos);
        had_mid_cycle_drop = true;
    }

    // Prepend exact cycle-start anchor (t_start, 0%) when known and no mid-cycle refill occurred.
    let mut anchored = false;
    if !had_mid_cycle_drop
        && let (Some(resets_at), dur) = (w.resets_at, w.duration_seconds)
        && dur > 0
        && !pts.is_empty()
    {
        let t_start = to_secs(resets_at - Duration::seconds(dur));
        if pts[0].0 > t_start + 60.0 && pts[0].1 >= 0.0 {
            pts.insert(0, (t_start, 0.0));
            anchored = true;
        }
    }
    if pts.len() < 2 {
        return None;
    }
    let (Some(first), Some(last)) = (pts.first(), pts.last()) else {
        return None;
    };
    let span_secs = last.0 - first.0;
    if span_secs < 300.0 {
        return None;
    }
    // Quantization guard: ignore noisy 1% integer ticks immediately after a cycle reset.
    if w.duration_seconds > 86_400 && span_secs < 3600.0 && used < 2.5 {
        return None;
    }
    if w.duration_seconds > 0 && w.duration_seconds <= 86_400 && span_secs < 900.0 && used < 2.0 {
        return None;
    }

    let rem_pct = (100.0 - used).max(0.0);
    // Keep time reference consistent with `obs_at` (where `used` and `burn_per_sec` were observed)
    // so aging snapshots never silently flip `warning` to `safe` or overstate depletion ETA.
    let lag_secs = (now - obs_at).num_seconds().max(0) as f64;
    let rem_from_obs = w
        .resets_at
        .map(|r| (r - obs_at).num_seconds().max(0) as f64);

    let burn_per_sec = if w.duration_seconds > 86_400 {
        // Long window (7d / 30d): horizon-matched dual-scale CT-EWLS.
        // - Short scale (tau=35m, eff ~70m) tracks current session intensity and imminent depletion.
        // - Long scale (tau=24h for 7d / 48h for 30d) captures multi-day circadian cycles.
        let tau_short = 35.0 * 60.0;
        let tau_long = if w.duration_seconds >= 14 * 86_400 {
            48.0 * 3600.0
        } else {
            24.0 * 3600.0
        };
        let r_short = ct_ewls_rate(&pts, tau_short)?;
        let r_long_ewls = ct_ewls_rate(&pts, tau_long)?;
        let r_circadian = if anchored {
            let cycle_rate = (used / span_secs).max(0.0);
            let multi_day = -(-span_secs / 86_400.0).exp_m1();
            multi_day * r_long_ewls + (1.0 - multi_day) * cycle_rate
        } else {
            r_long_ewls
        };
        let probe_rate = r_circadian.max(0.5 * r_short).max(1e-9);
        let probe_runway = rem_pct / probe_rate;
        let h_eff = rem_from_obs.map_or(probe_runway, |rs| rs.min(probe_runway));
        let w_short = 0.12 + 0.73 * (-h_eff / (8.0 * 3600.0)).exp();
        w_short * r_short + (1.0 - w_short) * r_circadian
    } else if w.duration_seconds > 0 {
        // Short window (5h / 1d): responsive single-session CT-EWLS.
        let dur = w.duration_seconds as f64;
        let tau_short = (0.06 * dur).clamp(18.0 * 60.0, 60.0 * 60.0);
        let tau_mid = (0.30 * dur).min(4.0 * 3600.0);
        let r_short = ct_ewls_rate(&pts, tau_short)?;
        let r_mid = ct_ewls_rate(&pts, tau_mid)?;
        let probe_rate = r_short.max(r_mid).max(1e-9);
        let probe_runway = rem_pct / probe_rate;
        let h_eff = rem_from_obs.map_or(probe_runway, |rs| rs.min(probe_runway));
        let w_short = 0.55 + 0.35 * (-h_eff / (1.5 * 3600.0)).exp();
        w_short * r_short + (1.0 - w_short) * r_mid
    } else {
        // Unknown window duration: sample-only CT-EWLS (tau=30m).
        ct_ewls_rate(&pts, 30.0 * 60.0)?
    };

    if let Some(rem_from_obs) = rem_from_obs {
        let projected_total_used = used + burn_per_sec * rem_from_obs;
        if projected_total_used < 100.0 {
            let left_at_reset = (100.0 - projected_total_used).clamp(0.0, 99.0);
            Some(PaceInfo {
                status: "safe".into(),
                projected_remaining_percent: Some(left_at_reset),
                hours_to_empty: None,
                label_zh: format!("按当前节奏重置时余 {:.0}%", left_at_reset),
                label_en: format!("~{:.0}% left at reset", left_at_reset),
            })
        } else {
            let secs_from_now = rem_pct / burn_per_sec - lag_secs;
            if secs_from_now <= 0.0 {
                // Depletion would have occurred during unrefreshed lag; do not assert unconfirmed ETA.
                return None;
            }
            let (zh, en, hrs) = format_depletion_labels(secs_from_now);
            Some(PaceInfo {
                status: "warning".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(hrs),
                label_zh: zh,
                label_en: en,
            })
        }
    } else if burn_per_sec > 1e-9 {
        let secs_from_now = rem_pct / burn_per_sec - lag_secs;
        if secs_from_now <= 0.0 {
            return None;
        }
        let (zh, en, hrs) = format_depletion_labels(secs_from_now);
        Some(PaceInfo {
            status: "warning".into(),
            projected_remaining_percent: None,
            hours_to_empty: Some(hrs),
            label_zh: zh,
            label_en: en,
        })
    } else {
        None
    }
}

/// Canonical `codexResetHistory` key shared by UI and CLI (`{selector}\0{label}\0{ticks}`).
pub fn reset_history_key(selector: &str, label: &str, duration_ticks: i64) -> String {
    format!("{selector}\0{label}\0{duration_ticks}")
}

/// Canonicalize provider window labels across sources so label text variance (e.g. AGY
/// `"Gemini · 7d"` vs `"Gemini Models · 7d"` or `"Claude/GPT · 7d"` vs `"Claude and GPT models · 7d"`)
/// maps to a single stable reset-history key.
pub fn canonical_reset_window_label(provider: &str, label: &str) -> String {
    let trimmed = label.trim();
    if provider == "antigravity" {
        let (raw_group, raw_win) = match trimmed.split_once('·') {
            Some((g, w)) => (g.trim(), w.trim()),
            None => (trimmed, ""),
        };
        let g_low = raw_group.to_ascii_lowercase();
        let norm_group = if g_low.contains("claude") || g_low.contains("gpt") || g_low == "3p" {
            "claude/gpt".to_string()
        } else if g_low.contains("argon") {
            "argon".to_string()
        } else if matches!(g_low.as_str(), "gemini" | "gemini models" | "gemini model") {
            "gemini".to_string()
        } else {
            g_low
                .strip_suffix(" models")
                .or_else(|| g_low.strip_suffix(" model"))
                .unwrap_or(&g_low)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let w_low = raw_win.to_ascii_lowercase();
        let norm_win = if w_low.is_empty() {
            ""
        } else if w_low.contains("5h") || w_low.contains("5_hour") || w_low.contains("five") {
            "5h"
        } else if w_low.contains("7d") || w_low.contains("1w") || w_low.contains("week") {
            "7d"
        } else if w_low.contains("30d") || w_low.contains("month") {
            "30d"
        } else if w_low.contains("24h") || w_low.contains("1d") || w_low.contains("day") {
            "1d"
        } else {
            w_low.as_str()
        };
        if norm_win.is_empty() {
            return norm_group;
        }
        return format!("{norm_group} · {norm_win}");
    }
    trimmed.to_ascii_lowercase()
}

/// Canonical provider-agnostic `resetHistory` key (`{provider}\0{selector}\0{canonical_label}\0{ticks}`).
pub fn provider_reset_history_key(
    provider: &str,
    selector: &str,
    label: &str,
    duration_ticks: i64,
) -> String {
    let canon = canonical_reset_window_label(provider, label);
    format!("{provider}\0{selector}\0{canon}\0{duration_ticks}")
}

pub fn window_duration_ticks(label: &str, duration_seconds: i64) -> i64 {
    let secs = if duration_seconds > 0 {
        duration_seconds
    } else {
        super::vault_fetch::infer_window_duration_secs(label)
    };
    secs.saturating_mul(10_000_000)
}

fn parse_previous_reset_from_entry(entry: &Value) -> Option<PreviousResetInfo> {
    let pr = entry.get("previousReset")?;
    let remaining_percent = pr.get("remainingPercent")?.as_f64()?;
    let captured_at = parse_ts(pr.get("capturedAt"))?;
    if !(0.0..=100.0).contains(&remaining_percent)
        || parse_ts(entry.get("capturedAt")).is_some_and(|ts| captured_at >= ts)
    {
        return None;
    }
    Some(PreviousResetInfo {
        remaining_percent,
        captured_at,
    })
}

/// Unified lookup for `previousReset` from `codexResetHistory` JSON map (shared by UI and CLI).
pub fn lookup_previous_reset(
    history: &Map<String, Value>,
    selector: &str,
    label: &str,
    duration_ticks: i64,
) -> Option<PreviousResetInfo> {
    let exact = reset_history_key(selector, label, duration_ticks);
    let entry = history.get(&exact)?;
    parse_previous_reset_from_entry(entry)
}

/// Harmonized Codex `previousReset` lookup enforcing plan-match and `pr.captured_at < card.captured_at`
/// across both UI enrichment and CLI `codex-accounts quota`.
pub fn lookup_codex_previous_reset_checked(
    history: &Map<String, Value>,
    selector: &str,
    label: &str,
    duration_ticks: i64,
    card_badge: Option<&str>,
    card_captured_at: Option<DateTime<Utc>>,
) -> Option<PreviousResetInfo> {
    let exact = reset_history_key(selector, label, duration_ticks);
    let entry = history.get(&exact)?;
    let plan_matches = entry.get("plan").and_then(|v| v.as_str()).is_none_or(|plan| {
        crate::providers::quota_tokens::normalize_codex_plan(Some(plan))
            == crate::providers::quota_tokens::normalize_codex_plan(card_badge)
    });
    if !plan_matches {
        return None;
    }
    parse_previous_reset_from_entry(entry)
        .filter(|pr| card_captured_at.is_none_or(|ts| pr.captured_at < ts))
}

/// Provider-agnostic `previousReset` lookup from `resetHistory` JSON map.
pub fn lookup_provider_previous_reset(
    history: &Map<String, Value>,
    provider: &str,
    selector: &str,
    label: &str,
    duration_ticks: i64,
    card_captured_at: Option<DateTime<Utc>>,
) -> Option<PreviousResetInfo> {
    let exact = provider_reset_history_key(provider, selector, label, duration_ticks);
    let entry = history.get(&exact)?;
    parse_previous_reset_from_entry(entry)
        .filter(|pr| card_captured_at.is_none_or(|ts| pr.captured_at < ts))
}

fn is_agy_reset_edge(
    prev_used: f64,
    prev_resets: Option<DateTime<Utc>>,
    prev_cap: DateTime<Utc>,
    curr_used: f64,
    curr_resets: Option<DateTime<Utc>>,
    curr_cap: DateTime<Utc>,
    window_secs: i64,
) -> bool {
    if curr_cap <= prev_cap || prev_used < 1.0 {
        return false;
    }
    if window_secs > 0 && curr_cap - prev_cap > Duration::seconds(window_secs) {
        return false;
    }
    // Official AGY mid-cycle resets drop usage sharply to ~0% (<1%) even on the same `resets_at`
    // (or across `resets_at: Some -> None` / `None -> Some`).
    if prev_used >= 10.0 && curr_used < 1.0 {
        return true;
    }
    match (prev_resets, curr_resets) {
        (Some(pr), Some(nr)) => {
            let rolled_forward = nr > pr + Duration::minutes(20);
            let passed_deadline = curr_cap >= pr - Duration::minutes(5);
            (rolled_forward && passed_deadline)
                || (curr_used < 1.0 && (nr > pr + Duration::minutes(5) || passed_deadline))
        }
        // AGY windows such as `Claude and GPT models · 7d/5h` clear `resetsAt` to `null` upon reset.
        (Some(_), None) => curr_used < 1.0,
        // Starting a fresh timed cycle from a previously untimed consumed reading with usage reset to ~0%.
        (None, Some(_)) => curr_used < 1.0,
        (None, None) => false,
    }
}

/// Non-destructive read-only backfill of AGY `previousReset` from `quota-rate-history.json`.
/// Derives the most recent confirmed reset edge for `card` + `w` across canonical AGY label aliases.
pub fn backfill_agy_previous_reset_from_rate_history(
    rate_history: &QuotaRateHistory,
    card: &QuotaCard,
    w: &QuotaWindow,
) -> Option<PreviousResetInfo> {
    backfill_agy_previous_reset_for_card_fields(
        rate_history,
        &card.provider,
        &card.key,
        card.selector.as_deref(),
        card.captured_at,
        w,
    )
}

pub(super) fn backfill_agy_previous_reset_for_card_fields(
    rate_history: &QuotaRateHistory,
    provider: &str,
    card_key: &str,
    selector: Option<&str>,
    card_captured_at: Option<DateTime<Utc>>,
    w: &QuotaWindow,
) -> Option<PreviousResetInfo> {
    if provider != "antigravity" || w.unlimited {
        return None;
    }
    let target_canon = canonical_reset_window_label("antigravity", &w.label);
    let window_secs = if w.duration_seconds > 0 {
        w.duration_seconds
    } else {
        super::vault_fetch::infer_window_duration_secs(&w.label)
    };
    let mut merged: Vec<QuotaRateSample> = Vec::new();
    for (series_key, samples) in &rate_history.series {
        let Some((series_card, series_label)) = series_key.split_once('\0') else {
            continue;
        };
        let card_match = series_card == card_key || selector == Some(series_card);
        if !card_match
            || canonical_reset_window_label("antigravity", series_label) != target_canon
        {
            continue;
        }
        merged.extend(samples.iter().cloned());
    }
    if merged.len() < 2 {
        return None;
    }
    merged.sort_by_key(|s| s.captured_at);
    // Keep latest reading for identical timestamps.
    let mut deduped: Vec<QuotaRateSample> = Vec::with_capacity(merged.len());
    for s in merged {
        if let Some(last) = deduped.last_mut()
            && last.captured_at == s.captured_at
        {
            *last = s;
        } else {
            deduped.push(s);
        }
    }
    strip_same_cycle_glitches_samples(&mut deduped);
    if deduped.len() < 2 {
        return None;
    }

    let mut latest: Option<PreviousResetInfo> = None;
    for i in 0..deduped.len() - 1 {
        let prev = &deduped[i];
        let curr = &deduped[i + 1];
        if card_captured_at.is_some_and(|cap| prev.captured_at >= cap) {
            continue;
        }
        if !is_agy_reset_edge(
            prev.used_percent,
            prev.resets_at,
            prev.captured_at,
            curr.used_percent,
            curr.resets_at,
            curr.captured_at,
            window_secs,
        ) {
            continue;
        }
        // Guard against any same-cycle transient drop that later reverted within 45 minutes.
        let reverted = same_rate_cycle_reset(prev.resets_at, curr.resets_at)
            && deduped[i + 2..].iter().any(|after| {
                after.captured_at <= curr.captured_at + Duration::minutes(45)
                    && same_rate_cycle_reset(prev.resets_at, after.resets_at)
                    && after.used_percent >= prev.used_percent - 5.0
            });
        if reverted {
            continue;
        }
        let prev_rem = (100.0 - prev.used_percent).clamp(0.0, 100.0);
        latest = Some(PreviousResetInfo {
            remaining_percent: (prev_rem * 10.0).round() / 10.0,
            captured_at: prev.captured_at,
        });
    }
    latest
}

/// Update `codexResetHistory` in place from valid live Codex quota cards.
/// Records a `previousReset` snapshot whenever a window's `resets_at` moves past the previously
/// observed reset time AND the prior cycle had real non-zero usage (ignoring 100%-idle rolling windows).
pub fn update_codex_reset_history(
    history: &mut Map<String, Value>,
    cards: &[QuotaCard],
    now: DateTime<Utc>,
) {
    for card in cards {
        if card.provider != "codex" || card.error.is_some() {
            continue;
        }
        let Some(captured_at) = card.captured_at else {
            continue;
        };
        if captured_at > now + Duration::minutes(5) || (now - captured_at) > Duration::hours(6) {
            continue;
        }
        let sel = card.selector.as_deref().unwrap_or(&card.key);
        for w in &card.windows {
            if w.unlimited {
                continue;
            }
            let Some(used) = w.used_percent else { continue };
            let Some(resets_at) = w.resets_at else { continue };
            let rem = (100.0 - used).clamp(0.0, 100.0);
            let ticks = window_duration_ticks(&w.label, w.duration_seconds);
            if ticks <= 0 {
                continue;
            }
            let key = reset_history_key(sel, &w.label, ticks);

            let plan = crate::providers::quota_tokens::normalize_codex_plan(card.badge.as_deref())
                .unwrap_or_default();
            let raw_prev = history.get(&key);
            if raw_prev
                .and_then(|v| parse_ts(v.get("capturedAt")))
                .is_some_and(|ts| ts >= captured_at)
            {
                continue;
            }
            let plan_matched_prev = raw_prev
                .filter(|v| {
                    v["plan"].as_str().is_none_or(|p| {
                        crate::providers::quota_tokens::normalize_codex_plan(Some(p))
                            .unwrap_or_default()
                            == plan
                    })
                })
                .cloned();
            // Retain existing valid `previousReset` across offline gaps > window_duration as long as
            // the account's plan has not changed; only gate NEW transition synthesis on cycle recency.
            let mut next_prev_reset = plan_matched_prev
                .as_ref()
                .and_then(|e| e.get("previousReset"))
                .cloned()
                .or_else(|| {
                    w.previous_reset
                        .as_ref()
                        .filter(|pr| {
                            !history.contains_key(&key)
                                && (0.0..=100.0).contains(&pr.remaining_percent)
                                && pr.captured_at < captured_at
                        })
                        .map(|pr| json!(pr))
                });
            let prev_entry = plan_matched_prev.as_ref().filter(|v| {
                parse_ts(v.get("capturedAt"))
                    .is_some_and(|ts| captured_at - ts <= Duration::seconds(ticks / 10_000_000))
            });
            let mut refill = prev_entry
                .and_then(|v| v.get("recentRefill"))
                .filter(|v| parse_ts(v.get("at")).is_some_and(|ts| now - ts <= Duration::minutes(5)))
                .cloned();

            if let Some(prev) = prev_entry
                && let (Some(prev_resets), Some(prev_rem), Some(prev_cap)) = (
                    parse_ts(prev.get("resetsAt")),
                    prev.get("remainingPercent").and_then(|v| v.as_f64()),
                    parse_ts(prev.get("capturedAt")),
                )
            {
                let prev_used = 100.0 - prev_rem;
                // Window rolled to a newer cycle (>= 20 min later than old reset) after real usage.
                let rolled_forward = resets_at > prev_resets + Duration::minutes(20);
                let passed_deadline = captured_at >= prev_resets - Duration::minutes(5);
                let refilled = used == 0.
                    && prev_used >= 1.
                    && captured_at - prev_cap <= Duration::minutes(15)
                    && (resets_at > prev_resets || passed_deadline);
                if used == 0. && prev_used >= 1. && captured_at - prev_cap <= Duration::minutes(15) {
                    refill = Some(
                        json!({"at":captured_at,"before":{"remainingPercent":prev_rem,"capturedAt":prev_cap}}),
                    );
                }
                if (rolled_forward && passed_deadline && prev_used >= 1.0) || refilled {
                    next_prev_reset = Some(json!({
                        "remainingPercent": (prev_rem * 10.0).round() / 10.0,
                        "capturedAt": prev_cap,
                    }));
                }
            }

            let mut obj = Map::new();
            if let Some(r) = refill {
                obj.insert("recentRefill".into(), r);
            }
            obj.insert("plan".into(), json!(plan));
            obj.insert("remainingPercent".into(), json!((rem * 10.0).round() / 10.0));
            obj.insert("resetsAt".into(), json!(resets_at));
            obj.insert("capturedAt".into(), json!(captured_at));
            if let Some(pr) = next_prev_reset {
                obj.insert("previousReset".into(), pr);
            }
            history.insert(key, Value::Object(obj));
        }
    }
    // Confirm simultaneous early refills only when observation intervals overlap
    // for distinct accounts with the same quota window.
    let candidates: Vec<_> = history
        .iter()
        .filter_map(|(key, value)| {
            let (account, window) = key.split_once('\0')?;
            let refill = value.get("recentRefill")?;
            let at = parse_ts(refill.get("at"))?;
            let before = refill.get("before")?;
            let start = parse_ts(before.get("capturedAt"))?;
            (start < at && at <= now && now - at <= Duration::minutes(5))
                .then_some((account, window, start, at, key, before))
        })
        .collect();
    let matches: Vec<_> = candidates
        .iter()
        .filter(|&&(account, window, start, at, _, _)| {
            candidates
                .iter()
                .any(|&(other, label, x, y, _, _)| account != other && window == label && start < y && x < at)
        })
        .map(|&(_, _, _, _, key, before)| (key.clone(), before.clone()))
        .collect();
    for (key, before) in matches {
        if let Some(Value::Object(obj)) = history.get_mut(&key) {
            obj.insert("previousReset".into(), before);
        }
    }
}

/// Update provider-agnostic `resetHistory` in place for non-Codex providers (notably Antigravity,
/// plus Claude/Grok/Copilot/Cursor/OpenCode).
/// Handles AGY `resets_at: None` transitions, official same-`resets_at` mid-cycle resets, 5m/15m
/// cooldown lag, idle `0% -> 0%` rolling `5h` filtering, canonical window-label normalization,
/// offline retention of existing `previousReset`, and read-only backfill from `QuotaRateHistory`.
pub fn update_provider_reset_history(
    history: &mut Map<String, Value>,
    cards: &[QuotaCard],
    rate_history: Option<&QuotaRateHistory>,
    now: DateTime<Utc>,
) {
    for card in cards {
        if card.provider == "codex" || card.error.is_some() {
            continue;
        }
        let Some(captured_at) = card.captured_at else {
            continue;
        };
        if captured_at > now + Duration::minutes(5) || (now - captured_at) > Duration::hours(6) {
            continue;
        }
        let sel = card.selector.as_deref().unwrap_or(&card.key);
        let is_agy = card.provider == "antigravity";

        for w in &card.windows {
            if w.unlimited {
                continue;
            }
            let Some(used) = w.used_percent else { continue };
            let rem = (100.0 - used).clamp(0.0, 100.0);
            let dur_secs = if w.duration_seconds > 0 {
                w.duration_seconds
            } else {
                super::vault_fetch::infer_window_duration_for(
                    &card.provider,
                    &w.label,
                    w.resets_at,
                    captured_at,
                )
            };
            let ticks = dur_secs.saturating_mul(10_000_000);
            if ticks <= 0 && !is_agy {
                continue;
            }
            let key = provider_reset_history_key(&card.provider, sel, &w.label, ticks);

            let raw_prev = history.get(&key);
            if let Some(prev_val) = raw_prev
                && parse_ts(prev_val.get("capturedAt")).is_some_and(|ts| ts >= captured_at)
            {
                // Entry already up to date (e.g. AGY card reused during cooldown); backfill
                // missing `previousReset` from `QuotaRateHistory` if available.
                if is_agy
                    && prev_val.get("previousReset").is_none()
                    && let Some(bf) = rate_history
                        .and_then(|rh| backfill_agy_previous_reset_from_rate_history(rh, card, w))
                    && let Some(Value::Object(obj)) = history.get_mut(&key)
                {
                    obj.insert("previousReset".into(), json!(bf));
                }
                continue;
            }

            let prev_cloned = raw_prev.cloned();
            let mut next_prev_reset = prev_cloned
                .as_ref()
                .and_then(|e| e.get("previousReset"))
                .cloned()
                .or_else(|| {
                    w.previous_reset
                        .as_ref()
                        .filter(|pr| {
                            !history.contains_key(&key)
                                && (0.0..=100.0).contains(&pr.remaining_percent)
                                && pr.captured_at < captured_at
                        })
                        .map(|pr| json!(pr))
                })
                .or_else(|| {
                    is_agy
                        .then(|| {
                            rate_history.and_then(|rh| {
                                backfill_agy_previous_reset_from_rate_history(rh, card, w)
                            })
                        })
                        .flatten()
                        .map(|pr| json!(pr))
                });

            if let Some(prev) = &prev_cloned
                && let (Some(prev_rem), Some(prev_cap)) = (
                    prev.get("remainingPercent").and_then(|v| v.as_f64()),
                    parse_ts(prev.get("capturedAt")),
                )
            {
                let prev_used = (100.0 - prev_rem).clamp(0.0, 100.0);
                let prev_resets = parse_ts(prev.get("resetsAt"));
                let is_reset = if is_agy {
                    is_agy_reset_edge(
                        prev_used,
                        prev_resets,
                        prev_cap,
                        used,
                        w.resets_at,
                        captured_at,
                        dur_secs,
                    )
                } else {
                    let within_cycle =
                        dur_secs <= 0 || captured_at - prev_cap <= Duration::seconds(dur_secs);
                    within_cycle
                        && prev_used >= 1.0
                        && captured_at > prev_cap
                        && match (prev_resets, w.resets_at) {
                            (Some(pr), Some(nr)) => {
                                nr > pr + Duration::minutes(20)
                                    && captured_at >= pr - Duration::minutes(5)
                            }
                            (Some(_), None) => used < 1.0,
                            _ => false,
                        }
                };
                if is_reset {
                    next_prev_reset = Some(json!({
                        "remainingPercent": (prev_rem * 10.0).round() / 10.0,
                        "capturedAt": prev_cap,
                    }));
                }
            }

            let mut obj = Map::new();
            obj.insert("provider".into(), json!(card.provider));
            obj.insert(
                "window".into(),
                json!(canonical_reset_window_label(&card.provider, &w.label)),
            );
            obj.insert("remainingPercent".into(), json!((rem * 10.0).round() / 10.0));
            if let Some(ra) = w.resets_at {
                obj.insert("resetsAt".into(), json!(ra));
            }
            obj.insert("capturedAt".into(), json!(captured_at));
            if let Some(pr) = next_prev_reset {
                obj.insert("previousReset".into(), pr);
            }
            history.insert(key, Value::Object(obj));
        }
    }
}

/// Pure Rust Codex Usage Strategy — recommends which Codex account to use right now so quota
/// (and expiring reset credits) are consumed before resetting without hitting walls.
pub fn recommend_codex_accounts(cards: &[QuotaCard], now: DateTime<Utc>) -> Vec<CodexAccountAdvice> {
    let max_age = Duration::minutes(45);
    let mut rows = Vec::new();

    for card in cards {
        if card.provider != "codex" {
            continue;
        }
        let plan_low = card.badge.as_deref().unwrap_or("").to_ascii_lowercase();
        if plan_low == "free" || plan_low.contains("api") {
            continue;
        }
        let w5 = card.windows.iter().find(|w| w.label == "5h");
        let w7 = card.windows.iter().find(|w| w.label == "7d" || w.label == "1w");
        let rem_5h = w5.and_then(|w| w.remaining_percent());
        let rem_7d = w7.and_then(|w| w.remaining_percent());
        let min_rem = match (rem_5h, rem_7d) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let stale = card.captured_at.is_none_or(|c| (now - c) > max_age);

        // Prefer weekly (7d/1w) reset deadline for strategic account switching; fall back to earliest window reset.
        let reset_deadline = w7
            .and_then(|w| w.resets_at.filter(|&r| r > now))
            .or_else(|| {
                card.windows
                    .iter()
                    .filter_map(|w| w.resets_at.filter(|&r| r > now))
                    .min()
            });
        let card_expiry = card
            .reset_cards
            .as_ref()
            .filter(|rc| rc.available_count > 0)
            .and_then(|rc| rc.next_expiry.filter(|&e| e > now));

        let (next_deadline, deadline_kind) = match (card_expiry, reset_deadline) {
            (Some(ce), Some(re)) if ce < re => (Some(ce), Some("resetCredit".to_string())),
            (Some(ce), None) => (Some(ce), Some("resetCredit".to_string())),
            (_, Some(re)) => (Some(re), Some("reset".to_string())),
            _ => (None, None),
        };

        let sub_expired = card
            .subscription_active_until
            .is_some_and(|exp| exp <= now);

        let depleted_all_past_reset = min_rem.is_some_and(|m| m <= 1.0) && {
            let depleted_wins: Vec<&QuotaWindow> = [w5, w7]
                .into_iter()
                .flatten()
                .filter(|w| w.remaining_percent().is_some_and(|r| r <= 1.0))
                .collect();
            !depleted_wins.is_empty()
                && depleted_wins
                    .iter()
                    .all(|w| w.resets_at.is_some_and(|r| r <= now))
        };

        let (state, reason_zh, reason_en) = if sub_expired {
            (
                "expired",
                "订阅已到期 · 需续费或切换账号".into(),
                "Subscription expired · renew or switch".into(),
            )
        } else if card.error.is_some() && card.windows.is_empty() {
            (
                "refresh",
                format!("额度待刷新（{}）", card.error.as_deref().unwrap_or("错误")),
                format!("Needs refresh ({})", card.error.as_deref().unwrap_or("error")),
            )
        } else if depleted_all_past_reset {
            (
                "refresh",
                "重置时间已到 · 等待刷新额度".into(),
                "Reset time reached · awaiting refresh".into(),
            )
        } else if min_rem.is_some_and(|m| m <= 1.0) {
            let wait_txt = reset_deadline
                .map(|r| fmt_dur_short(r - now))
                .unwrap_or_else(|| "—".into());
            (
                "waiting",
                format!("额度已耗尽 · 约 {wait_txt} 后重置"),
                format!("Depleted · resets in {wait_txt}"),
            )
        } else if stale && min_rem.is_none() {
            (
                "refresh",
                "尚未采集最新额度".into(),
                "Quota not yet observed".into(),
            )
        } else {
            let mut parts_zh = Vec::new();
            let mut parts_en = Vec::new();
            if let Some(rc) = &card.reset_cards
                && rc.available_count > 0
            {
                if let Some(exp) = rc.next_expiry {
                    if exp > now {
                        let d = fmt_dur_short(exp - now);
                        parts_zh.push(format!("{} 张重置卡 {d} 后到期", rc.available_count));
                        parts_en.push(format!("{} reset card(s) expire in {d}", rc.available_count));
                    } else {
                        parts_zh.push(format!("{} 张重置卡已过到期时间 · 待刷新", rc.available_count));
                        parts_en.push(format!("{} reset card(s) expired · refresh", rc.available_count));
                    }
                } else {
                    parts_zh.push(format!("可用 {} 张重置卡", rc.available_count));
                    parts_en.push(format!("{} reset card(s) available", rc.available_count));
                }
            }
            if let Some(re) = reset_deadline {
                let d = fmt_dur_short(re - now);
                if (re - now) <= Duration::hours(24) {
                    parts_zh.push(format!("窗口将于 {d} 内重置，建议优先消耗"));
                    parts_en.push(format!("Resets in {d} — prioritize before reset"));
                } else {
                    parts_zh.push(format!("距下次重置 {d}"));
                    parts_en.push(format!("Next reset in {d}"));
                }
            }
            if parts_zh.is_empty() {
                parts_zh.push("余额充足，可直接使用".into());
                parts_en.push("Healthy quota available".into());
            }
            ("ready", parts_zh.join(" · "), parts_en.join(" · "))
        };

        rows.push(CodexAccountAdvice {
            key: card.key.clone(),
            selector: card.selector.clone(),
            label: card.label.clone(),
            account_hint: card.account_hint.clone(),
            badge: card.badge.clone(),
            state: state.into(),
            priority: None,
            active: card.active,
            rem_5h,
            rem_7d,
            next_deadline,
            deadline_kind,
            reset_cards: card.reset_cards.clone(),
            reason_zh,
            reason_en,
        });
    }

    let state_rank = |s: &str| match s {
        "ready" => 0,
        "waiting" => 1,
        "refresh" => 2,
        _ => 3,
    };
    rows.sort_by(|a, b| {
        let a_low = a.rem_5h.unwrap_or(100.0).min(a.rem_7d.unwrap_or(100.0)) < 5.0;
        let b_low = b.rem_5h.unwrap_or(100.0).min(b.rem_7d.unwrap_or(100.0)) < 5.0;
        state_rank(&a.state)
            .cmp(&state_rank(&b.state))
            .then_with(|| a_low.cmp(&b_low))
            .then_with(|| {
                a.next_deadline
                    .unwrap_or(DateTime::<Utc>::MAX_UTC)
                    .cmp(&b.next_deadline.unwrap_or(DateTime::<Utc>::MAX_UTC))
            })
            .then_with(|| {
                let active_cards = |r: &CodexAccountAdvice| {
                    r.reset_cards
                        .as_ref()
                        .filter(|rc| rc.next_expiry.is_none_or(|e| e > now))
                        .map(|rc| rc.available_count)
                        .unwrap_or(0)
                };
                active_cards(b).cmp(&active_cards(a))
            })
            .then_with(|| {
                b.rem_7d
                    .unwrap_or(-1.0)
                    .total_cmp(&a.rem_7d.unwrap_or(-1.0))
            })
            .then_with(|| b.active.cmp(&a.active))
            .then_with(|| a.key.cmp(&b.key))
    });

    let mut prio = 1usize;
    for r in &mut rows {
        if r.state == "ready" {
            r.priority = Some(prio);
            prio += 1;
        }
    }
    rows
}

fn fmt_dur_short(d: Duration) -> String {
    let mins = d.num_minutes().max(1);
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 48 * 60 {
        format!("{}h {}m", mins / 60, mins % 60)
    } else {
        format!("{}d {}h", mins / (24 * 60), (mins / 60) % 24)
    }
}

/// Tracks quota usage milestones (25%, 50%, 75%, 90%, 100%) per account window cycle.
/// First observation establishes baseline without alerting; crossing multiple thresholds emits
/// only the highest milestone; simultaneous triggers across accounts merge into one notification.
#[derive(Default)]
pub struct QuotaMilestoneTracker {
    seen: HashMap<String, (Option<DateTime<Utc>>, i32)>,
}

const MILESTONES: &[i32] = &[25, 50, 75, 90, 100];

impl QuotaMilestoneTracker {
    pub fn evaluate(&mut self, cards: &[QuotaCard], enabled: bool, zh: bool) -> Option<QuotaAlertEvent> {
        let mut triggers: Vec<(i32, String)> = Vec::new();
        for card in cards {
            if card.error.is_some() {
                continue;
            }
            for w in &card.windows {
                if w.unlimited {
                    continue;
                }
                let Some(used) = w.used_percent else { continue };
                let highest = MILESTONES
                    .iter()
                    .copied()
                    .filter(|&m| used >= m as f64 - 0.05)
                    .max()
                    .unwrap_or(0);
                let key = format!("{}\0{}", card.key, w.label);
                match self.seen.get_mut(&key) {
                    None => {
                        // Establish baseline silently on first sample.
                        self.seen.insert(key, (w.resets_at, highest));
                    }
                    Some((prev_reset, prev_m)) => {
                        // Cycle reset check: if deadline shifted forward or usage dropped significantly, reset milestone.
                        let cycle_reset = match (*prev_reset, w.resets_at) {
                            (Some(pr), Some(nr)) => nr > pr + Duration::minutes(20),
                            _ => false,
                        } || (highest + 20 <= *prev_m);
                        if cycle_reset {
                            *prev_reset = w.resets_at;
                            *prev_m = highest;
                        } else if highest > *prev_m {
                            *prev_reset = w.resets_at;
                            *prev_m = highest;
                            if enabled && highest >= 25 {
                                let rem = (100.0 - used).clamp(0.0, 100.0);
                                let reset_sfx = w
                                    .resets_at
                                    .filter(|&r| r > Utc::now())
                                    .map(|r| format!(" ({})", fmt_dur_short(r - Utc::now())))
                                    .unwrap_or_default();
                                let line = if zh {
                                    format!(
                                        "{} ({}) 已用 {}% · 剩余 {:.0}%{}",
                                        card.label, w.label, highest, rem, reset_sfx
                                    )
                                } else {
                                    format!(
                                        "{} ({}) reached {}% used · {:.0}% left{}",
                                        card.label, w.label, highest, rem, reset_sfx
                                    )
                                };
                                triggers.push((highest, line));
                            }
                        }
                    }
                }
            }
        }
        if !enabled || triggers.is_empty() {
            return None;
        }
        triggers.sort_by_key(|t| std::cmp::Reverse(t.0));
        let max_level = triggers[0].0;
        let warning = max_level >= 90;
        let title = if zh {
            if max_level >= 100 {
                "ZGSTokenBar · 额度已耗尽".to_string()
            } else if warning {
                "ZGSTokenBar · 额度即将耗尽".to_string()
            } else {
                "ZGSTokenBar · 额度使用提醒".to_string()
            }
        } else if max_level >= 100 {
            "ZGSTokenBar · Quota Depleted".to_string()
        } else if warning {
            "ZGSTokenBar · Low Quota Warning".to_string()
        } else {
            "ZGSTokenBar · Quota Milestone".to_string()
        };
        let mut lines: Vec<String> = triggers.iter().take(3).map(|(_, l)| l.clone()).collect();
        if triggers.len() > 3 {
            lines.push(if zh {
                format!("另有 {} 项窗口触发提醒", triggers.len() - 3)
            } else {
                format!("+{} more quota windows", triggers.len() - 3)
            });
        }
        Some(QuotaAlertEvent {
            title,
            body: lines.join("\n"),
            warning,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_codex_card(key: &str, used_5h: f64, used_7d: f64, reset_7d: DateTime<Utc>, now: DateTime<Utc>) -> QuotaCard {
        QuotaCard {
            key: key.into(),
            provider: "codex".into(),
            label: key.into(),
            badge: Some("Pro".into()),
            accent: "#45bfa3".into(),
            active: false,
            account_hint: None,
            selector: Some(key.into()),
            identity_hash: None,
            source: "cockpit".into(),
            windows: vec![
                QuotaWindow {
                    label: "5h".into(),
                    used_percent: Some(used_5h),
                    resets_at: Some(now + Duration::hours(3)),
                    duration_seconds: 18_000,
                    unlimited: false,
                    previous_reset: None,
                    pace_hint: None,
                    pace: None,
                    token_estimate: None,
                },
                QuotaWindow {
                    label: "7d".into(),
                    used_percent: Some(used_7d),
                    resets_at: Some(reset_7d),
                    duration_seconds: 604_800,
                    unlimited: false,
                    previous_reset: None,
                    pace_hint: None,
                    pace: None,
                    token_estimate: None,
                },
            ],
            balance_text: None,
            credits_balance: None,
            subscription_active_until: None,
            benefits: Default::default(),
            reset_cards: None,
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            captured_at: Some(now),
            attempted_at: Some(now),
            error: None,
        }
    }

    #[test]
    fn reset_tracker_records_previous_reset_only_after_real_consumption() {
        let now = Utc::now();
        let mut hist = Map::new();
        let old_reset = now - Duration::minutes(10);
        let c1 = mk_codex_card("sel1", 65.0, 40.0, old_reset, now - Duration::minutes(30));
        update_codex_reset_history(&mut hist, &[c1], now - Duration::minutes(30));
        assert!(lookup_previous_reset(&hist, "sel1", "7d", 604_800 * 10_000_000).is_none());

        // Cycle advances past old_reset -> should record 60% remaining before reset!
        let c2 = mk_codex_card("sel1", 5.0, 2.0, now + Duration::days(7), now);
        update_codex_reset_history(&mut hist, &[c2], now);
        let pr = lookup_previous_reset(&hist, "sel1", "7d", 604_800 * 10_000_000).unwrap();
        assert!((pr.remaining_percent - 60.0).abs() < 0.2);
    }

    #[test]
    fn previous_reset_obeys_plan_window_and_chronology() {
        let now = Utc::now();
        let reset = now + Duration::days(3);
        let mut h = Map::new();
        let a = mk_codex_card("a", 45., 25., reset, now - Duration::minutes(2));
        let b = mk_codex_card("b", 33., 10., reset, now - Duration::minutes(2));
        update_codex_reset_history(&mut h, &[a.clone(), b], now);
        let c = mk_codex_card("a", 0., 0., reset, now);
        let d = mk_codex_card("b", 0., 0., reset, now);
        update_codex_reset_history(&mut h, &[c.clone(), d], now);
        let ticks = window_duration_ticks("7d", 604800);
        assert_eq!(lookup_previous_reset(&h, "a", "7d", ticks).unwrap().remaining_percent, 75.);
        assert!(lookup_previous_reset(&h, "a", "7d", ticks + 10).is_none());
        let state = h.clone();
        update_codex_reset_history(&mut h, &[a], now);
        assert_eq!(state, h);
        let mut new = c;
        new.badge = Some("changed".into());
        new.captured_at = Some(now + Duration::minutes(1));
        update_codex_reset_history(&mut h, &[new], now + Duration::minutes(1));
        assert!(lookup_previous_reset(&h, "a", "7d", ticks).is_none());
    }

    #[test]
    fn strategy_prioritizes_earliest_resetting_ready_account() {
        let now = Utc::now();
        let soon = mk_codex_card("soon", 20.0, 50.0, now + Duration::hours(8), now);
        let later = mk_codex_card("later", 10.0, 10.0, now + Duration::days(5), now);
        let depleted = mk_codex_card("dep", 100.0, 100.0, now + Duration::hours(2), now);
        let advice = recommend_codex_accounts(&[later, depleted, soon], now);
        assert_eq!(advice[0].key, "soon");
        assert_eq!(advice[0].priority, Some(1));
        assert_eq!(advice[1].key, "later");
        assert_eq!(advice[1].priority, Some(2));
        assert_eq!(advice[2].key, "dep");
        assert_eq!(advice[2].state, "waiting");
        assert_eq!(advice[2].priority, None);
    }

    #[test]
    fn milestone_tracker_establishes_baseline_and_merges_alerts() {
        let now = Utc::now();
        let mut tracker = QuotaMilestoneTracker::default();
        let c1 = mk_codex_card("a1", 50.0, 40.0, now + Duration::days(4), now);
        // Baseline sample -> no alert
        assert!(tracker.evaluate(&[c1], true, true).is_none());
        // Jump to 92% -> warning alert fires once
        let c2 = mk_codex_card("a1", 92.0, 40.0, now + Duration::days(4), now + Duration::minutes(5));
        let alert = tracker.evaluate(std::slice::from_ref(&c2), true, true).unwrap();
        assert!(alert.warning);
        assert!(alert.body.contains("90%"));
        // Same reading again -> deduplicated!
        assert!(tracker.evaluate(&[c2], true, true).is_none());
    }

    #[test]
    fn stabilizer_holds_unconfirmed_drop_and_weekly_blocked_triggers() {
        let now = Utc::now();
        let mut stab = QuotaSnapshotStabilizer::default();
        let mut c1 = vec![mk_codex_card("s1", 20.0, 30.0, now + Duration::days(3), now)];
        stab.stabilize(&mut c1, now);
        assert_eq!(c1[0].windows[0].used_percent, Some(20.0));

        // Single 35% spike (+15% jump) is held at 20%
        let mut c2 = vec![mk_codex_card("s1", 35.0, 30.0, now + Duration::days(3), now + Duration::minutes(1))];
        stab.stabilize(&mut c2, now + Duration::minutes(1));
        assert_eq!(c2[0].windows[0].used_percent, Some(20.0));

        // Second consecutive reading confirms 35%
        let mut c3 = vec![mk_codex_card("s1", 35.0, 30.0, now + Duration::days(3), now + Duration::minutes(2))];
        stab.stabilize(&mut c3, now + Duration::minutes(2));
        assert_eq!(c3[0].windows[0].used_percent, Some(35.0));

        // WeeklyBlocked: 5h has 80% remaining while 7d is 100% used
        let blocked_card = mk_codex_card("b1", 20.0, 100.0, now + Duration::days(2), now);
        let pace = compute_pace_info_with_context(
            &blocked_card.windows[0],
            &[],
            &blocked_card.windows,
            now,
        )
        .unwrap();
        assert_eq!(pace.status, "weekly_blocked");
    }

    #[test]
    fn pace_isolates_weekly_blocked_by_group_and_handles_unknown_duration_samples() {
        let now = Utc::now();
        let gem_7d_reset = now + Duration::days(6);
        let claude_7d_reset = now + Duration::days(2);
        let gem_5h_reset = now + Duration::hours(2);
        let agy_windows = vec![
            QuotaWindow {
                label: "Gemini · 7d".into(),
                used_percent: Some(5.0),
                resets_at: Some(gem_7d_reset),
                duration_seconds: 604_800,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
            QuotaWindow {
                label: "Gemini · 5h".into(),
                used_percent: Some(70.0),
                resets_at: Some(gem_5h_reset),
                duration_seconds: 18_000,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
            QuotaWindow {
                label: "Claude/GPT · 7d".into(),
                used_percent: Some(100.0),
                resets_at: Some(claude_7d_reset),
                duration_seconds: 604_800,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
            QuotaWindow {
                label: "Claude/GPT · 5h".into(),
                used_percent: Some(10.0),
                resets_at: Some(gem_5h_reset),
                duration_seconds: 18_000,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
        ];

        // Claude/GPT · 7d being 100% used must NOT block Gemini · 5h!
        let gem_5h_pace =
            compute_pace_info_with_context(&agy_windows[1], &[], &agy_windows, now).unwrap();
        assert_eq!(gem_5h_pace.status, "warning");
        assert!(gem_5h_pace.hours_to_empty.is_some());
        assert!(gem_5h_pace.label_zh.contains("耗尽"));

        // Claude/GPT · 5h IS blocked by Claude/GPT · 7d, with Claude/GPT · 7d's reset time.
        let claude_5h_pace =
            compute_pace_info_with_context(&agy_windows[3], &[], &agy_windows, now).unwrap();
        assert_eq!(claude_5h_pace.status, "weekly_blocked");
        assert_eq!(weekly_release_for(&agy_windows, Some(&agy_windows[3]), now), Some(claude_7d_reset));
        assert_eq!(weekly_release_for(&agy_windows, Some(&agy_windows[1]), now), None);

        // Claude model-specific Opus · 1w must NOT block account-wide 5h!
        let claude_wins = vec![
            QuotaWindow {
                label: "5h".into(),
                used_percent: Some(25.0),
                resets_at: Some(now + Duration::hours(3)),
                duration_seconds: 18_000,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
            QuotaWindow {
                label: "Opus · 1w".into(),
                used_percent: Some(100.0),
                resets_at: Some(now + Duration::days(3)),
                duration_seconds: 604_800,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
        ];
        let claude_5h =
            compute_pace_info_with_context(&claude_wins[0], &[], &claude_wins, now).unwrap();
        assert_ne!(claude_5h.status, "weekly_blocked");

        // Unknown duration_seconds (0) still computes depletion ETA from QuotaRateHistory samples,
        // ignoring stale pre-cycle `resets_at: None` idle samples.
        let unknown_dur = QuotaWindow {
            label: "Gemini Neon (XHigh)".into(),
            used_percent: Some(90.0),
            resets_at: Some(now + Duration::hours(2)),
            duration_seconds: 0,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let samples = vec![
            QuotaRateSample {
                captured_at: now - Duration::hours(5),
                used_percent: 0.0,
                resets_at: None,
            },
            QuotaRateSample {
                captured_at: now - Duration::minutes(60),
                used_percent: 60.0,
                resets_at: unknown_dur.resets_at,
            },
            QuotaRateSample {
                captured_at: now,
                used_percent: 90.0,
                resets_at: unknown_dur.resets_at,
            },
        ];
        let pace_unknown =
            compute_pace_info_with_context(&unknown_dur, &samples, &[], now).unwrap();
        assert_eq!(pace_unknown.status, "warning");
        // 30%/h burn with 10% remaining -> ~20m to empty (NOT diluted by the 5h-old None sample!).
        let hrs = pace_unknown.hours_to_empty.unwrap();
        assert!((hrs - (1.0 / 3.0)).abs() < 0.05, "unexpected hrs={hrs}");
        assert!(pace_unknown.label_zh.contains("20m"));

        // Exhausted window with unknown duration and no resets_at still reports `exhausted`.
        let exhausted = QuotaWindow {
            label: "Custom".into(),
            used_percent: Some(100.0),
            resets_at: None,
            duration_seconds: 0,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let pace_ex = compute_pace_info_with_context(&exhausted, &[], &[], now).unwrap();
        assert_eq!(pace_ex.status, "exhausted");
    }

    #[test]
    fn ct_ewls_is_sampling_invariant_cancels_jitter_and_recovers_integer_staircase() {
        // 1) Exact sampling-density invariance on a linear trajectory (true 5%/h).
        let coarse = vec![(0.0, 0.0), (10.0 * 3600.0, 50.0)];
        let dense: Vec<(f64, f64)> = (0..=100)
            .map(|i| (i as f64 * 360.0, i as f64 * 0.5))
            .collect();
        let r_coarse = ct_ewls_rate(&coarse, 3600.0).unwrap() * 3600.0;
        let r_dense = ct_ewls_rate(&dense, 3600.0).unwrap() * 3600.0;
        assert!((r_coarse - 5.0).abs() < 1e-9, "coarse={r_coarse}");
        assert!((r_dense - 5.0).abs() < 1e-9, "dense={r_dense}");

        // 2) Tiny d = dt/tau numerical stability (Taylor branch, d < 1e-2).
        let tiny = vec![(0.0, 10.0), (300.0, 12.5)]; // 30%/h over 5 min
        let r_tiny = ct_ewls_rate(&tiny, 24.0 * 3600.0).unwrap() * 3600.0;
        assert!((r_tiny - 30.0).abs() < 1e-6, "tiny={r_tiny}");

        // 3) Zero-mean AGY ±0.4% jitter over 4h stays near zero on short scale.
        let mut jitter = vec![(0.0, 0.0)];
        let base_t = 116.0 * 3600.0;
        for i in 0..40 {
            let t = base_t + i as f64 * 360.0;
            let u = 50.0 + if i % 2 == 0 { -0.4 } else { 0.4 };
            jitter.push((t, u));
        }
        let r_jit = ct_ewls_rate(&jitter, 30.0 * 60.0).unwrap() * 3600.0;
        assert!(r_jit < 0.05, "jitter leaked into short rate: {r_jit}%/h");

        // 4) Codex 1% integer staircase at true 3%/h recovers within 5% even right after a step.
        let stair: Vec<(f64, f64)> = (0..=120)
            .map(|i| {
                let hrs = i as f64 * 2.0 / 60.0;
                (hrs * 3600.0, (hrs * 3.0).floor())
            })
            .collect();
        let r_stair = ct_ewls_rate(&stair, 25.0 * 60.0).unwrap() * 3600.0;
        assert!((r_stair - 3.0).abs() < 0.2, "stair={r_stair}");
    }

    #[test]
    fn pace_horizon_matching_handles_circadian_imminent_idle_stale_and_quantization() {
        let now = Utc::now();

        // 1) 7d window: 4 days steady 10%/day (40%), then 2h afternoon sprint (+6% -> 46%).
        // Horizon-matched circadian model must NOT panic from a 2h daytime sprint.
        let reset_7d = now + Duration::hours(70);
        let w7_steady = QuotaWindow {
            label: "Gemini · 7d".into(),
            used_percent: Some(46.0),
            resets_at: Some(reset_7d),
            duration_seconds: 7 * 86_400,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let sprint_samples = vec![
            QuotaRateSample { captured_at: now - Duration::hours(2), used_percent: 40.0, resets_at: Some(reset_7d) },
            QuotaRateSample { captured_at: now - Duration::hours(1), used_percent: 43.0, resets_at: Some(reset_7d) },
            QuotaRateSample { captured_at: now, used_percent: 46.0, resets_at: Some(reset_7d) },
        ];
        let p_steady =
            compute_pace_info_observed(&w7_steady, &sprint_samples, &[], Some(now), now).unwrap();
        assert_eq!(p_steady.status, "safe", "expected safe, got {p_steady:?}");

        // 2) 7d window near empty (95% used, 5% left) with active +8%/h burst:
        // Short horizon automatically increases active-session weight and warns promptly (< 3h).
        let reset_low = now + Duration::hours(54);
        let w7_low = QuotaWindow {
            label: "Claude/GPT · 7d".into(),
            used_percent: Some(95.0),
            resets_at: Some(reset_low),
            duration_seconds: 7 * 86_400,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let low_samples = vec![
            QuotaRateSample { captured_at: now - Duration::hours(1), used_percent: 87.0, resets_at: Some(reset_low) },
            QuotaRateSample { captured_at: now - Duration::minutes(30), used_percent: 91.0, resets_at: Some(reset_low) },
            QuotaRateSample { captured_at: now, used_percent: 95.0, resets_at: Some(reset_low) },
        ];
        let p_low =
            compute_pace_info_observed(&w7_low, &low_samples, &[], Some(now), now).unwrap();
        assert_eq!(p_low.status, "warning");
        assert!(p_low.hours_to_empty.unwrap() < 2.5, "unexpected hrs={:?}", p_low.hours_to_empty);

        // 3) 5h window: early 1h burst (40%), then 1.5h completely idle -> smoothly relaxes to safe
        // instead of falling back to cycle_burn when recent delta is 0.
        let reset_5h = now + Duration::hours(2) + Duration::minutes(30);
        let w5_idle = QuotaWindow {
            label: "5h".into(),
            used_percent: Some(40.0),
            resets_at: Some(reset_5h),
            duration_seconds: 5 * 3600,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let idle_samples = vec![
            QuotaRateSample { captured_at: now - Duration::minutes(150), used_percent: 0.0, resets_at: Some(reset_5h) },
            QuotaRateSample { captured_at: now - Duration::minutes(90), used_percent: 40.0, resets_at: Some(reset_5h) },
            QuotaRateSample { captured_at: now - Duration::minutes(45), used_percent: 40.0, resets_at: Some(reset_5h) },
            QuotaRateSample { captured_at: now, used_percent: 40.0, resets_at: Some(reset_5h) },
        ];
        let p_idle =
            compute_pace_info_observed(&w5_idle, &idle_samples, &[], Some(now), now).unwrap();
        assert_eq!(p_idle.status, "safe", "idle 5h should relax to safe: {p_idle:?}");
        assert!(p_idle.projected_remaining_percent.unwrap() > 45.0);

        // 4) Stale cached reading (21h old on 7d) must NOT fabricate a live burn forecast.
        let stale_cap = now - Duration::hours(21);
        assert!(compute_pace_info_observed(&w7_low, &[], &[], Some(stale_cap), now).is_none());

        // 5) Early 1% integer tick 10 minutes after a 7d reset must NOT blow up into a fake ETA.
        let w7_early = QuotaWindow {
            label: "7d".into(),
            used_percent: Some(1.0),
            resets_at: Some(now + Duration::days(7) - Duration::minutes(10)),
            duration_seconds: 7 * 86_400,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        assert!(compute_pace_info_observed(&w7_early, &[], &[], Some(now), now).is_none());
    }

    #[test]
    fn rate_history_compacts_multi_resolution_across_7d_and_dedups_stale_snapshots() {
        let base = Utc::now() - Duration::hours(168);
        let reset = base + Duration::hours(168);
        let mut hist = QuotaRateHistory::default();

        // Simulate 1-minute/2-minute active polling across a full 7 days (5,040 ticks!).
        for step in 0..=5040 {
            let t = base + Duration::minutes(step * 2);
            let used = (step as f64 / 5040.0) * 80.0;
            let mut card = mk_codex_card("active", 10.0, used, reset, t);
            card.windows.remove(0);
            hist.record(&[card], t);
        }
        let end = base + Duration::hours(168);
        let samples = hist.samples_for("active", "7d");
        assert!(samples.len() <= 420, "compaction cap exceeded: {}", samples.len());
        let span_hours = (samples.last().unwrap().captured_at - samples.first().unwrap().captured_at)
            .num_hours();
        assert!(span_hours >= 165, "expected full 7d span, got {span_hours}h");
        // Last 6h must preserve fine resolution (>= 120 samples).
        let recent_6h = samples
            .iter()
            .filter(|s| (end - s.captured_at) <= Duration::hours(6))
            .count();
        assert!(recent_6h >= 120, "expected fine 6h tail, got {recent_6h} samples");

        // Stale cached card with frozen captured_at must record only 1 point across repeated polls.
        let stale_cap = end - Duration::hours(20);
        for k in 0..10 {
            let poll_t = end + Duration::minutes(k * 5);
            let mut stale = mk_codex_card("stale", 0.0, 45.0, reset, stale_cap);
            stale.windows.remove(0);
            hist.record(&[stale], poll_t);
        }
        assert_eq!(hist.samples_for("stale", "7d").len(), 1);
    }

    #[test]
    fn rate_history_high_frequency_jitter_never_evicts_circadian_tiers_and_migrates_legacy_v0() {
        // 1) 162h of baseline points followed by 6h of 30s polling with ±0.5% jitter (720 ticks!)
        // must thin 0..6h first and preserve the full ~168h circadian span inside <= 420 points.
        let start = Utc::now() - Duration::hours(168);
        let reset = start + Duration::hours(168);
        let mut hist = QuotaRateHistory::default();
        for hr in 0..162 {
            let t = start + Duration::hours(hr);
            let mut card = mk_codex_card("jitter", 0.0, (hr as f64 / 168.0) * 60.0, reset, t);
            card.windows.remove(0);
            hist.record(&[card], t);
        }
        let burst_start = start + Duration::hours(162);
        for step in 1..=720 {
            let t = burst_start + Duration::seconds(step * 30);
            let u = 58.0 + if step % 2 == 0 { 0.6 } else { 0.0 };
            let mut card = mk_codex_card("jitter", 0.0, u, reset, t);
            card.windows.remove(0);
            hist.record(&[card], t);
        }
        let samples = hist.samples_for("jitter", "7d");
        assert!(samples.len() <= 420, "exceeded cap: {}", samples.len());
        let span_hours = (samples.last().unwrap().captured_at - samples.first().unwrap().captured_at)
            .num_hours();
        assert!(
            span_hours >= 165,
            "high-frequency 30s jitter evicted multi-day circadian tiers: span={span_hours}h len={}",
            samples.len()
        );
        let recent_6h = samples
            .iter()
            .filter(|s| (start + Duration::hours(168) - s.captured_at) <= Duration::hours(6))
            .count();
        assert!(recent_6h >= 120, "expected >=120 fine points in 0..6h, got {recent_6h}");

        // 2) Legacy v0 quota-rate-history.json (no `version` field) resets cleanly to v2 on load,
        // while future schema versions enter write_protected mode without overwriting.
        let tmp = std::env::temp_dir().join(format!(
            "ztb-rate-hist-mig-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let paths = AppPaths::for_data_dir(tmp.clone());
        let legacy_json = json!({
            "series": {
                "stale\x007d": [{
                    "capturedAt": Utc::now(),
                    "usedPercent": 40.0,
                    "resetsAt": reset,
                }]
            }
        });
        std::fs::write(
            paths.quota_rate_history_path(),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();
        let migrated = QuotaRateHistory::load(&paths);
        assert_eq!(migrated.version, QUOTA_RATE_HISTORY_VERSION);
        assert!(migrated.series.is_empty(), "legacy v0 now-stamped plateau must reset on v2 load");
        assert!(!migrated.write_protected);

        let future_json = json!({ "version": 99, "series": {} });
        std::fs::write(
            paths.quota_rate_history_path(),
            serde_json::to_vec(&future_json).unwrap(),
        )
        .unwrap();
        let future = QuotaRateHistory::load(&paths);
        assert!(future.write_protected, "future schema version must be write-protected");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pace_handles_aging_snapshot_time_base_and_isolated_glitch_without_wiping_history() {
        let t0 = Utc::now();
        let reset_5h = t0 + Duration::minutes(90); // 3.5h elapsed at t0
        let w5 = QuotaWindow {
            label: "5h".into(),
            used_percent: Some(80.0),
            resets_at: Some(reset_5h),
            duration_seconds: 5 * 3600,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        // Steady 16%/h slope observed at t0 -> projected 80 + 16*1.5 = 104% -> warning (~1.25h).
        let samples = vec![
            QuotaRateSample { captured_at: t0 - Duration::hours(2), used_percent: 48.0, resets_at: Some(reset_5h) },
            QuotaRateSample { captured_at: t0 - Duration::hours(1), used_percent: 64.0, resets_at: Some(reset_5h) },
            QuotaRateSample { captured_at: t0, used_percent: 80.0, resets_at: Some(reset_5h) },
        ];
        let p0 = compute_pace_info_observed(&w5, &samples, &[], Some(t0), t0).unwrap();
        assert_eq!(p0.status, "warning");
        let hrs0 = p0.hours_to_empty.unwrap();

        // Advance `now` by 30m while snapshot `captured_at` stays frozen at t0:
        // Must STAY warning (never flip to safe!) and ETA must decrease by ~0.5h.
        let p30 = compute_pace_info_observed(&w5, &samples, &[], Some(t0), t0 + Duration::minutes(30)).unwrap();
        assert_eq!(p30.status, "warning", "aging snapshot flipped warning -> safe: {p30:?}");
        let hrs30 = p30.hours_to_empty.unwrap();
        assert!((hrs0 - hrs30 - 0.5).abs() < 0.05, "hrs0={hrs0} hrs30={hrs30}");

        // Advance `now` past projected depletion time (80m > 75m) while still within 2h stale_limit:
        // Depletion is unconfirmed during lag -> returns None.
        assert!(compute_pace_info_observed(&w5, &samples, &[], Some(t0), t0 + Duration::minutes(80)).is_none());

        // Isolated 1-sample upward glitch (30% -> 95% -> 30%) inside same reset cycle must NOT
        // wipe pre-glitch circadian history or disable the cycle-start anchor.
        let reset_7d = t0 + Duration::hours(68);
        let w7 = QuotaWindow {
            label: "7d".into(),
            used_percent: Some(30.0),
            resets_at: Some(reset_7d),
            duration_seconds: 7 * 86_400,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let glitch_samples = vec![
            QuotaRateSample { captured_at: t0 - Duration::hours(2), used_percent: 29.5, resets_at: Some(reset_7d) },
            QuotaRateSample { captured_at: t0 - Duration::minutes(10), used_percent: 95.0, resets_at: Some(reset_7d) },
            QuotaRateSample { captured_at: t0, used_percent: 30.0, resets_at: Some(reset_7d) },
        ];
        let p_rec = compute_pace_info_observed(&w7, &glitch_samples, &[], Some(t0), t0).unwrap();
        assert_eq!(p_rec.status, "safe", "isolated glitch corrupted recovery forecast: {p_rec:?}");
        assert!(p_rec.projected_remaining_percent.unwrap() > 40.0);

        // Stabilizer applied BEFORE history/pace prevents transient glitch from contradicting UI pace.
        let mut stab = QuotaSnapshotStabilizer::default();
        let mut hist = QuotaRateHistory::default();
        let mut base_cards = vec![mk_codex_card("g1", 20.0, 30.0, reset_7d, t0 - Duration::minutes(5))];
        stab.stabilize(&mut base_cards, t0 - Duration::minutes(5));
        hist.record(&base_cards, t0 - Duration::minutes(5));

        let mut glitch_cards = vec![mk_codex_card("g1", 20.0, 100.0, reset_7d, t0)];
        stab.stabilize(&mut glitch_cards, t0);
        assert_eq!(glitch_cards[0].windows[1].used_percent, Some(30.0));
        hist.record(&glitch_cards, t0);
        let pace_glitch = compute_pace_info_observed(
            &glitch_cards[0].windows[1],
            hist.samples_for("g1", "7d"),
            &glitch_cards[0].windows,
            glitch_cards[0].captured_at,
            t0,
        )
        .unwrap();
        assert_eq!(pace_glitch.status, "safe", "stabilized glitch card must not show exhausted/warning");
    }

    #[test]
    fn rate_history_preserves_same_deadline_reset_edge() {
        let now = Utc::now();
        let same_deadline = now + Duration::days(4);
        let mut samples = vec![
            QuotaRateSample { captured_at: now - Duration::hours(12), used_percent: 40.0, resets_at: Some(same_deadline) },
            QuotaRateSample { captured_at: now - Duration::hours(10) - Duration::minutes(5), used_percent: 65.0, resets_at: Some(same_deadline) },
            QuotaRateSample { captured_at: now - Duration::hours(10), used_percent: 0.0, resets_at: Some(same_deadline) },
            QuotaRateSample { captured_at: now - Duration::hours(9) - Duration::minutes(50), used_percent: 2.0, resets_at: Some(same_deadline) },
            QuotaRateSample { captured_at: now, used_percent: 15.0, resets_at: Some(same_deadline) },
        ];
        compact_rate_series(&mut samples, now);
        assert!(
            samples.windows(2).any(|w| w[0].used_percent >= 60.0 && w[1].used_percent <= 1.0),
            "compaction dropped same-deadline reset edge: {samples:?}"
        );
    }

    #[test]
    fn active_pace_and_codex_advice_clear_stale_post_reset_warnings() {
        let now = Utc::now();
        let expired_7d = QuotaWindow {
            label: "Gemini · 7d".into(),
            used_percent: Some(100.0),
            resets_at: Some(now - Duration::minutes(5)),
            duration_seconds: 604_800,
            unlimited: false,
            previous_reset: None,
            pace_hint: Some("已耗尽 · 等待重置".into()),
            pace: Some(PaceInfo {
                status: "exhausted".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(0.0),
                label_zh: "已耗尽 · 等待重置".into(),
                label_en: "Depleted · Waiting for reset".into(),
            }),
            token_estimate: None,
        };
        let blocked_5h = QuotaWindow {
            label: "Gemini · 5h".into(),
            used_percent: Some(10.0),
            resets_at: Some(now + Duration::hours(3)),
            duration_seconds: 18_000,
            unlimited: false,
            previous_reset: None,
            pace_hint: Some("周限额已耗尽 · 短窗受阻".into()),
            pace: Some(PaceInfo {
                status: "weekly_blocked".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(0.0),
                label_zh: "周限额已耗尽 · 短窗受阻".into(),
                label_en: "Weekly limit full · 5h blocked".into(),
            }),
            token_estimate: None,
        };
        let siblings = vec![expired_7d.clone(), blocked_5h.clone()];
        assert!(active_pace(&expired_7d, &siblings, now).is_none());
        assert!(active_pace(&blocked_5h, &siblings, now).is_none());

        // Codex card depleted before reset boundary now past `resets_at` switches from `waiting` to `refresh`.
        let mut past_due = mk_codex_card("past", 0.0, 100.0, now - Duration::minutes(3), now - Duration::minutes(10));
        past_due.windows[0].resets_at = Some(now + Duration::hours(2));
        let mut expired_cards = mk_codex_card("expcards", 10.0, 20.0, now + Duration::days(3), now);
        expired_cards.reset_cards = Some(CodexResetCards {
            available_count: 2,
            applicable_count: Some(2),
            next_expiry: Some(now - Duration::hours(1)),
        });
        let advice = recommend_codex_accounts(&[past_due, expired_cards], now);
        let past_row = advice.iter().find(|r| r.key == "past").unwrap();
        assert_eq!(past_row.state, "refresh");
        assert!(past_row.reason_zh.contains("重置时间已到"));
        assert!(!past_row.reason_zh.contains("约 — 后重置"));
        let card_row = advice.iter().find(|r| r.key == "expcards").unwrap();
        assert_eq!(card_row.state, "ready");
        assert!(card_row.reason_zh.contains("待刷新"));
        assert!(!card_row.reason_zh.contains("可用 2 张重置卡"));
    }

    #[test]
    fn downward_stale_replica_dips_are_stabilized_stripped_and_never_inflate_pace_eta() {
        let now = Utc::now();
        let reset_7d = now + Duration::days(7) - Duration::hours(8); // 8h into 7d cycle

        // 1) Simulate real production 8h Codex 7d trajectory (~6.5%/h avg, ~10%/h last hour -> ~5.6h ETA)
        //    contaminated with BOTH single-poll (`37% -> 0% -> 38%`) AND consecutive 2-poll
        //    (`39% -> 0% -> 0% -> 40%`) stale-replica dips!
        let mut samples = Vec::new();
        for m in (0..=480).step_by(10) {
            let t = now - Duration::minutes(480 - m);
            let used = if m <= 420 {
                (m as f64 / 420.0) * 39.0
            } else {
                39.0 + ((m - 420) as f64 / 60.0) * 13.0
            };
            samples.push(QuotaRateSample {
                captured_at: t,
                used_percent: used.round(),
                resets_at: Some(reset_7d),
            });
        }
        let mut polluted = samples.clone();
        // Inject 1-sample dip at -40m and 2-sample consecutive dip at -35m/-33m (exact `l***k` failure).
        let pos1 = polluted.iter().position(|s| (now - s.captured_at).num_minutes() <= 40).unwrap();
        let t1 = polluted[pos1].captured_at;
        polluted.insert(
            pos1,
            QuotaRateSample {
                captured_at: t1 - Duration::minutes(1),
                used_percent: 0.0,
                resets_at: Some(reset_7d),
            },
        );
        let pos2 = polluted.iter().position(|s| (now - s.captured_at).num_minutes() <= 30).unwrap();
        let t2 = polluted[pos2].captured_at;
        polluted.insert(
            pos2,
            QuotaRateSample {
                captured_at: t2 - Duration::minutes(3),
                used_percent: 0.0,
                resets_at: Some(reset_7d),
            },
        );
        polluted.insert(
            pos2 + 1,
            QuotaRateSample {
                captured_at: t2 - Duration::minutes(1),
                used_percent: 0.0,
                resets_at: Some(reset_7d),
            },
        );

        let w7 = QuotaWindow {
            label: "7d".into(),
            used_percent: Some(52.0),
            resets_at: Some(reset_7d),
            duration_seconds: 7 * 86_400,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        };
        let p_clean = compute_pace_info_observed(&w7, &samples, &[], Some(now), now).unwrap();
        let p_polluted = compute_pace_info_observed(&w7, &polluted, &[], Some(now), now).unwrap();
        assert_eq!(p_polluted.status, "warning");
        let h_clean = p_clean.hours_to_empty.unwrap();
        let h_polluted = p_polluted.hours_to_empty.unwrap();
        assert!(
            (h_clean - h_polluted).abs() < 0.35,
            "stale downward dips corrupted pace ETA: clean={h_clean:.2}h polluted={h_polluted:.2}h"
        );
        assert!(h_polluted > 4.0, "expected ~5h ETA, got {h_polluted:.2}h");

        // Compaction self-heals existing downward dips out of persisted rate history.
        let mut compacted = polluted.clone();
        compact_rate_series(&mut compacted, now);
        assert!(
            compacted
                .iter()
                .filter(|s| (now - s.captured_at).num_minutes() <= 60)
                .all(|s| s.used_percent >= 35.0),
            "compaction failed to self-heal downward dips"
        );

        // 2) QuotaSnapshotStabilizer seeded from fresh cached card blocks 1- AND 2-poll same-cycle
        //    downward regressions (`48% -> 8% -> 8% -> 49%`), confirms a genuine 3-poll refill
        //    (`49% -> 10% -> 10% -> 11%`), and accepts immediate cycle resets (`resets_at + 7d`).
        let mut stab = QuotaSnapshotStabilizer::default();
        let mut prev_map = HashMap::new();
        prev_map.insert(
            "codex.r1".to_string(),
            mk_codex_card("codex.r1", 10.0, 48.0, reset_7d, now - Duration::minutes(2)),
        );
        stab.seed_from_cached(&prev_map, now);

        for k in 1..=2 {
            let mut dip = vec![mk_codex_card(
                "codex.r1",
                10.0,
                8.0,
                reset_7d,
                now + Duration::minutes(k),
            )];
            stab.stabilize(&mut dip, now + Duration::minutes(k));
            assert_eq!(
                dip[0].windows[1].used_percent,
                Some(48.0),
                "stale downward dip poll #{k} must be held at 48%"
            );
        }
        // Snap back to 49% resets pending_down cleanly.
        let mut recover = vec![mk_codex_card("codex.r1", 10.0, 49.0, reset_7d, now + Duration::minutes(3))];
        stab.stabilize(&mut recover, now + Duration::minutes(3));
        assert_eq!(recover[0].windows[1].used_percent, Some(49.0));

        // Genuine 3-poll same-cycle refill confirms on poll #3.
        for (k, val) in [(4, 10.0), (5, 10.0), (6, 11.0)] {
            let mut refill = vec![mk_codex_card(
                "codex.r1",
                10.0,
                val,
                reset_7d,
                now + Duration::minutes(k),
            )];
            stab.stabilize(&mut refill, now + Duration::minutes(k));
            if k < 6 {
                assert_eq!(refill[0].windows[1].used_percent, Some(49.0));
            } else {
                assert_eq!(refill[0].windows[1].used_percent, Some(11.0));
            }
        }

        // Genuine cycle rollover (`resets_at` moves by +7d) passes through on poll #1 with zero lag.
        let mut rolled = vec![mk_codex_card(
            "codex.r1",
            0.0,
            0.0,
            reset_7d + Duration::days(7),
            now + Duration::minutes(7),
        )];
        stab.stabilize(&mut rolled, now + Duration::minutes(7));
        assert_eq!(rolled[0].windows[1].used_percent, Some(0.0));
    }
}
