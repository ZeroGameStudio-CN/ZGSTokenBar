use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

/// Global sliding-window duration for true throughput (seconds).
pub const RATE_WINDOW_SECONDS: i64 = 30;
/// History length for real-time sparkline curve (seconds).
pub const SPARKLINE_SECONDS: usize = 60;
/// Active phase grace period for modern reasoning models (seconds).
pub const ACTIVE_PHASE_GRACE_SECONDS: i64 = 120;
/// Minimum clamped duration for a single LLM response sample.
const MIN_RESPONSE_SECS: f64 = 0.5;
/// Maximum plausible duration for a single LLM response sample.
const MAX_RESPONSE_SECS: f64 = 900.0;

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
    /// True contribution to the global 30s sliding window (sum across all sessions == global total).
    pub window_tok_s: f64,
    /// Pure LLM speed of this session's most recent response (tool execution excluded).
    pub last_response_tok_s: Option<f64>,
    pub last_response_at: Option<DateTime<Utc>>,
    pub last_response_tokens: i64,
    pub phase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRateShare {
    pub provider_id: String,
    pub display_name: String,
    pub window_tok_s: f64,
    pub last_response_tok_s: Option<f64>,
    pub share_percent: f64,
    pub generating: usize,
    pub tools: usize,
    pub latest_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveOutputRate {
    pub captured_at: DateTime<Utc>,
    /// Global true sliding-window throughput (tokens / second across RATE_WINDOW_SECONDS).
    /// None when no response overlaps the retention window.
    pub total_tok_s: Option<f64>,
    /// Alias matching existing IPC field (`measuredOutputTokensPerSecond`).
    pub measured_tok_s: f64,
    pub window_seconds: i64,
    pub latest_response_at: Option<DateTime<Utc>>,
    pub generating_count: usize,
    pub tools_count: usize,
    pub active_session_count: usize,
    /// 60 points (oldest -> newest, 1s step) of real-time smoothed throughput for sparkline rendering.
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

/// Compute exact sliding-window throughput, per-provider shares, per-session last-LLM speed,
/// concurrency counts, and 60-second 1s-resolution sparkline history.
pub fn compute_live_rate(
    raw_samples: &[ResponseSample],
    raw_sessions: &[LiveSessionState],
    now: DateTime<Utc>,
) -> LiveOutputRate {
    let window_secs = RATE_WINDOW_SECONDS as f64;
    let window_start = now - Duration::seconds(RATE_WINDOW_SECONDS);
    let spark_cutoff = now - Duration::seconds(SPARKLINE_SECONDS as i64 + 10);
    let retain_cutoff = now - Duration::minutes(10);

    // Deduplicate valid samples by (provider, session, end_ms).
    let mut dedup: BTreeMap<(String, String, i64), ResponseSample> = BTreeMap::new();
    for s in raw_samples {
        if s.output_tokens < 0 || s.end < s.start || s.end < retain_cutoff {
            continue;
        }
        let end = if s.end > now + Duration::seconds(5) {
            continue;
        } else if s.end > now {
            now
        } else {
            s.end
        };
        let raw_dur = (end - s.start).num_milliseconds() as f64 / 1000.0;
        if raw_dur > MAX_RESPONSE_SECS {
            continue;
        }
        let eff_start = if raw_dur < MIN_RESPONSE_SECS {
            end - Duration::milliseconds((MIN_RESPONSE_SECS * 1000.0) as i64)
        } else {
            s.start
        };
        let mut norm = s.clone();
        norm.start = eff_start;
        norm.end = end;
        dedup.insert(
            (norm.provider_id.clone(), norm.session_id.clone(), end.timestamp_millis()),
            norm,
        );
    }
    let samples: Vec<ResponseSample> = dedup.into_values().collect();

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

    // Per-session sliding window contribution & latest pure-LLM response speed.
    struct SessionAcc {
        window_tok_s: f64,
        latest_sample: Option<ResponseSample>,
    }
    let mut per_session: HashMap<(String, String), SessionAcc> = HashMap::new();
    let mut latest_response_at: Option<DateTime<Utc>> = None;

    for sample in &samples {
        let ov = overlap_secs(window_start, now, sample.start, sample.end);
        let contrib = if ov > 0.0 && sample.output_tokens > 0 {
            let dur = sample.duration_secs();
            (sample.output_tokens as f64) * (ov / dur) / window_secs
        } else {
            0.0
        };

        let key = (sample.provider_id.clone(), sample.session_id.clone());
        let acc = per_session.entry(key).or_insert_with(|| SessionAcc {
            window_tok_s: 0.0,
            latest_sample: None,
        });
        acc.window_tok_s += contrib;
        if ov > 0.0 {
            if latest_response_at.is_none_or(|prev| sample.end > prev) {
                latest_response_at = Some(sample.end);
            }
        }
        if sample.output_tokens > 0
            && acc
                .latest_sample
                .as_ref()
                .is_none_or(|prev| sample.end > prev.end)
        {
            acc.latest_sample = Some(sample.clone());
        }
    }

    // Build session views for every session with window activity, recent response, or active phase.
    let mut all_keys: Vec<(String, String)> = per_session
        .keys()
        .chain(sess_map.keys())
        .cloned()
        .collect();
    all_keys.sort();
    all_keys.dedup();

    let mut sessions_out = Vec::new();
    let mut provider_window: HashMap<String, f64> = HashMap::new();
    let mut provider_latest_at: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut provider_latest_speed: HashMap<String, (DateTime<Utc>, f64)> = HashMap::new();

    for key in all_keys {
        let acc = per_session.get(&key);
        let live = sess_map.get(&key);
        let window_tok_s = acc.map(|a| a.window_tok_s).unwrap_or(0.0);
        let latest = acc.and_then(|a| a.latest_sample.as_ref());
        let phase = live
            .filter(|s| s.last_activity >= phase_cutoff)
            .map(|s| s.phase.clone())
            .unwrap_or_else(|| "idle".to_string());

        if window_tok_s > 0.0 {
            *provider_window.entry(key.0.clone()).or_default() += window_tok_s;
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
                last_response_tok_s: latest.map(|s| s.avg_tok_per_sec()),
                last_response_at: latest.map(|s| s.end),
                last_response_tokens: latest.map(|s| s.output_tokens).unwrap_or(0),
                phase,
            });
        }
    }

    sessions_out.sort_by(|a, b| {
        b.window_tok_s
            .total_cmp(&a.window_tok_s)
            .then_with(|| b.last_response_at.cmp(&a.last_response_at))
    });

    let total_measured: f64 = sessions_out.iter().map(|s| s.window_tok_s).sum();
    let has_any_window_activity = latest_response_at.is_some() || total_measured > 0.0;

    // Build per-provider breakdown (sums strictly to total_measured).
    let mut provider_ids: Vec<String> = provider_window
        .keys()
        .chain(provider_gen.keys())
        .chain(provider_tools.keys())
        .cloned()
        .collect();
    provider_ids.sort();
    provider_ids.dedup();

    let mut providers: Vec<ProviderRateShare> = provider_ids
        .into_iter()
        .map(|pid| {
            let w = provider_window.get(&pid).copied().unwrap_or(0.0);
            let share = if total_measured > 0.0 {
                (w / total_measured * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            ProviderRateShare {
                display_name: provider_display_name(&pid).to_string(),
                window_tok_s: w,
                last_response_tok_s: provider_latest_speed.get(&pid).map(|(_, spd)| *spd),
                share_percent: share,
                generating: provider_gen.get(&pid).copied().unwrap_or(0),
                tools: provider_tools.get(&pid).copied().unwrap_or(0),
                latest_at: provider_latest_at.get(&pid).copied(),
                provider_id: pid,
            }
        })
        .collect();
    providers.sort_by(|a, b| {
        b.window_tok_s
            .total_cmp(&a.window_tok_s)
            .then_with(|| provider_order(&a.provider_id).cmp(&provider_order(&b.provider_id)))
    });

    // Build 60-second sparkline (each point is the 5-second moving average centered at that second).
    let spark_samples: Vec<&ResponseSample> = samples
        .iter()
        .filter(|s| s.output_tokens > 0 && s.end >= spark_cutoff)
        .collect();
    let mut sparkline = Vec::with_capacity(SPARKLINE_SECONDS);
    let bucket_span = 5.0;
    for offset in (0..SPARKLINE_SECONDS).rev() {
        let b_end = now - Duration::seconds(offset as i64);
        let b_start = b_end - Duration::seconds(5);
        let mut sum = 0.0;
        for s in &spark_samples {
            let ov = overlap_secs(b_start, b_end, s.start, s.end);
            if ov > 0.0 {
                sum += (s.output_tokens as f64) * (ov / s.duration_secs()) / bucket_span;
            }
        }
        sparkline.push((sum * 10.0).round() / 10.0);
    }

    let active_session_count = sessions_out
        .iter()
        .filter(|s| s.window_tok_s > 0.0 || s.phase != "idle")
        .count();

    LiveOutputRate {
        captured_at: now,
        total_tok_s: if has_any_window_activity {
            Some(total_measured)
        } else {
            None
        },
        measured_tok_s: total_measured,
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

fn overlap_secs(a: DateTime<Utc>, b: DateTime<Utc>, start: DateTime<Utc>, end: DateTime<Utc>) -> f64 {
    let lo = a.max(start);
    let hi = b.min(end);
    if hi <= lo {
        0.0
    } else {
        (hi - lo).num_milliseconds() as f64 / 1000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_overlapping_sessions_do_not_inflate_total_rate() {
        let now = Utc::now();
        // 5 sequential 2-second 200-token bursts spread across 30s = 1000 tokens in 30s = 33.33 tok/s
        // Old broken code summed 100+100+100+100+100 = 500 tok/s!
        let mut samples = Vec::new();
        for i in 0..5 {
            let end = now - Duration::seconds(i * 5 + 1);
            let start = end - Duration::seconds(2);
            samples.push(ResponseSample {
                provider_id: PROVIDER_CODEX.into(),
                session_id: format!("s{i}"),
                turn_id: Some("t1".into()),
                model: Some("gpt-6.3-astra".into()),
                start,
                end,
                output_tokens: 200,
            });
        }
        let rate = compute_live_rate(&samples, &[], now);
        let total = rate.total_tok_s.unwrap();
        assert!((total - 1000.0 / 30.0).abs() < 0.05, "got {total}");
        // Provider sum strictly equals global total
        let p_sum: f64 = rate.providers.iter().map(|p| p.window_tok_s).sum();
        assert!((p_sum - total).abs() < 1e-6);
        // Each session retains its pure 100 tok/s last-response speed
        for s in &rate.sessions {
            assert!((s.last_response_tok_s.unwrap() - 100.0).abs() < 0.1);
            assert!((s.window_tok_s - 200.0 / 30.0).abs() < 0.05);
        }
    }

    #[test]
    fn small_tool_call_does_not_erase_recent_large_response() {
        let now = Utc::now();
        let samples = vec![
            ResponseSample {
                provider_id: PROVIDER_CODEX.into(),
                session_id: "s1".into(),
                turn_id: Some("t1".into()),
                model: Some("gpt-6.3-astra".into()),
                start: now - Duration::seconds(25),
                end: now - Duration::seconds(5),
                output_tokens: 2000,
            },
            ResponseSample {
                provider_id: PROVIDER_CODEX.into(),
                session_id: "s1".into(),
                turn_id: Some("t1".into()),
                model: Some("gpt-6.3-astra".into()),
                start: now - Duration::seconds(4),
                end: now - Duration::seconds(1),
                output_tokens: 45,
            },
        ];
        let rate = compute_live_rate(&samples, &[], now);
        let total = rate.total_tok_s.unwrap();
        // Both responses fall inside the 30s window: (2000 + 45) / 30 = 68.17 tok/s
        assert!((total - 2045.0 / 30.0).abs() < 0.1, "got {total}");
        // Last LLM response speed is still accurately 15.0 tok/s
        assert!((rate.sessions[0].last_response_tok_s.unwrap() - 15.0).abs() < 0.1);
    }

    #[test]
    fn reasoning_model_generating_phase_survives_60s_silence() {
        let now = Utc::now();
        let sessions = vec![LiveSessionState {
            provider_id: PROVIDER_CODEX.into(),
            session_id: "s1".into(),
            turn_id: Some("t1".into()),
            model: Some("gpt-6.3-astra".into()),
            phase: "generating".into(),
            phase_started_at: Some(now - Duration::seconds(45)),
            last_activity: now - Duration::seconds(45),
        }];
        let rate = compute_live_rate(&[], &sessions, now);
        assert_eq!(rate.generating_count, 1);
        assert_eq!(rate.tools_count, 0);
    }
}
