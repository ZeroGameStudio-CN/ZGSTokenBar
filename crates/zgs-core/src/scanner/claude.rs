use std::collections::{HashMap, VecDeque};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::rate::{FoldedWindow, LIVE_HISTORY_RETENTION_SECONDS, LiveSessionState, ResponseSample};
use crate::settings::PROVIDER_CLAUDE;

use super::fs_util::{
    claude_usage, dir_basename, extract_claude_user_text, is_claude_tool_result, parse_ts,
    sanitize_title, strip_utf8_bom,
};
use super::{
    ConversationTurn, JsonlCursor, MAX_USAGE_TRACK_ENTRIES, RUNNING_STALE_SECONDS, TurnLlmTracker,
    non_empty_str, record_sample,
};

// ═══════════════════════════════════════════════════════════════════════
// CLAUDE INCREMENTAL PARSER (FIXED: ignores out-of-order queue/attachment ts!)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Default)]
pub(super) struct ClaudeMessage {
    usage: [i64; 4],
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    stop: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

impl ClaudeMessage {
    fn merge_usage(&mut self, incoming: [i64; 4]) {
        for (value, next) in self.usage.iter_mut().zip(incoming) {
            *value = (*value).max(next);
        }
    }
}

pub(super) struct ClaudeFileState {
    session_id: String,
    cursor: JsonlCursor,
    title: Option<String>,
    project_name: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    turn_index: u32,
    anon_seq: u64,
    turn_start: Option<DateTime<Utc>>,
    last_event_at: Option<DateTime<Utc>>,
    last_boundary_ts: Option<DateTime<Utc>>,
    phase_started_at: Option<DateTime<Utc>>,
    last_entry_type: Option<String>,
    pub(super) current_msg_id: Option<String>,
    last_stop_reason: Option<String>,
    turn_ended_by_system: bool,
    turn_duration_ms: Option<f64>,
    pub(super) messages: HashMap<String, ClaudeMessage>,
    message_order: VecDeque<String>,
    folded_turn_usage: [i64; 4],
    /// Aliases `requestId -> canonical msg_key` so streaming chunks that start with `message.id: null`
    /// and later supply a real `message.id` migrate usage & timing cleanly without splitting into 2 calls.
    pub(super) req_to_msg_key: HashMap<String, String>,
    req_alias_order: VecDeque<String>,
    turn_llm: TurnLlmTracker,
    pub(super) samples: Vec<ResponseSample>,
    pub(super) overflow: FoldedWindow,
}

impl ClaudeFileState {
    pub(super) fn new(session_id: String) -> Self {
        Self {
            session_id,
            cursor: JsonlCursor::default(),
            title: None,
            project_name: None,
            model: None,
            effort: None,
            turn_index: 0,
            anon_seq: 0,
            turn_start: None,
            last_event_at: None,
            last_boundary_ts: None,
            phase_started_at: None,
            last_entry_type: None,
            current_msg_id: None,
            last_stop_reason: None,
            turn_ended_by_system: false,
            turn_duration_ms: None,
            messages: HashMap::new(),
            message_order: VecDeque::new(),
            folded_turn_usage: [0; 4],
            req_to_msg_key: HashMap::new(),
            req_alias_order: VecDeque::new(),
            turn_llm: TurnLlmTracker::default(),
            samples: Vec::new(),
            overflow: FoldedWindow::default(),
        }
    }

    fn reset_state(&mut self) {
        let sid = self.session_id.clone();
        *self = Self::new(sid);
    }

    pub(super) fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((mut file, len)) = JsonlCursor::open(path) else { return 0 };
        let stamp = file.metadata().and_then(|m| m.modified()).ok();
        if self.cursor.needs_reset(&mut file, len, stamp) {
            self.reset_state();
        }
        self.cursor.modified = stamp;
        let mut cursor = std::mem::take(&mut self.cursor);
        let scanned = cursor.read(file, len, |line| self.process_line(line, now));
        self.cursor = cursor;
        scanned
    }

    pub(super) fn process_line(&mut self, line: &[u8], now: DateTime<Utc>) {
        let line = strip_utf8_bom(line);
        if line.is_empty() {
            return;
        }
        let Ok(root) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let ev_type = root.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(cwd) = root.get("cwd").and_then(|v| v.as_str()).and_then(dir_basename) {
            self.project_name = Some(cwd);
        }
        if let Some(eff) = root.get("perTurnEffort").or_else(|| root.get("effort")).and_then(|v| v.as_str())
            && !eff.is_empty()
        {
            self.effort = Some(eff.to_string());
        }
        if ev_type == "last-prompt" {
            if let Some(t) = root.get("lastPrompt").and_then(|v| v.as_str()).and_then(sanitize_title) {
                self.title = Some(t);
            }
            return;
        }
        // Ignore out-of-order queue/attachment/hook metadata lines for timing boundaries!
        if matches!(
            ev_type,
            "queue-operation" | "attachment" | "pr-link" | "ai-title" | "custom-title" | "mode"
        ) {
            return;
        }
        let ts = parse_ts(root.get("timestamp")).filter(|&t| t <= now + Duration::minutes(5));
        if let Some(t) = ts
            && self.last_event_at.is_none_or(|p| t > p)
        {
            self.last_event_at = Some(t);
        }

        if ev_type == "user" {
            let is_meta = root.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false);
            if is_meta {
                return;
            }
            let is_tool_result = is_claude_tool_result(&root);
            if !is_tool_result {
                self.turn_index += 1;
                self.turn_start = ts;
                self.turn_duration_ms = None;
                self.messages.clear();
                self.message_order.clear();
                self.folded_turn_usage = [0; 4];
                self.req_to_msg_key.clear();
                self.req_alias_order.clear();
                self.turn_llm.reset();
                if self.title.is_none() {
                    self.title = extract_claude_user_text(&root);
                }
            }
            self.last_entry_type = Some("user".into());
            // Clear previous message's stop_reason so streaming chunks (stop_reason=null) stay `generating`!
            self.current_msg_id = None;
            self.last_stop_reason = None;
            self.turn_ended_by_system = false;
            if let Some(t) = ts {
                self.last_boundary_ts = Some(t);
                self.phase_started_at = Some(t);
            }
        } else if ev_type == "system" {
            let subtype = root.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            if subtype == "turn_duration" {
                if let Some(ms) = root.get("durationMs").and_then(|v| v.as_f64())
                    && ms.is_finite()
                    && ms >= 0.0
                {
                    self.turn_duration_ms = Some(ms);
                }
                self.turn_ended_by_system = true;
            } else if matches!(subtype, "stop_hook_summary" | "api_error") {
                self.turn_ended_by_system = true;
            }
        } else if ev_type == "assistant" {
            let Some(msg) = root.get("message") else { return };
            let key = self.message_key(non_empty_str(msg, "id"), non_empty_str(&root, "requestId"));
            let usage = msg.get("usage").unwrap_or(&Value::Null);
            let counters = claude_usage(usage);

            let is_existing = self.messages.contains_key(&key);
            if !is_existing {
                // Usage and duration have different retention budgets. A folded
                // receipt still owns this output even after the message left the map.
                if let Some(call) = self.turn_llm.folded_receipts.get(&key) {
                    let delta = counters[3].saturating_sub(call.output_tokens);
                    if delta > 0 {
                        self.folded_turn_usage[3] = self.folded_turn_usage[3].saturating_add(delta);
                        let dur = call.duration_secs;
                        self.turn_llm.record(Some(&key), None, None, counters[3], dur);
                        if let Some(s) = self.samples.iter_mut().find(|s| s.sample_key.as_ref() == Some(&key)) {
                            s.output_tokens = counters[3];
                        }
                    }
                    return;
                }
                self.message_order.push_back(key.clone());
                if self.message_order.len() > MAX_USAGE_TRACK_ENTRIES
                    && let Some(old) = self.message_order.pop_front().and_then(|k| self.messages.remove(&k))
                {
                    for (total, value) in self.folded_turn_usage.iter_mut().zip(old.usage) {
                        *total = total.saturating_add(value);
                    }
                }
            }
            let entry = self.messages.entry(key.clone()).or_default();
            let already_done = entry.stop.is_some();
            entry.merge_usage(counters);
            if !already_done {
                if !is_existing {
                    self.turn_ended_by_system = false;
                }
                if let Some(t) = ts {
                    if entry.end.is_none() {
                        entry.start = self.last_boundary_ts.filter(|&b| b <= t);
                    }
                    entry.end = Some(entry.end.map_or(t, |prev| prev.max(t)));
                    self.last_boundary_ts = entry.end;
                }
                entry.stop = non_empty_str(msg, "stop_reason").map(str::to_string);
                if let Some(m) = non_empty_str(msg, "model") {
                    self.model = Some(m.to_string());
                }
                entry.model.clone_from(&self.model);
                entry.effort.clone_from(&self.effort);
                self.last_entry_type = Some("assistant".into());
                self.current_msg_id = Some(key.clone());
                self.last_stop_reason.clone_from(&entry.stop);
                if entry.stop.as_deref() == Some("tool_use") {
                    self.phase_started_at = entry.end;
                }
            }
            // A late usage-only block updates its own sample. It must not move
            // the finish line or restore a prior message's phase/model.
            if entry.stop.is_some()
                && entry.usage[3] > 0
                && let (Some(start), Some(end)) = (entry.start, entry.end)
            {
                let (output, model, effort) = (entry.usage[3], entry.model.clone(), entry.effort.clone());
                self.upsert_sample(key, start, end, output, model, effort, now);
            }
        }
    }

    fn message_key(&mut self, mid: Option<&str>, rid: Option<&str>) -> String {
        let Some(rid) = rid else {
            return mid.map(str::to_owned).unwrap_or_else(|| {
                self.anon_seq += 1;
                format!("anon-{}-{}", self.turn_index, self.anon_seq)
            });
        };
        let prior = self.req_to_msg_key.get(rid).cloned();
        let key = mid.or(prior.as_deref()).unwrap_or(rid).to_string();
        if let Some(old) = prior {
            if old == key {
                return key;
            }
            self.migrate_claude_key(&old, &key);
        } else {
            self.req_alias_order.push_back(rid.to_string());
            if self.req_alias_order.len() > MAX_USAGE_TRACK_ENTRIES
                && let Some(old) = self.req_alias_order.pop_front()
            {
                self.req_to_msg_key.remove(&old);
            }
        }
        self.req_to_msg_key.insert(rid.to_string(), key.clone());
        key
    }

    fn migrate_claude_key(&mut self, old_key: &str, new_key: &str) {
        if let Some(old) = self.messages.remove(old_key) {
            self.message_order.retain(|k| k != old_key);
            if let Some(entry) = self.messages.get_mut(new_key) {
                entry.merge_usage(old.usage);
                entry.start = entry.start.into_iter().chain(old.start).min();
                entry.end = entry.end.max(old.end);
                entry.stop = entry.stop.take().or(old.stop);
                entry.model = entry.model.take().or(old.model);
                entry.effort = entry.effort.take().or(old.effort);
            } else {
                self.messages.insert(new_key.to_string(), old);
                self.message_order.push_back(new_key.to_string());
            }
        }
        for s in &mut self.samples {
            if s.sample_key.as_deref() == Some(old_key) {
                s.sample_key = Some(new_key.to_string());
            }
        }
        self.turn_llm.rename_key(old_key, new_key);
        if self.current_msg_id.as_deref() == Some(old_key) {
            self.current_msg_id = Some(new_key.to_string());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upsert_sample(
        &mut self,
        msg_key: String,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        output: i64,
        model: Option<String>,
        effort: Option<String>,
        now: DateTime<Utc>,
    ) {
        record_sample(
            &mut self.samples,
            &mut self.overflow,
            &mut self.turn_llm,
            ResponseSample {
                provider_id: PROVIDER_CLAUDE.into(),
                session_id: self.session_id.clone(),
                turn_id: Some(format!("turn-{}", self.turn_index)),
                model,
                start,
                end,
                output_tokens: output,
                sample_key: Some(msg_key),
                is_pure_llm_duration: true,
            },
            effort.as_deref(),
            now,
        );
    }

    pub(super) fn is_completed(&self) -> bool {
        self.turn_ended_by_system
            || (self.last_entry_type.as_deref() == Some("assistant")
                && matches!(
                    self.last_stop_reason.as_deref(),
                    Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal")
                ))
    }

    pub(super) fn active_phase(&self) -> String {
        if self.is_completed() {
            "completed".into()
        } else if self.last_entry_type.as_deref() == Some("assistant")
            && self.last_stop_reason.as_deref() == Some("tool_use")
        {
            "tools".into()
        } else {
            "generating".into()
        }
    }

    pub(super) fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
        if self.is_completed() {
            return None;
        }
        let obs = self.last_event_at?;
        if (now - obs).num_seconds() > LIVE_HISTORY_RETENTION_SECONDS {
            return None;
        }
        Some(LiveSessionState {
            provider_id: PROVIDER_CLAUDE.into(),
            session_id: self.session_id.clone(),
            turn_id: Some(format!("turn-{}", self.turn_index)),
            model: self.model.clone(),
            phase: self.active_phase(),
            phase_started_at: self.phase_started_at.or(Some(obs)),
            last_activity: obs,
        })
    }

    pub(super) fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
        let obs = self.last_event_at?;
        let start = self.turn_start.unwrap_or(obs).min(obs);
        let mut totals = self.folded_turn_usage;
        for msg in self.messages.values() {
            for (total, value) in totals.iter_mut().zip(msg.usage) {
                *total = total.saturating_add(value);
            }
        }
        let [raw_in, cc, cr, out] = totals;
        let total_in = raw_in.saturating_add(cc).saturating_add(cr);
        let completed = self.is_completed();
        let stale = !completed && (now - obs).num_seconds() > RUNNING_STALE_SECONDS;
        let elapsed = self
            .turn_duration_ms
            .map(|ms| ms / 1000.0)
            .unwrap_or_else(|| ((obs - start).num_milliseconds() as f64 / 1000.0).max(0.0));
        let turn_avg = if !stale && elapsed >= 0.5 && out > 0 { Some(out as f64 / elapsed) } else { None };
        let cache_hit =
            if total_in > 0 && cr <= total_in { Some((cr as f64 / total_in as f64) * 100.0) } else { None };
        let phase = if completed {
            "completed".into()
        } else if stale {
            "stale".into()
        } else {
            self.active_phase()
        };
        let cur_tid = format!("turn-{}", self.turn_index);
        let (turn_llm_out, turn_llm_secs, turn_model_buckets) = self.turn_llm.totals();
        let last_sample = self.samples.iter().rev().find(|s| s.turn_id.as_deref() == Some(cur_tid.as_str()));
        Some(ConversationTurn {
            provider_id: PROVIDER_CLAUDE.into(),
            instance_label: "Claude".into(),
            session_id: self.session_id.clone(),
            turn_id: cur_tid,
            model: self.model.clone(),
            effort: self.effort.clone(),
            service_tier: None,
            project_name: self.project_name.clone(),
            title: self.title.clone(),
            instance_remaining_percent: None,
            codex_home: None,
            started_at: start,
            observed_at: obs,
            input_tokens: (total_in > 0).then_some(total_in),
            cached_input_tokens: (total_in > 0).then_some(cr),
            cache_write_tokens: (cc > 0).then_some(cc),
            output_tokens: out,
            elapsed_seconds: elapsed,
            completed,
            interrupted: false,
            stale,
            first_token_seconds: None,
            turn_avg_tok_s: turn_avg,
            last_response_tok_s: last_sample.map(|s| s.avg_tok_per_sec()),
            window_tok_s: 0.0,
            confirmed_tok_s: 0.0,
            estimated_tok_s: 0.0,
            turn_llm_output_tokens: turn_llm_out,
            turn_llm_duration_secs: turn_llm_secs,
            turn_model_buckets,
            phase,
            cache_hit_percent: cache_hit,
        })
    }
}
