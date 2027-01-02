//! The CLI and the retained-session IPC share calendar filters, ordering and formatting.
use crate::{ledger::estimate_usage_usd, paths::sha256_hex, scanner::ConversationTurn};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

const SORTS: [&str; 11] =
    ["recent", "name", "state", "started", "input", "output", "cache", "cache-hit", "cost", "speed", "first"];

pub struct Query {
    days: i64,
    model: Option<String>,
    project: Option<String>,
    search: Option<String>,
    sort: String,
    ascending: bool,
}

pub struct Export {
    pub csv: String,
    pub rows: usize,
    pub unpriced: usize,
}

impl Query {
    pub fn new(
        range: &str,
        sort: &str,
        ascending: bool,
        model: Option<String>,
        project: Option<String>,
        search: Option<String>,
    ) -> Option<Self> {
        let days = match range {
            "today" | "1d" => 1,
            "week" | "7d" => 7,
            "month" | "30d" => 30,
            "retained" | "all" => 0,
            _ => return None,
        };
        if !SORTS.contains(&sort) && !matches!(sort, "date" | "tokens") {
            return None;
        }
        Some(Self { days, sort: sort.into(), ascending, model, project, search })
    }

    pub fn export(self, input: Vec<ConversationTurn>, now: DateTime<Utc>) -> Export {
        let Self { days, model: model_f, project: project_f, search: search_f, sort, ascending } = self;
        let sort_by = sort.as_str();
        let today = now.with_timezone(&chrono::Local).date_naive();
        let cost = |t: &ConversationTurn| {
            let inp = t.input_tokens.unwrap_or_default();
            estimate_usage_usd(
                t.model.as_deref(),
                t.service_tier.as_deref().unwrap_or("standard"),
                inp > 272_000,
                inp,
                t.cached_input_tokens.unwrap_or_default(),
                t.cache_write_tokens.unwrap_or_default(),
                t.output_tokens,
                None,
            )
        };
        let mut rows: Vec<_> = input
            .into_iter()
            .filter(|t| {
                let age =
                    today.signed_duration_since(t.started_at.with_timezone(&chrono::Local).date_naive()).num_days();
                if days > 0 && !(0..days).contains(&age) {
                    return false;
                }
                if let Some(mf) = &model_f
                    && !t.model.as_deref().unwrap_or("").to_ascii_lowercase().contains(mf)
                {
                    return false;
                }
                if let Some(pf) = &project_f
                    && !t.project_name.as_deref().unwrap_or("").to_ascii_lowercase().contains(pf)
                {
                    return false;
                }
                if let Some(sf) = &search_f {
                    let hay = format!(
                        "{} {} {} {} {} {} {}",
                        t.title.as_deref().unwrap_or(""),
                        t.model.as_deref().unwrap_or(""),
                        t.project_name.as_deref().unwrap_or(""),
                        t.session_id,
                        t.turn_id,
                        t.service_tier.as_deref().unwrap_or_default(),
                        t.effort.as_deref().unwrap_or_default()
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(sf) {
                        return false;
                    }
                }
                true
            })
            .collect();
        rows.sort_by(|a, b| {
            let ord = match sort_by {
                "name" => a
                    .title
                    .as_ref()
                    .or(a.project_name.as_ref())
                    .unwrap_or(&a.session_id)
                    .cmp(b.title.as_ref().or(b.project_name.as_ref()).unwrap_or(&b.session_id)),
                "state" => a.phase.cmp(&b.phase),
                "started" => a.started_at.cmp(&b.started_at),
                "input" => a.input_tokens.cmp(&b.input_tokens),
                "output" => a.output_tokens.cmp(&b.output_tokens),
                "cache" => a.cached_input_tokens.cmp(&b.cached_input_tokens),
                "cache-hit" => {
                    a.cache_hit_percent.partial_cmp(&b.cache_hit_percent).unwrap_or(std::cmp::Ordering::Equal)
                }
                "cost" => cost(a).partial_cmp(&cost(b)).unwrap_or(std::cmp::Ordering::Equal),
                "first" => {
                    a.first_token_seconds.partial_cmp(&b.first_token_seconds).unwrap_or(std::cmp::Ordering::Equal)
                }
                "tokens" => a
                    .input_tokens
                    .unwrap_or(0)
                    .saturating_add(a.output_tokens)
                    .cmp(&b.input_tokens.unwrap_or(0).saturating_add(b.output_tokens)),
                "speed" => a.last_response_tok_s.unwrap_or(0.0).total_cmp(&b.last_response_tok_s.unwrap_or(0.0)),
                _ => a.observed_at.cmp(&b.observed_at),
            };
            (if ascending { ord } else { ord.reverse() })
                .then_with(|| b.observed_at.cmp(&a.observed_at))
                .then_with(|| a.session_id.cmp(&b.session_id))
                .then_with(|| a.turn_id.cmp(&b.turn_id))
        });

        // RFC-4180 escaping + spreadsheet formula injection neutralization
        let csv_esc = |raw: &str| -> String {
            let trimmed = raw.trim_start_matches([' ', '\t', '\r', '\n']);
            let needs_neutralize = raw.starts_with(['=', '+', '-', '@', '\t', '\r', '\n'])
                || trimmed.starts_with(['=', '+', '-', '@']);
            let safe = if needs_neutralize { format!("'{raw}") } else { raw.to_string() };
            if safe.contains([',', '"', '\n', '\r']) { format!("\"{}\"", safe.replace('"', "\"\"")) } else { safe }
        };
        let mut csv = String::from(
            "\u{FEFF}provider,session_id,turn_id,project,model,started_at,observed_at,input_tokens,cached_input_tokens,output_tokens,cache_hit_pct,estimated_usd,elapsed_s,last_llm_tok_s,turn_avg_tok_s,phase\r\n",
        );
        let mut unpriced = 0;
        for t in &rows {
            let inp = t.input_tokens.unwrap_or(0);
            let cached = t.cached_input_tokens.unwrap_or(0);
            let est_usd = cost(t);
            unpriced += usize::from(est_usd.is_none());
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{},{},{:.2},{},{},{}\r\n",
                csv_esc(&t.provider_id),
                csv_esc(&t.session_id),
                csv_esc(&t.turn_id),
                csv_esc(t.project_name.as_deref().unwrap_or("")),
                csv_esc(t.model.as_deref().unwrap_or("")),
                t.started_at.to_rfc3339(),
                t.observed_at.to_rfc3339(),
                inp,
                cached,
                t.output_tokens,
                t.cache_hit_percent.map(|v| format!("{v:.1}")).unwrap_or_default(),
                est_usd.map(|v| format!("{v:.4}")).unwrap_or_default(),
                t.elapsed_seconds,
                t.last_response_tok_s.map(|v| format!("{v:.2}")).unwrap_or_default(),
                t.turn_avg_tok_s.map(|v| format!("{v:.2}")).unwrap_or_default(),
                csv_esc(&t.phase),
            ));
        }

        Export { csv, rows: rows.len(), unpriced }
    }
}

/// The v2 IPC contract reads only the app's retained rows. A changed snapshot
/// must never be spliced into a CSV that is already being transferred.
pub fn retained_chunk(
    params: &Value,
    turns: Vec<ConversationTurn>,
    at: DateTime<Utc>,
) -> Result<Value, &'static str> {
    let text = |k: &str| params[k].as_str().filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
    let index = params["sortColumn"].as_i64().unwrap_or(-1);
    let sort_idx = index
        .checked_add(1)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("invalid_request")?;
    let sort = SORTS.get(sort_idx).ok_or("invalid_request")?;
    let q = Query::new(
        params["period"].as_str().unwrap_or("retained"),
        sort,
        !params["descending"].as_bool().unwrap_or(true),
        text("model"),
        text("project"),
        text("search"),
    )
    .ok_or("invalid_request")?;
    let input: Vec<_> = turns.into_iter().filter(|t| t.provider_id == "codex").collect();
    let observed = input.len();
    let pending = input.iter().filter(|t| !t.completed && !t.interrupted && !t.stale).count();
    let result = q.export(input, at);
    let data = result.csv.as_bytes();
    if data.len() > 16 * 1024 * 1024 {
        return Err("export_limit");
    }
    let key = sha256_hex(data);
    let offset = match params.get("offset") {
        None => 0,
        Some(n) => n.as_u64().ok_or("invalid_request")? as usize,
    };
    if offset >= data.len() {
        return Err("invalid_request");
    }
    if params["snapshot"].as_str().map_or(offset > 0, |s| s != key) {
        return Err("data_changed");
    }
    let end = data.len().min(offset + 4096);
    Ok(json!({"snapshot":key,"nextOffset":end,"totalBytes":data.len(),
        "data":base64::engine::general_purpose::STANDARD.encode(&data[offset..end]),
        "turnCount":result.rows,"observedCount":observed,"capturedAt":at,"pendingCount":pending}))
}

#[test]
fn retained_chunk_rejects_mixed_snapshots_and_offsets() {
    let now = Utc::now();
    let result = retained_chunk(&json!({}), vec![], now).unwrap();
    assert_eq!(result["snapshot"].as_str().unwrap().len(), 64);
    assert_eq!(retained_chunk(&json!({"offset":1,"snapshot":"wrong"}), vec![], now), Err("data_changed"));
    assert_eq!(retained_chunk(&json!({"offset":-1}), vec![], now), Err("invalid_request"));
}

#[test]
fn tokens_sort_uses_saturating_addition_without_overflow() {
    let now = Utc::now();
    let make_turn = |id: &str, inp: i64, out: i64| ConversationTurn {
        provider_id: "codex".into(),
        instance_label: "Codex".into(),
        session_id: id.into(),
        turn_id: "t1".into(),
        model: None,
        effort: None,
        service_tier: None,
        project_name: None,
        title: None,
        instance_remaining_percent: None,
        codex_home: None,
        started_at: now,
        observed_at: now,
        input_tokens: Some(inp),
        cached_input_tokens: None,
        cache_write_tokens: None,
        output_tokens: out,
        elapsed_seconds: 1.0,
        completed: true,
        interrupted: false,
        stale: false,
        first_token_seconds: None,
        turn_avg_tok_s: None,
        last_response_tok_s: None,
        window_tok_s: 0.0,
        confirmed_tok_s: 0.0,
        estimated_tok_s: 0.0,
        turn_llm_output_tokens: 0,
        turn_llm_duration_secs: 0.0,
        turn_model_buckets: Vec::new(),
        phase: "completed".into(),
        cache_hit_percent: None,
    };
    let q = Query::new("all", "tokens", false, None, None, None).unwrap();
    let exp = q.export(
        vec![make_turn("small", 10, 5), make_turn("huge", i64::MAX, 100)],
        now,
    );
    assert_eq!(exp.rows, 2);
    let first_data_row = exp.csv.lines().nth(1).unwrap();
    assert!(first_data_row.contains(",huge,"), "expected saturated huge row first: {first_data_row}");
}
