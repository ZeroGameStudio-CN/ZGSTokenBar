use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::Value;

use crate::paths::sha256_hex;

use super::BOOTSTRAP_TAIL_BYTES;

// ═══════════════════════════════════════════════════════════════════════
// HELPERS
// ═══════════════════════════════════════════════════════════════════════

pub(super) fn strip_utf8_bom(line: &[u8]) -> &[u8] {
    line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line)
}

pub(super) fn dir_mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub(super) fn push_codex_watch_dirs(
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

pub(super) enum CodexGiantPrefix {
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

pub(super) fn parse_codex_giant_prefix(raw: &[u8], has_pending_calls: bool) -> Option<CodexGiantPrefix> {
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
pub(super) fn codex_tail_event(file: &mut File, live_len: u64) -> (Option<(DateTime<Utc>, bool)>, u64) {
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

pub(super) fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub(super) fn codex_session_id(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if let Some(id) = stem.get(stem.len().saturating_sub(36)..)
        && id.len() == 36
        && uuid::Uuid::parse_str(id).is_ok()
    {
        return id.to_string();
    }
    sha256_hex(path.to_string_lossy().as_bytes())[..16].to_string()
}

pub(super) fn dir_basename(cwd: &str) -> Option<String> {
    let trimmed = cwd.trim().trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(name.chars().take(64).collect())
}

pub(super) fn sanitize_title(raw: &str) -> Option<String> {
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

pub(super) fn normalize_tier(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "default" | "auto" | "standard" => Some("standard".into()),
        "priority" | "fast" => Some("fast".into()),
        "ultrafast" => Some("ultrafast".into()),
        "flex" => Some("flex".into()),
        "batch" => Some("batch".into()),
        _ => None,
    }
}

pub(super) fn extract_codex_user_text(payload: &Value) -> Option<String> {
    if let Some(arr) = payload.get("content").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()).and_then(sanitize_title) {
                return Some(t);
            }
        }
    }
    payload.get("content").and_then(|v| v.as_str()).and_then(sanitize_title)
}

pub(super) fn extract_claude_user_text(root: &Value) -> Option<String> {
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

pub(super) fn is_claude_tool_result(root: &Value) -> bool {
    let Some(arr) = root.get("message").and_then(|m| m.get("content")).and_then(|c| c.as_array()) else {
        return false;
    };
    !arr.is_empty() && arr.iter().all(|item| item.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
}
