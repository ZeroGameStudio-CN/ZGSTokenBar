use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{AppPaths, sha256_hex};
use crate::rate::{LiveOutputRate, LiveSessionState, ResponseSample, compute_live_rate};
use crate::settings::{PROVIDER_AGY, PROVIDER_CLAUDE, PROVIDER_CODEX, PROVIDER_GROK};

const MAX_SESSIONS_PER_PROVIDER: usize = 24;
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const BOOTSTRAP_TAIL_BYTES: u64 = 1024 * 1024; // 1 MiB bootstrap tail for cold files
const MAX_SAMPLES_PER_SESSION: usize = 64;
const RUNNING_STALE_SECONDS: i64 = 180;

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
    /// This session's exact contribution to the global 30s sliding window.
    pub window_tok_s: f64,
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

/// Unified, bounded, incremental session log scanner for Codex, AGY, Claude Code, and Grok.
/// Reads each active log incrementally from its byte offset (zero full-file rescans, tiny memory).
pub struct UnifiedConversationScanner {
    codex: HashMap<PathBuf, CodexFileState>,
    agy: HashMap<PathBuf, AgyFileState>,
    claude: HashMap<PathBuf, ClaudeFileState>,
    grok: HashMap<PathBuf, GrokSessionCache>,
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
            total_scanned_bytes: 0,
        }
    }

    pub fn refresh(&mut self, paths: &AppPaths, now: DateTime<Utc>) -> ScanSnapshot {
        let mut turns = Vec::new();
        let mut samples = Vec::new();
        let mut live_sessions = Vec::new();

        self.scan_codex(paths, now, &mut turns, &mut samples, &mut live_sessions);
        self.scan_agy(paths, now, &mut turns, &mut samples, &mut live_sessions);
        self.scan_claude(paths, now, &mut turns, &mut samples, &mut live_sessions);
        self.scan_grok(paths, now, &mut turns, &mut samples, &mut live_sessions);

        let live_rate = compute_live_rate(&samples, &live_sessions, now);

        // Join computed sliding-window & last-response rates onto each conversation row.
        let rate_by_key: HashMap<(String, String), (f64, Option<f64>, String)> = live_rate
            .sessions
            .iter()
            .map(|s| {
                (
                    (s.provider_id.clone(), s.session_id.clone()),
                    (s.window_tok_s, s.last_response_tok_s, s.phase.clone()),
                )
            })
            .collect();

        for turn in &mut turns {
            if let Some((w, lr, ph)) =
                rate_by_key.get(&(turn.provider_id.clone(), turn.session_id.clone()))
            {
                turn.window_tok_s = *w;
                if lr.is_some() {
                    turn.last_response_tok_s = *lr;
                }
                if !turn.completed && !turn.interrupted && ph != "idle" {
                    turn.phase = ph.clone();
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
        samples: &mut Vec<ResponseSample>,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let homes = paths.discover_codex_homes();
        let cutoff = now - Duration::days(7);
        let mut candidates: Vec<(PathBuf, PathBuf, std::time::SystemTime, u64)> = Vec::new();

        for home in &homes {
            let sessions_dir = home.join("sessions");
            collect_recent_jsonl(&sessions_dir, cutoff, 4, &mut |p, mtime, len| {
                candidates.push((home.clone(), p, mtime, len));
            });
        }
        // Sort newest first; also keep any already-tracked active files even if Windows cached stale mtime!
        let tracked: HashSet<PathBuf> = self.codex.keys().cloned().collect();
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
        // Keep tracked files modified today (open-handle NTFS mtime may lag on Windows!).
        for path in tracked {
            if selected.len() >= MAX_SESSIONS_PER_PROVIDER + 8 {
                break;
            }
            if !seen.contains(&path) && path.exists() {
                if let Some(st) = self.codex.get(&path) {
                    if st.last_activity >= now - Duration::minutes(30) {
                        seen.insert(path.clone());
                        selected.push((st.codex_home.clone(), path));
                    }
                }
            }
        }

        let active_paths: HashSet<PathBuf> = selected.iter().map(|(_, p)| p.clone()).collect();
        self.codex.retain(|k, _| active_paths.contains(k));

        for (idx_home, (home, path)) in selected.into_iter().enumerate() {
            let instance_num = homes
                .iter()
                .position(|h| h == &home)
                .map(|i| i + 1)
                .unwrap_or(idx_home + 1);
            let label = if homes.len() > 1 {
                format!("Codex · {instance_num}")
            } else {
                "Codex".to_string()
            };
            let state = self.codex.entry(path.clone()).or_insert_with(|| {
                CodexFileState::new(codex_session_id(&path), home.clone(), label.clone())
            });
            state.instance_label = label;
            self.total_scanned_bytes += state.poll_file(&path, now);
            if let Some(turn) = state.to_turn(now) {
                turns.push(turn);
            }
            if let Some(ls) = state.to_live_session(now) {
                live_sessions.push(ls);
            }
            let retain_from = now - Duration::minutes(10);
            for s in &state.samples {
                if s.end >= retain_from {
                    samples.push(s.clone());
                }
            }
        }
    }

    // ─────────────────────────── AGY ───────────────────────────

    fn scan_agy(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut Vec<ResponseSample>,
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
            let state = self
                .agy
                .entry(path.clone())
                .or_insert_with(|| AgyFileState::new(conv_id));
            self.total_scanned_bytes += state.poll_file(&path, now);
            if let Some(turn) = state.to_turn(now) {
                turns.push(turn);
            }
            if let Some(ls) = state.to_live_session(now) {
                live_sessions.push(ls);
            }
            let retain_from = now - Duration::minutes(10);
            for s in &state.samples {
                if s.end >= retain_from {
                    samples.push(s.clone());
                }
            }
        }
    }

    // ─────────────────────────── CLAUDE ───────────────────────────

    fn scan_claude(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut Vec<ResponseSample>,
        live_sessions: &mut Vec<LiveSessionState>,
    ) {
        let projects = paths.claude_dir.join("projects");
        let cutoff = now - Duration::days(14);
        let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
        collect_recent_jsonl(&projects, cutoff, 2, &mut |p, mt, _| {
            candidates.push((p, mt));
        });
        candidates.sort_by(|a, b| b.1.cmp(&a.1));
        candidates.truncate(MAX_SESSIONS_PER_PROVIDER);

        let keep: HashSet<PathBuf> = candidates.iter().map(|(p, _)| p.clone()).collect();
        self.claude.retain(|k, _| keep.contains(k));

        for (path, _) in candidates {
            let sid = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if sid.is_empty() {
                continue;
            }
            let state = self
                .claude
                .entry(path.clone())
                .or_insert_with(|| ClaudeFileState::new(sid));
            self.total_scanned_bytes += state.poll_file(&path, now);
            if let Some(turn) = state.to_turn(now) {
                turns.push(turn);
            }
            if let Some(ls) = state.to_live_session(now) {
                live_sessions.push(ls);
            }
            let retain_from = now - Duration::minutes(10);
            for s in &state.samples {
                if s.end >= retain_from {
                    samples.push(s.clone());
                }
            }
        }
    }

    // ─────────────────────────── GROK ───────────────────────────

    fn scan_grok(
        &mut self,
        paths: &AppPaths,
        now: DateTime<Utc>,
        turns: &mut Vec<ConversationTurn>,
        samples: &mut Vec<ResponseSample>,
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
            let cached = self.grok.get(&dir);
            if cached.is_none_or(|c| c.stamp != stamp) {
                let parsed = parse_grok_dir(&sid, &dir, latest_dt, now);
                self.grok.insert(
                    dir.clone(),
                    GrokSessionCache {
                        stamp,
                        turn: parsed.0,
                        samples: parsed.1,
                        live: parsed.2,
                    },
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
                    if (now - ls.last_activity).num_seconds() <= RUNNING_STALE_SECONDS {
                        live_sessions.push(ls.clone());
                    }
                }
                let retain_from = now - Duration::minutes(10);
                for s in &c.samples {
                    if s.end >= retain_from {
                        samples.push(s.clone());
                    }
                }
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// CODEX INCREMENTAL PARSER (FIXED: uses token_usage_record + accurate phases!)
// ═══════════════════════════════════════════════════════════════════════

struct CodexFileState {
    session_id: String,
    codex_home: PathBuf,
    instance_label: String,
    offset: u64,
    partial: Vec<u8>,
    line_too_long: bool,
    project_name: Option<String>,
    title: Option<String>,
    service_tier: Option<String>,
    turn_id: Option<String>,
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
    last_recorded_turn_total: Option<i64>,
    /// Start of the current in-flight LLM API call (set on task_started / user_message / *_output).
    llm_call_start: Option<DateTime<Utc>>,
    phase: String,
    phase_started_at: Option<DateTime<Utc>>,
    last_activity: DateTime<Utc>,
    samples: Vec<ResponseSample>,
}

impl CodexFileState {
    fn new(session_id: String, codex_home: PathBuf, instance_label: String) -> Self {
        Self {
            session_id,
            codex_home,
            instance_label,
            offset: 0,
            partial: Vec::new(),
            line_too_long: false,
            project_name: None,
            title: None,
            service_tier: None,
            turn_id: None,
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
            last_recorded_turn_total: None,
            llm_call_start: None,
            phase: "idle".into(),
            phase_started_at: None,
            last_activity: DateTime::<Utc>::MIN_UTC,
            samples: Vec::new(),
        }
    }

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Ok(mut file) = File::open(path) else {
            return 0;
        };
        // Open-handle stream_len reads live NTFS length even when directory mtime lags!
        let Ok(len) = file.seek(SeekFrom::End(0)) else {
            return 0;
        };
        if len < self.offset {
            // File truncated/replaced -> reset.
            self.offset = 0;
            self.partial.clear();
            self.line_too_long = false;
        }
        if self.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            // Read head 16 KiB for session_meta cwd/title before jumping to tail.
            let _ = file.seek(SeekFrom::Start(0));
            let mut head = vec![0u8; 16384];
            if let Ok(n) = file.read(&mut head) {
                for line in head[..n].split(|&b| b == b'\n') {
                    self.process_meta_only(line);
                }
            }
            self.offset = len - BOOTSTRAP_TAIL_BYTES;
            // Skip partial first line at tail cut.
            if self.offset > 0 {
                let _ = file.seek(SeekFrom::Start(self.offset - 1));
                let mut prev = [0u8; 1];
                if file.read_exact(&mut prev).is_ok() && prev[0] != b'\n' {
                    self.line_too_long = true;
                }
            }
        }
        if len == self.offset {
            return 0;
        }
        let mut scanned = 0u64;
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return 0;
        }
        let mut buf = [0u8; 64 * 1024];
        loop {
            let Ok(n) = file.read(&mut buf) else { break };
            if n == 0 {
                break;
            }
            scanned += n as u64;
            self.offset += n as u64;
            let mut start = 0;
            while start < n {
                if let Some(pos) = buf[start..n].iter().position(|&b| b == b'\n') {
                    let end = start + pos;
                    if !self.line_too_long {
                        if self.partial.is_empty() {
                            self.process_line(&buf[start..end], now);
                        } else {
                            let chunk = &buf[start..end];
                            if self.partial.len() + chunk.len() <= MAX_LINE_BYTES {
                                self.partial.extend_from_slice(chunk);
                                let line = std::mem::take(&mut self.partial);
                                self.process_line(&line, now);
                            }
                        }
                    }
                    self.partial.clear();
                    self.line_too_long = false;
                    start = end + 1;
                } else {
                    let chunk = &buf[start..n];
                    if !self.line_too_long {
                        if self.partial.len() + chunk.len() > MAX_LINE_BYTES {
                            self.partial.clear();
                            self.line_too_long = true;
                        } else {
                            self.partial.extend_from_slice(chunk);
                        }
                    }
                    break;
                }
            }
        }
        scanned
    }

    fn process_meta_only(&mut self, line: &[u8]) {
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
            if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                if !m.is_empty() {
                    self.model = Some(m.to_string());
                }
            }
            if self.turn_id.is_none() {
                if let Some(tid) = payload.get("turn_id").and_then(|v| v.as_str()) {
                    self.turn_id = Some(tid.to_string());
                    self.started_at.get_or_insert(at);
                }
            }
            if let Some(usage) = payload.get("usage") {
                let out = json_i64(usage, "output_tokens").unwrap_or(0);
                let inp = json_i64(usage, "input_tokens").unwrap_or(0);
                let cached = json_i64(usage, "cached_input_tokens").unwrap_or(0);
                let cw = json_i64(usage, "cache_write_input_tokens").unwrap_or(0);
                self.turn_output = self.turn_output.saturating_add(out);
                self.turn_input = self.turn_input.saturating_add(inp);
                self.turn_cached = self.turn_cached.saturating_add(cached);
                self.turn_cache_write = self.turn_cache_write.saturating_add(cw);
                if let Some(tt) = payload
                    .get("turn_token_usage")
                    .and_then(|t| json_i64(t, "total_tokens"))
                {
                    self.last_recorded_turn_total = Some(tt);
                }
                if out > 0 {
                    if let Some(start) = self.llm_call_start {
                        if at >= start {
                            self.push_sample(start, at, out);
                        }
                    }
                }
                self.observed_at = Some(at);
                self.last_activity = at;
                // LLM just finished streaming; if it emitted a tool call we are now running tools!
                self.llm_call_start = None;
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
            if kind.ends_with("_output") || (kind == "message" && matches!(role, "user" | "developer")) {
                // Tool output or user input arrived -> next LLM request starts NOW!
                if self.title.is_none() && kind == "message" && role == "user" {
                    self.title = extract_codex_user_text(payload);
                }
                self.llm_call_start = Some(at);
                self.phase = "generating".into();
                self.phase_started_at = Some(at);
                self.last_activity = at;
            } else if kind == "reasoning"
                || kind.ends_with("_call")
                || (kind == "message" && role == "assistant")
            {
                if self.llm_call_start.is_none() {
                    self.llm_call_start = Some(at);
                }
                if kind.ends_with("_call") && self.saw_usage_record {
                    // Tool call emitted; tool execution is about to start right after token_usage_record.
                    self.phase = "generating".into();
                } else {
                    self.phase = "generating".into();
                }
                self.last_activity = at;
            }
            return;
        }

        if rtype != "event_msg" {
            return;
        }
        let ev_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ev_type {
            "thread_settings_applied" => {
                if let Some(st) = payload
                    .get("thread_settings")
                    .and_then(|s| s.get("service_tier"))
                    .and_then(|v| v.as_str())
                {
                    self.service_tier = normalize_tier(st);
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
                self.llm_call_start = Some(at);
                self.phase = "generating".into();
                self.phase_started_at = Some(at);
                self.last_activity = at;
            }
            "task_started" => {
                let tid = payload
                    .get("turn_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("turn")
                    .to_string();
                let start = parse_ts(payload.get("started_at"))
                    .filter(|&s| s <= at)
                    .unwrap_or(at);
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
                self.llm_call_start = Some(start);
                self.phase = "generating".into();
                self.phase_started_at = Some(start);
                self.last_activity = at;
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
                        tot_out
                            .zip(self.prev_output_tokens)
                            .map(|(a, b)| (a - b).max(0))
                            .or(last_out)
                    } else {
                        last_out
                    };
                    let delta_in = if !reset {
                        tot_in
                            .zip(self.prev_input_tokens)
                            .map(|(a, b)| (a - b).max(0))
                            .or(last_in)
                    } else {
                        last_in
                    };
                    let delta_cached = if !reset {
                        tot_cached
                            .zip(self.prev_cached_tokens)
                            .map(|(a, b)| (a - b).max(0))
                            .or(last_cached)
                    } else {
                        last_cached
                    };
                    if let Some(d) = delta_out {
                        self.turn_output = self.turn_output.saturating_add(d);
                        if d > 0 {
                            if let Some(start) = self.llm_call_start {
                                if at >= start {
                                    self.push_sample(start, at, d);
                                }
                            }
                        }
                    }
                    if let Some(di) = delta_in {
                        self.turn_input = self.turn_input.saturating_add(di);
                    }
                    if let Some(dc) = delta_cached {
                        self.turn_cached = self.turn_cached.saturating_add(dc);
                    }
                    self.observed_at = Some(at);
                    self.llm_call_start = Some(at);
                    self.last_activity = at;
                } else if self.saw_usage_record && changed {
                    // Tool just finished and Codex wrote post-tool token_count -> next LLM call starts!
                    self.observed_at = Some(at);
                    self.llm_call_start = Some(at);
                    self.phase = "generating".into();
                    self.phase_started_at = Some(at);
                    self.last_activity = at;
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
                self.observed_at = Some(at);
                self.interrupted = ev_type == "turn_aborted";
                self.phase = "idle".into();
                self.phase_started_at = None;
                self.llm_call_start = None;
                self.last_activity = at;
                if let Some(ms) = payload.get("time_to_first_token_ms").and_then(|v| v.as_f64()) {
                    if ms.is_finite() && ms >= 0.0 {
                        self.first_token_secs = Some(ms / 1000.0);
                    }
                }
            }
            _ => {}
        }
    }

    fn push_sample(&mut self, start: DateTime<Utc>, end: DateTime<Utc>, output: i64) {
        self.samples.push(ResponseSample {
            provider_id: PROVIDER_CODEX.into(),
            session_id: self.session_id.clone(),
            turn_id: self.turn_id.clone(),
            model: self.model.clone(),
            start,
            end,
            output_tokens: output,
        });
        if self.samples.len() > MAX_SAMPLES_PER_SESSION {
            let drain = self.samples.len() - MAX_SAMPLES_PER_SESSION;
            self.samples.drain(0..drain);
        }
    }

    fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
        if self.ended_at.is_some() || self.phase == "idle" {
            return None;
        }
        if (now - self.last_activity).num_seconds() > RUNNING_STALE_SECONDS {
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
        let observed = self.observed_at.unwrap_or(started).max(started);
        let completed = self.ended_at.is_some() && !self.interrupted;
        let stale = self.ended_at.is_none()
            && (now - observed).num_seconds() > RUNNING_STALE_SECONDS;
        let elapsed = ((self.ended_at.unwrap_or(now) - started).num_milliseconds() as f64 / 1000.0)
            .max(0.0);
        let turn_avg = if !stale && elapsed >= 0.5 && self.turn_output > 0 {
            Some(self.turn_output as f64 / elapsed)
        } else {
            None
        };
        let last_sample = self.samples.last();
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
            phase,
            cache_hit_percent: cache_hit,
        })
    }
}

// ═══════════════════════════════════════════════════════════════════════
// AGY INCREMENTAL PARSER (FIXED: incremental offset, single-step elapsed, no sample loss!)
// ═══════════════════════════════════════════════════════════════════════

struct AgyFileState {
    conv_id: String,
    offset: u64,
    partial: Vec<u8>,
    title: Option<String>,
    model: Option<String>,
    turn_id: String,
    turn_start: Option<DateTime<Utc>>,
    last_event_at: Option<DateTime<Utc>>,
    last_resolved_end: Option<DateTime<Utc>>,
    last_event_type: Option<String>,
    last_status: Option<String>,
    last_has_tool_calls: bool,
    turn_raw_in: i64,
    turn_cache_read: i64,
    turn_cache_create: i64,
    turn_out: i64,
    /// Pending PLANNER_RESPONSE waiting for next step timestamp or mtime resolution.
    pending_planner: Option<(i64, DateTime<Utc>, i64, Option<String>, bool, Option<String>)>,
    samples: Vec<ResponseSample>,
}

impl AgyFileState {
    fn new(conv_id: String) -> Self {
        Self {
            conv_id,
            offset: 0,
            partial: Vec::new(),
            title: None,
            model: None,
            turn_id: "turn-0".into(),
            turn_start: None,
            last_event_at: None,
            last_resolved_end: None,
            last_event_type: None,
            last_status: None,
            last_has_tool_calls: false,
            turn_raw_in: 0,
            turn_cache_read: 0,
            turn_cache_create: 0,
            turn_out: 0,
            pending_planner: None,
            samples: Vec::new(),
        }
    }

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Ok(mut file) = File::open(path) else {
            return 0;
        };
        let Ok(meta) = file.metadata() else {
            return 0;
        };
        let len = meta.len();
        let file_mtime: DateTime<Utc> = meta
            .modified()
            .map(DateTime::<Utc>::from)
            .unwrap_or(now)
            .min(now);

        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if self.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            // Read head 16 KiB for initial USER_INPUT title.
            let mut head = vec![0u8; 16384];
            if let Ok(n) = file.read(&mut head) {
                for line in head[..n].split(|&b| b == b'\n') {
                    if contains_bytes(line, b"\"USER_INPUT\"") {
                        if let Ok(v) = serde_json::from_slice::<Value>(line) {
                            if v.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT") {
                                if let Some(t) = v.get("content").and_then(|x| x.as_str()).and_then(sanitize_title) {
                                    self.title = Some(t);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            self.offset = len - BOOTSTRAP_TAIL_BYTES;
            if file.seek(SeekFrom::Start(self.offset)).is_ok() {
                // Skip to next newline cleanly.
                let mut skip_buf = [0u8; 4096];
                while let Ok(n) = file.read(&mut skip_buf) {
                    if n == 0 {
                        break;
                    }
                    if let Some(pos) = skip_buf[..n].iter().position(|&b| b == b'\n') {
                        self.offset += (pos + 1) as u64;
                        break;
                    }
                    self.offset += n as u64;
                }
            }
        }
        if len == self.offset {
            return 0;
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return 0;
        }
        let mut scanned = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let Ok(n) = file.read(&mut buf) else { break };
            if n == 0 {
                break;
            }
            scanned += n as u64;
            self.offset += n as u64;
            let mut start = 0;
            while start < n {
                if let Some(pos) = buf[start..n].iter().position(|&b| b == b'\n') {
                    let end = start + pos;
                    if self.partial.is_empty() {
                        self.process_line(&buf[start..end], now);
                    } else {
                        self.partial.extend_from_slice(&buf[start..end]);
                        let line = std::mem::take(&mut self.partial);
                        self.process_line(&line, now);
                    }
                    start = end + 1;
                } else {
                    if self.partial.len() + (n - start) <= MAX_LINE_BYTES {
                        self.partial.extend_from_slice(&buf[start..n]);
                    } else {
                        self.partial.clear();
                    }
                    break;
                }
            }
        }

        // Resolve final pending PLANNER_RESPONSE using file_mtime if DONE!
        if let Some((step, start, out, model, _has_tc, status)) = &self.pending_planner {
            let done = status
                .as_deref()
                .is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("DONE"));
            if done && *out > 0 && file_mtime >= *start && (file_mtime - *start).num_seconds() <= 900 {
                let end = if file_mtime == *start {
                    (*start + Duration::milliseconds(500)).min(now)
                } else {
                    file_mtime
                };
                self.last_resolved_end = Some(end);
                self.upsert_sample(*step, *start, end, *out, model.clone());
            }
        }
        scanned
    }

    fn process_line(&mut self, line: &[u8], _now: DateTime<Utc>) {
        if line.is_empty() {
            return;
        }
        let Ok(root) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(ev_type) = root.get("type").and_then(|v| v.as_str()) else {
            return;
        };
        let step = json_i64(&root, "step_index").unwrap_or(0);
        let status = root.get("status").and_then(|v| v.as_str()).map(|s| s.to_string());
        let created = parse_ts(root.get("created_at"));

        // If a previous PLANNER_RESPONSE was pending and a new non-USER_INPUT step arrived,
        // its created_at marks the exact end of the planner response!
        if let Some((p_step, p_start, p_out, p_model, p_has_tc, _)) = self.pending_planner.take() {
            if ev_type != "USER_INPUT" && p_has_tc && p_out > 0 {
                if let Some(next_ts) = created {
                    if next_ts >= p_start && (next_ts - p_start).num_seconds() <= 900 {
                        let end = if next_ts == p_start {
                            p_start + Duration::milliseconds(500)
                        } else {
                            next_ts
                        };
                        self.last_resolved_end = Some(end);
                        self.upsert_sample(p_step, p_start, end, p_out, p_model);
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
        self.turn_id = format!("turn-{step}");
        self.last_event_type = Some(ev_type.to_string());
        self.last_status = status.clone();

        if ev_type == "USER_INPUT" {
            self.turn_start = created;
            self.last_resolved_end = created;
            self.turn_raw_in = 0;
            self.turn_cache_read = 0;
            self.turn_cache_create = 0;
            self.turn_out = 0;
            self.last_has_tool_calls = false;
            if let Some(t) = root.get("content").and_then(|v| v.as_str()).and_then(sanitize_title) {
                self.title = Some(t);
            }
        } else if ev_type == "PLANNER_RESPONSE" {
            let raw_in = json_i64(&root, "input_tokens").unwrap_or(0);
            let cr = json_i64(&root, "cache_read_tokens").unwrap_or(0);
            let cc = json_i64(&root, "cache_creation_tokens").unwrap_or(0);
            let out = json_i64(&root, "output_tokens").unwrap_or(0);
            self.turn_raw_in = self.turn_raw_in.saturating_add(raw_in);
            self.turn_cache_read = self.turn_cache_read.saturating_add(cr);
            self.turn_cache_create = self.turn_cache_create.saturating_add(cc);
            self.turn_out = self.turn_out.saturating_add(out);
            if let Some(m) = root.get("model").and_then(|v| v.as_str()) {
                if !m.is_empty() {
                    self.model = Some(m.to_string());
                }
            }
            let has_tc = root
                .get("tool_calls")
                .map(|tc| {
                    tc.as_array().is_some_and(|a| !a.is_empty())
                        || tc.as_object().is_some_and(|o| !o.is_empty())
                })
                .unwrap_or(false);
            self.last_has_tool_calls = has_tc;
            if let Some(ts) = created {
                self.pending_planner = Some((step, ts, out, self.model.clone(), has_tc, status));
            }
        }
    }

    fn upsert_sample(
        &mut self,
        _step: i64,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        output: i64,
        model: Option<String>,
    ) {
        if let Some(existing) = self
            .samples
            .iter_mut()
            .find(|s| s.start == start && s.output_tokens == output)
        {
            existing.end = end;
            return;
        }
        self.samples.push(ResponseSample {
            provider_id: PROVIDER_AGY.into(),
            session_id: self.conv_id.clone(),
            turn_id: Some(self.turn_id.clone()),
            model,
            start,
            end,
            output_tokens: output,
        });
        if self.samples.len() > MAX_SAMPLES_PER_SESSION {
            let drain = self.samples.len() - MAX_SAMPLES_PER_SESSION;
            self.samples.drain(0..drain);
        }
    }

    fn is_completed(&self) -> bool {
        self.last_event_type.as_deref() == Some("PLANNER_RESPONSE")
            && !self.last_has_tool_calls
            && self
                .last_status
                .as_deref()
                .is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("DONE"))
    }

    fn active_phase(&self) -> String {
        if self.is_completed() {
            return "completed".into();
        }
        let is_tools = (self.last_event_type.as_deref() == Some("PLANNER_RESPONSE")
            && self.last_has_tool_calls)
            || (self.last_event_type.as_deref() == Some("GENERIC")
                && self
                    .last_status
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("RUNNING")));
        if is_tools {
            "tools".into()
        } else {
            "generating".into()
        }
    }

    fn to_live_session(&self, now: DateTime<Utc>) -> Option<LiveSessionState> {
        if self.is_completed() {
            return None;
        }
        let obs = self.last_resolved_end.or(self.last_event_at)?;
        if (now - obs).num_seconds() > RUNNING_STALE_SECONDS {
            return None;
        }
        Some(LiveSessionState {
            provider_id: PROVIDER_AGY.into(),
            session_id: self.conv_id.clone(),
            turn_id: Some(self.turn_id.clone()),
            model: self.model.clone(),
            phase: self.active_phase(),
            phase_started_at: Some(obs),
            last_activity: obs,
        })
    }

    fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
        let obs = self.last_resolved_end.or(self.last_event_at)?;
        let start = self.turn_start.unwrap_or(obs).min(obs);
        let completed = self.is_completed();
        let stale = !completed && (now - obs).num_seconds() > RUNNING_STALE_SECONDS;
        let total_in = self
            .turn_raw_in
            .saturating_add(self.turn_cache_read)
            .saturating_add(self.turn_cache_create);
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
            last_response_tok_s: self.samples.last().map(|s| s.avg_tok_per_sec()),
            window_tok_s: 0.0,
            phase,
            cache_hit_percent: cache_hit,
        })
    }
}

// ═══════════════════════════════════════════════════════════════════════
// CLAUDE INCREMENTAL PARSER (FIXED: ignores out-of-order queue/attachment ts!)
// ═══════════════════════════════════════════════════════════════════════

struct ClaudeFileState {
    session_id: String,
    offset: u64,
    partial: Vec<u8>,
    title: Option<String>,
    project_name: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    turn_index: u32,
    turn_start: Option<DateTime<Utc>>,
    last_event_at: Option<DateTime<Utc>>,
    last_boundary_ts: Option<DateTime<Utc>>,
    last_entry_type: Option<String>,
    last_stop_reason: Option<String>,
    turn_duration_ms: Option<f64>,
    keyed_usage: HashMap<String, (i64, i64, i64, i64)>,
    msg_bounds: HashMap<String, (Option<DateTime<Utc>>, DateTime<Utc>, i64, Option<String>)>,
    samples: Vec<ResponseSample>,
}

impl ClaudeFileState {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            offset: 0,
            partial: Vec::new(),
            title: None,
            project_name: None,
            model: None,
            effort: None,
            turn_index: 0,
            turn_start: None,
            last_event_at: None,
            last_boundary_ts: None,
            last_entry_type: None,
            last_stop_reason: None,
            turn_duration_ms: None,
            keyed_usage: HashMap::new(),
            msg_bounds: HashMap::new(),
            samples: Vec::new(),
        }
    }

    fn poll_file(&mut self, path: &Path, now: DateTime<Utc>) -> u64 {
        let Ok(mut file) = File::open(path) else {
            return 0;
        };
        let Ok(len) = file.seek(SeekFrom::End(0)) else {
            return 0;
        };
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if self.offset == 0 && len > BOOTSTRAP_TAIL_BYTES {
            self.offset = len - BOOTSTRAP_TAIL_BYTES;
            if file.seek(SeekFrom::Start(self.offset)).is_ok() {
                let mut skip_buf = [0u8; 4096];
                while let Ok(n) = file.read(&mut skip_buf) {
                    if n == 0 {
                        break;
                    }
                    if let Some(pos) = skip_buf[..n].iter().position(|&b| b == b'\n') {
                        self.offset += (pos + 1) as u64;
                        break;
                    }
                    self.offset += n as u64;
                }
            }
        }
        if len == self.offset {
            return 0;
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return 0;
        }
        let mut scanned = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let Ok(n) = file.read(&mut buf) else { break };
            if n == 0 {
                break;
            }
            scanned += n as u64;
            self.offset += n as u64;
            let mut start = 0;
            while start < n {
                if let Some(pos) = buf[start..n].iter().position(|&b| b == b'\n') {
                    let end = start + pos;
                    if self.partial.is_empty() {
                        self.process_line(&buf[start..end], now);
                    } else {
                        self.partial.extend_from_slice(&buf[start..end]);
                        let line = std::mem::take(&mut self.partial);
                        self.process_line(&line, now);
                    }
                    start = end + 1;
                } else {
                    if self.partial.len() + (n - start) <= MAX_LINE_BYTES {
                        self.partial.extend_from_slice(&buf[start..n]);
                    } else {
                        self.partial.clear();
                    }
                    break;
                }
            }
        }
        scanned
    }

    fn process_line(&mut self, line: &[u8], now: DateTime<Utc>) {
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
        if let Some(eff) = root
            .get("perTurnEffort")
            .or_else(|| root.get("effort"))
            .and_then(|v| v.as_str())
        {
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
        if matches!(ev_type, "queue-operation" | "attachment" | "pr-link" | "ai-title" | "custom-title" | "mode") {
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
                self.keyed_usage.clear();
                if self.title.is_none() {
                    self.title = extract_claude_user_text(&root);
                }
            }
            self.last_entry_type = Some("user".into());
            if let Some(t) = ts {
                self.last_boundary_ts = Some(t);
            }
        } else if ev_type == "system" && root.get("subtype").and_then(|v| v.as_str()) == Some("turn_duration") {
            if let Some(ms) = root.get("durationMs").and_then(|v| v.as_f64()) {
                if ms.is_finite() && ms >= 0.0 {
                    self.turn_duration_ms = Some(ms);
                }
            }
        } else if ev_type == "assistant" {
            let Some(msg) = root.get("message") else {
                return;
            };
            self.last_entry_type = Some("assistant".into());
            if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
                if !m.is_empty() {
                    self.model = Some(m.to_string());
                }
            }
            let stop_reason = msg.get("stop_reason").and_then(|v| v.as_str());
            if let Some(sr) = stop_reason {
                self.last_stop_reason = Some(sr.to_string());
            }
            let msg_key = msg
                .get("id")
                .or_else(|| root.get("requestId"))
                .and_then(|v| v.as_str())
                .unwrap_or("anon")
                .to_string();
            let (raw_in, cc, cr, out) = msg
                .get("usage")
                .map(|u| {
                    (
                        json_i64(u, "input_tokens").unwrap_or(0),
                        json_i64(u, "cache_creation_input_tokens").unwrap_or(0),
                        json_i64(u, "cache_read_input_tokens").unwrap_or(0),
                        json_i64(u, "output_tokens").unwrap_or(0),
                    )
                })
                .unwrap_or((0, 0, 0, 0));
            let total_tok = raw_in + cc + cr + out;
            if total_tok > 0 {
                let entry = self.keyed_usage.entry(msg_key.clone()).or_insert((0, 0, 0, 0));
                if total_tok >= entry.0 + entry.1 + entry.2 + entry.3 {
                    *entry = (raw_in, cc, cr, out);
                }
            }
            if let Some(end_ts) = ts {
                let b = self.msg_bounds.entry(msg_key.clone()).or_insert((
                    self.last_boundary_ts.filter(|&b| b <= end_ts),
                    end_ts,
                    out,
                    self.model.clone(),
                ));
                b.1 = b.1.max(end_ts);
                b.2 = b.2.max(out);
                if stop_reason.is_some() && b.2 > 0 {
                    if let Some(start_ts) = b.0 {
                        if b.1 >= start_ts && (b.1 - start_ts).num_seconds() <= 900 {
                            self.samples.push(ResponseSample {
                                provider_id: PROVIDER_CLAUDE.into(),
                                session_id: self.session_id.clone(),
                                turn_id: Some(format!("turn-{}", self.turn_index)),
                                model: b.3.clone(),
                                start: start_ts,
                                end: b.1,
                                output_tokens: b.2,
                            });
                            if self.samples.len() > MAX_SAMPLES_PER_SESSION {
                                let drain = self.samples.len() - MAX_SAMPLES_PER_SESSION;
                                self.samples.drain(0..drain);
                            }
                        }
                    }
                }
                self.last_boundary_ts = Some(end_ts);
            }
        }
    }

    fn is_completed(&self) -> bool {
        self.last_entry_type.as_deref() == Some("assistant")
            && matches!(
                self.last_stop_reason.as_deref(),
                Some("end_turn" | "stop_sequence" | "max_tokens")
            )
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
        if (now - obs).num_seconds() > RUNNING_STALE_SECONDS {
            return None;
        }
        Some(LiveSessionState {
            provider_id: PROVIDER_CLAUDE.into(),
            session_id: self.session_id.clone(),
            turn_id: Some(format!("turn-{}", self.turn_index)),
            model: self.model.clone(),
            phase: self.active_phase(),
            phase_started_at: Some(obs),
            last_activity: obs,
        })
    }

    fn to_turn(&self, now: DateTime<Utc>) -> Option<ConversationTurn> {
        let obs = self.last_event_at?;
        let start = self.turn_start.unwrap_or(obs).min(obs);
        let (mut raw_in, mut cc, mut cr, mut out) = (0i64, 0i64, 0i64, 0i64);
        for &(ri, c_c, c_r, o) in self.keyed_usage.values() {
            raw_in = raw_in.saturating_add(ri);
            cc = cc.saturating_add(c_c);
            cr = cr.saturating_add(c_r);
            out = out.saturating_add(o);
        }
        let total_in = raw_in.saturating_add(cc).saturating_add(cr);
        let completed = self.is_completed();
        let stale = !completed && (now - obs).num_seconds() > RUNNING_STALE_SECONDS;
        let elapsed = self
            .turn_duration_ms
            .map(|ms| ms / 1000.0)
            .unwrap_or_else(|| ((obs - start).num_milliseconds() as f64 / 1000.0).max(0.0));
        let turn_avg = if !stale && elapsed >= 0.5 && out > 0 {
            Some(out as f64 / elapsed)
        } else {
            None
        };
        let cache_hit = if total_in > 0 && cr <= total_in {
            Some((cr as f64 / total_in as f64) * 100.0)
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
        Some(ConversationTurn {
            provider_id: PROVIDER_CLAUDE.into(),
            instance_label: "Claude".into(),
            session_id: self.session_id.clone(),
            turn_id: format!("turn-{}", self.turn_index),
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
            last_response_tok_s: self.samples.last().map(|s| s.avg_tok_per_sec()),
            window_tok_s: 0.0,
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
                    .map(|d| d.as_secs())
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
    let mut turn_id = "session".to_string();
    let mut samples = Vec::new();

    if let Ok(raw) = fs::read_to_string(dir.join("summary.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            title = v.get("generated_title").and_then(|x| x.as_str()).and_then(sanitize_title);
            project = v
                .get("info")
                .and_then(|i| i.get("cwd"))
                .and_then(|x| x.as_str())
                .and_then(dir_basename);
            model = v.get("current_model_id").and_then(|x| x.as_str()).map(|s| s.to_string());
            effort = v.get("reasoning_effort").and_then(|x| x.as_str()).map(|s| s.to_string());
        }
    }
    if let Ok(raw) = fs::read_to_string(dir.join("usage.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            let target = v
                .get("turns")
                .and_then(|t| t.as_array())
                .and_then(|a| a.last())
                .or_else(|| v.get("session"));
            if let Some(node) = target {
                if let Some(n) = json_i64(node, "turnNumber") {
                    turn_id = format!("turn-{n}");
                }
                if let Some(m) = node.get("primaryModelId").and_then(|x| x.as_str()) {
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
    if let Ok(mut f) = File::open(dir.join("updates.jsonl")) {
        if let Ok(len) = f.seek(SeekFrom::End(0)) {
            let start = len.saturating_sub(256 * 1024);
            let _ = f.seek(SeekFrom::Start(start));
            let mut buf = String::new();
            if f.read_to_string(&mut buf).is_ok() {
                for line in buf.lines().skip(if start > 0 { 1 } else { 0 }) {
                    let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                    let ts = parse_ts(v.get("timestamp")).or_else(|| {
                        v.get("_meta").and_then(|m| parse_ts(m.get("agentTimestampMs")))
                    });
                    if let Some(t) = ts {
                        if last_upd_at.is_none_or(|p| t > p) {
                            last_upd_at = Some(t);
                        }
                    }
                    let Some(upd) = v.get("params").and_then(|p| p.get("update")) else { continue };
                    if let Some(su) = upd.get("sessionUpdate").and_then(|x| x.as_str()) {
                        last_su = Some(su.to_string());
                        if su == "turn_completed" {
                            if let Some(u) = upd.get("usage") {
                                let lo = json_i64(u, "outputTokens").unwrap_or(0);
                                // Prefer pure API duration over whole-turn elapsed_ms!
                                let dur_ms = u
                                    .get("apiDurationMs")
                                    .and_then(|x| x.as_f64())
                                    .or_else(|| upd.get("elapsed_ms").and_then(|x| x.as_f64()));
                                if lo > 0 {
                                    if let (Some(end), Some(ms)) = (ts, dur_ms) {
                                        if ms.is_finite() && (500.0..=900_000.0).contains(&ms) {
                                            samples.push(ResponseSample {
                                                provider_id: PROVIDER_GROK.into(),
                                                session_id: sid.to_string(),
                                                turn_id: Some(turn_id.clone()),
                                                model: model.clone(),
                                                start: end - Duration::milliseconds(ms as i64),
                                                end: end.min(now),
                                                output_tokens: lo,
                                            });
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

    let obs = last_upd_at.or(ended_at).unwrap_or(latest_dt).min(now);
    let start = started_at.unwrap_or(obs).min(obs);
    let completed = last_su.as_deref() == Some("turn_completed") || (last_su.is_none() && output > 0);
    let stale = !completed && (now - obs).num_seconds() > RUNNING_STALE_SECONDS;
    let elapsed = ((ended_at.unwrap_or(obs) - start).num_milliseconds() as f64 / 1000.0).max(0.0);
    let phase = if completed {
        "completed".to_string()
    } else if stale {
        "stale".to_string()
    } else if matches!(last_su.as_deref(), Some("tool_call" | "tool_call_update")) {
        "tools".to_string()
    } else {
        "generating".to_string()
    };
    let live = (!completed && !stale).then(|| LiveSessionState {
        provider_id: PROVIDER_GROK.into(),
        session_id: sid.to_string(),
        turn_id: Some(turn_id.clone()),
        model: model.clone(),
        phase: phase.clone(),
        phase_started_at: Some(obs),
        last_activity: obs,
    });
    let cache_hit = if input > 0 && cache_read <= input {
        Some((cache_read as f64 / input as f64) * 100.0)
    } else {
        None
    };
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
        last_response_tok_s: samples.last().map(|s| s.avg_tok_per_sec()),
        window_tok_s: 0.0,
        phase,
        cache_hit_percent: cache_hit,
    });
    (turn, samples, live)
}

// ═══════════════════════════════════════════════════════════════════════
// HELPERS
// ═══════════════════════════════════════════════════════════════════════

pub(crate) fn collect_recent_jsonl<F: FnMut(PathBuf, std::time::SystemTime, u64)>(
    dir: &Path,
    cutoff: DateTime<Utc>,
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
            collect_recent_jsonl(&p, cutoff, max_depth - 1, cb);
        } else if ft.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jsonl")) {
            if let Ok(meta) = entry.metadata() {
                if meta.len() > 0 {
                    if let Ok(mt) = meta.modified() {
                        let dt: DateTime<Utc> = mt.into();
                        if dt >= cutoff {
                            cb(p, mt, meta.len());
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn parse_ts(val: Option<&Value>) -> Option<DateTime<Utc>> {
    let v = val?;
    if let Some(s) = v.as_str() {
        return DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.with_timezone(&Utc));
    }
    if let Some(num) = v.as_f64() {
        if !num.is_finite() || num <= 0.0 {
            return None;
        }
        let secs = if num < 1_000_000_000_000.0 {
            num
        } else {
            num / 1000.0
        };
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
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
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
        s = if let Some(end) = after.find("</USER_REQUEST>") {
            &after[..end]
        } else {
            after
        };
    }
    if let Some(meta) = s.find("<ADDITIONAL_METADATA>") {
        s = &s[..meta];
    }
    let collapsed: String = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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
    let Some(arr) = root
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    else {
        return false;
    };
    !arr.is_empty()
        && arr
            .iter()
            .all(|item| item.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_token_usage_record_excludes_tool_time_and_fixes_phase() {
        let now = DateTime::parse_from_rfc3339("2026-12-25T05:37:30Z")
            .unwrap()
            .with_timezone(&Utc);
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
}
