use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{AppPaths, FileLock, atomic_write_unlocked, read_to_string_bounded};
use crate::providers::strategy::{QuotaAlertEvent, QuotaRateHistory, QuotaRateSample};
use crate::providers::{
    MAX_SMALL_JSON_BYTES, build_direct_http_client_with_timeout, build_http_client_with_timeout,
    read_bytes_bounded,
};
use crate::scanner::parse_ts;
use crate::settings::{AppSettings, MODULE_RESET_FORECAST};

pub const PUBLIC_CODEX_RESETS_URL: &str = "https://codex-resets.com/api/v1/status";
pub const PUBLIC_NEXTRESET_AGY_URL: &str = "https://nextreset.org/api/v1/antigravity/events.json";

const CACHE_SCHEMA_VERSION: u8 = 1;
const MAX_CACHE_BYTES: usize = 512 * 1024;
const MAX_NOTIFIED_IDS: usize = 64;
const MAX_RECENT_EVENTS: usize = 10;
const DEFAULT_STALE_AFTER_SECONDS: i64 = 900;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResetForecastEvent {
    pub event_id: String,
    /// "imminent" | "precursor" | "rolling_out" | "completed" | "banked"
    pub signal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announced_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub deadline: bool,
    #[serde(default)]
    pub expected_time_exact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_text: Option<String>,
    #[serde(default)]
    pub summary_zh: String,
    #[serde(default)]
    pub summary_en: String,
    #[serde(default)]
    pub translation_zh: String,
    #[serde(default)]
    pub original_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_scope: Vec<String>,
}

impl ResetForecastEvent {
    pub fn display_summary(&self, zh: bool) -> String {
        if zh {
            if !self.summary_zh.trim().is_empty() {
                return self.summary_zh.trim().to_string();
            }
            if !self.translation_zh.trim().is_empty() {
                return self.translation_zh.trim().to_string();
            }
            if !self.original_text.trim().is_empty() {
                return self.original_text.trim().to_string();
            }
        } else {
            if !self.summary_en.trim().is_empty() {
                return self.summary_en.trim().to_string();
            }
            if !self.original_text.trim().is_empty() {
                return self.original_text.trim().to_string();
            }
            if !self.summary_zh.trim().is_empty() {
                return self.summary_zh.trim().to_string();
            }
        }
        signal_label(&self.signal, zh).to_string()
    }

    /// Whether the notice text or ETA explicitly states a clock hour or concrete countdown
    /// (as opposed to a day-only or fuzzy phrase like "tomorrow" / "soon").
    pub fn has_explicit_clock_time(&self) -> bool {
        if self.deadline {
            return true;
        }
        if self
            .eta_text
            .as_deref()
            .is_some_and(|s| text_has_explicit_clock_time(s, true))
        {
            return true;
        }
        text_has_explicit_clock_time(&self.original_text, false)
    }

    /// True when `expected_at` reflects an explicit clock/countdown time rather than a coarse placeholder.
    pub fn is_expected_time_exact(&self) -> bool {
        self.expected_at.is_some() && (self.expected_time_exact || self.has_explicit_clock_time())
    }
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn parse_clock_before(bytes: &[u8], mut end: usize, allow_24h: bool) -> bool {
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end == 0 || !bytes[end - 1].is_ascii_digit() {
        return false;
    }
    let num_end = end;
    let mut i = end;
    while i > 0 && bytes[i - 1].is_ascii_digit() {
        i -= 1;
    }
    // Check optional `HH:MM` format
    if i >= 2 && bytes[i - 1] == b':' && bytes[i - 2].is_ascii_digit() {
        let min_len = num_end - i;
        if min_len != 2 {
            return false;
        }
        let Ok(min) = std::str::from_utf8(&bytes[i..num_end])
            .unwrap_or("")
            .parse::<u8>()
        else {
            return false;
        };
        if min > 59 {
            return false;
        }
        let hr_end = i - 1;
        let mut hr_start = hr_end;
        while hr_start > 0 && bytes[hr_start - 1].is_ascii_digit() {
            hr_start -= 1;
        }
        if hr_end - hr_start == 0 || hr_end - hr_start > 2 {
            return false;
        }
        if hr_start > 0 && is_ascii_word_byte(bytes[hr_start - 1]) {
            return false;
        }
        let Ok(hr) = std::str::from_utf8(&bytes[hr_start..hr_end])
            .unwrap_or("")
            .parse::<u8>()
        else {
            return false;
        };
        return if allow_24h { hr <= 23 } else { (1..=12).contains(&hr) };
    }
    let hr_len = num_end - i;
    if hr_len == 0 || hr_len > 2 {
        return false;
    }
    if i > 0 && is_ascii_word_byte(bytes[i - 1]) {
        return false;
    }
    let Ok(hr) = std::str::from_utf8(&bytes[i..num_end])
        .unwrap_or("")
        .parse::<u8>()
    else {
        return false;
    };
    if allow_24h { hr <= 23 } else { (1..=12).contains(&hr) }
}

fn text_has_explicit_clock_time(raw: &str, is_eta_field: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let bytes = lower.as_bytes();

    // 1. AM/PM clock expressions: "4pm", "8:30 pm", "10 a.m."
    for i in 0..bytes.len() {
        let mlen = if bytes[i..].starts_with(b"a.m.") || bytes[i..].starts_with(b"p.m.") {
            4
        } else if bytes[i..].starts_with(b"am") || bytes[i..].starts_with(b"pm") {
            2
        } else {
            continue;
        };
        let after = i + mlen;
        if after < bytes.len() && is_ascii_word_byte(bytes[after]) {
            continue;
        }
        if parse_clock_before(bytes, i, false) {
            return true;
        }
    }

    // 2. Clock + timezone: "16:00 UTC", "8:30 PT", "20 PST"
    const TZS: &[&[u8]] = &[
        b"pst", b"pdt", b"pt", b"utc", b"gmt", b"est", b"edt", b"cst", b"cdt", b"jst", b"cet",
        b"cest",
    ];
    for i in 0..bytes.len() {
        if i > 0 && is_ascii_word_byte(bytes[i - 1]) {
            continue;
        }
        for tz in TZS {
            if bytes[i..].starts_with(tz) {
                let after = i + tz.len();
                if after < bytes.len() && is_ascii_word_byte(bytes[after]) {
                    continue;
                }
                if parse_clock_before(bytes, i, true) {
                    return true;
                }
            }
        }
    }

    // 3. Relative concrete countdowns: "next hour", "in 2 hours", "next 30 minutes", or etaText "2h"/"30m"
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let is_unit = |w: &str| {
        matches!(
            w,
            "hour" | "hours" | "hr" | "hrs" | "minute" | "minutes" | "min" | "mins"
        )
    };
    let is_small_qty = |w: &str| {
        w.parse::<u16>().is_ok_and(|n| (1..=180).contains(&n))
            || matches!(
                w,
                "a" | "an" | "one" | "two" | "three" | "four" | "five" | "six" | "half"
            )
    };
    let is_compact_dur = |w: &str| {
        let Some(pos) = w.find(|c: char| !c.is_ascii_digit()) else {
            return false;
        };
        if pos == 0 {
            return false;
        }
        let num_ok = w[..pos].parse::<u16>().is_ok_and(|n| (1..=180).contains(&n));
        let suf = &w[pos..];
        num_ok && matches!(suf, "h" | "hr" | "hrs" | "hour" | "hours" | "m" | "min" | "mins" | "minute" | "minutes")
    };
    for idx in 0..words.len() {
        if words[idx] == "next" && words.get(idx + 1).is_some_and(|w| matches!(*w, "hour" | "hr")) {
            return true;
        }
        if matches!(words[idx], "in" | "next" | "within" | "about" | "around") {
            let mut j = idx + 1;
            if words.get(j) == Some(&"the") {
                j += 1;
            }
            if words.get(j) == Some(&"next") {
                j += 1;
            }
            if words.get(j).is_some_and(|w| is_compact_dur(w)) {
                return true;
            }
            if words.get(j).is_some_and(|w| is_small_qty(w)) {
                let mut k = j + 1;
                if words.get(k) == Some(&"an") || words.get(k) == Some(&"a") {
                    k += 1;
                }
                if words.get(k).is_some_and(|w| is_unit(w)) {
                    return true;
                }
            }
        }
        if is_eta_field {
            if is_compact_dur(words[idx]) {
                return true;
            }
            if is_small_qty(words[idx]) && words.get(idx + 1).is_some_and(|w| is_unit(w)) {
                return true;
            }
        }
    }

    // 4. Chinese explicit clock / countdown (e.g. "16点", "8点半", "2小时内", "30分钟后")
    let mut prev_digit = false;
    for (byte_idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_digit() {
            prev_digit = true;
            continue;
        }
        if prev_digit {
            let rest = &trimmed[byte_idx..];
            if rest.starts_with('点')
                || (is_eta_field && (rest.starts_with("小时") || rest.starts_with("分钟")))
            {
                return true;
            }
            if !ch.is_whitespace() {
                prev_digit = false;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderResetForecast {
    /// "codex" | "antigravity"
    pub provider: String,
    pub product: String,
    /// "imminent" | "precursor" | "banked" | "rolling_out" | "completed" | "quiet"
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub health_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_forecast: Option<ResetForecastEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_reset: Option<ResetForecastEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_events: Vec<ResetForecastEvent>,
}

impl ProviderResetForecast {
    /// Primary event to surface in compact banners/hover cards when active or recently completed.
    pub fn display_event(&self) -> Option<&ResetForecastEvent> {
        if let Some(ev) = self.active_forecast.as_ref() {
            return Some(ev);
        }
        if matches!(self.status.as_str(), "rolling_out" | "completed") {
            return self.latest_reset.as_ref();
        }
        None
    }

    /// Dock badge classification: only surface pending/actionable forecasts
    /// (`imminent` / `precursor` -> amber, `banked` -> cyan).
    /// Already rolling-out or completed resets do not leave a lingering dot on the taskbar.
    pub fn dock_badge(&self) -> Option<&'static str> {
        match self.status.as_str() {
            "imminent" | "precursor" => Some("imminent"),
            "banked" => Some("banked"),
            _ => None,
        }
    }

    /// Evaluate the provider forecast at `now` without waiting for the next network poll.
    pub fn at(&self, now: DateTime<Utc>) -> Self {
        let mut cloned = self.clone();
        cloned.recompute_status(now);
        cloned
    }

    pub fn recompute_status(&mut self, now: DateTime<Utc>) {
        const FRESH_RESET_WINDOW_SECS: i64 = 2 * 3600;
        let mut all: Vec<ResetForecastEvent> = Vec::new();
        if let Some(ev) = &self.active_forecast {
            all.push(ev.clone());
        }
        if let Some(ev) = &self.latest_reset
            && !all.iter().any(|x| x.event_id == ev.event_id)
        {
            all.push(ev.clone());
        }
        for ev in &self.recent_events {
            if !all.iter().any(|x| x.event_id == ev.event_id) {
                all.push(ev.clone());
            }
        }
        for ev in &mut all {
            if matches!(ev.signal.as_str(), "imminent" | "precursor")
                && event_misclassified_as_pending(ev)
            {
                ev.signal = "completed".to_string();
                ev.expected_at = None;
                ev.deadline = false;
            }
            if ev.signal == "rolling_out"
                && ev
                    .announced_at
                    .is_some_and(|t| (now - t).num_seconds() > FRESH_RESET_WINDOW_SECS)
            {
                ev.signal = "completed".to_string();
            }
            ev.expected_time_exact = ev.expected_at.is_some() && ev.has_explicit_clock_time();
        }
        all.sort_by(|a, b| {
            b.announced_at
                .cmp(&a.announced_at)
                .then_with(|| compare_event_ids(&b.event_id, &a.event_id))
        });

        let latest_reset = all
            .iter()
            .find(|e| matches!(e.signal.as_str(), "completed" | "rolling_out"))
            .cloned();

        let active_forecast = all
            .iter()
            .find(|e| {
                if !matches!(e.signal.as_str(), "imminent" | "precursor" | "banked") {
                    return false;
                }
                if let Some(rst) = &latest_reset {
                    if numeric_event_id(&rst.event_id)
                        .zip(numeric_event_id(&e.event_id))
                        .is_some_and(|(r, f)| r == f)
                    {
                        return false;
                    }
                    match (rst.announced_at, e.announced_at) {
                        (Some(rt), Some(et)) if rt > et => return false,
                        (Some(rt), Some(et)) if rt < et => {}
                        _ => {
                            if numeric_event_id(&rst.event_id)
                                .zip(numeric_event_id(&e.event_id))
                                .is_some_and(|(r, f)| r >= f)
                            {
                                return false;
                            }
                        }
                    }
                }
                if let Some(exp) = e.expected_at {
                    now <= exp + chrono::Duration::hours(6)
                } else if let Some(ann) = e.announced_at {
                    let ttl = if e.signal == "banked" { 48 } else { 36 };
                    now <= ann + chrono::Duration::hours(ttl)
                } else {
                    true
                }
            })
            .cloned();

        self.status = if let Some(f) = &active_forecast {
            f.signal.clone()
        } else if let Some(rst) = &latest_reset {
            let age_secs = rst
                .announced_at
                .map(|t| (now - t).num_seconds())
                .unwrap_or(i64::MAX);
            if matches!(rst.signal.as_str(), "rolling_out" | "completed")
                && age_secs <= FRESH_RESET_WINDOW_SECS
            {
                rst.signal.clone()
            } else {
                "quiet".to_string()
            }
        } else {
            "quiet".to_string()
        };
        self.active_forecast = active_forecast;
        self.latest_reset = latest_reset;
        self.recent_events = all.into_iter().take(MAX_RECENT_EVENTS).collect();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResetForecastSnapshot {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u8,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub mode: String,
    /// "custom" | "public" | "cache" | "disabled" | "none"
    #[serde(default)]
    pub source_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default = "default_stale_secs")]
    pub stale_after_seconds: i64,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub fallback_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderResetForecast>,
}

fn default_schema_v1() -> u8 {
    CACHE_SCHEMA_VERSION
}

fn default_stale_secs() -> i64 {
    DEFAULT_STALE_AFTER_SECONDS
}

impl Default for ResetForecastSnapshot {
    fn default() -> Self {
        Self {
            schema_version: CACHE_SCHEMA_VERSION,
            enabled: false,
            mode: "auto".to_string(),
            source_kind: "disabled".to_string(),
            service: None,
            generated_at: None,
            captured_at: None,
            stale_after_seconds: DEFAULT_STALE_AFTER_SECONDS,
            stale: false,
            fallback_used: false,
            error: None,
            providers: BTreeMap::new(),
        }
    }
}

impl ResetForecastSnapshot {
    pub fn disabled(mode: &str) -> Self {
        Self {
            enabled: false,
            mode: mode.to_string(),
            source_kind: "disabled".to_string(),
            ..Default::default()
        }
    }

    pub fn provider(&self, provider: &str) -> Option<&ProviderResetForecast> {
        let key = canonical_provider(provider);
        self.providers.get(key)
    }

    pub fn recompute_all(&mut self, now: DateTime<Utc>) {
        for p in self.providers.values_mut() {
            p.recompute_status(now);
        }
        let max_age = self.stale_after_seconds.clamp(120, 86_400);
        if let Some(ref_ts) = self.generated_at.or(self.captured_at)
            && (now - ref_ts).num_seconds() > max_age
        {
            self.stale = true;
        }
    }

    pub fn active_count(&self) -> usize {
        self.providers
            .values()
            .filter(|p| p.dock_badge().is_some())
            .count()
    }

    /// Return a time-aged view of this snapshot evaluated at `now`.
    pub fn at(&self, now: DateTime<Utc>) -> Self {
        let mut cloned = self.clone();
        cloned.recompute_all(now);
        cloned
    }
}

/// Detect upstream events mistakenly tagged `imminent` / `precursor` even though the announcement
/// clearly describes a reset that has already landed (and contains no promise of another upcoming
/// reset). E.g. `"Happy GPT-6.3 Astra day. Reset landed."` with `expectedAt <= announcedAt`.
fn event_misclassified_as_pending(ev: &ResetForecastEvent) -> bool {
    let orig_low = ev.original_text.to_ascii_lowercase();
    let zh_combined = format!("{} {}", ev.summary_zh, ev.translation_zh);

    // Never reclassify mixed posts announcing a past completion AND a second/upcoming reset.
    let has_future_promise = [
        "tomorrow",
        "another",
        "again",
        "second reset",
        "will reset",
        "landing ",
        "lands by",
        "lands before",
        "ship a reset",
        "in the next",
        "next hour",
        "every single day",
    ]
    .iter()
    .any(|kw| orig_low.contains(kw))
        || ["明天", "再次", "下次", "第二次", "即将发生", "即将重置", "计划重置"]
            .iter()
            .any(|kw| zh_combined.contains(kw));
    if has_future_promise {
        return false;
    }

    let expected_not_after_announced = ev
        .expected_at
        .zip(ev.announced_at)
        .is_some_and(|(exp, ann)| exp <= ann);

    let explicitly_landed = [
        "reset landed",
        "reset has landed",
        "reset is done",
        "reset complete",
        "reset is complete",
        "reset completed",
        "have been reset",
        "has been reset",
    ]
    .iter()
    .any(|kw| orig_low.contains(kw))
        || ["重置已生效", "重置已完成", "已完成重置"]
            .iter()
            .any(|kw| zh_combined.contains(kw));

    expected_not_after_announced || explicitly_landed
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResetForecastCache {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u8,
    #[serde(default)]
    pub snapshot: ResetForecastSnapshot,
    #[serde(default)]
    pub notified_event_ids: Vec<String>,
    #[serde(default)]
    pub primed: bool,
    #[serde(skip)]
    write_protected: bool,
}

impl ResetForecastCache {
    pub fn is_write_protected(&self) -> bool {
        self.write_protected
    }

    fn read_checked(path: &std::path::Path) -> (Self, bool) {
        if !path.exists() {
            return (Self::default(), false);
        }
        match read_to_string_bounded(path, MAX_CACHE_BYTES)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
        {
            Some(mut cache) if cache.schema_version <= CACHE_SCHEMA_VERSION => {
                cache.write_protected = false;
                (cache, false)
            }
            _ => (
                Self {
                    write_protected: true,
                    ..Self::default()
                },
                true,
            ),
        }
    }

    pub fn load(paths: &AppPaths) -> Self {
        let p = paths.reset_forecast_cache_path();
        let (mut cache, _) = Self::read_checked(&p);
        cache.snapshot.recompute_all(Utc::now());
        cache
    }

    pub fn save(&self, paths: &AppPaths) {
        if self.write_protected {
            return;
        }
        let p = paths.reset_forecast_cache_path();
        let Ok(_lock) = FileLock::acquire(&p, Duration::from_secs(2)) else {
            return;
        };
        if p.exists() && Self::read_checked(&p).1 {
            return;
        }
        let mut to_save = self.clone();
        to_save.schema_version = CACHE_SCHEMA_VERSION;
        if let Ok(bytes) = serde_json::to_vec_pretty(&to_save) {
            let _ = atomic_write_unlocked(&p, &bytes);
        }
    }

    /// Persist an updated snapshot while preserving `notified_event_ids` and `primed` under lock.
    pub fn update_snapshot(paths: &AppPaths, snap: &ResetForecastSnapshot) {
        let p = paths.reset_forecast_cache_path();
        let Ok(_lock) = FileLock::acquire(&p, Duration::from_secs(2)) else {
            return;
        };
        let (mut cache, write_protected) = Self::read_checked(&p);
        if write_protected {
            return;
        }
        cache.schema_version = CACHE_SCHEMA_VERSION;
        cache.snapshot = snap.clone();
        if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
            let _ = atomic_write_unlocked(&p, &bytes);
        }
    }
}

fn signal_progression_rank(signal: &str) -> u8 {
    match signal {
        "precursor" => 1,
        "imminent" => 2,
        "rolling_out" => 3,
        "completed" => 4,
        _ => 0,
    }
}

fn same_logical_event(a: &ResetForecastEvent, b: &ResetForecastEvent) -> bool {
    a.event_id == b.event_id
        || numeric_event_id(&a.event_id)
            .zip(numeric_event_id(&b.event_id))
            .is_some_and(|(na, nb)| na == nb)
}

/// Merge supplemental public-tracker events into a primary provider forecast (e.g. when a custom
/// feed lags behind a newer official completion notice). Preserves richer localized summaries from
/// `primary` while advancing lifecycle state and adding newer events from `supplement`.
pub fn merge_provider_forecast(
    primary: &mut ProviderResetForecast,
    supplement: &ProviderResetForecast,
    now: DateTime<Utc>,
) {
    let mut merged: Vec<ResetForecastEvent> = Vec::new();
    for ev in primary
        .active_forecast
        .iter()
        .chain(primary.latest_reset.iter())
        .chain(primary.recent_events.iter())
    {
        if !merged.iter().any(|x| x.event_id == ev.event_id) {
            merged.push(ev.clone());
        }
    }

    for sup in supplement
        .active_forecast
        .iter()
        .chain(supplement.latest_reset.iter())
        .chain(supplement.recent_events.iter())
    {
        if let Some(existing) = merged.iter_mut().find(|x| same_logical_event(x, sup)) {
            let cur_rank = signal_progression_rank(&existing.signal);
            let sup_rank = signal_progression_rank(&sup.signal);
            if cur_rank > 0 && sup_rank > cur_rank {
                existing.signal = sup.signal.clone();
                if matches!(existing.signal.as_str(), "completed" | "rolling_out") {
                    existing.expected_at = None;
                    existing.expected_time_exact = false;
                }
            }
            if existing.announced_at.is_none() {
                existing.announced_at = sup.announced_at;
            }
            if existing.expected_at.is_none()
                && matches!(existing.signal.as_str(), "imminent" | "precursor")
            {
                existing.expected_at = sup.expected_at;
            }
            if existing.url.is_none() {
                existing.url = sup.url.clone();
            }
            if existing.author.is_none() {
                existing.author = sup.author.clone();
            }
            if existing.original_text.trim().is_empty() && !sup.original_text.trim().is_empty() {
                existing.original_text = sup.original_text.clone();
            }
            if existing.summary_en.trim().is_empty() && !sup.summary_en.trim().is_empty() {
                existing.summary_en = sup.summary_en.clone();
            }
            if existing.summary_zh.trim().is_empty() && !sup.summary_zh.trim().is_empty() {
                existing.summary_zh = sup.summary_zh.clone();
            }
            if existing.model_scope.is_empty() && !sup.model_scope.is_empty() {
                existing.model_scope = sup.model_scope.clone();
            }
        } else {
            merged.push(sup.clone());
        }
    }

    if let Some(sup_ts) = supplement.last_checked_at
        && primary.last_checked_at.is_none_or(|t| sup_ts > t)
    {
        primary.last_checked_at = Some(sup_ts);
    }
    primary.active_forecast = None;
    primary.latest_reset = None;
    primary.recent_events = merged;
    primary.recompute_status(now);
}

pub fn merge_supplement_snapshot(
    primary: &mut ResetForecastSnapshot,
    supplement: &ResetForecastSnapshot,
    now: DateTime<Utc>,
) {
    for (pid, sup_prov) in &supplement.providers {
        if let Some(existing) = primary.providers.get_mut(pid) {
            merge_provider_forecast(existing, sup_prov, now);
        } else {
            let mut cloned = sup_prov.clone();
            cloned.recompute_status(now);
            primary.providers.insert(pid.clone(), cloned);
        }
    }
    primary.recompute_all(now);
}

fn provider_for_card_key(card_key: &str) -> &str {
    if let Some(rest) = card_key.strip_prefix("cockpit:") {
        let prov = rest.split(':').next().unwrap_or(rest);
        return canonical_provider(prov);
    }
    let prefix = card_key.split(['.', ':']).next().unwrap_or(card_key);
    canonical_provider(prefix)
}

fn window_matches_model_scope(window_label: &str, scopes: &[String]) -> bool {
    if scopes.is_empty() {
        return true;
    }
    let lower = window_label.to_ascii_lowercase();
    scopes
        .iter()
        .any(|s| !s.trim().is_empty() && lower.contains(&s.trim().to_ascii_lowercase()))
}

fn detect_early_reset_in_series(
    provider: &str,
    samples: &[QuotaRateSample],
    announced_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if samples.len() < 2 {
        return None;
    }
    let mut latest_observed: Option<DateTime<Utc>> = None;
    for idx in 0..samples.len() - 1 {
        let prev = &samples[idx];
        let curr = &samples[idx + 1];
        // The reset must be observed strictly after the forecast was announced, while the pre-reset
        // high-usage sample cannot predate the announcement by more than 30 min (avoids blaming a
        // prior day's offline reset on a brand-new forecast).
        if curr.captured_at <= announced_at
            || curr.captured_at > now + chrono::Duration::minutes(5)
            || prev.captured_at < announced_at - chrono::Duration::minutes(30)
        {
            continue;
        }
        // Must occur well ahead of the window's natural reset deadline (>= 45 min early).
        let Some(prev_resets) = prev.resets_at else {
            continue;
        };
        if curr.captured_at + chrono::Duration::minutes(45) >= prev_resets {
            continue;
        }
        let drop = prev.used_percent - curr.used_percent;
        let reset_drop = if provider == "antigravity" {
            // Antigravity official extra resets clear usage without moving weekly refresh timestamps.
            prev.used_percent >= 10.0 && (curr.used_percent <= 2.0 || drop >= 20.0)
        } else {
            let resets_advanced = curr
                .resets_at
                .is_some_and(|cr| cr > prev_resets + chrono::Duration::minutes(20));
            let cleared = (prev.used_percent >= 1.0 && curr.used_percent <= 0.1)
                || (prev.used_percent >= 5.0
                    && (curr.used_percent <= 1.0
                        || (drop >= 15.0 && curr.used_percent <= prev.used_percent * 0.5)));
            let clear_without_shift = prev.used_percent >= 15.0 && curr.used_percent <= 1.0;
            (resets_advanced && cleared) || clear_without_shift
        };
        if !reset_drop {
            continue;
        }
        // Reject transient single-poll API glitches that bounce back to the same old cycle and
        // usage level within 20 minutes.
        let reverted_glitch = samples[idx + 2..].iter().any(|after| {
            after.captured_at <= curr.captured_at + chrono::Duration::minutes(20)
                && after
                    .resets_at
                    .is_some_and(|ar| (ar - prev_resets).num_minutes().abs() < 20)
                && after.used_percent >= prev.used_percent - 5.0
        });
        if reverted_glitch {
            continue;
        }
        latest_observed = Some(match latest_observed {
            Some(existing) => existing.max(curr.captured_at),
            None => curr.captured_at,
        });
    }
    latest_observed
}

fn series_confirms_unreset_active_peer(
    samples: &[QuotaRateSample],
    observed_at: DateTime<Utc>,
) -> bool {
    let Some(latest) = samples.last() else {
        return false;
    };
    if latest.captured_at <= observed_at || latest.used_percent < 15.0 {
        return false;
    }
    let Some(latest_resets) = latest.resets_at else {
        return false;
    };
    if latest_resets <= observed_at + chrono::Duration::minutes(45) {
        return false;
    }
    samples.iter().any(|before| {
        before.captured_at <= observed_at
            && before.used_percent >= 15.0
            && before
                .resets_at
                .is_some_and(|br| (br - latest_resets).num_minutes().abs() < 20)
    })
}

/// Reconcile pending (`imminent` / `precursor`) forecasts against locally observed quota telemetry.
/// If local quota history proves an early official reset already landed after the forecast was
/// announced, mark the forecast completed so stale taskbar badges and banners clear immediately
/// even when upstream tweet trackers lag or omit a completion post.
pub fn reconcile_with_quota_history(
    snap: &mut ResetForecastSnapshot,
    history: &QuotaRateHistory,
    now: DateTime<Utc>,
) -> bool {
    if !snap.enabled || history.series.is_empty() {
        return false;
    }
    let mut changed = false;
    for (pid, prov) in snap.providers.iter_mut() {
        let Some(active) = prov.active_forecast.clone() else {
            continue;
        };
        if !matches!(active.signal.as_str(), "imminent" | "precursor") {
            continue;
        }
        let Some(announced_at) = active.announced_at else {
            continue;
        };

        let mut reset_hits: Vec<(String, String, DateTime<Utc>)> = Vec::new();
        for (series_key, samples) in &history.series {
            let Some((card_key, window_label)) = series_key.split_once('\0') else {
                continue;
            };
            if provider_for_card_key(card_key) != pid.as_str() {
                continue;
            }
            if pid == "antigravity" && !window_matches_model_scope(window_label, &active.model_scope)
            {
                continue;
            }
            if let Some(obs_at) = detect_early_reset_in_series(pid, samples, announced_at, now) {
                reset_hits.push((card_key.to_string(), window_label.to_string(), obs_at));
            }
        }
        if reset_hits.is_empty() {
            continue;
        }

        let mut reset_cards: Vec<&str> = Vec::new();
        let mut observed_at = reset_hits[0].2;
        for (card_key, _, ts) in &reset_hits {
            if !reset_cards.contains(&card_key.as_str()) {
                reset_cards.push(card_key.as_str());
            }
            if *ts > observed_at {
                observed_at = *ts;
            }
        }

        // Guard against single-account manual reset cards when a second active peer account on the
        // same window still clearly sits on its pre-reset high-usage cycle after `observed_at`.
        if reset_cards.len() == 1 {
            let hit_card = reset_cards[0];
            let hit_windows: Vec<&str> = reset_hits.iter().map(|(_, w, _)| w.as_str()).collect();
            let has_unreset_peer = history.series.iter().any(|(series_key, samples)| {
                let Some((card_key, window_label)) = series_key.split_once('\0') else {
                    return false;
                };
                card_key != hit_card
                    && provider_for_card_key(card_key) == pid.as_str()
                    && hit_windows.contains(&window_label)
                    && series_confirms_unreset_active_peer(samples, observed_at)
            });
            if has_unreset_peer {
                continue;
            }
        }

        let local_id = format!("local-observed-{}-{}", prov.provider, active.event_id);
        let completed = ResetForecastEvent {
            event_id: local_id.clone(),
            signal: "completed".to_string(),
            announced_at: Some(observed_at),
            expected_at: None,
            deadline: false,
            expected_time_exact: false,
            eta_text: None,
            summary_zh: format!(
                "本机实测 {} 额度已提前重置（原预告已落地）。",
                prov.product
            ),
            summary_en: format!(
                "Local quota telemetry observed an early {} reset (forecast fulfilled).",
                prov.product
            ),
            translation_zh: String::new(),
            original_text: String::new(),
            url: active.url.clone(),
            author: None,
            source: "local-quota-observed".to_string(),
            via: Some("Local Quota".to_string()),
            model_scope: active.model_scope.clone(),
        };
        prov.recent_events.retain(|e| e.event_id != local_id);
        prov.recent_events.push(completed);
        prov.recompute_status(now);
        changed = true;
    }
    changed
}

pub fn reconcile_with_paths(
    snap: &mut ResetForecastSnapshot,
    paths: &AppPaths,
    now: DateTime<Utc>,
) -> bool {
    if !snap.enabled
        || !snap
            .providers
            .values()
            .any(|p| p.active_forecast.as_ref().is_some_and(|e| matches!(e.signal.as_str(), "imminent" | "precursor")))
    {
        return false;
    }
    let history = QuotaRateHistory::load(paths);
    reconcile_with_quota_history(snap, &history, now)
}

pub fn canonical_provider(provider: &str) -> &str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => "antigravity",
        "codex" => "codex",
        _ => provider,
    }
}

/// Format short & full local timezone tags (e.g. `("北京", "北京时间")` on UTC+8 in Chinese,
/// or `("UTC+8", "UTC+8")` in English, and `("UTC-8", "本地时间(UTC-8)")` in other zones).
pub fn tz_labels_for_offset(offset_secs: i32, zh: bool) -> (String, String) {
    if offset_secs == 8 * 3600 {
        return if zh {
            ("北京".to_string(), "北京时间".to_string())
        } else {
            ("UTC+8".to_string(), "UTC+8".to_string())
        };
    }
    let utc = if offset_secs == 0 {
        "UTC".to_string()
    } else {
        let sign = if offset_secs >= 0 { '+' } else { '-' };
        let abs = offset_secs.unsigned_abs();
        let h = abs / 3600;
        let m = (abs % 3600) / 60;
        if m == 0 {
            format!("UTC{sign}{h}")
        } else {
            format!("UTC{sign}{h}:{m:02}")
        }
    };
    if zh {
        (utc.clone(), format!("本地时间({utc})"))
    } else {
        (utc.clone(), utc)
    }
}

pub fn local_tz_labels(dt: DateTime<Local>, zh: bool) -> (String, String) {
    tz_labels_for_offset(dt.offset().local_minus_utc(), zh)
}

pub fn signal_label(signal: &str, zh: bool) -> &'static str {
    match (signal, zh) {
        ("imminent", true) => "额度重置预告",
        ("imminent", false) => "Reset Scheduled",
        ("precursor", true) => "重置预告线索",
        ("precursor", false) => "Reset Signal",
        ("rolling_out", true) => "正在推送重置",
        ("rolling_out", false) => "Reset Rolling Out",
        ("completed", true) => "官方已重置",
        ("completed", false) => "Official Reset",
        ("banked", true) => "可手动重置额度",
        ("banked", false) => "Banked Reset",
        (_, true) => "暂无预告",
        (_, false) => "Quiet",
    }
}

/// Strictly allowlist public official/tracker HTTPS hosts for clickable notice links.
pub fn is_trusted_notice_url(raw: &str) -> bool {
    let url = raw.trim();
    if url.len() > 512 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    matches!(
        host.as_str(),
        "x.com"
            | "www.x.com"
            | "codex-resets.com"
            | "www.codex-resets.com"
            | "nextreset.org"
            | "www.nextreset.org"
            | "agyhub.dev"
            | "www.agyhub.dev"
            | "codexradar.com"
            | "www.codexradar.com"
            | "codex-reset-radar.pages.dev"
    )
}

fn sanitize_url(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|u| is_trusted_notice_url(u))
        .map(String::from)
}

fn numeric_event_id(id: &str) -> Option<u128> {
    id.parse::<u128>()
        .ok()
        .or_else(|| id.rsplit('-').next()?.parse::<u128>().ok())
}

fn compare_event_ids(a: &str, b: &str) -> std::cmp::Ordering {
    match (numeric_event_id(a), numeric_event_id(b)) {
        (Some(na), Some(nb)) => na.cmp(&nb),
        _ => a.cmp(b),
    }
}

fn bound_str(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn parse_event_v1(v: &Value) -> Option<ResetForecastEvent> {
    let obj = v.as_object()?;
    let event_id = obj.get("eventId").and_then(|x| x.as_str())?.trim();
    let signal = obj.get("signal").and_then(|x| x.as_str())?.trim().to_ascii_lowercase();
    if event_id.is_empty()
        || !matches!(
            signal.as_str(),
            "imminent" | "precursor" | "rolling_out" | "completed" | "banked"
        )
    {
        return None;
    }
    let model_scope = obj
        .get("modelScope")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                .take(8)
                .collect()
        })
        .unwrap_or_default();
    let summary_zh = bound_str(obj.get("summaryZh").and_then(|x| x.as_str()).unwrap_or(""), 400);
    let summary_en = bound_str(obj.get("summaryEn").and_then(|x| x.as_str()).unwrap_or(""), 400);
    let translation_zh = bound_str(obj.get("translationZh").and_then(|x| x.as_str()).unwrap_or(""), 600);
    let original_text = bound_str(obj.get("originalText").and_then(|x| x.as_str()).unwrap_or(""), 600);
    Some(ResetForecastEvent {
        event_id: bound_str(event_id, 64),
        signal,
        announced_at: parse_ts(obj.get("announcedAt")),
        expected_at: parse_ts(obj.get("expectedAt")),
        deadline: obj.get("deadline").and_then(|x| x.as_bool()).unwrap_or(false),
        expected_time_exact: obj
            .get("expectedTimeExact")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        eta_text: obj
            .get("etaText")
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s, 80))
            .filter(|s| !s.is_empty()),
        summary_zh,
        summary_en,
        translation_zh,
        original_text,
        url: sanitize_url(obj.get("url").and_then(|x| x.as_str())),
        author: obj
            .get("author")
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s.trim_start_matches('@'), 40))
            .filter(|s| !s.is_empty()),
        source: bound_str(obj.get("source").and_then(|x| x.as_str()).unwrap_or("custom"), 60),
        via: obj
            .get("via")
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s, 40))
            .filter(|s| !s.is_empty()),
        model_scope,
    })
}

/// Parse `zgs-reset-forecast/v1` snapshot (produced by external-monitors or compatible service).
pub fn parse_zgs_forecast_v1(val: &Value, now: DateTime<Utc>) -> Option<ResetForecastSnapshot> {
    if val.get("schemaVersion").and_then(|x| x.as_u64()) != Some(1) {
        return None;
    }
    let provs_obj = val.get("providers")?.as_object()?;
    let mut providers = BTreeMap::new();
    for (raw_key, pval) in provs_obj {
        let Some(pobj) = pval.as_object() else {
            continue;
        };
        let pid = canonical_provider(
            pobj.get("provider")
                .and_then(|x| x.as_str())
                .unwrap_or(raw_key),
        )
        .to_string();
        let product = pobj
            .get("product")
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s, 40))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if pid == "codex" {
                    "Codex".into()
                } else if pid == "antigravity" {
                    "AGY".into()
                } else {
                    pid.clone()
                }
            });
        let recent_events = pobj
            .get("recentEvents")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().filter_map(parse_event_v1).collect())
            .unwrap_or_default();
        let mut entry = ProviderResetForecast {
            provider: pid.clone(),
            product,
            status: pobj
                .get("status")
                .and_then(|x| x.as_str())
                .unwrap_or("quiet")
                .to_string(),
            last_checked_at: parse_ts(pobj.get("lastCheckedAt")),
            source: pobj
                .get("source")
                .and_then(|x| x.as_str())
                .map(|s| bound_str(s, 40)),
            health_status: pobj
                .get("healthStatus")
                .and_then(|x| x.as_str())
                .unwrap_or("ok")
                .to_string(),
            active_forecast: pobj.get("activeForecast").and_then(parse_event_v1),
            latest_reset: pobj.get("latestReset").and_then(parse_event_v1),
            recent_events,
        };
        entry.recompute_status(now);
        providers.insert(pid, entry);
    }
    let generated_at = parse_ts(val.get("generatedAt"));
    let stale_after = val
        .get("staleAfterSeconds")
        .and_then(|x| x.as_i64())
        .unwrap_or(DEFAULT_STALE_AFTER_SECONDS)
        .clamp(120, 86_400);
    let mut snap = ResetForecastSnapshot {
        schema_version: CACHE_SCHEMA_VERSION,
        enabled: true,
        mode: "custom".to_string(),
        source_kind: "custom".to_string(),
        service: val
            .get("service")
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s, 60)),
        generated_at,
        captured_at: Some(now),
        stale_after_seconds: stale_after,
        stale: false,
        fallback_used: false,
        error: None,
        providers,
    };
    snap.recompute_all(now);
    Some(snap)
}

/// Parse public `https://codex-resets.com/api/v1/status` JSON payload.
pub fn parse_codex_resets_v1(val: &Value, now: DateTime<Utc>) -> Option<ProviderResetForecast> {
    let meta = val.get("meta")?.as_object()?;
    if meta.get("api_version").and_then(|x| x.as_str()) != Some("v1") {
        return None;
    }
    let data = val.get("data")?.as_object()?;
    let generated_at = parse_ts(meta.get("generated_at"));

    let parse_item = |item: &Value, signal: &str| -> Option<ResetForecastEvent> {
        let obj = item.as_object()?;
        let id = obj.get("id").and_then(|x| x.as_str())?.trim();
        if id.is_empty() {
            return None;
        }
        let text = bound_str(obj.get("text").and_then(|x| x.as_str()).unwrap_or(""), 600);
        let src = obj.get("source").and_then(|x| x.as_object());
        let url = sanitize_url(src.and_then(|s| s.get("url")).and_then(|x| x.as_str()));
        let author = src
            .and_then(|s| s.get("author"))
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s.trim_start_matches('@'), 40))
            .filter(|s| !s.is_empty());
        let expected_at = if signal == "imminent" {
            parse_ts(obj.get("scheduled_for"))
        } else {
            None
        };
        let summary_zh = match signal {
            "imminent" => "Codex 官方计划新一轮额度重置。".to_string(),
            "rolling_out" => "Codex 额度重置正在推送中。".to_string(),
            _ => "Codex 官方额度已重置。".to_string(),
        };
        let summary_en = if !text.is_empty() {
            text.clone()
        } else {
            signal_label(signal, false).to_string()
        };
        Some(ResetForecastEvent {
            event_id: bound_str(id, 64),
            signal: signal.to_string(),
            announced_at: parse_ts(obj.get("announced_at")),
            expected_at,
            deadline: false,
            expected_time_exact: false,
            eta_text: None,
            summary_zh,
            summary_en,
            translation_zh: String::new(),
            original_text: text,
            url,
            author,
            source: "codex-resets-api".to_string(),
            via: Some("CodexResets".to_string()),
            model_scope: Vec::new(),
        })
    };

    let mut events = Vec::new();
    if let Some(ev) = data.get("scheduled_reset").and_then(|v| parse_item(v, "imminent")) {
        events.push(ev);
    }
    if let Some(ev) = data.get("active_watch").and_then(|v| parse_item(v, "rolling_out")) {
        events.push(ev);
    }
    if let Some(ev) = data.get("latest_reset").and_then(|v| parse_item(v, "completed")) {
        events.push(ev);
    }

    let mut prov = ProviderResetForecast {
        provider: "codex".to_string(),
        product: "Codex".to_string(),
        status: "quiet".to_string(),
        last_checked_at: generated_at.or(Some(now)),
        source: Some("codex-resets-api".to_string()),
        health_status: "ok".to_string(),
        active_forecast: None,
        latest_reset: None,
        recent_events: events,
    };
    prov.recompute_status(now);
    Some(prov)
}

/// Parse public `https://nextreset.org/api/v1/antigravity/events.json` JSON payload.
pub fn parse_nextreset_agy_v1(val: &Value, now: DateTime<Utc>) -> Option<ProviderResetForecast> {
    if val.get("schemaVersion").and_then(|x| x.as_str()) != Some("1.0")
        || val.get("productId").and_then(|x| x.as_str()) != Some("antigravity")
    {
        return None;
    }
    let arr = val.get("events")?.as_array()?;
    let data_as_of = parse_ts(val.get("dataAsOf"));
    let mut events = Vec::new();
    for ev in arr.iter().take(20) {
        let Some(obj) = ev.as_object() else { continue };
        let lc = obj
            .get("lifecycle")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let signal = match lc.as_str() {
            "scheduled" | "promised" | "upcoming" | "imminent" => "imminent",
            "rolling_out" => "rolling_out",
            "confirmed" | "completed" => "completed",
            _ => continue,
        };
        let models: Vec<String> = ev
            .pointer("/modelScope/models")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                    .take(8)
                    .collect()
            })
            .unwrap_or_default();
        let first_evidence = obj
            .get("evidence")
            .and_then(|x| x.as_array())
            .and_then(|a| {
                a.iter()
                    .find(|item| {
                        item.get("author")
                            .and_then(|x| x.as_str())
                            .is_some_and(|au| au.eq_ignore_ascii_case("_mohansolo"))
                    })
                    .or_else(|| a.first())
            })
            .and_then(|x| x.as_object());

        let event_id = first_evidence
            .and_then(|e| e.get("postId"))
            .and_then(|x| x.as_str())
            .or_else(|| obj.get("eventId").and_then(|x| x.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(event_id) = event_id else { continue };

        let text = bound_str(
            first_evidence
                .and_then(|e| e.get("text"))
                .and_then(|x| x.as_str())
                .unwrap_or(""),
            600,
        );
        let url = sanitize_url(
            first_evidence
                .and_then(|e| e.get("sourceUrl"))
                .and_then(|x| x.as_str()),
        );
        let author = first_evidence
            .and_then(|e| e.get("author"))
            .and_then(|x| x.as_str())
            .map(|s| bound_str(s.trim_start_matches('@'), 40));
        let scope_label = if models.is_empty() {
            "使用额度".to_string()
        } else {
            format!("{} 额度", models.join("/"))
        };
        let summary_zh = match signal {
            "imminent" => format!("AGY 计划重置 {scope_label}。"),
            "rolling_out" => format!("AGY 正在全量推送 {scope_label} 重置。"),
            _ => format!("AGY 宣布重置 {scope_label}。"),
        };
        let summary_en = if !text.is_empty() {
            text.clone()
        } else {
            format!("Antigravity {} ({})", signal_label(signal, false), models.join("/"))
        };
        events.push(ResetForecastEvent {
            event_id: bound_str(event_id, 64),
            signal: signal.to_string(),
            announced_at: parse_ts(obj.get("announcementAt"))
                .or_else(|| first_evidence.and_then(|e| parse_ts(e.get("publishedAt")))),
            expected_at: parse_ts(obj.get("expectedAt")),
            deadline: false,
            expected_time_exact: false,
            eta_text: None,
            summary_zh,
            summary_en,
            translation_zh: String::new(),
            original_text: text,
            url,
            author,
            source: "nextreset-agy".to_string(),
            via: Some("NextReset".to_string()),
            model_scope: models,
        });
    }

    let mut prov = ProviderResetForecast {
        provider: "antigravity".to_string(),
        product: "AGY".to_string(),
        status: "quiet".to_string(),
        last_checked_at: data_as_of.or(Some(now)),
        source: Some("nextreset-agy".to_string()),
        health_status: "ok".to_string(),
        active_forecast: None,
        latest_reset: None,
        recent_events: events,
    };
    prov.recompute_status(now);
    Some(prov)
}

/// Optional parser for `codex-reset-radar` v2.0 public summary JSON (when configured as custom URL).
pub fn parse_codex_radar_v2(val: &Value, now: DateTime<Utc>) -> Option<ProviderResetForecast> {
    if val.get("service").and_then(|x| x.as_str()) != Some("codex-reset-radar") {
        return None;
    }
    let window = val.get("window")?.as_object()?;
    let status_raw = window.get("status").and_then(|x| x.as_str()).unwrap_or("");
    let signal = if window.get("open").and_then(|x| x.as_bool()) == Some(true) {
        "rolling_out"
    } else if status_raw.eq_ignore_ascii_case("completed") {
        "completed"
    } else if status_raw.eq_ignore_ascii_case("scheduled") || status_raw.eq_ignore_ascii_case("imminent") {
        "imminent"
    } else {
        "quiet"
    };
    let mut events = Vec::new();
    if signal != "quiet" {
        let eid = val
            .pointer("/completion_observation/event_id")
            .and_then(|x| x.as_str())
            .or_else(|| window.get("occurred_on").and_then(|x| x.as_str()))
            .unwrap_or("codex-radar");
        let title = window.get("title").and_then(|x| x.as_str()).unwrap_or("");
        let msg = window.get("message").and_then(|x| x.as_str()).unwrap_or("");
        let summary_zh = bound_str(if !title.is_empty() { title } else { msg }, 400);
        let summary_en = bound_str(
            val.pointer("/prediction/summary_en")
                .and_then(|x| x.as_str())
                .unwrap_or(msg),
            400,
        );
        let announced_at = parse_ts(window.get("official_confirmation_published_at"))
            .or_else(|| parse_ts(window.get("opened_at")))
            .or_else(|| {
                window
                    .get("occurred_on")
                    .and_then(|x| x.as_str())
                    .and_then(|d| parse_ts(Some(&Value::String(format!("{d}T00:00:00Z")))))
            });
        events.push(ResetForecastEvent {
            event_id: bound_str(eid, 64),
            signal: signal.to_string(),
            announced_at,
            expected_at: None,
            deadline: false,
            expected_time_exact: false,
            eta_text: None,
            summary_zh,
            summary_en,
            translation_zh: String::new(),
            original_text: bound_str(msg, 600),
            url: sanitize_url(window.get("source_url").and_then(|x| x.as_str())),
            author: None,
            source: "codex-reset-radar".to_string(),
            via: Some("CodexRadar".to_string()),
            model_scope: Vec::new(),
        });
    }
    let mut prov = ProviderResetForecast {
        provider: "codex".to_string(),
        product: "Codex".to_string(),
        status: "quiet".to_string(),
        last_checked_at: parse_ts(val.get("monitored_at")).or(Some(now)),
        source: Some("codex-reset-radar".to_string()),
        health_status: "ok".to_string(),
        active_forecast: None,
        latest_reset: None,
        recent_events: events,
    };
    prov.recompute_status(now);
    Some(prov)
}

/// Auto-detect and parse any supported reset-forecast JSON payload from a custom feed URL.
pub fn parse_custom_payload(val: &Value, now: DateTime<Utc>) -> Option<ResetForecastSnapshot> {
    if let Some(snap) = parse_zgs_forecast_v1(val, now) {
        return Some(snap);
    }
    if let Some(codex) = parse_codex_resets_v1(val, now) {
        let mut providers = BTreeMap::new();
        providers.insert("codex".to_string(), codex);
        return Some(ResetForecastSnapshot {
            schema_version: CACHE_SCHEMA_VERSION,
            enabled: true,
            mode: "custom".to_string(),
            source_kind: "custom".to_string(),
            service: Some("codex-resets".to_string()),
            generated_at: parse_ts(val.pointer("/meta/generated_at")),
            captured_at: Some(now),
            stale_after_seconds: DEFAULT_STALE_AFTER_SECONDS,
            stale: false,
            fallback_used: false,
            error: None,
            providers,
        });
    }
    if let Some(agy) = parse_nextreset_agy_v1(val, now) {
        let mut providers = BTreeMap::new();
        providers.insert("antigravity".to_string(), agy);
        return Some(ResetForecastSnapshot {
            schema_version: CACHE_SCHEMA_VERSION,
            enabled: true,
            mode: "custom".to_string(),
            source_kind: "custom".to_string(),
            service: Some("nextreset".to_string()),
            generated_at: parse_ts(val.get("dataAsOf")),
            captured_at: Some(now),
            stale_after_seconds: DEFAULT_STALE_AFTER_SECONDS,
            stale: false,
            fallback_used: false,
            error: None,
            providers,
        });
    }
    if let Some(radar) = parse_codex_radar_v2(val, now) {
        let mut providers = BTreeMap::new();
        providers.insert("codex".to_string(), radar);
        return Some(ResetForecastSnapshot {
            schema_version: CACHE_SCHEMA_VERSION,
            enabled: true,
            mode: "custom".to_string(),
            source_kind: "custom".to_string(),
            service: Some("codex-reset-radar".to_string()),
            generated_at: parse_ts(val.get("monitored_at")),
            captured_at: Some(now),
            stale_after_seconds: 3600,
            stale: false,
            fallback_used: false,
            error: None,
            providers,
        });
    }
    None
}

fn build_direct_http_client(timeout: Duration) -> reqwest::Client {
    build_direct_http_client_with_timeout(timeout)
}

fn is_loopback_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or("");
    let auth = rest.split('/').next().unwrap_or("");
    let host = if let Some(b) = auth.strip_prefix('[') {
        b.split(']').next().unwrap_or("")
    } else {
        auth.split(':').next().unwrap_or("")
    };
    matches!(host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "::1")
}

async fn send_json_request(client: &reqwest::Client, url: &str) -> Result<Value, (String, bool)> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| (format!("request failed: {e}"), e.is_connect() || e.is_timeout()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err((format!("HTTP {}", status.as_u16()), false));
    }
    let bytes = read_bytes_bounded(resp, MAX_SMALL_JSON_BYTES as usize)
        .await
        .ok_or_else(|| ("response exceeded size limit".to_string(), false))?;
    serde_json::from_slice::<Value>(&bytes).map_err(|e| (format!("invalid JSON: {e}"), false))
}

async fn fetch_json_bounded(url: &str) -> Result<Value, String> {
    if is_loopback_url(url) {
        let direct = build_direct_http_client(Duration::from_secs(8));
        return send_json_request(&direct, url).await.map_err(|(e, _)| e);
    }
    let client = build_http_client_with_timeout(Duration::from_secs(10));
    match send_json_request(&client, url).await {
        Ok(v) => Ok(v),
        Err((first_err, true)) => {
            // If system proxy fails to reach a private/LAN/mesh endpoint, retry once direct.
            let direct = build_direct_http_client(Duration::from_secs(6));
            send_json_request(&direct, url)
                .await
                .map_err(|_| first_err)
        }
        Err((e, false)) => Err(e),
    }
}

async fn fetch_public_sources(
    now: DateTime<Utc>,
    cached: &ResetForecastSnapshot,
) -> (ResetForecastSnapshot, usize) {
    let (codex_res, agy_res) = tokio::join!(
        fetch_json_bounded(PUBLIC_CODEX_RESETS_URL),
        fetch_json_bounded(PUBLIC_NEXTRESET_AGY_URL),
    );
    let mut providers = BTreeMap::new();
    let mut errs = Vec::new();
    let mut ok_count = 0usize;

    match codex_res.and_then(|v| {
        parse_codex_resets_v1(&v, now).ok_or_else(|| "unexpected codex-resets schema".to_string())
    }) {
        Ok(p) => {
            providers.insert("codex".to_string(), p);
            ok_count += 1;
        }
        Err(e) => {
            errs.push(format!("codex: {e}"));
            if let Some(old) = cached.providers.get("codex") {
                let mut cloned = old.clone();
                cloned.recompute_status(now);
                providers.insert("codex".to_string(), cloned);
            }
        }
    }

    match agy_res.and_then(|v| {
        parse_nextreset_agy_v1(&v, now).ok_or_else(|| "unexpected nextreset-agy schema".to_string())
    }) {
        Ok(p) => {
            providers.insert("antigravity".to_string(), p);
            ok_count += 1;
        }
        Err(e) => {
            errs.push(format!("antigravity: {e}"));
            if let Some(old) = cached.providers.get("antigravity") {
                let mut cloned = old.clone();
                cloned.recompute_status(now);
                providers.insert("antigravity".to_string(), cloned);
            }
        }
    }

    let mut snap = ResetForecastSnapshot {
        schema_version: CACHE_SCHEMA_VERSION,
        enabled: true,
        mode: "public".to_string(),
        source_kind: if ok_count > 0 { "public" } else { "cache" }.to_string(),
        service: Some("public-reset-feeds".to_string()),
        generated_at: (ok_count > 0).then_some(now).or(cached.generated_at),
        captured_at: (ok_count > 0).then_some(now).or(cached.captured_at),
        stale_after_seconds: 1800,
        stale: ok_count == 0,
        fallback_used: false,
        error: (!errs.is_empty()).then(|| errs.join("; ")),
        providers,
    };
    snap.recompute_all(now);
    (snap, ok_count)
}

/// Evaluate newly observed forecast/reset events against deduplicated cache state.
/// Cold start primes existing IDs without firing notifications; subsequent new events fire once.
pub fn evaluate_alert(
    cache: &mut ResetForecastCache,
    snap: &ResetForecastSnapshot,
    alerts_enabled: bool,
    zh: bool,
    now: DateTime<Utc>,
) -> Option<QuotaAlertEvent> {
    if !snap.enabled || snap.providers.is_empty() {
        return None;
    }

    let collect_ids = |s: &ResetForecastSnapshot| -> Vec<String> {
        let mut ids = Vec::new();
        for p in s.providers.values() {
            for ev in p
                .active_forecast
                .iter()
                .chain(p.latest_reset.iter())
                .chain(p.recent_events.iter())
            {
                let key = format!("{}:{}:{}", p.provider, ev.event_id, ev.signal);
                if !ids.contains(&key) {
                    ids.push(key);
                }
            }
        }
        ids
    };

    if !cache.primed {
        for id in collect_ids(snap) {
            if !cache.notified_event_ids.contains(&id) {
                cache.notified_event_ids.push(id);
            }
        }
        if cache.notified_event_ids.len() > MAX_NOTIFIED_IDS {
            let excess = cache.notified_event_ids.len() - MAX_NOTIFIED_IDS;
            cache.notified_event_ids.drain(0..excess);
        }
        cache.primed = true;
        return None;
    }

    let mut chosen: Option<(&ProviderResetForecast, &ResetForecastEvent)> = None;
    for p in snap.providers.values() {
        let Some(ev) = p.display_event() else {
            continue;
        };
        if !matches!(
            ev.signal.as_str(),
            "imminent" | "banked" | "rolling_out" | "completed"
        ) {
            continue;
        }
        if ev.source == "local-quota-observed" {
            continue;
        }
        if matches!(ev.signal.as_str(), "completed" | "rolling_out")
            && ev
                .announced_at
                .is_some_and(|t| (now - t).num_seconds() > 2 * 3600)
        {
            continue;
        }
        let key = format!("{}:{}:{}", p.provider, ev.event_id, ev.signal);
        if cache.notified_event_ids.contains(&key) {
            continue;
        }
        cache.notified_event_ids.push(key);
        if chosen.is_none() {
            chosen = Some((p, ev));
        }
    }
    if cache.notified_event_ids.len() > MAX_NOTIFIED_IDS {
        let excess = cache.notified_event_ids.len() - MAX_NOTIFIED_IDS;
        cache.notified_event_ids.drain(0..excess);
    }

    if !alerts_enabled {
        return None;
    }
    let (prov, ev) = chosen?;
    let label = signal_label(&ev.signal, zh);
    let title = format!("{} · {}", prov.product, label);
    let eta_part = if let Some(t) = ev.expected_at {
        let local_dt = t.with_timezone(&Local);
        let (_, tz_full) = local_tz_labels(local_dt, zh);
        let local_ts = local_dt.format("%m/%d %H:%M");
        if ev.is_expected_time_exact() {
            if ev.deadline {
                Some(if zh {
                    format!("最晚 {tz_full} {local_ts} 前  ·  ")
                } else {
                    format!("By {local_ts} {tz_full}  ·  ")
                })
            } else {
                Some(if zh {
                    format!("预计 {tz_full} {local_ts}  ·  ")
                } else {
                    format!("ETA {local_ts} {tz_full}  ·  ")
                })
            }
        } else {
            Some(if zh {
                format!("大致 {tz_full} {local_ts} 前（未定钟点）  ·  ")
            } else {
                format!("Approx. by {local_ts} {tz_full} (hour TBD)  ·  ")
            })
        }
    } else if matches!(ev.signal.as_str(), "imminent" | "precursor") {
        ev.eta_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|eta| {
                if zh {
                    format!("大致 {eta}  ·  ")
                } else {
                    format!("Approx. {eta}  ·  ")
                }
            })
    } else {
        None
    };
    let body = format!(
        "{}{}",
        eta_part.unwrap_or_default(),
        bound_str(&ev.display_summary(zh), 160)
    );
    Some(QuotaAlertEvent {
        title,
        body,
        warning: matches!(ev.signal.as_str(), "imminent" | "precursor"),
    })
}

/// Fetch, merge, cache, and evaluate reset forecasts according to `AppSettings`.
pub async fn refresh_reset_forecast(
    paths: &AppPaths,
    settings: &AppSettings,
    zh: bool,
) -> (ResetForecastSnapshot, Option<QuotaAlertEvent>) {
    let now = Utc::now();
    let mode = settings.reset_forecast_mode.clone();
    if !settings.is_reset_forecast_enabled() {
        return (ResetForecastSnapshot::disabled(&mode), None);
    }

    let mut cache = ResetForecastCache::load(paths);
    let custom_url = settings.reset_forecast_feed_url.trim();
    let mut snap: ResetForecastSnapshot;

    match mode.as_str() {
        "custom" => {
            if custom_url.is_empty() {
                snap = cache.snapshot.clone();
                snap.enabled = true;
                snap.mode = "custom".to_string();
                snap.source_kind = if snap.providers.is_empty() { "none" } else { "cache" }.to_string();
                snap.stale = true;
                snap.fallback_used = false;
                snap.error = Some("No custom reset forecast URL configured.".to_string());
                snap.recompute_all(now);
            } else {
                match fetch_json_bounded(custom_url).await.and_then(|v| {
                    parse_custom_payload(&v, now)
                        .ok_or_else(|| "unrecognized reset forecast JSON schema".to_string())
                }) {
                    Ok(mut parsed) => {
                        parsed.mode = "custom".to_string();
                        snap = parsed;
                    }
                    Err(e) => {
                        snap = cache.snapshot.clone();
                        snap.enabled = true;
                        snap.mode = "custom".to_string();
                        snap.source_kind = if snap.providers.is_empty() { "none" } else { "cache" }.to_string();
                        snap.stale = true;
                        snap.fallback_used = false;
                        snap.error = Some(e);
                        snap.recompute_all(now);
                    }
                }
            }
        }
        "public" => {
            let (mut pub_snap, _) = fetch_public_sources(now, &cache.snapshot).await;
            pub_snap.mode = "public".to_string();
            snap = pub_snap;
        }
        _ => {
            // "auto": prefer configured custom feed URL; for non-loopback custom feeds, also
            // cross-merge structured public feeds with a short bounded budget so a lagging custom
            // feed never leaves a stale imminent alert hanging after an official reset lands.
            if !custom_url.is_empty() {
                if paths.isolated_data_root || is_loopback_url(custom_url) {
                    match fetch_json_bounded(custom_url).await.and_then(|v| {
                        parse_custom_payload(&v, now)
                            .ok_or_else(|| "unrecognized reset forecast JSON schema".to_string())
                    }) {
                        Ok(mut parsed) => {
                            parsed.mode = "auto".to_string();
                            snap = parsed;
                        }
                        Err(custom_err) => {
                            snap = cache.snapshot.clone();
                            snap.enabled = true;
                            snap.mode = "auto".to_string();
                            snap.source_kind =
                                if snap.providers.is_empty() { "none" } else { "cache" }.to_string();
                            snap.stale = true;
                            snap.fallback_used = false;
                            snap.error = Some(custom_err);
                            snap.recompute_all(now);
                        }
                    }
                } else {
                    let cached_for_pub = cache.snapshot.clone();
                    let mut pub_task = tokio::spawn(async move {
                        fetch_public_sources(now, &cached_for_pub).await
                    });
                    match fetch_json_bounded(custom_url).await.and_then(|v| {
                        parse_custom_payload(&v, now)
                            .ok_or_else(|| "unrecognized reset forecast JSON schema".to_string())
                    }) {
                        Ok(mut parsed) => {
                            parsed.mode = "auto".to_string();
                            match tokio::time::timeout(Duration::from_secs(3), &mut pub_task).await {
                                Ok(Ok((pub_snap, ok_count))) if ok_count > 0 => {
                                    merge_supplement_snapshot(&mut parsed, &pub_snap, now);
                                }
                                _ => {
                                    pub_task.abort();
                                }
                            }
                            snap = parsed;
                        }
                        Err(custom_err) => {
                            let (mut pub_snap, ok_count) = match pub_task.await {
                                Ok(res) => res,
                                Err(_) => fetch_public_sources(now, &cache.snapshot).await,
                            };
                            pub_snap.mode = "auto".to_string();
                            pub_snap.fallback_used = ok_count > 0;
                            if ok_count == 0 {
                                pub_snap.error = Some(format!(
                                    "custom ({custom_err}); public ({})",
                                    pub_snap.error.unwrap_or_default()
                                ));
                            }
                            snap = pub_snap;
                        }
                    }
                }
            } else {
                let (mut pub_snap, _) = fetch_public_sources(now, &cache.snapshot).await;
                pub_snap.mode = "auto".to_string();
                snap = pub_snap;
            }
        }
    }

    reconcile_with_paths(&mut snap, paths, now);
    let allow_alerts = settings.enable_alerts && settings.reset_forecast_alerts;
    let alert = evaluate_alert(&mut cache, &snap, allow_alerts, zh, now);
    cache.snapshot = snap.clone();
    cache.save(paths);
    (snap, alert)
}

pub fn load_cached_reset_forecast(paths: &AppPaths, settings: &AppSettings) -> ResetForecastSnapshot {
    if !settings.is_reset_forecast_enabled() {
        return ResetForecastSnapshot::disabled(&settings.reset_forecast_mode);
    }
    let now = Utc::now();
    let mut cache = ResetForecastCache::load(paths);
    cache.snapshot.enabled = true;
    cache.snapshot.mode = settings.reset_forecast_mode.clone();
    if cache.snapshot.providers.is_empty() && cache.snapshot.source_kind == "disabled" {
        cache.snapshot.source_kind = "none".to_string();
    }
    cache.snapshot.recompute_all(now);
    reconcile_with_paths(&mut cache.snapshot, paths, now);
    cache.snapshot
}

pub fn is_reset_forecast_module_id(id: &str) -> bool {
    id == MODULE_RESET_FORECAST
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_zgs_v1_snapshot_and_ages_out_expired_forecasts() {
        let now = DateTime::parse_from_rfc3339("2026-12-29T15:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let payload = json!({
            "schemaVersion": 1,
            "service": "zgs-external-monitors",
            "generatedAt": "2026-12-29T14:55:00Z",
            "staleAfterSeconds": 900,
            "providers": {
                "codex": {
                    "provider": "codex",
                    "product": "Codex",
                    "status": "imminent",
                    "lastCheckedAt": "2026-12-29T14:54:00Z",
                    "source": "nextreset",
                    "healthStatus": "ok",
                    "activeForecast": {
                        "eventId": "2137714741552595054",
                        "signal": "imminent",
                        "announcedAt": "2026-12-29T00:58:05Z",
                        "expectedAt": "2026-12-30T08:00:00Z",
                        "summaryZh": "官方称明天将再次重置额度。",
                        "translationZh": "明天会再次重置。",
                        "originalText": "@mgeorgi We will reset again tomorrow",
                        "url": "https://x.com/thsottiaux/status/2137714741552595054",
                        "author": "thsottiaux",
                        "source": "deepseek+reset-archive"
                    },
                    "latestReset": null,
                    "recentEvents": []
                },
                "antigravity": {
                    "provider": "antigravity",
                    "product": "AGY",
                    "status": "rolling_out",
                    "lastCheckedAt": "2026-12-29T14:54:10Z",
                    "source": "nextreset",
                    "healthStatus": "ok",
                    "activeForecast": null,
                    "latestReset": {
                        "eventId": "2137657618319728735",
                        "signal": "rolling_out",
                        "announcedAt": "2026-12-28T21:11:06Z",
                        "summaryZh": "AGY 宣布重置 Gemini 额度。",
                        "url": "https://x.com/_mohansolo/status/2137657618319728735",
                        "author": "_mohansolo",
                        "modelScope": ["Gemini"]
                    },
                    "recentEvents": []
                }
            }
        });

        let mut snap = parse_zgs_forecast_v1(&payload, now).expect("valid v1");
        assert!(!snap.stale);
        assert_eq!(snap.providers["codex"].status, "imminent");
        assert_eq!(snap.providers["codex"].dock_badge(), Some("imminent"));
        // "We will reset again tomorrow" has no explicit clock hour -> approximate, not exact
        assert!(
            !snap.providers["codex"]
                .active_forecast
                .as_ref()
                .unwrap()
                .expected_time_exact
        );
        // 18h-old upstream `rolling_out` ages out to quiet/completed with no lingering dock badge
        assert_eq!(snap.providers["antigravity"].status, "quiet");
        assert_eq!(
            snap.providers["antigravity"]
                .latest_reset
                .as_ref()
                .unwrap()
                .signal,
            "completed"
        );
        assert_eq!(snap.providers["antigravity"].dock_badge(), None);
        assert_eq!(snap.active_count(), 1);

        // 8 hours past expectedAt -> expires to quiet
        let later = DateTime::parse_from_rfc3339("2026-12-30T16:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        snap.recompute_all(later);
        assert!(snap.stale);
        assert_eq!(snap.providers["codex"].status, "quiet");
        assert!(snap.providers["codex"].active_forecast.is_none());
        assert_eq!(snap.providers["antigravity"].status, "quiet");
    }

    #[test]
    fn parses_public_codex_resets_and_nextreset_agy_payloads() {
        let now = DateTime::parse_from_rfc3339("2026-12-29T14:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let codex_json = json!({
            "meta": {"api_version": "v1", "generated_at": "2026-12-29T14:29:54Z"},
            "data": {
                "latest_reset": {
                    "id": "observed-2137685978311720999",
                    "announced_at": "2026-12-29T00:00:00Z",
                    "text": "Codex usage limits have been reset.",
                    "source": {"url": "https://x.com/thsottiaux/status/2137685978311720999"}
                },
                "scheduled_reset": {
                    "id": "2137714741552595054",
                    "announced_at": "2026-12-29T00:58:05Z",
                    "scheduled_for": "2026-12-30T08:00:00Z",
                    "text": "@mgeorgi We will reset again tomorrow",
                    "source": {"author": "thsottiaux", "url": "https://x.com/thsottiaux/status/2137714741552595054"}
                }
            }
        });
        let codex = parse_codex_resets_v1(&codex_json, now).expect("codex parsed");
        assert_eq!(codex.status, "imminent");
        assert_eq!(
            codex.active_forecast.as_ref().unwrap().event_id,
            "2137714741552595054"
        );
        assert!(codex.active_forecast.as_ref().unwrap().expected_at.is_some());

        let agy_json = json!({
            "schemaVersion": "1.0",
            "productId": "antigravity",
            "dataAsOf": "2026-12-29T13:32:04Z",
            "events": [{
                "eventId": "antigravity-2137657618319728735",
                "lifecycle": "rolling_out",
                "announcementAt": "2026-12-29T13:30:00Z",
                "modelScope": {"models": ["Gemini"]},
                "evidence": [{
                    "postId": "2137657618319728735",
                    "author": "_mohansolo",
                    "sourceUrl": "https://x.com/_mohansolo/status/2137657618319728735",
                    "publishedAt": "2026-12-29T13:30:00Z",
                    "text": "Resetting Gemini quota again for all Antigravity users!"
                }]
            }]
        });
        let agy = parse_nextreset_agy_v1(&agy_json, now).expect("agy parsed");
        assert_eq!(agy.status, "rolling_out");
        // Even fresh rolling_out must not leave a lingering green dot on the taskbar ring.
        assert_eq!(agy.dock_badge(), None);
        assert_eq!(
            agy.latest_reset.as_ref().unwrap().model_scope,
            vec!["Gemini".to_string()]
        );
    }

    #[test]
    fn alert_primes_without_spam_and_deduplicates_new_events() {
        let now = DateTime::parse_from_rfc3339("2026-12-29T15:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut cache = ResetForecastCache::default();
        let make_snap = |eid: &str, sig: &str| {
            let mut providers = BTreeMap::new();
            let ev = ResetForecastEvent {
                event_id: eid.to_string(),
                signal: sig.to_string(),
                announced_at: Some(now - chrono::Duration::minutes(10)),
                expected_at: Some(now + chrono::Duration::hours(2)),
                summary_zh: "测试重置预告".to_string(),
                ..Default::default()
            };
            let mut p = ProviderResetForecast {
                provider: "codex".into(),
                product: "Codex".into(),
                status: sig.into(),
                active_forecast: (sig == "imminent").then(|| ev.clone()),
                latest_reset: (sig == "completed").then(|| ev.clone()),
                recent_events: vec![ev],
                ..Default::default()
            };
            p.recompute_status(now);
            providers.insert("codex".into(), p);
            ResetForecastSnapshot {
                enabled: true,
                providers,
                ..Default::default()
            }
        };

        // Cold boot primes without alert
        let snap1 = make_snap("100", "imminent");
        assert!(evaluate_alert(&mut cache, &snap1, true, true, now).is_none());
        assert!(cache.primed);
        // Same event stays silent
        assert!(evaluate_alert(&mut cache, &snap1, true, true, now).is_none());
        // Brand-new event fires once
        let snap2 = make_snap("200", "imminent");
        let ev = evaluate_alert(&mut cache, &snap2, true, true, now).expect("new event fires");
        assert!(ev.title.contains("Codex"));
        assert!(ev.warning);
        // Repeat of same new event does not re-fire
        assert!(evaluate_alert(&mut cache, &snap2, true, true, now).is_none());
    }

    #[test]
    fn distinguishes_exact_clock_times_from_fuzzy_day_placeholders() {
        assert!(!text_has_explicit_clock_time("@mgeorgi We will reset again tomorrow", false));
        assert!(!text_has_explicit_clock_time("明天", true));
        assert!(!text_has_explicit_clock_time("Resetting soon for 5 million users", false));
        assert!(!text_has_explicit_clock_time("How about I reset every single day", false));

        assert!(text_has_explicit_clock_time("Reset lands by 4pm PST.", false));
        assert!(text_has_explicit_clock_time("Reset lands before 1pm PST today.", false));
        assert!(text_has_explicit_clock_time("Resetting in the next 2 hours", false));
        assert!(text_has_explicit_clock_time("Resetting in 30 minutes", false));
        assert!(text_has_explicit_clock_time("Reset at 16:00 UTC", false));
        assert!(text_has_explicit_clock_time("by 8pm PST", true));
        assert!(text_has_explicit_clock_time("2小时内", true));
        assert!(text_has_explicit_clock_time("明天下午4点", true));

        assert_eq!(tz_labels_for_offset(8 * 3600, true), ("北京".into(), "北京时间".into()));
        assert_eq!(tz_labels_for_offset(8 * 3600, false), ("UTC+8".into(), "UTC+8".into()));
        assert_eq!(
            tz_labels_for_offset(-8 * 3600, true),
            ("UTC-8".into(), "本地时间(UTC-8)".into())
        );
        assert_eq!(tz_labels_for_offset(0, false), ("UTC".into(), "UTC".into()));
    }

    #[test]
    fn notice_url_allowlist_blocks_untrusted_hosts_and_schemes() {
        assert!(is_trusted_notice_url("https://x.com/thsottiaux/status/2137714741552595054"));
        assert!(is_trusted_notice_url("https://codex-resets.com/"));
        assert!(is_trusted_notice_url("https://nextreset.org/tibo-updates/"));
        assert!(!is_trusted_notice_url("http://x.com/thsottiaux/status/1"));
        assert!(!is_trusted_notice_url("https://evil.example/status/1"));
        assert!(!is_trusted_notice_url("https://x.com@evil.example/status/1"));
        assert!(!is_trusted_notice_url("javascript:alert(1)"));
    }

    fn ts(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn sample(at: &str, used: f64, resets: Option<&str>) -> QuotaRateSample {
        QuotaRateSample {
            captured_at: ts(at),
            used_percent: used,
            resets_at: resets.map(ts),
        }
    }

    #[test]
    fn merge_supplement_clears_stale_custom_forecast_with_newer_public_completion() {
        let now = ts("2026-12-30T05:35:00Z");
        let custom_payload = json!({
            "schemaVersion": 1,
            "service": "zgs-external-monitors",
            "generatedAt": "2026-12-30T05:33:00Z",
            "staleAfterSeconds": 900,
            "providers": {
                "codex": {
                    "provider": "codex",
                    "product": "Codex",
                    "status": "imminent",
                    "lastCheckedAt": "2026-12-30T05:33:00Z",
                    "source": "nextreset",
                    "healthStatus": "ok",
                    "activeForecast": {
                        "eventId": "2137714741552595054",
                        "signal": "imminent",
                        "announcedAt": "2026-12-29T00:58:05Z",
                        "expectedAt": "2026-12-30T08:00:00Z",
                        "summaryZh": "官方称明天将再次重置额度，属预告性信号。",
                        "originalText": "@mgeorgi We will reset again tomorrow",
                        "url": "https://x.com/thsottiaux/status/2137714741552595054",
                        "author": "thsottiaux",
                        "source": "deepseek+reset-archive"
                    },
                    "latestReset": {
                        "eventId": "2128395632465576043",
                        "signal": "completed",
                        "announcedAt": "2026-12-03T07:47:17Z",
                        "summaryZh": "旧重置",
                        "source": "deepseek+reset-archive"
                    },
                    "recentEvents": []
                },
                "antigravity": {
                    "provider": "antigravity",
                    "product": "AGY",
                    "status": "quiet",
                    "lastCheckedAt": "2026-12-30T05:31:00Z",
                    "source": "nextreset",
                    "healthStatus": "ok",
                    "latestReset": {
                        "eventId": "2137657618319728735",
                        "signal": "completed",
                        "announcedAt": "2026-12-28T21:11:06Z",
                        "summaryZh": "AGY 宣布重置 Gemini 额度。",
                        "modelScope": ["Gemini"],
                        "source": "structured-reset"
                    },
                    "recentEvents": []
                }
            }
        });
        let public_codex_json = json!({
            "meta": {"api_version": "v1", "generated_at": "2026-12-30T05:34:07Z"},
            "data": {
                "latest_reset": {
                    "id": "2138086935554113935",
                    "announced_at": "2026-12-30T01:37:03Z",
                    "text": "OK. We're going, will be propagated by 6pm PST.",
                    "source": {"author": "thsottiaux", "url": "https://x.com/thsottiaux/status/2138086935554113935"}
                },
                "scheduled_reset": null,
                "active_watch": null
            }
        });
        let public_agy_json = json!({
            "schemaVersion": "1.0",
            "productId": "antigravity",
            "dataAsOf": "2026-12-30T05:11:41Z",
            "events": [{
                "eventId": "antigravity-2137657618319728735",
                "lifecycle": "rolling_out",
                "announcementAt": "2026-12-28T21:11:06Z",
                "modelScope": {"models": ["Gemini"]},
                "evidence": [{
                    "postId": "2137657618319728735",
                    "author": "_mohansolo",
                    "sourceUrl": "https://x.com/_mohansolo/status/2137657618319728735",
                    "publishedAt": "2026-12-28T21:11:06Z",
                    "text": "Resetting Gemini quota again!"
                }]
            }]
        });

        let mut custom = parse_zgs_forecast_v1(&custom_payload, now).unwrap();
        assert_eq!(custom.providers["codex"].status, "imminent");
        assert_eq!(custom.active_count(), 1);

        let mut sup = ResetForecastSnapshot {
            enabled: true,
            ..Default::default()
        };
        sup.providers
            .insert("codex".into(), parse_codex_resets_v1(&public_codex_json, now).unwrap());
        sup.providers.insert(
            "antigravity".into(),
            parse_nextreset_agy_v1(&public_agy_json, now).unwrap(),
        );

        merge_supplement_snapshot(&mut custom, &sup, now);
        // Newer official completion (01:37Z) supersedes yesterday's imminent forecast and has aged >2h -> quiet.
        assert_eq!(custom.providers["codex"].status, "quiet");
        assert!(custom.providers["codex"].active_forecast.is_none());
        assert_eq!(
            custom.providers["codex"].latest_reset.as_ref().unwrap().event_id,
            "2138086935554113935"
        );
        assert_eq!(custom.providers["codex"].dock_badge(), None);
        // Aged AGY event stays completed/quiet and preserves custom Chinese summary.
        assert_eq!(custom.providers["antigravity"].status, "quiet");
        assert_eq!(
            custom.providers["antigravity"].latest_reset.as_ref().unwrap().signal,
            "completed"
        );
        assert_eq!(
            custom.providers["antigravity"]
                .latest_reset
                .as_ref()
                .unwrap()
                .summary_zh,
            "AGY 宣布重置 Gemini 额度。"
        );
        assert_eq!(custom.active_count(), 0);
    }

    #[test]
    fn observed_same_numeric_id_clears_imminent_forecast() {
        let now = ts("2026-12-29T01:00:00Z");
        let mut p = ProviderResetForecast {
            provider: "codex".into(),
            product: "Codex".into(),
            recent_events: vec![
                ResetForecastEvent {
                    event_id: "2137685978311720999".into(),
                    signal: "imminent".into(),
                    announced_at: Some(ts("2026-12-29T00:05:00Z")),
                    expected_at: Some(ts("2026-12-29T08:00:00Z")),
                    ..Default::default()
                },
                ResetForecastEvent {
                    event_id: "observed-2137685978311720999".into(),
                    signal: "completed".into(),
                    announced_at: Some(ts("2026-12-29T00:00:00Z")),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        p.recompute_status(now);
        assert!(p.active_forecast.is_none());
        assert_eq!(p.status, "completed");
        assert_eq!(p.dock_badge(), None);
    }

    fn pending_codex_snap(announced: &str, expected: &str) -> ResetForecastSnapshot {
        let ev = ResetForecastEvent {
            event_id: "2137714741552595054".into(),
            signal: "imminent".into(),
            announced_at: Some(ts(announced)),
            expected_at: Some(ts(expected)),
            summary_zh: "官方称明天将再次重置额度。".into(),
            url: Some("https://x.com/thsottiaux/status/2137714741552595054".into()),
            ..Default::default()
        };
        let mut p = ProviderResetForecast {
            provider: "codex".into(),
            product: "Codex".into(),
            status: "imminent".into(),
            active_forecast: Some(ev.clone()),
            recent_events: vec![ev],
            ..Default::default()
        };
        p.recompute_status(ts("2026-12-30T05:35:00Z"));
        let mut providers = BTreeMap::new();
        providers.insert("codex".into(), p);
        ResetForecastSnapshot {
            enabled: true,
            providers,
            ..Default::default()
        }
    }

    #[test]
    fn reconciles_codex_forecast_from_local_early_reset_and_rejects_false_positives() {
        let now = ts("2026-12-30T05:35:00Z");

        // 1. Two Pro accounts reset early (5+ days ahead of natural deadline) -> reconciled & aged to quiet.
        let mut snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        let mut hist = QuotaRateHistory::default();
        hist.series.insert(
            "codex.acct1\x007d".into(),
            vec![
                sample("2026-12-30T01:42:49Z", 100.0, Some("2027-01-04T23:42:56Z")),
                sample("2026-12-30T01:47:49Z", 0.0, Some("2027-01-06T01:47:49Z")),
                sample("2026-12-30T05:33:37Z", 17.0, Some("2027-01-06T03:24:39Z")),
            ],
        );
        hist.series.insert(
            "codex.acct2\x007d".into(),
            vec![
                sample("2026-12-30T01:42:49Z", 100.0, Some("2027-01-05T02:43:38Z")),
                sample("2026-12-30T01:47:49Z", 0.0, Some("2027-01-06T01:47:49Z")),
                sample("2026-12-30T05:33:37Z", 9.0, Some("2027-01-06T03:25:48Z")),
            ],
        );
        assert!(reconcile_with_quota_history(&mut snap, &hist, now));
        assert!(snap.providers["codex"].active_forecast.is_none());
        assert_eq!(snap.providers["codex"].status, "quiet");
        assert_eq!(snap.providers["codex"].dock_badge(), None);
        assert_eq!(
            snap.providers["codex"].latest_reset.as_ref().unwrap().source,
            "local-quota-observed"
        );

        // Freshly observed (<2h) becomes `completed` with no dock badge and no synthetic balloon alert.
        let fresh_now = ts("2026-12-30T02:15:00Z");
        let mut fresh_snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        assert!(reconcile_with_quota_history(&mut fresh_snap, &hist, fresh_now));
        assert_eq!(fresh_snap.providers["codex"].status, "completed");
        assert_eq!(fresh_snap.providers["codex"].dock_badge(), None);
        let mut cache = ResetForecastCache {
            primed: true,
            ..Default::default()
        };
        assert!(evaluate_alert(&mut cache, &fresh_snap, true, true, fresh_now).is_none());

        // 2. Natural deadline expiry must NOT clear an active forecast.
        let mut nat_snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        let mut nat_hist = QuotaRateHistory::default();
        nat_hist.series.insert(
            "codex.acct1\x007d".into(),
            vec![
                sample("2026-12-30T01:40:00Z", 100.0, Some("2026-12-30T01:45:00Z")),
                sample("2026-12-30T01:47:00Z", 0.0, Some("2027-01-06T01:47:00Z")),
            ],
        );
        assert!(!reconcile_with_quota_history(&mut nat_snap, &nat_hist, now));
        assert_eq!(nat_snap.providers["codex"].status, "imminent");

        // 3. Transient single-poll API glitch reverting within 20 min must NOT clear forecast.
        let mut glitch_snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        let mut glitch_hist = QuotaRateHistory::default();
        glitch_hist.series.insert(
            "codex.acct1\x007d".into(),
            vec![
                sample("2026-12-30T01:40:00Z", 80.0, Some("2027-01-04T23:42:56Z")),
                sample("2026-12-30T01:45:00Z", 0.0, Some("2027-01-04T23:42:56Z")),
                sample("2026-12-30T01:50:00Z", 80.0, Some("2027-01-04T23:42:56Z")),
            ],
        );
        assert!(!reconcile_with_quota_history(&mut glitch_snap, &glitch_hist, now));
        assert_eq!(glitch_snap.providers["codex"].status, "imminent");

        // 4. Single-account manual reset card while a second active peer stays at 70% unreset must NOT clear.
        let mut card_snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        let mut card_hist = QuotaRateHistory::default();
        card_hist.series.insert(
            "codex.acct1\x007d".into(),
            vec![
                sample("2026-12-30T01:42:00Z", 100.0, Some("2027-01-04T23:42:56Z")),
                sample("2026-12-30T01:47:00Z", 0.0, Some("2027-01-06T01:47:00Z")),
            ],
        );
        card_hist.series.insert(
            "codex.acct2\x007d".into(),
            vec![
                sample("2026-12-30T01:42:00Z", 70.0, Some("2027-01-05T02:43:38Z")),
                sample("2026-12-30T02:00:00Z", 72.0, Some("2027-01-05T02:43:38Z")),
            ],
        );
        assert!(!reconcile_with_quota_history(&mut card_snap, &card_hist, now));
        assert_eq!(card_snap.providers["codex"].status, "imminent");

        // 5. Prior offline reset whose pre-reset sample predates the announcement must NOT clear new forecast.
        let mut old_snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        let mut old_hist = QuotaRateHistory::default();
        old_hist.series.insert(
            "codex.acct1\x007d".into(),
            vec![
                sample("2026-12-28T10:00:00Z", 95.0, Some("2027-01-03T10:00:00Z")),
                sample("2026-12-29T02:00:00Z", 0.0, Some("2027-01-05T02:00:00Z")),
            ],
        );
        assert!(!reconcile_with_quota_history(&mut old_snap, &old_hist, now));
        assert_eq!(old_snap.providers["codex"].status, "imminent");
    }

    #[test]
    fn reconciles_antigravity_unchanged_deadline_reset_respecting_model_scope() {
        let now = ts("2026-12-30T05:35:00Z");
        let ev = ResetForecastEvent {
            event_id: "2139000000000000001".into(),
            signal: "imminent".into(),
            announced_at: Some(ts("2026-12-29T20:00:00Z")),
            expected_at: Some(ts("2026-12-30T08:00:00Z")),
            summary_zh: "AGY 计划重置 Gemini 额度。".into(),
            model_scope: vec!["Gemini".into()],
            ..Default::default()
        };
        let mut prov = ProviderResetForecast {
            provider: "antigravity".into(),
            product: "AGY".into(),
            status: "imminent".into(),
            active_forecast: Some(ev.clone()),
            recent_events: vec![ev],
            ..Default::default()
        };
        prov.recompute_status(now);
        let mut providers = BTreeMap::new();
        providers.insert("antigravity".into(), prov);
        let base_snap = ResetForecastSnapshot {
            enabled: true,
            providers,
            ..Default::default()
        };

        // Claude window dropping does NOT reconcile a Gemini-scoped forecast.
        let mut wrong_scope = base_snap.clone();
        let mut claude_hist = QuotaRateHistory::default();
        claude_hist.series.insert(
            "antigravity.acct1\0Claude and GPT models · 7d".into(),
            vec![
                sample("2026-12-30T01:00:00Z", 80.0, Some("2027-01-04T00:00:00Z")),
                sample("2026-12-30T01:10:00Z", 0.0, Some("2027-01-04T00:00:00Z")),
            ],
        );
        assert!(!reconcile_with_quota_history(&mut wrong_scope, &claude_hist, now));
        assert_eq!(wrong_scope.providers["antigravity"].status, "imminent");

        // Gemini window clearing with unchanged weekly refresh time reconciles even if usage climbs hours later.
        let mut matched = base_snap;
        let mut gemini_hist = QuotaRateHistory::default();
        gemini_hist.series.insert(
            "antigravity.acct1\0Gemini Models · 7d".into(),
            vec![
                sample("2026-12-30T01:00:00Z", 65.0, Some("2027-01-04T00:00:00Z")),
                sample("2026-12-30T01:10:00Z", 0.0, Some("2027-01-04T00:00:00Z")),
                sample("2026-12-30T01:20:00Z", 3.0, Some("2027-01-04T00:00:00Z")),
                sample("2026-12-30T05:30:00Z", 68.0, Some("2027-01-04T00:00:00Z")),
            ],
        );
        assert!(reconcile_with_quota_history(&mut matched, &gemini_hist, now));
        assert!(matched.providers["antigravity"].active_forecast.is_none());
        assert_eq!(matched.providers["antigravity"].status, "quiet");
        assert_eq!(matched.providers["antigravity"].dock_badge(), None);
    }

    #[test]
    fn reclassifies_already_landed_mislabelled_imminent_without_breaking_mixed_posts() {
        let now = ts("2026-12-12T04:30:00Z");
        // Real upstream mislabel: `"Happy GPT-6.3 Astra day. Reset landed."` with expectedAt <= announcedAt.
        let mut landed = ProviderResetForecast {
            provider: "codex".into(),
            product: "Codex".into(),
            recent_events: vec![ResetForecastEvent {
                event_id: "2131602423676641488".into(),
                signal: "imminent".into(),
                announced_at: Some(ts("2026-12-12T04:09:55Z")),
                expected_at: Some(ts("2026-12-12T04:00:00Z")),
                original_text: "Happy GPT-6.3 Astra day. Reset landed.".into(),
                summary_zh: "Tibo 宣布 GPT-6.3 Astra 发布日当天重置已生效。".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        landed.recompute_status(now);
        assert!(landed.active_forecast.is_none());
        assert_eq!(landed.status, "completed");
        assert_eq!(landed.dock_badge(), None);
        // Aging past 2h via `.at(...)` clears to quiet without needing another network refresh.
        let aged = landed.at(ts("2026-12-12T07:00:00Z"));
        assert_eq!(aged.status, "quiet");
        assert!(aged.display_event().is_none());

        // Mixed announcement ("done now. Tomorrow there is another one") MUST stay imminent!
        let mut mixed = ProviderResetForecast {
            provider: "codex".into(),
            product: "Codex".into(),
            recent_events: vec![ResetForecastEvent {
                event_id: "2136995950824673692".into(),
                signal: "imminent".into(),
                announced_at: Some(ts("2026-12-27T01:21:52Z")),
                expected_at: Some(ts("2026-12-28T00:00:00Z")),
                original_text: "Plus reset got a bit stuck, but done now. Tomorrow there is another one to celebrate the holidays. Lands by 4pm PST.".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        mixed.recompute_status(ts("2026-12-27T05:00:00Z"));
        assert_eq!(mixed.status, "imminent");
        assert!(mixed.active_forecast.is_some());
        assert_eq!(mixed.dock_badge(), Some("imminent"));

        // Light Codex usage (3% -> 0% with reset deadline jumping ahead 5 days) also reconciles.
        let mut light_snap = pending_codex_snap("2026-12-29T00:58:05Z", "2026-12-30T08:00:00Z");
        let mut light_hist = QuotaRateHistory::default();
        light_hist.series.insert(
            "codex.light1\x007d".into(),
            vec![
                sample("2026-12-30T01:42:00Z", 3.0, Some("2027-01-05T02:00:00Z")),
                sample("2026-12-30T01:47:00Z", 0.0, Some("2027-01-06T01:47:00Z")),
            ],
        );
        assert!(reconcile_with_quota_history(
            &mut light_snap,
            &light_hist,
            ts("2026-12-30T05:35:00Z")
        ));
        assert_eq!(light_snap.providers["codex"].status, "quiet");
    }

    #[test]
    fn provider_for_card_key_handles_cockpit_and_cache_write_protects_corrupt_or_future_schema() {
        assert_eq!(provider_for_card_key("cockpit:antigravity:u1"), "antigravity");
        assert_eq!(provider_for_card_key("cockpit:codex:acct-1"), "codex");
        assert_eq!(provider_for_card_key("antigravity.local"), "antigravity");
        assert_eq!(provider_for_card_key("codex:acc-1"), "codex");

        let now = ts("2026-12-30T05:35:00Z");
        let ev = ResetForecastEvent {
            event_id: "2139000000000000099".into(),
            signal: "imminent".into(),
            announced_at: Some(ts("2026-12-29T20:00:00Z")),
            expected_at: Some(ts("2026-12-30T08:00:00Z")),
            model_scope: vec!["Gemini".into()],
            ..Default::default()
        };
        let mut prov = ProviderResetForecast {
            provider: "antigravity".into(),
            product: "AGY".into(),
            status: "imminent".into(),
            active_forecast: Some(ev.clone()),
            recent_events: vec![ev],
            ..Default::default()
        };
        prov.recompute_status(now);
        let mut providers = BTreeMap::new();
        providers.insert("antigravity".into(), prov);
        let mut snap = ResetForecastSnapshot {
            enabled: true,
            providers,
            ..Default::default()
        };
        let mut hist = QuotaRateHistory::default();
        hist.series.insert(
            "cockpit:antigravity:legacy-u1\0Gemini · 7d".into(),
            vec![
                sample("2026-12-30T01:00:00Z", 70.0, Some("2027-01-04T00:00:00Z")),
                sample("2026-12-30T01:10:00Z", 0.0, Some("2027-01-04T00:00:00Z")),
            ],
        );
        assert!(reconcile_with_quota_history(&mut snap, &hist, now));
        assert_eq!(snap.providers["antigravity"].status, "quiet");

        let dir = std::env::temp_dir().join(format!(
            "ztb-rf-wp-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = AppPaths::for_data_dir(dir.clone());
        let cache_path = paths.reset_forecast_cache_path();

        let corrupt = "{not valid json";
        std::fs::write(&cache_path, corrupt).unwrap();
        let loaded_corrupt = ResetForecastCache::load(&paths);
        assert!(loaded_corrupt.is_write_protected());
        loaded_corrupt.save(&paths);
        ResetForecastCache::update_snapshot(&paths, &snap);
        assert_eq!(std::fs::read_to_string(&cache_path).unwrap(), corrupt);

        let future = r#"{"schemaVersion":99,"snapshot":{},"notifiedEventIds":["keep"],"primed":true}"#;
        std::fs::write(&cache_path, future).unwrap();
        let loaded_future = ResetForecastCache::load(&paths);
        assert!(loaded_future.is_write_protected());
        loaded_future.save(&paths);
        ResetForecastCache::update_snapshot(&paths, &snap);
        assert_eq!(std::fs::read_to_string(&cache_path).unwrap(), future);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
