use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::rate::{FoldedWindow, LIVE_HISTORY_RETENTION_SECONDS, LiveSessionState, ResponseSample};
use crate::settings::PROVIDER_AGY;

use super::fs_util::{contains_bytes, json_i64, parse_ts, sanitize_title, strip_utf8_bom};
use super::{
    BOOTSTRAP_TAIL_BYTES, ConversationTurn, JsonlCursor, MAX_USAGE_TRACK_ENTRIES,
    RUNNING_STALE_SECONDS, TurnLlmTracker, non_empty_str, record_sample_opt,
};

const MAX_PENDING_DB_TIMING_STEPS: usize = 256;
const DB_TIMING_RETRY_WINDOW_SECS: i64 = 12;
const MAX_COMPLETED_TOOL_STEPS: usize = 128;
const MAX_VALID_RESPONSE_SECS: f64 = 900.0;

// ═══════════════════════════════════════════════════════════════════════
// AGY INCREMENTAL PARSER (authoritative SQLite step timings + multi-tool barrier!)
// ═══════════════════════════════════════════════════════════════════════

struct PendingAgyPlanner {
    step: i64,
    turn_id: String,
    start: DateTime<Utc>,
    output: i64,
    model: Option<String>,
    has_tc: bool,
    /// Number of tool calls emitted by this planner step (`0` for non-tool responses).
    expected_tools: usize,
    /// Distinct following tool step indices observed for this planner step.
    seen_tool_steps: HashSet<i64>,
    /// Count of following tool steps observed (handles steps without `step_index`).
    tools_seen: usize,
    /// Latest `created_at` seen across the following parallel tool steps.
    last_tool_ts: Option<DateTime<Utc>>,
    status: Option<String>,
    /// Gap ceiling locked at parse time so a rejected cold-start gap never resurrects on a later live poll.
    max_gap_secs: i64,
    /// True once resolved OR permanently rejected (prevents resurrection on subsequent polls).
    settled: bool,
}

struct PendingDbStep {
    turn_id: String,
    output: i64,
    model: Option<String>,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
enum AgyStepOutcome {
    Resolved { start: DateTime<Utc>, end: DateTime<Utc>, model: Option<String>, db_verified: bool },
    Rejected,
}

fn is_planner_done(status: Option<&str>) -> bool {
    status.is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("DONE"))
}

fn is_tool_event(ev_type: &str) -> bool {
    !matches!(ev_type, "USER_INPUT" | "PLANNER_RESPONSE" | "SYSTEM_MESSAGE" | "CHECKPOINT")
}

fn tool_call_count(root: &Value) -> usize {
    match root.get("tool_calls") {
        Some(Value::Array(arr)) => arr.len(),
        Some(Value::Object(obj)) if !obj.is_empty() => 1,
        _ => 0,
    }
}

fn is_only_finish_tool(root: &Value) -> bool {
    root.get("tool_calls")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            !arr.is_empty()
                && arr.iter().all(|tc| tc.get("name").and_then(|n| n.as_str()) == Some("finish"))
        })
}

/// Read up to 4 distinct `(step_index, model)` pairs from the tail of an overflow AGY transcript
/// without retaining it in `UnifiedConversationScanner::agy`.
pub(super) fn extract_agy_transcript_step_models(path: &Path) -> Vec<(i64, String)> {
    const MAX_TAIL_READ: u64 = 256 * 1024;
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let start = len.saturating_sub(MAX_TAIL_READ);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let to_read = (len - start).min(MAX_TAIL_READ);
    let mut buf = Vec::new();
    if buf.try_reserve_exact(to_read as usize).is_err() {
        return Vec::new();
    }
    if file.take(to_read).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let mut out: Vec<(i64, String)> = Vec::new();
    let mut lines = buf.split(|&b| b == b'\n');
    if start > 0 {
        // Discard partial first line when seeking into the middle of a large file.
        let _ = lines.next();
    }
    for raw in lines {
        let line = strip_utf8_bom(raw);
        if !contains_bytes(line, b"\"PLANNER_RESPONSE\"") || !contains_bytes(line, b"\"model\"") {
            continue;
        }
        let Ok(root) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if root.get("type").and_then(|v| v.as_str()) != Some("PLANNER_RESPONSE") {
            continue;
        }
        let Some(sidx) = json_i64(&root, "step_index").filter(|&i| i >= 0) else {
            continue;
        };
        let Some(model) = non_empty_str(&root, "model") else {
            continue;
        };
        if let Some(slot) = out.iter_mut().find(|(_, m)| m == model) {
            slot.0 = sidx;
        } else if out.len() < 4 {
            out.push((sidx, model.to_owned()));
        }
    }
    out
}

pub(super) struct AgyFileState {
    pub(super) conv_id: String,
    pub(super) convs_dir: PathBuf,
    cursor: JsonlCursor,
    last_poll_at: Option<DateTime<Utc>>,
    pub(super) title: Option<String>,
    pub(super) model: Option<String>,
    /// Early model resolved read-only from `conversations/<conv_id>.db` before the first
    /// `PLANNER_RESPONSE` writes `model` into `transcript.jsonl`.
    pub(super) provisional_model: Option<String>,
    pub(super) provisional_model_enum: Option<u64>,
    provisional_probe_stamp: Option<(Option<std::time::SystemTime>, u64, Option<std::time::SystemTime>, u64)>,
    provisional_probe_at: Option<DateTime<Utc>>,
    /// Distinct `(step_index, model)` pairs observed in `PLANNER_RESPONSE` lines, used to teach
    /// `enum_id -> model` mappings dynamically without hardcoding.
    pub(super) known_step_models: Vec<(i64, String)>,
    /// True when the latest `PLANNER_RESPONSE` invoked only the terminal `finish` tool, so its
    /// immediately following `GENERIC:DONE` step closes the turn instead of re-entering `generating`.
    pending_terminal_tool: bool,
    /// Number of parallel tool calls expected to complete before returning to `generating`.
    expected_tool_calls: usize,
    completed_tool_calls: usize,
    completed_tool_steps: HashSet<i64>,
    /// Planner step indices already observed in the current turn so delayed DONE replays
    /// never reset active tool barriers or flip `generating`/`completed` back to `tools`.
    seen_planner_steps: HashSet<i64>,
    latest_planner_step: Option<i64>,
    first_token_secs: Option<f64>,
    first_token_step: Option<i64>,
    last_tool_completed_at: Option<DateTime<Utc>>,
    /// Completed `PLANNER_RESPONSE` steps awaiting authoritative `[f1, f7]` reconciliation from SQLite.
    pending_db_steps: HashMap<i64, PendingDbStep>,
    pending_db_order: VecDeque<i64>,
    /// Completed tool steps from the latest tool batch awaiting exact `max(f8)` completion time from SQLite.
    pending_tool_end_steps: Vec<i64>,
    pending_tool_end_expires_at: Option<DateTime<Utc>>,
    db_timing_probe_stamp: Option<(Option<std::time::SystemTime>, u64, Option<std::time::SystemTime>, u64)>,
    db_timing_probe_at: Option<DateTime<Utc>>,
    turn_id: String,
    turn_seq: u64,
    user_step: Option<i64>,
    has_user_input: bool,
    turn_start: Option<DateTime<Utc>>,
    last_event_at: Option<DateTime<Utc>>,
    last_resolved_end: Option<DateTime<Utc>>,
    pub(super) phase: String,
    phase_started_at: Option<DateTime<Utc>>,
    turn_raw_in: i64,
    turn_cache_read: i64,
    turn_cache_create: i64,
    pub(super) turn_out: i64,
    applied_step_usage: HashMap<i64, (i64, i64, i64, i64)>,
    applied_step_order: VecDeque<i64>,
    /// Per-step terminal outcomes (Resolved or Rejected) in the current turn so replayed DONE steps
    /// never overwrite their original end timestamp or resurrect a permanently rejected idle gap.
    step_outcomes: HashMap<i64, AgyStepOutcome>,
    turn_llm: TurnLlmTracker,
    /// Pending PLANNER_RESPONSE waiting for next step timestamp or mtime resolution.
    pending_planner: Option<PendingAgyPlanner>,
    pub(super) samples: Vec<ResponseSample>,
    pub(super) overflow: FoldedWindow,
}

impl AgyFileState {
    pub(super) fn new(conv_id: String) -> Self {
        Self {
            conv_id,
            convs_dir: PathBuf::new(),
            cursor: JsonlCursor::default(),
            last_poll_at: None,
            title: None,
            model: None,
            provisional_model: None,
            provisional_model_enum: None,
            provisional_probe_stamp: None,
            provisional_probe_at: None,
            known_step_models: Vec::new(),
            pending_terminal_tool: false,
            expected_tool_calls: 0,
            completed_tool_calls: 0,
            completed_tool_steps: HashSet::new(),
            seen_planner_steps: HashSet::new(),
            latest_planner_step: None,
            first_token_secs: None,
            first_token_step: None,
            last_tool_completed_at: None,
            pending_db_steps: HashMap::new(),
            pending_db_order: VecDeque::new(),
            pending_tool_end_steps: Vec::new(),
            pending_tool_end_expires_at: None,
            db_timing_probe_stamp: None,
            db_timing_probe_at: None,
            turn_id: "turn-0".into(),
            turn_seq: 0,
            user_step: None,
            has_user_input: false,
            turn_start: None,
            last_event_at: None,
            last_resolved_end: None,
            phase: "idle".into(),
            phase_started_at: None,
            turn_raw_in: 0,
            turn_cache_read: 0,
            turn_cache_create: 0,
            turn_out: 0,
            applied_step_usage: HashMap::new(),
            applied_step_order: VecDeque::new(),
            step_outcomes: HashMap::new(),
            turn_llm: TurnLlmTracker::default(),
            pending_planner: None,
            samples: Vec::new(),
            overflow: FoldedWindow::default(),
        }
    }

    fn reset_state(&mut self) {
        let cid = self.conv_id.clone();
        let cdir = self.convs_dir.clone();
        *self = Self::new(cid);
        self.convs_dir = cdir;
    }

    fn effective_model(&self) -> Option<&str> {
        self.model.as_deref().or(self.provisional_model.as_deref())
    }

    pub(super) fn probe_early_db_enum(&mut self, convs_dir: &Path, now: DateTime<Utc>) {
        let db_path = convs_dir.join(format!("{}.db", self.conv_id));
        let Ok(db_meta) = fs::metadata(&db_path) else {
            return;
        };
        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_meta = fs::metadata(Path::new(&wal_os)).ok();
        let stamp = (
            db_meta.modified().ok(),
            db_meta.len(),
            wal_meta.as_ref().and_then(|m| m.modified().ok()),
            wal_meta.as_ref().map(|m| m.len()).unwrap_or(0),
        );
        let unchanged = self.provisional_probe_stamp == Some(stamp);
        if unchanged {
            // Once an enum has been found, only re-probe on DB/WAL metadata changes.
            // If still unresolved, allow a bounded ~1.8s retry in case NTFS lags open WAL metadata.
            if self.provisional_model_enum.is_some()
                || self.provisional_probe_at.is_some_and(|t| now >= t && (now - t).num_milliseconds() < 1800)
            {
                return;
            }
        }
        self.provisional_probe_stamp = Some(stamp);
        self.provisional_probe_at = Some(now);
        if let Some(enum_id) = crate::agy_db::read_conversation_model_enum(&db_path) {
            if self.provisional_model_enum != Some(enum_id) {
                self.provisional_model_enum = Some(enum_id);
                self.provisional_model = None;
            }
        }
    }

    pub(super) fn latest_observed_at(&self) -> Option<DateTime<Utc>> {
        match (self.last_resolved_end, self.last_event_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(super) fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((mut file, len)) = JsonlCursor::open(path) else { return 0 };
        let stamp = file.metadata().and_then(|m| m.modified()).ok();
        if len < self.cursor.offset || (len == self.cursor.offset && self.cursor.modified != stamp) {
            self.reset_state();
        }
        self.cursor.modified = stamp;
        let file_mtime =
            file.metadata().and_then(|m| m.modified()).map(DateTime::<Utc>::from).unwrap_or(now).min(now);
        if !self.cursor.full_history && self.cursor.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            let _ = file.seek(SeekFrom::Start(0));
            // Read head 16 KiB for initial USER_INPUT title (stripping any UTF-8 BOM).
            let mut head = [0u8; 16384];
            if let Ok(n) = file.read(&mut head) {
                for raw_line in head[..n].split(|&b| b == b'\n') {
                    let line = strip_utf8_bom(raw_line);
                    if contains_bytes(line, b"\"USER_INPUT\"") {
                        if let Ok(v) = serde_json::from_slice::<Value>(line) {
                            if v.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT") {
                                if let Some(t) =
                                    v.get("content").and_then(|x| x.as_str()).and_then(sanitize_title)
                                {
                                    self.title = Some(t);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let is_live_poll = self.last_poll_at.is_some_and(|lp| (now - lp).num_seconds() <= 60);
        let mut cursor = std::mem::take(&mut self.cursor);
        let scanned = cursor.read(file, len, |line| self.process_line(line, file_mtime, now, is_live_poll));
        self.cursor = cursor;
        // Reconcile authoritative millisecond DB timings BEFORE provisional transcript fallback
        // so completed multi-tool / no-tool calls never emit a transient distorted estimate.
        self.reconcile_db_timings(now);
        if scanned > 0 {
            self.flush_pending_planner(file_mtime, now);
        }
        self.last_poll_at = Some(now);
        scanned
    }

    fn queue_pending_db_step(&mut self, step: i64, output: i64, model: Option<String>, now: DateTime<Utc>) {
        if step < 0 || output <= 0 {
            return;
        }
        if matches!(self.step_outcomes.get(&step), Some(AgyStepOutcome::Resolved { db_verified: true, .. })) {
            return;
        }
        let expires_at = now + Duration::seconds(DB_TIMING_RETRY_WINDOW_SECS);
        let is_new = !self.pending_db_steps.contains_key(&step);
        self.pending_db_steps
            .entry(step)
            .and_modify(|e| {
                e.output = e.output.max(output);
                if model.is_some() {
                    e.model = model.clone();
                }
                e.expires_at = e.expires_at.max(expires_at);
            })
            .or_insert(PendingDbStep { turn_id: self.turn_id.clone(), output, model, expires_at });
        if is_new {
            self.pending_db_order.push_back(step);
            while self.pending_db_steps.len() > MAX_PENDING_DB_TIMING_STEPS {
                if let Some(old_s) = self.pending_db_order.pop_front() {
                    self.pending_db_steps.remove(&old_s);
                } else {
                    break;
                }
            }
        }
        self.db_timing_probe_stamp = None;
    }

    fn recompute_cur_turn_resolved_end(&mut self) {
        let mut best = self.turn_start;
        for outcome in self.step_outcomes.values() {
            if let AgyStepOutcome::Resolved { end, .. } = outcome {
                best = Some(best.map_or(*end, |prev| prev.max(*end)));
            }
        }
        if let Some(tool_end) = self.last_tool_completed_at {
            best = Some(best.map_or(tool_end, |prev| prev.max(tool_end)));
        }
        self.last_resolved_end = best;
    }

    fn purge_sample_for_step(&mut self, step: i64, is_cur_turn: bool) {
        let key = format!("step-{step}");
        self.samples.retain(|s| s.sample_key.as_deref() != Some(key.as_str()));
        if is_cur_turn {
            self.turn_llm.remove_key(&key);
        }
    }

    fn record_model_name(&mut self, model_name: &str, step_index: Option<i64>) {
        self.model = Some(model_name.to_owned());
        self.provisional_model = None;
        if let Some(sidx) = step_index
            && sidx >= 0
        {
            if let Some(slot) = self.known_step_models.iter_mut().find(|(_, name)| name == model_name) {
                slot.0 = sidx;
            } else if self.known_step_models.len() < 8 {
                self.known_step_models.push((sidx, model_name.to_owned()));
            }
        }
    }

    pub(super) fn reconcile_db_timings(&mut self, now: DateTime<Utc>) {
        if (self.pending_db_steps.is_empty() && self.pending_tool_end_steps.is_empty())
            || self.convs_dir.as_os_str().is_empty()
        {
            return;
        }
        let db_path = self.convs_dir.join(format!("{}.db", self.conv_id));
        let Ok(db_meta) = fs::metadata(&db_path) else {
            // No conversation DB alongside transcript (e.g., synthetic fixtures or pruned DB):
            // fall back cleanly to transcript heuristics without retrying every tick.
            self.pending_db_steps.clear();
            self.pending_db_order.clear();
            self.pending_tool_end_steps.clear();
            self.pending_tool_end_expires_at = None;
            return;
        };
        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_meta = fs::metadata(Path::new(&wal_os)).ok();
        let stamp = (
            db_meta.modified().ok(),
            db_meta.len(),
            wal_meta.as_ref().and_then(|m| m.modified().ok()),
            wal_meta.as_ref().map(|m| m.len()).unwrap_or(0),
        );
        if self.db_timing_probe_stamp == Some(stamp)
            && self.db_timing_probe_at.is_some_and(|t| now >= t && (now - t).num_milliseconds() < 1800)
        {
            return;
        }
        self.db_timing_probe_stamp = Some(stamp);
        self.db_timing_probe_at = Some(now);

        let planner_ids: Vec<i64> = self.pending_db_steps.keys().copied().collect();
        let tool_ids = self.pending_tool_end_steps.clone();
        let Some((planner_timings, tool_timings)) =
            crate::agy_db::read_step_timings(&db_path, &planner_ids, &tool_ids)
        else {
            // Transient SQLITE_BUSY / open contention: keep entries alive until their deadline.
            self.prune_expired_db_entries(now);
            return;
        };

        let skew_cap = now + Duration::seconds(crate::rate::FUTURE_CLOCK_SKEW_SECS);
        for (step, timing) in planner_timings {
            if timing.end > skew_cap || timing.start >= now {
                // Slight forward clock skew: keep queued until wall clock catches up or expires.
                continue;
            }
            let Some(entry) = self.pending_db_steps.remove(&step) else {
                continue;
            };
            self.pending_db_order.retain(|&s| s != step);
            let eff_end = timing.end.min(now);
            let is_cur_turn = entry.turn_id == self.turn_id;
            let raw_dur = (eff_end - timing.start).num_milliseconds() as f64 / 1000.0;
            if !raw_dur.is_finite() || raw_dur > MAX_VALID_RESPONSE_SECS {
                // DB verified this step exceeds the 900s single-call ceiling: purge any provisional
                // transcript sample so a shorter bogus estimate can never linger as a zombie.
                self.purge_sample_for_step(step, is_cur_turn);
                if is_cur_turn {
                    self.step_outcomes.insert(step, AgyStepOutcome::Rejected);
                    self.recompute_cur_turn_resolved_end();
                }
                if self.pending_planner.as_ref().is_some_and(|p| p.step == step) {
                    self.pending_planner = None;
                }
                continue;
            }
            if is_cur_turn {
                self.step_outcomes.insert(
                    step,
                    AgyStepOutcome::Resolved {
                        start: timing.start,
                        end: eff_end,
                        model: entry.model.clone(),
                        db_verified: true,
                    },
                );
                self.recompute_cur_turn_resolved_end();
                if let Some(ft) = timing.first_token
                    && self.first_token_step.is_none_or(|prev| step >= prev)
                {
                    let ttft = ((ft - timing.start).num_milliseconds() as f64 / 1000.0).max(0.0);
                    if ttft.is_finite() {
                        self.first_token_secs = Some(ttft);
                        self.first_token_step = Some(step);
                    }
                }
                if self.latest_planner_step == Some(step) {
                    if self.phase == "tools" {
                        self.phase_started_at = Some(eff_end);
                    } else if self.phase == "generating" {
                        self.phase_started_at =
                            Some(self.phase_started_at.map_or(eff_end, |prev| prev.max(eff_end)));
                    }
                }
            }
            if self.pending_planner.as_ref().is_some_and(|p| p.step == step) {
                self.pending_planner = None;
            }
            self.upsert_sample_for_turn(
                step,
                &entry.turn_id,
                timing.start,
                timing.end,
                entry.output,
                entry.model,
                now,
            );
        }

        if !self.pending_tool_end_steps.is_empty() {
            let max_completed = tool_timings
                .iter()
                .filter_map(|&(_, completed_at)| (completed_at <= skew_cap).then(|| completed_at.min(now)))
                .max();
            let resolved_all = tool_timings.len() >= self.pending_tool_end_steps.len();
            if let Some(eff) = max_completed
                && self.phase == "generating"
            {
                self.last_tool_completed_at = Some(self.last_tool_completed_at.map_or(eff, |prev| prev.max(eff)));
                self.recompute_cur_turn_resolved_end();
                if resolved_all {
                    self.phase_started_at = Some(self.last_resolved_end.map_or(eff, |prev| prev.max(eff)));
                } else {
                    // Partial tool timings (e.g., another parallel tool still committing to WAL):
                    // never pull `phase_started_at` backward into an earlier tool's runtime!
                    self.phase_started_at = Some(self.phase_started_at.map_or(eff, |prev| prev.max(eff)));
                }
            }
            if resolved_all {
                self.pending_tool_end_steps.clear();
                self.pending_tool_end_expires_at = None;
            }
        }

        self.prune_expired_db_entries(now);
    }

    fn prune_expired_db_entries(&mut self, now: DateTime<Utc>) {
        let mut expired = Vec::new();
        for (&step, entry) in &self.pending_db_steps {
            if now >= entry.expires_at {
                expired.push(step);
            }
        }
        for step in expired {
            self.pending_db_steps.remove(&step);
            self.pending_db_order.retain(|&s| s != step);
        }
        if self.pending_tool_end_expires_at.is_some_and(|exp| now >= exp) {
            self.pending_tool_end_steps.clear();
            self.pending_tool_end_expires_at = None;
        }
    }

    pub(super) fn flush_pending_planner(&mut self, file_mtime: DateTime<Utc>, now: DateTime<Utc>) {
        let mut resolved: Option<(i64, String, DateTime<Utc>, DateTime<Utc>, i64, Option<String>)> = None;
        let mut rejected_step: Option<i64> = None;
        if let Some(ref mut p) = self.pending_planner {
            if p.settled {
                return;
            }
            let done = is_planner_done(p.status.as_deref());
            // For multi-tool calls awaiting remaining tool steps, take the later of `last_tool_ts`
            // and `file_mtime` so a fresher write time is never overwritten by tool #1's early timestamp.
            let cand_end = if p.has_tc {
                p.last_tool_ts.map_or(file_mtime, |t| t.max(file_mtime)).min(now)
            } else {
                file_mtime.min(now)
            };
            // While a multi-tool response still has tools outstanding (or DB reconciliation is still
            // pending on a live DB-backed conversation), avoid emitting a degenerate 0.5s spike.
            if p.has_tc
                && p.tools_seen < p.expected_tools
                && (cand_end <= p.start || self.pending_db_steps.contains_key(&p.step))
            {
                return;
            }
            if done && p.output > 0 && cand_end >= p.start {
                let gap = (cand_end - p.start).num_seconds();
                if gap <= p.max_gap_secs {
                    let end = if cand_end == p.start {
                        (p.start + Duration::milliseconds(500)).min(now)
                    } else {
                        cand_end
                    };
                    // Keep multi-tool pending open when not all expected tool steps have arrived yet
                    // so subsequent tool steps on the next poll still advance `last_tool_ts`.
                    if !p.has_tc || p.tools_seen >= p.expected_tools {
                        p.settled = true;
                    }
                    self.last_resolved_end = Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                    if p.has_tc && self.phase == "tools" {
                        self.phase_started_at = Some(end);
                    }
                    resolved = Some((p.step, p.turn_id.clone(), p.start, end, p.output, p.model.clone()));
                } else {
                    // Permanently reject so neither a follow-up live poll nor a DONE replay can resurrect it!
                    p.settled = true;
                    rejected_step = Some(p.step);
                }
            }
        }
        if let Some(rstep) = rejected_step {
            self.step_outcomes.insert(rstep, AgyStepOutcome::Rejected);
        }
        if let Some((step, turn_id, start, end, out, model)) = resolved {
            if turn_id == self.turn_id {
                self.step_outcomes.insert(
                    step,
                    AgyStepOutcome::Resolved { start, end, model: model.clone(), db_verified: false },
                );
            }
            self.upsert_sample_for_turn(step, &turn_id, start, end, out, model, now);
        }
    }

    fn apply_step_usage_deltas(&mut self, step: i64, raw_in: i64, cr: i64, cc: i64, out: i64) -> (i64, i64) {
        let is_new_step = !self.applied_step_usage.contains_key(&step);
        let prev = self.applied_step_usage.entry(step).or_insert((0, 0, 0, 0));
        let prev_out = prev.3;
        let new_in = prev.0.max(raw_in);
        let new_cr = prev.1.max(cr);
        let new_cc = prev.2.max(cc);
        let new_out = prev.3.max(out);
        self.turn_raw_in = self.turn_raw_in.saturating_add(new_in - prev.0);
        self.turn_cache_read = self.turn_cache_read.saturating_add(new_cr - prev.1);
        self.turn_cache_create = self.turn_cache_create.saturating_add(new_cc - prev.2);
        self.turn_out = self.turn_out.saturating_add(new_out - prev.3);
        *prev = (new_in, new_cr, new_cc, new_out);
        if is_new_step {
            self.applied_step_order.push_back(step);
            while self.applied_step_usage.len() > MAX_USAGE_TRACK_ENTRIES {
                if let Some(old_s) = self.applied_step_order.pop_front() {
                    self.applied_step_usage.remove(&old_s);
                    self.step_outcomes.remove(&old_s);
                    self.seen_planner_steps.remove(&old_s);
                } else {
                    break;
                }
            }
        }
        (prev_out, new_out)
    }

    pub(super) fn process_line(&mut self, line: &[u8], file_mtime: DateTime<Utc>, now: DateTime<Utc>, is_live_poll: bool) {
        let line = strip_utf8_bom(line);
        if line.is_empty() {
            return;
        }
        let Ok(root) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(ev_type) = root.get("type").and_then(|v| v.as_str()) else {
            return;
        };
        let step_index = json_i64(&root, "step_index");
        let step = step_index.unwrap_or(0);
        let status = root.get("status").and_then(|v| v.as_str()).map(|s| s.to_string());
        let created = parse_ts(root.get("created_at"));

        // A replay must be classified before taking the current pending response,
        // advancing activity or applying usage to a newer turn.
        if self.has_user_input
            && (created.zip(self.turn_start).is_some_and(|(at, start)| at < start)
                || step_index.zip(self.user_step).is_some_and(|(id, first)| {
                    id < first || (id == first && ev_type == "USER_INPUT" && created == self.turn_start)
                }))
        {
            return;
        }
        let planner = ev_type == "PLANNER_RESPONSE";
        let same_step = planner && self.pending_planner.as_ref().is_some_and(|p| p.step == step);
        let mut output = 0;
        if planner {
            if let Some(m) = non_empty_str(&root, "model") {
                self.record_model_name(m, step_index);
            }
            let tc_count = tool_call_count(&root);
            let (prior, current) = self.apply_step_usage_deltas(
                step,
                json_i64(&root, "input_tokens").unwrap_or(0),
                json_i64(&root, "cache_read_tokens").unwrap_or(0),
                json_i64(&root, "cache_creation_tokens").unwrap_or(0),
                json_i64(&root, "output_tokens").unwrap_or(0),
            );
            output = current;
            if let Some(outcome) = self.step_outcomes.get(&step).cloned() {
                match outcome {
                    AgyStepOutcome::Resolved { start, end, mut model, db_verified } => {
                        let model_upgraded = model.is_none() && self.model.is_some();
                        if model_upgraded {
                            model = self.model.clone();
                            self.step_outcomes.insert(
                                step,
                                AgyStepOutcome::Resolved {
                                    start,
                                    end,
                                    model: model.clone(),
                                    db_verified,
                                },
                            );
                        }
                        if current > prior || (model_upgraded && current > 0) {
                            self.upsert_sample(step, start, end, current, model.clone(), now);
                            if let Some(p) = self.pending_planner.as_mut().filter(|p| p.step == step) {
                                p.output = current;
                                if p.model.is_none() {
                                    p.model = model.clone();
                                }
                            }
                            if !db_verified && let Some(sidx) = step_index {
                                self.queue_pending_db_step(sidx, current, model, now);
                            }
                        }
                    }
                    AgyStepOutcome::Rejected => {
                        // Even when transcript heuristics rejected an idle gap, propagate any late
                        // output/model updates into pending DB reconciliation if still active.
                        if let Some(db_entry) = self.pending_db_steps.get_mut(&step) {
                            db_entry.output = db_entry.output.max(current);
                            if db_entry.model.is_none() && self.model.is_some() {
                                db_entry.model = self.model.clone();
                            }
                        }
                    }
                }
                if self.latest_planner_step == Some(step) && tc_count > self.expected_tool_calls {
                    self.expected_tool_calls = tc_count;
                    if let Some(p) = self.pending_planner.as_mut().filter(|p| p.step == step) {
                        p.has_tc = true;
                        p.expected_tools = p.expected_tools.max(tc_count);
                    }
                }
                return;
            }
        }

        // Resolve a previous pending PLANNER_RESPONSE cleanly (different step or new event) without
        // resurrecting rejected idle gaps, letting stale earlier tool steps close a newer planner,
        // or cutting multi-tool responses short at the FIRST tool step!
        let is_tool_followup = self.pending_planner.as_ref().is_some_and(|p| {
            p.has_tc
                && !same_step
                && step_index.is_none_or(|sid| sid > p.step)
                && is_tool_event(ev_type)
        });
        if is_tool_followup {
            let mut finalized: Option<(i64, String, DateTime<Utc>, DateTime<Utc>, i64, Option<String>)> = None;
            let mut clear_pending = false;
            if let Some(p) = self.pending_planner.as_mut() {
                if let Some(ts) = created {
                    p.last_tool_ts = Some(p.last_tool_ts.map_or(ts, |prev| prev.max(ts)));
                }
                let is_new_tool = match step_index {
                    Some(sid) => p.seen_tool_steps.insert(sid),
                    None => true,
                };
                if is_new_tool {
                    p.tools_seen = p.tools_seen.saturating_add(1);
                }
                if is_planner_done(p.status.as_deref()) && p.tools_seen >= p.expected_tools.max(1) {
                    clear_pending = true;
                    if p.output > 0
                        && let Some(next_ts) = p.last_tool_ts
                        && next_ts >= p.start
                        && (next_ts - p.start).num_seconds() <= 900
                    {
                        let end = if next_ts == p.start {
                            (p.start + Duration::milliseconds(500)).min(now)
                        } else {
                            next_ts
                        };
                        finalized =
                            Some((p.step, p.turn_id.clone(), p.start, end, p.output, p.model.clone()));
                    }
                }
            }
            if clear_pending {
                self.pending_planner = None;
            }
            if let Some((pstep, tid, pstart, end, pout, pmodel)) = finalized {
                self.last_resolved_end = Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                if tid == self.turn_id {
                    self.step_outcomes.insert(
                        pstep,
                        AgyStepOutcome::Resolved {
                            start: pstart,
                            end,
                            model: pmodel.clone(),
                            db_verified: false,
                        },
                    );
                }
                self.upsert_sample_for_turn(pstep, &tid, pstart, end, pout, pmodel, now);
            }
        } else if !is_tool_event(ev_type)
            && let Some(p) = self.pending_planner.take_if(|_| !same_step)
        {
            let p_done = is_planner_done(p.status.as_deref());
            if p.output > 0 {
                if p.has_tc {
                    if let Some(next_ts) = p.last_tool_ts
                        && next_ts >= p.start
                        && (next_ts - p.start).num_seconds() <= 900
                    {
                        let end = if next_ts == p.start {
                            (p.start + Duration::milliseconds(500)).min(now)
                        } else {
                            next_ts
                        };
                        self.last_resolved_end =
                            Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                        if p.turn_id == self.turn_id {
                            self.step_outcomes.insert(
                                p.step,
                                AgyStepOutcome::Resolved {
                                    start: p.start,
                                    end,
                                    model: p.model.clone(),
                                    db_verified: false,
                                },
                            );
                        }
                        self.upsert_sample_for_turn(p.step, &p.turn_id, p.start, end, p.output, p.model, now);
                    }
                } else if !p.settled && p_done {
                    let cand_end = created.map(|t| t.min(file_mtime)).unwrap_or(file_mtime).min(now);
                    // Without DB, cap gaps ended by a later USER_INPUT / SYSTEM_MESSAGE / CHECKPOINT
                    // tightly so multi-minute user/background waits never fabricate 1–10 tok/s.
                    let gap_limit = if matches!(ev_type, "USER_INPUT" | "SYSTEM_MESSAGE" | "CHECKPOINT") {
                        let inter_event_cap = ((p.output as f64) / 15.0 + 15.0).clamp(20.0, 120.0) as i64;
                        p.max_gap_secs.min(inter_event_cap)
                    } else {
                        p.max_gap_secs
                    };
                    if cand_end >= p.start {
                        if (cand_end - p.start).num_seconds() <= gap_limit {
                            let end = if cand_end == p.start {
                                (p.start + Duration::milliseconds(500)).min(now)
                            } else {
                                cand_end
                            };
                            self.last_resolved_end =
                                Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                            if p.turn_id == self.turn_id {
                                self.step_outcomes.insert(
                                    p.step,
                                    AgyStepOutcome::Resolved {
                                        start: p.start,
                                        end,
                                        model: p.model.clone(),
                                        db_verified: false,
                                    },
                                );
                            }
                            self.upsert_sample_for_turn(
                                p.step, &p.turn_id, p.start, end, p.output, p.model, now,
                            );
                        } else if p.turn_id == self.turn_id {
                            self.step_outcomes.insert(p.step, AgyStepOutcome::Rejected);
                        }
                    }
                }
            }
        }

        if let Some(ts) = created {
            self.turn_start.get_or_insert(ts);
            // Do not let passive post-completion SYSTEM_MESSAGE/CHECKPOINT notices inflate turn elapsed time.
            if !(matches!(ev_type, "SYSTEM_MESSAGE" | "CHECKPOINT") && self.phase == "completed")
                && self.last_event_at.is_none_or(|p| ts > p)
            {
                self.last_event_at = Some(ts);
            }
        }

        if ev_type == "USER_INPUT" {
            self.turn_seq = self.turn_seq.saturating_add(1);
            self.user_step = step_index;
            self.has_user_input = true;
            self.pending_terminal_tool = false;
            self.expected_tool_calls = 0;
            self.completed_tool_calls = 0;
            self.completed_tool_steps.clear();
            self.seen_planner_steps.clear();
            self.latest_planner_step = None;
            self.first_token_secs = None;
            self.first_token_step = None;
            self.last_tool_completed_at = None;
            self.pending_tool_end_steps.clear();
            self.pending_tool_end_expires_at = None;
            self.turn_id = match step_index {
                Some(sid) => format!("turn-{sid}"),
                None => format!("turn-seq-{}", self.turn_seq),
            };
            self.turn_start = created;
            self.last_resolved_end = created;
            self.phase = "generating".into();
            self.phase_started_at = created;
            if self.model.is_none() {
                self.provisional_probe_stamp = None;
            }
            self.turn_raw_in = 0;
            self.turn_cache_read = 0;
            self.turn_cache_create = 0;
            self.turn_out = 0;
            self.applied_step_usage.clear();
            self.applied_step_order.clear();
            self.step_outcomes.clear();
            self.turn_llm.reset();
            if let Some(t) = root.get("content").and_then(|v| v.as_str()).and_then(sanitize_title) {
                self.title = Some(t);
            }
        } else if planner {
            let is_replayed_planner = step_index.is_some_and(|sid| !self.seen_planner_steps.insert(sid))
                || step_index.zip(self.latest_planner_step).is_some_and(|(sid, lp)| sid < lp);
            if let Some(sidx) = step_index {
                self.latest_planner_step = Some(self.latest_planner_step.map_or(sidx, |prev| prev.max(sidx)));
            }
            let tc_count = tool_call_count(&root);
            let has_tools = tc_count > 0;
            let done = is_planner_done(status.as_deref());
            if done && output > 0 && let Some(sidx) = step_index {
                self.queue_pending_db_step(sidx, output, self.model.clone(), now);
            }
            // A late replay of an already-seen planner step whose pending_planner already closed
            // (e.g., output_tokens arrived on a replay after its tool step finished) must NOT
            // reset tool barrier counters or trap the session back in `"tools"`.
            if is_replayed_planner && !same_step {
                return;
            }
            if !same_step {
                self.expected_tool_calls = tc_count;
                self.completed_tool_calls = 0;
                self.completed_tool_steps.clear();
                self.pending_tool_end_steps.clear();
                self.pending_tool_end_expires_at = None;
            } else {
                self.expected_tool_calls = self.expected_tool_calls.max(tc_count);
            }
            if has_tools {
                if !(same_step && self.phase == "completed") {
                    self.pending_terminal_tool = is_only_finish_tool(&root);
                }
            } else if !same_step {
                self.pending_terminal_tool = false;
            }
            let cold_gap = ((output as f64) / 10.0).clamp(60.0, 600.0) as i64;
            let mut tools = has_tools;
            let mut finalized_same_step: Option<(i64, String, DateTime<Utc>, DateTime<Utc>, i64, Option<String>)> = None;
            let mut clear_same_step = false;
            if let Some(p) = self.pending_planner.as_mut() {
                p.output = output;
                p.status = status;
                p.model.clone_from(&self.model);
                p.has_tc |= has_tools;
                p.expected_tools = p.expected_tools.max(tc_count);
                tools = p.has_tc;
                if !is_live_poll {
                    p.max_gap_secs = p.max_gap_secs.max(cold_gap);
                }
                if same_step && done && p.has_tc && p.tools_seen >= p.expected_tools.max(1) {
                    clear_same_step = true;
                    if p.output > 0
                        && let Some(next_ts) = p.last_tool_ts
                        && next_ts >= p.start
                        && (next_ts - p.start).num_seconds() <= 900
                    {
                        let end = if next_ts == p.start {
                            (p.start + Duration::milliseconds(500)).min(now)
                        } else {
                            next_ts
                        };
                        finalized_same_step =
                            Some((p.step, p.turn_id.clone(), p.start, end, p.output, p.model.clone()));
                    }
                }
            } else if let Some(start) = created {
                self.pending_planner = Some(PendingAgyPlanner {
                    step,
                    turn_id: self.turn_id.clone(),
                    start,
                    output,
                    model: self.model.clone(),
                    has_tc: tools,
                    expected_tools: tc_count,
                    seen_tool_steps: HashSet::new(),
                    tools_seen: 0,
                    last_tool_ts: None,
                    status,
                    max_gap_secs: if is_live_poll || tools { 900 } else { cold_gap },
                    settled: false,
                });
            }
            if clear_same_step {
                self.pending_planner = None;
            }
            if let Some((pstep, tid, pstart, end, pout, pmodel)) = finalized_same_step {
                self.last_resolved_end = Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                if tid == self.turn_id {
                    self.step_outcomes.insert(
                        pstep,
                        AgyStepOutcome::Resolved {
                            start: pstart,
                            end,
                            model: pmodel.clone(),
                            db_verified: false,
                        },
                    );
                }
                self.upsert_sample_for_turn(pstep, &tid, pstart, end, pout, pmodel, now);
            }
            if tools {
                // On a same-step RUNNING->DONE replay whose tool steps ALREADY finished (entering
                // `generating` or `completed`), never regress the phase back into `tools`!
                if !(same_step
                    && (self.phase == "completed"
                        || (self.expected_tool_calls > 0
                            && self.completed_tool_calls >= self.expected_tool_calls)))
                {
                    if self.phase != "tools" {
                        self.phase_started_at = created;
                    }
                    self.phase = "tools".into();
                }
            } else if done {
                self.phase = "completed".into();
                self.phase_started_at = None;
            } else if !(same_step && self.phase == "completed") {
                if self.phase != "generating" || self.phase_started_at.is_none() {
                    self.phase_started_at = created;
                }
                self.phase = "generating".into();
            }
        } else if is_tool_event(ev_type) {
            // Ignore delayed tool completions/updates belonging to an earlier planner step so a
            // backgrounded command finishing cannot close a newer tool barrier or `finish` turn.
            if step_index.zip(self.latest_planner_step).is_some_and(|(sid, lp)| sid <= lp) {
                return;
            }
            let is_running = status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("RUNNING"));
            if is_running {
                if self.phase == "completed" {
                    return;
                }
                if self.phase != "tools" {
                    self.phase_started_at = created;
                }
                self.phase = "tools".into();
                self.pending_tool_end_steps.clear();
                self.pending_tool_end_expires_at = None;
            } else if self.pending_terminal_tool {
                self.pending_terminal_tool = false;
                self.expected_tool_calls = 0;
                self.completed_tool_calls = 0;
                self.completed_tool_steps.clear();
                self.pending_tool_end_steps.clear();
                self.pending_tool_end_expires_at = None;
                self.phase = "completed".into();
                self.phase_started_at = None;
            } else if self.phase == "tools" {
                let is_new_completion = match step_index {
                    Some(sid) if self.completed_tool_steps.len() < MAX_COMPLETED_TOOL_STEPS => {
                        self.completed_tool_steps.insert(sid)
                    }
                    Some(sid) => !self.completed_tool_steps.contains(&sid),
                    None => true,
                };
                if is_new_completion {
                    self.completed_tool_calls = self.completed_tool_calls.saturating_add(1);
                }
                if is_new_completion
                    && (self.expected_tool_calls == 0 || self.completed_tool_calls >= self.expected_tool_calls)
                {
                    self.phase = "generating".into();
                    let mut start_est = created;
                    if is_live_poll {
                        let live_ts = file_mtime.min(now);
                        start_est = Some(start_est.map_or(live_ts, |c| c.max(live_ts)));
                    }
                    if let Some(lre) = self.last_resolved_end {
                        start_est = Some(start_est.map_or(lre, |s| s.max(lre)));
                    }
                    self.phase_started_at = start_est;
                    let mut tool_steps: Vec<i64> =
                        self.completed_tool_steps.iter().copied().filter(|&i| i >= 0).collect();
                    tool_steps.sort_unstable_by(|a, b| b.cmp(a));
                    tool_steps.truncate(32);
                    self.pending_tool_end_steps = tool_steps;
                    if !self.pending_tool_end_steps.is_empty() {
                        self.pending_tool_end_expires_at =
                            Some(now + Duration::seconds(DB_TIMING_RETRY_WINDOW_SECS));
                        self.db_timing_probe_stamp = None;
                    }
                }
            }
        }
        // Passive SYSTEM_MESSAGE events only advance `last_event_at`; they NEVER flip a completed
        // or idle turn back into `generating` to fabricate phantom in-flight estimation.
    }

    pub(super) fn upsert_sample(
        &mut self,
        step: i64,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        output: i64,
        model: Option<String>,
        now: DateTime<Utc>,
    ) {
        let tid = self.turn_id.clone();
        self.upsert_sample_for_turn(step, &tid, start, end, output, model, now);
    }

    fn upsert_sample_for_turn(
        &mut self,
        step: i64,
        turn_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        output: i64,
        model: Option<String>,
        now: DateTime<Utc>,
    ) {
        let tracker = if turn_id == self.turn_id { Some(&mut self.turn_llm) } else { None };
        record_sample_opt(
            &mut self.samples,
            &mut self.overflow,
            tracker,
            ResponseSample {
                provider_id: PROVIDER_AGY.into(),
                session_id: self.conv_id.clone(),
                turn_id: Some(turn_id.to_owned()),
                model,
                start,
                end,
                output_tokens: output,
                sample_key: Some(format!("step-{step}")),
                is_pure_llm_duration: true,
            },
            None,
            now,
        );
    }

    fn is_completed(&self) -> bool {
        self.phase == "completed"
    }

    fn active_phase(&self) -> String {
        self.phase.clone()
    }

    pub(super) fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
        if self.is_completed() || self.phase == "idle" {
            return None;
        }
        let obs = self.latest_observed_at()?;
        if (now - obs).num_seconds() > LIVE_HISTORY_RETENTION_SECONDS {
            return None;
        }
        Some(LiveSessionState {
            provider_id: PROVIDER_AGY.into(),
            session_id: self.conv_id.clone(),
            turn_id: Some(self.turn_id.clone()),
            model: self.effective_model().map(str::to_owned),
            phase: self.active_phase(),
            phase_started_at: self.phase_started_at.or(Some(obs)),
            last_activity: obs,
        })
    }

    pub(super) fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
        let obs = self.latest_observed_at()?;
        let start = self.turn_start.unwrap_or(obs).min(obs);
        let completed = self.is_completed();
        let stale = !completed && (now - obs).num_seconds() > RUNNING_STALE_SECONDS;
        let total_in =
            self.turn_raw_in.saturating_add(self.turn_cache_read).saturating_add(self.turn_cache_create);
        if !completed && stale && self.turn_out == 0 && total_in == 0 {
            return None;
        }
        // Uses resolved end timestamp (not PLANNER_RESPONSE.created_at start!) so single-step turns work!
        let end_ref = if completed { obs } else { now.max(obs) };
        let elapsed = ((end_ref - start).num_milliseconds() as f64 / 1000.0).max(0.0);
        let turn_avg = if !stale && elapsed >= 0.5 && self.turn_out > 0 {
            Some(self.turn_out as f64 / elapsed)
        } else {
            None
        };
        let cache_hit = if total_in > 0 && self.turn_cache_read <= total_in {
            Some((self.turn_cache_read as f64 / total_in as f64) * 100.0)
        } else {
            None
        };
        let phase = if completed {
            "completed".into()
        } else if stale {
            "stale".into()
        } else {
            self.active_phase()
        };
        let (turn_llm_out, turn_llm_secs, turn_model_buckets) = self.turn_llm.totals();
        let last_sample =
            self.samples.iter().rev().find(|s| s.turn_id.as_deref() == Some(self.turn_id.as_str()));
        Some(ConversationTurn {
            provider_id: PROVIDER_AGY.into(),
            instance_label: "AGY".into(),
            session_id: self.conv_id.clone(),
            turn_id: self.turn_id.clone(),
            model: self.effective_model().map(str::to_owned),
            effort: None,
            service_tier: None,
            project_name: None,
            title: self.title.clone(),
            instance_remaining_percent: None,
            codex_home: None,
            started_at: start,
            observed_at: obs,
            input_tokens: (total_in > 0).then_some(total_in),
            cached_input_tokens: (total_in > 0).then_some(self.turn_cache_read),
            cache_write_tokens: (self.turn_cache_create > 0).then_some(self.turn_cache_create),
            output_tokens: self.turn_out,
            elapsed_seconds: elapsed,
            completed,
            interrupted: false,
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
