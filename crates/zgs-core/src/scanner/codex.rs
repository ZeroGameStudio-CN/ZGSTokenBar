use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::rate::{
    FoldedWindow, LIVE_HISTORY_RETENTION_SECONDS, LiveSessionState, ResponseSample,
    normalize_sample_window,
};
use crate::settings::PROVIDER_CODEX;

use super::fs_util::{
    CodexGiantPrefix, contains_bytes, dir_basename, extract_codex_user_text, json_i64,
    normalize_tier, parse_codex_giant_prefix, parse_ts, sanitize_title, strip_utf8_bom,
};
use super::{
    BOOTSTRAP_TAIL_BYTES, ConversationTurn, CursorInput, JsonlCursor, MAX_LINE_BYTES,
    MAX_SEEN_RESPONSE_IDS, MAX_USAGE_TRACK_ENTRIES, RUNNING_STALE_SECONDS, TurnLlmTracker,
    non_empty_str, record_sample,
};

// ═══════════════════════════════════════════════════════════════════════
// CODEX INCREMENTAL PARSER (FIXED: uses token_usage_record + accurate phases!)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(super) struct CodexAppliedResponse {
    out: i64,
    inp: i64,
    cached: i64,
    cw: i64,
    start: Option<DateTime<Utc>>,
    end: DateTime<Utc>,
    model: Option<String>,
    effort: Option<String>,
    has_sample: bool,
}

pub(super) struct CodexFileState {
    session_id: String,
    pub(super) codex_home: PathBuf,
    pub(super) instance_label: String,
    pub(super) cursor: JsonlCursor,
    pub(super) project_name: Option<String>,
    title: Option<String>,
    service_tier: Option<String>,
    turn_id: Option<String>,
    turn_seq: u64,
    pub(super) model: Option<String>,
    effort: Option<String>,
    started_at: Option<DateTime<Utc>>,
    observed_at: Option<DateTime<Utc>>,
    pub(super) ended_at: Option<DateTime<Utc>>,
    interrupted: bool,
    first_token_secs: Option<f64>,
    turn_input: i64,
    turn_cached: i64,
    turn_cache_write: i64,
    pub(super) turn_output: i64,
    prev_total_tokens: Option<i64>,
    prev_output_tokens: Option<i64>,
    prev_input_tokens: Option<i64>,
    prev_cached_tokens: Option<i64>,
    /// True once `token_usage_record` is seen in this session so subsequent `token_count`
    /// emitted AFTER tool execution never overwrites exact LLM end timing or inverts phase!
    saw_usage_record: bool,
    /// Start of the current in-flight LLM API call (set on task_started / user_message / *_output).
    pub(super) llm_call_start: Option<DateTime<Utc>>,
    /// True when `llm_call_start` was inferred from a mid-call `response_item` rather than an authoritative boundary.
    llm_call_start_inferred: bool,
    /// True when `phase_started_at` was set from the same mid-call inference and should be tightened by exact `started_at_ms`.
    phase_started_inferred: bool,
    /// Earliest LLM item start (`Reasoning`/`AgentMessage`) observed for the current in-flight call.
    first_item_start: Option<DateTime<Utc>>,
    /// Active blocking tool call IDs waiting for their `*_output` before the next LLM call starts.
    pub(super) pending_tool_calls: HashSet<String>,
    /// True only after a response finishes with pending tool calls (prevents sibling reasoning/message
    /// items inside the SAME response from prematurely wiping `pending_tool_calls`).
    awaiting_tool_outputs: bool,
    /// Most recently completed `response_id` in the current turn.
    last_completed_response_id: Option<String>,
    /// Bounded usage & original attribution per `response_id` in the current turn (for idempotent replay dedup).
    pub(super) applied_response_usage: HashMap<String, CodexAppliedResponse>,
    applied_response_order: VecDeque<String>,
    /// Bounded recent `response_id` set across turns so cross-turn late replays never corrupt state.
    pub(super) seen_response_ids: HashSet<String>,
    seen_response_order: VecDeque<String>,
    /// Bounded per-turn pure-LLM call tracker (per model & effort).
    turn_llm: TurnLlmTracker,
    pub(super) phase: String,
    phase_started_at: Option<DateTime<Utc>>,
    pub(super) last_activity: DateTime<Utc>,
    pub(super) samples: Vec<ResponseSample>,
    pub(super) overflow: FoldedWindow,
}

impl CodexFileState {
    pub(super) fn new(session_id: String, codex_home: PathBuf, instance_label: String) -> Self {
        Self {
            session_id,
            codex_home,
            instance_label,
            cursor: JsonlCursor::default(),
            project_name: None,
            title: None,
            service_tier: None,
            turn_id: None,
            turn_seq: 0,
            model: None,
            effort: None,
            started_at: None,
            observed_at: None,
            ended_at: None,
            interrupted: false,
            first_token_secs: None,
            turn_input: 0,
            turn_cached: 0,
            turn_cache_write: 0,
            turn_output: 0,
            prev_total_tokens: None,
            prev_output_tokens: None,
            prev_input_tokens: None,
            prev_cached_tokens: None,
            saw_usage_record: false,
            llm_call_start: None,
            llm_call_start_inferred: false,
            phase_started_inferred: false,
            first_item_start: None,
            pending_tool_calls: HashSet::new(),
            awaiting_tool_outputs: false,
            last_completed_response_id: None,
            applied_response_usage: HashMap::new(),
            applied_response_order: VecDeque::new(),
            seen_response_ids: HashSet::new(),
            seen_response_order: VecDeque::new(),
            turn_llm: TurnLlmTracker::default(),
            phase: "idle".into(),
            phase_started_at: None,
            last_activity: DateTime::<Utc>::MIN_UTC,
            samples: Vec::new(),
            overflow: FoldedWindow::default(),
        }
    }

    fn reset_state(&mut self) {
        let sid = self.session_id.clone();
        let home = self.codex_home.clone();
        let label = self.instance_label.clone();
        *self = Self::new(sid, home, label);
    }

    fn remember_response_id(&mut self, id: &str) {
        if self.seen_response_ids.insert(id.to_string()) {
            self.seen_response_order.push_back(id.to_string());
            while self.seen_response_ids.len() > MAX_SEEN_RESPONSE_IDS {
                if let Some(old) = self.seen_response_order.pop_front() {
                    self.seen_response_ids.remove(&old);
                } else {
                    break;
                }
            }
        }
    }

    pub(super) fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((mut file, len)) = JsonlCursor::open(path) else { return 0 };
        let stamp = file.metadata().and_then(|m| m.modified()).ok();
        if len < self.cursor.offset || (len == self.cursor.offset && self.cursor.modified != stamp) {
            self.reset_state();
        }
        self.cursor.modified = stamp;
        if !self.cursor.full_history && self.cursor.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            // Read head 16 KiB for session_meta cwd/title before jumping to tail.
            let _ = file.seek(SeekFrom::Start(0));
            let mut head = [0u8; 16384];
            if let Ok(n) = file.read(&mut head) {
                for line in head[..n].split(|&b| b == b'\n') {
                    self.process_meta_only(line);
                }
            }
        }
        let mut cursor = std::mem::take(&mut self.cursor);
        let scanned = cursor.read_events(file, len, MAX_LINE_BYTES, |ev| match ev {
            CursorInput::Line(line) => {
                self.process_line(line, now);
                false
            }
            CursorInput::GiantPrefix(prefix) => self.try_handle_giant_prefix(prefix, now),
        });
        self.cursor = cursor;
        scanned
    }

    fn apply_response_item_output(&mut self, at: DateTime<Utc>, call_id: Option<&str>) {
        let removed_pending = call_id.is_some_and(|cid| self.pending_tool_calls.remove(cid));
        self.last_activity = self.last_activity.max(at);
        // Only transition to `generating` once ALL parallel blocking tool calls have returned,
        // and never overwrite an already-started next LLM call on a late/untracked async output.
        let waiting_for_tools = self.phase == "tools"
            || removed_pending
            || (self.llm_call_start.is_none()
                && self.phase != "completed"
                && self.phase != "interrupted");
        if waiting_for_tools && self.pending_tool_calls.is_empty() && self.first_item_start.is_none() {
            self.awaiting_tool_outputs = false;
            self.llm_call_start = Some(at);
            self.llm_call_start_inferred = false;
            self.phase_started_inferred = false;
            self.phase = "generating".into();
            self.phase_started_at = Some(at);
        }
    }

    fn apply_response_item_assistant(&mut self, at: DateTime<Utc>) {
        if self.awaiting_tool_outputs {
            // Only clear stale pending tool calls when we were already waiting on tools from
            // a PRIOR response — sibling reasoning/message items inside the SAME response must
            // preserve registered parallel tool calls!
            self.pending_tool_calls.clear();
            self.awaiting_tool_outputs = false;
        }
        if self.llm_call_start.is_none() {
            if let Some(fis) = self.first_item_start {
                self.llm_call_start = Some(fis);
                self.llm_call_start_inferred = false;
            } else {
                self.llm_call_start = Some(at);
                self.llm_call_start_inferred = true;
            }
        }
        if self.phase != "generating" {
            self.phase = "generating".into();
            self.phase_started_at = self.llm_call_start.or(Some(at));
            self.phase_started_inferred = self.llm_call_start_inferred;
        }
        self.last_activity = self.last_activity.max(at);
    }

    /// Inspect the first >=64 KiB of an oversized Codex JSONL line (e.g., 3.2 MiB base64
    /// `custom_tool_call_output` screenshot) so its header/type/call_id can be applied and
    /// the remaining megabytes discarded without allocating a multi-MiB buffer.
    fn try_handle_giant_prefix(&mut self, prefix: &[u8], now: DateTime<Utc>) -> bool {
        let Some(parsed) = parse_codex_giant_prefix(prefix, !self.pending_tool_calls.is_empty()) else {
            return false;
        };
        match parsed {
            CodexGiantPrefix::Irrelevant => true,
            CodexGiantPrefix::ResponseOutput { at, call_id } => {
                if at <= now + Duration::minutes(5) {
                    self.apply_response_item_output(at, call_id.as_deref());
                }
                true
            }
            CodexGiantPrefix::ResponseAssistant { at } => {
                if at <= now + Duration::minutes(5) {
                    self.apply_response_item_assistant(at);
                }
                true
            }
        }
    }

    fn process_meta_only(&mut self, line: &[u8]) {
        let line = strip_utf8_bom(line);
        if !contains_bytes(line, b"\"session_meta\"") && !contains_bytes(line, b"\"user_message\"") {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let payload = v.get("payload").unwrap_or(&v);
        if v.get("type").and_then(|x| x.as_str()) == Some("session_meta") {
            if let Some(cwd) = payload.get("cwd").and_then(|x| x.as_str()) {
                self.project_name = dir_basename(cwd);
            }
        }
    }

    pub(crate) fn process_line(&mut self, line: &[u8], now: DateTime<Utc>) {
        let line = strip_utf8_bom(line);
        if line.is_empty() {
            return;
        }
        // Fast UTF-8 byte filter — NOW INCLUDES `token_usage_record`!
        if !contains_bytes(line, b"\"token_usage_record\"")
            && !contains_bytes(line, b"\"event_msg\"")
            && !contains_bytes(line, b"\"turn_context\"")
            && !contains_bytes(line, b"\"session_meta\"")
            && !contains_bytes(line, b"\"response_item\"")
        {
            return;
        }
        let Ok(root) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(at) = parse_ts(root.get("timestamp")) else {
            return;
        };
        if at > now + Duration::minutes(5) {
            return;
        }
        let rtype = root.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = root.get("payload").unwrap_or(&root);

        // 1) Modern Codex exact LLM completion event (`token_usage_record`)!
        // Written immediately when the LLM response finishes — BEFORE tool execution starts!
        if rtype == "token_usage_record" {
            self.saw_usage_record = true;
            let sample_key = non_empty_str(payload, "response_id").map(str::to_string);

            // Handle already-known response_ids BEFORE mutating self.model, llm_call_start, or phase!
            if let Some(ref rid) = sample_key {
                if self.applied_response_usage.contains_key(rid) {
                    if let Some(usage) = payload.get("usage") {
                        let out = json_i64(usage, "output_tokens").unwrap_or(0);
                        let inp = json_i64(usage, "input_tokens").unwrap_or(0);
                        let cached = json_i64(usage, "cached_input_tokens").unwrap_or(0);
                        let cw = json_i64(usage, "cache_write_input_tokens").unwrap_or(0);
                        // Freeze response end once blocking tool execution has started (or a next call started).
                        let is_immediate_open_tail = self.last_completed_response_id.as_deref()
                            == Some(rid.as_str())
                            && self.llm_call_start.is_none()
                            && !self.awaiting_tool_outputs
                            && self.phase != "tools"
                            && self.pending_tool_calls.is_empty();
                        let (d_out, d_in, d_cached, d_cw, update_sample_info) = {
                            let Some(prev) = self.applied_response_usage.get_mut(rid) else {
                                return;
                            };
                            let new_out = prev.out.max(out);
                            let new_in = prev.inp.max(inp);
                            let new_cached = prev.cached.max(cached);
                            let new_cw = prev.cw.max(cw);
                            let deltas = (
                                new_out - prev.out,
                                new_in - prev.inp,
                                new_cached - prev.cached,
                                new_cw - prev.cw,
                            );
                            prev.out = new_out;
                            prev.inp = new_in;
                            prev.cached = new_cached;
                            prev.cw = new_cw;
                            if deltas.0 > 0 && is_immediate_open_tail {
                                if prev.start.is_some_and(|st| {
                                    normalize_sample_window(st, at.max(prev.end), new_out, now).is_some()
                                }) {
                                    prev.end = prev.end.max(at);
                                }
                            }
                            let had_sample = prev.has_sample;
                            let info = (deltas.0 > 0).then(|| {
                                (
                                    prev.start,
                                    prev.end,
                                    new_out,
                                    prev.model.clone(),
                                    prev.effort.clone(),
                                    had_sample,
                                )
                            });
                            (deltas.0, deltas.1, deltas.2, deltas.3, info)
                        };
                        self.turn_output = self.turn_output.saturating_add(d_out);
                        self.turn_input = self.turn_input.saturating_add(d_in);
                        self.turn_cached = self.turn_cached.saturating_add(d_cached);
                        self.turn_cache_write = self.turn_cache_write.saturating_add(d_cw);

                        if let Some((
                            Some(orig_start),
                            orig_end,
                            new_out,
                            orig_model,
                            orig_effort,
                            had_sample,
                        )) = update_sample_info
                        {
                            if let Some((norm_start, norm_end)) =
                                normalize_sample_window(orig_start, orig_end, new_out, now)
                            {
                                if !had_sample {
                                    // Initial record had 0 output_tokens; materialize the sample now!
                                    self.push_sample(
                                        orig_start,
                                        orig_end,
                                        new_out,
                                        orig_model,
                                        orig_effort,
                                        Some(rid.clone()),
                                        now,
                                    );
                                    if let Some(prev) = self.applied_response_usage.get_mut(rid) {
                                        prev.has_sample = true;
                                    }
                                } else {
                                    let dur = ((norm_end - norm_start).num_milliseconds() as f64 / 1000.0)
                                        .clamp(0.5, 900.0);
                                    if let Some(existing) = self
                                        .samples
                                        .iter_mut()
                                        .find(|s| s.sample_key.as_deref() == Some(rid.as_str()))
                                    {
                                        existing.start = norm_start;
                                        existing.end = norm_end;
                                        existing.output_tokens = existing.output_tokens.max(new_out);
                                    }
                                    self.turn_llm.record(
                                        Some(rid.as_str()),
                                        orig_model.as_deref(),
                                        orig_effort.as_deref(),
                                        new_out,
                                        dur,
                                    );
                                }
                            }
                        }
                    }
                    // Never disturb an already-started next LLM call or current model/effort on replay!
                    return;
                }
                if self.seen_response_ids.contains(rid) || self.turn_llm.has_key(rid) {
                    // Late cross-turn or already-folded replay of a known response_id: ignore completely.
                    return;
                }
            }

            let rec_model = non_empty_str(payload, "model").map(str::to_string);
            if let Some(ref m) = rec_model {
                self.model = Some(m.clone());
            }
            let call_model = rec_model.or_else(|| self.model.clone());
            let call_effort = self.effort.clone();
            let effective_call_start = self.llm_call_start.or(self.first_item_start);

            if self.turn_id.is_none() {
                if let Some(tid) = non_empty_str(payload, "turn_id") {
                    self.turn_id = Some(tid.to_string());
                } else {
                    self.turn_id = Some("bootstrap-turn".to_string());
                }
                self.started_at = Some(effective_call_start.unwrap_or(at));
            } else if let Some(cs) = effective_call_start {
                if self.started_at.is_some_and(|s| cs < s) {
                    self.started_at = Some(cs);
                }
            }

            if let Some(usage) = payload.get("usage") {
                let out = json_i64(usage, "output_tokens").unwrap_or(0);
                let inp = json_i64(usage, "input_tokens").unwrap_or(0);
                let cached = json_i64(usage, "cached_input_tokens").unwrap_or(0);
                let cw = json_i64(usage, "cache_write_input_tokens").unwrap_or(0);

                let created_sample = if out > 0 {
                    if let Some(start) = effective_call_start {
                        self.push_sample(
                            start,
                            at,
                            out,
                            call_model.clone(),
                            call_effort.clone(),
                            sample_key.clone(),
                            now,
                        )
                    } else {
                        false
                    }
                } else {
                    false
                };

                if let Some(ref rid) = sample_key {
                    self.applied_response_usage.insert(
                        rid.clone(),
                        CodexAppliedResponse {
                            out,
                            inp,
                            cached,
                            cw,
                            start: effective_call_start,
                            end: at,
                            model: call_model.clone(),
                            effort: call_effort.clone(),
                            has_sample: created_sample,
                        },
                    );
                    self.applied_response_order.push_back(rid.clone());
                    while self.applied_response_usage.len() > MAX_USAGE_TRACK_ENTRIES {
                        if let Some(old_k) = self.applied_response_order.pop_front() {
                            self.applied_response_usage.remove(&old_k);
                        } else {
                            break;
                        }
                    }
                    self.remember_response_id(rid);
                }
                self.last_completed_response_id = sample_key.clone();

                self.turn_output = self.turn_output.saturating_add(out);
                self.turn_input = self.turn_input.saturating_add(inp);
                self.turn_cached = self.turn_cached.saturating_add(cached);
                self.turn_cache_write = self.turn_cache_write.saturating_add(cw);

                self.observed_at = Some(self.observed_at.map_or(at, |p| p.max(at)));
                self.last_activity = self.last_activity.max(at);
                // LLM just finished streaming; if it emitted tool calls we are now waiting for tools!
                self.llm_call_start = None;
                self.llm_call_start_inferred = false;
                self.phase_started_inferred = false;
                self.first_item_start = None;
                self.awaiting_tool_outputs = !self.pending_tool_calls.is_empty();
                if self.phase == "generating" {
                    self.phase = "tools".into();
                    self.phase_started_at = Some(at);
                }
            }
            return;
        }

        if rtype == "session_meta" || rtype == "turn_context" {
            if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
                if let Some(name) = dir_basename(cwd) {
                    self.project_name = Some(name);
                }
            }
            if rtype == "turn_context" {
                if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                    self.model = Some(m.to_string());
                }
                if let Some(e) = payload.get("effort").and_then(|v| v.as_str()) {
                    self.effort = Some(e.to_string());
                }
                if let Some(st) = payload.get("service_tier").and_then(|v| v.as_str()) {
                    self.service_tier = normalize_tier(st);
                }
            }
            return;
        }

        if rtype == "response_item" {
            let kind = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let call_id =
                payload.get("call_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
            if kind.ends_with("_output") {
                self.apply_response_item_output(at, call_id);
            } else if kind == "message" && matches!(role, "user" | "developer") {
                if self.title.is_none() && role == "user" {
                    self.title = extract_codex_user_text(payload);
                }
                self.pending_tool_calls.clear();
                self.awaiting_tool_outputs = false;
                self.llm_call_start = Some(at);
                self.llm_call_start_inferred = false;
                self.phase_started_inferred = false;
                self.first_item_start = None;
                self.phase = "generating".into();
                self.phase_started_at = Some(at);
                self.last_activity = self.last_activity.max(at);
            } else if kind.ends_with("_call") {
                if self.awaiting_tool_outputs {
                    // A brand-new LLM response started emitting calls before an old output arrived.
                    self.pending_tool_calls.clear();
                    self.awaiting_tool_outputs = false;
                }
                if let Some(cid) = call_id {
                    self.pending_tool_calls.insert(cid.to_string());
                }
                if self.llm_call_start.is_none() {
                    if let Some(fis) = self.first_item_start {
                        self.llm_call_start = Some(fis);
                        self.llm_call_start_inferred = false;
                    } else {
                        self.llm_call_start = Some(at);
                        self.llm_call_start_inferred = true;
                    }
                }
                if self.phase != "generating" {
                    self.phase = "generating".into();
                    self.phase_started_at = self.llm_call_start.or(Some(at));
                    self.phase_started_inferred = self.llm_call_start_inferred;
                }
                self.last_activity = self.last_activity.max(at);
            } else if kind == "reasoning" || (kind == "message" && role == "assistant") {
                self.apply_response_item_assistant(at);
            }
            return;
        }

        if rtype != "event_msg" {
            return;
        }
        let ev_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ev_type {
            "thread_settings_applied" => {
                if let Some(st) =
                    payload.get("thread_settings").and_then(|s| s.get("service_tier")).and_then(|v| v.as_str())
                {
                    self.service_tier = normalize_tier(st);
                }
            }
            "item_completed" => {
                self.last_activity = self.last_activity.max(at);
                let item_type =
                    payload.get("item").and_then(|i| i.get("type")).and_then(|v| v.as_str()).unwrap_or("");
                if matches!(item_type, "Reasoning" | "AgentMessage") {
                    if self.awaiting_tool_outputs {
                        self.pending_tool_calls.clear();
                        self.awaiting_tool_outputs = false;
                    }
                    if let Some(started) = parse_ts(payload.get("started_at_ms"))
                        .filter(|&s| s <= at && (at - s).num_seconds() <= 900)
                    {
                        self.first_item_start = Some(match self.first_item_start {
                            Some(prev) => prev.min(started),
                            None => started,
                        });
                        if self.llm_call_start.is_none() || self.llm_call_start_inferred {
                            self.llm_call_start = Some(started);
                            self.llm_call_start_inferred = false;
                        }
                        if self.phase_started_inferred {
                            self.phase_started_at = Some(started);
                            self.phase_started_inferred = false;
                        }
                    }
                    if self.phase != "generating" {
                        self.phase = "generating".into();
                        self.phase_started_at = self.llm_call_start.or(self.first_item_start).or(Some(at));
                        self.phase_started_inferred = self.llm_call_start_inferred;
                    }
                }
            }
            "user_message" => {
                if self.title.is_none() {
                    self.title = payload
                        .get("message")
                        .or_else(|| payload.get("text"))
                        .and_then(|v| v.as_str())
                        .and_then(sanitize_title);
                }
                self.pending_tool_calls.clear();
                self.awaiting_tool_outputs = false;
                self.llm_call_start = Some(at);
                self.llm_call_start_inferred = false;
                self.phase_started_inferred = false;
                self.first_item_start = None;
                self.phase = "generating".into();
                self.phase_started_at = Some(at);
                self.last_activity = self.last_activity.max(at);
            }
            "task_started" => {
                self.turn_seq += 1;
                let tid = non_empty_str(payload, "turn_id")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("turn-{}", self.turn_seq));
                let start = parse_ts(payload.get("started_at")).filter(|&s| s <= at).unwrap_or(at);
                self.turn_id = Some(tid);
                self.started_at = Some(start);
                self.observed_at = Some(at);
                self.ended_at = None;
                self.interrupted = false;
                self.first_token_secs = None;
                self.turn_input = 0;
                self.turn_cached = 0;
                self.turn_cache_write = 0;
                self.turn_output = 0;
                self.applied_response_usage.clear();
                self.applied_response_order.clear();
                self.last_completed_response_id = None;
                self.turn_llm.reset();
                self.pending_tool_calls.clear();
                self.awaiting_tool_outputs = false;
                self.llm_call_start = Some(start);
                self.llm_call_start_inferred = false;
                self.phase_started_inferred = false;
                self.first_item_start = None;
                self.phase = "generating".into();
                self.phase_started_at = Some(start);
                self.last_activity = self.last_activity.max(at);
            }
            "token_count" => {
                let Some(info) = payload.get("info") else {
                    return;
                };
                let tot = info.get("total_token_usage");
                let last = info.get("last_token_usage");
                let tot_all = tot.and_then(|t| json_i64(t, "total_tokens"));
                let tot_out = tot.and_then(|t| json_i64(t, "output_tokens"));
                let tot_in = tot.and_then(|t| json_i64(t, "input_tokens"));
                let tot_cached = tot.and_then(|t| json_i64(t, "cached_input_tokens"));
                let last_out = last.and_then(|l| json_i64(l, "output_tokens"));
                let last_in = last.and_then(|l| json_i64(l, "input_tokens"));
                let last_cached = last.and_then(|l| json_i64(l, "cached_input_tokens"));

                let changed = tot_all.is_some() && tot_all != self.prev_total_tokens;
                if !self.saw_usage_record && changed {
                    // Legacy Codex fallback (no token_usage_record in stream).
                    let reset = self.prev_total_tokens.is_none()
                        || tot_all.unwrap_or(0) < self.prev_total_tokens.unwrap_or(0);
                    let delta_out = if !reset {
                        tot_out.zip(self.prev_output_tokens).map(|(a, b)| (a - b).max(0)).or(last_out)
                    } else {
                        last_out
                    };
                    let delta_in = if !reset {
                        tot_in.zip(self.prev_input_tokens).map(|(a, b)| (a - b).max(0)).or(last_in)
                    } else {
                        last_in
                    };
                    let delta_cached = if !reset {
                        tot_cached.zip(self.prev_cached_tokens).map(|(a, b)| (a - b).max(0)).or(last_cached)
                    } else {
                        last_cached
                    };
                    if let Some(d) = delta_out {
                        self.turn_output = self.turn_output.saturating_add(d);
                        if d > 0 {
                            if let Some(start) = self.llm_call_start {
                                self.push_sample(
                                    start,
                                    at,
                                    d,
                                    self.model.clone(),
                                    self.effort.clone(),
                                    None,
                                    now,
                                );
                            }
                        }
                    }
                    if let Some(di) = delta_in {
                        self.turn_input = self.turn_input.saturating_add(di);
                    }
                    if let Some(dc) = delta_cached {
                        self.turn_cached = self.turn_cached.saturating_add(dc);
                    }
                    self.observed_at = Some(self.observed_at.map_or(at, |p| p.max(at)));
                    self.awaiting_tool_outputs = !self.pending_tool_calls.is_empty();
                    if self.pending_tool_calls.is_empty() {
                        self.llm_call_start = Some(at);
                        self.llm_call_start_inferred = false;
                        self.phase_started_inferred = false;
                    } else {
                        self.llm_call_start = None;
                        self.llm_call_start_inferred = false;
                        self.phase_started_inferred = false;
                        self.phase = "tools".into();
                        self.phase_started_at = Some(at);
                    }
                    self.first_item_start = None;
                    self.last_activity = self.last_activity.max(at);
                } else if self.saw_usage_record && changed {
                    // Post-tool token_count only starts the next LLM call if no blocking tool calls remain
                    // and the next call hasn't already begun emitting reasoning/messages.
                    self.observed_at = Some(self.observed_at.map_or(at, |p| p.max(at)));
                    self.last_activity = self.last_activity.max(at);
                    if self.pending_tool_calls.is_empty() && self.first_item_start.is_none() {
                        self.awaiting_tool_outputs = false;
                        self.llm_call_start = Some(at);
                        self.llm_call_start_inferred = false;
                        self.phase_started_inferred = false;
                        self.phase = "generating".into();
                        self.phase_started_at = Some(at);
                    }
                }
                if tot_all.is_some() {
                    self.prev_total_tokens = tot_all;
                    self.prev_output_tokens = tot_out;
                    self.prev_input_tokens = tot_in;
                    self.prev_cached_tokens = tot_cached;
                }
            }
            "task_complete" | "turn_aborted" => {
                let end = parse_ts(payload.get("completed_at"))
                    .filter(|&e| self.started_at.is_none_or(|s| e >= s) && e <= at + Duration::minutes(5))
                    .unwrap_or(at);
                self.ended_at = Some(end);
                self.observed_at = Some(self.observed_at.map_or(at, |p| p.max(at)));
                self.interrupted = ev_type == "turn_aborted";
                self.phase = "idle".into();
                self.phase_started_at = None;
                self.phase_started_inferred = false;
                self.llm_call_start = None;
                self.llm_call_start_inferred = false;
                self.first_item_start = None;
                self.pending_tool_calls.clear();
                self.awaiting_tool_outputs = false;
                self.last_completed_response_id = None;
                self.last_activity = self.last_activity.max(at);
                if let Some(ms) = payload.get("time_to_first_token_ms").and_then(|v| v.as_f64()) {
                    if ms.is_finite() && ms >= 0.0 {
                        self.first_token_secs = Some(ms / 1000.0);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn push_sample(
        &mut self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        output: i64,
        model: Option<String>,
        effort: Option<String>,
        sample_key: Option<String>,
        now: DateTime<Utc>,
    ) -> bool {
        record_sample(
            &mut self.samples,
            &mut self.overflow,
            &mut self.turn_llm,
            ResponseSample {
                provider_id: PROVIDER_CODEX.into(),
                session_id: self.session_id.clone(),
                turn_id: self.turn_id.clone(),
                model,
                start,
                end,
                output_tokens: output,
                sample_key,
                is_pure_llm_duration: true,
            },
            effort.as_deref(),
            now,
        )
    }

    pub(super) fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
        if self.ended_at.is_some() || self.phase == "idle" {
            return None;
        }
        if (now - self.last_activity).num_seconds() > LIVE_HISTORY_RETENTION_SECONDS {
            return None;
        }
        Some(LiveSessionState {
            provider_id: PROVIDER_CODEX.into(),
            session_id: self.session_id.clone(),
            turn_id: self.turn_id.clone(),
            model: self.model.clone(),
            phase: self.phase.clone(),
            phase_started_at: self.phase_started_at,
            last_activity: self.last_activity,
        })
    }

    pub(super) fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
        let tid = self.turn_id.as_ref()?;
        let started = self.started_at?;
        let observed = self.observed_at.unwrap_or(started).max(started).max(self.last_activity);
        let completed = self.ended_at.is_some() && !self.interrupted;
        let stale = self.ended_at.is_none() && (now - observed).num_seconds() > RUNNING_STALE_SECONDS;
        let elapsed = ((self.ended_at.unwrap_or(now) - started).num_milliseconds() as f64 / 1000.0).max(0.0);
        let turn_avg = if !stale && elapsed >= 0.5 && self.turn_output > 0 {
            Some(self.turn_output as f64 / elapsed)
        } else {
            None
        };
        let last_sample =
            self.samples.iter().filter(|s| s.turn_id.as_deref() == Some(tid.as_str())).max_by_key(|s| s.end);
        let cache_hit = if self.turn_input > 0 && self.turn_cached <= self.turn_input {
            Some((self.turn_cached as f64 / self.turn_input as f64) * 100.0)
        } else {
            None
        };
        let phase = if self.interrupted {
            "interrupted".to_string()
        } else if completed {
            "completed".to_string()
        } else if stale {
            "stale".to_string()
        } else {
            self.phase.clone()
        };
        let (turn_llm_out, turn_llm_secs, turn_model_buckets) = self.turn_llm.totals();
        Some(ConversationTurn {
            provider_id: PROVIDER_CODEX.into(),
            instance_label: self.instance_label.clone(),
            session_id: self.session_id.clone(),
            turn_id: tid.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            service_tier: self.service_tier.clone(),
            project_name: self.project_name.clone(),
            title: self.title.clone(),
            instance_remaining_percent: None,
            codex_home: Some(self.codex_home.to_string_lossy().to_string()),
            started_at: started,
            observed_at: observed,
            input_tokens: (self.turn_input > 0).then_some(self.turn_input),
            cached_input_tokens: (self.turn_input > 0).then_some(self.turn_cached),
            cache_write_tokens: (self.turn_cache_write > 0).then_some(self.turn_cache_write),
            output_tokens: self.turn_output,
            elapsed_seconds: elapsed,
            completed,
            interrupted: self.interrupted,
            stale,
            first_token_seconds: self.first_token_secs,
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
