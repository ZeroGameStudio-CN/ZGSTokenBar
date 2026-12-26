use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{AppPaths, sha256_hex};
use crate::rate::{
    FoldedContribution, FoldedWindow, LIVE_HISTORY_RETENTION_SECONDS, LiveOutputRate, LiveSessionState,
    RATE_WINDOW_SECONDS, ResponseSample, SAMPLE_HORIZON_SECS, compute_rate_with_history,
    normalize_sample_window,
};
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

const MAX_SESSIONS_PER_PROVIDER: usize = 24;
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const BOOTSTRAP_TAIL_BYTES: u64 = 1024 * 1024; // 1 MiB bootstrap tail for cold files
const REFERENCE_SAMPLES: usize = 64;
const MAX_TURN_ACTIVE_CALL_KEYS: usize = 256;
const MAX_TURN_FOLDED_RECEIPTS: usize = 4096;
const MAX_TURN_FOLDED_BUCKETS: usize = 64;
const MAX_SEEN_RESPONSE_IDS: usize = MAX_TURN_FOLDED_RECEIPTS;
const MAX_USAGE_TRACK_ENTRIES: usize = MAX_TURN_FOLDED_RECEIPTS;
const MAX_PENDING_ACTIVE_PATHS: usize = 256;
const RUNNING_STALE_SECONDS: i64 = crate::rate::ACTIVE_PHASE_GRACE_SECONDS;

/// Shared byte cursor for all append-only logs. An overlong or truncated first
/// line stays discarded until its newline, including across polling ticks.
#[derive(Default)]
struct JsonlCursor {
    offset: u64,
    partial: Vec<u8>,
    discarding: bool,
}

impl JsonlCursor {
    fn open(path: &Path) -> Option<(File, u64)> {
        let mut file = File::open(path).ok()?;
        // The stream length can be newer than the NTFS directory entry.
        let len = file.seek(SeekFrom::End(0)).ok()?;
        Some((file, len))
    }

    fn read(&mut self, mut file: File, len: u64, mut line: impl FnMut(&[u8])) -> u64 {
        if self.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            let start = len - BOOTSTRAP_TAIL_BYTES;
            let mut prev = [0u8];
            if file.seek(SeekFrom::Start(start - 1)).is_err() || file.read_exact(&mut prev).is_err() {
                return 0;
            }
            self.offset = start;
            self.discarding = prev[0] != b'\n';
        }
        if len <= self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return 0;
        }
        let initial = self.offset;
        let mut reader = file.take(len - initial);
        let mut buf = [0u8; 64 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            for chunk in buf[..n].split_inclusive(|&b| b == b'\n') {
                let body = chunk.strip_suffix(b"\n");
                let bytes = body.unwrap_or(chunk);
                self.discarding |= self.partial.len() + bytes.len() > MAX_LINE_BYTES;
                if !self.discarding {
                    if body.is_some() && self.partial.is_empty() {
                        line(bytes);
                    } else {
                        self.partial.extend_from_slice(bytes);
                        if body.is_some() {
                            line(&self.partial);
                        }
                    }
                }
                if body.is_some() {
                    self.discarding = false;
                    self.partial.clear();
                }
            }
        }
        self.offset - initial
    }
}

fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TurnModelLlmBucket {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub output_tokens: i64,
    pub duration_secs: f64,
    pub sample_count: usize,
    pub max_call_tok_s: f64,
}

#[derive(Debug, Clone, Default)]
struct TurnCallEntry {
    model: String,
    effort: Option<String>,
    output_tokens: i64,
    duration_secs: f64,
}

/// Bounded per-turn pure-LLM accumulator decoupled from the sliding window so long (>64 call) turns retain exact full-turn totals,
/// accurate per-(model, effort) attribution across mid-turn switches, and idempotent updates
/// even after calls fold past the 256-key active window.
#[derive(Debug, Clone, Default)]
struct TurnLlmTracker {
    active_calls: HashMap<String, TurnCallEntry>,
    active_order: VecDeque<String>,
    folded: BTreeMap<(String, Option<String>), TurnModelLlmBucket>,
    /// Compact bounded receipts for keys already folded into `folded`, ensuring late updates/replays
    /// apply only positive output deltas against the original `(model, effort, duration)` without
    /// double-counting or duplicating duration.
    folded_receipts: HashMap<String, TurnCallEntry>,
    folded_receipt_order: VecDeque<String>,
    unkeyed_seq: u64,
}

impl TurnLlmTracker {
    fn reset(&mut self) {
        self.active_calls.clear();
        self.active_order.clear();
        self.folded.clear();
        self.folded_receipts.clear();
        self.folded_receipt_order.clear();
        self.unkeyed_seq = 0;
    }

    fn has_key(&self, key: &str) -> bool {
        self.active_calls.contains_key(key) || self.folded_receipts.contains_key(key)
    }

    fn rename_key(&mut self, old_key: &str, new_key: &str) {
        if old_key == new_key {
            return;
        }
        if let Some(old_entry) = self.active_calls.remove(old_key) {
            self.active_order.retain(|k| k != old_key);
            if !self.active_calls.contains_key(new_key) {
                self.active_calls.insert(new_key.to_string(), old_entry);
                self.active_order.push_back(new_key.to_string());
            }
        }
        if let Some(old_receipt) = self.folded_receipts.remove(old_key) {
            self.folded_receipt_order.retain(|k| k != old_key);
            if !self.folded_receipts.contains_key(new_key) {
                self.folded_receipts.insert(new_key.to_string(), old_receipt);
                self.folded_receipt_order.push_back(new_key.to_string());
            }
        }
    }

    fn record(
        &mut self,
        key: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        output_tokens: i64,
        duration_secs: f64,
    ) {
        if output_tokens <= 0 || !duration_secs.is_finite() || duration_secs <= 0.0 {
            return;
        }
        let dur = duration_secs.clamp(0.5, 900.0);
        let model_clean = model.map(str::trim).unwrap_or("").to_string();
        let effort_clean = effort.map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_string());
        let call_key = match key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => k.to_string(),
            None => {
                self.unkeyed_seq += 1;
                format!("__u{}", self.unkeyed_seq)
            }
        };
        let entry =
            TurnCallEntry { model: model_clean, effort: effort_clean, output_tokens, duration_secs: dur };
        if let Some(prev) = self.active_calls.get_mut(&call_key) {
            *prev = entry;
            return;
        }
        if let Some(receipt) = self.folded_receipts.get_mut(&call_key) {
            let new_out = receipt.output_tokens.max(output_tokens);
            let d_out = new_out - receipt.output_tokens;
            if d_out > 0 {
                receipt.output_tokens = new_out;
                let bkey = (receipt.model.clone(), receipt.effort.clone());
                if let Some(bucket) = self.folded.get_mut(&bkey) {
                    bucket.output_tokens = bucket.output_tokens.saturating_add(d_out);
                    let call_spd = new_out as f64 / receipt.duration_secs;
                    if call_spd > bucket.max_call_tok_s {
                        bucket.max_call_tok_s = call_spd;
                    }
                }
            }
            return;
        }
        self.active_calls.insert(call_key.clone(), entry);
        self.active_order.push_back(call_key);
        while self.active_calls.len() > MAX_TURN_ACTIVE_CALL_KEYS {
            if let Some(oldest_key) = self.active_order.pop_front() {
                if let Some(old) = self.active_calls.remove(&oldest_key) {
                    let bkey = (old.model.clone(), old.effort.clone());
                    let call_spd = old.output_tokens as f64 / old.duration_secs;
                    let can_insert_bucket =
                        self.folded.contains_key(&bkey) || self.folded.len() < MAX_TURN_FOLDED_BUCKETS;
                    if can_insert_bucket {
                        let bucket = self.folded.entry(bkey).or_insert_with(|| TurnModelLlmBucket {
                            model: old.model.clone(),
                            effort: old.effort.clone(),
                            output_tokens: 0,
                            duration_secs: 0.0,
                            sample_count: 0,
                            max_call_tok_s: 0.0,
                        });
                        bucket.output_tokens = bucket.output_tokens.saturating_add(old.output_tokens);
                        bucket.duration_secs += old.duration_secs;
                        bucket.sample_count += 1;
                        if call_spd > bucket.max_call_tok_s {
                            bucket.max_call_tok_s = call_spd;
                        }
                    }
                    if !oldest_key.starts_with("__u") {
                        self.folded_receipts.insert(oldest_key.clone(), old);
                        self.folded_receipt_order.push_back(oldest_key);
                        while self.folded_receipts.len() > MAX_TURN_FOLDED_RECEIPTS {
                            if let Some(stale_k) = self.folded_receipt_order.pop_front() {
                                self.folded_receipts.remove(&stale_k);
                            } else {
                                break;
                            }
                        }
                    }
                }
            } else {
                break;
            }
        }
    }

    fn totals(&self) -> (i64, f64, Vec<TurnModelLlmBucket>) {
        let mut merged = self.folded.clone();
        for c in self.active_calls.values() {
            let bkey = (c.model.clone(), c.effort.clone());
            let call_spd = c.output_tokens as f64 / c.duration_secs;
            let bucket = merged.entry(bkey).or_insert_with(|| TurnModelLlmBucket {
                model: c.model.clone(),
                effort: c.effort.clone(),
                output_tokens: 0,
                duration_secs: 0.0,
                sample_count: 0,
                max_call_tok_s: 0.0,
            });
            bucket.output_tokens = bucket.output_tokens.saturating_add(c.output_tokens);
            bucket.duration_secs += c.duration_secs;
            bucket.sample_count += 1;
            if call_spd > bucket.max_call_tok_s {
                bucket.max_call_tok_s = call_spd;
            }
        }
        let mut total_out = 0i64;
        let mut total_secs = 0.0f64;
        let mut buckets = Vec::new();
        for b in merged.into_values() {
            total_out = total_out.saturating_add(b.output_tokens);
            total_secs += b.duration_secs;
            if !b.model.is_empty() && b.output_tokens > 0 && b.duration_secs >= 0.5 {
                buckets.push(b);
            }
        }
        (total_out, total_secs, buckets)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurn {
    pub provider_id: String,
    pub instance_label: String,
    pub session_id: String,
    pub turn_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub service_tier: Option<String>,
    pub project_name: Option<String>,
    pub title: Option<String>,
    pub codex_home: Option<String>,
    pub started_at: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
    pub input_tokens: Option<i64>,
    pub cached_input_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: i64,
    pub elapsed_seconds: f64,
    pub completed: bool,
    pub interrupted: bool,
    pub stale: bool,
    pub first_token_seconds: Option<f64>,
    /// Whole-turn average (output / wall time including tools & waits).
    pub turn_avg_tok_s: Option<f64>,
    /// Most recent pure LLM response speed (tool execution excluded).
    pub last_response_tok_s: Option<f64>,
    /// This session's effective contribution to the global 30s sliding window (`confirmed + estimated`).
    pub window_tok_s: f64,
    /// Confirmed (recorded log) contribution to the global 30s sliding window.
    #[serde(default)]
    pub confirmed_tok_s: f64,
    /// Bounded disjoint in-flight estimated contribution while actively generating.
    #[serde(default)]
    pub estimated_tok_s: f64,
    /// Total output tokens across completed pure-LLM calls in this turn (for weighted model speed).
    #[serde(default)]
    pub turn_llm_output_tokens: i64,
    /// Total pure-LLM duration seconds across completed calls in this turn (for weighted model speed).
    #[serde(default)]
    pub turn_llm_duration_secs: f64,
    /// Per-(model, effort) breakdown of pure-LLM calls in this turn so mid-turn model switches
    /// never attribute one model's calls to another.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_model_buckets: Vec<TurnModelLlmBucket>,
    /// "generating" | "tools" | "completed" | "interrupted" | "stale" | "idle"
    pub phase: String,
    pub cache_hit_percent: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct ScanSnapshot {
    pub captured_at: DateTime<Utc>,
    pub turns: Vec<ConversationTurn>,
    pub live_rate: LiveOutputRate,
    pub scanned_bytes: u64,
    pub active_files: usize,
}

#[derive(Default)]
struct RateInputs {
    samples: Vec<ResponseSample>,
    folded: Vec<FoldedContribution>,
}

impl RateInputs {
    fn extend(&mut self, samples: &[ResponseSample], overflow: &mut FoldedWindow, now: DateTime<Utc>) {
        let cutoff = now - Duration::minutes(30);
        self.samples.extend(samples.iter().filter(|s| s.end >= cutoff).cloned());
        if let (Some(latest), Some(points)) = (samples.last(), overflow.evaluate(now)) {
            self.folded.push(FoldedContribution {
                provider: latest.provider_id.clone(),
                session: latest.session_id.clone(),
                points,
            });
        }
    }
}

// Keep the latest 64 for reference speeds even when sparse. Never discard
// a contribution still visible in the 30s window or any of the 60 chart points.
fn record_sample(
    samples: &mut Vec<ResponseSample>,
    overflow: &mut FoldedWindow,
    tracker: &mut TurnLlmTracker,
    sample: ResponseSample,
    effort: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    let Some((start, end)) = normalize_sample_window(sample.start, sample.end, sample.output_tokens, now)
    else {
        return false;
    };
    let mut sample = ResponseSample { start, end, ..sample };
    if let Some(key) = &sample.sample_key {
        if let Some(pos) = samples.iter().rposition(|s| s.sample_key.as_ref() == Some(key)) {
            let old = samples.remove(pos);
            sample.output_tokens = sample.output_tokens.max(old.output_tokens);
            sample.model = sample.model.or(old.model);
        }
    }
    tracker.record(
        sample.sample_key.as_deref(),
        sample.model.as_deref(),
        effort,
        sample.output_tokens,
        sample.duration_secs(),
    );
    let pos = samples.partition_point(|s| s.end <= end);
    samples.insert(pos, sample);
    let cutoff = now - Duration::seconds(SAMPLE_HORIZON_SECS);
    let excess = samples.len().saturating_sub(REFERENCE_SAMPLES);
    let expired = samples[..excess].partition_point(|s| s.end <= cutoff);
    samples.drain(..expired);
    if samples.len() > MAX_TURN_FOLDED_RECEIPTS + MAX_TURN_ACTIVE_CALL_KEYS {
        overflow.add(&samples.remove(0), now);
    }
    true
}

/// Unified, bounded, incremental session log scanner for Codex, AGY, Claude Code, and Grok.
/// Reads each active log incrementally from its byte offset (zero full-file rescans, tiny memory).
pub struct UnifiedConversationScanner {
    codex: HashMap<PathBuf, CodexFileState>,
    agy: HashMap<PathBuf, AgyFileState>,
    claude: HashMap<PathBuf, ClaudeFileState>,
    grok: HashMap<PathBuf, GrokSessionCache>,
    codex_last_sweep: Option<DateTime<Utc>>,
    codex_sweep_cursor: usize,
    codex_len_probe: HashMap<PathBuf, u64>,
    /// Active/recently-active tail candidates discovered while all 16 extra slots were occupied,
    /// retried on subsequent sweeps as soon as an idle extra slot becomes available.
    codex_pending_active: HashSet<PathBuf>,
    codex_pending_order: VecDeque<PathBuf>,
    last_recorded_response_at: Option<DateTime<Utc>>,
    pub total_scanned_bytes: u64,
}

impl Default for UnifiedConversationScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl UnifiedConversationScanner {
    pub fn new() -> Self {
        Self {
            codex: HashMap::new(),
            agy: HashMap::new(),
            claude: HashMap::new(),
            grok: HashMap::new(),
            codex_last_sweep: None,
            codex_sweep_cursor: 0,
            codex_len_probe: HashMap::new(),
            codex_pending_active: HashSet::new(),
            codex_pending_order: VecDeque::new(),
            last_recorded_response_at: None,
            total_scanned_bytes: 0,
        }
    }

    pub fn refresh(&mut self, paths: &AppPaths, now: DateTime<Utc>) -> ScanSnapshot {
        let mut turns = Vec::new();
        let mut samples = RateInputs::default();
        let mut live_sessions = Vec::new();

        self.scan_codex(paths, now, &mut turns, &mut samples, &mut live_sessions);
        self.scan_agy(paths, now, &mut turns, &mut samples, &mut live_sessions);
        self.scan_claude(paths, now, &mut turns, &mut samples, &mut live_sessions);
        self.scan_grok(paths, now, &mut turns, &mut samples, &mut live_sessions);

        let mut live_rate = compute_rate_with_history(&samples.samples, &live_sessions, &samples.folded, now);

        // Keep reported `latest_response_at` monotonic within the active 30s window even across
        // intermediate empty-window ticks (retain high-water mark until it actually ages out).
        let window_start = now - Duration::seconds(RATE_WINDOW_SECONDS);
        let active_hwm = self.last_recorded_response_at.filter(|&prev| prev >= window_start && prev <= now);
        match (active_hwm, live_rate.latest_response_at) {
            (Some(prev), Some(curr)) => {
                let mono = prev.max(curr);
                live_rate.latest_response_at = Some(mono);
                self.last_recorded_response_at = Some(mono);
            }
            (None, Some(curr)) => {
                self.last_recorded_response_at = Some(curr);
            }
            (Some(prev), None) => {
                // Keep contract (`None` when no response overlaps current window),
                // but preserve high-water mark until `prev < window_start`.
                self.last_recorded_response_at = Some(prev);
            }
            (None, None) => {
                self.last_recorded_response_at = None;
            }
        }

        // Join computed sliding-window rates onto each conversation row.
        // Never borrow an older turn's `last_response_tok_s` into a newer turn (not even at 0ms gap),
        // and never overwrite a parser-resolved current-turn speed!
        let rate_by_key: HashMap<_, _> =
            live_rate.sessions.iter().map(|s| ((s.provider_id.as_str(), s.session_id.as_str()), s)).collect();

        for turn in &mut turns {
            if let Some(rate) = rate_by_key.get(&(turn.provider_id.as_str(), turn.session_id.as_str())) {
                turn.window_tok_s = rate.window_tok_s;
                turn.confirmed_tok_s = rate.confirmed_tok_s;
                turn.estimated_tok_s = rate.estimated_tok_s;
                if turn.last_response_tok_s.is_none()
                    && rate.last_response_turn_id.as_deref() == Some(turn.turn_id.as_str())
                    && rate.last_response_at.is_some_and(|at| at >= turn.started_at)
                {
                    turn.last_response_tok_s = rate.last_response_tok_s;
                }
                if !turn.completed && !turn.interrupted && rate.phase != "idle" {
                    turn.phase.clone_from(&rate.phase);
                    turn.stale = false;
                }
            }
        }

        turns.sort_by(|a, b| {
            let a_active = a.phase == "generating" || a.phase == "tools" || a.window_tok_s > 0.0;
            let b_active = b.phase == "generating" || b.phase == "tools" || b.window_tok_s > 0.0;
            b_active
                .cmp(&a_active)
                .then_with(|| b.window_tok_s.total_cmp(&a.window_tok_s))
                .then_with(|| b.observed_at.cmp(&a.observed_at))
        });

        let active_files = self.codex.len() + self.agy.len() + self.claude.len() + self.grok.len();
        ScanSnapshot {
            captured_at: now,
            turns,
            live_rate,
            scanned_bytes: self.total_scanned_bytes,
            active_files,
        }
    }

    // ─────────────────────────── CODEX ───────────────────────────

    fn scan_codex(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut RateInputs,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let homes = paths.discover_codex_homes();
        let cutoff = now - Duration::days(7);
        let recent_48h = now - Duration::hours(48);
        let mut candidates: Vec<(PathBuf, PathBuf, std::time::SystemTime, u64)> = Vec::new();

        for home in &homes {
            let sessions_dir = home.join("sessions");
            collect_recent_jsonl(&sessions_dir, cutoff, Some(recent_48h), 4, &mut |p, mtime, len| {
                candidates.push((home.clone(), p, mtime, len));
            });
        }
        // Sort newest first; prioritize active tracked sessions so idle completed files never starve them!
        candidates.sort_by(|a, b| b.2.cmp(&a.2));
        let mut selected: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut seen = HashSet::new();
        for (home, path, _, _) in &candidates {
            if selected.len() >= MAX_SESSIONS_PER_PROVIDER {
                break;
            }
            if seen.insert(path.clone()) {
                selected.push((home.clone(), path.clone()));
            }
        }
        let max_selected = MAX_SESSIONS_PER_PROVIDER + 16;
        let base_selected = selected.len();
        let active_cutoff = now - Duration::minutes(30);
        let mut tracked_list: Vec<(bool, DateTime<Utc>, PathBuf, PathBuf)> = self
            .codex
            .iter()
            .filter(|(p, st)| !seen.contains(*p) && st.last_activity >= active_cutoff && p.exists())
            .map(|(p, st)| {
                let is_active = st.ended_at.is_none()
                    && matches!(st.phase.as_str(), "generating" | "tools")
                    && (now - st.last_activity).num_seconds() <= RUNNING_STALE_SECONDS;
                (is_active, st.last_activity, st.codex_home.clone(), p.clone())
            })
            .collect();
        tracked_list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut tracked_extra_is_active: Vec<bool> = Vec::new();
        for (is_active, _, home, path) in tracked_list {
            if selected.len() >= max_selected {
                break;
            }
            if seen.insert(path.clone()) {
                selected.push((home, path));
                tracked_extra_is_active.push(is_active);
            }
        }

        // Rotating bounded sweep (cold start + every 10s, <=64 probes/sweep) across ALL candidates beyond
        // top-24 so long-lived open rollouts with frozen NTFS directory mtimes are always discovered fairly.
        let do_sweep = self.codex_last_sweep.is_none()
            || self.codex_last_sweep.is_some_and(|prev| (now - prev).num_seconds() >= 10);
        let tail_candidates = if candidates.len() > MAX_SESSIONS_PER_PROVIDER {
            &candidates[MAX_SESSIONS_PER_PROVIDER..]
        } else {
            &[]
        };
        if do_sweep {
            self.codex_last_sweep = Some(now);
            let total_tail = tail_candidates.len();
            if total_tail == 0 {
                self.codex_sweep_cursor = 0;
                self.codex_len_probe.clear();
                self.codex_pending_active.clear();
                self.codex_pending_order.clear();
            } else {
                let tail_home_by_path: HashMap<&PathBuf, &PathBuf> =
                    tail_candidates.iter().map(|(home, path, _, _)| (path, home)).collect();

                // Completed files may fill spare slots but never consume an active
                // reservation or enter the deferred queue.
                let mut admit = |home: &PathBuf, path: &PathBuf, active: bool, seen: &mut HashSet<PathBuf>| {
                    if selected.len() < max_selected {
                        selected.push((home.clone(), path.clone()));
                        tracked_extra_is_active.push(active);
                    } else if let Some(slot) =
                        tracked_extra_is_active.iter().rposition(|&busy| !busy).filter(|_| active)
                    {
                        let entry = &mut selected[base_selected + slot];
                        seen.remove(&entry.1);
                        *entry = (home.clone(), path.clone());
                        tracked_extra_is_active[slot] = true;
                    } else {
                        return false;
                    }
                    seen.insert(path.clone());
                    true
                };
                self.codex_pending_order.retain(|path| {
                    let deferred = !seen.contains(path)
                        && tail_home_by_path.get(path).is_some_and(|home| !admit(home, path, true, &mut seen));
                    if !deferred {
                        self.codex_pending_active.remove(path);
                    }
                    deferred
                });

                let start_idx = self.codex_sweep_cursor % total_tail;
                let probe_budget = total_tail.min(64);
                let mut probed = 0usize;
                let mut steps_walked = 0usize;
                for step in 0..total_tail {
                    if probed >= probe_budget {
                        break;
                    }
                    steps_walked = step + 1;
                    let idx = (start_idx + step) % total_tail;
                    let (home, path, _mtime, dir_len) = &tail_candidates[idx];
                    if seen.contains(path) {
                        continue;
                    }
                    probed += 1;
                    let Ok(mut f) = File::open(path) else {
                        continue;
                    };
                    let Ok(live_len) = f.seek(SeekFrom::End(0)) else {
                        continue;
                    };
                    let prev_len = self.codex_len_probe.insert(path.clone(), live_len);
                    let grew = prev_len.is_some_and(|p| live_len > p);
                    let ntfs_lagged = live_len > *dir_len;
                    let probe = if live_len > 0 && (prev_len.is_none() || grew || ntfs_lagged) {
                        let (event, bytes) = codex_tail_event(&mut f, live_len);
                        self.total_scanned_bytes += bytes;
                        if event.is_none() {
                            self.codex_len_probe.remove(path);
                        }
                        event
                    } else {
                        None
                    };
                    if grew || ntfs_lagged || probe.is_some_and(|(ts, _)| ts >= active_cutoff) {
                        let active = !probe.is_some_and(|(_, finished)| finished);
                        if admit(home, path, active, &mut seen) {
                            self.codex_pending_active.remove(path);
                        } else if active && self.codex_pending_active.insert(path.clone()) {
                            self.codex_pending_order.push_back(path.clone());
                            while self.codex_pending_active.len() > MAX_PENDING_ACTIVE_PATHS {
                                if let Some(stale_p) = self.codex_pending_order.pop_front() {
                                    self.codex_pending_active.remove(&stale_p);
                                    // Restore future re-probe eligibility when rotating sweep revisits evicted path!
                                    self.codex_len_probe.remove(&stale_p);
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }
                self.codex_sweep_cursor = (start_idx + steps_walked.max(1)) % total_tail;
                let tail_set: HashSet<&PathBuf> = tail_candidates.iter().map(|(_, p, _, _)| p).collect();
                self.codex_len_probe.retain(|k, _| tail_set.contains(k));
                self.codex_pending_active.retain(|k| tail_set.contains(k));
                self.codex_pending_order.retain(|k| self.codex_pending_active.contains(k));
            }
        }

        let active_paths: HashSet<PathBuf> = selected.iter().map(|(_, p)| p.clone()).collect();
        self.codex.retain(|k, _| active_paths.contains(k));

        for (idx_home, (home, path)) in selected.into_iter().enumerate() {
            let instance_num = homes.iter().position(|h| h == &home).map(|i| i + 1).unwrap_or(idx_home + 1);
            let label = if homes.len() > 1 { format!("Codex · {instance_num}") } else { "Codex".to_string() };
            let state = self
                .codex
                .entry(path.clone())
                .or_insert_with(|| CodexFileState::new(codex_session_id(&path), home.clone(), label.clone()));
            state.instance_label = label;
            self.total_scanned_bytes += state.poll_file(&path, now);
            if let Some(turn) = state.to_turn(now) {
                turns.push(turn);
            }
            if let Some(ls) = state.to_live_session(now) {
                live_sessions.push(ls);
            }
            samples.extend(&state.samples, &mut state.overflow, now);
        }
    }

    // ─────────────────────────── AGY ───────────────────────────

    fn scan_agy(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut RateInputs,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let brain = paths.agy_dir.join("brain");
        let Ok(entries) = fs::read_dir(&brain) else {
            return;
        };
        let cutoff = now - Duration::days(7);
        let mut candidates: Vec<(String, PathBuf, std::time::SystemTime)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let conv_id = entry.file_name().to_string_lossy().to_string();
            let transcript = p.join(".system_generated").join("logs").join("transcript.jsonl");
            if let Ok(meta) = fs::metadata(&transcript) {
                if meta.len() > 0 {
                    if let Ok(mt) = meta.modified() {
                        let dt: DateTime<Utc> = mt.into();
                        if dt >= cutoff {
                            candidates.push((conv_id, transcript, mt));
                        }
                    }
                }
            }
        }
        candidates.sort_by(|a, b| b.2.cmp(&a.2));
        candidates.truncate(MAX_SESSIONS_PER_PROVIDER);

        let keep: HashSet<PathBuf> = candidates.iter().map(|(_, p, _)| p.clone()).collect();
        self.agy.retain(|k, _| keep.contains(k));

        for (conv_id, path, _) in candidates {
            let state = self.agy.entry(path.clone()).or_insert_with(|| AgyFileState::new(conv_id));
            self.total_scanned_bytes += state.poll_file(&path, now);
            if let Some(turn) = state.to_turn(now) {
                turns.push(turn);
            }
            if let Some(ls) = state.to_live_session(now) {
                live_sessions.push(ls);
            }
            samples.extend(&state.samples, &mut state.overflow, now);
        }
    }

    // ─────────────────────────── CLAUDE ───────────────────────────

    fn scan_claude(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut RateInputs,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let projects = paths.claude_dir.join("projects");
        let cutoff = now - Duration::days(14);
        let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
        collect_recent_jsonl(&projects, cutoff, None, 2, &mut |p, mt, _| {
            candidates.push((p, mt));
        });
        candidates.sort_by(|a, b| b.1.cmp(&a.1));
        candidates.truncate(MAX_SESSIONS_PER_PROVIDER);

        let keep: HashSet<PathBuf> = candidates.iter().map(|(p, _)| p.clone()).collect();
        self.claude.retain(|k, _| keep.contains(k));

        for (path, _) in candidates {
            let sid = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if sid.is_empty() {
                continue;
            }
            let state = self.claude.entry(path.clone()).or_insert_with(|| ClaudeFileState::new(sid));
            self.total_scanned_bytes += state.poll_file(&path, now);
            if let Some(turn) = state.to_turn(now) {
                turns.push(turn);
            }
            if let Some(ls) = state.to_live_session(now) {
                live_sessions.push(ls);
            }
            samples.extend(&state.samples, &mut state.overflow, now);
        }
    }

    // ─────────────────────────── GROK ───────────────────────────

    fn scan_grok(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut RateInputs,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let sessions_dir = paths.grok_dir.join("sessions");
        let Ok(entries) = fs::read_dir(&sessions_dir) else {
            return;
        };
        let cutoff = now - Duration::days(14);
        let mut candidates: Vec<(String, PathBuf, DateTime<Utc>)> = Vec::new();
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let mut latest: Option<DateTime<Utc>> = None;
            for name in ["summary.json", "usage.json", "updates.jsonl"] {
                if let Ok(meta) = fs::metadata(dir.join(name)) {
                    if let Ok(mt) = meta.modified() {
                        let dt: DateTime<Utc> = mt.into();
                        if latest.is_none_or(|p| dt > p) {
                            latest = Some(dt);
                        }
                    }
                }
            }
            if let Some(dt) = latest {
                if dt >= cutoff {
                    let sid = entry.file_name().to_string_lossy().to_string();
                    candidates.push((sid, dir, dt));
                }
            }
        }
        candidates.sort_by(|a, b| b.2.cmp(&a.2));
        candidates.truncate(MAX_SESSIONS_PER_PROVIDER);

        let keep: HashSet<PathBuf> = candidates.iter().map(|(_, p, _)| p.clone()).collect();
        self.grok.retain(|k, _| keep.contains(k));

        for (sid, dir, latest_dt) in candidates {
            let stamp = grok_dir_stamp(&dir);
            let prev_phase_hint = self.grok.get(&dir).and_then(|c| {
                c.live
                    .as_ref()
                    .and_then(|ls| ls.phase_started_at.map(|ps| (ls.phase.clone(), ps, ls.last_activity)))
            });
            let cached = self.grok.get(&dir);
            if cached.is_none_or(|c| c.stamp != stamp) {
                let parsed = parse_grok_dir(&sid, &dir, latest_dt, now, prev_phase_hint);
                self.grok.insert(
                    dir.clone(),
                    GrokSessionCache { stamp, turn: parsed.0, samples: parsed.1, live: parsed.2 },
                );
            }
            if let Some(c) = self.grok.get(&dir) {
                if let Some(mut t) = c.turn.clone() {
                    if !t.completed && (now - t.observed_at).num_seconds() > RUNNING_STALE_SECONDS {
                        t.stale = true;
                        t.phase = "stale".into();
                    }
                    turns.push(t);
                }
                if let Some(ls) = &c.live {
                    if (now - ls.last_activity).num_seconds() <= LIVE_HISTORY_RETENTION_SECONDS {
                        live_sessions.push(ls.clone());
                    }
                }
                let retain_from = now - Duration::minutes(30);
                for s in &c.samples {
                    if s.end >= retain_from {
                        samples.samples.push(s.clone());
                    }
                }
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// CODEX INCREMENTAL PARSER (FIXED: uses token_usage_record + accurate phases!)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
struct CodexAppliedResponse {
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

struct CodexFileState {
    session_id: String,
    codex_home: PathBuf,
    instance_label: String,
    cursor: JsonlCursor,
    project_name: Option<String>,
    title: Option<String>,
    service_tier: Option<String>,
    turn_id: Option<String>,
    turn_seq: u64,
    model: Option<String>,
    effort: Option<String>,
    started_at: Option<DateTime<Utc>>,
    observed_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
    interrupted: bool,
    first_token_secs: Option<f64>,
    turn_input: i64,
    turn_cached: i64,
    turn_cache_write: i64,
    turn_output: i64,
    prev_total_tokens: Option<i64>,
    prev_output_tokens: Option<i64>,
    prev_input_tokens: Option<i64>,
    prev_cached_tokens: Option<i64>,
    /// True once `token_usage_record` is seen in this session so subsequent `token_count`
    /// emitted AFTER tool execution never overwrites exact LLM end timing or inverts phase!
    saw_usage_record: bool,
    /// Start of the current in-flight LLM API call (set on task_started / user_message / *_output).
    llm_call_start: Option<DateTime<Utc>>,
    /// True when `llm_call_start` was inferred from a mid-call `response_item` rather than an authoritative boundary.
    llm_call_start_inferred: bool,
    /// True when `phase_started_at` was set from the same mid-call inference and should be tightened by exact `started_at_ms`.
    phase_started_inferred: bool,
    /// Earliest LLM item start (`Reasoning`/`AgentMessage`) observed for the current in-flight call.
    first_item_start: Option<DateTime<Utc>>,
    /// Active blocking tool call IDs waiting for their `*_output` before the next LLM call starts.
    pending_tool_calls: HashSet<String>,
    /// True only after a response finishes with pending tool calls (prevents sibling reasoning/message
    /// items inside the SAME response from prematurely wiping `pending_tool_calls`).
    awaiting_tool_outputs: bool,
    /// Most recently completed `response_id` in the current turn.
    last_completed_response_id: Option<String>,
    /// Bounded usage & original attribution per `response_id` in the current turn (for idempotent replay dedup).
    applied_response_usage: HashMap<String, CodexAppliedResponse>,
    applied_response_order: VecDeque<String>,
    /// Bounded recent `response_id` set across turns so cross-turn late replays never corrupt state.
    seen_response_ids: HashSet<String>,
    seen_response_order: VecDeque<String>,
    /// Bounded per-turn pure-LLM call tracker (per model & effort).
    turn_llm: TurnLlmTracker,
    phase: String,
    phase_started_at: Option<DateTime<Utc>>,
    last_activity: DateTime<Utc>,
    samples: Vec<ResponseSample>,
    overflow: FoldedWindow,
}

impl CodexFileState {
    fn new(session_id: String, codex_home: PathBuf, instance_label: String) -> Self {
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

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((mut file, len)) = JsonlCursor::open(path) else { return 0 };
        if len < self.cursor.offset {
            self.reset_state();
        }
        if self.cursor.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            // Read head 16 KiB for session_meta cwd/title before jumping to tail.
            let _ = file.seek(SeekFrom::Start(0));
            let mut head = vec![0u8; 16384];
            if let Ok(n) = file.read(&mut head) {
                for line in head[..n].split(|&b| b == b'\n') {
                    self.process_meta_only(line);
                }
            }
        }
        let mut cursor = std::mem::take(&mut self.cursor);
        let scanned = cursor.read(file, len, |line| self.process_line(line, now));
        self.cursor = cursor;
        scanned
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
                            let prev = self.applied_response_usage.get_mut(rid).unwrap();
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
            } else if kind == "reasoning"
                || kind.ends_with("_call")
                || (kind == "message" && role == "assistant")
            {
                if kind.ends_with("_call") {
                    if self.awaiting_tool_outputs {
                        // A brand-new LLM response started emitting calls before an old output arrived.
                        self.pending_tool_calls.clear();
                        self.awaiting_tool_outputs = false;
                    }
                    if let Some(cid) = call_id {
                        self.pending_tool_calls.insert(cid.to_string());
                    }
                } else if self.awaiting_tool_outputs {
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

    fn push_sample(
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

    fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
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

    fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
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

// ═══════════════════════════════════════════════════════════════════════
// AGY INCREMENTAL PARSER (FIXED: incremental offset, single-step elapsed, no sample loss!)
// ═══════════════════════════════════════════════════════════════════════

struct PendingAgyPlanner {
    step: i64,
    start: DateTime<Utc>,
    output: i64,
    model: Option<String>,
    has_tc: bool,
    status: Option<String>,
    /// Gap ceiling locked at parse time so a rejected cold-start gap never resurrects on a later live poll.
    max_gap_secs: i64,
    /// True once resolved OR permanently rejected (prevents resurrection on subsequent polls).
    settled: bool,
}

#[derive(Debug, Clone)]
enum AgyStepOutcome {
    Resolved { start: DateTime<Utc>, end: DateTime<Utc>, model: Option<String> },
    Rejected,
}

struct AgyFileState {
    conv_id: String,
    cursor: JsonlCursor,
    last_poll_at: Option<DateTime<Utc>>,
    title: Option<String>,
    model: Option<String>,
    turn_id: String,
    user_step: Option<i64>,
    has_user_input: bool,
    turn_start: Option<DateTime<Utc>>,
    last_event_at: Option<DateTime<Utc>>,
    last_resolved_end: Option<DateTime<Utc>>,
    phase: String,
    phase_started_at: Option<DateTime<Utc>>,
    turn_raw_in: i64,
    turn_cache_read: i64,
    turn_cache_create: i64,
    turn_out: i64,
    applied_step_usage: HashMap<i64, (i64, i64, i64, i64)>,
    applied_step_order: VecDeque<i64>,
    /// Per-step terminal outcomes (Resolved or Rejected) in the current turn so replayed DONE steps
    /// never overwrite their original end timestamp or resurrect a permanently rejected idle gap.
    step_outcomes: HashMap<i64, AgyStepOutcome>,
    turn_llm: TurnLlmTracker,
    /// Pending PLANNER_RESPONSE waiting for next step timestamp or mtime resolution.
    pending_planner: Option<PendingAgyPlanner>,
    samples: Vec<ResponseSample>,
    overflow: FoldedWindow,
}

impl AgyFileState {
    fn new(conv_id: String) -> Self {
        Self {
            conv_id,
            cursor: JsonlCursor::default(),
            last_poll_at: None,
            title: None,
            model: None,
            turn_id: "turn-0".into(),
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
        *self = Self::new(cid);
    }

    fn latest_observed_at(&self) -> Option<DateTime<Utc>> {
        match (self.last_resolved_end, self.last_event_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((mut file, len)) = JsonlCursor::open(path) else { return 0 };
        if len < self.cursor.offset {
            self.reset_state();
        }
        let file_mtime =
            file.metadata().and_then(|m| m.modified()).map(DateTime::<Utc>::from).unwrap_or(now).min(now);
        if self.cursor.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            let _ = file.seek(SeekFrom::Start(0));
            // Read head 16 KiB for initial USER_INPUT title (stripping any UTF-8 BOM).
            let mut head = vec![0u8; 16384];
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
        if scanned > 0 {
            self.flush_pending_planner(file_mtime, now);
        }
        self.last_poll_at = Some(now);
        scanned
    }

    fn flush_pending_planner(&mut self, file_mtime: DateTime<Utc>, now: DateTime<Utc>) {
        let mut resolved: Option<(i64, DateTime<Utc>, DateTime<Utc>, i64, Option<String>)> = None;
        let mut rejected_step: Option<i64> = None;
        if let Some(ref mut p) = self.pending_planner {
            if p.settled {
                return;
            }
            let done = p.status.as_deref().is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("DONE"));
            let cand_end = file_mtime.min(now);
            if done && p.output > 0 && cand_end >= p.start {
                let gap = (cand_end - p.start).num_seconds();
                if gap <= p.max_gap_secs {
                    let end = if cand_end == p.start {
                        (p.start + Duration::milliseconds(500)).min(now)
                    } else {
                        cand_end
                    };
                    p.settled = true;
                    self.last_resolved_end = Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                    if p.has_tc {
                        self.phase_started_at = Some(end);
                    }
                    resolved = Some((p.step, p.start, end, p.output, p.model.clone()));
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
        if let Some((step, start, end, out, model)) = resolved {
            self.step_outcomes.insert(step, AgyStepOutcome::Resolved { start, end, model: model.clone() });
            self.upsert_sample(step, start, end, out, model, now);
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
                } else {
                    break;
                }
            }
        }
        (prev_out, new_out)
    }

    fn process_line(&mut self, line: &[u8], file_mtime: DateTime<Utc>, now: DateTime<Utc>, is_live_poll: bool) {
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
            let (prior, current) = self.apply_step_usage_deltas(
                step,
                json_i64(&root, "input_tokens").unwrap_or(0),
                json_i64(&root, "cache_read_tokens").unwrap_or(0),
                json_i64(&root, "cache_creation_tokens").unwrap_or(0),
                json_i64(&root, "output_tokens").unwrap_or(0),
            );
            output = current;
            if let Some(outcome) = self.step_outcomes.get(&step) {
                if let AgyStepOutcome::Resolved { start, end, model } = outcome {
                    if current > prior {
                        self.upsert_sample(step, *start, *end, current, model.clone(), now);
                        if let Some(p) = self.pending_planner.as_mut().filter(|p| p.step == step) {
                            p.output = current;
                        }
                    }
                }
                return;
            }
        }

        // Resolve a previous pending PLANNER_RESPONSE cleanly (different step or new event) without
        // resurrecting rejected idle gaps or letting same-step replays spoof a tool boundary.
        if let Some(p) = self.pending_planner.take_if(|_| !same_step) {
            let p_done = p.status.as_deref().is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("DONE"));
            if p.output > 0 {
                if p.has_tc && ev_type != "USER_INPUT" && step != p.step {
                    // Exact end of tool-emitting PLANNER_RESPONSE is the immediately following tool step's created_at.
                    if let Some(next_ts) = created {
                        if next_ts >= p.start && (next_ts - p.start).num_seconds() <= 900 {
                            let end = if next_ts == p.start {
                                p.start + Duration::milliseconds(500)
                            } else {
                                next_ts
                            };
                            self.last_resolved_end =
                                Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                            self.step_outcomes.insert(
                                p.step,
                                AgyStepOutcome::Resolved { start: p.start, end, model: p.model.clone() },
                            );
                            self.upsert_sample(p.step, p.start, end, p.output, p.model, now);
                        }
                    }
                } else if !p.has_tc && !p.settled && p_done {
                    let cand_end = created.map(|t| t.min(file_mtime)).unwrap_or(file_mtime).min(now);
                    if cand_end >= p.start {
                        if (cand_end - p.start).num_seconds() <= p.max_gap_secs {
                            let end = if cand_end == p.start {
                                (p.start + Duration::milliseconds(500)).min(now)
                            } else {
                                cand_end
                            };
                            self.last_resolved_end =
                                Some(self.last_resolved_end.map_or(end, |prev| prev.max(end)));
                            self.step_outcomes.insert(
                                p.step,
                                AgyStepOutcome::Resolved { start: p.start, end, model: p.model.clone() },
                            );
                            self.upsert_sample(p.step, p.start, end, p.output, p.model, now);
                        } else {
                            self.step_outcomes.insert(p.step, AgyStepOutcome::Rejected);
                        }
                    }
                }
            }
        }

        if let Some(ts) = created {
            self.turn_start.get_or_insert(ts);
            if self.last_event_at.is_none_or(|p| ts > p) {
                self.last_event_at = Some(ts);
            }
        }

        if ev_type == "USER_INPUT" {
            self.user_step = step_index;
            self.has_user_input = true;
            self.turn_id = format!("turn-{step}");
            self.turn_start = created;
            self.last_resolved_end = created;
            self.phase = "generating".into();
            self.phase_started_at = created;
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
            if let Some(m) = non_empty_str(&root, "model") {
                self.model = Some(m.to_owned());
            }
            let has_tools = root.get("tool_calls").is_some_and(|v| {
                v.as_array().is_some_and(|a| !a.is_empty()) || v.as_object().is_some_and(|o| !o.is_empty())
            });
            let done = status.as_deref().is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("DONE"));
            let cold_gap = ((output as f64) / 10.0).clamp(60.0, 600.0) as i64;
            let mut tools = has_tools;
            if let Some(p) = self.pending_planner.as_mut() {
                p.output = output;
                p.status = status;
                p.model.clone_from(&self.model);
                p.has_tc |= has_tools;
                tools = p.has_tc;
                if !is_live_poll {
                    p.max_gap_secs = p.max_gap_secs.max(cold_gap);
                }
            } else if let Some(start) = created {
                self.pending_planner = Some(PendingAgyPlanner {
                    step,
                    start,
                    output,
                    model: self.model.clone(),
                    has_tc: tools,
                    status,
                    max_gap_secs: if is_live_poll || tools { 900 } else { cold_gap },
                    settled: false,
                });
            }
            if tools {
                if self.phase != "tools" {
                    self.phase_started_at = created;
                }
                self.phase = "tools".into();
            } else if done {
                self.phase = "completed".into();
                self.phase_started_at = None;
            } else {
                if self.phase != "generating" || self.phase_started_at.is_none() {
                    self.phase_started_at = created;
                }
                self.phase = "generating".into();
            }
        } else if ev_type == "GENERIC" {
            let is_running = status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("RUNNING"));
            if is_running {
                if self.phase != "tools" {
                    self.phase_started_at = created;
                }
                self.phase = "tools".into();
            } else if self.phase != "completed" && self.phase != "idle" {
                self.phase = "generating".into();
                if let Some(ts) = created {
                    self.phase_started_at = Some(ts);
                }
            }
        }
        // Passive SYSTEM_MESSAGE events only advance `last_event_at`; they NEVER flip a completed
        // or idle turn back into `generating` to fabricate phantom in-flight estimation.
    }

    fn upsert_sample(
        &mut self,
        step: i64,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        output: i64,
        model: Option<String>,
        now: DateTime<Utc>,
    ) {
        record_sample(
            &mut self.samples,
            &mut self.overflow,
            &mut self.turn_llm,
            ResponseSample {
                provider_id: PROVIDER_AGY.into(),
                session_id: self.conv_id.clone(),
                turn_id: Some(self.turn_id.clone()),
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

    fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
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
            model: self.model.clone(),
            phase: self.active_phase(),
            phase_started_at: self.phase_started_at.or(Some(obs)),
            last_activity: obs,
        })
    }

    fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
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
            model: self.model.clone(),
            effort: None,
            service_tier: None,
            project_name: None,
            title: self.title.clone(),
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

// ═══════════════════════════════════════════════════════════════════════
// CLAUDE INCREMENTAL PARSER (FIXED: ignores out-of-order queue/attachment ts!)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Default)]
struct ClaudeMessage {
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

struct ClaudeFileState {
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
    current_msg_id: Option<String>,
    last_stop_reason: Option<String>,
    turn_duration_ms: Option<f64>,
    messages: HashMap<String, ClaudeMessage>,
    message_order: VecDeque<String>,
    folded_turn_usage: [i64; 4],
    /// Aliases `requestId -> canonical msg_key` so streaming chunks that start with `message.id: null`
    /// and later supply a real `message.id` migrate usage & timing cleanly without splitting into 2 calls.
    req_to_msg_key: HashMap<String, String>,
    req_alias_order: VecDeque<String>,
    turn_llm: TurnLlmTracker,
    samples: Vec<ResponseSample>,
    overflow: FoldedWindow,
}

impl ClaudeFileState {
    fn new(session_id: String) -> Self {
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

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((file, len)) = JsonlCursor::open(path) else { return 0 };
        if len < self.cursor.offset {
            self.reset_state();
        }
        let mut cursor = std::mem::take(&mut self.cursor);
        let scanned = cursor.read(file, len, |line| self.process_line(line, now));
        self.cursor = cursor;
        scanned
    }

    fn process_line(&mut self, line: &[u8], now: DateTime<Utc>) {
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
        if let Some(eff) = root.get("perTurnEffort").or_else(|| root.get("effort")).and_then(|v| v.as_str()) {
            if !eff.is_empty() {
                self.effort = Some(eff.to_string());
            }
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
        if let Some(t) = ts {
            if self.last_event_at.is_none_or(|p| t > p) {
                self.last_event_at = Some(t);
            }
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
            if let Some(t) = ts {
                self.last_boundary_ts = Some(t);
                self.phase_started_at = Some(t);
            }
        } else if ev_type == "system" && root.get("subtype").and_then(|v| v.as_str()) == Some("turn_duration") {
            if let Some(ms) = root.get("durationMs").and_then(|v| v.as_f64()) {
                if ms.is_finite() && ms >= 0.0 {
                    self.turn_duration_ms = Some(ms);
                }
            }
        } else if ev_type == "assistant" {
            let Some(msg) = root.get("message") else { return };
            let key = self.message_key(non_empty_str(msg, "id"), non_empty_str(&root, "requestId"));
            let usage = msg.get("usage").unwrap_or(&Value::Null);
            let counters =
                ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]
                    .map(|name| json_i64(usage, name).unwrap_or(0));

            if !self.messages.contains_key(&key) {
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
                if self.message_order.len() > MAX_USAGE_TRACK_ENTRIES {
                    if let Some(old) = self.message_order.pop_front().and_then(|k| self.messages.remove(&k)) {
                        for (total, value) in self.folded_turn_usage.iter_mut().zip(old.usage) {
                            *total = total.saturating_add(value);
                        }
                    }
                }
            }
            let entry = self.messages.entry(key.clone()).or_default();
            let already_done = entry.stop.is_some();
            entry.merge_usage(counters);
            if !already_done {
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
            if entry.stop.is_some() && entry.usage[3] > 0 {
                if let (Some(start), Some(end)) = (entry.start, entry.end) {
                    let (output, model, effort) = (entry.usage[3], entry.model.clone(), entry.effort.clone());
                    self.upsert_sample(key, start, end, output, model, effort, now);
                }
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
            if self.req_alias_order.len() > MAX_USAGE_TRACK_ENTRIES {
                if let Some(old) = self.req_alias_order.pop_front() {
                    self.req_to_msg_key.remove(&old);
                }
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

    fn upsert_sample(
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

    fn is_completed(&self) -> bool {
        self.last_entry_type.as_deref() == Some("assistant")
            && matches!(self.last_stop_reason.as_deref(), Some("end_turn" | "stop_sequence" | "max_tokens"))
    }

    fn active_phase(&self) -> String {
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

    fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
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

    fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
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

// ═══════════════════════════════════════════════════════════════════════
// GROK PARSER (FIXED: prefers apiDurationMs over whole-turn elapsed_ms!)
// ═══════════════════════════════════════════════════════════════════════

struct GrokSessionCache {
    stamp: (u64, u64, u64),
    turn: Option<ConversationTurn>,
    samples: Vec<ResponseSample>,
    live: Option<LiveSessionState>,
}

fn grok_dir_stamp(dir: &Path) -> (u64, u64, u64) {
    let f = |n: &str| {
        fs::metadata(dir.join(n))
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                m.len() ^ mt.rotate_left(17)
            })
            .unwrap_or(0)
    };
    (f("summary.json"), f("usage.json"), f("updates.jsonl"))
}

fn parse_grok_dir(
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

    if let Ok(raw) = fs::read_to_string(dir.join("summary.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            title = v.get("generated_title").and_then(|x| x.as_str()).and_then(sanitize_title);
            project = v.get("info").and_then(|i| i.get("cwd")).and_then(|x| x.as_str()).and_then(dir_basename);
            model = non_empty_str(&v, "current_model_id").map(str::to_string);
            effort = non_empty_str(&v, "reasoning_effort").map(str::to_string);
        }
    }
    if let Ok(raw) = fs::read_to_string(dir.join("usage.json")) {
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
            let start_off = len.saturating_sub(256 * 1024);
            // When `start_off > 0`, read 1 byte before `start_off` so an exact line boundary (`prev == '\n'`)
            // preserves the complete first line instead of discarding it, while still aligning byte-safely
            // across multi-byte UTF-8 cuts!
            let read_from = start_off.saturating_sub(1);
            if f.seek(SeekFrom::Start(read_from)).is_ok() {
                let mut raw_bytes = Vec::new();
                if f.read_to_end(&mut raw_bytes).is_ok() {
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

// ═══════════════════════════════════════════════════════════════════════
// HELPERS
// ═══════════════════════════════════════════════════════════════════════

fn strip_utf8_bom(line: &[u8]) -> &[u8] {
    line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line)
}

/// Peek the tail of an open Codex JSONL file to extract its freshest RFC3339 timestamp without
/// reading the entire file (starts at 64 KiB and escalates up to `BOOTSTRAP_TAIL_BYTES` = 1 MiB
/// only when a large trailing tool-output line spans more than 64 KiB).
/// Returns `(timestamp, bytes_read)`.
fn codex_tail_event(file: &mut File, live_len: u64) -> (Option<(DateTime<Utc>, bool)>, u64) {
    if live_len == 0 {
        return (None, 0);
    }
    let mut total_read = 0u64;
    for cap in [64 * 1024u64, 256 * 1024u64, BOOTSTRAP_TAIL_BYTES] {
        let tail_len = live_len.min(cap) as usize;
        if file.seek(SeekFrom::Start(live_len - tail_len as u64)).is_err() {
            return (None, total_read);
        }
        let mut buf = vec![0u8; tail_len];
        let Ok(n) = file.read(&mut buf) else {
            return (None, total_read);
        };
        total_read += n as u64;
        for raw_line in buf[..n].split(|&b| b == b'\n').rev() {
            let line = strip_utf8_bom(raw_line);
            if line.is_empty() || !contains_bytes(line, b"\"timestamp\"") {
                continue;
            }
            if let Ok(v) = serde_json::from_slice::<Value>(line) {
                if let Some(ts) = parse_ts(v.get("timestamp")) {
                    let finished = v.get("type").and_then(Value::as_str) == Some("event_msg")
                        && matches!(
                            v.pointer("/payload/type").and_then(Value::as_str),
                            Some("task_complete" | "turn_aborted")
                        );
                    return (Some((ts, finished)), total_read);
                }
            }
        }
        if tail_len as u64 >= live_len {
            break;
        }
    }
    (None, total_read)
}

pub(crate) fn collect_recent_jsonl<F: FnMut(PathBuf, std::time::SystemTime, u64)>(
    dir: &Path,
    cutoff: DateTime<Utc>,
    allow_zero_len_after: Option<DateTime<Utc>>,
    max_depth: usize,
    cb: &mut F,
) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() && max_depth > 0 {
            collect_recent_jsonl(&p, cutoff, allow_zero_len_after, max_depth - 1, cb);
        } else if ft.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jsonl")) {
            if let Ok(meta) = entry.metadata() {
                if let Ok(mt) = meta.modified() {
                    let dt: DateTime<Utc> = mt.into();
                    let len = meta.len();
                    let ok_len = len > 0 || allow_zero_len_after.is_some_and(|zero_cut| dt >= zero_cut);
                    if ok_len && dt >= cutoff {
                        cb(p, mt, len);
                    }
                }
            }
        }
    }
}

pub(crate) fn parse_ts(val: Option<&Value>) -> Option<DateTime<Utc>> {
    let v = val?;
    if let Some(s) = v.as_str() {
        return DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.with_timezone(&Utc));
    }
    if let Some(i) = v.as_i64() {
        if i <= 0 {
            return None;
        }
        return if i < 1_000_000_000_000 {
            DateTime::from_timestamp(i, 0)
        } else {
            DateTime::from_timestamp_millis(i)
        };
    }
    if let Some(num) = v.as_f64() {
        if !num.is_finite() || num <= 0.0 {
            return None;
        }
        let secs = if num < 1_000_000_000_000.0 { num } else { num / 1000.0 };
        let whole = secs.trunc() as i64;
        let nanos = ((secs.fract()) * 1_000_000_000.0) as u32;
        return DateTime::from_timestamp(whole, nanos);
    }
    None
}

pub(crate) fn json_i64(obj: &Value, key: &str) -> Option<i64> {
    obj.get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u.min(i64::MAX as u64) as i64)))
        .filter(|&x| x >= 0)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn codex_session_id(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if stem.len() >= 36 && uuid::Uuid::parse_str(&stem[stem.len() - 36..]).is_ok() {
        return stem[stem.len() - 36..].to_string();
    }
    sha256_hex(path.to_string_lossy().as_bytes())[..16].to_string()
}

fn dir_basename(cwd: &str) -> Option<String> {
    let trimmed = cwd.trim().trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(name.chars().take(64).collect())
}

fn sanitize_title(raw: &str) -> Option<String> {
    // Strip Antigravity / agent XML wrapper tags so titles show the clean human prompt!
    let mut s = raw;
    if let Some(start) = s.find("<USER_REQUEST>") {
        let after = &s[start + "<USER_REQUEST>".len()..];
        s = if let Some(end) = after.find("</USER_REQUEST>") { &after[..end] } else { after };
    }
    if let Some(meta) = s.find("<ADDITIONAL_METADATA>") {
        s = &s[..meta];
    }
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(120).collect())
}

fn normalize_tier(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "default" | "auto" | "standard" => Some("standard".into()),
        "priority" | "fast" => Some("fast".into()),
        "ultrafast" => Some("ultrafast".into()),
        "flex" => Some("flex".into()),
        "batch" => Some("batch".into()),
        _ => None,
    }
}

fn extract_codex_user_text(payload: &Value) -> Option<String> {
    if let Some(arr) = payload.get("content").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()).and_then(sanitize_title) {
                return Some(t);
            }
        }
    }
    payload.get("content").and_then(|v| v.as_str()).and_then(sanitize_title)
}

fn extract_claude_user_text(root: &Value) -> Option<String> {
    let content = root.get("message")?.get("content")?;
    if let Some(s) = content.as_str() {
        return sanitize_title(s);
    }
    for item in content.as_array()? {
        if item.get("type").and_then(|v| v.as_str()) == Some("text") {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()).and_then(sanitize_title) {
                return Some(t);
            }
        }
    }
    None
}

fn is_claude_tool_result(root: &Value) -> bool {
    let Some(arr) = root.get("message").and_then(|m| m.get("content")).and_then(|c| c.as_array()) else {
        return false;
    };
    !arr.is_empty() && arr.iter().all(|item| item.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate::compute_live_rate;
    use serde_json::json;

    #[test]
    fn codex_token_usage_record_excludes_tool_time_and_fixes_phase() {
        let now = DateTime::parse_from_rfc3339("2026-12-25T05:37:30Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("s1".into(), PathBuf::from("."), "Codex".into());
        let lines = [
            r#"{"timestamp":"2026-12-25T05:37:10.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-12-25T05:37:15.000Z","type":"response_item","payload":{"type":"custom_tool_call"}}"#,
            r#"{"timestamp":"2026-12-25T05:37:15.000Z","type":"token_usage_record","payload":{"model":"gpt-6.3-astra","usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":500,"total_tokens":1500}}}"#,
        ];
        for l in lines {
            st.process_line(l.as_bytes(), now);
        }
        // Right after token_usage_record: LLM took 5.0s for 500 tok = 100.0 tok/s, and phase is NOW "tools"!
        assert_eq!(st.phase, "tools");
        assert_eq!(st.samples.len(), 1);
        assert!((st.samples[0].avg_tok_per_sec() - 100.0).abs() < 0.1);

        // 10 seconds later, tool finishes -> custom_tool_call_output + token_count arrives!
        st.process_line(
            br#"{"timestamp":"2026-12-25T05:37:25.000Z","type":"response_item","payload":{"type":"custom_tool_call_output"}}"#,
            now,
        );
        st.process_line(
            br#"{"timestamp":"2026-12-25T05:37:25.010Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":500,"total_tokens":1500},"last_token_usage":{"output_tokens":500}}}}"#,
            now,
        );
        // Must NOT overwrite sample with 15s (33 tok/s), and phase is NOW "generating" for next LLM call!
        assert_eq!(st.samples.len(), 1);
        assert!((st.samples[0].avg_tok_per_sec() - 100.0).abs() < 0.1);
        assert_eq!(st.phase, "generating");
    }

    #[test]
    fn codex_mid_call_bootstrap_uses_reasoning_started_at_ms_and_dedups_response_id() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T03:01:35Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("s2".into(), PathBuf::from("."), "Codex".into());
        // Cold bootstrap mid-call: no prior task_started/token_count, only Reasoning item_completed + token_usage_record.
        // Reasoning started_at_ms = 2026-12-26T03:01:24.421Z (1798254084421), token_usage_record at 03:01:29.421Z -> 5.0s!
        let lines = [
            r#"{"timestamp":"2026-12-26T03:01:28.934Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"Reasoning"},"started_at_ms":1798254084421,"completed_at_ms":1798254088934}}"#,
            r#"{"timestamp":"2026-12-26T03:01:28.935Z","type":"response_item","payload":{"type":"reasoning"}}"#,
            r#"{"timestamp":"2026-12-26T03:01:29.421Z","type":"token_usage_record","payload":{"response_id":"r2","model":"gpt-6.3-astra","usage":{"output_tokens":250}}}"#,
            // Duplicate record with same response_id must deduplicate instead of double-counting!
            r#"{"timestamp":"2026-12-26T03:01:29.422Z","type":"token_usage_record","payload":{"response_id":"r2","model":"gpt-6.3-astra","usage":{"output_tokens":250}}}"#,
        ];
        for l in lines {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.samples.len(), 1);
        let dur = st.samples[0].duration_secs();
        assert!((dur - 5.0).abs() < 0.05, "expected ~5.0s, got {dur}");
        assert!((st.samples[0].avg_tok_per_sec() - 50.0).abs() < 0.5);
    }

    #[test]
    fn claude_multi_block_assistant_message_is_not_double_counted() {
        let now = DateTime::parse_from_rfc3339("2026-08-07T16:28:30Z").unwrap().with_timezone(&Utc);
        let mut st = ClaudeFileState::new("c1".into());
        let lines = [
            r#"{"timestamp":"2026-08-07T16:28:00.260Z","type":"user","message":{"content":"hello"}}"#,
            r#"{"timestamp":"2026-08-07T16:28:16.567Z","type":"assistant","message":{"id":"msg_011C","model":"claude-opus","stop_reason":"end_turn","usage":{"input_tokens":100,"output_tokens":1024}}}"#,
            r#"{"timestamp":"2026-08-07T16:28:23.288Z","type":"assistant","message":{"id":"msg_011C","model":"claude-opus","stop_reason":"end_turn","usage":{"input_tokens":100,"output_tokens":1024}}}"#,
        ];
        for l in lines {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.samples.len(), 1);
        assert_eq!(st.samples[0].output_tokens, 1024);
        assert_eq!(st.samples[0].sample_key.as_deref(), Some("msg_011C"));
        let rate = compute_live_rate(&st.samples, &[], now);
        // Must count 1024 tokens once in 30s window (~34.13 tok/s), NOT 2048!
        assert!((rate.total_tok_s.unwrap() - 1024.0 / 30.0).abs() < 0.2);
    }

    #[test]
    fn agy_live_non_tool_response_is_preserved_and_observed_at_advances() {
        let t0 = DateTime::parse_from_rfc3339("2026-12-26T03:00:00Z").unwrap().with_timezone(&Utc);
        let t1 = t0 + Duration::seconds(10);
        let t2 = t0 + Duration::seconds(12);
        let mut st = AgyFileState::new("agy-1".into());
        st.process_line(
            br#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-26T03:00:00Z","model":"gemini-4-neon","output_tokens":600,"tool_calls":[]}"#,
            t1,
            t2,
            true,
        );
        // Immediately followed in the same live poll batch by USER_INPUT -> must NOT drop step-1!
        st.process_line(
            br#"{"step_index":2,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-26T03:00:12Z","content":"next"}"#,
            t2,
            t2,
            true,
        );
        assert_eq!(st.samples.len(), 1);
        assert_eq!(st.samples[0].output_tokens, 600);
        assert_eq!(st.samples[0].sample_key.as_deref(), Some("step-1"));
        assert_eq!(st.latest_observed_at(), Some(t2));
    }

    fn isolated_paths(root: &Path) -> AppPaths {
        AppPaths {
            data_dir: root.join("data"),
            isolated_data_root: true,
            cockpit_dir: root.join("cockpit"),
            codex_home: root.join("codex"),
            agy_dir: root.join("agy"),
            claude_dir: root.join("claude"),
            grok_dir: root.join("grok"),
            bridge_registry: root.join("bridge.json"),
        }
    }

    #[test]
    fn codex_parallel_tool_calls_stay_in_tools_until_all_return_and_ignore_late_outputs() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T04:00:30Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("par1".into(), PathBuf::from("."), "Codex".into());
        for l in [
            r#"{"timestamp":"2026-12-26T04:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-12-26T04:00:05.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1"}}"#,
            r#"{"timestamp":"2026-12-26T04:00:05.001Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c2"}}"#,
            r#"{"timestamp":"2026-12-26T04:00:05.010Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"output_tokens":500}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.phase, "tools");
        assert_eq!(st.pending_tool_calls.len(), 2);

        // First tool output returns while second is still pending -> MUST remain in "tools"!
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:00:08.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1"}}"#,
            now,
        );
        assert_eq!(st.phase, "tools");
        assert_eq!(st.pending_tool_calls.len(), 1);
        assert!(st.llm_call_start.is_none());

        // Second tool output returns at 04:00:15 -> now enters "generating" starting at 04:00:15!
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:00:15.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c2"}}"#,
            now,
        );
        assert_eq!(st.phase, "generating");
        assert!(st.pending_tool_calls.is_empty());
        let expected_start =
            DateTime::parse_from_rfc3339("2026-12-26T04:00:15.000Z").unwrap().with_timezone(&Utc);
        assert_eq!(st.llm_call_start, Some(expected_start));

        // Stray/late tool output for an unrelated call_id during active generation MUST NOT move llm_call_start!
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:00:19.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c_late_bg"}}"#,
            now,
        );
        assert_eq!(st.llm_call_start, Some(expected_start));
        assert_eq!(st.phase, "generating");

        // Next LLM response finishes at 04:00:20 (5.0s pure LLM)
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:00:20.000Z","type":"token_usage_record","payload":{"response_id":"r2","model":"gpt-6.3-astra","usage":{"output_tokens":600}}}"#,
            now,
        );
        assert_eq!(st.samples.len(), 2);
        assert!((st.samples[1].duration_secs() - 5.0).abs() < 0.05);
        assert!((st.samples[1].avg_tok_per_sec() - 120.0).abs() < 0.5);
    }

    #[test]
    fn codex_response_id_replay_deduplicates_turn_totals_and_preserves_next_call_start() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T04:10:30Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("rep1".into(), PathBuf::from("."), "Codex".into());
        for l in [
            r#"{"timestamp":"2026-12-26T04:10:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-12-26T04:10:04.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1"}}"#,
            r#"{"timestamp":"2026-12-26T04:10:04.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"input_tokens":1000,"output_tokens":400}}}"#,
            // Tool finishes at 04:10:10 -> starts call 2
            r#"{"timestamp":"2026-12-26T04:10:10.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1"}}"#,
            // Duplicate replay of r1 arrives AFTER call 2 started!
            r#"{"timestamp":"2026-12-26T04:10:11.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"input_tokens":1000,"output_tokens":400}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.phase, "generating");
        assert_eq!(
            st.llm_call_start,
            Some(DateTime::parse_from_rfc3339("2026-12-26T04:10:10.000Z").unwrap().with_timezone(&Utc))
        );
        assert_eq!(st.turn_output, 400);
        assert_eq!(st.samples.len(), 1);

        // Call 2 emits progressive updates on response_id r2 (100 then 250) -> delta only, total 650!
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:10:12.000Z","type":"token_usage_record","payload":{"response_id":"r2","model":"gpt-6.3-astra","usage":{"input_tokens":1200,"output_tokens":100}}}"#,
            now,
        );
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:10:15.000Z","type":"token_usage_record","payload":{"response_id":"r2","model":"gpt-6.3-astra","usage":{"input_tokens":1200,"output_tokens":250}}}"#,
            now,
        );
        assert_eq!(st.turn_output, 650);
        let t1 = st.to_turn(now).unwrap();
        assert_eq!(t1.turn_llm_output_tokens, 650);

        // Cross-turn boundary: t2 starts, then a stale replay of r1 arrives -> MUST be ignored!
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:10:20.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t2"}}"#,
            now,
        );
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:10:21.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"input_tokens":1000,"output_tokens":400}}}"#,
            now,
        );
        assert_eq!(st.turn_output, 0);
        assert_eq!(st.phase, "generating");
        assert_eq!(st.samples.len(), 2);
    }

    #[test]
    fn codex_cold_bootstrap_start_included_in_turn_totals_and_overrides_inferred_start() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T03:01:35Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("boot1".into(), PathBuf::from("."), "Codex".into());
        // Order: response_item(reasoning) arrives first (sets inferred start at 03:01:28.935),
        // then item_completed(Reasoning) carries true earlier started_at_ms (03:01:24.421),
        // then token_usage_record finishes at 03:01:29.421 -> 5.0s! Also no task_started/turn_id.
        for l in [
            "\u{feff}{\"timestamp\":\"2026-12-26T03:01:28.935Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\"}}",
            r#"{"timestamp":"2026-12-26T03:01:28.936Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"Reasoning"},"started_at_ms":1798254084421,"completed_at_ms":1798254088934}}"#,
            r#"{"timestamp":"2026-12-26T03:01:29.421Z","type":"token_usage_record","payload":{"response_id":"rb1","model":"gpt-6.3-astra","usage":{"output_tokens":250}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.samples.len(), 1);
        assert!((st.samples[0].duration_secs() - 5.0).abs() < 0.05);
        let turn = st.to_turn(now).expect("bootstrap turn without turn_id must still render");
        assert_eq!(turn.turn_id, "bootstrap-turn");
        assert!(turn.started_at <= st.samples[0].start);
        assert_eq!(turn.turn_llm_output_tokens, 250);
        assert!((turn.turn_llm_duration_secs - 5.0).abs() < 0.05);
        assert_eq!(turn.turn_model_buckets.len(), 1);
    }

    #[test]
    fn codex_turn_with_over_64_calls_and_mid_turn_model_switch_stays_exact() {
        let base = DateTime::parse_from_rfc3339("2026-12-26T05:00:00Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("long1".into(), PathBuf::from("."), "Codex".into());
        st.process_line(
            br#"{"timestamp":"2026-12-26T05:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t_long"}}"#,
            base,
        );
        let mut t = base;
        for i in 0..70usize {
            let (model, effort, out) =
                if i < 40 { ("model-alpha", "low", 100) } else { ("model-beta", "high", 200) };
            if i == 0 || i == 40 {
                let ctx = format!(
                    r#"{{"timestamp":"{}","type":"turn_context","payload":{{"model":"{}","effort":"{}"}}}}"#,
                    t.to_rfc3339(),
                    model,
                    effort
                );
                st.process_line(ctx.as_bytes(), t);
            }
            let tool_ts = t + Duration::seconds(2);
            let done_ts = t + Duration::seconds(3);
            let c_call = format!(
                r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"custom_tool_call","call_id":"c{}"}}}}"#,
                tool_ts.to_rfc3339(),
                i
            );
            let rec = format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r{}","model":"{}","usage":{{"output_tokens":{}}}}}}}"#,
                tool_ts.to_rfc3339(),
                i,
                model,
                out
            );
            let c_out = format!(
                r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"custom_tool_call_output","call_id":"c{}"}}}}"#,
                done_ts.to_rfc3339(),
                i
            );
            st.process_line(c_call.as_bytes(), done_ts);
            st.process_line(rec.as_bytes(), done_ts);
            st.process_line(c_out.as_bytes(), done_ts);
            t = done_ts;
        }
        let finish = t + Duration::seconds(1);
        let tc = format!(
            r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"t_long"}}}}"#,
            finish.to_rfc3339()
        );
        st.process_line(tc.as_bytes(), finish);

        assert_eq!(st.samples.len(), 64);
        let turn = st.to_turn(finish).unwrap();
        assert_eq!(turn.turn_llm_output_tokens, 40 * 100 + 30 * 200);
        assert!((turn.turn_llm_duration_secs - 140.0).abs() < 0.5);
        assert_eq!(turn.turn_model_buckets.len(), 2);
        let alpha = turn.turn_model_buckets.iter().find(|b| b.model == "model-alpha").unwrap();
        assert_eq!(alpha.effort.as_deref(), Some("low"));
        assert_eq!(alpha.output_tokens, 4000);
        assert!((alpha.duration_secs - 80.0).abs() < 0.2);
        let beta = turn.turn_model_buckets.iter().find(|b| b.model == "model-beta").unwrap();
        assert_eq!(beta.effort.as_deref(), Some("high"));
        assert_eq!(beta.output_tokens, 6000);
        assert!((beta.duration_secs - 60.0).abs() < 0.2);
    }

    #[test]
    fn codex_rotating_sweep_discovers_frozen_file_beyond_88_and_evicts_idle_extra() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-sweep-{}", uuid::Uuid::new_v4().simple()));
        let paths = isolated_paths(&tmp);
        let sessions_dir = paths.codex_home.join("sessions").join("2026").join("12").join("26");
        fs::create_dir_all(&sessions_dir).unwrap();

        let now = Utc::now();
        // Create 110 rollout files (> 24 top + 64 first-sweep budget = 88).
        // Make file #105 the oldest mtime so it sits past index 88 in candidates, yet write a live event inside it!
        let mut file_paths = Vec::new();
        for i in 0..110usize {
            let p = sessions_dir.join(format!("rollout-2026-12-26T00-00-{i:03}-sid{i:03}.jsonl"));
            let line = if i == 105 {
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t_deep"}}}}"#,
                    (now - Duration::seconds(5)).to_rfc3339()
                )
            } else {
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"t_old_{i}"}}}}"#,
                    (now - Duration::hours(5)).to_rfc3339()
                )
            };
            fs::write(&p, format!("{line}\n")).unwrap();
            // Stagger mtimes cleanly: 0..109 decreasing by 10 seconds each so index 105 is strictly > 88!
            let age_secs = (i as u64 + 1) * 10;
            let st_time = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_modified(st_time).unwrap();
            file_paths.push(p);
        }

        let mut scanner = UnifiedConversationScanner::new();
        // Pre-fill all 16 extra tracked slots with idle (completed) sessions outside top-24 so eviction is exercised too!
        for i in 24..40usize {
            let mut idle = CodexFileState::new(format!("sid{i:03}"), paths.codex_home.clone(), "Codex".into());
            idle.phase = "completed".into();
            idle.ended_at = Some(now - Duration::seconds(60));
            idle.last_activity = now - Duration::seconds(60);
            scanner.codex.insert(file_paths[i].clone(), idle);
        }

        // Sweep 1 probes first 64 tail candidates (indices 24..87); sweep 2 (11s later) rotates into indices 88..109 and discovers #105!
        let _snap1 = scanner.refresh(&paths, now);
        let snap2 = scanner.refresh(&paths, now + Duration::seconds(11));
        assert!(
            snap2.turns.iter().any(|t| t.turn_id == "t_deep"),
            "rotating sweep must reach candidate #105 beyond index 88 and evict an idle extra slot"
        );
        assert!(scanner.total_scanned_bytes > 0);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn agy_completed_reply_followed_by_system_message_does_not_fabricate_generating() {
        let t0 = DateTime::parse_from_rfc3339("2026-12-26T06:00:00Z").unwrap().with_timezone(&Utc);
        let mut st = AgyFileState::new("agy-sys".into());
        st.process_line(
            br#"{"step_index":1,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-26T06:00:00Z","content":"hi"}"#,
            t0 + Duration::seconds(1),
            t0 + Duration::seconds(1),
            true,
        );
        st.process_line(
            br#"{"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-26T06:00:01Z","model":"gemini-4-neon","output_tokens":400,"tool_calls":[]}"#,
            t0 + Duration::seconds(6),
            t0 + Duration::seconds(6),
            true,
        );
        assert_eq!(st.phase, "completed");

        // Passive SYSTEM_MESSAGE after completion must NOT restart generating!
        st.process_line(
            br#"{"step_index":3,"type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-26T06:00:08Z","content":"notice"}"#,
            t0 + Duration::seconds(8),
            t0 + Duration::seconds(8),
            true,
        );
        assert_eq!(st.phase, "completed");
        assert!(
            st.to_live_session(t0 + Duration::seconds(9)).is_none(),
            "completed AGY session after passive SYSTEM_MESSAGE must not emit an active LiveSessionState"
        );
        let rate = compute_live_rate(&st.samples, &[], t0 + Duration::seconds(9));
        assert_eq!(rate.estimated_tok_s, 0.0);
    }

    #[test]
    fn agy_cold_start_and_18s_pause_preserve_completed_reply_and_dedup_step_usage() {
        let t0 = DateTime::parse_from_rfc3339("2026-12-26T06:10:00Z").unwrap().with_timezone(&Utc);
        // Case 1: cold start (is_live_poll == false), completed non-tool reply within 10s
        let mut st_cold = AgyFileState::new("agy-cold".into());
        st_cold.process_line(
            br#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-26T06:10:00Z","model":"gemini-4-neon","output_tokens":500,"tool_calls":[]}"#,
            t0 + Duration::seconds(10),
            t0 + Duration::seconds(12),
            false,
        );
        st_cold.flush_pending_planner(t0 + Duration::seconds(10), t0 + Duration::seconds(12));
        assert_eq!(st_cold.samples.len(), 1);
        assert!((st_cold.samples[0].duration_secs() - 10.0).abs() < 0.1);

        // Case 2: live poll after 18s pause (> old 15s cap) still preserves sample, AND repeated step_index applies delta only!
        let mut st_pause = AgyFileState::new("agy-pause".into());
        st_pause.process_line(
            br#"{"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-26T06:10:00Z","model":"gemini-4-neon","output_tokens":200,"tool_calls":[]}"#,
            t0 + Duration::seconds(18),
            t0 + Duration::seconds(18),
            true,
        );
        st_pause.process_line(
            br#"{"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-26T06:10:00Z","model":"gemini-4-neon","output_tokens":350,"tool_calls":[]}"#,
            t0 + Duration::seconds(19),
            t0 + Duration::seconds(19),
            true,
        );
        st_pause.flush_pending_planner(t0 + Duration::seconds(19), t0 + Duration::seconds(19));
        assert_eq!(st_pause.samples.len(), 1);
        assert_eq!(st_pause.samples[0].output_tokens, 350);
        assert_eq!(st_pause.turn_out, 350);

        // Case 3: stale >300s idle file does not fabricate a 400s sample on cold start
        let mut st_stale = AgyFileState::new("agy-stale".into());
        st_stale.process_line(
            br#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-26T06:10:00Z","model":"gemini-4-neon","output_tokens":500,"tool_calls":[]}"#,
            t0 + Duration::seconds(400),
            t0 + Duration::seconds(405),
            false,
        );
        st_stale.flush_pending_planner(t0 + Duration::seconds(400), t0 + Duration::seconds(405));
        assert!(st_stale.samples.is_empty());
    }

    #[test]
    fn agy_provisional_mtime_to_earlier_tool_step_keeps_recorded_response_monotonic() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-agy-mono-{}", uuid::Uuid::new_v4().simple()));
        let paths = isolated_paths(&tmp);
        let log_dir = paths.agy_dir.join("brain").join("conv-mono").join(".system_generated").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let transcript = log_dir.join("transcript.jsonl");

        let now = Utc::now();
        let start = now - Duration::seconds(10);
        let mtime1 = now - Duration::milliseconds(200);
        let line1 = format!(
            r#"{{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon","output_tokens":400,"tool_calls":[{{"name":"read"}}]}}"#,
            start.to_rfc3339()
        );
        fs::write(&transcript, format!("{line1}\n")).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&transcript).unwrap();
        f.set_modified(std::time::SystemTime::from(mtime1)).unwrap();

        let mut scanner = UnifiedConversationScanner::new();
        let snap1 = scanner.refresh(&paths, now);
        let first_ts = snap1.live_rate.latest_response_at.expect("initial provisional response timestamp");

        // Append tool step whose whole-second created_at is 2s earlier than provisional mtime1!
        let earlier_tool_ts = now - Duration::seconds(2);
        let line2 = format!(
            r#"{{"step_index":2,"type":"TOOL_RESULT","status":"DONE","created_at":"{}"}}"#,
            earlier_tool_ts.to_rfc3339()
        );
        let mut content = fs::read_to_string(&transcript).unwrap();
        content.push_str(&line2);
        content.push('\n');
        fs::write(&transcript, content).unwrap();

        let snap2 = scanner.refresh(&paths, now + Duration::seconds(1));
        let second_ts = snap2.live_rate.latest_response_at.expect("second response timestamp");
        assert!(
            second_ts >= first_ts,
            "latest_response_at must stay monotonic: first={first_ts}, second={second_ts}"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_clears_stop_reason_across_messages_and_falls_back_from_null_id_to_request_id() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T07:00:30Z").unwrap().with_timezone(&Utc);
        let mut st = ClaudeFileState::new("c2".into());
        for l in [
            "\u{feff}{\"timestamp\":\"2026-12-26T07:00:00.000Z\",\"type\":\"user\",\"message\":{\"content\":\"turn 1\"}}",
            r#"{"timestamp":"2026-12-26T07:00:05.000Z","type":"assistant","message":{"id":"msg_1","model":"claude-opus","stop_reason":"end_turn","usage":{"output_tokens":300}}}"#,
            // New turn starts -> must clear prior stop_reason!
            r#"{"timestamp":"2026-12-26T07:00:10.000Z","type":"user","message":{"content":"turn 2"}}"#,
            // Streaming chunk with message.id = null and valid requestId -> must fall back to requestId and stay "generating"!
            r#"{"timestamp":"2026-12-26T07:00:14.000Z","type":"assistant","requestId":"req_42","message":{"id":null,"model":"claude-opus","stop_reason":null,"usage":{"output_tokens":120}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.to_live_session(now).unwrap().phase, "generating");
        assert_eq!(st.current_msg_id.as_deref(), Some("req_42"));
        assert_eq!(st.samples.len(), 1, "in-progress stop_reason=null chunk stays buffered until completion");

        // Final chunk for req_42 updates output_tokens to 300 and ends turn
        st.process_line(
            br#"{"timestamp":"2026-12-26T07:00:18.000Z","type":"assistant","requestId":"req_42","message":{"id":null,"model":"claude-opus","stop_reason":"end_turn","usage":{"output_tokens":300}}}"#,
            now,
        );
        assert!(st.to_live_session(now).is_none());
        assert_eq!(st.to_turn(now).unwrap().phase, "completed");
        assert_eq!(st.samples.len(), 2);
        assert_eq!(st.samples[1].sample_key.as_deref(), Some("req_42"));
        assert_eq!(st.samples[1].output_tokens, 300);
        assert!((st.samples[1].duration_secs() - 8.0).abs() < 0.05);
    }

    #[test]
    fn grok_streaming_updates_preserve_phase_start_handle_utf8_tail_and_distinct_same_ms_turns() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-grok-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-26T08:00:30Z").unwrap().with_timezone(&Utc);
        fs::write(
            tmp.join("summary.json"),
            r#"{"generated_title":"Grok Test","current_model_id":"grok-4","reasoning_effort":"high"}"#,
        )
        .unwrap();
        fs::write(
            tmp.join("usage.json"),
            r#"{"turns":[{"turnNumber":2,"primaryModelId":"grok-4","inputTokens":500,"outputTokens":700,"startedAt":"2026-12-26T08:00:00.000Z"}]}"#,
        )
        .unwrap();

        // Build >260 KiB updates.jsonl and verify the 256 KiB tail cut lands squarely on a UTF-8 continuation byte!
        let mut updates = String::new();
        let pad_line = format!(
            "{{\"timestamp\":\"2026-12-26T07:50:00.000Z\",\"params\":{{\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"text\":\"{}\"}}}}}}\n",
            "中文多字节测试填充内容".repeat(30)
        );
        while updates.len() < 270 * 1024 {
            updates.push_str(&pad_line);
        }
        // Append the tail records and adjust a tiny ASCII comment prefix until start_off hits a UTF-8 continuation byte (0x80..=0xBF).
        let mut tail = String::new();
        // Two turn_completed records in the EXACT same millisecond: one with apiDurationMs=0 (falls back to elapsed_ms),
        // one with apiDurationMs=2500 -> must NOT collide on sample_key!
        tail.push_str(
            r#"{"timestamp":"2026-12-26T08:00:05.000Z","params":{"update":{"sessionUpdate":"turn_completed","modelId":"grok-4","elapsed_ms":3000,"usage":{"outputTokens":300,"apiDurationMs":0}}}}"#,
        );
        tail.push('\n');
        tail.push_str(
            r#"{"timestamp":"2026-12-26T08:00:05.000Z","params":{"update":{"sessionUpdate":"turn_completed","modelId":"grok-4","usage":{"outputTokens":400,"apiDurationMs":2500}}}}"#,
        );
        tail.push('\n');
        // Streaming chunk starts at 08:00:10
        tail.push_str(
            r#"{"timestamp":"2026-12-26T08:00:10.000Z","params":{"update":{"sessionUpdate":"agent_message_chunk","text":"hello"}}}"#,
        );
        tail.push('\n');
        let mut full = format!("{updates}{tail}");
        while full.len() > 256 * 1024 {
            let cut = full.len() - 256 * 1024;
            if (full.as_bytes()[cut] & 0xC0) == 0x80 {
                break;
            }
            full.push(' '); // shift cut by +1 byte until landing mid-UTF-8 character
        }
        let cut_byte = full.as_bytes()[full.len() - 256 * 1024];
        assert_eq!(
            cut_byte & 0xC0,
            0x80,
            "fixture must cut inside a multi-byte UTF-8 continuation byte (got 0x{cut_byte:02X})"
        );
        fs::write(tmp.join("updates.jsonl"), &full).unwrap();

        let (turn1, samples1, ls1) = parse_grok_dir("g1", &tmp, now, now, None);
        assert!(turn1.is_some());
        assert_eq!(samples1.len(), 2, "same-ms turns must keep distinct sample keys");
        assert!(!samples1[0].is_pure_llm_duration);
        assert!(samples1[1].is_pure_llm_duration);
        assert!((samples1[0].duration_secs() - 3.0).abs() < 0.05);
        assert!((samples1[1].duration_secs() - 2.5).abs() < 0.05);
        let live1 = ls1.expect("live grok session");
        assert_eq!(live1.phase, "generating");
        let start1 = live1.phase_started_at.expect("initial phase_started_at");
        assert_eq!(
            start1,
            DateTime::parse_from_rfc3339("2026-12-26T08:00:10.000Z").unwrap().with_timezone(&Utc)
        );

        // Append another streaming chunk 8s later; pass prev_phase_hint -> phase_started_at MUST stay at 08:00:10!
        let mut full2 = full.trim_end_matches(' ').to_string();
        full2.push_str(
            r#"{"timestamp":"2026-12-26T08:00:18.000Z","params":{"update":{"sessionUpdate":"agent_message_chunk","text":" world"}}}"#,
        );
        full2.push('\n');
        fs::write(tmp.join("updates.jsonl"), &full2).unwrap();

        let (_, _, ls2) =
            parse_grok_dir("g1", &tmp, now, now, Some((live1.phase.clone(), start1, live1.last_activity)));
        let live2 = ls2.expect("second live grok session");
        assert_eq!(live2.phase, "generating");
        assert_eq!(
            live2.phase_started_at,
            Some(start1),
            "streaming updates must preserve original phase_started_at instead of resetting to latest chunk"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refresh_does_not_borrow_prior_turn_last_response_speed_for_new_turn() {
        // Test 0ms, 500ms, 1000ms, and 1001ms gaps after previous turn completion!
        for gap_ms in [0i64, 500, 1000, 1001] {
            let tmp = std::env::temp_dir()
                .join(format!("zgs-scanner-noborrow-{gap_ms}-{}", uuid::Uuid::new_v4().simple()));
            let paths = isolated_paths(&tmp);
            let sessions_dir = paths.codex_home.join("sessions").join("2026").join("12").join("26");
            fs::create_dir_all(&sessions_dir).unwrap();
            let rollout = sessions_dir.join("rollout-2026-12-26T09-00-00-sid_nb.jsonl");

            let now = Utc::now();
            let t1_start = now - Duration::seconds(15);
            let t1_done = now - Duration::seconds(10);
            let t2_start = t1_done + Duration::milliseconds(gap_ms);
            let lines = [
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t1"}}}}"#,
                    t1_start.to_rfc3339()
                ),
                format!(
                    r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3-astra","usage":{{"output_tokens":500}}}}}}"#,
                    t1_done.to_rfc3339()
                ),
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"t1"}}}}"#,
                    t1_done.to_rfc3339()
                ),
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t2"}}}}"#,
                    t2_start.to_rfc3339()
                ),
            ];
            fs::write(&rollout, format!("{}\n", lines.join("\n"))).unwrap();

            let mut scanner = UnifiedConversationScanner::new();
            let snap = scanner.refresh(&paths, now);
            let t2 = snap.turns.iter().find(|t| t.turn_id == "t2").expect("active t2 turn");
            assert!(
                t2.last_response_tok_s.is_none(),
                "gap={gap_ms}ms: new turn t2 with no LLM sample must not borrow t1's last_response_tok_s (got {:?})",
                t2.last_response_tok_s
            );
            assert!(t2.window_tok_s > 0.0, "prior turn sample should still contribute to 30s window");
            let _ = fs::remove_dir_all(&tmp);
        }
    }

    #[test]
    fn scanner_refresh_preserves_in_flight_sparkline_history_between_180s_and_240s() {
        let now = Utc::now();
        // Verify across Codex, AGY, Claude, and Grok at 185s silence (historical curve preserved, live=0)
        // and 241s silence (expired completely).
        for (silence_secs, expect_hist) in [(185i64, true), (241i64, false)] {
            let tmp = std::env::temp_dir()
                .join(format!("zgs-scanner-hist-{silence_secs}-{}", uuid::Uuid::new_v4().simple()));
            let paths = isolated_paths(&tmp);

            let ref_start = now - Duration::seconds(silence_secs + 12);
            let ref_end = now - Duration::seconds(silence_secs + 2);
            let gen_start = now - Duration::seconds(silence_secs);

            // 1) Codex
            let cdir = paths.codex_home.join("sessions").join("2026").join("12").join("26");
            fs::create_dir_all(&cdir).unwrap();
            let cfile = cdir.join("rollout-2026-12-26T00-00-00-c_hist.jsonl");
            fs::write(
                &cfile,
                format!(
                    "{}\n{}\n{}\n{}\n",
                    format!(
                        r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t1"}}}}"#,
                        ref_start.to_rfc3339()
                    ),
                    format!(
                        r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3-astra","usage":{{"output_tokens":500}}}}}}"#,
                        ref_end.to_rfc3339()
                    ),
                    format!(
                        r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"t1"}}}}"#,
                        ref_end.to_rfc3339()
                    ),
                    format!(
                        r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t2"}}}}"#,
                        gen_start.to_rfc3339()
                    ),
                ),
            )
            .unwrap();

            // 2) AGY
            let adir = paths.agy_dir.join("brain").join("agy-hist").join(".system_generated").join("logs");
            fs::create_dir_all(&adir).unwrap();
            let afile = adir.join("transcript.jsonl");
            fs::write(
                &afile,
                format!(
                    "{}\n{}\n{}\n",
                    format!(
                        r#"{{"step_index":1,"type":"USER_INPUT","status":"DONE","created_at":"{}","content":"q1"}}"#,
                        ref_start.to_rfc3339()
                    ),
                    format!(
                        r#"{{"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon","output_tokens":500,"tool_calls":[]}}"#,
                        ref_start.to_rfc3339()
                    ),
                    format!(
                        r#"{{"step_index":3,"type":"USER_INPUT","status":"DONE","created_at":"{}","content":"q2"}}"#,
                        gen_start.to_rfc3339()
                    ),
                ),
            )
            .unwrap();
            let f_a = std::fs::OpenOptions::new().write(true).open(&afile).unwrap();
            f_a.set_modified(std::time::SystemTime::from(gen_start)).unwrap();

            // 3) Claude
            let cldir = paths.claude_dir.join("projects").join("p1");
            fs::create_dir_all(&cldir).unwrap();
            let clfile = cldir.join("cl_hist.jsonl");
            fs::write(
                &clfile,
                format!(
                    "{}\n{}\n{}\n",
                    format!(
                        r#"{{"timestamp":"{}","type":"user","message":{{"content":"q1"}}}}"#,
                        ref_start.to_rfc3339()
                    ),
                    format!(
                        r#"{{"timestamp":"{}","type":"assistant","message":{{"id":"m1","model":"claude-opus","stop_reason":"end_turn","usage":{{"output_tokens":500}}}}}}"#,
                        ref_end.to_rfc3339()
                    ),
                    format!(
                        r#"{{"timestamp":"{}","type":"user","message":{{"content":"q2"}}}}"#,
                        gen_start.to_rfc3339()
                    ),
                ),
            )
            .unwrap();

            // 4) Grok
            let gdir = paths.grok_dir.join("sessions").join("g_hist");
            fs::create_dir_all(&gdir).unwrap();
            fs::write(gdir.join("summary.json"), r#"{"generated_title":"G","current_model_id":"grok-4"}"#)
                .unwrap();
            fs::write(
                gdir.join("usage.json"),
                format!(
                    r#"{{"turns":[{{"turnNumber":2,"primaryModelId":"grok-4","outputTokens":0,"startedAt":"{}"}}]}}"#,
                    gen_start.to_rfc3339()
                ),
            )
            .unwrap();
            fs::write(
                gdir.join("updates.jsonl"),
                format!(
                    "{}\n{}\n",
                    format!(
                        r#"{{"timestamp":"{}","params":{{"update":{{"sessionUpdate":"turn_completed","turnNumber":1,"modelId":"grok-4","usage":{{"outputTokens":500,"apiDurationMs":10000}}}}}}}}"#,
                        ref_end.to_rfc3339()
                    ),
                    format!(
                        r#"{{"timestamp":"{}","params":{{"update":{{"sessionUpdate":"agent_message_chunk","text":"thinking"}}}}}}"#,
                        gen_start.to_rfc3339()
                    ),
                ),
            )
            .unwrap();

            let mut scanner = UnifiedConversationScanner::new();
            let snap = scanner.refresh(&paths, now);
            assert_eq!(
                snap.live_rate.generating_count, 0,
                "silence={silence_secs}s must have 0 live generating"
            );
            assert_eq!(
                snap.live_rate.estimated_tok_s, 0.0,
                "silence={silence_secs}s must have 0 live estimate"
            );
            for pid in [PROVIDER_CODEX, PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_GROK] {
                let prov = snap.live_rate.providers.iter().find(|p| p.provider_id == pid);
                if expect_hist {
                    let p = prov.unwrap_or_else(|| {
                        panic!("provider {pid} missing historical sparkline at {silence_secs}s")
                    });
                    assert!(
                        p.sparkline_60s[24] > 10.0,
                        "provider {pid} should retain historical in-flight curve at index 24 (got {})",
                        p.sparkline_60s[24]
                    );
                    assert_eq!(*p.sparkline_60s.last().unwrap(), 0.0);
                } else if let Some(p) = prov {
                    assert_eq!(
                        p.sparkline_60s[24], 0.0,
                        "provider {pid} at 241s should have expired completely"
                    );
                }
            }
            let _ = fs::remove_dir_all(&tmp);
        }
    }

    #[test]
    fn codex_updated_replay_preserves_next_call_start_and_original_effort() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T04:20:30Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("upd_rep".into(), PathBuf::from("."), "Codex".into());
        for l in [
            r#"{"timestamp":"2026-12-26T04:20:00.000Z","type":"turn_context","payload":{"model":"model-a","effort":"low"}}"#,
            r#"{"timestamp":"2026-12-26T04:20:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-12-26T04:20:04.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1"}}"#,
            r#"{"timestamp":"2026-12-26T04:20:04.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"model-a","usage":{"input_tokens":1000,"output_tokens":400}}}"#,
            // Tool returns at 04:20:10 -> starts call 2, and context switches to model-b / high!
            r#"{"timestamp":"2026-12-26T04:20:10.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1"}}"#,
            r#"{"timestamp":"2026-12-26T04:20:10.100Z","type":"turn_context","payload":{"model":"model-b","effort":"high"}}"#,
            // Replay of r1 with ONLY input_tokens increased (no output_tokens!) -> MUST NOT clear llm_call_start or change self.model!
            r#"{"timestamp":"2026-12-26T04:20:11.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"model-a","usage":{"input_tokens":1200}}}"#,
            // Replay of r1 with output_tokens increased to 480 -> MUST keep r1 end=04:20:04, model-a/low, and keep r2 start=04:20:10!
            r#"{"timestamp":"2026-12-26T04:20:12.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"model-a","usage":{"input_tokens":1200,"output_tokens":480}}}"#,
            // Call 2 finishes at 04:20:15 (5.0s pure LLM) with 600 output tokens on model-b/high!
            r#"{"timestamp":"2026-12-26T04:20:15.000Z","type":"token_usage_record","payload":{"response_id":"r2","model":"model-b","usage":{"input_tokens":1500,"output_tokens":600}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.model.as_deref(), Some("model-b"));
        assert_eq!(st.samples.len(), 2);
        assert!((st.samples[0].duration_secs() - 4.0).abs() < 0.05, "r1 end must stay at 04:20:04");
        assert_eq!(st.samples[0].output_tokens, 480);
        assert!((st.samples[1].duration_secs() - 5.0).abs() < 0.05, "r2 start must stay at 04:20:10");
        assert_eq!(st.samples[1].output_tokens, 600);
        let turn = st.to_turn(now).unwrap();
        let b_a = turn.turn_model_buckets.iter().find(|b| b.model == "model-a").unwrap();
        assert_eq!(b_a.effort.as_deref(), Some("low"));
        assert_eq!(b_a.output_tokens, 480);
        assert!((b_a.duration_secs - 4.0).abs() < 0.05);
        let b_b = turn.turn_model_buckets.iter().find(|b| b.model == "model-b").unwrap();
        assert_eq!(b_b.effort.as_deref(), Some("high"));
        assert_eq!(b_b.output_tokens, 600);
        assert!((b_b.duration_secs - 5.0).abs() < 0.05);
    }

    #[test]
    fn codex_parallel_tool_calls_survive_interleaved_reasoning_and_reverse_return() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T04:30:30Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("interleave".into(), PathBuf::from("."), "Codex".into());
        for l in [
            r#"{"timestamp":"2026-12-26T04:30:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-12-26T04:30:04.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1"}}"#,
            // Sibling reasoning & item_completed inside the SAME response before token_usage_record MUST NOT wipe c1!
            r#"{"timestamp":"2026-12-26T04:30:04.500Z","type":"response_item","payload":{"type":"reasoning"}}"#,
            r#"{"timestamp":"2026-12-26T04:30:04.800Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"Reasoning"},"started_at_ms":1798259400000}}"#,
            r#"{"timestamp":"2026-12-26T04:30:05.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c2"}}"#,
            r#"{"timestamp":"2026-12-26T04:30:05.010Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"output_tokens":500}}}"#,
            // Reverse return: c2 returns first while c1 is STILL pending!
            r#"{"timestamp":"2026-12-26T04:30:08.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c2"}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        assert_eq!(st.phase, "tools", "c1 is still pending so phase must remain tools");
        assert!(st.pending_tool_calls.contains("c1"));
        assert!(st.llm_call_start.is_none());

        // Now c1 returns -> transitions to generating!
        st.process_line(
            br#"{"timestamp":"2026-12-26T04:30:12.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1"}}"#,
            now,
        );
        assert_eq!(st.phase, "generating");
        assert!(st.pending_tool_calls.is_empty());
    }

    #[test]
    fn codex_cold_start_24_plus_16_completed_plus_1_active_recovers_on_next_sweep() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-sat-{}", uuid::Uuid::new_v4().simple()));
        let paths = isolated_paths(&tmp);
        let sessions_dir = paths.codex_home.join("sessions").join("2026").join("12").join("26");
        fs::create_dir_all(&sessions_dir).unwrap();

        let now = Utc::now();
        // 41 files: 0..23 top-24, 24..39 recent completed (<30m ago), #40 actively generating (5s ago), ALL stable length!
        for i in 0..41usize {
            let p = sessions_dir.join(format!("rollout-2026-12-26T00-00-{i:03}-sat{i:03}.jsonl"));
            let content = if i == 40 {
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t_sat_active"}}}}"#,
                    (now - Duration::seconds(5)).to_rfc3339()
                )
            } else {
                format!(
                    r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"t_done_{i}"}}}}"#,
                    (now - Duration::minutes(5)).to_rfc3339()
                )
            };
            fs::write(&p, format!("{content}\n")).unwrap();
            let st_time = std::time::SystemTime::now() - std::time::Duration::from_secs((i as u64 + 1) * 10);
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_modified(st_time).unwrap();
        }

        let mut scanner = UnifiedConversationScanner::new();
        let first = scanner.refresh(&paths, now);
        assert_eq!(first.live_rate.generating_count, 1);
        // An admitted live file remains selected without a length change.
        let snap2 = scanner.refresh(&paths, now + Duration::seconds(11));
        assert!(
            snap2.turns.iter().any(|t| t.turn_id == "t_sat_active" && t.phase == "generating"),
            "active candidate #41 deferred on cold-start slot saturation must be admitted on next sweep"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn agy_poll_file_18s_pause_cold_reject_stays_rejected_and_done_replay_keeps_end() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-agy-poll-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let now = Utc::now();

        // A) Real poll_file with an 18-second live pause preserves completed non-tool reply!
        let p_pause = tmp.join("pause.jsonl");
        let t0 = now - Duration::seconds(20);
        fs::write(
            &p_pause,
            format!(
                "{{\"step_index\":1,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{}\",\"content\":\"hi\"}}\n",
                t0.to_rfc3339()
            ),
        )
        .unwrap();
        let mut st_pause = AgyFileState::new("agy-p".into());
        st_pause.poll_file(&p_pause, t0 + Duration::seconds(1));
        let mut c = fs::read_to_string(&p_pause).unwrap();
        c.push_str(&format!(
            "{{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{}\",\"model\":\"gemini-4-neon\",\"output_tokens\":500,\"tool_calls\":[]}}\n",
            t0.to_rfc3339()
        ));
        fs::write(&p_pause, &c).unwrap();
        let f_p = std::fs::OpenOptions::new().write(true).open(&p_pause).unwrap();
        f_p.set_modified(std::time::SystemTime::from(t0 + Duration::seconds(18))).unwrap();
        st_pause.poll_file(&p_pause, t0 + Duration::seconds(19));
        assert_eq!(st_pause.samples.len(), 1, "real poll_file after 18s pause must preserve reply");
        assert!((st_pause.samples[0].duration_secs() - 18.0).abs() < 0.5);

        // C) Replaying the SAME completed DONE step 40s later MUST NOT bump its original end timestamp!
        let orig_end = st_pause.samples[0].end;
        c.push_str(&format!(
            "{{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{}\",\"model\":\"gemini-4-neon\",\"output_tokens\":500,\"tool_calls\":[]}}\n",
            t0.to_rfc3339()
        ));
        fs::write(&p_pause, &c).unwrap();
        let f_p2 = std::fs::OpenOptions::new().write(true).open(&p_pause).unwrap();
        f_p2.set_modified(std::time::SystemTime::from(t0 + Duration::seconds(55))).unwrap();
        st_pause.poll_file(&p_pause, t0 + Duration::seconds(56));
        assert_eq!(st_pause.samples.len(), 1);
        assert_eq!(st_pause.samples[0].end, orig_end, "DONE step replay must not move original end timestamp");

        // B) Cold-start rejected >max_gap sample MUST NOT resurrect when a subsequent live poll appends USER_INPUT!
        let p_rej = tmp.join("reject.jsonl");
        let r0 = now - Duration::seconds(420);
        let mut rc = format!(
            "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{}\",\"model\":\"gemini-4-neon\",\"output_tokens\":500,\"tool_calls\":[]}}\n",
            r0.to_rfc3339()
        );
        fs::write(&p_rej, &rc).unwrap();
        let f_r = std::fs::OpenOptions::new().write(true).open(&p_rej).unwrap();
        f_r.set_modified(std::time::SystemTime::from(r0 + Duration::seconds(400))).unwrap();
        let mut st_rej = AgyFileState::new("agy-r".into());
        st_rej.poll_file(&p_rej, r0 + Duration::seconds(405));
        assert!(st_rej.samples.is_empty(), "cold-start 400s gap must be rejected");

        rc.push_str(&format!(
            "{{\"step_index\":2,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{}\",\"content\":\"next\"}}\n",
            (r0 + Duration::seconds(410)).to_rfc3339()
        ));
        fs::write(&p_rej, &rc).unwrap();
        let f_r2 = std::fs::OpenOptions::new().write(true).open(&p_rej).unwrap();
        f_r2.set_modified(std::time::SystemTime::from(r0 + Duration::seconds(410))).unwrap();
        st_rej.poll_file(&p_rej, r0 + Duration::seconds(410));
        assert!(
            st_rej.samples.is_empty(),
            "rejected cold-start gap must stay rejected on subsequent live poll"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_phase_hint_resets_across_intervening_tools_or_completed_phase() {
        let tmp =
            std::env::temp_dir().join(format!("zgs-scanner-grok-phase-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let t0 = DateTime::parse_from_rfc3339("2026-12-26T08:30:00Z").unwrap().with_timezone(&Utc);
        fs::write(tmp.join("summary.json"), r#"{"current_model_id":"grok-4"}"#).unwrap();
        fs::write(
            tmp.join("usage.json"),
            r#"{"turns":[{"turnNumber":1,"primaryModelId":"grok-4","startedAt":"2026-12-26T08:30:00Z"}]}"#,
        )
        .unwrap();
        let mut lines = String::from(
            r#"{"timestamp":"2026-12-26T08:30:00.000Z","params":{"update":{"sessionUpdate":"agent_message_chunk","text":"a"}}}"#,
        );
        lines.push('\n');
        fs::write(tmp.join("updates.jsonl"), &lines).unwrap();
        let (_, _, ls1) = parse_grok_dir("gp1", &tmp, t0, t0 + Duration::seconds(1), None);
        let live1 = ls1.unwrap();
        assert_eq!(live1.phase_started_at, Some(t0));

        // Append tool_call at t0+5s AND new agent_message_chunk at t0+25s in one poll batch!
        lines.push_str(
            r#"{"timestamp":"2026-12-26T08:30:05.000Z","params":{"update":{"sessionUpdate":"tool_call","name":"exec"}}}"#,
        );
        lines.push('\n');
        lines.push_str(
            r#"{"timestamp":"2026-12-26T08:30:25.000Z","params":{"update":{"sessionUpdate":"agent_message_chunk","text":"b"}}}"#,
        );
        lines.push('\n');
        fs::write(tmp.join("updates.jsonl"), &lines).unwrap();

        let (_, _, ls2) = parse_grok_dir(
            "gp1",
            &tmp,
            t0 + Duration::seconds(25),
            t0 + Duration::seconds(28),
            Some((live1.phase.clone(), t0, live1.last_activity)),
        );
        let live2 = ls2.unwrap();
        assert_eq!(live2.phase, "generating");
        assert_eq!(
            live2.phase_started_at,
            Some(t0 + Duration::seconds(25)),
            "phase_started_at must reset to t0+25s after intervening tool_call instead of reusing t0"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_turn_id_null_fallback_elapsed_exclusion_exact_line_cut_and_future_sub_500ms_guard() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-grok-edge-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-26T08:40:30.000Z").unwrap().with_timezone(&Utc);
        fs::write(tmp.join("summary.json"), r#"{"current_model_id":"grok-4"}"#).unwrap();
        fs::write(
            tmp.join("usage.json"),
            r#"{"turns":[{"turnNumber":2,"primaryModelId":"grok-4","outputTokens":1200,"startedAt":"2026-12-26T08:40:00Z"}]}"#,
        )
        .unwrap();

        // 1) turnId="abc" + turnNumber=2 matches usage turnNumber=2;
        // 2) Duplicate with responseId=null + turnId="g1" deduplicates cleanly;
        // 3) Wall-clock elapsed_ms fallback (apiDurationMs=0) excluded from pure-LLM buckets;
        // 4) Future sub-500ms call (end=now+200ms, apiDurationMs=100ms) REJECTED!
        let updates = [
            r#"{"timestamp":"2026-12-26T08:40:10.000Z","params":{"update":{"sessionUpdate":"turn_completed","responseId":null,"turnId":"abc","turnNumber":2,"modelId":"grok-4","usage":{"outputTokens":600,"apiDurationMs":6000}}}}"#,
            r#"{"timestamp":"2026-12-26T08:40:10.000Z","params":{"update":{"sessionUpdate":"turn_completed","responseId":null,"turnId":"abc","turnNumber":2,"modelId":"grok-4","usage":{"outputTokens":600,"apiDurationMs":6000}}}}"#,
            r#"{"timestamp":"2026-12-26T08:40:20.000Z","params":{"update":{"sessionUpdate":"turn_completed","responseId":"r_wall","turnNumber":2,"modelId":"grok-4","elapsed_ms":60000,"usage":{"outputTokens":600,"apiDurationMs":0}}}}"#,
            r#"{"timestamp":"2026-12-26T08:40:30.200Z","params":{"update":{"sessionUpdate":"turn_completed","responseId":"r_future","turnNumber":2,"modelId":"grok-4","usage":{"outputTokens":300,"apiDurationMs":100}}}}"#,
        ]
        .join("\n");
        fs::write(tmp.join("updates.jsonl"), format!("{updates}\n")).unwrap();

        let (turn_opt, samples, _) = parse_grok_dir("ge1", &tmp, now, now, None);
        // Must have exactly 2 samples (deduped "abc" + "r_wall"); future sub-500ms "r_future" MUST be rejected!
        assert_eq!(samples.len(), 2);
        assert!(samples.iter().all(|s| s.sample_key.as_deref() != Some("grok-r_future")));
        let turn = turn_opt.unwrap();
        assert_eq!(turn.turn_model_buckets.len(), 1, "turnId+turnNumber match must populate pure-LLM bucket");
        assert_eq!(
            turn.turn_model_buckets[0].output_tokens, 600,
            "elapsed_ms fallback must not contaminate pure-LLM bucket"
        );
        assert!((turn.turn_model_buckets[0].duration_secs - 6.0).abs() < 0.05);

        // Exact 256 KiB line boundary cut: preceding byte is '\n', sole turn_completed sits at exact start_off!
        let sole = r#"{"timestamp":"2026-12-26T08:40:15.000Z","params":{"update":{"sessionUpdate":"turn_completed","responseId":"r_exact","turnNumber":2,"modelId":"grok-4","usage":{"outputTokens":500,"apiDurationMs":5000}}}}"#;
        let filler_line = format!(
            "{{\"timestamp\":\"2026-12-26T08:40:16.000Z\",\"params\":{{\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"text\":\"{}\"}}}}}}\n",
            "x".repeat(900)
        );
        let mut suffix = format!("{sole}\n");
        while suffix.len() < 256 * 1024 {
            suffix.push_str(&filler_line);
        }
        // Trim suffix to EXACTLY 256 KiB by padding a final short line!
        let exact_tail_len = 256 * 1024;
        let mut exact_suffix = format!("{sole}\n");
        while exact_suffix.len() + filler_line.len() + 200 <= exact_tail_len {
            exact_suffix.push_str(&filler_line);
        }
        let rem = exact_tail_len - exact_suffix.len();
        let pad_hdr = r#"{"timestamp":"2026-12-26T08:40:17.000Z","params":{"update":{"sessionUpdate":"agent_message_chunk","text":""#;
        let pad_ftr = "\"}}}\n";
        let pad_len = rem - pad_hdr.len() - pad_ftr.len();
        exact_suffix.push_str(pad_hdr);
        exact_suffix.push_str(&"a".repeat(pad_len));
        exact_suffix.push_str(pad_ftr);
        assert_eq!(exact_suffix.len(), exact_tail_len);
        let prefix = "old-prefix-line\n";
        fs::write(tmp.join("updates.jsonl"), format!("{prefix}{exact_suffix}")).unwrap();

        let (_, exact_samples, _) = parse_grok_dir("ge2", &tmp, now, now, None);
        assert_eq!(
            exact_samples.len(),
            1,
            "exact line-boundary 256 KiB cut must preserve the complete first line"
        );
        assert_eq!(exact_samples[0].sample_key.as_deref(), Some("grok-r_exact"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn turn_llm_tracker_257_plus_calls_update_folded_key_exact_and_maps_bounded() {
        let mut tracker = TurnLlmTracker::default();
        for i in 0..300usize {
            tracker.record(Some(&format!("k{i}")), Some("gpt-6.3-astra"), Some("max"), 100, 1.0);
        }
        assert_eq!(tracker.active_calls.len(), MAX_TURN_ACTIVE_CALL_KEYS);
        // Now update folded key k0 from 100 -> 110 tokens: MUST add ONLY +10 tokens and 0.0 extra secs!
        tracker.record(Some("k0"), Some("gpt-6.3-astra"), Some("max"), 110, 1.0);
        let (out, secs, buckets) = tracker.totals();
        assert_eq!(out, 300 * 100 + 10);
        assert!((secs - 300.0).abs() < 0.01);
        assert_eq!(buckets.len(), 1);
        assert!((buckets[0].max_call_tok_s - 110.0).abs() < 0.01);

        // Verify Codex applied_response_usage stays bounded past MAX_USAGE_TRACK_ENTRIES!
        let base = DateTime::parse_from_rfc3339("2026-12-26T09:00:00Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("bound".into(), PathBuf::from("."), "Codex".into());
        st.process_line(
            br#"{"timestamp":"2026-12-26T09:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t_b"}}"#,
            base,
        );
        for i in 0..1100usize {
            let line = format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r{i}","model":"gpt-6.3","usage":{{"output_tokens":10}}}}}}"#,
                (base + Duration::milliseconds((i as i64) + 1)).to_rfc3339()
            );
            st.process_line(line.as_bytes(), base + Duration::seconds(20));
        }
        assert!(st.applied_response_usage.len() <= MAX_USAGE_TRACK_ENTRIES);
        assert!(st.seen_response_ids.len() <= MAX_SEEN_RESPONSE_IDS);
    }

    #[test]
    fn claude_streaming_null_id_to_valid_message_id_migrates_without_splitting_and_clears_bounds() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T07:10:30Z").unwrap().with_timezone(&Utc);
        let mut st = ClaudeFileState::new("cl-mig".into());
        for l in [
            r#"{"timestamp":"2026-12-26T07:10:10.000Z","type":"user","message":{"content":"hi"}}"#,
            r#"{"timestamp":"2026-12-26T07:10:14.000Z","type":"assistant","requestId":"req_42","message":{"id":null,"model":"claude-opus","stop_reason":null,"usage":{"output_tokens":120}}}"#,
            r#"{"timestamp":"2026-12-26T07:10:18.000Z","type":"assistant","requestId":"req_42","message":{"id":"msg_42","model":"claude-opus","stop_reason":"end_turn","usage":{"output_tokens":300}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        let turn = st.to_turn(now).unwrap();
        assert_eq!(turn.output_tokens, 300, "null->message.id upgrade must not sum 120+300");
        assert_eq!(st.samples.len(), 1);
        assert_eq!(st.samples[0].sample_key.as_deref(), Some("msg_42"));
        assert!(
            (st.samples[0].duration_secs() - 8.0).abs() < 0.05,
            "upgraded message must preserve original user boundary at 07:10:10 (got {}s)",
            st.samples[0].duration_secs()
        );

        // A new user turn starts a fresh message and alias table.
        st.process_line(
            br#"{"timestamp":"2026-12-26T07:10:20.000Z","type":"user","message":{"content":"turn 2"}}"#,
            now,
        );
        assert!(st.messages.is_empty());
        assert!(st.req_to_msg_key.is_empty());
    }

    #[test]
    fn codex_bootstrap_exact_start_updates_phase_started_and_big_bom_head_parses() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T03:01:35Z").unwrap().with_timezone(&Utc);
        let mut st = CodexFileState::new("boot_ph".into(), PathBuf::from("."), "Codex".into());
        st.process_line(
            br#"{"timestamp":"2026-12-26T03:01:28.935Z","type":"response_item","payload":{"type":"reasoning"}}"#,
            now,
        );
        st.process_line(
            br#"{"timestamp":"2026-12-26T03:01:28.936Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"Reasoning"},"started_at_ms":1798254084421}}"#,
            now,
        );
        // Before token_usage_record arrives, live_session phase_started_at MUST already reflect exact 24.421s!
        let ls = st.to_live_session(now).unwrap();
        assert_eq!(
            ls.phase_started_at,
            Some(DateTime::parse_from_rfc3339("2026-12-26T03:01:24.421Z").unwrap().with_timezone(&Utc))
        );

        // >1 MiB BOM + CRLF cold-start files parse head metadata for both Codex and AGY!
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-bom-big-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let filler = format!("{{\"type\":\"noop\",\"pad\":\"{}\"}}\r\n", "z".repeat(4000));
        let mut big_codex = String::from(
            "\u{feff}{\"timestamp\":\"2026-12-26T03:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"cwd\":\"D:/projects/DemoRepo\"}}\r\n",
        );
        while big_codex.len() < (BOOTSTRAP_TAIL_BYTES as usize) + 8192 {
            big_codex.push_str(&filler);
        }
        big_codex.push_str("{\"timestamp\":\"2026-12-26T03:01:20Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"tb\"}}\r\n");
        let cpath = tmp.join("big_codex.jsonl");
        fs::write(&cpath, &big_codex).unwrap();
        let mut cst = CodexFileState::new("bc".into(), tmp.clone(), "Codex".into());
        cst.poll_file(&cpath, now);
        assert_eq!(cst.project_name.as_deref(), Some("DemoRepo"));

        let mut big_agy = String::from(
            "\u{feff}{\"step_index\":1,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"2026-12-26T03:00:00Z\",\"content\":\"Big BOM Title\"}\r\n",
        );
        while big_agy.len() < (BOOTSTRAP_TAIL_BYTES as usize) + 8192 {
            big_agy.push_str(&filler);
        }
        big_agy.push_str("{\"step_index\":99,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"2026-12-26T03:01:20Z\",\"model\":\"gemini-4-neon\",\"output_tokens\":200,\"tool_calls\":[]}\r\n");
        let apath = tmp.join("big_agy.jsonl");
        fs::write(&apath, &big_agy).unwrap();
        let mut ast = AgyFileState::new("ba".into());
        ast.poll_file(&apath, now);
        assert_eq!(ast.title.as_deref(), Some("Big BOM Title"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refresh_keeps_recorded_response_monotonic_across_empty_window_tick() {
        let tmp = std::env::temp_dir().join(format!("zgs-scanner-mono-gap-{}", uuid::Uuid::new_v4().simple()));
        let paths = isolated_paths(&tmp);
        let sessions_dir = paths.codex_home.join("sessions").join("2026").join("12").join("26");
        fs::create_dir_all(&sessions_dir).unwrap();
        let rollout = sessions_dir.join("rollout-2026-12-26T09-00-00-sid_mg.jsonl");

        let now = Utc::now();
        let t0 = now - Duration::seconds(20);
        // Simulate prior high-water mark at `t0` still inside [now-30s, now].
        let mut scanner = UnifiedConversationScanner::new();
        scanner.last_recorded_response_at = Some(t0);

        // Tick 1: empty window -> output None, but internal high-water mark preserved!
        let snap1 = scanner.refresh(&paths, now);
        assert!(snap1.live_rate.latest_response_at.is_none());
        assert_eq!(scanner.last_recorded_response_at, Some(t0));

        // Tick 2: slightly earlier response at `t0 - 1s` arrives while `t0` is still within 30s -> must clamp to `t0`!
        let earlier = t0 - Duration::seconds(1);
        let lines = [
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t1"}}}}"#,
                (earlier - Duration::seconds(4)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r_e","model":"gpt-6.3","usage":{{"output_tokens":400}}}}}}"#,
                earlier.to_rfc3339()
            ),
        ];
        fs::write(&rollout, format!("{}\n", lines.join("\n"))).unwrap();
        let snap2 = scanner.refresh(&paths, now + Duration::seconds(1));
        assert_eq!(snap2.live_rate.latest_response_at, Some(t0));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn all_providers_reject_future_skewed_samples_consistently_in_turn_and_rate() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T10:00:00Z").unwrap().with_timezone(&Utc);
        let start = now - Duration::seconds(5);
        let future_end = now + Duration::seconds(10); // > FUTURE_CLOCK_SKEW_SECS (5s)

        // Codex
        let mut cst = CodexFileState::new("cfut".into(), PathBuf::from("."), "Codex".into());
        cst.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"tf1"}}}}"#,
                start.to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        cst.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"rf1","model":"gpt-6.3","usage":{{"output_tokens":500}}}}}}"#,
                future_end.to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        assert!(cst.samples.is_empty());
        assert!(cst.to_turn(now).unwrap().turn_model_buckets.is_empty());

        // Claude
        let mut clst = ClaudeFileState::new("clfut".into());
        clst.process_line(
            format!(r#"{{"timestamp":"{}","type":"user","message":{{"content":"hi"}}}}"#, start.to_rfc3339())
                .as_bytes(),
            now,
        );
        clst.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"assistant","message":{{"id":"mf1","model":"claude-opus","stop_reason":"end_turn","usage":{{"output_tokens":500}}}}}}"#,
                future_end.to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        assert!(clst.samples.is_empty());
        assert!(clst.to_turn(now).unwrap().turn_model_buckets.is_empty());

        // AGY (tool step with future created_at > now + 5s)
        let mut ast = AgyFileState::new("afut".into());
        ast.process_line(
            format!(
                r#"{{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon","output_tokens":500,"tool_calls":[{{"name":"r"}}]}}"#,
                start.to_rfc3339()
            )
            .as_bytes(),
            now,
            now,
            true,
        );
        ast.process_line(
            format!(
                r#"{{"step_index":2,"type":"GENERIC","status":"DONE","created_at":"{}"}}"#,
                future_end.to_rfc3339()
            )
            .as_bytes(),
            now,
            now,
            true,
        );
        assert!(ast.samples.is_empty());
        assert!(ast.to_turn(now).unwrap().turn_model_buckets.is_empty());
    }

    #[test]
    fn agy_same_batch_update_preserves_elapsed_time() {
        let now = Utc::now();
        let t0 = now - Duration::seconds(20);
        let mut st = AgyFileState::new("agy-r301".into());
        st.process_line(
            format!(
                r#"{{"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon","output_tokens":200,"tool_calls":[]}}"#,
                t0.to_rfc3339()
            )
            .as_bytes(),
            t0 + Duration::seconds(19),
            t0 + Duration::seconds(19),
            true,
        );
        st.process_line(
            format!(
                r#"{{"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon","output_tokens":350,"tool_calls":[]}}"#,
                t0.to_rfc3339()
            )
            .as_bytes(),
            t0 + Duration::seconds(19),
            t0 + Duration::seconds(19),
            true,
        );
        st.flush_pending_planner(t0 + Duration::seconds(19), t0 + Duration::seconds(19));
        assert_eq!(st.samples.len(), 1);
        assert_eq!(st.samples[0].output_tokens, 350);
        assert!(
            (st.samples[0].duration_secs() - 19.0).abs() < 0.2,
            "same-batch step update must keep 19s duration (got {}s)",
            st.samples[0].duration_secs()
        );
        let turn = st.to_turn(t0 + Duration::seconds(19)).unwrap();
        assert!((turn.turn_llm_duration_secs - 19.0).abs() < 0.2);
    }

    #[test]
    fn agy_cold_rejection_survives_done_replay() {
        let now = Utc::now();
        let tmp = std::env::temp_dir().join(format!("zgs-r302-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let p = tmp.join("rej_replay.jsonl");
        let r0 = now - Duration::seconds(420);
        let mut content = format!(
            "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{}\",\"model\":\"gemini-4-neon\",\"output_tokens\":500,\"tool_calls\":[]}}\n",
            r0.to_rfc3339()
        );
        fs::write(&p, &content).unwrap();
        let f1 = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f1.set_modified(std::time::SystemTime::from(r0 + Duration::seconds(400))).unwrap();
        let mut st_rej = AgyFileState::new("agy-r302".into());
        st_rej.poll_file(&p, r0 + Duration::seconds(405));
        assert!(st_rej.samples.is_empty());

        // Replay exact DONE (and even positive-delta DONE!) on live poll 5s later -> MUST STILL BE EMPTY!
        content.push_str(&format!(
            "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{}\",\"model\":\"gemini-4-neon\",\"output_tokens\":520,\"tool_calls\":[]}}\n",
            r0.to_rfc3339()
        ));
        fs::write(&p, &content).unwrap();
        let f2 = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f2.set_modified(std::time::SystemTime::from(r0 + Duration::seconds(410))).unwrap();
        st_rej.poll_file(&p, r0 + Duration::seconds(410));
        assert!(
            st_rej.samples.is_empty(),
            "cold-rejected AGY step must stay rejected across DONE replay on live poll"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_prior_turn_without_turn_id_never_leaks_into_new_turn() {
        let tmp = std::env::temp_dir().join(format!("zgs-r303-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-26T11:00:20Z").unwrap().with_timezone(&Utc);
        fs::write(tmp.join("summary.json"), r#"{"current_model_id":"grok-4"}"#).unwrap();
        fs::write(
            tmp.join("usage.json"),
            r#"{"turns":[{"turnNumber":2,"primaryModelId":"grok-4","outputTokens":0,"startedAt":"2026-12-26T11:00:10Z"}]}"#,
        )
        .unwrap();
        // Prior-turn turn_completed has responseId ONLY (no turnNumber / turnId) and ended 1s BEFORE new turn startedAt!
        let updates = [
            r#"{"timestamp":"2026-12-26T11:00:09.000Z","params":{"update":{"sessionUpdate":"turn_completed","responseId":"old_resp","modelId":"grok-4","usage":{"outputTokens":500,"apiDurationMs":5000}}}}"#,
            r#"{"timestamp":"2026-12-26T11:00:12.000Z","params":{"update":{"sessionUpdate":"agent_message_chunk","text":"new"}}}"#,
        ]
        .join("\n");
        fs::write(tmp.join("updates.jsonl"), format!("{updates}\n")).unwrap();

        let (turn_opt, samples, _) = parse_grok_dir("g_r303", &tmp, now, now, None);
        assert_eq!(samples.len(), 1, "prior sample still counts in 30s confirmed throughput");
        assert!(samples[0].turn_id.is_none(), "non-matching turn-less sample must not inherit new turn_id");
        let turn = turn_opt.unwrap();
        assert_eq!(turn.turn_llm_output_tokens, 0);
        assert!(turn.last_response_tok_s.is_none());
        assert!(turn.turn_model_buckets.is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_missing_turn_ids_are_unique() {
        let now = Utc::now();

        let mut st_tid = CodexFileState::new("r304".into(), PathBuf::from("."), "Codex".into());
        for l in [
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":null}}}}"#,
                (now - Duration::seconds(15)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3","usage":{{"output_tokens":500}}}}}}"#,
                (now - Duration::seconds(10)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_complete"}}}}"#,
                (now - Duration::seconds(10)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started"}}}}"#,
                (now - Duration::seconds(5)).to_rfc3339()
            ),
        ] {
            st_tid.process_line(l.as_bytes(), now);
        }
        let t_new = st_tid.to_turn(now).unwrap();
        assert_eq!(t_new.turn_id, "turn-2");
        assert!(t_new.last_response_tok_s.is_none());
    }

    #[test]
    fn codex_usage_correction_freezes_while_waiting_for_tools() {
        let now = Utc::now();
        let t_base = now - Duration::seconds(20);
        let mut st_frz = CodexFileState::new("r305".into(), PathBuf::from("."), "Codex".into());
        for l in [
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t1"}}}}"#,
                t_base.to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"function_call","call_id":"c1"}}}}"#,
                (t_base + Duration::seconds(5)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"function_call","call_id":"c2"}}}}"#,
                (t_base + Duration::seconds(5)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3","usage":{{"output_tokens":400}}}}}}"#,
                (t_base + Duration::seconds(5)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"function_call_output","call_id":"c2"}}}}"#,
                (t_base + Duration::seconds(8)).to_rfc3339()
            ),
            // Late output correction arrives at +9s while c1 is STILL executing!
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3","usage":{{"output_tokens":480}}}}}}"#,
                (t_base + Duration::seconds(9)).to_rfc3339()
            ),
        ] {
            st_frz.process_line(l.as_bytes(), now);
        }
        assert_eq!(st_frz.phase, "tools");
        assert_eq!(st_frz.samples.len(), 1);
        assert_eq!(st_frz.samples[0].output_tokens, 480);
        assert!(
            (st_frz.samples[0].duration_secs() - 5.0).abs() < 0.05,
            "r1 duration must stay frozen at 5.0s during tool wait (got {}s)",
            st_frz.samples[0].duration_secs()
        );
    }

    #[test]
    fn codex_input_only_then_output_materializes_sample() {
        let now = Utc::now();
        let mut st_zero = CodexFileState::new("r306".into(), PathBuf::from("."), "Codex".into());
        for l in [
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"tz"}}}}"#,
                (now - Duration::seconds(6)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"rz","model":"gpt-6.3","usage":{{"input_tokens":1000}}}}}}"#,
                (now - Duration::seconds(2)).to_rfc3339()
            ),
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"rz","model":"gpt-6.3","usage":{{"input_tokens":1000,"output_tokens":300}}}}}}"#,
                (now - Duration::seconds(1)).to_rfc3339()
            ),
        ] {
            st_zero.process_line(l.as_bytes(), now);
        }
        assert_eq!(st_zero.samples.len(), 1, "0->300 output update must materialize live sample");
        let rate_z = compute_live_rate(&st_zero.samples, &[], now);
        assert!((rate_z.measured_tok_s - 10.0).abs() < 0.1);
    }

    #[test]
    fn codex_old_response_replay_keeps_next_call_intact() {
        let now = Utc::now();
        let mut st_1025 = CodexFileState::new("r309".into(), PathBuf::from("."), "Codex".into());
        let start_1025 = now - Duration::seconds(600);
        st_1025.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t_1025"}}}}"#,
                start_1025.to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        for i in 0..1025usize {
            let ts = start_1025 + Duration::milliseconds((i as i64 + 1) * 400);
            let out_ts = ts + Duration::milliseconds(100);
            st_1025.process_line(
                format!(
                    r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"custom_tool_call","call_id":"c{i}"}}}}"#,
                    ts.to_rfc3339()
                )
                .as_bytes(),
                now,
            );
            st_1025.process_line(
                format!(
                    r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r{i}","model":"gpt-6.3","usage":{{"output_tokens":100}}}}}}"#,
                    ts.to_rfc3339()
                )
                .as_bytes(),
                now,
            );
            st_1025.process_line(
                format!(
                    r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"custom_tool_call_output","call_id":"c{i}"}}}}"#,
                    out_ts.to_rfc3339()
                )
                .as_bytes(),
                now,
            );
        }
        let next_start = st_1025.llm_call_start.expect("next call active after call #1024 output");
        assert_eq!(st_1025.turn_output, 1025 * 100);
        // Replay r0 -> must NOT add 100 to turn_output and must NOT clear next_start!
        st_1025.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"r0","model":"gpt-6.3","usage":{{"output_tokens":100}}}}}}"#,
                (now - Duration::seconds(1)).to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        assert_eq!(st_1025.turn_output, 1025 * 100);
        assert_eq!(st_1025.llm_call_start, Some(next_start));
    }

    #[test]
    fn codex_partial_future_results_use_effective_duration() {
        let now = Utc::now();
        let mut st_pf = CodexFileState::new("r310".into(), PathBuf::from("."), "Codex".into());
        st_pf.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"task_started","turn_id":"tpf"}}}}"#,
                (now - Duration::seconds(5)).to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        st_pf.process_line(
            format!(
                r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"rpf","model":"gpt-6.3","usage":{{"output_tokens":300}}}}}}"#,
                (now + Duration::seconds(2)).to_rfc3339()
            )
            .as_bytes(),
            now,
        );
        let t_pf = st_pf.to_turn(now).unwrap();
        let r_pf = compute_live_rate(&st_pf.samples, &[], now);
        assert!((t_pf.last_response_tok_s.unwrap() - 60.0).abs() < 0.2);
        assert!((r_pf.sessions[0].last_response_tok_s.unwrap() - 60.0).abs() < 0.2);
        assert!((t_pf.turn_llm_duration_secs - 5.0).abs() < 0.05);
    }

    #[test]
    fn claude_partial_chunk_preserves_input() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T12:00:30Z").unwrap().with_timezone(&Utc);
        let mut st = ClaudeFileState::new("cl-r307".into());
        for l in [
            r#"{"timestamp":"2026-12-26T12:00:10.000Z","type":"user","message":{"content":"hi"}}"#,
            // Chunk 1: large input_tokens=1000, output_tokens=0, id=null
            r#"{"timestamp":"2026-12-26T12:00:14.000Z","type":"assistant","requestId":"req_7","message":{"id":null,"model":"claude-opus","stop_reason":null,"usage":{"input_tokens":1000,"output_tokens":0}}}"#,
            // Final chunk: id=msg_7, output_tokens=300, omits input_tokens!
            r#"{"timestamp":"2026-12-26T12:00:18.000Z","type":"assistant","requestId":"req_7","message":{"id":"msg_7","model":"claude-opus","stop_reason":"end_turn","usage":{"output_tokens":300}}}"#,
        ] {
            st.process_line(l.as_bytes(), now);
        }
        let turn = st.to_turn(now).unwrap();
        assert_eq!(turn.input_tokens, Some(1000));
        assert_eq!(
            turn.output_tokens, 300,
            "partial final chunk omitting input_tokens must still advance output_tokens to 300"
        );
        assert_eq!(turn.turn_llm_output_tokens, 300);
    }

    #[test]
    fn claude_evicted_messages_stay_idempotent_while_receipts_are_retained() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T12:00:30Z").unwrap().with_timezone(&Utc);
        let mut st_big = ClaudeFileState::new("cl-r311".into());
        st_big.process_line(
            br#"{"timestamp":"2026-12-26T11:50:00.000Z","type":"user","message":{"content":"long"}}"#,
            now,
        );
        let count = MAX_USAGE_TRACK_ENTRIES + 5;
        for i in 0..count {
            let line = format!(
                r#"{{"timestamp":"2026-12-26T11:55:00.000Z","type":"assistant","message":{{"id":"m{i}","model":"claude-opus","stop_reason":"tool_use","usage":{{"output_tokens":10}}}}}}"#
            );
            st_big.process_line(line.as_bytes(), now);
        }
        assert!(st_big.messages.len() <= MAX_USAGE_TRACK_ENTRIES);
        for value in [10, 10, 15, 15] {
            let correction = json!({"timestamp":now,"type":"assistant","message":{"id":"m0","usage":{"output_tokens":value}}});
            st_big.process_line(correction.to_string().as_bytes(), now);
            let turn = st_big.to_turn(now).unwrap();
            assert_eq!(turn.output_tokens, (count as i64 - 1) * 10 + value);
            assert_eq!(turn.turn_llm_output_tokens, turn.output_tokens);
        }
    }

    #[test]
    fn codex_tail_probe_handles_over_64kib_trailing_line() {
        let tmp = std::env::temp_dir().join(format!("zgs-r308-{}", uuid::Uuid::new_v4().simple()));
        let paths = isolated_paths(&tmp);
        let sessions_dir = paths.codex_home.join("sessions").join("2026").join("12").join("26");
        fs::create_dir_all(&sessions_dir).unwrap();
        let now = Utc::now();

        // 26 files: #0..#23 top-24, #25 sits beyond top-24 and ends with a 90 KiB function_call_output line!
        for i in 0..26usize {
            let p = sessions_dir.join(format!("rollout-2026-12-26T00-00-{i:03}-big{i:03}.jsonl"));
            let content = if i == 25 {
                format!(
                    "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t_big_tail\"}}}}\n{{\"timestamp\":\"{}\",\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"call_id\":\"c1\",\"output\":\"{}\"}}}}\n",
                    (now - Duration::seconds(10)).to_rfc3339(),
                    (now - Duration::seconds(5)).to_rfc3339(),
                    "X".repeat(90 * 1024)
                )
            } else {
                format!(
                    "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t_d_{i}\"}}}}\n",
                    (now - Duration::hours(5)).to_rfc3339()
                )
            };
            fs::write(&p, content).unwrap();
            let st_time = std::time::SystemTime::now() - std::time::Duration::from_secs((i as u64 + 1) * 10);
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_modified(st_time).unwrap();
        }
        let mut scanner = UnifiedConversationScanner::new();
        let snap = scanner.refresh(&paths, now);
        assert!(
            snap.turns.iter().any(|t| t.turn_id == "t_big_tail" && t.phase == "generating"),
            "active rollout ending with a >64 KiB tool output line must still be discovered by tail probe"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    fn write_events(path: &Path, events: &[Value]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(path).unwrap();
        use std::io::Write;
        for event in events {
            writeln!(file, "{event}").unwrap();
        }
    }

    #[test]
    fn agy_old_done_does_not_close_a_new_turn_or_retime_history() {
        let now = Utc::now();
        let at = |s: i64| now - Duration::seconds(18 - s);
        let tmp = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let paths = isolated_paths(&tmp);
        let file = paths.agy_dir.join("brain/test/.system_generated/logs/transcript.jsonl");
        let mut events = vec![
            json!({"created_at":at(0),"type":"USER_INPUT","step_index":0}),
            json!({"created_at":at(1),"type":"PLANNER_RESPONSE","status":"DONE","step_index":1,"output_tokens":300}),
            json!({"created_at":at(6),"type":"SYSTEM_MESSAGE","step_index":2}),
            json!({"created_at":at(10),"type":"USER_INPUT","step_index":3}),
        ];
        let mut scanner = UnifiedConversationScanner::new();
        write_events(&file, &events);
        let before = scanner.refresh(&paths, now);
        events.push(events[1].clone());
        write_events(&file, &events);
        let after = scanner.refresh(&paths, now);
        let cold = UnifiedConversationScanner::new().refresh(&paths, now);
        fs::remove_dir_all(&tmp).unwrap();
        for snap in [before, after, cold] {
            let t = &snap.turns[0];
            assert_eq!((t.phase.as_str(), t.output_tokens, t.turn_llm_output_tokens), ("generating", 0, 0));
            assert_eq!(snap.live_rate.sessions[0].last_response_tok_s, Some(60.0));
            assert_eq!(snap.live_rate.total_tok_s, Some(26.0));
        }
    }

    #[test]
    fn grok_old_completion_cannot_change_current_turn_phase_or_boundaries() {
        let now = Utc::now();
        let at = |s: i64| now - Duration::seconds(18 - s);
        let tmp = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let paths = isolated_paths(&tmp);
        let dir = paths.grok_dir.join("sessions/test");
        let old = |time, n: Option<i64>| {
            json!({"timestamp":at(time),"params":{"update":{
            "sessionUpdate":"turn_completed","turnNumber":n,"responseId":"old",
            "usage":{"outputTokens":500,"apiDurationMs":5000}}}})
        };
        let chunk = json!({"timestamp":at(11),"params":{"update":{"sessionUpdate":"agent_message_chunk","turnNumber":2}}});
        write_events(
            &dir.join("usage.json"),
            &[json!({"turns":[{"turnNumber":2,"startedAt":at(10),"outputTokens":0}]})],
        );
        let mut scanner = UnifiedConversationScanner::new();
        for (i, events) in [
            vec![old(9, Some(1))],
            vec![old(9, Some(1)), chunk.clone(), old(9, Some(1))],
            vec![old(10, None), chunk.clone()],
            vec![chunk, old(17, Some(1))],
        ]
        .into_iter()
        .enumerate()
        {
            write_events(&dir.join("updates.jsonl"), &events);
            let snap = scanner.refresh(&paths, now);
            assert_eq!(snap.live_rate.generating_count, 1, "case {i}");
            let t = &snap.turns[0];
            assert_eq!(t.turn_llm_output_tokens, 0);
            assert_eq!(t.last_response_tok_s, None);
            assert_eq!(t.observed_at, at(if i == 0 { 10 } else { 11 }));
            if i == 1 || i == 2 {
                assert!((snap.live_rate.total_tok_s.unwrap() - 40.0).abs() < 1e-6);
            }
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn claude_usage_only_corrections_keep_the_original_completion_time() {
        let now = Utc::now();
        let mut state = ClaudeFileState::new("s".into());
        let mut feed = |sec: i64, msg: Value| {
            let mut line = msg;
            line["timestamp"] = json!(now - Duration::seconds(18 - sec));
            state.process_line(line.to_string().as_bytes(), now);
        };
        feed(0, json!({"type":"user","message":{"content":"hi"}}));
        feed(
            4,
            json!({"type":"assistant","message":{"id":"m1","model":"opus","stop_reason":"end_turn","usage":{"output_tokens":120}}}),
        );
        for i in 5..=6 {
            feed(i, json!({"type":"assistant","message":{"id":"m1","usage":{"output_tokens":300}}}));
        }
        let turn = state.to_turn(now).unwrap();
        assert!(turn.completed);
        assert_eq!((turn.output_tokens, turn.turn_llm_output_tokens), (300, 300));
        assert_eq!(turn.turn_llm_duration_secs, 4.0);
        assert_eq!(turn.turn_model_buckets[0].output_tokens, 300);
        assert_eq!(compute_live_rate(&state.samples, &[], now).measured_tok_s, 10.0);
    }

    #[test]
    fn codex_late_first_output_does_not_displace_newer_response_or_mark_active_turn_stale() {
        let now = Utc::now();
        let mut st = CodexFileState::new("s".into(), PathBuf::new(), "Codex".into());
        for (sec, kind, data) in [
            (0, "event_msg", json!({"type":"task_started"})),
            (3, "response_item", json!({"type":"function_call","call_id":"c1"})),
            (4, "token_usage_record", json!({"response_id":"r1","usage":{"output_tokens":0}})),
            (5, "response_item", json!({"type":"function_call_output","call_id":"c1"})),
            (9, "response_item", json!({"type":"function_call","call_id":"c2"})),
            (10, "token_usage_record", json!({"response_id":"r2","usage":{"output_tokens":500}})),
            (11, "token_usage_record", json!({"response_id":"r1","usage":{"output_tokens":40}})),
            (200, "response_item", json!({"type":"function_call_output","call_id":"c2"})),
        ] {
            let line = json!({"timestamp":now-Duration::seconds(206-sec),"type":kind,"payload":data});
            st.process_line(line.to_string().as_bytes(), now);
        }
        let t = st.to_turn(now).unwrap();
        assert_eq!(t.last_response_tok_s, Some(100.0));
        assert_eq!(t.phase, "generating");
        assert!(!t.stale);
        assert_eq!(t.observed_at, now - Duration::seconds(6));
    }

    #[test]
    fn dense_series_preserves_current_window_and_oldest_chart_point() {
        for (count, spacing, elapsed, rate, oldest) in
            [(64, 400, 28, 64.0, 0.0), (65, 400, 28, 65.0, 0.0), (90, 1000, 91, 29.0, 30.0)]
        {
            let now = Utc::now();
            let start = now - Duration::seconds(elapsed);
            let mut c = CodexFileState::new("s".into(), PathBuf::new(), "Codex".into());
            let mut a = AgyFileState::new("s".into());
            let mut cl = ClaudeFileState::new("s".into());
            for i in 1..=count {
                let end = start + Duration::milliseconds(i * spacing);
                let begin = end - Duration::milliseconds(spacing - 100);
                c.push_sample(begin, end, 30, None, None, Some(i.to_string()), now);
                a.upsert_sample(i, begin, end, 30, None, now);
                cl.upsert_sample(i.to_string(), begin, end, 30, None, None, now);
            }
            for samples in [&c.samples, &a.samples, &cl.samples] {
                let r = compute_live_rate(samples, &[], now);
                assert_eq!(r.measured_tok_s, rate);
                assert_eq!(r.sparkline_60s[0], oldest);
                assert_eq!(r.providers[0].sparkline_60s, r.sparkline_60s);
            }
        }
    }
    #[test]
    fn sweep_skips_terminal_reservations_before_the_active_grace_expires() {
        let now = Utc::now();
        let tmp = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let paths = isolated_paths(&tmp);
        for i in 0..408 {
            let path = paths.codex_home.join(format!("sessions/rollout-{i}.jsonl"));
            let event = if i == 144 { "task_started" } else { "task_complete" };
            write_events(&path, &[json!({"timestamp":now,"type":"event_msg","payload":{"type":event}})]);
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified((now - Duration::seconds(i + 1)).into())
                .unwrap();
        }
        let mut scanner = UnifiedConversationScanner::new();
        let _ = scanner.refresh(&paths, now);
        let second = scanner.refresh(&paths, now + Duration::seconds(10));
        fs::remove_dir_all(tmp).unwrap();
        assert_eq!(second.live_rate.generating_count, 1);
        assert!(scanner.codex_pending_active.is_empty());
        assert!(second.active_files <= 40);
    }

    #[test]
    fn overflow_retains_unrounded_time_integrals_then_ages_out() {
        let now = Utc::now();
        let mut state = ClaudeFileState::new("busy".into());
        let count = MAX_TURN_FOLDED_RECEIPTS + MAX_TURN_ACTIVE_CALL_KEYS + 8;
        for i in 0..count {
            let end = now - Duration::seconds(if i < 8 { 29 } else { 1 });
            state.upsert_sample(i.to_string(), end - Duration::seconds(2), end, 60, None, None, now);
        }
        let mut inputs = RateInputs::default();
        inputs.extend(&state.samples, &mut state.overflow, now);
        let rate = compute_rate_with_history(&inputs.samples, &[], &inputs.folded, now);
        assert_eq!(rate.measured_tok_s, (count * 2 - 8) as f64);
        assert_eq!(rate.sparkline_60s[58], (count * 2) as f64);
        assert!(state.overflow.evaluate(now + Duration::seconds(61)).is_none());
    }
}
