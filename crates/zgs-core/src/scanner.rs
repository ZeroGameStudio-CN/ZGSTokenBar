use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{AppPaths, read_to_string_bounded, sha256_hex};
use crate::rate::{
    FoldedContribution, FoldedWindow, LIVE_HISTORY_RETENTION_SECONDS, LiveOutputRate, LiveSessionState,
    RATE_WINDOW_SECONDS, ResponseSample, SAMPLE_HORIZON_SECS, compute_rate_with_history,
    normalize_sample_window,
};
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

const MAX_SESSIONS_PER_PROVIDER: usize = 24;
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
// Reuse scratch across lines in a poll, but don't let a single tool result set
// the lifetime allocation of every session. Incomplete lines keep their bytes.
const IDLE_LINE_CAPACITY: usize = 8 * 1024;
const EARLY_SKIP_THRESHOLD: usize = 64 * 1024;
const BOOTSTRAP_TAIL_BYTES: u64 = 1024 * 1024; // 1 MiB bootstrap tail for cold files
const CODEX_HOMES_CACHE_SECS: i64 = 30;
const CODEX_DISCOVERY_INTERVAL_SECS: i64 = 10;
const AGY_DISCOVERY_INTERVAL_SECS: i64 = 20;
const AGY_COLD_PROBE_BUDGET: usize = 64;
const AGY_MAX_PENDING_NEWBORN: usize = 8;
const CLAUDE_DISCOVERY_INTERVAL_SECS: i64 = 15;
const GROK_DISCOVERY_INTERVAL_SECS: i64 = 15;
const REFERENCE_SAMPLES: usize = 64;
const MAX_TURN_ACTIVE_CALL_KEYS: usize = 256;
const MAX_TURN_FOLDED_RECEIPTS: usize = 4096;
const MAX_TURN_FOLDED_BUCKETS: usize = 64;
const MAX_SEEN_RESPONSE_IDS: usize = MAX_TURN_FOLDED_RECEIPTS;
const MAX_USAGE_TRACK_ENTRIES: usize = MAX_TURN_FOLDED_RECEIPTS;
const MAX_PENDING_ACTIVE_PATHS: usize = 256;
const RUNNING_STALE_SECONDS: i64 = crate::rate::ACTIVE_PHASE_GRACE_SECONDS;

fn try_extend_bounded(buf: &mut Vec<u8>, bytes: &[u8], max_bytes: usize) -> bool {
    if buf.len().checked_add(bytes.len()).is_none_or(|n| n > max_bytes) {
        return false;
    }
    if buf.try_reserve(bytes.len()).is_err() {
        return false;
    }
    buf.extend_from_slice(bytes);
    true
}

/// Shared byte cursor for all append-only logs. An overlong, allocation-failed,
/// or truncated first line stays discarded until its newline, including across polling ticks.
#[derive(Default)]
struct JsonlCursor {
    modified: Option<std::time::SystemTime>,
    full_history: bool,
    offset: u64,
    partial: Vec<u8>,
    discarding: bool,
    giant_probed: bool,
}

enum CursorInput<'a> {
    Line(&'a [u8]),
    GiantPrefix(&'a [u8]),
}

impl JsonlCursor {
    fn open(path: &Path) -> Option<(File, u64)> {
        let mut file = File::open(path).ok()?;
        // The stream length can be newer than the NTFS directory entry.
        let len = file.seek(SeekFrom::End(0)).ok()?;
        Some((file, len))
    }

    fn read(&mut self, file: File, len: u64, mut line: impl FnMut(&[u8])) -> u64 {
        self.read_events(file, len, MAX_LINE_BYTES, |ev| match ev {
            CursorInput::Line(bytes) => {
                line(bytes);
                false
            }
            CursorInput::GiantPrefix(_) => false,
        })
    }

    fn read_events(
        &mut self,
        mut file: File,
        len: u64,
        max_line_bytes: usize,
        mut on_event: impl FnMut(CursorInput<'_>) -> bool,
    ) -> u64 {
        if !self.full_history && self.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            let start = len - BOOTSTRAP_TAIL_BYTES;
            let mut prev = [0u8];
            if file.seek(SeekFrom::Start(start - 1)).is_err() || file.read_exact(&mut prev).is_err() {
                return 0;
            }
            self.offset = start;
            self.discarding = prev[0] != b'\n';
            self.giant_probed = false;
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
                if !self.discarding {
                    if body.is_some() && self.partial.is_empty() {
                        if bytes.len() <= max_line_bytes {
                            on_event(CursorInput::Line(bytes));
                        }
                    } else if !try_extend_bounded(&mut self.partial, bytes, max_line_bytes) {
                        self.discarding = true;
                        self.giant_probed = false;
                        self.partial = Vec::new();
                    } else if body.is_some() {
                        on_event(CursorInput::Line(&self.partial));
                    } else if !self.giant_probed && self.partial.len() >= EARLY_SKIP_THRESHOLD {
                        self.giant_probed = true;
                        if on_event(CursorInput::GiantPrefix(&self.partial)) {
                            self.discarding = true;
                            self.partial = Vec::new();
                        }
                    }
                }
                if body.is_some() {
                    self.discarding = false;
                    self.giant_probed = false;
                    if self.partial.capacity() > IDLE_LINE_CAPACITY {
                        self.partial = Vec::new();
                    } else {
                        self.partial.clear();
                    }
                }
            }
        }
        if self.discarding {
            self.partial = Vec::new();
        } else if self.partial.capacity() > IDLE_LINE_CAPACITY && self.partial.len() <= IDLE_LINE_CAPACITY {
            // The final chunk can contain a whole large event followed by
            // the prefix of the next one. Keep that prefix, not the old slab.
            self.partial.shrink_to_fit();
        }
        self.offset - initial
    }
}

pub(crate) fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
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
        // Folded receipts can be much larger than the next turn. Reuse the
        // small active containers for ordinary turns, release the overflow.
        self.active_calls.clear();
        self.active_order.clear();
        self.folded.clear();
        self.folded_receipts = HashMap::new();
        self.folded_receipt_order = VecDeque::new();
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_remaining_percent: Option<f64>,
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
/// Reads each active log incrementally from its byte offset (zero full-file rescans, tiny memory),
/// and decouples full directory tree discovery from 2-second hot active-file polling.
pub struct UnifiedConversationScanner {
    enabled: [bool; 4],
    codex: HashMap<PathBuf, CodexFileState>,
    agy: HashMap<PathBuf, AgyFileState>,
    claude: HashMap<PathBuf, ClaudeFileState>,
    grok: HashMap<PathBuf, GrokSessionCache>,
    codex_homes_cache: Option<(PathBuf, DateTime<Utc>, Vec<PathBuf>)>,
    codex_discovery_at: Option<DateTime<Utc>>,
    codex_watch_stamps: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    codex_selected: Vec<(PathBuf, PathBuf)>,
    codex_last_sweep: Option<DateTime<Utc>>,
    codex_sweep_cursor: usize,
    codex_len_probe: HashMap<PathBuf, u64>,
    /// Active/recently-active tail candidates discovered while all 16 extra slots were occupied,
    /// retried on subsequent sweeps as soon as an idle extra slot becomes available.
    codex_pending_active: HashSet<PathBuf>,
    codex_pending_order: VecDeque<PathBuf>,
    agy_root_key: Option<(PathBuf, PathBuf)>,
    agy_roots_cache: Vec<PathBuf>,
    agy_cockpit_root_mtime: Option<std::time::SystemTime>,
    agy_brain_mtimes: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    agy_discovery_at: Option<DateTime<Utc>>,
    agy_cached_candidates: Vec<(String, PathBuf, PathBuf)>,
    agy_cached_overflow: Vec<(String, PathBuf, PathBuf)>,
    /// Historical `brain/<conv_id>` dirs confirmed outside `cutoff` (or missing transcript),
    /// paired with their directory mtime so untouched historical dirs are probed on a bounded rotation.
    agy_cold_dirs: HashMap<PathBuf, Option<std::time::SystemTime>>,
    agy_cold_cursor: usize,
    /// Fresh (<2h) `brain/<conv_id>` dirs created before their `transcript.jsonl` appeared;
    /// re-checked cheaply on fast ticks so newborn AGY sessions surface within 2s.
    agy_pending_newborn: Vec<PathBuf>,
    /// Learned mapping from Antigravity per-conversation SQLite model enum IDs to raw model strings.
    agy_enum_models: HashMap<u64, String>,
    /// Model names already mapped into `agy_enum_models`, to prioritize unseen models first.
    agy_learned_model_names: HashSet<String>,
    /// Count of `known_step_models` already queried from each donor conversation's SQLite DB.
    agy_db_learned_counts: HashMap<String, usize>,
    /// Overflow AGY conversation IDs (beyond the 24 active window) already inspected on cold-start misses.
    agy_overflow_donor_checked: HashSet<String>,
    claude_root_key: Option<PathBuf>,
    claude_discovery_at: Option<DateTime<Utc>>,
    claude_watch_stamps: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    claude_cached_candidates: Vec<PathBuf>,
    grok_root_key: Option<PathBuf>,
    grok_discovery_at: Option<DateTime<Utc>>,
    grok_watch_stamps: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    grok_cached_candidates: Vec<(String, PathBuf, DateTime<Utc>, Option<(u64, u64, u64)>)>,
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
            enabled: [true; 4],
            codex: HashMap::new(),
            agy: HashMap::new(),
            claude: HashMap::new(),
            grok: HashMap::new(),
            codex_homes_cache: None,
            codex_discovery_at: None,
            codex_watch_stamps: Vec::new(),
            codex_selected: Vec::new(),
            codex_last_sweep: None,
            codex_sweep_cursor: 0,
            codex_len_probe: HashMap::new(),
            codex_pending_active: HashSet::new(),
            codex_pending_order: VecDeque::new(),
            agy_root_key: None,
            agy_roots_cache: Vec::new(),
            agy_cockpit_root_mtime: None,
            agy_brain_mtimes: Vec::new(),
            agy_discovery_at: None,
            agy_cached_candidates: Vec::new(),
            agy_cached_overflow: Vec::new(),
            agy_cold_dirs: HashMap::new(),
            agy_cold_cursor: 0,
            agy_pending_newborn: Vec::new(),
            agy_enum_models: HashMap::new(),
            agy_learned_model_names: HashSet::new(),
            agy_db_learned_counts: HashMap::new(),
            agy_overflow_donor_checked: HashSet::new(),
            claude_root_key: None,
            claude_discovery_at: None,
            claude_watch_stamps: Vec::new(),
            claude_cached_candidates: Vec::new(),
            grok_root_key: None,
            grok_discovery_at: None,
            grok_watch_stamps: Vec::new(),
            grok_cached_candidates: Vec::new(),
            last_recorded_response_at: None,
            total_scanned_bytes: 0,
        }
    }

    /// Latest retained turn per Codex session. Stream files one at a time so
    /// the live monitor's file count, age and tail limits never truncate exports.
    pub fn codex_history(paths: &AppPaths, now: DateTime<Utc>) -> Vec<ConversationTurn> {
        let mut sessions = std::collections::BTreeMap::new();
        for home in paths.discover_codex_homes() {
            for folder in ["sessions", "archived_sessions"] {
                collect_recent_jsonl(&home.join(folder), DateTime::<Utc>::MIN_UTC, None, 4, &mut |p, _, len| {
                    let id = codex_session_id(&p);
                    if sessions.get(&id).is_none_or(|(_, _, size)| len > *size) {
                        sessions.insert(id, (home.clone(), p.to_owned(), len));
                    }
                });
            }
        }
        sessions
            .into_iter()
            .filter_map(|(id, (home, file, _))| {
                let mut st = CodexFileState::new(id, home, "Codex".into());
                st.cursor.full_history = true;
                st.poll_file(&file, now);
                st.to_turn(now)
            })
            .collect()
    }

    pub fn refresh(&mut self, paths: &AppPaths, now: DateTime<Utc>) -> ScanSnapshot {
        self.refresh_enabled(paths, now, [true; 4])
    }

    pub fn refresh_enabled(&mut self, paths: &AppPaths, now: DateTime<Utc>, enabled: [bool; 4]) -> ScanSnapshot {
        let mut turns = Vec::new();
        let mut samples = RateInputs::default();
        let mut live_sessions = Vec::new();
        if self.enabled != enabled {
            *self = Self::new();
            self.enabled = enabled;
        }
        if enabled[0] {
            self.scan_codex(paths, now, &mut turns, &mut samples, &mut live_sessions);
        }
        if enabled[1] {
            self.scan_agy(paths, now, &mut turns, &mut samples, &mut live_sessions);
        }
        if enabled[2] {
            self.scan_claude(paths, now, &mut turns, &mut samples, &mut live_sessions);
        }
        if enabled[3] {
            self.scan_grok(paths, now, &mut turns, &mut samples, &mut live_sessions);
        }
        let mut live_rate = compute_rate_with_history(samples.samples, &live_sessions, &samples.folded, now);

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

    fn cached_codex_homes(&mut self, paths: &AppPaths, now: DateTime<Utc>) -> Vec<PathBuf> {
        let reuse = self.codex_homes_cache.as_ref().is_some_and(|(root, ts, _)| {
            root == &paths.codex_home
                && now >= *ts
                && (now - *ts).num_seconds() < CODEX_HOMES_CACHE_SECS
        });
        if reuse {
            return self.codex_homes_cache.as_ref().map(|(_, _, h)| h.clone()).unwrap_or_default();
        }
        let homes = paths.discover_codex_homes();
        self.codex_homes_cache = Some((paths.codex_home.clone(), now, homes.clone()));
        homes
    }

    fn scan_codex(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut RateInputs,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let root_changed = self
            .codex_homes_cache
            .as_ref()
            .is_some_and(|(root, _, _)| root != &paths.codex_home);
        if root_changed {
            self.codex_discovery_at = None;
            self.codex_selected.clear();
            self.codex_watch_stamps.clear();
        }
        let homes = self.cached_codex_homes(paths, now);

        let watch_changed = !self.codex_watch_stamps.is_empty()
            && self
                .codex_watch_stamps
                .iter()
                .any(|(dir, prev)| dir_mtime(dir) != *prev);
        let do_sweep = self.codex_last_sweep.is_none()
            || self.codex_last_sweep.is_some_and(|prev| {
                now < prev || (now - prev).num_seconds() >= CODEX_DISCOVERY_INTERVAL_SECS
            });
        let need_discovery = self.codex_discovery_at.is_none()
            || self.codex_discovery_at.is_some_and(|prev| {
                now < prev || (now - prev).num_seconds() >= CODEX_DISCOVERY_INTERVAL_SECS
            })
            || self.codex_selected.is_empty()
            || watch_changed
            || do_sweep;

        if need_discovery {
            let cutoff = now - Duration::days(7);
            let recent_48h = now - Duration::hours(48);
            let mut candidates: Vec<(PathBuf, PathBuf, std::time::SystemTime, u64)> = Vec::new();
            let mut watch_dirs: Vec<PathBuf> = Vec::new();
            let utc_date = now.date_naive();
            let local_date = now.with_timezone(&Local).date_naive();

            for home in &homes {
                let sessions_dir = home.join("sessions");
                push_codex_watch_dirs(&sessions_dir, utc_date, local_date, &mut watch_dirs);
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
            self.codex_selected = selected;
            self.codex_discovery_at = Some(now);
            self.codex_watch_stamps = watch_dirs
                .into_iter()
                .map(|d| {
                    let mt = dir_mtime(&d);
                    (d, mt)
                })
                .collect();
        }

        let selected = self.codex_selected.clone();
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
        let root_key = (paths.agy_dir.clone(), paths.cockpit_agy_root.clone());
        let root_changed = self.agy_root_key.as_ref() != Some(&root_key);
        if root_changed {
            self.agy_root_key = Some(root_key);
            self.agy_roots_cache.clear();
            self.agy_brain_mtimes.clear();
            self.agy_discovery_at = None;
            self.agy_cached_candidates.clear();
            self.agy_cached_overflow.clear();
            self.agy_cold_dirs.clear();
            self.agy_cold_cursor = 0;
            self.agy_pending_newborn.clear();
        }
        let cockpit_root_mt = dir_mtime(&paths.cockpit_agy_root);
        let cockpit_root_changed = cockpit_root_mt != self.agy_cockpit_root_mtime;
        let brain_changed = !self.agy_brain_mtimes.is_empty()
            && self
                .agy_brain_mtimes
                .iter()
                .any(|(dir, prev)| dir_mtime(dir) != *prev);
        let periodic_due = self.agy_discovery_at.is_none()
            || self.agy_discovery_at.is_some_and(|prev| {
                now < prev || (now - prev).num_seconds() >= AGY_DISCOVERY_INTERVAL_SECS
            });
        let newborn_ready = !periodic_due
            && !brain_changed
            && !cockpit_root_changed
            && self
                .agy_pending_newborn
                .iter()
                .any(|tr| fs::metadata(tr).is_ok_and(|m| m.len() > 0));
        let need_discovery = periodic_due
            || self.agy_cached_candidates.is_empty()
            || cockpit_root_changed
            || brain_changed
            || newborn_ready;

        if need_discovery {
            if self.agy_roots_cache.is_empty() || cockpit_root_changed || periodic_due {
                self.agy_roots_cache = paths.discover_agy_dirs();
                self.agy_cockpit_root_mtime = cockpit_root_mt;
            }
            let cutoff = now - Duration::days(7);
            let mut by_conv: HashMap<String, (PathBuf, PathBuf, u64, std::time::SystemTime)> =
                HashMap::new();
            let mut seen_brain_dirs: HashSet<PathBuf> = HashSet::new();
            let mut deferred_cold: Vec<(String, PathBuf, PathBuf, Option<std::time::SystemTime>)> =
                Vec::new();
            let mut next_brain_mtimes: Vec<(PathBuf, Option<std::time::SystemTime>)> = Vec::new();
            let mut next_pending_newborn: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();

            let fresh_dir_cutoff = now - Duration::hours(2);
            let mut check_transcript = |conv_id: String,
                                        convs_dir: &Path,
                                        dir_path: PathBuf,
                                        dir_mt: Option<std::time::SystemTime>,
                                        cold_map: &mut HashMap<PathBuf, Option<std::time::SystemTime>>| {
                let transcript = dir_path
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if let Ok(meta) = fs::metadata(&transcript)
                    && meta.len() > 0
                    && let Ok(mt) = meta.modified()
                {
                    let dt: DateTime<Utc> = mt.into();
                    if dt >= cutoff {
                        cold_map.remove(&dir_path);
                        let replace = by_conv
                            .get(&conv_id)
                            .is_none_or(|(_, _, prev_len, prev_mt)| {
                                (meta.len(), mt) > (*prev_len, *prev_mt)
                            });
                        if replace {
                            by_conv.insert(conv_id, (convs_dir.to_path_buf(), transcript, meta.len(), mt));
                        }
                        return;
                    }
                    // Confirmed historical transcript outside cutoff: safe to mark cold.
                    cold_map.insert(dir_path, dir_mt);
                    return;
                }
                // Missing or 0-byte transcript: only mark cold once the conversation directory
                // itself is older than 2 hours so brand-new conversations mid-init are never skipped.
                if let Some(mt) = dir_mt.filter(|&mt| DateTime::<Utc>::from(mt) >= fresh_dir_cutoff) {
                    cold_map.remove(&dir_path);
                    next_pending_newborn.push((mt, transcript));
                } else {
                    cold_map.insert(dir_path, dir_mt);
                }
            };

            let agy_roots = self.agy_roots_cache.clone();
            for agy_root in &agy_roots {
                let brain = agy_root.join("brain");
                let convs_dir = agy_root.join("conversations");
                next_brain_mtimes.push((brain.clone(), dir_mtime(&brain)));
                let Ok(entries) = fs::read_dir(&brain) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() || !ft.is_dir() {
                        continue;
                    }
                    let p = entry.path();
                    seen_brain_dirs.insert(p.clone());
                    let entry_mt = entry.metadata().and_then(|m| m.modified()).ok();
                    let conv_id = entry.file_name().to_string_lossy().into_owned();
                    if self
                        .agy_cold_dirs
                        .get(&p)
                        .is_some_and(|cached_mt| *cached_mt == entry_mt)
                    {
                        deferred_cold.push((conv_id, convs_dir.clone(), p, entry_mt));
                    } else {
                        check_transcript(conv_id, &convs_dir, p, entry_mt, &mut self.agy_cold_dirs);
                    }
                }
            }

            // Bounded rotating re-probe across untouched historical `brain/<id>` dirs so a resumed
            // old conversation whose `brain/<id>` dir mtime stayed unchanged is still discovered.
            if !deferred_cold.is_empty() {
                deferred_cold.sort_by(|a, b| a.2.cmp(&b.2));
                let total_cold = deferred_cold.len();
                let start_idx = self.agy_cold_cursor % total_cold;
                let probe_n = total_cold.min(AGY_COLD_PROBE_BUDGET);
                for step in 0..probe_n {
                    let (conv_id, convs_dir, dir_path, dir_mt) =
                        deferred_cold[(start_idx + step) % total_cold].clone();
                    check_transcript(conv_id, &convs_dir, dir_path, dir_mt, &mut self.agy_cold_dirs);
                }
                self.agy_cold_cursor = (start_idx + probe_n) % total_cold;
            } else {
                self.agy_cold_cursor = 0;
            }
            self.agy_cold_dirs.retain(|k, _| seen_brain_dirs.contains(k));
            next_pending_newborn.sort_by(|a, b| b.0.cmp(&a.0));
            self.agy_pending_newborn = next_pending_newborn
                .into_iter()
                .take(AGY_MAX_PENDING_NEWBORN)
                .map(|(_, tr)| tr)
                .collect();
            self.agy_brain_mtimes = next_brain_mtimes;
            self.agy_discovery_at = Some(now);

            if by_conv.is_empty() {
                self.agy.clear();
                self.agy_db_learned_counts.clear();
                self.agy_cached_candidates.clear();
                self.agy_cached_overflow.clear();
                return;
            }
            let mut candidates: Vec<(String, PathBuf, PathBuf, std::time::SystemTime)> = by_conv
                .into_iter()
                .map(|(cid, (cdir, tr, _, mt))| (cid, cdir, tr, mt))
                .collect();
            candidates.sort_by(|a, b| b.3.cmp(&a.3));
            self.agy_cached_overflow = candidates
                .iter()
                .skip(MAX_SESSIONS_PER_PROVIDER)
                .take(16)
                .map(|(cid, cdir, p, _)| (cid.clone(), cdir.clone(), p.clone()))
                .collect();
            candidates.truncate(MAX_SESSIONS_PER_PROVIDER);
            self.agy_cached_candidates = candidates
                .into_iter()
                .map(|(cid, cdir, p, _)| (cid, cdir, p))
                .collect();

            let keep: HashSet<PathBuf> =
                self.agy_cached_candidates.iter().map(|(_, _, p)| p.clone()).collect();
            self.agy.retain(|k, _| keep.contains(k));
            let keep_cids: HashSet<&str> =
                self.agy_cached_candidates.iter().map(|(cid, _, _)| cid.as_str()).collect();
            self.agy_db_learned_counts.retain(|cid, _| keep_cids.contains(cid.as_str()));
        }

        if self.agy_cached_candidates.is_empty() {
            return;
        }
        let candidates = self.agy_cached_candidates.clone();
        let overflow_candidates = self.agy_cached_overflow.clone();

        // Phase A: poll all transcripts so every known `(step_index, model)` is up-to-date.
        for (conv_id, convs_dir, path) in &candidates {
            let state = self
                .agy
                .entry(path.clone())
                .or_insert_with(|| AgyFileState::new(conv_id.clone()));
            state.convs_dir = convs_dir.clone();
            self.total_scanned_bytes += state.poll_file(path, now);
        }

        // Phase B: for active AGY sessions whose transcript has not yet emitted a `PLANNER_RESPONSE`
        // with `model`, read the early numeric model enum from `conversations/<conv_id>.db` and map
        // it via dynamically learned `enum -> model` entries from already-settled AGY conversations.
        let phase_cutoff = now - Duration::seconds(crate::rate::ACTIVE_PHASE_GRACE_SECONDS);
        let default_convs_dir = paths.agy_dir.join("conversations");
        let mut unresolved_paths: Vec<PathBuf> = Vec::new();
        for (_, _, path) in &candidates {
            if let Some(state) = self.agy.get(path)
                && state.model.is_none()
                && (state.phase == "generating" || state.phase == "tools")
                && state.latest_observed_at().is_some_and(|t| t >= phase_cutoff)
            {
                unresolved_paths.push(path.clone());
            }
        }
        if !unresolved_paths.is_empty() {
            let mut missing_enums: Vec<u64> = Vec::new();
            for path in &unresolved_paths {
                if let Some(state) = self.agy.get_mut(path) {
                    let cdir = if state.convs_dir.as_os_str().is_empty() {
                        default_convs_dir.clone()
                    } else {
                        state.convs_dir.clone()
                    };
                    state.probe_early_db_enum(&cdir, now);
                    if let Some(enum_id) = state.provisional_model_enum {
                        if let Some(model) = self.agy_enum_models.get(&enum_id) {
                            state.provisional_model = Some(model.clone());
                        } else if !missing_enums.contains(&enum_id) {
                            missing_enums.push(enum_id);
                        }
                    }
                }
            }
            if !missing_enums.is_empty() {
                self.learn_agy_model_enums(&default_convs_dir, &missing_enums, &overflow_candidates);
                for path in &unresolved_paths {
                    if let Some(state) = self.agy.get_mut(path)
                        && let Some(enum_id) = state.provisional_model_enum
                        && let Some(model) = self.agy_enum_models.get(&enum_id)
                    {
                        state.provisional_model = Some(model.clone());
                    }
                }
            }
        }

        // Phase C: emit turns, live sessions, and rate samples with resolved early models.
        for (_, _, path) in candidates {
            if let Some(state) = self.agy.get_mut(&path) {
                if let Some(turn) = state.to_turn(now) {
                    turns.push(turn);
                }
                if let Some(ls) = state.to_live_session(now) {
                    live_sessions.push(ls);
                }
                samples.extend(&state.samples, &mut state.overflow, now);
            }
        }
    }

    fn learn_agy_model_enums(
        &mut self,
        default_convs_dir: &Path,
        target_enums: &[u64],
        overflow_candidates: &[(String, PathBuf, PathBuf)],
    ) {
        const MAX_DONOR_DB_OPENS: usize = 16;
        const MAX_OVERFLOW_DONOR_OPENS: usize = 8;

        let mut donors: Vec<(Option<DateTime<Utc>>, String, PathBuf, Vec<(i64, String)>)> = self
            .agy
            .values()
            .filter_map(|st| {
                if st.known_step_models.is_empty() {
                    return None;
                }
                let learned_cnt = self.agy_db_learned_counts.get(&st.conv_id).copied().unwrap_or(0);
                if st.known_step_models.len() <= learned_cnt {
                    return None;
                }
                let cdir = if st.convs_dir.as_os_str().is_empty() {
                    default_convs_dir.to_path_buf()
                } else {
                    st.convs_dir.clone()
                };
                Some((
                    st.latest_observed_at(),
                    st.conv_id.clone(),
                    cdir,
                    st.known_step_models.clone(),
                ))
            })
            .collect();
        donors.sort_by(|a, b| b.0.cmp(&a.0));

        let mut opens = 0usize;
        let mut deferred: Vec<(String, PathBuf, Vec<(i64, String)>)> = Vec::new();
        let all_mapped = |map: &HashMap<u64, String>| target_enums.iter().all(|id| map.contains_key(id));

        // Pass 1: dynamically skip donors whose models are already represented in `agy_learned_model_names`
        // so cold-start bursts of one model do not burn all 16 opens before reaching another model's donor.
        for (_, conv_id, convs_dir, step_models) in donors {
            if opens >= MAX_DONOR_DB_OPENS || all_mapped(&self.agy_enum_models) {
                return;
            }
            let has_unseen = step_models.iter().any(|(_, m)| !self.agy_learned_model_names.contains(m));
            if !has_unseen {
                deferred.push((conv_id, convs_dir, step_models));
                continue;
            }
            self.learn_agy_donor_db(&convs_dir, &conv_id, &step_models);
            self.agy_db_learned_counts.insert(conv_id, step_models.len());
            opens += 1;
        }

        // Pass 2: if a target enum is still unmapped (e.g., alternate enum for an already-seen model name),
        // fall back to deferred in-window donors.
        for (conv_id, convs_dir, step_models) in deferred {
            if opens >= MAX_DONOR_DB_OPENS || all_mapped(&self.agy_enum_models) {
                return;
            }
            self.learn_agy_donor_db(&convs_dir, &conv_id, &step_models);
            self.agy_db_learned_counts.insert(conv_id, step_models.len());
            opens += 1;
        }

        // Pass 3: cold-start burst fallback — if all 24 active slots are fresh `USER_INPUT`-only sessions,
        // inspect up to 8 settled transcripts just beyond the 24-session cap without adding them to `self.agy`.
        if all_mapped(&self.agy_enum_models) || opens >= MAX_DONOR_DB_OPENS {
            return;
        }
        let mut overflow_opens = 0usize;
        for (conv_id, convs_dir, transcript_path) in overflow_candidates {
            if opens >= MAX_DONOR_DB_OPENS
                || overflow_opens >= MAX_OVERFLOW_DONOR_OPENS
                || all_mapped(&self.agy_enum_models)
            {
                return;
            }
            if self.agy_overflow_donor_checked.contains(conv_id) {
                continue;
            }
            if self.agy_overflow_donor_checked.len() >= 512 {
                self.agy_overflow_donor_checked.clear();
            }
            self.agy_overflow_donor_checked.insert(conv_id.clone());
            let step_models = extract_agy_transcript_step_models(transcript_path);
            if step_models.is_empty() {
                continue;
            }
            self.learn_agy_donor_db(convs_dir, conv_id, &step_models);
            opens += 1;
            overflow_opens += 1;
        }
    }

    fn learn_agy_donor_db(&mut self, convs_dir: &Path, conv_id: &str, step_models: &[(i64, String)]) {
        let db_path = convs_dir.join(format!("{conv_id}.db"));
        let indices: Vec<i64> = step_models.iter().map(|(idx, _)| *idx).collect();
        let resolved = crate::agy_db::read_step_model_enums(&db_path, &indices);
        for (idx, enum_id) in resolved {
            if let Some((_, model_name)) = step_models.iter().find(|(s, _)| *s == idx) {
                self.agy_enum_models.insert(enum_id, model_name.clone());
                self.agy_learned_model_names.insert(model_name.clone());
            }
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
        if self.claude_root_key.as_ref() != Some(&projects) {
            self.claude_root_key = Some(projects.clone());
            self.claude_discovery_at = None;
            self.claude_watch_stamps.clear();
            self.claude_cached_candidates.clear();
        }
        let watch_changed = !self.claude_watch_stamps.is_empty()
            && self
                .claude_watch_stamps
                .iter()
                .any(|(dir, prev)| dir_mtime(dir) != *prev);
        let need_discovery = self.claude_discovery_at.is_none()
            || self.claude_discovery_at.is_some_and(|prev| {
                now < prev || (now - prev).num_seconds() >= CLAUDE_DISCOVERY_INTERVAL_SECS
            })
            || self.claude_cached_candidates.is_empty()
            || watch_changed;

        if need_discovery {
            let cutoff = now - Duration::days(14);
            let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
            // Depth 3 traverses `<projects>/<project-slug>/<session-uuid>/subagents/agent-*.jsonl`.
            collect_recent_jsonl(&projects, cutoff, None, 3, &mut |p, mt, _| {
                candidates.push((p, mt));
            });
            candidates.sort_by(|a, b| b.1.cmp(&a.1));
            candidates.truncate(MAX_SESSIONS_PER_PROVIDER);

            let paths_only: Vec<PathBuf> = candidates.into_iter().map(|(p, _)| p).collect();
            let keep: HashSet<PathBuf> = paths_only.iter().cloned().collect();
            self.claude.retain(|k, _| keep.contains(k));

            let mut watch_dirs = vec![projects.clone()];
            let mut seen_watch: HashSet<PathBuf> = [projects].into_iter().collect();
            for p in &paths_only {
                if let Some(parent) = p.parent()
                    && seen_watch.insert(parent.to_path_buf())
                    && watch_dirs.len() < 16
                {
                    watch_dirs.push(parent.to_path_buf());
                }
            }
            self.claude_watch_stamps = watch_dirs
                .into_iter()
                .map(|d| {
                    let mt = dir_mtime(&d);
                    (d, mt)
                })
                .collect();
            self.claude_cached_candidates = paths_only;
            self.claude_discovery_at = Some(now);
        }

        let candidates = self.claude_cached_candidates.clone();
        for path in candidates {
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
        if self.grok_root_key.as_ref() != Some(&sessions_dir) {
            self.grok_root_key = Some(sessions_dir.clone());
            self.grok_discovery_at = None;
            self.grok_watch_stamps.clear();
            self.grok_cached_candidates.clear();
        }
        let watch_changed = !self.grok_watch_stamps.is_empty()
            && self
                .grok_watch_stamps
                .iter()
                .any(|(dir, prev)| dir_mtime(dir) != *prev);
        let need_discovery = self.grok_discovery_at.is_none()
            || self.grok_discovery_at.is_some_and(|prev| {
                now < prev || (now - prev).num_seconds() >= GROK_DISCOVERY_INTERVAL_SECS
            })
            || self.grok_cached_candidates.is_empty()
            || watch_changed;

        if need_discovery {
            let cutoff = now - Duration::days(14);
            let mut candidates: Vec<(String, PathBuf, DateTime<Utc>, (u64, u64, u64))> = Vec::new();
            fn collect_grok_dirs(
                dir: &Path,
                cutoff: DateTime<Utc>,
                depth: usize,
                out: &mut Vec<(String, PathBuf, DateTime<Utc>, (u64, u64, u64))>,
            ) {
                let Ok(entries) = fs::read_dir(dir) else { return };
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else { continue };
                    if ft.is_symlink() || !ft.is_dir() {
                        continue;
                    }
                    let sub = entry.path();
                    let (stamp, latest) = grok_dir_stamp_and_latest(&sub);
                    if let Some(dt) = latest {
                        if dt >= cutoff {
                            let sid = entry.file_name().to_string_lossy().into_owned();
                            out.push((sid, sub, dt, stamp));
                        }
                    } else if depth > 1 {
                        collect_grok_dirs(&sub, cutoff, depth - 1, out);
                    }
                }
            }
            collect_grok_dirs(&sessions_dir, cutoff, 3, &mut candidates);
            candidates.sort_by(|a, b| b.2.cmp(&a.2));
            candidates.truncate(MAX_SESSIONS_PER_PROVIDER);

            let keep: HashSet<PathBuf> = candidates.iter().map(|(_, p, _, _)| p.clone()).collect();
            self.grok.retain(|k, _| keep.contains(k));

            let mut watch_dirs = vec![sessions_dir.clone()];
            let mut seen_watch: HashSet<PathBuf> = [sessions_dir].into_iter().collect();
            for (_, dir, _, _) in &candidates {
                if let Some(parent) = dir.parent()
                    && seen_watch.insert(parent.to_path_buf())
                    && watch_dirs.len() < 16
                {
                    watch_dirs.push(parent.to_path_buf());
                }
            }
            self.grok_watch_stamps = watch_dirs
                .into_iter()
                .map(|d| {
                    let mt = dir_mtime(&d);
                    (d, mt)
                })
                .collect();
            self.grok_cached_candidates = candidates
                .into_iter()
                .map(|(sid, dir, dt, stamp)| (sid, dir, dt, Some(stamp)))
                .collect();
            self.grok_discovery_at = Some(now);
        }

        for (sid, dir, latest_dt, precomputed_stamp) in &mut self.grok_cached_candidates {
            let (stamp, eff_latest) = match precomputed_stamp.take() {
                Some(st) => (st, *latest_dt),
                None => {
                    let (st, dt_opt) = grok_dir_stamp_and_latest(dir);
                    let dt = dt_opt.unwrap_or(*latest_dt);
                    *latest_dt = dt;
                    (st, dt)
                }
            };
            let prev_phase_hint = self.grok.get(dir).and_then(|c| {
                c.live
                    .as_ref()
                    .and_then(|ls| ls.phase_started_at.map(|ps| (ls.phase.clone(), ps, ls.last_activity)))
            });
            let cached = self.grok.get(dir);
            if cached.is_none_or(|c| c.stamp != stamp) {
                let parsed = parse_grok_dir(sid, dir, eff_latest, now, prev_phase_hint);
                self.grok.insert(
                    dir.clone(),
                    GrokSessionCache { stamp, turn: parsed.0, samples: parsed.1, live: parsed.2 },
                );
            }
            if let Some(c) = self.grok.get(dir) {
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
fn extract_agy_transcript_step_models(path: &Path) -> Vec<(i64, String)> {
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

struct AgyFileState {
    conv_id: String,
    convs_dir: PathBuf,
    cursor: JsonlCursor,
    last_poll_at: Option<DateTime<Utc>>,
    title: Option<String>,
    model: Option<String>,
    /// Early model resolved read-only from `conversations/<conv_id>.db` before the first
    /// `PLANNER_RESPONSE` writes `model` into `transcript.jsonl`.
    provisional_model: Option<String>,
    provisional_model_enum: Option<u64>,
    provisional_probe_stamp: Option<(Option<std::time::SystemTime>, u64, Option<std::time::SystemTime>, u64)>,
    provisional_probe_at: Option<DateTime<Utc>>,
    /// Distinct `(step_index, model)` pairs observed in `PLANNER_RESPONSE` lines, used to teach
    /// `enum_id -> model` mappings dynamically without hardcoding.
    known_step_models: Vec<(i64, String)>,
    /// True when the latest `PLANNER_RESPONSE` invoked only the terminal `finish` tool, so its
    /// immediately following `GENERIC:DONE` step closes the turn instead of re-entering `generating`.
    pending_terminal_tool: bool,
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
        let cdir = self.convs_dir.clone();
        *self = Self::new(cid);
        self.convs_dir = cdir;
    }

    fn effective_model(&self) -> Option<&str> {
        self.model.as_deref().or(self.provisional_model.as_deref())
    }

    fn probe_early_db_enum(&mut self, convs_dir: &Path, now: DateTime<Utc>) {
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
            // If still unresolved, allow a bounded 2s retry in case NTFS lags open WAL metadata.
            if self.provisional_model_enum.is_some()
                || self.provisional_probe_at.is_some_and(|t| (now - t).num_seconds() < 2)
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
            self.pending_terminal_tool = false;
            self.turn_id = format!("turn-{step}");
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
            if let Some(m) = non_empty_str(&root, "model") {
                self.model = Some(m.to_owned());
                self.provisional_model = None;
                if let Some(sidx) = step_index
                    && sidx >= 0
                {
                    if let Some(slot) = self.known_step_models.iter_mut().find(|(_, name)| name == m) {
                        slot.0 = sidx;
                    } else if self.known_step_models.len() < 8 {
                        self.known_step_models.push((sidx, m.to_owned()));
                    }
                }
            }
            let has_tools = root.get("tool_calls").is_some_and(|v| {
                v.as_array().is_some_and(|a| !a.is_empty()) || v.as_object().is_some_and(|o| !o.is_empty())
            });
            if has_tools {
                self.pending_terminal_tool = is_only_finish_tool(&root);
            } else if !same_step {
                self.pending_terminal_tool = false;
            }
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
            } else if self.pending_terminal_tool {
                self.pending_terminal_tool = false;
                self.phase = "completed".into();
                self.phase_started_at = None;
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
            model: self.effective_model().map(str::to_owned),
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
    turn_ended_by_system: bool,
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

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Some((file, len)) = JsonlCursor::open(path) else { return 0 };
        let stamp = file.metadata().and_then(|m| m.modified()).ok();
        if len < self.cursor.offset || (len == self.cursor.offset && self.cursor.modified != stamp) {
            self.reset_state();
        }
        self.cursor.modified = stamp;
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
            self.turn_ended_by_system = false;
            if let Some(t) = ts {
                self.last_boundary_ts = Some(t);
                self.phase_started_at = Some(t);
            }
        } else if ev_type == "system" {
            let subtype = root.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            if subtype == "turn_duration" {
                if let Some(ms) = root.get("durationMs").and_then(|v| v.as_f64()) {
                    if ms.is_finite() && ms >= 0.0 {
                        self.turn_duration_ms = Some(ms);
                    }
                }
                self.turn_ended_by_system = true;
            } else if matches!(subtype, "stop_hook_summary" | "api_error") {
                self.turn_ended_by_system = true;
            }
        } else if ev_type == "assistant" {
            self.turn_ended_by_system = false;
            let Some(msg) = root.get("message") else { return };
            let key = self.message_key(non_empty_str(msg, "id"), non_empty_str(&root, "requestId"));
            let usage = msg.get("usage").unwrap_or(&Value::Null);
            let counters = claude_usage(usage);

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
        self.turn_ended_by_system
            || (self.last_entry_type.as_deref() == Some("assistant")
                && matches!(
                    self.last_stop_reason.as_deref(),
                    Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal")
                ))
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

// ═══════════════════════════════════════════════════════════════════════
// GROK PARSER (FIXED: prefers apiDurationMs over whole-turn elapsed_ms!)
// ═══════════════════════════════════════════════════════════════════════

struct GrokSessionCache {
    stamp: (u64, u64, u64),
    turn: Option<ConversationTurn>,
    samples: Vec<ResponseSample>,
    live: Option<LiveSessionState>,
}

fn grok_dir_stamp_and_latest(dir: &Path) -> ((u64, u64, u64), Option<DateTime<Utc>>) {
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

// ═══════════════════════════════════════════════════════════════════════
// HELPERS
// ═══════════════════════════════════════════════════════════════════════

fn strip_utf8_bom(line: &[u8]) -> &[u8] {
    line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line)
}

fn dir_mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn push_codex_watch_dirs(
    sessions_dir: &Path,
    utc_date: NaiveDate,
    local_date: NaiveDate,
    out: &mut Vec<PathBuf>,
) {
    let mut push_unique = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    push_unique(sessions_dir.to_path_buf());
    for d in [utc_date, local_date] {
        let y = sessions_dir.join(d.format("%Y").to_string());
        let ym = y.join(d.format("%m").to_string());
        let ymd = ym.join(d.format("%d").to_string());
        push_unique(y);
        push_unique(ym);
        push_unique(ymd);
    }
}

enum CodexGiantPrefix {
    Irrelevant,
    ResponseOutput { at: DateTime<Utc>, call_id: Option<String> },
    ResponseAssistant { at: DateTime<Utc> },
}

struct JsonPrefixCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> JsonPrefixCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.buf.len() && matches!(self.buf[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.buf.get(self.pos).copied()
    }

    fn consume_byte(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Read a complete JSON string starting at `self.pos`.
    /// Returns `Ok(Some(s))` if complete, `Ok(None)` if truncated before closing quote,
    /// `Err(())` if malformed.
    fn read_string(&mut self) -> Result<Option<String>, ()> {
        self.skip_ws();
        if !self.consume_byte(b'"') {
            return Err(());
        }
        let start = self.pos - 1;
        let mut escaped = false;
        while self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                let s = serde_json::from_slice::<String>(&self.buf[start..self.pos]).map_err(|_| ())?;
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    /// Read a scalar timestamp value (JSON string or number).
    fn read_timestamp(&mut self) -> Result<Option<DateTime<Utc>>, ()> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => match self.read_string()? {
                Some(s) => Ok(parse_ts(Some(&Value::String(s)))),
                None => Ok(None),
            },
            Some(b'-' | b'0'..=b'9') => {
                let start = self.pos;
                while self.pos < self.buf.len()
                    && !matches!(self.buf[self.pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                {
                    self.pos += 1;
                }
                if self.pos >= self.buf.len() {
                    return Ok(None);
                }
                let val = serde_json::from_slice::<Value>(&self.buf[start..self.pos]).map_err(|_| ())?;
                Ok(parse_ts(Some(&val)))
            }
            _ => Err(()),
        }
    }

    /// Skip one JSON value. Returns `Ok(true)` if the entire value ended within `buf`,
    /// `Ok(false)` if the value was truncated at end-of-prefix (e.g. a giant base64 string),
    /// or `Err(())` on invalid JSON syntax.
    fn skip_value(&mut self) -> Result<bool, ()> {
        self.skip_ws();
        let Some(first) = self.peek() else {
            return Ok(false);
        };
        match first {
            b'"' => {
                self.pos += 1;
                let mut escaped = false;
                while self.pos < self.buf.len() {
                    let b = self.buf[self.pos];
                    self.pos += 1;
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                let mut in_str = false;
                let mut escaped = false;
                while self.pos < self.buf.len() {
                    let b = self.buf[self.pos];
                    self.pos += 1;
                    if in_str {
                        if escaped {
                            escaped = false;
                        } else if b == b'\\' {
                            escaped = true;
                        } else if b == b'"' {
                            in_str = false;
                        }
                    } else {
                        match b {
                            b'"' => in_str = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => {
                                depth = depth.checked_sub(1).ok_or(())?;
                                if depth == 0 {
                                    return Ok(true);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(false)
            }
            _ => {
                while self.pos < self.buf.len()
                    && !matches!(self.buf[self.pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                {
                    self.pos += 1;
                }
                Ok(self.pos < self.buf.len())
            }
        }
    }
}

fn parse_codex_giant_prefix(raw: &[u8], has_pending_calls: bool) -> Option<CodexGiantPrefix> {
    let mut cur = JsonPrefixCursor::new(strip_utf8_bom(raw));
    cur.skip_ws();
    if !cur.consume_byte(b'{') {
        return None;
    }
    let mut ts: Option<DateTime<Utc>> = None;
    let mut rtype: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut call_id: Option<String> = None;
    let mut role: Option<String> = None;
    let mut truncated_payload = false;

    loop {
        cur.skip_ws();
        if cur.peek() == Some(b'}') {
            break;
        }
        let Some(key) = cur.read_string().ok()? else {
            break;
        };
        cur.skip_ws();
        if !cur.consume_byte(b':') {
            return None;
        }
        cur.skip_ws();
        match key.as_str() {
            "timestamp" => {
                ts = cur.read_timestamp().ok()?;
            }
            "type" => {
                let Some(t) = cur.read_string().ok()? else {
                    break;
                };
                if !matches!(
                    t.as_str(),
                    "token_usage_record" | "event_msg" | "turn_context" | "session_meta" | "response_item"
                ) {
                    return Some(CodexGiantPrefix::Irrelevant);
                }
                rtype = Some(t);
            }
            "payload" if cur.peek() == Some(b'{') => {
                cur.pos += 1;
                loop {
                    cur.skip_ws();
                    if cur.peek() == Some(b'}') {
                        cur.pos += 1;
                        break;
                    }
                    let Some(pk) = cur.read_string().ok()? else {
                        truncated_payload = true;
                        break;
                    };
                    cur.skip_ws();
                    if !cur.consume_byte(b':') {
                        return None;
                    }
                    cur.skip_ws();
                    match pk.as_str() {
                        "type" => {
                            let Some(v) = cur.read_string().ok()? else {
                                truncated_payload = true;
                                break;
                            };
                            payload_type = Some(v);
                        }
                        "call_id" => {
                            let Some(v) = cur.read_string().ok()? else {
                                truncated_payload = true;
                                break;
                            };
                            let trimmed = v.trim();
                            if !trimmed.is_empty() {
                                call_id = Some(trimmed.to_string());
                            }
                        }
                        "role" => {
                            let Some(v) = cur.read_string().ok()? else {
                                truncated_payload = true;
                                break;
                            };
                            role = Some(v);
                        }
                        _ => {
                            if !cur.skip_value().ok()? {
                                truncated_payload = true;
                                break;
                            }
                        }
                    }
                    cur.skip_ws();
                    if cur.consume_byte(b',') {
                        continue;
                    }
                    if cur.consume_byte(b'}') {
                        break;
                    }
                    truncated_payload = true;
                    break;
                }
                if truncated_payload {
                    break;
                }
            }
            _ => {
                if !cur.skip_value().ok()? {
                    break;
                }
            }
        }
        cur.skip_ws();
        if cur.consume_byte(b',') {
            continue;
        }
        break;
    }

    if rtype.as_deref() != Some("response_item") || !truncated_payload {
        return None;
    }
    let at = ts?;
    let kind = payload_type.as_deref()?;
    if kind.ends_with("_output") {
        if call_id.is_some() || !has_pending_calls {
            return Some(CodexGiantPrefix::ResponseOutput { at, call_id });
        }
        return None;
    }
    if kind == "reasoning" || (kind == "message" && role.as_deref() == Some("assistant")) {
        return Some(CodexGiantPrefix::ResponseAssistant { at });
    }
    None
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
        let mut buf = Vec::new();
        if buf.try_reserve_exact(tail_len).is_err() {
            return (None, total_read);
        }
        buf.resize(tail_len, 0);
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

#[derive(Clone, Copy)]
enum DateDirState {
    Root,
    Year(i32),
    YearMonth(i32, u32),
    Done,
}

fn parse_ascii_digits(s: &str, expected_len: usize) -> Option<u32> {
    if s.len() != expected_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn next_date_dir_state(state: DateDirState, name: Option<&str>, min_date: Option<NaiveDate>) -> Option<DateDirState> {
    let Some(min_d) = min_date else {
        return Some(DateDirState::Done);
    };
    match (state, name) {
        (DateDirState::Root, Some(s)) => {
            if let Some(y) = parse_ascii_digits(s, 4).filter(|&y| (1970..=2100).contains(&y)) {
                let year = y as i32;
                if NaiveDate::from_ymd_opt(year, 12, 31).is_some_and(|e| e < min_d) {
                    return None;
                }
                Some(DateDirState::Year(year))
            } else {
                Some(DateDirState::Done)
            }
        }
        (DateDirState::Root, None) => Some(DateDirState::Done),
        (DateDirState::Year(year), Some(s)) => {
            if let Some(m) = parse_ascii_digits(s, 2).filter(|&m| (1..=12).contains(&m)) {
                let end_of_month = if m == 12 {
                    NaiveDate::from_ymd_opt(year, 12, 31)
                } else {
                    NaiveDate::from_ymd_opt(year, m + 1, 1).and_then(|d| d.pred_opt())
                };
                if end_of_month.is_some_and(|e| e < min_d) {
                    return None;
                }
                Some(DateDirState::YearMonth(year, m))
            } else {
                Some(DateDirState::Done)
            }
        }
        (DateDirState::Year(_), None) => Some(DateDirState::Done),
        (DateDirState::YearMonth(year, month), Some(s)) => {
            if let Some(d) = parse_ascii_digits(s, 2).filter(|&d| (1..=31).contains(&d))
                && NaiveDate::from_ymd_opt(year, month, d).is_some_and(|day| day < min_d)
            {
                return None;
            }
            Some(DateDirState::Done)
        }
        (DateDirState::YearMonth(_, _), None) => Some(DateDirState::Done),
        (DateDirState::Done, _) => Some(DateDirState::Done),
    }
}

pub(crate) fn collect_recent_jsonl<F: FnMut(PathBuf, std::time::SystemTime, u64)>(
    dir: &Path,
    cutoff: DateTime<Utc>,
    allow_zero_len_after: Option<DateTime<Utc>>,
    max_depth: usize,
    cb: &mut F,
) {
    // Prune `YYYY`, `YYYY/MM`, `YYYY/MM/DD` date directories strictly outside `cutoff` with a
    // 2-day timezone/NTFS margin while always descending into non-date directories.
    let min_date = (cutoff > DateTime::<Utc>::UNIX_EPOCH)
        .then(|| (cutoff - Duration::days(2)).date_naive());
    collect_recent_jsonl_inner(dir, cutoff, allow_zero_len_after, max_depth, DateDirState::Root, min_date, cb);
}

fn collect_recent_jsonl_inner<F: FnMut(PathBuf, std::time::SystemTime, u64)>(
    dir: &Path,
    cutoff: DateTime<Utc>,
    allow_zero_len_after: Option<DateTime<Utc>>,
    max_depth: usize,
    date_state: DateDirState,
    min_date: Option<NaiveDate>,
    cb: &mut F,
) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if ft.is_dir() && max_depth > 0 {
            let Some(next_state) = next_date_dir_state(date_state, name.to_str(), min_date) else {
                continue;
            };
            collect_recent_jsonl_inner(
                &entry.path(),
                cutoff,
                allow_zero_len_after,
                max_depth - 1,
                next_state,
                min_date,
                cb,
            );
        } else if ft.is_file()
            && Path::new(&name)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
            && let Ok(meta) = entry.metadata()
            && let Ok(mt) = meta.modified()
        {
            let dt: DateTime<Utc> = mt.into();
            let len = meta.len();
            let ok_len = len > 0 || allow_zero_len_after.is_some_and(|zero_cut| dt >= zero_cut);
            if ok_len && dt >= cutoff {
                cb(entry.path(), mt, len);
            }
        }
    }
}

pub(crate) fn parse_ts(val: Option<&Value>) -> Option<DateTime<Utc>> {
    let v = val?;
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.with_timezone(&Utc));
        }
        if trimmed.len() == 10 {
            if let Ok(d) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
                return d.and_hms_opt(0, 0, 0).map(|ndt| ndt.and_utc());
            }
        }
        return None;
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

pub(crate) fn claude_usage(usage: &Value) -> [i64; 4] {
    ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]
        .map(|n| json_i64(usage, n).unwrap_or(0).max(0))
}

pub(crate) fn json_i64(obj: &Value, key: &str) -> Option<i64> {
    obj.get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u.min(i64::MAX as u64) as i64)))
        .filter(|&x| x >= 0)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn codex_session_id(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if let Some(id) = stem.get(stem.len().saturating_sub(36)..)
        && id.len() == 36
        && uuid::Uuid::parse_str(id).is_ok()
    {
        return id.to_string();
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
mod tests;
