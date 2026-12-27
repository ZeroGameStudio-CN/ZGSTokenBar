use std::collections::HashMap;
use std::fs;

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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuotaRateHistory {
    #[serde(default)]
    pub series: HashMap<String, Vec<QuotaRateSample>>,
    #[serde(skip)]
    write_protected: bool,
}

impl QuotaRateHistory {
    pub fn load(paths: &AppPaths) -> Self {
        let p = paths.quota_rate_history_path();
        if !p.exists() {
            return Self::default();
        }
        match fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
        {
            Some(h) => h,
            None => Self {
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
        if !h.write_protected {
            if let Ok(bytes) = serde_json::to_vec(&h) {
                let _ = crate::paths::atomic_write_unlocked(&p, &bytes);
            }
        }
        h
    }

    pub fn record(&mut self, cards: &[QuotaCard], now: DateTime<Utc>) {
        let cutoff = now - Duration::hours(26);
        for card in cards {
            if card.error.is_some() {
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
                vec.retain(|s| s.captured_at >= cutoff);
                let should_push = vec.last().is_none_or(|last| {
                    (now - last.captured_at).num_seconds() >= 120
                        || (last.used_percent - used).abs() >= 0.5
                });
                if should_push {
                    vec.push(QuotaRateSample {
                        captured_at: now,
                        used_percent: used,
                        resets_at: w.resets_at,
                    });
                    if vec.len() > 120 {
                        let excess = vec.len() - 120;
                        vec.drain(0..excess);
                    }
                }
            }
        }
        self.series.retain(|_, v| !v.is_empty());
    }

    pub fn samples_for(&self, card_key: &str, label: &str) -> &[QuotaRateSample] {
        let key = format!("{card_key}\0{label}");
        self.series.get(&key).map(|v| v.as_slice()).unwrap_or(&[])
    }
}

/// Stabilizes transient >=10% downward remaining jumps (e.g. partial API glitches) by holding
/// the previous stable reading until a second consecutive sample confirms the drop.
#[derive(Debug, Default)]
pub struct QuotaSnapshotStabilizer {
    state: HashMap<String, (f64, Option<DateTime<Utc>>, Option<f64>)>,
}

impl QuotaSnapshotStabilizer {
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
                let key = format!("{}\0{}", card.key, w.label);
                let far_from_reset = w
                    .resets_at
                    .is_none_or(|r| r > now + Duration::minutes(2));
                match self.state.get_mut(&key) {
                    None => {
                        self.state.insert(key, (new_used, w.resets_at, None));
                    }
                    Some((prev_used, prev_reset, pending_drop)) => {
                        let cycle_changed = match (*prev_reset, w.resets_at) {
                            (Some(pr), Some(nr)) => (nr - pr).num_minutes().abs() >= 20,
                            _ => false,
                        };
                        if cycle_changed {
                            *prev_used = new_used;
                            *prev_reset = w.resets_at;
                            *pending_drop = None;
                            continue;
                        }
                        let jump = new_used - *prev_used;
                        if jump >= 10.0 && far_from_reset {
                            if let Some(pend) = *pending_drop {
                                if (new_used - pend).abs() <= 5.0 || new_used >= pend {
                                    // Confirmed on second consecutive sample!
                                    *prev_used = new_used;
                                    *prev_reset = w.resets_at;
                                    *pending_drop = None;
                                } else {
                                    *pending_drop = Some(new_used);
                                    w.used_percent = Some(*prev_used);
                                }
                            } else {
                                // First suspicious >=10% drop: hold previous stable value until confirmed
                                *pending_drop = Some(new_used);
                                w.used_percent = Some(*prev_used);
                            }
                        } else {
                            *prev_used = new_used;
                            *prev_reset = w.resets_at;
                            *pending_drop = None;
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

/// Compute structured bilingual pace forecast from elapsed cycle burn rate + recent rate history,
/// plus detect `weekly_blocked` (5h active while matching sibling 7d/1w window is 100% depleted).
pub fn compute_pace_info(w: &QuotaWindow, now: DateTime<Utc>) -> Option<PaceInfo> {
    compute_pace_info_with_context(w, &[], &[], now)
}

pub fn compute_pace_info_with_context(
    w: &QuotaWindow,
    samples: &[QuotaRateSample],
    sibling_windows: &[QuotaWindow],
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

    let cycle_burn = match (w.resets_at, w.duration_seconds) {
        (Some(resets_at), dur) if dur > 0 => {
            let rem_secs = (resets_at - now).num_seconds() as f64;
            let elapsed_secs = dur as f64 - rem_secs;
            if elapsed_secs >= 300.0 {
                Some(used / elapsed_secs)
            } else {
                None
            }
        }
        _ => None,
    };

    // Recent sample slope within the current cycle (>= 5m span).
    // When `resets_at` is known, match only samples carrying the same reset cycle so pre-cycle
    // idle `resets_at: None` samples never dilute the active burn rate.
    let recent_burn = {
        let mut valid: Vec<&QuotaRateSample> = match w.resets_at {
            Some(resets_at) => samples
                .iter()
                .filter(|s| {
                    s.captured_at <= now + Duration::minutes(2)
                        && s.resets_at
                            .is_some_and(|sr| (sr - resets_at).num_minutes().abs() < 20)
                })
                .collect(),
            None => samples
                .iter()
                .filter(|s| {
                    s.captured_at <= now + Duration::minutes(2)
                        && (now - s.captured_at) <= Duration::hours(6)
                })
                .collect(),
        };
        if w.resets_at.is_none() && valid.len() >= 2 {
            // Keep only the contiguous suffix after any reset drop.
            if let Some(pos) = valid
                .windows(2)
                .rposition(|pair| pair[1].used_percent + 5.0 < pair[0].used_percent)
            {
                valid.drain(0..=pos);
            }
        }
        if valid.len() >= 2 {
            let first = valid.first().unwrap();
            let last = valid.last().unwrap();
            let fresh_enough =
                w.resets_at.is_some() || (now - last.captured_at) <= Duration::hours(2);
            let dt = (last.captured_at - first.captured_at).num_seconds() as f64;
            let du = last.used_percent - first.used_percent;
            if fresh_enough && dt >= 300.0 && du > 0.1 {
                Some(du / dt)
            } else {
                None
            }
        } else {
            None
        }
    };

    let burn_per_sec = match (recent_burn, cycle_burn) {
        (Some(rb), Some(cb)) => rb * 0.6 + cb * 0.4,
        (Some(rb), None) => rb,
        (None, Some(cb)) => cb,
        (None, None) => return None,
    };

    if let Some(resets_at) = w.resets_at {
        let rem_secs = (resets_at - now).num_seconds() as f64;
        let projected_total_used = used + burn_per_sec * rem_secs;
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
            let rem_pct = (100.0 - used).max(0.0);
            let (zh, en, hrs) = format_depletion_labels(rem_pct / burn_per_sec);
            Some(PaceInfo {
                status: "warning".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(hrs),
                label_zh: zh,
                label_en: en,
            })
        }
    } else {
        let rem_pct = (100.0 - used).max(0.0);
        let (zh, en, hrs) = format_depletion_labels(rem_pct / burn_per_sec);
        Some(PaceInfo {
            status: "warning".into(),
            projected_remaining_percent: None,
            hours_to_empty: Some(hrs),
            label_zh: zh,
            label_en: en,
        })
    }
}

/// Canonical `codexResetHistory` key shared by UI and CLI (`{selector}\0{label}\0{ticks}`).
pub fn reset_history_key(selector: &str, label: &str, duration_ticks: i64) -> String {
    format!("{selector}\0{label}\0{duration_ticks}")
}

pub fn window_duration_ticks(label: &str, duration_seconds: i64) -> i64 {
    let secs = if duration_seconds > 0 {
        duration_seconds
    } else {
        match label {
            "5h" => 5 * 3600,
            "7d" | "1w" => 7 * 86_400,
            "30d" => 30 * 86_400,
            _ => 0,
        }
    };
    secs.saturating_mul(10_000_000)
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
    let pr = entry.get("previousReset")?;
    let remaining_percent = pr.get("remainingPercent")?.as_f64()?;
    let captured_at = parse_ts(pr.get("capturedAt"))?;
    if !(0.0..=100.0).contains(&remaining_percent)
        || parse_ts(entry.get("capturedAt")).is_some_and(|ts| captured_at >= ts)
    {
        return None;
    }
    Some(PreviousResetInfo { remaining_percent, captured_at })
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

            let plan = card.badge.as_deref().unwrap_or("").trim().to_ascii_lowercase();
            let prev_entry = history.get(&key);
            if prev_entry.and_then(|v| parse_ts(v.get("capturedAt"))).is_some_and(|ts| ts >= captured_at) {
                continue;
            }
            let prev_entry = prev_entry
                .filter(|v| v["plan"].as_str().is_none_or(|p| p.eq_ignore_ascii_case(&plan)))
                .filter(|v| {
                    parse_ts(v.get("capturedAt"))
                        .is_some_and(|ts| captured_at - ts <= Duration::seconds(ticks / 10_000_000))
                })
                .cloned();
            let mut next_prev_reset =
                prev_entry.as_ref().and_then(|e| e.get("previousReset")).cloned().or_else(|| {
                    w.previous_reset
                        .as_ref()
                        .filter(|pr| {
                            !history.contains_key(&key)
                                && (0.0..=100.0).contains(&pr.remaining_percent)
                                && pr.captured_at < captured_at
                        })
                        .map(|pr| json!(pr))
                });
            let mut refill = prev_entry
                .as_ref()
                .and_then(|v| v.get("recentRefill"))
                .filter(|v| parse_ts(v.get("at")).is_some_and(|ts| now - ts <= Duration::minutes(5)))
                .cloned();

            if let Some(prev) = &prev_entry {
                if let (Some(prev_resets), Some(prev_rem), Some(prev_cap)) = (
                    parse_ts(prev.get("resetsAt")),
                    prev.get("remainingPercent").and_then(|v| v.as_f64()),
                    parse_ts(prev.get("capturedAt")),
                ) {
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
        .filter_map(|&(account, window, start, at, key, before)| {
            candidates
                .iter()
                .any(|&(other, label, x, y, _, _)| account != other && window == label && start < y && x < at)
                .then(|| (key.clone(), before.clone()))
        })
        .collect();
    for (key, before) in matches {
        history[&key]["previousReset"] = before;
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
            if let Some(rc) = &card.reset_cards {
                if rc.available_count > 0 {
                    if let Some(exp) = rc.next_expiry.filter(|&e| e > now) {
                        let d = fmt_dur_short(exp - now);
                        parts_zh.push(format!("{} 张重置卡 {d} 后到期", rc.available_count));
                        parts_en.push(format!("{} reset card(s) expire in {d}", rc.available_count));
                    } else {
                        parts_zh.push(format!("可用 {} 张重置卡", rc.available_count));
                        parts_en.push(format!("{} reset card(s) available", rc.available_count));
                    }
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
                b.reset_cards
                    .as_ref()
                    .map(|r| r.available_count)
                    .unwrap_or(0)
                    .cmp(&a.reset_cards.as_ref().map(|r| r.available_count).unwrap_or(0))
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
        triggers.sort_by(|a, b| b.0.cmp(&a.0));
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
        let alert = tracker.evaluate(&[c2.clone()], true, true).unwrap();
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
}
