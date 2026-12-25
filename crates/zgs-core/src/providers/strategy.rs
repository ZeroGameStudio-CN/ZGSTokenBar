use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::providers::{PreviousResetInfo, QuotaCard, QuotaWindow};
use crate::scanner::parse_ts;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PaceInfo {
    /// "safe" | "warning" | "exhausted"
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_remaining_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours_to_empty: Option<f64>,
    pub label_zh: String,
    pub label_en: String,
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

/// Compute structured bilingual pace forecast from elapsed cycle burn rate.
pub fn compute_pace_info(w: &QuotaWindow, now: DateTime<Utc>) -> Option<PaceInfo> {
    if w.unlimited {
        return None;
    }
    let used = w.used_percent?;
    let resets_at = w.resets_at?;
    let dur = w.duration_seconds;
    if dur <= 0 || resets_at <= now {
        return None;
    }
    let rem_secs = (resets_at - now).num_seconds() as f64;
    let elapsed_secs = (dur as f64 - rem_secs).max(0.0);
    if used >= 99.5 {
        return Some(PaceInfo {
            status: "exhausted".into(),
            projected_remaining_percent: Some(0.0),
            hours_to_empty: Some(0.0),
            label_zh: "已耗尽 · 等待重置".into(),
            label_en: "Depleted · Waiting for reset".into(),
        });
    }
    if used < 1.0 || elapsed_secs < 300.0 {
        return None;
    }
    let burn_per_sec = used / elapsed_secs;
    let projected_total_used = used + burn_per_sec * rem_secs;
    if projected_total_used < 100.0 {
        let left_at_reset = (100.0 - projected_total_used).clamp(0.0, 99.0);
        Some(PaceInfo {
            status: "safe".into(),
            projected_remaining_percent: Some(left_at_reset),
            hours_to_empty: None,
            label_zh: format!("按均速重置时余 {:.0}%", left_at_reset),
            label_en: format!("~{:.0}% left at reset", left_at_reset),
        })
    } else {
        let rem_pct = (100.0 - used).max(0.0);
        let secs_to_empty = rem_pct / burn_per_sec;
        let hrs = secs_to_empty / 3600.0;
        let (zh, en) = if hrs < 1.0 {
            let m = (secs_to_empty / 60.0).max(1.0);
            (format!("按均速约 {:.0}m 耗尽", m), format!("~{:.0}m to empty", m))
        } else if hrs < 48.0 {
            (format!("按均速约 {:.1}h 耗尽", hrs), format!("~{:.1}h to empty", hrs))
        } else {
            let d = hrs / 24.0;
            (format!("按均速约 {:.1}d 耗尽", d), format!("~{:.1}d to empty", d))
        };
        Some(PaceInfo {
            status: "warning".into(),
            projected_remaining_percent: Some(0.0),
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
    let entry = history.get(&exact).or_else(|| {
        let prefix = format!("{selector}\0{label}\0");
        history
            .iter()
            .find(|(k, _)| k.starts_with(&prefix))
            .map(|(_, v)| v)
    })?;
    let pr = entry.get("previousReset")?;
    Some(PreviousResetInfo {
        remaining_percent: pr.get("remainingPercent")?.as_f64()?,
        captured_at: parse_ts(pr.get("capturedAt"))?,
    })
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

            let prev_entry = history.get(&key).cloned();
            let mut next_prev_reset = prev_entry
                .as_ref()
                .and_then(|e| e.get("previousReset"))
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
                    if rolled_forward && passed_deadline && prev_used >= 1.0 {
                        next_prev_reset = Some(json!({
                            "remainingPercent": (prev_rem * 10.0).round() / 10.0,
                            "capturedAt": prev_cap,
                        }));
                    }
                }
            }

            let mut obj = Map::new();
            obj.insert("remainingPercent".into(), json!((rem * 10.0).round() / 10.0));
            obj.insert("resetsAt".into(), json!(resets_at));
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

        let (state, reason_zh, reason_en) = if card.error.is_some() && card.windows.is_empty() {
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
                            if enabled && highest >= 75 {
                                let rem = (100.0 - used).clamp(0.0, 100.0);
                                let line = if zh {
                                    format!("{} ({}) 已用 {}% · 剩余 {:.0}%", card.label, w.label, highest, rem)
                                } else {
                                    format!("{} ({}) reached {}% used · {:.0}% left", card.label, w.label, highest, rem)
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
                },
            ],
            balance_text: None,
            reset_cards: None,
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
}
