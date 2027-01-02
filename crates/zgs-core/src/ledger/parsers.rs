use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Local, Utc};
use serde_json::Value;

use crate::paths::{BoundedLine, read_bounded_line, read_to_string_bounded};
use crate::scanner::{json_i64, parse_ts};

use super::{
    CODEX_ACCOUNTING_VERSION, CodexDailyModelUsage, CodexFileIndex, ExternalDailyModelUsage,
    ExternalDayCache, IDLE_LEDGER_LINE_CAP, MAX_LEDGER_LINE_BYTES,
};

type CodexBucketKey = (String, Option<String>, String, bool);
type CodexBucketTotals = (i64, i64, i64, i64, i64);
type ExternalBucketKey = (String, Option<String>, bool);
type ExternalBucketTotals = (i64, i64, i64, i64);
type GrokBucketKey = (String, Option<String>);
type GrokBucketTotals = (i64, i64, i64, i64, f64, bool);

pub(crate) fn session_id_from_filename(file_name: &str) -> Option<&str> {
    let stem = Path::new(file_name).file_stem()?.to_str()?;
    if stem.len() < 36 {
        return None;
    }
    let cand = stem.get(stem.len() - 36..)?;
    uuid::Uuid::parse_str(cand).ok().map(|_| cand)
}

pub(crate) fn read_codex_fork_meta(path: &Path) -> Option<(String, Option<DateTime<Utc>>)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let mut raw_buf = Vec::new();
    match read_bounded_line(&mut reader, &mut raw_buf, 256 * 1024, 0).ok()? {
        BoundedLine::Line { .. } => {}
        BoundedLine::Eof | BoundedLine::Skipped { .. } => return None,
    }
    let line = std::str::from_utf8(&raw_buf).ok()?;
    let v: Value = serde_json::from_str(line.trim_start_matches('\u{feff}')).ok()?;
    if v.get("type").and_then(|x| x.as_str()) != Some("session_meta") {
        return None;
    }
    let payload = v.get("payload")?;
    let parent_id = payload
        .get("parent_thread_id")
        .or_else(|| payload.get("forked_from_id"))
        .or_else(|| {
            payload
                .get("source")
                .and_then(|s| s.get("subagent"))
                .and_then(|s| s.get("thread_spawn"))
                .and_then(|s| s.get("parent_thread_id"))
        })
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let forked_at = parse_ts(payload.get("timestamp").or_else(|| v.get("timestamp")));
    Some((parent_id, forked_at))
}

pub(crate) fn read_parent_baseline_at(path: &Path, forked_at: DateTime<Utc>) -> Option<(i64, i64, i64, i64)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut best: Option<(i64, i64, i64, i64)> = None;
    loop {
        match read_bounded_line(&mut reader, &mut raw_buf, 512 * 1024, IDLE_LEDGER_LINE_CAP) {
            Ok(BoundedLine::Eof) | Err(_) => break,
            Ok(BoundedLine::Skipped { .. }) => continue,
            Ok(BoundedLine::Line { .. }) => {}
        }
        let Ok(line) = std::str::from_utf8(&raw_buf) else {
            continue;
        };
        if !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let payload = v.get("payload").unwrap_or(&v);
        if v.get("type").and_then(|x| x.as_str()) != Some("event_msg")
            || payload.get("type").and_then(|x| x.as_str()) != Some("token_count")
        {
            continue;
        }
        let Some(ts) = parse_ts(v.get("timestamp")) else {
            continue;
        };
        if ts > forked_at {
            break;
        }
        let Some(tot) = payload.get("info").and_then(|i| i.get("total_token_usage")) else {
            continue;
        };
        if let Some(t_all) = json_i64(tot, "total_tokens") {
            let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
            let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
            let t_cw = json_i64(tot, "cache_write_input_tokens")
                .or_else(|| json_i64(tot, "cache_creation_input_tokens"))
                .unwrap_or(0);
            best = Some((t_all, t_in, t_cached, t_cw));
        }
    }
    best
}

pub(crate) fn normalize_service_tier(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("").to_ascii_lowercase().as_str() {
        "" | "default" | "auto" | "standard" => "standard".into(),
        other => other.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_codex_file_totals(
    key: &str,
    path: &Path,
    length: i64,
    ticks: i64,
    previous: Option<&CodexFileIndex>,
    historical_baseline_at: Option<DateTime<Utc>>,
    has_historical_baseline: bool,
    session_paths: &HashMap<String, (&Path, u64)>,
) -> Option<CodexFileIndex> {
    // One accounting path for cold reads and every appended event. Resume only at
    // a complete line with an authoritative cumulative counter, never in a replay.
    let mut file = File::open(path).ok()?;
    let prior = previous.filter(|p| {
        p.accounting_version == CODEX_ACCOUNTING_VERSION
            && p.has_token_data
            && p.last_total_tokens > 0
            && p.length > 0
            && length > p.length
            && p.spend_scanned_length == Some(p.length)
            && p.daily_model_usage.is_some()
            && (historical_baseline_at.is_none() || p.baseline_tokens.is_some())
    });
    let mut start = 0;
    if let Some(p) = prior {
        file.seek(SeekFrom::Start(p.length as u64 - 1)).ok()?;
        let mut last = [0];
        file.read_exact(&mut last).ok()?;
        if last[0] == b'\n' {
            start = p.length;
        }
    }
    let prior = prior.filter(|_| start != 0);
    file.seek(SeekFrom::Start(start as u64)).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take((length - start) as u64));
    // Check fork/subagent metadata to prevent double-counting inherited parent tokens!
    let fork_meta = if prior.is_none() { read_codex_fork_meta(path) } else { None };
    let parent_inherited = fork_meta.as_ref().and_then(|(parent_id, forked_at)| {
        let (parent_path, _) = session_paths.get(&parent_id.to_ascii_lowercase())?;
        forked_at.and_then(|ts| read_parent_baseline_at(parent_path, ts))
    });

    let mut total_tokens = 0i64;
    let mut tokens_before_cutoff = 0i64;
    let mut last_total = parent_inherited.map(|x| x.0).unwrap_or(0);
    let mut input_tokens = 0i64;
    let mut cached_tokens = 0i64;
    let mut last_input = parent_inherited.map(|x| x.1).unwrap_or(0);
    let mut last_cached = parent_inherited.map(|x| x.2).unwrap_or(0);
    let mut last_cw = parent_inherited.map(|x| x.3).unwrap_or(0);
    let mut current_model: Option<String> = None;
    let mut current_tier = "standard".to_string();
    // Keyed by (day, model, pricing_tier, is_long_context) -> (in, cached, cw, out, unattr)
    let mut by_bucket: BTreeMap<CodexBucketKey, CodexBucketTotals> = BTreeMap::new();
    let mut by_day_totals: BTreeMap<String, (i64, i64, i64)> = BTreeMap::new(); // (tot, in, cached)
    let mut has_data = parent_inherited.is_some();
    let mut saw_any_token_event = false;
    let is_fork = fork_meta.is_some();
    let mut fork_replay_cleared = !is_fork;
    let mut replay = None;

    if let Some(p) = prior {
        has_data = true;
        saw_any_token_event = true;
        total_tokens = p.total_tokens;
        input_tokens = p.input_tokens.unwrap_or(0);
        cached_tokens = p.cached_input_tokens.unwrap_or(0);
        last_total = p.last_total_tokens;
        last_input = p.last_input_tokens.unwrap_or_default();
        last_cached = p.last_cached_input_tokens.unwrap_or_default();
        last_cw = p.spend_last_cache_write_input_tokens.unwrap_or_default();
        current_model = p.spend_current_model.clone();
        current_tier = p.spend_current_service_tier.clone().unwrap_or(current_tier);
        for b in p.daily_model_usage.iter().flatten() {
            let key = (b.local_date.clone(), b.model.clone(), b.pricing_tier.clone(), b.is_long_context);
            let row = by_bucket.entry(key).or_default();
            row.0 += b.input_tokens;
            row.1 += b.cached_input_tokens;
            row.2 += b.cache_write_input_tokens;
            row.3 += b.output_tokens;
            row.4 += b.unattributed_tokens;
            let dt = by_day_totals.entry(b.local_date.clone()).or_default();
            dt.0 += b.input_tokens + b.output_tokens + b.unattributed_tokens;
            dt.1 += b.input_tokens;
            dt.2 += b.cached_input_tokens;
        }
    }
    let mut records = HashMap::new();
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut scanned_end = start;
    let mut idx = 0usize;
    loop {
        let (n, ended_nl) = match read_bounded_line(
            &mut reader,
            &mut raw_buf,
            MAX_LEDGER_LINE_BYTES,
            IDLE_LEDGER_LINE_CAP,
        )
        .ok()?
        {
            BoundedLine::Eof => break,
            BoundedLine::Skipped { bytes_read, ended_nl } => {
                idx += 1;
                if ended_nl {
                    scanned_end += bytes_read as i64;
                    continue;
                }
                break;
            }
            BoundedLine::Line { bytes_read, ended_nl } => (bytes_read, ended_nl),
        };
        idx += 1;
        if ended_nl {
            scanned_end += n as i64;
        }
        let Ok(line) = std::str::from_utf8(&raw_buf) else {
            // Skip malformed UTF-8 or mid-character trailing partial line without aborting the file.
            continue;
        };
        if !ended_nl {
            if serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')).is_ok() {
                scanned_end += n as i64;
            } else {
                continue;
            }
        }
        if !line.contains("\"token_usage_record\"")
            && !line.contains("\"token_count\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"inter_agent_communication_metadata\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if rtype == "inter_agent_communication_metadata" {
            // Everything before this marker in a forked/subagent rollout is replayed parent history.
            records.clear();
            if is_fork && !fork_replay_cleared {
                if let Some((all, input, cached, cw)) = replay {
                    last_total = all;
                    last_input = input;
                    last_cached = cached;
                    last_cw = cw;
                    has_data = true;
                }
                total_tokens = 0;
                tokens_before_cutoff = 0;
                input_tokens = 0;
                cached_tokens = 0;
                by_bucket.clear();
                by_day_totals.clear();
                fork_replay_cleared = true;
            }
            continue;
        }
        let payload = v.get("payload").unwrap_or(&v);
        if rtype == "token_usage_record" && !saw_any_token_event {
            if let (Some(ts), Some(usage)) = (parse_ts(v.get("timestamp")), payload.get("usage")) {
                let id = payload["response_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("r:{s}"))
                    .unwrap_or_else(|| format!("line:{idx}"));
                let model = payload["model"].as_str().map(String::from).or_else(|| current_model.clone());
                let numbers = ["input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens"]
                    .map(|k| json_i64(usage, k).unwrap_or_default().max(0));
                records.insert(id, (ts, model, current_tier.clone(), numbers));
            }
            continue;
        }
        if rtype == "turn_context" {
            if let Some(m) = payload.get("model").and_then(|x| x.as_str()) {
                current_model = Some(m.to_string());
            }
            if let Some(tier) = payload
                .get("service_tier")
                .or_else(|| payload.get("serviceTier"))
                .and_then(|x| x.as_str())
            {
                current_tier = normalize_service_tier(Some(tier));
            }
            continue;
        }
        if rtype != "event_msg"
            || payload.get("type").and_then(|x| x.as_str()) != Some("token_count")
        {
            continue;
        }
        let Some(info) = payload.get("info") else { continue };
        let Some(tot) = info.get("total_token_usage") else { continue };
        let Some(t_all) = json_i64(tot, "total_tokens") else { continue };
        let t_in = json_i64(tot, "input_tokens").unwrap_or(0);
        let t_cached = json_i64(tot, "cached_input_tokens").unwrap_or(0);
        let t_cw = json_i64(tot, "cache_write_input_tokens")
            .or_else(|| json_i64(tot, "cache_creation_input_tokens"))
            .unwrap_or(0);
        let last = info.get("last_token_usage");
        let last_turn_in = last
            .and_then(|l| json_i64(l, "input_tokens"))
            .unwrap_or(0);

        // If forked against a known parent baseline, skip replayed events at/below parent total.
        if !fork_replay_cleared {
            replay = Some((t_all, t_in, t_cached, t_cw));
        }
        if let Some((p_all, _, _, _)) = parent_inherited.filter(|_| !fork_replay_cleared)
            && t_all <= p_all
        {
            saw_any_token_event = true;
            last_total = last_total.max(t_all);
            last_input = last_input.max(t_in);
            last_cached = last_cached.max(t_cached);
            last_cw = last_cw.max(t_cw);
            continue;
        }

        let delta_all = if has_data && t_all >= last_total {
            t_all - last_total
        } else {
            last.and_then(|l| json_i64(l, "total_tokens")).unwrap_or(t_all)
        };
        let delta_in = if has_data && t_in >= last_input {
            t_in - last_input
        } else {
            last.and_then(|l| json_i64(l, "input_tokens")).unwrap_or(t_in)
        };
        let delta_cached = if has_data && t_cached >= last_cached {
            t_cached - last_cached
        } else {
            last.and_then(|l| json_i64(l, "cached_input_tokens"))
                .unwrap_or(t_cached)
        };
        let delta_cw = if has_data && t_cw >= last_cw {
            t_cw - last_cw
        } else {
            last.and_then(|l| {
                json_i64(l, "cache_write_input_tokens")
                    .or_else(|| json_i64(l, "cache_creation_input_tokens"))
            })
            .unwrap_or(t_cw)
        };
        let delta_out = delta_all.saturating_sub(delta_in).max(0);
        let is_lc = last_turn_in > 272_000;

        if delta_all > 0 {
            total_tokens = total_tokens.saturating_add(delta_all);
            input_tokens = input_tokens.saturating_add(delta_in);
            cached_tokens = cached_tokens.saturating_add(delta_cached);
            if let Some(ts) = parse_ts(v.get("timestamp")) {
                if let Some(cutoff) = historical_baseline_at
                    && ts <= cutoff
                {
                    tokens_before_cutoff = tokens_before_cutoff.saturating_add(delta_all);
                }
                let day = ts.with_timezone(&Local).format("%Y-%m-%d").to_string();
                let dt = by_day_totals.entry(day.clone()).or_default();
                dt.0 = dt.0.saturating_add(delta_all);
                dt.1 = dt.1.saturating_add(delta_in);
                dt.2 = dt.2.saturating_add(delta_cached);

                let b = by_bucket
                    .entry((day, current_model.clone(), current_tier.clone(), is_lc))
                    .or_default();
                b.0 = b.0.saturating_add(delta_in);
                b.1 = b.1.saturating_add(delta_cached);
                b.2 = b.2.saturating_add(delta_cw);
                b.3 = b.3.saturating_add(delta_out);
            }
        }
        has_data = true;
        saw_any_token_event = true;
        last_total = t_all;
        last_input = t_in;
        last_cached = t_cached;
        last_cw = t_cw;
    }

    if is_fork && !fork_replay_cleared && parent_inherited.is_none() {
        return None;
    }
    // Records are a fallback for rollouts without cumulative counts. A later
    // counter replaces the fallback by replaying that file from the beginning.
    if !saw_any_token_event && !is_fork {
        for (ts, model, tier, [input, cache, write, output]) in records.into_values() {
            let total = input.saturating_add(output);
            if total == 0 {
                continue;
            }
            saw_any_token_event = true;
            total_tokens = total_tokens.saturating_add(total);
            input_tokens = input_tokens.saturating_add(input);
            cached_tokens = cached_tokens.saturating_add(cache);
            if historical_baseline_at.is_some_and(|cut| ts <= cut) {
                tokens_before_cutoff += total;
            }
            let day = ts.with_timezone(&Local).date_naive().to_string();
            let dt = by_day_totals.entry(day.clone()).or_default();
            dt.0 += total;
            dt.1 += input;
            dt.2 += cache;
            let row = by_bucket.entry((day, model, tier, input > 272_000)).or_default();
            row.0 += input;
            row.1 += cache;
            row.2 += write;
            row.3 += output;
        }
    }
    if !saw_any_token_event && previous.is_some_and(|p| p.has_token_data) {
        return None;
    }
    let latest_local_date = by_day_totals.keys().next_back().cloned();
    let latest_day = latest_local_date
        .as_ref()
        .and_then(|k| by_day_totals.get(k))
        .copied()
        .unwrap_or_default();

    let daily_model_usage: Vec<CodexDailyModelUsage> = by_bucket
        .into_iter()
        .map(|((day, model, tier, is_lc), (i, c, cw, o, u))| CodexDailyModelUsage {
            local_date: day,
            model,
            pricing_tier: tier,
            is_long_context: is_lc,
            input_tokens: i,
            cached_input_tokens: c,
            output_tokens: o,
            unattributed_tokens: u,
            cache_write_input_tokens: cw,
        })
        .collect();

    // Preserve baselineTokens from previous index entry; recompute on accounting-version
    // upgrade full rescans so v1->v2 fork deduplication does not swallow new post-cutoff tokens.
    // When a historical baseline total exists without a cutoff timestamp, new files start at 0.
    let upgrading_from_old_version =
        prior.is_none() && previous.is_some_and(|p| p.accounting_version != CODEX_ACCOUNTING_VERSION);
    let baseline_tokens = if upgrading_from_old_version && historical_baseline_at.is_some() {
        Some(tokens_before_cutoff)
    } else {
        previous
            .and_then(|p| p.baseline_tokens)
            .or_else(|| historical_baseline_at.map(|_| tokens_before_cutoff))
            .or_else(|| (has_historical_baseline && previous.is_none()).then_some(0))
    };

    Some(CodexFileIndex {
        key: key.to_string(),
        length: scanned_end,
        last_write_time_utc_ticks: ticks,
        has_token_data: saw_any_token_event,
        total_tokens,
        last_total_tokens: last_total,
        latest_local_date,
        latest_day_tokens: latest_day.0,
        input_tokens: saw_any_token_event.then_some(input_tokens),
        cached_input_tokens: saw_any_token_event.then_some(cached_tokens),
        last_input_tokens: saw_any_token_event.then_some(last_input),
        last_cached_input_tokens: saw_any_token_event.then_some(last_cached),
        latest_day_input_tokens: saw_any_token_event.then_some(latest_day.1),
        latest_day_cached_input_tokens: saw_any_token_event.then_some(latest_day.2),
        accounting_version: CODEX_ACCOUNTING_VERSION,
        legacy_lifetime_only: None,
        daily_model_usage: Some(daily_model_usage),
        baseline_tokens,
        spend_accounting_version: previous.and_then(|p| p.spend_accounting_version).or(Some(2)),
        spend_current_model: current_model.or_else(|| previous.and_then(|p| p.spend_current_model.clone())),
        spend_current_service_tier: Some(current_tier),
        spend_last_cache_write_input_tokens: Some(last_cw),
        spend_last_cached_input_tokens: saw_any_token_event.then_some(last_cached),
        spend_last_input_tokens: saw_any_token_event.then_some(last_input),
        spend_last_output_tokens: previous.and_then(|p| p.spend_last_output_tokens),
        spend_last_total_tokens: saw_any_token_event.then_some(last_total),
        spend_scanned_length: Some(scanned_end),
    })
}

pub(super) type ExternalParsedLedger =
    (BTreeMap<String, i64>, BTreeMap<String, ExternalDayCache>, Vec<ExternalDailyModelUsage>);

#[derive(Default)]
pub(super) struct UsageJournal {
    pub(super) length: u64,
    pub(super) aliases: HashMap<String, String>,
    pub(super) entries: HashMap<String, (String, Option<String>, [i64; 4])>,
}
impl UsageJournal {
    pub(super) fn read(&mut self, path: &Path, agy: bool, length: u64) -> Option<ExternalParsedLedger> {
        let mut file = File::open(path).ok()?;
        if self.length > 0 {
            let can_append = if length > self.length {
                file.seek(SeekFrom::Start(self.length - 1)).ok()?;
                let mut b = [0];
                file.read_exact(&mut b).ok()?;
                b[0] == b'\n'
            } else {
                false
            };
            if !can_append {
                *self = Self::default();
                file.rewind().ok()?;
            }
        }
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(length - self.length));
        let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut saw_partial_trailing = false;
        loop {
            let pos = self.length;
            let (size, ended_nl) = match read_bounded_line(
                &mut reader,
                &mut raw_buf,
                MAX_LEDGER_LINE_BYTES,
                IDLE_LEDGER_LINE_CAP,
            )
            .ok()?
            {
                BoundedLine::Eof => break,
                BoundedLine::Skipped { bytes_read, ended_nl } => {
                    if ended_nl {
                        self.length += bytes_read as u64;
                        continue;
                    }
                    saw_partial_trailing = true;
                    break;
                }
                BoundedLine::Line { bytes_read, ended_nl } => (bytes_read, ended_nl),
            };
            if !ended_nl {
                let Ok(line) = std::str::from_utf8(&raw_buf) else {
                    saw_partial_trailing = true;
                    break;
                };
                if serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')).is_err() {
                    saw_partial_trailing = true;
                    break;
                }
            }
            self.length += size as u64;
            let Ok(line) = std::str::from_utf8(&raw_buf) else {
                continue;
            };
            if !line.contains(if agy { "PLANNER_RESPONSE" } else { "\"usage\"" }) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else { continue };
            let anon = || format!("line:{pos}");
            let (key, msg, ts, values) = if agy {
                if v["type"] != "PLANNER_RESPONSE" {
                    continue;
                }
                (
                    json_i64(&v, "step_index").map(|id| format!("step:{id}")).unwrap_or_else(anon),
                    &v,
                    v.get("created_at"),
                    ["input_tokens", "cache_creation_tokens", "cache_read_tokens", "output_tokens"]
                        .map(|k| json_i64(&v, k).unwrap_or_default()),
                )
            } else {
                if v["type"] != "assistant" {
                    continue;
                }
                let msg = &v["message"];
                let Some(usage) = msg.get("usage") else { continue };
                let mid = crate::scanner::non_empty_str(msg, "id");
                let rid = crate::scanner::non_empty_str(&v, "requestId");
                let prior = rid.and_then(|r| self.aliases.get(r)).cloned();
                let key = mid.or(prior.as_deref()).or(rid).map(String::from).unwrap_or_else(anon);
                if let Some(r) = rid {
                    self.aliases.insert(r.into(), key.clone());
                }
                if let Some(old) = prior.filter(|p| p != &key)
                    && let Some(row) = self.entries.remove(&old)
                {
                    let to = self.entries.entry(key.clone()).or_insert_with(|| row.clone());
                    merge_counters(&mut to.2, row.2);
                }
                (key, msg, v.get("timestamp"), crate::scanner::claude_usage(usage))
            };
            let model = crate::scanner::non_empty_str(msg, "model");
            if model.is_some_and(|s| s.eq_ignore_ascii_case("<synthetic>")) || values.iter().all(|x| *x <= 0) {
                continue;
            }
            let entry = self.entries.entry(key).or_insert_with(|| {
                (parse_ts(ts).unwrap_or_else(Utc::now).with_timezone(&Local).date_naive().to_string(), None, [0; 4])
            });
            if let Some(m) = model {
                entry.1 = Some(m.into());
            }
            merge_counters(&mut entry.2, values);
        }
        if self.length != length && !saw_partial_trailing {
            return None;
        }
        Some(self.totals())
    }
    fn totals(&self) -> ExternalParsedLedger {
        let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
        let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();
        let mut by_bucket: BTreeMap<ExternalBucketKey, ExternalBucketTotals> = BTreeMap::new();
        for (day, model, [raw_in, cc, cr, out]) in self.entries.values().cloned() {
            let tot_in = raw_in.saturating_add(cc).saturating_add(cr);
            let tot = tot_in.saturating_add(out);
            let is_lc = tot_in > 200_000;
            *by_day.entry(day.clone()).or_default() += tot;
            if tot_in > 0 {
                let c = by_cache.entry(day.clone()).or_default();
                c.input = c.input.saturating_add(tot_in);
                c.cached_read = c.cached_read.saturating_add(cr);
                c.cache_write = c.cache_write.saturating_add(cc);
            }
            let b = by_bucket.entry((day, model, is_lc)).or_default();
            b.0 = b.0.saturating_add(tot_in);
            b.1 = b.1.saturating_add(cr);
            b.2 = b.2.saturating_add(cc);
            b.3 = b.3.saturating_add(out);
        }
        let by_model = by_bucket
            .into_iter()
            .map(|((local_date, model, is_long_context), (i, cr, cc, o))| ExternalDailyModelUsage {
                local_date,
                model,
                is_long_context,
                input_tokens: i,
                cached_input_tokens: cr,
                cache_write_input_tokens: cc,
                output_tokens: o,
                direct_usd: None,
            })
            .collect();
        (by_day, by_cache, by_model)
    }
}
fn merge_counters(prev: &mut [i64; 4], next: [i64; 4]) {
    for (p, n) in prev.iter_mut().zip(next) {
        *p = (*p).max(n);
    }
}

pub(super) fn parse_grok_usage_ledger(path: &Path, fallback_dt: DateTime<Utc>) -> Option<ExternalParsedLedger> {
    let raw = read_to_string_bounded(path, 16 * 1024 * 1024).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    if let Some(turns) = v.get("turns").and_then(Value::as_array) {
        return grok_totals(turns.iter().map(|v| (v, None)), fallback_dt);
    }
    grok_totals(std::iter::once((v.get("session").unwrap_or(&v), None)), fallback_dt)
}

fn grok_totals<'a>(
    records: impl Iterator<Item = (&'a Value, Option<DateTime<Utc>>)>,
    fallback_dt: DateTime<Utc>,
) -> Option<ExternalParsedLedger> {
    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_cache: BTreeMap<String, ExternalDayCache> = BTreeMap::new();
    // (day, model) -> (in, cr, cc, out, direct_usd_sum, has_direct_usd)
    let mut by_bucket: BTreeMap<GrokBucketKey, GrokBucketTotals> = BTreeMap::new();

    let mut add_node = |node: &Value, stamp: Option<DateTime<Utc>>| {
        let inp = json_i64(node, "inputTokens").unwrap_or(0);
        let cr = json_i64(node, "cachedReadTokens").unwrap_or(0);
        let cc = json_i64(node, "cacheCreationTokens").unwrap_or(0);
        let out = json_i64(node, "outputTokens").unwrap_or(0);
        let tot = json_i64(node, "totalTokens")
            .unwrap_or_else(|| inp.saturating_add(out))
            .max(inp.saturating_add(out));
        if tot <= 0 {
            return;
        }
        let eff_out = tot.saturating_sub(inp).max(out);
        let model = node
            .get("primaryModelId")
            .or_else(|| node.get("model"))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                node.get("modelUsage")
                    .and_then(|m| m.as_object())
                    .and_then(|o| o.keys().next().cloned())
            });
        let ticks_usd = json_i64(node, "costUsdTicks")
            .filter(|&t| t > 0)
            .map(|t| (t as f64) / 10_000_000_000.0);
        let day = parse_ts(node.get("endedAt"))
            .or_else(|| parse_ts(node.get("startedAt")))
            .or(stamp)
            .unwrap_or(fallback_dt)
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string();
        *by_day.entry(day.clone()).or_default() += tot;
        if inp > 0 {
            let c = by_cache.entry(day.clone()).or_default();
            c.input = c.input.saturating_add(inp);
            c.cached_read = c.cached_read.saturating_add(cr);
            c.cache_write = c.cache_write.saturating_add(cc);
        }
        let b = by_bucket.entry((day, model)).or_default();
        b.0 = b.0.saturating_add(inp);
        b.1 = b.1.saturating_add(cr);
        b.2 = b.2.saturating_add(cc);
        b.3 = b.3.saturating_add(eff_out);
        if let Some(u) = ticks_usd {
            b.4 += u;
            b.5 = true;
        }
    };

    for (node, stamp) in records {
        add_node(node, stamp);
    }
    let by_model = by_bucket
        .into_iter()
        .map(|((local_date, model), (i, cr, cc, o, usd, has_usd))| ExternalDailyModelUsage {
            local_date,
            model,
            is_long_context: false,
            input_tokens: i,
            cached_input_tokens: cr,
            cache_write_input_tokens: cc,
            output_tokens: o,
            direct_usd: has_usd.then_some(usd),
        })
        .collect();
    Some((by_day, by_cache, by_model))
}

pub(super) fn parse_grok_updates_ledger(
    path: &Path,
    fallback_dt: DateTime<Utc>,
) -> Option<ExternalParsedLedger> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut records = HashMap::new();
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut idx = 0usize;
    loop {
        match read_bounded_line(
            &mut reader,
            &mut raw_buf,
            MAX_LEDGER_LINE_BYTES,
            IDLE_LEDGER_LINE_CAP,
        )
        .ok()?
        {
            BoundedLine::Eof => break,
            BoundedLine::Skipped { .. } => {
                idx += 1;
                continue;
            }
            BoundedLine::Line { .. } => {}
        }
        let line_idx = idx;
        idx += 1;
        let Ok(line) = std::str::from_utf8(&raw_buf) else { continue };
        if !line.contains("Tokens") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else { continue };
        let update = v.pointer("/params/update").unwrap_or(&v);
        let node = update.get("usage").unwrap_or(update);
        if node.get("totalTokens").is_none()
            && node.get("outputTokens").is_none()
            && node.get("inputTokens").is_none()
        {
            continue;
        }
        let key = crate::scanner::non_empty_str(update, "responseId")
            .map(|x| format!("r:{x}"))
            .or_else(|| json_i64(update, "turnNumber").map(|x| format!("t:{x}")))
            .unwrap_or_else(|| format!("line:{line_idx}"));
        records.insert(key, (node.clone(), parse_ts(v.get("timestamp"))));
    }
    grok_totals(records.values().map(|(v, ts)| (v, *ts)), fallback_dt)
}
