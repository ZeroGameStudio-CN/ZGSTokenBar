use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::AppPaths;
use crate::rate::{
    FoldedContribution, FoldedWindow, LIVE_HISTORY_RETENTION_SECONDS, LiveOutputRate, LiveSessionState,
    RATE_WINDOW_SECONDS, ResponseSample, SAMPLE_HORIZON_SECS, compute_rate_with_history,
    normalize_sample_window,
};
#[cfg(test)]
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

mod agy;
mod claude;
mod codex;
mod fs_util;
mod grok;

pub(crate) use self::fs_util::{claude_usage, collect_recent_jsonl, json_i64, parse_ts};
use self::agy::{AgyFileState, extract_agy_transcript_step_models};
use self::claude::ClaudeFileState;
use self::codex::CodexFileState;
use self::fs_util::{codex_session_id, codex_tail_event, dir_mtime, push_codex_watch_dirs};
use self::grok::{GrokSessionCache, grok_dir_stamp_and_latest, parse_grok_dir};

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

const FINGERPRINT_SLICE_BYTES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    head_hash: [u8; 32],
    mid_hash: [u8; 32],
    tail_hash: [u8; 32],
    len: u64,
}

fn hash_slice_at(file: &mut File, pos: u64, count: usize) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut buf = [0u8; FINGERPRINT_SLICE_BYTES];
    let target = count.min(buf.len());
    let mut filled = 0usize;
    while filled < target {
        match file.read(&mut buf[filled..target]) {
            Ok(0) => return None,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(&buf[..filled]);
    Some(hasher.finalize().into())
}

fn compute_file_fingerprint(file: &mut File, len: u64) -> Option<FileFingerprint> {
    if len == 0 {
        return None;
    }
    let slice = len.min(FINGERPRINT_SLICE_BYTES as u64) as usize;
    let head_hash = hash_slice_at(file, 0, slice)?;
    let tail_pos = len.saturating_sub(slice as u64);
    let tail_hash = if tail_pos == 0 {
        head_hash
    } else {
        hash_slice_at(file, tail_pos, slice)?
    };
    let mid_pos = (len / 2).saturating_sub((slice / 2) as u64);
    let mid_hash = if mid_pos == 0 {
        head_hash
    } else if mid_pos == tail_pos {
        tail_hash
    } else {
        hash_slice_at(file, mid_pos, slice)?
    };
    Some(FileFingerprint {
        head_hash,
        mid_hash,
        tail_hash,
        len,
    })
}

/// Shared byte cursor for all append-only logs. An overlong, allocation-failed,
/// or truncated first line stays discarded until its newline, including across polling ticks.
#[derive(Default)]
struct JsonlCursor {
    modified: Option<std::time::SystemTime>,
    fingerprint: Option<FileFingerprint>,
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

    /// Return `true` if the underlying file was truncated or overwritten in-place
    /// and the parser state must be reset before reading. When `len == offset` and
    /// only NTFS `LastWriteTime` caught up without modifying `0..offset`, refreshes
    /// `modified` in place and returns `false`.
    fn needs_reset(&mut self, file: &mut File, len: u64, stamp: Option<std::time::SystemTime>) -> bool {
        if len < self.offset {
            return true;
        }
        if len == self.offset && self.offset > 0 && self.modified != stamp {
            if let Some(prev) = self.fingerprint
                && let Some(curr) = compute_file_fingerprint(file, len)
                && prev == curr
            {
                self.modified = stamp;
                return false;
            }
            return true;
        }
        false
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
        let mut reader = (&mut file).take(len - initial);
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
        if self.offset > 0 && (self.offset > initial || self.fingerprint.is_none()) {
            self.fingerprint = compute_file_fingerprint(&mut file, self.offset);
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

    fn remove_key(&mut self, key: &str) {
        if self.active_calls.remove(key).is_some() {
            self.active_order.retain(|k| k != key);
        }
        if let Some(receipt) = self.folded_receipts.remove(key) {
            self.folded_receipt_order.retain(|k| k != key);
            let bkey = (receipt.model, receipt.effort);
            if let Some(bucket) = self.folded.get_mut(&bkey) {
                bucket.output_tokens = bucket.output_tokens.saturating_sub(receipt.output_tokens);
                bucket.duration_secs = (bucket.duration_secs - receipt.duration_secs).max(0.0);
                bucket.sample_count = bucket.sample_count.saturating_sub(1);
                if bucket.sample_count == 0 {
                    self.folded.remove(&bkey);
                }
            }
        }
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
            let d_dur = dur - receipt.duration_secs;
            if d_out > 0 || d_dur.abs() > 1e-6 {
                receipt.output_tokens = new_out;
                receipt.duration_secs = dur;
                let bkey = (receipt.model.clone(), receipt.effort.clone());
                if let Some(bucket) = self.folded.get_mut(&bkey) {
                    bucket.output_tokens = bucket.output_tokens.saturating_add(d_out);
                    bucket.duration_secs = (bucket.duration_secs + d_dur).max(0.0);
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
    record_sample_opt(samples, overflow, Some(tracker), sample, effort, now)
}

fn record_sample_opt(
    samples: &mut Vec<ResponseSample>,
    overflow: &mut FoldedWindow,
    tracker: Option<&mut TurnLlmTracker>,
    sample: ResponseSample,
    effort: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    let Some((start, end)) = normalize_sample_window(sample.start, sample.end, sample.output_tokens, now)
    else {
        return false;
    };
    let mut sample = ResponseSample { start, end, ..sample };
    if let Some(key) = &sample.sample_key
        && let Some(pos) = samples.iter().rposition(|s| s.sample_key.as_ref() == Some(key))
    {
        let old = samples.remove(pos);
        sample.output_tokens = sample.output_tokens.max(old.output_tokens);
        sample.model = sample.model.or(old.model);
    }
    if let Some(tracker) = tracker {
        tracker.record(
            sample.sample_key.as_deref(),
            sample.model.as_deref(),
            effort,
            sample.output_tokens,
            sample.duration_secs(),
        );
    }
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

type GrokDirStamp = (u64, u64, u64);
type GrokCachedCandidate = (String, PathBuf, DateTime<Utc>, Option<GrokDirStamp>);
type GrokDiscoveredDir = (String, PathBuf, DateTime<Utc>, GrokDirStamp);
type AgyStepModelList = Vec<(i64, String)>;
type AgyDonorEntry = (Option<DateTime<Utc>>, String, PathBuf, AgyStepModelList);
type AgyDeferredDonor = (String, PathBuf, AgyStepModelList);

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
    grok_cached_candidates: Vec<GrokCachedCandidate>,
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
            candidates.sort_by_key(|c| std::cmp::Reverse(c.2));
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
            next_pending_newborn.sort_by_key(|item| std::cmp::Reverse(item.0));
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
            candidates.sort_by_key(|c| std::cmp::Reverse(c.3));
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

        let mut donors: Vec<AgyDonorEntry> = self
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
        donors.sort_by_key(|d| std::cmp::Reverse(d.0));

        let mut opens = 0usize;
        let mut deferred: Vec<AgyDeferredDonor> = Vec::new();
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
            if self.learn_agy_donor_db(&convs_dir, &conv_id, &step_models) {
                self.agy_db_learned_counts.insert(conv_id, step_models.len());
            }
            opens += 1;
        }

        // Pass 2: if a target enum is still unmapped (e.g., alternate enum for an already-seen model name),
        // fall back to deferred in-window donors.
        for (conv_id, convs_dir, step_models) in deferred {
            if opens >= MAX_DONOR_DB_OPENS || all_mapped(&self.agy_enum_models) {
                return;
            }
            if self.learn_agy_donor_db(&convs_dir, &conv_id, &step_models) {
                self.agy_db_learned_counts.insert(conv_id, step_models.len());
            }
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
            let step_models = extract_agy_transcript_step_models(transcript_path);
            if step_models.is_empty() {
                if self.agy_overflow_donor_checked.len() >= 512 {
                    self.agy_overflow_donor_checked.clear();
                }
                self.agy_overflow_donor_checked.insert(conv_id.clone());
                continue;
            }
            if self.learn_agy_donor_db(convs_dir, conv_id, &step_models) {
                if self.agy_overflow_donor_checked.len() >= 512 {
                    self.agy_overflow_donor_checked.clear();
                }
                self.agy_overflow_donor_checked.insert(conv_id.clone());
            }
            opens += 1;
            overflow_opens += 1;
        }
    }

    fn learn_agy_donor_db(
        &mut self,
        convs_dir: &Path,
        conv_id: &str,
        step_models: &[(i64, String)],
    ) -> bool {
        let db_path = convs_dir.join(format!("{conv_id}.db"));
        let indices: Vec<i64> = step_models.iter().map(|(idx, _)| *idx).collect();
        let Some(resolved) = crate::agy_db::read_step_model_enums(&db_path, &indices) else {
            return false;
        };
        for (idx, enum_id) in resolved {
            if let Some((_, model_name)) = step_models.iter().find(|(s, _)| *s == idx) {
                self.agy_enum_models.insert(enum_id, model_name.clone());
                self.agy_learned_model_names.insert(model_name.clone());
            }
        }
        true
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
            candidates.sort_by_key(|c| std::cmp::Reverse(c.1));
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
            let mut candidates: Vec<GrokDiscoveredDir> = Vec::new();
            fn collect_grok_dirs(
                dir: &Path,
                cutoff: DateTime<Utc>,
                depth: usize,
                out: &mut Vec<GrokDiscoveredDir>,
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
            candidates.sort_by_key(|c| std::cmp::Reverse(c.2));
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
                if let Some(ls) = &c.live
                    && (now - ls.last_activity).num_seconds() <= LIVE_HISTORY_RETENTION_SECONDS
                {
                    live_sessions.push(ls.clone());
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

#[cfg(test)]
mod tests;
