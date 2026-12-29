use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::paths::read_to_string_bounded;
use crate::rate::{
    LIVE_HISTORY_RETENTION_SECONDS, LiveSessionState, ResponseSample, normalize_sample_window,
};
use crate::settings::PROVIDER_GROK;

use super::fs_util::{dir_basename, json_i64, parse_ts, sanitize_title, strip_utf8_bom};
use super::{ConversationTurn, RUNNING_STALE_SECONDS, TurnLlmTracker, non_empty_str};

// ═══════════════════════════════════════════════════════════════════════
// GROK PARSER (FIXED: prefers apiDurationMs over whole-turn elapsed_ms!)
// ═══════════════════════════════════════════════════════════════════════

pub(super) struct GrokSessionCache {
    pub(super) stamp: (u64, u64, u64),
    pub(super) turn: Option<ConversationTurn>,
    pub(super) samples: Vec<ResponseSample>,
    pub(super) live: Option<LiveSessionState>,
}

pub(super) fn grok_dir_stamp_and_latest(dir: &Path) -> ((u64, u64, u64), Option<DateTime<Utc>>) {
    let mut latest: Option<DateTime<Utc>> = None;
    let mut stat_one = |n: &str| -> u64 {
        fs::metadata(dir.join(n))
            .map(|m| {
                let mt = m.modified().ok();
                if let Some(t) = mt {
                    let dt: DateTime<Utc> = t.into();
                    if latest.is_none_or(|p| dt > p) {
                        latest = Some(dt);
                    }
                }
                let nanos = mt
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                m.len() ^ nanos.rotate_left(17)
            })
            .unwrap_or(0)
    };
    let s1 = stat_one("summary.json");
    let s2 = stat_one("usage.json");
    let s3 = stat_one("updates.jsonl");
    ((s1, s2, s3), latest)
}

pub(super) fn parse_grok_dir(
    sid: &str,
    dir: &Path,
    latest_dt: DateTime<Utc>,
    now: DateTime<Utc>,
    prev_phase_hint: Option<(String, DateTime<Utc>, DateTime<Utc>)>,
) -> (Option<ConversationTurn>, Vec<ResponseSample>, Option<LiveSessionState>) {
    let mut title = None;
    let mut project = None;
    let mut model = None;
    let mut effort = None;
    let mut input = 0i64;
    let mut cache_read = 0i64;
    let mut cache_write = 0i64;
    let mut output = 0i64;
    let mut started_at = None;
    let mut ended_at = None;
    let mut usage_turn_number: Option<i64> = None;
    let mut usage_turn_id: Option<String> = None;
    let mut turn_id = "session".to_string();
    let mut samples: Vec<ResponseSample> = Vec::new();
    let mut sample_idx_by_key: HashMap<String, usize> = HashMap::new();

    if let Ok(raw) = read_to_string_bounded(&dir.join("summary.json"), 4 * 1024 * 1024) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            title = v.get("generated_title").and_then(|x| x.as_str()).and_then(sanitize_title);
            project = v.get("info").and_then(|i| i.get("cwd")).and_then(|x| x.as_str()).and_then(dir_basename);
            model = non_empty_str(&v, "current_model_id").map(str::to_string);
            effort = non_empty_str(&v, "reasoning_effort").map(str::to_string);
        }
    }
    if let Ok(raw) = read_to_string_bounded(&dir.join("usage.json"), 16 * 1024 * 1024) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            let target =
                v.get("turns").and_then(|t| t.as_array()).and_then(|a| a.last()).or_else(|| v.get("session"));
            if let Some(node) = target {
                usage_turn_number = json_i64(node, "turnNumber");
                usage_turn_id =
                    non_empty_str(node, "turnId").or_else(|| non_empty_str(node, "id")).map(str::to_string);
                if let Some(n) = usage_turn_number {
                    turn_id = format!("turn-{n}");
                } else if let Some(ref tid) = usage_turn_id {
                    turn_id = tid.clone();
                }
                if let Some(m) = non_empty_str(node, "primaryModelId") {
                    model = Some(m.to_string());
                }
                input = json_i64(node, "inputTokens").unwrap_or(0);
                cache_read = json_i64(node, "cachedReadTokens").unwrap_or(0);
                cache_write = json_i64(node, "cacheCreationTokens").unwrap_or(0);
                output = json_i64(node, "outputTokens").unwrap_or(0);
                started_at = parse_ts(node.get("startedAt"));
                ended_at = parse_ts(node.get("endedAt"));
            }
        }
    }

    let mut last_su: Option<String> = None;
    let mut last_upd_at: Option<DateTime<Utc>> = None;
    let mut stream_phase: Option<String> = None;
    let mut stream_phase_started_at: Option<DateTime<Utc>> = None;
    let mut saw_other_phase_since_prev_start = false;
    let mut completed_seq = 0u64;
    if let Ok(mut f) = File::open(dir.join("updates.jsonl")) {
        if let Ok(len) = f.seek(SeekFrom::End(0)) {
            const GROK_TAIL_BYTES: u64 = 256 * 1024;
            let start_off = len.saturating_sub(GROK_TAIL_BYTES);
            // When `start_off > 0`, read 1 byte before `start_off` so an exact line boundary (`prev == '\n'`)
            // preserves the complete first line instead of discarding it, while still aligning byte-safely
            // across multi-byte UTF-8 cuts!
            let read_from = start_off.saturating_sub(1);
            let max_read = (len - read_from).min(GROK_TAIL_BYTES + 1);
            if f.seek(SeekFrom::Start(read_from)).is_ok() {
                let mut raw_bytes = Vec::new();
                if raw_bytes.try_reserve_exact(max_read as usize).is_ok()
                    && f.take(max_read).read_to_end(&mut raw_bytes).is_ok()
                {
                    let slice = if start_off > 0 {
                        if raw_bytes.first() == Some(&b'\n') {
                            &raw_bytes[1..]
                        } else {
                            let body = raw_bytes.get(1..).unwrap_or(&[]);
                            match body.iter().position(|&b| b == b'\n') {
                                Some(pos) => &body[pos + 1..],
                                None => &[][..],
                            }
                        }
                    } else {
                        &raw_bytes[..]
                    };
                    for raw_line in slice.split(|&b| b == b'\n') {
                        let line = strip_utf8_bom(raw_line);
                        if line.is_empty() {
                            continue;
                        }
                        let Ok(v) = serde_json::from_slice::<Value>(line) else {
                            continue;
                        };
                        let ts = parse_ts(v.get("timestamp"))
                            .or_else(|| v.get("_meta").and_then(|m| parse_ts(m.get("agentTimestampMs"))));
                        let Some(upd) = v.get("params").and_then(|p| p.get("update")) else {
                            continue;
                        };
                        if let Some(su) = upd.get("sessionUpdate").and_then(|x| x.as_str()) {
                            let ev_turn_number = json_i64(upd, "turnNumber");
                            let ev_turn_id_str = non_empty_str(upd, "turnId").map(str::to_string);
                            let explicit_match =
                                usage_turn_number.zip(ev_turn_number).map(|(u, e)| u == e).or_else(|| {
                                    usage_turn_id.as_ref().zip(ev_turn_id_str.as_ref()).map(|(u, e)| u == e)
                                });
                            // A completion ending exactly at the new turn's start belongs to
                            // the prior turn unless an explicit identity disambiguates it.
                            let matches_cur_turn = explicit_match.unwrap_or_else(|| {
                                ts.is_some_and(|t| {
                                    started_at.is_none_or(|st| t > st || (t == st && su != "turn_completed"))
                                        && ended_at.is_none_or(|end| t <= end)
                                }) || (ts.is_none() && started_at.is_none())
                            });
                            if matches_cur_turn
                                && ts.is_none_or(|t| {
                                    t <= now + Duration::seconds(5) && last_upd_at.is_none_or(|p| t >= p)
                                })
                            {
                                last_upd_at = ts.or(last_upd_at);
                                last_su = Some(su.to_string());
                                let next_ph = if su == "turn_completed" {
                                    "completed"
                                } else if matches!(su, "tool_call" | "tool_call_update") {
                                    "tools"
                                } else {
                                    "generating"
                                };
                                if let Some((ref prev_ph, prev_start, _)) = prev_phase_hint {
                                    if next_ph != prev_ph.as_str() && ts.is_none_or(|t| t >= prev_start) {
                                        saw_other_phase_since_prev_start = true;
                                    }
                                }
                                if stream_phase.as_deref() != Some(next_ph) {
                                    stream_phase = Some(next_ph.to_string());
                                    stream_phase_started_at = ts;
                                }
                            }
                            if su == "turn_completed" {
                                completed_seq += 1;
                                if let Some(u) = upd.get("usage") {
                                    let lo = json_i64(u, "outputTokens").unwrap_or(0);
                                    // Prefer strictly positive pure API duration; fall back to elapsed_ms only if missing/zero,
                                    // marking `is_pure_llm_duration` so wall-clock fallbacks never pollute pure-LLM model tables!
                                    let api_ms = u
                                        .get("apiDurationMs")
                                        .and_then(|x| x.as_f64())
                                        .filter(|ms| ms.is_finite() && *ms > 0.0);
                                    let is_pure_llm_duration = api_ms.is_some();
                                    let dur_ms = api_ms.or_else(|| {
                                        upd.get("elapsed_ms")
                                            .and_then(|x| x.as_f64())
                                            .filter(|ms| ms.is_finite() && *ms > 0.0)
                                    });
                                    let ev_model = non_empty_str(upd, "modelId")
                                        .or_else(|| non_empty_str(upd, "model"))
                                        .map(str::to_string)
                                        .or_else(|| model.clone());
                                    // Validate each explicit ID candidate independently so `responseId: null` or `""`
                                    // falls back cleanly to `turnId` / `id` / `turnNumber`.
                                    let explicit_id = non_empty_str(upd, "responseId")
                                        .or_else(|| non_empty_str(upd, "turnId"))
                                        .or_else(|| non_empty_str(upd, "id"))
                                        .or_else(|| non_empty_str(&v, "id"))
                                        .map(str::to_string)
                                        .or_else(|| ev_turn_number.map(|n| format!("turn-{n}")));
                                    if lo > 0 {
                                        if let (Some(end), Some(ms)) = (ts, dur_ms) {
                                            // Validate and normalize raw start/end BEFORE any 500ms expansion!
                                            let raw_start = match Duration::try_milliseconds(ms.round() as i64)
                                                .and_then(|d| end.checked_sub_signed(d))
                                            {
                                                Some(start) => start,
                                                None => continue,
                                            };
                                            if let Some((norm_start, norm_end)) =
                                                normalize_sample_window(raw_start, end, lo, now)
                                            {
                                                // Never stamp an explicitly non-matching turn-less sample with the current turn_id!
                                                let canonical_tid: Option<String> = if matches_cur_turn {
                                                    Some(turn_id.clone())
                                                } else if let Some(n) = ev_turn_number {
                                                    Some(format!("turn-{n}"))
                                                } else {
                                                    ev_turn_id_str
                                                };
                                                let skey = match explicit_id {
                                                    Some(id) => format!("grok-{id}"),
                                                    None => format!(
                                                        "grok-seq{completed_seq}-{}-{lo}",
                                                        norm_end.timestamp_millis()
                                                    ),
                                                };
                                                let sample = ResponseSample {
                                                    provider_id: PROVIDER_GROK.into(),
                                                    session_id: sid.to_string(),
                                                    turn_id: canonical_tid,
                                                    model: ev_model,
                                                    start: norm_start,
                                                    end: norm_end,
                                                    output_tokens: lo,
                                                    sample_key: Some(skey.clone()),
                                                    is_pure_llm_duration,
                                                };
                                                if let Some(&idx) = sample_idx_by_key.get(&skey) {
                                                    let prev = &mut samples[idx];
                                                    if sample.end > prev.end
                                                        || (sample.end == prev.end
                                                            && sample.output_tokens >= prev.output_tokens)
                                                    {
                                                        *prev = sample;
                                                    }
                                                } else {
                                                    sample_idx_by_key.insert(skey, samples.len());
                                                    samples.push(sample);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let obs = last_upd_at.or(ended_at).or(started_at).unwrap_or(latest_dt).min(now);
    let start = started_at.unwrap_or(obs).min(obs);
    let completed = last_su.as_deref() == Some("turn_completed") || (last_su.is_none() && output > 0);
    let stale = !completed && (now - obs).num_seconds() > RUNNING_STALE_SECONDS;
    let within_history = !completed && (now - obs).num_seconds() <= LIVE_HISTORY_RETENTION_SECONDS;
    let elapsed = ((ended_at.unwrap_or(obs) - start).num_milliseconds() as f64 / 1000.0).max(0.0);
    let active_phase = if matches!(last_su.as_deref(), Some("tool_call" | "tool_call_update")) {
        "tools".to_string()
    } else {
        "generating".to_string()
    };
    let phase = if completed {
        "completed".to_string()
    } else if stale {
        "stale".to_string()
    } else {
        active_phase.clone()
    };
    // Preserve stable phase start across continuous streaming chunks, NEVER across an intervening
    // `tools` or `completed` phase transition!
    let reuse_prev = prev_phase_hint
        .as_ref()
        .filter(|(prev_ph, _, _)| prev_ph == &active_phase && !saw_other_phase_since_prev_start);
    let stable_phase_start = match (stream_phase_started_at, reuse_prev) {
        (Some(sp), Some((_, prev_start, _))) => Some(sp.min(*prev_start)),
        (Some(sp), None) => Some(sp),
        (None, Some((_, prev_start, _))) => Some(*prev_start),
        // A usage-only turn has no stream phase to carry into the first real chunk.
        (None, None) => last_su.as_ref().map(|_| start),
    };
    let live = within_history.then(|| LiveSessionState {
        provider_id: PROVIDER_GROK.into(),
        session_id: sid.to_string(),
        turn_id: Some(turn_id.clone()),
        model: model.clone(),
        phase: active_phase,
        phase_started_at: stable_phase_start.map(|at| at.max(start)),
        last_activity: obs,
    });
    let cache_hit =
        if input > 0 && cache_read <= input { Some((cache_read as f64 / input as f64) * 100.0) } else { None };
    let mut turn_llm = TurnLlmTracker::default();
    let mut last_cur_sample: Option<&ResponseSample> = None;
    for s in &samples {
        let in_cur_turn = s.turn_id.as_deref() == Some(turn_id.as_str())
            && s.is_pure_llm_duration
            && normalize_sample_window(s.start, s.end, s.output_tokens, now).is_some();
        if in_cur_turn {
            turn_llm.record(
                s.sample_key.as_deref(),
                s.model.as_deref(),
                effort.as_deref(),
                s.output_tokens,
                s.duration_secs(),
            );
            if last_cur_sample.is_none_or(|p| s.end >= p.end) {
                last_cur_sample = Some(s);
            }
        }
    }
    let (turn_llm_out, turn_llm_secs, turn_model_buckets) = turn_llm.totals();
    let turn = (output > 0 || input > 0 || !completed).then(|| ConversationTurn {
        provider_id: PROVIDER_GROK.into(),
        instance_label: "Grok".into(),
        session_id: sid.to_string(),
        turn_id,
        model,
        effort,
        service_tier: None,
        project_name: project,
        title,
        instance_remaining_percent: None,
        codex_home: None,
        started_at: start,
        observed_at: obs,
        input_tokens: (input > 0).then_some(input),
        cached_input_tokens: (input > 0).then_some(cache_read),
        cache_write_tokens: (cache_write > 0).then_some(cache_write),
        output_tokens: output,
        elapsed_seconds: elapsed,
        completed,
        interrupted: false,
        stale,
        first_token_seconds: None,
        turn_avg_tok_s: if !stale && elapsed >= 0.5 && output > 0 {
            Some(output as f64 / elapsed)
        } else {
            None
        },
        last_response_tok_s: last_cur_sample.map(|s| s.avg_tok_per_sec()),
        window_tok_s: 0.0,
        confirmed_tok_s: 0.0,
        estimated_tok_s: 0.0,
        turn_llm_output_tokens: turn_llm_out,
        turn_llm_duration_secs: turn_llm_secs,
        turn_model_buckets,
        phase,
        cache_hit_percent: cache_hit,
    });
    (turn, samples, live)
}
